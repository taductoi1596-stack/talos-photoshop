//! Render tree exported alongside the live control index. Never send hidden subtrees,
//! script bodies, event sources, or the values of locked fields.
use super::*;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Scene {
    nodes: Vec<Node>,
    positions: HashMap<usize, usize>,
    pub css: String,
}

struct Node {
    parent: Option<usize>,
    control: Option<usize>,
    object: JsObject,
    tag: String,
    style: String,
    asset: String,
    can_have_text: bool,
}

impl Scene {
    pub fn sheet(&mut self, css: &str, path: &str) {
        // Resolve only local image URLs. The host checks each path again on open.
        let dir = path.rsplit_once('/').map_or("", |(p, _)| p);
        let mut rest = css;
        while let Some((before, tail)) = rest.split_once("url(") {
            let Some((name, after)) = tail.split_once(')') else { break };
            self.css.push_str(before);
            if let Some(p) = asset_path(dir, name.trim().trim_matches(['\'', '"'])) {
                self.css.push_str("url(");
                self.css.push_str(&p);
                self.css.push(')');
            } else {
                self.css.push_str("none");
            }
            rest = after;
            if self.css.len() > 256 * 1024 {
                return;
            }
        }
        self.css.push_str(rest);
        self.css.push('\n');
    }
    pub fn add(&mut self, idx: usize, parent: Option<usize>, tag: &tl::HTMLTag<'_>, parser: &tl::Parser<'_>, object: JsObject, control: Option<usize>) {
        let name = tag.name().as_utf8_str().to_ascii_lowercase();
        let parent = parent.and_then(|n| self.positions.get(&n).copied());
        let attr = |k: &str| tag.attributes().get(k).flatten().map(|s| s.as_utf8_str().chars().take(1024).collect::<String>()).unwrap_or_default();
        let mut style = String::new();
        for k in ["width", "height"] {
            let v = attr(k);
            if v.len() <= 12 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'%')) {
                style.push_str(&format!("{k}:{v};"));
            }
        }
        style.push_str(&attr("style"));
        let mut asset = String::new();
        if name == "svg" {
            let (start, end) = tag.boundaries(parser);
            if end.saturating_sub(start) < 32 * 1024 {
                let body = tag.inner_html(parser);
                let view = attr("viewBox");
                let view = if view.is_empty() { attr("viewbox") } else { view };
                if !view.contains(['"', '<', '>']) && !body.contains("<svg") {
                    asset = format!(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{view}">{body}</svg>"#,
                        attr("width"),
                        attr("height")
                    );
                }
            }
        }
        let can_have_text = control.is_none()
            && matches!(name.as_str(), "p" | "span" | "h4" | "h5" | "h6" | "strong" | "small" | "a" | "b" | "div")
            && tag.children().top().iter().take(128).all(|c| c.get(parser).is_some_and(|n| n.as_tag().is_none()));
        self.positions.insert(idx, self.nodes.len());
        self.nodes.push(Node { parent, control, object, tag: name, style, asset, can_have_text });
    }

    pub fn snapshot(&self, controls: &Value, cx: &mut Context) -> JsResult<Value> {
        let live = controls.as_array().into_iter().flatten().filter_map(|c| c["index"].as_u64()).collect::<std::collections::HashSet<_>>();
        let mut visible = Vec::<bool>::with_capacity(self.nodes.len());
        let mut keep = vec![false; self.nodes.len()];
        let mut texts = vec![String::new(); self.nodes.len()];
        let mut icons = HashMap::<usize, String>::new();
        let mut budget = 512 * 1024usize;
        let base = STATE.with_borrow(|s| s.base.clone());
        for (i, n) in self.nodes.iter().enumerate() {
            let show = n.parent.is_none_or(|p| visible.get(p) == Some(&true))
                && !matches!(n.tag.as_str(), "head" | "template" | "noscript")
                && !visibility::hidden(&n.object, cx)?;
            visible.push(show);
            if !show {
                continue;
            }
            let mut asset =
                if n.tag == "img" { asset_path(&base, &string(&n.object.get(js_string!("src"), cx)?)).unwrap_or_default() } else { n.asset.clone() };
            if asset.len() > budget {
                asset.clear()
            }
            budget = budget.saturating_sub(asset.len());
            let live_text = if n.can_have_text {
                let raw = string(&n.object.get(js_string!("textContent"), cx)?);
                markup::label(raw.trim()).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect::<String>()
            } else {
                String::new()
            };
            let control = n.control.is_some_and(|x| live.contains(&(x as u64)));
            if !control && live_text.is_empty() && asset.is_empty() {
                continue;
            }
            if let Some(slot) = texts.get_mut(i) {
                *slot = live_text;
            }
            let mut cur = n.parent;
            let mut owner = None;
            for _ in 0..128 {
                let Some(id) = cur else { break };
                let Some(anc) = self.nodes.get(id) else { break };
                if anc.control.is_some() {
                    owner = Some(id);
                    break;
                }
                cur = anc.parent;
            }
            if !asset.is_empty() {
                icons.entry(owner.unwrap_or(i)).or_insert(asset);
            }
            if owner.is_none() || control {
                let mut path = Some(i);
                for _ in 0..128 {
                    let Some(j) = path else { break };
                    let Some(k) = keep.get_mut(j) else { break };
                    if *k {
                        break;
                    }
                    *k = true;
                    path = self.nodes.get(j).and_then(|item| item.parent);
                }
            }
        }
        let mut ids = HashMap::new();
        let mut out = vec![];
        for (i, n) in self.nodes.iter().enumerate().filter(|(i, _)| keep.get(*i) == Some(&true)) {
            if out.len() >= 1536 {
                return Err(fail("Too many visible panel elements"));
            }
            let parent = n.parent.and_then(|p| ids.get(&p).copied());
            ids.insert(i, out.len());
            let read = |key: &str, cx: &mut Context| -> JsResult<String> { Ok(string(&n.object.get(js_string!(key), cx)?).chars().take(256).collect()) };
            let mut style = n.style.clone();
            if let Some(obj) = n.object.get(js_string!("style"), cx)?.as_object() {
                for (js, css) in [
                    ("backgroundColor", "background-color"),
                    ("background", "background"),
                    ("color", "color"),
                    ("display", "display"),
                    ("width", "width"),
                    ("height", "height"),
                    ("borderRadius", "border-radius"),
                    ("fontSize", "font-size"),
                    ("textAlign", "text-align"),
                ] {
                    let v = string(&obj.get(js_string!(js), cx)?);
                    if !v.is_empty() && v.len() < 128 && !v.contains([';', '{', '}']) {
                        style.push_str(&format!(";{css}:{v}"));
                    }
                }
            }
            let mut item = json!({"tag":n.tag,"parent":parent,"control":n.control,"id":read("id",cx)?,"class":read("className",cx)?,"style":style});
            if let Some(icon) = icons.remove(&i) {
                item["src"] = Value::String(icon)
            }
            if let Some(text) = texts.get(i).filter(|t| !t.is_empty()) {
                item["text"] = Value::String(text.clone())
            }
            let size = item.to_string().len();
            budget = budget.checked_sub(size).ok_or_else(|| fail("Panel layout exceeds safe size"))?;
            out.push(item);
        }
        Ok(json!({"nodes":out,"css":self.css.get(..self.css.len().min(256*1024)).unwrap_or_default()}))
    }
}
fn asset_path(dir: &str, src: &str) -> Option<String> {
    talos_photoshop_plugins::uxp::resolve_rel(dir, src)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visible_nodes_preserve_parents_icons_and_live_styles_without_field_values() {
        scoped(|| {
            let dir = std::env::temp_dir().join(format!("photocraft-panel-visual-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let html = r#"<html><head><style>.locked{display:none}</style></head><body>
                <div class="locked"><img src="internal.png"><button>Hidden</button></div>
                <div id="panel"><button id="action"><img src="./ok.png">Apply</button>
                <sp-textarea id="key" value="test-only"></sp-textarea></div></body></html>"#;
            std::fs::write(dir.join("index.html"), html).unwrap();
            let pkg = Package::open(&dir)?;
            let mut cx = Context::default();
            install(&mut cx).unwrap();
            let (buttons, scene) = mount(&mut cx, &pkg, "index.html", "demo")?;
            STATE.with_borrow_mut(|s| s.blocked = Some("secureStorage permission required".to_owned()));
            let visible = controls(&buttons, &mut cx).unwrap();
            assert_eq!(visible.as_array().unwrap().len(), 2);
            assert!(!visible.to_string().contains("test-only"));
            assert_eq!(visible[1]["disabled"], true);
            buttons[1]
                .node
                .get(js_string!("style"), &mut cx)
                .unwrap()
                .as_object()
                .unwrap()
                .set(js_string!("backgroundColor"), js_string!("blue"), true, &mut cx)
                .unwrap();
            let tree = scene.snapshot(&visible, &mut cx).unwrap();
            assert!(!tree.to_string().contains("test-only"));
            assert!(!tree.to_string().contains("internal.png"));
            let group = &tree["nodes"][2];
            let button = &tree["nodes"][3];
            assert_eq!(group["id"], "panel");
            assert_eq!(button["parent"], 2);
            assert_eq!(button["src"], "ok.png");
            assert_eq!(button["control"], 1);
            assert!(button["style"].as_str().unwrap().contains("background-color:blue"));
            drop(pkg);
            std::fs::remove_file(dir.join("index.html")).unwrap();
            std::fs::remove_dir(dir).unwrap();
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn assets_are_local_and_stylesheets_resolve_against_their_folder() {
        assert_eq!(asset_path("assets/css", "../img/pic.jpg?v=3").as_deref(), Some("assets/img/pic.jpg"));
        for bad in ["https://test/a", "//share", "../../a", "file:/a", "c:\\path"] {
            assert!(asset_path("css", bad).is_none())
        }
        let mut scene = Scene::default();
        scene.sheet("a{background:url('../pic.png')}", "css/file.css");
        assert!(scene.css.contains("url(pic.png)"));
    }
}
