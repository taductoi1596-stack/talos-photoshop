//! Interactive Sky Replacement dialog (`edit.skyReplacement`) with visual sky preset gallery,
//! custom sky image picker, sky transform/color adjustments, edge masking controls, and foreground
//! lighting & color harmonization sliders.

use egui::{Color32, Stroke, vec2};
use talos_photoshop_algo::sky_replace::SkyPreset;
use serde_json::{Map, Value, json};

use crate::TalosPhotoshopApp;

pub const COMMAND: &str = "edit.skyReplacement";

pub fn handles(command: &str) -> bool {
    command == COMMAND
}

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.get("__command").and_then(Value::as_str) == Some(COMMAND)
}

fn field_f32(f: &Map<String, Value>, key: &str, def: f32, lo: f32, hi: f32) -> f32 {
    f.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(def, |v| (v as f32).clamp(lo, hi))
}

fn preset_swatch_colors(preset: SkyPreset) -> (Color32, Color32) {
    match preset {
        SkyPreset::ClearBlue => (Color32::from_rgb(36, 108, 218), Color32::from_rgb(189, 225, 250)),
        SkyPreset::GoldenSunset => (Color32::from_rgb(52, 62, 134), Color32::from_rgb(252, 188, 92)),
        SkyPreset::DramaticStorm => (Color32::from_rgb(34, 41, 56), Color32::from_rgb(112, 122, 140)),
        SkyPreset::Twilight => (Color32::from_rgb(22, 28, 72), Color32::from_rgb(214, 118, 118)),
        SkyPreset::PastelDawn => (Color32::from_rgb(108, 152, 220), Color32::from_rgb(250, 209, 194)),
        SkyPreset::StarryNight => (Color32::from_rgb(6, 10, 28), Color32::from_rgb(38, 54, 92)),
    }
}

pub fn reset(fields: &mut Map<String, Value>) {
    fields.insert("preset".into(), json!("clearBlue"));
    fields.remove("skyImage");
    fields.remove("__skyFileName");
    fields.insert("brightness".into(), json!(0.0));
    fields.insert("temperature".into(), json!(0.0));
    fields.insert("scale".into(), json!(100.0));
    fields.insert("shiftX".into(), json!(0.0));
    fields.insert("shiftY".into(), json!(0.0));
    fields.insert("flip".into(), json!(false));
    fields.insert("shiftEdge".into(), json!(0.0));
    fields.insert("fadeEdge".into(), json!(25.0));
    fields.insert("foregroundLighting".into(), json!(45.0));
    fields.insert("foregroundColor".into(), json!(45.0));
    fields.insert("threshold".into(), json!(50.0));
}

pub fn init(_app: &TalosPhotoshopApp, fields: &mut Map<String, Value>) {
    let valid_preset = fields
        .get("preset")
        .and_then(Value::as_str)
        .is_some_and(|s| SkyPreset::from_id(s).is_some());
    if !valid_preset {
        fields.insert("preset".into(), json!("clearBlue"));
    }
    for (k, d) in [
        ("brightness", 0.0),
        ("temperature", 0.0),
        ("scale", 100.0),
        ("shiftX", 0.0),
        ("shiftY", 0.0),
        ("shiftEdge", 0.0),
        ("fadeEdge", 25.0),
        ("foregroundLighting", 45.0),
        ("foregroundColor", 45.0),
        ("threshold", 50.0),
    ] {
        if !fields.get(k).and_then(Value::as_f64).is_some_and(f64::is_finite) {
            fields.insert(k.into(), json!(d));
        }
    }
    if !fields.get("flip").is_some_and(Value::is_boolean) {
        fields.insert("flip".into(), json!(false));
    }
}

pub fn body(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let tok = crate::theme::Tokens::get(ui.ctx());
    let cur_preset = f
        .get("preset")
        .and_then(Value::as_str)
        .and_then(SkyPreset::from_id)
        .unwrap_or(SkyPreset::ClearBlue);
    let custom_name = f.get("__skyFileName").and_then(Value::as_str).map(str::to_string);
    let has_custom = f
        .get("skyImage")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    ui.label(egui::RichText::new("Sky Presets").font(crate::theme::semibold(12.0)));
    ui.add_space(4.0);
    egui::Grid::new("sky-preset-gallery")
        .num_columns(3)
        .spacing([8.0, 8.0])
        .show(ui, |ui| {
            for (i, preset) in SkyPreset::ALL.iter().enumerate() {
                let selected = !has_custom && cur_preset == *preset;
                let (top_c, bot_c) = preset_swatch_colors(*preset);
                let (rect, resp) = ui.allocate_exact_size(vec2(108.0, 44.0), egui::Sense::click());
                let top_rect = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, rect.center().y));
                let bot_rect = egui::Rect::from_min_max(egui::pos2(rect.min.x, rect.center().y), rect.max);
                ui.painter().rect_filled(top_rect, 4.0, top_c);
                ui.painter().rect_filled(bot_rect, 4.0, bot_c);
                let border = if selected {
                    Stroke::new(2.0, tok.accent)
                } else {
                    Stroke::new(1.0, tok.separator)
                };
                ui.painter().rect_stroke(rect, 4.0, border, egui::StrokeKind::Inside);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    preset.label(),
                    crate::theme::medium(10.5),
                    Color32::WHITE,
                );
                if resp.clicked() {
                    f.insert("preset".into(), json!(preset.id()));
                    f.remove("skyImage");
                    f.remove("__skyFileName");
                }
                if (i + 1) % 3 == 0 {
                    ui.end_row();
                }
            }
        });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui.button("Load Custom Sky…").clicked() {
            let _ = app.pick_file_bytes_filtered(
                &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"],
                |app, name, bytes| {
                    if let Ok(img) = talos_photoshop_codecs::decode(&bytes)
                        && let Ok(png) = talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &Default::default())
                    {
                        let uri = format!("data:image/png;base64,{}", talos_photoshop_paint::tile::b64_encode(&png));
                        if let Some(dialog) = app.ui.dialogs.iter_mut().rev().find(|d| owns(&d.fields)) {
                            dialog.fields.insert("skyImage".into(), json!(uri));
                            dialog.fields.insert("__skyFileName".into(), json!(name));
                        }
                    }
                    Ok(Value::Null)
                },
            );
        }
        if has_custom {
            let label = custom_name.as_deref().unwrap_or("Custom image loaded");
            ui.label(egui::RichText::new(label).color(tok.text_dim));
            if ui.button("Clear").clicked() {
                f.remove("skyImage");
                f.remove("__skyFileName");
            }
        }
    });

    ui.add_space(6.0);
    crate::widgets::hairline(ui);
    ui.add_space(4.0);

    let mut brightness = field_f32(f, "brightness", 0.0, -100.0, 100.0);
    let mut temperature = field_f32(f, "temperature", 0.0, -100.0, 100.0);
    let mut scale = field_f32(f, "scale", 100.0, 50.0, 300.0);
    let mut shift_x = field_f32(f, "shiftX", 0.0, -100.0, 100.0);
    let mut shift_y = field_f32(f, "shiftY", 0.0, -100.0, 100.0);
    let mut flip = f.get("flip").and_then(Value::as_bool).unwrap_or(false);
    let mut shift_edge = field_f32(f, "shiftEdge", 0.0, -100.0, 100.0);
    let mut fade_edge = field_f32(f, "fadeEdge", 25.0, 0.0, 100.0);
    let mut fg_light = field_f32(f, "foregroundLighting", 45.0, 0.0, 100.0);
    let mut fg_color = field_f32(f, "foregroundColor", 45.0, 0.0, 100.0);
    let mut threshold = field_f32(f, "threshold", 50.0, 0.0, 100.0);

    if crate::widgets::slider_row(ui, "Shift Edge", &mut shift_edge, -100.0..=100.0, "%", None).changed() {
        f.insert("shiftEdge".into(), json!(shift_edge));
    }
    if crate::widgets::slider_row(ui, "Fade Edge", &mut fade_edge, 0.0..=100.0, "%", None).changed() {
        f.insert("fadeEdge".into(), json!(fade_edge));
    }
    if crate::widgets::slider_row(ui, "Brightness", &mut brightness, -100.0..=100.0, "%", None).changed() {
        f.insert("brightness".into(), json!(brightness));
    }
    if crate::widgets::slider_row(ui, "Temperature", &mut temperature, -100.0..=100.0, "", None).changed() {
        f.insert("temperature".into(), json!(temperature));
    }
    if crate::widgets::slider_row(ui, "Scale", &mut scale, 50.0..=300.0, "%", None).changed() {
        f.insert("scale".into(), json!(scale));
    }
    if crate::widgets::slider_row(ui, "Horizon Shift X", &mut shift_x, -100.0..=100.0, "%", None).changed() {
        f.insert("shiftX".into(), json!(shift_x));
    }
    if crate::widgets::slider_row(ui, "Horizon Shift Y", &mut shift_y, -100.0..=100.0, "%", None).changed() {
        f.insert("shiftY".into(), json!(shift_y));
    }
    if ui.checkbox(&mut flip, "Flip Sky Horizontally").changed() {
        f.insert("flip".into(), json!(flip));
    }

    ui.add_space(4.0);
    crate::widgets::hairline(ui);
    ui.add_space(4.0);
    ui.label(egui::RichText::new("Foreground Adjustments").font(crate::theme::semibold(12.0)));
    if crate::widgets::slider_row(ui, "Lighting Adjustment", &mut fg_light, 0.0..=100.0, "%", None).changed() {
        f.insert("foregroundLighting".into(), json!(fg_light));
    }
    if crate::widgets::slider_row(ui, "Color Adjustment", &mut fg_color, 0.0..=100.0, "%", None).changed() {
        f.insert("foregroundColor".into(), json!(fg_color));
    }
    if crate::widgets::slider_row(ui, "Sky Sensitivity", &mut threshold, 0.0..=100.0, "%", None).changed() {
        f.insert("threshold".into(), json!(threshold));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sky_ui_initializes_and_resets_defaults() {
        let mut fields = Map::new();
        fields.insert("__command".into(), json!(COMMAND));
        assert!(handles(COMMAND));
        assert!(owns(&fields));

        reset(&mut fields);
        assert_eq!(fields["preset"], json!("clearBlue"));
        assert_eq!(fields["fadeEdge"], json!(25.0));
        assert_eq!(fields["foregroundLighting"], json!(45.0));
        assert_eq!(fields["foregroundColor"], json!(45.0));
        assert_eq!(fields["flip"], json!(false));
    }
}
