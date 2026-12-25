//! COLLADA 1.4.1 / 1.5 (`.dae`) importer and COLLADA 1.4.1 exporter for
//! Bonewrite (plugin ABI v2); the exporter is ADR-0060.
//!
//! An in-house reader over a bounded XML tree built with `quick-xml` (a
//! tokenizer only: UTF-8, no DTD entity expansion). The file is read through
//! `RigHost.read_file`, so the capability gate applies. The writer is in
//! `write` (mapping in its module docs). `formats/dae/plugin` is the cdylib twin.
//!
//! Mapping (details in the ADR draft of the import report):
//! * Space: `<asset><unit meter>` and `<up_axis>` (X/Y/Z_UP) are converted
//!   at the boundary to right-handed, Y-up metres with one basis change
//!   `C` (positions `C·p`, transforms `C·M·C⁻¹`), reported Converted.
//! * Geometry: `<mesh>` `<triangles>`, `<polylist>`, `<polygons>`,
//!   `<trifans>`, `<tristrips>` with VERTEX/POSITION, NORMAL, TEXCOORD and
//!   COLOR inputs. Every distinct index tuple becomes one vertex (first
//!   appearance order); polygons are fan-triangulated; each primitive is a
//!   submesh. UV v is flipped to the IR's top-left origin.
//! * Scene: the instanced visual scene's node tree (`<matrix>`,
//!   `<translate>`, `<rotate>`, `<scale>`, `<lookat>`, `<skew>` composed in
//!   document order; `<instance_node>` expanded with cycle detection).
//!   Non-joint nodes become IR nodes; skinned instances become identity
//!   root nodes (skinning is in scene space).
//! * Skins: JOINT nodes plus every node a skin binds form skeletons
//!   (connected groups). Rest pose = scene transforms; bind pose = the
//!   inverse of the skin's `INV_BIND_MATRIX`, which is kept exactly. The
//!   `bind_shape_matrix` is baked into the mesh. Weights are normalised.
//! * Morphs: `<morph>` NORMALIZED/RELATIVE targets become IR morph targets
//!   (position deltas; normal deltas when the target splits identically).
//! * Materials: common-profile diffuse colour (emission for `<constant>`)
//!   and transparency → base colour/alpha (alpha mode Blend when below 1);
//!   other parameters are kept in the extension bag. `<double_sided>` extras
//!   set the double-sided flag.
//! * Textures (ABI v2): `<texture>` in diffuse (emission for `<constant>`) →
//!   base-colour texture, in `emission` → emissive texture (factor 1), in
//!   `<bump>` → normal texture (Approximated). The chain sampler2D → surface
//!   (1.4.1) or instance_image (1.5) → `<image>` is followed; `wrap_s/t`
//!   and `minfilter/magfilter` become the sampler (BORDER is approximated
//!   by clamp). `texcoord` is resolved through `<bind_vertex_input>`
//!   (`input_set`) of the instance_material, else UV set 0. Images come from
//!   `<init_from>` (file read relative to the `.dae`) or an embedded hex
//!   payload, kept encoded. Paths that are URLs, drive or absolute paths or
//!   contain `..` are never read (`DAE_IMAGE_PATH_REJECTED`); an unreadable
//!   file keeps a pixel-less image (`DAE_IMAGE_MISSING`). Other texture
//!   slots (specular, ambient, ...) are Dropped.
//! * Animations (`anim`): channels that target a whole `<matrix>` (the node's
//!   only transform element) are retargeted to the IR local pose and
//!   decomposed to TRS keys; `id(i)` targets of a morph's MORPH_WEIGHT
//!   array become morph-weight channels. `<animation_clip>`s become clips;
//!   channels in no clip form one clip `animation`. Other targets
//!   (`translate`/`rotate`/element members) are reported Dropped.
//! * Cameras, lights, physics, kinematics and `<extra>` techniques are
//!   reported Dropped with names and counts.

mod doc;
mod geom;
mod read;
mod scene;
mod tally;
mod tex;
mod write;
mod xml;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tex_tests;
#[cfg(test)]
mod write_tests;

pub use write::{FIXED_TIME, GENERATOR};

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::ffi::c_char;

/// The package manifest (also shipped as `plugin.toml` next to the cdylib).
pub const MANIFEST: &str = include_str!("../plugin.toml");

/// Plugin id as declared in the manifest.
pub const PLUGIN_ID: &str = "bonewrite.dae";

static INFO: RigPluginInfo = RigPluginInfo {
    api_version: RIG_API_V2,
    plugin_id: c"bonewrite.dae".as_ptr(),
    kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER,
};

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {}

/// A `<COLLADA` root element early in an XML text.
fn sniff(head: &[u8]) -> i32 {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let first = text.iter().find(|b| !b.is_ascii_whitespace());
    if first != Some(&b'<') {
        return 0;
    }
    if text.windows(8).any(|w| w == b"<COLLADA") {
        return 90;
    }
    // XML whose root is beyond the sniffed head (long comments/prolog).
    if text.starts_with(b"<?xml") || text.trim_ascii_start().starts_with(b"<?xml") {
        5
    } else {
        0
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
    guard(|| (sniff(head(h, n)) > 5) as i32)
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
        // SAFETY: host-provided NUL-terminated path (or null).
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
    c"{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{}}".as_ptr()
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
    _opt: *const RigExportOptions,
) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else {
            return RIG_ERR_INVALID;
        };
        // SAFETY: host-provided NUL-terminated path (or null).
        let Some(path) = (unsafe { cstr_arg(path) }) else {
            return RIG_ERR_INVALID;
        };
        match write::export(host, scene, path) {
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
