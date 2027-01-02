//! `add_ribcage` on a synthetic torso at several sizes: three ribs per side
//! with costal cartilage, a sternum, a vertebra, and a rib-shaped muscle that
//! must be ignored (it is not in the skeleton material).

use crate::ribcage::{RibcageError, add_ribcage};
use crate::{Pose, sample_clip};
use bw_ir::{AnimPath, AnimTarget, IrAnimChannel, IrAnimationClip, IrBone, IrMaterial, IrMesh, IrScene, IrSkeleton, IrSkinBinding, Influence, Interpolation, Submesh};
use bw_math::{Mat4, Trs, Vec3, mat4_inverse, mat4_mul, mat4_transform_point};

const SPINE_Y: [f64; 3] = [1.0, 1.15, 1.3];
const RIB_Y: [f64; 3] = [1.36, 1.24, 1.08];

fn bone(id: u32, parent: i32, name: &str, t: Vec3) -> IrBone {
    IrBone::new(id, parent, name, Trs { t, r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }, 0.1)
}

/// A thin strip through `pts` (two rows `w` apart in y), weighted to `bone`.
fn strip(m: &mut IrMesh, infl: &mut Vec<Vec<Influence>>, pts: &[Vec3], w: f64, bone: u32) {
    let base = m.positions.len() as u32;
    for p in pts {
        m.positions.push([p[0] as f32, p[1] as f32, p[2] as f32]);
        m.positions.push([p[0] as f32, (p[1] + w) as f32, p[2] as f32]);
        infl.push(vec![Influence { bone_index: bone, weight: 0.7 }, Influence { bone_index: 0, weight: 0.3 }]);
        infl.push(vec![Influence { bone_index: bone, weight: 0.7 }, Influence { bone_index: 0, weight: 0.3 }]);
    }
    for i in 0..pts.len() as u32 - 1 {
        let (a, b, c, d) = (base + 2 * i, base + 2 * i + 1, base + 2 * i + 2, base + 2 * i + 3);
        m.indices.extend([a, b, c, b, d, c]);
    }
}

/// The rib arc of side `s` at height `y`: from beside the spine, out and
/// round to the front.
fn rib_arc(k: f64, s: f64, y: f64) -> Vec<Vec3> {
    (0..=8)
        .map(|i| {
            let a = 0.8 * std::f64::consts::PI * (i as f64) / 8.0; // 0 = back, 0.8 pi = front side
            [s * k * (0.01 + 0.11 * a.sin()), k * (y - 0.03 * (i as f64) / 8.0), k * (-0.02 + 0.07 * (1.0 - a.cos()))]
        })
        .collect()
}

/// Bones: 0 pelvis, 1..=3 spine_01..03, 4 neck_01, 5 girdle_l, 6 clavicle_l,
/// 7 girdle_r, 8 clavicle_r. Mesh vertex ranges are returned per piece.
fn torso(k: f64) -> (IrScene, Pieces) {
    let mut sk = IrSkeleton { id: 0, name: "rig".into(), bones: Vec::new(), root_count: 1 };
    sk.bones.push(bone(0, -1, "pelvis", [0.0, k * 0.9, 0.0]));
    sk.bones.push(bone(1, 0, "spine_01", [0.0, k * (SPINE_Y[0] - 0.9), 0.0]));
    sk.bones.push(bone(2, 1, "spine_02", [0.0, k * (SPINE_Y[1] - SPINE_Y[0]), 0.0]));
    sk.bones.push(bone(3, 2, "spine_03", [0.0, k * (SPINE_Y[2] - SPINE_Y[1]), 0.0]));
    sk.bones.push(bone(4, 3, "neck_01", [0.0, k * 0.15, 0.0]));
    sk.bones.push(bone(5, 3, "girdle_l", [k * 0.02, k * 0.1, k * 0.13]));
    sk.bones.push(bone(6, 5, "clavicle_l", [0.0, 0.0, 0.0]));
    sk.bones.push(bone(7, 3, "girdle_r", [-k * 0.02, k * 0.1, k * 0.13]));
    sk.bones.push(bone(8, 7, "clavicle_r", [0.0, 0.0, 0.0]));
    let world = sk.world_bind_matrices();
    let ibm: Vec<Mat4> = world.iter().map(|m| mat4_inverse(m).unwrap()).collect();

    let mut m = IrMesh { id: 0, name: "body".into(), ..IrMesh::default() };
    let mut infl = Vec::new();
    let mut pieces = Pieces::default();
    // Skeleton material first: ribs, cartilage, sternum, vertebra.
    let spine_of = |y: f64| if y > SPINE_Y[2] { 3 } else if y > SPINE_Y[1] { 2 } else { 1 };
    for (i, &y) in RIB_Y.iter().enumerate() {
        for s in [1.0, -1.0] {
            let at = m.positions.len();
            let arc = rib_arc(k, s, y);
            strip(&mut m, &mut infl, &arc, 0.006 * k, spine_of(y));
            pieces.ribs.push((i, s, at..m.positions.len(), arc[0], *arc.last().unwrap(), spine_of(y)));
            // Cartilage: from the rib's front end towards the sternum.
            let end = *arc.last().unwrap();
            let at = m.positions.len();
            let (a, b) = ([end[0] * 1.02, end[1], end[2] + 0.004 * k], [s * k * 0.02, end[1] + 0.01 * k, k * 0.14]);
            let cart: Vec<Vec3> = (0..5).map(|j| bw_math::add(a, bw_math::scale(bw_math::sub(b, a), j as f64 / 4.0))).collect();
            strip(&mut m, &mut infl, &cart, 0.006 * k, spine_of(y));
            pieces.cartilage.push((i, s, at..m.positions.len()));
        }
    }
    let at = m.positions.len();
    strip(&mut m, &mut infl, &[[0.0, k * 1.40, k * 0.145], [0.0, k * 1.35, k * 0.148], [0.0, k * 1.30, k * 0.15], [0.0, k * 1.24, k * 0.146], [0.0, k * 1.18, k * 0.14]], 0.004 * k, 3);
    pieces.sternum = at..m.positions.len();
    let at = m.positions.len();
    strip(&mut m, &mut infl, &[[-0.01 * k, k * 1.2, -0.01 * k], [0.01 * k, k * 1.2, -0.01 * k]], 0.03 * k, 2);
    pieces.vertebra = at..m.positions.len();
    let bone_tris = m.indices.len() as u32;
    // Muscle material: a rib-shaped band (must stay), and the body's extent.
    let at = m.positions.len();
    strip(&mut m, &mut infl, &rib_arc(k, 1.0, 1.18), 0.006 * k, 2);
    pieces.muscle = at..m.positions.len();
    strip(&mut m, &mut infl, &[[0.0, 0.0, 0.0], [0.05 * k, 0.0, 0.0]], 1.6 * k, 0);
    let all = m.indices.len() as u32;
    m.submeshes = vec![Submesh { start: 0, count: bone_tris, material: Some(1) }, Submesh { start: bone_tris, count: all - bone_tris, material: Some(0) }];
    m.skin = Some(IrSkinBinding { skeleton: 0, influences_per_vertex: infl, inverse_bind_matrices: ibm });

    let mat = |name: &str| IrMaterial { name: name.into(), ..IrMaterial::default() };
    let mut scene = IrScene { skeletons: vec![sk], meshes: vec![m], materials: vec![mat("muscles"), mat("bones")], ..IrScene::default() };
    // A clip turning and moving the left girdle (linear) and the right one
    // (cubic spline, with tangents), and bending the spine.
    let q = |ax: Vec3, a: f64| bw_math::quat_from_axis_angle(ax, a).map(|x| x as f32);
    let rot = |id: u32, keys: &[[f32; 4]]| IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id: id },
        path: AnimPath::Rotation,
        interpolation: Interpolation::Linear,
        times: (0..keys.len()).map(|i| i as f32).collect(),
        values: keys.iter().flatten().copied().collect(),
    };
    let tr = |t: Vec3| [t[0] as f32, t[1] as f32, t[2] as f32];
    let g = [k * 0.02, k * 0.1, k * 0.13];
    let mut ch = vec![
        rot(5, &[q([0.0, 0.0, 1.0], 0.0), q([0.0, 0.0, 1.0], 0.6), q([1.0, 0.0, 0.0], -0.4)]),
        IrAnimChannel {
            target: AnimTarget::Bone { skeleton: 0, bone_id: 5 },
            path: AnimPath::Translation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 2.0],
            values: [tr(g), tr([g[0] + 0.01 * k, g[1] + 0.02 * k, g[2]])].concat(),
        },
        rot(3, &[q([1.0, 0.0, 0.0], 0.0), q([1.0, 0.0, 0.0], 0.5), q([0.0, 0.0, 1.0], 0.3)]),
    ];
    let gr = [-g[0], g[1], g[2]];
    let qr0 = q([0.0, 0.0, 1.0], -0.2);
    let qr1 = q([0.0, 1.0, 0.0], 0.7);
    ch.push(IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id: 7 },
        path: AnimPath::Rotation,
        interpolation: Interpolation::CubicSpline,
        times: vec![0.0, 2.0],
        values: [[0.0, 0.1, 0.0, 0.0], qr0, [0.05, 0.0, 0.1, 0.0], [0.0, 0.0, 0.1, 0.0], qr1, [0.0; 4]].concat(),
    });
    ch.push(IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id: 7 },
        path: AnimPath::Translation,
        interpolation: Interpolation::CubicSpline,
        times: vec![0.0, 2.0],
        values: [[0.0; 3], tr(gr), tr([0.01 * k, 0.0, 0.02 * k]), tr([0.0, 0.03 * k, 0.0]), tr([gr[0], gr[1] + 0.02 * k, gr[2]]), [0.0; 3]].concat(),
    });
    scene.animations.push(IrAnimationClip { name: "shrug".into(), channels: ch });
    (scene, pieces)
}

#[derive(Default)]
struct Pieces {
    /// (rib index top-down, side, vertices, first arc point, last arc point, spine bone)
    ribs: Vec<(usize, f64, std::ops::Range<usize>, Vec3, Vec3, u32)>,
    cartilage: Vec<(usize, f64, std::ops::Range<usize>)>,
    sternum: std::ops::Range<usize>,
    vertebra: std::ops::Range<usize>,
    muscle: std::ops::Range<usize>,
}

fn head(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}
fn dist(a: Vec3, b: Vec3) -> f64 {
    bw_math::length(bw_math::sub(a, b))
}

/// World matrices by bone id at clip time `t`.
fn posed(scene: &IrScene, t: f32) -> std::collections::BTreeMap<u32, Mat4> {
    let s = sample_clip(scene, &scene.animations[0], t);
    let sk = &scene.skeletons[0];
    let w = Pose { locals: s.pose.skeletons[0].locals.clone() }.world(sk);
    sk.bones.iter().zip(w).map(|(b, m)| (b.id, m)).collect()
}

/// Linear-blend skinned positions at clip time `t`.
fn skinned(scene: &IrScene, t: f32) -> Vec<Vec3> {
    let s = sample_clip(scene, &scene.animations[0], t);
    let sk = &scene.skeletons[0];
    let w = Pose { locals: s.pose.skeletons[0].locals.clone() }.world(sk);
    let m = &scene.meshes[0];
    let skin = m.skin.as_ref().unwrap();
    m.positions
        .iter()
        .zip(&skin.influences_per_vertex)
        .map(|(p, inf)| {
            let p = [p[0] as f64, p[1] as f64, p[2] as f64];
            inf.iter().fold([0.0; 3], |acc, x| {
                let mm = mat4_mul(&w[x.bone_index as usize], &skin.inverse_bind_matrices[x.bone_index as usize]);
                bw_math::add(acc, bw_math::scale(mat4_transform_point(&mm, p), x.weight as f64))
            })
        })
        .collect()
}

#[test]
fn ribcage_is_read_from_the_rib_pieces_at_any_size() {
    for k in [1.0, 0.01, 120.0] {
        let (mut scene, pieces) = torso(k);
        let before_rest: std::collections::BTreeMap<u32, Mat4> = {
            let sk = &scene.skeletons[0];
            sk.bones.iter().zip(sk.world_rest_matrices()).map(|(b, m)| (b.id, m)).collect()
        };
        let before_pose: Vec<_> = [0.0f32, 0.7, 1.4, 2.0].iter().map(|&t| posed(&scene, t)).collect();
        let before_skin: Vec<_> = [0.0f32, 0.7, 1.4, 2.0].iter().map(|&t| skinned(&scene, t)).collect();
        let r = add_ribcage(&mut scene, 0).unwrap_or_else(|e| panic!("k={k}: {e}"));
        let tol = 1e-6 * k;
        let sk = &scene.skeletons[0];
        let idx = |name: &str| sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("k={k}: no {name}"));

        // Names, count, parents, order.
        assert_eq!(r.ribs.len(), 6, "k={k}: {:?}", r.ribs.iter().map(|b| &b.name).collect::<Vec<_>>());
        assert!(sk.bones.iter().enumerate().all(|(i, b)| b.parent_index < i as i32), "k={k}: bone order is parents first");
        let rest = sk.world_rest_matrices();
        let bind = sk.world_bind_matrices();
        let chain_of = |i: usize, s: f64| -> Vec<String> {
            let sfx = if s > 0.0 { "l" } else { "r" };
            vec![format!("rib_{:02}_{sfx}", i + 1), format!("rib_{:02}_mid_{sfx}", i + 1), format!("rib_{:02}_end_{sfx}", i + 1)]
        };
        let pos = |v: usize| scene.meshes[0].positions[v].map(f64::from);
        for (i, s, verts, first, _, spine) in &pieces.ribs {
            let chain = chain_of(*i, *s);
            let ids: Vec<usize> = chain.iter().map(|n| idx(n)).collect();
            let name = &chain[0];
            // A chain from the spine bone the piece was weighted to.
            assert_eq!(sk.bones[ids[0]].parent_index, *spine as i32, "k={k}: {name} hangs on the spine bone its piece was weighted to");
            assert_eq!(sk.bones[ids[1]].parent_index, ids[0] as i32, "k={k}: {} on {name}", chain[1]);
            assert_eq!(sk.bones[ids[2]].parent_index, ids[1] as i32, "k={k}: {} on {}", chain[2], chain[1]);
            // Head at the piece's vertex nearest the spine (the arc start,
            // lower row), the end segment's tail at its farthest vertex.
            let h = head(&rest[ids[0]]);
            assert!(dist(h, *first) < tol, "k={k}: {name} head {h:?} vs {first:?}");
            let tail_of = |b: usize| mat4_transform_point(&rest[b], [0.0, sk.bones[b].length, 0.0]);
            let far = verts.clone().map(pos).max_by(|a, b| dist(*a, *first).total_cmp(&dist(*b, *first))).unwrap();
            assert!(dist(tail_of(ids[2]), far) < tol * 10.0, "k={k}: {} tail {:?} vs {far:?}", chain[2], tail_of(ids[2]));
            assert!(far[2] > 0.08 * k && far[0] * s > 0.05 * k, "k={k}: {name} reaches round to the front side");
            for (j, &b) in ids.iter().enumerate() {
                // Each segment ends where the next begins, and every joint
                // lies on the rib (within its strip width of a vertex).
                if j + 1 < ids.len() {
                    assert!(dist(tail_of(b), head(&rest[ids[j + 1]])) < tol * 10.0, "k={k}: {} tail meets {}", chain[j], chain[j + 1]);
                }
                let arc = rib_arc(k, *s, RIB_Y[*i]);
                let on_rib = arc
                    .windows(2)
                    .map(|w| {
                        let (p, a, d) = (head(&rest[b]), w[0], bw_math::sub(w[1], w[0]));
                        let t = (bw_math::dot(bw_math::sub(p, a), d) / bw_math::dot(d, d)).clamp(0.0, 1.0);
                        dist(p, bw_math::add(a, bw_math::scale(d, t)))
                    })
                    .fold(f64::INFINITY, f64::min);
                assert!(on_rib < 0.006 * k, "k={k}: {} head {:?} is {on_rib} off the rib", chain[j], head(&rest[b]));
                // Around the spine from back to front: each joint further
                // forward and further out than the one before.
                if j > 0 {
                    let (a, c) = (head(&rest[ids[j - 1]]), head(&rest[b]));
                    assert!(c[2] > a[2] && c[0] * s > a[0] * s + 0.01 * k, "k={k}: {} at {c:?} does not follow the curve from {a:?}", chain[j]);
                }
                // +Z bows out of the curve: away from the spine axis.
                let mid = bw_math::scale(bw_math::add(head(&rest[b]), tail_of(b)), 0.5);
                let radial = bw_math::normalize([mid[0], 0.0, mid[2]]).unwrap();
                let z = bw_math::sub(mat4_transform_point(&rest[b], [0.0, 0.0, 1.0]), head(&rest[b]));
                assert!(bw_math::dot(z, radial) > 0.3, "k={k}: {} +Z {z:?} bows outward ({radial:?})", chain[j]);
                let other = chain_of(*i, -*s)[j].clone();
                assert_eq!(Some(sk.bones[idx(&other)].id), sk.bones[b].symmetry_partner, "k={k}: {} partner", chain[j]);
                assert!(crate::ribcage::is_ribcage_bone(&sk.bones[b]));
            }
            let rep = r.ribs.iter().find(|x| &x.name == name).unwrap();
            assert_eq!(rep.segments, chain, "k={k}: report lists the chain");
            assert!(dist(rep.tail, far) < tol * 10.0);
        }
        let st = idx("sternum");
        assert_eq!(sk.bones[st].parent_index, 3, "k={k}: sternum under spine_03");
        assert!(dist(head(&rest[st]), [0.0, k * 1.404, k * 0.145]) < 0.002 * k, "k={k}: sternum head {:?}", head(&rest[st]));
        let st_tail = mat4_transform_point(&rest[st], [0.0, sk.bones[st].length, 0.0]);
        assert!(dist(st_tail, [0.0, k * 1.18, k * 0.14]) < 0.002 * k, "k={k}: sternum tail {st_tail:?}");
        for g in ["girdle_l", "girdle_r"] {
            assert_eq!(sk.bones[idx(g)].parent_index, st as i32, "k={k}: {g} hangs on the sternum");
        }
        assert_eq!(r.reparented, vec!["girdle_l".to_string(), "girdle_r".to_string()]);
        assert_eq!(r.channels_converted, 4, "k={k}: both girdles' rotation and translation");
        assert!(dist(r.ribs[0].head, pieces.ribs[0].3) < tol);
        assert!((r.height - 1.6 * k).abs() < 1e-6 * k);

        for b in &sk.bones {
            assert_eq!(b.rest_local.s, [1.0; 3], "k={k}: {} scale stays exactly 1", b.name);
            assert_eq!(b.bind_local.s, [1.0; 3], "k={k}: {} bind scale stays exactly 1", b.name);
        }
        // Every old bone keeps its world rest, bind and posed transforms.
        for (id, m) in &before_rest {
            let i = sk.index_of(*id).unwrap();
            assert!(bw_math::mat4_max_abs_diff(m, &rest[i]) < tol, "k={k}: {} rest moved", sk.bones[i].name);
            assert!(bw_math::mat4_max_abs_diff(m, &bind[i]) < tol, "k={k}: {} bind moved", sk.bones[i].name);
        }
        for (t, want) in [0.0f32, 0.7, 1.4, 2.0].iter().zip(&before_pose) {
            let got = posed(&scene, *t);
            for (id, m) in want {
                assert!(bw_math::mat4_max_abs_diff(m, &got[id]) < 1e-5 * k.max(1.0), "k={k} t={t}: bone {id} posed differently");
            }
        }

        // Weights: ribs + their cartilage rigid on the rib, sternum on the
        // sternum; everything else as it was. IBMs keep the rest skin exact.
        let skin = scene.meshes[0].skin.as_ref().unwrap();
        assert_eq!(skin.inverse_bind_matrices.len(), sk.bones.len());
        let only = |v: usize, b: usize| skin.influences_per_vertex[v] == vec![Influence { bone_index: b as u32, weight: 1.0 }];
        for ((i, s, verts, ..), (_, _, cart)) in pieces.ribs.iter().zip(&pieces.cartilage) {
            let ids: Vec<usize> = chain_of(*i, *s).iter().map(|n| idx(n)).collect();
            // Each rib vertex rigid on one segment, in order along the rib
            // (the arc runs from the spine to the tip), all three used; the
            // cartilage on the end segment.
            let seg: Vec<usize> = verts.clone().map(|v| ids.iter().position(|&b| only(v, b)).unwrap_or_else(|| panic!("k={k}: rib {i} side {s} vertex {v} not rigid on its chain: {:?}", skin.influences_per_vertex[v]))).collect();
            assert!(seg.windows(2).all(|w| w[0] <= w[1] || (w[0] as i32 - w[1] as i32).abs() <= 1), "k={k}: rib {i} segments out of order {seg:?}");
            assert!((0..3).all(|j| seg.contains(&j)), "k={k}: rib {i} every segment owns part of the rib {seg:?}");
            assert_eq!((seg[0], *seg.last().unwrap()), (0, 2), "k={k}: rib {i} starts on the first segment, ends on the last");
            assert!(cart.clone().all(|v| only(v, ids[2])), "k={k}: rib {i} side {s} cartilage rigid on the end segment");
        }
        assert_eq!(r.cartilage_vertices, pieces.cartilage.iter().map(|c| c.2.len()).sum::<usize>());
        assert!(pieces.sternum.clone().all(|v| only(v, st)), "k={k}: sternum rigid");
        for v in pieces.vertebra.clone().chain(pieces.muscle.clone()) {
            assert_eq!(skin.influences_per_vertex[v].len(), 2, "k={k}: vertex {v} kept its weights");
        }
        // Not-rib vertices deform exactly as before in every pose.
        let rigid: Vec<bool> = (0..scene.meshes[0].positions.len()).map(|v| skin.influences_per_vertex[v].len() == 1).collect();
        for (t, want) in [0.0f32, 0.7, 1.4, 2.0].iter().zip(&before_skin) {
            let got = skinned(&scene, *t);
            for v in (0..got.len()).filter(|&v| !rigid[v]) {
                assert!(dist(got[v], want[v]) < 1e-5 * k, "k={k} t={t}: vertex {v} moved");
            }
        }
        // At bind every vertex, the rigid ones included, stays put.
        let s = Pose::bind(sk).world(sk);
        for (v, p) in scene.meshes[0].positions.iter().enumerate() {
            let p = [p[0] as f64, p[1] as f64, p[2] as f64];
            let q = skin.influences_per_vertex[v].iter().fold([0.0; 3], |acc, x| {
                let mm = mat4_mul(&s[x.bone_index as usize], &skin.inverse_bind_matrices[x.bone_index as usize]);
                bw_math::add(acc, bw_math::scale(mat4_transform_point(&mm, p), x.weight as f64))
            });
            assert!(dist(p, q) < tol * 10.0, "k={k}: vertex {v} moves at bind ({p:?} -> {q:?})");
        }
    }
}

#[test]
fn ribcage_refuses_twice_and_without_rib_geometry() {
    let (mut scene, _) = torso(1.0);
    add_ribcage(&mut scene, 0).unwrap();
    assert_eq!(add_ribcage(&mut scene, 0), Err(RibcageError::AlreadyHasRibs));

    // Only muscle material: no ribs to read.
    let (mut scene, _) = torso(1.0);
    scene.meshes[0].submeshes[0].material = Some(0);
    scene.materials[1].name = "skin".into();
    let r = add_ribcage(&mut scene, 0);
    // Without a skeleton material every piece counts, so the ribs are still
    // found, plus the muscle band (a fourth left rib).
    assert_eq!(r.map(|r| r.ribs.len()), Ok(7));

    let (mut scene, _) = torso(1.0);
    let n = scene.meshes[0].positions.len();
    for v in 0..n {
        scene.meshes[0].skin.as_mut().unwrap().influences_per_vertex[v] = vec![Influence { bone_index: 0, weight: 1.0 }];
    }
    assert_eq!(add_ribcage(&mut scene, 0), Err(RibcageError::NoRibs), "pieces weighted to the pelvis are not ribs");

    let (mut scene, _) = torso(1.0);
    scene.meshes[0].skin = None;
    assert_eq!(add_ribcage(&mut scene, 0), Err(RibcageError::NoSkin));
    assert_eq!(add_ribcage(&mut scene, 9), Err(RibcageError::NoSkeleton));

    let (mut scene, _) = torso(1.0);
    for b in scene.skeletons[0].bones.iter_mut() {
        b.name = b.name.replace("spine", "back");
    }
    assert_eq!(add_ribcage(&mut scene, 0), Err(RibcageError::NoSpine));
}

/// A body without rib geometry: one elliptical tube (half-widths 0.15 across,
/// 0.1 deep) 1.7 tall, all skin on the hips, facing +Z turned by `yaw`
/// degrees about +Y, scaled by `k`. Bones: 0 hips, 1..=4 spine_01..04 (y 1.0
/// .. 1.3), 5 neck (1.45), 6 head, 7/8 shoulder_l/r, 9/10 thigh_l/r.
fn tube_body(k: f64, yaw: f64) -> IrScene {
    let (c, s) = (yaw.to_radians().cos(), yaw.to_radians().sin());
    let turn = |p: Vec3| [k * (c * p[0] + s * p[2]), k * p[1], k * (-s * p[0] + c * p[2])];
    let rows: [(&str, i32, Vec3); 11] = [
        ("hips", -1, [0.0, 0.9, 0.0]),
        ("spine_01", 0, [0.0, 1.0, 0.0]),
        ("spine_02", 1, [0.0, 1.1, 0.0]),
        ("spine_03", 2, [0.0, 1.2, 0.0]),
        ("spine_04", 3, [0.0, 1.3, 0.0]),
        ("neck", 4, [0.0, 1.45, 0.0]),
        ("head", 5, [0.0, 1.55, 0.0]),
        ("shoulder_l", 4, [0.03, 1.38, 0.02]),
        ("shoulder_r", 4, [-0.03, 1.38, 0.02]),
        ("thigh_l", 0, [0.1, 0.85, 0.0]),
        ("thigh_r", 0, [-0.1, 0.85, 0.0]),
    ];
    let mut sk = IrSkeleton { id: 0, name: "body".into(), bones: Vec::new(), root_count: 1 };
    for (i, (name, parent, at)) in rows.iter().enumerate() {
        let t = if *parent < 0 { turn(*at) } else { bw_math::sub(turn(*at), turn(rows[*parent as usize].2)) };
        sk.bones.push(bone(i as u32, *parent, name, t));
    }
    let ibm: Vec<Mat4> = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    let mut m = IrMesh { id: 0, name: "body".into(), ..IrMesh::default() };
    let (rings, seg) = (341u32, 72u32);
    for r in 0..rings {
        for j in 0..seg {
            let a = std::f64::consts::TAU * j as f64 / seg as f64;
            let q = turn([0.15 * a.cos(), 1.7 * r as f64 / (rings - 1) as f64, 0.1 * a.sin()]);
            m.positions.push([q[0] as f32, q[1] as f32, q[2] as f32]);
        }
    }
    for r in 0..rings - 1 {
        for j in 0..seg {
            let (a, b, c2, d) = (r * seg + j, r * seg + (j + 1) % seg, (r + 1) * seg + j, (r + 1) * seg + (j + 1) % seg);
            m.indices.extend([a, b, c2, b, d, c2]);
        }
    }
    let infl = vec![vec![Influence { bone_index: 0, weight: 1.0 }]; m.positions.len()];
    m.skin = Some(IrSkinBinding { skeleton: 0, influences_per_vertex: infl, inverse_bind_matrices: ibm });
    IrScene { skeletons: vec![sk], meshes: vec![m], ..IrScene::default() }
}

#[test]
fn surface_ribcage_follows_the_body_at_any_size_and_facing() {
    use crate::ribcage::{SURFACE_INSET, SURFACE_RIB_ANGLES, add_surface_ribcage, is_ribcage_bone};
    for (k, yaw) in [(1.0, 0.0), (0.01, 0.0), (120.0, 0.0), (1.0, 90.0), (1.0, -135.0)] {
        let mut scene = tube_body(k, yaw);
        let before = scene.clone();
        let rep = add_surface_ribcage(&mut scene, 0).unwrap_or_else(|e| panic!("k={k} yaw={yaw}: {e}"));
        let sk = &scene.skeletons[0];
        // Thoracic band: 1.45 - 0.16 * 1.7 = 1.178, so spine_04 then spine_03.
        let names: Vec<&str> = rep.ribs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["rib_01_l", "rib_01_r", "rib_02_l", "rib_02_r"], "k={k} yaw={yaw}");
        let parents: Vec<&str> = rep.ribs.iter().map(|r| r.parent.as_str()).collect();
        assert_eq!(parents, ["spine_04", "spine_04", "spine_03", "spine_03"]);
        assert_eq!(sk.bones.len(), 11 + 12);
        // The original bones, weights and skin are untouched.
        assert_eq!(&sk.bones[..11], &before.skeletons[0].bones[..]);
        let (skin, skin0) = (scene.meshes[0].skin.as_ref().unwrap(), before.meshes[0].skin.as_ref().unwrap());
        assert_eq!(skin.influences_per_vertex, skin0.influences_per_vertex);
        assert_eq!(&skin.inverse_bind_matrices[..11], &skin0.inverse_bind_matrices[..]);
        assert_eq!(skin.inverse_bind_matrices.len(), sk.bones.len());
        let world = sk.world_bind_matrices();
        let (c, s) = (yaw.to_radians().cos(), yaw.to_radians().sin());
        // Back into the body's own frame (faces +Z, left +X), unit size.
        let own = |p: Vec3| [(c * p[0] - s * p[2]) / k, p[1] / k, (s * p[0] + c * p[2]) / k];
        for (ri, rib) in rep.ribs.iter().enumerate() {
            let side = if ri % 2 == 0 { 1.0 } else { -1.0 };
            let spine = if ri < 2 { 4 } else { 3 };
            assert_eq!(rib.segments.len(), 3);
            let mut parent = spine;
            let mut at = head(&world[spine]);
            for (si, seg) in rib.segments.iter().enumerate() {
                let b = sk.bones.iter().position(|b| &b.name == seg).unwrap();
                let bb = &sk.bones[b];
                assert!(is_ribcage_bone(bb) && bb.semantic_tags.iter().any(|t| t == "ribcage"), "{seg}");
                assert_eq!(bb.parent_index, parent as i32, "{seg} hangs on the previous segment");
                assert_eq!(bb.side, if side > 0.0 { bw_ir::BoneSide::Left } else { bw_ir::BoneSide::Right });
                assert!(dist(head(&world[b]), at) < 1e-9 * k.max(1.0), "{seg} starts where the last one ended");
                let ident = mat4_mul(&skin.inverse_bind_matrices[b], &world[b]);
                assert!((0..16).all(|i| (ident[i] - bw_math::IDENTITY[i]).abs() < 1e-9), "{seg} ibm");
                let tail = mat4_transform_point(&world[b], [0.0, bb.length, 0.0]);
                // The joint: SURFACE_INSET of the way to the ellipse in its
                // direction (the mesh's 5-degree facets lie a little inside).
                let q = own(tail);
                let th = SURFACE_RIB_ANGLES[si].to_radians();
                let u = [side * th.sin(), 0.0, -th.cos()];
                let r = 1.0 / ((u[0] / 0.15).powi(2) + (u[2] / 0.1).powi(2)).sqrt();
                let want = [SURFACE_INSET * r * u[0], own(head(&world[spine]))[1], SURFACE_INSET * r * u[2]];
                assert!(dist(q, want) < 0.03 * r, "k={k} yaw={yaw} {seg}: {q:?} want {want:?}");
                assert!((q[0] / 0.15).powi(2) + (q[2] / 0.1).powi(2) < 0.9, "{seg} inside the body");
                at = tail;
                parent = b;
            }
            // Partners across the sides.
            let me = sk.bones.iter().find(|b| b.name == rib.name).unwrap();
            let other = sk.bones.iter().find(|b| Some(b.id) == me.symmetry_partner).unwrap();
            assert_eq!(other.name, if side > 0.0 { rib.name.replace("_l", "_r") } else { rib.name.replace("_r", "_l") });
        }
        assert_eq!(add_surface_ribcage(&mut scene, 0), Err(RibcageError::AlreadyHasRibs));
    }
    let mut scene = tube_body(1.0, 0.0);
    scene.meshes[0].skin = None;
    assert_eq!(add_surface_ribcage(&mut scene, 0), Err(RibcageError::NoSkin));
    assert_eq!(add_surface_ribcage(&mut tube_body(1.0, 0.0), 3), Err(RibcageError::NoSkeleton));
    let mut scene = tube_body(1.0, 0.0);
    scene.skeletons[0].bones[5].name = "collar".into();
    assert_eq!(add_surface_ribcage(&mut scene, 0), Err(RibcageError::NoSpine));
    let mut scene = tube_body(1.0, 0.0);
    scene.meshes[0].positions.iter_mut().for_each(|p| p[1] += 10.0);
    assert_eq!(add_surface_ribcage(&mut scene, 0), Err(RibcageError::NoRibs), "no surface at the spine's height");
}