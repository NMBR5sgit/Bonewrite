//! Rebinding the meshes after a skeleton transplant
//! (`bw_rig_engine::transplant_scene`): one call shared by the CLI's
//! `--transplant` and the tests, so both weight the same way.
//!
//! Every mesh first gets automatic weights (the fallback); when the source
//! rig came with its own skin, the author's weights are then transferred
//! from the source body laid onto the fitted rig
//! (`bw_rig_engine::source_skin_surface`) to every vertex within reach.
//! Geometric weights cannot know which skin a muscle helper owns; the author
//! does (run 18: heat diffusion gave the upper-arm pectoral helper the elbow,
//! and its swing tore the arm in the squat).

use crate::auto::{AutoInput, AutoSettings, auto_weights};
use crate::ops::{self, TransferSource};
use bw_ir::{IrScene, IrSkinBinding, SkeletonId};

/// Where the author's weights come from.
pub struct SourceSkin<'a> {
    /// The imported source scene, its skeleton at `skeleton_index`.
    pub scene: &'a IrScene,
    pub skeleton_index: usize,
    /// The fit's uniform scale and facing mirror (`Transplanted::scale`,
    /// `Transplanted::flipped`).
    pub scale: f64,
    pub mirror_z: bool,
    /// Target vertices farther than `reach` x the target's size (largest
    /// rest bounding-box extent of all its meshes) from the laid-on source
    /// body keep their automatic weights (hair, props, clothing that stands
    /// off). Relative, so a 30 cm figurine and a 3 m giant behave alike;
    /// [`DEFAULT_REACH`] suits a body of the source's shape class.
    pub reach: f64,
}

/// Transfer reach as a fraction of the target's size (0.15 m on a 1.9 m body).
pub const DEFAULT_REACH: f64 = 0.08;

/// Surface distance the helper weights are smoothed over, as a fraction of
/// the target's size (2 cm on a 1.9 m body).
pub const HELPER_SMOOTH_FRACTION: f64 = 0.0105;

/// Largest extent of the bounding box of `positions` (0 when empty).
pub fn model_size(positions: &[[f32; 3]]) -> f64 {
    if positions.is_empty() {
        return 0.0;
    }
    let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
    for p in positions {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k] as f64);
            hi[k] = hi[k].max(p[k] as f64);
        }
    }
    (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RebindReport {
    pub meshes: usize,
    pub vertices: usize,
    /// Vertices without any influence afterwards (must be 0).
    pub unweighted: usize,
    /// Vertices that took the source author's weights.
    pub transferred: usize,
    /// Vertices beyond the reach that kept their automatic weights.
    pub out_of_reach: usize,
    /// Source influences on bones the fitted rig lacks (dropped).
    pub dropped_influences: usize,
    /// Transferred vertices that lost over half of a helper weight because
    /// their automatic weights lie mostly on the helper's other body side
    /// (included in `transferred`).
    pub side_reverted: usize,
    /// Mean share of a vertex's weight on helper bones (the author's 7.5 %
    /// on the muscle rig's own body).
    pub helper_share: f64,
    /// Smoothing passes over the helper weights (from the mesh density).
    pub smoothing_iterations: usize,
    /// The target's size every distance above is relative to
    /// ([`model_size`] of all its meshes, model units).
    pub model_size: f64,
}

/// -1 right, 1 left, 0 centre/unknown: the bone's side label, else its name
/// (`_l` / `.L` / `left...` suffix or prefix conventions).
fn side_of(b: &bw_ir::IrBone) -> i8 {
    match b.side {
        bw_ir::BoneSide::Left => return 1,
        bw_ir::BoneSide::Right => return -1,
        _ => {}
    }
    let n = b.name.to_ascii_lowercase();
    let ends = |s: &[&str]| s.iter().any(|x| n.ends_with(x));
    if ends(&["_l", ".l", "-l", " l"]) || n.starts_with("left") || n.contains("_l_") || n.contains("left") {
        1
    } else if ends(&["_r", ".r", "-r", " r"]) || n.starts_with("right") || n.contains("_r_") || n.contains("right") {
        -1
    } else {
        0
    }
}

/// Muscle / ease helper bones (tagged by the transplant fit).
pub fn is_helper(b: &bw_ir::IrBone) -> bool {
    b.semantic_tags.iter().any(|t| t == "muscle" || t == "ease")
}

/// Weight every mesh of `scene` to skeleton `sk_id`, limit to 4 influences
/// and bind with rest-pose inverse bind matrices. `Err` names the failing
/// mesh.
///
/// Without a `source` skin (or a rig without helpers) every deform bone gets
/// automatic weights. With one, the weights are split by who knows best:
///
/// * the core bones' weights are automatic (heat diffusion over her own
///   surface: smooth, and blind to how far her body is from the source's);
/// * the helper bones' share comes from the author: the helper part of the
///   transferred source weights, smoothed over her mesh, with the core
///   weights scaled to the rest. The muscle rig puts 7.5 % of its skin on
///   helpers; heat diffusion gave `pectoral_middle_l` 0.61 at the elbow and
///   its swing tore the arm, while transferring every weight made her neck
///   and shoulders noisy wherever her surface stands off the source's
///   (closest points of neighbouring vertices fall on different parts).
pub fn rebind_transplanted(scene: &mut IrScene, sk_id: SkeletonId, source: Option<&SourceSkin<'_>>) -> Result<RebindReport, String> {
    use bw_ir::Influence;
    let sk = scene.skeleton(sk_id).ok_or_else(|| format!("skeleton {sk_id} is missing"))?.clone();
    let nb = sk.bones.len();
    let ibms = bw_rig_engine::rebind_ibms(scene, sk_id);
    let world: Vec<bw_math::Mat4> = ibms.iter().map(|m| bw_math::mat4_inverse(m).unwrap_or(bw_math::IDENTITY)).collect();
    let helper: Vec<bool> = sk.bones.iter().map(|b| b.deform && is_helper(b)).collect();
    let surface = if helper.iter().any(|&h| h) {
        source.and_then(|s| bw_rig_engine::source_skin_surface(s.scene, s.skeleton_index, &sk, &world, s.scale, s.mirror_z).map(|surf| (surf, s.reach)))
    } else {
        None
    };
    // Only helper influences are taken from the source.
    let helper_map: Option<Vec<Option<u32>>> = surface.as_ref().map(|(s, _)| s.bone_map.iter().map(|m| m.filter(|&j| helper[j as usize])).collect());
    // Ribs and the sternum ride their spine bone rigidly (no keys of their
    // own): the skin over them is the spine's. Heat-weighted as bones of
    // their own they split the chest's core weight into slivers that the
    // 4-influence limit then drops, inflating the helpers' share (run 18:
    // trapezius_middle_l 13 -> 20 % of her upper body, shoulder bulge p95
    // 1.18 -> 1.46 with the arms down).
    let rider: Vec<bool> = sk.bones.iter().map(bw_rig_engine::ribcage::is_ribcage_bone).collect();
    let core_mask: Vec<bool> = sk.bones.iter().zip(&helper).zip(&rider).map(|((b, &h), &r)| b.deform && !h && !r).collect();
    let mut rep = RebindReport { meshes: scene.meshes.len(), ..Default::default() };
    let (mut share_sum, mut share_n) = (0.0f64, 0usize);
    // Every mesh is weighted as one surface: a body exported in 64k-vertex
    // chunks weighted chunk by chunk cracks along the chunk seams (run 18:
    // a heel fragment alone in its chunk took thigh_l 1.00 while its seam
    // twin in the next chunk took the shin; the squat opened it by 0.7 m).
    // Seam duplicates weld in the solve and get identical weights.
    let (mut positions, mut indices, mut offsets) = (Vec::new(), Vec::new(), Vec::with_capacity(scene.meshes.len() + 1));
    for mi in 0..scene.meshes.len() {
        let plan = crate::plan_bind(scene, mi as u32, sk_id).map_err(|e| format!("mesh {mi} could not be bound: {}", e.message))?;
        let base = positions.len() as u32;
        offsets.push(positions.len());
        indices.extend(plan.indices.iter().map(|&i| i + base));
        positions.extend_from_slice(&plan.positions);
    }
    offsets.push(positions.len());
    let size = model_size(&positions);
    rep.model_size = size;
    let settings = AutoSettings { bone_mask: if surface.is_some() {
            Some(core_mask.clone())
        } else if rider.iter().any(|&r| r) {
            // No author skin: the helpers are heat-weighted too; only the
            // riders stay out.
            Some(sk.bones.iter().zip(&rider).map(|(b, &r)| b.deform && !r).collect())
        } else {
            None
        }, ..AutoSettings::default() };
    let mut w = auto_weights(&AutoInput { positions: &positions, indices: &indices, skeleton: &sk, existing: None }, &settings, &mut |_, _| true)
        .map_err(|e| format!("weights failed: {e}"))?
        .weights;
    if let (Some((surf, reach)), Some(map)) = (&surface, &helper_map) {
        // Author's weights at the closest source point, all bones, so the
        // helper share is relative to the author's whole weight there.
        let src = TransferSource { positions: &surf.positions, indices: &surf.indices, weights: &surf.weights };
        let all: Vec<Option<u32>> = surf.bone_map.iter().map(|m| m.filter(|&j| sk.bones[j as usize].deform)).collect();
        let mut t: ops::Weights = vec![Vec::new(); positions.len()];
        let st = ops::transfer(&src, &all, &positions, &mut t, None, *reach * size, nb);
        rep.out_of_reach += st.failed.len();
        rep.transferred += positions.len() - st.failed.len();
        rep.dropped_influences += st.removed;
        // Helper part + the core remainder on a virtual bone `nb`, so the
        // smoothing (which renormalises) keeps the split.
        let sides: Vec<i8> = sk.bones.iter().map(side_of).collect();
        let mut split: ops::Weights = t
            .iter()
            .zip(&w)
            .map(|(tv, core)| {
                // A closest point on the other body side (inner thighs,
                // armpits) must not bring that side's helpers: each helper
                // keeps the share of the vertex's automatic weight that is
                // not on the opposite side. Continuous, so the midline (core
                // split ~50/50 between the thighs) gets half, not a coin flip.
                let on = |s: i8| core.iter().filter(|x| sides[x.bone_index as usize] == s).map(|x| x.weight).sum::<f32>();
                let (left, right) = (on(1), on(-1));
                let mut h: Vec<Influence> = tv
                    .iter()
                    .filter(|x| map[x.bone_index as usize].is_some())
                    .map(|x| {
                        let keep = match sides[x.bone_index as usize] {
                            1 => 1.0 - right,
                            -1 => 1.0 - left,
                            _ => 1.0,
                        };
                        Influence { bone_index: x.bone_index, weight: x.weight * keep.clamp(0.0, 1.0) }
                    })
                    .collect();
                if h.iter().zip(tv.iter().filter(|x| map[x.bone_index as usize].is_some())).any(|(a, b)| a.weight < b.weight * 0.5) {
                    rep.side_reverted += 1;
                }
                let hs: f32 = h.iter().map(|x| x.weight).sum();
                h.push(Influence { bone_index: nb as u32, weight: (1.0 - hs).max(0.0) });
                h
            })
            .collect();
        let topo = crate::Topology::new(&positions, &indices, crate::topology::default_weld_eps(&positions));
        // The closest source point jumps where her surface stands off the
        // source's (the gap between the thighs, folds), leaving helper weight
        // steps between neighbours that tear under the helper's own swing.
        // Smooth over a fixed surface distance, not a fixed vertex count:
        // diffusion spreads about sqrt(iterations) edges.
        let iters = smoothing_iterations(&positions, &indices, HELPER_SMOOTH_FRACTION * size);
        rep.smoothing_iterations = iters;
        ops::smooth(&mut split, &topo, None, iters, 0.5, &[], nb + 1);
        for (core, h) in w.iter_mut().zip(split) {
            let rest = h.iter().find(|x| x.bone_index as usize == nb).map_or(1.0, |x| x.weight);
            let mut out: Vec<Influence> = h.into_iter().filter(|x| (x.bone_index as usize) < nb).collect();
            share_sum += (1.0 - rest) as f64;
            share_n += 1;
            out.extend(core.iter().map(|x| Influence { bone_index: x.bone_index, weight: x.weight * rest }));
            *core = ops::canonical(&out, nb);
        }
        // The core split too: heat weights hand over between bones within a
        // few edges, which on a coarse patch is one long edge (run 18, her
        // upper back: spine_05 0.70 -> 0 across a 2.3 cm edge next to
        // blade_root_r stretched it x4.6, +8.5 cm in the squat). Same
        // size-relative radius as the helpers.
        ops::smooth(&mut w, &topo, None, iters, 0.5, &[], nb);
        // Up to 4 helpers + 4 core bones: back to 4, without creases.
        ops::limit_continuous(&mut w, 4, None, &[], nb);
        ops::prune(&mut w, 0.01, None, &[], nb);
        ops::normalize(&mut w, None, &[], nb);
    }
    rep.vertices = w.len();
    rep.unweighted = w.iter().filter(|v| v.is_empty()).count();
    for mi in (0..scene.meshes.len()).rev() {
        let part = w.split_off(offsets[mi]);
        scene.meshes[mi].skin = Some(IrSkinBinding { skeleton: sk_id, influences_per_vertex: part, inverse_bind_matrices: ibms.clone() });
    }
    rep.helper_share = if share_n > 0 { share_sum / share_n as f64 } else { 0.0 };
    Ok(rep)
}

/// Smoothing passes that spread weights over `radius` (model units) at the
/// mesh's median edge length (diffusion reaches about sqrt(passes) edges),
/// 4..=96. Depends only on radius / edge length, so scaling a model and its
/// radius together gives the same count.
pub fn smoothing_iterations(positions: &[[f32; 3]], indices: &[u32], radius: f64) -> usize {
    let mut e: Vec<f64> = indices
        .as_chunks::<3>().0.iter()
        .step_by(7)
        .map(|t| {
            let (a, b) = (positions[t[0] as usize], positions[t[1] as usize]);
            (((a[0] - b[0]) as f64).powi(2) + ((a[1] - b[1]) as f64).powi(2) + ((a[2] - b[2]) as f64).powi(2)).sqrt()
        })
        .filter(|l| *l > radius * 1e-6)
        .collect();
    if e.is_empty() || radius <= 0.0 {
        return 4;
    }
    let mid = e.len() / 2;
    let med = *e.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    ((radius / med).powi(2).round() as usize).clamp(4, 96)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{BoneSide, Influence, IrBone, IrMesh, IrSkeleton};
    use bw_math::Trs;

    fn bone(id: u32, parent: i32, name: &str, t: [f64; 3], len: f64, side: BoneSide, tags: &[&str]) -> IrBone {
        let trs = Trs { t, r: bw_math::QUAT_IDENTITY, s: [1.0; 3] };
        IrBone {
            id,
            parent_index: parent,
            name: name.into(),
            rest_local: trs,
            bind_local: trs,
            length: len,
            roll: 0.0,
            role: Default::default(),
            side,
            deform: true,
            semantic_tags: tags.iter().map(|s| s.to_string()).collect(),
            limits: None,
            symmetry_partner: None,
            standard_map: Default::default(),
            display: Default::default(),
            envelope: None,
            extensions: Default::default(),
        }
    }

    /// An upright arm tube (y 0..2, radius 0.1) at size `k`: root, upper_l
    /// (head y=0.6), a muscle helper beside the elbow (y=1.0), hand_l (y=1.4).
    fn arm(k: f64, radius: f64) -> (IrSkeleton, IrMesh) {
        let s = |v: [f64; 3]| [v[0] * k, v[1] * k, v[2] * k];
        let sk = IrSkeleton {
            id: 7,
            name: "arm".into(),
            bones: vec![
                bone(0, -1, "root", s([0.0, 0.0, 0.0]), 0.6 * k, BoneSide::None, &[]),
                bone(1, 0, "upper_l", s([0.0, 0.6, 0.0]), 0.8 * k, BoneSide::Left, &[]),
                bone(2, 1, "pectoral_l", s([0.05, 0.4, 0.0]), 0.1 * k, BoneSide::Left, &["muscle"]),
                bone(3, 1, "hand_l", s([0.0, 0.8, 0.0]), 0.6 * k, BoneSide::Left, &[]),
            ],
            root_count: 1,
        };
        let (rings, segs) = (41usize, 12usize);
        let mut positions = Vec::new();
        for r in 0..rings {
            for j in 0..segs {
                let a = j as f64 / segs as f64 * std::f64::consts::TAU;
                let p = s([radius * a.cos(), r as f64 * 0.05, radius * a.sin()]);
                positions.push([p[0] as f32, p[1] as f32, p[2] as f32]);
            }
        }
        let mut indices = Vec::new();
        for r in 0..rings - 1 {
            for j in 0..segs {
                let (a, b, c, d) = (r * segs + j, r * segs + (j + 1) % segs, (r + 1) * segs + j, (r + 1) * segs + (j + 1) % segs);
                indices.extend([a, c, b, b, c, d].map(|x| x as u32));
            }
        }
        let mesh = IrMesh {
            id: 0,
            name: "tube".into(),
            positions,
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            indices,
            submeshes: Vec::new(),
            blend_shapes: Vec::new(),
            skin: None,
        };
        (sk, mesh)
    }

    /// The author's skin on the unit tube: by height, with the helper taking
    /// 0.4 of the upper arm's skin on the rings around the elbow.
    fn source() -> IrScene {
        let (sk, mut m) = arm(1.0, 0.1);
        let heads = [[0.0, 0.0, 0.0], [0.0, 0.6, 0.0], [0.05, 1.0, 0.0], [0.0, 1.4, 0.0]];
        let w = m
            .positions
            .iter()
            .map(|p| {
                let y = p[1] as f64;
                let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
                if y < 0.6 {
                    one(0)
                } else if y >= 1.4 {
                    one(3)
                } else if (0.85..=1.15).contains(&y) {
                    vec![Influence { bone_index: 1, weight: 0.6 }, Influence { bone_index: 2, weight: 0.4 }]
                } else {
                    one(1)
                }
            })
            .collect();
        m.skin = Some(IrSkinBinding {
            skeleton: sk.id,
            influences_per_vertex: w,
            inverse_bind_matrices: heads.iter().map(|h| Trs { t: [-h[0], -h[1], -h[2]], r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }.to_mat4()).collect(),
        });
        let mut sc = IrScene::default();
        sc.skeletons.push(sk);
        sc.meshes.push(m);
        sc
    }

    /// Her body stands 1.5 % of her size off the source's (0.13 vs 0.1).
    fn target(k: f64) -> IrScene {
        let (sk, m) = arm(k, 0.13);
        let mut sc = IrScene::default();
        sc.skeletons.push(sk);
        sc.meshes.push(m);
        sc
    }

    fn helper_at(sc: &IrScene, y: f64, k: f64) -> f32 {
        let m = &sc.meshes[0];
        let skin = m.skin.as_ref().unwrap();
        let ring: Vec<f32> = m.positions.iter().zip(&skin.influences_per_vertex).filter(|(p, _)| ((p[1] as f64) / k - y).abs() < 1e-4).map(|(_, w)| w.iter().filter(|x| x.bone_index == 2).map(|x| x.weight).sum()).collect();
        assert!(!ring.is_empty(), "no ring at y={y}");
        ring.iter().sum::<f32>() / ring.len() as f32
    }

    #[test]
    fn helper_weights_come_from_the_author_and_follow_the_target_size() {
        let src = source();
        let mut runs = Vec::new();
        for k in [1.0, 10.0, 0.1] {
            let mut sc = target(k);
            let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: k, mirror_z: false, reach: DEFAULT_REACH };
            let rep = rebind_transplanted(&mut sc, 7, Some(&ss)).unwrap();
            assert_eq!(rep.unweighted, 0);
            assert_eq!(rep.transferred, rep.vertices, "x{k}: the laid-on source covers the whole tube");
            assert_eq!(rep.out_of_reach, 0);
            assert!((rep.model_size - 2.0 * k).abs() < 1e-5 * k, "x{k}: size {}", rep.model_size);
            let skin = sc.meshes[0].skin.as_ref().unwrap();
            assert_eq!(skin.inverse_bind_matrices.len(), 4);
            // Rest IBMs undo the scaled joint heads.
            assert!((skin.inverse_bind_matrices[3][13] + 1.4 * k).abs() < 1e-6 * k.max(1.0), "x{k}: hand IBM {:?}", skin.inverse_bind_matrices[3]);
            for v in &skin.influences_per_vertex {
                assert!(v.len() <= 4);
                assert!((v.iter().map(|x| x.weight).sum::<f32>() - 1.0).abs() < 1e-4);
            }
            // The helper owns what the author gave it, at the elbow only.
            let (at, below, above) = (helper_at(&sc, 1.0, k), helper_at(&sc, 0.3, k), helper_at(&sc, 1.8, k));
            assert!(at > 0.25 && at < 0.45, "x{k}: helper at the elbow {at}");
            assert!(below < 0.01 && above < 0.01, "x{k}: helper far from the elbow {below} / {above}");
            runs.push((k, rep.smoothing_iterations, skin.influences_per_vertex.clone()));
        }
        // Same body at 10x and 0.1x: same passes, same weights.
        let (_, it0, w0) = &runs[0];
        for (k, it, w) in &runs[1..] {
            assert_eq!(it, it0, "x{k}: the smoothing passes must not depend on the model size");
            for (a, b) in w0.iter().zip(w) {
                assert_eq!(a.iter().map(|x| x.bone_index).collect::<Vec<_>>(), b.iter().map(|x| x.bone_index).collect::<Vec<_>>(), "x{k}");
                for (x, y) in a.iter().zip(b) {
                    assert!((x.weight - y.weight).abs() < 2e-3, "x{k}: {} vs {}", x.weight, y.weight);
                }
            }
        }
    }

    /// Ribs and a sternum (rigid riders of their spine bone) get no skin of
    /// their own: with or without the author's skin, the weights are exactly
    /// those of the same rig without them, at any size, even with a rib
    /// lying right in the skin (y 0.3, where heat would hand it the ring).
    #[test]
    fn ribcage_bones_take_no_skin_and_leave_the_weights_unchanged() {
        let src = source();
        for k in [1.0, 10.0, 0.1] {
            for with_source in [false, true] {
                let run = |ribs: bool| {
                    let mut sc = target(k);
                    if ribs {
                        let bones = &mut sc.skeletons[0].bones;
                        bones.push(bone(4, 0, "rib_01_l", [0.1 * k, 0.3 * k, 0.0], 0.2 * k, BoneSide::Left, &[]));
                        bones.push(bone(5, 0, "sternum", [0.0, 0.35 * k, 0.12 * k], 0.1 * k, BoneSide::Center, &[]));
                        bones.push(bone(6, 0, "brace", [0.0, 0.2 * k, -0.12 * k], 0.1 * k, BoneSide::Center, &["ribcage"]));
                    }
                    let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: k, mirror_z: false, reach: DEFAULT_REACH };
                    rebind_transplanted(&mut sc, 7, with_source.then_some(&ss)).unwrap();
                    sc.meshes[0].skin.take().unwrap()
                };
                let (plain, ribbed) = (run(false), run(true));
                assert_eq!(ribbed.inverse_bind_matrices.len(), 7, "x{k}");
                for (vi, (a, b)) in plain.influences_per_vertex.iter().zip(&ribbed.influences_per_vertex).enumerate() {
                    assert!(b.iter().all(|x| x.bone_index < 4), "x{k} src={with_source}: vertex {vi} weighted to a ribcage bone: {b:?}");
                    assert_eq!(a, b, "x{k} src={with_source}: vertex {vi} changed");
                }
            }
        }
        let mut b = bone(0, -1, "rib_12_r", [0.0; 3], 1.0, BoneSide::Right, &[]);
        assert!(bw_rig_engine::ribcage::is_ribcage_bone(&b));
        for n in ["rib_1_l", "rib_01_x", "rib_01_l_end", "ribbon_01_l", "upper_rib"] {
            b.name = n.into();
            assert!(!bw_rig_engine::ribcage::is_ribcage_bone(&b), "{n}");
        }
    }

    #[test]
    fn a_helper_gives_way_where_the_vertex_belongs_to_the_other_side() {
        // The same tube, but the target's automatic weights lie on a right
        // arm: the left helper must not reach it.
        let src = source();
        let mut sc = target(1.0);
        for b in &mut sc.skeletons[0].bones {
            if b.name == "upper_l" || b.name == "hand_l" {
                b.side = BoneSide::Right;
            }
        }
        let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: 1.0, mirror_z: false, reach: DEFAULT_REACH };
        let rep = rebind_transplanted(&mut sc, 7, Some(&ss)).unwrap();
        assert!(rep.side_reverted > 0);
        assert!(helper_at(&sc, 1.0, 1.0) < 0.05, "left helper on a right arm: {}", helper_at(&sc, 1.0, 1.0));
    }

    /// A thin tube (the [`arm`] skeleton, length 2·k) ringed every 2 mm·k
    /// except one coarse 10 cm·k band across the root/upper joint (y 0.55 to
    /// 0.65): a fine body with one coarse patch where the bones hand over.
    fn patchy(k: f64, radius: f64) -> (IrSkeleton, IrMesh) {
        let (sk, mut m) = arm(k, radius);
        let ys: Vec<f64> = (0..=1000).map(|i| i as f64 * 0.002).filter(|y| !(*y > 0.5501 && *y < 0.6499)).collect();
        let segs = 12usize;
        m.positions.clear();
        for y in &ys {
            for j in 0..segs {
                let a = j as f64 / segs as f64 * std::f64::consts::TAU;
                m.positions.push([(radius * a.cos() * k) as f32, (y * k) as f32, (radius * a.sin() * k) as f32]);
            }
        }
        m.indices.clear();
        for r in 0..ys.len() - 1 {
            for j in 0..segs {
                let (a, b, c, d) = (r * segs + j, r * segs + (j + 1) % segs, (r + 1) * segs + j, (r + 1) * segs + (j + 1) % segs);
                m.indices.extend([a, c, b, b, c, d].map(|x| x as u32));
            }
        }
        (sk, m)
    }

    /// Mean weight of `bone` on the ring at height `y` (unit-size units).
    fn bone_at(sc: &IrScene, bone: u32, y: f64, k: f64) -> f32 {
        let m = &sc.meshes[0];
        let skin = m.skin.as_ref().unwrap();
        let ring: Vec<f32> = m.positions.iter().zip(&skin.influences_per_vertex).filter(|(p, _)| ((p[1] as f64) / k - y).abs() < 1e-5).map(|(_, w)| w.iter().filter(|x| x.bone_index == bone).map(|x| x.weight).sum()).collect();
        assert!(!ring.is_empty(), "no ring at y={y}");
        ring.iter().sum::<f32>() / ring.len() as f32
    }

    #[test]
    fn core_bones_hand_over_across_a_coarse_patch_gradually_at_any_size() {
        // Heat weights hand root over to upper_l within a few edges; where
        // that is the one 10 cm edge of a coarse patch, the edge tears when
        // the joint bends (run 18: her upper back, x4.6). The core split is
        // smoothed like the helpers, so the step across the patch stays
        // small. Same weights at x1 and x10.
        let (ssk, mut sm) = patchy(1.0, 0.0035);
        let w = sm.positions.iter().map(|p| {
            let y = p[1] as f64;
            let b = if y < 0.6 { 0 } else if y >= 1.4 { 3 } else { 1 };
            if (0.85..=1.15).contains(&y) { vec![Influence { bone_index: 1, weight: 0.6 }, Influence { bone_index: 2, weight: 0.4 }] } else { vec![Influence { bone_index: b, weight: 1.0 }] }
        }).collect();
        let heads = [[0.0, 0.0, 0.0], [0.0, 0.6, 0.0], [0.05, 1.0, 0.0], [0.0, 1.4, 0.0]];
        sm.skin = Some(IrSkinBinding { skeleton: ssk.id, influences_per_vertex: w, inverse_bind_matrices: heads.iter().map(|h: &[f64; 3]| Trs { t: [-h[0], -h[1], -h[2]], r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }.to_mat4()).collect() });
        let mut src = IrScene::default();
        src.skeletons.push(ssk);
        src.meshes.push(sm);
        let mut steps = Vec::new();
        for k in [1.0, 10.0] {
            let (sk, m) = patchy(k, 0.004);
            let mut sc = IrScene::default();
            sc.skeletons.push(sk);
            sc.meshes.push(m);
            let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: k, mirror_z: false, reach: DEFAULT_REACH };
            let rep = rebind_transplanted(&mut sc, 7, Some(&ss)).unwrap();
            assert!(rep.smoothing_iterations > 50, "x{k}: fine mesh, many passes ({})", rep.smoothing_iterations);
            let (below, above) = (bone_at(&sc, 0, 0.55, k), bone_at(&sc, 0, 0.65, k));
            let step = (below - above).abs();
            assert!(step < 0.25, "x{k}: root weight jumps {below:.3} -> {above:.3} across the coarse edge");
            // Still a handover: root owns the base, upper_l the middle.
            assert!(bone_at(&sc, 0, 0.1, k) > 0.9 && bone_at(&sc, 1, 1.2, k) > 0.5, "x{k}: root {} at the base, upper {} mid", bone_at(&sc, 0, 0.1, k), bone_at(&sc, 1, 1.2, k));
            steps.push(step);
        }
        assert!((steps[0] - steps[1]).abs() < 2e-3, "x10 must weight like x1: {steps:?}");
    }

    #[test]
    fn sizes_and_passes_are_scale_free() {
        assert_eq!(model_size(&[]), 0.0);
        assert!((model_size(&[[0.0, 0.0, 0.0], [1.0, -2.0, 0.5]]) - 2.0).abs() < 1e-9);
        let (_, m1) = arm(1.0, 0.1);
        let (_, m9) = arm(9.0, 0.1);
        let n1 = smoothing_iterations(&m1.positions, &m1.indices, 0.2);
        assert_eq!(n1, smoothing_iterations(&m9.positions, &m9.indices, 1.8));
        assert!(n1 > 4 && n1 < 96, "{n1}");
        assert_eq!(smoothing_iterations(&m1.positions, &m1.indices, 0.0), 4);
        assert_eq!(smoothing_iterations(&m1.positions, &m1.indices, 1e3), 96);
        assert_eq!(side_of(&bone(0, -1, "Hand.L", [0.0; 3], 1.0, BoneSide::None, &[])), 1);
        assert_eq!(side_of(&bone(0, -1, "thigh_r", [0.0; 3], 1.0, BoneSide::None, &[])), -1);
        assert_eq!(side_of(&bone(0, -1, "spine", [0.0; 3], 1.0, BoneSide::None, &[])), 0);
        assert_eq!(side_of(&bone(0, -1, "spine", [0.0; 3], 1.0, BoneSide::Right, &[])), -1);
    }
}