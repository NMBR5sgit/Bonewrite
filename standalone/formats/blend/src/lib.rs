//! Blender (`.blend`) importer for Bonewrite (RIG_API_VERSION 3, ADR-0068).
//!
//! An in-house reader: the file container ([`file`]: header, block heads,
//! gzip / zstd decompression), the file's own struct catalogue ([`sdna`])
//! and typed views over the blocks ([`view`]) are written from format
//! facts verified on real files (listed in the ADR); every struct field is
//! looked up by name in the file's SDNA, so files from Blender 2.80 to 5.x
//! are read with the same code. Blender is never run or linked and no
//! Blender source is used. The scene mapping (objects, meshes, armatures,
//! skin weights, shape keys, actions, materials, images) is in `read`;
//! everything without an IR equivalent is reported by name.
//!
//! Import only. This rlib exposes [`ENTRY`] for built-in registration;
//! `formats/blend/plugin` is the cdylib twin.

pub mod anim;
pub mod file;
pub mod material;
pub mod mesh;
mod read;
pub mod sdna;
pub mod view;

#[cfg(test)]
mod tests;

pub use read::{MAX_FRAMES, Options};

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.blend";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.blend".as_ptr(), kinds: RIG_KIND_IMPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

fn blend_ext(s: &str) -> bool {
    let s = s.trim_start_matches('.');
    s.eq_ignore_ascii_case("blend") || s.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("blend"))
}

/// `BLENDER` magic; a gzip or zstd stream only with the `.blend` extension
/// (both are generic containers).
fn sniff(head: &[u8], ext_or_path: &str) -> i32 {
    if head.starts_with(b"BLENDER") {
        return 100;
    }
    if blend_ext(ext_or_path) && file::Compression::of(head) != file::Compression::None {
        return 90;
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

extern "C" fn can_read(h: *const u8, n: usize, ext: *const c_char) -> i32 {
    // SAFETY: host-provided C string (or null).
    guard(|| (sniff(head(h, n), unsafe { cstr_arg(ext) }.unwrap_or("")) > 0) as i32)
}
extern "C" fn probe(path: *const c_char, h: *const u8, n: usize) -> i32 {
    // SAFETY: host-provided C string (or null).
    guard(|| sniff(head(h, n), unsafe { cstr_arg(path) }.unwrap_or("")))
}

/// Import options (every property has a default, so `{}` is valid).
pub const IMPORT_SCHEMA: &str = concat!(
    "{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{",
    "\"apply_unit_scale\":{\"type\":\"boolean\",\"default\":true,\"description\":\"Scale by the scene's unit scale (Scene > Units > Unit Scale) so the result is in metres; false treats one Blender unit as one metre\"},",
    "\"animations\":{\"type\":\"boolean\",\"default\":true,\"description\":\"Import the actions assigned to objects, armatures and shape keys as clips\"}",
    "}}\0"
);

extern "C" fn import_schema() -> *const c_char {
    IMPORT_SCHEMA.as_ptr().cast()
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
