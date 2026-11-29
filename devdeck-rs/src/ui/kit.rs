//! The overhaul's own widgets: painted by hand rather than taken from egui's
//! defaults, so they match the design concept (design/concept/). Rounded
//! cards, pill counts, a segmented control, project avatars and nav rows
//! with line icons from the Phosphor font.

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Margin, Response, RichText, Sense, Stroke, Ui, Vec2};

use super::theme::*;

pub use egui_phosphor::regular as ph;

/// The rail and Home share these sizes.
pub const RADIUS: u8 = 12;
pub const RADIUS_SM: u8 = 8;

/// An icon glyph as text, for use inside labels and buttons.
pub fn icon(glyph: &str, size: f32, color: Color32) -> RichText {
    RichText::new(glyph).size(size).color(color)
}

/// A stable colour for a project's avatar, picked from its name.
pub fn avatar_color(name: &str) -> Color32 {
    const PALETTE: [Color32; 9] = [
        Color32::from_rgb(0x7a, 0xa2, 0xff),
        Color32::from_rgb(0x4c, 0xc3, 0x8a),
        Color32::from_rgb(0xe5, 0xa5, 0x4b),
        Color32::from_rgb(0xb0, 0x8c, 0xff),
        Color32::from_rgb(0xf0, 0x70, 0x7a),
        Color32::from_rgb(0x5a, 0xd1, 0xd1),
        Color32::from_rgb(0xe5, 0x8f, 0xd3),
        Color32::from_rgb(0x9f, 0xd3, 0x6a),
        Color32::from_rgb(0xd6, 0xb3, 0x6a),
    ];
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    PALETTE[(h as usize) % PALETTE.len()]
}

/// A rounded square with the project's initial.
pub fn avatar(ui: &mut Ui, name: &str, size: f32) -> Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let c = avatar_color(name);
    ui.painter().rect_filled(r, CornerRadius::same((size * 0.28) as u8), c);
    let initial = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_ascii_uppercase()).unwrap_or('?');
    ui.painter().text(r.center(), Align2::CENTER_CENTER, initial, FontId::proportional(size * 0.56), BG);
    resp
}

/// A small rounded count or label: `fill` behind `fg` text.
pub fn pill(ui: &mut Ui, text: &str, fill: Color32, fg: Color32) -> Response {
    let font = FontId::monospace(10.5);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let size = egui::vec2(galley.size().x + 14.0, 18.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(9), fill);
    ui.painter().galley(r.center() - galley.size() / 2.0, galley, fg);
    resp
}

/// A state chip: a tinted wash with an icon and a label ("Working", "Plan ready").
/// Painted at its own size, so it never stretches inside a row.
pub fn state_chip(ui: &mut Ui, glyph: Option<&str>, text: &str, color: Color32) -> Response {
    let p = ui.painter().clone();
    let label = p.layout_no_wrap(text.to_string(), FontId::proportional(11.5), color);
    let icon_g = glyph.map(|g| p.layout_no_wrap(g.to_string(), FontId::proportional(12.0), color));
    let icon_w = icon_g.as_ref().map(|g| g.size().x + 5.0).unwrap_or(0.0);
    let size = egui::vec2(16.0 + icon_w + label.size().x, 22.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    p.rect_filled(r, CornerRadius::same(11), tint(color, 0.14));
    let mut x = r.left() + 8.0;
    if let Some(g) = icon_g {
        let w = g.size().x;
        p.galley(egui::pos2(x, r.center().y - g.size().y / 2.0), g, color);
        x += w + 5.0;
    }
    p.galley(egui::pos2(x, r.center().y - label.size().y / 2.0), label, color);
    resp
}

/// A neutral chip for a project or a provider name.
pub fn tag(ui: &mut Ui, text: &str) -> Response {
    egui::Frame::new()
        .fill(SURFACE_3)
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(11.5).color(FG_2)))
        .response
}

/// The concept's card: surface fill, hairline border, 12px corners.
pub fn panel<R>(ui: &mut Ui, pad: i8, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin::same(pad))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), add).inner
        })
        .inner
}

/// A card with a coloured edge on the left, for things waiting on you.
pub fn edge_panel<R>(ui: &mut Ui, edge: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let shown = egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(Margin { left: 18, right: 16, top: 14, bottom: 14 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), add).inner
        });
    let r = shown.response.rect;
    let bar = egui::Rect::from_min_size(r.min, egui::vec2(3.0, r.height()));
    ui.painter().rect_filled(bar, CornerRadius { nw: RADIUS, sw: RADIUS, ne: 0, se: 0 }, edge);
    shown.inner
}

/// A section heading with a quieter note beside it.
pub fn section(ui: &mut Ui, title: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.label(RichText::new(title).size(14.0).strong().color(FG));
        if !note.is_empty() {
            ui.label(RichText::new(note).size(12.5).color(MUTED_2));
        }
    });
    ui.add_space(4.0);
}

/// A button in the concept's style. `primary` is the blue call to action.
pub fn action(ui: &mut Ui, glyph: Option<&str>, label: &str, primary: bool, enabled: bool) -> Response {
    let (fill, fg, stroke) = if !enabled {
        (SURFACE_2, MUTED_2, Stroke::new(1.0_f32, BORDER))
    } else if primary {
        (PRIMARY, PRIMARY_INK, Stroke::NONE)
    } else {
        (SURFACE_2, FG, Stroke::new(1.0_f32, BORDER_STRONG))
    };
    let text = match glyph {
        Some(g) => format!("{g}  {label}"),
        None => label.to_string(),
    };
    let b = egui::Button::new(RichText::new(text).size(13.0).color(fg))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(RADIUS_SM))
        .min_size(egui::vec2(0.0, 30.0));
    ui.add_enabled(enabled, b).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A text-only button for secondary actions ("Not now", "See what it did").
pub fn quiet(ui: &mut Ui, label: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(label).size(13.0).color(FG_2)).frame(false).min_size(egui::vec2(0.0, 30.0)))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A segmented control: one of several options, each with an icon.
/// Returns the index clicked this frame, if any.
pub fn segmented(ui: &mut Ui, id: &str, options: &[(&str, &str)], selected: usize) -> Option<usize> {
    let mut clicked = None;
    egui::Frame::new()
        .fill(BG)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                for (i, (glyph, label)) in options.iter().enumerate() {
                    let on = i == selected;
                    let text = format!("{glyph}  {label}");
                    let galley = ui.painter().layout_no_wrap(text, FontId::proportional(12.5), if on { FG } else { MUTED });
                    let size = egui::vec2(galley.size().x + 20.0, 26.0);
                    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                    let hover = ui.ctx().animate_bool(egui::Id::new((id, i)), resp.hovered());
                    let fill = if on { SURFACE_3 } else { tint(SURFACE_3, 0.5 * hover) };
                    ui.painter().rect_filled(r, CornerRadius::same(7), fill);
                    ui.painter().galley(r.center() - galley.size() / 2.0, galley, FG);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        clicked = Some(i);
                    }
                }
            });
        });
    clicked
}

/// A rail navigation row: icon, label and an optional count pill.
pub fn nav_item(ui: &mut Ui, glyph: &str, label: &str, selected: bool, count: Option<(String, Color32, Color32)>) -> Response {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, 32.0), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    let fill = if selected { SURFACE_2 } else { tint(SURFACE_2, 0.8 * hover) };
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(RADIUS_SM), fill);
    let fg = if selected { FG } else { FG_2 };
    p.text(r.left_center() + egui::vec2(12.0, 0.0), Align2::LEFT_CENTER, glyph, FontId::proportional(16.0), fg);
    p.text(r.left_center() + egui::vec2(38.0, 0.0), Align2::LEFT_CENTER, label, FontId::proportional(13.5), fg);
    if let Some((text, bg, ink)) = count {
        let galley = p.layout_no_wrap(text, FontId::monospace(10.5), ink);
        let pr = egui::Rect::from_center_size(
            egui::pos2(r.right() - 10.0 - (galley.size().x + 14.0) / 2.0, r.center().y),
            egui::vec2(galley.size().x + 14.0, 18.0),
        );
        p.rect_filled(pr, CornerRadius::same(9), bg);
        p.galley(pr.center() - galley.size() / 2.0, galley, ink);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A project in the rail: avatar, name, and a dot when it needs attention.
pub fn project_item(ui: &mut Ui, name: &str, selected: bool, faded: bool, status: Option<Color32>, hint: Option<&str>) -> Response {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, 30.0), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    let fill = if selected { SURFACE_2 } else { tint(SURFACE_2, 0.8 * hover) };
    let p = ui.painter().clone();
    p.rect_filled(r, CornerRadius::same(RADIUS_SM), fill);
    let av = egui::Rect::from_center_size(r.left_center() + egui::vec2(19.0, 0.0), Vec2::splat(18.0));
    p.rect_filled(av, CornerRadius::same(5), avatar_color(name));
    let initial = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_ascii_uppercase()).unwrap_or('?');
    p.text(av.center(), Align2::CENTER_CENTER, initial, FontId::proportional(10.0), BG);
    let fg = if selected { FG } else if faded { MUTED } else { FG_2 };
    let right_pad = if status.is_some() { 26.0 } else { 10.0 } + hint.map(|h| h.len() as f32 * 6.6 + 8.0).unwrap_or(0.0);
    let max_w = (r.width() - 38.0 - right_pad).max(20.0);
    let galley = p.layout(name.to_string(), FontId::proportional(13.0), fg, f32::INFINITY);
    let galley = if galley.size().x > max_w {
        let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), FontId::proportional(13.0), fg);
        job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
        p.layout_job(job)
    } else {
        galley
    };
    p.galley(egui::pos2(r.left() + 38.0, r.center().y - galley.size().y / 2.0), galley, fg);
    let mut x = r.right() - 10.0;
    if let Some(c) = status {
        p.circle_filled(egui::pos2(x - 4.0, r.center().y), 3.5, c);
        x -= 16.0;
    }
    if let Some(h) = hint {
        p.text(egui::pos2(x, r.center().y), Align2::RIGHT_CENTER, h, FontId::monospace(10.5), AMBER);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A thin progress bar. `None` draws a moving segment for work of unknown length.
pub fn progress(ui: &mut Ui, frac: Option<f32>, color: Color32) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 4.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(2), SURFACE_3);
    match frac {
        Some(f) => {
            let fill = egui::Rect::from_min_size(r.min, egui::vec2(r.width() * f.clamp(0.0, 1.0), r.height()));
            p.rect_filled(fill, CornerRadius::same(2), color);
        }
        None => {
            let t = ui.input(|i| i.time) as f32;
            let seg = r.width() * 0.28;
            let x = (t * 0.45).fract() * (r.width() + seg) - seg;
            let fill = egui::Rect::from_min_max(egui::pos2((r.left() + x).max(r.left()), r.top()), egui::pos2((r.left() + x + seg).min(r.right()), r.bottom()));
            if fill.width() > 0.0 {
                p.rect_filled(fill, CornerRadius::same(2), color);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

/// A big number with a caption, for the "where things stand" tiles.
pub fn stat(ui: &mut Ui, caption: &str, value: &str, note: &str) {
    panel(ui, 14, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(caption).size(12.0).color(MUTED_2));
        ui.label(RichText::new(value).size(22.0).strong().color(FG));
        ui.label(RichText::new(note).size(12.0).color(MUTED));
    });
}

/// The rail's search field: a button that looks like an input and opens ⌘K.
pub fn search_field(ui: &mut Ui) -> Response {
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, 32.0), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    let p = ui.painter();
    p.rect(r, CornerRadius::same(RADIUS_SM), SURFACE, Stroke::new(1.0_f32, if hover > 0.5 { BORDER_STRONG } else { BORDER }), egui::StrokeKind::Inside);
    p.text(r.left_center() + egui::vec2(11.0, 0.0), Align2::LEFT_CENTER, ph::MAGNIFYING_GLASS, FontId::proportional(14.0), MUTED_2);
    p.text(r.left_center() + egui::vec2(32.0, 0.0), Align2::LEFT_CENTER, "Search or run…", FontId::proportional(13.0), MUTED_2);
    let k = egui::Rect::from_center_size(egui::pos2(r.right() - 22.0, r.center().y), egui::vec2(28.0, 18.0));
    p.rect(k, CornerRadius::same(5), SURFACE_2, Stroke::new(1.0_f32, BORDER_STRONG), egui::StrokeKind::Inside);
    p.text(k.center(), Align2::CENTER_CENTER, "⌘K", FontId::monospace(10.5), MUTED);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A selectable card with an icon, a title and a line of explanation.
pub fn option_card(ui: &mut Ui, glyph: &str, title: &str, desc: &str, selected: bool, width: f32, color: Color32) -> Response {
    let pad = 12.0;
    let text_w = width - pad * 2.0;
    let p = ui.painter().clone();
    let desc_g = p.layout(desc.to_string(), FontId::proportional(12.0), MUTED, text_w);
    let h = pad * 2.0 + 18.0 + 4.0 + desc_g.size().y;
    let (r, resp) = ui.allocate_exact_size(egui::vec2(width, h), Sense::click());
    let hover = ui.ctx().animate_bool(resp.id.with("h"), resp.hovered());
    let (fill, stroke) = if selected {
        (tint(color, 0.12), Stroke::new(1.0_f32, color))
    } else {
        (tint(SURFACE_2, 0.6 * hover), Stroke::new(1.0_f32, BORDER_STRONG))
    };
    p.rect(r, CornerRadius::same(10), fill, stroke, egui::StrokeKind::Inside);
    let top = r.min + egui::vec2(pad, pad);
    p.text(top + egui::vec2(0.0, 9.0), Align2::LEFT_CENTER, glyph, FontId::proportional(15.0), if selected { FG } else { FG_2 });
    p.text(top + egui::vec2(22.0, 9.0), Align2::LEFT_CENTER, title, FontId::proportional(13.5), FG);
    p.galley(top + egui::vec2(0.0, 22.0), desc_g, MUTED);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A rounded suggestion chip that fills the composer when clicked.
pub fn suggestion(ui: &mut Ui, text: &str) -> Response {
    let b = egui::Button::new(RichText::new(text).size(12.5).color(FG_2))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(CornerRadius::same(14))
        .min_size(egui::vec2(0.0, 28.0));
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand)
}
