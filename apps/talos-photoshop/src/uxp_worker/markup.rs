//! Recover mismatched Spectrum text closing tags without changing the package on disk.

fn text_tag(s: &str) -> bool {
    matches!(s, "sp-heading" | "sp-detail" | "sp-body")
}

pub(super) fn normalize(html: String) -> Result<String, String> {
    let dom = tl::parse(&html, tl::ParserOptions::default()).map_err(|e| e.to_string())?;
    if dom.nodes().len() > 16000 {
        return Err("HTML node limit".into());
    }
    let mut out = String::new();
    let mut cursor = 0;
    for tag in dom.nodes().iter().filter_map(|n| n.as_tag()) {
        let name = tag.name().as_utf8_str();
        if !text_tag(&name) || tag.raw().as_bytes().is_empty() {
            continue;
        }
        let (start, _) = tag.boundaries(dom.parser());
        if start < cursor {
            continue;
        }
        let Some(tail) = html.get(start..) else { continue };
        let Some((opening, body)) = tail.split_once('>') else { continue };
        if opening.ends_with('/') || opening.trim_start_matches('<').contains('<') {
            continue;
        }
        // Only a single text node immediately followed by a Spectrum text
        // closing tag. Never close a container, or rewrite scripts / attributes.
        let Some((_, closing)) = body.split_once('<') else { continue };
        let Some((close, rest)) = closing.strip_prefix('/').and_then(|v| v.split_once('>')) else { continue };
        if !text_tag(close) || name == close {
            continue;
        }
        let end = html.len().saturating_sub(rest.len());
        let begin = end.saturating_sub(close.len() + 1);
        out.push_str(html.get(cursor..begin).ok_or("Invalid text element")?);
        out.push_str(&name);
        out.push('>');
        cursor = end;
    }
    drop(dom);
    if cursor == 0 {
        return Ok(html);
    }
    out.push_str(html.get(cursor..).ok_or("Invalid HTML tail")?);
    Ok(out)
}

/// Some legacy panels ship UTF-8 labels previously interpreted as Latin-1.
/// Repair only reversible display strings. Keep identifiers and values verbatim.
pub(super) fn label(text: &str) -> String {
    if !["Ã", "Â", "áº", "á»", "Ä", "Æ", "â€"].iter().any(|mark| text.contains(mark)) {
        return text.to_owned();
    }
    let as_byte = |c: char| {
        u8::try_from(c as u32).ok().or_else(|| "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ".chars().position(|k| k == c).map(|n| 128 + n as u8))
    };
    text.chars().map(as_byte).collect::<Option<Vec<_>>>().and_then(|v| String::from_utf8(v).ok()).unwrap_or_else(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mismatched_spectrum_text_closes_before_the_next_section() {
        let src = "<div style='display:none'><sp-heading>Text</sp-detail></div><div id='visible'>OK</div>";
        let fixed = normalize(src.into()).unwrap();
        assert_eq!(fixed, src.replace("</sp-detail>", "</sp-heading>"));
        let valid = "<div><sp-heading>文字</sp-heading><sp-body><em>nested</em></sp-body></div>";
        assert_eq!(normalize(valid.into()).unwrap(), valid);
        assert_eq!(label("KÃ\u{AD}ch Hoáº¡t"), "Kích Hoạt");
        assert_eq!(label("Lớp ảnh"), "Lớp ảnh");
    }
}
