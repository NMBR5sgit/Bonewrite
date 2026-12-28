//! Export orchestration shared by the CLI, the Studio and the MCP server
//! (ADR-0069).
//!
//! * [`export_one`] is the one export path: the export profile (ADR-0057)
//!   prepares a copy of the scene, then the plugin host (or the native
//!   project writer for `.bonewrite`) writes it and returns its fidelity
//!   report. Every front end calls it, so a batch writes exactly what a
//!   single export writes.
//! * [`TargetList`] is a list of export targets (format, export profile,
//!   optional exporter and options) with an output folder and a file-name
//!   pattern such as `{name}_{profile}.{ext}`. The Studio keeps it in the
//!   project (extension key [`TARGETS_KEY`], schema [`TARGETS_SCHEMA`]) and
//!   as presets in `<user data>/export-targets`.
//! * [`BatchRun`] exports many inputs (files, or the open scene) to every
//!   target, one input or one output per [`BatchRun::step`], so the Studio
//!   can show progress and cancel between steps and the CLI can print as it
//!   goes. Each input is imported into a fresh scene; one failing input or
//!   target never stops the others; every input x target is reported.
//!
//! Format-agnostic: formats are chosen by the registry from the extension.

use bw_core::FidelityReport;
use bw_core::export_profile::{self as xp, Changes, ExportProfile};
use bw_core::naming::{PROJECT_EXTENSION, PROJECT_FORMAT_ID};
use bw_core::report::{Category, Severity};
use bw_ir::IrScene;
use bw_plugin_host::{HostError, OpOptions, Registry};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

/// Extension-bag key holding the project's target list.
pub const TARGETS_KEY: &str = "bonewrite:export_targets";
/// Schema id of a target list (project entry and preset file).
pub const TARGETS_SCHEMA: &str = "bonewrite.export-targets/1";
const TARGETS_SCHEMA_PREFIX: &str = "bonewrite.export-targets/";
/// Schema id of the batch run report.
pub const REPORT_SCHEMA: &str = "bonewrite.batch-report/1";
/// Target-list presets live in `<user data>/export-targets`.
pub const PRESET_DIR: &str = "export-targets";
pub const DEFAULT_PATTERN: &str = "{name}_{profile}.{ext}";
/// `{profile}` of a target without an export profile.
pub const NO_PROFILE: &str = "none";
/// Report code: the target list was not written into an exported file.
pub const TARGETS_NOT_WRITTEN: &str = "EXPORT_TARGETS_NOT_WRITTEN";
/// Placeholders a pattern may use.
pub const PLACEHOLDERS: [&str; 3] = ["name", "profile", "ext"];

fn is_project(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

/// Report attached to a host error, if the error carries one.
pub fn error_report(e: &HostError) -> Option<&FidelityReport> {
    match e {
        HostError::Plugin { report, .. } | HostError::ExportBlocked { report } => Some(report),
        _ => None,
    }
}

// ------------------------------------------------------------------ one export

/// One export: where, how, and through which profile.
#[derive(Debug, Clone, Copy)]
pub struct ExportRequest<'a> {
    pub path: &'a Path,
    /// Exporter plugin id; `None` = the profile's, else the extension's.
    pub exporter: Option<&'a str>,
    /// Exporter options JSON; `None` = the profile's.
    pub options_json: Option<&'a str>,
    pub profile: Option<&'a ExportProfile>,
    /// Write even when the profile or the pre-flight report has errors.
    pub force: bool,
}

/// What an export profile did to the copy (the CLI and MCP `profile`
/// record: same shape as `Prepared::to_json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileStep {
    pub name: String,
    pub engine: String,
    pub report: FidelityReport,
    pub changes: Changes,
}

/// Result of [`export_one`].
#[derive(Debug, Clone)]
pub struct Exported {
    pub plugin: Option<String>,
    /// The export report (also for a failed export when the host gave one).
    pub report: Option<FidelityReport>,
    pub profile: Option<ProfileStep>,
    /// The profile reported errors and nothing was written (without force).
    pub blocked: bool,
    /// Why nothing (or nothing valid) was written.
    pub error: Option<String>,
    /// The file was written and its report has no errors (or `force`).
    pub ok: bool,
}

/// Export `scene` (never modified) as `req` asks. A `.bonewrite` path
/// without an exporter saves a project; anything else goes through the
/// registry. The project's target list ([`TARGETS_KEY`]) is project data:
/// it is not written into other formats, and the export report says so.
pub fn export_one(reg: &Registry, scene: &IrScene, req: ExportRequest<'_>) -> Exported {
    let mut done = Exported { plugin: None, report: None, profile: None, blocked: false, error: None, ok: false };
    let mut options = req.options_json.map(str::to_string);
    let mut exporter = req.exporter.map(str::to_string);
    let mut copy: Cow<'_, IrScene> = Cow::Borrowed(scene);
    if let Some(profile) = req.profile {
        let prepared = xp::prepare(scene, profile, Some(req.path));
        let errors = prepared.report.has_errors();
        done.profile =
            Some(ProfileStep { name: profile.name.clone(), engine: profile.engine.id().to_string(), report: prepared.report, changes: prepared.changes });
        if errors && !req.force {
            done.blocked = true;
            done.error = Some("the export profile reported errors".into());
            return done;
        }
        options = options.or_else(|| profile.export_options.as_ref().map(Value::to_string));
        exporter = exporter.or_else(|| profile.exporter.clone());
        copy = Cow::Owned(prepared.scene);
    }
    let project = is_project(req.path) && exporter.is_none();
    // Secondary motion is baked for every file but the project (ADR-0078);
    // a profile has done it already.
    let mut dynamics: Option<FidelityReport> = None;
    if !project && req.profile.is_none() && copy.rig.constraints.iter().any(|c| c.kind.is_dynamic()) {
        let mut r = FidelityReport::new(xp::OPERATION, "secondary-motion");
        xp::bake_dynamics(copy.to_mut(), true, xp::DYNAMICS_BAKE_FPS, &mut r, &mut xp::Changes::default());
        if r.has_errors() && !req.force {
            done.blocked = true;
            done.error = Some("secondary motion could not be baked".into());
            done.report = Some(r);
            return done;
        }
        dynamics = Some(r);
    }
    let stripped = !project && copy.extensions.data.contains_key(TARGETS_KEY);
    if stripped {
        copy.to_mut().extensions.data.remove(TARGETS_KEY);
    }
    let result: Result<(FidelityReport, String), (String, Option<FidelityReport>)> = if project {
        if options.is_some() {
            Err(("the native project writer takes no options".into(), None))
        } else {
            bw_project::save(&copy, req.path)
                .map(|()| (FidelityReport::new("export", PROJECT_FORMAT_ID), PROJECT_FORMAT_ID.to_string()))
                .map_err(|e| (e.to_string(), None))
        }
    } else {
        let op = OpOptions { plugin_id: exporter, options_json: options, force: req.force, ..Default::default() };
        reg.export(&copy, req.path, op).map(|o| (o.report, o.plugin_id)).map_err(|e| (e.to_string(), error_report(&e).cloned()))
    };
    let note = |r: &mut FidelityReport| {
        if let Some(d) = &dynamics {
            r.entries.extend(d.entries.iter().cloned());
        }
        if stripped {
            r.push(
                Category::Dropped,
                Severity::Info,
                TARGETS_NOT_WRITTEN,
                format!("the project's export target list ({TARGETS_KEY}) is Bonewrite project data and was not written to this file"),
            );
        }
    };
    match result {
        Ok((mut report, plugin)) => {
            note(&mut report);
            // With force, errors were accepted explicitly; without it the
            // host blocks such an export before anything is written.
            done.ok = !report.has_errors() || req.force;
            done.plugin = Some(plugin);
            done.report = Some(report);
        }
        Err((msg, mut report)) => {
            if let Some(r) = report.as_mut() {
                note(r);
            }
            done.error = Some(msg);
            done.report = report;
        }
    }
    done
}

/// Read `path`: a native project, a `.zip` model archive (the archive
/// rule's model, ADR-0070), a folder (the same rule, ADR-0076), or any
/// registered importer; a model file's missing textures are then looked
/// for in folders near it ([`crate::folder::fill_nearby`]). Returns the
/// scene, its report and the plugin id; a report with errors is still
/// `Ok` (the caller decides).
pub fn import_one(
    reg: &Registry,
    path: &Path,
    importer: Option<&str>,
    options_json: Option<&str>,
) -> Result<(IrScene, FidelityReport, String), (String, Option<FidelityReport>)> {
    if crate::archive::is_archive(path) {
        return crate::archive::import_zip(reg, path, &crate::archive::ZipOptions::default(), importer, options_json);
    }
    if path.is_dir() {
        return crate::folder::import_folder(reg, path, None, importer, options_json);
    }
    let (mut scene, mut report, plugin) = import_plain(reg, path, importer, options_json)?;
    if plugin != PROJECT_FORMAT_ID {
        report.entries.extend(crate::folder::fill_nearby(&mut scene, path));
    }
    Ok((scene, report, plugin))
}

/// A project or one model file, exactly as stored (no archive, folder or
/// nearby-texture handling).
pub(crate) fn import_plain(
    reg: &Registry,
    path: &Path,
    importer: Option<&str>,
    options_json: Option<&str>,
) -> Result<(IrScene, FidelityReport, String), (String, Option<FidelityReport>)> {
    if is_project(path) {
        return bw_project::load(path).map(|(s, r)| (s, r, PROJECT_FORMAT_ID.to_string())).map_err(|e| (e.to_string(), None));
    }
    let op = OpOptions { plugin_id: importer.map(str::to_string), options_json: options_json.map(str::to_string), ..Default::default() };
    reg.import(path, op).map(|o| (o.scene, o.report, o.plugin_id)).map_err(|e| (e.to_string(), error_report(&e).cloned()))
}

// ------------------------------------------------------------------ targets

/// One export target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    /// File extension without the dot (`glb`, `fbx`, `usda`, `bonewrite`).
    pub format: String,
    /// Export profile: a built-in or preset name, or a preset file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Exporter plugin id (default: the profile's, else the extension's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exporter: Option<String>,
    /// Exporter options (a JSON object; default: the profile's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_options: Option<Value>,
    /// Fields from a newer build: kept when the list is written back.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Target {
    pub fn new(format: &str, profile: Option<&str>) -> Self {
        Self {
            format: format.trim().trim_start_matches('.').to_ascii_lowercase(),
            profile: profile.map(str::to_string),
            exporter: None,
            export_options: None,
            extra: BTreeMap::new(),
        }
    }
}

/// Is `f` a usable format (1 to 16 ASCII letters or digits, no dot)?
pub fn valid_format(f: &str) -> bool {
    !f.is_empty() && f.len() <= 16 && f.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Targets, output folder and file-name pattern.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetList {
    pub schema: String,
    /// Where outputs go (`None`: the front end decides, e.g. the source's folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<String>,
    #[serde(default = "default_pattern")]
    pub pattern: String,
    #[serde(default)]
    pub targets: Vec<Target>,
    /// Fields from a newer build: kept when the list is written back.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_pattern() -> String {
    DEFAULT_PATTERN.into()
}

impl Default for TargetList {
    fn default() -> Self {
        Self { schema: TARGETS_SCHEMA.into(), output_dir: None, pattern: DEFAULT_PATTERN.into(), targets: Vec::new(), extra: BTreeMap::new() }
    }
}

impl TargetList {
    /// Parse a list. Schema `bonewrite.export-targets/1` only; a newer
    /// major is refused (never half-read). Unknown fields are kept and
    /// returned as notes, never silently dropped.
    pub fn from_value(v: &Value) -> Result<(Self, Vec<String>), String> {
        let schema = v.get("schema").and_then(Value::as_str).ok_or("an export target list needs \"schema\": \"bonewrite.export-targets/1\"")?;
        let major = schema.strip_prefix(TARGETS_SCHEMA_PREFIX).ok_or_else(|| format!("'{schema}' is not an export target list"))?;
        if major != "1" {
            return Err(format!("export target list schema '{schema}' is newer than {TARGETS_SCHEMA}; it is kept unchanged but this build cannot use it"));
        }
        let list: Self = serde_json::from_value(v.clone()).map_err(|e| format!("export target list: {e}"))?;
        list.validate()?;
        let mut notes: Vec<String> = list.extra.keys().map(|k| format!("export target list field '{k}' is not understood by this build; it is kept")).collect();
        for (i, t) in list.targets.iter().enumerate() {
            notes.extend(t.extra.keys().map(|k| format!("target {} field '{k}' is not understood by this build; it is kept", i + 1)));
        }
        Ok((list, notes))
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Rules serde cannot express.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != TARGETS_SCHEMA {
            return Err(format!("schema: expected \"{TARGETS_SCHEMA}\", got \"{}\"", self.schema));
        }
        check_pattern(&self.pattern)?;
        for (i, t) in self.targets.iter().enumerate() {
            if !valid_format(&t.format) {
                return Err(format!("target {}: format '{}' must be 1 to 16 letters or digits, without the dot", i + 1, t.format));
            }
            if t.export_options.as_ref().is_some_and(|o| !o.is_object()) {
                return Err(format!("target {}: export_options must be a JSON object", i + 1));
            }
            if t.profile.as_deref().is_some_and(|p| p.trim().is_empty()) || t.exporter.as_deref().is_some_and(|p| p.trim().is_empty()) {
                return Err(format!("target {}: profile and exporter must not be empty (omit them instead)", i + 1));
            }
        }
        Ok(())
    }

    /// The list stored in `scene` (`Ok(None)` when there is none).
    pub fn from_scene(scene: &IrScene) -> Result<Option<(Self, Vec<String>)>, String> {
        scene.extensions.data.get(TARGETS_KEY).map(Self::from_value).transpose()
    }

    /// The undoable command that stores this list in the project.
    pub fn store_cmd(&self) -> bw_core::Cmd {
        bw_core::Cmd::SetExtension { key: TARGETS_KEY.into(), value: Some(self.to_value()) }
    }
}

// ------------------------------------------------------------------ patterns

const FORBIDDEN: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

/// Check a pattern's syntax with sample values.
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    expand_pattern(pattern, "name", "profile", "ext").map(|_| ())
}

/// Expand `{name}`, `{profile}` and `{ext}`. The result is a relative path
/// (sub-folders allowed, no `..`, no drive or root) whose extension is
/// `.{ext}`, so the format the extension selects is the target's format.
pub fn expand_pattern(pattern: &str, name: &str, profile: &str, ext: &str) -> Result<PathBuf, String> {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        if rest[i..].starts_with('}') {
            return Err(format!("pattern '{pattern}': '}}' without '{{'"));
        }
        let Some(j) = rest[i..].find('}') else { return Err(format!("pattern '{pattern}': '{{' without '}}'")) };
        let key = &rest[i + 1..i + j];
        if key.contains('{') {
            return Err(format!("pattern '{pattern}': '{{' without '}}'"));
        }
        out.push_str(match key {
            "name" => name,
            "profile" => profile,
            "ext" => ext,
            other => return Err(format!("pattern '{pattern}': unknown placeholder {{{other}}} (use {{name}}, {{profile}}, {{ext}})")),
        });
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    if out.trim().is_empty() {
        return Err(format!("pattern '{pattern}' gives an empty file name"));
    }
    if let Some(c) = out.chars().find(|c| FORBIDDEN.contains(c) || c.is_control()) {
        return Err(format!("pattern '{pattern}' gives '{out}', which contains '{c}' (not allowed in file names)"));
    }
    let p = PathBuf::from(out.replace('\\', "/"));
    if !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("pattern '{pattern}' must give a path inside the output folder (no root, drive, '.' or '..')"));
    }
    let has = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    if has.as_deref() != Some(&ext.to_ascii_lowercase()) {
        return Err(format!("pattern '{pattern}' must end with .{{ext}} so the file is written as .{ext} (it gives '{}')", p.display()));
    }
    // Rebuild with the platform's separator.
    Ok(p.components().collect())
}

// ------------------------------------------------------------------ inputs

/// Extensions the registry's importers read, plus the native project and
/// `.zip` and `.rar` model archives (ADR-0070, ADR-0077).
pub fn importable_extensions(reg: &Registry) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = reg
        .plugins()
        .iter()
        .filter(|p| p.has_importer())
        .flat_map(|p| p.manifest.importer.iter().flat_map(|i| i.extensions.iter().map(|e| e.trim_start_matches('.').to_ascii_lowercase())))
        .collect();
    s.insert(PROJECT_EXTENSION.into());
    s.extend(crate::archive::ARCHIVE_EXTENSIONS.map(String::from));
    s
}

fn wildcard(pat: &[char], s: &[char]) -> bool {
    match pat.split_first() {
        None => s.is_empty(),
        Some(('*', rest)) => (0..=s.len()).any(|k| wildcard(rest, &s[k..])),
        Some(('?', rest)) => !s.is_empty() && wildcard(rest, &s[1..]),
        Some((c, rest)) => s.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && wildcard(rest, &s[1..]),
    }
}

/// Does the file name `name` match `pattern` (`*`, `?`; ASCII case-insensitive)?
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = name.chars().collect();
    wildcard(&p, &s)
}

fn files_in(dir: &Path, keep: impl Fn(&str) -> bool) -> Result<Vec<PathBuf>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
    let mut v: Vec<PathBuf> =
        rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file() && p.file_name().is_some_and(|n| keep(&n.to_string_lossy()))).collect();
    v.sort();
    Ok(v)
}

/// Expand input specs: a file stays as given; a folder gives the files in
/// it (not sub-folders) that an importer reads; a file name with `*` or
/// `?` matches files in its folder. A folder or pattern that matches
/// nothing is an error. The result is sorted by path, without duplicates.
pub fn collect_inputs(reg: &Registry, specs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let exts = importable_extensions(reg);
    let mut out = Vec::new();
    for spec in specs {
        let name = spec.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let found = if spec.is_dir() {
            let v = files_in(spec, |n| Path::new(n).extension().is_some_and(|e| exts.contains(&e.to_string_lossy().to_ascii_lowercase())))?;
            if v.is_empty() {
                return Err(format!("{} has no file an importer reads", spec.display()));
            }
            v
        } else if name.contains(['*', '?']) {
            let dir = match spec.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => PathBuf::from("."),
            };
            if dir.to_string_lossy().contains(['*', '?']) {
                return Err(format!("{}: wildcards are only supported in the file name", spec.display()));
            }
            let v = files_in(&dir, |n| glob_match(&name, n))?;
            if v.is_empty() {
                return Err(format!("{} matches no file", spec.display()));
            }
            v
        } else {
            vec![spec.clone()]
        };
        out.extend(found);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

// ------------------------------------------------------------------ presets

fn valid_preset_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Write `list` as `<dir>/<name>.json` (pretty JSON, LF); an existing
/// preset of that name is replaced (same rule as export-profile presets).
pub fn save_preset(dir: &Path, name: &str, list: &TargetList) -> Result<PathBuf, String> {
    let name = name.trim();
    if !valid_preset_name(name) {
        return Err(format!("preset name '{name}' must be 1 to 64 characters of A-Z, a-z, 0-9, '_' or '-'"));
    }
    list.validate()?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.json"));
    let text = serde_json::to_string_pretty(&list.to_value()).map_err(|e| e.to_string())?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// Read a preset file (or any `.json` target list).
pub fn load_preset_file(path: &Path) -> Result<(TargetList, Vec<String>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: not JSON: {e}", path.display()))?;
    TargetList::from_value(&v).map_err(|e| format!("{}: {e}", path.display()))
}

/// A preset: its name (file stem) and its list.
pub type NamedList = (String, TargetList);
/// A preset file that failed to load, and why.
pub type LoadFailure = (PathBuf, String);

/// The presets in `dir` by name, and the files that failed to load. A
/// folder that does not exist has no presets.
pub fn list_presets(dir: &Path) -> (Vec<NamedList>, Vec<LoadFailure>) {
    let (mut ok, mut failed) = (Vec::new(), Vec::new());
    let Ok(files) = files_in(dir, |n| Path::new(n).extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))) else { return (ok, failed) };
    for f in files {
        match load_preset_file(&f) {
            Ok((l, _)) => ok.push((f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(), l)),
            Err(e) => failed.push((f, e)),
        }
    }
    (ok, failed)
}

/// A preset name in `dir`, a `.json` file, or a `.bonewrite` project whose
/// target list is used.
pub fn resolve_list(spec: &str, dir: Option<&Path>) -> Result<(TargetList, Vec<String>), String> {
    let spec = spec.trim();
    let path = Path::new(spec);
    if is_project(path) {
        let (scene, _) = bw_project::load(path).map_err(|e| format!("cannot open project {spec}: {e}"))?;
        return TargetList::from_scene(&scene)?.ok_or_else(|| format!("project {spec} has no export target list"));
    }
    if spec.ends_with(".json") || spec.contains(['/', '\\']) {
        return load_preset_file(path);
    }
    if valid_preset_name(spec)
        && let Some(d) = dir
        && d.join(format!("{spec}.json")).is_file()
    {
        return load_preset_file(&d.join(format!("{spec}.json")));
    }
    let known: Vec<String> = dir.map(|d| list_presets(d).0.into_iter().map(|(n, _)| n).collect()).unwrap_or_default();
    Err(format!(
        "no export target preset '{spec}' (known: {}; or give a .json file or a .bonewrite project)",
        if known.is_empty() { "none".into() } else { known.join(", ") }
    ))
}

// ------------------------------------------------------------------ batch run

/// A target with its profile resolved (or the reason it could not be).
#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub target: Target,
    pub profile: Result<Option<ExportProfile>, String>,
}

impl ResolvedTarget {
    /// `{profile}`: the profile's name, [`NO_PROFILE`], or the unresolved spec.
    pub fn profile_label(&self) -> String {
        match &self.profile {
            Ok(Some(p)) => p.name.clone(),
            Ok(None) => NO_PROFILE.into(),
            Err(_) => self.target.profile.clone().unwrap_or_else(|| NO_PROFILE.into()),
        }
    }
}

/// Resolve every target's profile with `xp::resolve` (presets in `dir`).
pub fn resolve_targets(targets: &[Target], dir: Option<&Path>) -> Vec<ResolvedTarget> {
    targets
        .iter()
        .map(|t| ResolvedTarget { target: t.clone(), profile: t.profile.as_deref().map(|s| xp::resolve(s, dir).map_err(|e| e.to_string())).transpose() })
        .collect()
}

/// Something to export: a file (imported fresh) or an open scene.
#[derive(Debug, Clone)]
pub enum Source {
    File(PathBuf),
    Scene { name: String, scene: Box<IrScene> },
}

impl Source {
    /// `{name}`: the file stem, or the scene's name.
    pub fn name(&self) -> String {
        match self {
            Self::File(p) => p.file_stem().map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned()),
            Self::Scene { name, .. } => name.clone(),
        }
    }
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File(p) => Some(p),
            Self::Scene { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatchOptions {
    /// Replace output files that already exist (otherwise they are refused).
    pub overwrite: bool,
    /// Write despite profile or pre-flight errors.
    pub force: bool,
    pub importer: Option<String>,
    pub import_options: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Written; its report has no errors (or they were forced).
    Written,
    /// The export failed, or the output path could not be made.
    Failed,
    /// The export profile reported errors; nothing written.
    Blocked,
    /// The output exists and overwriting was not allowed; nothing written.
    Exists,
    /// The input could not be imported, so this output was not attempted.
    Skipped,
    /// The run was cancelled before this output.
    Cancelled,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Exists => "exists",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Report entries by category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub read: usize,
    pub converted: usize,
    pub approximated: usize,
    pub dropped: usize,
    pub warning: usize,
    pub error: usize,
}

impl Counts {
    pub fn add(&mut self, r: &FidelityReport) {
        self.read += r.count(Category::Read);
        self.converted += r.count(Category::Converted);
        self.approximated += r.count(Category::Approximated);
        self.dropped += r.count(Category::Dropped);
        self.warning += r.count(Category::Warning);
        self.error += r.count(Category::Error);
    }
}

/// One input x target.
#[derive(Debug, Clone, Serialize)]
pub struct OutputResult {
    /// 1-based target number.
    pub target: usize,
    pub format: String,
    pub profile: String,
    pub path: Option<PathBuf>,
    pub status: Status,
    pub plugin: Option<String>,
    /// Entries of the profile report and the export report together.
    pub counts: Counts,
    pub error: Option<String>,
    /// The export profile's step (its own report and changes).
    pub profile_step: Option<ProfileStep>,
    /// The export fidelity report.
    pub report: Option<FidelityReport>,
}

impl OutputResult {
    /// Every report of this output, profile first.
    pub fn reports(&self) -> impl Iterator<Item = &FidelityReport> {
        self.profile_step.as_ref().map(|p| &p.report).into_iter().chain(self.report.as_ref())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InputResult {
    /// The input file (`None` for an open scene).
    pub path: Option<PathBuf>,
    pub name: String,
    /// Imported without errors.
    pub ok: bool,
    pub plugin: Option<String>,
    pub error: Option<String>,
    pub import_report: Option<FidelityReport>,
    /// Per-input steps the front end ran after import (CLI flags).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Value>,
    pub steps_ok: bool,
    pub outputs: Vec<OutputResult>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub inputs: usize,
    pub inputs_failed: usize,
    pub targets: usize,
    pub outputs: usize,
    pub written: usize,
    /// Outputs not written for any reason other than cancellation.
    pub failed: usize,
    pub cancelled: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchReport {
    pub schema: &'static str,
    pub output_dir: PathBuf,
    pub pattern: String,
    pub overwrite: bool,
    pub force: bool,
    pub cancelled: bool,
    pub inputs: Vec<InputResult>,
    pub summary: Summary,
}

impl BatchReport {
    /// Every output in input x target order.
    pub fn outputs(&self) -> impl Iterator<Item = (&InputResult, &OutputResult)> {
        self.inputs.iter().flat_map(|i| i.outputs.iter().map(move |o| (i, o)))
    }
}

/// What a [`BatchRun::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Input `i` was read (or failed to); per-input steps may run now on
    /// [`BatchRun::scene_mut`].
    Imported(usize),
    /// Output `(input, target)` is done.
    Exported(usize, usize),
    Done,
}

/// A batch export in progress (see the module docs).
pub struct BatchRun {
    sources: Vec<Option<Source>>,
    targets: Vec<ResolvedTarget>,
    /// Output path (or why there is none) per input per target.
    plan: Vec<Vec<Result<PathBuf, String>>>,
    opts: BatchOptions,
    out_dir: PathBuf,
    pattern: String,
    results: Vec<InputResult>,
    scene: Option<IrScene>,
    next_target: usize,
    cancel: bool,
    cancelled: bool,
}

impl BatchRun {
    /// Plan every output up front: the pattern is expanded per input and
    /// target under `out_dir`; an output path that an earlier input x
    /// target already uses is a failure of the later one (paths compare
    /// case-insensitively, as on Windows and macOS).
    pub fn new(sources: Vec<Source>, targets: Vec<ResolvedTarget>, out_dir: &Path, pattern: &str, opts: BatchOptions) -> Self {
        let mut seen: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let plan = sources
            .iter()
            .map(|s| {
                let name = s.name();
                targets
                    .iter()
                    .enumerate()
                    .map(|(t, rt)| {
                        let rel = expand_pattern(pattern, &name, &rt.profile_label(), &rt.target.format)?;
                        let path = out_dir.join(rel);
                        let key = path.to_string_lossy().replace('\\', "/").to_lowercase();
                        if let Some((n, k)) = seen.get(&key) {
                            return Err(format!("{} is also the output of '{n}' target {}; add {{name}} or {{profile}} to the pattern", path.display(), k + 1));
                        }
                        seen.insert(key, (name.clone(), t));
                        Ok(path)
                    })
                    .collect()
            })
            .collect();
        Self {
            sources: sources.into_iter().map(Some).collect(),
            targets,
            plan,
            opts,
            out_dir: out_dir.to_path_buf(),
            pattern: pattern.to_string(),
            results: Vec::new(),
            scene: None,
            next_target: 0,
            cancel: false,
            cancelled: false,
        }
    }

    /// The planned output of `input` x `target`.
    pub fn planned(&self, input: usize, target: usize) -> Option<&Result<PathBuf, String>> {
        self.plan.get(input)?.get(target)
    }

    /// Stop before the next step; what is left is reported as cancelled.
    pub fn cancel(&mut self) {
        self.cancel = true;
    }

    /// (steps done, steps in total): one per input plus one per output.
    pub fn progress(&self) -> (usize, usize) {
        let per = 1 + self.targets.len();
        let total = self.sources.len() * per;
        let done = match self.results.len() {
            0 => 0,
            n if self.scene.is_some() => (n - 1) * per + 1 + self.next_target,
            n => n * per,
        };
        (done.min(total), total)
    }

    pub fn is_done(&self) -> bool {
        self.results.len() == self.sources.len() && self.scene.is_none()
    }

    /// Results so far (the last one may be in progress).
    pub fn results(&self) -> &[InputResult] {
        &self.results
    }

    /// The scene of the input being exported (after [`Event::Imported`]).
    pub fn scene_mut(&mut self) -> Option<&mut IrScene> {
        self.scene.as_mut()
    }

    /// Record the per-input steps of the current input.
    pub fn set_steps(&mut self, record: Value, ok: bool) {
        if let Some(r) = self.results.last_mut() {
            r.steps = Some(record);
            r.steps_ok = ok;
        }
    }

    fn unattempted(&self, input: usize, status: Status, why: &str) -> Vec<OutputResult> {
        (0..self.targets.len()).map(|t| self.output(input, t, status, Some(why.to_string()))).collect()
    }

    fn output(&self, input: usize, t: usize, status: Status, error: Option<String>) -> OutputResult {
        let rt = &self.targets[t];
        let path = self.plan[input][t].as_ref().ok().cloned();
        OutputResult {
            target: t + 1,
            format: rt.target.format.clone(),
            profile: rt.profile_label(),
            path,
            status,
            plugin: None,
            counts: Counts::default(),
            error,
            profile_step: None,
            report: None,
        }
    }

    fn finish_cancelled(&mut self) {
        self.cancelled = true;
        if self.scene.take().is_some() {
            let i = self.results.len() - 1;
            for t in self.next_target..self.targets.len() {
                let o = self.output(i, t, Status::Cancelled, Some("the batch was cancelled".into()));
                self.results[i].outputs.push(o);
            }
        }
        while self.results.len() < self.sources.len() {
            let i = self.results.len();
            let source = self.sources[i].take();
            let outputs = self.unattempted(i, Status::Cancelled, "the batch was cancelled");
            let (path, name) = source.map_or((None, String::new()), |s| (s.path().map(Path::to_path_buf), s.name()));
            self.results.push(InputResult {
                path,
                name,
                ok: false,
                plugin: None,
                error: Some("the batch was cancelled".into()),
                import_report: None,
                steps: None,
                steps_ok: true,
                outputs,
            });
        }
    }

    /// Do the next unit of work: read the next input, or write the next
    /// output of the current one.
    pub fn step(&mut self, reg: &Registry) -> Event {
        if self.is_done() {
            return Event::Done;
        }
        if self.cancel {
            self.finish_cancelled();
            return Event::Done;
        }
        if self.scene.is_none() {
            let i = self.results.len();
            let source = self.sources[i].take().expect("each input is read once");
            let name = source.name();
            let path = source.path().map(Path::to_path_buf);
            let read = match source {
                Source::Scene { scene, .. } => Ok((*scene, None, None)),
                Source::File(p) => match import_one(reg, &p, self.opts.importer.as_deref(), self.opts.import_options.as_deref()) {
                    Ok((s, r, plugin)) if !r.has_errors() => Ok((s, Some(r), Some(plugin))),
                    Ok((_, r, plugin)) => Err(("the import report has errors".to_string(), Some(r), Some(plugin))),
                    Err((m, r)) => Err((m, r, None)),
                },
            };
            match read {
                Ok((scene, report, plugin)) => {
                    self.results.push(InputResult {
                        path,
                        name,
                        ok: true,
                        plugin,
                        error: None,
                        import_report: report,
                        steps: None,
                        steps_ok: true,
                        outputs: Vec::new(),
                    });
                    self.next_target = 0;
                    self.scene = Some(scene);
                }
                Err((msg, report, plugin)) => {
                    let outputs = self.unattempted(i, Status::Skipped, "the input was not imported");
                    self.results.push(InputResult {
                        path,
                        name,
                        ok: false,
                        plugin,
                        error: Some(msg),
                        import_report: report,
                        steps: None,
                        steps_ok: true,
                        outputs,
                    });
                }
            }
            return Event::Imported(i);
        }
        if self.next_target >= self.targets.len() {
            // No targets: the input was only read.
            self.scene = None;
            return self.step(reg);
        }
        let (i, t) = (self.results.len() - 1, self.next_target);
        let o = self.export(i, t, reg);
        self.results[i].outputs.push(o);
        self.next_target += 1;
        if self.next_target == self.targets.len() {
            self.scene = None;
        }
        Event::Exported(i, t)
    }

    fn export(&self, i: usize, t: usize, reg: &Registry) -> OutputResult {
        let rt = &self.targets[t];
        let path = match &self.plan[i][t] {
            Ok(p) => p.clone(),
            Err(e) => return self.output(i, t, Status::Failed, Some(e.clone())),
        };
        let profile = match &rt.profile {
            Ok(p) => p.as_ref(),
            Err(e) => return self.output(i, t, Status::Failed, Some(format!("export profile: {e}"))),
        };
        if path.exists() && !self.opts.overwrite {
            return self.output(
                i,
                t,
                Status::Exists,
                Some(format!("{} already exists and was not replaced (allow overwriting to replace it)", path.display())),
            );
        }
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return self.output(i, t, Status::Failed, Some(format!("cannot create {}: {e}", parent.display())));
        }
        let options = rt.target.export_options.as_ref().map(Value::to_string);
        let scene = self.scene.as_ref().expect("an input is being exported");
        let req = ExportRequest { path: &path, exporter: rt.target.exporter.as_deref(), options_json: options.as_deref(), profile, force: self.opts.force };
        let ex = export_one(reg, scene, req);
        let status = if ex.blocked {
            Status::Blocked
        } else if ex.ok {
            Status::Written
        } else {
            Status::Failed
        };
        let error = ex.error.or_else(|| (!ex.ok).then(|| "the export report has errors".to_string()));
        let mut o = self.output(i, t, status, error);
        o.plugin = ex.plugin;
        o.profile_step = ex.profile;
        o.report = ex.report;
        let mut counts = Counts::default();
        o.reports().for_each(|r| counts.add(r));
        o.counts = counts;
        o
    }

    /// Run every remaining step.
    pub fn run_to_end(mut self, reg: &Registry) -> BatchReport {
        while self.step(reg) != Event::Done {}
        self.finish()
    }

    /// The report (remaining work, if any, is reported as cancelled).
    pub fn finish(mut self) -> BatchReport {
        if !self.is_done() {
            self.finish_cancelled();
        }
        let mut s = Summary { inputs: self.results.len(), targets: self.targets.len(), ..Default::default() };
        for r in &self.results {
            s.inputs_failed += usize::from(!r.ok);
            for o in &r.outputs {
                s.outputs += 1;
                match o.status {
                    Status::Written => s.written += 1,
                    Status::Cancelled => s.cancelled += 1,
                    _ => s.failed += 1,
                }
            }
        }
        BatchReport {
            schema: REPORT_SCHEMA,
            output_dir: self.out_dir,
            pattern: self.pattern,
            overwrite: self.opts.overwrite,
            force: self.opts.force,
            cancelled: self.cancelled,
            inputs: self.results,
            summary: s,
        }
    }
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "batch_dynamics_tests.rs"]
mod dynamics_tests;
