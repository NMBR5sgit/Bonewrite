//! `bonewrite` headless command line (spec §9.12).
//!
//! Imports one asset (any registered importer, or a native `.bonewrite`
//! project), optionally exports it to one or more targets, and prints every
//! fidelity report. Format handling goes through the plugin host and never
//! special-cases an interchange format; only the native project format is
//! handled directly.
//!
//! Enabled packages of the plugin store (`<user data>/plugins`, or
//! `--plugins-root`) load after the built-ins and `--plugin-dir` packages,
//! with the approvals recorded at install. `bonewrite plugin ...` manages
//! that store ([`plugin_cmd`]).
//!
//! Exit codes: 0 success, 2 usage, 3 import failed, 4 an export failed,
//! 5 a plugin package failed to load (all requested work still ran),
//! 6 the `--report-file` could not be written, 7 a `--round-trip` changed
//! data without any report entry saying so, 8 a `plugin` store command was
//! refused or failed, 9 `plugin test` found failing conformance checks,
//! 10 `--propose`/`--apply` failed (no mesh, unknown proposal id, the
//! proposal did not apply), or `--animate`, `--retarget` or `--resample`
//! failed (ADR-0055), or `--place-on-grid` was refused (ADR-0067), or `--merge-skeletons` failed (ADR-0072),
//! or `--fit-skeleton` / `--save-template` / `--save-skeleton` / `--transplant` failed (ADR-0073, run-15). The
//! first failure decides.
//!
//! Batch mode (ADR-0069): several `--import` inputs (files, folders or
//! `*`/`?` patterns) and/or `--target` formats export every input to every
//! target under `--out-dir` with a `--name-pattern`, each input in a fresh
//! scene with the same per-input steps, through `bw_builtins::batch` (the
//! export path Studio and the MCP server use too). A folder or pattern, or
//! several inputs, without any target only imports and reports each input
//! (batch inspection). A `.zip` input is a model archive (ADR-0070); one
//! `.zip --import` takes `--zip-entry` to pick its model.

use bw_builtins::batch::{self, BatchOptions, BatchRun, Event, Source, Status, Target, TargetList};
use bw_core::FidelityReport;
use bw_core::export_profile::{self as xp, ExportProfile};
use bw_core::naming::{CLI_BINARY, PRODUCT, PROJECT_EXTENSION, PROJECT_FORMAT_ID};
use bw_ir::IrScene;
use bw_plugin_host::store::PluginStore;
use bw_plugin_host::{HostError, Registry, Trust};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_IMPORT: i32 = 3;
pub const EXIT_EXPORT: i32 = 4;
pub const EXIT_PLUGIN_LOAD: i32 = 5;
pub const EXIT_REPORT_FILE: i32 = 6;
pub const EXIT_SILENT_LOSS: i32 = 7;
pub const EXIT_STORE: i32 = 8;
pub const EXIT_CONFORMANCE: i32 = 9;
pub const EXIT_AUTOMATION: i32 = 10;

pub mod fit_cmd;
pub mod plugin_cmd;
pub mod propose_cmd;
pub mod transplant_cmd;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportTarget {
    pub path: PathBuf,
    pub plugin_id: Option<String>,
    pub options_json: Option<String>,
    /// `--export-profile` for this export (overrides `--profile`).
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Args {
    /// The first `--import`.
    pub import: Option<PathBuf>,
    /// Every `--import`, in order (more than one = batch mode).
    pub imports: Vec<PathBuf>,
    /// `--target` formats (batch mode), with their trailing modifiers.
    pub targets: Vec<Target>,
    /// `--targets`: a target-list preset, `.json` file or `.bonewrite` project.
    pub targets_from: Option<String>,
    /// `--out-dir` for batch outputs.
    pub out_dir: Option<PathBuf>,
    /// `--name-pattern` for batch outputs (default `{name}_{profile}.{ext}`).
    pub name_pattern: Option<String>,
    /// Replace batch outputs that already exist.
    pub overwrite: bool,
    pub importer: Option<String>,
    pub import_options: Option<String>,
    /// `--zip-entry`: the model inside a `.zip` `--import` (ADR-0070).
    pub zip_entry: Option<String>,
    pub exports: Vec<ExportTarget>,
    /// Export here, import back, and diff against the imported scene.
    pub round_trips: Vec<PathBuf>,
    pub force: bool,
    pub plugin_dirs: Vec<PathBuf>,
    /// Plugin store root (default: `<user data>/plugins`).
    pub plugins_root: Option<PathBuf>,
    /// (plugin id, capability) approvals for package plugins.
    pub allow: Vec<(String, String)>,
    pub report: ReportFormat,
    pub report_file: Option<PathBuf>,
    pub list_plugins: bool,
    /// Analysers to run (`bw_autorig::suite::KINDS`); `None` = no automation.
    pub propose: Option<Vec<&'static str>>,
    /// Proposal ids to apply, in order, before exporting.
    pub apply: Vec<String>,
    /// `bonewrite.suggestion/1` file for the `learned` analyser (ADR-0066).
    pub suggest: Option<PathBuf>,
    /// Suggester plugin (ABI v4, ADR-0066 slice 2) whose output replaces
    /// the `--suggest` file; runs in `bonewrite-worker`.
    pub suggester: Option<String>,
    /// JSON options for `--suggester` (validated against its schema).
    pub suggester_options: Option<String>,
    /// Propose the suggestion's own weights (`weights.learned`).
    pub use_suggested_weights: bool,
    /// Motions to bake into clips after automation; `Some(empty)` = the
    /// automatic choice, `None` = no animation.
    pub animate: Option<Vec<bw_rig_engine::motion::TestMotion>>,
    /// Keys per second for `--animate` (default 30).
    pub fps: Option<f64>,
    /// Whole loops per baked clip (default 1).
    pub loops: Option<u32>,
    /// Motion file whose clip is retargeted onto the imported scene.
    pub retarget: Option<PathBuf>,
    /// JSON options for `--retarget` (`bw_core::retarget::request_from_json`).
    pub retarget_options: Option<String>,
    /// Resample every clip at this many keys per second (after `--retarget`).
    pub resample: Option<f64>,
    /// Export profile for every `--export` (`bw_core::export_profile`, ADR-0057).
    pub profile: Option<String>,
    pub list_profiles: bool,
    /// Ground and centre the scene right after import (ADR-0067).
    pub place_on_grid: bool,
    /// Merge skeletons that share bones by name right after import (ADR-0072).
    pub merge_skeletons: bool,
    /// `.bwskel` to load and fit to the imported model (ADR-0073).
    pub fit_skeleton: Option<PathBuf>,
    /// JSON options for `--fit-skeleton` (checked at parse time).
    pub fit_options: Option<String>,
    /// `--transplant <file>`: replace the scene's skeleton with this file's
    /// first skeleton, fitted onto the meshes (run-15).
    pub transplant: Option<PathBuf>,
    /// `--add-ribcage`: build rib and sternum bones from the body's own rib
    /// geometry (`bw_rig_engine::ribcage`).
    pub add_ribcage: bool,
    /// `--add-soft-tissue`: breast, glute and belly jiggle bones with springs
    /// on a skinned humanoid (`bw_skinning::soft_tissue`).
    pub add_soft_tissue: bool,
    /// `--save-template <id|file.toml>`: save the rig as a user template.
    pub save_template: Option<String>,
    /// `--save-skeleton <file.bwskel>`: save a skeleton with its rig data.
    pub save_skeleton: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
}

pub fn usage() -> String {
    format!(
        "{PRODUCT} headless command line

USAGE:
    {CLI_BINARY} [--headless] --import <file> [--export <file> ...] [OPTIONS]
    {CLI_BINARY} [--headless] --import <file|dir|glob> ... --target <format> ... --out-dir <dir> [OPTIONS]
    {CLI_BINARY} --list-plugins [--plugin-dir <dir> ...]
    {CLI_BINARY} --list-profiles
    {CLI_BINARY} plugin <list|inspect|install|uninstall|enable|disable|rollback|approve|revoke|pack|test> ...
                                 Manage the plugin store (see `{CLI_BINARY} plugin --help`)

OPTIONS:
    --import <file>              Asset to read (any registered importer, a .{PROJECT_EXTENSION} project, or a .zip
                                 archive holding a model and its textures)
    --zip-entry <entry>          The model to read from a .zip --import (its path inside the archive;
                                 default: the archive rule's choice, the others are reported)
    --importer <plugin-id>       Use this plugin instead of probing
    --import-options <json>      Importer options (validated against the plugin's schema)
    --export <file>              Write the scene here; repeatable. The format follows the extension
    --exporter <plugin-id>       Plugin for the preceding --export
    --export-options <json>      Options for the preceding --export
    --profile <name|file>        Export profile for every --export: generic, unity, unreal, godot, web,
                                 a saved preset name or a .json preset file. Transforms a copy of the
                                 scene (deform bones, influences, root, names) and reports each change
    --export-profile <name|file> Export profile for the preceding --export (overrides --profile)
    --list-profiles              List the built-in profiles and saved presets and exit

BATCH EXPORT (every input to every target; each input in a fresh scene):
    --import <file|dir|glob>     Repeatable. A folder gives the files in it an importer reads (and .zip
                                 archives); a file name with * or ? matches files in its folder. Inputs
                                 are sorted by path. Without --target/--targets every input is only
                                 imported and reported (batch inspection; nothing is written)
    --target <format>            Export every input as this extension (glb, fbx, usda, ...); repeatable.
                                 --exporter, --export-options and --export-profile after it apply to it
    --targets <name|file>        Start from a saved target list: a preset in <user data>/export-targets,
                                 a .json file, or the list stored in a .bonewrite project
    --out-dir <dir>              Folder for the outputs (created if missing)
    --name-pattern <pattern>     Output file name under --out-dir; {{name}} (input file stem), {{profile}}
                                 (profile name, or none) and {{ext}}; default {{name}}_{{profile}}.{{ext}}
    --overwrite                  Replace outputs that already exist (otherwise they are refused and reported)
    Per-input steps (--place-on-grid, --propose, --apply, --animate, ...) run on each input the same way.
    The JSON report has a batch section with every input x target, its status, report counts and path

    --round-trip <file>          Export to <file>, import it back and list what changed; repeatable
    --place-on-grid              Right after import, move the whole scene so its rest pose stands on the
                                 grid (lowest point at y = 0), centred in x and z. The offset is reported
    --merge-skeletons            Right after import, make skeletons that are the same rig one skeleton: bones
                                 are the same bone when their name paths, rest/bind transforms and properties
                                 match. Each mesh keeps its own inverse bind matrices; conflicting animation
                                 or properties skip that merge and are reported (glTF skins sharing joint
                                 nodes are already merged by the importer: --import-options with the glTF option merge_skeletons=false keeps them)
    --fit-skeleton <file.bwskel> After --merge-skeletons/--place-on-grid, load this skeleton and fit it to the
                                 imported model: grounded, centred and scaled from the mesh box stored in the
                                 file (older files: the bone box), then landmarks placed exactly with the other
                                 joints following, joints kept inside the mesh, one undo step. Works per input
                                 in a batch
    --fit-options <json>         Options for --fit-skeleton: {{\"meshes\": [name|id, ...] (default: every visible
                                 unskinned mesh), \"scale\": \"uniform\"|\"per_axis\", \"landmarks\":
                                 {{\"joint\": [x, y, z]}} (world positions; \"bone\" = head, \"bone#tail\" = tail),
                                 \"forward\": [x, y, z] (the model's facing; default: detected from the
                                 landmarks, else the mirror plane and feet; not turned when unclear),
                                 \"snap_to_volume\", \"mirror\" (default true), \"bind\" (auto weights, default false)}}
    --transplant <file>          After --merge-skeletons/--place-on-grid/--fit-skeleton, replace the scene's
                                 skeleton with this file's first skeleton (any registered importer: a
                                 human-muscle-rig GLB, a .bonewrite project, ...). Fitted onto the mesh box
                                 (+Z-facing sources flip to -Z, scaled to mesh height, grounded), every mesh
                                 rebound with auto weights, the source's clips retargeted 1:1 and its glTF
                                 attribution carried over. Works per input in a batch
    --add-ribcage                After --merge-skeletons/--place-on-grid, before --transplant: add a sternum
                                 and rib_01_l.. bones read from the skinned body's own rib pieces (each rib
                                 under the spine bone it was weighted to), weight those pieces to them and
                                 hang the collarbone roots on the sternum (clip keys converted)
    --add-soft-tissue            After --transplant, on the first skinned skeleton: add breast_l/_r, glute_l/_r
                                 and belly jiggle bones inside each soft mass (found on the mesh, sized to the
                                 body), each with a spring and a smooth share of the trunk weight there (limbs
                                 keep theirs). Exports bake the springs into every clip
    --save-template <id|file>    After every other step, save the rig as a template (format
                                 bonewrite.template/1): a .toml path, or an id written to
                                 <user data>/templates/<id>.toml, which Studio lists in Workflows > Templates.
                                 The fitted skeleton when --fit-skeleton ran (its landmarks become the
                                 template's), else the first skeleton. What a template cannot carry is listed
    --save-skeleton <file.bwskel> After every other step, save a skeleton with its rig data and facing
                                 (.bwskel 1.3, the file --fit-skeleton and Studio's Load skeleton read): the
                                 fitted skeleton when --fit-skeleton ran, else the first skeleton
    --propose <list>             Run automation analysers (all, or a comma list of
                                 symmetry,skeleton,humanoid,rigid,weights) and print the proposals
    --apply <proposal-id>        Apply this proposal before exporting; repeatable, in order.
                                 Analysers run again after each one (implies --propose all)
    --suggest <file.json>        Add a skeleton suggestion from an external rigger (bonewrite.suggestion/1,
                                 see SUGGESTION_JSON.md) as proposal skeleton.learned, measured by
                                 Bonewrite (implies --propose all). Read locally; nothing is fetched
    --suggester <plugin-id>      Get the suggestion from this installed suggester plugin instead of a file
                                 (plugin api_version 4). It runs only in bonewrite-worker, on the mesh the
                                 analysers use; its JSON goes through the same checks as --suggest
    --suggester-options <json>   Options for --suggester (validated against the plugin's schema)
    --use-suggested-weights      With --suggest or --suggester: after --apply skeleton.learned, propose the suggestion's
                                 own weights as weights.learned (checked; rejected ones fall back to
                                 weights.auto with LEARNED_WEIGHTS_REJECTED)
    --animate <list>             Bake procedural motions into animation clips after --apply:
                                 auto, or a comma list of idle,walk,run,jaw_test,wing_flap,
                                 tail_sway,wheel_spin,hinge_sweep,twist,bend (needs a skeleton)
    --fps <n>                    Keys per second for --animate (1..240, default 30)
    --loops <n>                  Whole loops per clip for --animate (1..100, default 1)
    --retarget <file>            Retarget a clip of this motion file (BVH, glTF, FBX, ... or a project)
                                 onto the imported scene's skeleton, after --animate
    --retarget-options <json>    Options for --retarget: {{\"clip\", \"map\": {{target: source|null}},
                                 \"fps\", \"in_place\", \"root_scale\", \"copy_translations\", \"align_rest\",
                                 \"source_rest\": \"rest\"|\"first_frame\", \"source_skeleton\",
                                 \"target_skeleton\", \"name\", \"foot_lock\": true|{{\"effectors\",
                                 \"height\", \"speed\", \"release\", \"min_contact\", \"blend_frames\",
                                 \"ground\"}}}} (foot_lock: pin feet in contact, off by default)
    --resample <fps>             Resample every clip at <fps> keys per second (1..240), after --retarget
    --force                      Export even when the pre-flight report has errors
    --plugin-dir <dir>           Load plugin packages from <dir>; repeatable
    --plugins-root <dir>         Plugin store whose enabled packages load (default: <user data>/plugins)
    --allow <plugin-id>:<cap>    Approve a declared capability for a package plugin; repeatable
    --report text|json           Report format on stdout (default text)
    --report-file <file>         Also write the JSON report to <file>
    --list-plugins               List registered plugins and exit
    --headless                   Accepted for pipeline compatibility; this binary never opens a window
    -h, --help                   Show this help
    -V, --version                Show the version

EXIT CODES:
    0 success, 2 usage error, 3 import failed, 4 an export failed,
    5 a plugin package failed to load, 6 the report file could not be written,
    7 a round trip changed data that no report entry mentions,
    8 a `plugin` store command was refused or failed,
    9 `plugin test` found failing conformance checks,
    10 --place-on-grid/--merge-skeletons/--fit-skeleton/--transplant/--propose/--apply/--animate/--retarget/--resample/
       --save-template/--save-skeleton failed
"
    )
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    // Which list the trailing --exporter/--export-options/--export-profile modify.
    let mut last_is_target = false;
    fn value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
        match it.next() {
            Some(v) if !v.starts_with("--") => Ok(v),
            _ => Err(format!("{flag} needs a value")),
        }
    }
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--headless" => {}
            "-h" | "--help" => a.help = true,
            "-V" | "--version" => a.version = true,
            "--force" => a.force = true,
            "--list-plugins" => a.list_plugins = true,
            "--list-profiles" => a.list_profiles = true,
            "--place-on-grid" => a.place_on_grid = true,
            "--merge-skeletons" => a.merge_skeletons = true,
            "--add-ribcage" => a.add_ribcage = true,
            "--add-soft-tissue" => a.add_soft_tissue = true,
            "--fit-skeleton" => {
                if a.fit_skeleton.is_some() {
                    return Err("--fit-skeleton given more than once (one skeleton per run)".into());
                }
                a.fit_skeleton = Some(value(&mut it, &arg)?.into());
            }
            "--fit-options" => {
                if a.fit_options.is_some() {
                    return Err("--fit-options given more than once".into());
                }
                let v = value(&mut it, &arg)?;
                fit_cmd::parse_fit_options(&v)?;
                a.fit_options = Some(v);
            }
            "--transplant" => {
                if a.transplant.is_some() {
                    return Err("--transplant given more than once (one source per run)".into());
                }
                a.transplant = Some(value(&mut it, &arg)?.into());
            }
            "--save-template" => {
                if a.save_template.is_some() {
                    return Err("--save-template given more than once".into());
                }
                let v = value(&mut it, &arg)?;
                if !v.to_ascii_lowercase().ends_with(".toml") && v.contains(['/', '\\']) {
                    return Err(format!("--save-template: '{v}' is neither a template id nor a .toml file"));
                }
                a.save_template = Some(v);
            }
            "--save-skeleton" => {
                if a.save_skeleton.is_some() {
                    return Err("--save-skeleton given more than once".into());
                }
                let v = value(&mut it, &arg)?;
                if !v.to_ascii_lowercase().ends_with(".bwskel") {
                    return Err(format!("--save-skeleton: '{v}' must be a .bwskel file"));
                }
                a.save_skeleton = Some(v.into());
            }
            "--profile" => {
                if a.profile.is_some() {
                    return Err("--profile given more than once (use --export-profile after an --export for a second profile)".into());
                }
                a.profile = Some(value(&mut it, &arg)?);
            }
            "--import" => {
                let p: PathBuf = value(&mut it, &arg)?.into();
                a.import.get_or_insert_with(|| p.clone());
                a.imports.push(p);
            }
            "--importer" => a.importer = Some(value(&mut it, &arg)?),
            "--import-options" => a.import_options = Some(value(&mut it, &arg)?),
            "--zip-entry" => {
                if a.zip_entry.is_some() {
                    return Err("--zip-entry given more than once (one model per run)".into());
                }
                a.zip_entry = Some(value(&mut it, &arg)?);
            }
            "--export" => {
                a.exports.push(ExportTarget { path: value(&mut it, &arg)?.into(), ..Default::default() });
                last_is_target = false;
            }
            "--target" => {
                let v = value(&mut it, &arg)?;
                let t = Target::new(&v, None);
                if !batch::valid_format(&t.format) {
                    return Err(format!("--target: '{v}' is not a file extension (glb, fbx, usda, ...)"));
                }
                a.targets.push(t);
                last_is_target = true;
            }
            "--targets" => {
                if a.targets_from.is_some() {
                    return Err("--targets given more than once (add more with --target)".into());
                }
                a.targets_from = Some(value(&mut it, &arg)?);
            }
            "--out-dir" => a.out_dir = Some(value(&mut it, &arg)?.into()),
            "--name-pattern" => {
                let v = value(&mut it, &arg)?;
                batch::check_pattern(&v).map_err(|e| format!("--name-pattern: {e}"))?;
                a.name_pattern = Some(v);
            }
            "--overwrite" => a.overwrite = true,
            "--exporter" | "--export-options" | "--export-profile" if last_is_target => {
                let v = value(&mut it, &arg)?;
                let t = a.targets.last_mut().expect("a --target was given");
                let twice = match arg.as_str() {
                    "--exporter" => t.exporter.replace(v).is_some(),
                    "--export-options" => {
                        let parsed: Value = serde_json::from_str(&v).map_err(|e| format!("--export-options for --target {}: not JSON: {e}", t.format))?;
                        if !parsed.is_object() {
                            return Err(format!("--export-options for --target {} must be a JSON object", t.format));
                        }
                        t.export_options.replace(parsed).is_some()
                    }
                    _ => t.profile.replace(v).is_some(),
                };
                if twice {
                    return Err(format!("{arg} given twice for --target {}", t.format));
                }
            }
            "--exporter" | "--export-options" | "--export-profile" => {
                let v = value(&mut it, &arg)?;
                let Some(t) = a.exports.last_mut() else {
                    return Err(format!("{arg} must follow an --export or a --target"));
                };
                let slot = match arg.as_str() {
                    "--exporter" => &mut t.plugin_id,
                    "--export-options" => &mut t.options_json,
                    _ => &mut t.profile,
                };
                if slot.replace(v).is_some() {
                    return Err(format!("{arg} given twice for --export {}", t.path.display()));
                }
            }
            "--round-trip" => a.round_trips.push(value(&mut it, &arg)?.into()),
            "--plugin-dir" => a.plugin_dirs.push(value(&mut it, &arg)?.into()),
            "--plugins-root" => a.plugins_root = Some(value(&mut it, &arg)?.into()),
            "--allow" => {
                let v = value(&mut it, &arg)?;
                match v.split_once(':') {
                    Some((id, cap)) if !id.is_empty() && !cap.is_empty() => a.allow.push((id.into(), cap.into())),
                    _ => {
                        return Err(format!("--allow expects <plugin-id>:<capability>, got '{v}'"));
                    }
                }
            }
            "--report" => {
                a.report = match value(&mut it, &arg)?.as_str() {
                    "text" => ReportFormat::Text,
                    "json" => ReportFormat::Json,
                    other => return Err(format!("--report must be text or json, got '{other}'")),
                }
            }
            "--report-file" => a.report_file = Some(value(&mut it, &arg)?.into()),
            "--propose" => a.propose = Some(bw_autorig::suite::parse_kinds(&value(&mut it, &arg)?).map_err(|e| format!("--propose: {e}"))?),
            "--apply" => a.apply.push(value(&mut it, &arg)?),
            "--suggest" => {
                if a.suggest.is_some() {
                    return Err("--suggest given more than once (one suggestion per run)".into());
                }
                a.suggest = Some(value(&mut it, &arg)?.into());
            }
            "--suggester" => {
                if a.suggester.is_some() {
                    return Err("--suggester given more than once (one suggestion per run)".into());
                }
                a.suggester = Some(value(&mut it, &arg)?);
            }
            "--suggester-options" => {
                if a.suggester_options.is_some() {
                    return Err("--suggester-options given more than once".into());
                }
                a.suggester_options = Some(value(&mut it, &arg)?);
            }
            "--use-suggested-weights" => a.use_suggested_weights = true,
            "--animate" => a.animate = Some(parse_motions(&value(&mut it, &arg)?)?),
            "--fps" => {
                let v = value(&mut it, &arg)?;
                match v.parse::<f64>() {
                    Ok(f) if f.is_finite() && (1.0..=240.0).contains(&f) => a.fps = Some(f),
                    _ => return Err(format!("--fps: '{v}' is not a number in 1..240")),
                }
            }
            "--loops" => {
                let v = value(&mut it, &arg)?;
                match v.parse::<u32>() {
                    Ok(n) if (1..=100).contains(&n) => a.loops = Some(n),
                    _ => return Err(format!("--loops: '{v}' is not a whole number in 1..100")),
                }
            }
            "--retarget" => {
                if a.retarget.is_some() {
                    return Err("--retarget given more than once (one motion per run)".into());
                }
                a.retarget = Some(value(&mut it, &arg)?.into());
            }
            "--retarget-options" => {
                let v = value(&mut it, &arg)?;
                let parsed: Value = serde_json::from_str(&v).map_err(|e| format!("--retarget-options: not JSON: {e}"))?;
                bw_core::retarget::request_from_json(&parsed).map_err(|e| format!("--retarget-options: {}", e.message))?;
                a.retarget_options = Some(v);
            }
            "--resample" => {
                let v = value(&mut it, &arg)?;
                match v.parse::<f64>() {
                    Ok(f) if f.is_finite() && (1.0..=240.0).contains(&f) => a.resample = Some(f),
                    _ => return Err(format!("--resample: '{v}' is not a number in 1..240")),
                }
            }
            other => return Err(format!("unknown argument '{other}' (see --help)")),
        }
    }
    if !(a.help || a.version || a.list_plugins || a.list_profiles) && a.import.is_none() {
        return Err("--import <file> is required".into());
    }
    if a.import.is_none() && !a.exports.is_empty() {
        return Err("--export needs an --import".into());
    }
    if a.suggest.is_some() && a.suggester.is_some() {
        return Err("--suggest and --suggester both give the suggestion; use one".into());
    }
    if a.suggester_options.is_some() && a.suggester.is_none() {
        return Err("--suggester-options needs --suggester".into());
    }
    if a.use_suggested_weights && a.suggest.is_none() && a.suggester.is_none() {
        return Err("--use-suggested-weights needs --suggest or --suggester".into());
    }
    if a.propose.is_none() && (!a.apply.is_empty() || a.suggest.is_some() || a.suggester.is_some()) {
        a.propose = Some(bw_autorig::suite::KINDS.to_vec());
    }
    if a.import.is_none() && a.propose.is_some() {
        return Err("--propose and --apply need an --import".into());
    }
    if a.import.is_none() && !a.round_trips.is_empty() {
        return Err("--round-trip needs an --import".into());
    }
    if a.import.is_none() && a.place_on_grid {
        return Err("--place-on-grid needs an --import".into());
    }
    if a.import.is_none() && a.merge_skeletons {
        return Err("--merge-skeletons needs an --import".into());
    }
    if a.import.is_none() && (a.fit_skeleton.is_some() || a.save_template.is_some() || a.save_skeleton.is_some()) {
        return Err("--fit-skeleton, --save-template and --save-skeleton need an --import".into());
    }
    if a.import.is_none() && a.transplant.is_some() {
        return Err("--transplant needs an --import".into());
    }
    if a.import.is_none() && a.add_ribcage {
        return Err("--add-ribcage needs an --import".into());
    }
    if a.import.is_none() && a.add_soft_tissue {
        return Err("--add-soft-tissue needs an --import".into());
    }
    if a.fit_skeleton.is_none() && a.fit_options.is_some() {
        return Err("--fit-options needs --fit-skeleton".into());
    }
    if a.import.is_none() && a.animate.is_some() {
        return Err("--animate needs an --import".into());
    }
    if a.animate.is_none() && (a.fps.is_some() || a.loops.is_some()) {
        return Err("--fps and --loops need --animate".into());
    }
    if a.import.is_none() && (a.retarget.is_some() || a.resample.is_some()) {
        return Err("--retarget and --resample need an --import".into());
    }
    if a.retarget.is_none() && a.retarget_options.is_some() {
        return Err("--retarget-options needs --retarget".into());
    }
    let batch = a.is_batch();
    if a.profile.is_some() && a.exports.is_empty() && !batch {
        return Err("--profile needs an --export (or --target)".into());
    }
    if batch {
        if a.imports.is_empty() {
            return Err("--target and --targets need an --import (a file, folder or pattern)".into());
        }
        // Without targets the batch only imports and reports (inspection).
        if a.targets.is_empty() && a.targets_from.is_none() && (a.out_dir.is_some() || a.name_pattern.is_some() || a.overwrite) {
            return Err("--out-dir, --name-pattern and --overwrite need --target or --targets (batch export)".into());
        }
        if a.targets.is_empty() && a.targets_from.is_none() && a.profile.is_some() {
            return Err("--profile needs an --export (or --target)".into());
        }
        if !a.exports.is_empty() {
            return Err("--export writes one file; in a batch export use --target <format> with --out-dir and --name-pattern".into());
        }
        if !a.round_trips.is_empty() {
            return Err("--round-trip is not available in a batch export".into());
        }
        if a.save_template.is_some() {
            return Err("--save-template writes one template; it is not available in a batch".into());
        }
        if a.save_skeleton.is_some() {
            return Err("--save-skeleton writes one file; it is not available in a batch".into());
        }
        if a.zip_entry.is_some() {
            return Err("--zip-entry picks the model of one .zip --import; a batch reads each archive's rule choice".into());
        }
    } else {
        if a.out_dir.is_some() || a.name_pattern.is_some() || a.overwrite {
            return Err("--out-dir, --name-pattern and --overwrite need --target or --targets (batch export)".into());
        }
        if a.zip_entry.is_some() && !a.import.as_deref().is_some_and(bw_builtins::archive::is_archive) {
            return Err("--zip-entry needs a .zip or .rar --import".into());
        }
    }
    Ok(a)
}

impl Args {
    /// Batch mode: a `--target`, a `--targets` list, several `--import`, or
    /// one `--import` that is a folder or a `*`/`?` pattern. Without targets
    /// a batch only imports and reports every input (inspection).
    pub fn is_batch(&self) -> bool {
        let multi = |p: &PathBuf| p.is_dir() || p.file_name().is_some_and(|n| n.to_string_lossy().contains(['*', '?']));
        !self.targets.is_empty() || self.targets_from.is_some() || self.imports.len() > 1 || self.imports.iter().any(multi)
    }

    /// A batch that only imports and reports (no target).
    pub fn is_inspection(&self) -> bool {
        self.is_batch() && self.targets.is_empty() && self.targets_from.is_none()
    }
}

/// `auto` (empty list) or a comma list of motion ids, no duplicates.
fn parse_motions(s: &str) -> Result<Vec<bw_rig_engine::motion::TestMotion>, String> {
    use bw_rig_engine::motion::TestMotion;
    if s.trim().eq_ignore_ascii_case("auto") {
        return Ok(Vec::new());
    }
    let mut list = Vec::new();
    for part in s.split(',') {
        let m = TestMotion::from_id(part).filter(|m| *m != TestMotion::RestCheck).ok_or_else(|| {
            let known: Vec<&str> = TestMotion::ALL.into_iter().filter(|m| *m != TestMotion::RestCheck).map(TestMotion::id).collect();
            format!("--animate: unknown motion '{}' (auto, or {})", part.trim(), known.join(","))
        })?;
        if list.contains(&m) {
            return Err(format!("--animate: '{}' is listed twice", m.id()));
        }
        list.push(m);
    }
    Ok(list)
}

/// Bake `motions` into clips on `scene`; returns the JSON record and success.
fn run_animate(
    scene: &mut IrScene,
    motions: &[bw_rig_engine::motion::TestMotion],
    a: &Args,
    out: &mut dyn Write,
    err: &mut dyn Write,
    text: bool,
) -> (Value, bool) {
    let bake = bw_rig_engine::BakeSettings { fps: a.fps.unwrap_or(30.0), loops: a.loops.unwrap_or(1), name: String::new() };
    match bw_rig_engine::animate_scene(scene, motions, &bw_rig_engine::motion::MotionSettings::default(), &bake) {
        Ok(baked) => {
            let clips: Vec<Value> = baked
                .iter()
                .map(|b| {
                    if text {
                        let _ = writeln!(out, "animated: clip '{}' {} channel(s), {} key(s), {:.3} s", b.clip.name, b.clip.channels.len(), b.keys, b.duration);
                        for n in &b.notes {
                            let _ = writeln!(out, "    {n}");
                        }
                    }
                    json!({ "name": b.clip.name, "channels": b.clip.channels.len(), "keys": b.keys, "duration_seconds": b.duration, "notes": b.notes })
                })
                .collect();
            (json!({ "ok": true, "clips": clips }), true)
        }
        Err(e) => {
            let _ = writeln!(err, "error: --animate: {e}");
            (json!({ "ok": false, "error": e }), false)
        }
    }
}

/// Ground and centre `scene` (ADR-0067); returns the JSON record (offset,
/// rest bounds before and after, notes) and success.
fn run_place_on_grid(scene: &mut IrScene, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    use bw_core::placement::{self as pl, PlaceOptions};
    let bounds = |s: &IrScene| pl::drawn_bounds(s).placement().map(|(lo, hi)| json!({ "min": lo, "max": hi }));
    let before = bounds(scene);
    let placed = pl::place_on_grid(scene, PlaceOptions::GROUND_AND_CENTER).and_then(|p| p.output.cmd.clone().apply(scene).map(|_| p));
    match placed {
        Ok(p) => {
            let after = bounds(scene);
            let d = p.offset;
            if text {
                let _ = writeln!(out, "placed on grid: moved by ({:.6}, {:.6}, {:.6}) m{}", d[0], d[1], d[2], if p.is_noop() { " (already on the grid)" } else { "" });
                for n in p.output.notes.iter().skip(1) {
                    let _ = writeln!(out, "    {n}");
                }
            }
            (json!({ "ok": true, "applied": !p.is_noop(), "options": "ground_and_center", "offset": d, "bounds_before": before, "bounds_after": after, "notes": p.output.notes }), true)
        }
        Err(e) => {
            let _ = writeln!(err, "error: --place-on-grid: {e}");
            (json!({ "ok": false, "applied": false, "error": e.to_string(), "code": e.code, "bounds_before": before }), false)
        }
    }
}

/// Merge skeletons that are the same rig (ADR-0072); returns the JSON record
/// (counts, merged groups, skipped merges with reasons) and success.
fn run_merge_skeletons(scene: &mut IrScene, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    use bw_core::skeleton_merge::{MergeOptions, merge_skeletons};
    match merge_skeletons(scene, &MergeOptions::default()).and_then(|m| m.cmd.clone().apply(scene).map(|_| m)) {
        Ok(m) => {
            if text {
                for l in m.report.lines() {
                    let _ = writeln!(out, "{l}");
                }
            }
            let mut v = m.report.to_json();
            v["ok"] = json!(true);
            v["applied"] = json!(!m.is_noop());
            (v, true)
        }
        Err(e) => {
            let _ = writeln!(err, "error: --merge-skeletons: {e}");
            (json!({ "ok": false, "applied": false, "error": e.to_string(), "code": e.code }), false)
        }
    }
}

/// Read a motion file: a native project, or any registered importer.
fn import_motion(reg: &Registry, path: &Path) -> Result<(IrScene, FidelityReport, String), (String, Option<FidelityReport>)> {
    batch::import_one(reg, path, None, None)
}

/// Retarget a clip of the motion file `motion` onto `scene` (ADR-0055);
/// returns the JSON record and success.
fn run_retarget(reg: &Registry, scene: &mut IrScene, motion: &Path, a: &Args, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    use bw_core::retarget as rt;
    let (source, import_report, plugin) = match import_motion(reg, motion) {
        Ok(v) => v,
        Err((msg, report)) => {
            let _ = writeln!(err, "error: --retarget: cannot read {}: {msg}", motion.display());
            if text && let Some(r) = &report {
                let _ = write!(out, "{}", r.to_text());
            }
            return (json!({ "motion": motion, "ok": false, "error": msg, "import_report": report }), false);
        }
    };
    if text {
        let _ = write!(out, "{}", import_report.to_text());
    }
    let req = match a.retarget_options.as_deref().map(serde_json::from_str::<Value>).transpose() {
        Ok(v) => rt::request_from_json(&v.unwrap_or(Value::Null)),
        Err(e) => Err(bw_rig_engine::RetargetError { code: "RETARGET_OPTION_INVALID", message: format!("not JSON: {e}") }),
    };
    let planned = req.and_then(|req| rt::plan_request(&source, scene, &req));
    let plan = match planned {
        Ok(p) => p,
        Err(e) => {
            let report = rt::error_report(rt::OPERATION, &e);
            let _ = writeln!(err, "error: --retarget: {e}");
            if text {
                let _ = write!(out, "{}", report.to_text());
            }
            return (json!({ "motion": motion, "plugin": plugin, "ok": false, "error": e.to_string(), "import_report": import_report, "report": report }), false);
        }
    };
    if let Err(e) = plan.cmd.clone().apply(scene) {
        let _ = writeln!(err, "error: --retarget: the clip could not be stored: {}", e.message);
        return (json!({ "motion": motion, "plugin": plugin, "ok": false, "error": e.message, "import_report": import_report }), false);
    }
    if text {
        let _ = write!(out, "{}", plan.report.to_text());
        let _ = writeln!(out, "retargeted: clip '{}' {} of {} bone(s) mapped, {} key(s)", plan.clip_name, plan.result.map.mapped(), plan.result.map.entries.len(), plan.result.keys);
    }
    (json!({ "motion": motion, "plugin": plugin, "ok": true, "import_report": import_report, "report": plan.report, "result": rt::result_json(&plan) }), true)
}

/// Resample every clip of `scene` at `fps`; returns the JSON record and
/// success (an empty scene is a failure: nothing to resample).
fn run_resample(scene: &mut IrScene, fps: f64, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    use bw_core::retarget as rt;
    if scene.animations.is_empty() {
        let _ = writeln!(err, "error: --resample: the scene has no animation clip");
        return (json!({ "ok": false, "error": "the scene has no animation clip" }), false);
    }
    let names: Vec<String> = scene.animations.iter().map(|c| c.name.clone()).collect();
    let mut clips = Vec::new();
    let mut ok = true;
    for n in names {
        let r = rt::plan_resample(scene, Some(&n), fps).and_then(|p| match p.cmd.clone().apply(scene) {
            Ok(_) => Ok(p),
            Err(e) => Err(bw_rig_engine::RetargetError { code: "RETARGET_CLIP_MISSING", message: e.message }),
        });
        match r {
            Ok(p) => {
                if text {
                    let _ = write!(out, "{}", p.report.to_text());
                }
                clips.push(json!({ "name": p.clip_name, "ok": true, "keys": p.keys, "report": p.report }));
            }
            Err(e) => {
                let _ = writeln!(err, "error: --resample: clip '{n}': {e}");
                ok = false;
                clips.push(json!({ "name": n, "ok": false, "error": e.to_string(), "report": rt::error_report(rt::RESAMPLE_OPERATION, &e) }));
            }
        }
    }
    (json!({ "ok": ok, "fps": fps, "clips": clips }), ok)
}

fn is_project(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

/// Report attached to a host error, if the error carries one.
pub(crate) fn error_report(e: &HostError) -> Option<&FidelityReport> {
    batch::error_report(e)
}

struct Run {
    doc: Value,
    code: i32,
}

impl Run {
    fn fail(&mut self, code: i32) {
        if self.code == EXIT_OK {
            self.code = code;
        }
    }
}

fn import(reg: &Registry, a: &Args, path: &Path, run: &mut Run, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> Option<IrScene> {
    let got = match &a.zip_entry {
        Some(entry) => {
            let o = bw_builtins::archive::ZipOptions { entry: Some(entry.clone()), ..Default::default() };
            bw_builtins::archive::import_zip(reg, path, &o, a.importer.as_deref(), a.import_options.as_deref())
        }
        None => batch::import_one(reg, path, a.importer.as_deref(), a.import_options.as_deref()),
    };
    match got {
        Ok((scene, report, plugin)) => {
            if text {
                let _ = write!(out, "{}", report.to_text());
            }
            let failed = report.has_errors();
            run.doc["import"] = json!({ "path": path, "plugin": plugin, "ok": !failed, "report": report });
            if failed {
                let _ = writeln!(err, "error: import of {} reported errors", path.display());
                run.fail(EXIT_IMPORT);
                return None;
            }
            Some(scene)
        }
        Err((msg, report)) => {
            let _ = writeln!(err, "error: import of {} failed: {msg}", path.display());
            if text && let Some(r) = &report {
                let _ = write!(out, "{}", r.to_text());
            }
            run.doc["import"] = json!({ "path": path, "ok": false, "error": msg, "report": report });
            run.fail(EXIT_IMPORT);
            None
        }
    }
}

/// Directory of saved export presets (`<user data>/export-profiles`).
pub fn profiles_dir() -> Option<PathBuf> {
    bw_platform::user_data_dir().map(|d| d.join(xp::PROFILE_DIR))
}

/// Resolve the profile of every export (`--export-profile`, else
/// `--profile`); the first unknown or invalid one is a usage error.
fn resolve_profiles(a: &Args) -> Result<Vec<Option<ExportProfile>>, String> {
    let dir = profiles_dir();
    a.exports
        .iter()
        .map(|t| {
            let spec = t.profile.as_deref().or(a.profile.as_deref());
            spec.map(|s| xp::resolve(s, dir.as_deref()).map_err(|e| format!("export profile for {}: {e}", t.path.display()))).transpose()
        })
        .collect()
}

/// `--list-profiles`: built-ins, then the saved presets and the preset
/// files that failed to load.
fn list_profiles(run: &mut Run, out: &mut dyn Write, err: &mut dyn Write, text: bool) {
    let dir = profiles_dir();
    let (user, failed) = dir.as_deref().map(xp::list_user).unwrap_or_default();
    let mut list = Vec::new();
    for (p, source) in xp::builtins().iter().map(|p| (p, "built-in")).chain(user.iter().map(|p| (p, "preset"))) {
        if text {
            let _ = writeln!(out, "{}  [{source}]  {}", p.name, p.description);
            for r in p.rules() {
                let _ = writeln!(out, "    {r}");
            }
        }
        list.push(p.to_json(source));
    }
    for (f, e) in &failed {
        let _ = writeln!(err, "warning: export preset {} not loaded: {e}", f.display());
    }
    if text && let Some(d) = &dir {
        let _ = writeln!(out, "presets: {}", d.display());
    }
    run.doc["profiles"] = Value::Array(list);
    run.doc["profile_dir"] = json!(dir);
    run.doc["profile_load_failures"] = failed.iter().map(|(p, e)| json!({ "path": p, "code": e.code, "error": e.message })).collect();
}

/// One `--export`, through its export profile when it has one.
fn export(reg: &Registry, a: &Args, scene: &IrScene, job: (&ExportTarget, Option<&ExportProfile>), out: &mut dyn Write, err: &mut dyn Write, text: bool) -> (Value, bool) {
    let (t, profile) = job;
    let req = batch::ExportRequest { path: &t.path, exporter: t.plugin_id.as_deref(), options_json: t.options_json.as_deref(), profile, force: a.force };
    let ex = batch::export_one(reg, scene, req);
    if text && let Some(p) = &ex.profile {
        let _ = write!(out, "{}", p.report.to_text());
    }
    let record = ex.profile.as_ref().map(|p| serde_json::to_value(p).unwrap_or(Value::Null));
    if ex.blocked {
        let name = ex.profile.as_ref().map_or("", |p| p.name.as_str());
        let _ = writeln!(err, "error: export profile '{name}' reported errors for {}; nothing was written (use --force to write anyway)", t.path.display());
        return (json!({ "path": t.path, "ok": false, "error": "the export profile reported errors", "profile": record }), false);
    }
    let mut v = match &ex.error {
        None => {
            let report = ex.report.as_ref();
            if text && let Some(r) = report {
                let _ = write!(out, "{}", r.to_text());
            }
            if !ex.ok {
                let _ = writeln!(err, "error: export to {} reported errors", t.path.display());
            }
            json!({ "path": t.path, "plugin": ex.plugin, "ok": ex.ok, "report": report })
        }
        Some(msg) => {
            let _ = writeln!(err, "error: export to {} failed: {msg}", t.path.display());
            if text && let Some(r) = &ex.report {
                let _ = write!(out, "{}", r.to_text());
            }
            json!({ "path": t.path, "ok": false, "error": msg, "report": ex.report })
        }
    };
    if let Some(r) = record {
        v["profile"] = r;
    }
    (v, ex.ok)
}

/// The per-input steps after import, in order: `--place-on-grid`, then
/// automation, `--animate`, `--retarget`, `--resample`. Records go into
/// `doc`; returns false when a step failed (the rest still run).
fn run_steps(reg: &Registry, a: &Args, scene: &mut IrScene, doc: &mut Value, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> bool {
    let mut all_ok = true;
    if a.merge_skeletons {
        let (v, ok) = run_merge_skeletons(scene, out, err, text);
        doc["merge_skeletons"] = v;
        all_ok &= ok;
    }
    if a.place_on_grid {
        let (v, ok) = run_place_on_grid(scene, out, err, text);
        doc["place_on_grid"] = v;
        all_ok &= ok;
    }
    if a.add_ribcage {
        let (v, ok) = transplant_cmd::run_add_ribcage(scene, out, err, text);
        doc["add_ribcage"] = v;
        all_ok &= ok;
    }
    let mut fitted = None;
    if let Some(file) = &a.fit_skeleton {
        let (v, ok, f) = fit_cmd::run_fit_skeleton(scene, file, a.fit_options.as_deref(), out, err, text);
        doc["fit_skeleton"] = v;
        all_ok &= ok;
        fitted = f;
    }
    if let Some(path) = &a.transplant {
        let (v, ok) = transplant_cmd::run_transplant(reg, scene, path, out, err, text);
        doc["transplant"] = v;
        all_ok &= ok;
    }
    if a.add_soft_tissue {
        let (v, ok) = transplant_cmd::run_add_soft_tissue(scene, out, err, text);
        doc["add_soft_tissue"] = v;
        all_ok &= ok;
    }
    if let Some(kinds) = &a.propose {
        let input = match &a.suggester {
            Some(id) => {
                let (got, record) = propose_cmd::run_suggester(reg, scene, id, a.suggester_options.as_deref(), a.use_suggested_weights, out, text);
                doc["suggester"] = record;
                got.map(|(s, mesh)| (Some(s), Some(mesh)))
            }
            None => propose_cmd::read_suggestion(a.suggest.as_deref(), a.use_suggested_weights).map(|s| (s, None)),
        };
        match input {
            Ok((suggestion, mesh)) => {
                let (v, ok) = propose_cmd::run_propose(scene, mesh, kinds, suggestion.as_ref(), &a.apply, out, err, text);
                doc["automation"] = v;
                all_ok &= ok;
            }
            Err(msg) => {
                let _ = writeln!(err, "error: {msg}");
                doc["automation"] = json!({ "ok": false, "error": msg, "runs": [], "applied": [] });
                all_ok = false;
            }
        }
    }
    if let Some(motions) = &a.animate {
        let (v, ok) = run_animate(scene, motions, a, out, err, text);
        doc["animation"] = v;
        all_ok &= ok;
    }
    if let Some(motion) = &a.retarget {
        let (v, ok) = run_retarget(reg, scene, motion, a, out, err, text);
        doc["retarget"] = v;
        all_ok &= ok;
    }
    if let Some(fps) = a.resample {
        let (v, ok) = run_resample(scene, fps, out, err, text);
        doc["resample"] = v;
        all_ok &= ok;
    }
    if let Some(spec) = &a.save_template {
        // A failed fit saves nothing rather than some other skeleton.
        if a.fit_skeleton.is_some() && fitted.is_none() {
            let _ = writeln!(err, "error: --save-template: skipped because --fit-skeleton failed");
            doc["save_template"] = json!({ "ok": false, "error": "skipped because --fit-skeleton failed" });
            all_ok = false;
        } else {
            let (v, ok) = fit_cmd::run_save_template(scene, spec, fitted.clone(), out, err, text);
            doc["save_template"] = v;
            all_ok &= ok;
        }
    }
    if let Some(path) = &a.save_skeleton {
        if a.fit_skeleton.is_some() && fitted.is_none() {
            let _ = writeln!(err, "error: --save-skeleton: skipped because --fit-skeleton failed");
            doc["save_skeleton"] = json!({ "ok": false, "error": "skipped because --fit-skeleton failed" });
            all_ok = false;
        } else {
            let (v, ok) = fit_cmd::run_save_skeleton(scene, path, fitted.map(|f| f.0), out, err, text);
            doc["save_skeleton"] = v;
            all_ok &= ok;
        }
    }
    all_ok
}

/// Directory of saved target lists (`<user data>/export-targets`).
pub fn target_presets_dir() -> Option<PathBuf> {
    bw_platform::user_data_dir().map(|d| d.join(batch::PRESET_DIR))
}

/// Everything a batch run needs, resolved before anything is read.
struct BatchPlan {
    inputs: Vec<PathBuf>,
    targets: Vec<batch::ResolvedTarget>,
    out_dir: PathBuf,
    pattern: String,
}

/// Build the target list (`--targets`, then each `--target`; `--profile`
/// fills targets without a profile), resolve every profile and expand the
/// inputs. Any problem is a usage error.
fn plan_batch(reg: &Registry, a: &Args, err: &mut dyn Write) -> Result<BatchPlan, String> {
    let mut list = match &a.targets_from {
        Some(spec) => {
            let (l, notes) = batch::resolve_list(spec, target_presets_dir().as_deref()).map_err(|e| format!("--targets: {e}"))?;
            for n in notes {
                let _ = writeln!(err, "warning: --targets: {n}");
            }
            l
        }
        None => TargetList::default(),
    };
    list.targets.extend(a.targets.iter().cloned());
    if a.is_inspection() {
        // Import and report every input; nothing is written.
        let inputs = batch::collect_inputs(reg, &a.imports)?;
        return Ok(BatchPlan { inputs, targets: Vec::new(), out_dir: PathBuf::new(), pattern: list.pattern });
    }
    if list.targets.is_empty() {
        return Err("the batch export has no target (add --target <format>)".into());
    }
    if let Some(p) = &a.profile {
        for t in list.targets.iter_mut().filter(|t| t.profile.is_none()) {
            t.profile = Some(p.clone());
        }
    }
    let pattern = a.name_pattern.clone().unwrap_or(list.pattern);
    batch::check_pattern(&pattern).map_err(|e| format!("name pattern: {e}"))?;
    let out_dir = a.out_dir.clone().or(list.output_dir.map(PathBuf::from)).ok_or("a batch export needs --out-dir <dir>")?;
    let targets = batch::resolve_targets(&list.targets, profiles_dir().as_deref());
    for (i, t) in targets.iter().enumerate() {
        if let Err(e) = &t.profile {
            return Err(format!("export profile for --target {} (target {}): {e}", t.target.format, i + 1));
        }
    }
    let inputs = batch::collect_inputs(reg, &a.imports)?;
    Ok(BatchPlan { inputs, targets, out_dir, pattern })
}

/// Batch mode: every input x target through [`BatchRun`], printing as it
/// goes. Exit code (first failure, in input order): an input that did not
/// import 3, a failed per-input step 10, an output not written 4.
fn run_batch(reg: &Registry, a: &Args, plan: BatchPlan, run: &mut Run, out: &mut dyn Write, err: &mut dyn Write, text: bool) {
    let n = plan.inputs.len();
    let opts = BatchOptions { overwrite: a.overwrite, force: a.force, importer: a.importer.clone(), import_options: a.import_options.clone() };
    let mut br = BatchRun::new(plan.inputs.into_iter().map(Source::File).collect(), plan.targets, &plan.out_dir, &plan.pattern, opts);
    let has_steps = a.place_on_grid || a.merge_skeletons || a.add_ribcage || a.add_soft_tissue || a.fit_skeleton.is_some() || a.propose.is_some() || a.animate.is_some() || a.retarget.is_some() || a.resample.is_some();
    loop {
        match br.step(reg) {
            Event::Imported(i) => {
                let r = &br.results()[i];
                let shown = r.path.as_deref().map_or_else(String::new, |p| p.display().to_string());
                if text {
                    let _ = writeln!(out, "input {}/{n}: {shown}", i + 1);
                    if let Some(rep) = &r.import_report {
                        let _ = write!(out, "{}", rep.to_text());
                    }
                }
                if !r.ok {
                    let _ = writeln!(err, "error: import of {shown} failed: {}; its outputs were skipped", r.error.as_deref().unwrap_or("unknown error"));
                    continue;
                }
                if has_steps && let Some(scene) = br.scene_mut() {
                    let mut doc = json!({});
                    let ok = run_steps(reg, a, scene, &mut doc, out, err, text);
                    br.set_steps(doc, ok);
                }
            }
            Event::Exported(i, t) => {
                let r = &br.results()[i];
                let o = &r.outputs[t];
                let path = o.path.as_deref().map_or_else(|| "(no output path)".to_string(), |p| p.display().to_string());
                if text {
                    for rep in o.reports() {
                        let _ = write!(out, "{}", rep.to_text());
                    }
                    let _ = writeln!(out, "  target {} (.{}, profile {}): {} {path}", o.target, o.format, o.profile, o.status.label());
                }
                if o.status != Status::Written {
                    let hint = match o.status {
                        Status::Exists => " (use --overwrite to replace it)",
                        Status::Blocked => " (use --force to write anyway)",
                        _ => "",
                    };
                    let _ = writeln!(err, "error: {} target {} (.{}): {}{hint}", r.name, o.target, o.format, o.error.as_deref().unwrap_or("not written"));
                }
            }
            Event::Done => break,
        }
    }
    let report = br.finish();
    for r in &report.inputs {
        if !r.ok {
            run.fail(EXIT_IMPORT);
        } else if !r.steps_ok {
            run.fail(EXIT_AUTOMATION);
        }
        if r.ok && r.outputs.iter().any(|o| o.status != Status::Written) {
            run.fail(EXIT_EXPORT);
        }
    }
    let s = report.summary;
    if text && s.targets == 0 {
        let _ = writeln!(out, "inspection: {} input(s) read ({} failed); no target, nothing written", s.inputs, s.inputs_failed);
    } else if text {
        let _ = writeln!(out, "batch: {} input(s) ({} failed), {} target(s): {} written, {} not written", s.inputs, s.inputs_failed, s.targets, s.written, s.failed);
    }
    run.doc["batch"] = serde_json::to_value(&report).unwrap_or(Value::Null);
}

/// Export + re-import + diff. Native projects go through `bw_project`.
fn round_trip(reg: &Registry, scene: &IrScene, p: &Path, run: &mut Run, out: &mut dyn Write, err: &mut dyn Write, text: bool) -> Value {
    let opt = bw_roundtrip::DiffOptions::default();
    let result = if is_project(p) {
        bw_project::save(scene, p).and_then(|()| bw_project::load(p)).map_err(|e| e.to_string()).map(|(back, report)| bw_roundtrip::RoundTrip {
            file: p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
            exporter: PROJECT_FORMAT_ID.into(),
            importer: PROJECT_FORMAT_ID.into(),
            export: FidelityReport::new("export", PROJECT_FORMAT_ID),
            import: report,
            differences: bw_roundtrip::diff_scenes(scene, &back, &opt),
        })
    } else {
        bw_roundtrip::round_trip(reg, scene, p, &opt).map_err(|e| e.to_string())
    };
    match result {
        Ok(rt) => {
            if text {
                let _ = write!(out, "{}", rt.to_text());
            }
            if rt.is_silent_loss() {
                let _ = writeln!(err, "error: round trip via {} changed data without reporting it", p.display());
                run.fail(EXIT_SILENT_LOSS);
            }
            let mut v = rt.to_json();
            v["path"] = json!(p);
            v
        }
        Err(msg) => {
            let _ = writeln!(err, "error: round trip via {} failed: {msg}", p.display());
            run.fail(EXIT_EXPORT);
            json!({ "path": p, "ok": false, "error": msg })
        }
    }
}

/// Build the registry from `--allow` and `--plugin-dir` (see `bw_builtins`),
/// then load the enabled packages of the plugin store with its approvals.
/// A store root that does not exist yet simply has no packages.
pub fn registry(a: &Args) -> (Registry, Vec<(PathBuf, String)>) {
    let mut trust = Trust::default();
    for (id, cap) in &a.allow {
        trust.approve(id, cap);
    }
    let (mut reg, mut failed) = bw_builtins::registry(trust, &a.plugin_dirs);
    if let Some(root) = a.plugins_root.clone().or_else(plugin_cmd::default_plugins_root) {
        match PluginStore::open(&root) {
            Ok(store) => {
                for (p, r) in store.load_into(&mut reg) {
                    if let Err(e) = r {
                        failed.push((p, e.to_string()));
                    }
                }
            }
            Err(e) => failed.push((root, e.to_string())),
        }
    }
    (reg, failed)
}

/// Run with already-split arguments (program name excluded). Returns the exit code.
pub fn run<I: IntoIterator<Item = String>>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let args: Vec<String> = args.into_iter().collect();
    if args.first().is_some_and(|a| a == "plugin") {
        return plugin_cmd::run_plugin(args[1..].to_vec(), out, err);
    }
    let a = match parse_args(args) {
        Ok(a) => a,
        Err(m) => {
            let _ = writeln!(err, "error: {m}\n\n{}", usage());
            return EXIT_USAGE;
        }
    };
    if a.help {
        let _ = write!(out, "{}", usage());
        return EXIT_OK;
    }
    if a.version {
        let _ = writeln!(out, "{CLI_BINARY} {}", env!("CARGO_PKG_VERSION"));
        return EXIT_OK;
    }
    let profiles = match resolve_profiles(&a) {
        Ok(p) => p,
        Err(m) => {
            let _ = writeln!(err, "error: {m}");
            return EXIT_USAGE;
        }
    };
    let text = a.report == ReportFormat::Text;
    let (reg, failed) = registry(&a);
    let mut run = Run { doc: json!({ "tool": CLI_BINARY, "version": env!("CARGO_PKG_VERSION") }), code: EXIT_OK };
    for (p, m) in &failed {
        let _ = writeln!(err, "warning: plugin package {} not loaded: {m}", p.display());
    }
    run.doc["plugin_load_failures"] = failed.iter().map(|(p, m)| json!({ "path": p, "error": m })).collect();

    if a.list_plugins {
        let mut list = Vec::new();
        for p in reg.plugins() {
            let (i, e) = (p.has_importer(), p.has_exporter());
            if text {
                let _ = writeln!(out, "{}  {}{}  {}  [{}]", p.id(), if i { "import " } else { "" }, if e { "export" } else { "" }, p.adapter(), p.backend());
            }
            list.push(json!({ "id": p.id(), "adapter": p.adapter(), "importer": i, "exporter": e, "backend": p.backend(), "kinds": p.manifest.kinds }));
        }
        run.doc["plugins"] = Value::Array(list);
        let iso = bw_builtins::Isolation::detect().describe();
        if text {
            let _ = writeln!(out, "isolation: {iso}");
        }
        run.doc["plugin_isolation"] = Value::String(iso);
    }
    if a.list_profiles {
        list_profiles(&mut run, out, err, text);
    }

    if a.is_batch() {
        match plan_batch(&reg, &a, err) {
            Ok(plan) => run_batch(&reg, &a, plan, &mut run, out, err, text),
            Err(m) => {
                let _ = writeln!(err, "error: {m}");
                return EXIT_USAGE;
            }
        }
    } else if let Some(path) = &a.import
        && let Some(mut scene) = import(&reg, &a, path, &mut run, out, err, text)
    {
        if !run_steps(&reg, &a, &mut scene, &mut run.doc, out, err, text) {
            run.fail(EXIT_AUTOMATION);
        }
        let mut results = Vec::new();
        for (t, profile) in a.exports.iter().zip(&profiles) {
            let (v, ok) = export(&reg, &a, &scene, (t, profile.as_ref()), out, err, text);
            if !ok {
                run.fail(EXIT_EXPORT);
            }
            results.push(v);
        }
        run.doc["exports"] = Value::Array(results);
        let mut trips = Vec::new();
        for p in &a.round_trips {
            trips.push(round_trip(&reg, &scene, p, &mut run, out, err, text));
        }
        run.doc["round_trips"] = Value::Array(trips);
    }
    if !failed.is_empty() {
        run.fail(EXIT_PLUGIN_LOAD);
    }
    run.doc["exit_code"] = run.code.into();

    let pretty = serde_json::to_string_pretty(&run.doc).unwrap_or_default();
    if !text {
        let _ = writeln!(out, "{pretty}");
    }
    if let Some(f) = &a.report_file
        && let Err(e) = std::fs::write(f, format!("{pretty}\n"))
    {
        let _ = writeln!(err, "error: cannot write report file {}: {e}", f.display());
        run.fail(EXIT_REPORT_FILE);
    }
    run.code
}

#[cfg(test)]
mod tests;
