//! Round-trip fidelity harness (M4, spec §10): IR → format → IR through the
//! plugin registry, compared with a tolerance-aware structural diff.
//!
//! Format-agnostic: the exporter and importer are whatever the registry
//! selects for the output path, so a new adapter is covered by registering
//! it. The result is data (a [`RoundTrip`]) with deterministic text and JSON
//! renderings; nothing here panics on a difference.

mod diff;
pub use diff::{DiffGroup, DiffKind, DiffOptions, Difference, canonical, diff_scenes, pattern, summarize};

use bw_core::{Category, FidelityReport};
use bw_ir::IrScene;
use bw_plugin_host::{HostError, OpOptions, Registry};
use serde::Serialize;
use std::fmt::Write as _;
use std::path::Path;

/// The outcome of one export + re-import.
#[derive(Debug, Clone, Serialize)]
pub struct RoundTrip {
    /// Output file name (no directory, so results are machine-independent).
    pub file: String,
    pub exporter: String,
    pub importer: String,
    pub export: FidelityReport,
    pub import: FidelityReport,
    pub differences: Vec<Difference>,
}

impl RoundTrip {
    pub fn is_lossless(&self) -> bool {
        self.differences.is_empty()
    }

    /// Entries that admit a change to the data (anything but `Read`).
    pub fn declared_changes(&self) -> usize {
        [&self.export, &self.import].iter().map(|r| r.entries.iter().filter(|e| e.category != Category::Read).count()).sum()
    }

    /// Data changed and neither report says anything was converted,
    /// approximated or dropped — the "silent data loss" the spec forbids.
    pub fn is_silent_loss(&self) -> bool {
        !self.is_lossless() && self.declared_changes() == 0
    }

    pub fn groups(&self) -> Vec<DiffGroup> {
        summarize(&self.differences)
    }

    /// Short, deterministic text: verdict, report counts, one line per group.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let verdict = if self.is_lossless() {
            "lossless".to_string()
        } else if self.is_silent_loss() {
            format!("SILENT LOSS ({} difference(s), nothing reported)", self.differences.len())
        } else {
            format!("{} difference(s)", self.differences.len())
        };
        let _ = writeln!(s, "round trip via {} ({} -> {}): {verdict}", self.file, self.exporter, self.importer);
        for r in [&self.export, &self.import] {
            let _ = writeln!(s, "  {}: {}", r.operation, counts(r));
        }
        for g in self.groups() {
            let delta = g.max_delta.map(|d| format!(" max delta {d:.6e}")).unwrap_or_default();
            let _ = writeln!(s, "  {:?} {} x{}{delta} (e.g. {}: {} -> {})", g.kind, g.pattern, g.count, g.first.path, short(&g.first.left), short(&g.first.right));
        }
        s
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["lossless"] = self.is_lossless().into();
        v["silent_loss"] = self.is_silent_loss().into();
        v["groups"] = serde_json::to_value(self.groups()).unwrap_or_default();
        v
    }
}

/// Codes per non-Read category, e.g. `Dropped: FBX_ANIMATION_DROPPED; Converted: A, B`.
fn counts(r: &FidelityReport) -> String {
    let cats = [Category::Converted, Category::Approximated, Category::Dropped, Category::Warning, Category::Error];
    let parts: Vec<String> = cats
        .iter()
        .filter_map(|&c| {
            let mut codes: Vec<&str> = r.entries.iter().filter(|e| e.category == c).map(|e| e.code.as_str()).collect();
            codes.dedup();
            (!codes.is_empty()).then(|| format!("{c:?}: {}", codes.join(", ")))
        })
        .collect();
    if parts.is_empty() { "nothing converted, approximated or dropped".into() } else { parts.join("; ") }
}

/// Rounds every float to 9 significant digits, so a summary does not depend on
/// last-bit differences between platform maths libraries.
fn rounded(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or_default();
            let r: f64 = format!("{f:.8e}").parse().unwrap_or(f);
            serde_json::Number::from_f64(r).map(Value::Number).unwrap_or_else(|| v.clone())
        }
        Value::Array(a) => Value::Array(a.iter().map(rounded).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), rounded(x))).collect()),
        _ => v.clone(),
    }
}

/// A value for one text line: floats rounded, long ones cut.
fn short(v: &serde_json::Value) -> String {
    let s = rounded(v).to_string();
    if s.chars().count() <= 60 { s } else { format!("{}...", s.chars().take(57).collect::<String>()) }
}

/// Exports `scene` to `out` (format chosen by the registry from the path),
/// imports the file back and diffs it against `scene`.
pub fn round_trip(reg: &Registry, scene: &IrScene, out: &Path, opt: &DiffOptions) -> Result<RoundTrip, HostError> {
    let e = reg.export(scene, out, OpOptions::default())?;
    let i = reg.import(out, OpOptions::default())?;
    Ok(RoundTrip {
        file: out.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
        exporter: e.plugin_id,
        importer: i.plugin_id,
        differences: diff_scenes(scene, &i.scene, opt),
        export: e.report,
        import: i.report,
    })
}

#[cfg(test)]
mod tests;
