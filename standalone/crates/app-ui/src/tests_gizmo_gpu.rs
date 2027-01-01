//! The gizmo is really drawn (ADR-0074): Studio's own viewport rendered
//! offscreen through a real `RenderState` (llvmpipe in CI), probing the
//! pixels where the gizmo's arrows must be.

use crate::gizmo_math::{Handle, Mode};
use crate::settings::{HeatPalette, Theme};
use crate::studio::Studio;
use crate::tests::registry;
use crate::tests_gizmo::doc;
use crate::tests_viewport_gpu::{gpu_lock, render_state};
use eframe::egui;
use eframe::egui_wgpu::RenderState;
use glam::Vec2;

const PX: [u32; 2] = [640, 400];

fn studio(rs: &RenderState) -> Studio {
    let mut s = Studio::new(registry());
    s.workflow.show_landmarks = false;
    s.doc = doc();
    let ctx = egui::Context::default();
    for _ in 0..3 {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| s.show(ui, Some(rs)));
        out.textures_delta.clear();
    }
    // The offscreen image is PX: lay the gizmo out for it.
    s.gizmo.view_pts = Some(Vec2::new(PX[0] as f32, PX[1] as f32));
    s
}

fn pixel(px: &[u8], p: Vec2) -> [u8; 3] {
    let (x, y) = ((p.x.round() as i64).clamp(0, i64::from(PX[0]) - 1) as usize, (p.y.round() as i64).clamp(0, i64::from(PX[1]) - 1) as usize);
    let i = (y * PX[0] as usize + x) * 4;
    [px[i], px[i + 1], px[i + 2]]
}

/// The most extreme pixel around `p` (within 3 px) for which `score` is best.
fn best(px: &[u8], p: Vec2, score: impl Fn([u8; 3]) -> i32) -> [u8; 3] {
    let mut out = pixel(px, p);
    for dy in -3..=3 {
        for dx in -3..=3 {
            let c = pixel(px, p + Vec2::new(dx as f32, dy as f32));
            if score(c) > score(out) {
                out = c;
            }
        }
    }
    out
}

/// Like [`best`], among the pixels that differ between on and off (the grid
/// draws its own coloured axes: only what the gizmo changed counts).
fn best_changed(on: &[u8], off: &[u8], p: Vec2, score: impl Fn([u8; 3]) -> i32) -> Option<[u8; 3]> {
    let mut out: Option<[u8; 3]> = None;
    for dy in -4..=4 {
        for dx in -4..=4 {
            let q = p + Vec2::new(dx as f32, dy as f32);
            let (a, b) = (pixel(on, q), pixel(off, q));
            if (0..3).any(|c| a[c].abs_diff(b[c]) > 8) && out.is_none_or(|o| score(a) > score(o)) {
                out = Some(a);
            }
        }
    }
    out
}

fn red(c: [u8; 3]) -> i32 {
    i32::from(c[0]) - i32::from(c[1]).max(i32::from(c[2]))
}

fn green(c: [u8; 3]) -> i32 {
    i32::from(c[1]) - i32::from(c[0]).max(i32::from(c[2]))
}

fn blue(c: [u8; 3]) -> i32 {
    i32::from(c[2]) - i32::from(c[0]).max(i32::from(c[1]))
}

fn render(s: &mut Studio, rs: &RenderState) -> Vec<u8> {
    s.render_viewport_pixels(rs, PX).expect("viewport rendered")
}

#[test]
fn the_gizmo_is_drawn_in_axis_colours_and_lights_up_on_hover() {
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let mut s = studio(&rs);
    s.gizmo.mode = None;
    let off = render(&mut s, &rs);
    s.gizmo.mode = Some(Mode::Translate);
    let on = render(&mut s, &rs);
    let (f, len, _) = s.gizmo_probe().expect("a bone is selected");
    let pts: Vec<Vec2> = [(0, 0.8), (2, 0.8), (1, 1.2)].iter().map(|&(i, k)| s.gizmo_screen(f.origin + f.axes[i] * k * len).unwrap()).collect();
    let (px_x, px_z, px_y) = (pts[0], pts[1], pts[2]);

    let differing = on.as_chunks::<4>().0.iter().zip(off.as_chunks::<4>().0).filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 8)).count();
    assert!(differing > 150, "the gizmo adds pixels to the viewport ({differing})");

    // The arrows: red X, green Y (past the bones, away from them), blue Z.
    let x = best_changed(&on, &off, px_x, red).expect("the gizmo changed pixels at the X arrow");
    assert!(red(x) > 60, "X arrow is red: {x:?}");
    let z = best_changed(&on, &off, px_z, blue).expect("the gizmo changed pixels at the Z arrow");
    assert!(blue(z) > 60, "Z arrow is blue: {z:?}");
    let y = best_changed(&on, &off, px_y, green).expect("the gizmo changed pixels at the Y arrow");
    assert!(green(y) > 40, "the Y axis letter and arrow tip are green: {y:?}");

    // Hover: the highlight colour (yellow) replaces the axis colour.
    s.gizmo.hover = Some(Handle::Axis(0));
    let hot = render(&mut s, &rs);
    let h = best_changed(&hot, &off, px_x, |c| i32::from(c[0]).min(i32::from(c[1])) - i32::from(c[2])).expect("hover changed pixels");
    assert!(i32::from(h[0]).min(i32::from(h[1])) - i32::from(h[2]) > 60, "hovered X arrow is yellow: {h:?}");
    s.gizmo.hover = None;

    // Rotate and scale draw something else.
    s.gizmo.mode = Some(Mode::Rotate);
    let rot = render(&mut s, &rs);
    assert_ne!(rot, on);
    s.gizmo.mode = Some(Mode::Scale);
    let sc = render(&mut s, &rs);
    assert_ne!(sc, on);
    assert_ne!(sc, rot);
}

#[test]
fn the_colour_blind_palette_and_high_contrast_change_the_gizmo() {
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let mut s = studio(&rs);
    let classic = render(&mut s, &rs);
    let (f, len, _) = s.gizmo_probe().unwrap();
    let p = s.gizmo_screen(f.origin + f.axes[0] * 0.8 * len).unwrap();
    let c0 = best(&classic, p, red);

    let mut set = s.settings.clone();
    set.palette = HeatPalette::ColorblindSafe;
    s.set_settings(set);
    let safe = render(&mut s, &rs);
    let c1 = best(&safe, p, red);
    assert_ne!(c0, c1, "the X arrow has a different colour in the colour-blind palette: {c0:?} vs {c1:?}");
    assert!(red(c1) > 40, "vermillion stays distinguishable from the background: {c1:?}");

    let mut set = s.settings.clone();
    set.theme = Theme::HighContrast;
    s.set_settings(set);
    let bold = render(&mut s, &rs);
    let count = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|c| red([c[0], c[1], c[2]]) > 40).count();
    assert!(count(&bold) > count(&safe), "high contrast draws heavier lines ({} vs {})", count(&bold), count(&safe));
}

#[test]
fn no_gizmo_without_a_selected_bone() {
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let mut s = studio(&rs);
    let with = render(&mut s, &rs);
    s.doc.selection = None;
    let without = render(&mut s, &rs);
    assert_ne!(with, without, "the gizmo and the bone highlight go with the selection");
}
