//! The pelvic opening driven by two drawn bones (ADR-0090), on the
//! synthetic crotch of the ADR-0089 tests: walls at x = ±0.002 below the
//! hips, in the trunk tube, at several sizes and both facings.

use crate::pelvic::{POSES, PelvicOptions, SHAPES, add_pelvic_soft_tissue};
use crate::pelvic_bones::*;
use crate::testbody::{Crotch, CrotchPart as Part, THIGH_L, THIGH_R, crotch};
use bw_ir::{AnimPath, AnimTarget, IrAnimChannel, IrAnimationClip, IrBlendShape, IrBone, IrScene};
use bw_math::{Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul};
use bw_rig_engine::{Deformed, ScenePose, apply_constraints, deform_mesh};

/// Two root bones as the rigger drew them (unit coordinates, before size
/// and facing): "bone" from (0, 0.90, 0.02) a little down and forward, in
/// the body; "bone_01" from (0, 0.86, 0.05) forward out through the front
/// of the trunk (0.11). Their bind matrices are off, as drawn bones' are.
fn with_bones(k: f64, zs: f64) -> (Crotch, [u32; 2]) {
    let mut c = crotch(k, zs, false);
    let p = |v: [f64; 3]| [v[0] * k, v[1] * k, v[2] * k * zs];
    // The front of her body at z 0.11: a quad on the pelvis.
    let m = &mut c.scene.meshes[0];
    let base = m.positions.len() as u32;
    for (x, y) in [(-0.05, 0.80), (0.05, 0.80), (-0.05, 0.95), (0.05, 0.95)] {
        m.positions.push(p([x, y, 0.11]).map(|v| v as f32));
        m.skin.as_mut().unwrap().influences_per_vertex.push(vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }]);
        c.parts.push(Part::Outer);
    }
    m.indices.extend([0, 1, 2, 1, 3, 2].map(|i| base + i));
    let sk = &mut c.scene.skeletons[0];
    let mut ids = [0u32; 2];
    for (n, (name, head, tail)) in [("bone", [0.0, 0.90, 0.02], [0.0, 0.88, 0.04]), ("bone_01", [0.0, 0.86, 0.05], [0.0, 0.87, 0.25])].into_iter().enumerate() {
        let (h, t) = (p(head), p(tail));
        let d = bw_math::sub(t, h);
        let r = bw_math::quat_from_to([0.0, 1.0, 0.0], d);
        let id = sk.next_bone_id();
        let mut b = IrBone::new(id, -1, name, Trs { t: h, r, s: [1.0; 3] }, bw_math::length(d));
        b.bind_local = Trs { t: [h[0] + 0.01, h[1] + 0.02, h[2] - 0.03], ..b.rest_local };
        sk.bones.push(b);
        ids[n] = id;
    }
    sk.recount_roots();
    let binds = sk.world_bind_matrices();
    let skin = c.scene.meshes[0].skin.as_mut().unwrap();
    for w in &binds[skin.inverse_bind_matrices.len()..] {
        skin.inverse_bind_matrices.push(mat4_inverse(w).unwrap());
    }
    (c, ids)
}

/// Thighs turned out by `out_l`, `out_r` and forward by `fwd` degrees (as
/// in the ADR-0089 tests).
fn thighs(sc: &IrScene, out_l: f64, out_r: f64, fwd: f64, zs: f64) -> ScenePose {
    let mut p = ScenePose::rest(sc);
    let q = |axis: [f64; 3], deg: f64| {
        let h = deg.to_radians() * 0.5;
        [axis[0] * h.sin(), axis[1] * h.sin(), axis[2] * h.sin(), h.cos()]
    };
    for (bone, out, s) in [(THIGH_L, out_l, 1.0), (THIGH_R, out_r, -1.0)] {
        p.skeletons[0].locals[bone].r = bw_math::quat_mul(q([-zs, 0.0, 0.0], fwd), q([0.0, 0.0, 1.0], s * out));
    }
    p
}

/// Skin with the pose as Studio, clips and bakes evaluate it.
fn deform(sc: &IrScene, pose: &ScenePose) -> Deformed {
    let mut pose = pose.clone();
    apply_constraints(sc, &mut pose);
    let mut o = Deformed::default();
    deform_mesh(sc, 0, &pose, None, None, &mut o);
    o
}

fn gap(o: &Deformed, parts: &[Part]) -> f64 {
    let c = |want: Part| {
        let (mut a, mut n) = ([0.0f64; 3], 0.0);
        for (i, p) in parts.iter().enumerate().filter(|(_, p)| **p == want) {
            let _ = p;
            for k in 0..3 {
                a[k] += o.positions[i][k] as f64;
            }
            n += 1.0;
        }
        a.map(|x| x / n)
    };
    bw_math::length(bw_math::sub(c(Part::WallL), c(Part::WallR)))
}

fn col(m: &Mat4, c: usize) -> [f64; 3] {
    [m[4 * c], m[4 * c + 1], m[4 * c + 2]]
}

#[test]
fn pelvic_bones_are_placed_weighted_and_driven_at_any_size_and_facing() {
    for zs in [1.0, -1.0] {
        for k in [0.5, 1.0, 2.0] {
            let ctx = format!("size {k} facing {zs}");
            let (Crotch { scene: before, parts }, ids) = with_bones(k, zs);
            let mut sc = before.clone();
            let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default()).unwrap();
            let nwall = parts.iter().filter(|p| matches!(p, Part::WallL | Part::WallR)).count();
            assert_eq!(rep.walls, nwall, "{ctx}");
            // Placement: under the hips, heads and directions kept, local X
            // her left (+x in both facings), bind = rest.
            let (sk0, sk) = (&before.skeletons[0], &sc.skeletons[0]);
            let (w0, w1) = (sk0.world_rest_matrices(), sk.world_rest_matrices());
            for &id in &ids {
                let i = sk.index_of(id).unwrap();
                let b = &sk.bones[i];
                assert_eq!(b.parent_index, 0, "{ctx}: {} hangs from the hips", b.name);
                assert_eq!(b.bind_local, b.rest_local, "{ctx}");
                assert!(bw_math::length(bw_math::sub(col(&w1[i], 3), col(&w0[i], 3))) < 1e-9 * k, "{ctx}: {} head moved", b.name);
                let (y0, y1) = (bw_math::normalize(col(&w0[i], 1)).unwrap(), bw_math::normalize(col(&w1[i], 1)).unwrap());
                assert!(bw_math::dot(y0, y1) > 1.0 - 1e-9, "{ctx}: {} turned", b.name);
                let x = bw_math::normalize(col(&w1[i], 0)).unwrap();
                assert!(x[0] > 0.999, "{ctx}: {} local X {x:?} is not her left", b.name);
                // Skins exactly as the hips at scale 1.
                let skin = sc.meshes[0].skin.as_ref().unwrap();
                let want = mat4_mul(&mat4_inverse(&b.rest_local.to_mat4()).unwrap(), &skin.inverse_bind_matrices[0]);
                assert!(mat4_max_abs_diff(&skin.inverse_bind_matrices[i], &want) < 1e-9, "{ctx}: {} IBM", b.name);
            }
            // "bone" ends inside: kept. "bone_01" left the front of the trunk
            // (0.11 plus the belly): it now ends inside it.
            assert!((rep.bones[0].length_after - rep.bones[0].length_before).abs() < 1e-12, "{ctx}: {:?}", rep.bones[0]);
            let b1 = sk.index_of(ids[1]).unwrap();
            let tail = bw_math::mat4_transform_point(&w1[b1], [0.0, sk.bones[b1].length, 0.0]);
            assert!(rep.bones[1].length_after < 0.5 * rep.bones[1].length_before, "{ctx}: {:?}", rep.bones[1]);
            assert!(tail[2] * zs > 0.05 * k && tail[2] * zs < 0.11 * k, "{ctx}: tail {tail:?}");
            // Drivers: one per thigh, half of both bones at each pose.
            assert!(sc.meshes[0].blend_shapes.is_empty(), "{ctx}: no shapes");
            assert_eq!(sc.rig.pose_drivers.len(), 2, "{ctx}");
            assert!(rep.scale > 1.5, "{ctx}: {}", rep.scale);
            for (s, d) in sc.rig.pose_drivers.iter().enumerate() {
                assert_eq!(d.name, DRIVERS[s]);
                assert_eq!(d.bone.bone, sk.bones[[THIGH_L, THIGH_R][s]].id);
                assert_eq!(d.poses.len(), POSES.len());
                for (p, want) in d.poses.iter().zip(POSES) {
                    assert!(p.morphs.is_empty());
                    assert_eq!(p.bones.iter().map(|b| b.bone.bone).collect::<Vec<_>>(), ids);
                    assert!(p.bones.iter().all(|b| b.scale == [rep.scale, 1.0, 1.0] && (b.weight - 0.5 * want.2).abs() < 1e-7), "{ctx}: {p:?}");
                }
            }
            // Weights: the walls take some of a bone, at most the cap; the
            // cleft, the thighs' skin and the outer hips keep theirs; every
            // vertex sums to 1.
            let (wb, wa) = (&before.meshes[0].skin.as_ref().unwrap().influences_per_vertex, &sc.meshes[0].skin.as_ref().unwrap().influences_per_vertex);
            let bone_idx = ids.map(|id| sk.index_of(id).unwrap() as u32);
            for (i, p) in parts.iter().enumerate() {
                let total: f32 = wa[i].iter().map(|x| x.weight).sum();
                assert!((total - 1.0).abs() < 1e-5, "{ctx}: vertex {i} sums to {total}");
                let got: f32 = wa[i].iter().filter(|x| bone_idx.contains(&x.bone_index)).map(|x| x.weight).sum();
                match p {
                    Part::WallL | Part::WallR => assert!(got > 0.05 && got <= 0.4 + 1e-6, "{ctx}: wall {i} {got}"),
                    Part::Cleft | Part::Thigh | Part::Outer => assert_eq!(wa[i], wb[i], "{ctx}: {p:?} {i}"),
                    Part::Floor => {}
                }
            }
            assert!(rep.bones.iter().all(|b| b.vertices > 0), "{ctx}: {:?}", rep.bones);
            assert!(rep.max_weight <= 0.4 + 1e-6 && rep.limited == 0, "{ctx}: {rep:?}");
            assert!(bw_ir::validate(&sc).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{ctx}: {:?}", bw_ir::validate(&sc));

            // At rest nothing moves.
            let rest = ScenePose::rest(&sc);
            let (a, b) = (deform(&sc, &rest), deform(&before, &rest));
            let worst = a.positions.iter().zip(&b.positions).map(|(x, y)| bw_math::length(bw_math::sub(crate::topology::to_f64(*x), crate::topology::to_f64(*y)))).fold(0.0, f64::max);
            assert!(worst < 1e-6 * k, "{ctx}: rest moved {worst}");
            // Nor in any pose but by the scaling: with the drivers off, a
            // spread and a squat skin as before (the weight came from the
            // hips only, and the bones skin as the hips do).
            let mut off = sc.clone();
            off.rig.pose_drivers.iter_mut().for_each(|d| d.enabled = false);
            for p in [thighs(&sc, 45.0, 45.0, 0.0, zs), thighs(&sc, 30.0, 30.0, 90.0, zs)] {
                let (a, b) = (deform(&off, &p), deform(&before, &p));
                let worst = a.positions.iter().zip(&b.positions).map(|(x, y)| bw_math::length(bw_math::sub(crate::topology::to_f64(*x), crate::topology::to_f64(*y)))).fold(0.0, f64::max);
                assert!(worst < 1e-6 * k, "{ctx}: drivers off, a pose moved {worst}");
            }
            // Each vertex gave only hips weight.
            for (i, (x, y)) in wb.iter().zip(wa).enumerate() {
                for inf in x.iter().filter(|inf| inf.bone_index != 0) {
                    let after = y.iter().find(|z| z.bone_index == inf.bone_index).map_or(0.0, |z| z.weight);
                    assert!((after - inf.weight).abs() < 1e-7, "{ctx}: vertex {i} bone {} {} -> {after}", inf.bone_index, inf.weight);
                }
            }
            // Spread 45 degrees: the walls part by about the shapes' two
            // moves (0.03 of the hip half-width a side).
            let full = 0.03 * 0.1 * k;
            let opened = |p: &ScenePose| gap(&deform(&sc, p), &parts) - gap(&deform(&before, p), &parts);
            let both = opened(&thighs(&sc, 45.0, 45.0, 0.0, zs));
            assert!((1.3 * full..2.1 * full).contains(&both), "{ctx}: opened {both} of {full} a side");
            // One leg out: about half.
            for one in [thighs(&sc, 45.0, 0.0, 0.0, zs), thighs(&sc, 0.0, 45.0, 0.0, zs)] {
                let o = opened(&one);
                assert!((0.35 * both..0.65 * both).contains(&o), "{ctx}: one leg {o} of {both}");
            }
            // Walking or kicking forward: shut.
            let kick = opened(&thighs(&sc, 0.0, 0.0, 45.0, zs));
            assert!(kick.abs() < 0.1 * full, "{ctx}: kick {kick}");
            // Twice is refused.
            let again = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default());
            assert!(again.is_err_and(|e| e.contains("already")), "{ctx}");
        }
    }
}

#[test]
fn pelvic_bones_replace_the_opening_shapes_and_their_morph_keys() {
    let (Crotch { scene: mut sc, parts: _ }, ids) = with_bones(1.0, 1.0);
    let n = sc.meshes[0].positions.len();
    sc.meshes[0].blend_shapes.push(IrBlendShape { name: "smile".into(), position_deltas: vec![[0.0; 3]; n], normal_deltas: None, default_weight: 0.0 });
    let ch = IrAnimChannel { target: AnimTarget::Morph { mesh: sc.meshes[0].id }, path: AnimPath::Weights, interpolation: Default::default(), times: vec![0.0, 1.0], values: vec![0.3, 0.7] };
    sc.animations.push(IrAnimationClip { name: "smiling".into(), channels: vec![ch] });
    let plain = sc.clone();
    add_pelvic_soft_tissue(&mut sc, 3, &PelvicOptions::default()).unwrap();
    assert_eq!(sc.animations[0].channels[0].values.len(), 6);
    let mut direct = plain.clone();
    let want = drive_pelvic_bones(&mut direct, 3, ids, &PelvicBonesOptions::default()).unwrap();
    let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default()).unwrap();
    assert_eq!(sc.meshes[0].blend_shapes.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["smile"]);
    assert_eq!(sc.animations[0].channels[0].values, [0.3, 0.7], "the shapes' columns go");
    assert_eq!(rep.removed_shapes, 1);
    assert_eq!(rep.removed_drivers, SHAPES);
    assert_eq!(rep.narrowed_clips, ["smiling"]);
    assert!(sc.rig.pose_drivers.iter().all(|d| DRIVERS.contains(&d.name.as_str())));
    // The same as on the body without them.
    assert_eq!((rep.scale, rep.walls, &rep.bones), (want.scale, want.walls, &want.bones));
    assert_eq!(sc.meshes[0].skin, direct.meshes[0].skin);
    assert_eq!(sc.skeletons, direct.skeletons);
}

#[test]
fn pelvic_bones_refuse_unusable_bones_and_leave_the_scene_alone() {
    let (Crotch { scene, parts }, ids) = with_bones(1.0, 1.0);
    let thigh = scene.skeletons[0].bones[THIGH_L].id;
    let hips = scene.skeletons[0].bones[0].id;
    let refused = |sc: &IrScene, bones: [u32; 2], want: &str| {
        let mut s = sc.clone();
        let e = drive_pelvic_bones(&mut s, 3, bones, &PelvicBonesOptions::default()).unwrap_err();
        assert!(e.contains(want), "{bones:?}: {e}");
        assert_eq!(&s, sc, "nothing changes");
    };
    refused(&scene, [ids[0], ids[0]], "two different");
    refused(&scene, [ids[0], 999], "missing");
    refused(&scene, [ids[0], thigh], "children");
    refused(&scene, [hips, ids[0]], "children");
    let mut s = scene.clone();
    assert!(drive_pelvic_bones(&mut s, 99, ids, &PelvicBonesOptions::default()).unwrap_err().contains("missing"));
    // A bone lying across her body cannot widen sideways.
    let mut across = scene.clone();
    let i = across.skeletons[0].index_of(ids[1]).unwrap();
    across.skeletons[0].bones[i].rest_local.r = bw_math::quat_from_to([0.0, 1.0, 0.0], [1.0, 0.0, 0.0]);
    refused(&across, ids, "across");
    // Both bones beside the opening (on her right of both walls): none can
    // move the left wall out, the right wall only inward.
    let mut beside = scene.clone();
    for &id in &ids {
        let i = beside.skeletons[0].index_of(id).unwrap();
        beside.skeletons[0].bones[i].rest_local.t[0] = 0.01;
    }
    let mut s = beside.clone();
    let r = drive_pelvic_bones(&mut s, 3, ids, &PelvicBonesOptions::default()).unwrap();
    let wall_l = parts.iter().filter(|p| **p == Part::WallL).count();
    assert!(r.skipped >= wall_l, "the left wall is skipped: {r:?}");
    let bone_idx = ids.map(|id| s.skeletons[0].index_of(id).unwrap() as u32);
    let got = |want: Part| parts.iter().enumerate().filter(|(_, p)| **p == want).map(|(i, _)| s.meshes[0].skin.as_ref().unwrap().influences_per_vertex[i].iter().filter(|x| bone_idx.contains(&x.bone_index)).map(|x| x.weight).sum::<f32>()).fold(0f32, f32::max);
    assert_eq!(got(Part::WallL), 0.0, "nothing pulls the left wall inward");
    assert!(got(Part::WallR) > 0.0);
}


/// The crotch with a hip-socket bone under the pelvis (no humanoid role,
/// skins as the pelvis at rest); the walls' pelvis weight split half onto it.
fn with_socket(keyed: bool) -> (Crotch, [u32; 2], u32) {
    let (mut c, ids) = with_bones(1.0, 1.0);
    let sk = &mut c.scene.skeletons[0];
    let id = sk.next_bone_id();
    sk.bones.push(IrBone::new(id, 0, "socket", Trs { t: [0.08, -0.05, 0.0], ..Trs::IDENTITY }, 0.02));
    let world = sk.world_rest_matrices();
    let skin = c.scene.meshes[0].skin.as_mut().unwrap();
    skin.inverse_bind_matrices.push(mat4_inverse(world.last().unwrap()).unwrap());
    let si = world.len() as u32 - 1;
    for (v, p) in skin.influences_per_vertex.iter_mut().zip(&c.parts) {
        if matches!(p, Part::WallL | Part::WallR) {
            v.iter_mut().find(|x| x.bone_index == 0).unwrap().weight = 0.05;
            v.push(bw_ir::Influence { bone_index: si, weight: 0.05 });
        }
    }
    if keyed {
        let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: 3, bone_id: id }, path: AnimPath::Rotation, interpolation: Default::default(), times: vec![0.0], values: vec![0.0, 0.0, 0.0, 1.0] };
        c.scene.animations.push(IrAnimationClip { name: "socket".into(), channels: vec![ch] });
    }
    (c, ids, si)
}

#[test]
fn pelvic_bones_take_weight_from_bones_moving_as_the_hips_within_four_influences() {
    let spread = |sc: &IrScene| thighs(sc, 45.0, 45.0, 0.0, 1.0);
    let opened = |before: &IrScene, after: &IrScene, parts: &[Part]| gap(&deform(after, &spread(after)), parts) - gap(&deform(before, &spread(before)), parts);
    let (Crotch { scene: plain, parts }, ids) = with_bones(1.0, 1.0);
    let mut p2 = plain.clone();
    drive_pelvic_bones(&mut p2, 3, ids, &PelvicBonesOptions::default()).unwrap();
    let base = opened(&plain, &p2, &parts);

    // The socket gives weight like the pelvis: the same opening, every pose
    // as before with the drivers off, the walls within 4 influences.
    let (Crotch { scene: before, parts }, ids, si) = with_socket(false);
    let mut sc = before.clone();
    let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default()).unwrap();
    assert_eq!(rep.donors, ["socket"]);
    assert_eq!(rep.limited, 0);
    let s_socket = rep.scale;
    let o = opened(&before, &sc, &parts);
    assert!((o - base).abs() < 0.05 * base, "socket {o} vs pelvis alone {base}");
    let mut off = sc.clone();
    off.rig.pose_drivers.iter_mut().for_each(|d| d.enabled = false);
    let (a, b) = (deform(&off, &spread(&off)), deform(&before, &spread(&before)));
    let worst = a.positions.iter().zip(&b.positions).map(|(x, y)| bw_math::length(bw_math::sub(crate::topology::to_f64(*x), crate::topology::to_f64(*y)))).fold(0.0, f64::max);
    assert!(worst < 1e-6, "drivers off moved {worst}");
    let wa = &sc.meshes[0].skin.as_ref().unwrap().influences_per_vertex;
    for (i, p) in parts.iter().enumerate().filter(|(_, p)| matches!(p, Part::WallL | Part::WallR)) {
        assert!(wa[i].len() <= 4, "{p:?} {i}: {:?}", wa[i]);
        assert!(!(wa[i].iter().any(|x| x.bone_index == 0) && wa[i].iter().any(|x| x.bone_index == si)), "the socket and pelvis merged: {:?}", wa[i]);
    }

    // A bone taking only part of the group (a lower target, so a larger
    // scale): pelvis and socket would both stay, with the bone 5 bones; they
    // merge into one, and every pose is as before with the drivers off.
    let mut part = before.clone();
    let rep = drive_pelvic_bones(&mut part, 3, ids, &PelvicBonesOptions { target: 0.03, ..Default::default() }).unwrap();
    assert_eq!(rep.limited, 0);
    let wp = &part.meshes[0].skin.as_ref().unwrap().influences_per_vertex;
    let wb = &before.meshes[0].skin.as_ref().unwrap().influences_per_vertex;
    for (i, _) in parts.iter().enumerate().filter(|(_, p)| matches!(p, Part::WallL | Part::WallR)) {
        assert_eq!(wp[i].len(), 4, "thighs, one of pelvis / socket, the bone: {:?}", wp[i]);
        let group = |v: &Vec<bw_ir::Influence>| v.iter().filter(|x| x.bone_index == 0 || x.bone_index == si).map(|x| x.weight).sum::<f32>();
        let bone = wp[i].iter().filter(|x| x.bone_index != 0 && x.bone_index != si && x.bone_index as usize != THIGH_L && x.bone_index as usize != THIGH_R).map(|x| x.weight).sum::<f32>();
        assert!(group(&wp[i]) > 0.0 && (group(&wp[i]) + bone - group(&wb[i])).abs() < 1e-6, "{:?}", wp[i]);
    }
    part.rig.pose_drivers.iter_mut().for_each(|d| d.enabled = false);
    let (a, b) = (deform(&part, &spread(&part)), deform(&before, &spread(&before)));
    let worst = a.positions.iter().zip(&b.positions).map(|(x, y)| bw_math::length(bw_math::sub(crate::topology::to_f64(*x), crate::topology::to_f64(*y)))).fold(0.0, f64::max);
    assert!(worst < 1e-6, "merged, drivers off moved {worst}");

    // Keyed in a clip, the socket may turn: it keeps its weight and only
    // the pelvis gives, half as much, so the bones scale about twice as far
    // for the same opening.
    let (Crotch { scene: before, parts }, ids, si) = with_socket(true);
    let mut sc = before.clone();
    let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default()).unwrap();
    assert!(rep.donors.is_empty(), "{:?}", rep.donors);
    let nwall = parts.iter().filter(|p| matches!(p, Part::WallL | Part::WallR)).count();
    assert!(rep.limited >= nwall, "thighs, socket, pelvis and the bone would be 5: {rep:?}");
    let mut sc = before.clone();
    let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions { limit: 5, ..Default::default() }).unwrap();
    assert!(rep.donors.is_empty() && rep.limited == 0, "{rep:?}");
    let (wb, wa) = (&before.meshes[0].skin.as_ref().unwrap().influences_per_vertex, &sc.meshes[0].skin.as_ref().unwrap().influences_per_vertex);
    for (x, y) in wb.iter().zip(wa) {
        let w = |v: &Vec<bw_ir::Influence>| v.iter().find(|i| i.bone_index == si).map_or(0.0, |i| i.weight);
        assert_eq!(w(x), w(y));
    }
    let o = opened(&before, &sc, &parts);
    assert!((o - base).abs() < 0.05 * base, "keyed socket {o} vs {base}");
    assert!((rep.scale - 1.0) > 1.8 * (s_socket - 1.0), "scale {} vs {s_socket}", rep.scale);

    // Walls already on 4 bones besides the hips' group (and the pelvis):
    // left alone, unless the limit allows 6.
    let (Crotch { scene: mut full, parts }, ids) = with_bones(1.0, 1.0);
    for (v, p) in full.meshes[0].skin.as_mut().unwrap().influences_per_vertex.iter_mut().zip(&parts) {
        if matches!(p, Part::WallL | Part::WallR) {
            v.iter_mut().find(|x| x.bone_index == 0).unwrap().weight = 0.04;
            v.push(bw_ir::Influence { bone_index: 1, weight: 0.03 });
            v.push(bw_ir::Influence { bone_index: 2, weight: 0.03 });
        }
    }
    let nwall = parts.iter().filter(|p| matches!(p, Part::WallL | Part::WallR)).count();
    let mut s4 = full.clone();
    let r4 = drive_pelvic_bones(&mut s4, 3, ids, &PelvicBonesOptions::default()).unwrap();
    assert!(r4.limited >= nwall, "{r4:?}");
    assert!(s4.meshes[0].skin.as_ref().unwrap().influences_per_vertex.iter().zip(&full.meshes[0].skin.as_ref().unwrap().influences_per_vertex).all(|(a, b)| a.len() <= b.len().max(4)));
    let mut s5 = full.clone();
    let r5 = drive_pelvic_bones(&mut s5, 3, ids, &PelvicBonesOptions { limit: 6, ..Default::default() }).unwrap();
    assert_eq!(r5.limited, 0, "{r5:?}");
    assert!(opened(&full, &s5, &parts) > 0.5 * base);
}

/// bone_01 drawn outside the skin (head 2 cm in front of the trunk's front
/// at 0.11, looking out into empty space): its head slides back along the
/// bone to just inside, its direction is kept and its tail ends inside.
#[test]
fn a_pelvic_bone_drawn_outside_the_skin_slides_back_inside_along_itself() {
    for zs in [1.0, -1.0] {
        for k in [0.5, 1.0, 2.0] {
            let ctx = format!("size {k} facing {zs}");
            let (Crotch { scene: mut before, parts: _ }, ids) = with_bones(k, zs);
            let sk = &mut before.skeletons[0];
            let i = sk.index_of(ids[1]).unwrap();
            sk.bones[i].rest_local.t[2] = 0.13 * k * zs;
            sk.bones[i].bind_local.t[2] = 0.10 * k * zs;
            let w0 = sk.world_rest_matrices()[i];
            let (h0, y0) = (col(&w0, 3), bw_math::normalize(col(&w0, 1)).unwrap());
            let mut sc = before.clone();
            let rep = drive_pelvic_bones(&mut sc, 3, ids, &PelvicBonesOptions::default()).unwrap();
            assert_eq!(rep.bones[0].head_moved, 0.0, "{ctx}: bone was inside");
            let sk = &sc.skeletons[0];
            let w1 = sk.world_rest_matrices()[i];
            let (h1, y1) = (col(&w1, 3), bw_math::normalize(col(&w1, 1)).unwrap());
            assert!(bw_math::dot(y0, y1) > 1.0 - 1e-9, "{ctx}: turned");
            let off = bw_math::sub(h1, h0);
            assert!(bw_math::length(bw_math::sub(off, bw_math::scale(y0, bw_math::dot(off, y0)))) < 1e-9 * k, "{ctx}: left its line");
            assert!(bw_math::dot(off, y0) < 0.0 && (rep.bones[1].head_moved - bw_math::length(off)).abs() < 1e-9 * k, "{ctx}: {:?}", rep.bones[1]);
            assert!(h1[2] * zs < 0.11 * k && h1[2] * zs > 0.09 * k, "{ctx}: head {h1:?} just inside the front");
            let tail = bw_math::mat4_transform_point(&w1, [0.0, sk.bones[i].length, 0.0]);
            assert!(tail[2] * zs < 0.11 * k && tail[2] * zs > h1[2] * zs, "{ctx}: tail {tail:?} inside, ahead of the head");
            // Skins as the hips at scale 1 from its new head.
            let skin = sc.meshes[0].skin.as_ref().unwrap();
            let want = mat4_mul(&mat4_inverse(&sk.bones[i].rest_local.to_mat4()).unwrap(), &skin.inverse_bind_matrices[0]);
            assert!(mat4_max_abs_diff(&skin.inverse_bind_matrices[i], &want) < 1e-9, "{ctx}: IBM");
        }
    }
}
