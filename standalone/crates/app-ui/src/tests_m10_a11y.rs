//! M10 accessibility settings (spec §6.6.6, §13; ADR-0037): the settings
//! model and its file, the palettes, the themes' contrast, applying them to
//! egui, and the Settings window through AccessKit and the keyboard. Data
//! directories are injected temp dirs; the real user data dir is untouched.

use crate::settings::{self, HeatPalette, Settings, Theme};
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use crate::theme;
use eframe::egui;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output.accesskit_update.as_ref().expect("accesskit").nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

/// Accessible name of the node that has keyboard focus.
fn focused_label(out: &egui::FullOutput) -> Option<String> {
    let u = out.platform_output.accesskit_update.as_ref()?;
    u.nodes.iter().find(|(id, _)| *id == u.focus).and_then(|(_, n)| n.label().map(str::to_string))
}

fn key(k: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers }
}

// ------------------------------------------------------------ model / file

#[test]
fn settings_round_trip_and_defaults() {
    let s = Settings { theme: Theme::HighContrast, palette: HeatPalette::ColorblindSafe, ui_scale: 1.5, reduce_motion: true, show_textures: false, show_getting_started: false, offer_place_on_grid: false, gizmo_snap_distance: 0.25, gizmo_snap_degrees: 5.0, gizmo_snap_scale: 0.05, motion_library: Some(std::path::PathBuf::from(r"D:\My motions\Mixamo")) };
    let back = Settings::parse(&s.to_json());
    assert!(back.notes.is_empty(), "{:?}", back.notes);
    assert_eq!(back.settings, s);
    assert!(s.to_json().contains("\"version\": 1"));
    let d = Settings::parse("{}");
    assert_eq!(d.settings, Settings::default());
    assert!(d.notes.is_empty());
}

#[test]
fn bad_values_are_reported_and_good_ones_kept() {
    let l = Settings::parse(r#"{"version":1,"theme":"Neon","palette":"ColorblindSafe","ui_scale":9.0,"reduce_motion":"yes","future_option":3}"#);
    assert_eq!(l.settings.theme, Theme::Dark, "unknown theme falls back");
    assert_eq!(l.settings.palette, HeatPalette::ColorblindSafe, "the valid field survives");
    assert_eq!(l.settings.ui_scale, settings::MAX_UI_SCALE, "clamped");
    assert!(!l.settings.reduce_motion);
    let all = l.notes.join("\n");
    for want in ["unknown theme", "ui_scale 9", "invalid reduce_motion", "future_option"] {
        assert!(all.contains(want), "missing note {want:?} in {all}");
    }
    let newer = Settings::parse(r#"{"version":7,"theme":"Light"}"#);
    assert_eq!(newer.settings.theme, Theme::Light);
    assert!(newer.notes.iter().any(|n| n.contains("newer")), "{:?}", newer.notes);
    assert_eq!(settings::clamp_scale(f32::NAN), 1.0);
    assert_eq!(settings::clamp_scale(0.1), settings::MIN_UI_SCALE);
}

#[test]
fn missing_file_is_silent_and_corrupt_file_is_kept_and_reported() {
    let dir = tmp("settings_file");
    let path = dir.join(settings::SETTINGS_FILE);
    let l = Settings::load(&path);
    assert_eq!(l.settings, Settings::default());
    assert!(l.notes.is_empty(), "a first start says nothing");

    std::fs::write(&path, b"{ not json").unwrap();
    let mut s = Studio::new(registry());
    s.enable_settings_file(&path);
    assert_eq!(s.settings, Settings::default());
    assert!(s.status.contains("not valid JSON"), "{}", s.status);
    assert!(dir.join("settings.json.invalid").is_file(), "the corrupt file is kept, not dropped");
    assert!(!path.exists());

    // Changing a setting writes the file; the next start reads it back.
    let mut changed = s.settings.clone();
    changed.palette = HeatPalette::ColorblindSafe;
    s.set_settings(changed);
    let mut s2 = Studio::new(registry());
    s2.enable_settings_file(&path);
    assert_eq!(s2.settings.palette, HeatPalette::ColorblindSafe);
    assert_eq!(s2.status, "Ready", "a valid file adds no note");
}

// ------------------------------------------------------------ palettes

#[test]
fn classic_palette_is_unchanged_and_colorblind_ramp_is_monotonic() {
    for i in 0..=20 {
        let w = i as f32 / 20.0;
        assert_eq!(crate::paint_mode::heat_color(w), settings::heat_color(HeatPalette::Classic, w));
    }
    let mut last = -1.0;
    for i in 0..=100 {
        let l = settings::luminance(settings::heat_color(HeatPalette::ColorblindSafe, i as f32 / 100.0));
        assert!(l > last, "viridis luminance must rise with weight (step {i}: {l} <= {last})");
        last = l;
    }
    let (lo, hi) = (settings::heat_color(HeatPalette::ColorblindSafe, 0.0), settings::heat_color(HeatPalette::ColorblindSafe, 1.0));
    assert!(settings::luminance(hi) - settings::luminance(lo) > 0.6, "dark to bright: readable without hue");
    assert_eq!(settings::heat_color(HeatPalette::ColorblindSafe, f32::NAN), lo);
    let (flag, rest) = settings::problem_colors(HeatPalette::ColorblindSafe);
    assert!(settings::luminance(flag) > 2.0 * settings::luminance(rest), "flagged vertices differ by brightness");
}

#[test]
fn the_heatmap_follows_the_palette() {
    let mut s = Studio::new(registry());
    s.doc = crate::tests_m3::bound();
    let mesh = crate::tests_m3::MESH;
    s.paint = Some(crate::paint_mode::WeightPaint::new(&s.doc, mesh).unwrap());
    s.evaluate();
    s.update_heatmap();
    let i = s.doc.mesh_index(mesh).unwrap();
    let classic = s.view.colors[i].clone().unwrap();
    let mut cb = s.settings.clone();
    cb.palette = HeatPalette::ColorblindSafe;
    s.set_settings(cb);
    s.update_heatmap();
    let safe = s.view.colors[i].clone().unwrap();
    assert_ne!(classic, safe, "switching the palette recolours the heatmap");
    let p = s.paint.as_ref().unwrap();
    assert_eq!(safe, p.colors_with(HeatPalette::ColorblindSafe));
}

// ------------------------------------------------------------ themes

#[test]
fn themes_meet_contrast_targets_and_high_contrast_is_thicker() {
    for t in Theme::ALL {
        let v = theme::visuals(t);
        let ratio = theme::contrast_ratio(v.text_color(), v.panel_fill);
        let need = if t == Theme::HighContrast { 7.0 } else { 4.5 };
        assert!(ratio >= need, "{t:?}: text/panel contrast {ratio:.2} < {need}");
    }
    let hc = theme::visuals(Theme::HighContrast);
    let dark = theme::visuals(Theme::Dark);
    assert!(theme::contrast_ratio(hc.text_color(), hc.panel_fill) > 20.0, "white on black");
    assert!(hc.widgets.inactive.bg_stroke.width > dark.widgets.inactive.bg_stroke.width, "visible widget outlines");
    assert!(hc.selection.stroke.width >= 3.0, "thick focus/selection ring");
    // The focus ring (active stroke) stands out against the panel.
    assert!(theme::contrast_ratio(hc.widgets.active.bg_stroke.color, hc.panel_fill) >= 7.0);
    assert!(theme::contrast_ratio(hc.widgets.hovered.bg_stroke.color, hc.panel_fill) >= 7.0);
    assert!(!theme::visuals(Theme::Light).dark_mode);
}

#[test]
fn applying_settings_changes_theme_zoom_and_motion() {
    let ctx = egui::Context::default();
    let s = Settings { theme: Theme::HighContrast, palette: HeatPalette::Classic, ui_scale: 1.5, reduce_motion: true, ..Settings::default() };
    theme::apply(&ctx, &s);
    // The zoom factor is taken over at the start of the next pass.
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    assert_eq!(ctx.theme(), egui::Theme::Dark);
    assert_eq!(ctx.global_style().visuals.panel_fill, egui::Color32::BLACK);
    assert_eq!(ctx.global_style().animation_time, 0.0);
    assert!((ctx.zoom_factor() - 1.5).abs() < 1e-6, "zoom {}", ctx.zoom_factor());
    theme::apply(&ctx, &Settings { theme: Theme::Light, ..Settings::default() });
    let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
    out.textures_delta.clear();
    assert_eq!(ctx.theme(), egui::Theme::Light);
    assert!(!ctx.global_style().visuals.dark_mode);
    assert!(ctx.global_style().animation_time > 0.0);
    assert!((ctx.zoom_factor() - 1.0).abs() < 1e-6);
}

// ------------------------------------------------------------ the window

#[test]
fn settings_window_controls_are_labelled_and_changes_take_effect() {
    let dir = tmp("settings_ui");
    let path = dir.join(settings::SETTINGS_FILE);
    let mut s = Studio::new(registry());
    s.enable_settings_file(&path);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    // Ctrl+, opens the window (keyboard path, no mouse).
    run_ui(&mut s, &ctx, vec![key(egui::Key::Comma, egui::Modifiers::COMMAND)]);
    assert!(s.show_settings, "Ctrl+, opens Settings");
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls = labels(&out);
    for want in [
        "Settings",
        "Theme: Dark",
        "Theme: Light",
        "Theme: High contrast",
        "Heatmap palette: Classic (blue to red)",
        "Heatmap palette: Colour-blind safe (viridis)",
        "UI scale",
        "Reduce motion (no animations)",
        "Reset to defaults",
        "Close",
    ] {
        assert!(ls.iter().any(|l| l == want), "missing accessible label {want:?} in {ls:?}");
    }
    assert!(ls.iter().any(|l| l.starts_with("Heatmap ramp preview, Classic")), "the ramp is described in words: {ls:?}");

    // A change takes effect on the next frame and is persisted.
    s.set_settings(Settings { theme: Theme::HighContrast, palette: HeatPalette::ColorblindSafe, ui_scale: 1.25, reduce_motion: true, ..Settings::default() });
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    assert_eq!(ctx.global_style().visuals.panel_fill, egui::Color32::BLACK);
    assert!((ctx.zoom_factor() - 1.25).abs() < 1e-6);
    assert!(labels(&out).iter().any(|l| l.starts_with("Heatmap ramp preview, Colour-blind safe")));
    assert_eq!(Settings::load(&path).settings, s.settings, "saved to settings.json");

    // Esc closes it.
    run_ui(&mut s, &ctx, vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    assert!(!s.show_settings);
}

#[test]
fn the_viewport_orbits_pans_and_zooms_from_the_keyboard() {
    let mut s = Studio::new(registry());
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, vec![]);
    let none = egui::Modifiers::NONE;
    let (yaw, target, dist) = (s.camera.yaw, s.camera.target, s.camera.distance);
    run_ui(&mut s, &ctx, vec![key(egui::Key::ArrowLeft, none)]);
    assert_ne!(s.camera.yaw, yaw, "Left arrow orbits");
    assert_eq!(s.camera.target, target);
    run_ui(&mut s, &ctx, vec![key(egui::Key::ArrowUp, egui::Modifiers::SHIFT)]);
    assert_ne!(s.camera.target, target, "Shift+Up pans");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Plus, none)]);
    assert!(s.camera.distance < dist, "+ zooms in");
    let d = s.camera.distance;
    run_ui(&mut s, &ctx, vec![key(egui::Key::Minus, none)]);
    assert!(s.camera.distance > d, "- zooms out");

    // While a widget has keyboard focus, arrows belong to it, not the camera.
    s.show_settings = true;
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Tab, none)]);
    assert!(ctx.memory(|m| m.focused()).is_some());
    let yaw = s.camera.yaw;
    run_ui(&mut s, &ctx, vec![key(egui::Key::ArrowLeft, none)]);
    assert_eq!(s.camera.yaw, yaw, "focused widget keeps the arrow keys");
}

#[test]
fn settings_are_reachable_and_operable_with_tab_and_space() {
    let mut s = Studio::new(registry());
    s.show_settings = true;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![]);
    // Walk the focus with Tab until it lands on the High contrast option.
    let mut seen = Vec::new();
    let mut reached = false;
    for _ in 0..300 {
        let out = run_ui(&mut s, &ctx, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
        let f = focused_label(&out);
        if f.as_deref() == Some("Theme: High contrast") {
            reached = true;
            break;
        }
        if let Some(f) = f {
            seen.push(f);
        }
    }
    assert!(reached, "Tab never reached the theme option; focus visited {seen:?}");
    assert!(ctx.memory(|m| m.focused()).is_some(), "keyboard focus is held (and drawn) by a widget");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Space, egui::Modifiers::NONE)]);
    assert_eq!(s.settings.theme, Theme::HighContrast, "Space selects the focused option");
    run_ui(&mut s, &ctx, vec![]);
    assert_eq!(ctx.global_style().visuals.panel_fill, egui::Color32::BLACK, "and the theme is applied");
}

#[test]
fn the_textures_display_toggle_defaults_on_and_persists() {
    assert!(Settings::default().show_textures);
    let off = Settings { show_textures: false, ..Settings::default() };
    assert!(off.to_json().contains("\"show_textures\": false"));
    let l = Settings::parse(&off.to_json());
    assert!(!l.settings.show_textures && l.notes.is_empty(), "{:?}", l.notes);
    let bad = Settings::parse(r#"{"version":1,"show_textures":3}"#);
    assert!(bad.settings.show_textures, "an invalid value keeps the default");
    assert!(bad.notes.iter().any(|n| n.contains("show_textures")), "{:?}", bad.notes);
}
