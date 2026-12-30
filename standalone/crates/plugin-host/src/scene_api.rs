//! Host implementation of the `RigHost` scene functions (ADR-0010).
//!
//! `RigScene*` is a `HostScene` (magic-tagged); `RigReport*` a `HostReport`.
//! Every write validates fully before mutating, so a rejected call leaves
//! the scene unchanged. Handles are array indices. Read pointers point into
//! the scene or into a per-operation cache, valid until the operation ends.

use std::cell::RefCell;
use std::ffi::{CString, c_char};

use bw_core::{Category, FidelityReport, Severity};
use bw_ir::*;
use bw_math::{Trs, UpAxis, mat4_inverse};
use bw_plugin_abi::sdk::{c_string, cstr_owned};
use bw_plugin_abi::*;
use serde_json::Value;

use crate::services::*;

const SCENE_MAGIC: u64 = 0x4257_5343_454E_4531; // "BWSCENE1"
const REPORT_MAGIC: u64 = 0x4257_5245_504F_5231; // "BWREPOR1"

pub const MAX_UV_SETS: usize = 8;
pub const MAX_COLOR_SETS: usize = 8;

/// Bone role codes crossing the ABI (index = code).
pub const ROLES: [BoneRole; 12] = [
    BoneRole::Free,
    BoneRole::Root,
    BoneRole::Spine,
    BoneRole::Limb,
    BoneRole::Digit,
    BoneRole::Tail,
    BoneRole::Wing,
    BoneRole::Jaw,
    BoneRole::Eye,
    BoneRole::Wheel,
    BoneRole::Piston,
    BoneRole::Hinge,
];

#[derive(Default)]
struct Cache {
    strings: Vec<CString>,
    u32s: Vec<Box<[u32]>>,
    f32s: Vec<Box<[f32]>>,
    f64s: Vec<Box<[f64]>>,
}

#[repr(C)]
pub(crate) struct HostScene {
    magic: u64,
    pub scene: IrScene,
    pub report: FidelityReport,
    pub writable: bool,
    pub quats_normalized: usize,
    pub unknown_roles: usize,
    cache: RefCell<Cache>,
}

impl HostScene {
    pub fn new(scene: IrScene, writable: bool, report: FidelityReport) -> Self {
        Self { magic: SCENE_MAGIC, scene, report, writable, quats_normalized: 0, unknown_roles: 0, cache: RefCell::default() }
    }
    pub fn as_raw(&mut self) -> *mut RigScene {
        self as *mut HostScene as *mut RigScene
    }
    fn cstr(&self, s: &str) -> *const c_char {
        let c = c_string(s);
        let p = c.as_ptr();
        self.cache.borrow_mut().strings.push(c);
        p
    }
    fn keep_u32(&self, v: Vec<u32>) -> *const u32 {
        let b = v.into_boxed_slice();
        let p = b.as_ptr();
        self.cache.borrow_mut().u32s.push(b);
        p
    }
    fn keep_f32(&self, v: Vec<f32>) -> *const f32 {
        let b = v.into_boxed_slice();
        let p = b.as_ptr();
        self.cache.borrow_mut().f32s.push(b);
        p
    }
    fn keep_f64(&self, v: Vec<f64>) -> *const f64 {
        let b = v.into_boxed_slice();
        let p = b.as_ptr();
        self.cache.borrow_mut().f64s.push(b);
        p
    }
}

#[repr(C)]
pub(crate) struct HostReport {
    magic: u64,
    pub report: FidelityReport,
}

impl HostReport {
    pub fn new(report: FidelityReport) -> Self {
        Self { magic: REPORT_MAGIC, report }
    }
    pub fn as_raw(&mut self) -> *mut RigReport {
        self as *mut HostReport as *mut RigReport
    }
}

// ---------------------------------------------------------------- helpers

type R = Result<i32, i32>;

fn run(f: impl FnOnce() -> R) -> i32 {
    shield(RIG_ERR_INTERNAL, || match f() {
        Ok(v) | Err(v) => v,
    })
}

/// # Safety
/// `p` must be null or a pointer handed out by this host.
unsafe fn hs<'a>(p: *const RigScene) -> Result<&'a HostScene, i32> {
    let h = p as *const HostScene;
    // SAFETY: caller contract; magic guards against foreign pointers.
    match unsafe { h.as_ref() } {
        Some(h) if h.magic == SCENE_MAGIC => Ok(h),
        _ => Err(RIG_ERR_INVALID),
    }
}

/// Mutable access, ignoring the writable flag (report entries only).
/// # Safety
/// As [`hs`].
unsafe fn hs_any_mut<'a>(p: *mut RigScene) -> Result<&'a mut HostScene, i32> {
    let h = p as *mut HostScene;
    // SAFETY: caller contract.
    match unsafe { h.as_mut() } {
        Some(h) if h.magic == SCENE_MAGIC => Ok(h),
        _ => Err(RIG_ERR_INVALID),
    }
}

/// # Safety
/// As [`hs`].
unsafe fn hs_mut<'a>(p: *mut RigScene) -> Result<&'a mut HostScene, i32> {
    // SAFETY: forwarded.
    let h = unsafe { hs_any_mut(p) }?;
    if h.writable { Ok(h) } else { Err(RIG_ERR_PERMISSION) }
}

/// # Safety
/// `p` must be null or valid for `n` elements.
unsafe fn in_slice<'a, T>(p: *const T, n: usize) -> Result<&'a [T], i32> {
    if n == 0 {
        return Ok(&[]);
    }
    if p.is_null() || n > (isize::MAX as usize) / std::mem::size_of::<T>().max(1) {
        return Err(RIG_ERR_INVALID);
    }
    // SAFETY: caller contract.
    Ok(unsafe { std::slice::from_raw_parts(p, n) })
}

/// # Safety
/// `p` must be null or valid for reads of one `T`.
unsafe fn in_ref<'a, T>(p: *const T) -> Result<&'a T, i32> {
    // SAFETY: caller contract.
    unsafe { p.as_ref() }.ok_or(RIG_ERR_INVALID)
}

/// Required UTF-8 string argument.
/// # Safety
/// NUL-terminated or null.
unsafe fn in_str(p: *const c_char) -> Result<String, i32> {
    // SAFETY: forwarded.
    unsafe { bw_plugin_abi::sdk::cstr_arg(p) }.map(str::to_owned).ok_or(RIG_ERR_INVALID)
}

fn finite(v: &[f32]) -> Result<(), i32> {
    if v.iter().all(|x| x.is_finite()) { Ok(()) } else { Err(RIG_ERR_INVALID) }
}

fn idx(handle: i32, len: usize) -> Result<usize, i32> {
    if handle >= 0 && (handle as usize) < len { Ok(handle as usize) } else { Err(RIG_ERR_NOT_FOUND) }
}

fn opt_idx(handle: i32, len: usize) -> Result<Option<usize>, i32> {
    if handle == -1 { Ok(None) } else { idx(handle, len).map(Some) }
}

fn trs_in(h: &mut HostScene, t: &RigTrs) -> Result<Trs, i32> {
    if t.t.iter().chain(t.r.iter()).chain(t.s.iter()).any(|v| !v.is_finite()) {
        return Err(RIG_ERR_INVALID);
    }
    let len = t.r.iter().map(|v| v * v).sum::<f64>().sqrt();
    if len < 1e-12 {
        return Err(RIG_ERR_INVALID);
    }
    let mut r = t.r;
    if (len - 1.0).abs() > 1e-6 {
        r = r.map(|v| v / len);
        h.quats_normalized += 1;
    }
    Ok(Trs { t: t.t, r, s: t.s })
}

fn trs_out(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

fn as3(v: &[f32]) -> Vec<[f32; 3]> {
    v.as_chunks::<3>().0.to_vec()
}

fn push_report(r: &mut FidelityReport, category: u32, severity: u32, code: *const c_char, message: *const c_char) {
    // SAFETY: NUL-terminated or null.
    let (code, msg) = unsafe { (cstr_owned(code), cstr_owned(message)) };
    match (Category::from_u32(category), Severity::from_u32(severity)) {
        (Some(c), Some(s)) => r.push(c, s, code, msg),
        _ => r.warning(
            "PLUGIN_REPORT_INVALID",
            format!("plugin reported invalid category {category}/severity {severity}: {code}: {msg}"),
        ),
    }
}

// ---------------------------------------------------------------- write

extern "C" fn scene_set_metadata(s: *mut RigScene, key: *const c_char, value_json: *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / C strings.
        let h = unsafe { hs_mut(s) }?;
        let key = unsafe { in_str(key) }?;
        let v: Value = serde_json::from_str(&unsafe { in_str(value_json) }?).map_err(|_| RIG_ERR_INVALID)?;
        let md = &mut h.scene.source_metadata;
        match key.as_str() {
            "format" => md.format = Some(v.as_str().ok_or(RIG_ERR_INVALID)?.to_string()),
            "source_up_axis" => md.source_up_axis = Some(serde_json::from_value::<UpAxis>(v).map_err(|_| RIG_ERR_INVALID)?),
            "source_unit_scale_meters" => {
                let f = v.as_f64().filter(|f| f.is_finite() && *f > 0.0).ok_or(RIG_ERR_INVALID)?;
                md.source_unit_scale_meters = Some(f);
            }
            "source_right_handed" => h.scene.source_right_handed = v.as_bool().ok_or(RIG_ERR_INVALID)?,
            k => match k.strip_prefix("import_option.") {
                Some(name) if !name.is_empty() => {
                    md.import_options.insert(name.to_string(), v);
                }
                _ => return Err(RIG_ERR_UNSUPPORTED),
            },
        }
        Ok(RIG_OK)
    })
}

extern "C" fn scene_add_node(s: *mut RigScene, node: *const RigNode) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(node) }?;
        let sc = &h.scene;
        let parent = opt_idx(d.parent, sc.nodes.len())?.map(|i| sc.nodes[i].id);
        let mesh = opt_idx(d.mesh, sc.meshes.len())?.map(|i| sc.meshes[i].id);
        let skeleton = opt_idx(d.skeleton, sc.skeletons.len())?.map(|i| sc.skeletons[i].id);
        // SAFETY: C string or null.
        let name = unsafe { cstr_owned(d.name) };
        let local = trs_in(h, &d.local)?;
        let id = h.scene.next_node_id();
        h.scene.nodes.push(IrNode { id, name, parent, local, mesh, skeleton, tags: vec![], visible: true });
        Ok((h.scene.nodes.len() - 1) as i32)
    })
}

extern "C" fn scene_add_mesh(s: *mut RigScene, mesh: *const RigMeshDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin buffers of the declared sizes.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(mesh) }?;
        let n3 = d.vertex_count.checked_mul(3).ok_or(RIG_ERR_INVALID)?;
        let pos = unsafe { in_slice(d.positions, n3) }?;
        let ind = unsafe { in_slice(d.indices, d.index_count) }?;
        if d.vertex_count > u32::MAX as usize || !ind.len().is_multiple_of(3) {
            return Err(RIG_ERR_INVALID);
        }
        finite(pos)?;
        if ind.iter().any(|&i| i as usize >= d.vertex_count) {
            return Err(RIG_ERR_INVALID);
        }
        // SAFETY: C string or null.
        let name = unsafe { cstr_owned(d.name) };
        let id = h.scene.next_mesh_id();
        h.scene.meshes.push(IrMesh { id, name, positions: as3(pos), indices: ind.to_vec(), ..Default::default() });
        Ok((h.scene.meshes.len() - 1) as i32)
    })
}

extern "C" fn scene_set_vertex_attr(s: *mut RigScene, mesh: i32, kind: u32, set: u32, data: *const f32, vertex_count: usize) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs_mut(s) }?;
        let mi = idx(mesh, h.scene.meshes.len())?;
        let comps = attr_components(kind);
        if comps == 0 {
            return Err(RIG_ERR_INVALID);
        }
        let m = &mut h.scene.meshes[mi];
        if vertex_count != m.positions.len() {
            return Err(RIG_ERR_INVALID);
        }
        // SAFETY: plugin buffer of vertex_count * comps floats.
        let v = unsafe { in_slice(data, vertex_count.checked_mul(comps).ok_or(RIG_ERR_INVALID)?) }?;
        finite(v)?;
        let set = set as usize;
        fn put<T>(sets: &mut Vec<Vec<T>>, set: usize, max: usize, val: Vec<T>) -> Result<(), i32> {
            if set >= max || set > sets.len() {
                return Err(RIG_ERR_INVALID);
            }
            if set == sets.len() { sets.push(val) } else { sets[set] = val }
            Ok(())
        }
        match kind {
            RIG_ATTR_NORMAL if set == 0 => m.normals = as3(v),
            RIG_ATTR_TANGENT if set == 0 => m.tangents = v.as_chunks::<4>().0.to_vec(),
            RIG_ATTR_UV => put(&mut m.uvs, set, MAX_UV_SETS, v.as_chunks::<2>().0.to_vec())?,
            RIG_ATTR_COLOR => put(&mut m.colors, set, MAX_COLOR_SETS, v.as_chunks::<4>().0.to_vec())?,
            _ => return Err(RIG_ERR_INVALID),
        }
        Ok(RIG_OK)
    })
}

extern "C" fn scene_add_submesh(s: *mut RigScene, mesh: i32, start: u32, count: u32, material: i32) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs_mut(s) }?;
        let mi = idx(mesh, h.scene.meshes.len())?;
        let mat = opt_idx(material, h.scene.materials.len())?.map(|i| i as u32);
        let m = &mut h.scene.meshes[mi];
        if !start.is_multiple_of(3) || !count.is_multiple_of(3) || start as u64 + count as u64 > m.indices.len() as u64 {
            return Err(RIG_ERR_INVALID);
        }
        m.submeshes.push(Submesh { start, count, material: mat });
        Ok((m.submeshes.len() - 1) as i32)
    })
}

extern "C" fn scene_add_morph_target(
    s: *mut RigScene,
    mesh: i32,
    name: *const c_char,
    position_deltas: *const f32,
    normal_deltas: *const f32,
    vertex_count: usize,
    default_weight: f32,
) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs_mut(s) }?;
        let mi = idx(mesh, h.scene.meshes.len())?;
        if vertex_count != h.scene.meshes[mi].positions.len() || !default_weight.is_finite() {
            return Err(RIG_ERR_INVALID);
        }
        let n3 = vertex_count.checked_mul(3).ok_or(RIG_ERR_INVALID)?;
        // SAFETY: plugin buffers of n3 floats (normals optional).
        let pd = unsafe { in_slice(position_deltas, n3) }?;
        finite(pd)?;
        let nd = if normal_deltas.is_null() {
            None
        } else {
            // SAFETY: as above.
            let nd = unsafe { in_slice(normal_deltas, n3) }?;
            finite(nd)?;
            Some(as3(nd))
        };
        // SAFETY: C string or null.
        let name = unsafe { cstr_owned(name) };
        let m = &mut h.scene.meshes[mi];
        m.blend_shapes.push(IrBlendShape { name, position_deltas: as3(pd), normal_deltas: nd, default_weight });
        Ok((m.blend_shapes.len() - 1) as i32)
    })
}

extern "C" fn scene_add_skeleton(s: *mut RigScene, name: *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer, C string or null.
        let h = unsafe { hs_mut(s) }?;
        let name = unsafe { cstr_owned(name) };
        let id = h.scene.next_skeleton_id();
        h.scene.skeletons.push(IrSkeleton { id, name, bones: vec![], root_count: 0 });
        Ok((h.scene.skeletons.len() - 1) as i32)
    })
}

extern "C" fn scene_add_bone(s: *mut RigScene, skeleton: i32, bone: *const RigBoneDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(bone) }?;
        let si = idx(skeleton, h.scene.skeletons.len())?;
        let sk = &h.scene.skeletons[si];
        if d.parent_index < -1 || d.parent_index >= sk.bones.len() as i32 {
            return Err(RIG_ERR_INVALID); // parents must precede children
        }
        if sk.index_of(d.id).is_some() || !d.length.is_finite() || !d.roll.is_finite() {
            return Err(RIG_ERR_INVALID);
        }
        let rest = trs_in(h, &d.rest_local)?;
        let bind = trs_in(h, &d.bind_local)?;
        let role = match ROLES.get(d.role as usize) {
            Some(r) => *r,
            None => {
                h.unknown_roles += 1;
                BoneRole::Free
            }
        };
        // SAFETY: C string or null.
        let mut b = IrBone::new(d.id, d.parent_index, unsafe { cstr_owned(d.name) }, rest, d.length);
        b.bind_local = bind;
        b.roll = d.roll;
        b.deform = d.deform != 0;
        b.role = role;
        let sk = &mut h.scene.skeletons[si];
        sk.bones.push(b);
        sk.recount_roots();
        Ok((sk.bones.len() - 1) as i32)
    })
}

extern "C" fn scene_set_skin_weights(s: *mut RigScene, mesh: i32, skeleton: i32, skin: *const RigSkinDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct and buffers.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(skin) }?;
        let mi = idx(mesh, h.scene.meshes.len())?;
        let si = idx(skeleton, h.scene.skeletons.len())?;
        let sk = &h.scene.skeletons[si];
        let nb = sk.bones.len();
        if d.vertex_count != h.scene.meshes[mi].positions.len() {
            return Err(RIG_ERR_INVALID);
        }
        let counts = unsafe { in_slice(d.counts, d.vertex_count) }?;
        if counts.iter().map(|&c| c as u64).sum::<u64>() != d.total as u64 {
            return Err(RIG_ERR_INVALID);
        }
        let bones = unsafe { in_slice(d.bones, d.total) }?;
        let weights = unsafe { in_slice(d.weights, d.total) }?;
        if bones.iter().any(|&b| b as usize >= nb) || weights.iter().any(|w| !w.is_finite() || *w < 0.0) {
            return Err(RIG_ERR_INVALID);
        }
        let mut ibm: Vec<bw_math::Mat4> = match d.ibm_count {
            0 => {
                let w = sk.world_bind_matrices();
                let inv: Option<Vec<_>> = w.iter().map(mat4_inverse).collect();
                let inv = inv.ok_or(RIG_ERR_INVALID)?;
                h.report.converted("IBM_FROM_BIND", format!("mesh {mi}: inverse bind matrices derived from the bind pose"));
                inv
            }
            n if n == nb => {
                let flat = unsafe { in_slice(d.inverse_bind_matrices, n.checked_mul(16).ok_or(RIG_ERR_INVALID)?) }?;
                if flat.iter().any(|v| !v.is_finite()) {
                    return Err(RIG_ERR_INVALID);
                }
                flat.as_chunks::<16>().0.to_vec()
            }
            _ => return Err(RIG_ERR_INVALID),
        };
        // IR invariant: the inverse bind matrices are the absolute inverses of
        // each bone's bind-chain world, ibm[b] = inv(bind_world[b]), so the
        // rest palette (bind world · IBM) is the identity and a skinned mesh's
        // stored vertices land exactly where its rig node places them.
        // Every bone tree is checked on its own (multi-root skeletons may mix
        // forms): if h[b] = ibm[b]·bind_world[b] is the same matrix h for the
        // whole tree — the constant-offset form ibm[b] = inv(bind_world[b])·h
        // (USD's geomBindTransform, FBX's topmost-relative IBMs with h =
        // bind_world[root], absolute importers with h = I) — the tree is divided
        // by h and lands on the absolute form. Per-bone IBMs that invert a
        // *different* chain than the bind pose (Blender's rest chain, FBX
        // bind-vs-rest deltas) have a varying h and pass through as imported.
        {
            let bw = sk.world_bind_matrices();
            let orig = ibm.clone();
            let mut tops = vec![0usize; nb];
            for b in 0..nb {
                let mut t = b;
                while sk.bones[t].parent_index >= 0 {
                    t = sk.bones[t].parent_index as usize;
                }
                tops[b] = t;
            }
            let mut done = vec![false; nb];
            for r in 0..nb {
                if sk.bones[r].parent_index >= 0 || done[r] {
                    continue;
                }
                let h = bw_math::mat4_mul(&orig[r], &bw[r]);
                let members: Vec<usize> = (0..nb).filter(|&b| tops[b] == r).collect();
                let constant = members.iter().all(|&b| bw_math::mat4_max_abs_diff(&bw_math::mat4_mul(&orig[b], &bw[b]), &h) <= 1e-9);
                if constant {
                    let h_inv = bw_math::mat4_inverse(&h).unwrap_or(h);
                    for &b in &members {
                        ibm[b] = bw_math::mat4_mul(&ibm[b], &h_inv);
                        done[b] = true;
                    }
                }
            }
        }
        let mut at = 0usize;
        let infl = counts
            .iter()
            .map(|&c| {
                let v = (at..at + c as usize).map(|i| Influence { bone_index: bones[i], weight: weights[i] }).collect();
                at += c as usize;
                v
            })
            .collect();
        let skeleton_id = sk.id;
        h.scene.meshes[mi].skin = Some(IrSkinBinding { skeleton: skeleton_id, influences_per_vertex: infl, inverse_bind_matrices: ibm });
        Ok(RIG_OK)
    })
}

extern "C" fn scene_add_material(s: *mut RigScene, material: *const RigMaterialDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(material) }?;
        finite(&d.base_color)?;
        finite(&[d.metallic, d.roughness])?;
        // SAFETY: C string or null.
        let name = unsafe { cstr_owned(d.name) };
        h.scene.materials.push(IrMaterial { name, base_color: d.base_color, metallic: d.metallic, roughness: d.roughness, ..IrMaterial::default() });
        Ok((h.scene.materials.len() - 1) as i32)
    })
}

extern "C" fn scene_set_extension(s: *mut RigScene, key: *const c_char, json: *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / C strings.
        let h = unsafe { hs_mut(s) }?;
        let key = unsafe { in_str(key) }?;
        if !IrExtensionBag::is_valid_key(&key) {
            return Err(RIG_ERR_INVALID);
        }
        let v: Value = serde_json::from_str(&unsafe { in_str(json) }?).map_err(|_| RIG_ERR_INVALID)?;
        h.scene.extensions.data.insert(key, v);
        Ok(RIG_OK)
    })
}

/// Allowed on import and export scenes (writes only to the report).
extern "C" fn scene_report(s: *mut RigScene, category: u32, severity: u32, code: *const c_char, message: *const c_char) {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs_any_mut(s) }?;
        push_report(&mut h.report, category, severity, code, message);
        Ok(RIG_OK)
    });
}

extern "C" fn report_add(r: *mut RigReport, category: u32, severity: u32, code: *const c_char, message: *const c_char) {
    shield((), || {
        // SAFETY: host-issued pointer; magic guards foreign pointers.
        if let Some(h) = unsafe { (r as *mut HostReport).as_mut() }
            && h.magic == REPORT_MAGIC
        {
            push_report(&mut h.report, category, severity, code, message);
        }
    })
}

// ---------------------------------------------------------------- read

fn out<T>(p: *mut T, v: T) -> R {
    if p.is_null() {
        return Err(RIG_ERR_INVALID);
    }
    // SAFETY: non-null plugin out pointer.
    unsafe { p.write(v) };
    Ok(RIG_OK)
}

fn count(f: impl FnOnce() -> Result<usize, i32>) -> usize {
    shield(0, || f().unwrap_or(0))
}

extern "C" fn scene_node_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.nodes.len()))
}

extern "C" fn scene_get_node(s: *const RigScene, index: usize, o: *mut RigNode) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let sc = &h.scene;
        let n = sc.nodes.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        let pos = |found: Option<usize>| found.map_or(-1, |i| i as i32);
        let parent = pos(n.parent.and_then(|p| sc.nodes.iter().position(|x| x.id == p)));
        let mesh = pos(n.mesh.and_then(|m| sc.meshes.iter().position(|x| x.id == m)));
        let skeleton = pos(n.skeleton.and_then(|k| sc.skeletons.iter().position(|x| x.id == k)));
        out(o, RigNode { name: h.cstr(&n.name), parent, local: trs_out(&n.local), mesh, skeleton })
    })
}

extern "C" fn scene_mesh_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.meshes.len()))
}

extern "C" fn scene_get_mesh(s: *const RigScene, index: usize, o: *mut RigMeshView) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let m = h.scene.meshes.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        let skin_skeleton = m
            .skin
            .as_ref()
            .and_then(|sk| h.scene.skeletons.iter().position(|x| x.id == sk.skeleton))
            .map_or(-1, |i| i as i32);
        out(
            o,
            RigMeshView {
                name: h.cstr(&m.name),
                positions: m.positions.as_ptr() as *const f32,
                vertex_count: m.positions.len(),
                indices: m.indices.as_ptr(),
                index_count: m.indices.len(),
                submesh_count: m.submeshes.len(),
                morph_count: m.blend_shapes.len(),
                uv_set_count: m.uvs.len(),
                color_set_count: m.colors.len(),
                skin_skeleton,
            },
        )
    })
}

extern "C" fn scene_get_vertex_attr(
    s: *const RigScene,
    mesh: usize,
    kind: u32,
    set: u32,
    out_data: *mut *const f32,
    out_vertex_count: *mut usize,
) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let m = h.scene.meshes.get(mesh).ok_or(RIG_ERR_NOT_FOUND)?;
        let set = set as usize;
        let (p, n) = match kind {
            RIG_ATTR_NORMAL if set == 0 && !m.normals.is_empty() => (m.normals.as_ptr() as *const f32, m.normals.len()),
            RIG_ATTR_TANGENT if set == 0 && !m.tangents.is_empty() => (m.tangents.as_ptr() as *const f32, m.tangents.len()),
            RIG_ATTR_UV if set < m.uvs.len() => (m.uvs[set].as_ptr() as *const f32, m.uvs[set].len()),
            RIG_ATTR_COLOR if set < m.colors.len() => (m.colors[set].as_ptr() as *const f32, m.colors[set].len()),
            RIG_ATTR_NORMAL | RIG_ATTR_TANGENT | RIG_ATTR_UV | RIG_ATTR_COLOR => return Err(RIG_ERR_NOT_FOUND),
            _ => return Err(RIG_ERR_INVALID),
        };
        if out_vertex_count.is_null() {
            return Err(RIG_ERR_INVALID);
        }
        out(out_data, p)?;
        out(out_vertex_count, n)
    })
}

extern "C" fn scene_get_submesh(s: *const RigScene, mesh: usize, index: usize, start: *mut u32, cnt: *mut u32, material: *mut i32) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let sm = h.scene.meshes.get(mesh).and_then(|m| m.submeshes.get(index)).ok_or(RIG_ERR_NOT_FOUND)?;
        if start.is_null() || cnt.is_null() || material.is_null() {
            return Err(RIG_ERR_INVALID);
        }
        out(start, sm.start)?;
        out(cnt, sm.count)?;
        out(material, sm.material.map_or(-1, |m| m as i32))
    })
}

extern "C" fn scene_get_morph(s: *const RigScene, mesh: usize, index: usize, o: *mut RigMorphView) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let b = h.scene.meshes.get(mesh).and_then(|m| m.blend_shapes.get(index)).ok_or(RIG_ERR_NOT_FOUND)?;
        out(
            o,
            RigMorphView {
                name: h.cstr(&b.name),
                position_deltas: b.position_deltas.as_ptr() as *const f32,
                normal_deltas: b.normal_deltas.as_ref().map_or(std::ptr::null(), |n| n.as_ptr() as *const f32),
                vertex_count: b.position_deltas.len(),
                default_weight: b.default_weight,
            },
        )
    })
}

extern "C" fn scene_skeleton_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.skeletons.len()))
}

extern "C" fn scene_get_skeleton(s: *const RigScene, index: usize, o: *mut RigSkeletonView) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let sk = h.scene.skeletons.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        out(o, RigSkeletonView { name: h.cstr(&sk.name), bone_count: sk.bones.len() })
    })
}

extern "C" fn scene_get_bone(s: *const RigScene, skeleton: usize, index: usize, o: *mut RigBoneDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let b = h.scene.skeletons.get(skeleton).and_then(|sk| sk.bones.get(index)).ok_or(RIG_ERR_NOT_FOUND)?;
        let role = ROLES.iter().position(|r| *r == b.role).unwrap_or(0) as u32;
        out(
            o,
            RigBoneDesc {
                id: b.id,
                parent_index: b.parent_index,
                name: h.cstr(&b.name),
                rest_local: trs_out(&b.rest_local),
                bind_local: trs_out(&b.bind_local),
                length: b.length,
                roll: b.roll,
                deform: b.deform as u32,
                role,
            },
        )
    })
}

extern "C" fn scene_get_skin(s: *const RigScene, mesh: usize, o: *mut RigSkinDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let skin = h.scene.meshes.get(mesh).ok_or(RIG_ERR_NOT_FOUND)?.skin.as_ref().ok_or(RIG_ERR_NOT_FOUND)?;
        let counts: Vec<u32> = skin.influences_per_vertex.iter().map(|v| v.len() as u32).collect();
        let bones: Vec<u32> = skin.influences_per_vertex.iter().flatten().map(|i| i.bone_index).collect();
        let weights: Vec<f32> = skin.influences_per_vertex.iter().flatten().map(|i| i.weight).collect();
        let ibm: Vec<f64> = skin.inverse_bind_matrices.iter().flatten().copied().collect();
        let (vertex_count, total, ibm_count) = (counts.len(), bones.len(), skin.inverse_bind_matrices.len());
        out(
            o,
            RigSkinDesc {
                counts: h.keep_u32(counts),
                vertex_count,
                bones: h.keep_u32(bones),
                weights: h.keep_f32(weights),
                total,
                inverse_bind_matrices: h.keep_f64(ibm),
                ibm_count,
            },
        )
    })
}

extern "C" fn scene_material_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.materials.len()))
}

extern "C" fn scene_get_material(s: *const RigScene, index: usize, o: *mut RigMaterialDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let m = h.scene.materials.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        out(o, RigMaterialDesc { name: h.cstr(&m.name), base_color: m.base_color, metallic: m.metallic, roughness: m.roughness })
    })
}

extern "C" fn scene_extension_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.extensions.data.len()))
}

extern "C" fn scene_get_extension(s: *const RigScene, index: usize, out_key: *mut *const c_char, out_json: *mut *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let (k, v) = h.scene.extensions.data.iter().nth(index).ok_or(RIG_ERR_NOT_FOUND)?;
        if out_key.is_null() || out_json.is_null() {
            return Err(RIG_ERR_INVALID);
        }
        out(out_key, h.cstr(k))?;
        out(out_json, h.cstr(&v.to_string()))
    })
}

extern "C" fn scene_get_metadata(s: *const RigScene, key: *const c_char, out_json: *mut *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / C string.
        let h = unsafe { hs(s) }?;
        let key = unsafe { in_str(key) }?;
        let md = &h.scene.source_metadata;
        let v: Value = match key.as_str() {
            "format" => md.format.clone().map(Value::from).ok_or(RIG_ERR_NOT_FOUND)?,
            "source_up_axis" => md.source_up_axis.map(|a| serde_json::to_value(a).unwrap_or_default()).ok_or(RIG_ERR_NOT_FOUND)?,
            "source_unit_scale_meters" => md.source_unit_scale_meters.map(Value::from).ok_or(RIG_ERR_NOT_FOUND)?,
            "source_right_handed" => Value::from(h.scene.source_right_handed),
            "adapter_id" => md.adapter_id.clone().map(Value::from).ok_or(RIG_ERR_NOT_FOUND)?,
            "source_path" => md.source_path.clone().map(Value::from).ok_or(RIG_ERR_NOT_FOUND)?,
            k => match k.strip_prefix("import_option.") {
                Some(name) => md.import_options.get(name).cloned().ok_or(RIG_ERR_NOT_FOUND)?,
                None => return Err(RIG_ERR_UNSUPPORTED),
            },
        };
        out(out_json, h.cstr(&v.to_string()))
    })
}

// ---------------------------------------------------------------- v2

/// Largest single encoded image a plugin may hand over (1 GiB).
pub const MAX_IMAGE_BYTES: usize = 1 << 30;

const WRAPS: [WrapMode; 3] = [WrapMode::Repeat, WrapMode::ClampToEdge, WrapMode::MirroredRepeat];
const MAGS: [MagFilter; 2] = [MagFilter::Nearest, MagFilter::Linear];
const MINS: [MinFilter; 6] = [
    MinFilter::Nearest,
    MinFilter::Linear,
    MinFilter::NearestMipmapNearest,
    MinFilter::LinearMipmapNearest,
    MinFilter::NearestMipmapLinear,
    MinFilter::LinearMipmapLinear,
];
const ALPHAS: [AlphaMode; 3] = [AlphaMode::Opaque, AlphaMode::Mask, AlphaMode::Blend];

fn code_of<T: PartialEq>(table: &[T], v: &T) -> u32 {
    table.iter().position(|x| x == v).unwrap_or(0) as u32
}
/// 0 = unset, else 1 + table index.
fn opt_code<T: PartialEq>(table: &[T], v: Option<&T>) -> u32 {
    v.map_or(RIG_FILTER_UNSET, |v| 1 + code_of(table, v))
}
fn from_opt_code<T: Copy>(table: &[T], c: u32) -> Result<Option<T>, i32> {
    match c {
        0 => Ok(None),
        c => table.get(c as usize - 1).copied().map(Some).ok_or(RIG_ERR_INVALID),
    }
}

fn texture_in(h: &HostScene, d: &RigTextureDesc) -> Result<IrTextureRef, i32> {
    let image = idx(d.image, h.scene.images.len())? as u32;
    if d.uv_set as usize >= MAX_UV_SETS {
        return Err(RIG_ERR_INVALID);
    }
    let wrap = |c: u32| WRAPS.get(c as usize).copied().ok_or(RIG_ERR_INVALID);
    let sampler = IrSampler {
        wrap_u: wrap(d.wrap_u)?,
        wrap_v: wrap(d.wrap_v)?,
        mag_filter: from_opt_code(&MAGS, d.mag_filter)?,
        min_filter: from_opt_code(&MINS, d.min_filter)?,
    };
    let transform = if d.has_transform != 0 {
        finite(&[d.offset[0], d.offset[1], d.rotation, d.scale[0], d.scale[1]])?;
        Some(IrUvTransform { offset: d.offset, rotation: d.rotation, scale: d.scale })
    } else {
        None
    };
    Ok(IrTextureRef { image, uv_set: d.uv_set, sampler, transform })
}

fn texture_out(t: &IrTextureRef) -> RigTextureDesc {
    let tr = t.transform.unwrap_or_default();
    RigTextureDesc {
        image: t.image as i32,
        uv_set: t.uv_set,
        wrap_u: code_of(&WRAPS, &t.sampler.wrap_u),
        wrap_v: code_of(&WRAPS, &t.sampler.wrap_v),
        mag_filter: opt_code(&MAGS, t.sampler.mag_filter.as_ref()),
        min_filter: opt_code(&MINS, t.sampler.min_filter.as_ref()),
        has_transform: u32::from(t.transform.is_some()),
        offset: tr.offset,
        rotation: tr.rotation,
        scale: tr.scale,
    }
}

extern "C" fn scene_add_image(s: *mut RigScene, image: *const RigImageDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct and buffer.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(image) }?;
        if d.data_len > MAX_IMAGE_BYTES {
            return Err(RIG_ERR_INVALID);
        }
        let data = unsafe { in_slice(d.data, d.data_len) }?.to_vec();
        // SAFETY: C strings or null.
        let (name, mut mime_type) = unsafe { (cstr_owned(d.name), cstr_owned(d.mime_type)) };
        let uri = (!d.uri.is_null()).then(|| unsafe { cstr_owned(d.uri) });
        if mime_type.is_empty()
            && let Some(m) = IrImage::sniff_mime(&data)
        {
            mime_type = m.to_string();
        }
        h.scene.images.push(IrImage { name, mime_type, data, uri });
        Ok((h.scene.images.len() - 1) as i32)
    })
}

extern "C" fn scene_set_material_texture(s: *mut RigScene, material: i32, slot: u32, texture: *const RigTextureDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(texture) }?;
        let mi = idx(material, h.scene.materials.len())?;
        let slot = TextureSlot::from_code(slot).ok_or(RIG_ERR_INVALID)?;
        let t = texture_in(h, d)?;
        *h.scene.materials[mi].texture_mut(slot) = Some(t);
        Ok(RIG_OK)
    })
}

extern "C" fn scene_set_material_ext(s: *mut RigScene, material: i32, ext: *const RigMaterialExt) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(ext) }?;
        let mi = idx(material, h.scene.materials.len())?;
        finite(&d.emissive_factor)?;
        finite(&[d.normal_scale, d.occlusion_strength, d.alpha_cutoff])?;
        let alpha_mode = ALPHAS.get(d.alpha_mode as usize).copied().ok_or(RIG_ERR_INVALID)?;
        let m = &mut h.scene.materials[mi];
        m.emissive_factor = d.emissive_factor;
        m.normal_scale = d.normal_scale;
        m.occlusion_strength = d.occlusion_strength;
        m.alpha_mode = alpha_mode;
        m.alpha_cutoff = d.alpha_cutoff;
        m.double_sided = d.double_sided != 0;
        Ok(RIG_OK)
    })
}

extern "C" fn scene_add_animation(s: *mut RigScene, name: *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer, C string or null.
        let h = unsafe { hs_mut(s) }?;
        let name = unsafe { cstr_owned(name) };
        h.scene.animations.push(IrAnimationClip { name, channels: vec![] });
        Ok((h.scene.animations.len() - 1) as i32)
    })
}

extern "C" fn scene_add_anim_channel(s: *mut RigScene, clip: i32, channel: *const RigAnimChannelDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / plugin struct and buffers.
        let h = unsafe { hs_mut(s) }?;
        let d = unsafe { in_ref(channel) }?;
        let ci = idx(clip, h.scene.animations.len())?;
        if d.reserved != 0 {
            return Err(RIG_ERR_INVALID);
        }
        let sc = &h.scene;
        let target = match d.target_kind {
            RIG_ANIM_TARGET_BONE => {
                let sk = &sc.skeletons[idx(d.target, sc.skeletons.len())?];
                AnimTarget::Bone { skeleton: sk.id, bone_id: sk.bones[idx(d.bone, sk.bones.len())?].id }
            }
            RIG_ANIM_TARGET_NODE => AnimTarget::Node { node: sc.nodes[idx(d.target, sc.nodes.len())?].id },
            RIG_ANIM_TARGET_MORPH => AnimTarget::Morph { mesh: sc.meshes[idx(d.target, sc.meshes.len())?].id },
            _ => return Err(RIG_ERR_INVALID),
        };
        let path = AnimPath::from_code(d.path).ok_or(RIG_ERR_INVALID)?;
        let interpolation = Interpolation::from_code(d.interpolation).ok_or(RIG_ERR_INVALID)?;
        let times = unsafe { in_slice(d.times, d.key_count) }?.to_vec();
        let values = unsafe { in_slice(d.values, d.value_count) }?.to_vec();
        let ch = IrAnimChannel { target, path, interpolation, times, values };
        if ch.problem().is_some() {
            return Err(RIG_ERR_INVALID);
        }
        if let AnimTarget::Morph { mesh } = target
            && sc.mesh(mesh).map(|m| m.blend_shapes.len()) != ch.width()
        {
            return Err(RIG_ERR_INVALID); // one weight per morph target
        }
        let c = &mut h.scene.animations[ci];
        c.channels.push(ch);
        Ok((c.channels.len() - 1) as i32)
    })
}

extern "C" fn scene_image_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.images.len()))
}

extern "C" fn scene_get_image(s: *const RigScene, index: usize, o: *mut RigImageDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let img = h.scene.images.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        let uri = img.uri.as_deref().map_or(std::ptr::null(), |u| h.cstr(u));
        out(o, RigImageDesc { name: h.cstr(&img.name), mime_type: h.cstr(&img.mime_type), data: img.data.as_ptr(), data_len: img.data.len(), uri })
    })
}

extern "C" fn scene_get_material_texture(s: *const RigScene, material: usize, slot: u32, o: *mut RigTextureDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let m = h.scene.materials.get(material).ok_or(RIG_ERR_NOT_FOUND)?;
        let slot = TextureSlot::from_code(slot).ok_or(RIG_ERR_INVALID)?;
        let t = m.texture(slot).ok_or(RIG_ERR_NOT_FOUND)?;
        out(o, texture_out(t))
    })
}

extern "C" fn scene_get_material_ext(s: *const RigScene, material: usize, o: *mut RigMaterialExt) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let m = h.scene.materials.get(material).ok_or(RIG_ERR_NOT_FOUND)?;
        out(
            o,
            RigMaterialExt {
                emissive_factor: m.emissive_factor,
                normal_scale: m.normal_scale,
                occlusion_strength: m.occlusion_strength,
                alpha_mode: code_of(&ALPHAS, &m.alpha_mode),
                alpha_cutoff: m.alpha_cutoff,
                double_sided: u32::from(m.double_sided),
            },
        )
    })
}

extern "C" fn scene_animation_count(s: *const RigScene) -> usize {
    // SAFETY: host-issued pointer.
    count(|| Ok(unsafe { hs(s) }?.scene.animations.len()))
}

extern "C" fn scene_get_animation(s: *const RigScene, index: usize, out_name: *mut *const c_char, out_channel_count: *mut usize) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let a = h.scene.animations.get(index).ok_or(RIG_ERR_NOT_FOUND)?;
        if out_name.is_null() || out_channel_count.is_null() {
            return Err(RIG_ERR_INVALID);
        }
        out(out_name, h.cstr(&a.name))?;
        out(out_channel_count, a.channels.len())
    })
}

extern "C" fn scene_get_anim_channel(s: *const RigScene, clip: usize, index: usize, o: *mut RigAnimChannelDesc) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        let sc = &h.scene;
        let c = sc.animations.get(clip).and_then(|a| a.channels.get(index)).ok_or(RIG_ERR_NOT_FOUND)?;
        let pos = |p: Option<usize>| p.map(|i| i as i32).ok_or(RIG_ERR_NOT_FOUND);
        let (target_kind, target, bone) = match c.target {
            AnimTarget::Bone { skeleton, bone_id } => {
                let si = pos(sc.skeletons.iter().position(|k| k.id == skeleton))?;
                (RIG_ANIM_TARGET_BONE, si, pos(sc.skeletons[si as usize].index_of(bone_id))?)
            }
            AnimTarget::Node { node } => (RIG_ANIM_TARGET_NODE, pos(sc.nodes.iter().position(|n| n.id == node))?, -1),
            AnimTarget::Morph { mesh } => (RIG_ANIM_TARGET_MORPH, pos(sc.meshes.iter().position(|m| m.id == mesh))?, -1),
        };
        out(
            o,
            RigAnimChannelDesc {
                target_kind,
                target,
                bone,
                path: c.path.code(),
                interpolation: c.interpolation.code(),
                reserved: 0,
                times: c.times.as_ptr(),
                key_count: c.times.len(),
                values: c.values.as_ptr(),
                value_count: c.values.len(),
            },
        )
    })
}

// ---------------------------------------------------------------- v3

extern "C" fn scene_get_rig_json(s: *const RigScene, out_json: *mut *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer.
        let h = unsafe { hs(s) }?;
        if out_json.is_null() {
            return Err(RIG_ERR_INVALID);
        }
        let text = crate::rig_json::to_json(&h.scene).to_string();
        out(out_json, h.cstr(&text))
    })
}

extern "C" fn scene_set_rig_json(s: *mut RigScene, json: *const c_char) -> i32 {
    run(|| {
        // SAFETY: host-issued pointer / C string.
        let h = unsafe { hs_mut(s) }?;
        let text = match unsafe { in_str(json) } {
            Ok(t) => t,
            Err(e) => {
                h.report.error("RIG_JSON_INVALID", "rig data is null or not UTF-8, nothing applied");
                return Err(e);
            }
        };
        match crate::rig_json::apply(&mut h.scene, &mut h.report, &text) {
            RIG_OK => Ok(RIG_OK),
            rc => Err(rc),
        }
    })
}

/// The host function table, stamped with the plugin's declared version
/// (`api_version_supported(version)` must hold). All functions are always
/// present; a v1 plugin simply never reads past the v1 prefix, a v2 plugin
/// past the v2 prefix.
pub(crate) fn host_table(version: u32) -> RigHost {
    debug_assert!(api_version_supported(version));
    RigHost {
        api_version: version,
        log: host_log,
        alloc: host_alloc,
        free: host_free,
        is_cancelled: host_is_cancelled,
        progress: host_progress,
        read_file: host_read_file,
        write_file: host_write_file,
        scene_set_metadata,
        scene_add_node,
        scene_add_mesh,
        scene_set_vertex_attr,
        scene_add_submesh,
        scene_add_morph_target,
        scene_add_skeleton,
        scene_add_bone,
        scene_set_skin_weights,
        scene_add_material,
        scene_set_extension,
        scene_report,
        scene_node_count,
        scene_get_node,
        scene_mesh_count,
        scene_get_mesh,
        scene_get_vertex_attr,
        scene_get_submesh,
        scene_get_morph,
        scene_skeleton_count,
        scene_get_skeleton,
        scene_get_bone,
        scene_get_skin,
        scene_material_count,
        scene_get_material,
        scene_extension_count,
        scene_get_extension,
        scene_get_metadata,
        report_add,
        scene_add_image,
        scene_set_material_texture,
        scene_set_material_ext,
        scene_add_animation,
        scene_add_anim_channel,
        scene_image_count,
        scene_get_image,
        scene_get_material_texture,
        scene_get_material_ext,
        scene_animation_count,
        scene_get_animation,
        scene_get_anim_channel,
        scene_get_rig_json,
        scene_set_rig_json,
    }
}
