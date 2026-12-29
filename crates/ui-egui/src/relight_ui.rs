//! Interactive 3D Multi-Light Canvas Workspace for `filter.relightLayer` (Photoshop 2027 parity):
//!
//! - Supports 1–3 independent 3D lights (`Point`, `Directional`, `Spot`) with RGB colour, X/Y/Z
//!   position, intensity (`0..=200%`), azimuth/elevation aim, and falloff/cone softness.
//! - Direct canvas gizmos: click empty canvas to place a new light (up to 3), drag a light orb to
//!   move it across the 3D surface plane, drag its outer ring to adjust intensity, or drag the aim
//!   handle to steer Directional / Spot rays in real time.

use egui::{Align2, Color32, Pos2, Stroke, vec2};
use talos_photoshop_algo::{MAX_RELIGHT_LIGHTS, RelightLight3d, RelightLightKind};
use serde_json::{Map, Value, json};

use crate::TalosPhotoshopApp;
use crate::canvas::ViewXform;

pub const COMMAND: &str = "filter.relightLayer";

const DOT_R: f32 = 7.0;
const GRAB_R: f32 = 12.0;
const RING_R: f32 = 26.0;
const RING_BAND: f32 = 6.0;
const AIM_DIST: f32 = 42.0;

pub fn handles(command: &str) -> bool {
    command == COMMAND
}

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.get("__command").and_then(Value::as_str) == Some(COMMAND)
}

fn bounds_from_app(app: &TalosPhotoshopApp) -> Option<[f64; 4]> {
    let d = &app.session.active()?.doc;
    let c = d.bounds();
    let r = d
        .selection
        .as_ref()
        .map(|s| s.content_bounds().intersect(&c))
        .filter(|b| !b.is_empty())
        .unwrap_or(c);
    (!r.is_empty()).then_some([f64::from(r.x0), f64::from(r.y0), f64::from(r.x1), f64::from(r.y1)])
}

fn default_lights_vec() -> Vec<RelightLight3d> {
    vec![RelightLight3d::default()]
}

fn extra_light_template(idx: usize, x: f32, y: f32) -> RelightLight3d {
    match idx % 3 {
        1 => RelightLight3d {
            kind: RelightLightKind::Point,
            x,
            y,
            z: 0.45,
            azimuth: -135.0,
            elevation: 45.0,
            color: [0.38, 0.68, 1.0],
            intensity: 95.0,
            falloff: 50.0,
        },
        2 => RelightLight3d {
            kind: RelightLightKind::Spot,
            x,
            y,
            z: 0.55,
            azimuth: 90.0,
            elevation: 48.0,
            color: [1.0, 0.46, 0.72],
            intensity: 85.0,
            falloff: 45.0,
        },
        _ => RelightLight3d { x, y, ..RelightLight3d::default() },
    }
}

pub fn reset(fields: &mut Map<String, Value>) {
    fields.insert("ambient".into(), json!(35.0));
    fields.insert("depthStrength".into(), json!(55.0));
    fields.insert("softness".into(), json!(30.0));
    fields.insert("specular".into(), json!(25.0));
    set_lights(fields, &default_lights_vec());
    fields.insert("__selected".into(), json!(0));
}

pub fn init(app: &TalosPhotoshopApp, fields: &mut Map<String, Value>) {
    if let Some(b) = bounds_from_app(app) {
        fields.insert("__bounds".into(), json!(b));
    }
    if lights(fields).is_empty() {
        reset(fields);
    } else if selected(fields).is_none() {
        fields.insert("__selected".into(), json!(0));
    }
    for (k, d) in [("ambient", 35.0), ("depthStrength", 55.0), ("softness", 30.0), ("specular", 25.0)] {
        if !fields.get(k).and_then(Value::as_f64).is_some_and(f64::is_finite) {
            fields.insert(k.into(), json!(d));
        }
    }
}

pub fn first_place(fields: &Map<String, Value>, ctx: &egui::Context) -> Option<egui::Vec2> {
    if !owns(fields) {
        return None;
    }
    let rect = ctx.content_rect();
    Some(vec2((rect.width() - 340.0).max(16.0), 84.0))
}

pub fn lights(fields: &Map<String, Value>) -> Vec<RelightLight3d> {
    let Some(arr) = fields.get("lights").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(MAX_RELIGHT_LIGHTS)
        .filter_map(|v| serde_json::from_value::<RelightLight3d>(v.clone()).ok())
        .collect()
}

fn set_lights(fields: &mut Map<String, Value>, list: &[RelightLight3d]) {
    let capped: Vec<Value> = list
        .iter()
        .take(MAX_RELIGHT_LIGHTS)
        .filter_map(|l| serde_json::to_value(l).ok())
        .collect();
    fields.insert("lights".into(), Value::Array(capped));
}

pub fn selected(fields: &Map<String, Value>) -> Option<usize> {
    let n = lights(fields).len();
    if n == 0 {
        return None;
    }
    Some(
        fields
            .get("__selected")
            .and_then(Value::as_u64)
            .map_or(0, |i| (i as usize).min(n - 1)),
    )
}

fn bounds(fields: &Map<String, Value>) -> Option<[f64; 4]> {
    let b = fields.get("__bounds")?.as_array()?;
    let at = |i: usize| b.get(i).and_then(Value::as_f64).filter(|v| v.is_finite());
    let r = [at(0)?, at(1)?, at(2)?, at(3)?];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

fn to_doc(b: [f64; 4], l: &RelightLight3d) -> [f64; 2] {
    [b[0] + f64::from(l.x) * (b[2] - b[0]), b[1] + f64::from(l.y) * (b[3] - b[1])]
}

fn from_doc(b: [f64; 4], d: [f64; 2]) -> (f32, f32) {
    let x = ((d[0] - b[0]) / (b[2] - b[0]).max(1.0)).clamp(-0.5, 1.5) as f32;
    let y = ((d[1] - b[1]) / (b[3] - b[1]).max(1.0)).clamp(-0.5, 1.5) as f32;
    (x, y)
}

fn aim_screen_pos(center: Pos2, l: &RelightLight3d) -> Pos2 {
    let (sa, ca) = l.azimuth.to_radians().sin_cos();
    center + vec2(ca, -sa) * AIM_DIST
}

fn light_color32(l: &RelightLight3d) -> Color32 {
    let to_u8 = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(to_u8(l.color[0]), to_u8(l.color[1]), to_u8(l.color[2]))
}

fn field_f32(fields: &Map<String, Value>, key: &str, def: f32, min: f32, max: f32) -> f32 {
    fields
        .get(key)
        .and_then(Value::as_f64)
        .map_or(def, |v| v as f32)
        .clamp(min, max)
}

pub fn body(ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let mut list = lights(f);
    if list.is_empty() {
        list = default_lights_vec();
        set_lights(f, &list);
    }
    let mut sel = selected(f).unwrap_or(0).min(list.len() - 1);

    ui.set_min_width(290.0);
    // Light Source Selector Bar (1..=3 Lights)
    ui.horizontal(|ui| {
        for (i, l) in list.iter().enumerate() {
            let active = i == sel;
            let swatch = light_color32(l);
            let txt = format!("Light {}", i + 1);
            let btn = ui.add(
                egui::Button::new(egui::RichText::new(txt).strong().color(if active { Color32::WHITE } else { swatch }))
                    .selected(active),
            );
            if btn.clicked() {
                sel = i;
                f.insert("__selected".into(), json!(sel));
            }
        }
        if list.len() < MAX_RELIGHT_LIGHTS && ui.button(tl!("+ Add")).on_hover_text(tl!("Add 3D light source (max 3)")).clicked() {
            let idx = list.len();
            let (dx, dy) = if idx == 1 { (0.78, 0.28) } else { (0.50, 0.80) };
            list.push(extra_light_template(idx, dx, dy));
            sel = list.len() - 1;
            set_lights(f, &list);
            f.insert("__selected".into(), json!(sel));
        }
        if list.len() > 1 && ui.button(tl!("Remove")).clicked() {
            list.remove(sel);
            sel = sel.min(list.len() - 1);
            set_lights(f, &list);
            f.insert("__selected".into(), json!(sel));
        }
    });

    ui.add_space(6.0);
    if let Some(cur) = list.get_mut(sel) {
        let mut changed = false;

        ui.horizontal(|ui| {
            ui.label(tl!("Type:"));
            for (kind, lbl) in [
                (RelightLightKind::Point, "Point"),
                (RelightLightKind::Directional, "Directional"),
                (RelightLightKind::Spot, "Spot"),
            ] {
                if ui.selectable_label(cur.kind == kind, lbl).clicked() && cur.kind != kind {
                    cur.kind = kind;
                    changed = true;
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label(tl!("Color:"));
            let mut rgb = cur.color;
            if egui::color_picker::color_edit_button_rgb(ui, &mut rgb).changed() {
                cur.color = rgb;
                changed = true;
            }
            for (label, c) in [
                ("Sun", [1.0, 0.92, 0.78]),
                ("White", [1.0, 1.0, 1.0]),
                ("Cool", [0.40, 0.70, 1.0]),
                ("Neon", [1.0, 0.38, 0.78]),
                ("Amber", [1.0, 0.62, 0.28]),
            ] {
                let sw = Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
                let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::click());
                ui.painter().rect_filled(r, 3.0, sw);
                if resp.on_hover_text(label).clicked() {
                    cur.color = c;
                    changed = true;
                }
            }
        });

        changed |= crate::widgets::slider_row(ui, tl!("Intensity"), &mut cur.intensity, 0.0..=200.0, "%", None).changed();
        if cur.kind != RelightLightKind::Directional {
            changed |= crate::widgets::slider_row(ui, tl!("Height (Z)"), &mut cur.z, 0.05..=2.5, "", None).changed();
            changed |= crate::widgets::slider_row(ui, tl!("Falloff"), &mut cur.falloff, 0.0..=100.0, "%", None).changed();
        }
        if cur.kind != RelightLightKind::Point {
            changed |= crate::widgets::slider_row(ui, tl!("Azimuth"), &mut cur.azimuth, -180.0..=180.0, "°", None).changed();
            changed |= crate::widgets::slider_row(ui, tl!("Elevation"), &mut cur.elevation, 0.0..=90.0, "°", None).changed();
        }

        if changed {
            set_lights(f, &list);
        }
    }

    ui.separator();
    let mut depth_strength = field_f32(f, "depthStrength", 55.0, 0.0, 100.0);
    let mut ambient = field_f32(f, "ambient", 35.0, 0.0, 100.0);
    let mut softness = field_f32(f, "softness", 30.0, 1.0, 100.0);
    let mut specular = field_f32(f, "specular", 25.0, 0.0, 100.0);

    if crate::widgets::slider_row(ui, tl!("3D Depth"), &mut depth_strength, 0.0..=100.0, "%", None).changed() {
        f.insert("depthStrength".into(), json!(depth_strength));
    }
    if crate::widgets::slider_row(ui, tl!("Ambient"), &mut ambient, 0.0..=100.0, "%", None).changed() {
        f.insert("ambient".into(), json!(ambient));
    }
    if crate::widgets::slider_row(ui, tl!("Softness"), &mut softness, 1.0..=100.0, "%", None).changed() {
        f.insert("softness".into(), json!(softness));
    }
    if crate::widgets::slider_row(ui, tl!("Specular"), &mut specular, 0.0..=100.0, "%", None).changed() {
        f.insert("specular".into(), json!(specular));
    }

    let typing = ui.ctx().memory(|m| m.focused().is_some());
    if !typing
        && list.len() > 1
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete) || i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace))
    {
        list.remove(sel);
        sel = sel.min(list.len() - 1);
        set_lights(f, &list);
        f.insert("__selected".into(), json!(sel));
        ui.ctx().request_repaint();
    }

    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(tl!("Drag light orbs on canvas to reposition; drag outer ring for intensity; click canvas to add (max 3)."))
            .size(11.0)
            .color(crate::theme::Tokens::get(ui.ctx()).text_dim),
    );
    if let Some(mut preview) = f.get("__preview").and_then(Value::as_bool) {
        ui.add_space(4.0);
        crate::widgets::checkbox(ui, &mut preview, tl!("Preview"));
        f.insert("__preview".into(), json!(preview));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Orb(usize),
    Ring(usize),
    Aim(usize),
    New,
}

fn grab(fields: &Map<String, Value>, xf: &ViewXform, at: Pos2) -> Grab {
    let Some(b) = bounds(fields) else {
        return Grab::New;
    };
    let list = lights(fields);
    let sel = selected(fields);
    let screen = |d: [f64; 2]| xf.to_screen(d[0] as f32, d[1] as f32);

    if let Some(i) = sel
        && let Some(l) = list.get(i)
    {
        let c = screen(to_doc(b, l));
        if l.kind != RelightLightKind::Point && aim_screen_pos(c, l).distance(at) <= GRAB_R {
            return Grab::Aim(i);
        }
        if (c.distance(at) - RING_R).abs() <= RING_BAND {
            return Grab::Ring(i);
        }
    }

    list.iter()
        .enumerate()
        .map(|(i, l)| (i, screen(to_doc(b, l)).distance(at)))
        .filter(|(_, d)| *d <= GRAB_R)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(Grab::New, |(i, _)| Grab::Orb(i))
}

/// Handles pointer interactions on the canvas while Relight Layer 3D is open.
pub fn canvas(app: &mut TalosPhotoshopApp, ctx: &egui::Context, xf: &ViewXform, over: Pos2, press: Option<Pos2>) -> bool {
    let Some(d) = app.ui.dialogs.last_mut().filter(|d| owns(&d.fields)) else {
        return false;
    };
    let f = &mut d.fields;
    let Some(b) = bounds(f) else {
        return false;
    };
    let (start, down) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    let mut list = lights(f);

    ctx.set_cursor_icon(match grab(f, xf, over) {
        Grab::Ring(_) | Grab::Aim(_) => egui::CursorIcon::Alias,
        Grab::Orb(_) => egui::CursorIcon::Grab,
        Grab::New if list.len() < MAX_RELIGHT_LIGHTS => egui::CursorIcon::Crosshair,
        Grab::New => egui::CursorIcon::Default,
    });

    if !down && press.is_none() {
        f.remove("__drag");
        return true;
    }
    let Some(at) = press else {
        return true;
    };
    let doc = xf.to_doc(at);

    if start {
        let drag = match grab(f, xf, at) {
            Grab::Orb(i) => {
                f.insert("__selected".into(), json!(i));
                let c = list.get(i).map(|l| to_doc(b, l)).unwrap_or(doc);
                json!({"orb": i, "dx": c[0] - doc[0], "dy": c[1] - doc[1]})
            }
            Grab::Ring(i) => {
                let c = list.get(i).map(|l| to_doc(b, l)).unwrap_or(doc);
                json!({"ring": i, "angle": (doc[1] - c[1]).atan2(doc[0] - c[0])})
            }
            Grab::Aim(i) => json!({"aim": i}),
            Grab::New if list.len() < MAX_RELIGHT_LIGHTS && (b[0]..=b[2]).contains(&doc[0]) && (b[1]..=b[3]).contains(&doc[1]) => {
                let (x, y) = from_doc(b, doc);
                let idx = list.len();
                list.push(extra_light_template(idx, x, y));
                set_lights(f, &list);
                f.insert("__selected".into(), json!(idx));
                json!({"orb": idx, "dx": 0.0, "dy": 0.0})
            }
            Grab::New => return true,
        };
        f.insert("__drag".into(), drag);
        ctx.request_repaint();
        return true;
    }

    let Some(drag) = f.get("__drag").cloned() else {
        return true;
    };
    let index = |k: &str| drag.get(k).and_then(Value::as_u64).map(|i| i as usize);
    if let Some(i) = index("orb")
        && let Some(l) = list.get_mut(i)
    {
        let dx = drag.get("dx").and_then(Value::as_f64).unwrap_or(0.0);
        let dy = drag.get("dy").and_then(Value::as_f64).unwrap_or(0.0);
        (l.x, l.y) = from_doc(b, [doc[0] + dx, doc[1] + dy]);
        set_lights(f, &list);
    } else if let Some(i) = index("ring")
        && let Some(l) = list.get_mut(i)
    {
        let c = to_doc(b, l);
        let a = (doc[1] - c[1]).atan2(doc[0] - c[0]);
        let last = drag.get("angle").and_then(Value::as_f64).unwrap_or(a);
        let turn = (a - last + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
        l.intensity = (l.intensity + (turn / std::f64::consts::TAU * 200.0) as f32).clamp(0.0, 200.0);
        f.insert("__drag".into(), json!({"ring": i, "angle": a}));
        set_lights(f, &list);
    } else if let Some(i) = index("aim")
        && let Some(l) = list.get_mut(i)
    {
        let c = to_doc(b, l);
        let (dx, dy) = (doc[0] - c[0], doc[1] - c[1]);
        if dx.hypot(dy) > 1e-4 {
            l.azimuth = (-dy).atan2(dx).to_degrees() as f32;
            set_lights(f, &list);
        }
    }
    ctx.request_repaint();
    true
}

/// Paints the interactive 1–3 colored 3D light gizmos over the canvas viewport.
pub fn draw(app: &TalosPhotoshopApp, painter: &egui::Painter, xf: &ViewXform) {
    let Some(d) = app.ui.dialogs.last().filter(|d| owns(&d.fields)) else {
        return;
    };
    let Some(b) = bounds(&d.fields) else {
        return;
    };
    let list = lights(&d.fields);
    let sel = selected(&d.fields);
    let screen = |p: [f64; 2]| xf.to_screen(p[0] as f32, p[1] as f32);

    for (i, l) in list.iter().enumerate() {
        let c = screen(to_doc(b, l));
        let col = light_color32(l);
        let is_sel = sel == Some(i);

        if is_sel {
            // Intensity dial ring + arc (0..=200%)
            painter.circle_stroke(c, RING_R, Stroke::new(3.0, Color32::from_black_alpha(145)));
            painter.circle_stroke(c, RING_R, Stroke::new(1.0, Color32::from_white_alpha(150)));
            let frac = (l.intensity / 200.0).clamp(0.0, 1.0);
            if frac > 0.0 {
                let steps = (frac * 48.0).ceil().max(2.0) as usize;
                let arc: Vec<Pos2> = (0..=steps)
                    .map(|n| {
                        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * frac * n as f32 / steps as f32;
                        c + vec2(a.cos(), a.sin()) * RING_R
                    })
                    .collect();
                painter.add(egui::Shape::line(arc.clone(), Stroke::new(4.0, Color32::from_black_alpha(160))));
                painter.add(egui::Shape::line(arc, Stroke::new(2.2, col)));
            }

            if l.kind != RelightLightKind::Point {
                let aim = aim_screen_pos(c, l);
                painter.line_segment([c, aim], Stroke::new(2.5, Color32::from_black_alpha(150)));
                painter.line_segment([c, aim], Stroke::new(1.5, col));
                painter.circle(aim, 4.5, col, Stroke::new(1.2, Color32::WHITE));
            }
        }

        let dark_halo = Stroke::new(2.5, Color32::from_black_alpha(175));
        let light_rim = Stroke::new(1.5, if is_sel { Color32::WHITE } else { Color32::from_white_alpha(200) });
        painter.circle_stroke(c, DOT_R + 1.0, dark_halo);
        painter.circle(c, DOT_R, col, light_rim);
        painter.text(
            c,
            Align2::CENTER_CENTER,
            format!("{}", i + 1),
            egui::FontId::proportional(9.5),
            Color32::BLACK,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    #[test]
    fn relight_ui_initializes_adds_up_to_three_lights_and_renders_gizmos() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), Services::default());
        app.run("file.new", json!({"width": 120, "height": 80, "background": "white"})).unwrap();

        let id = crate::filter_dialog::open(&mut app, COMMAND).expect("relightLayer dialog opened");
        let dialog = app.ui.dialogs.iter().find(|d| d.id == id).unwrap().clone();
        assert!(owns(&dialog.fields));
        assert_eq!(lights(&dialog.fields).len(), 1);
        assert_eq!(selected(&dialog.fields), Some(0));

        // Adding up to MAX_RELIGHT_LIGHTS keeps bounds and validates cleanly in engine
        let mut fields = dialog.fields;
        let mut lvec = lights(&fields);
        lvec.push(extra_light_template(1, 0.78, 0.25));
        lvec.push(extra_light_template(2, 0.5, 0.8));
        set_lights(&mut fields, &lvec);
        assert_eq!(lights(&fields).len(), 3);

        // Verify dialog UI body renders without panic
        let mut ui_fields = fields.clone();
        let mut harness = egui_kittest::Harness::builder().with_size(vec2(320.0, 500.0)).build_ui(|ui| {
            body(ui, &mut ui_fields);
        });
        harness.run_steps(2);

        let payload = Value::Object(
            fields
                .into_iter()
                .filter(|(k, _)| !k.starts_with("__"))
                .collect(),
        );
        app.run(COMMAND, payload).unwrap();
    }
}
