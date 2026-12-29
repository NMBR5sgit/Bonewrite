//! The template data model (serde, TOML on disk). See the crate docs for
//! the file format. Every struct rejects unknown keys.

use std::collections::BTreeMap;

use bw_ir::{BoneRole, BoneShape, BoneSide};
use serde::{Deserialize, Serialize};

use crate::error::TemplateError;
use crate::params::{Num, ParamValue};

/// Value of the `format` key every template file must carry.
pub const FORMAT: &str = "bonewrite.template/1";

fn yes() -> bool {
    true
}

/// How `.L/.R` side markers are written in bone names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamingConvention {
    /// `thigh.L` / `thigh.R`
    #[default]
    DotUpper,
    /// `thigh_l` / `thigh_r`
    UnderscoreLower,
    /// `thigh_L` / `thigh_R`
    UnderscoreUpper,
    /// `thigh_Left` / `thigh_Right`
    Word,
}

impl NamingConvention {
    pub const ALL: [(&'static str, Self); 4] = [("dot_upper", Self::DotUpper), ("underscore_lower", Self::UnderscoreLower), ("underscore_upper", Self::UnderscoreUpper), ("word", Self::Word)];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
    }

    /// The suffix a bone of `side` carries (empty for `None` / `Center`).
    pub fn suffix(self, side: BoneSide) -> &'static str {
        match (self, side) {
            (Self::DotUpper, BoneSide::Left) => ".L",
            (Self::DotUpper, BoneSide::Right) => ".R",
            (Self::UnderscoreLower, BoneSide::Left) => "_l",
            (Self::UnderscoreLower, BoneSide::Right) => "_r",
            (Self::UnderscoreUpper, BoneSide::Left) => "_L",
            (Self::UnderscoreUpper, BoneSide::Right) => "_R",
            (Self::Word, BoneSide::Left) => "_Left",
            (Self::Word, BoneSide::Right) => "_Right",
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    Int,
    Float,
    Bool,
    Enum,
}

/// A user-facing parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDecl {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: ParamKind,
    pub default: ParamValue,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// Int parameters: the value must be `min + k * step`.
    #[serde(default)]
    pub step: Option<i64>,
    /// Enum parameters: the allowed values.
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// A named marker the user can place on the model. `mirror` names a second
/// landmark that is the reflection of this one through the symmetry plane
/// (it has no position of its own).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandmarkDecl {
    pub name: String,
    /// Default position in template units (scaled by `size / reference_size`).
    pub pos: [f64; 3],
    #[serde(default)]
    pub mirror: Option<String>,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    Root,
    Body,
    Spine,
    Neck,
    Head,
    Jaw,
    Tail,
    Leg,
    Arm,
    Wing,
    Digit,
    Tentacle,
    Antenna,
    Mandible,
    Fin,
    Eye,
    Face,
    Wheel,
    Piston,
    HingeLink,
    Control,
    Generic,
}

impl ModuleKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Body => "body",
            Self::Spine => "spine",
            Self::Neck => "neck",
            Self::Head => "head",
            Self::Jaw => "jaw",
            Self::Tail => "tail",
            Self::Leg => "leg",
            Self::Arm => "arm",
            Self::Wing => "wing",
            Self::Digit => "digit",
            Self::Tentacle => "tentacle",
            Self::Antenna => "antenna",
            Self::Mandible => "mandible",
            Self::Fin => "fin",
            Self::Eye => "eye",
            Self::Face => "face",
            Self::Wheel => "wheel",
            Self::Piston => "piston",
            Self::HingeLink => "hinge_link",
            Self::Control => "control",
            Self::Generic => "generic",
        }
    }

    /// The bone role bones of this kind get unless the module overrides it.
    pub fn default_role(self) -> BoneRole {
        match self {
            Self::Root => BoneRole::Root,
            Self::Body | Self::Spine | Self::Neck => BoneRole::Spine,
            Self::Tail | Self::Tentacle => BoneRole::Tail,
            Self::Leg | Self::Arm | Self::Mandible | Self::Fin => BoneRole::Limb,
            Self::Wing => BoneRole::Wing,
            Self::Digit => BoneRole::Digit,
            Self::Jaw => BoneRole::Jaw,
            Self::Eye => BoneRole::Eye,
            Self::Wheel => BoneRole::Wheel,
            Self::Piston => BoneRole::Piston,
            Self::HingeLink => BoneRole::Hinge,
            Self::Head | Self::Antenna | Self::Face | Self::Control | Self::Generic => BoneRole::Free,
        }
    }

    pub fn default_deform(self) -> bool {
        self != Self::Control
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideSpec {
    None,
    Center,
    Left,
    Right,
}

impl SideSpec {
    pub fn side(self) -> BoneSide {
        match self {
            Self::None => BoneSide::None,
            Self::Center => BoneSide::Center,
            Self::Left => BoneSide::Left,
            Self::Right => BoneSide::Right,
        }
    }
}

/// A joint position of a module's path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathPoint {
    /// A landmark by name: the joint sits exactly on the fitted landmark.
    Landmark(String),
    /// An offset (template units, scaled by size) from the module origin:
    /// the tail of the bone it attaches to, or the template origin.
    Offset([f64; 3]),
    /// `{ at = [x, y, z] }`: an authored position in template units that
    /// follows the landmarks by inverse-distance weighting.
    Free(FreePoint),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreePoint {
    pub at: [f64; 3],
    /// Landmarks that pull this point (default: all of the template).
    #[serde(default)]
    pub fit: Vec<String>,
}

/// Rotation per repeat index: a number of degrees, or `"even"` = 360/count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Angle {
    Degrees(f64),
    Even(String),
}

/// Repeat a module (with everything attached below it).
///
/// Instance `k` (0-based) is the base instance moved by
/// `translate(step * k) · rotate(axis, angle * k about center)`; with
/// `mirror` every instance is also reflected through the symmetry plane
/// (the base instances become the left side).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    #[serde(default)]
    pub count: Option<Num>,
    #[serde(default)]
    pub mirror: bool,
    #[serde(default)]
    pub step: Option<[f64; 3]>,
    #[serde(default)]
    pub angle: Option<Angle>,
    #[serde(default)]
    pub axis: Option<[f64; 3]>,
    #[serde(default)]
    pub center: Option<PathPoint>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IkKind {
    #[default]
    TwoBone,
    Fabrik,
    Ccd,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IkTarget {
    /// A non-deform control bone at the chain tip.
    #[default]
    Control,
    /// A fixed point at the chain tip.
    Point,
}

/// IK default emitted with a module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IkSpec {
    #[serde(default)]
    pub kind: IkKind,
    /// 1-based segment that owns the constraint (default: the last).
    #[serde(default)]
    pub at: Option<u32>,
    /// Fabrik / CCD chain length (default: all segments up to `at`).
    #[serde(default)]
    pub chain: Option<u32>,
    #[serde(default)]
    pub target: IkTarget,
    /// Two-bone pole: offset (template units) from the owner's head.
    #[serde(default)]
    pub pole: Option<[f64; 3]>,
    #[serde(default)]
    pub control_shape: Option<BoneShape>,
    #[serde(default)]
    pub pattern: Option<String>,
}

/// Which segments of a module a constraint applies to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SegSel {
    /// `"all"`, `"first"`, `"last"`, `"odd"` or `"even"`.
    Name(String),
    /// One 1-based segment.
    One(u32),
    List(Vec<u32>),
}

impl Default for SegSel {
    fn default() -> Self {
        Self::Name("all".to_string())
    }
}

/// A constraint emitted on the module's bones. Angles are degrees;
/// distances are template units (scaled by size). Axes are skeleton space
/// unless named `axis_local`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConstraintSpec {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub on: SegSel,
    /// Hinge axis (skeleton space) or slider axis (skeleton space).
    #[serde(default)]
    pub axis: Option<[f64; 3]>,
    /// Hinge axis in the bone's own frame.
    #[serde(default)]
    pub axis_local: Option<[f64; 3]>,
    /// Hinge limits (degrees) or slider limits (distance).
    #[serde(default)]
    pub limits: Option<[f64; 2]>,
    /// `limit_rotation`: per bone-local axis ranges in degrees.
    #[serde(default)]
    pub x: Option<[f64; 2]>,
    #[serde(default)]
    pub y: Option<[f64; 2]>,
    #[serde(default)]
    pub z: Option<[f64; 2]>,
    /// `ball`: swing cone half-angle (degrees) and twist range.
    #[serde(default)]
    pub swing: Option<f64>,
    #[serde(default)]
    pub twist: Option<[f64; 2]>,
    /// `aim`: the landmark to look at.
    #[serde(default)]
    pub target_landmark: Option<String>,
    /// `driver`: the source bone as `module@selector` (e.g. `"leg@2"`).
    #[serde(default)]
    pub source_attach: Option<String>,
    /// `driver`: the driven channel — rot_x (default), rot_y, rot_z,
    /// trans_x, trans_y or trans_z.
    #[serde(default)]
    pub channel: Option<String>,
    /// `driver`: source-to-target ratio (the patella half-angle uses 0.5).
    #[serde(default)]
    pub ratio: Option<f64>,
    /// `driver`: offset added after scaling.
    #[serde(default)]
    pub offset: Option<f64>,
    #[serde(default)]
    pub spring: Option<f64>,
    #[serde(default)]
    pub damping: Option<f64>,
    #[serde(default)]
    pub influence: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weighting {
    /// The bone moves its vertices rigidly (mechanical parts).
    Rigid,
    /// Smooth blended weights (organic parts).
    Smooth,
    /// Envelope (capsule) weights.
    Envelope,
}

impl Weighting {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rigid => "rigid",
            Self::Smooth => "smooth",
            Self::Envelope => "envelope",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplaySpec {
    #[serde(default)]
    pub shape: Option<BoneShape>,
    #[serde(default)]
    pub size: Option<f32>,
    #[serde(default)]
    pub color: Option<[f32; 4]>,
}

/// A parameterised bone chain. See the crate docs for every field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub id: String,
    pub kind: ModuleKind,
    /// Base name used by the `{name}` token (default: the id).
    #[serde(default)]
    pub name: Option<String>,
    /// Condition on parameters; the module is skipped when false.
    #[serde(default)]
    pub when: Option<String>,
    /// `"module"`, `"module@first"`, `"module@last"`, `"module@nearest"` or
    /// `"module@N"` (1-based). Absent: attach to the generation target.
    #[serde(default)]
    pub attach: Option<String>,
    pub path: Vec<PathPoint>,
    /// Resample the path into this many equal bones (default: one bone per
    /// path edge).
    #[serde(default)]
    pub segments: Option<Num>,
    /// Scale the path about its first point (proportion parameters).
    #[serde(default)]
    pub length_scale: Option<Num>,
    #[serde(default)]
    pub segment_names: Vec<String>,
    /// Bone name pattern: tokens `{name}` `{seg}` `{n}` `{n2}` `{i}` `{i2}`.
    /// The side suffix of the naming convention is appended automatically.
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub side: Option<SideSpec>,
    #[serde(default)]
    pub role: Option<BoneRole>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub deform: Option<bool>,
    #[serde(default)]
    pub display: Option<DisplaySpec>,
    #[serde(default)]
    pub repeat: Option<Repeat>,
    #[serde(default)]
    pub ik: Option<IkSpec>,
    #[serde(default)]
    pub constraints: Vec<ConstraintSpec>,
    #[serde(default)]
    pub weighting: Option<Weighting>,
    /// Standard-skeleton names per segment (`{side}` → `left`/`right`,
    /// `{Side}` → `Left`/`Right`); empty strings skip a segment.
    #[serde(default)]
    pub standard_map: BTreeMap<String, Vec<String>>,
}

impl Module {
    pub fn base_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// Export compatibility hints, stored in the bone extensions and shown by
/// the UI before export.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportHints {
    /// Standard skeletons the bone `standard_map` entries target.
    #[serde(default)]
    pub standards: Vec<String>,
    /// Suggested influence limit per vertex (glTF/FBX: 4).
    #[serde(default)]
    pub max_influences: Option<u32>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub format: String,
    pub id: String,
    pub name: String,
    pub family: String,
    #[serde(default)]
    pub description: String,
    /// The overall size (metres) the default landmark positions are
    /// authored for; the `size` parameter scales them.
    pub reference_size: f64,
    #[serde(default)]
    pub naming: NamingConvention,
    /// Create one selection set per module.
    #[serde(default = "yes")]
    pub selection_sets: bool,
    #[serde(default)]
    pub parameters: Vec<ParamDecl>,
    #[serde(default)]
    pub landmarks: Vec<LandmarkDecl>,
    pub modules: Vec<Module>,
    #[serde(default)]
    pub export: ExportHints,
}

impl Template {
    /// Parse and validate template text. `source` names the file in errors.
    pub fn parse(text: &str, source: &str) -> Result<Self, TemplateError> {
        let t: Self = toml::from_str(text).map_err(|e| TemplateError::Parse { source: source.to_string(), message: e.to_string() })?;
        let issues = t.validate();
        if issues.is_empty() { Ok(t) } else { Err(TemplateError::Invalid { source: source.to_string(), issues }) }
    }

    /// Serialise back to TOML text.
    pub fn to_toml(&self) -> Result<String, TemplateError> {
        toml::to_string_pretty(self).map_err(|e| TemplateError::Parse { source: self.id.clone(), message: e.to_string() })
    }

    pub fn module(&self, id: &str) -> Option<&Module> {
        self.modules.iter().find(|m| m.id == id)
    }

    pub fn param(&self, name: &str) -> Option<&ParamDecl> {
        self.parameters.iter().find(|p| p.name == name)
    }
}
