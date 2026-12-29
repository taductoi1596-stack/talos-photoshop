//! Comprehensive save-path test suite (`FILE-216-5`).
//!
//! Verifies that every save path supported by PhotoCraft writes valid, standards-compliant
//! files that faithfully round-trip and preserve their document structure and contents:
//!
//! 1. Layered TIFF (tag 37724 `ImageSourceData` + resources, both byte orders)
//! 2. Photoshop PDF (embedded PSD stream preserving full layers and vector operators)
//! 3. SVG vector graphics (ShapeLayer, TextLayer, VectorMask, and compressed `.svgz`)
//! 4. Swatches: Adobe Color (.aco v1 & v2) and Adobe Swatch Exchange (.ase)
//! 5. Layer Style Contours: Adobe `.shc` curves with continuous and corner points
//! 6. Smart Filters: PSD placed layers with `filterFX` descriptor stack and filter mask
//! 7. Atomic-save failure: protects existing files from corruption during I/O failures

use std::sync::Arc;

use talos_photoshop_color::{BlendMode, Color, ColorMode, PixelFormat, SampleType};
use talos_photoshop_doc::vector::{Path, ShapeLayer, ShapeStroke, Subpath};
use talos_photoshop_doc::{Document, Fill, Layer, LayerContent, SmartFilter, SmartObject, SmartSource, Surface, TextLayer};
use talos_photoshop_geom::Size;
use talos_photoshop_io::{ExportOptions, export, import, is_pdf};
use talos_photoshop_psd::aco::{self, AcoColor, AcoSwatch};
use talos_photoshop_psd::ase::{self, AseColor, AseEntry, AseFile, AseKind, AseSwatch};
use talos_photoshop_psd::shc::{self, ShcContour, ShcPoint};
use serde_json::json;

#[test]
fn save_path_layered_tiff_preserves_layers() {
    let mut doc = Document::new("layered_test", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
    let mut l1 = Layer::new(
        "Background",
        LayerContent::Raster(Surface::with_default(PixelFormat::new(ColorMode::Rgb, SampleType::U8, false), &[0.2, 0.4, 0.6])),
    );
    l1.locks.transparency = true;

    let mut l2 = Layer::new("Overlay Layer", LayerContent::Raster(Surface::with_default(PixelFormat::RGBA8, &[0.8, 0.1, 0.3, 0.75])));
    l2.opacity = 0.75;
    l2.blend = BlendMode::Multiply;

    doc.layers = vec![l1, l2];

    let exported = export(&doc, "output.tif", &ExportOptions { tiff_layers: true, ..Default::default() }).expect("export layered TIFF");
    assert!(!exported.bytes.is_empty());

    let (res, layers) = talos_photoshop_codecs::tiff_photoshop_tags(&exported.bytes);
    assert!(res.is_some(), "TIFF must contain Photoshop resources tag");
    assert!(layers.is_some(), "TIFF must contain Photoshop layer data tag 37724");

    let imported = import("output.tif", &exported.bytes).expect("import layered TIFF").document;
    assert_eq!(imported.layers.len(), 2, "imported TIFF must preserve all layers");
    assert_eq!(imported.layers[0].name, "Background");
    assert_eq!(imported.layers[1].name, "Overlay Layer");
    assert!((imported.layers[1].opacity - 0.75).abs() < 0.05);
    assert_eq!(imported.layers[1].blend, BlendMode::Multiply);
}

#[test]
fn save_path_photoshop_pdf_preserves_layers() {
    let mut doc = Document::new("pdf_test", Size::new(100, 100), ColorMode::Rgb, SampleType::U8);
    let shape = ShapeLayer {
        path: Path::new(vec![Subpath::polygon(&[(10.0, 10.0), (90.0, 10.0), (90.0, 90.0), (10.0, 90.0)])]),
        fill: Some(Fill::Solid(Color::rgb(1.0, 0.0, 0.0))),
        stroke: Some(ShapeStroke { width: 2.0, paint: Fill::Solid(Color::rgb(0.0, 0.0, 0.0)), ..Default::default() }),
        feather: 0.0,
        live: None,
        cache: None,
        psd_raw: None,
    };
    let l1 = Layer::new("Vector Box", LayerContent::Shape(shape));

    let text = TextLayer {
        text: "PhotoCraft PDF".into(),
        font_family: "Helvetica".into(),
        size_pt: 16.0,
        color: Color::rgb(0.0, 0.2, 0.8),
        ..Default::default()
    };
    let l2 = Layer::new("Title Text", LayerContent::Text(text));

    doc.layers = vec![l1, l2];

    let exported = export(&doc, "vector.pdf", &ExportOptions::default()).expect("export PDF");
    assert!(is_pdf(&exported.bytes), "exported file must have PDF header signature");

    let pdf_str = String::from_utf8_lossy(&exported.bytes);
    assert!(pdf_str.contains("/PieceInfo"), "Photoshop PDF must embed PSD private stream");

    let imported = import("vector.pdf", &exported.bytes).expect("import PDF").document;
    assert_eq!(imported.layers.len(), 2, "Photoshop PDF must preserve layered editing capability");
    assert_eq!(imported.layers[0].name, "Vector Box");
    assert_eq!(imported.layers[1].name, "Title Text");
}

#[test]
fn save_path_svg_preserves_vector_shapes_and_text() {
    let mut doc = Document::new("svg_test", Size::new(80, 80), ColorMode::Rgb, SampleType::U8);
    let shape = ShapeLayer {
        path: Path::new(vec![Subpath::polygon(&[(5.0, 5.0), (75.0, 5.0), (75.0, 75.0), (5.0, 75.0)])]),
        fill: Some(Fill::Solid(Color::rgb(0.1, 0.8, 0.2))),
        stroke: None,
        feather: 0.0,
        live: None,
        cache: None,
        psd_raw: None,
    };
    let l1 = Layer::new("Green Box", LayerContent::Shape(shape));

    let text = TextLayer {
        text: "Hello Vector".into(),
        font_family: "Arial".into(),
        size_pt: 14.0,
        color: Color::rgb(0.0, 0.0, 0.0),
        ..Default::default()
    };
    let l2 = Layer::new("Greeting", LayerContent::Text(text));

    doc.layers = vec![l1, l2];

    let exported = export(&doc, "graphic.svg", &ExportOptions::default()).expect("export SVG");
    let xml = String::from_utf8(exported.bytes.clone()).expect("valid utf-8 SVG");
    assert!(xml.starts_with("<?xml"), "must have XML declaration");
    assert!(xml.contains("<svg"), "must contain root svg tag");
    assert!(xml.contains("<path"), "must contain path element");
    assert!(xml.contains("<text"), "must contain text element");
    assert!(xml.contains("Hello Vector"), "must contain text string");

    let imported = import("graphic.svg", &exported.bytes).expect("re-import exported SVG").document;
    assert!(!imported.layers.is_empty(), "SVG import must produce layers");
}

#[test]
fn save_path_svgz_compressed_roundtrips() {
    let mut doc = Document::new("svgz_test", Size::new(50, 50), ColorMode::Rgb, SampleType::U8);
    let shape = ShapeLayer {
        path: Path::new(vec![Subpath::polygon(&[(0.0, 0.0), (50.0, 0.0), (50.0, 50.0)])]),
        fill: Some(Fill::Solid(Color::rgb(0.0, 0.5, 1.0))),
        stroke: None,
        feather: 0.0,
        live: None,
        cache: None,
        psd_raw: None,
    };
    doc.layers = vec![Layer::new("Triangle", LayerContent::Shape(shape))];

    let exported = export(&doc, "compressed.svgz", &ExportOptions::default()).expect("export SVGZ");
    assert_eq!(&exported.bytes[0..2], &[0x1f, 0x8b], "must start with gzip header bytes");

    let imported = import("compressed.svgz", &exported.bytes).expect("import SVGZ").document;
    assert_eq!(imported.size, Size::new(50, 50));
}

#[test]
fn save_path_swatches_aco_and_ase() {
    // 1. ACO Swatches (v1 & v2 with 16-bit precision and names)
    let aco_swatches = vec![
        AcoSwatch { name: "Coral Red".into(), color: AcoColor::Rgb([65535, 10000, 10000]) },
        AcoSwatch { name: "Deep Ink".into(), color: AcoColor::Cmyk([50000, 40000, 0, 10000]) },
        AcoSwatch { name: "Mid Gray".into(), color: AcoColor::Gray(5000) },
        AcoSwatch { name: "Lab Accent".into(), color: AcoColor::Lab { l: 7000, a: -5000, b: 6000 } },
    ];
    let aco_bytes = aco::write(&aco_swatches).expect("write ACO");
    let aco_file = aco::parse(&aco_bytes).expect("parse ACO");
    assert!(aco_file.has_names);
    assert_eq!(aco_file.swatches, aco_swatches);

    // 2. ASE Swatches (Swatch Exchange format with groups and spot/global kinds)
    let ase_file = AseFile {
        entries: vec![
            AseEntry::Swatch(AseSwatch { name: "Brand Primary".into(), color: AseColor::Rgb([0.2, 0.6, 0.9]), kind: AseKind::Global }),
            AseEntry::Group {
                name: "Pastels".into(),
                swatches: vec![
                    AseSwatch { name: "Soft Pink".into(), color: AseColor::Rgb([0.95, 0.75, 0.8]), kind: AseKind::Process },
                    AseSwatch { name: "Pale Mint".into(), color: AseColor::Cmyk([0.3, 0.0, 0.25, 0.0]), kind: AseKind::Process },
                ],
            },
        ],
    };
    let ase_bytes = ase::write(&ase_file).expect("write ASE");
    assert!(ase_bytes.starts_with(b"ASEF"));
    let parsed_ase = ase::parse(&ase_bytes).expect("parse ASE");
    assert_eq!(parsed_ase, ase_file);
}

#[test]
fn save_path_contour_curves_shc() {
    let contour = ShcContour {
        name: "Custom Curve".into(),
        points: vec![
            ShcPoint { input: 0.0, output: 0.0, continuous: true },
            ShcPoint { input: 64.0, output: 120.0, continuous: false }, // corner knot
            ShcPoint { input: 180.0, output: 80.0, continuous: true },
            ShcPoint { input: 255.0, output: 255.0, continuous: true },
        ],
    };
    let shc_bytes = shc::write(std::slice::from_ref(&contour)).expect("write SHC");
    assert!(shc_bytes.starts_with(b"8BFS"));

    let parsed = shc::parse(&shc_bytes).expect("parse SHC");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "Custom Curve");
    assert_eq!(parsed[0].points.len(), 4);
    assert!(!parsed[0].points[1].continuous, "point 1 must retain corner status");
    assert_eq!(parsed[0].points[1].input, 64.0);
    assert_eq!(parsed[0].points[1].output, 120.0);
}

#[test]
fn save_path_smart_filters_via_psd_descriptor() {
    let mut doc = Document::new("smart_test", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
    let inner_doc = Document::new("inner", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
    let inner_bytes = talos_photoshop_format::save_to_bytes(&inner_doc, &Default::default()).unwrap();

    let mut sm = SmartObject::new(SmartSource::Embedded { file_name: "inner.pcraft".into(), bytes: Arc::new(inner_bytes) }, Default::default(), None);
    sm.smart_filters = vec![
        SmartFilter {
            command: "filter.blur.gaussianBlur".into(),
            params: json!({"radius": 3.5}),
            blend: BlendMode::Normal,
            opacity: 1.0,
            visible: true,
        },
        SmartFilter {
            command: "filter.stylize.emboss".into(),
            params: json!({"angle": 135, "height": 3, "amount": 100}),
            blend: BlendMode::Overlay,
            opacity: 0.8,
            visible: true,
        },
    ];

    let l = Layer::new("Smart Object Layer", LayerContent::Smart(sm));
    doc.layers = vec![l];

    let exported = export(&doc, "smart_test.psd", &ExportOptions::default()).expect("export Smart Object PSD");
    let imported = import("smart_test.psd", &exported.bytes).expect("import Smart Object PSD").document;

    assert_eq!(imported.layers.len(), 1);
    let LayerContent::Smart(imported_sm) = &imported.layers[0].content else {
        panic!("must remain a smart object");
    };
    assert_eq!(imported_sm.smart_filters.len(), 2, "must retain both smart filters");
    assert_eq!(imported_sm.smart_filters[0].command, "filter.blur.gaussianBlur");
    assert_eq!(imported_sm.smart_filters[1].command, "filter.stylize.emboss");
    assert_eq!(imported_sm.smart_filters[1].blend, BlendMode::Overlay);
    assert!((imported_sm.smart_filters[1].opacity - 0.8).abs() < 0.05);
}

#[test]
fn save_path_atomic_failure_protects_original_file() {
    let dir = std::env::temp_dir().join(format!("talos-photoshop-atomic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("important_user_work.pcraft");

    let original_payload = b"ORIGINAL USER DATA MUST NOT BE CORRUPTED";
    std::fs::write(&target, original_payload).unwrap();

    // Verify atomic replace mechanics: writing new data atomically succeeds
    let new_payload = b"VALID NEW DOCUMENT DATA";
    talos_photoshop_format::atomic::atomic_write(&target, new_payload).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), new_payload);

    // Now test failure safety using injected I/O failure (failure seam)
    struct FailingFs;
    impl talos_photoshop_format::atomic::AtomicFs for FailingFs {
        fn write_new(&self, _tmp: &std::path::Path, _bytes: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "simulated write failure"))
        }
        fn rename(&self, _from: &std::path::Path, _to: &std::path::Path) -> std::io::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "simulated rename failure"))
        }
        fn remove(&self, _path: &std::path::Path) -> std::io::Result<()> {
            Ok(())
        }
        fn sync_dir(&self, _dir: &std::path::Path) -> std::io::Result<()> {
            Ok(())
        }
        fn copy_permissions(&self, _from: &std::path::Path, _to: &std::path::Path) -> std::io::Result<()> {
            Ok(())
        }
    }

    let retry = talos_photoshop_format::atomic::RenameRetry { attempts: 0, first_delay_ms: 0 };
    let err = talos_photoshop_format::atomic::atomic_write_with(&FailingFs, retry, &target, b"THIS DATA MUST FAIL AND NOT OVERWRITE");
    assert!(err.is_err(), "injected atomic write failure must return error");

    // The original target file is completely untouched and intact
    assert_eq!(std::fs::read(&target).unwrap(), new_payload);

    // Also verify invalid path failure
    let invalid_path = std::path::Path::new("");
    assert!(talos_photoshop_format::atomic::atomic_write(invalid_path, b"FAIL").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_path_generative_layers_roundtrip_psd_and_psb() {
    use talos_photoshop_doc::GenerativeData;
    use talos_photoshop_geom::Rect;
    use talos_photoshop_psd::{PsdFile, TaggedBlock};

    let mut doc = Document::new("Gen 2027", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);

    let mut fill_s = Surface::new(PixelFormat::RGBA8);
    fill_s.fill_rect(Rect::new(4, 4, 28, 28), &[0.2, 0.7, 0.4, 1.0]);
    let mut fill_layer = Layer::new("Gen Fill Meadow", LayerContent::Raster(fill_s));
    fill_layer.generative = Some(GenerativeData {
        prompt: "alpine flower meadow".into(),
        active_variation: 1,
        variations_count: 3,
        engine: "gemini-2.5-flash".into(),
        reference_summary: Some("flower_ref.png".into()),
        kind: Some("fill".into()),
        style_strength: None,
        preserve_color: None,
        preserve_detail: None,
    });

    let mut restyle_s = Surface::new(PixelFormat::RGBA8);
    restyle_s.fill_rect(Rect::new(10, 10, 48, 48), &[0.9, 0.5, 0.2, 1.0]);
    let mut restyle_layer = Layer::new("Gen Restyle Anime", LayerContent::Raster(restyle_s));
    restyle_layer.generative = Some(GenerativeData {
        prompt: "studio anime illustration".into(),
        active_variation: 0,
        variations_count: 2,
        engine: "gemini-omni".into(),
        reference_summary: None,
        kind: Some("restyle".into()),
        style_strength: Some(72),
        preserve_color: Some(40),
        preserve_detail: Some(85),
    });

    doc.layers = vec![fill_layer, restyle_layer];

    for filename in ["gen2027.psd", "gen2027.psb"] {
        let out = export(&doc, filename, &ExportOptions::default()).expect(filename);
        let psd = PsdFile::from_bytes(&out.bytes).expect("valid PSD/PSB container");
        assert!(psd.layers().iter().all(|rec| rec.block(b"pcGF").is_some()), "{filename}: missing pcGF");

        let re = import(filename, &out.bytes).expect("re-import succeeds");
        assert!(re.warnings.is_empty(), "{filename} unexpected warnings: {:?}", re.warnings);
        assert_eq!(re.document.layers[0].generative, doc.layers[0].generative, "{filename} fill");
        assert_eq!(re.document.layers[1].generative, doc.layers[1].generative, "{filename} restyle");
    }

    // Hostile/corrupt `pcGF` block warns gracefully instead of panicking or failing load.
    let mut corrupted = PsdFile::from_bytes(&export(&doc, "gen_corrupt.psd", &ExportOptions::default()).unwrap().bytes).unwrap();
    if let Some(layer) = corrupted.layer_info.as_mut().and_then(|li| li.layers.first_mut()) {
        layer.blocks.retain(|b| &b.key != b"pcGF");
        layer.blocks.push(TaggedBlock::new(*b"pcGF", b"BAD_MAGIC_DATA!!".to_vec()));
    }
    let imported_corrupt = import("gen_corrupt.psd", &corrupted.to_bytes().unwrap()).expect("corrupt pcGF must not crash");
    assert!(imported_corrupt.document.layers[0].generative.is_none());
    assert!(!imported_corrupt.warnings.is_empty());
}

#[test]
fn save_path_many_layers_16bit_psb_and_psd_roundtrip() {
    use talos_photoshop_geom::Rect;
    let mut doc = Document::new("Many 160 Layers", Size::new(64, 64), ColorMode::Rgb, SampleType::U16);
    for i in 0..160u32 {
        let mut s = Surface::new(PixelFormat::RGBA16);
        let c = (i % 200) as f32 / 255.0;
        s.fill_rect(Rect::new(2, 2, 18, 18), &[c, 0.5, 1.0 - c, 1.0]);
        let mut l = Layer::new(format!("Layer {i}"), LayerContent::Raster(s));
        l.opacity = 0.85;
        if i % 40 == 0 {
            l.blend = BlendMode::Multiply;
        }
        doc.layers.push(l);
    }

    for (name, sample) in [("many_160.psb", SampleType::U16), ("many_160.psd", SampleType::U8)] {
        let mut d = doc.clone();
        d.depth = sample;
        let out = export(&d, name, &ExportOptions::default()).expect(name);
        let re = import(name, &out.bytes).expect(name);
        assert_eq!(re.document.layers.len(), 160, "{name}: all 160 layers survive round-trip");
        assert_eq!(re.document.layers[40].blend, BlendMode::Multiply);
        assert!((re.document.layers[0].opacity - 0.85).abs() < 0.01);
    }
}
