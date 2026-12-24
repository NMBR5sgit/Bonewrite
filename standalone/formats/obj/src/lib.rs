//! Wavefront OBJ (+MTL) importer and exporter for Bonewrite (plugin ABI v2).
//!
//! An in-house parser and writer (no third-party crates). The `.obj` file,
//! every `mtllib` it names and every texture image an MTL names are read
//! through `RigHost.read_file`, so the capability gate and the host's read
//! roots (the OBJ's directory) apply. `formats/obj/plugin` is the cdylib twin.
//!
//! Textures (ABI v2): MTL `map_Kd` -> base colour, `map_Bump`/`bump`/`norm`
//! (`-bm` -> normal scale) -> normal, `map_Ke` (+ `Ke`) -> emissive, `map_d`
//! naming the `map_Kd` image -> alpha mode Blend, `map_Pr` + `map_Pm` naming
//! one image -> packed metallic-roughness; `-o`/`-s` -> UV transform,
//! `-clamp on` -> ClampToEdge. Images are resolved relative to the MTL file
//! (absolute paths, URLs and `..` are rejected), kept encoded, and a missing
//! file keeps a pixel-less image (`OBJ_IMAGE_MISSING`). Export writes the
//! same statements and each image as `<obj stem>_<index>_<name>.<ext>` next
//! to the OBJ; whatever OBJ cannot express is reported by the exporter itself
//! (the host does not report for v2 exporters).
//!
//! Export (`write.rs`): each mesh becomes an `o` group (name = mesh name,
//! de-duplicated), by default with its node's world transform applied
//! (`transform = "local"` keeps mesh coordinates). A mesh used by several
//! nodes is written once per node. `v`, `vt` (first UV set, v flipped back
//! to bottom-left), `vn`, and 1-based `f v/vt/vn` triangles. Vertex colours
//! are the `v x y z r g b` extension behind `vertex_colors` (default off).
//! When the scene has materials a sibling `<stem>.mtl` is written through
//! `RigHost.write_file` (same directory as the OBJ, so inside the write
//! root) with `Kd`, `d`, `Pm`, `Pr`; submeshes become `usemtl` runs.
//! Everything OBJ cannot carry (skeletons, skin weights, morph targets,
//! extension bag, extra UV sets, tangents, textures; animations are
//! reported by the host) is reported as dropped. An empty scene is an error
//! (`OBJ_NO_GEOMETRY`), not an empty file. Units are metres, unscaled.
//!
//! Import mapping:
//! * Space: OBJ is conventionally Y-up and unitless; data is imported
//!   unchanged as right-handed Y-up metres (`OBJ_UNITS_ASSUMED` warning).
//! * Objects: every distinct `o`/`g` name is one IR mesh with one identity
//!   root node of the same name. `o` and `g` share one namespace; selecting
//!   a name again appends to that mesh. Faces before any `o`/`g` go to a
//!   mesh named after the file stem. Objects without faces are not emitted.
//!   A `g` with several names keeps the whole name list as one name.
//! * Vertices: each unique (position, uv, normal) corner of a mesh becomes
//!   one vertex, in order of first appearance.
//! * Faces: ngons are triangulated by ear clipping in the polygon's
//!   dominant plane (winding kept); polygons that cannot be ear-clipped or
//!   have more than [`tri::MAX_EAR_CLIP`] corners use a fan.
//! * Materials: `usemtl` runs become submeshes, grouped per material in
//!   first-use order within each mesh. MTL `Kd`, `d`/`Tr`, `Pm`, `Pr` map to
//!   base colour, alpha, metallic and roughness.
//! * UVs: OBJ's origin is bottom-left; v is flipped (`v = 1 - v`) to the
//!   IR's top-left convention, as the FBX importer does.
//! * Normals: kept (normalised) when present; a mesh without any `vn` has
//!   no normals. Corners lacking a normal in a mesh that has some get the
//!   face's geometric normal.
//! * Everything ignored (lines, points, smoothing groups, free-form
//!   geometry, unmapped texture maps, unsupported material properties, unknown
//!   statements) is reported once per kind with counts.

mod mtl;
mod parse;
mod read;
mod tally;
mod tex;
pub mod tri;
mod write;

#[cfg(test)]
mod export_tests;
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
pub const PLUGIN_ID: &str = "bonewrite.obj";

static INFO: RigPluginInfo = RigPluginInfo {
    api_version: RIG_API_V2,
    plugin_id: c"bonewrite.obj".as_ptr(),
    kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER,
};

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// OBJ has no magic: the head must be text whose first statement (after
/// blank and `#` comment lines) is a common OBJ keyword.
fn sniff(head: &[u8]) -> i32 {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    if text
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C)))
    {
        return 0;
    }
    const KEYS: &[&[u8]] = &[
        b"v", b"vt", b"vn", b"vp", b"f", b"o", b"g", b"s", b"l", b"p", b"mtllib", b"usemtl",
    ];
    let mut lines = text
        .split(|&b| b == b'\n' || b == b'\r')
        .map(|l| l.trim_ascii())
        .filter(|l| !l.is_empty());
    let Some(first) = lines.find(|l| !l.starts_with(b"#")) else {
        // Only comments: weak evidence (the head may be a long header).
        return if text.trim_ascii_start().starts_with(b"#") {
            10
        } else {
            0
        };
    };
    let kw = first
        .split(|b| b.is_ascii_whitespace())
        .next()
        .unwrap_or(&[]);
    let rest_ok = first.len() > kw.len();
    if KEYS.contains(&kw) && rest_ok { 40 } else { 0 }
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
    guard(|| (sniff(head(h, n)) > 10) as i32)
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"transform\":{\"type\":\"string\",\"enum\":[\"world\",\"local\"],\"default\":\"world\",\"description\":\"world: apply each node's world transform to its mesh; local: write mesh coordinates untransformed.\"},\"vertex_colors\":{\"type\":\"boolean\",\"default\":false,\"description\":\"Write the first colour set as the common `v x y z r g b` extension (alpha is not carried).\"}}}".as_ptr()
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
