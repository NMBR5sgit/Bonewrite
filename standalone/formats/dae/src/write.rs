//! IR → COLLADA 1.4.1 (`.dae`) with an in-house deterministic writer
//! (ADR-0060). The same [`build`] runs for `validate` and `write`, so what
//! the user is warned about is exactly what gets written.
//!
//! The document is in the canonical space (`<unit meter="1">`, `Y_UP`):
//! no conversion. Element names and content models follow the COLLADA
//! 1.4.1 schema (`collada_schema_1_4_1.xsd`). Names are sanitised to
//! `xs:NCName` and ids made unique (`DAE_NAMES_SANITIZED`). Output is
//! byte-for-byte deterministic: libraries in a fixed order, scene order
//! everywhere, numbers in Rust's shortest round-trip form with `-0`
//! normalised to `0`, and `<created>`/`<modified>` taken from the source
//! `dae:asset` entry or the fixed [`FIXED_TIME`].
//!
//! Every structural change the Bonewrite importer will show on re-import
//! (vertex order, skeleton grouping and names, bone order, derived bone
//! lengths, bind poses rebuilt from inverse bind matrices) is predicted
//! here and reported, so nothing is lost silently.

use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul, quat_normalize, quat_slerp};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

pub(crate) struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

/// `<authoring_tool>` of every written document.
pub const GENERATOR: &str = concat!("Bonewrite COLLADA exporter ", env!("CARGO_PKG_VERSION"));

/// `<created>`/`<modified>` when the source has no `dae:asset` time stamps.
pub const FIXED_TIME: &str = "1970-01-01T00:00:00Z";

/// Matrices that differ by less than this (relative) are the same pose.
const POSE_TOL: f64 = 1e-6;

/// The written document and the texture files written next to it.
pub(crate) struct Output<'a> {
    pub dae: Vec<u8>,
    /// (file name, encoded bytes)
    pub files: Vec<(String, &'a [u8])>,
}

#[derive(Default)]
struct Issues(Vec<Issue>);

impl Issues {
    fn add(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.0.push(Issue { category, severity, code, message });
    }
    /// Add `what` (with `{n}` replaced) when `n > 0`.
    fn count(&mut self, n: usize, category: u32, severity: u32, code: &'static str, what: &str) {
        if n > 0 {
            self.add(category, severity, code, what.replace("{n}", &n.to_string()));
        }
    }
}

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, "x").1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building COLLADA");
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let plan: BTreeSet<(&str, String)> = plan_issues(&r).into_iter().map(|i| (i.code, i.message)).collect();
    let (out, issues) = build(&r, stem);
    for i in &issues {
        if !plan.contains(&(i.code, i.message.clone())) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
    }
    host.checkpoint(0.8, "writing")?;
    // Textures first, so a failure never leaves a document naming a missing file.
    let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
    for (file, data) in &out.files {
        host.write_file(&format!("{dir}{file}"), data)?;
    }
    host.write_file(path, &out.dae)?;
    host.progress(1.0, "COLLADA written");
    Ok(())
}

// ------------------------------------------------------------------ names, numbers, XML

/// `s` as an `xs:NCName`: characters outside letters, digits, `_`, `-`
/// and `.` become `_`; a leading digit, `-` or `.` gets a `_` prefix; an
/// empty name becomes `fallback`.
pub(crate) fn ncname(s: &str, fallback: &str) -> String {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') || (!c.is_ascii() && c.is_alphanumeric());
    let mut out: String = s.chars().map(|c| if ok(c) { c } else { '_' }).collect();
    if out.is_empty() {
        out = fallback.to_string();
    }
    if out.chars().next().is_some_and(|c| !(c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && c.is_alphabetic()))) {
        out.insert(0, '_');
    }
    out
}

/// Document-unique ids (`xs:ID`).
#[derive(Default)]
struct Ids(BTreeSet<String>);

impl Ids {
    fn take(&mut self, base: &str) -> String {
        if self.0.insert(base.to_string()) {
            return base.to_string();
        }
        let mut k = 1usize;
        loop {
            let c = format!("{base}-{k}");
            if self.0.insert(c.clone()) {
                return c;
            }
            k += 1;
        }
    }
}

/// Number formatting; non-finite values are written as 0 and counted.
#[derive(Default)]
struct Fmt {
    bad: usize,
}

impl Fmt {
    fn f32(&mut self, out: &mut String, v: f32) {
        let v = if v.is_finite() {
            v + 0.0
        } else {
            self.bad += 1;
            0.0
        };
        let _ = write!(out, "{v}");
    }
    fn f64(&mut self, out: &mut String, v: f64) {
        let v = if v.is_finite() {
            v + 0.0
        } else {
            self.bad += 1;
            0.0
        };
        let _ = write!(out, "{v}");
    }
    fn list32(&mut self, vals: impl IntoIterator<Item = f32>) -> (String, usize) {
        let mut s = String::new();
        let mut n = 0usize;
        for v in vals {
            if n > 0 {
                s.push(' ');
            }
            self.f32(&mut s, v);
            n += 1;
        }
        (s, n)
    }
    fn list64(&mut self, vals: impl IntoIterator<Item = f64>) -> (String, usize) {
        let mut s = String::new();
        let mut n = 0usize;
        for v in vals {
            if n > 0 {
                s.push(' ');
            }
            self.f64(&mut s, v);
            n += 1;
        }
        (s, n)
    }
    /// A column-major matrix in COLLADA's row-major order.
    fn mat(&mut self, m: &Mat4) -> String {
        self.list64((0..16).map(|i| m[(i % 4) * 4 + i / 4])).0
    }
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

/// A relative path as an `xs:anyURI` (bytes outside the unreserved set
/// and `/` percent-encoded).
fn uri_path(p: &str) -> String {
    let mut o = String::new();
    for b in p.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            o.push(b as char);
        } else {
            let _ = write!(o, "%{b:02X}");
        }
    }
    o
}

/// `<source>` with a `<float_array>` of `n` values and an accessor.
fn float_source(out: &mut String, id: &str, (vals, n): &(String, usize), stride: usize, params: &[(&str, &str)]) {
    let _ = write!(
        out,
        "<source id=\"{id}\"><float_array id=\"{id}-array\" count=\"{n}\">{vals}</float_array><technique_common><accessor source=\"#{id}-array\" count=\"{}\" stride=\"{stride}\">",
        n / stride.max(1)
    );
    for (name, ty) in params {
        let _ = write!(out, "<param name=\"{name}\" type=\"{ty}\"/>");
    }
    out.push_str("</accessor></technique_common></source>\n");
}

/// `<source>` with a `<Name_array>` or `<IDREF_array>`.
fn name_source(out: &mut String, id: &str, kind: &str, names: &[String], param: &str, ty: &str) {
    let n = names.len();
    let _ = writeln!(
        out,
        "<source id=\"{id}\"><{kind} id=\"{id}-array\" count=\"{n}\">{}</{kind}><technique_common><accessor source=\"#{id}-array\" count=\"{n}\" stride=\"1\"><param name=\"{param}\" type=\"{ty}\"/></accessor></technique_common></source>",
        names.join(" ")
    );
}

fn trs_mat(t: &RigTrs) -> Mat4 {
    Trs { t: t.t, r: t.r, s: t.s }.to_mat4()
}

fn rel_diff(a: &Mat4, b: &Mat4) -> f64 {
    mat4_max_abs_diff(a, b) / a.iter().map(|v| v.abs()).fold(1.0, f64::max)
}

/// World matrices of a topologically ordered bone list.
fn bone_worlds(bones: &[BoneInfo], bind: bool) -> Vec<Mat4> {
    let mut out: Vec<Mat4> = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let l = trs_mat(if bind { &b.bind_local } else { &b.rest_local });
        let w = match parent_of(bones, i) {
            Some(p) => mat4_mul(&out[p], &l),
            None => l,
        };
        out.push(w);
    }
    out
}

/// A bone's parent when it is a valid earlier bone.
fn parent_of(bones: &[BoneInfo], i: usize) -> Option<usize> {
    usize::try_from(bones[i].parent_index).ok().filter(|&p| p < i)
}

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for i in 0..n {
        let mut chain = vec![i];
        while let Some(&c) = chain.last() {
            match usize::try_from(nodes[c].parent).ok().filter(|&p| p < n && world[p].is_none() && chain.len() <= n) {
                Some(p) if !chain.contains(&p) => chain.push(p),
                _ => break,
            }
        }
        for &c in chain.iter().rev() {
            if world[c].is_none() {
                let l = trs_mat(&nodes[c].local);
                let pw = usize::try_from(nodes[c].parent).ok().filter(|&p| p < n && p != c).and_then(|p| world[p]);
                world[c] = Some(pw.map_or(l, |p| mat4_mul(&p, &l)));
            }
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

/// `true` for an `xs:dateTime`-shaped value (`YYYY-MM-DDThh:mm:ss...`).
fn date_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 19
        && b.len() <= 40
        && b.iter().enumerate().all(|(i, &c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T',
            13 | 16 => c == b':',
            0..19 => c.is_ascii_digit(),
            _ => c.is_ascii_digit() || matches!(c, b'.' | b'Z' | b'+' | b'-' | b':'),
        })
}

fn file_ext(mime: &str, data: &[u8]) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/x-tga" => "tga",
        "image/tiff" => "tif",
        _ => match crate::tex::mime_for("", data) {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            _ => "bin",
        },
    }
}

/// A file-name-safe image name: an image extension is dropped, anything
/// outside `[A-Za-z0-9_-]` becomes `_`, at most 40 characters.
fn file_stem(name: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = match file.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !crate::tex::mime_for(&format!("x.{e}"), &[]).is_empty() => s,
        _ => file,
    };
    let s: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(40).collect();
    if s.is_empty() { "image".into() } else { s }
}

// ------------------------------------------------------------------ animation sampling

fn path_width(path: u32) -> Option<usize> {
    match path {
        RIG_ANIM_PATH_TRANSLATION | RIG_ANIM_PATH_SCALE => Some(3),
        RIG_ANIM_PATH_ROTATION => Some(4),
        _ => None,
    }
}

/// Keys strictly increasing and finite, and the value count matching.
fn channel_ok(ch: &ChannelInfo, width: usize) -> bool {
    let groups = if ch.interpolation == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 };
    !ch.times.is_empty()
        && width > 0
        && ch.times.iter().all(|t| t.is_finite())
        && ch.times.windows(2).all(|w| w[0] < w[1])
        && ch.values.len() == ch.times.len() * groups * width
}

/// The channel's value at `t` (glTF sampler semantics: step, linear with
/// slerp for rotations, cubic Hermite spline; clamped outside the keys).
fn sample(ch: &ChannelInfo, width: usize, rot: bool, t: f32) -> Vec<f64> {
    let n = ch.times.len();
    let cubic = ch.interpolation == RIG_INTERP_CUBIC_SPLINE;
    let g = if cubic { 3 } else { 1 };
    let part = |k: usize, p: usize| -> Vec<f64> {
        let o = (k * g + p) * width;
        ch.values[o..o + width].iter().map(|&v| f64::from(v)).collect()
    };
    let val = |k: usize| part(k, usize::from(cubic));
    if t <= ch.times[0] {
        return val(0);
    }
    if t >= ch.times[n - 1] {
        return val(n - 1);
    }
    let i = ch.times.partition_point(|&x| x <= t) - 1;
    if ch.times[i] == t {
        return val(i);
    }
    let (t0, t1) = (f64::from(ch.times[i]), f64::from(ch.times[i + 1]));
    let s = (f64::from(t) - t0) / (t1 - t0);
    let (a, b) = (val(i), val(i + 1));
    let mut v: Vec<f64> = match ch.interpolation {
        RIG_INTERP_STEP => return a,
        RIG_INTERP_CUBIC_SPLINE => {
            let d = t1 - t0;
            let (out0, in1) = (part(i, 2), part(i + 1, 0));
            let (s2, s3) = (s * s, s * s * s);
            (0..width)
                .map(|c| (2.0 * s3 - 3.0 * s2 + 1.0) * a[c] + (s3 - 2.0 * s2 + s) * d * out0[c] + (-2.0 * s3 + 3.0 * s2) * b[c] + (s3 - s2) * d * in1[c])
                .collect()
        }
        _ if rot => quat_slerp([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]], s).to_vec(),
        _ => (0..width).map(|c| a[c] + (b[c] - a[c]) * s).collect(),
    };
    if rot && let Some(q) = quat_normalize([v[0], v[1], v[2], v[3]]) {
        v = q.to_vec();
    }
    v
}

/// Sorted union of key times.
fn union_times<'t>(sets: impl IntoIterator<Item = &'t [f32]>) -> Vec<f32> {
    let mut all: Vec<f32> = sets.into_iter().flatten().copied().collect();
    all.sort_by(f32::total_cmp);
    all.dedup();
    all
}

// ------------------------------------------------------------------ meshes

/// One mesh as written.
struct MeshW<'a> {
    gid: String,
    name: String,
    vc: usize,
    /// IR vertex → `<vertices>` position index.
    posmap: Vec<u32>,
    /// Position representatives: the first IR vertex of each position.
    pos_rep: Vec<usize>,
    positions: &'a [[f32; 3]],
    normals: Option<&'a [f32]>,
    uvs: Vec<&'a [f32]>,
    colors: Vec<&'a [f32]>,
    /// Triangles per material (`None` = no material), in submesh order.
    groups: Vec<(Option<usize>, Vec<[u32; 3]>)>,
    /// (skeleton index, skin, inverse bind matrices in bone order)
    skin: Option<(usize, SkinInfo<'a>, Vec<Mat4>)>,
    /// Influence offset of each IR vertex in the skin arrays.
    infl_at: Vec<usize>,
    morphs: Vec<MorphInfo<'a>>,
    /// Controller ids (set when written).
    morph_id: Option<String>,
    skin_id: Option<String>,
    weights_array: Option<String>,
}

impl MeshW<'_> {
    /// Attributes indexed per IR vertex at offset 1.
    fn per_corner(&self) -> bool {
        self.normals.is_some() || !self.uvs.is_empty() || !self.colors.is_empty()
    }
}

/// `<p>` of the triangles: `pos v` per corner with per-corner attributes,
/// else the position index only.
fn p_text(tris: &[[u32; 3]], posmap: &[u32], per_corner: bool) -> String {
    let mut s = String::with_capacity(tris.len() * 18);
    for (k, t) in tris.iter().enumerate() {
        for (c, &v) in t.iter().enumerate() {
            if k > 0 || c > 0 {
                s.push(' ');
            }
            let pi = posmap[v as usize];
            if per_corner {
                let _ = write!(s, "{pi} {v}");
            } else {
                let _ = write!(s, "{pi}");
            }
        }
    }
    s
}

// ------------------------------------------------------------------ materials

/// A texture written into an effect.
struct TexUse {
    /// Effect parameter sid prefix (`diffuse`, `emission`, `bump`).
    slot: &'static str,
    image_id: String,
    desc: RigTextureDesc,
}

fn wrap_name(w: u32) -> &'static str {
    match w {
        RIG_WRAP_CLAMP_TO_EDGE => "CLAMP",
        RIG_WRAP_MIRRORED_REPEAT => "MIRROR",
        _ => "WRAP",
    }
}

fn filter_name(f: u32) -> Option<&'static str> {
    Some(match f {
        RIG_FILTER_NEAREST => "NEAREST",
        RIG_FILTER_LINEAR => "LINEAR",
        RIG_FILTER_NEAREST_MIPMAP_NEAREST => "NEAREST_MIPMAP_NEAREST",
        RIG_FILTER_LINEAR_MIPMAP_NEAREST => "LINEAR_MIPMAP_NEAREST",
        RIG_FILTER_NEAREST_MIPMAP_LINEAR => "NEAREST_MIPMAP_LINEAR",
        RIG_FILTER_LINEAR_MIPMAP_LINEAR => "LINEAR_MIPMAP_LINEAR",
        _ => return None,
    })
}

/// A colour/float slot value kept in `dae:material:*` (color or float only).
fn bag_slot(fm: &mut Fmt, v: &Value) -> Option<String> {
    if let Some(c) = v.get("color").and_then(Value::as_array) {
        let vals: Vec<f64> = c.iter().filter_map(Value::as_f64).collect();
        if vals.len() == 4 {
            return Some(format!("<color>{}</color>", fm.list64(vals).0));
        }
    }
    let f = v.get("float").and_then(Value::as_f64)?;
    let mut s = String::from("<float>");
    fm.f64(&mut s, f);
    s.push_str("</float>");
    Some(s)
}

fn luminance(c: &[f64]) -> f64 {
    0.212671 * c[0] + 0.715160 * c[1] + 0.072169 * c[2]
}

/// The opacity the importer derives from `<transparent>`/`<transparency>`
/// kept in the bag (COLLADA 1.4.1 "Determining Transparency").
fn bag_opacity(params: &serde_json::Map<String, Value>) -> Option<f64> {
    let tr = params.get("transparent")?;
    let tc: Vec<f64> = tr.get("color")?.as_array()?.iter().filter_map(Value::as_f64).collect();
    if tc.len() != 4 {
        return None;
    }
    let tf = params.get("transparency").and_then(|v| v.get("float")).and_then(Value::as_f64).unwrap_or(1.0);
    let o = match tr.get("opaque").and_then(Value::as_str).unwrap_or("A_ONE") {
        "RGB_ZERO" => 1.0 - tf * luminance(&tc),
        "A_ZERO" => 1.0 - tc[3] * tf,
        "RGB_ONE" => luminance(&tc) * tf,
        _ => tc[3] * tf,
    };
    Some(o.clamp(0.0, 1.0))
}

#[derive(Default)]
struct MatStats {
    pbr: usize,
    tex_dropped: usize,
    uv_transform: usize,
    extras: BTreeSet<&'static str>,
    extras_materials: usize,
    no_pixels: usize,
    kept_refs: usize,
}

// ------------------------------------------------------------------ build

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TKey {
    Bone(usize, usize),
    Node(usize),
    Morph(usize),
}

pub(crate) fn build<'a>(r: &SceneReader<'a>, stem: &str) -> (Output<'a>, Vec<Issue>) {
    let mut is = Issues::default();
    let mut fm = Fmt::default();
    let mut ids = Ids::default();
    let mut renamed = 0usize;
    let mut nm = |s: &str, fallback: &str| -> String {
        let n = ncname(s, fallback);
        if n != s {
            renamed += 1;
        }
        n
    };

    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let mesh_count = r.mesh_count();
    let mat_count = r.material_count();
    let skels: Vec<(String, Vec<BoneInfo>)> = (0..r.skeleton_count())
        .map(|s| {
            let (n, c) = r.skeleton(s).unwrap_or_default();
            (n, (0..c).filter_map(|b| r.bone(s, b)).collect())
        })
        .collect();
    let exts: Vec<(String, String)> = (0..r.extension_count()).filter_map(|i| r.extension(i)).collect();
    let bag = |k: &str| exts.iter().find(|e| e.0 == k).and_then(|e| serde_json::from_str::<Value>(&e.1).ok());

    is.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "DAE_ASSET_REGENERATED",
        "written as COLLADA 1.4.1 in Y-up metres; importers record the written <asset> (Bonewrite: dae:asset) and the effect parameters (dae:material:*) anew"
            .into(),
    );
    let consumed = |k: &str| -> bool {
        k == "dae:asset"
            || k.strip_prefix("dae:material:").and_then(|i| i.parse::<usize>().ok()).is_some_and(|i| i < mat_count)
            || k.strip_prefix("dae:node:").and_then(|x| x.strip_suffix(":matrix")).and_then(|i| i.parse::<usize>().ok()).is_some_and(|i| i < nodes.len())
    };
    is.count(
        exts.iter().filter(|e| !consumed(&e.0)).count(),
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_EXTENSIONS_DROPPED",
        "{n} extension-bag entr(y/ies) have no COLLADA representation; use .bonewrite or glTF to keep them",
    );

    // ---- asset
    let asset = bag("dae:asset");
    let stamp = |k: &str| asset.as_ref().and_then(|a| a.get(k)).and_then(Value::as_str).filter(|s| date_ok(s)).unwrap_or(FIXED_TIME).to_string();
    let mut doc = String::new();
    doc.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<COLLADA xmlns=\"http://www.collada.org/2005/11/COLLADASchema\" version=\"1.4.1\">\n");
    let _ = writeln!(
        doc,
        "<asset><contributor><authoring_tool>{}</authoring_tool></contributor><created>{}</created><modified>{}</modified><unit name=\"meter\" meter=\"1\"/><up_axis>Y_UP</up_axis></asset>",
        esc(GENERATOR),
        stamp("created"),
        stamp("modified")
    );

    // ---- images and materials
    let mut images_xml = String::new();
    let mut image_ids: BTreeMap<usize, Option<String>> = BTreeMap::new();
    let mut files: Vec<(String, &'a [u8])> = Vec::new();
    let mut ms = MatStats::default();
    let mut effects_xml = String::new();
    let mut materials_xml = String::new();
    let mut mat_ids: Vec<String> = Vec::with_capacity(mat_count);
    // UV sets each material's textures read.
    let mut mat_sets: Vec<BTreeSet<u32>> = Vec::with_capacity(mat_count);
    for k in 0..mat_count {
        let m = r.material(k).unwrap_or(MaterialInfo { name: String::new(), base_color: [1.0; 4], metallic: 0.0, roughness: 1.0 });
        let ext = r.material_ext(k).unwrap_or_default();
        let name = nm(&m.name, &format!("material_{k}"));
        let mid = ids.take(&name);
        let mbag = bag(&format!("dae:material:{k}"));
        let params = mbag.as_ref().and_then(|b| b.get("params")).and_then(Value::as_object).cloned().unwrap_or_default();
        let eid = match mbag.as_ref().and_then(|b| b.get("effect")).and_then(Value::as_str).filter(|e| !e.is_empty() && ncname(e, "") == *e) {
            Some(e) => ids.take(e),
            None => ids.take(&format!("{mid}-effect")),
        };
        if m.metallic != 0.0 || m.roughness != 1.0 {
            ms.pbr += 1;
        }
        let mut extras: BTreeSet<&'static str> = BTreeSet::new();
        let mut texs: Vec<TexUse> = Vec::new();
        let mut sets = BTreeSet::new();
        let mut tex_for = |slot_code: u32, slot: &'static str, ms: &mut MatStats, ids: &mut Ids| -> Option<usize> {
            let t = r.material_texture(k, slot_code)?;
            let img_idx = usize::try_from(t.image).ok()?;
            let img = r.image(img_idx)?;
            let iid = image_ids
                .entry(img_idx)
                .or_insert_with(|| {
                    let iname = ncname(&img.name, &format!("image_{img_idx}"));
                    let id = ids.take(&format!("{iname}-image"));
                    let init = if img.data.is_empty() {
                        match img.uri.as_deref().and_then(|u| crate::tex::safe_rel(u).ok()) {
                            Some(rel) => {
                                ms.kept_refs += 1;
                                uri_path(&rel)
                            }
                            None => return None,
                        }
                    } else {
                        let file = format!("{}_{img_idx}_{}.{}", file_stem(stem), file_stem(&img.name), file_ext(&img.mime_type, img.data));
                        files.push((file.clone(), img.data));
                        file
                    };
                    let _ = writeln!(images_xml, "<image id=\"{id}\" name=\"{iname}\"><init_from>{init}</init_from></image>");
                    Some(id)
                })
                .clone();
            let Some(image_id) = iid else {
                ms.no_pixels += 1;
                return None;
            };
            if t.has_transform != 0 {
                ms.uv_transform += 1;
            }
            sets.insert(t.uv_set);
            texs.push(TexUse { slot, image_id, desc: t });
            Some(texs.len() - 1)
        };
        let t_base = tex_for(RIG_TEX_BASE_COLOR, "diffuse", &mut ms, &mut ids);
        let t_emis = tex_for(RIG_TEX_EMISSIVE, "emission", &mut ms, &mut ids);
        let t_norm = tex_for(RIG_TEX_NORMAL, "bump", &mut ms, &mut ids);
        for s in [RIG_TEX_METALLIC_ROUGHNESS, RIG_TEX_OCCLUSION] {
            ms.tex_dropped += usize::from(r.material_texture(k, s).is_some());
        }
        let shading = match mbag.as_ref().and_then(|b| b.get("shading")).and_then(Value::as_str) {
            Some("constant") if t_emis.is_none() && ext.emissive_factor == [0.0; 3] => "constant",
            Some(s @ ("phong" | "blinn" | "lambert")) => s,
            _ => "lambert",
        };
        let tex_el = |i: usize| format!("<texture texture=\"{}-sampler\" texcoord=\"UVSET{}\"/>", texs[i].slot, texs[i].desc.uv_set);
        let color_el = |fm: &mut Fmt, c: [f32; 4]| format!("<color>{}</color>", fm.list32(c).0);
        let base_rgb1 = [m.base_color[0], m.base_color[1], m.base_color[2], 1.0];
        let alpha = f64::from(m.base_color[3]);
        let order: &[&str] = match shading {
            "constant" => &["emission", "reflective", "reflectivity", "transparent", "transparency", "index_of_refraction"],
            "lambert" => &["emission", "ambient", "diffuse", "reflective", "reflectivity", "transparent", "transparency", "index_of_refraction"],
            _ => {
                &["emission", "ambient", "diffuse", "specular", "shininess", "reflective", "reflectivity", "transparent", "transparency", "index_of_refraction"]
            }
        };
        let keep_bag_alpha = bag_opacity(&params).is_some_and(|o| (o - alpha.clamp(0.0, 1.0)).abs() <= 1e-6);
        let mut tech = String::new();
        for &slot in order {
            let body: Option<String> = match slot {
                "emission" if shading == "constant" => Some(match t_base {
                    Some(i) => tex_el(i),
                    None => color_el(&mut fm, base_rgb1),
                }),
                "emission" => match t_emis {
                    Some(i) => Some(tex_el(i)),
                    None if ext.emissive_factor != [0.0; 3] => {
                        Some(color_el(&mut fm, [ext.emissive_factor[0], ext.emissive_factor[1], ext.emissive_factor[2], 1.0]))
                    }
                    None => params.get("emission").and_then(|v| bag_slot(&mut fm, v)),
                },
                "diffuse" => Some(match t_base {
                    Some(i) => tex_el(i),
                    None => color_el(&mut fm, base_rgb1),
                }),
                "transparent" if keep_bag_alpha => params.get("transparent").and_then(|v| bag_slot(&mut fm, v)),
                "transparency" if keep_bag_alpha => params.get("transparency").and_then(|v| bag_slot(&mut fm, v)),
                "transparent" if alpha < 1.0 => Some(color_el(&mut fm, [1.0; 4])),
                "transparency" if alpha < 1.0 => {
                    let mut s = String::from("<float>");
                    fm.f64(&mut s, alpha.clamp(0.0, 1.0));
                    s.push_str("</float>");
                    Some(s)
                }
                "transparent" | "transparency" => None,
                other => params.get(other).and_then(|v| bag_slot(&mut fm, v)),
            };
            if let Some(b) = body {
                let opaque = if slot == "transparent" {
                    let o = if keep_bag_alpha {
                        params.get("transparent").and_then(|v| v.get("opaque")).and_then(Value::as_str).unwrap_or("A_ONE")
                    } else {
                        "A_ONE"
                    };
                    // A_ZERO / RGB_ONE are COLLADA 1.5 values.
                    format!(" opaque=\"{}\"", if o == "RGB_ZERO" { "RGB_ZERO" } else { "A_ONE" })
                } else {
                    String::new()
                };
                let _ = write!(tech, "<{slot}{opaque}>{b}</{slot}>");
            }
        }
        if keep_bag_alpha && params.get("transparent").and_then(|v| v.get("opaque")).and_then(Value::as_str).is_some_and(|o| o == "A_ZERO" || o == "RGB_ONE") {
            extras.insert("1.5 opaque mode (written as A_ONE)");
        }
        // Settings the common profile cannot carry.
        if t_base.is_some() && base_rgb1[..3] != [1.0; 3] {
            extras.insert("base colour factor on a texture");
        }
        if t_emis.is_some() && ext.emissive_factor != [1.0; 3] {
            extras.insert("emissive factor on a texture");
        }
        if shading == "constant" && (t_emis.is_some() || ext.emissive_factor != [0.0; 3]) {
            extras.insert("emission of a constant-shaded material");
        }
        match ext.alpha_mode {
            RIG_ALPHA_MASK => {
                extras.insert("alpha mode Mask (read back as Blend or Opaque)");
            }
            RIG_ALPHA_BLEND if alpha >= 1.0 => {
                extras.insert("alpha mode Blend with alpha 1 (read back as Opaque)");
            }
            RIG_ALPHA_OPAQUE if alpha < 1.0 => {
                extras.insert("alpha mode Opaque with alpha below 1 (read back as Blend)");
            }
            _ => {}
        }
        if ext.normal_scale != 1.0 {
            extras.insert("normal_scale");
        }
        if ext.alpha_cutoff != 0.5 {
            extras.insert("alpha_cutoff");
        }
        if ext.occlusion_strength != 1.0 {
            extras.insert("occlusion_strength");
        }
        if !extras.is_empty() {
            ms.extras_materials += 1;
            ms.extras.extend(extras);
        }
        let _ = write!(effects_xml, "<effect id=\"{eid}\" name=\"{name}\"><profile_COMMON>");
        for t in &texs {
            let _ = write!(
                effects_xml,
                "<newparam sid=\"{s}-surface\"><surface type=\"2D\"><init_from>{}</init_from></surface></newparam><newparam sid=\"{s}-sampler\"><sampler2D><source>{s}-surface</source><wrap_s>{}</wrap_s><wrap_t>{}</wrap_t>",
                t.image_id,
                wrap_name(t.desc.wrap_u),
                wrap_name(t.desc.wrap_v),
                s = t.slot
            );
            if let Some(f) = filter_name(t.desc.min_filter) {
                let _ = write!(effects_xml, "<minfilter>{f}</minfilter>");
            }
            if let Some(f) = filter_name(t.desc.mag_filter).filter(|f| matches!(*f, "NEAREST" | "LINEAR")) {
                let _ = write!(effects_xml, "<magfilter>{f}</magfilter>");
            }
            effects_xml.push_str("</sampler2D></newparam>");
        }
        let _ = write!(effects_xml, "<technique sid=\"common\"><{shading}>{tech}</{shading}>");
        if let Some(i) = t_norm {
            // FCOLLADA convention: a normal map as <bump> in a technique extra.
            let _ = write!(effects_xml, "<extra><technique profile=\"FCOLLADA\"><bump bumptype=\"NORMALMAP\">{}</bump></technique></extra>", tex_el(i));
        }
        effects_xml.push_str("</technique>");
        if ext.double_sided != 0 {
            let _ = write!(effects_xml, "<extra><technique profile=\"GOOGLEEARTH\"><double_sided>1</double_sided></technique></extra>");
        }
        effects_xml.push_str("</profile_COMMON></effect>\n");
        let _ = writeln!(materials_xml, "<material id=\"{mid}\" name=\"{name}\"><instance_effect url=\"#{eid}\"/></material>");
        mat_ids.push(mid);
        mat_sets.push(sets);
    }
    is.count(ms.pbr, RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "DAE_PBR_APPROXIMATED", "{n} material(s) with metallic other than 0 or roughness other than 1: the common profile has no PBR parameters (written as diffuse colour; read back as metallic 0, roughness 1)");
    is.count(
        ms.tex_dropped,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_TEXTURES_DROPPED",
        "{n} metallic-roughness or occlusion texture(s) not written: the common profile has no such slots",
    );
    is.count(
        ms.no_pixels,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_IMAGE_DATA_MISSING",
        "{n} texture(s) reference an image without pixels and without a usable relative path; not written",
    );
    is.count(
        ms.kept_refs,
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "DAE_IMAGE_REFERENCE_KEPT",
        "{n} image(s) without pixels written as a reference to their original relative path (no file is written)",
    );
    is.count(
        ms.uv_transform,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "DAE_UV_TRANSFORM_DROPPED",
        "{n} texture transform(s) not written: the common profile has no texture transform",
    );
    if ms.extras_materials > 0 {
        let list: Vec<&str> = ms.extras.iter().copied().collect();
        is.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "DAE_MATERIAL_EXTRAS_APPROXIMATED",
            format!("{} material(s) with settings the common profile cannot carry exactly: {}", ms.extras_materials, list.join(", ")),
        );
    }
    is.count(
        files.len(),
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "DAE_IMAGES_WRITTEN",
        "{n} texture image file(s) written next to the document as <name>_<index>_<image>.<ext> (read back under that file name)",
    );
    let image_total = r.image_count();
    let used_images = image_ids.values().filter(|v| v.is_some()).count();
    is.count(
        image_total.saturating_sub(used_images),
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_IMAGES_DROPPED",
        "{n} image(s) not written: not used by a texture the common profile can express",
    );

    // ---- meshes
    let mut meshes: Vec<Option<MeshW<'a>>> = Vec::with_capacity(mesh_count);
    let (mut empty, mut no_faces, mut tangents, mut trailing, mut bad_tris, mut bad_mat, mut rebuilt, mut reordered, mut loose) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let (mut bad_skin, mut ibm_derived, mut bad_morph, mut morph_normals) = (0usize, 0usize, 0usize, 0usize);
    for mi in 0..mesh_count {
        let Some(m) = r.mesh(mi) else {
            meshes.push(None);
            continue;
        };
        let vc = m.positions.len();
        if vc == 0 {
            empty += 1;
            meshes.push(None);
            continue;
        }
        let attr = |kind, set, n: usize| r.vertex_attr(mi, kind, set).filter(|a| a.len() == vc * n);
        tangents += usize::from(r.vertex_attr(mi, RIG_ATTR_TANGENT, 0).is_some_and(|t| !t.is_empty()));
        let normals = attr(RIG_ATTR_NORMAL, 0, 3);
        let uvs: Vec<&[f32]> = (0..m.uv_set_count as u32).map_while(|s| attr(RIG_ATTR_UV, s, 2)).collect();
        let colors: Vec<&[f32]> = (0..m.color_set_count as u32).map_while(|s| attr(RIG_ATTR_COLOR, s, 4)).collect();

        // Triangles per material.
        let len = m.indices.len();
        trailing += len % 3;
        let tris: Vec<[u32; 3]> = m.indices.as_chunks::<3>().0.to_vec();
        let ok: Vec<bool> = tris.iter().map(|t| t.iter().all(|&i| (i as usize) < vc)).collect();
        bad_tris += ok.iter().filter(|o| !**o).count();
        let mut taken = vec![false; tris.len()];
        let mut groups: Vec<(Option<usize>, Vec<[u32; 3]>)> = Vec::new();
        let mut irregular = m.submesh_count == 0;
        for k in 0..m.submesh_count {
            let Some((start, count, mat)) = r.submesh(mi, k) else { continue };
            let (s, c) = (start as usize, count as usize);
            if !s.is_multiple_of(3) || !c.is_multiple_of(3) || s + c > len || c == 0 {
                irregular = true;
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
            let mut g = Vec::new();
            for t in s / 3..(s + c) / 3 {
                if taken[t] {
                    irregular = true;
                } else {
                    taken[t] = true;
                    if ok[t] {
                        g.push(tris[t]);
                    }
                }
            }
            if !g.is_empty() {
                groups.push((mat, g));
            }
        }
        let rest: Vec<[u32; 3]> = (0..tris.len()).filter(|&t| !taken[t] && ok[t]).map(|t| tris[t]).collect();
        if !rest.is_empty() {
            irregular = true;
            groups.push((None, rest));
        }
        if groups.is_empty() {
            no_faces += 1;
            meshes.push(None);
            continue;
        }
        // The importer's submeshes: one per <triangles>, in order.
        let mut at = 0u32;
        let predicted: Vec<(u32, u32, i32)> = groups
            .iter()
            .map(|(mat, g)| {
                let s = at;
                at += 3 * g.len() as u32;
                (s, 3 * g.len() as u32, mat.map_or(-1, |x| x as i32))
            })
            .collect();
        let actual: Vec<(u32, u32, i32)> = (0..m.submesh_count).filter_map(|k| r.submesh(mi, k)).collect();
        let flat: Vec<u32> = groups.iter().flat_map(|g| g.1.iter().flatten().copied()).collect();
        if irregular || predicted != actual || flat[..] != m.indices[..flat.len().min(len)] {
            rebuilt += 1;
        }

        // Skin.
        let mut skin = None;
        let mut infl_at = Vec::new();
        if let Some(s) = r.skin(mi) {
            let sk = usize::try_from(m.skin_skeleton).ok().filter(|&x| x < skels.len());
            let valid = sk.is_some_and(|x| {
                let nb = skels[x].1.len();
                nb > 0
                    && s.counts.len() == vc
                    && s.bones.iter().all(|&b| (b as usize) < nb)
                    && s.weights.len() == s.bones.len()
                    && s.counts.iter().map(|&c| c as usize).sum::<usize>() == s.bones.len()
            });
            match (sk, valid) {
                (Some(x), true) => {
                    let bones = &skels[x].1;
                    let ibm: Vec<Mat4> = if s.inverse_bind_matrices.len() == bones.len() {
                        s.inverse_bind_matrices.to_vec()
                    } else {
                        ibm_derived += 1;
                        bone_worlds(bones, true).iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect()
                    };
                    let mut o = 0usize;
                    for &c in s.counts {
                        infl_at.push(o);
                        o += c as usize;
                    }
                    skin = Some((x, s, ibm));
                }
                _ => bad_skin += 1,
            }
        }
        // Morphs.
        let mut morphs = Vec::new();
        for k in 0..m.morph_count {
            match r.morph(mi, k) {
                Some(mo) if mo.position_deltas.len() == vc && mo.normal_deltas.is_none_or(|n| n.len() == vc) => {
                    if mo.normal_deltas.is_some() && normals.is_none() {
                        morph_normals += 1;
                    }
                    morphs.push(mo);
                }
                _ => bad_morph += 1,
            }
        }

        // Shared positions: one per distinct (position, influences, morph
        // deltas) when the corners carry attributes, else one per vertex.
        let per_corner = normals.is_some() || !uvs.is_empty() || !colors.is_empty();
        let (posmap, pos_rep) = if per_corner {
            let mut seen: HashMap<Vec<u32>, u32> = HashMap::new();
            let mut posmap = Vec::with_capacity(vc);
            let mut rep = Vec::new();
            for (v, pos) in m.positions.iter().enumerate() {
                let mut key: Vec<u32> = pos.iter().map(|x| (x + 0.0).to_bits()).collect();
                if let Some((_, s, _)) = &skin {
                    let (o, c) = (infl_at[v], s.counts[v] as usize);
                    for j in o..o + c {
                        key.push(s.bones[j]);
                        key.push(s.weights[j].to_bits());
                    }
                    key.push(u32::MAX);
                }
                for mo in &morphs {
                    key.extend(mo.position_deltas[v].iter().map(|x| (x + 0.0).to_bits()));
                }
                let next = rep.len() as u32;
                let pi = *seen.entry(key).or_insert_with(|| {
                    rep.push(v);
                    next
                });
                posmap.push(pi);
            }
            (posmap, rep)
        } else {
            ((0..vc as u32).collect(), (0..vc).collect())
        };
        // The importer numbers vertices in first-appearance order.
        let mut first = vec![false; vc];
        let mut order = Vec::with_capacity(vc);
        for g in &groups {
            for &v in g.1.iter().flatten() {
                if !first[v as usize] {
                    first[v as usize] = true;
                    order.push(v);
                }
            }
        }
        loose += vc - order.len();
        if order.iter().enumerate().any(|(i, &v)| v as usize != i) {
            reordered += 1;
        }
        let name = nm(&r.mesh_name(mi).unwrap_or_default(), &format!("mesh_{mi}"));
        let gid = ids.take(&name);
        meshes.push(Some(MeshW {
            gid,
            name,
            vc,
            posmap,
            pos_rep,
            positions: m.positions,
            normals,
            uvs,
            colors,
            groups,
            skin,
            infl_at,
            morphs,
            morph_id: None,
            skin_id: None,
            weights_array: None,
        }));
    }
    is.count(empty, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "DAE_EMPTY_MESH", "{n} mesh(es) without vertices not written");
    is.count(
        no_faces,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_NO_FACES",
        "{n} mesh(es) without triangles not written (COLLADA importers build vertices from primitives)",
    );
    is.count(tangents, RIG_CAT_DROPPED, RIG_SEV_LOW, "DAE_TANGENTS_DROPPED", "tangents of {n} mesh(es) not written (importers recompute them)");
    is.count(trailing, RIG_CAT_DROPPED, RIG_SEV_LOW, "DAE_TRAILING_INDICES", "{n} trailing index(es) not forming a triangle not written");
    is.count(bad_tris, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "DAE_BAD_TRIANGLES", "{n} triangle(s) with an out-of-range vertex index not written");
    is.count(bad_mat, RIG_CAT_WARNING, RIG_SEV_LOW, "DAE_MATERIAL_INDEX_INVALID", "{n} submesh(es) name a material that does not exist; written without one");
    is.count(rebuilt, RIG_CAT_CONVERTED, RIG_SEV_LOW, "DAE_SUBMESHES_REBUILT", "{n} mesh(es) written as one <triangles> per submesh in submesh order (triangles outside every submesh in a last one without material); their index buffer and submesh ranges are rebuilt on import");
    is.count(
        reordered,
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "DAE_VERTICES_REORDERED",
        "{n} mesh(es) whose vertex order differs from the order of first use in the triangles; importers number vertices in that order",
    );
    is.count(
        loose,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "DAE_LOOSE_VERTICES_DROPPED",
        "{n} vertex(es) used by no triangle: written in the sources but no importer keeps them",
    );
    is.count(bad_skin, RIG_CAT_DROPPED, RIG_SEV_HIGH, "DAE_SKIN_INVALID", "skin of {n} mesh(es) not written: inconsistent influence arrays or skeleton");
    is.count(
        ibm_derived,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "DAE_IBM_DERIVED",
        "{n} skin(s) without one inverse bind matrix per bone: written from the skeleton's bind pose",
    );
    is.count(
        bad_morph,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_MORPH_INVALID",
        "{n} morph target(s) whose delta count differs from the vertex count not written",
    );
    is.count(
        morph_normals,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "DAE_MORPH_NORMALS_DROPPED",
        "normal deltas of {n} morph target(s) not written: their base mesh has no normals",
    );

    // ---- placement: which node instances which mesh, and the skeleton trees
    let n = nodes.len();
    let parent = |i: usize| usize::try_from(nodes[i].parent).ok().filter(|&p| p < n && p != i);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for i in 0..n {
        match parent(i) {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    // Nodes on a parent cycle are reached from nowhere; write them as roots.
    let mut reach = vec![false; n];
    let mut stack: Vec<usize> = roots.clone();
    while let Some(i) = stack.pop() {
        if !reach[i] {
            reach[i] = true;
            stack.extend(&children[i]);
        }
    }
    for i in 0..n {
        if !reach[i] {
            roots.push(i);
            if let Some(p) = parent(i) {
                children[p].retain(|&c| c != i);
            }
            let mut st = vec![i];
            while let Some(x) = st.pop() {
                if !reach[x] {
                    reach[x] = true;
                    st.extend(&children[x]);
                }
            }
        }
    }
    let worlds = node_worlds(&nodes);
    let written: Vec<bool> = meshes.iter().map(Option::is_some).collect();
    let mesh_of = |i: usize| usize::try_from(nodes[i].mesh).ok().filter(|&m| m < mesh_count && written[m]);
    // A mesh-less, identity-world node that names a skeleton holds its joints.
    let mut holder: Vec<Option<usize>> = vec![None; skels.len()];
    for (i, nd) in nodes.iter().enumerate() {
        if let Some(s) = usize::try_from(nd.skeleton).ok().filter(|&s| s < skels.len())
            && holder[s].is_none()
            && nd.mesh < 0
            && rel_diff(&worlds[i], &IDENTITY) <= POSE_TOL
        {
            holder[s] = Some(i);
        }
    }
    // Else one named like the skeleton (what the importer produces).
    for s in 0..skels.len() {
        if holder[s].is_none() {
            holder[s] =
                (0..n).find(|&i| nodes[i].mesh < 0 && nodes[i].name == skels[s].0 && !holder.contains(&Some(i)) && rel_diff(&worlds[i], &IDENTITY) <= POSE_TOL);
        }
    }
    let mut held: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (s, h) in holder.iter().enumerate() {
        if let Some(h) = h {
            held[*h].push(s);
        }
    }
    // Skins actually placed (by a node).
    let mut placed = vec![false; mesh_count];
    for i in 0..n {
        if let Some(m) = mesh_of(i) {
            placed[m] = true;
        }
    }
    let unplaced = (0..mesh_count).filter(|&m| !placed[m] && meshes[m].as_ref().is_some_and(|w| w.skin.is_some() || !w.morphs.is_empty())).count();
    is.count(
        unplaced,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "DAE_UNPLACED_CONTROLLERS",
        "{n} skinned or morphed mesh(es) are used by no node: their controllers are written but not instanced, so importers read them as plain geometry",
    );

    // Joint sids (unique per skeleton) and ids.
    let mut joint_sid: Vec<Vec<String>> = Vec::with_capacity(skels.len());
    let mut joint_id: Vec<Vec<String>> = Vec::with_capacity(skels.len());
    for (_, bones) in &skels {
        let mut used = BTreeSet::new();
        let mut sids = Vec::with_capacity(bones.len());
        let mut jids = Vec::with_capacity(bones.len());
        for (b, bone) in bones.iter().enumerate() {
            let base = nm(&bone.name, &format!("joint_{b}"));
            let mut sid = base.clone();
            let mut k = 1usize;
            while !used.insert(sid.clone()) {
                sid = format!("{base}-{k}");
                k += 1;
            }
            jids.push(ids.take(&sid));
            sids.push(sid);
        }
        joint_sid.push(sids);
        joint_id.push(jids);
    }
    let mut node_ids = Vec::with_capacity(n);
    let mut node_names = Vec::with_capacity(n);
    for (i, nd) in nodes.iter().enumerate() {
        let name = nm(&nd.name, &format!("node_{i}"));
        node_ids.push(ids.take(&name));
        node_names.push(name);
    }

    // ---- geometries and controllers
    let mut geoms_xml = String::new();
    let mut ctrls_xml = String::new();
    for w in meshes.iter_mut().flatten() {
        let gid = w.gid.clone();
        let pc = w.per_corner();
        let _ = writeln!(geoms_xml, "<geometry id=\"{gid}\" name=\"{}\"><mesh>", w.name);
        let pos = fm.list32(w.pos_rep.iter().flat_map(|&v| w.positions[v]));
        float_source(&mut geoms_xml, &format!("{gid}-positions"), &pos, 3, &[("X", "float"), ("Y", "float"), ("Z", "float")]);
        if let Some(nr) = w.normals {
            float_source(&mut geoms_xml, &format!("{gid}-normals"), &fm.list32(nr.iter().copied()), 3, &[("X", "float"), ("Y", "float"), ("Z", "float")]);
        }
        for (k, uv) in w.uvs.iter().enumerate() {
            // IR UVs are top-left, COLLADA's bottom-left: v = 1 - v (exact in f64).
            let vals = fm.list64(uv.chunks(2).flat_map(|t| [f64::from(t[0]), 1.0 - f64::from(t[1])]));
            float_source(&mut geoms_xml, &format!("{gid}-uv{k}"), &vals, 2, &[("S", "float"), ("T", "float")]);
        }
        for (k, c) in w.colors.iter().enumerate() {
            float_source(
                &mut geoms_xml,
                &format!("{gid}-color{k}"),
                &fm.list32(c.iter().copied()),
                4,
                &[("R", "float"), ("G", "float"), ("B", "float"), ("A", "float")],
            );
        }
        let _ = writeln!(geoms_xml, "<vertices id=\"{gid}-vertices\"><input semantic=\"POSITION\" source=\"#{gid}-positions\"/></vertices>");
        let mut inputs = format!("<input semantic=\"VERTEX\" source=\"#{gid}-vertices\" offset=\"0\"/>");
        if w.normals.is_some() {
            let _ = write!(inputs, "<input semantic=\"NORMAL\" source=\"#{gid}-normals\" offset=\"1\"/>");
        }
        for k in 0..w.uvs.len() {
            let _ = write!(inputs, "<input semantic=\"TEXCOORD\" source=\"#{gid}-uv{k}\" offset=\"1\" set=\"{k}\"/>");
        }
        for k in 0..w.colors.len() {
            let _ = write!(inputs, "<input semantic=\"COLOR\" source=\"#{gid}-color{k}\" offset=\"1\" set=\"{k}\"/>");
        }
        for (mat, tris) in &w.groups {
            let m = mat.map(|k| format!(" material=\"{}\"", mat_ids[k])).unwrap_or_default();
            let _ = writeln!(geoms_xml, "<triangles{m} count=\"{}\">{inputs}<p>{}</p></triangles>", tris.len(), p_text(tris, &w.posmap, pc));
        }
        geoms_xml.push_str("</mesh></geometry>\n");

        // Morph targets: same structure, absolute positions (NORMALIZED).
        if !w.morphs.is_empty() {
            let all: Vec<[u32; 3]> = w.groups.iter().flat_map(|g| g.1.iter().copied()).collect();
            let mut targets = Vec::with_capacity(w.morphs.len());
            for (k, mo) in w.morphs.iter().enumerate() {
                let tname = nm(&mo.name, &format!("{}_morph_{k}", w.name));
                let tid = ids.take(&format!("{gid}-morph-{tname}"));
                let _ = writeln!(geoms_xml, "<geometry id=\"{tid}\" name=\"{tname}\"><mesh>");
                let positions = w.positions;
                let pos = fm.list64(w.pos_rep.iter().flat_map(|&v| (0..3).map(move |c| f64::from(positions[v][c]) + f64::from(mo.position_deltas[v][c]))));
                float_source(&mut geoms_xml, &format!("{tid}-positions"), &pos, 3, &[("X", "float"), ("Y", "float"), ("Z", "float")]);
                let with_n = w.normals.is_some() && mo.normal_deltas.is_some();
                if let (Some(nr), Some(nd)) = (w.normals, mo.normal_deltas)
                    && with_n
                {
                    let vals = fm.list64((0..w.vc).flat_map(|v| (0..3).map(move |c| f64::from(nr[v * 3 + c]) + f64::from(nd[v][c]))));
                    float_source(&mut geoms_xml, &format!("{tid}-normals"), &vals, 3, &[("X", "float"), ("Y", "float"), ("Z", "float")]);
                }
                let _ = writeln!(geoms_xml, "<vertices id=\"{tid}-vertices\"><input semantic=\"POSITION\" source=\"#{tid}-positions\"/></vertices>");
                let mut tin = format!("<input semantic=\"VERTEX\" source=\"#{tid}-vertices\" offset=\"0\"/>");
                if with_n {
                    let _ = write!(tin, "<input semantic=\"NORMAL\" source=\"#{tid}-normals\" offset=\"1\"/>");
                }
                let _ = writeln!(geoms_xml, "<triangles count=\"{}\">{tin}<p>{}</p></triangles>", all.len(), p_text(&all, &w.posmap, with_n));
                geoms_xml.push_str("</mesh></geometry>\n");
                targets.push(tid);
            }
            let cid = ids.take(&format!("{gid}-morph"));
            let _ = writeln!(ctrls_xml, "<controller id=\"{cid}\" name=\"{}\"><morph source=\"#{gid}\" method=\"NORMALIZED\">", w.name);
            name_source(&mut ctrls_xml, &format!("{cid}-targets"), "IDREF_array", &targets, "IDREF", "IDREF");
            let weights = fm.list32(w.morphs.iter().map(|m| m.default_weight));
            float_source(&mut ctrls_xml, &format!("{cid}-weights"), &weights, 1, &[("MORPH_WEIGHT", "float")]);
            let _ = writeln!(
                ctrls_xml,
                "<targets><input semantic=\"MORPH_TARGET\" source=\"#{cid}-targets\"/><input semantic=\"MORPH_WEIGHT\" source=\"#{cid}-weights\"/></targets></morph></controller>"
            );
            w.weights_array = Some(format!("{cid}-weights-array"));
            w.morph_id = Some(cid);
        }
        if let Some((sk, s, ibm)) = &w.skin {
            let cid = ids.take(&format!("{gid}-skin"));
            let src = w.morph_id.clone().unwrap_or_else(|| gid.clone());
            let _ = writeln!(
                ctrls_xml,
                "<controller id=\"{cid}\" name=\"{}\"><skin source=\"#{src}\"><bind_shape_matrix>{}</bind_shape_matrix>",
                w.name,
                fm.mat(&IDENTITY)
            );
            name_source(&mut ctrls_xml, &format!("{cid}-joints"), "Name_array", &joint_sid[*sk], "JOINT", "name");
            let ibm_vals = fm.list64(ibm.iter().flat_map(|m| (0..16).map(move |i| m[(i % 4) * 4 + i / 4])));
            float_source(&mut ctrls_xml, &format!("{cid}-bind_poses"), &ibm_vals, 16, &[("TRANSFORM", "float4x4")]);
            let mut vcount = String::new();
            let mut v = String::new();
            let mut wv = Vec::new();
            for (pi, &rep) in w.pos_rep.iter().enumerate() {
                let (o, c) = (w.infl_at[rep], s.counts[rep] as usize);
                if pi > 0 {
                    vcount.push(' ');
                }
                let _ = write!(vcount, "{c}");
                for j in o..o + c {
                    if !v.is_empty() {
                        v.push(' ');
                    }
                    let _ = write!(v, "{} {}", s.bones[j], wv.len());
                    wv.push(s.weights[j]);
                }
            }
            float_source(&mut ctrls_xml, &format!("{cid}-weights"), &fm.list32(wv), 1, &[("WEIGHT", "float")]);
            let _ = writeln!(
                ctrls_xml,
                "<joints><input semantic=\"JOINT\" source=\"#{cid}-joints\"/><input semantic=\"INV_BIND_MATRIX\" source=\"#{cid}-bind_poses\"/></joints><vertex_weights count=\"{}\"><input semantic=\"JOINT\" source=\"#{cid}-joints\" offset=\"0\"/><input semantic=\"WEIGHT\" source=\"#{cid}-weights\" offset=\"1\"/><vcount>{vcount}</vcount><v>{v}</v></vertex_weights></skin></controller>",
                w.pos_rep.len()
            );
            w.skin_id = Some(cid);
        }
    }

    // ---- skeleton report: what the importer will rebuild
    let skinned_skel: BTreeSet<usize> =
        (0..mesh_count).filter(|&m| placed[m]).filter_map(|m| meshes[m].as_ref().and_then(|w| w.skin.as_ref().map(|s| s.0))).collect();
    let (mut reorder_bones, mut ids_renum, mut lengths, mut roll, mut role, mut nodeform, mut bind_from_ibm, mut split) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for (s, (_, bones)) in skels.iter().enumerate() {
        let nb = bones.len();
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); nb];
        let mut broots = Vec::new();
        for b in 0..nb {
            match parent_of(bones, b) {
                Some(p) => kids[p].push(b),
                None => broots.push(b),
            }
        }
        if broots.len() > 1 && !skinned_skel.contains(&s) {
            split += 1;
        }
        // Preorder (document order), then the importer's (depth, order) sort.
        let mut pre = vec![0usize; nb];
        let mut depth = vec![0usize; nb];
        let mut k = 0usize;
        let mut st: Vec<usize> = broots.iter().rev().copied().collect();
        while let Some(b) = st.pop() {
            pre[b] = k;
            k += 1;
            depth[b] = parent_of(bones, b).map_or(0, |p| depth[p] + 1);
            st.extend(kids[b].iter().rev());
        }
        let mut sorted: Vec<usize> = (0..nb).collect();
        sorted.sort_by_key(|&b| (depth[b], pre[b]));
        if sorted.iter().enumerate().any(|(i, &b)| i != b) {
            reorder_bones += 1;
        }
        for (b, bone) in bones.iter().enumerate() {
            ids_renum += usize::from(bone.id as usize != b);
            roll += usize::from(bone.roll != 0.0);
            role += usize::from(bone.role != 0);
            nodeform += usize::from(!bone.deform);
            // Length: first child distance, else the parent's, else 0.1.
        }
        let mut len: Vec<Option<f64>> = (0..nb).map(|b| kids[b].first().map(|&c| bw_math::length(bones[c].rest_local.t)).filter(|l| *l > 1e-9)).collect();
        for b in 0..nb {
            if len[b].is_none() {
                len[b] = Some(parent_of(bones, b).and_then(|p| len[p]).unwrap_or(0.1));
            }
        }
        lengths += (0..nb).filter(|&b| (len[b].unwrap_or(0.1) - bones[b].length).abs() > 1e-6 * bones[b].length.abs().max(1.0)).count();
        // Bind pose: inverse IBMs of the skins, else the rest pose.
        let bind = bone_worlds(bones, true);
        let rest = bone_worlds(bones, false);
        let ibms: Vec<&Vec<Mat4>> = (0..mesh_count)
            .filter(|&m| placed[m])
            .filter_map(|m| meshes[m].as_ref().and_then(|w| w.skin.as_ref()))
            .filter(|x| x.0 == s)
            .map(|x| &x.2)
            .collect();
        for b in 0..nb {
            let target = match ibms.first() {
                Some(ibm) => mat4_inverse(&ibm[b]).unwrap_or(rest[b]),
                None => rest[b],
            };
            let all_agree = ibms.iter().all(|ibm| mat4_inverse(&ibm[b]).is_some_and(|m| rel_diff(&m, &bind[b]) <= POSE_TOL));
            if rel_diff(&target, &bind[b]) > POSE_TOL || !all_agree {
                bind_from_ibm += 1;
            }
        }
    }
    is.count(split, RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "DAE_SKELETON_SPLIT", "{n} skeleton(s) with several root bones and no skinned mesh: COLLADA has no skeleton element, so importers see each root's joint tree as its own skeleton");
    is.count(
        reorder_bones,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "DAE_BONES_REORDERED",
        "{n} skeleton(s) whose bone order is not by depth: importers order joints by depth, then document order",
    );
    is.count(
        ids_renum,
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "DAE_BONE_IDS_RENUMBERED",
        "{n} bone id(s) differ from the bone index; COLLADA joints have no id, importers number them",
    );
    is.count(
        lengths,
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "DAE_BONE_LENGTH_DERIVED",
        "{n} bone length(s) not representable (COLLADA joints carry no length; importers derive it from child joint distances)",
    );
    let attrs_dropped =
        [(roll, "roll"), (role, "role"), (nodeform, "non-deforming flag")].iter().filter(|x| x.0 > 0).map(|x| format!("{} {}", x.0, x.1)).collect::<Vec<_>>();
    if !attrs_dropped.is_empty() {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "DAE_BONE_ATTRIBUTES_DROPPED",
            format!("bone attributes COLLADA joints do not carry not written: {}", attrs_dropped.join(", ")),
        );
    }
    is.count(bind_from_ibm, RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "DAE_BIND_POSE_FROM_IBM", "{n} bone bind pose(s) differ from what COLLADA stores: the inverse bind matrices of the first skin (the rest pose for unskinned skeletons); importers rebuild bind poses from those");

    // ---- visual scene
    enum Ev {
        Node(usize),
        Bone(usize, usize),
        Close,
    }
    let mut scene_xml = String::new();
    let mut skel_order: Vec<usize> = Vec::new();
    let mut st: Vec<Ev> = Vec::new();
    // Skeletons without a holder go at the scene root, after the nodes.
    for s in (0..skels.len()).rev().filter(|&s| holder[s].is_none()) {
        for b in (0..skels[s].1.len()).rev().filter(|&b| parent_of(&skels[s].1, b).is_none()) {
            st.push(Ev::Bone(s, b));
        }
    }
    for &i in roots.iter().rev() {
        st.push(Ev::Node(i));
    }
    let (mut rerooted, mut links) = (0usize, 0usize);
    let mut bone_kids: Vec<Vec<Vec<usize>>> = skels.iter().map(|(_, b)| vec![Vec::new(); b.len()]).collect();
    for (s, (_, bones)) in skels.iter().enumerate() {
        for b in 0..bones.len() {
            if let Some(p) = parent_of(bones, b) {
                bone_kids[s][p].push(b);
            }
        }
    }
    while let Some(ev) = st.pop() {
        match ev {
            Ev::Close => scene_xml.push_str("</node>\n"),
            Ev::Bone(s, b) => {
                if parent_of(&skels[s].1, b).is_none() && !skel_order.contains(&s) {
                    skel_order.push(s);
                }
                let _ = writeln!(
                    scene_xml,
                    "<node id=\"{}\" sid=\"{}\" name=\"{}\" type=\"JOINT\"><matrix sid=\"transform\">{}</matrix>",
                    joint_id[s][b],
                    joint_sid[s][b],
                    joint_sid[s][b],
                    fm.mat(&trs_mat(&skels[s].1[b].rest_local))
                );
                st.push(Ev::Close);
                for &c in bone_kids[s][b].iter().rev() {
                    st.push(Ev::Bone(s, c));
                }
            }
            Ev::Node(i) => {
                let nd = &nodes[i];
                // A raw (sheared) matrix the importer kept is written back when it matches.
                let local = trs_mat(&nd.local);
                let raw = bag(&format!("dae:node:{i}:matrix"))
                    .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<f64>>()))
                    .filter(|v| v.len() == 16)
                    .map(|v| std::array::from_fn::<f64, 16, _>(|k| v[k]))
                    .filter(|m: &Mat4| {
                        let (t, _) = Trs::from_mat4(m);
                        rel_diff(&t.to_mat4(), &local) <= POSE_TOL
                    });
                let _ = write!(
                    scene_xml,
                    "<node id=\"{}\" name=\"{}\" type=\"NODE\"><matrix sid=\"transform\">{}</matrix>",
                    node_ids[i],
                    node_names[i],
                    fm.mat(&raw.unwrap_or(local))
                );
                let mut gets_skel = -1i64;
                if let Some(m) = mesh_of(i)
                    && let Some(w) = meshes[m].as_ref()
                {
                    let sets: BTreeSet<u32> = w.groups.iter().filter_map(|g| g.0).flat_map(|k| mat_sets[k].iter().copied()).collect();
                    let mut bind = String::new();
                    let used: BTreeSet<usize> = w.groups.iter().filter_map(|g| g.0).collect();
                    if !used.is_empty() {
                        bind.push_str("<bind_material><technique_common>");
                        for k in &used {
                            let _ = write!(bind, "<instance_material symbol=\"{0}\" target=\"#{0}\">", mat_ids[*k]);
                            for s in mat_sets[*k].iter().filter(|s| sets.contains(s)) {
                                let _ = write!(bind, "<bind_vertex_input semantic=\"UVSET{s}\" input_semantic=\"TEXCOORD\" input_set=\"{s}\"/>");
                            }
                            bind.push_str("</instance_material>");
                        }
                        bind.push_str("</technique_common></bind_material>");
                    }
                    match (&w.skin_id, &w.skin, &w.morph_id) {
                        (Some(cid), Some((sk, _, _)), _) => {
                            gets_skel = *sk as i64;
                            if parent(i).is_some() || rel_diff(&worlds[i], &IDENTITY) > POSE_TOL {
                                rerooted += 1;
                            }
                            let _ = write!(scene_xml, "<instance_controller url=\"#{cid}\">");
                            for b in (0..skels[*sk].1.len()).filter(|&b| parent_of(&skels[*sk].1, b).is_none()) {
                                let _ = write!(scene_xml, "<skeleton>#{}</skeleton>", joint_id[*sk][b]);
                            }
                            let _ = write!(scene_xml, "{bind}</instance_controller>");
                        }
                        (_, _, Some(cid)) => {
                            let _ = write!(scene_xml, "<instance_controller url=\"#{cid}\">{bind}</instance_controller>");
                        }
                        _ => {
                            let _ = write!(scene_xml, "<instance_geometry url=\"#{}\">{bind}</instance_geometry>", w.gid);
                        }
                    }
                }
                if i64::from(nd.skeleton) != gets_skel {
                    links += 1;
                }
                scene_xml.push('\n');
                st.push(Ev::Close);
                for &s in held[i].iter().rev() {
                    for b in (0..skels[s].1.len()).rev().filter(|&b| parent_of(&skels[s].1, b).is_none()) {
                        st.push(Ev::Bone(s, b));
                    }
                }
                for &c in children[i].iter().rev() {
                    st.push(Ev::Node(c));
                }
            }
        }
    }
    is.count(rerooted, RIG_CAT_CONVERTED, RIG_SEV_INFO, "DAE_SKINNED_NODE_REROOTED", "{n} skinned mesh node(s) have a parent or a transform: written in place, but importers treat skinned instances as identity root nodes (skinning is in scene space)");
    is.count(links, RIG_CAT_CONVERTED, RIG_SEV_LOW, "DAE_NODE_SKELETON_LINKS_DROPPED", "{n} node skeleton reference(s) not representable: COLLADA links a skeleton only to a skinned instance (a mesh-less node naming a skeleton holds its joints instead)");
    // Importer skeleton order and names.
    let mut names_changed = 0usize;
    let mut k_out = 0usize;
    let mut reorder_skel = false;
    for (pos, &s) in skel_order.iter().enumerate() {
        reorder_skel |= pos != s;
        let roots_n = skels[s].1.iter().enumerate().filter(|(b, _)| parent_of(&skels[s].1, *b).is_none()).count();
        let groups = if roots_n > 1 && !skinned_skel.contains(&s) { roots_n } else { 1 };
        let predicted = match holder[s] {
            Some(h) => node_names[h].clone(),
            None => format!("skeleton_{k_out}"),
        };
        names_changed += usize::from(groups == 1 && predicted != skels[s].0);
        k_out += groups;
    }
    if reorder_skel {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "DAE_SKELETONS_REORDERED",
            "skeletons are written in scene order (under the node holding them, or at the scene root after the nodes); importers number them in that order"
                .into(),
        );
    }
    is.count(names_changed, RIG_CAT_CONVERTED, RIG_SEV_LOW, "DAE_SKELETON_NAMES_DROPPED", "{n} skeleton name(s) not representable: COLLADA has no skeleton element; importers name a skeleton after the node holding its joints, else skeleton_<n>");

    // ---- animations
    let mut anims_xml = String::new();
    let mut clips_xml = String::new();
    let (mut as_matrix, mut resampled, mut cubic, mut ch_dropped, mut empty_clips) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for c in 0..r.animation_count() {
        let Some((cname, count)) = r.animation(c) else { continue };
        let chans: Vec<ChannelInfo> = (0..count).filter_map(|k| r.anim_channel(c, k)).collect();
        ch_dropped += count - chans.len();
        let mut groups: BTreeMap<TKey, BTreeMap<u32, ChannelInfo>> = BTreeMap::new();
        for ch in chans {
            let key = match ch.target_kind {
                RIG_ANIM_TARGET_BONE => usize::try_from(ch.target)
                    .ok()
                    .filter(|&s| s < skels.len())
                    .and_then(|s| usize::try_from(ch.bone).ok().filter(|&b| b < skels[s].1.len()).map(|b| TKey::Bone(s, b))),
                RIG_ANIM_TARGET_NODE => usize::try_from(ch.target).ok().filter(|&i| i < n).map(TKey::Node),
                RIG_ANIM_TARGET_MORPH => usize::try_from(ch.target)
                    .ok()
                    .filter(|&m| m < mesh_count && meshes[m].as_ref().is_some_and(|w| w.weights_array.is_some() && placed[m]))
                    .map(TKey::Morph),
                _ => None,
            };
            let width = match key {
                Some(TKey::Morph(m)) if ch.path == RIG_ANIM_PATH_WEIGHTS => meshes[m].as_ref().map_or(0, |w| w.morphs.len()),
                Some(TKey::Morph(_)) => 0,
                Some(_) => path_width(ch.path).unwrap_or(0),
                None => 0,
            };
            // Weights over dropped morph targets cannot be addressed.
            let all_morphs = match key {
                Some(TKey::Morph(m)) => r.mesh(m).is_some_and(|mi| meshes[m].as_ref().is_some_and(|w| w.morphs.len() == mi.morph_count)),
                _ => true,
            };
            match key {
                Some(k) if all_morphs && channel_ok(&ch, width) => {
                    let g = groups.entry(k).or_default();
                    match g.entry(ch.path) {
                        std::collections::btree_map::Entry::Occupied(_) => ch_dropped += 1,
                        std::collections::btree_map::Entry::Vacant(e) => {
                            e.insert(ch);
                        }
                    }
                }
                _ => ch_dropped += 1,
            }
        }
        if groups.is_empty() {
            empty_clips += 1;
            continue;
        }
        let cn = nm(&cname, &format!("clip_{c}"));
        let cid = ids.take(&format!("{cn}-clip"));
        let mut members = Vec::new();
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for (key, paths) in &groups {
            for ch in paths.values() {
                lo = lo.min(ch.times[0]);
                hi = hi.max(ch.times[ch.times.len() - 1]);
                cubic += usize::from(ch.interpolation == RIG_INTERP_CUBIC_SPLINE);
            }
            let step = paths.values().all(|ch| ch.interpolation == RIG_INTERP_STEP);
            match *key {
                TKey::Morph(m) => {
                    let Some(w) = meshes[m].as_ref() else { continue };
                    let Some(wa) = &w.weights_array else { continue };
                    let ch = &paths[&RIG_ANIM_PATH_WEIGHTS];
                    let nw = w.morphs.len();
                    let g = if ch.interpolation == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 };
                    for t in 0..nw {
                        let aid = ids.take(&format!("{cid}-{}-w{t}", w.gid));
                        let vals: Vec<f32> = (0..ch.times.len()).map(|k| ch.values[(k * g + usize::from(g == 3)) * nw + t]).collect();
                        write_anim(&mut anims_xml, &mut fm, &aid, ch.times, &vals, 1, "MORPH_WEIGHT", "float", step, &format!("{wa}({t})"));
                        members.push(aid);
                    }
                }
                TKey::Bone(..) | TKey::Node(_) => {
                    let (tid, rest) = match *key {
                        TKey::Bone(s, b) => (joint_id[s][b].clone(), skels[s].1[b].rest_local),
                        TKey::Node(i) => (node_ids[i].clone(), nodes[i].local),
                        TKey::Morph(_) => continue,
                    };
                    let times = union_times(paths.values().map(|ch| ch.times));
                    if paths.values().any(|ch| ch.times.len() != times.len()) || (!step && paths.values().any(|ch| ch.interpolation == RIG_INTERP_STEP)) {
                        resampled += 1;
                    }
                    let mut vals: Vec<f64> = Vec::with_capacity(times.len() * 16);
                    for &t in &times {
                        let get = |p: u32, d: &[f64]| {
                            paths.get(&p).map_or_else(|| d.to_vec(), |ch| sample(ch, path_width(p).unwrap_or(3), p == RIG_ANIM_PATH_ROTATION, t))
                        };
                        let (tt, rr, ss) = (get(RIG_ANIM_PATH_TRANSLATION, &rest.t), get(RIG_ANIM_PATH_ROTATION, &rest.r), get(RIG_ANIM_PATH_SCALE, &rest.s));
                        let m = Trs { t: [tt[0], tt[1], tt[2]], r: [rr[0], rr[1], rr[2], rr[3]], s: [ss[0], ss[1], ss[2]] }.to_mat4();
                        vals.extend((0..16).map(|i| m[(i % 4) * 4 + i / 4]));
                    }
                    as_matrix += 1;
                    let aid = ids.take(&format!("{cid}-{tid}"));
                    write_anim64(&mut anims_xml, &mut fm, &aid, &times, &vals, step, &format!("{tid}/transform"));
                    members.push(aid);
                }
            }
        }
        let _ = write!(clips_xml, "<animation_clip id=\"{cid}\" name=\"{cn}\" start=\"");
        fm.f32(&mut clips_xml, lo);
        clips_xml.push_str("\" end=\"");
        fm.f32(&mut clips_xml, hi);
        clips_xml.push_str("\">");
        for a in &members {
            let _ = write!(clips_xml, "<instance_animation url=\"#{a}\"/>");
        }
        clips_xml.push_str("</animation_clip>\n");
    }
    is.count(as_matrix, RIG_CAT_CONVERTED, RIG_SEV_INFO, "DAE_ANIMATION_AS_MATRIX", "{n} animated node(s)/joint(s) written as one <matrix> channel each (translation, rotation and scale composed at the union of their key times); importers decompose it");
    is.count(
        resampled,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "DAE_ANIMATION_RESAMPLED",
        "{n} animated node(s)/joint(s) whose channels have different key times or interpolations: sampled at the union of the key times",
    );
    is.count(
        cubic,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "DAE_ANIMATION_CUBIC_SAMPLED",
        "{n} cubic-spline channel(s) written as linear keys at their key times (tangents dropped)",
    );
    is.count(ch_dropped, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "DAE_ANIMATION_CHANNELS_DROPPED", "{n} animation channel(s) not written: invalid keys, a duplicate path, or a target that is not written (morph weights of an unplaced mesh or over dropped targets)");
    is.count(
        empty_clips,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "DAE_EMPTY_CLIPS_DROPPED",
        "{n} animation clip(s) without a writable channel not written (<animation_clip> needs an animation)",
    );
    is.count(renamed, RIG_CAT_CONVERTED, RIG_SEV_LOW, "DAE_NAMES_SANITIZED", "{n} name(s) changed to valid xs:NCName (characters outside letters, digits, '_', '-' and '.' replaced by '_', a leading digit prefixed with '_', empty names generated)");
    is.count(
        fm.bad,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_HIGH,
        "DAE_NON_FINITE_VALUES",
        "{n} non-finite value(s) (NaN or infinity) cannot be written and were replaced by 0",
    );

    // ---- assemble
    if !images_xml.is_empty() {
        let _ = write!(doc, "<library_images>\n{images_xml}</library_images>\n");
    }
    if !effects_xml.is_empty() {
        let _ = write!(doc, "<library_effects>\n{effects_xml}</library_effects>\n<library_materials>\n{materials_xml}</library_materials>\n");
    }
    if !geoms_xml.is_empty() {
        let _ = write!(doc, "<library_geometries>\n{geoms_xml}</library_geometries>\n");
    }
    if !ctrls_xml.is_empty() {
        let _ = write!(doc, "<library_controllers>\n{ctrls_xml}</library_controllers>\n");
    }
    if !anims_xml.is_empty() {
        let _ = write!(doc, "<library_animations>\n{anims_xml}</library_animations>\n<library_animation_clips>\n{clips_xml}</library_animation_clips>\n");
    }
    if !scene_xml.is_empty() {
        let _ = write!(
            doc,
            "<library_visual_scenes>\n<visual_scene id=\"{0}\" name=\"{0}\">\n{scene_xml}</visual_scene>\n</library_visual_scenes>\n<scene><instance_visual_scene url=\"#{0}\"/></scene>\n",
            ids.take("Scene")
        );
    }
    doc.push_str("</COLLADA>\n");
    (Output { dae: doc.into_bytes(), files }, is.0)
}

/// One `<animation>`: TIME input, f32 output (`stride` floats per key),
/// LINEAR/STEP interpolation, one sampler and one channel.
#[allow(clippy::too_many_arguments)]
fn write_anim(out: &mut String, fm: &mut Fmt, aid: &str, times: &[f32], vals: &[f32], stride: usize, param: &str, ty: &str, step: bool, target: &str) {
    let _ = writeln!(out, "<animation id=\"{aid}\">");
    float_source(out, &format!("{aid}-input"), &fm.list32(times.iter().copied()), 1, &[("TIME", "float")]);
    float_source(out, &format!("{aid}-output"), &fm.list32(vals.iter().copied()), stride, &[(param, ty)]);
    anim_tail(out, aid, times.len(), step, target);
}

/// [`write_anim`] for `float4x4` outputs (f64 values, row-major).
fn write_anim64(out: &mut String, fm: &mut Fmt, aid: &str, times: &[f32], vals: &[f64], step: bool, target: &str) {
    let _ = writeln!(out, "<animation id=\"{aid}\">");
    float_source(out, &format!("{aid}-input"), &fm.list32(times.iter().copied()), 1, &[("TIME", "float")]);
    float_source(out, &format!("{aid}-output"), &fm.list64(vals.iter().copied()), 16, &[("TRANSFORM", "float4x4")]);
    anim_tail(out, aid, times.len(), step, target);
}

fn anim_tail(out: &mut String, aid: &str, keys: usize, step: bool, target: &str) {
    let interp = vec![if step { "STEP" } else { "LINEAR" }.to_string(); keys];
    name_source(out, &format!("{aid}-interpolation"), "Name_array", &interp, "INTERPOLATION", "name");
    let _ = writeln!(
        out,
        "<sampler id=\"{aid}-sampler\"><input semantic=\"INPUT\" source=\"#{aid}-input\"/><input semantic=\"OUTPUT\" source=\"#{aid}-output\"/><input semantic=\"INTERPOLATION\" source=\"#{aid}-interpolation\"/></sampler><channel source=\"#{aid}-sampler\" target=\"{target}\"/></animation>"
    );
}
