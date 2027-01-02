//! Minimal cascade for visibility of panel controls, including modal ancestors.
//! CSS stays inside the package. No imports, remote URLs or stylesheet execution.
use super::*;
use std::collections::HashMap;

const PROPS: [&str; 3] = ["display", "visibility", "opacity"];
type Winner = (bool, u8, usize, bool);
type Flags = [Option<Winner>; 3];

#[derive(Default)]
pub(super) struct Sheet {
    rules: HashMap<String, Flags>,
    ordinal: usize,
}

fn apply(flags: &mut Flags, key: &str, val: &str, weight: u8, ordinal: usize) {
    let Some((_, slot)) = PROPS.iter().zip(flags.iter_mut()).find(|(name, _)| key.trim().eq_ignore_ascii_case(name)) else { return };
    let lower = val.trim().to_ascii_lowercase();
    let plain = lower.strip_suffix("!important").unwrap_or(&lower).trim();
    if plain.is_empty() {
        return;
    }
    let hide = match key.trim().to_ascii_lowercase().as_str() {
        "display" => plain == "none",
        "visibility" => matches!(plain, "hidden" | "collapse"),
        "opacity" => plain.trim_end_matches('%').parse::<f32>().is_ok_and(|v| v <= 0.),
        _ => false,
    };
    *slot = (*slot).max(Some((lower.ends_with("!important"), weight, ordinal, hide)));
}

impl Sheet {
    pub(super) fn parse(&mut self, src: &str) -> Result<(), String> {
        let mut rest = src;
        let mut css = String::new();
        while let Some((before, tail)) = rest.split_once("/*") {
            css.push_str(before);
            rest = tail.split_once("*/").map_or("", |(_, after)| after);
        }
        css.push_str(rest);
        for block in css.split('}') {
            let Some((keys, body)) = block.split_once('{') else { continue };
            if body.contains('{') {
                continue;
            }
            let mut values = Vec::new();
            for (key, value) in body.split(';').filter_map(|v| v.split_once(':')) {
                if PROPS.iter().any(|k| key.trim().eq_ignore_ascii_case(k)) && value.len() < 64 {
                    self.ordinal = self.ordinal.saturating_add(1);
                    values.push((key, value, self.ordinal));
                    if values.len() > 32 {
                        return Err("Too many CSS declarations".into());
                    }
                }
            }
            if values.is_empty() {
                continue;
            }
            for key in keys.split(',').map(str::trim) {
                let Some(name) = key.strip_prefix(['.', '#']) else { continue };
                if name.is_empty() || name.len() > 256 || !name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
                    continue;
                }
                if self.rules.len() >= 4096 {
                    return Err("Too many visibility rules".into());
                }
                let flags = self.rules.entry(key.to_owned()).or_default();
                for &(k, v, n) in &values {
                    apply(flags, k, v, if key.starts_with('#') { 2 } else { 1 }, n)
                }
            }
        }
        Ok(())
    }

    fn flags(&self, id: &str, class: &str) -> Flags {
        let mut state = Flags::default();
        for key in std::iter::once(format!("#{id}")).chain(class.split_ascii_whitespace().take(128).map(|s| format!(".{s}"))) {
            if let Some(rule) = self.rules.get(&key) {
                for (a, b) in state.iter_mut().zip(rule) {
                    *a = (*a).max(*b)
                }
            }
        }
        state
    }
}

pub(super) fn hidden(node: &JsObject, cx: &mut Context) -> JsResult<bool> {
    if node.get(js_string!("hidden"), cx)?.to_boolean() {
        return Ok(true);
    }
    let id = string(&node.get(js_string!("id"), cx)?);
    let class = string(&node.get(js_string!("className"), cx)?);
    let mut flags = STATE.with_borrow(|s| s.sheet.flags(&id, &class));
    if let Some(style) = node.get(js_string!("style"), cx)?.as_object() {
        for key in PROPS {
            let v = style.get(js_string!(key), cx)?;
            if let Some(n) = v.as_number() {
                apply(&mut flags, key, &n.to_string(), 3, usize::MAX)
            } else if v.is_string() {
                apply(&mut flags, key, &string(&v), 3, usize::MAX)
            }
        }
    }
    Ok(flags.iter().flatten().any(|r| r.3))
}

pub(super) fn inline(text: &str, cx: &mut Context) -> JsObject {
    let style = ObjectInitializer::new(cx).build();
    let _ = sync_inline(&style, text, cx);
    style
}

pub(super) fn sync_inline(style: &JsObject, text: &str, cx: &mut Context) -> JsResult<()> {
    for key in PROPS {
        let val = text
            .split(';')
            .filter_map(|entry| entry.split_once(':'))
            .filter(|(k, _)| k.trim().eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim())
            .next_back()
            .unwrap_or("");
        style.set(js_string!(key), js_string!(val), true, cx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_overlay_follows_css_class_changes_and_priority() {
        scoped(|| {
            let mut cx = Context::default();
            STATE.with_borrow_mut(|s| {
                s.sheet.parse(
                    "/* .a{opacity:0} */.closed{display:none}.shade{opacity:0}.open{display:flex!important;opacity:1!important}#secret{visibility:hidden}",
                )
            })?;
            let style = inline("display:block", &mut cx);
            let el = ObjectInitializer::new(&mut cx)
                .property(js_string!("className"), js_string!("closed shade"), Attribute::all())
                .property(js_string!("style"), style, Attribute::all())
                .build();
            assert!(hidden(&el, &mut cx).unwrap());
            el.set(js_string!("className"), js_string!("open closed shade"), true, &mut cx).unwrap();
            assert!(!hidden(&el, &mut cx).unwrap());
            el.set(js_string!("id"), js_string!("secret"), true, &mut cx).unwrap();
            assert!(hidden(&el, &mut cx).unwrap());
            Ok(())
        })
        .unwrap();
    }
}
