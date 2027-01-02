//! Small in-memory DOM surface for UXP scripts. No navigation or native access.
use super::*;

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
fn attr_name(args: &[JsValue]) -> JsResult<String> {
    let key = arg(args);
    if key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(fail("Invalid attribute"));
    }
    Ok(if key == "class" { "className".into() } else { key })
}
fn set_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let k = attr_name(args)?;
    let value = args.get(1).cloned().unwrap_or_else(JsValue::null);
    node(this)?.set(js_string!(k), value, true, cx)?;
    Ok(JsValue::undefined())
}
fn get_attr(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let v = node(this)?.get(js_string!(attr_name(args)?), cx)?;
    Ok(if v.is_undefined() { JsValue::null() } else { v })
}
fn clone_node(this: &JsValue, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let original = node(this)?;
    let name = string(&original.get(js_string!("nodeName"), cx)?);
    let copy = create(&name, cx);
    for key in ["className", "value", "id", "checked", "type", "selected", "name", "textContent", "innerHTML", "defaultValue"] {
        let val = original.get(js_string!(key), cx)?;
        copy.set(js_string!(key), val, true, cx)?;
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
    let style = JsObject::with_object_proto(cx.intrinsics());
    let children = JsArray::from_iter(std::iter::empty::<JsValue>(), cx);
    let upper = js_string!(name.to_ascii_uppercase());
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
        .function(f(append), js_string!("appendChild"), 1)
        .function(f(remove), js_string!("removeChild"), 1)
        .function(f(listen), js_string!("addEventListener"), 2)
        .function(f(remove_listener), js_string!("removeEventListener"), 2)
        .function(f(set_attr), js_string!("setAttribute"), 2)
        .function(f(get_attr), js_string!("getAttribute"), 1)
        .function(f(set_attr), js_string!("removeAttribute"), 1)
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
}
