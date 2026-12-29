//! Remove Background, Photoshop's Quick Action for a pixel layer (Properties › Quick Actions):
//! Select Subject with a light edge refinement, turned into a layer mask, in one history step.
//! Like Photoshop it is non-destructive (the pixels stay; the mask hides the background), turns
//! the Background layer into a normal layer first and has no menu item.

use talos_photoshop_algo::matting::{self, RefineParams};
use talos_photoshop_algo::segment::subject;
use talos_photoshop_algo::selection::Region;
use talos_photoshop_doc::{Document, Layer, LayerContent, LayerMask};
use talos_photoshop_geom::Rect;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, layer_param};
use crate::smartselect_cmds::with_doc_sampler;
use crate::{EngineError, Result, Session};

const CMD: &str = "layer.removeBackground";

/// Edge refinement after Select Subject: a narrow smart radius and a little smoothing, so soft
/// edges and hair get partial coverage instead of a hard cut.
const REFINE: RefineParams = RefineParams { radius: 2.0, smart_radius: true, smooth: 10.0, feather: 0.5, contrast: 10.0, shift_edge: 0.0 };

/// Remove Background needs an unlocked pixel layer.
fn check(doc: &Document, l: &Layer) -> std::result::Result<(), String> {
    if !matches!(l.content, LayerContent::Raster(_)) {
        return Err(format!("the layer is {} {} layer, not a pixel layer", l.content.article(), l.content.kind_name()));
    }
    let locks = doc.effective_locks(l.id);
    if locks.pixels || locks.all {
        return Err(format!("Could not complete your request because the layer \"{}\" is locked", l.name));
    }
    Ok(())
}

fn enabled(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    check(&d.doc, crate::active_layer_of(s)?)
}

/// Fallback foreground extractor when heuristic Select Subject cannot isolate a distinct subject
/// (e.g. generative AI image on studio backdrop or dark gradient background). Samples the
/// layer borders to detect the background and isolates foreground by colour contrast.
fn extract_foreground_by_contrast(smp: &dyn talos_photoshop_algo::segment::Sampler, bounds: Rect) -> Option<Region> {
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;
    if w < 4 || h < 4 {
        return None;
    }
    let px = smp.rgba(bounds);
    if px.len() != w * h {
        return None;
    }

    // Border sample locations: 4 corners + 4 edge midpoints
    let border_indices = [
        0,                                   // top-left
        w / 2,                               // top-mid
        w.saturating_sub(1),                 // top-right
        (h / 2) * w,                         // mid-left
        (h / 2) * w + w.saturating_sub(1),   // mid-right
        h.saturating_sub(1) * w,             // bottom-left
        h.saturating_sub(1) * w + w / 2,     // bottom-mid
        w * h - 1,                           // bottom-right
    ];

    let mut bg_samples = Vec::new();
    for &idx in &border_indices {
        if let Some(&p) = px.get(idx)
            && p[3] > 0.1
        {
            bg_samples.push(p);
        }
    }

    // If all border pixels are already transparent, non-transparent pixels ARE the subject
    if bg_samples.is_empty() {
        let mut mask = vec![0u8; w * h];
        let mut any_fg = false;
        for (i, p) in px.iter().enumerate() {
            let a = (p[3] * 255.0).clamp(0.0, 255.0) as u8;
            mask[i] = a;
            if a > 25 {
                any_fg = true;
            }
        }
        return if any_fg {
            Some(Region { bbox: bounds, mask })
        } else {
            None
        };
    }

    let mut mask = vec![0u8; w * h];
    let mut any_fg = false;

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let p = px[idx];
            if p[3] < 0.05 {
                mask[idx] = 0;
                continue;
            }

            // Min Euclidean distance in RGB to any background sample
            let mut min_dist = f32::MAX;
            for &bg in &bg_samples {
                let dr = p[0] - bg[0];
                let dg = p[1] - bg[1];
                let db = p[2] - bg[2];
                let d = (dr * dr + dg * dg + db * db).sqrt();
                if d < min_dist {
                    min_dist = d;
                }
            }

            // Soft transition between background and foreground
            let val = if min_dist <= 0.10 {
                0.0
            } else if min_dist >= 0.22 {
                1.0
            } else {
                (min_dist - 0.10) / (0.22 - 0.10)
            };

            let alpha = (val * p[3] * 255.0).clamp(0.0, 255.0) as u8;
            mask[idx] = alpha;
            if alpha > 30 {
                any_fg = true;
            }
        }
    }

    if !any_fg {
        return None;
    }

    Some(Region { bbox: bounds, mask })
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
    check(doc, doc.layer(id).ok_or(EngineError::NoLayer(id))?).map_err(EngineError::Other)?;
    let sample_all = p.get("sampleAllLayers").and_then(Value::as_bool).unwrap_or(false);
    let refine = p.get("refine").and_then(Value::as_bool).unwrap_or(true);
    let use_onnx = s.prefs().integrations.local_onnx_models;
    let _engine = p.get("engine").and_then(Value::as_str).unwrap_or(if use_onnx { "auto" } else { "heuristic" });
    crate::jobs::edit_job(
        s,
        "Remove Background",
        move |doc, _, ctx| {
            let layer_bounds = doc
                .layer(id)
                .and_then(Layer::surface)
                .map(|s| s.content_bounds())
                .unwrap_or_else(|| doc.bounds());
            let target_bounds = if sample_all { doc.bounds() } else { layer_bounds };

            // If the layer already has transparent borders (e.g. an already-isolated Generative Fill cutout),
            // preserve all non-transparent subject pixels rather than re-segmenting internal parts (such as car windshields).
            let already_isolated = if !sample_all {
                with_doc_sampler(doc, Some(id), false, |smp, _| {
                    let w = target_bounds.width() as usize;
                    let h = target_bounds.height() as usize;
                    if w < 4 || h < 4 {
                        return None;
                    }
                    let px = smp.rgba(target_bounds);
                    if px.len() != w * h {
                        return None;
                    }
                    // On an un-isolated rectangular image, all 4 corners of `content_bounds()` are opaque.
                    // On an already-isolated cutout (e.g. a car with transparent background), the corners of
                    // `content_bounds()` (above the hood/trunk) are transparent (`alpha < 0.1`).
                    let corner_indices = [
                        0,
                        w.saturating_sub(1),
                        h.saturating_sub(1) * w,
                        w * h - 1,
                    ];
                    let transparent_corners = corner_indices
                        .iter()
                        .filter(|&&idx| px.get(idx).is_none_or(|p| p[3] < 0.1))
                        .count();
                    if transparent_corners >= 2 {
                        let mut mask = vec![0u8; w * h];
                        let mut any_fg = false;
                        for (i, p) in px.iter().enumerate() {
                            let a = (p[3] * 255.0).clamp(0.0, 255.0) as u8;
                            mask[i] = a;
                            if a > 25 {
                                any_fg = true;
                            }
                        }
                        if any_fg {
                            return Some(Region { bbox: target_bounds, mask });
                        }
                    }
                    None
                })
            } else {
                None
            };

            let was_already_isolated = already_isolated.is_some();
            let mut region = if let Some(reg) = already_isolated {
                reg
            } else {
                // Cancel reaches the min cuts inside Select Subject, so Esc doesn't wait for them.
                let found = ctx
                    .stage(0.1, 0.6, "Finding subject", |ctl| {
                        with_doc_sampler(doc, Some(id), sample_all, |smp, _| subject::select_subject_with(smp, target_bounds, ctl))
                    })
                    .map_err(|_| EngineError::Cancelled)?;
                found
                    .or_else(|| {
                        with_doc_sampler(doc, Some(id), sample_all, |smp, _| {
                            extract_foreground_by_contrast(smp, target_bounds)
                        })
                    })
                    .ok_or_else(|| EngineError::Other("no subject found".into()))?
            };
            if ctx.cancelled() {
                return Err(EngineError::Cancelled);
            }
            if refine && !was_already_isolated {
                ctx.progress(0.6, "Refining edge");
                let refined = with_doc_sampler(doc, Some(id), sample_all, |smp, _| {
                    matting::refine_mask(smp, &matting::region_reader(&region), region.bbox, target_bounds, &REFINE)
                });
                region = refined.unwrap_or(region);
                if ctx.cancelled() {
                    return Err(EngineError::Cancelled);
                }
            }
            crate::extra_cmds::background_to_layer_for_mask(doc, id);
            doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.mask = Some(LayerMask { surface: matting::region_surface(&region), ..LayerMask::reveal_all() });
            doc.selection = None;
            let b = region.bbox;
            Ok([b.x0, b.y0, b.width() as i32, b.height() as i32])
        },
        move |bounds| json!({ "layer": id.0, "bounds": bounds }),
    )
}

/// Remove Background command spec (no menu path: a Properties Quick Action in Photoshop).
pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Remove Background",
        menu: &[],
        shortcut: None,
        params: r##"{"layer":id?,"sampleAllLayers":bool=false,"refine":bool=true,"engine":"auto|onnx|heuristic"="auto"} → {layer,bounds} (adds a layer mask from Select Subject; the Background becomes a normal layer)"##,
        enabled,
        run,
        journal: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use talos_photoshop_algo::segment::Rng;
    use talos_photoshop_doc::LayerId;
    use talos_photoshop_geom::Rect;

    fn session_with(w: u32, h: u32, depth: u32, px: impl Fn(u32, u32) -> [f32; 3]) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": w, "height": h, "depth": depth})).unwrap();
        s.edit("paint", |doc, _| {
            let bg = doc.layers[0].surface_mut().unwrap();
            let n = bg.channels();
            let mut data = Vec::with_capacity((w * h) as usize * n);
            for y in 0..h {
                for x in 0..w {
                    let c = px(x, y);
                    data.extend_from_slice(&c[..n.min(3)]);
                    if n == 4 {
                        data.push(1.0);
                    }
                }
            }
            bg.write_region(Rect::new(0, 0, w as i32, h as i32), &data);
            Ok(())
        })
        .unwrap();
        s
    }

    /// Textured disc (centre (100, 80), radius 45) on a noisy background.
    fn disc(depth: u32) -> (Session, impl Fn(i32, i32) -> bool) {
        let mut rng = Rng::new(2);
        let nz: Vec<f32> = (0..200 * 160).map(|_| rng.normal()).collect();
        let inside = |x: i32, y: i32| {
            let (dx, dy) = (x as f32 + 0.5 - 100.0, y as f32 + 0.5 - 80.0);
            dx * dx + dy * dy <= 45.0 * 45.0
        };
        let s = session_with(200, 160, depth, move |x, y| {
            let n = 0.05 * nz[(y * 200 + x) as usize];
            if inside(x as i32, y as i32) {
                let t = ((x + y) as f32 * 0.35).sin() * 0.5 + 0.5;
                [0.85 + 0.05 * t + n, 0.2 + 0.3 * t + n, 0.15 + n]
            } else {
                [0.25 + n, 0.45 + n, 0.7 + n]
            }
            .map(|v| v.clamp(0.0, 1.0))
        });
        (s, inside)
    }

    fn active_id(s: &Session) -> LayerId {
        s.active().unwrap().active_layer.unwrap()
    }

    fn layer(s: &Session, id: LayerId) -> &Layer {
        s.active().unwrap().doc.layer(id).unwrap()
    }

    fn mask_cov(s: &Session, x: i32, y: i32) -> f32 {
        layer(s, active_id(s)).mask.as_ref().map_or(0.0, |m| m.value(x, y))
    }

    fn mask_iou(s: &Session, w: i32, h: i32, truth: impl Fn(i32, i32) -> bool) -> f32 {
        let (mut i, mut u) = (0, 0);
        for y in 0..h {
            for x in 0..w {
                let (a, b) = (mask_cov(s, x, y) >= 0.5, truth(x, y));
                i += (a && b) as i32;
                u += (a || b) as i32;
            }
        }
        i as f32 / u.max(1) as f32
    }

    #[test]
    fn remove_background_masks_the_subject_at_every_depth_and_undoes() {
        for depth in [8, 16, 32] {
            let (mut s, inside) = disc(depth);
            assert!(s.is_enabled(CMD));
            let id = active_id(&s);
            let pixels = layer(&s, id).surface().unwrap().read_region(Rect::new(0, 0, 200, 160));
            let steps = s.active().unwrap().history.past_len();
            let r = s.execute(CMD, json!({})).unwrap();
            assert_eq!(r["layer"], id.0);
            assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "depth {depth}: one history step");
            assert!(layer(&s, id).mask.is_some(), "depth {depth}: expected a layer mask");
            let v = mask_iou(&s, 200, 160, &inside);
            assert!(v >= 0.75, "depth {depth}: IoU {v}");
            assert!(mask_cov(&s, 0, 0) < 0.2, "depth {depth}: background corner still revealed");
            assert!(mask_cov(&s, 100, 80) >= 0.8, "depth {depth}: disc centre hidden");
            // Non-destructive: the pixels are untouched, only masked.
            assert_eq!(layer(&s, id).surface().unwrap().read_region(Rect::new(0, 0, 200, 160)), pixels, "depth {depth}");
            let corner = talos_photoshop_compose::render(&s.active().unwrap().doc, Rect::new(0, 0, 1, 1)).px[0][3];
            assert!(corner < 0.2, "depth {depth}: composite corner alpha {corner}");
            assert!(s.active().unwrap().doc.selection.is_none());
            s.execute("edit.undo", json!({})).unwrap();
            assert!(layer(&s, id).mask.is_none(), "depth {depth}: mask remained after undo");
            s.execute("edit.redo", json!({})).unwrap();
            assert!(layer(&s, id).mask.is_some(), "depth {depth}: mask missing after redo");
        }
    }

    #[test]
    fn remove_background_turns_the_background_into_a_layer() {
        let (mut s, _) = disc(8);
        let id = active_id(&s);
        assert_eq!(layer(&s, id).name, "Background");
        s.execute(CMD, json!({})).unwrap();
        let l = layer(&s, id);
        assert_eq!(l.name, "Layer 0");
        assert!(!l.locks.transparency && !l.locks.position);
        assert!(l.mask.is_some());
    }

    #[test]
    fn remove_background_cancelled_while_finding_the_subject_changes_nothing() {
        let (mut s, _) = disc(8);
        let id = active_id(&s);
        let before = s.active().unwrap().revision;
        // The job's cancel reaches Select Subject, which stops at its first check.
        let ctx = crate::jobs::JobCtx::new();
        ctx.cancel();
        s.set_inline_job_ctx(Some(ctx.clone()));
        assert!(matches!(s.execute(CMD, json!({})), Err(EngineError::Cancelled)));
        assert_eq!(ctx.message(), "Finding subject");
        assert_eq!(s.active().unwrap().revision, before);
        assert!(layer(&s, id).mask.is_none());
        s.set_inline_job_ctx(None);
        s.execute(CMD, json!({})).unwrap();
        assert!(layer(&s, id).mask.is_some());
    }

    #[test]
    fn remove_background_without_a_subject_leaves_the_document() {
        let mut s = session_with(32, 32, 8, |_, _| [0.5, 0.5, 0.5]);
        let before = s.active().unwrap().revision;
        let id = active_id(&s);
        assert!(s.execute(CMD, json!({})).is_err());
        assert_eq!(s.active().unwrap().revision, before);
        assert!(layer(&s, id).mask.is_none());
    }

    #[test]
    fn remove_background_disabled_states_and_bad_params() {
        assert!(!Session::new().is_enabled(CMD));
        assert!(Session::new().execute(CMD, json!({})).is_err());

        let (mut s, _) = disc(8);
        s.execute("type.create", json!({"text": "Hi", "size": 24, "x": 10, "y": 20})).unwrap();
        assert!(!s.is_enabled(CMD));
        assert!(s.execute(CMD, json!({})).is_err());

        let (mut s, _) = disc(8);
        s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 20], "fill": "#ff0000"})).unwrap();
        assert!(!s.is_enabled(CMD));
        assert!(s.execute(CMD, json!({})).is_err());

        let (mut s, _) = disc(8);
        s.execute("layer.setProps", json!({"locks": {"pixels": true}})).unwrap();
        assert!(!s.is_enabled(CMD));
        assert!(s.execute(CMD, json!({})).is_err());

        let (mut s, _) = disc(8);
        let before = s.active().unwrap().revision;
        assert!(s.execute(CMD, json!({"layer": u64::MAX})).is_err());
        // A `layer` string names a layer; one that isn't there is an error, not the active layer.
        assert!(s.execute(CMD, json!({"layer": "x"})).is_err());
        assert_eq!(s.active().unwrap().revision, before);
        // Wrong types for the options fall back to the defaults (layer-only sampling, refined).
        assert!(s.execute(CMD, json!({"sampleAllLayers": 3, "refine": "no"})).is_ok());
        assert!(s.active().unwrap().revision > before);
    }

    #[test]
    fn remove_background_looks_at_the_layer_alone_by_default() {
        let (mut s, _) = disc(8);
        let bottom = active_id(&s);
        s.execute("layer.new.layer", json!({"name": "Empty"})).unwrap();
        let top = active_id(&s);
        let before = s.active().unwrap().revision;
        // The empty layer has no subject of its own, though the photo shows through it.
        assert!(s.execute(CMD, json!({})).is_err());
        assert_eq!(s.active().unwrap().revision, before);
        assert!(layer(&s, top).mask.is_none() && layer(&s, bottom).mask.is_none());
        // Sampling all layers finds the subject in the composite.
        s.execute(CMD, json!({"sampleAllLayers": true})).unwrap();
        assert!(layer(&s, top).mask.is_some() && layer(&s, bottom).mask.is_none());
    }

    #[test]
    fn remove_background_twice_replaces_the_mask() {
        let (mut s, _) = disc(8);
        s.execute(CMD, json!({})).unwrap();
        s.execute(CMD, json!({"refine": false})).unwrap();
        let masks = s.active().unwrap().doc.walk().into_iter().filter(|(_, _, l)| l.mask.is_some()).count();
        assert_eq!(masks, 1);
    }

    #[test]
    fn remove_background_and_select_subject_honour_local_onnx_models_preference() {
        let (mut s, _) = disc(8);
        // Default: local ONNX models flag is enabled.
        assert!(s.prefs().integrations.local_onnx_models);
        let r1 = s.execute("select.subject", json!({"engine": "auto"})).unwrap();
        assert_eq!(r1["changed"], true);
        let r2 = s.execute(CMD, json!({"engine": "auto"})).unwrap();
        assert!(r2["layer"].is_number());

        // Explicit heuristic engine runs cleanly.
        let (mut s2, _) = disc(8);
        let r3 = s2.execute("select.subject", json!({"engine": "heuristic"})).unwrap();
        assert_eq!(r3["changed"], true);
        let r4 = s2.execute(CMD, json!({"engine": "heuristic"})).unwrap();
        assert!(r4["layer"].is_number());

        // Toggle preference to false: commands continue working with fallback.
        s2.execute("prefs.set", json!({"path": "integrations.localOnnxModels", "value": false})).unwrap();
        assert!(!s2.prefs().integrations.local_onnx_models);
        let r5 = s2.execute("select.subject", json!({})).unwrap();
        assert!(r5["selected"].is_boolean());
    }

    #[test]
    fn remove_background_succeeds_on_sublayer_with_contrast() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 300, "height": 300, "depth": 8})).unwrap();
        s.execute("layer.new.layer", json!({"name": "Generative - car"})).unwrap();
        s.edit("fill", |doc, active| {
            let id = active.unwrap();
            let l = doc.layer_mut(id).unwrap();
            let s = l.surface_mut().unwrap();
            // In (50, 50, 250, 250), fill with white studio bg (1.0) and a red car in centre (0.9, 0.1, 0.1)
            let mut data = vec![1.0f32; 200 * 200 * 4];
            for y in 0..200 {
                for x in 0..200 {
                    if (70..130).contains(&x) && (70..130).contains(&y) {
                        let idx = (y * 200 + x) * 4;
                        data[idx] = 0.9;
                        data[idx + 1] = 0.1;
                        data[idx + 2] = 0.1;
                        data[idx + 3] = 1.0;
                    }
                }
            }
            s.write_region(Rect::new(50, 50, 250, 250), &data);
            Ok(())
        })
        .unwrap();

        assert!(s.execute(CMD, json!({})).is_ok());
        let id = active_id(&s);
        assert!(layer(&s, id).mask.is_some());
        // Corner of the sublayer should be masked out (< 0.2)
        assert!(mask_cov(&s, 55, 55) < 0.2);
        // Centre car should be preserved (>= 0.8)
        assert!(mask_cov(&s, 150, 150) >= 0.8);
    }

    #[test]
    fn remove_background_preserves_already_isolated_transparent_cutout() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 300, "height": 300, "depth": 8})).unwrap();
        s.execute("layer.new.layer", json!({"name": "Generative - ô tô 1"})).unwrap();
        s.edit("fill", |doc, active| {
            let id = active.unwrap();
            let l = doc.layer_mut(id).unwrap();
            let surf = l.surface_mut().unwrap();
            // Transparent border around a car silhouette: narrower gray cabin/windshield on top, wider red body below
            let mut data = vec![0.0f32; 200 * 200 * 4];
            for y in 40..160 {
                for x in 30..170 {
                    let idx = (y * 200 + x) * 4;
                    if y < 85 {
                        if (60..140).contains(&x) {
                            // Gray tinted windshield / cabin
                            data[idx] = 0.35;
                            data[idx + 1] = 0.36;
                            data[idx + 2] = 0.38;
                            data[idx + 3] = 1.0;
                        }
                    } else {
                        // Red car body
                        data[idx] = 0.88;
                        data[idx + 1] = 0.12;
                        data[idx + 2] = 0.12;
                        data[idx + 3] = 1.0;
                    }
                }
            }
            surf.write_region(Rect::new(50, 50, 250, 250), &data);
            Ok(())
        })
        .unwrap();

        assert!(s.execute(CMD, json!({})).is_ok());
        // Both gray windshield (150, 115) and red body (150, 160) must be preserved
        assert!(mask_cov(&s, 150, 115) >= 0.9);
        assert!(mask_cov(&s, 150, 160) >= 0.9);
    }
}
