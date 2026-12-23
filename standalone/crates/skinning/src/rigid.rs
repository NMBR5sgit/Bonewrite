//! Hard-surface rigid flood-fill binding (spec A6.2.1 pillar 3).
//!
//! Every connected element (island) of a mesh becomes one rigid part: a
//! bone at the part's pivot, oriented along the part's cylinder or
//! principal axis, carrying 100 % of the weight of every vertex of the part.
//! Hinge and slider joints with axis locks can be added per part. The whole
//! rig, including the bind with its inverse bind matrices, is one `Batch`
//! (one undo step).
//!
//! Islands are the ones of [`Topology`] (welded connectivity, ordered by
//! first vertex), so part numbering is deterministic.

use crate::topology::{Topology, bounds, default_weld_eps};
use crate::{Note, plan_bind};
use bw_core::rig_tools::add_bone;
use bw_core::{BoneProps, Category, Cmd, CmdError};
use bw_ir::{BoneKey, ConstraintKind, Influence, IrConstraint, IrScene, IrSkeleton, MeshId, Range, SkeletonId};
use bw_math::{IDENTITY, Mat4, Vec3, dot, length, mat4_inverse, normalize, scale, sub};
use std::collections::BTreeMap;

/// Extension key on each part bone: `{ "island": n, "vertices": n }`.
pub const RIGID_PART_KEY: &str = "bonewrite:rigid_part";

fn err(code: &'static str, m: impl Into<String>) -> CmdError {
    CmdError { code, message: m.into() }
}

/// Why an island cannot carry a bone of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Degenerate {
    /// No usable triangle: a lone vertex, vertices closer than the weld
    /// tolerance, or only zero-area faces.
    NoTriangles,
    /// A vertex position is NaN or infinite.
    NonFinite,
}

/// One connected element of a mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct RigidPart {
    /// Island id (index into `Topology` islands).
    pub island: usize,
    /// Original mesh vertices of the part, ascending.
    pub vertices: Vec<u32>,
    pub vertex_count: usize,
    pub triangle_count: usize,
    /// Centre of the axis-aligned bounding box.
    pub pivot_bbox_center: Vec3,
    pub centroid: Vec3,
    /// Unit cylinder axis (the odd-one-out principal axis; the longest
    /// bounding-box axis for compact parts), largest component positive.
    pub axis: Vec3,
    /// Bounding-box size.
    pub extent: Vec3,
    /// Smallest and largest `dot(p, axis)` over the part's vertices.
    pub axis_range: [f64; 2],
    pub degenerate: Option<Degenerate>,
}

impl RigidPart {
    /// Length of the part along its axis.
    pub fn axis_extent(&self) -> f64 {
        self.axis_range[1] - self.axis_range[0]
    }
}

/// Island id of the element containing original vertex `seed` ("pick a
/// vertex, get its connected element"); `None` for an out-of-range vertex.
pub fn flood_fill(topo: &Topology, seed: u32) -> Option<u32> {
    let w = *topo.weld.get(seed as usize)?;
    topo.island.get(w as usize).copied()
}

/// Symmetric 3×3 eigen-decomposition by cyclic Jacobi (fixed sweep count:
/// deterministic). Returns eigenvalues descending and their unit vectors.
/// Public for mesh analysis in `bw_autorig` (PCA frames, symmetry fits).
pub fn eigen_sym3(m: [[f64; 3]; 3]) -> ([f64; 3], [Vec3; 3]) {
    let mut a = m;
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..32 {
        let off = a[0][1] * a[0][1] + a[0][2] * a[0][2] + a[1][2] * a[1][2];
        let diag = a[0][0].abs() + a[1][1].abs() + a[2][2].abs();
        if off <= 1e-30 * diag * diag || off == 0.0 {
            break;
        }
        for (p, q) in [(0usize, 1usize), (0, 2), (1, 2)] {
            let apq = a[p][q];
            if apq == 0.0 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * apq);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            let (app, aqq) = (a[p][p], a[q][q]);
            a[p][p] = app - t * apq;
            a[q][q] = aqq + t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;
            let r = 3 - p - q;
            let (arp, arq) = (a[r][p], a[r][q]);
            a[r][p] = c * arp - s * arq;
            a[p][r] = a[r][p];
            a[r][q] = s * arp + c * arq;
            a[q][r] = a[r][q];
            for row in v.iter_mut() {
                let (vp, vq) = (row[p], row[q]);
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }
    }
    let mut order = [0usize, 1, 2];
    order.sort_by(|&i, &j| a[j][j].total_cmp(&a[i][i]).then(i.cmp(&j)));
    (order.map(|k| a[k][k]), order.map(|k| [v[0][k], v[1][k], v[2][k]]))
}

/// Largest component positive, so the axis does not flip with vertex order.
fn canonical_sign(v: Vec3) -> Vec3 {
    let k = (0..3).fold(0, |best, i| if v[i].abs() > v[best].abs() + 1e-12 { i } else { best });
    if v[k] < 0.0 { scale(v, -1.0) } else { v }
}

/// Cylinder / principal axis of a point cloud: of the covariance's three
/// principal directions, the one whose eigenvalue stands apart from the
/// other two (the long axis of a rod, the normal of a disc). Compact parts
/// (all variances within 10 %) use their longest bounding-box axis (ties:
/// Y, then X, then Z).
fn part_axis(pts: &[Vec3], centroid: Vec3, extent: Vec3) -> Vec3 {
    let mut m = [[0.0f64; 3]; 3];
    for p in pts {
        let d = sub(*p, centroid);
        for (i, row) in m.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell += d[i] * d[j];
            }
        }
    }
    let (ev, vecs) = eigen_sym3(m);
    let tiny = 1e-300;
    let compact = ev[0] <= ev[2].max(tiny) * 1.1;
    if ev[0] <= tiny || compact {
        let longest = [1usize, 0, 2].into_iter().fold(1usize, |best, i| if extent[i] > extent[best] * (1.0 + 1e-9) { i } else { best });
        let mut a = [0.0; 3];
        a[longest] = 1.0;
        return a;
    }
    let (hi, lo) = (ev[0] / ev[1].max(tiny), ev[1] / ev[2].max(tiny));
    let pick = if hi >= lo { vecs[0] } else { vecs[2] };
    canonical_sign(normalize(pick).unwrap_or([0.0, 1.0, 0.0]))
}

/// Parts of an indexed triangle list (positions in whatever space the
/// caller needs the pivots in).
fn parts_of(positions: &[[f32; 3]], indices: &[u32], weld_eps: f64) -> (Topology, Vec<RigidPart>) {
    let topo = Topology::new(positions, indices, weld_eps);
    let mut vertices: Vec<Vec<u32>> = vec![Vec::new(); topo.island_count];
    for v in 0..positions.len() {
        vertices[topo.island[topo.weld[v] as usize] as usize].push(v as u32);
    }
    let mut tris = vec![0usize; topo.island_count];
    for t in &topo.triangles {
        tris[topo.island[t[0] as usize] as usize] += 1;
    }
    let welded = topo.island_vertices();
    let parts = welded
        .iter()
        .enumerate()
        .map(|(island, ws)| {
            let pts: Vec<Vec3> = ws.iter().map(|&w| topo.positions[w as usize]).collect();
            let finite = pts.iter().all(|p| p.iter().all(|c| c.is_finite()));
            let degenerate = if !finite {
                Some(Degenerate::NonFinite)
            } else if tris[island] == 0 {
                Some(Degenerate::NoTriangles)
            } else {
                None
            };
            let mut part = RigidPart {
                island,
                vertex_count: vertices[island].len(),
                vertices: std::mem::take(&mut vertices[island]),
                triangle_count: tris[island],
                pivot_bbox_center: [0.0; 3],
                centroid: [0.0; 3],
                axis: [0.0, 1.0, 0.0],
                extent: [0.0; 3],
                axis_range: [0.0, 0.0],
                degenerate,
            };
            if !finite {
                return part;
            }
            let n = pts.len().max(1) as f64;
            let mut c = [0.0; 3];
            for p in &pts {
                for (ck, pk) in c.iter_mut().zip(p) {
                    *ck += pk / n;
                }
            }
            let (lo, hi) = bounds(pts.iter().copied());
            part.centroid = c;
            part.pivot_bbox_center = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
            part.extent = sub(hi, lo);
            part.axis = part_axis(&pts, c, part.extent);
            let proj = pts.iter().map(|p| dot(*p, part.axis));
            part.axis_range = proj.fold([f64::INFINITY, f64::NEG_INFINITY], |r, d| [r[0].min(d), r[1].max(d)]);
            part
        })
        .collect();
    (topo, parts)
}

/// Rigid parts of `mesh` (positions as stored, i.e. in mesh space), one per
/// connected island, ordered like `Topology` islands. Vertices closer than
/// `weld_eps` are welded first, so UV and normal seams do not split parts.
pub fn rigid_parts(mesh: &bw_ir::IrMesh, weld_eps: f64) -> Vec<RigidPart> {
    parts_of(&mesh.positions, &mesh.indices, weld_eps).1
}

/// Where the part bone's head sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RigidPivot {
    /// Centre of the part's bounding box (the bone runs half the part's
    /// length along its axis).
    #[default]
    BBoxCenter,
    /// Centroid of the part's vertices (same bone length).
    Centroid,
    /// The bottom end of the part's axis: the bone spans the part's whole
    /// length along the axis through the bounding-box centre, so it hinges
    /// at the end (pistons, levers, doors).
    CylinderAxisEnd,
}

/// Motion allowed to a part bone. Axes are skeleton-space directions;
/// `None` uses the part's own axis.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum JointKind {
    /// No constraint: the bone is posed freely.
    #[default]
    Free,
    /// Locked to its rest pose.
    Fixed,
    /// Rotation about `axis` only, within `limits` radians.
    Hinge { axis: Option<Vec3>, limits: Option<Range> },
    /// Translation along `axis` only, within `limits` metres.
    Slider { axis: Option<Vec3>, limits: Option<Range> },
}

/// Which skeleton receives the part bones.
#[derive(Debug, Clone, PartialEq)]
pub enum RigidTarget {
    /// Add the bones to an existing skeleton.
    Existing(SkeletonId),
    /// Create a skeleton with this name.
    New { name: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigidOptions {
    pub pivot: RigidPivot,
    /// Bone every part bone is parented to (existing skeleton only);
    /// `None` makes each part a root. Vertices of excluded and degenerate
    /// parts are bound to it at 100 % when given.
    pub parent: Option<u32>,
    /// Island ids to rig, `mask[island]`; islands past the end of the mask
    /// are excluded. `None` rigs every non-degenerate part.
    pub include: Option<Vec<bool>>,
    /// Bone names are `{prefix}{NN}` (island number from 1, at least two digits).
    pub prefix: String,
    /// Joint of every part unless overridden in `part_joints`.
    pub joint: JointKind,
    /// Per-island joint overrides.
    pub part_joints: BTreeMap<usize, JointKind>,
    /// Weld tolerance; `None` = 1e-6 of the bounding-box diagonal.
    pub weld_eps: Option<f64>,
}

impl Default for RigidOptions {
    fn default() -> Self {
        Self { pivot: RigidPivot::default(), parent: None, include: None, prefix: "part_".into(), joint: JointKind::Free, part_joints: BTreeMap::new(), weld_eps: None }
    }
}

/// Result of [`rigid_rig`].
#[derive(Debug, Clone, PartialEq)]
pub struct RigidOutput {
    /// The whole rig as one undoable batch.
    pub cmd: Cmd,
    pub skeleton: SkeletonId,
    /// Bones created, in creation (island) order.
    pub created: Vec<u32>,
    /// Bone id of each island (`None` when the island got no bone).
    pub bone_of_part: Vec<Option<u32>>,
    pub parts: Vec<RigidPart>,
    pub notes: Vec<Note>,
}

fn flatten(c: Cmd, out: &mut Vec<Cmd>) {
    match c {
        Cmd::Batch { cmds, .. } => cmds.into_iter().for_each(|c| flatten(c, out)),
        other => out.push(other),
    }
}

fn check_range(r: &Range) -> Result<(), CmdError> {
    if r.min.is_finite() && r.max.is_finite() && r.min <= r.max { Ok(()) } else { Err(err("TOOL_ARG_INVALID", format!("range [{}, {}] is not a finite min <= max", r.min, r.max))) }
}

fn finite_axis(a: Vec3) -> Result<Vec3, CmdError> {
    normalize(a).filter(|u| u.iter().all(|c| c.is_finite())).ok_or_else(|| err("TOOL_ARG_INVALID", "joint axis must be a non-zero finite vector"))
}

/// Unit direction of `v` through the linear part of `m`.
fn through(m: &Mat4, v: Vec3) -> Option<Vec3> {
    normalize([m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]])
}

/// Head and tail of a part's bone for `pivot`, skeleton space.
fn bone_ends(p: &RigidPart, pivot: RigidPivot, min_len: f64) -> (Vec3, Vec3) {
    let along = |from: Vec3, len: f64| [from[0] + p.axis[0] * len, from[1] + p.axis[1] * len, from[2] + p.axis[2] * len];
    match pivot {
        RigidPivot::BBoxCenter => (p.pivot_bbox_center, along(p.pivot_bbox_center, (0.5 * p.axis_extent()).max(min_len))),
        RigidPivot::Centroid => (p.centroid, along(p.centroid, (0.5 * p.axis_extent()).max(min_len))),
        RigidPivot::CylinderAxisEnd => {
            let shift = p.axis_range[0] - dot(p.pivot_bbox_center, p.axis);
            let head = along(p.pivot_bbox_center, shift);
            (head, along(head, p.axis_extent().max(min_len)))
        }
    }
}

/// Rigid flood-fill binding of `mesh`: one bone per island, 100 % weight,
/// optional joints. See the module docs.
///
/// Degenerate islands (lone or coincident vertices, non-finite positions)
/// and excluded islands get no bone; their vertices are bound to
/// `options.parent` when it is set and left unweighted otherwise, and each
/// is reported in `notes`. Fails (`RIGID_NO_PARTS`) when no bone results.
pub fn rigid_rig(scene: &IrScene, mesh: MeshId, target: &RigidTarget, options: &RigidOptions) -> Result<RigidOutput, CmdError> {
    let m = scene.mesh(mesh).ok_or_else(|| err("MESH_MISSING", format!("mesh {mesh}")))?;
    if m.positions.is_empty() {
        return Err(err("RIGID_EMPTY_MESH", format!("mesh '{}' has no vertices", m.name)));
    }
    let mut notes: Vec<Note> = Vec::new();
    let (sk_id, new_skeleton) = match target {
        RigidTarget::Existing(id) => {
            let sk = scene.skeleton(*id).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {id}")))?;
            if let Some(p) = options.parent
                && sk.index_of(p).is_none()
            {
                return Err(err("BONE_MISSING", format!("parent bone {p}")));
            }
            (*id, None)
        }
        RigidTarget::New { name } => {
            if options.parent.is_some() {
                return Err(err("TOOL_ARG_INVALID", "a parent bone needs an existing skeleton"));
            }
            let id = scene.next_skeleton_id();
            (id, Some(IrSkeleton { id, name: name.clone(), bones: Vec::new(), root_count: 0 }))
        }
    };
    for j in std::iter::once(&options.joint).chain(options.part_joints.values()) {
        match j {
            JointKind::Hinge { axis, limits } | JointKind::Slider { axis, limits } => {
                if let Some(a) = axis {
                    finite_axis(*a)?;
                }
                if let Some(r) = limits {
                    check_range(r)?;
                }
            }
            JointKind::Free | JointKind::Fixed => {}
        }
    }

    // Pass 1: the mesh in skeleton space (the bind may bake the node
    // transform into the vertices). A scratch skeleton with one placeholder
    // deform bone lets the bind planner run before the real bones exist.
    let mut probe = scene.clone();
    if let Some(sk) = &new_skeleton {
        probe.skeletons.push(sk.clone());
    }
    if let Some(sk) = probe.skeleton_mut(sk_id)
        && !sk.bones.iter().any(|b| b.deform)
    {
        let id = sk.next_bone_id();
        sk.bones.push(bw_ir::IrBone::new(id, -1, "probe", bw_math::Trs::IDENTITY, 1.0));
    }
    let space = plan_bind(&probe, mesh, sk_id)?;
    drop(probe);
    // Non-finite positions must not blow up the tolerance or the scale.
    let finite: Vec<[f32; 3]> = space.positions.iter().copied().filter(|p| p.iter().all(|c| c.is_finite())).collect();
    let eps = options.weld_eps.filter(|e| e.is_finite() && *e >= 0.0).unwrap_or_else(|| default_weld_eps(&finite));
    let (_, parts) = parts_of(&space.positions, &space.indices, eps);
    let (lo, hi) = bounds(finite.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]));
    let min_len = (length(sub(hi, lo)) * 1e-3).max(1e-4);

    // Pass 2: build bones and joints on a scratch scene, one command at a time.
    let mut work = scene.clone();
    let mut cmds: Vec<Cmd> = Vec::new();
    let mut push = |work: &mut IrScene, c: Cmd| -> Result<(), CmdError> {
        c.clone().apply(work)?;
        cmds.push(c);
        Ok(())
    };
    if let Some(sk) = new_skeleton {
        push(&mut work, Cmd::AddSkeleton { skeleton: sk })?;
    }
    let mut taken: std::collections::BTreeSet<String> = work.skeleton(sk_id).map(|s| s.bones.iter().map(|b| b.name.clone()).collect()).unwrap_or_default();
    let mut bone_of_part: Vec<Option<u32>> = vec![None; parts.len()];
    let mut created = Vec::new();
    let mut skipped = 0usize;
    for part in &parts {
        let included = options.include.as_ref().is_none_or(|mask| mask.get(part.island).copied().unwrap_or(false));
        if let Some(d) = part.degenerate {
            skipped += 1;
            let what = match d {
                Degenerate::NoTriangles => "has no usable triangle (lone or coincident vertices)",
                Degenerate::NonFinite => "has a non-finite vertex position",
            };
            notes.push(Note::new(Category::Warning, "RIGID_ISLAND_DEGENERATE", format!("island {} ({} vertices) {what}; no bone created", part.island + 1, part.vertex_count)));
            continue;
        }
        if !included {
            skipped += 1;
            notes.push(Note::new(Category::Read, "RIGID_ISLAND_EXCLUDED", format!("island {} ({} vertices) is not selected; no bone created", part.island + 1, part.vertex_count)));
            continue;
        }
        let base = format!("{}{:02}", options.prefix, part.island + 1);
        let name = std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}_{n}"))).find(|n| !taken.contains(n)).unwrap_or(base);
        taken.insert(name.clone());
        let (head, tail) = bone_ends(part, options.pivot, min_len);
        if part.axis_extent() < 1e-9 {
            notes.push(Note::new(Category::Approximated, "RIGID_ZERO_EXTENT", format!("island {} has no extent along its axis; bone length set to {min_len:.6}", part.island + 1)));
        }
        let out = add_bone(&work, sk_id, options.parent, &name, head, tail)?;
        let bone = *out.created.first().ok_or_else(|| err("TOOL_FAILED", "add_bone created no bone"))?;
        push(&mut work, out.cmd)?;
        // Record the island on the bone.
        let sk = work.skeleton(sk_id).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {sk_id}")))?;
        let bi = sk.index_of(bone).ok_or_else(|| err("BONE_MISSING", format!("bone {bone}")))?;
        let mut props = BoneProps::of(&sk.bones[bi]);
        props.extensions.insert(RIGID_PART_KEY.into(), serde_json::json!({ "island": part.island, "vertices": part.vertex_count }));
        push(&mut work, Cmd::SetBoneProps { skeleton: sk_id, bone_id: bone, props })?;
        let joint = options.part_joints.get(&part.island).copied().unwrap_or(options.joint);
        if let Some(kind) = joint_constraint(&work, sk_id, bone, part, joint)? {
            let id = work.rig.next_constraint_id();
            let label = kind.type_name();
            let c = IrConstraint { id, name: format!("{name}_{label}"), owner: BoneKey { skeleton: sk_id, bone }, enabled: true, influence: 1.0, kind, properties: BTreeMap::new() };
            push(&mut work, Cmd::AddConstraint { constraint: c, index: None })?;
        }
        bone_of_part[part.island] = Some(bone);
        created.push(bone);
    }
    if created.is_empty() {
        return Err(err("RIGID_NO_PARTS", format!("mesh '{}' has no rigid part to bind ({} island(s), {} skipped)", m.name, parts.len(), skipped)));
    }

    // Weights: 100 % to the part bone; the rest to the parent bone, if any.
    let sk = work.skeleton(sk_id).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {sk_id}")))?;
    let index_of = |bone: u32| sk.index_of(bone).map(|i| i as u32);
    let parent_index = options.parent.and_then(index_of);
    let mut weights: crate::Weights = vec![Vec::new(); m.positions.len()];
    let mut unweighted = 0usize;
    for part in &parts {
        let bone = bone_of_part[part.island].and_then(index_of).or(parent_index);
        for &v in &part.vertices {
            match bone {
                Some(b) => weights[v as usize] = vec![Influence { bone_index: b, weight: 1.0 }],
                None => unweighted += 1,
            }
        }
    }
    if unweighted > 0 {
        notes.push(Note::new(Category::Warning, "RIGID_VERTICES_UNWEIGHTED", format!("{unweighted} vertices belong to islands without a bone and have no weight")));
    }
    if m.skin.is_some() {
        notes.push(Note::new(Category::Converted, "RIGID_SKIN_REPLACED", format!("the existing skin of mesh '{}' is replaced", m.name)));
    }
    let plan = plan_bind(&work, mesh, sk_id)?;
    if plan.positions.len() != m.positions.len() {
        return Err(err("SKIN_SHAPE", "bind plan changed the vertex count"));
    }
    notes.extend(plan.notes.iter().cloned());
    flatten(plan.finish(weights)?, &mut cmds);
    let mut flat = Vec::with_capacity(cmds.len());
    cmds.into_iter().for_each(|c| flatten(c, &mut flat));
    Ok(RigidOutput { cmd: Cmd::Batch { label: "rigid_rig".into(), cmds: flat }, skeleton: sk_id, created, bone_of_part, parts, notes })
}

#[cfg(test)]
#[path = "rigid_tests.rs"]
mod tests;

/// The constraint for `joint` on a freshly added part bone.
fn joint_constraint(work: &IrScene, sk_id: SkeletonId, bone: u32, part: &RigidPart, joint: JointKind) -> Result<Option<ConstraintKind>, CmdError> {
    let sk = work.skeleton(sk_id).ok_or_else(|| err("SKELETON_MISSING", format!("skeleton {sk_id}")))?;
    let i = sk.index_of(bone).ok_or_else(|| err("BONE_MISSING", format!("bone {bone}")))?;
    let worlds = sk.world_rest_matrices();
    let own = worlds[i];
    let parent_world = usize::try_from(sk.bones[i].parent_index).map_or(IDENTITY, |p| worlds[p]);
    let degenerate = || err("TOOL_ARG_INVALID", "degenerate bone frame");
    Ok(match joint {
        JointKind::Free => None,
        JointKind::Fixed => Some(ConstraintKind::Fixed),
        JointKind::Hinge { axis, limits } => {
            let local = match axis {
                // The bone's +Y already is the part axis.
                None => [0.0, 1.0, 0.0],
                Some(a) => through(&mat4_inverse(&own).ok_or_else(degenerate)?, finite_axis(a)?).ok_or_else(degenerate)?,
            };
            Some(ConstraintKind::Hinge { axis: local, limits, spring: None, damping: None })
        }
        JointKind::Slider { axis, limits } => {
            let world_axis = match axis {
                Some(a) => finite_axis(a)?,
                None => part.axis,
            };
            let local = through(&mat4_inverse(&parent_world).ok_or_else(degenerate)?, world_axis).ok_or_else(degenerate)?;
            Some(ConstraintKind::Slider { axis: local, limits, spring: None, damping: None })
        }
    })
}
