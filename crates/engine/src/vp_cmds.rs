//! Filter › Vanishing Point: perspective planes (drawn, or torn off an edge of another plane),
//! pasting an image onto a plane and the perspective clone stamp, as one replayable command
//! ([`talos_photoshop_algo::vanishing`]). The edit lands on the active pixel layer, or on a new layer
//! with `"newLayer": true` (Photoshop's advice for non-destructive Vanishing Point work).

use serde_json::{Value, json};
use talos_photoshop_algo::transform::Homography;
use talos_photoshop_algo::vanishing::{Edge, PlaneCheck, Scene, VpPlane, clone_stroke, paste};
use talos_photoshop_doc::{Document, Layer, LayerContent, LayerId};
use talos_photoshop_geom::Rect;
use talos_photoshop_raster::Surface;

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

pub const VP: &str = "filter.vanishingPoint";

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: VP.into(), msg: msg.into() }
}

fn pt(v: &Value) -> Option<[f64; 2]> {
    Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?])
}

/// Builds the scene from `"planes"`.
pub fn scene(p: &Value, canvas: Rect) -> Result<Scene> {
    let planes = p
        .get("planes")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad("pass `planes`: [{\"corners\":[[x,y]×4]}, {\"from\":0,\"edge\":\"top\",\"angle\":90}]"))?;
    let center = [(canvas.x0 + canvas.x1) as f64 / 2.0, (canvas.y0 + canvas.y1) as f64 / 2.0];
    let corners = |v: &Value| -> Option<[[f64; 2]; 4]> {
        let a = v.get("corners")?.as_array()?;
        Some([pt(a.first()?)?, pt(a.get(1)?)?, pt(a.get(2)?)?, pt(a.get(3)?)?])
    };
    // A drawn quad must be convex (Photoshop's red plane): a bow-tie or dented quad has no
    // perspective to paste or clone along.
    let drawn = |i: usize, c: [[f64; 2]; 4]| -> Result<VpPlane> {
        let pl = VpPlane { corners: c };
        if pl.check(center) == PlaneCheck::Invalid {
            return Err(bad(format!("plane {i}: the four corners must form a convex quad")));
        }
        Ok(pl)
    };
    let first = planes.first().and_then(corners).ok_or_else(|| bad("the first plane needs four `corners`"))?;
    let first = drawn(0, first)?;
    let focal = p.get("focalLength").and_then(Value::as_f64).filter(|f| *f > 0.0);
    let mut sc = Scene::new(first, center, focal, canvas.width().max(canvas.height()) as f64);
    for (i, pl) in planes.iter().enumerate().skip(1) {
        if let Some(c) = corners(pl) {
            sc.planes.push(drawn(i, c)?);
            continue;
        }
        let from = pl
            .get("from")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .filter(|f| *f < sc.planes.len())
            .ok_or_else(|| bad(format!("plane {i}: `corners` or `from` (an earlier plane)")))?;
        let edge = match pl.get("edge").and_then(Value::as_str).unwrap_or("top") {
            "top" => Edge::Top,
            "right" => Edge::Right,
            "bottom" => Edge::Bottom,
            "left" => Edge::Left,
            e => return Err(bad(format!("plane {i}: unknown edge `{e}`"))),
        };
        let angle = pl.get("angle").and_then(Value::as_f64).unwrap_or(90.0);
        let depth = pl.get("depth").and_then(Value::as_f64).unwrap_or(1.0);
        sc.tear_off(from, edge, angle, depth).ok_or_else(|| bad(format!("plane {i} would lie behind the camera")))?;
    }
    if sc.planes.iter().any(|p| p.homography().is_none()) {
        return Err(bad("a plane is degenerate"));
    }
    Ok(sc)
}

fn has_layer(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    match d.active_layer.and_then(|id| d.doc.layer(id)).map(|l| &l.content) {
        Some(LayerContent::Raster(_)) => Ok(()),
        Some(other) => Err(format!("Vanishing Point needs a pixel layer (active layer is {} {} layer)", other.article(), other.kind_name())),
        None => Err("no active layer".into()),
    }
}

/// Composites `top` over `dst` (premultiplied source-over), same format.
fn over(dst: &mut Surface, top: &Surface) {
    let b = top.content_bounds();
    if b.is_empty() {
        return;
    }
    let top = if top.format() == dst.format() { top.clone() } else { top.convert(dst.format()) };
    let fmt = dst.format();
    let n = fmt.channels();
    let (t, mut d) = (top.read_region(b), dst.read_region(b));
    for (tp, dp) in t.chunks_exact(n).zip(d.chunks_exact_mut(n)) {
        if !fmt.alpha {
            dp.copy_from_slice(tp);
            continue;
        }
        let (ta, da) = (tp[n - 1], dp[n - 1]);
        let oa = ta + da * (1.0 - ta);
        for c in 0..n - 1 {
            dp[c] = if oa > 0.0 { (tp[c] * ta + dp[c] * da * (1.0 - ta)) / oa } else { 0.0 };
        }
        dp[n - 1] = oa;
    }
    dst.write_region(b, &d);
}

/// A marquee `[u0, v0, u1, v1]` in plane coordinates: finite, ordered, clamped to the plane.
fn marquee(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array().filter(|a| a.len() == 4)?;
    let mut m = [0.0; 4];
    for (o, x) in m.iter_mut().zip(a) {
        *o = x.as_f64().filter(|x| x.is_finite())?;
    }
    let b = [m[0].min(m[2]).clamp(0.0, 1.0), m[1].min(m[3]).clamp(0.0, 1.0), m[0].max(m[2]).clamp(0.0, 1.0), m[1].max(m[3]).clamp(0.0, 1.0)];
    (b[2] - b[0] > 1e-9 && b[3] - b[1] > 1e-9).then_some(b)
}

fn inside(b: &[f64; 4], u: f64, v: f64) -> bool {
    u >= b[0] && u <= b[2] && v >= b[1] && v <= b[3]
}

/// Clears `s` wherever the pixel centre lies outside the marquee on the plane.
fn clip_to_marquee(s: &mut Surface, inv: &Homography, b: &[f64; 4]) {
    let r = s.content_bounds();
    let fmt = s.format();
    if r.is_empty() || !fmt.alpha {
        return;
    }
    let n = fmt.channels();
    let w = r.width() as usize;
    let mut d = s.read_region(r);
    for (i, px) in d.chunks_exact_mut(n).enumerate() {
        let (x, y) = (r.x0 + (i % w) as i32, r.y0 + (i / w) as i32);
        let (u, v) = inv.apply(f64::from(x) + 0.5, f64::from(y) + 0.5);
        if !inside(b, u, v) {
            px.fill(0.0);
        }
    }
    s.write_region(r, &d);
    s.prune();
}

/// Moves, copies or cuts the pixels under a plane-space marquee, within the plane. A move or
/// copy slides them by `by` along the plane's perspective (nearest-pixel sampling); a cut
/// (`by` = `None`) just clears them. `keep` leaves the originals in place (copy).
fn plane_pixels(surf: &mut Surface, canvas: Rect, plane: &VpPlane, h: &Homography, b: &[f64; 4], by: Option<[f64; 2]>, keep: bool) -> Result<()> {
    let fmt = surf.format();
    if !fmt.alpha {
        return Err(bad("moving or cutting pixels needs a layer with transparency"));
    }
    let inv = h.inverse().ok_or_else(|| bad("a plane is degenerate"))?;
    let xs = plane.corners.map(|c| c[0]);
    let ys = plane.corners.map(|c| c[1]);
    let lo = |v: &[f64; 4]| v.iter().copied().fold(f64::INFINITY, f64::min).floor();
    let hi = |v: &[f64; 4]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max).ceil();
    let r = Rect::new(
        lo(&xs).max(f64::from(canvas.x0)) as i32,
        lo(&ys).max(f64::from(canvas.y0)) as i32,
        hi(&xs).min(f64::from(canvas.x1)) as i32,
        hi(&ys).min(f64::from(canvas.y1)) as i32,
    );
    if r.is_empty() {
        return Ok(());
    }
    let n = fmt.channels();
    let w = r.width() as usize;
    let snap = surf.read_region(r);
    let mut out = snap.clone();
    let uv_at = |i: usize| inv.apply(f64::from(r.x0) + (i % w) as f64 + 0.5, f64::from(r.y0) + (i / w) as f64 + 0.5);
    let on_plane = |u: f64, v: f64| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v);
    if !keep {
        for (i, px) in out.chunks_exact_mut(n).enumerate() {
            let (u, v) = uv_at(i);
            if on_plane(u, v) && inside(b, u, v) {
                px.fill(0.0);
            }
        }
    }
    if let Some([du, dv]) = by {
        for i in 0..out.len() / n {
            let (u, v) = uv_at(i);
            let (su, sv) = (u - du, v - dv);
            if !on_plane(u, v) || !inside(b, su, sv) {
                continue;
            }
            let (sx, sy) = h.apply(su, sv);
            let (px, py) = (sx.floor() as i32 - r.x0, sy.floor() as i32 - r.y0);
            if px < 0 || py < 0 || px as usize >= w || py as usize >= r.height() as usize {
                continue;
            }
            let s = (py as usize * w + px as usize) * n;
            let (t, d) = (&snap[s..s + n], &mut out[i * n..(i + 1) * n]);
            let (ta, da) = (t[n - 1], d[n - 1]);
            let oa = ta + da * (1.0 - ta);
            for c in 0..n - 1 {
                d[c] = if oa > 0.0 { (t[c] * ta + d[c] * da * (1.0 - ta)) / oa } else { 0.0 };
            }
            d[n - 1] = oa;
        }
    }
    surf.write_region(r, &out);
    surf.prune();
    Ok(())
}

/// A resolved paste: plane, source pixels and bounds, placement, width and optional marquee clip.
type PasteItem = (usize, Surface, Rect, [f64; 2], f64, Option<[f64; 4]>);
/// A resolved marquee operation: plane, bounds, offset (None cuts) and whether it copies.
type PixelOp = (usize, [f64; 4], Option<[f64; 2]>, bool);

/// Most marquee pixel operations in one command.
const MAX_PIXEL_OPS: usize = 32;

fn vanishing_point(s: &mut Session, p: &Value) -> Result<Value> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let canvas = st.doc.bounds();
    let sc = scene(p, canvas)?;
    // Paste sources resolved up front (layer pixels or the clipboard).
    let mut pastes: Vec<PasteItem> = Vec::new();
    for (k, item) in p.get("paste").and_then(Value::as_array).cloned().unwrap_or_default().iter().enumerate() {
        let plane = item.get("plane").and_then(Value::as_u64).unwrap_or(0) as usize;
        if plane >= sc.planes.len() {
            return Err(bad(format!("paste {k}: no plane {plane}")));
        }
        let (surf, rect) = match item.get("layer").and_then(Value::as_u64) {
            Some(l) => {
                let sf = st.doc.layer(LayerId(l)).and_then(Layer::surface).ok_or(EngineError::NoLayer(LayerId(l)))?;
                (sf.clone(), sf.content_bounds())
            }
            None => {
                let clip = s.clipboard.as_ref().ok_or_else(|| bad(format!("paste {k}: nothing on the clipboard (or pass `layer`)")))?;
                (clip.surface.clone(), clip.surface.content_bounds())
            }
        };
        let at = item.get("at").and_then(pt).unwrap_or([0.25, 0.25]);
        let width = item.get("width").and_then(Value::as_f64).unwrap_or(0.5).clamp(0.01, 10.0);
        let clip = match item.get("clip") {
            None | Some(Value::Null) => None,
            Some(c) => Some(marquee(c).ok_or_else(|| bad(format!("paste {k}: `clip` must be [u0,v0,u1,v1] with u1>u0, v1>v0")))?),
        };
        pastes.push((plane, surf, rect, at, width, clip));
    }
    // Marquee pixel operations: {"plane","bounds":[u0,v0,u1,v1],"mode":"move|copy|cut","by":[du,dv]}.
    let mut pixel_ops: Vec<PixelOp> = Vec::new();
    let op_items = p.get("pixels").and_then(Value::as_array).cloned().unwrap_or_default();
    if op_items.len() > MAX_PIXEL_OPS {
        return Err(bad(format!("at most {MAX_PIXEL_OPS} `pixels` operations")));
    }
    for (k, item) in op_items.iter().enumerate() {
        let plane = item.get("plane").and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
        if plane >= sc.planes.len() {
            return Err(bad(format!("pixels {k}: no plane {plane}")));
        }
        let b = item.get("bounds").and_then(marquee).ok_or_else(|| bad(format!("pixels {k}: `bounds` must be [u0,v0,u1,v1] with u1>u0, v1>v0")))?;
        let mode = item.get("mode").and_then(Value::as_str).unwrap_or("move");
        if !matches!(mode, "move" | "copy" | "cut") {
            return Err(bad(format!("pixels {k}: mode is move|copy|cut, not `{mode}`")));
        }
        let by = if mode == "cut" {
            None
        } else {
            Some(item.get("by").and_then(pt).filter(|by| by.iter().all(|x| x.abs() <= 2.0)).ok_or_else(|| bad(format!("pixels {k}: `by` [du,dv] within ?2")))?)
        };
        pixel_ops.push((plane, b, by, mode == "copy"));
    }
    let clones: Vec<Value> = p.get("clone").and_then(Value::as_array).cloned().unwrap_or_default();
    let new_layer = p.get("newLayer").and_then(Value::as_bool).unwrap_or(false);
    let mut dabs = 0usize;
    let target = s.edit("Vanishing Point", |doc: &mut Document, active| {
        let id = if new_layer {
            let l = Layer::raster(doc.next_layer_name("Vanishing Point"), doc.pixel_format());
            let nid = doc.insert_above(*active, l);
            *active = Some(nid);
            nid
        } else {
            active.ok_or_else(|| EngineError::Other("no active layer".into()))?
        };
        // A new layer clones from the visible image; otherwise from the layer itself.
        let base: Option<Surface> = new_layer.then(|| crate::file_cmds::flattened(doc, doc.pixel_format()));
        let locks = doc.effective_locks(id);
        let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        if locks.all || locks.pixels {
            return Err(EngineError::Other(format!("layer \"{}\" is locked", l.name)));
        }
        let surf = l.surface_mut().ok_or_else(|| EngineError::Other("Vanishing Point needs a pixel layer".into()))?;
        for (plane, src, rect, at, width, clip) in &pastes {
            if let Some(mut out) = paste(&sc, *plane, src, *rect, *at, *width)? {
                if let Some(b) = clip
                    && let Some(inv) = sc.frame(*plane).and_then(|(h, _, _)| h.inverse())
                {
                    clip_to_marquee(&mut out, &inv, b);
                }
                over(surf, &out);
            }
        }
        for (plane, b, by, keep) in &pixel_ops {
            let (pl, (h, _, _)) = sc.planes.get(*plane).zip(sc.frame(*plane)).ok_or_else(|| bad("a plane is degenerate"))?;
            plane_pixels(surf, canvas, pl, &h, b, *by, *keep)?;
        }
        for (k, c) in clones.iter().enumerate() {
            let source = c.get("source").and_then(pt).ok_or_else(|| bad(format!("clone {k}: `source` [x,y]")))?;
            let points: Vec<[f64; 2]> = c.get("points").and_then(Value::as_array).map(|a| a.iter().filter_map(pt).collect()).unwrap_or_default();
            let size = c.get("size").and_then(Value::as_f64).unwrap_or(40.0).clamp(1.0, 2000.0);
            let hardness = c.get("hardness").and_then(Value::as_f64).unwrap_or(50.0).clamp(0.0, 100.0) / 100.0;
            let opacity = (c.get("opacity").and_then(Value::as_f64).unwrap_or(100.0).clamp(0.0, 100.0) / 100.0) as f32;
            // Sample from the original pixels (merged with what's been pasted).
            let mut work = match &base {
                Some(b) => {
                    let mut w = b.clone();
                    over(&mut w, surf);
                    w
                }
                None => surf.clone(),
            };
            let before = work.clone();
            dabs += clone_stroke(&sc, &mut work, source, &points, size, hardness, opacity);
            // Copy back only what the stroke changed.
            let b = work.content_bounds().union(&before.content_bounds());
            if !b.is_empty() {
                let (nw, ow) = (work.read_region(b), before.read_region(b));
                let n = surf.format().channels();
                let mut cur = surf.read_region(b);
                for i in 0..cur.len() / n {
                    if nw[i * n..(i + 1) * n] != ow[i * n..(i + 1) * n] {
                        cur[i * n..(i + 1) * n].copy_from_slice(&nw[i * n..(i + 1) * n]);
                    }
                }
                surf.write_region(b, &cur);
            }
        }
        surf.prune();
        Ok(id)
    })?;
    let planes: Vec<Value> = sc
        .planes
        .iter()
        .enumerate()
        .map(|(i, pl)| {
            let (lu, lv) = sc.lifted(i).lengths();
            json!({"corners": pl.corners, "aspect": lu / lv})
        })
        .collect();
    Ok(json!({"layer": target.0, "focal": sc.focal, "planes": planes, "pasted": pastes.len(), "pixelOps": pixel_ops.len(), "dabs": dabs}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: VP,
        label: "Vanishing Point…",
        menu: &["Filter"],
        shortcut: Some("Cmd+Alt+V"),
        params: r##"{"planes":[{"corners":[[x,y]×4]} | {"from":plane,"edge":"top|right|bottom|left","angle":deg=90,"depth":1}],"focalLength":px=0,"paste":[{"plane":0,"layer":id? (else the clipboard),"at":[u,v]=[0.25,0.25],"width":0..1=0.5,"clip":[u0,v0,u1,v1]? (marquee)}],"pixels":[{"plane":0,"bounds":[u0,v0,u1,v1],"mode":"move|copy|cut"=move,"by":[du,dv] (within the plane, ?2)}],"clone":[{"source":[x,y],"points":[[x,y]],"size":px=40,"hardness":0..100=50,"opacity":0..100=100}],"newLayer":bool=false}"##,
        enabled: has_layer,
        run: vanishing_point,
        journal: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_paste_and_clone() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 400, "height": 300})).unwrap();
        s.execute("layer.new.layer", json!({"name": "floor"})).unwrap();
        s.execute("edit.fill", json!({"color": "#404040"})).unwrap();
        let floor = s.active().unwrap().active_layer.unwrap();
        // A trapezoid "floor" receding to the top.
        let planes = json!([{"corners": [[120, 120], [280, 120], [360, 280], [40, 280]]}, {"from": 0, "edge": "top", "angle": 90}]);
        s.execute("layer.new.layer", json!({"name": "sticker"})).unwrap();
        s.edit("sticker", |doc, active| {
            doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 0, 40, 20), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        let sticker = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.select", json!({"layer": floor.0})).unwrap();
        let r = s.execute(VP, json!({"planes": planes, "paste": [{"plane": 0, "layer": sticker.0, "at": [0.3, 0.4], "width": 0.4}]})).unwrap();
        assert_eq!(r["planes"].as_array().unwrap().len(), 2);
        assert!(r["focal"].as_f64().unwrap() > 50.0, "{r}");
        let l = s.active().unwrap().doc.layer(floor).unwrap().surface().unwrap().clone();
        // The paste covers the plane's middle and not its far corner.
        let h = VpPlane { corners: [[120.0, 120.0], [280.0, 120.0], [360.0, 280.0], [40.0, 280.0]] }.homography().unwrap();
        let (x, y) = h.apply(0.5, 0.41);
        assert!(l.rgba(x as i32, y as i32)[0] > 0.9, "{:?}", l.rgba(x as i32, y as i32));
        assert!(l.rgba(130, 125)[0] < 0.5);
        s.undo();
        // Clone: copy the bright stripe painted near the bottom to the top of the floor.
        s.edit("stripe", |doc, _| {
            doc.layer_mut(floor).unwrap().surface_mut().unwrap().fill_rect(Rect::new(180, 250, 220, 265), &[0.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("layer.select", json!({"layer": floor.0})).unwrap();
        let r = s
            .execute(VP, json!({"planes": planes, "clone": [{"source": [200, 257], "points": [[200, 160], [205, 160]], "size": 12, "hardness": 80}]}))
            .unwrap();
        assert!(r["dabs"].as_u64().unwrap() >= 1, "{r}");
        let l = s.active().unwrap().doc.layer(floor).unwrap().surface().unwrap();
        assert!(l.rgba(200, 160)[1] > 0.8, "{:?}", l.rgba(200, 160));
        assert!(s.execute(VP, json!({})).is_err());
        assert!(s.execute(VP, json!({"planes": [{"corners": [[0, 0], [1, 1]]}]})).is_err());
        let r = s.execute(VP, json!({"planes": planes, "newLayer": true})).unwrap();
        assert_ne!(r["layer"].as_u64().unwrap(), floor.0);
    }

    #[test]
    fn rejects_planes_that_are_not_convex() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 200, "depth": 16})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        let bowtie = json!([[20, 20], [180, 180], [180, 20], [20, 180]]);
        let dent = json!([[20, 20], [180, 20], [60, 60], [20, 180]]);
        let square = json!([[20, 20], [180, 20], [180, 180], [20, 180]]);
        for planes in [json!([{"corners": bowtie}]), json!([{"corners": square}, {"corners": dent}])] {
            let e = s.execute(VP, json!({"planes": planes})).unwrap_err().to_string();
            assert!(e.contains("convex"), "{e}");
        }
        assert!(s.execute(VP, json!({"planes": [{"corners": square}]})).is_ok());
    }

    fn pixel_session() -> (Session, LayerId, Value) {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 240, "height": 160, "depth": 16})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap();
        s.edit("square", |doc, _| {
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(Rect::new(40, 40, 80, 80), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        (s, id, json!([{"corners": [[20, 20], [220, 20], [220, 140], [20, 140]]}]))
    }

    fn alpha(s: &Session, id: LayerId, x: i32, y: i32) -> f32 {
        s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().rgba(x, y)[3]
    }

    #[test]
    fn marquee_move_copy_and_cut_pixels_within_the_plane() {
        let around = json!([0.05, 0.1, 0.35, 0.55]);
        let (mut s, id, planes) = pixel_session();
        s.execute(VP, json!({"planes": planes, "pixels": [{"plane": 0, "bounds": around, "by": [0.25, 0]}]})).unwrap();
        assert!(alpha(&s, id, 60, 60) < 0.01, "the original spot is cleared");
        assert!(alpha(&s, id, 110, 60) > 0.9, "the pixels land 50px to the right");
        s.undo();
        assert!(alpha(&s, id, 60, 60) > 0.9 && alpha(&s, id, 110, 60) < 0.01);
        s.redo();
        assert!(alpha(&s, id, 110, 60) > 0.9);
        s.undo();
        s.execute(VP, json!({"planes": planes, "pixels": [{"plane": 0, "bounds": around, "mode": "copy", "by": [0.25, 0]}]})).unwrap();
        assert!(alpha(&s, id, 60, 60) > 0.9 && alpha(&s, id, 110, 60) > 0.9, "a copy keeps the original");
        s.undo();
        s.execute(VP, json!({"planes": planes, "pixels": [{"plane": 0, "bounds": around, "mode": "cut"}]})).unwrap();
        assert!(alpha(&s, id, 60, 60) < 0.01 && alpha(&s, id, 110, 60) < 0.01);
        // A move past the plane's edge is clipped to the plane.
        s.undo();
        s.execute(VP, json!({"planes": planes, "pixels": [{"plane": 0, "bounds": around, "by": [0.95, 0]}]})).unwrap();
        assert!(alpha(&s, id, 60, 60) < 0.01 && alpha(&s, id, 225, 60) < 0.01, "nothing leaves the plane");
    }

    #[test]
    fn marquee_pixel_ops_validate_their_params() {
        let (mut s, _, planes) = pixel_session();
        let ok = [0.1, 0.1, 0.3, 0.5];
        let many: Vec<Value> = (0..=MAX_PIXEL_OPS).map(|_| json!({"bounds": ok, "mode": "cut"})).collect();
        for pixels in [
            json!([{"bounds": [0.3, 0.3, 0.3, 0.9], "by": [0, 0]}]),
            json!([{"bounds": [0.1, 0.1, 0.3, "x"], "by": [0, 0]}]),
            json!([{"bounds": ok}]),
            json!([{"bounds": ok, "by": [5, 0]}]),
            json!([{"bounds": ok, "by": [0, 0], "mode": "warp"}]),
            json!([{"bounds": ok, "mode": "cut", "plane": 3}]),
            Value::Array(many),
        ] {
            assert!(s.execute(VP, json!({"planes": planes, "pixels": pixels})).is_err(), "{pixels}");
        }
        assert!(s.execute(VP, json!({"planes": planes, "paste": [{"plane": 0, "clip": [0.5, 0.5, 0.5, 0.9]}]})).is_err());
    }

    #[test]
    fn paste_is_clipped_to_the_marquee() {
        let (mut s, floor, planes) = pixel_session();
        s.execute("layer.new.layer", json!({})).unwrap();
        let sticker = s.active().unwrap().active_layer.unwrap();
        s.edit("sticker", |doc, _| {
            doc.layer_mut(sticker).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 100, 40, 120), &[0.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("layer.select", json!({"layer": floor.0})).unwrap();
        let paste = |clip: Option<Value>| {
            let mut item = json!({"plane": 0, "layer": sticker.0, "at": [0.3, 0.4], "width": 0.4});
            if let Some(c) = clip {
                item["clip"] = c;
            }
            json!({"planes": planes, "paste": [item]})
        };
        let green = |s: &Session, x| s.active().unwrap().doc.layer(floor).unwrap().surface().unwrap().rgba(x, 90);
        s.execute(VP, paste(None)).unwrap();
        assert!(green(&s, 100)[1] > 0.9 && green(&s, 140)[1] > 0.9);
        s.undo();
        // u < 0.5 is x < 120.
        s.execute(VP, paste(Some(json!([0.0, 0.0, 0.5, 1.0])))).unwrap();
        assert!(green(&s, 100)[1] > 0.9, "inside the marquee");
        assert!(green(&s, 140)[3] < 0.01, "outside the marquee");
        s.undo();
        assert!(green(&s, 100)[3] < 0.01);
    }
}
