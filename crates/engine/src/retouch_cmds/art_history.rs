//! Art History Brush: paint stylized, artistic strokes sampled from an earlier history state.
//!
//! Photoshop parity:
//! - Styles: Tight Short, Tight Medium, Tight Long, Loose Medium, Loose Long, Dab, Tight Curl, Tight Curl Long, Loose Curl, Loose Curl Long.
//! - Area: 0..=500 px scatter radius.
//! - Tolerance: 0..=100% minimum color difference threshold between the history source and current layer.
//! - Respects blend mode, opacity, selection mask, and transparency locks.

use talos_photoshop_color::{BlendMode, PixelFormat};
use talos_photoshop_geom::Rect;
use talos_photoshop_paint::retouch::{Region, alpha_index, over_native};
use talos_photoshop_paint::{Stroke, dab_coverage};
use talos_photoshop_raster::{Surface, from_rgba_into, to_rgba};
use serde_json::{Value, json};

use super::{bad, blend_param, damage_json, history_source, parse_brush};
use crate::{Result, Session};

/// A single stroke's accumulated bounds must stay within 64 MP to prevent unbounded allocations.
const MAX_STROKE_PIXELS: u64 = 67_108_864;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtStyle {
    TightShort,
    TightMedium,
    TightLong,
    LooseMedium,
    LooseLong,
    Dab,
    TightCurl,
    TightCurlLong,
    LooseCurl,
    LooseCurlLong,
}

impl ArtStyle {
    pub fn parse(s: &str) -> Option<Self> {
        let clean = s.to_ascii_lowercase().replace([' ', '_', '-'], "");
        match clean.as_str() {
            "tightshort" => Some(Self::TightShort),
            "tightmedium" => Some(Self::TightMedium),
            "tightlong" => Some(Self::TightLong),
            "loosemedium" => Some(Self::LooseMedium),
            "looselong" => Some(Self::LooseLong),
            "dab" => Some(Self::Dab),
            "tightcurl" => Some(Self::TightCurl),
            "tightcurllong" => Some(Self::TightCurlLong),
            "loosecurl" => Some(Self::LooseCurl),
            "loosecurllong" => Some(Self::LooseCurlLong),
            _ => None,
        }
    }
}

pub(super) fn run(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "paint.artHistoryBrush";
    let (mut stroke, id) = parse_brush(s, p, CMD)?;
    let mode = blend_param(p, CMD)?;

    let style = match p.get("style").and_then(Value::as_str) {
        Some(name) => ArtStyle::parse(name).ok_or_else(|| {
            bad(
                CMD,
                format!("unknown style '{name}'; expected tightShort|tightMedium|tightLong|looseMedium|looseLong|dab|tightCurl|tightCurlLong|looseCurl|looseCurlLong"),
            )
        })?,
        None => ArtStyle::TightShort,
    };

    let area = match p.get("area") {
        Some(v) => {
            let f = v.as_f64().ok_or_else(|| bad(CMD, "`area` must be a number"))?;
            if !f.is_finite() || !(0.0..=500.0).contains(&f) {
                return Err(bad(CMD, "`area` must be between 0 and 500 px"));
            }
            f
        }
        None => 50.0,
    };

    let tolerance = match p.get("tolerance") {
        Some(v) => {
            let f = v.as_f64().ok_or_else(|| bad(CMD, "`tolerance` must be a number"))?;
            if !f.is_finite() || !(0.0..=100.0).contains(&f) {
                return Err(bad(CMD, "`tolerance` must be between 0 and 100%"));
            }
            f
        }
        None => 0.0,
    };

    if stroke.points.is_empty() {
        return Err(bad(CMD, "`points` is empty"));
    }

    let seed = p.get("seed").and_then(Value::as_u64).unwrap_or_else(|| {
        let bytes = p.get("points").map(std::string::ToString::to_string).unwrap_or_default();
        talos_photoshop_paint::rng::seed_from_bytes(bytes.as_bytes())
    });
    stroke.brush.seed = seed;

    let src_surface = history_source(s, id, p, CMD)?;

    let dmg = s.edit("Art History Brush", |doc, _| {
        let pre = doc.clone();
        let (surf, lock) = crate::channel_cmds::target_surface(doc, id, p)?;
        let sel = pre.selection.as_ref();
        let fmt = surf.format();
        let src = if src_surface.format() == fmt { src_surface } else { src_surface.convert(fmt) };
        paint_art_history(surf, &src, &stroke, sel, lock, style, area, tolerance, seed, mode, CMD)
    })?;

    if let Some(st) = s.active_mut() {
        st.last_damage = Some(dmg);
    }

    Ok(json!({
        "damage": damage_json(dmg),
    }))
}

/// Calculate normalized color difference in [0, 1] between two native-channel pixels.
fn color_difference(fmt: &PixelFormat, a: &[f32], b: &[f32]) -> f64 {
    let rgba_a = to_rgba(fmt, a);
    let rgba_b = to_rgba(fmt, b);
    let dr = (rgba_a[0] - rgba_b[0]) as f64;
    let dg = (rgba_a[1] - rgba_b[1]) as f64;
    let db = (rgba_a[2] - rgba_b[2]) as f64;
    // Normalized by sqrt(3) so identical is 0.0 and maximum contrast (black vs white) is 1.0.
    ((dr * dr + dg * dg + db * db) / 3.0).sqrt()
}

#[derive(Clone, Copy)]
struct SubDab {
    x: f64,
    y: f64,
    radius: f64,
}

#[allow(clippy::too_many_arguments)]
fn paint_art_history(
    target: &mut Surface,
    src: &Surface,
    stroke: &Stroke,
    selection: Option<&Surface>,
    lock_transparency: bool,
    style: ArtStyle,
    area: f64,
    tolerance: f64,
    seed: u64,
    mode: BlendMode,
    cmd: &str,
) -> Result<Rect> {
    let fmt = target.format();
    let channels = fmt.channels();
    let a_idx = alpha_index(&fmt);
    let brush_size = (stroke.brush.size as f64).max(0.5);
    let radius = brush_size / 2.0;
    let hardness = (stroke.brush.hardness / 100.0).clamp(0.0, 1.0);
    let opacity = stroke.brush.opacity.clamp(0.0, 1.0);

    // Bounding box padding for scatter area and dab radius.
    let pad = (area + radius * 3.0 + 10.0).ceil();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for pt in &stroke.points {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return Err(bad(cmd, "stroke coordinates must be finite"));
        }
        min_x = min_x.min(pt.x);
        min_y = min_y.min(pt.y);
        max_x = max_x.max(pt.x);
        max_y = max_y.max(pt.y);
    }

    let rx0 = (min_x - pad).floor() as i32;
    let ry0 = (min_y - pad).floor() as i32;
    let rx1 = (max_x + pad).ceil() as i32;
    let ry1 = (max_y + pad).ceil() as i32;

    let target_rect = Rect::new(rx0, ry0, rx1, ry1);
    if target_rect.is_empty() {
        return Ok(Rect::EMPTY);
    }

    let w = (target_rect.width() as u64).max(1);
    let h = (target_rect.height() as u64).max(1);
    if w.saturating_mul(h) > MAX_STROKE_PIXELS {
        return Err(bad(cmd, format!("stroke too large ({w}×{h} px, at most {MAX_STROKE_PIXELS})")));
    }

    // Read working region
    let mut work = Region::read(target, target_rect);

    // Resample stroke points with spacing
    let spacing = (brush_size * 0.3).clamp(1.0, 100.0);
    let mut sampled_points: Vec<(f64, f64, f64)> = Vec::new(); // (x, y, angle)

    for i in 0..stroke.points.len() {
        let p_curr = stroke.points[i];
        if i == 0 {
            let angle = if stroke.points.len() > 1 {
                let p_next = stroke.points[1];
                (p_next.y - p_curr.y).atan2(p_next.x - p_curr.x)
            } else {
                0.0
            };
            sampled_points.push((p_curr.x, p_curr.y, angle));
            continue;
        }

        let p_prev = stroke.points[i - 1];
        let dx = p_curr.x - p_prev.x;
        let dy = p_curr.y - p_prev.y;
        let dist = (dx * dx + dy * dy).sqrt();
        let angle = dy.atan2(dx);

        if dist < 1e-4 {
            continue;
        }

        let steps = (dist / spacing).ceil() as usize;
        let steps = steps.clamp(1, 10_000);
        for s in 1..=steps {
            let t = s as f64 / steps as f64;
            let sx = p_prev.x + dx * t;
            let sy = p_prev.y + dy * t;
            sampled_points.push((sx, sy, angle));
        }
    }

    let tolerance_threshold = tolerance / 100.0;
    let mut rng_counter = 0u64;

    let mut src_px = vec![0.0f32; channels];
    let mut dst_px = vec![0.0f32; channels];
    let mut enc_px = [0.0f32; 8];

    let mut actual_damage = Rect::EMPTY;

    for (pt_idx, &(px, py, angle)) in sampled_points.iter().enumerate() {
        // Scatter within area
        let (cx, cy) = if area > 0.0 {
            rng_counter = rng_counter.wrapping_add(1);
            let r_frac = talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) as f64;
            rng_counter = rng_counter.wrapping_add(1);
            let theta = (talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) as f64) * std::f64::consts::TAU;
            let r = area * r_frac.sqrt();
            (px + r * theta.cos(), py + r * theta.sin())
        } else {
            (px, py)
        };

        let sample_x = cx.round() as i32;
        let sample_y = cy.round() as i32;

        // Sample history source pixel
        src.read_pixel(sample_x, sample_y, &mut src_px);

        // Check tolerance against target pixel
        if tolerance_threshold > 0.0 {
            if target_rect.contains(sample_x, sample_y) {
                let px_slice = work.px(sample_x, sample_y);
                dst_px.copy_from_slice(px_slice);
            } else {
                target.read_pixel(sample_x, sample_y, &mut dst_px);
            }
            let diff = color_difference(&fmt, &src_px, &dst_px);
            if diff < tolerance_threshold {
                // Skip painting this dab because color difference is below tolerance
                continue;
            }
        }

        // Generate sub-dabs for the chosen style
        let mut sub_dabs: Vec<SubDab> = Vec::new();
        let step = (radius * 0.5).max(1.0);

        match style {
            ArtStyle::Dab => {
                sub_dabs.push(SubDab { x: cx, y: cy, radius });
            }
            ArtStyle::TightShort => {
                let cos = angle.cos();
                let sin = angle.sin();
                for k in [-1.0f64, 0.0, 1.0] {
                    sub_dabs.push(SubDab {
                        x: cx + cos * (k * step),
                        y: cy + sin * (k * step),
                        radius,
                    });
                }
            }
            ArtStyle::TightMedium => {
                let cos = angle.cos();
                let sin = angle.sin();
                for k in [-2.0f64, -1.0, 0.0, 1.0, 2.0] {
                    sub_dabs.push(SubDab {
                        x: cx + cos * (k * step),
                        y: cy + sin * (k * step),
                        radius,
                    });
                }
            }
            ArtStyle::TightLong => {
                let cos = angle.cos();
                let sin = angle.sin();
                for k in [-3.5f64, -2.5, -1.5, -0.5, 0.5, 1.5, 2.5, 3.5] {
                    sub_dabs.push(SubDab {
                        x: cx + cos * (k * step),
                        y: cy + sin * (k * step),
                        radius,
                    });
                }
            }
            ArtStyle::LooseMedium => {
                rng_counter = rng_counter.wrapping_add(1);
                let jitter = (talos_photoshop_paint::rng::rand_signed(seed, pt_idx as u64, rng_counter) as f64) * (std::f64::consts::PI * 0.35);
                let a = angle + jitter;
                let cos = a.cos();
                let sin = a.sin();
                for k in [-2.0f64, -1.0, 0.0, 1.0, 2.0] {
                    sub_dabs.push(SubDab {
                        x: cx + cos * (k * step),
                        y: cy + sin * (k * step),
                        radius,
                    });
                }
            }
            ArtStyle::LooseLong => {
                rng_counter = rng_counter.wrapping_add(1);
                let jitter = (talos_photoshop_paint::rng::rand_signed(seed, pt_idx as u64, rng_counter) as f64) * (std::f64::consts::PI * 0.5);
                let a = angle + jitter;
                let cos = a.cos();
                let sin = a.sin();
                for k in [-3.5f64, -2.5, -1.5, -0.5, 0.5, 1.5, 2.5, 3.5] {
                    sub_dabs.push(SubDab {
                        x: cx + cos * (k * step),
                        y: cy + sin * (k * step),
                        radius,
                    });
                }
            }
            ArtStyle::TightCurl => {
                rng_counter = rng_counter.wrapping_add(1);
                let sign = if talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) > 0.5 { 1.0 } else { -1.0 };
                let curl_r = radius * 0.8;
                let count = 6;
                let max_arc = std::f64::consts::PI * 1.3;
                for k in 0..count {
                    let t = k as f64 / (count - 1) as f64;
                    let arc = angle + sign * t * max_arc;
                    let cr = curl_r * (0.3 + 0.7 * t);
                    sub_dabs.push(SubDab {
                        x: cx + arc.cos() * cr,
                        y: cy + arc.sin() * cr,
                        radius: radius * (0.7 + 0.3 * t),
                    });
                }
            }
            ArtStyle::TightCurlLong => {
                rng_counter = rng_counter.wrapping_add(1);
                let sign = if talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) > 0.5 { 1.0 } else { -1.0 };
                let curl_r = radius * 0.8;
                let count = 10;
                let max_arc = std::f64::consts::PI * 2.5;
                for k in 0..count {
                    let t = k as f64 / (count - 1) as f64;
                    let arc = angle + sign * t * max_arc;
                    let cr = curl_r * (0.2 + 0.8 * t);
                    sub_dabs.push(SubDab {
                        x: cx + arc.cos() * cr,
                        y: cy + arc.sin() * cr,
                        radius: radius * (0.6 + 0.4 * t),
                    });
                }
            }
            ArtStyle::LooseCurl => {
                rng_counter = rng_counter.wrapping_add(1);
                let sign = if talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) > 0.5 { 1.0 } else { -1.0 };
                let curl_r = radius * 1.8;
                let count = 7;
                let max_arc = std::f64::consts::PI * 1.3;
                for k in 0..count {
                    let t = k as f64 / (count - 1) as f64;
                    let arc = angle + sign * t * max_arc;
                    let cr = curl_r * (0.3 + 0.7 * t);
                    sub_dabs.push(SubDab {
                        x: cx + arc.cos() * cr,
                        y: cy + arc.sin() * cr,
                        radius: radius * (0.7 + 0.3 * t),
                    });
                }
            }
            ArtStyle::LooseCurlLong => {
                rng_counter = rng_counter.wrapping_add(1);
                let sign = if talos_photoshop_paint::rng::rand01(seed, pt_idx as u64, rng_counter) > 0.5 { 1.0 } else { -1.0 };
                let curl_r = radius * 1.8;
                let count = 12;
                let max_arc = std::f64::consts::PI * 2.5;
                for k in 0..count {
                    let t = k as f64 / (count - 1) as f64;
                    let arc = angle + sign * t * max_arc;
                    let cr = curl_r * (0.2 + 0.8 * t);
                    sub_dabs.push(SubDab {
                        x: cx + arc.cos() * cr,
                        y: cy + arc.sin() * cr,
                        radius: radius * (0.6 + 0.4 * t),
                    });
                }
            }
        }

        // Render each sub-dab onto work region
        for dab in sub_dabs {
            let reach = (dab.radius * 1.5).ceil() as i32;
            let dab_x0 = (dab.x.floor() as i32 - reach).max(target_rect.x0);
            let dab_y0 = (dab.y.floor() as i32 - reach).max(target_rect.y0);
            let dab_x1 = (dab.x.ceil() as i32 + reach + 1).min(target_rect.x1);
            let dab_y1 = (dab.y.ceil() as i32 + reach + 1).min(target_rect.y1);

            if dab_x0 >= dab_x1 || dab_y0 >= dab_y1 {
                continue;
            }

            let dab_rect = Rect::new(dab_x0, dab_y0, dab_x1, dab_y1);
            actual_damage = actual_damage.union(&dab_rect);

            for y in dab_y0..dab_y1 {
                for x in dab_x0..dab_x1 {
                    let dist = (((x as f64 + 0.5 - dab.x).powi(2) + (y as f64 + 0.5 - dab.y).powi(2)).sqrt()) as f32;
                    let cov = dab_coverage(dist, dab.radius as f32, hardness);
                    if cov <= 0.0 {
                        continue;
                    }

                    let sel = selection.map_or(1.0, |s| s.sample_channel(x, y, 0));
                    let k = (cov * opacity * sel).min(1.0);
                    if k <= 0.0 {
                        continue;
                    }

                    let px = work.px_mut(x, y);
                    if lock_transparency && a_idx.is_some_and(|a| px[a] <= 0.0) {
                        continue;
                    }

                    if mode == BlendMode::Normal {
                        over_native(&fmt, px, &src_px, k, lock_transparency);
                    } else {
                        let d = to_rgba(&fmt, px);
                        let s = to_rgba(&fmt, &src_px);
                        let mut o = talos_photoshop_color::blend::composite(mode, d, s, k);
                        if lock_transparency {
                            o[3] = d[3];
                        }
                        from_rgba_into(&fmt, o, &mut enc_px);
                        px.copy_from_slice(&enc_px[..channels]);
                    }
                }
            }
        }
    }

    if !actual_damage.is_empty() {
        work.crop(actual_damage).write(target);
    }

    Ok(actual_damage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_art_styles() {
        assert_eq!(ArtStyle::parse("tightShort"), Some(ArtStyle::TightShort));
        assert_eq!(ArtStyle::parse("Tight-Medium"), Some(ArtStyle::TightMedium));
        assert_eq!(ArtStyle::parse("loose_long"), Some(ArtStyle::LooseLong));
        assert_eq!(ArtStyle::parse("DAB"), Some(ArtStyle::Dab));
        assert_eq!(ArtStyle::parse("tightCurl"), Some(ArtStyle::TightCurl));
        assert_eq!(ArtStyle::parse("looseCurlLong"), Some(ArtStyle::LooseCurlLong));
        assert_eq!(ArtStyle::parse("unknown_style"), None);
    }

    #[test]
    fn color_diff_normalized() {
        let fmt = PixelFormat::RGBA8;
        let white = [1.0f32, 1.0, 1.0, 1.0];
        let black = [0.0f32, 0.0, 0.0, 1.0];
        let diff_max = color_difference(&fmt, &white, &black);
        assert!((diff_max - 1.0).abs() < 1e-4);

        let diff_ident = color_difference(&fmt, &white, &white);
        assert!(diff_ident < 1e-5);
    }

    #[test]
    fn art_history_command_params() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 40, "depth": 8, "mode": "rgb", "background": "white"})).unwrap();

        // Missing points
        assert!(s.execute("paint.artHistoryBrush", json!({})).is_err());

        // Invalid area
        assert!(s.execute("paint.artHistoryBrush", json!({"points": [[10, 10]], "area": -5})).is_err());
        assert!(s.execute("paint.artHistoryBrush", json!({"points": [[10, 10]], "area": 9999})).is_err());

        // Invalid tolerance
        assert!(s.execute("paint.artHistoryBrush", json!({"points": [[10, 10]], "tolerance": 150})).is_err());

        // Invalid style
        assert!(s.execute("paint.artHistoryBrush", json!({"points": [[10, 10]], "style": "cubic"})).is_err());

        // Valid execution with defaults
        let res = s.execute("paint.artHistoryBrush", json!({
            "points": [[10, 10], [15, 12]],
            "size": 6,
            "hardness": 80,
            "style": "tightMedium",
            "area": 10,
            "tolerance": 0
        }));
        assert!(res.is_ok(), "{res:?}");
    }
}
