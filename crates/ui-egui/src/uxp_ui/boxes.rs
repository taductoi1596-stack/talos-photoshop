//! Panel-local coordinates. A fixed toolbar lives at the end of its own scrolling
//! panel, never over a form field, host permission control or another document.
use super::{
    css::{Map, Paint, get, px},
    surface::Element,
};
use taffy::prelude::*;

fn unit<T: FromLength + FromPercent + TaffyAuto>(s: &str) -> T {
    if let Some(v) = s.strip_suffix('%').and_then(px) {
        percent((v * 0.01).clamp(0., 4.))
    } else if let Some(v) = px(s) {
        length(v.max(0.))
    } else {
        auto()
    }
}
fn spacing(m: &Map, key: &str) -> [f32; 4] {
    let values = get(m, key).split_ascii_whitespace().take(4).map(|s| px(s).unwrap_or(0.)).collect::<Vec<_>>();
    let mut sizes = match values.as_slice() {
        [x] => [*x; 4],
        [y, x] => [*y, *x, *y, *x],
        [t, x, b] => [*t, *x, *b, *x],
        [t, r, b, l] => [*t, *r, *b, *l],
        _ => [0.; 4],
    };
    for (slot, side) in sizes.iter_mut().zip(["top", "right", "bottom", "left"]) {
        *slot = px(get(m, &format!("{key}-{side}"))).unwrap_or(*slot).clamp(if key == "padding" { 0. } else { -32. }, 128.);
    }
    sizes
}
fn grid_tracks(s: &str) -> Vec<GridTemplateComponent<String>> {
    fn track(v: &str) -> GridTemplateComponent<String> {
        if let Some(n) = v.strip_suffix("fr").and_then(px) {
            fr(n.clamp(0.01, 64.))
        } else if let Some(p) = v.strip_suffix('%').and_then(px) {
            percent(p.clamp(0., 100.) * 0.01)
        } else if let Some(x) = px(v) {
            length(x.max(0.))
        } else {
            fr(1_f32)
        }
    }
    if let Some((n, v)) = s.strip_prefix("repeat(").and_then(|b| b.strip_suffix(')')).and_then(|b| b.split_once(',')) {
        return vec![track(v.trim()); n.trim().parse::<usize>().unwrap_or(1).clamp(1, 16)];
    }
    s.split_ascii_whitespace().take(16).map(track).collect()
}

fn style(node: &Element, m: &Map, mode: &str, leaf: bool, row_child: bool, has_icon: bool, ratio: Option<f32>) -> Style {
    let direction = get(m, "flex-direction");
    let row = mode == "row" || mode == "wrap";
    let mut s = Style {
        display: if get(m, "display") == "none" || get(m, "visibility") == "hidden" {
            Display::None
        } else if mode == "grid" {
            Display::Grid
        } else {
            Display::Flex
        },
        flex_direction: match direction {
            "row-reverse" => FlexDirection::RowReverse,
            "column-reverse" => FlexDirection::ColumnReverse,
            _ if row => FlexDirection::Row,
            _ => FlexDirection::Column,
        },
        flex_wrap: if mode == "wrap" || get(m, "flex-wrap") == "wrap" { FlexWrap::Wrap } else { FlexWrap::NoWrap },
        align_items: Some(match get(m, "align-items") {
            "center" => AlignItems::Center,
            "end" | "flex-end" => AlignItems::FlexEnd,
            "start" | "flex-start" => AlignItems::FlexStart,
            _ => AlignItems::Stretch,
        }),
        justify_content: Some(match get(m, "justify-content") {
            "center" => JustifyContent::Center,
            "space-between" => JustifyContent::SpaceBetween,
            "space-evenly" => JustifyContent::SpaceEvenly,
            "space-around" => JustifyContent::SpaceAround,
            "end" | "flex-end" => JustifyContent::FlexEnd,
            _ => JustifyContent::FlexStart,
        }),
        ..Style::default()
    };
    if get(m, "position") == "absolute" && get(m, "height") == "100vh" && !m.contains_key("align-items") {
        s.align_items = Some(AlignItems::Center);
    }
    if mode == "grid" {
        s.grid_template_columns = grid_tracks(get(m, "grid-template-columns"));
        s.grid_template_rows = grid_tracks(get(m, "grid-template-rows"));
    }
    let [t, r, b, l] = spacing(m, "margin");
    s.margin = Rect { top: length(t), right: length(r), bottom: length(b), left: length(l) };
    let [t, r, b, l] = spacing(m, "padding");
    if !leaf {
        s.padding = Rect { top: length(t), right: length(r), bottom: length(b), left: length(l) };
    }
    let base_gap = if !row && !matches!(node.tag.as_str(), "html" | "body") { 3. } else { 0. };
    let mut gap = get(m, "gap").split_ascii_whitespace();
    let y = gap.next().and_then(px);
    let x = gap.next().and_then(px).or(y);
    let gap_for = |k: &str, d: Option<f32>| px(get(m, k)).or_else(|| px(get(m, &format!("grid-{k}")))).or(d).unwrap_or(base_gap).clamp(0., 128.);
    s.gap = Size { width: length(gap_for("column-gap", x)), height: length(gap_for("row-gap", y)) };
    let width = get(m, "width");
    s.size = Size { width: unit(width), height: unit(get(m, "height")) };
    s.min_size = Size { width: length(px(get(m, "min-width")).unwrap_or_default().max(0.)), height: unit(get(m, "min-height")) };
    s.max_size = Size { width: if get(m, "max-width").is_empty() { percent(1_f32) } else { unit(get(m, "max-width")) }, height: unit(get(m, "max-height")) };
    s.flex_grow = px(get(m, "flex-grow"))
        .or_else(|| get(m, "flex").split_ascii_whitespace().next().and_then(px))
        .unwrap_or(if row_child && width.is_empty() { 1. } else { 0. })
        .clamp(0., 100.);
    s.flex_shrink = px(get(m, "flex-shrink")).unwrap_or(if row_child { 1. } else { 0. }).clamp(0., 100.);
    if row_child && width.is_empty() {
        s.flex_basis = length(0_f32)
    }
    if node.tag == "img" || node.tag == "svg" {
        if width.is_empty() {
            s.size.width = if row_child { length(24_f32) } else { percent(1_f32) }
        }
        if get(m, "height").is_empty() {
            s.aspect_ratio = Some(ratio.unwrap_or(2.).clamp(0.03, 100.));
        }
    } else if leaf {
        let h: f32 = match node.tag.as_str() {
            "textarea" | "sp-textarea" => 47.,
            "input" | "sp-textfield" => 29.,
            "sp-heading" | "h1" | "h2" | "h3" => 25.,
            "button" | "sp-button" | "sp-action-button" => {
                if has_icon {
                    43.
                } else {
                    28.
                }
            }
            _ => 17.,
        };
        let min_h: f32 = if node.tag.contains("button") { 22. } else { 14. };
        if get(m, "height").is_empty() || get(m, "height") == "auto" {
            let line = px(get(m, "font-size")).unwrap_or(12.).clamp(9., 32.) * 1.25;
            s.size.height = length(h.max((line + t + b).min(92.)));
        }
        if get(m, "min-height").is_empty() {
            s.min_size.height = length(min_h)
        }
    }
    // Size ordinary full-panel roots to content. Absolute child widgets are
    // positioned within the panel, independent of the host window's coordinates.
    if get(m, "position") == "absolute" && (leaf || (get(m, "height") != "100vh" && !get(m, "width").is_empty())) {
        s.position = Position::Absolute;
        s.inset = Rect { left: unit(get(m, "left")), right: unit(get(m, "right")), top: unit(get(m, "top")), bottom: unit(get(m, "bottom")) };
    }
    s
}

pub(super) fn layout(nodes: &[Element], paints: &[Paint], width: f32, ratios: &[Option<f32>]) -> Result<(Vec<egui::Rect>, f32), String> {
    if nodes.len() > 1536 || nodes.len() != paints.len() {
        return Err("Invalid panel size".into());
    }
    let mut depth = vec![];
    let mut children = vec![Vec::<usize>::new(); nodes.len() + 1];
    let root = nodes.len();
    for (i, n) in nodes.iter().enumerate() {
        let d = match n.parent {
            Some(j) => depth.get(j).copied().ok_or("Invalid panel parent")? + 1,
            None => 1u32,
        };
        if d > 48 {
            return Err("Panel layout depth limit".into());
        }
        depth.push(d);
        children.get_mut(n.parent.unwrap_or(root)).ok_or("Missing parent")?.push(i);
    }
    let mut modes = Vec::new();
    for (i, (n, p)) in nodes.iter().zip(paints).enumerate() {
        let list = children.get_mut(i).ok_or("Invalid panel group")?;
        list.sort_by_key(|idx| paints.get(*idx).is_some_and(|v| get(&v.base, "position") == "fixed" && v.base.contains_key("bottom")));
        let all_buttons = list.len() > 1 && list.iter().all(|j| nodes.get(*j).is_some_and(|x| x.tag.contains("button")));
        let mode = match get(&p.base, "display") {
            "grid" | "inline-grid" => "grid",
            "flex" | "inline-flex" if n.tag != "body" && !get(&p.base, "flex-direction").starts_with("column") => "row",
            _ if all_buttons && list.iter().any(|j| paints.get(*j).is_some_and(|p| p.base.contains_key("width"))) => "wrap",
            _ => "column",
        };
        modes.push(mode);
    }
    let mut tree = TaffyTree::<()>::new();
    let mut ids = vec![None; nodes.len()];
    let child_ids = |idx: usize, ids: &[Option<NodeId>]| -> Vec<NodeId> {
        children.get(idx).into_iter().flatten().filter_map(|j| ids.get(*j).copied().flatten()).collect()
    };
    for (idx, (n, p)) in nodes.iter().zip(paints).enumerate().rev() {
        let kids = child_ids(idx, &ids);
        let row = n.parent.and_then(|j| modes.get(j)).is_some_and(|m| *m == "row");
        let style = style(n, &p.base, modes.get(idx).copied().unwrap_or("column"), kids.is_empty(), row, !n.src.is_empty(), ratios.get(idx).copied().flatten());
        let id = tree.new_with_children(style, &kids).map_err(|e| e.to_string())?;
        *ids.get_mut(idx).ok_or("Missing layout slot")? = Some(id);
    }
    let root_id = tree
        .new_with_children(
            Style { size: Size { width: length(width), height: auto() }, flex_direction: FlexDirection::Column, ..Default::default() },
            &child_ids(root, &ids),
        )
        .map_err(|e| e.to_string())?;
    tree.compute_layout(root_id, Size { width: length(width), height: max_content() }).map_err(|e| e.to_string())?;
    let mut rects = Vec::<egui::Rect>::new();
    let mut height = 0f32;
    for (n, id) in nodes.iter().zip(ids) {
        let b = tree.layout(id.ok_or("Missing layout item")?).map_err(|e| e.to_string())?;
        let origin = n.parent.and_then(|p| rects.get(p)).map_or(egui::Pos2::ZERO, |r| r.min);
        let rect = egui::Rect::from_min_size(origin + egui::vec2(b.location.x, b.location.y), egui::vec2(b.size.width, b.size.height));
        if !rect.is_finite() || rect.max.y > 65536. {
            return Err("Panel dimensions out of range".into());
        }
        height = height.max(rect.max.y);
        rects.push(rect);
    }
    Ok((rects, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn css_grid_flex_and_positioned_children_use_real_boxes() {
        let group = Element { tag: "div".into(), ..Default::default() };
        let button = Element { tag: "button".into(), parent: Some(0), ..Default::default() };
        let nodes = vec![group, button.clone(), button.clone(), button];
        for rule in ["div{display:grid;grid-template-columns:repeat(2,1fr);gap:6px}", "div{display:flex;gap:6px;flex-wrap:wrap} button{width:47%}"] {
            let p = super::super::css::cascade(&nodes, rule, true).unwrap();
            let (r, _) = layout(&nodes, &p, 300., &[]).unwrap();
            assert!(r[2].left() > r[1].right() && r[3].top() > r[1].bottom());
        }
        let p = super::super::css::cascade(&nodes, "button{position:absolute;left:40px;top:55px}", true).unwrap();
        let (r, _) = layout(&nodes, &p, 300., &[]).unwrap();
        assert_eq!(r[1].left(), 40.);
        assert_eq!(r[1].top(), 55.);
    }
}
