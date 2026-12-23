//! Applies [`Settings`] to an egui context (ADR-0037): the active theme's
//! visuals, the zoom factor and animation time. Pure functions of the
//! settings, so results are deterministic and testable.

use crate::settings::{Settings, Theme};
use eframe::egui::{self, Color32, Stroke};

/// WCAG relative luminance of an sRGB colour.
pub fn relative_luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// WCAG contrast ratio (1..21) between two colours.
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The egui theme (dark/light base) a Studio theme is built on.
pub fn base(theme: Theme) -> egui::Theme {
    match theme {
        Theme::Light => egui::Theme::Light,
        Theme::Dark | Theme::HighContrast => egui::Theme::Dark,
    }
}

/// Visuals for a Studio theme.
pub fn visuals(theme: Theme) -> egui::Visuals {
    match theme {
        Theme::Dark => egui::Visuals::dark(),
        Theme::Light => egui::Visuals::light(),
        Theme::HighContrast => high_contrast(),
    }
}

const HC_FOCUS: Color32 = Color32::from_rgb(255, 221, 0);

fn high_contrast() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    let white = Color32::WHITE;
    let black = Color32::BLACK;
    v.override_text_color = Some(white);
    v.weak_text_alpha = 1.0;
    v.panel_fill = black;
    v.window_fill = black;
    v.extreme_bg_color = black;
    v.faint_bg_color = Color32::from_gray(32);
    v.window_stroke = Stroke::new(2.0, white);
    v.hyperlink_color = Color32::from_rgb(120, 200, 255);
    v.warn_fg_color = Color32::from_rgb(255, 190, 0);
    v.error_fg_color = Color32::from_rgb(255, 110, 110);
    // The focus ring and selected items: thick and yellow.
    v.selection.bg_fill = Color32::from_rgb(0, 70, 150);
    v.selection.stroke = Stroke::new(3.0, HC_FOCUS);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = black;
    w.noninteractive.weak_bg_fill = black;
    w.noninteractive.bg_stroke = Stroke::new(1.5, Color32::from_gray(200));
    w.noninteractive.fg_stroke = Stroke::new(1.5, white);
    w.inactive.bg_fill = Color32::from_gray(20);
    w.inactive.weak_bg_fill = Color32::from_gray(20);
    w.inactive.bg_stroke = Stroke::new(2.0, white);
    w.inactive.fg_stroke = Stroke::new(2.0, white);
    w.hovered.bg_fill = Color32::from_gray(60);
    w.hovered.weak_bg_fill = Color32::from_gray(60);
    w.hovered.bg_stroke = Stroke::new(3.0, HC_FOCUS);
    w.hovered.fg_stroke = Stroke::new(2.0, white);
    w.active.bg_fill = Color32::from_gray(90);
    w.active.weak_bg_fill = Color32::from_gray(90);
    w.active.bg_stroke = Stroke::new(3.0, HC_FOCUS);
    w.active.fg_stroke = Stroke::new(2.5, white);
    w.open.bg_fill = Color32::from_gray(40);
    w.open.weak_bg_fill = Color32::from_gray(40);
    w.open.bg_stroke = Stroke::new(2.0, white);
    w.open.fg_stroke = Stroke::new(2.0, white);
    v
}

/// Make `ctx` look and scale as `s` says.
pub fn apply(ctx: &egui::Context, s: &Settings) {
    let theme = base(s.theme);
    ctx.set_theme(theme);
    let mut style = theme.default_style();
    style.visuals = visuals(s.theme);
    if s.reduce_motion {
        style.animation_time = 0.0;
    }
    ctx.set_style_of(theme, style);
    ctx.set_zoom_factor(crate::settings::clamp_scale(s.ui_scale));
}
