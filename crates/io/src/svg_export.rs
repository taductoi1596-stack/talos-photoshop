//! Native SVG export (`FILE-216-5` and vector output).
//!
//! Exports a [`Document`]'s shape layers, text layers, vector masks, and layer groups to a
//! clean, standard SVG 1.1/2.0 XML representation that opens losslessly in web browsers,
//! vector editors (Illustrator, Inkscape, Figma), and re-opens in PhotoCraft via [`crate::svg`].

use std::io::Write;

use talos_photoshop_color::Color;
use talos_photoshop_doc::vector::{FillRule, LineCap, LineJoin, Path, ShapeLayer};
use talos_photoshop_doc::{Document, Fill, Layer, LayerContent, TextLayer};
use talos_photoshop_raster::Interrupt;

use crate::{ExportOptions, ExportResult, IoError};

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn color_to_svg(c: &Color) -> (String, f32) {
    let rgb = c.to_rgb();
    let r = (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    let hex = format!("#{r:02x}{g:02x}{b:02x}");
    (hex, c.alpha.clamp(0.0, 1.0))
}

fn path_to_svg_d(path: &Path) -> String {
    let mut d = String::new();
    for sub in &path.subpaths {
        if sub.knots.is_empty() {
            continue;
        }
        let k0 = &sub.knots[0];
        d.push_str(&format!("M {:.3} {:.3} ", k0.anchor.x, k0.anchor.y));
        let segs = sub.segments();
        for seg in segs {
            d.push_str(&format!(
                "C {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} ",
                seg[1].x, seg[1].y, seg[2].x, seg[2].y, seg[3].x, seg[3].y
            ));
        }
        if sub.closed {
            d.push_str("Z ");
        }
    }
    d.trim_end().to_string()
}

fn render_shape(shape: &ShapeLayer, layer: &Layer, out: &mut String) {
    let d = path_to_svg_d(&shape.path);
    if d.is_empty() {
        return;
    }
    let mut attrs = Vec::new();
    attrs.push(format!("id=\"{}\"", xml_escape(&layer.name)));
    attrs.push(format!("d=\"{d}\""));

    if shape.path.fill_rule == FillRule::EvenOdd {
        attrs.push("fill-rule=\"evenodd\"".into());
    }

    match &shape.fill {
        Some(Fill::Solid(c)) => {
            let (hex, alpha) = color_to_svg(c);
            attrs.push(format!("fill=\"{hex}\""));
            if alpha < 0.999 {
                attrs.push(format!("fill-opacity=\"{alpha:.3}\""));
            }
        }
        _ => {
            attrs.push("fill=\"none\"".into());
        }
    }

    if let Some(st) = &shape.stroke
        && st.width > 0.0
    {
        attrs.push(format!("stroke-width=\"{:.3}\"", st.width));
        match &st.paint {
            Fill::Solid(c) => {
                let (hex, alpha) = color_to_svg(c);
                attrs.push(format!("stroke=\"{hex}\""));
                if alpha < 0.999 {
                    attrs.push(format!("stroke-opacity=\"{alpha:.3}\""));
                }
            }
            _ => {
                attrs.push("stroke=\"none\"".into());
            }
        }
        match st.cap {
            LineCap::Round => attrs.push("stroke-linecap=\"round\"".into()),
            LineCap::Square => attrs.push("stroke-linecap=\"square\"".into()),
            LineCap::Butt => {}
        }
        match st.join {
            LineJoin::Round => attrs.push("stroke-linejoin=\"round\"".into()),
            LineJoin::Bevel => attrs.push("stroke-linejoin=\"bevel\"".into()),
            LineJoin::Miter => {}
        }
    } else {
        attrs.push("stroke=\"none\"".into());
    }

    if layer.opacity < 0.999 {
        attrs.push(format!("opacity=\"{:.3}\"", layer.opacity));
    }

    if layer.vector_mask.is_some() {
        attrs.push(format!("clip-path=\"url(#clip-mask-{})\"", layer.id.0));
    }

    out.push_str(&format!("  <path {} />\n", attrs.join(" ")));
}

fn render_text(text: &TextLayer, layer: &Layer, out: &mut String) {
    let mut attrs = Vec::new();
    attrs.push(format!("id=\"{}\"", xml_escape(&layer.name)));
    attrs.push(format!("font-family=\"{}\"", xml_escape(&text.font_family)));
    attrs.push(format!("font-size=\"{:.2}\"", text.size_pt));

    let (hex, alpha) = color_to_svg(&text.color);
    attrs.push(format!("fill=\"{hex}\""));
    if alpha < 0.999 {
        attrs.push(format!("fill-opacity=\"{alpha:.3}\""));
    }

    let tx = text.transform.m[4];
    let ty = text.transform.m[5] + f64::from(text.size_pt);
    attrs.push(format!("x=\"{tx:.2}\""));
    attrs.push(format!("y=\"{ty:.2}\""));

    if layer.opacity < 0.999 {
        attrs.push(format!("opacity=\"{:.3}\"", layer.opacity));
    }

    if layer.vector_mask.is_some() {
        attrs.push(format!("clip-path=\"url(#clip-mask-{})\"", layer.id.0));
    }

    out.push_str(&format!("  <text {}>{}</text>\n", attrs.join(" "), xml_escape(&text.text)));
}

fn render_layers(layers: &[Layer], out: &mut String, ctl: &Interrupt) -> Result<(), IoError> {
    for layer in layers {
        ctl.check().map_err(|_| IoError::Cancelled)?;
        if !layer.visible {
            continue;
        }
        match &layer.content {
            LayerContent::Shape(s) => render_shape(s, layer, out),
            LayerContent::Text(t) => render_text(t, layer, out),
            LayerContent::Group(g) => {
                let mut g_attrs = Vec::new();
                g_attrs.push(format!("id=\"{}\"", xml_escape(&layer.name)));
                if layer.opacity < 0.999 {
                    g_attrs.push(format!("opacity=\"{:.3}\"", layer.opacity));
                }
                if layer.vector_mask.is_some() {
                    g_attrs.push(format!("clip-path=\"url(#clip-mask-{})\"", layer.id.0));
                }
                out.push_str(&format!("  <g {}>\n", g_attrs.join(" ")));
                render_layers(&g.children, out, ctl)?;
                out.push_str("  </g>\n");
            }
            _ => {
                // Raster or other layer contents are approximated as flat bounds or ignored in vector export
            }
        }
    }
    Ok(())
}

fn collect_vector_masks<'a>(layers: &'a [Layer], defs: &mut Vec<(u64, &'a Path)>) {
    for l in layers {
        if let Some(vm) = &l.vector_mask
            && !vm.path.is_empty()
        {
            defs.push((l.id.0, &vm.path));
        }
        if let LayerContent::Group(g) = &l.content {
            collect_vector_masks(&g.children, defs);
        }
    }
}

/// Exports `doc` to an SVG document (or compressed `.svgz` when requested).
pub fn export_svg(doc: &Document, name_or_ext: &str, _opts: &ExportOptions, ctl: &Interrupt) -> Result<ExportResult, IoError> {
    ctl.check().map_err(|_| IoError::Cancelled)?;
    let w = doc.size.width;
    let h = doc.size.height;

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n"
    ));

    // Collect and write defs (e.g. clip paths for vector masks)
    let mut masks = Vec::new();
    collect_vector_masks(&doc.layers, &mut masks);
    if !masks.is_empty() {
        out.push_str("  <defs>\n");
        for (id, path) in masks {
            let d = path_to_svg_d(path);
            out.push_str(&format!("    <clipPath id=\"clip-mask-{id}\">\n"));
            out.push_str(&format!("      <path d=\"{d}\" />\n"));
            out.push_str("    </clipPath>\n");
        }
        out.push_str("  </defs>\n");
    }

    ctl.progress(0.3);
    render_layers(&doc.layers, &mut out, ctl)?;
    ctl.progress(0.8);
    out.push_str("</svg>\n");

    let is_svgz = name_or_ext.ends_with(".svgz") || name_or_ext.eq_ignore_ascii_case("svgz");
    let bytes = if is_svgz {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(out.as_bytes()).map_err(|e| IoError::Svg(format!("gzip compression failed: {e}")))?;
        enc.finish().map_err(|e| IoError::Svg(format!("gzip finish failed: {e}")))?
    } else {
        out.into_bytes()
    };

    ctl.progress(1.0);
    Ok(ExportResult { bytes, warnings: Vec::new() })
}
