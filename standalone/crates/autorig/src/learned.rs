//! Learned auto-rigging intake (spec §11.3 Stage C; ADR-0066 slice 1,
//! "bring your own model").
//!
//! Bonewrite ships no model, no ML runtime and downloads nothing. The user
//! runs an external rigger under its own licence and hands Bonewrite its
//! output as a `bonewrite.suggestion/1` JSON document (`docs/SUGGESTION_JSON.md`).
//! [`intake`] turns it into an ordinary, editable [`Proposal`]:
//!
//! 1. **Parse** with JSON paths in every error. A non-finite number
//!    (`NaN`, `Infinity`, which some JSON writers emit) is reported at its
//!    path. Unknown fields are kept out of the rig but listed as warnings,
//!    never dropped silently.
//! 2. **Validate**: finite numbers, 1..=`max_suggested_joints` joints,
//!    parents in range and forming a forest (no cycles).
//! 3. **Quantise** positions to 1e-6 of the mesh's bounding-box diagonal, so
//!    the same JSON gives byte-identical commands on every machine.
//! 4. **Build** one bone per joint with [`crate::skeleton::build_new_skeleton`]:
//!    head at the joint, tail at the child with the largest subtree (ties:
//!    lowest index), a leaf continues its parent's direction for half the
//!    parent bone (at least 1 % of the diagonal), a lone root points up
//!    (5 %). A joint at its parent's position (zero-length bone) is merged
//!    into the parent. Names are sanitised and made unique with `_N`.
//! 5. **Measure** with Bonewrite's own metrics; the model's confidence is
//!    recorded as `learned.model_confidence` and never used:
//!    `0.4·joints_inside + 0.2·coverage + 0.15·pairing + 0.15·clean + 0.1·bone_length_sanity`.
//!    `pairing` counts only when a symmetry plane is known (given, or
//!    detected with at least medium confidence and not ambiguous); without
//!    one the other weights are rescaled to sum to 1.
//!
//! Weights are a separate proposal applied after the skeleton, as for every
//! other skeleton: by default the classic solver's `weights.auto`. With
//! [`LearnedSettings::use_suggested_weights`] the suite proposes
//! `weights.learned` once the suggested skeleton is in the scene; weights
//! that fail [`bw_skinning::check_skin`] or leave more than 1 % of the
//! vertices empty are dropped with [`WEIGHTS_REJECTED`] and the classic
//! weights stay the proposal.
//!
//! The provenance (tool, model, hash, declared licence) is listed in the
//! proposal's evidence and stored on every root bone of the created
//! skeleton as the plugin property [`PROVENANCE_KEY`], so it survives save
//! and is named in export reports.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};

use bw_core::Cmd;
use bw_ir::{BoneRole, BoneSide, Influence, IrScene, MeshId, SkeletonId};
use bw_math::{IDENTITY, Vec3, add, dot, length, mat4_transform_point, normalize, scale, sub};
use bw_skinning::check_skin;
use bw_skinning::ops;
use bw_skinning::spatial::closest_on_segment;
use bw_skinning::validate::{StressSettings, collapse_hotspots};
use serde_json::{Map, Value, json};

use crate::proposal::{AutoError, Confidence, Limits, Metric, Preview, PreviewBone, PreviewPlane, Proposal, ProposalKind};
use crate::skeleton::{Geo, PlannedBone, Volume, build_new_skeleton, diagonal};
use crate::symmetry::{SymmetryOptions, detect_symmetry, spread_sample};

/// The only schema this build reads.
pub const SCHEMA: &str = "bonewrite.suggestion/1";
/// Analyser name in [`crate::suite::SuiteOutput::failures`].
pub const ANALYSER: &str = "learned";
/// Id of the skeleton proposal.
pub const PROPOSAL_ID: &str = "skeleton.learned";
/// Id of the suggested-weights proposal.
pub const WEIGHTS_ID: &str = "weights.learned";
/// Semantic tag of every created bone.
pub const TAG: &str = "autorig:learned";
/// Plugin property on the root bones of a created skeleton.
pub const PROVENANCE_KEY: &str = "learned:provenance";
/// Warning code when suggested weights are dropped for the classic solver.
pub const WEIGHTS_REJECTED: &str = "LEARNED_WEIGHTS_REJECTED";
/// Always the first warning of a learned proposal.
pub const DISCLAIMER: &str = "Bonewrite did not produce or verify this model; its licence and training data are your responsibility";

/// Vertices sampled for the coverage measure.
const COVERAGE_SAMPLES: usize = 20_000;
/// A vertex farther than this share of the diagonal from its nearest bone
/// is not covered (its own part has no bone).
const REACH: f64 = 0.15;
/// Positions are rounded to this share of the bounding-box diagonal.
const QUANTUM: f64 = 1e-6;
/// A joint this close to its parent (share of the diagonal) is merged.
const MERGE_EPS: f64 = 1e-5;
/// Longest kept name, in characters.
const MAX_NAME_CHARS: usize = 64;
/// Joints listed in one warning.
const LIST_CAP: usize = 8;

/// Tunables of [`intake`].
#[derive(Debug, Clone, PartialEq)]
pub struct LearnedSettings {
    /// Most joints accepted.
    pub max_suggested_joints: usize,
    /// Largest JSON document accepted, in bytes.
    pub max_json_bytes: usize,
    /// Propose the suggestion's own weights (`weights.learned`) instead of
    /// only the classic solver's.
    pub use_suggested_weights: bool,
    /// Influence limit for suggested weights.
    pub max_influences: usize,
    /// Suggested weights below this are pruned.
    pub prune_below: f32,
    /// Symmetry plane for the pairing measure; `None`: detected.
    pub plane: Option<PreviewPlane>,
    /// Name of the created skeleton.
    pub skeleton_name: String,
}

impl Default for LearnedSettings {
    fn default() -> Self {
        Self {
            max_suggested_joints: 512,
            max_json_bytes: 64 << 20,
            use_suggested_weights: false,
            max_influences: 4,
            prune_below: 0.01,
            plane: None,
            skeleton_name: "Learned skeleton".to_string(),
        }
    }
}

/// A suggestion document and how to use it (the suite's `learned` input).
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionInput {
    pub json: String,
    pub settings: LearnedSettings,
}

/// Which mesh the suggestion is for.
#[derive(Debug, Clone, PartialEq)]
pub enum MeshRef {
    Id(MeshId),
    Name(String),
}

/// Coordinate space of the joint positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// Scene (world) space.
    World,
    /// The mesh's own vertex space; the first node showing the mesh places it.
    Mesh,
}

/// One suggested joint.
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestedJoint {
    pub name: Option<String>,
    pub position: Vec3,
    pub parent: Option<usize>,
    /// The model's own confidence (recorded, never used).
    pub confidence: Option<f64>,
}

/// One sparse weight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SuggestedWeight {
    pub vertex: u32,
    pub joint: usize,
    pub w: f64,
}

/// What the external tool declared about itself, verbatim.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Provenance {
    pub tool: String,
    pub tool_version: Option<String>,
    pub model: Option<String>,
    pub model_sha256: Option<String>,
    pub model_licence: Option<String>,
    pub runtime: Option<String>,
    /// Free-form settings of the run, kept as given.
    pub settings: Option<Value>,
}

/// A parsed and validated suggestion.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub mesh: MeshRef,
    pub space: Space,
    pub units_per_meter: f64,
    pub joints: Vec<SuggestedJoint>,
    /// Parent-first joint order (input order when it already is).
    pub order: Vec<usize>,
    /// `None`: no weights; `Some(Err)`: present but malformed (why, with
    /// the JSON path). Malformed weights never reject the skeleton.
    pub weights: Option<Result<Vec<SuggestedWeight>, String>>,
    pub provenance: Provenance,
    /// Unknown fields and other non-fatal findings.
    pub warnings: Vec<String>,
    /// FNV-1a 64 of the canonical (key-sorted, compact) document, hex.
    pub fingerprint: String,
}

impl Suggestion {
    /// Mean of the joints' own confidences, if any joint has one.
    pub fn model_confidence(&self) -> Option<f64> {
        let c: Vec<f64> = self.joints.iter().filter_map(|j| j.confidence).collect();
        if c.is_empty() { None } else { Some(c.iter().sum::<f64>() / c.len() as f64) }
    }
}

/// Read a suggestion file (local only): at most `max_bytes`, UTF-8 text.
/// The error names the file and why.
pub fn read_file(path: &std::path::Path, max_bytes: usize) -> Result<String, String> {
    let len = std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.len();
    if len > max_bytes as u64 {
        return Err(format!("{} is {len} bytes, more than the limit of {max_bytes} bytes", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))
}

// ------------------------------------------------------------------ parse

fn bad(path: &str, msg: impl std::fmt::Display) -> AutoError {
    AutoError::Unsuitable(format!("{path}: {msg}"))
}

/// Prefix of the string a non-finite token is replaced with (see
/// [`mark_non_finite`]); starts with U+0000, which no real string holds.
const NON_FINITE: &str = "\u{0}bonewrite:non-finite:";

/// Replace bare `NaN`, `Infinity` and `-Infinity` tokens outside strings
/// with marker strings, so they parse and can be reported at their path.
/// `None` when there is no such token.
fn mark_non_finite(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len() + 64);
    let mut in_string = false;
    let mut changed = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if in_string {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        let prev_ok = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        let token = ["-Infinity", "Infinity", "NaN"].into_iter().find(|t| b[i..].starts_with(t.as_bytes()));
        if let Some(t) = token.filter(|t| prev_ok && !b.get(i + t.len()).is_some_and(|n| n.is_ascii_alphanumeric() || *n == b'_')) {
            out.extend_from_slice(format!("\"\\u0000bonewrite:non-finite:{t}\"").as_bytes());
            i += t.len();
            changed = true;
            continue;
        }
        out.push(c);
        i += 1;
    }
    if changed { String::from_utf8(out).ok() } else { None }
}

fn number(v: &Value, path: &str) -> Result<f64, AutoError> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| bad(path, "not a finite number")),
        Value::String(s) if s.starts_with(NON_FINITE) => Err(bad(path, format!("not a finite number ({})", &s[NON_FINITE.len()..]))),
        _ => Err(bad(path, "expected a number")),
    }
}

fn whole(v: &Value, path: &str) -> Result<u64, AutoError> {
    match v {
        Value::Number(n) => n.as_u64().ok_or_else(|| bad(path, "expected a non-negative whole number")),
        Value::String(s) if s.starts_with(NON_FINITE) => Err(bad(path, format!("not a finite number ({})", &s[NON_FINITE.len()..]))),
        _ => Err(bad(path, "expected a non-negative whole number")),
    }
}

fn opt_string(m: &Map<String, Value>, key: &str, path: &str) -> Result<Option<String>, AutoError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.starts_with(NON_FINITE) => Err(bad(&format!("{path}.{key}"), "expected a string")),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(bad(&format!("{path}.{key}"), "expected a string")),
    }
}

fn object<'a>(v: &'a Value, path: &str) -> Result<&'a Map<String, Value>, AutoError> {
    v.as_object().ok_or_else(|| bad(path, "expected an object"))
}

fn unknown_fields(m: &Map<String, Value>, known: &[&str], path: &str, warnings: &mut Vec<String>) {
    for k in m.keys().filter(|k| !known.contains(&k.as_str())) {
        warnings.push(format!("{path}.{k}: unknown field ignored (not part of {SCHEMA})"));
    }
}

fn fnv1a64(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Parent-first order: Kahn's algorithm taking the lowest ready index, so
/// an input that is already parent-first keeps its order. A cycle is
/// reported at the lowest joint on it.
fn parent_first(joints: &[SuggestedJoint]) -> Result<Vec<usize>, AutoError> {
    let n = joints.len();
    let mut children = vec![Vec::new(); n];
    let mut heap = BinaryHeap::new();
    for (i, j) in joints.iter().enumerate() {
        match j.parent {
            Some(p) => children[p].push(i),
            None => heap.push(Reverse(i)),
        }
    }
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse(i)) = heap.pop() {
        order.push(i);
        for &c in &children[i] {
            heap.push(Reverse(c));
        }
    }
    if order.len() == n {
        return Ok(order);
    }
    let mut placed = vec![false; n];
    for &i in &order {
        placed[i] = true;
    }
    let start = (0..n).find(|&i| !placed[i]).unwrap_or(0);
    // Walk up from `start` until a joint repeats: that joint is on a cycle.
    let mut seen = vec![false; n];
    let mut k = start;
    while !seen[k] {
        seen[k] = true;
        k = joints[k].parent.unwrap_or(k);
    }
    let mut cycle = vec![k];
    let mut c = joints[k].parent.unwrap_or(k);
    while c != k && cycle.len() <= n {
        cycle.push(c);
        c = joints[c].parent.unwrap_or(k);
    }
    let low = *cycle.iter().min().unwrap_or(&k);
    let shown: Vec<String> = cycle.iter().take(LIST_CAP).map(usize::to_string).collect();
    let more = if cycle.len() > LIST_CAP { " → …" } else { "" };
    Err(bad(&format!("$.joints[{low}].parent"), format!("parent cycle through joints {} → {}{more}", shown.join(" → "), cycle[0])))
}

/// Parse and validate a `bonewrite.suggestion/1` document. Errors are
/// [`AutoError::Unsuitable`] whose message starts with the JSON path.
pub fn parse(text: &str, settings: &LearnedSettings) -> Result<Suggestion, AutoError> {
    if text.len() > settings.max_json_bytes {
        return Err(bad("$", format!("the document is {} bytes, more than the limit of {} bytes", text.len(), settings.max_json_bytes)));
    }
    let root: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => match mark_non_finite(text).and_then(|t| serde_json::from_str(&t).ok()) {
            Some(v) => v,
            None => return Err(bad("$", format!("not valid JSON ({e})"))),
        },
    };
    let m = object(&root, "$")?;
    let mut warnings = Vec::new();
    match m.get("schema") {
        None => return Err(bad("$.schema", format!("missing (expected \"{SCHEMA}\")"))),
        Some(Value::String(s)) if s == SCHEMA => {}
        Some(Value::String(s)) => {
            return Err(bad("$.schema", format!("unknown schema '{}' (this Bonewrite reads {SCHEMA})", s.chars().take(MAX_NAME_CHARS).collect::<String>())));
        }
        Some(_) => return Err(bad("$.schema", format!("expected the string \"{SCHEMA}\""))),
    }
    unknown_fields(m, &["schema", "mesh", "space", "units_per_meter", "joints", "weights", "provenance"], "$", &mut warnings);
    let mesh = match m.get("mesh") {
        None | Some(Value::Null) => return Err(bad("$.mesh", "missing (a mesh id or name)")),
        Some(Value::String(s)) if !s.starts_with(NON_FINITE) => MeshRef::Name(s.clone()),
        Some(v @ Value::Number(_)) => MeshRef::Id(u32::try_from(whole(v, "$.mesh")?).map_err(|_| bad("$.mesh", "mesh id out of range"))?),
        Some(_) => return Err(bad("$.mesh", "expected a mesh id (number) or name (string)")),
    };
    let space = match m.get("space").and_then(Value::as_str) {
        Some("world") => Space::World,
        Some("mesh") => Space::Mesh,
        Some(other) => return Err(bad("$.space", format!("must be \"world\" or \"mesh\", got '{}'", other.chars().take(MAX_NAME_CHARS).collect::<String>()))),
        None => return Err(bad("$.space", "missing (\"world\" or \"mesh\")")),
    };
    let units_per_meter = match m.get("units_per_meter") {
        None | Some(Value::Null) => 1.0,
        Some(v) => {
            let u = number(v, "$.units_per_meter")?;
            if u <= 0.0 {
                return Err(bad("$.units_per_meter", "must be greater than 0"));
            }
            u
        }
    };
    let list = match m.get("joints") {
        Some(Value::Array(a)) => a,
        Some(_) => return Err(bad("$.joints", "expected an array")),
        None => return Err(bad("$.joints", "missing")),
    };
    if list.is_empty() {
        return Err(bad("$.joints", "no joints (at least 1 is needed)"));
    }
    if list.len() > settings.max_suggested_joints {
        return Err(bad("$.joints", format!("{} joints exceed the limit of {}", list.len(), settings.max_suggested_joints)));
    }
    let n = list.len();
    let mut joints = Vec::with_capacity(n);
    for (i, jv) in list.iter().enumerate() {
        let path = format!("$.joints[{i}]");
        let jm = object(jv, &path)?;
        unknown_fields(jm, &["name", "position", "parent", "confidence"], &path, &mut warnings);
        let position = match jm.get("position") {
            Some(Value::Array(p)) if p.len() == 3 => {
                let mut out = [0.0; 3];
                for (k, c) in p.iter().enumerate() {
                    out[k] = number(c, &format!("{path}.position[{k}]"))?;
                }
                out
            }
            Some(_) => return Err(bad(&format!("{path}.position"), "expected [x, y, z]")),
            None => return Err(bad(&format!("{path}.position"), "missing")),
        };
        let parent = match jm.get("parent") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let p = whole(v, &format!("{path}.parent"))?;
                if p >= n as u64 {
                    return Err(bad(&format!("{path}.parent"), format!("index {p} is out of range (the suggestion has {n} joints)")));
                }
                Some(p as usize)
            }
        };
        let confidence = match jm.get("confidence") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let c = number(v, &format!("{path}.confidence"))?;
                if !(0.0..=1.0).contains(&c) {
                    return Err(bad(&format!("{path}.confidence"), "must be between 0 and 1"));
                }
                Some(c)
            }
        };
        let name = opt_string(jm, "name", &path)?;
        joints.push(SuggestedJoint { name, position, parent, confidence });
    }
    let order = parent_first(&joints)?;
    let weights = match m.get("weights") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_weights(v, n, &mut warnings)),
    };
    let provenance = match m.get("provenance") {
        None | Some(Value::Null) => return Err(bad("$.provenance", "missing (at least {\"tool\": \"...\"})")),
        Some(v) => {
            let pm = object(v, "$.provenance")?;
            unknown_fields(pm, &["tool", "tool_version", "model", "model_sha256", "model_licence", "runtime", "settings"], "$.provenance", &mut warnings);
            let tool = opt_string(pm, "tool", "$.provenance")?
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| bad("$.provenance.tool", "missing (the name of the tool that produced the suggestion)"))?;
            Provenance {
                tool,
                tool_version: opt_string(pm, "tool_version", "$.provenance")?,
                model: opt_string(pm, "model", "$.provenance")?,
                model_sha256: opt_string(pm, "model_sha256", "$.provenance")?,
                model_licence: opt_string(pm, "model_licence", "$.provenance")?,
                runtime: opt_string(pm, "runtime", "$.provenance")?,
                settings: pm.get("settings").filter(|v| !v.is_null()).cloned(),
            }
        }
    };
    // serde_json maps are sorted: the canonical text ignores key order and
    // whitespace.
    let fingerprint = fnv1a64(&serde_json::to_string(&root).unwrap_or_default());
    Ok(Suggestion { mesh, space, units_per_meter, joints, order, weights, provenance, warnings, fingerprint })
}

fn parse_weights(v: &Value, joints: usize, warnings: &mut Vec<String>) -> Result<Vec<SuggestedWeight>, String> {
    let list = v.as_array().ok_or_else(|| "$.weights: expected an array".to_string())?;
    let mut out = Vec::with_capacity(list.len());
    let mut unknown = BTreeSet::new();
    for (i, e) in list.iter().enumerate() {
        let path = format!("$.weights[{i}]");
        let m = e.as_object().ok_or_else(|| format!("{path}: expected an object"))?;
        for k in m.keys().filter(|k| !["vertex", "joint", "w"].contains(&k.as_str())) {
            unknown.insert(k.clone());
        }
        let get = |k: &str| m.get(k).ok_or_else(|| format!("{path}.{k}: missing"));
        let vertex = whole(get("vertex")?, &format!("{path}.vertex")).map_err(|e| e.to_string())?;
        let vertex = u32::try_from(vertex).map_err(|_| format!("{path}.vertex: index out of range"))?;
        let joint = whole(get("joint")?, &format!("{path}.joint")).map_err(|e| e.to_string())?;
        if joint >= joints as u64 {
            return Err(format!("{path}.joint: index {joint} is out of range (the suggestion has {joints} joints)"));
        }
        let w = number(get("w")?, &format!("{path}.w")).map_err(|e| e.to_string())?;
        out.push(SuggestedWeight { vertex, joint: joint as usize, w });
    }
    for k in unknown {
        warnings.push(format!("$.weights[*].{k}: unknown field ignored (not part of {SCHEMA})"));
    }
    Ok(out)
}

// ---------------------------------------------------------------- convert

/// A suggestion placed on a mesh: the bone plan and the joint → bone map.
#[derive(Debug, Clone, PartialEq)]
struct Converted {
    mesh: MeshId,
    mesh_name: String,
    vertex_count: usize,
    diag: f64,
    plan: Vec<PlannedBone>,
    /// Suggested joint → plan bone (a merged joint maps to its parent's).
    joint_bone: Vec<usize>,
    /// Joints merged into their parent (zero-length bones).
    merged: Vec<usize>,
    warnings: Vec<String>,
}

fn resolve_mesh(scene: &IrScene, r: &MeshRef, wanted: Option<MeshId>) -> Result<MeshId, AutoError> {
    let ok = |id: MeshId| scene.mesh(id).is_some_and(|m| m.indices.len() >= 3 && !m.positions.is_empty());
    let id = match r {
        MeshRef::Id(id) if ok(*id) => *id,
        MeshRef::Id(id) => return Err(bad("$.mesh", format!("no mesh with triangles has id {id}"))),
        MeshRef::Name(n) => {
            let hits: Vec<MeshId> = scene.meshes.iter().filter(|m| &m.name == n).map(|m| m.id).collect();
            match hits.as_slice() {
                [one] if ok(*one) => *one,
                [_] => return Err(bad("$.mesh", format!("mesh '{n}' has no triangles"))),
                [] => {
                    let names: Vec<&str> = scene.meshes.iter().take(LIST_CAP).map(|m| m.name.as_str()).collect();
                    return Err(bad(
                        "$.mesh",
                        format!("no mesh is named '{n}' (meshes: {})", if names.is_empty() { "none".to_string() } else { names.join(", ") }),
                    ));
                }
                _ => return Err(bad("$.mesh", format!("{} meshes are named '{n}'; give the mesh id instead", hits.len()))),
            }
        }
    };
    if let Some(w) = wanted.filter(|w| *w != id) {
        let name = |i: MeshId| scene.mesh(i).map_or(String::new(), |m| m.name.clone());
        return Err(bad("$.mesh", format!("the suggestion is for mesh '{}' (id {id}), but mesh '{}' (id {w}) is being analysed", name(id), name(w))));
    }
    Ok(id)
}

fn sanitise_name(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_control() { '_' } else { c }).collect();
    cleaned.trim().chars().take(MAX_NAME_CHARS).collect()
}

fn quantise(v: Vec3, q: f64) -> Vec3 {
    [(v[0] / q).round() * q, (v[1] / q).round() * q, (v[2] / q).round() * q]
}

fn listed(names: &[String]) -> String {
    let mut s = names.iter().take(LIST_CAP).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > LIST_CAP {
        s.push_str(", …");
    }
    s
}

fn convert(scene: &IrScene, mesh: Option<MeshId>, s: &Suggestion, limits: &Limits) -> Result<(Converted, Geo), AutoError> {
    let mesh = resolve_mesh(scene, &s.mesh, mesh)?;
    let geo = Geo::from_scene(scene, mesh)?;
    limits.vertices(geo.positions.len())?;
    let diag = diagonal(geo.positions.iter().copied());
    if !(diag.is_finite() && diag > 0.0) {
        return Err(AutoError::Unsuitable(format!("mesh {mesh} has no extent; cannot place a suggestion on it")));
    }
    let q = QUANTUM * diag;
    let world = match s.space {
        Space::World => IDENTITY,
        Space::Mesh => scene.nodes.iter().find(|n| n.mesh == Some(mesh)).map_or(IDENTITY, |n| bw_core::ops::node_world(scene, n.id)),
    };
    let mut pos = Vec::with_capacity(s.joints.len());
    for (i, j) in s.joints.iter().enumerate() {
        let p = quantise(mat4_transform_point(&world, scale(j.position, 1.0 / s.units_per_meter)), q);
        if !p.iter().all(|v| v.is_finite()) {
            return Err(bad(&format!("$.joints[{i}].position"), "out of the representable range after unit and space conversion"));
        }
        pos.push(p);
    }
    let n = s.joints.len();
    // Merge zero-length bones: a joint at its (kept) parent's position.
    let mut owner = vec![usize::MAX; n];
    let mut eff_parent: Vec<Option<usize>> = vec![None; n];
    let mut kept = Vec::new();
    let mut merged = Vec::new();
    for &j in &s.order {
        match s.joints[j].parent {
            Some(p) if length(sub(pos[j], pos[owner[p]])) <= MERGE_EPS * diag => {
                owner[j] = owner[p];
                merged.push(j);
            }
            p => {
                owner[j] = j;
                eff_parent[j] = p.map(|p| owner[p]);
                kept.push(j);
            }
        }
    }
    let mut pidx = vec![usize::MAX; n];
    for (k, &j) in kept.iter().enumerate() {
        pidx[j] = k;
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &j in &kept {
        if let Some(p) = eff_parent[j] {
            children[p].push(j);
        }
    }
    let mut size = vec![1usize; n];
    for &j in kept.iter().rev() {
        if let Some(p) = eff_parent[j] {
            size[p] += size[j];
        }
    }
    // Names: sanitised, then unique with `_N`.
    let mut used = BTreeSet::new();
    let mut renamed = Vec::new();
    let mut cleaned = 0usize;
    let mut plan = Vec::with_capacity(kept.len());
    for &j in &kept {
        let given = s.joints[j].name.as_deref().unwrap_or("");
        let clean = sanitise_name(given);
        if !given.is_empty() && clean != given {
            cleaned += 1;
        }
        let base = if clean.is_empty() { format!("joint_{j:03}") } else { clean };
        let mut name = base.clone();
        let mut k = 2;
        while used.contains(&name) {
            name = format!("{base}_{k}");
            k += 1;
        }
        if name != base {
            renamed.push(format!("'{base}' → '{name}'"));
        }
        used.insert(name.clone());
        let head = pos[j];
        let tail = match children[j].iter().copied().max_by(|a, b| size[*a].cmp(&size[*b]).then(b.cmp(a))) {
            Some(c) => pos[c],
            None => match eff_parent[j] {
                Some(p) => {
                    let d = sub(head, pos[p]);
                    let dir = normalize(d).unwrap_or([0.0, 1.0, 0.0]);
                    add(head, scale(dir, (0.5 * length(d)).max(0.01 * diag)))
                }
                None => add(head, [0.0, 0.05 * diag, 0.0]),
            },
        };
        let parent = eff_parent[j].map(|p| pidx[p]);
        plan.push(PlannedBone {
            name,
            head,
            tail,
            parent,
            role: if parent.is_none() { BoneRole::Root } else { BoneRole::Free },
            side: BoneSide::None,
            tags: vec![TAG.to_string()],
            partner: None,
        });
    }
    let joint_bone: Vec<usize> = (0..n).map(|j| pidx[owner[j]]).collect();
    let mut warnings = Vec::new();
    if !merged.is_empty() {
        let names: Vec<String> = merged.iter().map(|&j| s.joints[j].name.clone().unwrap_or_else(|| format!("joint {j}"))).collect();
        warnings.push(format!("{} joint(s) at their parent's position (zero-length bones) merged into the parent: {}", merged.len(), listed(&names)));
    }
    if cleaned > 0 {
        warnings.push(format!("{cleaned} joint name(s) had control characters, surrounding spaces or more than {MAX_NAME_CHARS} characters and were cleaned"));
    }
    if !renamed.is_empty() {
        warnings.push(format!("{} duplicate joint name(s) made unique with _N suffixes: {}", renamed.len(), listed(&renamed)));
    }
    let m = scene.mesh(mesh).ok_or(AutoError::NoMesh)?;
    Ok((Converted { mesh, mesh_name: m.name.clone(), vertex_count: m.positions.len(), diag, plan, joint_bone, merged, warnings }, geo))
}

// ---------------------------------------------------------------- measure

struct Measures {
    inside: f64,
    coverage: f64,
    pairing: Option<f64>,
    clean: f64,
    sanity: f64,
    open: bool,
    roots_ok: bool,
    bounds_ok: bool,
}

impl Measures {
    fn confidence(&self) -> f64 {
        let mut c = 0.4 * self.inside + 0.2 * self.coverage + 0.15 * self.clean + 0.1 * self.sanity;
        let mut total = 0.85;
        if let Some(p) = self.pairing {
            c += 0.15 * p;
            total += 0.15;
        }
        (c / total).clamp(0.0, 1.0)
    }
}

fn known_plane(scene: &IrScene, mesh: MeshId, settings: &LearnedSettings, limits: &Limits) -> Result<Option<PreviewPlane>, AutoError> {
    if settings.plane.is_some() {
        return Ok(settings.plane);
    }
    match detect_symmetry(scene, Some(&[mesh][..]), &SymmetryOptions::default(), limits) {
        Ok(r) if r.confidence >= Confidence::MEDIUM && !r.ambiguous => Ok(Some(r.plane)),
        Err(AutoError::Cancelled) => Err(AutoError::Cancelled),
        _ => Ok(None),
    }
}

fn measure(scene: &IrScene, c: &Converted, geo: &Geo, settings: &LearnedSettings, limits: &Limits) -> Result<Measures, AutoError> {
    let volume = Volume::new(geo);
    limits.check()?;
    let joints: Vec<Vec3> = c.plan.iter().map(|b| b.head).collect();
    let inside = volume.inside_ratio(&joints);
    // Coverage: sampled vertices whose nearest bone runs through the body:
    // its midpoint is inside the volume and, unless it is a leaf (whose tail
    // Bonewrite made up), so is its tail joint.
    let mut has_child = vec![false; c.plan.len()];
    for b in &c.plan {
        if let Some(p) = b.parent {
            has_child[p] = true;
        }
    }
    let sound: Vec<bool> =
        c.plan.iter().zip(&has_child).map(|(b, &inner)| volume.inside(scale(add(b.head, b.tail), 0.5)) && (!inner || volume.inside(b.tail))).collect();
    let all: Vec<u32> = (0..geo.positions.len() as u32).filter(|&v| geo.positions[v as usize].iter().all(|x| x.is_finite())).collect();
    let sample = spread_sample(&all, COVERAGE_SAMPLES);
    let mut nearest_of = Vec::with_capacity(sample.len());
    let mut covered = 0usize;
    for (k, &v) in sample.iter().enumerate() {
        if k % 1024 == 0 {
            limits.check()?;
        }
        let p = geo.positions[v as usize];
        let mut best = (f64::INFINITY, 0usize);
        for (bi, b) in c.plan.iter().enumerate() {
            let (q, _) = closest_on_segment(p, b.head, b.tail);
            let d = length(sub(p, q));
            if d < best.0 {
                best = (d, bi);
            }
        }
        nearest_of.push(best.1);
        if sound[best.1] && best.0 <= REACH * c.diag {
            covered += 1;
        }
    }
    let coverage = if sample.is_empty() { 0.0 } else { covered as f64 / sample.len() as f64 };
    // Symmetry pairing, when a plane is known.
    let plane = known_plane(scene, c.mesh, settings, limits)?;
    let pairing = plane.map(|pl| {
        let tol = 0.03 * c.diag;
        let paired = joints
            .iter()
            .filter(|p| {
                let d = dot(pl.normal, **p) - pl.offset;
                if d.abs() <= tol {
                    return true;
                }
                let m = sub(**p, scale(pl.normal, 2.0 * d));
                joints.iter().any(|o| length(sub(*o, m)) <= tol)
            })
            .count();
        paired as f64 / joints.len().max(1) as f64
    });
    // Clean: at most one root per mesh island, and no joint outside the
    // bounding box (1 % margin).
    let topo = geo.topology();
    let mut root_islands = BTreeSet::new();
    let mut roots_ok = true;
    for b in c.plan.iter().filter(|b| b.parent.is_none()) {
        let near = sample
            .iter()
            .copied()
            .min_by(|a, z| length(sub(geo.positions[*a as usize], b.head)).total_cmp(&length(sub(geo.positions[*z as usize], b.head))).then(a.cmp(z)));
        if let Some(v) = near {
            let island = topo.weld.get(v as usize).and_then(|w| topo.island.get(*w as usize)).copied().unwrap_or(u32::MAX);
            if !root_islands.insert(island) {
                roots_ok = false;
            }
        }
    }
    let (lo, hi) = bw_skinning::topology::bounds(geo.positions.iter().copied().filter(|p| p.iter().all(|v| v.is_finite())));
    let margin = 0.01 * c.diag;
    let bounds_ok = joints.iter().all(|p| (0..3).all(|k| p[k] >= lo[k] - margin && p[k] <= hi[k] + margin));
    let clean = if roots_ok && bounds_ok { 1.0 } else { 0.0 };
    let sane = c
        .plan
        .iter()
        .filter(|b| {
            let l = length(sub(b.tail, b.head));
            l >= 0.005 * c.diag && l <= 0.75 * c.diag
        })
        .count();
    let sanity = sane as f64 / c.plan.len().max(1) as f64;
    Ok(Measures { inside, coverage, pairing, clean, sanity, open: volume.open, roots_ok, bounds_ok })
}

// --------------------------------------------------------------- proposal

fn provenance_value(s: &Suggestion) -> Value {
    let p = &s.provenance;
    let mut m = Map::new();
    m.insert("schema".into(), json!(SCHEMA));
    m.insert("fingerprint".into(), json!(s.fingerprint));
    m.insert("tool".into(), json!(p.tool));
    for (k, v) in [
        ("tool_version", &p.tool_version),
        ("model", &p.model),
        ("model_sha256", &p.model_sha256),
        ("model_licence", &p.model_licence),
        ("runtime", &p.runtime),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), json!(v));
        }
    }
    if let Some(v) = &p.settings {
        m.insert("settings".into(), v.clone());
    }
    Value::Object(m)
}

fn provenance_evidence(s: &Suggestion) -> Vec<String> {
    let p = &s.provenance;
    let mut e = vec![format!("tool: {}", p.tool)];
    let opt = |v: &Option<String>| v.clone().unwrap_or_else(|| "not stated".to_string());
    if p.tool_version.is_some() {
        e.push(format!("tool version: {}", opt(&p.tool_version)));
    }
    e.push(format!("model: {}", opt(&p.model)));
    e.push(format!("model sha256: {}", opt(&p.model_sha256)));
    e.push(format!("model licence (as declared by the tool): {}", opt(&p.model_licence)));
    if p.runtime.is_some() {
        e.push(format!("runtime: {}", opt(&p.runtime)));
    }
    if let Some(v) = &p.settings {
        e.push(format!("settings: {}", serde_json::to_string(v).unwrap_or_default()));
    }
    e
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s.to_string() }
}

/// Pre-check of suggested weights that needs only the mesh: why they will
/// be rejected, if they will.
fn weights_precheck(s: &Suggestion, vertex_count: usize) -> Option<String> {
    match &s.weights {
        None => Some("the suggestion has no weights".to_string()),
        Some(Err(e)) => Some(e.clone()),
        Some(Ok(w)) => w.iter().enumerate().find(|(_, e)| e.vertex as usize >= vertex_count).map(|(i, e)| {
            format!("$.weights[{i}].vertex: index {} is out of range; the weights are for a different mesh (this one has {vertex_count} vertices)", e.vertex)
        }),
    }
}

fn skeleton_proposal(scene: &IrScene, s: &Suggestion, c: &Converted, geo: &Geo, settings: &LearnedSettings, limits: &Limits) -> Result<Proposal, AutoError> {
    let (cmds, _, ids) = build_new_skeleton(scene, &settings.skeleton_name, &c.plan)?;
    let provenance = provenance_value(s);
    let roots: BTreeSet<u32> = c.plan.iter().zip(&ids).filter(|(b, _)| b.parent.is_none()).map(|(_, id)| *id).collect();
    let cmds: Vec<Cmd> = cmds
        .into_iter()
        .map(|mut cmd| {
            if let Cmd::AddBone { bone, .. } = &mut cmd
                && roots.contains(&bone.id)
            {
                bone.extensions.insert(PROVENANCE_KEY.to_string(), provenance.clone());
            }
            cmd
        })
        .collect();
    limits.check()?;
    let m = measure(scene, c, geo, settings, limits)?;
    let confidence = m.confidence();
    let mut metrics = vec![
        Metric::new("learned.joints_inside", m.inside, "", "share of joints inside the mesh volume (ray parity)"),
        Metric::new(
            "learned.coverage",
            m.coverage,
            "",
            "share of sampled vertices whose nearest bone runs through the body (midpoint and, for a non-leaf bone, tail joint inside)",
        ),
    ];
    if let Some(p) = m.pairing {
        metrics.push(Metric::new("learned.symmetry_pairing", p, "", "share of joints on the symmetry plane or with a mirrored partner"));
    }
    metrics.extend([
        Metric::new("learned.clean", m.clean, "", "1 when every mesh island has at most one root and no joint is outside the bounding box"),
        Metric::new("learned.bone_length_sanity", m.sanity, "", "share of bones between 0.5 % and 75 % of the bounding-box diagonal"),
        Metric::new("learned.joints", s.joints.len() as f64, "", "joints in the suggestion"),
        Metric::new("learned.merged_joints", c.merged.len() as f64, "", "joints merged into their parent (zero-length bones)"),
        Metric::new("learned.bones", c.plan.len() as f64, "", "bones proposed"),
    ]);
    if let Some(mc) = s.model_confidence() {
        metrics.push(Metric::new("learned.model_confidence", mc, "", "the model's own mean confidence; recorded, never used for ranking"));
    }
    let mut evidence = provenance_evidence(s);
    evidence.push(format!(
        "{} joint(s) read from {SCHEMA} ({} space) for mesh '{}'",
        s.joints.len(),
        if s.space == Space::World { "world" } else { "mesh" },
        c.mesh_name
    ));
    evidence.push(format!(
        "confidence measured by Bonewrite (joints inside, coverage, {}clean, bone lengths); the model's own score is not used",
        if m.pairing.is_some() { "symmetry pairing, " } else { "" }
    ));
    let mut warnings = vec![DISCLAIMER.to_string()];
    if m.inside < 0.8 {
        warnings.push(format!("{:.0}% of the joints are outside the mesh (joints_inside); check them before applying", 100.0 * (1.0 - m.inside)));
    }
    if m.open {
        warnings.push("the mesh is not closed: the inside-volume measures are approximate".to_string());
    }
    if !m.roots_ok {
        warnings.push("more than one root bone sits on the same mesh island".to_string());
    }
    if !m.bounds_ok {
        warnings.push("some joints are outside the mesh's bounding box".to_string());
    }
    warnings.extend(s.warnings.iter().cloned());
    warnings.extend(c.warnings.iter().cloned());
    match (&s.weights, settings.use_suggested_weights) {
        (None, _) => evidence.push("no suggested weights; the classic solver's weights (weights.auto) are proposed after the skeleton is applied".to_string()),
        (Some(_), false) => evidence.push("the suggestion carries weights; they are not used unless suggested weights are switched on".to_string()),
        (Some(_), true) => match weights_precheck(s, c.vertex_count) {
            Some(why) => {
                warnings.push(format!("{WEIGHTS_REJECTED}: {why}; the classic solver's weights (weights.auto) are proposed after the skeleton is applied"))
            }
            None => evidence.push(format!("suggested weights are checked and proposed as {WEIGHTS_ID} after the skeleton is applied")),
        },
    }
    let preview = Preview {
        bones: c.plan.iter().map(|b| PreviewBone { name: b.name.clone(), head: b.head, tail: b.tail, parent: b.parent }).collect(),
        ..Preview::default()
    };
    Ok(Proposal {
        id: PROPOSAL_ID.to_string(),
        kind: ProposalKind::Skeleton,
        label: format!("Suggested skeleton from {} ({} bones)", short(&s.provenance.tool, 40), c.plan.len()),
        confidence,
        metrics,
        evidence,
        warnings,
        preview,
        cmd: Cmd::Batch { label: "autorig:learned_skeleton".to_string(), cmds },
    })
}

/// Parse `json`, validate it and propose it as a new skeleton on `mesh`
/// (`None`: the mesh the suggestion names). One undo step; see the module
/// docs for the rules and the confidence formula.
pub fn intake(scene: &IrScene, mesh: Option<MeshId>, json: &str, settings: &LearnedSettings, limits: &Limits) -> Result<Proposal, AutoError> {
    let s = parse(json, settings)?;
    limits.check()?;
    let (c, geo) = convert(scene, mesh, &s, limits)?;
    skeleton_proposal(scene, &s, &c, &geo, settings, limits)
}

/// The skeleton created from the suggestion with `fingerprint`, if the
/// scene has one (its root bone carries [`PROVENANCE_KEY`]).
pub fn applied_skeleton(scene: &IrScene, fingerprint: &str) -> Option<SkeletonId> {
    scene
        .skeletons
        .iter()
        .find(|sk| {
            sk.bones
                .iter()
                .any(|b| b.parent_index < 0 && b.extensions.get(PROVENANCE_KEY).and_then(|v| v.get("fingerprint")).and_then(Value::as_str) == Some(fingerprint))
        })
        .map(|sk| sk.id)
}

fn weights_proposal(
    scene: &IrScene,
    s: &Suggestion,
    c: &Converted,
    sk_id: SkeletonId,
    settings: &LearnedSettings,
    limits: &Limits,
) -> Result<Result<Proposal, String>, AutoError> {
    if let Some(why) = weights_precheck(s, c.vertex_count) {
        return Ok(Err(why));
    }
    let Some(Ok(entries)) = &s.weights else { return Ok(Err("the suggestion has no weights".to_string())) };
    let Some(sk) = scene.skeleton(sk_id) else { return Ok(Err("the suggested skeleton is no longer in the scene".to_string())) };
    let bone_of: Vec<Option<usize>> = c.plan.iter().map(|b| sk.bones.iter().position(|x| x.name == b.name)).collect();
    if sk.bones.len() != c.plan.len() || bone_of.iter().any(Option::is_none) {
        return Ok(Err(format!("skeleton '{}' was edited after it was applied, so the suggested weights no longer match its bones", sk.name)));
    }
    limits.check()?;
    let n = c.vertex_count;
    let nb = sk.bones.len();
    let mut weights: Vec<Vec<Influence>> = vec![Vec::new(); n];
    for e in entries {
        let Some(bone) = bone_of[c.joint_bone[e.joint]] else { continue };
        let w = e.w.clamp(0.0, 1.0) as f32;
        if w <= 0.0 {
            continue;
        }
        let list = &mut weights[e.vertex as usize];
        match list.iter_mut().find(|i| i.bone_index as usize == bone) {
            Some(i) => i.weight += w,
            None => list.push(Influence { bone_index: bone as u32, weight: w }),
        }
    }
    for list in &mut weights {
        list.sort_by_key(|i| i.bone_index);
    }
    ops::normalize(&mut weights, None, &[], nb);
    ops::limit(&mut weights, settings.max_influences, None, &[], nb);
    ops::prune(&mut weights, settings.prune_below, None, &[], nb);
    ops::normalize(&mut weights, None, &[], nb);
    let check = check_skin(&weights, n, sk, settings.max_influences);
    let hard = usize::from(check.count_mismatch) + check.negative.len() + check.non_finite.len() + check.bad_bone_index.len() + check.non_normalized.len();
    if hard > 0 {
        return Ok(Err(format!("check_skin reports {hard} hard error(s) in the suggested weights")));
    }
    let empty = check.unweighted.len();
    if empty * 100 > n {
        return Ok(Err(format!("{empty} of {n} vertices have no suggested weight (more than 1 %)")));
    }
    let plan = match bw_skinning::plan_bind(scene, c.mesh, sk_id) {
        Ok(p) => p,
        Err(e) => return Ok(Err(format!("cannot bind: {e}"))),
    };
    let hotspots = collapse_hotspots(sk, &plan.positions, &plan.indices, &weights, StressSettings::default());
    let coverage = 1.0 - empty as f64 / n.max(1) as f64;
    let confidence = (coverage * (1.0 - hotspots.len() as f64 / n.max(1) as f64)).clamp(0.0, 1.0);
    let max_influences = check.max_influences;
    let cmd = match plan.finish(weights) {
        Ok(c) => c,
        Err(e) => return Ok(Err(format!("cannot finish the bind: {e}"))),
    };
    let metrics = vec![
        Metric::new("weights.coverage", coverage, "", "vertices with at least one weight"),
        Metric::new("weights.max_influences", max_influences as f64, "", "largest influence count over vertices"),
        Metric::new("weights.check_errors", (hard + empty) as f64, "", "hard check_skin problems"),
        Metric::new("weights.hotspot_vertices", hotspots.len() as f64, "", "vertices collapsed by a ±90° bone test pose"),
        Metric::new("learned.weight_entries", entries.len() as f64, "", "sparse weights in the suggestion"),
    ];
    let mut evidence = provenance_evidence(s);
    evidence.push(format!(
        "{} suggested weight(s) clamped to 0..1, limited to {} influences, pruned below {}, normalised",
        entries.len(),
        settings.max_influences,
        settings.prune_below
    ));
    evidence.push(format!("check_skin: no hard errors, {empty} unweighted vertex(es), {} hotspot vertex(es)", hotspots.len()));
    let mut warnings = vec![DISCLAIMER.to_string()];
    if empty > 0 {
        warnings.push(format!("{empty} vertex(es) have no weight; fill them with the weight tools"));
    }
    if !hotspots.is_empty() {
        warnings.push(format!("{} vertex(es) collapse under a ±90° test pose; the weights may need smoothing", hotspots.len()));
    }
    let bones: Vec<PreviewBone> = sk
        .bones
        .iter()
        .zip(sk.world_bind_matrices())
        .map(|(b, w)| PreviewBone {
            name: b.name.clone(),
            head: [w[12], w[13], w[14]],
            tail: bw_core::rig_tools::tail_of(&w, b.length),
            parent: usize::try_from(b.parent_index).ok(),
        })
        .collect();
    Ok(Ok(Proposal {
        id: WEIGHTS_ID.to_string(),
        kind: ProposalKind::Weights,
        label: format!("Suggested weights from {} ({nb} bones)", short(&s.provenance.tool, 40)),
        confidence,
        metrics,
        evidence,
        warnings,
        preview: Preview { bones, ..Preview::default() },
        cmd,
    }))
}

/// What the `learned` analyser produced in one suite run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LearnedRun {
    /// `skeleton.learned`, or `weights.learned` once the skeleton is applied.
    pub proposals: Vec<Proposal>,
    /// Why nothing (or only weights) was proposed.
    pub failure: Option<String>,
    /// [`WEIGHTS_REJECTED`] warning for the classic weights proposal.
    pub weights_rejected: Option<String>,
}

/// The suite's `learned` analyser: [`intake`] while the suggestion is not
/// applied; once it is, `weights.learned` when suggested weights are on.
/// Only [`AutoError::Cancelled`] is returned as an error; every other
/// problem is [`LearnedRun::failure`].
pub fn run(scene: &IrScene, mesh: Option<MeshId>, input: &SuggestionInput, limits: &Limits) -> Result<LearnedRun, AutoError> {
    let fail = |e: AutoError| -> Result<LearnedRun, AutoError> {
        match e {
            AutoError::Cancelled => Err(AutoError::Cancelled),
            e => Ok(LearnedRun { failure: Some(e.to_string()), ..LearnedRun::default() }),
        }
    };
    let s = match parse(&input.json, &input.settings) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    let (c, geo) = match convert(scene, mesh, &s, limits) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    let Some(sk_id) = applied_skeleton(scene, &s.fingerprint) else {
        return match skeleton_proposal(scene, &s, &c, &geo, &input.settings, limits) {
            Ok(p) => Ok(LearnedRun { proposals: vec![p], ..LearnedRun::default() }),
            Err(e) => fail(e),
        };
    };
    let name = scene.skeleton(sk_id).map_or(String::new(), |k| k.name.clone());
    let mut out = LearnedRun { failure: Some(format!("this suggestion is already applied as skeleton '{name}'")), ..LearnedRun::default() };
    if input.settings.use_suggested_weights && s.weights.is_some() {
        match weights_proposal(scene, &s, &c, sk_id, &input.settings, limits)? {
            Ok(p) => out.proposals.push(p),
            Err(why) => {
                let w = format!("{WEIGHTS_REJECTED}: {why}; the classic solver's weights are proposed instead");
                out.failure = Some(format!("{}; {w}", out.failure.unwrap_or_default()));
                out.weights_rejected = Some(w);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{TriMesh, scene_of};

    fn doc(joints: Value) -> String {
        json!({ "schema": SCHEMA, "mesh": 1, "space": "world", "joints": joints, "provenance": { "tool": "unit-test" } }).to_string()
    }

    fn msg(e: AutoError) -> String {
        match e {
            AutoError::Unsuitable(m) => m,
            other => panic!("expected Unsuitable, got {other:?}"),
        }
    }

    fn tube() -> IrScene {
        scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.2, 9, 12)])
    }

    #[test]
    fn non_finite_tokens_are_marked_outside_strings_only() {
        let t = r#"{"a": NaN, "b": "NaN \" Infinity", "c": [-Infinity, Infinity], "NaNo": 1}"#;
        let m = mark_non_finite(t).unwrap();
        let v: Value = serde_json::from_str(&m).unwrap();
        assert!(v["a"].as_str().unwrap().starts_with(NON_FINITE));
        assert_eq!(v["b"], "NaN \" Infinity");
        assert!(v["c"][0].as_str().unwrap().ends_with("-Infinity"));
        assert_eq!(v["NaNo"], 1);
        assert!(mark_non_finite(r#"{"a": 1}"#).is_none());
    }

    #[test]
    fn parent_first_keeps_ordered_input_and_sorts_the_rest() {
        let j = |p: Option<usize>| SuggestedJoint { name: None, position: [0.0; 3], parent: p, confidence: None };
        assert_eq!(parent_first(&[j(None), j(Some(0)), j(Some(0)), j(Some(1))]).unwrap(), [0, 1, 2, 3]);
        assert_eq!(parent_first(&[j(Some(2)), j(None), j(Some(1))]).unwrap(), [1, 2, 0]);
        let e = msg(parent_first(&[j(None), j(Some(2)), j(Some(1))]).unwrap_err());
        assert!(e.starts_with("$.joints[1].parent: parent cycle"), "{e}");
        let e = msg(parent_first(&[j(Some(0))]).unwrap_err());
        assert!(e.starts_with("$.joints[0].parent: parent cycle"), "{e}");
    }

    #[test]
    fn a_chain_becomes_one_bone_per_joint_with_provenance_on_the_root() {
        let s = tube();
        let j = json!([{ "name": "base", "position": [0.0, 0.1, 0.0], "parent": null }, { "name": "mid", "position": [0.0, 1.0, 0.0], "parent": 0 }, { "name": "tip", "position": [0.0, 1.9, 0.0], "parent": 1 }]);
        let p = intake(&s, None, &doc(j), &LearnedSettings::default(), &Limits::default()).unwrap();
        assert_eq!((p.id.as_str(), p.kind), (PROPOSAL_ID, ProposalKind::Skeleton));
        assert_eq!(p.preview.bones.len(), 3);
        assert_eq!(p.warnings[0], DISCLAIMER);
        assert!(p.metric("learned.model_confidence").is_none());
        let mut t = s.clone();
        let inverse = p.cmd.clone().apply(&mut t).unwrap();
        let sk = &t.skeletons[0];
        assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["base", "mid", "tip"]);
        assert!(sk.bones[0].extensions[PROVENANCE_KEY]["tool"] == "unit-test");
        assert!(sk.bones.iter().all(|b| b.semantic_tags == [TAG]));
        assert!(applied_skeleton(&t, sk.bones[0].extensions[PROVENANCE_KEY]["fingerprint"].as_str().unwrap()).is_some());
        inverse.apply(&mut t).unwrap();
        assert_eq!(t, s);
    }

    #[test]
    fn zero_length_bones_merge_and_out_of_order_parents_are_sorted() {
        let s = tube();
        let j = json!([{ "name": "tip", "position": [0.0, 1.9, 0.0], "parent": 2 }, { "name": "base", "position": [0.0, 0.1, 0.0] }, { "name": "mid", "position": [0.0, 1.0, 0.0], "parent": 1 }, { "name": "dup", "position": [0.0, 1.0, 0.0], "parent": 2 }]);
        let p = intake(&s, Some(1), &doc(j), &LearnedSettings::default(), &Limits::default()).unwrap();
        assert_eq!(p.preview.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["base", "mid", "tip"]);
        assert_eq!(p.metric("learned.merged_joints"), Some(1.0));
        assert!(p.warnings.iter().any(|w| w.contains("merged into the parent: dup")), "{:?}", p.warnings);
    }

    #[test]
    fn mesh_reference_and_space_are_resolved() {
        let mut s = tube();
        s.meshes[0].name = "body".into();
        let base = json!({ "schema": SCHEMA, "space": "mesh", "units_per_meter": 100.0, "joints": [{ "position": [0.0, 10.0, 0.0] }, { "position": [0.0, 150.0, 0.0], "parent": 0 }], "provenance": { "tool": "t" } });
        let mut d = base.clone();
        d["mesh"] = json!("body");
        let p = intake(&s, None, &d.to_string(), &LearnedSettings::default(), &Limits::default()).unwrap();
        assert!((p.preview.bones[0].head[1] - 0.1).abs() < 1e-6 && (p.preview.bones[0].tail[1] - 1.5).abs() < 1e-6, "{:?}", p.preview.bones[0]);
        assert_eq!(p.preview.bones[0].name, "joint_000");
        d["mesh"] = json!("nope");
        assert!(
            msg(intake(&s, None, &d.to_string(), &LearnedSettings::default(), &Limits::default()).unwrap_err()).starts_with("$.mesh: no mesh is named 'nope'")
        );
        d["mesh"] = json!(1);
        assert!(
            msg(intake(&s, Some(7), &d.to_string(), &LearnedSettings::default(), &Limits::default()).unwrap_err())
                .starts_with("$.mesh: the suggestion is for mesh 'body'")
        );
    }
}
