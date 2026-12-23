//! STL importer and exporter for Bonewrite (RIG_API_VERSION 1): ASCII and binary.
//!
//! An in-house parser and writer (no third-party crates); files go through
//! `RigHost.read_file` / `write_file`, so the capability gate applies.
//! `formats/stl/plugin` is the cdylib twin.
//!
//! Export (`write.rs`): all meshes are merged into one solid with node world
//! transforms applied (a mesh used by several nodes appears once per node).
//! Binary by default (`format = "ascii"` for text); the 80-byte binary header
//! starts with "Bonewrite", never `solid`, so readers cannot mistake it for
//! ASCII. Facet normals are recomputed from the winding (counter-clockwise =
//! outward; zero-area facets get a zero normal). Coordinates are the
//! canonical metres times the `scale` option (1000 = millimetres) and keep
//! the canonical Y-up axes; the unit is reported (`STL_UNITS`). Skeletons,
//! skin weights, morph targets, extension bag, materials, UVs, colours,
//! per-vertex normals and tangents are reported as dropped (animations are
//! reported by the host). A scene without triangles is an error
//! (`STL_NO_GEOMETRY`), not an empty file.
//!
//! Import mapping:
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
mod write;

#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.stl";

static INFO: RigPluginInfo = RigPluginInfo {
    api_version: RIG_API_VERSION,
    plugin_id: c"bonewrite.stl".as_ptr(),
    kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER,
};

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
    let t = head
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(head)
        .trim_ascii_start();
    let solid = t.len() >= 5
        && t[..5].eq_ignore_ascii_case(b"solid")
        && t.get(5).is_none_or(|b| b.is_ascii_whitespace());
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

extern "C" fn import(
    h: *mut RigHost,
    path: *const c_char,
    _opt: *const RigImportOptions,
    scene: *mut RigScene,
) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        let Some(path) = (unsafe { cstr_arg(path) }) else {
            return RIG_ERR_INVALID;
        };
        match read::import(host, path, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"format\":{\"type\":\"string\",\"enum\":[\"binary\",\"ascii\"],\"default\":\"binary\",\"description\":\"binary (80-byte header, little-endian) or ASCII text.\"},\"scale\":{\"type\":\"number\",\"minimum\":0.000001,\"maximum\":1000000,\"default\":1.0,\"description\":\"Multiplier applied to the scene's metres: 1 = metres, 1000 = millimetres (typical for 3D printing), 100 = centimetres.\"}}}".as_ptr()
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

extern "C" fn export(
    h: *mut RigHost,
    scene: *const RigScene,
    path: *const c_char,
    opt: *const RigExportOptions,
) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        let Some(path) = (unsafe { cstr_arg(path) }) else {
            return RIG_ERR_INVALID;
        };
        // SAFETY: `RigExportOptions` and `RigImportOptions` are layout-identical (see `options_json`).
        let opts = write::Opts::parse(unsafe { options_json(opt as *const RigImportOptions) });
        match write::export(host, scene, path, opts) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

static IMPORTER: RigImporterV1 = RigImporterV1 {
    can_read,
    probe,
    read: import,
    options_schema_json: import_schema,
};
static EXPORTER: RigExporterV1 = RigExporterV1 {
    validate,
    write: export,
    options_schema_json: export_schema,
};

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
