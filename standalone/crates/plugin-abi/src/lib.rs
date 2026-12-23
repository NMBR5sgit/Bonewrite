//! Bonewrite plugin C ABI — `RIG_API_VERSION 1` (spec §9.7, plugin-abi
//! contract, ADR-0010). Mirrors `include/bonewrite_plugin.h`.
//!
//! Only C types cross the boundary. The host owns `RigScene` and `RigReport`
//! memory; plugins mutate/read them only through `RigHost` functions.
//! Pointers returned by host read functions stay valid until the plugin
//! call that obtained them returns.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void};

pub mod sdk;

pub const RIG_API_VERSION: u32 = 1;

// Plugin kinds (bitmask) — spec §9.4.
pub const RIG_KIND_IMPORTER: u32 = 1 << 0;
pub const RIG_KIND_EXPORTER: u32 = 1 << 1;
pub const RIG_KIND_RIG_TEMPLATE: u32 = 1 << 2;
pub const RIG_KIND_RIG_GENERATOR: u32 = 1 << 3;
pub const RIG_KIND_SKINNING_METHOD: u32 = 1 << 4;
pub const RIG_KIND_TEMPLATE_PACK: u32 = 1 << 5;
pub const RIG_KIND_RETARGETER: u32 = 1 << 6;
pub const RIG_KIND_VALIDATOR: u32 = 1 << 7;
pub const RIG_KIND_TOOL: u32 = 1 << 8;
pub const RIG_KIND_EXPORT_PRESET: u32 = 1 << 9;
pub const RIG_KIND_INTEGRATION: u32 = 1 << 10;
pub const RIG_KIND_SUGGESTER: u32 = 1 << 11;
pub const RIG_KIND_SCRIPT: u32 = 1 << 12;

// Return codes.
pub const RIG_OK: i32 = 0;
pub const RIG_ERR_INVALID: i32 = -1;
pub const RIG_ERR_NOT_FOUND: i32 = -2;
pub const RIG_ERR_IO: i32 = -3;
pub const RIG_ERR_PERMISSION: i32 = -4;
pub const RIG_ERR_CANCELLED: i32 = -5;
pub const RIG_ERR_FORMAT: i32 = -6;
pub const RIG_ERR_INTERNAL: i32 = -7;
pub const RIG_ERR_UNSUPPORTED: i32 = -8;

// Log levels.
pub const RIG_LOG_DEBUG: i32 = 0;
pub const RIG_LOG_INFO: i32 = 1;
pub const RIG_LOG_WARN: i32 = 2;
pub const RIG_LOG_ERROR: i32 = 3;

// Report categories / severities (format-adapter contract).
pub const RIG_CAT_READ: u32 = 0;
pub const RIG_CAT_CONVERTED: u32 = 1;
pub const RIG_CAT_APPROXIMATED: u32 = 2;
pub const RIG_CAT_DROPPED: u32 = 3;
pub const RIG_CAT_WARNING: u32 = 4;
pub const RIG_CAT_ERROR: u32 = 5;
pub const RIG_SEV_INFO: u32 = 0;
pub const RIG_SEV_LOW: u32 = 1;
pub const RIG_SEV_MEDIUM: u32 = 2;
pub const RIG_SEV_HIGH: u32 = 3;

// Vertex attribute kinds for scene_set/get_vertex_attr.
pub const RIG_ATTR_NORMAL: u32 = 1; // 3 floats
pub const RIG_ATTR_TANGENT: u32 = 2; // 4 floats
pub const RIG_ATTR_UV: u32 = 3; // 2 floats, `set` selects the UV set
pub const RIG_ATTR_COLOR: u32 = 4; // 4 floats, `set` selects the color set

/// Floats per vertex for an attribute kind (0 = unknown kind).
pub fn attr_components(kind: u32) -> usize {
    match kind {
        RIG_ATTR_NORMAL => 3,
        RIG_ATTR_TANGENT | RIG_ATTR_COLOR => 4,
        RIG_ATTR_UV => 2,
        _ => 0,
    }
}

/// Opaque host scene.
#[repr(C)]
pub struct RigScene {
    _private: [u8; 0],
}
/// Opaque host report (export pre-flight).
#[repr(C)]
pub struct RigReport {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RigTrs {
    pub t: [f64; 3],
    /// Quaternion x, y, z, w.
    pub r: [f64; 4],
    pub s: [f64; 3],
}

impl RigTrs {
    pub const IDENTITY: RigTrs = RigTrs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: [1.0; 3] };
}

#[repr(C)]
pub struct RigPluginInfo {
    pub api_version: u32,
    pub plugin_id: *const c_char,
    pub kinds: u32,
}
// SAFETY: plugin_id points to a 'static NUL-terminated string.
unsafe impl Sync for RigPluginInfo {}

#[repr(C)]
pub struct RigImportOptions {
    /// JSON object (UTF-8, NUL-terminated), never null ("{}" when empty).
    pub options_json: *const c_char,
}
#[repr(C)]
pub struct RigExportOptions {
    pub options_json: *const c_char,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigNode {
    pub name: *const c_char,
    /// Parent node handle or -1.
    pub parent: i32,
    pub local: RigTrs,
    /// Mesh handle or -1.
    pub mesh: i32,
    /// Skeleton handle or -1 (skeleton attached to this node).
    pub skeleton: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigMeshDesc {
    pub name: *const c_char,
    /// xyz per vertex.
    pub positions: *const f32,
    pub vertex_count: usize,
    /// Triangle list.
    pub indices: *const u32,
    pub index_count: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigMeshView {
    pub name: *const c_char,
    pub positions: *const f32,
    pub vertex_count: usize,
    pub indices: *const u32,
    pub index_count: usize,
    pub submesh_count: usize,
    pub morph_count: usize,
    pub uv_set_count: usize,
    pub color_set_count: usize,
    /// Skeleton handle of the skin binding or -1.
    pub skin_skeleton: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigMorphView {
    pub name: *const c_char,
    pub position_deltas: *const f32,
    /// May be null.
    pub normal_deltas: *const f32,
    pub vertex_count: usize,
    pub default_weight: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigSkeletonView {
    pub name: *const c_char,
    pub bone_count: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigBoneDesc {
    /// Stable id (unique within the skeleton).
    pub id: u32,
    /// Index of the parent bone (must be < own index) or -1.
    pub parent_index: i32,
    pub name: *const c_char,
    pub rest_local: RigTrs,
    pub bind_local: RigTrs,
    pub length: f64,
    pub roll: f64,
    pub deform: u32,
    /// Bone role code (0 = free; see bw_ir::BoneRole order).
    pub role: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigSkinDesc {
    /// Influence count per vertex (`vertex_count` entries).
    pub counts: *const u32,
    pub vertex_count: usize,
    /// Flattened bone indices / weights (`total` entries each).
    pub bones: *const u32,
    pub weights: *const f32,
    pub total: usize,
    /// Column-major 4x4 per bone (`ibm_count` * 16 doubles).
    pub inverse_bind_matrices: *const f64,
    pub ibm_count: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RigMaterialDesc {
    pub name: *const c_char,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
}

pub type RigProgressFn = extern "C" fn(fraction: f32, message: *const c_char);

/// Host services + scene API (passed to `rig_plugin_init` and every call).
#[repr(C)]
pub struct RigHost {
    pub api_version: u32,
    pub log: extern "C" fn(level: i32, message: *const c_char),
    pub alloc: extern "C" fn(size: usize) -> *mut c_void,
    pub free: extern "C" fn(ptr: *mut c_void),
    pub is_cancelled: extern "C" fn() -> i32,
    pub progress: RigProgressFn,
    pub read_file: extern "C" fn(path: *const c_char, out_data: *mut *mut u8, out_len: *mut usize) -> i32,
    pub write_file: extern "C" fn(path: *const c_char, data: *const u8, len: usize) -> i32,

    // ---- scene write
    pub scene_set_metadata: extern "C" fn(scene: *mut RigScene, key: *const c_char, value_json: *const c_char) -> i32,
    pub scene_add_node: extern "C" fn(scene: *mut RigScene, node: *const RigNode) -> i32,
    pub scene_add_mesh: extern "C" fn(scene: *mut RigScene, mesh: *const RigMeshDesc) -> i32,
    pub scene_set_vertex_attr:
        extern "C" fn(scene: *mut RigScene, mesh: i32, kind: u32, set: u32, data: *const f32, vertex_count: usize) -> i32,
    pub scene_add_submesh: extern "C" fn(scene: *mut RigScene, mesh: i32, start: u32, count: u32, material: i32) -> i32,
    pub scene_add_morph_target: extern "C" fn(
        scene: *mut RigScene,
        mesh: i32,
        name: *const c_char,
        position_deltas: *const f32,
        normal_deltas: *const f32,
        vertex_count: usize,
        default_weight: f32,
    ) -> i32,
    pub scene_add_skeleton: extern "C" fn(scene: *mut RigScene, name: *const c_char) -> i32,
    pub scene_add_bone: extern "C" fn(scene: *mut RigScene, skeleton: i32, bone: *const RigBoneDesc) -> i32,
    pub scene_set_skin_weights: extern "C" fn(scene: *mut RigScene, mesh: i32, skeleton: i32, skin: *const RigSkinDesc) -> i32,
    pub scene_add_material: extern "C" fn(scene: *mut RigScene, material: *const RigMaterialDesc) -> i32,
    pub scene_set_extension: extern "C" fn(scene: *mut RigScene, key: *const c_char, json: *const c_char) -> i32,
    pub scene_report:
        extern "C" fn(scene: *mut RigScene, category: u32, severity: u32, code: *const c_char, message: *const c_char),

    // ---- scene read
    pub scene_node_count: extern "C" fn(scene: *const RigScene) -> usize,
    pub scene_get_node: extern "C" fn(scene: *const RigScene, index: usize, out: *mut RigNode) -> i32,
    pub scene_mesh_count: extern "C" fn(scene: *const RigScene) -> usize,
    pub scene_get_mesh: extern "C" fn(scene: *const RigScene, index: usize, out: *mut RigMeshView) -> i32,
    pub scene_get_vertex_attr: extern "C" fn(
        scene: *const RigScene,
        mesh: usize,
        kind: u32,
        set: u32,
        out_data: *mut *const f32,
        out_vertex_count: *mut usize,
    ) -> i32,
    pub scene_get_submesh:
        extern "C" fn(scene: *const RigScene, mesh: usize, index: usize, start: *mut u32, count: *mut u32, material: *mut i32) -> i32,
    pub scene_get_morph: extern "C" fn(scene: *const RigScene, mesh: usize, index: usize, out: *mut RigMorphView) -> i32,
    pub scene_skeleton_count: extern "C" fn(scene: *const RigScene) -> usize,
    pub scene_get_skeleton: extern "C" fn(scene: *const RigScene, index: usize, out: *mut RigSkeletonView) -> i32,
    pub scene_get_bone: extern "C" fn(scene: *const RigScene, skeleton: usize, index: usize, out: *mut RigBoneDesc) -> i32,
    pub scene_get_skin: extern "C" fn(scene: *const RigScene, mesh: usize, out: *mut RigSkinDesc) -> i32,
    pub scene_material_count: extern "C" fn(scene: *const RigScene) -> usize,
    pub scene_get_material: extern "C" fn(scene: *const RigScene, index: usize, out: *mut RigMaterialDesc) -> i32,
    pub scene_extension_count: extern "C" fn(scene: *const RigScene) -> usize,
    pub scene_get_extension:
        extern "C" fn(scene: *const RigScene, index: usize, out_key: *mut *const c_char, out_json: *mut *const c_char) -> i32,
    pub scene_get_metadata: extern "C" fn(scene: *const RigScene, key: *const c_char, out_json: *mut *const c_char) -> i32,

    // ---- export pre-flight report
    pub report_add:
        extern "C" fn(report: *mut RigReport, category: u32, severity: u32, code: *const c_char, message: *const c_char),
}

#[repr(C)]
pub struct RigImporterV1 {
    pub can_read: extern "C" fn(head: *const u8, head_len: usize, ext: *const c_char) -> i32,
    pub probe: extern "C" fn(path: *const c_char, head: *const u8, head_len: usize) -> i32,
    pub read: extern "C" fn(h: *mut RigHost, path: *const c_char, opt: *const RigImportOptions, out_scene: *mut RigScene) -> i32,
    pub options_schema_json: extern "C" fn() -> *const c_char,
}

#[repr(C)]
pub struct RigExporterV1 {
    pub validate: extern "C" fn(h: *mut RigHost, scene: *const RigScene, out_report: *mut RigReport) -> i32,
    pub write: extern "C" fn(h: *mut RigHost, scene: *const RigScene, path: *const c_char, opt: *const RigExportOptions) -> i32,
    pub options_schema_json: extern "C" fn() -> *const c_char,
}

/// Exported symbol names (dynamic loading).
pub const SYM_PLUGIN_INFO: &[u8] = b"rig_plugin_info\0";
pub const SYM_PLUGIN_INIT: &[u8] = b"rig_plugin_init\0";
pub const SYM_PLUGIN_SHUTDOWN: &[u8] = b"rig_plugin_shutdown\0";
pub const SYM_GET_IMPORTER: &[u8] = b"rig_get_importer\0";
pub const SYM_GET_EXPORTER: &[u8] = b"rig_get_exporter\0";

pub type FnPluginInfo = extern "C" fn() -> *const RigPluginInfo;
pub type FnPluginInit = extern "C" fn(host: *mut RigHost) -> i32;
pub type FnPluginShutdown = extern "C" fn();
pub type FnGetImporter = extern "C" fn() -> *const RigImporterV1;
pub type FnGetExporter = extern "C" fn() -> *const RigExporterV1;

/// A plugin's entry points as plain function pointers — used both for
/// statically linked built-in plugins and by the `export_plugin!` macro.
#[derive(Clone, Copy)]
pub struct PluginEntry {
    pub info: FnPluginInfo,
    pub init: FnPluginInit,
    pub shutdown: FnPluginShutdown,
    pub get_importer: Option<FnGetImporter>,
    pub get_exporter: Option<FnGetExporter>,
    /// The plugin's `plugin.toml` text (built-ins embed it).
    pub manifest_toml: &'static str,
}

/// Emit the C ABI symbols for a plugin from a `PluginEntry` constant.
/// Use only in the thin `cdylib` crate of a plugin (avoids duplicate
/// symbols when several plugins are linked statically into one binary).
#[macro_export]
macro_rules! export_plugin {
    ($entry:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn rig_plugin_info() -> *const $crate::RigPluginInfo {
            ($entry.info)()
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn rig_plugin_init(host: *mut $crate::RigHost) -> i32 {
            ($entry.init)(host)
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn rig_plugin_shutdown() {
            ($entry.shutdown)()
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn rig_get_importer() -> *const $crate::RigImporterV1 {
            match $entry.get_importer {
                Some(f) => f(),
                None => std::ptr::null(),
            }
        }
        #[unsafe(no_mangle)]
        pub extern "C" fn rig_get_exporter() -> *const $crate::RigExporterV1 {
            match $entry.get_exporter {
                Some(f) => f(),
                None => std::ptr::null(),
            }
        }
    };
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use std::mem::{align_of, size_of};

    /// Pin the ABI layout on 64-bit targets: any change here is a breaking
    /// change and requires bumping RIG_API_VERSION (ADR-0010).
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn struct_layout_is_pinned() {
        assert_eq!(size_of::<RigTrs>(), 80);
        assert_eq!(size_of::<RigPluginInfo>(), 24);
        assert_eq!(size_of::<RigNode>(), 8 + 4 + 4 + 80 + 4 + 4);
        assert_eq!(size_of::<RigMeshDesc>(), 40);
        assert_eq!(size_of::<RigMeshView>(), 80);
        assert_eq!(size_of::<RigMorphView>(), 40);
        assert_eq!(size_of::<RigSkeletonView>(), 16);
        assert_eq!(size_of::<RigBoneDesc>(), 4 + 4 + 8 + 80 + 80 + 8 + 8 + 4 + 4);
        assert_eq!(size_of::<RigSkinDesc>(), 56);
        assert_eq!(size_of::<RigMaterialDesc>(), 32);
        assert_eq!(size_of::<RigImporterV1>(), 32);
        assert_eq!(size_of::<RigExporterV1>(), 24);
        // RigHost: u32 + pad, then 36 function pointers
        // (7 services + 12 scene-write + 16 scene-read + 1 report).
        assert_eq!(size_of::<RigHost>(), 8 + 36 * 8);
        assert_eq!(align_of::<RigHost>(), 8);
    }

    #[test]
    fn attr_components_known_kinds() {
        assert_eq!(attr_components(RIG_ATTR_NORMAL), 3);
        assert_eq!(attr_components(RIG_ATTR_TANGENT), 4);
        assert_eq!(attr_components(RIG_ATTR_UV), 2);
        assert_eq!(attr_components(RIG_ATTR_COLOR), 4);
        assert_eq!(attr_components(99), 0);
    }
}
