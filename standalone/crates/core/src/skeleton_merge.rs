//! Merge skeletons that are the same skeleton (ADR-0072).
//!
//! Several skeletons often describe one rig: a file whose skins list the same
//! joints, or a scene that carries one armature copy per mesh. This module
//! makes them one skeleton holding the union of their bones, with every skin
//! binding, clip channel, constraint, selection set, expression, rigid
//! attachment, symmetry partner and extension-bag reference remapped, as one
//! undoable command ([`Cmd::ReplaceSkeletonSet`]).
//!
//! # The rule (name based)
//!
//! Skeletons formats cannot prove identical (no shared node identity) are
//! matched by **bone path**: two bones are the same bone when the names from
//! the root down to them are equal. A skeleton joins an earlier one when they
//! share at least one path and everything below holds, otherwise the pair is
//! left alone and the reason is in [`MergeReport::skipped`]:
//!
//! * both are carried at the same world transform;
//! * every shared bone has equal rest and bind transforms and equal
//!   properties (role, side, limits, display, extensions, roll, ...) within the
//!   tolerance (the drawn length is not compared: the first copy's is kept);
//! * every skin has one inverse bind matrix per bone;
//! * the clips agree: a shared bone's channel is on both sides with equal
//!   keys or on neither (one side only would change how the other side's
//!   meshes move);
//! * constraints owned by shared bones, and expression offsets on them, are
//!   the same on both sides;
//! * extension-bag entries that would land on the same key are equal.
//!
//! The result keeps the first skeleton's bones in their order, then the bones
//! only the later skeleton has, in its order (a stable, deterministic union).
//! Inverse bind matrices stay **per binding**: a mesh keeps exactly the
//! matrices it had for the bones it used, so skins that bind a joint with
//! different matrices stay correct. Bones a binding never used get the
//! inverse of the merged bind pose.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bw_ir::{
    AnimTarget, BoneKey, ConstraintKind, DriverSource, IrAnimChannel, IrAnimationClip, IrBone, IrConstraint, IrExpression, IrRig, IrScene, IrSkeleton,
    IrSkinBinding, MeshId, NodeId, SelectionSet, SkeletonId, Target,
};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::command::{BoneProps, Cmd, CmdError};
use crate::ops;

/// Default tolerance for "equal transform" (metres, radians, scale factors).
pub const DEFAULT_TOLERANCE: f64 = 1e-5;
/// Key times and values of two clip channels count as equal within this.
const ANIM_TOLERANCE: f32 = 1e-6;

fn err(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MergeOptions {
    /// Tolerance for equal rest/bind transforms and carried world transforms.
    pub tolerance: f64,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self { tolerance: DEFAULT_TOLERANCE }
    }
}

/// Everything a skeleton merge reads or writes outside the meshes' vertex
/// data. [`Cmd::ReplaceSkeletonSet`] swaps one of these in and returns the
/// previous one, so undo and redo are the same command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkeletonSet {
    pub skeletons: Vec<IrSkeleton>,
    /// Every mesh with its skin binding (or none).
    pub skins: Vec<(MeshId, Option<IrSkinBinding>)>,
    /// Every node with the skeleton it carries.
    pub node_skeletons: Vec<(NodeId, Option<SkeletonId>)>,
    pub rig: IrRig,
    pub animations: Vec<IrAnimationClip>,
    pub extensions: BTreeMap<String, Value>,
}

impl SkeletonSet {
    pub fn capture(scene: &IrScene) -> Self {
        Self {
            skeletons: scene.skeletons.clone(),
            skins: scene.meshes.iter().map(|m| (m.id, m.skin.clone())).collect(),
            node_skeletons: scene.nodes.iter().map(|n| (n.id, n.skeleton)).collect(),
            rig: scene.rig.clone(),
            animations: scene.animations.clone(),
            extensions: scene.extensions.data.clone(),
        }
    }

    /// Install this set and return the one it replaced. Refuses (and changes
    /// nothing) when a mesh or node it names no longer exists.
    pub fn install(self, scene: &mut IrScene) -> Result<SkeletonSet, CmdError> {
        if self.skins.iter().any(|(id, _)| scene.mesh(*id).is_none()) || self.node_skeletons.iter().any(|(id, _)| !scene.nodes.iter().any(|n| n.id == *id)) {
            return Err(err("SKELETON_SET_STALE", "a mesh or node the skeleton set names no longer exists"));
        }
        let previous = SkeletonSet::capture(scene);
        scene.skeletons = self.skeletons;
        for (id, skin) in self.skins {
            if let Some(m) = scene.mesh_mut(id) {
                m.skin = skin;
            }
        }
        for (id, skeleton) in self.node_skeletons {
            if let Some(n) = scene.nodes.iter_mut().find(|n| n.id == id) {
                n.skeleton = skeleton;
            }
        }
        scene.rig = self.rig;
        scene.animations = self.animations;
        scene.extensions.data = self.extensions;
        Ok(previous)
    }
}

/// Skeletons merged into one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergedGroup {
    /// The skeleton that holds the result (the first of the group).
    pub into: SkeletonId,
    pub name: String,
    /// The skeletons folded into it, in order.
    pub merged: Vec<SkeletonId>,
    pub bones_unified: usize,
    pub bones_added: usize,
    /// Identical clip channels, constraints, expression offsets and bag
    /// entries that existed once per copy and now exist once.
    pub duplicates_dropped: usize,
}

/// A skeleton that shares bones with an earlier one but was not merged.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkippedMerge {
    pub skeleton: SkeletonId,
    pub name: String,
    /// The skeleton it would have joined.
    pub into: Option<SkeletonId>,
    pub code: &'static str,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MergeReport {
    pub skeletons_before: usize,
    pub skeletons_after: usize,
    /// Bones that were the same bone in two skeletons.
    pub bones_unified: usize,
    pub merged: Vec<MergedGroup>,
    pub skipped: Vec<SkippedMerge>,
    pub notes: Vec<String>,
}

impl MergeReport {
    /// Human readable lines (one summary, then one per group and skip).
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "merge skeletons: {} -> {} skeleton(s), {} bone(s) unified, {} merge(s) skipped",
            self.skeletons_before,
            self.skeletons_after,
            self.bones_unified,
            self.skipped.len()
        )];
        for g in &self.merged {
            let from: Vec<String> = g.merged.iter().map(|s| s.to_string()).collect();
            out.push(format!(
                "  '{}' (skeleton {}) took skeleton(s) {}: {} bone(s) unified, {} added, {} duplicate(s) dropped",
                g.name,
                g.into,
                from.join(", "),
                g.bones_unified,
                g.bones_added,
                g.duplicates_dropped
            ));
        }
        for s in &self.skipped {
            let into = s.into.map_or_else(String::new, |i| format!(" into skeleton {i}"));
            out.push(format!("  skipped '{}' (skeleton {}){into}: {}: {}", s.name, s.skeleton, s.code, s.reason));
        }
        out.extend(self.notes.iter().map(|n| format!("  {n}")));
        out
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The merge as one undoable command plus what it did.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    /// `Cmd::Batch` labelled "Merge skeletons". Empty when nothing merged.
    pub cmd: Cmd,
    pub report: MergeReport,
}

impl Merged {
    pub fn is_noop(&self) -> bool {
        self.report.merged.is_empty()
    }
}

/// Plan the merge of every group of same-path skeletons in `scene`. The scene
/// is not changed: apply `Merged::cmd` (through the history in the Studio).
pub fn merge_skeletons(scene: &IrScene, opts: &MergeOptions) -> Result<Merged, CmdError> {
    if !opts.tolerance.is_finite() || opts.tolerance < 0.0 {
        return Err(err("MERGE_OPTIONS_INVALID", "the tolerance must be a finite number >= 0"));
    }
    let tol = opts.tolerance;
    let ids: Vec<SkeletonId> = scene.skeletons.iter().map(|s| s.id).collect();
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(err("MERGE_SKELETON_IDS_DUPLICATE", "two skeletons have the same id"));
    }
    let original = SkeletonSet::capture(scene);
    let world_of: HashMap<SkeletonId, Mat4> = ids.iter().map(|&id| (id, ops::skeleton_world(scene, id))).collect();

    let mut cur = original.clone();
    let mut report =
        MergeReport { skeletons_before: ids.len(), skeletons_after: ids.len(), bones_unified: 0, merged: Vec::new(), skipped: Vec::new(), notes: Vec::new() };
    // Base skeleton id of each open group, in order.
    let mut bases: Vec<SkeletonId> = Vec::new();
    let mut groups: HashMap<SkeletonId, MergedGroup> = HashMap::new();
    let mut base_order: Vec<SkeletonId> = Vec::new();
    for &id in &ids {
        let sk = cur.skeletons.iter().find(|s| s.id == id).expect("listed above");
        let keys = path_keys(sk);
        let target = bases.iter().copied().find(|&b| {
            let base = cur.skeletons.iter().find(|s| s.id == b).expect("a base stays in the set");
            let bk = path_keys(base);
            keys.iter().any(|k| bk.contains(k))
        });
        let Some(base) = target else {
            bases.push(id);
            continue;
        };
        let name = sk.name.clone();
        match try_merge(&cur, base, id, &world_of, tol) {
            Ok((next, stats)) => {
                cur = next;
                report.bones_unified += stats.unified;
                let g = groups.entry(base).or_insert_with(|| {
                    base_order.push(base);
                    let name = cur.skeletons.iter().find(|s| s.id == base).map(|s| s.name.clone()).unwrap_or_default();
                    MergedGroup { into: base, name, merged: Vec::new(), bones_unified: 0, bones_added: 0, duplicates_dropped: 0 }
                });
                g.merged.push(id);
                g.bones_unified += stats.unified;
                g.bones_added += stats.added;
                g.duplicates_dropped += stats.duplicates;
            }
            Err(skip) => {
                report.skipped.push(SkippedMerge { skeleton: id, name, into: Some(base), code: skip.code, reason: skip.reason });
                bases.push(id);
            }
        }
    }
    report.merged = base_order.iter().filter_map(|b| groups.remove(b)).collect();
    report.skeletons_after = cur.skeletons.len();

    if report.merged.is_empty() {
        return Ok(Merged { cmd: Cmd::Batch { label: "Merge skeletons".into(), cmds: Vec::new() }, report });
    }
    Ok(Merged { cmd: Cmd::Batch { label: "Merge skeletons".into(), cmds: vec![Cmd::ReplaceSkeletonSet { set: Box::new(cur) }] }, report })
}

// ------------------------------------------------------------------ internals

struct Skip {
    code: &'static str,
    reason: String,
}

fn skip(code: &'static str, reason: impl Into<String>) -> Skip {
    Skip { code, reason: reason.into() }
}

#[derive(Default)]
struct Stats {
    unified: usize,
    added: usize,
    duplicates: usize,
}

/// Names from the root down to bone `i`.
fn path_of(sk: &IrSkeleton, i: usize) -> Vec<String> {
    let mut path = Vec::new();
    let mut cur = i as i32;
    let mut steps = 0;
    while cur >= 0 && (cur as usize) < sk.bones.len() && steps <= sk.bones.len() {
        path.push(sk.bones[cur as usize].name.clone());
        cur = sk.bones[cur as usize].parent_index;
        steps += 1;
    }
    path.reverse();
    path
}

fn path_keys(sk: &IrSkeleton) -> BTreeSet<Vec<String>> {
    (0..sk.bones.len()).map(|i| path_of(sk, i)).collect()
}

fn trs_close(a: &Trs, b: &Trs, tol: f64) -> bool {
    let near = |x: &[f64], y: &[f64]| x.iter().zip(y).all(|(p, q)| (p - q).abs() <= tol);
    let flipped: Vec<f64> = b.r.iter().map(|v| -v).collect();
    near(&a.t, &b.t) && near(&a.s, &b.s) && (near(&a.r, &b.r) || near(&a.r, &flipped))
}

/// What differs between two bones that should be the same one, if anything.
fn bone_difference(a: &IrBone, b: &IrBone, partner: Option<u32>, tol: f64) -> Option<(&'static str, String)> {
    if !trs_close(&a.rest_local, &b.rest_local, tol) {
        return Some(("BONE_TRANSFORM_DIFFERS", format!("bone '{}' has a different rest transform", a.name)));
    }
    if !trs_close(&a.bind_local, &b.bind_local, tol) {
        return Some(("BONE_TRANSFORM_DIFFERS", format!("bone '{}' has a different bind transform", a.name)));
    }
    let (pa, mut pb) = (BoneProps::of(a), BoneProps::of(b));
    pb.symmetry_partner = partner;
    // The length is only how long the bone is drawn (importers derive it from
    // the children a copy happens to have), so the first copy's is kept.
    if (pa.roll - pb.roll).abs() > tol {
        return Some(("BONE_PROPS_DIFFER", format!("bone '{}' has a different roll", a.name)));
    }
    let (la, lb) = (BoneProps { length: 0.0, roll: 0.0, ..pa }, BoneProps { length: 0.0, roll: 0.0, ..pb });
    (la != lb).then(|| ("BONE_PROPS_DIFFER", format!("bone '{}' has different properties (role, side, limits, display, tags or extensions)", a.name)))
}

fn ibm_fill(sk: &IrSkeleton) -> Vec<Mat4> {
    sk.world_bind_matrices().iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect()
}

fn channel_eq(a: &IrAnimChannel, b: &IrAnimChannel) -> bool {
    let close = |x: &[f32], y: &[f32]| x.len() == y.len() && x.iter().zip(y).all(|(p, q)| (p - q).abs() <= ANIM_TOLERANCE);
    a.path == b.path && a.interpolation == b.interpolation && close(&a.times, &b.times) && close(&a.values, &b.values)
}

fn map_target(t: &mut Target, f: &impl Fn(SkeletonId, u32) -> (SkeletonId, u32)) {
    if let Target::Bone { skeleton, bone } = t {
        (*skeleton, *bone) = f(*skeleton, *bone);
    }
}

fn map_kind(k: &mut ConstraintKind, f: &impl Fn(SkeletonId, u32) -> (SkeletonId, u32)) {
    match k {
        ConstraintKind::TwoBoneIk { target, pole } => {
            map_target(target, f);
            if let Some(p) = pole {
                map_target(p, f);
            }
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => map_target(target, f),
        ConstraintKind::Aim { target, up_target, .. } => {
            map_target(target, f);
            if let Some(u) = up_target {
                map_target(u, f);
            }
        }
        ConstraintKind::CopyTransform { source, .. } => map_target(source, f),
        ConstraintKind::ChildOf { spaces, .. } => spaces.iter_mut().for_each(|s| map_target(s, f)),
        ConstraintKind::Driver { source: DriverSource::Bone { skeleton, bone, .. }, .. } => (*skeleton, *bone) = f(*skeleton, *bone),
        _ => {}
    }
}

/// What makes two constraints "the same" once their references agree.
fn constraint_signature(c: &IrConstraint) -> Value {
    serde_json::json!({ "enabled": c.enabled, "influence": c.influence, "kind": c.kind, "properties": c.properties })
}

/// Rewrite `{"$bw": "bone", skeleton, id}` references anywhere in `v`.
fn remap_bone_refs(v: &mut Value, f: &impl Fn(u64, u64) -> (u64, u64)) {
    match v {
        Value::Object(m) => {
            if m.get("$bw").and_then(Value::as_str) == Some("bone")
                && let (Some(s), Some(id)) = (m.get("skeleton").and_then(Value::as_u64), m.get("id").and_then(Value::as_u64))
            {
                let (s, id) = f(s, id);
                m.insert("skeleton".into(), s.into());
                m.insert("id".into(), id.into());
            }
            m.values_mut().for_each(|x| remap_bone_refs(x, f));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| remap_bone_refs(x, f)),
        _ => {}
    }
}

/// Fold skeleton `b` into skeleton `a` in a copy of `cur`.
fn try_merge(cur: &SkeletonSet, a: SkeletonId, b: SkeletonId, world_of: &HashMap<SkeletonId, Mat4>, tol: f64) -> Result<(SkeletonSet, Stats), Skip> {
    let mut w = cur.clone();
    let ia = w.skeletons.iter().position(|s| s.id == a).expect("base exists");
    let ib = w.skeletons.iter().position(|s| s.id == b).expect("skeleton exists");
    let (sa, sb) = (w.skeletons[ia].clone(), w.skeletons[ib].clone());
    let (pos_a, pos_b) = (ia, ib);
    let mut stats = Stats::default();

    if mat4_max_abs_diff(&world_of[&a], &world_of[&b]) > tol {
        return Err(skip("SKELETON_WORLD_DIFFERS", "the two skeletons are carried at different world transforms"));
    }
    // Paths must name one bone each, or "the same bone" is ambiguous.
    for (sk, label) in [(&sa, "the first"), (&sb, "the second")] {
        let mut seen = BTreeSet::new();
        if let Some(dup) = (0..sk.bones.len()).map(|i| path_of(sk, i)).find(|p| !seen.insert(p.clone())) {
            return Err(skip("BONE_PATH_NOT_UNIQUE", format!("{label} skeleton has two bones with the path '{}'", dup.join("/"))));
        }
    }

    // Bone maps: B's bone index -> merged index, B's bone id -> merged id.
    let paths_a: HashMap<Vec<String>, usize> = (0..sa.bones.len()).map(|i| (path_of(&sa, i), i)).collect();
    let mut merged_bones = sa.bones.clone();
    let mut used: BTreeSet<u32> = sa.bones.iter().map(|x| x.id).collect();
    let mut idx_map = vec![usize::MAX; sb.bones.len()];
    let mut id_map: BTreeMap<u32, u32> = BTreeMap::new();
    let mut unified_pairs: Vec<(usize, usize)> = Vec::new();
    for (j, bone) in sb.bones.iter().enumerate() {
        match paths_a.get(&path_of(&sb, j)) {
            Some(&i) => {
                idx_map[j] = i;
                id_map.insert(bone.id, sa.bones[i].id);
                unified_pairs.push((i, j));
                stats.unified += 1;
            }
            None => {
                let id = if used.contains(&bone.id) { used.iter().next_back().map_or(0, |m| m + 1) } else { bone.id };
                used.insert(id);
                let parent = match bone.parent_index {
                    p if p < 0 => -1,
                    p if (p as usize) < j && idx_map[p as usize] != usize::MAX => idx_map[p as usize] as i32,
                    _ => return Err(skip("SKELETON_INVALID", format!("bone '{}' has a parent that does not come before it", bone.name))),
                };
                idx_map[j] = merged_bones.len();
                id_map.insert(bone.id, id);
                merged_bones.push(IrBone { id, parent_index: parent, ..bone.clone() });
                stats.added += 1;
            }
        }
    }
    for &(i, j) in &unified_pairs {
        let partner = sb.bones[j].symmetry_partner.and_then(|p| id_map.get(&p).copied());
        if let Some((code, reason)) = bone_difference(&sa.bones[i], &sb.bones[j], partner, tol) {
            return Err(skip(code, reason));
        }
    }
    for b in merged_bones.iter_mut().skip(sa.bones.len()) {
        b.symmetry_partner = b.symmetry_partner.and_then(|p| id_map.get(&p).copied());
    }
    let unified_a_ids: BTreeSet<u32> = unified_pairs.iter().map(|&(i, _)| sa.bones[i].id).collect();
    let mut merged = IrSkeleton { id: a, name: sa.name.clone(), bones: merged_bones, root_count: 0 };
    merged.recount_roots();
    let fill = ibm_fill(&merged);

    // Reference mapping shared by constraints, drivers and sets.
    let bad = Cell::new(false);
    let map_ref = |s: SkeletonId, id: u32| -> (SkeletonId, u32) {
        if s != b {
            return (s, id);
        }
        match id_map.get(&id) {
            Some(&m) => (a, m),
            None => {
                bad.set(true);
                (s, id)
            }
        }
    };

    // Skins.
    for (mesh, skin) in w.skins.iter_mut() {
        let Some(s) = skin.as_mut() else { continue };
        if s.skeleton == a {
            if s.inverse_bind_matrices.len() != sa.bones.len() {
                return Err(skip(
                    "SKIN_INVALID",
                    format!("mesh {mesh} has {} inverse bind matrices for {} bones", s.inverse_bind_matrices.len(), sa.bones.len()),
                ));
            }
            s.inverse_bind_matrices.extend_from_slice(&fill[sa.bones.len()..]);
        } else if s.skeleton == b {
            if s.inverse_bind_matrices.len() != sb.bones.len() {
                return Err(skip(
                    "SKIN_INVALID",
                    format!("mesh {mesh} has {} inverse bind matrices for {} bones", s.inverse_bind_matrices.len(), sb.bones.len()),
                ));
            }
            let mut ibm = fill.clone();
            for (j, m) in s.inverse_bind_matrices.iter().enumerate() {
                ibm[idx_map[j]] = *m;
            }
            for infl in s.influences_per_vertex.iter_mut() {
                for i in infl.iter_mut() {
                    match idx_map.get(i.bone_index as usize) {
                        Some(&k) => i.bone_index = k as u32,
                        None => {
                            return Err(skip(
                                "SKIN_INVALID",
                                format!("mesh {mesh} has an influence on bone index {} of {} bones", i.bone_index, sb.bones.len()),
                            ));
                        }
                    }
                }
            }
            s.inverse_bind_matrices = ibm;
            s.skeleton = a;
        }
    }
    for (_, sk) in w.node_skeletons.iter_mut() {
        if *sk == Some(b) {
            *sk = Some(a);
        }
    }
    for r in w.rig.rigid.iter_mut() {
        if r.skeleton == b {
            let (s, id) = map_ref(r.skeleton, r.bone_id);
            (r.skeleton, r.bone_id) = (s, id);
        }
    }

    // Constraints: remap, then the copies on shared bones must agree.
    let origin_b: BTreeSet<u32> = w.rig.constraints.iter().filter(|c| c.owner.skeleton == b).map(|c| c.id).collect();
    for c in w.rig.constraints.iter_mut() {
        let (s, bone) = map_ref(c.owner.skeleton, c.owner.bone);
        c.owner = BoneKey { skeleton: s, bone };
        map_kind(&mut c.kind, &map_ref);
    }
    type Sigs = (Vec<Value>, Vec<(u32, Value)>);
    let mut on_shared: BTreeMap<u32, Sigs> = BTreeMap::new();
    for c in &w.rig.constraints {
        if c.owner.skeleton == a && unified_a_ids.contains(&c.owner.bone) {
            let e = on_shared.entry(c.owner.bone).or_default();
            if origin_b.contains(&c.id) {
                e.1.push((c.id, constraint_signature(c)));
            } else {
                e.0.push(constraint_signature(c));
            }
        }
    }
    let mut drop_constraints: BTreeSet<u32> = BTreeSet::new();
    for (bone, (from_a, from_b)) in &on_shared {
        let mut want = from_a.clone();
        for (id, sig) in from_b {
            match want.iter().position(|x| x == sig) {
                Some(p) => {
                    want.remove(p);
                    drop_constraints.insert(*id);
                }
                None => return Err(skip("CONSTRAINT_CONFLICT", format!("bone id {bone} has constraints on one copy that the other copy does not have"))),
            }
        }
        if !want.is_empty() {
            return Err(skip("CONSTRAINT_CONFLICT", format!("bone id {bone} has constraints on one copy that the other copy does not have")));
        }
    }
    stats.duplicates += drop_constraints.len();
    w.rig.constraints.retain(|c| !drop_constraints.contains(&c.id));

    // Selection sets: references remapped, repeats removed.
    for set in w.rig.selection_sets.iter_mut() {
        remap_set(set, &map_ref);
    }
    // Expressions: offsets on shared bones must agree.
    for x in w.rig.expressions.iter_mut() {
        stats.duplicates += remap_expression(x, a, b, &unified_a_ids, &map_ref)?;
    }
    if bad.get() {
        return Err(skip("REFERENCE_INVALID", "something refers to a bone of the second skeleton that does not exist"));
    }

    // Clips.
    for clip in w.animations.iter_mut() {
        stats.duplicates += remap_clip(clip, a, b, &id_map, &unified_a_ids)?;
    }

    // Extension bag: keys and references name skeletons by position.
    let skeleton_pos_before: HashMap<SkeletonId, usize> = cur.skeletons.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    w.skeletons[pos_a] = merged;
    w.skeletons.remove(pos_b);
    let skeleton_pos_after: HashMap<SkeletonId, usize> = w.skeletons.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let (old_a, old_b) = (skeleton_pos_before[&a], skeleton_pos_before[&b]);
    let new_pos = |old: usize| -> Option<usize> {
        if old == old_b {
            return skeleton_pos_after.get(&a).copied();
        }
        let id = cur.skeletons.get(old)?.id;
        skeleton_pos_after.get(&id).copied()
    };
    let bone_pos = |old: u64, id: u64| -> (u64, u64) {
        let Some(n) = new_pos(old as usize) else { return (old, id) };
        let id = if old as usize == old_b { id_map.get(&(id as u32)).map_or(id, |m| u64::from(*m)) } else { id };
        (n as u64, id)
    };
    let _ = old_a;
    stats.duplicates += remap_extensions(&mut w.extensions, &new_pos, &bone_pos, old_b)?;
    Ok((w, stats))
}

fn remap_set(set: &mut SelectionSet, f: &impl Fn(SkeletonId, u32) -> (SkeletonId, u32)) {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(set.bones.len());
    for k in &set.bones {
        let (skeleton, bone) = f(k.skeleton, k.bone);
        if seen.insert((skeleton, bone)) {
            out.push(BoneKey { skeleton, bone });
        }
    }
    set.bones = out;
}

/// Remap an expression's bone offsets; returns the duplicates dropped.
fn remap_expression(
    x: &mut IrExpression,
    a: SkeletonId,
    b: SkeletonId,
    unified_a: &BTreeSet<u32>,
    f: &impl Fn(SkeletonId, u32) -> (SkeletonId, u32),
) -> Result<usize, Skip> {
    let before = x.bones.clone();
    for o in x.bones.iter_mut() {
        (o.skeleton, o.bone) = f(o.skeleton, o.bone);
    }
    // An offset on a shared bone must be on both copies and equal.
    let from_b: BTreeSet<u32> = before.iter().zip(&x.bones).filter(|(old, _)| old.skeleton == b).map(|(_, new)| new.bone).collect();
    let mut kept: Vec<bw_ir::BonePoseOffset> = Vec::with_capacity(x.bones.len());
    let mut dropped = 0;
    for (old, new) in before.iter().zip(&x.bones) {
        let shared = new.skeleton == a && unified_a.contains(&new.bone);
        if shared && !(from_b.contains(&new.bone) && x.bones.iter().zip(&before).any(|(o, p)| o.skeleton == a && o.bone == new.bone && p.skeleton == a)) {
            return Err(skip("EXPRESSION_CONFLICT", format!("expression '{}' moves a shared bone on one copy only", x.name)));
        }
        match kept.iter().find(|k| k.skeleton == new.skeleton && k.bone == new.bone) {
            Some(k) if k.offset == new.offset => dropped += 1,
            Some(_) => return Err(skip("EXPRESSION_CONFLICT", format!("expression '{}' moves a shared bone differently on the two copies", x.name))),
            None => kept.push(*new),
        }
        let _ = old;
    }
    x.bones = kept;
    Ok(dropped)
}

/// Retarget clip channels of `b` onto `a`; shared-bone channels must agree.
fn remap_clip(clip: &mut IrAnimationClip, a: SkeletonId, b: SkeletonId, id_map: &BTreeMap<u32, u32>, unified_a: &BTreeSet<u32>) -> Result<usize, Skip> {
    let mut out: Vec<IrAnimChannel> = Vec::with_capacity(clip.channels.len());
    let mut dropped = 0;
    // (merged bone id, path) of shared bones already written from copy A.
    let mut from_a: Vec<usize> = Vec::new();
    for c in &clip.channels {
        if let AnimTarget::Bone { skeleton, bone_id } = c.target
            && skeleton == a
            && unified_a.contains(&bone_id)
        {
            from_a.push(out.len());
        }
        out.push(c.clone());
    }
    let mut result: Vec<IrAnimChannel> = Vec::with_capacity(out.len());
    let mut matched: BTreeSet<usize> = BTreeSet::new();
    for c in out.iter() {
        match c.target {
            AnimTarget::Bone { skeleton, bone_id } if skeleton == b => {
                let Some(&m) = id_map.get(&bone_id) else {
                    return Err(skip("REFERENCE_INVALID", format!("clip '{}' animates a bone of the second skeleton that does not exist", clip.name)));
                };
                let mut moved = c.clone();
                moved.target = AnimTarget::Bone { skeleton: a, bone_id: m };
                if unified_a.contains(&m) {
                    let twin =
                        from_a.iter().copied().find(|&k| matches!(out[k].target, AnimTarget::Bone { bone_id: x, .. } if x == m) && out[k].path == c.path);
                    match twin {
                        Some(k) if channel_eq(&out[k], &moved) => {
                            matched.insert(k);
                            dropped += 1;
                        }
                        Some(_) => {
                            return Err(skip("ANIMATION_CONFLICT", format!("clip '{}' animates a shared bone differently on the two copies", clip.name)));
                        }
                        None => return Err(skip("ANIMATION_ONE_SIDED", format!("clip '{}' animates a shared bone on the second copy only", clip.name))),
                    }
                } else {
                    result.push(moved);
                }
            }
            _ => result.push(c.clone()),
        }
    }
    // A shared bone animated on copy A with no twin on copy B.
    for &k in &from_a {
        if !matched.contains(&k) {
            return Err(skip("ANIMATION_ONE_SIDED", format!("clip '{}' animates a shared bone on the first copy only", clip.name)));
        }
    }
    clip.channels = result;
    Ok(dropped)
}

/// Rename extension keys and references that name skeleton positions.
fn remap_extensions(
    bag: &mut BTreeMap<String, Value>,
    new_pos: &impl Fn(usize) -> Option<usize>,
    bone_pos: &impl Fn(u64, u64) -> (u64, u64),
    old_b: usize,
) -> Result<usize, Skip> {
    let old = std::mem::take(bag);
    let mut dropped = 0;
    for (key, mut value) in old {
        remap_bone_refs(&mut value, &|s, id| bone_pos(s, id));
        let parts: Vec<&str> = key.split(':').collect();
        let new_key = match parts.as_slice() {
            // <ns>:bone:<skeleton>:<bone id>:<rest...>
            [ns, "bone", s, id, rest @ ..] if !rest.is_empty() && s.parse::<usize>().is_ok() && id.parse::<u64>().is_ok() => {
                let s: usize = s.parse().unwrap_or_default();
                let id: u64 = id.parse().unwrap_or_default();
                match new_pos(s) {
                    Some(n) => {
                        let (_, id) = bone_pos(s as u64, id);
                        format!("{ns}:bone:{n}:{id}:{}", rest.join(":"))
                    }
                    None => key.clone(),
                }
            }
            // <ns>:skin|skeleton:<skeleton>:<rest...>
            [ns, kind @ ("skin" | "skeleton"), s, rest @ ..] if !rest.is_empty() && s.parse::<usize>().is_ok() => {
                let s: usize = s.parse().unwrap_or_default();
                match new_pos(s) {
                    // The second skeleton's own entries keep their identity under the first.
                    Some(n) if s == old_b => format!("{ns}:{kind}:{n}:from{s}:{}", rest.join(":")),
                    Some(n) => format!("{ns}:{kind}:{n}:{}", rest.join(":")),
                    None => key.clone(),
                }
            }
            _ => key.clone(),
        };
        match bag.get(&new_key) {
            Some(existing) if *existing == value => dropped += 1,
            Some(_) => return Err(skip("EXTENSION_CONFLICT", format!("extension entry '{new_key}' exists with different data"))),
            None => {
                bag.insert(new_key, value);
            }
        }
    }
    Ok(dropped)
}

#[cfg(test)]
#[path = "skeleton_merge_tests.rs"]
mod tests;