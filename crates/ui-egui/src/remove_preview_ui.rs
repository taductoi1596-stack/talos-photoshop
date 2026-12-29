//! Remove Tool strokes shown with their result: once the stroke being drawn (and, with Remove
//! after each stroke off, the strokes waiting with it) rests for a moment, the removal is computed
//! as a background job ([`talos_photoshop_engine::retouch_cmds::remove_preview`]: the command's own
//! solver, so the preview is what the command makes) and the canvas shows the document with it.
//! Any change of the strokes, the options, the document or the tool cancels the job and starts
//! the wait again. Releasing (or Enter) runs the exact `paint.remove`; the document is untouched
//! until then. Not available on wasm (no threads).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use serde_json::{Value, json};
use talos_photoshop_doc::{DocId, Document};
use talos_photoshop_engine::jobs::JobCtx;

use crate::TalosPhotoshopApp;
use crate::state::Tool;

/// Preview keys: `BASE + n`, one per result shown (see `canvas::display_doc`).
const BASE: u64 = 1 << 48;
/// How long the strokes must stay unchanged before a preview is computed.
const DEBOUNCE_MS: f64 = 150.0;
/// How often a running job is polled for its result.
const POLL_MS: u64 = 40;

struct Running {
    key: String,
    ctx: JobCtx,
    rx: Receiver<talos_photoshop_engine::Result<Document>>,
}

pub(crate) struct RemovePreview {
    doc: DocId,
    revision: u64,
    /// The params the removal has now, and when they last changed (ms).
    key: String,
    since: f64,
    /// Params whose preview failed (nothing to fill from, too large): not tried again.
    failed: Option<String>,
    running: Option<Running>,
    /// The latest finished preview, with the params it shows.
    shown: Option<(String, Arc<Document>)>,
    serial: u64,
}

impl RemovePreview {
    fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.ctx.cancel();
        }
    }
}

impl Drop for RemovePreview {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `paint.remove`'s params for the strokes the tool has now (the waiting ones, then the one being
/// drawn), as the commit builds them; `None` without a stroke to preview.
fn wanted(app: &TalosPhotoshopApp) -> Option<Value> {
    // The model run is too heavy to repeat per debounce: Generative Remove applies on commit only.
    if app.ui.tool != Tool::Remove || cfg!(target_arch = "wasm32") || app.ui.tool_options.remove_generative {
        return None;
    }
    let doc = app.session.active()?.doc.id;
    let mut strokes: Vec<&[[f64; 3]]> = Vec::new();
    if app.remove_pending_doc == Some(doc) {
        strokes.extend(app.remove_pending.iter().map(Vec::as_slice));
    }
    if let Some(d) = app.drag.as_ref().filter(|d| d.tool == Tool::Remove) {
        strokes.push(&d.points);
    }
    strokes.retain(|s| !s.is_empty());
    if strokes.is_empty() {
        return None;
    }
    let mut p = crate::retouch_ui::remove_params(&app.ui.tool_options);
    p["strokes"] = json!(strokes);
    p["target"] = crate::canvas::paint_target(app);
    Some(p)
}

/// The document to show for the removal on document `idx`: with the strokes removed, once their
/// preview has been computed for the current strokes.
pub(crate) fn display_doc(app: &mut TalosPhotoshopApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    if app.session.active_index() != Some(idx) {
        return None;
    }
    step(app, crate::gpu_canvas::now_ms())
}

fn step(app: &mut TalosPhotoshopApp, now: f64) -> Option<(Arc<Document>, u64)> {
    let Some(params) = wanted(app) else {
        app.remove_preview = None;
        return None;
    };
    let st = app.session.active()?;
    let (doc, revision) = (st.doc.id, st.revision);
    let key = params.to_string();
    if app.remove_preview.as_ref().is_some_and(|p| p.doc != doc || p.revision != revision) {
        app.remove_preview = None;
    }
    let p = app.remove_preview.get_or_insert_with(|| RemovePreview {
        doc,
        revision,
        key: String::new(),
        since: now,
        failed: None,
        running: None,
        shown: None,
        serial: 0,
    });
    if p.key != key {
        p.key = key.clone();
        p.since = now;
        // What is computing is already out of date.
        if p.running.as_ref().is_some_and(|r| r.key != key) {
            p.stop();
        }
    }
    if let Some(r) = &p.running {
        match r.rx.try_recv() {
            Ok(result) => {
                let r = p.running.take();
                match (result, r) {
                    (Ok(d), Some(r)) => {
                        // Duotone documents display through their inks.
                        let d = talos_photoshop_engine::mode_cmds::display_document(&d).unwrap_or(d);
                        p.shown = Some((r.key, Arc::new(d)));
                        p.serial += 1;
                    }
                    (Err(error), Some(r)) => {
                        if r.key == key {
                            app.ui.status = error.to_string();
                            app.ui.status_error = true;
                        }
                        p.failed = Some(r.key);
                    }
                    _ => {}
                }
            }
            Err(TryRecvError::Disconnected) => {
                if let Some(r) = p.running.take() {
                    if r.key == key {
                        app.ui.status = tl!("Remove preview stopped before it could finish").into();
                        app.ui.status_error = true;
                    }
                    p.failed = Some(r.key);
                }
            }
            Err(TryRecvError::Empty) => {}
        }
    }
    let settled = now - p.since >= DEBOUNCE_MS;
    let done = p.shown.as_ref().is_some_and(|s| s.0 == key);
    if settled && !done && p.running.is_none() && p.failed.as_deref() != Some(&key) {
        match start(app, &params, key.clone()) {
            Ok(r) => app.remove_preview.as_mut()?.running = Some(r),
            Err(error) => {
                app.ui.status = error;
                app.ui.status_error = true;
                app.remove_preview.as_mut()?.failed = Some(key.clone());
            }
        }
    }
    let p = app.remove_preview.as_ref()?;
    // Only a preview of the strokes as they are now: an older one would show a wrong removal.
    let (_, d) = p.shown.as_ref().filter(|s| s.0 == key)?;
    Some((d.clone(), BASE + p.serial))
}

/// Compute the preview of `params` on a worker thread.
fn start(app: &TalosPhotoshopApp, params: &Value, key: String) -> std::result::Result<Running, String> {
    let job = talos_photoshop_engine::retouch_cmds::remove_preview(&app.session, params).map_err(|error| error.to_string())?;
    let ctx = JobCtx::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = ctx.clone();
    std::thread::Builder::new()
        .name("remove-preview".into())
        .spawn(move || {
            let _ = tx.send(job.run(&worker).map(|(d, _)| d));
        })
        .map_err(|error| format!("could not start Remove preview: {error}"))?;
    Ok(Running { key, ctx, rx })
}

/// Keep frames coming while a preview waits out its debounce or computes.
pub(crate) fn wake(app: &TalosPhotoshopApp, ctx: &egui::Context) {
    let Some(p) = &app.remove_preview else { return };
    if p.running.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(POLL_MS));
    } else if p.shown.as_ref().is_none_or(|s| s.0 != p.key) && p.failed.as_deref() != Some(&p.key) {
        let left = (DEBOUNCE_MS - (crate::gpu_canvas::now_ms() - p.since)).max(1.0);
        ctx.request_repaint_after(std::time::Duration::from_millis(left as u64));
    }
}

/// Whether the canvas shows a preview.
pub(crate) fn showing(app: &TalosPhotoshopApp) -> bool {
    app.remove_preview.as_ref().is_some_and(|p| p.shown.as_ref().is_some_and(|s| s.0 == p.key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{ToolEvent, tool_event};

    fn grey(d: &Document, x: i32, y: i32) -> bool {
        d.layers[0].surface().unwrap().rgba(x, y)[0] > 0.4
    }

    fn app_with_line() -> TalosPhotoshopApp {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 100, "height": 60})).unwrap();
        app.run("paint.pencil", json!({"points": [[0, 30], [100, 30]], "size": 200, "color": "#808080"})).unwrap();
        app.run("paint.pencil", json!({"points": [[30, 20], [30, 40]], "size": 4, "color": "#000000"})).unwrap();
        app.ui.tool = Tool::Remove;
        app
    }

    fn settle(app: &mut TalosPhotoshopApp, mut now: f64) -> (Option<(Arc<Document>, u64)>, f64) {
        let mut shown = step(app, now);
        for _ in 0..800 {
            if shown.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            now += 10.0;
            shown = step(app, now);
        }
        (shown, now)
    }

    #[test]
    fn the_stroke_previews_the_removal_after_it_rests_and_never_touches_the_document() {
        let mut app = app_with_line();
        let m = egui::Modifiers::NONE;
        let steps = app.session.active().unwrap().history.past_len();
        assert!(step(&mut app, 0.0).is_none() && app.remove_preview.is_none(), "nothing before a stroke");
        tool_event(&mut app, ToolEvent::Down { x: 30.0, y: 18.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 30.0, y: 42.0, pressure: 1.0 }, m);
        // Still moving: the wait starts and nothing is computed or shown yet.
        assert!(step(&mut app, 1000.0).is_none());
        assert!(step(&mut app, 1000.0 + DEBOUNCE_MS / 2.0).is_none() && app.remove_preview.as_ref().unwrap().running.is_none());
        let (shown, now) = settle(&mut app, 1000.0 + DEBOUNCE_MS);
        let (preview, key) = shown.expect("a preview once the stroke rested");
        assert!(key >= BASE && showing(&app));
        assert!(grey(&preview, 30, 30), "the preview shows the line removed");
        let doc = app.session.active().unwrap().doc.clone();
        assert!(!grey(&doc, 30, 30), "the document is untouched");
        assert_eq!(app.session.active().unwrap().history.past_len(), steps);
        // The preview is the exact command result.
        tool_event(&mut app, ToolEvent::Up { x: 30.0, y: 42.0 }, m);
        assert!(step(&mut app, now + 10.0).is_none() && app.remove_preview.is_none(), "the commit drops the preview");
        let after = app.session.active().unwrap().doc.layers[0].surface().unwrap().read_region(talos_photoshop_geom::Rect::new(0, 0, 100, 60));
        assert_eq!(after, preview.layers[0].surface().unwrap().read_region(talos_photoshop_geom::Rect::new(0, 0, 100, 60)));
    }

    #[test]
    fn moving_on_or_changing_the_tool_or_document_drops_the_preview() {
        let mut app = app_with_line();
        let m = egui::Modifiers::NONE;
        tool_event(&mut app, ToolEvent::Down { x: 30.0, y: 18.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 30.0, y: 42.0, pressure: 1.0 }, m);
        let (shown, now) = settle(&mut app, 0.0);
        assert!(shown.is_some());
        tool_event(&mut app, ToolEvent::Move { x: 31.0, y: 44.0, pressure: 1.0 }, m);
        assert!(step(&mut app, now + 5.0).is_none() && !showing(&app), "stale preview hidden at once");
        let (shown, now) = settle(&mut app, now + 10.0);
        assert!(shown.is_some());
        // A document change invalidates it.
        app.run("paint.pencil", json!({"points": [[80, 5], [90, 5]], "size": 2, "color": "#ffffff"})).unwrap();
        assert!(step(&mut app, now + 5.0).is_none() && !showing(&app));
        // A tool change drops it.
        app.ui.tool = Tool::Blur;
        assert!(step(&mut app, now + 10.0).is_none() && app.remove_preview.is_none());
    }

    #[test]
    fn generative_remove_has_no_live_preview_and_never_touches_pixels() {
        let mut app = app_with_line();
        let m = egui::Modifiers::NONE;
        tool_event(&mut app, ToolEvent::Down { x: 30.0, y: 18.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 30.0, y: 42.0, pressure: 1.0 }, m);
        assert!(wanted(&app).is_some());
        app.ui.tool_options.remove_generative = true;
        assert!(wanted(&app).is_none(), "the model only runs when the stroke is committed");
        assert!(step(&mut app, DEBOUNCE_MS + 1.0).is_none());
        assert!(!grey(&app.session.active().expect("document").doc, 30, 30));
    }

    #[test]
    fn waiting_strokes_preview_together_and_a_failing_preview_is_not_retried() {
        let mut app = app_with_line();
        app.ui.tool_options.remove_after_each_stroke = false;
        let m = egui::Modifiers::NONE;
        for x in [28.0, 32.0] {
            tool_event(&mut app, ToolEvent::Down { x, y: 18.0, pressure: 1.0 }, m);
            tool_event(&mut app, ToolEvent::Move { x, y: 42.0, pressure: 1.0 }, m);
            tool_event(&mut app, ToolEvent::Up { x, y: 42.0 }, m);
        }
        assert_eq!(app.remove_pending.len(), 2);
        let p = wanted(&app).unwrap();
        assert_eq!(p["strokes"].as_array().map(Vec::len), Some(2), "both waiting strokes in one removal");
        let (shown, now) = settle(&mut app, 0.0);
        let (preview, _) = shown.expect("the waiting strokes preview together");
        assert!(grey(&preview, 30, 30) && !grey(&app.session.active().unwrap().doc, 30, 30));
        // Esc drops the strokes and the preview.
        crate::retouch_ui::remove_pending_cancel(&mut app);
        assert!(step(&mut app, now + 1.0).is_none() && app.remove_preview.is_none());
        // A stroke that covers the whole canvas has nothing to fill from: tried once.
        app.ui.tool_options.remove_after_each_stroke = true;
        app.run("tools.setBrush", json!({"brush": {"size": 3000}})).unwrap();
        tool_event(&mut app, ToolEvent::Down { x: 50.0, y: 30.0, pressure: 1.0 }, m);
        assert!(step(&mut app, 0.0).is_none());
        for i in 0..800 {
            assert!(step(&mut app, DEBOUNCE_MS + 1.0 + f64::from(i)).is_none());
            if app.remove_preview.as_ref().is_some_and(|p| p.failed.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let p = app.remove_preview.as_ref().unwrap();
        assert!(p.running.is_none() && p.failed.as_deref() == Some(p.key.as_str()));
    }
}
