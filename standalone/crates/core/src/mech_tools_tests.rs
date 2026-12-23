//! Mechanical rigging tests: tool output evaluated through the rig engine.

use super::*;
use bw_ir::{Influence, IrMesh, IrSkinBinding};
use bw_math::{Quat, mat4_transform_point, quat_from_axis_angle, quat_rotate};
use bw_rig_engine::{ScenePose, apply_constraints, read_channel};

const SK: SkeletonId = 3;
const PI: f64 = std::f64::consts::PI;

fn at(t: Vec3) -> Trs {
    Trs { t, ..Trs::IDENTITY }
}

fn at_rot(t: Vec3, r: Quat) -> Trs {
    Trs { t, r, s: [1.0; 3] }
}

fn scene_of(bones: Vec<IrBone>) -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..Default::default() }
}

fn bone(id: u32, parent: i32, name: &str, local: Trs, len: f64) -> IrBone {
    IrBone::new(id, parent, name, local, len)
}

fn sk(s: &IrScene) -> &IrSkeleton {
    s.skeleton(SK).unwrap()
}

fn by_name(s: &IrScene, name: &str) -> u32 {
    sk(s).bones.iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}")).id
}

/// Apply a tool, check exact undo/redo, and return the output.
fn run(s: &mut IrScene, tool: impl FnOnce(&IrScene) -> Result<ToolOutput, CmdError>) -> ToolOutput {
    let out = tool(s).unwrap_or_else(|e| panic!("{e}"));
    let before = s.clone();
    let inv = out.cmd.clone().apply(s).unwrap_or_else(|e| panic!("{e}"));
    let after = s.clone();
    inv.apply(s).unwrap();
    assert_eq!(*s, before, "undo restores exactly");
    out.cmd.clone().apply(s).unwrap();
    assert_eq!(*s, after, "redo is deterministic");
    out
}

fn code(r: Result<ToolOutput, CmdError>) -> &'static str {
    r.expect_err("expected an error").code
}

fn pose_of(s: &IrScene) -> ScenePose {
    ScenePose::rest(s)
}

fn solved(s: &IrScene, mut pose: ScenePose) -> (ScenePose, Vec<Mat4>) {
    let st = apply_constraints(s, &mut pose);
    assert!(st.problems.is_empty(), "{st:?}");
    let w = pose.skeletons[0].world(sk(s));
    (pose, w)
}

fn idx(s: &IrScene, name: &str) -> usize {
    sk(s).index_of(by_name(s, name)).unwrap()
}

fn rest_of(s: &IrScene, name: &str) -> Trs {
    sk(s).bones[idx(s, name)].rest_local
}

fn near(a: Vec3, b: Vec3, eps: f64) -> bool {
    length(sub(a, b)) <= eps
}

/// Body (root) with a wheel of radius 0.5 whose axle is local +X.
fn vehicle(wheel_rot: Quat) -> IrScene {
    scene_of(vec![bone(0, -1, "body", Trs::IDENTITY, 1.0), bone(1, 0, "wheel", at_rot([0.0, 0.5, 0.0], wheel_rot), 0.5)])
}

fn roll_of(s: &IrScene, pose: &ScenePose, ch: Channel) -> f64 {
    read_channel(&pose.skeletons[0].locals[1], &sk(s).bones[1].rest_local, ch)
}

/// Height-independent slip: world z of the wheel's bottom point after the
/// body moved `d` along `axis` (0 = no slip at first order).
fn bottom_slip(s: &IrScene, pose: &ScenePose, d: f64) -> f64 {
    let w = pose.skeletons[0].world(sk(s));
    let bottom = mat4_transform_point(&w[1], [0.0, -0.5, 0.0]);
    let rest = mat4_transform_point(&sk(s).world_rest_matrices()[1], [0.0, -0.5, 0.0]);
    (bottom[2] - rest[2]) / d
}

fn driver_ratio(s: &IrScene) -> f64 {
    match &s.rig.constraints.last().unwrap().kind {
        ConstraintKind::Driver { ratio, .. } => *ratio,
        k => panic!("{k:?}"),
    }
}

#[test]
fn wheel_rolls_one_radian_per_radius_of_travel() {
    let mut s = vehicle(bw_math::QUAT_IDENTITY);
    let src = TravelSource::Bone { bone: 0, channel: Channel::TranslateZ };
    let out = run(&mut s, |s| wheel_from_travel(s, SK, 1, &src, 0.5, Channel::RotateX, [0.0, 1.0, 0.0]));
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert_eq!(driver_ratio(&s), 2.0, "axle +X, up +Y, travel +Z: +1/r");
    assert_eq!(sk(&s).bones[1].role, BoneRole::Wheel);
    for d in [0.05, 0.25, 0.5, 1.0] {
        let mut p = pose_of(&s);
        p.skeletons[0].locals[0].t[2] = d;
        let (p, _) = solved(&s, p);
        assert!((roll_of(&s, &p, Channel::RotateX) - d / 0.5).abs() < 1e-12, "d = {d}");
    }
    // Travelling backwards rolls backwards.
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].t[2] = -0.5;
    let (p, _) = solved(&s, p);
    assert!((roll_of(&s, &p, Channel::RotateX) + 1.0).abs() < 1e-12);
}

#[test]
fn wheel_does_not_slip_for_every_axle_orientation() {
    // The contact point of a correctly signed wheel stays put to first order;
    // a wrong sign would give a slip of about 2.
    let cases = [
        (bw_math::QUAT_IDENTITY, Channel::RotateX, 2.0),
        (quat_from_axis_angle([0.0, 1.0, 0.0], PI), Channel::RotateX, -2.0),
    ];
    for (rot, ch, want) in cases {
        let mut s = vehicle(rot);
        let src = TravelSource::Bone { bone: 0, channel: Channel::TranslateZ };
        run(&mut s, |s| wheel_from_travel(s, SK, 1, &src, 0.5, ch, [0.0, 1.0, 0.0]));
        assert!((driver_ratio(&s) - want).abs() < 1e-12, "{rot:?}");
        let d = 1e-4;
        let mut p = pose_of(&s);
        p.skeletons[0].locals[0].t[2] = d;
        let (p, _) = solved(&s, p);
        assert!(bottom_slip(&s, &p, d).abs() < 1e-6, "slip {}", bottom_slip(&s, &p, d));
    }
}

#[test]
fn wheel_axle_z_travels_along_x_with_negative_sign() {
    // Z × Y = −X: rolling towards +X turns a Z-axle wheel the other way.
    let mut s = vehicle(bw_math::QUAT_IDENTITY);
    let src = TravelSource::Bone { bone: 0, channel: Channel::TranslateX };
    run(&mut s, |s| wheel_from_travel(s, SK, 1, &src, 0.25, Channel::RotateZ, [0.0, 1.0, 0.0]));
    assert!((driver_ratio(&s) + 4.0).abs() < 1e-12);
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].t[0] = 0.5;
    let (p, _) = solved(&s, p);
    assert!((roll_of(&s, &p, Channel::RotateZ) + 2.0).abs() < 1e-12);
}

#[test]
fn wheel_sign_follows_the_travel_bone_frame() {
    // The travel bone sits under a parent turned 180° about Y: its local +Z
    // is world −Z, so the same wheel needs the opposite sign.
    let mut s = scene_of(vec![
        bone(0, -1, "pivot", at_rot([0.0; 3], quat_from_axis_angle([0.0, 1.0, 0.0], PI)), 1.0),
        bone(1, 0, "body", Trs::IDENTITY, 1.0),
        bone(2, -1, "wheel", at([0.0, 0.5, 0.0]), 0.5),
    ]);
    let src = TravelSource::Bone { bone: 1, channel: Channel::TranslateZ };
    run(&mut s, |s| wheel_from_travel(s, SK, 2, &src, 0.5, Channel::RotateX, [0.0, 1.0, 0.0]));
    assert!((driver_ratio(&s) + 2.0).abs() < 1e-12);
}

#[test]
fn wheel_from_attribute_and_errors() {
    let mut s = vehicle(bw_math::QUAT_IDENTITY);
    let src = TravelSource::Attribute { name: "distance".into() };
    let out = run(&mut s, |s| wheel_from_travel(s, SK, 1, &src, 0.4, Channel::RotateX, [0.0, 1.0, 0.0]));
    assert!(out.notes.iter().any(|n| n.contains("created attribute")));
    assert_eq!(s.rig.attribute("distance").unwrap().value, 0.0);
    assert!((driver_ratio(&s) - 2.5).abs() < 1e-12);
    s.rig.attributes[0].value = 0.8;
    let (p, _) = solved(&s, pose_of(&s));
    assert!((roll_of(&s, &p, Channel::RotateX) - 2.0).abs() < 1e-12);

    // An existing attribute is reused, not recreated.
    let again = wheel_from_travel(&s, SK, 1, &src, 0.4, Channel::RotateX, [0.0, 1.0, 0.0]).unwrap();
    assert!(again.notes.is_empty());

    let b = TravelSource::Bone { bone: 0, channel: Channel::TranslateZ };
    let up = [0.0, 1.0, 0.0];
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &b, 0.0, Channel::RotateX, up)), "TOOL_ARG_INVALID");
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &b, f64::NAN, Channel::RotateX, up)), "TOOL_ARG_INVALID");
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &b, 0.5, Channel::TranslateX, up)), "TOOL_ARG_INVALID");
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &b, 0.5, Channel::RotateX, [0.0; 3])), "TOOL_ARG_INVALID");
    let not_translate = TravelSource::Bone { bone: 0, channel: Channel::RotateX };
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &not_translate, 0.5, Channel::RotateX, up)), "TOOL_ARG_INVALID");
    let own = TravelSource::Bone { bone: 1, channel: Channel::TranslateZ };
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &own, 0.5, Channel::RotateX, up)), "TOOL_ARG_INVALID");
    // Travel along the axle cannot roll the wheel.
    let along = TravelSource::Bone { bone: 0, channel: Channel::TranslateX };
    assert_eq!(code(wheel_from_travel(&s, SK, 1, &along, 0.5, Channel::RotateX, up)), "WHEEL_AXES_INCOMPATIBLE");
    assert_eq!(code(wheel_from_travel(&s, SK, 9, &b, 0.5, Channel::RotateX, up)), "BONE_MISSING");
    assert_eq!(code(wheel_from_travel(&s, 99, 1, &b, 0.5, Channel::RotateX, up)), "SKELETON_MISSING");
}

fn gear_scene(second_rot: Quat) -> IrScene {
    scene_of(vec![bone(0, -1, "g1", at([0.0; 3]), 0.2), bone(1, -1, "g2", at_rot([0.5, 0.0, 0.0], second_rot), 0.2)])
}

#[test]
fn meshing_gears_counter_rotate_with_the_tooth_ratio() {
    let mut s = gear_scene(bw_math::QUAT_IDENTITY);
    run(&mut s, |s| gear(s, SK, 0, 1, 20, 40, Channel::RotateX));
    assert!((driver_ratio(&s) + 0.5).abs() < 1e-12);
    for a in [0.8, -1.2, 0.0] {
        let mut p = pose_of(&s);
        p.skeletons[0].locals[0].r = quat_from_axis_angle([1.0, 0.0, 0.0], a);
        let (p, _) = solved(&s, p);
        assert!((read_channel(&p.skeletons[0].locals[1], &rest_of(&s, "g2"), Channel::RotateX) + a * 0.5).abs() < 1e-12);
    }
    // Speed-up gear and a step-up train: 40 → 10 teeth gives ×−4.
    let mut t = gear_scene(bw_math::QUAT_IDENTITY);
    run(&mut t, |t| gear(t, SK, 0, 1, 40, 10, Channel::RotateX));
    assert!((driver_ratio(&t) + 4.0).abs() < 1e-12);
}

#[test]
fn belt_keeps_the_direction_and_flipped_shafts_are_corrected() {
    let mut s = gear_scene(bw_math::QUAT_IDENTITY);
    run(&mut s, |s| belt(s, SK, 0, 1, 12, 36, Channel::RotateX));
    assert!((driver_ratio(&s) - 1.0 / 3.0).abs() < 1e-12);

    // Driven shaft's local X points along world −X: counter-rotation in the
    // world is the same local-angle sign (ratio > 0).
    let mut s = gear_scene(quat_from_axis_angle([0.0, 1.0, 0.0], PI));
    run(&mut s, |s| gear(s, SK, 0, 1, 20, 20, Channel::RotateX));
    assert!((driver_ratio(&s) - 1.0).abs() < 1e-12);
    // Verify physically: the world angular velocity vectors are opposite.
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].r = quat_from_axis_angle([1.0, 0.0, 0.0], 0.3);
    let (_, w) = solved(&s, p);
    let x1 = quat_rotate(Trs::from_mat4(&w[0]).0.r, [0.0, 1.0, 0.0]);
    let x2 = quat_rotate(Trs::from_mat4(&w[1]).0.r, [0.0, 1.0, 0.0]);
    // Bone +Y axes spin about world X in opposite senses: their z components oppose.
    assert!(x1[2] * x2[2] < 0.0, "{x1:?} {x2:?}");
}

#[test]
fn gear_trains_chain() {
    let mut s = scene_of(vec![bone(0, -1, "a", at([0.0; 3]), 0.2), bone(1, -1, "b", at([0.4, 0.0, 0.0]), 0.2), bone(2, -1, "c", at([0.8, 0.0, 0.0]), 0.2)]);
    run(&mut s, |s| gear(s, SK, 0, 1, 10, 20, Channel::RotateX));
    run(&mut s, |s| gear(s, SK, 1, 2, 20, 40, Channel::RotateX));
    assert_eq!(s.rig.constraints.len(), 2);
    assert_ne!(s.rig.constraints[0].name, s.rig.constraints[1].name);
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].r = quat_from_axis_angle([1.0, 0.0, 0.0], 1.0);
    let (p, _) = solved(&s, p);
    // (−1/2) · (−1/2) = +1/4
    assert!((read_channel(&p.skeletons[0].locals[2], &rest_of(&s, "c"), Channel::RotateX) - 0.25).abs() < 1e-12);
}

#[test]
fn gear_errors() {
    let s = gear_scene(bw_math::QUAT_IDENTITY);
    assert_eq!(code(gear(&s, SK, 0, 1, 0, 10, Channel::RotateX)), "TOOL_ARG_INVALID");
    assert_eq!(code(gear(&s, SK, 0, 1, 10, 0, Channel::RotateX)), "TOOL_ARG_INVALID");
    assert_eq!(code(gear(&s, SK, 0, 0, 10, 10, Channel::RotateX)), "TOOL_ARG_INVALID");
    assert_eq!(code(gear(&s, SK, 0, 1, 10, 10, Channel::TranslateX)), "TOOL_ARG_INVALID");
    assert_eq!(code(gear(&s, SK, 0, 7, 10, 10, Channel::RotateX)), "BONE_MISSING");
    let skew = gear_scene(quat_from_axis_angle([0.0, 0.0, 1.0], PI / 2.0));
    assert_eq!(code(gear(&skew, SK, 0, 1, 10, 10, Channel::RotateX)), "GEAR_AXES_NOT_PARALLEL");
}

/// Chassis A and upper body B (both roots); cylinder C under A, rod R under B.
fn piston_scene(c_rot: Quat) -> IrScene {
    scene_of(vec![
        bone(0, -1, "chassis", Trs::IDENTITY, 1.0),
        bone(1, -1, "upper", at([0.0, 2.0, 0.0]), 1.0),
        bone(2, 0, "cylinder", at_rot([0.5, 0.2, 0.0], c_rot), 0.8),
        bone(3, 1, "rod", at_rot([0.5, -0.5, 0.0], quat_from_axis_angle([0.0, 0.0, 1.0], PI)), 0.8),
    ])
}

fn axis_of(w: &Mat4) -> Vec3 {
    normalize([w[4], w[5], w[6]]).unwrap()
}

fn assert_collinear(s: &IrScene, w: &[Mat4], label: &str) {
    let (c, r) = (idx(s, "cylinder"), idx(s, "rod"));
    let span = normalize(sub(head_of(&w[r]), head_of(&w[c]))).unwrap();
    let (ac, ar) = (axis_of(&w[c]), axis_of(&w[r]));
    assert!(near(ac, span, 1e-9), "{label}: cylinder axis {ac:?} vs {span:?}");
    assert!(near(ar, scale(span, -1.0), 1e-9), "{label}: rod axis {ar:?} vs {span:?}");
}

#[test]
fn piston_stays_aimed_as_parents_move() {
    let mut s = piston_scene(bw_math::QUAT_IDENTITY);
    let out = run(&mut s, |s| piston(s, SK, 2, 3));
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    assert_eq!(s.rig.constraints.len(), 2);
    assert_eq!(sk(&s).bones[2].role, BoneRole::Piston);
    assert_eq!(sk(&s).bones[3].role, BoneRole::Piston);

    // At rest nothing moves.
    let rest_w = sk(&s).world_rest_matrices();
    let (_, w) = solved(&s, pose_of(&s));
    for (a, b) in rest_w.iter().zip(&w) {
        assert!(bw_math::mat4_max_abs_diff(a, b) < 1e-9, "no jump at rest");
    }
    assert_collinear(&s, &w, "rest");

    let poses: [(f64, Vec3, f64, Vec3); 5] = [
        (0.3, [0.0; 3], 0.0, [0.0, 0.0, 0.0]),
        (-0.4, [0.1, 0.0, 0.0], 0.5, [0.3, 0.2, 0.0]),
        (0.0, [0.0; 3], -0.6, [-0.2, -0.4, 0.3]),
        (1.1, [0.0, 0.0, 0.5], 0.7, [0.0, 0.5, -0.2]),
        (-0.8, [0.2, -0.1, 0.0], -1.0, [0.4, 0.3, 0.2]),
    ];
    for (k, (ra, ta, rb, tb)) in poses.into_iter().enumerate() {
        let mut p = pose_of(&s);
        let l = &mut p.skeletons[0].locals;
        l[0].r = quat_from_axis_angle([0.0, 0.0, 1.0], ra);
        l[0].t = add(l[0].t, ta);
        l[1].r = quat_from_axis_angle([1.0, 0.0, 0.3], rb);
        l[1].t = add(l[1].t, tb);
        let (_, w) = solved(&s, p);
        assert_collinear(&s, &w, &format!("pose {k}"));
    }
}

#[test]
fn piston_handles_vertical_and_tilted_setups() {
    // Vertical piston along world +Y (up is parallel to the aim).
    let mut s = piston_scene(bw_math::QUAT_IDENTITY);
    run(&mut s, |s| piston(s, SK, 2, 3));
    let mut p = pose_of(&s);
    p.skeletons[0].locals[1].t = [0.4, 2.0, 0.1];
    let (_, w) = solved(&s, p);
    assert_collinear(&s, &w, "vertical");

    // A cylinder bone that does not point at the rod at rest is re-aimed and reported.
    let mut s = piston_scene(quat_from_axis_angle([0.0, 0.0, 1.0], 0.5));
    let out = run(&mut s, |s| piston(s, SK, 2, 3));
    assert!(out.notes.iter().any(|n| n.contains("cylinder")), "{:?}", out.notes);
    let (_, w) = solved(&s, pose_of(&s));
    assert_collinear(&s, &w, "re-aimed");

    // Horizontal piston with a rolled cylinder.
    let mut s = scene_of(vec![
        bone(0, -1, "chassis", Trs::IDENTITY, 1.0),
        bone(1, -1, "upper", at([2.0, 0.0, 0.0]), 1.0),
        bone(2, 0, "cylinder", at_rot([0.2, 0.3, 0.0], quat_from_axis_angle([0.0, 0.0, 1.0], -PI / 2.0)), 0.8),
        bone(3, 1, "rod", at_rot([-0.3, 0.3, 0.0], quat_from_axis_angle([0.0, 0.0, 1.0], PI / 2.0)), 0.8),
    ]);
    run(&mut s, |s| piston(s, SK, 2, 3));
    let mut p = pose_of(&s);
    p.skeletons[0].locals[1].t = [1.5, 0.4, 0.2];
    p.skeletons[0].locals[0].r = quat_from_axis_angle([0.0, 1.0, 0.0], 0.4);
    let (_, w) = solved(&s, p);
    assert_collinear(&s, &w, "horizontal");
}

#[test]
fn piston_errors() {
    let s = piston_scene(bw_math::QUAT_IDENTITY);
    assert_eq!(code(piston(&s, SK, 2, 2)), "TOOL_ARG_INVALID");
    assert_eq!(code(piston(&s, SK, 2, 9)), "BONE_MISSING");
    let same = scene_of(vec![bone(0, -1, "cylinder", Trs::IDENTITY, 1.0), bone(1, -1, "rod", Trs::IDENTITY, 1.0)]);
    assert_eq!(code(piston(&same, SK, 0, 1)), "PISTON_ANCHORS_COINCIDE");
}

fn slider_scene() -> IrScene {
    scene_of(vec![bone(0, -1, "chassis", Trs::IDENTITY, 1.0), bone(1, 0, "strut", at([0.3, 0.5, 0.0]), 0.4)])
}

#[test]
fn suspension_clamps_travel_and_locks_other_motion() {
    let mut s = slider_scene();
    run(&mut s, |s| suspension(s, SK, 1, [0.0, 1.0, 0.0], Range { min: -0.1, max: 0.05 }, None));
    for (push, want) in [(0.3, 0.05), (-0.2, -0.1), (0.02, 0.02)] {
        let mut p = pose_of(&s);
        p.skeletons[0].locals[1].t = [0.3 + 0.2, 0.5 + push, 0.1];
        p.skeletons[0].locals[1].r = quat_from_axis_angle([1.0, 0.0, 0.0], 0.4);
        let (p, _) = solved(&s, p);
        let l = &p.skeletons[0].locals[1];
        assert!(near(l.t, [0.3, 0.5 + want, 0.0], 1e-12), "{:?}", l.t);
        assert!(bw_math::quat_angle(bw_math::quat_mul(bw_math::quat_conj(l.r), rest_of(&s, "strut").r)) < 1e-12, "rotation locked");
    }
}

#[test]
fn suspension_driven_by_an_attribute() {
    let mut s = slider_scene();
    let travel = Range { min: -0.1, max: 0.05 };
    let out = run(&mut s, |s| suspension(s, SK, 1, [0.0, 1.0, 0.0], travel, Some("compression")));
    assert!(out.notes.iter().any(|n| n.contains("created attribute")));
    let a = s.rig.attribute("compression").unwrap();
    assert_eq!((a.value, a.range), (0.0, Some(travel)));
    assert_eq!(s.rig.constraints.len(), 2, "one driver and the slider");
    for (v, want) in [(0.03, 0.03), (0.5, 0.05), (-0.5, -0.1)] {
        s.rig.attributes[0].value = v;
        let (p, _) = solved(&s, pose_of(&s));
        assert!(near(p.skeletons[0].locals[1].t, [0.3, 0.5 + want, 0.0], 1e-12), "v = {v}: {:?}", p.skeletons[0].locals[1].t);
    }
    // A second tool call reuses the attribute and says so when its range differs.
    let again = suspension(&s, SK, 1, [0.0, 1.0, 0.0], Range { min: 0.0, max: 1.0 }, Some("compression")).unwrap();
    assert!(again.notes.iter().any(|n| n.contains("already exists")), "{:?}", again.notes);
}

#[test]
fn suspension_on_a_diagonal_and_negative_axis() {
    let mut s = slider_scene();
    let travel = Range { min: 0.0, max: 0.2 };
    run(&mut s, |s| suspension(s, SK, 1, [0.0, -1.0, 1.0], travel, Some("d")));
    s.rig.attributes[0].value = 0.1;
    let (p, _) = solved(&s, pose_of(&s));
    let h = std::f64::consts::FRAC_1_SQRT_2;
    assert!(near(p.skeletons[0].locals[1].t, [0.3, 0.5 - 0.1 * h, 0.1 * h], 1e-12), "{:?}", p.skeletons[0].locals[1].t);
    s.rig.attributes[0].value = 5.0;
    let (p, _) = solved(&s, pose_of(&s));
    assert!(near(p.skeletons[0].locals[1].t, [0.3, 0.5 - 0.2 * h, 0.2 * h], 1e-12));
}

#[test]
fn suspension_errors_and_rest_outside_range_note() {
    let s = slider_scene();
    let r = Range { min: 0.0, max: 0.1 };
    assert_eq!(code(suspension(&s, SK, 1, [0.0; 3], r, None)), "TOOL_ARG_INVALID");
    assert_eq!(code(suspension(&s, SK, 1, [0.0, 1.0, 0.0], Range { min: 0.2, max: 0.1 }, None)), "TOOL_ARG_INVALID");
    assert_eq!(code(suspension(&s, SK, 1, [0.0, 1.0, 0.0], Range { min: 0.0, max: f64::INFINITY }, None)), "TOOL_ARG_INVALID");
    assert_eq!(code(suspension(&s, SK, 5, [0.0, 1.0, 0.0], r, None)), "BONE_MISSING");
    let out = suspension(&s, SK, 1, [0.0, 1.0, 0.0], Range { min: 0.05, max: 0.1 }, None).unwrap();
    assert!(out.notes.iter().any(|n| n.contains("outside")));
}

#[test]
fn hinge_limits_and_locks_other_axes() {
    let mut s = scene_of(vec![bone(0, -1, "door", at([1.0, 0.0, 0.0]), 1.0)]);
    run(&mut s, |s| hinge(s, SK, 0, [1.0, 0.0, 0.0], Some(Range { min: -0.5, max: 1.0 })));
    let b = &sk(&s).bones[0];
    assert_eq!(b.role, BoneRole::Hinge);
    assert_eq!(b.limits, Some(JointLimits { lower: -0.5, upper: 1.0 }));
    for (ang, want) in [(2.0, 1.0), (-1.0, -0.5), (0.4, 0.4)] {
        let mut p = pose_of(&s);
        p.skeletons[0].locals[0].r = bw_math::quat_mul(quat_from_axis_angle([0.0, 1.0, 0.0], 0.3), quat_from_axis_angle([1.0, 0.0, 0.0], ang));
        p.skeletons[0].locals[0].t = [1.5, 0.2, 0.0];
        let (p, _) = solved(&s, p);
        let l = &p.skeletons[0].locals[0];
        assert!((read_channel(l, &b.rest_local, Channel::RotateX) - want).abs() < 1e-9, "ang {ang}");
        assert!(read_channel(l, &b.rest_local, Channel::RotateY).abs() < 1e-9 && read_channel(l, &b.rest_local, Channel::RotateZ).abs() < 1e-9);
        assert_eq!(l.t, [1.0, 0.0, 0.0], "hinge keeps the pivot");
    }
}

#[test]
fn hinge_without_limits_and_errors() {
    let mut s = scene_of(vec![bone(0, -1, "wheel", Trs::IDENTITY, 1.0)]);
    run(&mut s, |s| hinge(s, SK, 0, [0.0, 2.0, 0.0], None));
    assert_eq!(sk(&s).bones[0].limits, None);
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].r = quat_from_axis_angle([0.0, 1.0, 0.0], 1.2);
    let (p, _) = solved(&s, p);
    assert!((read_channel(&p.skeletons[0].locals[0], &sk(&s).bones[0].rest_local, Channel::RotateY) - 1.2).abs() < 1e-9, "unlimited");
    assert_eq!(code(hinge(&s, SK, 0, [0.0; 3], None)), "TOOL_ARG_INVALID");
    assert_eq!(code(hinge(&s, SK, 0, [1.0, 0.0, 0.0], Some(Range { min: 1.0, max: 0.0 }))), "TOOL_ARG_INVALID");
    assert_eq!(code(hinge(&s, SK, 4, [1.0, 0.0, 0.0], None)), "BONE_MISSING");
    // A bone the user already gave a role keeps it.
    let mut t = scene_of(vec![bone(0, -1, "w", Trs::IDENTITY, 1.0)]);
    t.skeletons[0].bones[0].role = BoneRole::Limb;
    run(&mut t, |t| hinge(t, SK, 0, [1.0, 0.0, 0.0], None));
    assert_eq!(sk(&t).bones[0].role, BoneRole::Limb);
}

/// Body, wheel (with a hub child) and a driver on the wheel.
fn axle_scene() -> IrScene {
    let mut s = scene_of(vec![
        bone(0, -1, "body", Trs::IDENTITY, 1.0),
        bone(1, 0, "wheel", at([0.8, 0.5, 1.0]), 0.5),
        bone(2, 1, "hub", at([0.0, 0.1, 0.0]), 0.2),
    ]);
    let src = TravelSource::Bone { bone: 0, channel: Channel::TranslateZ };
    let out = wheel_from_travel(&s, SK, 1, &src, 0.5, Channel::RotateX, [0.0, 1.0, 0.0]).unwrap();
    out.cmd.apply(&mut s).unwrap();
    s
}

#[test]
fn repeat_along_counts_names_and_positions() {
    let mut s = axle_scene();
    let out = run(&mut s, |s| repeat_along(s, SK, 1, 4, [0.0, 0.0, -1.5]));
    assert_eq!(out.created.len(), 6, "3 copies of 2 bones");
    let names: Vec<&str> = sk(&s).bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["body", "wheel", "hub", "wheel_2", "hub_2", "wheel_3", "hub_3", "wheel_4", "hub_4"]);
    let w = sk(&s).world_rest_matrices();
    for k in 1..4 {
        let (wi, hi) = (idx(&s, &format!("wheel_{}", k + 1)), idx(&s, &format!("hub_{}", k + 1)));
        assert!(near(head_of(&w[wi]), [0.8, 0.5, 1.0 - 1.5 * k as f64], 1e-12), "{:?}", head_of(&w[wi]));
        assert!(near(head_of(&w[hi]), [0.8, 0.6, 1.0 - 1.5 * k as f64], 1e-12));
        let (cw, ch) = (&sk(&s).bones[wi], &sk(&s).bones[hi]);
        assert_eq!(cw.parent_index, 0, "copy attaches to the original's parent");
        assert_eq!(ch.parent_index, wi as i32, "children follow their copy");
        assert_eq!(cw.length, 0.5);
        assert_eq!(cw.extensions[REPEAT_KEY]["index"], k);
        assert!(ch.extensions.is_empty(), "only the copy root is tagged");
    }
    assert!(out.created.windows(2).all(|p| p[0] < p[1]));
    assert_eq!(out.created, sk(&s).bones.iter().skip(3).map(|b| b.id).collect::<Vec<_>>());
}

#[test]
fn repeat_along_copies_constraints_so_every_wheel_rolls() {
    let mut s = axle_scene();
    run(&mut s, |s| repeat_along(s, SK, 1, 3, [0.0, 0.0, -1.5]));
    assert_eq!(s.rig.constraints.len(), 3);
    let names: Vec<&str> = s.rig.constraints.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["wheel_roll", "wheel_roll_2", "wheel_roll_3"]);
    let mut p = pose_of(&s);
    p.skeletons[0].locals[0].t[2] = 0.25;
    let (p, _) = solved(&s, p);
    for name in ["wheel", "wheel_2", "wheel_3"] {
        let i = idx(&s, name);
        let got = read_channel(&p.skeletons[0].locals[i], &sk(&s).bones[i].rest_local, Channel::RotateX);
        assert!((got - 0.5).abs() < 1e-12, "{name}: {got}");
    }
}

#[test]
fn repeat_along_remaps_internal_targets_and_shifts_points() {
    let mut s = axle_scene();
    // The hub follows its wheel's roll (internal source) and aims at a world point.
    let hub_driver = IrConstraint {
        id: 10,
        name: "hub_spin".into(),
        owner: BoneKey { skeleton: SK, bone: 2 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::Driver { source: DriverSource::Bone { skeleton: SK, bone: 1, channel: Channel::RotateX }, channel: Channel::RotateY, ratio: 1.0, offset: 0.0, clamp: None },
        properties: BTreeMap::new(),
    };
    let point = IrConstraint {
        id: 11,
        name: "hub_aim".into(),
        owner: BoneKey { skeleton: SK, bone: 2 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::Aim { target: Target::Point { position: [0.0, 5.0, 1.0] }, aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None },
        properties: BTreeMap::new(),
    };
    s.rig.constraints.push(hub_driver);
    s.rig.constraints.push(point);
    run(&mut s, |s| repeat_along(s, SK, 1, 2, [0.0, 0.0, -2.0]));
    let hub2 = by_name(&s, "hub_2");
    let wheel2 = by_name(&s, "wheel_2");
    let drv = s.rig.constraints.iter().find(|c| c.name == "hub_spin_2").unwrap();
    assert_eq!(drv.owner.bone, hub2);
    assert!(matches!(&drv.kind, ConstraintKind::Driver { source: DriverSource::Bone { bone, .. }, .. } if *bone == wheel2));
    let aim = s.rig.constraints.iter().find(|c| c.name == "hub_aim_2").unwrap();
    assert!(matches!(&aim.kind, ConstraintKind::Aim { target: Target::Point { position }, .. } if *position == [0.0, 5.0, -1.0]));
    // The wheel's own driver still reads the body.
    let roll2 = s.rig.constraints.iter().find(|c| c.name == "wheel_roll_2").unwrap();
    assert!(matches!(&roll2.kind, ConstraintKind::Driver { source: DriverSource::Bone { bone: 0, .. }, .. }));
}

#[test]
fn repeat_along_on_a_skinned_skeleton_keeps_the_skin_valid() {
    let mut s = axle_scene();
    let ibm = sk(&s).world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    s.meshes.push(IrMesh {
        id: 1,
        name: "m".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        skin: Some(IrSkinBinding { skeleton: SK, influences_per_vertex: vec![vec![Influence { bone_index: 1, weight: 1.0 }]; 3], inverse_bind_matrices: ibm }),
        ..Default::default()
    });
    run(&mut s, |s| repeat_along(s, SK, 1, 3, [0.0, 0.0, -1.0]));
    let skin = s.meshes[0].skin.as_ref().unwrap();
    assert_eq!(skin.inverse_bind_matrices.len(), sk(&s).bones.len());
    let bw = sk(&s).world_bind_matrices();
    for (m, w) in skin.inverse_bind_matrices.iter().zip(&bw) {
        assert!(bw_math::mat4_max_abs_diff(&mat4_mul(m, w), &IDENTITY) < 1e-9);
    }
    let i = idx(&s, "wheel_3");
    assert!(near(head_of(&bw[i]), [0.8, 0.5, -1.0], 1e-12), "bind pose of copies follows the offset");
}

#[test]
fn repeat_along_under_a_moved_parent_uses_the_parent_frame() {
    // Parent rotated 90° about Y: a skeleton-space offset becomes a rotated local offset.
    let mut s = scene_of(vec![
        bone(0, -1, "axle", at_rot([1.0, 0.0, 0.0], quat_from_axis_angle([0.0, 1.0, 0.0], PI / 2.0)), 1.0),
        bone(1, 0, "wheel", at([0.0, 0.5, 0.0]), 0.5),
    ]);
    run(&mut s, |s| repeat_along(s, SK, 1, 3, [0.0, 0.0, 1.0]));
    let w = sk(&s).world_rest_matrices();
    for (name, want) in [("wheel", [1.0, 0.5, 0.0]), ("wheel_2", [1.0, 0.5, 1.0]), ("wheel_3", [1.0, 0.5, 2.0])] {
        assert!(near(head_of(&w[idx(&s, name)]), want, 1e-12), "{name}");
    }
}

#[test]
fn repeat_along_errors_and_determinism() {
    let s = axle_scene();
    assert_eq!(code(repeat_along(&s, SK, 1, 1, [0.0, 0.0, 1.0])), "TOOL_ARG_INVALID");
    assert_eq!(code(repeat_along(&s, SK, 1, 5000, [0.0, 0.0, 1.0])), "TOOL_ARG_INVALID");
    assert_eq!(code(repeat_along(&s, SK, 1, 3, [0.0; 3])), "TOOL_ARG_INVALID");
    assert_eq!(code(repeat_along(&s, SK, 1, 3, [f64::NAN, 0.0, 0.0])), "TOOL_ARG_INVALID");
    assert_eq!(code(repeat_along(&s, SK, 9, 3, [0.0, 0.0, 1.0])), "BONE_MISSING");
    let a = repeat_along(&s, SK, 1, 3, [0.0, 0.0, 1.0]).unwrap();
    let b = repeat_along(&s, SK, 1, 3, [0.0, 0.0, 1.0]).unwrap();
    assert_eq!(a, b);
    assert_eq!(s, axle_scene(), "the caller's scene is untouched");
}
