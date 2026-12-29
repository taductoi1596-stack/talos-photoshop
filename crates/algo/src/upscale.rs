//! Clean-room edge-directed tiled super-resolution & JPEG artifact removal (`image.generativeUpscale`).
//!
//! Designed to be depth-agnostic (`Surface` 8/16/32f, RGB/Gray/RGBA/CMYK) and strictly tiled:
//! each output tile reads a bounded input neighborhood (`TILE_HALO`), optionally reduces 8x8 JPEG
//! blocking/ringing artifacts with edge-preserving bilateral filtering, performs gradient-guided
//! directional Lanczos-3 / anti-ringing super-resolution, and applies halo-free multiscale detail
//! enhancement.

use talos_photoshop_geom::Rect;
use talos_photoshop_raster::Surface;

/// Hard output pixel cap per upscaled layer/surface (512 MP -> well within safe limits while
/// blocking hostile allocations in fuzz tests).
pub const MAX_UPSCALE_PIXELS: usize = 512_000_000;
const OUT_TILE: usize = 256;
const TILE_HALO: usize = 6;

/// Parameters controlling local super-resolution upscaling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UpscaleParams {
    /// Target scale multiplier (`1.0..=4.0`).
    pub scale: f32,
    /// JPEG artifact & blockiness removal strength (`0.0..=1.0`).
    pub denoise_jpeg: f32,
    /// Adaptive halo-free sharpening (`0.0..=1.0`).
    pub sharpen: f32,
    /// High-frequency structure & texture fidelity (`0.0..=1.0`).
    pub preserve_detail: f32,
}

impl Default for UpscaleParams {
    fn default() -> Self {
        Self {
            scale: 2.0,
            denoise_jpeg: 0.35,
            sharpen: 0.40,
            preserve_detail: 0.70,
        }
    }
}

impl UpscaleParams {
    /// Builds clamped parameters from UI/command percentage sliders (`0..=100`).
    pub fn from_percent(scale: f32, denoise_jpeg_pct: f32, sharpen_pct: f32, preserve_detail_pct: f32) -> Self {
        let clamp_pct = |v: f32| if v.is_finite() { (v / 100.0).clamp(0.0, 1.0) } else { 0.0 };
        Self {
            scale: if scale.is_finite() { scale.clamp(1.0, 4.0) } else { 2.0 },
            denoise_jpeg: clamp_pct(denoise_jpeg_pct),
            sharpen: clamp_pct(sharpen_pct),
            preserve_detail: clamp_pct(preserve_detail_pct),
        }
    }
}

#[inline]
fn sinc(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-5 {
        return 1.0;
    }
    let px = std::f32::consts::PI * x;
    px.sin() / px
}

#[inline]
fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax >= 3.0 {
        0.0
    } else if ax < 1e-5 {
        1.0
    } else {
        sinc(x) * sinc(x / 3.0)
    }
}

#[inline]
fn sample_clamped(buf: &[f32], w: usize, h: usize, ch: usize, x: isize, y: isize, c: usize) -> f32 {
    if w == 0 || h == 0 || c >= ch {
        return 0.0;
    }
    let cx = x.clamp(0, (w - 1) as isize) as usize;
    let cy = y.clamp(0, (h - 1) as isize) as usize;
    buf.get((cy * w + cx) * ch + c).copied().unwrap_or(0.0)
}

#[inline]
fn patch_luma(buf: &[f32], w: usize, h: usize, ch: usize, alpha_ch: Option<usize>, x: isize, y: isize) -> f32 {
    if ch >= 3 && alpha_ch != Some(1) && alpha_ch != Some(2) {
        let r = sample_clamped(buf, w, h, ch, x, y, 0);
        let g = sample_clamped(buf, w, h, ch, x, y, 1);
        let b = sample_clamped(buf, w, h, ch, x, y, 2);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    } else {
        sample_clamped(buf, w, h, ch, x, y, 0)
    }
}

/// Edge-preserving bilateral + 8x8 DCT grid boundary deblocking over a local input patch.
fn deblock_patch(
    src: &[f32],
    dims: (usize, usize, usize),
    alpha_ch: Option<usize>,
    amount: f32,
    origin: (i32, i32),
) -> Vec<f32> {
    let (w, h, ch) = dims;
    let (global_x0, global_y0) = origin;
    let mut out = src.to_vec();
    if w == 0 || h == 0 || ch == 0 || amount <= 0.005 {
        return out;
    }
    let sigma_range = 0.025 + 0.095 * amount;
    let inv_two_sigma2 = 1.0 / (2.0 * sigma_range * sigma_range);
    let mix = (0.35 + 0.65 * amount).clamp(0.0, 1.0);

    for y in 0..h {
        let gy = global_y0 + y as i32;
        let on_h_grid = gy.rem_euclid(8) == 0 || gy.rem_euclid(8) == 7;
        for x in 0..w {
            let gx = global_x0 + x as i32;
            let on_v_grid = gx.rem_euclid(8) == 0 || gx.rem_euclid(8) == 7;
            let radius: isize = if on_h_grid || on_v_grid { 2 } else { 1 };
            let grid_boost = if on_h_grid || on_v_grid { 1.35 } else { 0.85 };

            let base = (y * w + x) * ch;
            let lc = patch_luma(src, w, h, ch, alpha_ch, x as isize, y as isize);

            let mut acc = [0.0f32; 8];
            let used_ch = ch.min(8);
            let mut w_sum = 0.0f32;

            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let dist2 = (dx * dx + dy * dy) as f32;
                    let spatial = (-dist2 / if radius > 1 { 2.4 } else { 1.4 }).exp();
                    let ln = patch_luma(src, w, h, ch, alpha_ch, x as isize + dx, y as isize + dy);
                    let dl = ln - lc;
                    let range = (-dl * dl * inv_two_sigma2 * grid_boost).exp();
                    let wgt = spatial * range;
                    w_sum += wgt;
                    for (c, item) in acc.iter_mut().enumerate().take(used_ch) {
                        *item += sample_clamped(src, w, h, ch, x as isize + dx, y as isize + dy, c) * wgt;
                    }
                }
            }
            if w_sum > 1e-6 {
                for (c, item) in acc.iter().enumerate().take(used_ch) {
                    if Some(c) == alpha_ch {
                        continue;
                    }
                    let orig = src.get(base + c).copied().unwrap_or(0.0);
                    let filtered = item / w_sum;
                    if let Some(dst) = out.get_mut(base + c) {
                        *dst = orig + (filtered - orig) * mix;
                    }
                }
            }
        }
    }
    out
}

/// Core edge-directed Lanczos-3 + overshoot clamp + detail sharpen over one destination tile.
#[allow(clippy::too_many_arguments)]
fn render_upscale_tile(
    patch: &[f32],
    patch_w: usize,
    patch_h: usize,
    patch_x0: i32,
    patch_y0: i32,
    src_w: usize,
    src_h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    tile_x0: usize,
    tile_y0: usize,
    tile_w: usize,
    tile_h: usize,
    dst_w: usize,
    dst_h: usize,
    params: &UpscaleParams,
) -> Vec<f32> {
    let mut out = vec![0.0f32; tile_w * tile_h * ch];
    if tile_w == 0 || tile_h == 0 || ch == 0 || src_w == 0 || src_h == 0 {
        return out;
    }
    let sx_scale = src_w as f32 / dst_w.max(1) as f32;
    let sy_scale = src_h as f32 / dst_h.max(1) as f32;
    let preserve = params.preserve_detail.clamp(0.0, 1.0);
    let sharpen = params.sharpen.clamp(0.0, 1.0);
    let max_x = (src_w - 1) as f32;
    let max_y = (src_h - 1) as f32;

    // Pass 1: Edge-steered Lanczos-3 with local extremum anti-ringing.
    for ty in 0..tile_h {
        let oy = tile_y0 + ty;
        let gy = ((oy as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, max_y);
        let ly = gy - patch_y0 as f32;
        let iy = ly.floor() as isize;
        let fy = ly - iy as f32;

        for tx in 0..tile_w {
            let ox = tile_x0 + tx;
            let gx = ((ox as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, max_x);
            let lx = gx - patch_x0 as f32;
            let ix = lx.floor() as isize;
            let fx = lx - ix as f32;

            // Local structure orientation around (ix, iy)
            let gxx = patch_luma(patch, patch_w, patch_h, ch, alpha_ch, ix + 1, iy)
                - patch_luma(patch, patch_w, patch_h, ch, alpha_ch, ix - 1, iy);
            let gyy = patch_luma(patch, patch_w, patch_h, ch, alpha_ch, ix, iy + 1)
                - patch_luma(patch, patch_w, patch_h, ch, alpha_ch, ix, iy - 1);
            let grad2 = gxx * gxx + gyy * gyy;
            let edge_strength = (grad2.sqrt() * 3.0).clamp(0.0, 1.0) * preserve;
            let (tx_dir, ty_dir) = if grad2 > 1e-6 {
                let inv = 1.0 / grad2.sqrt();
                (-gyy * inv, gxx * inv)
            } else {
                (0.0, 0.0)
            };

            let out_base = (ty * tile_w + tx) * ch;
            for c in 0..ch {
                let is_alpha = Some(c) == alpha_ch;
                let mut sum = 0.0f32;
                let mut w_sum = 0.0f32;
                let mut local_min = f32::INFINITY;
                let mut local_max = f32::NEG_INFINITY;

                let rad: isize = if is_alpha { 1 } else { 2 };
                for ky in -rad..=rad + 1 {
                    let dy = ky as f32 - fy;
                    let wy_base = if is_alpha {
                        (1.0 - dy.abs()).max(0.0)
                    } else {
                        lanczos3(dy)
                    };
                    if wy_base.abs() < 1e-6 {
                        continue;
                    }
                    for kx in -rad..=rad + 1 {
                        let dx = kx as f32 - fx;
                        let wx_base = if is_alpha {
                            (1.0 - dx.abs()).max(0.0)
                        } else {
                            lanczos3(dx)
                        };
                        if wx_base.abs() < 1e-6 {
                            continue;
                        }
                        let val = sample_clamped(patch, patch_w, patch_h, ch, ix + kx, iy + ky, c);
                        if (0..=1).contains(&kx) && (0..=1).contains(&ky) {
                            local_min = local_min.min(val);
                            local_max = local_max.max(val);
                        }
                        let mut w = wx_base * wy_base;
                        if !is_alpha && edge_strength > 0.02 {
                            // Align subtle directional support along dominant edge tangent
                            let proj = (dx * tx_dir + dy * ty_dir).abs();
                            let perp = (-dx * ty_dir + dy * tx_dir).abs();
                            let align = 1.0 + edge_strength * 0.28 * (1.0 - (perp - proj).clamp(0.0, 1.5) / 1.5);
                            w *= align;
                        }
                        sum += val * w;
                        w_sum += w;
                    }
                }
                let mut res = if w_sum.abs() > 1e-6 { sum / w_sum } else { local_min };
                if local_min.is_finite() && local_max.is_finite() {
                    let margin = if is_alpha { 0.0 } else { 0.08 * preserve };
                    res = res.clamp((local_min - margin).max(0.0), (local_max + margin).min(1.0));
                }
                if let Some(dst) = out.get_mut(out_base + c) {
                    *dst = res.clamp(0.0, 1.0);
                }
            }
        }
    }

    // Pass 2: Halo-free adaptive detail enhancement when sharpen > 0
    if sharpen > 0.01 && tile_w >= 3 && tile_h >= 3 {
        let base_pass = out.clone();
        let gain = sharpen * (0.35 + 0.55 * preserve);
        for y in 1..(tile_h - 1) {
            for x in 1..(tile_w - 1) {
                let idx = (y * tile_w + x) * ch;
                let lc = patch_luma(&base_pass, tile_w, tile_h, ch, alpha_ch, x as isize, y as isize);
                let l_avg = 0.25
                    * (patch_luma(&base_pass, tile_w, tile_h, ch, alpha_ch, x as isize - 1, y as isize)
                        + patch_luma(&base_pass, tile_w, tile_h, ch, alpha_ch, x as isize + 1, y as isize)
                        + patch_luma(&base_pass, tile_w, tile_h, ch, alpha_ch, x as isize, y as isize - 1)
                        + patch_luma(&base_pass, tile_w, tile_h, ch, alpha_ch, x as isize, y as isize + 1));
                let detail = lc - l_avg;
                // Avoid amplifying micro-noise in ultra-flat regions
                let coring = (detail.abs() * 28.0).clamp(0.0, 1.0);
                let delta = (detail * gain * coring).clamp(-0.18, 0.18);
                for c in 0..ch {
                    if Some(c) == alpha_ch {
                        continue;
                    }
                    if let (Some(orig), Some(dst)) = (base_pass.get(idx + c), out.get_mut(idx + c)) {
                        *dst = (*orig + delta).clamp(0.0, 1.0);
                    }
                }
            }
        }
    }

    out
}

/// Upscales an interleaved float pixel buffer (`src_w * src_h * ch`, values `0..=1`) in tiles.
#[allow(clippy::too_many_arguments)]
pub fn upscale_tiled(
    src: &[f32],
    src_w: usize,
    src_h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    dst_w: usize,
    dst_h: usize,
    params: &UpscaleParams,
) -> Result<Vec<f32>, String> {
    if src_w == 0 || src_h == 0 || ch == 0 || dst_w == 0 || dst_h == 0 {
        return Err("upscale dimensions and channel count must be positive".into());
    }
    let expected_src = src_w
        .checked_mul(src_h)
        .and_then(|n| n.checked_mul(ch))
        .ok_or_else(|| "source upscale buffer dimensions overflow".to_string())?;
    if src.len() < expected_src {
        return Err(format!("source buffer too short: expected {expected_src}, got {}", src.len()));
    }
    let dst_px = dst_w
        .checked_mul(dst_h)
        .ok_or_else(|| "destination upscale pixel count overflows".to_string())?;
    if dst_px > MAX_UPSCALE_PIXELS {
        return Err(format!("destination upscale exceeds {MAX_UPSCALE_PIXELS} pixels"));
    }
    let dst_len = dst_px
        .checked_mul(ch)
        .ok_or_else(|| "destination upscale buffer length overflows".to_string())?;

    let deblocked = if params.denoise_jpeg > 0.005 {
        Some(deblock_patch(src, (src_w, src_h, ch), alpha_ch, params.denoise_jpeg, (0, 0)))
    } else {
        None
    };
    let clean_src = deblocked.as_deref().unwrap_or(src);

    let tiles_x = dst_w.div_ceil(OUT_TILE);
    let tiles_y = dst_h.div_ceil(OUT_TILE);
    let tile_coords: Vec<(usize, usize)> = (0..tiles_y).flat_map(|ty| (0..tiles_x).map(move |tx| (tx, ty))).collect();

    let rendered = crate::par::map(tile_coords.len(), true, |idx| {
        let (tx, ty) = tile_coords[idx];
        let x0 = tx * OUT_TILE;
        let y0 = ty * OUT_TILE;
        let tw = (dst_w - x0).min(OUT_TILE);
        let th = (dst_h - y0).min(OUT_TILE);
        render_upscale_tile(
            clean_src,
            src_w,
            src_h,
            0,
            0,
            src_w,
            src_h,
            ch,
            alpha_ch,
            x0,
            y0,
            tw,
            th,
            dst_w,
            dst_h,
            params,
        )
    });

    let mut out = vec![0.0f32; dst_len];
    for (idx, tile_buf) in rendered.into_iter().enumerate() {
        let (tx, ty) = tile_coords[idx];
        let x0 = tx * OUT_TILE;
        let y0 = ty * OUT_TILE;
        let tw = (dst_w - x0).min(OUT_TILE);
        let th = (dst_h - y0).min(OUT_TILE);
        for row in 0..th {
            let src_start = row * tw * ch;
            let src_end = src_start + tw * ch;
            let dst_start = ((y0 + row) * dst_w + x0) * ch;
            let dst_end = dst_start + tw * ch;
            if let (Some(src_slice), Some(dst_slice)) = (tile_buf.get(src_start..src_end), out.get_mut(dst_start..dst_end)) {
                dst_slice.copy_from_slice(src_slice);
            }
        }
    }
    Ok(out)
}

/// Upscales a [`Surface`] bounded by `src_bounds` into a fresh `dst_w x dst_h` [`Surface`]
/// (anchored at `(0, 0)`) tile by tile without allocating a full-image float buffer.
pub fn upscale_surface(
    src: &Surface,
    src_bounds: Rect,
    dst_w: u32,
    dst_h: u32,
    params: &UpscaleParams,
) -> Result<Surface, String> {
    if src_bounds.is_empty() || dst_w == 0 || dst_h == 0 {
        return Err("upscale surface requires non-empty source and destination bounds".into());
    }
    let dst_px = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .ok_or_else(|| "upscale surface size overflow".to_string())?;
    if dst_px > MAX_UPSCALE_PIXELS {
        return Err(format!("upscale surface exceeds {MAX_UPSCALE_PIXELS} pixel limit"));
    }

    let fmt = src.format();
    let ch = fmt.channels();
    let alpha_ch = fmt.alpha.then(|| ch.saturating_sub(1));
    let sw = src_bounds.width() as usize;
    let sh = src_bounds.height() as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let sx_scale = sw as f32 / dw as f32;
    let sy_scale = sh as f32 / dh as f32;

    let tiles_x = dw.div_ceil(OUT_TILE);
    let tiles_y = dh.div_ceil(OUT_TILE);
    let tile_coords: Vec<(usize, usize)> = (0..tiles_y).flat_map(|ty| (0..tiles_x).map(move |tx| (tx, ty))).collect();

    let results = crate::par::map(tile_coords.len(), true, |idx| {
        let (tx, ty) = tile_coords[idx];
        let x0 = tx * OUT_TILE;
        let y0 = ty * OUT_TILE;
        let tw = (dw - x0).min(OUT_TILE);
        let th = (dh - y0).min(OUT_TILE);

        let min_sx = (((x0 as f32 + 0.5) * sx_scale - 0.5).floor() as i32 - TILE_HALO as i32).max(0);
        let min_sy = (((y0 as f32 + 0.5) * sy_scale - 0.5).floor() as i32 - TILE_HALO as i32).max(0);
        let max_sx = ((((x0 + tw - 1) as f32 + 0.5) * sx_scale - 0.5).ceil() as i32 + 1 + TILE_HALO as i32).min(sw as i32);
        let max_sy = ((((y0 + th - 1) as f32 + 0.5) * sy_scale - 0.5).ceil() as i32 + 1 + TILE_HALO as i32).min(sh as i32);

        let patch_rect = Rect::new(
            src_bounds.x0 + min_sx,
            src_bounds.y0 + min_sy,
            src_bounds.x0 + max_sx.max(min_sx + 1),
            src_bounds.y0 + max_sy.max(min_sy + 1),
        );
        let pw = patch_rect.width() as usize;
        let ph = patch_rect.height() as usize;
        let mut raw_patch = Vec::new();
        src.read_region_into(patch_rect, &mut raw_patch);

        let clean_patch = if params.denoise_jpeg > 0.005 {
            deblock_patch(&raw_patch, (pw, ph, ch), alpha_ch, params.denoise_jpeg, (min_sx, min_sy))
        } else {
            raw_patch
        };

        let tile_out = render_upscale_tile(
            &clean_patch,
            pw,
            ph,
            min_sx,
            min_sy,
            sw,
            sh,
            ch,
            alpha_ch,
            x0,
            y0,
            tw,
            th,
            dw,
            dh,
            params,
        );
        let out_rect = Rect::new(x0 as i32, y0 as i32, (x0 + tw) as i32, (y0 + th) as i32);
        (out_rect, tile_out)
    });

    let mut out = Surface::new(fmt);
    for (tile_rect, tile_data) in results {
        out.write_region(tile_rect, &tile_data);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use talos_photoshop_color::{PixelFormat, SampleType};

    #[test]
    fn upscale_tiled_produces_expected_2x_and_4x_shapes_without_panics() {
        let src = [0.25f32, 0.5, 0.75, 1.0].repeat(8 * 8);
        let p2 = UpscaleParams::from_percent(2.0, 30.0, 45.0, 75.0);
        let out2 = upscale_tiled(&src, 8, 8, 4, Some(3), 16, 16, &p2).unwrap();
        assert_eq!(out2.len(), 16 * 16 * 4);
        assert!(out2.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));

        let p4 = UpscaleParams::from_percent(4.0, 50.0, 60.0, 80.0);
        let out4 = upscale_tiled(&src, 8, 8, 4, Some(3), 32, 32, &p4).unwrap();
        assert_eq!(out4.len(), 32 * 32 * 4);

        // Hostile inputs return Err instead of panicking
        assert!(upscale_tiled(&src, 0, 8, 4, Some(3), 16, 16, &p2).is_err());
        assert!(upscale_tiled(&[0.0], 8, 8, 4, Some(3), 16, 16, &p2).is_err());
        assert!(upscale_tiled(&src, 8, 8, 4, Some(3), 1_000_000, 1_000_000, &p2).is_err());
    }

    #[test]
    fn upscale_jpeg_deblock_smooths_8x8_step_seams() {
        let (w, h) = (16usize, 16usize);
        let mut img = vec![0.0f32; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 8 { 0.42 } else { 0.46 };
                let idx = (y * w + x) * 3;
                img[idx] = v;
                img[idx + 1] = v;
                img[idx + 2] = v;
            }
        }
        let deblocked = deblock_patch(&img, (w, h, 3), None, 1.0, (0, 0));
        let seam_diff_before = (img[(4 * w + 8) * 3] - img[(4 * w + 7) * 3]).abs();
        let seam_diff_after = (deblocked[(4 * w + 8) * 3] - deblocked[(4 * w + 7) * 3]).abs();
        assert!(seam_diff_after < seam_diff_before, "expected smoothed 8x8 seam: {seam_diff_after} vs {seam_diff_before}");
    }

    #[test]
    fn upscale_surface_handles_multi_bit_depth() {
        for st in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let fmt = PixelFormat::RGBA8.with_sample(st);
            let mut surf = Surface::new(fmt);
            surf.fill_rect(Rect::new(0, 0, 12, 10), &[0.2, 0.4, 0.8, 1.0]);
            let up = upscale_surface(&surf, Rect::new(0, 0, 12, 10), 24, 20, &UpscaleParams::default()).unwrap();
            assert_eq!(up.format(), fmt);
            let px = up.pixel(12, 10);
            assert!((px[0] - 0.2).abs() < 0.03 && (px[2] - 0.8).abs() < 0.03 && (px[3] - 1.0).abs() < 0.02);
        }
    }
}
