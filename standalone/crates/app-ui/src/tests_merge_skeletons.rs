//! Edit â†’ Merge skeletons in the Studio (ADR-0072): one undo step, exact
//! undo and redo, a refused merge changes nothing, nothing to merge says so.

use crate::document::Document;
use crate::studio::Studio;
use crate::tests::registry;
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrNode, IrScene, IrSkeleton};
use bw_math::Trs;

fn rig(id: u32, first: u32, name: &str) -> IrSkeleton {
    let at = |y: f64| Trs { t: [0.0, y, 0.0], ..Trs::IDENTITY };
    let mut sk = IrSkeleton {
        id,
        name: name.into(),
        bones: vec![IrBone::new(first, -1, "hips", at(1.0), 0.5), IrBone::new(first + 1, 0, "spine", at(0.5), 0.5)],
        root_count: 1,
    };
    sk.recount_roots();
    sk
}

fn key(skeleton: u32, bone_id: u32, v: f32) -> IrAnimChannel {
    IrAnimChannel {
        target: AnimTarget::Bone { skeleton, bone_id },
        path: AnimPath::Translation,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values: vec![0.0, 0.0, 0.0, v, 0.0, 0.0],
    }
}

fn scene(second_key: f32) -> IrScene {
    let node =
        |id, sk| IrNode { id, name: format!("arm{id}"), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(sk), tags: vec![], visible: true };
    IrScene {
        skeletons: vec![rig(1, 0, "a"), rig(2, 10, "b")],
        nodes: vec![node(1, 1), node(2, 2)],
        animations: vec![IrAnimationClip { name: "c".into(), channels: vec![key(1, 1, 0.5), key(2, 11, second_key)] }],
        ..Default::default()
    }
}

fn studio(s: IrScene) -> Studio {
    let mut st = Studio::new(registry());
    st.doc = Document::from_scene(s, None);
    st
}

#[test]
fn merge_is_one_undo_step_with_exact_undo_and_redo() {
    let before = scene(0.5);
    let mut s = studio(before.clone());
    s.merge_skeletons();
    assert!(s.status.starts_with("Merged skeletons: 2 -> 1, 2 bone(s) unified"), "{}", s.status);
    assert_eq!(s.doc.scene.skeletons.len(), 1);
    assert_eq!(s.doc.scene.animations[0].channels.len(), 1);
    assert_eq!(s.doc.history.undo_labels().len(), 1);
    assert!(s.doc.history.undo_labels().last().is_some_and(|l| *l == "Merge skeletons"), "{:?}", s.doc.history.undo_labels());
    let merged = s.doc.scene.clone();
    assert_eq!(s.doc.undo(), Ok(true));
    assert_eq!(s.doc.scene, before, "undo restores the scene exactly");
    assert_eq!(s.doc.redo(), Ok(true));
    assert_eq!(s.doc.scene, merged, "redo reapplies the same merge");
}

#[test]
fn a_conflict_changes_nothing_and_is_explained() {
    let before = scene(0.9);
    let mut s = studio(before.clone());
    s.merge_skeletons();
    assert!(s.status.starts_with("Nothing merged"), "{}", s.status);
    assert!(s.status.contains("differently"), "{}", s.status);
    assert_eq!(s.doc.scene, before);
    assert!(s.doc.history.undo_labels().is_empty());
    assert!(s.doc.notes.iter().any(|n| n.contains("ANIMATION_CONFLICT")), "{:?}", s.doc.notes);
}

#[test]
fn nothing_to_merge_says_so() {
    let mut one = scene(0.5);
    one.skeletons.pop();
    one.nodes.pop();
    one.animations[0].channels.pop();
    let mut s = studio(one.clone());
    s.merge_skeletons();
    assert!(s.status.starts_with("Nothing to merge"), "{}", s.status);
    assert_eq!(s.doc.scene, one);
}
