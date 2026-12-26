//! `--propose` / `--apply` (spec §11, M7): run the automation analysers on
//! the imported scene, print every proposal with its confidence, metrics,
//! evidence and warnings, and optionally apply chosen proposals (each one
//! undo step in the Studio; here simply applied in order) before exporting.
//!
//! After every `--apply` the analysers run again on the changed scene, so a
//! later `--apply` can name a proposal that only exists once an earlier one
//! is in place (`--apply rigid.parts --apply weights.auto`).
//!
//! `--suggest <file.json>` adds the `learned` analyser (ADR-0066): the file
//! is read once and given to every run, so `skeleton.learned` and, with
//! `--use-suggested-weights`, `weights.learned` can be applied like any other
//! proposal.
//!
//! `--suggester <plugin-id>` (ABI v4, ADR-0066 slice 2) gets the same JSON
//! from a suggester plugin instead, run in `bonewrite-worker` on the mesh
//! the analysers use; the intake is the same one `--suggest` goes through.

use bw_autorig::learned::{LearnedSettings, SuggestionInput};
use bw_autorig::suite::{SuiteOutput, analysed_mesh, propose_with};
use bw_autorig::{Limits, Proposal};
use bw_ir::{IrScene, MeshId};
use bw_plugin_host::{OpOptions, Registry};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;

/// Read the `--suggest` file (local only). `Ok(None)` without one.
pub fn read_suggestion(path: Option<&Path>, use_suggested_weights: bool) -> Result<Option<SuggestionInput>, String> {
    let Some(path) = path else { return Ok(None) };
    let settings = LearnedSettings { use_suggested_weights, ..LearnedSettings::default() };
    let json = bw_autorig::learned::read_file(path, settings.max_json_bytes).map_err(|e| format!("--suggest: {e}"))?;
    Ok(Some(SuggestionInput { json, settings }))
}

/// `--suggester`: run the plugin on the mesh the analysers will use and
/// return its suggestion with that mesh, plus the JSON record of the call
/// (plugin, mesh, report; the error when it failed). The suggestion text
/// itself is not recorded here: the intake reports what it made of it.
#[allow(clippy::type_complexity)]
pub fn run_suggester(
    reg: &Registry,
    scene: &IrScene,
    plugin_id: &str,
    options: Option<&str>,
    use_suggested_weights: bool,
    out: &mut dyn Write,
    text: bool,
) -> (Result<(SuggestionInput, MeshId), String>, Value) {
    let mesh = match analysed_mesh(scene, None) {
        Ok(m) => m,
        Err(e) => {
            let msg = format!("--suggester: {e}");
            return (Err(msg.clone()), json!({ "plugin": plugin_id, "ok": false, "error": msg }));
        }
    };
    let op = OpOptions { plugin_id: Some(plugin_id.to_string()), options_json: options.map(str::to_string), ..Default::default() };
    match reg.suggest(scene, mesh, op) {
        Ok(o) => {
            if text {
                let _ = write!(out, "{}", o.report.to_text());
            }
            let settings = LearnedSettings { use_suggested_weights, ..LearnedSettings::default() };
            let record = json!({ "plugin": o.plugin_id, "mesh": mesh, "ok": true, "bytes": o.json.len(), "report": o.report });
            (Ok((SuggestionInput { json: o.json, settings }, mesh)), record)
        }
        Err(e) => {
            let report = crate::error_report(&e).cloned();
            if text && let Some(r) = &report {
                let _ = write!(out, "{}", r.to_text());
            }
            let msg = format!("--suggester {plugin_id}: {e}");
            (Err(msg.clone()), json!({ "plugin": plugin_id, "mesh": mesh, "ok": false, "error": msg, "report": report }))
        }
    }
}

/// A proposal as JSON for reports: everything except the command (an
/// internal edit script, potentially large).
pub fn proposal_json(p: &Proposal) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut v {
        m.remove("cmd");
        m.insert("level".into(), json!(p.level().label()));
    }
    v
}

fn suite_json(o: &SuiteOutput) -> Value {
    json!({
        "mesh": o.mesh,
        "analysis": o.analysis,
        "proposals": o.proposals.iter().map(proposal_json).collect::<Vec<_>>(),
        "failures": o.failures.iter().map(|(k, why)| json!({ "analyser": k, "reason": why })).collect::<Vec<_>>(),
    })
}

fn print_suite(o: &SuiteOutput, out: &mut dyn Write) {
    if let Some(a) = &o.analysis {
        let _ = writeln!(out, "mesh {}: {} vertices ({} welded), {} triangles, {} island(s)", o.mesh, a.vertices, a.welded_vertices, a.triangles, a.islands);
        for q in &a.quality {
            let _ = writeln!(out, "  quality: {q}");
        }
    }
    for p in &o.proposals {
        let _ = writeln!(out, "proposal {}  {} {:.0}%  {}", p.id, p.level().label(), p.confidence * 100.0, p.label);
        for e in &p.evidence {
            let _ = writeln!(out, "  - {e}");
        }
        for w in &p.warnings {
            let _ = writeln!(out, "  ! {w}");
        }
    }
    for (k, why) in &o.failures {
        let _ = writeln!(out, "not proposed: {k}: {why}");
    }
}

/// Run the analysers in `kinds`, then apply `apply` in order. Returns the
/// JSON record (`{"runs": [...], "applied": [...]}`) and whether everything
/// asked for succeeded. `scene` holds every successfully applied proposal.
/// `mesh` is the mesh to analyse (`None` = the first with triangles); a
/// suggester's suggestion passes the mesh it ran on, so the intake refuses
/// a suggestion for another mesh.
#[allow(clippy::too_many_arguments)]
pub fn run_propose(
    scene: &mut IrScene,
    mesh: Option<MeshId>,
    kinds: &[&str],
    suggestion: Option<&SuggestionInput>,
    apply: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
    text: bool,
) -> (Value, bool) {
    let limits = Limits::default();
    let mut runs = Vec::new();
    let mut applied = Vec::new();
    let propose = |scene: &IrScene, mesh: Option<MeshId>, kinds: &[&str], limits: &Limits| propose_with(scene, mesh, kinds, suggestion, limits);
    let mut current = match propose(scene, mesh, kinds, &limits) {
        Ok(o) => o,
        Err(e) => {
            let _ = writeln!(err, "error: automation: {e}");
            return (json!({ "ok": false, "error": e.to_string(), "runs": [], "applied": [] }), false);
        }
    };
    if text {
        print_suite(&current, out);
    }
    runs.push(suite_json(&current));
    for (n, id) in apply.iter().enumerate() {
        let Some(p) = current.proposals.iter().find(|p| &p.id == id).cloned() else {
            let known: Vec<&str> = current.proposals.iter().map(|p| p.id.as_str()).collect();
            let msg = format!("no proposal '{id}' to apply (available: {})", if known.is_empty() { "none".to_string() } else { known.join(", ") });
            let _ = writeln!(err, "error: {msg}");
            return (json!({ "ok": false, "error": msg, "runs": runs, "applied": applied }), false);
        };
        let mut next = scene.clone();
        if let Err(e) = p.cmd.clone().apply(&mut next) {
            let msg = format!("applying '{id}' failed: {e}");
            let _ = writeln!(err, "error: {msg}");
            return (json!({ "ok": false, "error": msg, "runs": runs, "applied": applied }), false);
        }
        *scene = next;
        if text {
            let _ = writeln!(out, "applied {}: {}", p.id, p.label);
        }
        applied.push(json!({ "id": p.id, "label": p.label, "confidence": p.confidence }));
        if n + 1 < apply.len() {
            current = match propose(scene, mesh, kinds, &limits) {
                Ok(o) => o,
                Err(e) => {
                    let msg = format!("automation after '{id}': {e}");
                    let _ = writeln!(err, "error: {msg}");
                    return (json!({ "ok": false, "error": msg, "runs": runs, "applied": applied }), false);
                }
            };
            if text {
                print_suite(&current, out);
            }
            runs.push(suite_json(&current));
        }
    }
    (json!({ "ok": true, "runs": runs, "applied": applied }), true)
}
