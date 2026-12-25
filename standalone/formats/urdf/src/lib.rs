//! URDF and SDFormat adapter for Bonewrite (RIG_API_VERSION 3, ADR-0059).
//!
//! Reading: `.urdf` (<http://wiki.ros.org/urdf/XML>) and SDFormat 1.6 to
//! 1.9 model and world files (<http://sdformat.org/spec>), parsed with
//! `quick-xml` into a bounded element tree ([`xml`]) and mapped onto one
//! skeleton per robot / model: links become bones (the joint origin is the
//! rest transform, Z-up converted to Y-up), joints become hinge / slider /
//! fixed / ball constraints, visuals become meshes bound rigidly to their
//! link. Mesh files (STL, OBJ, COLLADA) are imported with the built-in
//! importers through a capturing host ([`capture`]); primitives are
//! tessellated ([`prim`]). Writing: `.urdf`, or `.sdf` (SDF 1.9) when the
//! output has that extension, with OBJ visuals and textures as sibling
//! files ([`write`]). Xacro is not expanded. This rlib exposes [`ENTRY`]
//! for built-in registration; `formats/urdf/plugin` is the cdylib twin.

mod capture;
mod model;
mod prim;
mod read;
mod sdf;
mod urdf;
mod write;
mod xml;

#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.urdf";

pub use write::GENERATOR;

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.urdf".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// The first element of an XML document is `<robot` or `<sdf`.
fn sniff(head: &[u8]) -> i32 {
    let text = String::from_utf8_lossy(head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head));
    let mut rest: &str = &text;
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("<?") {
            let Some(end) = r.find("?>") else { return 0 };
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else { return 0 };
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<!") {
            let Some(end) = r.find('>') else { return 0 };
            rest = &r[end + 1..];
        } else {
            break;
        }
    }
    for tag in ["<robot", "<sdf"] {
        if let Some(r) = rest.strip_prefix(tag)
            && r.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/')
        {
            return 100;
        }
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"package_paths\":{\"type\":\"array\",\"items\":{\"type\":\"string\"},\"default\":[],\"description\":\"Folders searched for package://NAME/... and model://NAME/... URIs, relative to the imported file; they must lie below its folder (the host only grants reads there)\"}}}".as_ptr()
}
extern "C" fn export_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{\"mesh_uri_prefix\":{\"type\":\"string\",\"default\":\"\",\"description\":\"Prepended to the file names of the OBJ and texture files in the written URIs, e.g. package://my_robot/meshes/\"}}}".as_ptr()
}

extern "C" fn import(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        let options = unsafe { options_json(opt) };
        match read::import(host, path, options, scene) {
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
        // SAFETY: null or a valid options struct with a NUL-terminated string.
        let options = unsafe { opt.as_ref().and_then(|o| cstr_arg(o.options_json)) }.filter(|s| !s.trim().is_empty()).unwrap_or("{}");
        match write::export(host, scene, path, options) {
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
