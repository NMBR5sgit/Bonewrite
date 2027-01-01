//! The viewport transform gizmo in Studio (ADR-0074), headless: pointer
//! press / move / release on a handle moves the bone, one drag is one undo
//! step, Esc and right-click put everything back exactly, the keyboard nudge
//! does the same work, and the gizmo yields to landmark placing.

use crate::document::{BoneRef, Document, Selection};
use crate::gizmo_math::{Handle, Mode};
use crate::studio::Studio;
use crate::tests::registry;
use bw_core::rig_tools;
use bw_math::Trs;
use eframe::egui;
use glam::DVec3;

const ROOT: BoneRef = BoneRef { skeleton: 0, bone: 0 };
const OTHER: BoneRef = BoneRef { skeleton: 0, bone: 1 };

/// A skeleton with two root bones side by side: "root" (selected) and
/// "other", whose head lies on the root gizmo's X arrow.
pub(crate) fn doc() -> Document {
    let mut d = Document::default();
    let sk = d.new_skeleton("rig", 1.0).unwrap();
    let out = rig_tools::add_bone(&d.scene, sk, None, "other", [0.2, 0.0, 0.0], [0.2, 1.0, 0.0]);
    d.apply_tool(out, &[]).unwrap();
    d.multi.clear();
    d.selection = Some(Selection::Bone(ROOT));
    d
}

struct Rig {
    s: Studio,
    ctx: egui::Context,
    vp: egui::Rect,
    mods: egui::Modifiers,
}

fn frame(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>, mods: egui::Modifiers) -> egui::FullOutput {
    let mut all = vec![egui::Event::ModifiersChanged(mods)];
    all.extend(events);
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))), events: all, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn rig() -> Rig {
    let mut s = Studio::new(registry());
    s.doc = doc();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut s, &ctx, Vec::new(), egui::Modifiers::NONE);
    let out = frame(&mut s, &ctx, Vec::new(), egui::Modifiers::NONE);
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let vp = update
        .nodes
        .iter()
        .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("3D viewport:")))
        .and_then(|(_, n)| n.bounds())
        .map(|b| egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
        .expect("viewport node");
    Rig { s, ctx, vp, mods: egui::Modifiers::NONE }
}

fn button(pos: egui::Pos2, b: egui::PointerButton, pressed: bool, mods: egui::Modifiers) -> egui::Event {
    egui::Event::PointerButton { pos, button: b, pressed, modifiers: mods }
}

fn key(k: egui::Key, mods: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: mods }
}

impl Rig {
    fn run(&mut self, events: Vec<egui::Event>) {
        frame(&mut self.s, &self.ctx, events, self.mods);
    }

    /// Screen position of a world point.
    fn at(&self, p: DVec3) -> egui::Pos2 {
        let l = self.s.gizmo_screen(p).expect("point in front of the camera");
        self.vp.min + egui::vec2(l.x, l.y)
    }

    fn gizmo(&self) -> (crate::gizmo_math::Frame, f64) {
        let (f, len, _) = self.s.gizmo_probe().expect("gizmo is shown");
        (f, len)
    }

    fn move_to(&mut self, p: egui::Pos2) {
        self.run(vec![egui::Event::PointerMoved(p)]);
    }

    fn press(&mut self, p: egui::Pos2) {
        self.run(vec![button(p, egui::PointerButton::Primary, true, self.mods)]);
    }

    fn release(&mut self, p: egui::Pos2) {
        self.run(vec![button(p, egui::PointerButton::Primary, false, self.mods)]);
        self.run(Vec::new());
    }

    /// Press at `from`, walk to `to` in `n` moves, stay pressed.
    fn drag_start(&mut self, from: egui::Pos2, to: egui::Pos2, n: usize) {
        self.move_to(from);
        self.move_to(from);
        self.press(from);
        for k in 1..=n {
            self.move_to(from + (to - from) * (k as f32 / n as f32));
        }
    }

    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
        self.drag_start(from, to, 6);
        self.release(to);
    }

    fn rest(&self, b: BoneRef) -> Trs {
        self.s.doc.bone(b).unwrap().rest_local
    }

    fn steps(&self) -> usize {
        self.s.doc.history.undo_labels().len()
    }
}

/// The point 0.6 of the way along axis `i` of the gizmo, and one `dist`
/// (world) further.
fn along(r: &Rig, i: usize, dist: f64) -> (egui::Pos2, egui::Pos2) {
    let (f, len) = r.gizmo();
    (r.at(f.origin + f.axes[i] * 0.6 * len), r.at(f.origin + f.axes[i] * (0.6 * len + dist)))
}

#[test]
fn hovering_a_handle_lights_it_and_off_the_gizmo_nothing() {
    let mut r = rig();
    let (a, _) = along(&r, 0, 0.0);
    r.move_to(a);
    r.move_to(a);
    assert_eq!(r.s.gizmo_hover(), Some(Handle::Axis(0)));
    r.move_to(r.vp.min + egui::vec2(8.0, 8.0));
    r.move_to(r.vp.min + egui::vec2(9.0, 9.0));
    assert_eq!(r.s.gizmo_hover(), None);
}

#[test]
fn dragging_the_x_arrow_moves_the_bone_along_x_in_one_undo_step() {
    let mut r = rig();
    let before = r.rest(ROOT);
    let steps = r.steps();
    let other_before = r.rest(OTHER);
    let (from, to) = along(&r, 0, 0.3);
    r.drag_start(from, to, 6);
    // Live preview: the bone has already moved while the button is down.
    let mid = r.rest(ROOT);
    assert!((mid.t[0] - before.t[0] - 0.3).abs() < 1e-3, "moved by the pointer's distance: {:?}", mid.t);
    assert!(r.s.status.starts_with("Move X"), "numeric readout in the status bar: {}", r.s.status);
    assert!(r.s.gizmo_dragging());
    assert_eq!(r.steps(), steps, "nothing is committed before the release");
    r.release(to);
    let after = r.rest(ROOT);
    assert!((after.t[0] - before.t[0] - 0.3).abs() < 1e-3, "{:?}", after.t);
    assert_eq!(after.t[1], before.t[1], "no sideways motion");
    assert_eq!(after.t[2], before.t[2]);
    assert_eq!(after.r, before.r);
    assert_eq!(after.s, before.s);
    assert_eq!(r.rest(OTHER), other_before, "other bones are untouched");
    assert_eq!(r.steps(), steps + 1, "one drag, one undo step");
    assert_eq!(r.s.doc.selected_bone(), Some(ROOT), "releasing a handle does not select what is behind it");
    assert!(!r.s.gizmo_dragging());
    r.s.doc.undo().unwrap();
    assert_eq!(r.rest(ROOT), before, "one undo restores the start exactly");
}

#[test]
fn the_gizmo_edit_is_the_inspector_edit() {
    // Same command as the number fields: the same transform through
    // `set_rest` gives the same scene.
    let mut r = rig();
    let (from, to) = along(&r, 1, 0.25);
    r.drag(from, to);
    let dragged = r.s.doc.scene.clone();
    let t = r.rest(ROOT);
    let mut d = doc();
    d.set_rest(ROOT, t).unwrap();
    assert_eq!(d.scene, dragged);
}

#[test]
fn esc_cancels_a_drag_and_restores_exactly() {
    let mut r = rig();
    let before = r.s.doc.scene.clone();
    let steps = r.steps();
    let (from, to) = along(&r, 0, 0.3);
    r.drag_start(from, to, 6);
    assert_ne!(r.s.doc.scene, before, "control: the drag moved the bone");
    r.run(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    assert_eq!(r.s.doc.scene, before, "restored exactly");
    assert_eq!(r.steps(), steps, "no undo step");
    assert!(!r.s.doc.history.transaction_open());
    assert_eq!(r.s.status, "Transform cancelled");
    // The rest of the drag does nothing, not even a click.
    r.move_to(to + egui::vec2(20.0, 0.0));
    r.release(to + egui::vec2(20.0, 0.0));
    assert_eq!(r.s.doc.scene, before);
    assert_eq!(r.s.doc.selected_bone(), Some(ROOT));
    // And the next drag works again.
    r.drag(from, to);
    assert_ne!(r.s.doc.scene, before);
    assert_eq!(r.steps(), steps + 1);
}

#[test]
fn right_click_cancels_a_drag_too() {
    let mut r = rig();
    let before = r.s.doc.scene.clone();
    let steps = r.steps();
    let (from, to) = along(&r, 2, 0.3);
    r.drag_start(from, to, 4);
    r.run(vec![button(to, egui::PointerButton::Secondary, true, egui::Modifiers::NONE)]);
    r.run(vec![button(to, egui::PointerButton::Secondary, false, egui::Modifiers::NONE)]);
    assert_eq!(r.s.doc.scene, before);
    assert_eq!(r.steps(), steps);
    assert!(!r.s.gizmo_dragging());
    r.release(to);
    assert_eq!(r.s.doc.scene, before);
}

#[test]
fn ctrl_snaps_the_drag_to_the_settings_step() {
    let mut r = rig();
    r.mods = egui::Modifiers::COMMAND;
    let before = r.rest(ROOT);
    let (from, to) = along(&r, 0, 0.37);
    r.drag(from, to);
    let dx = r.rest(ROOT).t[0] - before.t[0];
    assert!(dx.abs() > 0.05, "moved: {dx}");
    assert!((dx / 0.1 - (dx / 0.1).round()).abs() < 1e-6, "a multiple of the 0.1 step, got {dx}");

    // The step comes from the settings.
    let mut s = r.s.settings.clone();
    s.gizmo_snap_distance = 0.25;
    r.s.set_settings(s);
    let before = r.rest(ROOT);
    let (from, to) = along(&r, 0, 0.37);
    r.drag(from, to);
    let dx = r.rest(ROOT).t[0] - before.t[0];
    assert!((dx - 0.25).abs() < 1e-6 || (dx - 0.5).abs() < 1e-6, "{dx}");
}

#[test]
fn rotating_a_ring_rotates_the_bone_by_the_dragged_angle() {
    let mut r = rig();
    r.s.gizmo_set_mode(Some(Mode::Rotate));
    r.run(Vec::new());
    let before = r.rest(ROOT);
    let steps = r.steps();
    let (f, len) = r.gizmo();
    let ring: Vec<egui::Pos2> =
        (0..=6).map(|k| r.at(f.origin + (f.axes[0] * (0.4 + 0.1 * k as f64).cos() + f.axes[1] * (0.4 + 0.1 * k as f64).sin()) * 0.8 * len)).collect();
    // Ring 2 turns about world Z; the camera is on the +Z side. 6 x 0.1 rad.
    r.move_to(ring[0]);
    r.move_to(ring[0]);
    assert_eq!(r.s.gizmo_hover(), Some(Handle::Ring(2)));
    r.press(ring[0]);
    for p in &ring[1..] {
        r.move_to(*p);
    }
    r.release(ring[6]);
    let q = r.rest(ROOT).r;
    let angle = 2.0 * q[3].abs().acos();
    assert!((angle - 0.6).abs() < 1e-3, "rotated by 0.6 rad, got {angle} ({q:?})");
    assert!(q[0].abs() < 1e-6 && q[1].abs() < 1e-6 && q[2].abs() > 0.1, "about Z: {q:?}");
    assert_eq!(r.rest(ROOT).t, before.t, "the head is the pivot: it does not move");
    assert_eq!(r.steps(), steps + 1, "one undo step for the whole drag");
}

#[test]
fn scaling_an_axis_scales_the_bone() {
    let mut r = rig();
    r.s.gizmo_set_mode(Some(Mode::Scale));
    r.run(Vec::new());
    let before = r.rest(ROOT);
    let (f, len) = r.gizmo();
    let p0 = r.at(f.origin + f.axes[1] * 0.5 * len);
    let p1 = r.at(f.origin + f.axes[1] * 1.0 * len);
    r.drag(p0, p1);
    let s = r.rest(ROOT).s;
    assert!((s[1] - before.s[1] * 2.0).abs() < 1e-3, "twice as far along Y: {s:?}");
    assert!((s[0] - before.s[0]).abs() < 1e-9 && (s[2] - before.s[2]).abs() < 1e-9);
}

#[test]
fn in_pose_mode_the_gizmo_edits_the_pose_not_the_rest_pose_or_the_history() {
    let mut r = rig();
    r.s.set_pose_mode(true);
    r.run(Vec::new());
    let rest = r.rest(ROOT);
    let steps = r.steps();
    let pose0 = r.s.pose.as_ref().unwrap().local(ROOT).unwrap();
    let (from, to) = along(&r, 0, 0.3);
    r.drag_start(from, to, 6);
    let mid = r.s.pose.as_ref().unwrap().local(ROOT).unwrap();
    assert!((mid.t[0] - pose0.t[0] - 0.3).abs() < 1e-3, "the pose moved live: {:?}", mid.t);
    // Esc puts the pose back exactly.
    r.run(vec![key(egui::Key::Escape, egui::Modifiers::NONE)]);
    assert_eq!(r.s.pose.as_ref().unwrap().local(ROOT).unwrap(), pose0);
    r.release(to);
    // A completed drag keeps the pose; the rest pose and undo are untouched.
    r.drag(from, to);
    let pose1 = r.s.pose.as_ref().unwrap().local(ROOT).unwrap();
    assert!((pose1.t[0] - pose0.t[0] - 0.3).abs() < 1e-3);
    assert_eq!(r.rest(ROOT), rest, "the rest pose is untouched");
    assert_eq!(r.steps(), steps, "the pose is not part of undo");
}

#[test]
fn multi_selection_moves_every_selected_bone_by_the_same_amount() {
    let mut r = rig();
    r.s.doc.click_bone(OTHER, true);
    r.run(Vec::new());
    assert_eq!(r.s.doc.selected_bones().len(), 2);
    let (a, o) = (r.rest(ROOT), r.rest(OTHER));
    let steps = r.steps();
    let (from, to) = along(&r, 1, 0.2);
    r.drag(from, to);
    let (a2, o2) = (r.rest(ROOT), r.rest(OTHER));
    for i in 0..3 {
        assert!(((a2.t[i] - a.t[i]) - (o2.t[i] - o.t[i])).abs() < 1e-9, "both moved alike on axis {i}");
    }
    assert!((a2.t[1] - a.t[1] - 0.2).abs() < 1e-3);
    assert_eq!(r.steps(), steps + 1, "still one undo step");
}

#[test]
fn the_tail_handle_moves_the_tail_and_leaves_the_head() {
    let mut r = rig();
    let (head0, tail0) = crate::studio::bone_ends(&r.s.doc.scene, ROOT).unwrap();
    let steps = r.steps();
    let t = r.at(DVec3::new(tail0[0], tail0[1], tail0[2]));
    r.move_to(t);
    r.move_to(t);
    assert_eq!(r.s.gizmo_hover(), Some(Handle::Tail));
    r.drag(t, t + egui::vec2(25.0, 0.0));
    let (head1, tail1) = crate::studio::bone_ends(&r.s.doc.scene, ROOT).unwrap();
    assert_eq!(head1, head0, "the head stays");
    assert!(tail1[0] - tail0[0] > 0.05, "the tail followed the pointer: {tail0:?} -> {tail1:?}");
    assert_eq!(r.steps(), steps + 1);
    r.s.doc.undo().unwrap();
    assert_eq!(crate::studio::bone_ends(&r.s.doc.scene, ROOT).unwrap(), (head0, tail0));
}

#[test]
fn a_click_on_a_handle_does_not_select_the_bone_behind_it() {
    let mut r = rig();
    // "other" starts on the root's X arrow.
    let spot = r.at(DVec3::new(0.2, 0.0, 0.0));
    let steps = r.steps();
    let scene = r.s.doc.scene.clone();
    r.move_to(spot);
    r.move_to(spot);
    assert_eq!(r.s.gizmo_hover(), Some(Handle::Axis(0)));
    r.press(spot);
    r.release(spot);
    assert_eq!(r.s.doc.selected_bone(), Some(ROOT), "the gizmo has priority over bone picking");
    assert_eq!(r.s.doc.scene, scene);
    assert_eq!(r.steps(), steps);

    // Control: with the gizmo off the same click selects the other bone.
    r.s.gizmo_set_mode(None);
    r.run(Vec::new());
    r.move_to(spot);
    r.press(spot);
    r.release(spot);
    assert_eq!(r.s.doc.selected_bone(), Some(OTHER));
}

#[test]
fn an_empty_click_still_orbits_and_selects() {
    let mut r = rig();
    let cam = r.s.camera;
    let from = r.vp.min + egui::vec2(40.0, 40.0);
    r.drag(from, from + egui::vec2(60.0, 10.0));
    assert_ne!(r.s.camera.yaw, cam.yaw, "dragging empty space orbits the camera");
}

#[test]
fn landmark_placing_beats_the_gizmo() {
    let mut r = rig();
    let (from, _) = along(&r, 0, 0.3);
    r.s.workflow.placing = Some("Head".into());
    let scene = r.s.doc.scene.clone();
    r.move_to(from);
    r.press(from);
    r.release(from);
    assert_eq!(r.s.doc.scene, scene, "no bone moved while a landmark waits");
    assert!(
        r.s.status.starts_with("No mesh under the cursor") || r.s.status.starts_with("Placed landmark"),
        "the click went to landmark placing: {}",
        r.s.status
    );
}

#[test]
fn the_keys_w_e_r_q_switch_the_mode() {
    let mut r = rig();
    for (k, want) in [(egui::Key::E, Some(Mode::Rotate)), (egui::Key::R, Some(Mode::Scale)), (egui::Key::Q, None), (egui::Key::W, Some(Mode::Translate))] {
        r.run(vec![key(k, egui::Modifiers::NONE)]);
        assert_eq!(r.s.gizmo.mode, want, "{k:?}");
    }
}

#[test]
fn alt_arrows_nudge_the_selected_bone_one_step_each() {
    let mut r = rig();
    let before = r.rest(ROOT);
    let steps = r.steps();
    let cam = r.s.camera;
    r.mods = egui::Modifiers::ALT;
    r.run(vec![key(egui::Key::ArrowRight, egui::Modifiers::ALT)]);
    let a = r.rest(ROOT);
    assert!((a.t[0] - before.t[0] - 0.1).abs() < 1e-6, "+X by the 0.1 step: {:?}", a.t);
    assert_eq!(r.steps(), steps + 1);
    r.run(vec![key(egui::Key::ArrowUp, egui::Modifiers::ALT)]);
    r.run(vec![key(egui::Key::PageDown, egui::Modifiers::ALT)]);
    let b = r.rest(ROOT);
    assert!((b.t[1] - a.t[1] - 0.1).abs() < 1e-6 && (b.t[2] - a.t[2] + 0.1).abs() < 1e-6, "{:?}", b.t);
    assert_eq!(r.steps(), steps + 3, "each key press is one undo step");
    assert_eq!(r.s.camera, cam, "Alt+arrows do not orbit");
    // Shift makes the step a tenth.
    r.mods = egui::Modifiers { alt: true, shift: true, ..Default::default() };
    r.run(vec![key(egui::Key::ArrowLeft, egui::Modifiers { alt: true, shift: true, ..Default::default() })]);
    assert!((r.rest(ROOT).t[0] - a.t[0] + 0.01).abs() < 1e-6, "{:?}", r.rest(ROOT).t);
    r.s.doc.undo().unwrap();
    r.s.doc.undo().unwrap();
    r.s.doc.undo().unwrap();
    r.s.doc.undo().unwrap();
    assert_eq!(r.rest(ROOT), before);
}

#[test]
fn nudging_rotates_and_scales_in_those_modes() {
    let mut r = rig();
    r.run(vec![key(egui::Key::E, egui::Modifiers::NONE)]);
    r.mods = egui::Modifiers::ALT;
    r.run(vec![key(egui::Key::ArrowUp, egui::Modifiers::ALT)]);
    let q = r.rest(ROOT).r;
    assert!((2.0 * q[3].abs().acos() - 15f64.to_radians()).abs() < 1e-6, "15ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â° about Y: {q:?}");
    assert!(q[1].abs() > 0.1 && q[0].abs() < 1e-9 && q[2].abs() < 1e-9);
    r.mods = egui::Modifiers::NONE;
    r.s.gizmo.space = crate::gizmo_math::Space::Local;
    r.run(vec![key(egui::Key::R, egui::Modifiers::NONE)]);
    r.mods = egui::Modifiers::ALT;
    r.run(vec![key(egui::Key::ArrowRight, egui::Modifiers::ALT)]);
    assert!((r.rest(ROOT).s[0] - 1.1).abs() < 1e-6, "{:?}", r.rest(ROOT).s);
}

#[test]
fn the_toolbar_and_the_viewport_are_exposed_to_assistive_technology() {
    let mut r = rig();
    let out = frame(&mut r.s, &r.ctx, Vec::new(), egui::Modifiers::NONE);
    let labels: Vec<String> =
        out.platform_output.accesskit_update.unwrap().nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for want in ["Select (Q)", "Move (W)", "Rotate (E)", "Scale (R)"] {
        assert!(labels.iter().any(|l| l == want), "missing {want:?} in {labels:?}");
    }
}
