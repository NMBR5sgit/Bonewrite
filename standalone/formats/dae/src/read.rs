//! COLLADA → IR through the host scene API.
//!
//! Untrusted input: the file size, the XML tree, every array, accessor and
//! index is bounded and checked before use; malformed files produce
//! `RIG_ERR_FORMAT` plus an Error entry, never a panic (`guard` stays as the
//! backstop).

use crate::doc::{
    Doc, Source, UrlErr, attr_usize, floats, inputs, ints, mat_from_row_major, uints,
};
use crate::geom::{self, Built};
use crate::scene::{self, XNode};
use crate::tally::Tally;
use crate::tex;
use crate::xml::{self, ROOT};
use bw_math::{
    IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul, quat_from_axis_angle,
};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[path = "anim.rs"]
mod anim;

type R<T> = Result<T, i32>;

/// A skin controller applied to a mesh: (controller, skeleton, the
/// (skeleton, bone) of every skin joint).
type SkinUse<'a> = (usize, &'a Skel, &'a [(usize, u32)]);

/// Largest file read (bytes).
pub(crate) const MAX_FILE_BYTES: usize = 256 << 20;
/// Relative reconstruction error above which a matrix counts as sheared.
const SHEAR_TOL: f64 = 1e-5;
/// Looser for bind matrices (inverted IBMs).
const IBM_SHEAR_TOL: f64 = 1e-4;
/// Bind poses of one joint from two skins that differ more than this.
const BIND_TOL: f64 = 1e-4;
/// Influences per vertex above which a vertex is reported.
const MANY_INFLUENCES: usize = 8;

fn rig(t: &Trs) -> RigTrs {
    RigTrs {
        t: t.t,
        r: t.r,
        s: t.s,
    }
}

/// Decompose; `true` when the TRS cannot represent the matrix (shear).
fn decompose(m: &Mat4, tol: f64) -> (Trs, bool) {
    let (trs, err) = Trs::from_mat4(m);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10]
        .iter()
        .map(|&i| m[i].abs())
        .fold(1.0, f64::max);
    (trs, err > tol * mag)
}

fn xform(m: &Mat4, p: [f64; 3]) -> [f64; 3] {
    bw_math::mat4_transform_point(m, p)
}

/// Linear part only.
fn xdir(m: &Mat4, v: [f64; 3]) -> [f64; 3] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2],
    ]
}

/// Inverse transpose of the linear part (for normals), as a Mat4.
fn normal_matrix(m: &Mat4) -> Mat4 {
    let mut lin = *m;
    lin[12] = 0.0;
    lin[13] = 0.0;
    lin[14] = 0.0;
    let inv = mat4_inverse(&lin).unwrap_or(IDENTITY);
    let mut t = IDENTITY;
    for c in 0..3 {
        for r in 0..3 {
            t[c * 4 + r] = inv[r * 4 + c];
        }
    }
    t
}

fn unit3(v: [f64; 3]) -> [f64; 3] {
    bw_math::normalize(v).unwrap_or(v)
}

fn f32x3(v: [f64; 3]) -> [f32; 3] {
    v.map(|x| x as f32)
}

struct Imp<'a> {
    host: Host<'a>,
    w: SceneWriter<'a>,
    t: Tally,
    /// File space → canonical space (axis rotation × unit scale).
    c: Mat4,
    ci: Mat4,
    /// Directory of the `.dae`: image files are resolved relative to it.
    dir: PathBuf,
    /// Material element → what is needed to copy it with other UV sets.
    mat_info: HashMap<usize, MatInfo>,
    /// (material element, IR UV sets of its textures) → copied handle.
    mat_variants: HashMap<(usize, Vec<u32>), i32>,
}

impl Imp<'_> {
    fn fail(&mut self, code: &str, msg: impl AsRef<str>) -> i32 {
        self.w
            .report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, msg.as_ref());
        RIG_ERR_FORMAT
    }

    /// `C·M·C⁻¹`: a file-space transform in canonical space.
    fn conj(&self, m: &Mat4) -> Mat4 {
        mat4_mul(&mat4_mul(&self.c, m), &self.ci)
    }

    fn bag(&mut self, key: String, v: &Value) -> R<()> {
        self.w.set_extension(&key, &v.to_string())
    }
}

// ------------------------------------------------------------------ entry

pub fn import(host: Host<'_>, path: &str, scene: *mut RigScene) -> R<()> {
    let mut im = Imp {
        host,
        w: SceneWriter::new(host, scene),
        t: Tally::default(),
        c: IDENTITY,
        ci: IDENTITY,
        dir: Path::new(path).parent().unwrap_or(Path::new("")).to_path_buf(),
        mat_info: HashMap::new(),
        mat_variants: HashMap::new(),
    };
    let bytes = host.read_file(path)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(im.fail(
            "DAE_LIMIT",
            format!(
                "file is {} bytes; the COLLADA importer reads at most {MAX_FILE_BYTES}",
                bytes.len()
            ),
        ));
    }
    host.checkpoint(0.05, "parsing COLLADA")?;
    if bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF") {
        return Err(im.fail(
            "DAE_ENCODING",
            "UTF-16 COLLADA files are not supported (UTF-8 only)",
        ));
    }
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = match std::str::from_utf8(body) {
        Ok(t) => t,
        Err(e) => {
            return Err(im.fail(
                "DAE_ENCODING",
                format!(
                    "file is not UTF-8 text (invalid byte at {})",
                    e.valid_up_to()
                ),
            ));
        }
    };
    let dom = xml::parse(text, &xml::LIMITS).map_err(|m| im.fail("DAE_XML", m))?;
    drop(bytes);
    if dom.name(ROOT) != "COLLADA" {
        let root = dom.name(ROOT).to_string();
        return Err(im.fail(
            "DAE_NOT_COLLADA",
            format!("root element is <{root}>, not <COLLADA>"),
        ));
    }
    let doc = Doc::new(dom);
    host.checkpoint(0.2, "COLLADA scene")?;
    run(&mut im, &doc)?;
    im.t.flush(&mut im.w);
    host.progress(1.0, "COLLADA imported");
    Ok(())
}

fn run(im: &mut Imp<'_>, doc: &Doc) -> R<()> {
    let d = &doc.dom;
    asset(im, doc)?;
    let (mats, used_images) = materials(im, doc)?;

    // The instanced visual scene.
    let scenes: Vec<usize> = d
        .children_named(ROOT, "library_visual_scenes")
        .flat_map(|l| d.children_named(l, "visual_scene").collect::<Vec<_>>())
        .collect();
    let chosen = match d.path(ROOT, &["scene", "instance_visual_scene"]).and_then(|i| d.attr(i, "url")) {
        Some(url) => match doc.url(url) {
            Ok(e) if d.name(e) == "visual_scene" => Some(e),
            _ => return Err(im.fail("DAE_SCENE", format!("<instance_visual_scene url=\"{url}\"> does not name a visual scene of this document"))),
        },
        None => {
            if !scenes.is_empty() {
                im.w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "DAE_NO_SCENE_INSTANCE", "no <scene><instance_visual_scene>; the first visual scene was imported");
            }
            scenes.first().copied()
        }
    };
    for &s in scenes.iter().filter(|&&s| Some(s) != chosen) {
        let n = d
            .descendants(s)
            .iter()
            .filter(|&&e| d.name(e) == "node")
            .count();
        im.t.names(
            "DAE_VISUAL_SCENES_SKIPPED",
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "nodes of visual scenes other than the instanced one skipped",
            &doc.label(s, || "visual_scene".into()),
            n,
        );
    }
    let roots: Vec<usize> = chosen
        .map(|s| d.children_named(s, "node").collect())
        .unwrap_or_default();
    let xn = scene::expand(doc, &roots, &mut im.t).map_err(|m| im.fail("DAE_NODE_GRAPH", m))?;
    let g = Graph::new(im, xn);
    im.host.checkpoint(0.35, "controllers and skeletons")?;

    // Instances on every expanded node.
    let mut cache = Cache::default();
    let mut insts: Vec<Vec<Inst>> = Vec::with_capacity(g.n());
    for x in 0..g.n() {
        insts.push(instances(im, doc, &g, x, &mut cache)?);
    }

    // Skeletons from JOINT nodes and every resolved skin joint.
    let skels = skeletons(im, doc, &g, &insts, &cache)?;
    im.host.checkpoint(0.5, "meshes")?;

    // Meshes: one per (geometry, controller, skeleton, material binding) use.
    let mut variants: BTreeMap<VKey, i32> = BTreeMap::new();
    let mut emitted: BTreeSet<usize> = BTreeSet::new();
    let mut inst_mesh: Vec<Vec<Option<(i32, i32)>>> = Vec::with_capacity(g.n());
    for list in &insts {
        let mut row = Vec::with_capacity(list.len());
        for inst in list {
            row.push(variant(
                im,
                doc,
                &mut cache,
                &skels,
                &mats,
                inst,
                &mut variants,
                &mut emitted,
            )?);
        }
        inst_mesh.push(row);
    }
    // Geometries no instance used (and that are not morph targets) are kept.
    let targets: BTreeSet<usize> = cache
        .morphs
        .values()
        .flat_map(|m| m.iter().flat_map(|m| m.targets.iter().map(|t| t.0)))
        .collect();
    let all_geoms: Vec<usize> = d
        .children_named(ROOT, "library_geometries")
        .flat_map(|l| d.children_named(l, "geometry").collect::<Vec<_>>())
        .collect();
    for ge in all_geoms {
        if emitted.contains(&ge) || targets.contains(&ge) {
            continue;
        }
        if let Some(b) = cache.geometry(im, doc, ge)? {
            let b = b.clone();
            let mats_v = prim_materials(im, doc, &mats, &b, &[])?;
            let name = doc.label(ge, || "geometry".into());
            emit_mesh(im, doc, &mut cache, &name, ge, &mats_v, None, None)?;
            im.t.name(
                "DAE_UNINSTANCED_GEOMETRY",
                RIG_CAT_READ,
                RIG_SEV_INFO,
                "geometry not instanced in the scene imported as a mesh without a node",
                &name,
            );
        }
    }
    let unused_ctrl: Vec<String> = d
        .children_named(ROOT, "library_controllers")
        .flat_map(|l| d.children_named(l, "controller").collect::<Vec<_>>())
        .filter(|c| !cache.used_controllers.contains(c))
        .map(|c| doc.label(c, || "controller".into()))
        .collect();
    for n in unused_ctrl {
        im.t.name(
            "DAE_UNUSED_CONTROLLERS",
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "controllers not instanced in the scene dropped",
            &n,
        );
    }

    im.host.checkpoint(0.85, "nodes")?;
    let anim_at = nodes(im, doc, &g, &insts, &inst_mesh, &skels)?;
    im.host.checkpoint(0.9, "animations")?;
    anim::import(im, doc, &g, &skels, &cache, &anim_at)?;
    dropped(im, doc, &used_images);
    let summary = format!(
        "COLLADA {}: {} expanded node(s), {} mesh(es), {} skeleton(s), {} material(s)",
        d.attr(ROOT, "version").unwrap_or("?"),
        g.n(),
        variants.len(),
        skels.list.len(),
        mats.len()
    );
    im.w.report(RIG_CAT_READ, RIG_SEV_INFO, "DAE_READ", &summary);
    Ok(())
}

// ------------------------------------------------------------------ asset / space

fn asset(im: &mut Imp<'_>, doc: &Doc) -> R<()> {
    let d = &doc.dom;
    let version = d.attr(ROOT, "version").unwrap_or("").to_string();
    if !(version.starts_with("1.4") || version.starts_with("1.5")) {
        im.w.report(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "DAE_VERSION",
            &format!("COLLADA version '{version}' is not 1.4.x or 1.5.x; read as 1.4.1/1.5"),
        );
    }
    let a = d.child(ROOT, "asset");
    let unit_el = a.and_then(|a| d.child(a, "unit"));
    let mut unit = 1.0;
    if let Some(u) = unit_el.and_then(|u| d.attr(u, "meter")) {
        match u.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && v > 0.0 => unit = v,
            _ => im.w.report(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "DAE_UNIT_INVALID",
                &format!("<unit meter=\"{u}\"> is not a positive number; metres assumed"),
            ),
        }
    }
    let up_text = a
        .and_then(|a| d.child(a, "up_axis"))
        .map(|u| d.text(u).trim().to_string());
    let up = match up_text.as_deref() {
        None | Some("Y_UP") => "Y_UP",
        Some("Z_UP") => "Z_UP",
        Some("X_UP") => "X_UP",
        Some(other) => {
            im.w.report(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "DAE_UP_AXIS_INVALID",
                &format!("<up_axis>{other}</up_axis> is not X_UP, Y_UP or Z_UP; Y_UP assumed"),
            );
            "Y_UP"
        }
    };
    // COLLADA 1.4.1 §5 <up_axis>: X_UP = (right -Y, up +X), Z_UP = (right +X, up +Z, in -Y).
    let r = match up {
        "X_UP" => quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2),
        "Z_UP" => quat_from_axis_angle([1.0, 0.0, 0.0], -std::f64::consts::FRAC_PI_2),
        _ => bw_math::QUAT_IDENTITY,
    };
    im.c = Trs {
        t: [0.0; 3],
        r,
        s: [unit; 3],
    }
    .to_mat4();
    im.ci = mat4_inverse(&im.c).unwrap_or(IDENTITY);

    im.w.set_metadata("format", "\"dae\"")?;
    let axis = match up {
        "Z_UP" => Some("z"),
        "Y_UP" => Some("y"),
        _ => None,
    };
    if let Some(a) = axis {
        im.w.set_metadata("source_up_axis", &Value::from(a).to_string())?;
    }
    im.w.set_metadata("source_unit_scale_meters", &Value::from(unit).to_string())?;
    im.w.set_metadata("source_right_handed", "true")?;
    if up != "Y_UP" || (unit - 1.0).abs() > 1e-12 {
        im.w.report(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "DAE_SPACE_CONVERTED",
            &format!("converted from {up}, {unit} m per unit to Y-up metres"),
        );
    }

    let mut info = Map::new();
    info.insert("version".into(), version.into());
    info.insert("up_axis".into(), up.into());
    info.insert("unit_meter".into(), json!(unit));
    if let Some(n) = unit_el.and_then(|u| d.attr(u, "name")) {
        info.insert("unit_name".into(), n.into());
    }
    if let Some(a) = a {
        for c in d.children(a) {
            match d.name(c) {
                "contributor" => {
                    let mut ct = Map::new();
                    for f in d.children(c) {
                        let v = d.text(f).trim();
                        if !v.is_empty() {
                            ct.insert(d.name(f).to_string(), v.into());
                        }
                    }
                    if !ct.is_empty()
                        && let Some(v) = info
                            .entry("contributors")
                            .or_insert_with(|| Value::Array(Vec::new()))
                            .as_array_mut()
                    {
                        v.push(Value::Object(ct));
                    }
                }
                "created" | "modified" | "keywords" | "revision" | "subject" | "title" => {
                    let v = d.text(c).trim();
                    if !v.is_empty() {
                        info.insert(d.name(c).to_string(), v.into());
                    }
                }
                _ => {}
            }
        }
    }
    im.bag("dae:asset".into(), &Value::Object(info))?;

    // Nested <asset> unit/up_axis overrides are not applied.
    for e in d.descendants(ROOT) {
        if d.name(e) == "asset"
            && Some(e) != a
            && d.children(e)
                .any(|c| matches!(d.name(c), "unit" | "up_axis"))
        {
            let owner = d.parent(e).map_or("?", |p| d.name(p));
            im.t.name(
                "DAE_NESTED_ASSET_IGNORED",
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "<unit>/<up_axis> in a nested <asset> ignored (the document-level space is used)",
                owner,
            );
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ materials

/// `<material>` element → IR material index.
type Mats = HashMap<usize, i32>;

fn luminance(c: [f64; 4]) -> f64 {
    0.212671 * c[0] + 0.715160 * c[1] + 0.072169 * c[2]
}

/// A `<color>`, `<float>`, `<texture>` or `<param>` value of a common-profile slot.
fn slot_value(doc: &Doc, slot: usize) -> Result<Value, String> {
    let d = &doc.dom;
    let mut out = Map::new();
    for c in d.children(slot) {
        match d.name(c) {
            "color" => {
                let v = floats(d.text(c))?;
                if v.len() < 3 || v.iter().any(|x| !x.is_finite()) {
                    return Err(format!(
                        "<{}><color> needs 3 or 4 finite numbers",
                        d.name(slot)
                    ));
                }
                out.insert(
                    "color".into(),
                    json!([v[0], v[1], v[2], v.get(3).copied().unwrap_or(1.0)]),
                );
            }
            "float" => {
                let v = floats(d.text(c))?;
                if let Some(x) = v.first().filter(|x| x.is_finite()) {
                    out.insert("float".into(), json!(x));
                }
            }
            "texture" => {
                out.insert("texture".into(), d.attr(c, "texture").unwrap_or("").into());
                if let Some(tc) = d.attr(c, "texcoord") {
                    out.insert("texcoord".into(), tc.into());
                }
            }
            "param" => {
                out.insert("param".into(), d.attr(c, "ref").unwrap_or("").into());
            }
            _ => {}
        }
    }
    if let Some(o) = d.attr(slot, "opaque") {
        out.insert("opaque".into(), o.into());
    }
    Ok(Value::Object(out))
}

fn color_of(v: &Value) -> Option<[f64; 4]> {
    let a = v.get("color")?.as_array()?;
    let f = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(1.0);
    Some([f(0), f(1), f(2), f(3)])
}

/// The image a `<texture texture="…">` reaches: sampler → surface → image
/// (1.4.1), sampler → instance_image (1.5), or an image id directly.
fn texture_ref(doc: &Doc, effect: usize, sampler: &str) -> TexRef {
    let d = &doc.dom;
    let mut sampler_el = None;
    let newparam = |sid: &str| {
        d.descendants(effect)
            .into_iter()
            .find(|&e| d.name(e) == "newparam" && d.attr(e, "sid") == Some(sid))
    };
    let mut name = sampler.to_string();
    if let Some(np) = newparam(sampler) {
        let s2d = d.children(np).find(|&c| d.name(c).starts_with("sampler"));
        if let Some(s) = s2d {
            sampler_el = Some(s);
            if let Some(url) = d.child(s, "instance_image").and_then(|i| d.attr(i, "url")) {
                name = url.trim_start_matches('#').to_string();
            } else if let Some(src) = d.child(s, "source").map(|e| d.text(e).trim().to_string())
                && let Some(surf) = newparam(&src).and_then(|p| d.child(p, "surface"))
                && let Some(init) = d.child(surf, "init_from")
            {
                name = d.text(init).trim().to_string();
            }
        }
    }
    let image = doc.by_id(&name).filter(|&i| d.name(i) == "image");
    TexRef {
        name: image.map_or_else(|| name.clone(), |i| doc.label(i, || name.clone())),
        image,
        sampler: sampler_el,
    }
}

/// What a `<texture>` reaches.
struct TexRef {
    /// Image label (or the unresolved name).
    name: String,
    image: Option<usize>,
    /// The `<sampler2D>` element, for wrap and filter modes.
    sampler: Option<usize>,
}

/// Imported images and the `<image>` elements that were used.
#[derive(Default)]
struct Images {
    handles: HashMap<usize, Option<i32>>,
    used: BTreeSet<usize>,
}

/// Import one `<image>`: a hex payload (`<init_from><hex>` or 1.4 `<data>`)
/// or a file read relative to the `.dae`. Paths are untrusted (URLs, drive
/// paths, absolute paths and `..` are rejected, `DAE_IMAGE_PATH_REJECTED`);
/// an unreadable file keeps a pixel-less image (`DAE_IMAGE_MISSING`).
fn image_handle(im: &mut Imp<'_>, doc: &Doc, st: &mut Images, img: usize) -> R<Option<i32>> {
    if let Some(&h) = st.handles.get(&img) {
        return Ok(h);
    }
    let d = &doc.dom;
    let label = doc.label(img, || "image".into());
    let init = d.child(img, "init_from");
    let hex = init.and_then(|i| d.child(i, "hex")).or_else(|| d.child(img, "data"));
    let h = if let Some(hx) = hex {
        match tex::hex_decode(d.text(hx)) {
            Some(bytes) if !bytes.is_empty() => {
                let fmt = d.attr(hx, "format").unwrap_or("");
                let mime = tex::mime_for(&format!("x.{fmt}"), &bytes).to_string();
                im.t.add("DAE_IMAGES_READ", RIG_CAT_READ, RIG_SEV_INFO, "image(s) read (kept encoded, never decoded)", 1);
                Some(im.w.add_image(&ImageInfo { name: label, mime_type: mime, data: &bytes, uri: None })?)
            }
            _ => {
                im.t.name("DAE_IMAGE_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "images with an empty or invalid hex payload or no <init_from> dropped", &label);
                None
            }
        }
    } else {
        let path = init.map(|i| d.child(i, "ref").map_or_else(|| d.text(i), |r| d.text(r)).trim().to_string());
        match path.as_deref().map(tex::safe_rel) {
            None | Some(Err("empty path")) => {
                im.t.name("DAE_IMAGE_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "images with an empty or invalid hex payload or no <init_from> dropped", &label);
                None
            }
            Some(Err(why)) => {
                im.t.name(
                    "DAE_IMAGE_PATH_REJECTED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "image paths that are absolute, URLs, drive paths or escape the model directory are never read; the images are dropped",
                    &format!("{label}: {} ({why})", path.as_deref().unwrap_or("").chars().take(200).collect::<String>()),
                );
                None
            }
            Some(Ok(rel)) => {
                let full = im.dir.join(&rel).to_string_lossy().into_owned();
                let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
                Some(match im.host.read_file(&full) {
                    Ok(bytes) => {
                        im.t.add("DAE_IMAGES_READ", RIG_CAT_READ, RIG_SEV_INFO, "image(s) read (kept encoded, never decoded)", 1);
                        let mime = tex::mime_for(&name, &bytes).to_string();
                        im.w.add_image(&ImageInfo { name, mime_type: mime, data: &bytes, uri: Some(rel) })?
                    }
                    Err(_) => {
                        im.t.name("DAE_IMAGE_MISSING", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "image files that could not be read; the images are kept without pixels", &rel);
                        let mime = tex::mime_for(&name, &[]).to_string();
                        im.w.add_image(&ImageInfo { name, mime_type: mime, data: &[], uri: Some(rel) })?
                    }
                })
            }
        }
    };
    if h.is_some() {
        st.used.insert(img);
    }
    st.handles.insert(img, h);
    Ok(h)
}

fn wrap_code(im: &mut Imp<'_>, v: Option<&str>) -> u32 {
    match v.map(str::trim) {
        Some("MIRROR") => RIG_WRAP_MIRRORED_REPEAT,
        Some("CLAMP") => RIG_WRAP_CLAMP_TO_EDGE,
        Some("BORDER") => {
            im.t.add("DAE_WRAP_BORDER_APPROXIMATED", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "BORDER wrapping approximated by ClampToEdge (the IR has no border colour)", 1);
            RIG_WRAP_CLAMP_TO_EDGE
        }
        _ => RIG_WRAP_REPEAT,
    }
}

/// COLLADA `minfilter` / `magfilter` → ABI code; `mag` collapses mipmap modes.
fn filter_code(v: Option<&str>, mag: bool) -> u32 {
    let Some(v) = v.map(str::trim) else { return RIG_FILTER_UNSET };
    match (v, mag) {
        ("NEAREST", _) => RIG_FILTER_NEAREST,
        ("LINEAR", _) => RIG_FILTER_LINEAR,
        (v, true) if v.starts_with("NEAREST") => RIG_FILTER_NEAREST,
        (v, true) if v.starts_with("LINEAR") => RIG_FILTER_LINEAR,
        ("NEAREST_MIPMAP_NEAREST", _) => RIG_FILTER_NEAREST_MIPMAP_NEAREST,
        ("LINEAR_MIPMAP_NEAREST", _) => RIG_FILTER_LINEAR_MIPMAP_NEAREST,
        ("NEAREST_MIPMAP_LINEAR", _) => RIG_FILTER_NEAREST_MIPMAP_LINEAR,
        ("LINEAR_MIPMAP_LINEAR", _) => RIG_FILTER_LINEAR_MIPMAP_LINEAR,
        _ => RIG_FILTER_UNSET,
    }
}

/// The COLLADA `set` a `texcoord` semantic reads through one
/// `<instance_material>`'s `<bind_vertex_input>`; `None` without a binding.
fn bound_set(doc: &Doc, inst_material: Option<usize>, texcoord: Option<&str>) -> Option<u32> {
    let d = &doc.dom;
    let tc = texcoord.filter(|s| !s.is_empty())?;
    let b = d
        .children_named(inst_material?, "bind_vertex_input")
        .find(|&b| d.attr(b, "semantic") == Some(tc) && d.attr(b, "input_semantic").is_none_or(|s| s == "TEXCOORD"))?;
    Some(d.attr(b, "input_set").and_then(|s| s.trim().parse().ok()).unwrap_or(0))
}

/// Where one effect texture goes.
struct Pending {
    slot: u32,
    /// `<texture texture>` name and `texcoord` semantic.
    tex: String,
    texcoord: Option<String>,
    /// Effect slot name, for messages.
    from: &'static str,
}

/// An imported texture of a material; `desc.uv_set` is set per use.
#[derive(Clone)]
struct MatTex {
    slot: u32,
    desc: RigTextureDesc,
    texcoord: Option<String>,
    who: String,
}

/// What a material needs to be rebuilt with other UV sets.
#[derive(Clone)]
struct MatInfo {
    name: String,
    base: [f32; 4],
    ext: Option<RigMaterialExt>,
    bag: Option<Value>,
    textures: Vec<MatTex>,
    /// IR UV sets the handle's textures currently read (`None`: not used yet).
    applied: Option<Vec<u32>>,
}

fn apply_texture(
    im: &mut Imp<'_>,
    doc: &Doc,
    st: &mut Images,
    effect: usize,
    h: i32,
    mname: &str,
    p: &Pending,
) -> R<Option<MatTex>> {
    let d = &doc.dom;
    let r = texture_ref(doc, effect, &p.tex);
    let who = format!("{mname}.{} -> {}", p.from, r.name);
    let Some(img_el) = r.image else {
        im.t.name("DAE_TEXTURES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture references that reach no <image> dropped", &who);
        return Ok(None);
    };
    let Some(img) = image_handle(im, doc, st, img_el)? else {
        im.t.name("DAE_TEXTURES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture references whose image could not be imported dropped", &who);
        return Ok(None);
    };
    // The UV set is chosen per mesh primitive (`material_for_prim`).
    let mut t = RigTextureDesc::new(img);
    if let Some(s) = r.sampler {
        let text = |n: &str| d.child(s, n).map(|e| d.text(e).trim().to_string());
        t.wrap_u = wrap_code(im, text("wrap_s").as_deref());
        t.wrap_v = wrap_code(im, text("wrap_t").as_deref());
        t.mag_filter = filter_code(text("magfilter").as_deref(), true);
        t.min_filter = filter_code(text("minfilter").as_deref(), false);
    }
    match im.w.set_material_texture(h, p.slot, &t) {
        Ok(()) => {
            im.t.add("DAE_TEXTURES_READ", RIG_CAT_READ, RIG_SEV_INFO, "texture reference(s) mapped to material slots", 1);
            if p.slot == RIG_TEX_NORMAL {
                im.t.name("DAE_BUMP_AS_NORMAL", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "bump textures imported as tangent-space normal maps (COLLADA does not say whether they hold heights or normals)", &who);
            }
            Ok(Some(MatTex { slot: p.slot, desc: t, texcoord: p.texcoord.clone(), who }))
        }
        Err(RIG_ERR_INVALID) => {
            im.t.name("DAE_TEXTURE_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture references the IR rejects dropped", &who);
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The material handle a primitive uses. A texture's UV set is the IR set
/// index of the COLLADA `set` its texcoord is bound to: the position of that
/// set among the primitive's TEXCOORD inputs. The material is re-pointed in
/// place on first use; a later primitive that needs other IR sets gets a
/// copy of the material. A set the primitive does not have reads set 0
/// (`DAE_TEXTURE_UV_SET`).
fn material_for_prim(im: &mut Imp<'_>, doc: &Doc, el: usize, h: i32, inst_material: Option<usize>, p: &geom::Prim) -> R<i32> {
    let Some(info) = im.mat_info.get(&el) else { return Ok(h) };
    if info.textures.is_empty() {
        return Ok(h);
    }
    let keys: Vec<(Option<String>, String)> = info.textures.iter().map(|t| (t.texcoord.clone(), t.who.clone())).collect();
    let mut sets = Vec::with_capacity(keys.len());
    for (tc, who) in &keys {
        sets.push(match bound_set(doc, inst_material, tc.as_deref()) {
            None => 0,
            Some(s) => match p.uv_sets.iter().position(|&x| x == s) {
                Some(i) => i as u32,
                None => {
                    im.t.name("DAE_TEXTURE_UV_SET", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "textures bound to a TEXCOORD set the mesh does not have read UV set 0", &format!("{who} (set {s})"));
                    0
                }
            },
        });
    }
    let Some(info) = im.mat_info.get(&el).cloned() else { return Ok(h) };
    let set_all = |im: &mut Imp<'_>, m: i32| -> R<()> {
        for (t, &s) in info.textures.iter().zip(&sets) {
            im.w.set_material_texture(m, t.slot, &RigTextureDesc { uv_set: s, ..t.desc })?;
        }
        Ok(())
    };
    match &info.applied {
        None => {
            set_all(im, h)?;
            if let Some(i) = im.mat_info.get_mut(&el) {
                i.applied = Some(sets);
            }
            Ok(h)
        }
        Some(a) if *a == sets => Ok(h),
        Some(_) => {
            if let Some(&v) = im.mat_variants.get(&(el, sets.clone())) {
                return Ok(v);
            }
            let v = im.w.add_material(&info.name, info.base, 0.0, 1.0)?;
            if let Some(e) = &info.ext {
                im.w.set_material_ext(v, e)?;
            }
            set_all(im, v)?;
            if let Some(b) = &info.bag {
                im.bag(format!("dae:material:{v}"), b)?;
            }
            im.t.name("DAE_MATERIAL_UV_VARIANT", RIG_CAT_CONVERTED, RIG_SEV_INFO, "materials copied because meshes bind their textures to different IR UV sets", &info.name);
            im.mat_variants.insert((el, sets), v);
            Ok(v)
        }
    }
}

fn materials(im: &mut Imp<'_>, doc: &Doc) -> R<(Mats, BTreeSet<usize>)> {
    let d = &doc.dom;
    let mut out = Mats::new();
    let mut used_effects = BTreeSet::new();
    let mut images = Images::default();
    let list: Vec<usize> = d
        .children_named(ROOT, "library_materials")
        .flat_map(|l| d.children_named(l, "material").collect::<Vec<_>>())
        .collect();
    for m in list {
        let name = doc.label(m, || format!("material_{}", out.len()));
        let effect = d
            .child(m, "instance_effect")
            .and_then(|i| d.attr(i, "url"))
            .and_then(|u| doc.url(u).ok())
            .filter(|&e| d.name(e) == "effect");
        let mut base = [1.0f32; 4];
        let mut props = Map::new();
        let mut pending: Vec<Pending> = Vec::new();
        let mut ext = RigMaterialExt::default();
        let mut ext_set = false;
        match effect {
            None => im.t.name(
                "DAE_MATERIAL_NO_EFFECT",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "material without a resolvable <instance_effect>; white base colour used",
                &name,
            ),
            Some(e) => {
                used_effects.insert(e);
                props.insert("effect".into(), d.attr(e, "id").unwrap_or("").into());
                for p in d
                    .children(e)
                    .filter(|&c| d.name(c).starts_with("profile_") && d.name(c) != "profile_COMMON")
                {
                    im.t.name(
                        "DAE_EFFECT_PROFILES_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "non-common effect profiles (GLSL, CG, GLES, BRIDGE) dropped",
                        d.name(p),
                    );
                }
                // `<bump>` (extra technique) and `<double_sided>` (vendor extras).
                for x in d.descendants(e) {
                    match d.name(x) {
                        "bump" => {
                            if let Some(t) = d.child(x, "texture") {
                                pending.push(Pending {
                                    slot: RIG_TEX_NORMAL,
                                    tex: d.attr(t, "texture").unwrap_or("").to_string(),
                                    texcoord: d.attr(t, "texcoord").map(str::to_string),
                                    from: "bump",
                                });
                            }
                        }
                        "double_sided" if matches!(d.text(x).trim(), "1" | "true") => {
                            ext.double_sided = 1;
                            ext_set = true;
                        }
                        _ => {}
                    }
                }
                let shade = d.path(e, &["profile_COMMON", "technique"]).and_then(|tq| {
                    d.children(tq)
                        .find(|&c| matches!(d.name(c), "constant" | "lambert" | "phong" | "blinn"))
                });
                match shade {
                    None => im.t.name(
                        "DAE_MATERIAL_NO_COMMON_PROFILE",
                        RIG_CAT_WARNING,
                        RIG_SEV_LOW,
                        "effect without a common-profile shading technique; white base colour used",
                        &name,
                    ),
                    Some(s) => {
                        let model = d.name(s).to_string();
                        let mut params = Map::new();
                        let color_slot = if model == "constant" {
                            "emission"
                        } else {
                            "diffuse"
                        };
                        for c in d.children(s) {
                            let v = slot_value(doc, c).map_err(|msg| {
                                im.fail("DAE_EFFECT", format!("material '{name}': {msg}"))
                            })?;
                            if let Some(tex) = v.get("texture").and_then(Value::as_str) {
                                let slot = match d.name(c) {
                                    n if n == color_slot => Some((RIG_TEX_BASE_COLOR, color_slot)),
                                    "emission" => Some((RIG_TEX_EMISSIVE, "emission")),
                                    _ => None,
                                };
                                match slot {
                                    Some((slot, from)) => {
                                        if slot == RIG_TEX_EMISSIVE {
                                            ext.emissive_factor = [1.0; 3];
                                            ext_set = true;
                                        }
                                        pending.push(Pending {
                                            slot,
                                            tex: tex.to_string(),
                                            texcoord: v.get("texcoord").and_then(Value::as_str).map(str::to_string),
                                            from,
                                        });
                                    }
                                    None => {
                                        let img = texture_ref(doc, e, tex).name;
                                        im.t.name("DAE_TEXTURES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture references in slots the IR has no texture for (specular, ambient, reflective, transparent, ...) dropped", &format!("{name}.{} -> {img}", d.name(c)));
                                    }
                                }
                            }
                            params.insert(d.name(c).to_string(), v);
                        }
                        match params.get(color_slot).and_then(color_of) {
                            Some(c) => base = [c[0] as f32, c[1] as f32, c[2] as f32, 1.0],
                            None if params
                                .get(color_slot)
                                .is_some_and(|v| v.get("texture").is_some()) => {}
                            None => im.t.name(
                                "DAE_MATERIAL_DEFAULT_COLOR",
                                RIG_CAT_WARNING,
                                RIG_SEV_LOW,
                                "no base colour in the effect; white used",
                                &name,
                            ),
                        }
                        // Opacity (COLLADA 1.4.1 §7 "Determining Transparency"; A_ZERO/RGB_ONE from 1.5).
                        let tf = params
                            .get("transparency")
                            .and_then(|v| v.get("float"))
                            .and_then(Value::as_f64)
                            .unwrap_or(1.0);
                        let tr = params.get("transparent");
                        let opacity = match tr.and_then(color_of) {
                            Some(tc) => match tr.and_then(|v| v.get("opaque")).and_then(Value::as_str).unwrap_or("A_ONE") {
                                "RGB_ZERO" => 1.0 - tf * luminance(tc),
                                "A_ZERO" => 1.0 - tc[3] * tf,
                                "RGB_ONE" => luminance(tc) * tf,
                                _ => tc[3] * tf,
                            },
                            None => {
                                if tr.is_none() && (tf - 1.0).abs() > 1e-9 && params.contains_key("transparency") {
                                    im.t.name("DAE_TRANSPARENCY_IGNORED", RIG_CAT_WARNING, RIG_SEV_LOW, "<transparency> without <transparent> has no defined effect; kept in the bag only", &name);
                                }
                                1.0
                            }
                        }
                        .clamp(0.0, 1.0);
                        if opacity < 1.0 {
                            ext.alpha_mode = RIG_ALPHA_BLEND;
                            ext_set = true;
                            im.t.name(
                                "DAE_TRANSPARENCY_TO_ALPHA",
                                RIG_CAT_CONVERTED,
                                RIG_SEV_INFO,
                                "<transparent>/<transparency> converted to base-colour alpha",
                                &name,
                            );
                        }
                        base[3] = opacity as f32;
                        im.t.name("DAE_SHADING_TO_BASE_COLOR", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "common-profile shading mapped to base colour/alpha only (metallic 0, roughness 1); all parameters kept in dae:material:*", &name);
                        props.insert("shading".into(), model.into());
                        props.insert("params".into(), Value::Object(params));
                    }
                }
            }
        }
        let h = im.w.add_material(&name, base, 0.0, 1.0)?;
        let mut textures = Vec::new();
        if let Some(e) = effect {
            for p in &pending {
                textures.extend(apply_texture(im, doc, &mut images, e, h, &name, p)?);
            }
        }
        if ext_set {
            im.w.set_material_ext(h, &ext)?;
        }
        let bag = (!props.is_empty()).then_some(Value::Object(props));
        if let Some(b) = &bag {
            im.bag(format!("dae:material:{h}"), b)?;
        }
        im.mat_info.insert(m, MatInfo { name: name.clone(), base, ext: ext_set.then_some(ext), bag, textures, applied: None });
        out.insert(m, h);
    }
    for e in d
        .children_named(ROOT, "library_effects")
        .flat_map(|l| d.children_named(l, "effect").collect::<Vec<_>>())
    {
        if !used_effects.contains(&e) {
            im.t.name(
                "DAE_UNUSED_EFFECTS",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "effects no material uses dropped",
                &doc.label(e, || "effect".into()),
            );
        }
    }
    Ok((out, images.used))
}

// ------------------------------------------------------------------ scene graph

struct Graph {
    x: Vec<XNode>,
    /// Canonical-space local and world matrices.
    local: Vec<Mat4>,
    world: Vec<Mat4>,
}

impl Graph {
    fn new(im: &Imp<'_>, x: Vec<XNode>) -> Self {
        let local: Vec<Mat4> = x.iter().map(|n| im.conj(&n.local)).collect();
        let mut world: Vec<Mat4> = Vec::with_capacity(x.len());
        for (i, n) in x.iter().enumerate() {
            world.push(match n.parent {
                Some(p) => mat4_mul(&world[p], &local[i]),
                None => local[i],
            });
        }
        Self { x, local, world }
    }
    fn n(&self) -> usize {
        self.x.len()
    }
    fn is_under(&self, mut x: usize, root: usize) -> bool {
        loop {
            if x == root {
                return true;
            }
            match self.x[x].parent {
                Some(p) => x = p,
                None => return false,
            }
        }
    }
}

// ------------------------------------------------------------------ controllers

struct SkinData {
    name: String,
    /// The `<morph>` controller the skin deforms, if any.
    morph: Option<usize>,
    geom: usize,
    bsm: Mat4,
    joints: Vec<String>,
    idref: bool,
    ibm: Vec<Mat4>,
    /// Per POSITION index: (joint index or -1 for the bind shape, weight).
    infl: Vec<Vec<(i64, f64)>>,
}

struct MorphData {
    relative: bool,
    /// (target geometry, default weight)
    targets: Vec<(usize, f32)>,
    /// MORPH_TARGET / MORPH_WEIGHT index of each target.
    src: Vec<usize>,
    /// Entries of the MORPH_TARGET source.
    weight_count: usize,
}

/// (IR mesh, IR morph index per controller target).
type MorphPlacement = (i32, Vec<Option<usize>>);

#[derive(Default)]
struct Cache {
    geoms: HashMap<usize, Option<Built>>,
    skins: HashMap<usize, Option<SkinData>>,
    morphs: HashMap<usize, Option<MorphData>>,
    used_controllers: BTreeSet<usize>,
    /// Unresolved joints so far: (joint name), indexed by `BoneRef::Virtual`.
    virtuals: Vec<String>,
    /// Morph controller → (IR mesh, IR morph index per controller target)
    /// of every mesh it was emitted into.
    morph_meshes: BTreeMap<usize, Vec<MorphPlacement>>,
}

impl Cache {
    fn geometry(&mut self, im: &mut Imp<'_>, doc: &Doc, g: usize) -> R<Option<&Built>> {
        if let Entry::Vacant(slot) = self.geoms.entry(g) {
            slot.insert(geom::build(doc, g, &mut im.t).map_err(|m| im.fail("DAE_GEOMETRY", m))?);
        }
        Ok(self.geoms.get(&g).and_then(Option::as_ref))
    }
}

fn source_at(im: &mut Imp<'_>, doc: &Doc, url: &str, what: &str) -> R<Source> {
    match doc.url(url) {
        Ok(e) if doc.dom.name(e) == "source" => {
            Source::load(doc, e).map_err(|m| im.fail("DAE_CONTROLLER", m))
        }
        _ => Err(im.fail(
            "DAE_CONTROLLER",
            format!("{what} source '{url}' does not name a <source>"),
        )),
    }
}

fn parse_morph(im: &mut Imp<'_>, doc: &Doc, ctrl: usize, m: usize) -> R<Option<MorphData>> {
    let d = &doc.dom;
    let name = doc.label(ctrl, || "controller".into());
    let relative = d.attr(m, "method").is_some_and(|v| v.trim() == "RELATIVE");
    let Some(tg) = d.child(m, "targets") else {
        return Err(im.fail("DAE_CONTROLLER", format!("morph '{name}' has no <targets>")));
    };
    let ins = inputs(d, tg).map_err(|e| im.fail("DAE_CONTROLLER", e))?;
    let Some(ti) = ins.iter().find(|i| i.semantic == "MORPH_TARGET") else {
        return Err(im.fail(
            "DAE_CONTROLLER",
            format!("morph '{name}' has no MORPH_TARGET input"),
        ));
    };
    let ts = source_at(im, doc, &ti.source, "MORPH_TARGET")?;
    let ws = match ins.iter().find(|i| i.semantic == "MORPH_WEIGHT") {
        Some(wi) => Some(source_at(im, doc, &wi.source, "MORPH_WEIGHT")?),
        None => None,
    };
    let mut targets = Vec::new();
    let mut src = Vec::new();
    for k in 0..ts.count {
        let Some(id) = ts.name(k) else {
            return Err(im.fail(
                "DAE_CONTROLLER",
                format!("morph '{name}': MORPH_TARGET source is not a Name/IDREF array"),
            ));
        };
        let w = ws
            .as_ref()
            .filter(|s| k < s.count)
            .map_or(0.0, |s| s.float(k, 0)) as f32;
        match doc.by_id(id).filter(|&e| d.name(e) == "geometry") {
            Some(g) => {
                targets.push((g, if w.is_finite() { w } else { 0.0 }));
                src.push(k);
            }
            None => im.t.name(
                "DAE_MORPH_TARGET_MISSING",
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "morph target that names no geometry dropped",
                id,
            ),
        }
    }
    Ok(Some(MorphData { relative, targets, src, weight_count: ts.count }))
}

fn parse_skin(im: &mut Imp<'_>, doc: &Doc, ctrl: usize, s: usize) -> R<Option<SkinData>> {
    let d = &doc.dom;
    let name = doc.label(ctrl, || "controller".into());
    let err = |im: &mut Imp<'_>, m: String| im.fail("DAE_SKIN", format!("skin '{name}': {m}"));
    let src = d.attr(s, "source").unwrap_or("");
    let (geom, morph) = match doc.url(src) {
        Ok(e) if d.name(e) == "geometry" => (e, None),
        Ok(e) if d.name(e) == "controller" => match d.child(e, "morph") {
            Some(m) => {
                let base = d
                    .attr(m, "source")
                    .and_then(|u| doc.url(u).ok())
                    .filter(|&g| d.name(g) == "geometry");
                match base {
                    Some(g) => (g, Some(e)),
                    None => return Err(err(im, "its morph's source is not a geometry".into())),
                }
            }
            None => {
                im.t.name(
                    "DAE_NESTED_SKIN_DROPPED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "skin of a skin controller dropped (unsupported chain)",
                    &name,
                );
                return Ok(None);
            }
        },
        _ => {
            return Err(err(
                im,
                format!("source '{src}' is not a geometry or morph controller of this document"),
            ));
        }
    };
    let bsm = match d.child(s, "bind_shape_matrix") {
        Some(b) => {
            let v = floats(d.text(b)).map_err(|m| err(im, m))?;
            if v.len() != 16 || v.iter().any(|x| !x.is_finite()) {
                return Err(err(im, "bind_shape_matrix needs 16 finite numbers".into()));
            }
            mat_from_row_major(&v)
        }
        None => IDENTITY,
    };
    let Some(je) = d.child(s, "joints") else {
        return Err(err(im, "no <joints>".into()));
    };
    let jin = inputs(d, je).map_err(|m| err(im, m))?;
    let Some(ji) = jin.iter().find(|i| i.semantic == "JOINT") else {
        return Err(err(im, "<joints> has no JOINT input".into()));
    };
    let js = source_at(im, doc, &ji.source, "JOINT")?;
    let idref = doc
        .url(&ji.source)
        .ok()
        .is_some_and(|e| d.children(e).any(|c| d.name(c) == "IDREF_array"));
    let mut joints = Vec::with_capacity(js.count);
    for k in 0..js.count {
        match js.name(k) {
            Some(n) => joints.push(n.to_string()),
            None => return Err(err(im, "JOINT source is not a Name/IDREF array".into())),
        }
    }
    let ibm = match jin.iter().find(|i| i.semantic == "INV_BIND_MATRIX") {
        Some(ii) => {
            let ms = source_at(im, doc, &ii.source, "INV_BIND_MATRIX")?;
            if ms.count < joints.len() || !ms.is_float() {
                return Err(err(
                    im,
                    format!(
                        "{} inverse bind matrices for {} joints",
                        ms.count,
                        joints.len()
                    ),
                ));
            }
            let mut v = Vec::with_capacity(joints.len());
            for k in 0..joints.len() {
                match ms.matrix(k) {
                    Some(m) => v.push(m),
                    None => {
                        return Err(err(
                            im,
                            "INV_BIND_MATRIX source does not hold 16 floats per joint".into(),
                        ));
                    }
                }
            }
            v
        }
        None => {
            im.t.name(
                "DAE_IBM_MISSING",
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "skin without INV_BIND_MATRIX; bind poses taken from the scene's rest pose",
                &name,
            );
            Vec::new()
        }
    };

    let Some(vw) = d.child(s, "vertex_weights") else {
        return Err(err(im, "no <vertex_weights>".into()));
    };
    let vin = inputs(d, vw).map_err(|m| err(im, m))?;
    let count = attr_usize(d, vw, "count")
        .map_err(|m| err(im, m))?
        .unwrap_or(0);
    let stride = vin.iter().map(|i| i.offset).max().map_or(0, |m| m + 1);
    let (Some(vj), Some(vwi)) = (
        vin.iter().find(|i| i.semantic == "JOINT"),
        vin.iter().find(|i| i.semantic == "WEIGHT"),
    ) else {
        return Err(err(
            im,
            "<vertex_weights> needs JOINT and WEIGHT inputs".into(),
        ));
    };
    let wsrc = source_at(im, doc, &vwi.source, "WEIGHT")?;
    if !wsrc.is_float() {
        return Err(err(im, "WEIGHT source is not a float array".into()));
    }
    // JOINT indices of <vertex_weights> index its own JOINT source.
    let jmap: Option<Vec<usize>> = if doc.url(&vj.source) == doc.url(&ji.source) {
        None
    } else {
        let other = source_at(im, doc, &vj.source, "JOINT")?;
        let mut m = Vec::with_capacity(other.count);
        for k in 0..other.count {
            let n = other.name(k).unwrap_or("");
            match joints.iter().position(|j| j == n) {
                Some(p) => m.push(p),
                None => {
                    return Err(err(
                        im,
                        format!("<vertex_weights> joint '{n}' is not in <joints>"),
                    ));
                }
            }
        }
        Some(m)
    };
    let vcount = d
        .child(vw, "vcount")
        .map_or(Ok(Vec::new()), |e| uints(d.text(e)))
        .map_err(|m| err(im, m))?;
    let v = d
        .child(vw, "v")
        .map_or(Ok(Vec::new()), |e| ints(d.text(e)))
        .map_err(|m| err(im, m))?;
    if vcount.len() != count {
        return Err(err(
            im,
            format!("<vcount> has {} entries for count {count}", vcount.len()),
        ));
    }
    let total: u64 = vcount.iter().map(|&c| c as u64).sum();
    if total.checked_mul(stride as u64) != Some(v.len() as u64) {
        return Err(err(
            im,
            format!(
                "<v> has {} values; <vcount> needs {total} influence(s) of {stride}",
                v.len()
            ),
        ));
    }
    let mut infl = Vec::with_capacity(count);
    let mut at = 0usize;
    for &c in &vcount {
        let mut one = Vec::with_capacity(c as usize);
        for _ in 0..c {
            let j = v[at + vj.offset];
            let wi = v[at + vwi.offset];
            at += stride;
            let j = match j {
                -1 => -1,
                j if j >= 0 && (j as usize) < jmap.as_ref().map_or(joints.len(), Vec::len) => {
                    jmap.as_ref().map_or(j, |m| m[j as usize] as i64)
                }
                j => return Err(err(im, format!("joint index {j} out of range"))),
            };
            if wi < 0 || wi as usize >= wsrc.count {
                return Err(err(
                    im,
                    format!("weight index {wi} >= WEIGHT count {}", wsrc.count),
                ));
            }
            one.push((j, wsrc.float(wi as usize, 0)));
        }
        infl.push(one);
    }
    Ok(Some(SkinData {
        name,
        morph,
        geom,
        bsm,
        joints,
        idref,
        ibm,
        infl,
    }))
}

/// Parse a controller once; `(skin, morph)` element of the controller.
fn controller(im: &mut Imp<'_>, doc: &Doc, cache: &mut Cache, ctrl: usize) -> R<()> {
    let d = &doc.dom;
    if cache.used_controllers.contains(&ctrl) {
        return Ok(());
    }
    cache.used_controllers.insert(ctrl);
    if let Some(s) = d.child(ctrl, "skin") {
        let sk = parse_skin(im, doc, ctrl, s)?;
        if let Some(m) = sk.as_ref().and_then(|s| s.morph) {
            cache.used_controllers.insert(m);
            if let Entry::Vacant(slot) = cache.morphs.entry(m) {
                let me = d.child(m, "morph").unwrap_or(m);
                slot.insert(parse_morph(im, doc, m, me)?);
            }
        }
        cache.skins.insert(ctrl, sk);
    } else if let Some(m) = d.child(ctrl, "morph") {
        let md = parse_morph(im, doc, ctrl, m)?;
        cache.morphs.insert(ctrl, md);
    } else {
        im.t.name(
            "DAE_CONTROLLER_KIND_DROPPED",
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "controller that is neither <skin> nor <morph> dropped",
            &doc.label(ctrl, || "controller".into()),
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ instances

#[derive(Debug, Clone)]
enum Kind {
    Geometry(usize),
    /// Morph controller (no skin).
    Morph {
        ctrl: usize,
        geom: usize,
    },
    /// Skin controller; `joints[j]` is the resolved bone source of joint j.
    Skin {
        ctrl: usize,
        joints: Vec<BoneRef>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BoneRef {
    Node(usize),
    /// An unresolved joint (index into the skeleton builder's virtual list).
    Virtual(usize),
}

#[derive(Debug, Clone)]
struct Inst {
    kind: Kind,
    /// symbol → material element, and the `<instance_material>` element
    /// (its `<bind_vertex_input>` children bind texcoord semantics).
    bind: Vec<Bind>,
}

type Bind = (String, Option<usize>, usize);

fn bindings(doc: &Doc, inst: usize) -> Vec<Bind> {
    let d = &doc.dom;
    let Some(tc) = d.path(inst, &["bind_material", "technique_common"]) else {
        return Vec::new();
    };
    d.children_named(tc, "instance_material")
        .map(|im| {
            let sym = d.attr(im, "symbol").unwrap_or("").to_string();
            let target = d
                .attr(im, "target")
                .and_then(|u| doc.url(u).ok())
                .filter(|&m| d.name(m) == "material");
            (sym, target, im)
        })
        .collect()
}

fn instances(im: &mut Imp<'_>, doc: &Doc, g: &Graph, x: usize, cache: &mut Cache) -> R<Vec<Inst>> {
    let d = &doc.dom;
    let e = g.x[x].elem;
    let mut out = Vec::new();
    for c in d.children(e) {
        let kind = d.name(c);
        match kind {
            "instance_geometry" | "instance_controller" => {}
            "instance_camera" | "instance_light" => {
                im.t.name(
                    "DAE_NODE_INSTANCES_DROPPED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "camera/light instances on nodes dropped",
                    kind,
                );
                continue;
            }
            _ => continue,
        }
        let url = d.attr(c, "url").unwrap_or("");
        let target = match doc.url(url) {
            Ok(t) => t,
            Err(UrlErr::External) => {
                im.t.name(
                    "DAE_EXTERNAL_REFERENCE_DROPPED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "reference to another document not followed",
                    url,
                );
                continue;
            }
            Err(UrlErr::Missing) => {
                im.t.name(
                    "DAE_MISSING_REFERENCE",
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "reference to an id that does not exist ignored",
                    url,
                );
                continue;
            }
        };
        let bind = bindings(doc, c);
        let k = match (kind, d.name(target)) {
            ("instance_geometry", "geometry") => Kind::Geometry(target),
            ("instance_controller", "controller") => {
                controller(im, doc, cache, target)?;
                if let Some(Some(sk)) = cache.skins.get(&target) {
                    let joints = resolve_joints(im, doc, g, c, sk, &mut cache.virtuals);
                    Kind::Skin {
                        ctrl: target,
                        joints,
                    }
                } else if let Some(Some(_)) = cache.morphs.get(&target) {
                    let base = d
                        .child(target, "morph")
                        .and_then(|m| d.attr(m, "source"))
                        .and_then(|u| doc.url(u).ok())
                        .filter(|&ge| d.name(ge) == "geometry");
                    match base {
                        Some(geom) => Kind::Morph { ctrl: target, geom },
                        None => {
                            return Err(im.fail(
                                "DAE_CONTROLLER",
                                format!(
                                    "morph '{}' source is not a geometry",
                                    doc.label(target, || "controller".into())
                                ),
                            ));
                        }
                    }
                } else {
                    continue;
                }
            }
            _ => {
                im.t.name(
                    "DAE_BAD_REFERENCE",
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "reference to an element of the wrong kind ignored",
                    url,
                );
                continue;
            }
        };
        out.push(Inst { kind: k, bind });
    }
    Ok(out)
}

/// Joint names → scene nodes: Name_array entries are node `sid`s searched
/// under the instance's `<skeleton>` roots (falling back to `id`, then
/// `name`, then the whole scene); IDREF_array entries are node ids.
fn resolve_joints(
    im: &mut Imp<'_>,
    doc: &Doc,
    g: &Graph,
    inst: usize,
    sk: &SkinData,
    virtuals: &mut Vec<String>,
) -> Vec<BoneRef> {
    let d = &doc.dom;
    let mut roots = Vec::new();
    for s in d.children_named(inst, "skeleton") {
        let url = d.text(s).trim().to_string();
        match doc
            .url(&url)
            .ok()
            .and_then(|e| (0..g.n()).find(|&x| g.x[x].elem == e))
        {
            Some(x) => roots.push(x),
            None => im.t.name(
                "DAE_SKELETON_ROOT_MISSING",
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "<skeleton> root not in the imported scene; joints searched in the whole scene",
                &url,
            ),
        }
    }
    let attr_is = |x: usize, key: &str, v: &str| d.attr(g.x[x].elem, key) == Some(v);
    let mut out = Vec::with_capacity(sk.joints.len());
    for j in &sk.joints {
        let keys: &[&str] = if sk.idref {
            &["id"]
        } else {
            &["sid", "id", "name"]
        };
        let under = |x: usize| roots.iter().any(|&r| g.is_under(x, r));
        let mut found = None;
        if !roots.is_empty() {
            'k: for k in keys {
                for x in 0..g.n() {
                    if attr_is(x, k, j) && under(x) {
                        found = Some(x);
                        break 'k;
                    }
                }
            }
        }
        if found.is_none() {
            'k2: for k in keys {
                for x in 0..g.n() {
                    if attr_is(x, k, j) {
                        found = Some(x);
                        break 'k2;
                    }
                }
            }
            if found.is_some() && !roots.is_empty() {
                im.t.name(
                    "DAE_JOINT_OUTSIDE_SKELETON",
                    RIG_CAT_WARNING,
                    RIG_SEV_LOW,
                    "joint found outside the instance's <skeleton> roots",
                    j,
                );
            }
        }
        match found {
            Some(x) => out.push(BoneRef::Node(x)),
            None => {
                im.t.name(
                    "DAE_JOINT_UNRESOLVED",
                    RIG_CAT_WARNING,
                    RIG_SEV_HIGH,
                    "skin joint not found in the scene; kept as a root bone at its bind pose",
                    j,
                );
                out.push(BoneRef::Virtual(virtuals.len()));
                virtuals.push(j.clone());
            }
        }
    }
    out
}

// ------------------------------------------------------------------ skeletons

struct Skel {
    handle: i32,
    bones: Vec<BoneRef>,
    bind_world: Vec<Mat4>,
}

struct Skels {
    list: Vec<Skel>,
    /// Bone source → (skeleton, bone index).
    slot: BTreeMap<BoneRef, (usize, u32)>,
    is_bone: Vec<bool>,
    /// Joint node → `pre` with bone rest local = pre · canonical local.
    anim_pre: HashMap<usize, Mat4>,
}

fn find(uf: &mut [usize], mut i: usize) -> usize {
    while uf[i] != i {
        uf[i] = uf[uf[i]];
        i = uf[i];
    }
    i
}
fn union(uf: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(uf, a), find(uf, b));
    if ra != rb {
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        uf[hi] = lo;
    }
}

/// Skeletons are the connected groups of bones: JOINT nodes (joined to
/// their nearest bone ancestor), every node a skin binds, and unresolved
/// skin joints; the joints of one skin are always in one group. Union-find
/// slots: scene nodes first, then `BoneRef::Virtual(k)` at `n + k`.
fn skeletons(
    im: &mut Imp<'_>,
    doc: &Doc,
    g: &Graph,
    insts: &[Vec<Inst>],
    cache: &Cache,
) -> R<Skels> {
    let d = &doc.dom;
    let n = g.n();
    let nv = cache.virtuals.len();
    let uf_of = |b: BoneRef| match b {
        BoneRef::Node(x) => x,
        BoneRef::Virtual(k) => n + k,
    };
    let mut is_bone: Vec<bool> = g.x.iter().map(|x| x.joint).collect();
    let skin_insts: Vec<&Inst> = insts
        .iter()
        .flatten()
        .filter(|i| matches!(i.kind, Kind::Skin { .. }))
        .collect();
    for inst in &skin_insts {
        if let Kind::Skin { joints, .. } = &inst.kind {
            for b in joints {
                if let BoneRef::Node(x) = *b {
                    is_bone[x] = true;
                }
            }
        }
    }
    let total = n + nv;
    let mut uf: Vec<usize> = (0..total).collect();
    for x in (0..n).filter(|&x| is_bone[x]) {
        let mut p = g.x[x].parent;
        while let Some(q) = p {
            if is_bone[q] {
                union(&mut uf, x, q);
                break;
            }
            p = g.x[q].parent;
        }
    }
    for inst in &skin_insts {
        if let Kind::Skin { joints, .. } = &inst.kind {
            for w in joints.windows(2) {
                union(&mut uf, uf_of(w[0]), uf_of(w[1]));
            }
        }
    }

    // Bind worlds: the first skin that binds a joint wins.
    let mut bind: HashMap<usize, Mat4> = HashMap::new();
    for inst in &skin_insts {
        let Kind::Skin { ctrl, joints } = &inst.kind else {
            continue;
        };
        let Some(Some(sk)) = cache.skins.get(ctrl) else {
            continue;
        };
        for (j, &b) in joints.iter().enumerate() {
            let u = uf_of(b);
            let m = match sk.ibm.get(j).map(|ibm| mat4_inverse(&im.conj(ibm))) {
                Some(Some(m)) => m,
                Some(None) => {
                    im.t.name(
                        "DAE_IBM_SINGULAR",
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_HIGH,
                        "singular inverse bind matrix; bind pose taken from the rest pose",
                        &sk.joints[j],
                    );
                    continue;
                }
                None => continue,
            };
            match bind.get(&u) {
                Some(prev)
                    if mat4_max_abs_diff(prev, &m)
                        > BIND_TOL * prev.iter().map(|v| v.abs()).fold(1.0, f64::max) =>
                {
                    im.t.name("DAE_BIND_MISMATCH", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "a joint's bind pose differs between skins; the first is used for bind_local (each mesh keeps its exact inverse bind matrices)", &sk.joints[j]);
                }
                Some(_) => {}
                None => {
                    bind.insert(u, m);
                }
            }
        }
    }

    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for u in (0..n).filter(|&x| is_bone[x]).chain(n..total) {
        let r = find(&mut uf, u);
        groups.entry(r).or_default().push(u);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().collect();
    groups.sort_by_key(|m| m[0]);

    let mut out = Skels {
        list: Vec::new(),
        slot: BTreeMap::new(),
        is_bone: is_bone.clone(),
        anim_pre: HashMap::new(),
    };
    for (k, members) in groups.into_iter().enumerate() {
        let in_group: BTreeSet<usize> = members.iter().copied().collect();
        // Nearest ancestor in the group (scene nodes only).
        let parent_of = |u: usize| -> Option<usize> {
            if u >= n {
                return None;
            }
            let mut p = g.x[u].parent;
            while let Some(q) = p {
                if in_group.contains(&q) {
                    return Some(q);
                }
                p = g.x[q].parent;
            }
            None
        };
        let depth = |u: usize| {
            let mut dpt = 0usize;
            let mut p = parent_of(u);
            while let Some(q) = p {
                dpt += 1;
                p = parent_of(q);
            }
            dpt
        };
        let mut order = members;
        order.sort_by_key(|&u| (depth(u), u));
        let pos: HashMap<usize, usize> = order.iter().enumerate().map(|(b, &u)| (u, b)).collect();
        let rest_world = |u: usize| {
            if u < n {
                g.world[u]
            } else {
                bind.get(&u).copied().unwrap_or(IDENTITY)
            }
        };
        let bind_world: Vec<Mat4> = order
            .iter()
            .map(|&u| bind.get(&u).copied().unwrap_or_else(|| rest_world(u)))
            .collect();

        let mut bones: Vec<(usize, i32, Trs, Trs)> = Vec::with_capacity(order.len());
        for (b, &u) in order.iter().enumerate() {
            let p = parent_of(u);
            // Bone rest local = pre · canonical document local (animations).
            if u < n {
                let gp = g.x[u].parent.map_or(IDENTITY, |q| g.world[q]);
                let pre = match p {
                    Some(q) if g.x[u].parent == Some(q) => Some(IDENTITY),
                    Some(q) => mat4_inverse(&g.world[q]).map(|inv| mat4_mul(&inv, &gp)),
                    None => Some(gp),
                };
                if let Some(pre) = pre {
                    out.anim_pre.insert(u, pre);
                }
            }
            let rest_m = match p {
                Some(q) if g.x[u].parent == Some(q) => g.local[u],
                Some(q) => match mat4_inverse(&g.world[q]) {
                    Some(inv) => mat4_mul(&inv, &g.world[u]),
                    None => {
                        return Err(im.fail(
                            "DAE_SKELETON",
                            format!(
                                "joint '{}' has a singular parent transform",
                                doc.label(g.x[u].elem, || "joint".into())
                            ),
                        ));
                    }
                },
                None => rest_world(u),
            };
            let bind_m = match p {
                Some(q) => match mat4_inverse(&bind_world[pos[&q]]) {
                    Some(inv) => mat4_mul(&inv, &bind_world[b]),
                    None => {
                        return Err(
                            im.fail("DAE_SKELETON", "a joint has a singular parent bind pose")
                        );
                    }
                },
                None => bind_world[b],
            };
            let (rest, rsh) = decompose(&rest_m, SHEAR_TOL);
            let (bindt, bsh) = decompose(&bind_m, IBM_SHEAR_TOL);
            if rsh || bsh {
                im.t.add("DAE_BONE_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared joint transform decomposed to TRS (inverse bind matrices kept exactly)", 1);
            }
            bones.push((u, p.map_or(-1, |q| pos[&q] as i32), rest, bindt));
        }
        // Lengths: first child distance, else the parent's, else 0.1.
        let mut len: Vec<Option<f64>> = (0..bones.len())
            .map(|b| {
                bones
                    .iter()
                    .find(|c| c.1 == b as i32)
                    .map(|c| bw_math::length(c.2.t))
                    .filter(|l| *l > 1e-9)
            })
            .collect();
        for b in 0..bones.len() {
            if len[b].is_none() {
                len[b] = Some(if bones[b].1 >= 0 {
                    len[bones[b].1 as usize].unwrap_or(0.1)
                } else {
                    0.1
                });
            }
        }

        let root = order[0];
        let sname = match (root < n)
            .then(|| g.x[root].parent.filter(|&p| !is_bone[p]))
            .flatten()
        {
            Some(p) => doc.label(g.x[p].elem, || format!("skeleton_{k}")),
            None => format!("skeleton_{k}"),
        };
        let handle = im.w.add_skeleton(&sname)?;
        let mut refs = Vec::with_capacity(bones.len());
        for (b, (u, parent, rest, bindt)) in bones.iter().enumerate() {
            let (bname, r) = if *u < n {
                let e = g.x[*u].elem;
                let nm = d
                    .attr(e, "name")
                    .or_else(|| d.attr(e, "sid"))
                    .or_else(|| d.attr(e, "id"))
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| format!("joint_{b}"), str::to_string);
                (nm, BoneRef::Node(*u))
            } else {
                (cache.virtuals[*u - n].clone(), BoneRef::Virtual(*u - n))
            };
            im.w.add_bone(
                handle,
                &BoneArgs {
                    id: b as u32,
                    parent_index: *parent,
                    name: &bname,
                    rest_local: rig(rest),
                    bind_local: rig(bindt),
                    length: len[b].unwrap_or(0.1),
                    roll: 0.0,
                    deform: true,
                    role: 0,
                },
            )?;
            out.slot.insert(r, (out.list.len(), b as u32));
            refs.push(r);
        }
        out.list.push(Skel {
            handle,
            bones: refs,
            bind_world,
        });
    }
    if !out.list.is_empty() {
        im.t.add(
            "BONE_LENGTH_DERIVED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "COLLADA joints carry no length; derived from child joint distances",
            out.list.iter().map(|s| s.bones.len()).sum(),
        );
    }
    Ok(out)
}

// ------------------------------------------------------------------ meshes

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct VKey {
    geom: usize,
    ctrl: Option<usize>,
    /// Bones of the skin's joints: (skeleton, bone index) per joint.
    joints: Vec<(usize, u32)>,
    mats: Vec<i32>,
}

fn prim_materials(
    im: &mut Imp<'_>,
    doc: &Doc,
    mats: &Mats,
    b: &Built,
    bind: &[Bind],
) -> R<Vec<i32>> {
    let d = &doc.dom;
    let mut out = Vec::with_capacity(b.prims.len());
    for p in &b.prims {
        let Some(sym) = &p.material else {
            out.push(-1);
            continue;
        };
        // (material element, instance_material element) the symbol reaches.
        let (el, inst) = match bind.iter().find(|(s, _, _)| s == sym) {
            Some((_, t, i)) => (*t, Some(*i)),
            None => (doc.by_id(sym).filter(|&m| d.name(m) == "material"), None),
        };
        match el.and_then(|m| mats.get(&m).map(|&h| (m, h))) {
            Some((m, h)) => out.push(material_for_prim(im, doc, m, h, inst, p)?),
            None => {
                im.t.name(
                    "DAE_MATERIAL_UNBOUND",
                    RIG_CAT_WARNING,
                    RIG_SEV_LOW,
                    "material symbol bound to a missing material; submesh has no material",
                    sym,
                );
                out.push(-1);
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn variant(
    im: &mut Imp<'_>,
    doc: &Doc,
    cache: &mut Cache,
    skels: &Skels,
    mats: &Mats,
    inst: &Inst,
    variants: &mut BTreeMap<VKey, i32>,
    emitted: &mut BTreeSet<usize>,
) -> R<Option<(i32, i32)>> {
    let (geom, ctrl, morph, joints) = match &inst.kind {
        Kind::Geometry(g) => (*g, None, None, Vec::new()),
        Kind::Morph { ctrl, geom } => (*geom, Some(*ctrl), Some(*ctrl), Vec::new()),
        Kind::Skin { ctrl, joints } => {
            let Some(Some(sk)) = cache.skins.get(ctrl) else {
                return Ok(None);
            };
            let js: Vec<(usize, u32)> = joints
                .iter()
                .map(|b| skels.slot.get(b).copied().unwrap_or((0, 0)))
                .collect();
            (sk.geom, Some(*ctrl), sk.morph, js)
        }
    };
    let Some(b) = cache.geometry(im, doc, geom)? else {
        return Ok(None);
    };
    let b = b.clone();
    let m = prim_materials(im, doc, mats, &b, &inst.bind)?;
    let key = VKey {
        geom,
        ctrl,
        joints: joints.clone(),
        mats: m.clone(),
    };
    let skel = joints.first().map(|j| j.0);
    if let Some(&h) = variants.get(&key) {
        return Ok(Some((h, skel.map_or(-1, |s| skels.list[s].handle))));
    }
    let name = doc.label(geom, || "geometry".into());
    let skin = match (&inst.kind, skel) {
        (Kind::Skin { ctrl, .. }, Some(s)) => Some((*ctrl, s, joints)),
        _ => None,
    };
    let h = emit_mesh(
        im,
        doc,
        cache,
        &name,
        geom,
        &m,
        morph,
        skin.as_ref()
            .map(|(c, s, j)| (*c, &skels.list[*s], j.as_slice())),
    )?;
    variants.insert(key, h);
    emitted.insert(geom);
    Ok(Some((h, skel.map_or(-1, |s| skels.list[s].handle))))
}

#[allow(clippy::too_many_arguments)]
fn emit_mesh(
    im: &mut Imp<'_>,
    doc: &Doc,
    cache: &mut Cache,
    name: &str,
    geom: usize,
    mats: &[i32],
    morph: Option<usize>,
    skin: Option<SkinUse<'_>>,
) -> R<i32> {
    let Some(b) = cache.geometry(im, doc, geom)? else {
        return Err(im.fail("DAE_GEOMETRY", format!("geometry '{name}' has no mesh")));
    };
    let b = b.clone();
    let bsm = skin
        .and_then(|(c, _, _)| cache.skins.get(&c).and_then(Option::as_ref))
        .map_or(IDENTITY, |s| s.bsm);
    if skin.is_some() && bsm != IDENTITY {
        im.t.name(
            "DAE_BIND_SHAPE_BAKED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "skin bind_shape_matrix baked into the mesh vertices",
            name,
        );
    }
    let m = mat4_mul(&im.c, &bsm);
    let nm = normal_matrix(&m);
    let positions: Vec<[f32; 3]> = b.positions.iter().map(|&p| f32x3(xform(&m, p))).collect();
    if positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err(im.fail(
            "DAE_GEOMETRY",
            format!("geometry '{name}': positions overflow after the unit/bind-shape transform"),
        ));
    }
    let h = im.w.add_mesh(name, &positions, &b.indices)?;
    if let Some(n) = &b.normals {
        let n: Vec<[f32; 3]> = n
            .iter()
            .map(|&v| {
                if v == [0.0; 3] {
                    [0.0; 3]
                } else {
                    f32x3(unit3(xdir(&nm, v)))
                }
            })
            .collect();
        im.w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, n.as_flattened())?;
    }
    if !b.uvs.is_empty() {
        im.t.name(
            "DAE_UV_FLIPPED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "UV origin moved from bottom-left (COLLADA) to top-left (IR): v = 1 - v",
            name,
        );
    }
    for (set, uv) in b.uvs.iter().enumerate() {
        let uv: Vec<[f32; 2]> = uv
            .iter()
            .map(|t| [t[0] as f32, (1.0 - t[1]) as f32])
            .collect();
        im.w.set_vertex_attr(h, RIG_ATTR_UV, set as u32, uv.as_flattened())?;
    }
    for (set, c) in b.colors.iter().enumerate() {
        let c: Vec<[f32; 4]> = c.iter().map(|c| c.map(|v| v as f32)).collect();
        im.w.set_vertex_attr(h, RIG_ATTR_COLOR, set as u32, c.as_flattened())?;
    }
    for (p, &mat) in b.prims.iter().zip(mats) {
        if p.count > 0 {
            im.w.add_submesh(h, p.start, p.count, mat)?;
        }
    }
    if let Some(mc) = morph {
        morph_targets(im, doc, cache, mc, &b, &m, &nm, h, name)?;
    }
    if let Some((ctrl, sk, joints)) = skin {
        skin_weights(im, cache, ctrl, sk, joints, &b, h, name)?;
    }
    Ok(h)
}

#[allow(clippy::too_many_arguments)]
fn morph_targets(
    im: &mut Imp<'_>,
    doc: &Doc,
    cache: &mut Cache,
    mc: usize,
    base: &Built,
    m: &Mat4,
    nm: &Mat4,
    h: i32,
    name: &str,
) -> R<()> {
    let Some(Some(md)) = cache.morphs.get(&mc) else {
        return Ok(());
    };
    let relative = md.relative;
    let targets = md.targets.clone();
    let src = md.src.clone();
    // MORPH_WEIGHT index → IR morph index (animation weights).
    let mut slots: Vec<Option<usize>> = vec![None; md.weight_count];
    let mut added = 0usize;
    for (ti, (tg, weight)) in targets.into_iter().enumerate() {
        let tname = doc.label(tg, || "target".into());
        let Some(tb) = cache.geometry(im, doc, tg)? else {
            continue;
        };
        if tb.src_positions.len() != base.src_positions.len() {
            im.t.name(
                "DAE_MORPH_TARGET_MISMATCH",
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "morph target whose position count differs from its base dropped",
                &format!("{name}/{tname}"),
            );
            continue;
        }
        let pos: Vec<[f32; 3]> = base
            .pos_index
            .iter()
            .map(|&pi| {
                let (t, b0) = (
                    tb.src_positions[pi as usize],
                    base.src_positions[pi as usize],
                );
                let dlt = if relative {
                    t
                } else {
                    [t[0] - b0[0], t[1] - b0[1], t[2] - b0[2]]
                };
                f32x3(xdir(m, dlt))
            })
            .collect();
        let same_split = tb.pos_index == base.pos_index;
        let nrm: Option<Vec<[f32; 3]>> = match (&tb.normals, &base.normals) {
            (Some(tn), Some(bn)) if same_split => Some(
                tn.iter()
                    .zip(bn)
                    .map(|(t, b0)| {
                        let dlt = if relative {
                            *t
                        } else {
                            [t[0] - b0[0], t[1] - b0[1], t[2] - b0[2]]
                        };
                        f32x3(xdir(nm, dlt))
                    })
                    .collect(),
            ),
            (Some(_), _) => {
                im.t.name("DAE_MORPH_NORMALS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "morph target normals dropped (the target's vertices split differently from the base)", &format!("{name}/{tname}"));
                None
            }
            _ => None,
        };
        if pos.iter().flatten().any(|v| !v.is_finite()) {
            return Err(im.fail(
                "DAE_GEOMETRY",
                format!("morph target '{tname}': non-finite delta"),
            ));
        }
        im.w.add_morph(h, &tname, &pos, nrm.as_deref(), weight)?;
        slots[src[ti]] = Some(added);
        added += 1;
    }
    cache.morph_meshes.entry(mc).or_default().push((h, slots));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn skin_weights(
    im: &mut Imp<'_>,
    cache: &Cache,
    ctrl: usize,
    sk: &Skel,
    joints: &[(usize, u32)],
    b: &Built,
    h: i32,
    name: &str,
) -> R<()> {
    let Some(Some(sd)) = cache.skins.get(&ctrl) else {
        return Ok(());
    };
    if sd.infl.len() != b.src_positions.len() {
        im.t.name("DAE_WEIGHT_COUNT_MISMATCH", RIG_CAT_WARNING, RIG_SEV_MEDIUM, "<vertex_weights> count differs from the POSITION count; vertices without an entry are unweighted", &sd.name);
    }
    let nb = sk.bones.len();
    // IBMs in bone order: the skin's own for its joints, else the bind pose.
    let mut ibm: Vec<Option<Mat4>> = vec![None; nb];
    for (j, &(_, bone)) in joints.iter().enumerate() {
        let Some(src) = sd.ibm.get(j) else { continue };
        let m = im.conj(src);
        match ibm[bone as usize] {
            Some(prev) if mat4_max_abs_diff(&prev, &m) > 1e-9 => {
                im.t.name(
                    "DAE_DUPLICATE_JOINT",
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "two skin joints resolve to one node; the first inverse bind matrix is used",
                    &sd.joints[j],
                );
            }
            Some(_) => {}
            None => ibm[bone as usize] = Some(m),
        }
    }
    let ibm: Vec<[f64; 16]> = ibm
        .into_iter()
        .enumerate()
        .map(|(k, m)| m.unwrap_or_else(|| mat4_inverse(&sk.bind_world[k]).unwrap_or(IDENTITY)))
        .collect();

    let (mut bind_shape, mut zero, mut normalized, mut many, mut dup, mut unweighted) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut counts = Vec::with_capacity(b.pos_index.len());
    let (mut bones, mut weights) = (Vec::new(), Vec::new());
    for &pi in &b.pos_index {
        let mut acc: Vec<(u32, f64)> = Vec::new();
        for &(j, w) in sd.infl.get(pi as usize).map_or(&[][..], Vec::as_slice) {
            if j < 0 {
                bind_shape += 1;
                continue;
            }
            if !w.is_finite() || w <= 0.0 {
                zero += 1;
                continue;
            }
            let bone = joints[j as usize].1;
            match acc.iter_mut().find(|a| a.0 == bone) {
                Some(a) => {
                    a.1 += w;
                    dup += 1;
                }
                None => acc.push((bone, w)),
            }
        }
        let sum: f64 = acc.iter().map(|a| a.1).sum();
        if acc.is_empty() {
            unweighted += 1;
        } else if (sum - 1.0).abs() > 1e-5 {
            normalized += 1;
            for a in &mut acc {
                a.1 /= sum;
            }
        }
        if acc.len() > MANY_INFLUENCES {
            many += 1;
        }
        counts.push(acc.len() as u32);
        for (bone, w) in acc {
            bones.push(bone);
            weights.push(w as f32);
        }
    }
    let t = &mut im.t;
    t.names(
        "DAE_WEIGHTS_NORMALIZED",
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "vertex weights that did not sum to 1 normalised",
        name,
        normalized,
    );
    t.names("DAE_BIND_SHAPE_WEIGHTS_DROPPED", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "influences on the bind shape (joint index -1) dropped; the remaining weights were normalised", name, bind_shape);
    t.names(
        "DAE_ZERO_WEIGHTS_DROPPED",
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "zero, negative or non-finite weights dropped",
        name,
        zero,
    );
    t.names(
        "DAE_DUPLICATE_INFLUENCE",
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "several influences of one joint on a vertex summed",
        name,
        dup,
    );
    t.names(
        "DAE_MANY_INFLUENCES",
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "vertices with more than 8 influences (all kept; most real-time targets need 4 or 8)",
        name,
        many,
    );
    t.names(
        "DAE_UNWEIGHTED_VERTICES",
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "skinned vertices without any influence",
        name,
        unweighted,
    );
    // Make sure every slice check in the host passes: weights finite, ≥ 0.
    debug_assert!(weights.iter().all(|w| w.is_finite() && *w >= 0.0));
    im.w.set_skin(h, sk.handle, &counts, &bones, &weights, &ibm)
}

// ------------------------------------------------------------------ nodes

fn nodes(
    im: &mut Imp<'_>,
    doc: &Doc,
    g: &Graph,
    insts: &[Vec<Inst>],
    inst_mesh: &[Vec<Option<(i32, i32)>>],
    skels: &Skels,
) -> R<Vec<Option<(i32, Mat4)>>> {
    let n = g.n();
    // (IR handle, IR world, world is the node's true world)
    let mut ir: Vec<Option<(i32, Mat4, bool)>> = vec![None; n];
    // (IR handle, `pre`) with IR local = pre · canonical document local, for
    // animations; skinned instances (identity roots) have none.
    let mut anim_at: Vec<Option<(i32, Mat4)>> = vec![None; n];
    let gp_world = |x: usize| g.x[x].parent.map_or(IDENTITY, |p| g.world[p]);
    for x in 0..n {
        let list = &insts[x];
        let meshes: Vec<((i32, i32), bool)> = list
            .iter()
            .zip(&inst_mesh[x])
            .filter_map(|(i, m)| m.map(|m| (m, matches!(i.kind, Kind::Skin { .. }) && m.1 >= 0)))
            .collect();
        let bone = skels.is_bone[x];
        if bone && meshes.is_empty() {
            continue;
        }
        let name = doc.label(g.x[x].elem, || format!("node_{x}"));
        let first_skinned = meshes.first().is_some_and(|m| m.1);
        // Placement of the node itself.
        let (parent, local, world, true_world, pre) = if first_skinned {
            if g.x[x].parent.is_some() || mat4_max_abs_diff(&g.world[x], &IDENTITY) > 1e-12 {
                im.t.name("DAE_SKINNED_NODE_REROOTED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "skinned instance nodes become identity root nodes (skinning is in scene space; the node transform is not applied)", &name);
            }
            (-1, IDENTITY, IDENTITY, false, None)
        } else if bone {
            im.t.name("DAE_NODE_UNDER_JOINT", RIG_CAT_CONVERTED, RIG_SEV_LOW, "geometry on a joint, or node under a joint, re-rooted at its world transform (IR nodes cannot have bone parents)", &name);
            (-1, g.world[x], g.world[x], true, Some(gp_world(x)))
        } else {
            match g.x[x].parent {
                None => (-1, g.local[x], g.world[x], true, Some(IDENTITY)),
                Some(p) if skels.is_bone[p] && ir[p].is_none_or(|q| q.2) && ir[p].is_none() => {
                    im.t.name("DAE_NODE_UNDER_JOINT", RIG_CAT_CONVERTED, RIG_SEV_LOW, "geometry on a joint, or node under a joint, re-rooted at its world transform (IR nodes cannot have bone parents)", &name);
                    (-1, g.world[x], g.world[x], true, Some(g.world[p]))
                }
                Some(p) => match ir[p] {
                    Some((ph, _, true)) if !skels.is_bone[p] => (ph, g.local[x], g.world[x], true, Some(IDENTITY)),
                    Some((ph, pw, _)) => match mat4_inverse(&pw) {
                        Some(inv) => (ph, mat4_mul(&inv, &g.world[x]), g.world[x], true, Some(mat4_mul(&inv, &g.world[p]))),
                        None => (-1, g.world[x], g.world[x], true, Some(g.world[p])),
                    },
                    None => (-1, g.world[x], g.world[x], true, Some(g.world[p])),
                },
            }
        };
        let (mesh, skel) = meshes.first().map_or((-1, -1), |m| m.0);
        let hnode = add_node(im, &name, parent, &local, mesh, skel)?;
        ir[x] = Some((hnode, world, true_world && !bone));
        anim_at[x] = pre.map(|p| (hnode, p));
        // Further instances on the same node.
        for (k, ((mh, sh), skinned)) in meshes.iter().enumerate().skip(1) {
            let iname = format!("{name}.{k}");
            im.t.name(
                "DAE_MULTI_INSTANCE",
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "additional geometry/controller instances of one node imported as extra nodes",
                &name,
            );
            if *skinned {
                add_node(im, &iname, -1, &IDENTITY, *mh, *sh)?;
            } else if first_skinned {
                add_node(im, &iname, hnode, &g.world[x], *mh, -1)?;
            } else {
                add_node(im, &iname, hnode, &IDENTITY, *mh, -1)?;
            }
        }
    }
    Ok(anim_at)
}

fn add_node(
    im: &mut Imp<'_>,
    name: &str,
    parent: i32,
    local: &Mat4,
    mesh: i32,
    skel: i32,
) -> R<i32> {
    let (trs, sheared) = decompose(local, SHEAR_TOL);
    let h = im.w.add_node(name, parent, rig(&trs), mesh, skel)?;
    if sheared {
        im.t.name(
            "DAE_SHEAR",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "sheared node transform decomposed to TRS; raw matrix kept in dae:node:*:matrix",
            name,
        );
        im.bag(format!("dae:node:{h}:matrix"), &json!(local))?;
    }
    Ok(h)
}

// ------------------------------------------------------------------ dropped content

fn dropped(im: &mut Imp<'_>, doc: &Doc, used_images: &BTreeSet<usize>) {
    let d = &doc.dom;
    let t = &mut im.t;
    let label = |e: usize| doc.label(e, || d.name(e).to_string());
    for lib in d.children(ROOT) {
        let kind = d.name(lib);
        match kind {
            "asset"
            | "scene"
            | "extra"
            | "library_geometries"
            | "library_controllers"
            | "library_visual_scenes"
            | "library_materials"
            | "library_effects" => {}
            "library_nodes" => {
                // Library nodes nobody instanced.
                let used: BTreeSet<&str> = d
                    .descendants(ROOT)
                    .into_iter()
                    .filter(|&e| d.name(e) == "instance_node")
                    .filter_map(|e| d.attr(e, "url"))
                    .collect();
                for nd in d.children_named(lib, "node") {
                    let id = d.attr(nd, "id").map(|i| format!("#{i}"));
                    if id.as_deref().is_none_or(|i| !used.contains(i)) {
                        t.name(
                            "DAE_LIBRARY_NODES_UNUSED",
                            RIG_CAT_DROPPED,
                            RIG_SEV_LOW,
                            "<library_nodes> nodes never instanced dropped",
                            &label(nd),
                        );
                    }
                }
            }
            // Read (and their losses reported) by `anim::import`.
            "library_animations" | "library_animation_clips" => {}
            "library_cameras" | "library_lights" | "library_images" => {
                let (code, msg) = match kind {
                    "library_cameras" => ("DAE_CAMERAS_DROPPED", "cameras dropped"),
                    "library_lights" => ("DAE_LIGHTS_DROPPED", "lights dropped"),
                    _ => (
                        "DAE_IMAGES_DROPPED",
                        "images no imported texture slot uses dropped",
                    ),
                };
                let sev = if kind == "library_images" {
                    RIG_SEV_MEDIUM
                } else {
                    RIG_SEV_LOW
                };
                for c in d
                    .children(lib)
                    .filter(|&c| !matches!(d.name(c), "asset" | "extra"))
                    .filter(|c| !used_images.contains(c))
                {
                    t.name(code, RIG_CAT_DROPPED, sev, msg, &label(c));
                }
            }
            "library_physics_materials"
            | "library_physics_models"
            | "library_physics_scenes"
            | "library_force_fields" => {
                for c in d
                    .children(lib)
                    .filter(|&c| !matches!(d.name(c), "asset" | "extra"))
                {
                    t.name(
                        "DAE_PHYSICS_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "physics content dropped",
                        &format!("{}: {}", d.name(c), label(c)),
                    );
                }
            }
            "library_joints"
            | "library_kinematics_models"
            | "library_articulated_systems"
            | "library_kinematics_scenes"
            | "library_formulas" => {
                for c in d
                    .children(lib)
                    .filter(|&c| !matches!(d.name(c), "asset" | "extra"))
                {
                    t.name(
                        "DAE_KINEMATICS_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "kinematics content dropped",
                        &format!("{}: {}", d.name(c), label(c)),
                    );
                }
            }
            other => t.name(
                "DAE_UNKNOWN_ELEMENT_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "unknown top-level elements dropped",
                other,
            ),
        }
    }
    if let Some(s) = d.child(ROOT, "scene") {
        for c in d.children(s).filter(|&c| {
            matches!(
                d.name(c),
                "instance_physics_scene" | "instance_kinematics_scene"
            )
        }) {
            t.name(
                "DAE_PHYSICS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "physics content dropped",
                d.name(c),
            );
        }
    }
    for e in d.descendants(ROOT) {
        if d.name(e) != "extra" {
            continue;
        }
        let owner = d.parent(e).map_or("?", |p| d.name(p));
        let techs: Vec<usize> = d.children_named(e, "technique").collect();
        if techs.is_empty() {
            t.name(
                "DAE_EXTRA_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "<extra> data dropped",
                &format!("{owner}: (no technique)"),
            );
        }
        // Effect extras holding only what `materials` reads (`<bump>` with a
        // texture, `<double_sided>`) are not lost.
        let in_effect = std::iter::successors(d.parent(e), |&p| d.parent(p)).any(|p| d.name(p) == "effect");
        let consumed = |tq: usize| {
            in_effect
                && d.children(tq).next().is_some()
                && d.children(tq).all(|c| match d.name(c) {
                    "bump" => d.child(c, "texture").is_some(),
                    "double_sided" => true,
                    _ => false,
                })
        };
        for tq in techs.into_iter().filter(|&tq| !consumed(tq)) {
            t.name(
                "DAE_EXTRA_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "<extra> data dropped",
                &format!("{owner}: {}", d.attr(tq, "profile").unwrap_or("?")),
            );
        }
    }
    if !doc.duplicate_ids.is_empty() {
        for id in &doc.duplicate_ids {
            t.name(
                "DAE_DUPLICATE_ID",
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "id declared more than once; references use the first",
                id,
            );
        }
    }
    t.add(
        "DAE_DOCTYPE_IGNORED",
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "DOCTYPE declaration ignored (no DTD processing)",
        d.doctypes,
    );
    t.add(
        "DAE_PI_IGNORED",
        RIG_CAT_WARNING,
        RIG_SEV_INFO,
        "XML processing instructions ignored",
        d.pis,
    );
}
