//! Video layer frames and timeline round-trip through PSD export and import.

use talos_photoshop_color::{ColorMode, PixelFormat, SampleType};
use talos_photoshop_doc::{Document, Layer, Timeline, VideoData, VideoSource};
use talos_photoshop_geom::Rect;
use talos_photoshop_io::{document_to_psd, psd_to_document};
use talos_photoshop_psd::TaggedBlock;
use talos_photoshop_psd::descriptor::{Descriptor, UnicodeString, Value, VersionedDescriptor};
use talos_photoshop_raster::Surface;

#[test]
fn timeline_alone_roundtrips_through_psd() {
    let mut doc = Document::new("TimelineTest", talos_photoshop_geom::Size { width: 16, height: 16 }, ColorMode::Rgb, SampleType::U8);
    let mut t = Timeline::new(5, 25.0);
    t.current = 2;
    t.work_start = 1;
    t.work_end = 4;
    doc.timeline = Some(t);

    let psd = document_to_psd(&doc);
    let (imported, _) = psd_to_document(&psd);

    let back_t = imported.timeline.expect("timeline survived");
    assert_eq!(back_t.fps, 25.0);
    assert_eq!(back_t.duration, 5);
    assert_eq!(back_t.current, 2);
    assert_eq!(back_t.work_start, 1);
    assert_eq!(back_t.work_end, 4);
}

#[test]
fn video_layer_frames_roundtrip_through_psd() {
    let mut doc = Document::new("VideoDoc", talos_photoshop_geom::Size { width: 8, height: 8 }, ColorMode::Rgb, SampleType::U8);
    doc.timeline = Some(Timeline::new(3, 24.0));
    let fmt = doc.pixel_format();

    let mut l = Layer::raster("Video Layer 1", fmt);
    let mut frames = Vec::new();
    for f in 0..3 {
        let mut s = Surface::new(fmt);
        let r = (f as f32 + 1.0) / 4.0;
        let b = 1.0 - r;
        s.write_pixel(1, 1, &[r, 0.5, b, 1.0]);
        frames.push(s);
    }

    let mut vd = VideoData::new(frames, 24.0);
    vd.original_frames = Some(vd.frames.clone());
    vd.source = VideoSource::File { path: "/assets/clip.mp4".into() };
    vd.show_altered = true;
    l.video = Some(vd);
    doc.layers.push(l);

    let psd = document_to_psd(&doc);
    let (imported, _) = psd_to_document(&psd);

    let t = imported.timeline.expect("timeline survived");
    assert_eq!(t.fps, 24.0);
    assert_eq!(t.duration, 3);

    let l_back = imported.layers.last().expect("layer survived");
    let v_back = l_back.video.as_ref().expect("video data survived");
    assert_eq!(v_back.fps, 24.0);
    assert_eq!(v_back.frames.len(), 3);
    assert_eq!(v_back.source, VideoSource::File { path: "/assets/clip.mp4".into() });
    assert!(v_back.show_altered);

    let origs = v_back.original_frames.as_ref().expect("original frames survived");
    assert_eq!(origs.len(), 3);

    // Verify individual frame pixels survived
    for f in 0..3 {
        let r_exp = (f as f32 + 1.0) / 4.0;
        let mut px = [[0.0f32; 4]; 1];
        v_back.frames[f].read_rgba_into(Rect::from_xywh(1, 1, 1, 1), &mut px);
        assert!((px[0][0] - r_exp).abs() < 0.05, "frame {f} red mismatch: got {}", px[0][0]);
    }
}

#[test]
fn blank_video_layer_roundtrips_through_psd() {
    let mut doc = Document::new("BlankVid", talos_photoshop_geom::Size { width: 4, height: 4 }, ColorMode::Rgb, SampleType::U8);
    doc.timeline = Some(Timeline::new(2, 30.0));
    let fmt = doc.pixel_format();

    let mut l = Layer::raster("Blank Video", fmt);
    let frames = vec![Surface::new(fmt), Surface::new(fmt)];
    let vd = VideoData::new(frames, 30.0);
    l.video = Some(vd);
    doc.layers.push(l);

    let psd = document_to_psd(&doc);
    let (imported, _) = psd_to_document(&psd);

    let l_back = imported.layers.last().expect("layer survived");
    let v_back = l_back.video.as_ref().expect("video data survived");
    assert_eq!(v_back.frames.len(), 2);
    assert_eq!(v_back.source, VideoSource::Blank);
    assert!(v_back.original_frames.is_none());
}

#[test]
fn photoshop_authored_vmls_fallback() {
    // A vmls descriptor with no binary frame payload (as written by Photoshop)
    let mut desc = Descriptor::new("videoMedia");
    desc.name = UnicodeString(vec![0]);
    desc = desc
        .with("fps", Value::Double(12.0))
        .with("duration", Value::Integer(4))
        .with("showAltered", Value::Boolean(true))
        .with("source", Value::Text(UnicodeString::new_nul("")));

    let vd = VersionedDescriptor::new(desc);
    let mut data = vd.to_bytes();
    if data.len() % 2 == 1 {
        data.push(0);
    }
    let block = TaggedBlock::new(*b"vmls", data);

    let mut rec = talos_photoshop_psd::LayerRecord::default();
    rec.blocks.push(block);

    let base = Surface::new(PixelFormat::RGBA8);
    let t = Timeline::new(4, 12.0);

    let v = talos_photoshop_io::video_map::import_video_layer(&rec, &base, Some(&t)).expect("imported from Photoshop vmls");
    assert_eq!(v.frames.len(), 4);
    assert_eq!(v.fps, 12.0);
    assert_eq!(v.source, VideoSource::Blank);
}

#[test]
fn malformed_vmls_fails_gracefully_without_panic() {
    let base = Surface::new(PixelFormat::RGBA8);

    // 1. Empty data
    let rec = talos_photoshop_psd::LayerRecord {
        blocks: vec![TaggedBlock::new(*b"vmls", Vec::new())],
        ..Default::default()
    };
    assert!(talos_photoshop_io::video_map::import_video_layer(&rec, &base, None).is_none());

    // 2. Truncated descriptor
    let rec = talos_photoshop_psd::LayerRecord {
        blocks: vec![TaggedBlock::new(*b"vmls", vec![0, 0, 0, 16, 0, 0])],
        ..Default::default()
    };
    assert!(talos_photoshop_io::video_map::import_video_layer(&rec, &base, None).is_none());

    // 3. Corrupt payload header
    let mut bad_payload = vec![0; 40];
    bad_payload.extend_from_slice(b"VMLS");
    bad_payload.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 99]); // claim 99 frames but no bytes
    let rec = talos_photoshop_psd::LayerRecord {
        blocks: vec![TaggedBlock::new(*b"vmls", bad_payload)],
        ..Default::default()
    };
    // Must not panic!
    let _ = talos_photoshop_io::video_map::import_video_layer(&rec, &base, None);
}
