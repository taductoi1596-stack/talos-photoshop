//! Camera raw import: synthetic DNG / CR2 develop into a 16-bit ProPhoto
//! document; unsupported raw variants fall back to the embedded preview.

use talos_photoshop_codecs::{ChannelLayout, EncodeOptions, Format, Image};
use talos_photoshop_color::{ColorMode, SampleType};
use talos_photoshop_io::{IoError, import};
use talos_photoshop_raw::testgen::{Cr2Spec, DngSpec, TiffBuilder, Val, mosaic, scene};

#[test]
fn dng_opens_as_16_bit_prophoto() {
    let (w, h) = (40, 24);
    let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
    spec.as_shot_neutral = Some([0.6, 1.0, 0.8]);
    let r = import("shot.dng", &spec.build()).unwrap();
    let d = &r.document;
    assert_eq!((d.size.width, d.size.height), (40, 24));
    assert_eq!(d.mode, ColorMode::Rgb);
    assert_eq!(d.depth, SampleType::U16);
    assert_eq!(d.layers.len(), 1);
    let icc = d.icc_profile.as_ref().expect("profile");
    assert_eq!(icc.as_slice(), &talos_photoshop_cms::Builtin::ProPhotoCompat.profile().to_bytes()[..]);
    assert!(r.warnings.iter().any(|w| w.contains("DNG") && w.contains("ProPhoto")), "{:?}", r.warnings);
}

/// #3497: a monochrome (one-sample LinearRaw) DNG, as VueScan writes film scans, opens as a
/// 16-bit RGB document (neutral grey) instead of failing as unsupported.
#[test]
fn monochrome_dng_opens() {
    let (w, h) = (40, 24);
    let data: Vec<u16> = (0..w * h).map(|i| (i % w * 1600) as u16).collect();
    let r = import("S261009_90_67.dng", &DngSpec::monochrome(w, h, data).build()).unwrap();
    let d = &r.document;
    assert_eq!((d.size.width, d.size.height, d.mode, d.depth), (40, 24, ColorMode::Rgb, SampleType::U16));
    assert!(r.warnings.iter().all(|w| !w.contains("colour matrix") && !w.contains("preview")), "{:?}", r.warnings);
}

#[test]
fn cr2_opens() {
    let (w, h) = (48, 16);
    let data = mosaic(&scene(w, h), w, [0, 1, 1, 2], 256, 12000);
    let spec =
        Cr2Spec { width: w, height: h, data, precision: 14, components: 2, slices: vec![24, 24], borders: None, wb_rggb: None, orientation: 6, model_id: None };
    let r = import("IMG_0001.CR2", &spec.build()).unwrap();
    // Orientation 6 rotates the 48×16 sensor image to 16×48.
    assert_eq!((r.document.size.width, r.document.size.height), (16, 48));
    assert_eq!(r.document.depth, SampleType::U16);
}

/// A NEF-like file with Nikon's (undocumented) compression and a full-size
/// baseline JPEG preview in IFD0.
fn nef_with_preview() -> Vec<u8> {
    let img = Image::from_u8(32, 20, ChannelLayout::Rgb, vec![180; 32 * 20 * 3]).unwrap();
    let jpeg = talos_photoshop_codecs::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
    let mut t = TiffBuilder::default();
    let strip = t.blob(vec![0; 64]);
    let preview = t.blob(jpeg.clone());
    let raw = t.ifd(vec![
        (256, Val::Long(vec![8])),
        (257, Val::Long(vec![8])),
        (258, Val::Short(vec![12])),
        (259, Val::Short(vec![34713])),
        (262, Val::Short(vec![32803])),
        (273, Val::Blobs(vec![strip])),
        (279, Val::Long(vec![64])),
        (33421, Val::Short(vec![2, 2])),
        (33422, Val::Byte(vec![0, 1, 1, 2])),
    ]);
    let ifd0 = t.ifd(vec![
        (271, Val::Ascii("NIKON CORPORATION".into())),
        (330, Val::Ifds(vec![raw])),
        (513, Val::Blobs(vec![preview])),
        (514, Val::Long(vec![jpeg.len() as u32])),
    ]);
    t.chain = vec![ifd0];
    t.build()
}

#[test]
fn unsupported_raw_falls_back_to_the_embedded_preview() {
    let r = import("DSC_0001.NEF", &nef_with_preview()).unwrap();
    assert_eq!((r.document.size.width, r.document.size.height), (32, 20));
    assert!(r.warnings.first().is_some_and(|w| w.contains("Nikon compressed NEF") && w.contains("embedded")), "{:?}", r.warnings);
}

#[test]
fn unsupported_raw_without_preview_is_a_clear_error() {
    let mut cr3 = vec![0, 0, 0, 24];
    cr3.extend_from_slice(b"ftypcrx ");
    cr3.extend_from_slice(&[0; 12]);
    match import("IMG_0001.CR3", &cr3) {
        Err(e @ IoError::Raw(_)) => assert!(e.to_string().contains("CR3"), "{e}"),
        Err(e) => panic!("expected a raw error, got {e}"),
        Ok(_) => panic!("CR3 must not decode yet"),
    }
}

#[test]
fn cr3_opens_its_upright_camera_jpeg_with_explicit_preview_warning() {
    let img = Image::from_u8(32, 20, ChannelLayout::Rgb, vec![180; 32 * 20 * 3]).unwrap();
    let jpeg = talos_photoshop_codecs::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
    let raw = talos_photoshop_raw::testgen::cr3_preview(&jpeg, 6);
    let r = import("shot.cr3", &raw).unwrap();
    assert_eq!((r.document.size.width, r.document.size.height), (20, 32));
    assert_eq!(r.document.depth, SampleType::U8);
    assert!(r.warnings[0].contains("8-bit, not the raw sensor data"));
    assert!(r.warnings[0].contains("CR3"));
}

#[test]
fn truncated_raws_do_not_panic() {
    let b = nef_with_preview();
    for n in (0..b.len()).step_by(7) {
        let _ = import("x.nef", &b[..n]);
    }
}

/// Camera-space patches, each with a tonal ramp.
fn patches(w: usize, h: usize) -> Vec<[f32; 3]> {
    let mut seed = 99u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1u32 << 24) as f32
    };
    let colours: Vec<[f32; 3]> = (0..96).map(|_| [0.12 + 0.5 * rnd(), 0.12 + 0.5 * rnd(), 0.12 + 0.5 * rnd()]).collect();
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let ramp = 0.15 + 0.85 * ((x * 12) % w) as f32 / w as f32;
            colours[(y * 8 / h) * 12 + x * 12 / w].map(|v| v * ramp)
        })
        .collect()
}

/// A "camera JPEG" of `cam`: more saturated than sRGB primaries, with a brightening curve.
fn camera_rendering(cam: &[[f32; 3]], w: usize, h: usize) -> Vec<u8> {
    let k = [[1.3f32, -0.2, -0.1], [-0.15, 1.25, -0.1], [0.0, -0.25, 1.25]];
    let px: Vec<u8> = cam
        .iter()
        .flat_map(|c| {
            (0..3).map(move |i| {
                let v = (k[i][0] * c[0] + k[i][1] * c[1] + k[i][2] * c[2]).clamp(0.0, 1.0);
                let v = 1.6 * v / (1.0 + 0.6 * v);
                let e = if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                (e * 255.0).round() as u8
            })
        })
        .collect();
    jpeg(Image::from_u8(w as u32, h as u32, ChannelLayout::Rgb, px).unwrap())
}

fn jpeg(img: Image) -> Vec<u8> {
    talos_photoshop_codecs::encode(&img, Format::Jpeg, &EncodeOptions { jpeg_quality: 95, ..Default::default() }).unwrap()
}

/// An uncompressed NEF-like raw of `cam` with an optional JPEG preview in IFD0.
fn nef_uncompressed(cam: &[[f32; 3]], w: usize, h: usize, preview: Option<Vec<u8>>) -> Vec<u8> {
    nef_uncompressed_with_wb(cam, w, h, preview, None)
}

fn nef_uncompressed_with_wb(cam: &[[f32; 3]], w: usize, h: usize, preview: Option<Vec<u8>>, wb: Option<[u32; 2]>) -> Vec<u8> {
    let data = mosaic(cam, w, [0, 1, 1, 2], 0, 4095);
    let mut t = TiffBuilder::default();
    let strip = t.blob(data.iter().flat_map(|v| v.to_le_bytes()).collect());
    let raw = t.ifd(vec![
        (254, Val::Long(vec![0])),
        (256, Val::Long(vec![w as u32])),
        (257, Val::Long(vec![h as u32])),
        (258, Val::Short(vec![12])),
        (259, Val::Short(vec![1])),
        (262, Val::Short(vec![32803])),
        (273, Val::Blobs(vec![strip])),
        (277, Val::Short(vec![1])),
        (278, Val::Long(vec![h as u32])),
        (279, Val::Long(vec![(data.len() * 2) as u32])),
        (33421, Val::Short(vec![2, 2])),
        (33422, Val::Byte(vec![0, 1, 1, 2])),
    ]);
    let mut ifd0 = vec![(271, Val::Ascii("NIKON CORPORATION".into())), (330, Val::Ifds(vec![raw]))];
    if let Some([r, b]) = wb {
        let mut note = TiffBuilder::default();
        let note_ifd = note.ifd(vec![(0x000C, Val::Rational(vec![(r, 1024), (b, 1024), (1, 1), (1, 1)]))]);
        note.chain = vec![note_ifd];
        let mut maker = b"Nikon\0\x02\x10\0\0".to_vec();
        maker.extend(note.build());
        let exif = t.ifd(vec![(37500, Val::Undefined(maker))]);
        ifd0.push((34665, Val::Ifds(vec![exif])));
    }
    if let Some(j) = preview {
        let len = j.len() as u32;
        let b = t.blob(j);
        ifd0.extend([(513, Val::Blobs(vec![b])), (514, Val::Long(vec![len]))]);
    }
    let ifd0 = t.ifd(ifd0);
    t.chain = vec![ifd0];
    t.build()
}

fn fitted(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w.contains("fitted to the camera's embedded JPEG"))
}

fn fallback(warnings: &[String]) -> bool {
    warnings.iter().any(|w| w.contains("sRGB primaries"))
}

#[test]
fn uncalibrated_raw_takes_its_colour_from_the_camera_jpeg() {
    let (w, h) = (480, 320);
    let cam = patches(w, h);
    let r = import("DSC_0002.NEF", &nef_uncompressed(&cam, w, h, Some(camera_rendering(&cam, w, h)))).unwrap();
    assert!(fitted(&r.warnings) && !fallback(&r.warnings), "{:?}", r.warnings);
    assert_eq!((r.document.size.width, r.document.size.height), (480, 320));
    assert_eq!(r.document.depth, SampleType::U16);
}

#[test]
fn camera_raw_tuning_keeps_the_default_look_and_applies_user_gains_after_fitting() {
    use talos_photoshop_io::raw::{RawTuning, fit_preview_look, import_raw_tuned};
    use talos_photoshop_raw::{DevelopOptions, WhiteBalance, decode, develop_sensor};

    let (w, h) = (480, 320);
    let cam: Vec<_> = patches(w, h).into_iter().map(|c| c.map(|v| v * 0.6)).collect();
    let balanced: Vec<_> = cam.iter().map(|c| [c[0] * 2.0, c[1], c[2] * 1.5]).collect();
    let bytes = nef_uncompressed_with_wb(&cam, w, h, Some(camera_rendering(&balanced, w, h)), Some([2048, 1536]));
    let normal = import("camera.nef", &bytes).unwrap();
    assert!(fitted(&normal.warnings));
    let sensor = decode(&bytes, &Default::default()).unwrap();
    let look = fit_preview_look(&bytes, &sensor, &DevelopOptions::default()).unwrap();
    for tuning in [
        RawTuning::default(),
        RawTuning { exposure: 0.5, ..Default::default() },
        RawTuning { exposure: -0.5, temperature: 20.0, tint: -15.0, ..Default::default() },
    ] {
        let (got, applied) = import_raw_tuned("camera.nef", &bytes, &tuning).unwrap();
        assert!(applied && fitted(&got.warnings) && !fallback(&got.warnings), "{:?}", got.warnings);
        assert_eq!(got.document.depth, SampleType::U16);
        assert_eq!((got.document.size.width, got.document.size.height), (w as u32, h as u32));
        let gains = talos_photoshop_algo::camera_raw::white_balance_gains(tuning.temperature, tuning.tint).map(f64::from);
        let expected = develop_sensor(
            &sensor,
            &DevelopOptions {
                exposure: f64::from(tuning.exposure),
                white_balance: WhiteBalance::Multipliers([2.0 * gains[0], gains[1], 1.5 * gains[2]]),
                camera_look: Some(look.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let expected_bytes: Vec<_> = expected.rgb.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let actual = talos_photoshop_io::document_to_image(&got.document, &mut Vec::new()).unwrap();
        assert_eq!(actual.data(), expected_bytes, "tuning {tuning:?} must not refit away the user controls");
        if tuning == RawTuning::default() {
            let original = talos_photoshop_io::document_to_image(&normal.document, &mut Vec::new()).unwrap();
            assert_eq!(actual.data(), original.data());
        }
    }
}

#[test]
fn unusable_previews_keep_the_neutral_fallback() {
    let (w, h) = (480, 320);
    let cam = patches(w, h);
    let mut seed = 5u32;
    let noise: Vec<u8> = (0..w * h * 3)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        })
        .collect();
    let mut garbage = jpeg(Image::from_u8(64, 48, ChannelLayout::Rgb, vec![90; 64 * 48 * 3]).unwrap());
    let sos = garbage.windows(2).rposition(|p| p == [0xFF, 0xDA]).unwrap();
    garbage.truncate(sos + 8);
    garbage.extend(std::iter::repeat_n(0xAB, 200));
    let previews = [
        None,
        Some(jpeg(Image::from_u8(w as u32, h as u32, ChannelLayout::Rgb, noise).unwrap())),
        Some(jpeg(Image::from_u8(240, 240, ChannelLayout::Rgb, vec![128; 240 * 240 * 3]).unwrap())),
        Some(jpeg(Image::from_u8(w as u32, h as u32, ChannelLayout::Gray, vec![128; w * h]).unwrap())),
        Some(garbage),
    ];
    for (i, p) in previews.into_iter().enumerate() {
        let bytes = nef_uncompressed(&cam, w, h, p);
        let r = import("DSC_0003.NEF", &bytes).unwrap();
        assert!(fallback(&r.warnings) && !fitted(&r.warnings), "preview {i}: {:?}", r.warnings);
        let (tuned, wb) =
            talos_photoshop_io::raw::import_raw_tuned("DSC_0003.NEF", &bytes, &talos_photoshop_io::raw::RawTuning { exposure: 0.5, ..Default::default() })
                .unwrap();
        assert!(!wb && fallback(&tuned.warnings) && !fitted(&tuned.warnings), "preview {i}: {:?}", tuned.warnings);
        assert_eq!(tuned.document.depth, SampleType::U16);
    }
}

#[test]
fn truncated_raws_with_a_fittable_preview_do_not_panic() {
    let (w, h) = (96, 64);
    let cam = patches(w, h);
    let b = nef_uncompressed(&cam, w, h, Some(camera_rendering(&cam, w, h)));
    for n in (0..b.len()).step_by(211) {
        let _ = import("x.nef", &b[..n]);
        let _ = talos_photoshop_io::raw::import_raw_tuned("x.nef", &b[..n], &Default::default());
    }
}

/// The open-time Camera Raw re-develop keeps the colour rendering the default open used: a raw
/// without calibration gets the same look fitted to its JPEG, so neutral settings give the same
/// pixels, and the previews' tone curve is the look's.
#[test]
fn a_re_develop_keeps_the_fitted_look() {
    let (w, h) = (480, 320);
    let cam = patches(w, h);
    let nef = nef_uncompressed(&cam, w, h, Some(camera_rendering(&cam, w, h)));
    let opened = import("DSC_0003.NEF", &nef).unwrap();
    let (again, _) = talos_photoshop_io::raw::import_raw_tuned("DSC_0003.NEF", &nef, &Default::default()).unwrap();
    assert!(fitted(&again.warnings), "{:?}", again.warnings);
    let pixels = |d: &talos_photoshop_doc::Document| {
        let s = d.layers[0].surface().unwrap();
        let mut px = vec![[0.0f32; 4]; w * h];
        s.read_rgba_into(talos_photoshop_geom::Rect::new(0, 0, w as i32, h as i32), &mut px);
        px
    };
    assert_eq!(pixels(&opened.document), pixels(&again.document));
    let curve = talos_photoshop_io::raw::tone_curve(&nef);
    assert!(curve.len() > 2 && curve.windows(2).all(|k| k[1][0] > k[0][0] && k[1][1] >= k[0][1]), "{curve:?}");
    // The camera's brightening curve: mid-grey comes out lighter.
    let mid = curve.iter().find(|k| k[0] >= 0.18).unwrap();
    assert!(mid[1] > mid[0], "{mid:?}");
}

#[test]
fn raw_opens_with_xmp_sidecar_next_to_it() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(12345);
    let dir = std::env::temp_dir().join(format!("talos_photoshop_test_{unique}"));
    let _ = std::fs::create_dir_all(&dir);
    let dng_path = dir.join("photo_with_sidecar.dng");
    let xmp_path = dir.join("photo_with_sidecar.xmp");

    let (w, h) = (40, 24);
    let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
    spec.as_shot_neutral = Some([0.6, 1.0, 0.8]);
    let dng_bytes = spec.build();
    std::fs::write(&dng_path, &dng_bytes).unwrap();

    let xmp_content = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   crs:Version="16.0"
   crs:Temperature="6500"
   crs:Tint="+15"
   crs:Exposure2012="+1.25"
   crs:Highlights2012="-35"
   crs:Shadows2012="+25"
   crs:Clarity2012="+10" />
 </rdf:RDF>
</x:xmpmeta>"#;
    std::fs::write(&xmp_path, xmp_content).unwrap();

    let path_str = dng_path.to_str().unwrap();
    let r = import(path_str, &dng_bytes).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(r.warnings.iter().any(|w| w.contains("applied settings from sidecar XMP")), "{:?}", r.warnings);
    assert!(r.warnings.iter().any(|w| w.contains("exposure +1.25 EV")), "{:?}", r.warnings);
    assert_eq!((r.document.size.width, r.document.size.height), (40, 24));
}

#[test]
fn per_camera_raw_coverage_reported() {
    // DNG
    let (w, h) = (32, 16);
    let dng = DngSpec::cfa(w, h, vec![1000; w * h]).build();
    assert_eq!(talos_photoshop_raw::identify(&dng).map(|f| f.name()), Some("DNG"));

    // CR2
    let cr2 = Cr2Spec {
        width: 32,
        height: 16,
        data: vec![1000; 32 * 16],
        precision: 14,
        components: 2,
        slices: vec![16, 16],
        borders: None,
        wb_rggb: None,
        orientation: 1,
        model_id: None,
    }
    .build();
    assert_eq!(talos_photoshop_raw::identify(&cr2).map(|f| f.name()), Some("CR2"));

    // CR3 magic container (ISO-BMFF with ftypcrx )
    let mut cr3 = vec![0u8; 16];
    cr3[4..12].copy_from_slice(b"ftypcrx ");
    assert_eq!(talos_photoshop_raw::identify(&cr3).map(|f| f.name()), Some("CR3"));

    // RAF magic container
    let mut raf = vec![0u8; 32];
    raf[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
    assert_eq!(talos_photoshop_raw::identify(&raf).map(|f| f.name()), Some("RAF"));

    // RW2 magic container
    let mut rw2 = vec![0u8; 16];
    rw2[..4].copy_from_slice(&[0x49, 0x49, 0x55, 0x00]);
    assert_eq!(talos_photoshop_raw::identify(&rw2).map(|f| f.name()), Some("RW2"));
}

#[test]
fn cr3_recovers_a_smaller_upright_preview_if_the_largest_jpeg_is_broken() {
    let good = jpeg(Image::from_u8(32, 20, ChannelLayout::Rgb, vec![160; 32 * 20 * 3]).unwrap());
    let mut raw = talos_photoshop_raw::testgen::cr3_preview(&good, 6);
    // A PRVW with a readable 160x80 SOF marker but no scan.
    let broken = [0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0, 80, 0, 160, 3];
    raw.extend_from_slice(&((24 + broken.len()) as u32).to_be_bytes());
    raw.extend_from_slice(b"PRVW");
    raw.extend_from_slice(&[0; 12]);
    raw.extend_from_slice(&(broken.len() as u32).to_be_bytes());
    raw.extend_from_slice(&broken);
    assert_eq!(talos_photoshop_raw::embedded_previews(&raw).len(), 2);
    let r = import("backup.cr3", &raw).unwrap();
    assert_eq!((r.document.size.width, r.document.size.height), (20, 32));
    assert!(r.warnings[0].contains("larger preview"));
    assert!(r.warnings[0].contains("not the raw sensor data"));
}
