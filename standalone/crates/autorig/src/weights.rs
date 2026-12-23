//! Weight influence regions and weight proposals (spec §11.2 "Estimate
//! weight influence regions", §11.1; ADR-0032).
//!
//! Two deliverables over a mesh plus **any** existing skeleton (template,
//! hand-built, or another proposal applied first):
//!
//! * [`influence_regions`] — a label per vertex *without* using any current
//!   weights: each vertex is assigned to the nearest bone segment, preferring
//!   segments whose closest point is visible from the vertex (the segment
//!   vertex→closest point is not blocked by the mesh's own triangles, via
//!   [`TriBvh::segment_blocked`]); then a geodesic majority smoothing over
//!   welded adjacency so islands stay coherent. Result: one
//!   [`PreviewRegion`] per bone.
//! * [`propose_weights`] — runs [`auto_weights`] with a method choice (the
//!   crate default chain) and with rigid islands detected and set through
//!   `rigid_islands` (the inventory the UI never sets). Cleanup: normalise,
//!   limit to 4, prune < 0.01. Measured with `check_skin`,
//!   `collapse_hotspots` and coverage. The command sets the weights as one
//!   undo step.
//!
//! Graceful: no skeleton → `AutoError::Unsuitable("add or propose a skeleton
//! first")`; a non-manifold mesh falls back through the solver chain and the
//! proposal says which method was used.

use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewBone, PreviewRegion, Proposal, ProposalKind};
use crate::rigid::{classify_islands, pick_mesh};
use bw_ir::{IrScene, MeshId, SkeletonId};
use bw_math::{Vec3, length, sub};
use bw_skinning::auto::{AutoInput, AutoSettings, Method, auto_weights};
use bw_skinning::bones::bind_segments;
use bw_skinning::ops;
use bw_skinning::spatial::{TriBvh, closest_on_segment};
use bw_skinning::topology::Topology;
use bw_skinning::validate::collapse_hotspots;
use bw_skinning::check_skin;

/// Tunables of [`propose_weights`].
#[derive(Debug, Clone, PartialEq)]
pub struct WeightSettings {
    /// Mesh to weight; `None` = the first mesh with triangles.
    pub mesh: Option<MeshId>,
    /// Skeleton to weight for; `None` = the first with a deform bone.
    pub skeleton: Option<SkeletonId>,
    /// Solver; `Auto` picks from mesh quality (the crate default).
    pub method: Method,
    /// Influence limit (4 for engines).
    pub max_influences: usize,
    /// Weights below this are pruned.
    pub prune_below: f32,
    /// Detect rigid islands and bind them at 100 % (`rigid_islands`).
    pub rigid_detection: bool,
    /// Normalise, limit, prune after generation.
    pub cleanup: bool,
    /// Weld tolerance; `None` = 1e-6 of the bounding-box diagonal.
    pub weld_eps: Option<f64>,
}

impl Default for WeightSettings {
    fn default() -> Self {
        Self { mesh: None, skeleton: None, method: Method::Auto, max_influences: 4, prune_below: 0.01, rigid_detection: true, cleanup: true, weld_eps: None }
    }
}

/// The mesh and skeleton a weights analysis runs on.
struct Targets {
    mesh: MeshId,
    skeleton: SkeletonId,
}

fn targets(scene: &IrScene, s: &WeightSettings) -> Result<Targets, AutoError> {
    let mesh = pick_mesh(scene, s.mesh)?;
    let skeleton = match s.skeleton {
        Some(id) => scene.skeleton(id).filter(|k| k.bones.iter().any(|b| b.deform)).map(|k| k.id).ok_or_else(|| AutoError::Unsuitable(format!("skeleton {id} has no deform bone")))?,
        None => scene.skeletons.iter().find(|k| k.bones.iter().any(|b| b.deform)).map(|k| k.id).ok_or(AutoError::Unsuitable("add or propose a skeleton first".into()))?,
    };
    Ok(Targets { mesh, skeleton })
}

/// Nearest-bone influence regions with visibility and geodesic smoothing
/// (see the module docs). One region per bone that received vertices, in
/// bone order; vertices are original mesh indices, sorted.
pub fn influence_regions(scene: &IrScene, settings: &WeightSettings, limits: &Limits) -> Result<Vec<PreviewRegion>, AutoError> {
    let t = targets(scene, settings)?;
    limits.vertices(scene.mesh(t.mesh).map(|m| m.positions.len()).unwrap_or(0))?;
    let sk = scene.skeleton(t.skeleton).ok_or(AutoError::NoMesh)?;
    let plan = bw_skinning::plan_bind(scene, t.mesh, t.skeleton).map_err(|e| AutoError::Unsuitable(format!("cannot bind: {e}")))?;
    let topo = Topology::new(&plan.positions, &plan.indices, settings.weld_eps.unwrap_or_else(|| bw_skinning::topology::default_weld_eps(&plan.positions)));
    let bvh = TriBvh::new(plan.positions.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]).collect(), plan.indices.chunks(3).filter(|t| t.len() == 3).map(|t| [t[0], t[1], t[2]]).collect());
    let segs: Vec<_> = bind_segments(sk).into_iter().filter(|s| s.deform).collect();
    if segs.is_empty() {
        return Err(AutoError::Unsuitable("the skeleton has no deform bone segments".into()));
    }
    // Nearest visible bone per welded vertex. Labels are positions in
    // `segs` (deform segments only), not bone indices.
    let mut label = vec![0usize; topo.welded_len()];
    for (w, slot) in label.iter_mut().enumerate() {
        limits.check()?;
        let p = topo.positions[w];
        let mut ranked: Vec<(f64, usize)> = segs.iter().enumerate().map(|(k, s)| (bw_skinning::bones::seg_distance(p, s), k)).collect();
        ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let skip: Vec<u32> = topo.neighbours(w as u32).iter().copied().chain(std::iter::once(w as u32)).collect();
        let visible = ranked.iter().take(8).find(|&&(_, k)| {
            let (q, _) = closest_on_segment(p, segs[k].head, segs[k].tail);
            !bvh.segment_blocked(p, q, &skip, 1e-6)
        });
        *slot = visible.unwrap_or(&ranked[0]).1;
    }
    // Majority smoothing over welded adjacency (2 passes): a vertex takes
    // the label held by more than half of its neighbours (ties: lowest).
    for _ in 0..2 {
        let mut next = label.clone();
        for (w, slot) in next.iter_mut().enumerate() {
            let nb = topo.neighbours(w as u32);
            if nb.is_empty() {
                continue;
            }
            let mut labels: Vec<usize> = nb.iter().map(|&n| label[n as usize]).collect();
            labels.sort_unstable();
            let mut best = (0usize, 0usize);
            let mut i = 0;
            while i < labels.len() {
                let j = labels[i..].iter().position(|&l| l != labels[i]).map_or(labels.len(), |d| i + d);
                if j - i > best.1 {
                    best = (labels[i], j - i);
                }
                i = j;
            }
            if best.1 * 2 > nb.len() {
                *slot = best.0;
            }
        }
        label = next;
    }
    // Welded → original vertices, one region per bone that received any.
    let mut regions: Vec<PreviewRegion> = segs.iter().map(|s| PreviewRegion { label: sk.bones[s.index as usize].name.clone(), mesh: t.mesh, vertices: Vec::new() }).collect();
    for (v, &w) in topo.weld.iter().enumerate() {
        regions[label[w as usize]].vertices.push(v as u32);
    }
    for r in &mut regions {
        r.vertices.sort_unstable();
        r.vertices.dedup();
    }
    regions.retain(|r| !r.vertices.is_empty());
    Ok(regions)
}

/// Propose initial weights for the mesh + skeleton pair (see the module
/// docs). Confidence = coverage × (1 − hotspot share) × method factor
/// (Bbw/Heat 1.0, Rigid on an all-rigid assembly 1.0, Voxel 0.85,
/// Envelope or a Rigid fallback 0.5).
pub fn propose_weights(scene: &IrScene, settings: &WeightSettings, limits: &Limits) -> Result<Proposal, AutoError> {
    let t = targets(scene, settings)?;
    limits.check()?;
    let mesh = scene.mesh(t.mesh).ok_or(AutoError::NoMesh)?;
    let sk = scene.skeleton(t.skeleton).ok_or(AutoError::NoMesh)?;
    limits.vertices(mesh.positions.len())?;
    let plan = bw_skinning::plan_bind(scene, t.mesh, t.skeleton).map_err(|e| AutoError::Unsuitable(format!("cannot bind: {e}")))?;
    let mut asettings = AutoSettings { method: settings.method, max_influences: settings.max_influences, prune_below: settings.prune_below, weld_eps: settings.weld_eps, ..AutoSettings::default() };
    let mut rigid_count = 0usize;
    let mut island_count = 0usize;
    if settings.rigid_detection {
        let topo = Topology::new(&plan.positions, &plan.indices, settings.weld_eps.unwrap_or_else(|| bw_skinning::topology::default_weld_eps(&plan.positions)));
        let classes = classify_islands(&topo);
        asettings.rigid_islands = classes.iter().map(|c| c.rigid).collect();
        rigid_count = asettings.rigid_islands.iter().filter(|&&r| r).count();
        island_count = topo.island_count;
    }
    let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: sk, existing: plan.existing.as_deref() };
    let out = auto_weights(&input, &asettings, &mut |_, _| true).map_err(|e| AutoError::Unsuitable(format!("auto weights failed: {e}")))?;
    let mut weights = out.weights;
    if settings.cleanup {
        let nb = sk.bones.len();
        ops::normalize(&mut weights, None, &[], nb);
        ops::limit(&mut weights, settings.max_influences, None, &[], nb);
        ops::prune(&mut weights, settings.prune_below, None, &[], nb);
        ops::normalize(&mut weights, None, &[], nb);
    }
    let check = check_skin(&weights, mesh.positions.len(), sk, settings.max_influences);
    let stress = bw_skinning::validate::StressSettings::default();
    let hotspots = collapse_hotspots(sk, &plan.positions, &plan.indices, &weights, stress);
    let n = mesh.positions.len().max(1);
    let coverage = 1.0 - check.unweighted.len() as f64 / n as f64;
    let hotspot_share = hotspots.len() as f64 / n as f64;
    // Rigid binding chosen because every island is a rigid part (a
    // mechanical assembly) is the right method, not a fallback.
    let all_rigid = island_count > 0 && rigid_count == island_count;
    let method_factor = match out.method {
        Method::Bbw | Method::Heat => 1.0,
        Method::Rigid if all_rigid => 1.0,
        Method::Voxel => 0.85,
        Method::Envelope | Method::Rigid | Method::Auto => 0.5,
    };
    let conf = (coverage * (1.0 - hotspot_share) * method_factor).clamp(0.0, 1.0);

    let metrics = vec![
        Metric::new("weights.coverage", coverage, "", "vertices with at least one weight"),
        Metric::new("weights.max_influences", check.max_influences as f64, "", "largest influence count over vertices"),
        Metric::new("weights.check_errors", (check.unweighted.len() + check.negative.len() + check.non_finite.len() + check.bad_bone_index.len() + check.non_normalized.len() + if check.count_mismatch { 1 } else { 0 }) as f64, "", "hard check_skin problems"),
        Metric::new("weights.hotspot_vertices", hotspots.len() as f64, "", "vertices collapsed by a ±90° bone test pose"),
        Metric::new("weights.rigid_islands", rigid_count as f64, "", "islands bound rigidly"),
        Metric::new("weights.method_factor", method_factor, "", "confidence factor of the method used"),
    ];
    let mut evidence = Vec::new();
    for note in &out.notes {
        evidence.push(format!("{}: {}", note.code, note.message));
    }
    evidence.push(format!("method used: {}", out.method.label()));
    evidence.push(format!("coverage {:.3}, {} unweighted, {} hotspot vertices, max {} influences", coverage, check.unweighted.len(), hotspots.len(), check.max_influences));
    let mut warnings = Vec::new();
    if !check.is_valid() {
        warnings.push(format!("check_skin reports {} unweighted, {} non-normalised vertex(es); run the manual cleanup tools", check.unweighted.len(), check.non_normalized.len()));
    }
    if !hotspots.is_empty() {
        warnings.push(format!("{} vertex(es) collapse under a ±90° test pose; the weights may need smoothing", hotspots.len()));
    }
    if out.method == Method::Envelope || (out.method == Method::Rigid && !all_rigid) {
        warnings.push("the solver fell back to a rough method; inspect the weights before applying".into());
    }
    let bones: Vec<PreviewBone> = sk
        .bones
        .iter()
        .zip(sk.world_bind_matrices())
        .map(|(b, w)| PreviewBone { name: b.name.clone(), head: [w[12], w[13], w[14]], tail: bw_core::rig_tools::tail_of(&w, b.length), parent: usize::try_from(b.parent_index).ok() })
        .collect();
    let regions = influence_regions(scene, settings, limits)?;
    Ok(Proposal {
        id: "weights.auto".into(),
        kind: ProposalKind::Weights,
        label: format!("Initial weights ({} bones, {})", sk.bones.len(), out.method.label()),
        confidence: conf,
        metrics,
        evidence,
        warnings,
        preview: Preview { bones, points: Vec::new(), plane: None, regions },
        cmd: plan.finish(weights).map_err(|e| AutoError::Unsuitable(format!("cannot finish bind: {e}")))?,
    })
}

/// Distance between two points (exposed for tests and the UI).
pub fn point_distance(a: Vec3, b: Vec3) -> f64 {
    length(sub(a, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::{PlannedBone, build_new_skeleton};
    use crate::testmesh::{TriMesh, scene_of};
    use bw_core::Cmd;
    use bw_ir::{BoneRole, BoneSide};

    fn bone(name: &str, head: Vec3, tail: Vec3, parent: Option<usize>) -> PlannedBone {
        PlannedBone { name: name.into(), head, tail, parent, role: BoneRole::Limb, side: BoneSide::Center, tags: vec![], partner: None }
    }

    /// A vertical tube with a two-bone chain inside it.
    fn arm() -> IrScene {
        let mut s = scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.15, 21, 12)]);
        let plan = vec![bone("upper", [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], None), bone("lower", [0.0, 1.0, 0.0], [0.0, 2.0, 0.0], Some(0))];
        let (cmds, _, _) = build_new_skeleton(&s, "rig", &plan).unwrap();
        Cmd::Batch { label: "rig".into(), cmds }.apply(&mut s).unwrap();
        s
    }

    #[test]
    fn regions_partition_the_mesh_by_nearest_visible_bone() {
        let s = arm();
        let regions = influence_regions(&s, &WeightSettings::default(), &Limits::default()).unwrap();
        assert_eq!(regions.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["upper", "lower"]);
        let n = s.meshes[0].positions.len();
        let mut all: Vec<u32> = regions.iter().flat_map(|r| r.vertices.iter().copied()).collect();
        all.sort_unstable();
        assert_eq!(all, (0..n as u32).collect::<Vec<_>>(), "every vertex in exactly one region");
        let y = |v: u32| s.meshes[0].positions[v as usize][1];
        assert!(regions[0].vertices.iter().all(|&v| y(v) <= 1.1), "upper region stays low");
        assert!(regions[1].vertices.iter().all(|&v| y(v) >= 0.9), "lower region stays high");
    }

    #[test]
    fn weights_apply_validate_and_undo() {
        let s = arm();
        let p = propose_weights(&s, &WeightSettings::default(), &Limits::default()).unwrap();
        assert_eq!(p.kind, ProposalKind::Weights);
        assert_eq!(p.metric("weights.coverage"), Some(1.0));
        assert_eq!(p.metric("weights.check_errors"), Some(0.0));
        assert!(p.metric("weights.max_influences").unwrap() <= 4.0);
        assert!(p.confidence > 0.5, "{} {:?}", p.confidence, p.warnings);
        assert!(p.evidence.iter().any(|e| e.starts_with("method used: ")));
        assert_eq!(p.preview.bones.len(), 2);
        let mut t = s.clone();
        let inverse = p.cmd.clone().apply(&mut t).unwrap();
        let skin = t.meshes[0].skin.as_ref().unwrap();
        let sk = t.skeletons[0].clone();
        assert!(check_skin(&skin.influences_per_vertex, t.meshes[0].positions.len(), &sk, 4).is_valid());
        inverse.apply(&mut t).unwrap();
        assert_eq!(t, s);
        // Deterministic.
        let q = propose_weights(&s, &WeightSettings::default(), &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&p).unwrap(), serde_json::to_string(&q).unwrap());
    }

    #[test]
    fn mechanical_assembly_is_bound_rigidly_with_full_confidence() {
        let parts = TriMesh::union(&[
            TriMesh::cuboid([0.0, 0.0, 0.0], [0.3, 0.1, 0.3]),
            TriMesh::tube([0.0, 0.2, 0.0], [0.0, 0.8, 0.0], 0.05, 4, 8),
            TriMesh::cuboid([0.0, 1.0, 0.0], [0.1, 0.1, 0.1]),
        ]);
        let mut s = scene_of(vec![parts]);
        let plan = vec![bone("base", [0.0, -0.1, 0.0], [0.0, 0.1, 0.0], None), bone("rod", [0.0, 0.2, 0.0], [0.0, 0.8, 0.0], Some(0)), bone("tip", [0.0, 0.9, 0.0], [0.0, 1.1, 0.0], Some(1))];
        let (cmds, _, _) = build_new_skeleton(&s, "rig", &plan).unwrap();
        Cmd::Batch { label: "rig".into(), cmds }.apply(&mut s).unwrap();
        let p = propose_weights(&s, &WeightSettings::default(), &Limits::default()).unwrap();
        assert_eq!(p.metric("weights.rigid_islands"), Some(3.0));
        assert_eq!(p.metric("weights.max_influences"), Some(1.0));
        assert_eq!(p.metric("weights.method_factor"), Some(1.0), "{:?}", p.evidence);
        assert!(!p.warnings.iter().any(|w| w.contains("rough method")), "{:?}", p.warnings);
        // Without detection the same mesh is weighted smoothly instead.
        let smooth = propose_weights(&s, &WeightSettings { rigid_detection: false, ..Default::default() }, &Limits::default()).unwrap();
        assert_eq!(smooth.metric("weights.rigid_islands"), Some(0.0));
    }

    #[test]
    fn missing_skeleton_mesh_and_cancel_fail_with_reasons() {
        let bare = scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.1, 4, 8)]);
        match propose_weights(&bare, &WeightSettings::default(), &Limits::default()) {
            Err(AutoError::Unsuitable(m)) => assert!(m.contains("skeleton first"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(influence_regions(&IrScene::default(), &WeightSettings::default(), &Limits::default()).is_err());
        let s = arm();
        assert!(matches!(propose_weights(&s, &WeightSettings { skeleton: Some(999), ..Default::default() }, &Limits::default()), Err(AutoError::Unsuitable(_))));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(propose_weights(&s, &WeightSettings::default(), &l).unwrap_err(), AutoError::Cancelled);
        assert_eq!(influence_regions(&s, &WeightSettings::default(), &l).unwrap_err(), AutoError::Cancelled);
        let tiny = Limits { max_vertices: 10, ..Default::default() };
        assert!(matches!(propose_weights(&s, &WeightSettings::default(), &tiny), Err(AutoError::TooLarge(_))));
        assert_eq!(point_distance([0.0; 3], [3.0, 4.0, 0.0]), 5.0);
    }
}