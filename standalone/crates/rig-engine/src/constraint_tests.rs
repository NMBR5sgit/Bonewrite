//! Constraint solver tests (ADR-0018).

use crate::{Problem, ScenePose, apply_constraints, path_point, read_channel, write_channel};
use bw_ir::*;
use bw_math::{Trs, Vec3, dot, length, mat4_transform_point, quat_angle, quat_conj, quat_from_axis_angle, quat_mul, quat_rotate, sub};

const EPS: f64 = 1e-6;

fn at(t: [f64; 3]) -> Trs {
    Trs { t, ..Trs::IDENTITY }
}

/// Bones along +Y: `lens[i]` long, each child at its parent's tail.
fn chain(lens: &[f64]) -> IrScene {
    let mut sk = IrSkeleton { id: 7, name: "k".into(), bones: vec![], root_count: 0 };
    for (i, &l) in lens.iter().enumerate() {
        let t = if i == 0 { [0.0; 3] } else { [0.0, lens[i - 1], 0.0] };
        sk.bones.push(IrBone::new(i as u32, i as i32 - 1, format!("b{i}"), at(t), l));
    }
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..Default::default() }
}

fn key(bone: u32) -> BoneKey {
    BoneKey { skeleton: 7, bone }
}

fn add(s: &mut IrScene, owner: u32, kind: ConstraintKind) -> u32 {
    let id = s.rig.next_constraint_id();
    s.rig.constraints.push(IrConstraint { id, name: kind.type_name().into(), owner: key(owner), enabled: true, influence: 1.0, kind, properties: Default::default() });
    id
}

fn point(p: [f64; 3]) -> Target {
    Target::Point { position: p }
}

fn solve(s: &IrScene) -> (ScenePose, crate::ConstraintStats) {
    let mut pose = ScenePose::rest(s);
    let st = apply_constraints(s, &mut pose);
    (pose, st)
}

fn worlds(s: &IrScene, p: &ScenePose) -> Vec<bw_math::Mat4> {
    p.skeletons[0].world(&s.skeletons[0])
}
fn head(s: &IrScene, p: &ScenePose, b: usize) -> Vec3 {
    let w = worlds(s, p)[b];
    [w[12], w[13], w[14]]
}
fn tail(s: &IrScene, p: &ScenePose, b: usize) -> Vec3 {
    mat4_transform_point(&worlds(s, p)[b], [0.0, s.skeletons[0].bones[b].length, 0.0])
}
fn near(a: Vec3, b: Vec3, eps: f64) -> bool {
    length(sub(a, b)) <= eps
}

#[test]
fn two_bone_ik_reaches_and_bends_towards_the_pole() {
    for pole_z in [1.0, -1.0] {
        let mut s = chain(&[1.0, 1.0, 1.0]);
        let id = add(&mut s, 2, ConstraintKind::TwoBoneIk { target: point([0.0, 2.5, 0.0]), pole: Some(point([0.0, 1.5, pole_z])) });
        let (p, st) = solve(&s);
        assert_eq!((st.applied, st.unreached.len(), st.problems.len()), (1, 0, 0), "{st:?} {id}");
        assert!(near(tail(&s, &p, 2), [0.0, 2.5, 0.0], EPS), "{:?}", tail(&s, &p, 2));
        assert!(head(&s, &p, 2)[2] * pole_z > 0.1, "elbow towards the pole: {:?}", head(&s, &p, 2));
        assert!((length(sub(head(&s, &p, 2), head(&s, &p, 1))) - 1.0).abs() < EPS, "bone lengths kept");
        assert!(near(head(&s, &p, 1), [0.0, 1.0, 0.0], EPS), "chain root stays");
    }
}

#[test]
fn two_bone_ik_straightens_at_an_unreachable_target() {
    let mut s = chain(&[1.0, 1.0, 1.0]);
    let id = add(&mut s, 2, ConstraintKind::TwoBoneIk { target: point([3.0, 1.0, 0.0]), pole: None });
    let (p, st) = solve(&s);
    assert_eq!(st.unreached, [id]);
    let t = tail(&s, &p, 2);
    // Root at (0, 1, 0), reach 2: fully extended towards the target.
    assert!(near(t, [2.0, 1.0, 0.0], 1e-6), "points straight at it: {t:?}");
}

#[test]
fn stretch_to_length_extends_unreachable_ik_chains() {
    let mut s = chain(&[1.0, 1.0]);
    let id = add(&mut s, 1, ConstraintKind::TwoBoneIk { target: point([3.0, 0.0, 0.0]), pole: None });
    // No stretch entry: the target clamps at the chain's reach.
    let (p, st) = solve(&s);
    assert_eq!(st.unreached, [id]);
    assert!(near(tail(&s, &p, 1), [2.0, 0.0, 0.0], 1e-6), "{:?}", tail(&s, &p, 1));
    // Stretch on: the chain extends (both bones) and reaches the target.
    s.rig.stretch.push(IrStretch { upper: key(0), lower: key(1), max: 2.0, squash: false });
    let (p, st) = solve(&s);
    assert!(st.unreached.is_empty() && st.problems.is_empty(), "{st:?}");
    assert!(near(tail(&s, &p, 1), [3.0, 0.0, 0.0], 1e-6), "{:?}", tail(&s, &p, 1));
    // Clamped at max: total reach 2.4, still short of 3.
    s.rig.stretch[0].max = 1.2;
    let (p, st) = solve(&s);
    assert_eq!(st.unreached, [id]);
    assert!(near(tail(&s, &p, 1), [2.4, 0.0, 0.0], 1e-6), "{:?}", tail(&s, &p, 1));
    // Squash thins the stretched bone.
    s.rig.stretch[0].max = 2.0;
    s.rig.stretch[0].squash = true;
    let mut pose = ScenePose::rest(&s);
    apply_constraints(&s, &mut pose);
    let l0 = pose.skeletons[0].locals[0];
    let l1 = pose.skeletons[0].locals[1];
    assert!(l0.s == [1.0; 3], "the root bone is untouched: {l0:?}");
    assert!(l1.s[0] < 1.0 && l1.s[2] < 1.0 && l1.s[1] > 1.0, "the tip bone thinned: {l1:?}");
}

#[test]
fn fabrik_and_ccd_reach_and_keep_lengths() {
    for ccd in [false, true] {
        let mut s = chain(&[0.5, 0.5, 0.5, 0.5]);
        let target = point([1.0, 1.0, 0.3]);
        let kind = if ccd {
            ConstraintKind::Ccd { target, chain_len: 4, iterations: 64, tolerance: 1e-5 }
        } else {
            ConstraintKind::Fabrik { target, chain_len: 4, iterations: 64, tolerance: 1e-5 }
        };
        add(&mut s, 3, kind);
        let (p, st) = solve(&s);
        assert!(st.problems.is_empty() && st.unreached.is_empty(), "ccd={ccd} {st:?}");
        assert!(near(tail(&s, &p, 3), [1.0, 1.0, 0.3], 1e-4), "ccd={ccd} {:?}", tail(&s, &p, 3));
        for b in 1..4 {
            assert!((length(sub(head(&s, &p, b), head(&s, &p, b - 1))) - 0.5).abs() < 1e-9, "ccd={ccd} length {b}");
        }
        assert!(near(head(&s, &p, 0), [0.0; 3], 1e-12), "root fixed");
    }
    // Out of reach: straight line towards the target, reported.
    let mut s = chain(&[0.5, 0.5]);
    let id = add(&mut s, 1, ConstraintKind::Fabrik { target: point([0.0, 0.0, 5.0]), chain_len: 2, iterations: 8, tolerance: 1e-4 });
    let (p, st) = solve(&s);
    assert_eq!(st.unreached, [id]);
    assert!(near(tail(&s, &p, 1), [0.0, 0.0, 1.0], 1e-9), "{:?}", tail(&s, &p, 1));
}

#[test]
fn aim_points_the_axis_and_respects_skeleton_placement() {
    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::Aim { target: point([2.0, 0.0, 0.0]), aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None });
    let (p, _) = solve(&s);
    assert!(near(tail(&s, &p, 0), [1.0, 0.0, 0.0], EPS), "{:?}", tail(&s, &p, 0));
    // Up axis (+Z) stays as close to world +Y as possible while aiming +X.
    let w = worlds(&s, &p)[0];
    let z = sub(mat4_transform_point(&w, [0.0, 0.0, 1.0]), mat4_transform_point(&w, [0.0; 3]));
    assert!(near(z, [0.0, 1.0, 0.0], EPS), "up: {z:?}");

    // The skeleton sits under a node at x = 10: world targets are converted.
    let mut s = chain(&[1.0]);
    s.nodes.push(IrNode { id: 1, name: "rig".into(), parent: None, local: at([10.0, 0.0, 0.0]), mesh: None, skeleton: Some(7), tags: vec![], visible: true });
    add(&mut s, 0, ConstraintKind::Aim { target: point([10.0, 0.0, -3.0]), aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None });
    let (p, _) = solve(&s);
    assert!(near(tail(&s, &p, 0), [0.0, 0.0, -1.0], EPS), "skeleton space: {:?}", tail(&s, &p, 0));
}

#[test]
fn eye_look_at_aims_and_clamps_to_the_socket_cone() {
    // Straight ahead (the rest +Z direction): the eye points at it.
    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::EyeLookAt { target: point([0.0, 0.0, 5.0]), cone: 0.5 });
    let (p, st) = solve(&s);
    assert_eq!(st.applied, 1, "{st:?}");
    let w = worlds(&s, &p)[0];
    let z = sub(mat4_transform_point(&w, [0.0, 0.0, 1.0]), head(&s, &p, 0));
    assert!(near(z, [0.0, 0.0, 1.0], EPS), "{z:?}");

    // Inside the cone (0.3 rad off-axis): aimed exactly.
    let a = 0.3f64;
    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::EyeLookAt { target: point([a.sin() * 5.0, 0.0, a.cos() * 5.0]), cone: 0.5 });
    let (p, st) = solve(&s);
    assert_eq!(st.applied, 1, "{st:?}");
    let w = worlds(&s, &p)[0];
    let z = sub(mat4_transform_point(&w, [0.0, 0.0, 1.0]), head(&s, &p, 0));
    assert!(near(z, [a.sin(), 0.0, a.cos()], 1e-6), "{z:?}");

    // 90° to the side: clamped to the 0.5 rad cone, up kept.
    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::EyeLookAt { target: point([5.0, 0.0, 0.0]), cone: 0.5 });
    let (p, st) = solve(&s);
    assert_eq!(st.applied, 1, "{st:?}");
    let w = worlds(&s, &p)[0];
    let z = sub(mat4_transform_point(&w, [0.0, 0.0, 1.0]), head(&s, &p, 0));
    let ang = dot(z, [0.0, 0.0, 1.0]).clamp(-1.0, 1.0).acos();
    assert!((ang - 0.5).abs() < 1e-6, "cone clamped: {ang} {z:?}");
    assert!(z[1].abs() < EPS, "up kept: {z:?}");
}

#[test]
fn copy_limit_distance_path() {
    // Two roots: copy bone 1's location onto bone 0.
    let mut s = chain(&[1.0]);
    s.skeletons[0].bones.push(IrBone::new(1, -1, "other", Trs { t: [3.0, 0.0, 0.0], r: quat_from_axis_angle([0.0, 0.0, 1.0], 0.5), s: [1.0; 3] }, 1.0));
    s.skeletons[0].recount_roots();
    add(&mut s, 0, ConstraintKind::CopyTransform { source: Target::bone(key(1)), location: true, rotation: false, scale: false });
    let (p, _) = solve(&s);
    assert!(near(head(&s, &p, 0), [3.0, 0.0, 0.0], EPS));
    assert_eq!(p.skeletons[0].locals[0].r, Trs::IDENTITY.r, "rotation not copied");

    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::LimitRotation { axes: [Some(Range { min: -0.5, max: 0.5 }), None, None] });
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].r = quat_from_axis_angle([1.0, 0.0, 0.0], 1.0);
    apply_constraints(&s, &mut pose);
    assert!((read_channel(&pose.skeletons[0].locals[0], &s.skeletons[0].bones[0].rest_local, Channel::RotateX) - 0.5).abs() < 1e-9);

    let mut s = chain(&[1.0]);
    s.skeletons[0].bones[0].rest_local = at([0.0, 3.0, 0.0]);
    add(&mut s, 0, ConstraintKind::Distance { target: point([0.0; 3]), range: Range { min: 0.0, max: 1.0 } });
    let (p, _) = solve(&s);
    assert!(near(head(&s, &p, 0), [0.0, 1.0, 0.0], EPS));

    let mut s = chain(&[1.0]);
    add(&mut s, 0, ConstraintKind::Path { points: vec![[0.0; 3], [2.0, 0.0, 0.0], [2.0, 0.0, 2.0]], closed: false, offset: 0.25, follow: true });
    let (p, _) = solve(&s);
    assert!(near(head(&s, &p, 0), [1.0, 0.0, 0.0], EPS), "{:?}", head(&s, &p, 0));
    assert!(near(tail(&s, &p, 0), [2.0, 0.0, 0.0], EPS), "follows the tangent");
    assert_eq!(path_point(&[[0.0; 3], [1.0, 0.0, 0.0]], true, 1.25).unwrap().0, [0.5, 0.0, 0.0], "closed wraps (2 m loop)");
    assert!(path_point(&[[0.0; 3]], false, 0.0).is_none());
    assert!(path_point(&[[0.0; 3], [0.0; 3]], false, 0.5).is_none(), "zero length");
}

#[test]
fn mechanical_joints() {
    let x = [1.0, 0.0, 0.0];
    let rest = at([0.0, 1.0, 0.0]);
    let posed = Trs { t: [0.3, 1.8, 0.0], r: quat_mul(quat_from_axis_angle([0.0, 0.0, 1.0], 0.4), quat_from_axis_angle(x, 0.3)), s: [1.0; 3] };
    let run = |kind: ConstraintKind| {
        let mut s = chain(&[1.0, 1.0]);
        add(&mut s, 1, kind);
        let mut pose = ScenePose::rest(&s);
        pose.skeletons[0].locals[1] = posed;
        let st = apply_constraints(&s, &mut pose);
        assert!(st.problems.is_empty(), "{st:?}");
        pose.skeletons[0].locals[1]
    };
    // Hinge about X keeps only the X twist (and the rest position).
    let h = run(ConstraintKind::Hinge { axis: x, limits: None, spring: None, damping: None });
    assert_eq!(h.t, rest.t);
    let ex = read_channel(&h, &rest, Channel::RotateX);
    assert!(ex > 0.0 && (read_channel(&h, &rest, Channel::RotateZ)).abs() < 1e-9 && (read_channel(&h, &rest, Channel::RotateY)).abs() < 1e-9);
    let h = run(ConstraintKind::Hinge { axis: x, limits: Some(Range { min: 0.0, max: 0.1 }), spring: None, damping: None });
    assert!((read_channel(&h, &rest, Channel::RotateX) - 0.1).abs() < 1e-9);
    // Ball: swing clamped to the cone.
    let b = run(ConstraintKind::Ball { swing_limit: Some(0.2), twist: None, spring: None, damping: None });
    let (swing, _) = bw_math::quat_swing_twist(quat_mul(quat_conj(rest.r), b.r), [0.0, 1.0, 0.0]);
    assert!((quat_angle(swing) - 0.2).abs() < 1e-9, "swing clamped to the cone (twist is free)");
    // Slider along Y within [0, 0.5].
    let sl = run(ConstraintKind::Slider { axis: [0.0, 1.0, 0.0], limits: Some(Range { min: 0.0, max: 0.5 }), spring: None, damping: None });
    assert_eq!((sl.t, sl.r), ([0.0, 1.5, 0.0], rest.r));
    assert_eq!(run(ConstraintKind::Fixed), rest);
}

#[test]
fn drivers_turn_wheels_and_read_attributes() {
    // Bone 0 = body (root), bone 1 = wheel of radius 0.5: rot X = −z / r.
    let mut s = chain(&[1.0, 1.0]);
    add(&mut s, 1, ConstraintKind::Driver { source: DriverSource::Bone { skeleton: 7, bone: 0, channel: Channel::TranslateZ }, channel: Channel::RotateX, ratio: -2.0, offset: 0.0, clamp: None });
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].t[2] = 2.0;
    apply_constraints(&s, &mut pose);
    let w = pose.skeletons[0].locals[1].r;
    assert!(quat_angle(quat_mul(quat_conj(quat_from_axis_angle([1.0, 0.0, 0.0], -4.0)), w)) < 1e-9, "4 rad roll");

    let mut s = chain(&[1.0, 1.0]);
    s.rig.attributes.push(IrAttribute { name: "extend".into(), value: 0.75, default: 0.0, range: None });
    add(&mut s, 1, ConstraintKind::Driver { source: DriverSource::Attribute { name: "extend".into() }, channel: Channel::TranslateY, ratio: 2.0, offset: 0.1, clamp: Some(Range { min: 0.0, max: 1.0 }) });
    let (p, _) = solve(&s);
    assert!((p.skeletons[0].locals[1].t[1] - 2.0).abs() < 1e-12, "1.0 + clamp(1.6) = 2.0");

    // Channel helpers are inverse of each other.
    let rest = Trs { t: [1.0, 2.0, 3.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.3), s: [2.0; 3] };
    for ch in Channel::ALL {
        let mut l = rest;
        write_channel(&mut l, &rest, ch, 0.4);
        assert!((read_channel(&l, &rest, ch) - 0.4).abs() < 1e-9, "{ch:?}");
    }
}

#[test]
fn child_of_switches_spaces_without_jumping() {
    let mut s = chain(&[1.0]);
    let a = Trs { t: [5.0, 0.0, 0.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 1.0), s: [1.0; 3] };
    s.skeletons[0].bones.push(IrBone::new(1, -1, "hand_space", a, 1.0));
    s.skeletons[0].recount_roots();
    // Offset captured so the owner stays where it is at rest.
    let off = Trs::from_mat4(&bw_math::mat4_mul(&bw_math::mat4_inverse(&a.to_mat4()).unwrap(), &Trs::IDENTITY.to_mat4())).0;
    add(&mut s, 0, ConstraintKind::ChildOf { spaces: vec![point([0.0; 3]), Target::bone(key(1))], offsets: vec![Trs::IDENTITY, off], active: 1 });
    let (p, st) = solve(&s);
    assert!(st.problems.is_empty());
    assert!(near(head(&s, &p, 0), [0.0; 3], 1e-9), "no jump at rest");
    // Moving the space carries the owner.
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].t = [6.0, 0.0, 0.0];
    apply_constraints(&s, &mut pose);
    assert!(near(head(&s, &pose, 0), [1.0, 0.0, 0.0], 1e-9), "{:?}", head(&s, &pose, 0));
}

#[test]
fn influence_disable_problems_and_determinism() {
    let base = || {
        let mut s = chain(&[1.0]);
        add(&mut s, 0, ConstraintKind::Aim { target: point([1.0, 0.0, 0.0]), aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None });
        s
    };
    let full = solve(&base()).0.skeletons[0].locals[0].r;
    let mut half = base();
    half.rig.constraints[0].influence = 0.5;
    let (p, _) = solve(&half);
    let r = p.skeletons[0].locals[0].r;
    assert!((quat_angle(r) - quat_angle(full) / 2.0).abs() < 1e-9, "halfway to the full solve");

    let mut off = base();
    off.rig.constraints[0].enabled = false;
    let (p, st) = solve(&off);
    assert_eq!((st.applied, st.skipped), (0, 1));
    assert_eq!(p, ScenePose::rest(&off));

    let mut bad = base();
    let missing_owner = add(&mut bad, 99, ConstraintKind::Fixed);
    let missing_target = add(&mut bad, 0, ConstraintKind::CopyTransform { source: Target::Node { node: 5 }, location: true, rotation: true, scale: false });
    let nan = add(&mut bad, 0, ConstraintKind::Distance { target: point([f64::NAN, 0.0, 0.0]), range: Range { min: 0.0, max: 0.1 } });
    let no_chain = add(&mut bad, 0, ConstraintKind::TwoBoneIk { target: point([1.0; 3]), pole: None });
    let (p1, st) = solve(&bad);
    let probs: Vec<(u32, Problem)> = st.problems.clone();
    assert!(probs.contains(&(missing_owner, Problem::OwnerMissing)), "{probs:?}");
    assert!(probs.contains(&(missing_target, Problem::TargetMissing)), "{probs:?}");
    assert!(probs.iter().any(|&(id, p)| id == nan && matches!(p, Problem::NonFinite | Problem::Degenerate)), "{probs:?}");
    assert!(probs.contains(&(no_chain, Problem::OwnerMissing)), "chain longer than the hierarchy: {probs:?}");
    assert!(p1.skeletons[0].locals.iter().all(|t| t.t.iter().chain(&t.r).all(|v| v.is_finite())), "never writes NaN");
    let (p2, _) = solve(&bad);
    assert_eq!(p1, p2, "deterministic");
    // Short poses are padded instead of panicking.
    let mut short = ScenePose::default();
    apply_constraints(&base(), &mut short);
    assert_eq!(short.skeletons.len(), 1);
    assert!(near(quat_rotate(short.skeletons[0].locals[0].r, [0.0, 1.0, 0.0]), [1.0, 0.0, 0.0], 1e-9));
}

#[test]
fn ik_fk_blend_interpolates_fk_and_ik() {
    let run = |blend: Option<f32>| {
        let mut s = chain(&[1.0, 1.0]);
        add(&mut s, 1, ConstraintKind::TwoBoneIk { target: point([0.0, 1.5, 0.5]), pole: Some(point([0.0, 1.0, 1.0])) });
        if let Some(b) = blend {
            s.rig.ik_fk.push(IrIkFk { upper: key(0), lower: key(1), blend: b });
        }
        solve(&s).0
    };
    let p_fk = run(Some(0.0));
    let p_mid = run(Some(0.5));
    let p_ik = run(Some(1.0));
    let p_default = run(None);
    // Unset means pure IK.
    assert_eq!(p_default.skeletons[0].locals, p_ik.skeletons[0].locals);
    // blend 0 keeps the FK (rest) locals; the IK solve did bend the chain.
    assert_eq!(p_fk.skeletons[0].locals[0], Trs { ..Trs::IDENTITY });
    assert_eq!(p_fk.skeletons[0].locals[1], Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY });
    assert!(p_ik.skeletons[0].locals[1].r != bw_math::QUAT_IDENTITY, "IK bends the chain");
    // blend 0.5 is halfway between FK and IK in rotation and translation.
    let mid_r = bw_math::quat_slerp(bw_math::QUAT_IDENTITY, p_ik.skeletons[0].locals[0].r, 0.5);
    let err = quat_angle(bw_math::quat_mul(bw_math::quat_conj(mid_r), p_mid.skeletons[0].locals[0].r));
    assert!(err < 1e-6, "upper arm halfway: {err}");
    let mid_t = bw_math::scale(p_ik.skeletons[0].locals[0].t, 0.5);
    assert!(near(p_mid.skeletons[0].locals[0].t, mid_t, 1e-6));
    let mid_r1 = bw_math::quat_slerp(Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }.r, p_ik.skeletons[0].locals[1].r, 0.5);
    let err1 = quat_angle(bw_math::quat_mul(bw_math::quat_conj(mid_r1), p_mid.skeletons[0].locals[1].r));
    assert!(err1 < 1e-6, "forearm halfway: {err1}");
}
