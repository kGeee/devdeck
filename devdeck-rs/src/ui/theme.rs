//! Design tokens, lifted from the web app's globals.css: neutral near-black
//! surfaces, one restrained green accent, and a real border hierarchy.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

// Graphite neutrals with a slight blue bias (the overhaul concept, pass 02).
pub const BG: Color32 = Color32::from_rgb(0x0d, 0x0f, 0x12);
pub const RAIL: Color32 = Color32::from_rgb(0x0b, 0x0d, 0x10);
pub const SURFACE: Color32 = Color32::from_rgb(0x14, 0x17, 0x1c);
pub const SURFACE_2: Color32 = Color32::from_rgb(0x1a, 0x1e, 0x24);
pub const SURFACE_3: Color32 = Color32::from_rgb(0x22, 0x27, 0x30);
pub const FG: Color32 = Color32::from_rgb(0xe8, 0xeb, 0xf0);
pub const FG_2: Color32 = Color32::from_rgb(0xb9, 0xc0, 0xcc);
pub const MUTED: Color32 = Color32::from_rgb(0x8b, 0x94, 0xa3);
pub const MUTED_2: Color32 = Color32::from_rgb(0x6e, 0x77, 0x86);
pub const BORDER: Color32 = Color32::from_rgb(0x23, 0x28, 0x31);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x2e, 0x34, 0x40);
/// Success and "running fine". Actions use PRIMARY.
pub const ACCENT: Color32 = Color32::from_rgb(0x4c, 0xc3, 0x8a);
pub const ACCENT_FG: Color32 = Color32::from_rgb(0x05, 0x13, 0x0a);
/// "You can act here": primary buttons, selection, focus.
pub const PRIMARY: Color32 = Color32::from_rgb(0x7a, 0xa2, 0xff);
pub const PRIMARY_INK: Color32 = Color32::from_rgb(0x0b, 0x14, 0x30);
pub const AMBER: Color32 = Color32::from_rgb(0xe5, 0xa5, 0x4b);
pub const RED: Color32 = Color32::from_rgb(0xf0, 0x70, 0x7a);
pub const BLUE: Color32 = Color32::from_rgb(0x7a, 0xa2, 0xff);
pub const VIOLET: Color32 = Color32::from_rgb(0xb0, 0x8c, 0xff);

/// `c` at `alpha` opacity, as a CSS `rgb(… / alpha)` would show it.
///
/// egui blends in gamma space, which makes a low alpha read far stronger than
/// the same value in the browser: 0.05 lands near 0.26 on screen (measured
/// from the app's own framebuffer). The tokens here come from the web app,
/// so undo that curve to keep washes and selections as faint as designed.
pub fn tint(c: Color32, alpha: f32) -> Color32 {
    let a = alpha.clamp(0.0, 1.0).powf(2.2);
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a * 255.0).round() as u8)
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
    // Line icons (Phosphor), as a fallback font: `egui_phosphor::regular::*`.
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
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
    v.selection.bg_fill = tint(PRIMARY, 0.28);
    v.selection.stroke = Stroke::new(1.0_f32, PRIMARY);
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
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, PRIMARY);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, FG);
    v.widgets.active.corner_radius = r;
    v.widgets.active.expansion = 0.0;

    v.widgets.open = v.widgets.active;
    // DevDeck is dark-only. egui keeps a style per theme and follows the
    // system's appearance, so with macOS in light mode a bare set_style left
    // text fields, bold text and the ⌘K panel in egui's light colours. Pin
    // the theme and give both slots the same style.
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}
