//! M5 Studio tests: the Workflows panel's Document operations (rigid
//! flood-fill rigging, expression presets, the T/A normaliser), the
//! pose-mode preview pipeline (test motion, expression sliders) and a
//! headless run of the panel.

use crate::document::{BoneRef, Document, Selection};
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use bw_core::rig_tools;
use bw_ir::{BoneRole, BoneSide, ExpressionCategory, IrBlendShape, IrMesh, IrNode, IrScene};
use bw_math::Trs;
use bw_rig_engine::ScenePose;
use bw_rig_engine::expression::PresetSet;
use bw_rig_engine::motion::{self, ReferencePose, RestKind, TestMotion};
use bw_skinning::rigid::{JointKind, RigidOptions, RigidTarget};
use eframe::egui;

fn node(id: u32, name: &str, mesh: Option<u32>, skeleton: Option<u32>) -> IrNode {
    IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true }
}

/// Axis-aligned box as 8 corners and 12 triangles.
fn cuboid(p: &mut Vec<[f32; 3]>, idx: &mut Vec<u32>, lo: [f32; 3], hi: [f32; 3]) {
    let base = p.len() as u32;
    for i in 0..8 {
        p.push([if i & 1 == 0 { lo[0] } else { hi[0] }, if i & 2 == 0 { lo[1] } else { hi[1] }, if i & 4 == 0 { lo[2] } else { hi[2] }]);
    }
    for f in [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]] {
        idx.extend([f[0], f[1], f[2], f[0], f[2], f[3]].map(|k| base + k));
    }
}

/// A "machine": a long base box and a short arm box, not connected.
fn machine() -> Document {
    let (mut p, mut i) = (Vec::new(), Vec::new());
    cuboid(&mut p, &mut i, [-1.0, 0.0, -0.2], [1.0, 0.2, 0.2]);
    cuboid(&mut p, &mut i, [0.4, 0.5, -0.05], [0.6, 1.5, 0.05]);
    let mut s = IrScene::default();
    s.meshes.push(IrMesh { id: 3, name: "machine".into(), normals: vec![[0.0, 1.0, 0.0]; p.len()], positions: p, indices: i, ..Default::default() });
    s.nodes.push(node(1, "machine", Some(3), None));
    let mut d = Document::from_scene(s, None);
    d.selection = Some(Selection::Node(1));
    d
}

#[test]
fn rigid_bind_rigs_each_part_in_one_undo_step() {
    let mut d = machine();
    let before = d.scene.clone();
    let opts = RigidOptions { joint: JointKind::Hinge { axis: None, limits: None }, ..RigidOptions::default() };
    let s = d.rigid_bind(3, &RigidTarget::New { name: "machine_rig".into() }, &opts).unwrap();
    assert_eq!((s.bones.len(), s.parts), (2, 2));
    assert_eq!(d.history.undo_labels().len(), 1, "one undo step");
    assert_eq!(d.selected_bones().len(), 2, "new part bones are selected");
    let skin = d.scene.meshes[0].skin.as_ref().expect("bound");
    for inf in &skin.influences_per_vertex {
        assert_eq!(inf.len(), 1);
        assert_eq!(inf[0].weight, 1.0);
    }
    // The second box (vertices 8..16) is entirely on its own bone.
    assert!(skin.influences_per_vertex[8..].iter().all(|l| l[0].bone_index == skin.influences_per_vertex[8][0].bone_index));
    assert_ne!(skin.influences_per_vertex[0][0].bone_index, skin.influences_per_vertex[8][0].bone_index);
    assert_eq!(d.scene.rig.constraints.len(), 2, "a hinge per part");
    assert!(d.undo().unwrap());
    assert_eq!(d.scene, before, "undo restores exactly");
    // A mesh id that does not exist is an error, not a panic.
    assert!(d.rigid_bind(99, &RigidTarget::New { name: "x".into() }, &RigidOptions::default()).is_err());
}

/// One quad with ARKit-named shapes (one under a different spelling) and
/// one that matches nothing.
fn face() -> Document {
    let p = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
    let shape = |name: &str, dy: f32| IrBlendShape { name: name.into(), position_deltas: vec![[0.0, dy, 0.0]; 4], normal_deltas: None, default_weight: 0.0 };
    let mut s = IrScene::default();
    s.meshes.push(IrMesh {
        id: 5,
        name: "face".into(),
        normals: vec![[0.0, 0.0, 1.0]; 4],
        positions: p,
        indices: vec![0, 1, 2, 0, 2, 3],
        blend_shapes: vec![shape("jawOpen", -0.5), shape("eye_blink_left", 0.1), shape("wobble", 1.0)],
        ..Default::default()
    });
    s.nodes.push(node(1, "face", Some(5), None));
    Document::from_scene(s, None)
}

#[test]
fn expression_presets_are_one_step_and_report_what_did_not_match() {
    let mut d = face();
    let r = d.apply_expression_presets(PresetSet::Arkit).unwrap();
    let names: Vec<&str> = d.scene.rig.expressions.iter().map(|x| x.name.as_str()).collect();
    assert!(names.contains(&"jawOpen") && names.contains(&"eyeBlinkLeft"), "{names:?}");
    assert_eq!(d.scene.rig.expressions.len(), 2);
    assert_eq!(r.unmatched.len(), 50, "every other ARKit name is reported");
    assert_eq!(d.history.undo_labels().len(), 1);
    assert!(d.notes.iter().any(|n| n.contains("No matching blend shape")));
    // Running again proposes nothing new and edits nothing.
    let r2 = d.apply_expression_presets(PresetSet::Arkit).unwrap();
    assert_eq!(r2.skipped_existing.len(), 2);
    assert_eq!(d.history.undo_labels().len(), 1);
    // Manual expressions get unique names; removal is undoable.
    let a = d.add_expression("smile", ExpressionCategory::Emotion).unwrap();
    let b = d.add_expression("smile", ExpressionCategory::Emotion).unwrap();
    assert_ne!(d.scene.rig.expression(a).unwrap().name, d.scene.rig.expression(b).unwrap().name);
    d.remove_expression(a).unwrap();
    assert!(d.scene.rig.expression(a).is_none());
    d.undo().unwrap();
    assert!(d.scene.rig.expression(a).is_some());
    assert!(d.remove_expression(999).is_err());
}

#[test]
fn expression_sliders_deform_the_preview_only() {
    let mut s = Studio::new(registry());
    s.doc = face();
    s.doc.apply_expression_presets(PresetSet::Arkit).unwrap();
    let jaw = s.doc.scene.rig.expressions.iter().find(|x| x.name == "jawOpen").unwrap().id;
    s.evaluate();
    let rest = s.view.deformed[0].positions.clone();
    s.set_pose_mode(true);
    s.pose.as_mut().unwrap().set_expression_weight(jaw, 0.5);
    s.evaluate();
    let moved = &s.view.deformed[0].positions;
    for (a, b) in rest.iter().zip(moved) {
        assert!((b[1] - (a[1] - 0.25)).abs() < 1e-6, "half the jawOpen delta: {a:?} → {b:?}");
    }
    let p = s.pose.as_mut().unwrap();
    p.set_expression_weight(jaw, f32::NAN);
    assert_eq!(p.expression_weight(jaw), 0.0, "NaN counts as 0");
    assert!(p.expression_weights.is_empty());
    s.evaluate();
    assert_eq!(s.view.deformed[0].positions, rest);
    assert_eq!(s.doc.history.undo_labels().len(), 1, "previewing edits nothing");
}

/// Spine with two legs straight down and two arms hanging 60° below
/// horizontal, all with roles and sides.
fn creature() -> Document {
    let mut d = Document::default();
    let sk = d.new_skeleton("creature", 1.0).unwrap();
    let root = d.scene.skeletons[0].bones[0].id;
    let add = |d: &mut Document, name: &str, head: [f64; 3], tail: [f64; 3], side: BoneSide| {
        let out = rig_tools::add_bone(&d.scene, sk, Some(root), name, head, tail);
        d.apply_tool(out, &[]).unwrap();
        let b = d.scene.skeletons[0].bones.iter().position(|b| b.name == name).unwrap();
        d.edit_props(&[BoneRef { skeleton: 0, bone: b }], |p| {
            p.role = BoneRole::Limb;
            p.side = side;
        })
        .unwrap();
    };
    let (s60, c60) = (60f64.to_radians().sin(), 60f64.to_radians().cos());
    add(&mut d, "leg.L", [-0.2, 1.0, 0.0], [-0.2, 0.0, 0.0], BoneSide::Left);
    add(&mut d, "leg.R", [0.2, 1.0, 0.0], [0.2, 0.0, 0.0], BoneSide::Right);
    add(&mut d, "arm.L", [-0.3, 1.8, 0.0], [-0.3 - 0.5 * c60, 1.8 - 0.5 * s60, 0.0], BoneSide::Left);
    add(&mut d, "arm.R", [0.3, 1.8, 0.0], [0.3 + 0.5 * c60, 1.8 - 0.5 * s60, 0.0], BoneSide::Right);
    d
}

#[test]
fn normaliser_straightens_arms_in_one_step_and_undoes() {
    let mut d = creature();
    let checks = motion::rest_pose_check(&d.scene);
    assert_eq!(checks.len(), 2, "two arms, legs excluded: {checks:?}");
    assert!(checks.iter().all(|c| c.kind == RestKind::Other));
    let steps = d.history.undo_labels().len();
    let before = d.scene.clone();
    assert_eq!(d.normalize_rest_pose(ReferencePose::T).unwrap(), 2);
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    assert!(motion::rest_pose_check(&d.scene).iter().all(|c| c.kind == RestKind::TPose));
    // Unbound skeleton: bind follows rest.
    assert!(d.scene.skeletons[0].bones.iter().all(|b| b.rest_local == b.bind_local));
    assert_eq!(d.normalize_rest_pose(ReferencePose::T).unwrap(), 0, "already a T-pose");
    assert!(d.notes.iter().any(|n| n.contains("needed changing")));
    d.normalize_rest_pose(ReferencePose::A).unwrap();
    assert!(motion::rest_pose_check(&d.scene).iter().all(|c| c.kind == RestKind::APose));
    d.undo().unwrap();
    d.undo().unwrap();
    assert_eq!(d.scene, before);
}

#[test]
fn test_motion_plays_scrubs_and_stops_in_pose_mode() {
    let mut s = Studio::new(registry());
    s.doc = creature();
    s.set_pose_mode(true);
    let rest = ScenePose::rest(&s.doc.scene);
    let p = s.pose.as_mut().unwrap();
    assert!(!p.advance(0.1), "nothing playing");
    p.set_motion(Some(TestMotion::Walk));
    assert!(p.advance(0.25));
    assert!(!p.advance(f64::NAN) && !p.advance(-1.0));
    let walking = p.preview(&s.doc.scene).pose;
    assert_ne!(walking, rest, "the legs move");
    p.set_motion_time(0.25);
    assert!(!p.motion.as_ref().unwrap().playing, "scrubbing pauses");
    assert_eq!(p.preview(&s.doc.scene).pose, walking, "deterministic at the same time");
    assert!(!p.advance(0.1), "paused");
    p.set_motion(None);
    assert_eq!(p.preview(&s.doc.scene).pose, rest, "stop returns to the FK pose");
    assert!(s.doc.history.undo_labels().len() <= 9, "playback edits nothing");
}

#[test]
fn clicking_the_model_places_a_landmark_inside_it_and_generation_uses_it() {
    let mut s = Studio::new(registry());
    s.doc = machine();
    s.evaluate();
    s.camera = bw_render::OrbitCamera { target: glam::Vec3::new(0.5, 1.0, 0.0), distance: 4.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    s.camera.frame(glam::Vec3::new(0.4, 0.5, -0.05), glam::Vec3::new(0.6, 1.5, 0.05));
    let size = glam::Vec2::new(400.0, 400.0);
    // Not placing: the click is not consumed.
    assert!(!s.place_landmark_at(size * 0.5, size));
    let t = s.workflow.library.find("tentacle").expect("built-in").clone();
    s.workflow.template = s.workflow.library.templates.iter().position(|x| x.id == t.id).unwrap();
    let name = t.landmarks[0].name.clone();
    // A miss keeps waiting.
    s.workflow.placing = Some(name.clone());
    assert!(s.place_landmark_at(glam::Vec2::new(1.0, 1.0), size));
    assert_eq!(s.workflow.placing.as_deref(), Some(name.as_str()));
    // A hit on the arm box lands inside it, centred in its thin direction.
    assert!(s.place_landmark_at(size * 0.5, size));
    assert!(s.workflow.placing.is_none());
    let p = s.workflow.landmarks[&name];
    assert!((p[0] - 0.5).abs() < 0.02 && p[2].abs() < 0.06 && (0.5..=1.5).contains(&p[1]), "inside the arm: {p:?}");
    let markers = s.workflow.landmark_markers();
    assert_eq!(markers.len(), t.landmarks.len());
    assert!(markers.iter().any(|(n, q, placed)| *n == name && *placed && *q == p));
    // Generation uses it: a joint sits on the placed landmark.
    let (params, landmarks) = (s.workflow.params.clone(), s.workflow.landmarks.clone());
    s.doc.generate_template(&t, &params, &landmarks, bw_templates::Target::NewSkeleton { name: "t".into() }).unwrap();
    let sk = &s.doc.scene.skeletons[0];
    let hit = sk.world_rest_matrices().iter().zip(&sk.bones).any(|(w, b)| {
        [rig_tools::head_of(w), rig_tools::tail_of(w, b.length)].iter().any(|j| bw_math::length(bw_math::sub(*j, p)) < 1e-6)
    });
    assert!(hit, "a generated joint sits on the placed landmark");
    // Choosing another template resets placements.
    s.workflow.template = (s.workflow.template + 1) % s.workflow.library.templates.len();
    s.workflow.landmarks.clear();
    assert!(s.workflow.landmark_markers().iter().all(|(_, _, placed)| !placed));
}

#[test]
fn workflows_panel_runs_headless() {
    let ctx = egui::Context::default();
    // Rig mode with a mesh selected (rigid parts) and nothing else.
    let mut s = Studio::new(registry());
    s.open_tab(crate::studio::Tab::Workflows); // a dock tab (ADR-0033)
    s.doc = machine();
    run_ui(&mut s, &ctx, Vec::new());
    // Pose mode with a playing motion, expressions and a selected bone.
    let mut s = Studio::new(registry());
    s.open_tab(crate::studio::Tab::Workflows);
    s.doc = creature();
    s.doc.add_expression("smile", ExpressionCategory::Emotion).unwrap();
    s.doc.selection = Some(Selection::Bone(BoneRef { skeleton: 0, bone: 1 }));
    s.set_pose_mode(true);
    s.pose.as_mut().unwrap().set_motion(Some(TestMotion::Walk));
    for _ in 0..3 {
        run_ui(&mut s, &ctx, Vec::new());
    }
    assert!(s.pose.as_ref().unwrap().motion.as_ref().unwrap().time >= 0.0);
}
