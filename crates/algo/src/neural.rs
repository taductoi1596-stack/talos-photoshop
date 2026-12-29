//! Clean-room CPU implementations for **Neural Filters Gallery** (Stage 5 Photoshop 2027 parity):
//!
//! 1. **Skin Smoothing**: Wavelet/bilateral frequency separation that evens skin tonal blotches
//!    while preserving sharp skin pores, eyelashes, hair, and fine detail.
//! 2. **Depth Blur**: Single-image relative depth estimation + Click-to-Focus (`focus_x`, `focus_y`)
//!    3D lens Bokeh defocus with optical highlight bloom, atmospheric depth haze, warmth, and grain.
//! 3. **Colorize**: Luminance-guided structural colorization of grayscale or faded photos with
//!    color balance (`cyan_red`, `magenta_green`, `yellow_blue`, `saturation`) & scene profiles.
//! 4. **Style Transfer**: Bridges [`crate::restyle`] artistic presets cleanly inside the same stack.

use serde::{Deserialize, Serialize};

use talos_photoshop_geom::Rect;
use talos_photoshop_raster::Surface;

use crate::restyle::{RestyleParams, infer_preset, mix_restyle, stylize_local};

pub const MAX_NEURAL_PIXELS: usize = 40_000_000;

/// Scene tone prior for [`ColorizeParams`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ColorizeProfile {
    #[default]
    Auto,
    Portrait,
    Landscape,
    VintageFilm,
}

impl ColorizeProfile {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Portrait, Self::Landscape, Self::VintageFilm];

    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
            Self::VintageFilm => "vintageFilm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto Color",
            Self::Portrait => "Warm Portrait",
            Self::Landscape => "Natural Landscape",
            Self::VintageFilm => "Vintage Film",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "portrait" => Some(Self::Portrait),
            "landscape" => Some(Self::Landscape),
            "vintagefilm" | "vintage_film" | "vintage" => Some(Self::VintageFilm),
            _ => None,
        }
    }
}

/// Neural Filter 1: Skin Smoothing (frequency separation keeping pores & edges).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkinSmoothingParams {
    pub enabled: bool,
    /// Spatial bilateral smoothing radius / blur (`0..=100`).
    pub blur: f32,
    /// Tonal smoothness intensity (`-100..=100`).
    pub smoothness: f32,
    /// Retention of crisp pores & fine skin micro-texture (`0..=100`).
    pub preserve_pores: f32,
    /// Weight toward natural YCbCr skin gamut (`true`) vs uniform smoothing (`false`).
    pub skin_mask_only: bool,
}

impl Default for SkinSmoothingParams {
    fn default() -> Self {
        Self {
            enabled: false,
            blur: 50.0,
            smoothness: 35.0,
            preserve_pores: 75.0,
            skin_mask_only: true,
        }
    }
}

/// Neural Filter 2: Depth Blur (3D lens Bokeh with Click-to-Focus).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DepthBlurParams {
    pub enabled: bool,
    /// Bokeh defocus blur strength (`0..=100`).
    pub blur: f32,
    /// Normalized Click-to-Focus X (`0..=1`).
    pub focus_x: f32,
    /// Normalized Click-to-Focus Y (`0..=1`).
    pub focus_y: f32,
    /// Manual focal depth override (`0..=100`) when `use_focus_point == false`.
    pub focal_distance: f32,
    /// Depth-of-field width (`0..=100`).
    pub focal_range: f32,
    /// Sample focus plane from `(focus_x, focus_y)` depth (`true`) vs `focal_distance` slider (`false`).
    pub use_focus_point: bool,
    /// Distant atmospheric haze (`0..=100`).
    pub haze: f32,
    /// Color warmth shift (`-50..=50`).
    pub temperature: f32,
    /// Exposure brightness adjustment (`-50..=50`).
    pub brightness: f32,
    /// Organic photographic film grain (`0..=100`).
    pub grain: f32,
}

impl Default for DepthBlurParams {
    fn default() -> Self {
        Self {
            enabled: false,
            blur: 50.0,
            focus_x: 0.5,
            focus_y: 0.45,
            focal_distance: 25.0,
            focal_range: 25.0,
            use_focus_point: true,
            haze: 0.0,
            temperature: 0.0,
            brightness: 0.0,
            grain: 10.0,
        }
    }
}

/// Neural Filter 3: Colorize (monochrome / faded photo colorization).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ColorizeParams {
    pub enabled: bool,
    pub profile: ColorizeProfile,
    /// Overall blend intensity (`0..=100`).
    pub strength: f32,
    /// Output saturation multiplier (`0..=200`).
    pub saturation: f32,
    /// Color balance shifts (`-100..=100`).
    pub cyan_red: f32,
    pub magenta_green: f32,
    pub yellow_blue: f32,
}

impl Default for ColorizeParams {
    fn default() -> Self {
        Self {
            enabled: false,
            profile: ColorizeProfile::Auto,
            strength: 85.0,
            saturation: 110.0,
            cyan_red: 0.0,
            magenta_green: 0.0,
            yellow_blue: 0.0,
        }
    }
}

/// Neural Filter 4: Artistic Style Transfer inside the Neural Filters Gallery.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NeuralStyleParams {
    pub enabled: bool,
    pub prompt: String,
    pub style_strength: f32,
    pub preserve_color: f32,
    pub preserve_detail: f32,
}

impl Default for NeuralStyleParams {
    fn default() -> Self {
        Self {
            enabled: false,
            prompt: "Painterly oil style".to_string(),
            style_strength: 65.0,
            preserve_color: 40.0,
            preserve_detail: 60.0,
        }
    }
}

/// Neural Filter 5: Smart Portrait (portrait lighting direction, warmth/expression & facial age microcontrast).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SmartPortraitParams {
    pub enabled: bool,
    pub happiness: f32,
    pub facial_age: f32,
    pub light_direction: f32,
}

impl Default for SmartPortraitParams {
    fn default() -> Self {
        Self {
            enabled: false,
            happiness: 25.0,
            facial_age: 0.0,
            light_direction: 20.0,
        }
    }
}

/// Neural Filter 6: Makeup Transfer (chroma-selective lip/cheek warmth, eye contrast & skin glow).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MakeupTransferParams {
    pub enabled: bool,
    pub lip_warmth: f32,
    pub eye_contrast: f32,
    pub skin_glow: f32,
}

impl Default for MakeupTransferParams {
    fn default() -> Self {
        Self {
            enabled: false,
            lip_warmth: 45.0,
            eye_contrast: 35.0,
            skin_glow: 30.0,
        }
    }
}

/// Neural Filter 7: Landscape Mixer (seasonal & time-of-day atmospheric grading).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LandscapeMixerParams {
    pub enabled: bool,
    pub sunset: f32,
    pub autumn: f32,
    pub winter: f32,
    pub spring: f32,
}

impl Default for LandscapeMixerParams {
    fn default() -> Self {
        Self {
            enabled: false,
            sunset: 50.0,
            autumn: 0.0,
            winter: 0.0,
            spring: 0.0,
        }
    }
}

/// Neural Filter 8: Harmonization (matches foreground tone, warmth, tint & luminance to background).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HarmonizationParams {
    pub enabled: bool,
    pub strength: f32,
    pub warmth: f32,
    pub tint: f32,
    pub brightness: f32,
}

impl Default for HarmonizationParams {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 75.0,
            warmth: 10.0,
            tint: 0.0,
            brightness: 0.0,
        }
    }
}

/// Neural Filter 9: Color Transfer (cinematic palette transfer with separate chroma/luma controls).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ColorTransferParams {
    pub enabled: bool,
    pub preset: u8,
    pub color_strength: f32,
    pub luminance_strength: f32,
}

impl Default for ColorTransferParams {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: 0,
            color_strength: 75.0,
            luminance_strength: 35.0,
        }
    }
}

/// Neural Filter 10: Super Zoom (center detail upscale + edge sharpening + JPEG noise cleanup).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SuperZoomParams {
    pub enabled: bool,
    pub zoom: f32,
    pub enhance_details: f32,
    pub remove_jpeg_noise: f32,
    pub sharpen: f32,
}

impl Default for SuperZoomParams {
    fn default() -> Self {
        Self {
            enabled: false,
            zoom: 1.5,
            enhance_details: 65.0,
            remove_jpeg_noise: 30.0,
            sharpen: 40.0,
        }
    }
}

/// Neural Filter 11: JPEG Artifacts Removal (8x8 DCT boundary deblocking + chroma smoothing).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JpegArtifactsParams {
    pub enabled: bool,
    /// `0` = Low, `1` = Medium, `2` = High.
    pub strength: u8,
}

impl Default for JpegArtifactsParams {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: 2,
        }
    }
}

/// Neural Filter 12: Photo Restoration (scratch attenuation, tonal contrast recovery & face clarity).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PhotoRestorationParams {
    pub enabled: bool,
    pub photo_enhancement: f32,
    pub enhance_face: f32,
    pub scratch_reduction: f32,
}

impl Default for PhotoRestorationParams {
    fn default() -> Self {
        Self {
            enabled: false,
            photo_enhancement: 65.0,
            enhance_face: 55.0,
            scratch_reduction: 40.0,
        }
    }
}

/// Combined 12-filter Neural Filters Gallery pipeline state (Photoshop 2027 parity).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct NeuralStackParams {
    pub skin_smoothing: SkinSmoothingParams,
    pub smart_portrait: SmartPortraitParams,
    pub makeup_transfer: MakeupTransferParams,
    pub landscape_mixer: LandscapeMixerParams,
    pub style_transfer: NeuralStyleParams,
    pub harmonization: HarmonizationParams,
    pub color_transfer: ColorTransferParams,
    pub colorize: ColorizeParams,
    pub super_zoom: SuperZoomParams,
    pub depth_blur: DepthBlurParams,
    pub jpeg_artifacts: JpegArtifactsParams,
    pub photo_restoration: PhotoRestorationParams,
}

impl NeuralStackParams {
    pub fn any_enabled(&self) -> bool {
        self.skin_smoothing.enabled
            || self.smart_portrait.enabled
            || self.makeup_transfer.enabled
            || self.landscape_mixer.enabled
            || self.style_transfer.enabled
            || self.harmonization.enabled
            || self.color_transfer.enabled
            || self.colorize.enabled
            || self.super_zoom.enabled
            || self.depth_blur.enabled
            || self.jpeg_artifacts.enabled
            || self.photo_restoration.enabled
    }
}

#[inline]
fn luma_rgb(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[inline]
fn idx_clamp(x: isize, y: isize, w: usize, h: usize) -> usize {
    let cx = x.clamp(0, w.saturating_sub(1) as isize) as usize;
    let cy = y.clamp(0, h.saturating_sub(1) as isize) as usize;
    cy * w + cx
}

/// Estimates YCbCr skin-tone likelihood (`0..=1`) cleanly for portrait frequency separation.
#[inline]
fn skin_likelihood(r: f32, g: f32, b: f32) -> f32 {
    let y = 0.299 * r + 0.587 * g + 0.114 * b;
    let cb = 0.5 - 0.168_736 * r - 0.331_264 * g + 0.5 * b;
    let cr = 0.5 + 0.5 * r - 0.418_688 * g - 0.081_312 * b;

    if y < 0.06 {
        return 0.0;
    }
    // Smooth Gaussian falloff around canonical YCbCr human skin center (Cb≈0.41, Cr≈0.60)
    let d_cb = (cb - 0.415) / 0.11;
    let d_cr = (cr - 0.605) / 0.11;
    let chroma_score = (-0.5 * (d_cb * d_cb + d_cr * d_cr)).exp();
    // Warm-channel dominance guard so bright cyan/blue backgrounds stay untouched
    let warm = ((r - b) * 3.2 + 0.2).clamp(0.0, 1.0);
    (chroma_score * warm).clamp(0.0, 1.0)
}

/// Fast separable Gaussian-like 3-tap/5-tap blur on a scalar field.
fn blur_scalar_field(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    if w == 0 || h == 0 || radius == 0 || src.len() < w * h {
        return src.to_vec();
    }
    let rad = radius.min(24) as isize;
    let inv = 1.0 / (2 * rad + 1) as f32;

    let tmp: Vec<f32> = crate::par::map(h, h >= 64, |y| {
        let mut row = Vec::with_capacity(w);
        for x in 0..w {
            let mut sum = 0.0f32;
            for dx in -rad..=rad {
                let xx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                sum += src.get(y * w + xx).copied().unwrap_or(0.0);
            }
            row.push(sum * inv);
        }
        row
    })
    .into_iter()
    .flatten()
    .collect();

    crate::par::map(h, h >= 64, |y| {
        let mut row = Vec::with_capacity(w);
        for x in 0..w {
            let mut sum = 0.0f32;
            for dy in -rad..=rad {
                let yy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                sum += tmp.get(yy * w + x).copied().unwrap_or(0.0);
            }
            row.push(sum * inv);
        }
        row
    })
    .into_iter()
    .flatten()
    .collect()
}

/// Neural Filter 1: Skin Smoothing via frequency separation (low/mid-frequency smoothing + pore
/// high-pass restoration + edge-stopping mask).
pub fn apply_skin_smoothing(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &SkinSmoothingParams,
) -> Vec<f32> {
    let mut out = buf.to_vec();
    if !p.enabled || w == 0 || h == 0 || ch == 0 || out.len() < w * h * ch {
        return out;
    }

    let blur_norm = p.blur.clamp(0.0, 100.0) / 100.0;
    let smooth_signed = (p.smoothness.clamp(-100.0, 100.0) / 100.0).clamp(-1.0, 1.0);
    let smooth_strength = (0.35 + 0.65 * blur_norm) * ((smooth_signed + 1.0) * 0.5).clamp(0.05, 1.0);
    let pore_keep = (p.preserve_pores.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0);
    let spatial_r = (2 + (blur_norm * 3.0).round() as isize).min(5);
    let range_sigma = 0.06 + 0.16 * blur_norm;
    let inv_2sig2 = 1.0 / (2.0 * range_sigma * range_sigma);

    let color_ch = if alpha_ch.is_some() { ch.saturating_sub(1) } else { ch };
    let luma: Vec<f32> = (0..w * h)
        .map(|i| {
            let b = i * ch;
            if color_ch >= 3 {
                luma_rgb(buf[b], buf[b + 1], buf[b + 2])
            } else {
                buf[b]
            }
        })
        .collect();
    // Fine skin micro-texture high-pass signal from radius-1 Gaussian blur
    let micro_base = blur_scalar_field(&luma, w, h, 1);

    let rows = crate::par::map(h, h >= 48, |y| {
        let mut row = vec![0.0f32; w * ch];
        for x in 0..w {
            let p_idx = y * w + x;
            let base = p_idx * ch;

            let r = buf[base];
            let g = if color_ch >= 3 { buf[base + 1] } else { r };
            let b = if color_ch >= 3 { buf[base + 2] } else { r };

            let skin_wt = if p.skin_mask_only && color_ch >= 3 {
                let s = skin_likelihood(r, g, b);
                // Smooth falloff: strong on skin, light fallback everywhere if barely tinted
                (s * 0.88 + 0.12 * s.sqrt()).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let blend_wt = (smooth_strength * skin_wt).clamp(0.0, 1.0);
            if blend_wt <= 0.004 {
                row[x * ch..(x + 1) * ch].copy_from_slice(&buf[base..base + ch]);
                continue;
            }

            // Edge magnitude check so eyebrows, lips, and eyelashes stay needle-sharp
            let lx0 = luma[idx_clamp(x as isize - 1, y as isize, w, h)];
            let lx1 = luma[idx_clamp(x as isize + 1, y as isize, w, h)];
            let ly0 = luma[idx_clamp(x as isize, y as isize - 1, w, h)];
            let ly1 = luma[idx_clamp(x as isize, y as isize + 1, w, h)];
            let edge = ((lx1 - lx0).powi(2) + (ly1 - ly0).powi(2)).sqrt();
            let edge_stop = (1.0 - (edge * 3.5).clamp(0.0, 1.0)).powi(2);

            let lc = luma[p_idx];
            let mut acc = [0.0f32; 4];
            let mut w_sum = 0.0f32;
            let used = color_ch.min(4);

            for dy in -spatial_r..=spatial_r {
                for dx in -spatial_r..=spatial_r {
                    let n_idx = idx_clamp(x as isize + dx, y as isize + dy, w, h);
                    let dl = luma[n_idx] - lc;
                    let wgt = (-dl * dl * inv_2sig2).exp()
                        * (-((dx * dx + dy * dy) as f32) / (2.0 * (spatial_r as f32 * 0.7).max(1.0).powi(2))).exp();
                    w_sum += wgt;
                    for (c, item) in acc.iter_mut().enumerate().take(used) {
                        *item += buf[n_idx * ch + c] * wgt;
                    }
                }
            }

            let pore_hp = (lc - micro_base[p_idx]) * (0.45 * pore_keep);
            let k = blend_wt * (0.35 + 0.65 * edge_stop);

            for (c, item) in acc.iter().enumerate().take(used) {
                let smooth_val = if w_sum > 1e-6 { item / w_sum } else { buf[base + c] };
                // Re-inject fine skin pores on top of smoothed low-frequency base
                let target = (smooth_val + pore_hp).clamp(0.0, 1.0);
                row[x * ch + c] = (buf[base + c] + (target - buf[base + c]) * k).clamp(0.0, 1.0);
            }
            if let Some(a_idx) = alpha_ch {
                row[x * ch + a_idx] = buf[base + a_idx];
            }
        }
        row
    });

    for (y, row) in rows.into_iter().enumerate() {
        if let Some(dst) = out.get_mut(y * w * ch..(y + 1) * w * ch) {
            dst.copy_from_slice(&row);
        }
    }
    out
}

/// Estimates a clean-room monocular relative depth map `[0 = near, 1 = far]`.
/// Combines vertical horizon perspective, multi-scale edge sharpness (sharp foreground focus cues),
/// and smooth sky/background flatness cues, then smooths consistently.
pub fn estimate_depth_map(buf: &[f32], w: usize, h: usize, ch: usize, alpha_ch: Option<usize>) -> Vec<f32> {
    if w == 0 || h == 0 || ch == 0 || buf.len() < w * h * ch {
        return Vec::new();
    }
    let color_ch = if alpha_ch.is_some() { ch.saturating_sub(1) } else { ch };
    let luma: Vec<f32> = (0..w * h)
        .map(|i| {
            let b = i * ch;
            if color_ch >= 3 {
                luma_rgb(buf[b], buf[b + 1], buf[b + 2])
            } else {
                buf[b]
            }
        })
        .collect();

    // Local gradient sharpness energy: sharp textured subjects are closer than smooth walls/skies
    let grad_raw: Vec<f32> = (0..w * h)
        .map(|i| {
            let x = (i % w) as isize;
            let y = (i / w) as isize;
            let gx = luma[idx_clamp(x + 1, y, w, h)] - luma[idx_clamp(x - 1, y, w, h)];
            let gy = luma[idx_clamp(x, y + 1, w, h)] - luma[idx_clamp(x, y - 1, w, h)];
            (gx * gx + gy * gy).sqrt()
        })
        .collect();
    let tex_rad = (w.min(h) / 48).clamp(2, 10);
    let sharp_field = blur_scalar_field(&grad_raw, w, h, tex_rad);

    let mut depth = Vec::with_capacity(w * h);
    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32; // top = 0 (horizon/far), bottom = 1 (ground/near)
        for x in 0..w {
            let i = y * w + x;
            let u = (x as f32 + 0.5) / w as f32;
            let focus_bias = ((u - 0.5).powi(2) + (v - 0.55).powi(2)).sqrt().clamp(0.0, 0.85);
            let vertical_far = (1.0 - v).clamp(0.0, 1.0);
            let sharpness_near = (sharp_field[i] * 5.0).clamp(0.0, 1.0);
            let d = (0.50 * vertical_far + 0.28 * focus_bias + 0.22 * (1.0 - sharpness_near)).clamp(0.0, 1.0);
            depth.push(d);
        }
    }
    blur_scalar_field(&depth, w, h, tex_rad)
}

/// Neural Filter 2: Depth Blur (Click-to-Focus 3D Bokeh + Haze + Warmth + Film Grain).
pub fn apply_depth_blur(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &DepthBlurParams,
) -> Vec<f32> {
    let mut out = buf.to_vec();
    if !p.enabled || w == 0 || h == 0 || ch == 0 || out.len() < w * h * ch {
        return out;
    }

    let depth = estimate_depth_map(buf, w, h, ch, alpha_ch);
    let fx = p.focus_x.clamp(0.0, 1.0);
    let fy = p.focus_y.clamp(0.0, 1.0);
    let fpx = ((fx * (w.saturating_sub(1)) as f32).round() as usize).min(w - 1);
    let fpy = ((fy * (h.saturating_sub(1)) as f32).round() as usize).min(h - 1);

    let focus_depth = if p.use_focus_point {
        depth.get(fpy * w + fpx).copied().unwrap_or(0.35)
    } else {
        (p.focal_distance.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0)
    };
    let half_range = 0.04 + 0.34 * (p.focal_range.clamp(0.0, 100.0) / 100.0);
    let max_rad = (p.blur.clamp(0.0, 100.0) / 100.0) * 20.0;
    let haze_amt = (p.haze.clamp(0.0, 100.0) / 100.0) * 0.45;
    let temp = p.temperature.clamp(-50.0, 50.0) / 50.0 * 0.14;
    let bright = p.brightness.clamp(-50.0, 50.0) / 50.0 * 0.20;
    let grain_amt = (p.grain.clamp(0.0, 100.0) / 100.0) * 0.05;
    let color_ch = if alpha_ch.is_some() { ch.saturating_sub(1) } else { ch };

    // Golden-angle Vogel spiral offsets on the unit disc (24 taps for smooth creamy bokeh)
    const TAPS: usize = 24;
    let mut spiral = [(0.0f32, 0.0f32); TAPS];
    for (k, slot) in spiral.iter_mut().enumerate() {
        let r = ((k as f32 + 0.5) / TAPS as f32).sqrt();
        let theta = k as f32 * 2.399_963_2;
        *slot = (r * theta.cos(), r * theta.sin());
    }

    let rows = crate::par::map(h, h >= 32, |y| {
        let mut row = vec![0.0f32; w * ch];
        for x in 0..w {
            let p_idx = y * w + x;
            let base = p_idx * ch;
            let d = depth[p_idx];
            let dist = (d - focus_depth).abs();
            let coc = ((dist - half_range).max(0.0) / (1.0 - half_range).max(0.05)).clamp(0.0, 1.0);
            let rad = coc * max_rad;

            let mut res = [0.0f32; 4];
            let used = color_ch.min(4);
            if rad <= 0.35 {
                for (c, slot) in res.iter_mut().enumerate().take(used) {
                    *slot = buf[base + c];
                }
            } else {
                let mut acc = [0.0f32; 4];
                let mut w_sum = 0.0f32;
                // Center tap stabilizes small radii
                for (c, slot) in acc.iter_mut().enumerate().take(used) {
                    *slot += buf[base + c];
                }
                w_sum += 1.0;

                for &(sx, sy) in &spiral {
                    let nx = (x as f32 + sx * rad).round() as isize;
                    let ny = (y as f32 + sy * rad).round() as isize;
                    let n_idx = idx_clamp(nx, ny, w, h);
                    let nd = depth[n_idx];
                    // Prevent near crisp pixels from smudging wildly over background unless they match CoC
                    let nd_coc = ((nd - focus_depth).abs() - half_range).max(0.0);
                    let depth_gate = if nd < d - 0.15 && nd_coc < 0.05 { 0.15 } else { 1.0 };

                    let nl = if used >= 3 {
                        luma_rgb(buf[n_idx * ch], buf[n_idx * ch + 1], buf[n_idx * ch + 2])
                    } else {
                        buf[n_idx * ch]
                    };
                    // Subtle optical specular highlight bokeh boost
                    let highlight_wt = 1.0 + (nl - 0.72).max(0.0) * 3.5 * coc;
                    let wgt = depth_gate * highlight_wt;
                    w_sum += wgt;
                    for (c, slot) in acc.iter_mut().enumerate().take(used) {
                        *slot += buf[n_idx * ch + c] * wgt;
                    }
                }
                for (c, slot) in res.iter_mut().enumerate().take(used) {
                    *slot = (acc[c] / w_sum.max(1e-6)).clamp(0.0, 1.0);
                }
            }

            // Atmospheric background depth haze + warmth + brightness + film grain
            let bg_far = (d - focus_depth).max(0.0).clamp(0.0, 1.0);
            if haze_amt > 0.001 && bg_far > 0.01 {
                let hm = (bg_far * haze_amt).clamp(0.0, 0.7);
                let haze_rgb = [0.76, 0.82, 0.90];
                for (c, item) in res.iter_mut().enumerate().take(used) {
                    let target = if used >= 3 { haze_rgb[c.min(2)] } else { 0.82 };
                    *item = (*item + (target - *item) * hm).clamp(0.0, 1.0);
                }
            }
            if used >= 3 {
                res[0] = (res[0] + bright + temp).clamp(0.0, 1.0);
                res[1] = (res[1] + bright + temp * 0.25).clamp(0.0, 1.0);
                res[2] = (res[2] + bright - temp).clamp(0.0, 1.0);
            } else if used >= 1 {
                res[0] = (res[0] + bright).clamp(0.0, 1.0);
            }

            if grain_amt > 0.001 {
                let mut hash = ((x as u32).wrapping_mul(374_761_393))
                    ^ ((y as u32).wrapping_mul(668_265_263))
                    ^ 0x9e37_79b9;
                hash = (hash ^ (hash >> 13)).wrapping_mul(1_274_126_177);
                let u01 = ((hash ^ (hash >> 16)) & 0xffff) as f32 / 65535.0;
                let delta = (u01 - 0.5) * 2.0 * grain_amt * (0.4 + 0.6 * coc);
                for slot in res.iter_mut().take(used) {
                    *slot = (*slot + delta).clamp(0.0, 1.0);
                }
            }

            for (c, item) in res.iter().enumerate().take(used) {
                row[x * ch + c] = *item;
            }
            if let Some(a_idx) = alpha_ch {
                row[x * ch + a_idx] = buf[base + a_idx];
            }
        }
        row
    });

    for (y, row) in rows.into_iter().enumerate() {
        if let Some(dst) = out.get_mut(y * w * ch..(y + 1) * w * ch) {
            dst.copy_from_slice(&row);
        }
    }
    out
}

/// Neural Filter 3: Clean-room structural Colorize for grayscale or faded imagery.
pub fn apply_colorize(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &ColorizeParams,
) -> Vec<f32> {
    let mut out = buf.to_vec();
    if !p.enabled || w == 0 || h == 0 || ch == 0 || out.len() < w * h * ch {
        return out;
    }

    let color_ch = if alpha_ch.is_some() { ch.saturating_sub(1) } else { ch };
    if color_ch < 3 {
        // Grayscale buffer has no RGB channels: apply clean tonal warmth curve only
        let shift = (p.cyan_red - p.yellow_blue) * 0.0005 * (p.strength / 100.0);
        for i in 0..w * h {
            out[i * ch] = (out[i * ch] + shift).clamp(0.0, 1.0);
        }
        return out;
    }

    let luma: Vec<f32> = (0..w * h)
        .map(|i| luma_rgb(buf[i * ch], buf[i * ch + 1], buf[i * ch + 2]))
        .collect();
    let tex_raw: Vec<f32> = (0..w * h)
        .map(|i| {
            let x = (i % w) as isize;
            let y = (i / w) as isize;
            let gx = luma[idx_clamp(x + 1, y, w, h)] - luma[idx_clamp(x - 1, y, w, h)];
            let gy = luma[idx_clamp(x, y + 1, w, h)] - luma[idx_clamp(x, y - 1, w, h)];
            (gx.abs() + gy.abs()) * 0.5
        })
        .collect();
    let smooth_luma = blur_scalar_field(&luma, w, h, (w.min(h) / 36).clamp(2, 10));
    let smooth_tex = blur_scalar_field(&tex_raw, w, h, (w.min(h) / 36).clamp(2, 10));

    let strength = (p.strength.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0);
    let sat_gain = (p.saturation.clamp(0.0, 200.0) / 100.0).clamp(0.0, 2.0);
    let cr_adj = p.cyan_red.clamp(-100.0, 100.0) / 100.0 * 0.18;
    let mg_adj = p.magenta_green.clamp(-100.0, 100.0) / 100.0 * 0.18;
    let yb_adj = p.yellow_blue.clamp(-100.0, 100.0) / 100.0 * 0.18;

    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let i = y * w + x;
            let base = i * ch;
            let lum = luma[i].clamp(0.0, 1.0);
            let sl = smooth_luma[i];
            let tex = smooth_tex[i];
            let mid_wt = 1.0 - (2.0 * lum - 1.0).powi(4);

            // Clean-room organic chroma hypothesis (Cb, Cr) preserving luminance
            let (mut target_r, mut target_g, mut target_b) = match p.profile {
                ColorizeProfile::Portrait => {
                    // Warm natural skin midtones + subtle warm studio ambient
                    ([1.14, 0.96, 0.84][0], 0.96, 0.84)
                }
                ColorizeProfile::Landscape => {
                    if v < 0.45 && sl > 0.45 && tex < 0.14 {
                        // Sky region: azure blue
                        (0.68, 0.92, 1.24)
                    } else if v > 0.45 && sl < 0.65 {
                        // Foliage / terrain: verdant olive green
                        (0.84, 1.08, 0.74)
                    } else {
                        (1.06, 1.00, 0.90)
                    }
                }
                ColorizeProfile::VintageFilm => {
                    // Kodachrome-inspired warm golden highlights + teal shadows
                    let w_hi = lum;
                    (
                        0.92 + 0.24 * w_hi,
                        0.98 + 0.04 * (1.0 - w_hi),
                        1.08 - 0.22 * w_hi,
                    )
                }
                ColorizeProfile::Auto => {
                    if v < 0.42 && sl > 0.50 && tex < 0.12 {
                        // Likely bright sky dome
                        (0.72, 0.94, 1.20)
                    } else if tex > 0.08 && v > 0.45 {
                        // Textured organic lower foliage/wood
                        (0.90, 1.04, 0.80)
                    } else {
                        // Balanced warm human / amber-ochre neutral
                        (1.10, 0.98, 0.86)
                    }
                }
            };

            // Normalize tint so Rec.709 luminance equals `lum`
            let t_lum = luma_rgb(target_r, target_g, target_b).max(1e-4);
            target_r *= lum / t_lum;
            target_g *= lum / t_lum;
            target_b *= lum / t_lum;

            // Apply saturation & user Color Balance sliders while protecting shadows & whites
            let r_sat = lum + (target_r - lum) * sat_gain * mid_wt;
            let g_sat = lum + (target_g - lum) * sat_gain * mid_wt;
            let b_sat = lum + (target_b - lum) * sat_gain * mid_wt;

            let cr = (r_sat + cr_adj * mid_wt - yb_adj * 0.5 * mid_wt).clamp(0.0, 1.0);
            let cg = (g_sat - mg_adj * mid_wt + yb_adj * 0.2 * mid_wt).clamp(0.0, 1.0);
            let cb = (b_sat - cr_adj * 0.5 * mid_wt + yb_adj * mid_wt).clamp(0.0, 1.0);

            out[base] = (buf[base] + (cr - buf[base]) * strength).clamp(0.0, 1.0);
            out[base + 1] = (buf[base + 1] + (cg - buf[base + 1]) * strength).clamp(0.0, 1.0);
            out[base + 2] = (buf[base + 2] + (cb - buf[base + 2]) * strength).clamp(0.0, 1.0);
        }
    }
    out
}

fn apply_photo_restoration(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &PhotoRestorationParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch == 0 {
        return buf.to_vec();
    }
    let scratch_k = (p.scratch_reduction / 100.0).clamp(0.0, 1.0);
    let enhance_k = (p.photo_enhancement / 100.0).clamp(0.0, 1.0);
    let face_k = (p.enhance_face / 100.0).clamp(0.0, 1.0);

    // 1. Scratch attenuation via 3x3 outlier clamping toward local median/average
    let mut clean = buf.to_vec();
    if scratch_k > 0.01 && w >= 3 && h >= 3 {
        for y in 0..h {
            for x in 0..w {
                let base = (y * w + x) * ch;
                for c in 0..color_ch {
                    let mut nbr = [0.0f32; 9];
                    let mut k = 0;
                    for dy in -1isize..=1 {
                        for dx in -1isize..=1 {
                            let ni = idx_clamp(x as isize + dx, y as isize + dy, w, h) * ch + c;
                            nbr[k] = buf.get(ni).copied().unwrap_or(0.0);
                            k += 1;
                        }
                    }
                    nbr.sort_by(|a, b| a.total_cmp(b));
                    let med = nbr[4];
                    let cur = buf.get(base + c).copied().unwrap_or(0.0);
                    if (cur - med).abs() > 0.14
                        && let Some(dst) = clean.get_mut(base + c)
                    {
                        *dst = (cur + (med - cur) * scratch_k).clamp(0.0, 1.0);
                    }
                }
            }
        }
    }

    // 2. Adaptive S-curve tonal recovery + local microcontrast clarity
    let mut luma = Vec::with_capacity(w * h);
    for i in 0..(w * h) {
        let base = i * ch;
        let r = clean.get(base).copied().unwrap_or(0.0);
        let g = if color_ch >= 3 { clean.get(base + 1).copied().unwrap_or(r) } else { r };
        let b = if color_ch >= 3 { clean.get(base + 2).copied().unwrap_or(r) } else { r };
        luma.push(luma_rgb(r, g, b));
    }
    let smooth_luma = blur_scalar_field(&luma, w, h, 2);

    for (i, &lum_v) in luma.iter().enumerate() {
        let base = i * ch;
        let r = clean.get(base).copied().unwrap_or(0.0);
        let g = if color_ch >= 3 { clean.get(base + 1).copied().unwrap_or(r) } else { r };
        let b = if color_ch >= 3 { clean.get(base + 2).copied().unwrap_or(r) } else { r };
        let skin = if color_ch >= 3 { skin_likelihood(r, g, b) } else { 0.4 };
        let detail = lum_v - smooth_luma.get(i).copied().unwrap_or(lum_v);
        let sharp_boost = detail * (0.55 * enhance_k + 0.85 * face_k * skin);

        for c in 0..color_ch {
            if let Some(slot) = clean.get_mut(base + c) {
                let v = *slot;
                // Gentle film S-curve contrast recovery
                let scurve = v * v * (3.0 - 2.0 * v);
                let contrasted = v + (scurve - v) * (0.42 * enhance_k);
                *slot = (contrasted + sharp_boost).clamp(0.0, 1.0);
            }
        }
    }
    clean
}

fn apply_jpeg_deblock(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &JpegArtifactsParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch == 0 || w < 4 || h < 4 {
        return buf.to_vec();
    }
    let k = match p.strength {
        0 => 0.35f32,
        1 => 0.62f32,
        _ => 0.88f32,
    };
    let mut out = buf.to_vec();
    for y in 0..h {
        let near_by = (y % 8 == 0 || y % 8 == 7) && y > 0 && y + 1 < h;
        for x in 0..w {
            let near_bx = (x % 8 == 0 || x % 8 == 7) && x > 0 && x + 1 < w;
            let wt = if near_bx || near_by { k } else { k * 0.32 };
            let base = (y * w + x) * ch;
            for c in 0..color_ch {
                let cur = buf.get(base + c).copied().unwrap_or(0.0);
                let mut sum = cur * 2.0;
                let mut wsum = 2.0f32;
                for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)] {
                    let ni = idx_clamp(x as isize + dx, y as isize + dy, w, h) * ch + c;
                    let nv = buf.get(ni).copied().unwrap_or(cur);
                    if (nv - cur).abs() < 0.14 {
                        sum += nv;
                        wsum += 1.0;
                    }
                }
                if let Some(dst) = out.get_mut(base + c) {
                    let avg = sum / wsum;
                    *dst = (cur + (avg - cur) * wt).clamp(0.0, 1.0);
                }
            }
        }
    }
    out
}

fn apply_smart_portrait(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &SmartPortraitParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch == 0 {
        return buf.to_vec();
    }
    let mut out = buf.to_vec();
    let light_dir = (p.light_direction / 50.0).clamp(-1.0, 1.0);
    let warmth = (p.happiness / 50.0).clamp(-1.0, 1.0) * 0.08;
    let age_k = (p.facial_age / 50.0).clamp(-1.0, 1.0);

    let mut luma = Vec::with_capacity(w * h);
    for i in 0..(w * h) {
        let b0 = i * ch;
        let r = buf.get(b0).copied().unwrap_or(0.0);
        let g = if color_ch >= 3 { buf.get(b0 + 1).copied().unwrap_or(r) } else { r };
        let b = if color_ch >= 3 { buf.get(b0 + 2).copied().unwrap_or(r) } else { r };
        luma.push(luma_rgb(r, g, b));
    }
    let smooth = blur_scalar_field(&luma, w, h, 3);

    for y in 0..h {
        let ny = (y as f32 / h.max(1) as f32) - 0.5;
        for x in 0..w {
            let nx = (x as f32 / w.max(1) as f32) - 0.5;
            let i = y * w + x;
            let base = i * ch;
            let r = buf.get(base).copied().unwrap_or(0.0);
            let g = if color_ch >= 3 { buf.get(base + 1).copied().unwrap_or(r) } else { r };
            let b = if color_ch >= 3 { buf.get(base + 2).copied().unwrap_or(r) } else { r };
            let skin = if color_ch >= 3 { skin_likelihood(r, g, b).max(0.25) } else { 0.5 };
            // Directional key-light relighting across X
            let relight = (-nx * light_dir * 0.22 - ny * 0.04) * skin;
            // Age: negative softens microcontrast, positive accentuates texture
            let detail = (luma[i] - smooth.get(i).copied().unwrap_or(luma[i])) * age_k * 0.75 * skin;
            if color_ch >= 3 {
                out[base] = (r + relight + detail + warmth * skin).clamp(0.0, 1.0);
                out[base + 1] = (g + relight + detail + warmth * 0.4 * skin).clamp(0.0, 1.0);
                out[base + 2] = (b + relight + detail - warmth * 0.5 * skin).clamp(0.0, 1.0);
            } else {
                out[base] = (r + relight + detail).clamp(0.0, 1.0);
            }
        }
    }
    out
}

fn apply_makeup_transfer(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &MakeupTransferParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch < 3 {
        return buf.to_vec();
    }
    let lip_k = (p.lip_warmth / 100.0).clamp(0.0, 1.0);
    let eye_k = (p.eye_contrast / 100.0).clamp(0.0, 1.0);
    let glow_k = (p.skin_glow / 100.0).clamp(0.0, 1.0);
    let mut out = buf.to_vec();
    for i in 0..(w * h) {
        let base = i * ch;
        let r = buf[base];
        let g = buf[base + 1];
        let b = buf[base + 2];
        let skin = skin_likelihood(r, g, b);
        let redness = (r - 0.5 * (g + b)).max(0.0);
        let lum = luma_rgb(r, g, b);
        // Lip/cheek rose-coral transfer on warm reddish skin regions
        let lip_mask = (redness * 3.0 * skin).clamp(0.0, 1.0);
        let mut nr = r + lip_mask * lip_k * 0.14 + skin * glow_k * 0.05;
        let mut ng = g - lip_mask * lip_k * 0.04 + skin * glow_k * 0.035;
        let mut nb = b + lip_mask * lip_k * 0.03 + skin * glow_k * 0.02;
        // Eye/lash dark detail contrast
        if lum < 0.35 {
            let dark_pull = (0.35 - lum) * eye_k * 0.32;
            nr -= dark_pull;
            ng -= dark_pull;
            nb -= dark_pull;
        }
        out[base] = nr.clamp(0.0, 1.0);
        out[base + 1] = ng.clamp(0.0, 1.0);
        out[base + 2] = nb.clamp(0.0, 1.0);
    }
    out
}

fn apply_landscape_mixer(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &LandscapeMixerParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch < 3 {
        return buf.to_vec();
    }
    let sunset = (p.sunset / 100.0).clamp(0.0, 1.0);
    let autumn = (p.autumn / 100.0).clamp(0.0, 1.0);
    let winter = (p.winter / 100.0).clamp(0.0, 1.0);
    let spring = (p.spring / 100.0).clamp(0.0, 1.0);
    let mut out = buf.to_vec();

    for y in 0..h {
        let sky_weight = (1.0 - (y as f32 / h.max(1) as f32) * 1.35).clamp(0.0, 1.0);
        for x in 0..w {
            let base = (y * w + x) * ch;
            let mut r = buf[base];
            let mut g = buf[base + 1];
            let mut b = buf[base + 2];
            let lum = luma_rgb(r, g, b);

            // Sunset: golden-amber sky & warm horizon
            if sunset > 0.01 {
                r += sunset * (0.16 * sky_weight + 0.08 * lum);
                g += sunset * (0.04 * sky_weight + 0.02 * lum);
                b -= sunset * 0.10 * (1.0 - 0.4 * sky_weight);
            }
            // Autumn: shift foliage greens toward warm copper/gold
            if autumn > 0.01 && g > r * 0.85 {
                let foliage = (g - 0.5 * b).clamp(0.0, 1.0);
                r += autumn * foliage * 0.24;
                g -= autumn * foliage * 0.08;
                b -= autumn * foliage * 0.12;
            }
            // Winter: crisp cool cyan-blue & snow highlight lift
            if winter > 0.01 {
                let lift = winter * lum * 0.14;
                r = r * (1.0 - 0.25 * winter) + (lum + lift - 0.03) * 0.25 * winter;
                g = g * (1.0 - 0.25 * winter) + (lum + lift) * 0.25 * winter;
                b = (b + winter * 0.12 + lift * 0.35).clamp(0.0, 1.0);
            }
            // Spring: fresh vibrant greens and clear sky
            if spring > 0.01 {
                g += spring * 0.11 * (1.0 - sky_weight * 0.5);
                b += spring * 0.07 * sky_weight;
            }
            out[base] = r.clamp(0.0, 1.0);
            out[base + 1] = g.clamp(0.0, 1.0);
            out[base + 2] = b.clamp(0.0, 1.0);
        }
    }
    out
}

fn apply_harmonization(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &HarmonizationParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch == 0 {
        return buf.to_vec();
    }
    let k = (p.strength / 100.0).clamp(0.0, 1.0);
    let warmth = (p.warmth / 100.0).clamp(-0.5, 0.5);
    let tint = (p.tint / 100.0).clamp(-0.5, 0.5);
    let bright = (p.brightness / 100.0).clamp(-0.5, 0.5);

    let mut mr = 0.0f64;
    let mut mg = 0.0f64;
    let mut mb = 0.0f64;
    let total = (w * h).max(1) as f64;
    for i in 0..(w * h) {
        let b0 = i * ch;
        mr += f64::from(buf.get(b0).copied().unwrap_or(0.0));
        mg += f64::from(buf.get(b0 + 1.min(color_ch - 1)).copied().unwrap_or(0.0));
        mb += f64::from(buf.get(b0 + 2.min(color_ch - 1)).copied().unwrap_or(0.0));
    }
    let (mr, mg, mb) = ((mr / total) as f32, (mg / total) as f32, (mb / total) as f32);
    let avg_lum = luma_rgb(mr, mg, mb).max(0.05);

    let mut out = buf.to_vec();
    for i in 0..(w * h) {
        let base = i * ch;
        if color_ch >= 3 {
            let r = buf[base];
            let g = buf[base + 1];
            let b = buf[base + 2];
            let tr = (r * (0.82 + 0.18 * (mr / avg_lum)) + warmth * 0.22 + bright * 0.25).clamp(0.0, 1.0);
            let tg = (g * (0.82 + 0.18 * (mg / avg_lum)) - tint * 0.18 + bright * 0.25).clamp(0.0, 1.0);
            let tb = (b * (0.82 + 0.18 * (mb / avg_lum)) - warmth * 0.20 + tint * 0.14 + bright * 0.25).clamp(0.0, 1.0);
            out[base] = (r + (tr - r) * k).clamp(0.0, 1.0);
            out[base + 1] = (g + (tg - g) * k).clamp(0.0, 1.0);
            out[base + 2] = (b + (tb - b) * k).clamp(0.0, 1.0);
        } else {
            let r = buf[base];
            out[base] = (r + bright * 0.25 * k).clamp(0.0, 1.0);
        }
    }
    out
}

fn apply_color_transfer(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &ColorTransferParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch < 3 {
        return buf.to_vec();
    }
    let (sh_rgb, hi_rgb): ([f32; 3], [f32; 3]) = match p.preset {
        1 => ([0.06, 0.22, 0.30], [0.98, 0.68, 0.38]), // Teal & Orange
        2 => ([0.20, 0.18, 0.26], [0.96, 0.88, 0.86]), // Pastel Film
        3 => ([0.14, 0.06, 0.32], [0.35, 0.92, 0.98]), // Cyber Neon
        _ => ([0.18, 0.12, 0.08], [0.98, 0.84, 0.62]), // Warm Cinema
    };
    let ck = (p.color_strength / 100.0).clamp(0.0, 1.0);
    let lk = (p.luminance_strength / 100.0).clamp(0.0, 1.0);
    let mut out = buf.to_vec();
    for i in 0..(w * h) {
        let base = i * ch;
        let r = buf[base];
        let g = buf[base + 1];
        let b = buf[base + 2];
        let lum = luma_rgb(r, g, b);
        let mapped_lum = lum + (lum * lum * (3.0 - 2.0 * lum) - lum) * lk;
        let pr = sh_rgb[0] + (hi_rgb[0] - sh_rgb[0]) * mapped_lum;
        let pg = sh_rgb[1] + (hi_rgb[1] - sh_rgb[1]) * mapped_lum;
        let pb = sh_rgb[2] + (hi_rgb[2] - sh_rgb[2]) * mapped_lum;
        out[base] = (r + (pr - r) * ck).clamp(0.0, 1.0);
        out[base + 1] = (g + (pg - g) * ck).clamp(0.0, 1.0);
        out[base + 2] = (b + (pb - b) * ck).clamp(0.0, 1.0);
    }
    out
}

fn apply_super_zoom(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    p: &SuperZoomParams,
) -> Vec<f32> {
    let color_ch = alpha_ch.unwrap_or(ch).min(ch);
    if color_ch == 0 || w < 2 || h < 2 {
        return buf.to_vec();
    }
    let z = p.zoom.clamp(1.0, 4.0);
    let mut zoomed = vec![0.0f32; w * h * ch];
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;

    // Bilinear center zoom-crop
    for y in 0..h {
        let sy = (cy + (y as f32 - cy) / z).clamp(0.0, (h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - y0 as f32;
        for x in 0..w {
            let sx = (cx + (x as f32 - cx) / z).clamp(0.0, (w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - x0 as f32;
            let dst = (y * w + x) * ch;
            for c in 0..ch {
                let p00 = buf[(y0 * w + x0) * ch + c];
                let p10 = buf[(y0 * w + x1) * ch + c];
                let p01 = buf[(y1 * w + x0) * ch + c];
                let p11 = buf[(y1 * w + x1) * ch + c];
                let top = p00 + (p10 - p00) * fx;
                let bot = p01 + (p11 - p01) * fx;
                zoomed[dst + c] = (top + (bot - top) * fy).clamp(0.0, 1.0);
            }
        }
    }

    // Optional JPEG denoise + detail unsharp enhancement
    if p.remove_jpeg_noise > 2.0 {
        let lvl = if p.remove_jpeg_noise > 66.0 { 2 } else if p.remove_jpeg_noise > 33.0 { 1 } else { 0 };
        zoomed = apply_jpeg_deblock(&zoomed, w, h, ch, alpha_ch, &JpegArtifactsParams { enabled: true, strength: lvl });
    }
    let sharp_k = ((p.enhance_details * 0.6 + p.sharpen * 0.8) / 100.0).clamp(0.0, 1.4);
    if sharp_k > 0.02 {
        let mut luma = Vec::with_capacity(w * h);
        for i in 0..(w * h) {
            let b0 = i * ch;
            let r = zoomed[b0];
            let g = if color_ch >= 3 { zoomed[b0 + 1] } else { r };
            let b = if color_ch >= 3 { zoomed[b0 + 2] } else { r };
            luma.push(luma_rgb(r, g, b));
        }
        let blurred = blur_scalar_field(&luma, w, h, 1);
        for (i, (&lum_v, &blur_v)) in luma.iter().zip(blurred.iter()).enumerate() {
            let hi = (lum_v - blur_v) * sharp_k;
            let b0 = i * ch;
            for c in 0..color_ch {
                if let Some(slot) = zoomed.get_mut(b0 + c) {
                    *slot = (*slot + hi).clamp(0.0, 1.0);
                }
            }
        }
    }
    zoomed
}

/// Runs the active Neural Filters Gallery pipeline over an interleaved float buffer (`0..=1`).
pub fn apply_neural_stack_rgba(
    buf: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    alpha_ch: Option<usize>,
    params: &NeuralStackParams,
) -> Result<Vec<f32>, String> {
    if w == 0 || h == 0 || ch == 0 {
        return Err("neural filter dimensions and channels must be positive".into());
    }
    let px = w
        .checked_mul(h)
        .ok_or_else(|| "neural filter pixel dimensions overflow".to_string())?;
    if px > MAX_NEURAL_PIXELS {
        return Err(format!("neural filters support up to {MAX_NEURAL_PIXELS} pixels per region"));
    }
    let len = px
        .checked_mul(ch)
        .ok_or_else(|| "neural filter buffer size overflow".to_string())?;
    if buf.len() < len {
        return Err("neural filter input buffer shorter than bounds".into());
    }

    let mut cur = buf[..len].to_vec();
    if params.jpeg_artifacts.enabled {
        cur = apply_jpeg_deblock(&cur, w, h, ch, alpha_ch, &params.jpeg_artifacts);
    }
    if params.photo_restoration.enabled {
        cur = apply_photo_restoration(&cur, w, h, ch, alpha_ch, &params.photo_restoration);
    }
    if params.colorize.enabled {
        cur = apply_colorize(&cur, w, h, ch, alpha_ch, &params.colorize);
    }
    if params.skin_smoothing.enabled {
        cur = apply_skin_smoothing(&cur, w, h, ch, alpha_ch, &params.skin_smoothing);
    }
    if params.smart_portrait.enabled {
        cur = apply_smart_portrait(&cur, w, h, ch, alpha_ch, &params.smart_portrait);
    }
    if params.makeup_transfer.enabled {
        cur = apply_makeup_transfer(&cur, w, h, ch, alpha_ch, &params.makeup_transfer);
    }
    if params.landscape_mixer.enabled {
        cur = apply_landscape_mixer(&cur, w, h, ch, alpha_ch, &params.landscape_mixer);
    }
    if params.harmonization.enabled {
        cur = apply_harmonization(&cur, w, h, ch, alpha_ch, &params.harmonization);
    }
    if params.color_transfer.enabled {
        cur = apply_color_transfer(&cur, w, h, ch, alpha_ch, &params.color_transfer);
    }
    if params.super_zoom.enabled {
        cur = apply_super_zoom(&cur, w, h, ch, alpha_ch, &params.super_zoom);
    }
    if params.depth_blur.enabled {
        cur = apply_depth_blur(&cur, w, h, ch, alpha_ch, &params.depth_blur);
    }
    if params.style_transfer.enabled {
        let preset = infer_preset(&params.style_transfer.prompt);
        let styled = stylize_local(w, h, ch, &cur, preset, None, 0);
        let mix_p = RestyleParams::from_percent(
            params.style_transfer.style_strength,
            params.style_transfer.preserve_color,
            params.style_transfer.preserve_detail,
        );
        cur = mix_restyle(w, h, ch, &cur, &styled, mix_p);
    }
    Ok(cur)
}

/// Runs [`apply_neural_stack_rgba`] directly over `bounds` on a [`Surface`] (any depth/format),
/// returning a cloned copy with updated region pixels.
pub fn apply_neural_stack_surface(
    src: &Surface,
    bounds: Rect,
    params: &NeuralStackParams,
) -> Result<Surface, String> {
    if bounds.is_empty() {
        return Err("neural filters need non-empty target bounds".into());
    }
    let fmt = src.format();
    let ch = fmt.channels();
    let alpha_ch = fmt.alpha.then(|| ch.saturating_sub(1));
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;

    let mut px_buf = Vec::new();
    src.read_region_into(bounds, &mut px_buf);
    let processed = apply_neural_stack_rgba(&px_buf, w, h, ch, alpha_ch, params)?;

    let mut out = src.clone();
    out.write_region(bounds, &processed);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use talos_photoshop_color::{PixelFormat, SampleType};

    #[test]
    fn skin_smoothing_softens_blotch_while_retaining_sharp_edge() {
        let (w, h) = (32usize, 32usize);
        let mut buf = vec![0.0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                if y >= 24 {
                    // Sharp eyebrow/lash border
                    buf[idx] = 0.08;
                    buf[idx + 1] = 0.06;
                    buf[idx + 2] = 0.05;
                } else {
                    // Warm skin tone with mid-frequency tonal blotches (3x3 patches)
                    let blotch: f32 = if ((x / 3) + (y / 3)).is_multiple_of(2) { 0.06 } else { -0.05 };
                    buf[idx] = (0.78 + blotch).clamp(0.0, 1.0);
                    buf[idx + 1] = (0.58 + blotch).clamp(0.0, 1.0);
                    buf[idx + 2] = (0.48 + blotch).clamp(0.0, 1.0);
                }
                buf[idx + 3] = 1.0;
            }
        }
        let p = SkinSmoothingParams {
            enabled: true,
            blur: 75.0,
            smoothness: 85.0,
            preserve_pores: 50.0,
            skin_mask_only: true,
        };
        let smoothed = apply_skin_smoothing(&buf, w, h, 4, Some(3), &p);
        // Contrast across blotch centers (x=7 in patch 2 vs x=10 in patch 3) drops significantly
        let orig_diff = (buf[(8 * w + 7) * 4] - buf[(8 * w + 10) * 4]).abs();
        let sm_diff = (smoothed[(8 * w + 7) * 4] - smoothed[(8 * w + 10) * 4]).abs();
        assert!(sm_diff < orig_diff - 0.015, "skin blotch should smooth: {sm_diff} vs {orig_diff}");
        // Sharp dark eyelash row stays dark
        assert!(smoothed[(28 * w + 10) * 4] < 0.25);
    }

    #[test]
    fn depth_blur_keeps_clicked_focus_sharp_and_blurs_far_background() {
        let (w, h) = (40usize, 40usize);
        let mut buf = vec![0.0f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                // High-contrast vertical stripes in both top (far) and bottom (near) halves
                let val = if x % 2 == 0 { 0.90 } else { 0.10 };
                buf[idx] = val;
                buf[idx + 1] = val;
                buf[idx + 2] = val;
                buf[idx + 3] = 1.0;
            }
        }
        let p = DepthBlurParams {
            enabled: true,
            blur: 80.0,
            focus_x: 0.5,
            focus_y: 0.88, // click near foreground bottom center
            focal_range: 10.0,
            use_focus_point: true,
            grain: 0.0,
            ..Default::default()
        };
        let blurred = apply_depth_blur(&buf, w, h, 4, Some(3), &p);
        let near_contrast = (blurred[(35 * w + 20) * 4] - blurred[(35 * w + 21) * 4]).abs();
        let far_contrast = (blurred[(3 * w + 20) * 4] - blurred[(3 * w + 21) * 4]).abs();
        assert!(near_contrast > far_contrast + 0.15, "near={near_contrast} should be sharper than far={far_contrast}");
    }

    #[test]
    fn colorize_and_stack_surface_work_across_depths() {
        for st in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let mut s = Surface::new(PixelFormat::RGBA8.with_sample(st));
            s.fill_rect(Rect::new(0, 0, 16, 16), &[0.55, 0.55, 0.55, 1.0]);
            let params = NeuralStackParams {
                colorize: ColorizeParams {
                    enabled: true,
                    profile: ColorizeProfile::Portrait,
                    strength: 95.0,
                    saturation: 140.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let out = apply_neural_stack_surface(&s, Rect::new(0, 0, 16, 16), &params).unwrap();
            assert_eq!(out.format(), s.format());
            let px = out.pixel(8, 8);
            // Warm Portrait breaks R == G == B neutral gray into warm skin tone (R > B)
            assert!(px[0] > px[2] + 0.02, "{st:?}: expected colorized warmth {px:?}");
        }
    }
}
