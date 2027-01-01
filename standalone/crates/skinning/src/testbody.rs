//! A synthetic skinned humanoid trunk for tests (soft tissue, CLI): an
//! elliptic trunk with two breast bumps in front, two glute bumps behind and
//! a belly bump, humanoid-named bones, weights by height. Unit size stands
//! about 1.6 tall, faces +z, her left at +x.

use bw_ir::{BoneSide, Influence, IrBone, IrMesh, IrScene, IrSkeleton, IrSkinBinding};
use bw_math::Trs;

/// Bump centres (x, y) at unit size.
pub const BREAST_AT: (f64, f64) = (0.09, 1.35);
pub const GLUTE_AT: (f64, f64) = (0.07, 0.9);
pub const BELLY_AT: f64 = 1.08;

/// Heads (unit size, facing +z) and humanoid names.
pub const BONES: [(&str, i32, [f64; 3], &str); 15] = [
    ("pelvis", -1, [0.0, 1.0, 0.0], "hips"),
    ("spine_01", 0, [0.0, 1.1, 0.0], "spine"),
    ("spine_04", 1, [0.0, 1.3, 0.0], "chest"),
    ("neck_01", 2, [0.0, 1.5, 0.0], "neck"),
    ("head", 3, [0.0, 1.6, 0.0], "head"),
    ("thigh_l", 0, [0.1, 0.95, 0.0], "leftUpperLeg"),
    ("shin_l", 5, [0.1, 0.5, 0.0], "leftLowerLeg"),
    ("foot_l", 6, [0.1, 0.08, 0.0], "leftFoot"),
    ("toes_l", 7, [0.1, 0.0, 0.12], "leftToes"),
    ("thigh_r", 0, [-0.1, 0.95, 0.0], "rightUpperLeg"),
    ("shin_r", 9, [-0.1, 0.5, 0.0], "rightLowerLeg"),
    ("shoulder_l", 2, [0.05, 1.45, 0.0], "leftShoulder"),
    ("upper_arm_l", 11, [0.18, 1.45, 0.0], "leftUpperArm"),
    ("shoulder_r", 2, [-0.05, 1.45, 0.0], "rightShoulder"),
    ("upper_arm_r", 13, [-0.18, 1.45, 0.0], "rightUpperArm"),
];

/// The body at size `k` (skeleton id 3, one mesh, skinned by height); `zs` -1 faces -z (toes and bumps mirrored in z).
pub fn body(k: f64, zs: f64) -> IrScene {
    let p = |v: [f64; 3]| [v[0] * k, v[1] * k, v[2] * k * zs];
    let bones: Vec<IrBone> = BONES
        .iter()
        .enumerate()
        .map(|(i, (n, parent, h, hum))| {
            let ph = if *parent >= 0 { BONES[*parent as usize].2 } else { [0.0; 3] };
            let t = p([h[0] - ph[0], h[1] - ph[1], h[2] - ph[2]]);
            let mut b = IrBone::new(i as u32 + 10, *parent, *n, Trs { t, ..Trs::IDENTITY }, 0.1 * k);
            b.side = if n.ends_with("_l") { BoneSide::Left } else if n.ends_with("_r") { BoneSide::Right } else { BoneSide::None };
            b.standard_map.insert("humanoid".into(), (*hum).into());
            b
        })
        .collect();
    let sk = IrSkeleton { id: 3, name: "body".into(), bones, root_count: 1 };
    // Elliptic trunk y 0.75..1.55 (x 0.16, z 0.11) with gaussian bumps.
    let (segs, rings) = (96usize, 81usize);
    let bump = |x: f64, y: f64, front: bool| -> f64 {
        let g = |cx: f64, cy: f64, a: f64, s: f64| a * (-((x - cx).powi(2) + (y - cy).powi(2)) / (2.0 * s * s)).exp();
        if front {
            g(BREAST_AT.0, BREAST_AT.1, 0.07, 0.045) + g(-BREAST_AT.0, BREAST_AT.1, 0.07, 0.045) + g(0.0, BELLY_AT, 0.025, 0.05)
        } else {
            g(GLUTE_AT.0, GLUTE_AT.1, 0.05, 0.05) + g(-GLUTE_AT.0, GLUTE_AT.1, 0.05, 0.05)
        }
    };
    let mut positions = Vec::new();
    let mut weights = Vec::new();
    let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
    for r in 0..rings {
        let y = 0.75 + r as f64 * 0.01;
        for j in 0..segs {
            let a = j as f64 / segs as f64 * std::f64::consts::TAU;
            let (x0, z0) = (0.16 * a.cos(), 0.11 * a.sin());
            let n = (x0.hypot(z0)).max(1e-9);
            let d = bump(x0, y, z0 > 0.0) * z0.abs() / 0.11;
            let (x, z) = (x0 + d * x0 / n, z0 + d * z0 / n);
            positions.push(p([x, y, z]).map(|c| c as f32));
            weights.push(if y >= 1.2 {
                one(2)
            } else if y >= 1.05 {
                one(1)
            } else if y < 0.85 {
                vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: if x > 0.0 { 5 } else { 9 }, weight: 0.5 }]
            } else {
                one(0)
            });
        }
    }
    let mut indices = Vec::new();
    for r in 0..rings - 1 {
        for j in 0..segs {
            let (a, b, c, d) = (r * segs + j, r * segs + (j + 1) % segs, (r + 1) * segs + j, (r + 1) * segs + (j + 1) % segs);
            indices.extend([a, c, b, b, c, d].map(|x| x as u32));
        }
    }
    let ibms = sk.world_rest_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    let mesh = IrMesh {
        id: 0,
        name: "body".into(),
        positions,
        normals: Vec::new(),
        tangents: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        indices,
        submeshes: Vec::new(),
        blend_shapes: Vec::new(),
        skin: Some(IrSkinBinding { skeleton: 3, influences_per_vertex: weights, inverse_bind_matrices: ibms }),
    };
    let mut sc = IrScene::default();
    sc.skeletons.push(sk);
    sc.meshes.push(mesh);
    sc
}

