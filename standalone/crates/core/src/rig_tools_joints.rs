//! Joints (ADR-0083): the point where bone ends meet. A bone stores only
//! its head (rest transform) and a length along +Y, so a joint is not an
//! object. It is the set of bone ends that coincide AND are related through
//! the hierarchy: a parent's tail with its children's heads, and siblings
//! that share a head. Bones that merely lie close together never join.
//!
//! [`move_joint`] moves every end of a joint in one undo step, so dragging an
//! elbow bends the upper arm and the forearm together.

use super::*;

/// Which end of a bone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum End {
    Head,
    Tail,
}

/// One end of one bone (bone id, not index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BoneEnd {
    pub bone: u32,
    pub end: End,
}

impl BoneEnd {
    pub fn head(bone: u32) -> Self {
        Self { bone, end: End::Head }
    }
    pub fn tail(bone: u32) -> Self {
        Self { bone, end: End::Tail }
    }
}

/// Ends closer than this fraction of the longer bone are one joint.
pub const JOINT_TOLERANCE: f64 = 1e-3;

/// Skeleton-space position of a bone end (rest pose).
pub fn end_position(scene: &IrScene, skeleton: SkeletonId, at: BoneEnd) -> Result<Vec3, CmdError> {
    let st = Scratch::new(scene, skeleton)?;
    match at.end {
        End::Head => st.head(at.bone),
        End::Tail => st.tail(at.bone),
    }
}

/// Every bone end joined to `at` (including `at`), sorted. A parent's tail
/// joins the heads of the children that start there; a head joins its
/// parent's tail and its siblings' heads when they coincide; this repeats
/// until nothing new joins.
pub fn joint_members(scene: &IrScene, skeleton: SkeletonId, at: BoneEnd) -> Result<Vec<BoneEnd>, CmdError> {
    let st = Scratch::new(scene, skeleton)?;
    members(&st, at)
}

fn members(st: &Scratch<'_>, at: BoneEnd) -> Result<Vec<BoneEnd>, CmdError> {
    let sk = st.sk();
    st.idx(at.bone)?;
    let worlds = sk.world_rest_matrices();
    let pos = |i: usize, end: End| match end {
        End::Head => head_of(&worlds[i]),
        End::Tail => tail_of(&worlds[i], sk.bones[i].length),
    };
    let world_len = |i: usize| length(sub(pos(i, End::Tail), pos(i, End::Head)));
    let near = |a: (usize, End), b: (usize, End)| {
        let tol = JOINT_TOLERANCE * world_len(a.0).max(world_len(b.0)).max(1e-9);
        length(sub(pos(a.0, a.1), pos(b.0, b.1))) <= tol
    };
    let parent_of = |i: usize| usize::try_from(sk.bones[i].parent_index).ok();
    let mut out = vec![(st.idx(at.bone)?, at.end)];
    let mut k = 0;
    while k < out.len() {
        let (i, end) = out[k];
        k += 1;
        let mut linked: Vec<(usize, End)> = Vec::new();
        match end {
            End::Tail => {
                for (c, _) in sk.bones.iter().enumerate().filter(|(c, _)| parent_of(*c) == Some(i)) {
                    linked.push((c, End::Head));
                }
            }
            End::Head => {
                if let Some(p) = parent_of(i) {
                    linked.push((p, End::Tail));
                    for (s, _) in sk.bones.iter().enumerate().filter(|(s, _)| *s != i && parent_of(*s) == Some(p)) {
                        linked.push((s, End::Head));
                    }
                }
            }
        }
        for l in linked {
            if !out.contains(&l) && near((i, end), l) {
                out.push(l);
            }
        }
    }
    let mut ends: Vec<BoneEnd> = out.into_iter().map(|(i, end)| BoneEnd { bone: sk.bones[i].id, end }).collect();
    ends.sort();
    Ok(ends)
}

/// Move the joint at `at` to skeleton-space `to`: every joined tail is
/// aimed at `to` (its bone rotates about its head and stretches), every
/// joined head moves there keeping its bone's tail. All other bones stay
/// where they are, and the hierarchy does not change. One undo step.
pub fn move_joint(scene: &IrScene, skeleton: SkeletonId, at: BoneEnd, to: Vec3) -> Result<ToolOutput, CmdError> {
    if !to.iter().all(|v| v.is_finite()) {
        return Err(e("TOOL_ARG_INVALID", "joint position must be finite"));
    }
    let ends = joint_members(scene, skeleton, at)?;
    move_ends(scene, skeleton, &ends, to)
}

/// Move exactly `ends` to `to`, as [`move_joint`] does. A drag fixes the
/// joint's ends at the press, so passing over another joint mid-drag does
/// not pick its bones up.
pub fn move_ends(scene: &IrScene, skeleton: SkeletonId, ends: &[BoneEnd], to: Vec3) -> Result<ToolOutput, CmdError> {
    if !to.iter().all(|v| v.is_finite()) {
        return Err(e("TOOL_ARG_INVALID", "joint position must be finite"));
    }
    let mut st = Scratch::new(scene, skeleton)?;
    // Tails first: aiming a parent keeps its children's world transforms,
    // so the heads below still start where they were.
    for b in ends.iter().filter(|b| b.end == End::Tail) {
        aim_tail(&mut st, b.bone, to)?;
    }
    for b in ends.iter().filter(|b| b.end == End::Head) {
        place_head(&mut st, b.bone, to)?;
    }
    Ok(st.finish("move_joint"))
}

/// Move `bone`'s head to `head`, keeping its tail and its children.
fn place_head(st: &mut Scratch<'_>, bone: u32, head: Vec3) -> Result<(), CmdError> {
    let w = st.world(bone)?;
    let tail = st.tail(bone)?;
    let d = sub(tail, head);
    if length(d) < 1e-9 {
        return Err(e("BONE_ZERO_LENGTH", "head would coincide with the tail"));
    }
    let mut nw = rotate_about(&w, quat_from_to(column(&w, 1), d), head_of(&w));
    nw[12..15].copy_from_slice(&head);
    st.set_world(bone, &nw, true)?;
    let len = local_length(&nw, length(d));
    st.set_props(bone, |p| p.length = len)
}

/// A new bone from `head` to `tail` under `parent`, as drawn in the
/// viewport. When `adopt` is a root bone whose head is at `tail`, it becomes
/// the new bone's child (kept where it is), so the two are one joint. A bone
/// that already has a parent, or one the new bone descends from, is left
/// alone with a note.
pub fn draw_bone(scene: &IrScene, skeleton: SkeletonId, parent: Option<u32>, name: &str, head: Vec3, tail: Vec3, adopt: Option<u32>) -> Result<ToolOutput, CmdError> {
    let mut st = Scratch::new(scene, skeleton)?;
    let (w, len) = bone_frame(head, tail, 0.0)?;
    if let Some(p) = parent {
        st.idx(p)?;
    }
    let id = st.add(&plain(name), parent, &w, len)?;
    if let Some(a) = adopt {
        let mut up = parent;
        let mut ancestor = false;
        let mut guard = 0;
        while let Some(p) = up {
            if p == a {
                ancestor = true;
                break;
            }
            up = st.parent(p)?;
            guard += 1;
            if guard > 100_000 {
                break;
            }
        }
        let name_a = st.bone(a)?.name.clone();
        if ancestor {
            st.note(format!("'{name_a}' is above the new bone, so it was not connected"));
        } else if st.parent(a)?.is_some() {
            st.note(format!("ends at '{name_a}', which already has a parent, so it was not re-parented"));
        } else {
            st.push(Cmd::ReparentBone { skeleton, bone_id: a, new_parent: Some(id), keep_world: true })?;
        }
    }
    Ok(st.finish("draw_bone"))
}

/// Points along the polyline `path`, `bones + 1` of them, evenly spaced by
/// arc length (first and last kept), for a chain of `bones` equal bones.
pub fn resample_path(path: &[Vec3], bones: usize) -> Result<Vec<Vec3>, CmdError> {
    if bones == 0 || bones > 256 {
        return Err(e("TOOL_ARG_INVALID", format!("bones {bones} (1..=256)")));
    }
    let mut cum = vec![0.0];
    for w in path.windows(2) {
        cum.push(cum.last().copied().unwrap_or(0.0) + length(sub(w[1], w[0])));
    }
    let total = cum.last().copied().unwrap_or(0.0);
    if path.len() < 2 || !(total > 1e-9 && total.is_finite()) {
        return Err(e("BONE_ZERO_LENGTH", "draw a longer stroke"));
    }
    let mut out = Vec::with_capacity(bones + 1);
    let mut seg = 0;
    for k in 0..=bones {
        let s = total * k as f64 / bones as f64;
        while seg + 2 < cum.len() && cum[seg + 1] < s {
            seg += 1;
        }
        let span = cum[seg + 1] - cum[seg];
        let f = if span > 0.0 { ((s - cum[seg]) / span).clamp(0.0, 1.0) } else { 0.0 };
        out.push(add(path[seg], scale(sub(path[seg + 1], path[seg]), f)));
    }
    Ok(out)
}
