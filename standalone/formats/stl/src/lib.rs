//! STL importer for Bonewrite (RIG_API_VERSION 1): ASCII and binary.
//!
//! An in-house parser (no third-party crates); the file is read through
//! `RigHost.read_file`, so the capability gate applies. There is no
//! exporter. `formats/stl/plugin` is the cdylib twin.
//!
//! Mapping:
//! * Detection: a file is binary when its size is exactly
//!   `84 + 50 * facet_count` (even if the header starts with `solid`, as
//!   many exporters write); otherwise text starting with `solid` is ASCII;
//!   anything else is binary and its size must cover the declared count.
//! * Solids: each ASCII `solid … endsolid` becomes one IR mesh with one
//!   identity root node, named after the solid (or the file stem). A binary
//!   file is one solid named after the file stem.
//! * Welding: identical positions (exact bit match, `-0.0 == 0.0`) become
//!   one vertex, in order of first appearance, so the mesh is connected for
//!   rigging and skinning.
//! * Normals: STL stores one normal per facet. A welded mesh cannot carry
//!   facet normals, so they are not imported (`STL_NORMALS_DROPPED`) and the
//!   mesh has no normals; consumers compute them. Vertex order (winding) is
//!   authoritative; stored normals opposing it are reported.
//! * Facets repeating a welded vertex are dropped and reported; zero-area
//!   facets with distinct vertices are kept and reported.
//! * Space: STL has no units or axis convention; coordinates are imported
//!   unchanged as Y-up metres (`STL_UNITS_ASSUMED`, `STL_AXES_ASSUMED`).
//! * No materials, UVs or skeletons. Binary attribute bytes (VisCAM /
//!   SolidView colours) and header `COLOR=`/`MATERIAL=` (Magics) are dropped
//!   and reported.

mod parse;
mod read;
mod tally;

#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.stl";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_VERSION, plugin_id: c"bonewrite.stl".as_ptr(), kinds: RIG_KIND_IMPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// ASCII STL starts with `solid`; a binary header often does too, so text
/// without a `facet` keyword (or with NUL bytes) scores lower. Binary STL
/// has no magic and is selected by extension.
fn sniff(head: &[u8]) -> i32 {
    let t = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head).trim_ascii_start();
    let solid = t.len() >= 5 && t[..5].eq_ignore_ascii_case(b"solid") && t.get(5).is_none_or(|b| b.is_ascii_whitespace());
    if !solid {
        return 0;
    }
    if head.contains(&0) {
        return 30;
    }
    let facet = head.windows(5).any(|w| w.eq_ignore_ascii_case(b"facet"));
    if facet { 90 } else { 60 }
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

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}

/// Entry points for static registration and for `export_plugin!`.
pub const ENTRY: PluginEntry =
    PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: None, manifest_toml: MANIFEST };
