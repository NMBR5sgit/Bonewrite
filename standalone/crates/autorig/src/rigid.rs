//! Rigid mechanical proposals (spec §11.1 "mesh island detection", §11.2
//! "suggest rigid mechanical components and pivot locations"; ADR-0032).
//!
//! Pipeline, all in world space (= the space of the new skeleton):
//!
//! 1. **Islands.** Welded connected components ([`Topology`]); each is
//!    classified by [`classify_islands`] (shape from the covariance
//!    eigenvalues, area share, reasons in words).
//! 2. **Hierarchy.** The root is [`RigidSettings::root`] or the island with
//!    the largest bounding-box volume. Every other part hangs off the part
//!    it is closest to: a minimum spanning tree (Prim, from the root) over
//!    exact surface-to-surface distances (vertex → triangle BVH, both
//!    ways). Pairs whose bounding boxes are further apart than
//!    [`RigidSettings::proximity`] use the box gap instead.
//! 3. **Pivot.** The centroid of the contact region: midpoints of every
//!    vertex/closest-point pair within `distance + contact_band`.
//! 4. **Joint.** Disc child (flat, round rim) → hinge about the disc normal
//!    with the pivot on the axle; coaxial nested elongated parts → slider
//!    along the shared axis, pivot where the inner part leaves the outer
//!    one; a line-shaped contact → hinge about the line; otherwise a ball.
//! 5. **Command.** `bw_skinning::rigid_rig` builds the bones, joints and
//!    100 % weights. It takes one parent and one pivot rule for all parts,
//!    so the same batch then re-parents the bones (keeping world
//!    transforms), unbinds, moves every bone to its pivot and direction,
//!    re-aims the joint axes and rebinds with the same weights. That is
//!    reported in the warnings, as is every other choice `rigid_rig`
//!    cannot express (ball joints become `Free`).

use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewBone, PreviewRegion, Proposal, ProposalKind};
use bw_core::ops::node_world;
use bw_core::rig_tools::{bone_frame, head_of, tail_of};
use bw_core::{BoneProps, Cmd, CmdError};
use bw_ir::{BoneRole, ConstraintKind, IrScene, IrSkinBinding, MeshId};
use bw_math::{IDENTITY, Mat4, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, scale, sub};
use bw_skinning::rigid::eigen_sym3;
use bw_skinning::spatial::TriBvh;
use bw_skinning::topology::{Topology, bounds, default_weld_eps};
use bw_skinning::{JointKind, RigidOptions, RigidPivot, RigidTarget, rigid_parts, rigid_rig};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Tunables of [`propose_rigid`].
#[derive(Debug, Clone, PartialEq)]
pub struct RigidSettings {
    /// Mesh to analyse; `None` = the first mesh with triangles.
    pub mesh: Option<MeshId>,
    /// Name of the new skeleton.
    pub skeleton_name: String,
    /// Bone name prefix (`{prefix}{NN}`, island number from 1).
    pub prefix: String,
    /// Island id of the root (base) part; `None` = largest bounding box.
    pub root: Option<usize>,
    /// Contact band as a fraction of the mesh diagonal: vertices within
    /// `distance + band` of the other part form the contact region.
    pub contact_band: f64,
    /// Pairs whose bounding boxes are further apart than this fraction of
    /// the diagonal use the box gap instead of an exact distance.
    pub proximity: f64,
    /// Most islands analysed (pairwise work grows with the square).
    pub max_islands: usize,
    /// Weld tolerance; `None` = 1e-6 of the bounding-box diagonal.
    pub weld_eps: Option<f64>,
}

impl Default for RigidSettings {
    fn default() -> Self {
        Self { mesh: None, skeleton_name: "rigid".into(), prefix: "part_".into(), root: None, contact_band: 0.02, proximity: 0.25, max_islands: 512, weld_eps: None }
    }
}

/// Shape class of an island from its covariance eigenvalues
/// `e0 >= e1 >= e2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartShape {
    /// `e1/e0 >= 0.8`, `e1/e2 >= 4` and a round rim (radial spread of the
    /// outer vertices about the normal below 6 %): wheels, discs, gears.
    Disc,
    /// `e0/e1 >= 4`: rods, tubes, pistons, beams.
    Rod,
    /// `e0/e2 <= 2.25`: cubes, balls, nuts.
    Compact,
    Irregular,
    /// No usable triangle.
    Degenerate,
}

impl PartShape {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disc => "flat round disc",
            Self::Rod => "elongated",
            Self::Compact => "compact",
            Self::Irregular => "irregular",
            Self::Degenerate => "degenerate",
        }
    }
}

/// One island and whether it should be weighted rigidly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandClass {
    /// Island id ([`Topology`] order).
    pub island: usize,
    pub welded_vertices: usize,
    pub triangles: usize,
    pub area: f64,
    /// Share of the whole mesh's surface area.
    pub area_share: f64,
    pub centroid: Vec3,
    pub bbox_min: Vec3,
    pub bbox_max: Vec3,
    /// Covariance eigenvalues, descending, and their unit vectors.
    pub eigen: [f64; 3],
    pub axes: [Vec3; 3],
    /// Coefficient of variation of the rim radius about `axes[2]`.
    pub rim_variation: f64,
    pub shape: PartShape,
    /// The island's symmetry axis: the disc normal or the rod axis, else
    /// the largest-variance direction. Largest component positive.
    pub axis: Vec3,
    /// `1 - 1/max(e0/e1, e1/e2)`: 0 for a sphere or cube (no preferred
    /// axis), towards 1 for a clean rod or disc.
    pub axis_confidence: f64,
    /// Should smooth weighting treat it as one rigid piece?
    pub rigid: bool,
    pub reasons: Vec<String>,
}

impl IslandClass {
    pub fn diagonal(&self) -> f64 {
        length(sub(self.bbox_max, self.bbox_min))
    }
}

fn canonical_sign(v: Vec3) -> Vec3 {
    let k = (0..3).fold(0, |best, i| if v[i].abs() > v[best].abs() + 1e-12 { i } else { best });
    if v[k] < 0.0 { scale(v, -1.0) } else { v }
}

fn tri_area(p: &[Vec3], t: &[u32; 3]) -> f64 {
    0.5 * length(cross(sub(p[t[1] as usize], p[t[0] as usize]), sub(p[t[2] as usize], p[t[0] as usize])))
}

/// Covariance eigen-decomposition of points about their centroid.
fn pca(pts: &[Vec3]) -> (Vec3, [f64; 3], [Vec3; 3]) {
    let n = pts.len().max(1) as f64;
    let c = scale(pts.iter().fold([0.0; 3], |a, p| add(a, *p)), 1.0 / n);
    let mut m = [[0.0f64; 3]; 3];
    for p in pts {
        let d = sub(*p, c);
        for (i, row) in m.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell += d[i] * d[j] / n;
            }
        }
    }
    let (ev, vecs) = eigen_sym3(m);
    (c, ev.map(|e| e.max(0.0)), vecs)
}

/// Rim variation of `pts` about the line through `c` along `axis`: the
/// coefficient of variation of the radius over vertices at least half as
/// far out as the furthest one.
fn rim_variation(pts: &[Vec3], c: Vec3, axis: Vec3) -> f64 {
    let radial: Vec<f64> = pts
        .iter()
        .map(|p| {
            let d = sub(*p, c);
            length(sub(d, scale(axis, dot(d, axis))))
        })
        .collect();
    let max = radial.iter().copied().fold(0.0, f64::max);
    let rim: Vec<f64> = radial.into_iter().filter(|r| *r >= 0.5 * max && max > 0.0).collect();
    if rim.is_empty() {
        return 1.0;
    }
    let mean = rim.iter().sum::<f64>() / rim.len() as f64;
    let var = rim.iter().map(|r| (r - mean) * (r - mean)).sum::<f64>() / rim.len() as f64;
    if mean > 0.0 { var.sqrt() / mean } else { 1.0 }
}

/// Classify every island of `topo` (see [`PartShape`] and the module
/// docs). Rigid-weighting rule:
///
/// * one island → nothing is rigid (a connected surface deforms smoothly);
/// * three or more islands and no island holding more than 75 % of the
///   surface area → a mechanical assembly: every island is rigid;
/// * otherwise every island except the dominant (largest-area) one is
///   rigid when it has a clear shape (disc, rod, compact) or is small
///   (diagonal at most 30 % of the mesh diagonal): eyes, teeth, buttons.
pub fn classify_islands(topo: &Topology) -> Vec<IslandClass> {
    let n = topo.island_count;
    let verts = topo.island_vertices();
    let mut tris: Vec<Vec<[u32; 3]>> = vec![Vec::new(); n];
    for t in &topo.triangles {
        tris[topo.island[t[0] as usize] as usize].push(*t);
    }
    let areas: Vec<f64> = tris.iter().map(|ts| ts.iter().map(|t| tri_area(&topo.positions, t)).sum()).collect();
    let total: f64 = areas.iter().sum();
    let (lo, hi) = bounds(topo.positions.iter().copied());
    let mesh_diag = length(sub(hi, lo));
    let real = tris.iter().filter(|t| !t.is_empty()).count();
    let dominant = (0..n).filter(|&i| !tris[i].is_empty()).fold(None, |best: Option<usize>, i| match best {
        Some(b) if areas[b] >= areas[i] => Some(b),
        _ => Some(i),
    });
    let dominant_share = dominant.map_or(0.0, |d| if total > 0.0 { areas[d] / total } else { 0.0 });
    let mechanical = real >= 3 && dominant_share <= 0.75;
    (0..n)
        .map(|i| {
            let pts: Vec<Vec3> = verts[i].iter().map(|&w| topo.positions[w as usize]).collect();
            let (c, ev, vecs) = pca(&pts);
            let (blo, bhi) = bounds(pts.iter().copied());
            let diag = length(sub(bhi, blo));
            let tiny = 1e-18 * (diag * diag).max(1e-300);
            let (e0, e1, e2) = (ev[0].max(tiny), ev[1].max(tiny), ev[2].max(tiny));
            let rim = rim_variation(&pts, c, vecs[2]);
            let shape = if tris[i].is_empty() || pts.iter().any(|p| p.iter().any(|x| !x.is_finite())) {
                PartShape::Degenerate
            } else if e1 / e0 >= 0.8 && e1 / e2 >= 4.0 && rim <= 0.06 {
                PartShape::Disc
            } else if e0 / e1 >= 4.0 {
                PartShape::Rod
            } else if e0 / e2 <= 2.25 {
                PartShape::Compact
            } else {
                PartShape::Irregular
            };
            let axis = canonical_sign(match shape {
                PartShape::Disc => vecs[2],
                _ => vecs[0],
            });
            let sep = (e0 / e1).max(e1 / e2);
            let axis_confidence = if shape == PartShape::Degenerate { 0.0 } else { (1.0 - 1.0 / sep).clamp(0.0, 1.0) };
            let share = if total > 0.0 { areas[i] / total } else { 0.0 };
            let mut reasons = Vec::new();
            if real > 1 {
                reasons.push(format!("separate island ({} of {real})", i + 1));
            }
            reasons.push(match shape {
                PartShape::Disc => format!("{} (roundness {:.2}, flatness {:.1}, rim variation {:.3})", shape.label(), e1 / e0, e1 / e2, rim),
                PartShape::Rod => format!("{} (variance ratio {:.1})", shape.label(), e0 / e1),
                PartShape::Compact => format!("{} (variance ratio {:.2})", shape.label(), e0 / e2),
                PartShape::Irregular => format!("{} (variance ratios {:.2} / {:.2})", shape.label(), e0 / e1, e1 / e2),
                PartShape::Degenerate => "degenerate: no usable triangle or a non-finite position".to_string(),
            });
            let is_dominant = dominant == Some(i);
            let rigid = match shape {
                PartShape::Degenerate => false,
                _ if real <= 1 => {
                    reasons.push("single connected surface: weighted smoothly".into());
                    false
                }
                _ if mechanical => {
                    reasons.push(format!("{real} islands and no dominant body (largest {:.0} % of the area): mechanical assembly", dominant_share * 100.0));
                    true
                }
                _ if is_dominant => {
                    reasons.push(format!("dominant island ({:.0} % of the surface): weighted smoothly", share * 100.0));
                    false
                }
                PartShape::Irregular if diag > 0.3 * mesh_diag => {
                    reasons.push("large irregular island: weighted smoothly".into());
                    false
                }
                _ => {
                    reasons.push("accessory island with a clear shape or small size: rigid".into());
                    true
                }
            };
            IslandClass {
                island: i,
                welded_vertices: pts.len(),
                triangles: tris[i].len(),
                area: areas[i],
                area_share: share,
                centroid: c,
                bbox_min: blo,
                bbox_max: bhi,
                eigen: ev,
                axes: vecs,
                rim_variation: rim,
                shape,
                axis,
                axis_confidence,
                rigid,
                reasons,
            }
        })
        .collect()
}

/// The joint guessed for a part.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum JointGuess {
    Root,
    /// Disc child: hinge about its normal (wheel on an axle).
    Wheel { axis: Vec3 },
    /// Nested coaxial elongated parts: slider along the shared axis.
    Piston { axis: Vec3 },
    /// Line-shaped contact: hinge about the line.
    ContactHinge { axis: Vec3 },
    /// Patch contact: free rotation about the pivot.
    Ball,
}

impl JointGuess {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Wheel { .. } => "wheel hinge",
            Self::Piston { .. } => "piston slider",
            Self::ContactHinge { .. } => "contact hinge",
            Self::Ball => "ball",
        }
    }

    /// What `rigid_rig` is given (world axes). A ball has no equivalent:
    /// it becomes `Free` (rotation *and* translation unconstrained).
    pub fn joint_kind(&self) -> JointKind {
        match *self {
            Self::Root | Self::Ball => JointKind::Free,
            Self::Wheel { axis } | Self::ContactHinge { axis } => JointKind::Hinge { axis: Some(axis), limits: None },
            Self::Piston { axis } => JointKind::Slider { axis: Some(axis), limits: None },
        }
    }

    pub fn axis(&self) -> Option<Vec3> {
        match *self {
            Self::Wheel { axis } | Self::ContactHinge { axis } | Self::Piston { axis } => Some(axis),
            Self::Root | Self::Ball => None,
        }
    }

    fn role(&self) -> BoneRole {
        match self {
            Self::Root => BoneRole::Root,
            Self::Wheel { .. } => BoneRole::Wheel,
            Self::Piston { .. } => BoneRole::Piston,
            Self::ContactHinge { .. } => BoneRole::Hinge,
            Self::Ball => BoneRole::Free,
        }
    }
}

/// The decisions for one part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartPlan {
    pub class: IslandClass,
    /// Parent island.
    pub parent: Option<usize>,
    /// Closest surface distance to the parent (0 for the root).
    pub contact_distance: f64,
    /// Whether the distance came from bounding boxes only (far apart).
    pub distance_approximate: bool,
    /// Within the contact band of the parent.
    pub in_contact: bool,
    /// Vertex/closest-point pairs in the contact region.
    pub contact_points: usize,
    pub pivot: Vec3,
    pub joint: JointGuess,
    /// 0..=1 trust in the joint guess (see [`propose_rigid`]).
    pub joint_confidence: f64,
    /// Bone direction (unit) and length.
    pub direction: Vec3,
    pub length: f64,
    /// Original mesh vertices of the part, ascending.
    pub vertices: Vec<u32>,
}

/// The analysis behind a rigid proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RigidPlan {
    pub mesh: MeshId,
    /// Non-degenerate parts, island order.
    pub parts: Vec<PartPlan>,
    /// Degenerate islands (no bone; bound to the nearest part's bone).
    pub excluded: Vec<usize>,
    pub root: usize,
    /// [`classify_islands`] found a mechanical assembly.
    pub mechanical: bool,
    pub diagonal: f64,
    pub weld_eps: f64,
    pub evidence: Vec<String>,
    pub warnings: Vec<String>,
}

impl RigidPlan {
    pub fn part(&self, island: usize) -> Option<&PartPlan> {
        self.parts.iter().find(|p| p.class.island == island)
    }
}

fn mesh_world(scene: &IrScene, mesh: MeshId) -> Mat4 {
    scene.nodes.iter().find(|n| n.mesh == Some(mesh)).map_or(IDENTITY, |n| node_world(scene, n.id))
}

/// The mesh to analyse: `wanted`, else the first with a triangle.
pub(crate) fn pick_mesh(scene: &IrScene, wanted: Option<MeshId>) -> Result<MeshId, AutoError> {
    let has_tris = |m: &bw_ir::IrMesh| m.indices.len() >= 3 && !m.positions.is_empty();
    match wanted {
        Some(id) => scene.mesh(id).filter(|m| has_tris(m)).map(|m| m.id).ok_or(AutoError::NoMesh),
        None => scene.meshes.iter().find(|m| has_tris(m)).map(|m| m.id).ok_or(AutoError::NoMesh),
    }
}

/// Per-island triangle BVH (local vertex numbering).
struct IslandGeo {
    points: Vec<Vec3>,
    bvh: TriBvh,
    lo: Vec3,
    hi: Vec3,
}

fn box_gap(a: &IslandGeo, b: &IslandGeo) -> f64 {
    let d: Vec3 = [0, 1, 2].map(|k| (a.lo[k] - b.hi[k]).max(b.lo[k] - a.hi[k]).max(0.0));
    length(d)
}

/// Closest approach between two islands: `(distance, midpoints of pairs
/// within distance + band)`. Both directions, so sparse tessellation on
/// either side does not hide a contact.
fn contact(a: &IslandGeo, b: &IslandGeo, band: f64) -> (f64, Vec<Vec3>) {
    let mut pairs: Vec<(f64, Vec3)> = Vec::with_capacity(a.points.len() + b.points.len());
    for (from, to) in [(a, b), (b, a)] {
        for p in &from.points {
            if let Some((_, q, _, d)) = to.bvh.closest(*p) {
                pairs.push((d, scale(add(*p, q), 0.5)));
            }
        }
    }
    let dmin = pairs.iter().map(|x| x.0).fold(f64::INFINITY, f64::min);
    let mids = pairs.iter().filter(|x| x.0 <= dmin + band).map(|x| x.1).collect();
    (dmin, mids)
}

fn point_on_line(c: Vec3, axis: Vec3, p: Vec3) -> Vec3 {
    add(c, scale(axis, dot(sub(p, c), axis)))
}

fn range_along(pts: &[Vec3], axis: Vec3) -> [f64; 2] {
    pts.iter().fold([f64::INFINITY, f64::NEG_INFINITY], |r, p| [r[0].min(dot(*p, axis)), r[1].max(dot(*p, axis))])
}

fn max_radius(pts: &[Vec3], c: Vec3, axis: Vec3) -> f64 {
    pts.iter()
        .map(|p| {
            let d = sub(*p, c);
            length(sub(d, scale(axis, dot(d, axis))))
        })
        .fold(0.0, f64::max)
}

/// Analyse `scene` for rigid parts, hierarchy, pivots and joints (no
/// command). See the module docs.
pub fn analyse_rigid(scene: &IrScene, settings: &RigidSettings, limits: &Limits) -> Result<RigidPlan, AutoError> {
    limits.check()?;
    let mesh_id = pick_mesh(scene, settings.mesh)?;
    let mesh = scene.mesh(mesh_id).ok_or(AutoError::NoMesh)?;
    limits.vertices(mesh.positions.len())?;
    let world = mesh_world(scene, mesh_id);
    let mut wmesh = mesh.clone();
    for p in wmesh.positions.iter_mut() {
        let q = mat4_transform_point(&world, [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]);
        *p = [q[0] as f32, q[1] as f32, q[2] as f32];
    }
    let finite: Vec<[f32; 3]> = wmesh.positions.iter().copied().filter(|p| p.iter().all(|c| c.is_finite())).collect();
    let eps = settings.weld_eps.filter(|e| e.is_finite() && *e >= 0.0).unwrap_or_else(|| default_weld_eps(&finite));
    let topo = Topology::new(&wmesh.positions, &wmesh.indices, eps);
    if topo.triangles.is_empty() {
        return Err(AutoError::Unsuitable(format!("mesh '{}' has no usable triangle", mesh.name)));
    }
    if topo.island_count > settings.max_islands {
        return Err(AutoError::TooLarge(format!("{} islands (limit {})", topo.island_count, settings.max_islands)));
    }
    limits.check()?;
    let classes = classify_islands(&topo);
    let parts_v = rigid_parts(&wmesh, eps);
    if parts_v.len() != classes.len() {
        return Err(AutoError::Unsuitable(format!("island analysis disagrees with rigid_parts ({} vs {} islands); weld tolerance {eps}", classes.len(), parts_v.len())));
    }
    let live: Vec<usize> = classes.iter().filter(|c| c.shape != PartShape::Degenerate).map(|c| c.island).collect();
    let excluded: Vec<usize> = classes.iter().filter(|c| c.shape == PartShape::Degenerate).map(|c| c.island).collect();
    if live.len() < 2 {
        return Err(AutoError::Unsuitable(format!(
            "mesh '{}' is one connected island: not a mechanical assembly. Use a skeleton proposal, or separate the parts into islands first",
            mesh.name
        )));
    }
    let (lo, hi) = bounds(topo.positions.iter().copied().filter(|p| p.iter().all(|c| c.is_finite())));
    let diag = length(sub(hi, lo)).max(1e-12);
    let band = settings.contact_band.max(0.0) * diag;
    let min_len = (diag * 1e-3).max(1e-4);
    let mut warnings = Vec::new();
    let mut evidence = Vec::new();
    let mechanical = classes.iter().any(|c| c.rigid) && classes.iter().filter(|c| c.shape != PartShape::Degenerate).all(|c| c.rigid);
    evidence.push(format!("{} island(s), {} usable; weld tolerance {:.3e} m; mesh diagonal {:.4} m", classes.len(), live.len(), eps, diag));
    if !mechanical {
        warnings.push("the islands do not look like a mechanical assembly (one island dominates the surface); consider smooth weights with rigid accessory islands instead".into());
    }
    for &x in &excluded {
        warnings.push(format!("island {} is degenerate (no usable triangle); it gets no bone and is bound to the nearest part", x + 1));
    }

    // Geometry per island.
    let verts = topo.island_vertices();
    let mut tris: Vec<Vec<[u32; 3]>> = vec![Vec::new(); topo.island_count];
    for t in &topo.triangles {
        tris[topo.island[t[0] as usize] as usize].push(*t);
    }
    let geo: BTreeMap<usize, IslandGeo> = live
        .iter()
        .map(|&i| {
            let mut local = vec![u32::MAX; topo.welded_len()];
            let points: Vec<Vec3> = verts[i].iter().map(|&w| topo.positions[w as usize]).collect();
            for (k, &w) in verts[i].iter().enumerate() {
                local[w as usize] = k as u32;
            }
            let lt: Vec<[u32; 3]> = tris[i].iter().map(|t| t.map(|w| local[w as usize])).collect();
            let (l, h) = bounds(points.iter().copied());
            (i, IslandGeo { bvh: TriBvh::new(points.clone(), lt), points, lo: l, hi: h })
        })
        .collect();

    // Root.
    let root = match settings.root {
        Some(r) if live.contains(&r) => r,
        Some(r) => return Err(AutoError::Unsuitable(format!("root island {r} does not exist or is degenerate ({} islands)", classes.len()))),
        None => {
            let pad = diag * 1e-3;
            let vol = |i: usize| {
                let c = &classes[i];
                (0..3).map(|k| c.bbox_max[k] - c.bbox_min[k] + pad).product::<f64>()
            };
            live.iter().copied().fold(live[0], |b, i| if vol(i) > vol(b) * (1.0 + 1e-9) { i } else { b })
        }
    };
    evidence.push(format!("root: island {} ({}), largest bounding box", root + 1, classes[root].shape.label()));

    // Pairwise distances (upper triangle, island order).
    let mut dist: BTreeMap<(usize, usize), (f64, bool)> = BTreeMap::new();
    for (ai, &a) in live.iter().enumerate() {
        limits.check()?;
        for &b in &live[ai + 1..] {
            let gap = box_gap(&geo[&a], &geo[&b]);
            let d = if gap > settings.proximity.max(0.0) * diag { (gap, true) } else { (contact(&geo[&a], &geo[&b], band).0, false) };
            dist.insert((a, b), d);
        }
    }
    let pair = |a: usize, b: usize| dist[&(a.min(b), a.max(b))];

    // Prim's minimum spanning tree from the root.
    let mut parent: BTreeMap<usize, usize> = BTreeMap::new();
    let mut in_tree = vec![root];
    let mut order = vec![root];
    while in_tree.len() < live.len() {
        let mut best: Option<(f64, usize, usize)> = None;
        for &v in live.iter().filter(|v| !in_tree.contains(v)) {
            for &u in &in_tree {
                let d = pair(u, v).0;
                if best.is_none_or(|(bd, bv, bu)| d < bd || (d == bd && (v, u) < (bv, bu))) {
                    best = Some((d, v, u));
                }
            }
        }
        let (_, v, u) = best.expect("a part outside the tree exists");
        parent.insert(v, u);
        in_tree.push(v);
        order.push(v);
    }

    // Per part decisions.
    let mut plans: BTreeMap<usize, PartPlan> = BTreeMap::new();
    for &i in &order {
        limits.check()?;
        let c = classes[i].clone();
        let g = &geo[&i];
        let centre = scale(add(c.bbox_min, c.bbox_max), 0.5);
        let (joint, pivot, jconf, cdist, approx, contact_points) = match parent.get(&i) {
            None => (JointGuess::Root, centre, 1.0, 0.0, false, 0),
            Some(&p) => {
                let pc = &classes[p];
                let (d, approx) = pair(i, p);
                let (d_exact, mids) = contact(g, &geo[&p], band);
                let d = if approx { d_exact } else { d };
                let raw = if mids.is_empty() { centre } else { scale(mids.iter().fold([0.0; 3], |a, m| add(a, *m)), 1.0 / mids.len() as f64) };
                let parallel = dot(c.axis, pc.axis).abs() >= 0.98;
                let coaxial = parallel && {
                    let off = sub(c.centroid, point_on_line(pc.centroid, pc.axis, c.centroid));
                    let pr = max_radius(&geo[&p].points, pc.centroid, pc.axis);
                    let cr = max_radius(&g.points, c.centroid, c.axis);
                    length(off) <= 0.25 * pr.max(cr) && (cr < pr * 0.95 || pr < cr * 0.95)
                };
                let (cr0, pr0) = (range_along(&g.points, c.axis), range_along(&geo[&p].points, c.axis));
                let overlap = cr0[1].min(pr0[1]) - cr0[0].max(pr0[0]);
                if c.shape == PartShape::Disc {
                    (JointGuess::Wheel { axis: c.axis }, point_on_line(c.centroid, c.axis, raw), c.axis_confidence, d, approx, mids.len())
                } else if c.shape == PartShape::Rod && pc.shape == PartShape::Rod && coaxial && overlap > 0.0 {
                    // Pivot where the inner part leaves the outer one.
                    let t = if cr0[1] > pr0[1] + 1e-9 {
                        pr0[1]
                    } else if cr0[0] < pr0[0] - 1e-9 {
                        pr0[0]
                    } else {
                        dot(raw, c.axis)
                    };
                    let base = point_on_line(c.centroid, c.axis, raw);
                    let pivot = add(base, scale(c.axis, t - dot(base, c.axis)));
                    (JointGuess::Piston { axis: c.axis }, pivot, c.axis_confidence.min(pc.axis_confidence), d, approx, mids.len())
                } else {
                    let line = if mids.len() >= 3 {
                        let (_, ev, vecs) = pca(&mids);
                        let e1 = ev[1].max(1e-30);
                        (ev[0] / e1 >= 8.0).then(|| (canonical_sign(vecs[0]), 1.0 - e1 / ev[0]))
                    } else {
                        None
                    };
                    match line {
                        Some((axis, conf)) => (JointGuess::ContactHinge { axis }, raw, conf, d, approx, mids.len()),
                        None => (JointGuess::Ball, raw, 0.5, d, approx, mids.len()),
                    }
                }
            }
        };
        let in_contact = parent.contains_key(&i) && cdist <= band;
        // Bone direction: the joint axis, else towards the part's centroid,
        // else the part axis; signed towards the part's far side.
        let towards = sub(c.centroid, pivot);
        let mut dir = match joint.axis() {
            Some(a) => a,
            None if length(towards) > 1e-3 * diag => normalize(towards).unwrap_or(c.axis),
            None => c.axis,
        };
        let r = range_along(&g.points.iter().map(|q| sub(*q, pivot)).collect::<Vec<_>>(), dir);
        if -r[0] > r[1] * (1.0 + 1e-9) {
            dir = scale(dir, -1.0);
        }
        let reach = r[1].max(-r[0]);
        let length_ = if joint == JointGuess::Root { (0.5 * (r[1] - r[0])).max(min_len) } else { reach.max(min_len) };
        plans.insert(
            i,
            PartPlan {
                class: c,
                parent: parent.get(&i).copied(),
                contact_distance: cdist,
                distance_approximate: approx,
                in_contact,
                contact_points,
                pivot,
                joint,
                joint_confidence: jconf.clamp(0.0, 1.0),
                direction: dir,
                length: length_,
                vertices: parts_v[i].vertices.clone(),
            },
        );
    }
    for p in plans.values() {
        if let Some(par) = p.parent
            && !p.in_contact
        {
            warnings.push(format!(
                "island {} does not touch island {} ({:.4} m apart{}): parented by proximity, pivot at the nearest approach",
                p.class.island + 1,
                par + 1,
                p.contact_distance,
                if p.distance_approximate { ", bounding-box estimate" } else { "" }
            ));
        }
        if p.joint == JointGuess::Ball {
            warnings.push(format!("island {}: ball joint expressed as an unconstrained (Free) bone; rigid_rig has no ball joint, so translation is not locked", p.class.island + 1));
        }
        if p.class.diagonal() < 0.01 * diag {
            warnings.push(format!("island {} is tiny ({:.4} m); consider merging it into its parent part", p.class.island + 1, p.class.diagonal()));
        }
    }
    if plans.values().any(|p| matches!(p.joint, JointGuess::Wheel { .. } | JointGuess::Piston { .. } | JointGuess::ContactHinge { .. })) {
        warnings.push("hinge and slider limits are not inferred; set them on the constraints if needed".into());
    }
    Ok(RigidPlan { mesh: mesh_id, parts: plans.into_values().collect(), excluded, root, mechanical, diagonal: diag, weld_eps: eps, evidence, warnings })
}

fn cmd_err(e: CmdError) -> AutoError {
    AutoError::Unsuitable(format!("could not build the rig: {e}"))
}

/// Unit direction of `v` through the linear part of `m`.
fn through(m: &Mat4, v: Vec3) -> Option<Vec3> {
    normalize([m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]])
}

fn fmt3(v: Vec3) -> String {
    format!("({:.3}, {:.3}, {:.3})", v[0], v[1], v[2])
}

/// Propose a rigid rig for the scene's mechanical mesh.
///
/// Confidence = mean over child parts of `joint_confidence × contact`
/// (contact 1 when touching its parent, 0.5 when parented by proximity),
/// times 0.6 when [`classify_islands`] does not see a mechanical assembly.
/// Joint confidences: wheel = the disc's axis confidence; piston = the
/// lower axis confidence of the two rods; contact hinge = `1 - e1/e0` of
/// the contact points; ball = 0.5.
pub fn propose_rigid(scene: &IrScene, settings: &RigidSettings, limits: &Limits) -> Result<Proposal, AutoError> {
    let plan = analyse_rigid(scene, settings, limits)?;
    limits.check()?;
    let mesh = plan.mesh;
    let mut part_joints = BTreeMap::new();
    for p in &plan.parts {
        part_joints.insert(p.class.island, p.joint.joint_kind());
    }
    let options = RigidOptions {
        pivot: RigidPivot::BBoxCenter,
        parent: None,
        include: None,
        prefix: settings.prefix.clone(),
        joint: JointKind::Free,
        part_joints,
        weld_eps: Some(plan.weld_eps),
    };
    let target = RigidTarget::New { name: settings.skeleton_name.clone() };
    let out = rigid_rig(scene, mesh, &target, &options).map_err(cmd_err)?;
    let sk_id = out.skeleton;
    let bone_of = |island: usize| out.bone_of_part.get(island).copied().flatten();
    for p in &plan.parts {
        if bone_of(p.class.island).is_none() {
            return Err(AutoError::Unsuitable(format!("rigid_rig created no bone for island {}", p.class.island + 1)));
        }
    }
    let mut work = scene.clone();
    let mut cmds: Vec<Cmd> = Vec::new();
    let mut push = |work: &mut IrScene, c: Cmd| -> Result<(), AutoError> {
        c.clone().apply(work).map_err(cmd_err)?;
        cmds.push(c);
        Ok(())
    };
    push(&mut work, out.cmd.clone())?;
    // Hierarchy, parents first (plan order is island order; walk the tree).
    let mut placed = vec![plan.root];
    while placed.len() < plan.parts.len() {
        let next = plan.parts.iter().find(|p| !placed.contains(&p.class.island) && p.parent.is_some_and(|q| placed.contains(&q)));
        let Some(p) = next else { break };
        let (Some(b), Some(pb)) = (bone_of(p.class.island), p.parent.and_then(bone_of)) else { break };
        push(&mut work, Cmd::ReparentBone { skeleton: sk_id, bone_id: b, new_parent: Some(pb), keep_world: true })?;
        placed.push(p.class.island);
    }
    // Unbind, move every bone to its pivot and direction, rebind.
    let skin = work.mesh(mesh).and_then(|m| m.skin.clone()).ok_or_else(|| AutoError::Unsuitable("rigid_rig produced no skin".into()))?;
    push(&mut work, Cmd::SetSkin { mesh, skin: None })?;
    let mut desired: BTreeMap<u32, (Mat4, f64, &crate::rigid::PartPlan)> = BTreeMap::new();
    for p in &plan.parts {
        let b = bone_of(p.class.island).expect("checked");
        let (w, len) = bone_frame(p.pivot, add(p.pivot, scale(p.direction, p.length)), 0.0).map_err(cmd_err)?;
        desired.insert(b, (w, len, p));
    }
    let sk = work.skeleton(sk_id).cloned().ok_or_else(|| AutoError::Unsuitable("skeleton missing".into()))?;
    for bone in &sk.bones {
        let Some((w, len, p)) = desired.get(&bone.id) else { continue };
        let parent_world = usize::try_from(bone.parent_index).ok().and_then(|pi| desired.get(&sk.bones[pi].id)).map_or(IDENTITY, |d| d.0);
        let inv = mat4_inverse(&parent_world).ok_or_else(|| AutoError::Unsuitable("singular parent frame".into()))?;
        let (local, _) = Trs::from_mat4(&mat4_mul(&inv, w));
        push(&mut work, Cmd::SetBoneLocals { skeleton: sk_id, bone_id: bone.id, rest_local: local, bind_local: local })?;
        let mut props = BoneProps::of(bone);
        props.length = *len;
        props.role = p.joint.role();
        props.extensions.insert("bonewrite:rigid_joint".into(), serde_json::json!({ "joint": p.joint.label(), "pivot": p.pivot, "contact_distance": p.contact_distance }));
        push(&mut work, Cmd::SetBoneProps { skeleton: sk_id, bone_id: bone.id, props })?;
    }
    // Re-aim joint axes for the new frames (hinge: own frame; slider: parent frame).
    let sk = work.skeleton(sk_id).cloned().ok_or_else(|| AutoError::Unsuitable("skeleton missing".into()))?;
    let worlds = sk.world_rest_matrices();
    for c in work.rig.constraints.clone() {
        if c.owner.skeleton != sk_id {
            continue;
        }
        let Some((_, _, p)) = desired.get(&c.owner.bone) else { continue };
        let Some(world_axis) = p.joint.axis() else { continue };
        let Some(i) = sk.index_of(c.owner.bone) else { continue };
        let mut c2 = c.clone();
        let frame = match c2.kind {
            ConstraintKind::Hinge { .. } => worlds[i],
            ConstraintKind::Slider { .. } => usize::try_from(sk.bones[i].parent_index).map_or(IDENTITY, |pi| worlds[pi]),
            _ => continue,
        };
        let local = mat4_inverse(&frame).and_then(|m| through(&m, world_axis)).ok_or_else(|| AutoError::Unsuitable("degenerate joint frame".into()))?;
        match &mut c2.kind {
            ConstraintKind::Hinge { axis, .. } | ConstraintKind::Slider { axis, .. } => *axis = local,
            _ => {}
        }
        if c2 != c {
            push(&mut work, Cmd::SetConstraint { constraint: c2 })?;
        }
    }
    // Same weights; degenerate islands go to the nearest part's bone.
    let mut influences = skin.influences_per_vertex.clone();
    let mut rebound = 0usize;
    if !plan.excluded.is_empty() {
        let m = scene.mesh(mesh).ok_or(AutoError::NoMesh)?;
        let world = mesh_world(scene, mesh);
        for (v, slot) in influences.iter_mut().enumerate() {
            if !slot.is_empty() {
                continue;
            }
            let q = m.positions[v];
            let p = mat4_transform_point(&world, [f64::from(q[0]), f64::from(q[1]), f64::from(q[2])]);
            let nearest = plan.parts.iter().filter(|_| p.iter().all(|c| c.is_finite())).min_by(|a, b| length(sub(a.class.centroid, p)).total_cmp(&length(sub(b.class.centroid, p)))).unwrap_or(&plan.parts[0]);
            let b = bone_of(nearest.class.island).and_then(|id| sk.index_of(id)).unwrap_or(0) as u32;
            *slot = vec![bw_ir::Influence { bone_index: b, weight: 1.0 }];
            rebound += 1;
        }
    }
    let ibms: Vec<Mat4> = sk.world_bind_matrices().iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect();
    push(&mut work, Cmd::SetSkin { mesh, skin: Some(IrSkinBinding { skeleton: sk_id, influences_per_vertex: influences, inverse_bind_matrices: ibms }) })?;
    drop(push);

    // Preview.
    let worlds = sk.world_rest_matrices();
    let bones: Vec<PreviewBone> = sk
        .bones
        .iter()
        .zip(&worlds)
        .map(|(b, w)| PreviewBone { name: b.name.clone(), head: head_of(w), tail: tail_of(w, b.length), parent: usize::try_from(b.parent_index).ok() })
        .collect();
    let name_of = |island: usize| bone_of(island).and_then(|id| sk.bones.iter().find(|b| b.id == id)).map_or_else(|| format!("island {}", island + 1), |b| b.name.clone());
    let mut points = Vec::new();
    let mut regions = Vec::new();
    for p in &plan.parts {
        if p.parent.is_some() {
            points.push((format!("pivot:{}", name_of(p.class.island)), p.pivot));
        }
        regions.push(PreviewRegion { label: name_of(p.class.island), mesh, vertices: p.vertices.clone() });
    }

    // Metrics, evidence, confidence.
    let children: Vec<&PartPlan> = plan.parts.iter().filter(|p| p.parent.is_some()).collect();
    let mut metrics = vec![
        Metric::new("rigid.islands", (plan.parts.len() + plan.excluded.len()) as f64, "", "connected islands in the mesh"),
        Metric::new("rigid.parts", plan.parts.len() as f64, "", "islands used as rigid parts (one bone each)"),
        Metric::new("rigid.excluded", plan.excluded.len() as f64, "", "degenerate islands without a bone"),
    ];
    let max_d = children.iter().map(|p| p.contact_distance).fold(0.0, f64::max);
    let mean_d = if children.is_empty() { 0.0 } else { children.iter().map(|p| p.contact_distance).sum::<f64>() / children.len() as f64 };
    metrics.push(Metric::new("rigid.contact_distance.max", max_d, "m", "largest gap between a part and its parent"));
    metrics.push(Metric::new("rigid.contact_distance.mean", mean_d, "m", "mean gap between parts and their parents"));
    let mean_axis = plan.parts.iter().map(|p| p.class.axis_confidence).sum::<f64>() / plan.parts.len() as f64;
    metrics.push(Metric::new("rigid.axis_confidence.mean", mean_axis, "", "mean of 1 - 1/max(e0/e1, e1/e2) over parts"));
    let mut evidence = plan.evidence.clone();
    for p in &plan.parts {
        let n = name_of(p.class.island);
        metrics.push(Metric::new(format!("rigid.{n}.axis_confidence"), p.class.axis_confidence, "", "1 - 1/max(e0/e1, e1/e2) of the part's vertex covariance"));
        metrics.push(Metric::new(format!("rigid.{n}.eigen_ratio"), p.class.eigen[0] / p.class.eigen[1].max(1e-30), "", "e0/e1"));
        if p.parent.is_some() {
            metrics.push(Metric::new(format!("rigid.{n}.contact_distance"), p.contact_distance, "m", "closest surface distance to the parent part"));
            metrics.push(Metric::new(format!("rigid.{n}.joint_confidence"), p.joint_confidence, "", "trust in the joint guess"));
        }
        let parent = p.parent.map_or_else(|| "root".to_string(), |q| format!("parent {} ({:.4} m, {} contact points)", name_of(q), p.contact_distance, p.contact_points));
        let axis = p.joint.axis().map_or_else(String::new, |a| format!(" about/along {}", fmt3(a)));
        evidence.push(format!("{n} (island {}): {}; {parent}; {}{axis} at {}", p.class.island + 1, p.class.reasons.join(", "), p.joint.label(), fmt3(p.pivot)));
    }
    let mut warnings = plan.warnings.clone();
    warnings.push("rigid_rig takes one parent and one pivot rule for all parts: the same undo step re-parents the bones, moves them to the contact pivots, re-aims the joint axes and rebinds the same 100 % weights".into());
    if rebound > 0 {
        warnings.push(format!("{rebound} vertex(es) of degenerate islands bound 100 % to the nearest part"));
    }
    for n in &out.notes {
        if n.code != "RIGID_ISLAND_DEGENERATE" {
            evidence.push(format!("{}: {}", n.code, n.message));
        }
    }
    let conf = if children.is_empty() {
        0.0
    } else {
        children.iter().map(|p| p.joint_confidence * if p.in_contact { 1.0 } else { 0.5 }).sum::<f64>() / children.len() as f64
    } * if plan.mechanical { 1.0 } else { 0.6 };
    Ok(Proposal {
        id: "rigid.parts".into(),
        kind: ProposalKind::Rigid,
        label: format!("Rigid rig ({} parts)", plan.parts.len()),
        confidence: conf.clamp(0.0, 1.0),
        metrics,
        evidence,
        warnings,
        preview: Preview { bones, points, plane: None, regions },
        cmd: Cmd::Batch { label: "Rigid rig proposal".into(), cmds },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::{self, CorpusSettings};
    use crate::testmesh::{TriMesh, scene_of};
    use bw_skinning::topology::{Topology, default_weld_eps};

    fn topo(m: &TriMesh) -> Topology {
        Topology::new(&m.positions, &m.indices, default_weld_eps(&m.positions))
    }

    fn vehicle() -> IrScene {
        corpus::item("vehicle", &CorpusSettings::default()).unwrap().scene
    }

    #[test]
    fn islands_are_classified_by_shape_and_dominance() {
        let wheel = TriMesh::tube([0.0, 0.0, 0.0], [0.1, 0.0, 0.0], 0.4, 2, 24);
        let rod = TriMesh::tube([0.0, 1.0, 0.0], [0.0, 2.0, 0.0], 0.05, 6, 12);
        let cube = TriMesh::cuboid([3.0, 0.0, 0.0], [0.2, 0.2, 0.2]);
        let c = classify_islands(&topo(&TriMesh::union(&[wheel, rod, cube])));
        assert_eq!(c.iter().map(|c| c.shape).collect::<Vec<_>>(), [PartShape::Disc, PartShape::Rod, PartShape::Compact]);
        assert!(c.iter().all(|c| c.rigid), "three parts, none dominant: an assembly");
        assert!((c[0].axis[0] - 1.0).abs() < 1e-6, "wheel axis {:?}", c[0].axis);
        assert!((c[1].axis[1] - 1.0).abs() < 1e-6, "rod axis {:?}", c[1].axis);
        assert!(c[0].axis_confidence > 0.5 && c[2].axis_confidence < 0.2);
        // One connected surface: nothing is rigid.
        let one = classify_islands(&topo(&TriMesh::sphere([0.0; 3], 1.0, 8, 12)));
        assert_eq!(one.len(), 1);
        assert!(!one[0].rigid);
        // A body with a small accessory: only the accessory is rigid.
        let body = TriMesh::sphere([0.0; 3], 1.0, 12, 16);
        let button = TriMesh::cuboid([0.0, 1.05, 0.0], [0.05, 0.05, 0.05]);
        let two = classify_islands(&topo(&TriMesh::union(&[body, button])));
        assert_eq!(two.iter().map(|c| c.rigid).collect::<Vec<_>>(), [false, true]);
        assert!(two.iter().all(|c| !c.reasons.is_empty()));
    }

    #[test]
    fn vehicle_wheels_hinge_on_their_axles() {
        let plan = analyse_rigid(&vehicle(), &RigidSettings::default(), &Limits::default()).unwrap();
        assert!(plan.mechanical);
        assert_eq!(plan.root, 0, "the body has the largest bounding box");
        assert_eq!(plan.parts.len(), 5);
        for p in &plan.parts[1..] {
            assert_eq!(p.parent, Some(0));
            assert!(p.in_contact);
            match p.joint {
                JointGuess::Wheel { axis } => assert!(axis[0].abs() > 0.999, "{axis:?}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(p.joint.label(), "wheel hinge");
        }
        assert_eq!(plan.part(0).unwrap().joint, JointGuess::Root);
        assert!(plan.part(99).is_none());
    }

    #[test]
    fn rigid_proposal_applies_binds_rigidly_and_undoes() {
        let s = vehicle();
        let p = propose_rigid(&s, &RigidSettings::default(), &Limits::default()).unwrap();
        assert_eq!(p.kind, ProposalKind::Rigid);
        assert!(p.confidence >= 0.75, "{} {:?}", p.confidence, p.warnings);
        assert_eq!(p.preview.bones.len(), 5);
        let mut t = s.clone();
        let inverse = p.cmd.clone().apply(&mut t).unwrap();
        let skin = t.meshes[0].skin.as_ref().unwrap();
        assert!(skin.influences_per_vertex.iter().all(|v| v.len() == 1 && (v[0].weight - 1.0).abs() < 1e-6), "every vertex bound to one part");
        inverse.apply(&mut t).unwrap();
        assert_eq!(t, s);
        let q = propose_rigid(&s, &RigidSettings::default(), &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&p).unwrap(), serde_json::to_string(&q).unwrap());
    }

    #[test]
    fn unsuitable_inputs_fail_with_reasons() {
        let blob = scene_of(vec![TriMesh::sphere([0.0; 3], 1.0, 8, 12)]);
        match analyse_rigid(&blob, &RigidSettings::default(), &Limits::default()) {
            Err(AutoError::Unsuitable(m)) => assert!(m.contains("one connected island"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert!(analyse_rigid(&IrScene::default(), &RigidSettings::default(), &Limits::default()).is_err());
        let s = vehicle();
        assert!(matches!(analyse_rigid(&s, &RigidSettings { root: Some(42), ..Default::default() }, &Limits::default()), Err(AutoError::Unsuitable(_))));
        assert!(matches!(analyse_rigid(&s, &RigidSettings { max_islands: 2, ..Default::default() }, &Limits::default()), Err(AutoError::TooLarge(_))));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(propose_rigid(&s, &RigidSettings::default(), &l).unwrap_err(), AutoError::Cancelled);
    }
}