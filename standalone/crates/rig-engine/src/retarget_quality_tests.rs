//! Retarget quality checking (roadmap feature 18).

use crate::retarget::{RetargetOptions, retarget_clip};
use crate::retarget_quality::{QualityCode, check_retarget_quality};
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrScene, IrSkeleton, JointLimits};
use bw_math::{QUAT_IDENTITY, Quat, Trs, quat_from_axis_angle};

fn rx(deg: f64) -> Quat {
    quat_from_axis_angle([1.0, 0.0, 0.0], deg.to_radians())
}

fn ch(bone: u32, path: AnimPath, times: &[f32], values: &[f32]) -> IrAnimChannel {
    IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: bone }, path, interpolation: Interpolation::Linear, times: times.to_vec(), values: values.to_vec() }
}

fn rot_keys(qs: &[Quat]) -> Vec<f32> {
    qs.iter().flat_map(|q| q.map(|x| x as f32)).collect()
}

/// Hips at y = 1, a spine and chest, two legs (0.45 + 0.45 + foot 0.15) and
/// a left hand. `leg_len` is the lower leg's length; `knee_limits` gives the
/// target's knee its joint limits.
fn biped(leg_len: f64, knee_limits: Option<JointLimits>) -> IrSkeleton {
    let at = |v: [f64; 3]| Trs { t: v, ..Trs::IDENTITY };
    let leg = |id: u32, parent: i32, name: &str, t: [f64; 3], len: f64, lim: Option<JointLimits>| {
        let mut b = IrBone::new(id, parent, name, at(t), len);
        b.limits = lim;
        b
    };
    let bones = vec![
        IrBone::new(0, -1, "Hips", at([0.0, 1.0, 0.0]), 1.0),
        IrBone::new(1, 0, "Spine", at([0.0, 0.5, 0.0]), 0.5),
        IrBone::new(2, 1, "Chest", at([0.0, 0.5, 0.0]), 0.5),
        leg(3, 0, "LeftUpLeg", [-0.1, -0.45, 0.0], 0.45, None),
        leg(4, 3, "LeftLeg", [0.0, -leg_len, 0.0], leg_len, knee_limits),
        leg(5, 4, "LeftFoot", [0.0, -0.45, 0.0], 0.15, None),
        leg(6, 0, "RightUpLeg", [0.1, -0.45, 0.0], 0.45, None),
        leg(7, 6, "RightLeg", [0.0, -0.45, 0.0], 0.45, None),
        leg(8, 7, "RightFoot", [0.0, -0.45, 0.0], 0.15, None),
        IrBone::new(9, 2, "LeftHand", at([0.15, 0.3, 0.0]), 0.5),
    ];
    IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 0 }
}

fn scene(mut sk: IrSkeleton) -> IrScene {
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..IrScene::default() }
}

/// Hips stay, the left knee swings +45 degrees about X, the right foot
/// slides +1 along X while grounded and the left hand sweeps through the
/// chest.
fn walk() -> IrAnimationClip {
    IrAnimationClip {
        name: "walk".into(),
        channels: vec![
            ch(4, AnimPath::Rotation, &[0.0, 0.5, 1.0], &rot_keys(&[QUAT_IDENTITY, rx(45.0), QUAT_IDENTITY])),
            ch(8, AnimPath::Translation, &[0.0, 1.0], &[0.0, -0.45, 0.0, 1.0, -0.45, 0.0]),
            ch(9, AnimPath::Translation, &[0.0, 1.0], &[0.15, 0.3, 0.0, 0.0, -0.5, 0.0]),
        ],
    }
}

#[test]
fn chain_length_joint_limit_clipping_and_foot_sliding_are_reported() {
    let source = scene(biped(0.45, None));
    // The target's lower leg is twice as long and its knee only bends the
    // other way.
    let mut tsk = biped(0.9, Some(JointLimits { lower: -0.2618, upper: 0.2618 }));
    // The long left leg sets the ground; drop the right leg onto it so its
    // foot is in contact.
    tsk.bones[7].rest_local.t = [0.0, -0.9, 0.0];
    let target = scene(tsk);
    let out = retarget_clip(&source, &walk(), &target, &RetargetOptions { copy_translations: true, ..RetargetOptions::default() }).unwrap();
    let q = check_retarget_quality(&source, &target, &out.clip, &out.report);
    let bone = |code: QualityCode, name: &str| q.issues.iter().find(|i| i.code == code && i.bone == name).map(|i| i.message.clone());
    let chain = bone(QualityCode::ChainLengthMismatch, "LeftLeg").expect("the doubled lower leg is flagged");
    assert!(chain.contains("longer"), "{chain}");
    let joint = bone(QualityCode::JointLimitViolation, "LeftLeg").expect("the knee bends past its limit");
    assert!(joint.contains("30 degrees"), "{joint}");
    let clip = bone(QualityCode::Clipping, "LeftHand").expect("the hand sweeps through the chest");
    assert!(clip.contains("torso"), "{clip}");
    let slide = bone(QualityCode::FootSliding, "RightFoot").expect("the grounded foot slides");
    assert!(slide.contains("slides"), "{slide}");
    // Every issue subtracts 0.15, floored at 0.
    assert!((q.score - (1.0 - 0.15 * q.issues.len() as f64).max(0.0)).abs() < 1e-9, "score {}", q.score);
    assert_eq!(QualityCode::BoneCountMismatch.id(), "bone_count");
    assert_eq!(QualityCode::FootSliding.id(), "foot_sliding");
}

#[test]
fn unmapped_target_bones_are_a_bone_count_issue() {
    let mut sk = biped(0.45, None);
    sk.bones.retain(|b| b.id <= 2);
    let source = scene(sk);
    let mut tsk = biped(0.45, None);
    tsk.bones.push(IrBone::new(10, 0, "TailBone", Trs::IDENTITY, 0.3));
    let target = scene(tsk);
    let clip = IrAnimationClip { name: "turn".into(), channels: vec![ch(0, AnimPath::Rotation, &[0.0, 1.0], &rot_keys(&[QUAT_IDENTITY, rx(0.3)]))] };
    let out = retarget_clip(&source, &clip, &target, &RetargetOptions::default()).unwrap();
    let q = check_retarget_quality(&source, &target, &out.clip, &out.report);
    let issue = q.issues.iter().find(|i| i.code == QualityCode::BoneCountMismatch).expect("the tail has no source");
    assert!(issue.message.contains("TailBone"), "{}", issue.message);
    assert!(!issue.suggestion.is_empty());
}