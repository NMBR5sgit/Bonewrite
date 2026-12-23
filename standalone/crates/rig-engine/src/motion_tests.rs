//! Procedural test-motion tests (spec §6.3.4).

use super::*;
use crate::apply_constraints;
use bw_ir::{Channel, ConstraintKind, DriverSource, IrAttribute, IrBone, IrConstraint, IrScene, IrSkeleton, JointLimits};
use bw_math::{Quat, Vec3, mat4_max_abs_diff, quat_conj, quat_from_to, quat_mul, quat_rotate, quat_swing_twist, quat_to_euler_xyz};

const SK: u32 = 3;

/// Builds a skeleton from world-space heads and directions.
struct Rig {
    sk: IrSkeleton,
    rot: Vec<Quat>,
    head: Vec<Vec3>,
}

impl Rig {
    fn new() -> Self {
        Self { sk: IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 }, rot: vec![], head: vec![] }
    }

    fn add(&mut self, parent: Option<usize>, head: Vec3, dir: Vec3, len: f64, role: BoneRole, side: BoneSide) -> usize {
        let rot = quat_from_to([0.0, 1.0, 0.0], dir);
        let (pr, ph) = parent.map_or((QUAT_IDENTITY, [0.0; 3]), |p| (self.rot[p], self.head[p]));
        let local = Trs { t: quat_rotate(quat_conj(pr), sub(head, ph)), r: quat_mul(quat_conj(pr), rot), s: [1.0; 3] };
        let i = self.sk.bones.len();
        let mut b = IrBone::new(i as u32 + 100, parent.map_or(-1, |p| p as i32), format!("b{i}"), local, len);
        b.role = role;
        b.side = side;
        self.sk.bones.push(b);
        self.rot.push(rot);
        self.head.push(head);
        i
    }

    fn scene(mut self) -> IrScene {
        self.sk.recount_roots();
        IrScene { skeletons: vec![self.sk], ..Default::default() }
    }
}

use BoneRole as R;
use BoneSide as S;

const DOWN: Vec3 = [0.0, -1.0, 0.0];
const FWD: Vec3 = [0.0, 0.0, -1.0];
const BACK: Vec3 = [0.0, 0.0, 1.0];

/// Two-bone leg reaching y = 0 from `hip`.
fn leg(r: &mut Rig, parent: usize, hip: Vec3, side: BoneSide) -> usize {
    let h = hip[1] * 0.5;
    let upper = r.add(Some(parent), hip, DOWN, h, R::Limb, side);
    r.add(Some(upper), [hip[0], h, hip[2]], DOWN, h, R::Limb, side);
    upper
}

fn side_of(x: f64) -> BoneSide {
    if x < 0.0 { S::Left } else { S::Right }
}

struct Quad {
    scene: IrScene,
    legs: [usize; 4], // FL FR BL BR
    free: usize,
    tail: Vec<usize>,
}

fn quadruped() -> Quad {
    let mut r = Rig::new();
    let root = r.add(None, [0.0, 1.0, 0.6], FWD, 0.1, R::Root, S::Center);
    let s0 = r.add(Some(root), [0.0, 1.0, 0.5], FWD, 0.4, R::Spine, S::Center);
    let s1 = r.add(Some(s0), [0.0, 1.0, 0.1], FWD, 0.4, R::Spine, S::Center);
    let fl = leg(&mut r, s1, [-0.2, 1.0, -0.25], S::Left);
    let fr = leg(&mut r, s1, [0.2, 1.0, -0.25], S::Right);
    let bl = leg(&mut r, s0, [-0.2, 1.0, 0.45], S::Left);
    let br = leg(&mut r, s0, [0.2, 1.0, 0.45], S::Right);
    let free = r.add(Some(s1), [0.0, 1.1, -0.3], [0.0, 1.0, 0.0], 0.1, R::Free, S::None);
    let mut tail = vec![];
    let mut p = root;
    for k in 0..3 {
        p = r.add(Some(p), [0.0, 1.0, 0.6 + 0.2 * k as f64], BACK, 0.2, R::Tail, S::Center);
        tail.push(p);
    }
    Quad { scene: r.scene(), legs: [fl, fr, bl, br], free, tail }
}

/// `pairs` leg pairs along Z, splayed sideways; sides unlabelled when
/// `labelled` is false (derived from X).
fn many_legs(pairs: usize, labelled: bool) -> (IrScene, Vec<(usize, BoneSide, usize)>) {
    let mut r = Rig::new();
    let body = r.add(None, [0.0, 0.5, 0.5], FWD, 1.0, R::Spine, S::Center);
    let mut legs = vec![];
    for k in 0..pairs {
        let z = 0.4 - 0.8 * k as f64 / (pairs - 1).max(1) as f64;
        for x in [-0.1f64, 0.1] {
            let side = if labelled { side_of(x) } else { S::None };
            let dir = normalize([x.signum(), -0.3, 0.0]).unwrap();
            let upper = r.add(Some(body), [x, 0.5, z], dir, 0.2, R::Limb, side);
            let knee = add_v([x, 0.5, z], scale(dir, 0.2));
            r.add(Some(upper), knee, DOWN, knee[1], R::Limb, side);
            legs.push((upper, side_of(x), k));
        }
    }
    (r.scene(), legs)
}

fn add_v(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

struct Bird {
    scene: IrScene,
    wings: [usize; 2],
    jaw: usize,
}

fn bird() -> Bird {
    let mut r = Rig::new();
    let body = r.add(None, [0.0, 0.5, 0.2], FWD, 0.4, R::Spine, S::Center);
    leg(&mut r, body, [-0.05, 0.4, 0.0], S::Left);
    leg(&mut r, body, [0.05, 0.4, 0.0], S::Right);
    let wl = r.add(Some(body), [-0.05, 0.55, 0.0], [-1.0, 0.0, 0.0], 0.3, R::Wing, S::Left);
    r.add(Some(wl), [-0.35, 0.55, 0.0], [-1.0, 0.0, 0.0], 0.3, R::Wing, S::Left);
    let wr = r.add(Some(body), [0.05, 0.55, 0.0], [1.0, 0.0, 0.0], 0.3, R::Wing, S::Right);
    r.add(Some(wr), [0.35, 0.55, 0.0], [1.0, 0.0, 0.0], 0.3, R::Wing, S::Right);
    r.add(Some(body), [0.0, 0.5, 0.2], BACK, 0.2, R::Tail, S::Center);
    let head = r.add(Some(body), [0.0, 0.6, -0.2], FWD, 0.1, R::Free, S::None);
    let jaw = r.add(Some(head), [0.0, 0.58, -0.2], FWD, 0.1, R::Jaw, S::Center);
    Bird { scene: r.scene(), wings: [wl, wr], jaw }
}

struct Car {
    scene: IrScene,
    wheels: [usize; 4],
    door: usize,
    piston: usize,
}

fn constraint(scene: &mut IrScene, owner: usize, kind: ConstraintKind) {
    let id = scene.rig.next_constraint_id();
    let bone = scene.skeletons[0].bones[owner].id;
    scene.rig.constraints.push(IrConstraint { id, name: format!("c{id}"), owner: bw_ir::BoneKey { skeleton: SK, bone }, enabled: true, influence: 1.0, kind, properties: Default::default() });
}

fn vehicle() -> Car {
    let mut r = Rig::new();
    let chassis = r.add(None, [0.0, 0.5, 1.0], FWD, 2.0, R::Root, S::Center);
    let mut wheels = [0; 4];
    for (k, (x, z)) in [(-0.8, -0.7), (0.8, -0.7), (-0.8, 0.7), (0.8, 0.7)].into_iter().enumerate() {
        wheels[k] = r.add(Some(chassis), [x, 0.3, z], [f64::signum(x), 0.0, 0.0], 0.1, R::Wheel, side_of(x));
    }
    let door = r.add(Some(chassis), [-0.8, 0.6, -0.2], BACK, 0.9, R::Hinge, S::Left);
    let piston = r.add(Some(chassis), [0.0, 0.7, 0.0], [0.0, 1.0, 0.0], 0.3, R::Piston, S::Center);
    let mut scene = r.scene();
    constraint(&mut scene, wheels[0], ConstraintKind::Hinge { axis: [0.0, 0.0, 1.0], limits: None, spring: None, damping: None });
    constraint(&mut scene, door, ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: 0.0, max: 1.2 }), spring: None, damping: None });
    constraint(&mut scene, piston, ConstraintKind::Slider { axis: [0.0, 1.0, 0.0], limits: Some(Range { min: -0.1, max: 0.2 }), spring: None, damping: None });
    scene.rig.attributes.push(IrAttribute { name: "drive".into(), value: 0.0, default: 0.0, range: None });
    constraint(
        &mut scene,
        wheels[3],
        ConstraintKind::Driver { source: DriverSource::Attribute { name: "drive".into() }, channel: Channel::RotateX, ratio: 2.0, offset: 0.0, clamp: None },
    );
    Car { scene, wheels, door, piston }
}

fn snake(n: usize) -> IrScene {
    let mut r = Rig::new();
    let mut p = None;
    for k in 0..n {
        p = Some(r.add(p, [0.0, 0.05, 2.0 - 0.25 * k as f64], FWD, 0.25, R::Spine, S::Center));
    }
    r.scene()
}

fn no_roles() -> IrScene {
    let mut r = Rig::new();
    let mut p = None;
    for k in 0..5 {
        p = Some(r.add(p, [0.0, 0.3 * k as f64, 0.0], [0.0, 1.0, 0.0], 0.3, R::Free, S::None));
    }
    r.scene()
}

struct Human {
    scene: IrScene,
    arms: Vec<Vec<usize>>,
    legs: [usize; 2],
    digits: Vec<usize>,
    others: Vec<usize>,
}

/// Arms 30° down with a bent elbow; legs straight down.
fn humanoid() -> Human {
    let mut r = Rig::new();
    let hips = r.add(None, [0.0, 1.0, 0.0], [0.0, 1.0, 0.0], 0.2, R::Root, S::Center);
    let chest = r.add(Some(hips), [0.0, 1.2, 0.0], [0.0, 1.0, 0.0], 0.3, R::Spine, S::Center);
    let neck = r.add(Some(chest), [0.0, 1.5, 0.0], [0.0, 1.0, 0.0], 0.1, R::Free, S::None);
    let mut arms = vec![];
    let mut digits = vec![];
    for x in [-1.0f64, 1.0] {
        let side = side_of(x);
        let d0 = normalize([x, -0.577, 0.0]).unwrap();
        let sh = [0.15 * x, 1.45, 0.0];
        let up = r.add(Some(chest), sh, d0, 0.3, R::Limb, side);
        let el = add_v(sh, scale(d0, 0.3));
        let d1 = normalize([x, -0.2, -0.5]).unwrap();
        let fo = r.add(Some(up), el, d1, 0.25, R::Limb, side);
        let wr = add_v(el, scale(d1, 0.25));
        let hand = r.add(Some(fo), wr, d1, 0.1, R::Limb, side);
        digits.push(r.add(Some(hand), add_v(wr, scale(d1, 0.1)), d1, 0.05, R::Digit, side));
        arms.push(vec![up, fo, hand]);
    }
    let ll = leg(&mut r, hips, [-0.1, 1.0, 0.0], S::Left);
    let lr = leg(&mut r, hips, [0.1, 1.0, 0.0], S::Right);
    Human { scene: r.scene(), arms, legs: [ll, lr], digits, others: vec![hips, chest, neck] }
}

fn all_scenes() -> Vec<(&'static str, IrScene)> {
    vec![
        ("quadruped", quadruped().scene),
        ("hexapod", many_legs(3, false).0),
        ("octopod", many_legs(4, true).0),
        ("bird", bird().scene),
        ("vehicle", vehicle().scene),
        ("snake", snake(8)),
        ("no roles", no_roles()),
        ("humanoid", humanoid().scene),
        ("empty", IrScene::default()),
    ]
}

/// Signed angle of a rotation drive about its axis in a sample.
fn drive_angle(scene: &IrScene, s: &MotionSample, d: &DrivenBone) -> f64 {
    let rest = scene.skeletons[d.skeleton].bones[d.bone].rest_local;
    let l = s.pose.skeletons[d.skeleton].locals[d.bone];
    let DriveChannel::Rotate { axis } = d.channel else { panic!("not a rotation") };
    quat_swing_twist(quat_mul(quat_conj(rest.r), l.r), axis).1
}

fn drive_for<'p>(plan: &'p MotionPlan<'_>, bone: usize) -> &'p DrivenBone {
    plan.drives.iter().find(|d| d.bone == bone).unwrap_or_else(|| panic!("bone {bone} not driven"))
}

fn same_pose(a: &ScenePose, b: &ScenePose, eps: f64) -> Result<(), String> {
    for (s, (pa, pb)) in a.skeletons.iter().zip(&b.skeletons).enumerate() {
        for (i, (x, y)) in pa.locals.iter().zip(&pb.locals).enumerate() {
            let d = mat4_max_abs_diff(&x.to_mat4(), &y.to_mat4());
            if d > eps {
                return Err(format!("skeleton {s} bone {i} differs by {d}"));
            }
        }
    }
    Ok(())
}

fn finite_pose(p: &ScenePose) -> bool {
    p.skeletons.iter().flat_map(|s| &s.locals).all(|l| l.t.iter().chain(&l.r).chain(&l.s).all(|v| v.is_finite()))
}

fn times() -> Vec<f64> {
    (0..37).map(|k| k as f64 * 0.173 - 1.3).collect()
}

// ---------------------------------------------------------------- applicability

#[test]
fn applicability_follows_roles() {
    use TestMotion::*;
    let expect: &[(&str, &[TestMotion])] = &[
        ("quadruped", &[Idle, Walk, Run, TailSway, Twist, Bend, RestCheck]),
        ("hexapod", &[Idle, Walk, Run, TailSway, Twist, Bend, RestCheck]),
        ("octopod", &[Idle, Walk, Run, TailSway, Twist, Bend, RestCheck]),
        ("bird", &[Idle, Walk, Run, JawTest, WingFlap, TailSway, Twist, Bend, RestCheck]),
        ("vehicle", &[WheelSpin, HingeSweep, Twist, Bend, RestCheck]),
        ("snake", &[Idle, TailSway, Twist, Bend, RestCheck]),
        ("no roles", &[Twist, Bend, RestCheck]),
        ("humanoid", &[Idle, Walk, Run, TailSway, Twist, Bend, RestCheck]),
        ("empty", &[]),
    ];
    let scenes = all_scenes();
    for (name, want) in expect {
        let scene = &scenes.iter().find(|(n, _)| n == name).unwrap().1;
        for m in TestMotion::ALL {
            assert_eq!(applicable(scene, m), want.contains(&m), "{name} / {m:?}");
            let plan = MotionPlan::new(scene, m, &MotionSettings::default());
            if !plan.applicable() {
                assert!(plan.notes.iter().any(|n| n.contains("not applicable")), "{name} / {m:?}: {:?}", plan.notes);
                assert!(driven_bones(scene, m, &MotionSettings::default()).is_empty());
            }
        }
    }
}

#[test]
fn motion_metadata_is_complete() {
    let mut names = std::collections::BTreeSet::new();
    for (i, m) in TestMotion::ALL.iter().enumerate() {
        assert_eq!(m.index(), i);
        assert!(names.insert(m.name()));
        assert!(!m.description().is_empty() && !m.requirement().is_empty());
        assert!(m.default_cycle_seconds() > 0.0);
    }
}

// ---------------------------------------------------------------- gaits

#[test]
fn quadruped_trots_with_diagonal_couplets() {
    let q = quadruped();
    let groups = limb_groups(&q.scene);
    assert_eq!(groups.iter().filter(|g| g.leg).count(), 4);
    let phase = |b: usize| groups.iter().find(|g| g.root == b).unwrap().phase;
    let [fl, fr, bl, br] = q.legs;
    assert_eq!(phase(fl), phase(br), "diagonal FL/BR");
    assert_eq!(phase(fr), phase(bl), "diagonal FR/BL");
    assert_eq!((phase(fl) - phase(fr)).abs(), 0.5, "lateral pair opposite");
    assert_eq!((phase(fl) - phase(bl)).abs(), 0.5, "same-side front/back opposite");

    for m in [TestMotion::Walk, TestMotion::Run] {
        let plan = MotionPlan::new(&q.scene, m, &MotionSettings::default());
        for t in times() {
            let s = plan.sample(t);
            let a = |b| drive_angle(&q.scene, &s, drive_for(&plan, b));
            assert!((a(fl) - a(br)).abs() < 1e-9 && (a(fr) - a(bl)).abs() < 1e-9, "{m:?} t={t}");
            assert!((a(fl) + a(fr)).abs() < 1e-9, "{m:?} t={t}: lateral pair mirrors {} {}", a(fl), a(fr));
        }
        // The hips do swing.
        let s = plan.sample(plan.period * 0.25);
        assert!(drive_angle(&q.scene, &s, drive_for(&plan, fl)).abs() > 0.3);
    }
}

#[test]
fn hexapod_uses_a_tripod_gait_from_geometry() {
    let (scene, legs) = many_legs(3, false);
    let groups = limb_groups(&scene);
    let phase = |b: usize| groups.iter().find(|g| g.root == b).unwrap().phase;
    // Tripods: L1 R2 L3 vs R1 L2 R3.
    let find = |side: BoneSide, row: usize| legs.iter().find(|l| l.1 == side && l.2 == row).unwrap().0;
    let a = [find(S::Left, 0), find(S::Right, 1), find(S::Left, 2)];
    let b = [find(S::Right, 0), find(S::Left, 1), find(S::Right, 2)];
    for &x in &a {
        assert_eq!(phase(x), phase(a[0]));
    }
    for &x in &b {
        assert_eq!(phase(x), phase(b[0]));
    }
    assert_eq!((phase(a[0]) - phase(b[0])).abs(), 0.5);
    for g in groups.iter().filter(|g| g.leg) {
        let want = legs.iter().find(|l| l.0 == g.root).unwrap().1;
        assert_eq!(g.side == GaitSide::Left, want == S::Left, "side derived from X");
    }
    let plan = MotionPlan::new(&scene, TestMotion::Walk, &MotionSettings::default());
    let s = plan.sample(0.37);
    let ang: Vec<f64> = a.iter().chain(&b).map(|&x| drive_angle(&scene, &s, drive_for(&plan, x))).collect();
    assert!((ang[0] - ang[1]).abs() < 1e-9 && (ang[0] - ang[2]).abs() < 1e-9);
    assert!((ang[0] + ang[3]).abs() < 1e-9 && (ang[3] - ang[4]).abs() < 1e-9 && (ang[3] - ang[5]).abs() < 1e-9);
}

/// Spider-like legs slope only ~24° down (out, up, then down to the
/// ground) and still count as legs; a horizontal limb at body height and
/// a single-bone mandible near the head do not.
#[test]
fn sprawling_legs_count_as_legs() {
    let mut r = Rig::new();
    let body = r.add(None, [0.0, 0.1, 0.0], BACK, 0.2, R::Spine, S::Center);
    for z in [-0.05, 0.0, 0.05] {
        for sx in [-1.0, 1.0] {
            let side = side_of(sx);
            let a = r.add(Some(body), [0.03 * sx, 0.1, z], [0.8 * sx, 0.6, 0.0], 0.1, R::Limb, side);
            let b = r.add(Some(a), [0.11 * sx, 0.16, z], [0.8 * sx, -0.6, 0.0], 0.1, R::Limb, side);
            r.add(Some(b), [0.19 * sx, 0.1, z], [0.45 * sx, -0.9, 0.0], 0.11, R::Limb, side);
        }
    }
    let feeler = r.add(Some(body), [0.0, 0.12, -0.1], [0.0, 0.0, -1.0], 0.05, R::Limb, S::Center);
    let scene = r.scene();
    let groups = limb_groups(&scene);
    assert_eq!(groups.iter().filter(|g| g.leg).count(), 6, "{groups:?}");
    assert!(groups.iter().any(|g| g.root == feeler && !g.leg), "the horizontal feeler is not a leg");
    assert!(applicable(&scene, TestMotion::Walk));
}

#[test]
fn octopod_alternates_along_and_across() {
    let (scene, legs) = many_legs(4, true);
    let groups = limb_groups(&scene);
    assert_eq!(groups.iter().filter(|g| g.leg).count(), 8);
    let phase = |b: usize| groups.iter().find(|g| g.root == b).unwrap().phase;
    for &(b, side, row) in &legs {
        for &(b2, side2, row2) in &legs {
            let same = (row + usize::from(side == S::Right)) % 2 == (row2 + usize::from(side2 == S::Right)) % 2;
            assert_eq!(phase(b) == phase(b2), same, "legs {b} {b2}");
        }
    }
    // Half the legs in each group.
    assert_eq!(groups.iter().filter(|g| g.phase == 0.0).count(), 4);
}

#[test]
fn biped_arms_counter_swing_legs() {
    let h = humanoid();
    let groups = limb_groups(&h.scene);
    let g = |b: usize| groups.iter().find(|g| g.root == b).unwrap();
    assert!(g(h.legs[0]).leg && g(h.legs[1]).leg);
    assert!(!g(h.arms[0][0]).leg && !g(h.arms[1][0]).leg, "arms do not reach the ground");
    assert_eq!((g(h.legs[0]).phase - g(h.legs[1]).phase).abs(), 0.5);
    assert_eq!((g(h.arms[0][0]).phase - g(h.legs[0]).phase).abs(), 0.5, "left arm opposite left leg");
    assert_eq!(g(h.arms[0][0]).phase, g(h.legs[1]).phase);
    // Root bob is a translation of the Root bone only.
    let plan = MotionPlan::new(&h.scene, TestMotion::Walk, &MotionSettings::default());
    let bob = drive_for(&plan, h.others[0]);
    assert!(matches!(bob.channel, DriveChannel::Translate { .. }));
    let s = plan.sample(0.0);
    let rest = h.scene.skeletons[0].bones[h.others[0]].rest_local;
    assert!(s.pose.skeletons[0].locals[h.others[0]].t[1] != rest.t[1]);
    assert_eq!(s.pose.skeletons[0].locals[h.others[0]].r, rest.r);
}

// ---------------------------------------------------------------- limits

#[test]
fn limits_are_never_exceeded() {
    let mut q = quadruped();
    let sk = &mut q.scene.skeletons[0];
    let [fl, fr, bl, _] = q.legs;
    sk.bones[fl].limits = Some(JointLimits { lower: -0.1, upper: 0.05 });
    sk.bones[fl + 1].limits = Some(JointLimits { lower: -0.3, upper: 0.0 });
    sk.bones[q.tail[1]].limits = Some(JointLimits { lower: -0.02, upper: 0.02 });
    sk.bones[bl].limits = Some(JointLimits { lower: 0.4, upper: 0.1 }); // invalid: ignored, noted
    let tail2 = q.tail[2];
    constraint(&mut q.scene, tail2, ConstraintKind::LimitRotation { axes: [Some(Range { min: -0.05, max: 0.05 }), Some(Range { min: -0.01, max: 0.03 }), Some(Range { min: -0.05, max: 0.05 })] });
    constraint(&mut q.scene, fr + 1, ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: -0.2, max: 0.0 }), spring: None, damping: None });
    let car = vehicle();
    let mut settings = MotionSettings { amplitude: 3.0, ..Default::default() };
    settings.stress_angle = PI;
    for (scene, motions) in [(&q.scene, TestMotion::ALL.to_vec()), (&car.scene, TestMotion::ALL.to_vec())] {
        for m in motions {
            let plan = MotionPlan::new(scene, m, &settings);
            for t in times().into_iter().chain((0..50).map(|k| plan.period * k as f64 / 50.0)) {
                let s = plan.sample(t);
                assert!(finite_pose(&s.pose));
                for d in &plan.drives {
                    let bone = &scene.skeletons[d.skeleton].bones[d.bone];
                    let l = s.pose.skeletons[d.skeleton].locals[d.bone];
                    match d.channel {
                        DriveChannel::Rotate { .. } => {
                            let a = drive_angle(scene, &s, d);
                            if let Some(r) = d.range {
                                assert!(a >= r.min - 1e-9 && a <= r.max + 1e-9, "{m:?} {} angle {a} outside {r:?}", bone.name);
                            }
                            if let Some(lim) = bone.limits
                                && lim.lower <= lim.upper
                            {
                                assert!(a >= lim.lower - 1e-9 && a <= lim.upper + 1e-9, "{m:?} {} angle {a} outside joint limits", bone.name);
                            }
                        }
                        DriveChannel::Translate { axis } => {
                            let off = dot(sub(l.t, bone.rest_local.t), axis);
                            if let Some(r) = d.range {
                                assert!(off >= r.min - 1e-9 && off <= r.max + 1e-9, "{m:?} {} offset {off}", bone.name);
                            }
                        }
                    }
                }
                // LimitRotation owner (quadruped tail tip).
                if std::ptr::eq(scene, &q.scene) {
                    let b = &scene.skeletons[0].bones[tail2];
                    let e = quat_to_euler_xyz(quat_mul(quat_conj(b.rest_local.r), s.pose.skeletons[0].locals[tail2].r));
                    assert!(e[0].abs() <= 0.05 + 1e-9 && e[1] >= -0.01 - 1e-9 && e[1] <= 0.03 + 1e-9 && e[2].abs() <= 0.05 + 1e-9, "{m:?} {e:?}");
                    // Hinged knee: only about X, within [-0.2, 0].
                    let b = &scene.skeletons[0].bones[fr + 1];
                    let (swing, tw) = quat_swing_twist(quat_mul(quat_conj(b.rest_local.r), s.pose.skeletons[0].locals[fr + 1].r), [1.0, 0.0, 0.0]);
                    assert!(quat_angle(swing) < 1e-9 && (-0.2 - 1e-9..=1e-9).contains(&tw), "{m:?} hinge {tw}");
                }
            }
        }
    }
    let plan = MotionPlan::new(&q.scene, TestMotion::Walk, &settings);
    assert!(plan.notes.iter().any(|n| n.contains("invalid joint limits")), "{:?}", plan.notes);
}

#[test]
fn constraints_leave_limited_motion_unchanged() {
    // Sampled motion already respects Hinge/LimitRotation, so the solver
    // does not have to correct it.
    let car = vehicle();
    for m in [TestMotion::HingeSweep, TestMotion::WheelSpin] {
        for t in times() {
            let s = sample(&car.scene, m, t, &MotionSettings::default());
            let (after, _) = evaluate(&car.scene, m, t, &MotionSettings::default());
            for b in [car.door, car.piston, car.wheels[0], car.wheels[3]] {
                let d = mat4_max_abs_diff(&s.pose.skeletons[0].locals[b].to_mat4(), &after.pose.skeletons[0].locals[b].to_mat4());
                assert!(d < 1e-9, "{m:?} t={t} bone {b}: {d}");
            }
        }
    }
}

// ---------------------------------------------------------------- mechanical

#[test]
fn wheels_spin_at_the_configured_rate() {
    let car = vehicle();
    for revs in [1, 3, -1] {
        let settings = MotionSettings { wheel_revolutions: revs, ..Default::default() };
        let plan = MotionPlan::new(&car.scene, TestMotion::WheelSpin, &settings);
        assert_eq!(plan.drives.len(), 4);
        // Axle: the hinge axis when hinged, else local X.
        assert_eq!(drive_for(&plan, car.wheels[0]).channel, DriveChannel::Rotate { axis: [0.0, 0.0, 1.0] });
        assert_eq!(drive_for(&plan, car.wheels[1]).channel, DriveChannel::Rotate { axis: [1.0, 0.0, 0.0] });
        let cycle = settings.cycle(TestMotion::WheelSpin);
        for k in 0..16 {
            let t = cycle * k as f64 / 16.0;
            let s = plan.sample(t);
            let want = wrap_pi(TAU * revs as f64 * k as f64 / 16.0);
            for &w in &car.wheels {
                let a = drive_angle(&car.scene, &s, drive_for(&plan, w));
                assert!((wrap_pi(a - want)).abs() < 1e-9, "revs {revs} k {k}: {a} vs {want}");
            }
            // The attribute-driven wheel: drive = angle / ratio.
            let drive = s.attributes["drive"];
            assert!((wrap_pi(2.0 * drive - want)).abs() < 1e-9);
        }
    }
    // Driver output equals the directly spun wheel.
    for t in times() {
        let (s, stats) = evaluate(&car.scene, TestMotion::WheelSpin, t, &MotionSettings::default());
        assert!(stats.problems.is_empty(), "{:?}", stats.problems);
        let direct = sample(&car.scene, TestMotion::WheelSpin, t, &MotionSettings::default());
        let w = car.wheels[3];
        assert!(mat4_max_abs_diff(&s.pose.skeletons[0].locals[w].to_mat4(), &direct.pose.skeletons[0].locals[w].to_mat4()) < 1e-9, "t={t}");
    }
}

#[test]
fn hinge_door_and_piston_sweep_their_limits() {
    let car = vehicle();
    let plan = MotionPlan::new(&car.scene, TestMotion::HingeSweep, &MotionSettings::default());
    let door = drive_for(&plan, car.door);
    assert_eq!(door.channel, DriveChannel::Rotate { axis: [1.0, 0.0, 0.0] });
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut plo, mut phi) = (f64::INFINITY, f64::NEG_INFINITY);
    for k in 0..200 {
        let s = plan.sample(plan.period * k as f64 / 200.0);
        let a = drive_angle(&car.scene, &s, door);
        lo = lo.min(a);
        hi = hi.max(a);
        let p = s.pose.skeletons[0].locals[car.piston].t[1] - car.scene.skeletons[0].bones[car.piston].rest_local.t[1];
        plo = plo.min(p);
        phi = phi.max(p);
        assert_eq!(s.pose.skeletons[0].locals[car.piston].r, car.scene.skeletons[0].bones[car.piston].rest_local.r);
    }
    assert!((-1e-9..0.01).contains(&lo) && (1.19..=1.2 + 1e-9).contains(&hi), "door {lo}..{hi}");
    assert!((-0.1 - 1e-9..-0.099).contains(&plo) && (0.199..=0.2 + 1e-9).contains(&phi), "piston {plo}..{phi}");
    // Wheels are not swept.
    assert!(car.wheels.iter().all(|w| plan.drives.iter().all(|d| d.bone != *w)));
}

#[test]
fn fixed_bones_stay_at_rest() {
    let mut car = vehicle();
    let w = car.wheels[1];
    constraint(&mut car.scene, w, ConstraintKind::Fixed);
    let plan = MotionPlan::new(&car.scene, TestMotion::WheelSpin, &MotionSettings::default());
    assert!(plan.drives.iter().all(|d| d.bone != w));
    assert!(plan.notes.iter().any(|n| n.contains("Fixed")));
    assert_eq!(plan.sample(0.3).pose.skeletons[0].locals[w], car.scene.skeletons[0].bones[w].rest_local);
}

// ---------------------------------------------------------------- creatures

#[test]
fn jaw_opens_downwards_and_wings_lift_together() {
    let b = bird();
    let world_tail = |s: &MotionSample, i: usize| {
        let w = s.pose.skeletons[0].world(&b.scene.skeletons[0]);
        bw_math::mat4_transform_point(&w[i], [0.0, b.scene.skeletons[0].bones[i].length, 0.0])
    };
    let rest = ScenePose::rest(&b.scene);
    let rest_sample = MotionSample { pose: rest, attributes: Default::default(), notes: vec![], phase: 0.0 };
    let settings = MotionSettings::default();
    let jaw = sample(&b.scene, TestMotion::JawTest, settings.cycle(TestMotion::JawTest) * 0.5, &settings);
    assert!(world_tail(&jaw, b.jaw)[1] < world_tail(&rest_sample, b.jaw)[1] - 0.02, "jaw opens down");
    let closed = sample(&b.scene, TestMotion::JawTest, 0.0, &settings);
    assert!(same_pose(&closed.pose, &rest_sample.pose, 1e-12).is_ok(), "closed at phase 0");
    let up = sample(&b.scene, TestMotion::WingFlap, settings.cycle(TestMotion::WingFlap) * 0.25, &settings);
    for w in b.wings {
        assert!(world_tail(&up, w)[1] > world_tail(&rest_sample, w)[1] + 0.1, "wing {w} lifts");
    }
    let l = world_tail(&up, b.wings[0]);
    let r = world_tail(&up, b.wings[1]);
    assert!((l[0] + r[0]).abs() < 1e-9 && (l[1] - r[1]).abs() < 1e-9 && (l[2] - r[2]).abs() < 1e-9, "mirror symmetric");
}

#[test]
fn snake_slithers_with_a_travelling_wave() {
    let scene = snake(8);
    let settings = MotionSettings::default();
    let plan = MotionPlan::new(&scene, TestMotion::TailSway, &settings);
    assert_eq!(plan.drives.len(), 8);
    let cycle = settings.cycle(TestMotion::TailSway);
    for t in [0.1, 0.77, 1.5] {
        let s = plan.sample(t);
        let a0 = drive_angle(&scene, &s, &plan.drives[0]);
        for (d, drv) in plan.drives.iter().enumerate() {
            let earlier = plan.sample(t - d as f64 * settings.travel_lag * cycle);
            let a = drive_angle(&scene, &s, drv);
            let a_root_earlier = drive_angle(&scene, &earlier, &plan.drives[0]);
            assert!((a - a_root_earlier).abs() < 1e-9, "depth {d} lags the head");
            if d == 1 {
                assert!((a - a0).abs() > 1e-6, "depth {d} is out of phase");
            }
        }
        // Yaw about vertical for a horizontal snake.
        let l = s.pose.skeletons[0].locals[0];
        let dir = quat_rotate(l.r, [0.0, 1.0, 0.0]);
        assert!(dir[1].abs() < 1e-12 && dir[0].abs() > 1e-3, "sways within the ground plane: {dir:?}");
    }
}

// ---------------------------------------------------------------- stress

#[test]
fn twist_and_bend_visit_each_deform_bone_in_turn() {
    let mut scene = no_roles();
    scene.skeletons[0].bones[2].deform = false;
    let settings = MotionSettings::default();
    for (m, axis) in [(TestMotion::Twist, [0.0, 1.0, 0.0]), (TestMotion::Bend, [1.0, 0.0, 0.0])] {
        let plan = MotionPlan::new(&scene, m, &settings);
        assert_eq!(plan.drives.len(), 4, "non-deform bone skipped");
        assert!((plan.period - 4.0 * settings.cycle(m)).abs() < 1e-12);
        for (slot, d) in plan.drives.iter().enumerate() {
            assert_eq!(d.channel, DriveChannel::Rotate { axis });
            let t = (slot as f64 + 0.25) * settings.cycle(m);
            let s = plan.sample(t);
            for (other, e) in plan.drives.iter().enumerate() {
                let a = drive_angle(&scene, &s, e);
                if other == slot {
                    assert!((a - PI / 2.0).abs() < 1e-9, "{m:?} slot {slot}: {a}");
                } else {
                    assert!(a.abs() < 1e-12);
                }
            }
            assert_eq!(s.pose.skeletons[0].locals[2], scene.skeletons[0].bones[2].rest_local);
        }
    }
}

// ---------------------------------------------------------------- invariants

#[test]
fn every_motion_loops_continuously() {
    for (name, scene) in all_scenes() {
        for m in TestMotion::ALL {
            let plan = MotionPlan::new(&scene, m, &MotionSettings::default());
            let p = plan.loop_period();
            assert!(p.is_finite() && p > 0.0);
            for t in times() {
                let a = plan.sample(t);
                let b = plan.sample(t + p);
                same_pose(&a.pose, &b.pose, 1e-9).unwrap_or_else(|e| panic!("{name} {m:?} t={t}: {e}"));
                for (k, v) in &a.attributes {
                    assert!((wrap_pi(v - b.attributes[k])).abs() < 1e-9);
                }
            }
        }
    }
    // With speed and phase offset too.
    let q = quadruped().scene;
    let settings = MotionSettings { speed: -2.5, phase_offset: 0.3, ..Default::default() };
    let plan = MotionPlan::new(&q, TestMotion::Run, &settings);
    for t in times() {
        same_pose(&plan.sample(t).pose, &plan.sample(t + plan.loop_period()).pose, 1e-9).unwrap();
    }
}

#[test]
fn sampling_is_bit_identical_across_runs() {
    for (name, scene) in all_scenes() {
        for m in TestMotion::ALL {
            for t in times() {
                let a = sample(&scene, m, t, &MotionSettings::default());
                let b = sample(&scene.clone(), m, t, &MotionSettings::default());
                assert_eq!(a, b, "{name} {m:?} t={t}");
                assert!(finite_pose(&a.pose), "{name} {m:?}");
            }
        }
    }
}

#[test]
fn bad_time_and_settings_do_not_panic() {
    let bad = MotionSettings {
        speed: f64::NAN,
        amplitude: f64::INFINITY,
        cycle_seconds: [f64::NAN, -1.0, 0.0, f64::INFINITY, 1e-9, -0.0, f64::NEG_INFINITY, f64::NAN, 0.0, -5.0, f64::NAN],
        phase_offset: f64::NAN,
        travel_lag: f64::INFINITY,
        wheel_revolutions: i32::MIN,
        stress_angle: f64::NAN,
    };
    let (fixed, notes) = bad.sanitized();
    assert_eq!(fixed.speed, 1.0);
    assert_eq!(fixed.amplitude, 1.0);
    assert!(fixed.cycle_seconds.iter().all(|c| c.is_finite() && *c >= 0.01));
    assert!(notes.len() >= 15, "{notes:?}");
    let clamped = MotionSettings { amplitude: -3.0, stress_angle: 10.0, ..Default::default() }.sanitized().0;
    assert_eq!((clamped.amplitude, clamped.stress_angle), (0.0, PI));

    for (name, scene) in all_scenes() {
        for m in TestMotion::ALL {
            for settings in [bad.clone(), MotionSettings::default(), MotionSettings { speed: 0.0, ..Default::default() }, MotionSettings { amplitude: 0.0, ..Default::default() }] {
                for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, 0.0, -7.3, 1e300, -1e300, f64::MIN_POSITIVE, 1e-300] {
                    let s = sample(&scene, m, t, &settings);
                    assert!(finite_pose(&s.pose), "{name} {m:?} t={t}");
                    assert!((0.0..1.0).contains(&s.phase));
                    assert!(s.attributes.values().all(|v| v.is_finite()));
                    if t.is_nan() {
                        assert!(s.notes.iter().any(|n| n.contains("not finite; treated as 0")), "{:?}", s.notes);
                        assert_eq!(s.pose, sample(&scene, m, 0.0, &settings).pose);
                    }
                    let mut p = s.pose.clone();
                    apply_constraints(&scene, &mut p);
                    assert!(finite_pose(&p));
                }
            }
        }
    }
    // Speed 0 freezes time; amplitude 0 is the rest pose.
    let q = quadruped().scene;
    let frozen = MotionSettings { speed: 0.0, ..Default::default() };
    assert_eq!(sample(&q, TestMotion::Walk, 0.0, &frozen), sample(&q, TestMotion::Walk, 3.7, &frozen));
    assert_eq!(MotionPlan::new(&q, TestMotion::Walk, &frozen).loop_period(), f64::INFINITY);
    let still = sample(&q, TestMotion::Walk, 0.4, &MotionSettings { amplitude: 0.0, ..Default::default() });
    same_pose(&still.pose, &ScenePose::rest(&q), 1e-12).unwrap();
}

#[test]
fn bones_without_roles_stay_at_rest() {
    let q = quadruped();
    let car = vehicle();
    let b = bird();
    let h = humanoid();
    let role_free: Vec<(&IrScene, Vec<usize>)> = vec![(&q.scene, vec![q.free]), (&b.scene, vec![b.scene.skeletons[0].bones.len() - 2]), (&h.scene, vec![h.others[2]])];
    let none = no_roles();
    for m in TestMotion::ALL.into_iter().filter(|m| !matches!(m, TestMotion::Twist | TestMotion::Bend)) {
        for (scene, bones) in &role_free {
            for t in times() {
                let s = sample(scene, m, t, &MotionSettings::default());
                for &i in bones {
                    assert_eq!(s.pose.skeletons[0].locals[i], scene.skeletons[0].bones[i].rest_local, "{m:?} bone {i}");
                }
            }
        }
        for t in times() {
            assert_eq!(sample(&none, m, t, &MotionSettings::default()).pose, ScenePose::rest(&none), "{m:?}");
        }
        // Digits are not driven by gaits.
        for t in times() {
            let s = sample(&h.scene, m, t, &MotionSettings::default());
            for &d in &h.digits {
                assert_eq!(s.pose.skeletons[0].locals[d], h.scene.skeletons[0].bones[d].rest_local);
            }
        }
    }
    // Vehicle: chassis has role Root but no legs: never bobs.
    for m in TestMotion::ALL.into_iter().filter(|m| !matches!(m, TestMotion::Twist | TestMotion::Bend)) {
        let s = sample(&car.scene, m, 0.3, &MotionSettings::default());
        assert_eq!(s.pose.skeletons[0].locals[0], car.scene.skeletons[0].bones[0].rest_local);
    }
}

#[test]
fn rest_check_is_the_rest_pose_with_a_report() {
    let h = humanoid();
    let s = sample(&h.scene, TestMotion::RestCheck, 1.234, &MotionSettings::default());
    assert_eq!(s.pose, ScenePose::rest(&h.scene));
    let checks = rest_pose_check(&h.scene);
    assert_eq!(checks.len(), 2);
    for c in &checks {
        assert!((c.degrees_below_horizontal - 30.0).abs() < 0.1, "{c:?}");
        assert_eq!(c.kind, RestKind::Other);
    }
    assert_eq!(s.notes.iter().filter(|n| n.contains("below horizontal")).count(), 2);
    for (target, kind) in [(ReferencePose::T, RestKind::TPose), (ReferencePose::A, RestKind::APose)] {
        let mut scene = h.scene.clone();
        for a in normalize_rest_pose(&h.scene, target).adjustments {
            scene.skeletons[a.skeleton].bones[a.bone].rest_local = a.rest_local;
        }
        assert!(rest_pose_check(&scene).iter().all(|c| c.kind == kind), "{target:?}");
    }
}

// ---------------------------------------------------------------- T/A normaliser

#[test]
fn normalizer_aligns_arm_chains_and_leaves_the_rest() {
    let h = humanoid();
    for (target, want_y) in [(ReferencePose::T, 0.0), (ReferencePose::A, -FRAC_PI_4.sin())] {
        let res = match target {
            ReferencePose::T => normalize_to_t_pose(&h.scene),
            ReferencePose::A => normalize_to_a_pose(&h.scene),
        };
        let arm_bones: Vec<usize> = h.arms.iter().flatten().copied().collect();
        assert!(!res.adjustments.is_empty());
        for a in &res.adjustments {
            assert!(arm_bones.contains(&a.bone), "only arm bones change: {}", a.bone);
            assert_eq!(a.skeleton_id, SK);
            assert_eq!(a.bone_id, h.scene.skeletons[0].bones[a.bone].id);
            let old = h.scene.skeletons[0].bones[a.bone].rest_local;
            assert_eq!((a.rest_local.t, a.rest_local.s), (old.t, old.s), "rotation only");
        }
        let mut scene = h.scene.clone();
        for a in &res.adjustments {
            scene.skeletons[0].bones[a.bone].rest_local = a.rest_local;
        }
        let w = scene.skeletons[0].world_rest_matrices();
        for (k, arm) in h.arms.iter().enumerate() {
            let lateral = if k == 0 { -1.0 } else { 1.0 };
            let want = [lateral * (1.0 - want_y * want_y).sqrt(), want_y, 0.0];
            for &b in arm {
                let d = normalize([w[b][4], w[b][5], w[b][6]]).unwrap();
                assert!(length(sub(d, want)) < 1e-9, "{target:?} bone {b}: {d:?} vs {want:?}");
            }
        }
        // Legs, spine, neck and digits keep their rest locals.
        for &b in h.legs.iter().chain(&h.others).chain(&h.digits) {
            assert!(res.adjustments.iter().all(|a| a.bone != b));
        }
        // Applying twice is a no-op.
        assert!(normalize_rest_pose(&scene, target).adjustments.is_empty(), "{target:?} idempotent");
    }
}

#[test]
fn normalizer_needs_sides_and_ignores_legs() {
    let mut h = humanoid();
    for &b in &h.arms[1] {
        h.scene.skeletons[0].bones[b].side = S::None;
    }
    let res = normalize_to_t_pose(&h.scene);
    assert!(res.adjustments.iter().all(|a| h.arms[0].contains(&a.bone)), "unlabelled arm skipped");
    assert!(res.notes.iter().any(|n| n.contains("no Left/Right side")));
    // Pure quadrupeds and role-less rigs have nothing to normalise.
    assert!(normalize_to_t_pose(&quadruped().scene).adjustments.is_empty());
    assert!(normalize_to_a_pose(&no_roles()).adjustments.is_empty());
    assert!(normalize_to_a_pose(&IrScene::default()).adjustments.is_empty());
}
