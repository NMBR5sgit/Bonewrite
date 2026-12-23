//! Evaluation of proposed skeletons and weights against a reference rig
//! (spec §11.4 "Automated regression tests compare generated skeleton
//! structure and deformation quality"; ADR-0032).
//!
//! A proposal is compared to a [`crate::corpus::ReferenceRig`] by:
//!
//! * **Joint position error** — greedy nearest matching (all reference ×
//!   proposal pairs sorted by distance, ties by index; deterministic and
//!   order-independent), mean and max over matched pairs, normalised by the
//!   reference `size`.
//! * **Structure** — bone count difference, chain count, branch-degree
//!   histogram (how many joints have degree 1, 2, 3, …) and whether they
//!   match.
//! * **Joints inside volume** — matched proposal joints that lie inside the
//!   mesh (ray casting along +Y, odd intersection count).
//! * **Landmark error** — per named reference landmark, the distance to the
//!   nearest matched proposal joint, normalised.
//! * **Symmetry pairing** — for each mirrored reference joint pair, whether
//!   the matched proposal joints also mirror within 5 % of `size`.
//! * **Weights** — coverage, max influences, `check_skin` hard errors,
//!   hotspot vertices, and deformation quality: every deform bone is posed
//!   ±`test_angle` about its local X and Z axes, the mesh is skinned with
//!   the rig engine (LBS), and triangle area ratio, edge distortion and
//!   inverted triangles are measured.
//!
//! [`Scorecard`] is the serde record; [`Scorecard::text`] renders a table.

use crate::corpus::ReferenceRig;
use crate::proposal::{PreviewBone, PreviewPlane};
use bw_ir::{IrScene, MeshId, SkeletonId};
use bw_math::{Vec3, Quat, cross, dot, length, normalize, quat_from_axis_angle, quat_mul, scale, sub};
use bw_rig_engine::{Pose, ScenePose};
use serde::{Deserialize, Serialize};

/// Settings of the evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalSettings {
    /// Test rotation (radians) for the deformation quality poses.
    pub test_angle: f64,
    /// Influence limit for `check_skin`.
    pub influence_limit: usize,
}

impl Default for EvalSettings {
    fn default() -> Self {
        Self { test_angle: std::f64::consts::FRAC_PI_4, influence_limit: 4 }
    }
}

/// A joint graph: positions plus edges.
#[derive(Debug, Clone, Default, PartialEq)]
struct Graph {
    joints: Vec<Vec3>,
    edges: Vec<(usize, usize)>,
}

fn graph_from_reference(r: &ReferenceRig) -> Graph {
    Graph { joints: r.joints.iter().map(|(_, p)| *p).collect(), edges: r.bones() }
}

/// Merge positions closer than `eps` (default bone head/tail chains).
fn graph_from_segments(mut segs: Vec<(Vec3, Vec3)>, eps: f64) -> Graph {
    let mut g = Graph::default();
    let mut find = |p: Vec3| -> usize {
        if let Some(i) = g.joints.iter().position(|q| length(sub(*q, p)) <= eps) {
            return i;
        }
        g.joints.push(p);
        g.joints.len() - 1
    };
    for (a, b) in &mut segs {
        let ia = find(*a);
        let ib = find(*b);
        if ia != ib {
            g.edges.push((ia, ib));
        }
    }
    g
}

/// Greedy nearest matching: every (ref, prop) pair sorted by distance
/// (ties: ref index, then prop index), accepted while both ends are free.
fn match_joints(reference: &[Vec3], proposed: &[Vec3]) -> Vec<Option<usize>> {
    let mut pairs: Vec<(f64, usize, usize)> = Vec::with_capacity(reference.len() * proposed.len());
    for (i, r) in reference.iter().enumerate() {
        for (j, p) in proposed.iter().enumerate() {
            pairs.push((length(sub(*r, *p)), i, j));
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut out = vec![None; reference.len()];
    let mut used_r = vec![false; reference.len()];
    let mut used_p = vec![false; proposed.len()];
    for (_, i, j) in pairs {
        if !used_r[i] && !used_p[j] {
            out[i] = Some(j);
            used_r[i] = true;
            used_p[j] = true;
        }
    }
    out
}

fn degree_histogram(g: &Graph) -> Vec<usize> {
    let mut deg = vec![0usize; g.joints.len()];
    for &(a, b) in &g.edges {
        deg[a] += 1;
        deg[b] += 1;
    }
    let mut h = vec![0usize; deg.iter().copied().max().unwrap_or(0) + 1];
    for d in deg {
        h[d] += 1;
    }
    h
}

/// Number of maximal paths between joints of degree != 2 (chains). A cycle
/// of degree-2 joints counts as one chain; each open path is walked from
/// both ends and divided by two.
fn chain_count(g: &Graph) -> usize {
    let deg = |i: usize| g.edges.iter().filter(|&&(a, b)| a == i || b == i).count();
    if g.joints.is_empty() {
        return 0;
    }
    let nodes: Vec<usize> = (0..g.joints.len()).filter(|&i| deg(i) != 2).collect();
    if nodes.is_empty() {
        return 1;
    }
    let mut seen = vec![false; g.edges.len()];
    let mut walks = 0usize;
    for &start in &nodes {
        for ei in 0..g.edges.len() {
            if seen[ei] || !(g.edges[ei].0 == start || g.edges[ei].1 == start) {
                continue;
            }
            let mut cur = start;
            loop {
                let e = g.edges.iter().enumerate().find(|(k, e)| !seen[*k] && (e.0 == cur || e.1 == cur));
                let Some((k, &(a, b))) = e else { break };
                seen[k] = true;
                cur = if a == cur { b } else { a };
                if deg(cur) != 2 {
                    break;
                }
            }
            walks += 1;
        }
    }
    (walks / 2).max(1)
}

/// Ray-cast inside test: odd number of crossings of the segment from `p`
/// up (+Y) by `reach`.
fn inside_mesh(p: Vec3, positions: &[[f32; 3]], indices: &[u32], reach: f64) -> bool {
    let pos = |i: usize| -> Vec3 {
        let q = positions[i];
        [f64::from(q[0]), f64::from(q[1]), f64::from(q[2])]
    };
    let o = p;
    let d = [0.0, reach, 0.0];
    let mut hits = 0usize;
    for t in indices.chunks(3) {
        if t.len() != 3 {
            continue;
        }
        if let Some(s) = bw_skinning::spatial::segment_triangle(o, d, pos(t[0] as usize), pos(t[1] as usize), pos(t[2] as usize))
            && s > 1e-9
            && s <= 1.0
        {
            hits += 1;
        }
    }
    hits % 2 == 1
}

fn mirror_ok(pair: (Vec3, Vec3), plane: &PreviewPlane, tol: f64) -> bool {
    let n = plane.normal;
    let m = |p: Vec3| sub(p, scale(n, 2.0 * (dot(n, p) - plane.offset)));
    length(sub(m(pair.0), pair.1)) <= tol
}

/// Skeleton structure and position error against a reference rig.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkeletonScore {
    pub ref_joints: usize,
    pub matched: usize,
    /// Mean matched joint error / `size`.
    pub mean_error: f64,
    /// Max matched joint error / `size`.
    pub max_error: f64,
    /// Proposal bones minus reference bones.
    pub bone_count_diff: i64,
    pub ref_chains: usize,
    pub prop_chains: usize,
    pub ref_degree_hist: Vec<usize>,
    pub prop_degree_hist: Vec<usize>,
    pub topology_match: bool,
    /// Matched proposal joints inside the mesh volume (0.0..=1.0; 1.0 when
    /// no mesh is given).
    pub joints_inside_ratio: f64,
    /// Per reference landmark: distance to the nearest matched proposal
    /// joint / `size`.
    pub landmark_errors: Vec<(String, f64)>,
    /// Share of mirrored reference joint pairs whose proposal partners also
    /// mirror (None when the reference has no symmetry plane).
    pub symmetry_accuracy: Option<f64>,
}

impl SkeletonScore {
    /// 0..=1: matched share times (1 − mean normalised error).
    pub fn overall(&self) -> f64 {
        let matched = if self.ref_joints == 0 { 1.0 } else { self.matched as f64 / self.ref_joints as f64 };
        (matched * (1.0 - self.mean_error)).clamp(0.0, 1.0)
    }
}

/// Compare proposal bones (from a preview or a skeleton) to a reference.
pub fn score_skeleton(bones: &[PreviewBone], reference: &ReferenceRig, mesh: Option<(&[[f32; 3]], &[u32])>, size: f64) -> SkeletonScore {
    let g = graph_from_reference(reference);
    let p = graph_from_segments(bones.iter().map(|b| (b.head, b.tail)).collect(), 1e-6);
    let matched = match_joints(&g.joints, &p.joints);
    let matched_count = matched.iter().filter(|m| m.is_some()).count();
    let (mut sum, mut max) = (0.0, 0.0f64);
    for (i, m) in matched.iter().enumerate() {
        if let Some(j) = m {
            let d = length(sub(g.joints[i], p.joints[*j])) / size;
            sum += d;
            max = max.max(d);
        }
    }
    let mean_error = if matched_count == 0 { 1.0 } else { sum / matched_count as f64 };
    let inside = match mesh {
        Some((positions, indices)) => {
            let mut inside_count = 0usize;
            for m in &matched {
                if let Some(j) = m
                    && inside_mesh(p.joints[*j], positions, indices, size * 10.0)
                {
                    inside_count += 1;
                }
            }
            if matched_count == 0 { 0.0 } else { inside_count as f64 / matched_count as f64 }
        }
        None => 1.0,
    };
    let landmark_errors = reference
        .landmarks
        .iter()
        .map(|(name, lm)| {
            let d = matched
                .iter()
                .filter_map(|m| m.map(|j| length(sub(*lm, p.joints[j]))))
                .fold(f64::INFINITY, f64::min);
            (name.clone(), if d.is_finite() { d / size } else { 1.0 })
        })
        .collect();
    let symmetry_accuracy = reference.symmetry.as_ref().map(|plane| {
        let tol = 0.05 * size;
        let mut pairs = 0usize;
        let mut ok = 0usize;
        for (i, a) in g.joints.iter().enumerate() {
            for (j, b) in g.joints.iter().enumerate() {
                if i >= j || length(sub(*b, mirror_of(*a, plane))) > tol {
                    continue;
                }
                pairs += 1;
                let (pa, pb) = (matched[i].map(|k| p.joints[k]), matched[j].map(|k| p.joints[k]));
                if let (Some(pa), Some(pb)) = (pa, pb)
                    && mirror_ok((pa, pb), plane, tol)
                {
                    ok += 1;
                }
            }
        }
        if pairs == 0 { 1.0 } else { ok as f64 / pairs as f64 }
    });
    SkeletonScore {
        ref_joints: g.joints.len(),
        matched: matched_count,
        mean_error,
        max_error: max.max(if matched_count == 0 { 1.0 } else { 0.0 }),
        bone_count_diff: p.edges.len() as i64 - g.edges.len() as i64,
        ref_chains: chain_count(&g),
        prop_chains: chain_count(&p),
        ref_degree_hist: degree_histogram(&g),
        prop_degree_hist: degree_histogram(&p),
        topology_match: degree_histogram(&g) == degree_histogram(&p),
        joints_inside_ratio: inside,
        landmark_errors,
        symmetry_accuracy,
    }
}

fn mirror_of(p: Vec3, plane: &PreviewPlane) -> Vec3 {
    sub(p, scale(plane.normal, 2.0 * (dot(plane.normal, p) - plane.offset)))
}

/// Compare a skeleton in a scene to a reference.
pub fn score_scene_skeleton(scene: &IrScene, sk: SkeletonId, mesh: Option<MeshId>, reference: &ReferenceRig) -> Option<SkeletonScore> {
    let bones: Vec<PreviewBone> = {
        let s = scene.skeleton(sk)?;
        let worlds = s.world_bind_matrices();
        s.bones
            .iter()
            .zip(worlds)
            .filter(|(b, _)| b.deform)
            .map(|(b, w)| PreviewBone { name: b.name.clone(), head: [w[12], w[13], w[14]], tail: bw_core::rig_tools::tail_of(&w, b.length), parent: usize::try_from(b.parent_index).ok() })
            .collect()
    };
    let m = mesh.and_then(|id| scene.mesh(id)).map(|m| (&m.positions[..], &m.indices[..]));
    Some(score_skeleton(&bones, reference, m, reference.size))
}

/// Weight quality: coverage, influence limit, check errors, hotspots and
/// deformation quality of the mesh's current skin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightsScore {
    pub coverage: f64,
    pub max_influences: usize,
    pub check_errors: usize,
    pub hotspot_vertices: usize,
    /// Mean posed/rest triangle area over all test poses.
    pub mean_area_ratio: f64,
    /// Mean |posed/rest edge length − 1|.
    pub mean_edge_distortion: f64,
    /// Share of triangles whose normal flips under a test pose.
    pub inverted_ratio: f64,
}

/// Deformation quality of a skinned mesh (see the module docs).
pub fn score_weights(scene: &IrScene, mesh: MeshId, sk: SkeletonId, settings: &EvalSettings) -> Option<WeightsScore> {
    let m = scene.mesh(mesh)?;
    let s = scene.skeleton(sk)?;
    let skin = m.skin.as_ref().filter(|k| k.skeleton == sk)?;
    let n = m.positions.len();
    let check = bw_skinning::check_skin(&skin.influences_per_vertex, n, s, settings.influence_limit);
    let stress = bw_skinning::validate::StressSettings { angle: 2.0 * settings.test_angle, min_area_ratio: 0.2 };
    let hotspots = bw_skinning::validate::collapse_hotspots(s, &m.positions, &m.indices, &skin.influences_per_vertex, stress);
    let coverage = if n == 0 { 1.0 } else { 1.0 - check.unweighted.len() as f64 / n as f64 };

    let rest: Vec<Vec3> = m.positions.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]).collect();
    let tri_area = |p: &[Vec3], t: &[u32]| -> f64 {
        let (a, b, c) = (p[t[0] as usize], p[t[1] as usize], p[t[2] as usize]);
        0.5 * length(cross(sub(b, a), sub(c, a)))
    };
    let tri_normal = |p: &[Vec3], t: &[u32]| -> Vec3 { normalize(cross(sub(p[t[1] as usize], p[t[0] as usize]), sub(p[t[2] as usize], p[t[0] as usize]))).unwrap_or([0.0; 3]) };
    let edge_len = |p: &[Vec3], a: u32, b: u32| length(sub(p[b as usize], p[a as usize]));
    let tris: Vec<&[u32]> = m.indices.chunks(3).filter(|t| t.len() == 3).collect();
    let rest_area: Vec<f64> = tris.iter().map(|t| tri_area(&rest, t)).collect();
    let rest_norm: Vec<Vec3> = tris.iter().map(|t| tri_normal(&rest, t)).collect();
    let mut area_sum = 0.0f64;
    let mut edge_sum = 0.0f64;
    let mut inverted = 0usize;
    let mut poses = 0usize;
    // Deform through the engine (the viewport's path), one skeleton posed.
    let mesh_index = scene.meshes.iter().position(|x| x.id == mesh)?;
    let si = scene.skeletons.iter().position(|k| k.id == sk)?;
    let cache = bw_rig_engine::SkinCache::new(skin, n, s.bones.len());
    let mut out = bw_rig_engine::Deformed::default();
    for (b, _) in s.bones.iter().enumerate().filter(|(_, b)| b.deform) {
        for axis in 0..2 {
            for sign in [-1.0, 1.0] {
                let mut pose = ScenePose { skeletons: scene.skeletons.iter().map(Pose::rest).collect() };
                let q: Quat = quat_from_axis_angle(if axis == 0 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] }, sign * settings.test_angle);
                let r0 = pose.skeletons[si].locals[b].r;
                pose.skeletons[si].locals[b].r = quat_mul(q, r0);
                bw_rig_engine::deform_mesh_with(scene, mesh_index, &pose, None, Some(&cache), bw_rig_engine::SkinMethod::Linear, &mut out)?;
                let out_pos = &out.positions;
                let posed: Vec<Vec3> = out_pos.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]).collect();
                for (ti, (t, &ra)) in tris.iter().zip(&rest_area).enumerate() {
                    if ra <= 1e-300 {
                        continue;
                    }
                    let a = tri_area(&posed, t);
                    area_sum += a / ra;
                    let e = |x: u32, y: u32| {
                        let r = edge_len(&rest, x, y);
                        if r > 1e-300 { (edge_len(&posed, x, y) / r - 1.0).abs() } else { 0.0 }
                    };
                    edge_sum += (e(t[0], t[1]) + e(t[1], t[2]) + e(t[2], t[0])) / 3.0;
                    if dot(tri_normal(&posed, t), rest_norm[ti]) < 0.0 {
                        inverted += 1;
                    }
                }
                poses += 1;
            }
        }
    }
    let tri_count = rest_area.iter().filter(|a| **a > 1e-300).count().max(1);
    Some(WeightsScore {
        coverage,
        max_influences: check.max_influences,
        check_errors: check.unweighted.len() + check.negative.len() + check.non_finite.len() + check.bad_bone_index.len() + check.non_normalized.len() + if check.count_mismatch { 1 } else { 0 },
        hotspot_vertices: hotspots.len(),
        mean_area_ratio: if poses == 0 { 1.0 } else { area_sum / (poses * tri_count) as f64 },
        mean_edge_distortion: if poses == 0 { 0.0 } else { edge_sum / (poses * tri_count) as f64 },
        inverted_ratio: if poses == 0 { 0.0 } else { inverted as f64 / (poses * tri_count) as f64 },
    })
}

/// Rigid-plan quality against a mechanical reference
/// ([`ReferenceRig::mechanical`]), matched by island.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RigidScore {
    /// Reference parts.
    pub parts: usize,
    /// Reference parts with a planned part on the same island.
    pub found: usize,
    /// Share of found parts with the reference parent (root: no parent).
    pub parent_accuracy: f64,
    /// Share of found parts whose joint matches: root ↔ root, hinge ↔
    /// wheel/contact hinge, slider ↔ piston, ball ↔ ball.
    pub joint_accuracy: f64,
    /// Largest angle (degrees) between a matched hinge/slider axis and the
    /// reference axis (sign free); 0 without axes.
    pub max_axis_error_deg: f64,
    /// Mean pivot distance over the reference size.
    pub mean_pivot_error: f64,
}

/// Score a rigid plan against the reference's mechanical parts; `None`
/// when the reference has none.
pub fn score_rigid(plan: &crate::rigid::RigidPlan, reference: &ReferenceRig) -> Option<RigidScore> {
    use crate::corpus::ExpectedJoint;
    use crate::rigid::JointGuess;
    if reference.mechanical.is_empty() {
        return None;
    }
    let (mut found, mut parents, mut joints, mut pivot_sum) = (0usize, 0usize, 0usize, 0.0f64);
    let mut max_axis = 0.0f64;
    let angle = |a: Vec3, b: Vec3| -> f64 {
        match (normalize(a), normalize(b)) {
            (Some(a), Some(b)) => dot(a, b).abs().min(1.0).acos().to_degrees(),
            _ => 90.0,
        }
    };
    for m in &reference.mechanical {
        let Some(p) = plan.part(m.island) else { continue };
        found += 1;
        if p.parent == m.parent {
            parents += 1;
        }
        pivot_sum += length(sub(p.pivot, m.pivot)) / reference.size.max(1e-12);
        let axis_pair = match (m.joint, p.joint) {
            (ExpectedJoint::Root, JointGuess::Root) | (ExpectedJoint::Ball, JointGuess::Ball) => Some(None),
            (ExpectedJoint::Hinge { axis }, JointGuess::Wheel { axis: g } | JointGuess::ContactHinge { axis: g }) => Some(Some((axis, g))),
            (ExpectedJoint::Slider { axis }, JointGuess::Piston { axis: g }) => Some(Some((axis, g))),
            _ => None,
        };
        if let Some(pair) = axis_pair {
            joints += 1;
            if let Some((a, g)) = pair {
                max_axis = max_axis.max(angle(a, g));
            }
        }
    }
    let share = |k: usize| if found == 0 { 0.0 } else { k as f64 / found as f64 };
    Some(RigidScore {
        parts: reference.mechanical.len(),
        found,
        parent_accuracy: share(parents),
        joint_accuracy: share(joints),
        max_axis_error_deg: max_axis,
        mean_pivot_error: if found == 0 { 1.0 } else { pivot_sum / found as f64 },
    })
}

/// One evaluated item: skeleton and/or weights quality.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scorecard {
    pub item: String,
    pub skeleton: Option<SkeletonScore>,
    pub weights: Option<WeightsScore>,
    /// `overall()` of the skeleton score when present.
    pub overall: f64,
}

impl Scorecard {
    /// Render a fixed-width text table (deterministic).
    pub fn text(&self) -> String {
        let mut s = format!("{:<16} {:>8} {:>8} {:>8} {:>8} {:>8}\n", "item", "mean_err", "max_err", "matched", "bones", "inside");
        if let Some(k) = &self.skeleton {
            s.push_str(&format!("{:<16} {:>8.4} {:>8.4} {:>5}/{:<2} {:>8} {:>8.3}\n", self.item, k.mean_error, k.max_error, k.matched, k.ref_joints, k.bone_count_diff, k.joints_inside_ratio));
        }
        if let Some(w) = &self.weights {
            s.push_str(&format!("{:<16} coverage {:.3}  max_inf {}  errors {}  hotspots {}  area {:.3}  edge {:.3}  inverted {:.3}\n", self.item, w.coverage, w.max_influences, w.check_errors, w.hotspot_vertices, w.mean_area_ratio, w.mean_edge_distortion, w.inverted_ratio));
        }
        s.push_str(&format!("{:<16} overall {:.4}\n", self.item, self.overall));
        s
    }
}

/// Evaluate a proposal (bones + optional skinned scene) against a reference.
pub fn scorecard(item: &str, bones: &[PreviewBone], scene: Option<(&IrScene, MeshId, SkeletonId)>, reference: &ReferenceRig, settings: &EvalSettings) -> Scorecard {
    // A missing mesh only drops the inside-volume measure.
    let mesh = scene.and_then(|(s, m, _)| s.mesh(m)).map(|m| (&m.positions[..], &m.indices[..]));
    let sk = score_skeleton(bones, reference, mesh, reference.size);
    let overall = sk.overall();
    let w = scene.and_then(|(s, m, k)| score_weights(s, m, k, settings));
    Scorecard { item: item.into(), skeleton: Some(sk), weights: w, overall }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus;
    use crate::proposal::ProposalKind;

    fn jitter(bones: &mut [PreviewBone], d: f64) {
        for b in bones.iter_mut() {
            b.head = [b.head[0] + d, b.head[1], b.head[2]];
        }
    }

    #[test]
    fn reference_itself_scores_perfect() {
        let settings = corpus::CorpusSettings { resolution: 24.0 };
        for item in corpus::corpus(&settings) {
            // The negative case (blob) has a centre joint but no bones: nothing to compare.
            if item.reference.bones().is_empty() {
                assert_eq!(item.name, "blob");
                continue;
            }
            let bones = item.reference.preview_bones();
            let s = score_skeleton(&bones, &item.reference, None, item.reference.size);
            assert_eq!(s.matched, s.ref_joints, "{}", item.name);
            assert_eq!(s.mean_error, 0.0, "{}", item.name);
            assert_eq!(s.bone_count_diff, 0, "{}", item.name);
            assert!(s.topology_match, "{}", item.name);
            assert_eq!(s.overall(), 1.0, "{}", item.name);
        }
    }

    #[test]
    fn perturbation_scores_worse_deterministically() {
        let settings = corpus::CorpusSettings { resolution: 24.0 };
        let item = corpus::item("humanoid_t", &settings).unwrap();
        let base = score_skeleton(&item.reference.preview_bones(), &item.reference, None, item.reference.size);
        let mut bad = item.reference.preview_bones();
        jitter(&mut bad, 0.1);
        let s = score_skeleton(&bad, &item.reference, None, item.reference.size);
        assert!(s.mean_error > base.mean_error, "{:?} vs {:?}", s.mean_error, base.mean_error);
        // Same input, same score, twice.
        let again = score_skeleton(&bad, &item.reference, None, item.reference.size);
        assert_eq!(s, again);
        assert!(s.overall() < base.overall());
    }

    #[test]
    fn inside_mesh_finds_joint_inside_and_outside() {
        let item = corpus::item("humanoid_t", &corpus::CorpusSettings { resolution: 32.0 }).unwrap();
        let m = &item.scene.meshes[0];
        let inside = item.reference.joint("chest").unwrap();
        let outside = [0.0, 5.0, 0.0];
        assert!(inside_mesh(inside, &m.positions, &m.indices, 20.0), "chest is inside the torso");
        assert!(!inside_mesh(outside, &m.positions, &m.indices, 20.0), "5 m up is outside");
    }

    #[test]
    fn symmetry_pairs_are_detected() {
        let item = corpus::item("humanoid_a", &corpus::CorpusSettings { resolution: 24.0 }).unwrap();
        let s = score_skeleton(&item.reference.preview_bones(), &item.reference, None, item.reference.size);
        assert_eq!(s.symmetry_accuracy, Some(1.0));
    }

    #[test]
    fn expected_kind_is_recorded() {
        let item = corpus::item("robot_arm", &corpus::CorpusSettings::default()).unwrap();
        assert_eq!(item.reference.expected_kind, Some(ProposalKind::Rigid));
        let blob = corpus::item("blob", &corpus::CorpusSettings::default()).unwrap();
        assert_eq!(blob.reference.expected_kind, None);
    }
}
