//! Keep large plain data strings out of Boa's lexer and intern table.
//! The package still executes every script and expression in source order.
//! Only complete, unescaped ASCII literals in assignments and arrays qualify.
use super::*;
const THRESHOLD: usize = 64 * 1024;
const PARSE_LIMIT: usize = 32 * 1024 * 1024;
const PREFIX: &str = "__photocraft_static_string_";

#[derive(Default)]
pub(super) struct Pool {
    slots: usize,
    parsed: usize,
}

fn literals(src: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    if src.len() < THRESHOLD || src.contains(PREFIX) {
        return spans;
    }
    let bytes = src.as_bytes();
    let mut at = 0;
    while let Some(&c) = bytes.get(at) {
        let start = at;
        at += 1;
        match c {
            b'/' if bytes.get(at) == Some(&b'/') => {
                while bytes.get(at).is_some_and(|b| !matches!(b, b'\r' | b'\n')) {
                    at += 1;
                }
            }
            b'/' if bytes.get(at) == Some(&b'*') => {
                at += 1;
                let Some(n) = src.get(at..).and_then(|tail| tail.find("*/")) else { return vec![] };
                at += n + 2;
            }
            // Decline templates and ambiguous regexes instead of treating their
            // contents as ordinary string tokens. Permit simple division.
            96 => return vec![],
            b'/' if !matches!(start.checked_sub(1).and_then(|i| bytes.get(i)), Some(b')' | b'0'..=b'9')) => return vec![],
            b'\'' | b'"' => {
                let mut plain = true;
                loop {
                    let Some(&next) = bytes.get(at) else { return vec![] };
                    at += 1;
                    if next == c {
                        break;
                    }
                    if next == b'\\' {
                        plain = false;
                        at += 1;
                    } else if !matches!(next, 32..=126) {
                        plain = false;
                    }
                }
                if plain
                    && at - start >= THRESHOLD + 2
                    && matches!(start.checked_sub(1).and_then(|i| bytes.get(i)), Some(b'=' | b'[' | b','))
                    && matches!(bytes.get(at), Some(b';' | b']' | b','))
                {
                    spans.push(start..at);
                }
            }
            _ => {}
        }
    }
    spans
}

impl Pool {
    pub(super) fn prepare(&mut self, src: String, name: &str, cx: &mut Context) -> Result<String, String> {
        let spans = literals(&src);
        let compact = if spans.is_empty() {
            src
        } else {
            let mut out = String::new();
            let mut last = 0;
            for span in spans {
                if self.slots >= 3072 {
                    return Err("Static string limit".into());
                }
                let key = format!("{PREFIX}{}", self.slots);
                self.slots += 1;
                let literal = src.get(span.start + 1..span.end - 1).ok_or("Invalid literal")?;
                let id = js_string!(key.as_str());
                if cx.global_object().has_property(id.clone(), cx).map_err(|e| e.to_string())? {
                    return Err("Static string binding collision".into());
                }
                cx.register_global_property(id, js_string!(literal), Attribute::empty()).map_err(|e| e.to_string())?;
                out.push_str(src.get(last..span.start).ok_or("Invalid source range")?);
                out.push_str(&key);
                last = span.end;
            }
            out.push_str(src.get(last..).ok_or("Invalid source tail")?);
            out
        };
        if compact.len() > PARSE_LIMIT {
            return Err(format!("Code exceeds 32 MiB: {name}"));
        }
        self.parsed = self.parsed.saturating_add(compact.len());
        if self.parsed > PARSE_LIMIT * 2 {
            return Err("Code exceeds 64 MiB".into());
        }
        Ok(compact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_asset_strings_retain_their_bytes_and_order() {
        let mut cx = Context::default();
        let mut pool = Pool::default();
        let a = "A".repeat(THRESHOLD);
        let b = "z".repeat(THRESHOLD + 1);
        let source = format!("var data=['{a}',\"{b}\"];var last='{a}';");
        let small = pool.prepare(source, "fixture", &mut cx).unwrap();
        assert!(small.len() < 200);
        assert_eq!(pool.slots, 3);
        cx.eval(Source::from_bytes(&small)).unwrap();
        let array = cx.global_object().get(js_string!("data"), &mut cx).unwrap().as_object().unwrap();
        assert_eq!(string(&array.get(0, &mut cx).unwrap()), a);
        assert_eq!(string(&array.get(1, &mut cx).unwrap()), b);
        assert_eq!(string(&cx.global_object().get(js_string!("last"), &mut cx).unwrap()), a);
        let mut limited = Pool { parsed: PARSE_LIMIT * 2, slots: 0 };
        assert!(limited.prepare("0".into(), "fixture", &mut cx).is_err());
    }
    #[test]
    fn no_ambiguous_strings_or_executable_source_are_extracted() {
        let s = "x".repeat(THRESHOLD);
        for v in [
            format!("// data='{s}';"),
            format!("/* a=['{s}'] */"),
            format!("var text='{s}\\n';"),
            format!("var text='{s}"),
            format!("var a=/{s}/;"),
            format!("var x=\u{60}a='{s}';\u{60};"),
            format!("var {PREFIX}0='{s}';"),
        ] {
            assert!(literals(&v).is_empty());
        }
    }
}
