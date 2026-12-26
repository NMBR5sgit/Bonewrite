//! Plugin-side safe SDK over the raw `RigHost` table.
//!
//! * [`guard`] wraps every `extern "C"` entry point so panics never cross
//!   the boundary (returns `RIG_ERR_INTERNAL`).
//! * [`Host`] — logging, cancellation, progress, capability-gated file I/O.
//! * [`SceneWriter`] / [`SceneReader`] — typed scene access. Slices returned
//!   by the reader borrow host memory that is valid for the current call.

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::*;

/// Run `f`, converting a panic into `RIG_ERR_INTERNAL`.
pub fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(RIG_ERR_INTERNAL)
}

/// Build a C string; interior NULs are replaced by U+FFFD so text is never
/// silently truncated.
pub fn c_string(s: &str) -> CString {
    CString::new(s.replace('\0', "\u{FFFD}")).expect("NULs replaced")
}

/// Borrow a NUL-terminated UTF-8 argument. `None` for null or invalid UTF-8.
///
/// # Safety
/// `p` must be null or point to a NUL-terminated string valid for `'a`.
pub unsafe fn cstr_arg<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller contract.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Owned copy of a possibly-null C string (lossy UTF-8).
///
/// # Safety
/// Same as [`cstr_arg`].
pub unsafe fn cstr_owned(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: caller contract.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The options JSON of an import/export call (`"{}"` when absent).
///
/// # Safety
/// `p` must be null or a valid `RigImportOptions`/`RigExportOptions` pointer
/// (both are layout-identical `{ const char* options_json }`).
pub unsafe fn options_json<'a>(p: *const RigImportOptions) -> &'a str {
    if p.is_null() {
        return "{}";
    }
    // SAFETY: caller contract.
    unsafe { cstr_arg((*p).options_json) }.unwrap_or("{}")
}

/// # Safety
/// `ptr` must be null (only when `n == 0`) or valid for `n` elements for `'a`.
unsafe fn slice<'a, T>(ptr: *const T, n: usize) -> &'a [T] {
    if ptr.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { std::slice::from_raw_parts(ptr, n) }
    }
}

fn check(code: i32) -> Result<i32, i32> {
    if code < 0 { Err(code) } else { Ok(code) }
}

// ------------------------------------------------------------------ host

#[derive(Clone, Copy)]
pub struct Host<'a> {
    raw: &'a RigHost,
}

impl<'a> Host<'a> {
    /// # Safety
    /// `h` must be null or a host table valid for `'a`.
    pub unsafe fn from_raw(h: *const RigHost) -> Option<Self> {
        // SAFETY: caller contract.
        let raw = unsafe { h.as_ref()? };
        api_version_supported(raw.api_version).then_some(Self { raw })
    }

    pub fn raw(&self) -> &'a RigHost {
        self.raw
    }
    /// The version the host table was built for (the plugin's declared one).
    pub fn version(&self) -> u32 {
        self.raw.api_version
    }
    /// `Err(RIG_ERR_UNSUPPORTED)` unless the table carries v2 functions
    /// (reading them from a v1 table would be out of bounds).
    pub fn require_v2(&self) -> Result<&'a RigHost, i32> {
        if self.raw.api_version >= RIG_API_V2 { Ok(self.raw) } else { Err(RIG_ERR_UNSUPPORTED) }
    }
    /// `Err(RIG_ERR_UNSUPPORTED)` unless the table carries v3 functions.
    pub fn require_v3(&self) -> Result<&'a RigHost, i32> {
        if self.raw.api_version >= RIG_API_V3 { Ok(self.raw) } else { Err(RIG_ERR_UNSUPPORTED) }
    }

    pub fn log(&self, level: i32, msg: &str) {
        let c = c_string(msg);
        (self.raw.log)(level, c.as_ptr());
    }
    pub fn is_cancelled(&self) -> bool {
        (self.raw.is_cancelled)() != 0
    }
    pub fn progress(&self, fraction: f32, msg: &str) {
        let c = c_string(msg);
        (self.raw.progress)(fraction.clamp(0.0, 1.0), c.as_ptr());
    }
    /// `Err(RIG_ERR_CANCELLED)` if the user cancelled — use with `?`.
    pub fn checkpoint(&self, fraction: f32, msg: &str) -> Result<(), i32> {
        if self.is_cancelled() {
            return Err(RIG_ERR_CANCELLED);
        }
        self.progress(fraction, msg);
        Ok(())
    }

    /// Read a whole file through the host (capability + path checked).
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, i32> {
        let c = c_string(path);
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0usize;
        check((self.raw.read_file)(c.as_ptr(), &mut data, &mut len))?;
        // SAFETY: host returned `len` bytes at `data` (or null when empty).
        let v = unsafe { slice(data as *const u8, len) }.to_vec();
        if !data.is_null() {
            (self.raw.free)(data as *mut c_void);
        }
        Ok(v)
    }

    pub fn write_file(&self, path: &str, data: &[u8]) -> Result<(), i32> {
        let c = c_string(path);
        check((self.raw.write_file)(c.as_ptr(), data.as_ptr(), data.len())).map(|_| ())
    }

    pub fn report_add(&self, report: *mut RigReport, category: u32, severity: u32, code: &str, msg: &str) {
        let (c, m) = (c_string(code), c_string(msg));
        (self.raw.report_add)(report, category, severity, c.as_ptr(), m.as_ptr());
    }
}

// ------------------------------------------------------------------ writer

/// Bone fields for [`SceneWriter::add_bone`].
#[derive(Debug, Clone)]
pub struct BoneArgs<'s> {
    pub id: u32,
    pub parent_index: i32,
    pub name: &'s str,
    pub rest_local: RigTrs,
    pub bind_local: RigTrs,
    pub length: f64,
    pub roll: f64,
    pub deform: bool,
    pub role: u32,
}

pub struct SceneWriter<'a> {
    host: Host<'a>,
    scene: *mut RigScene,
}

impl<'a> SceneWriter<'a> {
    pub fn new(host: Host<'a>, scene: *mut RigScene) -> Self {
        Self { host, scene }
    }
    pub fn host(&self) -> Host<'a> {
        self.host
    }

    pub fn set_metadata(&mut self, key: &str, value_json: &str) -> Result<(), i32> {
        let (k, v) = (c_string(key), c_string(value_json));
        check((self.host.raw.scene_set_metadata)(self.scene, k.as_ptr(), v.as_ptr())).map(|_| ())
    }

    pub fn add_node(&mut self, name: &str, parent: i32, local: RigTrs, mesh: i32, skeleton: i32) -> Result<i32, i32> {
        let n = c_string(name);
        let node = RigNode { name: n.as_ptr(), parent, local, mesh, skeleton };
        check((self.host.raw.scene_add_node)(self.scene, &node))
    }

    pub fn add_mesh(&mut self, name: &str, positions: &[[f32; 3]], indices: &[u32]) -> Result<i32, i32> {
        let n = c_string(name);
        let d = RigMeshDesc {
            name: n.as_ptr(),
            positions: positions.as_ptr() as *const f32,
            vertex_count: positions.len(),
            indices: indices.as_ptr(),
            index_count: indices.len(),
        };
        check((self.host.raw.scene_add_mesh)(self.scene, &d))
    }

    /// `data` is flat floats; its length must be `vertex_count * components`.
    pub fn set_vertex_attr(&mut self, mesh: i32, kind: u32, set: u32, data: &[f32]) -> Result<(), i32> {
        let comps = attr_components(kind);
        if comps == 0 || !data.len().is_multiple_of(comps) {
            return Err(RIG_ERR_INVALID);
        }
        check((self.host.raw.scene_set_vertex_attr)(self.scene, mesh, kind, set, data.as_ptr(), data.len() / comps)).map(|_| ())
    }

    pub fn add_submesh(&mut self, mesh: i32, start: u32, count: u32, material: i32) -> Result<i32, i32> {
        check((self.host.raw.scene_add_submesh)(self.scene, mesh, start, count, material))
    }

    pub fn add_morph(
        &mut self,
        mesh: i32,
        name: &str,
        position_deltas: &[[f32; 3]],
        normal_deltas: Option<&[[f32; 3]]>,
        default_weight: f32,
    ) -> Result<i32, i32> {
        if normal_deltas.is_some_and(|n| n.len() != position_deltas.len()) {
            return Err(RIG_ERR_INVALID);
        }
        let n = c_string(name);
        let nd = normal_deltas.map_or(std::ptr::null(), |n| n.as_ptr() as *const f32);
        check((self.host.raw.scene_add_morph_target)(
            self.scene,
            mesh,
            n.as_ptr(),
            position_deltas.as_ptr() as *const f32,
            nd,
            position_deltas.len(),
            default_weight,
        ))
    }

    pub fn add_skeleton(&mut self, name: &str) -> Result<i32, i32> {
        let n = c_string(name);
        check((self.host.raw.scene_add_skeleton)(self.scene, n.as_ptr()))
    }

    pub fn add_bone(&mut self, skeleton: i32, b: &BoneArgs<'_>) -> Result<i32, i32> {
        let n = c_string(b.name);
        let d = RigBoneDesc {
            id: b.id,
            parent_index: b.parent_index,
            name: n.as_ptr(),
            rest_local: b.rest_local,
            bind_local: b.bind_local,
            length: b.length,
            roll: b.roll,
            deform: b.deform as u32,
            role: b.role,
        };
        check((self.host.raw.scene_add_bone)(self.scene, skeleton, &d))
    }

    /// Flattened influences: `counts[v]` entries per vertex in `bones`/`weights`.
    pub fn set_skin(
        &mut self,
        mesh: i32,
        skeleton: i32,
        counts: &[u32],
        bones: &[u32],
        weights: &[f32],
        inverse_bind_matrices: &[[f64; 16]],
    ) -> Result<(), i32> {
        let total: u64 = counts.iter().map(|&c| c as u64).sum();
        if bones.len() != weights.len() || total != bones.len() as u64 {
            return Err(RIG_ERR_INVALID);
        }
        let d = RigSkinDesc {
            counts: counts.as_ptr(),
            vertex_count: counts.len(),
            bones: bones.as_ptr(),
            weights: weights.as_ptr(),
            total: bones.len(),
            inverse_bind_matrices: inverse_bind_matrices.as_ptr() as *const f64,
            ibm_count: inverse_bind_matrices.len(),
        };
        check((self.host.raw.scene_set_skin_weights)(self.scene, mesh, skeleton, &d)).map(|_| ())
    }

    pub fn add_material(&mut self, name: &str, base_color: [f32; 4], metallic: f32, roughness: f32) -> Result<i32, i32> {
        let n = c_string(name);
        let d = RigMaterialDesc { name: n.as_ptr(), base_color, metallic, roughness };
        check((self.host.raw.scene_add_material)(self.scene, &d))
    }

    pub fn set_extension(&mut self, key: &str, json: &str) -> Result<(), i32> {
        let (k, j) = (c_string(key), c_string(json));
        check((self.host.raw.scene_set_extension)(self.scene, k.as_ptr(), j.as_ptr())).map(|_| ())
    }

    /// Append an entry to the import fidelity report.
    pub fn report(&mut self, category: u32, severity: u32, code: &str, msg: &str) {
        let (c, m) = (c_string(code), c_string(msg));
        (self.host.raw.scene_report)(self.scene, category, severity, c.as_ptr(), m.as_ptr());
    }

    // ---- v2 (each returns Err(RIG_ERR_UNSUPPORTED) on a v1 host table)

    /// Add an encoded image; returns its handle.
    pub fn add_image(&mut self, image: &ImageInfo<'_>) -> Result<i32, i32> {
        let raw = self.host.require_v2()?;
        let (n, m) = (c_string(&image.name), c_string(&image.mime_type));
        let u = image.uri.as_deref().map(c_string);
        let d = RigImageDesc {
            name: n.as_ptr(),
            mime_type: m.as_ptr(),
            data: image.data.as_ptr(),
            data_len: image.data.len(),
            uri: u.as_ref().map_or(std::ptr::null(), |u| u.as_ptr()),
        };
        check((raw.scene_add_image)(self.scene, &d))
    }
    pub fn set_material_texture(&mut self, material: i32, slot: u32, texture: &RigTextureDesc) -> Result<(), i32> {
        let raw = self.host.require_v2()?;
        check((raw.scene_set_material_texture)(self.scene, material, slot, texture)).map(|_| ())
    }
    pub fn set_material_ext(&mut self, material: i32, ext: &RigMaterialExt) -> Result<(), i32> {
        let raw = self.host.require_v2()?;
        check((raw.scene_set_material_ext)(self.scene, material, ext)).map(|_| ())
    }
    /// Add an empty clip; returns its handle.
    pub fn add_animation(&mut self, name: &str) -> Result<i32, i32> {
        let raw = self.host.require_v2()?;
        let n = c_string(name);
        check((raw.scene_add_animation)(self.scene, n.as_ptr()))
    }
    pub fn add_anim_channel(&mut self, clip: i32, ch: &ChannelInfo<'_>) -> Result<i32, i32> {
        let raw = self.host.require_v2()?;
        let d = RigAnimChannelDesc {
            target_kind: ch.target_kind,
            target: ch.target,
            bone: ch.bone,
            path: ch.path,
            interpolation: ch.interpolation,
            reserved: 0,
            times: ch.times.as_ptr(),
            key_count: ch.times.len(),
            values: ch.values.as_ptr(),
            value_count: ch.values.len(),
        };
        check((raw.scene_add_anim_channel)(self.scene, clip, &d))
    }

    // ---- v3 (Err(RIG_ERR_UNSUPPORTED) on a v1 or v2 host table)

    /// Merge rig data JSON (`"schema": "bonewrite.rig/1"`,
    /// docs/RIG_DATA_JSON.md) into the scene. `Err(RIG_ERR_INVALID)` when
    /// any part was rejected; the valid parts are applied anyway and every
    /// rejected part is in the import report.
    pub fn set_rig_json(&mut self, json: &str) -> Result<(), i32> {
        let raw = self.host.require_v3()?;
        let j = c_string(json);
        check((raw.scene_set_rig_json)(self.scene, j.as_ptr())).map(|_| ())
    }
}

/// v2 image (owned strings; bytes borrowed).
#[derive(Debug, Clone, PartialEq)]
pub struct ImageInfo<'a> {
    pub name: String,
    pub mime_type: String,
    pub data: &'a [u8],
    pub uri: Option<String>,
}

/// v2 animation channel (see [`RigAnimChannelDesc`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelInfo<'a> {
    pub target_kind: u32,
    pub target: i32,
    pub bone: i32,
    pub path: u32,
    pub interpolation: u32,
    pub times: &'a [f32],
    pub values: &'a [f32],
}

// ------------------------------------------------------------------ reader

#[derive(Debug, Clone, PartialEq)]
pub struct NodeInfo {
    pub name: String,
    pub parent: i32,
    pub local: RigTrs,
    pub mesh: i32,
    pub skeleton: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct MeshInfo<'a> {
    pub positions: &'a [[f32; 3]],
    pub indices: &'a [u32],
    pub submesh_count: usize,
    pub morph_count: usize,
    pub uv_set_count: usize,
    pub color_set_count: usize,
    pub skin_skeleton: i32,
}

#[derive(Debug, Clone)]
pub struct MorphInfo<'a> {
    pub name: String,
    pub position_deltas: &'a [[f32; 3]],
    pub normal_deltas: Option<&'a [[f32; 3]]>,
    pub default_weight: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoneInfo {
    pub id: u32,
    pub parent_index: i32,
    pub name: String,
    pub rest_local: RigTrs,
    pub bind_local: RigTrs,
    pub length: f64,
    pub roll: f64,
    pub deform: bool,
    pub role: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct SkinInfo<'a> {
    pub counts: &'a [u32],
    pub bones: &'a [u32],
    pub weights: &'a [f32],
    pub inverse_bind_matrices: &'a [[f64; 16]],
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialInfo {
    pub name: String,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
}

pub struct SceneReader<'a> {
    host: Host<'a>,
    scene: *const RigScene,
}

impl<'a> SceneReader<'a> {
    pub fn new(host: Host<'a>, scene: *const RigScene) -> Self {
        Self { host, scene }
    }
    pub fn host(&self) -> Host<'a> {
        self.host
    }

    pub fn node_count(&self) -> usize {
        (self.host.raw.scene_node_count)(self.scene)
    }
    pub fn node(&self, i: usize) -> Option<NodeInfo> {
        let mut o = RigNode { name: std::ptr::null(), parent: -1, local: RigTrs::IDENTITY, mesh: -1, skeleton: -1 };
        check((self.host.raw.scene_get_node)(self.scene, i, &mut o)).ok()?;
        // SAFETY: host strings are valid for this call.
        Some(NodeInfo { name: unsafe { cstr_owned(o.name) }, parent: o.parent, local: o.local, mesh: o.mesh, skeleton: o.skeleton })
    }

    pub fn mesh_count(&self) -> usize {
        (self.host.raw.scene_mesh_count)(self.scene)
    }
    pub fn mesh_name(&self, i: usize) -> Option<String> {
        let v = self.mesh_view(i)?;
        // SAFETY: host string valid for this call.
        Some(unsafe { cstr_owned(v.name) })
    }
    fn mesh_view(&self, i: usize) -> Option<RigMeshView> {
        let mut o = RigMeshView {
            name: std::ptr::null(),
            positions: std::ptr::null(),
            vertex_count: 0,
            indices: std::ptr::null(),
            index_count: 0,
            submesh_count: 0,
            morph_count: 0,
            uv_set_count: 0,
            color_set_count: 0,
            skin_skeleton: -1,
        };
        check((self.host.raw.scene_get_mesh)(self.scene, i, &mut o)).ok()?;
        Some(o)
    }
    pub fn mesh(&self, i: usize) -> Option<MeshInfo<'a>> {
        let o = self.mesh_view(i)?;
        // SAFETY: host guarantees sizes; memory valid for the current call.
        unsafe {
            Some(MeshInfo {
                positions: slice(o.positions as *const [f32; 3], o.vertex_count),
                indices: slice(o.indices, o.index_count),
                submesh_count: o.submesh_count,
                morph_count: o.morph_count,
                uv_set_count: o.uv_set_count,
                color_set_count: o.color_set_count,
                skin_skeleton: o.skin_skeleton,
            })
        }
    }
    /// Flat floats (`vertex_count * attr_components(kind)`), `None` if absent.
    pub fn vertex_attr(&self, mesh: usize, kind: u32, set: u32) -> Option<&'a [f32]> {
        let (mut p, mut n): (*const f32, usize) = (std::ptr::null(), 0);
        check((self.host.raw.scene_get_vertex_attr)(self.scene, mesh, kind, set, &mut p, &mut n)).ok()?;
        // SAFETY: host guarantees n vertices of `kind`.
        Some(unsafe { slice(p, n * attr_components(kind)) })
    }
    /// (start, count, material or -1)
    pub fn submesh(&self, mesh: usize, i: usize) -> Option<(u32, u32, i32)> {
        let (mut s, mut c, mut m) = (0u32, 0u32, -1i32);
        check((self.host.raw.scene_get_submesh)(self.scene, mesh, i, &mut s, &mut c, &mut m)).ok()?;
        Some((s, c, m))
    }
    pub fn morph(&self, mesh: usize, i: usize) -> Option<MorphInfo<'a>> {
        let mut o = RigMorphView {
            name: std::ptr::null(),
            position_deltas: std::ptr::null(),
            normal_deltas: std::ptr::null(),
            vertex_count: 0,
            default_weight: 0.0,
        };
        check((self.host.raw.scene_get_morph)(self.scene, mesh, i, &mut o)).ok()?;
        // SAFETY: host guarantees sizes; memory valid for the current call.
        unsafe {
            Some(MorphInfo {
                name: cstr_owned(o.name),
                position_deltas: slice(o.position_deltas as *const [f32; 3], o.vertex_count),
                normal_deltas: (!o.normal_deltas.is_null())
                    .then(|| slice(o.normal_deltas as *const [f32; 3], o.vertex_count)),
                default_weight: o.default_weight,
            })
        }
    }

    pub fn skeleton_count(&self) -> usize {
        (self.host.raw.scene_skeleton_count)(self.scene)
    }
    /// (name, bone_count)
    pub fn skeleton(&self, i: usize) -> Option<(String, usize)> {
        let mut o = RigSkeletonView { name: std::ptr::null(), bone_count: 0 };
        check((self.host.raw.scene_get_skeleton)(self.scene, i, &mut o)).ok()?;
        // SAFETY: host string valid for this call.
        Some((unsafe { cstr_owned(o.name) }, o.bone_count))
    }
    pub fn bone(&self, skeleton: usize, i: usize) -> Option<BoneInfo> {
        let mut o = RigBoneDesc {
            id: 0,
            parent_index: -1,
            name: std::ptr::null(),
            rest_local: RigTrs::IDENTITY,
            bind_local: RigTrs::IDENTITY,
            length: 0.0,
            roll: 0.0,
            deform: 0,
            role: 0,
        };
        check((self.host.raw.scene_get_bone)(self.scene, skeleton, i, &mut o)).ok()?;
        Some(BoneInfo {
            id: o.id,
            parent_index: o.parent_index,
            // SAFETY: host string valid for this call.
            name: unsafe { cstr_owned(o.name) },
            rest_local: o.rest_local,
            bind_local: o.bind_local,
            length: o.length,
            roll: o.roll,
            deform: o.deform != 0,
            role: o.role,
        })
    }
    pub fn skin(&self, mesh: usize) -> Option<SkinInfo<'a>> {
        let mut o = RigSkinDesc {
            counts: std::ptr::null(),
            vertex_count: 0,
            bones: std::ptr::null(),
            weights: std::ptr::null(),
            total: 0,
            inverse_bind_matrices: std::ptr::null(),
            ibm_count: 0,
        };
        check((self.host.raw.scene_get_skin)(self.scene, mesh, &mut o)).ok()?;
        // SAFETY: host guarantees sizes; memory valid for the current call.
        unsafe {
            Some(SkinInfo {
                counts: slice(o.counts, o.vertex_count),
                bones: slice(o.bones, o.total),
                weights: slice(o.weights, o.total),
                inverse_bind_matrices: slice(o.inverse_bind_matrices as *const [f64; 16], o.ibm_count),
            })
        }
    }

    pub fn material_count(&self) -> usize {
        (self.host.raw.scene_material_count)(self.scene)
    }
    pub fn material(&self, i: usize) -> Option<MaterialInfo> {
        let mut o = RigMaterialDesc { name: std::ptr::null(), base_color: [0.0; 4], metallic: 0.0, roughness: 0.0 };
        check((self.host.raw.scene_get_material)(self.scene, i, &mut o)).ok()?;
        // SAFETY: host string valid for this call.
        Some(MaterialInfo { name: unsafe { cstr_owned(o.name) }, base_color: o.base_color, metallic: o.metallic, roughness: o.roughness })
    }

    pub fn extension_count(&self) -> usize {
        (self.host.raw.scene_extension_count)(self.scene)
    }
    /// (key, json)
    pub fn extension(&self, i: usize) -> Option<(String, String)> {
        let (mut k, mut j): (*const c_char, *const c_char) = (std::ptr::null(), std::ptr::null());
        check((self.host.raw.scene_get_extension)(self.scene, i, &mut k, &mut j)).ok()?;
        // SAFETY: host strings valid for this call.
        Some(unsafe { (cstr_owned(k), cstr_owned(j)) })
    }
    pub fn metadata(&self, key: &str) -> Option<String> {
        let c = c_string(key);
        let mut j: *const c_char = std::ptr::null();
        check((self.host.raw.scene_get_metadata)(self.scene, c.as_ptr(), &mut j)).ok()?;
        // SAFETY: host string valid for this call.
        Some(unsafe { cstr_owned(j) })
    }

    // ---- v2 (empty / None on a v1 host table)

    pub fn image_count(&self) -> usize {
        self.host.require_v2().map_or(0, |raw| (raw.scene_image_count)(self.scene))
    }
    pub fn image(&self, i: usize) -> Option<ImageInfo<'a>> {
        let raw = self.host.require_v2().ok()?;
        let mut o = RigImageDesc { name: std::ptr::null(), mime_type: std::ptr::null(), data: std::ptr::null(), data_len: 0, uri: std::ptr::null() };
        check((raw.scene_get_image)(self.scene, i, &mut o)).ok()?;
        // SAFETY: host strings and bytes valid for this call.
        unsafe {
            Some(ImageInfo {
                name: cstr_owned(o.name),
                mime_type: cstr_owned(o.mime_type),
                data: slice(o.data, o.data_len),
                uri: (!o.uri.is_null()).then(|| cstr_owned(o.uri)),
            })
        }
    }
    /// The texture in `slot` (`RIG_TEX_*`), `None` when the slot is empty.
    pub fn material_texture(&self, material: usize, slot: u32) -> Option<RigTextureDesc> {
        let raw = self.host.require_v2().ok()?;
        let mut o = RigTextureDesc::new(-1);
        check((raw.scene_get_material_texture)(self.scene, material, slot, &mut o)).ok()?;
        Some(o)
    }
    pub fn material_ext(&self, material: usize) -> Option<RigMaterialExt> {
        let raw = self.host.require_v2().ok()?;
        let mut o = RigMaterialExt::default();
        check((raw.scene_get_material_ext)(self.scene, material, &mut o)).ok()?;
        Some(o)
    }
    pub fn animation_count(&self) -> usize {
        self.host.require_v2().map_or(0, |raw| (raw.scene_animation_count)(self.scene))
    }
    /// (name, channel_count)
    pub fn animation(&self, i: usize) -> Option<(String, usize)> {
        let raw = self.host.require_v2().ok()?;
        let (mut n, mut c): (*const c_char, usize) = (std::ptr::null(), 0);
        check((raw.scene_get_animation)(self.scene, i, &mut n, &mut c)).ok()?;
        // SAFETY: host string valid for this call.
        Some((unsafe { cstr_owned(n) }, c))
    }
    pub fn anim_channel(&self, clip: usize, i: usize) -> Option<ChannelInfo<'a>> {
        let raw = self.host.require_v2().ok()?;
        let mut o = RigAnimChannelDesc {
            target_kind: 0,
            target: -1,
            bone: -1,
            path: 0,
            interpolation: 0,
            reserved: 0,
            times: std::ptr::null(),
            key_count: 0,
            values: std::ptr::null(),
            value_count: 0,
        };
        check((raw.scene_get_anim_channel)(self.scene, clip, i, &mut o)).ok()?;
        // SAFETY: host guarantees sizes; memory valid for the current call.
        unsafe {
            Some(ChannelInfo {
                target_kind: o.target_kind,
                target: o.target,
                bone: o.bone,
                path: o.path,
                interpolation: o.interpolation,
                times: slice(o.times, o.key_count),
                values: slice(o.values, o.value_count),
            })
        }
    }

    // ---- v3 (None on a v1 or v2 host table)

    /// The scene's rig data as JSON text (`"schema": "bonewrite.rig/1"`,
    /// docs/RIG_DATA_JSON.md). Parse it with any JSON library.
    pub fn rig_json(&self) -> Option<String> {
        let raw = self.host.require_v3().ok()?;
        let mut j: *const c_char = std::ptr::null();
        check((raw.scene_get_rig_json)(self.scene, &mut j)).ok()?;
        // SAFETY: host string valid for this call.
        Some(unsafe { cstr_owned(j) })
    }
}

// ------------------------------------------------------------------ v4 suggester

/// Keeps a suggester's returned JSON alive as the v4 ownership rule needs:
/// valid until the next call into the plugin. Use one `static` slot per
/// plugin; [`SuggestionSlot::hand_out`] replaces the previous string.
pub struct SuggestionSlot(std::sync::Mutex<Option<CString>>);

impl SuggestionSlot {
    pub const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    /// Store `json` and point `*out` at it. `RIG_ERR_INVALID` when `out` is null.
    ///
    /// # Safety
    /// `out` is null or valid for writing one pointer (the host's
    /// `out_suggestion_json` argument is).
    pub unsafe fn hand_out(&self, json: &str, out: *mut *const c_char) -> i32 {
        if out.is_null() {
            return RIG_ERR_INVALID;
        }
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let c = g.insert(c_string(json));
        // SAFETY: `out` is non-null and writable (caller contract).
        unsafe { *out = c.as_ptr() };
        RIG_OK
    }

    /// Release the string (call from `rig_plugin_shutdown`).
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Default for SuggestionSlot {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_catches_panics() {
        assert_eq!(guard(|| 3), 3);
        assert_eq!(guard(|| panic!("boom")), RIG_ERR_INTERNAL);
    }

    #[test]
    fn c_string_never_truncates() {
        let c = c_string("a\0b");
        assert_eq!(c.to_str().unwrap(), "a\u{FFFD}b");
    }

    #[test]
    fn cstr_helpers_handle_null_and_bad_utf8() {
        // SAFETY: null and valid static C strings.
        unsafe {
            assert_eq!(cstr_arg(std::ptr::null()), None);
            assert_eq!(cstr_owned(std::ptr::null()), "");
            assert_eq!(cstr_arg(c"hi".as_ptr()), Some("hi"));
            let bad = [0xFFu8, 0];
            assert_eq!(cstr_arg(bad.as_ptr() as *const c_char), None);
            assert_eq!(cstr_owned(bad.as_ptr() as *const c_char), "\u{FFFD}");
            assert_eq!(options_json(std::ptr::null()), "{}");
            let o = RigImportOptions { options_json: c"{\"a\":1}".as_ptr() };
            assert_eq!(options_json(&o), "{\"a\":1}");
            let o = RigImportOptions { options_json: std::ptr::null() };
            assert_eq!(options_json(&o), "{}");
        }
    }

    #[test]
    fn suggestion_slot_keeps_the_last_string() {
        static SLOT: SuggestionSlot = SuggestionSlot::new();
        let mut out: *const c_char = std::ptr::null();
        // SAFETY: null, or a local pointer slot.
        let give = |json: &str, out: *mut *const c_char| unsafe { SLOT.hand_out(json, out) };
        assert_eq!(give("{\"a\":1}", std::ptr::null_mut()), RIG_ERR_INVALID);
        assert_eq!(give("{\"a\":1}", &mut out), RIG_OK);
        // SAFETY: the slot keeps the string alive until the next hand_out.
        assert_eq!(unsafe { cstr_arg(out) }, Some("{\"a\":1}"));
        assert_eq!(give("{}", &mut out), RIG_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { cstr_arg(out) }, Some("{}"));
        SLOT.clear();
    }

    #[test]
    fn host_rejects_null() {
        // Wrong-version rejection is exercised with a real host table in bw_plugin_host.
        // SAFETY: null is allowed.
        assert!(unsafe { Host::from_raw(std::ptr::null()) }.is_none());
    }
}
