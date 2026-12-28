//! Range-of-motion test poses (roadmap feature 6): one-click presets that
//! flex a skeleton's mapped bones in Pose mode, so bad weights show before
//! export. Bones are matched by their humanoid / VRM standard mapping
//! (`standard_map`); unmapped bones keep their pose. The pose is transient:
//! **Reset pose** returns to rest.

use crate::pose_mode::PoseMode;
use bw_ir::IrScene;
use bw_math::{Quat, Trs, quat_from_axis_angle, quat_mul};

/// The flex presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestPosePreset {
    /// Everything flexed: spine twist, head turn, arms raised and elbows
    /// bent, legs lifted and knees bent, hands curled.
    Action,
    /// Arms straight out to the sides.
    TPose,
    /// A light stand: arms slightly out, elbows and knees soft.
    Relaxed,
}

impl TestPosePreset {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Action => "Action pose",
            Self::TPose => "T-pose",
            Self::Relaxed => "Relaxed",
        }
    }
}

/// Rotation offsets per humanoid bone, in bone-local space (bones point
/// +Y in rest). `(bone key, axis, angle)`; applied as `offset * rest.r`.
fn offsets(preset: TestPosePreset) -> Vec<(&'static str, Quat)> {
    let rot = |axis: [f64; 3], deg: f64| quat_from_axis_angle(axis, deg.to_radians());
    let x = |deg: f64| rot([1.0, 0.0, 0.0], deg);
    let y = |deg: f64| rot([0.0, 1.0, 0.0], deg);
    let z = |deg: f64| rot([0.0, 0.0, 1.0], deg);
    match preset {
        TestPosePreset::Action => vec![
            ("hips", x(8.0)),
            ("spine", y(20.0)),
            ("head", y(35.0)),
            ("leftUpperArm", z(75.0)),
            ("rightUpperArm", z(-75.0)),
            ("leftLowerArm", x(-95.0)),
            ("rightLowerArm", x(-95.0)),
            ("leftHand", x(-30.0)),
            ("rightHand", x(-30.0)),
            ("leftUpperLeg", x(-40.0)),
            ("rightUpperLeg", x(-40.0)),
            ("leftLowerLeg", x(70.0)),
            ("rightLowerLeg", x(70.0)),
            ("leftFoot", x(-20.0)),
            ("rightFoot", x(-20.0)),
        ],
        TestPosePreset::TPose => vec![("leftUpperArm", z(90.0)), ("rightUpperArm", z(-90.0))],
        TestPosePreset::Relaxed => vec![
            ("hips", x(4.0)),
            ("leftUpperArm", z(12.0)),
            ("rightUpperArm", z(-12.0)),
            ("leftLowerArm", x(-25.0)),
            ("rightLowerArm", x(-25.0)),
            ("leftUpperLeg", x(-8.0)),
            ("rightUpperLeg", x(-8.0)),
            ("leftLowerLeg", x(12.0)),
            ("rightLowerLeg", x(12.0)),
        ],
    }
}

/// The bone's humanoid key from its standard mapping (lower-cased), if any.
fn humanoid_key(b: &bw_ir::IrBone) -> Option<String> {
    for slot in ["humanoid", "vrm"] {
        if let Some(v) = b.standard_map.get(slot) {
            return Some(v.to_lowercase());
        }
    }
    None
}

/// Flex every mapped bone of every skeleton into `preset`. Returns the
/// number of bones moved. Bones without a humanoid mapping keep their pose.
pub fn apply(pose: &mut PoseMode, scene: &IrScene, preset: TestPosePreset) -> usize {
    let offsets = offsets(preset);
    let mut moved = 0;
    for (si, sk) in scene.skeletons.iter().enumerate() {
        let Some(p) = pose.fk.skeletons.get_mut(si) else { continue };
        for (bi, b) in sk.bones.iter().enumerate() {
            let Some(key) = humanoid_key(b) else { continue };
            let Some((_, off)) = offsets.iter().find(|(k, _)| *k == key) else { continue };
            let Some(local) = p.locals.get_mut(bi) else { continue };
            let next = Trs { t: local.t, r: quat_mul(*off, b.rest_local.r), s: local.s };
            if *local != next {
                *local = next;
                moved += 1;
            }
        }
    }
    if moved > 0 {
        pose.revision += 1;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{IrBone, IrSkeleton};

    fn scene() -> IrScene {
        let mapped = |id: u32, parent: i32, key: &str| {
            let mut b = IrBone::new(id, parent, key, Trs::IDENTITY, 1.0);
            b.standard_map.insert("humanoid".into(), key.into());
            b
        };
        let mut sk = IrSkeleton { id: 1, name: "rig".into(), bones: vec![], root_count: 0 };
        sk.bones.push(mapped(10, -1, "hips"));
        sk.bones.push(mapped(11, 0, "spine"));
        sk.bones.push(mapped(12, 1, "head"));
        sk.recount_roots();
        IrScene { skeletons: vec![sk], ..Default::default() }
    }

    #[test]
    fn action_pose_flexes_mapped_bones_and_leaves_the_rest() {
        let s = scene();
        let mut pose = PoseMode::new(&s);
        let moved = apply(&mut pose, &s, TestPosePreset::Action);
        assert_eq!(moved, 3);
        // The head turned: its local rotation is no longer the rest one.
        assert_ne!(pose.fk.skeletons[0].locals[2].r, s.skeletons[0].bones[2].rest_local.r);
        // Translation and scale are untouched.
        assert_eq!(pose.fk.skeletons[0].locals[2].t, [0.0; 3]);
        // Reset returns to rest.
        pose.reset(&s);
        assert_eq!(pose.fk.skeletons[0].locals[2], Trs::IDENTITY);
    }

    #[test]
    fn unmapped_bones_keep_their_pose() {
        let mut s = scene();
        let mut plain = IrBone::new(13, 2, "antenna", Trs::IDENTITY, 1.0);
        plain.rest_local = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
        s.skeletons[0].bones.push(plain);
        let mut pose = PoseMode::new(&s);
        let moved = apply(&mut pose, &s, TestPosePreset::TPose);
        assert_eq!(moved, 0); // T-pose only maps arms, this rig has none.
        let moved = apply(&mut pose, &s, TestPosePreset::Action);
        assert_eq!(moved, 3); // hips, spine, head; the antenna is untouched.
        assert_eq!(pose.fk.skeletons[0].locals[3].r, s.skeletons[0].bones[3].rest_local.r);
    }
}