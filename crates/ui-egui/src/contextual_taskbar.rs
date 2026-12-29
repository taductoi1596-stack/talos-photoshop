//! Contextual Task Bar (Photoshop 2026 AI Parity, G13 Step 2).
//!
//! A floating, pill-shaped toolbar that follows the user's focus on the canvas:
//! - Selection mode: Generative Fill prompt bar, Generate button, Engine selector,
//!   and quick selection actions (Select & Mask, Invert, Deselect).
//! - Crop mode: Generative Expand, Confirm, and Cancel buttons.
//! - Generative layer mode: Variations stepper (< 1 / 3 >), Regenerate, and Delete.
//! - Default / Idle mode: Text-to-Image prompt bar, Select Subject, and Remove Background.

use egui::{Align2, Color32, Id, Margin, Pos2, Rect, Sense, Stroke, vec2};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::TalosPhotoshopApp;
use crate::canvas::ViewXform;
use crate::state::Tool;
use crate::theme::Tokens;

/// Persistent & runtime state for the Contextual Task Bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextualTaskbarState {
    /// Whether the task bar is visible (toggled via Window/View menu or '...' menu).
    pub visible: bool,
    /// Whether the user has pinned the task bar to a fixed screen position.
    pub pinned: bool,
    /// User-pinned position in screen coordinates, if pinned.
    pub pinned_pos: Option<[f32; 2]>,
    /// Currently dragged position if manually moved, if not using automatic follow.
    pub current_pos: Option<[f32; 2]>,
    /// Active text prompt in the Generative Fill text field.
    pub prompt: String,
    /// Selected generation engine: "auto" or "local".
    pub selected_engine: String,
    /// Flag indicating whether generation is currently running.
    pub is_generating: bool,
    /// Transient popup menu open state for the "..." options menu.
    #[serde(skip)]
    pub menu_open: bool,
    /// Transient engine picker popup open state.
    #[serde(skip)]
    pub engine_menu_open: bool,
    /// Active variation index (0-based) for the active generative layer.
    #[serde(default)]
    pub active_variation: usize,
    /// Total variations count for the active generative layer.
    #[serde(default = "default_variations_count")]
    pub variations_count: usize,
    /// Last error encountered during generative actions, shown in a floating banner under the taskbar.
    #[serde(skip)]
    pub last_error: Option<String>,
    /// Transient pending command queued to execute while showing the loading state.
    #[serde(skip)]
    pub pending_cmd: Option<(&'static str, serde_json::Value)>,
    /// Whether the pending command was queued on the current frame.
    #[serde(skip)]
    pub just_queued: bool,
    /// Active background engine job ID for a non-blocking generative task.
    #[serde(skip)]
    pub active_job_id: Option<u64>,
    /// Command ID associated with `active_job_id`.
    #[serde(skip)]
    pub active_job_cmd: Option<&'static str>,
    /// Last active generative layer ID observed, used to sync `active_variation` when switching layers.
    #[serde(skip)]
    pub last_generative_layer: Option<u64>,
    /// Per-layer selected variation index (0-based) across multiple Generative layers on the same canvas.
    #[serde(skip)]
    pub layer_active_variation: std::collections::HashMap<u64, usize>,
    /// Display name of an attached Reference Image (Photoshop 2027 Reference Image parity).
    #[serde(default)]
    pub reference_image_name: Option<String>,
    /// Data URI (`data:image/png;base64,...`) of the attached Reference Image passed to the engine.
    #[serde(skip)]
    pub reference_image_uri: Option<String>,
    /// Cached Restyle `Style Strength` slider value (`0..=100`).
    #[serde(default = "default_style_strength")]
    pub restyle_strength: f32,
    /// Cached Restyle `Preserve Color` slider value (`0..=100`).
    #[serde(default = "default_preserve_color")]
    pub preserve_color: f32,
    /// Cached Restyle `Preserve Fine Detail` slider value (`0..=100`).
    #[serde(default = "default_preserve_detail")]
    pub preserve_detail: f32,
    /// Whether the compact Restyle slider popup is open from the Contextual Task Bar.
    #[serde(skip)]
    pub restyle_sliders_open: bool,
    /// Selected local AI model ("flux", "flux-turbo", "flux-krea", "qwen-edit", "flux-2-klein", "flux-kontext", "flux-fill", "z-image", "comfyui", "sd-webui", "auto", or "local").
    #[serde(default = "default_selected_model")]
    pub selected_model: String,
    /// Whether the Contextual Task Bar is expanded into the 2-row prompt input bar (Screenshots 6 & 8).
    #[serde(default)]
    pub prompt_expanded: bool,
    /// Whether the expanded prompt bar is currently in Generative Restyle mode.
    #[serde(default)]
    pub restyle_open: bool,
    /// Transient `"Choose a model"` floating popover state.
    #[serde(skip)]
    pub model_picker_open: bool,
    /// Active tab in `"Choose a model"` (`0` = Built-in, `1` = Local Server).
    #[serde(default = "default_model_picker_tab")]
    pub model_picker_tab: u8,
    /// Transient quick preset/AI menu open state on the compact idle bar.
    #[serde(skip)]
    pub preset_menu_open: bool,
}

fn default_variations_count() -> usize {
    3
}

fn default_style_strength() -> f32 {
    75.0
}

fn default_preserve_color() -> f32 {
    35.0
}

fn default_preserve_detail() -> f32 {
    50.0
}

fn default_selected_model() -> String {
    "flux".to_string()
}

fn default_model_picker_tab() -> u8 {
    1
}

/// Metadata for one Built-in or Local FLUX / ComfyUI / SD model in `"Choose a model"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiModelSpec {
    pub id: &'static str,
    pub partner: bool,
    pub badge: &'static str,
    pub short_label: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub engine: &'static str,
}

pub const AI_MODELS: &[AiModelSpec] = &[
    AiModelSpec {
        id: "auto",
        partner: false,
        badge: "TL",
        short_label: "Local Auto",
        title: "Talos Photoshop Local Auto",
        subtitle: "Auto-selects FLUX / Z-Image / SD on ComfyUI (:8188) or SD WebUI (:7860)",
        engine: "auto",
    },
    AiModelSpec {
        id: "local",
        partner: false,
        badge: "TL",
        short_label: "Offline Local",
        title: "Offline Content-Aware & ONNX",
        subtitle: "100% offline algorithms & Moebius ONNX (no server required)",
        engine: "local",
    },
    AiModelSpec {
        id: "flux",
        partner: true,
        badge: "flux",
        short_label: "FLUX.1 dev",
        title: "FLUX.1 dev (ComfyUI)",
        subtitle: "Runs local flux1-dev via ComfyUI (127.0.0.1:8188, no API key)",
        engine: "auto",
    },
    AiModelSpec {
        id: "flux-turbo",
        partner: true,
        badge: "flux",
        short_label: "FLUX Turbo 8s",
        title: "FLUX.1 Turbo (8-Step)",
        subtitle: "8-step fast FLUX via flux_turbo_8steps LoRA (~25s)",
        engine: "auto",
    },
    AiModelSpec {
        id: "flux-krea",
        partner: true,
        badge: "flux",
        short_label: "FLUX.1 Krea",
        title: "FLUX.1 Krea dev (ComfyUI)",
        subtitle: "Natural photorealism, texture & skin lighting (FP8)",
        engine: "auto",
    },
    AiModelSpec {
        id: "qwen-edit",
        partner: true,
        badge: "QW",
        short_label: "Qwen Edit",
        title: "Qwen-Image-Edit 2511 (ComfyUI)",
        subtitle: "Instruction editing & sharp banner typography (Q4 GGUF)",
        engine: "auto",
    },
    AiModelSpec {
        id: "flux-2-klein",
        partner: true,
        badge: "flux",
        short_label: "FLUX.2 Klein",
        title: "FLUX.2 Klein 9B (ComfyUI)",
        subtitle: "Next-gen FLUX.2 fast 4-step photoreal & text (FP8 / Q8 GGUF)",
        engine: "auto",
    },
    AiModelSpec {
        id: "flux-kontext",
        partner: true,
        badge: "flux",
        short_label: "FLUX Kontext",
        title: "FLUX.1 Kontext (ComfyUI)",
        subtitle: "Image editing & reference variations via local ComfyUI",
        engine: "auto",
    },
    AiModelSpec {
        id: "flux-fill",
        partner: true,
        badge: "flux",
        short_label: "FLUX Fill",
        title: "FLUX.1 Fill (ComfyUI)",
        subtitle: "Selection inpainting / Generative Fill via FLUX.1-Fill in ComfyUI",
        engine: "auto",
    },
    AiModelSpec {
        id: "z-image",
        partner: true,
        badge: "CF",
        short_label: "Z-Image Turbo",
        title: "Z-Image Turbo (ComfyUI)",
        subtitle: "Fast 8-step local generation via z_image_turbo in ComfyUI",
        engine: "auto",
    },
    AiModelSpec {
        id: "comfyui",
        partner: true,
        badge: "CF",
        short_label: "ComfyUI Auto",
        title: "ComfyUI Workflow (Local)",
        subtitle: "Auto-picks best FLUX / Z-Image / SD at 127.0.0.1:8188",
        engine: "auto",
    },
    AiModelSpec {
        id: "sd-webui",
        partner: true,
        badge: "SD",
        short_label: "SD WebUI",
        title: "SD WebUI / Forge (Local)",
        subtitle: "Local Automatic1111 / Forge HTTP API at 127.0.0.1:7860",
        engine: "auto",
    },
];

impl ContextualTaskbarState {
    pub fn active_model_spec(&self) -> &'static AiModelSpec {
        let normalized = match self.selected_model.as_str() {
            "flux-2" | "flux2" | "flux-2-pro" | "flux-pro" => "flux",
            other => other,
        };
        AI_MODELS
            .iter()
            .find(|m| m.id == normalized)
            .or_else(|| AI_MODELS.iter().find(|m| m.id == "flux"))
            .unwrap_or(&AI_MODELS[0])
    }

    pub fn active_model_short_label(&self) -> &'static str {
        self.active_model_spec().short_label
    }

    pub fn engine_param_for_selected_model(&self) -> &'static str {
        self.active_model_spec().engine
    }

    pub fn select_model(&mut self, id: &str) {
        if let Some(spec) = AI_MODELS.iter().find(|m| m.id == id) {
            self.selected_model = spec.id.to_string();
            self.selected_engine = spec.engine.to_string();
            self.model_picker_tab = if spec.partner { 1 } else { 0 };
        }
    }
}

impl Default for ContextualTaskbarState {
    fn default() -> Self {
        Self {
            visible: true,
            pinned: false,
            pinned_pos: None,
            current_pos: None,
            prompt: String::new(),
            selected_engine: "auto".to_string(),
            is_generating: false,
            menu_open: false,
            engine_menu_open: false,
            active_variation: 0,
            variations_count: 3,
            last_error: None,
            pending_cmd: None,
            just_queued: false,
            active_job_id: None,
            active_job_cmd: None,
            last_generative_layer: None,
            layer_active_variation: std::collections::HashMap::new(),
            reference_image_name: None,
            reference_image_uri: None,
            restyle_strength: default_style_strength(),
            preserve_color: default_preserve_color(),
            preserve_detail: default_preserve_detail(),
            restyle_sliders_open: false,
            selected_model: default_selected_model(),
            prompt_expanded: false,
            restyle_open: false,
            model_picker_open: false,
            model_picker_tab: default_model_picker_tab(),
            preset_menu_open: false,
        }
    }
}

/// The task bar mode, determined by the document context each frame.
#[derive(Clone, Debug, PartialEq)]
enum TaskbarMode {
    Crop,
    GenerativeLayer { name: String },
    Selection,
    Default,
}

/// Render the Contextual Task Bar overlay.
pub fn show(app: &mut TalosPhotoshopApp, ctx: &egui::Context) {
    if !app.ui.contextual_taskbar.visible
        || app.ui.canvas_tool_menu.is_some()
        || app.ui.layer_menu.is_some()
        || app.ui.brush_picker.is_some()
    {
        return;
    }

    // Only display when a document is open
    let Some(active_doc_idx) = app.session.active_index() else {
        return;
    };
    let Some(active_st) = app.session.documents().get(active_doc_idx) else {
        return;
    };

    let canvas_bounds = app.last_canvas_rect;
    if canvas_bounds.width() < 100.0 || canvas_bounds.height() < 100.0 {
        return;
    }

    // Determine taskbar mode:
    // Priority: 1. Crop -> 2. Active Selection (so drawing a new selection on the canvas ALWAYS opens the prompt bar for a 2nd/3rd/4th generation) -> 3. Generative Layer -> 4. Default
    let selection_mode = check_selection_mode(&active_st.doc);
    let mode = if app.ui.crop_rect.is_some() && app.ui.tool == Tool::Crop {
        TaskbarMode::Crop
    } else if selection_mode == TaskbarMode::Selection {
        TaskbarMode::Selection
    } else if let Some(lid) = active_st.active_layer {
        if let Some(layer) = active_st.doc.layer(lid) {
            if layer.is_generative() {
                if app.ui.contextual_taskbar.last_generative_layer != Some(lid.0) {
                    app.ui.contextual_taskbar.last_generative_layer = Some(lid.0);
                    app.ui.contextual_taskbar.active_variation = layer
                        .generative
                        .as_ref()
                        .map(|g| g.active_variation)
                        .or_else(|| app.ui.contextual_taskbar.layer_active_variation.get(&lid.0).copied())
                        .unwrap_or(0);
                    if let Some(vc) = layer.generative.as_ref().map(|g| g.variations_count).filter(|&c| c > 0) {
                        app.ui.contextual_taskbar.variations_count = vc;
                    }
                }
                TaskbarMode::GenerativeLayer {
                    name: layer.name.clone(),
                }
            } else {
                TaskbarMode::Default
            }
        } else {
            TaskbarMode::Default
        }
    } else {
        TaskbarMode::Default
    };

    // Calculate ideal floating anchor position on screen
    let anchor_pos = compute_anchor_position(app, &mode, canvas_bounds);

    let area_id = Id::new("contextual-taskbar-pill");
    let t = Tokens::get(ctx);

    // Photoshop 2027 Contextual Task Bar chrome: dark charcoal surface (#383838) with crisp 6px corners
    let pill_bg = Color32::from_rgba_premultiplied(54, 54, 58, 246);
    let pill_stroke = Stroke::new(1.0, Color32::from_rgba_premultiplied(255, 255, 255, 42));
    let pill_corner_radius = 6.0;

    let mut execute_cmd: Option<(&'static str, serde_json::Value)> = None;
    let mut open_ui_cmd: Option<&'static str> = None;
    let mut commit_crop_action = false;
    let mut cancel_crop_action = false;
    let mut toggle_pin = false;
    let mut reset_pos = false;
    let mut hide_bar = false;
    let mut switch_variation: Option<usize> = None;
    let mut clear_error = false;
    let mut pick_ref_action = false;
    let mut clear_ref_action = false;
    let mut add_from_device_action = false;
    let mut recompose_aspect_select: Option<&'static str> = None;
    let mut pill_rect = Rect::from_center_size(anchor_pos, vec2(420.0, 64.0));
    let crop_recompose_aspect = crate::crop_ui::active_recompose_aspect(app);
    let active_lid = active_st.active_layer;
    let active_restyle_meta = active_lid
        .and_then(|id| active_st.doc.layer(id))
        .and_then(|l| l.generative.as_ref())
        .filter(|g| g.kind.as_deref() == Some("restyle"))
        .cloned();
    if let Some(ref meta) = active_restyle_meta {
        app.ui.contextual_taskbar.restyle_strength = f32::from(meta.style_strength.unwrap_or(75));
        app.ui.contextual_taskbar.preserve_color = f32::from(meta.preserve_color.unwrap_or(35));
        app.ui.contextual_taskbar.preserve_detail = f32::from(meta.preserve_detail.unwrap_or(50));
    }

    egui::Area::new(area_id)
        .order(egui::Order::Foreground)
        .fixed_pos(anchor_pos)
        .pivot(Align2::CENTER_TOP)
        .constrain(true)
        .show(ctx, |ui| {
            let bar_frame_resp = egui::Frame::new()
                .fill(pill_bg)
                .stroke(pill_stroke)
                .corner_radius(pill_corner_radius)
                .inner_margin(Margin::symmetric(8, 6))
                .shadow(egui::Shadow {
                    offset: [0, 6],
                    blur: 20,
                    spread: 0,
                    color: Color32::from_black_alpha(95),
                })
                .show(ui, |ui| {
                    let is_two_row_prompt = !app.ui.contextual_taskbar.is_generating
                        && app.ui.contextual_taskbar.prompt_expanded
                        && matches!(mode, TaskbarMode::Default | TaskbarMode::Selection);

                    if is_two_row_prompt {
                        // === EXPANDED 2-ROW PROMPT BAR (Photoshop 2027 Screenshots 6 & 8) ===
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            let hint = if app.ui.contextual_taskbar.restyle_open {
                                "Describe the artistic style or lighting to apply..."
                            } else if mode == TaskbarMode::Selection {
                                "What would you like to generate?"
                            } else {
                                "Describe the image you want to generate"
                            };
                            let prompt_frame = egui::Frame::new()
                                .fill(Color32::from_rgb(38, 38, 42))
                                .stroke(Stroke::new(1.0, Color32::from_white_alpha(55)))
                                .corner_radius(4.0)
                                .inner_margin(Margin::symmetric(8, 4));
                            let mut enter_pressed = false;
                            prompt_frame.show(ui, |ui| {
                                let te = ui.add(
                                    egui::TextEdit::singleline(&mut app.ui.contextual_taskbar.prompt)
                                        .hint_text(hint)
                                        .desired_width(434.0)
                                        .frame(egui::Frame::NONE)
                                        .font(egui::TextStyle::Body),
                                );
                                enter_pressed = te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            });

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

                                let (grip_rect, grip_resp) = ui.allocate_exact_size(vec2(12.0, 26.0), Sense::click_and_drag());
                                let grip_color = if grip_resp.hovered() || grip_resp.dragged() {
                                    Color32::from_white_alpha(210)
                                } else {
                                    Color32::from_white_alpha(120)
                                };
                                draw_grip_handle(ui.painter(), grip_rect, grip_color);
                                if grip_resp.dragged() {
                                    let delta = grip_resp.drag_delta();
                                    let current = app.ui.contextual_taskbar.current_pos.unwrap_or([anchor_pos.x, anchor_pos.y]);
                                    let next = [current[0] + delta.x, current[1] + delta.y];
                                    app.ui.contextual_taskbar.current_pos = Some(next);
                                    if app.ui.contextual_taskbar.pinned {
                                        app.ui.contextual_taskbar.pinned_pos = Some(next);
                                    }
                                }

                                // Local Model Selector Dropdown Button ("[FLUX.1 dev ▾]" / "[FLUX.2 Klein ▾]")
                                draw_model_selector_btn(ui, &mut app.ui.contextual_taskbar, 122.0);

                                draw_reference_controls(
                                    ui,
                                    app.ui.contextual_taskbar.reference_image_name.as_deref(),
                                    &mut pick_ref_action,
                                    &mut clear_ref_action,
                                );

                                if taskbar_icon_btn(ui, "grid-2x2", app.ui.contextual_taskbar.preset_menu_open, "Quick AI tools & presets").clicked() {
                                    app.ui.contextual_taskbar.preset_menu_open = !app.ui.contextual_taskbar.preset_menu_open;
                                }

                                if taskbar_icon_btn(
                                    ui,
                                    "palette",
                                    app.ui.contextual_taskbar.restyle_open,
                                    "Toggle Generative Restyle mode (preserves structure while applying style)",
                                )
                                .clicked()
                                {
                                    app.ui.contextual_taskbar.restyle_open = !app.ui.contextual_taskbar.restyle_open;
                                }

                                ui.add_space(18.0);

                                if taskbar_icon_btn(ui, "ellipsis", app.ui.contextual_taskbar.menu_open, "More options").clicked() {
                                    app.ui.contextual_taskbar.menu_open = !app.ui.contextual_taskbar.menu_open;
                                }

                                let cancel_resp = ui.add(
                                    egui::Button::new(egui::RichText::new("Cancel").size(11.5).color(Color32::from_white_alpha(225)))
                                        .fill(Color32::TRANSPARENT),
                                );
                                if cancel_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    app.ui.contextual_taskbar.prompt_expanded = false;
                                    app.ui.contextual_taskbar.model_picker_open = false;
                                    app.ui.contextual_taskbar.restyle_open = false;
                                }

                                let gen_clicked = taskbar_action_btn(ui, "sparkles", "Generate", true).clicked() || enter_pressed;
                                if gen_clicked {
                                    let prompt_text = app.ui.contextual_taskbar.prompt.trim().to_string();
                                    let model_id = app.ui.contextual_taskbar.selected_model.clone();
                                    let engine_str = app.ui.contextual_taskbar.engine_param_for_selected_model().to_string();
                                    app.ui.chrome.record_generation(
                                        &prompt_text,
                                        app.ui.contextual_taskbar.active_model_short_label(),
                                        if app.ui.contextual_taskbar.restyle_open { "Generative Restyle" } else { "Generative Fill" },
                                    );
                                    if app.ui.contextual_taskbar.restyle_open {
                                        let eff_p = if prompt_text.is_empty() && app.ui.contextual_taskbar.reference_image_uri.is_none() {
                                            "Impressionist painting".to_string()
                                        } else {
                                            prompt_text
                                        };
                                        let mut params = build_restyle_params(&app.ui.contextual_taskbar, &eff_p, true);
                                        if let Some(obj) = params.as_object_mut() {
                                            obj.insert("model".to_string(), json!(model_id));
                                        }
                                        attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                        app.ui.contextual_taskbar.pending_cmd = Some(("edit.generativeRestyle", params));
                                    } else {
                                        let mut params = json!({
                                            "prompt": prompt_text,
                                            "engine": engine_str,
                                            "model": model_id,
                                            "newLayer": true,
                                        });
                                        attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                        app.ui.contextual_taskbar.pending_cmd = Some(("edit.generativeFill", params));
                                    }
                                    app.ui.contextual_taskbar.is_generating = true;
                                    app.ui.contextual_taskbar.just_queued = true;
                                    app.ui.contextual_taskbar.last_error = None;
                                    app.ui.contextual_taskbar.model_picker_open = false;
                                    ctx.request_repaint();
                                }
                            });
                        });
                    } else {
                        // === SINGLE-ROW COMPACT / ACTIVE MODES (Screenshots 5 & 7 + Crop + Variations) ===
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 0.0);

                            // 1. Drag Handle
                            let (grip_rect, grip_resp) = ui.allocate_exact_size(vec2(12.0, 26.0), Sense::click_and_drag());
                            let grip_color = if grip_resp.hovered() || grip_resp.dragged() {
                                Color32::from_white_alpha(210)
                            } else {
                                Color32::from_white_alpha(115)
                            };
                            draw_grip_handle(ui.painter(), grip_rect, grip_color);

                            if grip_resp.dragged() {
                                let delta = grip_resp.drag_delta();
                                let current = app.ui.contextual_taskbar.current_pos.unwrap_or([anchor_pos.x, anchor_pos.y]);
                                let next = [current[0] + delta.x, current[1] + delta.y];
                                app.ui.contextual_taskbar.current_pos = Some(next);
                                if app.ui.contextual_taskbar.pinned {
                                    app.ui.contextual_taskbar.pinned_pos = Some(next);
                                }
                            }

                            let time = ui.input(|i| i.time) as f32;
                            if app.ui.contextual_taskbar.is_generating {
                                let running_job = app
                                    .ui
                                    .contextual_taskbar
                                    .active_job_id
                                    .and_then(|jid| app.session.job(talos_photoshop_engine::jobs::JobId(jid)));
                                // Safety reset if no pending command and no running job remains.
                                if !app.ui.contextual_taskbar.just_queued
                                    && app.ui.contextual_taskbar.pending_cmd.is_none()
                                    && running_job.is_none()
                                {
                                    app.ui.contextual_taskbar.is_generating = false;
                                    app.ui.contextual_taskbar.active_job_id = None;
                                    app.ui.contextual_taskbar.active_job_cmd = None;
                                }
                                let status_label = running_job
                                    .as_ref()
                                    .filter(|j| !j.message.is_empty() && j.message != j.label)
                                    .map(|j| j.message.as_str())
                                    .unwrap_or("Generating variations...");
                                let (ic, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                crate::icons::paint(ui, ic, "sparkles", 14.0, Color32::from_rgb(190, 155, 255));
                                ui.label(
                                    egui::RichText::new(status_label)
                                        .color(Color32::from_rgb(235, 230, 255))
                                        .size(12.0)
                                        .strong(),
                                );
                                let (bar_rect, _) = ui.allocate_exact_size(vec2(140.0, 6.0), Sense::hover());
                                ui.painter().rect_filled(bar_rect, 3.0, Color32::from_white_alpha(28));
                                if let Some(frac) = running_job.as_ref().map(|j| j.progress).filter(|f| *f > 0.01) {
                                    let fill_w = (bar_rect.width() * frac.clamp(0.0, 1.0)).max(6.0);
                                    let fill_rect = Rect::from_min_max(bar_rect.min, Pos2::new((bar_rect.left() + fill_w).min(bar_rect.right()), bar_rect.bottom()));
                                    ui.painter().rect_filled(fill_rect, 3.0, Color32::from_rgb(98, 150, 255));
                                }
                                let beam_w = 52.0;
                                let cycle = (time * 1.2).fract();
                                let travel_dist = bar_rect.width() + beam_w;
                                let beam_x0 = bar_rect.left() - beam_w + cycle * travel_dist;
                                let clamped_x0 = beam_x0.clamp(bar_rect.left(), bar_rect.right());
                                let clamped_x1 = (beam_x0 + beam_w).clamp(bar_rect.left(), bar_rect.right());
                                if clamped_x1 > clamped_x0 {
                                    ui.painter().rect_filled(
                                        Rect::from_min_max(Pos2::new(clamped_x0, bar_rect.top()), Pos2::new(clamped_x1, bar_rect.bottom())),
                                        3.0,
                                        Color32::from_rgb(150, 185, 255),
                                    );
                                }
                                if ui
                                    .add(
                                        egui::Button::new(egui::RichText::new("Cancel").size(11.5).color(Color32::WHITE))
                                            .fill(Color32::from_white_alpha(28))
                                            .corner_radius(5.0),
                                    )
                                    .clicked()
                                {
                                    if let Some(jid) = app.ui.contextual_taskbar.active_job_id {
                                        let _ = crate::jobs_ui::cancel(app, talos_photoshop_engine::jobs::JobId(jid));
                                    }
                                    app.ui.contextual_taskbar.is_generating = false;
                                    app.ui.contextual_taskbar.pending_cmd = None;
                                    app.ui.contextual_taskbar.just_queued = false;
                                    app.ui.contextual_taskbar.active_job_id = None;
                                    app.ui.contextual_taskbar.active_job_cmd = None;
                                }
                                ctx.request_repaint();
                            } else {
                                match &mode {
                                    TaskbarMode::Default => {
                                        // Screenshot 5: [Generate image] [Add from device] [AI Studio Tools] [...]
                                        if taskbar_action_btn(ui, "sparkles", "Generate image", false).clicked() {
                                            app.ui.contextual_taskbar.prompt_expanded = true;
                                            app.ui.contextual_taskbar.restyle_open = false;
                                        }
                                        if taskbar_action_btn(ui, "file-plus", "Add from device", false).clicked() {
                                            add_from_device_action = true;
                                        }
                                        if taskbar_action_btn(ui, "image", "AI Studio Tools", app.ui.contextual_taskbar.preset_menu_open).clicked() {
                                            app.ui.contextual_taskbar.preset_menu_open = !app.ui.contextual_taskbar.preset_menu_open;
                                        }
                                    }
                                    TaskbarMode::Selection => {
                                        // Screenshot 7: [Generative fill] [Remove] [Refine] [Invert] [Mask] [Edge] [Adjust] [...] [Deselect]
                                        if taskbar_action_btn(ui, "sparkles", "Generative fill", false).clicked() {
                                            app.ui.contextual_taskbar.prompt_expanded = true;
                                            app.ui.contextual_taskbar.restyle_open = false;
                                        }
                                        if taskbar_action_btn(ui, "bandage-sparkle", "Remove", false)
                                            .on_hover_text("Smart Remove object and cast shadow/reflection inside selection")
                                            .clicked()
                                        {
                                            let engine_str = app.ui.contextual_taskbar.engine_param_for_selected_model().to_string();
                                            let model_id = app.ui.contextual_taskbar.selected_model.clone();
                                            app.ui.chrome.record_generation("", app.ui.contextual_taskbar.active_model_short_label(), "Remove");
                                            app.ui.contextual_taskbar.pending_cmd = Some((
                                                "edit.generativeFill",
                                                json!({
                                                    "prompt": "",
                                                    "engine": engine_str,
                                                    "model": model_id,
                                                    "newLayer": true,
                                                }),
                                            ));
                                            app.ui.contextual_taskbar.is_generating = true;
                                            app.ui.contextual_taskbar.just_queued = true;
                                            app.ui.contextual_taskbar.last_error = None;
                                            ctx.request_repaint();
                                        }

                                        if taskbar_icon_btn(ui, "brush", false, "Open Select and Mask workspace…").clicked() {
                                            open_ui_cmd = Some("select.selectAndMask");
                                        }
                                        if taskbar_icon_btn(ui, "squares-subtract", false, "Invert Selection").clicked() {
                                            execute_cmd = Some(("select.inverse", json!({})));
                                        }
                                        if taskbar_icon_btn(ui, "layer-mask", false, "Create Layer Mask from Selection").clicked() {
                                            execute_cmd = Some(("layer.layerMask.revealSelection", json!({})));
                                        }
                                        if taskbar_icon_btn(ui, "paint-bucket", false, "Enhance Edge (Hair & Fur Refinement)").clicked() {
                                            execute_cmd = Some(("select.enhanceEdge", json!({"strength": 75.0, "hairDetail": true})));
                                        }
                                        if taskbar_icon_btn(ui, "adjustment-layer", false, "Create Curves Adjustment Layer").clicked() {
                                            execute_cmd = Some(("layer.newAdjustmentLayer", json!({"kind": "curves"})));
                                        }
                                    }
                                    TaskbarMode::Crop => {
                                        draw_reference_controls(
                                            ui,
                                            app.ui.contextual_taskbar.reference_image_name.as_deref(),
                                            &mut pick_ref_action,
                                            &mut clear_ref_action,
                                        );
                                        for ratio in ["16:9", "9:16", "1:1", "4:5"] {
                                            let active = crop_recompose_aspect == ratio;
                                            let r_btn = ui.add(
                                                egui::Button::new(
                                                    egui::RichText::new(ratio)
                                                        .size(11.0)
                                                        .color(if active { Color32::WHITE } else { Color32::from_white_alpha(205) }),
                                                )
                                                .fill(if active { t.accent } else { Color32::from_white_alpha(22) })
                                                .corner_radius(5.0),
                                            );
                                            if r_btn.on_hover_text(format!("Frame aspect ratio {ratio} for Recompose")).clicked() {
                                                recompose_aspect_select = Some(ratio);
                                            }
                                        }
                                        if taskbar_action_btn(ui, "sparkles", "Recompose", false)
                                            .on_hover_text("Smart Generative Recompose preserving subject proportions")
                                            .clicked()
                                        {
                                            let mut params = build_recompose_params(
                                                &crop_recompose_aspect,
                                                &app.ui.contextual_taskbar.prompt,
                                                app.ui.contextual_taskbar.engine_param_for_selected_model(),
                                            );
                                            attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                            app.ui.contextual_taskbar.is_generating = true;
                                            app.ui.contextual_taskbar.just_queued = true;
                                            app.ui.contextual_taskbar.last_error = None;
                                            app.ui.contextual_taskbar.pending_cmd = Some(("image.generativeRecompose", params));
                                            ctx.request_repaint();
                                        }
                                        if taskbar_action_btn(ui, "maximize-2", "Generative Expand", true).clicked() {
                                            let engine_str = app.ui.contextual_taskbar.engine_param_for_selected_model();
                                            let mut params = json!({
                                                "prompt": app.ui.contextual_taskbar.prompt,
                                                "engine": engine_str,
                                                "model": app.ui.contextual_taskbar.selected_model,
                                            });
                                            attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                            app.ui.contextual_taskbar.is_generating = true;
                                            app.ui.contextual_taskbar.just_queued = true;
                                            app.ui.contextual_taskbar.last_error = None;
                                            app.ui.contextual_taskbar.pending_cmd = Some(("edit.generativeExpand", params));
                                            ctx.request_repaint();
                                        }
                                        ui.separator();
                                        if taskbar_action_btn(ui, "check", "Apply", false).clicked() {
                                            commit_crop_action = true;
                                        }
                                        if taskbar_action_btn(ui, "x", "Cancel", false).clicked() {
                                            cancel_crop_action = true;
                                        }
                                    }
                                    TaskbarMode::GenerativeLayer { name } => {
                                        let short_layer = crate::tab_strip::elided(
                                            ui,
                                            name,
                                            egui::FontId::proportional(11.5),
                                            Color32::from_white_alpha(210),
                                            138.0,
                                        );
                                        let (lr, _) = ui.allocate_exact_size(vec2(short_layer.size().x + 4.0, 22.0), Sense::hover());
                                        ui.painter().galley(
                                            Pos2::new(lr.left() + 2.0, lr.center().y - short_layer.size().y / 2.0),
                                            short_layer,
                                            Color32::from_white_alpha(210),
                                        );
                                        ui.separator();

                                        let cur = app.ui.contextual_taskbar.active_variation;
                                        let count = app.ui.contextual_taskbar.variations_count.max(1);
                                        if ui.add_enabled(cur > 0, egui::Button::new("◀").corner_radius(4.0)).clicked() && cur > 0 {
                                            switch_variation = Some(cur - 1);
                                        }
                                        for idx in 0..count {
                                            let is_active = idx == cur;
                                            let label_text = format!("{}", idx + 1);
                                            let btn = if is_active {
                                                egui::Button::new(egui::RichText::new(&label_text).color(Color32::WHITE).strong())
                                                    .fill(t.accent)
                                                    .stroke(Stroke::new(1.0, Color32::WHITE))
                                                    .corner_radius(4.0)
                                            } else {
                                                egui::Button::new(egui::RichText::new(&label_text).color(Color32::from_white_alpha(185)))
                                                    .fill(Color32::from_white_alpha(28))
                                                    .corner_radius(4.0)
                                            };
                                            if ui.add(btn).clicked() {
                                                switch_variation = Some(idx);
                                            }
                                        }
                                        if ui.add_enabled(cur + 1 < count, egui::Button::new("▶").corner_radius(4.0)).clicked() && cur + 1 < count {
                                            switch_variation = Some(cur + 1);
                                        }

                                        ui.separator();

                                        draw_model_selector_btn(ui, &mut app.ui.contextual_taskbar, 112.0);

                                        let gen_prompt_edit = ui.add(
                                            egui::TextEdit::singleline(&mut app.ui.contextual_taskbar.prompt)
                                                .hint_text("Prompt new variation...")
                                                .desired_width(142.0)
                                                .font(egui::TextStyle::Body),
                                        );
                                        let gen_enter = gen_prompt_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                                        draw_reference_controls(
                                            ui,
                                            app.ui.contextual_taskbar.reference_image_name.as_deref(),
                                            &mut pick_ref_action,
                                            &mut clear_ref_action,
                                        );

                                        if taskbar_action_btn(ui, "sparkles", "Generate", true).clicked() || gen_enter {
                                            let typed = app.ui.contextual_taskbar.prompt.trim().to_string();
                                            let engine_str = app.ui.contextual_taskbar.engine_param_for_selected_model();
                                            let model_id = app.ui.contextual_taskbar.selected_model.clone();
                                            let fallback_prompt = name
                                                .strip_prefix("Generative - ")
                                                .unwrap_or("")
                                                .trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace())
                                                .trim();
                                            let (target_prompt, create_new_layer) = if typed.is_empty() {
                                                let p = if fallback_prompt == "Remove" { String::new() } else { fallback_prompt.to_string() };
                                                (p, false)
                                            } else {
                                                (typed, true)
                                            };
                                            app.ui.chrome.record_generation(
                                                &target_prompt,
                                                app.ui.contextual_taskbar.active_model_short_label(),
                                                "Generative Variation",
                                            );
                                            let mut params = json!({
                                                "prompt": target_prompt,
                                                "engine": engine_str,
                                                "model": model_id,
                                                "newLayer": create_new_layer,
                                            });
                                            attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                            app.ui.contextual_taskbar.is_generating = true;
                                            app.ui.contextual_taskbar.just_queued = true;
                                            app.ui.contextual_taskbar.last_error = None;
                                            app.ui.contextual_taskbar.pending_cmd = Some(("edit.generativeFill", params));
                                            ctx.request_repaint();
                                        }

                                        if taskbar_icon_btn(ui, "scissors", false, "Remove Background (Cutout)").clicked() {
                                            execute_cmd = Some((
                                                "layer.removeBackground",
                                                active_lid.map_or_else(|| json!({}), |l| json!({ "layer": l.0 })),
                                            ));
                                        }
                                        if taskbar_icon_btn(ui, "palette", false, "Generative Restyle").clicked() {
                                            let typed = app.ui.contextual_taskbar.prompt.trim().to_string();
                                            let p_str = if typed.is_empty() && app.ui.contextual_taskbar.reference_image_uri.is_none() {
                                                "Impressionist painting".to_string()
                                            } else {
                                                typed
                                            };
                                            let mut params = build_restyle_params(&app.ui.contextual_taskbar, &p_str, false);
                                            attach_reference_param(&mut params, app.ui.contextual_taskbar.reference_image_uri.as_deref());
                                            app.ui.contextual_taskbar.is_generating = true;
                                            app.ui.contextual_taskbar.just_queued = true;
                                            app.ui.contextual_taskbar.last_error = None;
                                            app.ui.contextual_taskbar.pending_cmd = Some(("edit.generativeRestyle", params));
                                            ctx.request_repaint();
                                        }
                                        if active_restyle_meta.is_some()
                                            && taskbar_icon_btn(
                                                ui,
                                                "sliders-horizontal",
                                                app.ui.contextual_taskbar.restyle_sliders_open,
                                                "Toggle Restyle Strength & Detail Sliders",
                                            )
                                            .clicked()
                                        {
                                            app.ui.contextual_taskbar.restyle_sliders_open =
                                                !app.ui.contextual_taskbar.restyle_sliders_open;
                                        }
                                        if taskbar_icon_btn(ui, "trash", false, "Delete Generative Layer").clicked() {
                                            execute_cmd = Some(("layer.delete", json!({})));
                                        }
                                    }
                                }
                            }

                            if taskbar_icon_btn(ui, "ellipsis", app.ui.contextual_taskbar.menu_open, "More options").clicked() {
                                app.ui.contextual_taskbar.menu_open = !app.ui.contextual_taskbar.menu_open;
                            }
                            if !app.ui.contextual_taskbar.is_generating && mode == TaskbarMode::Selection {
                                let desel = egui::Button::new(egui::RichText::new("Deselect").size(11.5).color(Color32::WHITE))
                                    .fill(Color32::from_white_alpha(20))
                                    .stroke(Stroke::new(1.0, Color32::from_white_alpha(55)))
                                    .corner_radius(4.0)
                                    .min_size(vec2(66.0, 26.0));
                                if ui.add(desel).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    execute_cmd = Some(("select.deselect", json!({})));
                                }
                            }
                        });
                    }
                });
            pill_rect = bar_frame_resp.response.rect;

            // Floating AI Studio Tools / Presets quick menu
            if app.ui.contextual_taskbar.preset_menu_open {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(50, 50, 54))
                    .stroke(Stroke::new(1.0, Color32::from_white_alpha(48)))
                    .corner_radius(6.0)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(210.0);
                        if ui.button("Select Subject").clicked() {
                            execute_cmd = Some(("select.subject", json!({})));
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                        if ui.button("Remove Background").clicked() {
                            execute_cmd = Some(("layer.removeBackground", json!({})));
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                        ui.separator();
                        if ui.button("Neural Filters…").clicked() {
                            open_ui_cmd = Some("filter.neuralFilters");
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                        if ui.button("Sky Replacement…").clicked() {
                            open_ui_cmd = Some("edit.skyReplacement");
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                        if ui.button("Relight 3D Layer…").clicked() {
                            open_ui_cmd = Some("filter.relightLayer");
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                        if ui.button("Generative Upscale 2x–4x…").clicked() {
                            open_ui_cmd = Some("image.generativeUpscale");
                            app.ui.contextual_taskbar.preset_menu_open = false;
                        }
                    });
            }

            // "..." Bar Options Menu
            if app.ui.contextual_taskbar.menu_open {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(50, 50, 54))
                    .stroke(Stroke::new(1.0, Color32::from_white_alpha(48)))
                    .corner_radius(6.0)
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(195.0);
                        let pin_label = if app.ui.contextual_taskbar.pinned {
                            "Unpin Bar Position"
                        } else {
                            "Pin Bar Position"
                        };
                        if ui.button(pin_label).clicked() {
                            toggle_pin = true;
                            app.ui.contextual_taskbar.menu_open = false;
                        }
                        if ui.button("Reset Bar Position").clicked() {
                            reset_pos = true;
                            app.ui.contextual_taskbar.menu_open = false;
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        if ui.button("Local AI Setup…").clicked() {
                            crate::generative_setup_ui::open();
                            app.ui.contextual_taskbar.menu_open = false;
                        }
                        ui.separator();
                        if ui.button("Hide Contextual Task Bar").clicked() {
                            hide_bar = true;
                            app.ui.contextual_taskbar.menu_open = false;
                        }
                    });
            }

            // Floating Restyle Sliders card when opened on a Restyle layer
            if app.ui.contextual_taskbar.restyle_sliders_open
                && let Some(lid) = active_lid
                && active_restyle_meta.is_some()
            {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(pill_bg)
                    .stroke(pill_stroke)
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(290.0);
                        let mut s_val = app.ui.contextual_taskbar.restyle_strength;
                        let mut c_val = app.ui.contextual_taskbar.preserve_color;
                        let mut d_val = app.ui.contextual_taskbar.preserve_detail;
                        let prev = (s_val.round(), c_val.round(), d_val.round());

                        crate::widgets::slider_row(ui, "Style Strength", &mut s_val, 0.0..=100.0, "%", None);
                        crate::widgets::slider_row(ui, "Preserve Color", &mut c_val, 0.0..=100.0, "%", None);
                        crate::widgets::slider_row(ui, "Preserve Fine Detail", &mut d_val, 0.0..=100.0, "%", None);

                        let next = (s_val.round(), c_val.round(), d_val.round());
                        app.ui.contextual_taskbar.restyle_strength = next.0;
                        app.ui.contextual_taskbar.preserve_color = next.1;
                        app.ui.contextual_taskbar.preserve_detail = next.2;
                        if (next.0 - prev.0).abs() >= 0.5 || (next.1 - prev.1).abs() >= 0.5 || (next.2 - prev.2).abs() >= 0.5 {
                            execute_cmd = Some((
                                "edit.generative.restyleAdjust",
                                json!({
                                    "layerId": lid.0,
                                    "styleStrength": next.0,
                                    "preserveColor": next.1,
                                    "preserveDetail": next.2,
                                }),
                            ));
                        }
                    });
            }

            // Floating error toast banner under the taskbar if an error occurred
            if let Some(err_msg) = &app.ui.contextual_taskbar.last_error {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(Color32::from_rgba_premultiplied(42, 22, 24, 245))
                    .stroke(Stroke::new(1.0, Color32::from_rgba_premultiplied(240, 90, 90, 180)))
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                            ui.label(egui::RichText::new("!").color(Color32::from_rgb(255, 120, 120)).size(13.0).strong());
                            ui.label(
                                egui::RichText::new(err_msg)
                                    .color(Color32::from_rgb(245, 230, 230))
                                    .size(11.5),
                            );
                            #[cfg(not(target_arch = "wasm32"))]
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("Local AI…").size(11.0).color(Color32::WHITE))
                                        .fill(Color32::from_white_alpha(28))
                                        .corner_radius(4.0),
                                )
                                .on_hover_text("Open Local AI Setup (configure SD WebUI / ComfyUI ports or check ONNX models)")
                                .clicked()
                            {
                                crate::generative_setup_ui::open();
                            }
                            if taskbar_icon_btn(ui, "x", false, "Dismiss error").clicked() {
                                clear_error = true;
                            }
                        });
                    });
            }
        });

    // === FLOATING "Choose a model" POPOVER (auto-flips above taskbar when near bottom) ===
    if app.ui.contextual_taskbar.model_picker_open {
        let screen = ctx.content_rect();
        let space_below = (screen.bottom() - pill_rect.bottom() - 18.0).max(0.0);
        let space_above = (pill_rect.top() - screen.top() - 18.0).max(0.0);
        let open_above = space_below < 320.0 && space_above > space_below;
        let max_scroll_h = if open_above {
            (space_above - 96.0).clamp(160.0, 340.0)
        } else {
            (space_below - 96.0).clamp(160.0, 340.0)
        };
        let popover_pos = if open_above {
            Pos2::new(pill_rect.center().x, (pill_rect.top() - 6.0).max(screen.top() + 8.0))
        } else {
            Pos2::new(pill_rect.center().x, (pill_rect.bottom() + 6.0).min(screen.bottom() - 8.0))
        };
        let popover_pivot = if open_above { Align2::CENTER_BOTTOM } else { Align2::CENTER_TOP };
        egui::Area::new(Id::new("contextual-taskbar-model-picker"))
            .order(egui::Order::Foreground)
            .fixed_pos(popover_pos)
            .pivot(popover_pivot)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(62, 62, 66))
                    .stroke(Stroke::new(1.0, Color32::from_white_alpha(55)))
                    .corner_radius(6.0)
                    .inner_margin(Margin::symmetric(14, 12))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(120),
                    })
                    .show(ui, |ui| {
                        ui.set_width(318.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Choose a model")
                                    .font(crate::theme::semibold(13.5))
                                    .color(Color32::WHITE),
                            );
                            ui.add_space((ui.available_width() - 22.0).max(0.0));
                            let (xr, xresp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            if xresp.hovered() {
                                ui.painter().rect_filled(xr, 4.0, Color32::from_white_alpha(28));
                            }
                            crate::icons::paint(ui, xr, "x", 12.0, Color32::from_white_alpha(210));
                            if xresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                app.ui.contextual_taskbar.model_picker_open = false;
                            }
                        });

                        ui.add_space(8.0);

                        // Pill tabs: [Built-in] [FLUX / ComfyUI]
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for (idx, lbl, is_server) in [(0u8, "Built-in", false), (1u8, "FLUX / ComfyUI", true)] {
                                let on = app.ui.contextual_taskbar.model_picker_tab == idx;
                                let bg = if on { Color32::from_gray(225) } else { Color32::from_white_alpha(18) };
                                let fg = if on { Color32::from_gray(24) } else { Color32::WHITE };
                                let w = if is_server { 122.0 } else { 72.0 };
                                let (tr, tresp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
                                ui.painter().rect_filled(tr, 5.0, bg);
                                if !on {
                                    ui.painter().rect_stroke(
                                        tr,
                                        5.0,
                                        Stroke::new(1.0, Color32::from_white_alpha(55)),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                let mut tx = tr.left() + 10.0;
                                if is_server {
                                    let badge_c = Pos2::new(tr.left() + 14.0, tr.center().y);
                                    ui.painter().circle_filled(badge_c, 6.0, Color32::from_rgb(66, 152, 118));
                                    tx = tr.left() + 26.0;
                                }
                                let tg = ui.painter().layout_no_wrap(lbl.into(), crate::theme::semibold(11.5), fg);
                                ui.painter().galley(Pos2::new(tx, tr.center().y - tg.size().y / 2.0), tg, fg);
                                tresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, lbl));
                                if tresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    app.ui.contextual_taskbar.model_picker_tab = idx;
                                }
                            }
                        });

                        ui.add_space(10.0);

                        egui::Frame::new()
                            .fill(Color32::from_rgb(50, 50, 54))
                            .corner_radius(5.0)
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                let want_server = app.ui.contextual_taskbar.model_picker_tab == 1;
                                let caption = if want_server {
                                    "Local FLUX, Qwen & Z-Image (via ComfyUI / SD WebUI)"
                                } else {
                                    "Talos Photoshop native offline & auto local engines"
                                };
                                ui.label(egui::RichText::new(caption).size(11.0).color(Color32::from_rgb(104, 172, 255)).underline());
                                ui.add_space(6.0);

                                egui::ScrollArea::vertical()
                                    .id_salt("taskbar_model_picker_scroll")
                                    .max_height(max_scroll_h)
                                    .auto_shrink([true, true])
                                    .show(ui, |ui| {
                                        for spec in AI_MODELS.iter().filter(|m| m.partner == want_server) {
                                            let selected = app.ui.contextual_taskbar.selected_model == spec.id;
                                            let (cr, cresp) = ui.allocate_exact_size(vec2(280.0, 44.0), Sense::click());
                                            let fill = if selected {
                                                Color32::from_rgba_premultiplied(78, 84, 98, 235)
                                            } else if cresp.hovered() {
                                                Color32::from_white_alpha(24)
                                            } else {
                                                Color32::from_white_alpha(10)
                                            };
                                            ui.painter().rect_filled(cr, 5.0, fill);
                                            ui.painter().rect_stroke(
                                                cr,
                                                5.0,
                                                Stroke::new(
                                                    if selected { 1.4 } else { 1.0 },
                                                    if selected { t.accent } else { Color32::from_white_alpha(48) },
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                            let badge_rect = Rect::from_center_size(Pos2::new(cr.left() + 20.0, cr.center().y), vec2(18.0, 18.0));
                                            draw_model_badge(ui, badge_rect, spec.badge);
                                            let t_gal = crate::tab_strip::elided(
                                                ui,
                                                spec.title,
                                                crate::theme::semibold(11.5),
                                                Color32::WHITE,
                                                232.0,
                                            );
                                            let s_gal = crate::tab_strip::elided(
                                                ui,
                                                spec.subtitle,
                                                egui::FontId::proportional(10.5),
                                                Color32::from_white_alpha(175),
                                                232.0,
                                            );
                                            ui.painter().galley(Pos2::new(cr.left() + 38.0, cr.top() + 7.0), t_gal, Color32::WHITE);
                                            ui.painter().galley(
                                                Pos2::new(cr.left() + 38.0, cr.top() + 24.0),
                                                s_gal,
                                                Color32::from_white_alpha(175),
                                            );
                                            cresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, spec.title));
                                            if cresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                                app.ui.contextual_taskbar.select_model(spec.id);
                                                app.ui.contextual_taskbar.model_picker_open = false;
                                            }
                                            ui.add_space(5.0);
                                        }
                                    });
                            });
                    });
            });
    }

    if add_from_device_action {
        let _ = app.open_dialog_file();
    }

    // Apply deferred actions
    if clear_error {
        app.ui.contextual_taskbar.last_error = None;
    }

    if toggle_pin {
        let is_pinned = !app.ui.contextual_taskbar.pinned;
        app.ui.contextual_taskbar.pinned = is_pinned;
        if is_pinned {
            let pos = app.ui.contextual_taskbar.current_pos.unwrap_or([anchor_pos.x, anchor_pos.y]);
            app.ui.contextual_taskbar.pinned_pos = Some(pos);
        } else {
            app.ui.contextual_taskbar.pinned_pos = None;
        }
    }

    if reset_pos {
        app.ui.contextual_taskbar.current_pos = None;
        app.ui.contextual_taskbar.pinned = false;
        app.ui.contextual_taskbar.pinned_pos = None;
    }

    if hide_bar {
        app.ui.contextual_taskbar.visible = false;
    }

    if let Some(target_var) = switch_variation {
        app.ui.contextual_taskbar.active_variation = target_var;
        if let Some(lid) = active_lid {
            app.ui.contextual_taskbar.layer_active_variation.insert(lid.0, target_var);
            let _ = app.run(
                "edit.generative.selectVariation",
                json!({ "layerId": lid.0, "variationIndex": target_var }),
            );
        }
    }

    if commit_crop_action {
        crate::canvas::commit_crop(app);
    }

    if cancel_crop_action {
        app.ui.crop_rect = None;
    }

    if let Some(ratio_spec) = recompose_aspect_select {
        crate::crop_ui::apply_recompose_ratio(app, ratio_spec);
    }

    if clear_ref_action {
        app.ui.contextual_taskbar.reference_image_name = None;
        app.ui.contextual_taskbar.reference_image_uri = None;
    }

    if pick_ref_action {
        let _ = app.pick_file_bytes_filtered(&["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"], |app, name, bytes| {
            if bytes.len() > (32 << 20) {
                return Err("Reference image exceeds 32 MiB limit".into());
            }
            if let Err(e) = talos_photoshop_codecs::decode(&bytes) {
                return Err(format!("Cannot decode reference image: {e}"));
            }
            let base = std::path::Path::new(&name)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&name)
                .to_string();
            let b64 = talos_photoshop_paint::tile::b64_encode(&bytes);
            app.ui.contextual_taskbar.reference_image_name = Some(base);
            app.ui.contextual_taskbar.reference_image_uri = Some(format!("data:application/octet-stream;base64,{b64}"));
            Ok(serde_json::Value::Null)
        });
    }

    // Execute queued command on the frame following the click, allowing the loading state to draw
    if app.ui.contextual_taskbar.is_generating {
        if app.ui.contextual_taskbar.just_queued {
            app.ui.contextual_taskbar.just_queued = false;
            ctx.request_repaint();
        } else if let Some((cmd, params)) = app.ui.contextual_taskbar.pending_cmd.take() {
            app.ui.contextual_taskbar.last_error = None;
            match app.run(cmd, params) {
                Ok(val) => {
                    if val.get("pending").and_then(serde_json::Value::as_bool) == Some(true)
                        && let Some(jid) = val.get("job").and_then(serde_json::Value::as_u64)
                    {
                        app.ui.contextual_taskbar.active_job_id = Some(jid);
                        app.ui.contextual_taskbar.active_job_cmd = Some(cmd);
                        ctx.request_repaint();
                    } else {
                        apply_taskbar_result(app, cmd, &val);
                        app.ui.contextual_taskbar.is_generating = false;
                        app.ui.contextual_taskbar.active_job_id = None;
                        app.ui.contextual_taskbar.active_job_cmd = None;
                    }
                }
                Err(e) => {
                    app.ui.contextual_taskbar.last_error = Some(e);
                    app.ui.contextual_taskbar.is_generating = false;
                    app.ui.contextual_taskbar.active_job_id = None;
                    app.ui.contextual_taskbar.active_job_cmd = None;
                }
            }
        }
    }

    if let Some((cmd, params)) = execute_cmd {
        app.ui.contextual_taskbar.last_error = None;
        match app.run(cmd, params) {
            Ok(_) => {
                app.ui.contextual_taskbar.last_error = None;
            }
            Err(e) => {
                app.ui.contextual_taskbar.last_error = Some(e);
            }
        }
    }

    if let Some(cmd) = open_ui_cmd {
        app.ui.contextual_taskbar.last_error = None;
        if let Err(e) = crate::menus::invoke(app, ctx, cmd, json!({})) {
            app.ui.contextual_taskbar.last_error = Some(e);
        }
    }
}

/// Applies completion state for a generative Contextual Task Bar job (both background and inline).
fn apply_taskbar_result(app: &mut TalosPhotoshopApp, cmd: &str, val: &serde_json::Value) {
    app.ui.contextual_taskbar.last_error = None;
    if matches!(
        cmd,
        "edit.generativeFill" | "edit.generativeRestyle" | "image.generativeRecompose" | "edit.generativeExpand"
    ) {
        app.ui.contextual_taskbar.prompt.clear();
    }
    if cmd == "image.generativeRecompose" {
        crate::crop_ui::cancel(app);
        if let Some(i) = app.session.active_index()
            && let Some(view) = app.ui.views.get_mut(i)
        {
            view.fit_pending = true;
        }
    }
    if let Some(vc) = val.get("variationsCount").and_then(serde_json::Value::as_u64) {
        app.ui.contextual_taskbar.variations_count = (vc as usize).max(1);
    }
    app.ui.contextual_taskbar.active_variation = 0;
    if let Some(lid) = val.get("layerId").and_then(serde_json::Value::as_u64) {
        app.ui.contextual_taskbar.last_generative_layer = Some(lid);
        app.ui.contextual_taskbar.layer_active_variation.insert(lid, 0);
    }
}

/// Handles completion, failure, or cancellation of background jobs triggered from the Contextual Task Bar.
pub(crate) fn on_job_event(app: &mut TalosPhotoshopApp, e: &talos_photoshop_engine::jobs::JobEvent) -> bool {
    if app.ui.contextual_taskbar.active_job_id != Some(e.id.0) {
        return false;
    }
    app.ui.contextual_taskbar.active_job_id = None;
    let cmd = app.ui.contextual_taskbar.active_job_cmd.take().unwrap_or("");
    app.ui.contextual_taskbar.is_generating = false;
    match &e.outcome {
        talos_photoshop_engine::jobs::JobOutcome::Done(val) => {
            let eff_cmd = if cmd.is_empty() { e.command.as_str() } else { cmd };
            apply_taskbar_result(app, eff_cmd, val);
        }
        talos_photoshop_engine::jobs::JobOutcome::Failed(err) => {
            app.ui.contextual_taskbar.last_error = Some(err.clone());
        }
        talos_photoshop_engine::jobs::JobOutcome::Cancelled => {
            app.ui.contextual_taskbar.last_error = None;
        }
    }
    true
}

/// Builds JSON parameters for `edit.generativeRestyle` from taskbar slider state.
fn build_restyle_params(state: &ContextualTaskbarState, prompt: &str, new_layer: bool) -> serde_json::Value {
    json!({
        "prompt": prompt,
        "styleStrength": state.restyle_strength.round() as u8,
        "preserveColor": state.preserve_color.round() as u8,
        "preserveDetail": state.preserve_detail.round() as u8,
        "engine": state.engine_param_for_selected_model(),
        "newLayer": new_layer,
    })
}

/// Outlined / primary action button with a crisp vector icon (`[icon Label]`) for the Contextual Task Bar.
fn taskbar_action_btn(ui: &mut egui::Ui, icon_name: &str, label: &str, primary: bool) -> egui::Response {
    let gal = ui.painter().layout_no_wrap(
        label.into(),
        crate::theme::semibold(11.5),
        Color32::WHITE,
    );
    let w = 26.0 + gal.size().x + 10.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let fill = if primary {
        if resp.hovered() {
            Color32::from_rgb(56, 126, 245)
        } else {
            Color32::from_rgb(38, 108, 228)
        }
    } else if resp.hovered() {
        Color32::from_white_alpha(34)
    } else {
        Color32::from_white_alpha(14)
    };
    ui.painter().rect_filled(r, 4.0, fill);
    ui.painter().rect_stroke(
        r,
        4.0,
        Stroke::new(1.0, if primary { Color32::from_white_alpha(75) } else { Color32::from_white_alpha(58) }),
        egui::StrokeKind::Inside,
    );
    let ic_r = Rect::from_center_size(Pos2::new(r.left() + 13.0, r.center().y), vec2(14.0, 14.0));
    crate::icons::paint(ui, ic_r, icon_name, 13.0, Color32::WHITE);
    ui.painter().galley(
        Pos2::new(r.left() + 24.0, r.center().y - gal.size().y / 2.0),
        gal,
        Color32::WHITE,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Compact square icon button for the Contextual Task Bar (`26x26`).
fn taskbar_icon_btn(ui: &mut egui::Ui, icon_name: &str, active: bool, tooltip: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if active || resp.hovered() {
        ui.painter().rect_filled(
            r,
            4.0,
            if active { Color32::from_rgb(56, 118, 232) } else { Color32::from_white_alpha(30) },
        );
    }
    crate::icons::paint(ui, r, icon_name, 14.0, Color32::WHITE);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tooltip));
    resp.on_hover_text(tooltip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Opens a filtered image picker for Home › Prompt to edit ("Upload image") across desktop and web.
pub fn pick_image_file_for_ai(app: &mut TalosPhotoshopApp) -> Option<String> {
    let _ = app.pick_file_bytes_filtered(&["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"], |app, name, bytes| {
        if bytes.len() > (32 << 20) {
            return Err("Uploaded image exceeds 32 MiB limit".into());
        }
        let base = std::path::Path::new(&name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_string();
        let b64 = talos_photoshop_paint::tile::b64_encode(&bytes);
        app.ui.contextual_taskbar.reference_image_name = Some(base.clone());
        app.ui.contextual_taskbar.reference_image_uri = Some(format!("data:application/octet-stream;base64,{b64}"));
        if let Err(e) = app.open_bytes(&name, &bytes) {
            app.open_failed(&name, &e);
        }
        app.ui.chrome.home = Some(app.session.documents().len());
        app.ui.chrome.home_upload_path = Some(base);
        Ok(serde_json::Value::Null)
    });
    None
}

/// Builds JSON parameters for `image.generativeRecompose` from crop ratio & taskbar state.
fn build_recompose_params(aspect_ratio: &str, prompt: &str, engine: &str) -> serde_json::Value {
    json!({
        "aspectRatio": aspect_ratio,
        "protectSubject": true,
        "seamAmount": 35,
        "prompt": prompt,
        "engine": engine,
    })
}

/// Attach an optional Reference Image URI into generative command JSON parameters.
fn attach_reference_param(params: &mut serde_json::Value, ref_uri: Option<&str>) {
    if let Some(uri) = ref_uri
        && !uri.trim().is_empty()
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("referenceImage".to_string(), serde_json::Value::String(uri.to_string()));
    }
}

/// Draw the Reference Image button or attached reference pill chip (vector `"image"` icon + `"x"` clear).
fn draw_reference_controls(
    ui: &mut egui::Ui,
    ref_name: Option<&str>,
    pick_ref: &mut bool,
    clear_ref: &mut bool,
) {
    if let Some(name) = ref_name {
        let short_name: String = name.chars().take(12).collect();
        let label = if name.chars().count() > 12 {
            format!("{short_name}…")
        } else {
            short_name
        };
        if taskbar_action_btn(ui, "image", &label, false)
            .on_hover_text(format!("Reference Image: {name} (click to replace)"))
            .clicked()
        {
            *pick_ref = true;
        }
        if taskbar_icon_btn(ui, "x", false, "Clear Reference Image").clicked() {
            *clear_ref = true;
        }
    } else if taskbar_action_btn(ui, "image", "Ref", false)
        .on_hover_text("Attach Reference Image to guide style, lighting & colours")
        .clicked()
    {
        *pick_ref = true;
    }
}

/// Draws a crisp vector model badge (`flux`, `G`, `gpt`, `PC`) without relying on missing font glyphs.
fn draw_model_badge(ui: &mut egui::Ui, rect: Rect, badge: &str) {
    match badge {
        "flux" => {
            let p = ui.painter();
            let stroke = Stroke::new(1.5, Color32::WHITE);
            let l = rect.left() + 2.0;
            let r = rect.right() - 2.0;
            let b = rect.bottom() - 3.0;
            let t1 = rect.top() + 3.0;
            let t2 = rect.top() + 6.5;
            let mid = rect.center().x;
            p.line_segment([Pos2::new(l, b), Pos2::new(mid - 1.5, t1)], stroke);
            p.line_segment([Pos2::new(mid - 1.5, t1), Pos2::new(r - 3.5, b)], stroke);
            p.line_segment([Pos2::new(mid + 0.5, b), Pos2::new(mid + 3.5, t2)], stroke);
            p.line_segment([Pos2::new(mid + 3.5, t2), Pos2::new(r, b)], stroke);
        }
        "gpt" => {
            crate::icons::paint(ui, rect, "sparkles", 13.5, Color32::WHITE);
        }
        other => {
            let gal = ui.painter().layout_no_wrap(
                other.into(),
                crate::theme::semibold(11.5),
                Color32::WHITE,
            );
            ui.painter().galley(
                Pos2::new(rect.center().x - gal.size().x / 2.0, rect.center().y - gal.size().y / 2.0),
                gal,
                Color32::WHITE,
            );
        }
    }
}

/// Compact `[Badge Model ▾]` selector button shared across prompt input and GenerativeLayer modes.
fn draw_model_selector_btn(ui: &mut egui::Ui, state: &mut ContextualTaskbarState, width: f32) {
    let mspec = state.active_model_spec();
    let (mr, mresp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    ui.painter().rect_filled(
        mr,
        4.0,
        if state.model_picker_open || mresp.hovered() {
            Color32::from_white_alpha(42)
        } else {
            Color32::from_white_alpha(26)
        },
    );
    ui.painter().rect_stroke(
        mr,
        4.0,
        Stroke::new(1.0, Color32::from_white_alpha(48)),
        egui::StrokeKind::Inside,
    );
    let badge_r = Rect::from_center_size(Pos2::new(mr.left() + 13.0, mr.center().y), vec2(15.0, 15.0));
    draw_model_badge(ui, badge_r, mspec.badge);
    let name_g = crate::tab_strip::elided(
        ui,
        mspec.short_label,
        egui::FontId::proportional(11.5),
        Color32::from_white_alpha(235),
        (width - 42.0).max(32.0),
    );
    ui.painter().galley(
        Pos2::new(mr.left() + 25.0, mr.center().y - name_g.size().y / 2.0),
        name_g,
        Color32::from_white_alpha(235),
    );
    let chev = Rect::from_center_size(Pos2::new(mr.right() - 11.0, mr.center().y), vec2(12.0, 12.0));
    crate::icons::paint(ui, chev, "chevron-down", 11.0, Color32::from_white_alpha(200));
    mresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Choose a model"));
    if mresp
        .on_hover_text(format!("Engine: {} — click to choose Built-in or Local Server", mspec.title))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        state.model_picker_open = !state.model_picker_open;
    }
}

/// Helper to draw a grip handle with dots for the drag bar.
fn draw_grip_handle(painter: &egui::Painter, rect: Rect, color: Color32) {
    let dot_radius = 1.2;
    let cx = rect.center().x;
    let cy = rect.center().y;
    for dy in [-7.0, -3.5, 0.0, 3.5, 7.0] {
        painter.circle_filled(Pos2::new(cx - 2.0, cy + dy), dot_radius, color);
        painter.circle_filled(Pos2::new(cx + 2.0, cy + dy), dot_radius, color);
    }
}

/// Helper to check if active document has a selection.
fn check_selection_mode(doc: &talos_photoshop_doc::Document) -> TaskbarMode {
    if let Some(sel) = doc.selection.as_ref() {
        let bounds = sel.content_bounds().intersect(&doc.bounds());
        if !bounds.is_empty() {
            return TaskbarMode::Selection;
        }
    }
    TaskbarMode::Default
}

/// Compute on-screen anchor position for the task bar.
fn compute_anchor_position(app: &TalosPhotoshopApp, mode: &TaskbarMode, canvas_bounds: Rect) -> Pos2 {
    // If pinned or previously dragged, honor that custom position
    if let (true, Some(pos)) = (app.ui.contextual_taskbar.pinned, app.ui.contextual_taskbar.pinned_pos) {
        return Pos2::new(pos[0], pos[1]);
    }
    if let Some(pos) = app.ui.contextual_taskbar.current_pos {
        return Pos2::new(pos[0], pos[1]);
    }

    let default_bottom_pos = Pos2::new(canvas_bounds.center().x, canvas_bounds.bottom() - 54.0);

    let Some(xf) = ViewXform::active(app) else {
        return default_bottom_pos;
    };

    let target = match mode {
        TaskbarMode::Crop => {
            if let Some(c) = app.ui.crop_rect {
                let min_x = c[0].min(c[2]);
                let max_x = c[0].max(c[2]);
                let max_y = c[1].max(c[3]);
                let cx = (min_x + max_x) * 0.5;
                let bottom_pt = xf.to_screen(cx as f32, max_y as f32);
                Pos2::new(bottom_pt.x, bottom_pt.y + 24.0)
            } else {
                default_bottom_pos
            }
        }
        TaskbarMode::Selection => {
            if let Some(active_st) = app.session.active()
                && let Some(sel) = active_st.doc.selection.as_ref()
            {
                let bounds = sel.content_bounds().intersect(&active_st.doc.bounds());
                if !bounds.is_empty() {
                    let cx = (bounds.x0 + bounds.x1) as f32 * 0.5;
                    let bottom_y = bounds.y1 as f32;
                    let bottom_pt = xf.to_screen(cx, bottom_y);
                    // Keep the bar in the bottom edge band when the selection sits in the upper/middle
                    // canvas so it never obscures artwork center or intercepts canvas context menus.
                    Pos2::new(bottom_pt.x, (bottom_pt.y + 24.0).max(default_bottom_pos.y))
                } else {
                    default_bottom_pos
                }
            } else {
                default_bottom_pos
            }
        }
        TaskbarMode::GenerativeLayer { .. } | TaskbarMode::Default => default_bottom_pos,
    };

    // Keep the taskbar comfortably within the visible canvas frame without panicking on narrow panels.
    clamp_to_bounds(target, canvas_bounds)
}

/// Clamps `target` within the safe interior of `canvas_bounds`, falling back to its midpoint when
/// the canvas is too narrow or short for margins.
fn clamp_to_bounds(target: Pos2, canvas_bounds: Rect) -> Pos2 {
    let clamp_axis = |v: f32, lo: f32, hi: f32| -> f32 {
        if !v.is_finite() || !lo.is_finite() || !hi.is_finite() {
            return (lo + hi) * 0.5;
        }
        if lo <= hi { v.clamp(lo, hi) } else { (lo + hi) * 0.5 }
    };
    let margin = 20.0;
    Pos2::new(
        clamp_axis(target.x, canvas_bounds.left() + 180.0, canvas_bounds.right() - 180.0),
        clamp_axis(target.y, canvas_bounds.top() + margin, canvas_bounds.bottom() - 48.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Vec2;
    use talos_photoshop_color::PixelFormat;
    use talos_photoshop_doc::Document;
    use talos_photoshop_raster::Surface;

    #[test]
    fn default_state_initializes_cleanly() {
        let state = ContextualTaskbarState::default();
        assert!(state.visible);
        assert!(!state.pinned);
        assert_eq!(state.selected_engine, "auto");
        assert_eq!(state.active_variation, 0);
        assert_eq!(state.variations_count, 3);
        assert!(state.prompt.is_empty());
    }

    #[test]
    fn taskbar_position_clamping_respects_canvas_bounds() {
        let bounds = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(800.0, 600.0));
        let far_off = Pos2::new(50.0, 10.0);
        let clamped = Pos2::new(
            far_off.x.clamp(bounds.left() + 180.0, bounds.right() - 180.0),
            far_off.y.clamp(bounds.top() + 20.0, bounds.bottom() - 48.0),
        );
        assert!(bounds.contains(clamped));
        assert_eq!(clamped.x, 280.0);
        assert_eq!(clamped.y, 70.0);
    }

    #[test]
    fn taskbar_position_clamping_handles_narrow_and_short_canvas_bounds() {
        let narrow = Rect::from_min_max(Pos2::new(40.0, 0.0), Pos2::new(275.0, 50.0));
        let clamped = clamp_to_bounds(Pos2::new(150.0, 25.0), narrow);
        assert!((clamped.x - narrow.center().x).abs() < 1e-3);
        assert!(clamped.y.is_finite());
    }

    #[test]
    fn check_selection_mode_detects_presence_of_selection() {
        use talos_photoshop_color::{ColorMode, SampleType};
        use talos_photoshop_doc::Size;

        let mut doc = Document::new("Test", Size::new(100, 100), ColorMode::Rgb, SampleType::U8);
        assert_eq!(check_selection_mode(&doc), TaskbarMode::Default);

        let mut sel = Surface::with_default(PixelFormat::GRAY8, &[0.0]);
        sel.fill_rect(talos_photoshop_geom::Rect::new(10, 10, 40, 40), &[1.0]);
        doc.selection = Some(sel);
        assert_eq!(check_selection_mode(&doc), TaskbarMode::Selection);
    }

    #[test]
    fn engine_cycling_transitions_correctly() {
        let mut engine = "auto".to_string();
        let next = if engine == "auto" { "local" } else { "auto" };
        assert_eq!(next, "local");

        engine = next.to_string();
        let next2 = if engine == "auto" { "local" } else { "auto" };
        assert_eq!(next2, "auto");
    }

    #[test]
    fn pinning_and_reset_state_transitions() {
        let mut state = ContextualTaskbarState::default();
        assert!(!state.pinned);
        assert!(state.pinned_pos.is_none());

        // Simulate drag and pin
        state.current_pos = Some([250.0, 400.0]);
        state.pinned = true;
        state.pinned_pos = state.current_pos;
        assert_eq!(state.pinned_pos, Some([250.0, 400.0]));

        // Simulate Reset Bar Position
        state.current_pos = None;
        state.pinned = false;
        state.pinned_pos = None;
        assert!(!state.pinned);
        assert!(state.current_pos.is_none());
        assert!(state.pinned_pos.is_none());
    }

    #[test]
    fn generating_state_and_cancel_transitions() {
        let mut state = ContextualTaskbarState::default();
        assert!(!state.is_generating);
        assert!(state.pending_cmd.is_none());
        assert!(!state.just_queued);

        // Queue generation
        state.is_generating = true;
        state.just_queued = true;
        state.pending_cmd = Some(("edit.generativeFill", json!({ "prompt": "" })));
        assert!(state.is_generating);
        assert!(state.pending_cmd.is_some());

        // Cancel generation
        state.is_generating = false;
        state.pending_cmd = None;
        state.just_queued = false;
        assert!(!state.is_generating);
        assert!(state.pending_cmd.is_none());
    }

    #[test]
    fn reference_image_attaches_into_generative_params() {
        let mut params = json!({ "prompt": "forest", "engine": "auto", "newLayer": true });
        attach_reference_param(&mut params, Some("data:image/png;base64,AAAA"));
        assert_eq!(params["referenceImage"], "data:image/png;base64,AAAA");

        let mut blank = json!({ "prompt": "" });
        attach_reference_param(&mut blank, None);
        assert!(blank.get("referenceImage").is_none());
    }

    #[test]
    fn restyle_and_recompose_params_build_cleanly() {
        let st = ContextualTaskbarState {
            restyle_strength: 82.0,
            preserve_color: 40.0,
            preserve_detail: 65.0,
            ..Default::default()
        };
        let rp = build_restyle_params(&st, "Anime Studio", true);
        assert_eq!(rp["prompt"], "Anime Studio");
        assert_eq!(rp["styleStrength"], 82);
        assert_eq!(rp["preserveColor"], 40);
        assert_eq!(rp["preserveDetail"], 65);
        assert_eq!(rp["newLayer"], true);

        let rcp = build_recompose_params("9:16", "sky continuation", "auto");
        assert_eq!(rcp["aspectRatio"], "9:16");
        assert_eq!(rcp["protectSubject"], true);
        assert_eq!(rcp["seamAmount"], 35);
    }

    #[test]
    fn partner_and_builtin_models_select_and_map_engine_cleanly() {
        let mut st = ContextualTaskbarState::default();
        assert_eq!(st.selected_model, "flux");
        assert_eq!(st.active_model_short_label(), "FLUX.1 dev");
        assert_eq!(st.engine_param_for_selected_model(), "auto");

        st.select_model("flux-turbo");
        assert_eq!(st.active_model_short_label(), "FLUX Turbo 8s");
        assert_eq!(st.engine_param_for_selected_model(), "auto");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("flux-krea");
        assert_eq!(st.active_model_short_label(), "FLUX.1 Krea");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("qwen-edit");
        assert_eq!(st.active_model_short_label(), "Qwen Edit");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("flux-2-klein");
        assert_eq!(st.active_model_short_label(), "FLUX.2 Klein");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("flux-kontext");
        assert_eq!(st.active_model_short_label(), "FLUX Kontext");
        assert_eq!(st.engine_param_for_selected_model(), "auto");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("flux-fill");
        assert_eq!(st.active_model_short_label(), "FLUX Fill");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("z-image");
        assert_eq!(st.active_model_short_label(), "Z-Image Turbo");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("sd-webui");
        assert_eq!(st.active_model_short_label(), "SD WebUI");
        assert_eq!(st.engine_param_for_selected_model(), "auto");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("comfyui");
        assert_eq!(st.active_model_short_label(), "ComfyUI Auto");
        assert_eq!(st.engine_param_for_selected_model(), "auto");
        assert_eq!(st.model_picker_tab, 1);

        st.select_model("local");
        assert_eq!(st.active_model_short_label(), "Offline Local");
        assert_eq!(st.engine_param_for_selected_model(), "local");
        assert_eq!(st.model_picker_tab, 0);
    }

    #[test]
    fn taskbar_tracks_and_cancels_background_generative_job() {
        let mut app = TalosPhotoshopApp::new(talos_photoshop_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.ui.contextual_taskbar.is_generating = true;
        app.ui.contextual_taskbar.active_job_id = Some(42);
        app.ui.contextual_taskbar.active_job_cmd = Some("edit.generativeFill");
        app.ui.contextual_taskbar.prompt = "promo banner".into();

        let ev_done = talos_photoshop_engine::jobs::JobEvent {
            id: talos_photoshop_engine::jobs::JobId(42),
            command: "edit.generativeFill".into(),
            label: "Generative Fill".into(),
            document: None,
            outcome: talos_photoshop_engine::jobs::JobOutcome::Done(json!({
                "layerId": 99,
                "variationsCount": 3
            })),
        };
        assert!(on_job_event(&mut app, &ev_done));
        assert!(!app.ui.contextual_taskbar.is_generating);
        assert!(app.ui.contextual_taskbar.active_job_id.is_none());
        assert_eq!(app.ui.contextual_taskbar.last_generative_layer, Some(99));
        assert_eq!(app.ui.contextual_taskbar.variations_count, 3);
        assert!(app.ui.contextual_taskbar.last_error.is_none());
        assert!(app.ui.contextual_taskbar.prompt.is_empty(), "successful generation clears prompt");

        app.ui.contextual_taskbar.is_generating = true;
        app.ui.contextual_taskbar.active_job_id = Some(43);
        app.ui.contextual_taskbar.prompt = "keep on failure".into();
        let ev_fail = talos_photoshop_engine::jobs::JobEvent {
            id: talos_photoshop_engine::jobs::JobId(43),
            command: "edit.generativeFill".into(),
            label: "Generative Fill".into(),
            document: None,
            outcome: talos_photoshop_engine::jobs::JobOutcome::Failed("network error".into()),
        };
        assert!(on_job_event(&mut app, &ev_fail));
        assert!(!app.ui.contextual_taskbar.is_generating);
        assert_eq!(app.ui.contextual_taskbar.last_error.as_deref(), Some("network error"));
        assert_eq!(app.ui.contextual_taskbar.prompt, "keep on failure", "failed generation preserves prompt");

        app.ui.contextual_taskbar.is_generating = true;
        app.ui.contextual_taskbar.active_job_id = Some(44);
        app.ui.contextual_taskbar.prompt = "keep on cancel".into();
        let ev_cancel = talos_photoshop_engine::jobs::JobEvent {
            id: talos_photoshop_engine::jobs::JobId(44),
            command: "edit.generativeFill".into(),
            label: "Generative Fill".into(),
            document: None,
            outcome: talos_photoshop_engine::jobs::JobOutcome::Cancelled,
        };
        assert!(on_job_event(&mut app, &ev_cancel));
        assert!(!app.ui.contextual_taskbar.is_generating);
        assert!(app.ui.contextual_taskbar.last_error.is_none());
        assert_eq!(app.ui.contextual_taskbar.prompt, "keep on cancel", "cancelled generation preserves prompt");
    }
}

