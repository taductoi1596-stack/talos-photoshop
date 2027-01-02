//! One confirmed request at a time. No worker-provided path reaches the OS.
use super::{App, Panel, Value, document, json, tr};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 96 * 1024 * 1024;

pub(super) struct Pending {
    name: String,
    source: String,
    snapshot: Value,
    plain: bool,
}
pub(super) struct Staged {
    pub key: String,
    path: PathBuf,
}
pub(super) enum Decision {
    Cancel,
    Local,
    Export,
}

pub(super) fn changed() -> &'static str {
    tr("The image or layer changed. Click the panel button again.", "Ảnh hoặc lớp đã thay đổi. Hãy bấm lại nút trong panel.")
}

// The JSON frame contains a byte count. Consume exactly that many UTF-8 bytes,
// leaving the following response in the buffered reader even for multiline JSX.
pub(super) fn receive(msg: &Value, reply: &mut Value, output: &mut impl Read) -> Result<(), String> {
    if reply.get("script").is_none() {
        return Ok(());
    }
    if msg["index"].as_u64().is_none()
        || !msg["document"].is_object()
        || !reply["error"].is_null()
        || !reply["blocked"].is_null()
        || !reply["actions"].as_array().is_some_and(Vec::is_empty)
    {
        return Err("Unexpected script response".into());
    }
    let meta = reply.get_mut("script").and_then(Value::as_object_mut).ok_or("Invalid script response")?;
    let len = meta.get("length").and_then(Value::as_u64).filter(|n| (1..=LIMIT).contains(n)).ok_or("Invalid script length")?;
    let mut source = String::new();
    source.try_reserve_exact(len as usize).map_err(|e| e.to_string())?;
    if output.take(len).read_to_string(&mut source).map_err(|e| e.to_string())? as u64 != len || source.contains('\0') {
        return Err("Invalid script payload".into());
    }
    meta.insert("source".into(), Value::String(source));
    Ok(())
}

impl Pending {
    pub(super) fn new(request: &mut Value, snapshot: Value) -> Result<Self, String> {
        let name = request["name"]
            .as_str()
            .filter(|s| s.len() <= 1024 && !s.contains(['/', '\\', ':']) && !s.chars().any(char::is_control))
            .ok_or("Invalid script name")?
            .to_owned();
        let ext = name.rsplit_once('.').map(|(_, ext)| ext).ok_or("Expected JSX or JSXBIN")?;
        if !ext.eq_ignore_ascii_case("jsx") && !ext.eq_ignore_ascii_case("jsxbin") {
            return Err("Expected JSX or JSXBIN".into());
        }
        let Value::String(source) = request["source"].take() else { return Err("Missing script".into()) };
        let plain = ext.eq_ignore_ascii_case("jsx") && source.len() <= 256 * 1024 && !source.contains("@JSXBIN@");
        Ok(Self { name, source, snapshot, plain })
    }
}

pub(super) fn stage(key: &str, task: &Pending, copy: &Path) -> Result<Staged, String> {
    let path = copy.parent().ok_or("Missing copy folder")?.join("Panel Action.jsx");
    let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&path).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(task.source.as_bytes()).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(e.to_string());
    }
    Ok(Staged { key: key.to_owned(), path })
}

pub(super) fn prompt(ui: &mut egui::Ui, task: &Pending, p: &Panel, enabled: bool, message: &str) -> Option<Decision> {
    let mut choice = None;
    ui.heading(tr("Panel script", "Script của panel"));
    ui.label(format!("{} · {} B", task.name.chars().take(96).collect::<String>(), task.source.len()));
    ui.weak(p.root.display().to_string().trim_start_matches(r"\\?\"));
    ui.separator();
    if task.plain {
        ui.label(tr("Try supported layer operations as a single undo step.", "Thử các lệnh chỉnh lớp được hỗ trợ. Có thể hoàn tác một lần."));
        if ui.add_enabled(enabled, egui::Button::new(tr("Run in PhotoCraft", "Chạy trong PhotoCraft"))).clicked() {
            choice = Some(Decision::Local)
        }
    } else {
        ui.label(tr("This script needs Photoshop.", "Script này cần Photoshop để chạy."));
    }
    ui.label(tr("Export both files. Only the PSD copy opens automatically.", "Xuất script và bản sao PSD. Chỉ bản sao PSD sẽ tự mở trong Photoshop."));
    ui.colored_label(
        crate::theme::Tokens::get(ui.ctx()).warning,
        tr("Scripts in Photoshop can access other files. Only run trusted code.", "Script trong Photoshop có thể truy cập tệp khác. Chỉ chạy nguồn tin cậy."),
    );
    if ui.add_enabled(enabled, egui::Button::new(tr("Prepare copy for Photoshop", "Tạo bản sao cho Photoshop"))).clicked() {
        choice = Some(Decision::Export)
    }
    if ui.button(tr("Cancel", "Hủy")).clicked() {
        choice = Some(Decision::Cancel)
    }
    if !message.is_empty() {
        ui.label(message);
    }
    choice
}

pub(super) fn steps(ui: &mut egui::Ui, ready: &Staged, automated: bool) {
    ui.strong(tr("Script saved beside Copy.psd", "Đã lưu script cạnh Copy.psd"));
    ui.label(tr("1. In Photoshop, select Copy.psd. Only run trusted scripts.", "1. Trong Photoshop, chọn Copy.psd. Chỉ chạy script tin cậy."));
    ui.label(tr("2. File → Scripts → Browse… and select Panel Action.jsx.", "2. Vào File → Scripts → Browse… rồi chọn Panel Action.jsx."));
    if ui
        .add_enabled(!automated, egui::Button::new(tr("Copy script path", "Sao chép đường dẫn script")))
        .on_hover_text(ready.path.display().to_string())
        .clicked()
    {
        ui.ctx().copy_text(ready.path.display().to_string());
    }
    ui.label(tr("3. Save Copy.psd in Photoshop, then open the saved copy here.", "3. Lưu Copy.psd trong Photoshop rồi mở lại bản đã lưu tại đây."));
}
fn check(app: &App, task: &Pending) -> Result<(), String> {
    if app.automation_input || app.session.has_jobs() || !crate::menus::modal_allows(app, "file.scripts.browse") {
        return Err(tr("Finish other operations first.", "Hãy hoàn tất các thao tác khác trước.").into());
    }
    if task.snapshot.is_null() || task.snapshot != document(&app.session) {
        return Err(changed().into());
    }
    Ok(())
}

fn local(app: &mut App, task: &Pending) -> Result<String, String> {
    check(app, task)?;
    if !task.plain {
        return Err("Requires Photoshop".into());
    }
    // The fixed .jsx suffix selects the literal-only reader. Never interpret
    // panel input as an unrestricted list of PhotoCraft command IDs.
    app.run("file.scripts.browse", json!({"name":"panel.jsx","script":task.source}))?;
    Ok(tr("JSX completed. Undo reverts the script.", "Đã chạy JSX. Hoàn tác một lần để khôi phục.").into())
}

pub(super) fn handle(app: &mut App, key: &str, action: Decision) {
    let Some(task) = app.uxp_host.sessions.get_mut(key).and_then(|s| s.script.take()) else { return };
    let result = match action {
        Decision::Cancel => return,
        Decision::Local => local(app, &task),
        Decision::Export => check(app, &task).and_then(|_| super::send_to_photoshop(app, Some((key, &task)))),
    };
    if let Some(session) = app.uxp_host.sessions.get_mut(key) {
        match result {
            Ok(message) if matches!(action, Decision::Export) => app.uxp_host.transfer_status = message,
            Ok(message) => session.message = message,
            Err(message) => {
                session.message = message;
                session.script = Some(task);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn open() -> App {
        let mut app = App::new(Default::default(), Default::default());
        app.run("file.new", json!({"width":16,"height":12,"depth":16})).unwrap();
        app.run("layer.new.layer", json!({"name":"Original"})).unwrap();
        app
    }
    fn request(app: &App, s: &str) -> Pending {
        Pending::new(&mut json!({"name":"sample.jsx","source":s}), document(&app.session)).unwrap()
    }
    #[test]
    fn binary_frame_is_exact_and_does_not_consume_the_next_response() {
        let text = "Đường\r\n".repeat(220_000);
        let data = format!("{{\"actions\":[],\"script\":{{\"length\":{}}}}}\n{}{{\"done\":true}}\n", text.len(), text).into_bytes();
        let mut reader = &data[..];
        let mut sink = Vec::new();
        let msg = json!({"index":1,"document":{"id":1}});
        let out = super::super::exchange(&mut sink, &mut reader, msg.clone()).unwrap();
        assert_eq!(out["script"]["source"], text);
        assert_eq!(super::super::exchange(&mut sink, &mut reader, msg).unwrap()["done"], true);
        assert!(reader.is_empty());
    }
    #[test]
    fn invalid_mixed_or_truncated_frames_are_rejected() {
        let msg = json!({"index":0,"document":{"id":1}});
        let ok = json!({"actions":[],"script":{"length":1}});
        for mut invalid in [
            json!({"script":{"length":1},"blocked":"denied","actions":[]}),
            json!({"script":{"length":1},"actions":[{"_obj":"invert"}]}),
            json!({"script":{"length":0},"actions":[]}),
            json!({"script":{"length":LIMIT+1},"actions":[]}),
        ] {
            assert!(receive(&msg, &mut invalid, &mut &b"x"[..]).is_err());
        }
        for mut bytes in [&b""[..], &b"\0"[..], &b"\xff"[..]] {
            assert!(receive(&msg, &mut ok.clone(), &mut bytes).is_err());
        }
        assert!(receive(&json!({"tick":true}), &mut ok.clone(), &mut &b"x"[..]).is_err());
        for bad in ["../test.jsx", "D:\\other.jsx", "photo.png", "abc\n.jsx"] {
            assert!(Pending::new(&mut json!({"name":bad,"source":"test"}), json!({})).is_err());
        }
    }
    #[test]
    fn literal_jsx_is_undoable_and_never_dispatches_freeform_commands() {
        let mut app = open();
        let original = document(&app.session);
        for bad in ["file.close {}", "[{\"id\":\"file.close\"}]", "activeDocument.activeLayer.name = \"Changed\"; unknown();", "@JSXBIN@TEST"] {
            let req = request(&app, bad);
            assert!(local(&mut app, &req).is_err());
            assert_eq!(document(&app.session), original);
        }
        let task = request(&app, "app.activeDocument.activeLayer.name = \"Test\"; activeDocument.activeLayer.opacity = 50;");
        app.automation_input = true;
        assert!(local(&mut app, &task).is_err());
        app.automation_input = false;
        local(&mut app, &task).unwrap();
        assert_eq!(document(&app.session)["activeLayers"][0]["name"], "Test");
        assert!(local(&mut app, &task).is_err());
        app.run("edit.undo", json!({})).unwrap();
        assert_eq!(document(&app.session)["activeLayers"], original["activeLayers"]);
        app.run("edit.redo", json!({})).unwrap();
        assert_eq!(document(&app.session)["activeLayers"][0]["name"], "Test");
    }
    #[test]
    fn opaque_payload_is_only_saved_beside_a_fresh_copy() {
        let mut app = open();
        let original = document(&app.session);
        let text = "@JSXBIN@TEST\r\n";
        let mut task = request(&app, text);
        task.name = "other-file.jsx".into();
        assert!(!task.plain);
        let (path, _) = super::super::write_copy(&mut app, &std::env::temp_dir()).unwrap();
        let staged = stage("demo", &task, &path).unwrap();
        assert_eq!(staged.path.file_name().unwrap(), "Panel Action.jsx");
        assert_eq!(std::fs::read(&staged.path).unwrap(), text.as_bytes());
        assert!(stage("demo", &task, &path).is_err());
        assert_eq!(document(&app.session), original);
        std::fs::remove_file(staged.path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
    }
}
