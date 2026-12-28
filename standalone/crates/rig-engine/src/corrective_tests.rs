//! Corrective blend shapes (ADR-0078 slice 2).

use crate::corrective::*;
use crate::{Deformed, ScenePose, SkinMethod, deform_mesh_with};
use bw_ir::{Influence, IrBlendShape, IrBone, IrMesh, IrScene, IrSkeleton, IrSkinBinding};
use bw_math::{Trs, mat4_inverse, quat_from_axis_angle};

/// Two bones up +Y and a ring of 8 vertices around the joint, half on each
/// bone, plus a cap vertex on each bone; triangles fan the ring to the caps.
fn scene() -> IrScene {
    let mut sk = IrSkeleton {
        id: 7,
        name: "rig".into(),
        bones: vec![IrBone::new(10, -1, "root", Trs::IDENTITY, 1.0), IrBone::new(11, 0, "tip", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 1.0)],
        root_count: 0,
    };
    sk.recount_roots();
    let ibms = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    let mut positions = Vec::new();
    let mut influences = Vec::new();
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::TAU / 8.0;
        positions.push([0.3 * a.cos(), 1.0, 0.3 * a.sin()]);
        influences.push(vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }]);
    }
    positions.push([0.0, 0.5, 0.0]);
    influences.push(vec![Influence { bone_index: 0, weight: 1.0 }]);
    positions.push([0.0, 1.5, 0.0]);
    influences.push(vec![Influence { bone_index: 1, weight: 1.0 }]);
    let mut indices = Vec::new();
    for i in 0..8u32 {
        indices.extend([i, (i + 1) % 8, 8, (i + 1) % 8, i, 9]);
    }
    let mesh = IrMesh { id: 3, name: "m".into(), positions, indices, skin: Some(IrSkinBinding { skeleton: 7, influences_per_vertex: influences, inverse_bind_matrices: ibms }), ..Default::default() };
    IrScene { meshes: vec![mesh], skeletons: vec![sk], ..Default::default() }
}

fn twisted(s: &IrScene) -> ScenePose {
    let mut pose = ScenePose::rest(s);
    pose.skeletons[0].locals[1].r = quat_from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
    pose
}

fn with_shape(s: &IrScene, deltas: Vec<[f32; 3]>) -> IrScene {
    let mut s = s.clone();
    s.meshes[0].blend_shapes.push(IrBlendShape { name: "fix".into(), position_deltas: deltas, normal_deltas: None, default_weight: 0.0 });
    s
}

fn deform(s: &IrScene, pose: &ScenePose, w: Option<&[f32]>, m: SkinMethod) -> Vec<[f32; 3]> {
    let mut out = Deformed::default();
    deform_mesh_with(s, 0, pose, w, None, m, &mut out).unwrap();
    out.positions
}

fn max_err(a: &[[f32; 3]], b: &[[f32; 3]]) -> f32 {
    a.iter().zip(b).flat_map(|(x, y)| (0..3).map(move |k| (x[k] - y[k]).abs())).fold(0.0, f32::max)
}

#[test]
fn bind_deltas_reproduce_any_target_under_lbs() {
    let s = scene();
    let pose = twisted(&s);
    let target: Vec<[f32; 3]> = deform(&s, &pose, None, SkinMethod::Linear).iter().enumerate().map(|(i, p)| [p[0] + 0.01 * i as f32, p[1] - 0.02, p[2] + 0.005]).collect();
    let d = bind_deltas(&s, 0, &pose, None, &target).unwrap();
    let fixed = with_shape(&s, d);
    assert!(max_err(&deform(&fixed, &pose, Some(&[1.0]), SkinMethod::Linear), &target) < 1e-5);
    // At rest the same shape is off: weight 0 leaves the mesh unchanged.
    assert!(max_err(&deform(&fixed, &ScenePose::rest(&s), Some(&[0.0]), SkinMethod::Linear), &s.meshes[0].positions) < 1e-6);
}

#[test]
fn the_automatic_corrective_restores_the_volume_lbs_loses() {
    let s = scene();
    let pose = twisted(&s);
    let lbs = deform(&s, &pose, None, SkinMethod::Linear);
    let dqs = deform(&s, &pose, None, SkinMethod::DualQuaternion);
    let r = |p: [f32; 3]| (p[0] * p[0] + p[2] * p[2]).sqrt();
    assert!(r(lbs[0]) < 0.25, "LBS shrinks the ring: {}", r(lbs[0]));
    // Unsmoothed, the corrective is exactly DQS.
    let exact = with_shape(&s, automatic_corrective(&s, 0, &pose, None, 0).unwrap());
    assert!(max_err(&deform(&exact, &pose, Some(&[1.0]), SkinMethod::Linear), &dqs) < 1e-5);
    // Smoothed, the ring keeps its radius (the field is uniform around it).
    let smooth = with_shape(&s, automatic_corrective(&s, 0, &pose, None, DEFAULT_SMOOTHING).unwrap());
    let got = deform(&smooth, &pose, Some(&[1.0]), SkinMethod::Linear);
    for p in &got[..8] {
        assert!((r(*p) - 0.3).abs() < 0.03, "radius {}", r(*p));
    }
    // Single-bone cap vertices: LBS = DQS there, nothing to correct.
    let d = automatic_corrective(&s, 0, &pose, None, 0).unwrap();
    assert_eq!(d[8], [0.0; 3]);
    assert_eq!(d[9], [0.0; 3]);
    // At rest there is nothing to fix.
    assert!(automatic_corrective(&s, 0, &ScenePose::rest(&s), None, DEFAULT_SMOOTHING).unwrap().iter().all(|d| *d == [0.0; 3]));
    // Repeatable bit for bit.
    assert_eq!(automatic_corrective(&s, 0, &pose, None, 3).unwrap(), automatic_corrective(&s, 0, &pose, None, 3).unwrap());
}

#[test]
fn taubin_keeps_constant_fields_and_closes_seams() {
    let s = scene();
    let m = &s.meshes[0];
    let mut f = vec![[0.1, 0.2, 0.3]; m.positions.len()];
    taubin(&mut f, &m.positions, &m.indices, 5);
    assert!(f.iter().all(|v| (v[0] - 0.1).abs() < 1e-6 && (v[1] - 0.2).abs() < 1e-6 && (v[2] - 0.3).abs() < 1e-6));
    // A duplicated (seam) vertex is smoothed as one with its twin.
    let mut pos = m.positions.clone();
    pos.push(pos[0]);
    let mut idx = m.indices.clone();
    idx.extend([10, 1, 9]);
    let mut f: Vec<[f32; 3]> = (0..pos.len()).map(|i| [i as f32, 0.0, 0.0]).collect();
    taubin(&mut f, &pos, &idx, 2);
    assert_eq!(f[0], f[10]);
}

#[test]
fn correctives_need_a_skinned_mesh_and_a_matching_target() {
    let mut s = scene();
    let pose = ScenePose::rest(&s);
    assert_eq!(bind_deltas(&s, 0, &pose, None, &[[0.0; 3]]), Err(CorrectiveError::TargetSize { mesh: 10, target: 1 }));
    assert_eq!(bind_deltas(&s, 5, &pose, None, &[]), Err(CorrectiveError::NoMesh));
    s.meshes[0].skin = None;
    assert_eq!(automatic_corrective(&s, 0, &pose, None, 0), Err(CorrectiveError::NotSkinned));
}
