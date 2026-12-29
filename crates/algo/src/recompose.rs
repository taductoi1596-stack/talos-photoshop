//! Clean-room Smart Recomposition (`image.generativeRecompose`) engine primitives:
//! visual saliency + skin-tone protection, subject framing, non-distorting aspect fit,
//! protected background seam compression, and uncovered outpaint mask generation.

use talos_photoshop_raster::Interrupt;

use crate::seam::{carve_with, energy, skin_mask};

/// Detected primary subject bounding box and saliency centroid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubjectBox {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
    pub cx: f32,
    pub cy: f32,
    pub total_mass: f32,
}

/// Spatial plan transforming `src_w x src_h` into `dst_w x dst_h` without distorting the subject.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecomposePlan {
    pub src_w: usize,
    pub src_h: usize,
    pub dst_w: usize,
    pub dst_h: usize,
    pub subject: SubjectBox,
    /// Uniform scale applied to the source image / layers so the subject never stretches.
    pub scale: f32,
    /// Placement origin in destination canvas coordinates (may be negative when cropped cleanly).
    pub offset_x: i32,
    pub offset_y: i32,
    /// Size after optional protected seam compression before final placement into `dst_w x dst_h`.
    pub seam_carved_w: usize,
    pub seam_carved_h: usize,
}

/// Parses an aspect ratio string such as `"16:9"`, `"9:16"`, `"1:1"`, `"4:5"`, `"3:2"`.
pub fn parse_aspect_ratio(spec: &str) -> Option<(f64, f64)> {
    let trimmed = spec.trim();
    let sep = trimmed.find(':').or_else(|| trimmed.find('/')).or_else(|| trimmed.find('x'))?;
    let aw: f64 = trimmed[..sep].trim().parse().ok()?;
    let ah: f64 = trimmed[sep + 1..].trim().parse().ok()?;
    if aw.is_finite() && ah.is_finite() && aw > 0.0 && ah > 0.0 {
        Some((aw, ah))
    } else {
        None
    }
}

/// Computes target `(width, height)` matching `(aspect_w, aspect_h)` while roughly preserving
/// the source canvas's pixel area (`src_w * src_h`), clamped to `1..=max_side`.
pub fn target_dimensions_for_aspect(src_w: u32, src_h: u32, aspect_w: f64, aspect_h: f64, max_side: u32) -> (u32, u32) {
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));
    let ratio = if aspect_w.is_finite() && aspect_h.is_finite() && aspect_w > 0.0 && aspect_h > 0.0 {
        aspect_w / aspect_h
    } else {
        sw / sh
    };
    let area = sw * sh;
    let mut tw = (area * ratio).sqrt();
    let mut th = tw / ratio;
    let cap = f64::from(max_side.max(1));
    if tw > cap {
        let s = cap / tw;
        tw = cap;
        th *= s;
    }
    if th > cap {
        let s = cap / th;
        th = cap;
        tw *= s;
    }
    ((tw.round() as u32).clamp(1, max_side), (th.round() as u32).clamp(1, max_side))
}

/// Computes a `[0.0..1.0]` saliency & protection map combining gradient energy, skin-tone detection,
/// soft center weighting, and any user selection mask.
pub fn saliency_protect_map(w: usize, h: usize, ch: usize, img: &[f32], selection_mask: Option<&[f32]>) -> Vec<f32> {
    let Some(n) = w.checked_mul(h) else {
        return Vec::new();
    };
    if n == 0 || ch == 0 || img.len() < n.saturating_mul(ch) {
        return vec![0.0f32; n];
    }

    let grad = energy(w, h, ch, &img[..n * ch]);
    let max_g = grad.iter().copied().fold(0.0f32, f32::max).max(1e-4);
    let skin = if ch >= 3 { skin_mask(w, h, ch, &img[..n * ch]) } else { vec![0.0f32; n] };
    let has_alpha = ch == 2 || ch >= 4;

    let (fw, fh) = (w.max(1) as f32, h.max(1) as f32);
    let mut raw = vec![0.0f32; n];
    for y in 0..h {
        let ny = ((y as f32 + 0.5) / fh - 0.5) * 2.0;
        for x in 0..w {
            let nx = ((x as f32 + 0.5) / fw - 0.5) * 2.0;
            let center_w = (-0.55 * (nx * nx + ny * ny)).exp();
            let i = y * w + x;
            let alpha = if has_alpha {
                img.get(i * ch + ch - 1).copied().unwrap_or(1.0).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let g_norm = (grad.get(i).copied().unwrap_or(0.0) / max_g).clamp(0.0, 1.0);
            let s_val = skin.get(i).copied().unwrap_or(0.0);
            let sel = selection_mask.and_then(|m| m.get(i).copied()).unwrap_or(0.0).clamp(0.0, 1.0);
            let score = (g_norm * 0.55 + s_val * 0.70 + center_w * 0.25) * alpha + sel * 1.25;
            raw[i] = score;
        }
    }

    // Small 3x3 smooth pass to merge fragmented edge responses into cohesive subject regions
    let mut smoothed = vec![0.0f32; n];
    let mut peak = 1e-4f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.0f32;
            let mut cnt = 0.0f32;
            for dy in -1isize..=1 {
                let sy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                for dx in -1isize..=1 {
                    let sx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                    sum += raw[sy * w + sx];
                    cnt += 1.0;
                }
            }
            let v = sum / cnt;
            smoothed[y * w + x] = v;
            peak = peak.max(v);
        }
    }
    for v in &mut smoothed {
        *v = (*v / peak).clamp(0.0, 1.0);
    }
    smoothed
}

/// Extracts the primary subject bounding box and weighted centroid from `saliency`.
pub fn detect_subject_box(w: usize, h: usize, saliency: &[f32]) -> SubjectBox {
    let fallback = SubjectBox {
        x0: w / 4,
        y0: h / 4,
        x1: (w * 3).div_ceil(4).max(1).min(w),
        y1: (h * 3).div_ceil(4).max(1).min(h),
        cx: w as f32 * 0.5,
        cy: h as f32 * 0.5,
        total_mass: 0.0,
    };
    let Some(n) = w.checked_mul(h) else {
        return fallback;
    };
    if n == 0 || saliency.len() < n {
        return fallback;
    }

    let mean = saliency[..n].iter().sum::<f32>() / n as f32;
    let thresh = (mean * 1.18).clamp(0.18, 0.75);

    let mut sum_w = 0.0f64;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);

    for y in 0..h {
        for x in 0..w {
            let s = saliency[y * w + x];
            if s >= thresh {
                let wt = f64::from(s);
                sum_w += wt;
                sum_x += wt * (x as f64 + 0.5);
                sum_y += wt * (y as f64 + 0.5);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }

    if sum_w <= 1e-4 || x1 <= x0 || y1 <= y0 {
        return fallback;
    }

    SubjectBox {
        x0,
        y0,
        x1,
        y1,
        cx: (sum_x / sum_w) as f32,
        cy: (sum_y / sum_w) as f32,
        total_mass: sum_w as f32,
    }
}

/// Computes a non-distorting recomposition plan placing the protected subject cleanly into `dst_w x dst_h`.
pub fn plan_recomposition(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    subject: SubjectBox,
    protect_subject: bool,
    seam_amount: f32,
) -> RecomposePlan {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let dw = dst_w.max(1) as f32;
    let dh = dst_h.max(1) as f32;

    // Fit scale so the whole protected subject stays completely visible inside the destination frame
    let subj_w = (subject.x1.saturating_sub(subject.x0)).max(1) as f32;
    let subj_h = (subject.y1.saturating_sub(subject.y0)).max(1) as f32;
    let fit_subject = ((dw * 0.90) / subj_w).min((dh * 0.90) / subj_h);
    let cover_min = (dw / sw).min(dh / sh);
    let scale = if protect_subject {
        cover_min.max((dw / sw).min(dh / sh)).min(fit_subject).clamp(0.15, 4.0)
    } else {
        cover_min.clamp(0.15, 4.0)
    };

    let scaled_w = ((sw * scale).round() as usize).max(1);
    let scaled_h = ((sh * scale).round() as usize).max(1);

    // Optional bounded seam carving only along overflowing dimension when background can tighten gently
    let sa = seam_amount.clamp(0.0, 1.0);
    let mut seam_carved_w = scaled_w;
    let mut seam_carved_h = scaled_h;
    if protect_subject && sa > 0.01 {
        if scaled_w > dst_w {
            let margin_budget = (scaled_w as f32 * 0.18 * sa).round() as usize;
            let shrink = (scaled_w - dst_w).min(margin_budget);
            seam_carved_w = scaled_w.saturating_sub(shrink).max((subj_w * scale).ceil() as usize).max(1);
        }
        if scaled_h > dst_h {
            let margin_budget = (scaled_h as f32 * 0.18 * sa).round() as usize;
            let shrink = (scaled_h - dst_h).min(margin_budget);
            seam_carved_h = scaled_h.saturating_sub(shrink).max((subj_h * scale).ceil() as usize).max(1);
        }
    }

    // Center the subject centroid inside the destination canvas, blended gently if canvas fits cleanly
    let subj_cx_scaled = subject.cx * scale * (seam_carved_w as f32 / scaled_w as f32);
    let subj_cy_scaled = subject.cy * scale * (seam_carved_h as f32 / scaled_h as f32);

    let mut offset_x = (dw * 0.5 - subj_cx_scaled).round() as i32;
    let mut offset_y = (dh * 0.5 - subj_cy_scaled).round() as i32;

    // If the recomposed layer covers or nearly covers an axis, clamp edge gaps nicely when appropriate
    if seam_carved_w >= dst_w {
        offset_x = offset_x.clamp(dst_w as i32 - seam_carved_w as i32, 0);
    } else {
        offset_x = offset_x.clamp(0, (dst_w - seam_carved_w) as i32);
    }
    if seam_carved_h >= dst_h {
        offset_y = offset_y.clamp(dst_h as i32 - seam_carved_h as i32, 0);
    } else {
        offset_y = offset_y.clamp(0, (dst_h - seam_carved_h) as i32);
    }

    RecomposePlan {
        src_w,
        src_h,
        dst_w,
        dst_h,
        subject,
        scale,
        offset_x,
        offset_y,
        seam_carved_w,
        seam_carved_h,
    }
}

/// Bilinearly resamples `img` (`w x h x ch`) to `nw x nh x ch`.
fn resample_bilinear(w: usize, h: usize, ch: usize, img: &[f32], nw: usize, nh: usize) -> Vec<f32> {
    crate::seam::resize_bilinear(w, h, ch, img, nw, nh)
}

/// Executes smart recomposition on a flattened `w x h x ch` buffer into `dst_w x dst_h x ch`,
/// returning `(plan, placed_canvas, uncovered_hole_mask)` where `true` in the hole mask marks
/// expanded border areas ready for Generative Fill outpainting.
#[allow(clippy::too_many_arguments)]
pub fn execute_recompose(
    w: usize,
    h: usize,
    ch: usize,
    img: &[f32],
    selection_mask: Option<&[f32]>,
    dst_w: usize,
    dst_h: usize,
    protect_subject: bool,
    seam_amount: f32,
) -> (RecomposePlan, Vec<f32>, Vec<bool>) {
    let saliency = saliency_protect_map(w, h, ch, img, selection_mask);
    let subject = detect_subject_box(w, h, &saliency);
    let plan = plan_recomposition(w, h, dst_w, dst_h, subject, protect_subject, seam_amount);

    let Some(dst_total) = dst_w.checked_mul(dst_h).and_then(|n| n.checked_mul(ch)) else {
        return (plan, Vec::new(), Vec::new());
    };
    if dst_total == 0 || w == 0 || h == 0 || ch == 0 || img.len() < w.saturating_mul(h).saturating_mul(ch) {
        return (plan, vec![0.0f32; dst_total], vec![true; dst_w.saturating_mul(dst_h)]);
    }

    let scaled_w = ((w as f32 * plan.scale).round() as usize).max(1);
    let scaled_h = ((h as f32 * plan.scale).round() as usize).max(1);
    let resampled = resample_bilinear(w, h, ch, img, scaled_w, scaled_h);
    let content = if plan.seam_carved_w != scaled_w || plan.seam_carved_h != scaled_h {
        let prot_scaled = resample_bilinear(w, h, 1, &saliency, scaled_w, scaled_h);
        carve_with(
            scaled_w,
            scaled_h,
            ch,
            &resampled,
            Some(&prot_scaled),
            plan.seam_carved_w,
            plan.seam_carved_h,
            &Interrupt::NONE,
        )
        .unwrap_or(resampled)
    } else {
        resampled
    };

    let mut out = vec![0.0f32; dst_total];
    let mut hole = vec![true; dst_w * dst_h];
    let has_alpha = ch == 2 || ch >= 4;

    for dy in 0..dst_h {
        let sy = dy as isize - plan.offset_y as isize;
        let in_y = sy >= 0 && (sy as usize) < plan.seam_carved_h;
        for dx in 0..dst_w {
            let sx = dx as isize - plan.offset_x as isize;
            let in_x = sx >= 0 && (sx as usize) < plan.seam_carved_w;
            if in_x && in_y {
                let s_idx = ((sy as usize) * plan.seam_carved_w + (sx as usize)) * ch;
                let d_idx = (dy * dst_w + dx) * ch;
                if let Some(slice) = content.get(s_idx..s_idx + ch) {
                    out[d_idx..d_idx + ch].copy_from_slice(slice);
                    let a = if has_alpha { slice[ch - 1] } else { 1.0 };
                    if a > 0.15 {
                        hole[dy * dst_w + dx] = false;
                    }
                }
            }
        }
    }

    (plan, out, hole)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aspect_ratios_and_preserves_pixel_budget() {
        assert_eq!(parse_aspect_ratio("16:9"), Some((16.0, 9.0)));
        assert_eq!(parse_aspect_ratio("4 / 5"), Some((4.0, 5.0)));
        assert!(parse_aspect_ratio("invalid").is_none());

        let (w16, h16) = target_dimensions_for_aspect(1000, 1000, 16.0, 9.0, 8192);
        assert!(w16 > h16);
        assert!(((w16 as f64 / h16 as f64) - (16.0 / 9.0)).abs() < 0.02);

        let (w9, h9) = target_dimensions_for_aspect(1920, 1080, 9.0, 16.0, 8192);
        assert!(h9 > w9);
        assert!(((w9 as f64 / h9 as f64) - (9.0 / 16.0)).abs() < 0.02);
    }

    #[test]
    fn recompose_preserves_offcenter_subject_and_marks_outpaint_margins() {
        // 80x40 wide scene with bright textured subject on the right side (x=50..70, y=10..30)
        let (w, h, ch) = (80, 40, 4);
        let mut img = vec![0.15f32; w * h * ch];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * ch;
                img[i + 3] = 1.0;
                if (52..68).contains(&x) && (10..30).contains(&y) {
                    let stripe = ((x + y) % 2) as f32;
                    img[i] = 0.85 - 0.5 * stripe;
                    img[i + 1] = 0.55;
                    img[i + 2] = 0.45;
                }
            }
        }

        // Recompose wide 2:1 -> portrait 9:16
        let (tw, th) = target_dimensions_for_aspect(w as u32, h as u32, 9.0, 16.0, 1024);
        let (plan, out, hole) = execute_recompose(w, h, ch, &img, None, tw as usize, th as usize, true, 0.35);

        assert_eq!(out.len(), tw as usize * th as usize * ch);
        assert_eq!(hole.len(), tw as usize * th as usize);
        assert!(plan.subject.cx > 40.0, "subject centroid should track right-hand subject, got {}", plan.subject.cx);
        assert!(hole.iter().any(|&m| m), "portrait canvas margins should require outpainting");
        assert!(hole.iter().any(|&m| !m), "subject region should be filled from source");
    }
}
