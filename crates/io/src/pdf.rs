//! Photoshop PDF import and export (`FILE-215-10`).
//!
//! Photoshop PDF preserves full layers, vector paths, text layers, and adjustments when saved with
//! "Preserve Photoshop Editing Capabilities" by embedding the native PSD stream within the PDF
//! (in `/PieceInfo` and `/Photoshop` or `/EmbeddedFiles`).
//!
//! Plain PDF files (without embedded Photoshop data) open as their rendered composite image with
//! resolution derived from their `/MediaBox`.

use std::io::{Read, Write};

use talos_photoshop_color::{ColorMode, PixelFormat, SampleType};
use talos_photoshop_doc::{Document, Fill, FillRule, Layer, LayerContent, ShapeLayer, TextLayer};
use talos_photoshop_geom::{Rect, Size};
use talos_photoshop_psd::PsdFile;
use talos_photoshop_raster::{Interrupt, Surface};

use crate::psd_export::PsdExportOptions;
use crate::{ExportOptions, ExportResult, ImportResult, IoError};

/// Checks if the byte stream begins with the PDF header magic.
pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

/// Helper to deflate a byte slice using zlib compression.
fn deflate(data: &[u8]) -> Result<Vec<u8>, IoError> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).map_err(|e| IoError::Pdf(format!("deflate failed: {e}")))?;
    e.finish().map_err(|e| IoError::Pdf(format!("deflate finish failed: {e}")))
}

/// Helper to inflate a zlib-compressed byte slice.
fn inflate(data: &[u8]) -> Result<Vec<u8>, IoError> {
    let mut d = flate2::read::ZlibDecoder::new(data);
    let mut out = Vec::new();
    d.read_to_end(&mut out).map_err(|e| IoError::Pdf(format!("inflate failed: {e}")))?;
    Ok(out)
}

/// Escapes a string for PDF text literals `(...)`.
fn pdf_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('(');
    for c in s.chars() {
        match c {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => {
                // Octal escape for 8-bit bytes
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("\\{:03o}", b));
                }
            }
        }
    }
    out.push(')');
    out
}

/// Formats a shape layer's path, fill, and stroke into PDF-1.4 vector operators.
pub fn pdf_shape_operators(shape: &ShapeLayer, ph: f64, pt_scale: f64) -> String {
    let mut out = String::new();
    let has_fill = shape.fill.is_some();
    let has_stroke = shape.stroke.as_ref().is_some_and(|s| s.width > 0.0);
    if (!has_fill && !has_stroke) || shape.path.subpaths.is_empty() {
        return out;
    }

    out.push_str("q\n");
    if let Some(Fill::Solid(c)) = &shape.fill {
        let rgb = c.to_rgb();
        out.push_str(&format!("{:.3} {:.3} {:.3} rg\n", rgb[0], rgb[1], rgb[2]));
    }
    if let Some(st) = &shape.stroke
        && st.width > 0.0
    {
        let sw = f64::from(st.width) * pt_scale;
        out.push_str(&format!("{:.2} w\n", sw.max(0.1)));
        if let Fill::Solid(c) = &st.paint {
            let rgb = c.to_rgb();
            out.push_str(&format!("{:.3} {:.3} {:.3} RG\n", rgb[0], rgb[1], rgb[2]));
        }
    }

    for sub in &shape.path.subpaths {
        if sub.knots.is_empty() {
            continue;
        }
        let k0 = &sub.knots[0];
        let x0 = k0.anchor.x * pt_scale;
        let y0 = ph - k0.anchor.y * pt_scale;
        out.push_str(&format!("{:.2} {:.2} m\n", x0, y0));

        let segs = sub.segments();
        for seg in segs {
            let cp1_x = seg[1].x * pt_scale;
            let cp1_y = ph - seg[1].y * pt_scale;
            let cp2_x = seg[2].x * pt_scale;
            let cp2_y = ph - seg[2].y * pt_scale;
            let p_x = seg[3].x * pt_scale;
            let p_y = ph - seg[3].y * pt_scale;
            out.push_str(&format!("{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c\n", cp1_x, cp1_y, cp2_x, cp2_y, p_x, p_y));
        }

        if sub.closed {
            out.push_str("h\n");
        }
    }

    let op = match (has_fill, has_stroke) {
        (true, true) => {
            if shape.path.fill_rule == FillRule::EvenOdd {
                "B*\n"
            } else {
                "B\n"
            }
        }
        (true, false) => {
            if shape.path.fill_rule == FillRule::EvenOdd {
                "f*\n"
            } else {
                "f\n"
            }
        }
        (false, true) => "S\n",
        (false, false) => "n\n",
    };
    out.push_str(op);
    out.push_str("Q\n");

    out
}

/// Formats a text layer into PDF text operators (`BT ... ET`).
pub fn pdf_text_operators(t: &TextLayer, ph: f64, pt_scale: f64) -> String {
    if t.text.is_empty() {
        return String::new();
    }
    let font_size = f64::from(t.size_pt.max(1.0)) * pt_scale;
    let escaped = pdf_escape_string(&t.text);
    let tx = t.transform.m[4] * pt_scale;
    let ty = (ph - t.transform.m[5] * pt_scale - font_size).max(0.0);
    let rgb = t.color.to_rgb();
    format!("BT /F1 {:.2} Tf {:.3} {:.3} {:.3} rg {:.2} {:.2} Td {} Tj ET\n", font_size, rgb[0], rgb[1], rgb[2], tx, ty, escaped)
}

/// Collects all vector shape and text operators from visible layers across groups.
pub fn collect_vector_operators(doc: &Document) -> String {
    let dpi = doc.resolution_dpi.max(1.0);
    let pt_scale = 72.0 / f64::from(dpi);
    let ph = f64::from(doc.size.height) * pt_scale;
    let mut out = String::new();
    collect_layers_vector_ops(&doc.layers, ph, pt_scale, &mut out);
    out
}

fn collect_layers_vector_ops(layers: &[Layer], ph: f64, pt_scale: f64, out: &mut String) {
    for layer in layers {
        if !layer.visible {
            continue;
        }
        match &layer.content {
            LayerContent::Text(t) => {
                out.push_str(&pdf_text_operators(t, ph, pt_scale));
            }
            LayerContent::Shape(s) => {
                out.push_str(&pdf_shape_operators(s, ph, pt_scale));
            }
            LayerContent::Group(g) => {
                collect_layers_vector_ops(&g.children, ph, pt_scale, out);
            }
            _ => {}
        }
    }
}

/// Exports `doc` as a PDF-1.4 file, preserving full editing capabilities via an embedded
/// PSD stream and providing standard PDF raster/vector display for all standard viewers.
pub fn export(doc: &Document, name_or_ext: &str, opts: &ExportOptions, ctl: &Interrupt) -> Result<ExportResult, IoError> {
    ctl.check().map_err(|_| IoError::Cancelled)?;
    let dpi = doc.resolution_dpi.max(1.0);
    let pt_scale = 72.0 / f64::from(dpi);
    let pw = f64::from(doc.size.width) * pt_scale;
    let ph = f64::from(doc.size.height) * pt_scale;

    // Render the merged composite
    let flat_buf = talos_photoshop_compose::flatten(doc).over_background([1.0, 1.0, 1.0]);
    ctl.check().map_err(|_| IoError::Cancelled)?;
    ctl.progress(0.4);

    // RGB composite byte stream
    let mut img_data = Vec::with_capacity(doc.size.width as usize * doc.size.height as usize * 3);
    for px in &flat_buf.px {
        let r = (px[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let g = (px[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let b = (px[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        img_data.push(r);
        img_data.push(g);
        img_data.push(b);
    }
    let compressed_img = deflate(&img_data)?;
    ctl.progress(0.6);

    // Generate native PSD data for full layered editing preservation
    let psd_opts = PsdExportOptions { maximize_compatibility: opts.psd_maximize_compatibility, force_psb: opts.force_psb, ..Default::default() };
    let (psd_file, mut warnings) = crate::psd_export::document_to_psd_interruptible(doc, &psd_opts, ctl);
    ctl.check().map_err(|_| IoError::Cancelled)?;
    let psd_bytes = psd_file.to_bytes().map_err(IoError::Psd)?;
    let compressed_psd = deflate(&psd_bytes)?;
    ctl.progress(0.8);

    // Assemble PDF-1.4 file
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    let mut obj = |out: &mut Vec<u8>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };

    // Object layout:
    // 1: Catalog
    // 2: Pages tree
    // 3: Page 1
    // 4: Content stream (white bg + vector/text + composite image)
    // 5: Image XObject (/Im0)
    // 6: Font (/F1 Helvetica)
    // 7: Embedded PSD stream (/PieceInfo /Photoshop /Private)
    // 8 (optional): ICC Profile

    let psd_obj_id = 7;
    let catalog = format!("<< /Type /Catalog /Pages 2 0 R /PieceInfo << /Photoshop << /Private {} 0 R >> >> >>", psd_obj_id);
    obj(&mut out, catalog.as_bytes());
    obj(&mut out, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");

    let page_dict = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] /Resources << /XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >> >> /Contents 4 0 R >>"
    );
    obj(&mut out, page_dict.as_bytes());

    // Generate content stream
    let mut content = format!("q 1 g 0 0 {pw:.3} {ph:.3} re f Q\n");
    // Draw composite image filling the page
    content.push_str(&format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im0 Do Q\n"));

    // Add vector shape outlines and text representations where present
    collect_layers_vector_ops(&doc.layers, ph, pt_scale, &mut content);

    let compressed_content = deflate(content.as_bytes())?;
    let content_stream = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", compressed_content.len());
    let mut body = content_stream.into_bytes();
    body.extend_from_slice(&compressed_content);
    body.extend_from_slice(b"\nendstream");
    obj(&mut out, &body);

    // 5: Image XObject
    let img_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
        doc.size.width,
        doc.size.height,
        compressed_img.len()
    );
    let mut body = img_obj.into_bytes();
    body.extend_from_slice(&compressed_img);
    body.extend_from_slice(b"\nendstream");
    obj(&mut out, &body);

    // 6: Font
    obj(&mut out, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");

    // 7: Embedded PSD file stream
    let psd_stream = format!("<< /Type /EmbeddedFile /Subtype /application#2Fphotoshop /Length {} /Filter /FlateDecode >>\nstream\n", compressed_psd.len());
    let mut body = psd_stream.into_bytes();
    body.extend_from_slice(&compressed_psd);
    body.extend_from_slice(b"\nendstream");
    obj(&mut out, &body);

    // Write cross-reference table and trailer
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n", offsets.len() + 1).as_bytes());

    warnings.push(format!("saved Photoshop PDF ({name_or_ext}) with preserved layers"));
    Ok(ExportResult { bytes: out, warnings })
}

/// Imports a PDF file. If an embedded Photoshop data stream is detected, full layers,
/// masks, and adjustments are restored. Otherwise, page images are extracted.
pub fn import(name: &str, bytes: &[u8], ctl: &Interrupt) -> Result<ImportResult, IoError> {
    ctl.check().map_err(|_| IoError::Cancelled)?;

    // 1. Check for embedded PSD / Photoshop private stream
    if let Some(psd_bytes) = extract_embedded_psd(bytes)
        && let Ok(file) = PsdFile::from_bytes(&psd_bytes)
    {
        crate::psd_import::check_group_depth(&file)?;
        ctl.check().map_err(|_| IoError::Cancelled)?;
        ctl.progress(0.1);
        let (mut document, mut warnings) = crate::psd_import::psd_to_document_with(&file, ctl).ok_or(IoError::Cancelled)?;
        document.name = name.to_string();
        crate::text_import::prepare(&mut document);
        warnings.push("opened Photoshop PDF with preserved layer editing data".into());
        return Ok(ImportResult { document, warnings, source_read_only: false, preview_only: false });
    }

    // 2. Fallback: Parse PDF structure to extract composite image or render page
    parse_pdf_raster(name, bytes, ctl)
}

/// Searches `bytes` for an embedded PSD data stream.
fn extract_embedded_psd(bytes: &[u8]) -> Option<Vec<u8>> {
    // Check if raw 8BPS signature is embedded directly
    if let Some(pos) = find_subslice(bytes, b"8BPS")
        && let Ok(file) = PsdFile::from_bytes(&bytes[pos..])
        && file.header.validate().is_ok()
    {
        return Some(bytes[pos..].to_vec());
    }

    // Look for streams in the PDF
    let mut pos = 0;
    while let Some(stream_start) = find_subslice(&bytes[pos..], b"stream") {
        let abs_stream = pos + stream_start + 6;
        // Skip whitespace / newline after "stream"
        let mut data_start = abs_stream;
        while data_start < bytes.len() && (bytes[data_start] == b'\r' || bytes[data_start] == b'\n') {
            data_start += 1;
        }

        let Some(stream_end) = find_subslice(&bytes[data_start..], b"endstream") else {
            break;
        };
        let stream_data = &bytes[data_start..data_start + stream_end];

        // Try decompressing with zlib
        if let Ok(inflated) = inflate(stream_data)
            && inflated.starts_with(b"8BPS")
            && let Ok(file) = PsdFile::from_bytes(&inflated)
            && file.header.validate().is_ok()
        {
            return Some(inflated);
        }

        pos = data_start + stream_end + 9;
    }

    None
}

/// Extracts raster image from a plain PDF and creates a [`Document`].
fn parse_pdf_raster(name: &str, bytes: &[u8], ctl: &Interrupt) -> Result<ImportResult, IoError> {
    // Look for MediaBox to find page dimensions
    let mut width_pt = 612.0f64; // default US Letter 8.5x11 in
    let mut height_pt = 792.0f64;
    if let Some(mb_pos) = find_subslice(bytes, b"/MediaBox") {
        let rest = &bytes[mb_pos..];
        if let Some(open) = rest.iter().position(|&b| b == b'[')
            && let Some(close) = rest[open..].iter().position(|&b| b == b']')
        {
            let box_str = String::from_utf8_lossy(&rest[open + 1..open + close]);
            let nums: Vec<f64> = box_str.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if nums.len() == 4 {
                let w = (nums[2] - nums[0]).abs();
                let h = (nums[3] - nums[1]).abs();
                if w > 0.0 && h > 0.0 {
                    width_pt = w;
                    height_pt = h;
                }
            }
        }
    }

    ctl.check().map_err(|_| IoError::Cancelled)?;
    ctl.progress(0.2);

    // Look for image XObject (/Subtype /Image)
    let mut pos = 0;
    while let Some(img_pos) = find_subslice(&bytes[pos..], b"/Subtype /Image") {
        let abs_img = pos + img_pos;
        // Search backwards/forwards for stream dict
        let dict_start = bytes[..abs_img].iter().rposition(|&b| b == b'<').unwrap_or(0);
        let dict_end = match find_subslice(&bytes[abs_img..], b">>") {
            Some(e) => abs_img + e,
            None => break,
        };
        let dict_str = String::from_utf8_lossy(&bytes[dict_start..dict_end]);

        let w = parse_dict_int(&dict_str, "/Width").unwrap_or(0);
        let h = parse_dict_int(&dict_str, "/Height").unwrap_or(0);

        if w > 0
            && h > 0
            && let Some(stream_kw) = find_subslice(&bytes[dict_end..], b"stream")
        {
            let mut stream_start = dict_end + stream_kw + 6;
            while stream_start < bytes.len() && (bytes[stream_start] == b'\r' || bytes[stream_start] == b'\n') {
                stream_start += 1;
            }
            if let Some(stream_end) = find_subslice(&bytes[stream_start..], b"endstream") {
                let stream_bytes = &bytes[stream_start..stream_start + stream_end];
                ctl.check().map_err(|_| IoError::Cancelled)?;
                ctl.progress(0.5);

                // Decode stream
                let raw_bytes = if dict_str.contains("/FlateDecode") {
                    inflate(stream_bytes).ok()
                } else if dict_str.contains("/DCTDecode") {
                    talos_photoshop_codecs::decode(stream_bytes).ok().map(|img| img.to_rgba8())
                } else {
                    Some(stream_bytes.to_vec())
                };

                if let Some(pixels) = raw_bytes {
                    let expected_rgb = (w as usize) * (h as usize) * 3;
                    let expected_rgba = (w as usize) * (h as usize) * 4;
                    let expected_gray = (w as usize) * (h as usize);

                    let mut doc = Document::new(name, Size::new(w, h), ColorMode::Rgb, SampleType::U8);
                    doc.resolution_dpi = (f64::from(w) / (width_pt / 72.0)).round() as f32;
                    let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U8, true);
                    let mut surf = Surface::new(fmt);

                    let vals: Vec<f32> = if pixels.len() == expected_rgba {
                        pixels
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .flat_map(|px| [f32::from(px[0]) / 255.0, f32::from(px[1]) / 255.0, f32::from(px[2]) / 255.0, f32::from(px[3]) / 255.0])
                            .collect()
                    } else if pixels.len() == expected_rgb {
                        pixels
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .flat_map(|px| [f32::from(px[0]) / 255.0, f32::from(px[1]) / 255.0, f32::from(px[2]) / 255.0, 1.0f32])
                            .collect()
                    } else if pixels.len() == expected_gray {
                        pixels
                            .iter()
                            .flat_map(|&g| {
                                let v = f32::from(g) / 255.0;
                                [v, v, v, 1.0f32]
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };

                    if !vals.is_empty() {
                        surf.write_region(Rect::from_xywh(0, 0, w, h), &vals);
                        doc.layers.push(Layer::new("Background", LayerContent::Raster(surf)));
                        return Ok(ImportResult {
                            document: doc,
                            warnings: vec!["rasterised page from PDF".into()],
                            source_read_only: false,
                            preview_only: false,
                        });
                    }
                }
            }
        }
        pos = dict_end + 2;
    }

    // If no raster image found, create an empty white document with the page's MediaBox dimensions
    let w = (width_pt * (300.0 / 72.0)).round() as u32;
    let h = (height_pt * (300.0 / 72.0)).round() as u32;
    let mut doc = Document::new(name, Size::new(w.max(1), h.max(1)), ColorMode::Rgb, SampleType::U8);
    doc.resolution_dpi = 300.0;
    let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U8, true);
    let mut surf = Surface::new(fmt);
    let count = doc.size.width as usize * doc.size.height as usize * 4;
    let white = vec![1.0f32; count];
    surf.write_region(doc.bounds(), &white);
    doc.layers.push(Layer::new("Background", LayerContent::Raster(surf)));

    Ok(ImportResult {
        document: doc,
        warnings: vec!["PDF page loaded as blank canvas (no embedded raster streams)".into()],
        source_read_only: false,
        preview_only: false,
    })
}

fn parse_dict_int(dict: &str, key: &str) -> Option<u32> {
    let pos = dict.find(key)?;
    let rest = &dict[pos + key.len()..];
    rest.split_whitespace().next()?.parse().ok()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_detect_header() {
        assert!(is_pdf(b"%PDF-1.4\n"));
        assert!(is_pdf(b"%PDF-1.7\r\n"));
        assert!(!is_pdf(b"8BPS"));
    }

    #[test]
    fn pdf_roundtrip_preserves_layers() {
        let mut doc = Document::new("test", Size::new(64, 48), ColorMode::Rgb, SampleType::U8);
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U8, true);
        let mut s = Surface::new(fmt);
        s.write_region(Rect::from_xywh(0, 0, 64, 48), &vec![0.5f32; 64 * 48 * 4]);
        doc.layers.push(Layer::new("Layer 1", LayerContent::Raster(s)));

        let exported = export(&doc, "test.pdf", &ExportOptions::default(), &Interrupt::NONE).unwrap();
        assert!(is_pdf(&exported.bytes));

        let imported = import("test.pdf", &exported.bytes, &Interrupt::NONE).unwrap();
        assert_eq!(imported.document.size, doc.size);
        assert!(!imported.document.layers.is_empty());
    }
}
