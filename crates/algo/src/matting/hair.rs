//! Refine Hair: recovers hair-like fine strands around a selection edge.
//!
//! Clean-room, from public methods. Near the edge, every pixel is modelled as the compositing
//! mixture `I = α·F + (1 − α)·B` (Porter and Duff, 1984; Smith and Blinn, "Blue Screen Matting",
//! 1996). `F` and `B` are local colour estimates: normalised-convolution averages of the
//! confidently selected / unselected pixels in a window, then re-weighted once by their
//! similarity to that average (one mean-shift step, so strands that are not selected yet do
//! not drag the background estimate). `α` is the projection of `I − B` on `F − B`, accepted only
//! where `I` lies on that line (colour residual) and `F`, `B` differ enough to tell them
//! apart. Isolated single-pixel responses (sensor noise) need a neighbour to survive.
//!
//! Work is bounded: the band is at most [`MAX_BAND`] px, the area at most [`MAX_AREA`] px, work
//! is tiled, and a cancel callback is polled once per tile.

use talos_photoshop_geom::Rect;

use super::{RefineParams, box_mean, refine_buffer};
use crate::segment::{RgbImage, Sampler};
use crate::selection::{Region, edt};

/// Widest hair band (px).
pub const MAX_BAND: f32 = 64.0;
/// Largest area (px) one run handles.
pub const MAX_AREA: u64 = 120_000_000;
const TILE: i32 = 256;
/// Smallest colour distance between the local foreground and background to trust α.
const MIN_CONTRAST: f32 = 0.08;
/// Largest distance of a pixel from the foreground–background colour line.
const MAX_RESIDUAL: f32 = 0.12;
/// Alpha at or below this is treated as noise.
const FLOOR: f32 = 0.12;

/// Refine Hair settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HairParams {
    /// How far from the edge (px) strands are searched for, `1..=`[`MAX_BAND`].
    pub band: f32,
    /// 0–1: how much of the recovered strands replaces the current matte.
    pub strength: f32,
}

impl Default for HairParams {
    fn default() -> Self {
        Self { band: 12.0, strength: 1.0 }
    }
}

impl HairParams {
    fn band_px(&self) -> usize {
        if self.band.is_finite() { self.band.clamp(1.0, MAX_BAND).ceil() as usize } else { 1 }
    }
    fn strength(&self) -> f32 {
        if self.strength.is_finite() { self.strength.clamp(0.0, 1.0) } else { 0.0 }
    }
    /// Colour estimation window radius.
    fn window(&self) -> usize {
        self.band_px() + 2
    }
    /// Pixels read around an output pixel.
    pub fn halo(&self) -> i32 {
        (self.band_px() + self.window() + 2) as i32
    }
}

/// Why Refine Hair did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HairError {
    Cancelled,
    TooLarge,
}

impl std::fmt::Display for HairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::TooLarge => f.write_str("the area is too large for Refine Hair"),
        }
    }
}

impl std::error::Error for HairError {}

fn dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|c| (a[c] - b[c]) * (a[c] - b[c])).sum()
}

/// Local colour estimate of the pixels weighted by `wt`: `None` where the window holds none.
fn local_colour(img: &RgbImage, wt: &[f32], r: usize) -> Vec<Option<[f32; 3]>> {
    let (w, h) = (img.w, img.h);
    let chan = |c: usize| -> Vec<f32> { img.px.iter().zip(wt).map(|(p, k)| p[c] * k).collect() };
    let den = box_mean(wt, w, h, r);
    let num: Vec<Vec<f32>> = (0..3).map(|c| box_mean(&chan(c), w, h, r)).collect();
    (0..w * h).map(|i| (den[i] > 1.0e-4).then(|| [num[0][i] / den[i], num[1][i] / den[i], num[2][i] / den[i]])).collect()
}

/// Like [`local_colour`] with one re-weighting by similarity to the first estimate,
/// with wider fallback when local confidence is sparse.
fn robust_colour(img: &RgbImage, wt: &[f32], r: usize) -> Vec<Option<[f32; 3]>> {
    let first = local_colour(img, wt, r);
    let rew: Vec<f32> = (0..img.px.len())
        .map(|i| match first[i] {
            Some(c) => wt[i] * (-dist2(img.px[i], c) / (2.0 * 0.08 * 0.08)).exp(),
            None => wt[i],
        })
        .collect();
    let second = local_colour(img, &rew, r);
    let near: Vec<Option<[f32; 3]>> = second.into_iter().zip(first).map(|(s, f)| s.or(f)).collect();
    let max_dim = img.w.max(img.h);
    let far_r = (r * 3).min(max_dim.saturating_sub(1).max(1));
    if near.iter().any(|c| c.is_none()) && far_r > r {
        let far = local_colour(img, wt, far_r);
        near.into_iter().zip(far).map(|(n, f)| n.or(f)).collect()
    } else {
        near
    }
}

/// Refines a soft matte `m` (`img.w × img.h`) with `img` as guide so hair-like strands near its
/// edge are recovered. Returns `m` unchanged when it has no edge or `strength` is 0.
pub fn refine_hair_buffer(img: &RgbImage, m: &[f32], p: &HairParams) -> Vec<f32> {
    let (w, h) = (img.w, img.h);
    let strength = p.strength();
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| m.len() != n || img.px.len() != n) || strength <= 0.0 {
        return m.to_vec();
    }
    let bin: Vec<bool> = m.iter().map(|v| *v >= 0.5).collect();
    let mut boundary = vec![false; w * h];
    let mut any = false;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let v = bin[i];
            let diff = (x > 0 && bin[i - 1] != v) || (x + 1 < w && bin[i + 1] != v) || (y > 0 && bin[i - w] != v) || (y + 1 < h && bin[i + w] != v);
            boundary[i] = diff;
            any |= diff;
        }
    }
    if !any {
        return m.to_vec();
    }
    let dist = edt(&boundary, w, h);
    let band = p.band_px() as f32;
    let r = p.window();
    // Confident colours: well inside / outside, away from the edge where strands live.
    let mut fg_w: Vec<f32> = (0..w * h).map(|i| if m[i] >= 0.95 && dist[i] >= 2.0 { 1.0 } else { 0.0 }).collect();
    let mut bg_w: Vec<f32> = (0..w * h).map(|i| if m[i] <= 0.05 && dist[i] >= 2.0 { 1.0 } else { 0.0 }).collect();
    if fg_w.iter().sum::<f32>() < 4.0 {
        fg_w = (0..w * h).map(|i| if m[i] >= 0.85 && dist[i] >= 1.0 { 1.0 } else { 0.0 }).collect();
    }
    if bg_w.iter().sum::<f32>() < 4.0 {
        bg_w = (0..w * h).map(|i| if m[i] <= 0.15 && dist[i] >= 1.0 { 1.0 } else { 0.0 }).collect();
    }
    let fg = robust_colour(img, &fg_w, r);
    let bg = robust_colour(img, &bg_w, r);

    let mut est = vec![0.0f32; w * h];
    let mut valid = vec![false; w * h];
    for i in 0..w * h {
        if dist[i] > band {
            continue;
        }
        let (Some(f), Some(b)) = (fg[i], bg[i]) else { continue };
        let d2 = dist2(f, b);
        if d2 < MIN_CONTRAST * MIN_CONTRAST {
            continue;
        }
        let px = img.px[i];
        let alpha = ((0..3).map(|c| (px[c] - b[c]) * (f[c] - b[c])).sum::<f32>() / d2).clamp(0.0, 1.0);
        let fit = [0, 1, 2].map(|c| b[c] + alpha * (f[c] - b[c]));
        let res = dist2(px, fit).sqrt();
        let max_res = if d2 > 0.25 { 0.16 } else { MAX_RESIDUAL };
        if res > max_res {
            continue;
        }
        valid[i] = true;
        est[i] = alpha;
    }
    // A strand pixel has a neighbour that agrees or connects directly to confident foreground.
    let supported = |i: usize| -> bool {
        let (x, y) = (i % w, i / w);
        if dist[i] <= 1.5 && m[i] >= 0.7 {
            return true;
        }
        (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|yy| {
            (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|xx| {
                let j = yy * w + xx;
                j != i && valid[j] && est[j] > FLOOR
            })
        })
    };

    let mut out = m.to_vec();
    for i in 0..w * h {
        if !valid[i] {
            continue;
        }
        let a = est[i];
        let target = if a <= FLOOR || !supported(i) { 0.0 } else { ((a - FLOOR) / (1.0 - FLOOR)).clamp(0.0, 1.0) };
        let weight = (band + 1.0 - dist[i]).clamp(0.0, 1.0) * strength;
        // Strands are only added; a fringe is only pulled down where it is already soft.
        if target > m[i] || m[i] < 0.95 {
            out[i] = m[i] + (target - m[i]) * weight;
        }
    }
    out
}

/// Refine Hair over a whole mask: `mask(r)` reads the current matte over `r`, `content` bounds
/// its non-zero pixels, the result is clipped to `canvas`. `sampler` supplies the guide image.
/// `cancelled` is polled once per tile. `Ok(None)` when nothing is selected afterwards.
pub fn refine_hair_mask(
    sampler: &dyn Sampler,
    mask: &(dyn Fn(Rect) -> Vec<f32> + Sync),
    content: Rect,
    canvas: Rect,
    p: &HairParams,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Region>, HairError> {
    if cancelled() {
        return Err(HairError::Cancelled);
    }
    let content = content.intersect(&canvas);
    if content.is_empty() {
        return Ok(None);
    }
    let bbox = content.inflate(p.band_px() as i32 + 1).intersect(&canvas);
    if u64::from(bbox.width()) * u64::from(bbox.height()) > MAX_AREA {
        return Err(HairError::TooLarge);
    }
    let mut tiles = Vec::new();
    let mut y = bbox.y0;
    while y < bbox.y1 {
        let mut x = bbox.x0;
        while x < bbox.x1 {
            tiles.push(Rect::new(x, y, (x + TILE).min(bbox.x1), (y + TILE).min(bbox.y1)));
            x += TILE;
        }
        y += TILE;
    }
    let halo = p.halo();
    let run = |t: &Rect| -> Option<(Rect, Vec<u8>)> {
        if cancelled() {
            return None;
        }
        let r = t.inflate(halo).intersect(&canvas);
        let m = mask(r);
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        let (cx, cy, cw, ch) = ((t.x0 - r.x0) as usize, (t.y0 - r.y0) as usize, t.width() as usize, t.height() as usize);
        let first = m.first().copied().unwrap_or(0.0);
        let out = if m.len() != rw * rh || m.iter().all(|v| *v == first) { m } else { refine_hair_buffer(&sampler.rgb(r), &m, p) };
        let mut data = Vec::with_capacity(cw * ch);
        for yy in 0..ch {
            let row = (cy + yy) * rw + cx;
            match out.get(row..row + cw) {
                Some(s) => data.extend(s.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)),
                None => data.extend(std::iter::repeat_n(0u8, cw)),
            }
        }
        Some((*t, data))
    };
    #[cfg(not(target_arch = "wasm32"))]
    let results: Vec<Option<(Rect, Vec<u8>)>> = {
        use rayon::prelude::*;
        tiles.par_iter().map(run).collect()
    };
    #[cfg(target_arch = "wasm32")]
    let results: Vec<Option<(Rect, Vec<u8>)>> = tiles.iter().map(run).collect();
    let bw = bbox.width() as usize;
    let mut out = vec![0u8; bw * bbox.height() as usize];
    for res in results {
        let (t, data) = res.ok_or(HairError::Cancelled)?;
        let cw = t.width() as usize;
        for (yy, row) in data.chunks_exact(cw).enumerate() {
            let o = ((t.y0 - bbox.y0) as usize + yy) * bw + (t.x0 - bbox.x0) as usize;
            if let Some(dst) = out.get_mut(o..o + cw) {
                dst.copy_from_slice(row);
            }
        }
    }
    Ok(crate::segment::trim_region(Region { bbox, mask: out }))
}

/// Edge refinement followed by Refine Hair on one buffer: the standard Select and Mask settings
/// first, then strands.
pub fn refine_buffer_with_hair(img: &RgbImage, m: &[f32], w: usize, h: usize, p: &RefineParams, hair: &HairParams) -> Vec<f32> {
    let base = refine_buffer(Some(img), m, w, h, p);
    refine_hair_buffer(img, &base, hair)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segment::ImageSampler;

    const W: usize = 120;
    const H: usize = 90;
    const FG: [f32; 3] = [0.08, 0.06, 0.05];
    const BG: [f32; 3] = [0.85, 0.82, 0.78];

    /// Anti-aliased ink: coverage of a line segment of half-width `hw` at pixel centre `(x, y)`.
    fn seg_cov(a: (f32, f32), b: (f32, f32), hw: f32, x: f32, y: f32) -> f32 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let d = ((x - a.0 - t * dx).powi(2) + (y - a.1 - t * dy).powi(2)).sqrt();
        (hw + 0.5 - d).clamp(0.0, 1.0)
    }

    /// A solid dark block (x < 60) with one-pixel-wide strands leaving its right edge; the true
    /// matte includes them, the selection only has the block.
    fn wisps() -> (RgbImage, Vec<f32>, Vec<f32>) {
        let strands = [((58.0, 20.0), (84.0, 14.0)), ((58.0, 40.0), (88.0, 44.0)), ((58.0, 62.0), (80.0, 74.0)), ((58.0, 75.0), (76.0, 70.0))];
        let truth: Vec<f32> = (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W) as f32 + 0.5, (i / W) as f32 + 0.5);
                let block = (60.0 - x + 0.5).clamp(0.0, 1.0);
                let hair = strands.iter().map(|s| seg_cov(s.0, s.1, 0.5, x, y)).fold(0.0f32, f32::max);
                block.max(hair)
            })
            .collect();
        let img = RgbImage { w: W, h: H, px: truth.iter().map(|a| [0, 1, 2].map(|c| FG[c] * a + BG[c] * (1.0 - a))).collect() };
        let sel: Vec<f32> = (0..W * H).map(|i| if (i % W) < 60 { 1.0 } else { 0.0 }).collect();
        (img, sel, truth)
    }

    /// (recall of strand pixels with truth > 0.4, mean matte over pure background pixels).
    fn score(out: &[f32], truth: &[f32]) -> (f32, f32) {
        let strand: Vec<usize> = (0..W * H).filter(|i| i % W >= 62 && truth[*i] > 0.4).collect();
        let recalled = strand.iter().filter(|i| out[**i] > 0.3).count() as f32 / strand.len() as f32;
        let bg: Vec<usize> = (0..W * H).filter(|i| i % W >= 62 && truth[*i] == 0.0).collect();
        let leak = bg.iter().map(|i| out[*i]).sum::<f32>() / bg.len() as f32;
        (recalled, leak)
    }

    #[test]
    fn recovers_strands_the_selection_missed() {
        let (img, sel, truth) = wisps();
        assert!(score(&sel, &truth).0 < 0.01);
        let p = HairParams { band: 30.0, strength: 1.0 };
        let out = refine_hair_buffer(&img, &sel, &p);
        let (recall, leak) = score(&out, &truth);
        assert!(recall > 0.8, "recall {recall}");
        assert!(leak < 0.005, "background leak {leak}");
        assert!(out[40 * W + 20] > 0.99 && out[40 * W + 5] > 0.99);
        assert_eq!(out, refine_hair_buffer(&img, &sel, &p), "deterministic");
    }

    #[test]
    fn beats_the_plain_guided_filter_edge() {
        let (img, sel, truth) = wisps();
        let rp = RefineParams { radius: 12.0, ..Default::default() };
        let plain = refine_buffer(Some(&img), &sel, W, H, &rp);
        let hair = refine_buffer_with_hair(&img, &sel, W, H, &rp, &HairParams { band: 30.0, strength: 1.0 });
        let err = |o: &[f32]| (0..W * H).filter(|i| i % W >= 60).map(|i| (o[i] - truth[i]).abs()).sum::<f32>();
        assert!(err(&hair) < err(&plain) * 0.7, "hair {} plain {}", err(&hair), err(&plain));
    }

    #[test]
    fn strength_scales_the_result_and_zero_is_a_no_op() {
        let (img, sel, truth) = wisps();
        assert_eq!(refine_hair_buffer(&img, &sel, &HairParams { band: 30.0, strength: 0.0 }), sel);
        let half = refine_hair_buffer(&img, &sel, &HairParams { band: 30.0, strength: 0.5 });
        let full = refine_hair_buffer(&img, &sel, &HairParams { band: 30.0, strength: 1.0 });
        let sum = |o: &[f32]| (0..W * H).filter(|i| truth[*i] > 0.4 && i % W >= 62).map(|i| o[i]).sum::<f32>();
        assert!(sum(&half) > 0.0 && sum(&half) < sum(&full) * 0.8);
    }

    #[test]
    fn band_limits_how_far_strands_are_found() {
        let (img, sel, truth) = wisps();
        let narrow = refine_hair_buffer(&img, &sel, &HairParams { band: 6.0, strength: 1.0 });
        let wide = refine_hair_buffer(&img, &sel, &HairParams { band: 30.0, strength: 1.0 });
        assert!((68..W).all(|x| (0..H).all(|y| narrow[y * W + x] == 0.0)));
        assert!(score(&narrow, &truth).0 < score(&wide, &truth).0);
    }

    #[test]
    fn ignores_noise_flat_images_and_masks_without_an_edge() {
        let (_, sel, _) = wisps();
        let flat = RgbImage { w: W, h: H, px: vec![[0.5; 3]; W * H] };
        assert_eq!(refine_hair_buffer(&flat, &sel, &HairParams::default()), sel);
        let mut noisy = RgbImage { w: W, h: H, px: (0..W * H).map(|i| if i % W < 60 { FG } else { BG }).collect() };
        for i in (0..W * H).filter(|i| i % W > 64 && i % 7 == 0 && (i / W).is_multiple_of(5)) {
            noisy.px[i] = FG;
        }
        let out = refine_hair_buffer(&noisy, &sel, &HairParams { band: 30.0, strength: 1.0 });
        assert!((62..W).all(|x| (0..H).all(|y| out[y * W + x] < 0.01)), "speckle selected");
        let all = vec![1.0; W * H];
        assert_eq!(refine_hair_buffer(&noisy, &all, &HairParams::default()), all);
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let (img, sel, _) = wisps();
        for band in [f32::NAN, f32::INFINITY, -5.0, 0.0, 1e9] {
            assert_eq!(refine_hair_buffer(&img, &sel, &HairParams { band, strength: f32::NAN }), sel);
            let _ = refine_hair_buffer(&img, &sel, &HairParams { band, strength: 1.0 });
        }
        assert_eq!(refine_hair_buffer(&img, &sel[..10], &HairParams::default()).len(), 10);
        let empty = RgbImage { w: 0, h: 0, px: vec![] };
        assert!(refine_hair_buffer(&empty, &[], &HairParams::default()).is_empty());
    }

    #[test]
    fn mask_run_matches_the_buffer_and_reports_cancel_and_size() {
        let (img, sel, truth) = wisps();
        let smp = ImageSampler { img: &img, origin: (0, 0) };
        let canvas = Rect::new(0, 0, W as i32, H as i32);
        let reader =
            |r: Rect| -> Vec<f32> { (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).map(|(x, y)| sel[y as usize * W + x as usize]).collect() };
        let content = Rect::new(0, 0, 60, H as i32);
        let p = HairParams { band: 30.0, strength: 1.0 };
        let region = refine_hair_mask(&smp, &reader, content, canvas, &p, &|| false).unwrap().unwrap();
        let full: Vec<f32> = (0..W * H).map(|i| region.at((i % W) as i32, (i / W) as i32)).collect();
        assert!(score(&full, &truth).0 > 0.8);
        assert_eq!(refine_hair_mask(&smp, &reader, content, canvas, &p, &|| true), Err(HairError::Cancelled));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let late = || calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 1;
        assert_eq!(refine_hair_mask(&smp, &reader, content, canvas, &p, &late), Err(HairError::Cancelled));
        let huge = Rect::new(0, 0, 20_000, 20_000);
        assert_eq!(refine_hair_mask(&smp, &reader, huge, huge, &p, &|| false), Err(HairError::TooLarge));
        assert_eq!(refine_hair_mask(&smp, &reader, Rect::EMPTY, canvas, &p, &|| false), Ok(None));
    }
}
