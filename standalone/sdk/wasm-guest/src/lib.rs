//! Guest SDK for Bonewrite WASM plugins: ABI **`bonewrite-wasm/1`**
//! (ADR-0027).
//!
//! A guest crate is a `cdylib` built for `wasm32-unknown-unknown`. It
//! implements [`WasmImporter`], [`WasmExporter`] and/or [`WasmScriptPlugin`]
//! for a type and invokes [`export_plugin!`], which generates every export
//! the host expects. The guest only writes format (or script) logic: the
//! host reads the input file, writes the output file, serializes the scene
//! and enforces the sandbox.
//!
//! ```ignore
//! struct Ply;
//! impl WasmImporter for Ply { /* can_read, import */ }
//! impl WasmExporter for Ply { /* export */ }
//! bonewrite_wasm_guest::export_plugin!(id: "com.example.ply", importer: Ply, exporter: Ply);
//! ```
//!
//! # ABI summary
//! All pointers and lengths are wasm32 `i32` (interpreted as unsigned).
//! A *packed* `i64` result carries `(ptr << 32) | len` of a buffer the guest
//! allocated with `bw_alloc`; the host copies it and calls `bw_free`. The
//! values `-255..=-1` are not buffers but `RIG_ERR_*` codes ([`codes`]);
//! `0` is an empty buffer. Input buffers are allocated by the host through
//! `bw_alloc`, are valid for the duration of the call and are freed by the
//! host afterwards.
//!
//! | Export | Signature | Meaning |
//! |---|---|---|
//! | `memory` | linear memory | the only memory |
//! | `bw_alloc` | `(len) -> ptr` | 8-aligned allocation, 0 on failure |
//! | `bw_free` | `(ptr, len)` | release a `bw_alloc` buffer |
//! | `bw_info` | `() -> packed` | JSON [`envelope::Info`] |
//! | `bw_can_read` | `(head, head_len, ext, ext_len) -> i32` | > 0 = can read |
//! | `bw_probe` | `(name, name_len, head, head_len) -> i32` | confidence 0–100 |
//! | `bw_import` | `(input, input_len, opts, opts_len) -> packed` | JSON [`envelope::ImportEnvelope`] |
//! | `bw_validate` | `(scene, scene_len) -> packed` | JSON [`envelope::StatusEnvelope`] |
//! | `bw_export` | `(scene, scene_len, opts, opts_len) -> packed` | framed export result ([`envelope::frame_export`]) |
//! | `bw_run_script` | `(scene, scene_len, args, args_len) -> packed` | JSON [`envelope::ScriptEnvelope`] |
//!
//! Host imports (module `bw_host`, see [`host`]): `log`, `progress`,
//! `is_cancelled`, `file_name`, `read_file`, `write_file`. Nothing else is
//! linked: no WASI, no clock, no randomness.
//!
//! Scenes cross the boundary as the serde JSON of [`bw_ir::IrScene`], the
//! same form as the native project. Options and script arguments are JSON
//! objects.

pub use bw_core;
pub use bw_ir;
pub use serde_json;

use bw_core::{Category, Cmd, Severity};
use bw_ir::IrScene;
use serde_json::Value;

/// ABI identifier carried in [`envelope::Info::abi`].
pub const ABI: &str = "bonewrite-wasm/1";

/// `RIG_ERR_*` codes (identical values to the C ABI, `bw_plugin_abi`).
pub mod codes {
    pub const RIG_OK: i32 = 0;
    pub const RIG_ERR_INVALID: i32 = -1;
    pub const RIG_ERR_NOT_FOUND: i32 = -2;
    pub const RIG_ERR_IO: i32 = -3;
    pub const RIG_ERR_PERMISSION: i32 = -4;
    pub const RIG_ERR_CANCELLED: i32 = -5;
    pub const RIG_ERR_FORMAT: i32 = -6;
    pub const RIG_ERR_INTERNAL: i32 = -7;
    pub const RIG_ERR_UNSUPPORTED: i32 = -8;
    /// Log levels for [`crate::host::log`].
    pub const LOG_DEBUG: i32 = 0;
    pub const LOG_INFO: i32 = 1;
    pub const LOG_WARN: i32 = 2;
    pub const LOG_ERROR: i32 = 3;
}

pub mod envelope;
pub mod host;

pub use envelope::WireEntry;

/// Report entries collected by a guest operation; they are appended to the
/// operation's fidelity report on the host.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub entries: Vec<WireEntry>,
}

impl Report {
    pub fn push(&mut self, category: Category, code: &str, message: impl Into<String>) {
        self.entries.push(WireEntry { category, severity: None, code: code.to_string(), message: message.into() });
    }
    pub fn push_with(&mut self, category: Category, severity: Severity, code: &str, message: impl Into<String>) {
        self.entries.push(WireEntry { category, severity: Some(severity), code: code.to_string(), message: message.into() });
    }
    pub fn read(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Read, code, message);
    }
    pub fn converted(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Converted, code, message);
    }
    pub fn approximated(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Approximated, code, message);
    }
    pub fn dropped(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Dropped, code, message);
    }
    pub fn warning(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Warning, code, message);
    }
    pub fn error(&mut self, code: &str, message: impl Into<String>) {
        self.push(Category::Error, code, message);
    }
    pub fn has_errors(&self) -> bool {
        self.entries.iter().any(|e| e.category == Category::Error)
    }
}

/// A failed guest operation: a negative `RIG_ERR_*` code, a stable report
/// code and a message (recorded as an `Error` entry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    pub code: i32,
    pub report_code: String,
    pub message: String,
}

impl PluginError {
    pub fn new(code: i32, report_code: &str, message: impl Into<String>) -> Self {
        let code = if code < 0 { code } else { codes::RIG_ERR_INTERNAL };
        Self { code, report_code: report_code.to_string(), message: message.into() }
    }
    /// Malformed input (`RIG_ERR_FORMAT`).
    pub fn format(report_code: &str, message: impl Into<String>) -> Self {
        Self::new(codes::RIG_ERR_FORMAT, report_code, message)
    }
    /// Unsupported content or options (`RIG_ERR_UNSUPPORTED`).
    pub fn unsupported(report_code: &str, message: impl Into<String>) -> Self {
        Self::new(codes::RIG_ERR_UNSUPPORTED, report_code, message)
    }
    /// The host asked to stop (`RIG_ERR_CANCELLED`).
    pub fn cancelled() -> Self {
        Self::new(codes::RIG_ERR_CANCELLED, "CANCELLED", "cancelled")
    }
}

/// Returns `Err(PluginError::cancelled())` when the host asked to stop.
/// Call it inside long loops; the host also stops a module that ignores
/// cancellation (epoch interruption), but cooperative checks end cleanly.
pub fn check_cancelled() -> Result<(), PluginError> {
    if host::is_cancelled() { Err(PluginError::cancelled()) } else { Ok(()) }
}

/// A format importer. The host passes the whole file content.
pub trait WasmImporter {
    /// JSON Schema (ADR-0011 subset) of the import options; "" = any object.
    fn import_options_schema() -> &'static str {
        ""
    }
    /// Content sniffing on at most the manifest's `sniff_bytes`; `ext` is
    /// lowercase without the dot.
    fn can_read(head: &[u8], ext: &str) -> bool;
    /// Confidence 0–100 for a file `name` (no directory) with header `head`.
    fn probe(name: &str, head: &[u8]) -> u32 {
        let _ = name;
        if Self::can_read(head, "") { 80 } else { 0 }
    }
    /// Convert `input` (the whole file) to the canonical scene. `options`
    /// is the validated options object.
    fn import(input: &[u8], options: &Value, report: &mut Report) -> Result<IrScene, PluginError>;
}

/// A format exporter. The host writes the returned bytes to the target.
pub trait WasmExporter {
    fn export_options_schema() -> &'static str {
        ""
    }
    /// Pre-flight: add `Error` entries for what cannot be exported (export
    /// is then blocked unless forced), `Dropped`/`Approximated` for losses.
    fn validate(scene: &IrScene, report: &mut Report) -> Result<(), PluginError> {
        let _ = (scene, report);
        Ok(())
    }
    /// Produce the file content.
    fn export(scene: &IrScene, options: &Value, report: &mut Report) -> Result<Vec<u8>, PluginError>;
}

/// An automation script: reads the scene and returns commands. The host
/// applies nothing; the application applies the list as one undo step.
/// Scripts have no file capabilities.
pub trait WasmScriptPlugin {
    fn run(scene: &IrScene, args: &Value, report: &mut Report) -> Result<Vec<Cmd>, PluginError>;
}

/// Runtime used by [`export_plugin!`]; not a stable API of its own.
#[doc(hidden)]
pub mod rt;

/// Generate the `bonewrite-wasm/1` exports for a plugin.
///
/// ```ignore
/// export_plugin!(id: "com.example.ply", importer: Ply, exporter: Ply);
/// export_plugin!(id: "com.example.mirror", script: Mirror);
/// ```
/// `id` must equal the manifest id; the declared roles become the kinds
/// checked against the manifest at load.
#[macro_export]
macro_rules! export_plugin {
    (id: $id:expr $(, importer: $imp:ty)? $(, exporter: $exp:ty)? $(, script: $scr:ty)? $(,)?) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn bw_alloc(len: i32) -> i32 {
            $crate::rt::alloc(len)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn bw_free(ptr: i32, len: i32) {
            $crate::rt::free(ptr, len)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn bw_info() -> i64 {
            let mut kinds: ::std::vec::Vec<&str> = ::std::vec::Vec::new();
            #[allow(unused_mut)]
            let mut import_schema: Option<&str> = None;
            #[allow(unused_mut)]
            let mut export_schema: Option<&str> = None;
            $( kinds.push("importer"); import_schema = Some(<$imp as $crate::WasmImporter>::import_options_schema()); )?
            $( kinds.push("exporter"); export_schema = Some(<$exp as $crate::WasmExporter>::export_options_schema()); )?
            $( let _ = ::core::marker::PhantomData::<$scr>; kinds.push("script"); )?
            $crate::rt::info($id, &kinds, import_schema, export_schema)
        }
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_can_read(head: i32, head_len: i32, ext: i32, ext_len: i32) -> i32 {
                $crate::rt::can_read::<$imp>(head, head_len, ext, ext_len)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_probe(name: i32, name_len: i32, head: i32, head_len: i32) -> i32 {
                $crate::rt::probe::<$imp>(name, name_len, head, head_len)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_import(input: i32, input_len: i32, opts: i32, opts_len: i32) -> i64 {
                $crate::rt::import::<$imp>(input, input_len, opts, opts_len)
            }
        )?
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_validate(scene: i32, scene_len: i32) -> i64 {
                $crate::rt::validate::<$exp>(scene, scene_len)
            }
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_export(scene: i32, scene_len: i32, opts: i32, opts_len: i32) -> i64 {
                $crate::rt::export::<$exp>(scene, scene_len, opts, opts_len)
            }
        )?
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn bw_run_script(scene: i32, scene_len: i32, args: i32, args_len: i32) -> i64 {
                $crate::rt::run_script::<$scr>(scene, scene_len, args, args_len)
            }
        )?
    };
}

#[cfg(test)]
mod tests;
