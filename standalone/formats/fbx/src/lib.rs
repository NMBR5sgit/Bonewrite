//! FBX adapter for Bonewrite (RIG_API_VERSION 3: textures, animation and,
//! through the rig data JSON, constraints and rotation limits).
//!
//! Reading uses ufbx (MIT OR Unlicense) on bytes obtained through
//! `RigHost.read_file`, so the capability gate applies and ufbx never opens
//! files itself; external texture files are read the same way, from the
//! FBX's own directory only. Animation stacks are baked to linear TRS and
//! morph-weight keys. Writing is an in-house FBX 7.4 binary encoder
//! ([`binary`]) that also writes Video/Texture objects and animation
//! stacks, layers, curve nodes and curves; the Autodesk FBX SDK is not
//! used (ADR-0006). This rlib
//! exposes [`ENTRY`] for built-in registration; `formats/fbx/plugin` is the
//! cdylib twin. The mapping is ADR-0016; constraints and rotation limits
//! are ADR-0056 (`constraints.rs`). On a v1/v2 host table the rig data is
//! unavailable: the importer reports the constraints and limits it cannot
//! hand over and the host reports what the exporter never receives.

pub mod binary;
mod constraints;
mod read;
mod write;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ancestor_anim;
#[cfg(test)]
mod tests_maya;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.fbx";

pub use write::CREATOR_PREFIX;

static INFO: RigPluginInfo =
    RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.fbx".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// Binary magic, or the ASCII FBX header comment / first top-level record.
fn sniff(head: &[u8]) -> i32 {
    if head.starts_with(b"Kaydara FBX Binary") {
        return 100;
    }
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = text.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(text.len());
    let text = &text[start..];
    if text.starts_with(b"; FBX ") {
        return 90;
    }
    if text.starts_with(b"FBXHeaderExtension:") {
        return 70;
    }
    0
}

fn head<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: the host passes `n` readable bytes at `p`.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

extern "C" fn can_read(h: *const u8, n: usize, _ext: *const c_char) -> i32 {
    guard(|| (sniff(head(h, n)) > 0) as i32)
}
extern "C" fn probe(_path: *const c_char, h: *const u8, n: usize) -> i32 {
    guard(|| sniff(head(h, n)))
}

extern "C" fn import_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
}
extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
}

fn options(p: *const RigImportOptions) -> serde_json::Value {
    // SAFETY: host-provided options (or null → "{}").
    serde_json::from_str(unsafe { options_json(p) }).unwrap_or_default()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        match read::import(host, path, &options(opt), scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let reader = SceneReader::new(host, scene);
        for i in write::plan_issues(&reader) {
            host.report_add(report, i.category, i.severity, i.code, &i.message);
        }
        RIG_OK
    })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, _opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        match write::export(host, scene, path) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };
static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write: export, options_schema_json: export_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}
extern "C" fn get_exporter() -> *const RigExporterV1 {
    &EXPORTER
}

/// Entry points for static registration and for `export_plugin!`.
pub const ENTRY: PluginEntry = PluginEntry {
    info,
    init,
    shutdown,
    get_importer: Some(get_importer),
    get_exporter: Some(get_exporter),
    manifest_toml: MANIFEST,
};
