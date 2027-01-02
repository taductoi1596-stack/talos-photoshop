//! Local CommonJS and read-only UXP storage. No resolution outside the package.
use super::*;
use boa_engine::{JsString, object::FunctionObjectBuilder};
use talos_photoshop_plugins::uxp::relative;

fn path(base: &str, name: &str) -> JsResult<String> {
    if name.len() > 1024 || name.starts_with('/') {
        return Err(fail("Invalid module path"));
    }
    let mut parts: Vec<_> = base.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for part in name.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop().ok_or_else(|| fail("Path escapes plug-in folder"))?;
            }
            _ => parts.push(part),
        }
    }
    let result = parts.join("/");
    if !relative(&result) {
        return Err(fail("Invalid package path"));
    }
    Ok(result)
}

fn read(name: &str, limit: u64) -> JsResult<String> {
    let pkg = STATE.with_borrow(|s| s.package.clone()).ok_or_else(|| fail("Package unavailable"))?;
    pkg.read(name, limit).map_err(fail)
}

pub(super) fn local(base: &str, name: &str, cx: &mut Context) -> JsResult<JsValue> {
    let mut name = path(base, name)?;
    if !name.ends_with(".js") && !name.ends_with(".json") {
        name.push_str(".js");
    }
    if let Some(module) = STATE.with_borrow(|s| s.modules.get(&name).cloned()) {
        return module.get(js_string!("exports"), cx);
    }
    if STATE.with_borrow(|s| s.modules.len() >= 128) {
        return Err(fail("Module count limit"));
    }
    let src = read(&name, 8 * 1024 * 1024)?;
    if STATE.with_borrow_mut(|s| {
        s.module_bytes = s.module_bytes.saturating_add(src.len());
        s.module_bytes > 32 * 1024 * 1024
    }) {
        return Err(fail("Module byte limit"));
    }
    let exports = if name.ends_with(".json") {
        let value = serde_json::from_str(&src).map_err(|e| fail(e.to_string()))?;
        JsValue::from_json(&value, cx)?
    } else {
        JsObject::with_object_proto(cx.intrinsics()).into()
    };
    let module = ObjectInitializer::new(cx).property(js_string!("exports"), exports.clone(), Attribute::all()).build();
    STATE.with_borrow_mut(|s| s.modules.insert(name.clone(), module.clone()));
    if name.ends_with(".js") {
        let base = name.rsplit_once('/').map_or("", |(d, _)| d);
        let req = NativeFunction::from_copy_closure_with_captures(
            |_, args, base: &JsString, cx| require_at(&base.to_std_string_escaped(), args, cx),
            js_string!(base),
        );
        let func = FunctionObjectBuilder::new(cx.realm(), req).length(1).build();
        let make = cx.intrinsics().constructors().function().constructor();
        let params = [js_string!("require").into(), js_string!("module").into(), js_string!("exports").into(), js_string!(src).into()];
        let eval = make.construct(&params, None, cx).and_then(|body| body.call(&exports, &[func.into(), module.clone().into(), exports.clone()], cx));
        if let Err(e) = eval {
            STATE.with_borrow_mut(|s| s.modules.remove(&name));
            return Err(fail(format!("{name}: {e}")));
        }
    }
    module.get(js_string!("exports"), cx)
}

pub(super) fn storage(cx: &mut Context) -> JsObject {
    let secure = secure::install(cx);
    let fs = files::install(cx);
    let formats = ObjectInitializer::new(cx).property(js_string!("utf8"), js_string!("utf8"), Attribute::empty()).build();
    ObjectInitializer::new(cx)
        .property(js_string!("localFileSystem"), fs, Attribute::all())
        .property(js_string!("formats"), formats, Attribute::empty())
        .property(js_string!("secureStorage"), secure, Attribute::all())
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolve_only_inside_package() {
        assert_eq!(path("lib", "./a.js").unwrap(), "lib/a.js");
        assert_eq!(path("lib", "../config.json").unwrap(), "config.json");
        for s in ["../../other", "/share", "..\\secret", "C:/Users", "//host/s"] {
            assert!(path("lib", s).is_err());
        }
    }
}
