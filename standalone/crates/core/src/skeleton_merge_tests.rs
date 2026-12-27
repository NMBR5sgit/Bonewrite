//! Skeleton merge tests (ADR-0072) on in-code scenes: the name-based rule,
//! deformation equality before and after at several times, per-binding
//! inverse bind matrices, every kind of bone reference, the refusals and
//! exact undo/redo.

use super::*;
use bw_ir::{AnimPath, IrNode, IssueLevel, Influence, Interpolation, IrConstraint, IrMesh};
use bw_math::{mat4_inverse, quat_from_axis_angle};
use bw_rig_engine::{Deformed, deform_mesh, sample_clip};

fn at(t: [f64; 3]) -> Trs {
    Trs { t, ..Trs::IDENTITY }
}

/// hips -> spine -> head (+ `extra` named bones under the head); ids start at `first`.
fn skeleton(id: SkeletonId, first: u32, extra: &[&str]) -> IrSkeleton {
    let mut bones = vec![
        IrBone::new(first, -1, "hips", at([0.0, 1.0, 0.0]), 0.5),
        IrBone::new(first + 1, 0, "spine", at([0.0, 0.5, 0.0]), 0.5),
        IrBone::new(first + 2, 1, "head", at([0.0, 0.5, 0.0]), 0.3),
    ];
    for (k, n) in extra.iter().enumerate() {
        bones.push(IrBone::new(first + 3 + k as u32, 2, *n, at([0.0, 0.3, 0.0]), 0.2));
    }
    let mut sk = IrSkeleton { id, name: format!("rig{id}"), bones, root_count: 1 };
    sk.recount_roots();
    sk
}

fn ibms(sk: &IrSkeleton) -> Vec<Mat4> {
    sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect()
}

/// A tall quad strip skinned to hips/spine/head with a blend by height.
fn mesh(id: MeshId, sk: &IrSkeleton, dx: f32) -> IrMesh {
    let positions: Vec<[f32; 3]> = (0..8).map(|i| [dx + (i % 2) as f32 * 0.2, 1.0 + (i / 2) as f32 * 0.3, 0.0]).collect();
    let influences = positions
        .iter()
        .map(|p| {
            let u = ((p[1] - 1.0) / 0.9).clamp(0.0, 1.0);
            vec![Influence { bone_index: 1, weight: 1.0 - u }, Influence { bone_index: 2, weight: u }]
        })
        .collect();
    IrMesh {
        id,
        name: format!("m{id}"),
        positions,
        indices: vec![0, 1, 2, 2, 1, 3, 2, 3, 4, 4, 3, 5, 4, 5, 6, 6, 5, 7],
        skin: Some(IrSkinBinding { skeleton: sk.id, influences_per_vertex: influences, inverse_bind_matrices: ibms(sk) }),
        ..Default::default()
    }
}

fn bend(sk: SkeletonId, bone_id: u32, angle: f64) -> IrAnimChannel {
    IrAnimChannel {
        target: AnimTarget::Bone { skeleton: sk, bone_id },
        path: AnimPath::Rotation,
        interpolation: Interpolation::Linear,
        times: vec![0.0, 1.0],
        values: [quat_from_axis_angle([1.0, 0.0, 0.0], 0.0), quat_from_axis_angle([1.0, 0.0, 0.0], angle)].iter().flat_map(|q| q.map(|v| v as f32)).collect(),
    }
}

fn node(id: NodeId, name: &str, mesh: Option<MeshId>, skeleton: Option<SkeletonId>) -> IrNode {
    IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true }
}

/// Two copies of one rig: ids 0.. and 10.., the second with a `tail`-like extra bone.
fn two_copies() -> IrScene {
    let (a, b) = (skeleton(1, 0, &[]), skeleton(2, 10, &["jaw"]));
    let clip = IrAnimationClip { name: "wave".into(), channels: vec![bend(1, 1, 0.8), bend(2, 11, 0.8)] };
    IrScene {
        meshes: vec![mesh(1, &a, 0.0), mesh(2, &b, 1.0)],
        nodes: vec![node(1, "a", Some(1), Some(1)), node(2, "b", Some(2), Some(2))],
        skeletons: vec![a, b],
        animations: vec![clip],
        ..Default::default()
    }
}

fn deformed(s: &IrScene, t: f32) -> Vec<Vec<[f32; 3]>> {
    let sample = sample_clip(s, &s.animations[0], t);
    (0..s.meshes.len())
        .map(|i| {
            let mut out = Deformed::default();
            deform_mesh(s, i, &sample.pose, None, None, &mut out).expect("skinned");
            out.positions
        })
        .collect()
}

fn merge(s: &IrScene) -> Merged {
    merge_skeletons(s, &MergeOptions::default()).unwrap_or_else(|e| panic!("{e}"))
}

/// Apply, check the scene validates and that undo/redo are exact.
fn apply(s: &IrScene, m: &Merged) -> IrScene {
    let mut t = s.clone();
    let inv = m.cmd.clone().apply(&mut t).unwrap_or_else(|e| panic!("{e}"));
    let after = t.clone();
    let problems: Vec<_> = bw_ir::validate(&after).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
    assert!(problems.is_empty(), "{problems:?}");
    let redo = inv.apply(&mut t).expect("undo");
    assert_eq!(&t, s, "undo restores the scene exactly");
    redo.apply(&mut t).expect("redo");
    assert_eq!(t, after, "redo is deterministic");
    after
}

#[test]
fn same_names_become_one_skeleton_and_meshes_deform_identically() {
    let s = two_copies();
    let m = merge(&s);
    assert_eq!((m.report.skeletons_before, m.report.skeletons_after, m.report.bones_unified), (2, 1, 3), "{:?}", m.report.lines());
    assert!(m.report.skipped.is_empty());
    let after = apply(&s, &m);
    assert_eq!(after.skeletons.len(), 1);
    let sk = &after.skeletons[0];
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["hips", "spine", "head", "jaw"], "union, first copy's order then new bones");
    // Both meshes bind the merged skeleton with one IBM per bone, and the nodes follow.
    assert!(after.meshes.iter().all(|m| m.skin.as_ref().is_some_and(|k| k.skeleton == sk.id && k.inverse_bind_matrices.len() == 4)));
    assert!(after.nodes.iter().all(|n| n.skeleton == Some(sk.id)));
    // One channel per joint, not one per copy.
    assert_eq!(after.animations[0].channels.len(), 1);
    for t in [0.0, 0.25, 0.6, 1.0] {
        let (before, now) = (deformed(&s, t), deformed(&after, t));
        for (mb, mn) in before.iter().zip(&now) {
            for (p, q) in mb.iter().zip(mn) {
                assert!((0..3).all(|k| (p[k] - q[k]).abs() <= 1e-6), "t={t}: {p:?} vs {q:?}");
            }
        }
    }
}

#[test]
fn each_binding_keeps_its_own_inverse_bind_matrices() {
    let mut s = two_copies();
    // The second mesh was bound against a lifted bind pose: its matrices differ.
    let skin = s.meshes[1].skin.as_mut().unwrap();
    skin.inverse_bind_matrices[1][12] += 0.25;
    let own = skin.inverse_bind_matrices.clone();
    let m = merge(&s);
    let after = apply(&s, &m);
    let (a, b) = (after.meshes[0].skin.as_ref().unwrap(), after.meshes[1].skin.as_ref().unwrap());
    assert_eq!(a.inverse_bind_matrices[1], ibms(&s.skeletons[0])[1]);
    assert_eq!(&b.inverse_bind_matrices[..3], &own[..3], "the second mesh's own matrices survive");
    assert_ne!(a.inverse_bind_matrices[1], b.inverse_bind_matrices[1]);
    // Its pose-time deformation is the same as before the merge, too.
    for t in [0.0, 0.5, 1.0] {
        let (before, now) = (deformed(&s, t), deformed(&after, t));
        for (mb, mn) in before.iter().zip(&now) {
            for (p, q) in mb.iter().zip(mn) {
                assert!((0..3).all(|k| (p[k] - q[k]).abs() <= 1e-6), "t={t}: {p:?} vs {q:?}");
            }
        }
    }
}

#[test]
fn conflicting_animation_is_reported_and_blocks_the_merge() {
    let mut s = two_copies();
    s.animations[0].channels[1] = bend(2, 11, 1.4);
    let m = merge(&s);
    assert!(m.is_noop());
    assert_eq!(m.report.skeletons_after, 2);
    assert_eq!(m.report.skipped.len(), 1);
    assert_eq!(m.report.skipped[0].code, "ANIMATION_CONFLICT", "{:?}", m.report.lines());
    let mut t = s.clone();
    m.cmd.apply(&mut t).unwrap();
    assert_eq!(t, s, "a refused merge changes nothing");

    // Animated on one copy only is just as unsafe.
    let mut s = two_copies();
    s.animations[0].channels.pop();
    assert_eq!(merge(&s).report.skipped[0].code, "ANIMATION_ONE_SIDED");
}

#[test]
fn different_rest_transforms_or_properties_are_not_the_same_bone() {
    let mut s = two_copies();
    s.skeletons[1].bones[1].rest_local.t[1] = 0.6;
    s.skeletons[1].bones[1].bind_local.t[1] = 0.6;
    assert_eq!(merge(&s).report.skipped[0].code, "BONE_TRANSFORM_DIFFERS");
    let mut s = two_copies();
    s.skeletons[1].bones[2].role = bw_ir::BoneRole::Spine;
    assert_eq!(merge(&s).report.skipped[0].code, "BONE_PROPS_DIFFER");
    // Different world transforms of the carrying node.
    let mut s = two_copies();
    s.nodes[1].local.t = [3.0, 0.0, 0.0];
    assert_eq!(merge(&s).report.skipped[0].code, "SKELETON_WORLD_DIFFERS");
    // Different names share nothing: nothing to merge, nothing to report.
    let mut s = two_copies();
    s.skeletons[1].bones.iter_mut().for_each(|b| b.name.push('2'));
    let m = merge(&s);
    assert!(m.is_noop() && m.report.skipped.is_empty());
}

#[test]
fn duplicate_paths_make_a_skeleton_ineligible() {
    let mut s = two_copies();
    s.skeletons[1].bones[3].name = "head".into();
    s.skeletons[1].bones[3].parent_index = 1;
    assert_eq!(merge(&s).report.skipped[0].code, "BONE_PATH_NOT_UNIQUE");
}

#[test]
fn every_reference_to_a_bone_is_remapped() {
    let mut s = two_copies();
    // The second skeleton's ids are 10.., so a clash is not a coincidence: a
    // bone only it has (jaw, id 13) must keep a unique id and its references.
    s.rig.constraints.push(IrConstraint {
        id: 1,
        name: "limit".into(),
        owner: BoneKey { skeleton: 2, bone: 13 },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::CopyTransform {
            source: Target::Bone { skeleton: 2, bone: 12 },
            location: true,
            rotation: true,
            scale: false,
        },
        properties: Default::default(),
    });
    s.rig.selection_sets.push(SelectionSet {
        name: "upper".into(),
        bones: vec![BoneKey { skeleton: 1, bone: 2 }, BoneKey { skeleton: 2, bone: 12 }, BoneKey { skeleton: 2, bone: 13 }],
    });
    s.rig.rigid.push(bw_ir::IrRigidAttachment { mesh: 2, island: None, skeleton: 2, bone_id: 13 });
    s.skeletons[1].bones[3].symmetry_partner = Some(12);
    s.extensions.data.insert("gltf:bone:1:13:extras".into(), serde_json::json!({ "k": 1 }));
    s.extensions.data.insert("x:ref".into(), serde_json::json!({ "$bw": "bone", "skeleton": 1, "id": 12 }));
    let m = merge(&s);
    let after = apply(&s, &m);
    let sk = &after.skeletons[0];
    let jaw = sk.bones.iter().find(|b| b.name == "jaw").unwrap();
    assert!(sk.bones.iter().filter(|b| b.id == jaw.id).count() == 1);
    let c = &after.rig.constraints[0];
    assert_eq!((c.owner.skeleton, c.owner.bone), (sk.id, jaw.id));
    let head = sk.bones.iter().find(|b| b.name == "head").unwrap();
    assert!(matches!(&c.kind, ConstraintKind::CopyTransform { source: Target::Bone { skeleton, bone }, .. } if (*skeleton, *bone) == (sk.id, head.id)));
    assert_eq!(
        after.rig.selection_sets[0].bones,
        vec![BoneKey { skeleton: sk.id, bone: head.id }, BoneKey { skeleton: sk.id, bone: jaw.id }],
        "the repeat is dropped"
    );
    assert_eq!((after.rig.rigid[0].skeleton, after.rig.rigid[0].bone_id), (sk.id, jaw.id));
    assert_eq!(jaw.symmetry_partner, Some(head.id));
    assert!(after.extensions.data.keys().any(|k| k == &format!("gltf:bone:0:{}:extras", jaw.id)), "{:?}", after.extensions.data.keys().collect::<Vec<_>>());
    assert_eq!(after.extensions.data["x:ref"]["id"], head.id);
}

#[test]
fn merging_twice_and_a_single_skeleton_are_no_ops() {
    let s = two_copies();
    let once = apply(&s, &merge(&s));
    assert!(merge(&once).is_noop());
    let single = IrScene { skeletons: vec![skeleton(1, 0, &[])], ..Default::default() };
    assert!(merge(&single).is_noop());
}

#[test]
fn three_copies_fold_into_the_first_and_output_is_deterministic() {
    let mut s = two_copies();
    let c = skeleton(3, 20, &["tail"]);
    s.meshes.push(mesh(3, &c, 2.0));
    s.nodes.push(node(3, "c", Some(3), Some(3)));
    s.animations[0].channels.push(bend(3, 21, 0.8));
    s.skeletons.push(c);
    let (m1, m2) = (merge(&s), merge(&s));
    assert_eq!(m1, m2);
    let after = apply(&s, &m1);
    assert_eq!(after.skeletons.len(), 1);
    assert_eq!(after.skeletons[0].bones.len(), 5);
    assert_eq!(m1.report.merged[0].merged, vec![2, 3]);
}
