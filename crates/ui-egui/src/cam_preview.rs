//! Content-Aware Move drags and its Transform On Drop box shown with the result: once the pointer
//! (or the box) rests for a moment, the move is computed as a background job
//! ([`talos_photoshop_engine::retouch_cmds::content_aware_move_preview`]: a smaller sampling window than
//! the command; a selection too large for that streams coarse-to-fine frames from
//! [`talos_photoshop_engine::retouch_cmds::content_aware_move_progressive_preview`]) and the canvas shows
//! the document with it, each finer frame replacing the last. Any change of
//! the offset, scale or rotation cancels the job and starts the wait again, so the UI never waits
//! for the blend. Releasing (or Enter) runs the exact `paint.contentAwareMove`; the document is
//! untouched until then. Not available on wasm (no threads).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use serde_json::Value;
use talos_photoshop_doc::{DocId, Document};
use talos_photoshop_engine::jobs::JobCtx;

use crate::TalosPhotoshopApp;
use crate::state::Tool;

/// Preview keys: `BASE + n`, one per result shown (see `canvas::display_doc`).
const BASE: u64 = 1 << 45;
/// How long the move must stay unchanged before a preview is computed.
const DEBOUNCE_MS: f64 = 150.0;
/// How often a running job is polled for its result.
const POLL_MS: u64 = 40;

/// What a preview worker sends: each frame (the last one is the finest), then how it ended.
enum Msg {
    Frame(Box<Document>),
    Done(talos_photoshop_engine::Result<()>),
}

struct Running {
    key: String,
    ctx: JobCtx,
    rx: Receiver<Msg>,
}

pub(crate) struct CamPreview {
    doc: DocId,
    revision: u64,
    /// The params the move has now, and when they last changed (ms).
    key: String,
    since: f64,
    /// Params whose preview failed (too large a selection, say): not tried again.
    failed: Option<String>,
    running: Option<Running>,
    /// The latest finished preview, with the params it shows.
    shown: Option<(String, Arc<Document>)>,
    serial: u64,
    /// Frames received for the current params (a progressive preview sends several).
    frames: u32,
}

impl CamPreview {
    fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.ctx.cancel();
        }
    }
}

impl Drop for CamPreview {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `paint.contentAwareMove`'s params for what the pointer or the box has now; `None` without a
/// move to preview.
fn wanted(app: &mut TalosPhotoshopApp) -> Option<Value> {
    if app.ui.tool != Tool::ContentAwareMove || cfg!(target_arch = "wasm32") {
        return None;
    }
    if let Some(t) = &app.ui.cam_transform {
        let place = crate::cam_transform::placement(t)?;
        if place.offset == [0, 0] && place.is_plain_move() {
            return None;
        }
        return Some(crate::cam_transform::params(app, &place));
    }
    let d = app.drag.as_ref().filter(|d| d.tool == Tool::ContentAwareMove)?;
    let (start, mods) = (d.start, d.modifiers);
    let end = d.points.last().map_or(start, |p| [p[0], p[1]]);
    if !crate::retouch_ui::patch_drags_selection(app, start, mods) {
        return None;
    }
    let off = crate::retouch_ui::patch_offset(app, start, end);
    (off != [0, 0]).then(|| crate::retouch_ui::content_aware_move_params(app, off.map(i64::from)))
}

/// The document to show for the move on document `idx`: with the move applied, once its preview
/// has been computed for the current offset and transform.
pub(crate) fn display_doc(app: &mut TalosPhotoshopApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    if app.session.active_index() != Some(idx) {
        return None;
    }
    step(app, crate::gpu_canvas::now_ms())
}

fn step(app: &mut TalosPhotoshopApp, now: f64) -> Option<(Arc<Document>, u64)> {
    let Some(params) = wanted(app) else {
        app.cam_preview = None;
        return None;
    };
    let st = app.session.active()?;
    let (doc, revision) = (st.doc.id, st.revision);
    let key = params.to_string();
    if app.cam_preview.as_ref().is_some_and(|p| p.doc != doc || p.revision != revision) {
        app.cam_preview = None;
    }
    let p = app.cam_preview.get_or_insert_with(|| CamPreview {
        doc,
        revision,
        key: String::new(),
        since: now,
        failed: None,
        running: None,
        shown: None,
        serial: 0,
        frames: 0,
    });
    if p.key != key {
        p.key = key.clone();
        p.since = now;
        p.frames = 0;
        // What is computing is already out of date.
        if p.running.as_ref().is_some_and(|r| r.key != key) {
            p.stop();
        }
    }
    let mut ended = None;
    if let Some(r) = &p.running {
        loop {
            match r.rx.try_recv() {
                Ok(Msg::Frame(d)) => {
                    // Duotone documents display through their inks.
                    let d = talos_photoshop_engine::mode_cmds::display_document(&d).unwrap_or(*d);
                    p.shown = Some((r.key.clone(), Arc::new(d)));
                    p.serial += 1;
                    p.frames += 1;
                }
                Ok(Msg::Done(result)) => {
                    ended = Some(result.is_ok());
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    ended = Some(false);
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
    }
    if let Some(ok) = ended {
        let r = p.running.take();
        if let (false, Some(r)) = (ok, r) {
            p.failed = Some(r.key);
        }
    }
    let settled = now - p.since >= DEBOUNCE_MS;
    let done = p.shown.as_ref().is_some_and(|s| s.0 == key);
    if settled && !done && p.running.is_none() && p.failed.as_deref() != Some(&key) {
        match start(app, &params, key.clone()) {
            Some(r) => app.cam_preview.as_mut()?.running = Some(r),
            None => app.cam_preview.as_mut()?.failed = Some(key.clone()),
        }
    }
    let p = app.cam_preview.as_ref()?;
    // Only a preview of the move as it is now: an older one would show a wrong place.
    let (_, d) = p.shown.as_ref().filter(|s| s.0 == key)?;
    Some((d.clone(), BASE + p.serial))
}

/// Compute the preview of `params` on a worker thread.
fn start(app: &TalosPhotoshopApp, params: &Value, key: String) -> Option<Running> {
    // The plain preview for a small selection; a larger one streams frames, coarse to fine.
    let job = match talos_photoshop_engine::retouch_cmds::content_aware_move_preview(&app.session, params) {
        Ok(job) => job,
        Err(_) => talos_photoshop_engine::retouch_cmds::content_aware_move_progressive_preview(&app.session, params).ok()?,
    };
    let ctx = JobCtx::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = ctx.clone();
    std::thread::Builder::new()
        .name("cam-preview".into())
        .spawn(move || {
            let result = job.run_progressive(&worker, |_, d, _| {
                let _ = tx.send(Msg::Frame(Box::new(d)));
            });
            let _ = tx.send(Msg::Done(result));
        })
        .ok()?;
    Some(Running { key, ctx, rx })
}

/// Keep frames coming while a preview waits out its debounce or computes.
pub(crate) fn wake(app: &TalosPhotoshopApp, ctx: &egui::Context) {
    let Some(p) = &app.cam_preview else { return };
    if p.running.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(POLL_MS));
    } else if p.shown.as_ref().is_none_or(|s| s.0 != p.key) && p.failed.as_deref() != Some(&p.key) {
        let left = (DEBOUNCE_MS - (crate::gpu_canvas::now_ms() - p.since)).max(1.0);
        ctx.request_repaint_after(std::time::Duration::from_millis(left as u64));
    }
}

/// Whether the canvas shows a preview.
pub(crate) fn showing(app: &TalosPhotoshopApp) -> bool {
    app.cam_preview.as_ref().is_some_and(|p| p.shown.as_ref().is_some_and(|s| s.0 == p.key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{ToolEvent, tool_event};
    use serde_json::json;

    fn blue(d: &Document, x: i32, y: i32) -> bool {
        d.layers[0].surface().unwrap().rgba(x, y)[0] < 0.5
    }

    #[test]
    fn the_drag_previews_the_move_after_it_rests_and_never_touches_the_document() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 100, "height": 60})).unwrap();
        app.run("paint.pencil", json!({"points": [[16, 30], [28, 30]], "size": 4, "color": "#0000ff"})).unwrap();
        app.run("select.lasso", json!({"points": [[6, 14], [38, 14], [38, 46], [6, 46]]})).unwrap();
        app.ui.tool = Tool::ContentAwareMove;
        let m = egui::Modifiers::NONE;
        let steps = app.session.active().unwrap().history.past_len();

        // Nothing to preview before the patch moves.
        tool_event(&mut app, ToolEvent::Down { x: 22.0, y: 30.0, pressure: 1.0 }, m);
        assert!(step(&mut app, 0.0).is_none() && app.cam_preview.is_none());
        tool_event(&mut app, ToolEvent::Move { x: 72.0, y: 30.0, pressure: 1.0 }, m);
        // Still moving: the wait starts and nothing is computed or shown yet.
        assert!(step(&mut app, 1000.0).is_none());
        assert!(step(&mut app, 1000.0 + DEBOUNCE_MS / 2.0).is_none() && app.cam_preview.as_ref().unwrap().running.is_none());
        // At rest: the job runs, off this thread, and its result shows once it arrives.
        let mut now = 1000.0 + DEBOUNCE_MS;
        let mut shown = step(&mut app, now);
        for _ in 0..600 {
            if shown.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            now += 10.0;
            shown = step(&mut app, now);
        }
        let (preview, key) = shown.expect("a preview once the pointer rested");
        assert!(key > BASE && showing(&app));
        assert!(blue(&preview, 72, 30) && !blue(&preview, 22, 30), "the preview shows the move");
        let doc = app.session.active().unwrap().doc.clone();
        assert!(blue(&doc, 22, 30) && !blue(&doc, 72, 30), "the document is untouched");
        assert_eq!(app.session.active().unwrap().history.past_len(), steps);

        // Moving on drops the stale preview at once and cancels what is not shown yet.
        tool_event(&mut app, ToolEvent::Move { x: 60.0, y: 30.0, pressure: 1.0 }, m);
        assert!(step(&mut app, now + 5.0).is_none() && !showing(&app));
        // Release commits the exact move; the preview is gone.
        tool_event(&mut app, ToolEvent::Up { x: 60.0, y: 30.0 }, m);
        assert!(step(&mut app, now + 10.0).is_none() && app.cam_preview.is_none());
    }

    #[test]
    fn the_transform_on_drop_box_previews_the_dropped_patch() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 100, "height": 60})).unwrap();
        app.run("paint.pencil", json!({"points": [[16, 30], [28, 30]], "size": 4, "color": "#0000ff"})).unwrap();
        app.run("select.lasso", json!({"points": [[6, 14], [38, 14], [38, 46], [6, 46]]})).unwrap();
        app.ui.tool = Tool::ContentAwareMove;
        app.ui.tool_options.cam_transform_on_drop = true;
        let m = egui::Modifiers::NONE;
        tool_event(&mut app, ToolEvent::Down { x: 22.0, y: 30.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 72.0, y: 30.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Up { x: 72.0, y: 30.0 }, m);
        assert!(crate::cam_transform::active(&app));
        let (mut now, mut shown) = (0.0, step(&mut app, 0.0));
        for _ in 0..800 {
            if shown.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            now += 10.0;
            shown = step(&mut app, now);
        }
        let (preview, _) = shown.expect("the box shows the result");
        assert!(blue(&preview, 72, 30) && !blue(&preview, 22, 30));
        // Cancelling the box drops the preview.
        crate::cam_transform::cancel(&mut app);
        assert!(step(&mut app, now + 1.0).is_none() && app.cam_preview.is_none());
    }

    #[test]
    fn a_selection_too_large_for_the_plain_preview_streams_progressive_frames() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 600, "height": 400})).unwrap();
        app.run("select.rect", json!({"x": 10, "y": 10, "width": 300, "height": 300})).unwrap();
        assert!(talos_photoshop_engine::retouch_cmds::content_aware_move_preview(&app.session, &json!({"offset": [200, 0]})).is_err());
        let steps =
            talos_photoshop_engine::retouch_cmds::content_aware_move_progressive_preview(&app.session, &json!({"offset": [200, 0]})).unwrap().steps().len();
        assert!(steps >= 2);
        app.ui.tool = Tool::ContentAwareMove;
        let m = egui::Modifiers::NONE;
        tool_event(&mut app, ToolEvent::Down { x: 100.0, y: 100.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 300.0, y: 100.0, pressure: 1.0 }, m);
        assert!(step(&mut app, 0.0).is_none());
        let (mut now, mut serials) = (DEBOUNCE_MS + 1.0, Vec::new());
        for _ in 0..6000 {
            if let Some((_, serial)) = step(&mut app, now).filter(|(_, s)| serials.last() != Some(s)) {
                serials.push(serial);
            }
            if app.cam_preview.as_ref().is_some_and(|p| p.running.is_none()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            now += 5.0;
        }
        let p = app.cam_preview.as_ref().unwrap();
        assert!(p.failed.is_none() && p.running.is_none(), "the job finished");
        assert_eq!(p.frames as usize, steps, "every frame was received");
        assert!(step(&mut app, now).is_some() && showing(&app), "the final frame shows");
        assert!(serials.iter().all(|s| *s > BASE) && serials.windows(2).all(|w| w[0] < w[1]));
        // The document is untouched, and moving on drops the frame at once and restarts the count.
        assert_eq!(app.session.active().unwrap().history.past_len(), 1);
        tool_event(&mut app, ToolEvent::Move { x: 280.0, y: 100.0, pressure: 1.0 }, m);
        assert!(step(&mut app, now + 5.0).is_none() && !showing(&app));
        assert_eq!(app.cam_preview.as_ref().unwrap().frames, 0);
    }

    #[test]
    fn a_move_the_command_refuses_is_not_previewed_or_retried() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 4200, "height": 4200})).unwrap();
        // Past what the command itself takes (16 Mpx), so no preview either.
        app.run("select.rect", json!({"x": 0, "y": 0, "width": 4100, "height": 4100})).unwrap();
        app.ui.tool = Tool::ContentAwareMove;
        let m = egui::Modifiers::NONE;
        tool_event(&mut app, ToolEvent::Down { x: 100.0, y: 100.0, pressure: 1.0 }, m);
        tool_event(&mut app, ToolEvent::Move { x: 140.0, y: 100.0, pressure: 1.0 }, m);
        assert!(step(&mut app, 0.0).is_none());
        assert!(step(&mut app, DEBOUNCE_MS + 1.0).is_none());
        let p = app.cam_preview.as_ref().unwrap();
        assert!(p.running.is_none() && p.failed.as_deref() == Some(p.key.as_str()));
    }
}
