//! Plugin conformance suite (M6-C, ADR-0028).
//!
//! [`run`] takes a plugin package directory (spec §9.5 layout: `plugin.toml`
//! plus `bin/<platform>/` or data files), loads it into a [`Registry`] and
//! runs a fixed list of checks. Each check is one [`Check`] with a stable
//! id, a [`Status`] and human-readable details:
//!
//! | id | what it checks |
//! |----|----------------|
//! | `manifest` | `plugin.toml` parses and validates, and the library for this platform exists |
//! | `load` | the host loads the package (ABI, id, kinds, duplicates) |
//! | `options.import` / `options.export` | the options schema accepts `{}` and fills in its defaults |
//! | `import:<sample>` | every sample imports with no `Error` report entry |
//! | `golden:<sample>` | the scene and report codes equal `<sample>.expected.json` (`BW_BLESS=1` rewrites them) |
//! | `determinism:<sample>` | importing twice gives identical scenes and reports, and exporting twice gives identical bytes |
//! | `roundtrip:<sample>` | export → re-import changes nothing the reports do not declare (no silent loss) |
//! | `robust.truncated:<sample>`, `robust.empty`, `robust.random` | broken input fails cleanly: no panic, no hang, and failures carry a report entry |
//! | `robust.export_empty` | exporting an empty scene fails or succeeds cleanly |
//! | `cancel.import` / `cancel.export` | a set cancel flag ends the operation as cancelled |
//! | `options.suggest` | a suggester's options schema is a JSON object schema (`{}` may be refused: suggesters may need options) |
//! | `suggest:<name>.suggest.json` | the suggester runs with the sample's options (relative `[suggester] path_options` resolved against the samples) on a fixed column mesh (IR id 7, handle 0) with no `Error` entry |
//! | `intake:<name>.suggest.json` | the autorig intake (the only suggestion parser) accepts the text |
//! | `golden:<name>.suggest.json` / `determinism:<name>.suggest.json` | the suggestion and report codes equal the golden; two runs are identical |
//! | `cancel.suggest` | a set cancel flag ends the suggestion as cancelled |
//! | `templates` / `templates:<file>` | every template of a template pack loads, generates with default parameters and validates |
//!
//! A suggester (ABI v4) loads only where the registry allows it: through
//! the worker loader (`bonewrite plugin test`), or in-process when the
//! caller called [`Registry::allow_in_process_suggesters`].
//!
//! The suite never panics on a broken plugin: problems become `Fail` checks.
//! It cannot contain a plugin that loops forever without polling the cancel
//! flag, or one that aborts the process, because a native library runs
//! in-process. The out-of-process worker tier (ADR-0029) or the WASM tier
//! (ADR-0027) is the containment for that. The time budget does mark a slow operation as failed.
//!
//! Reports are deterministic: no timings, temporary paths are replaced by
//! `<work>`, the package path by `<pkg>` and the samples path by `<samples>`.

mod checks;

use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

pub use bw_plugin_host::Registry;
pub use checks::run;

/// Format tag of a golden file.
pub const GOLDEN_FORMAT: &str = "bonewrite.conformance.expected/1";

/// The outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    /// Not applicable to this package, or a prerequisite failed.
    Skip(String),
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Skip(_) => "SKIP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Stable id, e.g. `golden:arm_chain.bvh`.
    pub id: String,
    pub status: Status,
    /// What was found, one line each (first line = summary).
    pub details: Vec<String>,
}

impl Check {
    pub fn pass(id: impl Into<String>, details: Vec<String>) -> Self {
        Self { id: id.into(), status: Status::Pass, details }
    }
    pub fn fail(id: impl Into<String>, details: Vec<String>) -> Self {
        Self { id: id.into(), status: Status::Fail, details }
    }
    pub fn skip(id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { id: id.into(), status: Status::Skip(reason.into()), details: Vec::new() }
    }
}

/// Settings for [`run`].
#[derive(Debug, Clone)]
pub struct ConformanceOptions {
    /// Rewrite every golden file from the current output (and pass).
    pub bless: bool,
    /// Sample files; default `<package>/samples`.
    pub samples_dir: Option<PathBuf>,
    /// Parent of the scratch directory; default the system temp dir. The
    /// scratch directory is created per run and removed afterwards.
    pub work_dir: Option<PathBuf>,
    /// Longest time one import or export may take. When it runs out, the
    /// cancel flag is set and the check fails.
    pub time_budget: Duration,
    /// Approve the capabilities the manifest declares before loading (a
    /// conformance run is a developer action on their own package). When
    /// false, the registry's existing trust decides.
    pub approve_declared_capabilities: bool,
    /// Seed of the random-bytes robustness input.
    pub seed: u64,
}

impl Default for ConformanceOptions {
    fn default() -> Self {
        Self { bless: false, samples_dir: None, work_dir: None, time_budget: Duration::from_secs(30), approve_declared_capabilities: true, seed: 0x5EED_B0E5 }
    }
}

impl ConformanceOptions {
    /// Defaults, with `bless` set when the environment variable `BW_BLESS`
    /// is `1` or `true`.
    pub fn from_env() -> Self {
        let bless = std::env::var("BW_BLESS").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Self { bless, ..Self::default() }
    }
}

/// Every check of one run, in a fixed order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceReport {
    /// Package directory name (not the full path: reports are machine-independent).
    pub package: String,
    pub plugin_id: Option<String>,
    pub plugin_version: Option<String>,
    /// `native`, `wasm`, `data`, ... once loaded.
    pub backend: Option<String>,
    pub checks: Vec<Check>,
}

impl ConformanceReport {
    pub fn count(&self, pick: fn(&Status) -> bool) -> usize {
        self.checks.iter().filter(|c| pick(&c.status)).count()
    }
    pub fn passed(&self) -> usize {
        self.count(|s| *s == Status::Pass)
    }
    pub fn failed(&self) -> usize {
        self.count(|s| *s == Status::Fail)
    }
    pub fn skipped(&self) -> usize {
        self.count(|s| matches!(s, Status::Skip(_)))
    }
    /// True when no check failed.
    pub fn is_pass(&self) -> bool {
        self.failed() == 0
    }
    /// Process exit status for a command wrapping the suite: 0 when every
    /// check passed or was skipped, 1 when any failed.
    pub fn exit_code(&self) -> i32 {
        if self.is_pass() { 0 } else { 1 }
    }
    pub fn get(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }
    /// Failed check ids, in order.
    pub fn failures(&self) -> Vec<&str> {
        self.checks.iter().filter(|c| c.status == Status::Fail).map(|c| c.id.as_str()).collect()
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let who = match (&self.plugin_id, &self.plugin_version) {
            (Some(id), Some(v)) => format!("{id} {v}"),
            (Some(id), None) => id.clone(),
            _ => "(no valid manifest)".into(),
        };
        let backend = self.backend.as_deref().map(|b| format!(" [{b}]")).unwrap_or_default();
        let _ = writeln!(s, "conformance: {who}{backend}, package '{}'", self.package);
        for c in &self.checks {
            match &c.status {
                Status::Skip(reason) => {
                    let _ = writeln!(s, "  SKIP  {}: {reason}", c.id);
                }
                st => {
                    let first = c.details.first().map(|d| format!(": {d}")).unwrap_or_default();
                    let _ = writeln!(s, "  {}  {}{first}", st.label(), c.id);
                }
            }
            for d in c.details.iter().skip(1) {
                let _ = writeln!(s, "          {d}");
            }
        }
        let verdict = if self.is_pass() { "PASS" } else { "FAIL" };
        let _ = writeln!(s, "{} passed, {} failed, {} skipped: {verdict}", self.passed(), self.failed(), self.skipped());
        s
    }

    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| {
                let mut v = json!({ "id": c.id, "status": c.status.label().to_ascii_lowercase(), "details": c.details });
                if let Status::Skip(r) = &c.status {
                    v["reason"] = r.clone().into();
                }
                v
            })
            .collect();
        json!({
            "format": "bonewrite.conformance.report/1",
            "package": self.package,
            "plugin_id": self.plugin_id,
            "plugin_version": self.plugin_version,
            "backend": self.backend,
            "passed": self.passed(),
            "failed": self.failed(),
            "skipped": self.skipped(),
            "pass": self.is_pass(),
            "checks": checks,
        })
    }

    /// [`ConformanceReport::to_json`] as pretty text with a final newline.
    pub fn to_json_string(&self) -> String {
        let mut s = serde_json::to_string_pretty(&self.to_json()).unwrap_or_default();
        s.push('\n');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ConformanceReport {
        ConformanceReport {
            package: "pkg".into(),
            plugin_id: Some("com.example.x".into()),
            plugin_version: Some("1.0.0".into()),
            backend: Some("native".into()),
            checks: vec![
                Check::pass("manifest", vec!["ok".into(), "second".into()]),
                Check::fail("load", vec!["bad".into()]),
                Check::skip("options.export", "no exporter"),
            ],
        }
    }

    #[test]
    fn counts_verdict_and_exit_code() {
        let r = sample();
        assert_eq!((r.passed(), r.failed(), r.skipped()), (1, 1, 1));
        assert!(!r.is_pass());
        assert_eq!(r.exit_code(), 1);
        assert_eq!(r.failures(), ["load"]);
        let mut ok = r.clone();
        ok.checks.remove(1);
        assert_eq!(ok.exit_code(), 0);
        assert!(r.get("manifest").is_some() && r.get("nope").is_none());
    }

    #[test]
    fn text_rendering_is_stable() {
        let t = sample().to_text();
        let want = "conformance: com.example.x 1.0.0 [native], package 'pkg'\n  PASS  manifest: ok\n          second\n  FAIL  load: bad\n  SKIP  options.export: no exporter\n1 passed, 1 failed, 1 skipped: FAIL\n";
        assert_eq!(t, want);
    }

    #[test]
    fn json_rendering_is_stable() {
        let r = sample();
        let v = r.to_json();
        assert_eq!(v["checks"][2]["status"], "skip");
        assert_eq!(v["checks"][2]["reason"], "no exporter");
        assert_eq!(v["checks"][1]["status"], "fail");
        assert_eq!(v["pass"], false);
        assert_eq!(r.to_json_string(), r.to_json_string());
        assert!(r.to_json_string().ends_with("}\n"));
    }

    #[test]
    fn options_defaults() {
        let o = ConformanceOptions::default();
        assert!(!o.bless && o.approve_declared_capabilities && o.samples_dir.is_none());
        assert_eq!(o.time_budget, Duration::from_secs(30));
    }
}
