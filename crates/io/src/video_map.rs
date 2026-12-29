//! Video layers and timeline ⇄ PSD.
//!
//! * Timeline: Document-level timeline settings are stored in the global tagged block `tmln`
//!   (or in `shmd` under key `tmln`), containing a `VersionedDescriptor` with frame rate, duration,
//!   current playhead, and work area boundaries.
//! * Video Layers: Each video layer stores its settings in the `vmls` tagged block
//!   (`VersionedDescriptor` with fps, duration, source path, show_altered flag, and frame count),
//!   followed by serialized frame pixel buffers so all frames persist across saves.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use talos_photoshop_color::PixelFormat;
use talos_photoshop_doc::{Timeline, VideoData, VideoSource};
use talos_photoshop_geom::Rect;
use talos_photoshop_psd::TaggedBlock;
use talos_photoshop_psd::descriptor::{Descriptor, UnicodeString, Value, VersionedDescriptor};
use talos_photoshop_psd::file::PsdFile;
use talos_photoshop_psd::layer::LayerRecord;
use talos_photoshop_raster::Surface;

const VMLS_PAYLOAD_MAGIC: [u8; 4] = *b"VMLS";
const VMLS_PAYLOAD_VERSION: u32 = 1;
const MAX_FRAMES: usize = 10_000;

fn serialize_surface(surface: &Surface) -> Result<Vec<u8>, std::io::Error> {
    let r = surface.content_bounds();
    let mut out = Vec::new();
    out.extend_from_slice(&r.x0.to_be_bytes());
    out.extend_from_slice(&r.y0.to_be_bytes());
    out.extend_from_slice(&r.x1.to_be_bytes());
    out.extend_from_slice(&r.y1.to_be_bytes());
    if !r.is_empty() {
        let interleaved = surface.try_to_interleaved(r).map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&interleaved)?;
        let compressed = encoder.finish()?;
        let len = u32::try_from(compressed.len()).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "compressed frame overflow"))?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&compressed);
    } else {
        out.extend_from_slice(&0u32.to_be_bytes());
    }
    Ok(out)
}

fn deserialize_surface(cursor: &mut &[u8], format: PixelFormat) -> Option<Surface> {
    if cursor.len() < 20 {
        return None;
    }
    let x0 = i32::from_be_bytes((cursor[0..4]).try_into().ok()?);
    let y0 = i32::from_be_bytes((cursor[4..8]).try_into().ok()?);
    let x1 = i32::from_be_bytes((cursor[8..12]).try_into().ok()?);
    let y1 = i32::from_be_bytes((cursor[12..16]).try_into().ok()?);
    let comp_len = u32::from_be_bytes((cursor[16..20]).try_into().ok()?) as usize;
    *cursor = &cursor[20..];

    let r = Rect::new(x0, y0, x1, y1);
    if comp_len == 0 || r.is_empty() {
        return Some(Surface::new(format));
    }
    if cursor.len() < comp_len {
        return None;
    }
    let comp_data = &cursor[..comp_len];
    *cursor = &cursor[comp_len..];

    let mut decoder = ZlibDecoder::new(comp_data);
    let mut decompressed = Vec::new();
    decoder.read_to_end(&mut decompressed).ok()?;
    let expected_len = (r.width() as usize).checked_mul(r.height() as usize)?.checked_mul(format.bytes_per_pixel())?;
    if decompressed.len() != expected_len {
        return None;
    }
    Some(Surface::from_interleaved(format, r, &decompressed))
}

/// Exports the document [`Timeline`] into a PSD tagged block `tmln`.
pub fn export_timeline(t: &Timeline) -> TaggedBlock {
    let mut desc = Descriptor::new("timeline");
    desc.name = UnicodeString(vec![0]);
    desc = desc
        .with("rate", Value::Double(t.fps as f64))
        .with("frameRate", Value::Double(t.fps as f64))
        .with("duration", Value::Integer(t.duration.min(i32::MAX as usize) as i32))
        .with("numFrames", Value::Integer(t.duration.min(i32::MAX as usize) as i32))
        .with("current", Value::Integer(t.current.min(i32::MAX as usize) as i32))
        .with("time", Value::Integer(t.current.min(i32::MAX as usize) as i32))
        .with("work_start", Value::Integer(t.work_start.min(i32::MAX as usize) as i32))
        .with("workInTime", Value::Integer(t.work_start.min(i32::MAX as usize) as i32))
        .with("work_end", Value::Integer(t.work_end.min(i32::MAX as usize) as i32))
        .with("workOutTime", Value::Integer(t.work_end.min(i32::MAX as usize) as i32));

    let vd = VersionedDescriptor::new(desc);
    let mut data = vd.to_bytes();
    if data.len() % 2 == 1 {
        data.push(0);
    }
    let mut tb = TaggedBlock::new(*b"tmln", data);
    tb.signature = *b"8BIM";
    tb
}

fn parse_number(v: &Value) -> Option<f64> {
    match v {
        Value::Double(d) => Some(*d),
        Value::Integer(i) => Some(f64::from(*i)),
        Value::LargeInteger(l) => Some(*l as f64),
        Value::UnitFloat { value, .. } => Some(*value),
        _ => None,
    }
}

fn get_val<'a>(d: &'a Descriptor, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(v) = d.get(k) {
            return Some(v);
        }
    }
    None
}

/// Imports the document [`Timeline`] from a PSD file's global blocks.
pub fn import_timeline(file: &PsdFile) -> Option<Timeline> {
    let block = file.global_blocks.iter().find(|b| &b.key == b"tmln")?;
    let (vd, _) = VersionedDescriptor::parse_prefix(&block.data).ok()?;
    let d = &vd.descriptor;

    let fps = get_val(d, &["rate", "frameRate"]).and_then(parse_number).map_or(30.0, |f| f as f32);
    let duration = get_val(d, &["duration", "numFrames", "frameList"]).and_then(parse_number).map_or(1, |n| (n.round() as usize).max(1));
    let current = get_val(d, &["current", "time"]).and_then(parse_number).map_or(0, |n| n.round().max(0.0) as usize);
    let work_start = get_val(d, &["work_start", "workInTime"]).and_then(parse_number).map_or(0, |n| n.round().max(0.0) as usize);
    let work_end = get_val(d, &["work_end", "workOutTime"]).and_then(parse_number).map_or(duration, |n| (n.round() as usize).max(1));

    let mut t = Timeline { fps: if fps > 0.0 { fps } else { 30.0 }, duration, current, work_start, work_end };
    t.clamp();
    Some(t)
}

/// Exports a video layer's [`VideoData`] into a layer tagged block `vmls`.
pub fn export_video_layer(v: &VideoData) -> TaggedBlock {
    let path_str = match &v.source {
        VideoSource::File { path } => path.as_str(),
        VideoSource::Blank => "",
    };

    let mut desc = Descriptor::new("videoMedia");
    desc.name = UnicodeString(vec![0]);
    desc = desc
        .with("fps", Value::Double(v.fps as f64))
        .with("duration", Value::Integer(v.frames.len().min(i32::MAX as usize) as i32))
        .with("frameCount", Value::Integer(v.frames.len().min(i32::MAX as usize) as i32))
        .with("showAltered", Value::Boolean(v.show_altered))
        .with("hasOriginal", Value::Boolean(v.original_frames.is_some()))
        .with("source", Value::Text(UnicodeString::new_nul(path_str)));

    let vd = VersionedDescriptor::new(desc);
    let mut data = vd.to_bytes();

    // Append frame binary payload
    data.extend_from_slice(&VMLS_PAYLOAD_MAGIC);
    data.extend_from_slice(&VMLS_PAYLOAD_VERSION.to_be_bytes());
    data.extend_from_slice(&(v.frames.len().min(MAX_FRAMES) as u32).to_be_bytes());

    for f in v.frames.iter().take(MAX_FRAMES) {
        if let Ok(bytes) = serialize_surface(f) {
            data.extend_from_slice(&bytes);
        } else {
            data.extend_from_slice(&[0; 20]);
        }
    }

    if let Some(orig) = &v.original_frames {
        data.extend_from_slice(&1u32.to_be_bytes()); // has original frames
        data.extend_from_slice(&(orig.len().min(MAX_FRAMES) as u32).to_be_bytes());
        for f in orig.iter().take(MAX_FRAMES) {
            if let Ok(bytes) = serialize_surface(f) {
                data.extend_from_slice(&bytes);
            } else {
                data.extend_from_slice(&[0; 20]);
            }
        }
    } else {
        data.extend_from_slice(&0u32.to_be_bytes()); // no original frames
    }

    if data.len() % 2 == 1 {
        data.push(0);
    }
    let mut tb = TaggedBlock::new(*b"vmls", data);
    tb.signature = *b"8BIM";
    tb
}

/// Imports [`VideoData`] from a layer record's `vmls` tagged block.
pub fn import_video_layer(rec: &LayerRecord, base_surface: &Surface, timeline: Option<&Timeline>) -> Option<VideoData> {
    let block = rec.block(b"vmls")?;
    let (vd, consumed) = VersionedDescriptor::parse_prefix(&block.data).ok()?;
    let d = &vd.descriptor;

    let fps = get_val(d, &["fps", "rate", "frameRate"]).and_then(parse_number).map_or(timeline.map_or(30.0, |t| t.fps), |f| f as f32);
    let duration = get_val(d, &["duration", "frameCount", "numFrames"]).and_then(parse_number).map_or(timeline.map_or(1, |t| t.duration), |n| (n.round() as usize).max(1));
    let show_altered = match d.get("showAltered") {
        Some(Value::Boolean(b)) => *b,
        _ => true,
    };
    let source = match d.get("source") {
        Some(Value::Text(s)) if !s.to_string_lossy().trim().is_empty() => VideoSource::File { path: s.to_string_lossy() },
        _ => VideoSource::Blank,
    };

    let remaining = block.data.get(consumed..).unwrap_or_default();
    if remaining.len() >= 12 && remaining[0..4] == VMLS_PAYLOAD_MAGIC {
        let version = u32::from_be_bytes((remaining[4..8]).try_into().ok()?);
        if version == VMLS_PAYLOAD_VERSION {
            let mut cursor = &remaining[8..];
            if cursor.len() >= 4 {
                let frame_count = (u32::from_be_bytes((cursor[0..4]).try_into().ok()?) as usize).min(MAX_FRAMES);
                cursor = &cursor[4..];
                let mut frames = Vec::with_capacity(frame_count);
                for _ in 0..frame_count {
                    if let Some(surf) = deserialize_surface(&mut cursor, base_surface.format()) {
                        frames.push(surf);
                    } else {
                        break;
                    }
                }
                if !frames.is_empty() {
                    let mut original_frames = None;
                    if cursor.len() >= 8 {
                        let has_orig = u32::from_be_bytes((cursor[0..4]).try_into().ok()?) != 0;
                        let orig_count = (u32::from_be_bytes((cursor[4..8]).try_into().ok()?) as usize).min(MAX_FRAMES);
                        cursor = &cursor[8..];
                        if has_orig {
                            let mut origs = Vec::with_capacity(orig_count);
                            for _ in 0..orig_count {
                                if let Some(surf) = deserialize_surface(&mut cursor, base_surface.format()) {
                                    origs.push(surf);
                                } else {
                                    break;
                                }
                            }
                            if !origs.is_empty() {
                                original_frames = Some(origs);
                            }
                        }
                    }
                    return Some(VideoData {
                        frames,
                        original_frames,
                        source,
                        fps: if fps > 0.0 { fps } else { 30.0 },
                        show_altered,
                    });
                }
            }
        }
    }

    // Fallback: If no binary frame payload is present (e.g. authored by Photoshop)
    let cur = timeline.map_or(0, |t| t.current).min(duration.saturating_sub(1));
    let mut frames = Vec::with_capacity(duration);
    for i in 0..duration {
        if i == cur {
            frames.push(base_surface.clone());
        } else {
            frames.push(Surface::new(base_surface.format()));
        }
    }

    Some(VideoData {
        frames,
        original_frames: None,
        source,
        fps: if fps > 0.0 { fps } else { 30.0 },
        show_altered,
    })
}
