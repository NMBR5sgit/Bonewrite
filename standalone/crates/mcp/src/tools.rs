//! The MCP tools. Each one is stateless: it reads the files it is given,
//! works on an in-memory scene and writes at most one output file.
//!
//! | Tool | Writes | What it does |
//! |---|---|---|
//! | `list_formats` | no | Registered importers/exporters and their extensions |
//! | `list_profiles` | no | Built-in export profiles and saved presets (ADR-0057) |
//! | `inspect_model` | no | Import, then counts, bounds, skeletons and the import report |
//! | `analyse_model` | no | Import, optional mesh merge, then every auto-rig proposal |
//! | `rig_model` | `output` | Import, merge, apply proposals (best one by default), export |
//! | `animate_model` | `output` | Import a rigged file, bake procedural motions into clips, export |
//! | `retarget` | `output` | Import a character and a motion file, retarget a clip onto the character (ADR-0055), export |
//! | `convert_model` | `output` | Import and export, with both fidelity reports |
//! | `batch_export` | `output_dir` | Many inputs to many formats/profiles, one report per output (ADR-0069) |
//! | `check_round_trip` | temp file | Export to a format, import back, list what changed |
//!
//! Every export goes through `bw_builtins::batch::export_one`, the export
//! path the CLI and Studio use.
//!
//! Tool execution problems (bad arguments, unreadable files, failed
//! imports, nothing to propose) are results with `isError: true` and a
//! message the model can act on, as the tools specification asks.

use crate::scene_info::{report_json, summary};
use crate::{Config, resolve_path};
use bw_autorig::learned::{LearnedSettings, SuggestionInput};
use bw_autorig::suite::{KINDS, SuiteOutput, parse_kinds, propose_with};
use bw_autorig::{Limits, Proposal, ProposalKind};
use bw_builtins::batch;
use bw_core::FidelityReport;
use bw_core::export_profile::{self as xp, ExportProfile};
use bw_core::naming::{PROJECT_EXTENSION, PROJECT_FORMAT_ID};
use bw_ir::{IrScene, MeshId};
use bw_plugin_host::{HostError, OpOptions, Registry};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Proposal kinds that build a rig structure (as opposed to metadata such
/// as a symmetry plane, or weights that need a skeleton first). The
/// automatic plan applies the best-ranked one of these.
const STRUCTURE_KINDS: [ProposalKind; 5] = [ProposalKind::Humanoid, ProposalKind::Rigid, ProposalKind::Skeleton, ProposalKind::Template, ProposalKind::Chain];

/// Name of the mesh (and node) a merge creates.
pub const MERGED_NAME: &str = "merged";

fn string_array_schema(desc: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": desc })
}

fn options_schema(desc: &str) -> Value {
    json!({ "type": ["object", "string"], "description": desc })
}

fn merge_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["auto", "always", "never"],
        "default": "auto",
        "description": "Merge every mesh into one before analysing, baking node transforms, so each former mesh becomes one part (island) for the rigid-parts analyser. auto: merge when there are two or more mesh instances and none is skinned or morphed. always: merge or fail. never: analyse the first mesh only."
    })
}

fn detail_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["summary", "full"],
        "default": "summary",
        "description": "summary: every analyser list longer than 12 items (per-part metrics, evidence, warnings; round-trip differences, which groups summarises) is cut to its first 12, and each cut is listed in omitted with its full length. Fidelity reports are never cut. full: everything, which can be many megabytes for a large model."
    })
}

/// Lists kept in `detail: "summary"` results.
pub const SUMMARY_LIST_LIMIT: usize = 12;

/// Cut every array longer than `limit` to its first `limit` items and
/// record where, so a summary never hides that something was left out.
pub fn summarise(v: &mut Value, path: &str, limit: usize, omitted: &mut Vec<Value>) {
    match v {
        Value::Array(a) => {
            if a.len() > limit {
                omitted.push(json!({ "path": path, "kept": limit, "total": a.len() }));
                a.truncate(limit);
            }
            for (i, item) in a.iter_mut().enumerate() {
                summarise(item, &format!("{path}[{i}]"), limit, omitted);
            }
        }
        Value::Object(m) => {
            for (k, item) in m.iter_mut() {
                summarise(item, &format!("{path}.{k}"), limit, omitted);
            }
        }
        _ => {}
    }
}

fn suggestion_schema() -> Value {
    json!({
        "type": ["object", "string"],
        "description": "Optional skeleton suggestion from an external rigger you ran yourself: a bonewrite.suggestion/1 document (see SUGGESTION_JSON.md), inline as a JSON object or its text, not a path. It is proposed as skeleton.learned with a confidence Bonewrite measures itself (the model's own confidence is only recorded). Problems with it are listed in not_proposed as 'learned' and never stop the other analysers. Bonewrite did not produce or verify the model. While it is given, merge_meshes auto does not merge, so the suggestion's mesh stays as imported"
    })
}

fn analysers_schema() -> Value {
    string_array_schema(&format!("Analysers to run (default all): {}", KINDS.join(", ")))
}

/// Motion ids accepted by `animate_model` (every motion except the rest check).
pub const MOTION_IDS: [&str; 10] = ["idle", "walk", "run", "jaw_test", "wing_flap", "tail_sway", "wheel_spin", "hinge_sweep", "twist", "bend"];

/// Tool definitions, in a fixed order.
pub fn definitions() -> Vec<Value> {
    let path = |d: &str| json!({ "type": "string", "description": d });
    let flag = |d: &str| json!({ "type": "boolean", "default": false, "description": d });
    let importer = json!({ "type": "string", "description": "Importer plugin id (see list_formats); default: chosen from the file" });
    let exporter = json!({ "type": "string", "description": "Exporter plugin id; default: chosen from the output extension" });
    let read_only = json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let writes = json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false });
    let profile = json!({
        "type": "string",
        "description": "Export profile (see list_profiles): generic, unity, unreal, godot, web, a saved preset name, or the absolute path of a .json preset. It transforms a copy of the scene before writing (deform bones only, influence limit and normalised weights, a single root bone, engine bone names) and returns every change in export.profile with PROFILE_* codes; profile errors block the export unless force is true. Default: none (the scene is written as it is)"
    });
    vec![
        json!({
            "name": "list_formats",
            "title": "List formats",
            "description": "List the 3D formats this Bonewrite can import and export (built-in and installed plugins), with file extensions. The native .bonewrite project format is always available and lossless.",
            "inputSchema": { "type": "object", "additionalProperties": false },
            "annotations": read_only,
        }),
        json!({
            "name": "list_profiles",
            "title": "List export profiles",
            "description": "List the export profiles a writing tool accepts as 'profile': the built-in generic, unity (FBX, deform bones, 4 influences, Humanoid check), unreal (FBX, deform bones, single root, 8 influences), godot (glTF binary, deform bones, 8 influences, SkeletonProfileHumanoid names) and web (glTF binary, deform bones, 4 influences), plus the user's saved presets, each with its rules. Presets that fail to load are listed with the reason. Changes nothing.",
            "inputSchema": { "type": "object", "additionalProperties": false },
            "annotations": read_only,
        }),
        json!({
            "name": "inspect_model",
            "title": "Inspect a model",
            "description": "Import a 3D file and describe it: nodes, meshes, vertex and triangle counts, world bounds in metres (+Y up), skeletons and bones, skins, materials, animations, plus the importer's fidelity report (what was read, converted, approximated or dropped). Changes nothing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path("Absolute path of the file to read"),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object), validated against the plugin's schema"),
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "analyse_model",
            "title": "Analyse a model for rigging",
            "description": "Import a 3D file and run the automatic rigging analysers. Returns ranked proposals, each with an id, kind, label, confidence 0..1, level (high/medium/low), metrics, evidence and warnings, plus the reason for every analyser that proposed nothing. Pass chosen ids to rig_model. Changes nothing. Proposal ids are stable for the same file and settings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path("Absolute path of the file to analyse"),
                    "analysers": analysers_schema(),
                    "merge_meshes": merge_schema(),
                    "suggestion_json": suggestion_schema(),
                    "use_suggested_weights": flag("With suggestion_json: once skeleton.learned is applied, propose the suggestion's own weights as weights.learned (checked with check_skin; rejected ones fall back to weights.auto with LEARNED_WEIGHTS_REJECTED)"),
                    "detail": detail_schema(),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object)"),
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "rig_model",
            "title": "Rig a model",
            "description": "Import a 3D file, optionally merge its meshes, apply rigging proposals and write the rigged result. Without 'proposals' the best-ranked structural proposal (humanoid, rigid parts, curve skeleton...) is applied, then automatic weights if they are proposed and the mesh is not yet skinned. With 'proposals', those ids are applied in order and the analysers run again after each one (so 'weights.auto' can follow 'skeleton.curve'). The output format follows the extension: .glb/.gltf/.fbx keep skeletons and skins; .bonewrite is a lossless project. Returns what was applied, the final scene summary and the export fidelity report. Never overwrites unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": path("Absolute path of the file to rig"),
                    "output": path("Absolute path to write (its directory must exist)"),
                    "proposals": string_array_schema("Proposal ids to apply in order (from analyse_model). Default: automatic plan"),
                    "analysers": analysers_schema(),
                    "merge_meshes": merge_schema(),
                    "suggestion_json": suggestion_schema(),
                    "use_suggested_weights": flag("With suggestion_json: once skeleton.learned is applied, propose the suggestion's own weights as weights.learned (checked with check_skin; rejected ones fall back to weights.auto with LEARNED_WEIGHTS_REJECTED)"),
                    "detail": detail_schema(),
                    "overwrite": flag("Replace the output file if it exists"),
                    "force": flag("Export even when the pre-flight report has errors"),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object)"),
                    "exporter": exporter,
                    "export_options": options_schema("Exporter options (JSON object)"),
                    "profile": profile.clone(),
                },
                "required": ["input", "output"],
                "additionalProperties": false,
            },
            "annotations": writes,
        }),
        json!({
            "name": "animate_model",
            "title": "Animate a rigged model",
            "description": "Import a rigged 3D file (for example the output of rig_model), bake procedural motions into real animation clips and write the result. Motions are driven by bone roles, not names, so they work on any rig: walk and run need legs, tail_sway needs spine or tail bones, wing_flap wings, jaw_test a jaw, wheel_spin wheels, hinge_sweep hinges; idle breathes. Without 'motions' the first that applies of walk, tail_sway, wing_flap, wheel_spin, hinge_sweep, idle is used. Keys are absolute local bone transforms at 'fps', covering whole loops, with the last key closing the loop; constraints are applied before baking. A clip with the same name is replaced. .glb/.gltf, .fbx and .bvh (skeleton only) keep the clips; check the export fidelity report for formats that do not. Never overwrites unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": path("Absolute path of the rigged file to animate"),
                    "output": path("Absolute path to write (its directory must exist)"),
                    "motions": { "type": "array", "items": { "type": "string", "enum": MOTION_IDS }, "description": "Motions to bake, one clip each, in order. Default: automatic choice" },
                    "clip_name": { "type": "string", "description": "Name for the clip (only with a single motion). Default: the motion's name" },
                    "fps": { "type": "number", "minimum": 1, "maximum": 240, "default": 30, "description": "Keys per second" },
                    "loops": { "type": "integer", "minimum": 1, "maximum": 100, "default": 1, "description": "Whole loops per clip" },
                    "speed": { "type": "number", "minimum": 0.05, "maximum": 20, "default": 1, "description": "Playback speed multiplier (2 = twice as fast, so a shorter clip)" },
                    "amplitude": { "type": "number", "minimum": 0, "maximum": 4, "default": 1, "description": "Scale on every angle and offset" },
                    "overwrite": flag("Replace the output file if it exists"),
                    "force": flag("Export even when the pre-flight report has errors"),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object)"),
                    "exporter": exporter,
                    "export_options": options_schema("Exporter options (JSON object)"),
                    "profile": profile.clone(),
                },
                "required": ["input", "output"],
                "additionalProperties": false,
            },
            "annotations": writes,
        }),
        json!({
            "name": "retarget",
            "title": "Retarget an animation",
            "description": "Import a rigged character ('input') and a motion file ('motion': BVH, glTF, FBX or a .bonewrite project), transfer one clip of the motion onto the character's skeleton and write the result. Bones are matched by: the 'map' option first, then shared humanoid bone names (standard_map), then known naming conventions (Mixamo 'mixamorig:LeftArm', BVH 'LeftUpLeg', Blender 'upperarm.L' all become VRM humanoid names), then the same name and side after stripping a 'ns:' or 'ns|' prefix. Rotations transfer as world-space changes from each skeleton's rest pose (different rest poses such as T-pose vs A-pose are aligned); the root follows the source hips, scaled by the hip-height ratio and converted between units. Unmapped target bones keep their rest pose. The new clip has linear keys (or 'fps' keys per second) and replaces a clip of the same name. The result lists the bone map and a fidelity report with RETARGET_* codes for everything not carried (unmapped bones, scale channels, foot locking off or what it locked). Never overwrites unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": path("Absolute path of the rigged character to receive the clip"),
                    "motion": path("Absolute path of the motion file to take the clip from"),
                    "output": path("Absolute path to write (its directory must exist)"),
                    "options": {
                        "type": "object",
                        "description": "Retarget options, all optional: clip (source clip name; default the first that animates bones), map (object target bone name -> source bone name, or null to keep a bone unmapped; a source name may omit its 'ns:' prefix), fps (1..240; default: at the source keys), in_place (remove horizontal root motion), root_scale (instead of the hip-height ratio), copy_translations (also move non-root bones), align_rest (default true), source_rest ('rest' or 'first_frame': the motion's first frame is its reference pose), source_skeleton and target_skeleton (indices), name (of the new clip), foot_lock (default off; true, or an object turning it on: effectors (list of 'left_foot', 'right_foot', 'left_hand', 'right_hand'; default both feet), height (contact height in leg lengths, default 0.05), speed (contact horizontal speed in leg lengths per second, default 0.5), release (hysteresis factor >= 1, default 2), min_contact (seconds, default 0.1), blend_frames (0..60, default 3), ground (world Y; default the lowest rest joint), enabled; pins feet in ground contact with two-bone IK and reports contacts, locked keys, max correction and clamped keys under result.foot_lock)",
                    },
                    "resample_fps": { "type": "number", "minimum": 1, "maximum": 240, "description": "Afterwards resample every clip of the character at this rate" },
                    "overwrite": flag("Replace the output file if it exists"),
                    "force": flag("Export even when the pre-flight report has errors"),
                    "importer": importer,
                    "import_options": options_schema("Importer options for 'input' (JSON object)"),
                    "exporter": exporter,
                    "export_options": options_schema("Exporter options (JSON object)"),
                    "profile": profile.clone(),
                },
                "required": ["input", "motion", "output"],
                "additionalProperties": false,
            },
            "annotations": writes,
        }),
        json!({
            "name": "convert_model",            "title": "Convert a model",
            "description": "Import a 3D file and export it to another format chosen by the output extension, with both fidelity reports. Use it to turn a .bonewrite project into .glb/.fbx, or the reverse. Never overwrites unless overwrite is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "input": path("Absolute path of the file to read"),
                    "output": path("Absolute path to write (its directory must exist)"),
                    "overwrite": flag("Replace the output file if it exists"),
                    "force": flag("Export even when the pre-flight report has errors"),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object)"),
                    "exporter": exporter,
                    "export_options": options_schema("Exporter options (JSON object)"),
                    "profile": profile.clone(),
                },
                "required": ["input", "output"],
                "additionalProperties": false,
            },
            "annotations": writes,
        }),
        json!({
            "name": "batch_export",
            "title": "Batch export",
            "description": "Export one or more 3D files, each imported into a fresh scene, to every target format in one call (ADR-0069), through the same export path, export profiles and fidelity reports as convert_model. Each target is a format (file extension) with an optional export profile, exporter and export_options. Output files go into output_dir, named by pattern ({name} = input file stem, {profile} = profile name or none, {ext} = the format; default {name}_{profile}.{ext}); the pattern must be a plain file name ending in .{ext}. One failing input or target never stops the others; every input x target is reported with its status (written, failed, blocked by profile errors, exists, skipped because the input failed) and report counts. An existing output is never replaced unless overwrite is true. The result is an error when any output was not written; the full report is in its detail.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "inputs": string_array_schema("Absolute paths of files to read, or of folders: a folder gives the files directly in it that an importer reads. Processed sorted by path"),
                    "targets": {
                        "type": "array",
                        "minItems": 1,
                        "description": "Formats to write every input to",
                        "items": {
                            "type": "object",
                            "properties": {
                                "format": { "type": "string", "description": "File extension without the dot: glb, fbx, usda, bonewrite, ... (see list_formats)" },
                                "profile": profile.clone(),
                                "exporter": exporter.clone(),
                                "export_options": { "type": "object", "description": "Exporter options (JSON object)" },
                            },
                            "required": ["format"],
                            "additionalProperties": false,
                        },
                    },
                    "output_dir": path("Absolute path of an existing folder for the outputs"),
                    "pattern": { "type": "string", "default": "{name}_{profile}.{ext}", "description": "Output file name: {name}, {profile}, {ext}" },
                    "overwrite": flag("Replace output files that exist"),
                    "force": flag("Export even when an export profile or the pre-flight report has errors"),
                    "importer": importer.clone(),
                    "import_options": options_schema("Importer options (JSON object), for every input"),
                },
                "required": ["inputs", "targets", "output_dir"],
                "additionalProperties": false,
            },
            "annotations": writes,
        }),
        json!({
            "name": "check_round_trip",
            "title": "Check a round trip",
            "description": "Import a file, export it to the given format in a temporary file, import that back and list every difference, and whether any change was not mentioned by a report (silent loss). Use it to check what a target format keeps before converting. The temporary file is deleted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path("Absolute path of the file to read"),
                    "extension": { "type": "string", "description": "Target format extension without the dot, e.g. glb, fbx, bonewrite" },
                    "detail": detail_schema(),
                    "importer": importer,
                    "import_options": options_schema("Importer options (JSON object)"),
                },
                "required": ["path", "extension"],
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
    ]
}

/// A tool failure the model can act on (`isError: true`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolFailure {
    pub message: String,
    pub detail: Value,
}

impl ToolFailure {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), detail: Value::Null }
    }
    fn with(message: impl Into<String>, detail: Value) -> Self {
        Self { message: message.into(), detail }
    }
}

type Outcome = Result<(String, Value), ToolFailure>;

/// `CallToolResult`: a one-paragraph summary for the model, the full data
/// as `structuredContent`, and the same JSON as text for clients that only
/// read text content.
fn result(summary: &str, data: &Value, is_error: bool) -> Value {
    let compact = serde_json::to_string(data).unwrap_or_default();
    json!({
        "content": [ { "type": "text", "text": summary }, { "type": "text", "text": compact } ],
        "structuredContent": data,
        "isError": is_error,
    })
}

/// Arguments, checked against the tool's schema by hand (unknown keys,
/// wrong types) so a mistake comes back as an actionable message.
struct Args<'a> {
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    fn new(tool: &str, v: &'a Value) -> Result<Self, ToolFailure> {
        let map = v.as_object().ok_or_else(|| ToolFailure::new("arguments must be an object"))?;
        let def = definitions().into_iter().find(|d| d["name"] == tool).ok_or_else(|| ToolFailure::new(format!("unknown tool {tool}")))?;
        let known: Vec<String> = def["inputSchema"]["properties"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default();
        if let Some(k) = map.keys().find(|k| !known.contains(k)) {
            return Err(ToolFailure::new(format!("unknown argument '{k}' for {tool} (known: {})", if known.is_empty() { "none".into() } else { known.join(", ") })));
        }
        Ok(Self { map })
    }

    fn str_opt(&self, k: &str) -> Result<Option<&'a str>, ToolFailure> {
        match self.map.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(ToolFailure::new(format!("'{k}' must be a string"))),
        }
    }

    fn str(&self, k: &str) -> Result<&'a str, ToolFailure> {
        self.str_opt(k)?.ok_or_else(|| ToolFailure::new(format!("'{k}' is required")))
    }

    fn flag(&self, k: &str) -> Result<bool, ToolFailure> {
        match self.map.get(k) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(ToolFailure::new(format!("'{k}' must be true or false"))),
        }
    }

    fn list(&self, k: &str) -> Result<Option<Vec<String>>, ToolFailure> {
        match self.map.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(str::to_string).ok_or_else(|| ToolFailure::new(format!("'{k}' must be an array of strings")))).collect::<Result<Vec<_>, _>>().map(Some),
            Some(_) => Err(ToolFailure::new(format!("'{k}' must be an array of strings"))),
        }
    }

    /// Options as the JSON text the plugin host validates.
    fn options(&self, k: &str) -> Result<Option<String>, ToolFailure> {
        match self.map.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(v @ Value::Object(_)) => Ok(Some(v.to_string())),
            Some(_) => Err(ToolFailure::new(format!("'{k}' must be a JSON object"))),
        }
    }

    fn num(&self, k: &str, lo: f64, hi: f64) -> Result<Option<f64>, ToolFailure> {
        match self.map.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => match n.as_f64() {
                Some(v) if (lo..=hi).contains(&v) => Ok(Some(v)),
                _ => Err(ToolFailure::new(format!("'{k}' must be between {lo} and {hi}"))),
            },
            Some(_) => Err(ToolFailure::new(format!("'{k}' must be a number"))),
        }
    }

    /// `suggestion_json` (inline object or text) with `use_suggested_weights`.
    fn suggestion(&self) -> Result<Option<SuggestionInput>, ToolFailure> {
        let use_suggested_weights = self.flag("use_suggested_weights")?;
        let json = match self.map.get("suggestion_json") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(v @ Value::Object(_)) => Some(v.to_string()),
            Some(_) => return Err(ToolFailure::new("'suggestion_json' must be a JSON object or its text")),
        };
        match json {
            Some(json) => Ok(Some(SuggestionInput { json, settings: LearnedSettings { use_suggested_weights, ..LearnedSettings::default() } })),
            None if use_suggested_weights => Err(ToolFailure::new("'use_suggested_weights' needs 'suggestion_json'")),
            None => Ok(None),
        }
    }

    fn analysers(&self) -> Result<Vec<&'static str>, ToolFailure> {
        match self.list("analysers")? {
            None => Ok(KINDS.to_vec()),
            Some(l) => parse_kinds(&l.join(",")).map_err(ToolFailure::new),
        }
    }

    fn full(&self) -> Result<bool, ToolFailure> {
        match self.str_opt("detail")? {
            None | Some("summary") => Ok(false),
            Some("full") => Ok(true),
            Some(other) => Err(ToolFailure::new(format!("detail must be summary or full, got '{other}'"))),
        }
    }

    fn merge(&self) -> Result<Merge, ToolFailure> {
        match self.str_opt("merge_meshes")? {
            None | Some("auto") => Ok(Merge::Auto),
            Some("always") => Ok(Merge::Always),
            Some("never") => Ok(Merge::Never),
            Some(other) => Err(ToolFailure::new(format!("merge_meshes must be auto, always or never, got '{other}'"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Merge {
    Auto,
    Always,
    Never,
}

fn is_project(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

fn error_report(e: &HostError) -> Option<&FidelityReport> {
    match e {
        HostError::Plugin { report, .. } | HostError::ExportBlocked { report } => Some(report),
        _ => None,
    }
}

/// A proposal for the agent: no edit script (`cmd`) and no viewport
/// preview geometry (both can be megabytes for a large mesh).
pub fn proposal_value(p: &Proposal) -> Value {
    let mut v = bw_cli::propose_cmd::proposal_json(p);
    if let Value::Object(m) = &mut v {
        m.remove("preview");
    }
    v
}

fn suite_value(o: &SuiteOutput) -> Value {
    json!({
        "mesh": o.mesh,
        "analysis": o.analysis,
        "proposals": o.proposals.iter().map(proposal_value).collect::<Vec<_>>(),
        "not_proposed": o.failures.iter().map(|(k, why)| json!({ "analyser": k, "reason": why })).collect::<Vec<_>>(),
    })
}

/// Apply `detail`: in summary mode long lists in the analyser output
/// (`analysis`, `runs`) are cut and listed in `omitted` (empty when
/// nothing was cut). Fidelity reports, notes and the scene summary are
/// never cut.
fn detailed(mut data: Value, full: bool) -> Value {
    if !full {
        let mut omitted = Vec::new();
        for key in ["analysis", "runs"] {
            if let Some(v) = data.get_mut(key) {
                summarise(v, &format!("$.{key}"), SUMMARY_LIST_LIMIT, &mut omitted);
            }
        }
        data["omitted"] = Value::Array(omitted);
    }
    data
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The tool implementations, with the plugin registry loaded once.
pub struct Tools {
    pub config: Config,
    registry: Registry,
    load_failures: Vec<(PathBuf, String)>,
}

impl Tools {
    pub fn new(config: Config) -> Self {
        let args = bw_cli::Args { plugin_dirs: config.plugin_dirs.clone(), plugins_root: config.plugins_root.clone(), ..Default::default() };
        let (registry, load_failures) = bw_cli::registry(&args);
        for (p, e) in &load_failures {
            eprintln!("warning: plugin package {} not loaded: {e}", p.display());
        }
        Self { config, registry, load_failures }
    }

    /// Run a tool. `name` must be one of [`definitions`] (the protocol
    /// layer checks); the result is always a `CallToolResult`.
    pub fn call(&self, name: &str, args: &Value) -> Value {
        let outcome = Args::new(name, args).and_then(|a| match name {
            "list_formats" => Ok(self.list_formats()),
            "list_profiles" => Ok(self.list_profiles()),
            "inspect_model" => self.inspect(&a),
            "analyse_model" => self.analyse(&a),
            "rig_model" => self.rig(&a),
            "animate_model" => self.animate(&a),
            "retarget" => self.retarget(&a),
            "convert_model" => self.convert(&a),
            "batch_export" => self.batch_export(&a),
            "check_round_trip" => self.round_trip(&a),
            other => Err(ToolFailure::new(format!("unknown tool {other}"))),
        });
        match outcome {
            Ok((text, data)) => result(&text, &data, false),
            Err(f) => {
                let data = json!({ "error": f.message, "detail": f.detail });
                result(&format!("error: {}", f.message), &data, true)
            }
        }
    }

    fn list_formats(&self) -> (String, Value) {
        let mut formats: Vec<Value> = self
            .registry
            .plugins()
            .iter()
            .map(|p| {
                let m = &p.manifest;
                json!({
                    "id": p.id(),
                    "name": m.name,
                    "version": m.version,
                    "import_extensions": m.importer.as_ref().map(|s| s.extensions.clone()).unwrap_or_default(),
                    "export_extensions": m.exporter.as_ref().map(|s| s.extensions.clone()).unwrap_or_default(),
                    "importer": p.has_importer(),
                    "exporter": p.has_exporter(),
                    "backend": p.backend(),
                })
            })
            .collect();
        formats.push(json!({
            "id": PROJECT_FORMAT_ID, "name": "Bonewrite project (lossless)", "version": env!("CARGO_PKG_VERSION"),
            "import_extensions": [PROJECT_EXTENSION], "export_extensions": [PROJECT_EXTENSION],
            "importer": true, "exporter": true, "backend": "native",
        }));
        let imports: Vec<String> = formats.iter().filter(|f| f["importer"] == true).flat_map(|f| f["import_extensions"].as_array().cloned().unwrap_or_default()).filter_map(|e| e.as_str().map(str::to_string)).collect();
        let exports: Vec<String> = formats.iter().filter(|f| f["exporter"] == true).flat_map(|f| f["export_extensions"].as_array().cloned().unwrap_or_default()).filter_map(|e| e.as_str().map(str::to_string)).collect();
        let data = json!({
            "formats": formats,
            "plugin_load_failures": self.load_failures.iter().map(|(p, e)| json!({ "path": p, "error": e })).collect::<Vec<_>>(),
        });
        (format!("Import: {}. Export: {}.", imports.join(", "), exports.join(", ")), data)
    }

    fn list_profiles(&self) -> (String, Value) {
        let dir = bw_cli::profiles_dir();
        let (user, failed) = dir.as_deref().map(xp::list_user).unwrap_or_default();
        let mut list: Vec<Value> = xp::builtins().iter().map(|p| p.to_json("built-in")).collect();
        list.extend(user.iter().map(|p| p.to_json("preset")));
        let names: Vec<&str> = list.iter().filter_map(|p| p["name"].as_str()).collect();
        let text = format!("Export profiles: {}.{}", names.join(", "), if failed.is_empty() { String::new() } else { format!(" {} preset file(s) failed to load.", failed.len()) });
        let data = json!({
            "profiles": list,
            "preset_dir": dir,
            "preset_load_failures": failed.iter().map(|(p, e)| json!({ "path": p, "code": e.code, "error": e.message })).collect::<Vec<_>>(),
        });
        (text, data)
    }

    /// The `profile` argument: a built-in or preset name, or a preset file
    /// (which must pass the `allow_dirs` check like every other path).
    fn profile(&self, a: &Args) -> Result<Option<ExportProfile>, ToolFailure> {
        let Some(spec) = a.str_opt("profile")? else { return Ok(None) };
        self.profile_spec(spec).map(Some)
    }

    /// A profile spec: a built-in or preset name, or a preset file that
    /// must pass the `allow_dirs` check.
    fn profile_spec(&self, spec: &str) -> Result<ExportProfile, ToolFailure> {
        let spec = spec.trim();
        let is_file = spec.ends_with(".json") || spec.contains('/') || spec.contains('\\');
        let resolved = if is_file && xp::builtin(spec).is_none() {
            let p = resolve_path(&self.config, spec, false).map_err(ToolFailure::new)?;
            xp::load_file(&p)
        } else {
            xp::resolve(spec, bw_cli::profiles_dir().as_deref())
        };
        resolved.map_err(|e| ToolFailure::new(format!("profile: {e}")))
    }

    fn input(&self, a: &Args, key: &str) -> Result<PathBuf, ToolFailure> {
        let p = resolve_path(&self.config, a.str(key)?, false).map_err(ToolFailure::new)?;
        if !p.is_file() {
            return Err(ToolFailure::new(format!("{} is not a file", p.display())));
        }
        Ok(p)
    }

    fn output(&self, a: &Args) -> Result<PathBuf, ToolFailure> {
        let p = resolve_path(&self.config, a.str("output")?, true).map_err(ToolFailure::new)?;
        if p.exists() && !a.flag("overwrite")? {
            return Err(ToolFailure::new(format!("{} exists; pass overwrite: true to replace it", p.display())));
        }
        Ok(p)
    }

    fn import(&self, a: &Args, path: &Path) -> Result<(IrScene, Value), ToolFailure> {
        let (importer, options) = (a.str_opt("importer")?, a.options("import_options")?);
        let (scene, report, plugin) = match batch::import_one(&self.registry, path, importer, options.as_deref()) {
            Ok(got) => got,
            Err((e, _)) if is_project(path) => return Err(ToolFailure::new(format!("cannot open project {}: {e}", path.display()))),
            Err((e, report)) => {
                let detail = json!({ "report": report.as_ref().map(report_json) });
                return Err(ToolFailure::with(format!("import of {} failed: {e}", path.display()), detail));
            }
        };
        let rep = json!({ "path": path, "plugin": plugin, "fidelity": report_json(&report) });
        if report.has_errors() {
            return Err(ToolFailure::with(format!("import of {} reported errors", path.display()), json!({ "import": rep })));
        }
        Ok((scene, rep))
    }

    /// Write `scene`, through the `profile` argument when given: the
    /// profile transforms a copy, its report is `profile.report`, and its
    /// exporter and options apply when the caller names none.
    fn export(&self, a: &Args, scene: &IrScene, path: &Path) -> Result<Value, ToolFailure> {
        let force = a.flag("force")?;
        let exporter = a.str_opt("exporter")?;
        let options = a.options("export_options")?;
        let profile = self.profile(a)?;
        if is_project(path) && exporter.is_none() && options.is_some() {
            return Err(ToolFailure::new("the native project writer takes no export_options"));
        }
        // The one export path (ADR-0069), shared with the CLI and Studio.
        let req = batch::ExportRequest { path, exporter, options_json: options.as_deref(), profile: profile.as_ref(), force };
        let ex = batch::export_one(&self.registry, scene, req);
        let record = ex.profile.as_ref().map(|p| json!({ "name": p.name, "engine": p.engine, "fidelity": report_json(&p.report), "changes": p.changes }));
        if ex.blocked {
            let name = ex.profile.as_ref().map_or("", |p| p.name.as_str());
            return Err(ToolFailure::with(format!("export profile '{name}' reported errors; nothing was written (pass force: true to write anyway)"), json!({ "profile": record })));
        }
        if let Some(e) = &ex.error {
            let detail = json!({ "report": ex.report.as_ref().map(report_json) });
            return Err(ToolFailure::with(format!("export to {} failed: {e}", path.display()), detail));
        }
        let report = ex.report.unwrap_or_else(|| FidelityReport::new("export", PROJECT_FORMAT_ID));
        let mut v = json!({ "path": path, "plugin": ex.plugin, "fidelity": report_json(&report) });
        if let Some(r) = record {
            v["profile"] = r;
        }
        Ok(v)
    }

    /// `batch_export`: every input to every target through
    /// `bw_builtins::batch`. Every input, every file found in an input
    /// folder, the output folder and every planned output pass the same
    /// `allow_dirs` checks as the single-file tools, before anything is read.
    fn batch_export(&self, a: &Args) -> Outcome {
        let specs = a.list("inputs")?.ok_or_else(|| ToolFailure::new("'inputs' is required"))?;
        if specs.is_empty() {
            return Err(ToolFailure::new("'inputs' must name at least one file or folder"));
        }
        let mut roots = Vec::new();
        for s in &specs {
            if s.contains(['*', '?']) {
                return Err(ToolFailure::new(format!("'{s}': wildcards are not accepted here; give a folder")));
            }
            roots.push(resolve_path(&self.config, s, false).map_err(ToolFailure::new)?);
        }
        let mut inputs = Vec::new();
        for p in batch::collect_inputs(&self.registry, &roots).map_err(ToolFailure::new)? {
            inputs.push(resolve_path(&self.config, &p.to_string_lossy(), false).map_err(ToolFailure::new)?);
        }
        inputs.sort();
        inputs.dedup();
        let out_dir = resolve_path(&self.config, a.str("output_dir")?, false).map_err(ToolFailure::new)?;
        if !out_dir.is_dir() {
            return Err(ToolFailure::new(format!("{} is not a folder", out_dir.display())));
        }
        let pattern = a.str_opt("pattern")?.unwrap_or(batch::DEFAULT_PATTERN);
        batch::check_pattern(pattern).map_err(ToolFailure::new)?;
        if pattern.contains(['/', '\\']) {
            return Err(ToolFailure::new(format!("pattern '{pattern}' must be a file name (no folders)")));
        }
        let raw = match a.map.get("targets") {
            Some(v @ Value::Array(t)) if !t.is_empty() => v.clone(),
            _ => return Err(ToolFailure::new("'targets' must be a non-empty array of { format, profile?, exporter?, export_options? }")),
        };
        let (list, _) = batch::TargetList::from_value(&json!({ "schema": batch::TARGETS_SCHEMA, "targets": raw })).map_err(|e| ToolFailure::new(e.replace("export target list", "targets")))?;
        if let Some(t) = list.targets.iter().find(|t| !t.extra.is_empty()) {
            return Err(ToolFailure::new(format!("target '{}': unknown field(s) {}", t.format, t.extra.keys().cloned().collect::<Vec<_>>().join(", "))));
        }
        let mut targets = Vec::new();
        for t in &list.targets {
            let profile = t.profile.as_deref().map(|s| self.profile_spec(s)).transpose()?;
            targets.push(batch::ResolvedTarget { target: t.clone(), profile: Ok(profile) });
        }
        let opts = batch::BatchOptions { overwrite: a.flag("overwrite")?, force: a.flag("force")?, importer: a.str_opt("importer")?.map(str::to_string), import_options: a.options("import_options")? };
        let n_inputs = inputs.len();
        let run = batch::BatchRun::new(inputs.into_iter().map(batch::Source::File).collect(), targets, &out_dir, pattern, opts);
        for i in 0..n_inputs {
            for t in 0..list.targets.len() {
                if let Some(Ok(p)) = run.planned(i, t) {
                    resolve_path(&self.config, &p.to_string_lossy(), true).map_err(ToolFailure::new)?;
                }
            }
        }
        let report = run.run_to_end(&self.registry);
        let s = report.summary;
        let data = serde_json::to_value(&report).unwrap_or(Value::Null);
        let text = format!("{} input(s) ({} failed) x {} target(s): {} written, {} not written, in {}.", s.inputs, s.inputs_failed, s.targets, s.written, s.failed, out_dir.display());
        if s.failed > 0 || s.inputs_failed > 0 {
            return Err(ToolFailure::with(text, data));
        }
        Ok((text, data))
    }

    fn inspect(&self, a: &Args) -> Outcome {
        let path = self.input(a, "path")?;
        let (scene, import) = self.import(a, &path)?;
        let s = summary(&scene);
        let text = format!(
            "{}: {} node(s), {} mesh(es), {} vertices, {} triangles, {} skeleton(s), {} skinned mesh(es).",
            path.display(),
            s["nodes"],
            s["mesh_count"],
            s["vertices"],
            s["triangles"],
            scene.skeletons.len(),
            s["skinned_meshes"]
        );
        Ok((text, json!({ "scene": s, "import": import })))
    }

    /// Merge meshes as `mode` asks. Returns the mesh the analysers should
    /// look at (`None` = the first mesh with triangles).
    fn prepare(scene: &mut IrScene, mode: Merge, notes: &mut Vec<String>) -> Result<Option<MeshId>, ToolFailure> {
        let instances = scene.nodes.iter().filter(|n| n.mesh.and_then(|m| scene.mesh(m)).is_some_and(|m| m.indices.len() >= 3)).count();
        if mode == Merge::Never || (mode == Merge::Auto && instances < 2) {
            return Ok(None);
        }
        let id = scene.next_mesh_id();
        match bw_core::mesh_tools::merge_meshes(scene, None, MERGED_NAME) {
            Ok(out) => {
                out.cmd.apply(scene).map_err(|e| ToolFailure::new(format!("merging meshes failed: {}: {}", e.code, e.message)))?;
                notes.extend(out.notes);
                Ok(Some(id))
            }
            Err(e) if mode == Merge::Auto => {
                notes.push(format!("meshes not merged ({}): {}", e.code, e.message));
                Ok(None)
            }
            Err(e) => Err(ToolFailure::new(format!("merge_meshes: {}: {}", e.code, e.message))),
        }
    }

    fn run_suite(scene: &IrScene, mesh: Option<MeshId>, kinds: &[&str], suggestion: Option<&SuggestionInput>) -> Result<SuiteOutput, ToolFailure> {
        propose_with(scene, mesh, kinds, suggestion, &Limits::default()).map_err(|e| ToolFailure::new(format!("analysis failed: {e}")))
    }

    /// A suggestion names a mesh as imported, so `auto` does not merge
    /// while one is given (`always` still does, and the suggestion then
    /// fails at `$.mesh` with the reason).
    fn merge_mode(a: &Args, suggestion: Option<&SuggestionInput>, notes: &mut Vec<String>) -> Result<Merge, ToolFailure> {
        let mode = a.merge()?;
        if mode == Merge::Auto && suggestion.is_some() {
            notes.push("meshes not merged: a skeleton suggestion is given and refers to a mesh as imported".into());
            return Ok(Merge::Never);
        }
        Ok(mode)
    }

    fn analyse(&self, a: &Args) -> Outcome {
        let path = self.input(a, "path")?;
        let kinds = a.analysers()?;
        let suggestion = a.suggestion()?;
        let mut notes = Vec::new();
        let mode = Self::merge_mode(a, suggestion.as_ref(), &mut notes)?;
        let full = a.full()?;
        let (mut scene, import) = self.import(a, &path)?;
        let mesh = Self::prepare(&mut scene, mode, &mut notes)?;
        let out = Self::run_suite(&scene, mesh, &kinds, suggestion.as_ref())?;
        let best: Vec<String> = out.proposals.iter().map(|p| format!("{} ({} {:.0}%)", p.id, p.level().label(), p.confidence * 100.0)).collect();
        let text = if best.is_empty() {
            format!("No proposals for {}. Reasons are in not_proposed.", path.display())
        } else {
            format!("Proposals for {}, best first: {}.", path.display(), best.join(", "))
        };
        Ok((text, detailed(json!({ "analysis": suite_value(&out), "merge_notes": notes, "import": import }), full)))
    }

    fn rig(&self, a: &Args) -> Outcome {
        let input = self.input(a, "input")?;
        let output = self.output(a)?;
        let kinds = a.analysers()?;
        let suggestion = a.suggestion()?;
        let mut notes = Vec::new();
        let mode = Self::merge_mode(a, suggestion.as_ref(), &mut notes)?;
        let plan = a.list("proposals")?;
        let full = a.full()?;
        // Validate every option before the (possibly long) work starts.
        a.options("export_options")?;
        a.str_opt("exporter")?;
        a.flag("force")?;
        self.profile(a)?;
        let (mut scene, import) = self.import(a, &input)?;
        let mesh = Self::prepare(&mut scene, mode, &mut notes)?;
        let mut runs = Vec::new();
        let mut applied = Vec::new();
        let suggestion = suggestion.as_ref();
        let mut current = Self::run_suite(&scene, mesh, &kinds, suggestion)?;
        runs.push(suite_value(&current));
        let fail = |msg: String, runs: &Vec<Value>, applied: &Vec<Value>, notes: &Vec<String>| ToolFailure::with(msg, json!({ "runs": runs, "applied": applied, "merge_notes": notes }));
        match &plan {
            Some(ids) => {
                for (n, id) in ids.iter().enumerate() {
                    let Some(p) = current.proposals.iter().find(|p| &p.id == id).cloned() else {
                        let known: Vec<&str> = current.proposals.iter().map(|p| p.id.as_str()).collect();
                        let msg = format!("no proposal '{id}' to apply (available now: {})", if known.is_empty() { "none".into() } else { known.join(", ") });
                        return Err(fail(msg, &runs, &applied, &notes));
                    };
                    p.cmd.clone().apply(&mut scene).map_err(|e| fail(format!("applying '{id}' failed: {}: {}", e.code, e.message), &runs, &applied, &notes))?;
                    applied.push(json!({ "id": p.id, "label": p.label, "confidence": p.confidence, "warnings": p.warnings }));
                    if n + 1 < ids.len() {
                        current = Self::run_suite(&scene, mesh, &kinds, suggestion)?;
                        runs.push(suite_value(&current));
                    }
                }
            }
            None => {
                let Some(best) = current.proposals.iter().find(|p| STRUCTURE_KINDS.contains(&p.kind)).cloned() else {
                    return Err(fail("no rig structure was proposed for this model; see runs[0].not_proposed for each analyser's reason".into(), &runs, &applied, &notes));
                };
                best.cmd.clone().apply(&mut scene).map_err(|e| fail(format!("applying '{}' failed: {}: {}", best.id, e.code, e.message), &runs, &applied, &notes))?;
                applied.push(json!({ "id": best.id, "label": best.label, "confidence": best.confidence, "warnings": best.warnings }));
                let target = current.mesh;
                if scene.mesh(target).is_some_and(|m| m.skin.is_none()) {
                    current = Self::run_suite(&scene, Some(target), &kinds, suggestion)?;
                    runs.push(suite_value(&current));
                    if let Some(w) = current.proposals.iter().find(|p| p.kind == ProposalKind::Weights).cloned() {
                        w.cmd.clone().apply(&mut scene).map_err(|e| fail(format!("applying '{}' failed: {}: {}", w.id, e.code, e.message), &runs, &applied, &notes))?;
                        applied.push(json!({ "id": w.id, "label": w.label, "confidence": w.confidence, "warnings": w.warnings }));
                    } else {
                        notes.push("no weights were proposed after the skeleton; the mesh is not skinned".into());
                    }
                }
            }
        }
        let export = self.export(a, &scene, &output)?;
        let s = summary(&scene);
        let ids: Vec<&str> = applied.iter().filter_map(|v| v["id"].as_str()).collect();
        let bones: usize = scene.skeletons.iter().map(|k| k.bones.len()).sum();
        let text = format!(
            "Rigged {} -> {}: applied {}; {} skeleton(s), {} bone(s), {} skinned mesh(es). Export report ok: {}.",
            input.display(),
            output.display(),
            ids.join(", "),
            scene.skeletons.len(),
            bones,
            s["skinned_meshes"],
            export["fidelity"]["ok"]
        );
        Ok((text, detailed(json!({ "applied": applied, "merge_notes": notes, "scene": s, "export": export, "runs": runs, "import": import }), full)))
    }

    fn animate(&self, a: &Args) -> Outcome {
        use bw_rig_engine::motion::{MotionSettings, TestMotion};
        let input = self.input(a, "input")?;
        let output = self.output(a)?;
        let motions: Vec<TestMotion> = a
            .list("motions")?
            .unwrap_or_default()
            .iter()
            .map(|m| TestMotion::from_id(m).filter(|t| *t != TestMotion::RestCheck).ok_or_else(|| ToolFailure::new(format!("unknown motion '{m}' (known: {})", MOTION_IDS.join(", ")))))
            .collect::<Result<_, _>>()?;
        let loops = match a.num("loops", 1.0, 100.0)? {
            Some(l) if l.fract() != 0.0 => return Err(ToolFailure::new("'loops' must be a whole number")),
            Some(l) => l as u32,
            None => 1,
        };
        let bake = bw_rig_engine::BakeSettings { fps: a.num("fps", 1.0, 240.0)?.unwrap_or(30.0), loops, name: a.str_opt("clip_name")?.unwrap_or_default().to_string() };
        let settings = MotionSettings { speed: a.num("speed", 0.05, 20.0)?.unwrap_or(1.0), amplitude: a.num("amplitude", 0.0, 4.0)?.unwrap_or(1.0), ..Default::default() };
        a.options("export_options")?;
        a.str_opt("exporter")?;
        a.flag("force")?;
        self.profile(a)?;
        let (mut scene, import) = self.import(a, &input)?;
        let baked = bw_rig_engine::animate_scene(&mut scene, &motions, &settings, &bake).map_err(|e| ToolFailure::new(format!("cannot animate {}: {e}", input.display())))?;
        let export = self.export(a, &scene, &output)?;
        let clips: Vec<Value> = baked
            .iter()
            .map(|b| json!({ "name": b.clip.name, "channels": b.clip.channels.len(), "keys": b.keys, "duration_seconds": b.duration, "notes": b.notes }))
            .collect();
        let dropped: Vec<&str> = export["fidelity"]["report"]["entries"]
            .as_array()
            .map(|e| e.iter().filter_map(|x| x["code"].as_str()).filter(|c| c.contains("ANIM")).collect())
            .unwrap_or_default();
        let names: Vec<String> = baked.iter().map(|b| format!("{} ({:.2} s, {} channels)", b.clip.name, b.duration, b.clip.channels.len())).collect();
        let warn = if dropped.is_empty() { String::new() } else { format!(" The export report mentions animation: {}.", dropped.join(", ")) };
        let text = format!("Animated {} -> {}: {}. Export report ok: {}.{warn}", input.display(), output.display(), names.join(", "), export["fidelity"]["ok"]);
        Ok((text, json!({ "clips": clips, "scene": summary(&scene), "export": export, "import": import })))
    }

    fn retarget(&self, a: &Args) -> Outcome {
        use bw_core::retarget as rt;
        let input = self.input(a, "input")?;
        let motion = self.input(a, "motion")?;
        let output = self.output(a)?;
        let options = match a.map.get("options") {
            None | Some(Value::Null) => Value::Null,
            Some(v @ Value::Object(_)) => v.clone(),
            Some(_) => return Err(ToolFailure::new("'options' must be a JSON object")),
        };
        let req = rt::request_from_json(&options).map_err(|e| ToolFailure::new(e.to_string()))?;
        let resample = a.num("resample_fps", 1.0, 240.0)?;
        a.options("export_options")?;
        a.str_opt("exporter")?;
        a.flag("force")?;
        self.profile(a)?;
        let (mut scene, import) = self.import(a, &input)?;
        let (source, motion_report, motion_plugin) = if is_project(&motion) {
            let (s, r) = bw_project::load(&motion).map_err(|e| ToolFailure::new(format!("cannot open project {}: {e}", motion.display())))?;
            (s, r, PROJECT_FORMAT_ID.to_string())
        } else {
            match self.registry.import(&motion, OpOptions::default()) {
                Ok(o) => (o.scene, o.report, o.plugin_id),
                Err(e) => return Err(ToolFailure::with(format!("import of {} failed: {e}", motion.display()), json!({ "report": error_report(&e).map(report_json) }))),
            }
        };
        let motion_import = json!({ "path": motion, "plugin": motion_plugin, "fidelity": report_json(&motion_report) });
        if motion_report.has_errors() {
            return Err(ToolFailure::with(format!("import of {} reported errors", motion.display()), json!({ "motion_import": motion_import })));
        }
        let plan = rt::plan_request(&source, &scene, &req).map_err(|e| ToolFailure::with(format!("cannot retarget: {e}"), json!({ "report": report_json(&rt::error_report(rt::OPERATION, &e)), "motion_import": motion_import })))?;
        plan.cmd.clone().apply(&mut scene).map_err(|e| ToolFailure::new(format!("cannot store the clip: {}", e.message)))?;
        let mut resampled = Value::Null;
        if let Some(fps) = resample {
            let names: Vec<String> = scene.animations.iter().map(|c| c.name.clone()).collect();
            let mut reports = Vec::new();
            for n in names {
                let p = rt::plan_resample(&scene, Some(&n), fps).map_err(|e| ToolFailure::new(format!("cannot resample clip '{n}': {e}")))?;
                p.cmd.clone().apply(&mut scene).map_err(|e| ToolFailure::new(format!("cannot store clip '{n}': {}", e.message)))?;
                reports.push(json!({ "clip": n, "keys": p.keys, "fidelity": report_json(&p.report) }));
            }
            resampled = Value::Array(reports);
        }
        let export = self.export(a, &scene, &output)?;
        let r = &plan.result;
        let unmapped = if r.unmapped_targets.is_empty() { String::new() } else { format!(" {} target bone(s) unmapped (rest pose).", r.unmapped_targets.len()) };
        let text = format!(
            "Retargeted clip '{}' from {} onto {} -> {}: {} of {} bones mapped, {} keys, root scale {:.3}.{unmapped} Export report ok: {}.",
            plan.clip_name,
            motion.display(),
            input.display(),
            output.display(),
            r.map.mapped(),
            r.map.entries.len(),
            r.keys,
            r.root_scale,
            export["fidelity"]["ok"]
        );
        Ok((text, json!({ "retarget": rt::result_json(&plan), "fidelity": report_json(&plan.report), "resample": resampled, "scene": summary(&scene), "export": export, "import": import, "motion_import": motion_import })))
    }

    fn convert(&self, a: &Args) -> Outcome {        let input = self.input(a, "input")?;
        let output = self.output(a)?;
        self.profile(a)?;
        let (scene, import) = self.import(a, &input)?;
        let export = self.export(a, &scene, &output)?;
        let changes = &export["profile"]["changes"];
        let via = match export["profile"]["name"].as_str() {
            Some(n) => format!(
                " with profile '{n}' ({} bone(s) removed, {} renamed, {} vertex(es) trimmed)",
                changes["removed_bones"].as_array().map_or(0, Vec::len),
                changes["renamed"].as_array().map_or(0, Vec::len),
                changes["trimmed_vertices"]
            ),
            None => String::new(),
        };
        let text = format!("Converted {} -> {}{via} (export report ok: {}).", input.display(), output.display(), export["fidelity"]["ok"]);
        Ok((text, json!({ "import": import, "export": export })))
    }

    fn round_trip(&self, a: &Args) -> Outcome {
        let path = self.input(a, "path")?;
        let ext = a.str("extension")?.trim_start_matches('.');
        if ext.is_empty() || ext.len() > 16 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(ToolFailure::new(format!("'{ext}' is not a file extension")));
        }
        let full = a.full()?;
        let (scene, import) = self.import(a, &path)?;
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = std::env::temp_dir().join(format!("{}-{}-{n}.{ext}", crate::SERVER_NAME, std::process::id()));
        let opt = bw_roundtrip::DiffOptions::default();
        let rt = if is_project(&temp) {
            bw_project::save(&scene, &temp).and_then(|()| bw_project::load(&temp)).map_err(|e| e.to_string()).map(|(back, report)| bw_roundtrip::RoundTrip {
                file: temp.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
                exporter: PROJECT_FORMAT_ID.into(),
                importer: PROJECT_FORMAT_ID.into(),
                export: FidelityReport::new("export", PROJECT_FORMAT_ID),
                import: report,
                differences: bw_roundtrip::diff_scenes(&scene, &back, &opt),
            })
        } else {
            bw_roundtrip::round_trip(&self.registry, &scene, &temp, &opt).map_err(|e| e.to_string())
        };
        let _ = std::fs::remove_file(&temp);
        let rt = rt.map_err(|e| ToolFailure::new(format!("round trip via .{ext} failed: {e}")))?;
        let mut v = rt.to_json();
        let mut omitted = Vec::new();
        if !full {
            // `groups` summarise every difference; the raw list can be
            // tens of megabytes for a large skinned mesh.
            if let Some(Value::Array(d)) = v.get_mut("differences")
                && d.len() > SUMMARY_LIST_LIMIT
            {
                omitted.push(json!({ "path": "$.round_trip.differences", "kept": SUMMARY_LIST_LIMIT, "total": d.len() }));
                d.truncate(SUMMARY_LIST_LIMIT);
            }
        }
        let text = format!(
            "Round trip {} via .{ext}: {} difference group(s), lossless: {}, silent loss: {}.",
            path.display(),
            v["groups"].as_array().map(|g| g.len()).unwrap_or(0),
            v["lossless"],
            v["silent_loss"]
        );
        let mut data = json!({ "round_trip": v, "import": import });
        if !full {
            data["omitted"] = Value::Array(omitted);
        }
        Ok((text, data))
    }
}
