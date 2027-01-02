//! Presentation rules for the native UXP view. Only visual declarations reach the
//! painter. Visibility checks and permission checks also run in the worker.
use super::surface::Element;
use egui::Color32;
use std::collections::BTreeMap;
pub(super) type Map = BTreeMap<String, String>;

#[derive(Default, Debug)]
pub(super) struct Paint {
    pub base: Map,
    pub hover: Map,
}

struct Rule {
    selector: String,
    specificity: u32,
    hover: bool,
    props: Vec<(String, String, bool)>,
}

fn declarations(text: &str) -> Vec<(String, String, bool)> {
    text.split(';')
        .take(96)
        .filter_map(|pair| {
            let (k, val) = pair.split_once(':')?;
            let k = k.trim();
            if k.len() > 64 || val.len() > 1024 || k.is_empty() {
                return None;
            }
            let val = val.trim();
            let important = val.ends_with("!important");
            let value = val.trim_end_matches("!important").trim();
            if value.is_empty() {
                return None;
            }
            Some((k.to_ascii_lowercase(), value.to_owned(), important))
        })
        .collect()
}

fn rules(src: &str, dark: bool) -> Vec<Rule> {
    let mut css = String::new();
    let mut rest = src;
    while let Some((head, tail)) = rest.split_once("/*") {
        css.push_str(head);
        rest = tail.split_once("*/").map_or("", |x| x.1);
    }
    css.push_str(rest);
    let mut out = vec![];
    let mut in_media = false;
    let mut skip = false;
    let mut budget = 24_000usize;
    for block in css.split('}') {
        let Some((mut sel, mut body)) = block.split_once('{') else {
            if in_media {
                in_media = false;
                skip = false
            }
            continue;
        };
        if sel.trim().starts_with('@') {
            in_media = true;
            skip = !sel.contains("prefers-color-scheme") || sel.contains("dark") != dark;
            let Some((s, b)) = body.split_once('{') else {
                in_media = false;
                skip = false;
                continue;
            };
            sel = s;
            body = b;
        }
        if skip || body.contains('{') {
            continue;
        }
        let vals = declarations(body);
        if vals.is_empty() {
            continue;
        }
        for s in sel.split(',').map(str::trim) {
            if out.len() >= 2048 || budget < vals.len() {
                return out;
            }
            if s.is_empty() || s.len() > 192 || s.contains(['[', ']', '+', '~']) {
                continue;
            }
            let hover = s.contains(":hover");
            let selector = s.replace(":hover", "").replace('>', " > ");
            let specificity = selector
                .split_ascii_whitespace()
                .map(|part| {
                    10_000 * part.matches('#').count() as u32
                        + 100 * part.matches('.').count() as u32
                        + u32::from(part.starts_with(|ch: char| ch.is_ascii_alphabetic()))
                })
                .sum();
            budget -= vals.len();
            out.push(Rule { selector, specificity, hover, props: vals.clone() });
        }
    }
    out
}

fn part_match(node: &Element, mut part: &str, dark: bool) -> bool {
    if part == ":root" {
        return node.tag == "html" || node.parent.is_none();
    }
    while !part.is_empty() {
        let (kind, tail) = if let Some(rest) = part.strip_prefix('#') {
            ('#', rest)
        } else if let Some(rest) = part.strip_prefix('.') {
            ('.', rest)
        } else {
            (' ', part)
        };
        let end = tail.find(['.', '#']).unwrap_or(tail.len());
        let Some(value) = tail.get(..end) else { return false };
        let ok = match kind {
            '#' => node.id == value,
            '.' if matches!(value, "theme-light" | "theme-dark")
                && (node.tag == "html" || node.tag == "body" || node.class.split_ascii_whitespace().any(|v| matches!(v, "theme-light" | "theme-dark"))) =>
            {
                (value == "theme-dark") == dark
            }
            '.' => node.class.split_ascii_whitespace().any(|c| c == value),
            _ => value == "*" || value.eq_ignore_ascii_case(&node.tag),
        };
        if !ok || end == 0 {
            return false;
        }
        part = tail.get(end..).unwrap_or_default();
    }
    true
}

fn matches(nodes: &[Element], i: usize, selector: &str, dark: bool) -> bool {
    let mut cur = Some(i);
    let mut exact = true;
    let mut spent = 0;
    for term in selector.split_ascii_whitespace().rev() {
        if term == ">" {
            exact = true;
            continue;
        }
        loop {
            spent += 1;
            if spent > 64 {
                return false;
            }
            let Some(node) = cur.and_then(|j| nodes.get(j)) else { return false };
            cur = node.parent;
            if part_match(node, term, dark) {
                break;
            }
            if exact {
                return false;
            }
        }
        exact = false
    }
    true
}

type Winners = BTreeMap<String, ((bool, u32), String)>;
fn set(out: &mut Winners, props: &[(String, String, bool)], priority: u32) {
    for (k, v, important) in props {
        let key = if k == "background-color" { "background" } else { k.as_str() };
        let rank = (*important, priority);
        if out.len() < 128 && out.get(key).is_none_or(|entry| rank >= entry.0) {
            out.insert(key.to_owned(), (rank, v.clone()));
        }
    }
}
fn resolve(value: &str, vars: &Map) -> String {
    let mut current = value.to_owned();
    for _ in 0..8 {
        let Some((head, rest)) = current.split_once("var(") else { break };
        let mut depth = 1usize;
        let mut end = None;
        for (i, ch) in rest.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = end else { break };
        let (args, tail) = (&rest[..close], &rest[close + 1..]);
        let (k, def) = args.split_once(',').unwrap_or((args, ""));
        let v = vars.get(k.trim()).map_or(def.trim(), String::as_str);
        if head.len() + v.len() + tail.len() > 1024 {
            break;
        }
        current = format!("{head}{v}{tail}");
    }
    current
}
pub(super) fn cascade(nodes: &[Element], src: &str, dark: bool) -> Result<Vec<Paint>, String> {
    let rules = rules(src, dark);
    let mut out: Vec<Paint> = vec![];
    let mut budget = 4_000_000usize;
    if nodes.len().saturating_mul(rules.len()) > 800_000 {
        return Err("Too many panel style combinations".into());
    }
    for (idx, node) in nodes.iter().enumerate() {
        let mut normal = Winners::new();
        let mut hovered = Winners::new();
        for rule in rules.iter().filter(|r| matches(nodes, idx, &r.selector, dark)) {
            if rule.hover { set(&mut hovered, &rule.props, rule.specificity) } else { set(&mut normal, &rule.props, rule.specificity) }
        }
        set(&mut normal, &declarations(&node.style), u32::MAX);
        let mut paint = Paint::default();
        if let Some(parent) = node.parent.and_then(|i| out.get(i)) {
            for (k, v) in &parent.base {
                if k.starts_with("--") || matches!(k.as_str(), "color" | "font-size" | "text-align" | "font-weight") {
                    paint.base.insert(k.clone(), v.clone());
                }
            }
        }
        for (k, (_, v)) in normal.iter().filter(|(k, _)| k.starts_with("--")) {
            paint.base.insert(k.clone(), v.clone());
        }
        for (k, (_, v)) in normal.iter().filter(|(k, _)| !k.starts_with("--")) {
            paint.base.insert(k.clone(), resolve(v, &paint.base));
        }
        for (k, (rank, v)) in hovered {
            if normal.get(&k).is_none_or(|e| e.0 <= rank) {
                paint.hover.insert(k, resolve(&v, &paint.base));
            }
        }
        for (k, v) in paint.base.iter().chain(&paint.hover) {
            budget = budget.checked_sub(k.len() + v.len()).ok_or("Panel style limit")?;
        }
        out.push(paint);
    }
    Ok(out)
}
pub(super) fn color(s: &str) -> Option<Color32> {
    let s = s.trim();
    if matches!(s, "transparent" | "none") {
        return Some(Color32::TRANSPARENT);
    }
    if s.len() > 128 || !s.is_ascii() {
        return None;
    }
    let [r, g, b, a] = s.parse::<csscolorparser::Color>().ok()?.to_rgba8();
    Some(Color32::from_rgba_unmultiplied(r, g, b, a))
}
pub(super) fn px(v: &str) -> Option<f32> {
    let val = v.trim().trim_end_matches("px").parse::<f32>().ok()?;
    val.is_finite().then(|| val.clamp(-2048., 4096.))
}
pub(super) fn get<'a>(m: &'a Map, key: &str) -> &'a str {
    m.get(key).map_or("", String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_obey_theme_ancestor_specificity_and_inline_override() {
        let nodes = vec![
            Element { tag: "html".into(), ..Default::default() },
            Element { tag: "div".into(), class: "bar".into(), parent: Some(0), ..Default::default() },
            Element { tag: "button".into(), class: "hot".into(), id: "go".into(), style: "color:blue".into(), parent: Some(1), ..Default::default() },
        ];
        let css = ".theme-light{--ink:red}.theme-dark{--ink:white}.bar > button.hot{background:var(--ink);color:green!important} #go:hover{background:#aabbcc}";
        for (dark, expect) in [(true, "white"), (false, "red")] {
            let style = cascade(&nodes, css, dark).unwrap();
            assert_eq!(style[2].base["background"], expect);
            assert_eq!(style[2].base["color"], "green");
            assert_eq!(style[2].hover["background"], "#aabbcc");
        }
        assert_eq!(color("#ff0000"), color("rgb(255,0,0)"));
        assert!(px("NaN").is_none());
    }

    #[test]
    fn css_var_fallback_preserves_nested_function_parens() {
        let nodes = vec![Element { tag: "div".into(), style: "background:var(--missing, rgba(10, 20, 30, 0.5))".into(), ..Default::default() }];
        let style = cascade(&nodes, "", true).unwrap();
        assert_eq!(style[0].base["background"], "rgba(10, 20, 30, 0.5)");
        let nested =
            vec![Element { tag: "div".into(), style: "--inner:rgb(1, 2, 3);background:var(--missing, var(--inner, #000000))".into(), ..Default::default() }];
        let style_nested = cascade(&nested, "", true).unwrap();
        assert_eq!(style_nested[0].base["background"], "rgb(1, 2, 3)");
    }
}
