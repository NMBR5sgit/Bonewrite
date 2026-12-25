//! X3D / VRML importer for Bonewrite (RIG_API_VERSION 3, ADR-0062).
//!
//! Reads X3D 3.x and 4.0 scenes (ISO/IEC 19775-1) in the XML encoding
//! (`.x3d`, ISO/IEC 19776-1, parsed with `quick-xml` into a bounded tree,
//! [`tree`]), the ClassicVRML encoding (`.x3dv`, ISO/IEC 19776-2) and
//! VRML97 (`.wrl`, ISO/IEC 14772-1) with an own tokenizer ([`classic`]),
//! the X3D JSON encoding (`.x3dj`), and the gzip forms `.x3dz`, `.x3dvz`,
//! `.wrz`. Transform hierarchies become nodes, polygon / triangle sets,
//! ElevationGrid and the primitives become meshes ([`geom`], [`prim`]),
//! HAnimHumanoids become skeletons with skin weights ([`read`],
//! [`hanim`]). The X3D binary encoding (`.x3db`) and VRML 1.0 are
//! recognised and reported as unsupported. Import only: there is no
//! exporter. This rlib exposes [`ENTRY`] for built-in registration;
//! `formats/x3d/plugin` is the cdylib twin.

mod classic;
mod geom;
mod hanim;
mod prim;
mod read;
mod tree;

#[cfg(test)]
mod tests;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.x3d";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.x3d".as_ptr(), kinds: RIG_KIND_IMPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// Confidence that `head` (the first bytes of a file) is X3D / VRML97.
/// Gzip heads are inflated as far as they go. VRML 1.0 and the binary
/// encoding are claimed too, so the import reports why they fail.
fn sniff(head: &[u8]) -> i32 {
    let inflated;
    let h = if read::is_gzip(head) {
        inflated = read::gunzip(head, 1 << 20, true).unwrap_or_default();
        &inflated[..]
    } else {
        head
    };
    match read::kind(h) {
        read::Kind::Xml | read::Kind::Classic | read::Kind::Vrml97 | read::Kind::Json => 100,
        read::Kind::Binary => 90,
        read::Kind::Vrml1 => 60,
        read::Kind::Unknown => 0,
    }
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

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: import_schema };

extern "C" fn get_importer() -> *const RigImporterV1 {
    &IMPORTER
}

/// Entry points for static registration and for `export_plugin!`.
pub const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: None, manifest_toml: MANIFEST };
