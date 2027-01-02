//! Generative Fill, Generative Expand, and variation selection commands (Photoshop 2026 AI parity).
//!
//! - `edit.generativeFill`: Inpaints the selection or canvas with high-fidelity detail based on
//!   a natural language text prompt, powered by local ComfyUI/SD WebUI backends and the built-in
//!   offline Content-Aware / Moebius inpainting engine.
//! - `edit.generativeExpand`: Extends the canvas outward and generates seamless background continuation.
//! - `edit.generative.selectVariation`: Switches between active variations of a Generative layer.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};
use talos_photoshop_color::PixelFormat;
use talos_photoshop_doc::{Document, GenerativeData, Layer, LayerContent, LayerId};
use talos_photoshop_geom::Rect;

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

pub const MAX_PROMPT_CHARS: usize = 4000;
#[cfg(not(target_arch = "wasm32"))]
const MAX_REF_FILE_BYTES: u64 = 32 << 20;
const MAX_REF_PIXELS: u64 = 64 << 20;
const THUMB_MAX_DIM: usize = 56;

/// Lightweight RGBA8 thumbnail of one stored Generative Fill variation for UI pickers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariationThumb {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone)]
struct VariationEntry {
    rect: Rect,
    data: Vec<f32>,
    thumb: Option<VariationThumb>,
}

type VariationKey = (u64, u64, usize);
type VariationMap = HashMap<VariationKey, VariationEntry>;
type DecomposedVarMap = HashMap<VariationKey, Vec<Layer>>;

static VARIATIONS_STORE: LazyLock<Mutex<VariationMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static DECOMPOSED_VAR_STORE: LazyLock<Mutex<DecomposedVarMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Evicts cached generative variations and restyle state belonging to a closed document.
pub(crate) fn forget_doc(doc_id: u64) {
    if let Ok(mut store) = VARIATIONS_STORE.lock() {
        store.retain(|(did, _, _), _| *did != doc_id);
    }
    if let Ok(mut dstore) = DECOMPOSED_VAR_STORE.lock() {
        dstore.retain(|(did, _, _), _| *did != doc_id);
    }
    if let Ok(mut rstore) = RESTYLE_STORE.lock() {
        rstore.retain(|(did, _), _| *did != doc_id);
    }
}

/// Returns cached variation thumbnails scoped to `(doc_id, layer_id)`, sorted by variation index.
pub fn doc_layer_variation_thumbnails(doc_id: u64, layer_id: u64) -> Vec<VariationThumb> {
    let Ok(store) = VARIATIONS_STORE.lock() else {
        return Vec::new();
    };
    let mut thumbs: Vec<VariationThumb> =
        store.iter().filter_map(|((did, lid, _), entry)| (*did == doc_id && *lid == layer_id).then(|| entry.thumb.clone()).flatten()).collect();
    thumbs.sort_by_key(|t| t.index);
    thumbs
}

/// Returns cached variation thumbnails for `layer_id`, sorted by variation index.
pub fn layer_variation_thumbnails(layer_id: u64) -> Vec<VariationThumb> {
    let Ok(store) = VARIATIONS_STORE.lock() else {
        return Vec::new();
    };
    let mut thumbs: Vec<VariationThumb> = store.iter().filter_map(|((_, lid, _), entry)| (*lid == layer_id).then(|| entry.thumb.clone()).flatten()).collect();
    thumbs.sort_by_key(|t| t.index);
    thumbs
}

fn build_variation_thumb(index: usize, win_w: usize, win_h: usize, n_ch: usize, data: &[f32]) -> Option<VariationThumb> {
    if win_w == 0 || win_h == 0 || n_ch < 3 || data.len() < win_w.saturating_mul(win_h).saturating_mul(n_ch) {
        return None;
    }
    let scale = (THUMB_MAX_DIM as f64 / win_w.max(win_h) as f64).min(1.0);
    let tw = ((win_w as f64 * scale).round() as usize).clamp(8, THUMB_MAX_DIM);
    let th = ((win_h as f64 * scale).round() as usize).clamp(8, THUMB_MAX_DIM);
    let mut rgba = Vec::with_capacity(tw.saturating_mul(th).saturating_mul(4));
    for y in 0..th {
        let sy = (y * win_h / th).min(win_h - 1);
        for x in 0..tw {
            let sx = (x * win_w / tw).min(win_w - 1);
            let base = (sy * win_w + sx) * n_ch;
            let r = (data.get(base).copied().unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            let g = (data.get(base + 1).copied().unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            let b = (data.get(base + 2).copied().unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            let a = if n_ch >= 4 { (data.get(base + 3).copied().unwrap_or(1.0).clamp(0.0, 1.0) * 255.0).round() as u8 } else { 255 };
            rgba.push(r);
            rgba.push(g);
            rgba.push(b);
            rgba.push(a);
        }
    }
    Some(VariationThumb { index, width: tw as u32, height: th as u32, rgba })
}

#[derive(Clone, Debug)]
struct ReferenceStyle {
    tint: [f32; 3],
    moments: talos_photoshop_algo::restyle::ColorMoments,
    summary: String,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    prompt_clause: String,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    png_bytes: Vec<u8>,
}

#[derive(Clone)]
struct RestyleCacheEntry {
    rect: Rect,
    n_ch: usize,
    orig: Vec<f32>,
    variations_styled: Vec<Vec<f32>>,
    mask: Option<Vec<bool>>,
}

type RestyleMap = HashMap<(u64, u64), RestyleCacheEntry>;

static RESTYLE_STORE: LazyLock<Mutex<RestyleMap>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn decode_reference_bytes(spec: &str) -> std::result::Result<Vec<u8>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("referenceImage cannot be empty".into());
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (_, b64) = rest.split_once(";base64,").ok_or_else(|| "referenceImage data URI must contain `;base64,`".to_string())?;
        let cleaned: String = b64.chars().filter(|c| !c.is_whitespace()).collect();
        return talos_photoshop_paint::tile::b64_decode(&cleaned)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| "referenceImage base64 payload is invalid".to_string());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let path = std::path::Path::new(trimmed);
        let meta = std::fs::metadata(path).map_err(|e| format!("cannot read referenceImage `{trimmed}`: {e}"))?;
        if meta.len() > MAX_REF_FILE_BYTES {
            return Err("referenceImage file is larger than 32 MiB".into());
        }
        std::fs::read(path).map_err(|e| format!("cannot read referenceImage `{trimmed}`: {e}"))
    }
    #[cfg(target_arch = "wasm32")]
    Err("referenceImage file paths are not supported on WebAssembly; pass a data URI".into())
}

fn parse_reference_style(spec: &str) -> std::result::Result<ReferenceStyle, String> {
    let raw = decode_reference_bytes(spec)?;
    let img = talos_photoshop_codecs::decode(&raw).map_err(|e| format!("cannot decode referenceImage: {e}"))?;
    let (sw, sh) = (img.width() as usize, img.height() as usize);
    if sw == 0 || sh == 0 || (sw as u64).saturating_mul(sh as u64) > MAX_REF_PIXELS {
        return Err("referenceImage dimensions are invalid or too large".into());
    }
    let layout = img.layout();
    if layout.is_cmyk() {
        return Err("referenceImage in CMYK mode is not supported".into());
    }
    let ch = layout.channels();
    let colours = layout.color_channels();
    let samples = img.to_normalized();
    if samples.len() != sw.saturating_mul(sh).saturating_mul(ch) {
        return Err("referenceImage pixel buffer is truncated".into());
    }

    // Downsample to at most 512x512 RGB8 PNG for local diffusion reference transfer,
    // and analyze dominant tone, saturation, and luminance.
    let scale = (512.0 / sw.max(sh) as f64).min(1.0);
    let rw = ((sw as f64 * scale).round() as usize).clamp(1, 512);
    let rh = ((sh as f64 * scale).round() as usize).clamp(1, 512);
    let mut thumb_rgb = Vec::with_capacity(rw.saturating_mul(rh).saturating_mul(3));
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut sq_r = 0.0f64;
    let mut sq_g = 0.0f64;
    let mut sq_b = 0.0f64;
    let mut sum_sat = 0.0f64;
    let mut count = 0.0f64;

    for y in 0..rh {
        let sy = (y * sh / rh).min(sh - 1);
        for x in 0..rw {
            let sx = (x * sw / rw).min(sw - 1);
            let idx = (sy * sw + sx) * ch;
            let r = samples.get(idx).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let g = if colours == 1 { r } else { samples.get(idx + 1).copied().unwrap_or(r).clamp(0.0, 1.0) };
            let b = if colours == 1 { r } else { samples.get(idx + 2).copied().unwrap_or(r).clamp(0.0, 1.0) };
            thumb_rgb.push((r * 255.0).round() as u8);
            thumb_rgb.push((g * 255.0).round() as u8);
            thumb_rgb.push((b * 255.0).round() as u8);
            let alpha = if ch > colours { samples.get(idx + ch - 1).copied().unwrap_or(1.0) } else { 1.0 };
            if alpha > 0.15 {
                let cmax = r.max(g).max(b);
                let cmin = r.min(g).min(b);
                sum_r += f64::from(r);
                sum_g += f64::from(g);
                sum_b += f64::from(b);
                sq_r += f64::from(r) * f64::from(r);
                sq_g += f64::from(g) * f64::from(g);
                sq_b += f64::from(b) * f64::from(b);
                sum_sat += f64::from(cmax - cmin);
                count += 1.0;
            }
        }
    }

    let (mr, mg, mb, msat, moments) = if count > 0.0 {
        let mr = (sum_r / count) as f32;
        let mg = (sum_g / count) as f32;
        let mb = (sum_b / count) as f32;
        let std_of = |sq: f64, m: f32| -> f32 { ((sq / count - f64::from(m) * f64::from(m)).max(0.0025).sqrt() as f32).clamp(0.05, 0.45) };
        (
            mr,
            mg,
            mb,
            (sum_sat / count) as f32,
            talos_photoshop_algo::restyle::ColorMoments { mean: [mr, mg, mb], std: [std_of(sq_r, mr), std_of(sq_g, mg), std_of(sq_b, mb)] },
        )
    } else {
        (0.5, 0.5, 0.5, 0.1, talos_photoshop_algo::restyle::ColorMoments { mean: [0.5, 0.5, 0.5], std: [0.18, 0.18, 0.18] })
    };
    let luma = 0.2126 * mr + 0.7152 * mg + 0.0722 * mb;
    let light_mood = if luma > 0.68 {
        "bright airy high-key daylight"
    } else if luma < 0.30 {
        "moody low-key cinematic shadow lighting"
    } else {
        "balanced natural studio lighting"
    };
    let color_mood = if msat < 0.07 {
        "monochrome desaturated aesthetic"
    } else if mr - mb > 0.10 {
        "warm golden amber colour palette"
    } else if mb - mr > 0.10 {
        "cool sapphire azure colour palette"
    } else if mg > mr && mg > mb {
        "lush emerald natural colour grading"
    } else {
        "vivid balanced rich colour palette"
    };
    let summary = format!("{color_mood}, {light_mood}");
    let prompt_clause = format!("styled matching reference image lighting and palette ({summary})");
    let png_bytes = talos_photoshop_codecs::Image::from_u8(rw as u32, rh as u32, talos_photoshop_codecs::ChannelLayout::Rgb, thumb_rgb)
        .ok()
        .and_then(|im| talos_photoshop_codecs::encode(&im, talos_photoshop_codecs::Format::Png, &Default::default()).ok())
        .unwrap_or_default();
    Ok(ReferenceStyle { tint: [mr, mg, mb], moments, summary, prompt_clause, png_bytes })
}

fn apply_reference_tint_to_pixels(data: &mut [f32], hole: &[bool], n_ch: usize, tint: [f32; 3]) {
    if n_ch < 3 {
        return;
    }
    for (px, &in_hole) in data.chunks_exact_mut(n_ch).zip(hole.iter()) {
        if !in_hole {
            continue;
        }
        // Subtle 22% harmonious tone transfer toward reference image's lighting/hue
        px[0] = (px[0] * 0.78 + (px[0] * 0.6 + 0.4) * tint[0] * 0.22).clamp(0.0, 1.0);
        px[1] = (px[1] * 0.78 + (px[1] * 0.6 + 0.4) * tint[1] * 0.22).clamp(0.0, 1.0);
        px[2] = (px[2] * 0.78 + (px[2] * 0.6 + 0.4) * tint[2] * 0.22).clamp(0.0, 1.0);
    }
}

#[cfg(not(target_arch = "wasm32"))]
static AI_GENERATION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no active document".into())
}

/// Normalizes Vietnamese Telex typos, unaccented shorthand, and truncated context words
/// so prompts like `"làm panel về 1 traaujn b"` are understood as `"làm panel về 1 trận bóng đá"`.
pub fn normalize_vietnamese_telex_and_context(prompt: &str) -> String {
    let mut s = format!(" {} ", prompt.trim().to_lowercase());

    let telex_and_shorthand = [
        ("traaujn", "trận"),
        ("traajn", "trận"),
        ("tranj", "trận"),
        ("trận bong", "trận bóng"),
        ("tran bong", "trận bóng"),
        ("bong da", "bóng đá"),
        ("bóng da", "bóng đá"),
        ("bong đá", "bóng đá"),
        ("san bong da", "sân bóng đá"),
        ("sân bong da", "sân bóng đá"),
        ("san bóng đá", "sân bóng đá"),
        ("san bong", "sân bóng"),
        ("sân bong", "sân bóng"),
        ("san bóng", "sân bóng"),
        ("san co", "sân cỏ"),
        ("san van dong", "sân vận động"),
        ("sân van dong", "sân vận động"),
        ("tran chien", "trận chiến"),
        ("tran dau", "trận đấu"),
        ("cau thu", "cầu thủ"),
        ("lam panel", "làm panel"),
        ("tao panel", "tạo panel"),
        ("lam banner", "làm banner"),
        ("tao banner", "tạo banner"),
        ("pa no", "panel"),
        ("pa-nô", "panel"),
        ("pano", "panel"),
        ("thiet ke", "thiết kế"),
        ("anh bia", "ảnh bìa"),
        ("bau troi", "bầu trời"),
        ("hoang hon", "hoàng hôn"),
        ("binh minh", "bình minh"),
        ("duong pho", "đường phố"),
        ("thanh pho", "thành phố"),
        ("phong canh", "phong cảnh"),
        ("khung canh", "khung cảnh"),
        ("boi canh", "bối cảnh"),
        ("rung cay", "rừng cây"),
        ("bai bien", "bãi biển"),
        ("ngoi nha", "ngôi nhà"),
        ("co gai", "cô gái"),
        ("chang trai", "chàng trai"),
        ("dan ong", "đàn ông"),
        ("phu nu", "phụ nữ"),
        ("sieu xe", "siêu xe"),
        ("xe hoi", "xe hơi"),
        ("o to", "ô tô"),
        ("xe may dien", "xe máy điện"),
        ("xe gan may", "xe gắn máy"),
        ("xe mo to", "xe mô tô"),
        ("mo to", "mô tô"),
        ("phan khoi lon", "phân khối lớn"),
        ("xe may", "xe máy"),
        ("xe dap dien", "xe đạp điện"),
        ("xe dap", "xe đạp"),
        ("xe ban tai", "xe bán tải"),
        ("xe tai", "xe tải"),
        ("xe buyt", "xe buýt"),
        ("xe khach", "xe khách"),
        ("xe lua", "xe lửa"),
        ("tau hoa", "tàu hỏa"),
        ("may bay", "máy bay"),
        ("truc thang", "trực thăng"),
        ("con meo", "con mèo"),
        ("con cho", "con chó"),
        ("con ho", "con hổ"),
        ("su tu", "sư tử"),
        ("con rong", "con rồng"),
        ("qua tao", "quả táo"),
        ("qua bong", "quả bóng"),
        ("bong hoa", "bông hoa"),
        ("cai ghe", "cái ghế"),
        ("cai ban", "cái bàn"),
        ("doi giay", "đôi giày"),
        ("chai nuoc", "chai nước"),
    ];

    for (from, to) in telex_and_shorthand {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }

    // Strip trailing variation digits like " 1", " 2", " 3" before checking conversational suffixes & truncated endings
    let trimmed = s.trim();
    let without_num = trimmed.trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace()).trim();

    let mut padded = format!(" {} ", without_num);
    // Strip conversational filler phrases ("cho t", "cho tôi", "cho mình", "giúp t", "nhé", etc.)
    for filler in [
        " cho tôi ",
        " cho mình ",
        " cho tao ",
        " cho tui ",
        " cho em ",
        " cho anh ",
        " cho chị ",
        " cho t ",
        " giúp tôi ",
        " giúp mình ",
        " giúp t ",
        " hộ tôi ",
        " hộ mình ",
        " hộ t ",
        " dùm tôi ",
        " dùm mình ",
        " dùm t ",
        " giùm tôi ",
        " giùm mình ",
        " giùm t ",
        " với nhé ",
        " với nha ",
        " với ạ ",
        " nhé ",
        " nha ",
        " ạ ",
    ] {
        if padded.contains(filler) {
            padded = padded.replace(filler, " ");
        }
    }

    let cleaned = padded.trim();
    let completed = if cleaned.ends_with("trận b") || cleaned.ends_with("tran b") {
        format!("{}óng đá", cleaned)
    } else if cleaned.ends_with("trận bóng đ") {
        format!("{}á", cleaned)
    } else {
        cleaned.to_string()
    };

    completed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sanitize and validate prompt text on all platforms.
pub fn is_cutout_requested(prompt: &str) -> bool {
    let l = prompt.to_lowercase();
    l.contains("tách nền")
        || l.contains("tach nen")
        || l.contains("không nền")
        || l.contains("khong nen")
        || l.contains("xóa nền")
        || l.contains("xoa nen")
        || l.contains("cutout")
        || l.contains("isolated")
        || l.contains("png")
}

pub fn is_explicit_background_scene(prompt: &str) -> bool {
    let l = normalize_vietnamese_telex_and_context(prompt);
    l.contains("tạo background")
        || l.contains("tao background")
        || l.contains("background")
        || l.contains("backdrop")
        || l.contains("phông nền")
        || l.contains("phong nen")
        || l.contains("nền sản phẩm")
        || l.contains("nen san pham")
        || l.contains("nền tối")
        || l.contains("nen toi")
        || l.contains("nền đỏ")
        || l.contains("nền xanh")
        || l.contains("nền trắng")
        || l.contains("nền đen")
        || l.contains("nền gradient")
        || l.contains("gradient")
        || l.contains("studio backdrop")
        || l.contains("studio stage")
        || l.contains("spotlight")
        || l.contains("copy space")
        || l.contains("no text")
        || l.contains("phong cảnh")
        || l.contains("khung cảnh")
        || l.contains("bối cảnh")
        || l.contains("landscape")
        || l.contains("scenery")
        || l.contains("bầu trời")
        || l.contains("biển")
        || l.contains("bãi biển")
        || l.contains("núi")
        || l.contains("rừng")
        || l.contains("rừng cây")
        || l.contains("green field")
        || l.contains("sunset")
        || l.contains("sunrise")
        || l.contains("horizon")
        || l.contains("panorama")
        || l.contains("sky")
        || l.contains("ocean")
        || l.contains("beach")
        || l.contains("mountain")
        || l.contains("forest")
}

/// Returns `true` when the prompt describes a graphic panel, banner, poster, event, environment,
/// or multi-element contextual action/scene (which must NOT be stripped by single-object studio cutout).
pub fn is_scene_or_contextual_prompt(prompt: &str) -> bool {
    if is_cutout_requested(prompt) {
        return false;
    }
    if is_explicit_background_scene(prompt) {
        return true;
    }
    let l = format!(" {} ", normalize_vietnamese_telex_and_context(prompt)).replace(" máy bay ", " aircraft ").replace(" cảnh sát ", " police ");
    let scene_keywords = [
        "panel",
        "banner",
        "poster",
        "áp phích",
        "ảnh bìa",
        "thumbnail",
        "thiết kế",
        "minh họa",
        "concept",
        "quảng cáo",
        "quang cao",
        "giảm giá",
        "giam gia",
        "khuyến mãi",
        "khuyen mai",
        "ưu đãi",
        "uu dai",
        "flash sale",
        "mega sale",
        "black friday",
        " sale ",
        "sản phẩm",
        "san pham",
        "hộp quà",
        "hop qua",
        "ruy băng",
        "bục trưng bày",
        "trưng bày",
        "render",
        "chữ 3d",
        "chu 3d",
        " 3d ",
        "thương mại",
        "commercial",
        "ecommerce",
        "e-commerce",
        "promo",
        "promotion",
        "discount",
        "advertising",
        "podium",
        "stage",
        "bokeh",
        "neon",
        "luxury",
        "sang trọng",
        "hiện đại",
        "rực rỡ",
        "trọn gói",
        "tông màu",
        "nền ",
        "bức tranh",
        "bức ảnh",
        "cảnh ",
        "trận ",
        "trận bóng",
        "bóng đá",
        "sân bóng",
        "sân cỏ",
        "sân vận động",
        "sân khấu",
        "chiến trường",
        "đường phố",
        "thành phố",
        "phòng ",
        "căn phòng",
        "nhà hàng",
        "quán ",
        "sa mạc",
        "vũ trụ",
        "khu vườn",
        "công viên",
        "lâu đài",
        "hoàng hôn",
        "bình minh",
        "ban đêm",
        "trời mưa",
        " về ",
        " trên ",
        " trong ",
        " dưới ",
        " giữa ",
        " cạnh ",
        " bên ",
        " đang ",
        " cùng ",
        " tại ",
        " ở ",
        " với ",
        " chạy ",
        " bay ",
        " bơi ",
        " ngồi ",
        " đứng ",
        " nằm ",
        " đá ",
        " chơi ",
        " scene ",
        " match ",
        " battle ",
        " stadium ",
        " street ",
        " city ",
        " room ",
        " interior ",
        " exterior ",
        " playing ",
        " running ",
        " driving ",
        " flying ",
        " sitting ",
        " standing ",
        " in ",
        " on ",
        " at ",
        " with ",
        " under ",
        " over ",
        " about ",
    ];
    if scene_keywords.iter().any(|&kw| l.contains(kw)) {
        return true;
    }
    // Multi-word phrases (5+ words) or comma-separated compositions describe a scene rather than a single isolated noun
    l.split_whitespace().count() >= 5 || prompt.contains(',')
}

/// Distinct vehicle category so 2-wheeled motorcycles/bicycles, heavy trucks/buses, and aircraft
/// are never rewritten as 4-wheeled sports cars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleCategory {
    None,
    Car,
    Motorcycle,
    Bicycle,
    TruckOrBus,
    Aircraft,
}

pub fn classify_vehicle_prompt(prompt: &str) -> VehicleCategory {
    if is_scene_or_contextual_prompt(prompt) {
        return VehicleCategory::None;
    }
    let l = normalize_vietnamese_telex_and_context(prompt);
    if [
        "xe máy",
        "xe may",
        "xe gắn máy",
        "xe mô tô",
        "mô tô",
        "mo to",
        "moto",
        "xe tay ga",
        "xe số",
        "xe côn",
        "phân khối lớn",
        "motorcycle",
        "motorbike",
        "scooter",
        "sportbike",
        "superbike",
        "vespa",
        "chopper",
    ]
    .iter()
    .any(|kw| l.contains(kw))
    {
        return VehicleCategory::Motorcycle;
    }
    if ["xe đạp", "xe dap", "bicycle", "mountain bike", "road bike", "e-bike"].iter().any(|kw| l.contains(kw)) {
        return VehicleCategory::Bicycle;
    }
    if ["máy bay", "may bay", "phi cơ", "trực thăng", "truc thang", "airplane", "aircraft", "jetliner", "helicopter", "fighter jet"]
        .iter()
        .any(|kw| l.contains(kw))
    {
        return VehicleCategory::Aircraft;
    }
    if [
        "xe tải",
        "xe tai",
        "xe bán tải",
        "xe đầu kéo",
        "xe cứu hỏa",
        "xe cứu thương",
        "xe buýt",
        "xe buyt",
        "xe bus",
        "xe khách",
        "xe khach",
        "xe lửa",
        "tàu hỏa",
        "truck",
        "pickup truck",
        "semi truck",
        "bus",
        "coach bus",
    ]
    .iter()
    .any(|kw| l.contains(kw))
    {
        return VehicleCategory::TruckOrBus;
    }
    if [
        "ô tô",
        "o to",
        "oto",
        "xế hộp",
        "xe hơi",
        "xe hoi",
        "xe con",
        "siêu xe",
        "sieu xe",
        "xe cảnh sát",
        "car",
        "automobile",
        "supercar",
        "sedan",
        "suv",
        "coupe",
        "roadster",
    ]
    .iter()
    .any(|kw| l.contains(kw))
    {
        return VehicleCategory::Car;
    }
    VehicleCategory::None
}

pub fn is_vehicle_prompt(prompt: &str) -> bool {
    classify_vehicle_prompt(prompt) != VehicleCategory::None
}

pub fn is_spherical_ball_prompt(prompt: &str) -> bool {
    let l = normalize_vietnamese_telex_and_context(prompt);
    ["quả bóng", "bóng đá", "bóng rổ", "bóng chuyền", "quả cầu", "soccer ball", "football", "basketball", "volleyball", "globe", "sphere"]
        .iter()
        .any(|kw| l.contains(kw))
}

pub fn is_subject_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    !(trimmed.is_empty() || is_scene_or_contextual_prompt(trimmed))
}

pub fn clean_prompt_safe(prompt: Option<&str>) -> std::result::Result<String, String> {
    let p = prompt.map(str::trim).unwrap_or("");
    let sanitized = p.replace(['\\', '\"', '\''], " ");
    let p = sanitized.trim();
    if p.chars().count() > MAX_PROMPT_CHARS {
        return Err(format!("prompt is longer than {MAX_PROMPT_CHARS} characters"));
    }
    if p.is_empty() {
        return Ok("Seamlessly blend and generate content matching the surrounding context.".into());
    }
    Ok(p.to_string())
}

/// Inpaint using Content-Aware sampling and organic texture synthesis.
fn inpaint_variation(win_w: usize, win_h: usize, n_ch: usize, window_hole: &[bool], base_data: &[f32], prompt: &str, variation_idx: usize) -> Vec<f32> {
    use talos_photoshop_algo::content_aware::{FillOptions, color_level, fill, rotation_level};

    let len = win_w * win_h;
    if base_data.len() != len * n_ch || window_hole.len() != len {
        return base_data.to_vec();
    }

    let mut source = vec![false; len];
    for (i, &is_h) in window_hole.iter().enumerate() {
        source[i] = !is_h;
    }

    let seed = 0x5a17_u64.wrapping_add(prompt.len() as u64).wrapping_add((variation_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));

    // If there are surrounding source pixels to sample from, use Content-Aware inpainting
    if source.iter().any(|&s| s) {
        let opts = FillOptions {
            color_adaptation: color_level("default"),
            rotations: if variation_idx % 2 == 1 { rotation_level("full") } else { rotation_level("none") },
            scale: variation_idx > 0,
            mirror: false,
            seed,
        };
        fill(win_w, win_h, n_ch, base_data, window_hole, &source, &opts)
    } else {
        // Whole area selected (e.g. blank canvas local fallback): synthesize visibly distinct studio gradients per variation
        let mut out = base_data.to_vec();
        let (top_a, top_b, bot_a, bot_b) = match variation_idx % 3 {
            0 => ([0.20f32, 0.45, 0.85], [0.40, 0.65, 0.92], [0.18, 0.35, 0.25], [0.30, 0.50, 0.32]),
            1 => ([0.88f32, 0.48, 0.22], [0.95, 0.72, 0.35], [0.28, 0.16, 0.26], [0.42, 0.24, 0.34]),
            _ => ([0.16f32, 0.20, 0.42], [0.45, 0.26, 0.68], [0.08, 0.32, 0.36], [0.16, 0.46, 0.48]),
        };
        for y in 0..win_h {
            let ty = y as f32 / win_h.max(1) as f32;
            for x in 0..win_w {
                let tx = x as f32 / win_w.max(1) as f32;
                let idx = y * win_w + x;
                let offset = idx * n_ch;
                if offset + 3 < out.len() {
                    let blend = (ty * 1.6 - 0.3).clamp(0.0, 1.0);
                    for c in 0..3 {
                        let top = top_a[c] * (1.0 - tx) + top_b[c] * tx;
                        let bot = bot_a[c] * (1.0 - tx) + bot_b[c] * tx;
                        out[offset + c] = top * (1.0 - blend) + bot * blend;
                    }
                    out[offset + 3] = 1.0;
                }
            }
        }
        out
    }
}

/// Seamlessly blend AI-generated image with surrounding pixels in the context window.
#[cfg(not(target_arch = "wasm32"))]
fn blend_generated_with_surroundings(base: &[f32], generated: &[f32], hole: &[bool], w: usize, h: usize, n_ch: usize) -> Vec<f32> {
    let len = w * h;
    let mut out = base.to_vec();
    if generated.len() != len * n_ch || base.len() != len * n_ch || hole.len() != len {
        return generated.to_vec();
    }

    let has_source = hole.iter().any(|&is_h| !is_h);
    if !has_source {
        // Entire area is selected / no background to blend into
        return generated.to_vec();
    }

    // Check if the source region actually has non-transparent pixels.
    // If the base layer is completely blank / transparent around the hole, blending with base
    // will blend into black (0.0)!
    let mut source_has_content = false;
    for (i, &is_h) in hole.iter().enumerate() {
        if !is_h {
            let offset = i * n_ch;
            let alpha = if n_ch >= 4 { base.get(offset + 3).copied().unwrap_or(0.0) } else { 1.0 };
            if alpha > 0.05 {
                source_has_content = true;
                break;
            }
        }
    }

    if !source_has_content {
        // Base has no pixels to blend into (e.g. blank new layer or transparent canvas)
        return generated.to_vec();
    }

    // 4-pixel smooth feather radius around the boundary
    let feather = 4.0f32;
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            if !hole.get(idx).copied().unwrap_or(false) {
                continue;
            }

            let mut min_dist_sq = feather * feather;
            let y_min = y.saturating_sub(4);
            let y_max = (y + 4).min(h.saturating_sub(1));
            let x_min = x.saturating_sub(4);
            let x_max = (x + 4).min(w.saturating_sub(1));

            for ny in y_min..=y_max {
                for nx in x_min..=x_max {
                    let nidx = ny * w + nx;
                    if !hole.get(nidx).copied().unwrap_or(false) {
                        let dx = (x as f32) - (nx as f32);
                        let dy = (y as f32) - (ny as f32);
                        min_dist_sq = min_dist_sq.min(dx * dx + dy * dy);
                    }
                }
            }

            let dist = min_dist_sq.sqrt();
            let weight = (dist / feather).clamp(0.0, 1.0);

            let offset = idx * n_ch;
            let b_alpha = if n_ch >= 4 { base.get(offset + 3).copied().unwrap_or(0.0) } else { 1.0 };
            let g_alpha = if n_ch >= 4 { generated.get(offset + 3).copied().unwrap_or(1.0) } else { 1.0 };

            for c in 0..n_ch {
                let b_val = base.get(offset + c).copied().unwrap_or(0.0);
                let g_val = generated.get(offset + c).copied().unwrap_or(0.0);
                if let Some(d) = out.get_mut(offset + c) {
                    if g_alpha < 0.05 {
                        *d = if c == 3 { 0.0 } else { g_val };
                    } else if b_alpha < 0.1 && c < 3 {
                        // Don't blend RGB with transparent black!
                        *d = g_val;
                    } else {
                        *d = b_val * (1.0 - weight) + g_val * weight;
                    }
                }
            }
        }
    }
    out
}

fn has_explicit_color(prompt: &str) -> bool {
    let l = prompt.to_lowercase();
    let colors = [
        "đỏ", "xanh", "vàng", "đen", "trắng", "bạc", "xám", "cam", "tím", "hồng", "nâu", "red", "blue", "green", "yellow", "gold", "black", "white", "silver",
        "gray", "grey", "orange", "purple", "pink", "brown", "bronze", "cyan", "teal",
    ];
    colors.iter().any(|&c| l.contains(c))
}

fn is_light_colored_subject(prompt: &str) -> bool {
    let l = prompt.to_lowercase();
    let light_words = ["trắng", "white", "bạc", "silver", "kem", "cream", "ivory"];
    light_words.iter().any(|&w| l.contains(w))
}

/// Translates Vietnamese/non-English prompts to English and enriches with photorealistic keywords.
pub fn translate_and_enrich_prompt(prompt: &str) -> String {
    translate_and_enrich_prompt_variation(prompt, 0)
}

/// Translates and builds a distinct variation prompt for variation `variation_idx` (0, 1, 2...).
pub fn translate_and_enrich_prompt_variation(prompt: &str, variation_idx: usize) -> String {
    let raw = prompt.trim();
    if raw.is_empty() {
        return "Seamlessly blend and generate content matching the surrounding context.".to_string();
    }

    let sanitized = raw.replace(['\\', '\"', '\''], " ");
    let normalized = normalize_vietnamese_telex_and_context(&sanitized);
    let mut s = normalized.clone();

    let is_cutout = is_cutout_requested(&s);
    let is_scene = is_scene_or_contextual_prompt(&s);
    let vehicle_kind = classify_vehicle_prompt(&normalized);
    let is_vehicle = vehicle_kind != VehicleCategory::None;
    let is_subject = is_subject_prompt(&s);

    // Clean out the cutout phrases from subject prompt so model focuses on the object
    for cut_word in ["tách nền", "tach nen", "không nền", "khong nen", "xóa nền", "xoa nen", "tách", "tach", "png", "cutout", "isolated"] {
        s = s.replace(cut_word, " ");
    }
    let mut s = s.split_whitespace().collect::<Vec<_>>().join(" ");

    // Contextual & phrase replacements (ordered longest/most-specific first).
    // IMPORTANT: Never emit the English words "panel", "banner", "poster", or "panoramic"
    // into diffusion prompts, because Flux/SDXL interprets "panel"/"banner"/"panoramic" as
    // a 2-panel stacked comic/diptych split with a white horizontal divider bar!
    let replacements = [
        ("tạo background ô tô", "automotive background, sports car backdrop"),
        ("background ô tô", "automotive background, sports car backdrop"),
        ("tạo hình ô tô", "modern sports car, automobile"),
        ("tạo background", "beautiful scenic background"),
        ("nền sản phẩm sạch không dính chữ", "clean commercial product showcase backdrop with unobstructed empty space, no text"),
        ("nền sản phẩm sạch", "clean commercial product showcase backdrop, smooth studio gradient, no text"),
        ("nền sản phẩm", "commercial product showcase backdrop, smooth lighting"),
        ("quảng cáo giảm giá", "promotional discount sale commercial advertising"),
        ("giảm giá", "discount sale promotion"),
        ("khuyến mãi", "special promotional offer"),
        ("ưu đãi", "special offer promotion"),
        ("quảng cáo", "commercial advertising showcase"),
        ("không dính chữ", "clean empty copy space, no text"),
        ("không chữ", "no text, no letters"),
        ("chữ 3d", "bold 3D typography"),
        ("bục trưng bày", "sleek glossy display podium"),
        ("khoảng trống", "clean unobstructed empty copy space"),
        ("chỗ trống", "clean empty copy space"),
        ("hộp quà", "luxury gift boxes with silk ribbons"),
        ("ruy băng", "flowing metallic silk ribbons"),
        ("tai nghe không dây", "sleek matte black wireless over-ear headphones"),
        ("tai nghe", "sleek modern headphones"),
        ("mỹ phẩm", "luxury cosmetics skincare bottle"),
        ("sản phẩm", "luxury commercial product showcase"),
        ("nền tối", "deep dark obsidian studio gradient background"),
        ("phát sáng", "glowing neon illuminated"),
        ("sang trọng", "luxury high-end"),
        ("hiện đại", "modern sleek"),
        ("rực rỡ", "vibrant glowing"),
        ("ánh sáng studio", "studio lighting"),
        ("ánh sáng", "dramatic studio lighting"),
        ("tông màu", "color palette"),
        ("bóng bẩy", "glossy"),
        ("trọn gói", "complete full composition"),
        ("lung linh", "shimmering festive glow"),
        ("quà tặng", "gift box"),
        ("mùa lễ hội", "festive holiday"),
        (
            "làm panel về 1 trận bóng đá",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "làm panel về 1 trận bóng",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "tạo panel về 1 trận bóng đá",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "tạo panel về 1 trận bóng",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "panel về 1 trận bóng đá",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "panel về 1 trận bóng",
            "thrilling soccer football match in a packed stadium, players in dynamic action kicking the ball on lush green grass under bright stadium floodlights",
        ),
        (
            "tạo panel sân bóng đá",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        (
            "làm panel sân bóng đá",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        (
            "panel sân bóng đá",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        (
            "tạo panel sân bóng",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        (
            "làm panel sân bóng",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        (
            "panel sân bóng",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands glowing under bright floodlights, dramatic cinematic atmosphere",
        ),
        ("làm panel về", "vivid cinematic full-frame scene of"),
        ("tạo panel về", "vivid cinematic full-frame scene of"),
        ("thiết kế panel về", "vivid cinematic full-frame scene of"),
        ("panel về", "vivid cinematic full-frame scene of"),
        ("làm panel", "vivid cinematic full-frame scene"),
        ("tạo panel", "vivid cinematic full-frame scene"),
        ("thiết kế panel", "vivid cinematic full-frame scene"),
        ("panel", "vivid cinematic full-frame scene"),
        ("làm banner về", "vivid cinematic full-frame scene of"),
        ("tạo banner về", "vivid cinematic full-frame scene of"),
        ("làm banner", "vivid cinematic full-frame scene"),
        ("tạo banner", "vivid cinematic full-frame scene"),
        ("thiết kế banner", "vivid cinematic full-frame scene"),
        ("banner", "vivid cinematic full-frame scene"),
        ("thiết kế poster", "vivid cinematic full-frame scene of"),
        ("làm poster", "vivid cinematic full-frame scene of"),
        ("tạo poster", "vivid cinematic full-frame scene of"),
        ("poster", "vivid cinematic full-frame scene"),
        ("ảnh bìa", "vivid cinematic full-frame scene"),
        (
            "sân bóng đá",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands under bright floodlights",
        ),
        (
            "sân bóng",
            "grand professional soccer football stadium pitch, lush green grass field with crisp white markings, packed stadium grandstands under bright floodlights",
        ),
        ("sân cỏ", "lush green grass sports field"),
        ("quả bóng đá", "official FIFA Telstar leather soccer ball, spherical, black pentagons and white hexagons"),
        ("quả bóng rổ", "vibrant orange textured leather basketball with black ribs, spherical"),
        ("quả bóng", "official FIFA Telstar leather soccer ball, spherical, black pentagons and white hexagons"),
        ("trận bóng đá", "thrilling soccer football match in a packed stadium with players in action"),
        ("trận bóng rổ", "thrilling basketball match in an indoor arena with players in action"),
        ("trận bóng", "thrilling soccer football match in a packed stadium with players in action"),
        ("bóng đá", "soccer football match in a packed stadium"),
        ("cầu thủ", "soccer football players in dynamic action"),
        ("sân vận động", "packed sports stadium arena under bright floodlights"),
        ("trận chiến", "epic cinematic battle scene"),
        ("trận đấu", "intense championship match in an arena"),
        ("background", "backdrop, scenic background"),
        ("ô tô", "automobile, sports car"),
        ("o to", "automobile, sports car"),
        ("xe hơi", "automobile, modern car"),
        ("xe hoi", "automobile, modern car"),
        ("xe con", "automobile, modern car"),
        ("siêu xe", "supercar, modern luxury sports car"),
        ("sieu xe", "supercar, modern luxury sports car"),
        ("xe phân khối lớn", "high-performance two-wheeled sportbike motorcycle, superbike"),
        ("phân khối lớn", "high-performance two-wheeled sportbike motorcycle, superbike"),
        ("xe mô tô", "sleek two-wheeled sportbike motorcycle, motorbike"),
        ("mô tô", "sleek two-wheeled sportbike motorcycle, motorbike"),
        ("mo to", "sleek two-wheeled sportbike motorcycle, motorbike"),
        ("xe tay ga", "modern urban two-wheeled motor scooter"),
        ("xe gắn máy", "modern two-wheeled motorcycle, motorbike"),
        ("xe côn tay", "street two-wheeled sport motorcycle, motorbike"),
        ("xe số", "two-wheeled street commuter motorcycle, motorbike"),
        ("xe máy điện", "modern electric two-wheeled motor scooter"),
        ("xe máy", "modern two-wheeled motorcycle, motorbike"),
        ("xe may", "modern two-wheeled motorcycle, motorbike"),
        ("xe đạp điện", "modern electric two-wheeled bicycle, e-bike"),
        ("xe đạp", "modern two-wheeled bicycle"),
        ("xe dap", "modern two-wheeled bicycle"),
        ("xe bán tải", "modern pickup truck"),
        ("xe tải", "heavy-duty truck"),
        ("xe tai", "heavy-duty truck"),
        ("xe buýt", "modern city passenger bus"),
        ("xe khách", "modern passenger coach bus"),
        ("xe cứu hỏa", "red fire engine truck"),
        ("xe cứu thương", "ambulance van"),
        ("xe cảnh sát", "police patrol car"),
        ("tàu hỏa", "modern train locomotive"),
        ("xe lửa", "modern train locomotive"),
        ("trực thăng", "modern helicopter, rotorcraft"),
        ("cái ghế", "modern chair"),
        ("cái bàn", "wooden table"),
        ("bàn ghế", "table and chair"),
        ("ghế", "chair"),
        ("chai nước", "water bottle"),
        ("chai", "bottle"),
        ("đôi giày", "running shoes"),
        ("giày", "shoes"),
        ("máy bay", "airplane, aircraft"),
        ("may bay", "airplane, aircraft"),
        ("con mèo", "cute cat"),
        ("mèo", "cat"),
        ("meo", "cat"),
        ("con chó", "dog"),
        ("chó", "dog"),
        ("con hổ", "majestic tiger"),
        ("sư tử", "majestic lion"),
        ("con voi", "elephant"),
        ("con ngựa", "horse"),
        ("con cá", "colorful fish"),
        ("con rồng", "dragon"),
        ("con chim", "colorful bird"),
        ("chim", "colorful bird"),
        ("con bướm", "colorful butterfly"),
        ("con gà", "rooster"),
        ("con vịt", "duck"),
        ("con thỏ", "cute rabbit"),
        ("con gấu", "bear"),
        ("quả táo", "fresh red apple"),
        ("trái cây", "fresh fruit"),
        ("bông hoa", "blooming flower"),
        ("bình hoa", "flower vase"),
        ("đồng hồ", "luxury wristwatch"),
        ("máy ảnh", "vintage camera"),
        ("điện thoại", "modern smartphone"),
        ("thanh kiếm", "fantasy sword"),
        ("vương miện", "golden crown"),
        ("chiếc thuyền", "wooden boat"),
        ("tàu thủy", "cruise ship"),
        ("chiếc mũ", "stylish hat"),
        ("kính râm", "sunglasses"),
        ("ngôi sao", "glowing golden star"),
        ("mặt trời", "bright sun"),
        ("mặt trăng", "full moon"),
        ("ly cà phê", "coffee cup"),
        ("chiếc bánh", "delicious cake"),
        ("cây đàn", "acoustic guitar"),
        ("cô gái", "beautiful young woman, portrait"),
        ("người phụ nữ", "woman, portrait"),
        ("phụ nữ", "woman"),
        ("chàng trai", "young man, portrait"),
        ("đàn ông", "man"),
        ("người", "person"),
        ("bầu trời", "blue sky with soft clouds"),
        ("hoàng hôn", "golden sunset sky"),
        ("bình minh", "sunrise sky"),
        ("ban đêm", "at night with glowing city and neon lights"),
        ("buổi tối", "in the evening with warm ambient lighting"),
        ("trời mưa", "in atmospheric rain with wet reflections"),
        ("mây", "clouds"),
        ("bãi biển", "tropical beach and ocean waves"),
        ("biển", "ocean, sea, beach"),
        ("núi", "mountains, majestic peak"),
        ("rừng cây", "lush forest, trees"),
        ("cây cối", "trees, greenery"),
        ("cây", "tree"),
        ("cay", "tree"),
        ("hoa", "blooming flowers"),
        ("ngôi nhà", "house, cottage, architecture"),
        ("nhà", "house"),
        ("nha", "house"),
        ("thành phố", "city skyline, modern architecture"),
        ("đường phố", "vibrant city street"),
        ("con đường", "scenic road, asphalt street"),
        ("đường", "road"),
        ("duong", "road"),
        ("phong cảnh", "scenic landscape, photography"),
        ("khung cảnh", "scenic view, wide composition"),
        ("bối cảnh", "cinematic scene setting"),
        ("đang chạy trên", "running on"),
        ("chạy trên", "driving on"),
        ("nằm trên", "lying on"),
        ("ngồi trên", "sitting on"),
        ("đứng trên", "standing on"),
        ("về 1", "featuring a"),
        ("về một", "featuring a"),
        ("về", "featuring"),
        ("hãy tạo", " "),
        ("hãy làm", " "),
        ("hãy vẽ", " "),
        ("thiết kế", " "),
        ("tạo 1", " "),
        ("tạo một", " "),
        ("làm 1", " "),
        ("làm một", " "),
        ("tạo", " "),
        ("làm", " "),
        ("vẽ", " "),
        ("một chiếc", " "),
        ("1 chiếc", " "),
        ("chiếc", " "),
        ("màu đỏ", "crimson red"),
        ("màu xanh dương", "sapphire blue"),
        ("màu xanh lá", "emerald green"),
        ("màu xanh", "blue"),
        ("màu vàng", "golden yellow"),
        ("màu đen", "matte black"),
        ("màu trắng", "pearl white"),
        ("màu bạc", "metallic silver"),
        ("màu cam", "vibrant orange"),
        ("màu tím", "deep violet"),
        ("màu hồng", "pastel pink"),
    ];

    for (vi, en) in replacements {
        if s.contains(vi) {
            s = s.replace(vi, en);
        }
    }

    // Sanitize English prompt so tokens like "panel", "panels", "banner", "for me", "for t", "create a"
    // never instruct diffusion models to draw a 2-panel comic/diptych split!
    let mut padded_en = format!(" {} ", s.to_lowercase());
    for (bad_en, good_en) in [
        (" panels ", " full-frame scene "),
        (" panel ", " full-frame scene "),
        (" banners ", " full-frame scene "),
        (" banner ", " full-frame scene "),
        (" posters ", " full-frame scene "),
        (" poster ", " full-frame scene "),
        (" diptych ", " single scene "),
        (" split screen ", " single scene "),
        (" for me ", " "),
        (" for t ", " "),
        (" create a ", " "),
        (" create ", " "),
        (" generate ", " "),
        (" make a ", " "),
        (" design a ", " "),
    ] {
        if padded_en.contains(bad_en) {
            padded_en = padded_en.replace(bad_en, good_en);
        }
    }
    let s = padded_en.split_whitespace().collect::<Vec<_>>().join(" ");

    let clean_s = s.trim();
    // Strip trailing numeric suffixes like " 1", " 2", " 3" from layer/variation naming
    let clean_base = clean_s.trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace()).trim();
    let effective_base = if clean_base.is_empty() { clean_s } else { clean_base };
    let is_isolated = (is_subject || is_vehicle || is_cutout) && !is_scene;

    let backdrop_clause = if is_light_colored_subject(&normalized) {
        "completely isolated on solid flat dark charcoal studio background"
    } else {
        "completely isolated on solid flat neutral mid-light gray studio background"
    };

    if is_isolated && vehicle_kind == VehicleCategory::Car {
        let style_variant = if has_explicit_color(&normalized) {
            match variation_idx % 3 {
                0 => "modern sports coupe, three-quarter front perspective view",
                1 => "exotic luxury supercar, side-front profile view",
                _ => "sleek grand tourer roadster, dynamic three-quarter angle view",
            }
        } else {
            match variation_idx % 4 {
                0 => "vibrant crimson red modern sports coupe, three-quarter front perspective view",
                1 => "metallic sapphire blue exotic luxury supercar, dynamic side-front angle view",
                2 => "metallic amber-gold grand tourer sports car, sleek side-front perspective view",
                _ => "emerald green performance sports coupe, three-quarter front angle view",
            }
        };
        format!(
            "{effective_base}, one single car, {style_variant}, professional automotive photography, whole car centered in frame with wide empty margin, {backdrop_clause}, single continuous photograph, no split screen, no collage, no dual view, no multi panel, no montage, no second car, no text, no watermark, sharp focus, 8k"
        )
    } else if is_isolated && vehicle_kind == VehicleCategory::Motorcycle {
        let moto_variant = if has_explicit_color(&normalized) {
            match variation_idx % 3 {
                0 => "sleek modern two-wheeled motorcycle, three-quarter side-front studio profile view, both wheels clearly visible",
                1 => "sporty two-wheeled motorbike, dynamic side profile view, crisp mechanical engine and spoke details",
                _ => "stylish modern urban motorcycle, three-quarter angle studio view, sharp metallic finish",
            }
        } else {
            match variation_idx % 3 {
                0 => "vibrant crimson red sleek modern two-wheeled motorcycle, three-quarter side-front studio profile view, both wheels clearly visible",
                1 => "metallic sapphire blue sporty two-wheeled motorbike, dynamic side profile view, crisp mechanical engine and wheel details",
                _ => "matte black and gold modern two-wheeled sport motorcycle, three-quarter angle studio view",
            }
        };
        format!(
            "{effective_base}, one single two-wheeled motorcycle, {moto_variant}, professional studio vehicle photography, whole motorcycle centered in frame with wide empty margin, {backdrop_clause}, single continuous photograph, no car, no automobile, no four wheels, no rider, no split screen, no collage, no second vehicle, no text, no watermark, sharp focus, 8k"
        )
    } else if is_isolated && vehicle_kind == VehicleCategory::Bicycle {
        let bike_variant = match variation_idx % 3 {
            0 => "sleek modern two-wheeled road bicycle, clean side profile studio view, both wheels and frame clearly visible",
            1 => "sporty mountain bicycle, three-quarter side-front studio view, crisp frame and spoke details",
            _ => "minimalist urban commuter bicycle, side profile studio view, sharp metallic finish",
        };
        format!(
            "{effective_base}, one single two-wheeled bicycle, {bike_variant}, centered in frame with wide empty margin, {backdrop_clause}, professional studio product photography, single continuous photograph, no car, no motorcycle, no rider, no split screen, no collage, no watermark, sharp focus, 8k"
        )
    } else if is_isolated && matches!(vehicle_kind, VehicleCategory::TruckOrBus | VehicleCategory::Aircraft) {
        let v_angle = match variation_idx % 3 {
            0 => "three-quarter front studio perspective view, crisp details",
            1 => "dynamic side-front profile studio view, sharp mechanical details",
            _ => "clean three-quarter angle studio view, vivid studio lighting",
        };
        format!(
            "{effective_base}, one single solitary vehicle, {v_angle}, centered in frame with wide empty margin, {backdrop_clause}, professional studio photography, single continuous photograph, no sports car, no coupe, no split screen, no collage, no second vehicle, no text, no watermark, sharp focus, 8k"
        )
    } else if is_isolated {
        let subj_variant = match variation_idx % 3 {
            0 => "centered in frame, front perspective view, vivid crisp details, sharp textures",
            1 => "centered in frame, dynamic three-quarter angle view, rich detailed textures",
            _ => "centered in frame, alternate angle view, clear natural lighting, high definition",
        };
        format!(
            "{effective_base}, one single solitary subject, {subj_variant}, centered with wide empty margin, {backdrop_clause}, product photography, single continuous photograph, no split screen, no collage, no second object, no multi panel, no montage, no watermark, sharp focus, 8k"
        )
    } else if is_explicit_background_scene(&normalized) {
        let scene_variant = match variation_idx % 3 {
            0 => "golden hour lighting, full-frame cinematic photography",
            1 => "crisp daylight clear sky, cinematic wide-angle composition",
            _ => "dramatic atmospheric lighting, ultra detailed vista",
        };
        format!(
            "{effective_base}, scenic background, {scene_variant}, single continuous unified photograph filling the entire frame edge to edge, no split screen, no two frames, no horizontal divider bar, no white border, no collage, highly detailed, masterwork, 8k"
        )
    } else {
        // Contextual scene, graphic panel, banner, poster, commercial ad, or action scene
        let is_sports_arena = ["stadium", "floodlight", "soccer", "football", "match", "arena", "sân bóng", "trận "]
            .iter()
            .any(|kw| normalized.contains(kw) || effective_base.to_lowercase().contains(kw));
        let gen_variant = if is_sports_arena {
            match variation_idx % 3 {
                0 => "dramatic wide-angle cinematic composition, vibrant rich colors, glowing stadium or atmospheric lighting, high-impact visual storytelling",
                1 => "golden hour sunset dramatic perspective view, warm atmospheric lighting, vivid contrast and rich detail",
                _ => "low-angle ground-level cinematic perspective, dramatic night floodlights and glowing atmosphere, ultra detailed masterwork",
            }
        } else {
            match variation_idx % 3 {
                0 => {
                    "balanced editorial studio layout, cool sapphire and cyan neon rim lighting, vibrant rich colors, crisp contrast, left-to-right legible typography"
                }
                1 => "dynamic asymmetric diagonal perspective composition, warm golden sunset amber key lighting, rich atmospheric depth, bold modern layout",
                _ => {
                    "high-contrast minimalist editorial framing, emerald and violet dramatic spotlighting, glossy metallic reflections, crisp sharp typography"
                }
            }
        };
        format!(
            "{effective_base}, {gen_variant}, single continuous unified photograph filling the entire frame edge to edge, no split screen, no two frames, no top and bottom split, no horizontal divider bar, no white border, no collage, no montage, no watermark, highly detailed, 8k"
        )
    }
}

/// Computes an edge-aware, chroma-protected alpha mask and tight bounding box `(x0, y0, x1, y1)`
/// for the primary isolated subject, automatically removing studio backdrops, floor bars,
/// ceiling arches, watermarks, and any secondary split-panel duplicates.
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn compute_studio_alpha_mask_and_bbox(sw: usize, sh: usize, samples: &[f32], ch: usize, is_enclosed_car: bool) -> (Vec<f32>, (usize, usize, usize, usize)) {
    compute_studio_alpha_mask_and_bbox_with_mode(sw, sh, samples, ch, is_enclosed_car, !is_enclosed_car)
}

#[cfg(not(target_arch = "wasm32"))]
fn compute_studio_alpha_mask_and_bbox_with_mode(
    sw: usize,
    sh: usize,
    samples: &[f32],
    ch: usize,
    is_vehicle: bool,
    close_convex_ball: bool,
) -> (Vec<f32>, (usize, usize, usize, usize)) {
    let len = sw * sh;
    if len == 0 || samples.len() < len * ch {
        return (vec![1.0; len], (0, 0, sw.max(1), sh.max(1)));
    }

    let get_rgb = |x: usize, y: usize| -> (f32, f32, f32) {
        let idx = (y * sw + x) * ch;
        let r = samples.get(idx).copied().unwrap_or(0.0);
        let g = samples.get(idx + 1).copied().unwrap_or(0.0);
        let b = samples.get(idx + 2).copied().unwrap_or(0.0);
        (r, g, b)
    };

    // Keep almost the entire vertical frame; only ignore 6px margin at the bottom
    let effective_sh = if sh >= 256 { sh.saturating_sub(6) } else { sh };

    // Per-row background luminance & color sampled from left and right outer margins
    let mut row_bg_lum = vec![0.8f32; sh];
    let mut row_bg_rgb = vec![(0.8f32, 0.8f32, 0.8f32); sh];
    for y in 0..sh {
        let (lr, lg, lb) = get_rgb(0, y);
        let (rr, rg, rb) = get_rgb(sw.saturating_sub(1), y);
        let mr = 0.5 * (lr + rr);
        let mg = 0.5 * (lg + rg);
        let mb = 0.5 * (lb + rb);
        row_bg_rgb[y] = (mr, mg, mb);
        row_bg_lum[y] = 0.299 * mr + 0.587 * mg + 0.114 * mb;
    }

    // Check if the image has a strong chromatic subject (e.g. red, blue, gold, green car/object on neutral studio backdrop)
    let mut chroma_mask = vec![false; len];
    let mut chroma_count = 0usize;
    let border_sat_sum: f32 = (0..effective_sh)
        .map(|y| {
            let (r, g, b) = row_bg_rgb[y];
            r.max(g).max(b) - r.min(g).min(b)
        })
        .sum();
    let avg_border_sat = border_sat_sum / (effective_sh.max(1) as f32);

    if avg_border_sat < 0.10 {
        for y in 2..effective_sh.saturating_sub(2) {
            for x in 2..sw.saturating_sub(2) {
                let (r, g, b) = get_rgb(x, y);
                let sat = r.max(g).max(b) - r.min(g).min(b);
                if sat > 0.12 {
                    chroma_mask[y * sw + x] = true;
                    chroma_count += 1;
                }
            }
        }
    }

    // Helper: keep only the largest 8-connected component (with small gap bridging) and remove vertical split duplicates
    let isolate_primary_cluster = |mask: &mut [bool]| {
        // Dilate by 2px into a temp mask to bridge thin specular lines across panels before connected-components
        let mut dilated = mask.to_vec();
        for y in 0..effective_sh {
            for x in 0..sw {
                if mask[y * sw + x] {
                    let y0 = y.saturating_sub(2);
                    let y1 = (y + 2).min(effective_sh.saturating_sub(1));
                    let x0 = x.saturating_sub(2);
                    let x1 = (x + 2).min(sw.saturating_sub(1));
                    for ny in y0..=y1 {
                        for nx in x0..=x1 {
                            dilated[ny * sw + nx] = true;
                        }
                    }
                }
            }
        }

        let mut comp_id = vec![0usize; len];
        let mut comp_sizes: Vec<usize> = vec![0];
        let mut current_id = 0usize;
        let mut q = std::collections::VecDeque::new();

        for start_idx in 0..(effective_sh * sw) {
            if dilated[start_idx] && comp_id[start_idx] == 0 {
                current_id += 1;
                comp_id[start_idx] = current_id;
                q.push_back(start_idx);
                let mut count = 0usize;
                while let Some(idx) = q.pop_front() {
                    if mask[idx] {
                        count += 1;
                    }
                    let cx = idx % sw;
                    let cy = idx / sw;
                    for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = cx as i32 + dx;
                            let ny = cy as i32 + dy;
                            if nx >= 0 && nx < sw as i32 && ny >= 0 && ny < effective_sh as i32 {
                                let nidx = ny as usize * sw + nx as usize;
                                if dilated[nidx] && comp_id[nidx] == 0 {
                                    comp_id[nidx] = current_id;
                                    q.push_back(nidx);
                                }
                            }
                        }
                    }
                }
                comp_sizes.push(count);
            }
        }

        if current_id > 1 {
            let mut best_comp = 1usize;
            let mut best_size = 0usize;
            for (cid, &sz) in comp_sizes.iter().enumerate().skip(1) {
                if sz > best_size {
                    best_size = sz;
                    best_comp = cid;
                }
            }
            for i in 0..len {
                if comp_id[i] != best_comp {
                    mask[i] = false;
                }
            }
        }

        // Also check for vertical 2-panel split via horizontal row valley
        let mut y_min = effective_sh;
        let mut y_max = 0usize;
        let mut row_cnt = vec![0usize; effective_sh];
        let mut total_fg = 0usize;
        for y in 0..effective_sh {
            let mut cnt = 0usize;
            for x in 0..sw {
                if mask[y * sw + x] {
                    cnt += 1;
                }
            }
            row_cnt[y] = cnt;
            total_fg += cnt;
            if cnt > 0 {
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }

        if y_max > y_min + 20 && total_fg > 0 {
            let span_h = y_max - y_min + 1;
            let search_y0 = y_min + span_h / 4;
            let search_y1 = y_max.saturating_sub(span_h / 4);
            let peak_row = row_cnt.iter().copied().max().unwrap_or(1).max(1);
            if search_y1 > search_y0 {
                let mut min_valley = usize::MAX;
                let mut valley_y = search_y0;
                for (y, &cnt) in row_cnt.iter().enumerate().take(search_y1 + 1).skip(search_y0) {
                    if cnt < min_valley {
                        min_valley = cnt;
                        valley_y = y;
                    }
                }
                if min_valley * 16 <= peak_row {
                    let top_mass: usize = row_cnt[y_min..valley_y].iter().sum();
                    let bot_mass: usize = row_cnt[(valley_y + 1)..=y_max].iter().sum();
                    if top_mass * 5 >= total_fg && bot_mass * 5 >= total_fg {
                        if top_mass >= bot_mass {
                            for y in valley_y..sh {
                                for x in 0..sw {
                                    mask[y * sw + x] = false;
                                }
                            }
                        } else {
                            for y in 0..=valley_y {
                                for x in 0..sw {
                                    mask[y * sw + x] = false;
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    let mut fg = vec![false; len];

    if is_vehicle && chroma_count * 80 >= effective_sh * sw {
        // CHROMA-ANCHORED VEHICLE ISOLATION (eliminates all gray studio walls, arches, floor stripes & watermarks)
        isolate_primary_cluster(&mut chroma_mask);

        let mut cx0 = sw;
        let mut cy0 = effective_sh;
        let mut cx1 = 0usize;
        let mut cy1 = 0usize;
        for y in 0..effective_sh {
            for x in 0..sw {
                if chroma_mask[y * sw + x] {
                    cx0 = cx0.min(x);
                    cy0 = cy0.min(y);
                    cx1 = cx1.max(x + 1);
                    cy1 = cy1.max(y + 1);
                }
            }
        }

        if cx0 < cx1 && cy0 < cy1 {
            let ch_w = (cx1 - cx0).max(1);
            let ch_h = (cy1 - cy0).max(1);
            // Allow vertical extension for roofline above and rubber tires below painted body
            let box_x0 = cx0.saturating_sub(4);
            let box_x1 = (cx1 + 4).min(sw);
            let box_y0 = cy0.saturating_sub(ch_h / 6);
            let box_y1 = (cy1 + ch_h / 7).min(effective_sh);

            // Sample local studio background along the top edge `box_y0` for each column `x`,
            // and along the left/right edges `box_x0` / `box_x1 - 1` for each row `y`.
            let mut top_bg_rgb = vec![(0.75f32, 0.75f32, 0.75f32); sw];
            let mut top_bg_lum = vec![0.75f32; sw];
            let ref_y = box_y0.min(effective_sh.saturating_sub(1));
            for x in 0..sw {
                let x_lo = x.saturating_sub(3);
                let x_hi = (x + 3).min(sw.saturating_sub(1));
                let mut sr = 0.0f32;
                let mut sg = 0.0f32;
                let mut sb = 0.0f32;
                let mut cnt = 0.0f32;
                for nx in x_lo..=x_hi {
                    let (r, g, b) = get_rgb(nx, ref_y);
                    sr += r;
                    sg += g;
                    sb += b;
                    cnt += 1.0;
                }
                let mr = sr / cnt;
                let mg = sg / cnt;
                let mb = sb / cnt;
                top_bg_rgb[x] = (mr, mg, mb);
                top_bg_lum[x] = 0.299 * mr + 0.587 * mg + 0.114 * mb;
            }

            // Build `solid_car`: painted body (`chroma_mask`) + dark cabin glass, pillars, grille & tires
            // that are clearly darker than the local studio backdrop above column `x`.
            let mut solid_car = chroma_mask.clone();
            let rocker_y = cy1.saturating_sub(ch_h / 7);
            for y in box_y0..box_y1 {
                for (x, &t_lum) in top_bg_lum.iter().enumerate().take(cx1).skip(cx0) {
                    let idx = y * sw + x;
                    if solid_car[idx] {
                        continue;
                    }
                    let (r, g, b) = get_rgb(x, y);
                    let p_lum = 0.299 * r + 0.587 * g + 0.114 * b;
                    if y >= rocker_y {
                        // Below the rocker panel: only keep dark rubber tires and under-chassis shadow
                        if p_lum < 0.24 && x > cx0 + 4 && x + 4 < cx1 {
                            solid_car[idx] = true;
                        }
                    } else if p_lum + 0.14 < t_lum && p_lum < 0.34 {
                        // Dark tinted windshield, side windows, black roof trim, grille, wheel wells
                        solid_car[idx] = true;
                    }
                }
            }
            // Keep only dark pixels attached to the primary car cluster
            isolate_primary_cluster(&mut solid_car);

            // Protect the sloped front windshield / rear window across any concave valley in the upper contour
            // between the painted hood/deck and the cabin roof peak.
            let mut col_top = vec![usize::MAX; sw];
            let mut col_bot = vec![0usize; sw];
            let mut peak_x = (cx0 + cx1) / 2;
            let mut peak_y = effective_sh;
            for x in cx0..cx1 {
                for y in box_y0..box_y1 {
                    if solid_car[y * sw + x] {
                        if y < col_top[x] {
                            col_top[x] = y;
                        }
                        if y > col_bot[x] {
                            col_bot[x] = y;
                        }
                    }
                }
                if col_top[x] < peak_y {
                    peak_y = col_top[x];
                    peak_x = x;
                }
            }

            let mut cabin_shield = vec![false; len];
            if peak_y < effective_sh && ch_w > 16 {
                // Bridge valleys on the left side of the roof peak (e.g. front windshield between hood and roof)
                let mut x = cx0;
                let mut run_min_y = col_top[cx0];
                let mut run_min_x = cx0;
                while x <= peak_x {
                    let y = col_top[x];
                    if y <= run_min_y {
                        run_min_y = y;
                        run_min_x = x;
                        x += 1;
                    } else if y > run_min_y + 2 && run_min_y < effective_sh {
                        // Entered a concave valley after `run_min_x`; find where contour climbs back to or above `run_min_y`
                        let mut x_end = x;
                        while x_end < peak_x && col_top[x_end] > run_min_y {
                            x_end += 1;
                        }
                        // Advance `x_end` along the continuous rising A-pillar slope toward the roof header
                        while x_end < peak_x && col_top[x_end + 1] < effective_sh && col_top[x_end + 1] <= col_top[x_end] + 1 && (x_end - run_min_x) < ch_w / 2
                        {
                            x_end += 1;
                        }
                        let y1 = run_min_y as f32;
                        let y2 = col_top[x_end].min(run_min_y) as f32;
                        let span = (x_end.saturating_sub(run_min_x)).max(1) as f32;
                        for kx in run_min_x..=x_end {
                            let t = (kx - run_min_x) as f32 / span;
                            let chord_y = (y1 + t * (y2 - y1)).round() as usize;
                            let bot_y = col_bot[kx].min(box_y1.saturating_sub(1));
                            if chord_y < bot_y {
                                for ky in chord_y..=bot_y {
                                    cabin_shield[ky * sw + kx] = true;
                                }
                            }
                        }
                        run_min_y = col_top[x_end].min(run_min_y);
                        run_min_x = x_end;
                        x = x_end + 1;
                    } else {
                        x += 1;
                    }
                }

                // Bridge valleys on the right side of the roof peak (e.g. rear window between roof and rear deck)
                let mut rx = cx1.saturating_sub(1);
                let mut r_min_y = col_top[rx];
                let mut r_min_x = rx;
                while rx >= peak_x {
                    let y = col_top[rx];
                    if y <= r_min_y {
                        r_min_y = y;
                        r_min_x = rx;
                        if rx == peak_x {
                            break;
                        }
                        rx -= 1;
                    } else if y > r_min_y + 2 && r_min_y < effective_sh {
                        let mut x_end = rx;
                        while x_end > peak_x && col_top[x_end] > r_min_y {
                            x_end -= 1;
                        }
                        while x_end > peak_x && col_top[x_end - 1] < effective_sh && col_top[x_end - 1] <= col_top[x_end] + 1 && (r_min_x - x_end) < ch_w / 2 {
                            x_end -= 1;
                        }
                        let y1 = r_min_y as f32;
                        let y2 = col_top[x_end].min(r_min_y) as f32;
                        let span = (r_min_x.saturating_sub(x_end)).max(1) as f32;
                        for kx in x_end..=r_min_x {
                            let t = (r_min_x - kx) as f32 / span;
                            let chord_y = (y1 + t * (y2 - y1)).round() as usize;
                            let bot_y = col_bot[kx].min(box_y1.saturating_sub(1));
                            if chord_y < bot_y {
                                for ky in chord_y..=bot_y {
                                    cabin_shield[ky * sw + kx] = true;
                                }
                            }
                        }
                        r_min_y = col_top[x_end].min(r_min_y);
                        r_min_x = x_end;
                        if x_end == peak_x {
                            break;
                        }
                        rx = x_end - 1;
                    } else {
                        if rx == peak_x {
                            break;
                        }
                        rx -= 1;
                    }
                }
            }

            // Initialize candidate foreground inside `[box_x0..box_x1, box_y0..box_y1]`
            for y in box_y0..box_y1 {
                for x in box_x0..box_x1 {
                    let idx = y * sw + x;
                    if y >= rocker_y {
                        fg[idx] = solid_car[idx];
                    } else {
                        fg[idx] = true;
                    }
                }
            }

            // Edge-aware flood-fill inward from the top, left, and right boundaries of `[box_x0..box_x1, box_y0..rocker_y]`
            // to strip all studio wall above the hood, above the roof, and around the bumpers without crossing into the car.
            let mut box_bg = vec![false; len];
            let mut q = std::collections::VecDeque::new();
            let can_seed_bg = |x: usize, y: usize| -> bool {
                let idx = y * sw + x;
                !solid_car[idx] && !cabin_shield[idx]
            };

            for x in box_x0..box_x1 {
                if can_seed_bg(x, box_y0) {
                    box_bg[box_y0 * sw + x] = true;
                    q.push_back((x, box_y0));
                }
            }
            for y in box_y0..rocker_y {
                if can_seed_bg(box_x0, y) && !box_bg[y * sw + box_x0] {
                    box_bg[y * sw + box_x0] = true;
                    q.push_back((box_x0, y));
                }
                let rx = box_x1.saturating_sub(1);
                if can_seed_bg(rx, y) && !box_bg[y * sw + rx] {
                    box_bg[y * sw + rx] = true;
                    q.push_back((rx, y));
                }
            }

            while let Some((cx, cy)) = q.pop_front() {
                let (cr, cg, cb) = get_rgb(cx, cy);
                let c_lum = 0.299 * cr + 0.587 * cg + 0.114 * cb;
                for (nx, ny) in [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)] {
                    if nx >= box_x0 && nx < box_x1 && ny >= box_y0 && ny < rocker_y {
                        let nidx = ny * sw + nx;
                        if box_bg[nidx] || solid_car[nidx] || cabin_shield[nidx] {
                            continue;
                        }
                        let (nr, ng, nb) = get_rgb(nx, ny);
                        let n_sat = nr.max(ng).max(nb) - nr.min(ng).min(nb);
                        let n_lum = 0.299 * nr + 0.587 * ng + 0.114 * nb;

                        // Step continuity check: stop at sharp edges unless very close to column top background
                        let sdr = nr - cr;
                        let sdg = ng - cg;
                        let sdb = nb - cb;
                        let step_sq = sdr * sdr + sdg * sdg + sdb * sdb;
                        let lum_step = (n_lum - c_lum).abs();

                        let (tr, tg, tb) = top_bg_rgb[nx];
                        let t_dist_sq = (nr - tr) * (nr - tr) + (ng - tg) * (ng - tg) + (nb - tb) * (nb - tb);
                        let (rr, rg, rb) = row_bg_rgb[ny];
                        let r_dist_sq = (nr - rr) * (nr - rr) + (ng - rg) * (ng - rg) + (nb - rb) * (nb - rb);
                        let min_bg_dist_sq = t_dist_sq.min(r_dist_sq);

                        let is_smooth_studio = n_sat < 0.115
                            && n_lum + 0.13 >= top_bg_lum[nx]
                            && ((step_sq <= 0.055 * 0.055 && lum_step <= 0.038 && min_bg_dist_sq <= 0.22 * 0.22) || min_bg_dist_sq <= 0.11 * 0.11);

                        if is_smooth_studio {
                            box_bg[nidx] = true;
                            q.push_back((nx, ny));
                        }
                    }
                }
            }

            for y in box_y0..rocker_y {
                for x in box_x0..box_x1 {
                    let idx = y * sw + x;
                    if box_bg[idx] {
                        fg[idx] = false;
                    }
                }
            }
        }
    }

    // General subject & achromatic fallback: outer-border flood-fill that protects saturated subject pixels (`chroma_mask`)
    // AND bright white/dark subject panels (e.g. white hexagons & black pentagons of a soccer ball, white fur, silver metal)
    if !fg.iter().any(|&b| b) {
        let max_dist_sq = 0.095 * 0.095;
        let max_step_sq = 0.028 * 0.028;
        let mut col_top_rgb = vec![(0.8f32, 0.8f32, 0.8f32); sw];
        let mut col_top_lum = vec![0.8f32; sw];
        for x in 0..sw {
            let (tr, tg, tb) = get_rgb(x, 0);
            col_top_rgb[x] = (tr, tg, tb);
            col_top_lum[x] = 0.299 * tr + 0.587 * tg + 0.114 * tb;
        }
        let mut bg_visited = vec![false; len];
        let mut queue = std::collections::VecDeque::new();

        for y in effective_sh..sh {
            for x in 0..sw {
                bg_visited[y * sw + x] = true;
            }
        }

        let matches_row_bg = |x: usize, y: usize| -> bool {
            let idx = y * sw + x;
            if chroma_mask[idx] {
                return false;
            }
            let (r, g, b) = get_rgb(x, y);
            let p_sat = r.max(g).max(b) - r.min(g).min(b);
            if p_sat > 0.09 {
                return false;
            }
            let p_lum = 0.299 * r + 0.587 * g + 0.114 * b;
            let (br, bg_c, bb) = row_bg_rgb[y];
            let r_lum = row_bg_lum[y];
            let row_ok = (p_lum - r_lum).abs() <= 0.085 && {
                let dr = r - br;
                let dg = g - bg_c;
                let db = b - bb;
                dr * dr + dg * dg + db * db <= max_dist_sq
            };
            if row_ok {
                return true;
            }
            if !close_convex_ball && y < (effective_sh * 65) / 100 {
                let (tr, tg, tb) = col_top_rgb[x];
                let t_lum = col_top_lum[x];
                if (p_lum - t_lum).abs() <= 0.085 {
                    let dr = r - tr;
                    let dg = g - tg;
                    let db = b - tb;
                    if dr * dr + dg * dg + db * db <= max_dist_sq {
                        return true;
                    }
                }
            }
            false
        };

        for x in 0..sw {
            if matches_row_bg(x, 0) {
                bg_visited[x] = true;
                queue.push_back((x, 0));
            }
            let by = effective_sh.saturating_sub(1);
            let b_idx = by * sw + x;
            if matches_row_bg(x, by) && !bg_visited[b_idx] {
                bg_visited[b_idx] = true;
                queue.push_back((x, by));
            }
        }
        for y in 0..effective_sh {
            let l_idx = y * sw;
            if matches_row_bg(0, y) && !bg_visited[l_idx] {
                bg_visited[l_idx] = true;
                queue.push_back((0, y));
            }
            let rx = sw.saturating_sub(1);
            let r_idx = y * sw + rx;
            if matches_row_bg(rx, y) && !bg_visited[r_idx] {
                bg_visited[r_idx] = true;
                queue.push_back((rx, y));
            }
        }

        while let Some((cx, cy)) = queue.pop_front() {
            let (cr, cg, cb) = get_rgb(cx, cy);
            for (nx, ny) in [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)] {
                if nx < sw && ny < effective_sh {
                    let nidx = ny * sw + nx;
                    if !bg_visited[nidx] && matches_row_bg(nx, ny) {
                        let (nr, ng, nb) = get_rgb(nx, ny);
                        let sdr = nr - cr;
                        let sdg = ng - cg;
                        let sdb = nb - cb;
                        if sdr * sdr + sdg * sdg + sdb * sdb <= max_step_sq {
                            bg_visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
        }

        // Exclude flat achromatic gray cast shadows on the studio floor and bottom-right corner badges
        let shadow_y0 = (effective_sh * 85) / 100;
        let watermark_x0 = (sw * 66) / 100;
        let watermark_y0 = sh.saturating_sub(46);
        for (y, &r_lum) in row_bg_lum.iter().enumerate().take(effective_sh) {
            for x in 0..sw {
                let idx = y * sw + x;
                if !bg_visited[idx] {
                    let (r, g, b) = get_rgb(x, y);
                    let p_sat = r.max(g).max(b) - r.min(g).min(b);
                    let p_lum = 0.299 * r + 0.587 * g + 0.114 * b;
                    let is_corner_watermark = sh >= 384 && sw >= 384 && x >= watermark_x0 && y >= watermark_y0 && !chroma_mask[idx];
                    let is_floor_shadow =
                        (is_vehicle || !close_convex_ball) && y >= shadow_y0 && !chroma_mask[idx] && p_sat < 0.06 && p_lum > 0.30 && p_lum + 0.04 < r_lum;
                    if !is_floor_shadow && !is_corner_watermark {
                        fg[idx] = true;
                    }
                }
            }
        }

        // Bridge multi-panel interior intervals (up to `sw / 5` pixels, e.g. white hexagons between black pentagons on a soccer ball)
        // ONLY when `close_convex_ball` is active so open-frame vehicles like motorcycles (`xe máy`) and bicycles (`xe đạp`)
        // keep clean transparent space between their front and rear wheels and under the frame.
        if close_convex_ball {
            let max_bridge = (sw / 5).max(12);
            let mut strong_anchor = vec![false; len];
            for (y, &r_lum) in row_bg_lum.iter().enumerate().take(effective_sh) {
                for x in 0..sw {
                    let idx = y * sw + x;
                    if fg[idx] {
                        if chroma_mask[idx] {
                            strong_anchor[idx] = true;
                        } else {
                            let (r, g, b) = get_rgb(x, y);
                            let p_lum = 0.299 * r + 0.587 * g + 0.114 * b;
                            if (p_lum - r_lum).abs() > 0.30 {
                                strong_anchor[idx] = true;
                            }
                        }
                    }
                }
            }

            let margin_x = sw / 10;
            let margin_y = effective_sh / 10;
            for y in margin_y..effective_sh.saturating_sub(margin_y) {
                let mut prev_anchor: Option<usize> = None;
                for x in margin_x..sw.saturating_sub(margin_x) {
                    if strong_anchor[y * sw + x] {
                        if let Some(px) = prev_anchor
                            && x > px + 1
                            && x - px <= max_bridge
                        {
                            for bx in (px + 1)..x {
                                fg[y * sw + bx] = true;
                            }
                        }
                        prev_anchor = Some(x);
                    }
                }
            }
            for x in margin_x..sw.saturating_sub(margin_x) {
                let mut prev_anchor: Option<usize> = None;
                for y in margin_y..effective_sh.saturating_sub(margin_y) {
                    if strong_anchor[y * sw + x] {
                        if let Some(py) = prev_anchor
                            && y > py + 1
                            && y - py <= max_bridge
                        {
                            for by in (py + 1)..y {
                                fg[by * sw + x] = true;
                            }
                        }
                        prev_anchor = Some(y);
                    }
                }
            }
        }
    }

    // Isolate primary connected cluster & remove any secondary panel or detached specks
    isolate_primary_cluster(&mut fg);

    // For enclosed cars, close wheel rims, headlights, and side windows vertically sandwiched BELOW painted body (`chroma_mask`)
    // and ABOVE the bottom of the car/tires (`fg`) in the same column `x`.
    if is_vehicle {
        for x in 0..sw {
            let mut c_top = usize::MAX;
            let mut f_bot = 0usize;
            for y in 0..effective_sh {
                let idx = y * sw + x;
                if chroma_mask[idx] && y < c_top {
                    c_top = y;
                }
                if fg[idx] && y > f_bot {
                    f_bot = y;
                }
            }
            if c_top < f_bot {
                for y in (c_top + 1)..f_bot {
                    fg[y * sw + x] = true;
                }
            }
        }
    } else if close_convex_ball {
        // For general subjects (e.g. a soccer ball with white hexagons inside a circular rim):
        // close any interior white/gray panels that lie BOTH within column span `y_top[x]..=y_bot[x]`
        // AND within row span `x_left[y]..=x_right[y]` of the isolated primary cluster.
        let mut y_top = vec![usize::MAX; sw];
        let mut y_bot = vec![0usize; sw];
        let mut x_left = vec![usize::MAX; effective_sh];
        let mut x_right = vec![0usize; effective_sh];
        let mut bx0 = sw;
        let mut bx1 = 0usize;
        let mut by0 = effective_sh;
        let mut by1 = 0usize;
        for y in 0..effective_sh {
            for x in 0..sw {
                if fg[y * sw + x] {
                    if y < y_top[x] {
                        y_top[x] = y;
                    }
                    if y > y_bot[x] {
                        y_bot[x] = y;
                    }
                    if x < x_left[y] {
                        x_left[y] = x;
                    }
                    if x > x_right[y] {
                        x_right[y] = x;
                    }
                    bx0 = bx0.min(x);
                    bx1 = bx1.max(x + 1);
                    by0 = by0.min(y);
                    by1 = by1.max(y + 1);
                }
            }
        }
        for y in 0..effective_sh {
            let xl = x_left[y];
            let xr = x_right[y];
            if xl < xr {
                for x in xl..=xr {
                    if y >= y_top[x] && y <= y_bot[x] {
                        fg[y * sw + x] = true;
                    }
                }
            }
        }

        // If the isolated subject is compact (e.g. soccer ball, basketball, globe, apple, emblem; aspect ratio 0.65..1.50),
        // complete any concave white side panels (`8 o'clock` / `4 o'clock` hexagons between upper and lower black pentagons)
        // using the 2D monotone convex hull (`left_pts` and `right_pts`) of the primary cluster.
        if bx1 > bx0 + 20 && by1 > by0 + 20 {
            let bw = bx1 - bx0;
            let bh = by1 - by0;
            if bw * 20 >= bh * 13 && bh * 20 >= bw * 13 {
                let mut left_pts: Vec<(f32, f32)> = Vec::with_capacity(bh);
                let mut right_pts: Vec<(f32, f32)> = Vec::with_capacity(bh);
                for y in by0..by1 {
                    let xl = x_left[y];
                    let xr = x_right[y];
                    if xl <= xr {
                        let yf = y as f32;
                        let xlf = xl as f32;
                        while left_pts.len() >= 2 {
                            let (y0, x0) = left_pts[left_pts.len() - 2];
                            let (y1, x1) = left_pts[left_pts.len() - 1];
                            if (x1 - x0) * (yf - y0) > (xlf - x0) * (y1 - y0) {
                                left_pts.pop();
                            } else {
                                break;
                            }
                        }
                        left_pts.push((yf, xlf));

                        let xrf = xr as f32;
                        while right_pts.len() >= 2 {
                            let (y0, x0) = right_pts[right_pts.len() - 2];
                            let (y1, x1) = right_pts[right_pts.len() - 1];
                            if (x1 - x0) * (yf - y0) < (xrf - x0) * (y1 - y0) {
                                right_pts.pop();
                            } else {
                                break;
                            }
                        }
                        right_pts.push((yf, xrf));
                    }
                }

                if left_pts.len() >= 2 && right_pts.len() >= 2 {
                    let interp_hull = |pts: &[(f32, f32)], yf: f32| -> f32 {
                        if yf <= pts[0].0 {
                            return pts[0].1;
                        }
                        for seg in pts.windows(2) {
                            let (y0, x0) = seg[0];
                            let (y1, x1) = seg[1];
                            if yf <= y1 {
                                let dy = (y1 - y0).max(1.0);
                                return x0 + (x1 - x0) * ((yf - y0) / dy);
                            }
                        }
                        pts.last().map(|p| p.1).unwrap_or(0.0)
                    };

                    for y in by0..by1 {
                        let yf = y as f32;
                        let h_xl = (interp_hull(&left_pts, yf).round() as usize).clamp(bx0, sw.saturating_sub(1));
                        let h_xr = (interp_hull(&right_pts, yf).round() as usize).clamp(bx0, sw.saturating_sub(1));
                        if h_xl <= h_xr {
                            for x in h_xl..=h_xr {
                                fg[y * sw + x] = true;
                            }
                        }
                    }
                }
            }
        }
    }

    // Topological interior hole closing: flood-fill exterior background from the 4 borders of `[0..sw, 0..effective_sh]`.
    // Any `!fg` pixel that cannot reach the image border (e.g. bright reflection inside a window or wheel rim) is an interior hole.
    let mut exterior = vec![false; len];
    let mut ext_q = std::collections::VecDeque::new();
    for x in 0..sw {
        if !fg[x] {
            exterior[x] = true;
            ext_q.push_back((x, 0usize));
        }
        let by = effective_sh.saturating_sub(1);
        let b_idx = by * sw + x;
        if !fg[b_idx] && !exterior[b_idx] {
            exterior[b_idx] = true;
            ext_q.push_back((x, by));
        }
    }
    for y in 0..effective_sh {
        let l_idx = y * sw;
        if !fg[l_idx] && !exterior[l_idx] {
            exterior[l_idx] = true;
            ext_q.push_back((0usize, y));
        }
        let rx = sw.saturating_sub(1);
        let r_idx = y * sw + rx;
        if !fg[r_idx] && !exterior[r_idx] {
            exterior[r_idx] = true;
            ext_q.push_back((rx, y));
        }
    }
    while let Some((cx, cy)) = ext_q.pop_front() {
        for (nx, ny) in [(cx.wrapping_sub(1), cy), (cx + 1, cy), (cx, cy.wrapping_sub(1)), (cx, cy + 1)] {
            if nx < sw && ny < effective_sh {
                let nidx = ny * sw + nx;
                if !fg[nidx] && !exterior[nidx] {
                    exterior[nidx] = true;
                    ext_q.push_back((nx, ny));
                }
            }
        }
    }
    for i in 0..(effective_sh * sw) {
        if !exterior[i] {
            fg[i] = true;
        }
    }

    // Compute tight bounding box of the isolated primary subject & feathered alpha mask
    let mut fg_x0 = sw;
    let mut fg_y0 = sh;
    let mut fg_x1 = 0usize;
    let mut fg_y1 = 0usize;
    let mut alpha = vec![0.0f32; len];

    for y in 0..effective_sh {
        for x in 0..sw {
            let idx = y * sw + x;
            if fg[idx] {
                fg_x0 = fg_x0.min(x);
                fg_y0 = fg_y0.min(y);
                fg_x1 = fg_x1.max(x + 1);
                fg_y1 = fg_y1.max(y + 1);

                let mut near_bg = false;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx >= 0 && nx < sw as i32 && ny >= 0 && ny < effective_sh as i32 {
                            let nidx = ny as usize * sw + nx as usize;
                            if !fg[nidx] {
                                near_bg = true;
                                break;
                            }
                        }
                    }
                    if near_bg {
                        break;
                    }
                }
                alpha[idx] = if near_bg { 0.72 } else { 1.0 };
            }
        }
    }

    if fg_x0 >= fg_x1 || fg_y0 >= fg_y1 {
        return (vec![1.0; len], (0, 0, sw, sh));
    }

    (alpha, (fg_x0, fg_y0, fg_x1, fg_y1))
}

/// Detects and removes outer white/gray/black borders as well as any horizontal or vertical
/// 2-panel split-screen divider bars in non-isolated scene/panel generations, returning
/// the clean single-frame crop rectangle `(x0, y0, x1, y1)`.
#[cfg(not(target_arch = "wasm32"))]
fn sanitize_scene_crop_bounds(sw: usize, sh: usize, samples: &[f32], ch: usize) -> (usize, usize, usize, usize) {
    if sw < 16 || sh < 16 || samples.len() < sw * sh * ch {
        return (0, 0, sw.max(1), sh.max(1));
    }

    let get_rgb = |x: usize, y: usize| -> (f32, f32, f32) {
        let idx = (y * sw + x) * ch;
        let r = samples.get(idx).copied().unwrap_or(0.0);
        let g = samples.get(idx + 1).copied().unwrap_or(0.0);
        let b = samples.get(idx + 2).copied().unwrap_or(0.0);
        (r, g, b)
    };

    let mut x0 = 0usize;
    let mut y0 = 0usize;
    let mut x1 = sw;
    let mut y1 = sh;

    let row_stats = |y: usize, rx0: usize, rx1: usize| -> (f32, f32) {
        let span = rx1.saturating_sub(rx0).max(1) as f32;
        let mut sr = 0.0f32;
        let mut sg = 0.0f32;
        let mut sb = 0.0f32;
        for x in rx0..rx1 {
            let (r, g, b) = get_rgb(x, y);
            sr += r;
            sg += g;
            sb += b;
        }
        let mr = sr / span;
        let mg = sg / span;
        let mb = sb / span;
        let lum = 0.299 * mr + 0.587 * mg + 0.114 * mb;
        let mut dev = 0.0f32;
        for x in rx0..rx1 {
            let (r, g, b) = get_rgb(x, y);
            dev += (r - mr).abs() + (g - mg).abs() + (b - mb).abs();
        }
        let spread = dev / (span * 3.0);
        (lum, spread)
    };

    let col_stats = |x: usize, ry0: usize, ry1: usize| -> (f32, f32) {
        let span = ry1.saturating_sub(ry0).max(1) as f32;
        let mut sr = 0.0f32;
        let mut sg = 0.0f32;
        let mut sb = 0.0f32;
        for y in ry0..ry1 {
            let (r, g, b) = get_rgb(x, y);
            sr += r;
            sg += g;
            sb += b;
        }
        let mr = sr / span;
        let mg = sg / span;
        let mb = sb / span;
        let lum = 0.299 * mr + 0.587 * mg + 0.114 * mb;
        let mut dev = 0.0f32;
        for y in ry0..ry1 {
            let (r, g, b) = get_rgb(x, y);
            dev += (r - mr).abs() + (g - mg).abs() + (b - mb).abs();
        }
        let spread = dev / (span * 3.0);
        (lum, spread)
    };

    // 1. Trim uniform outer pure-white borders (up to 15% on each side)
    let max_trim_y = sh / 7;
    while y0 < max_trim_y && y0 + 16 < y1 {
        let (lum, spread) = row_stats(y0, x0, x1);
        if spread < 0.020 && lum > 0.90 {
            y0 += 1;
        } else {
            break;
        }
    }
    let min_y1 = y1.saturating_sub(max_trim_y);
    while y1 > min_y1 && y1 > y0 + 16 {
        let (lum, spread) = row_stats(y1 - 1, x0, x1);
        if spread < 0.020 && lum > 0.90 {
            y1 -= 1;
        } else {
            break;
        }
    }
    let max_trim_x = sw / 7;
    while x0 < max_trim_x && x0 + 16 < x1 {
        let (lum, spread) = col_stats(x0, y0, y1);
        if spread < 0.020 && lum > 0.90 {
            x0 += 1;
        } else {
            break;
        }
    }
    let min_x1 = x1.saturating_sub(max_trim_x);
    while x1 > min_x1 && x1 > x0 + 16 {
        let (lum, spread) = col_stats(x1 - 1, y0, y1);
        if spread < 0.020 && lum > 0.90 {
            x1 -= 1;
        } else {
            break;
        }
    }

    // 2. Detect horizontal 2-panel split-screen white paper gutter across the middle [25%..75%] of height
    // (Never trigger on dark stadium grandstands, night skies, or natural shadows!)
    let cur_h = y1.saturating_sub(y0);
    if cur_h >= 64 {
        let mut row_lums = vec![0.0f32; y1];
        let mut row_spreads = vec![0.0f32; y1];
        for y in y0..y1 {
            let (l, sp) = row_stats(y, x0, x1);
            row_lums[y] = l;
            row_spreads[y] = sp;
        }

        let search_y0 = y0 + cur_h / 4;
        let search_y1 = y1.saturating_sub(cur_h / 4);
        let is_div_row = |y: usize| -> bool { row_lums[y] > 0.90 && row_spreads[y] < 0.022 };

        let mut div_band: Option<(usize, usize)> = None;
        let mut y = search_y0;
        while y < search_y1 {
            if is_div_row(y) {
                let b0 = y;
                while y < search_y1 && is_div_row(y) {
                    y += 1;
                }
                let b1 = y;
                // Must be at least 3 rows of pure flat white gutter between two textured panels
                let top_sp: f32 = row_spreads[y0..b0].iter().sum::<f32>() / (b0.saturating_sub(y0).max(1) as f32);
                let bot_sp: f32 = row_spreads[b1..y1].iter().sum::<f32>() / (y1.saturating_sub(b1).max(1) as f32);
                if b1 >= b0 + 3 && top_sp > 0.05 && bot_sp > 0.05 {
                    div_band = Some((b0, b1));
                    break;
                }
            } else {
                y += 1;
            }
        }

        if let Some((b0, b1)) = div_band {
            let top_h = b0.saturating_sub(y0);
            let bot_h = y1.saturating_sub(b1);
            if top_h >= bot_h {
                y1 = b0;
                while y1 > y0 + 16 && row_spreads[y1 - 1] < 0.030 && row_lums[y1 - 1] > 0.85 {
                    y1 -= 1;
                }
            } else {
                y0 = b1;
                while y0 + 16 < y1 && row_spreads[y0] < 0.030 && row_lums[y0] > 0.85 {
                    y0 += 1;
                }
            }
        }
    }

    // 3. Detect vertical 2-panel split-screen white paper gutter across the middle [25%..75%] of width
    let cur_w = x1.saturating_sub(x0);
    if cur_w >= 64 {
        let mut col_lums = vec![0.0f32; x1];
        let mut col_spreads = vec![0.0f32; x1];
        for x in x0..x1 {
            let (l, sp) = col_stats(x, y0, y1);
            col_lums[x] = l;
            col_spreads[x] = sp;
        }

        let search_x0 = x0 + cur_w / 4;
        let search_x1 = x1.saturating_sub(cur_w / 4);
        let is_div_col = |x: usize| -> bool { col_lums[x] > 0.90 && col_spreads[x] < 0.022 };

        let mut div_band: Option<(usize, usize)> = None;
        let mut x = search_x0;
        while x < search_x1 {
            if is_div_col(x) {
                let b0 = x;
                while x < search_x1 && is_div_col(x) {
                    x += 1;
                }
                let b1 = x;
                let left_sp: f32 = col_spreads[x0..b0].iter().sum::<f32>() / (b0.saturating_sub(x0).max(1) as f32);
                let right_sp: f32 = col_spreads[b1..x1].iter().sum::<f32>() / (x1.saturating_sub(b1).max(1) as f32);
                if b1 >= b0 + 3 && left_sp > 0.05 && right_sp > 0.05 {
                    div_band = Some((b0, b1));
                    break;
                }
            } else {
                x += 1;
            }
        }

        if let Some((b0, b1)) = div_band {
            let left_w = b0.saturating_sub(x0);
            let right_w = x1.saturating_sub(b1);
            if left_w >= right_w {
                x1 = b0;
                while x1 > x0 + 16 && col_spreads[x1 - 1] < 0.030 && col_lums[x1 - 1] > 0.85 {
                    x1 -= 1;
                }
            } else {
                x0 = b1;
                while x0 + 16 < x1 && col_spreads[x0] < 0.030 && col_lums[x0] > 0.85 {
                    x0 += 1;
                }
            }
        }
    }

    (x0, y0, x1.max(x0 + 2), y1.max(y0 + 2))
}

/// Encodes normalized f32 RGB/RGBA canvas pixels into PNG bytes for local SD WebUI / ComfyUI img2img.
#[cfg(not(target_arch = "wasm32"))]
fn encode_pixels_to_png(pixels: &[f32], w: usize, h: usize, n_ch: usize) -> std::result::Result<Vec<u8>, String> {
    let mut rgb = Vec::with_capacity(w.saturating_mul(h).saturating_mul(3));
    for px in pixels.chunks_exact(n_ch).take(w.saturating_mul(h)) {
        for c in 0..3 {
            let v = if n_ch == 1 { px[0] } else { px[c.min(n_ch - 1)] };
            rgb.push((v.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
    }
    let img = talos_photoshop_codecs::Image::from_u8(w as u32, h as u32, talos_photoshop_codecs::ChannelLayout::Rgb, rgb)
        .map_err(|e| format!("can't encode init image: {e}"))?;
    talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &Default::default()).map_err(|e| format!("can't encode init PNG: {e}"))
}

/// Encodes a boolean selection hole mask into grayscale PNG bytes (white = edit).
#[cfg(not(target_arch = "wasm32"))]
fn encode_hole_mask_png(hole: &[bool], w: usize, h: usize) -> std::result::Result<Vec<u8>, String> {
    let gray: Vec<u8> = hole.iter().take(w.saturating_mul(h)).map(|&m| if m { 255 } else { 0 }).collect();
    let img = talos_photoshop_codecs::Image::from_u8(w as u32, h as u32, talos_photoshop_codecs::ChannelLayout::Gray, gray)
        .map_err(|e| format!("can't encode mask image: {e}"))?;
    talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &Default::default()).map_err(|e| format!("can't encode mask PNG: {e}"))
}

/// Synthesizes an image variation using a local self-hosted SD WebUI / Forge or ComfyUI server on `127.0.0.1`.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn fetch_local_sd_variation(
    prompt: &str,
    variation_idx: usize,
    seed: u64,
    target_w: usize,
    target_h: usize,
    n_ch: usize,
    init_pixels: Option<&[f32]>,
    window_hole: Option<&[bool]>,
    denoising_strength: f32,
    reference_clause: Option<&str>,
    ref_png: Option<&[u8]>,
    preferred_model: Option<&str>,
    ctx: &crate::jobs::JobCtx,
) -> std::result::Result<(Vec<f32>, &'static str), String> {
    if ctx.cancelled() {
        return Err("cancelled".into());
    }

    let clean = prompt.trim();
    if clean.is_empty() {
        return Err("Prompt is empty".into());
    }

    let vehicle_kind = classify_vehicle_prompt(clean);
    let is_vehicle = vehicle_kind != VehicleCategory::None;
    let is_enclosed_car = vehicle_kind == VehicleCategory::Car;
    let is_ball = is_spherical_ball_prompt(clean);
    let is_subj = is_subject_prompt(clean);
    let is_cutout = is_cutout_requested(clean);
    let is_scene = is_scene_or_contextual_prompt(clean);
    let is_isolated = (is_subj || is_cutout || is_vehicle) && !is_scene;
    let base_effective_prompt = translate_and_enrich_prompt_variation(clean, variation_idx);
    let effective_prompt = match reference_clause {
        Some(clause) if !clause.is_empty() => format!("{base_effective_prompt}, {clause}"),
        _ => base_effective_prompt,
    };

    let (req_w, req_h) = if is_vehicle && is_isolated {
        (768, 512)
    } else if is_isolated {
        (512, 512)
    } else if target_w * 4 >= target_h * 3 {
        let aspect = (target_w as f64 / target_h.max(1) as f64).max(1.5);
        let w = (((512.0 * aspect.clamp(1.5, 1.75)).round() as usize) / 64) * 64;
        (w.clamp(768, 896), 512)
    } else {
        let aspect = target_h as f64 / target_w.max(1) as f64;
        let h = (((512.0 * aspect.clamp(1.25, 1.75)).round() as usize) / 64) * 64;
        (512, h.clamp(640, 896))
    };

    let init_png = match init_pixels {
        Some(px) => Some(encode_pixels_to_png(px, target_w, target_h, n_ch)?),
        None => None,
    };
    let mask_png = match (init_png.as_ref(), window_hole) {
        (Some(_), Some(hole)) if hole.iter().any(|&m| !m) => Some(encode_hole_mask_png(hole, target_w, target_h)?),
        _ => None,
    };

    let negative_prompt =
        "split screen, collage, diptych, two frames, horizontal divider bar, white border, watermark, blurry, deformed, ugly, lowres, text gibberish";
    let (raw_bytes, backend) = crate::local_sd::generate_image(
        &effective_prompt,
        negative_prompt,
        seed,
        req_w,
        req_h,
        init_png.as_deref(),
        mask_png.as_deref(),
        denoising_strength,
        ref_png,
        preferred_model,
        ctx,
    )?;

    let decoded = decode_and_fit_ai_image_bytes(&raw_bytes, target_w, target_h, n_ch, is_isolated, is_enclosed_car, is_ball)?;
    Ok((decoded, backend.as_str()))
}

/// Decodes raw PNG/JPEG/WebP bytes from local AI and resamples into `target_w x target_h x n_ch`
/// using aspect-preserving center-cover (or isolated studio cutout when `is_isolated` is true).
#[cfg(not(target_arch = "wasm32"))]
fn decode_and_fit_ai_image_bytes(
    raw_bytes: &[u8],
    target_w: usize,
    target_h: usize,
    n_ch: usize,
    is_isolated: bool,
    is_enclosed_car: bool,
    close_convex_ball: bool,
) -> std::result::Result<Vec<f32>, String> {
    let img = talos_photoshop_codecs::decode(raw_bytes).map_err(|e| format!("Can't decode AI image: {e}"))?;

    let sw = img.width() as usize;
    let sh = img.height() as usize;
    if sw == 0 || sh == 0 {
        return Err("AI image has empty dimensions".into());
    }

    let layout = img.layout();
    let colours = layout.color_channels();
    let ch = layout.channels();
    let samples = img.to_normalized();

    let at = |x: usize, y: usize, c: usize| -> f32 {
        let x = x.min(sw.saturating_sub(1));
        let y = y.min(sh.saturating_sub(1));
        let c = if colours == 1 { 0 } else { c.min(colours.saturating_sub(1)) };
        samples.get((y * sw + x) * ch + c).copied().unwrap_or(0.0)
    };

    let mut out = vec![1.0f32; target_w * target_h * n_ch];

    if is_isolated {
        let (alpha_mask, (fg_x0, fg_y0, fg_x1, fg_y1)) = compute_studio_alpha_mask_and_bbox_with_mode(sw, sh, &samples, ch, is_enclosed_car, close_convex_ball);
        let at_alpha = |x: usize, y: usize| -> f32 {
            let x = x.min(sw.saturating_sub(1));
            let y = y.min(sh.saturating_sub(1));
            alpha_mask.get(y * sw + x).copied().unwrap_or(1.0)
        };

        let subj_w = (fg_x1.saturating_sub(fg_x0)).max(1);
        let subj_h = (fg_y1.saturating_sub(fg_y0)).max(1);

        // Uniform aspect-fit scaling of the tight subject bounding box with 88% scale factor (6% margin on all 4 sides)
        let scale = ((target_w as f64 / subj_w as f64).min(target_h as f64 / subj_h as f64) * 0.88).max(1e-4);
        let fit_w = ((subj_w as f64 * scale).round() as usize).clamp(1, target_w);
        let fit_h = ((subj_h as f64 * scale).round() as usize).clamp(1, target_h);
        let off_x = (target_w.saturating_sub(fit_w)) / 2;
        let off_y = (target_h.saturating_sub(fit_h)) / 2;

        for j in 0..target_h {
            for i in 0..target_w {
                let dst_offset = (j * target_w + i) * n_ch;
                if i >= off_x && i < off_x + fit_w && j >= off_y && j < off_y + fit_h {
                    let src_fx = fg_x0 as f64 + (i - off_x) as f64 / scale;
                    let src_fy = fg_y0 as f64 + (j - off_y) as f64 / scale;
                    let bx = (src_fx.floor().max(0.0) as usize).min(sw.saturating_sub(2));
                    let by = (src_fy.floor().max(0.0) as usize).min(sh.saturating_sub(2));
                    let tx = (src_fx - bx as f64).clamp(0.0, 1.0) as f32;
                    let ty = (src_fy - by as f64).clamp(0.0, 1.0) as f32;

                    for c in 0..n_ch.min(3) {
                        let v = (at(bx, by, c) * (1.0 - tx) + at(bx + 1, by, c) * tx) * (1.0 - ty)
                            + (at(bx, by + 1, c) * (1.0 - tx) + at(bx + 1, by + 1, c) * tx) * ty;
                        if let Some(d) = out.get_mut(dst_offset + c) {
                            *d = v.clamp(0.0, 1.0);
                        }
                    }
                    if n_ch >= 4
                        && let Some(a) = out.get_mut(dst_offset + 3)
                    {
                        let val_a = (at_alpha(bx, by) * (1.0 - tx) + at_alpha(bx + 1, by) * tx) * (1.0 - ty)
                            + (at_alpha(bx, by + 1) * (1.0 - tx) + at_alpha(bx + 1, by + 1) * tx) * ty;
                        *a = val_a.clamp(0.0, 1.0);
                    }
                } else {
                    for c in 0..n_ch.min(3) {
                        if let Some(d) = out.get_mut(dst_offset + c) {
                            *d = 0.0;
                        }
                    }
                    if n_ch >= 4
                        && let Some(a) = out.get_mut(dst_offset + 3)
                    {
                        *a = 0.0;
                    }
                }
            }
        }
    } else {
        // Full background scene / landscape / panel: sanitize borders & any 2-panel split divider bar,
        // then apply aspect-preserving center-cover scaling to fill target_w x target_h edge-to-edge.
        let (crop_x0, crop_y0, crop_x1, crop_y1) = sanitize_scene_crop_bounds(sw, sh, &samples, ch);
        let cw = (crop_x1.saturating_sub(crop_x0)).max(2) as f64;
        let ch_crop = (crop_y1.saturating_sub(crop_y0)).max(2) as f64;
        let tw = target_w.max(1) as f64;
        let th = target_h.max(1) as f64;

        let cover_scale = (tw / cw).max(th / ch_crop).max(1e-4);
        let vis_w = (tw / cover_scale).min(cw);
        let vis_h = (th / cover_scale).min(ch_crop);
        let start_x = crop_x0 as f64 + 0.5 * (cw - vis_w);
        let start_y = crop_y0 as f64 + 0.5 * (ch_crop - vis_h);
        let kx = vis_w / tw;
        let ky = vis_h / th;
        let max_bx = crop_x1.saturating_sub(2).min(sw.saturating_sub(2));
        let max_by = crop_y1.saturating_sub(2).min(sh.saturating_sub(2));

        for j in 0..target_h {
            let fy = start_y + (j as f64 + 0.5) * ky - 0.5;
            let by = (fy.floor().max(crop_y0 as f64) as usize).min(max_by);
            let ty = (fy - by as f64).clamp(0.0, 1.0) as f32;
            for i in 0..target_w {
                let fx = start_x + (i as f64 + 0.5) * kx - 0.5;
                let bx = (fx.floor().max(crop_x0 as f64) as usize).min(max_bx);
                let tx = (fx - bx as f64).clamp(0.0, 1.0) as f32;
                let dst_offset = (j * target_w + i) * n_ch;
                for c in 0..n_ch.min(3) {
                    let v =
                        (at(bx, by, c) * (1.0 - tx) + at(bx + 1, by, c) * tx) * (1.0 - ty) + (at(bx, by + 1, c) * (1.0 - tx) + at(bx + 1, by + 1, c) * tx) * ty;
                    if let Some(d) = out.get_mut(dst_offset + c) {
                        *d = v.clamp(0.0, 1.0);
                    }
                }
                if n_ch >= 4
                    && let Some(a) = out.get_mut(dst_offset + 3)
                {
                    *a = 1.0;
                }
            }
        }
    }

    Ok(out)
}

/// Helper to create a new raster layer containing the generative fill result.
fn fill_to_generative_layer(
    doc: &mut Document,
    id: Option<LayerId>,
    rect: Rect,
    fill_data: &[f32],
    hole: &[bool],
    prompt: &str,
    gen_meta: GenerativeData,
) -> Result<(Rect, LayerId)> {
    let is_blank = gen_meta.prompt.is_empty();
    let base = doc.pixel_format();
    let fmt = PixelFormat::new(base.mode, base.sample, true);
    let n = fmt.channels();
    let colours = n.saturating_sub(1);
    let mut data = vec![0.0f32; hole.len().saturating_mul(n)];
    for ((dst, src), m) in data.chunks_exact_mut(n).zip(fill_data.chunks_exact(n)).zip(hole) {
        if !*m {
            continue;
        }
        for (d, s) in dst.iter_mut().zip(src.iter().take(colours)) {
            *d = *s;
        }
        if let Some(a) = dst.last_mut() {
            *a = src.last().copied().unwrap_or(1.0);
        }
    }
    // Truncate prompt for layer label or use Remove if blank
    let name = if is_blank {
        "Generative - Remove".to_string()
    } else {
        let clean = prompt.replace(['\\', '\"', '\''], "");
        let short_prompt: String = clean.chars().take(24).collect();
        format!("Generative - {}", short_prompt.trim())
    };
    let mut l = Layer::raster(doc.next_layer_name(&name), fmt);
    l.generative = Some(gen_meta);
    crate::pixels_mut(&mut l)?.write_region(rect, &data);
    let nid = doc.insert_above(id, l);
    Ok((rect, nid))
}

#[derive(Clone)]
struct GenFillPrep {
    prompt: String,
    raw_p: String,
    is_blank_prompt: bool,
    engine_req: String,
    model_req: Option<String>,
    ref_style: Option<ReferenceStyle>,
    new_layer: bool,
    edit_existing: bool,
    structured: bool,
    variations_count: usize,
    is_isolated: bool,
    wants_cutout: bool,
    active_id: Option<LayerId>,
    stored_rect_opt: Option<(LayerId, Rect)>,
}

/// Non-mirrored fallback variation synthesis when a secondary AI call is unavailable.
/// Uses distinct focal framing + color/contrast grading and NEVER mirrors pixels left-to-right.
fn synthesize_distinct_fallback_variation(
    base_var: &[f32],
    win_w: usize,
    win_h: usize,
    n_ch: usize,
    var_idx: usize,
    is_isolated: bool,
    is_veh: bool,
) -> Vec<f32> {
    let mut synth = vec![0.0f32; win_w.saturating_mul(win_h).saturating_mul(n_ch)];
    if !is_isolated && win_w >= 8 && win_h >= 8 && synth.len() == base_var.len() {
        let zoom = if var_idx % 2 == 1 { 0.88f64 } else { 0.92f64 };
        let sub_w = (win_w as f64 * zoom).max(2.0);
        let sub_h = (win_h as f64 * zoom).max(2.0);
        let ox = if var_idx % 2 == 1 { 0.25 } else { 0.75 } * (win_w as f64 - sub_w);
        let oy = if var_idx % 2 == 1 { 0.35 } else { 0.70 } * (win_h as f64 - sub_h);
        for y in 0..win_h {
            let sy = (oy + (y as f64 / win_h.max(1) as f64) * sub_h).floor().clamp(0.0, (win_h - 1) as f64) as usize;
            for x in 0..win_w {
                let sx = (ox + (x as f64 / win_w.max(1) as f64) * sub_w).floor().clamp(0.0, (win_w - 1) as f64) as usize;
                let dst_i = (y * win_w + x) * n_ch;
                let src_i = (sy * win_w + sx) * n_ch;
                synth[dst_i..(dst_i + n_ch)].copy_from_slice(&base_var[src_i..(src_i + n_ch)]);
            }
        }
    } else if synth.len() == base_var.len() {
        synth.copy_from_slice(base_var);
    }

    if n_ch >= 3 {
        for px in synth.chunks_exact_mut(n_ch) {
            let r = px[0];
            let g = px[1];
            let b = px[2];
            let sat = r.max(g).max(b) - r.min(g).min(b);
            if is_veh && sat > 0.08 {
                if var_idx % 2 == 1 {
                    px[0] = b;
                    px[1] = (g * 0.75 + r * 0.25).clamp(0.0, 1.0);
                    px[2] = r;
                } else {
                    px[0] = g;
                    px[1] = r;
                    px[2] = b;
                }
            } else if !is_veh {
                if var_idx % 2 == 1 {
                    px[0] = (r * 1.14 + 0.02).clamp(0.0, 1.0);
                    px[1] = (g * 1.03).clamp(0.0, 1.0);
                    px[2] = (b * 0.84).clamp(0.0, 1.0);
                } else {
                    px[0] = ((r - 0.45) * 1.18 + 0.42).clamp(0.0, 1.0);
                    px[1] = ((g - 0.45) * 1.15 + 0.47).clamp(0.0, 1.0);
                    px[2] = ((b - 0.45) * 1.22 + 0.54).clamp(0.0, 1.0);
                }
            }
        }
    }
    synth
}

struct GenFillWork {
    win_rect: Rect,
    window_hole: Vec<bool>,
    n_ch: usize,
    generated_variations: Vec<Vec<f32>>,
    decomposed_var0: Option<Vec<Layer>>,
    actual_engine: String,
    gen_meta: GenerativeData,
}

fn prepare_gen_fill(doc: &Document, active_id: Option<LayerId>, stored_rect_opt: Option<(LayerId, Rect)>, p: &Value) -> Result<GenFillPrep> {
    let (doc_w, doc_h) = (doc.size.width as usize, doc.size.height as usize);
    if doc_w == 0 || doc_h == 0 {
        return Err(EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: "cannot fill an empty document".into() });
    }

    let raw_prompt = p.get("prompt").and_then(Value::as_str);
    let is_blank_prompt = raw_prompt.map(|s| s.trim().is_empty()).unwrap_or(true);

    // Resolve conversational / follow-up context if the user enters a modifier (e.g. "đổi sang màu vàng", "thêm mưa", "ban đêm")
    // while working on a document that already has a Generative layer.
    let raw_p_initial = raw_prompt.unwrap_or("").trim();
    let resolved_user_prompt = if !is_blank_prompt {
        let norm_p = normalize_vietnamese_telex_and_context(raw_p_initial);
        let is_followup_modifier = [
            "đổi ",
            "thay ",
            "sửa ",
            "cho ",
            "thêm ",
            "làm cho ",
            "màu ",
            "kiểu ",
            "phong cách ",
            "vào ban đêm",
            "ban đêm",
            "buổi tối",
            "trời mưa",
            "dưới trời mưa",
        ]
        .iter()
        .any(|&prefix| norm_p.starts_with(prefix) || norm_p == prefix.trim());

        let prev_gen_subject = active_id
            .and_then(|id| doc.layer(id))
            .filter(|l| l.name.starts_with("Generative - "))
            .or_else(|| doc.layers.iter().rev().find(|l| l.name.starts_with("Generative - ")))
            .and_then(|l| {
                let s = l.name.strip_prefix("Generative - ").unwrap_or("").trim_end_matches(|c: char| c.is_ascii_digit() || c.is_whitespace()).trim();
                if s.is_empty() || s == "Remove" { None } else { Some(s.to_string()) }
            });

        if is_followup_modifier && let Some(prev) = prev_gen_subject { format!("{prev} {norm_p}") } else { raw_p_initial.to_string() }
    } else {
        String::new()
    };

    let raw_p = resolved_user_prompt.as_str();
    let is_scene = is_scene_or_contextual_prompt(raw_p);
    let is_isolated = (is_subject_prompt(raw_p) || is_vehicle_prompt(raw_p) || is_cutout_requested(raw_p)) && !is_scene;
    let wants_cutout =
        is_isolated || p.get("cutout").and_then(Value::as_bool).unwrap_or(false) || p.get("removeBackground").and_then(Value::as_bool).unwrap_or(false);
    let prompt = clean_prompt_safe(if is_blank_prompt { None } else { Some(raw_p) })
        .map_err(|m| EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: m })?;

    let engine_req = p.get("engine").and_then(Value::as_str).unwrap_or("auto").to_string();
    if engine_req == "cloud" {
        return Err(EngineError::Disabled(
            "edit.generativeFill".into(),
            "Cloud AI (cần API key) đã được gỡ bỏ; Talos Photoshop hiện chỉ chạy 100% Local.".into(),
        ));
    }
    if !matches!(engine_req.as_str(), "auto" | "local") {
        return Err(EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: "`engine` must be `auto` or `local`".into() });
    }

    let model_req: Option<String> = match p.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) if s.len() <= 128 => Some(s.trim().to_ascii_lowercase()),
        Some(Value::String(_)) => {
            return Err(EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: "`model` exceeds 128 characters".into() });
        }
        Some(_) => {
            return Err(EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: "`model` must be a string".into() });
        }
    };

    let ref_style = match p.get("referenceImage") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(parse_reference_style(s).map_err(|m| EngineError::BadParams { cmd: "edit.generativeFill".into(), msg: m })?),
        Some(_) => {
            return Err(EngineError::BadParams {
                cmd: "edit.generativeFill".into(),
                msg: "`referenceImage` must be a file path or base64 data URI string".into(),
            });
        }
    };

    let new_layer = p.get("newLayer").and_then(Value::as_bool).unwrap_or(true);
    let edit_existing = p
        .get("editExisting")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| active_id.and_then(|id| doc.layer(id)).is_some_and(Layer::is_generative) && !is_blank_prompt);
    let structured = p.get("structured").and_then(Value::as_bool).unwrap_or(true);
    let variations_count = p.get("variations").and_then(Value::as_u64).unwrap_or(3).clamp(1, 4) as usize;

    Ok(GenFillPrep {
        prompt,
        raw_p: resolved_user_prompt,
        is_blank_prompt,
        engine_req,
        model_req,
        ref_style,
        new_layer,
        edit_existing,
        structured,
        variations_count,
        is_isolated,
        wants_cutout,
        active_id,
        stored_rect_opt,
    })
}

fn lookup_fill_stored_rect(doc: &Document, active_id: Option<LayerId>) -> Option<(LayerId, Rect)> {
    let store = VARIATIONS_STORE.lock().ok()?;
    let did = doc.id.0;
    active_id
        .and_then(|lid| store.get(&(did, lid.0, 0)).map(|entry| (lid, entry.rect)))
        .or_else(|| doc.layers.iter().rev().find(|l| l.is_generative()).and_then(|l| store.get(&(did, l.id.0, 0)).map(|entry| (l.id, entry.rect))))
}

fn run_gen_fill_work(doc: &Document, prep: &GenFillPrep, ctx: &crate::jobs::JobCtx) -> Result<GenFillWork> {
    ctx.check()?;
    ctx.progress(0.06, "Preparing context…");

    let (doc_w, doc_h) = (doc.size.width as usize, doc.size.height as usize);
    let GenFillPrep {
        prompt,
        raw_p,
        is_blank_prompt,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        engine_req,
        model_req,
        ref_style,
        new_layer,
        edit_existing,
        variations_count,
        is_isolated,
        active_id,
        stored_rect_opt,
        ..
    } = prep;
    let is_blank_prompt = *is_blank_prompt;
    let new_layer = *new_layer;
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let edit_existing = *edit_existing;
    let variations_count = *variations_count;
    let is_isolated = *is_isolated;
    let active_id = *active_id;

    // Determine hole mask: active selection, or existing Generative layer's stored rect when regenerating in place (`!new_layer`), or entire canvas
    let hole = match &doc.selection {
        Some(sel) => {
            let mut mask = vec![false; doc_w * doc_h];
            let bounds = sel.content_bounds().intersect(&doc.bounds());
            let bx0 = bounds.x0.clamp(0, doc_w as i32) as usize;
            let by0 = bounds.y0.clamp(0, doc_h as i32) as usize;
            let bx1 = bounds.x1.clamp(0, doc_w as i32) as usize;
            let by1 = bounds.y1.clamp(0, doc_h as i32) as usize;
            for y in by0..by1 {
                for x in bx0..bx1 {
                    let alpha = sel.sample_channel(x as i32, y as i32, 0);
                    if alpha > 0.05 {
                        mask[y * doc_w + x] = true;
                    }
                }
            }
            if !mask.iter().any(|&m| m) { vec![true; doc_w * doc_h] } else { mask }
        }
        None => {
            if let Some((ref_lid, srect)) = *stored_rect_opt {
                let mut bounds = srect.intersect(&doc.bounds());
                if new_layer
                    && is_isolated
                    && let Some(ref_layer) = doc.layer(ref_lid)
                    && is_scene_or_contextual_prompt(ref_layer.name.strip_prefix("Generative - ").unwrap_or(&ref_layer.name))
                    && bounds.width() >= 80
                    && bounds.height() >= 80
                {
                    let sub_w = ((bounds.width() as f32 * 0.54).round() as i32).max(48);
                    let sub_h = ((bounds.height() as f32 * 0.54).round() as i32).max(48);
                    let cx = bounds.x0 + bounds.width() as i32 / 2;
                    let cy = bounds.y0 + (bounds.height() as i32 * 58) / 100;
                    bounds = Rect::new(cx - sub_w / 2, cy - sub_h / 2, cx + sub_w / 2, cy + sub_h / 2).intersect(&bounds);
                }
                if !bounds.is_empty() {
                    let mut mask = vec![false; doc_w * doc_h];
                    let bx0 = bounds.x0.clamp(0, doc_w as i32) as usize;
                    let by0 = bounds.y0.clamp(0, doc_h as i32) as usize;
                    let bx1 = bounds.x1.clamp(0, doc_w as i32) as usize;
                    let by1 = bounds.y1.clamp(0, doc_h as i32) as usize;
                    for y in by0..by1 {
                        for x in bx0..bx1 {
                            mask[y * doc_w + x] = true;
                        }
                    }
                    mask
                } else {
                    vec![true; doc_w * doc_h]
                }
            } else {
                vec![true; doc_w * doc_h]
            }
        }
    };

    ctx.check()?;

    let mut min_x = doc_w;
    let mut min_y = doc_h;
    let mut max_x = 0;
    let mut max_y = 0;
    for y in 0..doc_h {
        for x in 0..doc_w {
            if hole[y * doc_w + x] {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }
    if min_x >= max_x || min_y >= max_y {
        min_x = 0;
        min_y = 0;
        max_x = doc_w;
        max_y = doc_h;
    }

    let probe_x0 = min_x.saturating_sub(24);
    let probe_y0 = min_y.saturating_sub(24);
    let probe_x1 = (max_x + 24).min(doc_w);
    let probe_y1 = (max_y + 24).min(doc_h);
    let probe_rect = Rect::new(probe_x0 as i32, probe_y0 as i32, probe_x1 as i32, probe_y1 as i32);
    let composite_probe = talos_photoshop_compose::render(doc, probe_rect).px;
    let probe_w = (probe_x1 - probe_x0).max(1);
    let probe_h = (probe_y1 - probe_y0).max(1);
    let mut border_samples = Vec::new();
    for py in 0..probe_h {
        let gy = probe_y0 + py;
        for px in 0..probe_w {
            let gx = probe_x0 + px;
            if !hole.get(gy * doc_w + gx).copied().unwrap_or(false)
                && let Some(&rgba) = composite_probe.get(py * probe_w + px)
                && rgba[3] > 0.1
            {
                border_samples.push((rgba[0], rgba[1], rgba[2]));
            }
        }
    }
    let surrounding_has_varied_scene = if border_samples.len() >= 16 {
        let n_f = border_samples.len() as f32;
        let mr = border_samples.iter().map(|c| c.0).sum::<f32>() / n_f;
        let mg = border_samples.iter().map(|c| c.1).sum::<f32>() / n_f;
        let mb = border_samples.iter().map(|c| c.2).sum::<f32>() / n_f;
        let var = border_samples.iter().map(|(r, g, b)| (r - mr) * (r - mr) + (g - mg) * (g - mg) + (b - mb) * (b - mb)).sum::<f32>() / n_f;
        let is_nearly_white = mr > 0.94 && mg > 0.94 && mb > 0.94 && var < 0.005;
        !is_nearly_white && var > 0.002
    } else {
        false
    };

    let pad = if is_isolated || (!is_blank_prompt && !surrounding_has_varied_scene) { 0 } else { 24 };
    let win_x0 = min_x.saturating_sub(pad);
    let win_y0 = min_y.saturating_sub(pad);
    let win_x1 = (max_x + pad).min(doc_w);
    let win_y1 = (max_y + pad).min(doc_h);
    let win_w = (win_x1 - win_x0).max(1);
    let win_h = (win_y1 - win_y0).max(1);
    let win_rect = Rect::new(win_x0 as i32, win_y0 as i32, win_x1 as i32, win_y1 as i32);

    let base_fmt = doc.pixel_format();
    let fmt = PixelFormat::new(base_fmt.mode, base_fmt.sample, true);
    let n_ch = fmt.channels();

    let mut window_hole = Vec::with_capacity(win_w * win_h);
    for wy in 0..win_h {
        let gy = win_y0 + wy;
        for wx in 0..win_w {
            let gx = win_x0 + wx;
            window_hole.push(hole.get(gy * doc_w + gx).copied().unwrap_or(false));
        }
    }

    let mut current_window_pixels = vec![0.0f32; win_w * win_h * n_ch];
    let comp_win = talos_photoshop_compose::render(doc, win_rect).px;
    if comp_win.len() == win_w * win_h && n_ch >= 4 {
        for (dst, src) in current_window_pixels.chunks_exact_mut(n_ch).zip(comp_win.iter()) {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
            dst[3] = src[3];
        }
    } else if let Some(surface) = active_id.and_then(|id| doc.layer(id)).and_then(|l| l.surface()) {
        let reg_data = surface.read_region(win_rect);
        if reg_data.len() == current_window_pixels.len() {
            current_window_pixels.copy_from_slice(&reg_data);
        }
    }

    ctx.check()?;

    let mut generated_variations: Vec<Vec<f32>> = Vec::with_capacity(variations_count);
    #[allow(unused_mut)]
    let mut actual_engine = "local";
    #[allow(unused_mut, unused_variables)]
    let mut local_sd_err: Option<String> = None;

    #[cfg(not(target_arch = "wasm32"))]
    {
        let has_user_prompt = !is_blank_prompt;
        let ref_clause = ref_style.as_ref().map(|r| r.prompt_clause.as_str());
        let ref_png = ref_style.as_ref().map(|r| r.png_bytes.as_slice()).filter(|b| !b.is_empty());

        let active_has_content = n_ch >= 4 && current_window_pixels.chunks_exact(n_ch).any(|px| px[3] > 0.05) && {
            let mut mn = [1.0f32; 3];
            let mut mx = [0.0f32; 3];
            for px in current_window_pixels.chunks_exact(n_ch).step_by(7) {
                if px[3] > 0.05 {
                    for c in 0..3 {
                        mn[c] = mn[c].min(px[c]);
                        mx[c] = mx[c].max(px[c]);
                    }
                }
            }
            (mx[0] - mn[0]).max(mx[1] - mn[1]).max(mx[2] - mn[2]) > 0.04
        };

        let use_init_edit = !surrounding_has_varied_scene && edit_existing && active_has_content;
        let (init_px, mask_arg, denoise_strength) = if surrounding_has_varied_scene {
            (Some(current_window_pixels.as_slice()), Some(window_hole.as_slice()), 0.78f32)
        } else if use_init_edit {
            (Some(current_window_pixels.as_slice()), None, 0.72f32)
        } else {
            (None, Some(window_hole.as_slice()), 0.78f32)
        };

        if engine_req == "auto" && has_user_prompt {
            let seq = AI_GENERATION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let base_seed = 101_u64.wrapping_add(seq.wrapping_mul(7919)).wrapping_add(prompt.len() as u64);

            // Generate every requested variation independently so 1, 2, 3 are genuinely distinct
            // compositions/palettes and never a naive horizontal flip of Variation 1.
            for var_idx in 0..variations_count {
                ctx.check()?;
                ctx.progress(
                    0.10 + 0.76 * (var_idx as f32 / variations_count.max(1) as f32),
                    &format!("Generating variation {}/{variations_count}…", var_idx + 1),
                );
                let var_seed = base_seed.wrapping_add((var_idx as u64).wrapping_mul(1_048_573));
                match fetch_local_sd_variation(
                    prompt,
                    var_idx,
                    var_seed,
                    win_w,
                    win_h,
                    n_ch,
                    init_px,
                    mask_arg,
                    denoise_strength,
                    ref_clause,
                    ref_png,
                    model_req.as_deref(),
                    ctx,
                ) {
                    Ok((ai_data, backend_id)) => {
                        let final_data = if is_isolated || !surrounding_has_varied_scene {
                            ai_data
                        } else {
                            blend_generated_with_surroundings(&current_window_pixels, &ai_data, &window_hole, win_w, win_h, n_ch)
                        };
                        actual_engine = backend_id;
                        generated_variations.push(final_data);
                    }
                    Err(e) => {
                        if ctx.cancelled() {
                            return Err(EngineError::Cancelled);
                        }
                        if var_idx == 0 {
                            local_sd_err = Some(e);
                            break;
                        }
                        // Transient error on secondary variation: produce non-mirrored fallback.
                        let is_veh = is_vehicle_prompt(raw_p);
                        let synth = synthesize_distinct_fallback_variation(&generated_variations[0], win_w, win_h, n_ch, var_idx, is_isolated, is_veh);
                        generated_variations.push(synth);
                    }
                }
            }
        }
    }

    ctx.check()?;
    ctx.progress(0.88, "Refining variations…");

    if !generated_variations.is_empty() {
        let is_veh = is_vehicle_prompt(raw_p);
        while generated_variations.len() < variations_count {
            ctx.check()?;
            let var_idx = generated_variations.len();
            let synth = synthesize_distinct_fallback_variation(&generated_variations[0], win_w, win_h, n_ch, var_idx, is_isolated, is_veh);
            generated_variations.push(synth);
        }
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        if !is_blank_prompt && engine_req != "local" {
            return Err(EngineError::Other(local_sd_err.unwrap_or_else(|| {
                "Không tìm thấy SD WebUI (127.0.0.1:7860) hoặc ComfyUI (127.0.0.1:8188) đang chạy trên máy. Hãy bật server local, cấu hình cổng trong Local AI Setup…, hoặc chọn Offline Local."
                    .into()
            })));
        }
        while generated_variations.len() < variations_count {
            ctx.check()?;
            let v_idx = generated_variations.len();
            let mut local_var = inpaint_variation(win_w, win_h, n_ch, &window_hole, &current_window_pixels, prompt, v_idx);
            if let Some(ref rs) = *ref_style {
                apply_reference_tint_to_pixels(&mut local_var, &window_hole, n_ch, rs.tint);
            }
            generated_variations.push(local_var);
        }
    }

    ctx.check()?;
    ctx.progress(0.90, "Building editable Photoshop layers…");

    let mut decomposed_var0: Option<Vec<Layer>> = None;
    if prep.structured
        && !is_blank_prompt
        && win_w >= 120
        && win_h >= 80
        && let Some(first_var) = generated_variations.first()
    {
        let masked_first = if new_layer {
            let mut m = vec![0.0f32; window_hole.len().saturating_mul(n_ch)];
            for ((dst, src), flag) in m.chunks_exact_mut(n_ch).zip(first_var.chunks_exact(n_ch)).zip(&window_hole) {
                if *flag {
                    dst.copy_from_slice(src);
                }
            }
            m
        } else {
            first_var.clone()
        };
        if masked_first.len() == win_w.saturating_mul(win_h).saturating_mul(n_ch)
            && let Ok(bundle) = crate::generative_decompose::decompose_pixels_to_layers(
                doc,
                win_rect,
                fmt,
                &masked_first,
                "Original AI Render (Backup)",
                !is_isolated,
                true,
                None,
                ctx,
            )
            && bundle.has_editable_elements
        {
            decomposed_var0 = Some(bundle.children);
        }
    }

    ctx.check()?;
    ctx.progress(0.96, "Applying generative layer…");

    let actual_var_count = generated_variations.len().max(1);
    let ref_summary = ref_style.as_ref().map(|r| r.summary.clone());
    let stored_prompt = if is_blank_prompt { String::new() } else { raw_p.clone() };
    let engine_tag = match model_req.as_deref() {
        Some(m) if !m.is_empty() && actual_engine != "local" => m.to_string(),
        _ => actual_engine.to_string(),
    };
    let gen_meta = GenerativeData {
        prompt: stored_prompt,
        active_variation: 0,
        variations_count: actual_var_count,
        engine: engine_tag,
        reference_summary: ref_summary,
        ..Default::default()
    };

    Ok(GenFillWork { win_rect, window_hole, n_ch, generated_variations, decomposed_var0, actual_engine: actual_engine.to_string(), gen_meta })
}

fn apply_gen_fill_result(s: &mut Session, label: &str, prep: &GenFillPrep, work: GenFillWork) -> Result<Value> {
    let GenFillWork { win_rect, window_hole, n_ch, generated_variations, decomposed_var0, actual_engine, gen_meta } = work;
    let win_w = win_rect.width() as usize;
    let win_h = win_rect.height() as usize;
    let actual_var_count = generated_variations.len().max(1);
    let ref_summary = gen_meta.reference_summary.clone();
    let new_layer = prep.new_layer;
    let active_id = prep.active_id;
    let prompt = prep.prompt.clone();
    let is_blank_prompt = prep.is_blank_prompt;
    let wants_cutout = prep.wants_cutout;

    let active_fill_data = generated_variations.first().map(|v| v.as_slice()).unwrap_or(&[]);
    let cached_decomposed = decomposed_var0.clone();
    let is_structured = decomposed_var0.is_some();

    let (damage, target_layer_id) = s.edit(label, |d, active| {
        if let Some(children) = decomposed_var0 {
            let group_label = if is_blank_prompt {
                "Generative - Remove".to_string()
            } else {
                let clean = prompt.replace(['\\', '\"', '\''], "");
                let short_prompt: String = clean.chars().take(24).collect();
                format!("Generative - {}", short_prompt.trim())
            };
            let mut grp = Layer::group(d.next_layer_name(&group_label), children);
            grp.generative = Some(gen_meta.clone());
            let nid = if new_layer {
                let id = d.insert_above(active_id, grp);
                d.selection = None;
                id
            } else {
                let tid = active_id.ok_or_else(|| EngineError::Other("no active layer to fill".into()))?;
                let Some(slot) = d.layer_mut(tid) else {
                    return Err(EngineError::NoLayer(tid));
                };
                grp.id = tid;
                *slot = grp;
                tid
            };
            *active = Some(nid);
            Ok((win_rect, nid))
        } else if new_layer {
            let (rect, nid) = fill_to_generative_layer(d, active_id, win_rect, active_fill_data, &window_hole, &prompt, gen_meta.clone())?;
            *active = Some(nid);
            d.selection = None;
            Ok((rect, nid))
        } else {
            let tid = active_id.ok_or_else(|| EngineError::Other("no active layer to fill".into()))?;
            let base = d.pixel_format();
            let fmt = PixelFormat::new(base.mode, base.sample, true);
            let layer = d.layer_mut(tid).ok_or(EngineError::NoLayer(tid))?;
            if !is_blank_prompt && layer.is_generative() {
                let clean = prompt.replace(['\\', '\"', '\''], "");
                let short_prompt: String = clean.chars().take(24).collect();
                layer.name = format!("Generative - {}", short_prompt.trim());
            }
            layer.generative = Some(gen_meta.clone());
            if matches!(layer.content, LayerContent::Group(_)) {
                let mut rl = Layer::raster(layer.name.clone(), fmt);
                rl.id = tid;
                rl.generative = Some(gen_meta.clone());
                crate::pixels_mut(&mut rl)?.write_region(win_rect, active_fill_data);
                *layer = rl;
            } else {
                crate::pixels_mut(layer)?.write_region(win_rect, active_fill_data);
            }
            Ok((win_rect, tid))
        }
    })?;

    let doc_id = s.active().map_or(0, |st| st.doc.id.0);

    if let Some(children) = cached_decomposed
        && let Ok(mut dstore) = DECOMPOSED_VAR_STORE.lock()
    {
        dstore.insert((doc_id, target_layer_id.0, 0), children);
    }

    if let Ok(mut store) = VARIATIONS_STORE.lock() {
        for (idx, var_data) in generated_variations.iter().enumerate() {
            let stored_data = if new_layer {
                let mut masked = vec![0.0f32; window_hole.len().saturating_mul(n_ch)];
                for ((dst, src), m) in masked.chunks_exact_mut(n_ch).zip(var_data.chunks_exact(n_ch)).zip(&window_hole) {
                    if *m {
                        dst.copy_from_slice(src);
                    }
                }
                masked
            } else {
                var_data.clone()
            };
            let thumb = build_variation_thumb(idx, win_w, win_h, n_ch, &stored_data);
            store.insert((doc_id, target_layer_id.0, idx), VariationEntry { rect: win_rect, data: stored_data, thumb });
        }
    }

    if let Some(st) = s.active_mut() {
        st.last_damage = Some(damage);
    }

    if wants_cutout && !is_structured && new_layer && actual_engine != "ai" {
        let _ = s.execute("layer.removeBackground", json!({ "layer": target_layer_id.0 }));
    }

    Ok(json!({
        "layerId": target_layer_id.0,
        "prompt": prompt,
        "engine": actual_engine,
        "variationsCount": actual_var_count,
        "activeVariation": 0,
        "structured": is_structured,
        "referenceSummary": ref_summary,
        "window": [win_rect.x0, win_rect.y0, win_rect.width(), win_rect.height()],
    }))
}

/// Execute `edit.generativeFill`.
fn generative_fill(s: &mut Session, p: &Value) -> Result<Value> {
    let label = "Generative Fill";
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let stored_rect_opt = lookup_fill_stored_rect(&active_st.doc, active_st.active_layer);
    let prep = prepare_gen_fill(&active_st.doc, active_st.active_layer, stored_rect_opt, p)?;
    let doc_snap = std::sync::Arc::clone(&active_st.doc);
    let prep_apply = prep.clone();

    crate::jobs::run(s, label, true, move |ctx| run_gen_fill_work(&doc_snap, &prep, ctx), move |s, out| apply_gen_fill_result(s, label, &prep_apply, out))
}

/// Execute `edit.generativeExpand`.
fn generative_expand(s: &mut Session, p: &Value) -> Result<Value> {
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let old_w = active_st.doc.size.width;
    let old_h = active_st.doc.size.height;

    let target_w = p.get("width").and_then(Value::as_u64).unwrap_or(old_w as u64) as u32;
    let target_h = p.get("height").and_then(Value::as_u64).unwrap_or(old_h as u64) as u32;

    if target_w < old_w || target_h < old_h {
        return Err(EngineError::BadParams {
            cmd: "edit.generativeExpand".into(),
            msg: format!("target size {target_w}x{target_h} must be >= current canvas {old_w}x{old_h}"),
        });
    }
    if target_w == 0 || target_h == 0 {
        return Err(EngineError::BadParams { cmd: "edit.generativeExpand".into(), msg: "dimensions cannot be 0".into() });
    }

    if target_w == old_w && target_h == old_h {
        return Ok(json!({ "changed": false, "width": target_w, "height": target_h }));
    }

    let prompt = p.get("prompt").and_then(Value::as_str).unwrap_or("").to_string();
    let engine = p.get("engine").and_then(Value::as_str).unwrap_or("auto").to_string();
    let ref_img = p.get("referenceImage").cloned().unwrap_or(Value::Null);
    let fill_params = json!({
        "prompt": prompt,
        "engine": engine,
        "newLayer": true,
        "referenceImage": ref_img
    });
    let active_id = active_st.active_layer;
    let base_doc = std::sync::Arc::clone(&active_st.doc);

    // Pre-validate fill params against the original document before spawning worker.
    let _ = prepare_gen_fill(&base_doc, active_id, None, &fill_params)?;

    crate::jobs::run(
        s,
        "Generative Expand",
        true,
        move |ctx| {
            ctx.check()?;
            let mut expanded_doc = (*base_doc).clone();
            let dx = ((f64::from(target_w) - f64::from(old_w)) * 0.5).round() as i32;
            let dy = ((f64::from(target_h) - f64::from(old_h)) * 0.5).round() as i32;
            crate::image_cmds::translate_doc(&mut expanded_doc, "edit.generativeExpand", dx, dy)?;
            expanded_doc.size = talos_photoshop_doc::Size::new(target_w, target_h);
            crate::canvas_geom::refresh(&mut expanded_doc, crate::canvas_geom::Refresh::Shapes);
            if (target_w > old_w || target_h > old_h)
                && let Some(bg) = expanded_doc.background_mut()
            {
                crate::extra_cmds::unlock_background(bg);
            }
            let prep = prepare_gen_fill(&expanded_doc, active_id, None, &fill_params)?;
            let work = run_gen_fill_work(&expanded_doc, &prep, ctx)?;
            Ok((prep, work))
        },
        move |s, (prep, work)| {
            s.execute(
                "image.canvasSize",
                json!({
                    "width": target_w,
                    "height": target_h,
                    "anchor": "center",
                    "extensionColor": "transparent"
                }),
            )?;
            let fill_res = apply_gen_fill_result(s, "Generative Fill", &prep, work)?;
            Ok(json!({
                "changed": true,
                "width": target_w,
                "height": target_h,
                "oldWidth": old_w,
                "oldHeight": old_h,
                "fill": fill_res
            }))
        },
    )
}

/// Parses a finite `0..=100` percentage slider parameter cleanly without panics.
fn parse_pct(p: &Value, cmd: &str, key: &str, default: f32) -> Result<f32> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let num = v.as_f64().ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: format!("`{key}` must be a number in 0..=100") })?;
            if !num.is_finite() || !(0.0..=100.0).contains(&num) {
                return Err(EngineError::BadParams { cmd: cmd.into(), msg: format!("`{key}` must be a finite number in 0..=100") });
            }
            Ok(num as f32)
        }
    }
}

/// Applies `mix_restyle` and optional selection masking over `orig` + `styled`.
fn mix_restyle_with_mask(
    win_w: usize,
    win_h: usize,
    n_ch: usize,
    orig: &[f32],
    styled: &[f32],
    mask: Option<&[bool]>,
    params: talos_photoshop_algo::restyle::RestyleParams,
) -> Vec<f32> {
    let mut mixed = talos_photoshop_algo::restyle::mix_restyle(win_w, win_h, n_ch, orig, styled, params);
    if let Some(m) = mask {
        let len = win_w.saturating_mul(win_h);
        if m.len() == len && mixed.len() >= len.saturating_mul(n_ch) {
            for (i, &in_hole) in m.iter().enumerate() {
                if !in_hole {
                    let base = i * n_ch;
                    for c in 0..n_ch {
                        if let Some(dst) = mixed.get_mut(base + c) {
                            *dst = 0.0;
                        }
                    }
                }
            }
        }
    }
    mixed
}

/// Refreshes thumbnail entries in `VARIATIONS_STORE` for a Restyle layer when sliders change.
fn refresh_restyle_thumbs(doc_id: u64, layer_id: u64, win_rect: Rect, entry: &RestyleCacheEntry, params: talos_photoshop_algo::restyle::RestyleParams) {
    let win_w = win_rect.width() as usize;
    let win_h = win_rect.height() as usize;
    if let Ok(mut vstore) = VARIATIONS_STORE.lock() {
        for (idx, styled_var) in entry.variations_styled.iter().enumerate() {
            let mixed = mix_restyle_with_mask(win_w, win_h, entry.n_ch, &entry.orig, styled_var, entry.mask.as_deref(), params);
            let thumb = build_variation_thumb(idx, win_w, win_h, entry.n_ch, &mixed);
            vstore.insert((doc_id, layer_id, idx), VariationEntry { rect: win_rect, data: mixed, thumb });
        }
    }
}

/// Execute `edit.generativeRestyle`.
fn generative_restyle(s: &mut Session, p: &Value) -> Result<Value> {
    use talos_photoshop_algo::restyle::{RestyleParams, infer_preset, stylize_local};

    const CMD: &str = "edit.generativeRestyle";
    let label = "Generative Restyle";
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = &active_st.doc;
    let (doc_w, doc_h) = (doc.size.width as usize, doc.size.height as usize);
    if doc_w == 0 || doc_h == 0 {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "cannot restyle an empty document".into() });
    }

    let raw_prompt = match p.get("prompt") {
        None | Some(Value::Null) => "",
        Some(Value::String(st)) => st.trim(),
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`prompt` must be a string".into() });
        }
    };
    if raw_prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: format!("`prompt` exceeds {MAX_PROMPT_CHARS} characters") });
    }

    let engine_req = p.get("engine").and_then(Value::as_str).unwrap_or("auto");
    if engine_req == "cloud" {
        return Err(EngineError::Disabled(CMD.into(), "Cloud AI (cần API key) đã được gỡ bỏ; Talos Photoshop hiện chỉ chạy 100% Local.".into()));
    }
    if !matches!(engine_req, "auto" | "local") {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`engine` must be `auto` or `local`".into() });
    }

    let ref_style = match p.get("referenceImage") {
        None | Some(Value::Null) => None,
        Some(Value::String(spec)) if spec.trim().is_empty() => None,
        Some(Value::String(spec)) => Some(parse_reference_style(spec).map_err(|m| EngineError::BadParams { cmd: CMD.into(), msg: m })?),
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`referenceImage` must be a file path string or data URI".into() });
        }
    };

    if raw_prompt.is_empty() && ref_style.is_none() {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "give a `prompt` or `referenceImage` describing the target style".into() });
    }

    let style_strength = parse_pct(p, CMD, "styleStrength", 75.0)?;
    let preserve_color = parse_pct(p, CMD, "preserveColor", 35.0)?;
    let preserve_detail = parse_pct(p, CMD, "preserveDetail", 50.0)?;
    let new_layer = p.get("newLayer").and_then(Value::as_bool).unwrap_or(true);
    let variations_count = p.get("variations").and_then(Value::as_u64).unwrap_or(3).clamp(1, 6) as usize;

    let active_id = active_st.active_layer;
    let sel_rect_opt = doc.selection.as_ref().map(|sel| sel.content_bounds().intersect(&doc.bounds())).filter(|r| !r.is_empty());

    let win_rect = sel_rect_opt
        .or_else(|| {
            active_id
                .and_then(|id| doc.layer(id))
                .and_then(|l| l.surface())
                .map(|surf| surf.content_bounds().intersect(&doc.bounds()))
                .filter(|r| !r.is_empty())
        })
        .unwrap_or_else(|| doc.bounds());

    if win_rect.is_empty() || (u64::from(win_rect.width()).saturating_mul(u64::from(win_rect.height()))) > MAX_REF_PIXELS {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "restyle region is empty or exceeds pixel limit".into() });
    }

    let win_w = win_rect.width() as usize;
    let win_h = win_rect.height() as usize;
    let base_fmt = doc.pixel_format();
    let fmt = PixelFormat::new(base_fmt.mode, base_fmt.sample, true);
    let n_ch = fmt.channels();

    let norm_prompt = if raw_prompt.is_empty() { "Reference Image Style".to_string() } else { normalize_vietnamese_telex_and_context(raw_prompt) };
    let preset = infer_preset(&norm_prompt);
    let styled_params = RestyleParams::from_percent(style_strength, preserve_color, preserve_detail);
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let engine_req = engine_req.to_string();
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let model_req = match p.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(st)) => {
            let trimmed = st.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`model` must be a string".into() });
        }
    };
    let raw_prompt_owned = raw_prompt.to_string();
    let doc_snap = std::sync::Arc::clone(&active_st.doc);

    crate::jobs::run(
        s,
        label,
        true,
        move |ctx| {
            ctx.check()?;
            ctx.progress(0.08, "Preparing Generative Restyle…");
            let comp = talos_photoshop_compose::render(&doc_snap, win_rect).px;
            let mut orig_pixels = vec![0.0f32; win_w.saturating_mul(win_h).saturating_mul(n_ch)];
            if comp.len() == win_w * win_h && n_ch >= 4 {
                for (dst, src) in orig_pixels.chunks_exact_mut(n_ch).zip(comp.iter()) {
                    dst[0] = src[0];
                    dst[1] = src[1];
                    dst[2] = src[2];
                    dst[3] = src[3];
                }
            } else if let Some(surf) = active_id.and_then(|id| doc_snap.layer(id)).and_then(|l| l.surface()) {
                let reg = surf.read_region(win_rect);
                if reg.len() == orig_pixels.len() {
                    orig_pixels.copy_from_slice(&reg);
                }
            }

            let mask_opt: Option<Vec<bool>> = doc_snap.selection.as_ref().map(|sel| {
                let mut m = Vec::with_capacity(win_w * win_h);
                for y in win_rect.y0..win_rect.y1 {
                    for x in win_rect.x0..win_rect.x1 {
                        m.push(sel.sample_channel(x, y, 0) > 0.1);
                    }
                }
                m
            });

            ctx.check()?;
            let ref_moments = ref_style.as_ref().map(|r| r.moments);
            let mut styled_variations: Vec<Vec<f32>> = Vec::with_capacity(variations_count);
            #[allow(unused_mut)]
            let mut actual_engine = "local";

            #[cfg(not(target_arch = "wasm32"))]
            {
                if engine_req == "auto" && !norm_prompt.is_empty() && crate::local_sd::probe_server(None).reachable {
                    ctx.progress(0.30, "Applying local SD restyle…");
                    let seq = AI_GENERATION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let denoise = (style_strength / 100.0).clamp(0.25, 0.88);
                    let ref_clause = ref_style.as_ref().map(|r| r.prompt_clause.as_str());
                    let ref_png = ref_style.as_ref().map(|r| r.png_bytes.as_slice()).filter(|b| !b.is_empty());
                    if let Ok((sd_buf, backend_id)) = fetch_local_sd_variation(
                        &norm_prompt,
                        0,
                        303_u64.wrapping_add(seq),
                        win_w,
                        win_h,
                        n_ch,
                        Some(&orig_pixels),
                        None,
                        denoise,
                        ref_clause,
                        ref_png,
                        model_req.as_deref(),
                        ctx,
                    ) {
                        actual_engine = backend_id;
                        styled_variations.push(sd_buf);
                    }
                }
            }

            ctx.progress(0.65, "Generating restyle variations…");
            while styled_variations.len() < variations_count {
                ctx.check()?;
                let idx = styled_variations.len();
                styled_variations.push(stylize_local(win_w, win_h, n_ch, &orig_pixels, preset, ref_moments, idx));
            }

            ctx.check()?;
            let active_data = mix_restyle_with_mask(win_w, win_h, n_ch, &orig_pixels, &styled_variations[0], mask_opt.as_deref(), styled_params);
            Ok((orig_pixels, styled_variations, mask_opt, active_data, actual_engine.to_string(), ref_style))
        },
        move |s, (orig_pixels, styled_variations, mask_opt, active_data, actual_engine, ref_style)| {
            let ref_summary = ref_style.as_ref().map(|r| r.summary.clone());
            let gen_meta = GenerativeData {
                prompt: raw_prompt_owned.clone(),
                active_variation: 0,
                variations_count,
                engine: actual_engine.clone(),
                reference_summary: ref_summary.clone(),
                kind: Some("restyle".to_string()),
                style_strength: Some(style_strength.round() as u8),
                preserve_color: Some(preserve_color.round() as u8),
                preserve_detail: Some(preserve_detail.round() as u8),
            };

            let short_title: String = raw_prompt_owned.replace(['\\', '\"', '\''], "").chars().take(20).collect();
            let layer_label =
                if short_title.trim().is_empty() { "Generative - Restyle Ref".to_string() } else { format!("Generative - Restyle {}", short_title.trim()) };

            let target_layer_id = s.edit(label, |d, active| {
                if new_layer {
                    let mut l = Layer::raster(d.next_layer_name(&layer_label), fmt);
                    l.generative = Some(gen_meta.clone());
                    crate::pixels_mut(&mut l)?.write_region(win_rect, &active_data);
                    let nid = d.insert_above(active_id, l);
                    *active = Some(nid);
                    d.selection = None;
                    Ok(nid)
                } else {
                    let tid = active_id.ok_or_else(|| EngineError::Other("no active layer to restyle".into()))?;
                    let layer = d.layer_mut(tid).ok_or(EngineError::NoLayer(tid))?;
                    layer.generative = Some(gen_meta.clone());
                    crate::pixels_mut(layer)?.write_region(win_rect, &active_data);
                    Ok(tid)
                }
            })?;

            let doc_id = s.active().map_or(0, |st| st.doc.id.0);
            let cache_entry = RestyleCacheEntry { rect: win_rect, n_ch, orig: orig_pixels, variations_styled: styled_variations, mask: mask_opt };
            refresh_restyle_thumbs(doc_id, target_layer_id.0, win_rect, &cache_entry, styled_params);
            if let Ok(mut rstore) = RESTYLE_STORE.lock() {
                rstore.insert((doc_id, target_layer_id.0), cache_entry);
            }

            if let Some(st) = s.active_mut() {
                st.last_damage = Some(win_rect);
            }

            Ok(json!({
                "layerId": target_layer_id.0,
                "kind": "restyle",
                "prompt": raw_prompt_owned,
                "engine": actual_engine,
                "variationsCount": variations_count,
                "activeVariation": 0,
                "styleStrength": style_strength.round() as u8,
                "preserveColor": preserve_color.round() as u8,
                "preserveDetail": preserve_detail.round() as u8,
                "referenceSummary": ref_summary,
                "window": [win_rect.x0, win_rect.y0, win_rect.width(), win_rect.height()],
            }))
        },
    )
}

/// Non-destructive live adjustment of Restyle sliders (`styleStrength`, `preserveColor`, `preserveDetail`).
fn restyle_adjust(s: &mut Session, p: &Value) -> Result<Value> {
    use talos_photoshop_algo::restyle::{RestyleParams, infer_preset, stylize_local};

    const CMD: &str = "edit.generative.restyleAdjust";
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = &active_st.doc;

    let layer_id_raw = p
        .get("layerId")
        .and_then(Value::as_u64)
        .or_else(|| active_st.active_layer.map(|id| id.0))
        .ok_or_else(|| EngineError::BadParams { cmd: CMD.into(), msg: "give `layerId` or have an active Restyle layer".into() })?;
    let lid = LayerId(layer_id_raw);
    let layer = doc.layer(lid).ok_or(EngineError::NoLayer(lid))?;
    let existing_meta = layer.generative.clone().unwrap_or_default();

    let strength = parse_pct(p, CMD, "styleStrength", f32::from(existing_meta.style_strength.unwrap_or(75)))?;
    let color = parse_pct(p, CMD, "preserveColor", f32::from(existing_meta.preserve_color.unwrap_or(35)))?;
    let detail = parse_pct(p, CMD, "preserveDetail", f32::from(existing_meta.preserve_detail.unwrap_or(50)))?;
    let active_idx = existing_meta.active_variation;

    let doc_id = doc.id.0;
    // Ensure cached restyle state exists (rebuild cleanly from surface if document was reopened from disk)
    let entry = {
        let guard = RESTYLE_STORE.lock().map_err(|_| EngineError::Other("restyle store lock poisoned".into()))?;
        guard.get(&(doc_id, layer_id_raw)).cloned()
    };
    let entry = match entry {
        Some(e) => e,
        None => {
            let surf = layer.surface().ok_or_else(|| EngineError::Other("active layer has no raster pixels".into()))?;
            let rect = surf.content_bounds().intersect(&doc.bounds());
            let rect = if rect.is_empty() { doc.bounds() } else { rect };
            let (ww, wh) = (rect.width() as usize, rect.height() as usize);
            let n_ch = surf.format().channels();
            let orig = surf.read_region(rect);
            let preset = infer_preset(&existing_meta.prompt);
            let styled_vars = (0..existing_meta.variations_count.max(1)).map(|i| stylize_local(ww, wh, n_ch, &orig, preset, None, i)).collect();
            let rebuilt = RestyleCacheEntry { rect, n_ch, orig, variations_styled: styled_vars, mask: None };
            if let Ok(mut guard) = RESTYLE_STORE.lock() {
                guard.insert((doc_id, layer_id_raw), rebuilt.clone());
            }
            rebuilt
        }
    };

    let mix_params = RestyleParams::from_percent(strength, color, detail);
    let styled_slice = entry
        .variations_styled
        .get(active_idx)
        .or_else(|| entry.variations_styled.first())
        .ok_or_else(|| EngineError::Other("missing styled variation buffer".into()))?;
    let win_w = entry.rect.width() as usize;
    let win_h = entry.rect.height() as usize;
    let updated_pixels = mix_restyle_with_mask(win_w, win_h, entry.n_ch, &entry.orig, styled_slice, entry.mask.as_deref(), mix_params);

    s.edit("Adjust Generative Restyle", |d, _| {
        let l = d.layer_mut(lid).ok_or(EngineError::NoLayer(lid))?;
        let mut meta = l.generative.clone().unwrap_or_default();
        if meta.kind.is_none() {
            meta.kind = Some("restyle".to_string());
        }
        meta.style_strength = Some(strength.round() as u8);
        meta.preserve_color = Some(color.round() as u8);
        meta.preserve_detail = Some(detail.round() as u8);
        l.generative = Some(meta);
        crate::pixels_mut(l)?.write_region(entry.rect, &updated_pixels);
        Ok(entry.rect)
    })?;

    refresh_restyle_thumbs(doc_id, layer_id_raw, entry.rect, &entry, mix_params);

    Ok(json!({
        "layerId": layer_id_raw,
        "styleStrength": strength.round() as u8,
        "preserveColor": color.round() as u8,
        "preserveDetail": detail.round() as u8,
        "activeVariation": active_idx,
    }))
}

/// Resamples a raster surface uniformly by `scale` and translates it by `(off_x, off_y)` into `dst_rect`.
fn transform_raster_for_recompose(
    surf: &talos_photoshop_raster::Surface,
    old_bounds: Rect,
    scale: f32,
    off_x: i32,
    off_y: i32,
) -> talos_photoshop_raster::Surface {
    let fmt = surf.format();
    let mut out = talos_photoshop_raster::Surface::new(fmt);
    let src_bounds = surf.content_bounds().intersect(&old_bounds);
    if src_bounds.is_empty() || scale <= 0.0 || !scale.is_finite() {
        return out;
    }
    let sw = src_bounds.width() as usize;
    let sh = src_bounds.height() as usize;
    let ch = fmt.channels();
    let raw = surf.read_region(src_bounds);
    let nw = ((sw as f32 * scale).round() as usize).max(1);
    let nh = ((sh as f32 * scale).round() as usize).max(1);
    let scaled = talos_photoshop_algo::seam::resize_bilinear(sw, sh, ch, &raw, nw, nh);
    let dx0 = off_x + (f64::from(src_bounds.x0) * f64::from(scale)).round() as i32;
    let dy0 = off_y + (f64::from(src_bounds.y0) * f64::from(scale)).round() as i32;
    let dst_rect = Rect::from_xywh(dx0, dy0, nw as u32, nh as u32);
    out.write_region(dst_rect, &scaled);
    out
}

/// Execute `image.generativeRecompose`: smart subject-preserving aspect ratio recomposition.
fn generative_recompose(s: &mut Session, p: &Value) -> Result<Value> {
    use talos_photoshop_algo::recompose::{execute_recompose, parse_aspect_ratio, target_dimensions_for_aspect};

    const CMD: &str = "image.generativeRecompose";
    const MAX_SIDE: u32 = 8192;
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = &active_st.doc;
    let old_w = doc.size.width;
    let old_h = doc.size.height;
    if old_w == 0 || old_h == 0 {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "cannot recompose an empty document".into() });
    }

    let ratio_spec = match p.get("aspectRatio") {
        None | Some(Value::Null) => None,
        Some(Value::String(st)) => {
            let parsed = parse_aspect_ratio(st).ok_or_else(|| EngineError::BadParams {
                cmd: CMD.into(),
                msg: format!("invalid `aspectRatio` `{st}`; expected e.g. \"16:9\", \"9:16\", \"1:1\", \"4:5\""),
            })?;
            Some((st.trim().to_string(), parsed))
        }
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`aspectRatio` must be a ratio string like \"16:9\"".into() });
        }
    };

    let req_w = match p.get("width") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let w = v.as_u64().ok_or_else(|| EngineError::BadParams { cmd: CMD.into(), msg: "`width` must be a positive integer".into() })?;
            if w == 0 || w > u64::from(MAX_SIDE) {
                return Err(EngineError::BadParams { cmd: CMD.into(), msg: format!("`width` must be within 1..={MAX_SIDE}") });
            }
            Some(w as u32)
        }
    };
    let req_h = match p.get("height") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let h = v.as_u64().ok_or_else(|| EngineError::BadParams { cmd: CMD.into(), msg: "`height` must be a positive integer".into() })?;
            if h == 0 || h > u64::from(MAX_SIDE) {
                return Err(EngineError::BadParams { cmd: CMD.into(), msg: format!("`height` must be within 1..={MAX_SIDE}") });
            }
            Some(h as u32)
        }
    };

    let (target_w, target_h, ratio_label) = match (req_w, req_h, ratio_spec) {
        (Some(w), Some(h), spec) => {
            let lbl = spec.map_or_else(|| format!("{w}x{h}"), |(s, _)| s);
            (w, h, lbl)
        }
        (Some(w), None, Some((lbl, (aw, ah)))) => {
            let h = ((f64::from(w) * ah / aw).round() as u32).clamp(1, MAX_SIDE);
            (w, h, lbl)
        }
        (None, Some(h), Some((lbl, (aw, ah)))) => {
            let w = ((f64::from(h) * aw / ah).round() as u32).clamp(1, MAX_SIDE);
            (w, h, lbl)
        }
        (None, None, Some((lbl, (aw, ah)))) => {
            let (w, h) = target_dimensions_for_aspect(old_w, old_h, aw, ah, MAX_SIDE);
            (w, h, lbl)
        }
        _ => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "give `aspectRatio` (e.g. \"16:9\") or explicit `width` and `height`".into() });
        }
    };

    if u64::from(target_w).saturating_mul(u64::from(target_h)) > MAX_REF_PIXELS {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "recomposed dimensions exceed memory budget".into() });
    }

    let protect_subject = match p.get("protectSubject") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`protectSubject` must be boolean".into() });
        }
    };
    let seam_amount = parse_pct(p, CMD, "seamAmount", 35.0)?;

    let engine_req = p.get("engine").and_then(Value::as_str).unwrap_or("auto");
    if engine_req == "cloud" {
        return Err(EngineError::Disabled(CMD.into(), "Cloud AI (cần API key) đã được gỡ bỏ; Talos Photoshop hiện chỉ chạy 100% Local.".into()));
    }
    if !matches!(engine_req, "auto" | "local") {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`engine` must be `auto` or `local`".into() });
    }

    let ref_style = match p.get("referenceImage") {
        None | Some(Value::Null) => None,
        Some(Value::String(spec)) if spec.trim().is_empty() => None,
        Some(Value::String(spec)) => Some(parse_reference_style(spec).map_err(|m| EngineError::BadParams { cmd: CMD.into(), msg: m })?),
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`referenceImage` must be a file path string or data URI".into() });
        }
    };

    let raw_prompt = match p.get("prompt") {
        None | Some(Value::Null) => "",
        Some(Value::String(st)) => st.trim(),
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`prompt` must be a string".into() });
        }
    };
    if raw_prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(EngineError::BadParams { cmd: CMD.into(), msg: format!("`prompt` exceeds {MAX_PROMPT_CHARS} characters") });
    }

    if target_w == old_w && target_h == old_h {
        return Ok(json!({
            "changed": false,
            "width": target_w,
            "height": target_h,
            "aspectRatio": ratio_label,
        }));
    }

    let old_bounds = doc.bounds();
    let base_fmt = doc.pixel_format();
    let fmt = PixelFormat::new(base_fmt.mode, base_fmt.sample, true);
    let n_ch = fmt.channels();
    let tw = target_w as usize;
    let th = target_h as usize;
    let target_rect = Rect::new(0, 0, target_w as i32, target_h as i32);
    let outpaint_prompt = if raw_prompt.is_empty() {
        "Seamlessly extend the background scenery and lighting to fill expanded framing borders naturally".to_string()
    } else {
        normalize_vietnamese_telex_and_context(raw_prompt)
    };
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let engine_req = engine_req.to_string();
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let model_req = match p.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(st)) => {
            let trimmed = st.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => {
            return Err(EngineError::BadParams { cmd: CMD.into(), msg: "`model` must be a string".into() });
        }
    };
    let raw_prompt_owned = raw_prompt.to_string();
    let doc_snap = std::sync::Arc::clone(&active_st.doc);

    crate::jobs::run(
        s,
        "Generative Recompose",
        true,
        move |ctx| {
            ctx.check()?;
            ctx.progress(0.10, "Preparing Generative Recompose…");
            let comp_old = talos_photoshop_compose::render(&doc_snap, old_bounds).px;
            let mut old_pixels = vec![0.0f32; (old_w as usize).saturating_mul(old_h as usize).saturating_mul(n_ch)];
            for (dst, src) in old_pixels.chunks_exact_mut(n_ch).zip(comp_old.iter()) {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = src[3];
            }

            let sel_mask: Option<Vec<f32>> = doc_snap.selection.as_ref().map(|sel| {
                let mut m = Vec::with_capacity((old_w as usize) * (old_h as usize));
                for y in 0..old_h as i32 {
                    for x in 0..old_w as i32 {
                        m.push(sel.sample_channel(x, y, 0).clamp(0.0, 1.0));
                    }
                }
                m
            });

            ctx.check()?;
            let (plan, placed_pixels, hole_mask) =
                execute_recompose(old_w as usize, old_h as usize, n_ch, &old_pixels, sel_mask.as_deref(), tw, th, protect_subject, seam_amount / 100.0);

            let has_holes = hole_mask.iter().any(|&h| h);
            let variations_count = 3usize;
            let mut variations: Vec<Vec<f32>> = Vec::with_capacity(variations_count);
            #[allow(unused_mut)]
            let mut actual_engine = "local";

            if has_holes {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if engine_req == "auto" && crate::local_sd::probe_server(None).reachable {
                        ctx.progress(0.30, "Outpainting borders via local SD server…");
                        let seq = AI_GENERATION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let ref_clause = ref_style.as_ref().map(|r| r.prompt_clause.as_str());
                        let ref_png = ref_style.as_ref().map(|r| r.png_bytes.as_slice()).filter(|b| !b.is_empty());
                        if let Ok((sd_out, backend_id)) = fetch_local_sd_variation(
                            &outpaint_prompt,
                            0,
                            505_u64.wrapping_add(seq),
                            tw,
                            th,
                            n_ch,
                            Some(&placed_pixels),
                            Some(&hole_mask),
                            0.78,
                            ref_clause,
                            ref_png,
                            model_req.as_deref(),
                            ctx,
                        ) {
                            actual_engine = backend_id;
                            variations.push(sd_out);
                        }
                    }
                }
                ctx.progress(0.65, "Generating border variations…");
                while variations.len() < variations_count {
                    ctx.check()?;
                    let v_idx = variations.len();
                    let mut local_out = inpaint_variation(tw, th, n_ch, &hole_mask, &placed_pixels, &outpaint_prompt, v_idx);
                    if let Some(ref rs) = ref_style {
                        apply_reference_tint_to_pixels(&mut local_out, &hole_mask, n_ch, rs.tint);
                    }
                    variations.push(local_out);
                }
            }

            let hole_only_vars: Vec<Vec<f32>> = variations
                .iter()
                .map(|full| {
                    let mut masked = vec![0.0f32; full.len()];
                    for ((dst, src), &in_hole) in masked.chunks_exact_mut(n_ch).zip(full.chunks_exact(n_ch)).zip(&hole_mask) {
                        if in_hole {
                            dst.copy_from_slice(src);
                            if n_ch >= 4 {
                                dst[3] = 1.0;
                            }
                        }
                    }
                    masked
                })
                .collect();

            Ok((plan, placed_pixels, hole_only_vars, actual_engine.to_string(), ref_style))
        },
        move |s, (plan, placed_pixels, hole_only_vars, actual_engine, ref_style)| {
            let single_raster = s.active().is_some_and(|st| {
                st.doc.layers.len() == 1 && matches!(st.doc.layers.first().map(|l| &l.content), Some(talos_photoshop_doc::LayerContent::Raster(_)))
            });

            let ref_summary = ref_style.as_ref().map(|r| r.summary.clone());
            let recompose_meta = GenerativeData {
                prompt: raw_prompt_owned.clone(),
                active_variation: 0,
                variations_count: hole_only_vars.len().max(1),
                engine: actual_engine.clone(),
                reference_summary: ref_summary,
                kind: Some("recompose".to_string()),
                style_strength: None,
                preserve_color: None,
                preserve_detail: None,
            };

            let recompose_layer_id = s.edit("Generative Recompose", |d, active| {
                d.size = talos_photoshop_doc::Size::new(target_w, target_h);
                d.selection = None;

                if single_raster {
                    if let Some(l0) = d.layers.get_mut(0)
                        && let Some(surf) = l0.surface_mut()
                    {
                        let mut new_surf = talos_photoshop_raster::Surface::new(surf.format());
                        new_surf.write_region(target_rect, &placed_pixels);
                        *surf = new_surf;
                    }
                } else {
                    for layer in &mut d.layers {
                        if let talos_photoshop_doc::LayerContent::Raster(surf) = &mut layer.content {
                            *surf = transform_raster_for_recompose(surf, old_bounds, plan.scale, plan.offset_x, plan.offset_y);
                        }
                    }
                }

                if let Some(primary_hole) = hole_only_vars.first() {
                    let layer_name = d.next_layer_name(&format!("Generative - Recompose {ratio_label}"));
                    let mut gen_layer = Layer::raster(layer_name, fmt);
                    gen_layer.generative = Some(recompose_meta.clone());
                    crate::pixels_mut(&mut gen_layer)?.write_region(target_rect, primary_hole);
                    let top_id = d.layers.last().map(|l| l.id);
                    let nid = d.insert_above(top_id, gen_layer);
                    *active = Some(nid);
                    Ok(Some(nid))
                } else {
                    Ok(None)
                }
            })?;

            let doc_id = s.active().map_or(0, |st| st.doc.id.0);
            if let Some(lid) = recompose_layer_id
                && let Ok(mut store) = VARIATIONS_STORE.lock()
            {
                for (idx, var_data) in hole_only_vars.iter().enumerate() {
                    let thumb = build_variation_thumb(idx, tw, th, n_ch, var_data);
                    store.insert((doc_id, lid.0, idx), VariationEntry { rect: target_rect, data: var_data.clone(), thumb });
                }
            }

            if let Some(st) = s.active_mut() {
                st.last_damage = Some(target_rect);
            }

            Ok(json!({
                "changed": true,
                "width": target_w,
                "height": target_h,
                "oldWidth": old_w,
                "oldHeight": old_h,
                "aspectRatio": ratio_label,
                "engine": actual_engine,
                "layerId": recompose_layer_id.map(|id| id.0),
                "variationsCount": hole_only_vars.len(),
                "subjectBox": [plan.subject.x0, plan.subject.y0, plan.subject.x1, plan.subject.y1],
                "scale": plan.scale,
                "offset": [plan.offset_x, plan.offset_y],
            }))
        },
    )
}

/// Execute `edit.generative.selectVariation`.
fn select_variation(s: &mut Session, p: &Value) -> Result<Value> {
    let active_st = s.active().ok_or(EngineError::NoDocument)?;
    let layer_id_raw = p
        .get("layerId")
        .and_then(Value::as_u64)
        .ok_or_else(|| EngineError::BadParams { cmd: "edit.generative.selectVariation".into(), msg: "give `layerId`".into() })?;
    let var_idx = p.get("variationIndex").and_then(Value::as_u64).unwrap_or(0) as usize;

    let doc_id = active_st.doc.id.0;
    let lid = LayerId(layer_id_raw);
    let existing_layer = active_st.doc.layer(lid).ok_or(EngineError::NoLayer(lid))?;
    let is_restyle = existing_layer.generative.as_ref().and_then(|g| g.kind.as_deref()) == Some("restyle");
    let restyle_sliders = existing_layer.generative.as_ref().map(|g| {
        talos_photoshop_algo::restyle::RestyleParams::from_percent(
            f32::from(g.style_strength.unwrap_or(75)),
            f32::from(g.preserve_color.unwrap_or(35)),
            f32::from(g.preserve_detail.unwrap_or(50)),
        )
    });

    if is_restyle
        && let Ok(rstore) = RESTYLE_STORE.lock()
        && let Some(entry) = rstore.get(&(doc_id, layer_id_raw)).cloned()
        && let Some(styled_var) = entry.variations_styled.get(var_idx)
    {
        let mixed = mix_restyle_with_mask(
            entry.rect.width() as usize,
            entry.rect.height() as usize,
            entry.n_ch,
            &entry.orig,
            styled_var,
            entry.mask.as_deref(),
            restyle_sliders.unwrap_or_default(),
        );
        drop(rstore);
        s.edit("Select Generative Variation", |d, _| {
            let layer = d.layer_mut(lid).ok_or(EngineError::NoLayer(lid))?;
            if let Some(meta) = layer.generative.as_mut() {
                meta.active_variation = var_idx;
            }
            crate::pixels_mut(layer)?.write_region(entry.rect, &mixed);
            Ok(entry.rect)
        })?;
        return Ok(json!({
            "layerId": layer_id_raw,
            "activeVariation": var_idx,
        }));
    }

    if existing_layer.is_group() {
        let cached_children = DECOMPOSED_VAR_STORE.lock().ok().and_then(|s| s.get(&(doc_id, layer_id_raw, var_idx)).cloned());
        let var_entry_opt = VARIATIONS_STORE.lock().ok().and_then(|s| s.get(&(doc_id, layer_id_raw, var_idx)).cloned());

        let new_children = if let Some(c) = cached_children {
            Some(c)
        } else if let Some(ref ve) = var_entry_opt {
            let base = active_st.doc.pixel_format();
            let fmt = PixelFormat::new(base.mode, base.sample, true);
            let ctx = crate::jobs::JobCtx::new();
            let bundle = crate::generative_decompose::decompose_pixels_to_layers(
                &active_st.doc,
                ve.rect,
                fmt,
                &ve.data,
                "Original AI Render (Backup)",
                true,
                true,
                None,
                &ctx,
            )?;
            if let Ok(mut dstore) = DECOMPOSED_VAR_STORE.lock() {
                dstore.insert((doc_id, layer_id_raw, var_idx), bundle.children.clone());
            }
            Some(bundle.children)
        } else {
            None
        };

        if let (Some(children), Some(ve)) = (new_children, var_entry_opt) {
            s.edit("Select Generative Variation", |d, _| {
                let layer = d.layer_mut(lid).ok_or(EngineError::NoLayer(lid))?;
                if let Some(meta) = layer.generative.as_mut() {
                    meta.active_variation = var_idx;
                }
                if let LayerContent::Group(g) = &mut layer.content {
                    g.children = children;
                }
                Ok(ve.rect)
            })?;
        }
        return Ok(json!({
            "layerId": layer_id_raw,
            "activeVariation": var_idx,
        }));
    }

    // Retrieve cached variation data if available
    let variation_opt = {
        let store = VARIATIONS_STORE.lock().map_err(|_| EngineError::Other("variations store lock poisoned".into()))?;
        store.get(&(doc_id, layer_id_raw, var_idx)).cloned()
    };

    if let Some(var_entry) = variation_opt {
        s.edit("Select Generative Variation", |d, _| {
            let layer = d.layer_mut(lid).ok_or(EngineError::NoLayer(lid))?;
            if let Some(meta) = layer.generative.as_mut() {
                meta.active_variation = var_idx;
            }
            crate::pixels_mut(layer)?.write_region(var_entry.rect, &var_entry.data);
            Ok(var_entry.rect)
        })?;
    }

    Ok(json!({
        "layerId": layer_id_raw,
        "activeVariation": var_idx,
    }))
}

/// Command specifications for generative AI capabilities.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "edit.generativeFill",
            label: "Generative Fill...",
            menu: &["Edit"],
            shortcut: None,
            params: r#"{"prompt":string,"engine":"auto|local"="auto","newLayer":bool=true,"variations":int=3,"referenceImage":string?}"#,
            enabled: has_doc,
            run: generative_fill,
            journal: true,
        },
        CommandSpec {
            id: "edit.generativeExpand",
            label: "Generative Expand...",
            menu: &["Edit"],
            shortcut: None,
            params: r#"{"prompt":string="","width":px,"height":px,"engine":"auto|local"="auto"}"#,
            enabled: has_doc,
            run: generative_expand,
            journal: true,
        },
        CommandSpec {
            id: "edit.generativeRestyle",
            label: "Generative Restyle...",
            menu: &["Edit"],
            shortcut: None,
            params: r#"{"prompt":string="","styleStrength":0..100=75,"preserveColor":0..100=35,"preserveDetail":0..100=50,"engine":"auto|local"="auto","model":string?,"newLayer":bool=true,"variations":int=3,"referenceImage":string?}"#,
            enabled: has_doc,
            run: generative_restyle,
            journal: true,
        },
        CommandSpec {
            id: "edit.generative.restyleAdjust",
            label: "Adjust Restyle Sliders",
            menu: &[],
            shortcut: None,
            params: r#"{"layerId":id?,"styleStrength":0..100?,"preserveColor":0..100?,"preserveDetail":0..100?}"#,
            enabled: has_doc,
            run: restyle_adjust,
            journal: true,
        },
        CommandSpec {
            id: "image.generativeRecompose",
            label: "Generative Recompose...",
            menu: &["Image"],
            shortcut: None,
            params: r#"{"aspectRatio":"16:9|9:16|1:1|4:5|3:2|2:3"?,"width":px?,"height":px?,"protectSubject":bool=true,"seamAmount":0..100=35,"prompt":string="","engine":"auto|local"="auto","model":string?,"referenceImage":string?}"#,
            enabled: has_doc,
            run: generative_recompose,
            journal: true,
        },
        CommandSpec {
            id: "edit.generative.selectVariation",
            label: "Select Generative Variation",
            menu: &[],
            shortcut: None,
            params: r#"{"layerId":id,"variationIndex":int}"#,
            enabled: has_doc,
            run: select_variation,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use talos_photoshop_doc::Size;

    fn session_with_doc(w: u32, h: u32) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": w, "height": h, "background": "white"})).unwrap();
        s
    }

    #[test]
    fn clean_prompt_safe_validates_length_and_fallbacks() {
        assert_eq!(clean_prompt_safe(None).unwrap(), "Seamlessly blend and generate content matching the surrounding context.");
        assert_eq!(clean_prompt_safe(Some("   ")).unwrap(), "Seamlessly blend and generate content matching the surrounding context.");
        assert_eq!(clean_prompt_safe(Some("a vintage sailboat on water")).unwrap(), "a vintage sailboat on water");
        let detailed_banner = "x".repeat(1500);
        assert_eq!(clean_prompt_safe(Some(&detailed_banner)).unwrap().chars().count(), 1500);
        let too_long = "x".repeat(MAX_PROMPT_CHARS + 1);
        assert!(clean_prompt_safe(Some(&too_long)).is_err());
    }

    #[test]
    fn generative_fill_requires_active_document() {
        let mut s = Session::new();
        let err = s.execute("edit.generativeFill", json!({"prompt": "test"})).unwrap_err();
        assert!(matches!(err, EngineError::Disabled(..) | EngineError::NoDocument));
    }

    #[test]
    fn generative_fill_validates_engine_and_prompt() {
        let mut s = session_with_doc(100, 100);
        let err = s.execute("edit.generativeFill", json!({"prompt": "cat", "engine": "unknown_ai"})).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { .. }));

        let too_long = "x".repeat(MAX_PROMPT_CHARS + 1);
        let err = s.execute("edit.generativeFill", json!({"prompt": too_long})).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { .. }));
    }

    #[test]
    fn generative_fill_creates_new_layer() {
        let mut s = session_with_doc(64, 64);
        let layers_before = s.active().unwrap().doc.layers.len();

        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "a green field with flowers",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "local"
                }),
            )
            .unwrap();

        assert!(res.get("layerId").is_some());
        assert_eq!(res["activeVariation"], 0);
        assert_eq!(res["variationsCount"], 3);
        assert_eq!(s.active().unwrap().doc.layers.len(), layers_before + 1);
    }

    #[test]
    fn generative_fill_blank_prompt_creates_remove_layer() {
        let mut s = session_with_doc(64, 64);
        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "",
                    "newLayer": true,
                    "engine": "local"
                }),
            )
            .unwrap();

        let layer_id = res["layerId"].as_u64().unwrap();
        let doc = &s.active().unwrap().doc;
        let layer = doc.layer(talos_photoshop_doc::LayerId(layer_id)).unwrap();
        assert!(layer.name.contains("Remove"));
    }

    #[test]
    fn generative_expand_validates_dimensions() {
        let mut s = session_with_doc(100, 100);
        // Smaller width/height than current canvas must be rejected
        let err = s.execute("edit.generativeExpand", json!({"width": 80, "height": 100})).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { .. }));

        let err = s.execute("edit.generativeExpand", json!({"width": 0, "height": 0})).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { .. }));
    }

    #[test]
    fn generative_expand_enlarges_canvas() {
        let mut s = session_with_doc(50, 50);
        let res = s
            .execute(
                "edit.generativeExpand",
                json!({
                    "width": 80,
                    "height": 70,
                    "prompt": "extend nature scenery",
                    "engine": "local"
                }),
            )
            .unwrap();

        assert_eq!(res["changed"], true);
        assert_eq!(res["width"], 80);
        assert_eq!(res["height"], 70);
        assert_eq!(s.active().unwrap().doc.size, Size::new(80, 70));
    }

    #[test]
    fn select_variation_validates_layer_and_switches() {
        let mut s = session_with_doc(50, 50);
        let err = s.execute("edit.generative.selectVariation", json!({"layerId": 999999, "variationIndex": 1})).unwrap_err();
        assert!(matches!(err, EngineError::NoLayer(_)));

        let fill_res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "sunset",
                    "variations": 3,
                    "engine": "local"
                }),
            )
            .unwrap();

        let layer_id = fill_res["layerId"].as_u64().unwrap();
        let res = s
            .execute(
                "edit.generative.selectVariation",
                json!({
                    "layerId": layer_id,
                    "variationIndex": 2
                }),
            )
            .unwrap();
        assert_eq!(res["activeVariation"], 2);
    }

    #[test]
    fn translate_and_enrich_prompt_translates_vietnamese_correctly() {
        let t1 = translate_and_enrich_prompt("ô tô 1");
        assert!(t1.contains("automobile") || t1.contains("car"));
        assert!(t1.contains("one single car") || t1.contains("three-quarter"));
        assert!(t1.contains("no split screen"));

        let t2 = translate_and_enrich_prompt("tạo background ô tô 1");
        assert!(t2.contains("automotive background") || t2.contains("car"));
        assert!(t2.contains("scenic background") || t2.contains("panoramic"));
    }

    #[test]
    fn translate_and_enrich_prompt_supports_cutout_requests() {
        let t = translate_and_enrich_prompt("ô tô tách nền");
        assert!(t.contains("isolated on solid plain background") || t.contains("isolated"));
        assert!(t.contains("automobile") || t.contains("car"));
        assert!(t.contains("no split screen"));
    }

    #[test]
    fn generative_fill_sanitizes_slashes_and_supports_cutout() {
        let mut s = session_with_doc(100, 100);
        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "ô tô\\ tách nền",
                    "newLayer": true,
                    "engine": "local"
                }),
            )
            .unwrap();

        let layer_id = res["layerId"].as_u64().unwrap();
        let doc = &s.active().unwrap().doc;
        let layer = doc.layer(talos_photoshop_doc::LayerId(layer_id)).unwrap();
        assert!(!layer.name.contains('\\'));
        assert!(layer.name.contains("ô tô"));
    }

    #[test]
    fn variation_prompts_are_distinct_for_vehicles_and_subjects() {
        let v0 = translate_and_enrich_prompt_variation("ô tô", 0);
        let v1 = translate_and_enrich_prompt_variation("ô tô", 1);
        let v2 = translate_and_enrich_prompt_variation("ô tô", 2);
        assert_ne!(v0, v1);
        assert_ne!(v1, v2);
        assert_ne!(v0, v2);
        assert!(v0.contains("crimson red"));
        assert!(v1.contains("sapphire blue"));
        assert!(v2.contains("amber-gold"));

        // White car request uses dark charcoal studio background so white paint never bleeds into backdrop
        let vw = translate_and_enrich_prompt_variation("ô tô trắng", 0);
        assert!(vw.contains("dark charcoal"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn studio_alpha_mask_isolates_single_car_and_removes_duplicate_panel_and_watermark() {
        let sw = 120usize;
        let sh = 100usize;
        let ch = 3usize;
        // Neutral light gray studio background (0.82, 0.82, 0.82)
        let mut samples = vec![0.82f32; sw * sh * ch];

        // Primary car in top half: x = 20..100, y = 12..42 (red body with a bright window inside and dark tires)
        for y in 12..42 {
            for x in 20..100 {
                let idx = (y * sw + x) * ch;
                if (20..30).contains(&y) && (40..75).contains(&x) {
                    // Interior window with gray/white reflection (must be preserved by interior hole closing!)
                    samples[idx] = 0.82;
                    samples[idx + 1] = 0.82;
                    samples[idx + 2] = 0.82;
                } else if y >= 35 && ((28..42).contains(&x) || (75..89).contains(&x)) {
                    // Dark tires
                    samples[idx] = 0.08;
                    samples[idx + 1] = 0.08;
                    samples[idx + 2] = 0.08;
                } else {
                    // Red car body
                    samples[idx] = 0.85;
                    samples[idx + 1] = 0.12;
                    samples[idx + 2] = 0.15;
                }
            }
        }

        // Smaller duplicate car panel in bottom half: x = 30..90, y = 60..80
        for y in 60..80 {
            for x in 30..90 {
                let idx = (y * sw + x) * ch;
                samples[idx] = 0.85;
                samples[idx + 1] = 0.12;
                samples[idx + 2] = 0.15;
            }
        }

        // Tiny watermark in bottom-right corner: x = 105..112, y = 90..95
        for y in 90..95 {
            for x in 105..112 {
                let idx = (y * sw + x) * ch;
                samples[idx] = 0.20;
                samples[idx + 1] = 0.20;
                samples[idx + 2] = 0.20;
            }
        }

        let (alpha, (x0, y0, x1, y1)) = compute_studio_alpha_mask_and_bbox(sw, sh, &samples, ch, true);

        // Tight bbox must match ONLY the primary top car (20..100, 12..42)
        assert_eq!((x0, y0, x1, y1), (20, 12, 100, 42));
        // Interior window at (55, 25) must be 100% solid (alpha == 1.0), not eaten away!
        assert_eq!(alpha[25 * sw + 55], 1.0);
        // Dark tire at (35, 38) must be solid!
        assert!(alpha[38 * sw + 35] > 0.7);
        // Duplicate bottom car at (50, 70) and watermark at (108, 92) must be completely removed (alpha == 0.0)!
        assert_eq!(alpha[70 * sw + 50], 0.0);
        assert_eq!(alpha[92 * sw + 108], 0.0);
        // Outer border at (0, 0) must be transparent (alpha == 0.0)!
        assert_eq!(alpha[0], 0.0);
    }

    #[test]
    #[ignore]
    fn live_e2e_car_variations_visual_verify() {
        let mut s = Session::new();
        let w = 600u32;
        let h = 400u32;
        s.execute("file.new", json!({"width": w, "height": h, "background": "transparent"})).unwrap();
        s.execute("select.rect", json!({"x": 40, "y": 40, "width": 520, "height": 320})).unwrap();

        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "ô tô",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "auto"
                }),
            )
            .unwrap();

        assert_eq!(res["engine"], "ai", "Expected real AI engine to succeed");
        assert_eq!(res["variationsCount"], 3);
        let layer_id = res["layerId"].as_u64().unwrap();

        let out_dir = std::env::temp_dir().join("talos_photoshop_e2e");
        let _ = std::fs::create_dir_all(&out_dir);

        for v_idx in 0..3 {
            s.execute(
                "edit.generative.selectVariation",
                json!({
                    "layerId": layer_id,
                    "variationIndex": v_idx
                }),
            )
            .unwrap();

            let doc = &s.active().unwrap().doc;
            let layer = doc.layer(talos_photoshop_doc::LayerId(layer_id)).unwrap();
            let surf = layer.surface().unwrap();
            let raw = surf.read_region(talos_photoshop_geom::Rect::new(0, 0, w as i32, h as i32));

            // Composite over a checkerboard so transparency is 100% visually verifiable
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..(h as usize) {
                for x in 0..(w as usize) {
                    let idx = (y * (w as usize) + x) * 4;
                    let r = raw[idx];
                    let g = raw[idx + 1];
                    let b = raw[idx + 2];
                    let a = raw[idx + 3];
                    let checker = if ((x / 16) + (y / 16)) % 2 == 0 { 0.92f32 } else { 0.76f32 };
                    rgba.push(r * a + checker * (1.0 - a));
                    rgba.push(g * a + checker * (1.0 - a));
                    rgba.push(b * a + checker * (1.0 - a));
                    rgba.push(1.0);
                }
            }

            let img = talos_photoshop_codecs::Image::from_normalized(
                w,
                h,
                talos_photoshop_codecs::ChannelLayout::Rgba,
                talos_photoshop_codecs::SampleType::U8,
                &rgba,
            )
            .unwrap();
            let png_bytes =
                talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &talos_photoshop_codecs::EncodeOptions::default()).unwrap();
            let p = out_dir.join(format!("car_var_{}.png", v_idx + 1));
            std::fs::write(&p, png_bytes).unwrap();
            println!("Saved variation {} to {}", v_idx + 1, p.display());
        }
    }

    #[test]
    fn multiple_prompts_on_same_canvas_create_independent_generative_layers_and_clear_selection() {
        let mut s = session_with_doc(200, 120);
        let initial_layers = s.active().unwrap().doc.layers.len();

        // 1. Select left region and generate prompt 1 ("ô tô")
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 80, "height": 80})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_some());

        let res1 = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "ô tô",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "local"
                }),
            )
            .unwrap();
        let lid1 = res1["layerId"].as_u64().unwrap();
        assert!(s.active().unwrap().doc.selection.is_none(), "Selection must be cleared after newLayer Generative Fill");

        // 2. Select right region and generate prompt 2 ("con mèo")
        s.execute("select.rect", json!({"x": 100, "y": 10, "width": 80, "height": 80})).unwrap();
        let res2 = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "con mèo",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "local"
                }),
            )
            .unwrap();
        let lid2 = res2["layerId"].as_u64().unwrap();
        assert_ne!(lid1, lid2);
        assert!(s.active().unwrap().doc.selection.is_none());

        // 3. Generate prompt 3 ("quả táo") directly without selection (creates 3rd Generative layer)
        let res3 = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "quả táo",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "local"
                }),
            )
            .unwrap();
        let lid3 = res3["layerId"].as_u64().unwrap();
        assert_ne!(lid2, lid3);
        assert_eq!(s.active().unwrap().doc.layers.len(), initial_layers + 3);

        // Verify all 3 Generative layers exist on the same document and support variation switching
        for lid in [lid1, lid2, lid3] {
            for v in 0..3 {
                let sw_res = s
                    .execute(
                        "edit.generative.selectVariation",
                        json!({
                            "layerId": lid,
                            "variationIndex": v
                        }),
                    )
                    .unwrap();
                assert_eq!(sw_res["activeVariation"], v);
            }
        }
    }

    #[test]
    #[ignore]
    fn live_e2e_multi_prompt_same_canvas_visual_verify() {
        let mut s = Session::new();
        let w = 800u32;
        let h = 420u32;
        s.execute("file.new", json!({"width": w, "height": h, "background": "transparent"})).unwrap();

        // Generation 1 on left half: "ô tô"
        s.execute("select.rect", json!({"x": 20, "y": 40, "width": 360, "height": 320})).unwrap();
        let res1 = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "ô tô",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "auto"
                }),
            )
            .unwrap();
        assert_eq!(res1["engine"], "ai");
        let lid1 = res1["layerId"].as_u64().unwrap();

        // Generation 2 on right half of the SAME canvas: "con mèo"
        s.execute("select.rect", json!({"x": 420, "y": 40, "width": 360, "height": 320})).unwrap();
        let res2 = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "con mèo",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "auto"
                }),
            )
            .unwrap();
        assert_eq!(res2["engine"], "ai");
        let lid2 = res2["layerId"].as_u64().unwrap();

        let out_dir = std::env::temp_dir().join("talos_photoshop_e2e");
        let _ = std::fs::create_dir_all(&out_dir);

        for v_idx in 0..3 {
            s.execute(
                "edit.generative.selectVariation",
                json!({
                    "layerId": lid1,
                    "variationIndex": v_idx
                }),
            )
            .unwrap();
            s.execute(
                "edit.generative.selectVariation",
                json!({
                    "layerId": lid2,
                    "variationIndex": v_idx
                }),
            )
            .unwrap();

            let doc = &s.active().unwrap().doc;
            let raw1 = doc
                .layer(talos_photoshop_doc::LayerId(lid1))
                .unwrap()
                .surface()
                .unwrap()
                .read_region(talos_photoshop_geom::Rect::new(0, 0, w as i32, h as i32));
            let raw2 = doc
                .layer(talos_photoshop_doc::LayerId(lid2))
                .unwrap()
                .surface()
                .unwrap()
                .read_region(talos_photoshop_geom::Rect::new(0, 0, w as i32, h as i32));

            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..(h as usize) {
                for x in 0..(w as usize) {
                    let idx = (y * (w as usize) + x) * 4;
                    let checker = if ((x / 16) + (y / 16)) % 2 == 0 { 0.92f32 } else { 0.76f32 };
                    let (mut r, mut g, mut b) = (checker, checker, checker);
                    for raw in [&raw1, &raw2] {
                        let a = raw[idx + 3];
                        r = raw[idx] * a + r * (1.0 - a);
                        g = raw[idx + 1] * a + g * (1.0 - a);
                        b = raw[idx + 2] * a + b * (1.0 - a);
                    }
                    rgba.push(r);
                    rgba.push(g);
                    rgba.push(b);
                    rgba.push(1.0);
                }
            }

            let img = talos_photoshop_codecs::Image::from_normalized(
                w,
                h,
                talos_photoshop_codecs::ChannelLayout::Rgba,
                talos_photoshop_codecs::SampleType::U8,
                &rgba,
            )
            .unwrap();
            let png_bytes =
                talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &talos_photoshop_codecs::EncodeOptions::default()).unwrap();
            let p = out_dir.join(format!("multi_prompt_var_{}.png", v_idx + 1));
            std::fs::write(&p, png_bytes).unwrap();
            println!("Saved multi-prompt composite variation {} to {}", v_idx + 1, p.display());
        }
    }

    #[test]
    fn contextual_panel_and_telex_prompt_is_understood_as_scene_not_studio_object() {
        let raw = "làm panel về 1 traaujn b 1";
        let norm = normalize_vietnamese_telex_and_context(raw);
        assert_eq!(norm, "làm panel về 1 trận bóng đá");
        assert!(is_scene_or_contextual_prompt(raw));
        assert!(!is_subject_prompt(raw));

        let enriched = translate_and_enrich_prompt_variation(raw, 0);
        assert!(enriched.contains("soccer football match"));
        assert!(!enriched.contains("one single solitary subject"));
        assert!(!enriched.contains("studio product photography"));

        // Verify "tạo panel sân bóng cho t 1" strips conversational "cho t" and never leaks "panel" token
        let raw2 = "tạo panel sân bóng cho t 1";
        let norm2 = normalize_vietnamese_telex_and_context(raw2);
        assert_eq!(norm2, "tạo panel sân bóng");
        assert!(is_scene_or_contextual_prompt(raw2));
        assert!(!is_subject_prompt(raw2));

        let enriched2 = translate_and_enrich_prompt_variation(raw2, 0);
        assert!(enriched2.contains("soccer football stadium pitch"));
        assert!(!enriched2.contains(" panel "));
        assert!(!enriched2.contains("for t"));
        assert!(!enriched2.contains("for me"));
    }

    #[test]
    fn sanitize_scene_crop_bounds_removes_horizontal_split_divider_bar() {
        let sw = 128usize;
        let sh = 128usize;
        let ch = 4usize;
        let mut samples = vec![0.0f32; sw * sh * ch];
        for y in 0..sh {
            for x in 0..sw {
                let idx = (y * sw + x) * ch;
                if (66..=74).contains(&y) {
                    // Horizontal white divider bar in the middle (like 2-panel diptych)
                    samples[idx] = 0.96;
                    samples[idx + 1] = 0.96;
                    samples[idx + 2] = 0.96;
                    samples[idx + 3] = 1.0;
                } else {
                    // Textured stadium green/blue scene in top and bottom halves
                    let wave = ((x * 7 + y * 3) % 17) as f32 / 17.0;
                    samples[idx] = 0.10 + 0.25 * wave;
                    samples[idx + 1] = 0.35 + 0.40 * wave;
                    samples[idx + 2] = 0.15 + 0.20 * (1.0 - wave);
                    samples[idx + 3] = 1.0;
                }
            }
        }
        let (x0, y0, x1, y1) = sanitize_scene_crop_bounds(sw, sh, &samples, ch);
        assert_eq!(x0, 0);
        assert_eq!(y0, 0);
        assert_eq!(x1, sw);
        assert!(y1 <= 66, "Expected horizontal split divider bar at y=66..74 to be cropped out, got y1={y1}");
    }

    #[test]
    #[ignore]
    fn live_e2e_panel_context_visual_verify() {
        let mut s = Session::new();
        let w = 600u32;
        let h = 600u32;
        s.execute("file.new", json!({"width": w, "height": h, "background": "white"})).unwrap();
        // Select a near-square region (420x440) matching the user's screenshot
        s.execute("select.rect", json!({"x": 90, "y": 80, "width": 420, "height": 440})).unwrap();

        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "tạo panel sân bóng cho t",
                    "newLayer": true,
                    "variations": 3,
                    "engine": "auto"
                }),
            )
            .unwrap();
        assert_eq!(res["engine"], "ai");
        let lid = res["layerId"].as_u64().unwrap();

        let out_dir = std::env::temp_dir().join("talos_photoshop_e2e");
        let _ = std::fs::create_dir_all(&out_dir);

        for v_idx in 0..3 {
            s.execute(
                "edit.generative.selectVariation",
                json!({
                    "layerId": lid,
                    "variationIndex": v_idx
                }),
            )
            .unwrap();

            let doc = &s.active().unwrap().doc;
            let comp = talos_photoshop_compose::render(doc, doc.bounds()).px;
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for px in comp {
                rgba.push(px[0]);
                rgba.push(px[1]);
                rgba.push(px[2]);
                rgba.push(1.0);
            }
            let img = talos_photoshop_codecs::Image::from_normalized(
                w,
                h,
                talos_photoshop_codecs::ChannelLayout::Rgba,
                talos_photoshop_codecs::SampleType::U8,
                &rgba,
            )
            .unwrap();
            let png_bytes =
                talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &talos_photoshop_codecs::EncodeOptions::default()).unwrap();
            let p = out_dir.join(format!("stadium_panel_var_{}.png", v_idx + 1));
            std::fs::write(&p, png_bytes).unwrap();
            println!("Saved stadium panel variation {} (layer {}) to {}", v_idx + 1, lid, p.display());
        }

        // Step 2: Now generate "quả bóng" directly on top of the stadium panel (without selection, matching taskbar prompt workflow)
        s.execute(
            "edit.generative.selectVariation",
            json!({
                "layerId": lid,
                "variationIndex": 0
            }),
        )
        .unwrap();
        let res_ball = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "quả bóng",
                    "newLayer": true,
                    "variations": 1,
                    "engine": "auto"
                }),
            )
            .unwrap();
        assert_eq!(res_ball["engine"], "ai");

        let doc = &s.active().unwrap().doc;
        let comp = talos_photoshop_compose::render(doc, doc.bounds()).px;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for px in comp {
            rgba.push(px[0]);
            rgba.push(px[1]);
            rgba.push(px[2]);
            rgba.push(1.0);
        }
        let img =
            talos_photoshop_codecs::Image::from_normalized(w, h, talos_photoshop_codecs::ChannelLayout::Rgba, talos_photoshop_codecs::SampleType::U8, &rgba)
                .unwrap();
        let png_bytes = talos_photoshop_codecs::encode(&img, talos_photoshop_codecs::Format::Png, &talos_photoshop_codecs::EncodeOptions::default()).unwrap();
        let p_ball = out_dir.join("stadium_with_soccer_ball.png");
        std::fs::write(&p_ball, png_bytes).unwrap();
        println!("Saved stadium + soccer ball composite to {}", p_ball.display());
    }

    #[test]
    fn reference_image_validation_thumbnails_and_generative_metadata_persist() {
        use talos_photoshop_paint::tile::b64_encode;

        let mut s = session_with_doc(96, 64);
        s.execute("select.rect", json!({"x": 16, "y": 12, "width": 64, "height": 40})).unwrap();

        // Reject non-string / invalid referenceImage gracefully
        assert!(s.execute("edit.generativeFill", json!({"prompt": "lantern", "engine": "local", "referenceImage": 123})).is_err());
        assert!(s.execute("edit.generativeFill", json!({"prompt": "lantern", "engine": "local", "referenceImage": "data:image/png;base64,!!!"})).is_err());

        // Build a synthetic golden-warm PNG reference image as a data URI
        let rw = 8u32;
        let rh = 8u32;
        let px: Vec<u8> = (0..rw * rh).flat_map(|_| [245u8, 175, 45]).collect();
        let ref_img = talos_photoshop_codecs::Image::from_u8(rw, rh, talos_photoshop_codecs::ChannelLayout::Rgb, px).unwrap();
        let ref_png = talos_photoshop_codecs::encode(&ref_img, talos_photoshop_codecs::Format::Png, &Default::default()).unwrap();
        let ref_uri = format!("data:image/png;base64,{}", b64_encode(&ref_png));

        let res = s
            .execute(
                "edit.generativeFill",
                json!({
                    "prompt": "đèn lồng",
                    "engine": "local",
                    "variations": 3,
                    "referenceImage": ref_uri
                }),
            )
            .unwrap();

        let lid = res["layerId"].as_u64().unwrap();
        assert_eq!(res["variationsCount"], 3);
        let summary = res["referenceSummary"].as_str().unwrap();
        assert!(summary.contains("warm golden"), "expected warm palette summary, got {summary}");

        // Verify metadata stored on Document Layer and survives variation switch + rename
        {
            let doc = &s.active().unwrap().doc;
            let layer = doc.layer(LayerId(lid)).unwrap();
            assert!(layer.is_generative());
            let meta = layer.generative.as_ref().unwrap();
            assert_eq!(meta.prompt, "đèn lồng");
            assert_eq!(meta.variations_count, 3);
            assert_eq!(meta.active_variation, 0);
            assert_eq!(meta.reference_summary.as_deref(), Some(summary));
        }

        // Verify variation thumbnails generated cleanly for Properties panel
        let thumbs = layer_variation_thumbnails(lid);
        assert_eq!(thumbs.len(), 3);
        for (i, t) in thumbs.iter().enumerate() {
            assert_eq!(t.index, i);
            assert!(t.width >= 8 && t.height >= 8);
            assert_eq!(t.rgba.len(), (t.width * t.height * 4) as usize);
        }

        // Switch variation -> updates persisted active_variation metadata
        s.execute("edit.generative.selectVariation", json!({"layerId": lid, "variationIndex": 2})).unwrap();
        let doc = &s.active().unwrap().doc;
        assert_eq!(doc.layer(LayerId(lid)).unwrap().generative.as_ref().unwrap().active_variation, 2);
    }

    #[test]
    fn generative_restyle_validates_inputs_and_adjusts_sliders_nondestructively() {
        use talos_photoshop_paint::tile::b64_encode;

        let mut s = session_with_doc(64, 48);
        s.execute("select.rect", json!({"x": 8, "y": 8, "width": 32, "height": 24})).unwrap();
        s.execute("edit.fill", json!({"color": "#d64527"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();

        // Validation guards
        assert!(s.execute("edit.generativeRestyle", json!({})).is_err());
        assert!(s.execute("edit.generativeRestyle", json!({"prompt": "   "})).is_err());
        assert!(s.execute("edit.generativeRestyle", json!({"prompt": "oil", "styleStrength": 150})).is_err());
        assert!(s.execute("edit.generativeRestyle", json!({"prompt": "oil", "preserveColor": "high"})).is_err());
        assert!(s.execute("edit.generativeRestyle", json!({"prompt": "oil", "engine": "magic"})).is_err());

        // Reference image only (empty prompt allowed when referenceImage is attached)
        let ref_px: Vec<u8> = (0..8 * 8).flat_map(|_| [30u8, 120, 235]).collect();
        let ref_img = talos_photoshop_codecs::Image::from_u8(8, 8, talos_photoshop_codecs::ChannelLayout::Rgb, ref_px).unwrap();
        let ref_png = talos_photoshop_codecs::encode(&ref_img, talos_photoshop_codecs::Format::Png, &Default::default()).unwrap();
        let ref_uri = format!("data:image/png;base64,{}", b64_encode(&ref_png));

        let res = s
            .execute(
                "edit.generativeRestyle",
                json!({
                    "prompt": "Impressionist watercolor painting",
                    "styleStrength": 80,
                    "preserveColor": 25,
                    "preserveDetail": 60,
                    "engine": "local",
                    "variations": 3,
                    "referenceImage": ref_uri
                }),
            )
            .unwrap();

        let lid = res["layerId"].as_u64().unwrap();
        assert_eq!(res["kind"], "restyle");
        assert_eq!(res["styleStrength"], 80);
        assert_eq!(res["preserveColor"], 25);
        assert_eq!(res["preserveDetail"], 60);
        assert_eq!(res["variationsCount"], 3);

        let thumbs = layer_variation_thumbnails(lid);
        assert_eq!(thumbs.len(), 3);

        // Live non-destructive slider adjustment
        let adj = s
            .execute(
                "edit.generative.restyleAdjust",
                json!({
                    "layerId": lid,
                    "styleStrength": 45,
                    "preserveColor": 90,
                    "preserveDetail": 85
                }),
            )
            .unwrap();
        assert_eq!(adj["styleStrength"], 45);
        assert_eq!(adj["preserveColor"], 90);
        assert_eq!(adj["preserveDetail"], 85);

        // Switch variation -> keeps updated sliders while updating active_variation
        s.execute("edit.generative.selectVariation", json!({"layerId": lid, "variationIndex": 1})).unwrap();
        let layer = s.active().unwrap().doc.layer(LayerId(lid)).unwrap();
        let meta = layer.generative.as_ref().unwrap();
        assert_eq!(meta.kind.as_deref(), Some("restyle"));
        assert_eq!(meta.active_variation, 1);
        assert_eq!(meta.style_strength, Some(45));
        assert_eq!(meta.preserve_color, Some(90));
        assert_eq!(meta.preserve_detail, Some(85));
    }

    #[test]
    fn generative_recompose_preserves_subject_across_aspect_ratios_and_rejects_bad_params() {
        let mut s = session_with_doc(160, 90);
        // Paint bright subject rectangle on the right half so saliency anchors off-center
        s.execute("select.rect", json!({"x": 100, "y": 15, "width": 44, "height": 60})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff9e22"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();

        // Validation guards (Rule 9)
        assert!(s.execute("image.generativeRecompose", json!({})).is_err());
        assert!(s.execute("image.generativeRecompose", json!({"aspectRatio": "bad"})).is_err());
        assert!(s.execute("image.generativeRecompose", json!({"width": 0, "height": 100})).is_err());
        assert!(s.execute("image.generativeRecompose", json!({"aspectRatio": "9:16", "seamAmount": 999})).is_err());

        // 16:9 -> 9:16 portrait recomposition
        let res_portrait = s
            .execute(
                "image.generativeRecompose",
                json!({
                    "aspectRatio": "9:16",
                    "protectSubject": true,
                    "seamAmount": 40,
                    "engine": "local"
                }),
            )
            .unwrap();
        assert_eq!(res_portrait["changed"], true);
        let pw = res_portrait["width"].as_u64().unwrap();
        let ph = res_portrait["height"].as_u64().unwrap();
        assert!(ph > pw, "expected portrait 9:16 dimensions, got {pw}x{ph}");
        assert_eq!(s.active().unwrap().doc.size, Size::new(pw as u32, ph as u32));

        if let Some(lid) = res_portrait["layerId"].as_u64() {
            let thumbs = layer_variation_thumbnails(lid);
            assert_eq!(thumbs.len(), 3);
            let meta = s.active().unwrap().doc.layer(LayerId(lid)).unwrap().generative.as_ref().unwrap();
            assert_eq!(meta.kind.as_deref(), Some("recompose"));
        }

        // Switch 9:16 -> 1:1 -> 4:5 cleanly
        let res_sq = s.execute("image.generativeRecompose", json!({"aspectRatio": "1:1", "engine": "local"})).unwrap();
        assert_eq!(res_sq["width"], res_sq["height"]);
        let res_45 = s.execute("image.generativeRecompose", json!({"aspectRatio": "4:5", "engine": "local"})).unwrap();
        let w45 = res_45["width"].as_u64().unwrap() as f64;
        let h45 = res_45["height"].as_u64().unwrap() as f64;
        assert!(((w45 / h45) - 0.8).abs() < 0.03, "expected 4:5 ratio, got {w45}x{h45}");

        // Undo reverts cleanly
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active().unwrap().doc.size, Size::new(160, 90));
    }

    #[test]
    fn vietnamese_vehicle_prompts_preserve_exact_category_never_turning_motorbike_into_car() {
        for moto_input in ["xe máy", "xe may", "chiếc xe máy", "mô tô", "xe tay ga", "xe phân khối lớn"] {
            assert_eq!(classify_vehicle_prompt(moto_input), VehicleCategory::Motorcycle, "expected Motorcycle for `{moto_input}`");
            let en = translate_and_enrich_prompt_variation(moto_input, 0);
            assert!(
                en.contains("two-wheeled") && (en.contains("motorcycle") || en.contains("scooter")),
                "expected motorcycle/scooter prompt for `{moto_input}`, got: {en}"
            );
            assert!(
                !en.contains("sports coupe") && !en.contains("supercar") && !en.contains("one single car"),
                "motorbike prompt `{moto_input}` must NEVER inject car/coupe keywords: {en}"
            );
        }

        assert_eq!(classify_vehicle_prompt("xe đạp"), VehicleCategory::Bicycle);
        let bike_en = translate_and_enrich_prompt_variation("xe đạp", 0);
        assert!(bike_en.contains("two-wheeled bicycle") && !bike_en.contains("sports coupe"));

        assert_eq!(classify_vehicle_prompt("xe tải"), VehicleCategory::TruckOrBus);
        assert_eq!(classify_vehicle_prompt("máy bay"), VehicleCategory::Aircraft);

        assert_eq!(classify_vehicle_prompt("ô tô"), VehicleCategory::Car);
        let car_en = translate_and_enrich_prompt_variation("ô tô", 0);
        assert!(car_en.contains("one single car"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn white_porcelain_subject_on_neutral_studio_backdrop_is_never_eaten_by_flood_fill() {
        let sw = 120usize;
        let sh = 100usize;
        let ch = 3usize;
        // Neutral mid-light gray studio backdrop (0.72, 0.72, 0.72)
        let mut samples = vec![0.72f32; sw * sh * ch];
        // Bright white porcelain cup body in the center (x = 35..85, y = 22..75) with smooth shading (0.90..0.99)
        for y in 22..75 {
            for x in 35..85 {
                let idx = (y * sw + x) * ch;
                let shade = 0.90 + 0.09 * ((x - 35) as f32 / 50.0);
                samples[idx] = shade;
                samples[idx + 1] = shade;
                samples[idx + 2] = shade;
            }
        }
        let (alpha, (x0, y0, x1, y1)) = compute_studio_alpha_mask_and_bbox_with_mode(sw, sh, &samples, ch, false, false);
        assert_eq!((x0, y0, x1, y1), (35, 22, 85, 75));
        // Center of white cup must stay 100% solid (alpha == 1.0), never eaten!
        assert_eq!(alpha[48 * sw + 60], 1.0);
        // Studio corner must be 100% transparent (alpha == 0.0)!
        assert_eq!(alpha[0], 0.0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn generative_commands_run_as_background_jobs_when_started_and_support_cancel() {
        let mut s = session_with_doc(64, 48);
        s.execute("select.rect", json!({"x": 8, "y": 8, "width": 32, "height": 24})).unwrap();

        let started = s.start("edit.generativeFill", json!({"prompt": "", "engine": "local", "newLayer": true})).unwrap();
        let crate::jobs::Started::Job(jid) = started else {
            panic!("expected edit.generativeFill to spawn a background job when started");
        };
        assert!(s.has_jobs());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut outcome = None;
        while std::time::Instant::now() < deadline {
            if let Some(ev) = s.poll_jobs().into_iter().find(|e| e.id == jid) {
                outcome = Some(ev.outcome);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let crate::jobs::JobOutcome::Done(val) = outcome.expect("background fill job finished") else {
            panic!("expected background generative fill to succeed");
        };
        let lid = val["layerId"].as_u64().unwrap();
        assert!(s.active().unwrap().doc.layer(LayerId(lid)).is_some());

        // Start a second background job and cancel it right away: document stays intact.
        let count_before = s.active().unwrap().doc.layers.len();
        let started_cancel = s.start("edit.generativeRestyle", json!({"prompt": "oil", "engine": "local"})).unwrap();
        let crate::jobs::Started::Job(jid2) = started_cancel else {
            panic!("expected edit.generativeRestyle to run as a background job");
        };
        assert!(s.cancel_job(jid2));
        s.join_cancelled_jobs();
        let _ = s.poll_jobs();
        assert_eq!(s.active().unwrap().doc.layers.len(), count_before);
    }

    #[test]
    fn banner_and_commercial_prompts_avoid_gray_cutout_and_stadium_pollution() {
        let prompts = ["Render trọn gói chữ 3D flash sale", "Nền sản phẩm sạch không dính chữ", "tạo banner quảng cáo giảm giá hiện đại"];
        for prompt in prompts {
            assert!(super::is_scene_or_contextual_prompt(prompt), "expected scene/contextual prompt for: {prompt}");
            assert!(!super::is_subject_prompt(prompt), "did not expect cutout subject classification for: {prompt}");
            let enriched = super::translate_and_enrich_prompt_variation(prompt, 0).to_ascii_lowercase();
            assert!(!enriched.contains("gray studio background"), "unexpected gray studio cutout wording in: {enriched}");
            assert!(!enriched.contains("stadium"), "unexpected stadium pollution in: {enriched}");
            assert!(!enriched.contains("floodlights"), "unexpected floodlights pollution in: {enriched}");
        }
    }

    #[test]
    fn cloud_engine_is_disabled_in_local_only_mode() {
        let mut s = session_with_doc(64, 64);
        assert!(matches!(s.execute("edit.generativeFill", json!({"prompt": "cat", "engine": "cloud"})), Err(EngineError::Disabled(..))));
        assert!(matches!(s.execute("edit.generativeRestyle", json!({"prompt": "oil", "engine": "cloud"})), Err(EngineError::Disabled(..))));
        assert!(matches!(s.execute("image.generativeRecompose", json!({"aspectRatio": "1:1", "engine": "cloud"})), Err(EngineError::Disabled(..))));
    }

    #[test]
    fn blank_canvas_variations_are_distinct_and_never_mirrored() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 32, "height": 24, "background": "transparent"})).unwrap();
        let res = s.execute("edit.generativeFill", json!({"prompt": "Wide futuristic product ad banner", "engine": "local", "variations": 3})).unwrap();
        let lid = res["layerId"].as_u64().unwrap();

        let mut samples = Vec::new();
        for idx in 0..3 {
            s.execute("edit.generative.selectVariation", json!({"layerId": lid, "variationIndex": idx})).unwrap();
            let doc = &s.active().unwrap().doc;
            let px = doc.layer(LayerId(lid)).unwrap().surface().unwrap().read_region(Rect::new(0, 0, 32, 24));
            samples.push(px);
        }
        assert_ne!(samples[0], samples[1], "variation 1 and 2 must differ");
        assert_ne!(samples[1], samples[2], "variation 2 and 3 must differ");
        assert_ne!(samples[0], samples[2], "variation 1 and 3 must differ");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn fallback_variation_synthesis_never_mirrors_left_to_right() {
        let w = 24usize;
        let h = 12usize;
        let n_ch = 4usize;
        let mut base = vec![0.0f32; w * h * n_ch];
        // Left-side bright marker (e.g. left-aligned headline text), right side dark.
        for y in 2..8 {
            for x in 2..8 {
                let off = (y * w + x) * n_ch;
                base[off] = 0.9;
                base[off + 1] = 0.9;
                base[off + 2] = 0.9;
                base[off + 3] = 1.0;
            }
            for x in 14..22 {
                let off = (y * w + x) * n_ch;
                base[off] = 0.05;
                base[off + 1] = 0.05;
                base[off + 2] = 0.08;
                base[off + 3] = 1.0;
            }
        }
        let v1 = super::synthesize_distinct_fallback_variation(&base, w, h, n_ch, 1, false, false);
        let left_lum: f32 = (2..8).map(|y| v1[(y * w + 4) * n_ch]).sum::<f32>() / 6.0;
        let right_lum: f32 = (2..8).map(|y| v1[(y * w + 19) * n_ch]).sum::<f32>() / 6.0;
        assert!(left_lum > right_lum + 0.3, "variation 2 must stay left-aligned and never mirror left-to-right (left={left_lum}, right={right_lum})");
    }

    #[test]
    fn scene_variation_prompts_are_genuinely_distinct_across_all_three_variations() {
        let p0 = super::translate_and_enrich_prompt_variation("Wide futuristic tech product ad", 0);
        let p1 = super::translate_and_enrich_prompt_variation("Wide futuristic tech product ad", 1);
        let p2 = super::translate_and_enrich_prompt_variation("Wide futuristic tech product ad", 2);
        assert_ne!(p0, p1);
        assert_ne!(p1, p2);
        assert_ne!(p0, p2);
    }

    #[test]
    fn generative_fill_structured_outputs_layered_group_and_switches_variations() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 160, "height": 100, "background": "transparent"})).unwrap();
        // Paint a distinct orange product subject inside a dark frame so Content-Aware fill + Subject extraction has real elements
        let base_lid = s.active().unwrap().active_layer.unwrap();
        s.edit("paint frame", |doc, _| {
            let surf = doc.layer_mut(base_lid).unwrap().surface_mut().unwrap();
            let mut px = vec![0.0f32; 160 * 100 * 4];
            for y in 0..100 {
                for x in 0..160 {
                    let off = (y * 160 + x) * 4;
                    px[off] = 0.05;
                    px[off + 1] = 0.07;
                    px[off + 2] = 0.12;
                    px[off + 3] = 1.0;
                    if (20..80).contains(&y) && (50..110).contains(&x) {
                        px[off] = 0.94;
                        px[off + 1] = 0.42;
                        px[off + 2] = 0.10;
                    }
                }
            }
            surf.write_region(Rect::new(0, 0, 160, 100), &px);
            Ok(())
        })
        .unwrap();

        // Select bottom strip to inpaint while keeping structured layer group output enabled
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 160, "height": 100})).unwrap();
        let res = s.execute("edit.generativeFill", json!({"prompt": "futuristic ad", "engine": "local", "variations": 3, "structured": true})).unwrap();
        assert_eq!(res["variationsCount"], 3);
        let lid = res["layerId"].as_u64().unwrap();
        // Switch variations seamlessly whether Raster or Group
        for idx in [1u64, 2, 0] {
            let sw = s.execute("edit.generative.selectVariation", json!({"layerId": lid, "variationIndex": idx})).unwrap();
            assert_eq!(sw["activeVariation"], idx);
        }
    }
}
