//! Skeleton Edit in Studio (ADR-0083), headless, driven by pointer events
//! the way a beginner uses it: two clicks make a bone centred in the model,
//! clicking a joint connects, Alt+dragging a joint moves every bone end
//! attached to it (elbow, branching chest, a fitted biped), two clicks make a
//! spine that is straight from the front and follows the body from the side,
//! and the camera still orbits, pans and zooms.

use crate::studio::bone_draw::{DrawTool, SPINE_BACK_FRACTION, SpineDepth};
use crate::document::{BoneRef, Document};
use crate::studio::Studio;
use crate::tests::registry;
use bw_core::rig_tools::{self, BoneEnd, End, joint_members};
use bw_ir::{IrMesh, IrNode, IrScene};
use bw_math::{Trs, Vec3 as V3, length, sub};
use eframe::egui;
use glam::{DVec3, Vec3};

/// Closed capped tube along +Y, radius `r`, from y 0 to `h`.
fn tube(h: f32, r: f32) -> IrMesh {
    let (rings, segs) = (21usize, 16usize);
    let mut p = Vec::new();
    let mut idx = Vec::new();
    for i in 0..rings {
        let y = h * i as f32 / (rings - 1) as f32;
        for j in 0..segs {
            let a = std::f32::consts::TAU * j as f32 / segs as f32;
            p.push([r * a.cos(), y, r * a.sin()]);
        }
    }
    for i in 0..rings - 1 {
        for j in 0..segs {
            let a = (i * segs + j) as u32;
            let b = (i * segs + (j + 1) % segs) as u32;
            idx.extend_from_slice(&[a, a + segs as u32, b, b, a + segs as u32, b + segs as u32]);
        }
    }
    let (bottom, top) = (p.len() as u32, p.len() as u32 + 1);
    p.push([0.0, 0.0, 0.0]);
    p.push([0.0, h, 0.0]);
    let last = ((rings - 1) * segs) as u32;
    for j in 0..segs as u32 {
        let k = (j + 1) % segs as u32;
        idx.extend_from_slice(&[bottom, j, k, top, last + k, last + j]);
    }
    IrMesh { id: 7, name: "tube".into(), normals: p.iter().map(|_| [1.0, 0.0, 0.0]).collect(), positions: p, indices: idx, ..Default::default() }
}

/// A 2 m tube of radius 0.3 and no skeleton.
fn tube_scene() -> IrScene {
    let mut s = IrScene::default();
    s.meshes.push(tube(2.0, 0.3));
    s.nodes.push(IrNode { id: 2, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(7), skeleton: None, tags: vec![], visible: true });
    s
}

struct Rig {
    s: Studio,
    ctx: egui::Context,
    vp: egui::Rect,
    mods: egui::Modifiers,
}

/// One frame; returns the viewport rectangle (it moves when the toolbar
/// changes height, e.g. when the Draw spine bone count appears).
fn frame(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>, mods: egui::Modifiers) -> Option<egui::Rect> {
    let mut all = vec![egui::Event::ModifiersChanged(mods)];
    all.extend(events);
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))), events: all, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out.platform_output
        .accesskit_update?
        .nodes
        .iter()
        .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("3D viewport:")))
        .and_then(|(_, n)| n.bounds())
        .map(|b| egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
}

fn rig(doc: Document, lo: Vec3, hi: Vec3) -> Rig {
    let mut s = Studio::new(registry());
    s.doc = doc;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut s, &ctx, Vec::new(), egui::Modifiers::NONE);
    s.camera = bw_render::OrbitCamera { target: (lo + hi) * 0.5, distance: 4.0, yaw: 0.3, pitch: 0.15, ..Default::default() };
    s.camera.frame(lo, hi);
    let vp = frame(&mut s, &ctx, Vec::new(), egui::Modifiers::NONE).expect("viewport node");
    Rig { s, ctx, vp, mods: egui::Modifiers::NONE }
}

fn button(pos: egui::Pos2, b: egui::PointerButton, pressed: bool, mods: egui::Modifiers) -> egui::Event {
    egui::Event::PointerButton { pos, button: b, pressed, modifiers: mods }
}
fn key(k: egui::Key) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
}

impl Rig {
    fn run(&mut self, events: Vec<egui::Event>) {
        if let Some(vp) = frame(&mut self.s, &self.ctx, events, self.mods) {
            self.vp = vp;
        }
    }
    fn at(&self, p: V3) -> egui::Pos2 {
        let l = self.s.gizmo_screen(DVec3::from_array(p)).expect("in front of the camera");
        self.vp.min + egui::vec2(l.x, l.y)
    }
    fn move_to(&mut self, p: egui::Pos2) {
        self.run(vec![egui::Event::PointerMoved(p)]);
    }
    fn click(&mut self, p: egui::Pos2) {
        self.move_to(p);
        self.move_to(p);
        self.run(vec![button(p, egui::PointerButton::Primary, true, self.mods)]);
        self.run(vec![button(p, egui::PointerButton::Primary, false, self.mods)]);
        self.run(Vec::new());
    }
    fn drag_start(&mut self, from: egui::Pos2, to: egui::Pos2, n: usize) {
        self.move_to(from);
        self.move_to(from);
        self.run(vec![button(from, egui::PointerButton::Primary, true, self.mods)]);
        for k in 1..=n {
            self.move_to(from + (to - from) * (k as f32 / n as f32));
        }
    }
    fn release(&mut self, p: egui::Pos2) {
        self.run(vec![button(p, egui::PointerButton::Primary, false, self.mods)]);
        self.run(Vec::new());
    }
    fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
        self.drag_start(from, to, 8);
        self.release(to);
    }
    fn alt(&mut self, on: bool) {
        self.mods = if on { egui::Modifiers::ALT } else { egui::Modifiers::NONE };
        self.run(Vec::new());
    }
    fn steps(&self) -> usize {
        self.s.doc.history.undo_labels().len()
    }
    fn bone(&self, name: &str) -> BoneRef {
        let sk = &self.s.doc.scene.skeletons[0];
        BoneRef { skeleton: 0, bone: sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}")) }
    }
    /// World head and tail (the test skeletons sit at the origin).
    fn ends(&self, name: &str) -> (V3, V3) {
        crate::studio::bone_ends(&self.s.doc.scene, self.bone(name)).unwrap()
    }
    fn parent(&self, name: &str) -> Option<String> {
        let sk = &self.s.doc.scene.skeletons[0];
        let b = &sk.bones[self.bone(name).bone];
        usize::try_from(b.parent_index).ok().map(|p| sk.bones[p].name.clone())
    }
    fn screen_error(&self, p: V3, want: egui::Pos2) -> f32 {
        self.at(p).distance(want)
    }
}

fn dist(a: V3, b: V3) -> f64 {
    length(sub(a, b))
}

/// Inside the tube (radius 0.3 about the Y axis), well off its surface.
fn centred(p: V3) -> bool {
    (p[0] * p[0] + p[2] * p[2]).sqrt() < 0.1
}

#[test]
fn two_clicks_make_a_bone_centred_in_the_model_and_drawing_continues() {
    let mut r = rig(Document::from_scene(tube_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    r.run(vec![key(egui::Key::B)]);
    assert_eq!(r.s.draw_ui().tool, Some(DrawTool::Bones), "B turns the tool on");
    assert!(r.s.status.starts_with("Draw bones: click the model"), "{}", r.s.status);
    let steps = r.steps();
    let (a, b, c) = (r.at([0.0, 0.4, 0.0]), r.at([0.0, 1.2, 0.0]), r.at([0.0, 1.8, 0.0]));
    r.click(a);
    assert!(r.s.doc.scene.skeletons.is_empty(), "one click only places the first joint");
    assert!(r.s.draw_ui().pending.is_some());
    // The preview follows the pointer.
    r.move_to(b);
    r.move_to(b + egui::vec2(1.0, 0.0));
    assert!(r.s.draw_ui().hover_point.is_some(), "preview end under the cursor");
    r.click(b);
    assert_eq!(r.s.doc.scene.skeletons.len(), 1, "the first bone creates the skeleton");
    assert_eq!(r.steps(), steps + 1, "skeleton and bone are one undo step");
    let (h, t) = r.ends("bone");
    assert!(centred(h) && centred(t), "centred in the tube: {h:?} {t:?}");
    assert!((h[1] - 0.4).abs() < 0.05 && (t[1] - 1.2).abs() < 0.05, "at the clicked heights: {h:?} {t:?}");
    assert_eq!(r.s.doc.selected_bone(), Some(r.bone("bone")), "the new bone is selected");
    // The next click continues from its tail, as a connected child.
    r.click(c);
    assert_eq!(r.parent("bone_01").as_deref(), Some("bone"));
    let (h2, t2) = r.ends("bone_01");
    assert!(dist(h2, t) < 1e-9 && centred(t2), "child starts at the parent's tail");
    let sk = r.s.doc.scene.skeletons[0].id;
    let elbow = joint_members(&r.s.doc.scene, sk, BoneEnd::tail(r.s.doc.scene.skeletons[0].bones[0].id)).unwrap();
    assert_eq!(elbow.len(), 2, "tail and child head are one joint");
    // Esc stops the bone in progress; Esc again leaves the tool.
    r.run(vec![key(egui::Key::Escape)]);
    assert!(r.s.draw_ui().pending.is_none() && r.s.draw_ui().tool.is_some());
    r.run(vec![key(egui::Key::Escape)]);
    assert!(r.s.draw_ui().tool.is_none());
    // Undo removes the bones one at a time, then the skeleton.
    r.s.doc.undo().unwrap();
    assert_eq!(r.s.doc.scene.skeletons[0].bones.len(), 1);
    r.s.doc.undo().unwrap();
    assert!(r.s.doc.scene.skeletons.is_empty());
}

/// Owner, 1.12.11: with Pose mode or Weight paint on, Draw bones stayed on
/// and said "click the model", but clicks placed nothing, and Alt+drag on a
/// joint did nothing. Turning the tool on now leaves those modes, and
/// entering them turns the tool off.
#[test]
fn draw_bones_leaves_pose_mode_and_weight_paint_and_places_bones() {
    let mut r = rig(Document::from_scene(tube_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    let (a, b, c, e) = (r.at([0.0, 0.3, 0.0]), r.at([0.0, 0.9, 0.0]), r.at([0.0, 1.2, 0.0]), r.at([0.0, 1.7, 0.0]));
    r.run(vec![key(egui::Key::B)]);
    r.click(a);
    r.click(b);
    r.run(vec![key(egui::Key::Escape)]);
    r.run(vec![key(egui::Key::Escape)]);
    assert_eq!(r.s.doc.scene.skeletons[0].bones.len(), 1);
    // Bind the tube to it, for Weight paint.
    let sk = &r.s.doc.scene.skeletons[0];
    let ibm = bw_math::mat4_inverse(&sk.world_rest_matrices()[0]).unwrap();
    let n = r.s.doc.scene.meshes[0].positions.len();
    r.s.doc.scene.meshes[0].skin = Some(bw_ir::IrSkinBinding { skeleton: sk.id, influences_per_vertex: vec![vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }]; n], inverse_bind_matrices: vec![ibm] });

    // Pose mode on, then Draw bones: it leaves Pose mode and draws.
    r.s.set_pose_mode(true);
    r.run(Vec::new());
    r.run(vec![key(egui::Key::B)]);
    assert_eq!(r.s.draw_ui().tool, Some(DrawTool::Bones));
    assert!(r.s.pose.is_none(), "Pose mode is left");
    assert!(r.s.status.starts_with("Left Pose mode"), "{}", r.s.status);
    r.click(c);
    r.click(e);
    assert_eq!(r.s.doc.scene.skeletons[0].bones.len(), 2, "a bone is placed: {}", r.s.status);
    r.run(vec![key(egui::Key::Escape)]);

    // Entering Pose mode turns the tool off (no dead "click the model").
    r.s.set_pose_mode(true);
    assert_eq!(r.s.draw_ui().tool, None);
    r.s.set_pose_mode(false);

    // Weight paint on, then Draw bones: it leaves Weight paint and draws.
    r.s.doc.selection = Some(crate::document::Selection::Node(2));
    r.s.set_weight_paint(true);
    assert!(r.s.paint.is_some(), "{}", r.s.status);
    r.run(Vec::new());
    r.run(vec![key(egui::Key::B)]);
    assert!(r.s.paint.is_none(), "Weight paint is left");
    assert!(r.s.status.starts_with("Left Weight paint"), "{}", r.s.status);
    let (f, g) = (r.at([0.0, 0.5, 0.0]), r.at([0.0, 0.7, 0.0]));
    r.click(f);
    r.click(g);
    assert_eq!(r.s.doc.scene.skeletons[0].bones.len(), 3, "a bone is placed: {}", r.s.status);
    // And the other way: Weight paint turns the tool off.
    r.s.doc.selection = Some(crate::document::Selection::Node(2));
    r.s.set_weight_paint(true);
    assert!(r.s.paint.is_some() && r.s.draw_ui().tool.is_none());
}

#[test]
fn clicking_joints_connects_new_bones_to_them() {
    let mut r = rig(Document::from_scene(tube_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    r.run(vec![key(egui::Key::B)]);
    // "upper" 1.0 -> 1.6, then stop.
    let (p1, p2) = (r.at([0.0, 1.0, 0.0]), r.at([0.0, 1.6, 0.0]));
    r.click(p1);
    r.click(p2);
    r.run(vec![key(egui::Key::Escape)]);
    let (h, t) = r.ends("bone");
    // From the model (0.3) to the first bone's head: that root is adopted.
    let low = r.at([0.0, 0.3, 0.0]);
    r.click(low);
    let head = r.at(h);
    r.click(head);
    assert_eq!(r.parent("bone").as_deref(), Some("bone_01"), "the root now hangs from the new bone");
    assert!(dist(r.ends("bone").0, h) < 1e-9 && dist(r.ends("bone").1, t) < 1e-9, "and did not move");
    assert!(dist(r.ends("bone_01").1, h) < 1e-9, "the new bone ends exactly on the joint");
    assert!(r.s.draw_ui().pending.is_none(), "connecting finishes the chain");
    // Start from the tail joint of "bone": a connected child.
    let tail = r.at(t);
    r.click(tail);
    let side = r.at([0.0, 1.9, 0.0]);
    r.click(side);
    assert_eq!(r.parent("bone_02").as_deref(), Some("bone"));
    assert!(dist(r.ends("bone_02").0, t) < 1e-9);
    // Clicking empty space (no model, no joint) places nothing.
    r.run(vec![key(egui::Key::Escape)]);
    let n = r.s.doc.scene.skeletons[0].bones.len();
    r.click(r.vp.min + egui::vec2(5.0, 5.0));
    assert!(r.s.draw_ui().pending.is_none() && r.s.doc.scene.skeletons[0].bones.len() == n);
    assert!(r.s.status.contains("Click on the model"), "{}", r.s.status);
}

/// Shoulder root, upper arm, forearm, hand; a spine with a neck and two
/// clavicles starting at its tail; a root "prop" whose head is on the elbow.
fn arm_doc() -> Document {
    let mut d = Document::from_scene(tube_scene(), None);
    let sk = d.new_skeleton("rig", 1.0).unwrap(); // root 0 -> (0,1,0)
    let add = |d: &mut Document, parent: Option<&str>, name: &str, h: V3, t: V3| {
        let p = parent.map(|p| d.scene.skeletons[0].bones.iter().find(|b| b.name == p).unwrap().id);
        let out = rig_tools::add_bone(&d.scene, sk, p, name, h, t);
        d.apply_tool(out, &[]).unwrap();
    };
    add(&mut d, Some("root"), "neck", [0.0, 1.0, 0.0], [0.0, 1.3, 0.0]);
    add(&mut d, Some("root"), "clav_l", [0.0, 1.0, 0.0], [0.25, 1.05, 0.0]);
    add(&mut d, Some("root"), "clav_r", [0.0, 1.0, 0.0], [-0.25, 1.05, 0.0]);
    add(&mut d, Some("clav_l"), "upper", [0.25, 1.05, 0.0], [0.6, 1.05, 0.0]);
    add(&mut d, Some("upper"), "fore", [0.6, 1.05, 0.0], [0.95, 1.05, 0.0]);
    add(&mut d, Some("fore"), "hand", [0.95, 1.05, 0.0], [1.05, 1.05, 0.0]);
    add(&mut d, None, "prop", [0.6, 1.05, 0.0], [0.6, 0.8, 0.0]);
    d.multi.clear();
    d.selection = None;
    d
}

const ARM: [&str; 8] = ["root", "neck", "clav_l", "clav_r", "upper", "fore", "hand", "prop"];

#[test]
fn alt_dragging_an_elbow_bends_both_bones_and_nothing_else() {
    let mut r = rig(arm_doc(), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(1.1, 1.4, 0.3));
    let before: Vec<(V3, V3)> = ARM.iter().map(|n| r.ends(n)).collect();
    let scene0 = r.s.doc.scene.clone();
    let steps = r.steps();
    let elbow = r.at(r.ends("fore").0);
    let to = elbow + egui::vec2(0.0, -60.0);
    r.alt(true);
    r.drag_start(elbow, to, 8);
    assert!(r.s.joint_dragging(), "Alt+press on a joint grabs it");
    assert_eq!(r.steps(), steps, "live preview, nothing committed yet");
    r.release(to);
    r.alt(false);
    assert!(!r.s.joint_dragging());
    assert_eq!(r.steps(), steps + 1, "one drag, one undo step");
    let (up, fore) = (r.ends("upper"), r.ends("fore"));
    assert!(dist(up.1, fore.0) < 1e-6, "still one joint: {:?} {:?}", up.1, fore.0);
    assert!(r.screen_error(fore.0, to) < 1.5, "the elbow is under the pointer ({} px off)", r.screen_error(fore.0, to));
    assert!(dist(fore.0, before[5].0) > 0.05, "it moved");
    for (i, n) in ARM.iter().enumerate() {
        let (h, t) = r.ends(n);
        if *n != "fore" {
            assert!(dist(h, before[i].0) < 1e-6, "{n} head stays");
        }
        if *n != "upper" {
            assert!(dist(t, before[i].1) < 1e-6, "{n} tail stays");
        }
    }
    assert_eq!(r.parent("prop"), None, "the unrelated bone on the elbow did not join");
    r.s.doc.undo().unwrap();
    assert_eq!(r.s.doc.scene, scene0, "undo restores exactly");
}

#[test]
fn alt_dragging_a_branching_joint_moves_all_its_bones() {
    let mut r = rig(arm_doc(), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(1.1, 1.4, 0.3));
    let before: Vec<(V3, V3)> = ARM.iter().map(|n| r.ends(n)).collect();
    let chest = r.at(r.ends("root").1);
    let to = chest + egui::vec2(25.0, -30.0);
    r.alt(true);
    r.drag(chest, to);
    r.alt(false);
    let p = r.ends("root").1;
    assert!(r.screen_error(p, to) < 1.5);
    for n in ["neck", "clav_l", "clav_r"] {
        assert!(dist(r.ends(n).0, p) < 1e-6, "{n} starts at the moved chest");
    }
    for (i, n) in ARM.iter().enumerate() {
        if ["root", "neck", "clav_l", "clav_r"].contains(n) {
            assert!(dist(r.ends(n).1, before[i].1) < 1e-6 || *n == "root", "{n} tail stays");
            continue;
        }
        assert!(dist(r.ends(n).0, before[i].0) < 1e-6 && dist(r.ends(n).1, before[i].1) < 1e-6, "{n} untouched");
    }
    assert!(dist(r.ends("root").0, before[0].0) < 1e-6, "the spine turns about its own head");
}

#[test]
fn esc_cancels_a_joint_drag_exactly_and_plain_drags_still_work_the_camera() {
    let mut r = rig(arm_doc(), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(1.1, 1.4, 0.3));
    let scene0 = r.s.doc.scene.clone();
    let steps = r.steps();
    let elbow = r.at(r.ends("fore").0);
    r.alt(true);
    r.drag_start(elbow, elbow + egui::vec2(40.0, 40.0), 6);
    assert_ne!(r.s.doc.scene, scene0, "control: the drag moved the joint");
    r.run(vec![key(egui::Key::Escape)]);
    assert_eq!(r.s.doc.scene, scene0, "restored exactly");
    assert_eq!(r.steps(), steps);
    assert!(!r.s.doc.history.transaction_open());
    r.release(elbow + egui::vec2(40.0, 40.0));
    r.alt(false);
    // Alt+drag off any joint orbits, as before.
    let cam = (r.s.camera.yaw, r.s.camera.pitch);
    let empty = r.vp.min + egui::vec2(60.0, r.vp.height() - 60.0);
    r.alt(true);
    r.drag(empty, empty + egui::vec2(80.0, 0.0));
    r.alt(false);
    assert_ne!((r.s.camera.yaw, r.s.camera.pitch), cam, "orbited");
    assert_eq!(r.s.doc.scene, scene0);
    // In the Draw bones tool a drag orbits too and adds nothing; right-drag
    // pans; the wheel zooms.
    r.run(vec![key(egui::Key::B)]);
    let n = r.s.doc.scene.skeletons[0].bones.len();
    let cam = (r.s.camera.yaw, r.s.camera.pitch);
    let mid = r.at([0.0, 0.5, 0.0]);
    r.drag(mid, mid + egui::vec2(90.0, 30.0));
    assert_ne!((r.s.camera.yaw, r.s.camera.pitch), cam, "drag orbits in the tool");
    assert_eq!(r.s.doc.scene.skeletons[0].bones.len(), n, "a drag is not a click");
    assert!(r.s.draw_ui().pending.is_none());
    let target = r.s.camera.target;
    let p = r.vp.center();
    r.move_to(p);
    r.run(vec![button(p, egui::PointerButton::Secondary, true, egui::Modifiers::NONE)]);
    for k in 1..=6 {
        r.move_to(p + egui::vec2(10.0 * k as f32, 0.0));
    }
    r.run(vec![button(p + egui::vec2(60.0, 0.0), egui::PointerButton::Secondary, false, egui::Modifiers::NONE)]);
    assert_ne!(r.s.camera.target, target, "right-drag pans");
    let d0 = r.s.camera.distance;
    r.move_to(p);
    r.run(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 120.0), modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }]);
    for _ in 0..30 {
        r.run(Vec::new());
    }
    assert_ne!(r.s.camera.distance, d0, "the wheel zooms");
}

/// Depth of the bent tube's centre at height `y`: 0 at the ends, 0.15 in
/// the middle (a body curving forward, like a back seen from the side).
fn bend(y: f32) -> f32 {
    0.15 * (std::f32::consts::PI * y / 2.0).sin()
}

/// A 2 m tube of radius 0.2 whose centre curves in Z with [`bend`].
fn bent_scene() -> IrScene {
    let mut m = tube(2.0, 0.2);
    for p in &mut m.positions {
        p[2] += bend(p[1]);
    }
    let mut s = IrScene::default();
    s.meshes.push(m);
    s.nodes.push(IrNode { id: 2, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(7), skeleton: None, tags: vec![], visible: true });
    s
}

#[test]
fn two_clicks_draw_a_straight_spine_that_follows_the_body_curve_from_the_side() {
    let mut r = rig(Document::from_scene(bent_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.5));
    // Straight from the front.
    r.s.camera.yaw = 0.0;
    r.s.camera.pitch = 0.0;
    r.s.draw_set_tool(Some(DrawTool::Spine));
    r.s.draw.spine_bones = 4;
    r.run(Vec::new());
    let steps = r.steps();
    // A little off vertical (6 cm over 1.6 m): it is made vertical.
    let (a, b) = (r.at([0.03, 0.2, f64::from(bend(0.2))]), r.at([-0.03, 1.8, f64::from(bend(1.8))]));
    r.click(a);
    assert!(r.s.draw_ui().pending.is_some(), "the first click starts the spine");
    assert!(r.s.doc.scene.skeletons.is_empty());
    r.move_to(b);
    r.move_to(b + egui::vec2(0.5, 0.0));
    assert_eq!(r.s.draw_ui().spine_preview.len(), 5, "the preview shows all 4 bones");
    r.click(b);
    assert_eq!(r.steps(), steps + 1, "one undo step, with the new skeleton");
    let names: Vec<String> = r.s.doc.scene.skeletons[0].bones.iter().map(|b| b.name.clone()).collect();
    assert_eq!(names, ["spine_01", "spine_02", "spine_03", "spine_04"]);
    let mut joints = vec![r.ends("spine_01").0];
    for (i, n) in names.iter().enumerate() {
        let (h, t) = r.ends(n);
        assert!(dist(h, joints[i]) < 1e-9, "{n} starts where the previous bone ends");
        joints.push(t);
    }
    // The back is the side away from the camera: the spine runs 30 % of the
    // body's depth (0.4) in from it, parallel to the back.
    let away = f64::from(back_sign(&r.s));
    let inset = f64::from(0.2 - 0.4 * SPINE_BACK_FRACTION);
    let x0 = joints[0][0];
    for (i, j) in joints.iter().enumerate() {
        assert!((j[0] - x0).abs() < 1e-4, "joint {i} is on one vertical line from the front: x {} vs {x0}", j[0]);
        let want = f64::from(bend(j[1] as f32)) + away * inset;
        assert!((j[2] - want).abs() < 0.02, "joint {i} follows the curve of the back: z {} want {want}", j[2]);
    }
    // The middle is well in front of the straight line between the ends.
    let straight = (joints[0][2] + joints[4][2]) / 2.0;
    assert!(joints[2][2] - straight > 0.08, "curved from the side: mid z {} vs straight {straight}", joints[2][2]);
    assert!((joints[0][1] - 0.2).abs() < 0.03 && (joints[4][1] - 1.8).abs() < 0.03, "from the clicked heights: {joints:?}");
    let dy: Vec<f64> = joints.windows(2).map(|w| w[1][1] - w[0][1]).collect();
    assert!(dy.iter().all(|d| (d - 0.4).abs() < 0.01), "equal steps up: {dy:?}");
    // The generated joints are edited like any other: Alt+drag one.
    let j = r.at(r.ends("spine_02").1);
    r.alt(true);
    r.drag(j, j + egui::vec2(30.0, 0.0));
    r.alt(false);
    assert!(dist(r.ends("spine_02").1, r.ends("spine_03").0) < 1e-6);
    assert!(r.screen_error(r.ends("spine_03").0, j + egui::vec2(30.0, 0.0)) < 1.5);
}

/// +1 when the camera looks along +Z (the back, away from it, is at +Z).
fn back_sign(s: &Studio) -> f32 {
    (s.camera.target - s.camera.eye()).z.signum()
}

#[test]
fn a_spine_along_the_back_ignores_a_bulge_at_the_front_and_can_sit_in_the_centre() {
    // The bent tube with a 15 cm bulge on its front (the camera side) at
    // y 1.0, like a chest or a belly.
    let away = {
        let mut r = rig(Document::from_scene(bent_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.5));
        r.s.camera.yaw = 0.0;
        r.s.camera.pitch = 0.0;
        r.run(Vec::new());
        back_sign(&r.s)
    };
    let mut scene = bent_scene();
    for p in &mut scene.meshes[0].positions {
        let off = p[2] - bend(p[1]);
        if off * away < 0.0 {
            p[2] -= away * 0.15 * (-((p[1] - 1.0) / 0.15).powi(2)).exp() * (-off * away / 0.2);
        }
    }
    let mut r = rig(Document::from_scene(scene, None), Vec3::new(-0.3, 0.0, -0.45), Vec3::new(0.3, 2.0, 0.65));
    r.s.camera.yaw = 0.0;
    r.s.camera.pitch = 0.0;
    r.run(Vec::new());
    assert_eq!(back_sign(&r.s), away);
    let (a, b) = (Vec3::new(0.0, 0.2, bend(0.2)), Vec3::new(0.0, 1.8, bend(1.8)));
    assert_eq!(r.s.draw.spine_depth, SpineDepth::BackAway, "along the back by default");
    let back = r.s.spine_points(a, b, 4, false);
    let inset = 0.2 - 0.4 * SPINE_BACK_FRACTION;
    for (i, j) in back.iter().enumerate() {
        let want = bend(j.y) + away * inset;
        assert!((j.z - want).abs() < 0.02, "joint {i} stays along the back, bulge or not: z {} want {want}", j.z);
    }
    r.s.draw.spine_depth = SpineDepth::Centre;
    let centre = r.s.spine_points(a, b, 4, false);
    assert!((centre[2].z - bend(1.0)).abs() > 0.05, "control: the centre moves toward the bulge ({} vs {})", centre[2].z, bend(1.0));
    assert!((centre[0].z - bend(0.2)).abs() < 0.02, "and is centred where there is none");
    // Looking at the back: the back is the side facing the camera.
    r.s.draw.spine_depth = SpineDepth::BackFacing;
    let facing = r.s.spine_points(a, b, 4, false);
    assert!((facing[0].z - (bend(0.2) - away * inset)).abs() < 0.02, "{facing:?}");
}

#[test]
fn a_slanted_spine_stays_slanted_and_a_spine_can_hang_from_a_joint() {
    let mut r = rig(Document::from_scene(bent_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.5));
    r.s.camera.yaw = 0.0;
    r.s.camera.pitch = 0.0;
    r.run(Vec::new());
    // 45 degrees is far from vertical: kept as clicked.
    let pts = r.s.spine_points(Vec3::new(-0.15, 0.5, bend(0.5)), Vec3::new(0.15, 0.8, bend(0.8)), 3, false);
    assert!((pts[0].x + 0.15).abs() < 0.005 && (pts[3].x - 0.15).abs() < 0.005, "not snapped: {pts:?}");
    // A root bone "hips" 0.1 -> 0.3; the spine starts on its tail.
    r.run(vec![key(egui::Key::B)]);
    let (p1, p2) = (r.at([0.0, 0.1, f64::from(bend(0.1))]), r.at([0.0, 0.3, f64::from(bend(0.3))]));
    r.click(p1);
    r.click(p2);
    r.run(vec![key(egui::Key::Escape)]);
    r.s.draw_set_tool(Some(DrawTool::Spine));
    r.s.draw.spine_bones = 3;
    r.run(Vec::new());
    let tail = r.ends("bone").1;
    let t = r.at(tail);
    r.click(t);
    let top = r.at([0.0, 1.6, f64::from(bend(1.6))]);
    r.click(top);
    assert_eq!(r.parent("spine_01").as_deref(), Some("bone"), "hangs from the joint it starts on");
    assert!(dist(r.ends("spine_01").0, tail) < 1e-9, "and starts exactly on it");
}
#[test]
fn a_fitted_biped_is_corrected_by_dragging_one_joint() {
    use bw_autorig::testmesh::{humanoid, scene_of};
    use bw_templates::{ParamValues, Target, builtin, generate};
    let mut scene = scene_of(vec![humanoid(3)]);
    let biped = builtin().find("biped").unwrap().clone();
    let g = generate(&scene, &biped, &ParamValues::default(), &Default::default(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    g.cmd.apply(&mut scene).unwrap();
    let mut r = rig(Document::from_scene(scene, None), Vec3::new(-0.9, 0.0, -0.3), Vec3::new(0.9, 1.9, 0.3));
    let sk = &r.s.doc.scene.skeletons[0];
    let id = sk.id;
    // The left elbow: a bone whose tail is another bone's head.
    let (bi, _) = sk
        .bones
        .iter()
        .enumerate()
        .find(|(_, b)| b.name.to_lowercase().contains("fore") || b.name.to_lowercase().contains("lower_arm") || b.name.to_lowercase().contains("lowerarm"))
        .unwrap_or_else(|| panic!("no forearm in {:?}", sk.bones.iter().map(|b| &b.name).collect::<Vec<_>>()));
    let fore = sk.bones[bi].name.clone();
    let members = joint_members(&r.s.doc.scene, id, BoneEnd::head(sk.bones[bi].id)).unwrap();
    assert!(members.len() >= 2 && members.iter().any(|m| m.end == End::Tail), "the fitted elbow is a joint: {members:?}");
    let parent = r.parent(&fore).unwrap();
    let elbow = r.at(r.ends(&fore).0);
    let to = elbow + egui::vec2(0.0, 25.0);
    r.alt(true);
    r.drag(elbow, to);
    r.alt(false);
    assert!(dist(r.ends(&parent).1, r.ends(&fore).0) < 1e-6, "upper arm and forearm stay joined");
    assert!(r.screen_error(r.ends(&fore).0, to) < 1.5);
    // Save and reload keep the joint.
    let bytes = bw_project::save_to_bytes(&r.s.doc.scene).unwrap();
    let (back, _) = bw_project::load_from_bytes(&bytes).unwrap();
    let m2 = joint_members(&back, id, BoneEnd::head(back.skeletons[0].bones[bi].id)).unwrap();
    assert_eq!(m2, joint_members(&r.s.doc.scene, id, BoneEnd::head(r.s.doc.scene.skeletons[0].bones[bi].id)).unwrap(), "reloaded: same joint");
}

/// Two separate root bones drawn on the tube, low (index 0) and high
/// (index 1), and the tube skinned to them by height.
fn two_roots() -> Rig {
    let mut r = rig(Document::from_scene(tube_scene(), None), Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    r.run(vec![key(egui::Key::B)]);
    for (a, b) in [(0.2, 0.6), (1.2, 1.6)] {
        let (p, q) = (r.at([0.0, a, 0.0]), r.at([0.0, b, 0.0]));
        r.click(p);
        r.click(q);
        r.run(vec![key(egui::Key::Escape)]);
    }
    r.run(vec![key(egui::Key::Escape)]);
    assert_eq!(r.s.draw_ui().tool, None);
    let sk = r.s.doc.scene.skeletons[0].id;
    let m = &mut r.s.doc.scene.meshes[0];
    let infl = m.positions.iter().map(|p| vec![bw_ir::Influence { bone_index: u32::from(p[1] >= 1.0), weight: 1.0 }]).collect();
    let ibm = vec![bw_math::IDENTITY, Trs { t: [0.0, -1.2, 0.0], ..Trs::IDENTITY }.to_mat4()];
    m.skin = Some(bw_ir::IrSkinBinding { skeleton: sk, influences_per_vertex: infl, inverse_bind_matrices: ibm });
    r.s.evaluate();
    r.run(Vec::new());
    r
}

fn names(r: &Rig) -> Vec<String> {
    r.s.doc.scene.skeletons[0].bones.iter().map(|b| b.name.clone()).collect()
}

/// Name of the bone each vertex is weighted to.
fn weighted_to(r: &Rig) -> Vec<String> {
    let sk = &r.s.doc.scene.skeletons[0];
    r.s.doc.scene.meshes[0].skin.as_ref().unwrap().influences_per_vertex.iter().map(|i| sk.bones[i[0].bone_index as usize].name.clone()).collect()
}

/// Largest gap between what the viewport draws and a fresh deform.
fn viewport_error(s: &Studio) -> f32 {
    let pose = bw_rig_engine::ScenePose::rest(&s.doc.scene);
    let mut worst = 0f32;
    for (mi, shown) in s.view.deformed.iter().enumerate() {
        let mut o = bw_rig_engine::Deformed::default();
        bw_rig_engine::deform_mesh(&s.doc.scene, mi, &pose, None, None, &mut o);
        assert_eq!(o.positions.len(), shown.positions.len());
        for (p, q) in o.positions.iter().zip(&shown.positions) {
            worst = worst.max(Vec3::from_array(*p).distance(Vec3::from_array(*q)));
        }
    }
    worst
}

/// Owner, 1.12.11: deleting two bones "deforms the model drastically". The
/// file was fine; the viewport's skin cache kept the old bone numbers, so
/// every vertex of a later bone was skinned to the wrong one (12.7 cm off on
/// the owner's model). The cache now follows every document change.
#[test]
fn deleting_a_bone_redraws_the_mesh_with_the_new_bone_numbers() {
    let mut r = two_roots();
    // Bind the top bone 20 cm lower than it rests, so its vertices visibly
    // move with it, and build the viewport's caches as opening a file does.
    r.s.doc.scene.meshes[0].skin.as_mut().unwrap().inverse_bind_matrices[1] = Trs { t: [0.0, -1.0, 0.0], ..Trs::IDENTITY }.to_mat4();
    let scene = r.s.doc.scene.clone();
    r.s.adopt(Document::from_scene(scene, None));
    r.run(Vec::new());
    let top = r.s.doc.scene.meshes[0].positions.iter().position(|p| p[1] > 1.9).unwrap();
    assert!((r.s.view.deformed[0].positions[top][1] - r.s.doc.scene.meshes[0].positions[top][1] - 0.2).abs() < 1e-3, "the top follows its bone");
    assert!(viewport_error(&r.s) < 1e-5);

    // Delete the first bone: the second becomes bone 0.
    let first = r.bone("bone");
    r.s.doc.select_keys(&[r.s.doc.bone_key(first).unwrap()]);
    r.run(vec![key(egui::Key::Delete)]);
    r.run(Vec::new());
    assert_eq!(names(&r), ["bone_01"], "{}", r.s.status);
    assert!(viewport_error(&r.s) < 1e-5, "viewport off by {} m after the delete", viewport_error(&r.s));
    assert!((r.s.view.deformed[0].positions[top][1] - r.s.doc.scene.meshes[0].positions[top][1] - 0.2).abs() < 1e-3, "the top still follows bone_01");

    // Undo brings the bone back, and the viewport follows again.
    r.s.doc.undo().unwrap();
    r.run(Vec::new());
    assert_eq!(names(&r).len(), 2);
    assert!(viewport_error(&r.s) < 1e-5, "viewport off by {} m after undo", viewport_error(&r.s));
}

#[test]
fn set_parent_connects_a_bone_with_two_clicks_without_moving_anything() {
    let mut r = two_roots();
    let n = names(&r);
    let (low, high) = (n[0].clone(), n[1].clone());
    assert_eq!((r.parent(&low), r.parent(&high)), (None, None), "two roots");
    let before = (r.ends(&low), r.ends(&high));
    let weights = weighted_to(&r);
    let ibm_high = r.s.doc.scene.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices[1];
    let steps = r.steps();

    r.s.draw_set_tool(Some(DrawTool::Parent));
    r.run(Vec::new());
    let mid = |r: &Rig, b: &str| {
        let (h, t) = r.ends(b);
        r.at([(h[0] + t[0]) / 2.0, (h[1] + t[1]) / 2.0, (h[2] + t[2]) / 2.0])
    };
    // Hang the low bone from the high one: the parent comes later in the
    // bone order, so the bones are reordered.
    let (pl, ph) = (mid(&r, &low), mid(&r, &high));
    r.click(pl);
    assert!(r.s.draw_ui().parent_child.is_some(), "the first click chooses the bone: {}", r.s.status);
    assert_eq!(r.s.doc.selected_bone().and_then(|b| r.s.doc.bone(b)).map(|b| b.name.clone()), Some(low.clone()), "and selects it");
    r.move_to(ph);
    assert!(r.s.draw_ui().hover_bone.is_some(), "the bone under the pointer is shown");
    r.click(ph);
    assert_eq!(r.parent(&low).as_deref(), Some(high.as_str()), "{}", r.s.status);
    assert!(r.s.draw_ui().parent_child.is_none(), "ready for the next connection");
    assert_eq!(r.steps(), steps + 1, "one undo step");
    assert_eq!(names(&r), [high.clone(), low.clone()], "parents first");
    let after = (r.ends(&low), r.ends(&high));
    for (a, b) in [(before.0 .0, after.0 .0), (before.0 .1, after.0 .1), (before.1 .0, after.1 .0), (before.1 .1, after.1 .1)] {
        assert!(dist(a, b) < 1e-9, "nothing moves: {a:?} -> {b:?}");
    }
    assert_eq!(weighted_to(&r), weights, "every vertex stays on the same bone");
    assert_eq!(r.s.doc.scene.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices[0], ibm_high, "the bind matrices follow the order");

    // A loop is refused: the high bone cannot hang from its own child.
    let (pl, ph) = (mid(&r, &low), mid(&r, &high));
    r.click(ph);
    r.click(pl);
    assert!(r.s.status.contains("hangs below"), "{}", r.s.status);
    assert_eq!((r.parent(&high), r.steps()), (None, steps + 1), "nothing changed");
    assert!(r.s.draw_ui().parent_child.is_some(), "the bone stays chosen: click another parent");
    // Clicking the chosen bone again, or Esc, lets go of it.
    r.click(ph);
    assert!(r.s.draw_ui().parent_child.is_none());
    r.click(pl);
    r.run(vec![key(egui::Key::Escape)]);
    assert!(r.s.draw_ui().parent_child.is_none() && r.s.draw_ui().tool == Some(DrawTool::Parent), "the first Esc lets go");
    r.run(vec![key(egui::Key::Escape)]);
    assert_eq!(r.s.draw_ui().tool, None, "the second leaves the tool");

    // Undo puts everything back.
    r.s.doc.undo().unwrap();
    assert_eq!((r.parent(&low), names(&r)), (None, vec![low.clone(), high.clone()]));
    assert_eq!(weighted_to(&r), weights);
}

#[test]
fn the_inspector_operations_make_roots_and_name_humanoid_bones_once() {
    let mut r = two_roots();
    let n = names(&r);
    let (lo, hi) = (BoneRef { skeleton: 0, bone: 0 }, BoneRef { skeleton: 0, bone: 1 });
    r.s.doc.set_bone_parent(lo, Some(hi)).unwrap();
    let low = r.s.doc.bone_ref(bw_ir::BoneKey { skeleton: r.s.doc.scene.skeletons[0].id, bone: r.s.doc.scene.skeletons[0].bones.iter().find(|b| b.name == n[0]).unwrap().id }).unwrap();
    let steps = r.steps();
    r.s.doc.set_bone_parent(low, None).unwrap();
    assert_eq!((r.parent(&n[0]), r.steps()), (None, steps + 1), "made a root again");
    assert!(r.s.doc.set_bone_parent(low, Some(low)).unwrap_err().contains("itself"));
    let steps = r.steps();
    let b0 = r.s.doc.humanoid_bone(0, "hips");
    assert_eq!(b0, None);
    let (a, b) = (BoneRef { skeleton: 0, bone: 0 }, BoneRef { skeleton: 0, bone: 1 });
    r.s.doc.set_humanoid(a, Some("hips")).unwrap();
    assert_eq!(r.s.doc.humanoid_bone(0, "hips"), Some(a));
    r.s.doc.set_humanoid(b, Some("hips")).unwrap();
    assert_eq!(r.s.doc.humanoid_bone(0, "hips"), Some(b), "the name moves");
    assert!(!r.s.doc.bone(a).unwrap().standard_map.contains_key("humanoid"), "and is on one bone only");
    assert_eq!(r.steps(), steps + 2, "one undo step each");
    r.s.doc.undo().unwrap();
    assert_eq!(r.s.doc.humanoid_bone(0, "hips"), Some(a), "undo gives it back in one step");
    assert!(r.s.doc.set_humanoid(a, Some("hip")).unwrap_err().contains("not a VRM humanoid"));
    r.s.doc.set_humanoid(a, None).unwrap();
    assert_eq!(r.s.doc.humanoid_bone(0, "hips"), None);
}