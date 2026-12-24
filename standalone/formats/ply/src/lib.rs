//! PLY (Stanford polygon format 1.0) importer and exporter for Bonewrite
//! (plugin ABI v2). In-house parser and writer, no third-party format
//! crates; files go through `RigHost.read_file` / `write_file`, so the
//! capability gate applies. `formats/ply/plugin` is the cdylib twin.
//!
//! Textures (ABI v2): the common `comment TextureFile <name>` header line
//! plus vertex `s t` / `u v` / `texture_u texture_v` coordinates become UV
//! set 0 and a base-colour texture on a new material. The image is read
//! relative to the PLY (absolute paths, URLs and `..` are rejected; a
//! missing file keeps a pixel-less image, `PLY_IMAGE_MISSING`). Export
//! writes the comment, the UVs and the image as `<stem>_<index>_<name>.<ext>`
//! next to the PLY; everything else PLY cannot hold (other texture slots,
//! sampler settings, material extras, animations, unused images) is
//! reported by the exporter itself, since the host does not do it for v2.
//!
//! Import
//! * Encodings: `ascii`, `binary_little_endian`, `binary_big_endian`, format
//!   1.0. Scalar types `char uchar short ushort int uint float double` and
//!   the `int8 .. float64` aliases; `list` properties.
//! * `vertex`: `x y z` (required), `nx ny nz`, `red green blue [alpha]`
//!   (uchar/ushort/uint normalised, float/double clamped to 0..1, imported as
//!   colour set 0), and the first complete texture pair of `s t`, `u v`,
//!   `texture_u texture_v`, `texture_s texture_t` (v flipped to the IR's
//!   top-left origin, as for OBJ).
//! * `face`: `vertex_indices` (or `vertex_index`) lists; polygons are
//!   fan-triangulated (reported Approximated), faces with fewer than three
//!   corners are dropped (reported), indices are validated.
//! * One IR mesh and one identity node named after the file stem.
//! * Everything else (unknown elements and properties, header lines with an
//!   unknown keyword) is reported Dropped with names and counts; `comment`
//!   and `obj_info` lines are quoted in the report. PLY has no unit or axis
//!   convention: Y-up metres are assumed (`PLY_UNITS_ASSUMED`,
//!   `PLY_AXES_ASSUMED`).
//! * Hostile input: every declared count is checked against the bytes left
//!   with checked arithmetic before anything is allocated; nothing panics.
//!
//! Export: see `write.rs`. One file, all mesh instances merged with their
//! world transforms, `binary_little_endian` by default (option `format`).

mod header;
mod parse;
mod read;
mod tex;
mod write;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tex_tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.ply";

static INFO: RigPluginInfo =
    RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"bonewrite.ply".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// A PLY file starts with the line `ply`.
fn sniff(head: &[u8]) -> i32 {
    if head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n") { 100 } else { 0 }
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"format\":{\"type\":\"string\",\"enum\":[\"binary_little_endian\",\"binary_big_endian\",\"ascii\"],\"default\":\"binary_little_endian\",\"description\":\"PLY encoding to write.\"}}}".as_ptr()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, _opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        match read::import(host, path, scene) {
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

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: RigExportOptions and RigImportOptions are layout-identical
        // `{ const char* options_json }` (see `options_json`'s contract).
        let json = unsafe { options_json(opt as *const RigImportOptions) };
        match write::export(host, scene, path, json) {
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
