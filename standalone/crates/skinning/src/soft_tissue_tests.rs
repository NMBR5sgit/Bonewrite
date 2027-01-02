//! Soft-tissue jiggle bones (ADR-0082) on a synthetic body with breasts,
//! glutes and a belly at known places, at several sizes and facings.

use crate::soft_tissue::*;
use crate::testbody::*;
use bw_ir::{ConstraintKind, Influence, IrScene};
use bw_math::mat4_transform_point;

fn weight_on(sc: &IrScene, v: usize, name: &str) -> f32 {
    let sk = &sc.skeletons[0];
    let b = sk.bones.iter().position(|b| b.name == name).unwrap() as u32;
    sc.meshes[0].skin.as_ref().unwrap().influences_per_vertex[v].iter().filter(|x| x.bone_index == b).map(|x| x.weight).sum()
}

/// The vertex nearest `q` (unit coords, scaled and faced like the body).
fn vertex_near(sc: &IrScene, q: [f64; 3], k: f64, zs: f64) -> usize {
    let q = [q[0] * k, q[1] * k, q[2] * k * zs];
    let d = |p: &[f32; 3]| (0..3).map(|i| (p[i] as f64 - q[i]).powi(2)).sum::<f64>();
    (0..sc.meshes[0].positions.len()).min_by(|&a, &b| d(&sc.meshes[0].positions[a]).total_cmp(&d(&sc.meshes[0].positions[b]))).unwrap()
}

#[test]
fn soft_tissue_bones_sit_inside_each_mass_at_any_size() {
    let mut unit: Option<Vec<SoftBone>> = None;
    for k in [0.5, 1.0, 2.0] {
        let mut sc = body(k, 1.0);
        let before = sc.meshes[0].skin.clone().unwrap();
        let rep = add_soft_tissue(&mut sc, 3, &SoftTissueOptions::default()).unwrap();
        let names: Vec<&str> = rep.bones.iter().map(|b| b.name.as_str()).collect();
        let parents: Vec<&str> = rep.bones.iter().map(|b| b.parent.as_str()).collect();
        assert_eq!(names, ["breast_l", "breast_r", "glute_l", "glute_r", "belly"]);
        assert_eq!(parents, ["spine_04", "spine_04", "pelvis", "pelvis", "spine_01"], "the trunk bone carrying the skin there");
        let u = |v: f64| v / k;
        let (bl, br, gl, gr, be) = (&rep.bones[0], &rep.bones[1], &rep.bones[2], &rep.bones[3], &rep.bones[4]);
        // Under the bump's centre, inside the body, pointing out of it.
        assert!((u(bl.head[0]) - BREAST_AT.0).abs() < 0.015 && (u(bl.head[1]) - BREAST_AT.1).abs() < 0.015, "breast head {:?}", bl.head);
        assert!(u(bl.head[2]) > 0.02 && u(bl.tail[2]) > u(bl.head[2]), "forward of the chest bone, pointing forward {bl:?}");
        let apex_z = u(sc.meshes[0].positions[vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, 0.3], k, 1.0)][2] as f64);
        assert!(u(bl.tail[2]) < apex_z - 0.01, "tail inside the skin: {} vs apex {apex_z}", u(bl.tail[2]));
        // The rearmost skin: the bump plus the trunk's own curve, pulled a
        // little toward the midline from the bump's centre.
        assert!((0.03..0.09).contains(&u(gl.head[0])) && (u(gl.head[1]) - GLUTE_AT.1).abs() < 0.03, "glute head {:?}", gl.head);
        assert!(u(gl.head[2]) < -0.02 && u(gl.tail[2]) < u(gl.head[2]), "behind the pelvis, pointing back {gl:?}");
        assert!(u(be.head[0]).abs() < 1e-6 && (u(be.head[1]) - BELLY_AT).abs() < 0.03 && u(be.tail[2]) > u(be.head[2]), "belly {be:?}");
        // Mirrored pairs.
        for (a, b) in [(bl, br), (gl, gr)] {
            assert!((a.head[0] + b.head[0]).abs() < 1e-6 * k && (a.head[1] - b.head[1]).abs() < 1e-6 * k && (a.head[2] - b.head[2]).abs() < 1e-6 * k, "{a:?} vs {b:?}");
        }
        // Everything relative: the same body at any size, scaled.
        let scaled: Vec<SoftBone> = rep
            .bones
            .iter()
            .map(|b| SoftBone { head: b.head.map(|c| c / k), tail: b.tail.map(|c| c / k), radius: (b.radius.0 / k, b.radius.1 / k), ..b.clone() })
            .collect();
        match &unit {
            None => unit = Some(scaled),
            Some(u0) => {
                for (a, b) in u0.iter().zip(&scaled) {
                    assert_eq!(a.vertices, b.vertices, "{}", a.name);
                    for i in 0..3 {
                        assert!((a.head[i] - b.head[i]).abs() < 1e-6 && (a.tail[i] - b.tail[i]).abs() < 1e-6, "{} at size {k}", a.name);
                    }
                    assert!((a.radius.0 - b.radius.0).abs() < 1e-6 && (a.radius.1 - b.radius.1).abs() < 1e-6);
                }
            }
        }
        // The skeleton and binds agree with the report.
        let sk = &sc.skeletons[0];
        assert_eq!(sk.bones.len(), BONES.len() + 5);
        let wr = sk.world_rest_matrices();
        let skin = sc.meshes[0].skin.as_ref().unwrap();
        assert_eq!(skin.inverse_bind_matrices.len(), sk.bones.len());
        for (i, b) in rep.bones.iter().enumerate() {
            let bi = BONES.len() + i;
            let bone = &sk.bones[bi];
            assert_eq!(bone.name, b.name);
            assert!(bone.semantic_tags.iter().any(|t| t == SOFT_TISSUE_TAG) && bone.deform);
            assert_eq!(sk.bones[bone.parent_index as usize].name, b.parent);
            let w = &wr[bi];
            assert!((0..3).all(|c| (w[12 + c] - b.head[c]).abs() < 1e-9 * k.max(1.0)), "rest head {:?} vs {:?}", &w[12..15], b.head);
            assert!((bone.length - bw_math::length(bw_math::sub(b.tail, b.head))).abs() < 1e-9);
            let o = mat4_transform_point(&skin.inverse_bind_matrices[bi], b.head);
            assert!(bw_math::length(o) < 1e-9 * k.max(1.0), "the bind is at the rest head");
        }
        // Weights: the apex follows its mass, the back of the chest does not,
        // limbs keep theirs, every vertex sums to one within 4 influences.
        let apex = vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, 0.3], k, 1.0);
        assert!(weight_on(&sc, apex, "breast_l") > 0.75 && weight_on(&sc, apex, "breast_r") < 0.01, "apex {}", weight_on(&sc, apex, "breast_l"));
        let back = vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, -0.3], k, 1.0);
        assert_eq!(weight_on(&sc, back, "breast_l"), 0.0);
        let rim = vertex_near(&sc, [0.16, BREAST_AT.1, 0.0], k, 1.0);
        assert!(weight_on(&sc, rim, "breast_l") < weight_on(&sc, apex, "breast_l") * 0.5, "fades toward the rim");
        // A pair never meets at her midline (cleft, cleavage), and no vertex
        // carries both bones of a pair.
        let midline: Vec<usize> = (0..sc.meshes[0].positions.len()).filter(|&v| (sc.meshes[0].positions[v][0] as f64).abs() < 1e-6 * k).collect();
        assert!(midline.len() > 100);
        for &v in &midline {
            for n in ["glute_l", "glute_r", "breast_l", "breast_r"] {
                assert_eq!(weight_on(&sc, v, n), 0.0, "midline vertex {v} takes {n}");
            }
        }
        for v in 0..sc.meshes[0].positions.len() {
            for pair in [["glute_l", "glute_r"], ["breast_l", "breast_r"]] {
                assert!(pair.iter().any(|n| weight_on(&sc, v, n) == 0.0), "vertex {v} takes both {pair:?}");
            }
        }
        let cheek = vertex_near(&sc, [GLUTE_AT.0, GLUTE_AT.1, -0.3], k, 1.0);
        assert!(weight_on(&sc, cheek, "glute_l") > 0.5, "glute apex {}", weight_on(&sc, cheek, "glute_l"));
        for (v, (now, was)) in skin.influences_per_vertex.iter().zip(&before.influences_per_vertex).enumerate() {
            assert!(now.len() <= 4 && (now.iter().map(|x| x.weight).sum::<f32>() - 1.0).abs() < 1e-4, "vertex {v}: {now:?}");
            for limb in [5u32, 9] {
                let w = |s: &[Influence]| s.iter().filter(|x| x.bone_index == limb).map(|x| x.weight).sum::<f32>();
                assert!((w(now) - w(was)).abs() < 1e-5, "vertex {v}: limb weight changed {was:?} -> {now:?}");
            }
        }
        // Springs: one per bone, no gravity (the rest shape already hangs).
        assert_eq!(sc.rig.constraints.len(), 5);
        for (c, (b, part)) in sc.rig.constraints.iter().zip(sk.bones[BONES.len()..].iter().zip([BREAST, BREAST, GLUTE, GLUTE, BELLY])) {
            assert_eq!((c.owner.skeleton, c.owner.bone), (3, b.id));
            assert_eq!(c.kind, ConstraintKind::Spring { stiffness: part.stiffness, damping: part.damping, mass: 1.0, gravity: [0.0; 3], rotation_limit: Some(part.rotation_limit), translation_limit: None });
        }
        assert!(add_soft_tissue(&mut sc, 3, &SoftTissueOptions::default()).is_err(), "twice is refused");
    }
}

#[test]
fn soft_tissue_faces_the_way_her_feet_point() {
    let mut sc = body(1.0, -1.0);
    let rep = add_soft_tissue(&mut sc, 3, &SoftTissueOptions::default()).unwrap();
    let (bl, gl) = (&rep.bones[0], &rep.bones[2]);
    assert!(bl.head[2] < -0.02 && bl.tail[2] < bl.head[2], "breasts in front of her, at -z {bl:?}");
    assert!(gl.head[2] > 0.02 && gl.tail[2] > gl.head[2], "glutes behind her, at +z {gl:?}");
    let apex = vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, 0.3], 1.0, -1.0);
    assert!(weight_on(&sc, apex, "breast_l") > 0.75);
}

#[test]
fn soft_tissue_adds_only_the_parts_asked_for() {
    let mut sc = body(1.0, 1.0);
    let rep = add_soft_tissue(&mut sc, 3, &SoftTissueOptions { belly: None, glutes: None, ..Default::default() }).unwrap();
    assert_eq!(rep.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["breast_l", "breast_r"]);
    assert_eq!(sc.rig.constraints.len(), 2);
    let sk = &sc.skeletons[0];
    assert_eq!(sk.bones[BONES.len()].symmetry_partner, Some(sk.bones[BONES.len() + 1].id));
    // Without the humanoid legs there is no frame to place them in.
    let mut sc = body(1.0, 1.0);
    sc.skeletons[0].bones[10].standard_map.clear();
    sc.skeletons[0].bones[10].name = "knee_thing".into();
    assert!(add_soft_tissue(&mut sc, 3, &SoftTissueOptions::default()).unwrap_err().contains("rightLowerLeg"));
}

#[test]
fn soft_tissue_reads_a_heeled_foot_by_its_toe_tip() {
    // The owner's rig in high heels, as in her bind pose: each foot runs
    // ankle -> heel (the toe joint, behind the ankle) -> shoe tip. The right
    // foot is planted, its tip ahead (+z). The left leg is raised and bent
    // back, its tip pointing back and down. She faces +z; the toe joints
    // alone say -z, and so does the raised foot. The mesh's id is not its
    // index.
    let mut sc = body(1.0, 1.0);
    let sk = &mut sc.skeletons[0];
    let at = |t: [f64; 3]| bw_math::Trs { t, ..bw_math::Trs::IDENTITY };
    sk.bones[7].rest_local = at([0.0, -0.3, -0.1]);
    sk.bones[8].rest_local = at([0.0, -0.05, -0.1]);
    let id = sk.bones.iter().map(|b| b.id).max().unwrap() + 1;
    let n = BONES.len() as i32;
    let mut foot = bw_ir::IrBone::new(id + 1, 10, "foot_r", at([0.0, -0.42, 0.0]), 0.06);
    foot.standard_map.insert("humanoid".into(), "rightFoot".into());
    let mut toes = bw_ir::IrBone::new(id + 2, n + 1, "toes_r", at([0.0, -0.06, -0.04]), 0.05);
    toes.standard_map.insert("humanoid".into(), "rightToes".into());
    sk.bones.push(bw_ir::IrBone::new(id, 8, "toe_end_l", at([0.0, -0.05, -0.05]), 0.05));
    sk.bones.push(foot);
    sk.bones.push(toes);
    sk.bones.push(bw_ir::IrBone::new(id + 3, n + 2, "toe_end_r", at([0.0, -0.02, 0.19]), 0.05));
    let ibms = sk.world_rest_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    sc.meshes[0].skin.as_mut().unwrap().inverse_bind_matrices = ibms;
    sc.meshes[0].id = 7;
    let rep = add_soft_tissue(&mut sc, 3, &SoftTissueOptions::default()).unwrap();
    let (bl, gl) = (&rep.bones[0], &rep.bones[2]);
    assert!(bl.head[2] > 0.02 && bl.tail[2] > bl.head[2], "breasts in front of her, at +z {bl:?}");
    assert!(gl.head[2] < -0.02 && gl.tail[2] < gl.head[2], "glutes behind her, at -z {gl:?}");
    let apex = vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, 0.3], 1.0, 1.0);
    assert!(weight_on(&sc, apex, "breast_l") > 0.75, "{}", weight_on(&sc, apex, "breast_l"));
    let back = vertex_near(&sc, [BREAST_AT.0, BREAST_AT.1, -0.3], 1.0, 1.0);
    assert_eq!(weight_on(&sc, back, "breast_l"), 0.0, "her back keeps its weights");
}