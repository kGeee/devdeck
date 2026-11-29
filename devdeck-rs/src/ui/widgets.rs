//! Small shared widgets: buttons, badges, status dots, cards, notes, and the
//! typed-confirmation dialog used for every destructive action.

use eframe::egui::{self, Color32, CornerRadius, Margin, Response, RichText, Sense, Stroke, Ui};

use super::theme::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Variant {
    Default,
    Primary,
    Danger,
    Ghost,
}

pub fn button(ui: &mut Ui, label: &str, variant: Variant, enabled: bool) -> Response {
    let (fill, text, stroke) = match variant {
        Variant::Primary => (PRIMARY, PRIMARY_INK, Stroke::NONE),
        Variant::Danger => (tint(RED, 0.12), RED, Stroke::new(1.0_f32, tint(RED, 0.4))),
        Variant::Ghost => (Color32::TRANSPARENT, MUTED, Stroke::NONE),
        Variant::Default => (SURFACE_2, FG, Stroke::new(1.0_f32, BORDER_STRONG)),
    };
    let b = egui::Button::new(RichText::new(label).color(if enabled { text } else { MUTED_2 }))
        .fill(if enabled { fill } else { SURFACE_2 })
        .stroke(stroke)
        .corner_radius(CornerRadius::same(6));
    ui.add_enabled(enabled, b)
}

pub fn small_button(ui: &mut Ui, label: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(11.5).color(MUTED))
            .fill(SURFACE_2)
            .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
            .corner_radius(CornerRadius::same(5))
            .min_size(egui::vec2(0.0, 20.0)),
    )
}

/// A toggle chip (provider picker, mode picker, filters).
pub fn chip(ui: &mut Ui, label: &str, selected: bool, color: Color32, enabled: bool) -> Response {
    let (fill, stroke, text) = if selected {
        (tint(color, 0.12), Stroke::new(1.0_f32, tint(color, 0.55)), if color == ACCENT { FG } else { color })
    } else {
        (SURFACE_2, Stroke::new(1.0_f32, BORDER_STRONG), if enabled { MUTED } else { MUTED_2 })
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label).size(12.0).color(text))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6)),
    )
}

pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    egui::Frame::new()
        .fill(tint(color, 0.12))
        .stroke(Stroke::new(1.0_f32, tint(color, 0.3)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(text).monospace().size(10.5).color(color)))
        .response
}

pub fn dot(ui: &mut Ui, color: Color32, pulse: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
    let c = rect.center();
    if pulse {
        let t = ui.input(|i| i.time) as f32;
        let a = 0.25 + 0.25 * (t * 3.0).sin().abs();
        ui.painter().circle_filled(c, 5.5, tint(color, a));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    ui.painter().circle_filled(c, 3.5, color);
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Left-aligned whatever holds the card: inside `columns` the
            // layout is justified, which stretches wrapped text word by word.
            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), add).inner
        })
        .inner
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(10.5).color(MUTED_2).strong());
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(MUTED)
}

pub fn faint(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).color(MUTED_2).size(11.0)
}

pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text.into()).monospace()
}

pub fn error_note(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(tint(RED, 0.08))
        .stroke(Stroke::new(1.0_f32, tint(RED, 0.3)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(RED).size(12.0));
        });
}

pub fn ok_note(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(tint(ACCENT, 0.08))
        .stroke(Stroke::new(1.0_f32, tint(ACCENT, 0.3)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(ACCENT).size(12.0));
        });
}

pub fn warn_note(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .fill(tint(AMBER, 0.08))
        .stroke(Stroke::new(1.0_f32, tint(AMBER, 0.3)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(AMBER).size(12.0));
        });
}

pub fn empty_state(ui: &mut Ui, title: &str, hint: Option<&str>) {
    ui.vertical_centered(|ui| {
        ui.add_space(48.0);
        ui.label(RichText::new(title).size(15.0).color(FG));
        if let Some(h) = hint {
            ui.add_space(4.0);
            ui.label(muted(h));
        }
        ui.add_space(48.0);
    });
}

pub fn spinner_label(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(12.0));
        ui.label(muted(text));
    });
}

/// A labelled key/value row for overview grids.
pub fn field(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    ui.label(faint(label));
    value(ui);
    ui.end_row();
}

/// A single-line field `width` wide on the outside. (TextEdit's own width is
/// its text area; the margin is added to it, which is how a field asked to
/// fill a panel used to push the panel wider.)
pub fn text_input(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).color(MUTED_2))
            .desired_width((width - 16.0).max(24.0))
            .margin(Margin::symmetric(8, 5)),
    )
}

pub fn horizontal_rule(ui: &mut Ui) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0_f32, BORDER));
}

/* ── Confirm dialog ────────────────────────────────────────────────────── */

/// A modal that optionally requires typing a value (a project name, a PR
/// number) before the destructive button enables — the same guard the web
/// app's ConfirmDialog applied.
#[derive(Default, Clone)]
pub struct Confirm {
    pub open: bool,
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub require: Option<String>,
    pub danger: bool,
    pub typed: String,
}

#[derive(PartialEq)]
pub enum ConfirmResult {
    None,
    Confirmed,
    Cancelled,
}

impl Confirm {
    pub fn ask(title: impl Into<String>, body: impl Into<String>, label: impl Into<String>, require: Option<String>, danger: bool) -> Self {
        Self { open: true, title: title.into(), body: body.into(), confirm_label: label.into(), require, danger, typed: String::new() }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> ConfirmResult {
        if !self.open {
            return ConfirmResult::None;
        }
        let mut result = ConfirmResult::None;
        let modal = egui::Modal::new(egui::Id::new(("confirm", self.title.clone()))).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new(&self.title).size(15.0).strong());
            ui.add_space(6.0);
            ui.label(muted(&self.body));
            let mut ok = true;
            if let Some(req) = &self.require {
                ui.add_space(10.0);
                ui.label(faint(format!("Type {req} to confirm")));
                let r = text_input(ui, &mut self.typed, req, ui.available_width());
                r.request_focus();
                ok = self.typed.trim() == req;
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let v = if self.danger { Variant::Danger } else { Variant::Primary };
                    let enter = ok && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if button(ui, &self.confirm_label, v, ok).clicked() || enter {
                        result = ConfirmResult::Confirmed;
                    }
                    if button(ui, "Cancel", Variant::Default, true).clicked() {
                        result = ConfirmResult::Cancelled;
                    }
                });
            });
        });
        if modal.should_close() && result == ConfirmResult::None {
            result = ConfirmResult::Cancelled;
        }
        if result != ConfirmResult::None {
            self.open = false;
        }
        result
    }
}

/// Status colour for a process.
pub fn proc_color(s: crate::procman::ProcStatus) -> Color32 {
    use crate::procman::ProcStatus::*;
    match s {
        Running => ACCENT,
        Starting => AMBER,
        Crashed => RED,
        Stopped => MUTED_2,
    }
}

pub fn agent_color(s: crate::agents::types::AgentStatus) -> Color32 {
    use crate::agents::types::AgentStatus::*;
    match s {
        Starting | Running => AMBER,
        Succeeded => ACCENT,
        Failed => RED,
        Cancelled => MUTED_2,
        Interrupted => BLUE,
    }
}

pub fn stage_color(s: crate::agentlog::Stage) -> Color32 {
    use crate::agentlog::Stage::*;
    match s {
        Ok => ACCENT,
        Warn => AMBER,
        Down => RED,
        Off => MUTED_2,
    }
}

/// Clickable list row with hover highlight. Returns the row's response.
/// The row registers its click area after its content, so it must not
/// contain buttons of its own (they would lose their clicks to the row).
pub fn row<R>(ui: &mut Ui, selected: bool, add: impl FnOnce(&mut Ui) -> R) -> (Response, R) {
    let bg = ui.painter().add(egui::Shape::Noop);
    let inner = egui::Frame::new().inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // A row's lines belong together: closer to each other than to the
        // next row, and no taller than their text.
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.spacing_mut().interact_size.y = 18.0;
        add(ui)
    });
    let rect = inner.response.rect;
    let resp = ui.interact(rect, inner.response.id.with("row"), Sense::click());
    // Hover fades in and out instead of snapping.
    let hover = ui.ctx().animate_bool(resp.id.with("hover"), resp.hovered());
    let fill = if selected { SURFACE_3 } else { tint(SURFACE_3, 0.6 * hover) };
    ui.painter().set(bg, egui::Shape::rect_filled(rect, CornerRadius::same(6), fill));
    if selected {
        let bar = egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height()));
        ui.painter().rect_filled(bar.shrink2(egui::vec2(0.0, 4.0)), CornerRadius::same(1), PRIMARY);
    }
    (resp.on_hover_cursor(egui::CursorIcon::PointingHand), inner.inner)
}
