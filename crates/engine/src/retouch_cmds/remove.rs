//! The Remove Tool as a command: paint over something and it is replaced by its surroundings.
//!
//! The stroke's footprint is the hole. A stroke that closes around an object also removes what it
//! encloses (`closeLoops`), and the hole grows by [`GROW`] pixels so the object's soft edge and
//! halo go with it. The hole is completed from a window around the stroke by patch-based
//! completion with texture features (`talos_photoshop_algo::remove`, `talos_photoshop_algo::nonlocal`). The
//! selection, when there is one, limits what changes. Large holes take seconds, so the command
//! runs as a background job (#210): with progress, cancellable, and the document unchanged until
//! it applies, in one undo step.
//!
//! `method` defaults to this existing solver. The explicit `generative` value fills the hole with
//! local Moebius inpainting model (`crate::moebius`, three ONNX graphs) through a user-installed
//! ONNX Runtime (`crate::local_ai`), on the CPU: native only, nothing is downloaded or sent
//! anywhere by the command, and a missing model or runtime is an error that says how to install
//! it. The result is blended in over a few pixels around the hole; the rest is untouched. The selection, sampling, new-layer and undo handling are shared.
//!
//! Cloud/API-key backends have been removed so this command runs 100% locally.
//!
//! Several strokes can go in one removal (`strokes`): Photoshop's *Remove after each stroke*
//! off, where the strokes collect and are applied together, so the fill sees every hole at once
//! instead of sampling from an area the next stroke is about to remove. With `newLayer` the fill
//! lands on a new layer above the target, only where the hole is, and the target stays as it was
//! (Photoshop's *Create a new layer*; with Sample All Layers it fills from the composite).

use super::content_aware_move::{Target, replace};
use super::patch::coverage;
use super::*;
use talos_photoshop_doc::Layer;

const CMD: &str = "paint.remove";

/// Largest stroke, in pixels of its bounding box (as the Patch Tool's and Content-Aware Move's).
/// Checked before the stroke's coverage is rendered, which allocates its whole bounding box, also
/// where it leaves the canvas.
const MAX_PIXELS: u64 = 16 << 20;

/// Cap on the sampling margin around the stroke (the window grows with the stroke).
const MAX_MARGIN: i32 = 512;

/// How far the hole grows beyond the stroke, in pixels.
const GROW: usize = 2;

/// Seed of the completion, so a removal is reproducible.
const SEED: u64 = 0x0052_e30e;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Method {
    Classical,
    Generative,
}

fn method(p: &Value) -> Result<Method> {
    match p.get("method") {
        None => Ok(Method::Classical),
        Some(Value::String(mode)) if mode == "classical" => Ok(Method::Classical),
        Some(Value::String(mode)) if mode == "generative" => Ok(Method::Generative),
        Some(Value::String(mode)) if mode == "cloud" => {
            Err(EngineError::Disabled(CMD.into(), "Cloud AI has been removed; use `classical` or `generative` (local)".into()))
        }
        Some(Value::String(_)) => Err(bad(CMD, "`method` must be `classical` or `generative`")),
        Some(_) => Err(bad(CMD, "`method` must be a string")),
    }
}

/// The cheap check that the explicitly requested local model and runtime are installed.
#[cfg(not(target_arch = "wasm32"))]
fn generative_preflight() -> Result<()> {
    match crate::local_ai::readiness().problem() {
        Some(m) => Err(EngineError::Disabled(CMD.into(), m)),
        None => Ok(()),
    }
}

#[cfg(target_arch = "wasm32")]
fn generative_preflight() -> Result<()> {
    Err(EngineError::Disabled(CMD.into(), "Generative Remove is native-only; no image data is sent to a service".into()))
}

/// Fill the hole with the model: `infer` gets the prepared 512x512 crop and returns the model's
/// RGB output in -1..1. Everything is checked before `infer` runs, so an unsupported image fails
/// without calling it. Returns the filled window and which of its pixels changed (the hole plus
/// its feathered edge, limited to `allowed`); nothing else is touched.
#[cfg(not(target_arch = "wasm32"))]
fn generative_fill_with(
    fmt: &PixelFormat,
    img: &Region,
    (w, h): (usize, usize),
    hole: &[bool],
    allowed: Option<&[bool]>,
    infer: impl FnOnce(&crate::moebius::Prepared) -> Result<Vec<f32>>,
) -> Result<(Vec<f32>, Vec<bool>)> {
    use crate::moebius;
    use talos_photoshop_color::ColorMode;
    let fail = |m: String| EngineError::Disabled(CMD.into(), m);
    let gray = match fmt.mode {
        ColorMode::Rgb => false,
        ColorMode::Grayscale => true,
        other => {
            return Err(fail(format!("Generative Remove works on RGB and Grayscale documents, not {other:?}; convert the mode or use the classical Remove")));
        }
    };
    let lay = moebius::Layout { gray, alpha: alpha_index(fmt), channels: img.ch };
    let crop = moebius::plan_crop(w, h, hole).map_err(fail)?;
    let prepared = moebius::build_inputs(&img.data, w, h, hole, lay, crop).map_err(fail)?;
    let output = infer(&prepared)?;
    let mut data = img.data.clone();
    let changed = moebius::composite(&output, w, h, hole, allowed, lay, crop, &mut data).map_err(fail)?;
    Ok((data, changed))
}

/// [`generative_fill_with`] on the installed, verified Moebius model and ONNX Runtime (CPU).
#[cfg(not(target_arch = "wasm32"))]
fn generative_fill(
    ctx: &crate::jobs::JobCtx,
    fmt: &PixelFormat,
    img: &Region,
    size: (usize, usize),
    hole: &[bool],
    allowed: Option<&[bool]>,
) -> Result<(Vec<f32>, Vec<bool>)> {
    use crate::local_ai::{self, Component, HashError, Part};
    use crate::moebius::{self, RunError};
    let ready = local_ai::readiness();
    let Part::Ready(runtime) = &ready.runtime else {
        return Err(EngineError::Disabled(CMD.into(), ready.problem().unwrap_or_else(|| "the local model isn't ready".into())));
    };
    if let Some(m) = ready.problem() {
        return Err(EngineError::Disabled(CMD.into(), m));
    }
    let verified = |r: std::result::Result<(), HashError>| {
        r.map_err(|e| match e {
            HashError::Cancelled => EngineError::Cancelled,
            HashError::Other(m) => EngineError::Disabled(CMD.into(), m),
        })
    };
    let dir = local_ai::models_dir().map_err(|m| EngineError::Disabled(CMD.into(), m))?;
    generative_fill_with(fmt, img, size, hole, allowed, |prepared| {
        ctx.progress(0.02, "Checking ONNX Runtime");
        verified(local_ai::verify_runtime(std::path::Path::new(runtime), || ctx.cancelled()))?;
        for c in Component::MODELS {
            let Some(f) = c.model_file() else { continue };
            ctx.progress(0.04, &format!("Checking {}", f.label));
            verified(local_ai::verify_model(&dir.join(f.file), f, || ctx.cancelled()))?;
        }
        let out = moebius::run(&dir, std::path::Path::new(runtime), prepared, &mut |f, m| ctx.progress(0.06 + 0.9 * f, m), &|| ctx.cancelled());
        ctx.check()?;
        out.map_err(|e| match e {
            RunError::Cancelled => EngineError::Cancelled,
            RunError::Failed(m) => EngineError::Disabled(CMD.into(), m),
        })
    })
}

#[cfg(target_arch = "wasm32")]
fn generative_fill(_: &crate::jobs::JobCtx, _: &PixelFormat, _: &Region, _: (usize, usize), _: &[bool], _: Option<&[bool]>) -> Result<(Vec<f32>, Vec<bool>)> {
    generative_preflight().map(|()| (Vec::new(), Vec::new()))
}

/// The sampling margin around the stroke: three quarters of its larger side, at least 32 pixels
/// (in u64, so a huge extent can't overflow; a margin beyond i32 saturates).
fn sampling_margin(area: Rect) -> i32 {
    let ext = u64::from(area.width().max(area.height()));
    i32::try_from(ext * 3 / 4).unwrap_or(i32::MAX).max(32)
}

/// What a removal does, checked before any work starts.
struct Plan {
    id: Option<LayerId>,
    /// One stroke (`points`), or several applied together (`strokes`).
    strokes: Vec<Stroke>,
    /// Where the fill samples from: the strokes plus a margin, on the canvas.
    window: Rect,
    close_loops: bool,
    all_layers: bool,
    /// The fill goes to a new layer above the target instead of into it.
    new_layer: bool,
}

/// The stroke's bounding box (points ± the brush radius), before any coverage is rendered.
fn stroke_bounds(stroke: &Stroke) -> Rect {
    let r = f64::from(stroke.brush.size) / 2.0 + 2.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in &stroke.points {
        (x0, y0, x1, y1) = (x0.min(q.x), y0.min(q.y), x1.max(q.x), y1.max(q.y));
    }
    // `check_coords` keeps points within ±MAX_COORD and sizes are capped, so these fit an i32.
    Rect::new((x0 - r).floor() as i32, (y0 - r).floor() as i32, (x1 + r).ceil() as i32, (y1 + r).ceil() as i32)
}

/// The strokes of the request: `strokes` (several, each a list of points, sharing the brush
/// and the target) or the one in `points`.
fn parse_strokes(s: &Session, p: &Value) -> Result<(Vec<Stroke>, Option<LayerId>)> {
    let Some(list) = p.get("strokes") else {
        let (stroke, id) = parse_brush(s, p, CMD)?;
        return Ok((vec![stroke], id));
    };
    let list = list.as_array().ok_or_else(|| bad(CMD, "`strokes` is a list of point lists"))?;
    if list.is_empty() {
        return Err(bad(CMD, "`strokes` is empty"));
    }
    let mut strokes = Vec::with_capacity(list.len());
    let mut id = None;
    for points in list {
        let mut one = p.clone();
        if let Some(o) = one.as_object_mut() {
            o.remove("strokes");
            o.insert("points".into(), points.clone());
        }
        let (stroke, layer) = parse_brush(s, &one, CMD)?;
        strokes.push(stroke);
        id = layer;
    }
    Ok((strokes, id))
}

fn plan(s: &Session, p: &Value) -> Result<Plan> {
    let requested_method = method(p)?;
    let (strokes, id) = parse_strokes(s, p)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let canvas = d.doc.bounds();
    let bounds = strokes.iter().map(stroke_bounds).reduce(|a, b| a.union(&b)).ok_or_else(|| bad(CMD, "`strokes` is empty"))?;
    let pixels = u64::from(bounds.width()) * u64::from(bounds.height());
    if pixels > MAX_PIXELS {
        return Err(bad(CMD, format!("the stroke is too large to remove ({pixels} pixels, at most {MAX_PIXELS})")));
    }
    let area = bounds.intersect(&canvas);
    if area.is_empty() {
        return Err(bad(CMD, "the stroke is outside the canvas"));
    }
    let window = area.inflate(sampling_margin(area).min(MAX_MARGIN)).intersect(&canvas);
    let close_loops = flag(p, "closeLoops", true);
    let all_layers = flag(p, "sampleAllLayers", false) && targets_pixels(p);
    // A mask or channel has no "above": the fill goes where the stroke went.
    let new_layer = flag(p, "newLayer", false) && targets_pixels(p);
    match requested_method {
        Method::Generative => generative_preflight()?,
        Method::Classical => {}
    }
    Ok(Plan { id, strokes, window, close_loops, all_layers, new_layer })
}

/// The hole over the plan's window: the strokes' footprints, their enclosed areas and a margin,
/// limited to the selection. Empty when nothing would change.
fn hole(plan: &Plan, sel: Option<&Surface>) -> Vec<bool> {
    let win = plan.window;
    let (w, h) = (win.width() as usize, win.height() as usize);
    let mut m = vec![false; w * h];
    for stroke in &plan.strokes {
        let (bounds, cov) = stroke_coverage(stroke);
        let bw = bounds.width() as usize;
        for (i, c) in cov.iter().enumerate() {
            let (x, y) = (bounds.x0 + (i % bw.max(1)) as i32, bounds.y0 + (i / bw.max(1)) as i32);
            if *c > 0.0 && win.contains(x, y) {
                let j = (y - win.y0) as usize * w + (x - win.x0) as usize;
                if let Some(v) = m.get_mut(j) {
                    *v = true;
                }
            }
        }
    }
    if plan.close_loops {
        m = talos_photoshop_algo::remove::close_loops(w, h, &m);
    }
    m = talos_photoshop_algo::remove::dilate(w, h, &m, GROW);
    if let Some(sel) = sel {
        for (v, c) in m.iter_mut().zip(coverage(sel, win)) {
            *v &= c > 0.0;
        }
    }
    m
}

/// The filled window and the hole it fills, computed on `doc` (a snapshot). `None` when the
/// layer's own window is fully transparent: nothing to remove and nothing to fill from.
fn run_remove(doc: &mut Document, plan: &Plan, p: &Value, ctx: &crate::jobs::JobCtx, label: &str) -> Result<Option<(Region, Vec<bool>)>> {
    let method = method(p)?;
    match method {
        Method::Generative => {
            ctx.check()?;
            generative_preflight()?;
        }
        Method::Classical => {}
    }
    let mut hole = hole(plan, doc.selection.as_ref());
    if !hole.iter().any(|m| *m) {
        return Err(bad(CMD, "the stroke doesn't cover anything that can change (check the selection)"));
    }
    if hole.iter().all(|m| *m) {
        return Err(bad(CMD, "nothing is left around the stroke to fill it from"));
    }
    ctx.check()?;
    let win = plan.window;
    let (img, fmt) = {
        let (surf, _) = crate::channel_cmds::target_surface(doc, plan.id, p)?;
        let fmt = surf.format();
        let img = if plan.all_layers { composite_region(doc, None, SampleLayers::All, win, fmt) } else { Region::read(surf, win) };
        (img, fmt)
    };
    // A no-op without the fill or a history step, as the other retouch tools on an empty layer.
    if !plan.all_layers && alpha_index(&fmt).is_some_and(|a| img.data.chunks_exact(img.ch).all(|px| px.get(a).is_none_or(|v| *v <= 0.0))) {
        return Ok(None);
    }
    let (w, h) = (win.width() as usize, win.height() as usize);
    if flag(p, "removeShadows", false) {
        hole = talos_photoshop_algo::remove::expand_hole_shadows_and_reflections(w, h, img.ch, &img.data, &hole);
        if let Some(sel) = doc.selection.as_ref() {
            for (v, c) in hole.iter_mut().zip(coverage(sel, win)) {
                *v &= c > 0.0;
            }
        }
        if hole.iter().all(|m| *m) {
            return Err(bad(CMD, "nothing is left around the stroke to fill it from"));
        }
    }
    let (mut data, changed) = match method {
        Method::Classical => (
            ctx.stage(0.0, 1.0, label, |ctl| talos_photoshop_algo::remove::remove_with(w, h, img.ch, &img.data, &hole, SEED, ctl))
                .map_err(|_| EngineError::Cancelled)?,
            hole,
        ),
        Method::Generative => {
            let allowed = doc.selection.as_ref().map(|sel| coverage(sel, win).iter().map(|c| *c > 0.0).collect::<Vec<bool>>());
            generative_fill(ctx, &fmt, &img, (w, h), &hole, allowed.as_deref())?
        }
    };
    // The fill's seam blending can step slightly past the storable range.
    clamp_samples(&fmt, &mut data);
    Ok(Some((Region { rect: win, ch: img.ch, data }, changed)))
}

/// The fill on a new layer above `id`: the hole's pixels (opaque where the source had no alpha),
/// transparent elsewhere. Returns the damage and the new layer.
fn fill_to_new_layer(doc: &mut Document, id: Option<LayerId>, out: &Region, hole: &[bool]) -> Result<(Rect, LayerId)> {
    let base = doc.pixel_format();
    let fmt = PixelFormat::new(base.mode, base.sample, true);
    let n = fmt.channels();
    let colours = n.saturating_sub(1);
    if out.ch != n && out.ch != colours {
        return Err(EngineError::Other("internal error: the fill's channels don't match the document".into()));
    }
    let mut data = vec![0.0f32; hole.len().saturating_mul(n)];
    for ((dst, src), m) in data.chunks_exact_mut(n).zip(out.data.chunks_exact(out.ch)).zip(hole) {
        if !*m {
            continue;
        }
        for (d, s) in dst.iter_mut().zip(src.iter().take(colours)) {
            *d = *s;
        }
        if let Some(a) = dst.last_mut() {
            *a = if out.ch == n { src.last().copied().unwrap_or(1.0) } else { 1.0 };
        }
    }
    let mut l = Layer::raster(doc.next_layer_name("Layer"), fmt);
    crate::pixels_mut(&mut l)?.write_region(out.rect, &data);
    let nid = doc.insert_above(id, l);
    Ok((out.rect, nid))
}

/// Apply a finished removal to the session as one undo step: the fill on the target, or on a new
/// layer above it.
fn apply_fill(s: &mut Session, id: Option<LayerId>, new_layer: bool, p: &Value, filled: Option<(Region, Vec<bool>)>) -> Result<Value> {
    let label = "Remove";
    let Some((out, hole)) = filled else { return Ok(json!({"changed": false})) };
    if new_layer {
        let (damage, nid) = s.edit(label, |doc, active| {
            let r = fill_to_new_layer(doc, id, &out, &hole)?;
            *active = Some(r.1);
            Ok(r)
        })?;
        if let Some(st) = s.active_mut() {
            st.last_damage = Some(damage);
        }
        return Ok(json!({ "damage": damage_json(damage), "layer": nid.0 }));
    }
    let damage = s.edit(label, |doc, _| replace(doc, Target { id, all_layers: false }, p, &out, &hole))?;
    if let Some(st) = s.active_mut() {
        st.last_damage = Some(damage);
    }
    Ok(json!({ "damage": damage_json(damage) }))
}

pub(super) fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let plan = plan(s, p)?;
    let label = "Remove";
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let doc = d.doc.clone();
    let p = p.clone();
    let id = plan.id;
    let new_layer = plan.new_layer;
    crate::jobs::run(
        s,
        label,
        true,
        {
            let p = p.clone();
            move |ctx| {
                ctx.progress(0.0, label);
                let mut work = (*doc).clone();
                run_remove(&mut work, &plan, &p, ctx, label)
            }
        },
        move |s, filled| apply_fill(s, id, new_layer, &p, filled),
    )
}

/// A cancellable, non-mutating preview of `paint.remove`, runnable on any thread: the document
/// as of [`preview`] plus the checked plan. It runs the command's own solver on the command's own
/// window, seed and margins, and applies the fill the way the command does, so its output is
/// exactly what the command would make.
pub struct RemovePreview {
    doc: std::sync::Arc<Document>,
    plan: Plan,
    params: Value,
}

impl RemovePreview {
    /// A copy of the active document with the removal applied (the session is not touched and
    /// nothing is recorded) and the rectangle it changed; `None` for the damage when the command
    /// would be a no-op (an empty layer). Stops with `Cancelled` once `ctx` is cancelled. With
    /// `newLayer` the fill is on the new layer, which is not made active in the copy.
    pub fn run(&self, ctx: &crate::jobs::JobCtx) -> Result<(Document, Option<Rect>)> {
        let label = "Remove preview";
        ctx.progress(0.0, label);
        let mut work = (*self.doc).clone();
        let Some((out, hole)) = run_remove(&mut work, &self.plan, &self.params, ctx, label)? else {
            return Ok((work, None));
        };
        ctx.check()?;
        let damage = if self.plan.new_layer {
            fill_to_new_layer(&mut work, self.plan.id, &out, &hole)?.0
        } else {
            replace(&mut work, Target { id: self.plan.id, all_layers: false }, &self.params, &out, &hole)?
        };
        Ok((work, Some(damage)))
    }
}

/// Prepare the preview of `paint.remove` with params `p` on the active document. Validates and
/// bounds the request exactly as the command does (stroke size, canvas overlap, sampling window),
/// so invalid or oversized input is an error before any pixels are allocated.
pub fn preview(s: &Session, p: &Value) -> Result<RemovePreview> {
    crate::retouch_cmds::has_pixel_layer(s).map_err(|m| bad(CMD, m))?;
    let plan = plan(s, p)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    Ok(RemovePreview { doc: d.doc.clone(), plan, params: p.clone() })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn remove_method_defaults_to_the_unchanged_classical_solver() {
        assert_eq!(method(&json!({})).unwrap(), Method::Classical);
        assert_eq!(method(&json!({"method": "classical"})).unwrap(), Method::Classical);
        assert_eq!(method(&json!({"method": "generative"})).unwrap(), Method::Generative);
        assert!(matches!(method(&json!({"method": "cloud"})), Err(EngineError::Disabled(..))));
        assert!(method(&json!({"method": "unknown"})).is_err());
        assert!(method(&json!({"method": true})).is_err());
    }

    #[test]
    fn cloud_remove_is_disabled_in_local_only_mode() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
        let params = json!({"points": [[32, 32]], "size": 8, "method": "cloud"});
        let err = s.execute("paint.remove", params.clone()).unwrap_err().to_string();
        assert!(err.contains("Cloud AI has been removed"), "{err}");
        assert!(preview(&s, &params).is_err());
    }

    fn rgb_fmt() -> PixelFormat {
        PixelFormat::RGBA8
    }

    #[test]
    fn generative_fill_rejects_unsupported_modes_without_calling_the_model() {
        let img = Region { rect: Rect::new(0, 0, 4, 4), ch: 5, data: vec![0.5; 4 * 4 * 5] };
        let mut fmt = rgb_fmt();
        fmt.mode = talos_photoshop_color::ColorMode::Cmyk;
        let mut hole = vec![false; 16];
        hole[5] = true;
        let called = std::cell::Cell::new(false);
        let r = generative_fill_with(&fmt, &img, (4, 4), &hole, None, |_| {
            called.set(true);
            Ok(Vec::new())
        });
        assert!(r.unwrap_err().to_string().contains("RGB and Grayscale"));
        assert!(!called.get());
    }

    #[test]
    fn generative_fill_changes_only_the_hole_and_its_feather_and_propagates_errors() {
        let (w, h) = (24, 24);
        let img = Region { rect: Rect::new(0, 0, w as i32, h as i32), ch: 4, data: (0..w * h).flat_map(|_| [0.9, 0.9, 0.9, 1.0]).collect() };
        let before = img.data.clone();
        let fmt = rgb_fmt();
        let mut hole = vec![false; w * h];
        hole[12 * w + 12] = true;
        let (out, changed) = generative_fill_with(&fmt, &img, (w, h), &hole, None, |p| {
            assert_eq!((p.image.len(), p.mask.len()), (3 * 512 * 512, 512 * 512));
            Ok(vec![0.0; 3 * 512 * 512])
        })
        .unwrap();
        let hp = &out[(12 * w + 12) * 4..][..4];
        assert!(hp[..3].iter().all(|v| (v - 0.5).abs() < 1e-5) && hp[3] == 1.0);
        for (i, px) in out.chunks(4).enumerate() {
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            let in_band = (x - 12).abs() <= 3 && (y - 12).abs() <= 3;
            assert_eq!(changed[i], in_band, "({x},{y})");
            if !in_band {
                assert_eq!(px, [0.9, 0.9, 0.9, 1.0], "({x},{y}) must be untouched");
            }
        }
        // failures hand back nothing and leave the source as it was
        assert!(matches!(generative_fill_with(&fmt, &img, (w, h), &hole, None, |_| Err(EngineError::Cancelled)), Err(EngineError::Cancelled)));
        assert!(generative_fill_with(&fmt, &img, (w, h), &hole, None, |_| Ok(vec![0.0; 3])).is_err());
        assert!(generative_fill_with(&fmt, &img, (w, h), &vec![false; w * h], None, |_| Ok(Vec::new())).is_err());
        assert_eq!(img.data, before);
    }

    #[test]
    fn explicitly_selected_generative_method_reports_missing_setup_without_network_or_mutation() {
        let dir = std::env::temp_dir().join(format!("talos-photoshop-remove-empty-{}", std::process::id()));
        let r = crate::local_ai::Readiness {
            models: crate::local_ai::Component::MODELS.map(|c| {
                let f = c.model_file().unwrap();
                crate::local_ai::model_part(&dir.join(f.file), f)
            }),
            runtime: crate::local_ai::runtime_part(&dir, crate::local_ai::RUNTIME_ASSET.as_ref()),
        };
        let msg = r.problem().expect("an empty directory has nothing installed");
        assert!(msg.contains("only downloaded when you ask") || msg.contains("supports"), "{msg}");
        assert_eq!(method(&json!({"method": "generative"})).unwrap(), Method::Generative);
    }

    #[test]
    fn remove_tool_v2_shadows_expands_cast_shadow_on_canvas() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 48, "height": 40})).unwrap();
        s.edit("paint", |doc, active| {
            let lid = active.unwrap();
            if let Some(surf) = doc.layer_mut(lid).and_then(|l| l.surface_mut()) {
                surf.fill_rect(Rect::new(0, 0, 48, 40), &[0.9, 0.9, 0.9, 1.0]);
                surf.fill_rect(Rect::new(20, 10, 28, 18), &[0.8, 0.2, 0.2, 1.0]);
                // Cast shadow below object
                surf.fill_rect(Rect::new(22, 18, 30, 24), &[0.25, 0.25, 0.26, 1.0]);
            }
            Ok(())
        })
        .unwrap();

        // Stroke only over the red object (y=14); removeShadows=true also clears y=20 cast shadow
        s.execute(
            "paint.remove",
            json!({
                "points": [[21, 14, 1.0], [27, 14, 1.0]],
                "size": 8,
                "removeShadows": true
            }),
        )
        .unwrap();
        let d = s.active().unwrap();
        let surf = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap();
        let px_shadow = surf.pixel(26, 21);
        assert!(px_shadow[0] > 0.70, "expected cast shadow filled with floor brightness, got {px_shadow:?}");
    }
}
