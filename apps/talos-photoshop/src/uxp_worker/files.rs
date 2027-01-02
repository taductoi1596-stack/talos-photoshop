//! Session-local UXP file handles. The worker cannot select a host path or
//! launch an external application. Only the host can offer a script transfer.
use super::*;
use boa_engine::JsString;
use std::{collections::BTreeMap, rc::Rc};

const LIMIT: usize = 96 * 1024 * 1024;
const TOTAL: usize = 128 * 1024 * 1024;
const PLUGIN: &str = "plugin:/";
const DATA: &str = "plugin-data:/";
const TEMP: &str = "plugin-temp:/";

#[derive(Default)]
pub(super) struct Files {
    contents: BTreeMap<String, Rc<String>>,
    handles: Vec<(String, JsObject)>,
    tokens: BTreeMap<String, String>,
    session: String,
    pending: Option<(String, Rc<String>)>,
    mixed: bool,
}

fn location(url: &str) -> JsResult<(&str, &str)> {
    for root in [PLUGIN, DATA, TEMP] {
        if let Some(path) = url.strip_prefix(root)
            && (path.is_empty() || talos_photoshop_plugins::uxp::relative(path))
        {
            return Ok((root, path));
        }
    }
    Err(fail("Only local UXP session URLs are supported"))
}

fn child(root: &str, name: &str) -> JsResult<String> {
    if !talos_photoshop_plugins::uxp::relative(name) {
        return Err(fail("Invalid session file name"));
    }
    let path = format!("{}{name}", if root.ends_with('/') { root.to_owned() } else { format!("{root}/") });
    location(&path)?;
    Ok(path)
}
fn is_file(url: &str) -> bool {
    STATE.with_borrow(|s| {
        s.files.contents.contains_key(url) || url.strip_prefix(PLUGIN).is_some_and(|name| s.package.as_ref().is_some_and(|p| p.contains(name)))
    })
}
fn read(url: &str) -> JsResult<Rc<String>> {
    let (root, path) = location(url)?;
    if let Some(v) = STATE.with_borrow(|s| s.files.contents.get(url).cloned()) {
        return Ok(v);
    }
    if root != PLUGIN {
        return Err(fail("No such session file"));
    }
    let pkg = STATE.with_borrow(|s| s.package.clone()).ok_or_else(|| fail("Package unavailable"))?;
    Ok(Rc::new(pkg.read_verbatim(path, LIMIT as u64).map_err(fail)?))
}
fn put(url: &str, text: String, append: bool) -> JsResult<usize> {
    if location(url)?.0 == PLUGIN {
        return Err(fail("Package is read-only"));
    }
    let written = text.len();
    STATE.with_borrow_mut(|s| {
        let files = &mut s.files.contents;
        if !files.contains_key(url) && files.len() >= 128 {
            return Err(fail("Session file count limit"));
        }
        let old = files.get(url).filter(|_| append);
        let size = written.saturating_add(old.map_or(0, |v| v.len()));
        let total = files.iter().filter(|(key, _)| *key != url).fold(size, |n, (_, v)| n.saturating_add(v.len()));
        if size > LIMIT || total > TOTAL {
            return Err(fail("Session file byte limit"));
        }
        let value = if let Some(v) = old { format!("{v}{text}") } else { text };
        files.insert(url.to_owned(), Rc::new(value));
        Ok(written)
    })
}
fn flag(args: &[JsValue], name: &str, cx: &mut Context) -> JsResult<bool> {
    match args.get(1).and_then(JsValue::as_object) {
        Some(o) => Ok(o.get(js_string!(name), cx)?.to_boolean()),
        None => Ok(false),
    }
}
fn async_result(value: JsResult<JsValue>, cx: &mut Context) -> JsResult<JsValue> {
    Ok(match value {
        Ok(v) => JsPromise::resolve(v, cx)?,
        Err(e) => JsPromise::reject(e, cx)?,
    }
    .into())
}
fn entry(url: &str, create: bool, overwrite: bool, cx: &mut Context) -> JsResult<JsValue> {
    let (root, path) = location(url)?;
    let folder = path.is_empty() || (root == PLUGIN && STATE.with_borrow(|s| s.package.as_ref().is_some_and(|p| p.is_folder(path))));
    if create {
        if folder || (!overwrite && is_file(url)) {
            return Err(fail("This file already exists"));
        }
        put(url, String::new(), false)?;
    } else if !folder && !is_file(url) {
        return Err(fail("Missing session file"));
    }
    if let Some(obj) = STATE.with_borrow(|s| s.files.handles.iter().find(|(k, _)| k == url).map(|(_, v)| v.clone())) {
        return Ok(obj.into());
    }
    if STATE.with_borrow(|s| s.files.handles.len() >= 384) {
        return Err(fail("Session handle limit"));
    }
    let key = js_string!(url);
    let mut obj = ObjectInitializer::new(cx);
    obj.property(js_string!("name"), js_string!(path.rsplit('/').next().unwrap_or("")), Attribute::empty())
        .property(js_string!("nativePath"), key.clone(), Attribute::empty())
        .property(js_string!("url"), key.clone(), Attribute::empty())
        .property(js_string!("isFolder"), folder, Attribute::empty())
        .property(js_string!("isFile"), !folder, Attribute::empty());
    if folder {
        let open = NativeFunction::from_copy_closure_with_captures(
            |_, a, p: &JsString, c| {
                let r = child(&p.to_std_string_escaped(), &arg(a)).and_then(|n| entry(&n, false, false, c));
                async_result(r, c)
            },
            key.clone(),
        );
        let new = NativeFunction::from_copy_closure_with_captures(
            |_, a, p: &JsString, c| {
                let overwrite = flag(a, "overwrite", c)?;
                let r = child(&p.to_std_string_escaped(), &arg(a)).and_then(|n| entry(&n, true, overwrite, c));
                async_result(r, c)
            },
            key.clone(),
        );
        obj.function(open, js_string!("getEntry"), 1).function(new, js_string!("createFile"), 2);
    } else {
        let get = NativeFunction::from_copy_closure_with_captures(
            |_, _, p: &JsString, c| {
                let r = read(&p.to_std_string_escaped()).map(|v| js_string!(v.as_str()).into());
                async_result(r, c)
            },
            key.clone(),
        );
        let write = NativeFunction::from_copy_closure_with_captures(
            |_, a, p: &JsString, c| {
                let append = flag(a, "append", c)?;
                let r = a
                    .first()
                    .and_then(JsValue::as_string)
                    .filter(|s| s.len() <= LIMIT)
                    .ok_or_else(|| fail("Expected bounded text"))
                    .and_then(|s| put(&p.to_std_string_escaped(), s.to_std_string_escaped(), append))
                    .map(|count| JsValue::from(count as f64));
                async_result(r, c)
            },
            key.clone(),
        );
        let remove = NativeFunction::from_copy_closure_with_captures(
            |_, _, p: &JsString, c| {
                let result = STATE
                    .with_borrow_mut(|s| s.files.contents.remove(&p.to_std_string_escaped()))
                    .map(|_| JsValue::undefined())
                    .ok_or_else(|| fail("File cannot be removed"));
                async_result(result, c)
            },
            key,
        );
        obj.function(get, js_string!("read"), 0).function(write, js_string!("write"), 2).function(remove, js_string!("delete"), 0);
    }
    let obj = obj.build();
    STATE.with_borrow_mut(|s| s.files.handles.push((url.to_owned(), obj.clone())));
    Ok(obj.into())
}
fn identify(a: &[JsValue]) -> JsResult<String> {
    let handle = a.first().and_then(JsValue::as_object).ok_or_else(|| fail("Expected session entry"))?;
    STATE
        .with_borrow(|s| s.files.handles.iter().find(|(_, obj)| JsObject::equals(obj, &handle)).map(|(path, _)| path.clone()))
        .ok_or_else(|| fail("Unknown entry"))
}
fn token(_: &JsValue, args: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    let path = identify(args)?;
    STATE.with_borrow_mut(|s| {
        let fs = &mut s.files;
        if fs.session.is_empty() {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            fs.session = format!("uxp-{}-{stamp}", std::process::id());
        }
        if let Some((k, _)) = fs.tokens.iter().find(|(_, v)| **v == path) {
            return Ok(js_string!(k.as_str()).into());
        }
        let key = format!("{}-{}", fs.session, fs.tokens.len());
        fs.tokens.insert(key.clone(), path);
        Ok(js_string!(key).into())
    })
}
fn resolve(key: &str) -> JsResult<String> {
    if let Some(url) = STATE.with_borrow(|s| s.files.tokens.get(key).cloned()) {
        return Ok(url);
    }
    // A folder's nativePath is a virtual URL. A Windows panel can append
    // either path separator. Never reinterpret an OS path as a package path.
    if key.len() > 1050 {
        return Err(fail("Invalid session path"));
    }
    let key = key.replace('\\', "/");
    for root in [PLUGIN, DATA, TEMP] {
        if let Some(suffix) = key.strip_prefix(root) {
            let name = suffix.strip_prefix('/').unwrap_or(suffix);
            let path = format!("{root}{name}");
            location(&path)?;
            return Ok(path);
        }
    }
    Err(fail("Expected session token or local UXP URL"))
}
pub(super) fn install(cx: &mut Context) -> JsObject {
    let f = NativeFunction::from_fn_ptr;
    ObjectInitializer::new(cx)
        .function(f(|_, _, c| async_result(entry(PLUGIN, false, false, c), c)), js_string!("getPluginFolder"), 0)
        .function(f(|_, _, c| async_result(entry(DATA, false, false, c), c)), js_string!("getDataFolder"), 0)
        .function(f(|_, _, c| async_result(entry(TEMP, false, false, c), c)), js_string!("getTemporaryFolder"), 0)
        .function(f(|_, a, c| async_result(entry(&arg(a), false, false, c), c)), js_string!("getEntryWithUrl"), 1)
        .function(f(|_, a, c| async_result(resolve(&arg(a)).and_then(|u| entry(&u, false, false, c)), c)), js_string!("getEntryForSessionToken"), 1)
        .function(f(|_, a, _| Ok(js_string!(identify(a)?).into())), js_string!("getNativePath"), 1)
        .function(f(token), js_string!("createSessionToken"), 1)
        .build()
}

pub(super) fn reset() {
    STATE.with_borrow_mut(|s| {
        s.files.pending = None;
        s.files.mixed = false
    });
}
pub(super) fn prepare(array: &[Value]) -> JsResult<bool> {
    let script = array.iter().find(|v| matches!(v["_obj"].as_str(), Some("AdobeScriptAutomation Scripts" | "runJavaScript")));
    let mixed = STATE.with_borrow_mut(|s| {
        if (script.is_some() && (array.len() != 1 || !s.actions.is_empty())) || s.files.pending.is_some() {
            s.files.mixed = true;
            s.files.pending = None;
            s.actions.clear();
        }
        s.files.mixed
    });
    if mixed {
        return Err(fail("Cannot combine script requests and other actions"));
    }
    let Some(desc) = script else { return Ok(false) };
    if !STATE.with_borrow(|s| s.clicking && !s.doc.is_null() && s.blocked.is_none()) {
        return Err(fail("Click a control with an open document first"));
    }
    let value = &desc["javaScript"];
    let path =
        value["_path"].as_str().or_else(|| value["nativePath"].as_str()).or_else(|| value.as_str()).ok_or_else(|| fail("Expected a local script entry"))?;
    if value.get("_kind").is_some_and(|k| k != "local") {
        return Err(fail("Expected local script"));
    }
    let url = resolve(path)?;
    let filename = url.rsplit('/').next().unwrap_or_default();
    if !filename.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("jsx") || e.eq_ignore_ascii_case("jsxbin")) {
        return Err(fail("Expected JSX or JSXBIN file"));
    }
    let source = read(&url)?;
    if source.is_empty() || source.len() > LIMIT || source.contains('\0') {
        return Err(fail("Invalid script data"));
    }
    STATE.with_borrow_mut(|s| s.files.pending = Some((filename.to_owned(), source)));
    Ok(true)
}
pub(super) fn take() -> Option<(String, Rc<String>)> {
    STATE.with_borrow_mut(|s| {
        let item = s.files.pending.take();
        if s.blocked.is_some() || s.files.mixed || !s.actions.is_empty() { None } else { item }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_and_host_paths_cannot_be_written() {
        scoped(|| {
            for bad in ["../private.jsx", "C:/file", "/script", "path\\script", "./a/../b", "a//b"] {
                assert!(child(TEMP, bad).is_err(), "{bad}");
            }
            assert!(put("plugin:/script.jsx", "test".into(), false).is_err());
            assert!(resolve("file:/other").is_err());
            assert!(resolve(r"C:\folder\test.jsx").is_err());
            assert!(resolve(r"plugin:/folder\..\test.jsx").is_err());
            assert_eq!(resolve(r"plugin:/\jsx\demo.jsx").unwrap(), "plugin:/jsx/demo.jsx");
            assert_eq!(resolve("plugin-temp://demo.jsx").unwrap(), "plugin-temp:/demo.jsx");
            for i in 0..128 {
                put(&format!("{TEMP}{i}"), String::new(), false).unwrap();
            }
            assert!(put("plugin-data:/extra", "more".into(), true).is_err());
            let file = "plugin-temp:/0";
            put(file, "abc".into(), false).unwrap();
            put(file, "đ".into(), true).unwrap();
            assert_eq!(read(file).unwrap().as_str(), "abcđ");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn entry_identity_and_tokens_expire_with_the_panel() {
        let mut id = String::new();
        scoped(|| {
            let mut cx = Context::default();
            let handle = entry("plugin-data:/panel.jsx", true, false, &mut cx).unwrap();
            assert!(entry("plugin-data:/panel.jsx", true, false, &mut cx).is_err());
            let fake = JsValue::from_json(&json!({"url":"plugin-data:/panel.jsx"}), &mut cx).unwrap();
            assert!(identify(&[fake]).is_err());
            id = string(&token(&JsValue::undefined(), &[handle], &mut cx).unwrap());
            assert_eq!(resolve(&id).unwrap(), "plugin-data:/panel.jsx");
            Ok(())
        })
        .unwrap();
        assert!(resolve(&id).is_err());
        assert!(read("plugin-data:/panel.jsx").is_err());
    }

    #[test]
    fn script_requests_are_isolated_and_capture_bytes_before_deletion() {
        scoped(|| {
            let path = "plugin-temp:/Demo.jsxbin";
            let text = "@JSXBIN@TEST\r\n";
            let descriptor = json!({"_obj":"AdobeScriptAutomation Scripts","javaScript":{"_kind":"local","_path":path}});
            let request = std::slice::from_ref(&descriptor);
            put(path, text.into(), false).unwrap();
            assert!(prepare(request).is_err());
            STATE.with_borrow_mut(|s| s.clicking = true);
            assert!(prepare(request).is_err());
            STATE.with_borrow_mut(|s| s.doc = json!({"id":1}));
            assert!(prepare(request).unwrap());
            STATE.with_borrow_mut(|s| s.files.contents.clear());
            let (name, source) = take().unwrap();
            assert_eq!(name, "Demo.jsxbin");
            assert_eq!(source.as_str(), text);
            assert!(take().is_none());
            put(path, text.into(), false).unwrap();
            let edit = json!({"_obj":"invert"});
            assert!(prepare(&[edit.clone(), descriptor.clone()]).is_err());
            assert!(take().is_none());
            reset();
            STATE.with_borrow_mut(|s| s.actions.push(edit.clone()));
            assert!(prepare(request).is_err());
            assert!(STATE.with_borrow(|s| s.actions.is_empty()));
            assert!(take().is_none());
            reset();
            assert!(prepare(request).unwrap());
            assert!(prepare(&[edit]).is_err());
            assert!(take().is_none());
            reset();
            assert!(prepare(request).unwrap());
            STATE.with_borrow_mut(|s| s.blocked = Some("denied".into()));
            assert!(take().is_none());
            Ok(())
        })
        .unwrap()
    }
}
