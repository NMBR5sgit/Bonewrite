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

/// Distance off the author's surface (fraction of the model size) up to
/// which a vertex keeps the author's full helper share, and past which it
/// keeps none (linear between): muscle helpers move the muscle's surface,
/// not skin, fat or hair standing well off it.
pub const HELPER_FULL_WITHIN: f64 = 0.01;
pub const HELPER_NONE_PAST: f64 = 0.03;

/// The share of the author's helper weight a vertex standing `d` (fraction
/// of the model size) off the author's surface keeps.
pub fn helper_fade(d: f64) -> f32 {
    ((HELPER_NONE_PAST - d) / (HELPER_NONE_PAST - HELPER_FULL_WITHIN)).clamp(0.0, 1.0) as f32
}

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

/// Per bone: `Some(0)` in a leg (the humanoid upper leg and everything below
/// it), `Some(1)` in an arm (the upper arm down), `None` for the trunk (the
/// pelvis, spine, neck, head and the shoulder girdles).
pub fn limb_pairs(sk: &bw_ir::IrSkeleton) -> Vec<Option<u8>> {
    let root: Vec<Option<u8>> = sk
        .bones
        .iter()
        .map(|b| match bw_rig_engine::humanoid_of(b).as_deref() {
            Some("leftUpperLeg" | "rightUpperLeg") => Some(0),
            Some("leftUpperArm" | "rightUpperArm") => Some(1),
            _ => None,
        })
        .collect();
    (0..sk.bones.len())
        .map(|i| {
            let mut j = i;
            loop {
                if let Some(k) = root[j] {
                    return Some(k);
                }
                match usize::try_from(sk.bones[j].parent_index) {
                    Ok(p) if p < sk.bones.len() => j = p,
                    _ => return None,
                }
            }
        })
        .collect()
}

/// Where a limb's skin ends is the author's call: with `fade` of trust
/// ([`helper_fade`] of the vertex's distance off the author's surface), the
/// weight `core` gives a pair of limbs (both legs, both arms; `limb` from
/// [`limb_pairs`]) is cut down to the author's share there, and the excess
/// goes to the trunk bones the author weights there (else to `core`'s own
/// trunk bones). Never adds limb weight, and the split inside the trunk and
/// inside the limbs stays the automatic one. The pair, not each limb: at the
/// inner thighs the author's closest point may lie on the other leg.
///
/// Heat diffusion gave her thighs her lower belly (run 18: the thigh heads
/// sit forward of the short, deep pelvis; thigh 0.2-0.5 up to 0.6 of her
/// height against the author's none above 0.48), and the legs spreading in
/// a jumping jack rippled it. Blending every core weight toward the author
/// instead fixed the belly but swung her lower back with the author's
/// scapula weight.
pub fn trim_limbs_to_author(core: &mut Vec<bw_ir::Influence>, author: &[bw_ir::Influence], limb: &[Option<u8>], fade: f32, nb: usize) {
    use bw_ir::Influence;
    let of = |b: u32| limb.get(b as usize).copied().flatten();
    let sa: f32 = author.iter().map(|x| x.weight).sum();
    if fade <= 0.0 || sa <= 1e-6 {
        return;
    }
    let mut changed = false;
    for pair in 0..2u8 {
        let h: f32 = core.iter().filter(|x| of(x.bone_index) == Some(pair)).map(|x| x.weight).sum();
        if h <= 1e-6 {
            continue;
        }
        let a = author.iter().filter(|x| of(x.bone_index) == Some(pair)).map(|x| x.weight).sum::<f32>() / sa;
        let target = h * (1.0 - fade) + h.min(a) * fade;
        let excess = h - target;
        if excess <= 1e-6 {
            continue;
        }
        let trunk_a: f32 = author.iter().filter(|x| of(x.bone_index).is_none()).map(|x| x.weight).sum();
        let trunk_h: f32 = core.iter().filter(|x| of(x.bone_index).is_none()).map(|x| x.weight).sum();
        let gain: Vec<Influence> = if trunk_a > 1e-6 {
            author.iter().filter(|x| of(x.bone_index).is_none()).map(|x| Influence { bone_index: x.bone_index, weight: excess * x.weight / trunk_a }).collect()
        } else if trunk_h > 1e-6 {
            core.iter().filter(|x| of(x.bone_index).is_none()).map(|x| Influence { bone_index: x.bone_index, weight: excess * x.weight / trunk_h }).collect()
        } else {
            continue;
        };
        for x in core.iter_mut().filter(|x| of(x.bone_index) == Some(pair)) {
            x.weight *= target / h;
        }
        core.extend(gain);
        changed = true;
    }
    if changed {
        *core = ops::canonical(core, nb);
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
    // own): the skin over them is the spine's. They take part in the heat
    // solve - bones just under the chest and back skin, so the thorax goes
    // to the spine rather than to the shallow collarbones (run 18 without
    // them: clavicle_l ~90k of her vertices, the upper torso lifted as one
    // block with the arms) - and their weight is then handed to the spine
    // bone they ride, before any limit: as bones of their own they split the
    // chest's core weight into slivers the 4-influence limit dropped,
    // inflating the helpers (shoulder bulge p95 1.18 -> 1.46).
    let rider: Vec<bool> = sk.bones.iter().map(bw_rig_engine::ribcage::is_ribcage_bone).collect();
    let carrier: Vec<u32> = (0..nb)
        .map(|i| {
            let mut j = i;
            while rider[j] && sk.bones[j].parent_index >= 0 {
                j = sk.bones[j].parent_index as usize;
            }
            j as u32
        })
        .collect();
    let core_mask: Vec<bool> = sk.bones.iter().zip(&helper).map(|(b, &h)| b.deform && !h).collect();
    let mut rep = RebindReport { meshes: scene.meshes.len(), ..Default::default() };
    let (mut share_sum, mut share_n) = (0.0f64, 0usize);
    // Every mesh is weighted as one surface: a body exported in 64k-vertex
    // chunks weighted chunk by chunk cracks along the chunk seams (run 18:
    // a heel fragment alone in its chunk took thigh_l 1.00 while its seam
    // twin in the next chunk took the shin; the squat opened it by 0.7 m).
    // Seam duplicates weld in the solve and get identical weights.
    let (mut positions, mut indices, mut offsets) = (Vec::new(), Vec::new(), Vec::with_capacity(scene.meshes.len() + 1));
    for mi in 0..scene.meshes.len() {
        // By id: the ids need not be the indices (they were in every
        // transplant, not in a Studio scene).
        let plan = crate::plan_bind(scene, scene.meshes[mi].id, sk_id).map_err(|e| format!("mesh '{}' could not be bound: {}", scene.meshes[mi].name, e.message))?;
        let base = positions.len() as u32;
        offsets.push(positions.len());
        indices.extend(plan.indices.iter().map(|&i| i + base));
        positions.extend_from_slice(&plan.positions);
    }
    offsets.push(positions.len());
    let size = model_size(&positions);
    rep.model_size = size;
    let has_riders = rider.iter().any(|&r| r);
    // With riders the solve keeps every influence (the limit runs after the
    // hand-over, below).
    let settings = AutoSettings {
        bone_mask: surface.is_some().then(|| core_mask.clone()),
        max_influences: if has_riders { 16 } else { AutoSettings::default().max_influences },
        ..AutoSettings::default()
    };
    let mut w = auto_weights(&AutoInput { positions: &positions, indices: &indices, skeleton: &sk, existing: None }, &settings, &mut |_, _| true)
        .map_err(|e| format!("weights failed: {e}"))?
        .weights;
    if has_riders {
        for v in w.iter_mut() {
            let moved: Vec<Influence> = v.iter().map(|x| Influence { bone_index: carrier[x.bone_index as usize], weight: x.weight }).collect();
            *v = ops::canonical(&moved, nb);
        }
        let max = AutoSettings::default().max_influences.max(1);
        ops::limit_continuous(&mut w, max, None, &[], nb);
        ops::normalize(&mut w, None, &[], nb);
    }
    if let (Some((surf, reach)), Some(map)) = (&surface, &helper_map) {
        // Author's weights at the closest source point, all bones, so the
        // helper share is relative to the author's whole weight there.
        let src = TransferSource { positions: &surf.positions, indices: &surf.indices, weights: &surf.weights };
        let all: Vec<Option<u32>> = surf.bone_map.iter().map(|m| m.filter(|&j| sk.bones[j as usize].deform)).collect();
        let mut t: ops::Weights = vec![Vec::new(); positions.len()];
        let st = ops::transfer(&src, &all, &positions, &mut t, None, *reach * size, nb);
        // How far each of her vertices stands off the author's surface: the
        // author's helper weights are for muscle surfaces, and her skin,
        // fat, breasts and hair 2-6 % of her height further out took 40-58 %
        // helper weight there against the author's 13 % (run 18), so the
        // upper back and chest swung with the trapezius and the arms.
        let off: Vec<f64> = {
            let sp: Vec<bw_math::Vec3> = surf.positions.iter().map(|p| crate::topology::to_f64(*p)).collect();
            let tris: Vec<[u32; 3]> = surf.indices.as_chunks::<3>().0.to_vec();
            let bvh = crate::spatial::TriBvh::new(sp, tris);
            positions.iter().map(|p| bvh.closest(crate::topology::to_f64(*p)).map_or(f64::INFINITY, |h| h.3) / size).collect()
        };        rep.out_of_reach += st.failed.len();
        rep.transferred += positions.len() - st.failed.len();
        rep.dropped_influences += st.removed;
        // Helper part + the core remainder on a virtual bone `nb`, so the
        // smoothing (which renormalises) keeps the split.
        let sides: Vec<i8> = sk.bones.iter().map(side_of).collect();
        // Where a limb's skin ends is the author's call too (same fade as
        // the helpers): see [`trim_limbs_to_author`].
        let limb = limb_pairs(&sk);
        if limb.iter().any(Option::is_some) {
            for ((core, tv), &d) in w.iter_mut().zip(&t).zip(&off) {
                let author: Vec<Influence> = tv.iter().filter(|x| core_mask[x.bone_index as usize]).map(|x| Influence { bone_index: carrier[x.bone_index as usize], weight: x.weight }).collect();
                trim_limbs_to_author(core, &author, &limb, helper_fade(d), nb);
            }
        }
        let mut split: ops::Weights = t
            .iter()
            .zip(&w)
            .zip(&off)
            .map(|((tv, core), &d)| {
                let fade = helper_fade(d);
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
                        Influence { bone_index: x.bone_index, weight: x.weight * keep.clamp(0.0, 1.0) * fade }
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

    /// Skin standing off the author's muscle surface keeps less of the
    /// muscle helper: on it (radius 0.1 over 0.1) the author's 0.4 at the
    /// elbow, 2 % of the size off (0.14) about half, 5 % off (0.2) none.
    /// Sizes 1, 10 and 0.1 alike.
    #[test]
    fn helper_share_fades_with_the_distance_off_the_authors_surface() {
        let src = source();
        for k in [1.0, 10.0, 0.1] {
            let at = |radius: f64| {
                let (sk, m) = arm(k, radius);
                let mut sc = IrScene::default();
                sc.skeletons.push(sk);
                sc.meshes.push(m);
                let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: k, mirror_z: false, reach: 1.0 };
                let rep = rebind_transplanted(&mut sc, 7, Some(&ss)).unwrap();
                assert_eq!(rep.out_of_reach, 0, "x{k} r={radius}");
                helper_at(&sc, 1.0, k)
            };
            let (on, mid, far) = (at(0.1), at(0.14), at(0.2));
            assert!(on > 0.33 && on < 0.45, "x{k}: on the author's surface the helper keeps ~0.4, got {on}");
            assert!(mid > 0.3 * on && mid < 0.7 * on, "x{k}: 2 % off keeps about half ({mid} of {on})");
            assert!(far < 0.01, "x{k}: 5 % off keeps no helper, got {far}");
        }
        assert_eq!(helper_fade(0.0), 1.0);
        assert_eq!(helper_fade(HELPER_FULL_WITHIN), 1.0);
        assert!((helper_fade(0.02) - 0.5).abs() < 1e-6);
        assert_eq!(helper_fade(HELPER_NONE_PAST), 0.0);
        assert_eq!(helper_fade(f64::INFINITY), 0.0);
    }

    /// Ribs and a sternum (rigid riders of their spine bone) keep no skin:
    /// their heat weight goes to the bone they ride (through a rib hung on
    /// the sternum too), so a rib just under the skin pulls that skin to its
    /// spine bone. Here a rib beside the root/upper_l joint (y 0.45..0.65)
    /// gives the root more of the ring at y 0.6 than the plain rig does, at
    /// any size, with or without the author's skin.
    #[test]
    fn ribcage_bones_hand_their_skin_to_the_spine_bone_they_ride() {
        let src = source();
        for k in [1.0, 10.0, 0.1] {
            for with_source in [false, true] {
                let run = |ribs: bool| {
                    let mut sc = target(k);
                    if ribs {
                        let bones = &mut sc.skeletons[0].bones;
                        bones.push(bone(4, 0, "rib_01_l", [0.1 * k, 0.45 * k, 0.0], 0.2 * k, BoneSide::Left, &[]));
                        bones.push(bone(5, 0, "sternum", [0.0, 0.45 * k, 0.11 * k], 0.2 * k, BoneSide::Center, &[]));
                        bones.push(bone(6, 5, "rib_01_r", [-0.1 * k, 0.0, -0.11 * k], 0.2 * k, BoneSide::Right, &[]));
                        bones.push(bone(7, 0, "brace", [0.0, 0.45 * k, -0.11 * k], 0.2 * k, BoneSide::Center, &["ribcage"]));
                    }
                    let ss = SourceSkin { scene: &src, skeleton_index: 0, scale: k, mirror_z: false, reach: DEFAULT_REACH };
                    let rep = rebind_transplanted(&mut sc, 7, with_source.then_some(&ss)).unwrap();
                    assert_eq!(rep.unweighted, 0);
                    (sc.meshes[0].positions.clone(), sc.meshes[0].skin.take().unwrap())
                };
                let ((pos, plain), (_, ribbed)) = (run(false), run(true));
                assert_eq!(ribbed.inverse_bind_matrices.len(), 8, "x{k}");
                for (vi, b) in ribbed.influences_per_vertex.iter().enumerate() {
                    assert!(b.iter().all(|x| x.bone_index < 4), "x{k} src={with_source}: vertex {vi} weighted to a ribcage bone: {b:?}");
                    assert!(b.len() <= 4 && (b.iter().map(|x| x.weight).sum::<f32>() - 1.0).abs() < 1e-4, "x{k}: vertex {vi} {b:?}");
                }
                let root_at = |s: &IrSkinBinding, y: f64| {
                    let ring: Vec<f32> = pos.iter().zip(&s.influences_per_vertex).filter(|(p, _)| ((p[1] as f64) / k - y).abs() < 1e-4).map(|(_, w)| w.iter().filter(|x| x.bone_index == 0).map(|x| x.weight).sum()).collect();
                    ring.iter().sum::<f32>() / ring.len() as f32
                };
                let (a, b) = (root_at(&plain, 0.6), root_at(&ribbed, 0.6));
                assert!(b > a + 0.1, "x{k} src={with_source}: the ribs must give the root the ring beside them ({a:.3} -> {b:.3})");
                // Far from the ribs nothing changes much.
                let (a, b) = (root_at(&plain, 1.8), root_at(&ribbed, 1.8));
                assert!((a - b).abs() < 0.02, "x{k} src={with_source}: hand ring {a:.3} vs {b:.3}");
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

    /// pelvis 0, spine 1, thigh_l 2, shin_l 3, thigh_r 4, girdle_l 5,
    /// upper_arm_l 6, forearm_l 7.
    fn limbs_rig() -> IrSkeleton {
        let n = BoneSide::None;
        IrSkeleton {
            id: 1,
            name: "limbs".into(),
            bones: vec![
                bone(0, -1, "pelvis", [0.0, 1.0, 0.0], 0.1, n, &[]),
                bone(1, 0, "spine_01", [0.0, 0.1, 0.0], 0.3, n, &[]),
                bone(2, 0, "thigh_l", [0.1, -0.05, 0.0], 0.45, BoneSide::Left, &[]),
                bone(3, 2, "shin_l", [0.0, 0.45, 0.0], 0.4, BoneSide::Left, &[]),
                bone(4, 0, "thigh_r", [-0.1, -0.05, 0.0], 0.45, BoneSide::Right, &[]),
                bone(5, 1, "girdle_l", [0.03, 0.3, 0.0], 0.15, BoneSide::Left, &[]),
                bone(6, 5, "upper_arm_l", [0.15, 0.0, 0.0], 0.3, BoneSide::Left, &[]),
                bone(7, 6, "forearm_l", [0.0, 0.3, 0.0], 0.25, BoneSide::Left, &[]),
            ],
            root_count: 1,
        }
    }

    fn w_of(v: &[Influence], b: u32) -> f32 {
        v.iter().find(|x| x.bone_index == b).map_or(0.0, |x| x.weight)
    }

    #[test]
    fn limb_pairs_split_legs_arms_and_trunk() {
        let l = limb_pairs(&limbs_rig());
        assert_eq!(l, vec![None, None, Some(0), Some(0), Some(0), None, Some(1), Some(1)], "the girdle is trunk, the upper arm down is the arm");
    }

    #[test]
    fn trim_limbs_hands_the_belly_from_the_thighs_to_the_authors_trunk() {
        let l = limb_pairs(&limbs_rig());
        let inf = |b: u32, w: f32| Influence { bone_index: b, weight: w };
        let sum = |v: &[Influence]| v.iter().map(|x| x.weight).sum::<f32>();
        // Her belly: heat gave the thighs 0.7; the author gives the pelvis.
        let heat = vec![inf(1, 0.3), inf(2, 0.5), inf(4, 0.2)];
        let author = [inf(0, 0.9), inf(1, 0.1)];
        let mut c = heat.clone();
        trim_limbs_to_author(&mut c, &author, &l, 1.0, 8);
        assert!(w_of(&c, 2) == 0.0 && w_of(&c, 4) == 0.0, "full trust: no thigh left {c:?}");
        assert!((w_of(&c, 0) - 0.63).abs() < 1e-6 && (w_of(&c, 1) - 0.37).abs() < 1e-6, "the excess goes to the author's trunk split {c:?}");
        assert!((sum(&c) - 1.0).abs() < 1e-6);
        // Half trust: half the cut, the thighs keep their own ratio.
        let mut c = heat.clone();
        trim_limbs_to_author(&mut c, &author, &l, 0.5, 8);
        assert!((w_of(&c, 2) - 0.25).abs() < 1e-6 && (w_of(&c, 4) - 0.1).abs() < 1e-6, "{c:?}");
        assert!((w_of(&c, 0) - 0.315).abs() < 1e-6 && (w_of(&c, 1) - 0.335).abs() < 1e-6, "{c:?}");
        assert!((sum(&c) - 1.0).abs() < 1e-6);
        // No trust (skin standing off), or no author weight: untouched.
        for (f, a) in [(0.0, &author[..]), (1.0, &[][..])] {
            let mut c = heat.clone();
            trim_limbs_to_author(&mut c, a, &l, f, 8);
            assert_eq!(c, heat);
        }
    }

    #[test]
    fn trim_limbs_never_adds_limb_weight_and_judges_the_pair() {
        let l = limb_pairs(&limbs_rig());
        let inf = |b: u32, w: f32| Influence { bone_index: b, weight: w };
        // Inner left thigh whose closest author point is on the right leg:
        // the pair's share is the author's 1.0, so nothing moves.
        let heat = vec![inf(1, 0.1), inf(2, 0.9)];
        let mut c = heat.clone();
        trim_limbs_to_author(&mut c, &[inf(4, 1.0)], &l, 1.0, 8);
        assert_eq!(c, heat);
        // The author gives a limb more than heat does: heat stays.
        let heat = vec![inf(1, 1.0)];
        let mut c = heat.clone();
        trim_limbs_to_author(&mut c, &[inf(2, 1.0)], &l, 1.0, 8);
        assert_eq!(c, heat);
        // No author trunk weight there: the excess goes to heat's own trunk.
        let mut c = vec![inf(1, 0.5), inf(2, 0.5)];
        trim_limbs_to_author(&mut c, &[inf(6, 1.0)], &l, 1.0, 8);
        assert_eq!(c, vec![inf(1, 1.0)]);
        // The arms too: the author keeps the skin on the girdle.
        let mut c = vec![inf(5, 0.4), inf(6, 0.6)];
        trim_limbs_to_author(&mut c, &[inf(5, 1.0)], &l, 1.0, 8);
        assert_eq!(c, vec![inf(5, 1.0)]);
        // Nowhere to put it (heat has no trunk, author none): untouched.
        let heat = vec![inf(2, 1.0)];
        let mut c = heat.clone();
        trim_limbs_to_author(&mut c, &[inf(6, 1.0)], &l, 1.0, 8);
        assert_eq!(c, heat);
    }
}
