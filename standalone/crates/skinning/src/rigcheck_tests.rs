//! Rig checker tests: structural bone issues and per-mesh problems.

use super::*;
use bw_ir::{IrMesh, IrScene, IrSkinBinding, IrSkeleton};
use bw_ir::Influence;
use crate::validate::StressSettings;
use bw_math::{Mat4, Trs};

fn ident() -> Mat4 {
    let mut m = [0.0; 16];
    m[0] = 1.0;
    m[5] = 1.0;
    m[10] = 1.0;
    m[15] = 1.0;
    m
}

const SK: u32 = 4;
const MESH: u32 = 6;

fn bone(id: u32, parent: i32, name: &str, t: [f64; 3], length: f64) -> bw_ir::IrBone {
    bw_ir::IrBone::new(id, parent, name, Trs { t, ..Trs::IDENTITY }, length)
}

/// root → mid → tip all along +Y (collinear joints, deform leaf tip) plus a
/// zero-length root "zero".
fn dirty_scene() -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 };
    sk.bones.push(bone(0, -1, "root", [0.0; 3], 1.0));
    sk.bones.push(bone(1, 0, "mid", [0.0, 1.0, 0.0], 1.0));
    sk.bones.push(bone(2, 1, "tip", [0.0, 1.0, 0.0], 1.0));
    sk.bones.push(bone(3, -1, "zero", [0.0; 3], 0.0));
    sk.recount_roots();
    let m = IrMesh {
        id: MESH,
        name: "body".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2, 0, 2, 3],
        skin: Some(IrSkinBinding {
            skeleton: SK,
            influences_per_vertex: vec![
                vec![],
                vec![Influence { bone_index: 0, weight: 1.0 }],
                vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }],
                vec![Influence { bone_index: 0, weight: 1.0 }],
            ],
            inverse_bind_matrices: vec![ident(); 4],
        }),
        ..Default::default()
    };
    IrScene { skeletons: vec![sk], meshes: vec![m], ..Default::default() }
}

#[test]
fn dirty_scene_flags_leaf_zero_length_and_collinear_joints() {
    let r = check_rig(&dirty_scene(), 1, StressSettings::default());
    let codes: Vec<(u32, BoneIssue)> = r.bone_issues.iter().map(|e| (e.bone, e.code)).collect();
    assert_eq!(
        codes,
        vec![
            (1, BoneIssue::CollinearJoint),
            (2, BoneIssue::LeafDeform),
            (2, BoneIssue::CollinearJoint),
            (3, BoneIssue::LeafDeform),
            (3, BoneIssue::ZeroLength),
        ]
    );
    assert!(!r.is_clean());
    assert_eq!(r.bones, 4);
    assert_eq!(r.skeletons, 1);
}

#[test]
fn dirty_scene_reports_unweighted_and_over_limit_vertices() {
    let r = check_rig(&dirty_scene(), 1, StressSettings::default());
    assert_eq!(r.mesh_issues.len(), 1);
    let m = &r.mesh_issues[0];
    assert_eq!(m.mesh, MESH);
    assert_eq!(m.check.unweighted, vec![0]);
    assert_eq!(m.check.over_limit, vec![2]);
}

#[test]
fn clean_chain_and_fully_weighted_mesh_report_nothing() {
    let qz = bw_math::quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
    let qx = bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], std::f64::consts::FRAC_PI_2);
    let mut sk = IrSkeleton { id: SK, name: "rig".into(), bones: vec![], root_count: 0 };
    // World directions +Y, -X, +Z, -Y, -Y: no two consecutive joints collinear.
    sk.bones.push(bone(0, -1, "root", [0.0; 3], 1.0));
    sk.bones.push(bw_ir::IrBone::new(1, 0, "side", Trs { t: [1.0, 0.0, 0.0], r: qz, ..Trs::IDENTITY }, 1.0));
    sk.bones.push(bw_ir::IrBone::new(2, 1, "up", Trs { t: [0.0, 1.0, 0.0], r: qx, ..Trs::IDENTITY }, 1.0));
    let mut end = bw_ir::IrBone::new(3, 2, "end", Trs { t: [0.0, 1.0, 0.0], r: qx, ..Trs::IDENTITY }, 1.0);
    end.deform = false;
    sk.bones.push(end);
    let mut tip = bw_ir::IrBone::new(4, 3, "tip", Trs { t: [0.0, 1.0, 0.0], r: qx, ..Trs::IDENTITY }, 1.0);
    tip.deform = false;
    sk.bones.push(tip);
    sk.recount_roots();
    let m = IrMesh {
        id: MESH,
        name: "body".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2, 0, 2, 3],
        skin: Some(IrSkinBinding {
            skeleton: SK,
            // Identical three-bone weights on every vertex: any bone rotation
            // moves the whole mesh rigidly, so no triangle collapses.
            influences_per_vertex: vec![vec![
                Influence { bone_index: 0, weight: 1.0 / 3.0 },
                Influence { bone_index: 1, weight: 1.0 / 3.0 },
                Influence { bone_index: 2, weight: 1.0 / 3.0 },
            ]; 4],
            inverse_bind_matrices: vec![ident(); 5],
        }),
        ..Default::default()
    };
    let scene = IrScene { skeletons: vec![sk], meshes: vec![m], ..Default::default() };
    let r = check_rig(&scene, 4, StressSettings::default());
    assert!(r.bone_issues.is_empty(), "unexpected: {:?}", r.bone_issues);
    assert!(r.is_clean(), "mesh issues: {:?}", r.mesh_issues);
}