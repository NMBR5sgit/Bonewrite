//! Spring bone tests (ADR-0078): analytic droop, limits, frame-rate
//! independence, determinism, lag/overshoot/settle, steady motion, bake.

use crate::*;
use bw_ir::*;
use bw_math::{Trs, Vec3, dot, length, mat4_transform_point, normalize, quat_from_axis_angle, sub};
use bw_rig_engine::{ScenePose, sample_clip};

const SK: u32 = 7;

/// `b0` at the origin along +Y (0.5 m); `b1` (1 m) at its tail, turned to
/// point along +X, with a spring.
fn scene(spring: ConstraintKind) -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "k".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "b0", Trs::IDENTITY, 0.5));
    let turn = Trs { t: [0.0, 0.5, 0.0], r: quat_from_axis_angle([0.0, 0.0, 1.0], -std::f64::consts::FRAC_PI_2), s: [1.0; 3] };
    sk.bones.push(IrBone::new(1, 0, "b1", turn, 1.0));
    sk.recount_roots();
    let mut s = IrScene { skeletons: vec![sk], ..Default::default() };
    s.rig.constraints.push(IrConstraint { id: 1, name: "jiggle".into(), owner: BoneKey { skeleton: SK, bone: 1 }, enabled: true, influence: 1.0, kind: spring, properties: Default::default() });
    s
}

fn spring(stiffness: f64, damping: f64, gravity: Vec3) -> ConstraintKind {
    ConstraintKind::Spring { stiffness, damping, mass: 1.0, gravity, rotation_limit: None, translation_limit: None }
}

fn g() -> Vec3 {
    default_gravity()
}

/// Root translation keys.
fn moving(s: &mut IrScene, times: &[f32], positions: &[[f32; 3]]) {
    let values = positions.iter().flatten().copied().collect();
    let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: SK, bone_id: 0 }, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: times.to_vec(), values };
    s.animations.push(IrAnimationClip { name: "move".into(), channels: vec![ch] });
}

fn head_tail(s: &IrScene, p: &ScenePose, b: usize) -> (Vec3, Vec3) {
    let w = p.skeletons[0].world(&s.skeletons[0])[b];
    ([w[12], w[13], w[14]], mat4_transform_point(&w, [0.0, s.skeletons[0].bones[b].length, 0.0]))
}

/// Simulated pose at each of `times`, following clip 0 (or the rest pose).
fn run(s: &IrScene, times: &[f64]) -> Vec<ScenePose> {
    let mut sim = SpringSim::new(s);
    let mut pose_at = |t: f64| match s.animations.first() {
        Some(c) => animated_pose(s, c, t),
        None => ScenePose::rest(s),
    };
    times
        .iter()
        .map(|&t| {
            let mut p = pose_at(t);
            sim.advance(s, t, &mut pose_at, &mut p);
            p
        })
        .collect()
}

/// Angle of b1 below the horizontal.
fn droop(s: &IrScene, p: &ScenePose) -> f64 {
    let (h, t) = head_tail(s, p, 1);
    let d = normalize(sub(t, h)).unwrap();
    (-d[1]).asin()
}

#[test]
fn rest_droop_matches_the_static_balance() {
    // On a circle of radius L: k/m·L·sin θ = g·cos θ, so tan θ = m·g/(k·L).
    for k in [50.0, 100.0, 400.0] {
        let s = scene(spring(k, 1.0, g()));
        let p = run(&s, &[0.0, 2.0]);
        let want = (9.81 / k).atan();
        let got = droop(&s, &p[1]);
        assert!((got - want).abs() < 1e-4, "k {k}: droop {got} want {want}");
        // Already there at the first frame (pre-roll), also underdamped.
        assert!((droop(&s, &p[0]) - want).abs() < 1e-3, "k {k}: frame 0 droop {}", droop(&s, &p[0]));
        let loose = scene(spring(k, 0.1, g()));
        let first = run(&loose, &[0.0]);
        assert!((droop(&loose, &first[0]) - want).abs() < 1e-3, "k {k} ζ 0.1: frame 0 droop {}", droop(&loose, &first[0]));
        let (h, t) = head_tail(&s, &p[1], 1);
        assert!((length(sub(t, h)) - 1.0).abs() < 1e-9, "length kept");
        assert_eq!(head_tail(&s, &p[1], 0), head_tail(&s, &ScenePose::rest(&s), 0), "parent untouched");
    }
}

#[test]
fn rotation_limit_caps_the_swing() {
    let mut kind = spring(50.0, 1.0, g());
    if let ConstraintKind::Spring { rotation_limit, .. } = &mut kind {
        *rotation_limit = Some(0.05);
    }
    let s = scene(kind);
    let p = run(&s, &[0.0, 1.0]);
    assert!((droop(&s, &p[1]) - 0.05).abs() < 1e-9, "droop {}", droop(&s, &p[1]));
}

#[test]
fn translation_limit_lets_the_head_sag_within_it() {
    let mut kind = spring(100.0, 1.0, g());
    if let ConstraintKind::Spring { translation_limit, .. } = &mut kind {
        *translation_limit = Some(0.02);
    }
    let s = scene(kind);
    let p = run(&s, &[0.0, 2.0]);
    let (h, _) = head_tail(&s, &p[1], 1);
    // Free fall balance is 0.0981 m; the limit holds it at 0.02.
    assert!((h[1] - (0.5 - 0.02)).abs() < 1e-9 && h[0].abs() < 1e-9, "head {h:?}");
}

/// A root that moves 1 m along Z in 0.5 s, then holds.
fn lunge(k: f64, damping: f64) -> IrScene {
    let mut s = scene(spring(k, damping, [0.0; 3]));
    moving(&mut s, &[0.0, 0.5, 4.0], &[[0.0; 3], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]]);
    s
}

#[test]
fn a_stop_makes_the_bone_lag_overshoot_and_settle() {
    let s = lunge(100.0, 0.2);
    let times: Vec<f64> = (0..=120).map(|k| k as f64 / 30.0).collect();
    let poses = run(&s, &times);
    let tail_z = |i: usize| head_tail(&s, &poses[i], 1).1[2];
    let target_z = |i: usize| head_tail(&s, &animated_pose(&s, &s.animations[0], times[i]), 1).1[2];
    assert!(tail_z(6) < target_z(6) - 0.01, "lags while the root moves: {} vs {}", tail_z(6), target_z(6));
    let peak = (15..60).map(tail_z).fold(f64::MIN, f64::max);
    assert!(peak > 1.0 + 0.05, "overshoots after the stop: peak {peak}");
    assert!((tail_z(120) - 1.0).abs() < 1e-3, "settles: {}", tail_z(120));
}

#[test]
fn critical_damping_swings_past_once_and_does_not_bounce_back() {
    // The mass keeps its momentum when the root stops: critically damped
    // from velocity V it swings V/(ω·e) past (2/(10·e) = 0.074 m, a bit
    // less on the arc), then returns without crossing back.
    let s = lunge(100.0, 1.0);
    let times: Vec<f64> = (0..=240).map(|k| k as f64 / 60.0).collect();
    let z: Vec<f64> = run(&s, &times).iter().map(|p| head_tail(&s, p, 1).1[2]).collect();
    let (peak_at, peak) = z.iter().copied().enumerate().fold((0, f64::MIN), |a, (i, v)| if v > a.1 { (i, v) } else { a });
    assert!((peak - 1.0 - 2.0 / (10.0 * std::f64::consts::E)).abs() < 0.01, "peak {peak}");
    assert!(z[peak_at..].iter().all(|v| *v >= 1.0 - 1e-6), "bounced back below the target");
    // Monotonic until settled (the discrete step is critical to ~1e-8 m).
    let rise = z[peak_at..].windows(2).enumerate().find(|(_, w)| w[0] > 1.0 + 1e-6 && w[1] > w[0]);
    assert!(rise.is_none(), "returns monotonically: peak at {peak_at}, rise {rise:?}");
}

#[test]
fn steady_motion_causes_no_lag() {
    let mut s = scene(spring(100.0, 1.0, [0.0; 3]));
    moving(&mut s, &[0.0, 10.0], &[[0.0; 3], [0.0, 0.0, 10.0]]);
    let poses = run(&s, &[0.0, 4.0]);
    let z = head_tail(&s, &poses[1], 1).1[2];
    assert!((z - 4.0).abs() < 1e-5, "tail z {z} at 4 s");
}

#[test]
fn frame_rate_does_not_change_the_motion() {
    let s = lunge(100.0, 0.2);
    let at = |fps: f64| {
        let n = (3.0 * fps) as usize;
        let times: Vec<f64> = (0..=n).map(|k| k as f64 / fps).collect();
        let poses = run(&s, &times);
        times.into_iter().zip(poses).collect::<Vec<_>>()
    };
    let slow = at(24.0);
    let fast = at(120.0);
    let mut compared = 0;
    for (t, p) in &slow {
        let (_, q) = fast.iter().find(|(u, _)| (u - t).abs() < 1e-9).expect("120 fps hits every 24 fps frame");
        let (a, b) = (head_tail(&s, p, 1).1, head_tail(&s, q, 1).1);
        assert!(length(sub(a, b)) < 1e-9, "t {t}: {a:?} vs {b:?}");
        compared += 1;
    }
    assert_eq!(compared, 73);
}

#[test]
fn runs_are_bit_identical() {
    let s = lunge(100.0, 0.2);
    let times: Vec<f64> = (0..=60).map(|k| k as f64 / 30.0).collect();
    assert_eq!(run(&s, &times), run(&s, &times));
}

#[test]
fn jumping_back_starts_over() {
    let s = lunge(100.0, 0.2);
    let fresh = run(&s, &[0.2]);
    let mut sim = SpringSim::new(&s);
    let mut pose_at = |t: f64| animated_pose(&s, &s.animations[0], t);
    for t in [0.0, 0.5, 1.0, 0.2] {
        let mut p = pose_at(t);
        sim.advance(&s, t, &mut pose_at, &mut p);
        if t == 0.2 {
            assert_eq!(p, fresh[0]);
        }
    }
}

#[test]
fn disabled_or_zero_influence_springs_do_nothing() {
    for (enabled, influence) in [(false, 1.0), (true, 0.0)] {
        let mut s = scene(spring(100.0, 0.3, g()));
        s.rig.constraints[0].enabled = enabled;
        s.rig.constraints[0].influence = influence;
        assert!(SpringSim::new(&s).is_empty());
        assert_eq!(run(&s, &[1.0])[0], ScenePose::rest(&s));
    }
}

#[test]
fn very_stiff_or_heavily_damped_springs_stay_finite() {
    for (k, z) in [(1e12, 0.0), (100.0, 1e6), (1e-9, 0.0)] {
        let s = lunge(k, z);
        let times: Vec<f64> = (0..=60).map(|k| k as f64 / 30.0).collect();
        for p in run(&s, &times) {
            let (h, t) = head_tail(&s, &p, 1);
            assert!(h.iter().chain(&t).all(|v| v.is_finite()), "k {k} z {z}");
            assert!((length(sub(t, h)) - 1.0).abs() < 1e-9);
        }
    }
}

#[test]
fn the_static_solver_skips_springs() {
    let s = scene(spring(100.0, 0.3, g()));
    let mut p = ScenePose::rest(&s);
    let st = bw_rig_engine::apply_constraints(&s, &mut p);
    assert_eq!((st.dynamic, st.applied), (1, 0));
    assert_eq!(p, ScenePose::rest(&s));
}

#[test]
fn validation_reports_bad_spring_settings() {
    let mut kind = spring(0.0, -1.0, [f64::NAN, 0.0, 0.0]);
    if let ConstraintKind::Spring { mass, rotation_limit, .. } = &mut kind {
        *mass = 0.0;
        *rotation_limit = Some(-1.0);
    }
    let mut s = scene(kind);
    let codes: Vec<_> = validate(&s).into_iter().filter(|i| i.code == "CONSTRAINT_SPRING_INVALID").collect();
    assert_eq!(codes.len(), 5, "{codes:?}");
    s.rig.constraints[0].kind = spring(100.0, 0.3, g());
    let mut twin = s.rig.constraints[0].clone();
    twin.id = 2;
    s.rig.constraints.push(twin);
    assert!(validate(&s).iter().any(|i| i.code == "CONSTRAINT_SPRING_DUPLICATE"));
    assert!(!validate(&s).iter().any(|i| i.code == "CONSTRAINT_SPRING_INVALID"));
}

#[test]
fn a_spring_round_trips_through_json_with_defaults() {
    let s = scene(spring(100.0, 0.3, g()));
    let json = serde_json::to_value(&s.rig.constraints[0].kind).unwrap();
    assert_eq!(json["type"], "spring");
    assert!(json.get("rotation_limit").is_none(), "absent limits are not written");
    let back: ConstraintKind = serde_json::from_value(serde_json::json!({ "type": "spring" })).unwrap();
    assert_eq!(back, spring(DEFAULT_SPRING_STIFFNESS, DEFAULT_SPRING_DAMPING, g()));
}

#[test]
fn baking_keys_the_simulated_motion() {
    let s = lunge(100.0, 0.2);
    let bake = bake_springs_clip(&s, 0, 30.0).unwrap();
    assert!(!bake.looped);
    assert_eq!((bake.bones, bake.keys), (1, 121));
    let rot: Vec<_> = bake.clip.channels.iter().filter(|c| c.path == AnimPath::Rotation && c.target == AnimTarget::Bone { skeleton: SK, bone_id: 1 }).collect();
    assert_eq!(rot.len(), 1);
    // The baked clip without springs plays what the simulation showed.
    let mut plain = s.clone();
    strip_springs(&mut plain);
    let times: Vec<f64> = (0..=120).map(|k| k as f64 / 30.0).collect();
    let sim = run(&s, &times);
    for (t, p) in times.iter().zip(&sim) {
        let baked = sample_clip(&plain, &bake.clip, *t as f32).pose;
        let (a, b) = (head_tail(&s, p, 1).1, head_tail(&plain, &baked, 1).1);
        assert!(length(sub(a, b)) < 1e-5, "t {t}: {a:?} vs {b:?}");
    }
}

#[test]
fn a_looping_clip_is_baked_on_its_second_pass() {
    let mut s = scene(spring(100.0, 0.2, [0.0; 3]));
    moving(&mut s, &[0.0, 0.5, 1.0], &[[0.0; 3], [0.0, 0.0, 1.0], [0.0; 3]]);
    assert!(is_loop(&s, &s.animations[0]));
    let bake = bake_springs_clip(&s, 0, 30.0).unwrap();
    assert!(bake.looped);
    let ch = bake.clip.channels.iter().find(|c| c.path == AnimPath::Rotation).unwrap();
    let (first, last) = (&ch.values[..4], &ch.values[ch.values.len() - 4..]);
    let d: f32 = first.iter().zip(last).map(|(a, b)| a * b).sum::<f32>().abs();
    // Second pass: entering state is close to the leaving state.
    assert!(d > 1.0 - 1e-3, "loop seam {first:?} vs {last:?}");
}

/// A mocap loop that ends a hair off its start still loops (her
/// jumping_jack: 0.9 mm of 1.9 m), relative to the skeleton's size; one
/// that ends visibly elsewhere does not.
#[test]
fn a_loop_may_close_within_a_thousandth_of_the_skeleton() {
    for size in [0.5f32, 5.0] {
        let near_end = |off: f32| {
            let mut s = scene(spring(100.0, 0.2, [0.0; 3]));
            s.skeletons[0].bones[1].rest_local.t = [0.0, f64::from(size), 0.0];
            moving(&mut s, &[0.0, 0.5, 1.0], &[[0.0; 3], [0.0, 0.0, size], [off * size, 0.0, 0.0]]);
            is_loop(&s, &s.animations[0])
        };
        assert!(near_end(0.0), "size {size}: exact");
        assert!(near_end(0.0004), "size {size}: 0.04 % off still loops");
        assert!(!near_end(0.01), "size {size}: 1 % off is not a loop");
    }
}

#[test]
fn bake_springs_replaces_clips_and_removes_the_springs() {
    let mut s = lunge(100.0, 0.2);
    let bakes = bake_springs(&mut s, 30.0).unwrap();
    assert_eq!(bakes.len(), 1);
    assert!(s.rig.constraints.is_empty());
    assert!(s.animations[0].channels.iter().any(|c| c.target == AnimTarget::Bone { skeleton: SK, bone_id: 1 }));
    assert!(validate(&s).iter().all(|i| i.level != IssueLevel::Error), "{:?}", validate(&s));
}

#[test]
fn children_follow_their_simulated_parent() {
    let mut s = scene(spring(100.0, 1.0, g()));
    let mut child = IrBone::new(2, 1, "b2", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 0.5);
    child.parent_index = 1;
    s.skeletons[0].bones.push(child);
    let p = run(&s, &[1.0]);
    let (_, tail1) = head_tail(&s, &p[0], 1);
    let (head2, tail2) = head_tail(&s, &p[0], 2);
    assert!(length(sub(tail1, head2)) < 1e-9, "child sits at the drooped tail");
    let d = normalize(sub(tail2, head2)).unwrap();
    assert!(dot(d, [1.0, 0.0, 0.0]) < 0.999, "and droops with it");
}
