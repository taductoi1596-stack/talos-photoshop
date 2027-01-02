//! Small UXP cache backed by Windows Credential Manager. Only enabled for an
//! explicitly reopened panel. The credential target is never a script argument.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use boa_engine::object::builtins::{JsArrayBuffer, JsTypedArray, JsUint8Array};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const LIMIT: usize = 2304;
const DENIED: &str = "secureStorage permission required";
type Values = BTreeMap<String, String>;

pub(super) fn scope(root: &Path, manifest: &str) -> Result<String, String> {
    let dir = root.canonicalize().map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    hash.update(dir.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(manifest.as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

fn entry(scope: &str) -> JsResult<keyring::Entry> {
    keyring::Entry::new("PhotoCraft.UXP.v1", scope).map_err(|_| fail("Cannot open plug-in credential cache"))
}

fn load(vault: &keyring::Entry) -> JsResult<Values> {
    match vault.get_secret() {
        Ok(bytes) if bytes.len() <= LIMIT => serde_json::from_slice(&bytes).map_err(|_| fail("Invalid plug-in cache")),
        Err(keyring::Error::NoEntry) => Ok(Values::new()),
        _ => Err(fail("Cannot read plug-in credential cache")),
    }
}

fn save(vault: &keyring::Entry, map: &Values) -> JsResult<()> {
    if map.is_empty() {
        return vault.delete_credential().map_err(|_| fail("Cannot remove plug-in cache"));
    }
    let bytes = serde_json::to_vec(map).map_err(|_| fail("Invalid plug-in data"))?;
    if bytes.len() > LIMIT {
        return Err(fail("Plug-in credential quota exceeded"));
    }
    vault.set_secret(&bytes).map_err(|_| fail("Cannot save plug-in cache"))
}

fn bytes(v: &JsValue, cx: &mut Context) -> JsResult<Vec<u8>> {
    if let Some(s) = v.as_string() {
        let raw = s.to_std_string_escaped().into_bytes();
        if raw.len() > LIMIT {
            return Err(fail("Value too large"));
        }
        return Ok(raw);
    }
    let obj = v.as_object().ok_or_else(|| fail("Expected a string or buffer"))?;
    let (buffer, offset, size) = if let Ok(view) = JsTypedArray::from_object(obj.clone()) {
        let buf = view.buffer(cx)?.as_object().ok_or_else(|| fail("Invalid buffer"))?;
        (JsArrayBuffer::from_object(buf)?, view.byte_offset(cx)?, view.byte_length(cx)?)
    } else {
        let buf = JsArrayBuffer::from_object(obj)?;
        let n = buf.byte_length();
        (buf, 0, n)
    };
    if size > LIMIT {
        return Err(fail("Value too large"));
    }
    let data = buffer.data().ok_or_else(|| fail("Detached buffer"))?;
    Ok(data.get(offset..offset.saturating_add(size)).ok_or_else(|| fail("Invalid buffer range"))?.to_vec())
}

fn invoke(op: &str, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let id = STATE
        .with_borrow_mut(|s| {
            if s.storage_id.is_none() {
                s.blocked = Some(DENIED.into())
            }
            s.storage_id.clone()
        })
        .ok_or_else(|| fail(DENIED))?;
    let vault = entry(&id)?;
    let key = arg(args);
    if op != "clear" && (key.is_empty() || key.len() > 128) {
        return Err(fail("Invalid storage key"));
    }
    let mut map = load(&vault)?;
    match op {
        "get" => {
            let data = map.get(&key).ok_or_else(|| fail("No such key"))?;
            let data = STANDARD.decode(data).map_err(|_| fail("Invalid cache value"))?;
            return Ok(JsUint8Array::from_iter(data, cx)?.into());
        }
        "set" => {
            let data = bytes(args.get(1).ok_or_else(|| fail("Missing value"))?, cx)?;
            if data.is_empty() || data.len() > LIMIT {
                return Err(fail("Empty or oversized value"));
            }
            map.insert(key, STANDARD.encode(data));
        }
        "remove" => {
            map.remove(&key).ok_or_else(|| fail("No such key"))?;
        }
        "clear" => {
            if map.is_empty() {
                return Ok(JsValue::undefined());
            }
            map.clear();
        }
        _ => return Err(fail("Unknown storage operation")),
    }
    save(&vault, &map)?;
    Ok(JsValue::undefined())
}

fn promise(op: &str, args: &[JsValue], cx: &mut Context) -> JsResult<JsValue> {
    let result = invoke(op, args, cx);
    Ok(match result {
        Ok(v) => JsPromise::resolve(v, cx)?,
        Err(e) => JsPromise::reject(e, cx)?,
    }
    .into())
}

pub(super) fn install(cx: &mut Context) -> JsObject {
    let f = NativeFunction::from_fn_ptr;
    ObjectInitializer::new(cx)
        .function(f(|_, a, c| promise("set", a, c)), js_string!("setItem"), 2)
        .function(f(|_, a, c| promise("get", a, c)), js_string!("getItem"), 1)
        .function(f(|_, a, c| promise("remove", a, c)), js_string!("removeItem"), 1)
        .function(f(|_, a, c| promise("clear", a, c)), js_string!("clear"), 0)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn denied_by_default_and_typed_arrays_preserve_bytes() {
        scoped(|| {
            let mut cx = Context::default();
            assert!(invoke("get", &[js_string!("test").into()], &mut cx).is_err());
            assert!(STATE.with_borrow(|s| s.blocked.is_some()));
            let a = JsUint8Array::from_iter([0, 1, 255], &mut cx).unwrap();
            assert_eq!(bytes(&a.into(), &mut cx).unwrap(), [0, 1, 255]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn windows_cache_round_trip_in_a_disposable_namespace() {
        scoped(|| {
            let mut cx = Context::default();
            let name = format!("unit-test-{}-{:?}", std::process::id(), std::time::SystemTime::now());
            let id = scope(Path::new("."), &name).unwrap();
            let other = scope(Path::new("."), &format!("{name}-other")).unwrap();
            let vault = entry(&id).unwrap();
            match vault.get_secret() {
                Err(keyring::Error::NoEntry) => {}
                Err(keyring::Error::PlatformFailure(_) | keyring::Error::NoStorageAccess(_)) => {
                    // Restricted sandboxes and headless CI containers may block OS Credential Manager.
                    return Ok(());
                }
                other => panic!("unexpected initial credential state: {other:?}"),
            }
            STATE.with_borrow_mut(|s| s.storage_id = Some(id));
            let key = js_string!("setting").into();
            let args = [key, js_string!("Mẫu").into()];
            invoke("set", &args, &mut cx).unwrap();
            let data = invoke("get", &args, &mut cx);
            invoke("clear", &[], &mut cx).unwrap();
            invoke("clear", &[], &mut cx).unwrap();
            assert_eq!(bytes(&data.unwrap(), &mut cx).unwrap(), "Mẫu".as_bytes());
            assert!(load(&entry(&other).unwrap()).unwrap().is_empty());
            assert!(matches!(vault.get_secret(), Err(keyring::Error::NoEntry)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn utf8_limit_counts_encoded_bytes_not_utf16_units() {
        let mut cx = Context::default();
        let wide = "á".repeat(1500);
        assert!(wide.encode_utf16().count() <= LIMIT);
        assert!(wide.len() > LIMIT);
        assert!(bytes(&js_string!(wide).into(), &mut cx).is_err());
    }
}
