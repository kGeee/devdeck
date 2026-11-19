//! Design tokens, lifted from the web app's globals.css: neutral near-black
//! surfaces, one restrained green accent, and a real border hierarchy.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0b);
pub const SURFACE: Color32 = Color32::from_rgb(0x10, 0x10, 0x12);
pub const SURFACE_2: Color32 = Color32::from_rgb(0x17, 0x17, 0x1a);
pub const SURFACE_3: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x22);
pub const FG: Color32 = Color32::from_rgb(0xe9, 0xe9, 0xec);
pub const MUTED: Color32 = Color32::from_rgb(0x9a, 0x9a, 0xa3);
pub const MUTED_2: Color32 = Color32::from_rgb(0x85, 0x85, 0x8f);
pub const BORDER: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x22);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x2d, 0x2d, 0x34);
pub const ACCENT: Color32 = Color32::from_rgb(0x3f, 0xb9, 0x50);
pub const ACCENT_FG: Color32 = Color32::from_rgb(0x05, 0x13, 0x0a);
pub const AMBER: Color32 = Color32::from_rgb(0xd2, 0x99, 0x22);
pub const RED: Color32 = Color32::from_rgb(0xf0, 0x61, 0x6d);
pub const BLUE: Color32 = Color32::from_rgb(0x58, 0xa6, 0xff);
pub const VIOLET: Color32 = Color32::from_rgb(0xa3, 0x71, 0xf7);

pub fn tint(c: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (alpha * 255.0) as u8)
}

/// Use the system's own typefaces where they exist (San Francisco on macOS),
/// so the app reads as native and has the arrows and symbols the UI uses.
/// egui's bundled fonts stay as the fallback for anything they lack, and as
/// the only fonts on other systems.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut add = |name: &str, path: &str, family: FontFamily| {
        let Ok(bytes) = std::fs::read(path) else { return };
        fonts.font_data.insert(name.to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        fonts.families.entry(family).or_default().insert(0, name.to_owned());
    };
    add("system-ui", "/System/Library/Fonts/SFNS.ttf", FontFamily::Proportional);
    add("system-mono", "/System/Library/Fonts/SFNSMono.ttf", FontFamily::Monospace);
    ctx.set_fonts(fonts);
}

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Heading, FontId::new(17.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(12.5, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    // Scroll bars stay out of the way: thin, floating over the content, and
    // invisible until the pointer is over the area.
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating_allocated_width = 0.0;
    style.spacing.scroll.dormant_handle_opacity = 0.0;
    style.spacing.scroll.dormant_background_opacity = 0.0;
    style.spacing.scroll.active_background_opacity = 0.0;
    style.spacing.scroll.interact_background_opacity = 0.0;
    style.spacing.scroll.active_handle_opacity = 0.35;
    style.spacing.scroll.interact_handle_opacity = 0.6;
    style.animation_time = 0.12;

    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = SURFACE;
    v.window_fill = SURFACE_2;
    v.extreme_bg_color = BG;
    v.faint_bg_color = SURFACE_2;
    v.code_bg_color = SURFACE_2;
    v.window_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.selection.bg_fill = tint(ACCENT, 0.28);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = BLUE;
    v.override_text_color = None;
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;

    let r = CornerRadius::same(6);
    v.widgets.noninteractive.bg_fill = SURFACE;
    v.widgets.noninteractive.weak_bg_fill = SURFACE;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.noninteractive.corner_radius = r;

    v.widgets.inactive.bg_fill = SURFACE_2;
    v.widgets.inactive.weak_bg_fill = SURFACE_2;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, MUTED);
    v.widgets.inactive.corner_radius = r;

    v.widgets.hovered.bg_fill = SURFACE_3;
    v.widgets.hovered.weak_bg_fill = SURFACE_3;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x3a, 0x3a, 0x42));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.hovered.corner_radius = r;
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = SURFACE_3;
    v.widgets.active.weak_bg_fill = SURFACE_3;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.active.corner_radius = r;
    v.widgets.active.expansion = 0.0;

    v.widgets.open = v.widgets.active;
    ctx.set_style(style);
}
