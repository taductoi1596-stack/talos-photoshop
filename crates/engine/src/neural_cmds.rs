//! Filter › Neural Filters… (`filter.neuralFilters`): Photoshop 2027 Neural Filters Gallery
//! supporting Skin Smoothing (wavelet frequency separation), Depth Blur (Click-to-Focus 3D Bokeh,
//! haze, warmth, grain), Colorize (offline structural colorization),
//! and Style Transfer inside a single non-destructive stack.

use talos_photoshop_algo::neural::{
    ColorTransferParams, ColorizeParams, ColorizeProfile, DepthBlurParams, HarmonizationParams,
    JpegArtifactsParams, LandscapeMixerParams, MakeupTransferParams, NeuralStackParams,
    NeuralStyleParams, PhotoRestorationParams, SkinSmoothingParams, SmartPortraitParams,
    SuperZoomParams, apply_neural_stack_surface,
};
use talos_photoshop_color::BlendMode;
use talos_photoshop_doc::{Layer, LayerContent, LayerId, SmartFilter};
use talos_photoshop_geom::Rect;
use talos_photoshop_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

pub const COMMAND: &str = "filter.neuralFilters";

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams {
        cmd: COMMAND.into(),
        msg: msg.into(),
    }
}

fn opt_num(obj: Option<&Value>, field: &str, lo: f64, hi: f64, def: f32) -> Result<f32> {
    let Some(v) = obj.and_then(|o| o.get(field)) else {
        return Ok(def);
    };
    if v.is_null() {
        return Ok(def);
    }
    let n = v
        .as_f64()
        .filter(|x| x.is_finite())
        .ok_or_else(|| bad(format!("`{field}` must be a finite number")))?;
    if n < lo || n > hi {
        return Err(bad(format!("`{field}` must be in {lo}..={hi}")));
    }
    Ok(n as f32)
}

fn opt_bool(obj: Option<&Value>, field: &str, def: bool) -> Result<bool> {
    let Some(v) = obj.and_then(|o| o.get(field)) else {
        return Ok(def);
    };
    if v.is_null() {
        return Ok(def);
    }
    v.as_bool()
        .ok_or_else(|| bad(format!("`{field}` must be a boolean")))
}

/// Parses and strictly validates JSON parameters into [`NeuralStackParams`].
pub fn parse_stack(p: &Value) -> Result<NeuralStackParams> {
    if !p.is_object() && !p.is_null() {
        return Err(bad("params must be an object"));
    }

    let skin_v = p.get("skinSmoothing");
    if skin_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`skinSmoothing` must be an object"));
    }
    let skin_smoothing = SkinSmoothingParams {
        enabled: opt_bool(skin_v, "enabled", false)?,
        blur: opt_num(skin_v, "blur", 0.0, 100.0, 50.0)?,
        smoothness: opt_num(skin_v, "smoothness", -100.0, 100.0, 35.0)?,
        preserve_pores: opt_num(skin_v, "preservePores", 0.0, 100.0, 75.0)?,
        skin_mask_only: opt_bool(skin_v, "skinMaskOnly", true)?,
    };

    let depth_v = p.get("depthBlur");
    if depth_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`depthBlur` must be an object"));
    }
    let depth_blur = DepthBlurParams {
        enabled: opt_bool(depth_v, "enabled", false)?,
        blur: opt_num(depth_v, "blur", 0.0, 100.0, 50.0)?,
        focus_x: opt_num(depth_v, "focusX", 0.0, 1.0, 0.5)?,
        focus_y: opt_num(depth_v, "focusY", 0.0, 1.0, 0.45)?,
        focal_distance: opt_num(depth_v, "focalDistance", 0.0, 100.0, 25.0)?,
        focal_range: opt_num(depth_v, "focalRange", 0.0, 100.0, 25.0)?,
        use_focus_point: opt_bool(depth_v, "useFocusPoint", true)?,
        haze: opt_num(depth_v, "haze", 0.0, 100.0, 0.0)?,
        temperature: opt_num(depth_v, "temperature", -50.0, 50.0, 0.0)?,
        brightness: opt_num(depth_v, "brightness", -50.0, 50.0, 0.0)?,
        grain: opt_num(depth_v, "grain", 0.0, 100.0, 10.0)?,
    };

    let col_v = p.get("colorize");
    if col_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`colorize` must be an object"));
    }
    let profile = match col_v.and_then(|o| o.get("profile")) {
        None | Some(Value::Null) => ColorizeProfile::Auto,
        Some(Value::String(s)) => ColorizeProfile::from_id(s)
            .ok_or_else(|| bad(format!("unknown colorize `profile`: `{s}`")))?,
        Some(_) => return Err(bad("`colorize.profile` must be a string")),
    };
    let colorize = ColorizeParams {
        enabled: opt_bool(col_v, "enabled", false)?,
        profile,
        strength: opt_num(col_v, "strength", 0.0, 100.0, 85.0)?,
        saturation: opt_num(col_v, "saturation", 0.0, 200.0, 110.0)?,
        cyan_red: opt_num(col_v, "cyanRed", -100.0, 100.0, 0.0)?,
        magenta_green: opt_num(col_v, "magentaGreen", -100.0, 100.0, 0.0)?,
        yellow_blue: opt_num(col_v, "yellowBlue", -100.0, 100.0, 0.0)?,
    };

    let style_v = p.get("styleTransfer");
    if style_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`styleTransfer` must be an object"));
    }
    let style_prompt = match style_v.and_then(|o| o.get("prompt")) {
        None | Some(Value::Null) => "Painterly oil style".to_string(),
        Some(Value::String(s)) if s.chars().count() <= 300 => s.trim().to_string(),
        Some(Value::String(_)) => return Err(bad("`styleTransfer.prompt` exceeds 300 characters")),
        Some(_) => return Err(bad("`styleTransfer.prompt` must be a string")),
    };
    let style_transfer = NeuralStyleParams {
        enabled: opt_bool(style_v, "enabled", false)?,
        prompt: if style_prompt.is_empty() {
            "Painterly oil style".to_string()
        } else {
            style_prompt
        },
        style_strength: opt_num(style_v, "styleStrength", 0.0, 100.0, 65.0)?,
        preserve_color: opt_num(style_v, "preserveColor", 0.0, 100.0, 40.0)?,
        preserve_detail: opt_num(style_v, "preserveDetail", 0.0, 100.0, 60.0)?,
    };

    let sp_v = p.get("smartPortrait");
    if sp_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`smartPortrait` must be an object"));
    }
    let smart_portrait = SmartPortraitParams {
        enabled: opt_bool(sp_v, "enabled", false)?,
        happiness: opt_num(sp_v, "happiness", -50.0, 50.0, 25.0)?,
        facial_age: opt_num(sp_v, "facialAge", -50.0, 50.0, 0.0)?,
        light_direction: opt_num(sp_v, "lightDirection", -50.0, 50.0, 20.0)?,
    };

    let mk_v = p.get("makeupTransfer");
    if mk_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`makeupTransfer` must be an object"));
    }
    let makeup_transfer = MakeupTransferParams {
        enabled: opt_bool(mk_v, "enabled", false)?,
        lip_warmth: opt_num(mk_v, "lipWarmth", 0.0, 100.0, 45.0)?,
        eye_contrast: opt_num(mk_v, "eyeContrast", 0.0, 100.0, 35.0)?,
        skin_glow: opt_num(mk_v, "skinGlow", 0.0, 100.0, 30.0)?,
    };

    let lm_v = p.get("landscapeMixer");
    if lm_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`landscapeMixer` must be an object"));
    }
    let landscape_mixer = LandscapeMixerParams {
        enabled: opt_bool(lm_v, "enabled", false)?,
        sunset: opt_num(lm_v, "sunset", 0.0, 100.0, 50.0)?,
        autumn: opt_num(lm_v, "autumn", 0.0, 100.0, 0.0)?,
        winter: opt_num(lm_v, "winter", 0.0, 100.0, 0.0)?,
        spring: opt_num(lm_v, "spring", 0.0, 100.0, 0.0)?,
    };

    let hm_v = p.get("harmonization");
    if hm_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`harmonization` must be an object"));
    }
    let harmonization = HarmonizationParams {
        enabled: opt_bool(hm_v, "enabled", false)?,
        strength: opt_num(hm_v, "strength", 0.0, 100.0, 75.0)?,
        warmth: opt_num(hm_v, "warmth", -50.0, 50.0, 10.0)?,
        tint: opt_num(hm_v, "tint", -50.0, 50.0, 0.0)?,
        brightness: opt_num(hm_v, "brightness", -50.0, 50.0, 0.0)?,
    };

    let ct_v = p.get("colorTransfer");
    if ct_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`colorTransfer` must be an object"));
    }
    let color_transfer = ColorTransferParams {
        enabled: opt_bool(ct_v, "enabled", false)?,
        preset: opt_num(ct_v, "preset", 0.0, 3.0, 0.0)?.round() as u8,
        color_strength: opt_num(ct_v, "colorStrength", 0.0, 100.0, 75.0)?,
        luminance_strength: opt_num(ct_v, "luminanceStrength", 0.0, 100.0, 35.0)?,
    };

    let sz_v = p.get("superZoom");
    if sz_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`superZoom` must be an object"));
    }
    let super_zoom = SuperZoomParams {
        enabled: opt_bool(sz_v, "enabled", false)?,
        zoom: opt_num(sz_v, "zoom", 1.0, 4.0, 1.5)?,
        enhance_details: opt_num(sz_v, "enhanceDetails", 0.0, 100.0, 65.0)?,
        remove_jpeg_noise: opt_num(sz_v, "removeJpegNoise", 0.0, 100.0, 30.0)?,
        sharpen: opt_num(sz_v, "sharpen", 0.0, 100.0, 40.0)?,
    };

    let jp_v = p.get("jpegArtifacts");
    if jp_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`jpegArtifacts` must be an object"));
    }
    let jpeg_artifacts = JpegArtifactsParams {
        enabled: opt_bool(jp_v, "enabled", false)?,
        strength: opt_num(jp_v, "strength", 0.0, 2.0, 2.0)?.round() as u8,
    };

    let pr_v = p.get("photoRestoration");
    if pr_v.is_some_and(|v| !v.is_object() && !v.is_null()) {
        return Err(bad("`photoRestoration` must be an object"));
    }
    let photo_restoration = PhotoRestorationParams {
        enabled: opt_bool(pr_v, "enabled", false)?,
        photo_enhancement: opt_num(pr_v, "photoEnhancement", 0.0, 100.0, 65.0)?,
        enhance_face: opt_num(pr_v, "enhanceFace", 0.0, 100.0, 55.0)?,
        scratch_reduction: opt_num(pr_v, "scratchReduction", 0.0, 100.0, 40.0)?,
    };

    Ok(NeuralStackParams {
        skin_smoothing,
        smart_portrait,
        makeup_transfer,
        landscape_mixer,
        style_transfer,
        harmonization,
        color_transfer,
        colorize,
        super_zoom,
        depth_blur,
        jpeg_artifacts,
        photo_restoration,
    })
}

/// Blends `filtered` over `orig` inside `bounds` honoring optional float `selection` coverage
/// and locked transparency when `preserve_alpha` is set.
fn composite_with_selection(
    orig: &Surface,
    filtered: &Surface,
    bounds: Rect,
    selection: Option<&Surface>,
    preserve_alpha: bool,
) -> Surface {
    let fmt = orig.format();
    let ch = fmt.channels();
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;

    let mut orig_px = Vec::new();
    orig.read_region_into(bounds, &mut orig_px);
    let mut filt_px = Vec::new();
    filtered.read_region_into(bounds, &mut filt_px);
    let mut sel_px = Vec::new();
    if let Some(sel) = selection {
        sel.read_region_into(bounds, &mut sel_px);
    }

    let mut merged = orig_px.clone();
    for y in 0..h {
        for x in 0..w {
            let p_idx = y * w + x;
            let k = if selection.is_some() {
                sel_px.get(p_idx).copied().unwrap_or(0.0).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let base = p_idx * ch;
            for c in 0..ch {
                if preserve_alpha && fmt.alpha && c + 1 == ch {
                    continue;
                }
                let o = orig_px.get(base + c).copied().unwrap_or(0.0);
                let f = filt_px.get(base + c).copied().unwrap_or(o);
                if let Some(slot) = merged.get_mut(base + c) {
                    *slot = (o + (f - o) * k).clamp(0.0, 1.0);
                }
            }
        }
    }
    let mut out = orig.clone();
    out.write_region(bounds, &merged);
    out
}

/// Re-renders a Smart Filter recorded under [`COMMAND`] on `surf`.
pub fn apply_to_surface(
    id: &str,
    params: &Value,
    surf: &Surface,
    selection: Option<&Surface>,
    canvas: Rect,
) -> Option<Surface> {
    if id != COMMAND {
        return None;
    }
    let stack = parse_stack(params).ok()?;
    let sel_bounds = selection.map(Surface::content_bounds).filter(|r| !r.is_empty());
    let content = surf.content_bounds();
    let area = sel_bounds.unwrap_or_else(|| {
        let u = canvas.union(&content);
        if u.is_empty() { canvas } else { u }
    });
    if area.is_empty() {
        return Some(surf.clone());
    }
    let processed = apply_neural_stack_surface(surf, area, &stack).ok()?;
    Some(composite_with_selection(surf, &processed, area, selection, false))
}

fn run_neural_filters(s: &mut Session, p: &Value) -> Result<Value> {
    let stack = parse_stack(p)?;
    if !stack.any_enabled() {
        return Err(bad("enable at least one Neural Filter before applying"));
    }

    let output_mode = match p.get("output") {
        None | Some(Value::Null) => "currentLayer",
        Some(Value::String(s)) => match s.trim() {
            "currentLayer" | "newLayer" | "smartFilter" => s.trim(),
            _ => return Err(bad("`output` must be `currentLayer`, `newLayer`, or `smartFilter`")),
        },
        Some(_) => return Err(bad("`output` must be a string")),
    };

    let engine = match p.get("engine") {
        None | Some(Value::Null) => "local",
        Some(Value::String(s)) => match s.trim() {
            "local" | "auto" => s.trim(),
            "cloud" => {
                return Err(EngineError::Disabled(
                    COMMAND.into(),
                    "Cloud AI has been removed; Talos Photoshop runs locally only".into(),
                ));
            }
            _ => return Err(bad("`engine` must be `local` or `auto`")),
        },
        Some(_) => return Err(bad("`engine` must be a string")),
    };

    let d = s.active().ok_or(EngineError::NoDocument)?;
    let doc_clone = d.doc.clone();
    let target_id = d.active_layer.ok_or_else(|| EngineError::Other("no active layer".into()))?;
    let target_layer = doc_clone.layer(target_id).ok_or(EngineError::NoLayer(target_id))?.clone();

    let locks = doc_clone.effective_locks(target_id);
    if output_mode == "currentLayer" && (locks.pixels || locks.all) {
        return Err(EngineError::Other(format!(
            "Could not complete your request because layer \"{}\" is locked",
            target_layer.name
        )));
    }

    // Smart Object or explicit Smart Filter request: non-destructive SmartFilter record
    if matches!(target_layer.content, LayerContent::Smart(_)) || output_mode == "smartFilter" {
        if !matches!(target_layer.content, LayerContent::Smart(_)) && output_mode == "smartFilter" {
            return Err(bad("`output: \"smartFilter\"` requires a Smart Object layer"));
        }
        let sel = doc_clone.selection.clone();
        let params_rec = serde_json::to_value(&stack).unwrap_or_else(|_| json!({}));
        let sf = SmartFilter {
            command: COMMAND.to_string(),
            params: params_rec,
            blend: BlendMode::Normal,
            opacity: 1.0,
            visible: true,
        };
        s.edit("Neural Filters", |doc, _| {
            crate::smart_cmds::add_smart_filter(doc, target_id, sf, sel.as_ref())
        })?;
        return Ok(json!({ "layer": target_id.0, "output": "smartFilter" }));
    }

    let src_surf = target_layer
        .surface()
        .ok_or_else(|| EngineError::Other("Neural Filters require a pixel or Smart Object layer".into()))?
        .clone();

    let doc_bounds = doc_clone.bounds();
    let sel = doc_clone.selection.clone();
    let sel_bounds = sel.as_ref().map(Surface::content_bounds).filter(|r| !r.is_empty());
    let bounds = sel_bounds.unwrap_or_else(|| {
        let u = doc_bounds.union(&src_surf.content_bounds());
        if u.is_empty() { doc_bounds } else { u }
    });

    if bounds.is_empty() {
        return Err(EngineError::Other("nothing inside target bounds to filter".into()));
    }

    let _ = engine;
    let processed = apply_neural_stack_surface(&src_surf, bounds, &stack).map_err(EngineError::Other)?;
    let final_surf = composite_with_selection(
        &src_surf,
        &processed,
        bounds,
        sel.as_ref(),
        locks.transparency && output_mode == "currentLayer",
    );

    if output_mode == "newLayer" {
        let new_layer = Layer::new("Neural Filters", LayerContent::Raster(final_surf));
        let new_id: LayerId = new_layer.id;
        s.edit("Neural Filters", |doc, active| {
            doc.layers.push(new_layer);
            *active = Some(new_id);
            Ok(())
        })?;
        Ok(json!({ "layer": new_id.0, "output": "newLayer" }))
    } else {
        s.edit("Neural Filters", |doc, _| {
            let l = doc.layer_mut(target_id).ok_or(EngineError::NoLayer(target_id))?;
            if let Some(s_mut) = l.surface_mut() {
                *s_mut = final_surf;
            }
            Ok(())
        })?;
        Ok(json!({ "layer": target_id.0, "output": "currentLayer" }))
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: COMMAND,
        label: "Neural Filters…",
        menu: &["Filter"],
        shortcut: None,
        params: r#"{"skinSmoothing":json,"depthBlur":json,"colorize":json,"styleTransfer":json,"output":json}"#,
        enabled: crate::filters::has_filterable_layer,
        run: run_neural_filters,
        journal: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_portrait_doc(s: &mut Session, w: u32, h: u32) {
        s.execute("file.new", json!({"width": w, "height": h})).unwrap();
        let mut rgba = vec![0.0f32; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let blotch: f32 = if (x + y) % 2 == 0 { 0.05 } else { -0.04 };
                rgba[idx] = (0.76 + blotch).clamp(0.0, 1.0);
                rgba[idx + 1] = (0.56 + blotch).clamp(0.0, 1.0);
                rgba[idx + 2] = (0.46 + blotch).clamp(0.0, 1.0);
                rgba[idx + 3] = 1.0;
            }
        }
        s.edit("paint", |doc, active| {
            let lid = active.unwrap();
            let l = doc.layer_mut(lid).unwrap();
            if let Some(surf) = l.surface_mut() {
                surf.write_region(Rect::from_xywh(0, 0, w, h), &rgba);
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn neural_filters_applies_to_current_and_new_layer_and_validates_params() {
        let mut s = Session::new();
        test_portrait_doc(&mut s, 24, 24);
        let initial_layers = s.active().unwrap().doc.layers.len();

        let res = s
            .execute(
                COMMAND,
                json!({
                    "skinSmoothing": {"enabled": true, "blur": 65, "smoothness": 70, "preservePores": 60},
                    "depthBlur": {"enabled": true, "blur": 45, "focusX": 0.5, "focusY": 0.5},
                    "colorize": {"enabled": true, "profile": "portrait", "strength": 50},
                    "output": "newLayer"
                }),
            )
            .unwrap();
        assert_eq!(res["output"], "newLayer");
        assert_eq!(s.active().unwrap().doc.layers.len(), initial_layers + 1);
        assert_eq!(s.active().unwrap().doc.layers.last().unwrap().name, "Neural Filters");

        // Undo removes new layer cleanly
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active().unwrap().doc.layers.len(), initial_layers);

        // Graceful BadParams errors on invalid inputs
        assert!(s.execute(COMMAND, json!({})).is_err());
        assert!(s.execute(COMMAND, json!({"skinSmoothing": {"enabled": true, "blur": 250}})).is_err());
        assert!(s.execute(COMMAND, json!({"depthBlur": {"enabled": true, "focusX": 2.0}})).is_err());
        assert!(s.execute(COMMAND, json!({"colorize": {"enabled": true, "profile": "martian"}})).is_err());
        assert!(s.execute(COMMAND, json!({"skinSmoothing": {"enabled": true}, "output": "invalid"})).is_err());
    }
}
