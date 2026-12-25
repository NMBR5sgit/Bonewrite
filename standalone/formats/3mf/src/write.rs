//! IR → 3MF package (3MF Core 1.3 + Materials extension texture2d /
//! texture2dgroup), ADR-0060. The same `build` runs for `validate` and
//! `write`, so what the user is warned about is exactly what gets written.
//!
//! Mapping (the inverse of the importer):
//! * Units and axes: the model unit is `millimeter` (the 3MF default and
//!   what slicers expect), so metres are scaled by 1000; Y-up becomes 3MF's
//!   right-handed Z-up, (x, y, z) → (x, −z, y). Transforms are the row-vector
//!   3×4 matrices of Core §3.3: `M = Pᵀ · L · P` with `P: (x, y, z) → (x, z, −y)`.
//! * Meshes: one `<object>` per IR mesh with triangles (shared by every node
//!   that instances it). Vertices with the same written position are welded
//!   (3MF edges are defined by vertex index, Core §4.1) and unused ones are
//!   not written. A welded mesh that is not closed and consistently oriented
//!   is written as `type="surface"` (Core §4.1 requires manifold meshes for
//!   `model`). Skinned meshes are written in their stored (bind) pose, like
//!   STL and OBJ.
//! * Nodes: a node with a mesh and no child with geometry is a reference to
//!   the mesh object; any other node with geometry below it is a components
//!   object (its mesh first, then its children with their local transforms).
//!   Root nodes are build items. Nodes without geometry below them have no
//!   3MF form.
//! * Materials: every IR material is one `<base>` of one `<basematerials>`
//!   (name, base colour as an sRGB `displaycolor`). A base-colour texture
//!   with PNG/JPEG pixels becomes an `m:texture2d` (wrap → tilestyle, filter)
//!   whose image is stored in the package under `/3D/Textures/`, with one
//!   `m:texture2dgroup` per (mesh, material) holding the corner UVs (v
//!   flipped to 3MF's bottom-left origin, any UV transform baked in).
//! * Model metadata: the well-known names of Core §3.4.1 from the extension
//!   bag key `3mf:metadata` (what the importer stores).
//! * Package: `[Content_Types].xml`, `_rels/.rels` (StartPart),
//!   `3D/3dmodel.model` and `3D/_rels/3dmodel.model.rels` (3D Texture
//!   relationships). Entries are written in a fixed order with a fixed
//!   timestamp: equal scenes give equal bytes. XML parts are deflated,
//!   images stored.
//! * Everything else (skeletons, skins, morphs, animations, normals,
//!   tangents, vertex colours, other texture slots, PBR parameters) is
//!   reported with counts.

use crate::read::{REL_MODEL, REL_TEXTURE};
use crate::xml::{NS_CORE, NS_MATERIAL};
use bw_math::{IDENTITY, Mat4, Trs, mat4_max_abs_diff};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;

pub(crate) struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn add(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue { category, severity, code, message });
    }
    /// `what` with `{n}` replaced, when `n > 0`.
    fn count(&mut self, n: usize, category: u32, severity: u32, code: &'static str, what: &str) {
        if n > 0 {
            self.add(category, severity, code, what.replace("{n}", &n.to_string()));
        }
    }
}

pub(crate) const MODEL_PART: &str = "3D/3dmodel.model";
const NS_CONTENT_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const NS_RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT_RELS: &str = "application/vnd.openxmlformats-package.relationships+xml";
const CT_MODEL: &str = "application/vnd.ms-package.3dmanufacturing-3dmodel+xml";
/// Metres → the model unit (millimetre).
const MM: f32 = 1000.0;
/// Well-known model metadata names (Core §3.4.1, Table 3-1); any other name
/// would need a vendor namespace.
const WELL_KNOWN: [&str; 9] = ["Title", "Designer", "Description", "Copyright", "LicenseTerms", "Rating", "CreationDate", "ModificationDate", "Application"];
/// Resource id of the one `<basematerials>` group.
const BASE_ID: u32 = 1;

/// The written package parts, in archive order.
pub(crate) struct Output<'a> {
    pub model: Vec<u8>,
    pub content_types: Vec<u8>,
    pub rels: Vec<u8>,
    pub model_rels: Option<Vec<u8>>,
    /// (part name without the leading `/`, encoded image bytes).
    pub images: Vec<(String, &'a [u8])>,
}

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r).1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building 3MF");
    let plan: Vec<(&'static str, String)> = plan_issues(&r).into_iter().map(|i| (i.code, i.message)).collect();
    let (out, issues) = build(&r);
    // validate reported the plan; only what differs is added here.
    for i in &issues {
        if !plan.iter().any(|(c, m)| *c == i.code && *m == i.message) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
    }
    let Some(out) = out else { return Err(RIG_ERR_FORMAT) };
    host.checkpoint(0.7, "packing")?;
    let bytes = package(&out).map_err(|e| {
        host.log(2, &format!("3MF package: {e}"));
        RIG_ERR_INTERNAL
    })?;
    host.checkpoint(0.9, "writing")?;
    host.write_file(path, &bytes)?;
    host.progress(1.0, "3MF written");
    Ok(())
}

/// The ZIP container: XML parts deflated, images stored (already
/// compressed), fixed timestamp and permissions.
pub(crate) fn package(out: &Output<'_>) -> Result<Vec<u8>, String> {
    let mut cur = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut cur);
        let base = zip::write::SimpleFileOptions::default().last_modified_time(zip::DateTime::default()).unix_permissions(0o644);
        let xml = base.compression_method(zip::CompressionMethod::Deflated);
        let stored = base.compression_method(zip::CompressionMethod::Stored);
        let mut parts: Vec<(&str, &[u8], zip::write::SimpleFileOptions)> =
            vec![("[Content_Types].xml", &out.content_types, xml), ("_rels/.rels", &out.rels, xml), (MODEL_PART, &out.model, xml)];
        if let Some(r) = &out.model_rels {
            parts.push(("3D/_rels/3dmodel.model.rels", r, xml));
        }
        for (name, data) in &out.images {
            parts.push((name, data, stored));
        }
        for (name, data, opts) in parts {
            zw.start_file(name, opts).map_err(|e| e.to_string())?;
            zw.write_all(data).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
    }
    Ok(cur.into_inner())
}

// ------------------------------------------------------------------ helpers

/// XML-escaped attribute or text value.
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\t' => o.push_str("&#9;"),
            '\n' => o.push_str("&#10;"),
            '\r' => o.push_str("&#13;"),
            c => o.push(c),
        }
    }
    o
}

/// Characters XML 1.0 cannot carry (control characters other than tab, LF
/// and CR; U+FFFE / U+FFFF) become `_`; the result is trimmed and an empty
/// name becomes `fallback`. `changed` counts names that differ.
fn clean(name: &str, fallback: &str, changed: &mut usize) -> String {
    let s: String =
        name.chars().map(|c| if (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{FFFE}' | '\u{FFFF}') { '_' } else { c }).collect();
    let s = s.trim();
    let out = if s.is_empty() { fallback.to_string() } else { s.to_string() };
    if out != name {
        *changed += 1;
    }
    out
}

fn num32(out: &mut String, v: f32, bad: &mut usize) {
    let v = if v.is_finite() {
        v + 0.0
    } else {
        *bad += 1;
        0.0
    };
    let _ = write!(out, "{v}");
}

fn num64(out: &mut String, v: f64, bad: &mut usize) {
    let v = if v.is_finite() {
        v + 0.0
    } else {
        *bad += 1;
        0.0
    };
    let _ = write!(out, "{v}");
}

/// Canonical (metres, Y-up) point → 3MF model coordinates (millimetres, Z-up).
fn to_3mf(p: [f32; 3]) -> [f32; 3] {
    [p[0] * MM, -p[2] * MM, p[1] * MM]
}

/// Canonical column-major local matrix → the 12 row-vector values
/// `m00 m01 m02 m10 … m32` (millimetres, Z-up): `A = Pᵀ · L · P`, the inverse
/// of the importer's `canonical_matrix`.
pub(crate) fn row_matrix(l: &Mat4) -> [f64; 12] {
    let col = |c: usize| [l[c * 4], l[c * 4 + 1], l[c * 4 + 2]];
    // Pᵀ: (x, y, z) → (x, −z, y).
    let pt = |v: [f64; 3]| [v[0], -v[2], v[1]];
    let neg = |v: [f64; 3]| [-v[0], -v[1], -v[2]];
    // A e_c = Pᵀ L (P e_c): P e0 = e0, P e1 = −e2, P e2 = e1.
    let cols = [pt(col(0)), pt(neg(col(2))), pt(col(1))];
    let t = pt([l[12], l[13], l[14]]);
    let mut m = [0.0; 12];
    for (c, v) in cols.iter().enumerate() {
        for r in 0..3 {
            m[c * 3 + r] = v[r];
        }
    }
    for r in 0..3 {
        m[9 + r] = t[r] * f64::from(MM);
    }
    m.map(|x| x + 0.0)
}

/// `transform="…"` for a node's local TRS, or "" for the identity.
fn transform_attr(local: &RigTrs, bad: &mut usize) -> String {
    let l = Trs { t: local.t, r: local.r, s: local.s }.to_mat4();
    if mat4_max_abs_diff(&l, &IDENTITY) == 0.0 {
        return String::new();
    }
    let mut s = String::from(" transform=\"");
    for (i, v) in row_matrix(&l).iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        num64(&mut s, *v, bad);
    }
    s.push('"');
    s
}

/// Linear [0, 1] → 8-bit sRGB (Materials §1.2, forward transfer function).
fn srgb8(c: f32) -> u8 {
    let c = if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 };
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn display_color(c: [f32; 4]) -> String {
    let a = if c[3].is_finite() { (c[3].clamp(0.0, 1.0) * 255.0).round() as u8 } else { 255 };
    format!("#{:02X}{:02X}{:02X}{a:02X}", srgb8(c[0]), srgb8(c[1]), srgb8(c[2]))
}

/// File-name-safe stem of an image name.
fn safe_stem(name: &str) -> String {
    let stem = match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    };
    let stem = stem.rsplit(['/', '\\']).next().unwrap_or(stem);
    let s: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(64).collect();
    if s.is_empty() { "image".into() } else { s }
}

fn tile(w: u32) -> &'static str {
    match w {
        RIG_WRAP_CLAMP_TO_EDGE => "clamp",
        RIG_WRAP_MIRRORED_REPEAT => "mirror",
        _ => "wrap",
    }
}

/// The non-mipmap part of a minification filter.
fn base_filter(f: u32) -> u32 {
    match f {
        RIG_FILTER_NEAREST | RIG_FILTER_NEAREST_MIPMAP_NEAREST | RIG_FILTER_NEAREST_MIPMAP_LINEAR => RIG_FILTER_NEAREST,
        RIG_FILTER_LINEAR | RIG_FILTER_LINEAR_MIPMAP_NEAREST | RIG_FILTER_LINEAR_MIPMAP_LINEAR => RIG_FILTER_LINEAR,
        _ => RIG_FILTER_UNSET,
    }
}

// ------------------------------------------------------------------ build

/// One `m:texture2d` (image part, tile styles, filter).
#[derive(Clone, PartialEq)]
struct Tex2d {
    image: usize,
    tile: [&'static str; 2],
    filter: &'static str,
}

/// What a material contributes to a triangle.
struct Mat {
    /// Index into the texture list, UV set and the baked UV transform
    /// `u' = a·u + b·v + e`, `v' = c·u + d·v + f` (top-left space).
    tex: Option<(usize, u32, Option<[f32; 6]>)>,
}

/// A triangle's property.
#[derive(Clone, Copy, PartialEq)]
enum Prop {
    None,
    Base(u32),
    /// (group index, corner coordinate indices).
    Tex(usize, [u32; 3]),
}

/// One `m:texture2dgroup`: texture index and coordinates (3MF space).
struct Group {
    tex: usize,
    coords: Vec<[f32; 2]>,
}

/// Material → (group index, (original vertex, coordinate bits) → coordinate index).
type GroupOf = BTreeMap<usize, (usize, HashMap<(u32, u64), u32>)>;

struct MeshObj {
    name: String,
    verts: Vec<[f32; 3]>,
    tris: Vec<([u32; 3], Prop)>,
    manifold: bool,
}

/// A build item or component target.
#[derive(Clone, Copy)]
enum Ref {
    Mesh(usize),
    Comp(usize),
}

struct Comp {
    name: String,
    parts: Vec<(Ref, String)>,
}

pub(crate) fn build<'a>(r: &SceneReader<'a>) -> (Option<Output<'a>>, Vec<Issue>) {
    let mut is = Issues::default();
    let mut bad = 0usize;
    let mut renamed = 0usize;
    is.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "3MF_UNITS_WRITTEN", "model unit millimeter (the 3MF default): metres scaled by 1000".into());
    is.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "3MF_AXES_CONVERTED",
        "Y-up converted to 3MF's right-handed Z-up, (x, y, z) -> (x, -z, y), for positions and transforms".into(),
    );

    // Scene-level data 3MF cannot carry.
    let sk = r.skeleton_count();
    if sk > 0 {
        let bones: usize = (0..sk).filter_map(|s| r.skeleton(s)).map(|(_, n)| n).sum();
        is.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, "3MF_SKELETONS_DROPPED", format!("{sk} skeleton(s) with {bones} bone(s) not written: 3MF has no skeleton"));
    }
    if r.animation_count() > 0 {
        let channels: usize = (0..r.animation_count()).filter_map(|i| r.animation(i)).map(|(_, c)| c).sum();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "3MF_ANIMATIONS_DROPPED",
            format!("{} animation clip(s) with {channels} channel(s) not written: 3MF has no animation", r.animation_count()),
        );
    }
    let mut meta: Vec<(String, String)> = Vec::new();
    let mut meta_dropped: BTreeSet<String> = BTreeSet::new();
    let mut other_ext = 0usize;
    for i in 0..r.extension_count() {
        let Some((key, json)) = r.extension(i) else { continue };
        if key != "3mf:metadata" {
            other_ext += 1;
            continue;
        }
        match serde_json::from_str::<Value>(&json) {
            Ok(Value::Object(map)) => {
                for (k, v) in map {
                    match v.as_str() {
                        Some(s) if WELL_KNOWN.contains(&k.as_str()) => meta.push((k, s.to_string())),
                        _ => {
                            meta_dropped.insert(k);
                        }
                    }
                }
            }
            _ => other_ext += 1,
        }
    }
    if !meta.is_empty() {
        let names: Vec<&str> = meta.iter().map(|(k, _)| k.as_str()).collect();
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "3MF_METADATA_WRITTEN",
            format!("model metadata written from the extension bag key 3mf:metadata ({})", names.join(", ")),
        );
    }
    if !meta_dropped.is_empty() {
        let names: Vec<&str> = meta_dropped.iter().map(String::as_str).collect();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "3MF_METADATA_DROPPED",
            format!(
                "3mf:metadata entries that are not well-known names with text values (Core 3.4.1 needs a vendor namespace for others) not written: {}",
                names.join(", ")
            ),
        );
    }
    is.count(
        other_ext,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_EXTENSIONS_DROPPED",
        "{n} extension-bag entr(y/ies) have no 3MF representation; use .bonewrite or glTF to keep them",
    );

    // Materials: base materials, then base-colour textures.
    let mat_count = r.material_count();
    let mut bases: Vec<(String, String)> = Vec::with_capacity(mat_count);
    let mut mats: Vec<Mat> = Vec::with_capacity(mat_count);
    let mut texes: Vec<Tex2d> = Vec::new();
    let mut extras: BTreeSet<&'static str> = BTreeSet::new();
    let (mut other_slots, mut no_pixels, mut bad_format, mut factor, mut baked, mut sampler) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for k in 0..mat_count {
        let m = r.material(k).unwrap_or(MaterialInfo { name: String::new(), base_color: [0.8, 0.8, 0.8, 1.0], metallic: 0.0, roughness: 0.5 });
        let ext = r.material_ext(k).unwrap_or_default();
        bases.push((clean(&m.name, &format!("material_{k}"), &mut renamed), display_color(m.base_color)));
        if m.metallic != 0.0 {
            extras.insert("metallic");
        }
        if m.roughness != 1.0 {
            extras.insert("roughness");
        }
        if ext.emissive_factor != [0.0; 3] {
            extras.insert("emissive");
        }
        if ext.alpha_mode != RIG_ALPHA_OPAQUE {
            extras.insert("alpha mode");
        }
        if ext.double_sided != 0 {
            extras.insert("double-sided");
        }
        for s in [RIG_TEX_METALLIC_ROUGHNESS, RIG_TEX_NORMAL, RIG_TEX_OCCLUSION, RIG_TEX_EMISSIVE] {
            other_slots += usize::from(r.material_texture(k, s).is_some());
        }
        let mut tex = None;
        if let Some(t) = r.material_texture(k, RIG_TEX_BASE_COLOR)
            && let Some(idx) = usize::try_from(t.image).ok()
            && let Some(img) = r.image(idx)
        {
            let mime = match crate::tex::mime_for(&img.name, img.data) {
                "" => img.mime_type.as_str(),
                m => m,
            };
            if img.data.is_empty() {
                no_pixels += 1;
            } else if !matches!(mime, "image/png" | "image/jpeg") {
                bad_format += 1;
            } else {
                let mag = base_filter(t.mag_filter);
                let min = base_filter(t.min_filter);
                if t.min_filter != RIG_FILTER_UNSET && (min != mag || t.min_filter != min) {
                    sampler += 1;
                }
                let filter = match mag {
                    RIG_FILTER_LINEAR => "linear",
                    RIG_FILTER_NEAREST => "nearest",
                    _ => "auto",
                };
                let d = Tex2d { image: idx, tile: [tile(t.wrap_u), tile(t.wrap_v)], filter };
                let ti = match texes.iter().position(|x| *x == d) {
                    Some(i) => i,
                    None => {
                        texes.push(d);
                        texes.len() - 1
                    }
                };
                if m.base_color != [1.0; 4] {
                    factor += 1;
                }
                let xf = (t.has_transform != 0).then(|| {
                    baked += 1;
                    let (c, s) = (t.rotation.cos(), t.rotation.sin());
                    // KHR_texture_transform: uv' = T · R · S · uv.
                    [c * t.scale[0], s * t.scale[1], -s * t.scale[0], c * t.scale[1], t.offset[0], t.offset[1]]
                });
                tex = Some((ti, t.uv_set, xf));
            }
        }
        mats.push(Mat { tex });
    }

    // Meshes.
    let mesh_count = r.mesh_count();
    let mut objs: Vec<Option<MeshObj>> = Vec::with_capacity(mesh_count);
    let mut groups: Vec<Group> = Vec::new();
    let mut need_default = false;
    let (mut empty, mut no_faces, mut trailing, mut bad_tris, mut degenerate, mut bad_sub, mut overlap, mut bad_mat) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut skins, mut morphs, mut normals, mut tangents, mut colored, mut extra_uv, mut no_uvs) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut welded, mut loose, mut non_manifold) = (0usize, 0usize, 0usize);
    for mi in 0..mesh_count {
        let Some(m) = r.mesh(mi) else {
            objs.push(None);
            continue;
        };
        let vc = m.positions.len();
        if vc == 0 {
            empty += 1;
            objs.push(None);
            continue;
        }
        if m.skin_skeleton >= 0 || r.skin(mi).is_some() {
            skins += 1;
        }
        morphs += m.morph_count;
        normals += usize::from(r.vertex_attr(mi, RIG_ATTR_NORMAL, 0).is_some_and(|a| !a.is_empty()));
        tangents += usize::from(r.vertex_attr(mi, RIG_ATTR_TANGENT, 0).is_some_and(|a| !a.is_empty()));
        colored += usize::from(m.color_set_count > 0);

        // Material per triangle from the submeshes.
        let len = m.indices.len();
        trailing += len % 3;
        let tri_count = len / 3;
        let mut tri_mat: Vec<Option<usize>> = vec![None; tri_count];
        let mut taken = vec![false; tri_count];
        for k in 0..m.submesh_count {
            let Some((start, count, mat)) = r.submesh(mi, k) else { continue };
            let (s, c) = (start as usize, count as usize);
            if s % 3 != 0 || c % 3 != 0 || s + c > len {
                bad_sub += 1;
                continue;
            }
            let mat = match usize::try_from(mat) {
                Ok(x) if x < mat_count => Some(x),
                Ok(_) => {
                    bad_mat += 1;
                    None
                }
                Err(_) => None,
            };
            for t in s / 3..(s + c) / 3 {
                if taken[t] {
                    overlap += 1;
                } else {
                    taken[t] = true;
                    tri_mat[t] = mat;
                }
            }
        }

        // Weld by written position, keeping the IR vertex order (a mesh
        // without duplicates or unused vertices keeps its indices).
        let tris_in = m.indices.as_chunks::<3>().0;
        let mut is_used = vec![false; vc];
        for tri in tris_in {
            if tri.iter().all(|&i| (i as usize) < vc) {
                for &i in tri {
                    is_used[i as usize] = true;
                }
            }
        }
        let mut out_of: Vec<u32> = vec![0; vc];
        let mut by_pos: HashMap<[u32; 3], u32> = HashMap::new();
        let mut verts: Vec<[f32; 3]> = Vec::new();
        let mut used = 0usize;
        for (v, &u) in is_used.iter().enumerate() {
            if !u {
                continue;
            }
            used += 1;
            let p = to_3mf(m.positions[v]).map(|x| {
                if x.is_finite() {
                    x + 0.0
                } else {
                    bad += 1;
                    0.0
                }
            });
            out_of[v] = *by_pos.entry(p.map(f32::to_bits)).or_insert_with(|| {
                verts.push(p);
                (verts.len() - 1) as u32
            });
        }
        let mut corners: Vec<([u32; 3], [u32; 3], Option<usize>)> = Vec::with_capacity(tri_count);
        for (t, tri) in tris_in.iter().enumerate() {
            if tri.iter().any(|&i| i as usize >= vc) {
                bad_tris += 1;
                continue;
            }
            let w = tri.map(|i| out_of[i as usize]);
            if w[0] == w[1] || w[1] == w[2] || w[0] == w[2] {
                degenerate += 1;
                continue;
            }
            corners.push((w, *tri, tri_mat[t]));
        }
        welded += used - verts.len();
        loose += vc - used;
        if corners.is_empty() || verts.len() < 3 {
            no_faces += 1;
            objs.push(None);
            continue;
        }

        // Properties: base material, or the texture group of (mesh, material).
        let mut group_of: GroupOf = BTreeMap::new();
        let mut uv_sets_used: BTreeSet<u32> = BTreeSet::new();
        let mut tris: Vec<([u32; 3], Prop)> = Vec::with_capacity(corners.len());
        for (w, orig, mat) in &corners {
            let prop = match mat {
                None => Prop::None,
                Some(k) => match mats[*k].tex {
                    Some((ti, set, xf)) => match r.vertex_attr(mi, RIG_ATTR_UV, set).filter(|a| a.len() == vc * 2 && (set as usize) < m.uv_set_count) {
                        Some(uv) => {
                            uv_sets_used.insert(set);
                            let (gi, seen) = group_of.entry(*k).or_insert_with(|| {
                                groups.push(Group { tex: ti, coords: Vec::new() });
                                (groups.len() - 1, HashMap::new())
                            });
                            let mut p = [0u32; 3];
                            for c in 0..3 {
                                let v = orig[c] as usize;
                                let (u0, v0) = (uv[v * 2], uv[v * 2 + 1]);
                                let (u1, v1) = match xf {
                                    Some([a, b, cc, d, e, f]) => (a * u0 + b * v0 + e, cc * u0 + d * v0 + f),
                                    None => (u0, v0),
                                };
                                // IR is top-left, 3MF bottom-left.
                                let q = [u1 + 0.0, 1.0 - v1 + 0.0];
                                let key = (orig[c], u64::from(q[0].to_bits()) << 32 | u64::from(q[1].to_bits()));
                                let coords = &mut groups[*gi].coords;
                                p[c] = *seen.entry(key).or_insert_with(|| {
                                    coords.push(q);
                                    (coords.len() - 1) as u32
                                });
                            }
                            Prop::Tex(*gi, p)
                        }
                        None => {
                            no_uvs += 1;
                            Prop::Base(*k as u32)
                        }
                    },
                    None => Prop::Base(*k as u32),
                },
            };
            tris.push((*w, prop));
        }
        extra_uv += (0..m.uv_set_count as u32).filter(|s| !uv_sets_used.contains(s)).count();
        let any = tris.iter().any(|(_, p)| *p != Prop::None);
        if any && tris.iter().any(|(_, p)| *p == Prop::None) {
            need_default = true;
        }

        // Closed and consistently oriented: every directed edge once, with its reverse once.
        let mut edges: HashMap<(u32, u32), u32> = HashMap::with_capacity(tris.len() * 3);
        for (w, _) in &tris {
            for c in 0..3 {
                *edges.entry((w[c], w[(c + 1) % 3])).or_default() += 1;
            }
        }
        let manifold = edges.iter().all(|(&(a, b), &n)| n == 1 && edges.get(&(b, a)) == Some(&1));
        non_manifold += usize::from(!manifold);
        let name = clean(&r.mesh_name(mi).unwrap_or_default(), &format!("mesh_{mi}"), &mut renamed);
        objs.push(Some(MeshObj { name, verts, tris, manifold }));
    }
    let default_base = need_default.then(|| {
        bases.push(("default".into(), display_color([0.8, 0.8, 0.8, 1.0])));
        (bases.len() - 1) as u32
    });
    if mat_count > 0 {
        let list: Vec<&str> = extras.iter().copied().collect();
        let tail = if list.is_empty() { String::new() } else { format!("; not written: {}", list.join(", ")) };
        is.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "3MF_MATERIALS_AS_BASE",
            format!("{mat_count} material(s) written as base materials (name and sRGB display colour with alpha){tail}"),
        );
    }
    if default_base.is_some() {
        is.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "3MF_DEFAULT_MATERIAL_ADDED", "a base material 'default' was added for triangles without a material in objects that have material properties (Core 4.1 requires an object default)".into());
    }
    is.count(
        other_slots,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_TEXTURES_DROPPED",
        "{n} metallic-roughness, normal, occlusion or emissive texture(s) not written: 3MF textures are colour only",
    );
    is.count(
        no_pixels,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_IMAGE_DATA_MISSING",
        "{n} base-colour texture(s) reference an image without pixels (its file was missing on import) and are not written; 3MF must contain its textures",
    );
    is.count(
        bad_format,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_TEXTURE_FORMAT_UNSUPPORTED",
        "{n} base-colour texture(s) are neither PNG nor JPEG (Materials 6 allows only those) and are not written",
    );
    is.count(
        factor,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "3MF_TEXTURE_FACTOR_DROPPED",
        "{n} textured material(s) have a base-colour factor other than white: textured triangles show the texture alone",
    );
    is.count(baked, RIG_CAT_CONVERTED, RIG_SEV_LOW, "3MF_UV_TRANSFORM_BAKED", "{n} texture transform(s) baked into the written texture coordinates");
    is.count(
        sampler,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "3MF_SAMPLER_APPROXIMATED",
        "{n} texture(s) with a mipmap or differing minification filter: 3MF has one filter, the magnification filter is written",
    );
    is.count(
        no_uvs,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "3MF_TEXTURE_UVS_MISSING",
        "{n} triangle(s) use a textured material on a mesh without that texture's UV set; written with the base material colour",
    );
    is.count(empty, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "3MF_EMPTY_MESH", "{n} mesh(es) without vertices not written");
    is.count(
        no_faces,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_NO_FACES",
        "{n} mesh(es) without a valid triangle not written (a 3MF mesh needs at least one triangle and three vertices)",
    );
    is.count(trailing, RIG_CAT_DROPPED, RIG_SEV_LOW, "3MF_TRAILING_INDICES", "{n} trailing index(es) not forming a triangle not written");
    is.count(bad_tris, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "3MF_BAD_TRIANGLES", "{n} triangle(s) with an out-of-range vertex index not written");
    is.count(
        degenerate,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "3MF_DEGENERATE_TRIANGLES",
        "{n} triangle(s) with repeated vertices (after welding) not written: Core 4.1.4 requires three distinct vertices",
    );
    is.count(bad_mat, RIG_CAT_WARNING, RIG_SEV_LOW, "3MF_MATERIAL_INDEX_INVALID", "{n} submesh(es) name a material that does not exist; written without one");
    is.count(
        bad_sub,
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "3MF_SUBMESH_INVALID",
        "{n} submesh range(s) are not whole triangles inside the index buffer; their triangles are written without a material",
    );
    is.count(
        overlap,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "3MF_SUBMESH_OVERLAP",
        "{n} triangle(s) lie in several submeshes; written with the first submesh's material",
    );
    is.count(
        skins,
        RIG_CAT_DROPPED,
        RIG_SEV_HIGH,
        "3MF_SKINS_DROPPED",
        "skin weights of {n} mesh(es) not written: 3MF has no skinning; their vertices are written in the stored (bind) pose",
    );
    is.count(morphs, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "3MF_MORPHS_DROPPED", "{n} morph target(s) not written: 3MF has no morph targets");
    is.count(
        normals,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "3MF_NORMALS_DROPPED",
        "normals of {n} mesh(es) not written: 3MF has none, consumers derive them from the triangle winding",
    );
    is.count(tangents, RIG_CAT_DROPPED, RIG_SEV_LOW, "3MF_TANGENTS_DROPPED", "tangents of {n} mesh(es) not written: 3MF has no tangents");
    is.count(colored, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "3MF_COLORS_DROPPED", "vertex colours of {n} mesh(es) not written");
    is.count(
        extra_uv,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "3MF_UV_SETS_DROPPED",
        "{n} UV set(s) not used by a written base-colour texture not written: 3MF keeps texture coordinates only per textured triangle",
    );
    is.count(welded, RIG_CAT_CONVERTED, RIG_SEV_LOW, "3MF_VERTICES_WELDED", "{n} vertex(es) at the same position as another vertex of their mesh merged (3MF meshes share vertices between triangles; attributes are per triangle corner)");
    is.count(loose, RIG_CAT_DROPPED, RIG_SEV_LOW, "3MF_LOOSE_VERTICES_DROPPED", "{n} vertex(es) not used by any written triangle not written");
    is.count(non_manifold, RIG_CAT_WARNING, RIG_SEV_MEDIUM, "3MF_NOT_MANIFOLD", "{n} mesh(es) are not closed, consistently oriented surfaces; written as objects of type surface (Core 4.1 requires manifold meshes for type model), which printers may not fill");

    // Nodes → components objects and build items.
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let n = nodes.len();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (i, nd) in nodes.iter().enumerate() {
        match usize::try_from(nd.parent).ok().filter(|&p| p < n && p != i) {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    let mesh_of = |i: usize| usize::try_from(nodes[i].mesh).ok().filter(|&m| m < mesh_count && objs[m].is_some());
    // Post order from the roots (iterative: node chains can be long).
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for &root in &roots {
        let mut stack = vec![(root, false)];
        while let Some((i, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            if seen[i] {
                continue;
            }
            seen[i] = true;
            stack.push((i, true));
            for &c in children[i].iter().rev() {
                stack.push((c, false));
            }
        }
    }
    let unreachable = seen.iter().filter(|s| !**s).count();
    let mut refs: Vec<Option<Ref>> = vec![None; n];
    let mut comps: Vec<Comp> = Vec::new();
    let mut referenced = vec![false; mesh_count];
    let (mut empty_nodes, mut named_by_mesh, mut split) = (0usize, 0usize, 0usize);
    for &i in &order {
        let mesh = mesh_of(i);
        if let Some(m) = mesh {
            referenced[m] = true;
        }
        let kids: Vec<usize> = children[i].iter().copied().filter(|&c| refs[c].is_some()).collect();
        refs[i] = match (mesh, kids.is_empty()) {
            (None, true) => {
                empty_nodes += 1;
                None
            }
            (Some(m), true) => {
                if objs[m].as_ref().is_some_and(|o| o.name != nodes[i].name) {
                    named_by_mesh += 1;
                }
                Some(Ref::Mesh(m))
            }
            (mesh, false) => {
                let mut parts = Vec::with_capacity(kids.len() + 1);
                if let Some(m) = mesh {
                    split += 1;
                    parts.push((Ref::Mesh(m), String::new()));
                }
                for c in kids {
                    if let Some(rf) = refs[c] {
                        parts.push((rf, transform_attr(&nodes[c].local, &mut bad)));
                    }
                }
                let name = clean(&nodes[i].name, &format!("node_{i}"), &mut renamed);
                comps.push(Comp { name, parts });
                Some(Ref::Comp(comps.len() - 1))
            }
        };
    }
    let mut items: Vec<(Ref, String)> = Vec::new();
    for &root in &roots {
        if let Some(rf) = refs[root] {
            items.push((rf, transform_attr(&nodes[root].local, &mut bad)));
        }
    }
    let mut unplaced = 0usize;
    for (m, o) in objs.iter().enumerate() {
        if o.is_some() && !referenced[m] {
            unplaced += 1;
            items.push((Ref::Mesh(m), String::new()));
        }
    }
    is.count(
        empty_nodes,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "3MF_EMPTY_NODES_DROPPED",
        "{n} node(s) with no mesh at or below them not written: a 3MF object needs geometry",
    );
    is.count(
        named_by_mesh,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "3MF_NODE_NAMES_DROPPED",
        "{n} mesh node(s) without children are written as a reference to their mesh object, which carries the mesh's name, not the node's",
    );
    is.count(
        split,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "3MF_MESH_NODES_SPLIT",
        "{n} node(s) with both a mesh and children written as a components object whose first component is the mesh (re-imported as a child node)",
    );
    is.count(
        unplaced,
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "3MF_MESH_WITHOUT_NODE",
        "{n} mesh(es) not used by any node written as build items without a transform",
    );
    is.count(
        unreachable,
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "3MF_NODES_UNREACHABLE",
        "{n} node(s) are in a parent cycle and not reachable from a root; not written",
    );
    is.count(
        renamed,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "3MF_NAMES_SANITIZED",
        "{n} name(s) had characters XML cannot carry replaced, or were empty and got a generated name",
    );

    if items.is_empty() {
        is.count(
            bad,
            RIG_CAT_APPROXIMATED,
            RIG_SEV_HIGH,
            "3MF_NON_FINITE_VALUES",
            "{n} non-finite value(s) (NaN or infinity) cannot be written and were replaced by 0",
        );
        is.add(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "3MF_NO_GEOMETRY",
            "the scene has no mesh with a valid triangle; a 3MF document without a build item is not written".into(),
        );
        return (None, is.0);
    }

    // Resource ids in document order: base materials, textures, groups, mesh objects, components objects.
    let tex_used: BTreeSet<usize> = groups.iter().map(|g| g.tex).collect();
    let bases_written = objs.iter().flatten().any(|o| o.tris.iter().any(|(_, p)| matches!(p, Prop::Base(_)))) || default_base.is_some();
    let mut next = if bases_written { BASE_ID + 1 } else { BASE_ID };
    let mut tex_id: BTreeMap<usize, u32> = BTreeMap::new();
    for &t in &tex_used {
        tex_id.insert(t, next);
        next += 1;
    }
    let group_ids: Vec<u32> = (0..groups.len() as u32).map(|g| next + g).collect();
    next += groups.len() as u32;
    let mut mesh_id: Vec<u32> = vec![0; mesh_count];
    for (m, o) in objs.iter().enumerate() {
        if o.is_some() {
            mesh_id[m] = next;
            next += 1;
        }
    }
    let comp_id: Vec<u32> = (0..comps.len() as u32).map(|c| next + c).collect();
    let id_of = |rf: Ref| match rf {
        Ref::Mesh(m) => mesh_id[m],
        Ref::Comp(c) => comp_id[c],
    };

    // Image parts, one per image, in texture order.
    let mut image_part: BTreeMap<usize, String> = BTreeMap::new();
    let mut images: Vec<(String, &'a [u8])> = Vec::new();
    let (mut png, mut jpg) = (false, false);
    for &t in &tex_used {
        let idx = texes[t].image;
        if image_part.contains_key(&idx) {
            continue;
        }
        let Some(img) = r.image(idx) else { continue };
        let jpeg = crate::tex::mime_for(&img.name, img.data) == "image/jpeg"
            || (crate::tex::mime_for(&img.name, img.data).is_empty() && img.mime_type == "image/jpeg");
        let part = format!("3D/Textures/{idx}_{}.{}", safe_stem(&img.name), if jpeg { "jpg" } else { "png" });
        if jpeg {
            jpg = true;
        } else {
            png = true;
        }
        image_part.insert(idx, part.clone());
        images.push((part, img.data));
    }
    let image_total = r.image_count();
    is.count(
        images.len(),
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "3MF_TEXTURES_WRITTEN",
        "{n} texture image(s) stored in the package under /3D/Textures/ as base-colour texture2d resources",
    );
    if image_total > images.len() {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "3MF_IMAGES_DROPPED",
            format!(
                "{} of {image_total} image(s) not written: not used by a base-colour texture on a written triangle, or without PNG/JPEG pixels",
                image_total - images.len()
            ),
        );
    }

    // The model part.
    let mut x = String::with_capacity(1 << 16);
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = write!(x, "<model unit=\"millimeter\" xmlns=\"{NS_CORE}\"");
    if !groups.is_empty() {
        let _ = write!(x, " xmlns:m=\"{NS_MATERIAL}\"");
    }
    x.push_str(">\n");
    for (k, v) in &meta {
        let _ = writeln!(x, " <metadata name=\"{k}\">{}</metadata>", esc(v));
    }
    x.push_str(" <resources>\n");
    if bases_written {
        let _ = writeln!(x, "  <basematerials id=\"{BASE_ID}\">");
        for (name, color) in &bases {
            let _ = writeln!(x, "   <base name=\"{}\" displaycolor=\"{color}\"/>", esc(name));
        }
        x.push_str("  </basematerials>\n");
    }
    for (&t, &id) in &tex_id {
        let d = &texes[t];
        let part = &image_part[&d.image];
        let ct = if part.ends_with(".jpg") { "image/jpeg" } else { "image/png" };
        let _ = writeln!(
            x,
            "  <m:texture2d id=\"{id}\" path=\"/{}\" contenttype=\"{ct}\" tilestyleu=\"{}\" tilestylev=\"{}\" filter=\"{}\"/>",
            esc(part),
            d.tile[0],
            d.tile[1],
            d.filter
        );
    }
    for (g, grp) in groups.iter().enumerate() {
        let _ = writeln!(x, "  <m:texture2dgroup id=\"{}\" texid=\"{}\">", group_ids[g], tex_id[&grp.tex]);
        for c in &grp.coords {
            x.push_str("   <m:tex2coord u=\"");
            num32(&mut x, c[0], &mut bad);
            x.push_str("\" v=\"");
            num32(&mut x, c[1], &mut bad);
            x.push_str("\"/>\n");
        }
        x.push_str("  </m:texture2dgroup>\n");
    }
    let prop_of = |p: &Prop| -> Option<(u32, [u32; 3], bool)> {
        match *p {
            Prop::None => default_base.map(|d| (BASE_ID, [d; 3], false)),
            Prop::Base(b) => Some((BASE_ID, [b; 3], false)),
            Prop::Tex(g, c) => Some((group_ids[g], c, true)),
        }
    };
    for (m, o) in objs.iter().enumerate() {
        let Some(o) = o else { continue };
        let _ = write!(x, "  <object id=\"{}\" type=\"{}\" name=\"{}\"", mesh_id[m], if o.manifold { "model" } else { "surface" }, esc(&o.name));
        let first = o.tris[0].1;
        let uniform = o.tris.iter().all(|(_, p)| *p == first);
        let any = o.tris.iter().any(|(_, p)| *p != Prop::None);
        if any && let Some((pid, c, _)) = prop_of(&first) {
            let _ = write!(x, " pid=\"{pid}\" pindex=\"{}\"", c[0]);
        }
        x.push_str(">\n   <mesh>\n    <vertices>\n");
        for v in &o.verts {
            x.push_str("     <vertex x=\"");
            num32(&mut x, v[0], &mut bad);
            x.push_str("\" y=\"");
            num32(&mut x, v[1], &mut bad);
            x.push_str("\" z=\"");
            num32(&mut x, v[2], &mut bad);
            x.push_str("\"/>\n");
        }
        x.push_str("    </vertices>\n    <triangles>\n");
        for (w, p) in &o.tris {
            let _ = write!(x, "     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"", w[0], w[1], w[2]);
            if any
                && !(uniform && matches!(p, Prop::Base(_)))
                && let Some((pid, c, gradient)) = prop_of(p)
            {
                if gradient {
                    let _ = write!(x, " pid=\"{pid}\" p1=\"{}\" p2=\"{}\" p3=\"{}\"", c[0], c[1], c[2]);
                } else {
                    let _ = write!(x, " pid=\"{pid}\" p1=\"{}\"", c[0]);
                }
            }
            x.push_str("/>\n");
        }
        x.push_str("    </triangles>\n   </mesh>\n  </object>\n");
    }
    for (c, comp) in comps.iter().enumerate() {
        let _ = writeln!(x, "  <object id=\"{}\" name=\"{}\">\n   <components>", comp_id[c], esc(&comp.name));
        for (rf, tr) in &comp.parts {
            let _ = writeln!(x, "    <component objectid=\"{}\"{tr}/>", id_of(*rf));
        }
        x.push_str("   </components>\n  </object>\n");
    }
    x.push_str(" </resources>\n <build>\n");
    for (rf, tr) in &items {
        let _ = writeln!(x, "  <item objectid=\"{}\"{tr}/>", id_of(*rf));
    }
    x.push_str(" </build>\n</model>\n");
    is.count(
        bad,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_HIGH,
        "3MF_NON_FINITE_VALUES",
        "{n} non-finite value(s) (NaN or infinity) cannot be written and were replaced by 0",
    );

    // OPC parts.
    let mut ct = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Types xmlns=\"{NS_CONTENT_TYPES}\">\n <Default Extension=\"rels\" ContentType=\"{CT_RELS}\"/>\n <Default Extension=\"model\" ContentType=\"{CT_MODEL}\"/>\n"
    );
    if png {
        ct.push_str(" <Default Extension=\"png\" ContentType=\"image/png\"/>\n");
    }
    if jpg {
        ct.push_str(" <Default Extension=\"jpg\" ContentType=\"image/jpeg\"/>\n");
    }
    ct.push_str("</Types>\n");
    let rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Relationships xmlns=\"{NS_RELATIONSHIPS}\">\n <Relationship Target=\"/{MODEL_PART}\" Id=\"rel0\" Type=\"{REL_MODEL}\"/>\n</Relationships>\n"
    );
    let model_rels = (!images.is_empty()).then(|| {
        let mut s = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Relationships xmlns=\"{NS_RELATIONSHIPS}\">\n");
        for (k, (part, _)) in images.iter().enumerate() {
            let _ = writeln!(s, " <Relationship Target=\"/{}\" Id=\"rel{}\" Type=\"{REL_TEXTURE}\"/>", esc(part), k + 1);
        }
        s.push_str("</Relationships>\n");
        s.into_bytes()
    });
    (Some(Output { model: x.into_bytes(), content_types: ct.into_bytes(), rels: rels.into_bytes(), model_rels, images }), is.0)
}

#[cfg(test)]
mod unit {
    use super::*;
    use crate::read::canonical_matrix;

    #[test]
    fn row_matrix_inverts_the_importer() {
        let trs = Trs { t: [0.1, -0.25, 3.0], r: bw_math::quat_normalize([0.2, -0.4, 0.1, 0.9]).unwrap(), s: [1.0, 2.0, -0.5] };
        let l = trs.to_mat4();
        let back = canonical_matrix(&row_matrix(&l), 1e-3);
        assert!(mat4_max_abs_diff(&l, &back) < 1e-12, "{l:?} {back:?}");
        // Points: to_3mf then the importer's to_canonical is the identity.
        let p = [0.5f32, -0.125, 2.0];
        let q = crate::model::to_canonical(to_3mf(p).map(f64::from), 1e-3);
        assert!(q.iter().zip(p).all(|(a, b)| (a - f64::from(b)).abs() < 1e-9), "{q:?}");
        assert_eq!(row_matrix(&IDENTITY)[..9], [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn colours_names_and_escapes() {
        assert_eq!(display_color([1.0, 0.0, 0.5, 1.0]), "#FF00BCFF");
        assert_eq!(display_color([0.0, 0.0, 0.0, 0.5]), "#00000080");
        assert_eq!(srgb8(f32::NAN), 0);
        let mut n = 0;
        assert_eq!(clean("a\u{1}b", "x", &mut n), "a_b");
        assert_eq!(clean("  ", "x", &mut n), "x");
        assert_eq!(clean("ok", "x", &mut n), "ok");
        assert_eq!(n, 2);
        assert_eq!(esc("a<b & \"c\"\n"), "a&lt;b &amp; &quot;c&quot;&#10;");
        assert_eq!(safe_stem("dir/My Tex.v2.png"), "My_Tex_v2");
        assert_eq!(safe_stem(""), "image");
    }
}
