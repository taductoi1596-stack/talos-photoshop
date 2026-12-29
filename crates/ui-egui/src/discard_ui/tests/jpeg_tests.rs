//! JPEG Options on Save As and Save a Copy: quality (0..=12), format options (baseline, progressive),
//! scripted `jpegQuality` that skips the prompt, and Cancel dropping the save.

use super::*;
use crate::{FileDialogAnswer, jpeg_options_ui};
use egui::Key;
use std::{cell::RefCell, rc::Rc};

/// Each write: path, and ExportSettings recorded as JSON.
type Writes = Rc<RefCell<Vec<(String, serde_json::Value)>>>;

fn jpeg_app(to: &str) -> (Prompted, Writes) {
    let app = app_with_docs(1);
    let writes: Writes = Rc::default();
    let written = writes.clone();
    let mut app = app;
    app.services.file_dialog = Some(crate::file_dialog::fake(vec![Some(FileDialogAnswer::SaveTo(to.into()))]).0);
    app.services.export = Some(Box::new(|_, _, settings| {
        let val = serde_json::json!({
            "quality": settings.jpeg_quality,
            "progressive": settings.jpeg_progressive,
            "optimized": settings.jpeg_optimized,
        });
        Ok((serde_json::to_vec(&val).unwrap(), Vec::new()))
    }));
    app.services.write = Some(Box::new(move |path, bytes| {
        let val: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        written.borrow_mut().push((path.to_string(), val));
        Ok(())
    }));
    let h = egui_kittest::Harness::builder().with_size(egui::vec2(800.0, 600.0)).build_ui_state(
        |ui, app| {
            show(app, ui.ctx());
            jpeg_options_ui::show(app, ui.ctx());
            app.poll_file_dialog(ui.ctx(), None);
        },
        app,
    );
    TalosPhotoshopApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.ctx.set_os(egui::os::OperatingSystem::Windows);
    (h, writes)
}

#[test]
fn save_as_to_a_jpeg_asks_for_jpeg_options() {
    let (mut h, writes) = jpeg_app("out.jpg");
    h.state_mut().save_as(Some("photo.jpg".into())).unwrap();
    h.run_steps(2);

    // Prompt is up with default quality 8 (High) and baseline format.
    assert!(h.state().jpeg_options.is_some());
    let prompt = h.state().jpeg_options.as_ref().unwrap();
    assert_eq!(prompt.quality, 8);
    assert!(!prompt.copy);
    assert_eq!(prompt.path, "photo.jpg");
    assert!(writes.borrow().is_empty(), "nothing written before answer");

    // Press Enter to confirm.
    h.key_press(Key::Enter);
    h.run_steps(3);

    assert_eq!(writes.borrow().len(), 1);
    assert_eq!(writes.borrow()[0].0, "photo.jpg");
    // Quality 8 maps to 80 (quality_12_to_100(8)).
    assert_eq!(writes.borrow()[0].1["quality"], 80);
    assert_eq!(writes.borrow()[0].1["progressive"], false);
    assert!(h.state().jpeg_options.is_none());
    assert_eq!(h.state().session.active().unwrap().path.as_deref(), Some("photo.jpg"));
}

#[test]
fn save_as_jpeg_with_params_skips_prompt() {
    let (mut h, writes) = jpeg_app("photo.jpg");
    let ctx = egui::Context::default();
    crate::menus::invoke(
        h.state_mut(),
        &ctx,
        "file.saveAs",
        serde_json::json!({"path": "quick.jpg", "jpegQuality": 10, "jpegFormat": "progressive", "jpegScans": 4}),
    )
    .unwrap();
    h.run_steps(2);

    // Prompt is skipped when parameters are explicit.
    assert!(h.state().jpeg_options.is_none());
    assert_eq!(writes.borrow().len(), 1);
    assert_eq!(writes.borrow()[0].0, "quick.jpg");
    // Quality 10 maps to 90.
    assert_eq!(writes.borrow()[0].1["quality"], 90);
    assert_eq!(writes.borrow()[0].1["progressive"], true);
}

#[test]
fn save_as_jpeg_cancel_drops_save() {
    let (mut h, writes) = jpeg_app("cancel.jpg");
    h.state_mut().save_as(Some("cancel.jpg".into())).unwrap();
    h.run_steps(2);
    assert!(h.state().jpeg_options.is_some());

    // Press Escape to cancel.
    h.key_press(Key::Escape);
    h.run_steps(2);

    assert!(h.state().jpeg_options.is_none());
    assert!(writes.borrow().is_empty(), "cancelled save writes nothing");
}

#[test]
fn save_a_copy_to_jpeg_opens_prompt_and_keeps_document_identity() {
    let (mut h, writes) = jpeg_app("copy.jpg");
    let ctx = egui::Context::default();
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveACopy", serde_json::json!({})).unwrap();
    h.run_steps(2);

    assert!(h.state().jpeg_options.is_some());
    let prompt = h.state().jpeg_options.as_ref().unwrap();
    assert!(prompt.copy, "Save a Copy marks copy = true");
    assert_eq!(prompt.path, "copy.jpg");

    h.key_press(Key::Enter);
    h.run_steps(3);

    assert_eq!(writes.borrow().len(), 1);
    assert_eq!(writes.borrow()[0].0, "copy.jpg");
    assert!(h.state().jpeg_options.is_none());
    // Document keeps original untitled name, not copy.jpg.
    assert_ne!(h.state().session.active().unwrap().path.as_deref(), Some("copy.jpg"));
}

