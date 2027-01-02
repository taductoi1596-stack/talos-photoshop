//! Session-local Storage for panel preferences. No host/browser profile or file access.
use super::*;

const LIMIT: usize = 256 * 1024;

fn storage(op: &str, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let as_text = |v: &JsValue, cx: &mut Context| -> JsResult<String> {
        let s = v.to_string(cx)?;
        if s.len() > LIMIT {
            return Err(fail("Local storage quota exceeded"));
        }
        Ok(s.to_std_string_escaped())
    };
    // Conversions can invoke user callbacks. Complete them before borrowing STATE.
    let key = if matches!(op, "get" | "set" | "remove") { as_text(args.first().ok_or_else(|| fail("Missing storage key"))?, cx)? } else { String::new() };
    let value = if op == "set" { as_text(args.get(1).ok_or_else(|| fail("Missing storage value"))?, cx)? } else { String::new() };
    let index = if op == "key" { args.first().ok_or_else(|| fail("Missing index"))?.to_u32(cx)? as usize } else { 0 };
    STATE.with_borrow_mut(|s| {
        let items = &mut s.local;
        let pos = items.iter().position(|(k, _)| k == &key);
        match op {
            "get" => return Ok(pos.and_then(|i| items.get(i)).map_or_else(JsValue::null, |(_, v)| js_string!(v.as_str()).into())),
            "key" => return Ok(items.get(index).map_or_else(JsValue::null, |(k, _)| js_string!(k.as_str()).into())),
            "clear" => items.clear(),
            "remove" => {
                if let Some(i) = pos {
                    items.remove(i);
                }
            }
            "set" => {
                let n = items
                    .iter()
                    .filter(|(k, _)| k != &key)
                    .fold(key.len().saturating_add(value.len()), |n, (k, v)| n.saturating_add(k.len()).saturating_add(v.len()));
                if n > LIMIT || (pos.is_none() && items.len() >= 512) {
                    return Err(fail("Local storage quota exceeded"));
                }
                if let Some((_, v)) = pos.and_then(|i| items.get_mut(i)) {
                    *v = value;
                } else {
                    items.push((key, value))
                }
            }
            _ => return Err(fail("Invalid storage method")),
        }
        Ok(JsValue::undefined())
    })
}

pub(super) fn install(cx: &mut Context) -> JsResult<()> {
    use boa_engine::object::FunctionObjectBuilder;
    let f = NativeFunction::from_fn_ptr;
    let length = FunctionObjectBuilder::new(cx.realm(), f(|_, _, _| Ok(STATE.with_borrow(|s| s.local.len() as u32).into()))).build();
    let obj = ObjectInitializer::new(cx)
        .accessor(js_string!("length"), Some(length), None, Attribute::empty())
        .function(f(|_, a, c| storage("get", a, c)), js_string!("getItem"), 1)
        .function(f(|_, a, c| storage("set", a, c)), js_string!("setItem"), 2)
        .function(f(|_, a, c| storage("remove", a, c)), js_string!("removeItem"), 1)
        .function(f(|_, a, c| storage("clear", a, c)), js_string!("clear"), 0)
        .function(f(|_, a, c| storage("key", a, c)), js_string!("key"), 1)
        .build();
    cx.register_global_property(js_string!("localStorage"), obj, Attribute::empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_are_bounded_and_do_not_cross_worker_sessions() {
        for iteration in 0..2 {
            scoped(|| {
                let mut cx = Context::default();
                install(&mut cx).unwrap();
                let args = [js_string!("theme").into(), js_string!("night").into()];
                assert!(storage("get", &args, &mut cx).unwrap().is_null());
                storage("set", &args, &mut cx).unwrap();
                assert_eq!(string(&storage("get", &args, &mut cx).unwrap()), "night");
                assert_eq!(string(&storage("key", &[0.into()], &mut cx).unwrap()), "theme");
                assert!(storage("set", &[args[0].clone(), js_string!("x".repeat(LIMIT)).into()], &mut cx).is_err());
                if iteration == 1 {
                    storage("remove", &args, &mut cx).unwrap();
                    assert!(storage("get", &args, &mut cx).unwrap().is_null());
                    storage("clear", &[], &mut cx).unwrap();
                }
                Ok(())
            })
            .unwrap();
        }
    }
}
