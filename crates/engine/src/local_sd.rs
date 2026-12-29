//! Local-only image generation bridge for self-hosted Stable Diffusion servers on this machine:
//! - Automatic1111 / SD WebUI / Forge / SD.Next (`http://127.0.0.1:7860`, `/sdapi/v1/txt2img` & `/img2img`)
//! - ComfyUI (`http://127.0.0.1:8188`, `/system_stats`, `/object_info`, `/prompt`, `/history`, `/view`)
//!
//! Zero API keys, zero cloud tokens, and zero external network connections: every URL is restricted
//! to local loopback hosts (`127.0.0.1`, `localhost`, `::1`).

#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use serde_json::{Value, json};

use crate::commands::CommandSpec;
#[cfg(not(target_arch = "wasm32"))]
use crate::{EngineError, Result, Session};

pub const URL_ENV: &str = "TALOS_PHOTOSHOP_LOCAL_SD_URL";
pub const DEFAULT_SD_WEBUI_URL: &str = "http://127.0.0.1:7860";
pub const DEFAULT_COMFYUI_URL: &str = "http://127.0.0.1:8188";
#[cfg(not(target_arch = "wasm32"))]
const URL_FILE: &str = "local_sd_url";
const MAX_URL_LEN: usize = 256;
#[cfg(not(target_arch = "wasm32"))]
const MAX_RESPONSE_BYTES: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigSource {
    Env,
    File,
}

impl ConfigSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Env => "environment",
            Self::File => "file",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalBackend {
    SdWebUi,
    ComfyUi,
}

impl LocalBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SdWebUi => "sd-webui",
            Self::ComfyUi => "comfyui",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SdWebUi => "SD WebUI / Forge",
            Self::ComfyUi => "ComfyUI",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeStatus {
    pub reachable: bool,
    pub backend: Option<LocalBackend>,
    pub url: Option<String>,
    pub model: Option<String>,
}

/// Validates that `raw` is a safe local loopback HTTP(S) base URL (never an external host).
pub fn valid_local_url(raw: &str) -> std::result::Result<String, String> {
    if raw.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err("the local server URL must not contain newline or null control characters".into());
    }
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("the local server URL is empty".into());
    }
    if trimmed.len() > MAX_URL_LEN {
        return Err(format!("the local server URL exceeds {MAX_URL_LEN} characters"));
    }
    if !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("the local server URL must use visible ASCII characters without spaces".into());
    }
    if trimmed.contains('@') || trimmed.contains('?') || trimmed.contains('#') {
        return Err("the local server URL must be a plain base URL (e.g. http://127.0.0.1:7860)".into());
    }

    let lower = trimmed.to_ascii_lowercase();
    let (scheme, rest) = if let Some(r) = lower.strip_prefix("http://") {
        ("http://", r)
    } else if let Some(r) = lower.strip_prefix("https://") {
        ("https://", r)
    } else {
        return Err("the local server URL must start with http:// or https://".into());
    };

    if rest.contains('/') {
        return Err("enter only the host and port without a path (e.g. http://127.0.0.1:7860)".into());
    }

    let (host, port_opt) = if let Some(bracketed) = rest.strip_prefix('[') {
        let Some((h, after)) = bracketed.split_once(']') else {
            return Err("invalid IPv6 loopback bracket in URL".into());
        };
        let port = if let Some(p) = after.strip_prefix(':') {
            Some(p)
        } else if after.is_empty() {
            None
        } else {
            return Err("unexpected characters after `]` in URL".into());
        };
        (h, port)
    } else if let Some((h, p)) = rest.split_once(':') {
        (h, Some(p))
    } else {
        (rest, None)
    };

    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err("only loopback local hosts (127.0.0.1, localhost, or ::1) are allowed; Talos Photoshop runs locally without external APIs".into());
    }

    if let Some(p_str) = port_opt {
        let p_num: u16 = p_str.parse().map_err(|_| "invalid port number in local server URL".to_string())?;
        if p_num == 0 {
            return Err("port number must be 1..=65535".into());
        }
    }

    let canonical_host = if host == "::1" { "[::1]" } else { host };
    let mut out = format!("{scheme}{canonical_host}");
    if let Some(p_str) = port_opt {
        out.push(':');
        out.push_str(p_str);
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn url_file() -> std::result::Result<PathBuf, String> {
    crate::local_ai::data_dir().map(|d| d.join(URL_FILE))
}

#[cfg(target_arch = "wasm32")]
fn url_file() -> std::result::Result<PathBuf, String> {
    Err("local server configuration is not available in the browser build".into())
}

pub fn configured_url() -> Option<(String, ConfigSource)> {
    for var in [URL_ENV] {
        if let Some(u) = std::env::var(var).ok().and_then(|v| valid_local_url(&v).ok()) {
            return Some((u, ConfigSource::Env));
        }
    }
    let text = std::fs::read_to_string(url_file().ok()?).ok()?;
    valid_local_url(&text).ok().map(|u| (u, ConfigSource::File))
}

pub fn set_configured_url(url: Option<&str>) -> std::result::Result<(), String> {
    let path = url_file()?;
    let Some(raw) = url else {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("can't remove {}: {e}", path.display())),
        };
    };
    let clean = valid_local_url(raw)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    std::fs::write(&part, format!("{clean}\n")).map_err(|e| format!("can't write {}: {e}", part.display()))?;
    std::fs::rename(&part, &path).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("can't save local server URL to {}: {e}", path.display())
    })
}

pub fn candidate_endpoints(preferred_model: Option<&str>) -> Vec<(String, LocalBackend)> {
    let pref = preferred_model.map(str::to_ascii_lowercase);
    let prefer_sd_webui = pref.as_deref().is_some_and(|m| m.contains("sd-webui") || m.contains("sd_webui") || m.contains("forge") || m.contains("a1111"));

    if let Some((custom, _)) = configured_url() {
        return if prefer_sd_webui {
            vec![(custom.clone(), LocalBackend::SdWebUi), (custom, LocalBackend::ComfyUi)]
        } else {
            vec![(custom.clone(), LocalBackend::ComfyUi), (custom, LocalBackend::SdWebUi)]
        };
    }

    if prefer_sd_webui {
        vec![(DEFAULT_SD_WEBUI_URL.into(), LocalBackend::SdWebUi), (DEFAULT_COMFYUI_URL.into(), LocalBackend::ComfyUi)]
    } else {
        vec![(DEFAULT_COMFYUI_URL.into(), LocalBackend::ComfyUi), (DEFAULT_SD_WEBUI_URL.into(), LocalBackend::SdWebUi)]
    }
}

#[allow(clippy::too_many_arguments)]
pub fn sd_webui_payload(
    prompt: &str,
    negative_prompt: &str,
    width: usize,
    height: usize,
    seed: u64,
    init_b64: Option<&str>,
    mask_b64: Option<&str>,
    denoising_strength: f32,
) -> Value {
    let mut obj = json!({
        "prompt": prompt,
        "negative_prompt": negative_prompt,
        "width": width,
        "height": height,
        "steps": 20,
        "cfg_scale": 6.5,
        "seed": (seed % 2_147_483_647) as i64,
        "batch_size": 1,
        "n_iter": 1
    });
    if let (Some(init), Some(map)) = (init_b64, obj.as_object_mut()) {
        map.insert("init_images".into(), json!([init]));
        map.insert("denoising_strength".into(), json!(f64::from(denoising_strength.clamp(0.15, 0.98))));
        if let Some(mask) = mask_b64 {
            map.insert("mask".into(), json!(mask));
            map.insert("mask_blur".into(), json!(4));
            map.insert("inpainting_fill".into(), json!(1));
            map.insert("inpaint_full_res".into(), json!(true));
        }
    }
    obj
}

/// Returns `true` when `name` looks like a usable 2D image checkpoint (rejecting TTS/audio/video/3D models).
pub fn is_usable_image_checkpoint(name: &str) -> bool {
    let low = name.trim().replace('\\', "/").to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    if !(low.ends_with(".safetensors") || low.ends_with(".ckpt")) {
        return false;
    }
    !matches_non_image_weight(&low)
}

/// Returns `true` when `name` looks like a usable 2D image UNET weight.
pub fn is_usable_image_unet(name: &str) -> bool {
    let low = name.trim().replace('\\', "/").to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    if !(low.ends_with(".safetensors") || low.ends_with(".ckpt") || low.ends_with(".gguf")) {
        return false;
    }
    !matches_non_image_weight(&low)
}

fn matches_non_image_weight(low: &str) -> bool {
    [
        "f5-tts",
        "f5tts",
        "vivoice",
        "ace_step",
        "ace-step",
        "hunyuan3d",
        "hunyuan_video",
        "hunyuanvideo",
        "svd_",
        "svd-",
        "wan2.",
        "wan2_",
        "cogvideo",
        "ltxv",
        "mochi",
        "ic-light",
        "iclight",
        "/tts/",
        "audio",
        "whisper",
        "wav2vec",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

/// Capabilities and installed models discovered from a local ComfyUI server.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ComfyCaps {
    pub checkpoints: Vec<String>,
    pub unets: Vec<String>,
    pub unets_gguf: Vec<String>,
    pub unets_gguf_kj: Vec<String>,
    pub dual_clips: Vec<String>,
    pub single_clips: Vec<String>,
    pub vaes: Vec<String>,
    pub loras: Vec<String>,
    pub style_models: Vec<String>,
    pub clip_visions: Vec<String>,
    pub has_flux_guidance: bool,
    pub has_inpaint_cond: bool,
    pub has_diff_diff: bool,
    pub has_ref_latent: bool,
    pub has_kontext_scale: bool,
    pub has_auraflow: bool,
    pub has_sd3_latent: bool,
    pub has_zero_out: bool,
    pub has_qwen_edit_plus: bool,
    pub has_qwen_edit: bool,
    pub has_flux2_latent: bool,
    pub has_flux2_scheduler: bool,
    pub has_sampler_custom_adv: bool,
    pub has_gguf_kj: bool,
    pub has_torch_settings: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FluxClipVaeSource {
    Checkpoint { ckpt: String },
    Separate { clip_l: String, t5: String, vae: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FluxRefConfig {
    pub style_model: String,
    pub clip_vision: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ComfyModelPlan {
    FluxCheckpoint { ckpt: String, turbo_lora: Option<String>, redux: Option<FluxRefConfig> },
    FluxDevUnet { unet: String, clip_vae: FluxClipVaeSource, turbo_lora: Option<String>, redux: Option<FluxRefConfig> },
    FluxFillUnet { unet: String, clip_vae: FluxClipVaeSource, redux: Option<FluxRefConfig> },
    FluxKontextUnet { unet: String, clip_vae: FluxClipVaeSource, redux: Option<FluxRefConfig> },
    FluxKreaUnet { unet: String, is_gguf: bool, clip_vae: FluxClipVaeSource, turbo_lora: Option<String>, redux: Option<FluxRefConfig> },
    QwenImageEdit { unet: String, is_gguf: bool, clip_qwen: String, vae: String, lightning_lora: Option<String> },
    Flux2Klein { unet: String, is_gguf: bool, clip_qwen3: String, vae: String },
    ZImageTurbo { unet: String, clip_qwen: String, vae: String },
    StandardCheckpoint { ckpt: String },
}

impl ComfyModelPlan {
    pub fn model_name(&self) -> &str {
        match self {
            Self::FluxCheckpoint { ckpt, .. } | Self::StandardCheckpoint { ckpt } => ckpt,
            Self::FluxDevUnet { unet, .. }
            | Self::FluxFillUnet { unet, .. }
            | Self::FluxKontextUnet { unet, .. }
            | Self::FluxKreaUnet { unet, .. }
            | Self::QwenImageEdit { unet, .. }
            | Self::Flux2Klein { unet, .. }
            | Self::ZImageTurbo { unet, .. } => unet,
        }
    }
}

pub fn extract_node_enum_list(object_info: &Value, node: &str, field: &str) -> Vec<String> {
    object_info
        .get(node)
        .and_then(|n| n.pointer(&format!("/input/required/{field}/0")))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).collect())
        .unwrap_or_default()
}

pub fn extract_first_comfy_checkpoint(object_info: &Value) -> Option<String> {
    extract_node_enum_list(object_info, "CheckpointLoaderSimple", "ckpt_name").into_iter().find(|s| is_usable_image_checkpoint(s))
}

fn pick_matching(list: &[String], needles: &[&str], excludes: &[&str]) -> Option<String> {
    list.iter()
        .find(|item| {
            let low = item.to_ascii_lowercase();
            needles.iter().all(|n| low.contains(n)) && !excludes.iter().any(|e| low.contains(e))
        })
        .cloned()
}

fn flux_clip_vae(caps: &ComfyCaps) -> Option<FluxClipVaeSource> {
    // Reusing an all-in-one FLUX checkpoint's CLIP+VAE avoids ComfyUI 0.28 DualCLIPLoader meta-tensor issues.
    if let Some(ckpt) = pick_matching(&caps.checkpoints, &["flux", "dev"], &["fill", "kontext", "krea", "klein"])
        .or_else(|| pick_matching(&caps.checkpoints, &["flux"], &["fill", "kontext", "krea", "klein"]))
    {
        return Some(FluxClipVaeSource::Checkpoint { ckpt });
    }
    let clip_l = pick_matching(&caps.dual_clips, &["clip_l"], &[])?;
    let t5 = pick_matching(&caps.dual_clips, &["t5"], &[])?;
    let vae = pick_matching(&caps.vaes, &["ae.safetensors"], &[]).or_else(|| pick_matching(&caps.vaes, &["flux"], &["flux2"])).or_else(|| {
        caps.vaes.iter().find(|v| v.ends_with(".safetensors") && !v.to_ascii_lowercase().contains("flux2") && !v.to_ascii_lowercase().contains("qwen")).cloned()
    })?;
    Some(FluxClipVaeSource::Separate { clip_l, t5, vae })
}

fn flux_turbo_lora(caps: &ComfyCaps) -> Option<String> {
    pick_matching(&caps.loras, &["flux", "turbo"], &[]).or_else(|| pick_matching(&caps.loras, &["turbo", "8step"], &[]))
}

fn flux_redux_config(caps: &ComfyCaps, has_ref: bool) -> Option<FluxRefConfig> {
    if !has_ref {
        return None;
    }
    let style_model = pick_matching(&caps.style_models, &["redux"], &[])?;
    let clip_vision = pick_matching(&caps.clip_visions, &["sigclip"], &[]).or_else(|| caps.clip_visions.first().cloned())?;
    Some(FluxRefConfig { style_model, clip_vision })
}

fn z_image_plan(caps: &ComfyCaps) -> Option<ComfyModelPlan> {
    let unet = pick_matching(&caps.unets, &["z_image"], &[])?;
    let clip_qwen =
        pick_matching(&caps.single_clips, &["qwen"], &["2.5", "qwen3", "qwen_3_8"]).or_else(|| pick_matching(&caps.single_clips, &["qwen"], &["2.5"]))?;
    let vae = pick_matching(&caps.vaes, &["ae.safetensors"], &[])
        .or_else(|| caps.vaes.iter().find(|v| v.ends_with(".safetensors") && !v.to_ascii_lowercase().contains("flux2")).cloned())?;
    Some(ComfyModelPlan::ZImageTurbo { unet, clip_qwen, vae })
}

fn flux_dev_plan(caps: &ComfyCaps, turbo_lora: Option<String>, redux: Option<FluxRefConfig>) -> Option<ComfyModelPlan> {
    if let Some(ckpt) = pick_matching(&caps.checkpoints, &["flux", "dev"], &["fill", "kontext", "krea", "klein"])
        .or_else(|| pick_matching(&caps.checkpoints, &["flux"], &["fill", "kontext", "krea", "klein"]))
    {
        return Some(ComfyModelPlan::FluxCheckpoint { ckpt, turbo_lora, redux });
    }
    let unet = pick_matching(&caps.unets, &["flux"], &["fill", "kontext", "krea", "klein"])?;
    let clip_vae = flux_clip_vae(caps)?;
    Some(ComfyModelPlan::FluxDevUnet { unet, clip_vae, turbo_lora, redux })
}

fn flux_krea_plan(caps: &ComfyCaps, turbo_lora: Option<String>, redux: Option<FluxRefConfig>) -> Option<ComfyModelPlan> {
    let (unet, is_gguf) = if let Some(u) = pick_matching(&caps.unets, &["flux", "krea"], &[]).or_else(|| pick_matching(&caps.unets, &["krea"], &[])) {
        (u, false)
    } else if let Some(u) = pick_matching(&caps.unets_gguf, &["krea"], &[]) {
        (u, true)
    } else if let Some(ckpt) = pick_matching(&caps.checkpoints, &["flux", "krea"], &[]) {
        return Some(ComfyModelPlan::FluxCheckpoint { ckpt, turbo_lora, redux });
    } else {
        return None;
    };
    let clip_vae = flux_clip_vae(caps)?;
    Some(ComfyModelPlan::FluxKreaUnet { unet, is_gguf, clip_vae, turbo_lora, redux })
}

fn qwen_edit_plan(caps: &ComfyCaps) -> Option<ComfyModelPlan> {
    let (unet, is_gguf) =
        if let Some(u) = pick_matching(&caps.unets_gguf, &["qwen", "edit"], &[]).or_else(|| pick_matching(&caps.unets_gguf_kj, &["qwen", "edit"], &[])) {
            (u, true)
        } else if let Some(u) = pick_matching(&caps.unets, &["qwen", "edit"], &[]) {
            (u, false)
        } else {
            return None;
        };
    let clip_qwen = pick_matching(&caps.single_clips, &["qwen_2.5_vl"], &[])
        .or_else(|| pick_matching(&caps.single_clips, &["qwen2.5"], &[]))
        .or_else(|| pick_matching(&caps.single_clips, &["qwen_2.5"], &[]))?;
    let vae = pick_matching(&caps.vaes, &["qwen_image_vae"], &[]).or_else(|| pick_matching(&caps.vaes, &["qwen"], &[]))?;
    let lightning_lora = pick_matching(&caps.loras, &["qwen", "edit", "lightning"], &[]).or_else(|| pick_matching(&caps.loras, &["qwen", "lightning"], &[]));
    Some(ComfyModelPlan::QwenImageEdit { unet, is_gguf, clip_qwen, vae, lightning_lora })
}

fn flux2_klein_plan(caps: &ComfyCaps) -> Option<ComfyModelPlan> {
    let (unet, is_gguf) = if let Some(u) = pick_matching(&caps.unets, &["flux", "klein"], &[]).or_else(|| pick_matching(&caps.unets, &["klein"], &[])) {
        (u, false)
    } else if let Some(u) = pick_matching(&caps.unets_gguf, &["klein"], &[]) {
        (u, true)
    } else {
        return None;
    };
    let clip_qwen3 = pick_matching(&caps.single_clips, &["qwen_3_8b"], &[])
        .or_else(|| pick_matching(&caps.single_clips, &["qwen3"], &[]))
        .or_else(|| pick_matching(&caps.single_clips, &["qwen_3"], &[]))?;
    let vae = pick_matching(&caps.vaes, &["flux2-vae"], &[]).or_else(|| pick_matching(&caps.vaes, &["flux2"], &[]))?;
    Some(ComfyModelPlan::Flux2Klein { unet, is_gguf, clip_qwen3, vae })
}

fn flux_fill_plan(caps: &ComfyCaps, redux: Option<FluxRefConfig>) -> Option<ComfyModelPlan> {
    if !caps.has_inpaint_cond {
        return None;
    }
    let unet = pick_matching(&caps.unets, &["flux", "fill"], &[])?;
    let clip_vae = flux_clip_vae(caps)?;
    Some(ComfyModelPlan::FluxFillUnet { unet, clip_vae, redux })
}

fn flux_kontext_plan(caps: &ComfyCaps, redux: Option<FluxRefConfig>) -> Option<ComfyModelPlan> {
    let unet = pick_matching(&caps.unets, &["flux", "kontext"], &[]).or_else(|| pick_matching(&caps.unets, &["kontext"], &[]))?;
    let clip_vae = flux_clip_vae(caps)?;
    Some(ComfyModelPlan::FluxKontextUnet { unet, clip_vae, redux })
}

fn standard_ckpt_plan(caps: &ComfyCaps) -> Option<ComfyModelPlan> {
    let ckpt = caps
        .checkpoints
        .iter()
        .find(|c| {
            let low = c.to_ascii_lowercase();
            is_usable_image_checkpoint(c) && !low.contains("flux") && !low.contains("z_image")
        })
        .or_else(|| caps.checkpoints.iter().find(|c| is_usable_image_checkpoint(c)))?
        .clone();
    Some(ComfyModelPlan::StandardCheckpoint { ckpt })
}

/// Chooses the best local ComfyUI model & node pipeline for the requested model and edit mode.
pub fn select_comfy_plan(caps: &ComfyCaps, preferred_model: Option<&str>, has_init: bool, has_mask: bool, has_ref: bool) -> Option<ComfyModelPlan> {
    let pref = preferred_model.unwrap_or("").trim().to_ascii_lowercase();
    let redux = flux_redux_config(caps, has_ref);
    if pref == "flux-turbo" {
        let turbo = flux_turbo_lora(caps)?;
        return flux_dev_plan(caps, Some(turbo), redux);
    }
    if pref == "flux-krea" {
        return flux_krea_plan(caps, None, redux);
    }
    if pref == "qwen-edit" {
        return qwen_edit_plan(caps);
    }
    if pref == "flux-2-klein" {
        return flux2_klein_plan(caps);
    }
    if pref == "flux-fill"
        && has_init
        && has_mask
        && let Some(p) = flux_fill_plan(caps, redux.clone())
    {
        return Some(p);
    }
    if pref == "flux-kontext"
        && has_init
        && let Some(p) = flux_kontext_plan(caps, redux.clone())
    {
        return Some(p);
    }
    if pref == "z-image"
        && let Some(p) = z_image_plan(caps)
    {
        return Some(p);
    }
    if matches!(pref.as_str(), "" | "auto" | "comfyui" | "flux")
        && has_init
        && has_mask
        && let Some(p) = flux_fill_plan(caps, redux.clone())
    {
        return Some(p);
    }
    flux_dev_plan(caps, None, redux.clone())
        .or_else(|| if has_init { flux_kontext_plan(caps, redux.clone()) } else { None })
        .or_else(|| flux_krea_plan(caps, None, redux))
        .or_else(|| flux2_klein_plan(caps))
        .or_else(|| qwen_edit_plan(caps))
        .or_else(|| z_image_plan(caps))
        .or_else(|| standard_ckpt_plan(caps))
}

#[cfg(not(target_arch = "wasm32"))]
fn missing_comfy_model_hint(base: &str, preferred_model: Option<&str>) -> String {
    match preferred_model.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "flux-turbo" => format!("Chưa tìm thấy LoRA FLUX Turbo 8-step (`loras/flux_turbo_8steps.safetensors`) hoặc model FLUX trên ComfyUI tại {base}"),
        "flux-krea" => format!("Chưa tìm thấy model FLUX.1 Krea dev (`diffusion_models/flux1-krea-dev_fp8_scaled.safetensors`) trên ComfyUI tại {base}"),
        "qwen-edit" => format!(
            "Chưa đủ file Qwen-Image-Edit 2511 (`unet/qwen-image-edit-2511-Q4_K_M.gguf`, `text_encoders/qwen_2.5_vl_7b_fp8_scaled.safetensors`, `vae/qwen_image_vae.safetensors`) trên ComfyUI tại {base}"
        ),
        "flux-2-klein" => format!(
            "Chưa đủ file FLUX.2 Klein 9B (`diffusion_models/flux-2-klein-9b*.safetensors` hoặc `unet/flux-2-klein-9b*.gguf`, `text_encoders/qwen_3_8b_fp8mixed.safetensors`, `vae/flux2-vae.safetensors`) trên ComfyUI tại {base}"
        ),
        _ => format!("ComfyUI đang chạy tại {base} nhưng chưa tìm thấy model FLUX / Krea / Qwen Edit / FLUX.2 / Z-Image / SD hợp lệ"),
    }
}

fn insert_flux_clip_vae(nodes: &mut serde_json::Map<String, Value>, clip_vae: &FluxClipVaeSource) -> (Value, Value) {
    match clip_vae {
        FluxClipVaeSource::Checkpoint { ckpt } => {
            nodes.insert("20".into(), json!({"class_type":"CheckpointLoaderSimple","inputs":{"ckpt_name":ckpt}}));
            (json!(["20", 1]), json!(["20", 2]))
        }
        FluxClipVaeSource::Separate { clip_l, t5, vae } => {
            nodes.insert("14".into(), json!({"class_type":"DualCLIPLoader","inputs":{"clip_name1":clip_l,"clip_name2":t5,"type":"flux","device":"cpu"}}));
            nodes.insert("15".into(), json!({"class_type":"VAELoader","inputs":{"vae_name":vae}}));
            (json!(["14", 0]), json!(["15", 0]))
        }
    }
}

fn insert_flux_neg(nodes: &mut serde_json::Map<String, Value>, caps: &ComfyCaps, clip_ref: &Value) -> Value {
    if caps.has_zero_out {
        nodes.insert("7".into(), json!({"class_type":"ConditioningZeroOut","inputs":{"conditioning":["6",0]}}));
    } else {
        nodes.insert("7".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":"","clip":clip_ref}}));
    }
    json!(["7", 0])
}

fn insert_optional_turbo_lora(nodes: &mut serde_json::Map<String, Value>, model_ref: Value, turbo_lora: Option<&str>, default_steps: usize) -> (Value, usize) {
    if let Some(lora) = turbo_lora {
        nodes.insert(
            "21".into(),
            json!({
                "class_type":"LoraLoaderModelOnly",
                "inputs":{"model":model_ref,"lora_name":lora,"strength_model":1.0}
            }),
        );
        (json!(["21", 0]), 8)
    } else {
        (model_ref, default_steps)
    }
}

fn insert_optional_redux(nodes: &mut serde_json::Map<String, Value>, cond_ref: Value, redux: Option<&FluxRefConfig>, uploaded_ref: Option<&str>) -> Value {
    let (Some(cfg), Some(ref_name)) = (redux, uploaded_ref) else {
        return cond_ref;
    };
    nodes.insert("22".into(), json!({"class_type":"LoadImage","inputs":{"image":ref_name}}));
    nodes.insert("23".into(), json!({"class_type":"CLIPVisionLoader","inputs":{"clip_name":cfg.clip_vision}}));
    nodes.insert("24".into(), json!({"class_type":"CLIPVisionEncode","inputs":{"clip_vision":["23",0],"image":["22",0],"crop":"center"}}));
    nodes.insert("25".into(), json!({"class_type":"StyleModelLoader","inputs":{"style_model_name":cfg.style_model}}));
    nodes.insert(
        "26".into(),
        json!({
            "class_type":"StyleModelApply",
            "inputs":{
                "conditioning":cond_ref,
                "style_model":["25",0],
                "clip_vision_output":["24",0],
                "strength":0.40,
                "strength_type":"attn_bias"
            }
        }),
    );
    json!(["26", 0])
}

struct LatentSetup<'a> {
    width: usize,
    height: usize,
    denoise: f64,
    uploaded_init: Option<&'a str>,
    uploaded_mask: Option<&'a str>,
    use_flux2_latent: bool,
}

fn insert_latent_or_init(nodes: &mut serde_json::Map<String, Value>, caps: &ComfyCaps, vae_ref: &Value, setup: &LatentSetup<'_>) -> (Value, f64) {
    if let Some(init_name) = setup.uploaded_init {
        nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
        nodes.insert("11".into(), json!({"class_type":"VAEEncode","inputs":{"pixels":["10",0],"vae":vae_ref}}));
        if let Some(mask_name) = setup.uploaded_mask {
            nodes.insert("12".into(), json!({"class_type":"LoadImageMask","inputs":{"image":mask_name,"channel":"red"}}));
            nodes.insert("13".into(), json!({"class_type":"SetLatentNoiseMask","inputs":{"samples":["11",0],"mask":["12",0]}}));
            (json!(["13", 0]), setup.denoise)
        } else {
            (json!(["11", 0]), setup.denoise)
        }
    } else {
        let empty_cls = if setup.use_flux2_latent && caps.has_flux2_latent {
            "EmptyFlux2LatentImage"
        } else if caps.has_sd3_latent {
            "EmptySD3LatentImage"
        } else {
            "EmptyLatentImage"
        };
        nodes.insert("5".into(), json!({"class_type":empty_cls,"inputs":{"width":setup.width,"height":setup.height,"batch_size":1}}));
        (json!(["5", 0]), 1.0)
    }
}

struct FluxStdInputs<'a> {
    prompt: &'a str,
    width: usize,
    height: usize,
    denoise: f64,
    seed: u64,
    steps: usize,
    clip_ref: Value,
    vae_ref: Value,
    model_ref: Value,
    turbo_lora: Option<&'a str>,
    redux: Option<&'a FluxRefConfig>,
    uploaded_init: Option<&'a str>,
    uploaded_mask: Option<&'a str>,
    uploaded_ref: Option<&'a str>,
}

fn finish_flux_std_workflow(caps: &ComfyCaps, mut nodes: serde_json::Map<String, Value>, inp: FluxStdInputs<'_>) -> Value {
    let (model_ref, steps) = insert_optional_turbo_lora(&mut nodes, inp.model_ref, inp.turbo_lora, inp.steps);
    nodes.insert("6".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":inp.prompt,"clip":inp.clip_ref}}));
    let redux_cond = insert_optional_redux(&mut nodes, json!(["6", 0]), inp.redux, inp.uploaded_ref);
    let pos_ref = if caps.has_flux_guidance {
        nodes.insert("16".into(), json!({"class_type":"FluxGuidance","inputs":{"guidance":3.5,"conditioning":redux_cond}}));
        json!(["16", 0])
    } else {
        redux_cond
    };
    let neg_ref = insert_flux_neg(&mut nodes, caps, &inp.clip_ref);
    let (latent_ref, eff_denoise) = insert_latent_or_init(
        &mut nodes,
        caps,
        &inp.vae_ref,
        &LatentSetup {
            width: inp.width,
            height: inp.height,
            denoise: inp.denoise,
            uploaded_init: inp.uploaded_init,
            uploaded_mask: inp.uploaded_mask,
            use_flux2_latent: false,
        },
    );
    nodes.insert(
        "3".into(),
        json!({
            "class_type":"KSampler",
            "inputs":{
                "seed":inp.seed,"steps":steps,"cfg":1.0,"sampler_name":"euler","scheduler":"simple","denoise":eff_denoise,
                "model":model_ref,"positive":pos_ref,"negative":neg_ref,"latent_image":latent_ref
            }
        }),
    );
    nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":inp.vae_ref}}));
    nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
    json!({"client_id":"photocraft","prompt":nodes})
}

/// Builds a ComfyUI API workflow JSON for the chosen local model plan.
#[allow(clippy::too_many_arguments)]
pub fn build_comfy_workflow(
    plan: &ComfyModelPlan,
    caps: &ComfyCaps,
    prompt: &str,
    negative_prompt: &str,
    width: usize,
    height: usize,
    denoise: f32,
    seed: u64,
    uploaded_init: Option<&str>,
    uploaded_mask: Option<&str>,
    uploaded_ref: Option<&str>,
) -> Value {
    let s = seed % 2_147_483_647;
    let den = f64::from(denoise.clamp(0.15, 0.98));
    let mut nodes = serde_json::Map::new();

    match plan {
        ComfyModelPlan::FluxFillUnet { unet, clip_vae, redux } => {
            if let (Some(init_name), Some(mask_name)) = (uploaded_init, uploaded_mask) {
                nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
                let model_ref = if caps.has_diff_diff {
                    nodes.insert("17".into(), json!({"class_type":"DifferentialDiffusion","inputs":{"model":["4",0]}}));
                    json!(["17", 0])
                } else {
                    json!(["4", 0])
                };
                let (clip_ref, vae_ref) = insert_flux_clip_vae(&mut nodes, clip_vae);
                nodes.insert("6".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":prompt,"clip":clip_ref}}));
                let redux_cond = insert_optional_redux(&mut nodes, json!(["6", 0]), redux.as_ref(), uploaded_ref);
                let pos_ref = if caps.has_flux_guidance {
                    nodes.insert("16".into(), json!({"class_type":"FluxGuidance","inputs":{"guidance":30.0,"conditioning":redux_cond}}));
                    json!(["16", 0])
                } else {
                    redux_cond
                };
                let neg_ref = insert_flux_neg(&mut nodes, caps, &clip_ref);
                nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
                nodes.insert("11".into(), json!({"class_type":"LoadImageMask","inputs":{"image":mask_name,"channel":"red"}}));
                nodes.insert(
                    "12".into(),
                    json!({
                        "class_type":"InpaintModelConditioning",
                        "inputs":{"positive":pos_ref,"negative":neg_ref,"vae":vae_ref,"pixels":["10",0],"mask":["11",0],"noise_mask":true}
                    }),
                );
                nodes.insert(
                    "3".into(),
                    json!({
                        "class_type":"KSampler",
                        "inputs":{
                            "seed":s,"steps":20,"cfg":1.0,"sampler_name":"euler","scheduler":"normal","denoise":1.0,
                            "model":model_ref,"positive":["12",0],"negative":["12",1],"latent_image":["12",2]
                        }
                    }),
                );
                nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":vae_ref}}));
                nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
                return json!({"client_id":"photocraft","prompt":nodes});
            }
            return build_comfy_workflow(
                &ComfyModelPlan::FluxDevUnet { unet: unet.clone(), clip_vae: clip_vae.clone(), turbo_lora: None, redux: redux.clone() },
                caps,
                prompt,
                negative_prompt,
                width,
                height,
                denoise,
                seed,
                uploaded_init,
                uploaded_mask,
                uploaded_ref,
            );
        }
        ComfyModelPlan::FluxKontextUnet { unet, clip_vae, redux } => {
            nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
            let (clip_ref, vae_ref) = insert_flux_clip_vae(&mut nodes, clip_vae);
            nodes.insert("6".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":prompt,"clip":clip_ref}}));
            let mut cond_ref = json!(["6", 0]);
            if let Some(init_name) = uploaded_init
                && caps.has_ref_latent
            {
                nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
                let scaled = if caps.has_kontext_scale {
                    nodes.insert("18".into(), json!({"class_type":"FluxKontextImageScale","inputs":{"image":["10",0]}}));
                    json!(["18", 0])
                } else {
                    json!(["10", 0])
                };
                nodes.insert("11".into(), json!({"class_type":"VAEEncode","inputs":{"pixels":scaled,"vae":vae_ref}}));
                nodes.insert("19".into(), json!({"class_type":"ReferenceLatent","inputs":{"conditioning":cond_ref,"latent":["11",0]}}));
                cond_ref = json!(["19", 0]);
            }
            let redux_cond = insert_optional_redux(&mut nodes, cond_ref, redux.as_ref(), uploaded_ref);
            let pos_ref = if caps.has_flux_guidance {
                nodes.insert("16".into(), json!({"class_type":"FluxGuidance","inputs":{"guidance":2.5,"conditioning":redux_cond}}));
                json!(["16", 0])
            } else {
                redux_cond
            };
            let neg_ref = insert_flux_neg(&mut nodes, caps, &clip_ref);
            let empty_cls = if caps.has_sd3_latent { "EmptySD3LatentImage" } else { "EmptyLatentImage" };
            nodes.insert("5".into(), json!({"class_type":empty_cls,"inputs":{"width":width,"height":height,"batch_size":1}}));
            nodes.insert(
                "3".into(),
                json!({
                    "class_type":"KSampler",
                    "inputs":{
                        "seed":s,"steps":20,"cfg":1.0,"sampler_name":"euler","scheduler":"simple","denoise":1.0,
                        "model":["4",0],"positive":pos_ref,"negative":neg_ref,"latent_image":["5",0]
                    }
                }),
            );
            nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":vae_ref}}));
            nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
        }
        ComfyModelPlan::FluxCheckpoint { ckpt, turbo_lora, redux } => {
            nodes.insert("4".into(), json!({"class_type":"CheckpointLoaderSimple","inputs":{"ckpt_name":ckpt}}));
            let steps = if ckpt.to_ascii_lowercase().contains("schnell") { 4 } else { 20 };
            return finish_flux_std_workflow(
                caps,
                nodes,
                FluxStdInputs {
                    prompt,
                    width,
                    height,
                    denoise: den,
                    seed: s,
                    steps,
                    clip_ref: json!(["4", 1]),
                    vae_ref: json!(["4", 2]),
                    model_ref: json!(["4", 0]),
                    turbo_lora: turbo_lora.as_deref(),
                    redux: redux.as_ref(),
                    uploaded_init,
                    uploaded_mask,
                    uploaded_ref,
                },
            );
        }
        ComfyModelPlan::FluxDevUnet { unet, clip_vae, turbo_lora, redux } => {
            nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
            let (clip_ref, vae_ref) = insert_flux_clip_vae(&mut nodes, clip_vae);
            let steps = if unet.to_ascii_lowercase().contains("schnell") { 4 } else { 20 };
            return finish_flux_std_workflow(
                caps,
                nodes,
                FluxStdInputs {
                    prompt,
                    width,
                    height,
                    denoise: den,
                    seed: s,
                    steps,
                    clip_ref,
                    vae_ref,
                    model_ref: json!(["4", 0]),
                    turbo_lora: turbo_lora.as_deref(),
                    redux: redux.as_ref(),
                    uploaded_init,
                    uploaded_mask,
                    uploaded_ref,
                },
            );
        }
        ComfyModelPlan::FluxKreaUnet { unet, is_gguf, clip_vae, turbo_lora, redux } => {
            if *is_gguf {
                nodes.insert("4".into(), json!({"class_type":"UnetLoaderGGUF","inputs":{"unet_name":unet}}));
            } else {
                nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
            }
            let (clip_ref, vae_ref) = insert_flux_clip_vae(&mut nodes, clip_vae);
            return finish_flux_std_workflow(
                caps,
                nodes,
                FluxStdInputs {
                    prompt,
                    width,
                    height,
                    denoise: den,
                    seed: s,
                    steps: 20,
                    clip_ref,
                    vae_ref,
                    model_ref: json!(["4", 0]),
                    turbo_lora: turbo_lora.as_deref(),
                    redux: redux.as_ref(),
                    uploaded_init,
                    uploaded_mask,
                    uploaded_ref,
                },
            );
        }
        ComfyModelPlan::QwenImageEdit { unet, is_gguf, clip_qwen, vae, lightning_lora } => {
            // QwenImage overflows to NaN/black under ComfyUI `--use-sage-attention` / `--fast fp16_accumulation`;
            // override both per-model with PyTorch SDPA + fp32 accumulation when KJNodes / TorchSettings is installed.
            let mut base_model_ref = if *is_gguf {
                if caps.has_gguf_kj {
                    nodes.insert(
                        "4".into(),
                        json!({
                            "class_type":"GGUFLoaderKJ",
                            "inputs":{
                                "model_name":unet,
                                "extra_model_name":"none",
                                "dequant_dtype":"default",
                                "patch_dtype":"default",
                                "patch_on_device":false,
                                "enable_fp16_accumulation":false,
                                "attention_override":"sdpa"
                            }
                        }),
                    );
                } else {
                    nodes.insert("4".into(), json!({"class_type":"UnetLoaderGGUF","inputs":{"unet_name":unet}}));
                }
                json!(["4", 0])
            } else {
                nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
                if caps.has_torch_settings {
                    nodes.insert("41".into(), json!({"class_type":"ModelPatchTorchSettings","inputs":{"model":["4",0],"enable_fp16_accumulation":false}}));
                    json!(["41", 0])
                } else {
                    json!(["4", 0])
                }
            };
            let (mut model_ref, steps, cfg) = if let Some(lora) = lightning_lora.as_deref() {
                nodes.insert("21".into(), json!({"class_type":"LoraLoaderModelOnly","inputs":{"model":base_model_ref,"lora_name":lora,"strength_model":1.0}}));
                base_model_ref = json!(["21", 0]);
                (base_model_ref, 4usize, 1.0f64)
            } else {
                (base_model_ref, 20usize, 2.5f64)
            };
            if caps.has_auraflow {
                nodes.insert("18".into(), json!({"class_type":"ModelSamplingAuraFlow","inputs":{"model":model_ref,"shift":3.1}}));
                model_ref = json!(["18", 0]);
            }
            nodes.insert("29".into(), json!({"class_type":"VAELoader","inputs":{"vae_name":vae}}));
            nodes.insert("30".into(), json!({"class_type":"CLIPLoader","inputs":{"clip_name":clip_qwen,"type":"qwen_image","device":"cpu"}}));
            let vae_ref = json!(["29", 0]);
            let clip_ref = json!(["30", 0]);

            if let Some(init_name) = uploaded_init {
                nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
            }
            if let Some(ref_name) = uploaded_ref {
                nodes.insert("22".into(), json!({"class_type":"LoadImage","inputs":{"image":ref_name}}));
            }
            let (img1, img2) = match (uploaded_init.is_some(), uploaded_ref.is_some()) {
                (true, true) => (Some(json!(["10", 0])), Some(json!(["22", 0]))),
                (true, false) => (Some(json!(["10", 0])), None),
                (false, true) => (Some(json!(["22", 0])), None),
                (false, false) => (None, None),
            };
            if caps.has_qwen_edit_plus {
                let make_encode = |text: &str| {
                    let mut m = serde_json::Map::new();
                    m.insert("clip".into(), clip_ref.clone());
                    m.insert("prompt".into(), json!(text));
                    m.insert("vae".into(), vae_ref.clone());
                    if let Some(ref i1) = img1 {
                        m.insert("image1".into(), i1.clone());
                    }
                    if let Some(ref i2) = img2 {
                        m.insert("image2".into(), i2.clone());
                    }
                    json!({"class_type":"TextEncodeQwenImageEditPlus","inputs":m})
                };
                nodes.insert("6".into(), make_encode(prompt));
                nodes.insert("7".into(), make_encode(""));
            } else if caps.has_qwen_edit {
                let make_encode = |text: &str| {
                    let mut m = serde_json::Map::new();
                    m.insert("clip".into(), clip_ref.clone());
                    m.insert("prompt".into(), json!(text));
                    m.insert("vae".into(), vae_ref.clone());
                    if let Some(ref i1) = img1 {
                        m.insert("image".into(), i1.clone());
                    }
                    json!({"class_type":"TextEncodeQwenImageEdit","inputs":m})
                };
                nodes.insert("6".into(), make_encode(prompt));
                nodes.insert("7".into(), make_encode(""));
            } else {
                nodes.insert("6".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":prompt,"clip":clip_ref}}));
                nodes.insert("7".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":"","clip":clip_ref}}));
            }

            let (latent_ref, eff_denoise) = if uploaded_init.is_some() && uploaded_mask.is_some() {
                insert_latent_or_init(
                    &mut nodes,
                    caps,
                    &vae_ref,
                    &LatentSetup { width, height, denoise: den.max(0.85), uploaded_init, uploaded_mask, use_flux2_latent: false },
                )
            } else {
                let empty_cls = if caps.has_sd3_latent { "EmptySD3LatentImage" } else { "EmptyLatentImage" };
                nodes.insert("5".into(), json!({"class_type":empty_cls,"inputs":{"width":width,"height":height,"batch_size":1}}));
                (json!(["5", 0]), 1.0)
            };

            nodes.insert(
                "3".into(),
                json!({
                    "class_type":"KSampler",
                    "inputs":{
                        "seed":s,"steps":steps,"cfg":cfg,"sampler_name":"euler","scheduler":"simple","denoise":eff_denoise,
                        "model":model_ref,"positive":["6",0],"negative":["7",0],"latent_image":latent_ref
                    }
                }),
            );
            nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":vae_ref}}));
            nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
        }
        ComfyModelPlan::Flux2Klein { unet, is_gguf, clip_qwen3, vae } => {
            if *is_gguf {
                nodes.insert("4".into(), json!({"class_type":"UnetLoaderGGUF","inputs":{"unet_name":unet}}));
            } else {
                nodes.insert("4".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
            }
            nodes.insert("14".into(), json!({"class_type":"CLIPLoader","inputs":{"clip_name":clip_qwen3,"type":"flux2","device":"cpu"}}));
            nodes.insert("15".into(), json!({"class_type":"VAELoader","inputs":{"vae_name":vae}}));
            let clip_ref = json!(["14", 0]);
            let vae_ref = json!(["15", 0]);
            nodes.insert("6".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":prompt,"clip":clip_ref}}));
            let mut cond_ref = json!(["6", 0]);
            if let Some(init_name) = uploaded_init
                && uploaded_mask.is_none()
                && caps.has_ref_latent
            {
                nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
                nodes.insert("11".into(), json!({"class_type":"VAEEncode","inputs":{"pixels":["10",0],"vae":vae_ref}}));
                nodes.insert("19".into(), json!({"class_type":"ReferenceLatent","inputs":{"conditioning":cond_ref,"latent":["11",0]}}));
                cond_ref = json!(["19", 0]);
            }
            if let Some(ref_name) = uploaded_ref
                && caps.has_ref_latent
            {
                nodes.insert("22".into(), json!({"class_type":"LoadImage","inputs":{"image":ref_name}}));
                nodes.insert("23".into(), json!({"class_type":"VAEEncode","inputs":{"pixels":["22",0],"vae":vae_ref}}));
                nodes.insert("24".into(), json!({"class_type":"ReferenceLatent","inputs":{"conditioning":cond_ref,"latent":["23",0]}}));
                cond_ref = json!(["24", 0]);
            }

            if (uploaded_init.is_none() || (uploaded_mask.is_none() && caps.has_ref_latent)) && caps.has_flux2_scheduler && caps.has_sampler_custom_adv {
                let empty_cls = if caps.has_flux2_latent {
                    "EmptyFlux2LatentImage"
                } else if caps.has_sd3_latent {
                    "EmptySD3LatentImage"
                } else {
                    "EmptyLatentImage"
                };
                nodes.insert("5".into(), json!({"class_type":empty_cls,"inputs":{"width":width,"height":height,"batch_size":1}}));
                nodes.insert("31".into(), json!({"class_type":"RandomNoise","inputs":{"noise_seed":s}}));
                nodes.insert("32".into(), json!({"class_type":"KSamplerSelect","inputs":{"sampler_name":"euler"}}));
                nodes.insert("33".into(), json!({"class_type":"Flux2Scheduler","inputs":{"steps":4,"width":width,"height":height}}));
                nodes.insert("34".into(), json!({"class_type":"BasicGuider","inputs":{"model":["4",0],"conditioning":cond_ref}}));
                nodes.insert(
                    "3".into(),
                    json!({
                        "class_type":"SamplerCustomAdvanced",
                        "inputs":{
                            "noise":["31",0],"guider":["34",0],"sampler":["32",0],"sigmas":["33",0],"latent_image":["5",0]
                        }
                    }),
                );
            } else {
                let (latent_ref, eff_denoise) = insert_latent_or_init(
                    &mut nodes,
                    caps,
                    &vae_ref,
                    &LatentSetup { width, height, denoise: den, uploaded_init, uploaded_mask, use_flux2_latent: true },
                );
                let neg_ref = insert_flux_neg(&mut nodes, caps, &clip_ref);
                nodes.insert(
                    "3".into(),
                    json!({
                        "class_type":"KSampler",
                        "inputs":{
                            "seed":s,"steps":4,"cfg":1.0,"sampler_name":"euler","scheduler":"simple","denoise":eff_denoise,
                            "model":["4",0],"positive":cond_ref,"negative":neg_ref,"latent_image":latent_ref
                        }
                    }),
                );
            }
            nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":vae_ref}}));
            nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
        }
        ComfyModelPlan::ZImageTurbo { unet, clip_qwen, vae } => {
            nodes.insert("28".into(), json!({"class_type":"UNETLoader","inputs":{"unet_name":unet,"weight_dtype":"default"}}));
            nodes.insert("29".into(), json!({"class_type":"VAELoader","inputs":{"vae_name":vae}}));
            nodes.insert("30".into(), json!({"class_type":"CLIPLoader","inputs":{"clip_name":clip_qwen,"type":"lumina2","device":"default"}}));
            let model_ref = if caps.has_auraflow {
                nodes.insert("11".into(), json!({"class_type":"ModelSamplingAuraFlow","inputs":{"model":["28",0],"shift":3.0}}));
                json!(["11", 0])
            } else {
                json!(["28", 0])
            };
            nodes.insert("27".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":prompt,"clip":["30",0]}}));
            let neg_ref = if caps.has_zero_out {
                nodes.insert("33".into(), json!({"class_type":"ConditioningZeroOut","inputs":{"conditioning":["27",0]}}));
                json!(["33", 0])
            } else {
                nodes.insert("33".into(), json!({"class_type":"CLIPTextEncode","inputs":{"text":"","clip":["30",0]}}));
                json!(["33", 0])
            };
            let (latent_ref, eff_denoise) = if let Some(init_name) = uploaded_init {
                nodes.insert("10".into(), json!({"class_type":"LoadImage","inputs":{"image":init_name}}));
                nodes.insert("13".into(), json!({"class_type":"VAEEncode","inputs":{"pixels":["10",0],"vae":["29",0]}}));
                if let Some(mask_name) = uploaded_mask {
                    nodes.insert("12".into(), json!({"class_type":"LoadImageMask","inputs":{"image":mask_name,"channel":"red"}}));
                    nodes.insert("14".into(), json!({"class_type":"SetLatentNoiseMask","inputs":{"samples":["13",0],"mask":["12",0]}}));
                    (json!(["14", 0]), den)
                } else {
                    (json!(["13", 0]), den)
                }
            } else {
                let empty_cls = if caps.has_sd3_latent { "EmptySD3LatentImage" } else { "EmptyLatentImage" };
                nodes.insert("13".into(), json!({"class_type":empty_cls,"inputs":{"width":width,"height":height,"batch_size":1}}));
                (json!(["13", 0]), 1.0)
            };
            nodes.insert(
                "3".into(),
                json!({
                    "class_type":"KSampler",
                    "inputs":{
                        "seed":s,"steps":8,"cfg":1.0,"sampler_name":"res_multistep","scheduler":"simple","denoise":eff_denoise,
                        "model":model_ref,"positive":["27",0],"negative":neg_ref,"latent_image":latent_ref
                    }
                }),
            );
            nodes.insert("8".into(), json!({"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":["29",0]}}));
            nodes.insert("9".into(), json!({"class_type":"SaveImage","inputs":{"filename_prefix":"photocraft","images":["8",0]}}));
        }
        ComfyModelPlan::StandardCheckpoint { ckpt } => {
            if let Some(init_name) = uploaded_init {
                let mut wf = comfyui_img2img_workflow(ckpt, init_name, prompt, negative_prompt, denoise, seed);
                if let (Some(mask_name), Some(map)) = (uploaded_mask, wf.get_mut("prompt").and_then(Value::as_object_mut)) {
                    map.insert("12".into(), json!({"class_type":"LoadImageMask","inputs":{"image":mask_name,"channel":"red"}}));
                    map.insert("13".into(), json!({"class_type":"SetLatentNoiseMask","inputs":{"samples":["11",0],"mask":["12",0]}}));
                    if let Some(k) = map.get_mut("3").and_then(|v| v.get_mut("inputs")).and_then(Value::as_object_mut) {
                        k.insert("latent_image".into(), json!(["13", 0]));
                    }
                }
                return wf;
            }
            return comfyui_txt2img_workflow(ckpt, prompt, negative_prompt, width, height, seed);
        }
    }

    json!({
        "client_id": "photocraft",
        "prompt": nodes
    })
}

pub fn comfyui_txt2img_workflow(ckpt_name: &str, prompt: &str, negative_prompt: &str, width: usize, height: usize, seed: u64) -> Value {
    let s = seed % 2_147_483_647;
    json!({
        "client_id": "photocraft",
        "prompt": {
            "3": {
                "class_type": "KSampler",
                "inputs": {
                    "seed": s,
                    "steps": 20,
                    "cfg": 6.5,
                    "sampler_name": "euler",
                    "scheduler": "normal",
                    "denoise": 1.0,
                    "model": ["4", 0],
                    "positive": ["6", 0],
                    "negative": ["7", 0],
                    "latent_image": ["5", 0]
                }
            },
            "4": {
                "class_type": "CheckpointLoaderSimple",
                "inputs": {
                    "ckpt_name": ckpt_name
                }
            },
            "5": {
                "class_type": "EmptyLatentImage",
                "inputs": {
                    "width": width,
                    "height": height,
                    "batch_size": 1
                }
            },
            "6": {
                "class_type": "CLIPTextEncode",
                "inputs": {
                    "text": prompt,
                    "clip": ["4", 1]
                }
            },
            "7": {
                "class_type": "CLIPTextEncode",
                "inputs": {
                    "text": negative_prompt,
                    "clip": ["4", 1]
                }
            },
            "8": {
                "class_type": "VAEDecode",
                "inputs": {
                    "samples": ["3", 0],
                    "vae": ["4", 2]
                }
            },
            "9": {
                "class_type": "SaveImage",
                "inputs": {
                    "filename_prefix": "photocraft",
                    "images": ["8", 0]
                }
            }
        }
    })
}

pub fn comfyui_img2img_workflow(ckpt_name: &str, uploaded_image_name: &str, prompt: &str, negative_prompt: &str, denoise: f32, seed: u64) -> Value {
    let s = seed % 2_147_483_647;
    json!({
        "client_id": "photocraft",
        "prompt": {
            "3": {
                "class_type": "KSampler",
                "inputs": {
                    "seed": s,
                    "steps": 20,
                    "cfg": 6.5,
                    "sampler_name": "euler",
                    "scheduler": "normal",
                    "denoise": f64::from(denoise.clamp(0.15, 0.98)),
                    "model": ["4", 0],
                    "positive": ["6", 0],
                    "negative": ["7", 0],
                    "latent_image": ["11", 0]
                }
            },
            "4": {
                "class_type": "CheckpointLoaderSimple",
                "inputs": {
                    "ckpt_name": ckpt_name
                }
            },
            "10": {
                "class_type": "LoadImage",
                "inputs": {
                    "image": uploaded_image_name
                }
            },
            "11": {
                "class_type": "VAEEncode",
                "inputs": {
                    "pixels": ["10", 0],
                    "vae": ["4", 2]
                }
            },
            "6": {
                "class_type": "CLIPTextEncode",
                "inputs": {
                    "text": prompt,
                    "clip": ["4", 1]
                }
            },
            "7": {
                "class_type": "CLIPTextEncode",
                "inputs": {
                    "text": negative_prompt,
                    "clip": ["4", 1]
                }
            },
            "8": {
                "class_type": "VAEDecode",
                "inputs": {
                    "samples": ["3", 0],
                    "vae": ["4", 2]
                }
            },
            "9": {
                "class_type": "SaveImage",
                "inputs": {
                    "filename_prefix": "photocraft",
                    "images": ["8", 0]
                }
            }
        }
    })
}

/// Extracts the actual node failure detail from a ComfyUI `/history/{id}` entry.
pub fn extract_comfy_history_error(history_entry: &Value) -> Option<String> {
    let msgs = history_entry.pointer("/status/messages")?.as_array()?;
    for msg in msgs {
        let Some(pair) = msg.as_array() else { continue };
        if pair.first().and_then(Value::as_str) == Some("execution_error")
            && let Some(info) = pair.get(1)
        {
            let node = info.get("node_type").and_then(Value::as_str).unwrap_or("ComfyUI");
            let exc = info
                .get("exception_message")
                .and_then(Value::as_str)
                .unwrap_or("execution failed")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let mut clipped = exc;
            if clipped.chars().count() > 180 {
                clipped = clipped.chars().take(180).collect::<String>() + "…";
            }
            return Some(format!("[{node}] {clipped}"));
        }
    }
    None
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComfyImageRef {
    pub filename: String,
    pub subfolder: String,
    pub kind: String,
}

pub fn extract_comfy_output_image(history_entry: &Value) -> Option<ComfyImageRef> {
    let outputs = history_entry.get("outputs")?.as_object()?;
    for node_out in outputs.values() {
        if let Some(images) = node_out.get("images").and_then(Value::as_array) {
            for item in images {
                if let Some(filename) = item.get("filename").and_then(Value::as_str)
                    && !filename.is_empty()
                {
                    let subfolder = item.get("subfolder").and_then(Value::as_str).unwrap_or("").to_string();
                    let kind = item.get("type").and_then(Value::as_str).unwrap_or("output").to_string();
                    return Some(ComfyImageRef { filename: filename.to_string(), subfolder, kind });
                }
            }
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn read_json_body(resp: &mut ureq::http::Response<ureq::Body>, limit: u64) -> std::result::Result<Value, String> {
    let mut raw = Vec::new();
    resp.body_mut().with_config().limit(limit).reader().read_to_end(&mut raw).map_err(|e| format!("interrupted reading local server response: {e}"))?;
    serde_json::from_slice(&raw).map_err(|e| format!("invalid JSON from local server: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn short_probe_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_millis(600)))
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into()
}

#[cfg(not(target_arch = "wasm32"))]
fn gen_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_millis(900)))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into()
}

#[cfg(not(target_arch = "wasm32"))]
fn probe_sd_webui(agent: &ureq::Agent, base: &str) -> Option<Option<String>> {
    if let Ok(mut resp) = agent.get(&format!("{base}/sdapi/v1/options")).call()
        && resp.status().as_u16() == 200
        && let Ok(val) = read_json_body(&mut resp, 512 << 10)
        && val.is_object()
    {
        let model = val.get("sd_model_checkpoint").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(ToString::to_string);
        return Some(model);
    }
    if let Ok(mut resp) = agent.get(&format!("{base}/sdapi/v1/sd-models")).call()
        && resp.status().as_u16() == 200
        && let Ok(Value::Array(arr)) = read_json_body(&mut resp, 1 << 20)
    {
        let first = arr.first().and_then(|v| v.get("title").or_else(|| v.get("model_name"))).and_then(Value::as_str).map(ToString::to_string);
        return Some(first);
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_object_info(agent: &ureq::Agent, base: &str, node: &str) -> Option<Value> {
    let mut r = agent.get(&format!("{base}/object_info/{node}")).call().ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    let val = read_json_body(&mut r, 2 << 20).ok()?;
    val.get(node).is_some().then_some(val)
}

#[cfg(not(target_arch = "wasm32"))]
fn probe_comfy_caps(agent: &ureq::Agent, base: &str, full: bool) -> Option<ComfyCaps> {
    let mut resp = agent.get(&format!("{base}/system_stats")).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let stats = read_json_body(&mut resp, 256 << 10).ok()?;
    if !stats.is_object() || stats.get("system").is_none() {
        return None;
    }
    let mut caps = ComfyCaps::default();
    if let Some(v) = fetch_object_info(agent, base, "CheckpointLoaderSimple") {
        caps.checkpoints = extract_node_enum_list(&v, "CheckpointLoaderSimple", "ckpt_name").into_iter().filter(|s| is_usable_image_checkpoint(s)).collect();
    }
    if let Some(v) = fetch_object_info(agent, base, "UNETLoader") {
        caps.unets = extract_node_enum_list(&v, "UNETLoader", "unet_name").into_iter().filter(|s| is_usable_image_unet(s)).collect();
    }
    if let Some(v) = fetch_object_info(agent, base, "UnetLoaderGGUF") {
        caps.unets_gguf = extract_node_enum_list(&v, "UnetLoaderGGUF", "unet_name").into_iter().filter(|s| is_usable_image_unet(s)).collect();
    }
    if full {
        if let Some(v) = fetch_object_info(agent, base, "GGUFLoaderKJ") {
            caps.has_gguf_kj = true;
            caps.unets_gguf_kj = extract_node_enum_list(&v, "GGUFLoaderKJ", "model_name").into_iter().filter(|s| is_usable_image_unet(s)).collect();
        }
        caps.has_torch_settings = fetch_object_info(agent, base, "ModelPatchTorchSettings").is_some();
        if let Some(v) = fetch_object_info(agent, base, "DualCLIPLoader") {
            caps.dual_clips = extract_node_enum_list(&v, "DualCLIPLoader", "clip_name1");
        }
        if let Some(v) = fetch_object_info(agent, base, "CLIPLoader") {
            caps.single_clips = extract_node_enum_list(&v, "CLIPLoader", "clip_name");
        }
        if let Some(v) = fetch_object_info(agent, base, "VAELoader") {
            caps.vaes = extract_node_enum_list(&v, "VAELoader", "vae_name");
        }
        if let Some(v) = fetch_object_info(agent, base, "LoraLoaderModelOnly") {
            caps.loras = extract_node_enum_list(&v, "LoraLoaderModelOnly", "lora_name");
        }
        if let Some(v) = fetch_object_info(agent, base, "StyleModelLoader") {
            caps.style_models = extract_node_enum_list(&v, "StyleModelLoader", "style_model_name");
        }
        if let Some(v) = fetch_object_info(agent, base, "CLIPVisionLoader") {
            caps.clip_visions = extract_node_enum_list(&v, "CLIPVisionLoader", "clip_name");
        }
        caps.has_flux_guidance = fetch_object_info(agent, base, "FluxGuidance").is_some();
        caps.has_inpaint_cond = fetch_object_info(agent, base, "InpaintModelConditioning").is_some();
        caps.has_diff_diff = fetch_object_info(agent, base, "DifferentialDiffusion").is_some();
        caps.has_ref_latent = fetch_object_info(agent, base, "ReferenceLatent").is_some();
        caps.has_kontext_scale = fetch_object_info(agent, base, "FluxKontextImageScale").is_some();
        caps.has_auraflow = fetch_object_info(agent, base, "ModelSamplingAuraFlow").is_some();
        caps.has_sd3_latent = fetch_object_info(agent, base, "EmptySD3LatentImage").is_some();
        caps.has_zero_out = fetch_object_info(agent, base, "ConditioningZeroOut").is_some();
        caps.has_qwen_edit_plus = fetch_object_info(agent, base, "TextEncodeQwenImageEditPlus").is_some();
        caps.has_qwen_edit = fetch_object_info(agent, base, "TextEncodeQwenImageEdit").is_some();
        caps.has_flux2_latent = fetch_object_info(agent, base, "EmptyFlux2LatentImage").is_some();
        caps.has_flux2_scheduler = fetch_object_info(agent, base, "Flux2Scheduler").is_some();
        caps.has_sampler_custom_adv = fetch_object_info(agent, base, "SamplerCustomAdvanced").is_some();
    }
    Some(caps)
}

#[cfg(not(target_arch = "wasm32"))]
fn probe_comfyui(agent: &ureq::Agent, base: &str) -> Option<Option<String>> {
    let caps = probe_comfy_caps(agent, base, false)?;
    let best = pick_matching(&caps.checkpoints, &["flux", "dev"], &[])
        .or_else(|| pick_matching(&caps.checkpoints, &["flux"], &[]))
        .or_else(|| pick_matching(&caps.unets, &["flux", "klein"], &[]))
        .or_else(|| pick_matching(&caps.unets, &["flux", "krea"], &[]))
        .or_else(|| pick_matching(&caps.unets, &["flux", "fill"], &[]))
        .or_else(|| pick_matching(&caps.unets, &["flux", "kontext"], &[]))
        .or_else(|| pick_matching(&caps.unets_gguf, &["qwen", "edit"], &[]))
        .or_else(|| pick_matching(&caps.unets, &["z_image"], &[]))
        .or_else(|| caps.checkpoints.first().cloned())
        .or_else(|| caps.unets.first().cloned())
        .or_else(|| caps.unets_gguf.first().cloned());
    Some(best)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn probe_server(preferred_model: Option<&str>) -> ProbeStatus {
    let agent = short_probe_agent();
    for (base, kind) in candidate_endpoints(preferred_model) {
        match kind {
            LocalBackend::SdWebUi => {
                if let Some(model) = probe_sd_webui(&agent, &base) {
                    return ProbeStatus { reachable: true, backend: Some(LocalBackend::SdWebUi), url: Some(base), model };
                }
            }
            LocalBackend::ComfyUi => {
                if let Some(model) = probe_comfyui(&agent, &base) {
                    return ProbeStatus { reachable: true, backend: Some(LocalBackend::ComfyUi), url: Some(base), model };
                }
            }
        }
    }
    ProbeStatus::default()
}

#[cfg(target_arch = "wasm32")]
pub fn probe_server(_preferred_model: Option<&str>) -> ProbeStatus {
    ProbeStatus::default()
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_query_component(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => c.to_string(),
            _ => {
                let mut buf = [0u8; 4];
                let bs = c.encode_utf8(&mut buf);
                bs.bytes().map(|b| format!("%{:02X}", b)).collect()
            }
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
struct GenJob<'a> {
    prompt: &'a str,
    negative_prompt: &'a str,
    width: usize,
    height: usize,
    seed: u64,
    init_png: Option<&'a [u8]>,
    mask_png: Option<&'a [u8]>,
    ref_png: Option<&'a [u8]>,
    denoising_strength: f32,
}

#[cfg(not(target_arch = "wasm32"))]
fn run_sd_webui(base: &str, job: &GenJob<'_>, ctx: &crate::jobs::JobCtx) -> std::result::Result<Vec<u8>, String> {
    if ctx.cancelled() {
        return Err("cancelled".into());
    }
    let probe = short_probe_agent();
    if probe_sd_webui(&probe, base).is_none() {
        return Err(format!("SD WebUI not reachable at {base}"));
    }

    ctx.progress(0.32, "Generating via local SD WebUI / Forge…");
    let init_b64 = job.init_png.map(talos_photoshop_paint::tile::b64_encode);
    let mask_b64 = job.mask_png.map(talos_photoshop_paint::tile::b64_encode);
    let endpoint = if init_b64.is_some() { format!("{base}/sdapi/v1/img2img") } else { format!("{base}/sdapi/v1/txt2img") };
    let payload = serde_json::to_vec(&sd_webui_payload(
        job.prompt,
        job.negative_prompt,
        job.width,
        job.height,
        job.seed,
        init_b64.as_deref(),
        mask_b64.as_deref(),
        job.denoising_strength,
    ))
    .map_err(|e| format!("can't serialize local SD WebUI request: {e}"))?;

    let agent = gen_agent();
    let mut resp = agent
        .post(&endpoint)
        .header("content-type", "application/json")
        .send(payload.as_slice())
        .map_err(|e| format!("SD WebUI request failed at {base}: {e}"))?;
    let code = resp.status().as_u16();
    let body = read_json_body(&mut resp, MAX_RESPONSE_BYTES)?;
    if code != 200 {
        let detail = body.get("detail").or_else(|| body.get("error")).and_then(Value::as_str).unwrap_or("");
        return Err(if detail.is_empty() { format!("SD WebUI HTTP {code} at {base}") } else { format!("SD WebUI HTTP {code} at {base}: {detail}") });
    }
    let b64 = body.pointer("/images/0").and_then(Value::as_str).ok_or_else(|| format!("SD WebUI at {base} returned no image"))?;
    let bytes =
        talos_photoshop_paint::tile::b64_decode(b64).filter(|b| !b.is_empty()).ok_or_else(|| format!("SD WebUI at {base} returned invalid base64 image"))?;
    Ok(bytes)
}

#[cfg(not(target_arch = "wasm32"))]
fn upload_comfy_png(agent: &ureq::Agent, base: &str, png_bytes: &[u8], file_name: &str) -> std::result::Result<String, String> {
    let boundary = "----PhotoCraftLocalBoundary9F7A";
    let mut body = Vec::with_capacity(png_bytes.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"overwrite\"\r\n\r\ntrue\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{file_name}\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(png_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut resp = agent
        .post(&format!("{base}/upload/image"))
        .header("content-type", &format!("multipart/form-data; boundary={boundary}"))
        .send(body.as_slice())
        .map_err(|e| format!("ComfyUI upload failed at {base}: {e}"))?;
    if resp.status().as_u16() != 200 {
        return Err(format!("ComfyUI /upload/image HTTP {}", resp.status().as_u16()));
    }
    let json_val = read_json_body(&mut resp, 64 << 10)?;
    json_val
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| "ComfyUI /upload/image returned no filename".to_string())
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
enum LocalAttemptError {
    NotReachable(String),
    Execution(String),
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ComfyQueueState {
    Running,
    Pending,
    Absent,
    Unknown,
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_comfy_queue_state(queue_json: &Value, prompt_id: &str) -> ComfyQueueState {
    let contains_id = |key: &str| {
        queue_json.get(key).and_then(Value::as_array).is_some_and(|items| items.iter().any(|item| item.get(1).and_then(Value::as_str) == Some(prompt_id)))
    };
    if contains_id("queue_running") {
        ComfyQueueState::Running
    } else if contains_id("queue_pending") {
        ComfyQueueState::Pending
    } else if queue_json.is_object() {
        ComfyQueueState::Absent
    } else {
        ComfyQueueState::Unknown
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn query_comfy_queue_state(agent: &ureq::Agent, base: &str, prompt_id: &str) -> ComfyQueueState {
    let Ok(mut resp) = agent.get(&format!("{base}/queue")).call() else {
        return ComfyQueueState::Unknown;
    };
    if resp.status().as_u16() != 200 {
        return ComfyQueueState::Unknown;
    }
    let Ok(json) = read_json_body(&mut resp, 512 << 10) else {
        return ComfyQueueState::Unknown;
    };
    parse_comfy_queue_state(&json, prompt_id)
}

#[cfg(not(target_arch = "wasm32"))]
fn cancel_comfy_prompt(base: &str, prompt_id: &str) {
    let agent = short_probe_agent();
    match query_comfy_queue_state(&agent, base, prompt_id) {
        ComfyQueueState::Pending => {
            if let Ok(body) = serde_json::to_vec(&json!({ "delete": [prompt_id] })) {
                let _ = agent.post(&format!("{base}/queue")).header("content-type", "application/json").send(body.as_slice());
            }
        }
        ComfyQueueState::Running => {
            let _ = agent.post(&format!("{base}/interrupt")).header("content-type", "application/json").send(&b"{}"[..]);
        }
        ComfyQueueState::Absent => {}
        ComfyQueueState::Unknown => {
            if let Ok(body) = serde_json::to_vec(&json!({ "delete": [prompt_id] })) {
                let _ = agent.post(&format!("{base}/queue")).header("content-type", "application/json").send(body.as_slice());
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_comfyui(base: &str, job: &GenJob<'_>, preferred_model: Option<&str>, ctx: &crate::jobs::JobCtx) -> std::result::Result<Vec<u8>, LocalAttemptError> {
    if ctx.cancelled() {
        return Err(LocalAttemptError::Execution("cancelled".into()));
    }
    let probe = short_probe_agent();
    let Some(caps) = probe_comfy_caps(&probe, base, true) else {
        return Err(LocalAttemptError::NotReachable(format!("ComfyUI not reachable at {base}")));
    };
    let Some(plan) = select_comfy_plan(&caps, preferred_model, job.init_png.is_some(), job.mask_png.is_some(), job.ref_png.is_some()) else {
        return Err(LocalAttemptError::Execution(missing_comfy_model_hint(base, preferred_model)));
    };

    let model_name = plan.model_name().to_string();
    ctx.progress(0.28, &format!("Queuing ComfyUI ({model_name})…"));
    let agent = gen_agent();

    let uploaded_init = match job.init_png {
        Some(init_bytes) => Some(upload_comfy_png(&agent, base, init_bytes, "talos_photoshop_init.png").map_err(LocalAttemptError::Execution)?),
        None => None,
    };
    let uploaded_mask = match job.mask_png {
        Some(mask_bytes) => Some(upload_comfy_png(&agent, base, mask_bytes, "talos_photoshop_mask.png").map_err(LocalAttemptError::Execution)?),
        None => None,
    };
    let uploaded_ref = match job.ref_png {
        Some(ref_bytes) => Some(upload_comfy_png(&agent, base, ref_bytes, "talos_photoshop_ref.png").map_err(LocalAttemptError::Execution)?),
        None => None,
    };
    let workflow = build_comfy_workflow(
        &plan,
        &caps,
        job.prompt,
        job.negative_prompt,
        job.width,
        job.height,
        job.denoising_strength,
        job.seed,
        uploaded_init.as_deref(),
        uploaded_mask.as_deref(),
        uploaded_ref.as_deref(),
    );
    let payload = serde_json::to_vec(&workflow).map_err(|e| LocalAttemptError::Execution(format!("can't serialize ComfyUI workflow: {e}")))?;

    let mut q_resp = agent
        .post(&format!("{base}/prompt"))
        .header("content-type", "application/json")
        .send(payload.as_slice())
        .map_err(|e| LocalAttemptError::Execution(format!("ComfyUI /prompt request failed at {base}: {e}")))?;
    let q_code = q_resp.status().as_u16();
    let q_json = read_json_body(&mut q_resp, 256 << 10).map_err(LocalAttemptError::Execution)?;
    if q_code != 200 {
        let msg = q_json.pointer("/error/message").and_then(Value::as_str).unwrap_or("rejected workflow");
        return Err(LocalAttemptError::Execution(format!("ComfyUI HTTP {q_code} at {base}: {msg}")));
    }
    let prompt_id = q_json
        .get("prompt_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .ok_or_else(|| LocalAttemptError::Execution("ComfyUI did not return a valid prompt_id".to_string()))?;

    let started_at = std::time::Instant::now();
    const DEFAULT_POLL_DEADLINE_SECS: u64 = 480;
    const ACTIVE_QUEUE_DEADLINE_SECS: u64 = 900;
    let mut queue_state = ComfyQueueState::Unknown;
    let mut poll_idx: usize = 0;

    let found = loop {
        if ctx.cancelled() {
            cancel_comfy_prompt(base, prompt_id);
            return Err(LocalAttemptError::Execution("cancelled".into()));
        }
        std::thread::sleep(Duration::from_millis(250));
        if ctx.cancelled() {
            cancel_comfy_prompt(base, prompt_id);
            return Err(LocalAttemptError::Execution("cancelled".into()));
        }
        if let Ok(mut h_resp) = agent.get(&format!("{base}/history/{prompt_id}")).call()
            && h_resp.status().as_u16() == 200
            && let Ok(h_json) = read_json_body(&mut h_resp, 2 << 20)
            && let Some(entry) = h_json.get(prompt_id)
        {
            if entry.pointer("/status/status_str").and_then(Value::as_str) == Some("error") {
                let detail = extract_comfy_history_error(entry).unwrap_or_else(|| "node execution failed".into());
                return Err(LocalAttemptError::Execution(format!("ComfyUI ({model_name}) lỗi tại {base}: {detail}")));
            }
            if let Some(img) = extract_comfy_output_image(entry) {
                break img;
            }
        }
        if poll_idx.is_multiple_of(12) {
            queue_state = query_comfy_queue_state(&probe, base, prompt_id);
        }
        let elapsed_secs = started_at.elapsed().as_secs();
        let max_wait_secs = match queue_state {
            ComfyQueueState::Running | ComfyQueueState::Pending => ACTIVE_QUEUE_DEADLINE_SECS,
            ComfyQueueState::Absent | ComfyQueueState::Unknown => DEFAULT_POLL_DEADLINE_SECS,
        };
        if elapsed_secs >= max_wait_secs {
            cancel_comfy_prompt(base, prompt_id);
            return Err(LocalAttemptError::Execution(format!("ComfyUI timed out waiting for output at {base} after {elapsed_secs}s")));
        }
        let frac = (0.35 + (poll_idx as f32 / 240.0) * 0.50).min(0.85);
        let status_label = match queue_state {
            ComfyQueueState::Pending => format!("Waiting in ComfyUI queue ({model_name})…"),
            _ => format!("Generating via {model_name} (ComfyUI)…"),
        };
        ctx.progress(frac, &status_label);
        poll_idx = poll_idx.saturating_add(1);
    };
    ctx.progress(0.84, "Reading generated image from local ComfyUI…");
    let view_url = format!(
        "{base}/view?filename={}&subfolder={}&type={}",
        encode_query_component(&found.filename),
        encode_query_component(&found.subfolder),
        encode_query_component(&found.kind),
    );
    let mut img_resp = agent.get(&view_url).call().map_err(|e| LocalAttemptError::Execution(format!("failed reading ComfyUI image at {base}: {e}")))?;
    if img_resp.status().as_u16() != 200 {
        return Err(LocalAttemptError::Execution(format!("ComfyUI /view HTTP {}", img_resp.status().as_u16())));
    }
    let mut out = Vec::new();
    img_resp
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .reader()
        .read_to_end(&mut out)
        .map_err(|e| LocalAttemptError::Execution(format!("interrupted reading ComfyUI image: {e}")))?;
    if out.len() < 32 {
        return Err(LocalAttemptError::Execution("ComfyUI returned an empty image".into()));
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub fn generate_image(
    prompt: &str,
    negative_prompt: &str,
    seed: u64,
    width: usize,
    height: usize,
    init_png: Option<&[u8]>,
    mask_png: Option<&[u8]>,
    denoising_strength: f32,
    ref_png: Option<&[u8]>,
    preferred_model: Option<&str>,
    ctx: &crate::jobs::JobCtx,
) -> std::result::Result<(Vec<u8>, LocalBackend), String> {
    if ctx.cancelled() {
        return Err("cancelled".into());
    }
    let w = ((width / 64) * 64).clamp(512, 1024);
    let h = ((height / 64) * 64).clamp(512, 1024);
    let mut offline_errors: Vec<String> = Vec::new();
    let mut exec_errors: Vec<String> = Vec::new();

    let job = GenJob { prompt, negative_prompt, width: w, height: h, seed, init_png, mask_png, ref_png, denoising_strength };

    for (base, backend) in candidate_endpoints(preferred_model) {
        if ctx.cancelled() {
            return Err("cancelled".into());
        }
        let res = match backend {
            LocalBackend::SdWebUi => run_sd_webui(&base, &job, ctx)
                .map_err(|e| if e.contains("not reachable") { LocalAttemptError::NotReachable(e) } else { LocalAttemptError::Execution(e) }),
            LocalBackend::ComfyUi => run_comfyui(&base, &job, preferred_model, ctx),
        };
        match res {
            Ok(bytes) => return Ok((bytes, backend)),
            Err(LocalAttemptError::NotReachable(e)) => {
                if ctx.cancelled() {
                    return Err("cancelled".into());
                }
                offline_errors.push(e);
            }
            Err(LocalAttemptError::Execution(e)) => {
                if ctx.cancelled() {
                    return Err("cancelled".into());
                }
                exec_errors.push(e);
            }
        }
    }

    if !exec_errors.is_empty() {
        return Err(exec_errors.join("; "));
    }
    let detail = if offline_errors.is_empty() { "No local server checked".to_string() } else { offline_errors.join("; ") };
    Err(format!(
        "Không tìm thấy ComfyUI (127.0.0.1:8188) hoặc SD WebUI (127.0.0.1:7860) đang chạy trên máy ({detail}). Hãy bật ComfyUI / SD WebUI hoặc chọn Offline Local."
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn status_json(probe: bool) -> Value {
    let custom = configured_url();
    let readiness = crate::lama::readiness();
    let mut obj = json!({
        "localOnly": true,
        "onnxReady": readiness.ready(),
        "onnxProblem": readiness.problem(),
        "configuredUrl": custom.as_ref().map(|(u, _)| u.as_str()),
        "urlSource": custom.as_ref().map(|(_, s)| s.name()),
        "defaultSdWebUi": DEFAULT_SD_WEBUI_URL,
        "defaultComfyUi": DEFAULT_COMFYUI_URL,
    });
    if probe {
        let p = probe_server(None);
        if let Some(m) = obj.as_object_mut() {
            m.insert("reachable".into(), json!(p.reachable));
            m.insert("backend".into(), json!(p.backend.map(LocalBackend::as_str)));
            m.insert("activeUrl".into(), json!(p.url));
            m.insert("model".into(), json!(p.model));
        }
    }
    obj
}

#[cfg(not(target_arch = "wasm32"))]
fn local_status(_s: &mut Session, p: &Value) -> Result<Value> {
    let probe = match p.get("probe") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(EngineError::BadParams { cmd: "ai.local.status".into(), msg: "`probe` must be a boolean".into() });
        }
    };
    Ok(status_json(probe))
}

#[cfg(not(target_arch = "wasm32"))]
fn set_local_server(_s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "ai.local.setServer";
    match p.get("url") {
        Some(Value::String(u)) => set_configured_url(Some(u)).map_err(|m| EngineError::BadParams { cmd: CMD.into(), msg: m })?,
        Some(Value::Null) | None => set_configured_url(None).map_err(EngineError::Other)?,
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`url` must be a loopback HTTP URL string or null".into() });
        }
    }
    Ok(status_json(false))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "ai.local.status",
            label: "Local AI Status",
            menu: &[],
            shortcut: None,
            params: r#"{"probe":bool=false} → {"localOnly":true,"onnxReady","configuredUrl","defaultSdWebUi","defaultComfyUi","reachable"?,"backend"?,"activeUrl"?,"model"?}"#,
            enabled: |_s| Ok(()),
            journal: false,
            run: local_status,
        },
        CommandSpec {
            id: "ai.local.setServer",
            label: "Set Local AI Server URL…",
            menu: &[],
            shortcut: None,
            params: r#"{"url":string|null} → status (saves loopback http://127.0.0.1:PORT or http://localhost:PORT for SD WebUI / ComfyUI, or clears to auto-detect 7860/8188)"#,
            enabled: |_s| Ok(()),
            journal: false,
            run: set_local_server,
        },
    ]
}

#[cfg(target_arch = "wasm32")]
pub fn specs() -> Vec<CommandSpec> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png_bytes() -> Vec<u8> {
        let img = talos_photoshop_codecs::Image::from_u8(8, 8, talos_photoshop_codecs::ChannelLayout::Rgb, vec![200u8; 8 * 8 * 3]).unwrap();
        talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &Default::default()).unwrap()
    }

    #[test]
    fn local_url_validation_allows_loopback_only_and_rejects_external_hosts() {
        assert_eq!(valid_local_url(" http://127.0.0.1:7860/ ").unwrap(), "http://127.0.0.1:7860");
        assert_eq!(valid_local_url("HTTP://localhost:8188").unwrap(), "http://localhost:8188");
        assert_eq!(valid_local_url("http://[::1]:7860").unwrap(), "http://[::1]:7860");

        assert!(valid_local_url("").is_err());
        assert!(valid_local_url("https://api.openai.com").is_err());
        assert!(valid_local_url("https://generativelanguage.googleapis.com").is_err());
        assert!(valid_local_url("http://192.168.1.25:7860").is_err());
        assert!(valid_local_url("http://user:pass@127.0.0.1:7860").is_err());
        assert!(valid_local_url("http://127.0.0.1:0").is_err());
        assert!(valid_local_url("http://127.0.0.1:7860/extra").is_err());
        assert!(valid_local_url("http://127.0.0.1:7860\r\n").is_err());
    }

    #[test]
    fn sd_webui_payload_and_comfy_workflows_build_cleanly() {
        let p = sd_webui_payload("red gift box", "watermark", 768, 512, 42, None, None, 0.75);
        assert_eq!(p["width"], 768);
        assert_eq!(p["height"], 512);
        assert_eq!(p["seed"], 42);
        assert!(p.get("init_images").is_none());

        let img_p = sd_webui_payload("watercolor", "blurry", 512, 512, 99, Some("AAAA"), Some("BBBB"), 0.6);
        assert_eq!(img_p["init_images"][0], "AAAA");
        assert_eq!(img_p["mask"], "BBBB");

        // Audio / 3D / video models must never be picked as image checkpoints.
        assert!(!is_usable_image_checkpoint(r"F5-TTS\F5TTS_v1_Base.safetensors"));
        assert!(!is_usable_image_checkpoint("ace_step_1.5_turbo_aio.safetensors"));
        assert!(!is_usable_image_checkpoint("hunyuan3d-dit-v2_fp16.safetensors"));
        assert!(is_usable_image_checkpoint("flux1-dev-fp8.safetensors"));

        let info = json!({
            "CheckpointLoaderSimple": {
                "input": { "required": { "ckpt_name": [["F5-TTS\\F5TTS_v1_Base.safetensors", "flux1-dev-fp8.safetensors", "v1-5-pruned-emaonly.safetensors"]] } }
            }
        });
        let ckpt = extract_first_comfy_checkpoint(&info).unwrap();
        assert_eq!(ckpt, "flux1-dev-fp8.safetensors");

        let caps = ComfyCaps {
            checkpoints: vec!["flux1-dev-fp8.safetensors".into(), "v1-5-pruned-emaonly.safetensors".into()],
            unets: vec![
                "FLUX.1-Fill-dev_fp8.safetensors".into(),
                "flux1-dev-kontext_fp8_scaled.safetensors".into(),
                "flux1-krea-dev_fp8_scaled.safetensors".into(),
                "flux-2-klein-9b-fp8.safetensors".into(),
                "z_image_turbo_bf16.safetensors".into(),
            ],
            unets_gguf: vec!["qwen-image-edit-2511-Q4_K_M.gguf".into()],
            unets_gguf_kj: vec!["qwen-image-edit-2511-Q4_K_M.gguf".into()],
            dual_clips: vec!["clip_l.safetensors".into(), "t5xxl_fp8_e4m3fn.safetensors".into()],
            single_clips: vec!["qwen_3_4b.safetensors".into(), "qwen_2.5_vl_7b_fp8_scaled.safetensors".into(), "qwen_3_8b_fp8mixed.safetensors".into()],
            vaes: vec!["ae.safetensors".into(), "qwen_image_vae.safetensors".into(), "flux2-vae.safetensors".into()],
            loras: vec!["flux_turbo_8steps.safetensors".into(), "Qwen-Image-Edit-2511-Lightning-4steps-V1.0-bf16.safetensors".into()],
            style_models: vec!["flux1-redux-dev.safetensors".into()],
            clip_visions: vec!["sigclip_vision_patch14_384.safetensors".into()],
            has_flux_guidance: true,
            has_inpaint_cond: true,
            has_diff_diff: true,
            has_ref_latent: true,
            has_kontext_scale: true,
            has_auraflow: true,
            has_sd3_latent: true,
            has_zero_out: true,
            has_qwen_edit_plus: true,
            has_qwen_edit: true,
            has_flux2_latent: true,
            has_flux2_scheduler: true,
            has_sampler_custom_adv: true,
            has_gguf_kj: true,
            has_torch_settings: true,
        };

        let flux_plan = select_comfy_plan(&caps, Some("flux"), false, false, false).unwrap();
        assert!(matches!(flux_plan, ComfyModelPlan::FluxCheckpoint { turbo_lora: None, redux: None, .. }));
        let flux_wf = build_comfy_workflow(&flux_plan, &caps, "red gift box", "ugly", 768, 512, 0.78, 42, None, None, None);
        assert_eq!(flux_wf.pointer("/prompt/4/inputs/ckpt_name").unwrap(), "flux1-dev-fp8.safetensors");
        assert_eq!(flux_wf.pointer("/prompt/5/class_type").unwrap(), "EmptySD3LatentImage");

        let turbo_plan = select_comfy_plan(&caps, Some("flux-turbo"), false, false, true).unwrap();
        assert!(matches!(turbo_plan, ComfyModelPlan::FluxCheckpoint { turbo_lora: Some(_), redux: Some(_), .. }));
        let turbo_wf = build_comfy_workflow(&turbo_plan, &caps, "red gift box", "ugly", 768, 512, 0.78, 42, None, None, Some("ref.png"));
        assert_eq!(turbo_wf.pointer("/prompt/21/class_type").unwrap(), "LoraLoaderModelOnly");
        assert_eq!(turbo_wf.pointer("/prompt/21/inputs/lora_name").unwrap(), "flux_turbo_8steps.safetensors");
        assert_eq!(turbo_wf.pointer("/prompt/3/inputs/steps").unwrap(), 8);
        assert_eq!(turbo_wf.pointer("/prompt/26/class_type").unwrap(), "StyleModelApply");
        assert_eq!(turbo_wf.pointer("/prompt/26/inputs/strength_type").unwrap(), "attn_bias");
        assert_eq!(turbo_wf.pointer("/prompt/25/inputs/style_model_name").unwrap(), "flux1-redux-dev.safetensors");

        let krea_plan = select_comfy_plan(&caps, Some("flux-krea"), false, false, false).unwrap();
        assert!(matches!(krea_plan, ComfyModelPlan::FluxKreaUnet { .. }));
        let krea_wf = build_comfy_workflow(&krea_plan, &caps, "editorial portrait", "ugly", 768, 512, 0.78, 42, None, None, None);
        assert_eq!(krea_wf.pointer("/prompt/4/inputs/unet_name").unwrap(), "flux1-krea-dev_fp8_scaled.safetensors");
        assert_eq!(krea_wf.pointer("/prompt/3/inputs/steps").unwrap(), 20);

        let qwen_plan = select_comfy_plan(&caps, Some("qwen-edit"), true, false, true).unwrap();
        assert!(matches!(qwen_plan, ComfyModelPlan::QwenImageEdit { is_gguf: true, lightning_lora: Some(_), .. }));
        let qwen_wf = build_comfy_workflow(&qwen_plan, &caps, "summer sale 50%", "", 768, 512, 0.78, 12, Some("init.png"), None, Some("ref.png"));
        assert_eq!(qwen_wf.pointer("/prompt/4/class_type").unwrap(), "GGUFLoaderKJ");
        assert_eq!(qwen_wf.pointer("/prompt/4/inputs/enable_fp16_accumulation").unwrap(), false);
        assert_eq!(qwen_wf.pointer("/prompt/4/inputs/attention_override").unwrap(), "sdpa");
        assert_eq!(qwen_wf.pointer("/prompt/30/inputs/type").unwrap(), "qwen_image");
        assert_eq!(qwen_wf.pointer("/prompt/30/inputs/device").unwrap(), "cpu");
        assert_eq!(qwen_wf.pointer("/prompt/6/class_type").unwrap(), "TextEncodeQwenImageEditPlus");
        assert_eq!(qwen_wf.pointer("/prompt/3/inputs/steps").unwrap(), 4);

        let mut plain_gguf_caps = caps.clone();
        plain_gguf_caps.has_gguf_kj = false;
        let qwen_wf_plain = build_comfy_workflow(&qwen_plan, &plain_gguf_caps, "summer sale 50%", "", 768, 512, 0.78, 12, None, None, None);
        assert_eq!(qwen_wf_plain.pointer("/prompt/4/class_type").unwrap(), "UnetLoaderGGUF");

        let klein_plan = select_comfy_plan(&caps, Some("flux-2-klein"), false, false, true).unwrap();
        assert!(matches!(klein_plan, ComfyModelPlan::Flux2Klein { is_gguf: false, .. }));
        let klein_wf = build_comfy_workflow(&klein_plan, &caps, "luxury watch ad", "", 768, 512, 0.78, 12, None, None, Some("ref.png"));
        assert_eq!(klein_wf.pointer("/prompt/4/inputs/unet_name").unwrap(), "flux-2-klein-9b-fp8.safetensors");
        assert_eq!(klein_wf.pointer("/prompt/14/inputs/type").unwrap(), "flux2");
        assert_eq!(klein_wf.pointer("/prompt/5/class_type").unwrap(), "EmptyFlux2LatentImage");
        assert_eq!(klein_wf.pointer("/prompt/33/class_type").unwrap(), "Flux2Scheduler");
        assert_eq!(klein_wf.pointer("/prompt/3/class_type").unwrap(), "SamplerCustomAdvanced");

        let klein_edit_wf = build_comfy_workflow(&klein_plan, &caps, "change button color to green", "", 768, 512, 0.72, 19, Some("init.png"), None, None);
        assert_eq!(klein_edit_wf.pointer("/prompt/19/class_type").unwrap(), "ReferenceLatent");
        assert_eq!(klein_edit_wf.pointer("/prompt/3/class_type").unwrap(), "SamplerCustomAdvanced");

        let fill_plan = select_comfy_plan(&caps, Some("flux"), true, true, false).unwrap();
        assert!(matches!(fill_plan, ComfyModelPlan::FluxFillUnet { .. }));
        let fill_wf = build_comfy_workflow(&fill_plan, &caps, "sport car", "ugly", 768, 512, 0.78, 12, Some("init.png"), Some("mask.png"), None);
        assert_eq!(fill_wf.pointer("/prompt/4/inputs/unet_name").unwrap(), "FLUX.1-Fill-dev_fp8.safetensors");
        assert_eq!(fill_wf.pointer("/prompt/12/class_type").unwrap(), "InpaintModelConditioning");
        assert_eq!(fill_wf.pointer("/prompt/20/inputs/ckpt_name").unwrap(), "flux1-dev-fp8.safetensors");

        let mut sep_caps = caps.clone();
        sep_caps.checkpoints.clear();
        let sep_fill = select_comfy_plan(&sep_caps, Some("flux-fill"), true, true, false).unwrap();
        let sep_wf = build_comfy_workflow(&sep_fill, &sep_caps, "sport car", "ugly", 768, 512, 0.78, 12, Some("init.png"), Some("mask.png"), None);
        assert_eq!(sep_wf.pointer("/prompt/14/inputs/device").unwrap(), "cpu");

        assert_eq!(candidate_endpoints(Some("flux"))[0].1, LocalBackend::ComfyUi);
        assert_eq!(candidate_endpoints(Some("sd-webui"))[0].1, LocalBackend::SdWebUi);

        let kontext_plan = select_comfy_plan(&caps, Some("flux-kontext"), true, false, false).unwrap();
        assert!(matches!(kontext_plan, ComfyModelPlan::FluxKontextUnet { .. }));
        let k_wf = build_comfy_workflow(&kontext_plan, &caps, "sunset glow", "ugly", 768, 512, 0.78, 12, Some("init.png"), None, None);
        assert_eq!(k_wf.pointer("/prompt/19/class_type").unwrap(), "ReferenceLatent");

        let z_plan = select_comfy_plan(&caps, Some("z-image"), false, false, false).unwrap();
        assert!(matches!(z_plan, ComfyModelPlan::ZImageTurbo { .. }));
        let z_wf = build_comfy_workflow(&z_plan, &caps, "cyberpunk", "", 768, 512, 0.78, 12, None, None, None);
        assert_eq!(z_wf.pointer("/prompt/28/inputs/unet_name").unwrap(), "z_image_turbo_bf16.safetensors");
        assert_eq!(z_wf.pointer("/prompt/3/inputs/steps").unwrap(), 8);

        let err_hist = json!({
            "status": {
                "status_str": "error",
                "messages": [["execution_error", {"node_type": "CheckpointLoaderSimple", "exception_message": "bad model\nline2"}]]
            }
        });
        assert_eq!(extract_comfy_history_error(&err_hist).unwrap(), "[CheckpointLoaderSimple] bad model line2");

        let hist = json!({
            "outputs": {
                "9": {
                    "images": [{"filename": "talos_photoshop_00001_.png", "subfolder": "", "type": "output"}]
                }
            }
        });
        let img_ref = extract_comfy_output_image(&hist).unwrap();
        assert_eq!(img_ref.filename, "talos_photoshop_00001_.png");
        assert_eq!(img_ref.kind, "output");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn mock_sd_webui_and_comfyui_servers_complete_end_to_end_on_loopback() {
        use std::io::{Read, Write};
        use std::net::{Shutdown, TcpListener, TcpStream};

        fn read_full_http_request(stream: &mut TcpStream) -> String {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = Vec::with_capacity(4096);
            let mut chunk = [0u8; 4096];
            let mut hdr_end: Option<usize> = None;
            let mut content_len: usize = 0;
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if hdr_end.is_none()
                            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let end = pos + 4;
                            hdr_end = Some(end);
                            let hdr_str = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                            content_len =
                                hdr_str.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                        }
                        if let Some(end) = hdr_end
                            && buf.len() >= end + content_len
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        }

        let png = sample_png_bytes();
        let b64 = talos_photoshop_paint::tile::b64_encode(&png);

        // 1. Mock SD WebUI server
        let sd_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let sd_addr = sd_listener.local_addr().unwrap();
        let sd_b64 = b64.clone();
        let sd_handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = sd_listener.accept().unwrap();
                let req = read_full_http_request(&mut stream);
                let body = if req.contains("GET /sdapi/v1/options") {
                    r#"{"sd_model_checkpoint":"local_sdxl.safetensors"}"#.to_string()
                } else {
                    format!(r#"{{"images":["{sd_b64}"]}}"#)
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        });

        let sd_base = format!("http://{sd_addr}");
        let ctx = crate::jobs::JobCtx::new();
        let test_job = GenJob {
            prompt: "red gift box",
            negative_prompt: "ugly",
            width: 512,
            height: 512,
            seed: 7,
            init_png: None,
            mask_png: None,
            ref_png: None,
            denoising_strength: 0.75,
        };
        let got_sd = run_sd_webui(&sd_base, &test_job, &ctx).unwrap();
        assert_eq!(got_sd, png);
        sd_handle.join().unwrap();

        // 2. Mock ComfyUI server (serves capability probes until /view returns the image)
        let comfy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let comfy_addr = comfy_listener.local_addr().unwrap();
        let comfy_png = png.clone();
        let comfy_handle = std::thread::spawn(move || {
            for _ in 0..45 {
                let (mut stream, _) = comfy_listener.accept().unwrap();
                let req = read_full_http_request(&mut stream);
                if req.starts_with("GET /system_stats") {
                    let b = r#"{"system":{"os":"windows"}}"#;
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes(),
                    );
                } else if req.starts_with("GET /object_info/CheckpointLoaderSimple") {
                    let b = r#"{"CheckpointLoaderSimple":{"input":{"required":{"ckpt_name":[["flux1-dev-fp8.safetensors"]]}}}}"#;
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes(),
                    );
                } else if req.starts_with("GET /object_info/") {
                    let b = r"{}";
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes(),
                    );
                } else if req.starts_with("POST /prompt") {
                    let b = r#"{"prompt_id":"job-local-1"}"#;
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes(),
                    );
                } else if req.starts_with("GET /history/job-local-1") {
                    let b = r#"{"job-local-1":{"outputs":{"9":{"images":[{"filename":"out.png","subfolder":"","type":"output"}]}}}}"#;
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).as_bytes(),
                    );
                } else if req.starts_with("GET /view") {
                    let _ = stream.write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", comfy_png.len()).as_bytes(),
                    );
                    let _ = stream.write_all(&comfy_png);
                    let _ = stream.flush();
                    let _ = stream.shutdown(Shutdown::Write);
                    break;
                }
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        });

        let comfy_base = format!("http://{comfy_addr}");
        let got_comfy = run_comfyui(&comfy_base, &test_job, Some("flux"), &ctx).unwrap();
        assert_eq!(got_comfy, png);
        comfy_handle.join().unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn local_ai_commands_validate_inputs_without_network() {
        let mut s = Session::new();
        let st = s.execute("ai.local.status", json!({})).unwrap();
        assert_eq!(st["localOnly"], true);
        assert!(st["onnxReady"].is_boolean());
        assert_eq!(st["defaultSdWebUi"], DEFAULT_SD_WEBUI_URL);
        assert_eq!(st["defaultComfyUi"], DEFAULT_COMFYUI_URL);

        assert!(matches!(s.execute("ai.local.status", json!({"probe": "yes"})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute("ai.local.setServer", json!({"url": 123})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute("ai.local.setServer", json!({"url": "https://api.openai.com"})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute("ai.local.setServer", json!({"url": "http://192.168.1.50:7860"})), Err(EngineError::BadParams { .. })));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn parse_comfy_queue_state_distinguishes_running_pending_and_absent() {
        let queue_json = json!({
            "queue_running": [[1, "prompt-run-1", {}]],
            "queue_pending": [[2, "prompt-wait-2", {}]]
        });
        assert_eq!(parse_comfy_queue_state(&queue_json, "prompt-run-1"), ComfyQueueState::Running);
        assert_eq!(parse_comfy_queue_state(&queue_json, "prompt-wait-2"), ComfyQueueState::Pending);
        assert_eq!(parse_comfy_queue_state(&queue_json, "prompt-other"), ComfyQueueState::Absent);
        assert_eq!(parse_comfy_queue_state(&json!("invalid"), "prompt-run-1"), ComfyQueueState::Unknown);
    }
}
