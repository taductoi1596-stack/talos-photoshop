//! Clean-room depth-agnostic local stylization and non-destructive Restyle slider mixing
//! (`Style Strength`, `Preserve Color`, `Preserve Fine Detail`) for `edit.generativeRestyle`.

/// Slider controls for `edit.generativeRestyle`, normalized to `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RestyleParams {
    /// Blend strength of the stylized rendition (`0.0` = original, `1.0` = full restyle).
    pub style_strength: f32,
    /// Amount of the original image's chromaticity/color palette preserved (`0.0..=1.0`).
    pub preserve_color: f32,
    /// Amount of high-frequency crisp detail restored from the original image (`0.0..=1.0`).
    pub preserve_detail: f32,
}

impl Default for RestyleParams {
    fn default() -> Self {
        Self {
            style_strength: 0.75,
            preserve_color: 0.35,
            preserve_detail: 0.50,
        }
    }
}

impl RestyleParams {
    /// Constructs normalized parameters from percentage sliders (`0.0..=100.0`).
    pub fn from_percent(style_strength: f32, preserve_color: f32, preserve_detail: f32) -> Self {
        let clamp01 = |v: f32| if v.is_finite() { (v / 100.0).clamp(0.0, 1.0) } else { 0.0 };
        Self {
            style_strength: clamp01(style_strength),
            preserve_color: clamp01(preserve_color),
            preserve_detail: clamp01(preserve_detail),
        }
    }
}

/// First- and second-order RGB statistics used for Reinhard-style palette transfer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorMoments {
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

/// Clean-room artistic style archetype inferred from a user prompt (or chosen per variation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestylePreset {
    Painterly,
    Watercolor,
    Anime,
    Sketch,
    Cyberpunk,
    Vintage,
    Noir,
    InkWash,
}

/// Infers a clean-room [`RestylePreset`] from an English or Vietnamese style prompt.
pub fn infer_preset(prompt: &str) -> RestylePreset {
    let p = prompt.to_lowercase();
    if p.contains("watercolor") || p.contains("màu nước") || p.contains("mau nuoc") || p.contains("gouache") || p.contains("pastel") {
        RestylePreset::Watercolor
    } else if p.contains("anime") || p.contains("cartoon") || p.contains("comic") || p.contains("cel") || p.contains("illustration") || p.contains("hoạt hình") || p.contains("truyện tranh") || p.contains("manga") {
        RestylePreset::Anime
    } else if p.contains("ink wash") || p.contains("sumi") || p.contains("thủy mặc") || p.contains("thuy mac") || p.contains("calligraphy") {
        RestylePreset::InkWash
    } else if p.contains("sketch") || p.contains("pencil") || p.contains("charcoal") || p.contains("phác thảo") || p.contains("chì") || p.contains("line art") {
        RestylePreset::Sketch
    } else if p.contains("cyber") || p.contains("neon") || p.contains("synth") || p.contains("vapor") || p.contains("sci-fi") || p.contains("hologram") {
        RestylePreset::Cyberpunk
    } else if p.contains("noir") || p.contains("black and white") || p.contains("monochrome") || p.contains("đen trắng") {
        RestylePreset::Noir
    } else if p.contains("vintage") || p.contains("retro") || p.contains("film") || p.contains("sepia") || p.contains("cổ điển") || p.contains("phim") {
        RestylePreset::Vintage
    } else {
        RestylePreset::Painterly
    }
}

/// Computes per-channel mean and standard deviation over opaque/visible RGB pixels.
pub fn color_moments(w: usize, h: usize, ch: usize, buf: &[f32]) -> ColorMoments {
    let fallback = ColorMoments { mean: [0.5, 0.5, 0.5], std: [0.18, 0.18, 0.18] };
    let Some(px_total) = w.checked_mul(h) else {
        return fallback;
    };
    if px_total == 0 || ch == 0 || buf.len() < px_total.saturating_mul(ch) {
        return fallback;
    }
    let has_alpha = ch == 2 || ch >= 4;
    let mut sum = [0.0f64; 3];
    let mut sum_sq = [0.0f64; 3];
    let mut count = 0.0f64;

    for px in buf[..px_total * ch].chunks_exact(ch) {
        let a = if has_alpha { px.last().copied().unwrap_or(1.0) } else { 1.0 };
        if a <= 0.05 {
            continue;
        }
        let r = px[0].clamp(0.0, 1.0);
        let g = if ch >= 3 { px[1].clamp(0.0, 1.0) } else { r };
        let b = if ch >= 3 { px[2].clamp(0.0, 1.0) } else { r };
        for (i, v) in [r, g, b].into_iter().enumerate() {
            let fv = f64::from(v);
            sum[i] += fv;
            sum_sq[i] += fv * fv;
        }
        count += 1.0;
    }

    if count < 1.0 {
        return fallback;
    }
    let mut mean = [0.5f32; 3];
    let mut std = [0.18f32; 3];
    for i in 0..3 {
        let m = sum[i] / count;
        let var = (sum_sq[i] / count - m * m).max(0.0025);
        mean[i] = m as f32;
        std[i] = (var.sqrt() as f32).clamp(0.05, 0.45);
    }
    ColorMoments { mean, std }
}

/// Transfers first/second-order RGB colour moments of `target` smoothly onto `buf`.
pub fn apply_palette_transfer(w: usize, h: usize, ch: usize, buf: &mut [f32], target: ColorMoments, amount: f32) {
    let amt = amount.clamp(0.0, 1.0);
    if amt <= 0.0 || w == 0 || h == 0 || ch < 3 {
        return;
    }
    let src = color_moments(w, h, ch, buf);
    let len = w.saturating_mul(h).saturating_mul(ch);
    if buf.len() < len {
        return;
    }
    for px in buf[..len].chunks_exact_mut(ch) {
        for (c, sample) in px.iter_mut().enumerate().take(3) {
            let v = sample.clamp(0.0, 1.0);
            let mapped = ((v - src.mean[c]) * (target.std[c] / src.std[c]).clamp(0.55, 1.85) + target.mean[c]).clamp(0.0, 1.0);
            *sample = v + (mapped - v) * amt;
        }
    }
}

/// Fast separable box blur (horizontal + vertical, clamped borders) on `w * h * ch` buffer.
fn separable_box_blur(w: usize, h: usize, ch: usize, src: &[f32], radius: usize) -> Vec<f32> {
    let Some(total) = w.checked_mul(h).and_then(|n| n.checked_mul(ch)) else {
        return Vec::new();
    };
    if total == 0 || src.len() < total || radius == 0 {
        return src.get(..total).unwrap_or(&[]).to_vec();
    }
    let r = radius as isize;
    let inv = 1.0 / (2 * radius + 1) as f32;
    let mut horiz = vec![0.0f32; total];
    let mut out = vec![0.0f32; total];

    // Horizontal pass
    for y in 0..h {
        let row = y * w * ch;
        for x in 0..w {
            let mut acc = [0.0f32; 8];
            let cc = ch.min(8);
            for dx in -r..=r {
                let sx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                let idx = row + sx * ch;
                for c in 0..cc {
                    acc[c] += src[idx + c];
                }
            }
            let dst = row + x * ch;
            for c in 0..cc {
                horiz[dst + c] = acc[c] * inv;
            }
        }
    }

    // Vertical pass
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 8];
            let cc = ch.min(8);
            for dy in -r..=r {
                let sy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                let idx = (sy * w + x) * ch;
                for c in 0..cc {
                    acc[c] += horiz[idx + c];
                }
            }
            let dst = (y * w + x) * ch;
            for c in 0..cc {
                out[dst + c] = acc[c] * inv;
            }
        }
    }
    out
}

/// Computes normalized Sobel edge strength `[0..1]` per pixel on `w * h * ch`.
fn edge_strength_map(w: usize, h: usize, ch: usize, buf: &[f32]) -> Vec<f32> {
    let Some(px_count) = w.checked_mul(h) else {
        return Vec::new();
    };
    let mut edges = vec![0.0f32; px_count];
    if w < 2 || h < 2 || ch == 0 || buf.len() < px_count.saturating_mul(ch) {
        return edges;
    }
    let lum_at = |x: usize, y: usize| -> f32 {
        let i = (y * w + x) * ch;
        if ch >= 3 {
            0.2126 * buf[i] + 0.7152 * buf[i + 1] + 0.0722 * buf[i + 2]
        } else {
            buf[i]
        }
    };
    for y in 0..h {
        let yu = y.saturating_sub(1);
        let yd = (y + 1).min(h - 1);
        for x in 0..w {
            let xl = x.saturating_sub(1);
            let xr = (x + 1).min(w - 1);
            let gx = (lum_at(xr, yu) + 2.0 * lum_at(xr, y) + lum_at(xr, yd))
                - (lum_at(xl, yu) + 2.0 * lum_at(xl, y) + lum_at(xl, yd));
            let gy = (lum_at(xl, yd) + 2.0 * lum_at(x, yd) + lum_at(xr, yd))
                - (lum_at(xl, yu) + 2.0 * lum_at(x, yu) + lum_at(xr, yu));
            edges[y * w + x] = ((gx * gx + gy * gy).sqrt() * 0.75).clamp(0.0, 1.0);
        }
    }
    edges
}

/// Renders a clean-room local stylized version of `orig` matching `preset` and optional
/// `ref_moments` palette stats, deterministic per `variant`.
pub fn stylize_local(
    w: usize,
    h: usize,
    ch: usize,
    orig: &[f32],
    preset: RestylePreset,
    ref_moments: Option<ColorMoments>,
    variant: usize,
) -> Vec<f32> {
    let Some(total) = w.checked_mul(h).and_then(|n| n.checked_mul(ch)) else {
        return Vec::new();
    };
    if total == 0 || ch == 0 || orig.len() < total {
        return orig.get(..total).unwrap_or(&[]).to_vec();
    }

    let blur_r = match preset {
        RestylePreset::Painterly | RestylePreset::Watercolor => 3 + (variant % 2),
        RestylePreset::Anime | RestylePreset::InkWash => 2,
        RestylePreset::Sketch => 1,
        RestylePreset::Cyberpunk | RestylePreset::Vintage | RestylePreset::Noir => 1,
    };
    let coarse = separable_box_blur(w, h, ch, &orig[..total], blur_r);
    let edges = edge_strength_map(w, h, ch, &orig[..total]);
    let has_alpha = ch == 2 || ch >= 4;
    let color_ch = if has_alpha { ch - 1 } else { ch };

    let mut out = vec![0.0f32; total];
    let px_count = w * h;
    let v_shift = match variant % 3 {
        1 => 0.045f32,
        2 => -0.045f32,
        _ => 0.0,
    };

    for (i, &e) in edges.iter().enumerate().take(px_count) {
        let base = i * ch;
        let o_px = &orig[base..base + ch];
        let c_px = &coarse[base..base + ch];

        let r = o_px[0];
        let g = if color_ch >= 3 { o_px[1] } else { r };
        let b = if color_ch >= 3 { o_px[2] } else { r };
        let cr = c_px[0];
        let cg = if color_ch >= 3 { c_px[1] } else { cr };
        let cb = if color_ch >= 3 { c_px[2] } else { cr };

        let luma = 0.2126 * cr + 0.7152 * cg + 0.0722 * cb;

        let (nr, ng, nb) = match preset {
            RestylePreset::Painterly => {
                // Soft brush smoothing + stepped oil pigment + crisp edge impasto relief
                let q = |v: f32| (v * 7.0).round() / 7.0;
                let mix = |a: f32, b: f32| a * 0.45 + b * 0.55;
                let relief = (1.0 - e * 0.28).max(0.45);
                let rr = (mix(cr, q(cr)) * relief + 0.04 * (cr - luma) + v_shift).clamp(0.0, 1.0);
                let gg = (mix(cg, q(cg)) * relief + 0.04 * (cg - luma)).clamp(0.0, 1.0);
                let bb = (mix(cb, q(cb)) * relief + 0.04 * (cb - luma) - v_shift).clamp(0.0, 1.0);
                (rr, gg, bb)
            }
            RestylePreset::Watercolor => {
                // Translucent wash + soft paper lift + subtle pigment pooling at edges
                let wash = |v: f32| (v * 0.78 + luma * 0.10 + 0.14).clamp(0.0, 1.0);
                let pool = (1.0 - e * 0.35).clamp(0.55, 1.0);
                (
                    (wash(cr) * pool + v_shift * 0.6).clamp(0.0, 1.0),
                    (wash(cg) * pool).clamp(0.0, 1.0),
                    (wash(cb) * pool - v_shift * 0.6).clamp(0.0, 1.0),
                )
            }
            RestylePreset::Anime => {
                // Smooth cel-shaded bands + boosted saturation + crisp dark ink contours
                let cel = |v: f32| ((v * 4.5).round() / 4.5).clamp(0.0, 1.0);
                let ink = (1.0 - (e * 2.2 - 0.35).clamp(0.0, 0.85)).clamp(0.15, 1.0);
                let sat = 1.24;
                let sr = luma + (cel(cr) - luma) * sat + v_shift * 0.5;
                let sg = luma + (cel(cg) - luma) * sat;
                let sb = luma + (cel(cb) - luma) * sat - v_shift * 0.5;
                ((sr * ink).clamp(0.0, 1.0), (sg * ink).clamp(0.0, 1.0), (sb * ink).clamp(0.0, 1.0))
            }
            RestylePreset::Sketch => {
                // Warm paper base with graphite charcoal contours
                let line = (1.0 - (e * 1.9).clamp(0.0, 0.92)).clamp(0.05, 1.0);
                let paper = (0.88 + 0.12 * luma) * line;
                (
                    (paper + 0.02 + v_shift * 0.4).clamp(0.0, 1.0),
                    (paper + 0.01).clamp(0.0, 1.0),
                    (paper - 0.02).clamp(0.0, 1.0),
                )
            }
            RestylePreset::InkWash => {
                let ink = ((luma * 3.5).round() / 3.5 * 0.6 + luma * 0.4) * (1.0 - e * 0.72).clamp(0.2, 1.0);
                let tone = (ink * 0.94 + 0.05).clamp(0.0, 1.0);
                (tone, tone * 0.98, (tone * 0.95).clamp(0.0, 1.0))
            }
            RestylePreset::Cyberpunk => {
                // Electric cyan/blue shadows paired with neon magenta highlights + edge glow
                let hi = luma.powf(1.3);
                let lo = 1.0 - luma;
                let glow = e * 0.30;
                let rr = (r * 0.55 + hi * 0.62 + glow * 0.95 + v_shift).clamp(0.0, 1.0);
                let gg = (g * 0.50 + lo * 0.28 + glow * 0.42).clamp(0.0, 1.0);
                let bb = (b * 0.58 + lo * 0.46 + hi * 0.48 + glow * 0.95 - v_shift).clamp(0.0, 1.0);
                (rr, gg, bb)
            }
            RestylePreset::Vintage => {
                // Warm matte Kodachrome curve
                let sr = (r * 0.88 + 0.09 + v_shift * 0.5).clamp(0.0, 1.0);
                let sg = (g * 0.84 + 0.07).clamp(0.0, 1.0);
                let sb = (b * 0.72 + 0.10).clamp(0.0, 1.0);
                (sr, sg, sb)
            }
            RestylePreset::Noir => {
                // High-contrast silver gelatin monochrome
                let lum_raw = 0.299 * r + 0.587 * g + 0.114 * b;
                let c = (((lum_raw - 0.45) * 1.45 + 0.46 + v_shift * 0.3) * (1.0 - e * 0.15)).clamp(0.0, 1.0);
                (c, c, c)
            }
        };

        out[base] = nr;
        if color_ch >= 3 {
            out[base + 1] = ng;
            out[base + 2] = nb;
            if color_ch > 3 {
                out[(base + 3)..(base + color_ch)].copy_from_slice(&o_px[3..color_ch]);
            }
        }
        if has_alpha {
            out[base + color_ch] = o_px[color_ch];
        }
    }

    if let Some(moments) = ref_moments {
        apply_palette_transfer(w, h, ch, &mut out, moments, 0.72);
    }
    out
}

/// Non-destructively mixes `orig` and `styled` using the 3 Photoshop 2027 Restyle sliders:
/// 1. `style_strength`: interpolates style rendition strength `[0..1]`
/// 2. `preserve_color`: restores original YCbCr chrominance `[0..1]`
/// 3. `preserve_detail`: injects high-pass spatial details from `orig` `[0..1]`
pub fn mix_restyle(w: usize, h: usize, ch: usize, orig: &[f32], styled: &[f32], params: RestyleParams) -> Vec<f32> {
    let Some(total) = w.checked_mul(h).and_then(|n| n.checked_mul(ch)) else {
        return Vec::new();
    };
    if total == 0 || ch == 0 || orig.len() < total || styled.len() < total {
        return orig.get(..total).unwrap_or(&[]).to_vec();
    }

    let strength = params.style_strength.clamp(0.0, 1.0);
    let preserve_color = params.preserve_color.clamp(0.0, 1.0);
    let preserve_detail = params.preserve_detail.clamp(0.0, 1.0);

    let blurred_orig = if preserve_detail > 0.001 {
        separable_box_blur(w, h, ch, &orig[..total], 2)
    } else {
        Vec::new()
    };

    let has_alpha = ch == 2 || ch >= 4;
    let color_ch = if has_alpha { ch - 1 } else { ch };
    let mut out = vec![0.0f32; total];
    let px_count = w * h;

    for i in 0..px_count {
        let base = i * ch;
        let o_px = &orig[base..base + ch];
        let s_px = &styled[base..base + ch];

        if color_ch >= 3 {
            let or = o_px[0].clamp(0.0, 1.0);
            let og = o_px[1].clamp(0.0, 1.0);
            let ob = o_px[2].clamp(0.0, 1.0);

            let sr = or + (s_px[0].clamp(0.0, 1.0) - or) * strength;
            let sg = og + (s_px[1].clamp(0.0, 1.0) - og) * strength;
            let sb = ob + (s_px[2].clamp(0.0, 1.0) - ob) * strength;

            // Preserve Color in Rec.709 YCbCr space: keep stylized luma Y, blend chroma toward orig
            let (mut r, mut g, mut b) = if preserve_color > 0.001 {
                let oy = 0.2126 * or + 0.7152 * og + 0.0722 * ob;
                let ocb = (ob - oy) * 0.5389;
                let ocr = (or - oy) * 0.6350;

                let sy = 0.2126 * sr + 0.7152 * sg + 0.0722 * sb;
                let scb = (sb - sy) * 0.5389;
                let scr = (sr - sy) * 0.6350;

                let cb = scb + (ocb - scb) * preserve_color;
                let cr = scr + (ocr - scr) * preserve_color;

                let rr = (sy + 1.5748 * cr).clamp(0.0, 1.0);
                let gg = (sy - 0.1873 * cb - 0.4681 * cr).clamp(0.0, 1.0);
                let bb = (sy + 1.8556 * cb).clamp(0.0, 1.0);
                (rr, gg, bb)
            } else {
                (sr, sg, sb)
            };

            if preserve_detail > 0.001 && blurred_orig.len() >= base + 3 {
                let hp_r = or - blurred_orig[base];
                let hp_g = og - blurred_orig[base + 1];
                let hp_b = ob - blurred_orig[base + 2];
                let gain = preserve_detail * 1.15;
                r = (r + hp_r * gain).clamp(0.0, 1.0);
                g = (g + hp_g * gain).clamp(0.0, 1.0);
                b = (b + hp_b * gain).clamp(0.0, 1.0);
            }

            out[base] = r;
            out[base + 1] = g;
            out[base + 2] = b;
            for c in 3..color_ch {
                out[base + c] = o_px[c] + (s_px[c] - o_px[c]) * strength;
            }
        } else {
            let o0 = o_px[0].clamp(0.0, 1.0);
            let mut v = o0 + (s_px[0].clamp(0.0, 1.0) - o0) * strength;
            if preserve_detail > 0.001 && blurred_orig.len() > base {
                v = (v + (o0 - blurred_orig[base]) * preserve_detail * 1.15).clamp(0.0, 1.0);
            }
            out[base] = v;
        }

        if has_alpha {
            let oa = o_px[color_ch];
            let sa = s_px[color_ch];
            out[base + color_ch] = oa.max(oa + (sa - oa) * strength).clamp(0.0, 1.0);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_inference_covers_english_and_vietnamese_prompts() {
        assert_eq!(infer_preset("Impressionist oil painting"), RestylePreset::Painterly);
        assert_eq!(infer_preset("Tranh màu nước nhẹ nhàng"), RestylePreset::Watercolor);
        assert_eq!(infer_preset("Anime Studio style"), RestylePreset::Anime);
        assert_eq!(infer_preset("Cyberpunk neon city"), RestylePreset::Cyberpunk);
        assert_eq!(infer_preset("Phác thảo bút chì"), RestylePreset::Sketch);
        assert_eq!(infer_preset("Tranh thủy mặc"), RestylePreset::InkWash);
        assert_eq!(infer_preset("Black and white film noir"), RestylePreset::Noir);
        assert_eq!(infer_preset("Vintage Kodachrome 70s"), RestylePreset::Vintage);
    }

    #[test]
    fn mix_restyle_respects_all_three_sliders_and_zero_dimensions() {
        assert!(mix_restyle(0, 0, 4, &[], &[], RestyleParams::default()).is_empty());

        // Red checkerboard original vs solid blue styled image
        let (w, h, ch) = (16, 16, 4);
        let mut orig = vec![0.0f32; w * h * ch];
        let mut styled = vec![0.0f32; w * h * ch];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * ch;
                let hi = ((x + y) % 2 == 0) as u8 as f32;
                orig[i] = 0.55 + 0.35 * hi;
                orig[i + 1] = 0.12 + 0.10 * hi;
                orig[i + 2] = 0.10;
                orig[i + 3] = 1.0;

                styled[i] = 0.15;
                styled[i + 1] = 0.20;
                styled[i + 2] = 0.85;
                styled[i + 3] = 1.0;
            }
        }

        // Strength = 0 => exact original
        let zero_str = mix_restyle(w, h, ch, &orig, &styled, RestyleParams::from_percent(0.0, 0.0, 0.0));
        assert!((zero_str[0] - orig[0]).abs() < 1e-4);
        assert!((zero_str[2] - orig[2]).abs() < 1e-4);

        // Preserve Color = 100% keeps reddish hue even at full style strength
        let keep_col = mix_restyle(w, h, ch, &orig, &styled, RestyleParams::from_percent(100.0, 100.0, 0.0));
        assert!(keep_col[0] > keep_col[2], "red channel should exceed blue when preserveColor=100%");

        // Preserve Detail = 100% retains high-pass checkerboard contrast between neighbors
        let no_detail = mix_restyle(w, h, ch, &orig, &styled, RestyleParams::from_percent(100.0, 0.0, 0.0));
        let full_detail = mix_restyle(w, h, ch, &orig, &styled, RestyleParams::from_percent(100.0, 0.0, 100.0));
        let diff_no_det = (no_detail[0] - no_detail[4]).abs();
        let diff_full_det = (full_detail[0] - full_detail[4]).abs();
        assert!(diff_full_det > diff_no_det + 0.1);
    }

    #[test]
    fn stylize_local_works_with_palette_transfer_and_grayscale() {
        let (w, h) = (12, 12);
        let orig_rgb = vec![0.4f32; w * h * 4];
        let warm_ref = ColorMoments { mean: [0.85, 0.55, 0.20], std: [0.15, 0.12, 0.10] };
        let styled = stylize_local(w, h, 4, &orig_rgb, RestylePreset::Watercolor, Some(warm_ref), 0);
        assert_eq!(styled.len(), w * h * 4);
        assert!(styled[0] > styled[2], "palette transfer should warm up output");

        let orig_gray = vec![0.5f32; w * h];
        let styled_gray = stylize_local(w, h, 1, &orig_gray, RestylePreset::Sketch, None, 1);
        assert_eq!(styled_gray.len(), w * h);
    }
}
