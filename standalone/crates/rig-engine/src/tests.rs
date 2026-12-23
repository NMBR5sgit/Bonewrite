use super::*;
use bw_ir::{Influence, IrBlendShape, IrBone, IrMesh, IrNode, IrScene, IrSkeleton, IrSkinBinding};
use bw_math::{Mat4, Trs, mat4_inverse, quat_from_axis_angle};
use std::f64::consts::FRAC_PI_2;

fn t(x: f64, y: f64, z: f64) -> Trs {
    Trs { t: [x, y, z], ..Trs::IDENTITY }
}

fn chain() -> IrSkeleton {
    let mut sk = IrSkeleton {
        id: 7,
        name: "rig".into(),
        bones: vec![IrBone::new(10, -1, "root", Trs::IDENTITY, 1.0), IrBone::new(11, 0, "tip", t(0.0, 1.0, 0.0), 1.0)],
        root_count: 0,
    };
    sk.recount_roots();
    sk
}

fn ibms(sk: &IrSkeleton) -> Vec<Mat4> {
    sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect()
}

fn inf(b: u32, w: f32) -> Influence {
    Influence { bone_index: b, weight: w }
}

fn scene() -> IrScene {
    let sk = chain();
    let mesh = IrMesh {
        id: 3,
        name: "m".into(),
        positions: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        indices: vec![0, 1, 2],
        skin: Some(IrSkinBinding {
            skeleton: 7,
            influences_per_vertex: vec![vec![inf(0, 1.0)], vec![inf(1, 1.0)], vec![inf(0, 0.5), inf(1, 0.5)]],
            inverse_bind_matrices: ibms(&sk),
        }),
        ..Default::default()
    };
    let node = IrNode {
        id: 0,
        name: "body".into(),
        parent: None,
        local: Trs::IDENTITY,
        mesh: Some(3),
        skeleton: Some(7),
        tags: vec![],
        visible: true,
    };
    IrScene { nodes: vec![node], meshes: vec![mesh], skeletons: vec![sk], ..Default::default() }
}

fn near(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-5)
}

#[test]
fn bind_pose_reproduces_the_mesh() {
    let s = scene();
    let mut out = Deformed::default();
    let stats = deform_mesh(&s, 0, &ScenePose::rest(&s), None, None, &mut out).unwrap();
    assert_eq!(stats, SkinStats { vertices: 3, max_influences: 2, ..Default::default() });
    for (a, b) in out.positions.iter().zip(&s.meshes[0].positions) {
        assert!(near(*a, *b), "{a:?} vs {b:?}");
    }
    assert_eq!(out.normals, s.meshes[0].normals);
}

#[test]
fn rotating_the_root_moves_everything_rigidly() {
    let s = scene();
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].r = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
    let mut out = Deformed::default();
    deform_mesh(&s, 0, &pose, None, None, &mut out).unwrap();
    // +90° about Z: (x, y) → (-y, x).
    assert!(near(out.positions[0], [0.0, 1.0, 0.0]), "{:?}", out.positions[0]);
    assert!(near(out.positions[1], [-2.0, 0.0, 0.0]), "{:?}", out.positions[1]);
    assert!(near(out.positions[2], [-1.0, 0.0, 0.0]), "{:?}", out.positions[2]);
    assert!(near(out.normals[0], [0.0, 1.0, 0.0]));
}

#[test]
fn child_rotation_blends_shared_vertices() {
    let s = scene();
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].r = quat_from_axis_angle([0.0, 0.0, 1.0], FRAC_PI_2);
    let mut out = Deformed::default();
    deform_mesh(&s, 0, &pose, None, None, &mut out).unwrap();
    assert!(near(out.positions[0], [1.0, 0.0, 0.0]), "root-only vertex unmoved");
    // Tip-weighted (0,2,0) rotates about the joint at (0,1,0): → (-1,1,0).
    assert!(near(out.positions[1], [-1.0, 1.0, 0.0]), "{:?}", out.positions[1]);
    // The joint vertex is fixed under both bones.
    assert!(near(out.positions[2], [0.0, 1.0, 0.0]), "{:?}", out.positions[2]);
    // Its normal is the normalised average of +X and +Y.
    let h = std::f32::consts::FRAC_1_SQRT_2;
    assert!(near(out.normals[2], [h, h, 0.0]), "{:?}", out.normals[2]);
}

#[test]
fn ibm_count_mismatch_falls_back_to_bind_pose() {
    let mut s = scene();
    s.meshes[0].skin.as_mut().unwrap().inverse_bind_matrices.clear();
    let mut out = Deformed::default();
    deform_mesh(&s, 0, &ScenePose::rest(&s), None, None, &mut out).unwrap();
    assert!(near(out.positions[1], [0.0, 2.0, 0.0]));
}

#[test]
fn cache_normalises_and_counts_bad_influences() {
    let skin = IrSkinBinding {
        skeleton: 0,
        influences_per_vertex: vec![
            vec![inf(0, 0.2), inf(1, 0.2)],
            vec![inf(9, 1.0), inf(0, f32::NAN), inf(1, -0.5)],
            vec![],
        ],
        inverse_bind_matrices: vec![],
    };
    // Four vertices but only three influence lists: the last is unweighted.
    let c = SkinCache::new(&skin, 4, 2);
    assert_eq!(c.stats, SkinStats { vertices: 4, unweighted: 3, renormalized: 1, invalid_influences: 3, max_influences: 2 });
    let w: Vec<(u32, f32)> = c.influences(0).collect();
    assert_eq!(w, [(0, 0.5), (1, 0.5)]);
    assert_eq!(c.influences(1).count(), 0);
    assert_eq!(c.influences(99).count(), 0);

    // Unweighted vertices keep their position; extra positions are copied.
    let pal = vec![[0.0f32; 16]; 2];
    let (mut p, mut n) = (Vec::new(), Vec::new());
    c.deform(&pal, &[[1.0, 2.0, 3.0]; 5], &[], &mut p, &mut n);
    assert_eq!(p[0], [0.0; 3], "zero palette collapses weighted vertex");
    assert_eq!(&p[1..], &[[1.0, 2.0, 3.0]; 4]);
    assert!(n.is_empty());
}

#[test]
fn morphs_use_explicit_then_default_weights() {
    let base = vec![[0.0f32; 3]; 2];
    let shapes = vec![
        IrBlendShape { name: "a".into(), position_deltas: vec![[1.0, 0.0, 0.0]; 2], normal_deltas: None, default_weight: 0.0 },
        IrBlendShape { name: "b".into(), position_deltas: vec![[0.0, 1.0, 0.0]; 2], normal_deltas: None, default_weight: 0.25 },
        IrBlendShape { name: "bad".into(), position_deltas: vec![[9.0; 3]; 1], normal_deltas: None, default_weight: 1.0 },
    ];
    let mut out = Vec::new();
    assert_eq!(apply_morphs(&base, &shapes, Some(&[0.5]), &mut out), 2);
    assert_eq!(out, vec![[0.5, 0.25, 0.0]; 2]);
    assert_eq!(apply_morphs(&base, &shapes, Some(&[f32::NAN, 1.0]), &mut out), 1);
    assert_eq!(out, vec![[0.0, 1.0, 0.0]; 2]);
}

#[test]
fn morphs_apply_before_skinning() {
    let mut s = scene();
    s.meshes[0].blend_shapes.push(IrBlendShape {
        name: "up".into(),
        position_deltas: vec![[0.0, 0.0, 1.0]; 3],
        normal_deltas: None,
        default_weight: 1.0,
    });
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].r = quat_from_axis_angle([1.0, 0.0, 0.0], FRAC_PI_2);
    let mut out = Deformed::default();
    deform_mesh(&s, 0, &pose, None, None, &mut out).unwrap();
    // (1,0,1) rotated +90° about X: (x, y, z) → (x, -z, y).
    assert!(near(out.positions[0], [1.0, -1.0, 0.0]), "{:?}", out.positions[0]);
}

#[test]
fn unskinned_mesh_is_morphed_only() {
    let mut s = scene();
    s.meshes[0].skin = None;
    let mut out = Deformed::default();
    assert!(deform_mesh(&s, 0, &ScenePose::default(), None, None, &mut out).is_none());
    assert_eq!(out.morphed, s.meshes[0].positions);
    assert!(deform_mesh(&s, 5, &ScenePose::default(), None, None, &mut out).is_none());
}

#[test]
fn pose_tolerates_bad_parents_and_short_locals() {
    let mut sk = chain();
    sk.bones.push(IrBone::new(12, 5, "orphan", t(3.0, 0.0, 0.0), 1.0));
    let w = Pose { locals: vec![t(1.0, 0.0, 0.0)] }.world(&sk);
    assert_eq!(w.len(), 3);
    assert_eq!([w[1][12], w[1][13]], [1.0, 1.0], "child of the moved root, rest local");
    assert_eq!(w[2][12], 3.0, "forward parent treated as root");
}

#[test]
fn node_worlds_follow_ids_and_cut_cycles() {
    let node = |id, parent, x| IrNode {
        id,
        name: format!("n{id}"),
        parent,
        local: t(x, 0.0, 0.0),
        mesh: None,
        skeleton: None,
        tags: vec![],
        visible: true,
    };
    let s = IrScene {
        // Child listed before its parent; ids are not indices.
        nodes: vec![node(20, Some(10), 1.0), node(10, None, 2.0), node(30, Some(99), 4.0), node(40, Some(50), 8.0), node(50, Some(40), 16.0)],
        ..Default::default()
    };
    let w = node_world_matrices(&s);
    let x: Vec<f64> = w.iter().map(|m| m[12]).collect();
    assert_eq!(&x[..3], &[3.0, 2.0, 4.0]);
    // A 40↔50 cycle: one of them becomes a root, the other is its child.
    assert!(x[3..] == [8.0, 24.0] || x[3..] == [24.0, 16.0], "{x:?}");
}

#[test]
fn deformation_is_deterministic() {
    let s = scene();
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].r = quat_from_axis_angle([0.3, 0.5, 0.8], 1.1);
    let (mut a, mut b) = (Deformed::default(), Deformed::default());
    deform_mesh(&s, 0, &pose, None, None, &mut a).unwrap();
    deform_mesh(&s, 0, &pose, None, None, &mut b).unwrap();
    let bits = |d: &Deformed| d.positions.iter().flatten().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&a), bits(&b));
}

/// P0-5 budget: 100k vertices × 4 influences must skin well inside one
/// 30 fps frame (33 ms). Asserted in optimised builds only; debug builds
/// still exercise the path.
#[test]
fn hundred_thousand_vertices_fit_the_frame_budget() {
    const N: usize = 100_000;
    let mut sk = IrSkeleton { id: 0, name: "big".into(), bones: vec![IrBone::new(0, -1, "b0", Trs::IDENTITY, 1.0)], root_count: 1 };
    for i in 1..64 {
        sk.bones.push(IrBone::new(i, i as i32 - 1, format!("b{i}"), t(0.0, 0.1, 0.0), 0.1));
    }
    let skin = IrSkinBinding {
        skeleton: 0,
        influences_per_vertex: (0..N).map(|v| (0..4).map(|k| inf(((v + k * 7) % 64) as u32, 0.25)).collect()).collect(),
        inverse_bind_matrices: ibms(&sk),
    };
    let positions: Vec<[f32; 3]> = (0..N).map(|v| [v as f32 * 1e-4, (v % 640) as f32 * 1e-2, 0.0]).collect();
    let normals = vec![[0.0f32, 0.0, 1.0]; N];
    let cache = SkinCache::new(&skin, N, sk.bones.len());
    let mut pose = Pose::rest(&sk);
    for l in &mut pose.locals {
        l.r = quat_from_axis_angle([0.0, 0.0, 1.0], 0.05);
    }
    let pal = palette(&sk, &pose.world(&sk), &skin.inverse_bind_matrices);
    let (mut p, mut n) = (Vec::new(), Vec::new());
    cache.deform(&pal, &positions, &normals, &mut p, &mut n);
    let runs = 5;
    let start = std::time::Instant::now();
    for _ in 0..runs {
        cache.deform(&pal, &positions, &normals, &mut p, &mut n);
    }
    let per = start.elapsed() / runs;
    assert_eq!(p.len(), N);
    if !cfg!(debug_assertions) {
        assert!(per.as_secs_f64() < 0.033 / 2.0, "LBS took {per:?} per frame");
    }
    eprintln!("LBS 100k verts x4: {per:?} per deform");
}

/// Threaded LBS and DQS are bit-identical to the sequential run for every
/// thread count, with and without normals, on a mesh big enough to split
/// into several chunks (ADR-0040), including unweighted vertices and
/// out-of-range bones.
#[test]
fn threaded_deform_is_bit_identical_to_sequential() {
    const N: usize = 150_001; // odd: uneven chunk sizes, > 4 x MIN_PER_THREAD
    let mut sk = IrSkeleton { id: 0, name: "big".into(), bones: vec![IrBone::new(0, -1, "b0", Trs::IDENTITY, 1.0)], root_count: 1 };
    for i in 1..40 {
        sk.bones.push(IrBone::new(i, i as i32 - 1, format!("b{i}"), t(0.0, 0.1, 0.0), 0.1));
    }
    let skin = IrSkinBinding {
        skeleton: 0,
        influences_per_vertex: (0..N)
            .map(|v| match v % 11 {
                0 => Vec::new(),
                1 => vec![inf(99, 1.0)],
                _ => (0..1 + v % 4).map(|k| inf(((v * 3 + k * 7) % 40) as u32, 0.1 + 0.07 * k as f32)).collect(),
            })
            .collect(),
        inverse_bind_matrices: ibms(&sk),
    };
    let positions: Vec<[f32; 3]> = (0..N).map(|v| [v as f32 * 1e-4, (v % 640) as f32 * 1e-2, (v % 7) as f32 * 0.3]).collect();
    let normals: Vec<[f32; 3]> = (0..N).map(|v| [(v % 3) as f32 - 1.0, 1.0, (v % 5) as f32 * 0.1]).collect();
    let cache = SkinCache::new(&skin, N, sk.bones.len());
    let mut pose = Pose::rest(&sk);
    for (i, l) in pose.locals.iter_mut().enumerate() {
        l.r = quat_from_axis_angle([0.3, 0.5, 0.8], 0.02 + 0.01 * (i % 5) as f64);
    }
    let pal = palette(&sk, &pose.world(&sk), &skin.inverse_bind_matrices);
    let bits = |v: &[[f32; 3]]| v.iter().flat_map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
    for with_normals in [true, false] {
        let nrm: &[[f32; 3]] = if with_normals { &normals } else { &[] };
        let (mut p1, mut n1) = (Vec::new(), Vec::new());
        cache.deform_threads(&pal, &positions, nrm, &mut p1, &mut n1, 1);
        let (mut d1, mut dn1) = (Vec::new(), Vec::new());
        cache.deform_dqs_threads(&pal, &positions, nrm, &mut d1, &mut dn1, 1);
        assert_ne!(bits(&p1), bits(&positions), "the pose must actually move vertices");
        for threads in [2, 3, 4, 8, 64] {
            let (mut p, mut n) = (Vec::new(), Vec::new());
            cache.deform_threads(&pal, &positions, nrm, &mut p, &mut n, threads);
            assert_eq!((bits(&p), bits(&n)), (bits(&p1), bits(&n1)), "LBS threads {threads} normals {with_normals}");
            let (mut d, mut dn) = (Vec::new(), Vec::new());
            cache.deform_dqs_threads(&pal, &positions, nrm, &mut d, &mut dn, threads);
            assert_eq!((bits(&d), bits(&dn)), (bits(&d1), bits(&dn1)), "DQS threads {threads} normals {with_normals}");
        }
    }
}

fn radius_xz(p: [f32; 3]) -> f32 {
    (p[0] * p[0] + p[2] * p[2]).sqrt()
}

#[test]
fn dqs_matches_lbs_for_rigid_and_bind_poses() {
    let s = scene();
    let (mut a, mut b) = (Deformed::default(), Deformed::default());
    deform_mesh_with(&s, 0, &ScenePose::rest(&s), None, None, SkinMethod::DualQuaternion, &mut a).unwrap();
    for (x, y) in a.positions.iter().zip(&s.meshes[0].positions) {
        assert!(near(*x, *y), "{x:?} vs {y:?}");
    }
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[0].r = quat_from_axis_angle([0.0, 0.0, 1.0], 1.1);
    pose.skeletons[0].locals[0].t = [0.5, -2.0, 3.0];
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::Linear, &mut a).unwrap();
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::DualQuaternion, &mut b).unwrap();
    for (x, y) in a.positions.iter().zip(&b.positions) {
        assert!(near(*x, *y), "{x:?} vs {y:?}");
    }
    for (x, y) in a.normals.iter().zip(&b.normals) {
        assert!(near(*x, *y), "{x:?} vs {y:?}");
    }
}

#[test]
fn dqs_avoids_the_candy_wrapper_collapse() {
    let mut s = scene();
    // A vertex on a ring around the joint, half on each bone.
    s.meshes[0].positions[2] = [0.3, 1.0, 0.0];
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::PI * 0.999);
    let (mut lbs, mut dqs) = (Deformed::default(), Deformed::default());
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::Linear, &mut lbs).unwrap();
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::DualQuaternion, &mut dqs).unwrap();
    assert!(radius_xz(lbs.positions[2]) < 0.01, "LBS collapses: {:?}", lbs.positions[2]);
    assert!((radius_xz(dqs.positions[2]) - 0.3).abs() < 1e-4, "DQS keeps the radius: {:?}", dqs.positions[2]);
    assert!((dqs.positions[2][1] - 1.0).abs() < 1e-5);
    // Repeatable bit for bit.
    let mut again = Deformed::default();
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::DualQuaternion, &mut again).unwrap();
    assert_eq!(again.positions, dqs.positions);
}

#[test]
fn dqs_applies_bone_scale() {
    let s = scene();
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].s = [2.0, 2.0, 2.0];
    let (mut lbs, mut dqs) = (Deformed::default(), Deformed::default());
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::Linear, &mut lbs).unwrap();
    deform_mesh_with(&s, 0, &pose, None, None, SkinMethod::DualQuaternion, &mut dqs).unwrap();
    // Single-influence vertices agree exactly with LBS.
    assert!(near(lbs.positions[1], dqs.positions[1]), "{:?} vs {:?}", lbs.positions[1], dqs.positions[1]);
    assert!(near(dqs.positions[1], [0.0, 3.0, 0.0]), "{:?}", dqs.positions[1]);
}