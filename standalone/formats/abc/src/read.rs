//! Alembic archive -> IR (ADR-0063).
//!
//! One walk over the object tree ([`crate::archive`]) maps
//!
//! * `AbcGeom_Xform` objects to nodes: the op stack (`.ops`, `.vals`) of the
//!   first sample is the rest transform, later samples become node
//!   translation / rotation / scale channels of one clip; `.inherits = false`
//!   is converted to a parent-relative transform;
//! * `AbcGeom_PolyMesh` and `AbcGeom_SubD` (control cage) objects to meshes:
//!   Alembic faces are clockwise, so corners are reversed; n-gons are ear
//!   clipped by `fmt_obj::tri`; geometry parameters (`N`, `uv`, colour and
//!   extra UV sets in `.arbGeomParams`) are expanded by their scope
//!   (constant, uniform, varying, vertex, face-varying; indexed or not),
//!   splitting points into one vertex per distinct corner value;
//!   `AbcGeom_FaceSet` children become submeshes with a material named after
//!   the set;
//! * animated points (point caches) to the sample selected by the import
//!   option `frame`, or, with `point_cache = "morphs"`, to one morph target
//!   per sample driven by a weight channel (exact at the samples and equal
//!   to linear point interpolation between them).
//!
//! A geometry object that is the only geometry child of an Xform is
//! attached to that Xform's node (Alembic stores the transform and the shape
//! as two objects; Blender, Maya and Houdini write them this way). Curves,
//! points, cameras, lights, NURBS patches and materials have no IR
//! equivalent and are reported by name and count. Alembic has no units or
//! up axis; Y-up metres are assumed (the convention of the format and of
//! the Blender and Maya exporters), `up_axis = "z"` converts a Z-up archive.

use crate::archive::{Archive, Object, Pod, Prop, PropType, TimeSampling};
use crate::ogawa::Error as OgawaError;
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul, quat_from_axis_angle};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Most morph-target vertices (`samples x vertices`) one point cache may
/// turn into; above it the cache falls back to one sample.
pub const MAX_MORPH_VERTICES: usize = 8_000_000;
/// Names listed in one "dropped objects" message.
const MAX_LISTED: usize = 12;

// ------------------------------------------------------------------ report

/// Reporting with per-code counts, flushed once at the end.
struct Tally {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
}

impl Tally {
    fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    fn flush(&self, w: &mut SceneWriter) {
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            w.report(*cat, *sev, code, &m);
        }
    }
}

fn listed(names: &[String]) -> String {
    let mut s = names.iter().take(MAX_LISTED).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > MAX_LISTED {
        s.push_str(&format!(" and {} more", names.len() - MAX_LISTED));
    }
    s
}

// ------------------------------------------------------------------ options

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointCache {
    FirstSample,
    Morphs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Sample index read from animated geometry (clamped per property).
    pub frame: u32,
    pub z_up: bool,
    pub point_cache: PointCache,
}

impl Options {
    /// Options JSON as validated (and defaulted) by the host.
    pub fn parse(json: &str) -> Self {
        let v: J = serde_json::from_str(json).unwrap_or(J::Null);
        let frame = v.get("frame").and_then(J::as_u64).map_or(0, |f| u32::try_from(f).unwrap_or(u32::MAX));
        let z_up = v.get("up_axis").and_then(J::as_str) == Some("z");
        let point_cache = if v.get("point_cache").and_then(J::as_str) == Some("morphs") { PointCache::Morphs } else { PointCache::FirstSample };
        Self { frame, z_up, point_cache }
    }
}

// ------------------------------------------------------------------ schema

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Group,
    Xform,
    PolyMesh,
    SubD,
    FaceSet,
    Curves,
    Points,
    Camera,
    Light,
    NuPatch,
    Material,
    Unknown,
}

pub fn kind_of(o: &Object) -> Kind {
    let s = o.schema();
    let is = |p: &str| s.starts_with(p);
    if s.is_empty() {
        Kind::Group
    } else if is("AbcGeom_Xform_v") {
        Kind::Xform
    } else if is("AbcGeom_PolyMesh_v") {
        Kind::PolyMesh
    } else if is("AbcGeom_SubD_v") {
        Kind::SubD
    } else if is("AbcGeom_FaceSet_v") {
        Kind::FaceSet
    } else if is("AbcGeom_Curve_v") {
        Kind::Curves
    } else if is("AbcGeom_Points_v") {
        Kind::Points
    } else if is("AbcGeom_Camera_v") {
        Kind::Camera
    } else if is("AbcGeom_Light_v") {
        Kind::Light
    } else if is("AbcGeom_NuPatch_v") {
        Kind::NuPatch
    } else if is("AbcMaterial_Material_v") {
        Kind::Material
    } else {
        Kind::Unknown
    }
}

fn is_mesh(k: Kind) -> bool {
    matches!(k, Kind::PolyMesh | Kind::SubD)
}

// ------------------------------------------------------------------ xform

/// `XformOperationType` (`AbcGeom/Foundation.h`).
const OP_SCALE: u8 = 0;
const OP_TRANSLATE: u8 = 1;
const OP_ROTATE: u8 = 2;
const OP_MATRIX: u8 = 3;
const OP_ROTATE_X: u8 = 4;
const OP_ROTATE_Y: u8 = 5;
const OP_ROTATE_Z: u8 = 6;

fn op_channels(ty: u8) -> Option<usize> {
    Some(match ty {
        OP_SCALE | OP_TRANSLATE => 3,
        OP_ROTATE => 4,
        OP_MATRIX => 16,
        OP_ROTATE_X | OP_ROTATE_Y | OP_ROTATE_Z => 1,
        _ => return None,
    })
}

fn rot_m(axis: [f64; 3], deg: f64) -> Mat4 {
    match bw_math::normalize(axis) {
        Some(a) => Trs { r: quat_from_axis_angle(a, deg.to_radians()), ..Trs::IDENTITY }.to_mat4(),
        None => IDENTITY,
    }
}

/// The matrix of an op stack (`XformSample::getMatrix`): the first op is
/// the outermost, `M = M0 * M1 * ...` for column vectors. Alembic matrices
/// are row-major for row vectors, which is the same memory layout as the
/// IR's column-major matrices for column vectors. Missing channels keep
/// their defaults (scale 1, matrix identity, everything else 0).
pub fn xform_matrix(ops: &[u8], vals: &[f64]) -> Mat4 {
    let mut m = IDENTITY;
    let mut at = 0usize;
    for &b in ops {
        let ty = b >> 4;
        let Some(n) = op_channels(ty) else { continue };
        let ch = |i: usize, d: f64| vals.get(at + i).copied().unwrap_or(d);
        let om = match ty {
            OP_SCALE => Trs { s: [ch(0, 1.0), ch(1, 1.0), ch(2, 1.0)], ..Trs::IDENTITY }.to_mat4(),
            OP_TRANSLATE => Trs { t: [ch(0, 0.0), ch(1, 0.0), ch(2, 0.0)], ..Trs::IDENTITY }.to_mat4(),
            OP_ROTATE => rot_m([ch(0, 0.0), ch(1, 0.0), ch(2, 0.0)], ch(3, 0.0)),
            OP_ROTATE_X => rot_m([1.0, 0.0, 0.0], ch(0, 0.0)),
            OP_ROTATE_Y => rot_m([0.0, 1.0, 0.0], ch(0, 0.0)),
            OP_ROTATE_Z => rot_m([0.0, 0.0, 1.0], ch(0, 0.0)),
            _ => {
                let mut x = IDENTITY;
                for (k, v) in x.iter_mut().enumerate() {
                    *v = ch(k, if k % 5 == 0 { 1.0 } else { 0.0 });
                }
                x
            }
        };
        m = mat4_mul(&m, &om);
        at += n;
    }
    m
}

/// Largest sample index whose time is <= `t` (`ISampleSelector` floor).
pub fn floor_index(ts: &TimeSampling, n: u32, t: f64) -> u32 {
    if n <= 1 {
        return 0;
    }
    let (mut lo, mut hi) = (0u32, n - 1);
    if ts.sample_time(0).is_none_or(|t0| t < t0) {
        return 0;
    }
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        match ts.sample_time(mid as usize) {
            Some(tm) if tm <= t + 1e-9 * t.abs().max(1.0) => lo = mid,
            _ => hi = mid - 1,
        }
    }
    lo
}

struct XformRec {
    /// Local matrix per stored sample (file space).
    mats: Vec<Mat4>,
    /// `.inherits` per sample.
    inherits: Vec<bool>,
    /// Sample times of `mats` (one entry when static).
    times: Vec<f64>,
    vals_ts: TimeSampling,
    inh_ts: TimeSampling,
    animated: bool,
}

impl XformRec {
    fn identity() -> Self {
        Self {
            mats: vec![IDENTITY],
            inherits: vec![true],
            times: vec![0.0],
            vals_ts: TimeSampling::default(),
            inh_ts: TimeSampling::default(),
            animated: false,
        }
    }
    fn at(&self, t: Option<f64>) -> (Mat4, bool) {
        match t {
            None => (self.mats[0], self.inherits[0]),
            Some(t) => {
                let i = floor_index(&self.vals_ts, self.mats.len() as u32, t) as usize;
                let j = floor_index(&self.inh_ts, self.inherits.len() as u32, t) as usize;
                (self.mats[i.min(self.mats.len() - 1)], self.inherits[j.min(self.inherits.len() - 1)])
            }
        }
    }
}

fn read_xform(ar: &Archive, o: &Object, t: &mut Tally) -> Result<XformRec, OgawaError> {
    let Some(x) = o.prop(".xform").filter(|p| p.ty == PropType::Compound) else { return Ok(XformRec::identity()) };
    let ops: Vec<u8> = match x.child(".ops").filter(|p| p.ty == PropType::Scalar && p.pod == Pod::U8 && p.num_samples > 0) {
        Some(p) => ar.sample(p, 0)?.bytes.to_vec(),
        None => Vec::new(),
    };
    let unknown = ops.iter().filter(|b| op_channels(*b >> 4).is_none()).count();
    if unknown > 0 {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_XFORM_OP_UNSUPPORTED", format!("{}: {unknown} transform op(s) of unknown type ignored", o.path));
    }
    let mut rec = XformRec::identity();
    if let Some(v) = x.child(".vals").filter(|p| p.ty != PropType::Compound && !p.pod.is_string() && p.num_samples > 0) {
        rec.mats.clear();
        for i in 0..v.num_samples {
            rec.mats.push(xform_matrix(&ops, &ar.sample(v, i)?.f64s()?));
        }
        rec.vals_ts = ar.time_sampling(v).clone();
        rec.animated = !v.is_constant() && v.num_samples > 1;
        rec.times = (0..v.num_samples as usize).map(|i| rec.vals_ts.sample_time(i).unwrap_or(0.0)).collect();
    } else if !ops.is_empty() {
        rec.mats = vec![xform_matrix(&ops, &[])];
    }
    if let Some(p) = x.child(".inherits").filter(|p| p.ty == PropType::Scalar && p.num_samples > 0) {
        rec.inherits =
            (0..p.num_samples).map(|i| ar.sample(p, i).and_then(|s| s.i64s()).map(|v| v.first().copied().unwrap_or(1) != 0)).collect::<Result<_, _>>()?;
        rec.inh_ts = ar.time_sampling(p).clone();
        if !p.is_constant() && p.num_samples > 1 {
            rec.animated = true;
            let extra: Vec<f64> = (0..p.num_samples as usize).filter_map(|i| rec.inh_ts.sample_time(i)).collect();
            rec.times = union(&rec.times, &extra);
        }
    }
    Ok(rec)
}

fn union(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut v: Vec<f64> = a.iter().chain(b).copied().filter(|x| x.is_finite()).collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|x, y| (*x - *y).abs() <= 1e-9 * x.abs().max(1.0));
    v
}

// ------------------------------------------------------------------ geometry parameters

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Constant,
    Uniform,
    Vertex,
    FaceVarying,
}

/// A geometry parameter expanded to flat values plus optional indices.
struct Param {
    name: String,
    comps: usize,
    scope: Scope,
    values: Vec<f64>,
    indices: Option<Vec<i64>>,
}

impl Param {
    /// Value index for face `f`, corner `c` (absolute), point `p`.
    fn element(&self, f: usize, c: usize, p: usize) -> usize {
        let e = match self.scope {
            Scope::Constant => 0,
            Scope::Uniform => f,
            Scope::Vertex => p,
            Scope::FaceVarying => c,
        };
        match &self.indices {
            Some(ix) => ix.get(e).map_or(usize::MAX, |&i| usize::try_from(i).unwrap_or(usize::MAX)),
            None => e,
        }
    }
    fn get(&self, e: usize) -> Option<&[f64]> {
        self.values.get(e * self.comps..e * self.comps + self.comps)
    }
    fn splits(&self) -> bool {
        matches!(self.scope, Scope::Uniform | Scope::FaceVarying) || (self.indices.is_some() && self.scope != Scope::Constant)
    }
}

/// Element counts of one mesh sample for scope validation.
struct Counts {
    faces: usize,
    corners: usize,
    points: usize,
}

/// Read a geometry parameter (an array property, or a compound with
/// `.vals` and `.indices`; `AbcGeom/IGeomParam.h`) at sample `k`.
fn read_param(ar: &Archive, p: &Prop, k: u32, n: &Counts) -> Result<Option<Param>, String> {
    let (vals, idx) = match p.ty {
        PropType::Array => (p, None),
        PropType::Compound => match p.child(".vals").filter(|v| v.ty == PropType::Array) {
            Some(v) => (v, p.child(".indices").filter(|i| i.ty == PropType::Array)),
            None => return Ok(None),
        },
        PropType::Scalar => return Ok(None),
    };
    if vals.pod.is_string() || vals.num_samples == 0 {
        return Ok(None);
    }
    let s = ar.sample(vals, k.min(vals.num_samples - 1)).map_err(|e| e.to_string())?;
    let comps = vals.extent.max(1);
    let values = s.f64s().map_err(|e| e.to_string())?;
    let indices = match idx {
        Some(ip) if ip.num_samples > 0 => Some(ar.sample(ip, k.min(ip.num_samples - 1)).and_then(|s| s.i64s()).map_err(|e| e.to_string())?),
        _ => None,
    };
    let elements = indices.as_ref().map_or(values.len() / comps, Vec::len);
    let scope = match p.meta.get("geoScope") {
        "con" => Scope::Constant,
        "uni" => Scope::Uniform,
        "var" | "vtx" => Scope::Vertex,
        "fvr" => Scope::FaceVarying,
        // No scope: inferred from the element count, corners first.
        _ if elements == n.corners => Scope::FaceVarying,
        _ if elements == n.points => Scope::Vertex,
        _ if elements == n.faces => Scope::Uniform,
        _ if elements == 1 => Scope::Constant,
        _ => return Err(format!("{elements} element(s) match no scope")),
    };
    let want = match scope {
        Scope::Constant => 1,
        Scope::Uniform => n.faces,
        Scope::Vertex => n.points,
        Scope::FaceVarying => n.corners,
    };
    if elements < want {
        return Err(format!("{elements} element(s) for a scope that needs {want}"));
    }
    if let Some(ix) = &indices
        && ix.iter().take(want).any(|&i| i < 0 || i as usize >= values.len() / comps)
    {
        return Err("an index is out of range".into());
    }
    Ok(Some(Param { name: p.name.clone(), comps, scope, values, indices }))
}

// ------------------------------------------------------------------ mesh

struct MeshOut {
    name: String,
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    normals: Option<Vec<f32>>,
    uvs: Vec<Vec<f32>>,
    colors: Vec<Vec<f32>>,
    /// (first index, index count, face set name).
    submeshes: Vec<(u32, u32, Option<String>)>,
    morphs: Vec<(String, Vec<[f32; 3]>)>,
    /// Sample times of the morph targets (one per morph, plus the base).
    morph_times: Vec<f64>,
    morph_base: usize,
}

struct Ctx<'a, 'b> {
    ar: &'b Archive<'a>,
    opt: Options,
    /// File space -> IR space (a signed permutation; identity for Y-up).
    c: Mat4,
    t: Tally,
}

impl Ctx<'_, '_> {
    fn apply(&self, v: [f64; 3]) -> [f64; 3] {
        let c = &self.c;
        [c[0] * v[0] + c[4] * v[1] + c[8] * v[2], c[1] * v[0] + c[5] * v[1] + c[9] * v[2], c[2] * v[0] + c[6] * v[1] + c[10] * v[2]]
    }
    fn conj(&self, m: &Mat4) -> Mat4 {
        let ci = mat4_inverse(&self.c).unwrap_or(IDENTITY);
        mat4_mul(&mat4_mul(&self.c, m), &ci)
    }

    fn arr<'p>(&self, geom: &'p Prop, name: &str) -> Option<&'p Prop> {
        geom.child(name).filter(|p| p.ty == PropType::Array && p.num_samples > 0)
    }

    fn build_mesh(&mut self, o: &Object, kind: Kind) -> Result<Option<MeshOut>, OgawaError> {
        let path = o.path.clone();
        let Some(geom) = o.prop(".geom").filter(|p| p.ty == PropType::Compound) else {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_MESH_EMPTY", format!("{path}: no .geom properties; the mesh is empty"));
            return Ok(None);
        };
        let (Some(pp), Some(fip), Some(fcp)) = (self.arr(geom, "P"), self.arr(geom, ".faceIndices"), self.arr(geom, ".faceCounts")) else {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_MESH_EMPTY", format!("{path}: no P, .faceIndices or .faceCounts samples; the mesh is empty"));
            return Ok(None);
        };
        let ns = pp.num_samples;
        let k = self.opt.frame.min(ns - 1);
        let topo_animated = (!fip.is_constant() && fip.num_samples > 1) || (!fcp.is_constant() && fcp.num_samples > 1);
        let points_animated = !pp.is_constant() && ns > 1;
        let pts = self.ar.sample(pp, k)?.f64s()?;
        let comps = pp.extent.max(1);
        if comps != 3 {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, "ABC_MESH_EMPTY", format!("{path}: P has {comps} components, not 3; the mesh is empty"));
            return Ok(None);
        }
        let np = pts.len() / 3;
        let fi = self.ar.sample(fip, k.min(fip.num_samples - 1))?.i64s()?;
        let fc = self.ar.sample(fcp, k.min(fcp.num_samples - 1))?.i64s()?;

        // SubD extras.
        let mut holes: BTreeSet<i64> = BTreeSet::new();
        if kind == Kind::SubD {
            let scheme = match geom.child(".scheme").filter(|p| p.ty == PropType::Scalar && p.pod.is_string() && p.num_samples > 0) {
                Some(p) => self.ar.sample(p, 0)?.strings()?.into_iter().next().unwrap_or_default(),
                None => "catmull-clark".into(),
            };
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_SUBD_CAGE",
                format!("{path}: subdivision surface ('{scheme}') imported as its control cage; subdivision, creases and corners are not applied"),
            );
            if let Some(h) = self.arr(geom, ".holes") {
                holes = self.ar.sample(h, k.min(h.num_samples - 1))?.i64s()?.into_iter().collect();
            }
        }

        // Faces -> corners.
        let mut faces: Vec<(usize, usize, usize)> = Vec::new(); // (face, first corner, n)
        let mut at = 0usize;
        let mut bad = 0usize;
        for (f, &c) in fc.iter().enumerate() {
            let c = usize::try_from(c).unwrap_or(0);
            if at.checked_add(c).is_none_or(|e| e > fi.len()) {
                bad += fc.len() - f;
                break;
            }
            if c < 3 || holes.contains(&(f as i64)) || fi[at..at + c].iter().any(|&v| v < 0 || v as usize >= np) {
                bad += 1;
            } else {
                faces.push((f, at, c));
            }
            at += c;
        }
        if bad > 0 {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "ABC_FACES_DROPPED",
                format!("{path}: {bad} face(s) dropped (fewer than 3 corners, holes, or invalid point indices)"),
            );
        }
        let counts = Counts { faces: fc.len(), corners: fi.len(), points: np };

        // Geometry parameters.
        let drop_param = |t: &mut Tally, name: &str, why: &str| {
            t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_GEOM_PARAM_DROPPED", format!("{path}: geometry parameter '{name}' dropped: {why}"));
        };
        let mut normals: Option<Param> = None;
        if let Some(np_) = geom.child("N") {
            match read_param(self.ar, np_, k, &counts) {
                Ok(Some(p)) if p.comps == 3 => normals = Some(p),
                Ok(Some(p)) => drop_param(&mut self.t, &p.name, "normals need 3 components"),
                Ok(None) => drop_param(&mut self.t, "N", "not a numeric array"),
                Err(e) => drop_param(&mut self.t, "N", &e),
            }
        }
        let mut uvs: Vec<Param> = Vec::new();
        let mut colors: Vec<Param> = Vec::new();
        if let Some(uvp) = geom.child("uv") {
            match read_param(self.ar, uvp, k, &counts) {
                Ok(Some(p)) if p.comps == 2 => uvs.push(p),
                Ok(Some(p)) => drop_param(&mut self.t, &p.name, "UVs need 2 components"),
                Ok(None) => drop_param(&mut self.t, "uv", "not a numeric array"),
                Err(e) => drop_param(&mut self.t, "uv", &e),
            }
        }
        let mut arb_dropped: Vec<String> = Vec::new();
        if let Some(arb) = geom.child(".arbGeomParams") {
            for p in &arb.children {
                let vals_prop = if p.ty == PropType::Compound { p.child(".vals") } else { Some(p) };
                let interp = p.meta.get("interpretation");
                let ext = vals_prop.map_or(0, |v| v.extent);
                let is_float = vals_prop.is_some_and(|q| matches!(q.pod, Pod::F16 | Pod::F32 | Pod::F64));
                let role = match (ext, interp) {
                    (2, "vector" | "" | "point") if is_float => 'u',
                    (3, "rgb") | (4, "rgba") if is_float => 'c',
                    _ => 'x',
                };
                if role == 'x' {
                    arb_dropped.push(p.name.clone());
                    continue;
                }
                match read_param(self.ar, p, k, &counts) {
                    Ok(Some(mut q)) => {
                        if role == 'u' {
                            let source = p.meta.get("sourceName");
                            if !source.is_empty() {
                                q.name = source.to_string();
                            }
                            uvs.push(q);
                        } else {
                            colors.push(q);
                        }
                    }
                    Ok(None) => arb_dropped.push(p.name.clone()),
                    Err(e) => drop_param(&mut self.t, &p.name, &e),
                }
            }
        }
        if uvs.len() > 1 {
            let names: Vec<String> = uvs.iter().map(|u| u.name.clone()).collect();
            self.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "ABC_UV_SETS", format!("{path}: UV sets in order: {}", names.join(", ")));
        }
        if !arb_dropped.is_empty() {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "ABC_ARB_GEOM_PARAM_DROPPED",
                format!("{path}: {} arbitrary geometry parameter(s) with no IR attribute dropped: {}", arb_dropped.len(), listed(&arb_dropped)),
            );
        }
        if geom.child(".velocities").is_some() {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "ABC_VELOCITIES_DROPPED", format!("{path}: point velocities (motion blur data) are not imported"));
        }

        // Vertices.
        let all: Vec<&Param> = normals.iter().chain(uvs.iter()).chain(colors.iter()).collect();
        let split = all.iter().any(|p| p.splits());
        let mut point_of: Vec<usize> = Vec::new();
        let mut rep: Vec<(usize, usize)> = Vec::new();
        let mut corner_vertex: Vec<u32> = vec![0; fi.len()];
        if split {
            let mut seen: HashMap<(usize, Vec<u64>), u32> = HashMap::new();
            for &(f, c0, n) in &faces {
                for c in c0..c0 + n {
                    let pt = fi[c] as usize;
                    let key: Vec<u64> = all
                        .iter()
                        .flat_map(|p| match p.get(p.element(f, c, pt)) {
                            Some(x) => x.iter().map(|x| x.to_bits()).collect::<Vec<u64>>(),
                            None => vec![u64::MAX; p.comps],
                        })
                        .collect();
                    let id = *seen.entry((pt, key)).or_insert_with(|| {
                        point_of.push(pt);
                        rep.push((f, c));
                        (point_of.len() - 1) as u32
                    });
                    corner_vertex[c] = id;
                }
            }
            // Every point became exactly one vertex (the values agree at
            // each point, as in Bonewrite's own archives): keep the file's
            // point order instead of the first-use order.
            let mut hit = vec![false; np];
            let permutation = point_of.len() == np && point_of.iter().all(|&pt| !std::mem::replace(&mut hit[pt], true));
            if permutation {
                let mut rep_by_point = vec![(0, 0); np];
                for (v, &pt) in point_of.iter().enumerate() {
                    rep_by_point[pt] = rep[v];
                }
                rep = rep_by_point;
                for &(_, c0, n) in &faces {
                    for c in c0..c0 + n {
                        corner_vertex[c] = fi[c] as u32;
                    }
                }
                point_of = (0..np).collect();
            } else {
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "ABC_VERTICES_SPLIT",
                    "face-varying or uniform geometry parameters: points split into one vertex per distinct corner value",
                );
            }
        } else {
            point_of = (0..np).collect();
            rep = vec![(0, 0); np];
            for &(_, c0, n) in &faces {
                for c in c0..c0 + n {
                    corner_vertex[c] = fi[c] as u32;
                }
            }
            // Vertex-scoped parameters only: any face/corner of a point works.
            for &(f, c0, n) in &faces {
                for c in c0..c0 + n {
                    rep[fi[c] as usize] = (f, c);
                }
            }
        }
        let nv = point_of.len();
        let pos_of = |pts: &[f64], pt: usize| [pts[pt * 3], pts[pt * 3 + 1], pts[pt * 3 + 2]];
        let positions: Vec<[f32; 3]> = point_of.iter().map(|&pt| self.apply(pos_of(&pts, pt)).map(|x| x as f32)).collect();

        // Triangles, grouped by face set (Alembic faces are clockwise).
        let mut face_group: HashMap<usize, usize> = HashMap::new();
        let mut groups: Vec<String> = Vec::new();
        let mut overlap = 0usize;
        for c in &o.children {
            if kind_of(c) != Kind::FaceSet {
                continue;
            }
            let Some(fs) = c.prop(".faceset").and_then(|p| p.child(".faces")).filter(|p| p.ty == PropType::Array && p.num_samples > 0) else { continue };
            let list = self.ar.sample(fs, k.min(fs.num_samples - 1))?.i64s()?;
            let g = groups.len();
            groups.push(c.name.clone());
            for f in list {
                if let Ok(f) = usize::try_from(f) {
                    match face_group.entry(f) {
                        std::collections::hash_map::Entry::Occupied(_) => overlap += 1,
                        std::collections::hash_map::Entry::Vacant(v) => {
                            v.insert(g);
                        }
                    }
                }
            }
        }
        if overlap > 0 {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_FACESET_OVERLAP",
                format!("{path}: {overlap} face(s) belong to more than one face set; the first set keeps them"),
            );
        }
        let mut tris_by_group: Vec<Vec<u32>> = vec![Vec::new(); groups.len() + 1];
        let mut tri = Vec::new();
        let mut poly: Vec<[f64; 3]> = Vec::new();
        let mut corners: Vec<usize> = Vec::new();
        for &(f, c0, n) in &faces {
            corners.clear();
            corners.extend((c0..c0 + n).rev());
            poly.clear();
            poly.extend(corners.iter().map(|&c| pos_of(&pts, fi[c] as usize)));
            tri.clear();
            fmt_obj::tri::triangulate(&poly, &mut tri);
            let g = face_group.get(&f).copied().unwrap_or(groups.len());
            for t in &tri {
                tris_by_group[g].extend(t.iter().map(|&i| corner_vertex[corners[i]]));
            }
        }
        let mut indices: Vec<u32> = Vec::new();
        let mut submeshes = Vec::new();
        for (g, list) in tris_by_group.iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            let name = groups.get(g).cloned();
            if !groups.is_empty() {
                submeshes.push((indices.len() as u32, list.len() as u32, name));
            }
            indices.extend_from_slice(list);
        }
        if !groups.is_empty() {
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "ABC_FACESETS_TO_SUBMESHES",
                "face sets became submeshes with a material named after each set (Alembic stores no material data)",
            );
        }
        if indices.is_empty() {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_MESH_EMPTY", format!("{path}: no valid faces; the mesh is not imported"));
            return Ok(None);
        }

        // Attributes.
        let mut missing = false;
        let mut gather = |p: &Param, d: &[f64]| -> Vec<f64> {
            let mut out = Vec::with_capacity(nv * p.comps);
            for v in 0..nv {
                let (f, c) = rep[v];
                match p.get(p.element(f, c, point_of[v])) {
                    Some(x) => out.extend_from_slice(x),
                    None => {
                        missing = true;
                        out.extend_from_slice(&d[..p.comps]);
                    }
                }
            }
            out
        };
        let normals_out =
            normals.as_ref().map(|p| gather(p, &[0.0, 1.0, 0.0]).chunks(3).flat_map(|n| self.apply([n[0], n[1], n[2]]).map(|x| x as f32)).collect());
        let uvs_out: Vec<Vec<f32>> = uvs.iter().map(|p| gather(p, &[0.0, 0.0]).chunks(2).flat_map(|t| [t[0] as f32, (1.0 - t[1]) as f32]).collect()).collect();
        let colors_out: Vec<Vec<f32>> = colors
            .iter()
            .map(|p| {
                gather(p, &[1.0, 1.0, 1.0, 1.0])
                    .chunks(p.comps)
                    .flat_map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, c.get(3).map_or(1.0, |a| *a as f32)])
                    .collect()
            })
            .collect();
        if missing {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_GEOM_PARAM_INCOMPLETE",
                format!("{path}: some geometry parameter values were missing; defaults used"),
            );
        }

        // Point caches.
        let mut morphs = Vec::new();
        let mut morph_times = Vec::new();
        if topo_animated {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "ABC_TOPOLOGY_ANIMATED",
                format!("{path}: the topology changes over {ns} samples; only sample {k} is imported (no morph targets are possible)"),
            );
        } else if points_animated {
            let ts = self.ar.time_sampling(pp).clone();
            let too_big = (ns as usize).saturating_mul(nv) > MAX_MORPH_VERTICES;
            if self.opt.point_cache == PointCache::Morphs && !too_big {
                let base: Vec<[f64; 3]> = point_of.iter().map(|&pt| self.apply(pos_of(&pts, pt))).collect();
                let mut ok = true;
                for i in 0..ns {
                    morph_times.push(ts.sample_time(i as usize).unwrap_or(0.0));
                    if i == k {
                        continue;
                    }
                    let s = self.ar.sample(pp, i)?.f64s()?;
                    if s.len() != pts.len() {
                        ok = false;
                        break;
                    }
                    let d: Vec<[f32; 3]> = point_of
                        .iter()
                        .zip(&base)
                        .map(|(&pt, b)| {
                            let q = self.apply(pos_of(&s, pt));
                            [(q[0] - b[0]) as f32, (q[1] - b[1]) as f32, (q[2] - b[2]) as f32]
                        })
                        .collect();
                    morphs.push((format!("sample_{i:04}"), d));
                }
                if ok {
                    self.t.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_INFO,
                        "ABC_POINT_CACHE_MORPHS",
                        format!("{path}: point cache of {ns} samples converted to {} morph targets with a weight channel (base: sample {k})", ns - 1),
                    );
                } else {
                    morphs.clear();
                    morph_times.clear();
                    self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "ABC_POINT_CACHE_FIRST_SAMPLE",
                        format!("{path}: point cache of {ns} samples with a changing point count; only sample {k} is imported"),
                    );
                }
            } else {
                let why = if too_big { format!(" (more than {MAX_MORPH_VERTICES} morph vertices for point_cache = \"morphs\")") } else { String::new() };
                self.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "ABC_POINT_CACHE_FIRST_SAMPLE",
                    format!("{path}: point cache of {ns} samples; only sample {k} is imported{why}"),
                );
            }
        }
        Ok(Some(MeshOut {
            name: o.name.clone(),
            positions,
            indices,
            normals: normals_out,
            uvs: uvs_out,
            colors: colors_out,
            submeshes,
            morphs,
            morph_times,
            morph_base: k as usize,
        }))
    }
}

// ------------------------------------------------------------------ walk

struct NodeRec<'o> {
    name: String,
    parent: Option<usize>,
    xf: XformRec,
    mesh_obj: Option<(&'o Object, Kind)>,
}

struct Walk<'o> {
    nodes: Vec<NodeRec<'o>>,
    dropped: BTreeMap<&'static str, Vec<String>>,
    hidden: Vec<String>,
    user_props: usize,
    instances: usize,
    unresolved: Vec<String>,
}

fn has_user_props(o: &Object) -> bool {
    let schema_compound = o.props.iter().find(|p| p.name.starts_with('.') && p.ty == PropType::Compound);
    schema_compound.and_then(|c| c.child(".userProperties")).is_some_and(|u| !u.children.is_empty())
}

fn walk<'o>(ctx: &mut Ctx, wk: &mut Walk<'o>, ar: &'o Archive, o: &'o Object, name: &str, parent: Option<usize>, depth: usize) -> Result<(), OgawaError> {
    if depth > crate::archive::MAX_DEPTH {
        return Err(crate::ogawa::corrupt("instances nested too deeply"));
    }
    // Instances (`Abc/IObject.cpp`, `IObject::getChild`): the object stands
    // for the one at `.instanceSource`.
    let mut o = o;
    if o.meta.get("isInstance") == "1" {
        let src = match o.prop(".instanceSource").filter(|p| p.ty == PropType::Scalar && p.pod.is_string() && p.num_samples > 0) {
            Some(p) => ar.sample(p, 0)?.strings()?.into_iter().next(),
            None => None,
        };
        match src.as_deref().and_then(|s| ar.find(s)) {
            Some(s) => {
                wk.instances += 1;
                o = s;
            }
            None => {
                wk.unresolved.push(o.path.clone());
                return Ok(());
            }
        }
    }
    let kind = kind_of(o);
    if has_user_props(o) {
        wk.user_props += 1;
    }
    if let Some(v) = o.prop("visible").filter(|p| p.ty == PropType::Scalar && p.num_samples > 0) {
        let mut off = false;
        for i in 0..v.num_samples.min(4096) {
            if ar.sample(v, i)?.i64s()?.first().is_some_and(|&x| x == 0) {
                off = true;
                break;
            }
        }
        if off {
            wk.hidden.push(o.path.clone());
        }
    }
    match kind {
        Kind::Xform | Kind::Group => {
            let xf = if kind == Kind::Xform { read_xform(ar, o, &mut ctx.t)? } else { XformRec::identity() };
            let me = wk.nodes.len();
            wk.nodes.push(NodeRec { name: name.to_string(), parent, xf, mesh_obj: None });
            let geoms: Vec<&Object> = o.children.iter().filter(|c| is_mesh(kind_of(c)) && c.meta.get("isInstance") != "1").collect();
            let collapse = geoms.len() == 1 && geoms[0].children.iter().all(|g| kind_of(g) == Kind::FaceSet);
            for c in &o.children {
                if collapse && std::ptr::eq(c, geoms[0]) {
                    wk.nodes[me].mesh_obj = Some((c, kind_of(c)));
                    if has_user_props(c) {
                        wk.user_props += 1;
                    }
                    continue;
                }
                walk(ctx, wk, ar, c, &c.name, Some(me), depth + 1)?;
            }
        }
        Kind::PolyMesh | Kind::SubD => {
            let me = wk.nodes.len();
            wk.nodes.push(NodeRec { name: name.to_string(), parent, xf: XformRec::identity(), mesh_obj: Some((o, kind)) });
            for c in o.children.iter().filter(|c| kind_of(c) != Kind::FaceSet) {
                walk(ctx, wk, ar, c, &c.name, Some(me), depth + 1)?;
            }
        }
        Kind::FaceSet => wk.dropped.entry("face set outside a mesh").or_default().push(o.path.clone()),
        other => {
            let label = match other {
                Kind::Curves => "curves",
                Kind::Points => "points",
                Kind::Camera => "camera",
                Kind::Light => "light",
                Kind::NuPatch => "NURBS patch",
                Kind::Material => "material",
                _ => "unknown-schema",
            };
            wk.dropped.entry(label).or_default().push(format!("{} ({})", o.path, o.schema()));
            for c in &o.children {
                walk(ctx, wk, ar, c, &c.name, parent, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn drop_code(label: &str) -> &'static str {
    match label {
        "curves" => "ABC_CURVES_DROPPED",
        "points" => "ABC_POINTS_DROPPED",
        "camera" => "ABC_CAMERA_DROPPED",
        "light" => "ABC_LIGHT_DROPPED",
        "NURBS patch" => "ABC_NUPATCH_DROPPED",
        "material" => "ABC_MATERIAL_DROPPED",
        "face set outside a mesh" => "ABC_FACESET_ORPHAN",
        _ => "ABC_SCHEMA_UNKNOWN",
    }
}

/// (target kind, target handle, path, times, values) of one channel.
type Chan = (u32, i32, u32, Vec<f32>, Vec<f32>);

fn rig(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

// ------------------------------------------------------------------ import

fn map_error(w: &mut SceneWriter, e: &OgawaError) -> i32 {
    let (code, rc) = match e {
        OgawaError::Version(_) => ("ABC_VERSION_UNSUPPORTED", RIG_ERR_UNSUPPORTED),
        OgawaError::NotFrozen => ("ABC_NOT_FROZEN", RIG_ERR_FORMAT),
        _ => ("ABC_PARSE_ERROR", RIG_ERR_FORMAT),
    };
    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &e.to_string());
    rc
}

pub fn import(host: Host<'_>, path: &str, options: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    let opt = Options::parse(options);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "reading Alembic")?;
    if crate::ogawa::is_hdf5(&bytes[..bytes.len().min(4096)]) {
        w.report(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "ABC_HDF5_UNSUPPORTED",
            "this is a legacy HDF5-based Alembic archive; Bonewrite reads Ogawa archives only (ADR-0063). Convert it first, e.g. `abcconvert -toOgawa in.abc out.abc`, or re-export from the source application",
        );
        return Err(RIG_ERR_UNSUPPORTED);
    }
    let ar = Archive::open(&bytes).map_err(|e| map_error(&mut w, &e))?;
    host.checkpoint(0.2, "mapping Alembic")?;

    let (c, up) = if opt.z_up { ([1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0], "z") } else { (IDENTITY, "y") };
    w.set_metadata("format", "\"abc\"")?;
    w.set_metadata("source_up_axis", &format!("\"{up}\""))?;
    w.set_metadata("source_unit_scale_meters", "1.0")?;
    w.set_metadata("source_right_handed", "true")?;
    let mut ctx = Ctx { ar: &ar, opt, c, t: Tally { entries: BTreeMap::new() } };
    if opt.z_up {
        ctx.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "ABC_SPACE_CONVERTED", "converted from Z-up (import option up_axis) to Y-up; 1 unit = 1 m assumed");
    } else {
        ctx.t.add(
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "ABC_SPACE_ASSUMED",
            "Alembic stores no up axis or unit; Y-up with 1 unit = 1 m assumed (import option up_axis = \"z\" converts Z-up archives)",
        );
    }
    let app = ar.meta.get("_ai_Application");
    if !app.is_empty() {
        ctx.t.add(RIG_CAT_READ, RIG_SEV_INFO, "ABC_ARCHIVE_INFO", format!("written by {app} ({})", ar.meta.get("_ai_AlembicVersion")));
    }

    let mut wk = Walk { nodes: Vec::new(), dropped: BTreeMap::new(), hidden: Vec::new(), user_props: 0, instances: 0, unresolved: Vec::new() };
    for o in &ar.top.children {
        walk(&mut ctx, &mut wk, &ar, o, &o.name, None, 0).map_err(|e| map_error(&mut w, &e))?;
    }
    if wk.nodes.is_empty() {
        ctx.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "ABC_EMPTY_ARCHIVE", "the archive has no objects that map to the IR");
    }
    host.checkpoint(0.4, "reading meshes")?;

    // Meshes (one per geometry object; shared by instances).
    let mut mesh_handle: Vec<i32> = vec![-1; wk.nodes.len()];
    let mut by_obj: HashMap<*const Object, i32> = HashMap::new();
    let mut materials: BTreeMap<String, i32> = BTreeMap::new();
    let mut morph_chans: Vec<(i32, Vec<f64>, usize, usize)> = Vec::new(); // (mesh, times, base, morph count)
    for (node, slot) in wk.nodes.iter().zip(mesh_handle.iter_mut()) {
        let Some((obj, kind)) = node.mesh_obj else { continue };
        if let Some(&h) = by_obj.get(&(obj as *const Object)) {
            *slot = h;
            continue;
        }
        let out = match ctx.build_mesh(obj, kind) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(e) => {
                ctx.t.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, "ABC_SAMPLE_ERROR", format!("{}: the mesh could not be read ({e}); not imported", obj.path));
                continue;
            }
        };
        let h = w.add_mesh(&out.name, &out.positions, &out.indices)?;
        if let Some(n) = &out.normals {
            w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, n)?;
        }
        for (k, uv) in out.uvs.iter().enumerate() {
            w.set_vertex_attr(h, RIG_ATTR_UV, k as u32, uv)?;
        }
        for (k, col) in out.colors.iter().enumerate() {
            w.set_vertex_attr(h, RIG_ATTR_COLOR, k as u32, col)?;
        }
        for (start, count, set) in &out.submeshes {
            let m = match set {
                Some(name) => match materials.get(name) {
                    Some(&m) => m,
                    None => {
                        let m = w.add_material(name, [0.8, 0.8, 0.8, 1.0], 0.0, 0.5)?;
                        materials.insert(name.clone(), m);
                        m
                    }
                },
                None => -1,
            };
            w.add_submesh(h, *start, *count, m)?;
        }
        for (name, d) in &out.morphs {
            w.add_morph(h, name, d, None, 0.0)?;
        }
        if !out.morphs.is_empty() {
            morph_chans.push((h, out.morph_times.clone(), out.morph_base, out.morphs.len()));
        }
        by_obj.insert(obj as *const Object, h);
        *slot = h;
    }
    host.checkpoint(0.7, "building nodes")?;

    // Nodes (walk order is parent first).
    let world = |wk: &Walk, i: usize, t: Option<f64>| -> Mat4 {
        let mut chain = Vec::new();
        let mut cur = Some(i);
        while let Some(j) = cur {
            chain.push(j);
            cur = wk.nodes[j].parent;
        }
        let mut m = IDENTITY;
        for &j in chain.iter().rev() {
            let (l, inh) = wk.nodes[j].xf.at(t);
            m = if inh { mat4_mul(&m, &l) } else { l };
        }
        m
    };
    let local_at = |wk: &Walk, i: usize, t: Option<f64>| -> Mat4 {
        let (l, inh) = wk.nodes[i].xf.at(t);
        match (inh, wk.nodes[i].parent) {
            (false, Some(p)) => mat4_mul(&mat4_inverse(&world(wk, p, t)).unwrap_or(IDENTITY), &l),
            _ => l,
        }
    };
    let mut node_handle: Vec<i32> = Vec::with_capacity(wk.nodes.len());
    let mut sheared = 0usize;
    let mut no_inherit = 0usize;
    for (i, node) in wk.nodes.iter().enumerate() {
        if node.xf.inherits.iter().any(|x| !x) && node.parent.is_some() {
            no_inherit += 1;
        }
        let local = ctx.conj(&local_at(&wk, i, None));
        let (trs, err) = Trs::from_mat4(&local);
        if err > 1e-6 {
            sheared += 1;
        }
        // Parents come first in walk order.
        let parent = node.parent.map_or(-1, |p| node_handle[p]);
        node_handle.push(w.add_node(&node.name, parent, rig(&trs), mesh_handle[i], -1)?);
    }
    if no_inherit > 0 {
        ctx.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "ABC_XFORM_NO_INHERIT",
            format!("{no_inherit} transform(s) that do not inherit their parent's converted to parent-relative transforms"),
        );
    }

    // Animation: node TRS channels and point-cache morph weights, one clip.
    let mut chans: Vec<Chan> = Vec::new();
    for (i, &handle) in node_handle.iter().enumerate() {
        // Times at which the IR-local transform can change: its own samples,
        // plus every ancestor's when it does not always inherit (its local
        // transform is then relative to the parent's world transform).
        let x = &wk.nodes[i].xf;
        let mut times: Vec<f64> = if x.animated { x.times.clone() } else { Vec::new() };
        if x.inherits.iter().any(|v| !v) {
            let mut cur = wk.nodes[i].parent;
            while let Some(j) = cur {
                if wk.nodes[j].xf.animated {
                    times = union(&times, &wk.nodes[j].xf.times);
                }
                cur = wk.nodes[j].parent;
            }
        }
        if times.len() < 2 {
            continue;
        }
        let (mut tv, mut rv, mut sv) = (Vec::new(), Vec::new(), Vec::new());
        let mut prev: Option<[f64; 4]> = None;
        for &t in &times {
            let (trs, err) = Trs::from_mat4(&ctx.conj(&local_at(&wk, i, Some(t))));
            if err > 1e-6 {
                sheared += 1;
            }
            let mut q = trs.r;
            if prev.is_some_and(|p| p[0] * q[0] + p[1] * q[1] + p[2] * q[2] + p[3] * q[3] < 0.0) {
                q = q.map(|x| -x);
            }
            prev = Some(q);
            tv.extend(trs.t.map(|x| x as f32));
            rv.extend(q.map(|x| x as f32));
            sv.extend(trs.s.map(|x| x as f32));
        }
        let tt: Vec<f32> = times.iter().map(|x| *x as f32).collect();
        for (path, values) in [(RIG_ANIM_PATH_TRANSLATION, tv), (RIG_ANIM_PATH_ROTATION, rv), (RIG_ANIM_PATH_SCALE, sv)] {
            chans.push((RIG_ANIM_TARGET_NODE, handle, path, tt.clone(), values));
        }
    }
    if sheared > 0 {
        ctx.t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "ABC_XFORM_SHEAR",
            format!("{sheared} transform sample(s) with shear approximated by translation, rotation and scale"),
        );
    }
    for (h, times, base, n) in &morph_chans {
        let mut values = Vec::with_capacity(times.len() * n);
        for s in 0..times.len() {
            for m in 0..*n {
                let sample_of_morph = if m < *base { m } else { m + 1 };
                values.push(if s == sample_of_morph { 1.0f32 } else { 0.0 });
            }
        }
        chans.push((RIG_ANIM_TARGET_MORPH, *h, RIG_ANIM_PATH_WEIGHTS, times.iter().map(|x| *x as f32).collect(), values));
    }
    if !chans.is_empty() {
        let stem = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
        let clip = w.add_animation(if stem.is_empty() { "Alembic" } else { stem })?;
        for (kind, target, p, times, values) in &chans {
            w.add_anim_channel(
                clip,
                &ChannelInfo { target_kind: *kind, target: *target, bone: -1, path: *p, interpolation: RIG_INTERP_LINEAR, times, values },
            )?;
        }
    }

    // What has no IR home.
    for (label, names) in &wk.dropped {
        ctx.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            drop_code(label),
            format!("{} {label} object(s) not imported (no IR equivalent): {}", names.len(), listed(names)),
        );
    }
    if !wk.hidden.is_empty() {
        ctx.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "ABC_VISIBILITY_IGNORED",
            format!(
                "{} object(s) are hidden in at least one sample; the IR has no visibility, so they are imported visible: {}",
                wk.hidden.len(),
                listed(&wk.hidden)
            ),
        );
    }
    if wk.user_props > 0 {
        ctx.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "ABC_USER_PROPERTIES_DROPPED", format!("user properties of {} object(s) are not imported", wk.user_props));
    }
    if wk.instances > 0 {
        ctx.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "ABC_INSTANCES_EXPANDED",
            format!("{} instance(s) expanded into nodes sharing the source meshes", wk.instances),
        );
    }
    if !wk.unresolved.is_empty() {
        ctx.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "ABC_INSTANCE_UNRESOLVED",
            format!("{} instance(s) whose source object does not exist were dropped: {}", wk.unresolved.len(), listed(&wk.unresolved)),
        );
    }
    if !by_obj.is_empty() {
        ctx.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "ABC_WINDING_REVERSED", "Alembic faces are clockwise; corner order reversed to counter-clockwise");
    }
    ctx.t.flush(&mut w);
    host.progress(1.0, "Alembic imported");
    Ok(())
}
