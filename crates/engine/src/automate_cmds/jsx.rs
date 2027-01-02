//! A small, literal-only JSX reader. No interpreter, includes, variables, file access or callbacks.
//! Validate the whole script before handing its actions to the transactional UXP bridge.
use super::{Result, Session, Value, bad, json};

const CMD: &str = "file.scripts.browse";
const MAX_BYTES: usize = 256 * 1024;

fn number(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'-') {
        return None;
    }
    // Avoid interpreting legacy octal literals as decimal.
    if t.trim_start_matches('-').strip_prefix('0').is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit())) {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn action(statement: &str) -> Option<Value> {
    let expr = statement.strip_prefix("app.").unwrap_or(statement).strip_prefix("activeDocument.activeLayer.")?;
    if let Some((key, value)) = expr.split_once('=') {
        let key = key.trim_end();
        let value = value.trim();
        let literal = match key {
            "opacity" | "fillOpacity" => json!(number(value)?),
            "visible" => json!(value.parse::<bool>().ok()?),
            "name" => json!(serde_json::from_str::<String>(value).ok()?),
            _ => return None,
        };
        return Some(json!({"_obj":"set","to":{(key):literal}}));
    }
    let (method, args) = expr.strip_suffix(')')?.split_once('(')?;
    let (op, params): (&str, &[&str]) = match method.trim_end() {
        "duplicate" => ("duplicate", &[]),
        "invert" => ("invert", &[]),
        "applyBlur" => ("blur", &[]),
        "applyBlurMore" => ("blurMore", &[]),
        "applySharpen" => ("sharpen", &[]),
        "applySharpenMore" => ("sharpenMore", &[]),
        "applySharpenEdges" => ("sharpenEdges", &[]),
        "applyDespeckle" => ("despeckle", &[]),
        "applyGaussianBlur" => ("gaussianBlur", &["radius"]),
        "applyHighPass" => ("highPass", &["radius"]),
        "applyMedianNoise" => ("median", &["radius"]),
        "applyMotionBlur" => ("motionBlur", &["angle", "distance"]),
        "applyDustAndScratches" => ("dustAndScratches", &["radius", "threshold"]),
        "applyUnSharpMask" => ("unsharpMask", &["amount", "radius", "threshold"]),
        _ => return None,
    };
    let mut result = json!({"_obj":op});
    if params.is_empty() {
        return args.trim().is_empty().then_some(result);
    }
    let mut parts = args.split(',');
    for k in params {
        result[*k] = json!(number(parts.next()?)?);
    }
    parts.next().is_none().then_some(result)
}

pub(super) fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let owned;
    let text = if let Some(path) = p.get("path").and_then(Value::as_str) {
        #[cfg(not(target_arch = "wasm32"))]
        if std::fs::metadata(path).is_ok_and(|m| !m.is_file() || m.len() > MAX_BYTES as u64) {
            return Err(bad(CMD, "Expected a JSX file up to 256 KiB"));
        }
        owned = super::read_file(path)?;
        std::str::from_utf8(&owned).map_err(|_| bad(CMD, "Expected a UTF-8 JSX file"))?
    } else {
        p.get("script").and_then(Value::as_str).ok_or_else(|| bad(CMD, "Missing JSX source"))?
    };
    if text.len() > MAX_BYTES || text.contains("@JSXBIN@") || text.contains('\0') {
        return Err(bad(CMD, "Only plain JSX up to 256 KiB is supported. JSXBIN is unavailable."));
    }
    let mut actions = Vec::new();
    for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.starts_with("//") || (actions.is_empty() && matches!(line, "#target photoshop" | "#target \"photoshop\"")) {
            continue;
        }
        for statement in line.split(';').map(str::trim).filter(|v| !v.is_empty()) {
            if actions.len() >= 32 {
                return Err(bad(CMD, "Maximum 32 JSX commands"));
            }
            actions.push(action(statement).ok_or_else(|| {
                bad(CMD, format!("Unsupported JSX on line {}. Use literal activeDocument.activeLayer operations or a PhotoCraft JSON script.", n + 1))
            })?);
        }
    }
    if actions.is_empty() {
        return Err(bad(CMD, "Empty JSX script"));
    }
    let steps = actions.len();
    let result = s.execute("uxp.invoke", json!({"document":crate::uxp_cmds::document(s),"actions":actions}))?;
    Ok(json!({"ok":true,"steps":steps,"results":result["results"]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsx_layer_edits_are_one_undo_and_never_partial() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width":20,"height":12,"depth":depth})).unwrap();
            s.execute("layer.new.layer", json!({})).unwrap();
            let before = crate::uxp_cmds::document(&s);
            let layer = "app.activeDocument.activeLayer";
            let p = |script: &str| json!({"name":"demo.JSX","script":script});
            let text = format!(
                "\u{feff}#target photoshop\r\n// test\n{layer}.duplicate();{layer}.name = \"Lớp mới\";\n{layer}.applyGaussianBlur(2);\n{layer}.opacity=55;\n{layer}.visible=false;"
            );
            let result = s.execute(CMD, p(&text)).unwrap();
            assert_eq!(result["steps"], 5);
            let after = crate::uxp_cmds::document(&s);
            assert_eq!(after["activeLayers"][0]["name"], "Lớp mới");
            assert_eq!(after["activeLayers"][0]["visible"], false);
            assert_eq!(after["activeLayers"][0]["opacity"], 55.);
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(crate::uxp_cmds::document(&s)["activeLayers"], before["activeLayers"]);
            let baseline = crate::uxp_cmds::document(&s);
            for suffix in [
                "alert(1)",
                "File('x')",
                "@JSXBIN@",
                "#include x",
                "activeDocument.activeLayer.opacity=120",
                "activeDocument.activeLayer.applyGaussianBlur(-1)",
                "activeDocument.activeLayer.applyHighPass(1,2)",
            ] {
                assert!(s.execute(CMD, p(&format!("{layer}.duplicate();{suffix}"))).is_err());
                assert_eq!(crate::uxp_cmds::document(&s), baseline);
            }
            assert!(s.execute(CMD, p(&format!("{layer}.invert();").repeat(33))).is_err());
            assert!(s.execute(CMD, p(&" ".repeat(MAX_BYTES + 1))).is_err());
        }
    }

    #[test]
    fn browse_utf8_file_rejects_binary_suffix() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width":8,"height":8})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for ext in ["jsx", "jsxbin"] {
            let path = dir.path().join(format!("edit.{ext}"));
            std::fs::write(&path, "activeDocument.activeLayer.opacity = 50;").unwrap();
            assert_eq!(s.execute(CMD, json!({"path":path})).is_ok(), ext == "jsx");
        }
    }
}
