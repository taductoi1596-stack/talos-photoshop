//! Windows UXP preview. One process and one interpreter per open panel.
//! The only document capability is a bounded list of actionJSON edits on a user click.
//! No JS filesystem, network, OS, native-module or arbitrary engine command bindings.
use boa_engine::{
    Context, JsError, JsNativeError, JsObject, JsResult, JsValue, NativeFunction, Source,
    builtins::promise::PromiseState,
    js_string,
    object::{
        ObjectInitializer,
        builtins::{JsArray, JsPromise},
    },
    property::Attribute,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::{BufRead, Read, Write},
    path::Path,
};
use talos_photoshop_plugins::uxp::Package;

const MAX_FRAME: u64 = 256 * 1024;
use talos_photoshop_plugins::uxp::{MAX_PACKAGE_SCRIPTS as MAX_TOTAL, MAX_SCRIPT};

#[derive(Default)]
struct Bindings {
    package: Option<std::rc::Rc<Package>>,
    modules: std::collections::BTreeMap<String, JsObject>,
    base: String,
    module_bytes: usize,
    elements: Vec<JsObject>,
    actions: Vec<Value>,
    files: files::Files,
    timers: Vec<dom::Timer>,
    timer_id: u32,
    alert: String,
    clicking: bool,
    blocked: Option<String>,
    storage_id: Option<String>,
    local: Vec<(String, String)>,
    sheet: visibility::Sheet,
    warnings: Vec<String>,
    missing_node: Option<String>,
    doc: Value,
}
thread_local! {static STATE:RefCell<Bindings>=RefCell::new(Bindings::default());}
fn fail(msg: impl Into<String>) -> JsError {
    JsNativeError::error().with_message(msg.into()).into()
}
fn string(v: &JsValue) -> String {
    v.as_string().map(|s| s.to_std_string_escaped()).unwrap_or_default()
}
fn arg(args: &[JsValue]) -> String {
    args.first().map(string).unwrap_or_default()
}
mod dom;
mod files;
mod literals;
mod local;
mod markup;
mod modules;
mod secure;
mod visibility;
mod visual;
fn require(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let base = STATE.with_borrow(|s| s.base.clone());
    require_at(&base, args, cx)
}
fn require_at(base: &str, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    match arg(args).as_str() {
        "uxp" => cx.global_object().get(js_string!("uxp"), cx),
        "photoshop" => cx.global_object().get(js_string!("photoshop"), cx),
        name if name.starts_with("./") || name.starts_with("../") => modules::local(base, name, cx),
        module => Err(fail(format!("Unsupported module: {}", module.chars().take(100).collect::<String>()))),
    }
}
fn log(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::undefined())
}
fn alert(_: &JsValue, args: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let text = arg(args);
    STATE.with_borrow_mut(|s| s.alert = text.chars().take(512).collect());
    Ok(JsValue::undefined())
}
fn setup(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let value = args.first().ok_or_else(|| fail("Missing entrypoints"))?;
    cx.global_object().set(js_string!("__entries"), value.clone(), true, cx)?;
    Ok(JsValue::undefined())
}
fn modal(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let callback = args.first().and_then(JsValue::as_callable).ok_or_else(|| fail("Missing modal callback"))?;
    let ctx = JsValue::from_json(&json!({"isCancelled":false}), cx)?;
    let descriptor = if let Some(opt) = args.get(1).and_then(JsValue::as_object) { opt.get(js_string!("descriptor"), cx)? } else { JsValue::undefined() };
    let result = callback.call(&JsValue::undefined(), &[ctx, descriptor], cx)?;
    Ok(JsPromise::resolve(result, cx)?.into())
}
fn batch(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let value = args.first().ok_or_else(|| fail("Missing action descriptors"))?.to_json(cx)?.ok_or_else(|| fail("Invalid batchPlay"))?;
    let array = value.as_array().filter(|a| a.len() <= 32).ok_or_else(|| fail("Expected up to 32 action descriptors"))?;
    if files::prepare(array)? {
        // Transferring a request is not a synchronous Photoshop result.
        let result = JsValue::from_json(&json!([{"_obj":"error","result":-128,"message":"Script pending user confirmation in PhotoCraft"}]), cx)?;
        return Ok(JsPromise::resolve(result, cx)?.into());
    }
    let data = STATE.with_borrow_mut(|s| -> JsResult<Value> {
        let mut responses = vec![];
        for d in array {
            if d.get("_obj").and_then(Value::as_str) == Some("get") {
                if !s.actions.is_empty() {
                    return Err(fail("Reading back pending edits is unsupported"));
                }
                let target = d.get("_target").or_else(|| d.get("null")).and_then(Value::as_array).ok_or_else(|| fail("Missing target"))?;
                let mut src = &s.doc;
                for r in target {
                    if r.get("_property").is_some() {
                        continue;
                    }
                    match r.get("_ref").and_then(Value::as_str) {
                        Some("document") => {}
                        Some("layer") => src = s.doc.pointer("/activeLayers/0").ok_or_else(|| fail("No layer"))?,
                        _ => return Err(fail("Unsupported get target")),
                    }
                    if r.get("_value").is_some_and(|v| v != "targetEnum") || r.get("_id").is_some() || r.get("_name").is_some() || r.get("_index").is_some() {
                        return Err(fail("Only the active target is available"));
                    }
                }
                if let Some(prop) = target.iter().find_map(|r| r.get("_property")?.as_str()) {
                    responses.push(json!({(prop):src.get(prop).ok_or_else(||fail(format!("Unsupported property {prop}")))?}));
                } else {
                    responses.push(src.clone())
                }
            } else {
                if !s.clicking || s.doc.is_null() {
                    return Err(fail("Open a document and click a panel button to edit it"));
                }
                if s.actions.len() >= 32 {
                    return Err(fail("Action limit reached"));
                }
                s.actions.push(d.clone());
                responses.push(json!({}));
            }
        }
        Ok(Value::Array(responses))
    })?;
    let js = JsValue::from_json(&data, cx)?;
    Ok(JsPromise::resolve(js, cx)?.into())
}
fn listen(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let node = this.as_object().ok_or_else(|| fail("No event target"))?;
    let name = arg(args);
    let cb = args.get(1).and_then(JsValue::as_callable).ok_or_else(|| fail("Expected event handler"))?;
    let key = js_string!(format!("__events_{name}"));
    let mut array = JsArray::new(cx)?;
    if let Some(obj) = node.get(key.clone(), cx)?.as_object() {
        array = JsArray::from_object(obj)?
    }
    if array.length(cx)? >= 64 {
        return Err(fail("Event listener limit"));
    }
    array.push(cb, cx)?;
    node.set(key, array, true, cx)?;
    Ok(JsValue::undefined())
}
fn split_compound(mut term: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    while !term.is_empty() {
        let end = if term.starts_with('[') {
            term.find(']').map_or(term.len(), |i| i + 1)
        } else if let Some(rest) = term.strip_prefix(['.', '#', ':']) {
            1 + rest.find(['.', '#', '[', ':']).unwrap_or(rest.len())
        } else {
            term.find(['.', '#', '[', ':']).unwrap_or(term.len())
        };
        if end == 0 {
            break;
        }
        if let Some(head) = term.get(..end) {
            parts.push(head);
        }
        term = term.get(end..).unwrap_or_default();
    }
    parts
}

fn match_compound(el: &JsObject, term: &str, cx: &mut Context) -> JsResult<bool> {
    if term.is_empty() || term.len() > 256 {
        return Ok(false);
    }
    for part in split_compound(term) {
        if let Some(id) = part.strip_prefix('#') {
            if id.is_empty() || string(&el.get(js_string!("id"), cx)?) != id {
                return Ok(false);
            }
        } else if let Some(cls) = part.strip_prefix('.') {
            if cls.is_empty() || !string(&el.get(js_string!("className"), cx)?).split_ascii_whitespace().any(|c| c == cls) {
                return Ok(false);
            }
        } else if let Some(expr) = part.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let (name, expected) = match expr.split_once('=') {
                Some((k, v)) => (k.trim(), Some(v.trim().trim_matches(['"', '\'']))),
                None => (expr.trim(), None),
            };
            let Some(actual) = dom::read_attr(el, name, cx)? else {
                return Ok(false);
            };
            if let Some(want) = expected
                && actual != want
            {
                return Ok(false);
            }
        } else if let Some(pseudo) = part.strip_prefix(':') {
            let ok = match pseudo {
                "root" => string(&el.get(js_string!("tagName"), cx)?).eq_ignore_ascii_case("html"),
                "disabled" => el.get(js_string!("disabled"), cx)?.to_boolean(),
                "hidden" => el.get(js_string!("hidden"), cx)?.to_boolean(),
                _ => false,
            };
            if !ok {
                return Ok(false);
            }
        } else if part != "*" && !string(&el.get(js_string!("tagName"), cx)?).eq_ignore_ascii_case(part) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_descendant(el: &JsObject, root: &JsObject, cx: &mut Context) -> JsResult<bool> {
    let mut cur = el.get(js_string!("parentNode"), cx)?.as_object();
    for _ in 0..128 {
        let Some(parent) = cur else { return Ok(false) };
        if JsObject::equals(&parent, root) {
            return Ok(true);
        }
        cur = parent.get(js_string!("parentNode"), cx)?.as_object();
    }
    Ok(false)
}

fn match_chain(el: &JsObject, root: Option<&JsObject>, selector: &str, cx: &mut Context) -> JsResult<bool> {
    if let Some(scope) = root
        && !is_descendant(el, scope, cx)?
    {
        return Ok(false);
    }
    let normalized = selector.replace('>', " > ");
    let terms: Vec<&str> = normalized.split_ascii_whitespace().collect();
    if terms.is_empty() || terms.len() > 32 {
        return Ok(false);
    }
    let Some((&last, rest)) = terms.split_last() else {
        return Ok(false);
    };
    if !match_compound(el, last, cx)? {
        return Ok(false);
    }
    let mut cur = el.get(js_string!("parentNode"), cx)?.as_object();
    let mut exact = false;
    for &term in rest.iter().rev() {
        if term == ">" {
            exact = true;
            continue;
        }
        let mut matched = false;
        for _ in 0..128 {
            let Some(parent) = cur else { return Ok(false) };
            cur = parent.get(js_string!("parentNode"), cx)?.as_object();
            if match_compound(&parent, term, cx)? {
                matched = true;
                break;
            }
            if exact {
                return Ok(false);
            }
        }
        if !matched {
            return Ok(false);
        }
        exact = false;
    }
    Ok(true)
}

fn query(root: Option<&JsObject>, selector: &str, cx: &mut Context) -> JsResult<Vec<JsObject>> {
    let candidates = STATE.with_borrow(|s| s.elements.clone());
    let branches: Vec<&str> = selector.split(',').map(str::trim).filter(|s| !s.is_empty()).take(32).collect();
    if branches.is_empty() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for el in &candidates {
        for &branch in &branches {
            if match_chain(el, root, branch, cx)? {
                found.push(el.clone());
                break;
            }
        }
    }
    Ok(found)
}
fn by_id(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let id = arg(args);
    let element = if id.is_empty() || id.chars().any(char::is_whitespace) {
        None
    } else {
        let candidates = STATE.with_borrow(|s| s.elements.clone());
        let mut hit = None;
        for el in candidates {
            if string(&el.get(js_string!("id"), cx)?) == id {
                hit = Some(el);
                break;
            }
        }
        hit
    };
    STATE.with_borrow_mut(|s| {
        s.missing_node = if element.is_none() && !id.is_empty() { Some(id.chars().take(80).collect()) } else { None };
    });
    Ok(element.map_or_else(JsValue::null, Into::into))
}
fn one(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    Ok(query(None, &arg(args), cx)?.into_iter().next().map_or_else(JsValue::null, Into::into))
}
fn many(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    Ok(JsArray::from_iter(query(None, &arg(args), cx)?.into_iter().map(JsValue::from), cx).into())
}
pub(super) fn el_one(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let root = this.as_object().ok_or_else(|| fail("Expected DOM element"))?;
    Ok(query(Some(&root), &arg(args), cx)?.into_iter().next().map_or_else(JsValue::null, Into::into))
}
pub(super) fn el_many(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let root = this.as_object().ok_or_else(|| fail("Expected DOM element"))?;
    Ok(JsArray::from_iter(query(Some(&root), &arg(args), cx)?.into_iter().map(JsValue::from), cx).into())
}

fn install(cx: &mut Context) -> JsResult<JsObject> {
    let f = NativeFunction::from_fn_ptr;
    let attr = Attribute::all();
    let app = ObjectInitializer::new(cx).function(f(alert), js_string!("showAlert"), 1).build();
    let action = ObjectInitializer::new(cx).function(f(batch), js_string!("batchPlay"), 2).build();
    let core = ObjectInitializer::new(cx).function(f(modal), js_string!("executeAsModal"), 2).build();
    let ps = ObjectInitializer::new(cx)
        .property(js_string!("action"), action, attr)
        .property(js_string!("app"), app.clone(), attr)
        .property(js_string!("core"), core, attr)
        .build();
    let entries = ObjectInitializer::new(cx).function(f(setup), js_string!("setup"), 1).build();
    let storage = modules::storage(cx);
    let uxp = ObjectInitializer::new(cx).property(js_string!("entrypoints"), entries, attr).property(js_string!("storage"), storage, attr).build();
    let console = ObjectInitializer::new(cx)
        .function(f(log), js_string!("log"), 1)
        .function(f(log), js_string!("warn"), 1)
        .function(f(log), js_string!("error"), 1)
        .build();
    local::install(cx)?;
    let doc = dom::install(cx)?;
    for (key, val) in [("photoshop", ps), ("uxp", uxp), ("window", cx.global_object()), ("document", doc), ("console", console)] {
        cx.register_global_property(js_string!(key), val, attr)?;
    }
    for (key, func) in [("require", f(require)), ("alert", f(alert)), ("addEventListener", f(listen))] {
        cx.register_global_builtin_callable(js_string!(key), 1, func)?;
    }
    Ok(app)
}
fn set_document(cx: &mut Context, app: &JsObject, doc: Value) -> JsResult<()> {
    let js = JsValue::from_json(&doc, cx)?;
    let docs = JsArray::new(cx)?;
    if !doc.is_null() {
        docs.push(js.clone(), cx)?;
    }
    app.set(js_string!("activeDocument"), js, true, cx)?;
    app.set(js_string!("documents"), docs, true, cx)?;
    STATE.with_borrow_mut(|s| {
        s.doc = doc;
        s.actions.clear();
        s.alert.clear();
    });
    Ok(())
}
fn settle(v: JsValue, cx: &mut Context) -> JsResult<()> {
    cx.run_jobs()?;
    if let Some(p) = v.as_promise() {
        match p.state() {
            PromiseState::Rejected(e) => return Err(JsError::from_opaque(e)),
            PromiseState::Pending => return Err(fail("Pending asynchronous operation")),
            _ => {}
        }
    }
    Ok(())
}
fn dispatch(node: &JsObject, event: &str, cx: &mut Context) -> JsResult<bool> {
    let mut handlers = vec![];
    if let Some(o) = node.get(js_string!(format!("__events_{event}")), cx)?.as_object() {
        let array = JsArray::from_object(o)?;
        for i in 0..array.length(cx)?.min(64) {
            if let Some(f) = array.get(i as u32, cx)?.as_callable() {
                handlers.push(f)
            }
        }
    }
    if let Some(f) = node.get(js_string!(format!("on{event}")), cx)?.as_callable() {
        handlers.push(f)
    }
    let ev = ObjectInitializer::new(cx)
        .property(js_string!("target"), node.clone(), Attribute::all())
        .property(js_string!("currentTarget"), node.clone(), Attribute::all())
        .property(js_string!("type"), js_string!(event), Attribute::all())
        .build();
    for cb in &handlers {
        settle(cb.call(&node.clone().into(), &[ev.clone().into()], cx)?, cx)?;
    }
    Ok(!handlers.is_empty())
}

struct Button {
    node: JsObject,
    inline: String,
    kind: String,
    parents: Vec<JsObject>,
}
fn controls(buttons: &[Button], cx: &mut Context) -> JsResult<Value> {
    let mut out = vec![];
    for (idx, button) in buttons.iter().enumerate() {
        let mut hidden = false;
        for node in std::iter::once(&button.node).chain(&button.parents) {
            if visibility::hidden(node, cx)? {
                hidden = true;
                break;
            }
        }
        if hidden {
            continue;
        }
        let label = string(&button.node.get(js_string!("textContent"), cx)?);
        let disabled = STATE.with_borrow(|s| s.blocked.is_some())
            || !matches!(button.kind.as_str(), "button" | "field")
            || button.node.get(js_string!("disabled"), cx)?.to_boolean();
        let mut control = json!({"index":idx,"kind":button.kind,"label":markup::label(&label).chars().take(96).collect::<String>(),"disabled":disabled});
        if button.kind == "field" && !disabled {
            control["value"] = json!(string(&button.node.get(js_string!("value"), cx)?).chars().take(1024).collect::<String>());
        }
        out.push(control);
    }
    Ok(Value::Array(out))
}
fn mount(cx: &mut Context, pkg: &Package, main: &str, panel: &str) -> Result<(Vec<Button>, visual::Scene), String> {
    let mut scene = visual::Scene::default();
    let html = markup::normalize(pkg.read(main, 2 * 1024 * 1024)?)?;
    let dom = tl::parse(&html, tl::ParserOptions::default()).map_err(|e| e.to_string())?;
    if dom.nodes().len() > 16000 {
        return Err("HTML node limit".into());
    }
    let mut buttons = vec![];
    let mut scripts = vec![];
    let mut parents = std::collections::HashMap::new();
    let mut objects = std::collections::HashMap::new();
    let parser = dom.parser();
    let base = main.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
    let mut css_left = 2 * 1024 * 1024_u64;
    let mut sheet_count = 0;
    for (idx, raw) in dom.nodes().iter().enumerate() {
        let Some(tag) = raw.as_tag() else { continue };
        let attr = |k: &str| tag.attributes().get(k).flatten().map(|a| a.as_utf8_str().into_owned()).unwrap_or_default();
        let kind = tag.name().as_utf8_str().to_ascii_lowercase();
        if kind == "style" || (kind == "link" && attr("rel").eq_ignore_ascii_case("stylesheet")) {
            sheet_count += 1;
            if sheet_count > 32 {
                return Err("Too many stylesheets".into());
            }
            let href = attr("href");
            let (css_path, css) = if kind == "style" {
                (main.to_string(), tag.inner_html(parser))
            } else {
                let rel = talos_photoshop_plugins::uxp::resolve_rel(&base, &href).ok_or_else(|| format!("Invalid stylesheet path: {href}"))?;
                let content = pkg.read(&rel, css_left)?;
                (rel, content)
            };
            css_left = css_left.checked_sub(css.len() as u64).ok_or("Stylesheet byte limit")?;
            STATE.with_borrow_mut(|s| s.sheet.parse(&css))?;
            scene.sheet(&css, &css_path);
            continue;
        }
        if kind == "script" {
            if scripts.len() >= 128 {
                return Err("Too many scripts".into());
            }
            scripts.push((attr("src"), tag.inner_html(parser)));
            continue;
        }
        let input_type = attr("type").to_ascii_lowercase();
        let control = match kind.as_str() {
            "button" | "sp-action-button" | "sp-button" => "button",
            "input" if matches!(input_type.as_str(), "button" | "submit" | "reset") => "button",
            "img" if !attr("onclick").is_empty() => "button",
            "sp-heading" | "h1" | "h2" | "h3" => "heading",
            "sp-detail" | "sp-body" | "label" => "label",
            "input" | "textarea" | "sp-textfield" | "sp-textarea" if input_type != "hidden" => "field",
            _ => "",
        };
        let id = attr("id");
        let class = attr("class");
        let style = attr("style");
        let style = visibility::inline(&style, cx);
        let direct_text = if tag.children().top().iter().take(128).all(|c| c.get(parser).is_some_and(|n| n.as_tag().is_none())) {
            tag.inner_text(parser).split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            String::new()
        };
        let mut label = if kind == "img" {
            attr("alt")
        } else if kind == "input" && control == "button" {
            attr("value")
        } else if !control.is_empty() && control != "field" {
            tag.inner_text(parser).split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            direct_text
        };
        if control == "field" {
            label = attr("placeholder")
        } else if label.is_empty() && !control.is_empty() {
            label = if attr("title").is_empty() { id.clone() } else { attr("title") }
        }
        let initial_value =
            if matches!(kind.as_str(), "textarea" | "sp-textarea") && attr("value").is_empty() { tag.inner_text(parser).into_owned() } else { attr("value") };
        let node = dom::create(&kind, cx);
        let init_node = || -> JsResult<()> {
            node.set(js_string!("id"), js_string!(id.as_str()), true, cx)?;
            node.set(js_string!("className"), js_string!(class.as_str()), true, cx)?;
            node.set(js_string!("style"), style, true, cx)?;
            node.set(js_string!("textContent"), js_string!(label), true, cx)?;
            node.set(js_string!("value"), js_string!(initial_value), true, cx)?;
            node.set(js_string!("src"), js_string!(attr("src")), true, cx)?;
            node.set(js_string!("hidden"), tag.attributes().get("hidden").is_some(), true, cx)?;
            node.set(
                js_string!("disabled"),
                tag.attributes().get("disabled").is_some() || tag.attributes().get("readonly").is_some() || input_type == "password",
                true,
                cx,
            )?;
            dom::seed_attrs(&node, tag.attributes().iter().take(64), cx)?;
            if let Some(parent_idx) = parents.get(&idx)
                && let Some(parent_obj) = objects.get(parent_idx)
            {
                dom::link_child(parent_obj, &node, cx)?;
            }
            if matches!(kind.as_str(), "body" | "head")
                && let Some(doc) = cx.global_object().get(js_string!("document"), cx)?.as_object()
            {
                doc.set(js_string!(kind.as_str()), node.clone(), true, cx)?;
            }
            Ok(())
        };
        init_node().map_err(|e| e.to_string())?;
        STATE.with_borrow_mut(|s| s.elements.push(node.clone()));
        objects.insert(idx, node.clone());
        scene.add(idx, parents.get(&idx).copied(), tag, parser, node.clone(), (!control.is_empty()).then_some(buttons.len()));
        for child in tag.children().top().iter() {
            parents.insert(child.get_inner() as usize, idx);
        }
        if !control.is_empty() {
            if buttons.len() >= 512 {
                return Err("Too many controls".into());
            }
            let mut ancestor = idx;
            let mut chain = vec![];
            while let Some(parent) = parents.get(&ancestor) {
                if chain.len() >= 128 {
                    return Err("HTML depth limit".into());
                }
                let Some(obj) = objects.get(parent) else { break };
                chain.push(obj.clone());
                ancestor = *parent;
            }
            buttons.push(Button { node, kind: control.into(), inline: attr("onclick"), parents: chain });
        }
    }
    // A missing dependency or very large script prevents evaluating the whole package.
    // The static layout remains available in read-only mode, including its visibility rules.
    let mut problem = None;
    let mut total = 0_u64;
    for (name, inline) in &scripts {
        if name.is_empty() {
            total = total.saturating_add(inline.len() as u64);
            continue;
        }
        let Some(path) = talos_photoshop_plugins::uxp::resolve_rel(&base, name) else {
            problem = Some(format!("Invalid script path: {name}"));
            break;
        };
        let Some(size) = pkg.file_size(&path) else {
            problem = Some(format!("Missing or inaccessible: {path}"));
            break;
        };
        total = total.saturating_add(size);
        if size > MAX_SCRIPT && problem.is_none() {
            problem = Some(format!("Script exceeds 96 MiB: {path}"))
        }
    }
    if total > MAX_TOTAL && problem.is_none() {
        problem = Some("Scripts exceed 192 MiB".into())
    }
    if problem.is_some() {
        STATE.with_borrow_mut(|s| s.blocked = problem);
        return Ok((buttons, scene));
    }
    let mut left = MAX_TOTAL;
    let mut pool = literals::Pool::default();
    for (file, inline) in scripts {
        let (name, src) = if file.is_empty() {
            ("inline".to_string(), inline)
        } else {
            let path = talos_photoshop_plugins::uxp::resolve_rel(&base, &file).ok_or_else(|| format!("Invalid script path: {file}"))?;
            let data = pkg.read(&path, MAX_SCRIPT.min(left))?;
            (path, data)
        };
        left = left.checked_sub(src.len() as u64).ok_or("Script byte limit")?;
        let src = pool.prepare(src, &name, cx)?;
        STATE.with_borrow_mut(|s| s.missing_node = None);
        let result = cx.eval(Source::from_bytes(&src)).and_then(|value| settle(value, cx));
        if let Err(e) = result {
            let detail = e.to_string();
            // A classic script that addresses a missing optional widget can fail
            // independently. Preserve its diagnostic and load subsequent tags.
            if detail.starts_with("TypeError: cannot convert 'null' or 'undefined' to object")
                && let Some(id) = STATE.with_borrow_mut(|s| s.missing_node.take())
                && !id.is_empty()
            {
                STATE.with_borrow_mut(|s| {
                    if s.warnings.len() < 5 {
                        s.warnings.push(format!("{name}: missing element #{id}"));
                    }
                });
                continue;
            }
            return Err(format!("{name}: {detail}"));
        }
    }
    let win = cx.global_object();
    let mut ready = || -> JsResult<()> {
        if let Some(doc) = win.get(js_string!("document"), cx)?.as_object() {
            doc.set(js_string!("readyState"), js_string!("complete"), true, cx)?;
            dispatch(&doc, "DOMContentLoaded", cx)?;
        }
        dispatch(&win, "load", cx)?;
        dom::run_due(cx)?;
        if let Some(entries) = win.get(js_string!("__entries"), cx)?.as_object()
            && let Some(panels) = entries.get(js_string!("panels"), cx)?.as_object()
            && let Some(handlers) = panels.get(js_string!(panel), cx)?.as_object()
        {
            for event in ["create", "show"] {
                if let Some(cb) = handlers.get(js_string!(event), cx)?.as_callable() {
                    let root = query(None, &format!("#{panel}"), cx)?.into_iter().next().unwrap_or_else(|| dom::create("div", cx));
                    let ev = ObjectInitializer::new(cx).property(js_string!("node"), root, Attribute::all()).build();
                    settle(cb.call(&handlers.clone().into(), &[ev.into()], cx)?, cx)?;
                }
            }
        }
        Ok(())
    };
    ready().map_err(|e| format!("Startup: {e}"))?;
    Ok((buttons, scene))
}

fn receive() -> Result<Value, String> {
    let mut line = String::new();
    std::io::stdin().lock().take(MAX_FRAME).read_line(&mut line).map_err(|e| e.to_string())?;
    if !line.ends_with('\n') {
        return Err("Missing or oversized request".into());
    }
    serde_json::from_str(&line).map_err(|e| e.to_string())
}
fn send(v: Value) -> Result<(), String> {
    let text = v.to_string();
    if text.len() as u64 >= MAX_FRAME * 5 {
        return Err("Worker reply too large".into());
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").and_then(|_| out.flush()).map_err(|e| e.to_string())
}
fn reply(s: &Bindings, controls: Value) -> Value {
    // A script can catch an unavailable API midway through a click. Never apply
    // its earlier actions when the panel subsequently switches to read-only mode.
    let (actions, next) = if s.blocked.is_some() { (&[][..], None) } else { (s.actions.as_slice(), dom::delay(&s.timers)) };
    json!({"controls":controls,"actions":actions,"message":s.alert,"blocked":s.blocked,"warnings":s.warnings,"next":next})
}

fn response(buttons: &[Button], scene: &visual::Scene, cx: &mut Context) -> Result<(), String> {
    let controls = controls(buttons, cx).map_err(|e| e.to_string())?;
    let layout = scene.snapshot(&controls, cx).map_err(|e| e.to_string())?;
    let mut output = STATE.with_borrow(|s| reply(s, controls));
    output["layout"] = layout;
    if let Some((name, script)) = files::take() {
        output["script"] = json!({"name":name,"length":script.len()});
        send(output)?;
        let mut writer = std::io::stdout().lock();
        return writer.write_all(script.as_bytes()).and_then(|_| writer.flush()).map_err(|e| e.to_string());
    }
    send(output)
}

fn run() -> Result<(), String> {
    let request = receive()?;
    let field = |k: &str| request.get(k).and_then(Value::as_str).ok_or_else(|| format!("Missing {k}"));
    let pkg = std::rc::Rc::new(Package::open(Path::new(field("root")?))?);
    let main = field("main")?;
    if request.get("storage").and_then(Value::as_bool) == Some(true) {
        let id = secure::scope(Path::new(field("root")?), &pkg.read("manifest.json", 256 * 1024)?)?;
        STATE.with_borrow_mut(|s| s.storage_id = Some(id));
    }
    STATE.with_borrow_mut(|s| {
        s.package = Some(pkg.clone());
        s.base = main.rsplit_once('/').map_or(String::new(), |(b, _)| b.to_string());
    });
    let mut cx = Context::builder().module_loader(std::rc::Rc::new(boa_engine::module::IdleModuleLoader)).build().map_err(|e| e.to_string())?;
    cx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    cx.runtime_limits_mut().set_recursion_limit(128);
    cx.runtime_limits_mut().set_stack_size_limit(65536);
    let app = install(&mut cx).map_err(|e| e.to_string())?;
    set_document(&mut cx, &app, Value::Null).map_err(|e| e.to_string())?;
    let (buttons, scene) = mount(&mut cx, &pkg, main, field("panel")?)?;
    response(&buttons, &scene, &mut cx)?;
    while STATE.with_borrow(|s| s.blocked.is_none())
        && let Ok(msg) = receive()
    {
        files::reset();
        if msg.get("tick") == Some(&Value::Bool(true)) {
            STATE.with_borrow_mut(|s| s.actions.clear());
            if let Err(e) = dom::run_due(&mut cx) {
                STATE.with_borrow_mut(|s| {
                    s.timers.clear();
                    let _ = std::fmt::Write::write_fmt(&mut s.alert, format_args!("\nTimer: {e}"));
                    s.alert = s.alert.chars().take(1024).collect();
                });
            }
            response(&buttons, &scene, &mut cx)?;
            continue;
        }
        let index = msg.get("index").and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok()).ok_or("Missing button index")?;
        let b = buttons.get(index).ok_or("Invalid button index")?;
        let visible = controls(&buttons, &mut cx).map_err(|e| e.to_string())?;
        if b.kind != "button" || !visible.as_array().is_some_and(|a| a.iter().any(|v| v["index"] == index && v["disabled"] == false)) {
            return Err("Control unavailable".into());
        }
        set_document(&mut cx, &app, msg.get("document").cloned().unwrap_or_default()).map_err(|e| e.to_string())?;
        STATE.with_borrow_mut(|s| s.clicking = true);
        let result = (|| -> JsResult<()> {
            if let Some(inputs) = msg.get("fields").and_then(Value::as_object) {
                for (key, value) in inputs {
                    let i = key.parse::<usize>().map_err(|_| fail("Invalid input index"))?;
                    let Some(control) = buttons.get(i).filter(|c| c.kind == "field") else { return Err(fail("Unknown input")) };
                    if !visible.as_array().is_some_and(|a| a.iter().any(|v| v["index"] == i && v["disabled"] == false)) {
                        return Err(fail("Input unavailable"));
                    }
                    let v = value.as_str().filter(|v| v.len() <= 4096).ok_or_else(|| fail("Invalid input"))?;
                    if string(&control.node.get(js_string!("value"), &mut cx)?) != v {
                        control.node.set(js_string!("value"), js_string!(v), true, &mut cx)?;
                        dispatch(&control.node, "input", &mut cx)?;
                        dispatch(&control.node, "change", &mut cx)?;
                    }
                }
            }
            let handled = dispatch(&b.node, "click", &mut cx)?;
            if !b.inline.is_empty() {
                let v = cx.eval(Source::from_bytes(&b.inline))?;
                settle(v, &mut cx)?;
            } else if !handled {
                return Err(fail("No supported click handler"));
            }
            Ok(())
        })();
        STATE.with_borrow_mut(|s| s.clicking = false);
        if let Err(e) = result {
            let blocked = STATE.with_borrow_mut(|s| {
                if s.blocked.is_some() {
                    s.actions.clear();
                    if s.alert.is_empty() {
                        s.alert = e.to_string().chars().take(512).collect();
                    }
                    true
                } else {
                    false
                }
            });
            if blocked { response(&buttons, &scene, &mut cx)? } else { send(json!({"error":e.to_string().chars().take(512).collect::<String>()}))? }
        } else {
            response(&buttons, &scene, &mut cx)?
        }
    }
    Ok(())
}

fn scoped(operation: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    // Keep the lifetime of JS handles shorter than Boa's thread-local collector.
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            STATE.with_borrow_mut(|s| *s = Bindings::default());
        }
    }
    let _clear = Clear;
    operation()
}

pub fn main() {
    // The worker is disposable. Bound private memory as well as the interpreter stack.
    let watchdog = std::thread::Builder::new().name("uxp-memory".into()).spawn(|| {
        loop {
            use win32job::utils::{get_current_process, get_process_memory_info};
            if !get_process_memory_info(get_current_process()).is_ok_and(|m| m.private_usage < 1536 * 1024 * 1024) {
                std::process::exit(70)
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    });
    if watchdog.is_err() {
        return;
    }
    let result = std::thread::Builder::new().name("uxp-script".into()).stack_size(12 * 1024 * 1024).spawn(|| scoped(run));
    let status = match result {
        Ok(handle) => handle.join().unwrap_or_else(|_| Err("Interpreter stopped".into())),
        Err(e) => Err(e.to_string()),
    };
    if let Err(error) = status {
        let _ = send(json!({"error":error.chars().take(512).collect::<String>()}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_click_drops_pending_actions() {
        let state = Bindings { blocked: Some("unsupported".into()), actions: vec![json!({"_obj":"duplicate"})], ..Default::default() };
        let out = reply(&state, json!([]));
        assert_eq!(out["actions"], json!([]));
        assert_eq!(out["blocked"], "unsupported");
        assert!(out["next"].is_null());
    }

    #[test]
    fn startup_error_clears_js_roots_before_thread_teardown() {
        std::thread::spawn(|| {
            let result = scoped(|| {
                STATE.with_borrow_mut(|s| s.base = "lib".into());
                let mut cx = Context::default();
                let obj = install(&mut cx).unwrap();
                STATE.with_borrow_mut(|s| s.modules.insert("test".into(), obj));
                Err("startup".into())
            });
            assert!(result.is_err());
            STATE.with_borrow(|s| assert!(s.modules.is_empty() && s.base.is_empty()));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn bridge_disallows_startup_edits_and_queues_clicks_only() {
        scoped(|| {
            let mut cx = Context::default();
            let app = install(&mut cx).unwrap();
            let doc = json!({"id":1,"width":7,"activeLayers":[{"name":"Layer"}]});
            set_document(&mut cx, &app, doc).unwrap();
            let descriptors = JsValue::from_json(&json!([{"_obj":"duplicate"}]), &mut cx).unwrap();
            assert!(batch(&JsValue::undefined(), std::slice::from_ref(&descriptors), &mut cx).is_err());
            STATE.with_borrow_mut(|s| s.clicking = true);
            let reply = batch(&JsValue::undefined(), &[descriptors], &mut cx).unwrap();
            settle(reply, &mut cx).unwrap();
            STATE.with_borrow(|s| assert_eq!(s.actions, vec![json!({"_obj":"duplicate"})]));
            assert!(require_at("", &[js_string!("fs").into()], &mut cx).is_err());
            assert!(require_at("", &[js_string!("child_process").into()], &mut cx).is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn html_controls_textarea_uppercase_selectors_and_live_text() {
        scoped(|| {
            let dir = std::env::temp_dir().join(format!("photocraft-uxp-dom-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let html = r#"<html><body><div id="wrap">
                <p id="status">Initial</p>
                <textarea id="ta">HelloTextarea</textarea>
                <INPUT id="runBtn" type="button" value="RunInput" data-op="blur" />
                <button id="okBtn">Save &amp; Apply</button>
            </div>
            <script>
                document.getElementById('status').textContent = 'ReadyFromJS';
                const wrap = document.getElementById('wrap');
                const found = wrap.querySelectorAll('button, input[type="button"]');
                const byTag = document.querySelectorAll('button');
                if (found.length !== 2 || byTag.length !== 1 || byTag[0].getAttribute('data-op') !== null) {
                    throw new Error('Unexpected selector count');
                }
                if (wrap.querySelector('[data-op="blur"]').id !== 'runBtn') {
                    throw new Error('Missing attribute selector');
                }
                document.getElementById('okBtn').classList.add('primary');
            </script></body></html>"#;
            std::fs::write(dir.join("index.html"), html).unwrap();
            let pkg = Package::open(&dir).unwrap();
            let mut cx = Context::default();
            install(&mut cx).unwrap();
            let (buttons, scene) = mount(&mut cx, &pkg, "index.html", "demo").unwrap();
            let visible = controls(&buttons, &mut cx).unwrap();
            assert_eq!(visible.as_array().unwrap().len(), 3);
            assert_eq!(visible[0]["kind"], "field");
            assert_eq!(visible[0]["value"], "HelloTextarea");
            assert_eq!(visible[1]["kind"], "button");
            assert_eq!(visible[1]["label"], "RunInput");
            assert_eq!(visible[2]["kind"], "button");
            assert_eq!(visible[2]["label"], "Save & Apply");
            let snapshot = scene.snapshot(&visible, &mut cx).unwrap();
            let text_node = snapshot["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "status").unwrap();
            assert_eq!(text_node["text"], "ReadyFromJS");
            let ok_node = snapshot["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "okBtn").unwrap();
            assert_eq!(ok_node["class"], "primary");
            drop(pkg);
            std::fs::remove_file(dir.join("index.html")).unwrap();
            std::fs::remove_dir(dir).unwrap();
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn secure_storage_click_rejection_surfaces_blocked_reply() {
        scoped(|| {
            let dir = std::env::temp_dir().join(format!("photocraft-uxp-sec-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let html = r#"<html><body><button id="go">Go</button><script>
                document.getElementById('go').addEventListener('click', async () => {
                    await require('photoshop').action.batchPlay([{ _obj: 'duplicate' }]);
                    await require('uxp').storage.secureStorage.getItem('token');
                });
            </script></body></html>"#;
            std::fs::write(dir.join("index.html"), html).unwrap();
            let pkg = Package::open(&dir).unwrap();
            let mut cx = Context::default();
            let app = install(&mut cx).unwrap();
            let (buttons, _) = mount(&mut cx, &pkg, "index.html", "demo").unwrap();
            set_document(&mut cx, &app, json!({"id": 1, "width": 8, "height": 8})).unwrap();
            STATE.with_borrow_mut(|s| s.clicking = true);
            let click_res = dispatch(&buttons[0].node, "click", &mut cx);
            STATE.with_borrow_mut(|s| s.clicking = false);
            assert!(click_res.is_err());
            let visible = controls(&buttons, &mut cx).unwrap();
            let out = STATE.with_borrow(|s| reply(s, visible));
            assert_eq!(out["blocked"], "secureStorage permission required");
            assert_eq!(out["actions"], json!([]));
            assert!(out["controls"].as_array().unwrap().iter().all(|c| c["disabled"] == true));
            drop(pkg);
            std::fs::remove_file(dir.join("index.html")).unwrap();
            std::fs::remove_dir(dir).unwrap();
            Ok(())
        })
        .unwrap();
    }
}
