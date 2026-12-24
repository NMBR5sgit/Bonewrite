//! BVH (Biovision Hierarchy) adapter for Bonewrite (plugin ABI v2):
//! skeleton + motion import and export with an in-house parser and writer.
//! MOTION maps to typed animation clips (LINEAR translation/rotation
//! channels per joint); the exporter writes the first clip that targets
//! the exported skeleton and reports everything else it cannot hold.
//!
//! * [`parse`] — BVH text → [`parse::Document`] (pure, bounded, no panics).
//! * [`rot`] — rotation conventions (channel order = intrinsic order).
//! * [`clip`] — the legacy `bvh:animation` keyframe extension (written by
//!   ABI v1 builds; still accepted on export when a scene has no typed clip).
//! * `anim` — exporter-side channel sampling.
//! * `read` / `write` — the IR mapping (module docs there).
//!
//! This rlib exposes [`ENTRY`] for built-in registration;
//! `formats/bvh/plugin` is the cdylib twin.

mod anim;
pub mod clip;
pub mod parse;
mod read;
pub mod rot;
mod write;

#[cfg(test)]
mod tests;

pub use read::{ImportOptions, frame_rotation, frame_translation};
pub use write::{ExportOptions, num as format_number};

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.bvh";

/// Default metres per BVH unit (BVH files are most often centimetres).
pub const DEFAULT_SCALE: f64 = 0.01;
/// Frame time used when a file or clip gives none (30 frames/s).
pub const DEFAULT_FRAME_TIME: f64 = 1.0 / 30.0;

static INFO: RigPluginInfo =
    RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"bonewrite.bvh".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// `HIERARCHY` as the first token (after an optional BOM), any case.
fn sniff(head: &[u8]) -> i32 {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head).trim_ascii_start();
    let word = text.iter().take_while(|b| !b.is_ascii_whitespace()).count();
    if text[..word].eq_ignore_ascii_case(b"HIERARCHY") { 90 } else { 0 }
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
    concat!(
        r#"{"type":"object","additionalProperties":false,"properties":{"#,
        r#""scale":{"type":"number","title":"Metres per BVH unit","minimum":1e-9,"maximum":1e9,"default":0.01,"description":"BVH has no units; 0.01 reads centimetres."},"#,
        r#""up_axis":{"type":"string","enum":["y","z"],"default":"y","description":"Up axis of the file; z converts to Y-up."}"#,
        "}}\0"
    )
    .as_ptr() as *const c_char
}
extern "C" fn export_schema() -> *const c_char {
    concat!(
        r#"{"type":"object","additionalProperties":false,"properties":{"#,
        r#""skeleton":{"type":"integer","minimum":0,"default":0,"description":"Skeleton index to write (others are reported as dropped)."},"#,
        r#""clip":{"type":"integer","minimum":-1,"default":0,"description":"Index among the animation clips that target the skeleton; -1 writes only the rest pose."},"#,
        r#""frame_rate":{"type":"number","minimum":0,"maximum":1000,"default":0,"description":"Resample at this many frames/s; 0 uses the clip's keys (uniform) or its finest key spacing."},"#,
        r#""scale":{"type":"number","title":"Metres per BVH unit","minimum":1e-9,"maximum":1e9,"default":0.01,"description":"0.01 writes centimetres."},"#,
        r#""up_axis":{"type":"string","enum":["y","z"],"default":"y","description":"Up axis to write."}"#,
        "}}\0"
    )
    .as_ptr() as *const c_char
}

fn options(p: *const RigImportOptions) -> serde_json::Value {
    // SAFETY: host-provided options (or null → "{}").
    serde_json::from_str(unsafe { options_json(p) }).unwrap_or_default()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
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
        // The ABI passes no options to validate: plan with the defaults;
        // `write` reports whatever the actual options change.
        for i in write::plan_issues(&reader, &ExportOptions::default()) {
            host.report_add(report, i.category, i.severity, i.code, &i.message);
        }
        RIG_OK
    })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above.
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // RigExportOptions and RigImportOptions are layout-identical.
        let o = ExportOptions::from_json(&options(opt as *const RigImportOptions));
        match write::export(host, scene, path, &o) {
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
