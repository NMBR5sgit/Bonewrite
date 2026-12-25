//! 3MF importer (ADR-0043) and mesh exporter (ADR-0060) for Bonewrite
//! (plugin ABI v2).
//!
//! The package is read through `RigHost.read_file` (capability gate), opened
//! as a ZIP in memory (`zip`, deflate only) and every XML part is parsed as
//! a stream (`quick-xml`), so a 40 MB model part never exists as one string.
//! The exporter (`write`, mapping in its module docs) writes millimetre,
//! Z-up meshes, components, build items, base materials and base-colour
//! textures. `formats/3mf/plugin` is the cdylib twin.
//!
//! Mapping (3MF Core 1.3):
//! * Root model part: the `3dmodel` relationship of `_rels/.rels`; without
//!   it `3D/3dmodel.model` is tried (`3MF_RELS_MISSING`).
//! * Units: `model@unit` (micron … meter, default millimeter) is converted
//!   to metres at the boundary; axes: 3MF is right-handed Z-up, so
//!   (x, y, z) → (x, z, −y) for positions and transforms (both Converted).
//! * `<object>` with `<mesh>` → one IR mesh (one whole-mesh, material-less
//!   submesh), shared by every node that instances it. `<components>` →
//!   child nodes; `<build>/<item>` → one root node per item. Transforms are
//!   the row-vector 3×4 matrices of the spec (`[x y z 1] · M`), decomposed
//!   to TRS (shear is reported as Approximated).
//! * Production extension: `p:path` references to other model parts are
//!   followed and imported; `p:UUID`s are reported Dropped.
//! * Names: `object@name`, else the PrusaSlicer / Bambu vendor config name
//!   (Converted), else `object N`. Names are display only.
//! * Model `<metadata>` → extension bag key `3mf:metadata` (a JSON object).
//! * Textures (materials extension, ABI v2): `m:texture2d` (`path` = part in
//!   the package, `contenttype`, `tilestyleu/v` -> wrap: wrap = Repeat,
//!   mirror = MirroredRepeat, clamp/none = ClampToEdge, `filter` -> linear /
//!   nearest sampler) plus `m:texture2dgroup` / `m:tex2coord` referenced by
//!   `triangle@pid/p1/p2/p3` (or the object's `pid`/`pindex`) become one
//!   base-colour-textured material per texture2d, UV set 0 (v flipped: 3MF's
//!   origin is bottom-left) and one submesh per run of triangles with the
//!   same texture. IR UVs are per vertex, so a vertex with several
//!   coordinates is duplicated (`3MF_VERTICES_SPLIT`). Image parts are read
//!   from the package (kept encoded); an absent part keeps a pixel-less image
//!   (`3MF_IMAGE_MISSING`), a part name that is a URL, drive path, network
//!   path or contains `..` is never looked up (`3MF_IMAGE_PATH_REJECTED`).
//! * Everything else (colour groups, base materials, thumbnails, beam
//!   lattices, slices, vendor files, unknown namespaces / attributes) is
//!   reported Dropped by name; never silently discarded.
//! * Hostile input: archive, per-entry and total decompressed sizes are
//!   capped (declared size checked, reading stops at the cap), XML depth,
//!   part, node and nesting counts are bounded, arithmetic is checked.

mod archive;
mod limits;
mod model;
mod read;
mod tally;
mod tex;
mod vendor;
mod write;
mod xml;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tex_tests;
#[cfg(test)]
mod write_tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.3mf";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"bonewrite.3mf".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// A 3MF file is a ZIP (local file header `PK\3\4`). The first entry's name
/// (at offset 30) or any entry name in the head decides the confidence:
/// a `3D/` part or `3dmodel` is almost certainly 3MF; an OPC package
/// (`[Content_Types].xml`, `_rels/`) might be; any other ZIP is left to the
/// extension.
fn sniff(head: &[u8]) -> i32 {
    if !head.starts_with(b"PK\x03\x04") {
        return 0;
    }
    let has = |needle: &[u8]| head.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle));
    if has(b"3D/") || has(b"3dmodel") {
        return 90;
    }
    let first = head.get(26..28).map(|n| u16::from_le_bytes([n[0], n[1]]) as usize).unwrap_or(0);
    let name = head.get(30..30 + first).unwrap_or(&[]);
    if name == b"[Content_Types].xml" || name.starts_with(b"_rels/") {
        return 50;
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

/// Only lowering the decompression budget is allowed (tests and cautious
/// hosts); the hard caps in `limits` always apply.
const IMPORT_SCHEMA: &std::ffi::CStr = c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"max_uncompressed_mib\":{\"type\":\"integer\",\"minimum\":1,\"maximum\":1024,\"default\":1024,\"description\":\"Cap on the bytes decompressed from the package (total and per part), in MiB. Lower only.\"}}}";

extern "C" fn import_schema() -> *const c_char {
    IMPORT_SCHEMA.as_ptr()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        // SAFETY: host-provided options pointer (or null).
        let opts = unsafe { options_json(opt) };
        match read::import(host, path, opts, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        }
    })
}

extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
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
        // SAFETY: host-provided NUL-terminated path (or null).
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
pub const ENTRY: PluginEntry =
    PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: MANIFEST };
