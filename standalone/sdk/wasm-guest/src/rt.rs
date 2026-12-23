//! Export plumbing behind [`crate::export_plugin!`].
//!
//! The `*_bytes` functions are the whole guest-side behaviour on plain byte
//! slices, so they are unit-tested natively. The pointer wrappers only move
//! bytes in and out of linear memory; on a native target pointers do not
//! fit an `i32`, so there they are inert (`alloc` returns 0, results are
//! `RIG_ERR_UNSUPPORTED`).

use std::sync::Once;

use bw_ir::IrScene;
use serde_json::Value;

use crate::codes::*;
use crate::envelope::{ImportEnvelope, Info, ScriptEnvelope, StatusEnvelope, frame_export};
use crate::{ABI, PluginError, Report, WasmExporter, WasmImporter, WasmScriptPlugin};

const ALIGN: usize = 8;

#[cfg(target_arch = "wasm32")]
mod mem {
    use super::ALIGN;
    use std::alloc::Layout;

    pub fn alloc(len: i32) -> i32 {
        if len <= 0 {
            return 0;
        }
        let Ok(layout) = Layout::from_size_align(len as u32 as usize, ALIGN) else { return 0 };
        // SAFETY: non-zero size.
        unsafe { std::alloc::alloc(layout) as usize as i32 }
    }
    pub fn free(ptr: i32, len: i32) {
        if ptr == 0 || len <= 0 {
            return;
        }
        let Ok(layout) = Layout::from_size_align(len as u32 as usize, ALIGN) else { return };
        // SAFETY: ptr/len came from `alloc` (ABI contract).
        unsafe { std::alloc::dealloc(ptr as u32 as usize as *mut u8, layout) }
    }
    pub fn slice<'a>(ptr: i32, len: i32) -> &'a [u8] {
        if ptr == 0 || len <= 0 {
            return &[];
        }
        // SAFETY: the host wrote `len` bytes at `ptr` (ABI contract).
        unsafe { std::slice::from_raw_parts(ptr as u32 as usize as *const u8, len as u32 as usize) }
    }
    /// Move a result into a fresh `bw_alloc` buffer and pack it.
    pub fn out(bytes: Vec<u8>) -> i64 {
        if bytes.is_empty() {
            return 0;
        }
        let Ok(len) = i32::try_from(bytes.len()) else { return crate::codes::RIG_ERR_INTERNAL as i64 };
        let p = alloc(len);
        if p == 0 {
            return crate::codes::RIG_ERR_INTERNAL as i64;
        }
        // SAFETY: p is valid for len bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as u32 as usize as *mut u8, bytes.len()) };
        crate::envelope::pack(p as u32, len as u32)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod mem {
    pub fn alloc(_len: i32) -> i32 {
        let _ = super::ALIGN;
        0
    }
    pub fn free(_ptr: i32, _len: i32) {}
    pub fn slice<'a>(_ptr: i32, _len: i32) -> &'a [u8] {
        &[]
    }
    pub fn out(_bytes: Vec<u8>) -> i64 {
        crate::codes::RIG_ERR_UNSUPPORTED as i64
    }
}

pub fn alloc(len: i32) -> i32 {
    mem::alloc(len)
}
pub fn free(ptr: i32, len: i32) {
    mem::free(ptr, len)
}

/// Route panic messages to the host log before the module traps, so the
/// host report says why (`PLUGIN_LOG` + `WASM_TRAP`).
fn panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|info| crate::host::log(LOG_ERROR, &format!("guest panic: {info}"))));
    });
}

fn json_or_object(bytes: &[u8]) -> Result<Value, PluginError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Object(Default::default()));
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|e| PluginError::new(RIG_ERR_INVALID, "OPTIONS_INVALID", format!("options are not JSON: {e}")))?;
    if v.is_object() { Ok(v) } else { Err(PluginError::new(RIG_ERR_INVALID, "OPTIONS_INVALID", "options must be a JSON object")) }
}

fn scene_of(bytes: &[u8]) -> Result<IrScene, PluginError> {
    serde_json::from_slice(bytes).map_err(|e| PluginError::new(RIG_ERR_INVALID, "SCENE_INVALID", format!("scene JSON does not match this SDK's IR: {e}")))
}

fn fail(report: &mut Report, e: &PluginError) -> (Option<i32>, Option<String>) {
    report.error(&e.report_code, e.message.clone());
    (Some(e.code), Some(e.message.clone()))
}

fn to_json<T: serde::Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_else(|e| {
        let env = StatusEnvelope { ok: false, entries: vec![], code: Some(RIG_ERR_INTERNAL), error: Some(format!("result serialization failed: {e}")) };
        serde_json::to_vec(&env).unwrap_or_default()
    })
}

pub fn info_bytes(id: &str, kinds: &[&str], import_schema: Option<&str>, export_schema: Option<&str>) -> Vec<u8> {
    let info = Info {
        abi: ABI.to_string(),
        plugin_id: id.to_string(),
        kinds: kinds.iter().map(|k| k.to_string()).collect(),
        import_schema: import_schema.map(str::to_string),
        export_schema: export_schema.map(str::to_string),
    };
    to_json(&info)
}

pub fn import_bytes<T: WasmImporter>(input: &[u8], opts: &[u8]) -> Vec<u8> {
    let mut report = Report::default();
    let r = json_or_object(opts).and_then(|o| T::import(input, &o, &mut report));
    let env = match r {
        Ok(scene) => ImportEnvelope { ok: true, scene: Some(scene), entries: report.entries, code: None, error: None },
        Err(e) => {
            let (code, error) = fail(&mut report, &e);
            ImportEnvelope { ok: false, scene: None, entries: report.entries, code, error }
        }
    };
    to_json(&env)
}

pub fn validate_bytes<T: WasmExporter>(scene: &[u8]) -> Vec<u8> {
    let mut report = Report::default();
    let r = scene_of(scene).and_then(|s| T::validate(&s, &mut report));
    let env = match r {
        Ok(()) => StatusEnvelope { ok: true, entries: report.entries, code: None, error: None },
        Err(e) => {
            let (code, error) = fail(&mut report, &e);
            StatusEnvelope { ok: false, entries: report.entries, code, error }
        }
    };
    to_json(&env)
}

pub fn export_bytes<T: WasmExporter>(scene: &[u8], opts: &[u8]) -> Vec<u8> {
    let mut report = Report::default();
    let r = json_or_object(opts).and_then(|o| scene_of(scene).and_then(|s| T::export(&s, &o, &mut report)));
    match r {
        Ok(data) => frame_export(&StatusEnvelope { ok: true, entries: report.entries, code: None, error: None }, &data),
        Err(e) => {
            let (code, error) = fail(&mut report, &e);
            frame_export(&StatusEnvelope { ok: false, entries: report.entries, code, error }, &[])
        }
    }
}

pub fn run_script_bytes<T: WasmScriptPlugin>(scene: &[u8], args: &[u8]) -> Vec<u8> {
    let mut report = Report::default();
    let r = json_or_object(args).and_then(|a| scene_of(scene).and_then(|s| T::run(&s, &a, &mut report)));
    let env = match r {
        Ok(cmds) => ScriptEnvelope { ok: true, cmds, entries: report.entries, code: None, error: None },
        Err(e) => {
            let (code, error) = fail(&mut report, &e);
            ScriptEnvelope { ok: false, cmds: vec![], entries: report.entries, code, error }
        }
    };
    to_json(&env)
}

// ------------------------------------------------------------ pointer ABI

pub fn info(id: &str, kinds: &[&str], import_schema: Option<&str>, export_schema: Option<&str>) -> i64 {
    panic_hook();
    mem::out(info_bytes(id, kinds, import_schema, export_schema))
}

pub fn can_read<T: WasmImporter>(head: i32, head_len: i32, ext: i32, ext_len: i32) -> i32 {
    panic_hook();
    let ext = String::from_utf8_lossy(mem::slice(ext, ext_len)).into_owned();
    T::can_read(mem::slice(head, head_len), &ext) as i32
}

pub fn probe<T: WasmImporter>(name: i32, name_len: i32, head: i32, head_len: i32) -> i32 {
    panic_hook();
    let name = String::from_utf8_lossy(mem::slice(name, name_len)).into_owned();
    T::probe(&name, mem::slice(head, head_len)).min(100) as i32
}

pub fn import<T: WasmImporter>(input: i32, input_len: i32, opts: i32, opts_len: i32) -> i64 {
    panic_hook();
    mem::out(import_bytes::<T>(mem::slice(input, input_len), mem::slice(opts, opts_len)))
}

pub fn validate<T: WasmExporter>(scene: i32, scene_len: i32) -> i64 {
    panic_hook();
    mem::out(validate_bytes::<T>(mem::slice(scene, scene_len)))
}

pub fn export<T: WasmExporter>(scene: i32, scene_len: i32, opts: i32, opts_len: i32) -> i64 {
    panic_hook();
    mem::out(export_bytes::<T>(mem::slice(scene, scene_len), mem::slice(opts, opts_len)))
}

pub fn run_script<T: WasmScriptPlugin>(scene: i32, scene_len: i32, args: i32, args_len: i32) -> i64 {
    panic_hook();
    mem::out(run_script_bytes::<T>(mem::slice(scene, scene_len), mem::slice(args, args_len)))
}
