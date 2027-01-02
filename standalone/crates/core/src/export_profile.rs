//! Export profiles for game engines and the web (spec §3, §4, §6.5.1,
//! ADR-0057).
//!
//! A profile is a host-side layer in front of an exporter:
//!
//! 1. [`prepare`] transforms a *copy* of the scene (the document is never
//!    changed): deform-only and leaf-bone filtering, a single root bone,
//!    influence limits and weight normalisation, humanoid renaming and name
//!    sanitising where the target documents fixed names or rules, and an
//!    optional resample of every clip.
//! 2. The same call validates the copy for the target and reports every
//!    change and finding with a `PROFILE_*` code in one [`FidelityReport`].
//! 3. The profile names the file extension, and optionally the exporter
//!    plugin and its options, used when the caller has no explicit choice.
//!
//! Units and axes are not touched: the built-in FBX writer already declares
//! Y-up metres in `GlobalSettings` (`UnitScaleFactor` 100 = 100 cm per unit)
//! and glTF is Y-up metres by definition, so scaling the copy would scale
//! twice in every importer that honours the file's units (ADR-0057).
//!
//! The CLI, the MCP server and Studio all call [`resolve`] and [`prepare`],
//! so they report the same codes. User presets are JSON files in
//! `<user data dir>/export-profiles` ([`PROFILE_DIR`]); built-in profiles
//! are read-only. This module knows no file formats beyond the extension
//! string a profile suggests.

use crate::command::Cmd;
use crate::report::{Category, FidelityReport, Severity};
use crate::rig_tools;
use bw_ir::{AnimPath, AnimTarget, BoneKey, IrBone, IrScene, SkeletonId};
use bw_math::{Trs, quat_mul, quat_rotate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// `FidelityReport::operation` of a profile report.
pub const OPERATION: &str = "export_profile";
/// Value of [`ExportProfile::schema`].
pub const SCHEMA: &str = "bonewrite.export-profile/1";
/// Sub-directory of the user data directory holding user presets.
pub const PROFILE_DIR: &str = "export-profiles";
/// Names of the built-in profiles, in display order.
pub const BUILTIN_NAMES: [&str; 5] = ["generic", "unity", "unreal", "godot", "web"];
/// Name of the bone added by [`RootRule::Add`] (made unique when taken).
pub const ADDED_ROOT_NAME: &str = "root";
/// Highest `max_influences` a profile may ask for (Unity's "Max
/// Bones/Vertex" range is 1 to 32).
pub const MAX_INFLUENCES_LIMIT: u32 = 32;
/// Weight sums further than this from 1 count as not normalised.
pub const NORMALIZE_TOLERANCE: f32 = 1e-5;

/// Names listed in one report line before "and N more".
const LIST_LIMIT: usize = 12;

/// The VRM 1.0 humanoid bones a skeleton must map (`standard_map["humanoid"]`)
/// to be a humanoid; Unity documents "a minimum of 15 bones" for a Humanoid
/// avatar (ADR-0057).
pub const VRM_REQUIRED: [&str; 15] = [
    "hips",
    "spine",
    "head",
    "leftUpperLeg",
    "leftLowerLeg",
    "leftFoot",
    "rightUpperLeg",
    "rightLowerLeg",
    "rightFoot",
    "leftUpperArm",
    "leftLowerArm",
    "leftHand",
    "rightUpperArm",
    "rightLowerArm",
    "rightHand",
];

/// Godot 4 `SkeletonProfileHumanoid` bone names in profile order
/// (`scene/resources/skeleton_profile.cpp`). Every name except `Root` is a
/// VRM humanoid name with an upper-case first letter.
pub const GODOT_HUMANOID: [&str; 56] = [
    "Root",
    "Hips",
    "Spine",
    "Chest",
    "UpperChest",
    "Neck",
    "Head",
    "LeftEye",
    "RightEye",
    "Jaw",
    "LeftShoulder",
    "LeftUpperArm",
    "LeftLowerArm",
    "LeftHand",
    "LeftThumbMetacarpal",
    "LeftThumbProximal",
    "LeftThumbDistal",
    "LeftIndexProximal",
    "LeftIndexIntermediate",
    "LeftIndexDistal",
    "LeftMiddleProximal",
    "LeftMiddleIntermediate",
    "LeftMiddleDistal",
    "LeftRingProximal",
    "LeftRingIntermediate",
    "LeftRingDistal",
    "LeftLittleProximal",
    "LeftLittleIntermediate",
    "LeftLittleDistal",
    "RightShoulder",
    "RightUpperArm",
    "RightLowerArm",
    "RightHand",
    "RightThumbMetacarpal",
    "RightThumbProximal",
    "RightThumbDistal",
    "RightIndexProximal",
    "RightIndexIntermediate",
    "RightIndexDistal",
    "RightMiddleProximal",
    "RightMiddleIntermediate",
    "RightMiddleDistal",
    "RightRingProximal",
    "RightRingIntermediate",
    "RightRingDistal",
    "RightLittleProximal",
    "RightLittleIntermediate",
    "RightLittleDistal",
    "LeftUpperLeg",
    "LeftLowerLeg",
    "LeftFoot",
    "LeftToes",
    "RightUpperLeg",
    "RightLowerLeg",
    "RightFoot",
    "RightToes",
];

/// The bones `SkeletonProfileHumanoid` marks `require = true`.
pub const GODOT_REQUIRED: [&str; 17] = [
    "Hips",
    "Spine",
    "Head",
    "LeftShoulder",
    "LeftUpperArm",
    "LeftLowerArm",
    "LeftHand",
    "RightShoulder",
    "RightUpperArm",
    "RightLowerArm",
    "RightHand",
    "LeftUpperLeg",
    "LeftLowerLeg",
    "LeftFoot",
    "RightUpperLeg",
    "RightLowerLeg",
    "RightFoot",
];

/// Characters Godot's glTF importer replaces in bone names
/// (`GLTFDocument::_sanitize_bone_name`).
pub const GODOT_BONE_FORBIDDEN: [char; 2] = [':', '/'];
/// Characters Godot replaces in node names (`Node.name`, `String.validate_node_name`).
pub const GODOT_NODE_FORBIDDEN: [char; 6] = ['.', ':', '@', '/', '"', '%'];

/// The destination a profile targets; decides the target-specific checks
/// and naming tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    Generic,
    Unity,
    Unreal,
    Godot,
    Web,
}

impl Engine {
    pub const ALL: [Engine; 5] = [Self::Generic, Self::Unity, Self::Unreal, Self::Godot, Self::Web];

    pub fn id(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Unity => "unity",
            Self::Unreal => "unreal",
            Self::Godot => "godot",
            Self::Web => "web",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Generic => "Generic",
            Self::Unity => "Unity",
            Self::Unreal => "Unreal Engine",
            Self::Godot => "Godot",
            Self::Web => "Web (three.js, Babylon.js)",
        }
    }

    /// The engine documents a humanoid bone set Bonewrite can check.
    pub fn has_humanoid_set(self) -> bool {
        matches!(self, Self::Unity | Self::Godot)
    }

    /// The engine documents fixed humanoid names and name rules.
    pub fn has_naming(self) -> bool {
        self == Self::Godot
    }
}

/// What to do with a skeleton that has more than one root bone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootRule {
    /// Leave the hierarchy as it is.
    #[default]
    Off,
    /// Report an error (the export is blocked unless forced).
    Require,
    /// Add a root bone at the skeleton origin and parent every root to it.
    Add,
}

impl RootRule {
    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Require => "require",
            Self::Add => "add",
        }
    }
}

fn schema_id() -> String {
    SCHEMA.to_string()
}

/// One export profile (built-in or a user preset file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportProfile {
    #[serde(default = "schema_id")]
    pub schema: String,
    /// `[A-Za-z0-9_-]`, 1 to 64 characters; also the preset file name.
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub engine: Engine,
    /// File extension to write (lower case, without the dot), e.g. `fbx`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// Exporter plugin id used when the caller names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exporter: Option<String>,
    /// Exporter options (a JSON object) used when the caller gives none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_options: Option<Value>,
    /// Remove bones with `deform = false` that carry no skin weight and no
    /// rigid part; their children re-parent keeping their world transforms.
    #[serde(default)]
    pub deform_only: bool,
    /// Remove childless, non-root bones that carry no skin weight, no rigid
    /// part and no humanoid role (end/tip bones).
    #[serde(default)]
    pub strip_leaf_bones: bool,
    /// Keep at most this many influences per vertex (largest first) and
    /// renormalise the vertices that lost some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_influences: Option<u32>,
    /// Scale every vertex's weights to sum to 1.
    #[serde(default)]
    pub normalize_weights: bool,
    #[serde(default)]
    pub single_root: RootRule,
    /// Check the engine's required humanoid bones (Unity, Godot).
    #[serde(default)]
    pub check_humanoid: bool,
    /// Rename humanoid-mapped bones to the engine's documented names (Godot).
    #[serde(default)]
    pub humanoid_names: bool,
    /// Replace characters the engine documents as invalid in names (Godot).
    #[serde(default)]
    pub sanitize_names: bool,
    /// Resample every clip at this many keys per second (1 to 240).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// Warn that the engine does not import rig constraints.
    #[serde(default)]
    pub warn_constraints: bool,
    /// Simulate secondary motion (spring bones, ADR-0078) and bake it into
    /// the clips; off: remove it unbaked. Applied first, before any bone
    /// filtering, at `fps` (or [`DYNAMICS_BAKE_FPS`]).
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub bake_dynamics: bool,
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

/// Keys per second of a secondary-motion bake when the profile sets none.
pub const DYNAMICS_BAKE_FPS: f64 = 30.0;

/// A profile problem (unknown name, invalid preset, I/O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for ProfileError {}

fn perr(code: &'static str, message: impl Into<String>) -> ProfileError {
    ProfileError { code, message: message.into() }
}

fn base(name: &str, engine: Engine, extension: Option<&str>, description: &str) -> ExportProfile {
    ExportProfile {
        schema: SCHEMA.into(),
        name: name.into(),
        description: description.into(),
        engine,
        extension: extension.map(str::to_string),
        exporter: None,
        export_options: None,
        deform_only: false,
        strip_leaf_bones: false,
        max_influences: None,
        normalize_weights: false,
        single_root: RootRule::Off,
        check_humanoid: false,
        humanoid_names: false,
        sanitize_names: false,
        fps: None,
        warn_constraints: false,
        bake_dynamics: true,
    }
}

/// The built-in profile `name` (exact, lower case).
pub fn builtin(name: &str) -> Option<ExportProfile> {
    let engine_ready = |mut p: ExportProfile, influences: u32| {
        p.deform_only = true;
        p.max_influences = Some(influences);
        p.normalize_weights = true;
        p.warn_constraints = true;
        p
    };
    Some(match name {
        "generic" => base("generic", Engine::Generic, None, "Today's behaviour: the format follows the file extension and the scene is written unchanged."),
        "unity" => {
            let mut p = engine_ready(
                base("unity", Engine::Unity, Some("fbx"), "Unity: FBX (built-in importer), deform bones only, 4 influences per vertex (Skin Weights: Standard), Humanoid avatar check."),
                4,
            );
            p.check_humanoid = true;
            p
        }
        "unreal" => {
            let mut p = engine_ready(
                base("unreal", Engine::Unreal, Some("fbx"), "Unreal Engine 5: FBX, deform bones only, a single root bone, 8 influences per vertex (Default Bone Influences mode)."),
                8,
            );
            p.single_root = RootRule::Add;
            p
        }
        "godot" => {
            let mut p = engine_ready(
                base("godot", Engine::Godot, Some("glb"), "Godot 4: glTF binary (recommended format), deform bones only, 8 influences per vertex, SkeletonProfileHumanoid bone names."),
                8,
            );
            p.check_humanoid = true;
            p.humanoid_names = true;
            p.sanitize_names = true;
            p
        }
        "web" => engine_ready(base("web", Engine::Web, Some("glb"), "Web (three.js, Babylon.js): glTF binary, deform bones only, one set of 4 influences per vertex (JOINTS_0)."), 4),
        _ => return None,
    })
}

/// Every built-in profile, in [`BUILTIN_NAMES`] order.
pub fn builtins() -> Vec<ExportProfile> {
    BUILTIN_NAMES.iter().filter_map(|n| builtin(n)).collect()
}

pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl ExportProfile {
    /// Schema rules serde cannot express. Errors name the field.
    pub fn validate(&self) -> Result<(), ProfileError> {
        let bad = |m: String| Err(perr("PROFILE_INVALID", m));
        if self.schema != SCHEMA {
            return bad(format!("schema: expected \"{SCHEMA}\", got \"{}\"", self.schema));
        }
        if !valid_name(&self.name) {
            return bad(format!("name: '{}' must be 1 to 64 characters of A-Z, a-z, 0-9, '_' or '-'", self.name));
        }
        if let Some(e) = &self.extension
            && (e.is_empty() || e.len() > 16 || !e.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
        {
            return bad(format!("extension: '{e}' must be 1 to 16 lower-case letters or digits, without the dot"));
        }
        if self.exporter.as_deref().is_some_and(|x| x.trim().is_empty()) {
            return bad("exporter: must not be empty (omit it to let the extension choose)".into());
        }
        if self.export_options.as_ref().is_some_and(|v| !v.is_object()) {
            return bad("export_options: must be a JSON object".into());
        }
        if let Some(n) = self.max_influences
            && !(1..=MAX_INFLUENCES_LIMIT).contains(&n)
        {
            return bad(format!("max_influences: {n} is outside 1..={MAX_INFLUENCES_LIMIT}"));
        }
        if let Some(f) = self.fps
            && !(f.is_finite() && (1.0..=240.0).contains(&f))
        {
            return bad(format!("fps: {f} is outside 1..240"));
        }
        if self.check_humanoid && !self.engine.has_humanoid_set() {
            return bad(format!("check_humanoid: {} documents no humanoid bone set Bonewrite can check (unity, godot)", self.engine.label()));
        }
        if (self.humanoid_names || self.sanitize_names) && !self.engine.has_naming() {
            return bad(format!("humanoid_names/sanitize_names: {} documents no fixed bone names or name rules (godot)", self.engine.label()));
        }
        Ok(())
    }

    /// Human-readable rule list (CLI `--list-profiles`, Studio).
    pub fn rules(&self) -> Vec<String> {
        let mut r = vec![format!("target: {}", self.engine.label())];
        r.push(match &self.extension {
            Some(e) => format!("format: .{e}"),
            None => "format: follows the file extension".into(),
        });
        if let Some(x) = &self.exporter {
            r.push(format!("exporter: {x}"));
        }
        if self.export_options.is_some() {
            r.push("exporter options: set".into());
        }
        if self.deform_only {
            r.push("deform bones only".into());
        }
        if self.strip_leaf_bones {
            r.push("remove unweighted leaf bones".into());
        }
        if let Some(n) = self.max_influences {
            r.push(format!("at most {n} influence(s) per vertex"));
        }
        if self.normalize_weights {
            r.push("normalise weights".into());
        }
        match self.single_root {
            RootRule::Off => {}
            RootRule::Require => r.push("single root bone required".into()),
            RootRule::Add => r.push("single root bone (added when needed)".into()),
        }
        if self.check_humanoid {
            r.push("check required humanoid bones".into());
        }
        if self.humanoid_names {
            r.push("rename humanoid bones to the engine's names".into());
        }
        if self.sanitize_names {
            r.push("replace characters the engine rejects in names".into());
        }
        if let Some(f) = self.fps {
            r.push(format!("resample clips at {f} fps"));
        }
        if self.warn_constraints {
            r.push("warn about constraints the engine does not import".into());
        }
        if !self.bake_dynamics {
            r.push("remove secondary motion without baking it".into());
        }
        r
    }

    /// JSON description (`--list-profiles --report json`, MCP `list_profiles`).
    pub fn to_json(&self, source: &str) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        v["source"] = json!(source);
        v["rules"] = json!(self.rules());
        v
    }
}

/// Parse and validate a profile from JSON text.
pub fn from_json_str(text: &str) -> Result<ExportProfile, ProfileError> {
    let v: Value = serde_json::from_str(text).map_err(|e| perr("PROFILE_INVALID", format!("not JSON: {e}")))?;
    from_json(&v)
}

/// Parse and validate a profile from a JSON value. Unknown keys are errors.
pub fn from_json(v: &Value) -> Result<ExportProfile, ProfileError> {
    if !v.is_object() {
        return Err(perr("PROFILE_INVALID", "a profile must be a JSON object"));
    }
    let p: ExportProfile = serde_json::from_value(v.clone()).map_err(|e| perr("PROFILE_INVALID", e.to_string()))?;
    p.validate()?;
    Ok(p)
}

/// Read one preset file. A preset may not reuse a built-in name.
pub fn load_file(path: &Path) -> Result<ExportProfile, ProfileError> {
    let text = std::fs::read_to_string(path).map_err(|e| perr("PROFILE_IO", format!("cannot read {}: {e}", path.display())))?;
    let p = from_json_str(&text).map_err(|e| perr(e.code, format!("{}: {}", path.display(), e.message)))?;
    if is_builtin(&p.name) {
        return Err(perr("PROFILE_READ_ONLY", format!("{}: '{}' is a built-in profile name; choose another name", path.display(), p.name)));
    }
    Ok(p)
}

/// The presets in `dir` (`*.json`, by name), and the files that failed.
/// A directory that does not exist has no presets.
pub fn list_user(dir: &Path) -> (Vec<ExportProfile>, Vec<(PathBuf, ProfileError)>) {
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return (ok, failed) };
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json"))).collect();
    files.sort();
    for f in files {
        match load_file(&f) {
            Ok(p) => ok.push(p),
            Err(e) => failed.push((f, e)),
        }
    }
    ok.sort_by(|a, b| a.name.cmp(&b.name));
    (ok, failed)
}

/// Write `p` as `<dir>/<name>.json` (pretty JSON, LF). Built-in names are
/// read-only; an existing preset is replaced.
pub fn save_user(dir: &Path, p: &ExportProfile) -> Result<PathBuf, ProfileError> {
    p.validate()?;
    if is_builtin(&p.name) {
        return Err(perr("PROFILE_READ_ONLY", format!("'{}' is a built-in profile and cannot be overwritten; save under another name", p.name)));
    }
    std::fs::create_dir_all(dir).map_err(|e| perr("PROFILE_IO", format!("cannot create {}: {e}", dir.display())))?;
    let path = dir.join(format!("{}.json", p.name));
    let text = serde_json::to_string_pretty(p).map_err(|e| perr("PROFILE_IO", e.to_string()))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| perr("PROFILE_IO", format!("cannot write {}: {e}", path.display())))?;
    Ok(path)
}

/// A built-in name, a preset name in `user_dir`, or a path to a preset
/// file (anything ending in `.json` or containing a path separator).
pub fn resolve(spec: &str, user_dir: Option<&Path>) -> Result<ExportProfile, ProfileError> {
    let spec = spec.trim();
    if let Some(p) = builtin(spec) {
        return Ok(p);
    }
    if spec.ends_with(".json") || spec.contains('/') || spec.contains('\\') {
        return load_file(Path::new(spec));
    }
    if valid_name(spec)
        && let Some(dir) = user_dir
    {
        let path = dir.join(format!("{spec}.json"));
        if path.is_file() {
            let p = load_file(&path)?;
            if p.name != spec {
                return Err(perr("PROFILE_INVALID", format!("{} names the profile '{}', not '{spec}'", path.display(), p.name)));
            }
            return Ok(p);
        }
    }
    let mut known: Vec<String> = BUILTIN_NAMES.iter().map(|s| s.to_string()).collect();
    if let Some(dir) = user_dir {
        known.extend(list_user(dir).0.into_iter().map(|p| p.name));
    }
    Err(perr("PROFILE_NOT_FOUND", format!("no export profile '{spec}' (known: {}; or give a path to a .json preset)", known.join(", "))))
}

/// Does writing `path` match the profile's extension? glTF and GLB count
/// as the same format.
pub fn extension_matches(p: &ExportProfile, path: &Path) -> bool {
    let Some(want) = &p.extension else { return true };
    let have = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let family = |e: &str| if e == "gltf" { "glb".to_string() } else { e.to_string() };
    family(&have) == family(want)
}

/// `path` with the profile's extension (unchanged when the profile has none).
pub fn with_extension(p: &ExportProfile, path: &Path) -> PathBuf {
    match &p.extension {
        Some(e) if !extension_matches(p, path) => path.with_extension(e),
        _ => path.to_path_buf(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RemovedBone {
    pub skeleton: String,
    pub bone: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RenamedBone {
    pub skeleton: String,
    pub from: String,
    pub to: String,
}

/// What [`prepare`] changed in the copy (the Studio preview and the JSON
/// result); every item also has a report entry.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Changes {
    pub removed_bones: Vec<RemovedBone>,
    pub renamed: Vec<RenamedBone>,
    pub renamed_nodes: Vec<(String, String)>,
    /// Skeletons that received an added root bone.
    pub added_roots: Vec<String>,
    pub removed_constraints: Vec<String>,
    pub dropped_channels: usize,
    pub trimmed_vertices: usize,
    pub normalized_vertices: usize,
    pub resampled_clips: Vec<String>,
    /// Clips that received simulated secondary motion (ADR-0078).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baked_dynamics: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The transformed copy, its report and the change summary.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub scene: IrScene,
    pub report: FidelityReport,
    pub changes: Changes,
}

impl Prepared {
    /// JSON record of the profile step (CLI, MCP).
    pub fn to_json(&self, profile: &ExportProfile) -> Value {
        json!({ "name": profile.name, "engine": profile.engine.id(), "report": self.report, "changes": self.changes })
    }
}

fn list(names: &[String]) -> String {
    let mut s = names.iter().take(LIST_LIMIT).map(String::as_str).collect::<Vec<_>>().join(", ");
    if names.len() > LIST_LIMIT {
        s.push_str(&format!(" and {} more", names.len() - LIST_LIMIT));
    }
    s
}

fn info(rep: &mut FidelityReport, code: &str, message: String) {
    rep.push(Category::Warning, Severity::Info, code, message);
}

/// Godot's name for the VRM humanoid bone `vrm` (`leftUpperArm` ->
/// `LeftUpperArm`); `None` for names outside `SkeletonProfileHumanoid`.
pub fn godot_humanoid_name(vrm: &str) -> Option<&'static str> {
    let mut c = vrm.chars();
    let first = c.next()?;
    if !first.is_ascii_lowercase() {
        return None;
    }
    let want: String = first.to_ascii_uppercase().to_string() + c.as_str();
    GODOT_HUMANOID[1..].iter().copied().find(|g| *g == want)
}

/// Transform a copy of `scene` for `profile` and report every change and
/// target finding. `path` is the output file (for the extension check).
/// The input scene is never modified.
pub fn prepare(scene: &IrScene, profile: &ExportProfile, path: Option<&Path>) -> Prepared {
    let mut s = scene.clone();
    let mut rep = FidelityReport::new(OPERATION, format!("profile:{}", profile.name));
    let mut ch = Changes::default();
    rep.read("PROFILE_APPLIED", format!("export profile '{}' ({}): {}", profile.name, profile.engine.label(), profile.rules()[1..].join("; ")));
    if let Some(p) = path
        && !extension_matches(profile, p)
    {
        rep.warning(
            "PROFILE_FORMAT_MISMATCH",
            format!(
                "profile '{}' expects .{} files but {} is being written; the format follows the file extension{}",
                profile.name,
                profile.extension.as_deref().unwrap_or_default(),
                p.display(),
                if profile.engine == Engine::Unity { " (Unity imports glTF only through the glTFast package)" } else { "" }
            ),
        );
    }
    // First, so bone filtering and renaming carry the baked keys.
    bake_dynamics(&mut s, profile.bake_dynamics, profile.fps.unwrap_or(DYNAMICS_BAKE_FPS), &mut rep, &mut ch);
    let skeleton_ids: Vec<SkeletonId> = s.skeletons.iter().map(|k| k.id).collect();
    if profile.deform_only || profile.strip_leaf_bones {
        for &id in &skeleton_ids {
            filter_bones(&mut s, id, profile, &mut rep, &mut ch);
        }
        drop_dangling_constraints(&mut s, &mut rep, &mut ch);
    }
    if profile.single_root != RootRule::Off {
        for &id in &skeleton_ids {
            single_root(&mut s, id, profile.single_root, &mut rep, &mut ch);
        }
    }
    if profile.humanoid_names {
        for &id in &skeleton_ids {
            rename_humanoid(&mut s, id, &mut rep, &mut ch);
        }
    }
    if profile.sanitize_names {
        sanitize(&mut s, &mut rep, &mut ch);
    }
    if profile.engine != Engine::Generic {
        duplicate_names(&s, &mut rep);
    }
    if profile.check_humanoid {
        check_humanoid(&s, profile.engine, &mut rep);
    }
    weights(&mut s, profile, &mut rep, &mut ch);
    if let Some(fps) = profile.fps {
        resample(&mut s, fps, &mut rep, &mut ch);
    }
    if profile.warn_constraints && !(s.rig.constraints.is_empty() && s.rig.opaque_constraints.is_empty()) {
        let n = s.rig.constraints.len() + s.rig.opaque_constraints.len();
        rep.warning(
            "PROFILE_CONSTRAINTS_UNSUPPORTED",
            format!(
                "{n} rig constraint(s) (IK, aim, limits, drivers, ...) stay in the project only: {} documents no import of rig constraints from FBX or glTF; bake the motion into clips or rebuild the setup in the engine",
                profile.engine.label()
            ),
        );
    }
    import_hints(profile, &mut rep);
    Prepared { scene: s, report: rep, changes: ch }
}

/// Bone indices of skeleton `sk` that carry a non-zero skin weight.
fn weighted_bones(s: &IrScene, sk: SkeletonId, n: usize) -> Vec<bool> {
    let mut w = vec![false; n];
    for skin in s.meshes.iter().filter_map(|m| m.skin.as_ref()).filter(|k| k.skeleton == sk) {
        for i in skin.influences_per_vertex.iter().flatten() {
            if i.weight > 0.0
                && let Some(slot) = w.get_mut(i.bone_index as usize)
            {
                *slot = true;
            }
        }
    }
    w
}

fn rigid_bones(s: &IrScene, sk: SkeletonId) -> BTreeSet<u32> {
    s.rig.rigid.iter().filter(|r| r.skeleton == sk).map(|r| r.bone_id).collect()
}

fn filter_bones(s: &mut IrScene, sk: SkeletonId, profile: &ExportProfile, rep: &mut FidelityReport, ch: &mut Changes) {
    let Some(skel) = s.skeleton(sk) else { return };
    let skel_name = skel.name.clone();
    let n = skel.bones.len();
    let weighted = weighted_bones(s, sk, n);
    let rigid = rigid_bones(s, sk);
    let mut remove: Vec<(u32, String, &'static str)> = Vec::new();
    let mut removed = vec![false; n];
    let mut kept = Vec::new();
    if profile.deform_only {
        for (i, b) in skel.bones.iter().enumerate().filter(|(_, b)| !b.deform) {
            if weighted[i] || rigid.contains(&b.id) {
                kept.push(b.name.clone());
            } else {
                removed[i] = true;
                remove.push((b.id, b.name.clone(), "not a deform bone"));
            }
        }
    }
    if profile.strip_leaf_bones {
        let mut has_child = vec![false; n];
        for (i, b) in skel.bones.iter().enumerate() {
            if b.parent_index >= 0 && !removed[i] {
                has_child[b.parent_index as usize] = true;
            }
        }
        for (i, b) in skel.bones.iter().enumerate() {
            if !removed[i] && !has_child[i] && b.parent_index >= 0 && !weighted[i] && !rigid.contains(&b.id) && !b.standard_map.contains_key("humanoid") {
                removed[i] = true;
                remove.push((b.id, b.name.clone(), "leaf bone without skin weights"));
            }
        }
    }
    if !kept.is_empty() {
        rep.warning(
            "PROFILE_NONDEFORM_BONE_KEPT",
            format!("skeleton '{skel_name}': {} non-deform bone(s) kept because they carry skin weights or rigid parts: {}", kept.len(), list(&kept)),
        );
    }
    // Parents before children (skeleton order), so each removal composes
    // with an already-updated parent.
    let order: BTreeMap<u32, usize> = skel.bones.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    remove.sort_by_key(|(id, _, _)| order.get(id).copied().unwrap_or(usize::MAX));
    for (id, name, reason) in remove {
        adjust_children_animation(s, sk, id, &skel_name, &name, rep, ch);
        adjust_expressions(s, sk, id, &skel_name, &name, rep);
        match rig_tools::delete_bones(s, sk, &[id]).and_then(|out| out.cmd.apply(s).map(|_| out.notes)) {
            Ok(notes) => {
                rep.push(Category::Dropped, Severity::Medium, "PROFILE_BONE_REMOVED", format!("skeleton '{skel_name}': bone '{name}' removed ({reason}); its children keep their world transforms"));
                for note in notes {
                    rep.push(Category::Dropped, Severity::Medium, "PROFILE_RIG_DATA_REMOVED", format!("skeleton '{skel_name}': {note}"));
                    if let Some(c) = note.strip_prefix("removed constraint '").and_then(|r| r.split('\'').next()) {
                        ch.removed_constraints.push(c.to_string());
                    }
                }
                ch.removed_bones.push(RemovedBone { skeleton: skel_name.clone(), bone: name, reason: reason.into() });
            }
            Err(e) => rep.error("PROFILE_TRANSFORM_FAILED", format!("skeleton '{skel_name}': bone '{name}' could not be removed: {e}")),
        }
    }
}

/// Before bone `id` is removed: drop its channels and re-express its
/// children's channels in the grandparent's frame (exact for a uniformly
/// scaled, unanimated bone; otherwise reported as approximated).
fn adjust_children_animation(s: &mut IrScene, sk: SkeletonId, id: u32, skel_name: &str, name: &str, rep: &mut FidelityReport, ch: &mut Changes) {
    let Some(skel) = s.skeleton(sk) else { return };
    let Some(idx) = skel.index_of(id) else { return };
    let rest: Trs = skel.bones[idx].rest_local;
    let children: BTreeSet<u32> = skel.bones.iter().filter(|b| b.parent_index == idx as i32).map(|b| b.id).collect();
    let targets_bone = |t: &AnimTarget, b: u32| matches!(*t, AnimTarget::Bone { skeleton, bone_id } if skeleton == sk && bone_id == b);
    let animated = s.animations.iter().any(|c| c.channels.iter().any(|x| targets_bone(&x.target, id)));
    let uniform = (rest.s[0] - rest.s[1]).abs() < 1e-9 && (rest.s[0] - rest.s[2]).abs() < 1e-9;
    let mut dropped = 0usize;
    let mut changed = 0usize;
    let mut sheared = false;
    for clip in &mut s.animations {
        let before = clip.channels.len();
        clip.channels.retain(|x| !targets_bone(&x.target, id));
        dropped += before - clip.channels.len();
        for x in clip.channels.iter_mut() {
            let AnimTarget::Bone { skeleton, bone_id } = x.target else { continue };
            if skeleton != sk || !children.contains(&bone_id) || x.problem().is_some() {
                continue;
            }
            let Some(w) = x.width() else { continue };
            let groups = x.interpolation.groups();
            // Cubic splines store [in-tangent, value, out-tangent]: only
            // the value takes the parent's translation.
            let value_group = if groups == 3 { 1 } else { 0 };
            for (k, v) in x.values.chunks_exact_mut(w).enumerate() {
                let is_value = k % groups == value_group;
                match x.path {
                    AnimPath::Translation => {
                        let p = [f64::from(v[0]) * rest.s[0], f64::from(v[1]) * rest.s[1], f64::from(v[2]) * rest.s[2]];
                        let r = quat_rotate(rest.r, p);
                        let o = if is_value { rest.t } else { [0.0; 3] };
                        for (dst, (a, b)) in v.iter_mut().zip(r.iter().zip(o)) {
                            *dst = (a + b) as f32;
                        }
                    }
                    AnimPath::Rotation => {
                        let q = quat_mul(rest.r, [f64::from(v[0]), f64::from(v[1]), f64::from(v[2]), f64::from(v[3])]);
                        for (dst, c) in v.iter_mut().zip(q) {
                            *dst = c as f32;
                        }
                    }
                    AnimPath::Scale => {
                        for (dst, k) in v.iter_mut().zip(rest.s) {
                            *dst = (f64::from(*dst) * k) as f32;
                        }
                    }
                    AnimPath::Weights => {}
                }
            }
            changed += 1;
            sheared |= !uniform && matches!(x.path, AnimPath::Rotation | AnimPath::Scale);
        }
    }
    if dropped > 0 {
        ch.dropped_channels += dropped;
        rep.push(Category::Dropped, Severity::Medium, "PROFILE_ANIMATION_CHANNELS_DROPPED", format!("skeleton '{skel_name}': {dropped} animation channel(s) of the removed bone '{name}' dropped"));
    }
    if changed > 0 {
        rep.converted("PROFILE_ANIMATION_REPARENTED", format!("skeleton '{skel_name}': {changed} channel(s) of the children of '{name}' re-expressed in its parent's frame"));
    }
    if animated && !children.is_empty() {
        rep.approximated(
            "PROFILE_ANIMATION_APPROXIMATED",
            format!("skeleton '{skel_name}': the removed bone '{name}' was animated; its children now follow its rest pose instead of its motion"),
        );
    } else if sheared {
        rep.approximated(
            "PROFILE_ANIMATION_APPROXIMATED",
            format!("skeleton '{skel_name}': the removed bone '{name}' has a non-uniform rest scale; its children's rotation/scale keys cannot carry the shear exactly"),
        );
    }
}

/// Before bone `id` is removed: drop expression offsets on it and move its
/// children's translation offsets into the grandparent's frame.
fn adjust_expressions(s: &mut IrScene, sk: SkeletonId, id: u32, skel_name: &str, name: &str, rep: &mut FidelityReport) {
    let Some(skel) = s.skeleton(sk) else { return };
    let Some(idx) = skel.index_of(id) else { return };
    let rest = skel.bones[idx].rest_local;
    let children: BTreeSet<u32> = skel.bones.iter().filter(|b| b.parent_index == idx as i32).map(|b| b.id).collect();
    let mut dropped = Vec::new();
    for x in &mut s.rig.expressions {
        let before = x.bones.len();
        x.bones.retain(|o| !(o.skeleton == sk && o.bone == id));
        if x.bones.len() != before {
            dropped.push(x.name.clone());
        }
        for o in x.bones.iter_mut().filter(|o| o.skeleton == sk && children.contains(&o.bone)) {
            let t = o.offset.t;
            o.offset.t = quat_rotate(rest.r, [t[0] * rest.s[0], t[1] * rest.s[1], t[2] * rest.s[2]]);
        }
    }
    if !dropped.is_empty() {
        rep.push(
            Category::Dropped,
            Severity::Medium,
            "PROFILE_EXPRESSION_BONES_DROPPED",
            format!("skeleton '{skel_name}': the offsets on the removed bone '{name}' were dropped from expression(s) {}", list(&dropped)),
        );
    }
}

/// Remove constraints that read a bone which no longer exists.
fn drop_dangling_constraints(s: &mut IrScene, rep: &mut FidelityReport, ch: &mut Changes) {
    let exists = |s: &IrScene, k: BoneKey| s.skeleton(k.skeleton).is_some_and(|sk| sk.index_of(k.bone).is_some());
    let dangling: Vec<(u32, String)> = s
        .rig
        .constraints
        .iter()
        .filter(|c| c.kind.targets().iter().filter_map(|t| t.bone_key()).any(|k| !exists(s, k)))
        .map(|c| (c.id, c.name.clone()))
        .collect();
    for (id, name) in dangling {
        if (Cmd::RemoveConstraint { id }).apply(s).is_ok() {
            rep.push(Category::Dropped, Severity::Medium, "PROFILE_CONSTRAINT_REMOVED", format!("constraint '{name}' removed: it reads a removed bone"));
            ch.removed_constraints.push(name);
        }
    }
}

fn unique_bone_name(names: &BTreeSet<String>, want: &str) -> String {
    if !names.contains(want) {
        return want.to_string();
    }
    (2..).map(|i| format!("{want}_{i}")).find(|n| !names.contains(n)).unwrap_or_else(|| want.to_string())
}

fn single_root(s: &mut IrScene, sk: SkeletonId, rule: RootRule, rep: &mut FidelityReport, ch: &mut Changes) {
    let Some(skel) = s.skeleton(sk) else { return };
    let roots: Vec<(u32, String)> = skel.bones.iter().filter(|b| b.parent_index < 0).map(|b| (b.id, b.name.clone())).collect();
    if roots.len() <= 1 {
        return;
    }
    let skel_name = skel.name.clone();
    let names: Vec<String> = roots.iter().map(|r| r.1.clone()).collect();
    if rule == RootRule::Require {
        rep.error(
            "PROFILE_MULTIPLE_ROOTS",
            format!("skeleton '{skel_name}' has {} root bones ({}); the target needs a single root bone (use single_root \"add\" or parent them yourself)", roots.len(), list(&names)),
        );
        return;
    }
    let taken: BTreeSet<String> = skel.bones.iter().map(|b| b.name.clone()).collect();
    let name = unique_bone_name(&taken, ADDED_ROOT_NAME);
    let id = skel.next_bone_id();
    let mut cmds = vec![Cmd::AddBone { skeleton: sk, bone: IrBone::new(id, -1, name.clone(), Trs::IDENTITY, 0.1) }];
    cmds.extend(roots.iter().map(|(r, _)| Cmd::ReparentBone { skeleton: sk, bone_id: *r, new_parent: Some(id), keep_world: true }));
    match (Cmd::Batch { label: "export_profile_root".into(), cmds }).apply(s) {
        Ok(_) => {
            rep.converted(
                "PROFILE_ROOT_ADDED",
                format!("skeleton '{skel_name}' had {} root bones ({}); added the root bone '{name}' at the skeleton origin and parented them to it", roots.len(), list(&names)),
            );
            ch.added_roots.push(skel_name);
        }
        Err(e) => rep.error("PROFILE_TRANSFORM_FAILED", format!("skeleton '{skel_name}': a root bone could not be added: {e}")),
    }
}

fn rename_humanoid(s: &mut IrScene, sk: SkeletonId, rep: &mut FidelityReport, ch: &mut Changes) {
    let Some(skel) = s.skeleton_mut(sk) else { return };
    let skel_name = skel.name.clone();
    let mut unknown = Vec::new();
    let plan: Vec<(usize, &'static str)> = skel
        .bones
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let h = b.standard_map.get("humanoid")?;
            match godot_humanoid_name(h) {
                Some(g) => Some((i, g)),
                None => {
                    unknown.push(format!("'{}' ({h})", b.name));
                    None
                }
            }
        })
        .collect();
    let targets: BTreeSet<&str> = plan.iter().map(|p| p.1).collect();
    // Unmapped bones already using a target name step aside first.
    let mut names: BTreeSet<String> = skel.bones.iter().map(|b| b.name.clone()).collect();
    names.extend(targets.iter().map(|t| t.to_string()));
    let planned: BTreeSet<usize> = plan.iter().map(|p| p.0).collect();
    for i in 0..skel.bones.len() {
        if !planned.contains(&i) && targets.contains(skel.bones[i].name.as_str()) {
            let old = skel.bones[i].name.clone();
            let new = unique_bone_name(&names, &old);
            names.insert(new.clone());
            skel.bones[i].name = new.clone();
            rep.converted("PROFILE_NAME_CONFLICT", format!("skeleton '{skel_name}': bone '{old}' renamed to '{new}' because a humanoid bone takes the name '{old}'"));
            ch.renamed.push(RenamedBone { skeleton: skel_name.clone(), from: old, to: new });
        }
    }
    for (i, g) in plan {
        if skel.bones[i].name != g {
            let old = std::mem::replace(&mut skel.bones[i].name, g.to_string());
            rep.converted("PROFILE_BONE_RENAMED", format!("skeleton '{skel_name}': bone '{old}' renamed to '{g}' (Godot SkeletonProfileHumanoid)"));
            ch.renamed.push(RenamedBone { skeleton: skel_name.clone(), from: old, to: g.to_string() });
        }
    }
    if !unknown.is_empty() {
        rep.warning("PROFILE_HUMANOID_UNKNOWN", format!("skeleton '{skel_name}': humanoid role(s) outside SkeletonProfileHumanoid keep their names: {}", list(&unknown)));
    }
}

fn sanitize(s: &mut IrScene, rep: &mut FidelityReport, ch: &mut Changes) {
    let clean = |n: &str, bad: &[char]| -> String { n.chars().map(|c| if bad.contains(&c) { '_' } else { c }).collect() };
    for skel in &mut s.skeletons {
        let skel_name = skel.name.clone();
        let mut names: BTreeSet<String> = skel.bones.iter().map(|b| b.name.clone()).collect();
        for b in &mut skel.bones {
            let want = clean(&b.name, &GODOT_BONE_FORBIDDEN);
            if want != b.name {
                names.remove(&b.name);
                let new = unique_bone_name(&names, &want);
                names.insert(new.clone());
                let old = std::mem::replace(&mut b.name, new.clone());
                rep.converted("PROFILE_NAME_SANITIZED", format!("skeleton '{skel_name}': bone '{old}' renamed to '{new}' (Godot replaces ':' and '/' in bone names)"));
                ch.renamed.push(RenamedBone { skeleton: skel_name.clone(), from: old, to: new });
            }
        }
    }
    for n in &mut s.nodes {
        let want = clean(&n.name, &GODOT_NODE_FORBIDDEN);
        if want != n.name {
            let old = std::mem::replace(&mut n.name, want.clone());
            rep.converted("PROFILE_NAME_SANITIZED", format!("node '{old}' renamed to '{want}' (Godot node names cannot contain . : @ / \" %)"));
            ch.renamed_nodes.push((old, want));
        }
    }
}

fn duplicate_names(s: &IrScene, rep: &mut FidelityReport) {
    for skel in &s.skeletons {
        let mut seen = BTreeSet::new();
        let mut dup = BTreeSet::new();
        for b in &skel.bones {
            if !seen.insert(b.name.as_str()) {
                dup.insert(b.name.clone());
            }
        }
        if !dup.is_empty() {
            let d: Vec<String> = dup.into_iter().collect();
            rep.warning("PROFILE_DUPLICATE_BONE_NAMES", format!("skeleton '{}': bone names used more than once: {}; engines match bones by name", skel.name, list(&d)));
        }
    }
}

fn check_humanoid(s: &IrScene, engine: Engine, rep: &mut FidelityReport) {
    let mut any = false;
    for skel in &s.skeletons {
        let mapped: BTreeSet<&str> = skel.bones.iter().filter_map(|b| b.standard_map.get("humanoid")).map(String::as_str).collect();
        if mapped.is_empty() {
            continue;
        }
        any = true;
        let missing: Vec<String> = match engine {
            Engine::Godot => GODOT_REQUIRED
                .iter()
                .filter(|g| !mapped.iter().any(|m| godot_humanoid_name(m) == Some(**g)) && !skel.bones.iter().any(|b| b.name == **g))
                .map(|g| g.to_string())
                .collect(),
            _ => VRM_REQUIRED.iter().filter(|r| !mapped.contains(**r)).map(|r| r.to_string()).collect(),
        };
        if missing.is_empty() {
            continue;
        }
        let (code, what) = match engine {
            Engine::Godot => ("PROFILE_GODOT_HUMANOID_MISSING", "Godot SkeletonProfileHumanoid requires"),
            _ => ("PROFILE_UNITY_HUMANOID_MISSING", "a Unity Humanoid avatar needs at least 15 bones:"),
        };
        rep.warning(code, format!("skeleton '{}': {what} {} (map them in the Rig panel, standard 'humanoid')", skel.name, list(&missing)));
    }
    if !any {
        let fallback = match engine {
            Engine::Godot => "Godot imports it without humanoid retargeting",
            _ => "Unity imports it as a Generic rig",
        };
        rep.push(Category::Warning, Severity::Low, "PROFILE_HUMANOID_UNMAPPED", format!("no bone has a humanoid role; {fallback}"));
    }
}

fn weights(s: &mut IrScene, profile: &ExportProfile, rep: &mut FidelityReport, ch: &mut Changes) {
    if profile.engine == Engine::Generic && profile.max_influences.is_none() && !profile.normalize_weights {
        return;
    }
    for m in &mut s.meshes {
        let Some(skin) = m.skin.as_mut() else { continue };
        let (mut trimmed, mut lost_max, mut normalized, mut unnormal, mut unweighted) = (0usize, 0f32, 0usize, 0usize, 0usize);
        for infl in &mut skin.influences_per_vertex {
            if let Some(k) = profile.max_influences.map(|k| k as usize)
                && infl.len() > k
            {
                infl.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.bone_index.cmp(&b.bone_index)));
                let lost: f32 = infl[k..].iter().map(|i| i.weight.max(0.0)).sum();
                infl.truncate(k);
                let sum: f32 = infl.iter().map(|i| i.weight).sum();
                if sum > 0.0 {
                    infl.iter_mut().for_each(|i| i.weight /= sum);
                }
                trimmed += 1;
                lost_max = lost_max.max(lost);
            }
            let sum: f32 = infl.iter().map(|i| i.weight).sum();
            if sum <= 0.0 {
                unweighted += 1;
            } else if (sum - 1.0).abs() > NORMALIZE_TOLERANCE {
                if profile.normalize_weights {
                    infl.iter_mut().for_each(|i| i.weight /= sum);
                    normalized += 1;
                } else {
                    unnormal += 1;
                }
            }
        }
        if trimmed > 0 {
            rep.approximated(
                "PROFILE_INFLUENCES_TRIMMED",
                format!(
                    "mesh '{}': {trimmed} vertex(es) had more than {} influences; the smallest were removed and the rest renormalised (largest weight removed from one vertex: {lost_max:.4})",
                    m.name,
                    profile.max_influences.unwrap_or_default()
                ),
            );
            ch.trimmed_vertices += trimmed;
        }
        if normalized > 0 {
            rep.converted("PROFILE_NON_NORMALIZED_WEIGHTS", format!("mesh '{}': {normalized} vertex weight set(s) did not sum to 1 and were normalised", m.name));
            ch.normalized_vertices += normalized;
        }
        if unnormal > 0 {
            rep.warning("PROFILE_NON_NORMALIZED_WEIGHTS", format!("mesh '{}': {unnormal} vertex weight set(s) do not sum to 1 (the profile does not normalise weights)", m.name));
        }
        if unweighted > 0 && profile.engine != Engine::Generic {
            rep.warning("PROFILE_UNWEIGHTED_VERTICES", format!("mesh '{}': {unweighted} skinned vertex(es) have no weight; engines leave them at the bind pose or attach them to the root", m.name));
        }
    }
}

fn resample(s: &mut IrScene, fps: f64, rep: &mut FidelityReport, ch: &mut Changes) {
    let names: Vec<String> = s.animations.iter().map(|c| c.name.clone()).collect();
    for n in names {
        match crate::retarget::plan_resample(s, Some(&n), fps) {
            Ok(p) => match p.cmd.apply(s) {
                Ok(_) => {
                    rep.entries.extend(p.report.entries);
                    ch.resampled_clips.push(n);
                }
                Err(e) => rep.error("PROFILE_TRANSFORM_FAILED", format!("clip '{n}' could not be resampled: {e}")),
            },
            Err(e) => rep.warning("PROFILE_RESAMPLE_SKIPPED", format!("clip '{n}' kept its keys: {e}")),
        }
    }
}

pub use bw_dynamics::has_dynamics;

/// Bake the scene's secondary motion into its clips (ADR-0078), or with
/// `bake` false remove it unbaked. Engines read no Bonewrite springs, so an
/// export never carries them as settings. Every export without a profile
/// runs this too (`bw_builtins::batch::export_one`); the project file keeps
/// the settings.
pub fn bake_dynamics(s: &mut IrScene, bake: bool, fps: f64, rep: &mut FidelityReport, ch: &mut Changes) {
    // Springs first: the pose drivers read the spring bones' baked motion.
    bake_springs(s, bake, fps, rep, ch);
    bake_pose_drivers(s, bake, fps, rep, ch);
}

fn note_baked_clips(s: &IrScene, ch: &mut Changes) {
    for c in &s.animations {
        if !ch.baked_dynamics.contains(&c.name) {
            ch.baked_dynamics.push(c.name.clone());
        }
    }
}

fn bake_springs(s: &mut IrScene, bake: bool, fps: f64, rep: &mut FidelityReport, ch: &mut Changes) {
    let names: Vec<String> = s.rig.constraints.iter().filter(|c| c.kind.is_dynamic()).map(|c| c.name.clone()).collect();
    if names.is_empty() {
        return;
    }
    let n = names.len();
    let strip = |s: &mut IrScene, ch: &mut Changes| {
        bw_dynamics::strip_springs(s);
        ch.removed_constraints.extend(names.iter().cloned());
    };
    if !bake {
        strip(s, ch);
        rep.push(Category::Dropped, Severity::Medium, "PROFILE_DYNAMICS_DROPPED", format!("{n} spring constraint(s) removed without baking (the profile turns bake_dynamics off): the file has no secondary motion"));
        return;
    }
    if s.animations.is_empty() {
        strip(s, ch);
        rep.push(Category::Dropped, Severity::Info, "PROFILE_DYNAMICS_NO_CLIP", format!("{n} spring constraint(s) removed: the scene has no clip to bake their motion into (engines do not read Bonewrite springs)"));
        return;
    }
    match bw_dynamics::bake_springs(s, fps) {
        Ok(bakes) => {
            let looped = bakes.iter().filter(|b| b.looped).count();
            ch.removed_constraints.extend(names.iter().cloned());
            note_baked_clips(s, ch);
            rep.converted(
                "PROFILE_SPRINGS_BAKED",
                format!(
                    "{n} spring bone(s) simulated and baked into {} clip(s) as rotation keys at {fps} fps{}; the spring constraints are not written",
                    bakes.len(),
                    if looped > 0 { format!(" ({looped} looping clip(s) keyed on a second pass, so the loop has no jump)") } else { String::new() }
                ),
            );
        }
        Err(e) => {
            strip(s, ch);
            rep.error("PROFILE_TRANSFORM_FAILED", format!("spring bones could not be baked: {e}; they were removed"));
        }
    }
}

fn bake_pose_drivers(s: &mut IrScene, bake: bool, fps: f64, rep: &mut FidelityReport, ch: &mut Changes) {
    let n = s.rig.pose_drivers.len();
    if n == 0 {
        return;
    }
    if !bake {
        s.rig.pose_drivers.clear();
        rep.push(Category::Dropped, Severity::Medium, "PROFILE_DYNAMICS_DROPPED", format!("{n} pose driver(s) removed without baking (the profile turns bake_dynamics off): corrective shapes stay at their default weights"));
        return;
    }
    if s.animations.is_empty() {
        s.rig.pose_drivers.clear();
        rep.push(Category::Dropped, Severity::Info, "PROFILE_DYNAMICS_NO_CLIP", format!("{n} pose driver(s) removed: the scene has no clip to bake their weights into (the corrective shapes are kept as blend shapes)"));
        return;
    }
    match bw_dynamics::bake_pose_drivers(s, fps) {
        Ok(bakes) => {
            note_baked_clips(s, ch);
            let meshes = bakes.iter().map(|b| b.meshes).max().unwrap_or(0);
            let bones = bakes.iter().map(|b| b.bones).max().unwrap_or(0);
            let scaled = if bones > 0 { format!(" and as scale keys on {bones} bone(s)") } else { String::new() };
            rep.converted(
                "PROFILE_POSE_DRIVERS_BAKED",
                format!("{n} pose driver(s) evaluated and baked into {} clip(s) as morph weight keys on {meshes} mesh(es){scaled} at {fps} fps; the drivers are not written, the corrective shapes are", bakes.len()),
            );
        }
        Err(e) => {
            s.rig.pose_drivers.clear();
            rep.error("PROFILE_TRANSFORM_FAILED", format!("pose drivers could not be baked: {e}; they were removed"));
        }
    }
}
/// Import settings the target needs for the file Bonewrite writes.
fn import_hints(profile: &ExportProfile, rep: &mut FidelityReport) {
    let hint = match profile.engine {
        Engine::Unity => {
            "Unity: the FBX file is Y-up metres; keep Model tab > Convert Units on (Scale Factor 1) and choose Rig tab > Animation Type Humanoid or Generic; Bake Axis Conversion is optional"
        }
        Engine::Unreal => {
            "Unreal Engine: the FBX file is Y-up metres (UnitScaleFactor 100); enable Convert Scene and Convert Scene Unit in the FBX import options so the skeleton arrives in centimetres, Z-up, at Import Uniform Scale 1.0"
        }
        _ => return,
    };
    info(rep, "PROFILE_IMPORT_SETTINGS", hint.into());
}

#[cfg(test)]
#[path = "export_profile_tests.rs"]
mod tests;
