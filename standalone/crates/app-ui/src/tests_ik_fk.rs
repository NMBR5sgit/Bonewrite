//! IK/FK blend document actions (roadmap feature 2).

use crate::document::Document;
use bw_ir::*;
use bw_math::Trs;

const SK: u32 = 7;

fn scene() -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "arm".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(10, -1, "upper", Trs::IDENTITY, 1.0));
    sk.bones.push(IrBone::new(11, 0, "fore", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 1.0));
    sk.recount_roots();
    let mut s = IrScene { skeletons: vec![sk], ..Default::default() };
    let id = s.rig.next_constraint_id();
    s.rig.constraints.push(IrConstraint {
        id,
        name: "two_bone_ik".into(),
        owner: BoneKey { skeleton: SK, bone: 11 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::TwoBoneIk { target: Target::Point { position: [0.0, 1.5, 0.5] }, pole: None },
        properties: Default::default(),
    });
    s
}

fn key(bone: u32) -> BoneKey {
    BoneKey { skeleton: SK, bone }
}

#[test]
fn ik_fk_blend_is_an_undo_step_and_round_trips() {
    let mut d = Document::from_scene(scene(), None);
    let s0 = d.scene.clone();
    let upper = key(10);
    let lower = key(11);
    d.set_ik_fk(upper, lower, Some(0.5)).unwrap();
    assert_eq!(d.scene.rig.ik_fk, vec![IrIkFk { upper, lower, blend: 0.5 }]);
    // Setting the same chain again replaces, not duplicates.
    d.set_ik_fk(upper, lower, Some(0.25)).unwrap();
    assert_eq!(d.scene.rig.ik_fk.len(), 1);
    assert_eq!(d.scene.rig.ik_fk[0].blend, 0.25);
    assert!(d.undo().unwrap());
    assert_eq!(d.scene.rig.ik_fk, vec![IrIkFk { upper, lower, blend: 0.5 }]);
    assert!(d.undo().unwrap());
    assert_eq!(d.scene.rig.ik_fk.len(), 0);
    // Clearing a missing chain fails without touching the scene.
    assert!(d.set_ik_fk(upper, lower, None).is_err());
    assert_eq!(d.scene, s0);
    // A missing bone is rejected.
    assert!(d.set_ik_fk(key(10), key(999), Some(0.5)).is_err());
}

#[test]
fn space_switch_snaps_the_bone_to_the_chosen_space() {
    use bw_rig_engine::{ScenePose, apply_constraints};
    let mut sk = IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(10, -1, "hip", Trs::IDENTITY, 1.0));
    sk.recount_roots();
    let mut s = IrScene { skeletons: vec![sk], ..Default::default() };
    let id = s.rig.next_constraint_id();
    s.rig.constraints.push(IrConstraint {
        id,
        name: "hand_space".into(),
        owner: BoneKey { skeleton: SK, bone: 10 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::ChildOf {
            spaces: vec![Target::Point { position: [1.0, 0.0, 0.0] }, Target::Point { position: [0.0, 5.0, 0.0] }],
            offsets: vec![Trs::IDENTITY, Trs::IDENTITY],
            active: 0,
        },
        properties: Default::default(),
    });
    // Active space 0: the bone sits at the first point.
    let mut pose = ScenePose::rest(&s);
    apply_constraints(&s, &mut pose);
    let m = pose.skeletons[0].world(&s.skeletons[0])[0];
    assert!((m[12] - 1.0).abs() < 1e-9 && m[13].abs() < 1e-9, "{:?}", &m[12..15]);
    // Switching the active space snaps it to the second point.
    s.rig.constraints[0].kind = ConstraintKind::ChildOf {
        spaces: vec![Target::Point { position: [1.0, 0.0, 0.0] }, Target::Point { position: [0.0, 5.0, 0.0] }],
        offsets: vec![Trs::IDENTITY, Trs::IDENTITY],
        active: 1,
    };
    let mut pose = ScenePose::rest(&s);
    apply_constraints(&s, &mut pose);
    let m = pose.skeletons[0].world(&s.skeletons[0])[0];
    assert!(m[12].abs() < 1e-9 && (m[13] - 5.0).abs() < 1e-9, "{:?}", &m[12..15]);
}

#[test]
fn blend_zero_keeps_fk_and_blend_one_reaches_the_target() {
    use bw_rig_engine::{ScenePose, apply_constraints};
    let mut s = scene();
    // blend 0: the chain stays at its FK (rest) locals.
    s.rig.ik_fk.push(IrIkFk { upper: key(10), lower: key(11), blend: 0.0 });
    let mut pose = ScenePose::rest(&s);
    apply_constraints(&s, &mut pose);
    assert_eq!(pose.skeletons[0].locals[0], Trs::IDENTITY);
    assert_eq!(pose.skeletons[0].locals[1], Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY });
    // blend 1: pure IK, the tip reaches the target point.
    s.rig.ik_fk[0].blend = 1.0;
    let mut pose = ScenePose::rest(&s);
    let st = apply_constraints(&s, &mut pose);
    let w = pose.skeletons[0].world(&s.skeletons[0]);
    let end = bw_math::mat4_transform_point(&w[1], [0.0, s.skeletons[0].bones[1].length, 0.0]);
    let d = bw_math::length(bw_math::sub(end, [0.0, 1.5, 0.5]));
    assert!(d < 1e-6, "tip at the target: {end:?} st={st:?}");
}

#[test]
fn stretch_is_an_undo_step_and_extends_unreachable_chains() {
    use bw_rig_engine::{ScenePose, apply_constraints};
    let mut d = Document::from_scene(scene(), None);
    let upper = key(10);
    let lower = key(11);
    d.set_stretch(upper, lower, Some(IrStretch { upper, lower, max: 2.0, squash: false })).unwrap();
    assert_eq!(d.scene.rig.stretch, vec![IrStretch { upper, lower, max: 2.0, squash: false }]);
    assert!(d.undo().unwrap());
    assert!(d.scene.rig.stretch.is_empty());
    // Out-of-reach target: without stretch the chain clamps, with it the
    // bones scale and the tip lands on the target.
    let mut s = scene();
    s.rig.constraints[0].kind = ConstraintKind::TwoBoneIk { target: Target::Point { position: [0.0, 3.0, 0.0] }, pole: None };
    let mut pose = ScenePose::rest(&s);
    let st = apply_constraints(&s, &mut pose);
    assert_eq!(st.unreached.len(), 1, "clamped without stretch: {st:?}");
    s.rig.stretch.push(IrStretch { upper, lower, max: 2.0, squash: false });
    let mut pose = ScenePose::rest(&s);
    let st = apply_constraints(&s, &mut pose);
    assert!(st.unreached.is_empty(), "{st:?}");
    let w = pose.skeletons[0].world(&s.skeletons[0]);
    let end = bw_math::mat4_transform_point(&w[1], [0.0, s.skeletons[0].bones[1].length, 0.0]);
    assert!(bw_math::length(bw_math::sub(end, [0.0, 3.0, 0.0])) < 1e-6, "tip at the stretched target: {end:?}");
}

#[test]
fn pose_library_saves_captures_and_blends_back() {
    use crate::document::BoneRef;
    use crate::pose_mode::PoseMode;
    let s = scene();
    let mut d = Document::from_scene(s.clone(), None);
    let mut pose = PoseMode::new(&s);
    // Move bone 0 off its rest transform.
    let moved = Trs { t: [0.3, 0.0, 0.0], ..Trs::IDENTITY };
    assert!(pose.set_local(BoneRef { skeleton: 0, bone: 0 }, moved));
    // Save captures every bone of the skeleton.
    let id = d.save_pose("test", &pose.fk).unwrap();
    assert_eq!(d.scene.rig.pose_library.len(), 1);
    let p = d.library_pose(id).unwrap().clone();
    assert_eq!(p.name, "test");
    assert_eq!(p.bones.len(), 2);
    assert_eq!(p.bones[0].pose, moved);
    // A second save under the same name is refused.
    assert!(d.save_pose("test", &pose.fk).is_err());
    // Undo removes it.
    assert!(d.undo().unwrap());
    assert!(d.scene.rig.pose_library.is_empty());
    d.set_library_pose(p.clone()).unwrap();
    // Reset, then blend fully back to the saved pose.
    pose.reset(&s);
    assert_eq!(pose.fk.skeletons[0].locals[0], Trs::IDENTITY);
    pose.apply_library(&s, &p, 1.0);
    assert_eq!(pose.fk.skeletons[0].locals[0], moved);
    // Half blend is the midpoint.
    pose.reset(&s);
    pose.apply_library(&s, &p, 0.5);
    let half = pose.fk.skeletons[0].locals[0].t;
    assert!((half[0] - 0.15).abs() < 1e-9, "{half:?}");
    // Removing it works.
    d.remove_library_pose(id).unwrap();
    assert!(d.scene.rig.pose_library.is_empty());
}