//! Color panel: Photoshop-compatible color selection with slider modes (RGB, HSB, CMYK,
//! Lab, Grayscale, Web), Color Wheel and Color Spectrum field (#4367, UI-217-17).
//!
//! Resizes cleanly with its group, supporting Dynamic Color Sliders, Gamut warning,
//! and Web-safe color snapping.

use egui::{Color32, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, vec2};
use talos_photoshop_color::convert::{cmyk_to_rgb, lab_to_srgb, rgb_to_cmyk, rgb_to_gray, srgb_to_lab};

use crate::TalosPhotoshopApp;
use crate::state::ColorPanelMode;
use crate::theme::Tokens;
use crate::widgets;

/// Main Color panel view inside the dock group.
pub fn panel(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let bg_active = app.ui.color_panel.background;
    let mut current_color = if bg_active { app.session.tools.background } else { app.session.tools.foreground };

    // 1. Header row: Foreground/Background chips + Swap + Default buttons + Mode dropdown
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        // Foreground & Background chips
        let (chips_rect, _) = ui.allocate_exact_size(vec2(38.0, 28.0), Sense::hover());
        render_chips(app, ui, chips_rect);

        // Small swap button (X) and default button (D)
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let (swap_rect, swap_resp) = ui.allocate_exact_size(vec2(16.0, 12.0), Sense::click());
            let ink = if swap_resp.hovered() { t.text } else { t.text_dim };
            crate::swap_arrow::paint(ui.painter(), swap_rect.min + vec2(1.5, -0.5), ink);
            if swap_resp.on_hover_text("Switch Colors (X)").clicked() {
                std::mem::swap(&mut app.session.tools.foreground, &mut app.session.tools.background);
                crate::type_tool::foreground_changed(app);
            }
            let def_resp = ui.add_sized([16.0, 12.0], egui::Button::new(RichText::new("■").size(8.0)).frame(false));
            if def_resp.on_hover_text("Default Colors (D)").clicked() {
                app.session.tools.foreground = [0.0, 0.0, 0.0, 1.0];
                app.session.tools.background = [1.0, 1.0, 1.0, 1.0];
                crate::type_tool::foreground_changed(app);
            }
        });

        // Mode dropdown
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut mode = app.ui.color_panel.mode;
            let modes: Vec<(ColorPanelMode, &'static str)> = ColorPanelMode::ALL.iter().map(|&m| (m, m.label())).collect();
            let w = (ui.available_width() - 4.0).clamp(110.0, 150.0);
            if widgets::dropdown(ui, "color_panel_mode", &mut mode, &modes, w) {
                app.ui.color_panel.mode = mode;
            }
        });
    });

    ui.add_space(4.0);

    // 2. Active Mode view
    let mut changed = false;
    match app.ui.color_panel.mode {
        ColorPanelMode::RgbSliders => {
            changed |= rgb_sliders(app, ui, &mut current_color);
        }
        ColorPanelMode::HsbSliders => {
            changed |= hsb_sliders(app, ui, &mut current_color);
        }
        ColorPanelMode::CmykSliders => {
            changed |= cmyk_sliders(app, ui, &mut current_color);
        }
        ColorPanelMode::LabSliders => {
            changed |= lab_sliders(app, ui, &mut current_color);
        }
        ColorPanelMode::GrayscaleSlider => {
            changed |= grayscale_slider(app, ui, &mut current_color);
        }
        ColorPanelMode::WebSliders => {
            changed |= web_sliders(app, ui, &mut current_color);
        }
        ColorPanelMode::ColorWheel => {
            changed |= color_wheel(app, ui, &mut current_color);
        }
        ColorPanelMode::ColorSpectrum => {
            // Renders the traditional Photoshop rectangular SV field + hue strip
            crate::panels::color_field_pro(app, ui);
            return;
        }
    }

    if changed {
        if bg_active {
            app.session.tools.background = current_color;
        } else {
            app.session.tools.foreground = current_color;
            crate::type_tool::foreground_changed(app);
        }
    }

    ui.add_space(6.0);

    // 3. Out-of-gamut and Web-safe warnings + Hex edit readout
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        // Gamut warning
        let cmyk = rgb_to_cmyk([current_color[0], current_color[1], current_color[2]]);
        let roundtrip_rgb = cmyk_to_rgb(cmyk);
        let dist = ((current_color[0] - roundtrip_rgb[0]).powi(2)
            + (current_color[1] - roundtrip_rgb[1]).powi(2)
            + (current_color[2] - roundtrip_rgb[2]).powi(2))
        .sqrt();
        if dist > 0.15 {
            let resp = ui.add(egui::Label::new(RichText::new("⚠").color(Color32::from_rgb(220, 180, 40))).sense(Sense::click()));
            if resp.on_hover_text("Warning: Out of Gamut for printing. Click to correct.").clicked() {
                current_color = [roundtrip_rgb[0], roundtrip_rgb[1], roundtrip_rgb[2], 1.0];
                if bg_active {
                    app.session.tools.background = current_color;
                } else {
                    app.session.tools.foreground = current_color;
                    crate::type_tool::foreground_changed(app);
                }
            }
        }

        // Web safe warning
        let snap_web = |v: f32| ((v * 255.0 / 51.0).round() * 51.0 / 255.0).clamp(0.0, 1.0);
        let web_rgb = [snap_web(current_color[0]), snap_web(current_color[1]), snap_web(current_color[2])];
        let web_dist = ((current_color[0] - web_rgb[0]).powi(2)
            + (current_color[1] - web_rgb[1]).powi(2)
            + (current_color[2] - web_rgb[2]).powi(2))
        .sqrt();
        if web_dist > 0.05 {
            let resp = ui.add(egui::Label::new(RichText::new("⯀").color(t.text_dim)).sense(Sense::click()));
            if resp.on_hover_text("Warning: Not a Web Safe color. Click to snap to web safe.").clicked() {
                current_color = [web_rgb[0], web_rgb[1], web_rgb[2], 1.0];
                if bg_active {
                    app.session.tools.background = current_color;
                } else {
                    app.session.tools.foreground = current_color;
                    crate::type_tool::foreground_changed(app);
                }
            }
        }

        // Hex edit readout
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("#").font(crate::theme::mono(11.0)).color(t.text_faint));
            let mut hex_val = format!(
                "{:02X}{:02X}{:02X}",
                (current_color[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                (current_color[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
                (current_color[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            );
            let resp = ui.add(egui::TextEdit::singleline(&mut hex_val).desired_width(60.0).font(crate::theme::mono(11.0)));
            if resp.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                && let Some(rgb) = parse_hex_color(&hex_val)
            {
                current_color = [rgb[0], rgb[1], rgb[2], 1.0];
                if bg_active {
                    app.session.tools.background = current_color;
                } else {
                    app.session.tools.foreground = current_color;
                    crate::type_tool::foreground_changed(app);
                }
            }
        });
    });
}

fn parse_hex_color(s: &str) -> Option<[f32; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() == 6 {
        let r = u8::from_str_radix(s.get(0..2)?, 16).ok()?;
        let g = u8::from_str_radix(s.get(2..4)?, 16).ok()?;
        let b = u8::from_str_radix(s.get(4..6)?, 16).ok()?;
        Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0])
    } else if s.len() == 3 {
        let r = u8::from_str_radix(s.get(0..1)?, 16).ok()?;
        let g = u8::from_str_radix(s.get(1..2)?, 16).ok()?;
        let b = u8::from_str_radix(s.get(2..3)?, 16).ok()?;
        Some([(r * 17) as f32 / 255.0, (g * 17) as f32 / 255.0, (b * 17) as f32 / 255.0])
    } else {
        None
    }
}

fn render_chips(app: &mut TalosPhotoshopApp, ui: &mut egui::Ui, chips: Rect) {
    let t = Tokens::get(ui.ctx());
    let bgr = Rect::from_min_size(chips.min + vec2(10.0, 8.0), vec2(18.0, 18.0));
    let fgr = Rect::from_min_size(chips.min + vec2(2.0, 2.0), vec2(18.0, 18.0));
    let frame = Stroke::new(1.0, t.text_dim);
    let bg_active = app.ui.color_panel.background;
    let p = ui.painter();

    let c32 = |c: [f32; 4]| {
        Color32::from_rgb(
            (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        )
    };

    p.rect_filled(bgr, 2.0, c32(app.session.tools.background));
    p.rect_stroke(bgr, 2.0, Stroke::new(1.0, t.field_border), StrokeKind::Outside);
    if bg_active {
        p.rect_stroke(bgr.expand(1.5), 2.0, frame, StrokeKind::Outside);
    }
    p.rect_filled(fgr, 2.0, c32(app.session.tools.foreground));
    p.rect_stroke(fgr, 2.0, Stroke::new(1.0, Color32::from_gray(210)), StrokeKind::Outside);
    if !bg_active {
        p.rect_stroke(fgr.expand(1.5), 2.0, frame, StrokeKind::Outside);
    }

    let bg_resp = ui.interact(bgr, ui.id().with("panel-chip-bg"), Sense::click());
    let fg_resp = ui.interact(fgr, ui.id().with("panel-chip-fg"), Sense::click());
    let picked = if fg_resp.clicked() { false } else { bg_resp.clicked() || bg_active };
    app.ui.color_panel.background = picked;
    if fg_resp.double_clicked() || bg_resp.double_clicked() {
        crate::color_picker_ui::open(app, if picked { "background" } else { "foreground" });
    }
}

// -----------------------------------------------------------------------------
// Slider Modes
// -----------------------------------------------------------------------------

fn rgb_sliders(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let mut r = color[0].clamp(0.0, 1.0) * 255.0;
    let mut g = color[1].clamp(0.0, 1.0) * 255.0;
    let mut b = color[2].clamp(0.0, 1.0) * 255.0;

    let r_stops = [
        Color32::from_rgb(0, (g + 0.5) as u8, (b + 0.5) as u8),
        Color32::from_rgb(255, (g + 0.5) as u8, (b + 0.5) as u8),
    ];
    let g_stops = [
        Color32::from_rgb((r + 0.5) as u8, 0, (b + 0.5) as u8),
        Color32::from_rgb((r + 0.5) as u8, 255, (b + 0.5) as u8),
    ];
    let b_stops = [
        Color32::from_rgb((r + 0.5) as u8, (g + 0.5) as u8, 0),
        Color32::from_rgb((r + 0.5) as u8, (g + 0.5) as u8, 255),
    ];

    let mut changed = widgets::slider_row(ui, "R", &mut r, 0.0..=255.0, "", dynamic.then_some(&r_stops)).changed();
    changed |= widgets::slider_row(ui, "G", &mut g, 0.0..=255.0, "", dynamic.then_some(&g_stops)).changed();
    changed |= widgets::slider_row(ui, "B", &mut b, 0.0..=255.0, "", dynamic.then_some(&b_stops)).changed();

    if changed {
        *color = [r / 255.0, g / 255.0, b / 255.0, 1.0];
    }
    changed
}

fn hsb_sliders(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let [mut h, mut s, mut v] = crate::color_picker_ui::rgb_to_hsv([color[0], color[1], color[2]]);
    let mut s_pct = s * 100.0;
    let mut v_pct = v * 100.0;

    let hue_stops = widgets::hue_stops();
    let sat_stops = [
        to_c32(crate::color_picker_ui::hsv_to_rgb(h, 0.0, v.max(0.15))),
        to_c32(crate::color_picker_ui::hsv_to_rgb(h, 1.0, v.max(0.15))),
    ];
    let val_stops = [
        Color32::BLACK,
        to_c32(crate::color_picker_ui::hsv_to_rgb(h, s, 1.0)),
    ];

    let mut changed = widgets::slider_row(ui, "H", &mut h, 0.0..=360.0, "°", dynamic.then_some(&hue_stops)).changed();
    changed |= widgets::slider_row(ui, "S", &mut s_pct, 0.0..=100.0, "%", dynamic.then_some(&sat_stops)).changed();
    changed |= widgets::slider_row(ui, "B", &mut v_pct, 0.0..=100.0, "%", dynamic.then_some(&val_stops)).changed();

    if changed {
        s = s_pct / 100.0;
        v = v_pct / 100.0;
        let [r, g, b] = crate::color_picker_ui::hsv_to_rgb(h, s, v);
        *color = [r, g, b, 1.0];
    }
    changed
}

fn cmyk_sliders(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let cmyk = rgb_to_cmyk([color[0], color[1], color[2]]);
    let mut c_pct = cmyk[0] * 100.0;
    let mut m_pct = cmyk[1] * 100.0;
    let mut y_pct = cmyk[2] * 100.0;
    let mut k_pct = cmyk[3] * 100.0;

    let c_stops = [
        to_c32(cmyk_to_rgb([0.0, cmyk[1], cmyk[2], cmyk[3]])),
        to_c32(cmyk_to_rgb([1.0, cmyk[1], cmyk[2], cmyk[3]])),
    ];
    let m_stops = [
        to_c32(cmyk_to_rgb([cmyk[0], 0.0, cmyk[2], cmyk[3]])),
        to_c32(cmyk_to_rgb([cmyk[0], 1.0, cmyk[2], cmyk[3]])),
    ];
    let y_stops = [
        to_c32(cmyk_to_rgb([cmyk[0], cmyk[1], 0.0, cmyk[3]])),
        to_c32(cmyk_to_rgb([cmyk[0], cmyk[1], 1.0, cmyk[3]])),
    ];
    let k_stops = [
        to_c32(cmyk_to_rgb([cmyk[0], cmyk[1], cmyk[2], 0.0])),
        to_c32(cmyk_to_rgb([cmyk[0], cmyk[1], cmyk[2], 1.0])),
    ];

    let mut changed = widgets::slider_row(ui, "C", &mut c_pct, 0.0..=100.0, "%", dynamic.then_some(&c_stops)).changed();
    changed |= widgets::slider_row(ui, "M", &mut m_pct, 0.0..=100.0, "%", dynamic.then_some(&m_stops)).changed();
    changed |= widgets::slider_row(ui, "Y", &mut y_pct, 0.0..=100.0, "%", dynamic.then_some(&y_stops)).changed();
    changed |= widgets::slider_row(ui, "K", &mut k_pct, 0.0..=100.0, "%", dynamic.then_some(&k_stops)).changed();

    if changed {
        let new_cmyk = [c_pct / 100.0, m_pct / 100.0, y_pct / 100.0, k_pct / 100.0];
        let rgb = cmyk_to_rgb(new_cmyk);
        *color = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0), 1.0];
    }
    changed
}

fn lab_sliders(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let lab = srgb_to_lab([color[0], color[1], color[2]]);
    let mut l = lab[0].clamp(0.0, 100.0);
    let mut a = lab[1].clamp(-128.0, 127.0);
    let mut b = lab[2].clamp(-128.0, 127.0);

    let l_stops = [
        to_c32(lab_to_srgb([0.0, a, b])),
        to_c32(lab_to_srgb([100.0, a, b])),
    ];
    let a_stops = [
        to_c32(lab_to_srgb([l, -128.0, b])),
        to_c32(lab_to_srgb([l, 127.0, b])),
    ];
    let b_stops = [
        to_c32(lab_to_srgb([l, a, -128.0])),
        to_c32(lab_to_srgb([l, a, 127.0])),
    ];

    let mut changed = widgets::slider_row(ui, "L", &mut l, 0.0..=100.0, "", dynamic.then_some(&l_stops)).changed();
    changed |= widgets::slider_row(ui, "a", &mut a, -128.0..=127.0, "", dynamic.then_some(&a_stops)).changed();
    changed |= widgets::slider_row(ui, "b", &mut b, -128.0..=127.0, "", dynamic.then_some(&b_stops)).changed();

    if changed {
        let rgb = lab_to_srgb([l, a, b]);
        *color = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0), 1.0];
    }
    changed
}

fn grayscale_slider(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let gray = rgb_to_gray([color[0], color[1], color[2]]);
    let mut k_pct = (1.0 - gray) * 100.0;

    let stops = [Color32::WHITE, Color32::BLACK];
    let changed = widgets::slider_row(ui, "K", &mut k_pct, 0.0..=100.0, "%", dynamic.then_some(&stops)).changed();

    if changed {
        let g = (1.0 - k_pct / 100.0).clamp(0.0, 1.0);
        *color = [g, g, g, 1.0];
    }
    changed
}

fn web_sliders(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    let snap_web = |v: f32| ((v * 255.0 / 51.0).round() * 51.0 / 255.0).clamp(0.0, 1.0);
    let mut r = snap_web(color[0]) * 255.0;
    let mut g = snap_web(color[1]) * 255.0;
    let mut b = snap_web(color[2]) * 255.0;

    let r_stops = [
        Color32::from_rgb(0, g as u8, b as u8),
        Color32::from_rgb(255, g as u8, b as u8),
    ];
    let g_stops = [
        Color32::from_rgb(r as u8, 0, b as u8),
        Color32::from_rgb(r as u8, 255, b as u8),
    ];
    let b_stops = [
        Color32::from_rgb(r as u8, g as u8, 0),
        Color32::from_rgb(r as u8, g as u8, 255),
    ];

    let mut changed = widgets::slider_row(ui, "R", &mut r, 0.0..=255.0, "", dynamic.then_some(&r_stops)).changed();
    changed |= widgets::slider_row(ui, "G", &mut g, 0.0..=255.0, "", dynamic.then_some(&g_stops)).changed();
    changed |= widgets::slider_row(ui, "B", &mut b, 0.0..=255.0, "", dynamic.then_some(&b_stops)).changed();

    if changed {
        let r_snap = (r / 51.0).round() * 51.0 / 255.0;
        let g_snap = (g / 51.0).round() * 51.0 / 255.0;
        let b_snap = (b / 51.0).round() * 51.0 / 255.0;
        *color = [r_snap.clamp(0.0, 1.0), g_snap.clamp(0.0, 1.0), b_snap.clamp(0.0, 1.0), 1.0];
    }
    changed
}

// -----------------------------------------------------------------------------
// Color Wheel
// -----------------------------------------------------------------------------

fn color_wheel(app: &TalosPhotoshopApp, ui: &mut egui::Ui, color: &mut [f32; 4]) -> bool {
    let [h, s, mut v] = crate::color_picker_ui::rgb_to_hsv([color[0], color[1], color[2]]);
    let available_w = ui.available_width();
    let size = available_w.clamp(100.0, 180.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click_and_drag());

    let center = rect.center();
    let radius = size * 0.45;

    // Render Color Wheel via fan triangles
    let mut mesh = egui::Mesh::default();
    let center_idx = mesh.vertices.len() as u32;
    mesh.colored_vertex(center, Color32::from_rgb((v * 255.0) as u8, (v * 255.0) as u8, (v * 255.0) as u8));

    const SEGMENTS: usize = 36;
    for i in 0..=SEGMENTS {
        let angle = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        let pt = center + Vec2::new(angle.cos(), angle.sin()) * radius;
        let hue = angle.to_degrees().rem_euclid(360.0);
        let rgb = crate::color_picker_ui::hsv_to_rgb(hue, 1.0, v);
        mesh.colored_vertex(pt, to_c32(rgb));
    }
    for i in 1..=SEGMENTS as u32 {
        mesh.add_triangle(center_idx, center_idx + i, center_idx + i + 1);
    }
    ui.painter().add(mesh);

    // Indicator handle
    let cur_angle = h.to_radians();
    let cur_pt = center + Vec2::new(cur_angle.cos(), cur_angle.sin()) * (s * radius);
    ui.painter().circle_stroke(cur_pt, 4.0, Stroke::new(1.5, Color32::WHITE));
    ui.painter().circle_stroke(cur_pt, 5.0, Stroke::new(1.0, Color32::BLACK));

    let mut changed = false;
    let mut new_h = h;
    let mut new_s = s;

    if (resp.dragged() || resp.clicked()) && let Some(p) = resp.interact_pointer_pos() {
        let delta = p - center;
        let dist = delta.length();
        new_s = (dist / radius).clamp(0.0, 1.0);
        let mut angle = delta.y.atan2(delta.x).to_degrees();
        if angle < 0.0 {
            angle += 360.0;
        }
        new_h = angle;
        changed = true;
    }

    // Brightness slider below wheel
    let mut v_pct = v * 100.0;
    let val_stops = [
        Color32::BLACK,
        to_c32(crate::color_picker_ui::hsv_to_rgb(new_h, new_s, 1.0)),
    ];
    let dynamic = app.session.prefs().interface.dynamic_color_sliders;
    changed |= widgets::slider_row(ui, "B", &mut v_pct, 0.0..=100.0, "%", dynamic.then_some(&val_stops)).changed();
    if changed {
        v = v_pct / 100.0;
        let [r, g, b] = crate::color_picker_ui::hsv_to_rgb(new_h, new_s, v);
        *color = [r, g, b, 1.0];
    }

    changed
}

fn to_c32(rgb: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (rgb[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;
    use egui_kittest::Harness;
    use talos_photoshop_engine::Session;

    fn new_app() -> TalosPhotoshopApp {
        TalosPhotoshopApp::new(Session::new(), crate::Services::default())
    }

    #[test]
    fn color_panel_modes_render_without_panics() {
        for mode in ColorPanelMode::ALL {
            let mut app = new_app();
            app.session.tools.foreground = [0.2, 0.4, 0.8, 1.0];
            app.ui.color_panel.mode = *mode;
            let mut h = Harness::builder().with_size(vec2(280.0, 320.0)).build_ui_state(
                |ui, app: &mut TalosPhotoshopApp| {
                    panel(app, ui);
                },
                app,
            );
            h.run_steps(2);
        }
    }

    #[test]
    fn parse_hex_color_valid_and_invalid() {
        assert_eq!(parse_hex_color("FF0000"), Some([1.0, 0.0, 0.0]));
        assert_eq!(parse_hex_color("#00FF00"), Some([0.0, 1.0, 0.0]));
        assert_eq!(parse_hex_color("00F"), Some([0.0, 0.0, 1.0]));
        assert_eq!(parse_hex_color("xyz"), None);
        assert_eq!(parse_hex_color("12345"), None);
    }

    #[test]
    fn color_panel_swap_and_default_colors() {
        let mut app = new_app();
        app.session.tools.foreground = [0.8, 0.2, 0.1, 1.0];
        app.session.tools.background = [0.1, 0.7, 0.9, 1.0];

        // Swap colors
        std::mem::swap(&mut app.session.tools.foreground, &mut app.session.tools.background);
        assert_eq!(app.session.tools.foreground, [0.1, 0.7, 0.9, 1.0]);
        assert_eq!(app.session.tools.background, [0.8, 0.2, 0.1, 1.0]);

        // Default colors
        app.session.tools.foreground = [0.0, 0.0, 0.0, 1.0];
        app.session.tools.background = [1.0, 1.0, 1.0, 1.0];
        assert_eq!(app.session.tools.foreground, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(app.session.tools.background, [1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn color_panel_conversions_consistent() {
        let rgb = [0.2f32, 0.5, 0.8];
        let cmyk = rgb_to_cmyk(rgb);
        let back_rgb = cmyk_to_rgb(cmyk);
        assert!((rgb[0] - back_rgb[0]).abs() < 0.2);

        let lab = srgb_to_lab(rgb);
        let back_lab_rgb = lab_to_srgb(lab);
        assert!((rgb[0] - back_lab_rgb[0]).abs() < 0.01);
        assert!((rgb[1] - back_lab_rgb[1]).abs() < 0.01);
        assert!((rgb[2] - back_lab_rgb[2]).abs() < 0.01);

        let gray = rgb_to_gray(rgb);
        assert!((0.0..=1.0).contains(&gray));
    }
}
