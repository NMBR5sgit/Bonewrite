//! Alembic (`.abc`) importer and mesh-cache exporter for Bonewrite
//! (RIG_API_VERSION 3, ADR-0063, ADR-0065).
//!
//! Reading: an in-house Ogawa container reader ([`ogawa`]) and Alembic
//! archive layer ([`archive`]: objects, compound / scalar / array
//! properties, time samplings, metadata), written from the layout of the
//! BSD-3 Alembic reference implementation without copying code; bytes come
//! from `RigHost.read_file`, so the capability gate applies. Legacy HDF5
//! archives are detected by their signature and rejected with a clear
//! error. The schema mapping (xforms, polymeshes, SubD cages, face sets,
//! point caches) is in `read`.
//!
//! Writing (`write`): Alembic is a baked cache format, not a rig format, so
//! the exporter evaluates the scene with the rig engine (clip sampling,
//! constraints, morph targets, skinning) and writes the deformed meshes as
//! point-cache samples under their node transforms, through the
//! deterministic Ogawa writer ([`ogawa_write`]); the skeleton and rig are
//! not written and reported. Bytes go through `RigHost.write_file`.
//!
//! This rlib exposes [`ENTRY`] for built-in registration;
//! `formats/abc/plugin` is the cdylib twin.

pub mod archive;
pub mod ogawa;
pub mod ogawa_write;
mod read;
mod scene;
mod write;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;

pub use read::{MAX_MORPH_VERTICES, Options, PointCache, floor_index, xform_matrix};
pub use write::{Built, DEFAULT_FPS, EXPORT_SCHEMA, ExportOptions, GENERATOR, Issue, MAX_FRAMES, build, clip_fps, plan_issues};

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.abc";

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"bonewrite.abc".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

fn abc_ext(s: &str) -> bool {
    let s = s.trim_start_matches('.');
    s.eq_ignore_ascii_case("abc") || s.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("abc"))
}

/// `Ogawa` magic; an HDF5 signature only for `.abc` files (HDF5 is a generic
/// container), claimed so the importer can explain that it is unsupported.
fn sniff(head: &[u8], ext_or_path: &str) -> i32 {
    if head.starts_with(ogawa::MAGIC) {
        return 100;
    }
    if abc_ext(ext_or_path) && ogawa::is_hdf5(head) {
        return 80;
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
    "\"frame\":{\"type\":\"integer\",\"minimum\":0,\"default\":0,\"description\":\"Sample index read from animated geometry (point caches, changing topology); 0 = first sample, clamped to the last sample of each property. Transforms always use sample 0 as the rest pose and keep their animation\"},",
    "\"up_axis\":{\"type\":\"string\",\"enum\":[\"y\",\"z\"],\"default\":\"y\",\"description\":\"Up axis of the archive. Alembic stores none; Y-up is the convention (Blender, Maya and Houdini write Y-up). z converts a Z-up archive to Y-up\"},",
    "\"point_cache\":{\"type\":\"string\",\"enum\":[\"first_sample\",\"morphs\"],\"default\":\"first_sample\",\"description\":\"Animated points: first_sample imports the sample selected by frame; morphs adds one morph target per other sample with a linear weight channel (exact at the samples)\"}",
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

extern "C" fn export_schema() -> *const c_char {
    EXPORT_SCHEMA.as_ptr().cast()
}

extern "C" fn validate(h: *mut RigHost, scene: *const RigScene, report: *mut RigReport) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let reader = SceneReader::new(host, scene);
        for i in write::validate_issues(&reader) {
            host.report_add(report, i.category, i.severity, i.code, &i.message);
        }
        RIG_OK
    })
}

extern "C" fn export(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers; `RigExportOptions` has the layout
        // of `RigImportOptions` (`options_json`).
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
        let options = unsafe { options_json(opt.cast()) };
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
