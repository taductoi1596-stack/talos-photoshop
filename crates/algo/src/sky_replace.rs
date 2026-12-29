//! Clean-room Sky Replacement synthesis, sky placement/grading, and foreground lighting & color
//! harmonization helpers (`edit.skyReplacement`).
//!
//! Sky segmentation itself reuses [`crate::segment::sky::select_sky`] and guided-filter refinement
//! in [`crate::matting`]. This module provides:
//! - Deterministic clean-room sky presets (`clearBlue`, `goldenSunset`, `dramaticStorm`, `twilight`,
//!   `pastelDawn`, `starryNight`), rendered procedurally with multi-octave cloud wisps & sun/stars;
//! - Custom sky image scaling, horizontal flip, horizon shift, brightness & temperature grading;
//! - Foreground exposure & ambient sky color harmonization outputs for non-destructive group layers.

/// Built-in procedural clean-room sky presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkyPreset {
    ClearBlue,
    GoldenSunset,
    DramaticStorm,
    Twilight,
    PastelDawn,
    StarryNight,
}

impl SkyPreset {
    pub const ALL: [Self; 6] = [
        Self::ClearBlue,
        Self::GoldenSunset,
        Self::DramaticStorm,
        Self::Twilight,
        Self::PastelDawn,
        Self::StarryNight,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ClearBlue => "clearBlue",
            Self::GoldenSunset => "goldenSunset",
            Self::DramaticStorm => "dramaticStorm",
            Self::Twilight => "twilight",
            Self::PastelDawn => "pastelDawn",
            Self::StarryNight => "starryNight",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClearBlue => "Clear Blue Sky",
            Self::GoldenSunset => "Golden Sunset",
            Self::DramaticStorm => "Dramatic Storm",
            Self::Twilight => "Twilight Dusk",
            Self::PastelDawn => "Pastel Dawn",
            Self::StarryNight => "Starry Night",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "clearblue" | "clear_blue" | "clear" | "blue" => Some(Self::ClearBlue),
            "goldensunset" | "golden_sunset" | "sunset" | "golden" => Some(Self::GoldenSunset),
            "dramaticstorm" | "dramatic_storm" | "storm" | "dramatic" => Some(Self::DramaticStorm),
            "twilight" | "dusk" => Some(Self::Twilight),
            "pasteldawn" | "pastel_dawn" | "dawn" | "pastel" => Some(Self::PastelDawn),
            "starrynight" | "starry_night" | "night" | "stars" => Some(Self::StarryNight),
            _ => None,
        }
    }
}

/// Parameters controlling sky rendering, mask edge refinement, and foreground match.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyReplaceParams {
    pub preset: SkyPreset,
    /// `-1.0..=1.0`
    pub brightness: f32,
    /// `-1.0..=1.0` (negative = cooler/blue, positive = warmer/amber)
    pub temperature: f32,
    /// `0.5..=3.0` (`1.0` = 100%)
    pub scale: f32,
    /// Horizontal pan fraction `-1.0..=1.0`
    pub offset_x: f32,
    /// Vertical horizon shift fraction `-1.0..=1.0`
    pub offset_y: f32,
    pub flip: bool,
    /// `-100.0..=100.0` mask boundary expansion/contraction
    pub shift_edge: f32,
    /// `0.0..=100.0` edge softness/feathering
    pub fade_edge: f32,
    /// `0.0..=1.0` foreground lighting intensity match
    pub foreground_lighting: f32,
    /// `0.0..=1.0` foreground ambient color temperature match
    pub foreground_color: f32,
}

impl Default for SkyReplaceParams {
    fn default() -> Self {
        Self {
            preset: SkyPreset::ClearBlue,
            brightness: 0.0,
            temperature: 0.0,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            flip: false,
            shift_edge: 0.0,
            fade_edge: 25.0,
            foreground_lighting: 0.45,
            foreground_color: 0.45,
        }
    }
}

/// Average RGB and luminance summary of a replacement sky (used for foreground harmonization).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyAmbient {
    pub rgb: [f32; 3],
    pub luma: f32,
}

#[inline]
fn hash2(x: i32, y: i32) -> f32 {
    let mut n = x.wrapping_mul(374_761_393).wrapping_add(y.wrapping_mul(668_265_263));
    n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    let u = ((n ^ (n >> 16)) as u32) & 0x00ff_ffff;
    u as f32 / 16_777_215.0
}

#[inline]
fn smooth_noise(x: f32, y: f32) -> f32 {
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let xf = x - xi as f32;
    let yf = y - yi as f32;
    let ux = xf * xf * (3.0 - 2.0 * xf);
    let uy = yf * yf * (3.0 - 2.0 * yf);
    let n00 = hash2(xi, yi);
    let n10 = hash2(xi + 1, yi);
    let n01 = hash2(xi, yi + 1);
    let n11 = hash2(xi + 1, yi + 1);
    let nx0 = n00 + (n10 - n00) * ux;
    let nx1 = n01 + (n11 - n01) * ux;
    nx0 + (nx1 - nx0) * uy
}

fn fbm(mut x: f32, mut y: f32) -> f32 {
    let mut sum = 0.0f32;
    let mut amp = 0.5f32;
    for _ in 0..4 {
        sum += amp * smooth_noise(x, y);
        x = x * 2.03 + 11.7;
        y = y * 2.07 + 7.3;
        amp *= 0.5;
    }
    sum.clamp(0.0, 1.0)
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

#[inline]
fn grade_sky_rgb(rgb: [f32; 3], brightness: f32, temperature: f32) -> [f32; 3] {
    let b_shift = brightness.clamp(-1.0, 1.0) * 0.45;
    let b_gain = if brightness >= 0.0 { 1.0 + brightness * 0.35 } else { 1.0 + brightness * 0.5 };
    let t = temperature.clamp(-1.0, 1.0) * 0.22;
    [
        ((rgb[0] * b_gain + b_shift) + t).clamp(0.0, 1.0),
        ((rgb[1] * b_gain + b_shift) + t * 0.20).clamp(0.0, 1.0),
        ((rgb[2] * b_gain + b_shift) - t).clamp(0.0, 1.0),
    ]
}

/// Renders one of the 6 clean-room procedural sky presets at `w x h` RGBA (`0..=1`).
pub fn render_preset_sky(w: usize, h: usize, params: &SkyReplaceParams) -> Vec<f32> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let scale = params.scale.clamp(0.5, 3.0);
    let mut out = Vec::with_capacity(w * h * 4);

    let (zenith, mid, horizon, cloud_bright, cloud_shadow, sun_pos, sun_col, stars) = match params.preset {
        SkyPreset::ClearBlue => (
            [0.14, 0.42, 0.85],
            [0.36, 0.65, 0.94],
            [0.74, 0.88, 0.98],
            [0.99, 0.99, 1.00],
            [0.64, 0.77, 0.90],
            [0.74, 0.26],
            [1.00, 0.97, 0.86],
            false,
        ),
        SkyPreset::GoldenSunset => (
            [0.18, 0.24, 0.52],
            [0.72, 0.42, 0.44],
            [0.99, 0.74, 0.36],
            [1.00, 0.88, 0.68],
            [0.54, 0.34, 0.44],
            [0.52, 0.74],
            [1.00, 0.92, 0.65],
            false,
        ),
        SkyPreset::DramaticStorm => (
            [0.13, 0.16, 0.22],
            [0.24, 0.28, 0.36],
            [0.44, 0.48, 0.55],
            [0.70, 0.73, 0.78],
            [0.15, 0.17, 0.22],
            [0.28, 0.65],
            [0.86, 0.88, 0.94],
            false,
        ),
        SkyPreset::Twilight => (
            [0.08, 0.11, 0.28],
            [0.28, 0.22, 0.48],
            [0.84, 0.46, 0.46],
            [0.88, 0.62, 0.66],
            [0.20, 0.18, 0.36],
            [0.64, 0.82],
            [0.98, 0.66, 0.48],
            false,
        ),
        SkyPreset::PastelDawn => (
            [0.42, 0.60, 0.86],
            [0.78, 0.68, 0.84],
            [0.98, 0.82, 0.76],
            [1.00, 0.95, 0.92],
            [0.76, 0.72, 0.84],
            [0.32, 0.72],
            [1.00, 0.94, 0.88],
            false,
        ),
        SkyPreset::StarryNight => (
            [0.02, 0.03, 0.10],
            [0.05, 0.08, 0.20],
            [0.12, 0.18, 0.32],
            [0.24, 0.30, 0.44],
            [0.04, 0.06, 0.14],
            [0.72, 0.24],
            [0.94, 0.96, 1.00],
            true,
        ),
    };

    for y in 0..h {
        let v_raw = (y as f32 + 0.5) / h as f32;
        let v = ((v_raw - 0.5) / scale + 0.5 - params.offset_y * 0.5).clamp(0.0, 1.0);
        let grad = if v < 0.55 {
            lerp_rgb(zenith, mid, v / 0.55)
        } else {
            lerp_rgb(mid, horizon, (v - 0.55) / 0.45)
        };

        for x in 0..w {
            let mut u_raw = (x as f32 + 0.5) / w as f32;
            if params.flip {
                u_raw = 1.0 - u_raw;
            }
            let u = (u_raw - 0.5) / scale + 0.5 - params.offset_x * 0.5;

            let mut rgb = grad;

            // Sun / Moon radial atmospheric glow
            let dx_s = (u - sun_pos[0]) * 1.4;
            let dy_s = v - sun_pos[1];
            let dist_s = (dx_s * dx_s + dy_s * dy_s).sqrt();
            let halo = (-dist_s * if stars { 9.5 } else { 4.2 }).exp();
            let core = if stars {
                ((-dist_s * 55.0).exp() * 0.9).min(0.95)
            } else {
                ((-dist_s * 18.0).exp() * 0.55).min(0.65)
            };
            rgb = lerp_rgb(rgb, sun_col, (halo * 0.45 + core).clamp(0.0, 0.95));

            // Cloud layer wisps
            let cloud_n = fbm(u * 4.2 + 2.1, v * 7.5 + 0.4);
            let cloud_density = match params.preset {
                SkyPreset::DramaticStorm => ((cloud_n - 0.34) * 2.2).clamp(0.0, 1.0),
                SkyPreset::StarryNight => ((cloud_n - 0.62) * 2.0).clamp(0.0, 0.55),
                SkyPreset::ClearBlue => ((cloud_n - 0.56) * 2.3).clamp(0.0, 0.72),
                _ => ((cloud_n - 0.46) * 2.1).clamp(0.0, 0.88),
            };
            if cloud_density > 0.005 {
                let shade = fbm(u * 4.2 + 2.18, v * 7.5 + 0.55);
                let c_lit = lerp_rgb(cloud_shadow, cloud_bright, shade.clamp(0.0, 1.0));
                rgb = lerp_rgb(rgb, c_lit, cloud_density * (0.45 + 0.45 * (1.0 - v * 0.4)));
            }

            if stars && cloud_density < 0.25 {
                let h_star = hash2((x as i32) / 2, (y as i32) / 2);
                if h_star > 0.9965 && (x % 2 == 0 && y % 2 == 0) {
                    let twinkle = ((h_star - 0.9965) / 0.0035).clamp(0.25, 1.0) * (1.0 - v * 0.65);
                    rgb = lerp_rgb(rgb, [0.98, 0.99, 1.0], twinkle);
                }
            }

            let graded = grade_sky_rgb(rgb, params.brightness, params.temperature);
            out.push(graded[0]);
            out.push(graded[1]);
            out.push(graded[2]);
            out.push(1.0);
        }
    }

    out
}

/// Resamples a custom sky RGBA image into `(out_w, out_h)` with `scale`, `flip`, offsets,
/// `brightness`, and `temperature`.
pub fn place_and_grade_sky(
    src_rgba: &[f32],
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
    params: &SkyReplaceParams,
) -> Result<Vec<f32>, String> {
    if src_w == 0 || src_h == 0 || out_w == 0 || out_h == 0 {
        return Err("custom sky placement requires non-zero dimensions".into());
    }
    let need = src_w.saturating_mul(src_h).saturating_mul(4);
    if src_rgba.len() < need {
        return Err("custom sky RGBA buffer shorter than dimensions".into());
    }
    let scale = params.scale.clamp(0.5, 3.0);
    let mut out = Vec::with_capacity(out_w * out_h * 4);

    let sample_bilerp = |u: f32, v: f32| -> [f32; 4] {
        let sx = (u.clamp(0.0, 1.0) * (src_w - 1) as f32).clamp(0.0, (src_w - 1) as f32);
        let sy = (v.clamp(0.0, 1.0) * (src_h - 1) as f32).clamp(0.0, (src_h - 1) as f32);
        let x0 = sx.floor() as usize;
        let y0 = sy.floor() as usize;
        let x1 = (x0 + 1).min(src_w - 1);
        let y1 = (y0 + 1).min(src_h - 1);
        let fx = sx - x0 as f32;
        let fy = sy - y0 as f32;

        let idx = |px: usize, py: usize| (py * src_w + px) * 4;
        let mut res = [0.0f32; 4];
        for (c, item) in res.iter_mut().enumerate() {
            let v00 = src_rgba.get(idx(x0, y0) + c).copied().unwrap_or(0.0);
            let v10 = src_rgba.get(idx(x1, y0) + c).copied().unwrap_or(0.0);
            let v01 = src_rgba.get(idx(x0, y1) + c).copied().unwrap_or(0.0);
            let v11 = src_rgba.get(idx(x1, y1) + c).copied().unwrap_or(0.0);
            let top = v00 + (v10 - v00) * fx;
            let bot = v01 + (v11 - v01) * fx;
            *item = top + (bot - top) * fy;
        }
        res
    };

    for y in 0..out_h {
        let v_raw = (y as f32 + 0.5) / out_h as f32;
        let v = (v_raw - 0.5) / scale + 0.5 - params.offset_y * 0.5;
        for x in 0..out_w {
            let mut u_raw = (x as f32 + 0.5) / out_w as f32;
            if params.flip {
                u_raw = 1.0 - u_raw;
            }
            let u = (u_raw - 0.5) / scale + 0.5 - params.offset_x * 0.5;
            let s = sample_bilerp(u, v);
            let graded = grade_sky_rgb([s[0], s[1], s[2]], params.brightness, params.temperature);
            out.push(graded[0]);
            out.push(graded[1]);
            out.push(graded[2]);
            out.push(s[3].clamp(0.0, 1.0));
        }
    }
    Ok(out)
}

/// Summarizes ambient lighting & color from a generated or placed sky buffer.
pub fn compute_sky_ambient_stats(sky_rgba: &[f32], w: usize, h: usize) -> SkyAmbient {
    if w == 0 || h == 0 || sky_rgba.len() < w * h * 4 {
        return SkyAmbient {
            rgb: [0.55, 0.72, 0.90],
            luma: 0.70,
        };
    }
    let mut sum = [0.0f64; 3];
    let mut w_sum = 0.0f64;
    let step = ((w * h) / 4096).max(1);
    for (idx, px) in sky_rgba.chunks_exact(4).enumerate().step_by(step) {
        let y = idx / w;
        // Weight horizon band slightly higher for believable foreground color bounce
        let row_wt = 0.6 + 0.8 * (y as f64 / h.max(1) as f64);
        sum[0] += px[0] as f64 * row_wt;
        sum[1] += px[1] as f64 * row_wt;
        sum[2] += px[2] as f64 * row_wt;
        w_sum += row_wt;
    }
    if w_sum <= 1e-6 {
        return SkyAmbient {
            rgb: [0.55, 0.72, 0.90],
            luma: 0.70,
        };
    }
    let rgb = [
        (sum[0] / w_sum) as f32,
        (sum[1] / w_sum) as f32,
        (sum[2] / w_sum) as f32,
    ];
    let luma = (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).clamp(0.05, 0.95);
    SkyAmbient { rgb, luma }
}

/// Computes non-destructive foreground harmonization layer RGBA & foreground alpha mask (`1.0 - sky`).
///
/// The returned RGBA buffer adjusts foreground brightness & ambient hue toward `ambient` proportional
/// to `lighting` and `color` (`0..=1`), ready to sit inside the `"Sky Replacement"` group layer!
pub fn harmonize_foreground(
    orig_rgba: &[f32],
    sky_mask: &[f32],
    ambient: SkyAmbient,
    w: usize,
    h: usize,
    lighting: f32,
    color: f32,
) -> (Vec<f32>, Vec<f32>) {
    let n = w.saturating_mul(h);
    let mut fg_rgba = Vec::with_capacity(n * 4);
    let mut fg_mask = Vec::with_capacity(n);
    let l_amt = lighting.clamp(0.0, 1.0);
    let c_amt = color.clamp(0.0, 1.0);

    // Measure current foreground mean luminance to avoid over-darkening/over-exposing
    let mut fg_luma_sum = 0.0f64;
    let mut fg_w_sum = 0.0f64;
    for i in 0..n {
        let base = i * 4;
        let sm = sky_mask.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let fg_w = ((1.0 - sm) * orig_rgba.get(base + 3).copied().unwrap_or(0.0)) as f64;
        if fg_w > 0.05 {
            let r = orig_rgba.get(base).copied().unwrap_or(0.0) as f64;
            let g = orig_rgba.get(base + 1).copied().unwrap_or(0.0) as f64;
            let b = orig_rgba.get(base + 2).copied().unwrap_or(0.0) as f64;
            fg_luma_sum += (0.2126 * r + 0.7152 * g + 0.0722 * b) * fg_w;
            fg_w_sum += fg_w;
        }
    }
    let fg_luma = if fg_w_sum > 1e-4 {
        (fg_luma_sum / fg_w_sum) as f32
    } else {
        0.5
    };
    let target_luma = fg_luma + (ambient.luma - fg_luma) * (0.45 * l_amt);
    let exposure_gain = if fg_luma > 0.02 {
        (target_luma / fg_luma).clamp(0.65, 1.55)
    } else {
        1.0
    };

    for i in 0..n {
        let base = i * 4;
        let r = orig_rgba.get(base).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let g = orig_rgba.get(base + 1).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let b = orig_rgba.get(base + 2).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let a = orig_rgba.get(base + 3).copied().unwrap_or(1.0).clamp(0.0, 1.0);
        let sm = sky_mask.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        let inv = (1.0 - sm).clamp(0.0, 1.0);

        let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        // Highlight & deep shadow protection curve
        let mid_wt = 1.0 - (2.0 * lum - 1.0).powi(4);
        let eff_gain = 1.0 + (exposure_gain - 1.0) * mid_wt;

        let lr = (r * eff_gain).clamp(0.0, 1.0);
        let lg = (g * eff_gain).clamp(0.0, 1.0);
        let lb = (b * eff_gain).clamp(0.0, 1.0);

        // Ambient sky tint in soft-light / multiply-blend fashion
        let tint_mix = c_amt * 0.42;
        let cr = lr + ((lr * ambient.rgb[0] * 1.45).clamp(0.0, 1.0) - lr) * tint_mix;
        let cg = lg + ((lg * ambient.rgb[1] * 1.45).clamp(0.0, 1.0) - lg) * tint_mix;
        let cb = lb + ((lb * ambient.rgb[2] * 1.45).clamp(0.0, 1.0) - lb) * tint_mix;

        fg_rgba.push(cr.clamp(0.0, 1.0));
        fg_rgba.push(cg.clamp(0.0, 1.0));
        fg_rgba.push(cb.clamp(0.0, 1.0));
        fg_rgba.push(a);
        fg_mask.push(inv);
    }

    (fg_rgba, fg_mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sky_presets_parse_and_render_distinctly() {
        for p in SkyPreset::ALL {
            assert_eq!(SkyPreset::from_id(p.id()), Some(p));
        }
        let p_blue = SkyReplaceParams {
            preset: SkyPreset::ClearBlue,
            ..Default::default()
        };
        let p_sunset = SkyReplaceParams {
            preset: SkyPreset::GoldenSunset,
            ..Default::default()
        };
        let blue = render_preset_sky(32, 24, &p_blue);
        let sunset = render_preset_sky(32, 24, &p_sunset);
        assert_eq!(blue.len(), 32 * 24 * 4);
        assert!(blue.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        // Sunset has significantly warmer horizon than ClearBlue
        let a_blue = compute_sky_ambient_stats(&blue, 32, 24);
        let a_sun = compute_sky_ambient_stats(&sunset, 32, 24);
        assert!(a_sun.rgb[0] > a_blue.rgb[0] + 0.10);
        assert!(a_blue.rgb[2] > a_sun.rgb[2] + 0.10);
    }

    #[test]
    fn custom_sky_and_foreground_harmonization_respect_masks() {
        let custom = [0.9f32, 0.4, 0.2, 1.0].repeat(8 * 8);
        let p = SkyReplaceParams {
            temperature: 0.4,
            flip: true,
            ..Default::default()
        };
        let placed = place_and_grade_sky(&custom, 8, 8, 16, 12, &p).unwrap();
        assert_eq!(placed.len(), 16 * 12 * 4);
        let ambient = compute_sky_ambient_stats(&placed, 16, 12);

        let orig = [0.5f32, 0.5, 0.5, 1.0].repeat(16 * 12);
        let mut sky_mask = vec![0.0f32; 16 * 12];
        for y in 0..6 {
            for x in 0..16 {
                sky_mask[y * 16 + x] = 1.0;
            }
        }
        let (fg_rgba, fg_mask) = harmonize_foreground(&orig, &sky_mask, ambient, 16, 12, 0.8, 0.9);
        assert_eq!(fg_rgba.len(), 16 * 12 * 4);
        // Top half (sky) has foreground mask 0.0, bottom half has 1.0
        assert_eq!(fg_mask[16], 0.0);
        assert_eq!(fg_mask[8 * 16 + 4], 1.0);
        // Warm sunset sky warms red channel over blue channel in foreground
        let bot = (8 * 16 + 4) * 4;
        assert!(fg_rgba[bot] > fg_rgba[bot + 2]);
    }
}
