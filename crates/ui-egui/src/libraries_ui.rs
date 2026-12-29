//! Window › Libraries (`window.panel.libraries`, `FILE-215-21`): Local Creative Libraries panel
//! for storing and placing reusable colours, patterns, images, and layers as **Linked** Smart
//! Objects or independent **Copies**. All actions route through engine `libraries.*` commands.

use std::collections::HashMap;

use egui::{Color32, ColorImage, CornerRadius, RichText, Stroke, TextureHandle, TextureOptions, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use talos_photoshop_engine::libraries_cmds::LibraryItemKind;

use crate::TalosPhotoshopApp;
use crate::theme::Tokens;

pub const WINDOW_ID: &str = "window.panel.libraries";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrariesUiState {
    pub new_library_name: String,
    pub filter_text: String,
}

fn thumb_cache(ctx: &egui::Context) -> std::sync::Arc<std::sync::Mutex<HashMap<(String, u64), TextureHandle>>> {
    let id = egui::Id::new("libraries_thumb_cache");
    ctx.data_mut(|d| d.get_temp_mut_or_default::<std::sync::Arc<std::sync::Mutex<HashMap<(String, u64), TextureHandle>>>>(id).clone())
}

fn get_or_build_thumb(ctx: &egui::Context, item_id: &str, revision: u64, png_b64: Option<&str>) -> Option<TextureHandle> {
    let cache = thumb_cache(ctx);
    let key = (item_id.to_string(), revision);
    if let Ok(guard) = cache.lock()
        && let Some(h) = guard.get(&key)
    {
        return Some(h.clone());
    }
    let b64 = png_b64?;
    let raw = talos_photoshop_paint::tile::b64_decode(b64)?;
    let img = talos_photoshop_codecs::decode(&raw).ok()?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let rgba8 = img.to_rgba8();
    let ci = ColorImage::from_rgba_unmultiplied([w, h], &rgba8);
    let tex = ctx.load_texture(format!("lib_thumb_{item_id}_{revision}"), ci, TextureOptions::LINEAR);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 256 {
            guard.clear();
        }
        guard.insert(key, tex.clone());
    }
    Some(tex)
}

pub fn handles(id: &str) -> bool {
    matches!(id, WINDOW_ID | "libraries.importImageDialog")
}

pub fn checked(app: &TalosPhotoshopApp, id: &str) -> Option<bool> {
    (id == WINDOW_ID).then_some(app.ui.panels.libraries)
}

pub fn menu(app: &mut TalosPhotoshopApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
    if id == WINDOW_ID {
        let want = params.get("show").and_then(Value::as_bool);
        app.ui.panels.libraries = want.unwrap_or(!app.ui.panels.libraries);
        return Some(Ok(json!({ "open": app.ui.panels.libraries })));
    }
    if id == "libraries.importImageDialog" {
        let lib_id = params.get("libraryId").and_then(Value::as_str).map(ToString::to_string);
        let kind = params.get("kind").and_then(Value::as_str).unwrap_or("image").to_string();
        return Some(app.pick_file_bytes_filtered(&["png", "jpg", "jpeg", "webp"], move |app, name, bytes| {
            let b64 = talos_photoshop_paint::tile::b64_encode(&bytes);
            let stem = crate::file_open::display_name(&name);
            let mut arg = json!({ "name": stem, "pngB64": b64, "kind": kind });
            if let Some(lid) = &lib_id {
                arg["libraryId"] = json!(lid);
            }
            app.run("libraries.importImage", arg)
        }));
    }
    None
}

pub fn window(app: &mut TalosPhotoshopApp, ctx: &egui::Context) {
    if !app.ui.panels.libraries {
        return;
    }
    let t = Tokens::get(ctx);
    let have_doc = app.session.active().is_some();
    let have_layer = app.session.active().and_then(|s| s.active_layer).is_some();
    let libraries = app.session.libraries.libraries.clone();
    let active_idx = app.session.libraries.active_library_index();
    let active_lib = active_idx.and_then(|i| libraries.get(i)).cloned();
    let multi_lib = libraries.len() > 1;
    let mut new_name_buf = app.ui.libraries_ui.new_library_name.clone();
    let mut pending_cmd: Option<(&'static str, Value)> = None;

    crate::analysis_ui::panel_window(app, ctx, "libraries", tl!("Libraries"), vec2(260.0, 120.0), 310.0, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(tl!("Libraries")).strong().color(t.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::icons::button(ui, "x", 20.0, false, tl!("Close")).clicked() {
                    pending_cmd = Some((WINDOW_ID, json!({ "show": false })));
                }
            });
        });
        ui.separator();

        // Library selector + New / Delete
        ui.horizontal(|ui| {
            let sel_label = active_lib.as_ref().map(|l| l.name.as_str()).unwrap_or("My Library");
            egui::ComboBox::from_id_salt("libraries_selector").selected_text(sel_label).width(150.0).show_ui(ui, |ui| {
                for lib in &libraries {
                    let is_sel = active_lib.as_ref().is_some_and(|a| a.id == lib.id);
                    if ui.selectable_label(is_sel, &lib.name).clicked() {
                        pending_cmd = Some(("libraries.select", json!({ "libraryId": lib.id })));
                    }
                }
            });
            if ui.button(tl!("New…")).clicked() {
                let name = if new_name_buf.trim().is_empty() { format!("Library {}", libraries.len() + 1) } else { new_name_buf.trim().to_string() };
                new_name_buf.clear();
                pending_cmd = Some(("libraries.create", json!({ "name": name })));
            }
            if multi_lib
                && let Some(lib) = &active_lib
                && ui.button(tl!("Delete")).clicked()
            {
                pending_cmd = Some(("libraries.delete", json!({ "libraryId": lib.id })));
            }
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tl!("New Name:")).size(11.0).color(t.text_dim));
            ui.add(egui::TextEdit::singleline(&mut new_name_buf).hint_text(tl!("Brand / Campaign...")).desired_width(190.0));
        });

        ui.add_space(4.0);
        // Capture actions
        ui.horizontal_wrapped(|ui| {
            if ui.button(tl!("+ Color")).clicked() {
                pending_cmd = Some(("libraries.addColor", json!({})));
            }
            if ui.add_enabled(have_layer, egui::Button::new(tl!("+ Layer"))).clicked() {
                pending_cmd = Some(("libraries.addActiveLayer", json!({ "kind": "layer" })));
            }
            if ui.add_enabled(have_layer, egui::Button::new(tl!("+ Pattern"))).clicked() {
                pending_cmd = Some(("libraries.addActiveLayer", json!({ "kind": "pattern" })));
            }
            if ui.button(tl!("+ Image…")).clicked() {
                pending_cmd = Some(("libraries.importImageDialog", json!({ "kind": "image" })));
            }
        });

        ui.separator();

        if let Some(lib) = &active_lib {
            if lib.items.is_empty() {
                ui.add_space(8.0);
                ui.weak(tl!("Empty library. Capture a color, active layer, pattern, or import an image above."));
            } else {
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    for item in &lib.items {
                        ui.horizontal(|ui| {
                            match item.kind {
                                LibraryItemKind::Color => {
                                    let rgba = item.color.unwrap_or([0.0, 0.0, 0.0, 1.0]);
                                    let c = Color32::from_rgba_unmultiplied(
                                        (rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                                        (rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                                        (rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                                        255,
                                    );
                                    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), egui::Sense::hover());
                                    ui.painter().rect_filled(rect, CornerRadius::same(4), c);
                                    ui.painter().rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
                                }
                                LibraryItemKind::Pattern | LibraryItemKind::Image | LibraryItemKind::Layer => {
                                    if let Some(tex) = get_or_build_thumb(ctx, &item.id, item.revision, item.png_b64.as_deref()) {
                                        ui.add(egui::Image::new((tex.id(), vec2(26.0, 26.0))));
                                    } else {
                                        let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), egui::Sense::hover());
                                        ui.painter().rect_filled(rect, CornerRadius::same(4), t.field);
                                    }
                                }
                            }
                            ui.vertical(|ui| {
                                ui.set_min_width(110.0);
                                ui.label(RichText::new(&item.name).size(12.0).color(t.text));
                                let meta = if item.kind == LibraryItemKind::Color {
                                    tl!("Color").to_string()
                                } else {
                                    format!("{} · {}×{}", item.kind.as_str(), item.width, item.height)
                                };
                                ui.label(RichText::new(meta).size(10.0).color(t.text_dim));
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text(tl!("Remove")).clicked() {
                                    pending_cmd = Some(("libraries.removeItem", json!({ "libraryId": lib.id, "itemId": item.id })));
                                }
                                if ui.add_enabled(have_doc, egui::Button::new(tl!("Copy")).small()).clicked() {
                                    pending_cmd = Some(("libraries.place", json!({ "libraryId": lib.id, "itemId": item.id, "mode": "copy" })));
                                }
                                if ui.add_enabled(have_doc, egui::Button::new(tl!("Link")).small()).clicked() {
                                    pending_cmd = Some(("libraries.place", json!({ "libraryId": lib.id, "itemId": item.id, "mode": "linked" })));
                                }
                            });
                        });
                        ui.add_space(2.0);
                    }
                });
            }
        }

        ui.separator();
        ui.horizontal(|ui| {
            if ui.add_enabled(have_doc, egui::Button::new(tl!("Sync Linked"))).clicked() {
                pending_cmd = Some(("libraries.syncLinked", json!({})));
            }
        });
    });

    app.ui.libraries_ui.new_library_name = new_name_buf;
    if let Some((cmd, params)) = pending_cmd {
        let _ = crate::menus::invoke(app, ctx, cmd, params);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libraries_menu_toggles_and_places_via_ui() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 24, "height": 24})).unwrap();
        let ctx = egui::Context::default();
        assert_eq!(checked(&app, WINDOW_ID), Some(false));
        crate::menus::invoke(&mut app, &ctx, WINDOW_ID, Value::Null).unwrap();
        assert_eq!(checked(&app, WINDOW_ID), Some(true));
        crate::menus::invoke(&mut app, &ctx, "libraries.addColor", json!({"name": "Accent", "rgba": [0.2, 0.6, 0.9, 1.0]})).unwrap();
        assert_eq!(app.session.libraries.libraries[0].items.len(), 1);
    }
}
