//! Pose drivers in Studio (ADR-0078 slice 2): document actions, the Pose
//! mode preview and the Rig panel section.

use crate::document::{BoneRef, Document};
use crate::pose_mode::{ClipPlayback, PoseMode};
use crate::timeline::ClipClock;
use bw_ir::*;
use bw_math::{Trs, quat_from_axis_angle, quat_mul};
use std::collections::BTreeMap;

const SK: u32 = 4;
const MESH: u32 = 6;
const FORE: BoneRef = BoneRef { skeleton: 0, bone: 1 };

fn scene() -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "arm".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "upper", Trs::IDENTITY, 1.0));
    sk.bones.push(IrBone::new(1, 0, "fore", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 1.0));
    sk.recount_roots();
    let mut m = IrMesh { id: MESH, name: "body".into(), positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], indices: vec![0, 1, 2], ..Default::default() };
    for n in ["elbow_fix", "smile"] {
        m.blend_shapes.push(IrBlendShape { name: n.into(), position_deltas: vec![[0.0, 0.0, 0.1]; 3], normal_deltas: None, default_weight: 0.0 });
    }
    IrScene { skeletons: vec![sk], meshes: vec![m], ..Default::default() }
}

fn bent() -> bw_math::Quat {
    quat_from_axis_angle([1.0, 0.0, 0.0], 1.2)
}

/// A document with a driver on the forearm: pose "bent" sets elbow_fix to 1.
fn rigged() -> (Document, u32) {
    let mut d = Document::from_scene(scene(), None);
    let key = BoneKey { skeleton: SK, bone: 1 };
    let id = d.add_pose_driver(key).unwrap();
    assert_eq!(d.add_driver_pose(id, bent()).unwrap(), 0);
    d.set_driver_pose_weight(id, 0, MESH, "elbow_fix", 1.0).unwrap();
    (d, id)
}

fn weight(pv: &crate::pose_mode::Preview, shape: usize) -> f32 {
    pv.morph_weights.as_ref().map_or(0.0, |w| w[0][shape])
}

#[test]
fn driver_actions_are_undo_steps_and_refuse_poses_they_cannot_tell_apart() {
    let (mut d, id) = rigged();
    let drv = d.pose_driver(id).unwrap().clone();
    assert_eq!(drv.name, "fore_driver");
    assert_eq!(drv.poses[0].morphs, vec![MorphBinding { mesh: MESH, shape: "elbow_fix".into(), weight: 1.0 }]);
    assert!(d.add_driver_pose(id, bw_math::QUAT_IDENTITY).unwrap_err().contains("rest pose"));
    assert!(d.add_driver_pose(id, bent()).unwrap_err().contains("pose 1"));
    // Weight 0 removes the binding.
    d.set_driver_pose_weight(id, 0, MESH, "elbow_fix", 0.0).unwrap();
    assert!(d.pose_driver(id).unwrap().poses[0].morphs.is_empty());
    for _ in 0..4 {
        assert!(d.undo().unwrap());
    }
    assert!(d.scene.rig.pose_drivers.is_empty(), "add, pose, weight and removal were one step each");
    // A second driver on the same bone gets its own name.
    let (mut d, _) = rigged();
    let second = d.add_pose_driver(BoneKey { skeleton: SK, bone: 1 }).unwrap();
    assert_eq!(d.pose_driver(second).unwrap().name, "fore_driver_01");
}

#[test]
fn pose_mode_shows_the_corrective_as_the_bone_bends() {
    let (d, _) = rigged();
    let s = &d.scene;
    let mut p = PoseMode::new(s);
    assert!(weight(&p.preview(s), 0).abs() < 1e-5, "at rest (the regularised solve leaves ~1e-7)");
    let mut local = p.local(FORE).unwrap();
    local.r = bent();
    assert!(p.set_local(FORE, local));
    assert!((weight(&p.preview(s), 0) - 1.0).abs() < 1e-3);
    assert!((weight(&p.preview_live(s), 0) - 1.0).abs() < 1e-3, "the live preview too");
    assert!(weight(&p.preview(s), 1).abs() < 1e-6, "other shapes untouched");
}

#[test]
fn clip_expression_and_driver_weights_add_up() {
    let (mut d, _) = rigged();
    // A clip that bends the forearm and keys smile at 0.3.
    let r = |q: bw_math::Quat| q.map(|v| v as f32);
    let bend = IrAnimChannel { target: AnimTarget::Bone { skeleton: SK, bone_id: 1 }, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: [r(bent()), r(bent())].concat() };
    let w = IrAnimChannel { target: AnimTarget::Morph { mesh: MESH }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![0.0, 0.3, 0.0, 0.3] };
    d.scene.animations.push(IrAnimationClip { name: "hold".into(), channels: vec![bend, w] });
    let mut x = IrExpression::new(0, "grin");
    x.morphs.push(MorphBinding { mesh: MESH, shape: "smile".into(), weight: 0.5 });
    d.scene.rig.expressions.push(x);
    let s = &d.scene;
    let mut p = PoseMode::new(s);
    p.set_clip(Some(ClipPlayback { name: "hold".into(), clock: ClipClock { time: 0.5, ..ClipClock::new(false, 1.0) } }));
    p.expression_weights = BTreeMap::from([(0, 1.0)]);
    let pv = p.preview(s);
    assert!((weight(&pv, 0) - 1.0).abs() < 1e-3, "the driver reads the clip's pose");
    assert!((weight(&pv, 1) - 0.8).abs() < 1e-5, "clip 0.3 + expression 0.5 (before, the expression replaced the clip)");
}

#[test]
fn the_rig_panel_shows_the_pose_drivers_section() {
    use crate::tests::{registry, run_ui};
    let (doc, _) = rigged();
    let mut st = crate::studio::Studio::new(registry());
    st.doc = doc;
    st.doc.click_bone(FORE, false);
    st.set_pose_mode(true);
    st.open_tab(crate::studio::Tab::Rig);
    let ctx = eframe::egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut st, &ctx, Vec::new());
    let out = run_ui(&mut st, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for want in ["Pose drivers", "Add pose driver", "Add pose from current", "fore_driver", "Pose 1: 69° from rest", "elbow_fix", "Go to", "Remove driver", "automatic radius"] {
        assert!(labels.iter().any(|l| l.contains(want)), "missing {want:?} in {labels:?}");
    }
    // "Go to" is what the panel does: it puts the bone in the pose.
    let rest = st.doc.scene.skeletons[0].bones[1].rest_local;
    let p = st.pose.as_mut().unwrap();
    let mut local = p.local(FORE).unwrap();
    local.r = quat_mul(rest.r, bent());
    p.set_local(FORE, local);
    assert_eq!(st.current_relative_rotation(FORE).map(|q| bw_rig_engine::pose_driver::rotation_distance(q, bent()) < 1e-9), Some(true));
}


/// The arm with a skinned ring around the elbow (half on each bone) and a
/// cap on each bone.
fn skinned() -> Document {
    let mut s = scene();
    let ibms = s.skeletons[0].world_bind_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    let mut positions = Vec::new();
    let mut inf = Vec::new();
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::TAU / 8.0;
        positions.push([0.3 * a.cos(), 1.0, 0.3 * a.sin()]);
        inf.push(vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }]);
    }
    positions.extend([[0.0, 0.5, 0.0], [0.0, 1.5, 0.0]]);
    inf.extend([vec![Influence { bone_index: 0, weight: 1.0 }], vec![Influence { bone_index: 1, weight: 1.0 }]]);
    let mut indices = Vec::new();
    for i in 0..8u32 {
        indices.extend([i, (i + 1) % 8, 8, (i + 1) % 8, i, 9]);
    }
    s.meshes[0] = IrMesh { id: MESH, name: "body".into(), positions, indices, skin: Some(IrSkinBinding { skeleton: SK, influences_per_vertex: inf, inverse_bind_matrices: ibms }), ..Default::default() };
    Document::from_scene(s, None)
}

fn lbs(s: &IrScene, pv: &crate::pose_mode::Preview, method: bw_rig_engine::SkinMethod) -> Vec<[f32; 3]> {
    let mut out = bw_rig_engine::Deformed::default();
    let w = pv.morph_weights.as_ref().map(|w| w[0].as_slice());
    bw_rig_engine::deform_mesh_with(s, 0, &pv.pose, w, None, method, &mut out).unwrap();
    out.positions
}

#[test]
fn an_automatic_corrective_is_one_undo_step_and_fixes_the_pose() {
    use crate::document_pose_drivers::CorrectiveSource;
    use bw_rig_engine::SkinMethod;
    let mut d = skinned();
    let s0 = d.scene.clone();
    let id = d.add_pose_driver(BoneKey { skeleton: SK, bone: 1 }).unwrap();
    let mut p = PoseMode::new(&d.scene);
    let mut local = p.local(FORE).unwrap();
    local.r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    p.set_local(FORE, local);
    let pv = p.preview_without_drivers(&d.scene);
    let made = d.add_corrective(id, MESH, &pv.pose, pv.morph_weights.as_deref(), CorrectiveSource::Automatic { smoothing: 0 }).unwrap();
    assert_eq!((made.shape.as_str(), made.pose, made.moved), ("fore_driver_pose1_fix", 0, 8));
    assert_eq!(d.pose_driver(id).unwrap().poses.len(), 1);
    // In the pose, LBS plus the driven shape is the DQS result.
    let s = &d.scene;
    let want = lbs(s, &p.preview_without_drivers(s), SkinMethod::DualQuaternion);
    let got = lbs(s, &p.preview(s), SkinMethod::Linear);
    let err = got.iter().zip(&want).flat_map(|(a, b)| (0..3).map(move |k| (a[k] - b[k]).abs())).fold(0.0f32, f32::max);
    assert!(err < 1e-4, "max error {err}");
    // At rest the shape is off.
    let rest = PoseMode::new(s);
    assert!(lbs(s, &rest.preview(s), SkinMethod::Linear).iter().zip(&s.meshes[0].positions).all(|(a, b)| (0..3).all(|k| (a[k] - b[k]).abs() < 1e-4)));
    // A second corrective in the same pose reuses the pose.
    let target: Vec<[f32; 3]> = got.iter().map(|q| [q[0], q[1] + 0.01, q[2]]).collect();
    let pv = p.preview_without_drivers(&d.scene);
    let again = d.add_corrective(id, MESH, &pv.pose, pv.morph_weights.as_deref(), CorrectiveSource::Target(target)).unwrap();
    assert_eq!((again.shape.as_str(), again.pose), ("fore_driver_pose1_fix_01", 0));
    assert_eq!(d.pose_driver(id).unwrap().poses.len(), 1);
    assert!(d.undo().unwrap() && d.undo().unwrap() && d.undo().unwrap());
    assert_eq!(d.scene, s0, "driver, then each corrective: one undo step each");
    // Nothing to fix at rest, and unskinned meshes are refused; neither leaves a trace.
    let mut d = skinned();
    let id = d.add_pose_driver(BoneKey { skeleton: SK, bone: 1 }).unwrap();
    let before = d.scene.clone();
    let rest = PoseMode::new(&d.scene).preview_without_drivers(&d.scene);
    assert!(d.add_corrective(id, MESH, &rest.pose, None, CorrectiveSource::Automatic { smoothing: 0 }).unwrap_err().contains("rest pose"));
    let (mut u, uid) = rigged();
    let pv = p.preview_without_drivers(&u.scene);
    assert!(u.add_corrective(uid, MESH, &pv.pose, None, CorrectiveSource::Automatic { smoothing: 0 }).unwrap_err().contains("not skinned"));
    assert_eq!(d.scene, before);
}

#[test]
fn sculpting_a_corrective_is_one_undo_step_per_stroke() {
    use crate::document_pose_drivers::CorrectiveSource;
    use crate::sculpt_mode::CorrectiveSculpt;
    use bw_skinning::sculpt::CorrectiveBrush;
    let mut d = skinned();
    let mi = 0;
    d.scene.meshes[mi].blend_shapes.push(IrBlendShape { name: "plain".into(), position_deltas: vec![[0.0; 3]; 10], normal_deltas: None, default_weight: 0.0 });
    assert!(CorrectiveSculpt::new(&d, MESH, "plain").err().unwrap().contains("not a corrective"));
    let id = d.add_pose_driver(BoneKey { skeleton: SK, bone: 1 }).unwrap();
    let mut p = PoseMode::new(&d.scene);
    let mut local = p.local(FORE).unwrap();
    local.r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    p.set_local(FORE, local);
    let pv = p.preview_without_drivers(&d.scene);
    let made = d.add_corrective(id, MESH, &pv.pose, pv.morph_weights.as_deref(), CorrectiveSource::Automatic { smoothing: 0 }).unwrap();
    let shape_deltas = |d: &Document| d.scene.meshes[mi].blend_shapes.iter().find(|b| b.name == made.shape).unwrap().position_deltas.clone();
    let before = shape_deltas(&d);
    let mut sc = CorrectiveSculpt::new(&d, MESH, &made.shape).unwrap();
    sc.settings.brush = CorrectiveBrush::Inflate;
    sc.settings.radius = 0.5;
    sc.settings.strength = 1.0;
    sc.dab([0.3, 1.0, 0.0], 1.0);
    sc.dab([0.3, 1.0, 0.0], 1.0);
    let shown = sc.view_scene(&d.scene).expect("a stroke is open");
    assert_ne!(shown.meshes[mi].blend_shapes.iter().find(|b| b.name == made.shape).unwrap().position_deltas, before, "the viewport sees the working deltas");
    assert_eq!(shape_deltas(&d), before, "the document is untouched until the stroke ends");
    let n = sc.end_stroke(&mut d).unwrap();
    assert!(n > 0);
    assert!(sc.view_scene(&d.scene).is_none());
    assert_eq!(shape_deltas(&d), sc.deltas);
    // Grab moves by a bind-space vector.
    sc.settings.brush = CorrectiveBrush::Grab;
    sc.grab([0.0, 1.5, 0.0], [0.0, 0.1, 0.0]);
    sc.end_stroke(&mut d).unwrap();
    assert!(d.undo().unwrap() && d.undo().unwrap(), "each stroke is one undo step");
    assert_eq!(shape_deltas(&d), before);
    assert!(sc.sync(&d));
    assert_eq!(sc.deltas, before, "the working copy follows undo");
    // A cancelled stroke changes nothing.
    sc.settings.brush = CorrectiveBrush::Inflate;
    sc.dab([0.3, 1.0, 0.0], 1.0);
    sc.cancel_stroke();
    assert_eq!(sc.deltas, before);
    assert_eq!(sc.end_stroke(&mut d).unwrap(), 0);
    // Removing the driver ends the mode: the shape is no longer a corrective.
    d.remove_pose_driver(id).unwrap();
    assert!(!sc.sync(&d));
}

#[test]
fn studio_sculpt_mode_needs_pose_mode_and_excludes_weight_paint() {
    use crate::document_pose_drivers::CorrectiveSource;
    let mut st = crate::studio::Studio::new(crate::tests::registry());
    st.doc = skinned();
    let id = st.doc.add_pose_driver(BoneKey { skeleton: SK, bone: 1 }).unwrap();
    st.set_pose_mode(true);
    let p = st.pose.as_mut().unwrap();
    let mut local = p.local(FORE).unwrap();
    local.r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    p.set_local(FORE, local);
    let pv = st.pose.as_ref().unwrap().preview_without_drivers(&st.doc.scene);
    let made = st.doc.add_corrective(id, MESH, &pv.pose, pv.morph_weights.as_deref(), CorrectiveSource::Automatic { smoothing: 0 }).unwrap();
    st.toggle_sculpt(MESH, &made.shape);
    assert!(st.sculpt.is_some() && st.paint.is_none());
    st.evaluate();
    assert!(st.sculpt.is_some());
    st.toggle_sculpt(MESH, &made.shape);
    assert!(st.sculpt.is_none(), "the same shape toggles it off");
    st.toggle_sculpt(MESH, &made.shape);
    st.set_pose_mode(false);
    st.evaluate();
    assert!(st.sculpt.is_none(), "leaving Pose mode ends sculpting");
}