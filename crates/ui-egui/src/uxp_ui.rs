//! Windows UXP preview. Only the desktop executable opts into running the interpreter.
//! A broken panel, timeout or closed window drops its child, never the document.
use crate::{TalosPhotoshopApp as App, menus::MenuItem};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::{Duration, Instant},
};
use talos_photoshop_engine::uxp_cmds::document;
use talos_photoshop_plugins::uxp::Panel;

mod art;
mod boxes;
mod css;
mod surface;
mod transfer;

const PREFIX: &str = "uxp.panel.";
const FRAME: u64 = 256 * 1024;
fn tr(en: &'static str, vi: &'static str) -> &'static str {
    if crate::i18n::current().code() == "vi" { vi } else { en }
}

#[derive(Default)]
pub(crate) struct Host {
    desktop: bool,
    pending: VecDeque<String>,
    sessions: BTreeMap<String, Worker>,
    errors: BTreeMap<String, String>,
    source: String,
    grant_on_open: Option<String>,
    copy: Option<std::path::PathBuf>,
    staged: Option<transfer::Staged>,
    transfer_status: String,
}
struct Worker {
    child: Child,
    surface: surface::Surface,
    art: art::Art,
    tx: SyncSender<Value>,
    rx: Receiver<Result<Value, String>>,
    started: Option<Instant>,
    next: Option<Instant>,
    snapshot: Option<Value>,
    script: Option<transfer::Pending>,
    controls: Vec<Value>,
    fields: BTreeMap<u64, String>,
    blocked: Option<String>,
    warnings: Vec<String>,
    message: String,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn exchange(input: &mut impl Write, output: &mut impl BufRead, msg: Value) -> Result<Value, String> {
    let text = msg.to_string();
    if text.len() as u64 >= FRAME {
        return Err("UXP request too large".into());
    }
    writeln!(input, "{text}").and_then(|_| input.flush()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    output.take(FRAME * 5).read_line(&mut line).map_err(|e| e.to_string())?;
    if !line.ends_with('\n') {
        return Err("UXP worker stopped or exceeded its resource limit".into());
    }
    let mut reply: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    transfer::receive(&msg, &mut reply, output)?;
    Ok(reply)
}

impl Worker {
    fn open(panel: &Panel, storage: bool) -> Result<Self, String> {
        let art = art::Art::open(panel)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg("--uxp-worker")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let (tx, requests) = mpsc::sync_channel(1);
        let (replies, rx) = mpsc::sync_channel(1);
        let mut input = child.stdin.take().ok_or("Missing UXP pipe")?;
        let mut output = BufReader::new(child.stdout.take().ok_or("Missing UXP pipe")?);
        let mut session = Self {
            child,
            surface: Default::default(),
            art,
            tx,
            rx,
            next: None,
            started: None,
            snapshot: None,
            script: None,
            controls: vec![],
            fields: BTreeMap::new(),
            blocked: None,
            warnings: vec![],
            message: String::new(),
        };
        std::thread::Builder::new()
            .name("uxp-pipe".into())
            .spawn(move || {
                for request in requests {
                    let result = exchange(&mut input, &mut output, request);
                    let failed = result.is_err();
                    if replies.send(result).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        session.request(json!({"root":panel.root,"main":panel.main,"panel":panel.panel,"storage":storage}), None)?;
        Ok(session)
    }
    fn request(&mut self, msg: Value, snapshot: Option<Value>) -> Result<(), String> {
        self.tx.try_send(msg).map_err(|e| e.to_string())?;
        self.next = None;
        self.script = None;
        self.snapshot = snapshot;
        self.started = Some(Instant::now());
        Ok(())
    }
    fn poll(&mut self, app: &mut App) -> Result<(), String> {
        if self.script.is_none() && self.next.is_some_and(|when| Instant::now() >= when) {
            self.request(json!({"tick":true}), None)?;
        }
        let Some(since) = self.started else { return Ok(()) };
        let mut reply = match self.rx.try_recv() {
            Ok(result) => result?,
            Err(TryRecvError::Empty) if since.elapsed() < Duration::from_secs(if self.snapshot.is_none() { 60 } else { 8 }) => return Ok(()),
            Err(TryRecvError::Empty) => return Err(tr("Timed out", "Quá thời gian xử lý").into()),
            Err(_) => return Err("UXP worker disconnected".into()),
        };
        self.started = None;
        let source = self.snapshot.take();
        if let Some(e) = reply.get("error").and_then(Value::as_str) {
            if source.is_none() {
                return Err(e.into());
            }
            self.message = e.into();
            return Ok(());
        }
        self.next = reply.get("next").and_then(Value::as_u64).map(|ms| Instant::now() + Duration::from_millis(ms.clamp(50, 86_400_000)));
        self.controls = reply.get("controls").and_then(Value::as_array).filter(|v| v.len() <= 512).cloned().ok_or("Invalid controls")?;
        self.surface.update(reply["layout"].take(), &self.controls)?;
        self.warnings = reply
            .get("warnings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(5)
            .map(|s| s.chars().take(150).collect())
            .collect();
        self.blocked = reply.get("blocked").and_then(Value::as_str).map(str::to_owned);
        if source.is_some() {
            self.fields.clear()
        }
        self.fields.retain(|k, _| self.controls.iter().any(|v| v["index"] == *k && v["kind"] == "field" && v["disabled"] == false));
        self.message = reply.get("message").and_then(Value::as_str).unwrap_or_default().into();
        if let Some(request) = reply.get_mut("script") {
            let snap = source.ok_or("No script target")?;
            if snap != document(&app.session) {
                self.message = transfer::changed().into();
            } else {
                self.script = Some(transfer::Pending::new(request, snap)?);
                self.message.clear();
            }
        } else if let Some(actions) = reply.get("actions").and_then(Value::as_array).filter(|v| !v.is_empty()) {
            let snap = source.ok_or("Edits on startup are forbidden")?;
            if !crate::menus::modal_allows(app, "uxp.invoke") || app.session.has_jobs() {
                return Err("Document is busy".into());
            }
            if let Err(e) = app.run("uxp.invoke", json!({"document":snap,"actions":actions})) {
                self.message = e
            }
        }
        Ok(())
    }
}

pub fn start(app: &mut App, requested: Option<&str>) {
    app.uxp_host.desktop = std::env::var_os("PHOTOCRAFT_DISABLE_UXP").is_none();
    if let Err(e) = rescan(app, &json!({})).and_then(|catalog| match requested {
        Some(key) => open(app, key),
        None => Ok(catalog),
    }) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}
fn rescan(app: &mut App, p: &Value) -> Result<Value, String> {
    let result = app.run("uxp.scan", p.clone())?;
    let host = &mut app.uxp_host;
    host.sessions.clear();
    host.pending.clear();
    host.errors.clear();
    host.grant_on_open = None;
    let prefs = &app.session.prefs().plug_ins;
    host.source = prefs.uxp_folder.clone();
    app.ui.uxp_panels.retain(|key| app.session.uxp.panels.iter().any(|p| p.key() == *key && !prefs.disabled_uxp.contains(&p.id)));
    if host.desktop {
        for panel in &app.session.uxp.panels {
            let key = panel.key();
            if (panel.startup || app.ui.uxp_panels.contains(&key)) && !prefs.disabled_uxp.contains(&panel.id) {
                host.pending.push_back(key);
            }
        }
    }
    app.menu_cache = None;
    Ok(result)
}
fn open(app: &mut App, key: &str) -> Result<Value, String> {
    let p = app.session.uxp.panels.iter().find(|p| p.key() == key).ok_or("Unknown UXP panel")?;
    if app.session.prefs().plug_ins.disabled_uxp.contains(&p.id) {
        return Err("Plug-in disabled".into());
    }
    if !app.ui.uxp_panels.iter().any(|k| k == key) {
        app.ui.uxp_panels.push(key.into())
    }
    let host = &mut app.uxp_host;
    if host.desktop && !host.sessions.contains_key(key) && !host.errors.contains_key(key) {
        host.pending.retain(|k| k != key);
        host.pending.push_front(key.into());
    }
    Ok(json!({"panel":key}))
}
fn folder(app: &App) -> Result<Value, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = exe.parent().ok_or("No application directory")?.join("Plug-ins");
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    talos_photoshop_plugins::uxp::Package::open(&path)?;
    let open = app.services.open_url.as_ref().ok_or("Open folder is unavailable")?;
    open(path.to_str().ok_or("Invalid folder path")?)?;
    Ok(json!({"folder":path}))
}
pub(crate) fn menu(app: &mut App, id: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match id {
        "uxp.manage" => {
            app.ui.uxp_manager = true;
            app.uxp_host.source = app.session.prefs().plug_ins.uxp_folder.clone();
            Ok(json!({"manager":true}))
        }
        "uxp.folder" => folder(app),
        "uxp.scan" => {
            app.ui.uxp_manager = true;
            rescan(app, p)
        }
        _ => open(app, id.strip_prefix(PREFIX)?),
    })
}
pub(crate) fn insert_items(app: &App, items: &mut Vec<MenuItem>) {
    let Some(at) = items.iter().rposition(|item| item.path.first().is_some_and(|x| x == "Plugins")) else { return };
    let panels = &app.session.uxp.panels;
    if panels.is_empty() {
        return;
    }
    let mut rows =
        vec![MenuItem { id: "---".into(), label: "---".into(), path: vec!["Plugins".into()], shortcut: None, enabled: false, checked: None, color: None }];
    for p in panels {
        let mut label = p.name.clone();
        if panels.iter().any(|q| q.key() != p.key() && q.name.eq_ignore_ascii_case(&p.name)) {
            label = format!("{} · {}", p.name, p.panel);
        }
        rows.push(MenuItem {
            id: format!("{PREFIX}{}", p.key()),
            label,
            path: vec!["Plugins".into()],
            shortcut: None,
            enabled: !app.session.prefs().plug_ins.disabled_uxp.contains(&p.id),
            checked: Some(app.ui.uxp_panels.contains(&p.key())),
            color: None,
        });
    }
    items.splice(at + 1..at + 1, rows);
}

fn warning(v: &str) -> String {
    for (prefix, vi) in [
        ("Missing or inaccessible: ", "Thiếu tệp hoặc không đọc được "),
        ("Script exceeds 96 MiB: ", "Tệp vượt giới hạn 96 MiB — "),
        ("Code exceeds 32 MiB: ", "Phần mã cần phân tích vượt 32 MiB — "),
        ("secureStorage permission required", "Panel cần quyền lưu dữ liệu riêng trên Windows."),
        ("Scripts exceed 192 MiB", "Tổng dung lượng tệp vượt giới hạn 192 MiB."),
        ("Code exceeds 64 MiB", "Tổng phần mã cần phân tích vượt 64 MiB."),
        ("Nested Plug-ins folder: ", "Thư mục Plug-ins bị lồng thêm một cấp — "),
    ] {
        if let Some(rest) = v.strip_prefix(prefix) {
            return format!("{}{rest}", tr(prefix, vi));
        }
    }
    v.lines().next().unwrap_or_default().chars().take(220).collect()
}

fn legacy_note(ui: &mut egui::Ui, p: &Panel) {
    if p.jsxbin {
        ui.label(tr(
            "JSXBIN requires Photoshop. Supported script requests can be saved with a separate PSD.",
            "JSXBIN cần Photoshop. Có thể xuất tệp script kèm bản sao PSD khi panel gửi yêu cầu được hỗ trợ.",
        ));
    }
}

fn photoshop_exe() -> Result<std::path::PathBuf, String> {
    // Never run executables from a supplied plug-in or image folder.
    let adobe = std::path::PathBuf::from(std::env::var_os("ProgramFiles").ok_or("Program Files unavailable")?).join("Adobe");
    let missing = tr("No installed Photoshop was found.", "Không tìm thấy Photoshop đã cài đặt.");
    let mut paths = std::fs::read_dir(&adobe)
        .map_err(|_| missing)?
        .take(256)
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|f| f.is_dir()) && e.file_name().to_string_lossy().starts_with("Adobe Photoshop "))
        .map(|e| e.path().join("Photoshop.exe"))
        .filter(|p| p.is_file())
        .collect::<Vec<_>>();
    paths.sort();
    paths.pop().ok_or_else(|| missing.into())
}

fn write_copy(app: &mut App, base: &std::path::Path) -> Result<(std::path::PathBuf, Value), String> {
    if app.session.active().is_none() || app.automation_input || app.session.has_jobs() || !crate::menus::modal_allows(app, "file.saveACopy") {
        return Err(tr("Open an image first and finish pending edits.", "Mở ảnh và hoàn tất thao tác đang chờ trước.").into());
    }
    std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    let folder = base.join(format!("PhotoCraft-{stamp}"));
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    let path = folder.join("Copy.psd");
    let result = app.run("file.saveACopy", json!({"path":path.to_str().ok_or("Invalid output path")?,"layers":true}))?;
    Ok((path, result))
}

fn send_to_photoshop(app: &mut App, script: Option<(&str, &transfer::Pending)>) -> Result<String, String> {
    let exe = photoshop_exe()?;
    let base = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Local AppData unavailable")?).join("PhotoCraft").join("Photoshop Copies");
    let (path, result) = write_copy(app, &base)?;
    app.uxp_host.staged = None;
    app.uxp_host.copy = Some(path.clone());
    if let Some((key, task)) = script {
        app.uxp_host.staged = Some(transfer::stage(key, task, &path)?);
    }
    Command::new(exe).arg(path).spawn().map_err(|e| e.to_string())?;
    let warnings = result.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).take(4).collect::<Vec<_>>();
    Ok(warnings.join("\n"))
}

fn read_saved_copy(app: &mut App) -> Result<String, String> {
    if app.automation_input || app.session.has_jobs() || !crate::menus::modal_allows(app, "file.openAs") {
        return Err("Document busy".into());
    }
    let path = app.uxp_host.copy.clone().ok_or("No copy")?;
    let result = app.run("file.openAs", json!({"path":path,"as":"psd"}))?;
    let mut lines = vec![tr("Opened the PSD copy.", "Đã mở bản sao PSD.")];
    lines.extend(result.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).take(4));
    Ok(lines.join("\n"))
}

fn manager(app: &mut App, ctx: &egui::Context) {
    let mut visible = app.ui.uxp_manager;
    if !visible {
        return;
    }
    let mut selected = None;
    let mut toggle = None;
    let mut refresh = false;
    let mut apply = false;
    let mut jsx = None;
    let mut send_copy = false;
    let mut read_copy = false;
    let tokens = crate::theme::Tokens::get(ctx);
    egui::Window::new(tr("UXP Plug-ins", "Quản lý plug-in UXP"))
        .id(egui::Id::new("uxp.manager"))
        .open(&mut visible)
        .default_width(530.)
        .min_width(380.)
        .default_pos(egui::pos2(160., 110.))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button(tr("Open Plug-ins folder", "Mở thư mục Plug-ins")).clicked()
                    && let Err(e) = folder(app)
                {
                    app.ui.status = e;
                    app.ui.status_error = true
                }
                refresh = ui.button(tr("Rescan", "Quét lại")).clicked();
                ui.label(format!("{} panel", app.session.uxp.panels.len()));
                let files = app.session.uxp.external.len();
                if files > 0 {
                    ui.weak(format!("· {files} {}", tr("other files", "tệp khác")));
                }
            });
            ui.label(tr(
                "Copy each folder with its manifest.json into Plug-ins, then rescan.",
                "Chép từng thư mục chứa manifest.json vào Plug-ins rồi quét lại.",
            ));
            ui.horizontal(|ui| {
                ui.label(tr("Extra folder", "Thư mục phụ"));
                ui.add(
                    egui::TextEdit::singleline(&mut app.uxp_host.source)
                        .desired_width((ui.available_width() - 94.).max(80.))
                        .hint_text(tr("Optional path", "Đường dẫn tùy chọn")),
                );
                apply = ui.button(tr("Apply", "Áp dụng")).clicked();
            });
            ui.separator();
            let max_height = (ctx.content_rect().height() - 370.).clamp(96., 480.);
            egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
                for p in &app.session.uxp.panels {
                    let key = p.key();
                    let enabled = !app.session.prefs().plug_ins.disabled_uxp.contains(&p.id);
                    ui.push_id(&key, |ui| {
                        ui.horizontal(|ui| {
                            let mut checked = enabled;
                            if ui.checkbox(&mut checked, "").on_hover_text(tr("Enable plug-in", "Bật plug-in")).changed() {
                                toggle = Some((p.id.clone(), checked));
                            }
                            ui.strong(&p.name);
                            ui.weak(format!("v{} · UXP {}", p.version, p.manifest_version));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add_enabled(enabled, egui::Button::new(tr("Open", "Mở"))).clicked() {
                                    selected = Some(key.clone())
                                }
                            });
                        });
                        ui.weak(format!("{}   ·   {}", p.root.file_name().unwrap_or_default().to_string_lossy(), p.id))
                            .on_hover_text(p.root.display().to_string());
                        if let Some(e) = app.uxp_host.errors.get(&key).filter(|e| !p.warnings.contains(e)) {
                            ui.colored_label(tokens.warning, warning(e)).on_hover_text(e);
                        } else if app.uxp_host.pending.contains(&key) || app.uxp_host.sessions.get(&key).is_some_and(|s| s.started.is_some()) {
                            ui.label(tr("Loading…", "Đang nạp…"));
                        } else if let Some(session) = app.uxp_host.sessions.get(&key) {
                            if let Some(e) = &session.blocked {
                                if !p.warnings.contains(e) {
                                    ui.colored_label(tokens.warning, warning(e));
                                }
                            } else {
                                ui.colored_label(tokens.accent_text, tr("Script loaded", "Đã nạp mã"));
                            }
                        }
                        legacy_note(ui, p);
                        for note in &p.warnings {
                            ui.colored_label(tokens.warning, warning(note));
                        }
                        ui.separator();
                    });
                }
                for file in &app.session.uxp.external {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    ui.strong(name.as_ref()).on_hover_text(file.display().to_string());
                    if file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jsx")) {
                        let ready = app.uxp_host.desktop && app.session.active().is_some() && !app.session.has_jobs() && !app.automation_input;
                        if ui.add_enabled(ready, egui::Button::new(tr("Run basic JSX on active layer", "Chạy JSX cơ bản trên lớp hiện tại"))).clicked()
                        {
                            jsx = Some(file.clone());
                        }
                    } else {
                        ui.weak(tr("Requires Photoshop. Not executed by PhotoCraft.", "Cần Photoshop để chạy. PhotoCraft chỉ nhận diện tệp này."));
                    }
                }
                for e in &app.session.uxp.errors {
                    ui.colored_label(tokens.warning, warning(e)).on_hover_text(e);
                }
            });
            ui.separator();
            ui.strong(tr("Edit a PSD copy externally", "Chỉnh sửa bản sao PSD"));
            ui.weak(tr(
                "Use installed filters or scripts in Photoshop, save, then reopen the copy here.",
                "Dùng bộ lọc hoặc script đã cài trong Photoshop, lưu rồi mở lại bản sao ở đây.",
            ));
            ui.horizontal(|ui| {
                let busy = app.session.has_jobs() || app.automation_input;
                send_copy = ui
                    .add_enabled(
                        !busy && app.uxp_host.desktop && app.session.active().is_some(),
                        egui::Button::new(tr("Open copy in Photoshop", "Mở bản sao bằng Photoshop")),
                    )
                    .clicked();
                read_copy = ui.add_enabled(!busy && app.uxp_host.copy.is_some(), egui::Button::new(tr("Open saved copy", "Mở bản đã lưu"))).clicked();
            });
            if let Some(path) = &app.uxp_host.copy {
                ui.weak(path.display().to_string());
            }
            if let Some(ready) = &app.uxp_host.staged {
                transfer::steps(ui, ready, app.automation_input);
            }
            if !app.uxp_host.transfer_status.is_empty() {
                ui.label(&app.uxp_host.transfer_status);
            }
            ui.weak(tr("Preview · Only some UXP features are available.", "Bản thử nghiệm · Chỉ hỗ trợ một phần API UXP."));
        });
    app.ui.uxp_manager = visible;
    if let Some(path) = jsx {
        app.uxp_host.transfer_status = match app.run("file.scripts.browse", json!({"path":path})) {
            Ok(_) => tr("JSX completed. Undo reverts the entire script.", "Đã chạy JSX. Hoàn tác một lần để khôi phục.").into(),
            Err(e) => e,
        };
    }
    if send_copy || read_copy {
        let result = if send_copy { send_to_photoshop(app, None) } else { read_saved_copy(app) };
        app.uxp_host.transfer_status = match result {
            Ok(info) => info,
            Err(e) => e,
        };
    }
    if let Some(k) = selected
        && let Err(e) = open(app, &k)
    {
        app.ui.status = e;
    }
    if apply {
        let path = app.uxp_host.source.trim().to_string();
        if app.run("prefs.set", json!({"values":{"plugIns.uxpFolder":path}})).is_ok() {
            refresh = true
        }
    }
    if let Some((id, enable)) = toggle
        && app.run(if enable { "uxp.enable" } else { "uxp.disable" }, json!({"id":id})).is_ok()
    {
        let host = &mut app.uxp_host;
        for p in app.session.uxp.panels.iter().filter(|p| p.id == id) {
            let k = p.key();
            if !enable {
                host.pending.retain(|v| v != &k);
                host.sessions.remove(&k);
                host.errors.remove(&k);
                app.ui.uxp_panels.retain(|v| v != &k);
            } else if p.startup && host.desktop {
                host.pending.push_back(k)
            }
        }
    }
    if refresh && let Err(e) = rescan(app, &json!({})) {
        app.ui.status = e
    }
}

fn panel_window(app: &mut App, ctx: &egui::Context, p: &Panel, key: &str) {
    let mut visible = true;
    let mut retry = false;
    let mut click = None;
    let mut decision = None;
    let mut read_copy = false;
    let mut dismiss = false;
    let tokens = crate::theme::Tokens::get(ctx);
    egui::Window::new(&p.name)
        .id(egui::Id::new(("uxp", key)))
        .open(&mut visible)
        .default_size(egui::vec2(p.width as f32 + 42., p.height as f32 + 168.))
        .min_width((p.width as f32 + 36.).clamp(274., 370.))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut app.ui.uxp_dark, None, tr("Auto", "Tự động"));
                ui.selectable_value(&mut app.ui.uxp_dark, Some(false), tr("Light", "Sáng"));
                ui.selectable_value(&mut app.ui.uxp_dark, Some(true), tr("Dark", "Tối"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    retry = ui.small_button(tr("Reload", "Nạp lại")).clicked();
                });
            });
            ui.separator();
            let dark = app.ui.uxp_dark.unwrap_or_else(|| tokens.dark());
            if !app.uxp_host.desktop {
                ui.label(tr("Panel execution disabled", "Trình chạy UXP đang tắt"));
            } else if let Some(e) = app.uxp_host.errors.get(key) {
                ui.strong(tr("Panel could not start", "Không mở được panel"));
                ui.colored_label(tokens.warning, warning(e)).on_hover_text(e);
            } else if let Some(session) = app.uxp_host.sessions.get_mut(key) {
                if let Some(task) = &session.script {
                    decision = transfer::prompt(ui, task, p, !app.automation_input && !app.session.has_jobs(), &session.message);
                    return;
                }
                if let Some(ready) = app.uxp_host.staged.as_ref().filter(|f| f.key == key) {
                    transfer::steps(ui, ready, app.automation_input);
                    ui.horizontal(|ui| {
                        read_copy = ui
                            .add_enabled(!app.automation_input && !app.session.has_jobs(), egui::Button::new(tr("Open saved PSD", "Mở PSD đã lưu")))
                            .clicked();
                        dismiss = ui.button(tr("Back to panel", "Về panel")).clicked();
                    });
                    if !app.uxp_host.transfer_status.is_empty() {
                        ui.label(&app.uxp_host.transfer_status);
                    }
                    return;
                }
                if let Some(since) = session.started {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("{} · {} s", tr("Loading panel", "Đang nạp panel"), since.elapsed().as_secs()));
                    });
                } else if session.controls.is_empty() {
                    ui.label(tr("No supported visible buttons", "Chưa có nút hiển thị được hỗ trợ"));
                }
                if let Some(reason) = &session.blocked {
                    if reason == "secureStorage permission required" {
                        ui.colored_label(tokens.warning, tr("Read only · Storage permission required", "Chỉ đọc · Panel đang chờ quyền lưu"));
                        ui.label(tr(
                            "Allow only trusted panels. Data stays in Windows after closing.",
                            "Chỉ cho phép nếu tin cậy. Dữ liệu vẫn lưu trên Windows khi đóng panel.",
                        ));
                        ui.weak(p.root.display().to_string().trim_start_matches(r"\\?\"));
                        if ui
                            .add_enabled(!app.automation_input, egui::Button::new(tr("Allow storage for this session", "Cho phép lưu trong phiên này")))
                            .clicked()
                        {
                            retry = true;
                            app.uxp_host.grant_on_open = Some(key.to_string());
                        }
                    } else {
                        ui.strong(tr("Read-only preview", "Bản xem trước chỉ đọc"));
                        ui.colored_label(tokens.warning, warning(reason)).on_hover_text(&session.message);
                    }
                } else if !session.message.is_empty() {
                    ui.label(&session.message);
                }
                let issues = p.jsxbin || !session.warnings.is_empty() || session.art.failures() > 0;
                ui.collapsing(if issues { tr("Compatibility notes", "Lưu ý tương thích") } else { tr("Panel details", "Thông tin panel") }, |ui| {
                    ui.weak(format!("UXP {}  ·  {}", p.manifest_version, p.version));
                    legacy_note(ui, p);
                    for note in &session.warnings {
                        let msg =
                            if crate::i18n::current().code() == "vi" { note.replace(": missing element #", " thiếu phần tử #") } else { note.clone() };
                        ui.colored_label(tokens.warning, msg);
                    }
                    if session.art.failures() > 0 {
                        ui.colored_label(tokens.warning, format!("{} · {}", tr("Unavailable images", "Ảnh không tải được"), session.art.failures()));
                    }
                });
                egui::ScrollArea::vertical().id_salt(("panel-scroll", key)).auto_shrink([false, true]).show(ui, |ui| match surface::draw(ui, session, dark) {
                    Ok(action) => click = action,
                    Err(msg) => {
                        ui.colored_label(tokens.warning, msg);
                    }
                });
            } else {
                ui.label(tr("Waiting for UXP worker…", "Đang chờ trình chạy UXP…"));
            }
        });
    if !visible || retry {
        app.uxp_host.sessions.remove(key);
        app.uxp_host.errors.remove(key);
        app.uxp_host.pending.retain(|k| k != key);
        if visible && app.uxp_host.desktop {
            app.uxp_host.pending.push_front(key.to_string())
        } else {
            app.ui.uxp_panels.retain(|k| k != key);
        }
    } else if let Some(action) = decision {
        transfer::handle(app, key, action);
    } else if dismiss {
        if let Some(ready) = app.uxp_host.staged.as_mut() {
            ready.key.clear();
        }
    } else if read_copy {
        app.uxp_host.transfer_status = read_saved_copy(app).unwrap_or_else(|e| e);
    } else if let Some(index) = click
        && let Some(worker) = app.uxp_host.sessions.get_mut(key)
    {
        let doc = document(&app.session);
        if let Err(e) = worker.request(json!({"index":index,"document":doc,"fields":worker.fields}), Some(doc)) {
            worker.message = e
        }
    }
}

pub(crate) fn show(app: &mut App, ctx: &egui::Context) {
    let mut host = std::mem::take(&mut app.uxp_host);
    host.sessions.retain(|key, session| {
        if let Err(e) = session.poll(app) {
            host.errors.insert(key.clone(), e);
            false
        } else {
            true
        }
    });
    if host.desktop
        && !host.sessions.values().any(|s| s.started.is_some())
        && let Some(key) = host.pending.pop_front()
        && let Some(p) = app.session.uxp.panels.iter().find(|p| p.key() == key)
    {
        // Hidden startup panels must never occupy all the slots needed by a user request.
        if app.ui.uxp_panels.contains(&key)
            && host.sessions.len() >= 4
            && let Some(id) = host.sessions.keys().find(|id| !app.ui.uxp_panels.contains(id)).cloned()
        {
            host.sessions.remove(&id);
        }
        let result = if host.sessions.len() >= 4 {
            Err(tr("Close a panel before opening another.", "Đóng một panel trước khi mở thêm.").into())
        } else {
            let grant = host.grant_on_open.as_deref() == Some(&key);
            if grant {
                host.grant_on_open = None;
            }
            Worker::open(p, grant)
        };
        match result {
            Ok(w) => {
                host.sessions.insert(key, w);
            }
            Err(e) => {
                host.errors.insert(key, e);
            }
        }
    }
    if !host.pending.is_empty() || host.sessions.values().any(|w| w.started.is_some()) {
        ctx.request_repaint_after(Duration::from_millis(60));
    } else if let Some(when) = host.sessions.values().filter(|w| w.script.is_none()).filter_map(|w| w.next).min() {
        ctx.request_repaint_after(when.saturating_duration_since(Instant::now()));
    }
    app.uxp_host = host;
    manager(app, ctx);
    for key in app.ui.uxp_panels.clone() {
        if let Some(p) = app.session.uxp.panels.iter().find(|p| p.key() == key).cloned() {
            panel_window(app, ctx, &p, &key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transfer_is_a_separate_layered_file_and_automation_cannot_start_it() {
        let mut app = App::new(Default::default(), Default::default());
        let root = std::env::temp_dir();
        assert!(write_copy(&mut app, &root).is_err());
        app.run("file.new", json!({"width":12,"height":9,"depth":16})).unwrap();
        app.run("layer.new.layer", json!({"name":"Original"})).unwrap();
        let original = document(&app.session);
        app.automation_input = true;
        assert!(write_copy(&mut app, &root).is_err());
        app.automation_input = false;
        let (path, _) = write_copy(&mut app, &root).unwrap();
        assert!(path.is_file());
        assert_eq!(document(&app.session), original);
        app.uxp_host.copy = Some(path.clone());
        read_saved_copy(&mut app).unwrap();
        assert_eq!(app.session.active().unwrap().doc.layers.len(), 2);
        assert_ne!(document(&app.session)["id"], original["id"]);
        assert_eq!(app.session.active().unwrap().path.as_deref(), path.to_str());
        assert_eq!(app.session.active().unwrap().doc.size.width, 12);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
    }
    #[test]
    fn dynamic_panel_entry_uses_manifest_and_does_not_run_in_snapshot() {
        let mut app = App::new(Default::default(), Default::default());
        let manifest = json!({"id":"demo","version":"1","name":"Bộ thử","manifestVersion":4,"main":"index.html","host":{"app":"PS"},"entrypoints":[{"type":"panel","id":"p"}]});
        app.session.uxp.panels = talos_photoshop_plugins::uxp::parse(std::path::Path::new("."), &manifest.to_string()).unwrap();
        let rows = crate::menus::menu_items(&app);
        let item = rows.iter().find(|r| r.id == "uxp.panel.demo:p").unwrap();
        assert_eq!(item.label, "Bộ thử");
        assert_eq!(item.path, ["Plugins"]);
        assert!(open(&mut app, "unknown:p").is_err());
        assert!(app.ui.uxp_panels.is_empty());
        menu(&mut app, &item.id, &json!({})).unwrap().unwrap();
        assert_eq!(app.ui.uxp_panels, ["demo:p"]);
        assert!(app.uxp_host.grant_on_open.is_none());
        assert!(app.uxp_host.sessions.is_empty());
    }
}
