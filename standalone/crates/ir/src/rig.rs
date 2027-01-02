//! Typed rig layer (spec §6.2.2–§6.2.4, ADR-0018).
//!
//! * The deformation skeleton is the bones with `deform = true`. Animator
//!   controls are bones with `deform = false` and a control display shape,
//!   so a simple rig needs no control layer at all (spec §6.2.4).
//! * Constraints are owned by a bone and evaluated in list order on top of
//!   the FK pose.
//! * Everything references bones by [`BoneKey`] (skeleton id + bone id),
//!   never by name.

use std::collections::BTreeMap;

use bw_math::Trs;
use serde::{Deserialize, Serialize};

use crate::{NodeId, SkeletonId};

/// Stable reference to a bone: skeleton id + bone id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BoneKey {
    pub skeleton: SkeletonId,
    pub bone: u32,
}

/// How a bone is drawn in the viewport. Control shapes are drawn around
/// the bone head, scaled by `size` × bone length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoneShape {
    #[default]
    Octahedral,
    Stick,
    Sphere,
    Box,
    Circle,
    Square,
    Diamond,
    Arrow,
    /// Polyline in `BoneDisplay::custom` (bone-local, unit = bone length).
    Custom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoneDisplay {
    #[serde(default)]
    pub shape: BoneShape,
    /// RGBA; `None` = theme colour.
    #[serde(default)]
    pub color: Option<[f32; 4]>,
    #[serde(default = "one_f32")]
    pub size: f32,
    #[serde(default)]
    pub hidden: bool,
    /// Visibility layers / collections (spec §6.2.3).
    #[serde(default)]
    pub collections: Vec<String>,
    /// Points of a `Custom` shape, consecutive pairs are line segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom: Vec<[f32; 3]>,
}

impl Default for BoneDisplay {
    fn default() -> Self {
        Self { shape: BoneShape::Octahedral, color: None, size: 1.0, hidden: false, collections: Vec::new(), custom: Vec::new() }
    }
}

/// Bone envelope for envelope weights (spec §6.3.2 "bone-envelope or
/// radius-based weights", §6.3.3 envelope editing; ADR-0019): a capsule
/// around the bone whose radius goes linearly from head to tail. Full
/// weight inside, falling smoothly to zero across `falloff` outside.
/// Distances are in skeleton-space units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub head_radius: f64,
    pub tail_radius: f64,
    pub falloff: f64,
}

impl Envelope {
    /// Default envelope for a bone of `length`: radius ¼ length, falloff ½ length.
    pub fn for_length(length: f64) -> Self {
        let l = length.abs().max(1e-6);
        Self { head_radius: 0.25 * l, tail_radius: 0.25 * l, falloff: 0.5 * l }
    }

    pub fn is_valid(&self) -> bool {
        [self.head_radius, self.tail_radius, self.falloff].iter().all(|v| v.is_finite() && *v >= 0.0)
    }
}

fn one_f32() -> f32 {
    1.0
}
fn one() -> f64 {
    1.0
}
fn yes() -> bool {
    true
}

/// What a constraint aims at / follows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// The head of a bone (its world position and orientation).
    Bone { skeleton: SkeletonId, bone: u32 },
    /// A scene node's world transform.
    Node { node: NodeId },
    /// A fixed world-space point.
    Point { position: [f64; 3] },
}

impl Target {
    pub fn bone(k: BoneKey) -> Self {
        Self::Bone { skeleton: k.skeleton, bone: k.bone }
    }
    pub fn bone_key(&self) -> Option<BoneKey> {
        match *self {
            Self::Bone { skeleton, bone } => Some(BoneKey { skeleton, bone }),
            _ => None,
        }
    }
}

/// Inclusive range (radians for angles, metres for distances).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

impl Range {
    pub fn clamp(&self, v: f64) -> f64 {
        v.max(self.min).min(self.max)
    }
}

/// A scalar of a bone's local pose relative to its rest pose. Rotations
/// are XYZ Euler radians of `rest⁻¹ · pose`; translations are metres in
/// the parent frame; scales are factors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    TranslateX,
    TranslateY,
    TranslateZ,
    RotateX,
    RotateY,
    RotateZ,
    ScaleX,
    ScaleY,
    ScaleZ,
}

impl Channel {
    pub const ALL: [Channel; 9] = [
        Self::TranslateX,
        Self::TranslateY,
        Self::TranslateZ,
        Self::RotateX,
        Self::RotateY,
        Self::RotateZ,
        Self::ScaleX,
        Self::ScaleY,
        Self::ScaleZ,
    ];
}

/// Where a driver reads its value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriverSource {
    Bone { skeleton: SkeletonId, bone: u32, channel: Channel },
    /// A rig attribute ([`IrAttribute::name`]).
    Attribute { name: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConstraintKind {
    /// Analytic two-bone IK: the owner and its parent reach `target` with
    /// the owner's tail; the chain bends towards `pole` when given.
    TwoBoneIk {
        target: Target,
        #[serde(default)]
        pole: Option<Target>,
    },
    /// FABRIK over the owner and `chain_len - 1` ancestors.
    Fabrik {
        target: Target,
        chain_len: u32,
        #[serde(default = "default_iterations")]
        iterations: u32,
        #[serde(default = "default_tolerance")]
        tolerance: f64,
    },
    /// Cyclic coordinate descent over the owner and `chain_len - 1` ancestors.
    Ccd {
        target: Target,
        chain_len: u32,
        #[serde(default = "default_iterations")]
        iterations: u32,
        #[serde(default = "default_tolerance")]
        tolerance: f64,
    },
    /// Point bone-local `aim_axis` at `target`, keeping `up_axis` towards
    /// `up_target` (look-at when `None`: world +Y).
    Aim {
        target: Target,
        #[serde(default = "axis_y")]
        aim_axis: [f64; 3],
        #[serde(default = "axis_z")]
        up_axis: [f64; 3],
        #[serde(default)]
        up_target: Option<Target>,
    },
    /// Eye look-at (roadmap feature 22): point the bone's local +Z at
    /// `target`, clamped to a socket cone of `cone` radians from rest (the
    /// eye cannot roll; world +Y stays up as far as the cone allows).
    EyeLookAt {
        target: Target,
        #[serde(default = "default_eye_cone")]
        cone: f64,
    },
    /// Copy the source's world location / rotation / scale.
    CopyTransform {
        source: Target,
        #[serde(default = "yes")]
        location: bool,
        #[serde(default = "yes")]
        rotation: bool,
        #[serde(default)]
        scale: bool,
    },
    /// Per-axis limits on the local rotation relative to rest (XYZ Euler).
    LimitRotation { axes: [Option<Range>; 3] },
    /// Keep the head between `range.min` and `range.max` from the target.
    Distance { target: Target, range: Range },
    /// Place the head on a world-space polyline at parameter `offset`
    /// (0 = first point, 1 = last), optionally facing along it.
    Path {
        points: Vec<[f64; 3]>,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        offset: f64,
        #[serde(default)]
        follow: bool,
    },
    /// Rotation relative to rest only about bone-local `axis`, within limits.
    Hinge {
        axis: [f64; 3],
        #[serde(default)]
        limits: Option<Range>,
        #[serde(default)]
        spring: Option<f64>,
        #[serde(default)]
        damping: Option<f64>,
    },
    /// Free rotation with an optional swing cone (radians from rest +Y) and
    /// twist range about +Y.
    Ball {
        #[serde(default)]
        swing_limit: Option<f64>,
        #[serde(default)]
        twist: Option<Range>,
        #[serde(default)]
        spring: Option<f64>,
        #[serde(default)]
        damping: Option<f64>,
    },
    /// Translation relative to rest only along parent-frame `axis`, within
    /// limits; rotation stays at rest.
    Slider {
        axis: [f64; 3],
        #[serde(default)]
        limits: Option<Range>,
        #[serde(default)]
        spring: Option<f64>,
        #[serde(default)]
        damping: Option<f64>,
    },
    /// Locked to the rest pose.
    Fixed,
    /// `owner.channel = source × ratio + offset` (wheels, pistons, gears),
    /// optionally clamped.
    Driver {
        source: DriverSource,
        channel: Channel,
        #[serde(default = "one")]
        ratio: f64,
        #[serde(default)]
        offset: f64,
        #[serde(default)]
        clamp: Option<Range>,
    },
    /// Parent/space switching: follow `spaces[active]`'s world transform
    /// times the matching `offsets` entry (captured at setup so switching
    /// does not jump).
    ChildOf { spaces: Vec<Target>, offsets: Vec<Trs>, active: u32 },
    /// Secondary motion (ADR-0078): the bone follows its animated pose like
    /// a damped spring, so it lags, overshoots and settles when its parent
    /// moves, and droops under gravity. Simulated over time by
    /// `bw_dynamics` (the stateless constraint solver leaves it alone) and
    /// baked to keys on export.
    Spring {
        /// N/m: how hard the bone is pulled back to its animated pose.
        #[serde(default = "default_spring_stiffness")]
        stiffness: f64,
        /// Damping ratio: 0 bounces on; 1 swings past once when the parent
        /// stops and returns without bouncing; above 1, slower still.
        #[serde(default = "default_spring_damping")]
        damping: f64,
        /// kg: heavier lags and droops more (rest droop = mass·g/stiffness).
        #[serde(default = "one")]
        mass: f64,
        /// m/s² in scene space.
        #[serde(default = "default_gravity")]
        gravity: [f64; 3],
        /// Radians the bone may swing from its animated direction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rotation_limit: Option<f64>,
        /// Metres the bone's head may move (absent or 0: it only swings).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        translation_limit: Option<f64>,
    },
}

/// Spring defaults (ADR-0078): with mass 1 kg, ω = √100 = 10 rad/s
/// (about 1.6 bounces a second) and a 0.098 m rest droop at 1 m.
pub const DEFAULT_SPRING_STIFFNESS: f64 = 100.0;
pub const DEFAULT_SPRING_DAMPING: f64 = 0.3;
fn default_spring_stiffness() -> f64 {
    DEFAULT_SPRING_STIFFNESS
}
fn default_spring_damping() -> f64 {
    DEFAULT_SPRING_DAMPING
}
/// Earth gravity in canonical space (Y up, metres).
pub fn default_gravity() -> [f64; 3] {
    [0.0, -9.81, 0.0]
}

fn default_iterations() -> u32 {
    16
}
fn default_tolerance() -> f64 {
    1e-4
}
fn axis_y() -> [f64; 3] {
    [0.0, 1.0, 0.0]
}
fn axis_z() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}
/// Default eye socket cone (roadmap feature 22): about 28.6°, a typical
/// human eye's rotation range from centre.
fn default_eye_cone() -> f64 {
    0.5
}

impl ConstraintKind {
    /// Stable snake_case type name (as serialized).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::TwoBoneIk { .. } => "two_bone_ik",
            Self::Fabrik { .. } => "fabrik",
            Self::Ccd { .. } => "ccd",
            Self::Aim { .. } => "aim",
            Self::EyeLookAt { .. } => "eye_look_at",
            Self::CopyTransform { .. } => "copy_transform",
            Self::LimitRotation { .. } => "limit_rotation",
            Self::Distance { .. } => "distance",
            Self::Path { .. } => "path",
            Self::Hinge { .. } => "hinge",
            Self::Ball { .. } => "ball",
            Self::Slider { .. } => "slider",
            Self::Fixed => "fixed",
            Self::Driver { .. } => "driver",
            Self::ChildOf { .. } => "child_of",
            Self::Spring { .. } => "spring",
        }
    }

    /// Simulated over time (ADR-0078), not solved per frame.
    pub fn is_dynamic(&self) -> bool {
        matches!(self, Self::Spring { .. })
    }

    /// Every target this constraint reads.
    pub fn targets(&self) -> Vec<Target> {
        match self {
            Self::TwoBoneIk { target, pole } => std::iter::once(*target).chain(*pole).collect(),
            Self::Fabrik { target, .. } | Self::Ccd { target, .. } | Self::Distance { target, .. } => vec![*target],
            Self::Aim { target, up_target, .. } => std::iter::once(*target).chain(*up_target).collect(),
            Self::EyeLookAt { target, .. } => vec![*target],
            Self::CopyTransform { source, .. } => vec![*source],
            Self::ChildOf { spaces, .. } => spaces.clone(),
            Self::Driver { source: DriverSource::Bone { skeleton, bone, .. }, .. } => vec![Target::Bone { skeleton: *skeleton, bone: *bone }],
            _ => Vec::new(),
        }
    }

    /// Number of bones (owner + ancestors) the solver writes.
    pub fn chain_len(&self) -> u32 {
        match self {
            Self::TwoBoneIk { .. } => 2,
            Self::Fabrik { chain_len, .. } | Self::Ccd { chain_len, .. } => *chain_len,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrConstraint {
    /// Stable id, unique within the rig.
    pub id: u32,
    pub name: String,
    pub owner: BoneKey,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Blend between the incoming pose (0) and the solved pose (1).
    #[serde(default = "one")]
    pub influence: f64,
    pub kind: ConstraintKind,
    /// Plugin-defined properties under namespaced `ns:key` keys.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, serde_json::Value>,
}

/// A custom animator-facing value (slider) that drivers can read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrAttribute {
    pub name: String,
    pub value: f64,
    #[serde(default)]
    pub default: f64,
    #[serde(default)]
    pub range: Option<Range>,
}

/// A named group of bones for quick selection (spec §6.2.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectionSet {
    pub name: String,
    pub bones: Vec<BoneKey>,
}

/// Symmetry settings used by mirror tools and linked editing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymmetrySettings {
    /// Mirror plane normal in canonical space (default: X, the YZ plane).
    #[serde(default = "axis_x")]
    pub normal: [f64; 3],
    /// Plane offset along the normal.
    #[serde(default)]
    pub offset: f64,
    /// Max distance (m) for pairing mirrored joints.
    #[serde(default = "default_sym_tol")]
    pub tolerance: f64,
    /// Edit a bone's partner together with it.
    #[serde(default)]
    pub linked: bool,
}

impl Default for SymmetrySettings {
    fn default() -> Self {
        Self { normal: axis_x(), offset: 0.0, tolerance: default_sym_tol(), linked: false }
    }
}

fn axis_x() -> [f64; 3] {
    [1.0, 0.0, 0.0]
}
fn default_sym_tol() -> f64 {
    1e-3
}

/// Which VRM-style group an expression belongs to (spec §6.4.3). The
/// group decides which override flags of other expressions can mute it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpressionCategory {
    /// happy, angry, sad, relaxed, surprised, neutral.
    Emotion,
    /// aa, ih, ou, ee, oh (mouth shapes).
    LipSync,
    /// blink, blinkLeft, blinkRight.
    Blink,
    /// lookUp, lookDown, lookLeft, lookRight (expression-driven eye aim).
    LookAt,
    /// Anything else, including individual ARKit channels.
    #[default]
    Custom,
}

/// How an active expression affects every expression of another group
/// (VRM 1.0 `overrideBlink` / `overrideLookAt` / `overrideMouth`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpressionOverride {
    /// No effect on the other group.
    #[default]
    None,
    /// The other group is muted completely while this expression is active.
    Block,
    /// The other group is scaled by `1 - weight` of this expression.
    Blend,
}

/// Morph-target (blend shape) contribution of an expression. Shapes are
/// keyed by name, which is the stable key inside a mesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MorphBinding {
    pub mesh: crate::MeshId,
    pub shape: String,
    /// Weight at expression weight 1 (may exceed 1 or be negative; the
    /// evaluated per-shape sum is clamped to 0..1).
    #[serde(default = "one_f32")]
    pub weight: f32,
}

/// Bone contribution of an expression: a transform relative to the rest
/// pose, reached at expression weight 1.
///
/// Composition onto a bone's local transform `L`, in the same frames as
/// [`Channel`]: translation is added in the parent frame, rotation is
/// post-multiplied (`L.r * offset.r`, i.e. `rest⁻¹ × pose`), scale is
/// multiplied per component. Weight `w` scales the offset (rotation by
/// slerp from identity, scale by linear interpolation from 1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BonePoseOffset {
    pub skeleton: SkeletonId,
    pub bone: u32,
    pub offset: Trs,
}

impl BonePoseOffset {
    pub fn key(&self) -> BoneKey {
        BoneKey { skeleton: self.skeleton, bone: self.bone }
    }
}

/// A facial (or any other) expression: a weighted set of blend shapes and
/// bone offsets that an animator drives with one slider (spec §6.4.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrExpression {
    /// Stable id, unique within the rig.
    pub id: u32,
    /// Unique within the rig. Presets use the VRM / ARKit names.
    pub name: String,
    #[serde(default)]
    pub category: ExpressionCategory,
    /// On/off expression: weights above 0.5 evaluate as 1, otherwise 0.
    #[serde(default)]
    pub is_binary: bool,
    #[serde(default)]
    pub override_blink: ExpressionOverride,
    #[serde(default)]
    pub override_look_at: ExpressionOverride,
    #[serde(default)]
    pub override_mouth: ExpressionOverride,
    #[serde(default)]
    pub morphs: Vec<MorphBinding>,
    #[serde(default)]
    pub bones: Vec<BonePoseOffset>,
    /// Preset this expression stands for, `arkit:<channel>` or
    /// `vrm:<name>`; kept so exporters can pick the standard slot.
    #[serde(default)]
    pub preset: Option<String>,
}

impl IrExpression {
    /// Empty expression with defaults (custom, continuous, no overrides).
    pub fn new(id: u32, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            category: ExpressionCategory::Custom,
            is_binary: false,
            override_blink: ExpressionOverride::None,
            override_look_at: ExpressionOverride::None,
            override_mouth: ExpressionOverride::None,
            morphs: Vec::new(),
            bones: Vec::new(),
            preset: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrRig {
    #[serde(default)]
    pub rigid: Vec<crate::IrRigidAttachment>,
    /// Evaluated in order after FK.
    #[serde(default)]
    pub constraints: Vec<IrConstraint>,
    /// Constraint records this build cannot interpret (older or foreign
    /// data); kept verbatim and reported, never dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque_constraints: Vec<serde_json::Value>,
    #[serde(default)]
    pub attributes: Vec<IrAttribute>,
    #[serde(default)]
    pub selection_sets: Vec<SelectionSet>,
    #[serde(default)]
    pub symmetry: SymmetrySettings,
    /// Facial / expression sets (schema 1.3, spec §6.4.3); evaluation order
    /// is list order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expressions: Vec<IrExpression>,
    /// Pose-space correctives (ADR-0078, schema 1.5): bone rotations that
    /// drive blend shape weights.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pose_drivers: Vec<IrPoseDriver>,
    /// IK/FK blends per limb (roadmap feature 2, schema 1.5 additive): each
    /// entry blends a two-bone IK chain between the keyframed (FK) locals and
    /// the constraint result (IK).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ik_fk: Vec<IrIkFk>,
    /// Stretch-to-length per limb (roadmap feature 14, schema 1.5 additive):
    /// two-bone IK chains stretch along their bones instead of clamping when
    /// their target is out of reach.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stretch: Vec<IrStretch>,
    /// NLA tracks (roadmap feature 16, schema 1.5 additive): clips layered
    /// on tracks, sampled by `bw_rig_engine::sample_nla`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nla_tracks: Vec<IrNlaTrack>,
    /// Saved poses (roadmap feature 4, schema 1.5 additive): named bone
    /// poses the animator stores and reapplies, optionally blended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pose_library: Vec<IrLibraryPose>,
}

/// One saved pose: the absolute local transform of each bone it covers.
/// Bones not listed keep whatever the pose is blended from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrLibraryPose {
    /// Stable id, unique within the rig.
    pub id: u32,
    /// Unique within the rig.
    pub name: String,
    pub bones: Vec<LibraryBonePose>,
}

/// One bone of a [`IrLibraryPose`]: its local transform when the pose was
/// saved (rest-relative offsets are derived on apply).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LibraryBonePose {
    pub skeleton: SkeletonId,
    pub bone: u32,
    pub pose: Trs,
}

/// One limb's IK/FK blend. `upper` is the chain root (e.g. the upper arm),
/// `lower` its tip and the owner of the [`crate::ConstraintKind::TwoBoneIk`]
/// to blend. `blend` 0 = FK, 1 = IK.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrIkFk {
    pub upper: BoneKey,
    pub lower: BoneKey,
    pub blend: f32,
}

/// Stretch-to-length for a two-bone chain (roadmap feature 14): when the
/// chain's IK target is out of reach, its bones stretch along their length
/// (up to `max` times the rest length) instead of the target clamping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrStretch {
    /// Chain root (e.g. the upper arm).
    pub upper: BoneKey,
    /// Chain tip, owner of the [`crate::ConstraintKind::TwoBoneIk`].
    pub lower: BoneKey,
    /// Maximum total stretch factor (1.0 = none, 3.0 = triple length).
    pub max: f32,
    /// Preserve volume: the bones thin as they stretch.
    pub squash: bool,
}

/// How one NLA strip combines with the pose accumulated before it (roadmap
/// feature 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NlaBlend {
    /// The strip replaces the accumulated value; fades blend with it.
    #[default]
    Replace,
    /// Add the strip's deviation from its clip's rest value, scaled by the
    /// fade weight.
    Add,
    /// Multiply the strip's value into the accumulated one.
    Multiply,
    /// Keep the larger value per component (rotations: the one further from
    /// rest).
    Max,
}

/// One clip placed on an NLA track (roadmap feature 16).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrNlaStrip {
    /// Name of the clip to play; a missing clip is skipped when sampling.
    pub clip: String,
    /// Where the clip starts on the timeline, in seconds.
    pub start: f32,
    /// Time stretch: the clip's keys play `scale` times slower (must be > 0).
    pub scale: f32,
    /// How the strip combines with what came before it.
    pub blend: NlaBlend,
    /// Fade-in seconds (0 = none).
    pub fade_in: f32,
    /// Fade-out seconds (0 = none).
    pub fade_out: f32,
}

/// One NLA track: named strips layered over the timeline (roadmap feature
/// 16), sampled by `bw_rig_engine::sample_nla`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrNlaTrack {
    pub name: String,
    #[serde(default)]
    pub strips: Vec<IrNlaStrip>,
}

/// What a pose driver compares (ADR-0078).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoseDriverMode {
    /// The whole rotation.
    #[default]
    Rotation,
    /// Only the swing: twist about the bone (its local +Y) is ignored, so a
    /// twisting upper arm does not change a shoulder corrective.
    Swing,
}

/// One pose of a [`IrPoseDriver`]: a rotation of the bone and the blend
/// shape weights wanted there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriverPose {
    /// The bone's local rotation relative to its rest rotation
    /// (`rest⁻¹ × pose`, as expression bone offsets), unit quaternion
    /// `[x, y, z, w]`.
    pub rotation: [f64; 4],
    /// Shape weights at this pose (shapes not listed are 0).
    #[serde(default)]
    pub morphs: Vec<MorphBinding>,
    /// Bones scaled at this pose (ADR-0090; bones not listed are 0).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bones: Vec<BoneScaleBinding>,
}

impl DriverPose {
    /// A pose that sets only blend shape weights.
    pub fn morphs(rotation: [f64; 4], morphs: Vec<MorphBinding>) -> Self {
        Self { rotation, morphs, bones: Vec::new() }
    }
}

/// A bone a pose driver scales (ADR-0090). The driver interpolates `weight`
/// like a shape weight; at the result `w` (clamped to 0..1) the bone's posed
/// local scale is multiplied by `1 + w × (scale − 1)` per axis. Several
/// drivers on one bone add their `w × (scale − 1)`. Every binding of one
/// bone in one driver has the same `scale`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoneScaleBinding {
    pub bone: BoneKey,
    /// Local scale factor at weight 1, per axis (finite, > 0).
    pub scale: [f64; 3],
    pub weight: f32,
}

/// A pose-space corrective driver (ADR-0078): reads one bone's local
/// rotation and sets blend shape weights, interpolating between its poses
/// with Gaussian radial basis functions. The rest pose with every weight 0
/// is always an implicit pose.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrPoseDriver {
    pub id: u32,
    pub name: String,
    pub bone: BoneKey,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: PoseDriverMode,
    /// Kernel radius in radians; `None` = the mean distance between poses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default)]
    pub poses: Vec<DriverPose>,
}

/// Most poses one driver may hold.
pub const MAX_DRIVER_POSES: usize = 64;

impl IrRig {
    pub fn next_expression_id(&self) -> u32 {
        self.expressions.iter().map(|x| x.id + 1).max().unwrap_or(0)
    }
    pub fn expression(&self, id: u32) -> Option<&IrExpression> {
        self.expressions.iter().find(|x| x.id == id)
    }
    pub fn next_pose_driver_id(&self) -> u32 {
        self.pose_drivers.iter().map(|d| d.id + 1).max().unwrap_or(0)
    }
    pub fn next_library_pose_id(&self) -> u32 {
        self.pose_library.iter().map(|p| p.id + 1).max().unwrap_or(0)
    }
    pub fn next_constraint_id(&self) -> u32 {
        self.constraints.iter().map(|c| c.id + 1).max().unwrap_or(0)
    }
    pub fn constraint(&self, id: u32) -> Option<&IrConstraint> {
        self.constraints.iter().find(|c| c.id == id)
    }
    pub fn attribute(&self, name: &str) -> Option<&IrAttribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}
