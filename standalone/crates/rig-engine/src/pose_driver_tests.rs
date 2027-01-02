//! Pose drivers (ADR-0078 slice 2): RBF interpolation between bone poses.

use super::*;
use bw_ir::*;
use bw_math::{Trs, quat_from_axis_angle};
use std::collections::BTreeMap;

const SK: u32 = 3;
const MESH: u32 = 9;

fn scene() -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "k".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "upper", Trs::IDENTITY, 1.0));
    // A rest rotation, so relative rotations are tested, not raw locals.
    let rest = Trs { t: [0.0, 1.0, 0.0], r: quat_from_axis_angle([1.0, 0.0, 0.0], 0.3), s: [1.0; 3] };
    sk.bones.push(IrBone::new(1, 0, "fore", rest, 1.0));
    sk.recount_roots();
    let mut m = IrMesh { id: MESH, name: "m".into(), positions: vec![[0.0; 3]; 3], indices: vec![0, 1, 2], ..Default::default() };
    for name in ["bend", "lift"] {
        m.blend_shapes.push(IrBlendShape { name: name.into(), position_deltas: vec![[0.0, 1.0, 0.0]; 3], normal_deltas: None, default_weight: 0.0 });
    }
    IrScene { skeletons: vec![sk], meshes: vec![m], ..Default::default() }
}

fn bind(shape: &str, weight: f32) -> MorphBinding {
    MorphBinding { mesh: MESH, shape: shape.into(), weight }
}

fn driver(poses: Vec<DriverPose>, mode: PoseDriverMode) -> IrPoseDriver {
    IrPoseDriver { id: 0, name: "elbow".into(), bone: BoneKey { skeleton: SK, bone: 1 }, enabled: true, mode, radius: None, poses }
}

fn bend(angle: f64) -> Quat {
    quat_from_axis_angle([1.0, 0.0, 0.0], angle)
}

/// Weights with the forearm at `rel` relative to its rest.
fn weights_at(s: &IrScene, rel: Quat) -> Vec<f32> {
    let mut pose = ScenePose::rest(s);
    let rest = s.skeletons[0].bones[1].rest_local.r;
    pose.skeletons[0].locals[1].r = quat_mul(rest, rel);
    let mut w = full_weights(s, None);
    apply_pose_drivers(s, &pose, &mut w);
    w[0].clone()
}

#[test]
fn a_stored_pose_gives_its_weights_and_the_rest_pose_none() {
    let mut s = scene();
    s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.5), morphs: vec![bind("bend", 1.0)], bones: Vec::new() }], PoseDriverMode::Rotation));
    assert!(weights_at(&s, QUAT_IDENTITY)[0].abs() < 1e-5);
    assert!((weights_at(&s, bend(1.5))[0] - 1.0).abs() < 1e-4);
    // Smooth and rising in between; untouched shapes stay at 0.
    let mut last = 0.0;
    for k in 1..15 {
        let w = weights_at(&s, bend(0.1 * k as f64));
        assert!(w[0] >= last - 1e-6 && (0.0..=1.0).contains(&w[0]), "k {k}: {w:?}");
        assert_eq!(w[1], 0.0);
        last = w[0];
    }
}

#[test]
fn several_poses_each_reach_their_own_shapes() {
    let mut s = scene();
    let poses = vec![
        DriverPose { rotation: bend(1.2), morphs: vec![bind("bend", 1.0)], bones: Vec::new() },
        DriverPose { rotation: quat_from_axis_angle([0.0, 0.0, 1.0], 1.2), morphs: vec![bind("lift", 0.8)], bones: Vec::new() },
        DriverPose { rotation: bend(-1.0), morphs: vec![bind("bend", 0.5), bind("lift", 0.5)], bones: Vec::new() },
    ];
    s.rig.pose_drivers.push(driver(poses.clone(), PoseDriverMode::Rotation));
    for p in &poses {
        let w = weights_at(&s, p.rotation);
        for (i, name) in ["bend", "lift"].iter().enumerate() {
            let want = p.morphs.iter().find(|m| m.shape == *name).map_or(0.0, |m| m.weight);
            assert!((w[i] - want).abs() < 1e-3, "{p:?}: {name} {} vs {want}", w[i]);
        }
    }
    // The radius is the mean distance between the poses.
    let solved = solve_driver(&s, &s.rig.pose_drivers[0]).unwrap();
    assert_eq!(solved.centres.len(), 4);
    assert!(solved.radius > 0.5 && solved.radius < 3.0, "{}", solved.radius);
}

#[test]
fn swing_mode_ignores_twist_about_the_bone() {
    let twist = quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
    for (mode, ignores) in [(PoseDriverMode::Swing, true), (PoseDriverMode::Rotation, false)] {
        let mut s = scene();
        s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.0), morphs: vec![bind("bend", 1.0)], bones: Vec::new() }], mode));
        let plain = weights_at(&s, bend(1.0))[0];
        let twisted = weights_at(&s, quat_mul(bend(1.0), twist))[0];
        assert!((plain - 1.0).abs() < 1e-3);
        assert_eq!((twisted - plain).abs() < 1e-3, ignores, "{mode:?}: {plain} vs {twisted}");
    }
}

#[test]
fn drivers_add_to_the_base_weights_and_clamp() {
    let mut s = scene();
    s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.0), morphs: vec![bind("bend", 1.0)], bones: Vec::new() }], PoseDriverMode::Rotation));
    let mut pose = ScenePose::rest(&s);
    let rest = s.skeletons[0].bones[1].rest_local.r;
    pose.skeletons[0].locals[1].r = quat_mul(rest, bend(1.0));
    let mut w = full_weights(&s, Some(&[vec![0.6, 0.25]]));
    assert_eq!(apply_pose_drivers(&s, &pose, &mut w), 1);
    assert_eq!(w, vec![vec![1.0, 0.25]], "0.6 + 1 is clamped; lift keeps the clip's value");
    // Missing entries use the default weight.
    s.meshes[0].blend_shapes[1].default_weight = 0.4;
    assert_eq!(full_weights(&s, Some(&[vec![0.1]])), vec![vec![0.1, 0.4]]);
}

#[test]
fn disabled_unresolved_or_empty_drivers_do_nothing() {
    let base = scene();
    let good = DriverPose { rotation: bend(1.0), morphs: vec![bind("bend", 1.0)], bones: Vec::new() };
    type Edit = Box<dyn Fn(&mut IrPoseDriver)>;
    let cases: Vec<Edit> = vec![
        Box::new(|d| d.enabled = false),
        Box::new(|d| d.bone.bone = 77),
        Box::new(|d| d.poses.clear()),
        Box::new(|d| d.poses[0].morphs[0].shape = "gone".into()),
        Box::new(|d| d.radius = Some(0.0)),
        Box::new(|d| d.poses[0].rotation = [f64::NAN, 0.0, 0.0, 1.0]),
        Box::new(|d| d.poses = vec![d.poses[0].clone(); MAX_DRIVER_POSES + 1]),
    ];
    for (i, edit) in cases.iter().enumerate() {
        let mut s = base.clone();
        let mut d = driver(vec![good.clone()], PoseDriverMode::Rotation);
        edit(&mut d);
        s.rig.pose_drivers.push(d);
        assert_eq!(weights_at(&s, bend(1.0)), vec![0.0, 0.0], "case {i}");
    }
}

#[test]
fn coincident_poses_stay_solvable_and_results_are_repeatable() {
    let mut s = scene();
    let p = DriverPose { rotation: bend(0.8), morphs: vec![bind("bend", 1.0)], bones: Vec::new() };
    s.rig.pose_drivers.push(driver(vec![p.clone(), p], PoseDriverMode::Rotation));
    let a = weights_at(&s, bend(0.5));
    assert!(a[0].is_finite() && (0.0..=1.0).contains(&a[0]));
    assert_eq!(a, weights_at(&s, bend(0.5)));
}

#[test]
fn expressions_add_onto_a_clips_weights() {
    let mut s = scene();
    let mut x = IrExpression::new(1, "smile");
    x.morphs.push(bind("lift", 0.5));
    s.rig.expressions.push(x);
    let weights = BTreeMap::from([(1, 1.0f32)]);
    let r = crate::expression::evaluate_expressions_on(&s, &weights, Some(&[vec![0.3, 0.2]]));
    assert_eq!(r.morph_weights, vec![vec![0.3, 0.7]]);
    assert_eq!(crate::expression::evaluate_expressions(&s, &weights).morph_weights, vec![vec![0.0, 0.5]]);
}

#[test]
fn validation_reports_bad_drivers() {
    let codes = |s: &IrScene| -> Vec<(&'static str, IssueLevel)> { validate(s).into_iter().filter(|i| i.code.starts_with("POSE_DRIVER")).map(|i| (i.code, i.level)).collect() };
    let mut s = scene();
    s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.0), morphs: vec![bind("bend", 1.0)], bones: Vec::new() }], PoseDriverMode::Swing));
    assert_eq!(codes(&s), [], "a good driver");
    let mut bad = s.clone();
    bad.rig.pose_drivers[0].radius = Some(-1.0);
    bad.rig.pose_drivers[0].poses.push(DriverPose { rotation: [0.0, 0.0, 0.0, 2.0], morphs: vec![], bones: Vec::new() });
    bad.rig.pose_drivers[0].poses.push(DriverPose { rotation: bend(1.0002), morphs: vec![bind("gone", f32::NAN)], bones: Vec::new() });
    bad.rig.pose_drivers.push(bad.rig.pose_drivers[0].clone());
    bad.rig.pose_drivers[1].bone.bone = 50;
    let got = codes(&bad);
    for want in [("POSE_DRIVER_INVALID", IssueLevel::Error), ("POSE_DRIVER_ID_DUPLICATE", IssueLevel::Error), ("POSE_DRIVER_POSE_DUPLICATE", IssueLevel::Warning), ("POSE_DRIVER_STALE", IssueLevel::Warning)] {
        assert!(got.contains(&want), "missing {want:?} in {got:?}");
    }
    // Saved like the rest of the rig, and left out when there are none.
    let json = serde_json::to_value(&s.rig).unwrap();
    assert_eq!(json["pose_drivers"][0]["mode"], "swing");
    assert_eq!(serde_json::from_value::<IrRig>(json).unwrap(), s.rig);
    assert!(serde_json::to_value(IrRig::default()).unwrap().get("pose_drivers").is_none());
}
/// ADR-0090: a driver scales a bone. A third bone, "helper", hangs from
/// "upper" with a rest scale of 2 on Y; the elbow driver widens it on X.
fn helper_scene() -> IrScene {
    let mut s = scene();
    let rest = Trs { t: [0.3, 0.5, 0.0], r: QUAT_IDENTITY, s: [1.0, 2.0, 1.0] };
    s.skeletons[0].bones.push(IrBone::new(2, 0, "helper", rest, 0.2));
    s.skeletons[0].recount_roots();
    s
}

fn widen(weight: f32) -> BoneScaleBinding {
    BoneScaleBinding { bone: BoneKey { skeleton: SK, bone: 2 }, scale: [3.0, 1.0, 1.0], weight }
}

/// The helper's posed local scale with the forearm at `rel`, after
/// `apply_constraints` (where Studio, clip sampling and bakes run it).
fn helper_scale_at(s: &IrScene, rel: Quat) -> [f64; 3] {
    let mut pose = ScenePose::rest(s);
    let rest = s.skeletons[0].bones[1].rest_local.r;
    pose.skeletons[0].locals[1].r = quat_mul(rest, rel);
    crate::apply_constraints(s, &mut pose);
    pose.skeletons[0].locals[2].s
}

#[test]
fn a_driver_scales_a_bone_from_rest_to_full_idempotently_and_drivers_add() {
    let mut s = helper_scene();
    s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.5), morphs: Vec::new(), bones: vec![widen(1.0)] }], PoseDriverMode::Rotation));
    let near = |a: [f64; 3], b: [f64; 3]| a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-3);
    assert!(near(helper_scale_at(&s, QUAT_IDENTITY), [1.0, 2.0, 1.0]), "rest: the rest scale");
    assert!(near(helper_scale_at(&s, bend(1.5)), [3.0, 2.0, 1.0]), "full: X times 3, Y keeps its rest 2: {:?}", helper_scale_at(&s, bend(1.5)));
    // In between: rising, between 1 and 3, and only on X.
    let mut last = 1.0;
    for k in 1..15 {
        let sc = helper_scale_at(&s, bend(0.1 * k as f64));
        assert!(sc[0] >= last - 1e-6 && sc[0] <= 3.0 + 1e-6 && (sc[1] - 2.0).abs() < 1e-9 && (sc[2] - 1.0).abs() < 1e-9, "k {k}: {sc:?}");
        last = sc[0];
    }
    // Running it twice (a pose evaluated twice) does not scale twice.
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].r = quat_mul(s.skeletons[0].bones[1].rest_local.r, bend(1.5));
    assert_eq!(apply_driver_bones(&s, &mut pose), 1);
    let once = pose.skeletons[0].locals[2].s;
    apply_driver_bones(&s, &mut pose);
    assert_eq!(pose.skeletons[0].locals[2].s, once);
    // A second driver on the same bone adds its part.
    let mut d2 = driver(vec![DriverPose { rotation: bend(1.5), morphs: Vec::new(), bones: vec![BoneScaleBinding { scale: [2.0, 1.0, 1.0], ..widen(1.0) }] }], PoseDriverMode::Rotation);
    d2.id = 1;
    s.rig.pose_drivers.push(d2);
    assert!(near(helper_scale_at(&s, bend(1.5)), [4.0, 2.0, 1.0]), "1 + 2 + 1 = 4: {:?}", helper_scale_at(&s, bend(1.5)));
    // Disabled: nothing changes.
    for d in &mut s.rig.pose_drivers {
        d.enabled = false;
    }
    assert!(near(helper_scale_at(&s, bend(1.5)), [1.0, 2.0, 1.0]));
    // Shape outputs and bone outputs in one driver keep their own columns.
    let mut s = helper_scene();
    s.rig.pose_drivers.push(driver(vec![DriverPose { rotation: bend(1.5), morphs: vec![bind("lift", 0.5)], bones: vec![widen(1.0)] }], PoseDriverMode::Rotation));
    assert!((weights_at(&s, bend(1.5))[1] - 0.5).abs() < 1e-3);
    assert!(near(helper_scale_at(&s, bend(1.5)), [3.0, 2.0, 1.0]));
}
