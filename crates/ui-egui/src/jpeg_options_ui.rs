//! JPEG Options: the dialog File › Save As and Save a Copy ask for before writing a JPEG,
//! matching Photoshop's JPEG Options dialog (Quality 0-12, Low/Medium/High/Maximum tiers,
//! Format Options: Baseline Standard, Baseline Optimized, Progressive with 3-5 scans, and
//! estimated file size / download time).
//!
//! The save is parked in [`Prompt`] while the modal is up (egui is immediate-mode) and written
//! once answered. Cancel drops the save. Scripts and automation skip the prompt by passing
//! `jpegQuality` / `quality`.

use serde_json::{Value, json};

use crate::{ExportSettings, TalosPhotoshopApp};

/// Format options for JPEG encoding (Photoshop's Format Options).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JpegFormatOption {
    /// Standard baseline JPEG (SOF0, standard Huffman tables).
    #[default]
    BaselineStandard,
    /// Baseline JPEG with optimised Huffman tables.
    BaselineOptimized,
    /// Progressive JPEG (SOF2, multi-scan).
    Progressive { scans: u8 },
}

impl JpegFormatOption {
    pub fn name(self) -> &'static str {
        match self {
            Self::BaselineStandard => "standard",
            Self::BaselineOptimized => "optimized",
            Self::Progressive { .. } => "progressive",
        }
    }
}

/// Quality tier labels matching Photoshop's Quality dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityTier {
    Low,
    Medium,
    High,
    Maximum,
}

impl QualityTier {
    pub const ALL: [QualityTier; 4] = [QualityTier::Low, QualityTier::Medium, QualityTier::High, QualityTier::Maximum];

    pub fn from_quality(q: u8) -> Self {
        match q.min(12) {
            0..=2 => Self::Low,
            3..=5 => Self::Medium,
            6..=8 => Self::High,
            _ => Self::Maximum,
        }
    }

    pub fn default_quality(self) -> u8 {
        match self {
            Self::Low => 3,
            Self::Medium => 5,
            Self::High => 8,
            Self::Maximum => 10,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Maximum => "Maximum",
        }
    }
}

/// Maps Photoshop's 0..=12 quality scale to the standard 1..=100 JPEG encoder scale.
pub fn quality_12_to_100(q12: u8) -> u8 {
    match q12.min(12) {
        0 => 10,
        1 => 18,
        2 => 25,
        3 => 35,
        4 => 45,
        5 => 55,
        6 => 65,
        7 => 75,
        8 => 80,
        9 => 85,
        10 => 90,
        11 => 95,
        _ => 100,
    }
}

/// Maps standard 1..=100 JPEG encoder quality to Photoshop's 0..=12 scale.
pub fn quality_100_to_12(q100: u8) -> u8 {
    match q100 {
        0..=14 => 0,
        15..=21 => 1,
        22..=30 => 2,
        31..=40 => 3,
        41..=50 => 4,
        51..=60 => 5,
        61..=70 => 6,
        71..=77 => 7,
        78..=82 => 8,
        83..=87 => 9,
        88..=92 => 10,
        93..=97 => 11,
        _ => 12,
    }
}

/// Estimate compressed file size in bytes for a given image size and quality (0..=12).
pub fn estimate_file_size(width: u32, height: u32, quality: u8) -> usize {
    let q = quality.min(12) as f64;
    // Bits per pixel empirical curve from Photoshop output:
    // q=0: ~0.35 bpp, q=8: ~1.4 bpp, q=12: ~3.0 bpp.
    let bpp = 0.35 + (q / 12.0) * (q / 12.0) * 2.65;
    let payload = (width as f64 * height as f64 * bpp / 8.0) as usize;
    payload + 620 // Typical EXIF/JFIF header overhead
}

/// Estimate download time at 56.6 Kbps (Photoshop's standard modem readout: 7075 bytes/sec).
pub fn estimate_download_time_s(bytes: usize) -> f64 {
    bytes as f64 / 7075.0
}

/// A save waiting on the JPEG Options answer.
pub struct Prompt {
    /// The document that requested the save.
    pub doc: talos_photoshop_doc::DocId,
    /// Destination path.
    pub path: String,
    /// Chosen quality (0..=12).
    pub quality: u8,
    /// Format options (Baseline, Optimized, Progressive).
    pub format_option: JpegFormatOption,
    /// Save a Copy: the document keeps its own path and unsaved changes.
    pub copy: bool,
    /// Step name recorded in journal (`file.saveAs` or `file.saveACopy`).
    pub record: &'static str,
    /// Dimensions for size estimation.
    pub doc_size: (u32, u32),
}

/// `true` when `path` names a JPEG (`.jpg`, `.jpeg`, `.jpe`).
pub fn is_jpeg_path(path: &str) -> bool {
    let ext = talos_photoshop_engine::file_cmds::extension(path).unwrap_or_default().to_ascii_lowercase();
    matches!(ext.as_str(), "jpg" | "jpeg" | "jpe")
}

/// Whether saving the active document to `path` asks for JPEG Options.
pub fn wants_prompt(app: &TalosPhotoshopApp, path: &str) -> bool {
    is_jpeg_path(path) && app.session.active().is_some()
}

/// Read JPEG quality parameter from command params (`jpegQuality` or `quality`).
/// Returns quality in 0..=12 scale when supplied, or `None`.
pub fn params_quality(params: &Value) -> Option<u8> {
    if let Some(q) = params.get("jpegQuality").and_then(Value::as_u64) {
        return Some(if q <= 12 { q as u8 } else { quality_100_to_12((q as u8).min(100)) });
    }
    if let Some(q) = params.get("quality").and_then(Value::as_u64) {
        return Some(if q <= 12 { q as u8 } else { quality_100_to_12((q as u8).min(100)) });
    }
    if let Some(s) = params.get("jpegQuality").and_then(Value::as_str) {
        return match s.to_ascii_lowercase().as_str() {
            "low" => Some(3),
            "medium" => Some(5),
            "high" => Some(8),
            "maximum" => Some(10),
            _ => None,
        };
    }
    None
}

/// Read JPEG format option from params (`jpegFormat`: "standard" | "optimized" | "progressive",
/// `jpegScans`: 3..=5).
pub fn params_format(params: &Value) -> JpegFormatOption {
    let scans = params.get("jpegScans").and_then(Value::as_u64).map_or(3, |s| (s as u8).clamp(3, 5));
    match params.get("jpegFormat").and_then(Value::as_str).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("progressive") => JpegFormatOption::Progressive { scans },
        Some("optimized") => JpegFormatOption::BaselineOptimized,
        _ => JpegFormatOption::BaselineStandard,
    }
}

/// Parks the save behind the JPEG Options prompt.
pub fn park(app: &mut TalosPhotoshopApp, path: String, copy: bool, record: &'static str) -> Result<(), String> {
    if app.save_options_open() {
        return Err("Answer TIFF, Targa or JPEG Options before starting another save".into());
    }
    let st = app.session.active().ok_or("no document")?;
    let doc = st.doc.id;
    let doc_size = (st.doc.size.width, st.doc.size.height);
    // Start at document's opened file encoding quality, else High (8).
    let quality = st.doc.file_encoding.jpeg_quality.map(quality_100_to_12).unwrap_or(8);
    let format_option = JpegFormatOption::BaselineStandard;
    app.jpeg_options = Some(Prompt { doc, path, quality, format_option, copy, record, doc_size });
    Ok(())
}

/// Render the JPEG Options modal dialog.
pub fn show(app: &mut TalosPhotoshopApp, ctx: &egui::Context) {
    let Some(p) = &mut app.jpeg_options else { return };
    let (mut ok, mut cancel) = (false, false);
    let mut quality = p.quality;
    let mut format_option = p.format_option;
    let doc_size = p.doc_size;

    let modal = egui::Modal::new(egui::Id::new("jpeg-options")).show(ctx, |ui| {
        ui.set_max_width(380.0);
        ui.label(egui::RichText::new(tl!("JPEG Options")).font(crate::theme::semibold(15.0)));
        ui.add_space(4.0);
        crate::widgets::hairline(ui);
        ui.add_space(8.0);

        // Section: Image Options
        crate::widgets::section_label(ui, tl!("Image Options"));
        ui.add_space(4.0);

        // Quality Tier & DragValue
        ui.horizontal(|ui| {
            ui.label(tl!("Quality:"));
            let current_tier = QualityTier::from_quality(quality);
            egui::ComboBox::from_id_salt("jpeg_quality_tier")
                .selected_text(tl!(current_tier.label()))
                .width(100.0)
                .show_ui(ui, |ui| {
                    for tier in QualityTier::ALL {
                        if ui.selectable_label(current_tier == tier, tl!(tier.label())).clicked() {
                            quality = tier.default_quality();
                        }
                    }
                });

            let mut q_int = quality as i32;
            if ui.add(egui::DragValue::new(&mut q_int).range(0..=12).speed(0.1)).changed() {
                quality = q_int.clamp(0, 12) as u8;
            }
        });

        // Quality slider 0..=12
        let mut q_f = quality as f32;
        if ui.add(egui::Slider::new(&mut q_f, 0.0..=12.0).integer().show_value(false)).changed() {
            quality = q_f.round().clamp(0.0, 12.0) as u8;
        }

        ui.horizontal(|ui| {
            let t = crate::theme::Tokens::get(ui.ctx());
            ui.label(egui::RichText::new(tl!("small file")).size(11.0).color(t.text_dim));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(tl!("large file")).size(11.0).color(t.text_dim));
            });
        });

        ui.add_space(8.0);
        crate::widgets::hairline(ui);
        ui.add_space(8.0);

        // Section: Format Options
        crate::widgets::section_label(ui, tl!("Format Options"));
        ui.add_space(4.0);

        let current_scans = match format_option {
            JpegFormatOption::Progressive { scans } => scans,
            _ => 3,
        };

        if ui.radio(matches!(format_option, JpegFormatOption::BaselineStandard), tl!("Baseline (\"Standard\")")).clicked() {
            format_option = JpegFormatOption::BaselineStandard;
        }
        if ui.radio(matches!(format_option, JpegFormatOption::BaselineOptimized), tl!("Baseline Optimized")).clicked() {
            format_option = JpegFormatOption::BaselineOptimized;
        }
        ui.horizontal(|ui| {
            if ui.radio(matches!(format_option, JpegFormatOption::Progressive { .. }), tl!("Progressive")).clicked() {
                format_option = JpegFormatOption::Progressive { scans: current_scans };
            }
            if let JpegFormatOption::Progressive { scans } = &mut format_option {
                ui.add_space(8.0);
                ui.label(tl!("Scans:"));
                egui::ComboBox::from_id_salt("jpeg_scans")
                    .selected_text(format!("{scans}"))
                    .width(50.0)
                    .show_ui(ui, |ui| {
                        for s in [3u8, 4, 5] {
                            if ui.selectable_label(*scans == s, format!("{s}")).clicked() {
                                *scans = s;
                            }
                        }
                    });
            }
        });

        ui.add_space(8.0);
        crate::widgets::hairline(ui);
        ui.add_space(8.0);

        // Section: Size / download time estimation
        let bytes = estimate_file_size(doc_size.0, doc_size.1, quality);
        let time_s = estimate_download_time_s(bytes);
        let size_kb = bytes as f64 / 1024.0;
        let t = crate::theme::Tokens::get(ui.ctx());
        ui.label(
            egui::RichText::new(format!("~{size_kb:.1}K / {time_s:.1}s @ 56.6Kbps"))
                .size(11.5)
                .color(t.text_dim),
        );

        ui.add_space(12.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ok = crate::widgets::primary_button(ui, tl!("OK"), 84.0).clicked();
            cancel = crate::widgets::secondary_button(ui, tl!("Cancel"), 84.0).clicked();
        });
    });

    cancel |= modal.should_close();
    p.quality = quality;
    p.format_option = format_option;

    if ok || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
        confirm(app, Some(ctx));
    } else if cancel {
        app.jpeg_options = None;
        app.ui.status = tl!("Save cancelled").into();
        app.ui.status_error = false;
    }
}

/// Programmatically confirm the parked JPEG Options prompt (used in tests or scripted pipelines).
pub fn confirm(app: &mut TalosPhotoshopApp, ctx: Option<&egui::Context>) {
    let Some(p) = app.jpeg_options.take() else { return };
    let q100 = quality_12_to_100(p.quality);
    let progressive = matches!(p.format_option, JpegFormatOption::Progressive { .. });
    let optimized = matches!(p.format_option, JpegFormatOption::BaselineOptimized | JpegFormatOption::Progressive { .. });

    let settings = ExportSettings {
        jpeg_quality: Some(q100),
        jpeg_progressive: progressive,
        jpeg_optimized: optimized,
        ..app.save_settings()
    };
    let step = json!({
        "path": p.path,
        "jpegQuality": p.quality,
        "jpegFormat": p.format_option.name(),
    });
    let written = app.with_document(p.doc, |app| app.write_document(p.path, &settings, p.copy));
    if written.is_ok() {
        app.session.journal.push((p.record.into(), step));
    }
    match written {
        Err(e) => {
            app.ui.status = crate::i18n::fmt(tl!("Save failed: {error}"), &[("error", &e)]);
            app.ui.status_error = true;
        }
        Ok(Some(_)) if !p.copy => {
            if let Some(ctx) = ctx {
                crate::discard_ui::saved_document(app, ctx, p.doc);
            }
        }
        Ok(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_mapping_roundtrip_and_bounds() {
        assert_eq!(quality_12_to_100(0), 10);
        assert_eq!(quality_12_to_100(8), 80);
        assert_eq!(quality_12_to_100(12), 100);
        assert_eq!(quality_12_to_100(20), 100);

        assert_eq!(quality_100_to_12(10), 0);
        assert_eq!(quality_100_to_12(80), 8);
        assert_eq!(quality_100_to_12(100), 12);

        for q12 in 0..=12 {
            let q100 = quality_12_to_100(q12);
            assert_eq!(quality_100_to_12(q100), q12, "roundtrip for {q12} -> {q100}");
        }
    }

    #[test]
    fn quality_tiers() {
        assert_eq!(QualityTier::from_quality(0), QualityTier::Low);
        assert_eq!(QualityTier::from_quality(3), QualityTier::Medium);
        assert_eq!(QualityTier::from_quality(8), QualityTier::High);
        assert_eq!(QualityTier::from_quality(10), QualityTier::Maximum);
        assert_eq!(QualityTier::from_quality(12), QualityTier::Maximum);
    }

    #[test]
    fn file_path_detection() {
        assert!(is_jpeg_path("photo.jpg"));
        assert!(is_jpeg_path("image.JPEG"));
        assert!(is_jpeg_path("/path/to/test.jpe"));
        assert!(!is_jpeg_path("photo.png"));
        assert!(!is_jpeg_path("photo.tga"));
        assert!(!is_jpeg_path("document.psd"));
    }

    #[test]
    fn size_estimation_is_positive_and_monotonic() {
        let (w, h) = (800, 600);
        let low = estimate_file_size(w, h, 0);
        let mid = estimate_file_size(w, h, 5);
        let hi = estimate_file_size(w, h, 12);
        assert!(low < mid, "low {low} < mid {mid}");
        assert!(mid < hi, "mid {mid} < hi {hi}");
        assert!(estimate_download_time_s(low) > 0.0);
    }

    #[test]
    fn params_parsing() {
        assert_eq!(params_quality(&json!({"jpegQuality": 8})), Some(8));
        assert_eq!(params_quality(&json!({"jpegQuality": 80})), Some(8));
        assert_eq!(params_quality(&json!({"quality": 10})), Some(10));
        assert_eq!(params_quality(&json!({"jpegQuality": "high"})), Some(8));
        assert_eq!(params_quality(&json!({})), None);

        assert_eq!(params_format(&json!({"jpegFormat": "standard"})), JpegFormatOption::BaselineStandard);
        assert_eq!(params_format(&json!({"jpegFormat": "optimized"})), JpegFormatOption::BaselineOptimized);
        assert_eq!(params_format(&json!({"jpegFormat": "progressive", "jpegScans": 4})), JpegFormatOption::Progressive { scans: 4 });
    }
}

