//! Display of Multichannel documents: every spot (ink) channel printed over white paper.
//!
//! Ink density `v` (the channel value, 1 = solid) of an ink with display colour `c` and solidity
//! `s` turns the colour underneath `p` into `(1 − s·v)·p·(1 − v + v·c) + s·v·c`: transparent inks
//! (solidity 0) multiply like overprinted process inks, opaque ones cover what is below, which is
//! how Photoshop previews spot channels. An alpha-type channel of a Multichannel document
//! (selected / masked areas) still prints, as a transparent black ink, like Photoshop shows it.

use talos_photoshop_doc::Document;
use talos_photoshop_geom::Rect;

use crate::Buffer;

/// The printed inks of `doc` over `rect` (opaque).
pub fn inks(doc: &Document, rect: Rect) -> Buffer {
    let mut buf = Buffer::filled(rect, [1.0, 1.0, 1.0, 1.0]);
    let mut vals = Vec::new();
    for ch in &doc.channels {
        let (ink, solidity) = ch.spot.unwrap_or((talos_photoshop_color::Color::BLACK, 0.0));
        if ch.surface.content_bounds().intersect(&rect).is_empty() {
            continue;
        }
        let c = ink.to_rgb();
        let s = solidity.clamp(0.0, 1.0);
        let n = ch.surface.channels();
        ch.surface.read_region_into(rect, &mut vals);
        for (p, v) in buf.px.iter_mut().zip(vals.chunks_exact(n)) {
            let v = v[0].clamp(0.0, 1.0);
            if v <= 0.0 {
                continue;
            }
            let keep = 1.0 - s * v;
            for j in 0..3 {
                p[j] = keep * p[j] * (1.0 - v + v * c[j]) + s * v * c[j];
            }
        }
    }
    buf
}

/// The starting backdrop of a document render: the inks for Multichannel, else transparent.
pub(crate) fn backdrop(doc: &Document, rect: Rect) -> Buffer {
    if doc.mode == talos_photoshop_color::ColorMode::Multichannel { inks(doc, rect) } else { Buffer::transparent(rect) }
}

/// Overprints the spot channels of `doc` over `buf`.
///
/// For non-Multichannel documents (RGB, CMYK, Grayscale, Lab), spot colour channels
/// (`ch.spot.is_some()`) print over the composite layer stack, matching Photoshop's
/// spot ink preview.
pub fn apply_spot_inks(doc: &Document, buf: &mut Buffer) {
    if doc.mode == talos_photoshop_color::ColorMode::Multichannel {
        return;
    }
    let rect = buf.rect;
    let mut vals = Vec::new();
    for ch in &doc.channels {
        let Some((ink, solidity)) = ch.spot else {
            continue;
        };
        if ch.surface.content_bounds().intersect(&rect).is_empty() {
            continue;
        }
        let c = ink.to_rgb();
        let s = solidity.clamp(0.0, 1.0);
        let n = ch.surface.channels();
        ch.surface.read_region_into(rect, &mut vals);
        for (p, v) in buf.px.iter_mut().zip(vals.chunks_exact(n)) {
            let v = v[0].clamp(0.0, 1.0);
            if v <= 0.0 {
                continue;
            }
            let keep = 1.0 - s * v;
            for j in 0..3 {
                p[j] = keep * p[j] * (1.0 - v + v * c[j]) + s * v * c[j];
            }
            p[3] = p[3] + v * (1.0 - p[3]);
        }
    }
}

#[cfg(test)]
mod tests {
    use talos_photoshop_color::{Color, ColorMode, PixelFormat, SampleType};
    use talos_photoshop_doc::{AlphaChannel, Document, Size};
    use talos_photoshop_raster::Surface;

    use super::*;

    #[test]
    fn inks_multiply_over_paper() {
        let mut doc = Document::new("m", Size::new(4, 1), ColorMode::Multichannel, SampleType::U8);
        let fmt = PixelFormat::new(ColorMode::Grayscale, SampleType::U8, false);
        let mut a = Surface::new(fmt);
        a.write_region(Rect::new(0, 0, 4, 1), &[0.0, 1.0, 1.0, 0.0]);
        let mut b = Surface::new(fmt);
        b.write_region(Rect::new(0, 0, 4, 1), &[0.0, 0.0, 1.0, 1.0]);
        doc.channels.push(AlphaChannel { spot: Some((Color::rgb(0.0, 1.0, 1.0), 0.0)), ..AlphaChannel::new("Cyan", a) });
        doc.channels.push(AlphaChannel { spot: Some((Color::rgb(1.0, 0.0, 1.0), 0.0)), ..AlphaChannel::new("Magenta", b) });
        let r = crate::flatten(&doc);
        assert_eq!(r.px[0], [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(r.px[1], [0.0, 1.0, 1.0, 1.0]);
        assert_eq!(r.px[2], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(r.px[3], [1.0, 0.0, 1.0, 1.0]);
        // An alpha-type channel prints as a black ink.
        let mut k = Surface::new(fmt);
        k.write_region(Rect::new(0, 0, 4, 1), &[0.5, 0.0, 0.0, 0.0]);
        doc.channels.push(AlphaChannel::new("Alpha", k));
        let r = crate::flatten(&doc);
        // 0.5 is stored as 128/255 in an 8-bit channel: within one 8-bit step.
        assert!((r.px[0][0] - 0.5).abs() <= 1.0 / 255.0 && (r.px[0][1] - 0.5).abs() <= 1.0 / 255.0, "{:?}", r.px[0]);
        assert_eq!(r.px[1], [0.0, 1.0, 1.0, 1.0]);
        // Other modes with alpha channels have no inks.
        doc.mode = ColorMode::Rgb;
        doc.channels[0].spot = None;
        doc.channels[1].spot = None;
        assert_eq!(crate::flatten(&doc).px[1][3], 0.0);
    }

    #[test]
    fn spot_inks_preview_over_rgb_and_cmyk_composites() {
        let mut doc = Document::new("rgb_spot", Size::new(2, 1), ColorMode::Rgb, SampleType::U8);
        let fmt = PixelFormat::new(ColorMode::Grayscale, SampleType::U8, false);
        // Base layer: pure white
        let bg = Surface::with_default(doc.pixel_format(), &[1.0, 1.0, 1.0, 1.0]);
        doc.layers.push(talos_photoshop_doc::Layer::new("Background", talos_photoshop_doc::LayerContent::Raster(bg)));

        // Spot channel: Pantone Red (Color::rgb(1.0, 0.0, 0.0)) with solidity 0.0
        let mut spot_surf = Surface::new(fmt);
        spot_surf.write_region(Rect::new(0, 0, 2, 1), &[0.0, 1.0]);
        doc.channels.push(AlphaChannel {
            spot: Some((Color::rgb(1.0, 0.0, 0.0), 0.0)),
            ..AlphaChannel::new("PANTONE Red", spot_surf)
        });

        let r = crate::flatten(&doc);
        // Pixel 0 (no spot ink): remains white [1.0, 1.0, 1.0, 1.0]
        assert_eq!(r.px[0], [1.0, 1.0, 1.0, 1.0]);
        // Pixel 1 (solid spot ink over white): becomes red [1.0, 0.0, 0.0, 1.0]
        assert_eq!(r.px[1], [1.0, 0.0, 0.0, 1.0]);

        // Regular alpha channel without spot should not print as ink
        let mut alpha_surf = Surface::new(fmt);
        alpha_surf.write_region(Rect::new(0, 0, 2, 1), &[1.0, 0.0]);
        doc.channels.push(AlphaChannel::new("Alpha 1", alpha_surf));
        let r2 = crate::flatten(&doc);
        assert_eq!(r2.px[0], [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(r2.px[1], [1.0, 0.0, 0.0, 1.0]);
    }
}
