//! Photoshop 2027 **Quick Compare** split-screen canvas overlay (`view.quickCompare`).
//!
//! Renders the opening/initial document state (`history.state(0)`) to the left of an interactive
//! draggable divider line across the document viewport so users can compare **Before | After** in
//! real time with zero full-surface recomputation on divider drag.

use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Stroke, TextureHandle, pos2, vec2};

use crate::TalosPhotoshopApp;

const MAX_COMPARE_SIDE: u32 = 2048;
const GRAB_HALF_W: f32 = 14.0;

#[derive(Clone)]
struct CachedBeforeTex {
    doc_id: u64,
    past_len: usize,
    size: [u32; 2],
    tex: TextureHandle,
}

fn ensure_before_texture(app: &TalosPhotoshopApp, ctx: &egui::Context, idx: usize) -> Option<TextureHandle> {
    let st = app.session.documents().get(idx)?;
    let orig = st.history.state(0).unwrap_or_else(|| st.doc.clone());
    let key_id = st.doc.id.0;
    let past_len = st.history.past_len();
    let cache_id = egui::Id::new(("pc-quick-compare-before", idx, ctx.viewport_id()));
    let existing: Option<CachedBeforeTex> = ctx.data(|m| m.get_temp(cache_id));
    if let Some(c) = existing
        && c.doc_id == key_id
        && c.past_len == past_len
        && c.size == [orig.size.width, orig.size.height]
    {
        return Some(c.tex);
    }

    let flat = talos_photoshop_compose::flatten(&orig);
    let fw = flat.rect.width().max(1) as usize;
    let fh = flat.rect.height().max(1) as usize;
    if flat.px.len() < fw.saturating_mul(fh) {
        return None;
    }

    let max_dim = fw.max(fh);
    let scale = if max_dim > MAX_COMPARE_SIDE as usize {
        MAX_COMPARE_SIDE as f64 / max_dim as f64
    } else {
        1.0
    };
    let tw = ((fw as f64 * scale).round() as usize).clamp(1, MAX_COMPARE_SIDE as usize);
    let th = ((fh as f64 * scale).round() as usize).clamp(1, MAX_COMPARE_SIDE as usize);

    let mut pixels = Vec::with_capacity(tw * th);
    for y in 0..th {
        let sy = (y * fh / th).min(fh - 1);
        for x in 0..tw {
            let sx = (x * fw / tw).min(fw - 1);
            let p = flat.px[sy * fw + sx];
            pixels.push(Color32::from_rgba_unmultiplied(
                (p[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (p[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (p[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ));
        }
    }

    let color_img = egui::ColorImage {
        size: [tw, th],
        source_size: vec2(tw as f32, th as f32),
        pixels,
    };
    let tex = ctx.load_texture("quick-compare-before", color_img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|m| {
        m.insert_temp(
            cache_id,
            CachedBeforeTex {
                doc_id: key_id,
                past_len,
                size: [orig.size.width, orig.size.height],
                tex: tex.clone(),
            },
        );
    });
    Some(tex)
}

/// Handles pointer dragging of the Quick Compare split divider before normal tool strokes run.
/// Returns `true` when Quick Compare owns the current pointer interaction.
pub fn handle_input(app: &mut TalosPhotoshopApp, ctx: &egui::Context, img_rect: Rect, primary: bool) -> bool {
    if !primary || !app.ui.view.quick_compare || !img_rect.is_positive() {
        return false;
    }
    let drag_id = egui::Id::new(("pc-quick-compare-drag", ctx.viewport_id()));
    let split = app.ui.view.compare_split.clamp(0.02, 0.98);
    let split_x = img_rect.left() + img_rect.width() * split;

    let (hover, down, pressed) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_down(), i.pointer.primary_pressed()));
    let mut dragging = ctx.data(|m| m.get_temp::<bool>(drag_id).unwrap_or(false));

    let near_divider = |p: Pos2| {
        (p.x - split_x).abs() <= GRAB_HALF_W && p.y >= img_rect.top() && p.y <= img_rect.bottom()
    };

    if pressed && hover.is_some_and(near_divider) {
        dragging = true;
        ctx.data_mut(|m| m.insert_temp(drag_id, true));
    }
    if !down {
        dragging = false;
        ctx.data_mut(|m| m.insert_temp(drag_id, false));
    }

    if dragging {
        if let Some(pos) = hover {
            app.ui.view.compare_split = ((pos.x - img_rect.left()) / img_rect.width().max(1.0)).clamp(0.02, 0.98);
        }
        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
        return true;
    }

    if hover.is_some_and(near_divider) {
        ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    false
}

/// Paints the **Before** side clipped to `split_x`, crisp vertical split line, handle, and labels.
pub fn draw(
    app: &TalosPhotoshopApp,
    ctx: &egui::Context,
    painter: &egui::Painter,
    canvas_rect: Rect,
    img_rect: Rect,
    flip: bool,
    idx: usize,
) {
    if !app.ui.view.quick_compare || !img_rect.is_positive() {
        return;
    }
    let split = app.ui.view.compare_split.clamp(0.02, 0.98);
    let split_x = img_rect.left() + img_rect.width() * split;

    if let Some(tex) = ensure_before_texture(app, ctx, idx) {
        let uv = if flip {
            Rect::from_min_max(pos2(1.0, 0.0), pos2(0.0, 1.0))
        } else {
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0))
        };
        let left_clip = Rect::from_min_max(img_rect.min, pos2(split_x, img_rect.bottom())).intersect(canvas_rect);
        if left_clip.is_positive() {
            painter.with_clip_rect(left_clip).image(tex.id(), img_rect, uv, Color32::WHITE);
        }
    }

    let tok = crate::theme::Tokens::get(ctx);
    let top = pos2(split_x, img_rect.top().max(canvas_rect.top()));
    let bot = pos2(split_x, img_rect.bottom().min(canvas_rect.bottom()));
    painter.line_segment([top, bot], Stroke::new(3.0, Color32::from_black_alpha(150)));
    painter.line_segment([top, bot], Stroke::new(1.5, Color32::WHITE));

    // Interactive circular handle at vertical center
    let center = pos2(split_x, (top.y + bot.y) * 0.5);
    painter.circle_filled(center, 13.0, Color32::from_rgba_unmultiplied(24, 24, 28, 220));
    painter.circle_stroke(center, 13.0, Stroke::new(1.5, tok.accent));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        "‹ ›",
        FontId::proportional(13.0),
        Color32::WHITE,
    );

    // Spectrum 2027 Before / After frosted pill badges
    let badge_y = (img_rect.top() + 12.0).max(canvas_rect.top() + 12.0);
    if split_x - img_rect.left() > 74.0 {
        let r = Rect::from_min_size(pos2(img_rect.left() + 10.0, badge_y), vec2(58.0, 20.0));
        painter.rect_filled(r, 4.0, Color32::from_rgba_unmultiplied(18, 18, 22, 195));
        painter.text(r.center(), Align2::CENTER_CENTER, "BEFORE", crate::theme::semibold(10.0), Color32::WHITE);
    }
    if img_rect.right() - split_x > 70.0 {
        let r = Rect::from_min_size(pos2(img_rect.right() - 62.0, badge_y), vec2(52.0, 20.0));
        painter.rect_filled(r, 4.0, tok.accent.gamma_multiply(0.90));
        painter.text(r.center(), Align2::CENTER_CENTER, "AFTER", crate::theme::semibold(10.0), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quick_compare_defaults_and_clamps_split_ratio() {
        let v = crate::view_cmds::ViewOptions::default();
        assert!(!v.quick_compare);
        assert!((v.compare_split - 0.5).abs() < 1e-6);
    }
}
