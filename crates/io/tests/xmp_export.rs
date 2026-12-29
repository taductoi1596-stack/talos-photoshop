//! #647: Export As's Metadata: None (`XmpEmbed::None`) embeds none of the document's XMP (the
//! packet lists the text of every type layer and one id per placed document); the default,
//! `XmpEmbed::All`, keeps it as Save As does, and layered saves (PSD, `.pcraft`) always keep it.

use talos_photoshop_color::{ColorMode, SampleType};
use talos_photoshop_doc::{Document, Layer, LayerContent, Size};
use talos_photoshop_io::{ExportOptions, XmpEmbed, export};
use talos_photoshop_raster::Surface;

const XMP: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF>\
<photoshop:DocumentAncestors><rdf:Bag><rdf:li>xmp.did:11111111-2222-3333-4444-555555555555</rdf:li></rdf:Bag></photoshop:DocumentAncestors>\
<photoshop:TextLayers><rdf:Bag><rdf:li>Secret campaign copy</rdf:li></rdf:Bag></photoshop:TextLayers>\
</rdf:RDF></x:xmpmeta>";

fn doc_with_xmp() -> Document {
    let mut d = Document::new("x", Size::new(8, 6), ColorMode::Rgb, SampleType::U8);
    let mut s = Surface::new(d.pixel_format());
    s.fill_rect(talos_photoshop_geom::Rect::new(0, 0, 8, 6), &[0.5, 0.4, 0.3, 1.0]);
    d.layers.push(Layer::new("flat", LayerContent::Raster(s)));
    d.metadata.xmp = Some(XMP.to_string());
    d
}

fn leaks_xmp(bytes: &[u8]) -> bool {
    let s = String::from_utf8_lossy(bytes);
    s.contains("x:xmpmeta") || s.contains("DocumentAncestors") || s.contains("Secret campaign copy")
}

#[test]
fn metadata_none_embeds_no_xmp() {
    let opts = ExportOptions { xmp: XmpEmbed::None, ..ExportOptions::default() };
    for ext in ["png", "jpg", "webp", "tif"] {
        let r = export(&doc_with_xmp(), &format!("out.{ext}"), &opts).expect(ext);
        assert!(!leaks_xmp(&r.bytes), "{ext}: the document XMP leaked into the export");
    }
}

#[test]
fn all_embeds_the_whole_packet_and_is_the_default() {
    assert_eq!(ExportOptions::default().xmp, XmpEmbed::All);
    let opts = ExportOptions { xmp: XmpEmbed::All, ..ExportOptions::default() };
    for ext in ["png", "jpg", "webp"] {
        let r = export(&doc_with_xmp(), &format!("out.{ext}"), &opts).expect(ext);
        assert!(leaks_xmp(&r.bytes), "{ext}: XmpEmbed::All must embed the packet");
    }
}

#[test]
fn layered_saves_keep_the_xmp_whatever_the_option() {
    for opts in [ExportOptions::default(), ExportOptions { xmp: XmpEmbed::None, ..ExportOptions::default() }] {
        let psd = export(&doc_with_xmp(), "out.psd", &opts).expect("psd");
        assert!(leaks_xmp(&psd.bytes), "PSD always keeps the document XMP");
        let pcraft = export(&doc_with_xmp(), "out.pcraft", &opts).expect("pcraft");
        assert!(leaks_xmp(&pcraft.bytes), ".pcraft always keeps the document XMP");
    }
}

#[test]
fn c2pa_content_credentials_roundtrip_psd_and_pcraft_and_jpeg() {
    let mut d = Document::new("c2pa_doc", Size::new(8, 6), ColorMode::Rgb, SampleType::U8);
    let mut s = Surface::new(d.pixel_format());
    s.fill_rect(talos_photoshop_geom::Rect::new(0, 0, 8, 6), &[0.5, 0.4, 0.3, 1.0]);
    d.layers.push(Layer::new("flat", LayerContent::Raster(s)));
    let c2pa_data = std::sync::Arc::new(b"JP\0\0synthetic_c2pa_manifest_jumbf_block".to_vec());
    d.metadata.c2pa = Some(c2pa_data.clone());

    // PSD roundtrip
    let psd_bytes = export(&d, "test.psd", &ExportOptions::default()).unwrap().bytes;
    let imported_psd = talos_photoshop_io::import("test.psd", &psd_bytes).unwrap().document;
    assert_eq!(imported_psd.metadata.c2pa.as_deref().map(|v| v.as_slice()), Some(c2pa_data.as_slice()), "C2PA preserved through PSD");

    // .pcraft roundtrip
    let pcraft_bytes = export(&d, "test.pcraft", &ExportOptions::default()).unwrap().bytes;
    let imported_pcraft = talos_photoshop_io::import("test.pcraft", &pcraft_bytes).unwrap().document;
    assert_eq!(imported_pcraft.metadata.c2pa.as_deref().map(|v| v.as_slice()), Some(c2pa_data.as_slice()), "C2PA preserved through .pcraft");

    // JPEG roundtrip
    let jpg_bytes = export(&d, "test.jpg", &ExportOptions::default()).unwrap().bytes;
    let imported_jpg = talos_photoshop_io::import("test.jpg", &jpg_bytes).unwrap().document;
    assert_eq!(imported_jpg.metadata.c2pa.as_deref().map(|v| v.as_slice()), Some(c2pa_data.as_slice()), "C2PA preserved through JPEG flat");
}
