//! Filter › Vanishing Point on the canvas (dialog mode).
//!
//! **Create Plane** (C): four clicks set a plane's corners, in any order. **Edit Plane** (V):
//! drag a corner node, or an edge node to slide that edge along the plane's own perspective;
//! click a plane to select it, Delete removes it. **Marquee** (M) selects a region on a plane;
//! **Clone Stamp** (S) uses Alt-click to sample and paints perspective clone strokes. Tear Off
//! creates a child plane at the selected edge. The plane's grid is drawn at the Grid Size and,
//! like Photoshop's, in the accent colour when the plane is valid, yellow when its perspective is
//! doubtful and red when it is invalid ([`VpPlane::check`]). With an image on the clipboard the
//! selected plane shows it pasted in perspective; drag it to move it on the plane. ↩ / OK runs
//! `filter.vanishingPoint` with the planes, paste and clone strokes, so the image edits land in
//! one history step and an action or agent can replay them exactly.

use egui::{Color32, Pos2, Stroke, TextureHandle, pos2};
use talos_photoshop_algo::transform::Homography;
use talos_photoshop_algo::vanishing::{Edge, PlaneCheck, Scene, VpPlane};
use talos_photoshop_doc::{LayerContent, LayerId};
use talos_photoshop_engine::vp_cmds::VP;
use talos_photoshop_geom::Rect;
use serde_json::{Value, json};

use crate::TalosPhotoshopApp;
use crate::canvas::{ToolEvent, ViewXform};
use crate::edit_history::{EditHistory, Step};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VpTool {
    EditPlane,
    CreatePlane,
    Marquee,
    CloneStamp,
}

enum Drag {
    /// A corner node, and the pointer offset from it.
    Corner { plane: usize, corner: usize, offset: [f64; 2] },
    /// An edge node (0 top, 1 right, 2 bottom, 3 left): the edge slides along the plane's
    /// perspective as it was at the press.
    Edge { plane: usize, edge: usize, h: Homography, inv: Homography },
    /// The pasted image, and the pointer offset from its top-left in plane coordinates.
    Paste { offset: [f64; 2] },
    /// Marquee corners in the selected plane's unit-square coordinates.
    Marquee { plane: usize, start: [f64; 2], current: [f64; 2] },
    /// A perspective clone stroke being drawn.
    Clone(CloneStroke),
    /// The marquee's pixels being moved (or copied with Alt) within the plane: the offset so far.
    MoveSel { plane: usize, start: [f64; 2], bounds: [f64; 4], by: [f64; 2], copy: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct CloneStroke {
    source: [f64; 2],
    points: Vec<[f64; 2]>,
    size: f64,
    hardness: f64,
    opacity: f64,
}

/// A move, copy (`by`, `copy`) or cut (`by` = `None`) of the marquee's pixels within a plane.
#[derive(Clone, Debug, PartialEq)]
struct PixelOp {
    plane: usize,
    bounds: [f64; 4],
    by: Option<[f64; 2]>,
    copy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct VpSelection {
    plane: usize,
    bounds: [f64; 4],
}

/// The clipboard image shown pasted onto the plane.
struct Clip {
    texture: TextureHandle,
    width: f64,
    height: f64,
}

pub struct VpSession {
    pub layer: LayerId,
    canvas: Rect,
    pub planes: Vec<VpPlane>,
    pub tool: VpTool,
    /// Corners clicked so far with Create Plane.
    pending: Vec<[f64; 2]>,
    pub selected: Option<usize>,
    /// Grid cell size in px at the plane's nearest edge.
    pub grid_size: f64,
    /// Paste the clipboard onto the selected plane on OK.
    pub paste: bool,
    /// Top-left of the pasted image in plane coordinates (0..1).
    pub paste_at: [f64; 2],
    /// Width of the pasted image as a fraction of the plane's width.
    pub paste_width: f64,
    pub new_layer: bool,
    pub clone_size: f64,
    pub clone_hardness: f64,
    pub clone_opacity: f64,
    pub tear_edge: Edge,
    pub tear_angle: f64,
    pub tear_depth: f64,
    pub clone_source: Option<[f64; 2]>,
    selection: Option<VpSelection>,
    clones: Vec<CloneStroke>,
    pixel_ops: Vec<PixelOp>,
    clip: Option<Clip>,
    drag: Option<Drag>,
    history: EditHistory<VpEdit>,
}

/// What ⌘Z steps through: planes, paste placement, and perspective clone strokes.
type VpEdit = (Vec<VpPlane>, [f64; 2], f64, Vec<CloneStroke>, Vec<PixelOp>);

/// Most planes a session holds (the control channel can't make it allocate without bound).
const MAX_PLANES: usize = 64;
/// Most grid lines drawn per direction.
const MAX_LINES: usize = 200;
/// Bound recorded clone paths created by a long pointer gesture.
const MAX_CLONE_POINTS: usize = 4096;
const MAX_CLONE_STROKES: usize = 256;
const MAX_PIXEL_OPS: usize = 32;

impl VpSession {
    pub fn describe(&self) -> Value {
        let center = self.center();
        let planes: Vec<Value> = self.planes.iter().map(|p| json!({"corners": p.corners, "check": p.check(center)})).collect();
        json!({
            "layer": self.layer.0,
            "tool": self.tool,
            "planes": planes,
            "pending": self.pending,
            "selected": self.selected,
            "gridSize": self.grid_size,
            "paste": self.paste && self.clip.is_some(),
            "pasteAt": self.paste_at,
            "pasteWidth": self.paste_width,
            "newLayer": self.new_layer,
            "cloneSource": self.clone_source,
            "selection": self.selection.map(|selection| json!({"plane": selection.plane, "bounds": selection.bounds})),
            "cloneStrokes": self.clones.len(),
            "pixelOps": self.pixel_ops.len(),
        })
    }

    fn center(&self) -> [f64; 2] {
        let c = self.canvas;
        [f64::from(c.x0 + c.x1) / 2.0, f64::from(c.y0 + c.y1) / 2.0]
    }

    /// The planes with the shared camera the engine derives from the first one.
    fn scene(&self) -> Option<Scene> {
        let first = self.planes.first()?.clone();
        let fallback = f64::from(self.canvas.width().max(self.canvas.height()));
        let mut sc = Scene::new(first, self.center(), None, fallback);
        sc.planes.extend(self.planes.iter().skip(1).cloned());
        Some(sc)
    }

    /// Plane `i`'s unit square → image map and metric side lengths.
    fn frame(&self, i: usize) -> Option<(Homography, f64, f64)> {
        if i >= self.planes.len() {
            return None;
        }
        let (h, lu, lv) = self.scene()?.frame(i)?;
        (lu.is_finite() && lv.is_finite() && lu > 1e-12 && lv > 1e-12).then_some((h, lu, lv))
    }

    /// The plane the paste lands on.
    fn paste_plane(&self) -> Option<usize> {
        if !self.paste || self.clip.is_none() {
            return None;
        }
        self.selected.filter(|i| *i < self.planes.len()).or_else(|| (!self.planes.is_empty()).then_some(0))
    }

    /// The marquee the paste is clipped to: the selection, when it is on the paste's plane.
    fn paste_clip(&self, plane: usize) -> Option<[f64; 4]> {
        self.selection.filter(|selection| selection.plane == plane).map(|selection| selection.bounds)
    }

    /// Cuts the marquee's pixels (clears them within the plane).
    pub(crate) fn cut_selection(&mut self) -> bool {
        let Some(selection) = self.selection else { return false };
        if self.pixel_ops.len() >= MAX_PIXEL_OPS || selection.plane >= self.planes.len() {
            return false;
        }
        self.pixel_ops.push(PixelOp { plane: selection.plane, bounds: selection.bounds, by: None, copy: false });
        true
    }

    /// Moves (or copies) the marquee's pixels by `by` in plane coordinates, kept inside the
    /// plane, and carries the marquee along.
    pub(crate) fn move_selection(&mut self, by: [f64; 2], copy: bool) -> bool {
        let Some(selection) = self.selection else { return false };
        if self.pixel_ops.len() >= MAX_PIXEL_OPS || selection.plane >= self.planes.len() || !by.iter().all(|x| x.is_finite()) {
            return false;
        }
        let b = selection.bounds;
        let by = [by[0].clamp(-b[0], 1.0 - b[2]), by[1].clamp(-b[1], 1.0 - b[3])];
        if by[0].hypot(by[1]) < 1e-6 {
            return false;
        }
        self.pixel_ops.push(PixelOp { plane: selection.plane, bounds: b, by: Some(by), copy });
        self.selection = Some(VpSelection { plane: selection.plane, bounds: [b[0] + by[0], b[1] + by[1], b[2] + by[0], b[3] + by[1]] });
        true
    }

    /// Size of the pasted image in plane coordinates (the engine keeps its metric aspect).
    fn paste_extent(&self, lu: f64, lv: f64) -> Option<[f64; 2]> {
        let c = self.clip.as_ref()?;
        Some([self.paste_width, self.paste_width * lu / lv * c.height / c.width.max(1.0)])
    }

    /// The command's params: the planes, and the paste when there is one.
    pub fn params(&self) -> Value {
        let planes: Vec<Value> = self.planes.iter().map(|p| json!({"corners": p.corners})).collect();
        let mut p = json!({"planes": planes});
        if let Some(i) = self.paste_plane() {
            let mut item = json!({"plane": i, "at": self.paste_at, "width": self.paste_width});
            if let Some(bounds) = self.paste_clip(i) {
                item["clip"] = json!(bounds);
            }
            p["paste"] = json!([item]);
        }
        if !self.pixel_ops.is_empty() {
            p["pixels"] = json!(
                self.pixel_ops
                    .iter()
                    .map(|op| match op.by {
                        Some(by) => json!({"plane": op.plane, "bounds": op.bounds, "mode": if op.copy { "copy" } else { "move" }, "by": by}),
                        None => json!({"plane": op.plane, "bounds": op.bounds, "mode": "cut"}),
                    })
                    .collect::<Vec<_>>()
            );
        }
        if self.new_layer {
            p["newLayer"] = json!(true);
        }
        if !self.clones.is_empty() {
            p["clone"] = json!(
                self.clones
                    .iter()
                    .map(|stroke| json!({
                        "source": stroke.source,
                        "points": stroke.points,
                        "size": stroke.size,
                        "hardness": stroke.hardness,
                        "opacity": stroke.opacity,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        p
    }

    fn add_corner(&mut self, p: [f64; 2]) {
        if self.planes.len() >= MAX_PLANES {
            return;
        }
        self.pending.push(p);
        if let Ok(corners) = <[[f64; 2]; 4]>::try_from(self.pending.as_slice()) {
            self.pending.clear();
            self.planes.push(VpPlane { corners }.normalized());
            self.selected = Some(self.planes.len() - 1);
            // Photoshop hands over to Edit Plane once a plane is closed.
            self.tool = VpTool::EditPlane;
        }
    }

    fn edit(&self) -> VpEdit {
        (self.planes.clone(), self.paste_at, self.paste_width, self.clones.clone(), self.pixel_ops.clone())
    }

    fn settle(&mut self, busy: bool) {
        let now = self.edit();
        self.history.settle(&now, busy || self.drag.is_some());
    }

    pub(crate) fn step(&mut self, step: Step) {
        let mut now = self.edit();
        if self.history.step(&mut now, step) {
            (self.planes, self.paste_at, self.paste_width, self.clones, self.pixel_ops) = now;
            self.selection = self.selection.filter(|selection| selection.plane < self.planes.len());
            self.drag = None;
            self.selected = self.selected.filter(|i| *i < self.planes.len());
        }
    }

    fn delete_selected(&mut self) {
        if let Some(i) = self.selected.take().filter(|i| *i < self.planes.len()) {
            self.planes.remove(i);
            // Operations on the removed plane go with it; later planes shift down.
            self.pixel_ops.retain(|op| op.plane != i);
            for op in &mut self.pixel_ops {
                if op.plane > i {
                    op.plane -= 1;
                }
            }
            self.drag = None;
            self.selection = None;
            self.clone_source = None;
        }
    }

    /// Image positions of the edge nodes of plane `i`.
    fn edge_nodes(&self, i: usize) -> Option<[[f64; 2]; 4]> {
        let h = self.planes.get(i)?.homography()?;
        let at = |u: f64, v: f64| {
            let (x, y) = h.apply(u, v);
            [x, y]
        };
        Some([at(0.5, 0.0), at(1.0, 0.5), at(0.5, 1.0), at(0.0, 0.5)])
    }

    fn plane_coords(&self, plane: usize, p: [f64; 2]) -> Option<[f64; 2]> {
        let inv = self.planes.get(plane)?.homography()?.inverse()?;
        let (u, v) = inv.apply(p[0], p[1]);
        (u.is_finite() && v.is_finite()).then_some([u, v])
    }

    fn point_in_selection(&self, plane: usize, p: [f64; 2]) -> bool {
        let Some(selection) = self.selection else { return true };
        let Some([u, v]) = self.plane_coords(plane, p) else { return false };
        selection.plane == plane && (selection.bounds[0]..=selection.bounds[2]).contains(&u) && (selection.bounds[1]..=selection.bounds[3]).contains(&v)
    }

    fn clone_point_allowed(&self, plane: usize, p: [f64; 2]) -> bool {
        if !self.point_on_plane(plane, p) || !self.point_in_selection(plane, p) {
            return false;
        }
        let Some(selection) = self.selection.filter(|selection| selection.plane == plane) else { return true };
        let Some([u, v]) = self.plane_coords(plane, p) else { return false };
        let Some((h, lu, lv)) = self.frame(plane) else { return false };
        let Some(inv) = h.inverse() else { return false };
        // Keep the whole brush footprint inside the marquee; the engine currently exposes no
        // per-pixel mask for clone strokes, so preventing edge spill is the safe behavior.
        let (probe_u, probe_v) = inv.apply(p[0] + self.clone_size / 2.0, p[1]);
        let radius = ((probe_u - u) * lu).hypot((probe_v - v) * lv);
        let (du, dv) = (radius / lu, radius / lv);
        u >= selection.bounds[0] + du && u <= selection.bounds[2] - du && v >= selection.bounds[1] + dv && v <= selection.bounds[3] - dv
    }

    fn point_on_plane(&self, plane: usize, p: [f64; 2]) -> bool {
        self.plane_coords(plane, p).is_some_and(|[u, v]| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v))
    }

    fn tear_off_selected(&mut self) {
        if self.planes.len() >= MAX_PLANES {
            return;
        }
        let Some(from) = self.selected.filter(|i| *i < self.planes.len()) else { return };
        if self.planes[from].check(self.center()) == PlaneCheck::Invalid {
            return;
        }
        let Some(mut scene) = self.scene() else { return };
        if scene.tear_off(from, self.tear_edge, self.tear_angle, self.tear_depth).is_some()
            && let Some(plane) = scene.planes.last().cloned()
        {
            self.planes.push(plane);
            self.selected = Some(self.planes.len() - 1);
            self.tool = VpTool::EditPlane;
            self.settle(false);
        }
    }

    fn press(&mut self, p: [f64; 2], tol: f64, mods: egui::Modifiers) {
        if self.tool == VpTool::CreatePlane {
            self.add_corner(p);
            return;
        }
        if self.tool == VpTool::Marquee {
            let Some(plane) = self.scene().and_then(|scene| scene.plane_at(p)) else {
                self.selection = None;
                return;
            };
            let Some([u, v]) = self.plane_coords(plane, p) else { return };
            self.selected = Some(plane);
            if let Some(selection) = self.selection.filter(|selection| selection.plane == plane && self.point_in_selection(plane, p)) {
                self.drag = Some(Drag::MoveSel { plane, start: [u, v], bounds: selection.bounds, by: [0.0, 0.0], copy: mods.alt });
                return;
            }
            self.drag = Some(Drag::Marquee { plane, start: [u, v], current: [u, v] });
            return;
        }
        if self.tool == VpTool::CloneStamp {
            if mods.alt {
                let Some(plane) = self.scene().and_then(|scene| scene.plane_at(p)) else {
                    self.clone_source = None;
                    return;
                };
                self.selected = Some(plane);
                self.clone_source = Some(p);
                return;
            }
            let Some(plane) = self.selected.filter(|i| self.point_on_plane(*i, p)).or_else(|| self.scene().and_then(|scene| scene.plane_at(p))) else { return };
            self.selected = Some(plane);
            if self.clones.len() >= MAX_CLONE_STROKES || !self.clone_point_allowed(plane, p) {
                return;
            }
            let Some(source) = self.clone_source.filter(|source| self.point_on_plane(plane, *source)) else { return };
            self.drag = Some(Drag::Clone(CloneStroke {
                source,
                points: vec![p],
                size: self.clone_size.clamp(1.0, 2000.0),
                hardness: self.clone_hardness.clamp(0.0, 100.0),
                opacity: self.clone_opacity.clamp(0.0, 100.0),
            }));
            return;
        }
        let near = |c: [f64; 2]| (c[0] - p[0]).hypot(c[1] - p[1]) <= tol;
        // The selected plane's nodes win over the others'.
        let order: Vec<usize> = self.selected.into_iter().chain((0..self.planes.len()).rev()).filter(|i| *i < self.planes.len()).collect();
        for &i in &order {
            if let Some(ci) = self.planes[i].corners.iter().position(|c| near(*c)) {
                let c = self.planes[i].corners[ci];
                self.selected = Some(i);
                self.drag = Some(Drag::Corner { plane: i, corner: ci, offset: [c[0] - p[0], c[1] - p[1]] });
                return;
            }
            if let Some(e) = self.edge_nodes(i).and_then(|n| n.iter().position(|c| near(*c)))
                && let Some(h) = self.planes[i].homography()
                && let Some(inv) = h.inverse()
            {
                self.selected = Some(i);
                self.drag = Some(Drag::Edge { plane: i, edge: e, h, inv });
                return;
            }
        }
        if let Some(i) = self.paste_plane()
            && let Some((h, lu, lv)) = self.frame(i)
            && let Some(ext) = self.paste_extent(lu, lv)
            && let Some(inv) = h.inverse()
        {
            let (u, v) = inv.apply(p[0], p[1]);
            let (a, b) = (self.paste_at, [self.paste_at[0] + ext[0], self.paste_at[1] + ext[1]]);
            if (a[0]..=b[0]).contains(&u) && (a[1]..=b[1]).contains(&v) {
                self.drag = Some(Drag::Paste { offset: [a[0] - u, a[1] - v] });
                return;
            }
        }
        self.selected = self.scene().and_then(|sc| sc.plane_at(p));
    }

    fn drag_to(&mut self, p: [f64; 2]) {
        let clone_append = self.drag.as_ref().is_some_and(|drag| {
            let Drag::Clone(stroke) = drag else { return false };
            stroke.points.len() < MAX_CLONE_POINTS
                && self.clone_point_allowed(self.selected.unwrap_or(usize::MAX), p)
                && stroke.points.last().is_none_or(|last| (last[0] - p[0]).hypot(last[1] - p[1]) >= 1.0)
        });
        if clone_append && let Some(Drag::Clone(stroke)) = self.drag.as_mut() {
            stroke.points.push(p);
        }
        match &self.drag {
            Some(Drag::Corner { plane, corner, offset }) => {
                if let Some(c) = self.planes.get_mut(*plane).and_then(|pl| pl.corners.get_mut(*corner)) {
                    *c = [p[0] + offset[0], p[1] + offset[1]];
                }
            }
            Some(Drag::Edge { plane, edge, h, inv }) => {
                let (u, v) = inv.apply(p[0], p[1]);
                // The plane's (u, v) rectangle after the move.
                let (u0, v0, u1, v1) = match edge {
                    0 => (0.0, v.min(0.99), 1.0, 1.0),
                    1 => (0.0, 0.0, u.max(0.01), 1.0),
                    2 => (0.0, 0.0, 1.0, v.max(0.01)),
                    _ => (u.min(0.99), 0.0, 1.0, 1.0),
                };
                if let Some(q) = slid_quad(h, u0, v0, u1, v1)
                    && let Some(pl) = self.planes.get_mut(*plane)
                {
                    pl.corners = q;
                }
            }
            Some(Drag::Paste { offset }) => {
                let offset = *offset;
                if let Some(i) = self.paste_plane()
                    && let Some(inv) = self.planes.get(i).and_then(VpPlane::homography).and_then(|h| h.inverse())
                {
                    let (u, v) = inv.apply(p[0], p[1]);
                    let at = [(u + offset[0]).clamp(-1.0, 2.0), (v + offset[1]).clamp(-1.0, 2.0)];
                    if at.iter().all(|x| x.is_finite()) {
                        self.paste_at = at;
                    }
                }
            }
            Some(Drag::Marquee { plane, start, .. }) => {
                let plane = *plane;
                let start = *start;
                if let Some([u, v]) = self.plane_coords(plane, p) {
                    let (u, v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
                    self.drag = Some(Drag::Marquee { plane, start, current: [u, v] });
                }
            }
            Some(Drag::MoveSel { plane, start, bounds, copy, .. }) => {
                let (plane, start, bounds, copy) = (*plane, *start, *bounds, *copy);
                if let Some([u, v]) = self.plane_coords(plane, p) {
                    let by = [(u - start[0]).clamp(-bounds[0], 1.0 - bounds[2]), (v - start[1]).clamp(-bounds[1], 1.0 - bounds[3])];
                    self.drag = Some(Drag::MoveSel { plane, start, bounds, by, copy });
                }
            }
            Some(Drag::Clone(_)) => {}
            None => {}
        }
    }
}

/// Corners of the image of `[u0, u1] × [v0, v1]` under `h`, or `None` when part of it would lie
/// on or beyond the plane's horizon (where the edge can't follow the perspective).
fn slid_quad(h: &Homography, u0: f64, v0: f64, u1: f64, v1: f64) -> Option<[[f64; 2]; 4]> {
    let m = &h.0;
    let w = |u: f64, v: f64| m[6] * u + m[7] * v + m[8];
    let side = w(0.5, 0.5).signum();
    let uv = [[u0, v0], [u1, v0], [u1, v1], [u0, v1]];
    if uv.iter().any(|c| w(c[0], c[1]) * side <= 1e-9 * w(0.5, 0.5).abs()) {
        return None;
    }
    let q = uv.map(|c| {
        let (x, y) = h.apply(c[0], c[1]);
        [x, y]
    });
    (VpPlane { corners: q }.check([0.0, 0.0]) != PlaneCheck::Invalid).then_some(q)
}

/// Starts Vanishing Point on the active pixel layer.
pub fn begin(app: &mut TalosPhotoshopApp, ctx: &egui::Context) -> Result<(), String> {
    if app.ui.transform.is_some() {
        return Err("finish Free Transform first".into());
    }
    let st = app.session.active().ok_or("no document")?;
    let layer = st.active_layer.ok_or("no active layer")?;
    match st.doc.layer(layer).map(|l| &l.content) {
        Some(LayerContent::Raster(_)) => {}
        Some(other) => return Err(format!("Vanishing Point needs a pixel layer (active layer is {} {} layer)", other.article(), other.kind_name())),
        None => return Err("no active layer".into()),
    }
    let canvas = st.doc.bounds();
    let key = app.ui.alloc_id();
    let clip = app.session.clipboard.as_ref().and_then(|c| {
        let r = c.surface.content_bounds();
        (!r.is_empty()).then(|| Clip {
            texture: ctx.load_texture(format!("vp-paste-{key}"), crate::distort_ui::surface_image(&c.surface, r, 1024), egui::TextureOptions::LINEAR),
            width: f64::from(r.width()),
            height: f64::from(r.height()),
        })
    });
    app.distort.vanishing = Some(VpSession {
        layer,
        canvas,
        planes: Vec::new(),
        tool: VpTool::CreatePlane,
        pending: Vec::new(),
        selected: None,
        grid_size: 100.0,
        paste: clip.is_some(),
        paste_at: [0.25, 0.25],
        paste_width: 0.5,
        new_layer: false,
        clone_size: 40.0,
        clone_hardness: 50.0,
        clone_opacity: 100.0,
        tear_edge: Edge::Top,
        tear_angle: 90.0,
        tear_depth: 1.0,
        clone_source: None,
        selection: None,
        clones: Vec::new(),
        pixel_ops: Vec::new(),
        clip,
        drag: None,
        history: EditHistory::new(&(Vec::new(), [0.25, 0.25], 0.5, Vec::new(), Vec::new())),
    });
    app.ui.status = tl!("Vanishing Point: click four corners to create a plane").into();
    Ok(())
}

/// OK: runs `filter.vanishingPoint` with the planes, paste and clone strokes. An invalid plane
/// keeps the mode open; with no image operation the mode just closes.
pub fn commit(app: &mut TalosPhotoshopApp) -> Result<Value, String> {
    let Some(s) = app.distort.vanishing.as_ref() else { return Ok(Value::Null) };
    let center = s.center();
    if s.planes.iter().any(|p| p.check(center) == PlaneCheck::Invalid) {
        let msg = tl!("Fix the red plane first: its corners must form a convex quad");
        app.ui.status = msg.into();
        return Err(msg.into());
    }
    let params = s.params();
    app.distort.vanishing = None;
    if params.get("paste").is_none() && params.get("clone").is_none() && params.get("pixels").is_none() {
        return Ok(json!({"committed": false}));
    }
    app.run(VP, params).map(|r| json!({"committed": true, "result": r}))
}

/// Control channel: `filter.vanishingPoint {"ui": {...}}` while the mode is active.
pub fn control(app: &mut TalosPhotoshopApp, ui: &Value) -> Result<Value, String> {
    if ui.get("commit").and_then(Value::as_bool) == Some(true) {
        return commit(app);
    }
    if ui.get("cancel").and_then(Value::as_bool) == Some(true) {
        app.distort.vanishing = None;
        return Ok(json!({"cancelled": true}));
    }
    let s = app.distort.vanishing.as_mut().ok_or(tl!("Vanishing Point is not active"))?;
    if let Some(t) = ui.get("tool").and_then(Value::as_str) {
        s.tool = match t {
            "edit" | "editPlane" => VpTool::EditPlane,
            "create" | "createPlane" => VpTool::CreatePlane,
            "marquee" => VpTool::Marquee,
            "clone" | "cloneStamp" => VpTool::CloneStamp,
            other => return Err(format!("tool: edit|create|marquee|clone, not `{other}`")),
        };
        s.pending.clear();
        s.drag = None;
    }
    if let Some(p) = ui.get("planes") {
        let planes: Vec<VpPlane> = serde_json::from_value(p.clone()).map_err(|e| format!("bad planes: {e}"))?;
        if planes.len() > MAX_PLANES {
            return Err(format!("at most {MAX_PLANES} planes"));
        }
        s.planes = planes;
        // Operations and the marquee hold indices into the old list.
        s.pixel_ops.clear();
        s.selection = None;
        // A drag holds indices into the old list.
        s.drag = None;
        s.selected = (!s.planes.is_empty()).then(|| s.planes.len() - 1);
    }
    if let Some(i) = ui.get("select").and_then(Value::as_u64) {
        s.selected = usize::try_from(i).ok().filter(|i| *i < s.planes.len());
    }
    if let Some(g) = ui.get("gridSize").and_then(Value::as_f64).filter(|g| g.is_finite()) {
        s.grid_size = g.clamp(2.0, 2000.0);
    }
    if let Some(b) = ui.get("paste").and_then(Value::as_bool) {
        s.paste = b;
    }
    if let Some(at) = ui.get("pasteAt").and_then(|v| Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?])) {
        s.paste_at = at.map(|x| if x.is_finite() { x.clamp(-1.0, 2.0) } else { 0.25 });
    }
    if let Some(w) = ui.get("pasteWidth").and_then(Value::as_f64).filter(|w| w.is_finite()) {
        s.paste_width = w.clamp(0.01, 10.0);
    }
    if let Some(b) = ui.get("newLayer").and_then(Value::as_bool) {
        s.new_layer = b;
    }
    if let Some(source) = ui.get("cloneSource").and_then(|v| Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?])) {
        s.clone_source = source.iter().all(|x| x.is_finite()).then_some(source);
    }
    if let Some(m) = ui.get("marquee") {
        let plane = m
            .get("plane")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < s.planes.len())
            .ok_or("marquee: `plane` out of range")?;
        let b: Vec<f64> =
            m.get("bounds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect()).unwrap_or_default();
        let [x0, y0, x1, y1] = <[f64; 4]>::try_from(b).map_err(|_| "marquee: `bounds` [u0,v0,u1,v1]")?;
        let bounds = [x0.min(x1).clamp(0.0, 1.0), y0.min(y1).clamp(0.0, 1.0), x0.max(x1).clamp(0.0, 1.0), y0.max(y1).clamp(0.0, 1.0)];
        s.selection = ((bounds[2] - bounds[0]) > 1e-4 && (bounds[3] - bounds[1]) > 1e-4).then_some(VpSelection { plane, bounds });
        s.selected = Some(plane);
    }
    if ui.get("cutSelection").and_then(Value::as_bool) == Some(true) && !s.cut_selection() {
        return Err("cutSelection: needs a marquee and fewer than 32 pixel operations".into());
    }
    if let Some(m) = ui.get("moveSelection") {
        let by = m.get("by").and_then(|v| Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?])).ok_or("moveSelection: `by` [du,dv]")?;
        if !s.move_selection(by, m.get("copy").and_then(Value::as_bool).unwrap_or(false)) {
            return Err("moveSelection: needs a marquee, a non-zero offset and fewer than 32 pixel operations".into());
        }
    }
    if ui.get("clearSelection").and_then(Value::as_bool) == Some(true) {
        s.selection = None;
    }
    s.settle(false);
    Ok(s.describe())
}

pub fn pointer(app: &mut TalosPhotoshopApp, ev: ToolEvent, mods: egui::Modifiers) {
    let tol = crate::distort_ui::tolerance(app);
    let Some(s) = app.distort.vanishing.as_mut() else { return };
    let point = match ev {
        ToolEvent::Down { x, y, .. } | ToolEvent::Move { x, y, .. } | ToolEvent::Up { x, y } => [x, y],
    };
    if !point.iter().all(|v| v.is_finite() && v.abs() <= 1e9) {
        return;
    }
    match ev {
        ToolEvent::Down { x, y, .. } => s.press([x, y], tol, mods),
        ToolEvent::Move { x, y, .. } => s.drag_to([x, y]),
        ToolEvent::Up { x, y } => {
            s.drag_to([x, y]);
            match s.drag.take() {
                Some(Drag::Marquee { plane, start, current }) => {
                    let bounds = [start[0].min(current[0]), start[1].min(current[1]), start[0].max(current[0]), start[1].max(current[1])];
                    s.selection = ((bounds[2] - bounds[0]).abs() > 1e-4 && (bounds[3] - bounds[1]).abs() > 1e-4).then_some(VpSelection { plane, bounds });
                }
                Some(Drag::MoveSel { by, copy, .. }) => {
                    s.move_selection(by, copy);
                }
                Some(Drag::Clone(stroke)) if !stroke.points.is_empty() => s.clones.push(stroke),
                _ => {}
            }
        }
    }
    s.settle(false);
}

/// Keys while the mode is active (↩ and Esc are handled by `distort_ui::keys`).
pub fn keys(app: &mut TalosPhotoshopApp, ctx: &egui::Context) {
    use egui::{Key, Modifiers};
    if ctx.memory(|m| m.focused().is_some()) {
        return;
    }
    let Some(s) = app.distort.vanishing.as_mut() else { return };
    let key = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
    if key(Key::V) {
        s.tool = VpTool::EditPlane;
        s.pending.clear();
    } else if key(Key::C) {
        s.tool = VpTool::CreatePlane;
    } else if key(Key::M) {
        s.tool = VpTool::Marquee;
    } else if key(Key::S) {
        s.tool = VpTool::CloneStamp;
    } else if key(Key::Delete) || key(Key::Backspace) {
        if s.tool == VpTool::Marquee && s.selection.is_some() {
            s.cut_selection();
        } else {
            s.delete_selected();
        }
        s.settle(false);
    }
}

/// Esc: drops a half-clicked plane first, then leaves the mode.
pub fn escape(app: &mut TalosPhotoshopApp) {
    match app.distort.vanishing.as_mut() {
        Some(s) if !s.pending.is_empty() => s.pending.clear(),
        _ => app.distort.vanishing = None,
    }
}

pub fn draw(s: &VpSession, painter: &egui::Painter, xf: &ViewXform) {
    let scr = |p: [f64; 2]| xf.to_screen(p[0] as f32, p[1] as f32);
    let tokens = crate::theme::Tokens::get(painter.ctx());
    let center = s.center();
    // The paste first, under the grids.
    if let Some(i) = s.paste_plane()
        && s.planes.get(i).is_some_and(|p| p.check(center) != PlaneCheck::Invalid)
        && let (Some((h, lu, lv)), Some(c)) = (s.frame(i), s.clip.as_ref())
        && let Some(ext) = s.paste_extent(lu, lv)
    {
        draw_paste(painter, &scr, &h, s.paste_at, ext, &c.texture, s.paste_clip(i));
    }
    let draw_selection = |plane: usize, bounds: [f64; 4], colour: Color32| {
        if let Some(h) = s.planes.get(plane).and_then(VpPlane::homography) {
            let corners = [[bounds[0], bounds[1]], [bounds[2], bounds[1]], [bounds[2], bounds[3]], [bounds[0], bounds[3]]];
            let pts: Vec<Pos2> = corners
                .into_iter()
                .map(|[u, v]| {
                    let (x, y) = h.apply(u, v);
                    scr([x, y])
                })
                .collect();
            painter.add(egui::Shape::closed_line(pts, Stroke::new(1.25, colour)));
        }
    };
    for (i, p) in s.planes.iter().enumerate() {
        let check = p.check(center);
        let colour = match check {
            PlaneCheck::Valid => tokens.accent,
            PlaneCheck::Questionable => tokens.warning,
            PlaneCheck::Invalid => tokens.danger,
        };
        let selected = s.selected == Some(i);
        // An invalid plane has no perspective to grid: just its red outline, as in Photoshop.
        if check != PlaneCheck::Invalid
            && let Some((h, lu, lv)) = s.frame(i)
        {
            let thin = Stroke::new(0.75, colour.gamma_multiply(0.6));
            let at = |u: f64, v: f64| {
                let (x, y) = h.apply(u, v);
                scr([x, y])
            };
            for u in grid_steps(p, lu, lv, s.grid_size, true) {
                painter.line_segment([at(u, 0.0), at(u, 1.0)], thin);
            }
            for v in grid_steps(p, lu, lv, s.grid_size, false) {
                painter.line_segment([at(0.0, v), at(1.0, v)], thin);
            }
        }
        let pts: Vec<Pos2> = p.corners.iter().map(|c| scr(*c)).collect();
        painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(if selected { 2.0 } else { 1.25 }, colour)));
        if selected {
            let nodes = pts.into_iter().chain(s.edge_nodes(i).into_iter().flatten().map(scr));
            for c in nodes {
                let r = egui::Rect::from_center_size(c, egui::vec2(7.0, 7.0));
                painter.rect_filled(r, 0.0, Color32::WHITE);
                painter.rect_stroke(r, 0.0, Stroke::new(1.25, colour), egui::StrokeKind::Inside);
            }
        }
        if let Some(selection) = s.selection {
            draw_selection(selection.plane, selection.bounds, tokens.accent);
        }
        if let Some(Drag::Marquee { plane, start, current }) = &s.drag {
            draw_selection(*plane, [start[0].min(current[0]), start[1].min(current[1]), start[0].max(current[0]), start[1].max(current[1])], tokens.accent);
        }
        for stroke in s.clones.iter().chain(match &s.drag {
            Some(Drag::Clone(stroke)) => Some(stroke),
            _ => None,
        }) {
            let pts: Vec<Pos2> = stroke.points.iter().map(|point| scr(*point)).collect();
            if pts.len() > 1 {
                painter.add(egui::Shape::line(pts, Stroke::new(stroke.size.clamp(1.0, 12.0) as f32, tokens.accent.gamma_multiply(0.6))));
            }
        }
        if let Some(source) = s.clone_source {
            let c = scr(source);
            painter.circle_stroke(c, 6.0, Stroke::new(1.5, tokens.accent));
            painter.line_segment([c + egui::vec2(-8.0, 0.0), c + egui::vec2(8.0, 0.0)], Stroke::new(1.0, tokens.accent));
            painter.line_segment([c + egui::vec2(0.0, -8.0), c + egui::vec2(0.0, 8.0)], Stroke::new(1.0, tokens.accent));
        }
    }
    if let Some(Drag::MoveSel { plane, bounds, by, .. }) = &s.drag {
        draw_selection(*plane, [bounds[0] + by[0], bounds[1] + by[1], bounds[2] + by[0], bounds[3] + by[1]], tokens.accent);
    }
    // Create Plane: the corners so far and a rubber band to the pointer.
    if !s.pending.is_empty() {
        let mut pts: Vec<Pos2> = s.pending.iter().map(|c| scr(*c)).collect();
        if let Some(hover) = painter.ctx().pointer_hover_pos() {
            pts.push(hover);
        }
        painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.25, tokens.accent)));
        for c in pts.iter().take(s.pending.len()) {
            painter.rect_filled(egui::Rect::from_center_size(*c, egui::vec2(6.0, 6.0)), 0.0, tokens.accent);
        }
    }
}

/// Plane coordinates (0..1, exclusive) of the grid lines across `u` (or `v`) for cells of
/// `size` px at the plane's nearest edge, square in the plane's metric.
fn grid_steps(p: &VpPlane, lu: f64, lv: f64, size: f64, along_u: bool) -> Vec<f64> {
    let q = &p.corners;
    let d = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    // Image px per metric unit at the nearest (longest-looking) edge.
    let k = [d(q[0], q[1]) / lu, d(q[3], q[2]) / lu, d(q[0], q[3]) / lv, d(q[1], q[2]) / lv].into_iter().fold(0.0, f64::max);
    let cell = size.max(1.0) / k;
    let len = if along_u { lu } else { lv };
    if !cell.is_finite() || cell <= 0.0 || !len.is_finite() {
        return Vec::new();
    }
    let step = cell / len;
    (1..MAX_LINES).map(|j| j as f64 * step).take_while(|t| *t < 1.0 - 1e-9).collect()
}

/// The clipboard image on the plane: a mesh through the plane's homography, cells outside the
/// plane left out (the engine clips the paste to the plane).
fn draw_paste(
    painter: &egui::Painter,
    scr: &dyn Fn([f64; 2]) -> Pos2,
    h: &Homography,
    at: [f64; 2],
    ext: [f64; 2],
    tex: &TextureHandle,
    clip: Option<[f64; 4]>,
) {
    const N: usize = 24;
    let mut mesh = egui::Mesh::with_texture(tex.id());
    let tint = Color32::from_white_alpha(230);
    for j in 0..=N {
        for i in 0..=N {
            let (s, t) = (i as f64 / N as f64, j as f64 / N as f64);
            let (x, y) = h.apply(at[0] + s * ext[0], at[1] + t * ext[1]);
            mesh.vertices.push(egui::epaint::Vertex { pos: scr([x, y]), uv: pos2(s as f32, t as f32), color: tint });
        }
    }
    for j in 0..N {
        for i in 0..N {
            let (u, v) = (at[0] + (i as f64 + 0.5) / N as f64 * ext[0], at[1] + (j as f64 + 0.5) / N as f64 * ext[1]);
            if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) || clip.is_some_and(|b| u < b[0] || u > b[2] || v < b[1] || v > b[3]) {
                continue;
            }
            let a = (j * (N + 1) + i) as u32;
            mesh.add_triangle(a, a + 1, a + N as u32 + 2);
            mesh.add_triangle(a, a + N as u32 + 2, a + N as u32 + 1);
        }
    }
    painter.add(mesh);
}

pub fn options_bar(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui) {
    let Some(s) = app.distort.vanishing.as_mut() else { return };
    if crate::widgets::pill_tab(ui, tl!("Edit Plane"), s.tool == VpTool::EditPlane).on_hover_text("V").clicked() {
        s.tool = VpTool::EditPlane;
        s.pending.clear();
    }
    if crate::widgets::pill_tab(ui, tl!("Create Plane"), s.tool == VpTool::CreatePlane).on_hover_text("C").clicked() {
        s.tool = VpTool::CreatePlane;
    }
    if crate::widgets::pill_tab(ui, tl!("Marquee"), s.tool == VpTool::Marquee).on_hover_text("M").clicked() {
        s.tool = VpTool::Marquee;
    }
    if crate::widgets::pill_tab(ui, tl!("Clone Stamp"), s.tool == VpTool::CloneStamp).on_hover_text("S; Alt-click to sample").clicked() {
        s.tool = VpTool::CloneStamp;
    }
    if s.tool == VpTool::CloneStamp {
        ui.label(tl!("Size:"));
        let mut size = s.clone_size as f32;
        if crate::widgets::value_field(ui, &mut size, 1.0..=2000.0, "px", 52.0).changed() {
            s.clone_size = f64::from(size);
        }
        ui.label(tl!("Hardness:"));
        let mut hardness = s.clone_hardness as f32;
        if crate::widgets::value_field(ui, &mut hardness, 0.0..=100.0, "%", 52.0).changed() {
            s.clone_hardness = f64::from(hardness);
        }
        ui.label(tl!("Opacity:"));
        let mut opacity = s.clone_opacity as f32;
        if crate::widgets::value_field(ui, &mut opacity, 0.0..=100.0, "%", 52.0).changed() {
            s.clone_opacity = f64::from(opacity);
        }
    }
    if s.selection.is_some() && crate::widgets::secondary_button(ui, tl!("Deselect"), 68.0).clicked() {
        s.selection = None;
    }
    if s.selection.is_some()
        && crate::widgets::secondary_button(ui, tl!("Cut"), 52.0)
            .on_hover_text(tl!("Clear the marquee's pixels (Delete); drag inside it to move, Alt-drag to copy"))
            .clicked()
    {
        s.cut_selection();
    }
    crate::widgets::vline(ui, 22.0);
    ui.label(tl!("Grid Size:"));
    let mut g = s.grid_size as f32;
    if crate::widgets::value_field(ui, &mut g, 2.0..=2000.0, "px", 56.0).changed() {
        s.grid_size = f64::from(g);
    }
    if s.clip.is_some() {
        crate::widgets::vline(ui, 22.0);
        crate::widgets::checkbox(ui, &mut s.paste, tl!("Paste"));
        if s.paste {
            ui.label(tl!("Width:"));
            let mut w = (s.paste_width * 100.0) as f32;
            if crate::widgets::value_field(ui, &mut w, 1.0..=1000.0, "%", 56.0).changed() {
                s.paste_width = f64::from(w) / 100.0;
            }
        }
        crate::widgets::checkbox(ui, &mut s.new_layer, tl!("New Layer"));
    }
    crate::widgets::vline(ui, 22.0);
    egui::ComboBox::from_id_salt("vp-tear-edge")
        .selected_text(match s.tear_edge {
            Edge::Top => tl!("Top"),
            Edge::Right => tl!("Right"),
            Edge::Bottom => tl!("Bottom"),
            Edge::Left => tl!("Left"),
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.tear_edge, Edge::Top, tl!("Top"));
            ui.selectable_value(&mut s.tear_edge, Edge::Right, tl!("Right"));
            ui.selectable_value(&mut s.tear_edge, Edge::Bottom, tl!("Bottom"));
            ui.selectable_value(&mut s.tear_edge, Edge::Left, tl!("Left"));
        });
    ui.label(tl!("Angle:"));
    let mut angle = s.tear_angle as f32;
    if crate::widgets::value_field(ui, &mut angle, 1.0..=179.0, "°", 52.0).changed() {
        s.tear_angle = f64::from(angle);
    }
    ui.label(tl!("Depth:"));
    let mut depth = s.tear_depth as f32;
    if crate::widgets::value_field(ui, &mut depth, 0.05..=10.0, "×", 52.0).changed() {
        s.tear_depth = f64::from(depth);
    }
    if crate::widgets::secondary_button(ui, tl!("Tear Off"), 74.0).on_hover_text(tl!("Create a perspective plane from the selected plane edge")).clicked() {
        s.tear_off_selected();
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if crate::widgets::primary_button(ui, "✓", 32.0)
            .on_hover_text(crate::i18n::fmt(tl!("Apply Vanishing Point ({key})"), &[("key", &crate::shortcuts::pretty("Enter"))]))
            .clicked()
        {
            let _ = commit(app);
        } else if crate::widgets::secondary_button(ui, "⊘", 32.0).on_hover_text(tl!("Cancel (Esc)")).clicked() {
            app.distort.vanishing = None;
        }
    });
    if let Some(s) = app.distort.vanishing.as_mut() {
        s.settle(ui.input(|i| i.pointer.any_down()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with_layer() -> (egui::Context, TalosPhotoshopApp) {
        let ctx = egui::Context::default();
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 240, "height": 160, "depth": 16})).unwrap();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#4080c0"})).unwrap();
        app.sync_views();
        (ctx, app)
    }

    fn start_with_plane() -> (egui::Context, TalosPhotoshopApp) {
        let (ctx, mut app) = app_with_layer();
        crate::distort_ui::menu(&mut app, &ctx, VP, &json!({})).unwrap().unwrap();
        control(&mut app, &json!({"planes": [{"corners": [[20, 20], [220, 20], [220, 140], [20, 140]]}]})).unwrap();
        (ctx, app)
    }

    fn pointer(app: &mut TalosPhotoshopApp, ev: ToolEvent, mods: egui::Modifiers) {
        crate::distort_ui::pointer(app, ev, mods);
    }

    #[test]
    fn marquee_selects_a_plane_region_and_limits_clone_dab_centres() {
        let (_ctx, mut app) = start_with_plane();
        control(&mut app, &json!({"tool": "marquee"})).unwrap();
        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 120.0, y: 110.0 }, egui::Modifiers::NONE);
        let session = app.distort.vanishing.as_ref().unwrap();
        let selection = session.selection.unwrap();
        assert_eq!(selection.plane, 0);
        assert!((selection.bounds[0] - 0.2).abs() < 1e-9);
        assert!((selection.bounds[1] - 0.25).abs() < 1e-9);
        assert!((selection.bounds[2] - 0.5).abs() < 1e-9);
        assert!((selection.bounds[3] - 0.75).abs() < 1e-9);

        control(&mut app, &json!({"tool": "clone", "cloneSource": [50, 50]})).unwrap();
        pointer(&mut app, ToolEvent::Down { x: 150.0, y: 100.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 150.0, y: 100.0 }, egui::Modifiers::NONE);
        assert!(app.distort.vanishing.as_ref().unwrap().clones.is_empty(), "a marquee excludes clone dab centres outside its plane-space bounds");
        pointer(&mut app, ToolEvent::Down { x: 90.0, y: 80.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 90.0, y: 80.0 }, egui::Modifiers::NONE);
        assert_eq!(app.distort.vanishing.as_ref().unwrap().clones.len(), 1, "a brush footprint wholly inside the marquee is accepted");
        let session = app.distort.vanishing.as_mut().unwrap();
        session.step(Step::Undo);
        assert!(session.clones.is_empty());
        session.step(Step::Redo);
        assert_eq!(session.clones.len(), 1);
    }

    #[test]
    fn clone_stamp_alt_samples_and_commits_as_an_engine_clone_stroke() {
        let (ctx, mut app) = app_with_layer();
        app.session.execute("select.rect", json!({"x": 35, "y": 35, "width": 20, "height": 20})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#00ff00"})).unwrap();
        app.session.execute("select.deselect", json!({})).unwrap();
        crate::distort_ui::menu(&mut app, &ctx, VP, &json!({})).unwrap().unwrap();
        control(&mut app, &json!({"planes": [{"corners": [[20, 20], [220, 20], [220, 140], [20, 140]]}], "tool": "clone"})).unwrap();
        pointer(&mut app, ToolEvent::Down { x: 45.0, y: 45.0, pressure: 1.0 }, egui::Modifiers::ALT);
        pointer(&mut app, ToolEvent::Up { x: 45.0, y: 45.0 }, egui::Modifiers::ALT);
        assert_eq!(app.distort.vanishing.as_ref().unwrap().clone_source, Some([45.0, 45.0]));
        pointer(&mut app, ToolEvent::Down { x: 120.0, y: 100.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 120.0, y: 100.0 }, egui::Modifiers::NONE);
        let params = app.distort.vanishing.as_ref().unwrap().params();
        assert_eq!(params["clone"][0]["source"], json!([45.0, 45.0]));
        assert_eq!(params["clone"][0]["points"], json!([[120.0, 100.0]]));
        commit(&mut app).unwrap();
        let state = app.session.active().unwrap();
        let surface = state.doc.layer(state.active_layer.unwrap()).unwrap().surface().unwrap();
        assert!(surface.rgba(120, 100)[1] > 0.9, "clone stamp applies sampled source pixels through the existing engine command");
    }

    #[test]
    fn tear_off_creates_a_perpendicular_child_plane_from_the_chosen_edge() {
        let (_ctx, mut app) = start_with_plane();
        let s = app.distort.vanishing.as_mut().unwrap();
        s.tear_edge = Edge::Right;
        s.tear_off_selected();
        assert_eq!(s.planes.len(), 2);
        assert_eq!(s.selected, Some(1));
        assert_eq!(s.tool, VpTool::EditPlane);
        // The child shares the parent's right edge and has a usable perspective frame.
        let parent = s.planes[0].corners;
        let child = s.planes[1].corners;
        let shared = [[parent[1], parent[2]], [child[0], child[3]]];
        for (a, b) in [(&shared[0][0], &shared[1][0]), (&shared[0][1], &shared[1][1])] {
            assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6);
        }
        assert!(s.frame(1).is_some());
        assert_eq!(s.params()["planes"].as_array().unwrap().len(), 2);
        s.step(Step::Undo);
        assert_eq!(s.planes.len(), 1);
        s.step(Step::Redo);
        assert_eq!(s.planes.len(), 2);
    }

    #[test]
    fn four_clicks_make_a_plane_and_ok_pastes_in_one_step() {
        let (ctx, mut app) = app_with_layer();
        // Something to paste: a red square on the clipboard.
        app.session.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 20})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        app.session.execute("edit.copy", json!({})).unwrap();
        app.session.execute("select.deselect", json!({})).unwrap();
        crate::distort_ui::menu(&mut app, &ctx, VP, &json!({})).unwrap().unwrap();
        let click = |app: &mut TalosPhotoshopApp, x: f64, y: f64| {
            crate::distort_ui::pointer(app, ToolEvent::Down { x, y, pressure: 1.0 }, egui::Modifiers::NONE);
            crate::distort_ui::pointer(app, ToolEvent::Up { x, y }, egui::Modifiers::NONE);
        };
        // A floor receding to the top, clicked counter-clockwise from the bottom-left.
        for (x, y) in [(20.0, 150.0), (220.0, 150.0), (170.0, 60.0), (70.0, 60.0)] {
            click(&mut app, x, y);
        }
        let s = app.distort.vanishing.as_ref().unwrap();
        assert_eq!(s.planes.len(), 1);
        assert_eq!(s.planes[0].corners, [[70.0, 60.0], [170.0, 60.0], [220.0, 150.0], [20.0, 150.0]], "clockwise from the top-left");
        assert_eq!(s.tool, VpTool::EditPlane);
        assert_eq!(s.describe()["planes"][0]["check"], "valid");
        // Edit Plane: drag the top edge node up; the edge slides along the perspective.
        let top = s.edge_nodes(0).unwrap()[0];
        crate::distort_ui::pointer(&mut app, ToolEvent::Down { x: top[0], y: top[1], pressure: 1.0 }, egui::Modifiers::NONE);
        crate::distort_ui::pointer(&mut app, ToolEvent::Up { x: top[0], y: top[1] - 15.0 }, egui::Modifiers::NONE);
        let c = app.distort.vanishing.as_ref().unwrap().planes[0].corners;
        assert!(c[0][1] < 60.0 && c[1][1] < 60.0 && c[1][0] - c[0][0] < 100.0, "taller and narrower at the far edge: {c:?}");
        assert_eq!(c[2], [220.0, 150.0]);
        let before = app.session.active().unwrap().history.past_len();
        commit(&mut app).unwrap();
        assert!(app.distort.vanishing.is_none());
        assert_eq!(app.session.active().unwrap().history.past_len(), before + 1);
        // The paste landed on the plane: red at its middle, blue outside it.
        let st = app.session.active().unwrap();
        let l = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        let h = VpPlane { corners: c }.homography().unwrap();
        let (x, y) = h.apply(0.5, 0.35);
        assert!(l.rgba(x as i32, y as i32)[0] > 0.9, "{:?}", l.rgba(x as i32, y as i32));
        assert!(l.rgba(230, 20)[0] < 0.5, "outside the plane");
    }

    fn marquee_session() -> (egui::Context, TalosPhotoshopApp) {
        let (ctx, mut app) = app_with_layer();
        app.session.execute("edit.fill", json!({"color": "#000000"})).unwrap();
        app.session.execute("select.rect", json!({"x": 40, "y": 40, "width": 40, "height": 40})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        app.session.execute("select.deselect", json!({})).unwrap();
        crate::distort_ui::menu(&mut app, &ctx, VP, &json!({})).unwrap().unwrap();
        control(&mut app, &json!({"planes": [{"corners": [[20, 20], [220, 20], [220, 140], [20, 140]]}], "tool": "marquee"})).unwrap();
        pointer(&mut app, ToolEvent::Down { x: 30.0, y: 30.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 90.0, y: 90.0 }, egui::Modifiers::NONE);
        (ctx, app)
    }

    fn red_at(app: &TalosPhotoshopApp, x: i32, y: i32) -> f32 {
        let state = app.session.active().unwrap();
        state.doc.layer(state.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)[0]
    }

    #[test]
    fn dragging_inside_the_marquee_moves_pixels_with_undo_and_alt_copies() {
        let (_ctx, mut app) = marquee_session();
        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 60.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 110.0, y: 60.0 }, egui::Modifiers::NONE);
        let s = app.distort.vanishing.as_ref().unwrap();
        assert_eq!(s.pixel_ops.len(), 1);
        assert_eq!(s.params()["pixels"][0]["mode"], "move");
        assert!((s.selection.unwrap().bounds[0] - 0.3).abs() < 1e-6, "the marquee follows the pixels");
        commit(&mut app).unwrap();
        assert!(red_at(&app, 60, 60) < 0.1 && red_at(&app, 110, 60) > 0.9);

        let (_ctx, mut app) = marquee_session();
        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 60.0, pressure: 1.0 }, egui::Modifiers::ALT);
        pointer(&mut app, ToolEvent::Up { x: 110.0, y: 60.0 }, egui::Modifiers::ALT);
        assert_eq!(app.distort.vanishing.as_ref().unwrap().params()["pixels"][0]["mode"], "copy");
        commit(&mut app).unwrap();
        assert!(red_at(&app, 60, 60) > 0.9 && red_at(&app, 110, 60) > 0.9);
    }

    #[test]
    fn marquee_cut_undoes_and_the_move_stays_inside_the_plane() {
        let (_ctx, mut app) = marquee_session();
        let s = app.distort.vanishing.as_mut().unwrap();
        assert!(s.cut_selection());
        s.step(Step::Undo);
        assert!(s.pixel_ops.is_empty());
        s.step(Step::Redo);
        assert_eq!(s.pixel_ops.len(), 1);
        assert_eq!(s.params()["pixels"][0]["mode"], "cut");
        // Dragging far beyond the plane's edge clamps the offset.
        assert!(s.move_selection([5.0, 0.0], false));
        let b = s.selection.unwrap().bounds;
        assert!(b[2] <= 1.0 + 1e-9 && b[0] >= 0.0);
        assert!(!s.move_selection([f64::NAN, 0.0], false));
        for _ in 0..MAX_PIXEL_OPS {
            s.cut_selection();
        }
        assert_eq!(s.pixel_ops.len(), MAX_PIXEL_OPS);
        commit(&mut app).unwrap();
        assert!(red_at(&app, 60, 60) < 0.1);
    }

    #[test]
    fn pasted_image_is_clipped_to_the_marquee() {
        let (ctx, mut app) = app_with_layer();
        app.session.execute("edit.fill", json!({"color": "#000000"})).unwrap();
        app.session.execute("select.rect", json!({"x": 0, "y": 0, "width": 40, "height": 40})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        app.session.execute("edit.copy", json!({})).unwrap();
        app.session.execute("select.deselect", json!({})).unwrap();
        crate::distort_ui::menu(&mut app, &ctx, VP, &json!({})).unwrap().unwrap();
        control(
            &mut app,
            &json!({"planes": [{"corners": [[20, 20], [220, 20], [220, 140], [20, 140]]}], "tool": "marquee", "pasteAt": [0.1, 0.1], "pasteWidth": 0.5}),
        )
        .unwrap();
        // Marquee over the left part of the pasted image only (x in 20..70).
        control(&mut app, &json!({"marquee": {"plane": 0, "bounds": [0.0, 0.0, 0.25, 1.0]}})).unwrap();
        let params = app.distort.vanishing.as_ref().unwrap().params();
        assert_eq!(params["paste"][0]["clip"], json!([0.0, 0.0, 0.25, 1.0]));
        commit(&mut app).unwrap();
        assert!(red_at(&app, 50, 50) > 0.9, "inside the marquee");
        assert!(red_at(&app, 90, 50) < 0.1, "the paste stops at the marquee");
        assert!(control(&mut app, &json!({"marquee": {"plane": 0, "bounds": [0, 0, 1, 1]}})).is_err(), "mode closed after OK");
    }
}
