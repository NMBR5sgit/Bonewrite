//! Foot locking (ADR-0071): a synthetic walk whose stance feet slide a known
//! amount, contact detection with hysteresis, and the retarget integration.

use crate::foot_lock::*;
use crate::retarget::{RetargetOptions, retarget_clip};
use crate::{Pose, sample_clip};
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrScene, IrSkeleton};
use bw_math::{Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, dot, length, quat_from_axis_angle, scale, sub};

const FPS: f64 = 60.0;
const SECONDS: f64 = 2.0;
/// Hip speed (m/s), hip height, thigh and shin lengths, ankle height.
const V: f64 = 0.8;
const HIP_Y: f64 = 0.86;
const L1: f64 = 0.42;
const L2: f64 = 0.42;
const ANKLE: f64 = 0.08;
/// How far a stance foot slides (m) and the stance share of a cycle.
const SLIDE: f64 = 0.05;
const STANCE: f64 = 0.6;

/// Hips at 0.92 m, two straight legs (x = +-0.1) with feet and toes; the
/// toes are on y = 0. Names follow Blender (`thigh.L`), so the chains are
/// found through the naming-convention aliases.
fn walker() -> IrScene {
    let at = |t: Vec3| Trs { t, ..Trs::IDENTITY };
    let mut bones = vec![IrBone::new(0, -1, "hips", at([0.0, L1 + L2 + ANKLE, 0.0]), 0.1)];
    for (k, (side, x)) in [("L", 0.1), ("R", -0.1)].into_iter().enumerate() {
        let b = 1 + 4 * k as u32;
        bones.push(IrBone::new(b, 0, format!("thigh.{side}"), at([x, 0.0, 0.0]), L1));
        bones.push(IrBone::new(b + 1, b as i32, format!("shin.{side}"), at([0.0, -L1, 0.0]), L2));
        bones.push(IrBone::new(b + 2, b as i32 + 1, format!("foot.{side}"), at([0.0, -L2, 0.0]), 0.13));
        bones.push(IrBone::new(b + 3, b as i32 + 2, format!("toe.{side}"), at([0.0, -ANKLE, 0.1]), 0.0));
    }
    let mut sk = IrSkeleton { id: 0, name: "walker".into(), bones, root_count: 0 };
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..IrScene::default() }
}

fn rx(a: f64) -> Quat {
    quat_from_axis_angle([1.0, 0.0, 0.0], a)
}

fn times() -> Vec<f32> {
    (0..=(SECONDS * FPS) as usize).map(|k| (k as f64 / FPS) as f32).collect()
}

/// Phase of leg `leg` (0 = left, 1 = right, half a cycle later) at `t`:
/// (cycle, fraction of the cycle).
fn phase(leg: usize, t: f64) -> (f64, f64) {
    let x = t + 0.5 * leg as f64;
    (x.floor(), x - x.floor())
}

fn stance(leg: usize, t: f64) -> bool {
    phase(leg, t).1 < STANCE
}

/// Where the ankle of `leg` is at `t`: planted at `plant(c)`, sliding
/// `SLIDE` forward over the stance, then a swing to the next plant.
fn ankle(leg: usize, t: f64) -> Vec3 {
    let (c, s) = phase(leg, t);
    let x = if leg == 0 { 0.1 } else { -0.1 };
    let plant = |c: f64| V * (c - 0.5 * leg as f64) + 0.215;
    if s < STANCE {
        [x, ANKLE, plant(c) + SLIDE * s / STANCE]
    } else {
        let u = (s - STANCE) / (1.0 - STANCE);
        let (a, b) = (plant(c) + SLIDE, plant(c + 1.0));
        [x, ANKLE + 0.1 * (std::f64::consts::PI * u).sin(), a + (b - a) * (1.0 - (std::f64::consts::PI * u).cos()) / 2.0]
    }
}

/// The walk: hips at constant height moving +Z, legs solved analytically
/// in their sagittal plane with the knees bent forward, feet kept level.
fn walk_clip() -> IrAnimationClip {
    let ts = times();
    let mut hips = Vec::new();
    let mut rot: Vec<Vec<f32>> = vec![Vec::new(); 9];
    for &t in &ts {
        let t = t as f64;
        let hz = V * t;
        hips.extend([0.0, HIP_Y, hz].map(|x| x as f32));
        for leg in 0..2 {
            let a = ankle(leg, t);
            let (dy, dz) = (HIP_Y - a[1], a[2] - hz);
            let d = (dy * dy + dz * dz).sqrt();
            let beta = ((L1 * L1 + d * d - L2 * L2) / (2.0 * L1 * d)).clamp(-1.0, 1.0).acos();
            let phi1 = dz.atan2(dy) + beta;
            let (ky, kz) = (HIP_Y - L1 * phi1.cos(), hz + L1 * phi1.sin());
            let phi2 = (a[2] - kz).atan2(ky - a[1]);
            let b = 1 + 4 * leg;
            for (i, q) in [rx(-phi1), rx(phi1 - phi2), rx(phi2)].into_iter().enumerate() {
                rot[b + i].extend(q.map(|x| x as f32));
            }
        }
    }
    let ch = |bone: u32, path: AnimPath, values: Vec<f32>| IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id: bone },
        path,
        interpolation: Interpolation::Linear,
        times: ts.clone(),
        values,
    };
    let mut channels = vec![ch(0, AnimPath::Translation, hips)];
    for b in [1, 2, 3, 5, 6, 7] {
        channels.push(ch(b, AnimPath::Rotation, std::mem::take(&mut rot[b as usize])));
    }
    IrAnimationClip { name: "walk".into(), channels }
}

fn world(sc: &IrScene, clip: &IrAnimationClip, t: f32) -> Vec<Mat4> {
    Pose { locals: sample_clip(sc, clip, t).pose.skeletons[0].locals.clone() }.world(&sc.skeletons[0])
}

fn head(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn on() -> FootLockOptions {
    FootLockOptions { enabled: true, ..FootLockOptions::default() }
}

fn rot_bits(clip: &IrAnimationClip, bone: u32, f: usize) -> Vec<u32> {
    let c = clip.channels.iter().find(|c| c.target == AnimTarget::Bone { skeleton: 0, bone_id: bone } && c.path == AnimPath::Rotation).unwrap();
    c.values[4 * f..4 * f + 4].iter().map(|v| v.to_bits()).collect()
}

#[test]
fn the_synthetic_walk_is_what_it_claims() {
    // The analytic legs put the ankles where `ankle` says (f32 keys).
    let (sc, clip) = (walker(), walk_clip());
    for (f, &t) in times().iter().enumerate().step_by(7) {
        let w = world(&sc, &clip, t);
        for leg in 0..2 {
            let p = head(&w[3 + 4 * leg]);
            assert!(length(sub(p, ankle(leg, t as f64))) < 1e-5, "key {f}, leg {leg}: {p:?} vs {:?}", ankle(leg, t as f64));
            assert!(Trs::from_mat4(&w[3 + 4 * leg]).0.r.iter().zip(QUAT_IDENTITY).map(|(a, b)| a * b).sum::<f64>().abs() > 1.0 - 1e-6, "level foot");
        }
    }
}

#[test]
fn stance_feet_are_pinned_and_swings_are_untouched() {
    let (sc, clip) = (walker(), walk_clip());
    let ts = times();
    let out = lock_contacts(&sc, 0, &clip, &on()).unwrap();
    let r = &out.report;
    assert!(r.ground.abs() < 1e-12 && !r.ground_given && r.keys == ts.len(), "{r:?}");
    assert_eq!(r.effectors.len(), 2);
    // Left: stances from 0 s and 1 s (the touchdown at 2 s is one key long
    // and dropped). Right: the end of a stance at 0 s, then 0.5 s and 1.5 s.
    assert_eq!(r.effectors.iter().map(|e| e.contacts.len()).collect::<Vec<_>>(), [2, 3], "{r:?}");
    for (leg, e) in r.effectors.iter().enumerate() {
        assert_eq!(e.chain, [format!("thigh.{}", ["L", "R"][leg]), format!("shin.{}", ["L", "R"][leg]), format!("foot.{}", ["L", "R"][leg])]);
        assert!((e.reach - (L1 + L2)).abs() < 1e-12);
        assert_eq!((e.skipped.as_deref(), e.clamped_frames, e.failed_frames), (None, 0, 0));
        // The input slides the full 5 cm (plus a little of the swing the
        // contact spans); the output does not move.
        assert!(e.slide_before > 0.8 * SLIDE && e.slide_before < 0.07, "{e:?}");
        assert!(e.slide_after <= 1e-4, "{e:?}");
        // Centred lock: about half the slide plus the swing keys the
        // contact spans past the stance.
        assert!(e.max_correction > 0.01 && e.max_correction < 0.07, "{e:?}");

        let frames: Vec<(usize, usize)> =
            e.contacts.iter().map(|(a, b)| (ts.iter().position(|t| t == a).unwrap(), ts.iter().position(|t| t == b).unwrap())).collect();
        let in_contact = |f: usize| frames.iter().any(|&(a, b)| (a..=b).contains(&f));
        // Every true stance key is in a contact (but the lone touchdown at
        // the end), and a contact runs at most 3 keys past a true stance.
        for (f, &t) in ts.iter().enumerate() {
            if stance(leg, t as f64) && f + 1 < ts.len() {
                assert!(in_contact(f), "leg {leg}: stance key {f} not in a contact {frames:?}");
            }
            if in_contact(f) {
                assert!((f.saturating_sub(3)..=(f + 3).min(ts.len() - 1)).any(|g| stance(leg, ts[g] as f64)), "leg {leg}: key {f} is no stance");
            }
        }
        let foot = 3 + 4 * leg;
        for &(a, b) in &frames {
            let p0 = head(&world(&sc, &out.clip, ts[a])[foot]);
            let before = (a..=b).map(|f| length(sub(head(&world(&sc, &clip, ts[f])[foot]), head(&world(&sc, &clip, ts[a])[foot])))).fold(0.0, f64::max);
            assert!(before > 0.005, "the input slides: {before}");
            for (f, &t) in ts.iter().enumerate().take(b + 1).skip(a) {
                let w = world(&sc, &out.clip, t);
                // Pinned, level, and the knee stays in the leg's plane, bent
                // forward like the motion's.
                assert!(length(sub(head(&w[foot]), p0)) <= 1e-4, "leg {leg} key {f}: drift {}", length(sub(head(&w[foot]), p0)));
                let q = Trs::from_mat4(&w[foot]).0.r;
                assert!(q.iter().zip(QUAT_IDENTITY).map(|(a, b)| a * b).sum::<f64>().abs() > 1.0 - 1e-6, "foot stays level: {q:?}");
                let (hip, knee, ank) = (head(&w[foot - 2]), head(&w[foot - 1]), head(&w[foot]));
                assert!((knee[0] - hip[0]).abs() < 1e-6, "knee off the leg plane: {knee:?}");
                let axis = sub(ank, hip);
                let off = sub(sub(knee, hip), scale(axis, dot(sub(knee, hip), axis) / dot(axis, axis)));
                assert!(off[2] > 0.0, "knee bends forward: {off:?}");
            }
        }
        // Keys more than the blend away from every contact are bit-identical.
        let blend = FootLockOptions::default().blend_frames as usize;
        for f in 0..ts.len() {
            if frames.iter().all(|&(a, b)| f + blend < a || f > b + blend) {
                for bone in [1, 2, 3].map(|k| (k + 4 * leg) as u32) {
                    assert_eq!(rot_bits(&clip, bone, f), rot_bits(&out.clip, bone, f), "leg {leg}, bone {bone}, key {f}");
                }
            }
        }
    }
    // The hips are not moved, nothing else is added.
    assert_eq!(out.clip.channels.len(), clip.channels.len());
    assert_eq!(out.clip.channels[0], clip.channels[0]);
    // No pop: the blend spreads the correction over several keys, so the
    // largest key-to-key change of a foot's step (its second difference)
    // stays a fraction of the correction, while without a blend the foot
    // jumps by most of it in one key.
    let jerk = |c: &IrAnimationClip, foot: usize| {
        let p: Vec<Vec3> = ts.iter().map(|&t| head(&world(&sc, c, t)[foot])).collect();
        p.windows(3).map(|w| length(sub(sub(w[2], w[1]), sub(w[1], w[0])))).fold(0.0, f64::max)
    };
    let hard = lock_contacts(&sc, 0, &clip, &FootLockOptions { blend_frames: 0, ..on() }).unwrap();
    for (leg, foot) in [(0, 3), (1, 7)] {
        let (motion, blended, popped) = (jerk(&clip, foot), jerk(&out.clip, foot), jerk(&hard.clip, foot));
        let corr = r.effectors[leg].max_correction;
        assert!(blended <= motion + 0.4 * corr, "foot {foot}: {blended} vs motion {motion}, correction {corr}");
        assert!(popped >= 0.6 * corr && popped > 1.5 * blended, "foot {foot}: without a blend {popped}, with {blended}");
    }
    // Deterministic.
    assert_eq!(lock_contacts(&sc, 0, &clip, &on()).unwrap(), out);
}

#[test]
fn off_leaves_the_clip_alone_and_options_are_checked() {
    let (sc, clip) = (walker(), walk_clip());
    let out = lock_contacts(&sc, 0, &clip, &FootLockOptions::default()).unwrap();
    assert_eq!((&out.clip, out.changed.len()), (&clip, 0));
    for bad in [
        FootLockOptions { height: 0.0, ..on() },
        FootLockOptions { speed: f64::NAN, ..on() },
        FootLockOptions { release: 0.5, ..on() },
        FootLockOptions { min_contact: -1.0, ..on() },
        FootLockOptions { blend_frames: MAX_BLEND_FRAMES + 1, ..on() },
        FootLockOptions { effectors: vec![Effector::LeftFoot, Effector::LeftFoot], ..on() },
        FootLockOptions { effectors: Vec::new(), ..on() },
        FootLockOptions { ground: Some(f64::INFINITY), ..on() },
    ] {
        assert_eq!(lock_contacts(&sc, 0, &clip, &bad).unwrap_err().code, "RETARGET_OPTION_INVALID", "{bad:?}");
    }
    // Hands this skeleton lacks are reported, not guessed; a given ground
    // 30 cm under the feet finds no contact.
    let out = lock_contacts(&sc, 0, &clip, &FootLockOptions { effectors: vec![Effector::LeftHand, Effector::RightFoot], ..on() }).unwrap();
    assert!(out.report.effectors[0].skipped.as_deref().unwrap().contains("leftHand"), "{:?}", out.report.effectors[0]);
    assert_eq!(out.report.effectors[1].contacts.len(), 3);
    let low = lock_contacts(&sc, 0, &clip, &FootLockOptions { ground: Some(-0.3), ..on() }).unwrap();
    assert!(low.report.ground_given && low.report.contacts() == 0 && low.clip == clip, "{:?}", low.report);
    for e in Effector::ALL {
        assert_eq!(Effector::from_id(e.id()), Some(e));
    }
}

#[test]
fn hysteresis_and_minimum_duration_stop_flicker() {
    let ts: Vec<f32> = (0..=60).map(|k| (k as f64 / 60.0) as f32).collect();
    // A still foot whose height jitters across the 4.2 cm threshold
    // (1.5 / 5.5 cm), always under the 8.4 cm release.
    let noisy: Vec<Vec3> = (0..ts.len()).map(|f| [0.0, if f % 2 == 0 { 0.015 } else { 0.055 }, 0.0]).collect();
    let th = ContactThresholds { height: 0.042, speed: 0.42, release: 2.0, min_contact: 0.1 };
    assert_eq!(detect_contacts(&ts, &noisy, 0.0, &th), [(0, 60)]);
    let none = ContactThresholds { release: 1.0, min_contact: 0.0, ..th };
    assert_eq!(detect_contacts(&ts, &noisy, 0.0, &none).len(), 31, "without hysteresis it flickers every key");
    assert!(detect_contacts(&ts, &noisy, 0.0, &ContactThresholds { min_contact: 0.1, ..none }).is_empty(), "single keys are too short");

    // A swing that grazes the ground for three keys (1/30 s) is no contact;
    // a slow foot is not in contact either.
    let graze: Vec<Vec3> = (0..ts.len()).map(|f| [0.0, if (30..33).contains(&f) { 0.0 } else { 0.2 }, 0.0]).collect();
    assert!(detect_contacts(&ts, &graze, 0.0, &th).is_empty());
    let sliding: Vec<Vec3> = (0..ts.len()).map(|f| [0.0, 0.0, f as f64 / 60.0]).collect();
    assert!(detect_contacts(&ts, &sliding, 0.0, &th).is_empty(), "1 m/s is faster than 0.42 m/s");
    assert_eq!(detect_contacts(&ts, &sliding, 0.0, &ContactThresholds { speed: 1.5, ..th }), [(0, 60)]);
    let v = horizontal_speeds(&ts, &sliding);
    assert!(v.iter().all(|s| (s - 1.0).abs() < 1e-4), "{v:?}");
    assert_eq!(horizontal_speeds(&ts[..1], &sliding[..1]), [0.0]);
}

#[test]
fn retarget_locks_feet_and_keeps_ik_controls_on_the_chain() {
    use bw_ir::{BoneKey, ConstraintKind, IrConstraint, Target};
    let src = walker();
    let clip = walk_clip();
    // Same skeleton with longer shins and a free IK control on the left leg.
    let mut tgt = walker();
    let sk = &mut tgt.skeletons[0];
    sk.bones[0].rest_local.t[1] += 0.06;
    for b in [3, 7] {
        sk.bones[b].rest_local.t[1] -= 0.06;
    }
    let id = sk.bones.len() as u32;
    let mut ik = IrBone::new(id, -1, "ik_foot.L", Trs { t: [0.1, ANKLE, 0.0], ..Trs::IDENTITY }, 0.1);
    ik.deform = false;
    sk.bones.push(ik);
    sk.recount_roots();
    tgt.rig.constraints.push(IrConstraint {
        id: 0,
        name: "leg_ik".into(),
        owner: BoneKey { skeleton: 0, bone: 2 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: 0, bone: id }, pole: None },
        properties: Default::default(),
    });
    let off = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert!(off.report.foot_lock.is_none());
    let opts = RetargetOptions { foot_lock: on(), ..RetargetOptions::default() };
    let out = retarget_clip(&src, &clip, &tgt, &opts).unwrap();
    let fl = out.report.foot_lock.clone().expect("foot lock report");
    assert_eq!(fl.contacts(), 5, "{fl:?}");
    assert_eq!(out.report.ik_followers, ["ik_foot.L"]);
    for e in &fl.effectors {
        assert!(e.slide_before > 0.005 && e.slide_after <= 1e-4, "{e:?}");
    }
    let ts = times();
    // At every key the IK solve keeps the locked leg (the control follows).
    for (f, &t) in ts.iter().enumerate().step_by(5) {
        let mut pose = sample_clip(&tgt, &out.clip, t).pose;
        let before = Pose { locals: pose.skeletons[0].locals.clone() }.world(&tgt.skeletons[0]);
        crate::apply_constraints(&tgt, &mut pose);
        let after = Pose { locals: pose.skeletons[0].locals.clone() }.world(&tgt.skeletons[0]);
        let d = length(sub(head(&before[3]), head(&after[3])));
        assert!(d < 1e-5, "key {f}: IK moved the locked foot by {d}");
    }
    assert_eq!(retarget_clip(&src, &clip, &tgt, &opts).unwrap(), out, "deterministic");
    let bad = RetargetOptions { foot_lock: FootLockOptions { height: -1.0, ..on() }, ..RetargetOptions::default() };
    assert_eq!(retarget_clip(&src, &clip, &tgt, &bad).unwrap_err().code, "RETARGET_OPTION_INVALID");
}
