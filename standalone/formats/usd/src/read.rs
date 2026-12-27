//! USD stage → IR (ADR-0058).
//!
//! The root layer (a `.usda` file, or the first entry of a `.usdz`) is
//! parsed and composed ([`crate::compose`]); then one walk over the defined,
//! active prims maps Xformable prims to nodes, `Mesh` to meshes (n-gons ear
//! clipped by `fmt_obj::tri`, face-varying primvars split into vertices),
//! `Skeleton` to skeletons, `SkelBindingAPI` primvars to skin weights,
//! `BlendShape` to morph targets, `SkelAnimation` and animated xformOps to
//! clips and `UsdPreviewSurface` networks to materials and textures. Stage
//! `upAxis` / `metersPerUnit` are converted to Y-up metres with one basis
//! change `C` (`C·M·C⁻¹` for every transform). Data written by the
//! Bonewrite exporter under `customData` / `customLayerData` key
//! `bonewrite` restores what USD has no field for (handle order, bone ids
//! and lengths, rig data, extension bag, exact clip channel layout).

use crate::compose::{Composer, Loc};
use crate::usda::{self, Layer, Prim, Prop, Spec, Value};
use crate::usdz::{self, Package};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul, quat_from_axis_angle, quat_mul, quat_normalize};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value as J;
use std::collections::{BTreeMap, HashMap};

// ------------------------------------------------------------------ helpers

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

/// `customData` → `bonewrite` dictionary of a prim, if any.
fn bw(p: &Prim) -> Option<&Value> {
    p.meta("customData").and_then(|c| c.dict_get("bonewrite"))
}
fn bw_get<'a>(p: &'a Prim, key: &str) -> Option<&'a Value> {
    bw(p).and_then(|d| d.dict_get(key))
}
fn bw_flag(p: &Prim, key: &str) -> bool {
    bw_get(p, key).and_then(Value::as_bool).unwrap_or(false)
}
fn bw_index(p: &Prim, key: &str) -> Option<usize> {
    bw_get(p, key).and_then(Value::as_f64).filter(|v| *v >= 0.0 && v.fract() == 0.0).map(|v| v as usize)
}

fn value_of(p: &Prop) -> Option<&Value> {
    p.default.as_ref().filter(|v| **v != Value::None).or_else(|| p.samples.as_ref().and_then(|s| s.first()).map(|(_, v)| v))
}
fn attr<'a>(p: &'a Prim, name: &str) -> Option<&'a Value> {
    p.prop(name).and_then(value_of)
}
fn floats(p: &Prim, name: &str) -> Option<Vec<f64>> {
    attr(p, name).and_then(Value::floats)
}
fn ints(p: &Prim, name: &str) -> Option<Vec<i64>> {
    floats(p, name).map(|v| v.into_iter().map(|x| x as i64).collect())
}
fn token(p: &Prim, name: &str) -> Option<String> {
    attr(p, name).and_then(Value::as_str).map(str::to_string)
}
fn rel_targets(p: &Prim, name: &str) -> Vec<String> {
    p.prop(name).and_then(|r| r.targets.as_ref()).map(Value::paths).unwrap_or_default()
}

fn find<'a>(layer: &'a Layer, path: &str) -> Option<&'a Prim> {
    let mut parts = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty());
    let mut cur = layer.prims.iter().find(|p| Some(p.name.as_str()) == parts.clone().next())?;
    parts.next();
    for n in parts {
        cur = cur.child(n)?;
    }
    Some(cur)
}

/// Join `asset` to the directory of the file `base`.
fn join_fs(base: &str, asset: &str) -> String {
    let a = asset.replace('\\', "/");
    let absolute = a.starts_with('/') || (a.len() > 2 && a.as_bytes()[1] == b':');
    if absolute {
        return asset.to_string();
    }
    let dir = base.rfind(['/', '\\']).map_or("", |i| &base[..=i]);
    let rel = a.strip_prefix("./").unwrap_or(&a);
    format!("{dir}{rel}")
}

fn mime_of(name: &str, data: &[u8]) -> String {
    if data.starts_with(b"\x89PNG") {
        return "image/png".into();
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "exr" => "image/x-exr",
        "avif" => "image/avif",
        "tga" => "image/x-tga",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "ktx2" => "image/ktx2",
        _ => "",
    }
    .into()
}

fn rig(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

fn f32x(v: &[f64]) -> Vec<f32> {
    v.iter().map(|x| *x as f32).collect()
}

/// Rotation matrix (column-major) of an XYZ-ordered axis rotation in degrees.
fn axis_rot(axis: usize, deg: f64) -> Mat4 {
    let mut a = [0.0; 3];
    a[axis] = 1.0;
    Trs { t: [0.0; 3], r: quat_from_axis_angle(a, deg.to_radians()), s: [1.0; 3] }.to_mat4()
}

fn translate(t: [f64; 3]) -> Mat4 {
    Trs { t, ..Trs::IDENTITY }.to_mat4()
}
fn scale_m(s: [f64; 3]) -> Mat4 {
    Trs { s, ..Trs::IDENTITY }.to_mat4()
}

fn mat_of(v: &[f64]) -> Option<Mat4> {
    (v.len() == 16).then(|| {
        let mut m = [0.0; 16];
        m.copy_from_slice(v);
        m
    })
}

/// One xformOp's matrix from its (flattened) value.
fn op_matrix(op: &str, v: &[f64]) -> Option<Mat4> {
    let kind = op.strip_prefix("xformOp:")?.split(':').next()?;
    let v3 = |d: f64| -> [f64; 3] { [v.first().copied().unwrap_or(d), v.get(1).copied().unwrap_or(d), v.get(2).copied().unwrap_or(d)] };
    Some(match kind {
        "translate" => translate(v3(0.0)),
        "scale" => scale_m(if v.len() == 1 { [v[0]; 3] } else { v3(1.0) }),
        "rotateX" => axis_rot(0, *v.first()?),
        "rotateY" => axis_rot(1, *v.first()?),
        "rotateZ" => axis_rot(2, *v.first()?),
        "orient" => {
            // quat text is (real, i, j, k)
            let q = [*v.get(1)?, *v.get(2)?, *v.get(3)?, *v.first()?];
            Trs { r: quat_normalize(q).unwrap_or([0.0, 0.0, 0.0, 1.0]), ..Trs::IDENTITY }.to_mat4()
        }
        "transform" => mat_of(v)?,
        k if k.starts_with("rotate") && k.len() == 9 => {
            // rotateXYZ: X first, then Y, then Z → Rz·Ry·Rx (column vectors).
            let e = v3(0.0);
            let mut m = IDENTITY;
            for ch in k[6..].chars() {
                let axis = match ch {
                    'X' => 0,
                    'Y' => 1,
                    'Z' => 2,
                    _ => return None,
                };
                m = mat4_mul(&axis_rot(axis, e[axis]), &m);
            }
            m
        }
        _ => return None,
    })
}

/// Linear (or held) interpolation of flattened sample values at `t`.
fn sample_at(samples: &[(f64, Value)], t: f64, held: bool) -> Option<Vec<f64>> {
    let i = samples.iter().position(|(st, _)| *st >= t);
    match i {
        Some(0) => samples[0].1.floats(),
        None => samples.last()?.1.floats(),
        Some(i) if (samples[i].0 - t).abs() < 1e-12 => samples[i].1.floats(),
        Some(i) => {
            let (t0, a) = (&samples[i - 1].0, samples[i - 1].1.floats()?);
            if held {
                return Some(a);
            }
            let (t1, b) = (&samples[i].0, samples[i].1.floats()?);
            if a.len() != b.len() {
                return Some(a);
            }
            let f = (t - t0) / (t1 - t0);
            Some(a.iter().zip(&b).map(|(x, y)| x + (y - x) * f).collect())
        }
    }
}

const UNSUPPORTED_GPRIMS: [&str; 22] = [
    "Cube",
    "Sphere",
    "Cylinder",
    "Cylinder_1",
    "Cone",
    "Capsule",
    "Capsule_1",
    "Plane",
    "Points",
    "BasisCurves",
    "NurbsCurves",
    "NurbsPatch",
    "HermiteCurves",
    "TetMesh",
    "PointInstancer",
    "Camera",
    "Volume",
    "DistantLight",
    "DomeLight",
    "RectLight",
    "SphereLight",
    "DiskLight",
];

// ------------------------------------------------------------------ records

struct NodeRec {
    name: String,
    parent: Option<usize>,
    local: Mat4,
    mesh: Option<usize>,
    skel: Option<usize>,
    key: Option<usize>,
    /// Animated xformOps: (sample times, local matrix per time).
    anim: Option<(Vec<f64>, Vec<Mat4>)>,
}

struct MeshRec<'l> {
    prim: &'l Prim,
    path: String,
    material: Option<String>,
    skeleton: Option<String>,
    key: Option<usize>,
}

struct SkelRec<'l> {
    prim: &'l Prim,
    path: String,
    anim_source: Option<String>,
    synthetic: bool,
    key: Option<usize>,
}

#[derive(Clone, Default)]
struct Inherited {
    material: Option<String>,
    skeleton: Option<String>,
    anim: Option<String>,
}

struct Walk<'l> {
    layer: &'l Layer,
    nodes: Vec<NodeRec>,
    meshes: Vec<MeshRec<'l>>,
    skels: Vec<SkelRec<'l>>,
    anims: Vec<(&'l Prim, String)>,
    materials: Vec<(&'l Prim, String)>,
    t: Tally,
    c: Mat4,
    ci: Mat4,
    held: bool,
}

impl<'l> Walk<'l> {
    fn conj(&self, m: &Mat4) -> Mat4 {
        mat4_mul(&mat4_mul(&self.c, m), &self.ci)
    }

    /// Local matrix (file space) of a prim's xformOps at `t` (None: default).
    fn xform_at(&mut self, p: &Prim, t: Option<f64>) -> (Mat4, bool) {
        let order = p.prop("xformOpOrder").and_then(value_of).map(Value::strings).unwrap_or_default();
        let mut m = IDENTITY;
        let mut reset = false;
        for op in &order {
            if op == "!resetXformStack!" {
                reset = true;
                m = IDENTITY;
                continue;
            }
            let (inv, name) = match op.strip_prefix("!invert!") {
                Some(n) => (true, n),
                None => (false, op.as_str()),
            };
            let Some(prop) = p.prop(name) else { continue };
            let vals = match (t, &prop.samples) {
                (Some(t), Some(s)) if !s.is_empty() => sample_at(s, t, self.held),
                _ => value_of(prop).and_then(Value::floats),
            };
            let Some(v) = vals else { continue };
            let Some(mut om) = op_matrix(name, &v) else {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_XFORM_OP_UNSUPPORTED", format!("xformOp '{name}' is not understood; ignored"));
                continue;
            };
            if inv {
                om = mat4_inverse(&om).unwrap_or(IDENTITY);
            }
            m = mat4_mul(&m, &om);
        }
        (m, reset)
    }

    fn op_times(p: &Prim) -> Vec<f64> {
        let order = p.prop("xformOpOrder").and_then(value_of).map(Value::strings).unwrap_or_default();
        let mut ts: Vec<f64> = Vec::new();
        for op in &order {
            let name = op.strip_prefix("!invert!").unwrap_or(op);
            if let Some(s) = p.prop(name).and_then(|x| x.samples.as_ref()) {
                ts.extend(s.iter().map(|(t, _)| *t));
            }
        }
        ts.sort_by(f64::total_cmp);
        ts.dedup();
        ts
    }

    fn add_node(&mut self, p: &'l Prim, parent: Option<usize>) -> usize {
        let (m, reset) = self.xform_at(p, None);
        if reset {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "USD_XFORM_RESET",
                "!resetXformStack! (ignore the parent transform) is not representable; the prim keeps its parent",
            );
        }
        let times = Self::op_times(p);
        let anim = (times.len() > 1).then(|| {
            let ms: Vec<Mat4> = times.iter().map(|&t| self.xform_at(p, Some(t)).0).collect();
            (times.clone(), ms)
        });
        let name = bw_get(p, "name").and_then(Value::as_str).map_or_else(|| p.name.clone(), str::to_string);
        self.nodes.push(NodeRec { name, parent, local: m, mesh: None, skel: None, key: bw_index(p, "node"), anim });
        self.nodes.len() - 1
    }

    fn walk(&mut self, p: &'l Prim, path: String, parent: Option<usize>, inh: Inherited, parent_is_skelroot: bool) {
        if p.spec != Spec::Def || p.meta("active").and_then(Value::as_bool) == Some(false) {
            return;
        }
        let mut inh = inh;
        if let Some(m) = rel_targets(p, "material:binding").first() {
            inh.material = Some(m.clone());
        }
        if let Some(s) = rel_targets(p, "skel:skeleton").first() {
            inh.skeleton = Some(s.clone());
        }
        if let Some(a) = rel_targets(p, "skel:animationSource").first() {
            inh.anim = Some(a.clone());
        }
        let ty = p.ty.as_str();
        let mut here = parent;
        match ty {
            "Material" => {
                self.materials.push((p, path));
                return;
            }
            "Shader" | "NodeGraph" | "GeomSubset" | "BlendShape" => return,
            "SkelAnimation" => {
                self.anims.push((p, path));
                return;
            }
            "Skeleton" => {
                let synthetic = bw_flag(p, "synthetic");
                let key = bw_index(p, "skeleton");
                let s = self.skels.len();
                self.skels.push(SkelRec { prim: p, path: path.clone(), anim_source: inh.anim.clone(), synthetic, key });
                if !synthetic && !bw_flag(p, "unowned") {
                    let identity = mat4_max_abs(&self.xform_at(p, None).0) < 1e-12 && Self::op_times(p).len() <= 1;
                    let fold = bw_flag(p, "fold")
                        || (parent_is_skelroot && identity && p.children.is_empty() && parent.is_some_and(|n| self.nodes[n].skel.is_none()) && bw(p).is_none());
                    match parent.filter(|&n| fold && self.nodes[n].skel.is_none()) {
                        Some(n) => self.nodes[n].skel = Some(s),
                        None => {
                            let n = self.add_node(p, parent);
                            self.nodes[n].skel = Some(s);
                            here = Some(n);
                        }
                    }
                }
            }
            "Mesh" => {
                let m = self.meshes.len();
                self.meshes.push(MeshRec {
                    prim: p,
                    path: path.clone(),
                    material: inh.material.clone(),
                    skeleton: inh.skeleton.clone(),
                    key: bw_index(p, "mesh"),
                });
                if bw_flag(p, "unplaced") {
                    // A mesh no IR node placed.
                } else if bw_flag(p, "fold") && parent.is_some_and(|n| self.nodes[n].mesh.is_none()) {
                    if let Some(n) = parent {
                        self.nodes[n].mesh = Some(m);
                    }
                } else {
                    let n = self.add_node(p, parent);
                    self.nodes[n].mesh = Some(m);
                    here = Some(n);
                }
            }
            _ => {
                if UNSUPPORTED_GPRIMS.contains(&ty) {
                    self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "USD_PRIM_UNSUPPORTED",
                        format!("'{ty}' prims are imported as plain nodes (their own data is not read)"),
                    );
                }
                if !bw_flag(p, "synthetic") {
                    here = Some(self.add_node(p, parent));
                }
            }
        }
        let is_skelroot = ty == "SkelRoot" && here != parent;
        for c in &p.children {
            self.walk(c, format!("{path}/{}", c.name), here, inh.clone(), is_skelroot);
        }
    }
}

fn mat4_max_abs(m: &Mat4) -> f64 {
    bw_math::mat4_max_abs_diff(m, &IDENTITY)
}

// ------------------------------------------------------------------ meshes

/// Components per element of a USD value type (`texCoord2f[]` → 2,
/// `color3f` → 3, `quatf` → 4, `matrix4d` → 16, scalars → 1).
fn type_comps(ty: &str) -> usize {
    let base = ty.trim_end_matches("[]");
    if base.starts_with("quat") {
        return 4;
    }
    match base.chars().find(char::is_ascii_digit).and_then(|c| c.to_digit(10)) {
        Some(4) if base.starts_with("matrix") => 16,
        Some(3) if base.starts_with("matrix") => 9,
        Some(2) if base.starts_with("matrix") => 4,
        Some(d) => d as usize,
        None => 1,
    }
}

struct Primvar {
    vals: Vec<f64>,
    comps: usize,
    interp: String,
    indices: Option<Vec<i64>>,
}

impl Primvar {
    fn read(p: &Prim, name: &str, default_interp: &str) -> Option<Primvar> {
        let prop = p.prop(name)?;
        let vals = value_of(prop)?.floats()?;
        let comps = type_comps(&prop.ty);
        let interp = usda::meta_get(&prop.meta, "interpolation").and_then(Value::as_str).unwrap_or(default_interp).to_string();
        let indices = ints(p, &format!("{name}:indices"));
        Some(Primvar { vals, comps, interp, indices })
    }
    fn corner_varying(&self) -> bool {
        matches!(self.interp.as_str(), "faceVarying" | "uniform")
    }
    /// Element index for (face, corner, point), after `:indices`.
    fn element(&self, face: usize, corner: usize, point: usize) -> usize {
        let i = match self.interp.as_str() {
            "constant" => 0,
            "uniform" => face,
            "faceVarying" => corner,
            _ => point,
        };
        match &self.indices {
            Some(ix) => ix.get(i).map_or(usize::MAX, |&v| v.max(0) as usize),
            None => i,
        }
    }
    fn get(&self, e: usize) -> Option<&[f64]> {
        self.vals.get(e * self.comps..(e + 1) * self.comps)
    }
}

struct MeshOut {
    name: String,
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    normals: Option<Vec<f32>>,
    uvs: Vec<Vec<f32>>,
    colors: Vec<Vec<f32>>,
    tangents: Option<Vec<f32>>,
    /// (index start, count, material prim path)
    submeshes: Vec<(u32, u32, Option<String>)>,
    /// Vertex → source point.
    point_of: Vec<usize>,
}

// ------------------------------------------------------------------ import

pub fn import(host: Host<'_>, path: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "reading USD")?;
    let fail = |w: &mut SceneWriter, code: &str, msg: &str| {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, msg);
        RIG_ERR_FORMAT
    };
    let mut pkg: Option<Package> = None;
    let mut early = Tally { entries: BTreeMap::new() };
    let (root_loc, root) = if bytes.starts_with(usdz::ZIP_MAGIC) {
        let p = usdz::read(&bytes).map_err(|e| fail(&mut w, "USD_USDZ_INVALID", &format!("not a readable USDZ package: {e}")))?;
        if !p.compressed.is_empty() {
            early.add(
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "USD_USDZ_COMPRESSED",
                format!("{} package entr(ies) are compressed (the USDZ spec requires stored entries); read anyway", p.compressed.len()),
            );
        }
        let (first, data) = p.entries[0].clone();
        let lower = first.to_ascii_lowercase();
        if !(lower.ends_with(".usda") || lower.ends_with(".usdc") || lower.ends_with(".usd")) {
            return Err(fail(&mut w, "USD_USDZ_INVALID", &format!("the first package entry '{first}' is not a USD layer")));
        }
        pkg = Some(p);
        (Loc::Package(first), data)
    } else {
        (Loc::File(path.to_string()), bytes)
    };
    let read = match crate::parse_layer(&root) {
        Ok(r) => r,
        Err(e) if e.unsupported => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "USD_USDC_VERSION_UNSUPPORTED", &format!("{}: {}", root_loc.label(), e.message));
            return Err(RIG_ERR_UNSUPPORTED);
        }
        Err(e) => return Err(fail(&mut w, "USD_PARSE_ERROR", &format!("{}: {}", root_loc.label(), e.message))),
    };
    if let Some((a, b, c)) = read.crate_version {
        early.add(RIG_CAT_READ, RIG_SEV_INFO, "USD_USDC_LAYER", format!("{} is a binary USDC layer (Crate {a}.{b}.{c})", root_loc.label()));
    }
    for n in &read.notes {
        early.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_USDC_UNREAD", format!("{}: {n}", root_loc.label()));
    }
    let layer = read.layer;

    let pkg_ref = pkg.as_ref();
    let mut fetch = |from: &Loc, asset: &str| -> Result<(Loc, Vec<u8>), String> { fetch_asset(host, pkg_ref, from, asset) };
    let mut comp = Composer::new(&mut fetch);
    let layer = comp.compose(&root_loc, layer);
    let notes = std::mem::take(&mut comp.notes);
    let applied = std::mem::take(&mut comp.applied);
    drop(comp);
    for n in notes {
        early.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, n.code, n.msg);
    }
    if !applied.is_empty() {
        let list: Vec<String> = applied.iter().map(|(k, n)| format!("{k} x{n}")).collect();
        early.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_COMPOSITION_FLATTENED", format!("composition arcs flattened into one scene: {}", list.join(", ")));
    }
    host.checkpoint(0.2, "mapping USD")?;

    // Stage metadata.
    let up = layer.meta("upAxis").and_then(Value::as_str).unwrap_or("Y").to_string();
    let mpu = match layer.meta("metersPerUnit").and_then(Value::as_f64) {
        Some(v) if v.is_finite() && v > 0.0 => v,
        Some(_) => {
            early.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "USD_UNITS_INVALID", "metersPerUnit is not a positive number; 1 m assumed");
            1.0
        }
        None => {
            early.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "USD_UNITS_FALLBACK",
                "metersPerUnit is not authored; the UsdGeom fallback of 0.01 (centimetres) is applied",
            );
            0.01
        }
    };
    if up != "Y" && up != "Z" {
        early.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "USD_UP_AXIS_INVALID", format!("upAxis '{up}' is not Y or Z; Y assumed"));
    }
    let up = if up == "Z" { "Z" } else { "Y" };
    // Basis change C (file -> IR) and its inverse, written out exactly: Z-up
    // is a -90 degree turn about X, (x, y, z) -> (x, z, -y), a signed
    // permutation, so no cos/sin rounding noise enters the scene.
    let (s, si) = (mpu, 1.0 / mpu);
    let (c, ci): (Mat4, Mat4) = if up == "Z" {
        (
            [s, 0.0, 0.0, 0.0, 0.0, 0.0, -s, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            [si, 0.0, 0.0, 0.0, 0.0, 0.0, si, 0.0, 0.0, -si, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        )
    } else {
        (
            [s, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, 1.0],
            [si, 0.0, 0.0, 0.0, 0.0, si, 0.0, 0.0, 0.0, 0.0, si, 0.0, 0.0, 0.0, 0.0, 1.0],
        )
    };
    let tcps = layer
        .meta("timeCodesPerSecond")
        .or_else(|| layer.meta("framesPerSecond"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(24.0);
    let held = layer.meta("interpolationType").and_then(Value::as_str) == Some("held");

    w.set_metadata("format", "\"usd\"")?;
    w.set_metadata("source_up_axis", if up == "Z" { "\"z\"" } else { "\"y\"" })?;
    w.set_metadata("source_unit_scale_meters", &J::from(mpu).to_string())?;
    w.set_metadata("source_right_handed", "true")?;
    if up != "Y" || (mpu - 1.0).abs() > 1e-12 {
        early.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_SPACE_CONVERTED", format!("converted from {up}-up, {mpu} m per unit to Y-up metres"));
    }

    let layer_bw = layer.meta("customLayerData").and_then(|d| d.dict_get("bonewrite"));
    let layer_json = |k: &str| -> Option<J> { layer_bw.and_then(|d| d.dict_get(k)).and_then(Value::as_str).and_then(|s| serde_json::from_str(s).ok()) };

    let mut wk = Walk { layer: &layer, nodes: vec![], meshes: vec![], skels: vec![], anims: vec![], materials: vec![], t: early, c, ci, held };
    for p in &layer.prims {
        wk.walk(p, format!("/{}", p.name), None, Inherited::default(), false);
    }

    let mut im = Imp { host, layer: &layer, pkg: pkg_ref, root_loc: root_loc.clone(), images: HashMap::new(), image_count: 0 };

    // Images listed by the exporter, in their original order.
    if let Some(J::Array(list)) = layer_json("images") {
        for e in list {
            let file = e.get("file").and_then(J::as_str).unwrap_or_default().to_string();
            let name = e.get("name").and_then(J::as_str).unwrap_or_default().to_string();
            let mime = e.get("mime").and_then(J::as_str).unwrap_or_default().to_string();
            let uri = e.get("uri").and_then(J::as_str).map(str::to_string);
            let data = if file.is_empty() { Vec::new() } else { fetch_asset(host, pkg_ref, &root_loc, &file).map(|x| x.1).unwrap_or_default() };
            if !file.is_empty() && data.is_empty() {
                wk.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_TEXTURE_MISSING", format!("image file '{file}' could not be read; the image has no pixels"));
            }
            let h = w.add_image(&ImageInfo { name, mime_type: mime, data: &data, uri })?;
            if !file.is_empty() {
                im.images.insert(file, h);
            }
            im.image_count += 1;
        }
    }

    // Materials.
    let mut mat_order: Vec<usize> = (0..wk.materials.len()).collect();
    sort_by_key(&mut mat_order, |i| bw_index(wk.materials[i].0, "index"));
    let mut mat_handle: HashMap<String, i32> = HashMap::new();
    for &i in &mat_order {
        let (p, mpath) = (wk.materials[i].0, wk.materials[i].1.clone());
        let h = im.material(&mut w, &mut wk.t, p, &mpath)?;
        mat_handle.insert(mpath, h);
    }

    // Skeletons.
    let mut skel_order: Vec<usize> = (0..wk.skels.len()).filter(|&i| !wk.skels[i].synthetic).collect();
    sort_by_key(&mut skel_order, |i| wk.skels[i].key);
    let mut skel_handle: Vec<i32> = vec![-1; wk.skels.len()];
    let mut skel_data: Vec<Option<SkelData>> = (0..wk.skels.len()).map(|_| None).collect();
    for &i in &skel_order {
        let sd = skeleton(&mut wk, i);
        let h = w.add_skeleton(&sd.name)?;
        for (b, bone) in sd.bones.iter().enumerate() {
            let parent = sd.parents[b];
            w.add_bone(
                h,
                &BoneArgs {
                    id: bone.0,
                    parent_index: parent,
                    name: &sd.names[b],
                    rest_local: rig(&bone.1),
                    bind_local: rig(&bone.2),
                    length: bone.3,
                    roll: bone.4,
                    deform: bone.5,
                    role: bone.6,
                },
            )?;
        }
        skel_handle[i] = h;
        skel_data[i] = Some(sd);
    }
    for (i, slot) in skel_data.iter_mut().enumerate() {
        if wk.skels[i].synthetic {
            *slot = Some(skeleton(&mut wk, i));
        }
    }
    host.checkpoint(0.4, "reading meshes")?;

    // Meshes (one handle per exporter mesh index: instanced copies share it).
    let mut mesh_order: Vec<usize> = (0..wk.meshes.len()).collect();
    sort_by_key(&mut mesh_order, |i| wk.meshes[i].key);
    let mut mesh_handle: Vec<i32> = vec![-1; wk.meshes.len()];
    let mut by_key: HashMap<usize, i32> = HashMap::new();
    let mut morph_tokens: Vec<Vec<String>> = vec![Vec::new(); wk.meshes.len()];
    for &mi in &mesh_order {
        if let Some(k) = wk.meshes[mi].key
            && let Some(&h) = by_key.get(&k)
        {
            mesh_handle[mi] = h;
            continue;
        }
        let rec = &wk.meshes[mi];
        let (prim, mpath) = (rec.prim, rec.path.clone());
        let Some(out) = build_mesh(&mut wk, mi) else { continue };
        let h = w.add_mesh(&out.name, &out.positions, &out.indices)?;
        if let Some(n) = &out.normals {
            w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, n)?;
        }
        if let Some(t) = &out.tangents {
            w.set_vertex_attr(h, RIG_ATTR_TANGENT, 0, t)?;
        }
        for (k, uv) in out.uvs.iter().enumerate() {
            w.set_vertex_attr(h, RIG_ATTR_UV, k as u32, uv)?;
        }
        for (k, col) in out.colors.iter().enumerate() {
            w.set_vertex_attr(h, RIG_ATTR_COLOR, k as u32, col)?;
        }
        for (start, count, mat) in &out.submeshes {
            let m = match mat {
                Some(p) => match mat_handle.get(p) {
                    Some(&m) => m,
                    None => {
                        wk.t.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_LOW,
                            "USD_MATERIAL_MISSING",
                            format!("material binding <{p}> does not name a Material prim; the faces have no material"),
                        );
                        -1
                    }
                },
                None => -1,
            };
            w.add_submesh(h, *start, *count, m)?;
        }
        // Skin.
        let skel_path = wk.meshes[mi].skeleton.clone();
        let si = skel_path.as_ref().and_then(|sp| wk.skels.iter().position(|s| &s.path == sp));
        if prim.prop("primvars:skel:jointIndices").is_some() {
            match si.filter(|&s| skel_handle[s] >= 0) {
                Some(s) => {
                    if let Some(sd) = &skel_data[s] {
                        skin(&mut w, &mut wk, h, prim, &out, sd, skel_handle[s])?;
                    }
                }
                None => wk.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "USD_SKIN_UNBOUND",
                    format!("{mpath} has joint weights but no skel:skeleton binding to a Skeleton; the weights are dropped"),
                ),
            }
        }
        morph_tokens[mi] = blend_shapes(&mut w, &mut wk, h, prim, &mpath, &out)?;
        mesh_handle[mi] = h;
        if let Some(k) = wk.meshes[mi].key {
            by_key.insert(k, h);
        }
    }
    for &mi in &mesh_order {
        if mesh_handle[mi] < 0
            && let Some(k) = wk.meshes[mi].key
            && let Some(&h) = by_key.get(&k)
        {
            mesh_handle[mi] = h;
        }
    }
    host.checkpoint(0.7, "building nodes")?;

    // Nodes: exporter order when it is a valid parent-first order.
    let n = wk.nodes.len();
    let mut order: Vec<usize> = (0..n).collect();
    let keyed = wk.nodes.iter().all(|x| x.key.is_some());
    if keyed {
        let mut o = order.clone();
        o.sort_by_key(|&i| wk.nodes[i].key);
        let mut pos = vec![0usize; n];
        for (k, &i) in o.iter().enumerate() {
            pos[i] = k;
        }
        if wk.nodes.iter().enumerate().all(|(i, x)| x.parent.is_none_or(|p| pos[p] < pos[i])) {
            order = o;
        }
    }
    let mut node_handle = vec![-1i32; n];
    let mut sheared = 0usize;
    for &i in &order {
        let rec = &wk.nodes[i];
        let local = wk.conj(&rec.local);
        let (trs, err) = Trs::from_mat4(&local);
        if err > 1e-6 {
            sheared += 1;
        }
        let parent = rec.parent.map_or(-1, |p| node_handle[p]);
        let mesh = rec.mesh.map_or(-1, |m| mesh_handle[m]);
        let skel = rec.skel.map_or(-1, |s| skel_handle[s]);
        node_handle[i] = w.add_node(&rec.name, parent, rig(&trs), mesh, skel)?;
    }
    if sheared > 0 {
        wk.t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "USD_XFORM_SHEAR",
            format!("{sheared} prim transform(s) with shear approximated by translation, rotation and scale"),
        );
    }

    // Animation.
    animations(&mut w, &mut wk, &layer_json("clips"), tcps, &node_handle, &mesh_handle, &skel_handle, &skel_data, &morph_tokens)?;

    // Rig data and extension bag written by the Bonewrite exporter.
    if let Some(bag) = layer_json("extensions").and_then(|v| v.as_object().cloned()) {
        for (k, v) in bag {
            if w.set_extension(&k, &v.to_string()).is_err() {
                wk.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "USD_EXTENSION_REJECTED", format!("extension-bag key '{k}' was rejected by the host"));
            }
        }
    }
    if let Some(rig) = layer_json("rig") {
        match w.set_rig_json(&rig.to_string()) {
            Ok(()) | Err(RIG_ERR_INVALID) => {
                wk.t.add(RIG_CAT_READ, RIG_SEV_INFO, "USD_RIG_DATA_RESTORED", "rig data restored from customLayerData 'bonewrite'")
            }
            Err(RIG_ERR_UNSUPPORTED) => wk.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "USD_RIG_DATA_DROPPED",
                "the file carries Bonewrite rig data but the host has no rig-data API (v1/v2); dropped",
            ),
            Err(e) => return Err(e),
        }
    }
    wk.t.flush(&mut w);
    host.progress(1.0, "USD imported");
    Ok(())
}

fn sort_by_key(v: &mut [usize], key: impl Fn(usize) -> Option<usize>) {
    // Keyed entries in key order first, then the rest in walk order.
    v.sort_by_key(|&i| (key(i).is_none(), key(i).unwrap_or(0), i));
}

fn fetch_asset(host: Host<'_>, pkg: Option<&Package>, from: &Loc, asset: &str) -> Result<(Loc, Vec<u8>), String> {
    match from {
        Loc::Package(entry) => {
            let pkg = pkg.ok_or("no package")?;
            let name = usdz::join(entry, asset).ok_or_else(|| format!("'{asset}' points outside the package"))?;
            pkg.get(&name).map(|d| (Loc::Package(name.clone()), d.to_vec())).ok_or_else(|| format!("'{name}' is not in the package"))
        }
        Loc::File(f) => {
            let p = join_fs(f, asset);
            host.read_file(&p).map(|d| (Loc::File(p.clone()), d)).map_err(|e| format!("host read_file error {e}"))
        }
    }
}

// ------------------------------------------------------------------ skeletons

struct SkelData {
    name: String,
    joints: Vec<String>,
    names: Vec<String>,
    parents: Vec<i32>,
    /// (id, rest_local, bind_local, length, roll, deform, role)
    bones: Vec<(u32, Trs, Trs, f64, f64, bool, u32)>,
    /// Bind matrices (file space), for the skin's inverse binds.
    bind_file: Vec<Mat4>,
}

fn skeleton(wk: &mut Walk, i: usize) -> SkelData {
    let p = wk.skels[i].prim;
    let path = wk.skels[i].path.clone();
    let joints: Vec<String> = attr(p, "joints").map(Value::strings).unwrap_or_default();
    let n = joints.len();
    let mut names: Vec<String> = attr(p, "jointNames")
        .map(Value::strings)
        .filter(|v| v.len() == n)
        .unwrap_or_else(|| joints.iter().map(|j| j.rsplit('/').next().unwrap_or(j).to_string()).collect());
    for (k, nm) in names.iter_mut().enumerate() {
        if nm.is_empty() {
            *nm = joints[k].clone();
        }
    }
    let mut parents = vec![-1i32; n];
    let mut bad_order = 0usize;
    for (k, j) in joints.iter().enumerate() {
        if let Some((parent, _)) = j.rsplit_once('/') {
            match joints[..k].iter().position(|x| x == parent) {
                Some(pi) => parents[k] = pi as i32,
                None => bad_order += 1,
            }
        }
    }
    if bad_order > 0 {
        wk.t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "USD_JOINT_ORDER",
            format!("{path}: {bad_order} joint(s) whose parent path is missing or comes later in 'joints' imported as roots"),
        );
    }
    let mats = |name: &str| -> Option<Vec<Mat4>> {
        let v = floats(p, name)?;
        (v.len() == n * 16).then(|| v.chunks(16).filter_map(mat_of).collect())
    };
    let bind = mats("bindTransforms");
    let rest = mats("restTransforms");
    let rest_l: Vec<Mat4> = match (&rest, &bind) {
        (Some(r), _) => r.clone(),
        (None, Some(b)) => {
            if n > 0 {
                wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "USD_REST_FROM_BIND", format!("{path}: no restTransforms; the rest pose is the bind pose"));
            }
            (0..n).map(|k| usize::try_from(parents[k]).ok().map_or(b[k], |pi| mat4_mul(&mat4_inverse(&b[pi]).unwrap_or(IDENTITY), &b[k]))).collect()
        }
        (None, None) => {
            if n > 0 {
                wk.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_HIGH,
                    "USD_SKELETON_NO_POSE",
                    format!("{path}: neither bindTransforms nor restTransforms; joints are at the origin"),
                );
            }
            vec![IDENTITY; n]
        }
    };
    let bind_w: Vec<Mat4> = match bind {
        Some(b) => b,
        None => {
            if n > 0 && rest.is_some() {
                wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "USD_BIND_FROM_REST", format!("{path}: no bindTransforms; the bind pose is the rest pose"));
            }
            let mut out: Vec<Mat4> = Vec::with_capacity(n);
            for k in 0..n {
                let m = usize::try_from(parents[k]).ok().map_or(rest_l[k], |pi| mat4_mul(&out[pi], &rest_l[k]));
                out.push(m);
            }
            out
        }
    };
    let extra: Option<J> = bw_get(p, "bones").and_then(Value::as_str).and_then(|s| serde_json::from_str(s).ok());
    let field = |k: usize, f: &str| extra.as_ref().and_then(|e| e.get(k)).and_then(|b| b.get(f)).cloned();
    let mut bones = Vec::with_capacity(n);
    let mut shear = 0usize;
    for k in 0..n {
        let bl = usize::try_from(parents[k]).ok().map_or(bind_w[k], |pi| mat4_mul(&mat4_inverse(&bind_w[pi]).unwrap_or(IDENTITY), &bind_w[k]));
        let (rt, e1) = Trs::from_mat4(&wk.conj(&rest_l[k]));
        let (bt, e2) = Trs::from_mat4(&wk.conj(&bl));
        if e1.max(e2) > 1e-6 {
            shear += 1;
        }
        let id = field(k, "id").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok()).unwrap_or(k as u32);
        let roll = field(k, "roll").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let deform = field(k, "deform").and_then(|v| v.as_bool()).unwrap_or(true);
        let role = field(k, "role").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let length = field(k, "length").and_then(|v| v.as_f64()).filter(|l| l.is_finite() && *l >= 0.0).unwrap_or(-1.0);
        bones.push((id, rt, bt, length, roll, deform, role));
    }
    if shear > 0 {
        wk.t.add(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "USD_JOINT_SHEAR", format!("{path}: {shear} joint transform(s) with shear approximated"));
    }
    // Lengths: exporter data, else first child distance, else parent's, else 0.1.
    let mut derived = false;
    for k in 0..n {
        if bones[k].3 < 0.0 {
            derived = true;
            bones[k].3 = (0..n).find(|&c| parents[c] == k as i32).map(|c| bw_math::length(bones[c].1.t)).filter(|l| *l > 1e-9).unwrap_or(-1.0);
        }
    }
    for k in 0..n {
        if bones[k].3 < 0.0 {
            bones[k].3 = usize::try_from(parents[k]).ok().map_or(0.1, |pi| bones[pi].3.max(0.0));
        }
    }
    if derived && n > 0 {
        wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_BONE_LENGTH_DERIVED", "USD joints have no lengths; derived from child joint distances");
    }
    let name = bw_get(p, "name").and_then(Value::as_str).map_or_else(|| p.name.clone(), str::to_string);
    SkelData { name, joints, names, parents, bones, bind_file: bind_w }
}

// ------------------------------------------------------------------ mesh building

fn build_mesh(wk: &mut Walk, mi: usize) -> Option<MeshOut> {
    let p = wk.meshes[mi].prim;
    let path = wk.meshes[mi].path.clone();
    let name = bw_get(p, "mesh_name").and_then(Value::as_str).map_or_else(|| p.name.clone(), str::to_string);
    let pts: Vec<f64> = floats(p, "points").unwrap_or_default();
    if p.prop("points").and_then(|x| x.samples.as_ref()).is_some_and(|s| s.len() > 1) {
        wk.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "USD_POINTS_ANIMATED",
            format!("{path}: time-sampled points (vertex animation) are not imported; the first sample is used"),
        );
    }
    let np = pts.len() / 3;
    let counts = ints(p, "faceVertexCounts").unwrap_or_default();
    let fvi = ints(p, "faceVertexIndices").unwrap_or_default();
    let holes: std::collections::BTreeSet<i64> = ints(p, "holeIndices").unwrap_or_default().into_iter().collect();
    let left = token(p, "orientation").as_deref() == Some("leftHanded");
    let scheme = token(p, "subdivisionScheme");
    if scheme.as_deref().is_some_and(|s| s != "none") || (scheme.is_none() && bw(p).is_none()) {
        // The USD fallback is catmullClark; the cage is imported as is.
        if scheme.as_deref().is_some_and(|s| s != "none") {
            wk.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "USD_SUBDIVISION_IGNORED",
                format!("{path}: subdivisionScheme '{}' is not applied; the control cage is imported", scheme.unwrap_or_default()),
            );
        }
    }

    // Primvars.
    let normals = Primvar::read(p, "primvars:normals", "constant").or_else(|| Primvar::read(p, "normals", "vertex")).filter(|v| v.comps == 3);
    let mut uv_names: Vec<String> = Vec::new();
    for pr in &p.props {
        let Some(n) = pr.name.strip_prefix("primvars:") else { continue };
        if n.ends_with(":indices") || n.contains(':') {
            continue;
        }
        let ty = pr.ty.trim_end_matches("[]");
        let is_uv = ty.starts_with("texCoord2")
            || (matches!(ty, "float2" | "double2" | "half2") && (n.starts_with("st") || n.starts_with("uv") || n.starts_with("UV")));
        if is_uv {
            uv_names.push(pr.name.clone());
        }
    }
    // st, st1, st2... first in numeric order, then the rest as authored.
    uv_names.sort_by_key(|n| {
        let s = n.trim_start_matches("primvars:");
        match s.strip_prefix("st") {
            Some("") => (0, 0usize),
            Some(d) if d.parse::<usize>().is_ok() => (0, d.parse::<usize>().unwrap_or(0)),
            _ => (1, 0),
        }
    });
    let uvs: Vec<Primvar> = uv_names.iter().filter_map(|n| Primvar::read(p, n, "constant")).filter(|v| v.comps == 2).collect();
    let display = Primvar::read(p, "primvars:displayColor", "constant").filter(|v| v.comps == 3);
    let opacity = Primvar::read(p, "primvars:displayOpacity", "constant").filter(|v| v.comps == 1);
    let mut extra_colors: Vec<Primvar> = Vec::new();
    for k in 1..16 {
        match Primvar::read(p, &format!("primvars:color{k}"), "vertex").filter(|v| v.comps == 4) {
            Some(c) => extra_colors.push(c),
            None => break,
        }
    }
    let tangents = Primvar::read(p, "primvars:bonewrite:tangent", "vertex").filter(|v| v.comps == 4);

    // Faces → corners.
    let mut faces: Vec<(usize, usize, usize)> = Vec::new(); // (face, first corner, n)
    let mut at = 0usize;
    let mut bad = 0usize;
    for (f, &c) in counts.iter().enumerate() {
        let c = c.max(0) as usize;
        if at + c > fvi.len() {
            bad += counts.len() - f;
            break;
        }
        if c < 3 || holes.contains(&(f as i64)) || fvi[at..at + c].iter().any(|&v| v < 0 || v as usize >= np) {
            bad += 1;
        } else {
            faces.push((f, at, c));
        }
        at += c;
    }
    if bad > 0 {
        wk.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "USD_FACES_DROPPED",
            format!("{path}: {bad} face(s) dropped (fewer than 3 corners, holes or invalid point indices)"),
        );
    }
    let all: Vec<&Primvar> =
        normals.iter().chain(uvs.iter()).chain(display.iter()).chain(opacity.iter()).chain(extra_colors.iter()).chain(tangents.iter()).collect();
    let split = all.iter().any(|v| v.corner_varying() || (v.indices.is_some() && v.interp != "constant"));

    // Vertices.
    let mut point_of: Vec<usize> = Vec::new();
    let mut rep: Vec<(usize, usize)> = Vec::new(); // (face, corner) representative
    let mut corner_vertex: Vec<u32> = vec![0; fvi.len()];
    if split {
        // Corners with the same point and the same primvar values share a vertex.
        let mut seen: HashMap<(usize, Vec<u64>), u32> = HashMap::new();
        for &(f, c0, n) in &faces {
            for c in c0..c0 + n {
                let pt = fvi[c] as usize;
                let key: Vec<u64> = all
                    .iter()
                    .flat_map(|v| {
                        let e = v.element(f, c, pt);
                        match v.get(e) {
                            Some(x) => x.iter().map(|x| x.to_bits()).collect::<Vec<u64>>(),
                            None => vec![u64::MAX; v.comps],
                        }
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
        wk.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_VERTICES_SPLIT",
            "face-varying or uniform primvars: points split into one vertex per distinct corner value",
        );
    } else {
        point_of = (0..np).collect();
        rep = vec![(0, 0); np];
        for &(_, c0, n) in &faces {
            for c in c0..c0 + n {
                corner_vertex[c] = fvi[c] as u32;
            }
        }
    }
    let nv = point_of.len();
    let lin = [wk.c[0], wk.c[1], wk.c[2], wk.c[4], wk.c[5], wk.c[6], wk.c[8], wk.c[9], wk.c[10]];
    let apply =
        |m: &[f64; 9], v: [f64; 3]| [m[0] * v[0] + m[3] * v[1] + m[6] * v[2], m[1] * v[0] + m[4] * v[1] + m[7] * v[2], m[2] * v[0] + m[5] * v[1] + m[8] * v[2]];
    let mpu = bw_math::length([lin[0], lin[1], lin[2]]).max(1e-30);
    let rot: [f64; 9] = lin.map(|x| x / mpu);
    let positions: Vec<[f32; 3]> = point_of.iter().map(|&pt| apply(&lin, [pts[pt * 3], pts[pt * 3 + 1], pts[pt * 3 + 2]]).map(|x| x as f32)).collect();
    let fetch = |pv: &Primvar, v: usize| -> Option<Vec<f64>> {
        let (f, c) = rep[v];
        let e = pv.element(f, c, point_of[v]);
        pv.get(e).map(<[f64]>::to_vec)
    };
    let mut missing = false;
    let mut gather = |pv: &Primvar, d: &[f64]| -> Vec<f64> {
        let mut out = Vec::with_capacity(nv * pv.comps);
        for v in 0..nv {
            match fetch(pv, v) {
                Some(x) => out.extend(x),
                None => {
                    missing = true;
                    out.extend_from_slice(&d[..pv.comps]);
                }
            }
        }
        out
    };
    let normals_out = normals.as_ref().map(|pv| {
        let raw = gather(pv, &[0.0, 0.0, 1.0]);
        raw.chunks(3).flat_map(|n| apply(&rot, [n[0], n[1], n[2]]).map(|x| x as f32)).collect::<Vec<f32>>()
    });
    let uvs_out: Vec<Vec<f32>> = uvs
        .iter()
        .map(|pv| {
            let raw = gather(pv, &[0.0, 0.0]);
            raw.chunks(2).flat_map(|t| [t[0] as f32, (1.0 - t[1]) as f32]).collect()
        })
        .collect();
    let mut colors_out: Vec<Vec<f32>> = Vec::new();
    if display.is_some() || opacity.is_some() {
        let rgb = display.as_ref().map(|pv| gather(pv, &[1.0, 1.0, 1.0])).unwrap_or_else(|| vec![1.0; nv * 3]);
        let a = opacity.as_ref().map(|pv| gather(pv, &[1.0])).unwrap_or_else(|| vec![1.0; nv]);
        colors_out.push((0..nv).flat_map(|v| [rgb[v * 3] as f32, rgb[v * 3 + 1] as f32, rgb[v * 3 + 2] as f32, a[v] as f32]).collect());
    }
    for pv in &extra_colors {
        colors_out.push(f32x(&gather(pv, &[1.0, 1.0, 1.0, 1.0])));
    }
    let tangents_out = tangents.as_ref().map(|pv| {
        let raw = gather(pv, &[1.0, 0.0, 0.0, 1.0]);
        raw.chunks(4)
            .flat_map(|t| {
                let d = apply(&rot, [t[0], t[1], t[2]]);
                [d[0] as f32, d[1] as f32, d[2] as f32, t[3] as f32]
            })
            .collect::<Vec<f32>>()
    });
    if missing {
        wk.t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "USD_PRIMVAR_SHORT",
            format!("{path}: a primvar has fewer values than its interpolation needs; defaults used"),
        );
    }
    if !uvs_out.is_empty() {
        wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_UV_FLIPPED", "UV origin moved from bottom-left (USD st) to top-left (IR): v = 1 - v");
    }

    // Triangles per face.
    let mut tris_of_face: Vec<(usize, [u32; 3])> = Vec::new();
    let mut ngons = 0usize;
    for &(f, c0, n) in &faces {
        let corners: Vec<u32> = (c0..c0 + n).map(|c| corner_vertex[c]).collect();
        let mut tris: Vec<[usize; 3]> = Vec::new();
        if n == 3 {
            tris.push([0, 1, 2]);
        } else {
            ngons += 1;
            let poly: Vec<[f64; 3]> = (c0..c0 + n)
                .map(|c| {
                    let pt = fvi[c] as usize;
                    [pts[pt * 3], pts[pt * 3 + 1], pts[pt * 3 + 2]]
                })
                .collect();
            fmt_obj::tri::triangulate(&poly, &mut tris);
        }
        for t in tris {
            let mut tri = [corners[t[0]], corners[t[1]], corners[t[2]]];
            if left {
                tri.swap(1, 2);
            }
            tris_of_face.push((f, tri));
        }
    }
    if ngons > 0 {
        wk.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_MESH_TRIANGULATED",
            format!("{path}: {ngons} polygon(s) with more than 3 corners triangulated (ear clipping)"),
        );
    }
    if left {
        wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_ORIENTATION_FLIPPED", format!("{path}: leftHanded face winding reversed to right-handed"));
    }

    // Material subsets → contiguous submeshes in subset order.
    let mut group_of_face: HashMap<usize, usize> = HashMap::new();
    let mut groups: Vec<Option<String>> = Vec::new();
    for c in p.children.iter().filter(|c| c.ty == "GeomSubset" && c.spec == Spec::Def) {
        let family = token(c, "familyName").unwrap_or_default();
        let elem = token(c, "elementType").unwrap_or_else(|| "face".into());
        if family != "materialBind" || elem != "face" {
            continue;
        }
        let g = groups.len();
        groups.push(rel_targets(c, "material:binding").first().cloned());
        for f in ints(c, "indices").unwrap_or_default() {
            group_of_face.entry(f.max(0) as usize).or_insert(g);
        }
    }
    let mesh_mat = wk.meshes[mi].material.clone();
    let mut indices: Vec<u32> = Vec::with_capacity(tris_of_face.len() * 3);
    let mut submeshes = Vec::new();
    if groups.is_empty() {
        indices.extend(tris_of_face.iter().flat_map(|(_, t)| *t));
        if mesh_mat.is_some() && !indices.is_empty() {
            submeshes.push((0u32, indices.len() as u32, mesh_mat));
        }
    } else {
        for (g, mat) in groups.iter().enumerate() {
            let start = indices.len();
            indices.extend(tris_of_face.iter().filter(|(f, _)| group_of_face.get(f) == Some(&g)).flat_map(|(_, t)| *t));
            submeshes.push((start as u32, (indices.len() - start) as u32, mat.clone()));
        }
        let start = indices.len();
        indices.extend(tris_of_face.iter().filter(|(f, _)| !group_of_face.contains_key(f)).flat_map(|(_, t)| *t));
        if indices.len() > start {
            submeshes.push((start as u32, (indices.len() - start) as u32, mesh_mat));
        }
        submeshes.retain(|s| s.1 > 0);
    }
    Some(MeshOut { name, positions, indices, normals: normals_out, uvs: uvs_out, colors: colors_out, tangents: tangents_out, submeshes, point_of })
}

fn skin(w: &mut SceneWriter, wk: &mut Walk, h: i32, p: &Prim, out: &MeshOut, sd: &SkelData, skel: i32) -> Result<(), i32> {
    let ji = Primvar::read(p, "primvars:skel:jointIndices", "vertex");
    let jw = Primvar::read(p, "primvars:skel:jointWeights", "vertex");
    let (Some(ji), Some(jw)) = (ji, jw) else { return Ok(()) };
    let es_of = |name: &str| p.prop(name).and_then(|x| usda::meta_get(&x.meta, "elementSize")).and_then(Value::as_f64).map_or(1, |v| v.max(1.0) as usize);
    let es = es_of("primvars:skel:jointIndices");
    if es != es_of("primvars:skel:jointWeights") || ji.vals.len() != jw.vals.len() {
        wk.t.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, "USD_SKIN_INVALID", format!("{}: jointIndices and jointWeights do not match; weights dropped", p.name));
        return Ok(());
    }
    // `skel:joints` maps the mesh's joint indices onto the skeleton's.
    let local_joints: Option<Vec<String>> = attr(p, "skel:joints").map(Value::strings);
    let map: Vec<i64> = match &local_joints {
        Some(lj) => lj.iter().map(|j| sd.joints.iter().position(|x| x == j).map_or(-1, |v| v as i64)).collect(),
        None => (0..sd.joints.len() as i64).collect(),
    };
    let constant = ji.interp == "constant";
    let np = if constant { 1 } else { ji.vals.len() / es };
    let mut counts = Vec::with_capacity(out.positions.len());
    let (mut bones, mut weights) = (Vec::new(), Vec::new());
    let (mut unnorm, mut bad) = (0usize, 0usize);
    for &pt in &out.point_of {
        let src = if constant { 0 } else { pt };
        let mut c = 0u32;
        let mut sum = 0.0f64;
        if src < np {
            for k in 0..es {
                let (j, wt) = (ji.vals[src * es + k] as i64, jw.vals[src * es + k]);
                if wt == 0.0 {
                    continue;
                }
                match usize::try_from(j).ok().and_then(|j| map.get(j)).copied().filter(|&b| b >= 0) {
                    Some(b) => {
                        bones.push(b as u32);
                        weights.push(wt as f32);
                        sum += wt;
                        c += 1;
                    }
                    None => bad += 1,
                }
            }
        }
        if c > 0 && (sum - 1.0).abs() > 1e-3 {
            unnorm += 1;
        }
        counts.push(c);
    }
    if bad > 0 {
        wk.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "USD_SKIN_JOINT_INVALID",
            format!("{}: {bad} influence(s) name a joint the skeleton does not have; dropped", p.name),
        );
    }
    if unnorm > 0 {
        wk.t.add(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "USD_WEIGHTS_UNNORMALIZED",
            format!("{}: {unnorm} vertex weight set(s) do not sum to 1; kept as authored", p.name),
        );
    }
    if constant {
        wk.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_SKIN_RIGID", format!("{}: constant joint influences (rigid binding) expanded to every vertex", p.name));
    }
    let geom = floats(p, "primvars:skel:geomBindTransform").or_else(|| floats(p, "skel:geomBindTransform")).and_then(|v| mat_of(&v)).unwrap_or(IDENTITY);
    let ibms: Vec<[f64; 16]> = sd.bind_file.iter().map(|b| wk.conj(&mat4_mul(&mat4_inverse(b).unwrap_or(IDENTITY), &geom))).collect();
    w.set_skin(h, skel, &counts, &bones, &weights, &ibms)
}

fn blend_shapes(w: &mut SceneWriter, wk: &mut Walk, h: i32, p: &Prim, path: &str, out: &MeshOut) -> Result<Vec<String>, i32> {
    let toks: Vec<String> = attr(p, "skel:blendShapes").map(Value::strings).unwrap_or_default();
    let targets = rel_targets(p, "skel:blendShapeTargets");
    if toks.is_empty() && targets.is_empty() {
        return Ok(toks);
    }
    if toks.len() != targets.len() {
        wk.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "USD_BLENDSHAPE_INVALID",
            format!("{path}: skel:blendShapes and skel:blendShapeTargets differ in length; the extra entries are dropped"),
        );
    }
    let lin = [wk.c[0], wk.c[1], wk.c[2], wk.c[4], wk.c[5], wk.c[6], wk.c[8], wk.c[9], wk.c[10]];
    let mpu = bw_math::length([lin[0], lin[1], lin[2]]).max(1e-30);
    let apply = |m: &[f64; 9], s: f64, v: &[f64]| {
        [
            ((m[0] * v[0] + m[3] * v[1] + m[6] * v[2]) * s) as f32,
            ((m[1] * v[0] + m[4] * v[1] + m[7] * v[2]) * s) as f32,
            ((m[2] * v[0] + m[5] * v[1] + m[8] * v[2]) * s) as f32,
        ]
    };
    let np = out.point_of.iter().copied().max().map_or(0, |m| m + 1);
    let mut used = Vec::new();
    for (tok, tp) in toks.iter().zip(&targets) {
        let Some(bs) = find(wk.layer, tp).filter(|b| b.ty == "BlendShape") else {
            wk.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_BLENDSHAPE_MISSING", format!("{path}: blend shape target <{tp}> is not a BlendShape prim; dropped"));
            continue;
        };
        let offs = floats(bs, "offsets").unwrap_or_default();
        let nofs = floats(bs, "normalOffsets");
        let idx = ints(bs, "pointIndices");
        let mut pd = vec![[0f64; 3]; np];
        let mut nd = nofs.as_ref().map(|_| vec![[0f64; 3]; np]);
        for k in 0..offs.len() / 3 {
            let pt = match &idx {
                Some(ix) => ix.get(k).map_or(usize::MAX, |&v| v.max(0) as usize),
                None => k,
            };
            if pt >= np {
                continue;
            }
            pd[pt] = [offs[k * 3], offs[k * 3 + 1], offs[k * 3 + 2]];
            if let (Some(n), Some(nv)) = (nd.as_mut(), nofs.as_ref())
                && nv.len() >= k * 3 + 3
            {
                n[pt] = [nv[k * 3], nv[k * 3 + 1], nv[k * 3 + 2]];
            }
        }
        if bs.props.iter().any(|x| x.name.starts_with("inbetweens:")) {
            wk.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_BLENDSHAPE_INBETWEEN", format!("{tp}: in-between shapes are not represented; dropped"));
        }
        let rot = lin.map(|x| x / mpu);
        let pos: Vec<[f32; 3]> = out.point_of.iter().map(|&pt| apply(&lin, 1.0, &pd[pt])).collect();
        let nrm: Option<Vec<[f32; 3]>> = nd.as_ref().map(|n| out.point_of.iter().map(|&pt| apply(&rot, 1.0, &n[pt])).collect());
        let name = bw_get(bs, "name").and_then(Value::as_str).map_or_else(|| tok.clone(), str::to_string);
        let dw = bw_get(bs, "default_weight").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        w.add_morph(h, &name, &pos, nrm.as_deref(), dw)?;
        used.push(tok.clone());
    }
    Ok(used)
}

// ------------------------------------------------------------------ materials

struct Imp<'l> {
    host: Host<'l>,
    layer: &'l Layer,
    pkg: Option<&'l Package>,
    root_loc: Loc,
    images: HashMap<String, i32>,
    image_count: usize,
}

/// A texture slot read from a UsdUVTexture: (desc, inputs:scale, inputs:bias).
type Tex = (RigTextureDesc, [f64; 4], [f64; 4]);

/// A resolved shader input: a constant or a texture output.
enum Input<'l> {
    Value(Vec<f64>),
    Texture(&'l Prim, String),
    None,
}

impl<'l> Imp<'l> {
    /// Follow `inputs:`/`outputs:` connections through NodeGraphs and the
    /// Material interface to a Shader output or an authored value.
    fn resolve(&self, p: &'l Prim, name: &str, depth: usize) -> Input<'l> {
        let Some(prop) = p.prop(name) else { return Input::None };
        if depth < 16
            && let Some(c) = prop.connect.as_ref().and_then(|c| c.items().first().and_then(|v| v.as_path().map(str::to_string)))
            && let Some((pp, out)) = c.rsplit_once('.')
            && let Some(src) = find(self.layer, pp)
        {
            if src.ty == "Shader" {
                return Input::Texture(src, out.to_string());
            }
            return self.resolve(src, out, depth + 1);
        }
        match value_of(prop).and_then(Value::floats) {
            Some(v) => Input::Value(v),
            None => Input::None,
        }
    }

    fn image(&mut self, w: &mut SceneWriter, t: &mut Tally, file: &str) -> Result<Option<i32>, i32> {
        if let Some(&h) = self.images.get(file) {
            return Ok(Some(h));
        }
        match fetch_asset(self.host, self.pkg, &self.root_loc, file) {
            Ok((_, data)) => {
                let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
                let stem = name.rsplit_once('.').map_or(name, |(s, _)| s).to_string();
                let mime = mime_of(file, &data);
                let h = w.add_image(&ImageInfo { name: stem, mime_type: mime, data: &data, uri: Some(file.to_string()) })?;
                self.images.insert(file.to_string(), h);
                self.image_count += 1;
                Ok(Some(h))
            }
            Err(e) => {
                t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "USD_TEXTURE_MISSING",
                    format!("texture '{file}' could not be read ({e}); the texture slot is left empty"),
                );
                Ok(None)
            }
        }
    }

    /// A UsdUVTexture shader → texture desc, its scale and bias.
    fn texture(&mut self, w: &mut SceneWriter, t: &mut Tally, tex: &'l Prim) -> Result<Option<Tex>, i32> {
        if token(tex, "info:id").as_deref() != Some("UsdUVTexture") {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "USD_SHADER_UNSUPPORTED",
                format!("shader '{}' ({}) is not a UsdUVTexture; the input is dropped", tex.name, token(tex, "info:id").unwrap_or_default()),
            );
            return Ok(None);
        }
        let file = match attr(tex, "inputs:file") {
            Some(Value::Asset(a)) | Some(Value::Str(a)) => a.clone(),
            _ => return Ok(None),
        };
        if file.contains("<UDIM>") {
            t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_TEXTURE_UDIM", format!("UDIM texture '{file}' is not supported; dropped"));
            return Ok(None);
        }
        let Some(img) = self.image(w, t, &file)? else { return Ok(None) };
        let mut d = RigTextureDesc::new(img);
        let wrap = |k: &str, t: &mut Tally| match token(tex, k).as_deref() {
            Some("clamp") => RIG_WRAP_CLAMP_TO_EDGE,
            Some("mirror") => RIG_WRAP_MIRRORED_REPEAT,
            Some("black") => {
                t.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "USD_WRAP_BLACK", "wrap mode 'black' imported as clamp-to-edge");
                RIG_WRAP_CLAMP_TO_EDGE
            }
            _ => RIG_WRAP_REPEAT,
        };
        d.wrap_u = wrap("inputs:wrapS", t);
        d.wrap_v = wrap("inputs:wrapT", t);
        let filt = |k: &str| bw_get(tex, k).and_then(Value::as_f64).map_or(RIG_FILTER_UNSET, |v| v as u32);
        d.mag_filter = filt("mag_filter");
        d.min_filter = filt("min_filter");
        // st: a primvar reader, maybe through a UsdTransform2d.
        let mut st = self.resolve(tex, "inputs:st", 0);
        if let Input::Texture(x, _) = &st
            && token(x, "info:id").as_deref() == Some("UsdTransform2d")
        {
            let x = *x;
            let r = floats(x, "inputs:rotation").and_then(|v| v.first().copied()).unwrap_or(0.0).to_radians();
            let s = floats(x, "inputs:scale").filter(|v| v.len() == 2).unwrap_or(vec![1.0, 1.0]);
            let tr = floats(x, "inputs:translation").filter(|v| v.len() == 2).unwrap_or(vec![0.0, 0.0]);
            // USD st space (v up) → IR UV space (v down), see ADR-0058.
            d.has_transform = 1;
            d.rotation = r as f32;
            d.scale = [s[0] as f32, s[1] as f32];
            d.offset = [(tr[0] - s[1] * r.sin()) as f32, (1.0 - tr[1] - s[1] * r.cos()) as f32];
            st = self.resolve(x, "inputs:in", 0);
        }
        if let Input::Texture(rd, _) = &st {
            let var = attr(rd, "inputs:varname").and_then(Value::as_str).unwrap_or("st").to_string();
            d.uv_set = match var.strip_prefix("st") {
                Some("") => 0,
                Some(n) => n.parse().unwrap_or(0),
                None => 0,
            };
        }
        let four = |k: &str, dflt: [f64; 4]| floats(tex, k).filter(|v| v.len() == 4).map_or(dflt, |v| [v[0], v[1], v[2], v[3]]);
        Ok(Some((d, four("inputs:scale", [1.0; 4]), four("inputs:bias", [0.0; 4]))))
    }

    fn material(&mut self, w: &mut SceneWriter, t: &mut Tally, m: &'l Prim, path: &str) -> Result<i32, i32> {
        let name = bw_get(m, "name").and_then(Value::as_str).map_or_else(|| m.name.clone(), str::to_string);
        let surf = m.prop("outputs:surface").and_then(|p| p.connect.as_ref()).and_then(|c| c.items().first().and_then(|v| v.as_path().map(str::to_string)));
        let shader = surf.as_ref().and_then(|s| s.rsplit_once('.')).and_then(|(pp, _)| find(self.layer, pp));
        let Some(sh) = shader.filter(|s| token(s, "info:id").as_deref() == Some("UsdPreviewSurface")) else {
            let other: Vec<&str> = m.props.iter().filter(|p| p.name.ends_with(":surface") && p.name != "outputs:surface").map(|p| p.name.as_str()).collect();
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "USD_MATERIAL_UNSUPPORTED",
                format!(
                    "material {path} has no UsdPreviewSurface on outputs:surface{}; imported with default values",
                    if other.is_empty() { String::new() } else { format!(" (render-context outputs {} not read)", other.join(", ")) }
                ),
            );
            return w.add_material(&name, [0.18, 0.18, 0.18, 1.0], 0.0, 0.5);
        };
        let mut ext = RigMaterialExt::default();
        let mut base = [0.18f64, 0.18, 0.18, 1.0];
        let (mut metallic, mut roughness) = (0.0f64, 0.5f64);
        let mut slots: Vec<(u32, RigTextureDesc)> = Vec::new();
        let val = |i: &Input, k: usize, d: f64| if let Input::Value(v) = i { v.get(k).copied().unwrap_or(d) } else { d };
        // Base colour (+ alpha).
        let dc = self.resolve(sh, "inputs:diffuseColor", 0);
        let op = self.resolve(sh, "inputs:opacity", 0);
        if let Input::Texture(tex, _) = &dc
            && let Some((d, s, _)) = self.texture(w, t, tex)?
        {
            base[..3].copy_from_slice(&s[..3]);
            if let Input::Texture(t2, out) = &op
                && std::ptr::eq(*t2, *tex)
                && out == "outputs:a"
            {
                base[3] = s[3];
            }
            slots.push((RIG_TEX_BASE_COLOR, d));
        } else {
            for (k, b) in base.iter_mut().take(3).enumerate() {
                *b = val(&dc, k, *b);
            }
        }
        if let Input::Value(v) = &op {
            base[3] = v.first().copied().unwrap_or(1.0);
        }
        let thr = self.resolve(sh, "inputs:opacityThreshold", 0);
        let thr = val(&thr, 0, 0.0);
        let opacity_used = !matches!(op, Input::None) && (base[3] < 1.0 || matches!(op, Input::Texture(..)));
        ext.alpha_mode = if thr > 0.0 {
            ext.alpha_cutoff = thr as f32;
            RIG_ALPHA_MASK
        } else if opacity_used {
            RIG_ALPHA_BLEND
        } else {
            RIG_ALPHA_OPAQUE
        };
        // Metallic / roughness: glTF packing (roughness G, metallic B of one image).
        let mi = self.resolve(sh, "inputs:metallic", 0);
        let ri = self.resolve(sh, "inputs:roughness", 0);
        metallic = val(&mi, 0, metallic);
        roughness = val(&ri, 0, roughness);
        match (&mi, &ri) {
            (Input::Texture(a, ao), Input::Texture(b, bo)) if attr(a, "inputs:file") == attr(b, "inputs:file") && ao == "outputs:b" && bo == "outputs:g" => {
                if let Some((d, s, _)) = self.texture(w, t, a)? {
                    metallic = s[2];
                    roughness = s[1];
                    slots.push((RIG_TEX_METALLIC_ROUGHNESS, d));
                }
            }
            (Input::Texture(..), _) | (_, Input::Texture(..)) => {
                t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "USD_TEXTURE_CHANNEL",
                    format!("material {path}: metallic/roughness textures are not packed as one image (roughness G, metallic B); the textures are dropped and factors 1 used"),
                );
                if matches!(mi, Input::Texture(..)) {
                    metallic = 1.0;
                }
                if matches!(ri, Input::Texture(..)) {
                    roughness = 1.0;
                }
            }
            _ => {}
        }
        if let Input::Texture(tex, _) = self.resolve(sh, "inputs:normal", 0)
            && let Some((d, s, _)) = self.texture(w, t, tex)?
        {
            ext.normal_scale = (s[0] / 2.0) as f32;
            slots.push((RIG_TEX_NORMAL, d));
        }
        if let Input::Texture(tex, _) = self.resolve(sh, "inputs:occlusion", 0)
            && let Some((d, s, _)) = self.texture(w, t, tex)?
        {
            ext.occlusion_strength = s[0] as f32;
            slots.push((RIG_TEX_OCCLUSION, d));
        }
        let em = self.resolve(sh, "inputs:emissiveColor", 0);
        match &em {
            Input::Texture(tex, _) => {
                if let Some((d, s, _)) = self.texture(w, t, tex)? {
                    ext.emissive_factor = [s[0] as f32, s[1] as f32, s[2] as f32];
                    slots.push((RIG_TEX_EMISSIVE, d));
                }
            }
            Input::Value(v) if v.len() >= 3 => ext.emissive_factor = [v[0] as f32, v[1] as f32, v[2] as f32],
            _ => {}
        }
        if val(&self.resolve(sh, "inputs:useSpecularWorkflow", 0), 0, 0.0) != 0.0 {
            t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "USD_SPECULAR_WORKFLOW",
                format!("material {path}: the specular workflow is imported as metallic/roughness"),
            );
        }
        // Exporter-written fields USD has no input for.
        if let Some(a) = bw_get(m, "alpha_mode").and_then(Value::as_str) {
            ext.alpha_mode = match a {
                "mask" => RIG_ALPHA_MASK,
                "blend" => RIG_ALPHA_BLEND,
                _ => RIG_ALPHA_OPAQUE,
            };
        }
        if let Some(c) = bw_get(m, "alpha_cutoff").and_then(Value::as_f64) {
            ext.alpha_cutoff = c as f32;
        }
        if let Some(a) = bw_get(m, "base_alpha").and_then(Value::as_f64) {
            base[3] = a;
        }
        if bw_flag(m, "double_sided") {
            ext.double_sided = 1;
        }
        let h = w.add_material(&name, base.map(|x| x as f32), metallic as f32, roughness as f32)?;
        for (slot, d) in slots {
            w.set_material_texture(h, slot, &d)?;
        }
        if ext != RigMaterialExt::default() {
            w.set_material_ext(h, &ext)?;
        }
        Ok(h)
    }
}

// ------------------------------------------------------------------ animation

/// One clip channel before it is handed to the host.
#[derive(Clone)]
struct Chan {
    kind: u32,
    target: i32,
    bone: i32,
    path: u32,
    interp: u32,
    times: Vec<f32>,
    values: Vec<f32>,
}

fn path_code(s: &str) -> Option<u32> {
    Some(match s {
        "translation" => RIG_ANIM_PATH_TRANSLATION,
        "rotation" => RIG_ANIM_PATH_ROTATION,
        "scale" => RIG_ANIM_PATH_SCALE,
        "weights" => RIG_ANIM_PATH_WEIGHTS,
        _ => return None,
    })
}
fn kind_code(s: &str) -> Option<u32> {
    Some(match s {
        "bone" => RIG_ANIM_TARGET_BONE,
        "node" => RIG_ANIM_TARGET_NODE,
        "morph" => RIG_ANIM_TARGET_MORPH,
        _ => return None,
    })
}

#[allow(clippy::too_many_arguments)]
fn animations(
    w: &mut SceneWriter,
    wk: &mut Walk,
    clips_json: &Option<J>,
    tcps: f64,
    node_handle: &[i32],
    mesh_handle: &[i32],
    skel_handle: &[i32],
    skel_data: &[Option<SkelData>],
    morph_tokens: &[Vec<String>],
) -> Result<(), i32> {
    let interp = if wk.held { RIG_INTERP_STEP } else { RIG_INTERP_LINEAR };
    let qc = Trs::from_mat4(&wk.c).0.r;
    let qci = [-qc[0], -qc[1], -qc[2], qc[3]];
    let lin = [wk.c[0], wk.c[1], wk.c[2], wk.c[4], wk.c[5], wk.c[6], wk.c[8], wk.c[9], wk.c[10]];
    let mpu = bw_math::length([lin[0], lin[1], lin[2]]).max(1e-30);
    let tvec = |v: &[f64]| -> [f32; 3] {
        [lin[0] * v[0] + lin[3] * v[1] + lin[6] * v[2], lin[1] * v[0] + lin[4] * v[1] + lin[7] * v[2], lin[2] * v[0] + lin[5] * v[1] + lin[8] * v[2]]
            .map(|x| x as f32)
    };
    let svec = |v: &[f64]| -> [f32; 3] {
        let a = lin.map(|x| (x / mpu).abs());
        [a[0] * v[0] + a[3] * v[1] + a[6] * v[2], a[1] * v[0] + a[4] * v[1] + a[7] * v[2], a[2] * v[0] + a[5] * v[1] + a[8] * v[2]].map(|x| x as f32)
    };
    let qconj = |q: [f64; 4]| quat_mul(quat_mul(qc, q), qci).map(|x| x as f32);

    // Native clips: one per SkelAnimation (keyed by exporter clip index when present).
    struct Native {
        name: String,
        key: Option<usize>,
        chans: Vec<Chan>,
    }
    let mut natives: Vec<Native> = Vec::new();
    let mut unbound = 0usize;
    for (ap, apath) in wk.anims.clone() {
        let users: Vec<usize> = (0..wk.skels.len()).filter(|&s| wk.skels[s].anim_source.as_deref() == Some(apath.as_str())).collect();
        let joints: Vec<String> = attr(ap, "joints").map(Value::strings).unwrap_or_default();
        let users: Vec<usize> = if users.is_empty() {
            // Unbound: a real skeleton that has every animated joint.
            (0..wk.skels.len())
                .filter(|&s| !joints.is_empty() && skel_data[s].as_ref().is_some_and(|d| joints.iter().all(|j| d.joints.contains(j))) && !wk.skels[s].synthetic)
                .take(1)
                .collect()
        } else {
            users
        };
        if users.is_empty() {
            unbound += 1;
            continue;
        }
        let mut chans = Vec::new();
        let read = |name: &str| -> Option<(Vec<f32>, Vec<Vec<f64>>)> {
            let prop = ap.prop(name)?;
            match &prop.samples {
                Some(s) if !s.is_empty() => {
                    Some((s.iter().map(|(t, _)| (*t / tcps) as f32).collect(), s.iter().map(|(_, v)| v.floats().unwrap_or_default()).collect()))
                }
                _ => prop.default.as_ref().and_then(Value::floats).map(|v| (vec![0.0], vec![v])),
            }
        };
        let tr = read("translations");
        let ro = read("rotations");
        let sc = read("scales");
        for &s in &users {
            let Some(sd) = &skel_data[s] else { continue };
            if skel_handle[s] >= 0 {
                for (aj, j) in joints.iter().enumerate() {
                    let Some(b) = sd.joints.iter().position(|x| x == j) else { continue };
                    for (data, path, comps) in [(&tr, RIG_ANIM_PATH_TRANSLATION, 3), (&ro, RIG_ANIM_PATH_ROTATION, 4), (&sc, RIG_ANIM_PATH_SCALE, 3)] {
                        let Some((times, vals)) = data else { continue };
                        let mut values = Vec::with_capacity(times.len() * comps);
                        for v in vals {
                            let x = v.get(aj * comps..aj * comps + comps).map(<[f64]>::to_vec).unwrap_or_else(|| {
                                if comps == 4 { vec![1.0, 0.0, 0.0, 0.0] } else { vec![if path == RIG_ANIM_PATH_SCALE { 1.0 } else { 0.0 }; 3] }
                            });
                            match path {
                                RIG_ANIM_PATH_TRANSLATION => values.extend(tvec(&x)),
                                RIG_ANIM_PATH_ROTATION => values.extend(qconj(quat_normalize([x[1], x[2], x[3], x[0]]).unwrap_or([0.0, 0.0, 0.0, 1.0]))),
                                _ => values.extend(svec(&x)),
                            }
                        }
                        chans.push(Chan { kind: RIG_ANIM_TARGET_BONE, target: skel_handle[s], bone: b as i32, path, interp, times: times.clone(), values });
                    }
                }
            }
            // Blend shape weights of the meshes bound to this skeleton.
            let shapes: Vec<String> = attr(ap, "blendShapes").map(Value::strings).unwrap_or_default();
            if let Some((times, vals)) = read("blendShapeWeights").filter(|_| !shapes.is_empty()) {
                for mi in 0..wk.meshes.len() {
                    if wk.meshes[mi].skeleton.as_deref() != Some(wk.skels[s].path.as_str()) || mesh_handle[mi] < 0 || morph_tokens[mi].is_empty() {
                        continue;
                    }
                    if chans.iter().any(|c: &Chan| c.kind == RIG_ANIM_TARGET_MORPH && c.target == mesh_handle[mi]) {
                        continue;
                    }
                    let toks = &morph_tokens[mi];
                    let mut values = Vec::with_capacity(times.len() * toks.len());
                    for v in &vals {
                        for tk in toks {
                            values.push(shapes.iter().position(|x| x == tk).and_then(|k| v.get(k)).copied().unwrap_or(0.0) as f32);
                        }
                    }
                    chans.push(Chan {
                        kind: RIG_ANIM_TARGET_MORPH,
                        target: mesh_handle[mi],
                        bone: -1,
                        path: RIG_ANIM_PATH_WEIGHTS,
                        interp,
                        times: times.clone(),
                        values,
                    });
                }
            }
        }
        let name = bw_get(ap, "clip_name").and_then(Value::as_str).map_or_else(|| ap.name.clone(), str::to_string);
        let key = bw_index(ap, "clip");
        match natives.iter_mut().find(|n| key.is_some() && n.key == key) {
            Some(n) => n.chans.extend(chans),
            None => natives.push(Native { name, key, chans }),
        }
    }
    if unbound > 0 {
        wk.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "USD_ANIMATION_UNBOUND",
            format!("{unbound} SkelAnimation(s) bound to no skeleton (skel:animationSource) and matching none; dropped"),
        );
    }
    // Animated xformOps: node channels of the first clip.
    let mut node_chans = Vec::new();
    for (i, n) in wk.nodes.iter().enumerate() {
        let Some((times, ms)) = &n.anim else { continue };
        let (mut t, mut r, mut s) = (Vec::new(), Vec::new(), Vec::new());
        for m in ms {
            let trs = Trs::from_mat4(&wk.conj(m)).0;
            t.extend(trs.t.map(|x| x as f32));
            r.extend(trs.r.map(|x| x as f32));
            s.extend(trs.s.map(|x| x as f32));
        }
        let tt: Vec<f32> = times.iter().map(|x| (*x / tcps) as f32).collect();
        for (path, values) in [(RIG_ANIM_PATH_TRANSLATION, t), (RIG_ANIM_PATH_ROTATION, r), (RIG_ANIM_PATH_SCALE, s)] {
            node_chans.push(Chan { kind: RIG_ANIM_TARGET_NODE, target: node_handle[i], bone: -1, path, interp, times: tt.clone(), values });
        }
    }
    if !node_chans.is_empty() {
        let first = natives.iter().position(|n| n.key == Some(0)).or(if natives.is_empty() { None } else { Some(0) });
        match first {
            Some(f) => natives[f].chans.extend(node_chans),
            None => natives.push(Native { name: "Animation".into(), key: Some(0), chans: node_chans }),
        }
    }

    // Exact layout written by the exporter, values taken from the native data.
    if let Some(J::Array(clips)) = clips_json {
        let mut rebuilt = 0usize;
        for (ci, c) in clips.iter().enumerate() {
            let name = c.get("name").and_then(J::as_str).unwrap_or_default();
            let h = w.add_animation(name)?;
            let native = natives.iter().find(|n| n.key == Some(ci));
            for ch in c.get("channels").and_then(J::as_array).into_iter().flatten() {
                let Some(kind) = ch.get("kind").and_then(J::as_str).and_then(kind_code) else { continue };
                let Some(path) = ch.get("path").and_then(J::as_str).and_then(path_code) else { continue };
                let get_i = |k: &str| ch.get(k).and_then(J::as_i64).and_then(|v| i32::try_from(v).ok()).unwrap_or(-1);
                let (target, bone) = (get_i("target"), get_i("bone"));
                let target = match kind {
                    RIG_ANIM_TARGET_NODE => usize::try_from(target).ok().and_then(|t| node_handle.get(t).copied()).unwrap_or(-1),
                    _ => target,
                };
                let interp = match ch.get("interp").and_then(J::as_str) {
                    Some("step") => RIG_INTERP_STEP,
                    _ => RIG_INTERP_LINEAR,
                };
                let times: Vec<f32> =
                    ch.get("times").and_then(J::as_array).map(|a| a.iter().filter_map(J::as_f64).map(|x| x as f32).collect()).unwrap_or_default();
                let values: Option<Vec<f32>> = match ch.get("values").and_then(J::as_array) {
                    Some(v) => Some(v.iter().filter_map(J::as_f64).map(|x| x as f32).collect()),
                    None => {
                        native.and_then(|n| n.chans.iter().find(|x| x.kind == kind && x.target == target && x.bone == bone && x.path == path)).and_then(|src| {
                            let width = if src.times.is_empty() { 0 } else { src.values.len() / src.times.len() };
                            let mut out = Vec::with_capacity(times.len() * width);
                            for t in &times {
                                let k = src.times.iter().position(|x| (x - t).abs() <= 1e-6 * t.abs().max(1.0))?;
                                out.extend_from_slice(&src.values[k * width..(k + 1) * width]);
                            }
                            Some(out)
                        })
                    }
                };
                let Some(values) = values else { continue };
                w.add_anim_channel(h, &ChannelInfo { target_kind: kind, target, bone, path, interpolation: interp, times: &times, values: &values })?;
                rebuilt += 1;
            }
        }
        if rebuilt > 0 {
            wk.t.add(RIG_CAT_READ, RIG_SEV_INFO, "USD_CLIP_LAYOUT_RESTORED", "clip channel layout restored from customLayerData 'bonewrite'");
        }
        return Ok(());
    }
    for n in natives {
        if n.chans.is_empty() {
            continue;
        }
        let h = w.add_animation(&n.name)?;
        for c in &n.chans {
            w.add_anim_channel(
                h,
                &ChannelInfo { target_kind: c.kind, target: c.target, bone: c.bone, path: c.path, interpolation: c.interp, times: &c.times, values: &c.values },
            )?;
        }
    }
    Ok(())
}
