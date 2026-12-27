//! Fit a reusable skeleton to another model (ADR-0073).
//!
//! The skeleton keeps its names, hierarchy, constraints, attributes,
//! selection sets, roles and provenance; only joint positions, bone
//! orientations, lengths and distance-valued data change. Everything is
//! deterministic and returns one [`Cmd::Batch`] (one undo step).
//!
//! **Stage 1, align and scale.** The source bounds (the source mesh's box
//! stored in the `.bwskel` file, else the meshes skinned to the skeleton,
//! else the bones' own extent) are mapped onto the target meshes' box:
//! optionally turned about +Y so the source forward faces the requested
//! forward, scaled (uniform by the source's dominant axis, or per axis) and
//! moved so the base centres match (grounded like Place on grid,
//! ADR-0067). A scaled copy of the source mesh is recovered exactly.
//!
//! **Stage 2, landmarks.** Named joints (`bone` = its head, `bone#tail` =
//! its tail) are placed exactly. On a symmetric target a landmark on one
//! side also places its partner (mirror image). Every other joint follows
//! the landmark displacements by the template fitter's inverse-distance
//! weighting ([`bw_templates::Fit`]); straight chains are made straight
//! again with their original length ratios; mirror pairs are made mirror
//! images and centre joints that sat on the symmetry plane are put back on
//! it.
//!
//! **Volume.** Deform joints (not roots, not landmarks) that end up outside
//! the target are moved inside with the volume snap of placement
//! (ADR-0024): the nearest wall along an axis, centred in the cross
//! section.
//!
//! **Orientation.** Each bone's new frame is its old frame turned by the
//! facing turn and then by the minimal rotation from its old to its new
//! direction, so bone-local axes (and roll) stay consistent and retargeted
//! motion keeps working.
//!
//! **Bind.** Optionally every target mesh is bound with the automatic
//! weights proposal ([`crate::weights::propose_weights`], the same chain as
//! `weights.auto`) in the same undo step.

use std::collections::{BTreeMap, BTreeSet};

use bw_core::placement::{Aabb, RIGID_JOINT_KEY};
use bw_core::rig_tools::RADIAL_KEY;
use bw_core::{BoneProps, Cmd, CmdError, ops};
use bw_ir::{BoneRole, BoneSide, ConstraintKind, IrBone, IrScene, IrSkeleton, MeshId, Range, SkeletonId, Target};
use bw_math::{
    IDENTITY, Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_from_axis_angle,
    quat_from_to, quat_mul, quat_rotate, scale, sub,
};
use bw_templates::{Fit, Frame, LandmarkDecl, LandmarkPositions, Template};
use serde::{Deserialize, Serialize};

use crate::analysis::{Bounds, mesh_instances, world_geometry};
use crate::proposal::{AutoError, Limits};
use crate::raycast::{RayMesh, ray_hits, volume_snap};
use crate::symmetry::{SymmetryOptions, detect_symmetry_in};
use crate::weights::{WeightSettings, propose_weights};

/// Undo label of a fit.
pub const FIT_LABEL: &str = "Fit skeleton to model";

/// Suffix naming a bone's tail as a landmark: `hand.L#tail`.
pub const TAIL_SUFFIX: &str = "#tail";

/// Symmetry confidence from which the target counts as symmetric.
pub const SYMMETRIC_CONFIDENCE: f64 = 0.5;

/// A mirror pair or centre joint more than this fraction of the target
/// size off the plane is a symmetry violation.
pub const SYMMETRY_TOLERANCE: f64 = 0.01;

/// Proportions (normalised box extents) that differ more than this factor
/// on an axis trigger a "very different target" warning.
pub const PROPORTION_WARNING: f64 = 1.5;

const Y: Vec3 = [0.0, 1.0, 0.0];

/// How the skeleton is scaled onto the target box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleMode {
    /// One factor: target / source extent along the source's dominant axis
    /// (height for a standing character, length for a quadruped).
    #[default]
    Uniform,
    /// One factor per axis (stretches the proportions to the box).
    PerAxis,
}

impl ScaleMode {
    pub const ALL: [(&'static str, Self); 2] = [("uniform", Self::Uniform), ("per_axis", Self::PerAxis)];

    pub fn id(self) -> &'static str {
        match self {
            Self::Uniform => "uniform",
            Self::PerAxis => "per_axis",
        }
    }
}

/// What to fit and how. Defaults: every visible unbound mesh, uniform
/// scale, no landmarks, no turn, snap into the volume, mirror pairs, no
/// bind.
#[derive(Debug, Clone, PartialEq)]
pub struct FitOptions {
    /// Target meshes by id; empty = every visible mesh with triangles that
    /// is not skinned to this skeleton.
    pub meshes: Vec<MeshId>,
    pub scale: ScaleMode,
    /// Joint name (bone name = head, `bone#tail` = tail) to world position.
    pub landmarks: BTreeMap<String, Vec3>,
    /// The direction the target faces (horizontal part is used). `None`:
    /// the target faces the same way as the source; no turn.
    pub forward: Option<Vec3>,
    /// Move deform joints that end up outside the target into its volume.
    pub snap_to_volume: bool,
    /// With landmarks on a symmetric target, keep mirror pairs mirrored.
    pub mirror: bool,
    /// Bind every target mesh with automatic weights (same undo step).
    pub bind: bool,
}

impl Default for FitOptions {
    fn default() -> Self {
        Self { meshes: Vec::new(), scale: ScaleMode::Uniform, landmarks: BTreeMap::new(), forward: None, snap_to_volume: true, mirror: true, bind: false }
    }
}

/// Where the source bounds came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceBoundsFrom {
    /// The source-mesh box stored in the skeleton file.
    File,
    /// The meshes skinned to the skeleton in this scene.
    SkinnedMeshes,
    /// The bones' own extent (older files; approximate: joints sit inside
    /// the mesh, so the scale is slightly overestimated).
    Bones,
}

impl SourceBoundsFrom {
    pub fn id(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::SkinnedMeshes => "skinned_meshes",
            Self::Bones => "bones",
        }
    }
}

/// What a fit did, for the UI, the CLI JSON and the tests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitReport {
    pub skeleton: SkeletonId,
    pub skeleton_name: String,
    /// Target meshes by name, in scene order.
    pub targets: Vec<String>,
    /// Scale factor per axis (all three equal in uniform mode).
    pub scale: Vec3,
    pub scale_mode: ScaleMode,
    /// Turn about +Y applied first, degrees.
    pub turn_degrees: f64,
    pub source_bounds: Aabb,
    pub source_bounds_from: SourceBoundsFrom,
    pub target_bounds: Aabb,
    /// Landmarks placed by the caller, in name order.
    pub landmarks: Vec<String>,
    /// Partners placed as mirror images of a landmark.
    pub mirrored_landmarks: Vec<String>,
    /// Largest distance from a landmark joint to its target after the fit.
    pub landmark_error: f64,
    /// Interior joints put back on their straight chain.
    pub straightened: usize,
    /// Joints moved into the target volume.
    pub projected: Vec<String>,
    /// Deform joints still outside the target after the fit.
    pub outside: Vec<String>,
    /// Whether the target was found symmetric, and the plane used.
    pub symmetric: bool,
    pub symmetry_plane: Option<(Vec3, f64)>,
    pub symmetry_confidence: f64,
    /// Mirror pairs (or centre joints) off the symmetry plane after the fit.
    pub symmetry_violations: Vec<String>,
    /// Constraint, envelope and extension values that were scaled or moved.
    pub scaled: Vec<String>,
    /// Meshes bound with automatic weights.
    pub bound: Vec<String>,
    pub assumptions: Vec<String>,
    pub warnings: Vec<String>,
}

/// The fit: one undoable command and its report.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    pub cmd: Cmd,
    pub report: FitReport,
}

fn unsuitable(m: impl Into<String>) -> AutoError {
    AutoError::Unsuitable(m.into())
}

fn cmd_err(e: CmdError) -> AutoError {
    AutoError::Unsuitable(format!("{}: {}", e.code, e.message))
}

fn finite(v: Vec3) -> bool {
    v.iter().all(|c| c.is_finite())
}

fn mul(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

fn reflect(p: Vec3, (n, o): (Vec3, f64)) -> Vec3 {
    sub(p, scale(n, 2.0 * (dot(n, p) - o)))
}

fn corners((lo, hi): Aabb) -> [Vec3; 8] {
    std::array::from_fn(|k| [if k & 1 == 0 { lo[0] } else { hi[0] }, if k & 2 == 0 { lo[1] } else { hi[1] }, if k & 4 == 0 { lo[2] } else { hi[2] }])
}

fn aabb_of(points: impl IntoIterator<Item = Vec3>) -> Aabb {
    let b = Bounds::of(points);
    (b.min, b.max)
}

fn transform_aabb(m: &Mat4, b: Aabb) -> Aabb {
    aabb_of(corners(b).map(|c| mat4_transform_point(m, c)))
}

fn extent((lo, hi): Aabb) -> Vec3 {
    sub(hi, lo)
}

/// Joints of a skeleton: every bone head, plus the tails no child head
/// sits on. Positions are skeleton space.
#[derive(Debug, Clone)]
struct Joints {
    pos: Vec<Vec3>,
    names: Vec<String>,
    /// Joint of bone i's head (= i) and tail.
    tail: Vec<usize>,
}

impl Joints {
    fn of(sk: &IrSkeleton) -> Self {
        let world = sk.world_rest_matrices();
        let n = sk.bones.len();
        let heads: Vec<Vec3> = world.iter().map(|w| [w[12], w[13], w[14]]).collect();
        let tails: Vec<Vec3> = world.iter().zip(&sk.bones).map(|(w, b)| mat4_transform_point(w, [0.0, b.length, 0.0])).collect();
        let size = length(extent(aabb_of(heads.iter().chain(&tails).copied()))).max(1e-9);
        let eps = 1e-6 * size.max(1.0);
        let mut pos = heads.clone();
        let mut names: Vec<String> = sk.bones.iter().map(|b| b.name.clone()).collect();
        let mut tail = Vec::with_capacity(n);
        for (i, b) in sk.bones.iter().enumerate() {
            let child = sk.bones.iter().enumerate().find(|(c, cb)| cb.parent_index == i as i32 && length(sub(heads[*c], tails[i])) <= eps).map(|(c, _)| c);
            match child {
                Some(c) => tail.push(c),
                None => {
                    tail.push(pos.len());
                    pos.push(tails[i]);
                    names.push(format!("{}{TAIL_SUFFIX}", b.name));
                }
            }
        }
        Self { pos, names, tail }
    }

    /// The joint a landmark name refers to.
    fn find(&self, sk: &IrSkeleton, name: &str) -> Option<usize> {
        if let Some(i) = sk.bones.iter().position(|b| b.name == name) {
            return Some(i);
        }
        let stem = name.strip_suffix(TAIL_SUFFIX)?;
        sk.bones.iter().position(|b| b.name == stem).map(|i| self.tail[i])
    }

    /// The landmark name of joint `j` (a child head is named by the child).
    fn name(&self, j: usize) -> &str {
        &self.names[j]
    }
}

fn parent_of(sk: &IrSkeleton, i: usize) -> Option<usize> {
    usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < sk.bones.len())
}

fn children_of(sk: &IrSkeleton, i: usize) -> Vec<usize> {
    sk.bones.iter().enumerate().filter(|(_, b)| b.parent_index == i as i32).map(|(c, _)| c).collect()
}

/// Mirror pairs (bone indices, `a < b`): partner links, then mirrored names.
fn mirror_pairs(sk: &IrSkeleton) -> Vec<(usize, usize)> {
    let mut out = BTreeSet::new();
    let by_name: BTreeMap<&str, usize> = sk.bones.iter().enumerate().map(|(i, b)| (b.name.as_str(), i)).collect();
    for (i, b) in sk.bones.iter().enumerate() {
        let partner =
            b.symmetry_partner.and_then(|p| sk.index_of(p)).or_else(|| bw_core::rig_tools::mirror_name(&b.name).and_then(|m| by_name.get(m.as_str()).copied()));
        if let Some(j) = partner.filter(|&j| j != i) {
            out.insert((i.min(j), i.max(j)));
        }
    }
    out.into_iter().collect()
}

fn is_centre(b: &IrBone) -> bool {
    match b.side {
        BoneSide::Center => true,
        BoneSide::None => b.symmetry_partner.is_none() && bw_core::rig_tools::mirror_name(&b.name).is_none(),
        _ => false,
    }
}

/// Bones whose name implies one of these humanoid joints are the default
/// landmarks of a humanoid skeleton.
const HUMANOID_LANDMARKS: [&str; 21] = [
    "hips",
    "chest",
    "neck",
    "head",
    "leftShoulder",
    "leftUpperArm",
    "leftLowerArm",
    "leftHand",
    "leftUpperLeg",
    "leftLowerLeg",
    "leftFoot",
    "leftToes",
    "rightShoulder",
    "rightUpperArm",
    "rightLowerArm",
    "rightHand",
    "rightUpperLeg",
    "rightLowerLeg",
    "rightFoot",
    "rightToes",
    "jaw",
];

fn humanoid_of(b: &IrBone) -> Option<String> {
    b.standard_map.get("humanoid").filter(|s| !s.is_empty()).cloned().or_else(|| bw_rig_engine::retarget::humanoid_alias(b))
}

/// The landmarks offered by default for `sk`, in bone order: humanoid
/// joints (by role names: hips, neck, head, shoulders, elbows, wrists,
/// hips/knees/ankles/toes, jaw) plus the head's tip; otherwise the roots,
/// every branch point and every chain end. Both bones of a mirror pair are
/// listed when either is.
pub fn default_landmarks(sk: &IrSkeleton) -> Vec<String> {
    let joints = Joints::of(sk);
    let mut chosen: BTreeSet<usize> = BTreeSet::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if humanoid_of(b).is_some_and(|h| HUMANOID_LANDMARKS.contains(&h.as_str())) {
            chosen.insert(i);
            if humanoid_of(b).as_deref() == Some("head") && joints.tail[i] >= sk.bones.len() {
                chosen.insert(joints.tail[i]);
            }
        }
    }
    if chosen.len() < 4 {
        chosen.clear();
        for (i, b) in sk.bones.iter().enumerate() {
            let kids = children_of(sk, i);
            if parent_of(sk, i).is_none() {
                chosen.insert(i);
            }
            if kids.len() >= 2 {
                chosen.insert(joints.tail[i]);
            }
            if kids.is_empty() && b.deform {
                chosen.insert(joints.tail[i]);
            }
        }
    }
    for (a, b) in mirror_pairs(sk) {
        if chosen.contains(&a) || chosen.contains(&b) {
            chosen.insert(a);
            chosen.insert(b);
        }
        let (ta, tb) = (joints.tail[a], joints.tail[b]);
        if ta >= sk.bones.len() && tb >= sk.bones.len() && (chosen.contains(&ta) || chosen.contains(&tb)) {
            chosen.insert(ta);
            chosen.insert(tb);
        }
    }
    chosen.into_iter().map(|j| joints.name(j).to_string()).collect()
}

/// Every joint name of `sk` (heads in bone order, then free tails) and its
/// rest world position: the choices for a landmark.
pub fn joint_positions(scene: &IrScene, skeleton: SkeletonId) -> Vec<(String, Vec3)> {
    let Some(sk) = scene.skeleton(skeleton) else { return Vec::new() };
    let w = ops::skeleton_world(scene, skeleton);
    let j = Joints::of(sk);
    j.names.iter().cloned().zip(j.pos.iter().map(|p| mat4_transform_point(&w, *p))).collect()
}

/// Horizontal facing of a skeleton from its feet (mean direction of the
/// last bones of chains ending in the lowest 15 % of its height), if clear.
pub fn estimate_forward(sk: &IrSkeleton) -> Option<Vec3> {
    let j = Joints::of(sk);
    let (lo, hi) = aabb_of(j.pos.iter().copied());
    let h = hi[1] - lo[1];
    if h <= 1e-9 {
        return None;
    }
    let mut sum = [0.0; 3];
    let mut n = 0;
    for (i, b) in sk.bones.iter().enumerate() {
        if !children_of(sk, i).is_empty() || !b.deform {
            continue;
        }
        let (head, tail) = (j.pos[i], j.pos[j.tail[i]]);
        if tail[1] - lo[1] > 0.15 * h {
            continue;
        }
        let d = sub(tail, head);
        let flat = [d[0], 0.0, d[2]];
        if length(flat) > 0.3 * length(d)
            && let Some(u) = normalize(flat)
        {
            sum = add(sum, u);
            n += 1;
        }
    }
    (n > 0).then(|| normalize(scale(sum, 1.0 / n as f64))).flatten().filter(|_| length(sum) / n as f64 > 0.5)
}

/// Target mesh ids: the requested ones, else every visible placed mesh with
/// triangles that is not skinned to `skeleton`.
fn target_meshes(scene: &IrScene, skeleton: SkeletonId, wanted: &[MeshId]) -> Result<Vec<MeshId>, AutoError> {
    if !wanted.is_empty() {
        let missing: Vec<MeshId> = wanted.iter().copied().filter(|id| scene.mesh(*id).is_none()).collect();
        if !missing.is_empty() {
            return Err(unsuitable(format!("target mesh id(s) {missing:?} are not in the scene")));
        }
        let mut ids = wanted.to_vec();
        ids.sort_unstable();
        ids.dedup();
        return Ok(ids);
    }
    let mut ids = BTreeSet::new();
    for inst in mesh_instances(scene) {
        let m = &scene.meshes[inst.mesh_index];
        if inst.hidden || inst.node.is_none() || m.indices.len() < 3 || m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton) {
            continue;
        }
        ids.insert(m.id);
    }
    if ids.is_empty() {
        return Err(AutoError::NoMesh);
    }
    Ok(ids.into_iter().collect())
}

/// Inside test that tolerates overlapping shells and multi-part meshes
/// (where ray parity fails): the point is enclosed when rays along the six
/// axes and the eight diagonals all hit the target.
fn inside(meshes: &[RayMesh<'_>], p: Vec3) -> bool {
    const DIRS: [Vec3; 14] = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [1.0, 1.0, 1.0],
        [1.0, 1.0, -1.0],
        [1.0, -1.0, 1.0],
        [1.0, -1.0, -1.0],
        [-1.0, 1.0, 1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [-1.0, -1.0, -1.0],
    ];
    DIRS.iter().all(|d| !ray_hits(meshes, p, *d).is_empty())
}

/// The volume-snapped point nearest along an axis from outside `p`.
fn project_inside(meshes: &[RayMesh<'_>], p: Vec3) -> Option<Vec3> {
    const AXES: [Vec3; 6] = [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]];
    let best = AXES.iter().filter_map(|d| ray_hits(meshes, p, *d).first().map(|t| (*t, *d))).min_by(|a, b| a.0.total_cmp(&b.0))?;
    volume_snap(meshes, p, best.1)
}

/// The affine Stage 1 map: `p -> t_anchor + s * (R (p - c) + c - s_anchor)`.
#[derive(Debug, Clone, Copy)]
struct Align {
    turn: Quat,
    pivot: Vec3,
    s: Vec3,
    from: Vec3,
    to: Vec3,
}

impl Align {
    fn point(&self, p: Vec3) -> Vec3 {
        add(self.to, mul(self.s, sub(add(quat_rotate(self.turn, sub(p, self.pivot)), self.pivot), self.from)))
    }

    fn vector(&self, v: Vec3) -> Vec3 {
        mul(self.s, quat_rotate(self.turn, v))
    }

    /// Mean scale (for distances).
    fn mean(&self) -> f64 {
        (self.s[0] * self.s[1] * self.s[2]).cbrt()
    }
}

fn base((lo, hi): Aabb) -> Vec3 {
    [0.5 * (lo[0] + hi[0]), lo[1], 0.5 * (lo[2] + hi[2])]
}

/// The skeleton a load command adds (the first `AddSkeleton` in it).
pub fn added_skeleton(cmd: &Cmd) -> Option<SkeletonId> {
    match cmd {
        Cmd::AddSkeleton { skeleton } => Some(skeleton.id),
        Cmd::Batch { cmds, .. } => cmds.iter().find_map(added_skeleton),
        _ => None,
    }
}

/// Apply `prefix` (normally `bw_project::load_skeleton`'s command) to a
/// working copy, fit the skeleton it adds, and return both as one undo
/// step: `Batch[prefix, fit]`.
pub fn fit_after(scene: &IrScene, prefix: Cmd, source: Option<Aabb>, opts: &FitOptions, limits: &Limits) -> Result<Fitted, AutoError> {
    let id = added_skeleton(&prefix).ok_or_else(|| unsuitable("the load command adds no skeleton"))?;
    let mut work = scene.clone();
    prefix.clone().apply(&mut work).map_err(cmd_err)?;
    let fitted = fit_skeleton(&work, id, source, opts, limits)?;
    Ok(Fitted { cmd: Cmd::Batch { label: FIT_LABEL.into(), cmds: vec![prefix, fitted.cmd] }, report: fitted.report })
}

/// Fit skeleton `skeleton` of `scene` to the target meshes. `source` is the
/// source-mesh box in skeleton space (from the skeleton file); `None` uses
/// the meshes skinned to the skeleton, else the bones. The skeleton must
/// not be bound: fitting moves the bind pose (fit a loaded copy instead).
pub fn fit_skeleton(scene: &IrScene, skeleton: SkeletonId, source: Option<Aabb>, opts: &FitOptions, limits: &Limits) -> Result<Fitted, AutoError> {
    limits.check()?;
    let sk = scene.skeleton(skeleton).ok_or_else(|| unsuitable(format!("skeleton {skeleton} is not in the scene")))?.clone();
    if sk.bones.is_empty() {
        return Err(unsuitable(format!("skeleton '{}' has no bones", sk.name)));
    }
    if let Some(m) = scene.meshes.iter().find(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton)) {
        return Err(unsuitable(format!(
            "skeleton '{}' is bound to mesh '{}'; fitting would move its bind pose. Fit a copy instead (Save skeleton, then Load skeleton > Fit to model)",
            sk.name, m.name
        )));
    }
    let parents: Vec<i32> = sk.bones.iter().map(|b| b.parent_index).collect();
    let order = ops::topo_order(&parents).ok_or_else(|| unsuitable(format!("skeleton '{}' has a parent cycle", sk.name)))?;
    let skel_world = ops::skeleton_world(scene, skeleton);
    let skel_inv = mat4_inverse(&skel_world).ok_or_else(|| unsuitable("the skeleton's node transform is not invertible"))?;
    let mut assumptions = Vec::new();
    let mut warnings = Vec::new();

    // Target geometry.
    let ids = target_meshes(scene, skeleton, &opts.meshes)?;
    let geometry = world_geometry(scene, Some(&ids), limits)?;
    if geometry.tris.is_empty() {
        return Err(AutoError::NoMesh);
    }
    let target_bounds = aabb_of(geometry.points.iter().copied());
    let targets: Vec<String> = scene.meshes.iter().filter(|m| ids.contains(&m.id)).map(|m| m.name.clone()).collect();
    let ray_meshes: Vec<RayMesh<'_>> = mesh_instances(scene)
        .into_iter()
        .filter(|i| ids.contains(&scene.meshes[i.mesh_index].id))
        .map(|i| RayMesh { model: i.model, positions: &scene.meshes[i.mesh_index].positions, indices: &scene.meshes[i.mesh_index].indices })
        .collect();

    // Source joints (world).
    let joints = Joints::of(&sk);
    let p0: Vec<Vec3> = joints.pos.iter().map(|p| mat4_transform_point(&skel_world, *p)).collect();

    // Source bounds (skeleton space -> world).
    let skinned: Vec<Vec3> = scene
        .meshes
        .iter()
        .filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton))
        .flat_map(|m| m.positions.iter().map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]))
        .collect();
    let (source_local, from) = match source {
        Some(b) if finite(b.0) && finite(b.1) => (b, SourceBoundsFrom::File),
        _ if !skinned.is_empty() => (aabb_of(skinned), SourceBoundsFrom::SkinnedMeshes),
        _ => {
            assumptions.push("the skeleton carries no source-mesh bounds (older file): its bones' extent is used, so the scale is approximate; place landmarks for an exact fit".to_string());
            (aabb_of(joints.pos.iter().copied()), SourceBoundsFrom::Bones)
        }
    };
    let source_world = transform_aabb(&skel_world, source_local);

    // Facing.
    let pivot = scale(add(source_world.0, source_world.1), 0.5);
    let (turn, turn_degrees) = match opts.forward {
        None => {
            assumptions.push("the target is assumed to face the same way as the source (set a forward direction to turn it)".to_string());
            (QUAT_IDENTITY, 0.0)
        }
        Some(f) => {
            let ft = normalize([f[0], 0.0, f[2]]).ok_or_else(|| unsuitable("forward must have a horizontal component"))?;
            let fs = match estimate_forward(&sk) {
                Some(v) => normalize(sub(mat4_transform_point(&skel_world, v), mat4_transform_point(&skel_world, [0.0; 3]))).unwrap_or(v),
                None => {
                    assumptions.push("the source forward could not be read from its feet; the template convention (-Z) is assumed".to_string());
                    [0.0, 0.0, -1.0]
                }
            };
            let fs = normalize([fs[0], 0.0, fs[2]]).unwrap_or([0.0, 0.0, -1.0]);
            let angle = cross(fs, ft)[1].atan2(dot(fs, ft));
            (quat_from_axis_angle(Y, angle), angle.to_degrees())
        }
    };
    let turned = aabb_of(corners(source_world).map(|c| add(quat_rotate(turn, sub(c, pivot)), pivot)));

    // Scale.
    let (es, et) = (extent(turned), extent(target_bounds));
    let dominant = (0..3).fold(0, |best, k| if es[k] > es[best] + 1e-12 { k } else { best });
    if es[dominant].is_nan() || es[dominant] <= 1e-12 {
        return Err(unsuitable(format!("skeleton '{}' has no extent to scale", sk.name)));
    }
    if et[dominant].is_nan() || et[dominant] <= 1e-12 {
        return Err(unsuitable("the target meshes have no extent along the skeleton's main axis"));
    }
    let uniform = et[dominant] / es[dominant];
    let s = match opts.scale {
        ScaleMode::Uniform => [uniform; 3],
        ScaleMode::PerAxis => std::array::from_fn(|k| if es[k] > 1e-6 * es[dominant] && et[k] > 1e-12 { et[k] / es[k] } else { uniform }),
    };
    if !s.iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err(unsuitable("the scale factor is not a positive finite number"));
    }
    let align = Align { turn, pivot, s, from: base(turned), to: base(target_bounds) };
    if !(0.1..=10.0).contains(&uniform) {
        warnings.push(format!("the skeleton is scaled by {uniform:.3}; check that the target is the model you meant"));
    }
    let (ns, nt) = (scale(es, 1.0 / es[dominant]), scale(et, 1.0 / et[dominant]));
    let off: Vec<String> = (0..3)
        .filter(|&k| ns[k] > 1e-6 && nt[k] > 1e-6 && (ns[k] / nt[k]).max(nt[k] / ns[k]) > PROPORTION_WARNING)
        .map(|k| ["X", "Y", "Z"][k].to_string())
        .collect();
    if !off.is_empty() {
        warnings.push(format!(
            "the target's proportions differ a lot from the source along {} (source {:.2} x {:.2} x {:.2}, target {:.2} x {:.2} x {:.2}); place landmarks or check the target (different body plan or leg count?)",
            off.join(", "),
            ns[0],
            ns[1],
            ns[2],
            nt[0],
            nt[1],
            nt[2]
        ));
    }
    let mut p: Vec<Vec3> = p0.iter().map(|q| align.point(*q)).collect();
    let size = length(et).max(1e-9);

    // Symmetry of the target.
    let sym = detect_symmetry_in(&geometry, &SymmetryOptions::default(), limits)?;
    let plane = (sym.plane.normal, sym.plane.offset);
    let symmetric = sym.confidence >= SYMMETRIC_CONFIDENCE && !sym.ambiguous;
    let pairs = mirror_pairs(&sk);
    let nb = sk.bones.len();
    let mut joint_pairs: Vec<(usize, usize)> = pairs.clone();
    for &(a, b) in &pairs {
        let (ta, tb) = (joints.tail[a], joints.tail[b]);
        if ta >= nb && tb >= nb {
            joint_pairs.push((ta, tb));
        }
    }

    // Landmarks.
    let mut placed: BTreeMap<usize, Vec3> = BTreeMap::new();
    for (name, q) in &opts.landmarks {
        let j = joints
            .find(&sk, name)
            .ok_or_else(|| unsuitable(format!("landmark '{name}' is not a bone of '{}' (use a bone name, or 'bone{TAIL_SUFFIX}' for its tail)", sk.name)))?;
        if !finite(*q) {
            return Err(unsuitable(format!("landmark '{name}' must be a finite position")));
        }
        if placed.insert(j, *q).is_some() {
            return Err(unsuitable(format!("landmark '{name}' names a joint that is already placed")));
        }
    }
    let user_placed: BTreeSet<usize> = placed.keys().copied().collect();
    let mut mirrored_landmarks = Vec::new();
    let mut straightened = 0usize;
    let mut violations = Vec::new();
    if !placed.is_empty() {
        if symmetric && opts.mirror {
            for &(a, b) in &joint_pairs {
                match (placed.get(&a).copied(), placed.get(&b).copied()) {
                    (Some(q), None) => {
                        placed.insert(b, reflect(q, plane));
                        mirrored_landmarks.push(joints.name(b).to_string());
                    }
                    (None, Some(q)) => {
                        placed.insert(a, reflect(q, plane));
                        mirrored_landmarks.push(joints.name(a).to_string());
                    }
                    (Some(qa), Some(qb)) if length(sub(reflect(qa, plane), qb)) > SYMMETRY_TOLERANCE * size => {
                        violations.push(format!("landmarks '{}' and '{}' are not mirror images", joints.name(a), joints.name(b)));
                    }
                    _ => {}
                }
            }
        }
        // Inverse-distance displacement: the template fitter, with one
        // landmark per placed joint at its Stage 1 position.
        let decls: Vec<LandmarkDecl> = placed.keys().map(|&j| LandmarkDecl { name: format!("j{j}"), pos: p[j], mirror: None, label: String::new() }).collect();
        let template = Template {
            format: bw_templates::FORMAT.into(),
            id: "fit".into(),
            name: "fit".into(),
            family: "fit".into(),
            description: String::new(),
            reference_size: 1.0,
            naming: Default::default(),
            selection_sets: false,
            parameters: Vec::new(),
            landmarks: decls,
            modules: Vec::new(),
            export: Default::default(),
        };
        let named: LandmarkPositions = placed.iter().map(|(j, q)| (format!("j{j}"), *q)).collect();
        let fit = Fit::new(&template, 1.0, &named, ([1.0, 0.0, 0.0], 0.0), &Frame::IDENTITY).map_err(|e| unsuitable(e.to_string()))?;
        for (j, q) in p.iter_mut().enumerate() {
            *q = match placed.get(&j) {
                Some(t) => *t,
                None => fit.displaced(*q, &[]),
            };
        }
        straightened = straighten(&sk, &joints, &p0, &mut p, &placed);
        if symmetric && opts.mirror {
            for &(a, b) in &joint_pairs {
                if placed.contains_key(&a) || placed.contains_key(&b) {
                    continue;
                }
                let m = scale(add(p[a], reflect(p[b], plane)), 0.5);
                p[a] = m;
                p[b] = reflect(m, plane);
            }
            let stage1: Vec<Vec3> = p0.iter().map(|q| align.point(*q)).collect();
            for (i, b) in sk.bones.iter().enumerate() {
                if !is_centre(b) {
                    continue;
                }
                for j in [i, joints.tail[i]] {
                    let d = dot(plane.0, stage1[j]) - plane.1;
                    if !placed.contains_key(&j) && d.abs() < 2.0 * SYMMETRY_TOLERANCE * size {
                        p[j] = sub(p[j], scale(plane.0, dot(plane.0, p[j]) - plane.1));
                    }
                }
            }
        }
    }

    // Volume.
    let snappable: Vec<usize> = (0..nb).filter(|&i| sk.bones[i].deform && parent_of(&sk, i).is_some() && sk.bones[i].role != BoneRole::Root).collect();
    let mut projected = Vec::new();
    if opts.snap_to_volume {
        for &i in &snappable {
            limits.check()?;
            if placed.contains_key(&i) || inside(&ray_meshes, p[i]) {
                continue;
            }
            if let Some(q) = project_inside(&ray_meshes, p[i]) {
                p[i] = q;
                projected.push(joints.name(i).to_string());
            }
        }
    }
    // Joints that coincided keep coinciding (an IK control on the wrist it
    // drives, chains starting at the same point); a placed member of the
    // group wins, else the first. Non-deform leaf tails keep their offset.
    let eps = 1e-6 * size.max(1.0);
    let mut group_of: Vec<usize> = (0..p0.len()).collect();
    for j in 0..p0.len() {
        if let Some(k) = (0..j).find(|&k| length(sub(p0[j], p0[k])) <= eps) {
            group_of[j] = group_of[k];
        }
    }
    let mut lead: BTreeMap<usize, usize> = BTreeMap::new();
    for (j, &g) in group_of.iter().enumerate() {
        let cur = *lead.entry(g).or_insert(j);
        if placed.contains_key(&j) && !placed.contains_key(&cur) {
            lead.insert(g, j);
        }
    }
    for j in 0..p0.len() {
        let l = lead[&group_of[j]];
        if l != j && !placed.contains_key(&j) {
            p[j] = p[l];
        }
    }
    for (i, b) in sk.bones.iter().enumerate() {
        let t = joints.tail[i];
        if !b.deform && t >= nb && !placed.contains_key(&t) && group_of[t] == t {
            p[t] = add(p[i], align.vector(sub(p0[t], p0[i])));
        }
    }
    let outside: Vec<String> =
        snappable.iter().filter(|&&i| !placed.contains_key(&i) && !inside(&ray_meshes, p[i])).map(|&i| joints.name(i).to_string()).collect();
    if symmetric {
        for &(a, b) in &pairs {
            if length(sub(p[a], reflect(p[b], plane))) > SYMMETRY_TOLERANCE * size {
                let v = format!("'{}' and '{}' are not mirror images on the target", sk.bones[a].name, sk.bones[b].name);
                if !violations.contains(&v) {
                    violations.push(v);
                }
            }
        }
    }

    // Commands: new frames parents first, in skeleton space.
    let q: Vec<Vec3> = p.iter().map(|w| mat4_transform_point(&skel_inv, *w)).collect();
    if !q.iter().all(|v| finite(*v)) {
        return Err(unsuitable("the fit produced a non-finite joint position"));
    }
    let old_world = sk.world_rest_matrices();
    let turn_local = {
        // The facing turn expressed in skeleton space.
        let r = Trs { t: [0.0; 3], r: turn, s: [1.0; 3] }.to_mat4();
        Trs::from_mat4(&mat4_mul(&skel_inv, &mat4_mul(&r, &skel_world))).0.r
    };
    let mut new_world: Vec<Mat4> = vec![IDENTITY; nb];
    let mut cmds = Vec::new();
    let mut scaled = Vec::new();
    let k = align.mean();
    for &i in &order {
        let b = &sk.bones[i];
        let (old, _) = Trs::from_mat4(&old_world[i]);
        let (h0, t0) = (joints.pos[i], joints.pos[joints.tail[i]]);
        let (h1, t1) = (q[i], q[joints.tail[i]]);
        let u = quat_rotate(turn_local, sub(t0, h0));
        let v = sub(t1, h1);
        let swing = match (normalize(u), normalize(v)) {
            (Some(a), Some(c)) if length(v) > 1e-9 * size => quat_from_to(a, c),
            _ => QUAT_IDENTITY,
        };
        let r = quat_mul(swing, quat_mul(turn_local, old.r));
        let w = Trs { t: h1, r, s: old.s }.to_mat4();
        new_world[i] = w;
        let local = match parent_of(&sk, i) {
            Some(pi) => mat4_mul(&mat4_inverse(&new_world[pi]).ok_or_else(|| unsuitable(format!("bone '{}' has a singular parent", b.name)))?, &w),
            None => w,
        };
        let (rest, shear) = Trs::from_mat4(&local);
        if shear > 1e-6 {
            warnings.push(format!("bone '{}': its frame needed shear under the fit; the closest transform was used", b.name));
        }
        if !rest.t.iter().chain(&rest.r).chain(&rest.s).all(|c| c.is_finite()) {
            return Err(unsuitable(format!("bone '{}' got a non-finite transform", b.name)));
        }
        cmds.push(Cmd::SetBoneLocals { skeleton, bone_id: b.id, rest_local: rest, bind_local: rest });
        let mut props = BoneProps::of(b);
        let sy = old.s[1].abs().max(1e-12);
        props.length = if length(v) > 1e-9 * size { length(v) / sy } else { b.length * k };
        if let Some(e) = props.envelope.as_mut() {
            (e.head_radius, e.tail_radius, e.falloff) = (e.head_radius * k, e.tail_radius * k, e.falloff * k);
            note_once(&mut scaled, "envelope radii");
        }
        for (key, field) in [(RIGID_JOINT_KEY, "pivot"), (RADIAL_KEY, "center")] {
            if let Some(val) = props.extensions.get_mut(key)
                && map_json_point(val, field, &|x| mat4_transform_point(&skel_inv, align.point(mat4_transform_point(&skel_world, x))))
            {
                note_once(&mut scaled, &format!("{key} {field}"));
            }
        }
        if props != BoneProps::of(b) {
            cmds.push(Cmd::SetBoneProps { skeleton, bone_id: b.id, props });
        }
    }

    // Constraints owned by the skeleton: points follow their bones, distances scale.
    let world_head = |i: usize, set: &[Vec3]| mat4_transform_point(&skel_world, set[i]);
    for c in scene.rig.constraints.iter().filter(|c| c.owner.skeleton == skeleton) {
        let Some(oi) = sk.index_of(c.owner.bone) else { continue };
        let (oh0, ot0) = (world_head(oi, &joints.pos), world_head(joints.tail[oi], &joints.pos));
        let (oh1, ot1) = (p[oi], p[joints.tail[oi]]);
        let about_head = |x: Vec3| add(oh1, align.vector(sub(x, oh0)));
        let about_tail = |x: Vec3| add(ot1, align.vector(sub(x, ot0)));
        let mut nc = c.clone();
        let point = |t: &mut Target, f: &dyn Fn(Vec3) -> Vec3| {
            if let Target::Point { position } = t {
                *position = f(*position);
                true
            } else {
                false
            }
        };
        let mut changed = false;
        match &mut nc.kind {
            ConstraintKind::TwoBoneIk { target, pole } => {
                changed |= point(target, &about_tail);
                if let Some(pl) = pole {
                    changed |= point(pl, &about_head);
                }
            }
            ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } => changed |= point(target, &about_tail),
            ConstraintKind::Aim { target, up_target, .. } => {
                changed |= point(target, &about_head);
                if let Some(u) = up_target {
                    changed |= point(u, &about_head);
                }
            }
            ConstraintKind::CopyTransform { source, .. } => changed |= point(source, &about_head),
            ConstraintKind::Distance { target, range } => {
                point(target, &about_head);
                *range = Range { min: range.min * k, max: range.max * k };
                changed = true;
            }
            ConstraintKind::Path { points, .. } => {
                for x in points.iter_mut() {
                    *x = about_head(*x);
                }
                changed = !points.is_empty();
            }
            ConstraintKind::Slider { limits: Some(r), .. } => {
                *r = Range { min: r.min * k, max: r.max * k };
                changed = true;
            }
            ConstraintKind::ChildOf { .. } => {
                warnings.push(format!("constraint '{}': child-of offsets were kept as saved; re-capture them if the parent space moved", c.name))
            }
            _ => {}
        }
        if changed {
            note_once(&mut scaled, &format!("constraint '{}'", c.name));
            cmds.push(Cmd::SetConstraint { constraint: nc });
        }
    }

    // Apply to a working copy: validates every command and measures.
    let mut work = scene.clone();
    for c in &cmds {
        c.clone().apply(&mut work).map_err(cmd_err)?;
    }
    let fitted = work.skeleton(skeleton).expect("still there");
    let fj = Joints::of(fitted);
    let landmark_error = user_placed.iter().map(|&j| length(sub(mat4_transform_point(&skel_world, fj.pos[j]), placed[&j]))).fold(0.0, f64::max);

    // Optional bind, same undo step.
    let mut bound = Vec::new();
    if opts.bind {
        for &id in &ids {
            limits.check()?;
            let settings = WeightSettings { mesh: Some(id), skeleton: Some(skeleton), ..WeightSettings::default() };
            let prop = propose_weights(&work, &settings, limits)?;
            warnings.extend(prop.warnings.iter().cloned());
            prop.cmd.clone().apply(&mut work).map_err(cmd_err)?;
            cmds.push(prop.cmd);
            bound.push(scene.mesh(id).map(|m| m.name.clone()).unwrap_or_default());
        }
    }
    warnings.extend(geometry.notes.iter().cloned());

    let report = FitReport {
        skeleton,
        skeleton_name: sk.name.clone(),
        targets,
        scale: s,
        scale_mode: opts.scale,
        turn_degrees,
        source_bounds: source_world,
        source_bounds_from: from,
        target_bounds,
        landmarks: opts.landmarks.keys().cloned().collect(),
        mirrored_landmarks,
        landmark_error,
        straightened,
        projected,
        outside,
        symmetric,
        symmetry_plane: symmetric.then_some(plane),
        symmetry_confidence: sym.confidence,
        symmetry_violations: violations,
        scaled,
        bound,
        assumptions,
        warnings,
    };
    Ok(Fitted { cmd: Cmd::Batch { label: FIT_LABEL.into(), cmds }, report })
}

fn note_once(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// Replace the `[x, y, z]` point `field` of an extension object.
fn map_json_point(v: &mut serde_json::Value, field: &str, f: &dyn Fn(Vec3) -> Vec3) -> bool {
    let Some(arr) = v.get_mut(field).and_then(|a| a.as_array_mut()) else { return false };
    let xs: Vec<f64> = arr.iter().filter_map(serde_json::Value::as_f64).collect();
    let [x, y, z] = xs[..] else { return false };
    let q = f([x, y, z]);
    if !finite(q) {
        return false;
    }
    *arr = q.iter().map(|c| serde_json::json!(c)).collect();
    true
}

/// Put interior joints of straight chains back on the line between their
/// anchors (chain ends and placed joints) at their original length ratios.
/// Returns how many joints moved.
fn straighten(sk: &IrSkeleton, joints: &Joints, p0: &[Vec3], p: &mut [Vec3], placed: &BTreeMap<usize, Vec3>) -> usize {
    let nb = sk.bones.len();
    let mut moved = 0;
    // Chains: start at bones whose parent does not continue into them.
    let continues = |i: usize| parent_of(sk, i).is_some_and(|pi| joints.tail[pi] == i && children_of(sk, pi).len() == 1);
    for start in 0..nb {
        if continues(start) {
            continue;
        }
        let mut chain = vec![start];
        let mut cur = start;
        loop {
            let kids = children_of(sk, cur);
            if kids.len() == 1 && joints.tail[cur] == kids[0] {
                cur = kids[0];
                chain.push(cur);
            } else {
                break;
            }
        }
        if chain.len() < 2 {
            continue;
        }
        let mut pts: Vec<usize> = chain.clone();
        pts.push(joints.tail[*chain.last().expect("non-empty")]);
        let mut anchors: Vec<usize> = vec![0];
        anchors.extend((1..pts.len() - 1).filter(|&k| placed.contains_key(&pts[k])));
        anchors.push(pts.len() - 1);
        for w in anchors.windows(2) {
            let (a, b) = (w[0], w[1]);
            if b - a < 2 {
                continue;
            }
            let seg: Vec<Vec3> = pts[a..=b].iter().map(|&j| p0[j]).collect();
            let total: f64 = seg.windows(2).map(|x| length(sub(x[1], x[0]))).sum();
            let chord = sub(seg[seg.len() - 1], seg[0]);
            let Some(dir) = normalize(chord) else { continue };
            let straight = seg.iter().all(|x| {
                let r = sub(*x, seg[0]);
                length(sub(r, scale(dir, dot(r, dir)))) <= 1e-4 * total.max(1e-12)
            });
            if !straight || total <= 1e-12 {
                continue;
            }
            let (pa, pb) = (p[pts[a]], p[pts[b]]);
            let mut run = 0.0;
            for k in a + 1..b {
                run += length(sub(p0[pts[k]], p0[pts[k - 1]]));
                let target = add(pa, scale(sub(pb, pa), run / total));
                if length(sub(target, p[pts[k]])) > 1e-12 {
                    moved += 1;
                }
                p[pts[k]] = target;
            }
        }
    }
    moved
}
