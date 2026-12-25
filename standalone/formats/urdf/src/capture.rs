//! Running a built-in mesh importer (STL, OBJ, COLLADA) on a file a URDF
//! or SDF visual names, through a capturing host table (ADR-0059).
//!
//! The plugin ABI has no "import another file" service, so the URDF
//! plugin links `fmt_stl`, `fmt_obj` and `fmt_dae` and calls their
//! importer entry points with a [`RigHost`] of its own. Services (log,
//! cancel, progress, read_file, alloc/free) go to the real host, so the
//! capability gate and read roots apply unchanged; `write_file` is denied;
//! every scene call is recorded here instead of touching the real scene.
//! The caller then places the captured geometry on the link and replays
//! the materials and images it uses into the real scene.

use bw_plugin_abi::sdk::{c_string, cstr_owned};
use bw_plugin_abi::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_void};

#[derive(Debug, Clone, Default)]
pub struct CapMesh {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub normals: Option<Vec<[f32; 3]>>,
    /// UV set 0.
    pub uvs: Option<Vec<[f32; 2]>>,
    pub extra_uv_sets: usize,
    pub color_sets: usize,
    pub tangents: bool,
    /// (start, count, material handle in [`Captured::materials`] or -1)
    pub submeshes: Vec<(u32, u32, i32)>,
    pub morphs: usize,
}

#[derive(Debug, Clone)]
pub struct CapNode {
    pub parent: i32,
    pub local: RigTrs,
    pub mesh: i32,
}

#[derive(Debug, Clone)]
pub struct CapMaterial {
    pub name: String,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub ext: Option<RigMaterialExt>,
    /// (slot, texture with an image handle into [`Captured::images`])
    pub textures: Vec<(u32, RigTextureDesc)>,
}

#[derive(Debug, Clone)]
pub struct CapImage {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
    pub uri: Option<String>,
}

/// Everything one sub-import wrote.
#[derive(Debug, Clone, Default)]
pub struct Captured {
    pub meshes: Vec<CapMesh>,
    pub nodes: Vec<CapNode>,
    pub materials: Vec<CapMaterial>,
    pub images: Vec<CapImage>,
    /// (category, severity, code, message)
    pub reports: Vec<(u32, u32, String, String)>,
    pub metadata: BTreeMap<String, String>,
    pub skeletons: usize,
    pub skins: usize,
    pub animations: usize,
    pub extensions: usize,
    pub rig_json: usize,
}

thread_local! {
    static CAP: RefCell<Option<Captured>> = const { RefCell::new(None) };
    static REAL: Cell<*const RigHost> = const { Cell::new(std::ptr::null()) };
}

fn real() -> Option<&'static RigHost> {
    // SAFETY: set only for the duration of `run`, while the real host
    // table outlives the call.
    REAL.with(|r| unsafe { r.get().as_ref() })
}

fn with<T>(default: T, f: impl FnOnce(&mut Captured) -> T) -> T {
    CAP.with(|c| match c.borrow_mut().as_mut() {
        Some(cap) => f(cap),
        None => default,
    })
}

/// # Safety
/// `p` must be null or valid for `n` elements during the call.
unsafe fn sl<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}

fn handle(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(RIG_ERR_INTERNAL)
}

// ---- services: forwarded

extern "C" fn log(level: i32, message: *const c_char) {
    if let Some(h) = real() {
        (h.log)(level, message);
    }
}
extern "C" fn alloc(size: usize) -> *mut c_void {
    real().map_or(std::ptr::null_mut(), |h| (h.alloc)(size))
}
extern "C" fn free(ptr: *mut c_void) {
    if let Some(h) = real() {
        (h.free)(ptr);
    }
}
extern "C" fn is_cancelled() -> i32 {
    real().map_or(1, |h| (h.is_cancelled)())
}
extern "C" fn progress(_fraction: f32, _message: *const c_char) {}
extern "C" fn read_file(path: *const c_char, out_data: *mut *mut u8, out_len: *mut usize) -> i32 {
    real().map_or(RIG_ERR_PERMISSION, |h| (h.read_file)(path, out_data, out_len))
}
extern "C" fn write_file(_path: *const c_char, _data: *const u8, _len: usize) -> i32 {
    RIG_ERR_PERMISSION
}

// ---- scene write: captured

extern "C" fn set_metadata(_s: *mut RigScene, key: *const c_char, value: *const c_char) -> i32 {
    // SAFETY: NUL-terminated strings from the sub-importer.
    let (k, v) = unsafe { (cstr_owned(key), cstr_owned(value)) };
    with(RIG_ERR_INTERNAL, |c| {
        c.metadata.insert(k, v);
        RIG_OK
    })
}
extern "C" fn add_node(_s: *mut RigScene, node: *const RigNode) -> i32 {
    // SAFETY: valid node pointer from the sub-importer.
    let Some(n) = (unsafe { node.as_ref() }) else { return RIG_ERR_INVALID };
    with(RIG_ERR_INTERNAL, |c| {
        c.nodes.push(CapNode { parent: n.parent, local: n.local, mesh: n.mesh });
        handle(c.nodes.len() - 1)
    })
}
extern "C" fn add_mesh(_s: *mut RigScene, mesh: *const RigMeshDesc) -> i32 {
    // SAFETY: valid descriptor; arrays sized as declared.
    let Some(m) = (unsafe { mesh.as_ref() }) else { return RIG_ERR_INVALID };
    let (positions, indices) = unsafe { (sl(m.positions as *const [f32; 3], m.vertex_count).to_vec(), sl(m.indices, m.index_count).to_vec()) };
    if indices.iter().any(|&i| i as usize >= positions.len()) || !indices.len().is_multiple_of(3) {
        return RIG_ERR_INVALID;
    }
    with(RIG_ERR_INTERNAL, |c| {
        c.meshes.push(CapMesh { positions, indices, ..CapMesh::default() });
        handle(c.meshes.len() - 1)
    })
}
extern "C" fn set_vertex_attr(_s: *mut RigScene, mesh: i32, kind: u32, set: u32, data: *const f32, vertex_count: usize) -> i32 {
    let comps = attr_components(kind);
    // SAFETY: `vertex_count * comps` floats.
    let d = unsafe { sl(data, vertex_count * comps) };
    with(RIG_ERR_INTERNAL, |c| {
        let Some(m) = usize::try_from(mesh).ok().and_then(|i| c.meshes.get_mut(i)) else { return RIG_ERR_INVALID };
        if vertex_count != m.positions.len() || comps == 0 {
            return RIG_ERR_INVALID;
        }
        match (kind, set) {
            (RIG_ATTR_NORMAL, _) => m.normals = Some(d.chunks(3).map(|v| [v[0], v[1], v[2]]).collect()),
            (RIG_ATTR_UV, 0) => m.uvs = Some(d.chunks(2).map(|v| [v[0], v[1]]).collect()),
            (RIG_ATTR_UV, _) => m.extra_uv_sets += 1,
            (RIG_ATTR_COLOR, _) => m.color_sets += 1,
            _ => m.tangents = true,
        }
        RIG_OK
    })
}
extern "C" fn add_submesh(_s: *mut RigScene, mesh: i32, start: u32, count: u32, material: i32) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        let Some(m) = usize::try_from(mesh).ok().and_then(|i| c.meshes.get_mut(i)) else { return RIG_ERR_INVALID };
        m.submeshes.push((start, count, material));
        handle(m.submeshes.len() - 1)
    })
}
extern "C" fn add_morph_target(_s: *mut RigScene, mesh: i32, _n: *const c_char, _p: *const f32, _nd: *const f32, _vc: usize, _w: f32) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        let Some(m) = usize::try_from(mesh).ok().and_then(|i| c.meshes.get_mut(i)) else { return RIG_ERR_INVALID };
        m.morphs += 1;
        handle(m.morphs - 1)
    })
}
extern "C" fn add_skeleton(_s: *mut RigScene, _name: *const c_char) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        c.skeletons += 1;
        handle(c.skeletons - 1)
    })
}
extern "C" fn add_bone(_s: *mut RigScene, skeleton: i32, _b: *const RigBoneDesc) -> i32 {
    with(RIG_ERR_INTERNAL, |c| if skeleton >= 0 && (skeleton as usize) < c.skeletons { RIG_OK } else { RIG_ERR_INVALID })
}
extern "C" fn set_skin_weights(_s: *mut RigScene, _m: i32, _k: i32, _skin: *const RigSkinDesc) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        c.skins += 1;
        RIG_OK
    })
}
extern "C" fn add_material(_s: *mut RigScene, material: *const RigMaterialDesc) -> i32 {
    // SAFETY: valid descriptor.
    let Some(m) = (unsafe { material.as_ref() }) else { return RIG_ERR_INVALID };
    let name = unsafe { cstr_owned(m.name) };
    with(RIG_ERR_INTERNAL, |c| {
        c.materials.push(CapMaterial { name, base_color: m.base_color, metallic: m.metallic, roughness: m.roughness, ext: None, textures: vec![] });
        handle(c.materials.len() - 1)
    })
}
extern "C" fn set_extension(_s: *mut RigScene, _k: *const c_char, _j: *const c_char) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        c.extensions += 1;
        RIG_OK
    })
}
extern "C" fn scene_report(_s: *mut RigScene, category: u32, severity: u32, code: *const c_char, message: *const c_char) {
    // SAFETY: NUL-terminated strings.
    let (code, msg) = unsafe { (cstr_owned(code), cstr_owned(message)) };
    with((), |c| c.reports.push((category, severity, code, msg)));
}
extern "C" fn add_image(_s: *mut RigScene, image: *const RigImageDesc) -> i32 {
    // SAFETY: valid descriptor and byte range.
    let Some(i) = (unsafe { image.as_ref() }) else { return RIG_ERR_INVALID };
    let img = unsafe {
        CapImage {
            name: cstr_owned(i.name),
            mime: cstr_owned(i.mime_type),
            data: sl(i.data, i.data_len).to_vec(),
            uri: (!i.uri.is_null()).then(|| cstr_owned(i.uri)),
        }
    };
    with(RIG_ERR_INTERNAL, |c| {
        c.images.push(img);
        handle(c.images.len() - 1)
    })
}
extern "C" fn set_material_texture(_s: *mut RigScene, material: i32, slot: u32, texture: *const RigTextureDesc) -> i32 {
    // SAFETY: valid descriptor.
    let Some(t) = (unsafe { texture.as_ref() }).copied() else { return RIG_ERR_INVALID };
    with(RIG_ERR_INTERNAL, |c| {
        let n = c.images.len();
        let Some(m) = usize::try_from(material).ok().and_then(|i| c.materials.get_mut(i)) else { return RIG_ERR_INVALID };
        if slot >= RIG_TEX_SLOT_COUNT || t.image < 0 || t.image as usize >= n {
            return RIG_ERR_INVALID;
        }
        m.textures.retain(|(s, _)| *s != slot);
        m.textures.push((slot, t));
        RIG_OK
    })
}
extern "C" fn set_material_ext(_s: *mut RigScene, material: i32, ext: *const RigMaterialExt) -> i32 {
    // SAFETY: valid descriptor.
    let Some(e) = (unsafe { ext.as_ref() }).copied() else { return RIG_ERR_INVALID };
    with(RIG_ERR_INTERNAL, |c| {
        let Some(m) = usize::try_from(material).ok().and_then(|i| c.materials.get_mut(i)) else { return RIG_ERR_INVALID };
        m.ext = Some(e);
        RIG_OK
    })
}
extern "C" fn add_animation(_s: *mut RigScene, _name: *const c_char) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        c.animations += 1;
        handle(c.animations - 1)
    })
}
extern "C" fn add_anim_channel(_s: *mut RigScene, _clip: i32, _ch: *const RigAnimChannelDesc) -> i32 {
    RIG_OK
}
extern "C" fn set_rig_json(_s: *mut RigScene, _json: *const c_char) -> i32 {
    with(RIG_ERR_INTERNAL, |c| {
        c.rig_json += 1;
        RIG_OK
    })
}

// ---- scene read / report: an import scene has nothing to read

extern "C" fn count0(_s: *const RigScene) -> usize {
    0
}
extern "C" fn get_node(_s: *const RigScene, _i: usize, _o: *mut RigNode) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_mesh(_s: *const RigScene, _i: usize, _o: *mut RigMeshView) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_vertex_attr(_s: *const RigScene, _m: usize, _k: u32, _set: u32, _d: *mut *const f32, _n: *mut usize) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_submesh(_s: *const RigScene, _m: usize, _i: usize, _a: *mut u32, _b: *mut u32, _c: *mut i32) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_morph(_s: *const RigScene, _m: usize, _i: usize, _o: *mut RigMorphView) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_skeleton(_s: *const RigScene, _i: usize, _o: *mut RigSkeletonView) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_bone(_s: *const RigScene, _k: usize, _i: usize, _o: *mut RigBoneDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_skin(_s: *const RigScene, _m: usize, _o: *mut RigSkinDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_material(_s: *const RigScene, _i: usize, _o: *mut RigMaterialDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_extension(_s: *const RigScene, _i: usize, _k: *mut *const c_char, _j: *mut *const c_char) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_metadata(_s: *const RigScene, _k: *const c_char, _j: *mut *const c_char) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn report_add(_r: *mut RigReport, _c: u32, _s: u32, _code: *const c_char, _m: *const c_char) {}
extern "C" fn get_image(_s: *const RigScene, _i: usize, _o: *mut RigImageDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_material_texture(_s: *const RigScene, _m: usize, _slot: u32, _o: *mut RigTextureDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_material_ext(_s: *const RigScene, _m: usize, _o: *mut RigMaterialExt) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_animation(_s: *const RigScene, _i: usize, _n: *mut *const c_char, _c: *mut usize) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_anim_channel(_s: *const RigScene, _c: usize, _i: usize, _o: *mut RigAnimChannelDesc) -> i32 {
    RIG_ERR_NOT_FOUND
}
extern "C" fn get_rig_json(_s: *const RigScene, _o: *mut *const c_char) -> i32 {
    RIG_ERR_NOT_FOUND
}

fn table() -> RigHost {
    RigHost {
        api_version: RIG_API_V3,
        log,
        alloc,
        free,
        is_cancelled,
        progress,
        read_file,
        write_file,
        scene_set_metadata: set_metadata,
        scene_add_node: add_node,
        scene_add_mesh: add_mesh,
        scene_set_vertex_attr: set_vertex_attr,
        scene_add_submesh: add_submesh,
        scene_add_morph_target: add_morph_target,
        scene_add_skeleton: add_skeleton,
        scene_add_bone: add_bone,
        scene_set_skin_weights: set_skin_weights,
        scene_add_material: add_material,
        scene_set_extension: set_extension,
        scene_report,
        scene_node_count: count0,
        scene_get_node: get_node,
        scene_mesh_count: count0,
        scene_get_mesh: get_mesh,
        scene_get_vertex_attr: get_vertex_attr,
        scene_get_submesh: get_submesh,
        scene_get_morph: get_morph,
        scene_skeleton_count: count0,
        scene_get_skeleton: get_skeleton,
        scene_get_bone: get_bone,
        scene_get_skin: get_skin,
        scene_material_count: count0,
        scene_get_material: get_material,
        scene_extension_count: count0,
        scene_get_extension: get_extension,
        scene_get_metadata: get_metadata,
        report_add,
        scene_add_image: add_image,
        scene_set_material_texture: set_material_texture,
        scene_set_material_ext: set_material_ext,
        scene_add_animation: add_animation,
        scene_add_anim_channel: add_anim_channel,
        scene_image_count: count0,
        scene_get_image: get_image,
        scene_get_material_texture: get_material_texture,
        scene_get_material_ext: get_material_ext,
        scene_animation_count: count0,
        scene_get_animation: get_animation,
        scene_get_anim_channel: get_anim_channel,
        scene_get_rig_json: get_rig_json,
        scene_set_rig_json: set_rig_json,
    }
}

/// Clears the capture state even if the sub-importer unwinds.
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        CAP.with(|c| c.borrow_mut().take());
        REAL.with(|r| r.set(std::ptr::null()));
    }
}

/// Run `entry`'s importer on `path`. `Ok` with what it wrote, or
/// `Err((code, captured))` when it failed (its reports explain why).
pub fn run(entry: &PluginEntry, host: &RigHost, path: &str) -> Result<Captured, Box<(i32, Captured)>> {
    let Some(get) = entry.get_importer else { return Err(Box::new((RIG_ERR_UNSUPPORTED, Captured::default()))) };
    let imp = get();
    // SAFETY: built-in entries return a pointer to a static importer table.
    let Some(imp) = (unsafe { imp.as_ref() }) else { return Err(Box::new((RIG_ERR_UNSUPPORTED, Captured::default()))) };
    if CAP.with(|c| c.borrow().is_some()) {
        return Err(Box::new((RIG_ERR_INTERNAL, Captured::default())));
    }
    let _reset = Reset;
    REAL.with(|r| r.set(host as *const RigHost));
    CAP.with(|c| *c.borrow_mut() = Some(Captured::default()));
    let mut t = table();
    let init = (entry.init)(&mut t);
    let code = if init < 0 {
        init
    } else {
        let p = c_string(path);
        let opts = RigImportOptions { options_json: c"{}".as_ptr() };
        // A scene handle the capturing functions never dereference.
        let mut dummy = 0u8;
        (imp.read)(&mut t, p.as_ptr(), &opts, (&mut dummy as *mut u8).cast::<RigScene>())
    };
    let cap = CAP.with(|c| c.borrow_mut().take()).unwrap_or_default();
    if code < 0 { Err(Box::new((code, cap))) } else { Ok(cap) }
}
