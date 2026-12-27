//! Fit skeleton to model landmarks are really drawn (ADR-0073 amendment):
//! Studio's viewport rendered offscreen through a real `RenderState`
//! (llvmpipe in CI), probing the pixels at the markers: placed green,
//! automatic grey, the one waiting for a click orange.

use crate::studio::Studio;
use crate::tests::registry;
use crate::tests_fit_skeleton::{Tmp, bwskel, model};
use crate::tests_viewport_gpu::{gpu_lock, render_state};
use eframe::egui;
use eframe::egui_wgpu::RenderState;
use glam::{Vec2, Vec3};

const PX: [u32; 2] = [640, 400];

fn studio(rs: &RenderState, file: &std::path::Path) -> Studio {
    let mut s = Studio::new(registry());
    s.workflow.show_landmarks = false;
    s.doc = crate::document::Document::from_scene(model(1.0), None);
    assert!(s.open_fit_file(file), "{}", s.status);
    let ctx = egui::Context::default();
    for _ in 0..3 {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| s.show(ui, Some(rs)));
        out.textures_delta.clear();
    }
    s.camera = bw_render::OrbitCamera { target: Vec3::new(0.0, 1.0, 0.0), distance: 4.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    s.camera.frame(Vec3::new(-0.9, 0.0, -0.3), Vec3::new(0.9, 1.9, 0.3));
    s
}

fn pixel(px: &[u8], p: Vec2) -> [u8; 3] {
    let (x, y) = ((p.x.round() as i64).clamp(0, i64::from(PX[0]) - 1) as usize, (p.y.round() as i64).clamp(0, i64::from(PX[1]) - 1) as usize);
    let i = (y * PX[0] as usize + x) * 4;
    [px[i], px[i + 1], px[i + 2]]
}

/// Among the pixels within `reach` of `p` that differ between `on` and
/// `off`, the one `score` likes best.
fn best_changed(on: &[u8], off: &[u8], p: Vec2, reach: i32, score: impl Fn([u8; 3]) -> i32) -> Option<[u8; 3]> {
    let mut out: Option<[u8; 3]> = None;
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let q = p + Vec2::new(dx as f32, dy as f32);
            let (a, b) = (pixel(on, q), pixel(off, q));
            if (0..3).any(|c| a[c].abs_diff(b[c]) > 8) && out.is_none_or(|o| score(a) > score(o)) {
                out = Some(a);
            }
        }
    }
    out
}

fn green(c: [u8; 3]) -> i32 {
    i32::from(c[1]) - i32::from(c[0]).max(i32::from(c[2]))
}

/// Orange: red well above blue, green in between.
fn orange(c: [u8; 3]) -> i32 {
    (i32::from(c[0]) - i32::from(c[2])).min(i32::from(c[1]) - i32::from(c[2]))
}

/// Grey: how far from coloured (higher = greyer).
fn grey(c: [u8; 3]) -> i32 {
    let (lo, hi) = (c.iter().min().copied().unwrap_or(0), c.iter().max().copied().unwrap_or(0));
    i32::from(lo) - 2 * i32::from(hi - lo)
}

fn screen(s: &Studio, p: [f64; 3]) -> Vec2 {
    s.camera.project(Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32), Vec2::new(PX[0] as f32, PX[1] as f32)).expect("on screen").0
}

#[test]
fn fit_landmarks_are_drawn_in_their_state_colours() {
    let _gpu = gpu_lock();
    let Some(rs) = render_state() else { return };
    let t = Tmp::new("markers_gpu");
    let file = bwskel(&t.0);
    let mut s = studio(&rs, &file);
    // hand.L placed (green) at its arm tip, hand.R waiting (orange), the
    // others automatic (grey).
    let d = s.fit.as_mut().unwrap();
    d.landmarks.iter_mut().find(|l| l.joint == "hand.L").expect("hand.L row").at = Some([0.72, 1.42, 0.0]);
    d.placing = Some("hand.R".into());
    s.refresh_fit_preview();
    let markers = s.fit.as_ref().unwrap().markers();
    let r = s.fit.as_ref().unwrap().preview.as_ref().unwrap().radius;
    let at = |name: &str| markers.iter().find(|m| m.0 == name).unwrap_or_else(|| panic!("{name} marker")).1;
    let (placed, armed) = (at("hand.L"), at("hand.R"));
    let auto = markers.iter().find(|m| !m.2 && m.0 != "hand.R" && m.1[1] > 1.6).expect("an automatic marker on the head").1;

    let on = s.render_viewport_pixels(&rs, PX).expect("viewport rendered");
    s.fit.as_mut().unwrap().show_markers = false;
    let off = s.render_viewport_pixels(&rs, PX).expect("viewport rendered");
    let differing = on.as_chunks::<4>().0.iter().zip(off.as_chunks::<4>().0).filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 8)).count();
    assert!(differing > 100, "the markers add pixels to the viewport ({differing})");

    // Probe on each marker's outline (its circle in the view plane).
    let rim = |p: [f64; 3]| screen(&s, [p[0] + r, p[1], p[2]]);
    let reach = 4;
    let g = best_changed(&on, &off, rim(placed), reach, green).expect("pixels changed at the placed marker");
    assert!(green(g) > 60, "placed marker is green: {g:?}");
    let o = best_changed(&on, &off, rim(armed), reach, orange).expect("pixels changed at the armed marker");
    assert!(orange(o) > 60 && o[0] > o[1], "armed marker is orange: {o:?}");
    let a = best_changed(&on, &off, rim(auto), reach, grey).expect("pixels changed at the automatic marker");
    eprintln!("fit markers: {differing} pixels; placed {g:?}, armed {o:?}, automatic {a:?}");
    assert!(grey(a) > 20, "automatic marker is grey: {a:?}");

    // Closing the dialog removes them.
    s.fit.as_mut().unwrap().show_markers = true;
    let again = s.render_viewport_pixels(&rs, PX).unwrap();
    assert_eq!(again, on, "same picture with show back on");
    s.fit = None;
    let closed = s.render_viewport_pixels(&rs, PX).unwrap();
    assert_eq!(closed, off, "no markers without the dialog");
}
