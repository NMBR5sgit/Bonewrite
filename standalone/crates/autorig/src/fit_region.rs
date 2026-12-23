//! Template matching from a user-selected region (spec §11.1 "Template
//! matching from user-selected regions"; ADR-0031).
//!
//! # Algorithm
//!
//! 1. The region (an island of the mesh, or a vertex selection) gives a
//!    principal frame (area-weighted over its triangles, or over its
//!    vertices when it has none). Its main axis runs between the two
//!    extremes of the region along that axis; the *base* is the extreme
//!    nearer to the anchor: the parent bone's tail when attaching, else the
//!    centroid of the rest of the mesh (or the lower end, along `up`, when
//!    the region is the whole mesh).
//! 2. *Refinement* (optional, default on): the curve skeleton of the
//!    region, rooted at the base, replaces the axis by the chord from its
//!    root to its farthest node, which follows a curved region better.
//! 3. The template is generated once at its reference size in its own
//!    frame; its deforming joints give its main axis (principal axis,
//!    oriented away from its first joint) and its length along it. The
//!    `size` parameter is set to `reference size × region length /
//!    template length` (unless given), and the template generated again.
//! 4. The generated bones are moved rigidly (minimal rotation of the
//!    template axis onto the region axis, first joint onto the base) with
//!    the same placement step as the humanoid fit, and the whole result is
//!    one `Cmd::Batch`: a new skeleton, or bones under the chosen bone.
//!
//! # Confidence
//!
//! `0.5·inside + 0.3·shape + 0.2·agreement`. `inside` is the share of the
//! inner joints inside the region's volume; `shape = 1 − clamp(|ln(e_r /
//! e_t)| / ln 4)` compares the elongation `e = sqrt(λ₁/λ₂)` of region and
//! template; `agreement` is `|cos|` between the principal and the refined
//! axis (0.5 without refinement).

use bw_core::Cmd;
use bw_ir::{IrScene, MeshId, SkeletonId};
use bw_math::{Mat4, Vec3, add, cross, dot, length, normalize, quat_from_axis_angle, quat_rotate, scale, sub};
use bw_templates::{AttachOptions, ParamValue, ParamValues, SIZE_RANGE, Target, Template, attach_group, generate};
use serde::{Deserialize, Serialize};

use crate::analysis::{Frame, point_frame, surface_frame};
use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewBone, PreviewRegion, Proposal, ProposalKind};
use crate::skeleton::{Geo, SkeletonSettings, Volume, extract, frame_matrix, light, place_rigidly};

/// What to fit to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    /// A connected island of the mesh (`Topology` island index).
    Island(u32),
    /// Original vertex indices.
    Vertices(Vec<u32>),
}

/// Where the fitted bones go.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionTarget {
    NewSkeleton { name: String },
    /// Under bone `bone` of skeleton `skeleton` (skeleton space = world).
    Attach { skeleton: SkeletonId, bone: u32 },
}

#[derive(Debug, Clone)]
pub struct RegionFitSettings {
    /// Template parameters; `size` is computed unless given.
    pub params: ParamValues,
    pub target: RegionTarget,
    /// Use the region's curve skeleton for the axis.
    pub refine: bool,
    pub up: Vec3,
}

impl Default for RegionFitSettings {
    fn default() -> Self {
        Self { params: ParamValues::new(), target: RegionTarget::NewSkeleton { name: "Fitted template".to_string() }, refine: true, up: [0.0, 1.0, 0.0] }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegionFitOutput {
    /// Sorted original vertices of the region.
    pub vertices: Vec<u32>,
    pub base: Vec3,
    pub tip: Vec3,
    pub refined: bool,
    /// The `size` the template was generated with.
    pub size: f64,
    pub proposal: Proposal,
}

fn region_vertices(geo: &Geo, region: &Region) -> Result<Vec<u32>, AutoError> {
    let n = geo.positions.len() as u32;
    let mut v = match region {
        Region::Island(i) => {
            let topo = geo.topology();
            if *i as usize >= topo.island_count {
                return Err(AutoError::Unsuitable(format!("the mesh has {} islands; island {i} does not exist", topo.island_count)));
            }
            topo.weld.iter().enumerate().filter(|(_, w)| topo.island[**w as usize] == *i).map(|(v, _)| v as u32).collect()
        }
        Region::Vertices(v) => {
            if let Some(bad) = v.iter().find(|&&x| x >= n) {
                return Err(AutoError::Unsuitable(format!("vertex {bad} is not in the mesh ({n} vertices)")));
            }
            v.clone()
        }
    };
    v.sort_unstable();
    v.dedup();
    if v.len() < 4 {
        return Err(AutoError::Unsuitable(format!("the region has {} vertices; select at least 4", v.len())));
    }
    Ok(v)
}

fn elongation(f: &Frame) -> f64 {
    (f.eigenvalues[0] / f.eigenvalues[1].max(1e-12 * f.eigenvalues[0].max(1e-300))).sqrt()
}

/// Rotation taking unit `a` onto unit `b` (the smallest one).
fn rotation_between(a: Vec3, b: Vec3) -> (Vec3, f64) {
    let c = dot(a, b).clamp(-1.0, 1.0);
    match normalize(cross(a, b)) {
        Some(axis) if c > -1.0 + 1e-12 => (axis, c.acos()),
        _ if c > 0.0 => ([0.0, 1.0, 0.0], 0.0),
        _ => {
            let seed = if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
            (normalize(cross(a, seed)).unwrap_or([0.0, 0.0, 1.0]), std::f64::consts::PI)
        }
    }
}

/// Deforming joints the generated command creates, world space, first joint first.
struct Trial {
    cmd: Cmd,
    skeleton: SkeletonId,
    joints: Vec<Vec3>,
    bones: Vec<(Vec3, Vec3)>,
    notes: Vec<String>,
}

fn trial(scene: &IrScene, template: &Template, params: &ParamValues, target: &RegionTarget) -> Result<Trial, AutoError> {
    let mut canon = light(scene);
    canon.rig.symmetry.normal = [1.0, 0.0, 0.0];
    canon.rig.symmetry.offset = 0.0;
    let terr = |e: bw_templates::TemplateError| AutoError::Unsuitable(format!("template '{}' could not be generated: {e}", template.id));
    let generated = match target {
        RegionTarget::NewSkeleton { name } => generate(&canon, template, params, &Default::default(), Target::NewSkeleton { name: name.clone() }).map_err(terr)?,
        RegionTarget::Attach { skeleton, bone } => {
            let ids: Vec<&str> = template.modules.iter().map(|m| m.id.as_str()).collect();
            attach_group(&canon, *skeleton, *bone, template, &ids, params, &AttachOptions::default()).map_err(terr)?
        }
    };
    let mut work = canon.clone();
    generated.cmd.clone().apply(&mut work).map_err(|e| AutoError::Unsuitable(format!("template '{}' does not apply: {}", template.id, e.message)))?;
    let sk = work.skeleton(generated.skeleton).ok_or_else(|| AutoError::Unsuitable("internal: generated skeleton missing".to_string()))?;
    let w = sk.world_rest_matrices();
    let mut joints = Vec::new();
    let mut bones = Vec::new();
    for id in &generated.created {
        if let Some(i) = sk.index_of(*id)
            && sk.bones[i].deform
        {
            let (h, t) = (bw_core::rig_tools::head_of(&w[i]), bw_core::rig_tools::tail_of(&w[i], sk.bones[i].length));
            joints.push(h);
            joints.push(t);
            bones.push((h, t));
        }
    }
    if joints.len() < 2 {
        return Err(AutoError::Unsuitable(format!("template '{}' creates no deforming bones here", template.id)));
    }
    Ok(Trial { cmd: generated.cmd, skeleton: generated.skeleton, joints, bones, notes: generated.notes })
}

/// Main axis of the template joints, oriented away from the first joint,
/// and the length along it.
fn template_axis(joints: &[Vec3]) -> Result<(Vec3, f64, Frame), AutoError> {
    let f = point_frame(joints).ok_or_else(|| AutoError::Unsuitable("the template has no joints".to_string()))?;
    let base = joints[0];
    let mut a = f.axes[0];
    let mean: f64 = joints.iter().map(|p| dot(sub(*p, base), a)).sum::<f64>() / joints.len() as f64;
    if mean < 0.0 {
        a = scale(a, -1.0);
    }
    let len = joints.iter().map(|p| dot(sub(*p, base), a)).fold(0.0, f64::max);
    if len <= 1e-9 {
        return Err(AutoError::Unsuitable("the template has no extent along its main axis".to_string()));
    }
    Ok((a, len, f))
}

/// Fit `template` to `region` of `mesh` and propose it (one undo step).
/// Formulas: module docs.
pub fn propose_region_fit(scene: &IrScene, mesh: MeshId, region: &Region, template: &Template, settings: &RegionFitSettings, limits: &Limits) -> Result<RegionFitOutput, AutoError> {
    let geo = Geo::from_scene(scene, mesh)?;
    limits.vertices(geo.positions.len())?;
    let verts = region_vertices(&geo, region)?;
    limits.check()?;
    let mut keep = vec![false; geo.positions.len()];
    for &v in &verts {
        keep[v as usize] = true;
    }
    let sub_geo = geo.restricted(&keep);
    let tris: Vec<[u32; 3]> = sub_geo.indices.as_chunks::<3>().0.to_vec();
    let pts: Vec<Vec3> = verts.iter().map(|&v| geo.positions[v as usize]).collect();
    let frame = surface_frame(&geo.positions, &tris).or_else(|| point_frame(&pts)).ok_or_else(|| AutoError::Unsuitable("the region has no extent".to_string()))?;
    let axis = frame.axes[0];
    let (lo, hi) = pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| {
        let s = dot(sub(*p, frame.centroid), axis);
        (a.min(s), b.max(s))
    });
    let ends = [add(frame.centroid, scale(axis, lo)), add(frame.centroid, scale(axis, hi))];
    let mut evidence = Vec::new();
    let mut warnings = Vec::new();
    // Anchor and base.
    let up = normalize(settings.up).unwrap_or([0.0, 1.0, 0.0]);
    let anchor = match &settings.target {
        RegionTarget::Attach { skeleton, bone } => {
            let sk = scene.skeleton(*skeleton).ok_or_else(|| AutoError::Unsuitable(format!("skeleton {skeleton} does not exist")))?;
            let i = sk.index_of(*bone).ok_or_else(|| AutoError::Unsuitable(format!("bone {bone} does not exist in skeleton {skeleton}")))?;
            let w = sk.world_rest_matrices();
            evidence.push(format!("base: the region end nearer to the tail of '{}'", sk.bones[i].name));
            Some(bw_core::rig_tools::tail_of(&w[i], sk.bones[i].length))
        }
        RegionTarget::NewSkeleton { .. } => {
            let rest: Vec<Vec3> = geo.positions.iter().enumerate().filter(|(v, _)| !keep[*v]).map(|(_, p)| *p).collect();
            let c = point_frame(&rest).map(|f| f.centroid);
            if c.is_some() {
                evidence.push("base: the region end nearer to the rest of the mesh".to_string());
            } else {
                evidence.push("base: the lower end of the region (it is the whole mesh)".to_string());
            }
            c
        }
    };
    let base_i = match anchor {
        Some(a) => usize::from(length(sub(ends[1], a)) < length(sub(ends[0], a))),
        None => usize::from(dot(ends[1], up) < dot(ends[0], up)),
    };
    let (mut base, mut tip) = (ends[base_i], ends[1 - base_i]);
    let pca_dir = normalize(sub(tip, base)).unwrap_or(axis);
    // Refinement by the curve skeleton.
    let mut refined = false;
    let mut agreement = 0.5;
    if settings.refine {
        let ss = SkeletonSettings { root_hint: Some(base), up, ..SkeletonSettings::default() };
        match extract(&sub_geo, &ss, limits) {
            Ok(sk) if !sk.roots.is_empty() && !sk.chains.is_empty() => {
                let root = sk.nodes[sk.roots[0] as usize].position;
                let far = sk.nodes.iter().enumerate().filter(|(_, n)| n.island == sk.nodes[sk.roots[0] as usize].island).max_by(|a, b| length(sub(a.1.position, root)).total_cmp(&length(sub(b.1.position, root))).then(b.0.cmp(&a.0))).map(|(_, n)| n.position);
                if let Some(far) = far
                    && let Some(d) = normalize(sub(far, root))
                {
                    // Keep the region's full extent along the refined axis.
                    let (l2, h2) = pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| {
                        let s = dot(sub(*p, root), d);
                        (a.min(s), b.max(s))
                    });
                    agreement = dot(d, pca_dir).abs();
                    base = add(root, scale(d, l2.max(-0.5 * (h2 - l2))));
                    tip = add(root, scale(d, h2));
                    refined = true;
                    evidence.push(format!("axis refined by the region's curve skeleton ({:.0}° from the principal axis)", agreement.clamp(-1.0, 1.0).acos().to_degrees()));
                }
            }
            Ok(_) => warnings.push("the curve skeleton of the region is empty; the principal axis was used".to_string()),
            Err(AutoError::Cancelled) => return Err(AutoError::Cancelled),
            Err(e) => warnings.push(format!("the curve skeleton of the region failed ({e}); the principal axis was used")),
        }
    }
    limits.check()?;
    let dir = normalize(sub(tip, base)).ok_or_else(|| AutoError::Unsuitable("the region has no length".to_string()))?;
    let region_len = length(sub(tip, base));
    // Template frame and size.
    let mut params = settings.params.clone();
    let size = match params.get("size").and_then(ParamValue::as_f64) {
        Some(s) => {
            evidence.push(format!("size {s:.3} as given"));
            s
        }
        None => {
            let mut p0 = params.clone();
            p0.set("size", ParamValue::Float(template.reference_size));
            let t0 = trial(scene, template, &p0, &settings.target)?;
            let (_, len0, _) = template_axis(&t0.joints)?;
            let s = (template.reference_size * region_len / len0).clamp(SIZE_RANGE.0, SIZE_RANGE.1);
            params.set("size", ParamValue::Float(s));
            s
        }
    };
    limits.check()?;
    let t = trial(scene, template, &params, &settings.target)?;
    let (t_axis, _, t_frame) = template_axis(&t.joints)?;
    let (rot_axis, angle) = rotation_between(t_axis, dir);
    let q = quat_from_axis_angle(rot_axis, angle);
    let r = |v: Vec3| quat_rotate(q, v);
    let t_base = t.joints[0];
    let m: Mat4 = frame_matrix(r([1.0, 0.0, 0.0]), r([0.0, 1.0, 0.0]), r([0.0, 0.0, 1.0]), sub(base, r(t_base)));
    let cmds = place_rigidly(scene, t.cmd.clone(), t.skeleton, &m)?;
    let cmd = Cmd::Batch { label: format!("autorig:fit_region:{}", template.id), cmds };
    // Metrics.
    let placed: Vec<(Vec3, Vec3)> = t.bones.iter().map(|(h, tl)| (add(base, r(sub(*h, t_base))), add(base, r(sub(*tl, t_base))))).collect();
    let mut inner: Vec<Vec3> = placed.iter().map(|b| b.0).collect();
    inner.retain(|p| length(sub(*p, base)) > 1e-9);
    inner.sort_by(|a, b| a.iter().zip(b).fold(std::cmp::Ordering::Equal, |o, (x, y)| o.then(x.total_cmp(y))));
    inner.dedup_by(|a, b| length(sub(*a, *b)) < 1e-9);
    let volume = Volume::new(&sub_geo);
    let inside = volume.inside_ratio(&inner);
    let (e_r, e_t) = (elongation(&frame), elongation(&t_frame));
    let shape = 1.0 - ((e_r / e_t.max(1e-12)).ln().abs() / 4f64.ln()).clamp(0.0, 1.0);
    let confidence = (0.5 * inside + 0.3 * shape + 0.2 * agreement).clamp(0.0, 1.0);
    if shape < 0.5 {
        warnings.push(format!("the region (elongation {e_r:.1}) and template '{}' ({e_t:.1}) have different shapes", template.id));
    }
    if inside < 0.7 {
        warnings.push(format!("{:.0}% of the joints are outside the region", 100.0 * (1.0 - inside)));
    }
    if volume.open {
        warnings.push("the region is not closed: the inside-volume measure is approximate".to_string());
    }
    evidence.extend(t.notes.iter().cloned());
    let metrics = vec![
        Metric::new("fit.region_vertices", verts.len() as f64, "", "vertices in the region"),
        Metric::new("fit.region_length", region_len, "m", "length of the region along its axis"),
        Metric::new("fit.region_elongation", e_r, "", "sqrt of the two largest variances' ratio"),
        Metric::new("fit.template_elongation", e_t, "", "same for the template's joints"),
        Metric::new("fit.size", size, "m", "template size parameter used"),
        Metric::new("fit.scale", size / template.reference_size, "", "size over the template's reference size"),
        Metric::new("fit.rotation", angle.to_degrees(), "deg", "rotation of the template's axis onto the region's"),
        Metric::new("fit.joints_inside", inside, "", "share of inner joints inside the region (ray parity)"),
        Metric::new("fit.axis_agreement", agreement, "", "|cos| between principal and refined axis (0.5: not refined)"),
        Metric::new("fit.bones", placed.len() as f64, "", "deforming bones proposed"),
    ];
    let mut preview = Preview::default();
    for (i, (h, tl)) in placed.iter().enumerate() {
        let parent = (0..i).rev().find(|&j| length(sub(placed[j].1, *h)) < 1e-6);
        preview.bones.push(PreviewBone { name: format!("{}_{}", template.id, i + 1), head: *h, tail: *tl, parent });
    }
    preview.points = vec![("base".to_string(), base), ("tip".to_string(), tip)];
    preview.regions.push(PreviewRegion { label: "region".to_string(), mesh, vertices: verts.clone() });
    let proposal = Proposal {
        id: format!("template.{}", template.id),
        kind: ProposalKind::Template,
        label: format!("Fit '{}' to the region ({} bones)", template.name, placed.len()),
        confidence,
        metrics,
        evidence,
        warnings,
        preview,
        cmd,
    };
    Ok(RegionFitOutput { vertices: verts, base, tip, refined, size, proposal })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::{PlannedBone, build_new_skeleton};
    use crate::testmesh::{TriMesh, scene_of};
    use bw_ir::{BoneRole, BoneSide};

    fn snake() -> Template {
        bw_templates::builtin().find("snake").unwrap().clone()
    }

    fn no_head() -> ParamValues {
        ParamValues::new().with("head", false)
    }

    /// A body (island 0) and a tail (island 1) from (0, 0.5, 0.5) to (0, 0.6, 1.5).
    fn creature() -> IrScene {
        scene_of(vec![TriMesh::union(&[TriMesh::tube([0.0, 0.5, -0.5], [0.0, 0.5, 0.45], 0.2, 8, 12), TriMesh::tube([0.0, 0.5, 0.5], [0.0, 0.6, 1.5], 0.06, 16, 10)])])
    }

    fn created_chain(s: &IrScene, sk: SkeletonId, skip: usize) -> Vec<(Vec3, Vec3)> {
        let k = s.skeleton(sk).unwrap();
        let w = k.world_rest_matrices();
        k.bones.iter().enumerate().skip(skip).filter(|(_, b)| b.deform).map(|(i, b)| (bw_core::rig_tools::head_of(&w[i]), bw_core::rig_tools::tail_of(&w[i], b.length))).collect()
    }

    #[test]
    fn tail_island_fit_creates_a_chain_along_the_tail() {
        let scene = creature();
        let s = RegionFitSettings { params: no_head(), ..Default::default() };
        let out = propose_region_fit(&scene, 1, &Region::Island(1), &snake(), &s, &Limits::default()).unwrap();
        assert!(out.refined);
        assert!(length(sub(out.base, [0.0, 0.5, 0.5])) < 0.1, "{:?}", out.base);
        assert!(length(sub(out.tip, [0.0, 0.6, 1.5])) < 0.1, "{:?}", out.tip);
        let p = &out.proposal;
        assert_eq!(p.kind, ProposalKind::Template);
        assert!(p.metric("fit.joints_inside").unwrap() >= 0.7, "{:?}", p.metrics);
        assert!(p.confidence >= 0.6, "{} {:?}", p.confidence, p.warnings);
        let mut sc = scene.clone();
        let inverse = p.cmd.clone().apply(&mut sc).unwrap();
        assert!(bw_ir::validate(&sc).iter().all(|i| i.level != bw_ir::IssueLevel::Error));
        let id = sc.skeletons.last().unwrap().id;
        let chain = created_chain(&sc, id, 0);
        assert!(length(sub(chain[0].0, [0.0, 0.5, 0.5])) < 0.1, "{:?}", chain[0]);
        assert!(length(sub(chain.last().unwrap().1, [0.0, 0.6, 1.5])) < 0.1, "{:?}", chain.last());
        inverse.apply(&mut sc).unwrap();
        assert_eq!(sc, scene);
    }

    #[test]
    fn attach_under_a_bone_and_keep_editing() {
        let mut scene = creature();
        let plan = vec![PlannedBone { name: "body".into(), head: [0.0, 0.5, -0.4], tail: [0.0, 0.5, 0.45], parent: None, role: BoneRole::Spine, side: BoneSide::Center, tags: vec![], partner: None }];
        let (cmds, sk, ids) = build_new_skeleton(&scene, "rig", &plan).unwrap();
        Cmd::Batch { label: "setup".into(), cmds }.apply(&mut scene).unwrap();
        let s = RegionFitSettings { params: no_head(), target: RegionTarget::Attach { skeleton: sk, bone: ids[0] }, ..Default::default() };
        let out = propose_region_fit(&scene, 1, &Region::Island(1), &snake(), &s, &Limits::default()).unwrap();
        let mut sc = scene.clone();
        let inverse = out.proposal.cmd.clone().apply(&mut sc).unwrap();
        let k = sc.skeleton(sk).unwrap();
        assert!(k.bones.len() > 2);
        assert_eq!(k.bones[1].parent_index, 0, "the chain hangs from the chosen bone");
        let chain = created_chain(&sc, sk, 1);
        assert!(length(sub(chain.last().unwrap().1, [0.0, 0.6, 1.5])) < 0.1, "{:?}", chain.last());
        let b = k.bones[2].id;
        let mut edited = sc.clone();
        Cmd::RenameBone { skeleton: sk, bone_id: b, name: "tail_edit".into() }.apply(&mut edited).unwrap();
        inverse.apply(&mut sc).unwrap();
        assert_eq!(sc, scene);
    }

    #[test]
    fn vertex_regions_without_refinement_and_failures() {
        let scene = creature();
        let geo = Geo::from_scene(&scene, 1).unwrap();
        let tail: Vec<u32> = (0..geo.positions.len() as u32).filter(|&v| geo.positions[v as usize][2] > 0.6).collect();
        let s = RegionFitSettings { params: no_head(), refine: false, ..Default::default() };
        let out = propose_region_fit(&scene, 1, &Region::Vertices(tail), &snake(), &s, &Limits::default()).unwrap();
        assert!(!out.refined);
        assert_eq!(out.proposal.metric("fit.axis_agreement"), Some(0.5));
        let t = snake();
        assert!(matches!(propose_region_fit(&scene, 1, &Region::Island(7), &t, &s, &Limits::default()), Err(AutoError::Unsuitable(_))));
        assert!(matches!(propose_region_fit(&scene, 1, &Region::Vertices(vec![0, 1]), &t, &s, &Limits::default()), Err(AutoError::Unsuitable(_))));
        assert!(matches!(propose_region_fit(&scene, 1, &Region::Vertices(vec![0, 1, 2, 999_999]), &t, &s, &Limits::default()), Err(AutoError::Unsuitable(_))));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(propose_region_fit(&scene, 1, &Region::Island(1), &t, &s, &l).unwrap_err(), AutoError::Cancelled);
        let bad = RegionFitSettings { target: RegionTarget::Attach { skeleton: 42, bone: 1 }, ..s };
        assert!(matches!(propose_region_fit(&scene, 1, &Region::Island(1), &t, &bad, &Limits::default()), Err(AutoError::Unsuitable(_))));
    }

    #[test]
    fn region_fit_is_deterministic() {
        let scene = creature();
        let s = RegionFitSettings { params: no_head(), ..Default::default() };
        let a = propose_region_fit(&scene, 1, &Region::Island(1), &snake(), &s, &Limits::default()).unwrap();
        let b = propose_region_fit(&scene, 1, &Region::Island(1), &snake(), &s, &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&a.proposal).unwrap(), serde_json::to_string(&b.proposal).unwrap());
    }

    #[test]
    fn rotation_between_handles_opposite_vectors() {
        for (a, b) in [([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]), ([0.0, 0.0, 1.0], [0.0, 0.0, -1.0]), ([0.0, 1.0, 0.0], [0.0, 1.0, 0.0])] {
            let (ax, ang) = rotation_between(a, b);
            let r = quat_rotate(quat_from_axis_angle(ax, ang), a);
            assert!(length(sub(r, b)) < 1e-9, "{a:?} -> {b:?}: {r:?}");
        }
    }
}
