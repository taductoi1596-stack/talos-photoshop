//! Decompose an AI-generated (or flattened) raster layer into an editable Photoshop-style
//! Layer Group:
//! - Clean inpainted Background raster layer (with baked text, pill buttons & subject removed)
//! - Replaceable Subject Smart Object (`LayerContent::Smart`, `Replace Contents…` + `DropShadow` fx)
//! - Editable rounded Pill / Button Vector Shape layers (`LayerContent::Shape` + `DropShadow` fx)
//! - Real editable Type (`LayerContent::Text`) layers with `DropShadow` fx
//!
//! Used directly by `edit.generative.decompose` and automatically by `edit.generativeFill` /
//! `edit.generative.selectVariation` when structured output is enabled.

use std::sync::Arc;

use serde_json::{Value, json};
use talos_photoshop_algo::content_aware::{FillOptions, color_level, fill, rotation_level};
use talos_photoshop_algo::segment::{Sampler, subject};
use talos_photoshop_algo::selection::Region;
use talos_photoshop_color::{BlendMode, Color, PixelFormat};
use talos_photoshop_doc::effects::{Contour, Effect, FxCommon, Shadow};
use talos_photoshop_doc::text::{CharStyle, Orientation, ParagraphRun, ParagraphStyle, TextRun, TextShape};
use talos_photoshop_doc::{Affine, Document, Effects, Fill, Group, Layer, LayerContent, LayerId, LiveShape, ShapeLayer, TextLayer};
use talos_photoshop_geom::Rect;
use talos_photoshop_vector as vector;

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

const CMD: &str = "edit.generative.decompose";
const MAX_PIXELS: u64 = 64 << 20;
const MAX_REGIONS: usize = 64;
const MAX_TEXT_CHARS: usize = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct DetectedTextRegion {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
struct PillBadgeBlueprint {
    name: String,
    rect: Rect,
    rgb: [f32; 3],
    radius: f64,
}

#[derive(Clone, Debug)]
struct TextLayerBlueprint {
    text: String,
    rect: Rect,
    fg_rgb: [f32; 3],
    weight: u16,
    size_pt: f32,
}

pub(crate) struct DecomposedBundle {
    pub children: Vec<Layer>,
    pub has_editable_elements: bool,
    pub background_id: u64,
    pub subject_id: Option<u64>,
    pub shape_ids: Vec<u64>,
    pub text_ids: Vec<u64>,
    pub focus_id: u64,
}

struct SliceRgbaSampler<'a> {
    bounds: Rect,
    px: &'a [[f32; 4]],
}

impl Sampler for SliceRgbaSampler<'_> {
    fn rgba(&self, r: Rect) -> Vec<[f32; 4]> {
        let rw = r.width() as usize;
        let rh = r.height() as usize;
        let mut out = vec![[0.0f32; 4]; rw.saturating_mul(rh)];
        let bw = self.bounds.width() as usize;
        for ry in 0..rh {
            let gy = r.y0 + ry as i32;
            if gy < self.bounds.y0 || gy >= self.bounds.y1 {
                continue;
            }
            let sy = (gy - self.bounds.y0) as usize;
            for rx in 0..rw {
                let gx = r.x0 + rx as i32;
                if gx < self.bounds.x0 || gx >= self.bounds.x1 {
                    continue;
                }
                let sx = (gx - self.bounds.x0) as usize;
                if let (Some(dst), Some(src)) = (out.get_mut(ry * rw + rx), self.px.get(sy * bw + sx)) {
                    *dst = *src;
                }
            }
        }
        out
    }
}

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: CMD.into(), msg: msg.into() }
}

fn drop_shadow_fx(doc: &Document, opacity: f32, distance: f32, size: f32) -> Effects {
    Effects {
        enabled: true,
        items: vec![Effect::DropShadow(Shadow {
            common: FxCommon::new(BlendMode::Multiply, opacity.clamp(0.0, 1.0)),
            color: Color::BLACK.in_mode(doc.mode),
            angle: 120.0,
            use_global_light: true,
            distance,
            spread: 0.0,
            size,
            contour: Contour::Linear,
            anti_alias: false,
            noise: 0.0,
            knocks_out: true,
        })],
        ..Default::default()
    }
}

fn parse_explicit_regions(p: &Value, bounds: Rect) -> Result<Option<Vec<DetectedTextRegion>>> {
    let Some(val) = p.get("regions") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val.as_array().ok_or_else(|| bad("`regions` must be an array"))?;
    if arr.len() > MAX_REGIONS {
        return Err(bad("too many text regions supplied"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad(format!("regions[{idx}].text must be a non-empty string")))?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(bad(format!("regions[{idx}].text exceeds {MAX_TEXT_CHARS} chars")));
        }
        let r_arr =
            item.get("rect").and_then(Value::as_array).filter(|a| a.len() == 4).ok_or_else(|| bad(format!("regions[{idx}].rect must be [x, y, w, h]")))?;
        let x = r_arr[0].as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad("rect x must be finite"))?;
        let y = r_arr[1].as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad("rect y must be finite"))?;
        let w = r_arr[2].as_f64().filter(|v| v.is_finite() && *v > 0.0).ok_or_else(|| bad("rect w must be positive"))?;
        let h = r_arr[3].as_f64().filter(|v| v.is_finite() && *v > 0.0).ok_or_else(|| bad("rect h must be positive"))?;
        let xi = x.round() as i32;
        let yi = y.round() as i32;
        let wi = (w.round() as i32).max(1);
        let hi = (h.round() as i32).max(1);
        let clipped = Rect::new(xi, yi, xi.saturating_add(wi), yi.saturating_add(hi)).intersect(&bounds);
        if !clipped.is_empty() {
            out.push(DetectedTextRegion { text: text.to_string(), rect: clipped });
        }
    }
    Ok(Some(out))
}

fn color_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

/// Detects a uniform solid/pill button card enclosing `region` (e.g. a bright CTA pill around text).
/// When found, marks the pill pixels in `erase_mask` and returns a `PillBadgeBlueprint`.
fn detect_pill_badge_around_text(region: &DetectedTextRegion, bounds: Rect, srgb: &[[f32; 4]], erase_mask: &mut [bool]) -> Option<PillBadgeBlueprint> {
    let bw = bounds.width() as usize;
    let bh = bounds.height() as usize;
    if bw < 16 || bh < 16 || srgb.len() != bw.saturating_mul(bh) {
        return None;
    }

    let rx0 = (region.rect.x0 - bounds.x0).clamp(0, bw as i32) as usize;
    let ry0 = (region.rect.y0 - bounds.y0).clamp(0, bh as i32) as usize;
    let rx1 = (region.rect.x1 - bounds.x0).clamp(0, bw as i32) as usize;
    let ry1 = (region.rect.y1 - bounds.y0).clamp(0, bh as i32) as usize;
    let rh = ry1.saturating_sub(ry0);
    let rw = rx1.saturating_sub(rx0);
    if rh < 8 || rw < 8 {
        return None;
    }

    // 1. Sample 3px collar right around text bounds to estimate button/card background colour
    let collar = 4usize;
    let cx0 = rx0.saturating_sub(collar);
    let cy0 = ry0.saturating_sub(collar);
    let cx1 = (rx1 + collar).min(bw);
    let cy1 = (ry1 + collar).min(bh);

    let mut samples = Vec::new();
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                continue;
            }
            if let Some(p) = srgb.get(y * bw + x)
                && p[3] > 0.4
            {
                samples.push([p[0], p[1], p[2]]);
            }
        }
    }
    if samples.len() < 12 {
        return None;
    }

    let mean = |pts: &[[f32; 3]]| -> [f32; 3] {
        let n = pts.len().max(1) as f32;
        let mut sum = [0.0f32; 3];
        for p in pts {
            sum[0] += p[0];
            sum[1] += p[1];
            sum[2] += p[2];
        }
        [sum[0] / n, sum[1] / n, sum[2] / n]
    };
    let pill_rgb = mean(&samples);
    let inlier_frac = samples.iter().filter(|&&c| color_dist(c, pill_rgb) < 0.14).count() as f32 / samples.len() as f32;
    if inlier_frac < 0.68 {
        return None;
    }

    // 2. Compare against outer margin far outside the pill: must stand out cleanly (ΔRGB > 0.16)
    let pad_x = (rh * 2).max(24);
    let pad_y = (rh).max(16);
    let sx0 = rx0.saturating_sub(pad_x);
    let sy0 = ry0.saturating_sub(pad_y);
    let sx1 = (rx1 + pad_x).min(bw);
    let sy1 = (ry1 + pad_y).min(bh);

    let mut outer = Vec::new();
    for x in sx0..sx1 {
        for y in [sy0, sy1.saturating_sub(1)] {
            if let Some(p) = srgb.get(y * bw + x) {
                outer.push([p[0], p[1], p[2]]);
            }
        }
    }
    if outer.is_empty() {
        return None;
    }
    let outer_diff_frac = outer.iter().filter(|&&c| color_dist(c, pill_rgb) > 0.16).count() as f32 / outer.len() as f32;
    if outer_diff_frac < 0.55 {
        return None;
    }

    // 3. Measure contiguous box of pill_rgb pixels enclosing the text region
    let mut bx0 = rx0;
    let mut by0 = ry0;
    let mut bx1 = rx1;
    let mut by1 = ry1;
    let tol = 0.16f32;
    for y in sy0..sy1 {
        for x in sx0..sx1 {
            if let Some(p) = srgb.get(y * bw + x)
                && p[3] > 0.4
                && color_dist([p[0], p[1], p[2]], pill_rgb) <= tol
            {
                bx0 = bx0.min(x);
                by0 = by0.min(y);
                bx1 = bx1.max(x + 1);
                by1 = by1.max(y + 1);
            }
        }
    }

    let pw = bx1.saturating_sub(bx0);
    let ph = by1.saturating_sub(by0);
    // Pill/card should exceed text box noticeably without swallowing most of the canvas
    if pw < rw + 6 || ph < rh + 4 || pw > bw * 85 / 100 || ph > bh * 45 / 100 {
        return None;
    }

    // Mark pill region (+2px feather) in erase_mask so Background layer inpaints cleanly beneath
    let ex0 = bx0.saturating_sub(2);
    let ey0 = by0.saturating_sub(2);
    let ex1 = (bx1 + 2).min(bw);
    let ey1 = (by1 + 2).min(bh);
    for y in ey0..ey1 {
        for x in ex0..ex1 {
            if let Some(m) = erase_mask.get_mut(y * bw + x) {
                *m = true;
            }
        }
    }

    let pill_rect = Rect::new(bounds.x0 + bx0 as i32, bounds.y0 + by0 as i32, bounds.x0 + bx1 as i32, bounds.y0 + by1 as i32);
    let short: String = region.text.chars().take(20).collect();
    Some(PillBadgeBlueprint {
        name: format!("Badge - {}", short.trim()),
        rect: pill_rect,
        rgb: pill_rgb,
        radius: (f64::from(pill_rect.height()) * 0.48).min(36.0),
    })
}

/// Estimates foreground text colour, weight, point size, and marks glyph pixels inside `text_mask`.
fn analyze_and_mark_text_region(region: &DetectedTextRegion, bounds: Rect, srgb: &[[f32; 4]], doc_dpi: f64, text_mask: &mut [bool]) -> TextLayerBlueprint {
    let bw = bounds.width() as usize;
    let bh = bounds.height() as usize;

    let rx0 = (region.rect.x0 - bounds.x0).clamp(0, bw as i32) as usize;
    let ry0 = (region.rect.y0 - bounds.y0).clamp(0, bh as i32) as usize;
    let rx1 = (region.rect.x1 - bounds.x0).clamp(0, bw as i32) as usize;
    let ry1 = (region.rect.y1 - bounds.y0).clamp(0, bh as i32) as usize;

    let pad = 3usize;
    let ox0 = rx0.saturating_sub(pad);
    let oy0 = ry0.saturating_sub(pad);
    let ox1 = (rx1 + pad).min(bw);
    let oy1 = (ry1 + pad).min(bh);

    let mut bg_sum = [0.0f64; 3];
    let mut bg_cnt = 0.0f64;
    for y in oy0..oy1 {
        for x in ox0..ox1 {
            if x >= rx0 && x < rx1 && y >= ry0 && y < ry1 {
                continue;
            }
            if let Some(p) = srgb.get(y * bw + x)
                && p[3] > 0.2
            {
                bg_sum[0] += f64::from(p[0]);
                bg_sum[1] += f64::from(p[1]);
                bg_sum[2] += f64::from(p[2]);
                bg_cnt += 1.0;
            }
        }
    }
    let bg_rgb = if bg_cnt >= 4.0 { [(bg_sum[0] / bg_cnt) as f32, (bg_sum[1] / bg_cnt) as f32, (bg_sum[2] / bg_cnt) as f32] } else { [0.08, 0.08, 0.08] };

    let mut dists = Vec::with_capacity(rx1.saturating_sub(rx0).saturating_mul(ry1.saturating_sub(ry0)));
    for y in ry0..ry1 {
        for x in rx0..rx1 {
            if let Some(p) = srgb.get(y * bw + x) {
                let d = color_dist([p[0], p[1], p[2]], bg_rgb);
                dists.push((d, [p[0], p[1], p[2]], x, y));
            }
        }
    }
    dists.sort_by(|a, b| b.0.total_cmp(&a.0));

    let threshold = 0.16f32;
    let strong_len = dists.iter().take_while(|item| item.0 > threshold).count();
    let sample_take = strong_len.clamp(1, (dists.len() / 3).max(1));

    let mut fg_sum = [0.0f64; 3];
    let mut fg_cnt = 0.0f64;
    for item in dists.iter().take(sample_take) {
        if item.0 > 0.08 {
            fg_sum[0] += f64::from(item.1[0]);
            fg_sum[1] += f64::from(item.1[1]);
            fg_sum[2] += f64::from(item.1[2]);
            fg_cnt += 1.0;
        }
    }

    let bg_luma = 0.2126 * bg_rgb[0] + 0.7152 * bg_rgb[1] + 0.0722 * bg_rgb[2];
    let fg_rgb = if fg_cnt >= 1.0 {
        [(fg_sum[0] / fg_cnt).clamp(0.0, 1.0) as f32, (fg_sum[1] / fg_cnt).clamp(0.0, 1.0) as f32, (fg_sum[2] / fg_cnt).clamp(0.0, 1.0) as f32]
    } else if bg_luma < 0.5 {
        [1.0, 1.0, 1.0]
    } else {
        [0.08, 0.08, 0.10]
    };

    let glyph_thresh = 0.14f32;
    let mut local_hits = Vec::with_capacity(strong_len);
    for &(d, _, x, y) in &dists {
        if d > glyph_thresh {
            local_hits.push((x, y));
        }
    }
    let dilate = 2isize;
    for (gx, gy) in local_hits {
        for dy in -dilate..=dilate {
            let ny = gy as isize + dy;
            if ny < ry0.saturating_sub(1) as isize || ny >= (ry1 + 1).min(bh) as isize {
                continue;
            }
            for dx in -dilate..=dilate {
                let nx = gx as isize + dx;
                if nx < rx0.saturating_sub(1) as isize || nx >= (rx1 + 1).min(bw) as isize {
                    continue;
                }
                if let Some(m) = text_mask.get_mut(ny as usize * bw + nx as usize) {
                    *m = true;
                }
            }
        }
    }

    let area = dists.len().max(1) as f32;
    let fg_ratio = strong_len as f32 / area;
    let weight = if fg_ratio > 0.24 { 700 } else { 400 };
    let px_h = (region.rect.height().max(8) as f32) * 0.88;
    let dpi = if doc_dpi.is_finite() && doc_dpi > 1.0 { doc_dpi as f32 } else { 72.0 };
    let size_pt = (px_h * 72.0 / dpi).clamp(6.0, 400.0);

    TextLayerBlueprint { text: region.text.clone(), rect: region.rect, fg_rgb, weight, size_pt }
}

fn build_editable_text_layer(doc: &Document, bp: &TextLayerBlueprint) -> Layer {
    let family = talos_photoshop_text::fonts::DEFAULT_FAMILY.to_string();
    let style = CharStyle {
        font_family: family,
        weight: bp.weight,
        size_pt: bp.size_pt,
        color: Color::rgb(bp.fg_rgb[0], bp.fg_rgb[1], bp.fg_rgb[2]).in_mode(doc.mode),
        ..Default::default()
    };
    let para = ParagraphStyle::default();
    let baseline_y = f64::from(bp.rect.y0) + f64::from(bp.rect.height()) * 0.82;
    let mut t = TextLayer {
        runs: vec![TextRun { len: bp.text.len(), style }],
        paragraphs: vec![ParagraphRun { len: bp.text.len(), style: para }],
        text: bp.text.clone(),
        shape: TextShape::Point,
        transform: Affine::translate(f64::from(bp.rect.x0), baseline_y),
        orientation: Orientation::Horizontal,
        ..Default::default()
    };
    t.sync_summary();
    crate::type_cmds::refresh(doc, &mut t);
    let name = crate::type_cmds::layer_name(&t.text);
    let mut layer = Layer::new(name, LayerContent::Text(t));
    layer.effects = drop_shadow_fx(doc, 0.45, 3.0, 6.0);
    layer
}

fn build_editable_badge_shape_layer(doc: &Document, pill: &PillBadgeBlueprint) -> Result<Layer> {
    let live = LiveShape::Rect {
        rect: [f64::from(pill.rect.x0), f64::from(pill.rect.y0), f64::from(pill.rect.width()), f64::from(pill.rect.height())],
        radii: [pill.radius; 4],
    };
    let path = vector::shapes::live_path(&live);
    let fill = Some(Fill::Solid(Color::rgb(pill.rgb[0], pill.rgb[1], pill.rgb[2]).in_mode(doc.mode)));
    let mut sh = ShapeLayer { path, fill, stroke: None, feather: 0.0, live: Some(live), ..Default::default() };
    crate::vector_cmds::refresh_shape(doc, &mut sh)?;
    let mut layer = Layer::new(pill.name.clone(), LayerContent::Shape(sh));
    layer.effects = drop_shadow_fx(doc, 0.35, 4.0, 8.0);
    Ok(layer)
}

#[cfg(all(target_os = "windows", not(target_arch = "wasm32")))]
fn detect_text_regions_native_windows(bounds: Rect, srgb: &[[f32; 4]], ctx: &crate::jobs::JobCtx) -> Vec<DetectedTextRegion> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let w = bounds.width() as usize;
    let h = bounds.height() as usize;
    if w < 16 || h < 16 || srgb.len() != w.saturating_mul(h) {
        return Vec::new();
    }

    let mut rgb_up = Vec::with_capacity(w * h * 3);
    let mut rgb_inv = Vec::with_capacity(w * h * 3);
    let mut lums = vec![0.0f32; w * h];
    for (i, p) in srgb.iter().enumerate() {
        let r = (p[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let g = (p[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let b = (p[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        rgb_up.push(r);
        rgb_up.push(g);
        rgb_up.push(b);

        let lum = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) / 255.0;
        lums[i] = lum;
        let stretched = (((lum - 0.5) * 1.45 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
        let inv = 255u8.saturating_sub(stretched);
        rgb_inv.push(inv);
        rgb_inv.push(inv);
        rgb_inv.push(inv);
    }

    // Pass 3: high-pass local-contrast & edge-bridge binary mask for 3D metallic/bevel headlines
    let mut stroke_mask = vec![false; w * h];
    for y in 2..h.saturating_sub(2) {
        for x in 2..w.saturating_sub(2) {
            let idx = y * w + x;
            let l = lums[idx];
            let lr = lums[idx + 1];
            let ld = lums[idx + w];
            let grad = (l - lr).abs() + (l - ld).abs();
            // Compare against coarse 9px neighborhood extremes to isolate crisp glyph rims
            let l_far = 0.25 * (lums[(y - 2) * w + (x - 2)] + lums[(y + 2) * w + (x + 2)] + lums[(y - 2) * w + (x + 2)] + lums[(y + 2) * w + (x - 2)]);
            if grad > 0.14 || (l - l_far) > 0.16 {
                stroke_mask[idx] = true;
            }
        }
    }
    // Bridge 1-2px hollow interiors horizontally so bevelled outlines become solid OCR strokes
    let mut rgb_stroke = vec![255u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let hit = stroke_mask[idx] || (x >= 2 && x + 2 < w && stroke_mask[idx - 1] && stroke_mask[idx + 1]);
            if hit {
                let off = idx * 3;
                rgb_stroke[off] = 0;
                rgb_stroke[off + 1] = 0;
                rgb_stroke[off + 2] = 0;
            }
        }
    }

    let Ok(img1) = talos_photoshop_codecs::Image::from_u8(w as u32, h as u32, talos_photoshop_codecs::ChannelLayout::Rgb, rgb_up) else {
        return Vec::new();
    };
    let Ok(img2) = talos_photoshop_codecs::Image::from_u8(w as u32, h as u32, talos_photoshop_codecs::ChannelLayout::Rgb, rgb_inv) else {
        return Vec::new();
    };
    let Ok(img3) = talos_photoshop_codecs::Image::from_u8(w as u32, h as u32, talos_photoshop_codecs::ChannelLayout::Rgb, rgb_stroke) else {
        return Vec::new();
    };
    let Ok(png1) = talos_photoshop_codecs::encode(&img1, talos_photoshop_codecs::Format::Png, &Default::default()) else {
        return Vec::new();
    };
    let Ok(png2) = talos_photoshop_codecs::encode(&img2, talos_photoshop_codecs::Format::Png, &Default::default()) else {
        return Vec::new();
    };
    let Ok(png3) = talos_photoshop_codecs::encode(&img3, talos_photoshop_codecs::Format::Png, &Default::default()) else {
        return Vec::new();
    };

    let Ok(f1) = tempfile::Builder::new().suffix(".png").tempfile() else {
        return Vec::new();
    };
    let Ok(f2) = tempfile::Builder::new().suffix(".png").tempfile() else {
        return Vec::new();
    };
    let Ok(f3) = tempfile::Builder::new().suffix(".png").tempfile() else {
        return Vec::new();
    };
    if std::fs::write(f1.path(), &png1).is_err() || std::fs::write(f2.path(), &png2).is_err() || std::fs::write(f3.path(), &png3).is_err() {
        return Vec::new();
    }

    if ctx.cancelled() {
        return Vec::new();
    }

    let p1 = f1.path().to_string_lossy().replace('\'', "''");
    let p2 = f2.path().to_string_lossy().replace('\'', "''");
    let p3 = f3.path().to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapTransform, Windows.Graphics.Imaging, ContentType=WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType=WindowsRuntime]
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]
function Await($WinRtTask, $ResultType) {{
  $netTask = $asTaskGeneric.MakeGenericMethod($ResultType).Invoke($null, @($WinRtTask))
  $netTask.Wait(-1) | Out-Null
  $netTask.Result
}}
$eng = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $eng) {{ $eng = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage([Windows.Globalization.Language]::new('en-US')) }}
if (-not $eng) {{ exit 0 }}
foreach ($path in @('{p1}', '{p2}', '{p3}')) {{
  $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($path)) ([Windows.Storage.StorageFile])
  $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
  try {{
    $dec = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $sw = [uint32]($dec.PixelWidth * 2)
    $sh = [uint32]($dec.PixelHeight * 2)
    $tx = New-Object Windows.Graphics.Imaging.BitmapTransform
    $tx.ScaledWidth = $sw
    $tx.ScaledHeight = $sh
    $tx.InterpolationMode = [Windows.Graphics.Imaging.BitmapInterpolationMode]::Fant
    $bmp = Await ($dec.GetSoftwareBitmapAsync($dec.BitmapPixelFormat, $dec.BitmapAlphaMode, $tx, [Windows.Graphics.Imaging.ExifOrientationMode]::IgnoreExifOrientation, [Windows.Graphics.Imaging.ColorManagementMode]::DoNotColorManage)) ([Windows.Graphics.Imaging.SoftwareBitmap])
    $res = Await ($eng.RecognizeAsync($bmp)) ([Windows.Media.Ocr.OcrResult])
    foreach ($line in $res.Lines) {{
      if ($line.Words.Count -eq 0) {{ continue }}
      $minX = 1e9; $minY = 1e9; $maxX = -1e9; $maxY = -1e9
      foreach ($wd in $line.Words) {{
        $r = $wd.BoundingRect
        if ($r.X -lt $minX) {{ $minX = $r.X }}
        if ($r.Y -lt $minY) {{ $minY = $r.Y }}
        if (($r.X + $r.Width) -gt $maxX) {{ $maxX = $r.X + $r.Width }}
        if (($r.Y + $r.Height) -gt $maxY) {{ $maxY = $r.Y + $r.Height }}
      }}
      $obj = @{{ text = $line.Text; x = ($minX / 2.0); y = ($minY / 2.0); w = (($maxX - $minX) / 2.0); h = (($maxY - $minY) / 2.0) }}
      Write-Output ($obj | ConvertTo-Json -Compress)
    }}
  }} finally {{
    $stream.Dispose()
  }}
}}
"#
    );

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(output) = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut raw_hits: Vec<DetectedTextRegion> = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(txt) = v.get("text").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if txt.is_empty() || txt.chars().count() > MAX_TEXT_CHARS || txt.chars().count() < 2 {
            continue;
        }
        let (Some(x), Some(y), Some(rw), Some(rh)) =
            (v.get("x").and_then(Value::as_f64), v.get("y").and_then(Value::as_f64), v.get("w").and_then(Value::as_f64), v.get("h").and_then(Value::as_f64))
        else {
            continue;
        };
        if !(x.is_finite() && y.is_finite() && rw.is_finite() && rh.is_finite() && rw >= 8.0 && rh >= 6.0) {
            continue;
        }
        let x0 = bounds.x0 + x.floor() as i32;
        let y0 = bounds.y0 + y.floor() as i32;
        let x1 = bounds.x0 + (x + rw).ceil() as i32;
        let y1 = bounds.y0 + (y + rh).ceil() as i32;
        let clipped = Rect::new(x0, y0, x1, y1).intersect(&bounds);
        if !clipped.is_empty() {
            raw_hits.push(DetectedTextRegion { text: txt.to_string(), rect: clipped });
        }
    }

    deduplicate_text_regions(raw_hits)
}

#[cfg(not(all(target_os = "windows", not(target_arch = "wasm32"))))]
fn detect_text_regions_native_windows(_bounds: Rect, _srgb: &[[f32; 4]], _ctx: &crate::jobs::JobCtx) -> Vec<DetectedTextRegion> {
    Vec::new()
}

fn rect_iou(a: Rect, b: Rect) -> f64 {
    let inter = a.intersect(&b);
    if inter.is_empty() {
        return 0.0;
    }
    let ia = f64::from(inter.width()) * f64::from(inter.height());
    let ua = f64::from(a.width()) * f64::from(a.height()) + f64::from(b.width()) * f64::from(b.height()) - ia;
    if ua <= 0.0 { 0.0 } else { ia / ua }
}

/// Deduplicates overlapping OCR hits across multi-pass preprocessing (keeping richer text).
pub fn deduplicate_text_regions(hits: Vec<DetectedTextRegion>) -> Vec<DetectedTextRegion> {
    let mut kept: Vec<DetectedTextRegion> = Vec::new();
    for hit in hits {
        let mut replaced = false;
        let mut duplicate = false;
        for existing in &mut kept {
            let inter = existing.rect.intersect(&hit.rect);
            let min_area = ((existing.rect.width().min(hit.rect.width()) as f64) * (existing.rect.height().min(hit.rect.height()) as f64)).max(1.0);
            let inter_area = if inter.is_empty() { 0.0 } else { f64::from(inter.width()) * f64::from(inter.height()) };
            if rect_iou(existing.rect, hit.rect) > 0.35 || (inter_area / min_area) > 0.55 {
                if hit.text.chars().count() > existing.text.chars().count() {
                    *existing = hit.clone();
                    replaced = true;
                } else {
                    duplicate = true;
                }
                break;
            }
        }
        if !replaced && !duplicate {
            kept.push(hit);
        }
    }
    kept.sort_by_key(|r| (r.rect.y0, r.rect.x0));
    kept
}

/// Builds editable Photoshop sub-layers (`Background`, `Subject (Replace Image)` Smart Object,
/// rounded `Badge` Shape layers, `Text` layers with `DropShadow` fx, plus hidden backup)
/// from `native_px` on `bounds`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decompose_pixels_to_layers(
    doc_snap: &Document,
    bounds: Rect,
    fmt: PixelFormat,
    native_px: &[f32],
    backup_name: &str,
    extract_text: bool,
    extract_subject: bool,
    explicit_regions: Option<Vec<DetectedTextRegion>>,
    ctx: &crate::jobs::JobCtx,
) -> Result<DecomposedBundle> {
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;
    let n_ch = fmt.channels();

    // Render `native_px` through compose once to obtain colour-managed sRGB `[f32; 4]`
    let srgb = {
        let mut temp_layer = Layer::raster("decompose-srgb", fmt);
        if let Some(ts) = temp_layer.surface_mut() {
            ts.write_region(bounds, native_px);
        }
        let mut temp_doc = doc_snap.clone();
        temp_doc.layers = vec![temp_layer];
        talos_photoshop_compose::render(&temp_doc, bounds).px
    };

    ctx.check()?;
    let detected_regions = if !extract_text {
        Vec::new()
    } else if let Some(explicit) = explicit_regions {
        explicit
    } else {
        ctx.progress(0.24, "Detecting editable text & buttons…");
        detect_text_regions_native_windows(bounds, &srgb, ctx)
    };

    ctx.check()?;
    let mut erase_mask = vec![false; w.saturating_mul(h)];
    let mut blueprints = Vec::with_capacity(detected_regions.len());
    let mut pill_blueprints = Vec::new();
    for reg in &detected_regions {
        if let Some(pill) = detect_pill_badge_around_text(reg, bounds, &srgb, &mut erase_mask) {
            pill_blueprints.push(pill);
        }
        blueprints.push(analyze_and_mark_text_region(reg, bounds, &srgb, f64::from(doc_snap.resolution_dpi), &mut erase_mask));
    }

    // 1. Clean baked text and badge cards off the raster background
    ctx.progress(0.45, "Cleaning background behind text & badges…");
    let text_free_native = if erase_mask.iter().any(|&m| m) && native_px.len() == w * h * n_ch {
        let source: Vec<bool> = erase_mask.iter().map(|&h| !h).collect();
        if source.iter().any(|&s| s) {
            let opts =
                FillOptions { color_adaptation: color_level("default"), rotations: rotation_level("none"), scale: false, mirror: false, seed: 0x7a10_5001 };
            fill(w, h, n_ch, native_px, &erase_mask, &source, &opts)
        } else {
            native_px.to_vec()
        }
    } else {
        native_px.to_vec()
    };

    ctx.check()?;

    let mut text_free_srgb = srgb;
    if erase_mask.iter().any(|&m| m) {
        let mut temp_layer = Layer::raster("temp", fmt);
        if let Some(ts) = temp_layer.surface_mut() {
            ts.write_region(bounds, &text_free_native);
        }
        let mut temp_doc = doc_snap.clone();
        temp_doc.layers = vec![temp_layer];
        text_free_srgb = talos_photoshop_compose::render(&temp_doc, bounds).px;
    }

    // 2. Separate distinct foreground Subject into a replaceable Smart Object + clean Background
    let mut subject_region: Option<Region> = None;
    if extract_subject && w >= 16 && h >= 16 && text_free_srgb.len() == w * h {
        ctx.progress(0.65, "Separating editable foreground subject…");
        let smp = SliceRgbaSampler { bounds, px: &text_free_srgb };
        let primary_subj =
            ctx.stage(0.65, 0.80, "Finding foreground subject", |ctl| subject::select_subject_with(&smp, bounds, ctl)).map_err(|_| EngineError::Cancelled)?;

        let candidate = primary_subj.or_else(|| {
            let contrast_reg = crate::cutout_cmds::extract_foreground_by_contrast(&smp, bounds)?;
            let cw = contrast_reg.bbox.width() as usize;
            let ch_box = contrast_reg.bbox.height() as usize;
            let mut edge_sum = 0.0f64;
            let mut edge_cnt = 0usize;
            for ly in 1..ch_box.saturating_sub(1) {
                for lx in 1..cw.saturating_sub(1) {
                    let m = contrast_reg.mask.get(ly * cw + lx).copied().unwrap_or(0);
                    let mr = contrast_reg.mask.get(ly * cw + lx + 1).copied().unwrap_or(0);
                    let md = contrast_reg.mask.get((ly + 1) * cw + lx).copied().unwrap_or(0);
                    if (m > 128) != (mr > 128) || (m > 128) != (md > 128) {
                        let gy = (contrast_reg.bbox.y0 - bounds.y0) + ly as i32;
                        let gx = (contrast_reg.bbox.x0 - bounds.x0) + lx as i32;
                        if gy >= 1 && (gy as usize + 1) < h && gx >= 1 && (gx as usize + 1) < w {
                            let idx = gy as usize * w + gx as usize;
                            if let (Some(a), Some(b)) = (text_free_srgb.get(idx), text_free_srgb.get(idx + 1)) {
                                let diff = ((a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()) / 3.0;
                                edge_sum += f64::from(diff);
                                edge_cnt += 1;
                            }
                        }
                    }
                }
            }
            if edge_cnt >= 8 && (edge_sum / edge_cnt as f64) >= 0.035 { Some(contrast_reg) } else { None }
        });

        if let Some(reg) = candidate {
            let fg_count = reg.mask.iter().filter(|&&a| a > 96).count();
            let total = w.saturating_mul(h).max(1);
            let frac = fg_count as f64 / total as f64;
            if (0.03..=0.86).contains(&frac) {
                subject_region = Some(reg);
            }
        }
    }

    ctx.check()?;
    ctx.progress(0.85, "Building Photoshop layers & effects…");

    let (bg_native, subject_native_opt) = if let Some(ref reg) = subject_region {
        let mut subj_mask = vec![false; w * h];
        let rw = reg.bbox.width() as usize;
        let rh = reg.bbox.height() as usize;
        for ry in 0..rh {
            let gy = reg.bbox.y0 + ry as i32;
            if gy < bounds.y0 || gy >= bounds.y1 {
                continue;
            }
            let ly = (gy - bounds.y0) as usize;
            for rx in 0..rw {
                let gx = reg.bbox.x0 + rx as i32;
                if gx < bounds.x0 || gx >= bounds.x1 {
                    continue;
                }
                let lx = (gx - bounds.x0) as usize;
                if reg.mask.get(ry * rw + rx).copied().unwrap_or(0) > 64
                    && let Some(m) = subj_mask.get_mut(ly * w + lx)
                {
                    *m = true;
                }
            }
        }

        let mut subj_buf = vec![0.0f32; w * h * n_ch];
        for ly in 0..h {
            for lx in 0..w {
                let li = ly * w + lx;
                let gx = bounds.x0 + lx as i32;
                let gy = bounds.y0 + ly as i32;
                let a_byte = if reg.bbox.contains(gx, gy) {
                    let rx = (gx - reg.bbox.x0) as usize;
                    let ry = (gy - reg.bbox.y0) as usize;
                    reg.mask.get(ry * rw + rx).copied().unwrap_or(0)
                } else {
                    0
                };
                let alpha = f32::from(a_byte) / 255.0;
                if alpha > 0.02 {
                    let off = li * n_ch;
                    for c in 0..n_ch.saturating_sub(1) {
                        subj_buf[off + c] = text_free_native.get(off + c).copied().unwrap_or(0.0);
                    }
                    if let Some(a_dst) = subj_buf.get_mut(off + n_ch - 1) {
                        *a_dst = text_free_native.get(off + n_ch - 1).copied().unwrap_or(1.0) * alpha;
                    }
                }
            }
        }

        let mut bg_hole = vec![false; w * h];
        for y in 0..h {
            for x in 0..w {
                if subj_mask[y * w + x] {
                    for dy in -2isize..=2 {
                        for dx in -2isize..=2 {
                            let ny = y as isize + dy;
                            let nx = x as isize + dx;
                            if ny >= 0 && ny < h as isize && nx >= 0 && nx < w as isize {
                                bg_hole[ny as usize * w + nx as usize] = true;
                            }
                        }
                    }
                }
            }
        }
        let bg_source: Vec<bool> = bg_hole.iter().map(|&h| !h).collect();
        let bg_filled = if bg_source.iter().any(|&s| s) && bg_hole.iter().any(|&h| h) {
            let opts =
                FillOptions { color_adaptation: color_level("default"), rotations: rotation_level("none"), scale: false, mirror: false, seed: 0x7a10_5002 };
            fill(w, h, n_ch, &text_free_native, &bg_hole, &bg_source, &opts)
        } else {
            text_free_native.clone()
        };

        (bg_filled, Some(subj_buf))
    } else {
        (text_free_native, None)
    };

    let mut children = Vec::new();

    // Backup layer (hidden) so original render pixels are preserved non-destructively
    let mut backup_layer = Layer::raster(backup_name, fmt);
    backup_layer.visible = false;
    if let Some(bs) = backup_layer.surface_mut() {
        bs.write_region(bounds, native_px);
    }
    children.push(backup_layer);

    let mut bg_layer = Layer::raster("Background (Editable)", fmt);
    let background_id = bg_layer.id.0;
    if let Some(bs) = bg_layer.surface_mut() {
        bs.write_region(bounds, &bg_native);
    }
    children.push(bg_layer);

    let mut subject_id = None;
    if let Some(subj_native) = subject_native_opt {
        let mut subj_raster = Layer::raster("Subject (Replace Image)", fmt);
        if let Some(ss) = subj_raster.surface_mut() {
            ss.write_region(bounds, &subj_native);
        }
        let mut subj_smart = crate::smart_cmds::layer_to_smart(doc_snap, &subj_raster).unwrap_or(subj_raster);
        subj_smart.effects = drop_shadow_fx(doc_snap, 0.45, 8.0, 16.0);
        subject_id = Some(subj_smart.id.0);
        children.push(subj_smart);
    }

    let mut shape_ids = Vec::with_capacity(pill_blueprints.len());
    for pill in &pill_blueprints {
        if let Ok(sh_layer) = build_editable_badge_shape_layer(doc_snap, pill) {
            shape_ids.push(sh_layer.id.0);
            children.push(sh_layer);
        }
    }

    let mut text_ids = Vec::with_capacity(blueprints.len());
    for bp in &blueprints {
        let tl = build_editable_text_layer(doc_snap, bp);
        text_ids.push(tl.id.0);
        children.push(tl);
    }

    let has_editable_elements = !text_ids.is_empty() || !shape_ids.is_empty() || subject_id.is_some();
    let focus_id = text_ids.first().copied().or_else(|| shape_ids.first().copied()).or(subject_id).unwrap_or(background_id);

    Ok(DecomposedBundle { children, has_editable_elements, background_id, subject_id, shape_ids, text_ids, focus_id })
}

fn decompose_layer(s: &mut Session, p: &Value) -> Result<Value> {
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let doc_snap = Arc::clone(&active_st.doc);

    let tid = match p.get("layerId").and_then(Value::as_u64) {
        Some(raw) => LayerId(raw),
        None => active_st.active_layer.ok_or_else(|| bad("no active layer selected"))?,
    };
    let target_layer = doc_snap.layer(tid).ok_or(EngineError::NoLayer(tid))?;
    if !matches!(target_layer.content, LayerContent::Raster(_)) {
        return Err(bad(format!(
            "layer \"{}\" is {} {} layer, not a raster layer",
            target_layer.name,
            target_layer.content.article(),
            target_layer.content.kind_name()
        )));
    }
    let locks = doc_snap.effective_locks(tid);
    if locks.pixels || locks.all {
        return Err(EngineError::Other(format!("Could not complete your request because the layer \"{}\" is locked", target_layer.name)));
    }

    let extract_text = p.get("extractText").and_then(Value::as_bool).unwrap_or(true);
    let extract_subject = p.get("extractSubject").and_then(Value::as_bool).unwrap_or(true);

    let surf = target_layer.surface().ok_or_else(|| bad("layer has no pixel surface"))?;
    let bounds = surf.content_bounds().intersect(&doc_snap.bounds());
    let bounds = if bounds.is_empty() { doc_snap.bounds() } else { bounds };
    if bounds.is_empty() {
        return Err(bad("target layer is empty"));
    }
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;
    if (w as u64).saturating_mul(h as u64) > MAX_PIXELS {
        return Err(bad("layer dimensions exceed pixel budget"));
    }

    let explicit_regions = parse_explicit_regions(p, bounds)?;
    let orig_name = target_layer.name.clone();

    crate::jobs::run(
        s,
        "Extract Editable Content",
        true,
        move |ctx| {
            ctx.check()?;
            ctx.progress(0.10, "Analyzing rendered layer…");

            let Some(layer) = doc_snap.layer(tid) else {
                return Err(EngineError::NoLayer(tid));
            };
            let Some(surf) = layer.surface() else {
                return Err(bad("layer has no pixel surface"));
            };

            let base_fmt = doc_snap.pixel_format();
            let fmt = PixelFormat::new(base_fmt.mode, base_fmt.sample, true);
            let native_px = surf.read_region(bounds);
            let backup_name = format!("{orig_name} (Backup)");
            decompose_pixels_to_layers(&doc_snap, bounds, fmt, &native_px, &backup_name, extract_text, extract_subject, explicit_regions, ctx)
        },
        move |s, bundle| {
            let text_count = bundle.text_ids.len();
            let shape_count = bundle.shape_ids.len();
            let bg_id_out = bundle.background_id;
            let subj_id_out = bundle.subject_id;
            let shape_ids = bundle.shape_ids;
            let text_ids = bundle.text_ids;
            let focus_id = bundle.focus_id;

            let group_id = s.edit("Extract Editable Content", |doc, active| {
                let orig_layer = doc.layer(tid).ok_or(EngineError::NoLayer(tid))?.clone();
                let group_name = if orig_layer.name.ends_with("(Editable)") { orig_layer.name.clone() } else { format!("{} (Editable)", orig_layer.name) };
                let mut grp =
                    Layer::new(doc.next_layer_name(&group_name), LayerContent::Group(Group { children: bundle.children, expanded: true, artboard: None }));
                grp.blend = talos_photoshop_doc::BlendMode::PassThrough;
                grp.generative = orig_layer.generative;

                let Some(slot) = doc.layer_mut(tid) else {
                    return Err(EngineError::NoLayer(tid));
                };
                grp.id = tid;
                *slot = grp;
                *active = Some(LayerId(focus_id));
                doc.selection = None;
                Ok(tid)
            })?;

            if let Some(st) = s.active_mut() {
                st.last_damage = Some(bounds);
            }

            Ok(json!({
                "groupId": group_id.0,
                "backgroundLayerId": bg_id_out,
                "subjectLayerId": subj_id_out,
                "shapeLayerIds": shape_ids,
                "textLayerIds": text_ids,
                "shapeCount": shape_count,
                "textCount": text_count,
            }))
        },
    )
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Extract Editable Content",
        menu: &[],
        shortcut: None,
        params: r#"{"layerId":id?,"extractText":bool=true,"extractSubject":bool=true,"regions":[{"text":str,"rect":[x,y,w,h]}]?"#,
        enabled: has_doc,
        run: decompose_layer,
        journal: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_banner_session(depth: u32) -> (Session, LayerId) {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 120, "background": "transparent", "depth": depth})).unwrap();
        s.execute("layer.new.layer", json!({"name": "Generative - Promo Banner"})).unwrap();
        let lid = s.active().unwrap().active_layer.unwrap();

        s.edit("paint synthetic banner", |doc, _| {
            let l = doc.layer_mut(lid).unwrap();
            let surf = l.surface_mut().unwrap();
            let fmt = surf.format();
            let ch = fmt.channels();
            let mut px = vec![0.0f32; 200 * 120 * ch];
            for y in 0..120 {
                for x in 0..200 {
                    let off = (y * 200 + x) * ch;
                    // Dark studio backdrop
                    px[off] = 0.05;
                    if ch >= 3 {
                        px[off + 1] = 0.06;
                        px[off + 2] = 0.10;
                    }
                    px[off + ch - 1] = 1.0;

                    // Cyan pill button box inside x=10..96, y=12..42
                    if (12..42).contains(&y) && (10..96).contains(&x) {
                        px[off] = 0.04;
                        if ch >= 3 {
                            px[off + 1] = 0.84;
                            px[off + 2] = 0.90;
                        }
                    }

                    // Dark headline glyphs inside the pill at x=18..84, y=18..34
                    if (20..32).contains(&y) && (18..84).contains(&x) && ((x / 5) % 2 == 0) {
                        for c in 0..ch.saturating_sub(1) {
                            px[off + c] = 0.08;
                        }
                    }

                    // Bright orange product box subject inside x=122..182, y=24..96
                    if (24..96).contains(&y) && (122..182).contains(&x) {
                        px[off] = 0.92;
                        if ch >= 3 {
                            px[off + 1] = 0.45;
                            px[off + 2] = 0.12;
                        }
                    }
                }
            }
            surf.write_region(Rect::new(0, 0, 200, 120), &px);
            Ok(())
        })
        .unwrap();

        (s, lid)
    }

    #[test]
    fn decompose_validates_bad_params_without_panicking() {
        let mut s = Session::new();
        assert!(s.execute(CMD, json!({})).is_err());

        s.execute("file.new", json!({"width": 32, "height": 32})).unwrap();
        assert!(matches!(s.execute(CMD, json!({"layerId": 999_999})), Err(EngineError::NoLayer(_))));
        assert!(matches!(s.execute(CMD, json!({"regions": "bad"})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute(CMD, json!({"regions": [{"text": "", "rect": [0, 0, 10, 10]}]})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute(CMD, json!({"regions": [{"text": "Hi", "rect": [0, 0, -5, 10]}]})), Err(EngineError::BadParams { .. })));
    }

    #[test]
    fn decompose_extracts_editable_text_badge_shape_smart_subject_fx_and_clean_bg() {
        for depth in [8u32, 16, 32] {
            let (mut s, lid) = test_banner_session(depth);
            let res = s
                .execute(
                    CMD,
                    json!({
                        "layerId": lid.0,
                        "regions": [{ "text": "Save $200", "rect": [16, 18, 70, 16] }]
                    }),
                )
                .unwrap();

            assert_eq!(res["groupId"], lid.0);
            assert_eq!(res["textCount"], 1);
            assert_eq!(res["shapeCount"], 1);
            let text_id = res["textLayerIds"][0].as_u64().unwrap();
            let shape_id = res["shapeLayerIds"][0].as_u64().unwrap();
            let subj_id = res["subjectLayerId"].as_u64().unwrap();
            let bg_id = res["backgroundLayerId"].as_u64().unwrap();

            let doc = &s.active().unwrap().doc;
            let grp = doc.layer(lid).unwrap();
            assert!(grp.is_group());

            // Text layer + DropShadow effect
            let txt_layer = doc.layer(LayerId(text_id)).unwrap();
            assert!(matches!(&txt_layer.content, LayerContent::Text(t) if t.text == "Save $200"));
            assert!(txt_layer.effects.enabled && !txt_layer.effects.items.is_empty());

            // Rounded pill vector Shape layer + DropShadow effect
            let shape_layer = doc.layer(LayerId(shape_id)).unwrap();
            assert!(matches!(&shape_layer.content, LayerContent::Shape(_)));
            assert!(shape_layer.effects.enabled && !shape_layer.effects.items.is_empty());

            // Subject is a replaceable Smart Object + DropShadow effect
            let subj_layer = doc.layer(LayerId(subj_id)).unwrap();
            assert!(matches!(&subj_layer.content, LayerContent::Smart(_)));
            assert!(subj_layer.effects.enabled && !subj_layer.effects.items.is_empty());

            // User can directly edit extracted text AND recolor the pill shape
            s.execute("type.edit", json!({ "layer": text_id, "text": "VIP SALE" })).unwrap();
            s.execute("shape.edit", json!({ "layer": shape_id, "fill": "#ff3366" })).unwrap();
            let updated = s.active().unwrap().doc.layer(LayerId(text_id)).unwrap();
            assert!(matches!(&updated.content, LayerContent::Text(t) if t.text == "VIP SALE"));

            // Replace Smart Object image contents with another PNG cleanly
            let replacement_png = {
                let img = talos_photoshop_codecs::Image::from_u8(8, 8, talos_photoshop_codecs::ChannelLayout::Rgba, [40u8, 220, 120, 255].repeat(64)).unwrap();
                talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &Default::default()).unwrap()
            };
            let rep_res = crate::smart_cmds::replace_contents_bytes(&mut s, LayerId(subj_id), "new_product.png", replacement_png);
            assert!(rep_res.is_ok(), "Smart Object Replace Contents failed in depth={depth}");

            // Background raster had pill & text cleanly removed
            let bg_layer = s.active().unwrap().doc.layer(LayerId(bg_id)).unwrap();
            let bg_surf = bg_layer.surface().unwrap();
            let bg_patch = bg_surf.read_region(Rect::new(20, 22, 24, 26));
            assert!(bg_patch.first().copied().unwrap_or(1.0) < 0.35, "baked pill/text should be inpainted away in depth={depth}");
        }
    }

    #[test]
    fn deduplicate_text_regions_prefers_longer_match_on_overlap() {
        let hits = vec![
            DetectedTextRegion { text: "Save".into(), rect: Rect::new(20, 40, 100, 68) },
            DetectedTextRegion { text: "Save $200".into(), rect: Rect::new(18, 39, 104, 69) },
            DetectedTextRegion { text: "pre-order".into(), rect: Rect::new(20, 90, 130, 118) },
        ];
        let deduped = deduplicate_text_regions(hits);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].text, "Save $200");
        assert_eq!(deduped[1].text, "pre-order");
    }
}
