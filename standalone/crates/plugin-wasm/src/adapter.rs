//! [`WasmAdapter`]: importer/exporter packages behind the host's
//! [`Adapter`] seam.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use bonewrite_wasm_guest::envelope::{ImportEnvelope, Info, StatusEnvelope, WireEntry, unframe_export};
use bw_core::FidelityReport;
use bw_ir::IrScene;
use bw_plugin_abi::*;
use bw_plugin_host::{Adapter, Done, ExportCall, Failure, ImportCall, OpContext, absorb_logs};

use crate::runtime::{Code, HostState, Io, OpError, Session, Trace};

/// A loaded WASM importer/exporter (or a script package, which has neither
/// role and is run through [`crate::WasmScript`]).
pub struct WasmAdapter {
    pub(crate) code: Arc<Code>,
    pub(crate) info: Info,
}

impl WasmAdapter {
    /// The module's `bw_info` (already checked against the manifest).
    pub fn info(&self) -> &Info {
        &self.info
    }
    fn has(&self, kind: &str) -> bool {
        self.info.kinds.iter().any(|k| k == kind)
    }
}

pub(crate) fn push_entries(report: &mut FidelityReport, entries: Vec<WireEntry>) {
    for e in entries {
        let severity = e.effective_severity();
        report.push(e.category, severity, e.code, e.message);
    }
}

/// Fold the trace and an error into a [`Failure`]; nothing is discarded.
pub(crate) fn failure(mut report: FidelityReport, err: OpError, trace: &Trace) -> Failure {
    absorb_logs(&mut report, &trace.logs, &trace.denied);
    match err {
        OpError::Cancelled | OpError::Code(RIG_ERR_CANCELLED) => Failure::Cancelled,
        OpError::Stopped { code, message } => {
            report.error(code, message);
            Failure::Plugin { code: RIG_ERR_INTERNAL, report }
        }
        OpError::Code(c) => {
            report.error("WASM_PLUGIN_FAILED", format!("module returned {} without a result envelope", bw_plugin_host::code_name(c)));
            Failure::Plugin { code: c, report }
        }
    }
}

/// A guest envelope with `ok: false`.
pub(crate) fn guest_failure(mut report: FidelityReport, code: Option<i32>, error: Option<String>, trace: &Trace) -> Failure {
    let code = code.filter(|c| *c < 0).unwrap_or(RIG_ERR_INTERNAL);
    if !report.has_errors() {
        report.error("WASM_PLUGIN_FAILED", error.unwrap_or_else(|| "the module reported a failure without a message".into()));
    }
    absorb_logs(&mut report, &trace.logs, &trace.denied);
    if code == RIG_ERR_CANCELLED { Failure::Cancelled } else { Failure::Plugin { code, report } }
}

fn io_of(ctx: &OpContext, base: &Path) -> Io {
    Io { granted: ctx.granted.clone(), read_roots: ctx.read_roots.clone(), write_roots: ctx.write_roots.clone(), base_dir: Some(base.to_path_buf()) }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn put_call(s: &mut Session, name: &str, a: &[u8], b: &[u8]) -> Result<Vec<u8>, OpError> {
    let pa = s.put(a)?;
    let pb = s.put(b)?;
    let v: i64 = s.call(name, (pa.0, pa.1, pb.0, pb.1))?;
    s.release(pb)?;
    s.release(pa)?;
    s.take(v, name)
}

impl Adapter for WasmAdapter {
    fn backend(&self) -> &'static str {
        "wasm"
    }
    fn has_importer(&self) -> bool {
        self.has("importer")
    }
    fn has_exporter(&self) -> bool {
        self.has("exporter")
    }
    fn import_schema(&self) -> Option<String> {
        self.has_importer().then(|| self.info.import_schema.clone().unwrap_or_default())
    }
    fn export_schema(&self) -> Option<String> {
        self.has_exporter().then(|| self.info.export_schema.clone().unwrap_or_default())
    }

    /// Runs sandboxed with no capabilities; any failure means "no".
    fn can_read(&self, head: &[u8], ext: &str) -> bool {
        if !self.has_importer() {
            return false;
        }
        let (r, _) = self.code.run(HostState::inert(&self.code.limits), |s| {
            let h = s.put(head)?;
            let e = s.put(ext.as_bytes())?;
            s.call::<(i32, i32, i32, i32), i32>("bw_can_read", (h.0, h.1, e.0, e.1))
        });
        r.is_ok_and(|v| v > 0)
    }

    /// The module sees only the file name, never the host path.
    fn probe(&self, path: &Path, head: &[u8]) -> u32 {
        if !self.has_importer() {
            return 0;
        }
        let name = file_name(path);
        let (r, _) = self.code.run(HostState::inert(&self.code.limits), |s| {
            let n = s.put(name.as_bytes())?;
            let h = s.put(head)?;
            s.call::<(i32, i32, i32, i32), i32>("bw_probe", (n.0, n.1, h.0, h.1))
        });
        r.map_or(0, |v| v.clamp(0, 100) as u32)
    }

    fn import(&self, call: ImportCall<'_>) -> Result<Done<IrScene>, Failure> {
        let mut report = call.report;
        if !self.has_importer() {
            return Err(Failure::Plugin { code: RIG_ERR_UNSUPPORTED, report });
        }
        // The host reads the file the user chose; the module never needs a
        // capability for it.
        let input = match std::fs::read(call.path) {
            Ok(b) => b,
            Err(e) => {
                report.error("READ_FAILED", format!("{}: {e}", call.path.display()));
                return Err(Failure::Plugin { code: RIG_ERR_IO, report });
            }
        };
        let base = call.path.parent().unwrap_or(Path::new(""));
        let cancel = call.ctx.cancel.clone();
        let state = HostState::new(&self.code.limits, io_of(&call.ctx, base), file_name(call.path), cancel.clone(), call.ctx.progress);
        let (r, trace) = self.code.run(state, |s| put_call(s, "bw_import", &input, call.options_json.as_bytes()));
        let bytes = r.map_err(|e| failure(report.clone(), e, &trace))?;
        let env: ImportEnvelope = match serde_json::from_slice(&bytes) {
            Ok(e) => e,
            Err(e) => return Err(failure(report, OpError::envelope(format!("bw_import result is not an import envelope: {e}")), &trace)),
        };
        push_entries(&mut report, env.entries);
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        if !env.ok {
            return Err(guest_failure(report, env.code, env.error, &trace));
        }
        let Some(scene) = env.scene else {
            return Err(failure(report, OpError::envelope("bw_import reported ok without a scene"), &trace));
        };
        absorb_logs(&mut report, &trace.logs, &trace.denied);
        Ok(Done { value: scene, report, logs: trace.logs })
    }

    fn export(&self, scene: &IrScene, call: ExportCall<'_>) -> Result<Done<()>, Failure> {
        let mut report = call.report;
        if !self.has_exporter() {
            return Err(Failure::Plugin { code: RIG_ERR_UNSUPPORTED, report });
        }
        let scene_json = match serde_json::to_vec(scene) {
            Ok(j) => j,
            Err(e) => {
                report.error("SCENE_SERIALIZE_FAILED", e.to_string());
                return Err(Failure::Plugin { code: RIG_ERR_INTERNAL, report });
            }
        };
        let base = call.path.parent().unwrap_or(Path::new(""));
        let cancel = call.ctx.cancel.clone();
        let state = HostState::new(&self.code.limits, io_of(&call.ctx, base), file_name(call.path), cancel.clone(), call.ctx.progress);
        let pre_errors = report.has_errors();
        let force = call.force;

        enum Phase {
            /// Validation failed (`ok: false`) or found errors without force.
            Stopped(StatusEnvelope),
            Exported(StatusEnvelope, Vec<u8>),
        }
        let (r, trace) = self.code.run(state, |s| {
            let sc = s.put(&scene_json)?;
            let v: i64 = s.call("bw_validate", sc)?;
            let venv: StatusEnvelope =
                serde_json::from_slice(&s.take(v, "bw_validate")?).map_err(|e| OpError::envelope(format!("bw_validate result is not a status envelope: {e}")))?;
            let errors = venv.entries.iter().any(|e| e.category == bw_core::Category::Error);
            if !venv.ok || ((pre_errors || errors) && !force) {
                return Ok(Phase::Stopped(venv));
            }
            let op = s.put(call.options_json.as_bytes())?;
            let v: i64 = s.call("bw_export", (sc.0, sc.1, op.0, op.1))?;
            Ok(Phase::Exported(venv, s.take(v, "bw_export")?))
        });
        let phase = r.map_err(|e| failure(report.clone(), e, &trace))?;
        let (venv, blob) = match phase {
            Phase::Stopped(venv) => {
                let ok = venv.ok;
                push_entries(&mut report, venv.entries);
                if !ok {
                    return Err(guest_failure(report, venv.code, venv.error, &trace));
                }
                absorb_logs(&mut report, &trace.logs, &trace.denied);
                return Err(Failure::Blocked { report });
            }
            Phase::Exported(venv, blob) => (venv, blob),
        };
        push_entries(&mut report, venv.entries);
        let (header, data) = match unframe_export(&blob) {
            Ok(x) => x,
            Err(e) => return Err(failure(report, OpError::envelope(e), &trace)),
        };
        push_entries(&mut report, header.entries);
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::Cancelled);
        }
        if !header.ok {
            return Err(guest_failure(report, header.code, header.error, &trace));
        }
        // The host writes the target the user chose (canonical parent, ADR-0011).
        if let Err(e) = std::fs::write(call.path, data) {
            report.error("WRITE_FAILED", format!("{}: {e}", call.path.display()));
            absorb_logs(&mut report, &trace.logs, &trace.denied);
            return Err(Failure::Plugin { code: RIG_ERR_IO, report });
        }
        absorb_logs(&mut report, &trace.logs, &trace.denied);
        Ok(Done { value: (), report, logs: trace.logs })
    }
}
