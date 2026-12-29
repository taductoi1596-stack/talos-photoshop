//! Interactive **Neural Filters Gallery Workspace** (`filter.neuralFilters`) for Photoshop 2027
//! parity (all 12 categorized filters across Portraits, Creative, Color, Photography & Restoration):
//!
//! - **Portraits**: `Skin Smoothing`, `Smart Portrait`, `Makeup Transfer`
//! - **Creative**: `Landscape Mixer`, `Style Transfer`
//! - **Color**: `Harmonization`, `Color Transfer`, `Colorize`
//! - **Photography**: `Super Zoom`, `Depth Blur` (with interactive Click-to-Focus crosshair)
//! - **Restoration**: `JPEG Artifacts Removal`, `Photo Restoration`
//! - Live cached proxy preview (`<= 256px` side) with **Before / After** toggle and **Output** mode
//!   (`Current Layer`, `New Layer`, or `Smart Filter` on Smart Objects).

use std::hash::{Hash, Hasher};

use egui::{Align2, Color32, Rect as ERect, Sense, Stroke, TextureHandle, pos2, vec2};
use talos_photoshop_algo::neural::{
    ColorizeProfile, NeuralStackParams, SkinSmoothingParams, apply_neural_stack_rgba,
};
use talos_photoshop_doc::LayerContent;
use talos_photoshop_geom::Rect;
use serde_json::{Map, Value, json};

use crate::TalosPhotoshopApp;

pub const COMMAND: &str = "filter.neuralFilters";
const PREVIEW_MAX_DIM: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Skin,
    SmartPortrait,
    MakeupTransfer,
    LandscapeMixer,
    Style,
    Harmonization,
    ColorTransfer,
    Colorize,
    SuperZoom,
    Depth,
    JpegArtifacts,
    PhotoRestoration,
}

impl ActiveTab {
    fn id(self) -> &'static str {
        match self {
            Self::Skin => "skin",
            Self::SmartPortrait => "smartPortrait",
            Self::MakeupTransfer => "makeupTransfer",
            Self::LandscapeMixer => "landscapeMixer",
            Self::Style => "style",
            Self::Harmonization => "harmonization",
            Self::ColorTransfer => "colorTransfer",
            Self::Colorize => "colorize",
            Self::SuperZoom => "superZoom",
            Self::Depth => "depth",
            Self::JpegArtifacts => "jpegArtifacts",
            Self::PhotoRestoration => "photoRestoration",
        }
    }

    fn from_id(s: &str) -> Self {
        match s {
            "smartPortrait" => Self::SmartPortrait,
            "makeupTransfer" => Self::MakeupTransfer,
            "landscapeMixer" => Self::LandscapeMixer,
            "style" => Self::Style,
            "harmonization" => Self::Harmonization,
            "colorTransfer" => Self::ColorTransfer,
            "colorize" => Self::Colorize,
            "superZoom" => Self::SuperZoom,
            "depth" => Self::Depth,
            "jpegArtifacts" => Self::JpegArtifacts,
            "photoRestoration" => Self::PhotoRestoration,
            _ => Self::Skin,
        }
    }
}

pub fn handles(command: &str) -> bool {
    command == COMMAND
}

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.get("__command").and_then(Value::as_str) == Some(COMMAND)
}

pub fn reset(fields: &mut Map<String, Value>) {
    let stack = NeuralStackParams {
        skin_smoothing: SkinSmoothingParams {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    write_stack(fields, &stack);
    fields.insert("output".into(), json!("currentLayer"));
    fields.insert("engine".into(), json!("local"));
    fields.insert("__tab".into(), json!("skin"));
    fields.insert("__listTab".into(), json!(0));
    fields.insert("__compareOrig".into(), json!(false));
}

pub fn init(app: &TalosPhotoshopApp, fields: &mut Map<String, Value>) {
    if !fields.get("skinSmoothing").is_some_and(Value::is_object) {
        reset(fields);
    }
    let is_smart = app
        .session
        .active()
        .and_then(|d| d.active_layer.and_then(|id| d.doc.layer(id)))
        .is_some_and(|l| matches!(l.content, LayerContent::Smart(_)));
    if is_smart && !matches!(fields.get("output").and_then(Value::as_str), Some("smartFilter")) {
        fields.insert("output".into(), json!("smartFilter"));
    } else if !matches!(
        fields.get("output").and_then(Value::as_str),
        Some("currentLayer" | "newLayer" | "smartFilter")
    ) {
        fields.insert("output".into(), json!("currentLayer"));
    }
    fields.insert("engine".into(), json!("local"));
    if !fields.get("__tab").is_some_and(Value::is_string) {
        fields.insert("__tab".into(), json!("skin"));
    }
}

fn read_stack(fields: &Map<String, Value>) -> NeuralStackParams {
    serde_json::from_value::<NeuralStackParams>(Value::Object(fields.clone())).unwrap_or_default()
}

fn write_stack(fields: &mut Map<String, Value>, stack: &NeuralStackParams) {
    if let Ok(Value::Object(map)) = serde_json::to_value(stack) {
        for (k, v) in map {
            fields.insert(k, v);
        }
    }
}

#[derive(Clone)]
struct PreviewCache {
    key: u64,
    w: usize,
    h: usize,
    tex: TextureHandle,
}

fn extract_proxy(app: &TalosPhotoshopApp) -> Option<(u64, usize, usize, Vec<f32>)> {
    let d = app.session.active()?;
    let lid = d.active_layer?;
    let layer = d.doc.layer(lid)?;
    let surf = layer.surface()?;
    let bounds = d.doc.bounds();
    if bounds.is_empty() {
        return None;
    }
    let w = bounds.width() as usize;
    let h = bounds.height() as usize;
    let scale = (PREVIEW_MAX_DIM as f64 / w.max(h) as f64).min(1.0);
    let pw = ((w as f64 * scale).round() as usize).clamp(8, PREVIEW_MAX_DIM);
    let ph = ((h as f64 * scale).round() as usize).clamp(8, PREVIEW_MAX_DIM);

    let mut proxy = Vec::with_capacity(pw * ph * 4);
    for py in 0..ph {
        let sy = bounds.y0 + ((py * h) / ph).min(h - 1) as i32;
        for px in 0..pw {
            let sx = bounds.x0 + ((px * w) / pw).min(w - 1) as i32;
            let mut one = Vec::new();
            surf.read_region_into(Rect::new(sx, sy, sx + 1, sy + 1), &mut one);
            let ch = surf.format().channels();
            let r = one.first().copied().unwrap_or(0.0);
            let g = if ch >= 3 { one.get(1).copied().unwrap_or(r) } else { r };
            let b = if ch >= 3 { one.get(2).copied().unwrap_or(r) } else { r };
            let a = if surf.format().alpha && ch >= 2 {
                one.get(ch - 1).copied().unwrap_or(1.0)
            } else {
                1.0
            };
            proxy.push(r.clamp(0.0, 1.0));
            proxy.push(g.clamp(0.0, 1.0));
            proxy.push(b.clamp(0.0, 1.0));
            proxy.push(a.clamp(0.0, 1.0));
        }
    }
    Some((lid.0 ^ d.doc.id.0, pw, ph, proxy))
}

fn stack_hash(doc_tag: u64, compare_orig: bool, stack: &NeuralStackParams) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    doc_tag.hash(&mut h);
    compare_orig.hash(&mut h);
    if !compare_orig
        && let Ok(s) = serde_json::to_string(stack)
    {
        s.hash(&mut h);
    }
    h.finish()
}

fn is_filter_enabled(stack: &NeuralStackParams, tab: ActiveTab) -> bool {
    match tab {
        ActiveTab::Skin => stack.skin_smoothing.enabled,
        ActiveTab::SmartPortrait => stack.smart_portrait.enabled,
        ActiveTab::MakeupTransfer => stack.makeup_transfer.enabled,
        ActiveTab::LandscapeMixer => stack.landscape_mixer.enabled,
        ActiveTab::Style => stack.style_transfer.enabled,
        ActiveTab::Harmonization => stack.harmonization.enabled,
        ActiveTab::ColorTransfer => stack.color_transfer.enabled,
        ActiveTab::Colorize => stack.colorize.enabled,
        ActiveTab::SuperZoom => stack.super_zoom.enabled,
        ActiveTab::Depth => stack.depth_blur.enabled,
        ActiveTab::JpegArtifacts => stack.jpeg_artifacts.enabled,
        ActiveTab::PhotoRestoration => stack.photo_restoration.enabled,
    }
}

fn set_filter_enabled(stack: &mut NeuralStackParams, tab: ActiveTab, on: bool) {
    match tab {
        ActiveTab::Skin => stack.skin_smoothing.enabled = on,
        ActiveTab::SmartPortrait => stack.smart_portrait.enabled = on,
        ActiveTab::MakeupTransfer => stack.makeup_transfer.enabled = on,
        ActiveTab::LandscapeMixer => stack.landscape_mixer.enabled = on,
        ActiveTab::Style => stack.style_transfer.enabled = on,
        ActiveTab::Harmonization => stack.harmonization.enabled = on,
        ActiveTab::ColorTransfer => stack.color_transfer.enabled = on,
        ActiveTab::Colorize => stack.colorize.enabled = on,
        ActiveTab::SuperZoom => stack.super_zoom.enabled = on,
        ActiveTab::Depth => stack.depth_blur.enabled = on,
        ActiveTab::JpegArtifacts => stack.jpeg_artifacts.enabled = on,
        ActiveTab::PhotoRestoration => stack.photo_restoration.enabled = on,
    }
}

/// Paints a Photoshop 2027 pill toggle switch (`26x14`) and returns whether it was clicked.
fn paint_pill_switch(ui: &mut egui::Ui, rect: ERect, on: bool, accent: Color32, border: Color32) -> bool {
    let resp = ui.interact(rect, ui.id().with(("nf-sw", rect.min.x.to_bits(), rect.min.y.to_bits())), Sense::click());
    let track = if on {
        accent
    } else if resp.hovered() {
        Color32::from_white_alpha(38)
    } else {
        Color32::from_white_alpha(18)
    };
    ui.painter().rect_filled(rect, 7.0, track);
    if !on {
        ui.painter().rect_stroke(rect, 7.0, Stroke::new(1.0, border), egui::StrokeKind::Inside);
    }
    let knob_x = if on { rect.right() - 7.0 } else { rect.left() + 7.0 };
    ui.painter().circle_filled(pos2(knob_x, rect.center().y), 5.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

pub fn body(app: &TalosPhotoshopApp, ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let tok = crate::theme::Tokens::get(ui.ctx());
    let mut stack = read_stack(f);
    let mut tab = ActiveTab::from_id(f.get("__tab").and_then(Value::as_str).unwrap_or("skin"));
    let mut list_tab = f.get("__listTab").and_then(Value::as_u64).unwrap_or(0) as u8;
    let mut compare_orig = f.get("__compareOrig").and_then(Value::as_bool).unwrap_or(false);
    let mut changed = false;

    let is_smart = app
        .session
        .active()
        .and_then(|d| d.active_layer.and_then(|id| d.doc.layer(id)))
        .is_some_and(|l| matches!(l.content, LayerContent::Smart(_)));

    ui.horizontal_top(|ui| {
        // ---- Left column: Categorized 12-Filter Photoshop 2027 Gallery (`All filters` | `Wait list`) ----
        ui.vertical(|ui| {
            ui.set_min_width(226.0);
            ui.set_max_width(232.0);

            // Top strip: All filters | Wait list
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                for (idx, lbl) in [(0u8, "All filters"), (1u8, "Wait list")] {
                    let active = list_tab == idx;
                    let r = ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new(lbl)
                                    .font(if active { crate::theme::semibold(12.0) } else { egui::FontId::proportional(12.0) })
                                    .color(if active { tok.text } else { tok.text_dim }),
                            )
                            .selectable(false)
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if active {
                        ui.painter().line_segment(
                            [r.rect.left_bottom() + vec2(0.0, 2.0), r.rect.right_bottom() + vec2(0.0, 2.0)],
                            Stroke::new(2.0, tok.text),
                        );
                    }
                    if r.clicked() {
                        list_tab = idx;
                        f.insert("__listTab".into(), json!(idx));
                    }
                }
            });
            ui.add_space(4.0);
            crate::widgets::hairline(ui);
            ui.add_space(4.0);

            if list_tab == 1 {
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Experimental Neural Lab").font(crate::theme::semibold(12.0)));
                ui.label(
                    egui::RichText::new("All 12 Photoshop 2027 Neural Filters are already active under 'All filters' with zero cloud download required.")
                        .size(11.0)
                        .color(tok.text_dim),
                );
                for upcoming in ["Backdrop Creator", "Shadow & Reflection Relink", "Long Exposure Motion Synthesis"] {
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(tok.field)
                        .stroke(Stroke::new(1.0, tok.separator))
                        .corner_radius(5.0)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(206.0);
                            ui.label(egui::RichText::new(upcoming).font(crate::theme::semibold(11.5)));
                            ui.label(egui::RichText::new("Coming soon · Vote recorded").size(10.0).color(tok.text_faint));
                        });
                }
            } else {
                type CatalogRow = (Option<&'static str>, ActiveTab, &'static str, Color32, bool, bool);
                let catalog: &[CatalogRow] = &[
                    (Some("PORTRAITS"), ActiveTab::Skin, "Skin Smoothing", Color32::from_rgb(214, 154, 126), false, false),
                    (None, ActiveTab::SmartPortrait, "Smart Portrait", Color32::from_rgb(176, 118, 98), false, false),
                    (None, ActiveTab::MakeupTransfer, "Makeup Transfer", Color32::from_rgb(198, 86, 122), false, false),
                    (Some("CREATIVE"), ActiveTab::LandscapeMixer, "Landscape Mixer", Color32::from_rgb(112, 158, 84), false, true),
                    (None, ActiveTab::Style, "Style Transfer", Color32::from_rgb(76, 128, 198), false, false),
                    (Some("COLOR"), ActiveTab::Harmonization, "Harmonization", Color32::from_rgb(188, 132, 64), false, true),
                    (None, ActiveTab::ColorTransfer, "Color Transfer", Color32::from_rgb(218, 92, 62), false, true),
                    (None, ActiveTab::Colorize, "Colorize", Color32::from_rgb(92, 168, 148), false, false),
                    (Some("PHOTOGRAPHY"), ActiveTab::SuperZoom, "Super Zoom", Color32::from_rgb(138, 102, 184), false, false),
                    (None, ActiveTab::Depth, "Depth Blur", Color32::from_rgb(184, 96, 126), false, true),
                    (Some("RESTORATION"), ActiveTab::JpegArtifacts, "JPEG Artifacts Removal", Color32::from_rgb(44, 148, 196), false, false),
                    (None, ActiveTab::PhotoRestoration, "Photo Restoration", Color32::from_rgb(118, 132, 152), true, true),
                ];

                egui::ScrollArea::vertical()
                    .id_salt("neural-filters-12-list")
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for &(heading, ftab, title, swatch, is_new, is_beta) in catalog {
                            if let Some(sec) = heading {
                                ui.add_space(4.0);
                                ui.label(egui::RichText::new(sec).size(9.5).color(tok.text_faint));
                                ui.add_space(2.0);
                            }
                            let is_sel = tab == ftab;
                            let enabled = is_filter_enabled(&stack, ftab);
                            let (row_r, row_resp) = ui.allocate_exact_size(vec2(214.0, 28.0), Sense::click());
                            let fill = if is_sel {
                                tok.row_selected
                            } else if row_resp.hovered() {
                                tok.hover
                            } else {
                                tok.field
                            };
                            ui.painter().rect_filled(row_r, 4.0, fill);
                            if is_sel {
                                ui.painter().rect_stroke(row_r, 4.0, Stroke::new(1.2, tok.accent), egui::StrokeKind::Inside);
                            }

                            // Left thumbnail swatch
                            let sw_r = ERect::from_center_size(pos2(row_r.left() + 14.0, row_r.center().y), vec2(18.0, 18.0));
                            ui.painter().rect_filled(sw_r, 3.0, swatch);

                            // Switch rect on right
                            let sw_toggle = ERect::from_center_size(pos2(row_r.right() - 18.0, row_r.center().y), vec2(26.0, 14.0));
                            let mut badge_right = sw_toggle.left() - 5.0;

                            if is_beta {
                                let br = ERect::from_min_max(
                                    pos2(badge_right - 28.0, row_r.center().y - 7.0),
                                    pos2(badge_right, row_r.center().y + 7.0),
                                );
                                ui.painter().rect_filled(br, 3.0, Color32::from_white_alpha(24));
                                ui.painter().text(br.center(), Align2::CENTER_CENTER, "Beta", egui::FontId::proportional(8.5), tok.text_dim);
                                badge_right = br.left() - 3.0;
                            }
                            if is_new {
                                let nr = ERect::from_min_max(
                                    pos2(badge_right - 26.0, row_r.center().y - 7.0),
                                    pos2(badge_right, row_r.center().y + 7.0),
                                );
                                ui.painter().rect_filled(nr, 3.0, tok.primary_bg);
                                ui.painter().text(nr.center(), Align2::CENTER_CENTER, "New", crate::theme::semibold(8.5), tok.primary_text);
                                badge_right = nr.left() - 3.0;
                            }

                            let title_max = (badge_right - (sw_r.right() + 6.0)).max(40.0);
                            let t_gal = crate::tab_strip::elided(
                                ui,
                                title,
                                if is_sel { crate::theme::semibold(11.0) } else { egui::FontId::proportional(11.0) },
                                tok.text,
                                title_max,
                            );
                            ui.painter().galley(
                                pos2(sw_r.right() + 6.0, row_r.center().y - t_gal.size().y / 2.0),
                                t_gal,
                                tok.text,
                            );

                            let toggled = paint_pill_switch(ui, sw_toggle, enabled, tok.accent, tok.field_border);
                            if toggled {
                                set_filter_enabled(&mut stack, ftab, !enabled);
                                tab = ftab;
                                changed = true;
                            } else if row_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                tab = ftab;
                            }
                            ui.add_space(2.0);
                        }
                    });
            }
        });

        ui.add_space(8.0);

        // ---- Center column: Interactive Proxy Preview + Before/After + Instant Local Ready badge ----
        ui.vertical(|ui| {
            ui.set_min_width(264.0);
            ui.horizontal(|ui| {
                if crate::widgets::pill_tab(ui, if compare_orig { "Before (Original)" } else { "After (Live Preview)" }, !compare_orig).clicked() {
                    compare_orig = !compare_orig;
                    f.insert("__compareOrig".into(), json!(compare_orig));
                }
                if ui.button("Reset All").clicked() {
                    reset(f);
                    stack = read_stack(f);
                    tab = ActiveTab::Skin;
                    compare_orig = false;
                }
            });
            ui.add_space(4.0);

            let cache_id = ui.make_persistent_id("neural-preview-cache");
            if let Some((doc_tag, pw, ph, proxy)) = extract_proxy(app) {
                let key = stack_hash(doc_tag, compare_orig, &stack);
                let prev: Option<PreviewCache> = ui.ctx().data(|m| m.get_temp(cache_id));
                let entry = match prev {
                    Some(c) if c.key == key && c.w == pw && c.h == ph => c,
                    _ => {
                        let rendered = if compare_orig {
                            proxy
                        } else {
                            apply_neural_stack_rgba(&proxy, pw, ph, 4, Some(3), &stack).unwrap_or(proxy)
                        };
                        let mut pixels = Vec::with_capacity(pw * ph);
                        for px in rendered.chunks_exact(4) {
                            pixels.push(Color32::from_rgba_unmultiplied(
                                (px[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                                (px[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                                (px[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                                (px[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                            ));
                        }
                        let color_img = egui::ColorImage {
                            size: [pw, ph],
                            source_size: vec2(pw as f32, ph as f32),
                            pixels,
                        };
                        let tex = ui
                            .ctx()
                            .load_texture("neural-filters-preview", color_img, egui::TextureOptions::LINEAR);
                        let built = PreviewCache { key, w: pw, h: ph, tex };
                        ui.ctx().data_mut(|m| m.insert_temp(cache_id, built.clone()));
                        built
                    }
                };

                let scale = (252.0 / pw.max(ph).max(1) as f32).min(2.2);
                let disp = vec2(pw as f32 * scale, ph as f32 * scale);
                let (rect, resp) = ui.allocate_exact_size(disp, egui::Sense::click_and_drag());
                ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(28, 28, 30));
                ui.painter().image(
                    entry.tex.id(),
                    rect,
                    ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.painter()
                    .rect_stroke(rect, 4.0, Stroke::new(1.0, tok.separator), egui::StrokeKind::Inside);

                if tab == ActiveTab::Depth
                    && (resp.clicked() || resp.dragged())
                    && let Some(pos) = resp.interact_pointer_pos()
                {
                    let nx = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
                    let ny = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
                    stack.depth_blur.focus_x = (nx * 1000.0).round() / 1000.0;
                    stack.depth_blur.focus_y = (ny * 1000.0).round() / 1000.0;
                    stack.depth_blur.use_focus_point = true;
                    stack.depth_blur.enabled = true;
                    changed = true;
                }

                if stack.depth_blur.enabled || tab == ActiveTab::Depth {
                    let cx = rect.left() + stack.depth_blur.focus_x.clamp(0.0, 1.0) * rect.width();
                    let cy = rect.top() + stack.depth_blur.focus_y.clamp(0.0, 1.0) * rect.height();
                    let cpos = pos2(cx, cy);
                    ui.painter().circle_stroke(cpos, 11.0, Stroke::new(2.0, tok.accent));
                    ui.painter().circle_stroke(cpos, 4.0, Stroke::new(1.2, Color32::WHITE));
                    ui.painter()
                        .line_segment([pos2(cx - 15.0, cy), pos2(cx + 15.0, cy)], Stroke::new(1.0, Color32::WHITE));
                    ui.painter()
                        .line_segment([pos2(cx, cy - 15.0), pos2(cx, cy + 15.0)], Stroke::new(1.0, Color32::WHITE));
                }
            } else {
                let (rect, _) = ui.allocate_exact_size(vec2(252.0, 180.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 4.0, tok.field);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "Active pixel layer preview",
                    egui::FontId::proportional(12.0),
                    tok.text_dim,
                );
            }

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Ready · Built-in Local Neural Engine (0 MB download)")
                    .font(egui::FontId::proportional(10.5))
                    .color(tok.accent_text),
            );
        });

        ui.add_space(8.0);

        // ---- Right column: Selected filter controls + Output mode ----
        ui.vertical(|ui| {
            ui.set_min_width(278.0);

            let mut cur_en = is_filter_enabled(&stack, tab);
            if ui.checkbox(&mut cur_en, "Enable Selected Filter").changed() {
                set_filter_enabled(&mut stack, tab, cur_en);
                changed = true;
            }
            ui.add_space(4.0);

            match tab {
                ActiveTab::Skin => {
                    ui.label(egui::RichText::new("Skin Smoothing").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Blur", &mut stack.skin_smoothing.blur, 0.0..=100.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Smoothness", &mut stack.skin_smoothing.smoothness, -100.0..=100.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Preserve Pores", &mut stack.skin_smoothing.preserve_pores, 0.0..=100.0, "%", None).changed();
                    changed |= ui.checkbox(&mut stack.skin_smoothing.skin_mask_only, "Target Skin Tones Only").changed();
                }
                ActiveTab::SmartPortrait => {
                    ui.label(egui::RichText::new("Smart Portrait").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Expression Warmth", &mut stack.smart_portrait.happiness, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Facial Age", &mut stack.smart_portrait.facial_age, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Light Direction", &mut stack.smart_portrait.light_direction, -50.0..=50.0, "", None).changed();
                }
                ActiveTab::MakeupTransfer => {
                    ui.label(egui::RichText::new("Makeup Transfer").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Lip & Cheek Tint", &mut stack.makeup_transfer.lip_warmth, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Eye & Lash Contrast", &mut stack.makeup_transfer.eye_contrast, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Skin Studio Glow", &mut stack.makeup_transfer.skin_glow, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::LandscapeMixer => {
                    ui.label(egui::RichText::new("Landscape Mixer").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Sunset", &mut stack.landscape_mixer.sunset, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Autumn", &mut stack.landscape_mixer.autumn, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Winter", &mut stack.landscape_mixer.winter, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Spring", &mut stack.landscape_mixer.spring, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::Style => {
                    ui.label(egui::RichText::new("Style Transfer").font(crate::theme::semibold(13.0)));
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut stack.style_transfer.prompt)
                                .hint_text("Oil painting, Watercolor, Anime, Sketch…")
                                .desired_width(255.0),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    ui.horizontal_wrapped(|ui| {
                        for p in ["Oil painting", "Watercolor", "Anime", "Cyberpunk", "Sketch", "Vintage"] {
                            if crate::widgets::pill_tab(ui, p, stack.style_transfer.prompt.eq_ignore_ascii_case(p)).clicked() {
                                stack.style_transfer.prompt = p.to_string();
                                stack.style_transfer.enabled = true;
                                changed = true;
                            }
                        }
                    });
                    changed |= crate::widgets::slider_row(ui, "Style Strength", &mut stack.style_transfer.style_strength, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Preserve Color", &mut stack.style_transfer.preserve_color, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Preserve Detail", &mut stack.style_transfer.preserve_detail, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::Harmonization => {
                    ui.label(egui::RichText::new("Harmonization").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Strength", &mut stack.harmonization.strength, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Warmth", &mut stack.harmonization.warmth, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Tint", &mut stack.harmonization.tint, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Brightness", &mut stack.harmonization.brightness, -50.0..=50.0, "", None).changed();
                }
                ActiveTab::ColorTransfer => {
                    ui.label(egui::RichText::new("Color Transfer").font(crate::theme::semibold(13.0)));
                    ui.horizontal_wrapped(|ui| {
                        for (id, lbl) in [(0u8, "Warm Cinema"), (1, "Teal & Orange"), (2, "Pastel Film"), (3, "Cyber Neon")] {
                            if crate::widgets::pill_tab(ui, lbl, stack.color_transfer.preset == id).clicked() {
                                stack.color_transfer.preset = id;
                                stack.color_transfer.enabled = true;
                                changed = true;
                            }
                        }
                    });
                    changed |= crate::widgets::slider_row(ui, "Color Strength", &mut stack.color_transfer.color_strength, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Luminance", &mut stack.color_transfer.luminance_strength, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::Colorize => {
                    ui.label(egui::RichText::new("Colorize").font(crate::theme::semibold(13.0)));
                    ui.horizontal_wrapped(|ui| {
                        for prof in ColorizeProfile::ALL {
                            if crate::widgets::pill_tab(ui, prof.label(), stack.colorize.profile == prof).clicked() {
                                stack.colorize.profile = prof;
                                changed = true;
                            }
                        }
                    });
                    changed |= crate::widgets::slider_row(ui, "Strength", &mut stack.colorize.strength, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Saturation", &mut stack.colorize.saturation, 0.0..=200.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Cyan - Red", &mut stack.colorize.cyan_red, -100.0..=100.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Magenta - Green", &mut stack.colorize.magenta_green, -100.0..=100.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Yellow - Blue", &mut stack.colorize.yellow_blue, -100.0..=100.0, "", None).changed();
                }
                ActiveTab::SuperZoom => {
                    ui.label(egui::RichText::new("Super Zoom").font(crate::theme::semibold(13.0)));
                    changed |= crate::widgets::slider_row(ui, "Zoom Factor", &mut stack.super_zoom.zoom, 1.0..=4.0, "x", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Enhance Image Details", &mut stack.super_zoom.enhance_details, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Remove JPEG Artifacts", &mut stack.super_zoom.remove_jpeg_noise, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Sharpening", &mut stack.super_zoom.sharpen, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::Depth => {
                    ui.label(egui::RichText::new("Depth Blur (3D Bokeh)").font(crate::theme::semibold(13.0)));
                    changed |= ui.checkbox(&mut stack.depth_blur.use_focus_point, "Focus Subject / Click Point").changed();
                    changed |= crate::widgets::slider_row(ui, "Blur Strength", &mut stack.depth_blur.blur, 0.0..=100.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Focal Range", &mut stack.depth_blur.focal_range, 0.0..=100.0, "", None).changed();
                    if !stack.depth_blur.use_focus_point {
                        changed |= crate::widgets::slider_row(ui, "Focal Distance", &mut stack.depth_blur.focal_distance, 0.0..=100.0, "", None).changed();
                    } else {
                        ui.label(
                            egui::RichText::new(format!(
                                "Focus Point: ({:.0}%, {:.0}%) — click preview to move",
                                stack.depth_blur.focus_x * 100.0,
                                stack.depth_blur.focus_y * 100.0
                            ))
                            .font(egui::FontId::proportional(11.0))
                            .color(tok.text_dim),
                        );
                    }
                    changed |= crate::widgets::slider_row(ui, "Haze", &mut stack.depth_blur.haze, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Warmth", &mut stack.depth_blur.temperature, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Brightness", &mut stack.depth_blur.brightness, -50.0..=50.0, "", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Grain", &mut stack.depth_blur.grain, 0.0..=100.0, "%", None).changed();
                }
                ActiveTab::JpegArtifacts => {
                    ui.label(egui::RichText::new("JPEG Artifacts Removal").font(crate::theme::semibold(13.0)));
                    ui.label(egui::RichText::new("Removes 8x8 compression blocks and mosquito ringing.").size(11.0).color(tok.text_dim));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Strength:");
                        for (id, lbl) in [(0u8, "Low"), (1, "Medium"), (2, "High")] {
                            if crate::widgets::pill_tab(ui, lbl, stack.jpeg_artifacts.strength == id).clicked() {
                                stack.jpeg_artifacts.strength = id;
                                stack.jpeg_artifacts.enabled = true;
                                changed = true;
                            }
                        }
                    });
                }
                ActiveTab::PhotoRestoration => {
                    ui.label(egui::RichText::new("Photo Restoration").font(crate::theme::semibold(13.0)));
                    ui.label(
                        egui::RichText::new("Quickly restore old photos by recovering contrast, enhancing face details, and attenuating scratches. Combine with Colorize for B&W photos.")
                            .size(11.0)
                            .color(tok.text_dim),
                    );
                    ui.add_space(4.0);
                    changed |= crate::widgets::slider_row(ui, "Photo Enhancement", &mut stack.photo_restoration.photo_enhancement, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Enhance Face", &mut stack.photo_restoration.enhance_face, 0.0..=100.0, "%", None).changed();
                    changed |= crate::widgets::slider_row(ui, "Scratch Reduction", &mut stack.photo_restoration.scratch_reduction, 0.0..=100.0, "%", None).changed();
                }
            }

            ui.add_space(6.0);
            crate::widgets::hairline(ui);
            ui.add_space(4.0);
            let out_mode = f.get("output").and_then(Value::as_str).unwrap_or("currentLayer").to_string();
            ui.horizontal(|ui| {
                ui.label("Output:");
                let choices: &[(&str, &str)] = if is_smart {
                    &[("smartFilter", "Smart Filter"), ("newLayer", "New Layer")]
                } else {
                    &[("currentLayer", "Current Layer"), ("newLayer", "New Layer")]
                };
                for &(id, lbl) in choices {
                    if crate::widgets::pill_tab(ui, lbl, out_mode == id).clicked() {
                        f.insert("output".into(), json!(id));
                    }
                }
            });
        });
    });

    f.insert("__tab".into(), json!(tab.id()));
    if changed {
        write_stack(f, &stack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neural_filters_ui_resets_and_serializes_stack() {
        let mut fields = Map::new();
        fields.insert("__command".into(), json!(COMMAND));
        assert!(handles(COMMAND));
        assert!(owns(&fields));

        reset(&mut fields);
        let st = read_stack(&fields);
        assert!(st.skin_smoothing.enabled);
        assert!(!st.depth_blur.enabled);
        assert!(!st.photo_restoration.enabled);
        assert_eq!(fields["output"], json!("currentLayer"));
        assert_eq!(fields["__tab"], json!("skin"));

        let mut mod_st = st;
        mod_st.photo_restoration.enabled = true;
        mod_st.landscape_mixer.enabled = true;
        write_stack(&mut fields, &mod_st);
        let roundtrip = read_stack(&fields);
        assert!(roundtrip.photo_restoration.enabled);
        assert!(roundtrip.landscape_mixer.enabled);
    }
}
