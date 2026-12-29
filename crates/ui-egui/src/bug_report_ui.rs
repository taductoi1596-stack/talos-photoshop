//! In-app bug report dialog with reviewable diagnostics (DIST-220-3).

use serde_json::{Value, json};

use crate::TalosPhotoshopApp;

pub const COMMAND: &str = "help.reportBug";
pub const SUPPORT_EMAIL: &str = crate::links::SUPPORT_EMAIL;
pub const SUPPORT_MAILTO: &str = crate::links::SUPPORT_MAILTO;

/// Format system and document diagnostics in Markdown for user review.
pub fn diagnostics(app: &TalosPhotoshopApp) -> String {
    let mut lines = Vec::new();
    lines.push("### Talos Photoshop Diagnostics".to_string());
    lines.push(format!("- **Version:** {}", talos_photoshop_engine::build_info::long_version()));
    lines.push(format!("- **Platform:** {} {}", std::env::consts::OS, std::env::consts::ARCH));
    for line in crate::gpu_status::system_info(app) {
        lines.push(format!("- {line}"));
    }
    if let Some(st) = app.session.active() {
        let (w, h) = (st.doc.size.width, st.doc.size.height);
        lines.push(format!(
            "- **Active Document:** {}×{} px, mode: {:?}, depth: {:?}, {} layers",
            w,
            h,
            st.doc.mode,
            st.doc.depth,
            st.doc.layers.len()
        ));
    }
    lines.join("\n")
}

/// Percent-encode a string for inclusion in a query parameter.
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3 / 2);
    for b in input.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                use std::fmt::Write;
                let _ = write!(out, "%{:02X}", b);
            }
        }
    }
    out
}

/// Construct the prefilled support email link.
pub fn build_issue_url(title: &str, description: &str, diag: &str) -> String {
    let desc_part = if description.trim().is_empty() {
        "<!-- Please describe what happened, steps to reproduce, and expected behavior -->"
    } else {
        description.trim()
    };
    let subject = if title.trim().is_empty() { "Talos Photoshop Bug Report" } else { title.trim() };
    let body = format!("### Description / Steps to Reproduce\n{desc_part}\n\n{diag}");
    format!("{SUPPORT_MAILTO}?subject={}&body={}", url_encode(subject), url_encode(&body))
}

/// Render the bug report dialog body.
pub fn body(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, fields: &mut serde_json::Map<String, Value>) {
    let diag = diagnostics(app);
    ui.label(tl!("Report an issue or bug with Talos Photoshop to ducoi1596@gmail.com. Review the diagnostic details below before submitting."));
    ui.add_space(8.0);

    let mut title = fields.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    ui.horizontal(|ui| {
        ui.label(tl!("Title:"));
        ui.add(egui::TextEdit::singleline(&mut title).desired_width(ui.available_width()));
    });
    fields.insert("title".into(), json!(title));

    ui.add_space(4.0);
    let mut desc = fields.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    ui.label(tl!("Steps to Reproduce / Details:"));
    ui.add(egui::TextEdit::multiline(&mut desc).desired_rows(3).desired_width(ui.available_width()));
    fields.insert("description".into(), json!(desc));

    ui.add_space(8.0);
    ui.label(tl!("Diagnostics:"));
    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(&diag).font(crate::theme::mono(11.0))).selectable(true));
    });

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if crate::widgets::secondary_button(ui, tl!("Copy Diagnostics"), 140.0).clicked() {
            ui.ctx().copy_text(diag.clone());
            app.ui.status = tl!("Diagnostics copied to clipboard").to_string();
        }
    });
}

/// Confirm action: build issue URL, open in browser if service available, and return JSON result.
pub fn confirm(app: &mut TalosPhotoshopApp, fields: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let title = fields.get("title").and_then(Value::as_str).unwrap_or("");
    let desc = fields.get("description").and_then(Value::as_str).unwrap_or("");
    let diag = diagnostics(app);
    let url = build_issue_url(title, desc, &diag);
    if let Some(open) = app.services.open_url.as_ref() {
        let _ = open(&url);
    }
    app.ui.status = "Opened support email draft in browser".into();
    Ok(json!({
        "url": url,
        "diagnostics": diag,
        "title": title,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encoding_escapes_special_characters() {
        assert_eq!(url_encode("hello world"), "hello+world");
        assert_eq!(url_encode("foo&bar=baz?"), "foo%26bar%3Dbaz%3F");
        assert_eq!(url_encode("safe-._~"), "safe-._~");
    }

    #[test]
    fn build_issue_url_contains_encoded_title_and_diagnostics() {
        let url = build_issue_url("crash on blur", "step 1", "diag info");
        assert!(url.starts_with(SUPPORT_MAILTO));
        assert!(url.contains("subject=crash+on+blur"));
        assert!(url.contains("step+1"));
        assert!(url.contains("diag+info"));
    }
}

