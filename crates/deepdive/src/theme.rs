//! Colour palettes (spec 5.12) and live theme switching.

use deepdive_core::config::ThemeChoice;
use eframe::egui::{self, Color32, Stroke, Theme, ThemePreference, Visuals};

pub struct Palette {
    pub page: Color32,
    pub surface: Color32,
    pub raised: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub highlight: Color32,
    pub good: Color32,
    pub warning: Color32,
    pub critical: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const DARK: Palette = Palette {
    page: rgb(0x0d, 0x0d, 0x0d),
    surface: rgb(0x1a, 0x1a, 0x19),
    raised: rgb(0x2c, 0x2c, 0x2a),
    border: rgb(0x38, 0x38, 0x35),
    text: rgb(0xf0, 0xef, 0xec),
    text_secondary: rgb(0xc3, 0xc2, 0xb7),
    muted: rgb(0x89, 0x87, 0x81),
    accent: rgb(0x3b, 0x8b, 0xdb),
    highlight: rgb(0xff, 0xb3, 0x47),
    good: rgb(0x0c, 0xa3, 0x0c),
    warning: rgb(0xfa, 0xb2, 0x19),
    critical: rgb(0xd0, 0x3b, 0x3b),
};

pub const LIGHT: Palette = Palette {
    page: rgb(0xf6, 0xf5, 0xf1),
    surface: rgb(0xff, 0xff, 0xff),
    raised: rgb(0xea, 0xe8, 0xe2),
    border: rgb(0xd2, 0xcf, 0xc6),
    text: rgb(0x1a, 0x1a, 0x19),
    text_secondary: rgb(0x4a, 0x49, 0x44),
    muted: rgb(0x68, 0x66, 0x60),
    accent: rgb(0x1f, 0x6f, 0xd1),
    highlight: rgb(0xff, 0xb3, 0x47),
    good: rgb(0x0a, 0x7a, 0x0a),
    warning: rgb(0xb3, 0x6b, 0x00),
    critical: rgb(0xb4, 0x2a, 0x2a),
};

pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

pub fn visuals(p: &Palette, dark: bool) -> Visuals {
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = p.surface;
    v.window_fill = p.surface;
    v.extreme_bg_color = p.page;
    v.faint_bg_color = p.raised;
    v.hyperlink_color = p.accent;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.selection.bg_fill = p.highlight;
    // Text on the orange selection background must stay dark in both themes.
    v.selection.stroke = Stroke::new(1.0, LIGHT.text);
    v.widgets.noninteractive.fg_stroke.color = p.text;
    v.widgets.noninteractive.bg_stroke.color = p.border;
    v.widgets.noninteractive.bg_fill = p.surface;
    v.widgets.inactive.fg_stroke.color = p.text_secondary;
    v.widgets.inactive.bg_fill = p.raised;
    v.widgets.inactive.weak_bg_fill = p.raised;
    v.widgets.hovered.bg_fill = p.border;
    v.widgets.hovered.weak_bg_fill = p.border;
    v.widgets.hovered.fg_stroke.color = p.text;
    // Pressed widgets also set the colour of `.strong()` text, which must stay readable on the panels.
    let pressed = if dark { p.accent } else { p.border };
    v.widgets.active.bg_fill = pressed;
    v.widgets.active.weak_bg_fill = pressed;
    v.widgets.active.fg_stroke.color = if dark { Color32::WHITE } else { p.text };
    v.widgets.open.bg_fill = p.raised;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.critical;
    v
}

/// Sets the theme preference and the visuals of both themes, so "System" follows the OS live.
pub fn apply(ctx: &egui::Context, choice: ThemeChoice) {
    ctx.set_theme(match choice {
        ThemeChoice::System => ThemePreference::System,
        ThemeChoice::Light => ThemePreference::Light,
        ThemeChoice::Dark => ThemePreference::Dark,
    });
    ctx.set_visuals_of(Theme::Dark, visuals(&DARK, true));
    ctx.set_visuals_of(Theme::Light, visuals(&LIGHT, false));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lin(c: u8) -> f32 {
        let c = c as f32 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(c: egui::Color32) -> f32 {
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn palettes_use_logo_colors() {
        assert_eq!(DARK.accent, egui::Color32::from_rgb(0x3b, 0x8b, 0xdb));
        assert_eq!(LIGHT.accent, egui::Color32::from_rgb(0x1f, 0x6f, 0xd1));
        let orange = egui::Color32::from_rgb(0xff, 0xb3, 0x47);
        assert_eq!(DARK.highlight, orange);
        assert_eq!(LIGHT.highlight, orange);
        assert_eq!(DARK.page, egui::Color32::from_rgb(0x0d, 0x0d, 0x0d));
        assert_eq!(LIGHT.page, egui::Color32::from_rgb(0xf6, 0xf5, 0xf1));
    }

    #[test]
    fn text_contrast_is_readable() {
        for p in [&DARK, &LIGHT] {
            assert!(contrast(p.text, p.page) >= 7.0);
            assert!(contrast(p.text, p.surface) >= 7.0);
            assert!(contrast(p.muted, p.page) >= 4.5);
        }
    }

    #[test]
    fn strong_text_is_readable_on_the_panels() {
        // egui draws `.strong()` text in the colour of pressed widgets: it must not vanish on the page
        for (p, dark) in [(&DARK, true), (&LIGHT, false)] {
            let v = visuals(p, dark);
            assert!(contrast(v.strong_text_color(), p.surface) >= 7.0, "dark={dark}");
            assert!(contrast(v.strong_text_color(), p.page) >= 7.0, "dark={dark}");
        }
    }

    #[test]
    fn visuals_follow_palette() {
        let v = visuals(&DARK, true);
        assert!(v.dark_mode);
        assert_eq!(v.panel_fill, DARK.surface);
        assert_eq!(v.selection.bg_fill, DARK.highlight);
        let l = visuals(&LIGHT, false);
        assert!(!l.dark_mode);
        assert_eq!(l.selection.bg_fill, LIGHT.highlight);
        assert_eq!(palette(true).accent, DARK.accent);
        assert_eq!(palette(false).page, LIGHT.page);
    }

    #[test]
    fn apply_sets_both_themes() {
        let ctx = egui::Context::default();
        apply(&ctx, deepdive_core::config::ThemeChoice::Light);
        assert_eq!(ctx.options(|o| o.theme_preference), egui::ThemePreference::Light);
        apply(&ctx, deepdive_core::config::ThemeChoice::System);
        assert_eq!(ctx.options(|o| o.theme_preference), egui::ThemePreference::System);
    }
}
