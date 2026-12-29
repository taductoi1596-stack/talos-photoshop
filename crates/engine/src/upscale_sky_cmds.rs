//! Stage 4 commands: AI Generative Upscale (`image.generativeUpscale`) and Sky Replacement
//! (`edit.skyReplacement`).
//!
//! - `image.generativeUpscale`: Super-resolution up to 4x with JPEG artifact reduction, detail
//!   preservation, optional local ONNX Real-ESRGAN (when an `.onnx` model + ONNX Runtime exist in
//!   `TALOS_PHOTOSHOP_AI_DIR`), and clean-room tiled edge-directed fallback (`talos_photoshop_algo::upscale`).
//! - `edit.skyReplacement`: Detects sky via `talos_photoshop_algo::segment::sky::select_sky` +
//!   guided-filter mask refinement, places a preset or custom sky, harmonizes foreground lighting &
//!   color, and outputs a non-destructive `"Sky Replacement"` group layer in one Undo step.

use std::collections::HashMap;

use talos_photoshop_algo::matting::{RefineParams, refine_mask, region_reader};
use talos_photoshop_algo::resample::Resample;
use talos_photoshop_algo::segment::Sampler;
use talos_photoshop_algo::segment::sky::{self, SkyParams};
use talos_photoshop_algo::sky_replace::{
    SkyPreset, SkyReplaceParams, compute_sky_ambient_stats, harmonize_foreground, place_and_grade_sky,
    render_preset_sky,
};
use talos_photoshop_algo::upscale::{UpscaleParams, upscale_surface};
use talos_photoshop_color::{ColorMode, PixelFormat, SampleType};
use talos_photoshop_doc::{Document, Layer, LayerContent, LayerId, LayerMask, MAX_GROUP_DEPTH};
use talos_photoshop_geom::Rect;
use talos_photoshop_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

const MAX_UPSCALE_FACTOR: f64 = 4.0;
#[cfg(not(target_arch = "wasm32"))]
const MAX_CUSTOM_SKY_BYTES: u64 = 32 << 20;
const MAX_SKY_PIXELS: u64 = 32_000_000;

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams {
        cmd: cmd.into(),
        msg: msg.into(),
    }
}

fn opt_num(p: &Value, cmd: &str, key: &str, min: f64, max: f64, default: f64) -> Result<f64> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v
                .as_f64()
                .filter(|x| x.is_finite())
                .ok_or_else(|| bad(cmd, format!("`{key}` must be a finite number")))?;
            if n < min || n > max {
                return Err(bad(cmd, format!("`{key}` must be in {min}..={max}")));
            }
            Ok(n)
        }
    }
}

struct CompositeSampler<'a>(&'a Document);

impl Sampler for CompositeSampler<'_> {
    fn rgba(&self, r: Rect) -> Vec<[f32; 4]> {
        talos_photoshop_compose::render(self.0, r).px
    }
}

fn collect_raster_surfaces(layers: &[Layer], out: &mut HashMap<LayerId, Surface>, depth: usize) {
    if depth >= MAX_GROUP_DEPTH {
        return;
    }
    for l in layers {
        match &l.content {
            LayerContent::Raster(s) => {
                out.insert(l.id, s.clone());
            }
            LayerContent::Group(g) => collect_raster_surfaces(&g.children, out, depth + 1),
            _ => {}
        }
    }
}

fn replace_raster_surfaces(layers: &mut [Layer], upscaled: &HashMap<LayerId, Surface>, depth: usize) {
    if depth >= MAX_GROUP_DEPTH {
        return;
    }
    for l in layers {
        match &mut l.content {
            LayerContent::Raster(s) => {
                if let Some(new_surf) = upscaled.get(&l.id) {
                    *s = new_surf.clone();
                }
            }
            LayerContent::Group(g) => replace_raster_surfaces(&mut g.children, upscaled, depth + 1),
            _ => {}
        }
    }
}

fn surface_from_rgba(fmt: PixelFormat, w: u32, h: u32, rgba: &[f32]) -> Result<Surface> {
    let ch = fmt.channels();
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| EngineError::Other("surface dimension overflow".into()))?;
    if rgba.len() < expected {
        return Err(EngineError::Other("RGBA buffer shorter than canvas dimensions".into()));
    }
    let mut out_px = Vec::with_capacity((w as usize).saturating_mul(h as usize).saturating_mul(ch));
    for px in rgba.chunks_exact(4).take((w as usize).saturating_mul(h as usize)) {
        match fmt.mode {
            ColorMode::Grayscale => {
                let luma = (0.2126 * px[0] + 0.7152 * px[1] + 0.0722 * px[2]).clamp(0.0, 1.0);
                out_px.push(luma);
                if fmt.alpha {
                    out_px.push(px[3].clamp(0.0, 1.0));
                }
            }
            _ => {
                out_px.push(px[0].clamp(0.0, 1.0));
                if ch >= 2 {
                    out_px.push(px[1].clamp(0.0, 1.0));
                }
                if ch >= 3 {
                    out_px.push(px[2].clamp(0.0, 1.0));
                }
                if fmt.alpha && ch >= 4 {
                    out_px.push(px[3].clamp(0.0, 1.0));
                }
                if ch > 4 {
                    out_px.extend(std::iter::repeat_n(0.0, ch - 4));
                }
            }
        }
    }
    let mut surf = Surface::new(fmt);
    surf.write_region(Rect::from_xywh(0, 0, w, h), &out_px);
    Ok(surf)
}

fn mask_surface_from_slice(depth: SampleType, w: u32, h: u32, vals: &[f32]) -> Surface {
    let mut surf = Surface::with_default(PixelFormat::GRAY8.with_sample(depth), &[1.0]);
    surf.write_region(Rect::from_xywh(0, 0, w, h), vals);
    surf
}

#[cfg(not(target_arch = "wasm32"))]
fn try_local_esrgan_onnx(
    src: &Surface,
    bounds: Rect,
    dst_w: u32,
    dst_h: u32,
    params: &UpscaleParams,
) -> Option<Surface> {
    let data_dir = crate::local_ai::data_dir().ok()?;
    let runtime_asset = crate::local_ai::RUNTIME_ASSET.as_ref()?;
    let runtime_path = crate::local_ai::runtime_path_in(&data_dir, runtime_asset);
    if !runtime_path.is_file() {
        return None;
    }
    let candidates = [
        data_dir.join("realesrgan-x4plus.onnx"),
        data_dir.join("realesrgan.onnx"),
        data_dir.join("models").join("realesrgan-x4plus.onnx"),
        data_dir.join("models").join("realesrgan.onnx"),
    ];
    let model_path = candidates.into_iter().find(|p| p.is_file())?;

    let fmt = src.format();
    if fmt.mode != ColorMode::Rgb || bounds.is_empty() {
        return None;
    }
    // Keep ONNX memory safely bounded for single-shot tiles <= 512px per side
    let sw = bounds.width() as usize;
    let sh = bounds.height() as usize;
    if sw > 512 || sh > 512 {
        return None;
    }

    let env = ort::init_from(&runtime_path)
        .ok()?
        .with_name("talos-photoshop-upscale")
        .build()
        .ok()?;
    let mut sess = ort::session::Session::builder(&env)
        .and_then(|mut b| b.commit_from_file(&model_path))
        .ok()?;

    let in_name = sess.inputs().first()?.name().to_string();
    let out_name = sess.outputs().first()?.name().to_string();

    let ch = fmt.channels();
    let mut src_px = Vec::new();
    src.read_region_into(bounds, &mut src_px);
    if src_px.len() < sw * sh * ch {
        return None;
    }

    // Prepare [1, 3, sh, sw] NCHW input tensor
    let mut nchw = vec![0.0f32; 3 * sw * sh];
    let plane = sw * sh;
    for i in 0..plane {
        let base = i * ch;
        nchw[i] = src_px[base].clamp(0.0, 1.0);
        nchw[plane + i] = src_px[base + 1].clamp(0.0, 1.0);
        nchw[2 * plane + i] = src_px[base + 2].clamp(0.0, 1.0);
    }

    let tensor = ort::value::Tensor::from_array(([1i64, 3, sh as i64, sw as i64], nchw)).ok()?;
    let outputs = sess.run(ort::inputs![in_name.as_str() => tensor]).ok()?;
    let out_val = outputs.get(out_name.as_str())?;
    let (shape, out_data) = out_val.try_extract_tensor::<f32>().ok()?;
    if shape.len() != 4 || shape[2] <= 0 || shape[3] <= 0 {
        return None;
    }
    let oh = shape[2] as usize;
    let ow = shape[3] as usize;
    let o_plane = ow.checked_mul(oh)?;
    if out_data.len() < 3 * o_plane {
        return None;
    }

    // Convert ONNX RGB NCHW + upscaled alpha back into RGBA f32
    let mut esrgan_rgba = Vec::with_capacity(o_plane * 4);
    for i in 0..o_plane {
        esrgan_rgba.push(out_data[i].clamp(0.0, 1.0));
        esrgan_rgba.push(out_data[o_plane + i].clamp(0.0, 1.0));
        esrgan_rgba.push(out_data[2 * o_plane + i].clamp(0.0, 1.0));
        esrgan_rgba.push(1.0);
    }
    let mut esrgan_surf = surface_from_rgba(fmt, ow as u32, oh as u32, &esrgan_rgba).ok()?;
    if fmt.alpha {
        // Re-apply clean non-ringed alpha channel via local upscaler
        let alpha_src = upscale_surface(src, bounds, ow as u32, oh as u32, params).ok()?;
        let mut e_buf = Vec::new();
        let mut a_buf = Vec::new();
        let r_out = Rect::from_xywh(0, 0, ow as u32, oh as u32);
        esrgan_surf.read_region_into(r_out, &mut e_buf);
        alpha_src.read_region_into(r_out, &mut a_buf);
        let a_idx = ch.saturating_sub(1);
        for (ep, ap) in e_buf.chunks_exact_mut(ch).zip(a_buf.chunks_exact(ch)) {
            if let Some(slot) = ep.get_mut(a_idx) {
                *slot = ap[a_idx];
            }
        }
        esrgan_surf.write_region(r_out, &e_buf);
    }

    if ow as u32 == dst_w && oh as u32 == dst_h {
        Some(esrgan_surf)
    } else {
        Some(talos_photoshop_algo::resample::resize_surface(
            &esrgan_surf,
            dst_w as f64 / ow.max(1) as f64,
            dst_h as f64 / oh.max(1) as f64,
            Resample::BicubicSharper,
        ))
    }
}

fn upscale_single_surface(
    src: &Surface,
    bounds: Rect,
    dst_w: u32,
    dst_h: u32,
    params: &UpscaleParams,
    _engine: &str,
) -> Result<(Surface, &'static str)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(esrgan) = try_local_esrgan_onnx(src, bounds, dst_w, dst_h, params) {
            return Ok((esrgan, "local-esrgan-onnx"));
        }
    }

    let local = upscale_surface(src, bounds, dst_w, dst_h, params).map_err(EngineError::Other)?;
    Ok((local, "local-superres"))
}

fn generative_upscale(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "image.generativeUpscale";
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let doc_clone = d.doc.clone();
    let (ow, oh) = (doc_clone.size.width, doc_clone.size.height);
    if ow == 0 || oh == 0 {
        return Err(EngineError::Other("document has zero dimensions".into()));
    }

    let scale = opt_num(p, CMD, "scale", 1.0, MAX_UPSCALE_FACTOR, 2.0)?;
    let pw = match p.get("width") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let w = v
                .as_f64()
                .filter(|x| x.is_finite() && *x >= 1.0)
                .ok_or_else(|| bad(CMD, "`width` must be a positive finite number"))?;
            Some(w)
        }
    };
    let ph = match p.get("height") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let h = v
                .as_f64()
                .filter(|x| x.is_finite() && *x >= 1.0)
                .ok_or_else(|| bad(CMD, "`height` must be a positive finite number"))?;
            Some(h)
        }
    };

    let (nw_f, nh_f) = match (pw, ph) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * oh as f64 / ow as f64),
        (None, Some(h)) => (h * ow as f64 / oh as f64, h),
        (None, None) => (ow as f64 * scale, oh as f64 * scale),
    };
    if nw_f > 300_000.0 || nh_f > 300_000.0 {
        return Err(bad(CMD, "target dimensions exceed 300,000 px limit"));
    }
    let nw = nw_f.round().clamp(1.0, 300_000.0) as u32;
    let nh = nh_f.round().clamp(1.0, 300_000.0) as u32;
    let eff_scale = ((nw as f64 / ow as f64).max(nh as f64 / oh as f64)) as f32;
    if eff_scale as f64 > MAX_UPSCALE_FACTOR + 0.05 {
        return Err(bad(CMD, "generative upscale supports up to 4x magnification"));
    }

    let denoise_jpeg = opt_num(p, CMD, "denoiseJpeg", 0.0, 100.0, 35.0)? as f32;
    let sharpen = opt_num(p, CMD, "sharpen", 0.0, 100.0, 40.0)? as f32;
    let preserve_detail = opt_num(p, CMD, "preserveDetail", 0.0, 100.0, 70.0)? as f32;
    let engine = match p.get("engine") {
        None | Some(Value::Null) => "auto",
        Some(Value::String(s)) => match s.trim() {
            "auto" | "local" => s.trim(),
            "cloud" => {
                return Err(EngineError::Disabled(
                    CMD.into(),
                    "Cloud AI has been removed; Talos Photoshop runs locally only".into(),
                ));
            }
            _ => return Err(bad(CMD, "`engine` must be `auto` or `local`")),
        },
        Some(_) => return Err(bad(CMD, "`engine` must be a string")),
    };

    crate::image_cmds::check_resample_budget(CMD, &doc_clone, nw, nh, ", or choose a smaller scale factor")?;

    let params = UpscaleParams::from_percent(eff_scale.clamp(1.0, 4.0), denoise_jpeg, sharpen, preserve_detail);
    let orig_canvas = Rect::from_xywh(0, 0, ow, oh);

    let mut orig_rasters = HashMap::new();
    collect_raster_surfaces(&doc_clone.layers, &mut orig_rasters, 0);

    let mut new_rasters = HashMap::new();
    let mut engine_used = "local-superres";
    for (id, surf) in orig_rasters {
        let (up, used) = upscale_single_surface(&surf, orig_canvas, nw, nh, &params, engine)?;
        engine_used = used;
        new_rasters.insert(id, up);
    }

    if (nw, nh) != (ow, oh) {
        let (sx, sy) = (f64::from(nw) / f64::from(ow), f64::from(nh) / f64::from(oh));
        s.set_sampler_map(talos_photoshop_geom::Affine { m: [sx, 0.0, 0.0, sy, 0.0, 0.0] });
    }

    s.edit("Generative Upscale", |doc, _| {
        crate::image_cmds::resample_doc(doc, nw, nh, Resample::PreserveDetails);
        replace_raster_surfaces(&mut doc.layers, &new_rasters, 0);
        Ok(())
    })?;

    Ok(json!({
        "width": nw,
        "height": nh,
        "scale": (eff_scale * 100.0).round() / 100.0,
        "engineUsed": engine_used,
    }))
}

fn decode_sky_image_bytes(spec: &str) -> std::result::Result<Vec<u8>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("skyImage cannot be empty".into());
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (_, b64) = rest
            .split_once(";base64,")
            .ok_or_else(|| "skyImage data URI must contain `;base64,`".to_string())?;
        let cleaned: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        return talos_photoshop_paint::tile::b64_decode(&cleaned)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| "skyImage base64 payload is invalid".to_string());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = std::path::Path::new(trimmed);
        let meta = std::fs::metadata(path).map_err(|e| format!("cannot read skyImage `{trimmed}`: {e}"))?;
        if meta.len() > MAX_CUSTOM_SKY_BYTES {
            return Err("skyImage file exceeds 32 MiB limit".into());
        }
        std::fs::read(path).map_err(|e| format!("cannot read skyImage `{trimmed}`: {e}"))
    }
    #[cfg(target_arch = "wasm32")]
    Err("skyImage file paths are not supported on WebAssembly; pass a data URI".into())
}

fn load_custom_sky_rgba(spec: &str) -> std::result::Result<(Vec<f32>, usize, usize), String> {
    let raw = decode_sky_image_bytes(spec)?;
    let img = talos_photoshop_codecs::decode(&raw).map_err(|e| format!("cannot decode skyImage: {e}"))?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 || (w as u64).saturating_mul(h as u64) > MAX_SKY_PIXELS {
        return Err("skyImage dimensions are invalid or too large".into());
    }
    let layout = img.layout();
    if layout.is_cmyk() {
        return Err("CMYK skyImage is not supported".into());
    }
    let ch = layout.channels();
    let colours = layout.color_channels();
    let norm = img.to_normalized();
    if norm.len() < w.saturating_mul(h).saturating_mul(ch) {
        return Err("skyImage pixel buffer is truncated".into());
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for i in 0..(w * h) {
        let base = i * ch;
        let r = norm[base].clamp(0.0, 1.0);
        let g = if colours >= 3 { norm[base + 1].clamp(0.0, 1.0) } else { r };
        let b = if colours >= 3 { norm[base + 2].clamp(0.0, 1.0) } else { r };
        let a = if layout.has_alpha() && ch > colours {
            norm[base + ch - 1].clamp(0.0, 1.0)
        } else {
            1.0
        };
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }
    Ok((rgba, w, h))
}

fn sky_replacement(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "edit.skyReplacement";
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let doc_clone = d.doc.clone();
    let (w, h) = (doc_clone.size.width, doc_clone.size.height);
    if w == 0 || h == 0 {
        return Err(EngineError::Other("document has zero dimensions".into()));
    }
    let px_total = u64::from(w).saturating_mul(u64::from(h));
    if px_total > MAX_SKY_PIXELS {
        return Err(bad(CMD, "Sky Replacement supports canvases up to 32 megapixels"));
    }

    let preset = match p.get("preset") {
        None | Some(Value::Null) => SkyPreset::ClearBlue,
        Some(Value::String(s)) => SkyPreset::from_id(s)
            .ok_or_else(|| bad(CMD, format!("unknown sky `preset`: `{s}`")))?,
        Some(_) => return Err(bad(CMD, "`preset` must be a string")),
    };

    let custom_sky = match p.get("skyImage") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(load_custom_sky_rgba(s).map_err(|m| bad(CMD, m))?),
        Some(_) => return Err(bad(CMD, "`skyImage` must be a file path or data URI string")),
    };

    let brightness = (opt_num(p, CMD, "brightness", -100.0, 100.0, 0.0)? / 100.0) as f32;
    let temperature = (opt_num(p, CMD, "temperature", -100.0, 100.0, 0.0)? / 100.0) as f32;
    let scale = (opt_num(p, CMD, "scale", 50.0, 300.0, 100.0)? / 100.0) as f32;
    let offset_x = (opt_num(p, CMD, "shiftX", -100.0, 100.0, 0.0)? / 100.0) as f32;
    let offset_y = (opt_num(p, CMD, "shiftY", -100.0, 100.0, 0.0)? / 100.0) as f32;
    let flip = match p.get("flip") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad(CMD, "`flip` must be a boolean")),
    };
    let shift_edge = opt_num(p, CMD, "shiftEdge", -100.0, 100.0, 0.0)? as f32;
    let fade_edge = opt_num(p, CMD, "fadeEdge", 0.0, 100.0, 25.0)? as f32;
    let foreground_lighting = (opt_num(p, CMD, "foregroundLighting", 0.0, 100.0, 45.0)? / 100.0) as f32;
    let foreground_color = (opt_num(p, CMD, "foregroundColor", 0.0, 100.0, 45.0)? / 100.0) as f32;
    let threshold = opt_num(p, CMD, "threshold", 0.0, 100.0, 50.0)? as f32;

    let canvas = doc_clone.bounds();
    let sampler = CompositeSampler(&doc_clone);
    let raw_sky_reg = sky::select_sky(
        &sampler,
        canvas,
        SkyParams {
            threshold,
            softness: 50.0,
        },
    )
    .ok_or_else(|| EngineError::Other("No sky was detected in the document".into()))?;

    let refine_params = RefineParams {
        radius: 4.0,
        smart_radius: true,
        smooth: fade_edge * 0.25,
        feather: fade_edge * 0.14,
        contrast: 8.0,
        shift_edge,
    };
    let refined_sky = refine_mask(&sampler, &region_reader(&raw_sky_reg), canvas, canvas, &refine_params)
        .ok_or_else(|| EngineError::Other("No sky remained after edge refinement".into()))?;

    let (uw, uh) = (w as usize, h as usize);
    let mut sky_mask_vals = Vec::with_capacity(uw * uh);
    let mut sky_cov_sum = 0.0f64;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let v = refined_sky.at(x, y).clamp(0.0, 1.0);
            sky_mask_vals.push(v);
            sky_cov_sum += f64::from(v);
        }
    }
    let sky_coverage = ((sky_cov_sum / (uw * uh).max(1) as f64) * 1000.0).round() / 10.0;

    let sky_params = SkyReplaceParams {
        preset,
        brightness,
        temperature,
        scale,
        offset_x,
        offset_y,
        flip,
        shift_edge,
        fade_edge,
        foreground_lighting,
        foreground_color,
    };

    let sky_rgba = match custom_sky {
        Some((ref buf, cw, ch)) => {
            place_and_grade_sky(buf, cw, ch, uw, uh, &sky_params).map_err(EngineError::Other)?
        }
        None => render_preset_sky(uw, uh, &sky_params),
    };
    let ambient = compute_sky_ambient_stats(&sky_rgba, uw, uh);

    let comp_px = talos_photoshop_compose::render(&doc_clone, canvas).px;
    let comp_rgba: Vec<f32> = comp_px.into_iter().flat_map(|p| p.into_iter()).collect();
    let (fg_rgba, fg_mask_vals) = harmonize_foreground(
        &comp_rgba,
        &sky_mask_vals,
        ambient,
        uw,
        uh,
        foreground_lighting,
        foreground_color,
    );

    let fmt = doc_clone.pixel_format();
    let sky_surface = surface_from_rgba(fmt, w, h, &sky_rgba)?;
    let sky_mask = LayerMask {
        surface: mask_surface_from_slice(doc_clone.depth, w, h, &sky_mask_vals),
        ..LayerMask::reveal_all()
    };
    let mut sky_layer = Layer::new("Sky", LayerContent::Raster(sky_surface));
    sky_layer.mask = Some(sky_mask);

    let fg_surface = surface_from_rgba(fmt, w, h, &fg_rgba)?;
    let fg_mask = LayerMask {
        surface: mask_surface_from_slice(doc_clone.depth, w, h, &fg_mask_vals),
        ..LayerMask::reveal_all()
    };
    let mut fg_layer = Layer::new("Foreground Lighting & Color", LayerContent::Raster(fg_surface));
    fg_layer.mask = Some(fg_mask);

    let group = Layer::group("Sky Replacement", vec![sky_layer, fg_layer]);
    let group_id = group.id;

    s.edit("Sky Replacement", |doc, active| {
        doc.layers.push(group);
        *active = Some(group_id);
        Ok(())
    })?;

    Ok(json!({
        "groupLayer": group_id.0,
        "preset": preset.id(),
        "skyCoverage": sky_coverage,
        "customSky": custom_sky.is_some(),
    }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "image.generativeUpscale",
            label: "Generative Upscale…",
            menu: &["Image"],
            shortcut: None,
            params: r#"{"scale":1.0..4.0=2.0,"width":px?,"height":px?,"denoiseJpeg":0..100=35,"sharpen":0..100=40,"preserveDetail":0..100=70,"engine":"auto|local"="auto"}"#,
            enabled: has_doc,
            run: generative_upscale,
            journal: true,
        },
        CommandSpec {
            id: "edit.skyReplacement",
            label: "Sky Replacement…",
            menu: &["Edit"],
            shortcut: None,
            params: r#"{"preset":"clearBlue|goldenSunset|dramaticStorm|twilight|pastelDawn|starryNight"="clearBlue","skyImage":string?,"brightness":-100..100=0,"temperature":-100..100=0,"scale":50..300=100,"shiftX":-100..100=0,"shiftY":-100..100=0,"flip":bool=false,"shiftEdge":-100..100=0,"fadeEdge":0..100=25,"foregroundLighting":0..100=45,"foregroundColor":0..100=45,"threshold":0..100=50}"#,
            enabled: has_doc,
            run: sky_replacement,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_landscape_doc(s: &mut Session, w: u32, h: u32) {
        s.execute("file.new", json!({"width": w, "height": h})).unwrap();
        let mut rgba = vec![0.0f32; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                if y < h / 2 {
                    // Bright blue sky in upper half
                    rgba[idx] = 0.25;
                    rgba[idx + 1] = 0.58;
                    rgba[idx + 2] = 0.96;
                    rgba[idx + 3] = 1.0;
                } else {
                    // Earthy dark green/brown textured terrain in lower half
                    let checker = if ((x / 4) + (y / 4)) % 2 == 0 { 0.08 } else { 0.0 };
                    rgba[idx] = 0.16 + checker;
                    rgba[idx + 1] = 0.28 + checker;
                    rgba[idx + 2] = 0.12;
                    rgba[idx + 3] = 1.0;
                }
            }
        }
        s.edit("Paint Landscape", |doc, active| {
            let lid = active.unwrap();
            let layer = doc.layer_mut(lid).unwrap();
            if let Some(surf) = layer.surface_mut() {
                surf.write_region(Rect::from_xywh(0, 0, w, h), &rgba);
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn generative_upscale_scales_document_and_supports_undo() {
        let mut s = Session::new();
        paint_landscape_doc(&mut s, 24, 16);
        let res = s
            .execute(
                "image.generativeUpscale",
                json!({"scale": 2.0, "denoiseJpeg": 40, "sharpen": 50, "preserveDetail": 80, "engine": "local"}),
            )
            .unwrap();
        assert_eq!(res["width"], 48);
        assert_eq!(res["height"], 32);
        assert_eq!(res["engineUsed"], "local-superres");
        assert_eq!(s.active().unwrap().doc.size.width, 48);

        // Undo restores exact original size
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active().unwrap().doc.size.width, 24);
        assert_eq!(s.active().unwrap().doc.size.height, 16);

        // Graceful errors on hostile params
        assert!(s.execute("image.generativeUpscale", json!({"scale": 9.0})).is_err());
        assert!(s.execute("image.generativeUpscale", json!({"engine": "bogus"})).is_err());
        assert!(s.execute("image.generativeUpscale", json!({"width": -5})).is_err());
    }

    #[test]
    fn sky_replacement_creates_nondestructive_group_with_sky_and_foreground() {
        let mut s = Session::new();
        paint_landscape_doc(&mut s, 48, 36);
        let before_layers = s.active().unwrap().doc.layers.len();
        let res = s
            .execute(
                "edit.skyReplacement",
                json!({
                    "preset": "goldenSunset",
                    "brightness": 10,
                    "temperature": 25,
                    "foregroundLighting": 60,
                    "foregroundColor": 70
                }),
            )
            .unwrap();
        assert_eq!(res["preset"], "goldenSunset");
        let cov = res["skyCoverage"].as_f64().unwrap();
        assert!(cov > 20.0, "expected sky coverage > 20%, got {cov}");

        let doc = &s.active().unwrap().doc;
        assert_eq!(doc.layers.len(), before_layers + 1);
        let top = doc.layers.last().unwrap();
        assert_eq!(top.name, "Sky Replacement");
        let LayerContent::Group(ref g) = top.content else {
            panic!("expected Sky Replacement group layer");
        };
        assert_eq!(g.children.len(), 2);
        assert_eq!(g.children[0].name, "Sky");
        assert!(g.children[0].mask.is_some());
        assert_eq!(g.children[1].name, "Foreground Lighting & Color");
        assert!(g.children[1].mask.is_some());

        // Single undo removes entire Sky Replacement group cleanly
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active().unwrap().doc.layers.len(), before_layers);

        // Graceful errors on invalid preset / missing sky
        assert!(s.execute("edit.skyReplacement", json!({"preset": "neonMars"})).is_err());
        assert!(s.execute("edit.skyReplacement", json!({"scale": 500})).is_err());
    }
}
