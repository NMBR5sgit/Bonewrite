//! [`WasmScript`]: automation scripts (kind `script`).
//!
//! A script reads a snapshot of the scene and returns `bw_core::Cmd`s. The
//! host applies nothing: the caller (the application) applies the list as
//! one undo step, for example through [`ScriptOutput::into_batch`]. Scripts
//! get no file capabilities at all (no grant, no roots, no file name).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bonewrite_wasm_guest::envelope::ScriptEnvelope;
use bw_core::{Cmd, FidelityReport};
use bw_ir::IrScene;
use bw_plugin_abi::*;
use bw_plugin_host::{Failure, HostError, ProgressCallback, absorb_logs};

use crate::WasmLoader;
use crate::adapter::{WasmAdapter, failure, guest_failure, push_entries};
use crate::runtime::{HostState, Io, OpError};

/// A compiled `script` package.
pub struct WasmScript {
    adapter: WasmAdapter,
    plugin_id: String,
    version: String,
}

/// What a script run produced. Nothing has been applied.
#[derive(Debug)]
pub struct ScriptOutput {
    pub cmds: Vec<Cmd>,
    pub report: FidelityReport,
    pub logs: Vec<(i32, String)>,
}

impl ScriptOutput {
    /// All commands as one `Cmd::Batch` (one undo step).
    pub fn into_batch(self, label: impl Into<String>) -> Cmd {
        Cmd::Batch { label: label.into(), cmds: self.cmds }
    }
}

/// A failed script run. Every report entry and log line is kept.
#[derive(Debug)]
pub enum ScriptError {
    Cancelled,
    /// The arguments are not a JSON object.
    Args(String),
    Failed { code: i32, report: FidelityReport, logs: Vec<(i32, String)> },
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "script cancelled"),
            Self::Args(m) => write!(f, "invalid script arguments: {m}"),
            Self::Failed { code, report, .. } => {
                write!(f, "script failed ({}): ", bw_plugin_host::code_name(*code))?;
                match report.entries.iter().rev().find(|e| e.category == bw_core::Category::Error) {
                    Some(e) => write!(f, "{}: {}", e.code, e.message),
                    None => write!(f, "no details reported"),
                }
            }
        }
    }
}
impl std::error::Error for ScriptError {}

/// Options of one script run.
#[derive(Default)]
pub struct ScriptRun {
    pub cancel: Option<Arc<AtomicBool>>,
    pub progress: Option<ProgressCallback>,
}

impl WasmScript {
    /// Load a `script` package (`plugin.toml` + `module.wasm`) with default
    /// limits.
    pub fn load(pkg: &Path) -> Result<Self, HostError> {
        WasmLoader::new().load_script(pkg)
    }

    pub(crate) fn new(adapter: WasmAdapter, plugin_id: String, version: String) -> Result<Self, HostError> {
        if !adapter.info.kinds.iter().any(|k| k == "script") {
            return Err(HostError::Abi(format!("{plugin_id}: package is not a 'script' plugin (kinds: {})", adapter.info.kinds.join(", "))));
        }
        Ok(Self { adapter, plugin_id, version })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Run the script on `scene` with `args_json` (a JSON object; empty =
    /// `{}`). Each run is a fresh instance with the loader's limits.
    pub fn run(&self, scene: &IrScene, args_json: &str, opts: ScriptRun) -> Result<ScriptOutput, ScriptError> {
        let args = if args_json.trim().is_empty() { "{}" } else { args_json };
        match serde_json::from_str::<serde_json::Value>(args) {
            Ok(v) if v.is_object() => {}
            Ok(_) => return Err(ScriptError::Args("arguments must be a JSON object".into())),
            Err(e) => return Err(ScriptError::Args(format!("arguments are not JSON: {e}"))),
        }
        let mut report = FidelityReport::new("script", format!("{}@{}", self.plugin_id, self.version));
        let scene_json = match serde_json::to_vec(scene) {
            Ok(j) => j,
            Err(e) => {
                report.error("SCENE_SERIALIZE_FAILED", e.to_string());
                return Err(ScriptError::Failed { code: RIG_ERR_INTERNAL, report, logs: vec![] });
            }
        };
        let code = &self.adapter.code;
        let cancel = opts.cancel.unwrap_or_default();
        let state = HostState::new(&code.limits, Io::default(), String::new(), cancel.clone(), opts.progress);
        let (r, trace) = code.run(state, |s| {
            let sc = s.put(&scene_json)?;
            let ar = s.put(args.as_bytes())?;
            let v: i64 = s.call("bw_run_script", (sc.0, sc.1, ar.0, ar.1))?;
            s.take(v, "bw_run_script")
        });
        let to_err = |f: Failure| match f {
            Failure::Cancelled => ScriptError::Cancelled,
            Failure::Plugin { code, report } => ScriptError::Failed { code, report, logs: trace.logs.clone() },
            // Scripts have no pre-flight; kept total for future variants.
            Failure::Blocked { report } => ScriptError::Failed { code: RIG_ERR_INTERNAL, report, logs: trace.logs.clone() },
        };
        let bytes = r.map_err(|e| to_err(failure(report.clone(), e, &trace)))?;
        let env: ScriptEnvelope = match serde_json::from_slice(&bytes) {
            Ok(e) => e,
            Err(e) => return Err(to_err(failure(report, OpError::envelope(format!("bw_run_script result is not a script envelope: {e}")), &trace))),
        };
        push_entries(&mut report, env.entries);
        if cancel.load(Ordering::Relaxed) {
            return Err(ScriptError::Cancelled);
        }
        if !env.ok {
            return Err(to_err(guest_failure(report, env.code, env.error, &trace)));
        }
        absorb_logs(&mut report, &trace.logs, &trace.denied);
        Ok(ScriptOutput { cmds: env.cmds, report, logs: trace.logs })
    }
}
