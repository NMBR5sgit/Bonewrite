//! The backend seam of the plugin host (ADR-0025).
//!
//! A registered plugin's code runs behind [`Adapter`]: the native C ABI
//! ([`crate::native`]), the WASM tier and the worker process implement the
//! same trait, so selection, option validation, capability roots,
//! provenance and post-import validation stay in one place
//! ([`crate::Registry`]) whatever runs the plugin.
//!
//! Package formats other than a native library (for example `module.wasm`)
//! are recognised by a [`PackageLoader`] added with
//! [`crate::Registry::add_loader`]; this crate has no WASM or process
//! dependency of its own.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bw_core::FidelityReport;
use bw_ir::IrScene;
use bw_plugin_abi::{RIG_LOG_ERROR, RIG_LOG_WARN};

use crate::manifest::PluginManifest;
use crate::services::{Granted, ProgressCallback};
use crate::HostError;

/// What one plugin operation may do: the capabilities granted to the
/// plugin and the canonical directories (recursive) it may read and write.
pub struct OpContext {
    pub granted: Granted,
    pub read_roots: Vec<PathBuf>,
    pub write_roots: Vec<PathBuf>,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<ProgressCallback>,
}

/// An import request. `options_json` is already validated against the
/// plugin's schema and has its defaults filled; `report` is the operation's
/// report, which the adapter fills and returns.
pub struct ImportCall<'a> {
    /// Canonical path of the file.
    pub path: &'a Path,
    pub options_json: &'a str,
    pub report: FidelityReport,
    pub ctx: OpContext,
}

/// An export request. `report` already holds the host pre-flight entries;
/// the adapter adds the plugin's validation, refuses with
/// [`Failure::Blocked`] when the report then has errors and `force` is
/// false, and otherwise writes `path`.
pub struct ExportCall<'a> {
    /// Canonical parent directory joined with the target file name.
    pub path: &'a Path,
    pub options_json: &'a str,
    pub force: bool,
    pub report: FidelityReport,
    pub ctx: OpContext,
}

/// A v4 suggest request (ADR-0066 slice 2). `mesh` is the ABI mesh handle
/// (index into `scene.meshes`); `options_json` is validated like import
/// options. The adapter returns the plugin's JSON text unparsed: the only
/// parser is the autorig intake.
pub struct SuggestCall<'a> {
    pub mesh: i32,
    pub options_json: &'a str,
    pub report: FidelityReport,
    pub ctx: OpContext,
}

/// A finished operation: its value, the full report and the plugin logs.
#[derive(Debug)]
pub struct Done<T> {
    pub value: T,
    pub report: FidelityReport,
    pub logs: Vec<(i32, String)>,
}

/// A failed operation. Every variant that can carry a report does: nothing
/// the plugin reported is discarded.
#[derive(Debug)]
pub enum Failure {
    Cancelled,
    /// The plugin returned a negative `RIG_ERR_*` code (or the backend
    /// failed: a trapped WASM module, a crashed worker) with this report.
    Plugin { code: i32, report: FidelityReport },
    /// Validation errors and `force` was not set.
    Blocked { report: FidelityReport },
}

/// One plugin's code, whatever runs it.
pub trait Adapter: Send + Sync {
    /// Short backend name shown in the plugin manager ("native", "wasm", ...).
    fn backend(&self) -> &'static str;
    fn has_importer(&self) -> bool;
    fn has_exporter(&self) -> bool;
    fn import_schema(&self) -> Option<String>;
    fn export_schema(&self) -> Option<String>;
    /// Content sniffing: `head` holds at most the manifest's `sniff_bytes`.
    fn can_read(&self, head: &[u8], ext: &str) -> bool;
    /// Confidence 0–100.
    fn probe(&self, path: &Path, head: &[u8]) -> u32;
    fn import(&self, call: ImportCall<'_>) -> Result<Done<IrScene>, Failure>;
    fn export(&self, scene: &IrScene, call: ExportCall<'_>) -> Result<Done<()>, Failure>;
    /// v4: whether the plugin provides a suggester vtable.
    fn has_suggester(&self) -> bool {
        false
    }
    fn suggest_schema(&self) -> Option<String> {
        None
    }
    /// v4: run the suggester; the value is its `bonewrite.suggestion/1` text.
    fn suggest(&self, _scene: &IrScene, call: SuggestCall<'_>) -> Result<Done<String>, Failure> {
        Err(Failure::Plugin { code: bw_plugin_abi::RIG_ERR_UNSUPPORTED, report: call.report })
    }
}

/// Recognises and loads one kind of plugin package (spec §9.5 allows a
/// native library per platform or a portable `module.wasm`).
pub trait PackageLoader: Send + Sync {
    /// Shown in load errors ("wasm", "worker", ...).
    fn name(&self) -> &'static str;
    /// True when this loader handles the package at `pkg`.
    fn accepts(&self, pkg: &Path, manifest: &PluginManifest) -> bool;
    fn load(&self, pkg: &Path, manifest: &PluginManifest) -> Result<Box<dyn Adapter>, HostError>;
}

/// Kinds whose packages are data only (spec §9.4: "declarative skeleton
/// template (data)", template packs, export presets). Such a package needs
/// no binary; its files are used from the package directory.
pub const DATA_KINDS: &[&str] = &["rig_template", "template_pack", "export_preset"];

/// Fold plugin logs and capability denials into a report: warnings and
/// errors become `PLUGIN_LOG` entries, denials `CAPABILITY_DENIED` errors.
pub fn absorb_logs(report: &mut FidelityReport, logs: &[(i32, String)], denied: &[String]) {
    for (level, msg) in logs {
        match *level {
            RIG_LOG_WARN => report.warning("PLUGIN_LOG", msg.clone()),
            RIG_LOG_ERROR => report.push(bw_core::Category::Warning, bw_core::Severity::High, "PLUGIN_LOG", msg.clone()),
            _ => {}
        }
    }
    for d in denied {
        report.error("CAPABILITY_DENIED", d.clone());
    }
}
