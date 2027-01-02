//! Compare each UXP operation to the corresponding PhotoCraft command on real pixels.
use serde_json::json;
use talos_photoshop_engine::{Session, uxp_cmds::document};
use talos_photoshop_geom::Rect;

fn fixture(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width":16,"height":12,"depth":depth})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("pattern", |doc, active| {
        let pixels = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        pixels.fill_rect(Rect::new(0, 0, 16, 12), &[0.13, 0.36, 0.55, 1.]);
        pixels.fill_rect(Rect::new(1, 2, 10, 7), &[0.24, 0.73, 0.92, 1.]);
        pixels.fill_rect(Rect::new(4, 3, 5, 4), &[1., 0., 1., 1.]);
        pixels.fill_rect(Rect::new(10, 8, 15, 11), &[0.93, 0.26, 0.35, 0.65]);
        Ok(())
    })
    .unwrap();
    s
}

#[test]
fn sixteen_retouch_filters_match_native_pixels_at_three_depths() {
    for depth in [8, 16, 32] {
        for (op, native, params) in [
            ("blur", "filter.blur.blur", json!({})),
            ("blurMore", "filter.blur.blurMore", json!({})),
            ("sharpen", "filter.sharpen.sharpen", json!({})),
            ("sharpenMore", "filter.sharpen.sharpenMore", json!({})),
            ("sharpenEdges", "filter.sharpen.sharpenEdges", json!({})),
            ("despeckle", "filter.noise.despeckle", json!({})),
            ("facet", "filter.pixelate.facet", json!({})),
            ("fragment", "filter.pixelate.fragment", json!({})),
            ("highPass", "filter.other.highPass", json!({"radius":2})),
            ("median", "filter.noise.median", json!({"radius":2})),
            ("boxBlur", "filter.blur.boxBlur", json!({"radius":2})),
            ("mosaic", "filter.pixelate.mosaic", json!({"cellSize":4})),
            ("surfaceBlur", "filter.blur.surfaceBlur", json!({"radius":2,"threshold":3})),
            ("dustAndScratches", "filter.noise.dustAndScratches", json!({"radius":2,"threshold":8})),
            ("motionBlur", "filter.blur.motionBlur", json!({"angle":10,"distance":3})),
            ("unsharpMask", "filter.sharpen.unsharpMask", json!({"amount":120,"radius":1.5,"threshold":2})),
        ] {
            let mut s = fixture(depth);
            let mut descriptor = params.clone();
            descriptor["_obj"] = json!(op);
            let before = document(&s);
            s.execute("uxp.invoke", json!({"document":before,"actions":[descriptor]})).unwrap();
            let result = s.active().unwrap().clone();
            s.execute("edit.undo", json!({})).unwrap();
            s.execute(native, params).unwrap();
            let expected = s.active().unwrap();
            let actual = result.doc.layer(result.active_layer.unwrap()).unwrap().surface().unwrap();
            let reference = expected.doc.layer(expected.active_layer.unwrap()).unwrap().surface().unwrap();
            for y in 0..12 {
                for x in 0..16 {
                    assert_eq!(actual.rgba(x, y), reference.rgba(x, y), "{depth} bit {op} at {x},{y}");
                }
            }
        }
    }
}

#[test]
fn all_supported_blend_modes_and_fill_are_applied() {
    for depth in [8, 16, 32] {
        let mut s = fixture(depth);
        for name in
            ["normal", "multiply", "screen", "overlay", "softLight", "hardLight", "linearLight", "darken", "lighten", "difference", "luminosity", "color"]
        {
            let descriptor = json!({"_obj":"set","to":{"mode":{"_enum":"blendMode","_value":name},"fillOpacity":{"_unit":"percentUnit","_value":64}}});
            s.execute("uxp.invoke", json!({"document":document(&s),"actions":[descriptor]})).unwrap();
            let state = s.active().unwrap();
            let layer = state.doc.layer(state.active_layer.unwrap()).unwrap();
            assert!(format!("{:?}", layer.blend).eq_ignore_ascii_case(name), "{depth} bit {name}");
            assert!((layer.fill_opacity - 0.64).abs() < 0.0001);
        }
    }
}
