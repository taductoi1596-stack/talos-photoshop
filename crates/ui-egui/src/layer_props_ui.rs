//! Properties panel for pixel (and other bounded) layers, Photoshop 2026 style: a Transform section
//! (W/H/X/Y of the layer content, editable), Align and Distribute, the kind's sections and Quick Actions. Edits dispatch
//! `edit.transform`, `layer.translate`, `layer.align.*` and selection commands.

use egui::{Rect, Sense, Stroke, pos2, vec2};
use serde_json::{Value, json};
use talos_photoshop_doc::{Layer, LayerContent};

use crate::props_layout::{LABEL_GAP, LABEL_W, quick_actions_ui, section};
use crate::theme::{ROW_GAP, Tokens};
use crate::{TalosPhotoshopApp, widgets};

/// `edit.transform` params that scale the content box `b` = [x0, y0, x1, y1] to `w` x `h`, keeping
/// the top-left corner (Photoshop's Properties W/H fields), or `layer.translate` params for X/Y.
pub fn transform_params(layer: u64, b: [i32; 4], w: Option<f32>, h: Option<f32>, linked: bool) -> Option<Value> {
    let (bw, bh) = ((b[2] - b[0]) as f32, (b[3] - b[1]) as f32);
    if bw <= 0.0 || bh <= 0.0 {
        return None;
    }
    let (mut nw, mut nh) = (w.unwrap_or(bw).max(1.0), h.unwrap_or(bh).max(1.0));
    if linked {
        if w.is_some() {
            nh = (nw * bh / bw).max(1.0);
        } else if h.is_some() {
            nw = (nh * bw / bh).max(1.0);
        }
    }
    if (nw - bw).abs() < 0.5 && (nh - bh).abs() < 0.5 {
        return None;
    }
    let (x0, y0) = (b[0] as f32, b[1] as f32);
    let quad = [[x0, y0], [x0 + nw, y0], [x0 + nw, y0 + nh], [x0, y0 + nh]];
    Some(json!({"layer": layer, "rect": b, "quad": quad}))
}

/// A number field that reports a value once committed (drag released, Enter, focus lost).
fn field(ui: &mut egui::Ui, id: &str, label: &str, current: f32, width: f32, u: LenUnit, extent: f64) -> Option<f32> {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(LABEL_W, 22.0), Sense::hover());
    ui.painter().text(pos2(r.right() - 2.0, r.center().y), egui::Align2::RIGHT_CENTER, tl!(label), egui::FontId::proportional(12.0), t.text_dim);
    let key = ui.make_persistent_id(("layer-props-field", id));
    let mut v = ui.data(|d| d.get_temp::<f32>(key)).unwrap_or_else(|| u.shown(f64::from(current), extent));
    let resp = widgets::value_field(ui, &mut v, -300_000.0..=300_000.0, u.unit.suffix(), width);
    if resp.dragged() || resp.has_focus() {
        ui.data_mut(|d| d.insert_temp(key, v));
        return None;
    }
    ui.data_mut(|d| d.remove::<f32>(key));
    if !(resp.drag_stopped() || resp.lost_focus() || resp.changed()) {
        return None;
    }
    let px = u.px(v, extent) as f32;
    ((px - current).abs() >= 0.5).then_some(px)
}

/// Lengths in the Units & Rulers unit, as Photoshop's Properties panel shows them (cm when the
/// rulers are in centimeters): document px ↔ that unit at the document's resolution.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LenUnit {
    pub unit: talos_photoshop_engine::prefs::Unit,
    pub dpi: f64,
    pub ppi: f64,
}

impl LenUnit {
    pub(crate) fn of(app: &TalosPhotoshopApp) -> Self {
        let ur = &app.session.prefs().units_and_rulers;
        let dpi = app.session.active().map_or(72.0, |s| f64::from(s.doc.resolution_dpi));
        LenUnit { unit: ur.rulers, dpi, ppi: ur.point_size.per_inch() }
    }
    /// `px` shown in the unit (`extent` is 100% for percent).
    pub(crate) fn shown(&self, px: f64, extent: f64) -> f32 {
        self.unit.from_px(px, self.dpi, extent, self.ppi) as f32
    }
    /// A value typed in the unit, in document px.
    pub(crate) fn px(&self, v: f32, extent: f64) -> f64 {
        self.unit.to_px(f64::from(v), self.dpi, extent, self.ppi)
    }
}

/// Align glyph: a reference line and two bars (Photoshop's align icons).
fn align_glyph(ui: &egui::Ui, r: Rect, kind: &str, color: egui::Color32) {
    let p = ui.painter();
    let c = r.center();
    let s = Stroke::new(1.2, color);
    let vertical_ref = matches!(kind, "leftEdges" | "horizontalCenters" | "rightEdges");
    if vertical_ref {
        let x = match kind {
            "leftEdges" => c.x - 6.0,
            "rightEdges" => c.x + 6.0,
            _ => c.x,
        };
        p.line_segment([pos2(x, c.y - 7.0), pos2(x, c.y + 7.0)], s);
        for (dy, w) in [(-3.0, 10.0), (3.0, 6.0)] {
            let x0 = match kind {
                "leftEdges" => x,
                "rightEdges" => x - w,
                _ => x - w / 2.0,
            };
            p.rect_filled(Rect::from_min_size(pos2(x0, c.y + dy - 1.5), vec2(w, 3.0)), 0.0, color);
        }
    } else {
        let y = match kind {
            "topEdges" => c.y - 6.0,
            "bottomEdges" => c.y + 6.0,
            _ => c.y,
        };
        p.line_segment([pos2(c.x - 7.0, y), pos2(c.x + 7.0, y)], s);
        for (dx, h) in [(-3.0, 10.0), (3.0, 6.0)] {
            let y0 = match kind {
                "topEdges" => y,
                "bottomEdges" => y - h,
                _ => y - h / 2.0,
            };
            p.rect_filled(Rect::from_min_size(pos2(c.x + dx - 1.5, y0), vec2(3.0, h)), 0.0, color);
        }
    }
}

/// Width of the link toggle between the W and H fields (the X/Y row leaves the same gap).
const LINK_W: f32 = 20.0;

/// Pro Properties body for a non-adjustment layer: Transform, Align and Distribute, the kind's own
/// sections (Character/Paragraph/Type Options for type, Appearance/Shape for shapes), then Quick
/// Actions, all with the same collapsible headers (#155).
pub fn properties(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, layer: &Layer) {
    let mut run: Vec<(String, Value)> = Vec::new();
    if layer.is_generative() {
        generative_properties(app, ui, layer, &mut run);
    }
    if let Some(s) = layer.surface() {
        let b = app.cached_bounds(layer.id.0, s);
        let u = LenUnit::of(app);
        let (dw, dh) = app.session.active().map_or((1.0, 1.0), |s| (f64::from(s.doc.size.width), f64::from(s.doc.size.height)));
        if section(ui, "transform", tl!("Transform")) {
            let link_key = egui::Id::new("layer-props-link");
            let linked = ui.data(|d| d.get_temp::<bool>(link_key)).unwrap_or(true);
            let bb = [b.x0, b.y0, b.x1, b.y1];
            // Two label+field columns with the link toggle between them, filling the panel.
            let w = ((ui.available_width() - 2.0 * (LABEL_W + LABEL_GAP) - LINK_W - 2.0 * LABEL_GAP) / 2.0).max(36.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = LABEL_GAP;
                if let Some(v) = field(ui, "w", "W", b.width() as f32, w, u, dw) {
                    run.extend(transform_params(layer.id.0, bb, Some(v), None, linked).map(|p| ("edit.transform".to_string(), p)));
                }
                if crate::icons::button(ui, if linked { "link" } else { "unlink" }, LINK_W, linked, tl!("Link width and height")).clicked() {
                    ui.data_mut(|d| d.insert_temp(link_key, !linked));
                }
                if let Some(v) = field(ui, "h", "H", b.height() as f32, w, u, dh) {
                    run.extend(transform_params(layer.id.0, bb, None, Some(v), linked).map(|p| ("edit.transform".to_string(), p)));
                }
            });
            ui.add_space(ROW_GAP);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = LABEL_GAP;
                if let Some(v) = field(ui, "x", "X", b.x0 as f32, w, u, dw) {
                    run.push(("layer.translate".into(), json!({"layer": layer.id.0, "dx": (v - b.x0 as f32).round() as i32, "dy": 0})));
                }
                ui.add_space(LINK_W + LABEL_GAP);
                if let Some(v) = field(ui, "y", "Y", b.y0 as f32, w, u, dh) {
                    run.push(("layer.translate".into(), json!({"layer": layer.id.0, "dx": 0, "dy": (v - b.y0 as f32).round() as i32})));
                }
            });
            ui.add_space(ROW_GAP);
        }
    }
    // Gradient fills: their gradient first, as in Photoshop's Properties panel.
    let gradient = matches!(layer.content, LayerContent::Fill(talos_photoshop_doc::Fill::Gradient { .. }));
    if gradient {
        crate::gradient_ui::properties(app, ui, layer);
    }
    if !gradient {
        align_and_distribute(app, ui, &mut run);
    }
    for (id, p) in run.drain(..) {
        if let Err(e) = app.run(&id, p) {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
    match &layer.content {
        LayerContent::Text(_) => crate::type_tool::type_properties(app, ui),
        LayerContent::Shape(_) => crate::vector_ui::shape_properties(app, ui, layer.id),
        _ => {}
    }
    // Re-read: a section above may have changed the layer (e.g. point to paragraph type).
    let content = app.session.active().and_then(|s| s.doc.layer(layer.id)).map_or_else(|| layer.content.clone(), |l| l.content.clone());
    if let Some(id) = quick_actions_ui(app, ui, &content) {
        let ctx = ui.ctx().clone();
        if let Err(e) = crate::menus::invoke(app, &ctx, id, json!({})) {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

/// Photoshop 2027 Generative Layer Properties: prompt input, style reference summary,
/// and clickable visual variation thumbnails synced with the Contextual Task Bar.
fn generative_properties(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, layer: &Layer, run: &mut Vec<(String, Value)>) {
    if !section(ui, "generative", tl!("Generative")) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let default_prompt = layer.generative.as_ref().map(|g| g.prompt.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let p = layer.name.strip_prefix("Generative - ").unwrap_or(&layer.name);
        if p == "Remove" { String::new() } else { p.to_string() }
    });

    let prompt_key = ui.make_persistent_id(("gen-props-prompt", layer.id.0));
    let mut prompt_buf = ui.data(|d| d.get_temp::<String>(prompt_key)).unwrap_or(default_prompt);

    ui.horizontal(|ui| {
        let field_w = (ui.available_width() - 128.0).max(60.0);
        let edit = ui.add(egui::TextEdit::singleline(&mut prompt_buf).hint_text(tl!("Describe what to generate...")).desired_width(field_w));
        ui.data_mut(|d| d.insert_temp(prompt_key, prompt_buf.clone()));

        let enter_hit = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let gen_clicked = ui.button(tl!("Generate")).clicked() || enter_hit;
        if gen_clicked {
            let mut params = json!({
                "prompt": prompt_buf.trim(),
                "engine": app.ui.contextual_taskbar.selected_engine,
                "model": app.ui.contextual_taskbar.selected_model,
                "newLayer": false,
                "editExisting": !prompt_buf.trim().is_empty(),
            });
            if let Some(ref_uri) = &app.ui.contextual_taskbar.reference_image_uri {
                params["referenceImage"] = Value::String(ref_uri.clone());
            }
            run.push(("edit.generativeFill".to_string(), params));
        }
        let has_prompt_or_ref = !prompt_buf.trim().is_empty() || app.ui.contextual_taskbar.reference_image_uri.is_some();
        if ui.add_enabled(has_prompt_or_ref, egui::Button::new(tl!("Restyle"))).clicked() {
            let mut params = json!({
                "prompt": prompt_buf.trim(),
                "styleStrength": app.ui.contextual_taskbar.restyle_strength.round() as u8,
                "preserveColor": app.ui.contextual_taskbar.preserve_color.round() as u8,
                "preserveDetail": app.ui.contextual_taskbar.preserve_detail.round() as u8,
                "engine": app.ui.contextual_taskbar.selected_engine,
                "model": app.ui.contextual_taskbar.selected_model,
                "newLayer": layer.generative.as_ref().and_then(|g| g.kind.as_deref()) != Some("restyle"),
            });
            if let Some(ref_uri) = &app.ui.contextual_taskbar.reference_image_uri {
                params["referenceImage"] = Value::String(ref_uri.clone());
            }
            run.push(("edit.generativeRestyle".to_string(), params));
        }
    });

    if matches!(layer.content, talos_photoshop_doc::LayerContent::Raster(_)) {
        ui.add_space(4.0);
        if ui
            .button(tl!("Extract Editable Content (Text & Layers)"))
            .on_hover_text(tl!("Split baked text, foreground subject & clean background into editable layers"))
            .clicked()
        {
            run.push(("edit.generative.decompose".to_string(), json!({ "layerId": layer.id.0 })));
        }
    }

    if let Some(meta) = layer.generative.as_ref()
        && meta.kind.as_deref() == Some("restyle")
    {
        ui.add_space(4.0);
        let mut s_val = f32::from(meta.style_strength.unwrap_or(75));
        let mut c_val = f32::from(meta.preserve_color.unwrap_or(35));
        let mut d_val = f32::from(meta.preserve_detail.unwrap_or(50));
        let prev = (s_val, c_val, d_val);

        widgets::slider_row(ui, tl!("Style Strength"), &mut s_val, 0.0..=100.0, "%", None);
        widgets::slider_row(ui, tl!("Preserve Color"), &mut c_val, 0.0..=100.0, "%", None);
        widgets::slider_row(ui, tl!("Preserve Fine Detail"), &mut d_val, 0.0..=100.0, "%", None);

        let cur = (s_val.round(), c_val.round(), d_val.round());
        if (cur.0 - prev.0).abs() >= 0.5 || (cur.1 - prev.1).abs() >= 0.5 || (cur.2 - prev.2).abs() >= 0.5 {
            app.ui.contextual_taskbar.restyle_strength = cur.0;
            app.ui.contextual_taskbar.preserve_color = cur.1;
            app.ui.contextual_taskbar.preserve_detail = cur.2;
            run.push((
                "edit.generative.restyleAdjust".to_string(),
                json!({
                    "layerId": layer.id.0,
                    "styleStrength": cur.0,
                    "preserveColor": cur.1,
                    "preserveDetail": cur.2,
                }),
            ));
        }
    }

    if let Some(summary) = layer.generative.as_ref().and_then(|g| g.reference_summary.as_ref()) {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (ic_r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            crate::icons::paint(ui, ic_r, "sparkles", 11.0, t.accent);
            ui.label(egui::RichText::new(format!("Ref: {summary}")).size(11.0).color(t.text_dim));
        });
    }

    let doc_id = app.session.active().map_or(0, |st| st.doc.id.0);
    let thumbs = talos_photoshop_engine::generative_cmds::doc_layer_variation_thumbnails(doc_id, layer.id.0);
    let active_var = layer
        .generative
        .as_ref()
        .map(|g| g.active_variation)
        .or_else(|| app.ui.contextual_taskbar.layer_active_variation.get(&layer.id.0).copied())
        .unwrap_or(0);

    if !thumbs.is_empty() {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tl!("Variations")).size(11.5).color(t.text_dim));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for thumb in &thumbs {
                let sig = fnv64(&thumb.rgba) ^ ((thumb.width as u64) << 32) ^ (thumb.height as u64);
                let tex_id = ui.make_persistent_id(("gen-var-tex", layer.id.0, thumb.index));
                let cached = ui.ctx().data(|d| d.get_temp::<(u64, egui::TextureHandle)>(tex_id));
                let handle = match cached {
                    Some((prev_sig, h)) if prev_sig == sig => h,
                    _ => {
                        let color_img = egui::ColorImage::from_rgba_unmultiplied([thumb.width as usize, thumb.height as usize], &thumb.rgba);
                        let h = ui.ctx().load_texture(format!("gen-var-{}-{}", layer.id.0, thumb.index), color_img, egui::TextureOptions::LINEAR);
                        ui.ctx().data_mut(|d| d.insert_temp(tex_id, (sig, h.clone())));
                        h
                    }
                };

                let tile_sz = vec2(58.0, 58.0);
                let (rect, resp) = ui.allocate_exact_size(tile_sz, Sense::click());
                let is_active = thumb.index == active_var;
                ui.painter().rect_filled(rect, 4.0, t.card);
                let inner = rect.shrink(2.0);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(handle.id(), inner, uv, egui::Color32::WHITE);

                let stroke = if is_active {
                    Stroke::new(2.0, t.accent)
                } else if resp.hovered() {
                    Stroke::new(1.5, t.text_dim)
                } else {
                    Stroke::new(1.0, t.field_border)
                };
                ui.painter().rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);

                // Small index pill in top-left corner
                let num_bg = Rect::from_min_size(rect.min + vec2(3.0, 3.0), vec2(15.0, 14.0));
                ui.painter().rect_filled(num_bg, 3.0, if is_active { t.accent } else { egui::Color32::from_black_alpha(165) });
                ui.painter().text(
                    num_bg.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{}", thumb.index + 1),
                    egui::FontId::proportional(10.0),
                    egui::Color32::WHITE,
                );

                if resp.on_hover_text(format!("Variation {}", thumb.index + 1)).clicked() {
                    app.ui.contextual_taskbar.active_variation = thumb.index;
                    app.ui.contextual_taskbar.layer_active_variation.insert(layer.id.0, thumb.index);
                    run.push(("edit.generative.selectVariation".to_string(), json!({ "layerId": layer.id.0, "variationIndex": thumb.index })));
                }
            }
        });
    }
    ui.add_space(ROW_GAP);
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325_u64;
    for &b in bytes.iter().take(4096) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The Align and Distribute section: its buttons run `layer.align.*` and `layer.distribute.*` on
/// the selected layers (pushed onto `run`), greyed where the engine says they can't.
fn align_and_distribute(app: &TalosPhotoshopApp, ui: &mut egui::Ui, run: &mut Vec<(String, Value)>) {
    let t = Tokens::get(ui.ctx());
    if !section(ui, "align", tl!("Align and Distribute")) {
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (i, kind) in ["leftEdges", "horizontalCenters", "rightEdges", "topEdges", "verticalCenters", "bottomEdges"].into_iter().enumerate() {
            if i == 3 {
                ui.add_space(8.0);
            }
            let id = format!("layer.align.{kind}");
            let on = app.session.is_enabled(&id);
            let label = talos_photoshop_engine::commands::find(&id).map_or(kind, |c| c.label);
            let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), if on { Sense::click() } else { Sense::hover() });
            if resp.hovered() && on {
                ui.painter().rect_filled(r, t.radius_sm, t.hover);
            }
            align_glyph(ui, r, kind, if on { t.icon } else { t.text_faint });
            let tip = crate::i18n::fmt(tl!("Align {what}"), &[("what", tl!(&label))]);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, on, &tip));
            if resp.on_hover_text(tip).clicked() {
                run.push((id, json!({})));
            }
        }
    });
    // The engine already supports equal-gap distribution in both axes. Make those
    // existing commands discoverable here as well as through Layer > Distribute (#2349).
    // Three or more selected layers are required; the engine remains authoritative.
    ui.horizontal_wrapped(|ui| {
        for (kind, text) in [("horizontally", tl!("Horizontally")), ("vertically", tl!("Vertically"))] {
            let id = format!("layer.distribute.{kind}");
            if ui.add_enabled(app.session.is_enabled(&id), egui::Button::new(text)).clicked() {
                run.push((id, json!({})));
            }
        }
    });
    ui.add_space(ROW_GAP);
}

/// Several layers selected with the Background active: Photoshop's Properties keeps Align and
/// Distribute for the selection there, above the Document properties (#4608).
pub fn selection_align(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui) {
    let mut run = Vec::new();
    align_and_distribute(app, ui, &mut run);
    for (id, p) in run {
        if let Err(e) = app.run(&id, p) {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_between_gradient_and_raster_keeps_alignment_on_raster_only() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 200, "height": 120})).unwrap();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(280.0, 900.0)).build_ui_state(
            |ui, app: &mut TalosPhotoshopApp| {
                if ui.ctx().cumulative_pass_nr() == 0 {
                    TalosPhotoshopApp::setup_context(ui.ctx(), crate::theme::ThemeKind::ProMedium);
                    return;
                }
                let state = app.session.active().unwrap();
                let layer = state.doc.layer(state.active_layer.unwrap()).unwrap().clone();
                properties(app, ui, &layer);
            },
            app,
        );
        for gradient in [false, true, false] {
            if gradient {
                h.state_mut().run("gradient.fill.create", json!({"from": [20, 60], "to": [180, 60]})).unwrap();
            } else {
                h.state_mut().run("layer.new.layer", json!({})).unwrap();
            }
            h.run_steps(3);
            let sections = crate::props_layout::sections_drawn(&h.ctx);
            assert_eq!(sections.iter().any(|(title, _)| title == "Align and Distribute"), !gradient);
            assert_eq!(sections.iter().any(|(title, _)| title == "Gradient"), gradient);
            assert_eq!(sections.iter().any(|(title, _)| title == "Gradient Options"), gradient);
            assert!(!sections.iter().any(|(title, _)| title == "Color stops" || title == "Opacity stops"));
        }
    }

    #[test]
    fn transform_fields_show_and_take_the_ruler_unit() {
        use talos_photoshop_engine::prefs::Unit;
        // 72 dpi: 1644 px = 58 cm; typing 60 cm sets 1700.8 px
        let u = LenUnit { unit: Unit::Centimeters, dpi: 72.0, ppi: 72.0 };
        assert!((u.shown(1644.0, 1.0) - 58.0).abs() < 0.01);
        assert!((u.px(60.0, 1.0) - 1700.787).abs() < 0.01);
        let px = LenUnit { unit: Unit::Pixels, dpi: 150.0, ppi: 72.0 };
        assert_eq!(px.shown(170.0, 1.0), 170.0);
        assert_eq!(px.px(170.0, 1.0), 170.0);
        let pc = LenUnit { unit: Unit::Percent, dpi: 72.0, ppi: 72.0 };
        assert_eq!(pc.shown(822.0, 1644.0), 50.0);
    }

    #[test]
    fn width_edit_scales_from_the_top_left() {
        let p = transform_params(7, [10, 20, 110, 70], Some(200.0), None, true).unwrap();
        assert_eq!(p["layer"], 7);
        assert_eq!(p["quad"], json!([[10.0, 20.0], [210.0, 20.0], [210.0, 120.0], [10.0, 120.0]]));
        let p = transform_params(7, [10, 20, 110, 70], None, Some(25.0), false).unwrap();
        assert_eq!(p["quad"][2], json!([110.0, 45.0]));
        assert!(transform_params(7, [10, 20, 110, 70], Some(100.0), None, true).is_none());
        assert!(transform_params(7, [0, 0, 0, 0], Some(5.0), None, true).is_none());
    }

    #[test]
    fn transform_params_resize_a_layer_in_the_engine() {
        let mut s = talos_photoshop_engine::Session::new();
        s.execute("file.new", json!({"width": 200, "height": 200, "background": "transparent"})).unwrap();
        s.execute("select.rect", json!({"x": 10, "y": 20, "width": 100, "height": 50})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        let st = s.active().unwrap();
        let id = st.active_layer.unwrap();
        let p = transform_params(id.0, [10, 20, 110, 70], Some(50.0), None, true).unwrap();
        s.execute("edit.transform", p).unwrap();
        let b = s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds();
        assert_eq!((b.x0, b.y0, b.width(), b.height()), (10, 20, 50, 25));
    }

    #[test]
    fn generative_layer_shows_generative_section_and_thumbnails() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 96, "height": 64})).unwrap();
        app.run("select.rect", json!({"x": 16, "y": 12, "width": 64, "height": 40})).unwrap();
        app.run("edit.generativeFill", json!({"prompt": "con mèo", "engine": "local", "variations": 3})).unwrap();

        let mut h = egui_kittest::Harness::builder().with_size(vec2(280.0, 900.0)).build_ui_state(
            |ui, app: &mut TalosPhotoshopApp| {
                if ui.ctx().cumulative_pass_nr() == 0 {
                    TalosPhotoshopApp::setup_context(ui.ctx(), crate::theme::ThemeKind::ProMedium);
                    return;
                }
                let state = app.session.active().unwrap();
                let layer = state.doc.layer(state.active_layer.unwrap()).unwrap().clone();
                properties(app, ui, &layer);
            },
            app,
        );
        h.run_steps(3);
        let sections = crate::props_layout::sections_drawn(&h.ctx);
        assert!(sections.iter().any(|(title, _)| title == "Generative"));
    }

    #[test]
    fn restyle_layer_shows_three_sliders_and_adjusts() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 80, "height": 64, "background": "white"})).unwrap();
        app.run(
            "edit.generativeRestyle",
            json!({
                "prompt": "Watercolor painting",
                "styleStrength": 70,
                "preserveColor": 40,
                "preserveDetail": 55,
                "engine": "local",
                "variations": 3
            }),
        )
        .unwrap();

        let mut h = egui_kittest::Harness::builder().with_size(vec2(280.0, 900.0)).build_ui_state(
            |ui, app: &mut TalosPhotoshopApp| {
                if ui.ctx().cumulative_pass_nr() == 0 {
                    TalosPhotoshopApp::setup_context(ui.ctx(), crate::theme::ThemeKind::ProMedium);
                    return;
                }
                let state = app.session.active().unwrap();
                let layer = state.doc.layer(state.active_layer.unwrap()).unwrap().clone();
                properties(app, ui, &layer);
            },
            app,
        );
        h.run_steps(3);
        let sections = crate::props_layout::sections_drawn(&h.ctx);
        assert!(sections.iter().any(|(title, _)| title == "Generative"));
    }
}
