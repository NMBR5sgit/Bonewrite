//! Retargeting and resampling of animation clips (ADR-0055).
//!
//! * [`auto_map`] builds a [`BoneMap`] (target bone -> source bone). User
//!   overrides come first, then, in priority order: both bones carry the
//!   same `standard_map["humanoid"]` name; the same humanoid name where at
//!   least one side is inferred from a known naming convention
//!   ([`humanoid_alias`]); the same normalised name and side
//!   ([`name_key`]); the common ancestor of the mapped legs (hips) and of
//!   the shoulders or upper arms (chest); the same name ignoring trailing
//!   digits. Each source bone is claimed by at most one automatic rule.
//! * [`retarget_clip`] transfers a clip from a source skeleton to a target
//!   skeleton by world-space rotation deltas relative to the rest poses:
//!
//!   `delta(t) = Rs_world(t) * Rs_world_rest^-1`
//!   `Rt_world(t) = delta(t) * C * Rt_world_rest`
//!   `Rt_local(t) = Rt_parent_world(t)^-1 * Rt_world(t)`
//!
//!   where `C` turns the target bone's rest direction onto the source
//!   bone's rest direction (`align_rest`, identity when off or when the
//!   bone has no mapped child). Target bones are processed parents first;
//!   unmapped bones keep their rest local transform and follow their
//!   parent. The root (the bone mapped as humanoid `hips`, else the first
//!   mapped bone without a mapped ancestor) also follows the source root:
//!   horizontally by its world displacement from rest, vertically by its
//!   height above the ground (source: the lowest joint at the clip's first
//!   key; target: the lowest rest joint), converted between the scenes'
//!   units and scaled by the hip-height ratio (hip height above the lowest
//!   rest joint, in metres) or `root_scale`.
//! * [`resample_clip`] bakes every channel at a fixed rate with the IR
//!   channel sampler ([`IrAnimChannel::sample`]).
//!
//! Everything is deterministic: fixed iteration order, no hashing, no
//! threads.

use crate::clip::{MAX_BAKE_KEYS, sample_clip};
use crate::constraints::skeleton_node_world;
use crate::foot_lock::{FootLockOptions, FootLockReport, continuous_sign, lock_contacts};
use crate::pose::{Pose, node_world_matrices};
use bw_ir::{AnimPath, AnimTarget, BoneSide, ConstraintKind, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrScene, IrSkeleton, Target};
use bw_math::{
    Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_angle, quat_conj,
    quat_from_to, quat_mul, quat_normalize, scale, sub,
};
use std::collections::BTreeMap;
use std::fmt;

/// A torso bone's (spine, chest, upper chest, neck, head) source rest
/// direction (towards the next midline bone) farther than this from the
/// source character's up, while the target's is within it, is taken as a
/// misplaced joint, not a pose: the bone is aligned to the up instead
/// (owner report, 1.12.7: a Mixamo rig with its `Head` joint 11 cm behind
/// the neck tipped the neck 77 degrees). Degrees.
pub const TORSO_REST_MAX_DEGREES: f64 = 45.0;



/// Humanoid names of the torso chain [`TORSO_REST_MAX_DEGREES`] applies to.
const TORSO: [&str; 5] = ["spine", "chest", "upperChest", "neck", "head"];

/// Most keys a retarget or resample may produce per channel.
pub const MAX_RETARGET_KEYS: usize = MAX_BAKE_KEYS;

/// A retarget or resample that cannot run, with a stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetargetError {
    pub code: &'static str,
    pub message: String,
}

impl RetargetError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

impl fmt::Display for RetargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RetargetError {}

// ------------------------------------------------------------------ naming

/// The part of a bone name after the last namespace separator (`:` or
/// `|`): `mixamorig:LeftArm` -> `LeftArm`, `Armature|Hips` -> `Hips`. A name
/// that ends in a separator is kept whole.
pub fn strip_namespace(name: &str) -> &str {
    match name.rsplit([':', '|']).next() {
        Some(last) if !last.is_empty() => last,
        _ => name,
    }
}

fn side_letter(c: u8) -> Option<BoneSide> {
    match c {
        b'L' | b'l' => Some(BoneSide::Left),
        b'R' | b'r' => Some(BoneSide::Right),
        _ => None,
    }
}

fn is_sep(c: u8) -> bool {
    matches!(c, b'.' | b'_' | b'-' | b' ')
}

/// The side a name carries and the name without it. The rules are the ones
/// `bw_core::rig_tools::mirror_name` flips (spec §6.2.3): a `.L/.R`, `_l/_r`,
/// `-L/-R` or ` L/ R` suffix, an `L_`/`R_` style prefix, or the words
/// `Left`/`Right` (any case; lowercase only at a word start). A core test
/// keeps the two in step.
pub fn split_side(name: &str) -> (BoneSide, String) {
    let b = name.as_bytes();
    if b.len() >= 2
        && is_sep(b[b.len() - 2])
        && let Some(s) = side_letter(b[b.len() - 1])
    {
        return (s, name[..name.len() - 2].to_string());
    }
    if b.len() >= 2
        && is_sep(b[1])
        && let Some(s) = side_letter(b[0])
    {
        return (s, name[2..].to_string());
    }
    for word in ["LEFT", "RIGHT", "Left", "Right", "left", "right"] {
        let mut from = 0;
        while let Some(pos) = name[from..].find(word).map(|p| p + from) {
            let lower = word.starts_with(|c: char| c.is_ascii_lowercase());
            let at_start = pos == 0 || !name[..pos].ends_with(|c: char| c.is_ascii_alphabetic());
            if !lower || at_start {
                let side = if word.eq_ignore_ascii_case("left") { BoneSide::Left } else { BoneSide::Right };
                return (side, format!("{}{}", &name[..pos], &name[pos + word.len()..]));
            }
            from = pos + word.len();
        }
    }
    (BoneSide::None, name.to_string())
}

/// Lowercase ASCII letters and digits only.
fn squash(s: &str) -> String {
    s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// The name-match key of a bone: its side (from the name, else from
/// `IrBone::side` when that is left or right) and its squashed stem, after
/// [`strip_namespace`]. `upperarm.L`, `UpperArm_l` and `mixamorig:LeftUpperArm`
/// all give `(Left, "upperarm")`.
pub fn name_key(bone: &IrBone) -> (BoneSide, String) {
    let (side, stem) = split_side(strip_namespace(&bone.name));
    let side = match side {
        BoneSide::None if matches!(bone.side, BoneSide::Left | BoneSide::Right) => bone.side,
        s => s,
    };
    (side, squash(&stem))
}

/// Unsided stems of common naming conventions (Mixamo, most BVH files,
/// Unreal-style names) and their VRM 1.0 humanoid name.
const CENTER_ALIASES: [(&str, &str); 10] = [
    ("hips", "hips"),
    ("pelvis", "hips"),
    ("spine", "spine"),
    ("spine1", "chest"),
    ("spine2", "upperChest"),
    ("chest", "chest"),
    ("upperchest", "upperChest"),
    ("neck", "neck"),
    ("head", "head"),
    ("jaw", "jaw"),
];

/// Sided stems and the VRM 1.0 humanoid name without its `left`/`right`
/// prefix (Mixamo `LeftArm` is the upper arm, `LeftForeArm` the lower arm,
/// `LeftUpLeg` the thigh and `LeftLeg` the shin).
const SIDED_ALIASES: [(&str, &str); 35] = [
    ("shoulder", "Shoulder"),
    ("clavicle", "Shoulder"),
    ("arm", "UpperArm"),
    ("upperarm", "UpperArm"),
    ("forearm", "LowerArm"),
    ("lowerarm", "LowerArm"),
    ("hand", "Hand"),
    ("upleg", "UpperLeg"),
    ("upperleg", "UpperLeg"),
    ("thigh", "UpperLeg"),
    ("leg", "LowerLeg"),
    ("lowerleg", "LowerLeg"),
    ("shin", "LowerLeg"),
    ("calf", "LowerLeg"),
    ("foot", "Foot"),
    ("toebase", "Toes"),
    ("toes", "Toes"),
    ("toe", "Toes"),
    ("eye", "Eye"),
    ("handthumb1", "ThumbMetacarpal"),
    ("handthumb2", "ThumbProximal"),
    ("handthumb3", "ThumbDistal"),
    ("handindex1", "IndexProximal"),
    ("handindex2", "IndexIntermediate"),
    ("handindex3", "IndexDistal"),
    ("handmiddle1", "MiddleProximal"),
    ("handmiddle2", "MiddleIntermediate"),
    ("handmiddle3", "MiddleDistal"),
    ("handring1", "RingProximal"),
    ("handring2", "RingIntermediate"),
    ("handring3", "RingDistal"),
    ("handpinky1", "LittleProximal"),
    ("handpinky2", "LittleIntermediate"),
    ("handpinky3", "LittleDistal"),
    ("handlittle1", "LittleProximal"),
];

/// The VRM 1.0 humanoid name a bone's name implies under a common naming
/// convention, e.g. `mixamorig:LeftForeArm` -> `leftLowerArm`, `Hips` ->
/// `hips`. `None` when the name is not in the tables.
pub fn humanoid_alias(bone: &IrBone) -> Option<String> {
    let (side, stem) = name_key(bone);
    match side {
        BoneSide::Left | BoneSide::Right => {
            let prefix = if side == BoneSide::Left { "left" } else { "right" };
            SIDED_ALIASES.iter().find(|(k, _)| *k == stem).map(|(_, v)| format!("{prefix}{v}"))
        }
        _ => CENTER_ALIASES.iter().find(|(k, _)| *k == stem).map(|(_, v)| (*v).to_string()),
    }
}

pub(crate) fn humanoid_explicit(bone: &IrBone) -> Option<&str> {
    bone.standard_map.get("humanoid").map(String::as_str).filter(|s| !s.is_empty())
}

// ------------------------------------------------------------------ bone map

/// Why a target bone is mapped to its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MapRule {
    /// Chosen by the user.
    Override,
    /// Both bones carry the same `standard_map["humanoid"]` name.
    Humanoid,
    /// The same humanoid name, at least one inferred by [`humanoid_alias`].
    HumanoidAlias,
    /// The same [`name_key`], or failing that the same key without
    /// trailing digits.
    Name,
    /// The common ancestor of two mapped left/right bones (legs: hips;
    /// shoulders or upper arms: chest).
    Structure,
}

impl MapRule {
    pub const ALL: [MapRule; 5] = [Self::Override, Self::Humanoid, Self::HumanoidAlias, Self::Name, Self::Structure];
    pub fn id(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Humanoid => "humanoid",
            Self::HumanoidAlias => "humanoid_alias",
            Self::Name => "name",
            Self::Structure => "structure",
        }
    }
}

/// One target bone and its source.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntry {
    pub target_bone: u32,
    pub target_name: String,
    pub source_bone: Option<u32>,
    pub source_name: Option<String>,
    /// `None` when unmapped.
    pub rule: Option<MapRule>,
}

/// Target bone -> source bone, one entry per target bone in bone order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BoneMap {
    pub entries: Vec<MapEntry>,
}

impl BoneMap {
    pub fn source_of(&self, target_bone: u32) -> Option<u32> {
        self.entries.iter().find(|e| e.target_bone == target_bone).and_then(|e| e.source_bone)
    }
    pub fn mapped(&self) -> usize {
        self.entries.iter().filter(|e| e.source_bone.is_some()).count()
    }
    pub fn count(&self, rule: MapRule) -> usize {
        self.entries.iter().filter(|e| e.rule == Some(rule)).count()
    }
}

struct MapState {
    src_of: Vec<Option<(usize, MapRule)>>,
    fixed: Vec<bool>,
    claimed: Vec<bool>,
}

impl MapState {
    /// One rule: each unmapped, unfixed target bone takes the first
    /// unclaimed source bone (in bone order) with the same key.
    fn pass(&mut self, rule: MapRule, key_t: &dyn Fn(usize) -> Option<String>, key_s: &dyn Fn(usize) -> Option<String>) {
        let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for si in 0..self.claimed.len() {
            if let Some(k) = key_s(si) {
                index.entry(k).or_default().push(si);
            }
        }
        for ti in 0..self.src_of.len() {
            if self.fixed[ti] || self.src_of[ti].is_some() {
                continue;
            }
            let Some(k) = key_t(ti) else { continue };
            if let Some(si) = index.get(&k).and_then(|v| v.iter().copied().find(|&si| !self.claimed[si])) {
                self.src_of[ti] = Some((si, rule));
                self.claimed[si] = true;
            }
        }
    }
}

/// The nearest bone that is an ancestor of both `a` and `b` (indices).
fn common_ancestor(sk: &IrSkeleton, a: usize, b: usize) -> Option<usize> {
    let mut up = parent_of(sk, a);
    while let Some(p) = up {
        if is_ancestor(sk, p, b) {
            return Some(p);
        }
        up = parent_of(sk, p);
    }
    None
}

/// Map `target` bones to `source` bones. `overrides` (target bone id ->
/// source bone id, `None` = keep unmapped) win over every automatic rule.
pub fn auto_map(source: &IrSkeleton, target: &IrSkeleton, overrides: &BTreeMap<u32, Option<u32>>) -> Result<BoneMap, RetargetError> {
    let mut src_of: Vec<Option<(usize, MapRule)>> = vec![None; target.bones.len()];
    let mut fixed = vec![false; target.bones.len()];
    let mut claimed = vec![false; source.bones.len()];
    for (t, s) in overrides {
        let ti = target.index_of(*t).ok_or_else(|| {
            RetargetError::new("RETARGET_OVERRIDE_INVALID", format!("the map names target bone id {t}, which skeleton '{}' does not have", target.name))
        })?;
        fixed[ti] = true;
        if let Some(s) = s {
            let si = source.index_of(*s).ok_or_else(|| {
                RetargetError::new("RETARGET_OVERRIDE_INVALID", format!("the map names source bone id {s}, which skeleton '{}' does not have", source.name))
            })?;
            src_of[ti] = Some((si, MapRule::Override));
            claimed[si] = true;
        }
    }
    let explicit_t: Vec<Option<&str>> = target.bones.iter().map(humanoid_explicit).collect();
    let explicit_s: Vec<Option<&str>> = source.bones.iter().map(humanoid_explicit).collect();
    let human_t: Vec<Option<String>> = target.bones.iter().zip(&explicit_t).map(|(b, e)| e.map(str::to_string).or_else(|| humanoid_alias(b))).collect();
    let human_s: Vec<Option<String>> = source.bones.iter().zip(&explicit_s).map(|(b, e)| e.map(str::to_string).or_else(|| humanoid_alias(b))).collect();
    let names_t: Vec<(BoneSide, String)> = target.bones.iter().map(name_key).collect();
    let names_s: Vec<(BoneSide, String)> = source.bones.iter().map(name_key).collect();

    let mut st = MapState { src_of, fixed, claimed };
    st.pass(MapRule::Humanoid, &|ti| explicit_t[ti].map(str::to_string), &|si| explicit_s[si].map(str::to_string));
    st.pass(MapRule::HumanoidAlias, &|ti| human_t[ti].clone(), &|si| human_s[si].clone());
    let name_of = |k: &(BoneSide, String)| (!k.1.is_empty()).then(|| format!("{:?}/{}", k.0, k.1));
    st.pass(MapRule::Name, &|ti| name_of(&names_t[ti]), &|si| name_of(&names_s[si]));
    // Structure: the bone joining the two legs is the hips, the bone joining
    // the two shoulders (else upper arms) the chest, whatever their names.
    for pair in [["leftUpperLeg", "rightUpperLeg"], ["leftShoulder", "rightShoulder"], ["leftUpperArm", "rightUpperArm"]] {
        let find = |human: &[Option<String>], name: &str| human.iter().position(|h| h.as_deref() == Some(name));
        let (Some(l), Some(r)) = (find(&human_t, pair[0]), find(&human_t, pair[1])) else { continue };
        let (Some((ls, _)), Some((rs, _))) = (st.src_of[l], st.src_of[r]) else { continue };
        if let (Some(tj), Some(sj)) = (common_ancestor(target, l, r), common_ancestor(source, ls, rs))
            && !st.fixed[tj]
            && st.src_of[tj].is_none()
            && !st.claimed[sj]
        {
            st.src_of[tj] = Some((sj, MapRule::Structure));
            st.claimed[sj] = true;
        }
    }
    // Last: the same name and side ignoring trailing numbering
    // (`neck_01` ~ `Neck`, `spine_02` ~ `Spine`).
    let unnumbered = |k: &(BoneSide, String)| {
        let stem = k.1.trim_end_matches(|c: char| c.is_ascii_digit());
        (!stem.is_empty()).then(|| format!("{:?}/{stem}", k.0))
    };
    st.pass(MapRule::Name, &|ti| unnumbered(&names_t[ti]), &|si| unnumbered(&names_s[si]));
    let src_of = st.src_of;

    let entries = target
        .bones
        .iter()
        .zip(&src_of)
        .map(|(b, m)| MapEntry {
            target_bone: b.id,
            target_name: b.name.clone(),
            source_bone: m.map(|(si, _)| source.bones[si].id),
            source_name: m.map(|(si, _)| source.bones[si].name.clone()),
            rule: m.map(|(_, r)| r),
        })
        .collect();
    Ok(BoneMap { entries })
}

// ------------------------------------------------------------------ options

/// Which pose the source clip is measured against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SourceRest {
    /// The source skeleton's rest pose (for BVH: OFFSETs with zero
    /// rotation, see ADR-0047).
    #[default]
    Rest,
    /// The clip's pose at its first key, for motion files whose first frame
    /// is the reference pose (common for BVH captures).
    FirstFrame,
}

impl SourceRest {
    pub fn id(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::FirstFrame => "first_frame",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "rest" => Some(Self::Rest),
            "first_frame" => Some(Self::FirstFrame),
            _ => None,
        }
    }
}

/// Settings for [`retarget_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct RetargetOptions {
    /// Index into the source scene's skeletons; `None` = the skeleton the
    /// clip animates most bones of.
    pub source_skeleton: Option<usize>,
    /// Index into the target scene's skeletons.
    pub target_skeleton: usize,
    /// Target bone id -> source bone id (`None` = keep unmapped).
    pub overrides: BTreeMap<u32, Option<u32>>,
    /// Keys per second (1..=240); `None` = at the source keys.
    pub fps: Option<f64>,
    /// Remove horizontal (X, Z) root motion.
    pub in_place: bool,
    /// Scale on the root displacement (after unit conversion) instead of
    /// the hip-height ratio.
    pub root_scale: Option<f64>,
    /// Also transfer non-root translation offsets from rest, scaled.
    pub copy_translations: bool,
    /// Turn each mapped bone's rest direction onto the source's before the
    /// transfer, so a T-pose clip on an A-pose rig points the arms the same
    /// way as the source. Not applied with [`SourceRest::FirstFrame`]: there
    /// the first frame is taken to correspond to the target's rest pose.
    pub align_rest: bool,
    pub source_rest: SourceRest,
    /// Source bone id -> where a childless source bone ends, as an offset
    /// in that bone's rest frame (source units), e.g. a BVH End Site. Lets
    /// rest alignment measure the direction of a leaf such as a forearm
    /// whose target still has a child (a hand).
    pub source_ends: BTreeMap<u32, Vec3>,
    /// Name of the new clip; empty = the source clip's name.
    pub name: String,
    /// Contact cleanup of the result (ADR-0071); off by default.
    pub foot_lock: FootLockOptions,
}

impl Default for RetargetOptions {
    fn default() -> Self {
        Self {
            source_skeleton: None,
            target_skeleton: 0,
            overrides: BTreeMap::new(),
            fps: None,
            in_place: false,
            root_scale: None,
            copy_translations: false,
            align_rest: true,
            source_rest: SourceRest::Rest,
            source_ends: BTreeMap::new(),
            name: String::new(),
            foot_lock: FootLockOptions::default(),
        }
    }
}

/// Why a source channel did not contribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IgnoreReason {
    /// Fails `IrAnimChannel::problem` or targets a bone that does not exist.
    Invalid,
    /// Animates a bone of another skeleton.
    OtherSkeleton,
    /// Animates a scene node.
    Node,
    /// Animates morph weights.
    Morph,
    /// Animated bone scale.
    Scale,
    /// Translation of a bone that is not the root or an ancestor of it
    /// (`copy_translations` off).
    Translation,
    /// A bone that is neither mapped nor an ancestor of a mapped bone.
    Unmapped,
}

impl IgnoreReason {
    pub fn id(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::OtherSkeleton => "other_skeleton",
            Self::Node => "node",
            Self::Morph => "morph",
            Self::Scale => "scale",
            Self::Translation => "translation",
            Self::Unmapped => "unmapped",
        }
    }
    pub fn describe(self) -> &'static str {
        match self {
            Self::Invalid => "inconsistent or aimed at a missing bone",
            Self::OtherSkeleton => "on another skeleton of the motion file",
            Self::Node => "on scene nodes (not bones)",
            Self::Morph => "on morph target weights",
            Self::Scale => "animated bone scale",
            Self::Translation => "translation of non-root bones (option copy_translations is off)",
            Self::Unmapped => "on source bones with no target bone",
        }
    }
}

/// How the root displacement scale was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootScaleRule {
    /// Target hip height / source hip height (in metres).
    HipHeight,
    /// `root_scale` option.
    Override,
    /// A hip height was zero: 1 was used.
    Default,
}

/// How a skeleton's forward direction (its facing) was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardCue {
    /// Foot-to-toe bones of the rest pose.
    Toes,
    /// The root's travel over the clip (source only).
    Travel,
    /// The bend of the knees in the clip (source only).
    Knees,
    /// No cue: forward = left x up, as for a character whose left side is
    /// on its anatomical left.
    Assumed,
}

impl ForwardCue {
    pub fn id(self) -> &'static str {
        match self {
            Self::Toes => "toes",
            Self::Travel => "travel",
            Self::Knees => "knees",
            Self::Assumed => "assumed",
        }
    }
}

/// How the source's character frame (left, up, forward) maps onto the
/// target's. Rotation changes and root motion pass through `axes`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameMatch {
    /// The source-to-target change of axes: `axes[j]` is the image of world
    /// axis `j`. A rotation when `mirrored` is false, else a reflection.
    pub axes: [Vec3; 3],
    /// Angle (degrees, about the target's up) from the source's forward to
    /// the target's forward in world space.
    pub turn_degrees: f64,
    /// The target's left side lies on the other side of its facing than
    /// the source's: the transfer mirrors through the target's mid plane.
    pub mirrored: bool,
    pub source_forward: ForwardCue,
    pub target_forward: ForwardCue,
}

impl FrameMatch {
    const IDENTITY: [Vec3; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    fn apply(&self, v: Vec3) -> Vec3 {
        add(add(scale(self.axes[0], v[0]), scale(self.axes[1], v[1])), scale(self.axes[2], v[2]))
    }

    /// `Q R Q^T` for the rotation `q`: the axis maps through `Q` (times
    /// det Q, since an axis is a pseudo-vector), the angle is kept.
    fn rotation(&self, q: Quat) -> Quat {
        let d = if self.mirrored { -1.0 } else { 1.0 };
        let v = scale(self.apply([q[0], q[1], q[2]]), d);
        [v[0], v[1], v[2], q[3]]
    }
}

/// Where the output keys are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sampling {
    /// The union of the key times of the channels used.
    SourceKeys,
    /// A fixed rate (keys per second), plus the clip end.
    Fixed(f64),
}

/// What [`retarget_clip`] did, for the caller's fidelity report.
#[derive(Debug, Clone, PartialEq)]
pub struct RetargetReport {
    pub source_skeleton: usize,
    pub target_skeleton: usize,
    pub map: BoneMap,
    /// Target bones without a source; they keep their rest local transform.
    pub unmapped_targets: Vec<String>,
    /// Source bones animated by the clip whose motion reaches no target.
    pub unmapped_animated_sources: Vec<String>,
    /// Source channels not used, by reason (only non-zero counts).
    pub ignored: Vec<(IgnoreReason, usize)>,
    /// (target bone, source bone) names of the root pair.
    pub root: Option<(String, String)>,
    pub root_scale: f64,
    pub root_scale_rule: RootScaleRule,
    /// Source scene units per target scene unit (1 for two metre scenes).
    pub unit_factor: f64,
    /// Ground heights (world Y, each in its scene's units): the source's
    /// lowest deforming joint at the first key and the target's lowest
    /// deforming rest joint (IK controls and other non-deforming bones do
    /// not count unless every bone is non-deforming).
    pub source_ground: f64,
    pub target_ground: f64,
    /// The character-frame match; `None` when no mapped left/right pair
    /// gives the sides (the skeletons are then taken to face alike).
    pub frame: Option<FrameMatch>,
    /// Unmapped IK target and pole bones keyed to follow the retargeted
    /// chains, so the IK solve reproduces the transferred pose.
    pub ik_followers: Vec<String>,
    /// Enabled constraints that act on retargeted bones and still apply on
    /// top of the clip when Bonewrite evaluates it (name: why).
    pub constraints_active: Vec<String>,
    /// Target bones whose rest direction was aligned (`align_rest`).
    pub aligned: usize,
    /// Torso bones aligned to the character's up because their source's
    /// rest direction was implausible ([`TORSO_REST_MAX_DEGREES`]).
    pub torso_upright: Vec<String>,
    /// Feet rigged ankle -> heel -> shoe tip (a high heel): they keep the
    /// shoe's pitch, take the source foot's heading, and their sole bone is
    /// not driven.
    pub heeled_feet: Vec<String>,
    /// Collarbones that kept their own rest direction on the chest (rest
    /// alignment does not aim them at the source's shoulder bone).
    pub shoulders_kept: Vec<String>,
    /// Target bones that got a translation channel besides the root.
    pub copied_translations: usize,
    pub keys: usize,
    pub start: f32,
    pub end: f32,
    pub sampling: Sampling,
    pub in_place: bool,
    pub source_rest: SourceRest,
    /// What foot locking did; `None` when it was off.
    pub foot_lock: Option<FootLockReport>,
}

/// Result of [`retarget_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct Retargeted {
    pub clip: IrAnimationClip,
    pub report: RetargetReport,
}

// ------------------------------------------------------------------ helpers

fn rot_of(m: &Mat4) -> Quat {
    Trs::from_mat4(m).0.r
}

fn pos_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn linear(m: &Mat4, v: Vec3) -> Vec3 {
    sub(mat4_transform_point(m, v), mat4_transform_point(m, [0.0; 3]))
}

fn qdot(a: Quat, b: Quat) -> f64 {
    a.iter().zip(&b).map(|(x, y)| x * y).sum()
}

/// Scene-space world matrices of skeleton `s` with `locals`.
pub(crate) fn worlds(node: &Mat4, sk: &IrSkeleton, locals: &[Trs]) -> Vec<Mat4> {
    Pose { locals: locals.to_vec() }.world(sk).iter().map(|w| mat4_mul(node, w)).collect()
}

fn parent_of(sk: &IrSkeleton, i: usize) -> Option<usize> {
    usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < i)
}

fn is_ancestor(sk: &IrSkeleton, anc: usize, mut i: usize) -> bool {
    while let Some(p) = parent_of(sk, i) {
        if p == anc {
            return true;
        }
        i = p;
    }
    false
}

/// How an IK target or pole bone is keyed (see `retarget_clip`).
#[derive(Debug, Clone, Copy)]
enum Follow {
    /// At the tail of `owner` (the IK chain's end), turning with it.
    End { owner: usize, len: f64 },
    /// Rigidly with bone `with` (the chain root).
    Rigid { with: usize },
}

/// World and local transform of the IK control `tb` keyed as `f` in the
/// target pose `wt` (scene space; `nt` carries the skeleton).
fn follow_pose(tsk: &IrSkeleton, nt: &Mat4, wt: &[Mat4], wt_rest: &[Mat4], tb: usize, f: Follow) -> (Mat4, Trs) {
    let rest = wt_rest[tb];
    let world = match f {
        Follow::End { owner, len } => {
            let r = quat_mul(quat_mul(rot_of(&wt[owner]), quat_conj(rot_of(&wt_rest[owner]))), rot_of(&rest));
            Trs { t: mat4_transform_point(&wt[owner], [0.0, len, 0.0]), r: quat_normalize(r).unwrap_or(QUAT_IDENTITY), s: Trs::from_mat4(&rest).0.s }.to_mat4()
        }
        Follow::Rigid { with } => mat4_inverse(&wt_rest[with]).map_or(rest, |inv| mat4_mul(&mat4_mul(&wt[with], &inv), &rest)),
    };
    let pw = parent_of(tsk, tb).map_or(*nt, |p| wt[p]);
    let local = mat4_inverse(&pw).map_or(tsk.bones[tb].rest_local, |inv| Trs::from_mat4(&mat4_mul(&inv, &world)).0);
    (world, local)
}

/// Lowest world Y of the deforming bones (all bones when none deforms):
/// their heads and the ends of the childless ones (`ends`, else the tail
/// along +Y), so a toe or a BVH End Site under the ankle counts.
pub(crate) fn lowest_joint(sk: &IrSkeleton, w: &[Mat4], ends: &BTreeMap<u32, Vec3>) -> f64 {
    let any_deform = sk.bones.iter().any(|b| b.deform);
    let mut lo = f64::INFINITY;
    for (i, (m, b)) in w.iter().zip(&sk.bones).enumerate() {
        if !(b.deform || !any_deform) {
            continue;
        }
        lo = lo.min(m[13]);
        if first_child(sk, i).is_none() {
            lo = lo.min(mat4_transform_point(m, ends.get(&b.id).copied().unwrap_or([0.0, b.length, 0.0]))[1]);
        }
    }
    lo
}

/// The side and side-free stem a bone stands for: from its humanoid name
/// (explicit or [`humanoid_alias`]; `leftUpperLeg` -> `(Left, "upperleg")`),
/// else from [`name_key`]. `None` for unsided bones.
fn sided(b: &IrBone) -> Option<(BoneSide, String)> {
    if let Some(h) = humanoid_explicit(b).map(str::to_string).or_else(|| humanoid_alias(b)) {
        return if let Some(r) = h.strip_prefix("left") {
            Some((BoneSide::Left, r.to_ascii_lowercase()))
        } else {
            h.strip_prefix("right").map(|r| (BoneSide::Right, r.to_ascii_lowercase()))
        };
    }
    let (s, stem) = name_key(b);
    matches!(s, BoneSide::Left | BoneSide::Right).then_some((s, stem))
}

fn first_child(sk: &IrSkeleton, b: usize) -> Option<usize> {
    (b + 1..sk.bones.len()).find(|&c| parent_of(sk, c) == Some(b))
}

/// Horizontal (perpendicular to `up`) part of `v`.
fn flat(v: Vec3, up: Vec3) -> Vec3 {
    sub(v, scale(up, dot(v, up)))
}

/// Forward from the rest pose's feet: ankle (foot head) to toe tip. Needs a
/// clearly horizontal direction.
///
/// The tip, not the toe joint: a foot bone may run from the ankle down to
/// the heel, behind the ankle, with the toe bone pointing forward from there
/// (owner report, 1.12.7: every Mixamo clip came out mirrored front to back
/// on such a rig). The tip is the toe's first child, else its tail (local
/// +Y times its length), else the toe joint.
fn toe_cue(sk: &IrSkeleton, w: &[Mat4], up: Vec3) -> Option<Vec3> {
    let mut acc = [0.0; 3];
    for f in 0..sk.bones.len() {
        if sided(&sk.bones[f]).is_none_or(|(_, stem)| stem != "foot") {
            continue;
        }
        let Some(toe) = first_child(sk, f) else { continue };
        let tip = toe_tip(sk, w, toe).unwrap_or_else(|| pos_of(&w[toe]));
        let v = sub(tip, pos_of(&w[f]));
        let h = flat(v, up);
        if length(h) > 0.3 * length(v) {
            acc = add(acc, scale(h, 1.0 / length(h)));
        }
    }
    normalize(acc)
}

/// The tip of toe bone `toe`: its first child, else its tail (local +Y
/// times its length).
fn toe_tip(sk: &IrSkeleton, w: &[Mat4], toe: usize) -> Option<Vec3> {
    if let Some(end) = first_child(sk, toe) {
        return Some(pos_of(&w[end]));
    }
    (sk.bones[toe].length > 1e-9).then(|| mat4_transform_point(&w[toe], [0.0, sk.bones[toe].length, 0.0]))
}

/// Forward from the root's travel over the clip (first to last sample):
/// needs a horizontal distance of at least a quarter of the rest root
/// height above the lowest joint, so in-place clips give no cue.
fn travel_cue(sk: &IrSkeleton, rest: &[Mat4], frames: &[Vec<Mat4>], root: usize, up: Vec3) -> Option<Vec3> {
    let (a, b) = (frames.first()?, frames.last()?);
    let d = flat(sub(pos_of(&b[root]), pos_of(&a[root])), up);
    let h = dot(sub(pos_of(&rest[root]), scale(up, lowest_along(sk, rest, up))), up);
    (h > 0.0 && length(d) > 0.25 * h).then(|| normalize(d)).flatten()
}

/// Lowest coordinate along `up` of the deforming bones (all bones when
/// none deforms).
fn lowest_along(sk: &IrSkeleton, w: &[Mat4], up: Vec3) -> f64 {
    let any_deform = sk.bones.iter().any(|b| b.deform);
    w.iter().zip(&sk.bones).filter(|(_, b)| b.deform || !any_deform).map(|(m, _)| dot(pos_of(m), up)).fold(f64::INFINITY, f64::min)
}

/// Forward from the knees' bend over the clip: the knee lies in front of
/// the hip-to-ankle line. Needs a bend of at least 2% of the leg length on
/// average.
fn knee_cue(sk: &IrSkeleton, frames: &[Vec<Mat4>], up: Vec3) -> Option<Vec3> {
    let knees: Vec<(usize, usize, usize)> = (0..sk.bones.len())
        .filter(|&k| sided(&sk.bones[k]).is_some_and(|(_, stem)| stem == "lowerleg"))
        .filter_map(|k| Some((parent_of(sk, k)?, k, first_child(sk, k)?)))
        .collect();
    let (mut acc, mut legs, mut n) = ([0.0; 3], 0.0, 0usize);
    for w in frames {
        for &(hip, knee, ankle) in &knees {
            let (a, m, e) = (pos_of(&w[hip]), pos_of(&w[knee]), pos_of(&w[ankle]));
            let Some(axis) = normalize(sub(e, a)) else { continue };
            let off = sub(sub(m, a), scale(axis, dot(sub(m, a), axis)));
            acc = add(acc, flat(off, up));
            legs += length(sub(e, a));
            n += 1;
        }
    }
    (n > 0 && length(acc) / n as f64 > 0.02 * legs / n as f64).then(|| normalize(acc)).flatten()
}

/// Orthonormal (left, up, forward) of one skeleton: `forward` is left x up
/// times the handedness the cue gives (+1 without a usable cue).
fn char_frame(left: Vec3, up: Vec3, cue: Option<Vec3>) -> Option<([Vec3; 3], bool)> {
    let up = normalize(up)?;
    let left = normalize(flat(left, up))?;
    let fwd = cross(left, up);
    let usable = cue.filter(|c| dot(*c, fwd).abs() > 0.3);
    let f = match usable {
        Some(c) if dot(c, fwd) < 0.0 => scale(fwd, -1.0),
        _ => fwd,
    };
    Some(([left, up, f], usable.is_some()))
}

/// Times from `start` at `fps` keys per second up to `end`, plus `end` when
/// it is not on the grid. Strictly increasing in f32.
fn grid(start: f32, end: f32, fps: f64) -> Vec<f32> {
    let (s, e) = (start as f64, end as f64);
    let mut out: Vec<f32> = Vec::new();
    let mut k: u64 = 0;
    loop {
        let t = s + k as f64 / fps;
        if t > e + 1e-6 / fps || out.len() > MAX_RETARGET_KEYS {
            break;
        }
        let tf = (t.min(e)) as f32;
        if out.last().is_none_or(|l| tf > *l) {
            out.push(tf);
        }
        k += 1;
    }
    if out.last().is_none_or(|l| end > *l) {
        out.push(end);
    }
    out
}

fn check_fps(fps: f64) -> Result<(), RetargetError> {
    if fps.is_finite() && (1.0..=240.0).contains(&fps) {
        Ok(())
    } else {
        Err(RetargetError::new("RETARGET_OPTION_INVALID", format!("fps {fps} is outside 1..=240")))
    }
}

/// The skeleton the clip animates most bones of (ties: the first).
pub fn animated_skeleton(scene: &IrScene, clip: &IrAnimationClip) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (si, sk) in scene.skeletons.iter().enumerate() {
        let n = clip
            .channels
            .iter()
            .filter(|c| matches!(c.target, AnimTarget::Bone { skeleton, bone_id } if skeleton == sk.id && sk.index_of(bone_id).is_some()))
            .count();
        if n > 0 && best.is_none_or(|(_, b)| n > b) {
            best = Some((si, n));
        }
    }
    best.map(|(si, _)| si)
}

// ------------------------------------------------------------------ retarget

/// Retarget `clip` (of `source`) onto skeleton `opts.target_skeleton` of
/// `target`. Neither scene is changed. See the module docs for the math.
pub fn retarget_clip(source: &IrScene, clip: &IrAnimationClip, target: &IrScene, opts: &RetargetOptions) -> Result<Retargeted, RetargetError> {
    if let Some(f) = opts.fps {
        check_fps(f)?;
    }
    if let Some(r) = opts.root_scale
        && !(r.is_finite() && r > 0.0)
    {
        return Err(RetargetError::new("RETARGET_OPTION_INVALID", format!("root_scale {r} must be a positive number")));
    }
    opts.foot_lock.validate()?;
    for (what, u) in [("source", source.unit_scale_meters), ("target", target.unit_scale_meters)] {
        if !(u.is_finite() && u > 0.0) {
            return Err(RetargetError::new("RETARGET_UNITS_INVALID", format!("the {what} scene's unit scale {u} is not a positive number")));
        }
    }
    let ti = opts.target_skeleton;
    let tsk = target.skeletons.get(ti).filter(|s| !s.bones.is_empty()).ok_or_else(|| {
        RetargetError::new("RETARGET_NO_TARGET_SKELETON", format!("the target scene has no skeleton {ti} with bones ({} skeleton(s))", target.skeletons.len()))
    })?;
    let si = match opts.source_skeleton {
        Some(s) => {
            source
                .skeletons
                .get(s)
                .filter(|k| !k.bones.is_empty())
                .ok_or_else(|| RetargetError::new("RETARGET_NO_SOURCE_SKELETON", format!("the motion has no skeleton {s} with bones")))?;
            s
        }
        None => animated_skeleton(source, clip)
            .ok_or_else(|| RetargetError::new("RETARGET_NO_SOURCE_SKELETON", format!("clip '{}' animates no bone of the motion's skeletons", clip.name)))?,
    };
    let ssk = &source.skeletons[si];
    let map = auto_map(ssk, tsk, &opts.overrides)?;
    if map.mapped() == 0 {
        return Err(RetargetError::new(
            "RETARGET_NOTHING_MAPPED",
            format!("no bone of '{}' maps to a bone of '{}' (no shared humanoid names, known naming convention or names); give a bone map", tsk.name, ssk.name),
        ));
    }

    // Source index per target bone.
    let src_index: Vec<Option<usize>> = map.entries.iter().map(|e| e.source_bone.and_then(|b| ssk.index_of(b))).collect();
    let mapped_src: Vec<usize> = src_index.iter().flatten().copied().collect();

    // The root pair: humanoid hips, else the first mapped bone without a
    // mapped ancestor.
    let hips = (0..tsk.bones.len()).find(|&b| {
        src_index[b].is_some()
            && (humanoid_explicit(&tsk.bones[b]) == Some("hips")
                || (humanoid_explicit(&tsk.bones[b]).is_none() && humanoid_alias(&tsk.bones[b]).as_deref() == Some("hips")))
    });
    let root_t = hips
        .or_else(|| (0..tsk.bones.len()).find(|&b| src_index[b].is_some() && !(0..tsk.bones.len()).any(|a| src_index[a].is_some() && is_ancestor(tsk, a, b))));
    let root_s = root_t.and_then(|b| src_index[b]);

    // Source bones whose motion matters: mapped ones and their ancestors.
    let relevant: Vec<bool> = (0..ssk.bones.len()).map(|j| mapped_src.iter().any(|&m| m == j || is_ancestor(ssk, j, m))).collect();
    let root_chain: Vec<bool> = (0..ssk.bones.len()).map(|j| root_s.is_some_and(|r| r == j || is_ancestor(ssk, j, r))).collect();
    let mapped_flag: Vec<bool> = (0..ssk.bones.len()).map(|j| mapped_src.contains(&j)).collect();

    // Classify the channels.
    let mut ignored: BTreeMap<IgnoreReason, usize> = BTreeMap::new();
    let mut used: Vec<IrAnimChannel> = Vec::new();
    let mut lost: Vec<usize> = Vec::new();
    for ch in &clip.channels {
        let reason = if ch.problem().is_some() {
            Some(IgnoreReason::Invalid)
        } else {
            match ch.target {
                AnimTarget::Node { .. } => Some(IgnoreReason::Node),
                AnimTarget::Morph { .. } => Some(IgnoreReason::Morph),
                AnimTarget::Bone { skeleton, bone_id } => {
                    if skeleton != ssk.id {
                        Some(if source.skeleton(skeleton).is_some_and(|k| k.index_of(bone_id).is_some()) {
                            IgnoreReason::OtherSkeleton
                        } else {
                            IgnoreReason::Invalid
                        })
                    } else {
                        match ssk.index_of(bone_id) {
                            None => Some(IgnoreReason::Invalid),
                            Some(j) => match ch.path {
                                AnimPath::Scale => Some(IgnoreReason::Scale),
                                AnimPath::Weights => Some(IgnoreReason::Invalid),
                                _ if !relevant[j] => {
                                    if !lost.contains(&j) {
                                        lost.push(j);
                                    }
                                    Some(IgnoreReason::Unmapped)
                                }
                                AnimPath::Translation if !(root_chain[j] || (opts.copy_translations && mapped_flag[j])) => Some(IgnoreReason::Translation),
                                _ => None,
                            },
                        }
                    }
                }
            }
        };
        match reason {
            Some(r) => *ignored.entry(r).or_default() += 1,
            None => used.push(ch.clone()),
        }
    }
    if used.is_empty() {
        return Err(RetargetError::new(
            "RETARGET_NOTHING_ANIMATED",
            format!("clip '{}' has no usable rotation or translation keys on the mapped bones of '{}'", clip.name, ssk.name),
        ));
    }
    lost.sort_unstable();
    let used_clip = IrAnimationClip { name: clip.name.clone(), channels: used };

    // Sample times.
    let mut times: Vec<f32> = used_clip.channels.iter().flat_map(|c| c.times.iter().copied()).collect();
    times.sort_by(f32::total_cmp);
    times.dedup();
    let (Some(&start), Some(&end)) = (times.first(), times.last()) else {
        return Err(RetargetError::new("RETARGET_NOTHING_ANIMATED", format!("clip '{}' has no keys on the mapped bones", clip.name)));
    };
    let sampling = match opts.fps {
        Some(f) => {
            times = grid(start, end, f);
            Sampling::Fixed(f)
        }
        None => Sampling::SourceKeys,
    };
    if times.len() > MAX_RETARGET_KEYS {
        return Err(RetargetError::new(
            "RETARGET_TOO_MANY_KEYS",
            format!("{} keys per channel exceed the limit of {MAX_RETARGET_KEYS}; use a lower fps", times.len()),
        ));
    }

    // Rest frames.
    let ns = skeleton_node_world(source, si, &node_world_matrices(source));
    let nt = skeleton_node_world(target, ti, &node_world_matrices(target));
    let src_rest_locals: Vec<Trs> = match opts.source_rest {
        SourceRest::Rest => ssk.bones.iter().map(|b| b.rest_local).collect(),
        SourceRest::FirstFrame => sample_clip(source, &used_clip, start).pose.skeletons[si].locals.clone(),
    };
    let ws_rest = worlds(&ns, ssk, &src_rest_locals);
    let tgt_rest_locals: Vec<Trs> = tsk.bones.iter().map(|b| b.rest_local).collect();
    let wt_rest = worlds(&nt, tsk, &tgt_rest_locals);
    let qs_rest: Vec<Quat> = ws_rest.iter().map(rot_of).collect();

    // Character frames. Left: from each mapped left/right pair of target
    // bones (by the target's labels) to the positions of their sources, so
    // the frame says which source side drives which target side. Up: root
    // to the mapped unsided bones (spine, neck, head). Forward: toes, else
    // (source only) the root's travel, else the knees' bend, else left x up.
    let (frame, up_t) = {
        let (mut lt, mut ls) = ([0.0; 3], [0.0; 3]);
        for l in 0..tsk.bones.len() {
            let Some((BoneSide::Left, stem)) = sided(&tsk.bones[l]) else { continue };
            let Some(r) = (0..tsk.bones.len()).find(|&r| sided(&tsk.bones[r]) == Some((BoneSide::Right, stem.clone()))) else { continue };
            if let (Some(sl), Some(sr)) = (src_index[l], src_index[r]) {
                lt = add(lt, sub(pos_of(&wt_rest[l]), pos_of(&wt_rest[r])));
                ls = add(ls, sub(pos_of(&ws_rest[sl]), pos_of(&ws_rest[sr])));
            }
        }
        // The head and jaw stay out of it while the spine or neck gives it:
        // their joints sit off the body's axis (a jaw in front; in some
        // Mixamo rigs the head joint 11 cm behind the neck).
        let (mut ut, mut us) = ([0.0; 3], [0.0; 3]);
        if let (Some(rt), Some(rs)) = (root_t, root_s) {
            let upper = |b: usize| src_index[b].is_some() && b != rt && sided(&tsk.bones[b]).is_none();
            let face = |b: usize| humanoid_explicit(&tsk.bones[b]).map(str::to_string).or_else(|| humanoid_alias(&tsk.bones[b])).is_some_and(|h| h == "head" || h == "jaw");
            let body_only = (0..tsk.bones.len()).any(|b| upper(b) && !face(b));
            for b in 0..tsk.bones.len() {
                if let Some(j) = src_index[b]
                    && upper(b)
                    && !(body_only && face(b))
                {
                    ut = add(ut, sub(pos_of(&wt_rest[b]), pos_of(&wt_rest[rt])));
                    us = add(us, sub(pos_of(&ws_rest[j]), pos_of(&ws_rest[rs])));
                }
            }
        }
        let or_y = |u: Vec3| if normalize(u).is_some() { u } else { [0.0, 1.0, 0.0] };
        let (ut, us) = (or_y(ut), or_y(us));
        let tcue = normalize(ut).and_then(|u| toe_cue(tsk, &wt_rest, u));
        let scue = normalize(us).and_then(|u| {
            let step = times.len().div_ceil(64).max(1);
            let frames: Vec<Vec<Mat4>> =
                times.iter().step_by(step).map(|&t| worlds(&ns, ssk, &sample_clip(source, &used_clip, t).pose.skeletons[si].locals)).collect();
            toe_cue(ssk, &ws_rest, u)
                .map(|c| (c, ForwardCue::Toes))
                .or_else(|| root_s.and_then(|rs| travel_cue(ssk, &ws_rest, &frames, rs, u)).map(|c| (c, ForwardCue::Travel)))
                .or_else(|| knee_cue(ssk, &frames, u).map(|c| (c, ForwardCue::Knees)))
        });
        let m = match (char_frame(lt, ut, tcue), char_frame(ls, us, scue.map(|c| c.0))) {
            (Some((ft, t_cued)), Some((fs, s_cued))) => {
                // Q = Ft Fs^T: world axis j maps to sum_i fs[i][j] ft[i].
                let axes = [0, 1, 2].map(|j| (0..3).fold([0.0; 3], |acc, i| add(acc, scale(ft[i], fs[i][j]))));
                let mirrored = dot(axes[0], cross(axes[1], axes[2])) < 0.0;
                let (a, b) = (flat(fs[2], ft[1]), flat(ft[2], ft[1]));
                let turn_degrees = dot(cross(a, b), ft[1]).atan2(dot(a, b)).to_degrees();
                let cue_t = if t_cued { ForwardCue::Toes } else { ForwardCue::Assumed };
                let cue_s = if s_cued { scue.map_or(ForwardCue::Assumed, |c| c.1) } else { ForwardCue::Assumed };
                Some(FrameMatch { axes, turn_degrees, mirrored, source_forward: cue_s, target_forward: cue_t })
            }
            _ => None,
        };
        // The target's up; the frame maps the source's up onto it.
        (m, normalize(ut).unwrap_or([0.0, 1.0, 0.0]))
    };
    let fm = frame.unwrap_or(FrameMatch {
        axes: FrameMatch::IDENTITY,
        turn_degrees: 0.0,
        mirrored: false,
        source_forward: ForwardCue::Assumed,
        target_forward: ForwardCue::Assumed,
    });

    // Rest alignment: per mapped target bone, the rotation taking its rest
    // direction (to its first mapped descendant whose source descends from
    // its source) onto the source's. A bone without such a descendant
    // measures its source's recorded end instead (`source_ends`), else takes
    // its parent's turn, so it keeps its rest angle to it.
    let mut aligned = 0usize;
    let mut torso_upright: Vec<String> = Vec::new();
    // A foot in a high-heeled shoe, rigged ankle -> heel -> shoe tip (owner
    // report, 1.12.8): its toe joint is the heel, behind the ankle, and the
    // toe bone is the sole. Aimed at the source's ankle-to-ball, her
    // ankle-to-heel turned the whole foot 95 degrees. Such a foot keeps the
    // shoe's pitch (ankle to tip, taken from the foot whose tip is lowest,
    // the planted one) and takes the source foot's heading; its sole rides
    // the foot rigidly (a source toe bends at the ball, the sole would fold
    // at the heel).
    let fwd_t = toe_cue(tsk, &wt_rest, up_t);
    let heeled: Vec<(usize, usize, Vec3)> = (0..tsk.bones.len())
        .filter_map(|f| {
            let fwd = fwd_t?;
            src_index[f]?;
            sided(&tsk.bones[f]).filter(|(_, stem)| stem == "foot")?;
            let toe = (f + 1..tsk.bones.len()).find(|&c| parent_of(tsk, c) == Some(f) && src_index[c].is_some())?;
            let tip = sub(toe_tip(tsk, &wt_rest, toe)?, pos_of(&wt_rest[f]));
            let joint = sub(pos_of(&wt_rest[toe]), pos_of(&wt_rest[f]));
            (dot(flat(joint, up_t), fwd) < 0.0 && dot(flat(tip, up_t), fwd) > 0.0).then_some((f, toe, tip))
        })
        .collect();
    // Sine of the shoe's angle below the horizontal.
    let heel_drop = heeled
        .iter()
        .min_by(|a, b| dot(add(pos_of(&wt_rest[a.0]), a.2), up_t).total_cmp(&dot(add(pos_of(&wt_rest[b.0]), b.2), up_t)))
        .and_then(|h| normalize(h.2))
        .map_or(0.0, |d| -dot(d, up_t).clamp(-1.0, 1.0));
    let mut heeled_feet: Vec<String> = Vec::new();
    let mut shoulders_kept: Vec<String> = Vec::new();
    let mut fixes: Vec<Quat> = vec![QUAT_IDENTITY; tsk.bones.len()];
    let source_rest_ground = lowest_joint(ssk, &ws_rest, &opts.source_ends);
    let source_rest_span = ws_rest.iter().map(|m| m[13]).fold(f64::NEG_INFINITY, f64::max) - source_rest_ground;
    for b in 0..tsk.bones.len() {
        let Some(j) = src_index[b] else { continue };
        if !opts.align_rest || opts.source_rest == SourceRest::FirstFrame || Some(b) == root_t {
            continue;
        }
        // A midline bone (spine, neck) measures towards the next midline
        // bone, not a collarbone that happens to come first.
        let below = |c: usize| is_ancestor(tsk, b, c) && src_index[c].is_some_and(|cs| is_ancestor(ssk, j, cs));
        let midline = sided(&tsk.bones[b]).is_none();
        let child = (b + 1..tsk.bones.len()).filter(|&c| below(c)).find(|&c| !midline || sided(&tsk.bones[c]).is_none()).or_else(|| (b + 1..tsk.bones.len()).find(|&c| below(c)));
        let torso = humanoid_explicit(&tsk.bones[b]).map(str::to_string).or_else(|| humanoid_alias(&tsk.bones[b])).is_some_and(|h| TORSO.contains(&h.as_str()));
        let measured = child.and_then(|c| {
            let dt = sub(pos_of(&wt_rest[c]), pos_of(&wt_rest[b]));
            // The source direction seen in the target's frame.
            let mut ds = fm.apply(sub(pos_of(&ws_rest[src_index[c]?]), pos_of(&ws_rest[j])));
            // Only along the chain (to a midline bone), and only when the
            // target's own direction is plausible: two odd rigs alike match.
            let off_up = |v: Vec3| normalize(v).map_or(0.0, |d| dot(d, up_t).clamp(-1.0, 1.0).acos());
            let limit = TORSO_REST_MAX_DEGREES.to_radians();
            if torso && sided(&tsk.bones[c]).is_none() && off_up(dt) <= limit && off_up(ds) > limit {
                ds = scale(up_t, length(ds));
                torso_upright.push(tsk.bones[b].name.clone());
            }
            (length(dt) > 1e-9 && length(ds) > 1e-9).then(|| quat_from_to(dt, ds))
        });
        // Else the nearest mapped ancestor's (an unmapped bone in between,
        // e.g. `neck_02` above `head_01`, has none of its own).
        let inherited = {
            let mut up = parent_of(tsk, b);
            while let Some(p) = up.filter(|&p| src_index[p].is_none()) {
                up = parent_of(tsk, p);
            }
            up.map_or(QUAT_IDENTITY, |p| fixes[p])
        };
        // A source leaf with a known end (BVH End Site) whose target still
        // has children (a forearm before an unmapped hand, a foot before
        // toes): the leaf's direction against the mean of the target
        // children, unless that is more than 60 degrees from the inherited
        // turn (a head whose children are a jaw or eyes).
        let leaf = || {
            let off = opts.source_ends.get(&ssk.bones[j].id)?;
            // A planted end (a toe tip on the rest ground) is not posed
            // differently, only placed differently: the foot keeps its
            // parent's turn so it stays flat.
            if mat4_transform_point(&ws_rest[j], *off)[1] - source_rest_ground < 0.02 * source_rest_span {
                return None;
            }
            let kids: Vec<usize> = (b + 1..tsk.bones.len()).filter(|&c| parent_of(tsk, c) == Some(b)).collect();
            if kids.is_empty() {
                return None;
            }
            let mean = scale(kids.iter().fold([0.0; 3], |a, &c| add(a, pos_of(&wt_rest[c]))), 1.0 / kids.len() as f64);
            let dt = sub(mean, pos_of(&wt_rest[b]));
            let ds = fm.apply(linear(&ws_rest[j], *off));
            let f = (length(dt) > 1e-9 && length(ds) > 1e-9).then(|| quat_from_to(dt, ds))?;
            (quat_angle(quat_mul(f, quat_conj(inherited))) <= 60f64.to_radians()).then_some(f)
        };
        let heel = heeled.iter().find(|h| h.0 == b).and_then(|&(_, toe, tip)| {
            let heading = normalize(flat(fm.apply(sub(pos_of(&ws_rest[src_index[toe]?]), pos_of(&ws_rest[j]))), up_t))?;
            let want = sub(scale(heading, (1.0 - heel_drop * heel_drop).max(0.0).sqrt()), scale(up_t, heel_drop));
            heeled_feet.push(tsk.bones[b].name.clone());
            Some(quat_from_to(tip, want))
        });
        // A collarbone keeps its own rest direction on the chest. Rigs
        // disagree on where it starts (the owner's runs from the breastbone
        // back to the shoulder, Mixamo's from the neck base straight out),
        // so matching the source's direction matches a convention, not a
        // pose: aimed at Mixamo's, her shoulders turned 34 degrees forward
        // and down and rolled 35 in every clip, tearing the armpits (owner
        // report, 1.12.9). Rest poses differ in the upper arm, which is
        // still aligned.
        let collarbone = humanoid_explicit(&tsk.bones[b]).map(str::to_string).or_else(|| humanoid_alias(&tsk.bones[b])).is_some_and(|h| h == "leftShoulder" || h == "rightShoulder");
        if collarbone {
            fixes[b] = inherited;
            shoulders_kept.push(tsk.bones[b].name.clone());
            continue;
        }
        fixes[b] = match heel.or(measured).or_else(leaf) {
            Some(f) => {
                if (1.0 - f[3].abs()) > 1e-12 {
                    aligned += 1;
                }
                f
            }
            None => inherited,
        };
    }
    let mut src_index = src_index;
    for &(f, toe, _) in &heeled {
        if heeled_feet.contains(&tsk.bones[f].name) {
            src_index[toe] = None;
        }
    }
    let qt_rest: Vec<Quat> = (0..tsk.bones.len())
        .map(|b| {
            let q = rot_of(&wt_rest[b]);
            quat_normalize(quat_mul(fixes[b], q)).unwrap_or(q)
        })
        .collect();

    // Root displacement scale.
    let none = BTreeMap::new();
    let height = |sk: &IrSkeleton, w: &[Mat4], ends: &BTreeMap<u32, Vec3>, b: usize, u: f64| (w[b][13] - lowest_joint(sk, w, ends)) * u;
    let unit_factor = source.unit_scale_meters / target.unit_scale_meters;
    let (root_scale, root_scale_rule) = match (opts.root_scale, root_t, root_s) {
        (Some(r), _, _) => (r, RootScaleRule::Override),
        (None, Some(rt), Some(rs)) => {
            let (hs, ht) = (height(ssk, &ws_rest, &opts.source_ends, rs, source.unit_scale_meters), height(tsk, &wt_rest, &none, rt, target.unit_scale_meters));
            if hs > 1e-6 && ht > 1e-6 { (ht / hs, RootScaleRule::HipHeight) } else { (1.0, RootScaleRule::Default) }
        }
        _ => (1.0, RootScaleRule::Default),
    };
    let k = root_scale * unit_factor;
    // Grounds: the source's lowest joint or end at the clip's first key (a
    // BVH rest has the hips at the origin and the frames lift them; a rig
    // with its origin at the hips keeps them there), the target's lowest
    // rest joint or end.
    let source_ground = lowest_joint(ssk, &worlds(&ns, ssk, &sample_clip(source, &used_clip, start).pose.skeletons[si].locals), &opts.source_ends);
    let target_ground = lowest_joint(tsk, &wt_rest, &none);
    let copy: Vec<bool> = (0..tsk.bones.len()).map(|b| opts.copy_translations && Some(b) != root_t && src_index[b].is_some()).collect();

    // Constraints. An IK chain (two-bone, FABRIK, CCD) that the transfer
    // moves would be pulled back by a target left at rest when Bonewrite
    // evaluates the clip, so an unmapped target bone that nothing else moves
    // is keyed onto the chain's transferred end (and its rotation follows
    // the end bone), and an unmapped pole bone moves rigidly with the chain
    // root. Every other enabled constraint on a moved bone is reported.
    let moved: Vec<bool> =
        (0..tsk.bones.len()).map(|b| src_index[b].is_some() || (0..tsk.bones.len()).any(|a| src_index[a].is_some() && is_ancestor(tsk, a, b))).collect();
    let mut followers: Vec<(usize, Follow)> = Vec::new();
    let mut constraints_active: Vec<String> = Vec::new();
    for c in target.rig.constraints.iter().filter(|c| c.enabled && c.influence > 0.0 && c.owner.skeleton == tsk.id) {
        let Some(owner) = tsk.index_of(c.owner.bone) else { continue };
        let mut chain = vec![owner];
        while chain.len() < c.kind.chain_len().max(1) as usize {
            match parent_of(tsk, *chain.last().unwrap_or(&owner)) {
                Some(p) => chain.push(p),
                None => break,
            }
        }
        if !chain.iter().any(|&b| moved[b]) {
            continue;
        }
        let root = *chain.last().unwrap_or(&owner);
        let free = |t: &Target| match *t {
            Target::Bone { skeleton, bone } if skeleton == tsk.id => tsk.index_of(bone).filter(|&b| !moved[b] && !chain.contains(&b)),
            _ => None,
        };
        let (target_bone, pole) = match &c.kind {
            ConstraintKind::TwoBoneIk { target, pole } => (target, pole.as_ref()),
            ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } => (target, None),
            k => {
                constraints_active.push(format!("{} ({})", c.name, k.type_name()));
                continue;
            }
        };
        let Some(tb) = free(target_bone) else {
            constraints_active.push(format!("{} ({}, its target is not a free bone of this skeleton)", c.name, c.kind.type_name()));
            continue;
        };
        if !followers.iter().any(|(b, _)| *b == tb) {
            followers.push((tb, Follow::End { owner, len: tsk.bones[owner].length }));
        }
        match pole.map(|p| (p, free(p))) {
            Some((_, Some(pb))) if !followers.iter().any(|(b, _)| *b == pb) => followers.push((pb, Follow::Rigid { with: root })),
            Some((_, None)) => constraints_active.push(format!("{} (two_bone_ik pole is not a free bone; the bend plane may differ)", c.name)),
            _ => {}
        }
    }
    followers.sort_by_key(|(b, _)| *b);

    // Per frame, parents first.
    let n = tsk.bones.len();
    let mut rot_values: Vec<Vec<f32>> = vec![Vec::new(); n];
    let mut pos_values: Vec<Vec<f32>> = vec![Vec::new(); n];
    let mut prev: Vec<Option<Quat>> = vec![None; n];
    for &t in &times {
        let sample = sample_clip(source, &used_clip, t);
        let src_locals = &sample.pose.skeletons[si].locals;
        let ws = worlds(&ns, ssk, src_locals);
        let mut wt: Vec<Mat4> = Vec::with_capacity(n);
        for b in 0..n {
            let pw = parent_of(tsk, b).map_or(nt, |p| wt[p]);
            let mut local = tsk.bones[b].rest_local;
            if let Some(j) = src_index[b] {
                let delta = fm.rotation(quat_mul(rot_of(&ws[j]), quat_conj(qs_rest[j])));
                let qw = quat_mul(delta, qt_rest[b]);
                let mut q = quat_normalize(quat_mul(quat_conj(rot_of(&pw)), qw)).unwrap_or(QUAT_IDENTITY);
                if let Some(p) = prev[b]
                    && qdot(p, q) < 0.0
                {
                    q = q.map(|x| -x);
                }
                prev[b] = Some(q);
                local.r = q;
                rot_values[b].extend(q.map(|x| x as f32));
                let inv = mat4_inverse(&pw);
                if Some(b) == root_t {
                    // Horizontal: displacement from rest; vertical: height
                    // above the ground. Both scaled by `k`.
                    let (p, rest, rest_t) = (pos_of(&ws[j]), pos_of(&ws_rest[j]), pos_of(&wt_rest[b]));
                    let d = fm.apply(sub(p, rest));
                    let mut world = [rest_t[0] + d[0] * k, target_ground + (p[1] - source_ground) * k, rest_t[2] + d[2] * k];
                    if opts.in_place {
                        world[0] = rest_t[0];
                        world[2] = rest_t[2];
                    }
                    if let Some(inv) = inv {
                        local.t = mat4_transform_point(&inv, world);
                    }
                    pos_values[b].extend(local.t.map(|x| x as f32));
                } else if copy[b] {
                    let rest_t = src_rest_locals[j].t;
                    let off = sub(src_locals[j].t, rest_t);
                    let spw = parent_of(ssk, j).map_or(ns, |p| ws[p]);
                    let off_w = scale(fm.apply(linear(&spw, off)), k);
                    if let Some(inv) = inv {
                        local.t = add(local.t, linear(&inv, off_w));
                    }
                    pos_values[b].extend(local.t.map(|x| x as f32));
                }
            }
            wt.push(mat4_mul(&pw, &local.to_mat4()));
        }
        for &(tb, f) in &followers {
            let (world, local) = follow_pose(tsk, &nt, &wt, &wt_rest, tb, f);
            let mut q = quat_normalize(local.r).unwrap_or(QUAT_IDENTITY);
            if let Some(p) = prev[tb]
                && qdot(p, q) < 0.0
            {
                q = q.map(|x| -x);
            }
            prev[tb] = Some(q);
            rot_values[tb].extend(q.map(|x| x as f32));
            pos_values[tb].extend(local.t.map(|x| x as f32));
            wt[tb] = world;
        }
    }

    let mut channels = Vec::new();
    for (b, bone) in tsk.bones.iter().enumerate() {
        if rot_values[b].is_empty() {
            continue;
        }
        let target = AnimTarget::Bone { skeleton: tsk.id, bone_id: bone.id };
        if !pos_values[b].is_empty() {
            channels.push(IrAnimChannel {
                target,
                path: AnimPath::Translation,
                interpolation: Interpolation::Linear,
                times: times.clone(),
                values: std::mem::take(&mut pos_values[b]),
            });
        }
        channels.push(IrAnimChannel {
            target,
            path: AnimPath::Rotation,
            interpolation: Interpolation::Linear,
            times: times.clone(),
            values: std::mem::take(&mut rot_values[b]),
        });
    }
    if channels.iter().any(|c| c.values.iter().any(|v| !v.is_finite())) {
        return Err(RetargetError::new("RETARGET_NON_FINITE", "the transfer produced a non-finite value (degenerate rest pose or scale)"));
    }
    let name = if opts.name.trim().is_empty() {
        if clip.name.trim().is_empty() { "retargeted".to_string() } else { clip.name.clone() }
    } else {
        opts.name.trim().to_string()
    };
    let mut clip = IrAnimationClip { name, channels };
    let foot_lock = if opts.foot_lock.enabled {
        let locked = lock_contacts(target, ti, &clip, &opts.foot_lock)?;
        clip = locked.clip;
        // The IK controls ride on the locked chains again.
        if !locked.changed.is_empty() && !followers.is_empty() {
            let find = |clip: &IrAnimationClip, b: usize, path: AnimPath| {
                let target = AnimTarget::Bone { skeleton: tsk.id, bone_id: tsk.bones[b].id };
                clip.channels.iter().position(|c| c.target == target && c.path == path)
            };
            for &f in &locked.changed {
                let mut locals = sample_clip(target, &clip, locked.times[f]).pose.skeletons[ti].locals.clone();
                for &(tb, _) in &followers {
                    locals[tb] = tsk.bones[tb].rest_local;
                }
                let mut wt = worlds(&nt, tsk, &locals);
                for &(tb, fw) in &followers {
                    let (world, local) = follow_pose(tsk, &nt, &wt, &wt_rest, tb, fw);
                    let q = quat_normalize(local.r).unwrap_or(QUAT_IDENTITY);
                    if let Some(i) = find(&clip, tb, AnimPath::Rotation) {
                        clip.channels[i].values[4 * f..4 * f + 4].copy_from_slice(&q.map(|x| x as f32));
                    }
                    if let Some(i) = find(&clip, tb, AnimPath::Translation) {
                        clip.channels[i].values[3 * f..3 * f + 3].copy_from_slice(&local.t.map(|x| x as f32));
                    }
                    wt[tb] = world;
                }
            }
            for &(tb, _) in &followers {
                if let Some(i) = find(&clip, tb, AnimPath::Rotation) {
                    continuous_sign(&mut clip.channels[i].values);
                }
            }
        }
        Some(locked.report)
    } else {
        None
    };
    let report = RetargetReport {
        source_skeleton: si,
        target_skeleton: ti,
        unmapped_targets: map
            .entries
            .iter()
            .enumerate()
            .filter(|(b, e)| e.source_bone.is_none() && !followers.iter().any(|(f, _)| f == b))
            .map(|(_, e)| e.target_name.clone())
            .collect(),
        frame,
        ik_followers: followers.iter().map(|(b, _)| tsk.bones[*b].name.clone()).collect(),
        constraints_active,
        unmapped_animated_sources: lost.iter().map(|&j| ssk.bones[j].name.clone()).collect(),
        ignored: ignored.into_iter().collect(),
        root: root_t.zip(root_s).map(|(t, s)| (tsk.bones[t].name.clone(), ssk.bones[s].name.clone())),
        root_scale,
        root_scale_rule,
        unit_factor,
        source_ground,
        target_ground,
        aligned,
        torso_upright,
        heeled_feet,
        shoulders_kept,
        copied_translations: copy.iter().filter(|c| **c).count(),
        keys: times.len(),
        start,
        end,
        sampling,
        in_place: opts.in_place,
        source_rest: opts.source_rest,
        foot_lock,
        map,
    };
    Ok(Retargeted { clip, report })
}

// ------------------------------------------------------------------ resample

/// Result of [`resample_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct Resampled {
    pub clip: IrAnimationClip,
    /// Keys per channel after resampling.
    pub keys: usize,
    /// Keys over all channels before and after.
    pub keys_before: usize,
    pub keys_after: usize,
    /// Step channels: sampled on the grid and kept as step (a change
    /// between grid times moves to the next grid time).
    pub step_channels: usize,
    /// Cubic-spline channels baked to linear keys.
    pub cubic_channels: usize,
    /// Inconsistent channels kept unchanged.
    pub kept_invalid: usize,
}

/// Bake every channel of `clip` at `fps` keys per second over the clip's
/// time range (plus its end time), with [`IrAnimChannel::sample`]: linear
/// rotation keys are slerped, cubic splines are evaluated, step channels
/// stay step. Output rotations keep a continuous sign.
pub fn resample_clip(clip: &IrAnimationClip, fps: f64) -> Result<Resampled, RetargetError> {
    check_fps(fps)?;
    let valid: Vec<&IrAnimChannel> = clip.channels.iter().filter(|c| c.problem().is_none()).collect();
    if valid.is_empty() {
        return Err(RetargetError::new("RESAMPLE_EMPTY", format!("clip '{}' has no consistent channel to resample", clip.name)));
    }
    let start = valid.iter().filter_map(|c| c.times.first()).copied().fold(f32::INFINITY, f32::min);
    let end = valid.iter().filter_map(|c| c.times.last()).copied().fold(f32::NEG_INFINITY, f32::max);
    let times = grid(start, end, fps);
    if times.len() > MAX_RETARGET_KEYS {
        return Err(RetargetError::new(
            "RESAMPLE_TOO_MANY_KEYS",
            format!("{} keys per channel exceed the limit of {MAX_RETARGET_KEYS}; use a lower fps", times.len()),
        ));
    }
    let mut out = Resampled {
        clip: IrAnimationClip { name: clip.name.clone(), channels: Vec::with_capacity(clip.channels.len()) },
        keys: times.len(),
        keys_before: 0,
        keys_after: 0,
        step_channels: 0,
        cubic_channels: 0,
        kept_invalid: 0,
    };
    for c in &clip.channels {
        out.keys_before += c.times.len();
        if c.problem().is_some() {
            out.kept_invalid += 1;
            out.keys_after += c.times.len();
            out.clip.channels.push(c.clone());
            continue;
        }
        let interpolation = match c.interpolation {
            Interpolation::Step => {
                out.step_channels += 1;
                Interpolation::Step
            }
            Interpolation::CubicSpline => {
                out.cubic_channels += 1;
                Interpolation::Linear
            }
            Interpolation::Linear => Interpolation::Linear,
        };
        let mut values = Vec::with_capacity(times.len() * c.width().unwrap_or(1));
        let mut prev: Option<Vec<f32>> = None;
        for &t in &times {
            let mut v = c.sample(t);
            if c.path == AnimPath::Rotation {
                if let Some(p) = &prev
                    && p.iter().zip(&v).map(|(a, b)| a * b).sum::<f32>() < 0.0
                {
                    v.iter_mut().for_each(|x| *x = -*x);
                }
                prev = Some(v.clone());
            }
            values.extend(v);
        }
        out.keys_after += times.len();
        out.clip.channels.push(IrAnimChannel { target: c.target, path: c.path, interpolation, times: times.clone(), values });
    }
    Ok(out)
}
