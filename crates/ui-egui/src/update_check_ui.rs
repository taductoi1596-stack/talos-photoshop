//! Check for Updates dialog and periodic release check (DIST-220-1).

use serde_json::{Value, json};

use crate::TalosPhotoshopApp;

pub const COMMAND: &str = "help.checkForUpdates";
pub const RELEASES_URL: &str = crate::links::WEBSITE;

/// Check if periodic release-feed update checks are enabled on this desktop.
pub fn is_periodic_check_enabled(app: &TalosPhotoshopApp) -> bool {
    app.session.prefs().general.check_for_updates
}

/// Render the Check for Updates dialog body.
pub fn body(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, _fields: &mut serde_json::Map<String, Value>) {
    let version = talos_photoshop_engine::build_info::long_version();
    ui.label(egui::RichText::new(format!("Talos Photoshop v{version}")).font(crate::theme::semibold(14.0)));
    ui.add_space(4.0);
    let template = "You are currently running Talos Photoshop v{version}.";
    ui.label(crate::i18n::fmt(tl!(template), &[("version", &version)]));
    ui.label(tl!("Official website: https://talos.giize.com/"));
    ui.add_space(8.0);

    let mut auto_check = is_periodic_check_enabled(app);
    if crate::widgets::checkbox(ui, &mut auto_check, tl!("Check for updates automatically")).changed() {
        let _ = app.run("prefs.set", json!({"path": "general.checkForUpdates", "value": auto_check}));
    }

    ui.add_space(8.0);
    if crate::widgets::secondary_button(ui, tl!("Visit Website"), 160.0).clicked() {
        crate::links::open(app, ui.ctx(), RELEASES_URL);
    }
}

/// Confirm action: open the website in browser and return JSON update status.
pub fn confirm(app: &mut TalosPhotoshopApp, _fields: &serde_json::Map<String, Value>) -> Result<Value, String> {
    if let Some(open) = app.services.open_url.as_ref() {
        let _ = open(RELEASES_URL);
    }
    app.ui.status = "Opened website in browser".into();
    Ok(json!({
        "url": RELEASES_URL,
        "version": talos_photoshop_engine::build_info::long_version(),
        "periodicCheck": is_periodic_check_enabled(app),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_check_reflects_preference() {
        let mut session = talos_photoshop_engine::Session::new();
        session.execute("prefs.set", json!({"path": "general.checkForUpdates", "value": false})).unwrap();
        let app = TalosPhotoshopApp::new(session, crate::Services::default());
        assert!(!is_periodic_check_enabled(&app));
    }
}

