//! Native rendering of the visible tree. Host buttons, diagnostics and grants stay
//! outside the clipped package drawing area. A style cannot re-enable a control.
use super::{
    css::{self, Map, Paint, color, get, px},
    *,
};
use crate::theme::{ThemeKind, Tokens};
use egui::{Color32, FontId, Rect, Stroke, StrokeKind, pos2, vec2};

#[derive(Default, Clone, serde::Deserialize)]
#[serde(default)]
pub(super) struct Element {
    pub tag: String,
    pub class: String,
    pub id: String,
    pub parent: Option<usize>,
    pub control: Option<u64>,
    pub text: String,
    pub style: String,
    pub src: String,
}
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Scene {
    css: String,
    nodes: Vec<Element>,
}
struct Plan {
    width: f32,
    dark: bool,
    height: f32,
    rects: Vec<Rect>,
    styles: Vec<Paint>,
}
#[derive(Default)]
pub(super) struct Surface {
    data: Scene,
    plan: Option<Plan>,
    indices: BTreeMap<u64, usize>,
}
fn background_url(m: &Map) -> Option<&str> {
    ["background-image", "background"].into_iter().find_map(|key| {
        let (_, start) = get(m, key).split_once("url(")?;
        let (path, _) = start.split_once(')')?;
        let src = path.trim().trim_matches(['\'', '"']);
        (src.len() <= 1024).then_some(src)
    })
}
impl Surface {
    pub fn update(&mut self, v: Value, controls: &[Value]) -> Result<(), String> {
        let data: Scene = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if data.nodes.len() > 1536 || data.css.len() > 256 * 1024 {
            return Err("Panel layout exceeds limit".into());
        }
        self.data = data;
        self.plan = None;
        self.indices = controls.iter().enumerate().filter_map(|(i, c)| Some((c.get("index")?.as_u64()?, i))).collect();
        Ok(())
    }
    fn build(&self, width: f32, dark: bool, art: &mut art::Art) -> Result<Plan, String> {
        let styles = css::cascade(&self.data.nodes, &self.data.css, dark)?;
        let ratios = self
            .data
            .nodes
            .iter()
            .zip(&styles)
            .map(|(n, style)| {
                if let Some(src) = background_url(&style.base) {
                    art.queue(src)
                }
                art.queue(&n.src);
                art.get(&n.src).map(|im| im.size_vec2().x / im.size_vec2().y.max(1.))
            })
            .collect::<Vec<_>>();
        let (rects, height) = boxes::layout(&self.data.nodes, &styles, width, &ratios)?;
        Ok(Plan { width, dark, height, rects, styles })
    }
}
fn css_tokens(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (i, ch) in value.char_indices() {
        if ch.is_ascii_whitespace() && depth == 0 {
            if let Some(begin) = start.take()
                && let Some(tok) = value.get(begin..i)
            {
                out.push(tok);
            }
        } else {
            if start.is_none() {
                start = Some(i);
            }
            if ch == '(' {
                depth = depth.saturating_add(1);
            } else if ch == ')' {
                depth = depth.saturating_sub(1);
            }
        }
    }
    if let Some(begin) = start
        && let Some(tok) = value.get(begin..)
    {
        out.push(tok);
    }
    out
}

fn border(m: &Map, default: Stroke) -> Stroke {
    let value = get(m, "border");
    if matches!(value, "0" | "none") {
        return Stroke::NONE;
    }
    let tokens = css_tokens(value);
    let shorthand_width = tokens.iter().find_map(|tok| px(tok));
    let shorthand_color = tokens.iter().rev().find_map(|tok| color(tok));
    let width = px(get(m, "border-width")).or(shorthand_width).unwrap_or(default.width);
    let c = color(get(m, "border-color")).or(shorthand_color).unwrap_or(default.color);
    Stroke::new(width.clamp(0., 8.), c)
}
fn draw_image(painter: &egui::Painter, tex: &egui::TextureHandle, area: Rect, fit: bool) {
    let rect = if fit {
        let size = tex.size_vec2();
        let factor = (area.width() / size.x.max(1.)).min(area.height() / size.y.max(1.));
        Rect::from_center_size(area.center(), size * factor)
    } else {
        area
    };
    painter.image(tex.id(), rect, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
}

fn text(ui: &egui::Ui, area: Rect, label: &str, align: &str, font: FontId, fg: Color32, strong: bool) {
    if label.is_empty() || area.width() < 1. || area.height() < 1. {
        return;
    }
    let painter = ui.painter().with_clip_rect(area);
    let galley = painter.layout_no_wrap(label.to_owned(), font, fg);
    let x = match align {
        "center" => area.center().x - galley.size().x * 0.5,
        "right" | "end" => area.right() - galley.size().x - 3.,
        _ => area.left() + 3.,
    };
    let origin = pos2(x.max(area.left()), area.center().y - galley.size().y * 0.5);
    if strong {
        painter.galley(origin + vec2(0.5, 0.), galley.clone(), fg)
    }
    painter.galley(origin, galley, fg);
}

pub(super) fn draw(ui: &mut egui::Ui, w: &mut Worker, dark: bool) -> Result<Option<u64>, String> {
    let t = Tokens::for_kind(if dark { ThemeKind::Studio } else { ThemeKind::StudioLight });
    let width = ui.available_width().floor().clamp(140., 1500.);
    let s = &mut w.surface;
    if w.art.poll(ui.ctx()) || s.plan.as_ref().is_none_or(|p| p.width != width || p.dark != dark) {
        s.plan = Some(s.build(width, dark, &mut w.art)?);
        ui.ctx().request_repaint();
    }
    let plan = s.plan.as_ref().ok_or("Panel layout unavailable")?;
    let (bounds, _) = ui.allocate_exact_size(vec2(width, plan.height.max(1.)), egui::Sense::hover());
    let clip = bounds.intersect(ui.clip_rect());
    if !clip.is_positive() {
        return Ok(None);
    }
    let painter = ui.painter().with_clip_rect(clip);
    painter.rect_filled(bounds, t.radius as u8, t.card);
    let mut click = None;
    let interactive = w.blocked.is_none() && w.started.is_none();
    for (i, ((node, style), rect)) in s.data.nodes.iter().zip(&plan.styles).zip(&plan.rects).enumerate() {
        let r = rect.translate(bounds.min.to_vec2());
        let visible = clip.intersect(r);
        if !visible.is_positive() {
            continue;
        }
        let item = node.control.and_then(|n| s.indices.get(&n)).and_then(|idx| w.controls.get(*idx));
        let prop = |key: &str| item.and_then(|v| v.get(key)).and_then(Value::as_str).unwrap_or("");
        let enabled = interactive && item.is_some_and(|v| v["disabled"] == false);
        let kind = prop("kind");
        let image = matches!(node.tag.as_str(), "img" | "svg");
        let button = kind == "button";
        let heading = kind == "heading";
        let field = kind == "field";
        let index = node.control.unwrap_or_default();
        let icon = w.art.get(&node.src);
        let label = if item.is_some() { prop("label") } else { node.text.as_str() };
        let hover = if button && enabled {
            let res = ui.interact(visible, ui.id().with(("control", index)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if res.clicked() {
                click = Some(index)
            }
            res.hovered() || res.has_focus()
        } else {
            false
        };
        let m = &style.base;
        let val = |k: &str| if hover && style.hover.contains_key(k) { get(&style.hover, k) } else { get(m, k) };
        let font_size = px(val("font-size")).unwrap_or(12.).clamp(
            if heading {
                14.
            } else if button && icon.is_some() {
                10.
            } else {
                11.5
            },
            32.,
        );
        let font = FontId::proportional(font_size);
        let mut bg = color(val("background")).or_else(|| color(val("background-image"))).unwrap_or({
            if image {
                Color32::TRANSPARENT
            } else if button {
                t.primary_bg
            } else if field {
                t.field
            } else {
                Color32::TRANSPARENT
            }
        });
        let mut fg = color(val("color")).unwrap_or(if button && !image && bg.a() > 200 {
            let shade = 0.299 * f32::from(bg.r()) + 0.587 * f32::from(bg.g()) + 0.114 * f32::from(bg.b());
            Tokens::for_kind(if shade > 145. { ThemeKind::StudioLight } else { ThemeKind::Studio }).text
        } else {
            t.text
        });
        if hover && !style.hover.contains_key("background") {
            bg = if bg == Color32::TRANSPARENT { t.accent_soft } else { bg.gamma_multiply(0.85) };
        }
        if !dark && !button && !field && get(m, "background").is_empty() && !get(m, "background-image").is_empty() && color(val("background-image")).is_some() {
            // A hex value in background-image isn't a valid CSS image. Respect the light surface.
            bg = t.card;
        }
        if (button || field) && !enabled && w.blocked.is_none() {
            fg = t.text_dim
        }
        let radius = px(val("border-radius")).unwrap_or(if button || field { t.radius } else { 0. }).clamp(0., 128.) as u8;
        let stroke = border(m, if field { Stroke::new(1., t.field_border) } else { Stroke::NONE });
        if !val("box-shadow").is_empty() && val("box-shadow") != "none" && !image {
            painter.rect_filled(r.translate(vec2(0., 2.)), radius, t.shadow);
        }
        painter.rect(r, radius, bg, stroke, StrokeKind::Inside);
        if let Some(img) = background_url(m).and_then(|src| w.art.get(src)) {
            draw_image(&painter, img, r, false);
        }
        if image {
            if let Some(tex) = icon {
                draw_image(&painter, tex, r, val("object-fit") == "contain")
            } else if !label.is_empty() {
                text(ui, r, label, "center", font, fg, false)
            }
            continue;
        }
        if field {
            let value = prop("value");
            let multi = matches!(node.tag.as_str(), "sp-textarea" | "textarea");
            let edit_rect = r.shrink2(vec2(5., 4.));
            if !edit_rect.is_positive() {
                continue;
            }
            if w.blocked.is_some() {
                let mut hint = edit_rect;
                hint.max.y = hint.max.y.min(hint.min.y + font_size + 5.);
                text(ui, hint, label, "left", font, t.text_dim, false);
                continue;
            }
            let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("uxp-field", index)).max_rect(edit_rect));
            child.set_clip_rect(edit_rect.intersect(clip));
            // TextEdit overrides the hint with the child's weak color. The panel
            // may be using the opposite theme from the editor around it.
            child.visuals_mut().weak_text_color = Some(t.text_dim);
            if !enabled {
                child.disable()
            }
            let mut input = w.fields.get(&index).cloned().unwrap_or_else(|| value.to_owned());
            let edit = if multi { egui::TextEdit::multiline(&mut input).desired_rows(2) } else { egui::TextEdit::singleline(&mut input) };
            let response = child.put(
                edit_rect,
                edit.id_salt(index)
                    .hint_text(egui::RichText::new(label).color(t.text_dim))
                    .frame(egui::Frame::NONE)
                    .font(font)
                    .text_color(fg)
                    .desired_width(edit_rect.width())
                    .char_limit(1024),
            );
            if response.has_focus() {
                painter.rect_stroke(r, radius, Stroke::new(1., t.accent), StrokeKind::Inside);
            }
            if enabled && response.changed() {
                w.fields.insert(index, input);
            }
            continue;
        }
        let mut content = r;
        if let Some(icon) = icon {
            let only_icon = label.is_empty() || label == node.id;
            let h = if only_icon { r.height() - 4. } else { (r.height() - font_size - 5.).clamp(1., 30.) };
            if h > 0. {
                let region = Rect::from_min_size(pos2(r.left(), r.top() + 2.), vec2(r.width(), h));
                draw_image(&painter, icon, region, true);
                content.min.y = region.max.y;
            }
            if only_icon {
                continue;
            }
        }
        let align = if button && val("text-align").is_empty() { "center" } else { val("text-align") };
        if !label.is_empty() {
            let area = content.intersect(bounds);
            text(ui, area, label, align, font, fg, heading || matches!(val("font-weight"), "bold" | "600" | "700"));
            if !button && ui.rect_contains_pointer(visible) && (label.chars().count() as f32 * font_size * 0.57) > r.width() {
                ui.interact(visible, ui.id().with(("uxp-hint", i)), egui::Sense::hover()).on_hover_text(label);
            }
        }
    }
    Ok(click)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_explicit_width_preserves_shorthand_color() {
        let mut map = Map::new();
        map.insert("border".into(), "2px solid #00ff00".into());
        map.insert("border-width".into(), "4px".into());
        let stroke = border(&map, Stroke::new(1.0, Color32::BLACK));
        assert_eq!(stroke.width, 4.0);
        assert_eq!(stroke.color, Color32::from_rgb(0, 255, 0));
    }

    #[test]
    fn border_parses_rgba_color_with_spaces() {
        let mut map = Map::new();
        map.insert("border".into(), "2px solid rgba(255, 0, 128, 0.5)".into());
        let stroke = border(&map, Stroke::new(1.0, Color32::BLACK));
        assert_eq!(stroke.width, 2.0);
        assert_eq!(stroke.color, Color32::from_rgba_unmultiplied(255, 0, 128, 128));
    }
}
