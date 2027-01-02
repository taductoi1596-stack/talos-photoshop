//! Small in-memory DOM surface for UXP scripts. No navigation or native access.
use super::*;
use boa_engine::object::FunctionObjectBuilder;

fn node(this: &JsValue) -> JsResult<JsObject> {
    this.as_object().ok_or_else(|| fail("Expected DOM element"))
}

fn sync_child_edges(parent: &JsObject, children: &JsArray, cx: &mut Context) -> JsResult<()> {
    let len = children.length(cx)?;
    let first = if len > 0 { children.get(0, cx)? } else { JsValue::null() };
    let last = if len > 0 { children.get(len - 1, cx)? } else { JsValue::null() };
    parent.set(js_string!("firstChild"), first, true, cx)?;
    parent.set(js_string!("lastChild"), last, true, cx)?;
    Ok(())
}

fn child_list(parent: &JsObject, cx: &mut Context) -> JsResult<JsArray> {
    let val = parent.get(js_string!("childNodes"), cx)?;
    if let Some(obj) = val.as_object()
        && let Ok(arr) = JsArray::from_object(obj)
    {
        return Ok(arr);
    }
    let arr = JsArray::new(cx)?;
    parent.set(js_string!("childNodes"), arr.clone(), true, cx)?;
    Ok(arr)
}

pub(super) fn link_child(parent: &JsObject, child: &JsObject, cx: &mut Context) -> JsResult<()> {
    let children = child_list(parent, cx)?;
    if children.length(cx)? >= 4096 {
        return Err(fail("Too many child nodes"));
    }
    children.push(child.clone(), cx)?;
    child.set(js_string!("parentNode"), parent.clone(), true, cx)?;
    sync_child_edges(parent, &children, cx)
}

fn append(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let parent = node(this)?;
    let child = args.first().and_then(JsValue::as_object).ok_or_else(|| fail("Expected child"))?;
    let children = child_list(&parent, cx)?;
    let len = children.length(cx)?;
    if len >= 4096 {
        return Err(fail("Too many child nodes"));
    }
    // Detach previous occurrence when re-appending an already attached child, as DOM does.
    let kept = JsArray::new(cx)?;
    for i in 0..len {
        let item = children.get(i, cx)?;
        if item.as_object().as_ref() != Some(&child) {
            kept.push(item, cx)?;
        }
    }
    kept.push(child.clone(), cx)?;
    parent.set(js_string!("childNodes"), kept.clone(), true, cx)?;
    child.set(js_string!("parentNode"), parent.clone(), true, cx)?;
    sync_child_edges(&parent, &kept, cx)?;
    Ok(child.into())
}
fn remove(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let parent = node(this)?;
    let child = args.first().and_then(JsValue::as_object).ok_or_else(|| fail("Expected child"))?;
    let children = child_list(&parent, cx)?;
    let kept = JsArray::new(cx)?;
    for i in 0..children.length(cx)?.min(4096) {
        let item = children.get(i, cx)?;
        if item.as_object().as_ref() != Some(&child) {
            kept.push(item, cx)?;
        }
    }
    parent.set(js_string!("childNodes"), kept.clone(), true, cx)?;
    sync_child_edges(&parent, &kept, cx)?;
    child.set(js_string!("parentNode"), JsValue::null(), true, cx)?;
    Ok(child.into())
}
fn valid_attr_name(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && !key.starts_with("__") && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}
fn attr_name(args: &[JsValue]) -> JsResult<String> {
    let key = arg(args);
    if !valid_attr_name(&key) {
        return Err(fail("Invalid attribute"));
    }
    Ok(key)
}
fn attrs_bag(el: &JsObject, create: bool, cx: &mut Context) -> JsResult<Option<JsObject>> {
    let val = el.get(js_string!("__attrs"), cx)?;
    if let Some(obj) = val.as_object() {
        return Ok(Some(obj));
    }
    if !create {
        return Ok(None);
    }
    let bag = JsObject::with_object_proto(cx.intrinsics());
    el.set(js_string!("__attrs"), bag.clone(), true, cx)?;
    Ok(Some(bag))
}
pub(super) fn seed_attrs<'a>(
    el: &JsObject,
    attrs: impl Iterator<Item = (std::borrow::Cow<'a, str>, Option<std::borrow::Cow<'a, str>>)>,
    cx: &mut Context,
) -> JsResult<()> {
    let mut bag: Option<JsObject> = None;
    let mut count = 0usize;
    for (k, v) in attrs {
        if count >= 64 {
            break;
        }
        if !valid_attr_name(k.as_ref()) {
            continue;
        }
        let target = match bag {
            Some(ref obj) => obj,
            None => bag.insert(attrs_bag(el, true, cx)?.ok_or_else(|| fail("Missing attribute bag"))?),
        };
        let s: String = v.as_deref().unwrap_or_default().chars().take(1024).collect();
        target.set(js_string!(k.as_ref()), js_string!(s), true, cx)?;
        count += 1;
    }
    Ok(())
}
pub(super) fn read_attr(el: &JsObject, key: &str, cx: &mut Context) -> JsResult<Option<String>> {
    if !valid_attr_name(key) {
        return Ok(None);
    }
    match key {
        "class" | "className" => {
            let v = string(&el.get(js_string!("className"), cx)?);
            if !v.is_empty() {
                return Ok(Some(v));
            }
            if let Some(bag) = attrs_bag(el, false, cx)? {
                let b = bag.get(js_string!("class"), cx)?;
                if !b.is_undefined() && !b.is_null() {
                    return Ok(Some(String::new()));
                }
            }
            return Ok(None);
        }
        "id" | "value" | "src" => {
            let v = string(&el.get(js_string!(key), cx)?);
            if !v.is_empty() {
                return Ok(Some(v));
            }
            if let Some(bag) = attrs_bag(el, false, cx)? {
                let b = bag.get(js_string!(key), cx)?;
                if !b.is_undefined() && !b.is_null() {
                    return Ok(Some(String::new()));
                }
            }
            return Ok(None);
        }
        "hidden" | "disabled" | "checked" => {
            if el.get(js_string!(key), cx)?.to_boolean() {
                return Ok(Some(String::new()));
            }
            return Ok(None);
        }
        _ => {}
    }
    if let Some(bag) = attrs_bag(el, false, cx)? {
        let v = bag.get(js_string!(key), cx)?;
        if !v.is_undefined() && !v.is_null() {
            return Ok(Some(v.to_string(cx)?.to_std_string_escaped()));
        }
    }
    if matches!(key, "type" | "placeholder" | "title" | "alt" | "name" | "href" | "role") {
        let v = el.get(js_string!(key), cx)?;
        if !v.is_undefined() && !v.is_null() {
            return Ok(Some(v.to_string(cx)?.to_std_string_escaped()));
        }
    }
    Ok(None)
}
fn set_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let key = attr_name(args)?;
    let el = node(this)?;
    let value = args.get(1).cloned().unwrap_or_else(JsValue::null);
    let text = if value.is_undefined() || value.is_null() { String::new() } else { value.to_string(cx)?.to_std_string_escaped().chars().take(4096).collect() };
    match key.as_str() {
        "class" => {
            el.set(js_string!("className"), js_string!(text.clone()), true, cx)?;
        }
        "id" | "value" | "src" | "textContent" => {
            el.set(js_string!(key.as_str()), js_string!(text.clone()), true, cx)?;
        }
        "style" => {
            if let Some(style_obj) = el.get(js_string!("style"), cx)?.as_object() {
                visibility::sync_inline(&style_obj, &text, cx)?;
            }
        }
        "hidden" | "disabled" | "checked" | "readonly" => {
            let active = value.as_string().is_some_and(|s| s.is_empty()) || value.to_boolean();
            let prop = if key == "readonly" { "disabled" } else { key.as_str() };
            el.set(js_string!(prop), active, true, cx)?;
        }
        _ => {}
    }
    if let Some(bag) = attrs_bag(&el, true, cx)? {
        bag.set(js_string!(key), js_string!(text), true, cx)?;
    }
    Ok(JsValue::undefined())
}
fn remove_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let key = attr_name(args)?;
    let el = node(this)?;
    if let Some(bag) = attrs_bag(&el, false, cx)? {
        let _ = bag.delete_property_or_throw(js_string!(key.as_str()), cx);
    }
    match key.as_str() {
        "class" | "className" => {
            el.set(js_string!("className"), js_string!(""), true, cx)?;
        }
        "id" | "value" | "src" => {
            el.set(js_string!(key.as_str()), js_string!(""), true, cx)?;
        }
        "hidden" | "disabled" | "checked" => {
            el.set(js_string!(key.as_str()), false, true, cx)?;
        }
        "style" => {
            if let Some(style_obj) = el.get(js_string!("style"), cx)?.as_object() {
                visibility::sync_inline(&style_obj, "", cx)?;
            }
        }
        _ => {}
    }
    Ok(JsValue::undefined())
}
fn get_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let key = attr_name(args)?;
    Ok(match read_attr(&node(this)?, &key, cx)? {
        Some(v) => js_string!(v).into(),
        None => JsValue::null(),
    })
}
fn has_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let key = attr_name(args)?;
    Ok(read_attr(&node(this)?, &key, cx)?.is_some().into())
}

fn class_tokens(el: &JsObject, cx: &mut Context) -> JsResult<Vec<String>> {
    let raw = string(&el.get(js_string!("className"), cx)?);
    Ok(raw.split_ascii_whitespace().take(128).map(str::to_owned).collect())
}
fn write_classes(el: &JsObject, list: &[String], cx: &mut Context) -> JsResult<()> {
    let joined: String = list.join(" ").chars().take(4096).collect();
    el.set(js_string!("className"), js_string!(joined.clone()), true, cx)?;
    if let Some(bag) = attrs_bag(el, false, cx)? {
        if joined.is_empty() {
            let _ = bag.delete_property_or_throw(js_string!("class"), cx);
        } else {
            bag.set(js_string!("class"), js_string!(joined), true, cx)?;
        }
    }
    Ok(())
}
fn list_target(this: &JsValue, cx: &mut Context) -> JsResult<JsObject> {
    node(this)?.get(js_string!("__el"), cx)?.as_object().ok_or_else(|| fail("Invalid classList target"))
}
fn class_add(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let mut list = class_tokens(&el, cx)?;
    for a in args.iter().take(16) {
        let tok = a.to_string(cx)?.to_std_string_escaped();
        if tok.chars().any(char::is_whitespace) {
            return Err(fail("Invalid class token"));
        }
        if !tok.is_empty() && list.len() < 128 && !list.iter().any(|c| c == &tok) {
            list.push(tok);
        }
    }
    write_classes(&el, &list, cx)?;
    Ok(JsValue::undefined())
}
fn class_remove(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let mut targets = Vec::new();
    for a in args.iter().take(16) {
        let tok = a.to_string(cx)?.to_std_string_escaped();
        if tok.chars().any(char::is_whitespace) {
            return Err(fail("Invalid class token"));
        }
        if !tok.is_empty() {
            targets.push(tok);
        }
    }
    let mut list = class_tokens(&el, cx)?;
    list.retain(|c| !targets.iter().any(|t| t == c));
    write_classes(&el, &list, cx)?;
    Ok(JsValue::undefined())
}
fn class_toggle(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let tok = args.first().ok_or_else(|| fail("Missing class token"))?.to_string(cx)?.to_std_string_escaped();
    if tok.is_empty() || tok.chars().any(char::is_whitespace) {
        return Err(fail("Invalid class token"));
    }
    let mut list = class_tokens(&el, cx)?;
    let pos = list.iter().position(|c| c == &tok);
    let force = args.get(1).filter(|v| !v.is_undefined()).map(JsValue::to_boolean);
    let present = match (pos, force) {
        (Some(_), Some(true)) => true,
        (Some(i), None | Some(false)) => {
            list.remove(i);
            false
        }
        (None, None | Some(true)) => {
            if list.len() < 128 {
                list.push(tok);
            }
            true
        }
        (None, Some(false)) => false,
    };
    write_classes(&el, &list, cx)?;
    Ok(present.into())
}
fn class_contains(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let tok = arg(args);
    if tok.is_empty() || tok.chars().any(char::is_whitespace) {
        return Ok(false.into());
    }
    Ok(class_tokens(&el, cx)?.iter().any(|c| c == &tok).into())
}
fn class_replace(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let old = args.first().ok_or_else(|| fail("Missing class token"))?.to_string(cx)?.to_std_string_escaped();
    let new = args.get(1).ok_or_else(|| fail("Missing replacement token"))?.to_string(cx)?.to_std_string_escaped();
    if old.is_empty() || new.is_empty() || old.chars().any(char::is_whitespace) || new.chars().any(char::is_whitespace) {
        return Err(fail("Invalid class token"));
    }
    let mut list = class_tokens(&el, cx)?;
    let Some(pos) = list.iter().position(|c| c == &old) else {
        return Ok(false.into());
    };
    if list.iter().any(|c| c == &new) {
        list.remove(pos);
    } else if let Some(slot) = list.get_mut(pos) {
        *slot = new;
    }
    write_classes(&el, &list, cx)?;
    Ok(true.into())
}
fn class_item(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    let idx = args.first().map(|v| v.to_u32(cx)).transpose()?.unwrap_or(u32::MAX) as usize;
    let list = class_tokens(&el, cx)?;
    Ok(list.get(idx).map_or_else(JsValue::null, |s| js_string!(s.as_str()).into()))
}
fn class_list_len(this: &JsValue, _: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = list_target(this, cx)?;
    Ok((class_tokens(&el, cx)?.len() as u32).into())
}
fn class_list(this: &JsValue, _: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let el = node(this)?;
    let f = NativeFunction::from_fn_ptr;
    let length = FunctionObjectBuilder::new(cx.realm(), f(class_list_len)).build();
    Ok(ObjectInitializer::new(cx)
        .property(js_string!("__el"), el, Attribute::empty())
        .accessor(js_string!("length"), Some(length), None, Attribute::empty())
        .function(f(class_add), js_string!("add"), 1)
        .function(f(class_remove), js_string!("remove"), 1)
        .function(f(class_toggle), js_string!("toggle"), 2)
        .function(f(class_contains), js_string!("contains"), 1)
        .function(f(class_replace), js_string!("replace"), 2)
        .function(f(class_item), js_string!("item"), 1)
        .build()
        .into())
}

fn clone_node(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let original = node(this)?;
    let name = string(&original.get(js_string!("nodeName"), cx)?);
    let copy = create(&name, cx);
    for key in ["className", "value", "id", "checked", "type", "selected", "name", "textContent", "innerHTML", "defaultValue", "hidden", "disabled", "src"] {
        let val = original.get(js_string!(key), cx)?;
        copy.set(js_string!(key), val, true, cx)?;
    }
    if let Some(bag) = attrs_bag(&original, false, cx)? {
        let copied = attrs_bag(&copy, true, cx)?.ok_or_else(|| fail("Missing attribute bag"))?;
        for k in bag.own_property_keys(cx)? {
            let v = bag.get(k.clone(), cx)?;
            copied.set(k, v, true, cx)?;
        }
    }
    if args.first().is_some_and(JsValue::to_boolean) {
        let last = original.get(js_string!("lastChild"), cx)?;
        if last.is_object() {
            append(&copy.clone().into(), &[clone_node(&last, &[], cx)?], cx)?;
        }
    }
    Ok(copy.into())
}
fn make(_: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    Ok(create(&arg(args), cx).into())
}
fn fragment(_: &JsValue, _: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let n = create("#document-fragment", cx);
    n.set(js_string!("nodeType"), 11, true, cx)?;
    Ok(n.into())
}
pub(super) fn create(name: &str, cx: &mut Context) -> JsObject {
    let f = NativeFunction::from_fn_ptr;
    let style = visibility::inline("", cx);
    let children = JsArray::from_iter(std::iter::empty::<JsValue>(), cx);
    let upper = js_string!(name.to_ascii_uppercase());
    let cl_getter = FunctionObjectBuilder::new(cx.realm(), f(class_list)).build();
    ObjectInitializer::new(cx)
        .property(js_string!("nodeName"), upper.clone(), Attribute::all())
        .property(js_string!("tagName"), upper, Attribute::all())
        .property(js_string!("nodeType"), 1, Attribute::all())
        .property(js_string!("childNodes"), children, Attribute::all())
        .property(js_string!("style"), style, Attribute::all())
        .property(js_string!("parentNode"), JsValue::null(), Attribute::all())
        .property(js_string!("firstChild"), JsValue::null(), Attribute::all())
        .property(js_string!("lastChild"), JsValue::null(), Attribute::all())
        .property(js_string!("innerHTML"), js_string!(""), Attribute::all())
        .accessor(js_string!("classList"), Some(cl_getter), None, Attribute::all())
        .function(f(append), js_string!("appendChild"), 1)
        .function(f(remove), js_string!("removeChild"), 1)
        .function(f(listen), js_string!("addEventListener"), 2)
        .function(f(remove_listener), js_string!("removeEventListener"), 2)
        .function(f(set_attr), js_string!("setAttribute"), 2)
        .function(f(get_attr), js_string!("getAttribute"), 1)
        .function(f(remove_attr), js_string!("removeAttribute"), 1)
        .function(f(has_attr), js_string!("hasAttribute"), 1)
        .function(f(super::el_one), js_string!("querySelector"), 1)
        .function(f(super::el_many), js_string!("querySelectorAll"), 1)
        .function(f(clone_node), js_string!("cloneNode"), 1)
        .build()
}

fn remove_listener(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let o = node(this)?;
    let key = js_string!(format!("__events_{}", arg(args)));
    if let Some(a) = o.get(key.clone(), cx)?.as_object() {
        let a = JsArray::from_object(a)?;
        let keep = JsArray::new(cx)?;
        for i in 0..a.length(cx)?.min(64) {
            let cb = a.get(i as u32, cx)?;
            if Some(&cb) != args.get(1) {
                keep.push(cb, cx)?;
            }
        }
        o.set(key, keep, true, cx)?;
    }
    Ok(JsValue::undefined())
}
use std::time::{Duration, Instant};
pub(super) struct Timer {
    id: u32,
    due: Instant,
    repeat: Option<Duration>,
    cb: JsObject,
}
fn schedule(args: &[JsValue], repeat: bool) -> JsResult<JsValue> {
    let cb = args.first().and_then(JsValue::as_callable).ok_or_else(|| fail("Expected timer callback"))?;
    let ms = args.get(1).and_then(JsValue::as_number).unwrap_or_default().clamp(0., 86_400_000.) as u64;
    let delay = Duration::from_millis(if repeat { ms.max(100) } else { ms });
    STATE.with_borrow_mut(|s| {
        if s.timers.len() >= 64 {
            return Err(fail("Timer limit"));
        }
        s.timer_id = s.timer_id.checked_add(1).ok_or_else(|| fail("Timer id limit"))?;
        s.timers.push(Timer { id: s.timer_id, due: Instant::now() + delay, repeat: repeat.then_some(delay), cb });
        Ok(s.timer_id.into())
    })
}
fn cancel(_: &JsValue, args: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    if let Some(n) = args.first().and_then(JsValue::as_number) {
        STATE.with_borrow_mut(|s| s.timers.retain(|t| f64::from(t.id) != n));
    }
    Ok(JsValue::undefined())
}
pub(super) fn delay(timers: &[Timer]) -> Option<u64> {
    timers.iter().map(|t| t.due.saturating_duration_since(Instant::now()).as_millis() as u64).min()
}
pub(super) fn run_due(cx: &mut Context) -> JsResult<()> {
    for _ in 0..64 {
        let cb = STATE.with_borrow_mut(|s| {
            let i = s.timers.iter().position(|t| t.due <= Instant::now())?;
            let timer = s.timers.get_mut(i)?;
            if let Some(d) = timer.repeat {
                timer.due = Instant::now() + d;
                Some(timer.cb.clone())
            } else {
                Some(s.timers.remove(i).cb)
            }
        });
        let Some(cb) = cb else { return Ok(()) };
        settle(cb.call(&JsValue::undefined(), &[], cx)?, cx)?;
    }
    Ok(())
}

fn html_document(_: &JsValue, _: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let body = create("body", cx);
    Ok(ObjectInitializer::new(cx).property(js_string!("body"), body, Attribute::all()).build().into())
}
pub(super) fn install(cx: &mut Context) -> JsResult<JsObject> {
    let html = create("html", cx);
    let body = create("body", cx);
    let head = create("head", cx);
    let location = ObjectInitializer::new(cx)
        .function(NativeFunction::from_fn_ptr(|_, _, _| Err(fail("location.reload is unavailable"))), js_string!("reload"), 0)
        .property(js_string!("href"), js_string!("plugin:/index.html"), Attribute::all())
        .build();
    cx.register_global_property(js_string!("location"), location, Attribute::all())?;
    let f = NativeFunction::from_fn_ptr;
    cx.register_global_builtin_callable(js_string!("removeEventListener"), 2, f(remove_listener))?;
    cx.register_global_builtin_callable(js_string!("setTimeout"), 2, f(|_, a, _| schedule(a, false)))?;
    cx.register_global_builtin_callable(js_string!("setInterval"), 2, f(|_, a, _| schedule(a, true)))?;
    for k in ["clearInterval", "clearTimeout"] {
        cx.register_global_builtin_callable(js_string!(k), 1, f(cancel))?;
    }
    let implementation = ObjectInitializer::new(cx).function(f(html_document), js_string!("createHTMLDocument"), 1).build();
    let doc = ObjectInitializer::new(cx)
        .property(js_string!("implementation"), implementation, Attribute::all())
        .property(js_string!("nodeType"), 9, Attribute::all())
        .property(js_string!("documentElement"), html, Attribute::all())
        .property(js_string!("readyState"), js_string!("loading"), Attribute::all())
        .property(js_string!("body"), body, Attribute::all())
        .property(js_string!("head"), head, Attribute::all())
        .function(f(make), js_string!("createElement"), 1)
        .function(f(fragment), js_string!("createDocumentFragment"), 0)
        .function(f(by_id), js_string!("getElementById"), 1)
        .function(f(one), js_string!("querySelector"), 1)
        .function(f(many), js_string!("querySelectorAll"), 1)
        .function(f(listen), js_string!("addEventListener"), 2)
        .function(f(remove_listener), js_string!("removeEventListener"), 2)
        .build();
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_and_remove_keep_child_nodes_and_edges_synced() {
        let mut cx = Context::default();
        let parent = create("div", &mut cx);
        let first = create("span", &mut cx);
        let second = create("button", &mut cx);
        append(&parent.clone().into(), &[first.clone().into()], &mut cx).unwrap();
        append(&parent.clone().into(), &[second.clone().into()], &mut cx).unwrap();
        let children = JsArray::from_object(parent.get(js_string!("childNodes"), &mut cx).unwrap().as_object().unwrap()).unwrap();
        assert_eq!(children.length(&mut cx).unwrap(), 2);
        assert_eq!(parent.get(js_string!("firstChild"), &mut cx).unwrap().as_object(), Some(first.clone()));
        assert_eq!(parent.get(js_string!("lastChild"), &mut cx).unwrap().as_object(), Some(second.clone()));

        remove(&parent.clone().into(), &[first.clone().into()], &mut cx).unwrap();
        let children = JsArray::from_object(parent.get(js_string!("childNodes"), &mut cx).unwrap().as_object().unwrap()).unwrap();
        assert_eq!(children.length(&mut cx).unwrap(), 1);
        assert_eq!(parent.get(js_string!("firstChild"), &mut cx).unwrap().as_object(), Some(second.clone()));
        assert_eq!(parent.get(js_string!("lastChild"), &mut cx).unwrap().as_object(), Some(second));
        assert!(first.get(js_string!("parentNode"), &mut cx).unwrap().is_null());
    }

    #[test]
    fn class_list_and_attributes_stay_synced_with_dom() {
        scoped(|| {
            let mut cx = Context::default();
            let doc = install(&mut cx).unwrap();
            let win = cx.global_object();
            win.set(js_string!("document"), doc, true, &mut cx).unwrap();
            let el = create("button", &mut cx);
            el.set(js_string!("className"), js_string!("base"), true, &mut cx).unwrap();
            win.set(js_string!("btn"), el.clone(), true, &mut cx).unwrap();
            let check = cx
                .eval(Source::from_bytes(
                    b"
                    btn.classList.add('hot', 'wide');
                    btn.classList.remove('base');
                    btn.classList.replace('wide', 'narrow');
                    btn.setAttribute('data-cmd', 'blur');
                    btn.setAttribute('style', 'display:none');
                    btn.hasAttribute('data-cmd')
                        && btn.getAttribute('data-cmd') === 'blur'
                        && btn.classList.contains('hot')
                        && btn.classList.contains('narrow')
                        && btn.classList.length === 2
                        && btn.classList.item(1) === 'narrow'
                        && btn.style.display === 'none'
                ",
                ))
                .unwrap();
            assert!(check.to_boolean());
            assert_eq!(string(&el.get(js_string!("className"), &mut cx).unwrap()), "hot narrow");
            cx.eval(Source::from_bytes(b"btn.removeAttribute('data-cmd'); btn.removeAttribute('style'); btn.classList.remove('hot', 'narrow');")).unwrap();
            assert_eq!(string(&el.get(js_string!("className"), &mut cx).unwrap()), "");
            assert!(read_attr(&el, "data-cmd", &mut cx).unwrap().is_none());
            assert!(read_attr(&el, "class", &mut cx).unwrap().is_none());
            Ok(())
        })
        .unwrap();
    }
}
