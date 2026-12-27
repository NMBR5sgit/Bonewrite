//! glTF 2.0 / GLB / VRM adapter for Bonewrite (plugin ABI v3, ADR-0053).
//!
//! This rlib exposes [`ENTRY`] so the app can register it as a built-in
//! plugin. `formats/gltf/plugin` is the thin cdylib that exports the same
//! entry points for dynamic loading. Every file access goes through the host
//! (`RigHost.read_file` / `write_file`), so the capability gate applies, and
//! the gltf crate is used without its `import` feature. The format mapping is
//! ADR-0012; VRM 1.0 / 0.x on top of it is ADR-0054. On a v2 host the VRM
//! rig mapping is unavailable and the VRM data stays in the extension bag.

mod anim;
mod b64;
mod constraints;
mod read;
mod vrm;
mod vrm_export;
mod write;

#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.gltf";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.gltf".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// GLB magic, or a JSON object that names an `asset` early on.
fn sniff(head: &[u8]) -> i32 {
    if head.starts_with(b"glTF") {
        return 100;
    }
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let first = text.iter().find(|b| !b.is_ascii_whitespace());
    if first == Some(&b'{') && text.windows(7).any(|w| w == b"\"asset\"") { 80 } else { 0 }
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"scene\":{\"type\":\"integer\",\"minimum\":0,\"description\":\"Scene index to import (default: the file's default scene).\"},\"merge_skeletons\":{\"type\":\"boolean\",\"default\":true,\"description\":\"Make skins that list the same joint nodes one skeleton, each mesh keeping its own inverse bind matrices (ADR-0072). false: one skeleton per skin, a shared joint is duplicated.\"}}}".as_ptr()
}
extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"meta\":{\"type\":\"object\",\"description\":\"VRM 1.0 meta (name, authors, licenseUrl, ...) merged over the imported VRM meta; required fields are never guessed for a .vrm export.\"},\"vrm_node_constraints\":{\"type\":\"boolean\",\"description\":\"Also write aim and rotation-only copy-transform constraints as VRMC_node_constraint 1.0 (ADR-0056). Default: every mappable constraint for .vrm; for .glb/.gltf only constraints read from VRMC_node_constraint. Every constraint is always kept exactly in scene extras.bonewrite.rig.\"}}}".as_ptr()
}

fn options(p: *const RigImportOptions) -> serde_json::Value {
    // SAFETY: host-provided options (or null → "{}").
    serde_json::from_str(unsafe { options_json(p) }).unwrap_or_default()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        let Some(path) = (unsafe { cstr_arg(path) }) else {
            return RIG_ERR_INVALID;
        };
        match read::import(host, path, &options(opt), scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        let reader = SceneReader::new(host, scene);
        for i in write::plan_issues(&reader) {
            host.report_add(report, i.category, i.severity, i.code, &i.message);
        }
        RIG_OK
    })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        let Some(path) = (unsafe { cstr_arg(path) }) else {
            return RIG_ERR_INVALID;
        };
        // RigExportOptions has the same layout as RigImportOptions (one
        // `options_json` pointer), so the SDK reader serves both.
        let opts = options(opt.cast::<RigImportOptions>());
        match write::export(host, scene, path, &opts) {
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
pub const ENTRY: PluginEntry =
    PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: MANIFEST };
