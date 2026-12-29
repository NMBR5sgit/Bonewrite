//! Place on grid (ADR-0067): move the whole scene so the drawn rest pose
//! stands on the ground plane (min y = 0) and, optionally, is centred on
//! the origin in x/z. One undoable command; nothing is changed silently.
//!
//! Bounds are those of what the viewport draws at rest: visible mesh nodes
//! with their meshes deformed by the rest pose (default morph weights), and
//! every non-hidden bone with zero-length bones drawn as a
//! [`BONE_STUB_LENGTH`] stub. Placement uses the mesh bounds; a scene with
//! no drawn mesh uses the bone bounds.
//!
//! What moves, by offset `d` (world space):
//!
//! * root nodes (no parent, or a parent that does not exist): `local.t += d`.
//!   Everything under them moves with them, including skeletons a node
//!   carries (skeleton space is that node's world) and skinned meshes.
//! * skeletons no node carries (drawn at the origin, e.g. a generated
//!   template): `rest_local.t` and `bind_local.t` of their root bones, the
//!   translation keys of those root bones and the skeleton-space points of
//!   their bones' `bonewrite:rigid_joint` pivot and `bonewrite:radial`
//!   centre. A mesh skinned to such a skeleton is refused (its bind pose is
//!   locked and the mesh is not drawn).
//! * translation keys of root nodes (values only; cubic tangents are
//!   rates and stay).
//! * world-space constraint data: `Target::Point` positions anywhere in a
//!   constraint and `Path` points.
//! * the symmetry plane, when no skeleton is carried by a node and the
//!   plane is not the untouched default (see [`place_on_grid`]).
//!
//! Everything else is translation-invariant (vertex positions are node or
//! skeleton space, inverse binds, bone-local data, rest-relative channels)
//! or cannot be interpreted and is listed in the notes.

use std::collections::{BTreeSet, HashMap};

use bw_ir::{AnimPath, AnimTarget, ConstraintKind, IrAnimChannel, IrScene, NodeId, SymmetrySettings, Target};
use bw_math::{Mat4, Trs, Vec3, add, dot, mat4_mul, mat4_transform_point, normalize};
use bw_rig_engine::{ClipSample, Deformed, ScenePose, deform_mesh, node_world_matrices, skeleton_node_world};

use crate::command::{BoneProps, Cmd, CmdError};
use crate::rig_tools::{RADIAL_KEY, ToolOutput};

/// Undo label of the placement command.
pub const PLACE_LABEL: &str = "Place on grid";
/// Drawn length of a zero-length bone (viewport and bounds).
pub const BONE_STUB_LENGTH: f64 = 0.05;
/// Bone extension of rigid-part joints; `pivot` is skeleton space.
pub const RIGID_JOINT_KEY: &str = "bonewrite:rigid_joint";
/// Scene extension keeping animation channels an importer could not map.
pub const LEGACY_ANIMATION_KEY: &str = "bonewrite:legacy_animation_channels";

/// Scene extension keys (prefixes) the built-in adapters write that hold no
/// world positions: file metadata, material properties, VRM data (which is
/// bone-relative). Other keys are listed in the notes.
const POSITION_FREE_KEYS: [&str; 6] = ["gltf:asset", "gltf:scene", "fbx:source", "fbx:material:", "3mf:metadata", "vrm"];

/// Axis-aligned box: (min, max).
pub type Aabb = (Vec3, Vec3);

fn e(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

/// `hidden[i]`: node i or one of its ancestors is not visible.
pub fn hidden_nodes(scene: &IrScene) -> Vec<bool> {
    let index: HashMap<NodeId, usize> = scene.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut memo: Vec<Option<bool>> = vec![None; scene.nodes.len()];
    for start in 0..scene.nodes.len() {
        let mut chain = Vec::new();
        let mut cur = Some(start);
        let mut result = false;
        while let Some(i) = cur {
            if let Some(h) = memo[i] {
                result = h;
                break;
            }
            if chain.contains(&i) {
                break; // invalid cycle: treat the rest as visible
            }
            chain.push(i);
            if !scene.nodes[i].visible {
                result = true;
                break;
            }
            cur = scene.nodes[i].parent.and_then(|p| index.get(&p).copied());
        }
        for i in chain {
            memo[i] = Some(result);
        }
    }
    memo.into_iter().map(|h| h.unwrap_or(false)).collect()
}

/// World-space points of everything drawn: mesh vertices of visible mesh
/// nodes and bone heads and tails.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrawnPoints {
    pub meshes: Vec<Vec3>,
    pub bones: Vec<Vec3>,
}

/// [`DrawnPoints`] of the rest pose (`sample` = `None`) or of a sampled clip
/// (its bone pose, node locals and morph weights), as the viewport draws it.
pub fn drawn_points(scene: &IrScene, sample: Option<&ClipSample>) -> DrawnPoints {
    let rest;
    let pose = match sample {
        Some(s) => &s.pose,
        None => {
            rest = ScenePose::rest(scene);
            &rest
        }
    };
    let worlds = match sample.map(|s| &s.nodes).filter(|l| l.len() == scene.nodes.len()) {
        Some(locals) => {
            let nodes =
                IrScene { nodes: scene.nodes.iter().zip(locals).map(|(n, l)| bw_ir::IrNode { local: *l, ..n.clone() }).collect(), ..IrScene::default() };
            node_world_matrices(&nodes)
        }
        None => node_world_matrices(scene),
    };
    let hidden = hidden_nodes(scene);
    let mut out = DrawnPoints::default();
    let mut deformed: Vec<Option<Deformed>> = vec![None; scene.meshes.len()];
    for (i, n) in scene.nodes.iter().enumerate() {
        if hidden[i] {
            continue;
        }
        let Some(m) = n.mesh.and_then(|id| scene.meshes.iter().position(|m| m.id == id)) else { continue };
        let d = deformed[m].get_or_insert_with(|| {
            let mut d = Deformed::default();
            let w = sample.and_then(|s| s.morph_weights.get(m)).and_then(|w| w.as_deref());
            if deform_mesh(scene, m, pose, w, None, &mut d).is_none() {
                d.positions.clone_from(&d.morphed);
            }
            d
        });
        out.meshes.extend(d.positions.iter().map(|p| mat4_transform_point(&worlds[i], p.map(f64::from))));
    }
    for (s, sk) in scene.skeletons.iter().enumerate() {
        let parent = skeleton_node_world(scene, s, &worlds);
        let bw = match pose.skeletons.get(s) {
            Some(p) => p.world(sk),
            None => sk.world_rest_matrices(),
        };
        for (bone, m) in sk.bones.iter().zip(&bw) {
            if bone.display.hidden {
                continue;
            }
            let w: Mat4 = mat4_mul(&parent, m);
            let len = if bone.length > 1e-9 { bone.length } else { BONE_STUB_LENGTH };
            out.bones.push(mat4_transform_point(&w, [0.0; 3]));
            out.bones.push(mat4_transform_point(&w, [0.0, len, 0.0]));
        }
    }
    out
}

fn aabb(points: &[Vec3]) -> Option<Aabb> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in points.iter().filter(|p| p.iter().all(|v| v.is_finite())) {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo[0] <= hi[0]).then_some((lo, hi))
}

fn union(a: Option<Aabb>, b: Option<Aabb>) -> Option<Aabb> {
    match (a, b) {
        (Some((alo, ahi)), Some((blo, bhi))) => Some((std::array::from_fn(|k| alo[k].min(blo[k])), std::array::from_fn(|k| ahi[k].max(bhi[k])))),
        (a, None) => a,
        (None, b) => b,
    }
}

/// Bounds of the drawn rest pose, meshes and bones apart.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DrawnBounds {
    pub meshes: Option<Aabb>,
    pub bones: Option<Aabb>,
}

impl DrawnBounds {
    /// Everything drawn (what the camera frames).
    pub fn union(&self) -> Option<Aabb> {
        union(self.meshes, self.bones)
    }
    /// What placement grounds and centres: the meshes, else the bones.
    pub fn placement(&self) -> Option<Aabb> {
        self.meshes.or(self.bones)
    }
}

/// Bounds of the rest pose as the viewport draws it.
pub fn drawn_bounds(scene: &IrScene) -> DrawnBounds {
    let p = drawn_points(scene, None);
    DrawnBounds { meshes: aabb(&p.meshes), bones: aabb(&p.bones) }
}

/// Ground only, or ground and centre in x/z (the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceOptions {
    pub center: bool,
}

impl PlaceOptions {
    pub const GROUND: Self = Self { center: false };
    pub const GROUND_AND_CENTER: Self = Self { center: true };
}

impl Default for PlaceOptions {
    fn default() -> Self {
        Self::GROUND_AND_CENTER
    }
}

/// The world offset that puts `b` on the grid.
pub fn placement_offset(b: &Aabb, opts: PlaceOptions) -> Vec3 {
    let (lo, hi) = b;
    let c = |k: usize| if opts.center { -(lo[k] + hi[k]) * 0.5 } else { 0.0 };
    // `0.0 - x` keeps a zero offset +0.0 rather than -0.0.
    [c(0) + 0.0, 0.0 - lo[1], c(2) + 0.0]
}

/// Result of [`place_on_grid`].
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    /// One `Batch` labelled [`PLACE_LABEL`]; empty when nothing moves.
    pub output: ToolOutput,
    /// World offset applied to everything.
    pub offset: Vec3,
}

impl Placed {
    /// Already on the grid: there is nothing to apply.
    pub fn is_noop(&self) -> bool {
        matches!(&self.output.cmd, Cmd::Batch { cmds, .. } if cmds.is_empty())
    }
}

/// Ground (and centre) the scene: [`offset_scene`] by the offset of its
/// drawn rest bounds. `PLACE_EMPTY` when nothing is drawn.
pub fn place_on_grid(scene: &IrScene, opts: PlaceOptions) -> Result<Placed, CmdError> {
    let b = drawn_bounds(scene).placement().ok_or_else(|| e("PLACE_EMPTY", "nothing is drawn: the scene has no visible mesh or bone to place"))?;
    let offset = placement_offset(&b, opts);
    Ok(Placed { output: offset_scene(scene, offset)?, offset })
}

fn is_root_bone(sk: &bw_ir::IrSkeleton, i: usize) -> bool {
    usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < i).is_none()
}

/// Root nodes, or `PLACE_NODE_CYCLE` when the node parents loop.
fn root_nodes(scene: &IrScene) -> Result<Vec<usize>, CmdError> {
    let index: HashMap<NodeId, usize> = scene.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let parent = |i: usize| scene.nodes[i].parent.and_then(|p| index.get(&p).copied());
    for start in 0..scene.nodes.len() {
        let (mut cur, mut steps) = (start, 0);
        while let Some(p) = parent(cur) {
            steps += 1;
            if steps > scene.nodes.len() {
                return Err(e("PLACE_NODE_CYCLE", format!("node '{}' is its own ancestor; fix the node hierarchy first", scene.nodes[start].name)));
            }
            cur = p;
        }
    }
    Ok((0..scene.nodes.len()).filter(|&i| parent(i).is_none()).collect())
}

/// Add `d` to every key value of a translation channel (the value group
/// only for cubic splines). `false` when the channel is unreadable.
fn shift_channel(ch: &mut IrAnimChannel, d: Vec3) -> bool {
    if ch.path != AnimPath::Translation || ch.problem().is_some() {
        return false;
    }
    let g = ch.interpolation.groups();
    let mid = if g == 3 { 1 } else { 0 };
    for k in 0..ch.times.len() {
        let at = (k * g + mid) * 3;
        for (i, v) in ch.values[at..at + 3].iter_mut().enumerate() {
            *v = (f64::from(*v) + d[i]) as f32;
        }
    }
    true
}

fn shift_target(t: &mut Target, d: Vec3) -> bool {
    match t {
        Target::Point { position } => {
            *position = add(*position, d);
            true
        }
        Target::Bone { .. } | Target::Node { .. } => false,
    }
}

/// Shift the world-space data of a constraint; `true` when anything changed.
fn shift_constraint(kind: &mut ConstraintKind, d: Vec3) -> bool {
    let mut changed = false;
    let mut t = |t: &mut Target| changed |= shift_target(t, d);
    match kind {
        ConstraintKind::TwoBoneIk { target, pole } => {
            t(target);
            pole.as_mut().map(&mut t);
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => t(target),
        ConstraintKind::EyeLookAt { target, .. } => t(target),
        ConstraintKind::Aim { target, up_target, .. } => {
            t(target);
            up_target.as_mut().map(&mut t);
        }
        ConstraintKind::CopyTransform { source, .. } => t(source),
        // Offsets are relative to the space, which moves with the owner.
        ConstraintKind::ChildOf { spaces, .. } => spaces.iter_mut().for_each(t),
        ConstraintKind::Path { points, .. } => {
            for p in points.iter_mut() {
                *p = add(*p, d);
            }
            changed |= !points.is_empty();
        }
        ConstraintKind::LimitRotation { .. }
        | ConstraintKind::Hinge { .. }
        | ConstraintKind::Ball { .. }
        | ConstraintKind::Slider { .. }
        | ConstraintKind::Fixed
        | ConstraintKind::Spring { .. }
        | ConstraintKind::Driver { .. } => {}
    }
    changed
}

fn shift_json_point(v: &mut serde_json::Value, key: &str, d: Vec3) -> bool {
    let Some(arr) = v.get_mut(key).and_then(|p| p.as_array_mut()) else { return false };
    let Some(p) = (arr.len() == 3).then(|| arr.iter().map(serde_json::Value::as_f64).collect::<Option<Vec<f64>>>()).flatten() else { return false };
    *arr = (0..3).map(|k| serde_json::json!(p[k] + d[k])).collect();
    true
}

fn fmt_v(v: Vec3) -> String {
    format!("({:.4}, {:.4}, {:.4})", v[0], v[1], v[2])
}

/// Move the whole scene by world offset `d` as one undoable command (see
/// the module docs for what moves). Refuses with `PLACE_NODE_CYCLE` or
/// `PLACE_UNSHOWN_SKIN`, or `PLACE_OFFSET_INVALID` for a non-finite `d`.
pub fn offset_scene(scene: &IrScene, d: Vec3) -> Result<ToolOutput, CmdError> {
    if !d.iter().all(|v| v.is_finite()) {
        return Err(e("PLACE_OFFSET_INVALID", format!("offset {d:?} is not finite")));
    }
    let mut cmds = Vec::new();
    let mut notes = Vec::new();
    if d.iter().all(|v| v.abs() < 1e-12) {
        return Ok(ToolOutput { cmd: Cmd::Batch { label: PLACE_LABEL.into(), cmds }, created: Vec::new(), notes });
    }
    let roots = root_nodes(scene)?;
    // Carried: some node references the skeleton (directly or through a
    // skinned mesh). Orphans are drawn at the origin.
    let carried: Vec<bool> = (0..scene.skeletons.len())
        .map(|s| {
            let id = scene.skeletons[s].id;
            scene
                .nodes
                .iter()
                .any(|n| n.skeleton == Some(id) || n.mesh.and_then(|m| scene.mesh(m)).and_then(|m| m.skin.as_ref()).is_some_and(|k| k.skeleton == id))
        })
        .collect();
    for m in &scene.meshes {
        if let Some(skin) = &m.skin
            && let Some(s) = scene.skeletons.iter().position(|k| k.id == skin.skeleton)
            && !carried[s]
        {
            return Err(e(
                "PLACE_UNSHOWN_SKIN",
                format!(
                    "mesh '{}' is skinned to skeleton '{}', but no node shows the mesh, so it cannot be moved with its skeleton; add the mesh to the scene or remove its skin first",
                    m.name, scene.skeletons[s].name
                ),
            ));
        }
    }

    // 1. Root nodes.
    for &i in &roots {
        let n = &scene.nodes[i];
        cmds.push(Cmd::SetNodeTransform { id: n.id, local: Trs { t: add(n.local.t, d), ..n.local } });
    }
    // 2. Skeletons no node carries: their root bones and skeleton-space points.
    for sk in scene.skeletons.iter().zip(&carried).filter(|(_, c)| !**c).map(|(sk, _)| sk) {
        for (i, b) in sk.bones.iter().enumerate() {
            if is_root_bone(sk, i) {
                cmds.push(Cmd::SetBoneLocals {
                    skeleton: sk.id,
                    bone_id: b.id,
                    rest_local: Trs { t: add(b.rest_local.t, d), ..b.rest_local },
                    bind_local: Trs { t: add(b.bind_local.t, d), ..b.bind_local },
                });
            }
            let mut props = BoneProps::of(b);
            let mut changed = false;
            if let Some(v) = props.extensions.get_mut(RIGID_JOINT_KEY) {
                changed |= shift_json_point(v, "pivot", d);
            }
            if let Some(v) = props.extensions.get_mut(RADIAL_KEY) {
                changed |= shift_json_point(v, "center", d);
            }
            if changed {
                cmds.push(Cmd::SetBoneProps { skeleton: sk.id, bone_id: b.id, props });
            }
        }
    }
    // 3. Clips: translation keys of root nodes and of orphan root bones.
    let root_ids: BTreeSet<NodeId> = roots.iter().map(|&i| scene.nodes[i].id).collect();
    let orphan_root = |skeleton: bw_ir::SkeletonId, bone_id: u32| {
        scene.skeletons.iter().enumerate().any(|(s, sk)| sk.id == skeleton && !carried[s] && sk.index_of(bone_id).is_some_and(|i| is_root_bone(sk, i)))
    };
    let mut clip_names: HashMap<&str, usize> = HashMap::new();
    for c in &scene.animations {
        *clip_names.entry(c.name.as_str()).or_default() += 1;
    }
    for clip in &scene.animations {
        let mut new = clip.clone();
        let mut changed = false;
        for ch in &mut new.channels {
            let moves = match ch.target {
                AnimTarget::Node { node } => root_ids.contains(&node),
                AnimTarget::Bone { skeleton, bone_id } => orphan_root(skeleton, bone_id),
                AnimTarget::Morph { .. } => false,
            };
            if !moves || ch.path != AnimPath::Translation {
                continue;
            }
            if shift_channel(ch, d) {
                changed = true;
            } else {
                notes.push(format!("clip '{}': a root translation channel is unreadable ({}) and was left as is", clip.name, ch.problem().unwrap_or_default()));
            }
        }
        if changed {
            if clip_names[clip.name.as_str()] > 1 {
                return Err(e("PLACE_CLIP_NAME_DUPLICATE", format!("two clips are named '{}'; rename one so its root keys can be moved", clip.name)));
            }
            cmds.push(Cmd::SetClip { name: clip.name.clone(), clip: Some(new), index: None });
        }
    }
    // 4. World-space constraint data.
    for c in &scene.rig.constraints {
        let mut new = c.clone();
        if shift_constraint(&mut new.kind, d) {
            cmds.push(Cmd::SetConstraint { constraint: new });
        }
    }
    if !scene.rig.opaque_constraints.is_empty() {
        notes.push(format!(
            "{} constraint record(s) this build cannot read were kept as they are; any world positions in them did not move",
            scene.rig.opaque_constraints.len()
        ));
    }
    // 5. Symmetry plane.
    let sym = &scene.rig.symmetry;
    let along = normalize(sym.normal).map_or(0.0, |n| dot(n, d));
    if along.abs() > 1e-12 && *sym != SymmetrySettings::default() {
        let any_carried = carried.iter().any(|c| *c);
        let any_orphan = carried.iter().any(|c| !*c);
        if !any_carried {
            cmds.push(Cmd::SetSymmetry { settings: SymmetrySettings { offset: sym.offset + along, ..sym.clone() } });
        } else if any_orphan {
            notes.push(format!(
                "the symmetry plane stays in the space of the skeletons under nodes; for skeletons not under a node it is now {along:.4} off along its normal"
            ));
        }
    }
    // 6. Scene extensions are kept; say which ones could hold positions.
    if scene.extensions.data.contains_key(LEGACY_ANIMATION_KEY) {
        notes.push(format!("{LEGACY_ANIMATION_KEY} keeps animation channels Bonewrite cannot read; their root keys did not move"));
    }
    let foreign: Vec<&str> = scene
        .extensions
        .data
        .keys()
        .map(String::as_str)
        .filter(|k| !k.starts_with("bonewrite:") && !POSITION_FREE_KEYS.iter().any(|p| k.starts_with(p)))
        .collect();
    if !foreign.is_empty() {
        notes.push(format!("scene extension data kept as is (Bonewrite does not read positions in it): {}", foreign.join(", ")));
    }
    notes.insert(0, format!("moved everything by {} m", fmt_v(d)));
    Ok(ToolOutput { cmd: Cmd::Batch { label: PLACE_LABEL.into(), cmds }, created: Vec::new(), notes })
}

/// How far a scene sits from the grid (see [`off_grid`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffGrid {
    /// `-min y`: positive when the model reaches below the grid (it has to
    /// move up this much), negative when it floats above it.
    pub below: f64,
    /// Horizontal distance of the bounds centre from the origin.
    pub from_center: f64,
    pub off_ground: bool,
    pub off_center: bool,
}

/// Distances under this are never "off the grid" (metres).
pub const OFF_GRID_MIN: f64 = 0.05;
/// Off the ground: `|min y| > max(OFF_GRID_MIN, OFF_GROUND_FRACTION × height)`.
pub const OFF_GROUND_FRACTION: f64 = 0.05;

/// Whether bounds `b` are clearly off the grid. Off the ground when
/// `|min y| > max(0.05 m, 5 % of the height)`; off centre when the x/z
/// centre is further from the origin than `max(0.05 m, the larger of the
/// x and z extents)`, i.e. the origin is well outside the footprint. `None`
/// when neither holds.
pub fn off_grid(b: &Aabb) -> Option<OffGrid> {
    let (lo, hi) = b;
    let height = hi[1] - lo[1];
    let (cx, cz) = ((lo[0] + hi[0]) * 0.5, (lo[2] + hi[2]) * 0.5);
    let from_center = cx.hypot(cz);
    let off_ground = lo[1].abs() > OFF_GRID_MIN.max(OFF_GROUND_FRACTION * height);
    let off_center = from_center > OFF_GRID_MIN.max((hi[0] - lo[0]).max(hi[2] - lo[2]));
    (off_ground || off_center).then_some(OffGrid { below: -lo[1], from_center, off_ground, off_center })
}

/// A distance for people: "150 m", "2.5 m", "0.08 m".
pub fn fmt_distance(m: f64) -> String {
    let a = m.abs();
    if a >= 10.0 {
        format!("{a:.0} m")
    } else if a >= 1.0 {
        format!("{a:.1} m")
    } else {
        format!("{a:.2} m")
    }
}

impl OffGrid {
    /// "This model sits 150 m below the grid." and the like.
    pub fn message(&self) -> String {
        let ground = if self.below > 0.0 {
            format!("sits {} below the grid", fmt_distance(self.below))
        } else {
            format!("floats {} above the grid", fmt_distance(self.below))
        };
        let center = format!("{} from the grid centre", fmt_distance(self.from_center));
        match (self.off_ground, self.off_center) {
            (true, true) => format!("This model {ground}, {center}."),
            (true, false) => format!("This model {ground}."),
            _ => format!("This model sits {center}."),
        }
    }
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
