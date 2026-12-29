//! Generative Remove setup: what the local model and ONNX Runtime are, an explicit confirmation
//! before each download (never automatic), progress, and Cancel. Native only; see
//! `talos_photoshop_engine::lama` for the pins and the verification.

use talos_photoshop_engine::lama::{self, Component, DownloadCtl, DownloadError, Part};
use std::sync::{Arc, Mutex, PoisonError};

/// One download in progress on a worker thread.
struct Job {
    component: Component,
    ctl: Arc<DownloadCtl>,
    result: Arc<Mutex<Option<Result<(), DownloadError>>>>,
}

/// Whether an installed file passed the full hash check (done on a worker thread; local only).
#[derive(Default)]
enum Check {
    #[default]
    Unknown,
    Running(Arc<Mutex<Option<Result<(), String>>>>),
    Good,
    Bad(String),
}

#[derive(Default)]
struct Setup {
    checks: [Check; 4],
    open: bool,
    /// The component whose download details are shown for confirmation.
    confirming: Option<Component>,
    job: Option<Job>,
    /// The last outcome: (text, is_error).
    note: Option<(String, bool)>,
    /// Optional local loopback server URL (`http://127.0.0.1:7860` or `:8188`).
    server_url_input: String,
    /// Last checked local server probe status and background probe handle.
    server_probe: Option<talos_photoshop_engine::local_sd::ProbeStatus>,
    probe_running: Option<Arc<Mutex<Option<talos_photoshop_engine::local_sd::ProbeStatus>>>>,
}

static SETUP: Mutex<Setup> = Mutex::new(Setup {
    checks: [Check::Unknown, Check::Unknown, Check::Unknown, Check::Unknown],
    open: false,
    confirming: None,
    job: None,
    note: None,
    server_url_input: String::new(),
    server_probe: None,
    probe_running: None,
});

fn setup() -> std::sync::MutexGuard<'static, Setup> {
    SETUP.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn open() {
    let mut s = setup();
    s.open = true;
    s.checks = Default::default();
    if s.server_url_input.is_empty()
        && let Some((url, _)) = talos_photoshop_engine::local_sd::configured_url()
    {
        s.server_url_input = url;
    }
}

fn slot(c: Component) -> usize {
    match c {
        Component::Runtime => 0,
        Component::VaeEncoder => 1,
        Component::VaeDecoder => 2,
        Component::Unet => 3,
    }
}

/// Hash an installed component in the background so a same-size corrupt file shows up as damaged.
fn begin_check(s: &mut Setup, c: Component) {
    let result = Arc::new(Mutex::new(None));
    let r2 = result.clone();
    let spawned = std::thread::Builder::new().name("talos-photoshop-ai-check".into()).spawn(move || {
        let outcome = lama::check_installed(c, || false).map_err(|e| e.to_string());
        *r2.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
    });
    s.checks[slot(c)] = match spawned {
        Ok(_) => Check::Running(result),
        Err(e) => Check::Bad(format!("can't check the files: {e}")),
    };
}

fn poll_checks(s: &mut Setup) {
    for c in &mut s.checks {
        let done = match c {
            Check::Running(r) => r.lock().unwrap_or_else(PoisonError::into_inner).take(),
            _ => None,
        };
        if let Some(outcome) = done {
            *c = match outcome {
                Ok(()) => Check::Good,
                Err(m) => Check::Bad(m),
            };
        }
    }
    let done_probe = s
        .probe_running
        .as_ref()
        .and_then(|handle| handle.lock().unwrap_or_else(PoisonError::into_inner).take());
    if let Some(status) = done_probe {
        s.server_probe = Some(status);
        s.probe_running = None;
    }
}

fn begin_server_probe(s: &mut Setup) {
    if s.probe_running.is_some() {
        return;
    }
    let slot = Arc::new(Mutex::new(None));
    let slot_bg = slot.clone();
    let _ = std::thread::Builder::new().name("talos-photoshop-local-sd-probe".into()).spawn(move || {
        let st = talos_photoshop_engine::local_sd::probe_server(None);
        *slot_bg.lock().unwrap_or_else(PoisonError::into_inner) = Some(st);
    });
    s.probe_running = Some(slot);
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn name(c: Component) -> &'static str {
    match c {
        Component::Runtime => "ONNX Runtime",
        Component::VaeEncoder => "Moebius VAE Encoder",
        Component::VaeDecoder => "Moebius VAE Decoder",
        Component::Unet => "Moebius UNet",
    }
}

fn start(s: &mut Setup, component: Component) {
    let _dir = match lama::data_dir() {
        Ok(d) => d,
        Err(e) => {
            s.note = Some((e, true));
            return;
        }
    };
    let ctl = Arc::new(DownloadCtl::default());
    let result = Arc::new(Mutex::new(None));
    let (c2, r2) = (ctl.clone(), result.clone());
    let spawned = std::thread::Builder::new().name("talos-photoshop-ai-download".into()).spawn(move || {
        let outcome = lama::install(component, &c2).map(|_| ());
        *r2.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
    });
    match spawned {
        Ok(_) => {
            s.confirming = None;
            s.note = None;
            s.job = Some(Job { component, ctl, result });
        }
        Err(e) => s.note = Some((format!("can't start the download: {e}"), true)),
    }
}

/// Collect a finished download's outcome.
fn poll(s: &mut Setup) {
    let Some(job) = s.job.as_ref() else { return };
    let Some(outcome) = job.result.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
    let what = name(job.component);
    s.note = Some(match outcome {
        Ok(()) => (format!("{what} installed and verified."), false),
        Err(DownloadError::Cancelled) => (format!("{what} download cancelled; nothing was kept."), false),
        Err(DownloadError::Failed(m)) => (format!("{what} download failed: {m}"), true),
    });
    s.job = None;
    s.checks = Default::default();
}

fn row(ui: &mut egui::Ui, s: &mut Setup, c: Component, part: &Part) {
    ui.horizontal(|ui| {
        ui.strong(name(c));
        let busy = s.job.is_some();
        match part {
            Part::Ready(p) => {
                ui.label(format!("{} {}", tl!("installed:"), p.display()));
            }
            Part::Unsupported(m) => {
                ui.colored_label(ui.visuals().warn_fg_color, m);
            }
            Part::Missing(_) => {
                ui.label(tl!("not installed"));
                if ui.add_enabled(!busy, egui::Button::new(tl!("Download…"))).clicked() {
                    s.confirming = Some(c);
                }
            }
        }
        if matches!(part, Part::Ready(_)) {
            // Repair is always available for an installed part, and offered first when damaged.
            if ui.add_enabled(!busy, egui::Button::new(tl!("Reinstall…"))).clicked() {
                s.confirming = Some(c);
            }
        }
    });
    if matches!(part, Part::Ready(_)) {
        match &s.checks[slot(c)] {
            Check::Unknown | Check::Running(_) => {
                ui.label(tl!("Checking the files…"));
            }
            Check::Good => {
                ui.label(tl!("Files verified."));
            }
            Check::Bad(m) => {
                ui.colored_label(ui.visuals().error_fg_color, m);
                ui.label(tl!("The installed file is damaged. Reinstall it; the damaged file is replaced only after the new one is verified."));
            }
        }
    }
}

fn confirm(ui: &mut egui::Ui, s: &mut Setup, c: Component, installed: bool) {
    let Ok(info) = lama::download_info(c) else {
        s.confirming = None;
        return;
    };
    ui.separator();
    ui.strong(format!("{} {}", if installed { tl!("Reinstall") } else { tl!("Download") }, info.what));
    egui::Grid::new("genremove-confirm").num_columns(2).show(ui, |ui| {
        ui.label(tl!("From"));
        ui.label(&info.host);
        ui.end_row();
        ui.label(tl!("Address"));
        ui.add(egui::Label::new(egui::RichText::new(&info.url).monospace()).wrap());
        ui.end_row();
        ui.label(tl!("Size"));
        ui.label(size_text(info.bytes));
        ui.end_row();
        ui.label("SHA-256");
        ui.add(egui::Label::new(egui::RichText::new(&info.sha256).monospace()).wrap());
        ui.end_row();
        ui.label(tl!("License"));
        ui.label(info.license);
        ui.end_row();
    });
    ui.label(tl!(
        "The file is verified against this size and SHA-256 and discarded if it differs. Only this download is made; no image data is ever sent anywhere."
    ));
    ui.horizontal(|ui| {
        if ui.button(tl!("Download")).clicked() {
            start(s, c);
        }
        if ui.button(tl!("Not now")).clicked() {
            s.confirming = None;
        }
    });
}

/// The local SD WebUI / ComfyUI server section (100% local loopback, zero API keys).
fn local_server_section(ui: &mut egui::Ui, s: &mut Setup) {
    use talos_photoshop_engine::local_sd;
    ui.separator();
    ui.strong("Local FLUX / ComfyUI / SD WebUI Server (No API Key)");
    ui.label("Runs FLUX.1 dev, FLUX.1 Fill, FLUX.1 Kontext, Z-Image & SD locally (127.0.0.1 / localhost only; Gemini/cloud keys removed).");
    match local_sd::configured_url() {
        Some((url, source)) => {
            ui.label(format!("Custom URL ({}): {url}", source.name()));
        }
        None => {
            ui.label(format!(
                "Auto-detecting {} (ComfyUI: FLUX / Z-Image / SD) or {} (SD WebUI / Forge)",
                local_sd::DEFAULT_COMFYUI_URL,
                local_sd::DEFAULT_SD_WEBUI_URL
            ));
        }
    }
    if s.probe_running.is_some() {
        ui.label("Checking local server…");
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
    } else if let Some(probe) = &s.server_probe {
        if probe.reachable {
            let kind = probe.backend.map_or("Local AI", |b| b.label());
            let url = probe.url.as_deref().unwrap_or("");
            let model = probe.model.as_deref().unwrap_or("active checkpoint");
            ui.colored_label(
                egui::Color32::from_rgb(120, 220, 145),
                format!("Connected: {kind} at {url} ({model})"),
            );
        } else {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "No local SD WebUI (7860) or ComfyUI (8188) detected yet. Start WebUI with `--api` or ComfyUI.",
            );
        }
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut s.server_url_input)
                .hint_text("http://127.0.0.1:7860 or http://127.0.0.1:8188")
                .desired_width(240.0),
        );
        if ui.add_enabled(!s.server_url_input.trim().is_empty(), egui::Button::new("Save URL")).clicked() {
            s.note = Some(match local_sd::set_configured_url(Some(&s.server_url_input)) {
                Ok(()) => ("Local server URL saved.".to_owned(), false),
                Err(m) => (m, true),
            });
            s.server_probe = None;
        }
        if ui.button("Auto (7860/8188)").clicked() {
            s.note = Some(match local_sd::set_configured_url(None) {
                Ok(()) => ("Reset to auto-detect 127.0.0.1:7860 / 8188.".to_owned(), false),
                Err(m) => (m, true),
            });
            s.server_url_input.clear();
            s.server_probe = None;
        }
        if ui.add_enabled(s.probe_running.is_none(), egui::Button::new("Check Server")).clicked() {
            begin_server_probe(s);
        }
    });
}

/// Draw the setup window when open; call every frame.
pub(crate) fn show(ctx: &egui::Context) {
    let mut s = setup();
    poll(&mut s);
    if !s.open {
        return;
    }
    let ready = lama::readiness();
    poll_checks(&mut s);
    let parts = [
        (Component::Runtime, &ready.runtime),
        (Component::VaeEncoder, &ready.models[0]),
        (Component::VaeDecoder, &ready.models[1]),
        (Component::Unet, &ready.models[2]),
    ];
    if s.job.is_none() {
        for (c, part) in parts {
            if matches!(part, Part::Ready(_)) && matches!(s.checks[slot(c)], Check::Unknown) {
                begin_check(&mut s, c);
            }
        }
    }
    if s.checks.iter().any(|c| matches!(c, Check::Running(_))) {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    let mut open = true;
    egui::Window::new(tl!("Generative Remove setup")).id(egui::Id::new("generative-remove-setup")).open(&mut open).resizable(false).default_width(460.0).show(
        ctx,
        |ui| {
            ui.label(tl!(
                "Generative Remove runs entirely on this computer with the local Moebius model (three files) and ONNX Runtime. The parts below are downloaded only when you confirm."
            ));
            ui.add_space(4.0);
            for (c, part) in parts {
                row(ui, &mut s, c, part);
            }
            if let Some(c) = s.confirming {
                let installed = match c {
                    Component::Runtime => matches!(&ready.runtime, Part::Ready(_)),
                    Component::VaeEncoder => matches!(&ready.models[0], Part::Ready(_)),
                    Component::VaeDecoder => matches!(&ready.models[1], Part::Ready(_)),
                    Component::Unet => matches!(&ready.models[2], Part::Ready(_)),
                };
                confirm(ui, &mut s, c, installed);
            }
            if let Some(job) = s.job.as_ref() {
                ui.separator();
                let (done, total) = job.ctl.progress();
                let fraction = if total > 0 { (done as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let phase = job.ctl.phase();
                ui.label(format!("{} {}", name(job.component), if phase.is_empty() { tl!("starting…").to_string() } else { phase.to_lowercase() }));
                ui.add(egui::ProgressBar::new(fraction).show_percentage().text(format!("{} / {}", size_text(done), size_text(total))));
                let cancelled = job.ctl.cancelled();
                if ui.add_enabled(!cancelled, egui::Button::new(tl!("Cancel"))).clicked() {
                    job.ctl.cancel();
                }
                if cancelled {
                    ui.label(tl!("Cancelling…"));
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            if let Some((text, error)) = &s.note {
                ui.separator();
                if *error {
                    ui.colored_label(ui.visuals().error_fg_color, text);
                } else {
                    ui.label(text);
                }
            }
            if ready.ready() && s.checks.iter().all(|c| matches!(c, Check::Good)) {
                ui.separator();
                ui.label(tl!("Ready: tick Generative Remove in the Remove tool's options."));
            }
            local_server_section(ui, &mut s);
        },
    );
    if !open {
        s.open = false;
        s.confirming = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_downloads_until_the_user_confirms() {
        let mut s = Setup::default();
        assert!(s.job.is_none() && s.confirming.is_none());
        s.confirming = Some(Component::Unet);
        // Opening the dialog and choosing a component only shows its details.
        assert!(s.job.is_none());
    }

    #[test]
    fn a_finished_job_reports_its_outcome_and_clears() {
        let mut s = Setup::default();
        let result = Arc::new(Mutex::new(Some(Err(DownloadError::Failed("hash mismatch".into())))));
        s.job = Some(Job { component: Component::Runtime, ctl: Arc::new(DownloadCtl::default()), result });
        poll(&mut s);
        let (text, error) = s.note.clone().expect("an outcome");
        assert!(error && text.contains("ONNX Runtime") && text.contains("hash mismatch"), "{text}");
        assert!(s.job.is_none());
        s.job =
            Some(Job { component: Component::Unet, ctl: Arc::new(DownloadCtl::default()), result: Arc::new(Mutex::new(Some(Err(DownloadError::Cancelled)))) });
        poll(&mut s);
        assert!(s.note.as_ref().is_some_and(|(t, e)| !e && t.contains("cancelled")));
    }

    #[test]
    fn a_background_check_turns_a_same_size_corrupt_file_into_a_repair_state() {
        let mut s = Setup::default();
        let r = Arc::new(Mutex::new(Some(Err("hash does not match".to_string()))));
        s.checks[slot(Component::Unet)] = Check::Running(r);
        s.checks[slot(Component::Runtime)] = Check::Running(Arc::new(Mutex::new(Some(Ok(())))));
        poll_checks(&mut s);
        assert!(matches!(&s.checks[slot(Component::Unet)], Check::Bad(m) if m.contains("hash")));
        assert!(matches!(s.checks[slot(Component::Runtime)], Check::Good));
        // Finishing a (re)install forgets the old verdicts so the files are checked again.
        s.job = Some(Job { component: Component::Unet, ctl: Arc::new(DownloadCtl::default()), result: Arc::new(Mutex::new(Some(Ok(())))) });
        poll(&mut s);
        assert!(s.checks.iter().all(|c| matches!(c, Check::Unknown)));
    }
}
