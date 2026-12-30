//! Local Creative Libraries (`FILE-215-21`): persistent local collections of colours, patterns,
//! raster images, and layer snapshots placed into documents as **Linked Smart Objects** or
//! independent **Copies**.
//!
//! Commands:
//! - `libraries.list`
//! - `libraries.create`
//! - `libraries.delete`
//! - `libraries.select`
//! - `libraries.addColor`
//! - `libraries.addActiveLayer`
//! - `libraries.importImage`
//! - `libraries.updateItem`
//! - `libraries.removeItem`
//! - `libraries.place`
//! - `libraries.syncLinked`

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use talos_photoshop_codecs::{ChannelLayout, EncodeOptions, Format, Image};
use talos_photoshop_color::{Color, PixelFormat};
use talos_photoshop_doc::{Document, Fill, Layer, LayerContent, SmartObject, SmartSource};
use talos_photoshop_geom::{Affine, Rect};
use talos_photoshop_raster::{Surface, from_rgba_into, to_rgba};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session, active_layer_of};

pub const MAX_LIBRARIES: usize = 64;
pub const MAX_ITEMS_PER_LIBRARY: usize = 512;
pub const MAX_ASSET_BYTES: usize = 16 << 20;
pub const MAX_PIXEL_DIM: u32 = 4096;
pub const LIBRARY_LINK_PREFIX: &str = "library://";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LibraryItemKind {
    Color,
    Pattern,
    Image,
    Layer,
}

impl LibraryItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Pattern => "pattern",
            Self::Image => "image",
            Self::Layer => "layer",
        }
    }

    fn parse(raw: &str, cmd: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "color" | "colour" => Ok(Self::Color),
            "pattern" => Ok(Self::Pattern),
            "image" => Ok(Self::Image),
            "layer" => Ok(Self::Layer),
            _ => Err(EngineError::BadParams { cmd: cmd.into(), msg: "kind must be `color`, `pattern`, `image`, or `layer`".into() }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryItem {
    pub id: String,
    pub name: String,
    pub kind: LibraryItemKind,
    pub color: Option<[f32; 4]>,
    pub width: u32,
    pub height: u32,
    pub png_b64: Option<String>,
    pub revision: u64,
}

impl Default for LibraryItem {
    fn default() -> Self {
        Self { id: String::new(), name: "Item".into(), kind: LibraryItemKind::Image, color: None, width: 0, height: 0, png_b64: None, revision: 1 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalLibrary {
    pub id: String,
    pub name: String,
    pub items: Vec<LibraryItem>,
}

impl Default for LocalLibrary {
    fn default() -> Self {
        Self { id: "my-library".into(), name: "My Library".into(), items: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrariesFile {
    pub version: u32,
    pub libraries: Vec<LocalLibrary>,
}

impl Default for LibrariesFile {
    fn default() -> Self {
        Self { version: 1, libraries: vec![LocalLibrary::default()] }
    }
}

#[derive(Clone, Debug)]
pub struct LibrariesState {
    pub libraries: Vec<LocalLibrary>,
    pub active_id: Option<String>,
    pub rev: u64,
    next_seq: u64,
}

impl Default for LibrariesState {
    fn default() -> Self {
        let def = LocalLibrary::default();
        let active_id = Some(def.id.clone());
        Self { libraries: vec![def], active_id, rev: 0, next_seq: 1 }
    }
}

impl LibrariesState {
    pub fn mark_changed(&mut self) {
        self.rev = self.rev.saturating_add(1).max(1);
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_seq);
        self.next_seq = self.next_seq.saturating_add(1);
        id
    }

    pub fn active_library_index(&self) -> Option<usize> {
        if let Some(id) = &self.active_id
            && let Some(idx) = self.libraries.iter().position(|l| &l.id == id)
        {
            return Some(idx);
        }
        (!self.libraries.is_empty()).then_some(0)
    }

    fn resolve_library_index(&self, id: Option<&str>, cmd: &str) -> Result<usize> {
        match id {
            Some(id) => self
                .libraries
                .iter()
                .position(|l| l.id == id || l.name == id)
                .ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: format!("unknown library `{id}`") }),
            None => self.active_library_index().ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: "no library available".into() }),
        }
    }

    fn find_item(&self, lib_id: Option<&str>, item_id: &str) -> Option<(usize, usize)> {
        if let Some(lid) = lib_id
            && let Some(li) = self.libraries.iter().position(|l| l.id == lid || l.name == lid)
            && let Some(ii) = self.libraries[li].items.iter().position(|it| it.id == item_id)
        {
            return Some((li, ii));
        }
        for (li, lib) in self.libraries.iter().enumerate() {
            if let Some(ii) = lib.items.iter().position(|it| it.id == item_id) {
                return Some((li, ii));
            }
        }
        None
    }

    pub fn find_by_link_path(&self, path: &str) -> Option<(&str, &LibraryItem)> {
        let rest = path.strip_prefix(LIBRARY_LINK_PREFIX)?;
        let (lib_id, item_id) = rest.split_once('/')?;
        let (li, ii) = self.find_item(Some(lib_id), item_id)?;
        Some((&self.libraries[li].id, &self.libraries[li].items[ii]))
    }
}

fn bad(cmd: &str, msg: &str) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

fn opt_str<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn parse_rgba(v: &Value, cmd: &str) -> Result<[f32; 4]> {
    if let Some(arr) = v.as_array() {
        if !(3..=4).contains(&arr.len()) {
            return Err(bad(cmd, "rgba must have 3 or 4 components in 0..1"));
        }
        let get = |idx: usize| -> Result<f32> {
            let x = arr.get(idx).and_then(Value::as_f64).ok_or_else(|| bad(cmd, "rgba components must be numbers"))?;
            if !x.is_finite() || !(0.0..=1.0).contains(&x) {
                return Err(bad(cmd, "rgba components must be within 0..1"));
            }
            Ok(x as f32)
        };
        let a = if arr.len() == 4 { get(3)? } else { 1.0 };
        return Ok([get(0)?, get(1)?, get(2)?, a]);
    }
    if let Some(s) = v.as_str() {
        let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
        if h.len() != 6 && h.len() != 8 {
            return Err(bad(cmd, "hex color must be #rrggbb or #rrggbbaa"));
        }
        let chan = |i: usize| -> Result<f32> {
            let sub = h.get(i..i + 2).ok_or_else(|| bad(cmd, "invalid hex color"))?;
            let byte = u8::from_str_radix(sub, 16).map_err(|_| bad(cmd, "invalid hex color"))?;
            Ok(f32::from(byte) / 255.0)
        };
        let a = if h.len() == 8 { chan(6)? } else { 1.0 };
        return Ok([chan(0)?, chan(2)?, chan(4)?, a]);
    }
    Err(bad(cmd, "rgba must be [r,g,b,a?] or #rrggbb"))
}

fn encode_surface_as_png(surface: &Surface, rect: Rect) -> Result<(u32, u32, String)> {
    let w = rect.width();
    let h = rect.height();
    if w == 0 || h == 0 {
        return Err(EngineError::Other("layer has no visible pixels to capture".into()));
    }
    if w > MAX_PIXEL_DIM || h > MAX_PIXEL_DIM {
        return Err(EngineError::Other(format!("asset exceeds {MAX_PIXEL_DIM}x{MAX_PIXEL_DIM} px library limit")));
    }
    let fmt = surface.format();
    let n_ch = fmt.channels();
    let floats = surface.read_region(rect);
    let total_px = (w as usize).saturating_mul(h as usize);
    let mut rgba8 = Vec::with_capacity(total_px.saturating_mul(4));
    for px in floats.chunks_exact(n_ch) {
        let c = to_rgba(&fmt, px);
        rgba8.push((c[0].clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba8.push((c[1].clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba8.push((c[2].clamp(0.0, 1.0) * 255.0).round() as u8);
        rgba8.push((c[3].clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    let img = Image::from_u8(w, h, ChannelLayout::Rgba, rgba8).map_err(|e| EngineError::Other(format!("library image build failed: {e}")))?;
    let png = talos_photoshop_codecs::encode(&img, Format::Png, &EncodeOptions::default())
        .map_err(|e| EngineError::Other(format!("library PNG encode failed: {e}")))?;
    if png.len() > MAX_ASSET_BYTES {
        return Err(EngineError::Other("encoded asset exceeds 16 MB library limit".into()));
    }
    Ok((w, h, talos_photoshop_paint::tile::b64_encode(&png)))
}

fn decode_png_b64_to_surface(png_b64: &str, target_fmt: PixelFormat) -> Result<(u32, u32, Surface)> {
    let raw = talos_photoshop_paint::tile::b64_decode(png_b64).ok_or_else(|| EngineError::Other("corrupt base64 asset in library".into()))?;
    if raw.len() > MAX_ASSET_BYTES {
        return Err(EngineError::Other("library asset exceeds size limit".into()));
    }
    let img = talos_photoshop_codecs::decode(&raw).map_err(|e| EngineError::Other(format!("invalid library image: {e}")))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 || w > MAX_PIXEL_DIM || h > MAX_PIXEL_DIM {
        return Err(EngineError::Other("library asset dimensions are out of range".into()));
    }
    let rgba = img.to_rgba_f32();
    let dst_fmt = PixelFormat::new(target_fmt.mode, target_fmt.sample, true);
    let dst_ch = dst_fmt.channels();
    let mut dst_buf = Vec::new();
    dst_buf
        .try_reserve_exact((w as usize).saturating_mul(h as usize).saturating_mul(dst_ch))
        .map_err(|_| EngineError::Other("out of memory placing library item".into()))?;
    let mut scratch = [0.0f32; 8];
    for px in rgba.as_chunks::<4>().0 {
        let written = from_rgba_into(&dst_fmt, [px[0], px[1], px[2], px[3]], &mut scratch);
        dst_buf.extend_from_slice(&scratch[..written]);
    }
    let mut surf = Surface::new(dst_fmt);
    surf.write_region(Rect::new(0, 0, w as i32, h as i32), &dst_buf);
    Ok((w, h, surf))
}

fn decode_bytes_as_normalized_png(bytes: &[u8]) -> Result<(u32, u32, String)> {
    if bytes.len() > MAX_ASSET_BYTES {
        return Err(EngineError::Other("asset exceeds 16 MB library limit".into()));
    }
    let img = talos_photoshop_codecs::decode(bytes).map_err(|e| EngineError::Other(format!("can't decode asset: {e}")))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 || w > MAX_PIXEL_DIM || h > MAX_PIXEL_DIM {
        return Err(EngineError::Other(format!("asset dimensions {w}x{h} exceed {MAX_PIXEL_DIM}x{MAX_PIXEL_DIM} limit")));
    }
    let rgba8 = img.to_rgba8();
    let norm = Image::from_u8(w, h, ChannelLayout::Rgba, rgba8).map_err(|e| EngineError::Other(format!("failed building library image: {e}")))?;
    let png = talos_photoshop_codecs::encode(&norm, Format::Png, &EncodeOptions::default())
        .map_err(|e| EngineError::Other(format!("failed encoding library PNG: {e}")))?;
    Ok((w, h, talos_photoshop_paint::tile::b64_encode(&png)))
}

fn active_layer_surface(doc: &Document, layer_id: talos_photoshop_doc::LayerId) -> Result<(String, Rect, Surface)> {
    let layer = doc.layer(layer_id).ok_or(EngineError::NoLayer(layer_id))?;
    let name = layer.name.clone();
    if let Some(surf) = layer.surface() {
        let b = surf.content_bounds();
        if !b.is_empty() {
            return Ok((name, b, surf.clone()));
        }
    }
    let mut solo = layer.clone();
    solo.visible = true;
    solo.opacity = 1.0;
    solo.clipped = false;
    let mut tmp = doc.clone();
    tmp.layers = vec![solo];
    let fmt = PixelFormat::new(doc.mode, doc.depth, true);
    let composited = crate::pixels::composite_layers_uncropped(&tmp, fmt);
    let cb = composited.content_bounds();
    let rect = if cb.is_empty() { doc.bounds() } else { cb.intersect(&doc.bounds()) };
    let rect = if rect.is_empty() { doc.bounds() } else { rect };
    Ok((name, rect, composited))
}

fn item_summary(item: &LibraryItem, include_png: bool) -> Value {
    let mut v = json!({
        "id": item.id,
        "name": item.name,
        "kind": item.kind.as_str(),
        "color": item.color,
        "width": item.width,
        "height": item.height,
        "revision": item.revision,
    });
    if include_png && let Some(png) = &item.png_b64 {
        v["pngB64"] = json!(png);
    }
    v
}

fn sync_linked_in_session(s: &mut Session, only_doc: Option<usize>, filter_path: Option<&str>) -> Result<usize> {
    let libs = s.libraries.clone();
    let mut updated = 0usize;
    let indices: Vec<usize> = match only_doc {
        Some(idx) => vec![idx],
        None => (0..s.docs.len()).collect(),
    };
    for doc_idx in indices {
        let Some(state) = s.docs.get(doc_idx) else { continue };
        let doc = &state.doc;
        let fmt = doc.pixel_format();
        let mut patches: Vec<(talos_photoshop_doc::LayerId, String, Surface)> = Vec::new();
        for (_, _, l) in doc.walk() {
            if let LayerContent::Smart(sm) = &l.content
                && let SmartSource::Linked { path } = &sm.source
                && path.starts_with(LIBRARY_LINK_PREFIX)
                && filter_path.is_none_or(|p| p == path)
                && let Some((_, item)) = libs.find_by_link_path(path)
                && let Some(png_b64) = &item.png_b64
                && let Ok((_, _, surf)) = decode_png_b64_to_surface(png_b64, fmt)
            {
                patches.push((l.id, item.name.clone(), surf));
            }
        }
        if patches.is_empty() {
            continue;
        }
        let saved_active = s.active;
        s.active = Some(doc_idx);
        let res = s.edit("Update Linked Library Items", |doc, _| {
            for (lid, new_name, surf) in patches.drain(..) {
                if let Some(layer) = doc.layer_mut(lid)
                    && let LayerContent::Smart(sm) = &mut layer.content
                {
                    sm.cache = Some(surf);
                    if layer.name.trim().is_empty() {
                        layer.name = new_name;
                    }
                    updated = updated.saturating_add(1);
                }
            }
            Ok(())
        });
        s.active = saved_active;
        res?;
    }
    Ok(updated)
}

fn list_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let include_png = p.get("includePng").and_then(Value::as_bool).unwrap_or(false);
    let libs: Vec<Value> = s
        .libraries
        .libraries
        .iter()
        .map(|lib| {
            json!({
                "id": lib.id,
                "name": lib.name,
                "items": lib.items.iter().map(|it| item_summary(it, include_png)).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({
        "libraries": libs,
        "activeId": s.libraries.active_id,
    }))
}

fn create_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.create";
    let name = opt_str(p, "name").ok_or_else(|| bad(CMD, "`name` must be a non-empty string"))?;
    if name.len() > 128 {
        return Err(bad(CMD, "`name` exceeds 128 characters"));
    }
    if s.libraries.libraries.len() >= MAX_LIBRARIES {
        return Err(EngineError::Other(format!("cannot create more than {MAX_LIBRARIES} local libraries")));
    }
    let id = s.libraries.alloc_id("lib");
    let lib = LocalLibrary { id: id.clone(), name: name.to_string(), items: Vec::new() };
    s.libraries.libraries.push(lib);
    s.libraries.active_id = Some(id.clone());
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(json!({ "id": id, "name": name }))
}

fn delete_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.delete";
    let idx = s.libraries.resolve_library_index(opt_str(p, "libraryId"), CMD)?;
    if s.libraries.libraries.len() <= 1 {
        return Err(EngineError::Other("cannot delete the last local library".into()));
    }
    let removed = s.libraries.libraries.remove(idx);
    if s.libraries.active_id.as_deref() == Some(&removed.id) {
        s.libraries.active_id = s.libraries.libraries.first().map(|l| l.id.clone());
    }
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(json!({ "deleted": removed.id, "activeId": s.libraries.active_id }))
}

fn select_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.select";
    let idx = s.libraries.resolve_library_index(opt_str(p, "libraryId").or_else(|| opt_str(p, "id")), CMD)?;
    let id = s.libraries.libraries[idx].id.clone();
    s.libraries.active_id = Some(id.clone());
    Ok(json!({ "activeId": id }))
}

fn add_color_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.addColor";
    let lib_idx = s.libraries.resolve_library_index(opt_str(p, "libraryId"), CMD)?;
    if s.libraries.libraries[lib_idx].items.len() >= MAX_ITEMS_PER_LIBRARY {
        return Err(EngineError::Other("library item limit reached".into()));
    }
    let rgba = match p.get("rgba").or_else(|| p.get("color")) {
        Some(v) => parse_rgba(v, CMD)?,
        None => s.tools.foreground,
    };
    let name = opt_str(p, "name").map(ToString::to_string).unwrap_or_else(|| {
        format!("Color #{:02X}{:02X}{:02X}", (rgba[0] * 255.0).round() as u8, (rgba[1] * 255.0).round() as u8, (rgba[2] * 255.0).round() as u8)
    });
    let id = s.libraries.alloc_id("col");
    let item = LibraryItem { id: id.clone(), name, kind: LibraryItemKind::Color, color: Some(rgba), width: 0, height: 0, png_b64: None, revision: 1 };
    let out = item_summary(&item, false);
    s.libraries.libraries[lib_idx].items.push(item);
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(out)
}

fn add_active_layer_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.addActiveLayer";
    let lib_idx = s.libraries.resolve_library_index(opt_str(p, "libraryId"), CMD)?;
    if s.libraries.libraries[lib_idx].items.len() >= MAX_ITEMS_PER_LIBRARY {
        return Err(EngineError::Other("library item limit reached".into()));
    }
    let kind = match opt_str(p, "kind") {
        Some(k) => {
            let parsed = LibraryItemKind::parse(k, CMD)?;
            if parsed == LibraryItemKind::Color {
                return Err(bad(CMD, "use `libraries.addColor` for colors"));
            }
            parsed
        }
        None => LibraryItemKind::Layer,
    };
    let doc_state = s.active().ok_or(EngineError::NoDocument)?;
    let lid = active_layer_of(s).map(|l| l.id).map_err(|_| EngineError::Other("no active layer".into()))?;
    let (layer_name, rect, surface) = active_layer_surface(&doc_state.doc, lid)?;
    let (w, h, png_b64) = encode_surface_as_png(&surface, rect)?;
    let name = opt_str(p, "name").map(ToString::to_string).unwrap_or(layer_name);
    let id = s.libraries.alloc_id("item");
    let item = LibraryItem { id, name, kind, color: None, width: w, height: h, png_b64: Some(png_b64), revision: 1 };
    let out = item_summary(&item, false);
    s.libraries.libraries[lib_idx].items.push(item);
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(out)
}

fn import_image_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.importImage";
    let lib_idx = s.libraries.resolve_library_index(opt_str(p, "libraryId"), CMD)?;
    if s.libraries.libraries[lib_idx].items.len() >= MAX_ITEMS_PER_LIBRARY {
        return Err(EngineError::Other("library item limit reached".into()));
    }
    let kind = match opt_str(p, "kind") {
        Some("pattern") => LibraryItemKind::Pattern,
        _ => LibraryItemKind::Image,
    };
    let (raw_bytes, default_name) = if let Some(b64) = opt_str(p, "pngB64").or_else(|| opt_str(p, "bytesB64")) {
        let decoded = talos_photoshop_paint::tile::b64_decode(b64).ok_or_else(|| bad(CMD, "invalid base64 image data"))?;
        (decoded, "Imported Image".to_string())
    } else if let Some(path) = opt_str(p, "path") {
        if let Some(gate) = s.authorize {
            gate(CMD, &json!({"path": path}))?;
        }
        #[cfg(target_arch = "wasm32")]
        {
            return Err(EngineError::Other("file paths are not supported on web; pass `pngB64`".into()));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bytes = std::fs::read(path).map_err(|e| EngineError::Other(format!("can't read `{path}`: {e}")))?;
            let fname = std::path::Path::new(path).file_stem().and_then(|n| n.to_str()).unwrap_or("Imported Image").to_string();
            (bytes, fname)
        }
    } else {
        return Err(bad(CMD, "provide `path` or `pngB64`"));
    };
    let (w, h, png_b64) = decode_bytes_as_normalized_png(&raw_bytes)?;
    let name = opt_str(p, "name").map(ToString::to_string).unwrap_or(default_name);
    let id = s.libraries.alloc_id("img");
    let item = LibraryItem { id, name, kind, color: None, width: w, height: h, png_b64: Some(png_b64), revision: 1 };
    let out = item_summary(&item, false);
    s.libraries.libraries[lib_idx].items.push(item);
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(out)
}

fn update_item_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.updateItem";
    let item_id = opt_str(p, "itemId").ok_or_else(|| bad(CMD, "`itemId` is required"))?;
    let Some((li, ii)) = s.libraries.find_item(opt_str(p, "libraryId"), item_id) else {
        return Err(bad(CMD, &format!("unknown library item `{item_id}`")));
    };
    let lib_id = s.libraries.libraries[li].id.clone();
    if let Some(new_name) = opt_str(p, "name") {
        s.libraries.libraries[li].items[ii].name = new_name.to_string();
    }
    if let Some(cv) = p.get("rgba").or_else(|| p.get("color")) {
        let rgba = parse_rgba(cv, CMD)?;
        s.libraries.libraries[li].items[ii].color = Some(rgba);
    }
    if let Some(b64) = opt_str(p, "pngB64").or_else(|| opt_str(p, "bytesB64")) {
        let raw = talos_photoshop_paint::tile::b64_decode(b64).ok_or_else(|| bad(CMD, "invalid base64 image data"))?;
        let (w, h, norm_b64) = decode_bytes_as_normalized_png(&raw)?;
        s.libraries.libraries[li].items[ii].width = w;
        s.libraries.libraries[li].items[ii].height = h;
        s.libraries.libraries[li].items[ii].png_b64 = Some(norm_b64);
    }
    s.libraries.libraries[li].items[ii].revision = s.libraries.libraries[li].items[ii].revision.saturating_add(1);
    let summary = item_summary(&s.libraries.libraries[li].items[ii], false);
    s.libraries.mark_changed();
    s.sync_preset_store();
    let link_path = format!("{LIBRARY_LINK_PREFIX}{lib_id}/{item_id}");
    let synced = sync_linked_in_session(s, None, Some(&link_path))?;
    Ok(json!({ "item": summary, "updatedLinkedLayers": synced }))
}

fn remove_item_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.removeItem";
    let item_id = opt_str(p, "itemId").ok_or_else(|| bad(CMD, "`itemId` is required"))?;
    let Some((li, ii)) = s.libraries.find_item(opt_str(p, "libraryId"), item_id) else {
        return Err(bad(CMD, &format!("unknown library item `{item_id}`")));
    };
    let removed = s.libraries.libraries[li].items.remove(ii);
    s.libraries.mark_changed();
    s.sync_preset_store();
    Ok(json!({ "removed": removed.id }))
}

fn place_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "libraries.place";
    let item_id = opt_str(p, "itemId").ok_or_else(|| bad(CMD, "`itemId` is required"))?;
    let mode = match opt_str(p, "mode").unwrap_or("linked").to_ascii_lowercase().as_str() {
        "linked" => "linked",
        "copy" => "copy",
        "foreground" => "foreground",
        _ => return Err(bad(CMD, "`mode` must be `linked`, `copy`, or `foreground`")),
    };
    let Some((li, ii)) = s.libraries.find_item(opt_str(p, "libraryId"), item_id) else {
        return Err(bad(CMD, &format!("unknown library item `{item_id}`")));
    };
    let lib_id = s.libraries.libraries[li].id.clone();
    let item = s.libraries.libraries[li].items[ii].clone();

    if item.kind == LibraryItemKind::Color {
        let rgba = item.color.unwrap_or([0.0, 0.0, 0.0, 1.0]);
        if mode == "foreground" || s.active().is_none() {
            s.tools.foreground = rgba;
            return Ok(json!({ "applied": "foreground", "color": rgba }));
        }
        let mut created_id = 0u64;
        s.edit(&format!("Place {}", item.name), |doc, active| {
            let color = Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]).in_mode(doc.mode);
            let layer = Layer::new(item.name.clone(), LayerContent::Fill(Fill::Solid(color)));
            created_id = layer.id.0;
            doc.insert_above(*active, layer);
            *active = Some(talos_photoshop_doc::LayerId(created_id));
            Ok(())
        })?;
        return Ok(json!({ "layer": created_id, "mode": mode, "kind": "color" }));
    }

    let doc_fmt = s.active().ok_or(EngineError::NoDocument)?.doc.pixel_format();
    let png_b64 = item.png_b64.as_deref().ok_or_else(|| EngineError::Other("library item has no image payload".into()))?;
    let (_, _, surf) = decode_png_b64_to_surface(png_b64, doc_fmt)?;

    let mut created_id = 0u64;
    s.edit(&format!("Place {} ({mode})", item.name), |doc, active| {
        let content = if mode == "linked" {
            let link_path = format!("{LIBRARY_LINK_PREFIX}{lib_id}/{}", item.id);
            LayerContent::Smart(SmartObject::new(SmartSource::Linked { path: link_path }, Affine::IDENTITY, Some(surf.clone())))
        } else {
            LayerContent::Raster(surf.clone())
        };
        let layer = Layer::new(item.name.clone(), content);
        created_id = layer.id.0;
        doc.insert_above(*active, layer);
        *active = Some(talos_photoshop_doc::LayerId(created_id));
        Ok(())
    })?;
    Ok(json!({ "layer": created_id, "mode": mode, "kind": item.kind.as_str() }))
}

fn sync_linked_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let only_doc = if p.get("allDocuments").and_then(Value::as_bool).unwrap_or(false) { None } else { Some(s.active.ok_or(EngineError::NoDocument)?) };
    let synced = sync_linked_in_session(s, only_doc, None)?;
    Ok(json!({ "updatedLinkedLayers": synced }))
}

fn has_doc_and_layer(s: &Session) -> std::result::Result<(), String> {
    let _ = active_layer_of(s)?;
    Ok(())
}

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no open document".into())
}

fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "libraries.list",
            label: "List Libraries",
            menu: &[],
            shortcut: None,
            params: r#"{"includePng":bool?}"#,
            enabled: always,
            run: list_cmd,
            journal: false,
        },
        CommandSpec {
            id: "libraries.create",
            label: "New Library…",
            menu: &[],
            shortcut: None,
            params: r#"{"name":str}"#,
            enabled: always,
            run: create_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.delete",
            label: "Delete Library",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?}"#,
            enabled: always,
            run: delete_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.select",
            label: "Select Library",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str}"#,
            enabled: always,
            run: select_cmd,
            journal: false,
        },
        CommandSpec {
            id: "libraries.addColor",
            label: "Add Color to Library",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"name":str?,"rgba":[r,g,b,a?]?}"#,
            enabled: always,
            run: add_color_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.addActiveLayer",
            label: "Add Active Layer to Library",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"name":str?,"kind":"layer|image|pattern"?}"#,
            enabled: has_doc_and_layer,
            run: add_active_layer_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.importImage",
            label: "Import Image to Library",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"name":str?,"path":str?,"pngB64":str?,"kind":"image|pattern"?}"#,
            enabled: always,
            run: import_image_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.updateItem",
            label: "Update Library Item",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"itemId":str,"name":str?,"rgba":[r,g,b,a?]?,"pngB64":str?}"#,
            enabled: always,
            run: update_item_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.removeItem",
            label: "Remove Library Item",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"itemId":str}"#,
            enabled: always,
            run: remove_item_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.place",
            label: "Place Library Item",
            menu: &[],
            shortcut: None,
            params: r#"{"libraryId":str?,"itemId":str,"mode":"linked|copy|foreground"?}"#,
            enabled: has_doc,
            run: place_cmd,
            journal: true,
        },
        CommandSpec {
            id: "libraries.syncLinked",
            label: "Update Linked Library Items",
            menu: &[],
            shortcut: None,
            params: r#"{"allDocuments":bool?}"#,
            enabled: has_doc,
            run: sync_linked_cmd,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libraries_capture_color_and_layer_place_linked_and_copy_and_sync_updates() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 32, "height": 32})).unwrap();
        s.execute("layer.new.layer", json!({"name": "Art"})).unwrap();
        s.execute("edit.fill", json!({"contents": "color", "color": [1.0, 0.25, 0.1, 1.0]})).unwrap();

        let created = s.execute("libraries.create", json!({"name": "Brand Assets"})).unwrap();
        let lib_id = created["id"].as_str().unwrap().to_string();

        let col = s.execute("libraries.addColor", json!({"libraryId": lib_id, "name": "Brand Orange", "rgba": [1.0, 0.4, 0.0, 1.0]})).unwrap();
        let col_id = col["id"].as_str().unwrap().to_string();

        let added = s.execute("libraries.addActiveLayer", json!({"libraryId": lib_id, "name": "Hero Block", "kind": "layer"})).unwrap();
        let item_id = added["id"].as_str().unwrap().to_string();
        assert_eq!(added["width"], json!(32));
        assert_eq!(added["height"], json!(32));

        // Place linked smart object & independent raster copy
        let linked = s.execute("libraries.place", json!({"libraryId": lib_id, "itemId": item_id, "mode": "linked"})).unwrap();
        let linked_lid = talos_photoshop_doc::LayerId(linked["layer"].as_u64().unwrap());
        let copy = s.execute("libraries.place", json!({"libraryId": lib_id, "itemId": item_id, "mode": "copy"})).unwrap();
        let copy_lid = talos_photoshop_doc::LayerId(copy["layer"].as_u64().unwrap());
        let fill = s.execute("libraries.place", json!({"libraryId": lib_id, "itemId": col_id, "mode": "copy"})).unwrap();
        assert!(fill["layer"].as_u64().is_some());

        let doc = &s.active().unwrap().doc;
        match &doc.layer(linked_lid).unwrap().content {
            LayerContent::Smart(sm) => match &sm.source {
                SmartSource::Linked { path } => assert!(path.starts_with(LIBRARY_LINK_PREFIX)),
                other => panic!("expected Linked smart source, got {other:?}"),
            },
            other => panic!("expected SmartObject, got {other:?}"),
        }
        assert!(matches!(&doc.layer(copy_lid).unwrap().content, LayerContent::Raster(_)));

        // Update library item with a solid blue 16x16 PNG -> linked Smart Object updates automatically!
        let blue = Image::from_u8(16, 16, ChannelLayout::Rgba, [0u8, 60u8, 255u8, 255u8].repeat(256)).unwrap();
        let png = talos_photoshop_codecs::encode(&blue, Format::Png, &EncodeOptions::default()).unwrap();
        let upd = s
            .execute("libraries.updateItem", json!({"libraryId": lib_id, "itemId": item_id, "pngB64": talos_photoshop_paint::tile::b64_encode(&png)}))
            .unwrap();
        assert_eq!(upd["updatedLinkedLayers"], json!(1));
        let linked_layer = s.active().unwrap().doc.layer(linked_lid).unwrap();
        let LayerContent::Smart(sm) = &linked_layer.content else { panic!("expected smart") };
        assert_eq!(sm.cache.as_ref().unwrap().content_bounds().width(), 16);
    }

    #[test]
    fn libraries_validate_bad_params_without_panicking() {
        let mut s = Session::new();
        assert!(matches!(s.execute("libraries.create", json!({})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute("libraries.place", json!({"itemId": "missing"})), Err(EngineError::Disabled(_, _))));
        s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
        assert!(matches!(s.execute("libraries.place", json!({"itemId": "missing", "mode": "bogus"})), Err(EngineError::BadParams { .. })));
        assert!(matches!(s.execute("libraries.importImage", json!({"pngB64": "not-valid-base64!!!"})), Err(EngineError::BadParams { .. })));
    }
}
