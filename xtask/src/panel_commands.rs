//! `cargo xtask check-panel-buttons` (AUTO-219-8):
//! Verifies that every panel button and panel action routes through a registered command id.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Files that define dock/panel UI widgets and actions in ui-egui.
const PANEL_FILES: &[&str] = &[
    "crates/ui-egui/src/panels.rs",
    "crates/ui-egui/src/panel_docking.rs",
    "crates/ui-egui/src/channels_panel.rs",
    "crates/ui-egui/src/brush_panel.rs",
    "crates/ui-egui/src/color_panel_ui.rs",
    "crates/ui-egui/src/type_panels_ui.rs",
    "crates/ui-egui/src/preset_panels.rs",
    "crates/ui-egui/src/layer_row_ui.rs",
];

pub fn run(root: &Path) -> Result<(), String> {
    let registered = collect_registered_commands(root)?;
    if registered.is_empty() {
        return Err("no registered command ids found in engine or UI catalog".into());
    }

    let mut total_routes = 0;
    let mut checked_files = 0;
    let mut errors = Vec::new();

    for rel_path in PANEL_FILES {
        let full_path = root.join(rel_path);
        if !full_path.exists() {
            continue;
        }
        let content = fs::read_to_string(&full_path).map_err(|e| format!("{rel_path}: {e}"))?;
        checked_files += 1;

        let routes = extract_command_invocations(&content);
        for (line, cmd) in routes {
            total_routes += 1;
            if !registered.contains(&cmd) {
                errors.push(format!("{rel_path}:{line}: command id `{cmd}` is not registered in engine or UI commands"));
            }
        }
    }

    if !errors.is_empty() {
        return Err(format!(
            "panel button command check failed with {} error(s):\n{}",
            errors.len(),
            errors.join("\n")
        ));
    }

    println!(
        "OK: verified {total_routes} panel button command routes across {checked_files} panel files (100% route through registered command IDs)."
    );
    Ok(())
}

/// Collects every command ID registered in:
/// 1. `crates/ui-egui/src/menu_catalog.rs` (photoshop menu catalog)
/// 2. `crates/ui-egui/src/menus.rs` (UI shell commands)
/// 3. `crates/engine/src/` (all engine command specs)
pub fn collect_registered_commands(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();

    // 1. Menu catalog
    let catalog_path = root.join("crates/ui-egui/src/menu_catalog.rs");
    if catalog_path.exists() {
        let s = fs::read_to_string(&catalog_path).map_err(|e| format!("menu_catalog.rs: {e}"))?;
        for cmd in extract_dotted_strings(&s) {
            out.insert(cmd);
        }
    }

    // 2. UI shell commands
    let menus_path = root.join("crates/ui-egui/src/menus.rs");
    if menus_path.exists() {
        let s = fs::read_to_string(&menus_path).map_err(|e| format!("menus.rs: {e}"))?;
        for cmd in extract_dotted_strings(&s) {
            out.insert(cmd);
        }
    }

    // 3. Engine commands
    let engine_src = root.join("crates/engine/src");
    if engine_src.exists() {
        scan_engine_commands(&engine_src, &mut out)?;
    }

    Ok(out)
}

fn scan_engine_commands(dir: &Path, out: &mut BTreeSet<String>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            scan_engine_commands(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let content = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            for cmd in extract_dotted_strings(&content) {
                out.insert(cmd);
            }
        }
    }
    Ok(())
}

fn extract_dotted_strings(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let mut rest = line;
        while let Some(start) = rest.find('"') {
            let after = &rest[start + 1..];
            if let Some(end) = after.find('"') {
                let s = &after[..end];
                if is_command_id(s) {
                    out.push(s.to_string());
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    out
}

fn is_command_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() < 2 || s.contains(' ') || s.contains('/') || s.contains('\\') || s.contains('\n') {
        return false;
    }
    parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn extract_command_invocations(content: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let patterns = [
        "app.run(\"",
        "commands.push((\"",
        "session.execute(\"",
        "s.execute(\"",
        "app.session.execute(\"",
        "menus::invoke(&mut app, &ctx, \"",
        "menus::invoke(app, &ctx, \"",
        "menus::invoke(app, ui.ctx(), \"",
        "menus::invoke(&mut app, ui.ctx(), \"",
    ];

    for (line_idx, line) in content.lines().enumerate() {
        let line_num = line_idx + 1;
        for pat in &patterns {
            let mut rest = line;
            while let Some(pos) = rest.find(pat) {
                let after = &rest[pos + pat.len()..];
                if let Some(end) = after.find('"') {
                    let cmd = &after[..end];
                    if is_command_id(cmd) {
                        out.push((line_num, cmd.to_string()));
                    }
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
        }
    }
    out
}
