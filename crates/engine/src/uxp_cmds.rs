//! UXP panel discovery and the allow-listed actionJSON bridge. No generic command forwarding.
use crate::{
    EngineError, Result, Session,
    commands::{CommandSpec, always},
};
use serde_json::{Value, json};
use talos_photoshop_plugins::uxp::Panel;

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::Other(format!("UXP: {}", msg.into()))
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"catalog":s.uxp,"disabled":s.prefs().plug_ins.disabled_uxp}))
}

#[cfg(not(target_arch = "wasm32"))]
fn scan(s: &mut Session, p: &Value) -> Result<Value> {
    use std::path::PathBuf;
    let mut roots = Vec::new();
    if let Some(path) = p.get("path") {
        let path = path.as_str().filter(|v| !v.trim().is_empty() && v.len() <= 4096).ok_or_else(|| bad("expected a folder path"))?;
        roots.push(PathBuf::from(path));
    } else {
        let exe = std::env::current_exe().map_err(|e| bad(e.to_string()))?;
        let dir = exe.parent().ok_or_else(|| bad("application folder unavailable"))?.join("Plug-ins");
        if dir.exists() {
            roots.push(dir)
        }
        let prefs = &s.prefs().plug_ins;
        if !prefs.uxp_folder.trim().is_empty() {
            roots.push(PathBuf::from(prefs.uxp_folder.trim()));
        }
    }
    let revision = s.uxp.revision.wrapping_add(1);
    s.uxp = talos_photoshop_plugins::uxp::scan(roots);
    s.uxp.revision = revision;
    list(s, p)
}

#[cfg(target_arch = "wasm32")]
fn scan(_: &mut Session, _: &Value) -> Result<Value> {
    Err(bad("UXP folders require the desktop app"))
}

fn find<'a>(s: &'a Session, p: &Value) -> Result<&'a Panel> {
    let key = p.get("id").and_then(Value::as_str).ok_or_else(|| bad("missing id"))?;
    s.uxp.panels.iter().find(|v| v.id == key || v.key() == key).ok_or_else(|| bad("unknown panel"))
}

fn toggle(s: &mut Session, p: &Value, enable: bool) -> Result<Value> {
    let id = find(s, p)?.id.clone();
    if !enable && s.prefs().plug_ins.disabled_uxp.len() >= 1024 {
        return Err(bad("disabled list is full"));
    }
    s.edit_prefs(|prefs| {
        prefs.plug_ins.disabled_uxp.retain(|k| k != &id);
        if !enable {
            prefs.plug_ins.disabled_uxp.push(id.clone())
        }
    });
    s.uxp.revision = s.uxp.revision.wrapping_add(1);
    Ok(json!({"id":id,"enabled":enable}))
}

/// Only the fields exposed to the interpreter, never file paths or image bytes.
pub fn document(s: &Session) -> Value {
    let Some(st) = s.active() else { return Value::Null };
    let d = &st.doc;
    let layer = st
        .active_layer
        .and_then(|id| d.layer(id))
        .map(|l| json!({"id":l.id.0,"name":l.name.chars().take(256).collect::<String>(),"opacity":l.opacity*100.0,"visible":l.visible}));
    json!({"id":d.id.0,"revision":st.revision,"width":d.size.width,"height":d.size.height,"activeLayers":layer.into_iter().collect::<Vec<_>>()})
}

fn number(d: &Value, k: &str, unit: &str, low: f64, high: f64) -> Result<f64> {
    let v = d.get(k).ok_or_else(|| bad(format!("missing {k}")))?;
    if v.is_object() && v.get("_unit").and_then(Value::as_str) != Some(unit) {
        return Err(bad(format!("expected {unit} for {k}")));
    }
    v.get("_value").unwrap_or(v).as_f64().filter(|n| (low..=high).contains(n)).ok_or_else(|| bad(format!("invalid {k}")))
}

fn map_action(s: &Session, d: &Value) -> Result<(&'static str, Value)> {
    let obj = d.get("_obj").and_then(Value::as_str).ok_or_else(|| bad("missing _obj"))?;
    let state = s.active().ok_or(EngineError::NoDocument)?;
    let target = d.get("_target").or_else(|| d.get("null"));
    if let Some(t) = target {
        let refs = t.as_array().filter(|v| !v.is_empty() && v.len() <= 2).ok_or_else(|| bad("invalid target"))?;
        for (n, r) in refs.iter().enumerate() {
            let expected = if n == 0 { "layer" } else { "document" };
            let id = if n == 0 { state.active_layer.map(|l| l.0) } else { Some(state.doc.id.0) };
            if r.get("_ref").and_then(Value::as_str) != Some(expected)
                || !r.as_object().is_some_and(|m| m.keys().all(|k| matches!(k.as_str(), "_ref" | "_enum" | "_value" | "_id")))
                || r.get("_id").is_some_and(|v| v.as_u64() != id || id.is_none())
                || r.get("_value").is_some_and(|v| v != "targetEnum")
                || r.get("_enum").is_some_and(|v| v != "ordinal")
            {
                return Err(bad("only the active layer is supported"));
            }
        }
    }
    let allowed: &[&str] = match obj {
        "duplicate" => &["name"],
        "make" => &["using"],
        "set" => &["to"],
        "gaussianBlur" | "highPass" | "median" | "boxblur" | "boxBlur" => &["radius"],
        "dustAndScratches" | "surfaceBlur" => &["radius", "threshold"],
        "motionBlur" => &["angle", "distance"],
        "unsharpMask" => &["amount", "radius", "threshold"],
        "mosaic" => &["cellSize"],
        "addNoise" => &["noise", "distribution", "monochromatic"],
        _ => &[],
    };
    if let Some(key) =
        d.as_object().and_then(|m| m.keys().find(|k| !matches!(k.as_str(), "_obj" | "_target" | "_options" | "null") && !allowed.contains(&k.as_str())))
    {
        return Err(bad(format!("unsupported {obj}.{key}")));
    }
    let name = |v: &Value| -> Result<Value> {
        let mut p = json!({});
        if let Some(n) = v.get("name") {
            p["name"] = json!(n.as_str().filter(|v| !v.is_empty() && v.len() <= 512).ok_or_else(|| bad("invalid layer name"))?);
        }
        Ok(p)
    };
    Ok(match obj {
        "duplicate" => ("layer.duplicate", name(d)?),
        "make" if target.is_some() => {
            let v = d.get("using").cloned().unwrap_or(json!({}));
            if !v.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "_obj" | "name"))) || v.get("_obj").is_some_and(|v| v != "layer") {
                return Err(bad("unsupported make descriptor"));
            }
            ("layer.new.layer", name(&v)?)
        }
        "show" | "hide" => ("layer.setProps", json!({"visible":obj=="show"})),
        "set" => {
            let to = d.get("to").ok_or_else(|| bad("missing to"))?;
            if !to.as_object().is_some_and(|m| m.keys().all(|k| matches!(k.as_str(), "_obj" | "name" | "opacity" | "visible" | "fillOpacity" | "mode")))
                || to.get("_obj").is_some_and(|v| v != "layer")
            {
                return Err(bad("unsupported layer properties"));
            }
            let mut p = name(to)?;
            if to.get("opacity").is_some() {
                p["opacity"] = json!(number(to, "opacity", "percentUnit", 0., 100.)? / 100.)
            }
            if to.get("fillOpacity").is_some() {
                p["fill"] = json!(number(to, "fillOpacity", "percentUnit", 0., 100.)? / 100.);
            }
            if let Some(mode) = to.get("mode") {
                if mode.get("_enum").is_none_or(|k| k != "blendMode") {
                    return Err(bad("invalid blend mode type"));
                }
                let mapped = match mode.get("_value").and_then(Value::as_str) {
                    Some("normal") => "Normal",
                    Some("multiply") => "Multiply",
                    Some("screen") => "Screen",
                    Some("overlay") => "Overlay",
                    Some("softLight") => "SoftLight",
                    Some("hardLight") => "HardLight",
                    Some("linearLight") => "LinearLight",
                    Some("darken") => "Darken",
                    Some("lighten") => "Lighten",
                    Some("difference") => "Difference",
                    Some("luminosity") => "Luminosity",
                    Some("color") => "Color",
                    _ => return Err(bad("unsupported blend mode")),
                };
                p["blend"] = json!(mapped);
            }
            if let Some(v) = to.get("visible") {
                p["visible"] = json!(v.as_bool().ok_or_else(|| bad("invalid visibility"))?)
            }
            if p == json!({}) {
                return Err(bad("no layer properties"));
            }
            ("layer.setProps", p)
        }
        "invert" => ("image.adjustments.invert", json!({})),
        "gaussianBlur" => ("filter.blur.gaussianBlur", json!({"radius":number(d,"radius","pixelsUnit",0.1,250.)?})),
        "blur" => ("filter.blur.blur", json!({})),
        "blurMore" => ("filter.blur.blurMore", json!({})),
        "sharpen" => ("filter.sharpen.sharpen", json!({})),
        "sharpenMore" => ("filter.sharpen.sharpenMore", json!({})),
        "sharpenEdges" => ("filter.sharpen.sharpenEdges", json!({})),
        "despeckle" => ("filter.noise.despeckle", json!({})),
        "facet" => ("filter.pixelate.facet", json!({})),
        "fragment" => ("filter.pixelate.fragment", json!({})),
        "highPass" => ("filter.other.highPass", json!({"radius":number(d,"radius","pixelsUnit",0.1,1000.)?})),
        "median" => ("filter.noise.median", json!({"radius":number(d,"radius","pixelsUnit",1.,500.)?})),
        "boxblur" | "boxBlur" => ("filter.blur.boxBlur", json!({"radius":number(d,"radius","pixelsUnit",1.,2000.)?})),
        "mosaic" => ("filter.pixelate.mosaic", json!({"cellSize":number(d,"cellSize","pixelsUnit",2.,200.)?})),
        "surfaceBlur" => {
            ("filter.blur.surfaceBlur", json!({"radius":number(d,"radius","pixelsUnit",1.,100.)?,"threshold":number(d,"threshold","noneUnit",2.,255.)?}))
        }
        "dustAndScratches" => {
            ("filter.noise.dustAndScratches", json!({"radius":number(d,"radius","pixelsUnit",1.,500.)?,"threshold":number(d,"threshold","noneUnit",0.,255.)?}))
        }
        "motionBlur" => {
            ("filter.blur.motionBlur", json!({"angle":number(d,"angle","angleUnit",-360.,360.)?,"distance":number(d,"distance","pixelsUnit",1.,2000.)?}))
        }
        "unsharpMask" => (
            "filter.sharpen.unsharpMask",
            json!({"amount":number(d,"amount","percentUnit",1.,500.)?,"radius":number(d,"radius","pixelsUnit",0.1,1000.)?,"threshold":number(d,"threshold","noneUnit",0.,255.)?}),
        ),
        "addNoise" => {
            let distribution = match d.get("distribution").and_then(|v| v.get("_value")).and_then(Value::as_str) {
                Some("gaussianDistribution" | "gaussian") => "gaussian",
                Some("uniformDistribution" | "uniform") => "uniform",
                None if d.get("distribution").is_none() => "uniform",
                _ => return Err(bad("invalid noise distribution")),
            };
            let mono = match d.get("monochromatic") {
                Some(v) => v.as_bool().ok_or_else(|| bad("invalid monochromatic"))?,
                None => false,
            };
            ("filter.noise.addNoise", json!({"amount":number(d,"noise","percentUnit",0.1,400.)?,"distribution":distribution,"monochromatic":mono}))
        }
        _ => return Err(bad(format!("unsupported action: {}", obj.chars().take(100).collect::<String>()))),
    })
}

fn invoke(s: &mut Session, p: &Value) -> Result<Value> {
    let actions = p.get("actions").and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= 32).ok_or_else(|| bad("expected 1–32 actions"))?;
    let before = s.active().ok_or(EngineError::NoDocument)?;
    if p.get("document") != Some(&document(s)) {
        return Err(bad("document or active layer changed"));
    }
    if before.selected_layers.len() > 1 {
        return Err(bad("select a single layer"));
    }
    // Work on a COW snapshot. A bad later descriptor never leaves an earlier edit behind.
    let mut tmp = Session::new();
    tmp.add_document((*before.doc).clone(), None);
    let st = tmp.active_mut().ok_or(EngineError::NoDocument)?;
    st.active_layer = before.active_layer;
    st.selected_layers.clone_from(&before.selected_layers);
    st.channel_view.clone_from(&before.channel_view);
    tmp.authorize = s.authorize;
    let mut results = vec![];
    for action in actions {
        let (id, params) = map_action(&tmp, action)?;
        results.push(tmp.execute(id, params)?);
    }
    let after = tmp.active().ok_or(EngineError::NoDocument)?;
    s.edit("UXP", |d, layer| {
        *d = (*after.doc).clone();
        *layer = after.active_layer;
        Ok(())
    })?;
    Ok(json!({"results":results}))
}

pub fn specs() -> Vec<CommandSpec> {
    let spec = |id, label, params, run| CommandSpec { id, label, params, menu: &[], shortcut: None, enabled: always, run, journal: false };
    vec![
        CommandSpec { menu: if cfg!(windows) { &["Plugins"] } else { &[] }, ..spec("uxp.scan", "Rescan Plug-ins", r#"{"path":text?}"#, scan) },
        spec("uxp.list", "List UXP panels", "{}", list),
        spec("uxp.diagnostics", "UXP Diagnostics", "{}", list),
        spec("uxp.inspect", "Inspect UXP panel", r#"{"id":text}"#, |s, p| Ok(json!(find(s, p)?))),
        spec("uxp.enable", "Enable UXP plug-in", r#"{"id":text}"#, |s, p| toggle(s, p, true)),
        spec("uxp.disable", "Disable UXP plug-in", r#"{"id":text}"#, |s, p| toggle(s, p, false)),
        CommandSpec {
            journal: true,
            enabled: |s| s.active().map(|_| ()).ok_or_else(|| "no document".into()),
            ..spec("uxp.invoke", "Run UXP actions", r#"{"document":object,"actions":[object]}"#, invoke)
        },
    ]
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    #[test]
    fn scan_toggle_rescan_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a chức năng", "b", "c"] {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            if name == "c" {
                continue;
            }
            std::fs::write(path.join("manifest.json"),json!({"id":"test","host":{"app":"PS"},"manifestVersion":4,"name":"Panel","version":"1","main":"index.html","entrypoints":[{"type":"panel","id":"panel"}]}).to_string()).unwrap();
            std::fs::write(path.join("index.html"), r#"<script src="missing.js"></script>"#).unwrap();
        }
        let mut s = Session::new();
        for _ in 0..2 {
            s.execute("uxp.scan", json!({"path":dir.path()})).unwrap();
            assert_eq!(s.uxp.panels.len(), 1);
            assert_eq!(s.uxp.errors.len(), 2);
            assert_eq!(s.uxp.panels[0].warnings.len(), 1);
            s.execute("uxp.disable", json!({"id":"test"})).unwrap();
        }
        assert_eq!(s.prefs().plug_ins.disabled_uxp, ["test"]);
        s.execute("uxp.enable", json!({"id":"test"})).unwrap();
        assert!(s.prefs().plug_ins.disabled_uxp.is_empty());
        for cmd in ["uxp.enable", "uxp.disable", "uxp.inspect", "uxp.invoke"] {
            assert!(s.execute(cmd, json!({})).is_err())
        }
        assert!(s.execute("uxp.scan", json!({"path":false})).is_err());
    }
    #[test]
    fn blur_matches_native_and_rejects_stale_clicks() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width":16,"height":12,"depth":depth})).unwrap();
            s.execute("layer.new.layer", json!({})).unwrap();
            s.edit("pattern", |doc, active| {
                let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
                surf.fill_rect(talos_photoshop_geom::Rect::new(0, 0, 8, 12), &[0.2, 0.6, 0.8, 1.]);
                Ok(())
            })
            .unwrap();
            let snapshot = document(&s);
            let batch = json!({"document":snapshot,"actions":[{"_obj":"duplicate"},{"_obj":"gaussianBlur","radius":{"_unit":"pixelsUnit","_value":2}}]});
            s.execute("uxp.invoke", batch.clone()).unwrap();
            let result = s.active().unwrap().clone();
            assert!(s.execute("uxp.invoke", batch).is_err());
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(document(&s)["activeLayers"], snapshot["activeLayers"]);
            s.execute("layer.duplicate", json!({})).unwrap();
            s.execute("filter.blur.gaussianBlur", json!({"radius":2})).unwrap();
            let expected = s.active().unwrap();
            let surface = |st: &crate::DocState, x, y| st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y);
            for y in 0..12 {
                for x in 0..16 {
                    assert_eq!(surface(&result, x, y), surface(expected, x, y));
                }
            }
        }
    }

    #[test]
    fn retouch_batch_and_blend_modes() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width":12,"height":10,"depth":depth})).unwrap();
            s.execute("layer.new.layer", json!({})).unwrap();
            for descriptor in [
                json!({"_obj":"highPass","radius":2}),
                json!({"_obj":"boxBlur","radius":2}),
                json!({"_obj":"median","radius":2}),
                json!({"_obj":"mosaic","cellSize":4}),
                json!({"_obj":"motionBlur","angle":10,"distance":3}),
                json!({"_obj":"dustAndScratches","threshold":8,"radius":2}),
                json!({"_obj":"surfaceBlur","radius":2,"threshold":3}),
                json!({"_obj":"unsharpMask","amount":{"_unit":"percentUnit","_value":135},"threshold":2,"radius":1.5}),
                json!({"_obj":"blur"}),
                json!({"_obj":"blurMore"}),
                json!({"_obj":"sharpen"}),
                json!({"_obj":"sharpenMore"}),
                json!({"_obj":"sharpenEdges"}),
                json!({"_obj":"despeckle"}),
                json!({"_obj":"facet"}),
                json!({"_obj":"fragment"}),
            ] {
                let doc = document(&s);
                let result = s.execute("uxp.invoke", json!({"document":doc,"actions":[descriptor]}));
                assert!(result.is_ok(), "{descriptor}: {result:?}");
            }
            let snapshot = document(&s);
            s.execute(
                "uxp.invoke",
                json!({"document":snapshot,"actions":[{"_obj":"set","to":{"mode":{"_enum":"blendMode","_value":"softLight"},"fillOpacity":60}}]}),
            )
            .unwrap();
            let st = s.active().unwrap();
            let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
            assert_eq!(format!("{:?}", l.blend), "SoftLight");
            assert!((l.fill_opacity - 0.6).abs() < 0.001);
            let doc = document(&s);
            for x in [
                json!({"_obj":"median","radius":{"_unit":"percentUnit","_value":5}}),
                json!({"_obj":"sharpen","unknown":true}),
                json!({"_obj":"set","to":{"mode":{"_enum":"blendMode","_value":"wat"}}}),
            ] {
                assert!(s.execute("uxp.invoke", json!({"document":doc,"actions":[x]})).is_err());
                assert_eq!(document(&s), doc);
            }
        }
    }
    #[test]
    fn rollback_invalid_actions_and_undo() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width":16,"height":16})).unwrap();
        let before = document(&s);
        for bad in [json!({"_obj":"save"}), json!({"_obj":"hide","_target":[{"_ref":"layer","_name":"unrelated"}]}), json!({"_obj":"gaussianBlur","radius":-5})]
        {
            assert!(s.execute("uxp.invoke", json!({"document":before,"actions":[{"_obj":"duplicate"},bad]})).is_err());
            assert_eq!(document(&s), before);
        }
        s.execute("uxp.invoke", json!({"document":before,"actions":[{"_obj":"duplicate"},{"_obj":"set","to":{"name":"Test"}}]})).unwrap();
        assert_eq!(document(&s)["activeLayers"][0]["name"], "Test");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(document(&s)["activeLayers"], before["activeLayers"]);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(document(&s)["activeLayers"][0]["name"], "Test");
    }
}
