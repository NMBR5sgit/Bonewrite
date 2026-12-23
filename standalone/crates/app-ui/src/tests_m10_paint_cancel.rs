//! M10: Esc during a weight-paint drag abandons the stroke. Nothing is
//! committed, no undo step is added, and the rest of that drag paints
//! nothing; a normal drag over the same spot does paint (control).

use crate::studio::{Studio, Tab};
use crate::tests::{registry, run_ui};
use crate::tests_m3::bound;
use eframe::egui;

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

fn esc() -> egui::Event {
    egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
}

/// A painting studio and a screen point over the mesh.
fn painting() -> (Studio, egui::Context, egui::Pos2) {
    let mut s = Studio::new(registry());
    s.doc = bound();
    s.open_tab(Tab::Skin);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, Vec::new());
    s.set_weight_paint(true);
    assert!(s.paint.is_some(), "{}", s.status);
    let out = run_ui(&mut s, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let vp = update
        .nodes
        .iter()
        .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("3D viewport:")))
        .and_then(|(_, n)| n.bounds())
        .map(|b| egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
        .expect("viewport node");
    let size = glam::Vec2::new(vp.width(), vp.height());
    let mi = s.doc.mesh_index(s.paint.as_ref().unwrap().mesh).unwrap();
    let mut spot = None;
    'scan: for gy in 1..40 {
        for gx in 1..40 {
            let local = glam::Vec2::new(vp.width() * gx as f32 / 40.0, vp.height() * gy as f32 / 40.0);
            if s.view.surface_hit(&s.doc.scene, &s.camera, local, size, mi).is_some() {
                spot = Some(vp.min + egui::vec2(local.x, local.y));
                break 'scan;
            }
        }
    }
    (s, ctx, spot.expect("the mesh is visible in the viewport"))
}

fn drag(s: &mut Studio, ctx: &egui::Context, at: egui::Pos2, esc_after: Option<usize>) {
    run_ui(s, ctx, vec![egui::Event::PointerMoved(at)]);
    run_ui(s, ctx, vec![press(at, true)]);
    for k in 1..=6usize {
        let mut ev = vec![egui::Event::PointerMoved(at + egui::vec2(4.0 * k as f32, 2.0 * k as f32))];
        if esc_after == Some(k) {
            ev.push(esc());
        }
        run_ui(s, ctx, ev);
    }
    run_ui(s, ctx, vec![press(at + egui::vec2(24.0, 12.0), false)]);
    run_ui(s, ctx, Vec::new());
}

#[test]
fn a_normal_drag_paints_one_undo_step() {
    let (mut s, ctx, at) = painting();
    let before = s.doc.scene.clone();
    let rev = s.doc.history.revision();
    drag(&mut s, &ctx, at, None);
    assert_ne!(s.doc.scene, before, "control: the drag hits the mesh and paints ({})", s.status);
    assert_ne!(s.doc.history.revision(), rev);
}

#[test]
fn esc_during_a_drag_cancels_the_stroke_and_the_rest_of_the_drag() {
    let (mut s, ctx, at) = painting();
    let before = s.doc.scene.clone();
    let rev = s.doc.history.revision();
    // Esc once the drag is past egui's drag threshold and a dab is in.
    drag(&mut s, &ctx, at, Some(5));
    assert_eq!(s.status, "Stroke cancelled; nothing changed");
    assert_eq!(s.doc.scene, before, "nothing committed");
    assert_eq!(s.doc.history.revision(), rev, "no undo step");
    assert!(!s.paint.as_ref().unwrap().painting(), "no stroke left open");
    assert!(!s.skin.stroke_cancelled, "released: the next drag paints again");
    drag(&mut s, &ctx, at, None);
    assert_ne!(s.doc.scene, before, "painting works again after the cancelled drag");
}
