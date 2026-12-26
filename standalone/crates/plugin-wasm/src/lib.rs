//! Bonewrite WASM plugin tier (spec §9.5, §9.9, §9.11; ADR-0014, ADR-0027).
//!
//! Untrusted third-party importers, exporters and automation scripts run
//! here, in a wasmtime sandbox, behind the same [`Adapter`] seam as native
//! plugins. Selection, option validation, capability roots, provenance and
//! post-import validation stay in [`bw_plugin_host::Registry`].
//!
//! ```ignore
//! let mut registry = Registry::new(trust);
//! registry.add_loader(Box::new(WasmLoader::new()));
//! registry.load_package(Path::new("plugins/com.example.ply"))?; // plugin.toml + module.wasm
//! ```
//!
//! # Package
//! `plugin.toml` (spec §9.6, unchanged) plus `module.wasm` next to it. No
//! manifest key is added: the module file name is fixed.
//!
//! # Guest ABI `bonewrite-wasm/1`
//! Defined by the guest SDK `bonewrite_wasm_guest` (which owns the wire
//! types, so host and guest cannot drift) and recorded in ADR-0027:
//! * exports `memory`, `bw_alloc(len) -> ptr`, `bw_free(ptr, len)`,
//!   `bw_info() -> packed` (JSON `{abi, plugin_id, kinds, import_schema?,
//!   export_schema?}`), and per kind `bw_can_read`, `bw_probe`, `bw_import`
//!   (importer), `bw_validate`, `bw_export` (exporter), `bw_run_script`
//!   (script);
//! * imports, module `bw_host` only: `log`, `progress`, `is_cancelled`,
//!   `file_name`, `read_file`, `write_file`. A module importing anything
//!   else (WASI, `env`, a memory, ...) is refused at load with the list of
//!   unknown imports;
//! * a packed `i64` is `(ptr << 32) | len` of a guest buffer; `-255..=-1`
//!   are `RIG_ERR_*` codes;
//! * scenes are the serde JSON of [`bw_ir::IrScene`]; report entries are
//!   [`bonewrite_wasm_guest::WireEntry`] (category, optional severity,
//!   code, message).
//!
//! # Sandbox
//! * **Files**: the host reads the import file and writes the export target
//!   itself, so a plain format plugin needs no capability. `read_file` /
//!   `write_file` (sidecars, multi-file exporters) are gated exactly like the
//!   native services: the manifest must declare the capability, the user must
//!   approve it, and the canonical path must lie inside the operation's read
//!   (import directory) or write (export directory) roots. Denials return
//!   `RIG_ERR_PERMISSION` and become `CAPABILITY_DENIED` report errors.
//! * **Limits** ([`WasmLimits`]): fuel per operation (deterministic; ends as
//!   `WASM_FUEL_EXHAUSTED`), a linear-memory cap (`WASM_MEMORY_LIMIT`), an
//!   optional wall-clock timeout (`WASM_TIMEOUT`). The cancel flag is polled
//!   through epoch interruption, so even a module that never calls the host
//!   stops ([`Failure::Cancelled`]). Traps become `WASM_TRAP`, broken
//!   pointers/lengths `WASM_ABI_VIOLATION`, unparsable results
//!   `WASM_ENVELOPE_INVALID`; all are `Failure::Plugin` with
//!   `RIG_ERR_INTERNAL` and the full report. The host never panics on guest
//!   behaviour.
//! * **State**: the module is compiled once at load; every operation
//!   (including each `can_read`/`probe`) gets a fresh `Store` and instance,
//!   so nothing leaks between operations.
//! * **Determinism**: no clock, randomness or environment is linked; NaNs are
//!   canonicalized, relaxed SIMD and threads are off, fuel is counted per
//!   instruction. The same module, input and options give the same result.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bonewrite_wasm_guest::envelope::Info;
use bw_plugin_host::manifest::{self, PluginManifest};
use bw_plugin_host::{Adapter, DATA_KINDS, HostError, PackageLoader};
use wasmtime::{Engine, Linker, Module};

mod adapter;
mod runtime;
mod script;

pub use adapter::WasmAdapter;
pub use bonewrite_wasm_guest::{ABI, envelope};
pub use script::{ScriptError, ScriptOutput, ScriptRun, WasmScript};

use runtime::{BASE_EXPORTS, Code, EXPORTER_EXPORTS, HostState, IMPORTER_EXPORTS, SCRIPT_EXPORTS};

/// File name of the module inside a package.
pub const MODULE_FILE: &str = "module.wasm";
/// Largest `module.wasm` accepted.
pub const MAX_MODULE_BYTES: u64 = 256 << 20;
/// Code kinds the WASM tier implements (data kinds may accompany them).
pub const WASM_KINDS: &[&str] = &["importer", "exporter", "script"];

/// Sandbox limits, applied to every operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmLimits {
    /// Fuel (≈ executed instructions) per operation; `None` = unlimited.
    pub fuel: Option<u64>,
    /// Linear-memory cap in bytes (wasm32 allows at most 4 GiB).
    pub memory_bytes: usize,
    /// Table-element cap.
    pub table_elements: usize,
    /// Wall-clock limit per operation; `None` = none. Not deterministic, so
    /// off by default: fuel bounds runaway modules deterministically.
    pub timeout: Option<Duration>,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self { fuel: Some(DEFAULT_FUEL), memory_bytes: DEFAULT_MEMORY_BYTES, table_elements: 1 << 20, timeout: None }
    }
}

/// 50 billion units: tens of seconds of work, ample for multi-million
/// vertex scenes through JSON, still finite for a runaway loop.
pub const DEFAULT_FUEL: u64 = 50_000_000_000;
/// 1 GiB.
pub const DEFAULT_MEMORY_BYTES: usize = 1 << 30;

struct Shared {
    engine: Engine,
    linker: Arc<Linker<HostState>>,
}

/// Loads `plugin.toml` + `module.wasm` packages; add it to a registry with
/// [`bw_plugin_host::Registry::add_loader`].
pub struct WasmLoader {
    shared: Result<Shared, String>,
    limits: WasmLimits,
}

impl Default for WasmLoader {
    fn default() -> Self {
        Self::new()
    }
}

fn kinds_mask(kinds: &[String]) -> Result<u32, String> {
    kinds.iter().try_fold(0, |m, k| manifest::kind_bit(k).map(|b| m | b).ok_or_else(|| format!("unknown kind '{k}'")))
}

impl WasmLoader {
    pub fn new() -> Self {
        Self::with_limits(WasmLimits::default())
    }

    pub fn with_limits(limits: WasmLimits) -> Self {
        let shared = runtime::new_engine().and_then(|engine| {
            let linker = runtime::new_linker(&engine)?;
            Ok(Shared { engine, linker: Arc::new(linker) })
        });
        Self { shared, limits }
    }

    pub fn limits(&self) -> &WasmLimits {
        &self.limits
    }

    /// Compile and check a module for `manifest`: imports, exports, ABI,
    /// plugin id and kinds must all match.
    pub fn compile(&self, manifest: &PluginManifest, wasm: &[u8]) -> Result<WasmAdapter, HostError> {
        let id = &manifest.id;
        let shared = self.shared.as_ref().map_err(|e| HostError::Abi(e.clone()))?;
        let data_mask = DATA_KINDS.iter().filter_map(|k| manifest::kind_bit(k)).fold(0, |a, b| a | b);
        if let Some(k) = manifest.kinds.iter().find(|k| !WASM_KINDS.contains(&k.as_str()) && manifest::kind_bit(k).is_some_and(|b| b & data_mask == 0)) {
            // Suggesters (ADR-0066 slice 2) are native libraries run only in bonewrite-worker.
            let why = if k == "suggester" { "; suggesters are native plugins that run only in bonewrite-worker" } else { "" };
            return Err(HostError::Abi(format!("{id}: kind '{k}' is not supported by the WASM tier (supported: {}){why}", WASM_KINDS.join(", "))));
        }
        let module = Module::new(&shared.engine, wasm).map_err(|e| HostError::Abi(format!("{id}: not a valid WASM module: {e}")))?;
        runtime::check_imports(&module).map_err(|e| HostError::Abi(format!("{id}: {e}")))?;
        let mut wanted: Vec<(&str, &str)> = BASE_EXPORTS.to_vec();
        let has = |k: &str| manifest.kinds.iter().any(|m| m == k);
        for (kind, exports) in [("importer", IMPORTER_EXPORTS), ("exporter", EXPORTER_EXPORTS), ("script", SCRIPT_EXPORTS)] {
            if has(kind) {
                wanted.extend_from_slice(exports);
            }
        }
        runtime::check_exports(&module, &wanted).map_err(|e| HostError::Abi(format!("{id}: {e}")))?;

        let code = Arc::new(Code { engine: shared.engine.clone(), module, linker: shared.linker.clone(), limits: self.limits.clone() });
        let (r, trace) = code.run(HostState::inert(&self.limits), |s| {
            let v: i64 = s.call("bw_info", ())?;
            s.take(v, "bw_info")
        });
        let bytes = r.map_err(|e| {
            let logs: Vec<String> = trace.logs.iter().map(|(_, m)| m.clone()).collect();
            HostError::Abi(format!("{id}: bw_info failed: {}{}", describe(&e), if logs.is_empty() { String::new() } else { format!(" (log: {})", logs.join("; ")) }))
        })?;
        let info: Info = serde_json::from_slice(&bytes).map_err(|e| HostError::Abi(format!("{id}: bw_info is not valid JSON info: {e}")))?;
        if info.abi != ABI {
            return Err(HostError::Abi(format!("{id}: module ABI '{}' is not supported (host: {ABI})", info.abi)));
        }
        if &info.plugin_id != id {
            return Err(HostError::Abi(format!("binary id '{}' does not match manifest id '{id}'", info.plugin_id)));
        }
        let bin = kinds_mask(&info.kinds).map_err(|e| HostError::Abi(format!("{id}: bw_info: {e}")))?;
        let code_kinds: Vec<String> = manifest.kinds.iter().filter(|k| WASM_KINDS.contains(&k.as_str())).cloned().collect();
        let want = kinds_mask(&code_kinds).map_err(|e| HostError::Abi(format!("{id}: {e}")))?;
        if bin != want {
            return Err(HostError::Abi(format!("{id}: binary kinds [{}] != manifest kinds [{}]", info.kinds.join(", "), code_kinds.join(", "))));
        }
        for (what, schema) in [("import", &info.import_schema), ("export", &info.export_schema)] {
            if let Some(s) = schema.as_deref().filter(|s| !s.trim().is_empty())
                && let Err(e) = serde_json::from_str::<serde_json::Value>(s)
            {
                return Err(HostError::Abi(format!("{id}: {what} options schema is not JSON: {e}")));
            }
        }
        Ok(WasmAdapter { code, info })
    }

    fn read_package(&self, pkg: &Path) -> Result<Vec<u8>, HostError> {
        let path = pkg.join(MODULE_FILE);
        let load_err = |message: String| HostError::Load { path: pkg.to_path_buf(), message };
        let meta = std::fs::metadata(&path).map_err(|e| load_err(format!("{MODULE_FILE}: {e}")))?;
        if meta.len() > MAX_MODULE_BYTES {
            return Err(load_err(format!("{MODULE_FILE} is {} bytes; the limit is {MAX_MODULE_BYTES}", meta.len())));
        }
        std::fs::read(&path).map_err(|e| load_err(format!("{MODULE_FILE}: {e}")))
    }

    /// Load a `script` package for [`WasmScript::run`].
    pub fn load_script(&self, pkg: &Path) -> Result<WasmScript, HostError> {
        let text = std::fs::read_to_string(pkg.join("plugin.toml")).map_err(|e| HostError::Load { path: pkg.to_path_buf(), message: format!("plugin.toml: {e}") })?;
        let manifest = PluginManifest::parse(&text).map_err(|e| HostError::Manifest(format!("{}: {e}", pkg.display())))?;
        let adapter = self.compile(&manifest, &self.read_package(pkg)?)?;
        WasmScript::new(adapter, manifest.id, manifest.version)
    }
}

fn describe(e: &runtime::OpError) -> String {
    match e {
        runtime::OpError::Cancelled => "cancelled".into(),
        runtime::OpError::Stopped { code, message } => format!("{code}: {message}"),
        runtime::OpError::Code(c) => bw_plugin_host::code_name(*c).into(),
    }
}

impl PackageLoader for WasmLoader {
    fn name(&self) -> &'static str {
        "wasm"
    }
    fn accepts(&self, pkg: &Path, _manifest: &PluginManifest) -> bool {
        pkg.join(MODULE_FILE).is_file()
    }
    fn load(&self, pkg: &Path, manifest: &PluginManifest) -> Result<Box<dyn Adapter>, HostError> {
        let wasm = self.read_package(pkg)?;
        Ok(Box::new(self.compile(manifest, &wasm)?))
    }
}

#[cfg(test)]
mod tests;
