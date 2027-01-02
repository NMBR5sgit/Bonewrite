//! Format-free bone construction tools (spec §6.2.3, ADR-0018).
//!
//! Every tool reads the scene and returns a [`ToolOutput`] whose `cmd`
//! (normally a `Batch`) goes through the history, so each tool is one undo
//! step. Nothing here mutates the caller's scene.
//!
//! Positions are skeleton space (canonical +Y up, metres). A bone's head is
//! the origin of its rest world matrix; its tail is `length` along local +Y.
//!
//! Multi-step tools work on a skeleton-only scratch copy so later steps see
//! the effect of earlier ones. The recorded commands are exactly the ones
//! applied to the scratch, in order. While no skin is bound to the
//! skeleton, edits keep `bind_local == rest_local`. Once a skin is bound,
//! the bind pose is left alone (rebinding is a skinning operation).

use std::collections::BTreeMap;

use bw_ir::{BoneKey, BoneSide, Channel, ConstraintKind, DriverSource, IrBone, IrConstraint, IrScene, IrSkeleton, Range, SelectionSet, SkeletonId, Target};
use bw_math::{
    IDENTITY, Mat4, Quat, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_conj, quat_from_axis_angle, quat_from_to,
    quat_mul, quat_rotate, scale, sub,
};

use crate::command::{BoneProps, Cmd, CmdError};
use crate::ops;

/// Result of a tool: one undoable command plus what the UI should show.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub cmd: Cmd,
    /// Bones created, in creation order.
    pub created: Vec<u32>,
    /// Approximations and skipped items the user should know about.
    pub notes: Vec<String>,
}

/// Extension key marking a radial-array copy (see [`radial_array`]).
pub const RADIAL_KEY: &str = "bonewrite:radial";

fn e(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

const Y: Vec3 = [0.0, 1.0, 0.0];

pub fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

pub fn tail_of(m: &Mat4, length: f64) -> Vec3 {
    mat4_transform_point(m, [0.0, length, 0.0])
}

fn translation(p: Vec3) -> Mat4 {
    Trs { t: p, ..Trs::IDENTITY }.to_mat4()
}

fn rot_of(m: &Mat4) -> Quat {
    Trs::from_mat4(m).0.r
}

fn column(m: &Mat4, c: usize) -> Vec3 {
    [m[4 * c], m[4 * c + 1], m[4 * c + 2]]
}

/// `w` rotated by `q` about the point `pivot`.
fn rotate_about(w: &Mat4, q: Quat, pivot: Vec3) -> Mat4 {
    let r = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
    mat4_mul(&translation(pivot), &mat4_mul(&r, &mat4_mul(&translation(scale(pivot, -1.0)), w)))
}

/// Bone-local length that spans world distance `dist` along `w`'s +Y.
fn local_length(w: &Mat4, dist: f64) -> f64 {
    let s = length(column(w, 1));
    if s > 1e-12 { dist / s } else { dist }
}

/// World frame for a bone from `head` to `tail` with `roll` radians about
/// the bone axis (0 = the minimal rotation from +Y). Returns the matrix and
/// the length.
pub fn bone_frame(head: Vec3, tail: Vec3, roll: f64) -> Result<(Mat4, f64), CmdError> {
    let d = sub(tail, head);
    let len = length(d);
    if !(len > 1e-9 && len.is_finite() && head.iter().all(|v| v.is_finite())) {
        return Err(e("BONE_ZERO_LENGTH", "head and tail must be distinct finite points"));
    }
    let r = quat_mul(quat_from_to(Y, d), quat_from_axis_angle(Y, roll));
    Ok((Trs { t: head, r, s: [1.0; 3] }.to_mat4(), len))
}

/// `"spine_01"` → `"spine_02"` (keeps zero padding); otherwise appends `_01`.
pub fn next_in_sequence(name: &str) -> String {
    let digits = name.chars().rev().take_while(|c| c.is_ascii_digit()).count();
    let (stem, num) = name.split_at(name.len() - digits);
    match num.parse::<u64>().ok().and_then(|n| n.checked_add(1)) {
        Some(n) => format!("{stem}{n:0width$}", width = digits),
        None => format!("{name}_01"),
    }
}

fn swap_case_like(found: &str, left: bool) -> &'static str {
    match (found.chars().all(|c| c.is_ascii_uppercase()), found.starts_with(|c: char| c.is_ascii_uppercase()), left) {
        (true, _, true) => "RIGHT",
        (true, _, false) => "LEFT",
        (false, true, true) => "Right",
        (false, true, false) => "Left",
        (false, false, true) => "right",
        (false, false, false) => "left",
    }
}

/// The opposite-side name under the naming rules of spec §6.2.3:
/// `.L/.R`, `_l/_r`, `-L/-R` suffixes, `L_`/`R_` prefixes and the words
/// `Left`/`Right` (any case; lowercase only at a word start). `None` when
/// the name carries no side.
pub fn mirror_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    let flip = |c: u8| match c {
        b'L' => Some('R'),
        b'R' => Some('L'),
        b'l' => Some('r'),
        b'r' => Some('l'),
        _ => None,
    };
    let sep = |c: u8| matches!(c, b'.' | b'_' | b'-' | b' ');
    if b.len() >= 2 && sep(b[b.len() - 2])
        && let Some(f) = flip(b[b.len() - 1])
    {
        return Some(format!("{}{f}", &name[..name.len() - 1]));
    }
    if b.len() >= 2 && sep(b[1])
        && let Some(f) = flip(b[0])
    {
        return Some(format!("{f}{}", &name[1..]));
    }
    for word in ["LEFT", "RIGHT", "Left", "Right", "left", "right"] {
        let mut from = 0;
        while let Some(pos) = name[from..].find(word).map(|p| p + from) {
            let lower = word.starts_with(|c: char| c.is_ascii_lowercase());
            let at_start = pos == 0 || !name[..pos].ends_with(|c: char| c.is_ascii_alphabetic());
            if !lower || at_start {
                let rep = swap_case_like(word, word.eq_ignore_ascii_case("left"));
                return Some(format!("{}{rep}{}", &name[..pos], &name[pos + word.len()..]));
            }
            from = pos + word.len();
        }
    }
    None
}

fn opposite(side: BoneSide) -> BoneSide {
    match side {
        BoneSide::Left => BoneSide::Right,
        BoneSide::Right => BoneSide::Left,
        s => s,
    }
}

/// How a duplicated structure is placed, in skeleton space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// A rigid transform (rotation + translation), e.g. a radial copy.
    Rigid(Mat4),
    /// Reflection in the plane `dot(normal, p) = offset`. Bone frames stay
    /// right-handed: the bone axis (+Y) and +Z are reflected, +X flips.
    Mirror { normal: Vec3, offset: f64 },
}

impl Placement {
    pub fn mirror(normal: Vec3, offset: f64) -> Result<Self, CmdError> {
        let normal = normalize(normal).ok_or_else(|| e("SYMMETRY_INVALID", "mirror normal is zero"))?;
        Ok(Self::Mirror { normal, offset })
    }

    /// Rotation by `angle` about the line through `center` along `axis`.
    pub fn rotation(axis: Vec3, angle: f64, center: Vec3) -> Result<Self, CmdError> {
        let a = normalize(axis).ok_or_else(|| e("TOOL_ARG_INVALID", "rotation axis is zero"))?;
        let r = Trs { t: center, r: quat_from_axis_angle(a, angle), s: [1.0; 3] }.to_mat4();
        Ok(Self::Rigid(mat4_mul(&r, &translation(scale(center, -1.0)))))
    }

    /// Pure translation by `offset`.
    pub fn translation(offset: Vec3) -> Self {
        Self::Rigid(translation(offset))
    }

    fn det(&self) -> f64 {
        match self {
            Self::Rigid(_) => 1.0,
            Self::Mirror { .. } => -1.0,
        }
    }

    pub fn point(&self, p: Vec3) -> Vec3 {
        match self {
            Self::Rigid(m) => mat4_transform_point(m, p),
            Self::Mirror { normal, offset } => sub(p, scale(*normal, 2.0 * (dot(*normal, p) - offset))),
        }
    }

    /// The linear part applied to a direction.
    pub fn vector(&self, v: Vec3) -> Vec3 {
        match self {
            Self::Rigid(m) => sub(mat4_transform_point(m, v), mat4_transform_point(m, [0.0; 3])),
            Self::Mirror { normal, .. } => sub(v, scale(*normal, 2.0 * dot(*normal, v))),
        }
    }

    pub fn frame(&self, w: &Mat4) -> Mat4 {
        match self {
            Self::Rigid(m) => mat4_mul(m, w),
            Self::Mirror { .. } => {
                let c = [scale(self.vector(column(w, 0)), -1.0), self.vector(column(w, 1)), self.vector(column(w, 2))];
                let o = self.point(head_of(w));
                let mut out = IDENTITY;
                for (k, v) in c.iter().enumerate() {
                    out[4 * k..4 * k + 3].copy_from_slice(v);
                }
                out[12..15].copy_from_slice(&o);
                out
            }
        }
    }

    /// Bone-local direction in frame `from` → the same direction in `to`.
    fn polar(&self, from: &Mat4, to: &Mat4, v: Vec3) -> Vec3 {
        quat_rotate(quat_conj(rot_of(to)), self.vector(quat_rotate(rot_of(from), v)))
    }

    /// Bone-local rotation axis (axial vector: flips under reflection).
    fn axial(&self, from: &Mat4, to: &Mat4, v: Vec3) -> Vec3 {
        scale(self.polar(from, to, v), self.det())
    }
}

/// Skeleton-only working copy (see the module docs).
struct Scratch<'a> {
    orig: &'a IrScene,
    scene: IrScene,
    id: SkeletonId,
    bound: bool,
    skel_world: Mat4,
    skel_inv: Mat4,
    cmds: Vec<Cmd>,
    created: Vec<u32>,
    notes: Vec<String>,
}

impl<'a> Scratch<'a> {
    fn new(orig: &'a IrScene, id: SkeletonId) -> Result<Self, CmdError> {
        let sk = orig.skeleton(id).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {id}")))?.clone();
        let bound = orig.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == id));
        let skel_world = ops::skeleton_world(orig, id);
        let skel_inv = mat4_inverse(&skel_world).unwrap_or(IDENTITY);
        let scene = IrScene { skeletons: vec![sk], rig: orig.rig.clone(), ..Default::default() };
        Ok(Self { orig, scene, id, bound, skel_world, skel_inv, cmds: Vec::new(), created: Vec::new(), notes: Vec::new() })
    }

    fn sk(&self) -> &IrSkeleton {
        &self.scene.skeletons[0]
    }

    fn idx(&self, bone: u32) -> Result<usize, CmdError> {
        self.sk().index_of(bone).ok_or_else(|| e("BONE_MISSING", format!("bone {bone}")))
    }

    fn bone(&self, bone: u32) -> Result<&IrBone, CmdError> {
        Ok(&self.sk().bones[self.idx(bone)?])
    }

    fn key(&self, bone: u32) -> BoneKey {
        BoneKey { skeleton: self.id, bone }
    }

    fn parent(&self, bone: u32) -> Result<Option<u32>, CmdError> {
        let p = self.bone(bone)?.parent_index;
        Ok(usize::try_from(p).ok().map(|p| self.sk().bones[p].id))
    }

    fn children(&self, bone: u32) -> Result<Vec<u32>, CmdError> {
        let i = self.idx(bone)? as i32;
        Ok(self.sk().bones.iter().filter(|b| b.parent_index == i).map(|b| b.id).collect())
    }

    /// `bone` and all its descendants, parents first.
    fn subtree(&self, bone: u32) -> Result<Vec<u32>, CmdError> {
        let root = self.idx(bone)?;
        let mut inside = vec![false; self.sk().bones.len()];
        inside[root] = true;
        let mut out = vec![bone];
        for (i, b) in self.sk().bones.iter().enumerate().skip(root + 1) {
            if usize::try_from(b.parent_index).is_ok_and(|p| inside[p]) {
                inside[i] = true;
                out.push(b.id);
            }
        }
        Ok(out)
    }

    fn world(&self, bone: u32) -> Result<Mat4, CmdError> {
        let i = self.idx(bone)?;
        Ok(self.sk().world_rest_matrices()[i])
    }

    fn parent_world(&self, bone: u32) -> Result<Mat4, CmdError> {
        self.parent(bone)?.map_or(Ok(IDENTITY), |p| self.world(p))
    }

    fn head(&self, bone: u32) -> Result<Vec3, CmdError> {
        Ok(head_of(&self.world(bone)?))
    }

    fn tail(&self, bone: u32) -> Result<Vec3, CmdError> {
        Ok(tail_of(&self.world(bone)?, self.bone(bone)?.length))
    }

    fn push(&mut self, c: Cmd) -> Result<(), CmdError> {
        c.clone().apply(&mut self.scene)?;
        self.cmds.push(c);
        Ok(())
    }

    fn note(&mut self, n: impl Into<String>) {
        let n = n.into();
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    /// Local transform that puts a child of `parent` at world `w`.
    fn local_under(&self, parent: Option<u32>, w: &Mat4, bind: bool) -> Result<Trs, CmdError> {
        let m = match parent {
            Some(p) => {
                let i = self.idx(p)?;
                let pw = if bind { self.sk().world_bind_matrices()[i] } else { self.sk().world_rest_matrices()[i] };
                mat4_mul(&mat4_inverse(&pw).ok_or_else(|| e("BONE_PARENT_SINGULAR", "parent transform is singular"))?, w)
            }
            None => *w,
        };
        let t = Trs::from_mat4(&m).0;
        if t.t.iter().chain(&t.r).chain(&t.s).all(|v| v.is_finite()) { Ok(t) } else { Err(e("TRANSFORM_NON_FINITE", "tool produced a non-finite transform")) }
    }

    fn set_local(&mut self, bone: u32, rest: Trs) -> Result<(), CmdError> {
        let bind = if self.bound { self.bone(bone)?.bind_local } else { rest };
        self.push(Cmd::SetBoneLocals { skeleton: self.id, bone_id: bone, rest_local: rest, bind_local: bind })
    }

    /// Move `bone` to rest world `w`; with `keep_children` its direct
    /// children stay where they are.
    fn set_world(&mut self, bone: u32, w: &Mat4, keep_children: bool) -> Result<(), CmdError> {
        let kept: Vec<(u32, Mat4)> = if keep_children { self.children(bone)?.into_iter().map(|c| Ok((c, self.world(c)?))).collect::<Result<_, CmdError>>()? } else { Vec::new() };
        let local = self.local_under(self.parent(bone)?, w, false)?;
        self.set_local(bone, local)?;
        for (c, cw) in kept {
            let local = self.local_under(Some(bone), &cw, false)?;
            self.set_local(c, local)?;
        }
        Ok(())
    }

    fn set_props(&mut self, bone: u32, f: impl FnOnce(&mut BoneProps)) -> Result<(), CmdError> {
        let old = BoneProps::of(self.bone(bone)?);
        let mut p = old.clone();
        f(&mut p);
        if p == old {
            return Ok(());
        }
        self.push(Cmd::SetBoneProps { skeleton: self.id, bone_id: bone, props: p })
    }

    /// Append a bone at rest world `w` under `parent`, copying the
    /// properties of `template` (id, parent, transforms, length and partner
    /// are set here).
    fn add(&mut self, template: &IrBone, parent: Option<u32>, w: &Mat4, length: f64) -> Result<u32, CmdError> {
        let id = self.sk().next_bone_id();
        let parent_index = parent.map(|p| self.idx(p)).transpose()?.map_or(-1, |p| p as i32);
        let rest = self.local_under(parent, w, false)?;
        let bind = if self.bound { self.local_under(parent, w, true)? } else { rest };
        let mut b = template.clone();
        (b.id, b.parent_index, b.rest_local, b.bind_local, b.length, b.symmetry_partner) = (id, parent_index, rest, bind, length, None);
        self.push(Cmd::AddBone { skeleton: self.id, bone: b })?;
        self.created.push(id);
        Ok(id)
    }

    /// Delete one bone and everything that only made sense with it: owned
    /// constraints, partner links and selection-set entries.
    fn remove_clean(&mut self, bone: u32) -> Result<(), CmdError> {
        self.idx(bone)?;
        let key = self.key(bone);
        let owned: Vec<(u32, String)> = self.scene.rig.constraints.iter().filter(|c| c.owner == key).map(|c| (c.id, c.name.clone())).collect();
        for (id, name) in owned {
            self.push(Cmd::RemoveConstraint { id })?;
            self.note(format!("removed constraint '{name}' owned by a deleted bone"));
        }
        // A pose driver reads its bone; without it, it would never fire again.
        let drivers: Vec<(u32, String)> = self.scene.rig.pose_drivers.iter().filter(|d| d.bone == key).map(|d| (d.id, d.name.clone())).collect();
        for (id, name) in drivers {
            self.push(Cmd::SetPoseDriver { id, driver: None, index: None })?;
            self.note(format!("removed pose driver '{name}' read from a deleted bone"));
        }
        // A driver that scales it (ADR-0090) keeps its other outputs.
        let scaling: Vec<bw_ir::IrPoseDriver> = self.scene.rig.pose_drivers.iter().filter(|d| d.bone != key && d.poses.iter().any(|p| p.bones.iter().any(|b| b.bone == key))).cloned().collect();
        for mut d in scaling {
            for p in &mut d.poses {
                p.bones.retain(|b| b.bone != key);
            }
            self.note(format!("pose driver '{}' no longer scales a deleted bone", d.name));
            self.push(Cmd::SetPoseDriver { id: d.id, driver: Some(d), index: None })?;
        }
        let partners: Vec<u32> = self.sk().bones.iter().filter(|b| b.symmetry_partner == Some(bone)).map(|b| b.id).collect();
        for p in partners {
            self.set_props(p, |pr| pr.symmetry_partner = None)?;
        }
        let sets: Vec<SelectionSet> = self.scene.rig.selection_sets.iter().filter(|s| s.bones.contains(&key)).cloned().collect();
        for mut s in sets {
            s.bones.retain(|k| *k != key);
            self.push(Cmd::SetSelectionSet { name: s.name.clone(), set: Some(s), index: None })?;
        }
        self.push(Cmd::RemoveBone { skeleton: self.id, bone_id: bone })
    }

    /// A target's rest transform in skeleton space, when it can be known
    /// without posing (bones of other skeletons cannot).
    fn target_world(&self, t: &Target) -> Option<Mat4> {
        match *t {
            Target::Bone { skeleton, bone } if skeleton == self.id => self.world(bone).ok(),
            Target::Bone { .. } => None,
            Target::Node { node } => self.orig.nodes.iter().any(|n| n.id == node).then(|| mat4_mul(&self.skel_inv, &ops::node_world(self.orig, node))),
            Target::Point { position } => Some(mat4_mul(&self.skel_inv, &translation(position))),
        }
    }

    /// Place a world-space point.
    fn place_world_point(&self, place: &Placement, p: Vec3) -> Vec3 {
        mat4_transform_point(&self.skel_world, place.point(mat4_transform_point(&self.skel_inv, p)))
    }

    fn finish(self, label: &str) -> ToolOutput {
        ToolOutput { cmd: Cmd::Batch { label: label.into(), cmds: self.cmds }, created: self.created, notes: self.notes }
    }
}

/// Properties a new bone inherits from the bone it is derived from.
fn derived(from: &IrBone, name: String) -> IrBone {
    let mut b = from.clone();
    b.name = name;
    b.standard_map.clear();
    b.extensions.remove(RADIAL_KEY);
    b
}

fn plain(name: &str) -> IrBone {
    IrBone::new(0, -1, name, Trs::IDENTITY, 0.0)
}

/// Add a bone from `head` to `tail` under `parent` (`None` = new root).
/// Child, sibling and root creation are this with the matching parent.
pub fn add_bone(scene: &IrScene, skeleton: SkeletonId, parent: Option<u32>, name: &str, head: Vec3, tail: Vec3) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    // The frame has unit scale, so the world length is the local length.
    let (w, len) = bone_frame(head, tail, 0.0)?;
    st.add(&plain(name), parent, &w, len)?;
    Ok(st.finish("add_bone"))
}

/// Continue `bone` with a child starting at its tail, pointing the same
/// way, `length` long (default: the same length).
pub fn extrude(scene: &IrScene, skeleton: SkeletonId, bone: u32, length: Option<f64>) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let b = st.bone(bone)?.clone();
    let len = length.unwrap_or(b.length);
    if !(len > 0.0 && len.is_finite()) {
        return Err(e("TOOL_ARG_INVALID", format!("length {len}")));
    }
    let w = mat4_mul(&st.world(bone)?, &translation([0.0, b.length, 0.0]));
    st.add(&derived(&b, next_in_sequence(&b.name)), Some(bone), &w, len)?;
    Ok(st.finish("extrude"))
}

/// A connected chain through `points` (at least two), named
/// `{base}_01`, `{base}_02`, …. Bone frames are parallel-transported so
/// the chain does not twist.
pub fn chain_through_points(scene: &IrScene, skeleton: SkeletonId, parent: Option<u32>, base: &str, points: &[Vec3]) -> Result<ToolOutput, CmdError> {
    if points.len() < 2 {
        return Err(e("TOOL_ARG_INVALID", "a chain needs at least two points"));
    }
    let mut st = Scratch::new(scene, skeleton)?;
    let mut prev_dir = Y;
    let mut rot = bw_math::QUAT_IDENTITY;
    let mut parent = parent;
    for (k, w) in points.windows(2).enumerate() {
        let d = sub(w[1], w[0]);
        let len = length(d);
        if !(len > 1e-9 && len.is_finite()) {
            return Err(e("BONE_ZERO_LENGTH", format!("points {k} and {} coincide", k + 1)));
        }
        rot = quat_mul(quat_from_to(prev_dir, d), rot);
        prev_dir = d;
        let frame = Trs { t: w[0], r: rot, s: [1.0; 3] }.to_mat4();
        parent = Some(st.add(&plain(&format!("{base}_{:02}", k + 1)), parent, &frame, len)?);
    }
    Ok(st.finish("chain_through_points"))
}

/// Split `bone` into `parts` equal segments along its axis. Its children
/// move to the last segment; skin weights stay on the first.
pub fn split_bone(scene: &IrScene, skeleton: SkeletonId, bone: u32, parts: u32) -> Result<ToolOutput, CmdError> {
    if !(2..=256).contains(&parts) {
        return Err(e("TOOL_ARG_INVALID", format!("parts {parts} (2..=256)")));
    }
    let mut st = Scratch::new(scene, skeleton)?;
    let b = st.bone(bone)?.clone();
    let w = st.world(bone)?;
    let children = st.children(bone)?;
    let seg = b.length / parts as f64;
    st.set_props(bone, |p| p.length = seg)?;
    let mut prev = bone;
    for k in 1..parts {
        let wk = mat4_mul(&w, &translation([0.0, seg * k as f64, 0.0]));
        prev = st.add(&derived(&b, format!("{}_{}", b.name, k + 1)), Some(prev), &wk, seg)?;
    }
    for c in children {
        st.push(Cmd::ReparentBone { skeleton, bone_id: c, new_parent: Some(prev), keep_world: true })?;
    }
    if st.bound {
        st.note(format!("skin weights stay on '{}'", b.name));
    }
    Ok(st.finish("split_bone"))
}

/// Merge `bone` into its parent: the parent then spans from its head to
/// `bone`'s tail, `bone`'s children and weights move to the parent and its
/// own constraints are removed.
pub fn merge_into_parent(scene: &IrScene, skeleton: SkeletonId, bone: u32) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let parent = st.parent(bone)?.ok_or_else(|| e("BONE_NO_PARENT", format!("bone {bone} is a root")))?;
    let tail = st.tail(bone)?;
    st.remove_clean(bone)?;
    aim_tail(&mut st, parent, tail)?;
    Ok(st.finish("merge_into_parent"))
}

/// Delete bones, their owned constraints, partner links and selection-set
/// entries. Children re-parent to the deleted bone's parent.
pub fn delete_bones(scene: &IrScene, skeleton: SkeletonId, bones: &[u32]) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    for &b in bones {
        st.remove_clean(b)?;
    }
    let gone: Vec<BoneKey> = bones.iter().map(|&b| st.key(b)).collect();
    let dangling: Vec<String> = st.scene.rig.constraints.iter().filter(|c| c.kind.targets().iter().any(|t| t.bone_key().is_some_and(|k| gone.contains(&k)))).map(|c| c.name.clone()).collect();
    for n in dangling {
        st.note(format!("constraint '{n}' targets a deleted bone"));
    }
    Ok(st.finish("delete_bones"))
}

/// Point `bone` at `tail` (rotating about its head) and set its length to
/// reach it; children keep their world transforms.
fn aim_tail(st: &mut Scratch<'_>, bone: u32, tail: Vec3) -> Result<(), CmdError> {
    let w = st.world(bone)?;
    let h = head_of(&w);
    let d = sub(tail, h);
    if length(d) < 1e-9 {
        return Err(e("BONE_ZERO_LENGTH", "tail would coincide with the head"));
    }
    let nw = rotate_about(&w, quat_from_to(column(&w, 1), d), h);
    st.set_world(bone, &nw, true)?;
    let len = local_length(&nw, length(d));
    st.set_props(bone, |p| p.length = len)
}

/// Move a bone's tail (rotates about the head); children stay put.
pub fn move_tail(scene: &IrScene, skeleton: SkeletonId, bone: u32, tail: Vec3) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    aim_tail(&mut st, bone, tail)?;
    Ok(st.finish("move_tail"))
}

/// Point a bone's tail at the mean of its children's heads.
pub fn align_to_children(scene: &IrScene, skeleton: SkeletonId, bone: u32) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let kids = st.children(bone)?;
    if kids.is_empty() {
        return Err(e("TOOL_ARG_INVALID", format!("bone {bone} has no children")));
    }
    let mut sum = [0.0; 3];
    for &k in &kids {
        sum = add(sum, st.head(k)?);
    }
    aim_tail(&mut st, bone, scale(sum, 1.0 / kids.len() as f64))?;
    Ok(st.finish("align_to_children"))
}

/// Move a bone's head (its pivot) keeping its tail and its children's
/// world transforms.
pub fn move_head(scene: &IrScene, skeleton: SkeletonId, bone: u32, head: Vec3) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let w = st.world(bone)?;
    let tail = st.tail(bone)?;
    let d = sub(tail, head);
    if length(d) < 1e-9 || !head.iter().all(|v| v.is_finite()) {
        return Err(e("BONE_ZERO_LENGTH", "head would coincide with the tail"));
    }
    let mut nw = rotate_about(&w, quat_from_to(column(&w, 1), d), head_of(&w));
    nw[12..15].copy_from_slice(&head);
    st.set_world(bone, &nw, true)?;
    let len = local_length(&nw, length(d));
    st.set_props(bone, |p| p.length = len)?;
    Ok(st.finish("move_head"))
}

/// Rotate a bone about its own axis by `delta` radians; children stay put.
pub fn roll_bone(scene: &IrScene, skeleton: SkeletonId, bone: u32, delta: f64) -> Result<ToolOutput, CmdError> {
    if !delta.is_finite() {
        return Err(e("TOOL_ARG_INVALID", "roll must be finite"));
    }
    let mut st = Scratch::new(scene, skeleton)?;
    let w = mat4_mul(&st.world(bone)?, &Trs { t: [0.0; 3], r: quat_from_axis_angle(Y, delta), s: [1.0; 3] }.to_mat4());
    st.set_world(bone, &w, true)?;
    Ok(st.finish("roll_bone"))
}

/// Roll a bone so its local +Z points as close as possible to `axis`
/// (skeleton space; e.g. a world axis or a surface normal).
pub fn align_roll(scene: &IrScene, skeleton: SkeletonId, bone: u32, axis: Vec3) -> Result<ToolOutput, CmdError> {
    let st = Scratch::new(scene, skeleton)?;
    let w = st.world(bone)?;
    let y = normalize(column(&w, 1)).ok_or_else(|| e("BONE_ZERO_LENGTH", "degenerate bone frame"))?;
    let flat = |v: Vec3| normalize(sub(v, scale(y, dot(v, y))));
    let (Some(z), Some(t)) = (flat(column(&w, 2)), flat(axis)) else {
        return Err(e("TOOL_ARG_INVALID", "axis is parallel to the bone"));
    };
    let angle = dot(cross(z, t), y).atan2(dot(z, t));
    roll_bone(scene, skeleton, bone, angle).map(|mut o| {
        o.cmd = relabel(o.cmd, "align_roll");
        o
    })
}

fn relabel(c: Cmd, label: &str) -> Cmd {
    match c {
        Cmd::Batch { cmds, .. } => Cmd::Batch { label: label.into(), cmds },
        other => other,
    }
}

/// Reverse the chain from `root` down to its descendant `tip`: `tip`
/// becomes the chain's root under `root`'s old parent and every bone
/// points the other way (heads and tails swap). Off-chain children keep
/// their world transforms.
pub fn reverse_chain(scene: &IrScene, skeleton: SkeletonId, root: u32, tip: u32) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let mut chain = vec![tip];
    while *chain.last().expect("non-empty") != root {
        let up = st.parent(*chain.last().expect("non-empty"))?.ok_or_else(|| e("TOOL_ARG_INVALID", format!("bone {tip} is not below bone {root}")))?;
        chain.push(up);
    }
    chain.reverse(); // root … tip
    let top = st.parent(root)?;
    let flipped: Vec<Mat4> = chain
        .iter()
        .map(|&b| {
            let w = st.world(b)?;
            let flip = Trs { t: [0.0, st.bone(b)?.length, 0.0], r: quat_from_axis_angle([1.0, 0.0, 0.0], std::f64::consts::PI), s: [1.0; 3] }.to_mat4();
            Ok(mat4_mul(&w, &flip))
        })
        .collect::<Result<_, CmdError>>()?;
    let n = chain.len();
    st.push(Cmd::ReparentBone { skeleton, bone_id: chain[n - 1], new_parent: top, keep_world: true })?;
    for k in (0..n - 1).rev() {
        st.push(Cmd::ReparentBone { skeleton, bone_id: chain[k], new_parent: Some(chain[k + 1]), keep_world: true })?;
    }
    for k in (0..n).rev() {
        st.set_world(chain[k], &flipped[k], true)?;
    }
    let keys: Vec<BoneKey> = chain.iter().map(|&b| st.key(b)).collect();
    if st.scene.rig.constraints.iter().any(|c| keys.contains(&c.owner) && c.kind.chain_len() > 1) {
        st.note("IK chains owned by reversed bones now run the other way; check their owners");
    }
    Ok(st.finish("reverse_chain"))
}

/// Exact sign mapping a channel of `from` onto the same channel of `to`
/// under `place`, or `None` when the channel maps onto another axis.
fn channel_sign(st: &Scratch<'_>, place: &Placement, ch: Channel, from: u32, to: u32) -> Option<f64> {
    let i = ch as usize % 3;
    let mut e_i = [0.0; 3];
    e_i[i] = 1.0;
    let mapped = match ch as usize / 3 {
        0 => place.polar(&st.parent_world(from).ok()?, &st.parent_world(to).ok()?, e_i),
        1 => place.axial(&st.world(from).ok()?, &st.world(to).ok()?, e_i),
        _ => place.polar(&st.world(from).ok()?, &st.world(to).ok()?, e_i).map(f64::abs),
    };
    (mapped[i].abs() > 1.0 - 1e-6).then(|| mapped[i].signum())
}

fn negated(r: Range) -> Range {
    Range { min: -r.max, max: -r.min }
}

const CHANNELS_ROT: [Channel; 3] = [Channel::RotateX, Channel::RotateY, Channel::RotateZ];

/// Copy every constraint owned by an original bone in `pairs` onto its
/// copy, mapping targets, axes, ranges, driver signs and space offsets.
fn copy_constraints(st: &mut Scratch<'_>, pairs: &BTreeMap<u32, u32>, place: &Placement, rename: &dyn Fn(&str) -> String) -> Result<(), CmdError> {
    let mirror = matches!(place, Placement::Mirror { .. });
    let sources: Vec<IrConstraint> = st.scene.rig.constraints.iter().filter(|c| c.owner.skeleton == st.id && pairs.contains_key(&c.owner.bone)).cloned().collect();
    for c in sources {
        let (from, to) = (c.owner.bone, pairs[&c.owner.bone]);
        let mut n = c.clone();
        n.id = st.scene.rig.next_constraint_id();
        n.name = rename(&c.name);
        n.owner = st.key(to);
        let cname = n.name.clone();
        let mut notes = Vec::new();
        // Bone targets: inside the copy → its image; outside, when
        // mirroring → the symmetry partner if there is one.
        let map_bone = |st: &Scratch<'_>, skeleton: SkeletonId, bone: u32, notes: &mut Vec<String>| -> u32 {
            if skeleton != st.id {
                return bone;
            }
            if let Some(&b) = pairs.get(&bone) {
                return b;
            }
            if mirror {
                if let Some(p) = st.bone(bone).ok().and_then(|b| b.symmetry_partner) {
                    return p;
                }
                notes.push(format!("constraint '{cname}' still targets bone {bone} (no symmetry partner)"));
            }
            bone
        };
        let map_target = |st: &Scratch<'_>, t: Target, notes: &mut Vec<String>| -> Target {
            match t {
                Target::Bone { skeleton, bone } => Target::Bone { skeleton, bone: map_bone(st, skeleton, bone, notes) },
                Target::Point { position } => Target::Point { position: st.place_world_point(place, position) },
                Target::Node { node } => {
                    notes.push(format!("constraint '{cname}' still targets node {node}"));
                    t
                }
            }
        };
        let (wf, wt) = (st.world(from)?, st.world(to)?);
        let (pf, pt) = (st.parent_world(from)?, st.parent_world(to)?);
        match &mut n.kind {
            ConstraintKind::TwoBoneIk { target, pole } => {
                *target = map_target(st, *target, &mut notes);
                *pole = pole.map(|p| map_target(st, p, &mut notes));
            }
            ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => *target = map_target(st, *target, &mut notes),
            ConstraintKind::EyeLookAt { target, .. } => *target = map_target(st, *target, &mut notes),
            ConstraintKind::Aim { target, aim_axis, up_axis, up_target } => {
                *target = map_target(st, *target, &mut notes);
                *up_target = up_target.map(|u| map_target(st, u, &mut notes));
                *aim_axis = place.polar(&wf, &wt, *aim_axis);
                *up_axis = place.polar(&wf, &wt, *up_axis);
            }
            ConstraintKind::CopyTransform { source, .. } => *source = map_target(st, *source, &mut notes),
            ConstraintKind::LimitRotation { axes } => {
                for (ax, ch) in axes.iter_mut().zip(CHANNELS_ROT) {
                    match (ax.as_mut(), channel_sign(st, place, ch, from, to)) {
                        (Some(r), Some(s)) if s < 0.0 => *r = negated(*r),
                        (Some(_), None) => notes.push(format!("constraint '{}': {ch:?} limit kept as is (axes do not map one-to-one)", n.name)),
                        _ => {}
                    }
                }
            }
            ConstraintKind::Path { points, .. } => {
                for p in points.iter_mut() {
                    *p = st.place_world_point(place, *p);
                }
            }
            ConstraintKind::Hinge { axis, .. } => *axis = place.axial(&wf, &wt, *axis),
            ConstraintKind::Ball { twist, .. } => {
                if let Some(r) = twist.as_mut()
                    && place.axial(&wf, &wt, Y)[1] < 0.0
                {
                    *r = negated(*r);
                }
            }
            ConstraintKind::Slider { axis, .. } => *axis = place.polar(&pf, &pt, *axis),
            // Gravity is a scene-space direction; nothing bone-relative.
            ConstraintKind::Fixed | ConstraintKind::Spring { .. } => {}
            ConstraintKind::Driver { source, channel, ratio, offset, clamp } => {
                let s_out = channel_sign(st, place, *channel, from, to);
                let s_in = match source {
                    DriverSource::Attribute { .. } => Some(1.0),
                    DriverSource::Bone { skeleton, bone, channel: src_ch } => {
                        let image = map_bone(st, *skeleton, *bone, &mut notes);
                        let s = if image != *bone { channel_sign(st, place, *src_ch, *bone, image) } else { Some(1.0) };
                        *bone = image;
                        s
                    }
                };
                match (s_in, s_out) {
                    (Some(si), Some(so)) => {
                        *ratio *= si * so;
                        *offset *= so;
                        if so < 0.0 {
                            *clamp = clamp.map(negated);
                        }
                    }
                    _ => notes.push(format!("constraint '{}': driver signs kept as is (axes do not map one-to-one)", n.name)),
                }
            }
            ConstraintKind::ChildOf { spaces, offsets, .. } => {
                for s in spaces.iter_mut() {
                    *s = map_target(st, *s, &mut notes);
                }
                // Re-capture each offset at rest so switching does not jump.
                for (s, o) in spaces.iter().zip(offsets.iter_mut()) {
                    match st.target_world(s).and_then(|m| mat4_inverse(&m)) {
                        Some(inv) => *o = Trs::from_mat4(&mat4_mul(&inv, &wt)).0,
                        None => notes.push(format!("constraint '{}': offset for a space in another skeleton kept as is", n.name)),
                    }
                }
            }
        }
        for note in notes {
            st.note(note);
        }
        st.push(Cmd::AddConstraint { constraint: n, index: None })?;
    }
    Ok(())
}

/// Copy the bones of the subtree under `root` with `place`, attaching the
/// copy under `attach`. Returns original → copy ids. Constraints are
/// copied separately ([`copy_constraints`]) once all partners exist.
fn duplicate(st: &mut Scratch<'_>, root: u32, place: &Placement, attach: Option<u32>, rename: &dyn Fn(&str) -> String) -> Result<BTreeMap<u32, u32>, CmdError> {
    let mirror = matches!(place, Placement::Mirror { .. });
    let bones = st.subtree(root)?;
    let worlds: Vec<Mat4> = bones.iter().map(|&b| st.world(b)).collect::<Result<_, _>>()?;
    let mut pairs = BTreeMap::new();
    let mut dropped_maps = false;
    for (&b, w) in bones.iter().zip(&worlds) {
        let orig = st.bone(b)?.clone();
        let mut t = derived(&orig, rename(&orig.name));
        if mirror {
            t.side = opposite(orig.side);
            for (k, v) in &orig.standard_map {
                match mirror_name(v) {
                    Some(m) => {
                        t.standard_map.insert(k.clone(), m);
                    }
                    None => dropped_maps = true,
                }
            }
            for p in t.display.custom.iter_mut() {
                p[0] = -p[0];
            }
        } else {
            dropped_maps |= !orig.standard_map.is_empty();
        }
        let parent = if b == root { attach } else { st.parent(b)?.map(|p| pairs[&p]) };
        let copy = st.add(&t, parent, &place.frame(w), orig.length)?;
        pairs.insert(b, copy);
    }
    if dropped_maps {
        st.note("standard-skeleton mappings were not copied where no opposite-side name exists");
    }
    Ok(pairs)
}

/// Copy the subtree under `root` (bones and the constraints they own) with
/// `placement`, attaching the copy under `attach` (`None` = new root).
///
/// `rename` maps every original bone and constraint name to the copy's
/// name. Targets inside the copy follow the copy; under a mirror, targets
/// outside it follow the symmetry partner when there is one. Points and
/// axes are placed with the copy. Symmetry partner links and sides are
/// *not* set (use [`mirror_bones`] for that); the copy inherits the
/// original's side unless mirrored, where it takes the opposite of the
/// original's side (`None` and `Center` stay as they are).
///
/// `created` lists the copies in the order of the original subtree
/// (parents first), so `created[k]` is the copy of the k-th bone of the
/// subtree.
pub fn duplicate_subtree(scene: &IrScene, skeleton: SkeletonId, root: u32, placement: &Placement, attach: Option<u32>, rename: &dyn Fn(&str) -> String) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    st.idx(root)?;
    if let Some(a) = attach {
        st.idx(a)?;
        if st.subtree(root)?.contains(&a) {
            return Err(e("TOOL_ARG_INVALID", format!("cannot attach the copy of bone {root} under its own subtree (bone {a})")));
        }
    }
    let pairs = duplicate(&mut st, root, placement, attach, rename)?;
    copy_constraints(&mut st, &pairs, placement, rename)?;
    Ok(st.finish("duplicate_subtree"))
}

/// Mirror the subtrees under `roots` across the rig's symmetry plane
/// (`IrRig::symmetry`). Copies get opposite-side names, sides and
/// partner links; constraints are mirrored with them. A root whose parent
/// has a partner attaches to that partner.
pub fn mirror_bones(scene: &IrScene, skeleton: SkeletonId, roots: &[u32]) -> Result<ToolOutput, CmdError> {
    let sym = scene.rig.symmetry.clone();
    let place = Placement::mirror(sym.normal, sym.offset)?;
    let n = normalize(sym.normal).expect("checked by Placement::mirror");
    let mut st = Scratch::new(scene, skeleton)?;
    let rename = |name: &str| mirror_name(name).unwrap_or_else(|| format!("{name}_mirror"));
    let mut all = BTreeMap::new();
    for &root in roots {
        if roots.iter().any(|&r| r != root && st.subtree(r).is_ok_and(|s| s.contains(&root))) {
            continue; // already inside another selected subtree
        }
        if st.bone(root)?.symmetry_partner.is_some() {
            let name = st.bone(root)?.name.clone();
            st.note(format!("'{name}' already has a symmetry partner; skipped"));
            continue;
        }
        let attach = st.parent(root)?.map(|p| st.bone(p).ok().and_then(|b| b.symmetry_partner).unwrap_or(p));
        let pairs = duplicate(&mut st, root, &place, attach, &rename)?;
        all.extend(pairs.iter().map(|(a, b)| (*a, *b)));
        if st.bone(root).is_ok_and(|b| mirror_name(&b.name).is_none()) {
            st.note("bones without a side marker in their name were copied as '<name>_mirror'");
        }
        for (&o, &c) in &pairs {
            let d = dot(n, st.head(o)?) - sym.offset;
            let side = match st.bone(o)?.side {
                s @ (BoneSide::Left | BoneSide::Right) => s,
                _ if d > sym.tolerance => BoneSide::Left,
                _ if d < -sym.tolerance => BoneSide::Right,
                s => s,
            };
            st.set_props(o, |p| {
                p.symmetry_partner = Some(c);
                p.side = side;
            })?;
            st.set_props(c, |p| {
                p.symmetry_partner = Some(o);
                p.side = opposite(side);
            })?;
        }
    }
    copy_constraints(&mut st, &all, &place, &rename)?;
    Ok(st.finish("mirror_bones"))
}

/// Pair existing bones that mirror each other across the symmetry plane
/// within its tolerance (heads and tails both), setting partners and
/// sides. Bones on the plane become `Center`.
pub fn auto_pair_symmetry(scene: &IrScene, skeleton: SkeletonId) -> Result<ToolOutput, CmdError> {
    let sym = scene.rig.symmetry.clone();
    let place = Placement::mirror(sym.normal, sym.offset)?;
    let n = normalize(sym.normal).expect("checked by Placement::mirror");
    let mut st = Scratch::new(scene, skeleton)?;
    let ids: Vec<u32> = st.sk().bones.iter().map(|b| b.id).collect();
    let ends: Vec<(Vec3, Vec3)> = ids.iter().map(|&b| Ok((st.head(b)?, st.tail(b)?))).collect::<Result<_, CmdError>>()?;
    let mut taken = vec![false; ids.len()];
    for i in 0..ids.len() {
        if taken[i] {
            continue;
        }
        let (h, t) = (place.point(ends[i].0), place.point(ends[i].1));
        if length(sub(h, ends[i].0)) <= sym.tolerance && length(sub(t, ends[i].1)) <= sym.tolerance {
            taken[i] = true;
            st.set_props(ids[i], |p| {
                p.side = BoneSide::Center;
                p.symmetry_partner = None;
            })?;
            continue;
        }
        let found = (0..ids.len()).find(|&j| j != i && !taken[j] && length(sub(h, ends[j].0)) <= sym.tolerance && length(sub(t, ends[j].1)) <= sym.tolerance);
        if let Some(j) = found {
            taken[i] = true;
            taken[j] = true;
            let left = dot(n, ends[i].0) - sym.offset > 0.0;
            let (si, sj) = if left { (BoneSide::Left, BoneSide::Right) } else { (BoneSide::Right, BoneSide::Left) };
            st.set_props(ids[i], |p| {
                p.symmetry_partner = Some(ids[j]);
                p.side = si;
            })?;
            st.set_props(ids[j], |p| {
                p.symmetry_partner = Some(ids[i]);
                p.side = sj;
            })?;
        }
    }
    Ok(st.finish("auto_pair_symmetry"))
}

/// `count - 1` copies of the subtree under `root`, rotated in equal steps
/// about the line through `center` along `axis` (radial N-fold symmetry).
/// Copies are named `{name}_2` … `{name}_N`, attach to `root`'s parent and
/// carry a [`RADIAL_KEY`] extension so linked editing can follow the
/// original ([`linked_edits`]).
pub fn radial_array(scene: &IrScene, skeleton: SkeletonId, root: u32, count: u32, axis: Vec3, center: Vec3) -> Result<ToolOutput, CmdError> {
    if !(2..=360).contains(&count) {
        return Err(e("TOOL_ARG_INVALID", format!("count {count} (2..=360)")));
    }
    let mut st = Scratch::new(scene, skeleton)?;
    let attach = st.parent(root)?;
    for k in 1..count {
        let angle = std::f64::consts::TAU * k as f64 / count as f64;
        let place = Placement::rotation(axis, angle, center)?;
        let rename = move |name: &str| format!("{name}_{}", k + 1);
        let pairs = duplicate(&mut st, root, &place, attach, &rename)?;
        copy_constraints(&mut st, &pairs, &place, &rename)?;
        for (&o, &c) in &pairs {
            let tag = serde_json::json!({ "source": o, "index": k, "count": count, "axis": axis, "center": center });
            st.set_props(c, |p| {
                p.extensions.insert(RADIAL_KEY.into(), tag);
            })?;
        }
    }
    Ok(st.finish("radial_array"))
}

/// Linked symmetric editing: after `bone` was edited, move its mirror
/// partner (when `IrRig::symmetry.linked`) and its radial copies to match.
/// Returns `None` when nothing follows `bone`.
pub fn linked_edits(scene: &IrScene, skeleton: SkeletonId, bone: u32) -> Result<Option<ToolOutput>, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let w = st.world(bone)?;
    let len = st.bone(bone)?.length;
    let mut follow: Vec<(u32, Placement)> = Vec::new();
    if scene.rig.symmetry.linked
        && let Some(p) = st.bone(bone)?.symmetry_partner
        && st.idx(p).is_ok()
    {
        follow.push((p, Placement::mirror(scene.rig.symmetry.normal, scene.rig.symmetry.offset)?));
    }
    for b in &st.sk().bones {
        let Some(tag) = b.extensions.get(RADIAL_KEY) else { continue };
        if tag["source"].as_u64() != Some(u64::from(bone)) {
            continue;
        }
        let num = |v: &serde_json::Value| v.as_f64();
        let vec3 = |v: &serde_json::Value| -> Option<Vec3> { Some([num(&v[0])?, num(&v[1])?, num(&v[2])?]) };
        let (Some(k), Some(n), Some(axis), Some(center)) = (num(&tag["index"]), num(&tag["count"]), vec3(&tag["axis"]), vec3(&tag["center"])) else { continue };
        if n >= 1.0 {
            follow.push((b.id, Placement::rotation(axis, std::f64::consts::TAU * k / n, center)?));
        }
    }
    if follow.is_empty() {
        return Ok(None);
    }
    for (b, place) in follow {
        st.set_world(b, &place.frame(&w), false)?;
        st.set_props(b, |p| p.length = len)?;
    }
    Ok(Some(st.finish("linked_edit")))
}

/// A spring with the defaults (ADR-0078) and a 60° swing limit.
pub fn default_spring() -> ConstraintKind {
    ConstraintKind::Spring {
        stiffness: bw_ir::DEFAULT_SPRING_STIFFNESS,
        damping: bw_ir::DEFAULT_SPRING_DAMPING,
        mass: 1.0,
        gravity: bw_ir::default_gravity(),
        rotation_limit: Some(60f64.to_radians()),
        translation_limit: None,
    }
}

/// Add a jiggle bone (ADR-0078): a child of `bone` starting at its middle,
/// half as long, pointing the same way, with a default spring. Weight it to
/// the soft tissue it should move (paint, or Auto weights).
pub fn add_jiggle_bone(scene: &IrScene, skeleton: SkeletonId, bone: u32) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let b = st.bone(bone)?.clone();
    let len = if b.length.is_finite() && b.length > 1e-3 { b.length } else { 0.1 };
    let w = mat4_mul(&st.world(bone)?, &translation([0.0, len * 0.5, 0.0]));
    let taken = |n: &str| scene.skeleton(skeleton).is_some_and(|k| k.bones.iter().any(|x| x.name == n));
    let base = format!("{}_jiggle", b.name);
    let name = std::iter::once(base.clone()).chain((2..).map(|n| format!("{base}_{n}"))).find(|n| !taken(n)).expect("unbounded");
    st.add(&plain(&name), Some(bone), &w, len * 0.5)?;
    let owner = BoneKey { skeleton, bone: *st.created.last().ok_or_else(|| e("TOOL_FAILED", "the jiggle bone was not created"))? };
    let id = st.scene.rig.next_constraint_id();
    let c = IrConstraint { id, name: format!("{name}_spring"), owner, enabled: true, influence: 1.0, kind: default_spring(), properties: BTreeMap::new() };
    st.push(Cmd::AddConstraint { constraint: c, index: None })?;
    Ok(st.finish("add_jiggle_bone"))
}

/// Bone-chain rig component presets (roadmap feature 11), in menu order.
pub const RIG_COMPONENTS: [&str; 10] = ["leg", "arm", "spine", "tail", "wing", "tentacle", "finger", "jaw", "neck", "ear"];

/// Add a bone-chain component to `attach`: a chain of named bones continues
/// from the attach bone's tail along its direction, each segment
/// `length_factor × the attach bone's length` long, with the component's
/// constraints (hinges on the named joints, springs on spline chains). One
/// undo step. `count` overrides the preset's segment count (1..=20); extra
/// segments are numbered `{component}_NN`.
///
/// Presets: leg (hip, knee ±90°, ankle ±45°, foot, toe), arm (shoulder,
/// elbow ±90°, wrist, hand), spine (5), tail (6, spring spline), wing
/// (shoulder, elbow ±60°, wrist, 3 feathers), tentacle (8, spring spline),
/// finger (proximal, middle, distal), jaw (jaw ±45°, jaw tip), neck (3,
/// spring) and ear (2, spring).
pub fn add_rig_component(scene: &IrScene, skeleton: SkeletonId, attach: u32, component: &str, count: Option<u32>) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let bone = st.bone(attach)?.clone();
    let aw = st.world(attach)?;
    let a_len = bone.length.max(1e-3);
    let a_tail = tail_of(&aw, a_len);
    let dir = normalize(sub(a_tail, head_of(&aw))).ok_or_else(|| e("TOOL_ARG_INVALID", "the attach bone has no direction"))?;
    // (segment names, length factor, hinge (index, half-angle °), spring chain)
    let (names, factor, hinges, spring): (Vec<String>, f64, Vec<(usize, f64)>, bool) = match component {
        "leg" => (["hip", "knee", "ankle", "foot", "toe"].into_iter().map(String::from).collect(), 0.5, vec![(1, 90.0), (2, 45.0)], false),
        "arm" => (["shoulder", "elbow", "wrist", "hand"].into_iter().map(String::from).collect(), 0.5, vec![(1, 90.0)], false),
        "spine" => ((1..=5).map(|k| format!("spine_{k:02}")).collect(), 0.4, vec![], false),
        "tail" => ((1..=6).map(|k| format!("tail_{k:02}")).collect(), 0.35, vec![], true),
        "wing" => (["shoulder", "elbow", "wrist", "feather_01", "feather_02", "feather_03"].into_iter().map(String::from).collect(), 0.45, vec![(1, 60.0)], false),
        "tentacle" => ((1..=8).map(|k| format!("tentacle_{k:02}")).collect(), 0.3, vec![], true),
        "finger" => (["proximal", "middle", "distal"].into_iter().map(String::from).collect(), 0.3, vec![], false),
        "jaw" => (["jaw", "jaw_tip"].into_iter().map(String::from).collect(), 0.4, vec![(0, 45.0)], false),
        "neck" => ((1..=3).map(|k| format!("neck_{k:02}")).collect(), 0.35, vec![], true),
        "ear" => ((1..=2).map(|k| format!("ear_{k:02}")).collect(), 0.3, vec![], true),
        other => return Err(e("TOOL_ARG_INVALID", format!("unknown component '{other}'"))),
    };
    let n = count.unwrap_or(names.len() as u32).clamp(1, 20) as usize;
    let seg = a_len * factor;
    let mut points = vec![a_tail];
    for _ in 1..=n {
        let last = *points.last().expect("non-empty");
        points.push(add(last, scale(dir, seg)));
    }
    let mut parent = Some(attach);
    for (k, pair) in points.windows(2).enumerate() {
        let d = sub(pair[1], pair[0]);
        let name = names.get(k).map_or_else(|| format!("{component}_{:02}", k + 1), |s| format!("{component}_{s}"));
        let frame = Trs { t: pair[0], r: quat_from_to(Y, normalize(d).unwrap_or(Y)), s: [1.0; 3] }.to_mat4();
        parent = Some(st.add(&plain(&name), parent, &frame, length(d))?);
    }
    let created = st.created.clone();
    for &(k, half) in &hinges {
        let Some(&b) = created.get(k) else { continue };
        let deg = half.to_radians();
        let id = st.scene.rig.next_constraint_id();
        let c = IrConstraint {
            id,
            name: unique_constraint_name(&st.scene, format!("{}_{}_hinge_{k}", bone.name, component)),
            owner: BoneKey { skeleton, bone: b },
            enabled: true,
            influence: 1.0,
            kind: ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: -deg, max: deg }), spring: None, damping: None },
            properties: BTreeMap::new(),
        };
        st.push(Cmd::AddConstraint { constraint: c, index: None })?;
    }
    if spring {
        for &b in &created {
            let id = st.scene.rig.next_constraint_id();
            let c = IrConstraint { id, name: unique_constraint_name(&st.scene, format!("{}_{}_spring", bone.name, component)), owner: BoneKey { skeleton, bone: b }, enabled: true, influence: 1.0, kind: default_spring(), properties: BTreeMap::new() };
            st.push(Cmd::AddConstraint { constraint: c, index: None })?;
        }
    }
    Ok(st.finish("add_rig_component"))
}

/// A constraint name not yet used in the rig.
fn unique_constraint_name(scene: &IrScene, base: String) -> String {
    std::iter::once(base.clone())
        .chain((2..).map(|k| format!("{base}_{k}")))
        .find(|nm| !scene.rig.constraints.iter().any(|c| &c.name == nm))
        .expect("unbounded")
}

/// Constraint type names [`new_constraint`] accepts, in menu order.
pub const CONSTRAINT_TYPES: [&str; 16] =
    ["two_bone_ik", "fabrik", "ccd", "aim", "eye_look_at", "copy_transform", "limit_rotation", "distance", "path", "hinge", "ball", "slider", "fixed", "driver", "child_of", "spring"];

/// One-click rig component names (roadmap features 10 and 22), in menu order.
pub const COMPONENT_TYPES: [&str; 5] = ["wheel", "piston", "hinge", "look_at", "eyes"];

/// Add a rig component to `owner`: **wheel** (free rotation about the local
/// X axle, driven by the target bone's X rotation), **piston** (translation
/// along the bone's Y axis within its length, driven by the target's Y
/// translation), **hinge** (rotation about local X, ±90°), **look_at** (aims
/// local +Z at the target, +Z up) and **eyes** (aims local +Z at the target,
/// clamped to a 0.5 rad socket cone). A wheel and a piston add two
/// constraints (the mechanism plus its driver) in one undo step; the drive
/// source falls back to the first rig attribute when the target is a point.
pub fn new_component(scene: &IrScene, owner: BoneKey, component: &str, target: Option<Target>) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, owner.skeleton)?;
    let bone = st.bone(owner.bone)?.clone();
    let w = st.world(owner.bone)?;
    let to_world = |p: Vec3| mat4_transform_point(&st.skel_world, p);
    let target = target.unwrap_or(Target::Point { position: to_world(tail_of(&w, bone.length.max(1e-3))) });
    let len = bone.length.max(1e-3);
    let deg = |d: f64| d.to_radians();
    let drive = |ch: Channel| -> Result<DriverSource, CmdError> {
        match target {
            Target::Bone { skeleton, bone } => Ok(DriverSource::Bone { skeleton, bone, channel: ch }),
            _ => scene
                .rig
                .attributes
                .first()
                .map(|a| DriverSource::Attribute { name: a.name.clone() })
                .ok_or_else(|| e("TOOL_ARG_INVALID", format!("a {component} needs a drive source bone or a rig attribute"))),
        }
    };
    let kinds: Vec<ConstraintKind> = match component {
        "wheel" => vec![
            ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: None, spring: None, damping: None },
            ConstraintKind::Driver { source: drive(Channel::RotateX)?, channel: Channel::RotateX, ratio: 1.0, offset: 0.0, clamp: None },
        ],
        "piston" => vec![
            ConstraintKind::Slider { axis: [0.0, 1.0, 0.0], limits: Some(Range { min: 0.0, max: len }), spring: None, damping: None },
            ConstraintKind::Driver { source: drive(Channel::TranslateY)?, channel: Channel::TranslateY, ratio: 1.0, offset: 0.0, clamp: None },
        ],
        "hinge" => vec![ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: deg(-90.0), max: deg(90.0) }), spring: None, damping: None }],
        "look_at" => vec![ConstraintKind::Aim { target, aim_axis: [0.0, 0.0, 1.0], up_axis: Y, up_target: None }],
        "eyes" => vec![ConstraintKind::EyeLookAt { target, cone: 0.5 }],
        other => return Err(e("TOOL_ARG_INVALID", format!("unknown component '{other}'"))),
    };
    let base = format!("{}_{component}", bone.name);
    let single = kinds.len() == 1;
    for (n, kind) in kinds.into_iter().enumerate() {
        let id = st.scene.rig.next_constraint_id();
        let stem = if single { base.clone() } else { format!("{base}_{}", if n == 0 { "" } else { "driver" }).trim_end_matches('_').to_string() };
        let name = std::iter::once(stem.clone())
            .chain((2..).map(|k| format!("{stem}_{k}")))
            .find(|nm| !st.scene.rig.constraints.iter().any(|c| &c.name == nm))
            .expect("unbounded");
        st.push(Cmd::AddConstraint { constraint: IrConstraint { id, name, owner, enabled: true, influence: 1.0, kind, properties: BTreeMap::new() }, index: None })?;
    }
    Ok(st.finish("add_component"))
}

/// Add a constraint of `type_name` to `owner` with usable defaults. Targets
/// default to `target`, else a world point at the owner's tail. Ranges are
/// sized from the bone length; a child-of offset is captured at rest so
/// enabling it does not move the bone. Appended to the evaluation order.
pub fn new_constraint(scene: &IrScene, owner: BoneKey, type_name: &str, target: Option<Target>) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, owner.skeleton)?;
    let bone = st.bone(owner.bone)?.clone();
    let w = st.world(owner.bone)?;
    let to_world = |p: Vec3| mat4_transform_point(&st.skel_world, p);
    let (head, tail) = (to_world(head_of(&w)), to_world(tail_of(&w, bone.length.max(1e-3))));
    let target = target.unwrap_or(Target::Point { position: tail });
    let len = bone.length.max(1e-3);
    let deg = |d: f64| d.to_radians();
    let kind = match type_name {
        "two_bone_ik" => ConstraintKind::TwoBoneIk { target, pole: None },
        "fabrik" => ConstraintKind::Fabrik { target, chain_len: 2, iterations: 16, tolerance: 1e-4 },
        "ccd" => ConstraintKind::Ccd { target, chain_len: 2, iterations: 16, tolerance: 1e-4 },
        "aim" => ConstraintKind::Aim { target, aim_axis: Y, up_axis: [0.0, 0.0, 1.0], up_target: None },
        "eye_look_at" => ConstraintKind::EyeLookAt { target, cone: 0.5 },
        "copy_transform" => ConstraintKind::CopyTransform { source: target, location: true, rotation: true, scale: false },
        "limit_rotation" => ConstraintKind::LimitRotation { axes: [Some(Range { min: deg(-45.0), max: deg(45.0) }); 3] },
        "distance" => ConstraintKind::Distance { target, range: Range { min: 0.0, max: len } },
        "path" => ConstraintKind::Path { points: vec![head, tail], closed: false, offset: 0.0, follow: true },
        "hinge" => ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: deg(-90.0), max: deg(90.0) }), spring: None, damping: None },
        "ball" => ConstraintKind::Ball { swing_limit: Some(deg(45.0)), twist: None, spring: None, damping: None },
        "slider" => ConstraintKind::Slider { axis: Y, limits: Some(Range { min: 0.0, max: len }), spring: None, damping: None },
        "fixed" => ConstraintKind::Fixed,
        "driver" => {
            let source = match (target, scene.rig.attributes.first()) {
                (Target::Bone { skeleton, bone }, _) => DriverSource::Bone { skeleton, bone, channel: Channel::RotateX },
                (_, Some(a)) => DriverSource::Attribute { name: a.name.clone() },
                _ => return Err(e("TOOL_ARG_INVALID", "a driver needs a source bone or a rig attribute")),
            };
            ConstraintKind::Driver { source, channel: Channel::RotateX, ratio: 1.0, offset: 0.0, clamp: None }
        }
        "child_of" => {
            let tw = st.target_world(&target).ok_or_else(|| e("TOOL_ARG_INVALID", "child-of space must be in the owner's skeleton, a node or a point"))?;
            let inv = mat4_inverse(&tw).ok_or_else(|| e("TOOL_ARG_INVALID", "child-of space has a singular transform"))?;
            ConstraintKind::ChildOf { spaces: vec![target], offsets: vec![Trs::from_mat4(&mat4_mul(&inv, &w)).0], active: 0 }
        }
        "spring" => default_spring(),
        other => return Err(e("TOOL_ARG_INVALID", format!("unknown constraint type '{other}'"))),
    };
    let id = st.scene.rig.next_constraint_id();
    let base = format!("{}_{type_name}", bone.name);
    let name = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}_{n}")))
        .find(|n| !st.scene.rig.constraints.iter().any(|c| &c.name == n))
        .expect("unbounded");
    let c = IrConstraint { id, name, owner, enabled: true, influence: 1.0, kind, properties: BTreeMap::new() };
    st.push(Cmd::AddConstraint { constraint: c, index: None })?;
    Ok(st.finish("add_constraint"))
}

/// Batch rename: optional find/replace, then a template where `{name}` is
/// the (replaced) name, `{n}` the 1-based position in `bones`, `{n2}` /
/// `{n3}` the zero-padded position and `{side}` `L`/`R`/`C` or empty.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RenameRule {
    pub find: String,
    pub replace: String,
    pub template: String,
}

pub fn batch_rename(scene: &IrScene, skeleton: SkeletonId, bones: &[u32], rule: &RenameRule) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let template = if rule.template.is_empty() { "{name}" } else { rule.template.as_str() };
    for (i, &b) in bones.iter().enumerate() {
        let bone = st.bone(b)?;
        let base = if rule.find.is_empty() { bone.name.clone() } else { bone.name.replace(&rule.find, &rule.replace) };
        let side = match bone.side {
            BoneSide::Left => "L",
            BoneSide::Right => "R",
            BoneSide::Center => "C",
            BoneSide::None => "",
        };
        let n = i + 1;
        let name = template.replace("{name}", &base).replace("{n2}", &format!("{n:02}")).replace("{n3}", &format!("{n:03}")).replace("{n}", &n.to_string()).replace("{side}", side);
        if name.trim().is_empty() {
            return Err(e("TOOL_ARG_INVALID", format!("rename of bone {b} gives an empty name")));
        }
        if name != bone.name {
            st.push(Cmd::RenameBone { skeleton, bone_id: b, name })?;
        }
    }
    Ok(st.finish("batch_rename"))
}

#[path = "rig_tools_joints.rs"]
mod joints;
pub use joints::{BoneEnd, End, JOINT_TOLERANCE, draw_bone, end_position, joint_members, move_ends, move_joint, resample_path};

#[cfg(test)]
#[path = "rig_tools_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "rig_tools_joints_tests.rs"]
mod joints_tests;
