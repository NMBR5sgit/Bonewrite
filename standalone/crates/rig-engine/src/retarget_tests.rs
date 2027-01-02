//! Retargeting and resampling (ADR-0055).

use crate::retarget::*;
use crate::{Pose, sample_clip};
use bw_ir::{AnimPath, AnimTarget, BoneSide, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrScene, IrSkeleton};
use bw_math::{QUAT_IDENTITY, Quat, Trs, Vec3, length, quat_from_axis_angle, quat_rotate, sub};
use std::collections::BTreeMap;

const HUMANOID: [&str; 7] = ["hips", "spine", "leftUpperArm", "leftLowerArm", "leftUpperLeg", "leftLowerLeg", "leftFoot"];
const BLENDER: [&str; 7] = ["hips", "spine", "upperarm.L", "lowerarm.L", "thigh.L", "shin.L", "foot.L"];
const MIXAMO: [&str; 7] = ["Hips", "Spine", "LeftArm", "LeftForeArm", "LeftUpLeg", "LeftLeg", "LeftFoot"];

fn rz(deg: f64) -> Quat {
    quat_from_axis_angle([0.0, 0.0, 1.0], deg.to_radians())
}

/// Hips at 1 x `s` above the foot (at y = 0), a spine, a left arm along +X
/// (the upper arm's rest rotation is `arm_rest`) and a left leg.
fn rig(names: [&str; 7], humanoid: bool, s: f64, arm_rest: Quat) -> IrSkeleton {
    let at = |v: Vec3| Trs { t: v.map(|x| x * s), ..Trs::IDENTITY };
    let mut bones = vec![
        IrBone::new(0, -1, names[0], at([0.0, 1.0, 0.0]), 0.2 * s),
        IrBone::new(1, 0, names[1], at([0.0, 0.2, 0.0]), 0.2 * s),
        IrBone::new(2, 1, names[2], Trs { r: arm_rest, ..at([0.2, 0.2, 0.0]) }, 0.3 * s),
        IrBone::new(3, 2, names[3], at([0.3, 0.0, 0.0]), 0.3 * s),
        IrBone::new(4, 0, names[4], at([0.1, -0.1, 0.0]), 0.45 * s),
        IrBone::new(5, 4, names[5], at([0.0, -0.45, 0.0]), 0.45 * s),
        IrBone::new(6, 5, names[6], at([0.0, -0.45, 0.0]), 0.1 * s),
    ];
    if humanoid {
        for (b, h) in bones.iter_mut().zip(HUMANOID) {
            b.standard_map.insert("humanoid".into(), h.into());
        }
    }
    let mut sk = IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    sk
}

fn scene(sk: IrSkeleton, unit: f64) -> IrScene {
    IrScene { unit_scale_meters: unit, skeletons: vec![sk], ..IrScene::default() }
}

fn ch(bone: u32, path: AnimPath, interpolation: Interpolation, times: &[f32], values: &[f32]) -> IrAnimChannel {
    IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: bone }, path, interpolation, times: times.to_vec(), values: values.to_vec() }
}

fn rot_keys(qs: &[Quat]) -> Vec<f32> {
    qs.iter().flat_map(|q| q.map(|x| x as f32)).collect()
}

/// Hips walk +1 along X, the spine and the upper arm turn.
fn walk(s: f64) -> IrAnimationClip {
    let s = s as f32;
    IrAnimationClip {
        name: "walk".into(),
        channels: vec![
            ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 0.5, 1.0], &[0.0, s, 0.0, 0.5 * s, 1.02 * s, 0.0, s, s, 0.0]),
            ch(1, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, quat_from_axis_angle([0.0, 1.0, 0.0], 0.4)])),
            ch(2, AnimPath::Rotation, Interpolation::Linear, &[0.0, 0.5, 1.0], &rot_keys(&[QUAT_IDENTITY, rz(30.0), rz(-20.0)])),
        ],
    }
}

fn world_pos(sc: &IrScene, clip: &IrAnimationClip, t: f32) -> Vec<Vec3> {
    let p = sample_clip(sc, clip, t).pose.skeletons[0].clone();
    Pose { locals: p.locals }.world(&sc.skeletons[0]).iter().map(|m| [m[12], m[13], m[14]]).collect()
}

fn locals(sc: &IrScene, clip: &IrAnimationClip, t: f32) -> Vec<Trs> {
    sample_clip(sc, clip, t).pose.skeletons[0].locals.clone()
}

fn same_rot(a: Quat, b: Quat, tol: f64) -> bool {
    a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>().abs() > 1.0 - tol
}

fn close(a: Vec3, b: Vec3, tol: f64) -> bool {
    length(sub(a, b)) < tol
}

fn dir(p: &[Vec3], from: usize, to: usize) -> Vec3 {
    let d = sub(p[to], p[from]);
    let l = length(d);
    d.map(|x| x / l)
}

#[test]
fn namespace_and_side_rules() {
    assert_eq!(strip_namespace("mixamorig:LeftArm"), "LeftArm");
    assert_eq!(strip_namespace("Armature|Hips"), "Hips");
    assert_eq!(strip_namespace("a:b|c"), "c");
    assert_eq!(strip_namespace("Hips"), "Hips");
    assert_eq!(strip_namespace("odd:"), "odd:");
    for (name, side, stem) in [
        ("upperarm.L", BoneSide::Left, "upperarm"),
        ("hand_r", BoneSide::Right, "hand"),
        ("Foot-L", BoneSide::Left, "Foot"),
        ("L_Thigh", BoneSide::Left, "Thigh"),
        ("LeftForeArm", BoneSide::Left, "ForeArm"),
        ("RightHand", BoneSide::Right, "Hand"),
        ("left_eye", BoneSide::Left, "_eye"),
        ("cleft", BoneSide::None, "cleft"),
        ("Spine", BoneSide::None, "Spine"),
    ] {
        assert_eq!(split_side(name), (side, stem.to_string()), "{name}");
    }
    let b = |n: &str| IrBone::new(0, -1, n, Trs::IDENTITY, 1.0);
    assert_eq!(name_key(&b("mixamorig:LeftUpperArm")), name_key(&b("upperarm.L")));
    assert_eq!(name_key(&b("UpperArm_l")), (BoneSide::Left, "upperarm".to_string()));
    for (n, h) in [
        ("mixamorig:LeftArm", "leftUpperArm"),
        ("mixamorig:RightForeArm", "rightLowerArm"),
        ("Hips", "hips"),
        ("LeftUpLeg", "leftUpperLeg"),
        ("LeftLeg", "leftLowerLeg"),
        ("Spine1", "chest"),
        ("mixamorig:LeftHandIndex2", "leftIndexIntermediate"),
        ("thigh.R", "rightUpperLeg"),
    ] {
        assert_eq!(humanoid_alias(&b(n)).as_deref(), Some(h), "{n}");
    }
    assert_eq!(humanoid_alias(&b("Tail")), None);
}

#[test]
fn mixamo_names_map_to_humanoid_bones_and_overrides_win() {
    let mut src = rig(MIXAMO, false, 1.0, QUAT_IDENTITY);
    for b in &mut src.bones {
        b.name = format!("mixamorig:{}", b.name);
    }
    let tgt = rig(BLENDER, true, 1.0, QUAT_IDENTITY);
    let map = auto_map(&src, &tgt, &BTreeMap::new()).unwrap();
    assert_eq!(map.mapped(), 7);
    let arm = &map.entries[2];
    assert_eq!((arm.target_name.as_str(), arm.source_name.as_deref(), arm.rule), ("upperarm.L", Some("mixamorig:LeftArm"), Some(MapRule::HumanoidAlias)));
    assert_eq!(map.count(MapRule::HumanoidAlias), 7);

    // Explicit "unmapped" and a swap.
    let overrides = BTreeMap::from([(2, None), (3, Some(2))]);
    let map = auto_map(&src, &tgt, &overrides).unwrap();
    assert_eq!(map.source_of(2), None);
    assert_eq!(map.entries[2].rule, None);
    assert_eq!((map.source_of(3), map.entries[3].rule), (Some(2), Some(MapRule::Override)));
    // Source bone 3 (the forearm) is no longer claimed by anyone.
    assert!(map.entries.iter().all(|e| e.source_bone != Some(3)));
    assert_eq!(auto_map(&src, &tgt, &BTreeMap::from([(99, None)])).unwrap_err().code, "RETARGET_OVERRIDE_INVALID");

    // No humanoid data on either side: known stems map through the alias
    // table, other names by side + stem.
    let mut a = rig(BLENDER, false, 1.0, QUAT_IDENTITY);
    let mut b = rig(BLENDER, false, 1.0, QUAT_IDENTITY);
    b.bones[2].name = "UpperArm_l".into();
    b.bones[1].name = "Armature|Spine".into();
    a.bones[6].name = "Prop.L".into();
    b.bones[6].name = "rig:prop_l".into();
    let map = auto_map(&a, &b, &BTreeMap::new()).unwrap();
    assert_eq!(map.mapped(), 7);
    assert_eq!(map.entries[1].rule, Some(MapRule::HumanoidAlias));
    assert_eq!(map.entries[2].source_name.as_deref(), Some("upperarm.L"));
    assert_eq!((map.entries[6].source_name.as_deref(), map.entries[6].rule), (Some("Prop.L"), Some(MapRule::Name)));
}

#[test]
fn structure_and_numbered_names_map_a_template_spine() {
    // (name, parent): a template-style spine without humanoid data.
    let skel = |bones: &[(&str, i32)]| {
        let bones = bones.iter().enumerate().map(|(i, (n, p))| IrBone::new(i as u32, *p, *n, Trs { t: [0.0, 0.1, 0.0], ..Trs::IDENTITY }, 0.1)).collect();
        IrSkeleton { id: 0, name: "s".into(), bones, root_count: 1 }
    };
    let tgt = skel(&[
        ("spine_01", -1),
        ("spine_02", 0),
        ("spine_03", 1),
        ("neck_01", 2),
        ("head_01", 3),
        ("clavicle.L", 2),
        ("clavicle.R", 2),
        ("thigh.L", 0),
        ("thigh.R", 0),
    ]);
    let src = skel(&[
        ("Hips", -1),
        ("Spine", 0),
        ("Chest", 1),
        ("Neck", 2),
        ("Head", 3),
        ("LeftShoulder", 2),
        ("RightShoulder", 2),
        ("LeftUpLeg", 0),
        ("RightUpLeg", 0),
    ]);
    let map = auto_map(&src, &tgt, &BTreeMap::new()).unwrap();
    let got: Vec<(&str, Option<&str>, Option<MapRule>)> = map.entries.iter().map(|e| (e.target_name.as_str(), e.source_name.as_deref(), e.rule)).collect();
    assert_eq!(
        got,
        vec![
            ("spine_01", Some("Hips"), Some(MapRule::Structure)),
            ("spine_02", Some("Spine"), Some(MapRule::Name)),
            ("spine_03", Some("Chest"), Some(MapRule::Structure)),
            ("neck_01", Some("Neck"), Some(MapRule::Name)),
            ("head_01", Some("Head"), Some(MapRule::Name)),
            ("clavicle.L", Some("LeftShoulder"), Some(MapRule::HumanoidAlias)),
            ("clavicle.R", Some("RightShoulder"), Some(MapRule::HumanoidAlias)),
            ("thigh.L", Some("LeftUpLeg"), Some(MapRule::HumanoidAlias)),
            ("thigh.R", Some("RightUpLeg"), Some(MapRule::HumanoidAlias)),
        ]
    );
}

#[test]
fn identity_retarget_reproduces_the_clip() {
    let sc = scene(rig(BLENDER, true, 1.0, QUAT_IDENTITY), 1.0);
    let clip = walk(1.0);
    let out = retarget_clip(&sc, &clip, &sc, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.map.count(MapRule::Humanoid), 7);
    assert_eq!(out.report.root_scale_rule, RootScaleRule::HipHeight);
    assert!((out.report.root_scale - 1.0).abs() < 1e-12);
    assert_eq!(out.report.aligned, 0);
    assert_eq!(out.report.keys, 3);
    assert_eq!(out.clip.name, "walk");
    for t in [0.0, 0.25, 0.5, 0.8, 1.0] {
        let (a, b) = (locals(&sc, &clip, t), locals(&sc, &out.clip, t));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert!(same_rot(x.r, y.r, 1e-5), "bone {i} at {t}: {:?} vs {:?}", x.r, y.r);
            assert!(close(x.t, y.t, 1e-5), "bone {i} at {t}: {:?} vs {:?}", x.t, y.t);
        }
    }
}

#[test]
fn t_pose_clip_on_an_a_pose_rig_points_the_arm_the_same_way() {
    let src = scene(rig(MIXAMO, false, 1.0, QUAT_IDENTITY), 1.0);
    let tgt = scene(rig(BLENDER, true, 1.0, rz(-45.0)), 1.0);
    let clip = IrAnimationClip {
        name: "raise".into(),
        channels: vec![ch(2, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, rz(30.0)]))],
    };
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert!(out.report.aligned >= 1);
    for t in [0.0, 1.0] {
        let (ps, pt) = (world_pos(&src, &clip, t), world_pos(&tgt, &out.clip, t));
        assert!(close(dir(&ps, 2, 3), dir(&pt, 2, 3), 1e-5), "at {t}: {:?} vs {:?}", dir(&ps, 2, 3), dir(&pt, 2, 3));
    }
    let up = dir(&world_pos(&tgt, &out.clip, 1.0), 2, 3);
    assert!(close(up, [30f64.to_radians().cos(), 30f64.to_radians().sin(), 0.0], 1e-5));

    // Without alignment the arm keeps its rest offset: 30° - 45°.
    let raw = retarget_clip(&src, &clip, &tgt, &RetargetOptions { align_rest: false, ..RetargetOptions::default() }).unwrap();
    let d = dir(&world_pos(&tgt, &raw.clip, 1.0), 2, 3);
    assert!(close(d, [15f64.to_radians().cos(), -(15f64.to_radians().sin()), 0.0], 1e-5), "{d:?}");
}

#[test]
fn root_motion_scales_with_hip_height_and_in_place_drops_it() {
    let src = scene(rig(MIXAMO, false, 1.0, QUAT_IDENTITY), 1.0);
    let tgt = scene(rig(BLENDER, true, 0.5, QUAT_IDENTITY), 1.0);
    let clip = walk(1.0);
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert!((out.report.root_scale - 0.5).abs() < 1e-12);
    assert_eq!(out.report.root, Some(("hips".to_string(), "Hips".to_string())));
    let hips = locals(&tgt, &out.clip, 1.0)[0].t;
    assert!(close(hips, [0.5, 0.5, 0.0], 1e-6), "{hips:?}");
    let mid = locals(&tgt, &out.clip, 0.5)[0].t;
    assert!(close(mid, [0.25, 0.51, 0.0], 1e-6), "{mid:?}");

    let still = retarget_clip(&src, &clip, &tgt, &RetargetOptions { in_place: true, ..RetargetOptions::default() }).unwrap();
    assert!(close(locals(&tgt, &still.clip, 1.0)[0].t, [0.0, 0.5, 0.0], 1e-6));
    assert!(close(locals(&tgt, &still.clip, 0.5)[0].t, [0.0, 0.51, 0.0], 1e-6));

    let fixed = retarget_clip(&src, &clip, &tgt, &RetargetOptions { root_scale: Some(2.0), ..RetargetOptions::default() }).unwrap();
    assert_eq!(fixed.report.root_scale_rule, RootScaleRule::Override);
    // The scale applies to the height above the ground too.
    assert!(close(locals(&tgt, &fixed.clip, 1.0)[0].t, [2.0, 2.0, 0.0], 1e-6));
    assert_eq!(
        retarget_clip(&src, &clip, &tgt, &RetargetOptions { root_scale: Some(0.0), ..RetargetOptions::default() }).unwrap_err().code,
        "RETARGET_OPTION_INVALID"
    );
}

#[test]
fn bvh_style_rest_at_the_origin_keeps_the_target_on_the_ground() {
    // BVH: the rest pose has the hips at the origin (feet below zero); the
    // frames lift the hips so the feet touch y = 0.
    let mut sk = rig(MIXAMO, false, 1.0, QUAT_IDENTITY);
    sk.bones[0].rest_local.t = [0.0; 3];
    let src = scene(sk, 1.0);
    let tgt = scene(rig(BLENDER, true, 0.5, QUAT_IDENTITY), 1.0);
    let out = retarget_clip(&src, &walk(1.0), &tgt, &RetargetOptions::default()).unwrap();
    assert!((out.report.source_ground - 0.0).abs() < 1e-9 && (out.report.target_ground - 0.0).abs() < 1e-9);
    assert!(close(locals(&tgt, &out.clip, 0.0)[0].t, [0.0, 0.5, 0.0], 1e-6));
    assert!(close(locals(&tgt, &out.clip, 0.5)[0].t, [0.25, 0.51, 0.0], 1e-6));
    let feet = world_pos(&tgt, &out.clip, 1.0)[6];
    assert!(feet[1].abs() < 1e-6, "{feet:?}");
}

#[test]
fn centimetre_source_onto_metre_target() {
    let src = scene(rig(MIXAMO, false, 100.0, QUAT_IDENTITY), 0.01);
    let tgt = scene(rig(BLENDER, true, 1.0, QUAT_IDENTITY), 1.0);
    let out = retarget_clip(&src, &walk(100.0), &tgt, &RetargetOptions::default()).unwrap();
    assert!((out.report.unit_factor - 0.01).abs() < 1e-15);
    assert!((out.report.root_scale - 1.0).abs() < 1e-12);
    let hips = locals(&tgt, &out.clip, 1.0)[0].t;
    assert!(close(hips, [1.0, 1.0, 0.0], 1e-5), "{hips:?}");
}

#[test]
fn unmapped_target_bones_keep_their_rest_pose() {
    let src = scene(rig(MIXAMO, false, 1.0, QUAT_IDENTITY), 1.0);
    let mut sk = rig(BLENDER, true, 1.0, QUAT_IDENTITY);
    sk.bones.push(IrBone::new(7, 0, "tail", Trs { t: [0.0, 0.0, 0.1], r: rz(20.0), ..Trs::IDENTITY }, 0.3));
    let tgt = scene(sk, 1.0);
    let mut clip = walk(1.0);
    // An animated source bone with no target, and a scale channel.
    let mut ssk = src.skeletons[0].clone();
    ssk.bones.push(IrBone::new(7, 1, "Prop", Trs::IDENTITY, 0.1));
    let src = scene(ssk, 1.0);
    clip.channels.push(ch(7, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, rz(90.0)])));
    clip.channels.push(ch(2, AnimPath::Scale, Interpolation::Linear, &[0.0], &[2.0, 2.0, 2.0]));
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.unmapped_targets, vec!["tail".to_string()]);
    assert_eq!(out.report.unmapped_animated_sources, vec!["Prop".to_string()]);
    assert_eq!(out.report.ignored, vec![(IgnoreReason::Scale, 1), (IgnoreReason::Unmapped, 1)]);
    assert!(out.clip.channels.iter().all(|c| !matches!(c.target, AnimTarget::Bone { bone_id: 7, .. })));
    for t in [0.0, 0.5, 1.0] {
        assert_eq!(locals(&tgt, &out.clip, t)[7], tgt.skeletons[0].bones[7].rest_local);
    }
}

#[test]
fn rotation_keys_keep_a_continuous_sign() {
    let src = scene(rig(MIXAMO, false, 1.0, QUAT_IDENTITY), 1.0);
    let tgt = scene(rig(BLENDER, true, 1.0, QUAT_IDENTITY), 1.0);
    // A full turn about Y with the stored sign flipping every key.
    let qs: Vec<Quat> =
        (0..5).map(|k| quat_from_axis_angle([0.0, 1.0, 0.0], (k as f64 * 90.0).to_radians()).map(|x| if k % 2 == 1 { -x } else { x })).collect();
    let clip =
        IrAnimationClip { name: "spin".into(), channels: vec![ch(0, AnimPath::Rotation, Interpolation::Linear, &[0.0, 0.25, 0.5, 0.75, 1.0], &rot_keys(&qs))] };
    for fps in [None, Some(30.0)] {
        let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions { fps, ..RetargetOptions::default() }).unwrap();
        for c in out.clip.channels.iter().filter(|c| c.path == AnimPath::Rotation) {
            for w in c.values.chunks(4).collect::<Vec<_>>().windows(2) {
                assert!(w[0].iter().zip(w[1]).map(|(a, b)| a * b).sum::<f32>() >= 0.0, "{fps:?} {:?}", c.target);
            }
        }
    }
    let r = resample_clip(&clip, 30.0).unwrap();
    for w in r.clip.channels[0].values.chunks(4).collect::<Vec<_>>().windows(2) {
        assert!(w[0].iter().zip(w[1]).map(|(a, b)| a * b).sum::<f32>() >= 0.0);
    }
}

#[test]
fn resample_120_to_30_fps_keeps_shared_keys_and_step_semantics() {
    let n = 120usize;
    let times: Vec<f32> = (0..=n).map(|k| (k as f64 / 120.0) as f32).collect();
    let values: Vec<f32> = times.iter().flat_map(|&t| [t, t * t, (t * 7.0).sin()]).collect();
    let clip = IrAnimationClip {
        name: "c".into(),
        channels: vec![
            ch(0, AnimPath::Translation, Interpolation::Linear, &times, &values),
            ch(1, AnimPath::Translation, Interpolation::Step, &[0.0, 0.5, 1.0], &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
        ],
    };
    let r = resample_clip(&clip, 30.0).unwrap();
    assert_eq!(r.keys, 31);
    assert_eq!((r.keys_before, r.keys_after, r.step_channels, r.cubic_channels), (124, 62, 1, 0));
    let lin = &r.clip.channels[0];
    assert_eq!(lin.interpolation, Interpolation::Linear);
    for (j, &t) in lin.times.iter().enumerate() {
        assert_eq!(t, times[4 * j]);
        assert_eq!(&lin.values[3 * j..3 * j + 3], &values[12 * j..12 * j + 3], "key {j}");
    }
    let step = &r.clip.channels[1];
    assert_eq!(step.interpolation, Interpolation::Step);
    assert_eq!(step.sample(0.45)[0], 0.0);
    assert_eq!(step.sample(0.5)[0], 1.0);
    assert_eq!(step.sample(0.99)[0], 1.0);
    assert_eq!(step.sample(1.0)[0], 2.0);
    assert_eq!(resample_clip(&clip, 0.5).unwrap_err().code, "RETARGET_OPTION_INVALID");

    // An end off the grid gets its own key.
    let short = IrAnimationClip {
        name: "s".into(),
        channels: vec![ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 0.11], &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0])],
    };
    let r = resample_clip(&short, 30.0).unwrap();
    assert_eq!(r.clip.channels[0].times, vec![0.0, (1.0f64 / 30.0) as f32, (2.0f64 / 30.0) as f32, (3.0f64 / 30.0) as f32, 0.11]);
}

#[test]
fn retarget_is_bit_identical_across_runs() {
    let src = scene(rig(MIXAMO, false, 100.0, QUAT_IDENTITY), 0.01);
    let tgt = scene(rig(BLENDER, true, 0.9, rz(-40.0)), 1.0);
    let opts = RetargetOptions { fps: Some(24.0), copy_translations: true, ..RetargetOptions::default() };
    let a = retarget_clip(&src, &walk(100.0), &tgt, &opts).unwrap();
    let b = retarget_clip(&src, &walk(100.0), &tgt, &opts).unwrap();
    assert_eq!(a.clip.channels.len(), b.clip.channels.len());
    for (x, y) in a.clip.channels.iter().zip(&b.clip.channels) {
        assert_eq!(x.times.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), y.times.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(x.values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), y.values.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }
    assert_eq!(a.report, b.report);
}

#[test]
fn first_frame_rest_and_errors() {
    let src = scene(rig(MIXAMO, false, 1.0, QUAT_IDENTITY), 1.0);
    let tgt = scene(rig(BLENDER, true, 1.0, QUAT_IDENTITY), 1.0);
    // The clip starts posed: measured against its first frame, a constant
    // pose leaves the target at rest.
    let clip = IrAnimationClip {
        name: "hold".into(),
        channels: vec![ch(2, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[rz(50.0), rz(50.0)]))],
    };
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions { source_rest: SourceRest::FirstFrame, ..RetargetOptions::default() }).unwrap();
    assert!(same_rot(locals(&tgt, &out.clip, 1.0)[2].r, QUAT_IDENTITY, 1e-6));
    assert_eq!((out.report.aligned, out.report.source_rest), (0, SourceRest::FirstFrame));

    let mut other = rig(BLENDER, false, 1.0, QUAT_IDENTITY);
    for (i, b) in other.bones.iter_mut().enumerate() {
        b.name = format!("bone{i}");
    }
    assert_eq!(retarget_clip(&src, &clip, &scene(other, 1.0), &RetargetOptions::default()).unwrap_err().code, "RETARGET_NOTHING_MAPPED");
    assert_eq!(retarget_clip(&src, &clip, &IrScene::default(), &RetargetOptions::default()).unwrap_err().code, "RETARGET_NO_TARGET_SKELETON");
    let empty = IrAnimationClip { name: "e".into(), channels: Vec::new() };
    assert_eq!(retarget_clip(&src, &empty, &tgt, &RetargetOptions::default()).unwrap_err().code, "RETARGET_NO_SOURCE_SKELETON");
    assert_eq!(
        retarget_clip(&src, &clip, &tgt, &RetargetOptions { fps: Some(500.0), ..RetargetOptions::default() }).unwrap_err().code,
        "RETARGET_OPTION_INVALID"
    );
}

// ------------------------------------------------------------ facing, IK

/// (name, parent, world head): a symmetric biped, `.L` on +X, toes +Z.
const BIPED: [(&str, i32, Vec3); 15] = [
    ("hips", -1, [0.0, 1.0, 0.0]),
    ("spine", 0, [0.0, 1.2, 0.0]),
    ("head", 1, [0.0, 1.5, 0.0]),
    ("upperarm.L", 1, [0.2, 1.4, 0.0]),
    ("lowerarm.L", 3, [0.5, 1.4, 0.0]),
    ("upperarm.R", 1, [-0.2, 1.4, 0.0]),
    ("lowerarm.R", 5, [-0.5, 1.4, 0.0]),
    ("thigh.L", 0, [0.1, 0.9, 0.0]),
    ("shin.L", 7, [0.1, 0.5, 0.0]),
    ("foot.L", 8, [0.1, 0.1, 0.0]),
    ("toe.L", 9, [0.1, 0.0, 0.15]),
    ("thigh.R", 0, [-0.1, 0.9, 0.0]),
    ("shin.R", 11, [-0.1, 0.5, 0.0]),
    ("foot.R", 12, [-0.1, 0.1, 0.0]),
    ("toe.R", 13, [-0.1, 0.0, 0.15]),
];

fn ry(deg: f64) -> Quat {
    quat_from_axis_angle([0.0, 1.0, 0.0], deg.to_radians())
}

/// [`BIPED`] turned `turn` degrees about Y; `swap` exchanges the `.L`/`.R`
/// labels (the left-labelled side then lies on the character's right).
fn biped(turn: f64, swap: bool) -> IrScene {
    let bones = BIPED
        .iter()
        .enumerate()
        .map(|(i, (name, parent, head))| {
            let name = if swap { name.replace(".L", ".X").replace(".R", ".L").replace(".X", ".R") } else { name.to_string() };
            let local = if *parent < 0 {
                Trs { t: quat_rotate(ry(turn), *head), r: ry(turn), ..Trs::IDENTITY }
            } else {
                Trs { t: sub(*head, BIPED[*parent as usize].2), ..Trs::IDENTITY }
            };
            IrBone::new(i as u32, *parent, name, local, 0.1)
        })
        .collect();
    let mut sk = IrSkeleton { id: 0, name: "biped".into(), bones, root_count: 0 };
    sk.recount_roots();
    scene(sk, 1.0)
}

/// The hips walk 1 along +Z, `upperarm.L` swings down 60 degrees.
fn biped_walk() -> IrAnimationClip {
    IrAnimationClip {
        name: "walk".into(),
        channels: vec![
            ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 1.0, 0.0, 0.0, 1.0, 1.0]),
            ch(3, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, rz(-60.0)])),
        ],
    }
}

fn bone(sc: &IrScene, name: &str) -> usize {
    sc.skeletons[0].bones.iter().position(|b| b.name == name).unwrap()
}

#[test]
fn a_turned_or_mirrored_target_moves_like_the_source_in_its_own_frame() {
    let src = biped(0.0, false);
    let clip = biped_walk();
    let ps = world_pos(&src, &clip, 1.0);
    let arm_s = dir(&ps, 3, 4);
    assert!(close(arm_s, [0.5, -0.75f64.sqrt(), 0.0], 1e-6));

    // Turned to face +X: same sides, everything turns with it.
    let tgt = biped(90.0, false);
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    let f = out.report.frame.expect("frame");
    assert!(!f.mirrored && (f.turn_degrees - 90.0).abs() < 1e-6, "{f:?}");
    assert_eq!((f.source_forward, f.target_forward), (ForwardCue::Toes, ForwardCue::Toes));
    let pt = world_pos(&tgt, &out.clip, 1.0);
    let p0 = world_pos(&tgt, &out.clip, 0.0);
    let (ua, la) = (bone(&tgt, "upperarm.L"), bone(&tgt, "lowerarm.L"));
    assert!(close(dir(&pt, ua, la), quat_rotate(ry(90.0), arm_s), 1e-6), "{:?}", dir(&pt, ua, la));
    assert!(close(sub(pt[0], p0[0]), [1.0, 0.0, 0.0], 1e-6), "walks towards its toes: {:?}", sub(pt[0], p0[0]));

    // Labels swapped: the left source arm drives the target's `upperarm.L`
    // (now on -X) through the mirror, and the walk still goes forward.
    let tgt = biped(0.0, true);
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    let f = out.report.frame.expect("frame");
    assert!(f.mirrored && f.turn_degrees.abs() < 1e-6, "{f:?}");
    let pt = world_pos(&tgt, &out.clip, 1.0);
    let (ua, la) = (bone(&tgt, "upperarm.L"), bone(&tgt, "lowerarm.L"));
    assert!(pt[ua][0] < 0.0);
    assert!(close(dir(&pt, ua, la), [-arm_s[0], arm_s[1], arm_s[2]], 1e-6), "{:?}", dir(&pt, ua, la));
    assert!(close(sub(pt[0], world_pos(&tgt, &out.clip, 0.0)[0]), [0.0, 0.0, 1.0], 1e-6));
    // The untouched right arm stays at rest.
    let (ur, lr) = (bone(&tgt, "upperarm.R"), bone(&tgt, "lowerarm.R"));
    assert!(close(dir(&pt, ur, lr), [1.0, 0.0, 0.0], 1e-6));

    // Without a left/right pair there is no frame: taken as facing alike.
    let one_sided = scene(rig(BLENDER, false, 1.0, QUAT_IDENTITY), 1.0);
    assert!(retarget_clip(&one_sided, &walk(1.0), &one_sided, &RetargetOptions::default()).unwrap().report.frame.is_none());
}

#[test]
fn a_source_end_aligns_a_leaf_whose_target_continues() {
    // Source forearm ends straight on (+X); the target's elbow is bent 45
    // degrees up at rest towards its hand. Without the end the forearm keeps
    // the upper arm's (identity) turn and points up-out; with it, it points
    // where the source's does.
    let src = biped(0.0, false);
    let mut tgt = biped(0.0, false);
    let sk = &mut tgt.skeletons[0];
    let id = sk.bones.len() as u32;
    let la = sk.bones.iter().position(|b| b.name == "lowerarm.L").unwrap();
    sk.bones.push(IrBone::new(id, la as i32, "hand.L", Trs { t: [0.2, 0.2, 0.0], ..Trs::IDENTITY }, 0.1));
    sk.recount_roots();
    let clip = biped_walk();
    let ends = BTreeMap::from([(src.skeletons[0].bones[la].id, [0.3, 0.0, 0.0])]);
    let hand = bone(&tgt, "hand.L");
    let fore = |opts: &RetargetOptions| {
        let out = retarget_clip(&src, &clip, &tgt, opts).unwrap();
        dir(&world_pos(&tgt, &out.clip, 1.0), la, hand)
    };
    let arm_s = dir(&world_pos(&src, &clip, 1.0), 3, 4);
    assert!(!close(fore(&RetargetOptions::default()), arm_s, 0.1));
    assert!(close(fore(&RetargetOptions { source_ends: ends.clone(), ..RetargetOptions::default() }), arm_s, 1e-6));

    // Feet whose toes have no source: a planted end (a toe tip on the rest
    // ground, y = 0) does not turn the foot, a raised one does.
    let id = |n: &str| src.skeletons[0].bones[bone(&src, n)].id;
    let no_toes = BTreeMap::from([(id("toe.L"), None), (id("toe.R"), None)]);
    let run = |ends: BTreeMap<u32, Vec3>| {
        retarget_clip(&src, &clip, &src, &RetargetOptions { overrides: no_toes.clone(), source_ends: ends, ..RetargetOptions::default() })
            .unwrap()
            .report
            .aligned
    };
    assert_eq!(run(BTreeMap::new()), 0);
    assert_eq!(run(BTreeMap::from([(id("foot.L"), [0.0, -0.1, 0.2])])), 0);
    assert_eq!(run(BTreeMap::from([(id("foot.L"), [0.0, 0.0, 0.2])])), 1);
}

/// FNV-1a over every bit of a clip's channels (targets, paths, keys).
pub(crate) fn clip_hash(clip: &IrAnimationClip) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    eat(clip.name.as_bytes());
    for c in &clip.channels {
        eat(format!("{:?}{:?}{:?}", c.target, c.path, c.interpolation).as_bytes());
        c.times.iter().for_each(|t| eat(&t.to_bits().to_le_bytes()));
        c.values.iter().for_each(|v| eat(&v.to_bits().to_le_bytes()));
    }
    h
}

/// With foot locking off (the default) the output is the one before foot
/// locking existed (ADR-0071): hashes recorded from that code.
#[test]
fn retarget_output_without_foot_lock_is_unchanged() {
    let src = scene(rig(MIXAMO, false, 100.0, QUAT_IDENTITY), 0.01);
    let tgt = scene(rig(BLENDER, true, 0.9, rz(-40.0)), 1.0);
    let a = retarget_clip(&src, &walk(100.0), &tgt, &RetargetOptions { fps: Some(24.0), copy_translations: true, ..RetargetOptions::default() }).unwrap();
    let b = retarget_clip(&biped(0.0, false), &biped_walk(), &biped(90.0, true), &RetargetOptions::default()).unwrap();
    let c = retarget_clip(&biped(0.0, false), &biped_walk(), &ik_leg_biped(), &RetargetOptions::default()).unwrap();
    assert_eq!(c.report.ik_followers, ["ik_foot.L"]);
    let got = [clip_hash(&a.clip), clip_hash(&b.clip), clip_hash(&c.clip)];
    // Recorded on x86_64 Windows; other C runtimes may round a sin/acos of
    // the slerp differently in the last bit.
    if cfg!(all(windows, target_arch = "x86_64")) {
        assert_eq!(got, [0xaa7d_5f03_4c5a_a354, 0x7d17_a600_54b0_cf62, 0xb4ba_7f87_8794_498a], "{got:x?}");
    }
}

/// [`biped`] with a free `ik_foot.L` control driving a two-bone IK on the
/// left leg (shin owner, two-bone chain).
fn ik_leg_biped() -> IrScene {
    use bw_ir::{BoneKey, ConstraintKind, IrConstraint, Target};
    let mut s = biped(0.0, false);
    let sk = &mut s.skeletons[0];
    let id = sk.bones.len() as u32;
    let mut b = IrBone::new(id, -1, "ik_foot.L", Trs { t: [0.1, 0.1, 0.0], ..Trs::IDENTITY }, 0.1);
    b.deform = false;
    sk.bones.push(b);
    sk.recount_roots();
    let shin = bone(&s, "shin.L") as u32;
    s.rig.constraints.push(IrConstraint {
        id: 0,
        name: "leg_ik".into(),
        owner: BoneKey { skeleton: 0, bone: shin },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: 0, bone: id }, pole: None },
        properties: Default::default(),
    });
    s
}

#[test]
fn ik_targets_follow_and_other_constraints_are_reported() {
    use bw_ir::{BoneKey, ConstraintKind, IrConstraint, Target};
    let src = biped(0.0, false);
    let mut tgt = biped(0.0, false);
    let sk = &mut tgt.skeletons[0];
    let n = sk.bones.len() as u32;
    for (i, (name, t)) in [("ik_hand.L", [0.5, 1.5, 0.0]), ("pole.L", [0.6, 1.2, 0.0])].into_iter().enumerate() {
        let mut b = IrBone::new(n + i as u32, -1, name, Trs { t, ..Trs::IDENTITY }, 0.1);
        b.deform = false;
        sk.bones.push(b);
    }
    sk.recount_roots();
    let key = |b: usize| BoneKey { skeleton: 0, bone: b as u32 };
    let tb = |b: u32| Target::Bone { skeleton: 0, bone: b };
    let la = bone(&tgt, "lowerarm.L");
    let push = |s: &mut IrScene, id: u32, name: &str, owner: usize, kind: ConstraintKind| {
        s.rig.constraints.push(IrConstraint { id, name: name.into(), owner: key(owner), enabled: true, influence: 1.0, kind, properties: Default::default() });
    };
    push(&mut tgt, 0, "arm_ik", la, ConstraintKind::TwoBoneIk { target: tb(n), pole: Some(tb(n + 1)) });
    push(&mut tgt, 1, "head_copy", 2, ConstraintKind::CopyTransform { source: tb(0), location: false, rotation: true, scale: false });
    let shin = bone(&tgt, "shin.R");
    push(&mut tgt, 2, "leg_fabrik", shin, ConstraintKind::Fabrik { target: tb(0), chain_len: 2, iterations: 10, tolerance: 1e-6 });
    let out = retarget_clip(&src, &biped_walk(), &tgt, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.ik_followers, ["ik_hand.L", "pole.L"]);
    assert!(!out.report.unmapped_targets.iter().any(|u| u == "ik_hand.L" || u == "pole.L"), "{:?}", out.report.unmapped_targets);
    assert_eq!(out.report.constraints_active.len(), 2, "{:?}", out.report.constraints_active);
    assert!(out.report.constraints_active[0].starts_with("head_copy (copy_transform)"));
    assert!(out.report.constraints_active[1].contains("not a free bone"));

    // The rig is IK-consistent at rest (the pole lies in the arm's bend
    // plane), and at a key the IK solve reproduces the transferred arm.
    let ik_only = {
        let mut s = tgt.clone();
        s.rig.constraints.truncate(1);
        s
    };
    let rest = IrAnimationClip { name: "rest".into(), channels: Vec::new() };
    for (what, clip) in [("rest", &rest), ("walk", &out.clip)] {
        let mut pose = sample_clip(&ik_only, clip, 1.0).pose;
        let before = Pose { locals: pose.skeletons[0].locals.clone() }.world(&tgt.skeletons[0]);
        crate::apply_constraints(&ik_only, &mut pose);
        let after = Pose { locals: pose.skeletons[0].locals.clone() }.world(&tgt.skeletons[0]);
        for b in [3, la] {
            let tail = |m: &bw_math::Mat4| bw_math::mat4_transform_point(m, [0.0, 0.1, 0.0]);
            assert!(close(tail(&before[b]), tail(&after[b]), 1e-5), "{what}, bone {b}: {:?} -> {:?}", tail(&before[b]), tail(&after[b]));
        }
    }
}

#[test]
fn a_foot_bone_that_runs_to_the_heel_still_faces_the_toes() {
    // The owner's rig: each foot bone runs from the ankle down and back to
    // the heel; the toe bone starts there and points forward (+Z). The
    // ankle-to-toe-joint direction points backward; the toe tips do not.
    let src = biped(0.0, false);
    let mut tgt = biped(0.0, false);
    for side in ["L", "R"] {
        let t = bone(&tgt, &format!("toe.{side}"));
        let b = &mut tgt.skeletons[0].bones[t];
        b.rest_local = Trs { t: [0.0, -0.1, -0.05], r: quat_from_axis_angle([1.0, 0.0, 0.0], 90f64.to_radians()), ..Trs::IDENTITY };
        b.bind_local = b.rest_local;
        b.length = 0.2;
    }
    let clip = biped_walk();
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    let f = out.report.frame.expect("frame");
    assert!(!f.mirrored && f.turn_degrees.abs() < 1e-6, "faces its toes, not its heels: {f:?}");
    assert_eq!(f.target_forward, ForwardCue::Toes);
    let (p0, p1) = (world_pos(&tgt, &out.clip, 0.0), world_pos(&tgt, &out.clip, 1.0));
    assert!(close(sub(p1[0], p0[0]), [0.0, 0.0, 1.0], 1e-6), "walks forward, not backward: {:?}", sub(p1[0], p0[0]));
    let (ua, la) = (bone(&tgt, "upperarm.L"), bone(&tgt, "lowerarm.L"));
    assert!(close(dir(&p1, ua, la), dir(&world_pos(&src, &clip, 1.0), 3, 4), 1e-6), "the left arm swings as the source's");
    // A toe with a child: the child is the tip.
    let mut with_end = tgt.clone();
    let sk = &mut with_end.skeletons[0];
    for side in ["L", "R"] {
        let t = sk.bones.iter().position(|b| b.name == format!("toe.{side}")).unwrap();
        let id = sk.bones.len() as u32;
        sk.bones.push(IrBone::new(id, t as i32, format!("toe_end.{side}"), Trs { t: [0.0, 0.2, 0.0], ..Trs::IDENTITY }, 0.0));
        sk.bones[t].length = 0.0;
    }
    sk.recount_roots();
    let f = retarget_clip(&src, &clip, &with_end, &RetargetOptions::default()).unwrap().report.frame.unwrap();
    assert!(!f.mirrored && f.turn_degrees.abs() < 1e-6, "{f:?}");
}
/// A biped from (name, parent, world head) rows, no rest rotations.
fn rows(rows: &[(&str, i32, Vec3)]) -> IrScene {
    let bones = rows
        .iter()
        .enumerate()
        .map(|(i, (name, parent, head))| {
            let t = if *parent < 0 { *head } else { sub(*head, rows[*parent as usize].2) };
            IrBone::new(i as u32, *parent, *name, Trs { t, ..Trs::IDENTITY }, 0.1)
        })
        .collect();
    let mut sk = IrSkeleton { id: 0, name: "rows".into(), bones, root_count: 0 };
    sk.recount_roots();
    scene(sk, 1.0)
}

/// The spine's collarbone-level children come before the neck, the arms
/// start at `arm_y`, the head joint at `head`.
fn torso_rig(arm_y: f64, head: Vec3) -> IrScene {
    rows(&[
        ("hips", -1, [0.0, 1.0, 0.0]),
        ("spine", 0, [0.0, 1.2, 0.0]),
        ("upperarm.L", 1, [0.2, arm_y, 0.0]),
        ("lowerarm.L", 2, [0.5, arm_y, 0.0]),
        ("upperarm.R", 1, [-0.2, arm_y, 0.0]),
        ("lowerarm.R", 4, [-0.5, arm_y, 0.0]),
        ("neck", 1, [0.0, 1.4, 0.0]),
        ("head", 6, head),
        ("thigh.L", 0, [0.1, 0.9, 0.0]),
        ("shin.L", 8, [0.1, 0.5, 0.0]),
        ("foot.L", 9, [0.1, 0.1, 0.0]),
        ("toe.L", 10, [0.1, 0.0, 0.15]),
        ("thigh.R", 0, [-0.1, 0.9, 0.0]),
        ("shin.R", 12, [-0.1, 0.5, 0.0]),
        ("foot.R", 13, [-0.1, 0.1, 0.0]),
        ("toe.R", 14, [-0.1, 0.0, 0.15]),
    ])
}

#[test]
fn the_torso_stays_upright_when_the_motion_has_a_misplaced_head_joint() {
    // The owner's Mixamo files: `Head` 11 cm behind the neck, so neck-to-head
    // points 77 degrees back. The target's arms also start lower than the
    // source's, and come before its neck in the bone list.
    let src = torso_rig(1.4, [0.0, 1.42, -0.11]);
    let tgt = torso_rig(1.3, [0.0, 1.5, 0.0]);
    let clip = IrAnimationClip {
        name: "hold".into(),
        channels: vec![ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 1.0, 0.0, 0.0, 1.0, 0.0])],
    };
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.torso_upright, ["neck"], "the neck's source direction is a misplaced joint");
    let p = world_pos(&tgt, &out.clip, 0.5);
    let (sp, nk, hd) = (bone(&tgt, "spine"), bone(&tgt, "neck"), bone(&tgt, "head"));
    assert!(close(dir(&p, sp, nk), [0.0, 1.0, 0.0], 1e-6), "the spine aims at the neck, not the lower collarbones: {:?}", dir(&p, sp, nk));
    assert!(close(dir(&p, nk, hd), [0.0, 1.0, 0.0], 1e-6), "the neck stays upright: {:?}", dir(&p, nk, hd));
    // A plausible source neck (tipped 30 degrees forward) is followed.
    let src = torso_rig(1.4, [0.0, 1.4 + 0.1 * 30f64.to_radians().cos(), 0.1 * 30f64.to_radians().sin()]);
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert!(out.report.torso_upright.is_empty(), "{:?}", out.report.torso_upright);
    let p = world_pos(&tgt, &out.clip, 0.5);
    assert!(close(dir(&p, nk, hd), [0.0, 30f64.to_radians().cos(), 30f64.to_radians().sin()], 1e-6), "{:?}", dir(&p, nk, hd));
}
#[test]
fn a_high_heeled_foot_keeps_its_shoe_and_follows_the_source_foot() {
    // The owner's rig: each foot bone runs from the ankle to the heel of a
    // high-heeled shoe, the toe bone from the heel forward to the shoe tip
    // (0.2 long, +Y turned to +Z). The source foot (a flat biped) tips 30
    // degrees at t = 1.
    let src = biped(0.0, false);
    let mut tgt = biped(0.0, false);
    for side in ["L", "R"] {
        let t = bone(&tgt, &format!("toe.{side}"));
        let b = &mut tgt.skeletons[0].bones[t];
        b.rest_local = Trs { t: [0.0, -0.1, -0.05], r: quat_from_axis_angle([1.0, 0.0, 0.0], 90f64.to_radians()), ..Trs::IDENTITY };
        b.bind_local = b.rest_local;
        b.length = 0.2;
    }
    let (foot_s, toe_s) = (bone(&src, "foot.L"), bone(&src, "toe.L"));
    let tip_down = quat_from_axis_angle([1.0, 0.0, 0.0], 30f64.to_radians());
    let clip = IrAnimationClip {
        name: "point".into(),
        channels: vec![
            ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 1.0, 0.0, 0.0, 1.0, 0.0]),
            ch(foot_s as u32, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, tip_down])),
            // A toe bend at the ball: a shoe's sole must not fold with it.
            ch(toe_s as u32, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, quat_from_axis_angle([1.0, 0.0, 0.0], -40f64.to_radians())])),
        ],
    };
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.heeled_feet, ["foot.L", "foot.R"]);
    let rest = world_pos(&tgt, &IrAnimationClip { name: "rest".into(), channels: vec![] }, 0.0);
    let (ft, tt) = (bone(&tgt, "foot.L"), bone(&tgt, "toe.L"));
    let p0 = world_pos(&tgt, &out.clip, 0.0);
    // At the source's rest she stands in her shoes: the heel stays where it was.
    assert!(close(sub(p0[tt], p0[ft]), sub(rest[tt], rest[ft]), 1e-6), "the shoe keeps its pitch: {:?}", sub(p0[tt], p0[ft]));
    // The foot turns as the source's does.
    let p1 = world_pos(&tgt, &out.clip, 1.0);
    let want = quat_rotate(tip_down, sub(rest[tt], rest[ft]));
    assert!(close(sub(p1[tt], p1[ft]), want, 1e-6), "the heel follows the source foot: {:?} want {want:?}", sub(p1[tt], p1[ft]));
    // The sole is not driven by the source toe.
    let toe_id = tgt.skeletons[0].bones[tt].id;
    assert!(!out.clip.channels.iter().any(|c| matches!(c.target, AnimTarget::Bone { bone_id, .. } if bone_id == toe_id)), "the sole rides with the foot");
    // A flat biped has no heeled feet.
    let flat = retarget_clip(&src, &clip, &biped(0.0, false), &RetargetOptions::default()).unwrap();
    assert!(flat.report.heeled_feet.is_empty());
}
/// A biped with collarbones: each runs from `clav` (mirrored for the right)
/// to the upper arm at `arm`; the forearm starts at `elbow`.
fn collarbone_rig(clav: Vec3, arm: Vec3, elbow: Vec3) -> IrScene {
    let m = |v: Vec3| [-v[0], v[1], v[2]];
    rows(&[
        ("hips", -1, [0.0, 1.0, 0.0]),
        ("spine", 0, [0.0, 1.2, 0.0]),
        ("shoulder.L", 1, clav),
        ("upperarm.L", 2, arm),
        ("lowerarm.L", 3, elbow),
        ("shoulder.R", 1, m(clav)),
        ("upperarm.R", 5, m(arm)),
        ("lowerarm.R", 6, m(elbow)),
        ("neck", 1, [0.0, 1.4, 0.0]),
        ("head", 8, [0.0, 1.5, 0.0]),
        ("thigh.L", 0, [0.1, 0.9, 0.0]),
        ("shin.L", 10, [0.1, 0.5, 0.0]),
        ("foot.L", 11, [0.1, 0.1, 0.0]),
        ("toe.L", 12, [0.1, 0.0, 0.15]),
        ("thigh.R", 0, [-0.1, 0.9, 0.0]),
        ("shin.R", 14, [-0.1, 0.5, 0.0]),
        ("foot.R", 15, [-0.1, 0.1, 0.0]),
        ("toe.R", 16, [-0.1, 0.0, 0.15]),
    ])
}

#[test]
fn a_collarbone_keeps_its_rest_direction_and_takes_the_source_motion() {
    // The owner's rig: each collarbone starts at the breastbone, in front,
    // and runs back to the shoulder (level, 30 degrees behind straight out),
    // arms hanging in an A-pose. Mixamo's starts at the neck base and runs
    // straight out, 17 degrees down, arms level in a T-pose. At t = 1 the
    // source shrugs: its collarbone turns 20 degrees up about +Z.
    let src = collarbone_rig([0.03, 1.38, 0.0], [0.2, 1.33, 0.0], [0.5, 1.33, 0.0]);
    let back = 30f64.to_radians();
    let tgt = collarbone_rig([0.01, 1.36, 0.05], [0.01 + 0.15 * back.cos(), 1.36, 0.05 - 0.15 * back.sin()], [0.3, 1.1, -0.03]);
    let clav_s = bone(&src, "shoulder.L");
    let clip = IrAnimationClip {
        name: "shrug".into(),
        channels: vec![
            ch(0, AnimPath::Translation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 1.0, 0.0, 0.0, 1.0, 0.0]),
            ch(clav_s as u32, AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, rz(20.0)])),
        ],
    };
    let out = retarget_clip(&src, &clip, &tgt, &RetargetOptions::default()).unwrap();
    assert_eq!(out.report.shoulders_kept, ["shoulder.L", "shoulder.R"]);
    let rest = world_pos(&tgt, &IrAnimationClip { name: "rest".into(), channels: vec![] }, 0.0);
    let (cl, ua, la) = (bone(&tgt, "shoulder.L"), bone(&tgt, "upperarm.L"), bone(&tgt, "lowerarm.L"));
    let p0 = world_pos(&tgt, &out.clip, 0.0);
    // At the source's rest the collarbone keeps her direction, placed where it was.
    assert!(close(p0[ua], rest[ua], 1e-6), "the shoulder joint stays put: {:?} rest {:?}", p0[ua], rest[ua]);
    assert!(close(dir(&p0, cl, ua), dir(&rest, cl, ua), 1e-6), "the collarbone keeps its rest direction: {:?}", dir(&p0, cl, ua));
    // The upper arm still takes the source's rest direction (level, out).
    let sp = world_pos(&src, &IrAnimationClip { name: "rest".into(), channels: vec![] }, 0.0);
    let (ua_s, la_s) = (bone(&src, "upperarm.L"), bone(&src, "lowerarm.L"));
    assert!(close(dir(&p0, ua, la), dir(&sp, ua_s, la_s), 1e-6), "the arm is aligned: {:?}", dir(&p0, ua, la));
    // The shrug carries over: her collarbone turns 20 degrees up about +Z.
    let p1 = world_pos(&tgt, &out.clip, 1.0);
    let want = quat_rotate(rz(20.0), dir(&rest, cl, ua));
    assert!(close(dir(&p1, cl, ua), want, 1e-6), "the collarbone follows the shrug: {:?} want {want:?}", dir(&p1, cl, ua));
    // The mirrored side too.
    let (cr, ur) = (bone(&tgt, "shoulder.R"), bone(&tgt, "upperarm.R"));
    assert!(close(dir(&p0, cr, ur), dir(&rest, cr, ur), 1e-6), "{:?}", dir(&p0, cr, ur));
    // A rig without collarbones reports none.
    let plain = retarget_clip(&src, &clip, &torso_rig(1.35, [0.0, 1.5, 0.0]), &RetargetOptions::default()).unwrap();
    assert!(plain.report.shoulders_kept.is_empty(), "{:?}", plain.report.shoulders_kept);
}