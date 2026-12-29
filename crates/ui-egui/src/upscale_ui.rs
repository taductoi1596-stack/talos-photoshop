//! Interactive Generative Upscale dialog (`image.generativeUpscale`) with 2x / 3x / 4x quick
//! presets, target dimension preview, local engine selector (`Auto`, `Local Super-Res / ONNX`),
//! JPEG deblocking, sharpening, and fine detail preservation sliders.

use serde_json::{Map, Value, json};

use crate::TalosPhotoshopApp;

pub const COMMAND: &str = "image.generativeUpscale";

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

pub fn reset(fields: &mut Map<String, Value>) {
    fields.insert("scale".into(), json!(2.0));
    fields.insert("denoiseJpeg".into(), json!(35.0));
    fields.insert("sharpen".into(), json!(40.0));
    fields.insert("preserveDetail".into(), json!(70.0));
    fields.insert("engine".into(), json!("auto"));
}

pub fn init(app: &TalosPhotoshopApp, fields: &mut Map<String, Value>) {
    if let Some(d) = app.session.active() {
        fields.insert("__srcW".into(), json!(d.doc.size.width));
        fields.insert("__srcH".into(), json!(d.doc.size.height));
    }
    if !fields.get("scale").and_then(Value::as_f64).is_some_and(|v| v.is_finite() && (1.0..=4.0).contains(&v)) {
        fields.insert("scale".into(), json!(2.0));
    }
    if !fields.get("denoiseJpeg").and_then(Value::as_f64).is_some_and(f64::is_finite) {
        fields.insert("denoiseJpeg".into(), json!(35.0));
    }
    if !fields.get("sharpen").and_then(Value::as_f64).is_some_and(f64::is_finite) {
        fields.insert("sharpen".into(), json!(40.0));
    }
    if !fields.get("preserveDetail").and_then(Value::as_f64).is_some_and(f64::is_finite) {
        fields.insert("preserveDetail".into(), json!(70.0));
    }
    if !matches!(fields.get("engine").and_then(Value::as_str), Some("auto" | "local")) {
        fields.insert("engine".into(), json!("auto"));
    }
}

pub fn body(app: &TalosPhotoshopApp, ui: &mut egui::Ui, f: &mut Map<String, Value>) {
    let tok = crate::theme::Tokens::get(ui.ctx());
    let (sw, sh) = app
        .session
        .active()
        .map(|d| (d.doc.size.width, d.doc.size.height))
        .unwrap_or_else(|| {
            (
                f.get("__srcW").and_then(Value::as_u64).unwrap_or(1024) as u32,
                f.get("__srcH").and_then(Value::as_u64).unwrap_or(1024) as u32,
            )
        });

    let mut scale = field_f32(f, "scale", 2.0, 1.0, 4.0);
    let mut denoise_jpeg = field_f32(f, "denoiseJpeg", 35.0, 0.0, 100.0);
    let mut sharpen = field_f32(f, "sharpen", 40.0, 0.0, 100.0);
    let mut preserve_detail = field_f32(f, "preserveDetail", 70.0, 0.0, 100.0);
    let current_engine = f
        .get("engine")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "auto" | "local"))
        .unwrap_or("auto")
        .to_string();

    ui.horizontal(|ui| {
        ui.label("Scale:");
        for (factor, lbl) in [(2.0f32, "2x"), (3.0, "3x"), (4.0, "4x")] {
            let active = (scale - factor).abs() < 0.05;
            if crate::widgets::pill_tab(ui, lbl, active).clicked() {
                scale = factor;
                f.insert("scale".into(), json!(factor));
            }
        }
    });

    if crate::widgets::slider_row(ui, "Scale Factor", &mut scale, 1.0..=4.0, "x", None).changed() {
        f.insert("scale".into(), json!((scale * 100.0).round() / 100.0));
    }

    let nw = ((f64::from(sw) * f64::from(scale)).round() as u32).max(1);
    let nh = ((f64::from(sh) * f64::from(scale)).round() as u32).max(1);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(format!("Output Size: {sw} × {sh} px  →  {nw} × {nh} px")).color(tok.text_dim));
    });

    ui.add_space(4.0);
    crate::widgets::hairline(ui);
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.label("AI Engine:");
        for (id, lbl) in [
            ("auto", "Auto (ONNX / Local)"),
            ("local", "Local (ESRGAN / CPU)"),
        ] {
            if crate::widgets::pill_tab(ui, lbl, current_engine == id).clicked() {
                f.insert("engine".into(), json!(id));
            }
        }
    });

    ui.add_space(4.0);
    if crate::widgets::slider_row(ui, "Remove JPEG Noise", &mut denoise_jpeg, 0.0..=100.0, "%", None).changed() {
        f.insert("denoiseJpeg".into(), json!(denoise_jpeg));
    }
    if crate::widgets::slider_row(ui, "Sharpen Details", &mut sharpen, 0.0..=100.0, "%", None).changed() {
        f.insert("sharpen".into(), json!(sharpen));
    }
    if crate::widgets::slider_row(ui, "Preserve Detail", &mut preserve_detail, 0.0..=100.0, "%", None).changed() {
        f.insert("preserveDetail".into(), json!(preserve_detail));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upscale_ui_initializes_and_updates_scale() {
        let mut fields = Map::new();
        fields.insert("__command".into(), json!(COMMAND));
        assert!(handles(COMMAND));
        assert!(owns(&fields));

        reset(&mut fields);
        assert_eq!(fields["scale"], json!(2.0));
        assert_eq!(fields["denoiseJpeg"], json!(35.0));
        assert_eq!(fields["sharpen"], json!(40.0));
        assert_eq!(fields["preserveDetail"], json!(70.0));
        assert_eq!(fields["engine"], json!("auto"));

        fields.insert("engine".into(), json!("cloud"));
        let app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        init(&app, &mut fields);
        assert_eq!(fields["engine"], json!("auto"));
    }
}
