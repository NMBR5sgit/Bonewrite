//! FBX → IR through ufbx and the host scene API. The mapping is ADR-0016.
//!
//! The file is read through the host (capability gate) and parsed from
//! memory; ufbx never opens other files. ufbx converts the scene into the
//! canonical space (right-handed, Y-up, metres) and bakes geometric
//! transforms, so everything below works in canonical world space.

use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul, mat4_transform_point};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use ufbx::{CoordinateAxes, CoordinateAxis, ElementType, Node, PropFlags, PropType};

type R<T> = Result<T, i32>;

/// Relative reconstruction error above which a matrix counts as sheared.
const SHEAR_TOL: f64 = 1e-5;
/// Bind matrices disagreeing by more than this are reported.
const BIND_TOL: f64 = 1e-4;
const MAX_UV_SETS: usize = 8;
const MAX_COLOR_SETS: usize = 8;
/// Extension-bag key holding the source file's provenance (ADR-0016).
pub(crate) const SOURCE_KEY: &str = "fbx:source";
/// Material properties the importer maps into the IR material itself.
const MATERIAL_MAPPED: [&str; 13] = [
    "DiffuseColor",
    "DiffuseFactor",
    "Opacity",
    "TransparencyFactor",
    "EmissiveColor",
    "EmissiveFactor",
    "bonewrite_metallic",
    "bonewrite_roughness",
    "bonewrite_alpha_mode",
    "bonewrite_alpha_cutoff",
    "bonewrite_double_sided",
    "bonewrite_normal_scale",
    "bonewrite_occlusion_strength",
];
/// Private texture connections Bonewrite writes for the slots FBX has no
/// native name for (mirrored by the writer).
pub(crate) const PRIVATE_MR_TEXTURE: &str = "bonewrite_MetallicRoughnessTexture";
pub(crate) const PRIVATE_OCC_TEXTURE: &str = "bonewrite_OcclusionTexture";
/// Written on every root bone: the IR skeleton it belongs to. Roots sharing
/// it form one skeleton even when no skin cluster ties them together.
pub(crate) const SKELETON_INDEX_PROP: &str = "bonewrite_skeleton_index";

/// Bag key of the FBX properties kept for an element (`fbx:node:<i>:props`,
/// `fbx:material:<i>:props`, `fbx:bone:<skeleton>:<id>:props`); the writer
/// puts them back.
pub(crate) fn props_key(kind: &str, handle: impl std::fmt::Display) -> String {
    format!("fbx:{kind}:{handle}:props")
}

/// The element's own properties (not template defaults, not synthesised by
/// ufbx) accepted by `keep`, as `{name: {type, value, user}}`. Returns the
/// object (None when empty) and how many accepted ones have no JSON form
/// (blobs, references, compounds, non-finite numbers).
fn kept_props(e: &ufbx::Element, keep: impl Fn(&ufbx::Prop) -> bool) -> (Option<Value>, usize) {
    let mut m = Map::new();
    let mut skipped = 0;
    for p in e.props.props.iter() {
        if p.flags.has_any(PropFlags::SYNTHETIC | PropFlags::NOT_FOUND) || !keep(p) {
            continue;
        }
        let v = p.value_vec4;
        let (ty, value) = match p.type_ {
            PropType::Boolean => ("bool", json!(p.value_int != 0)),
            PropType::Integer => ("int", json!(p.value_int)),
            PropType::Number | PropType::Distance => ("number", json!(v.x)),
            PropType::Vector | PropType::Translation | PropType::Rotation | PropType::Scaling => ("vector", json!([v.x, v.y, v.z])),
            PropType::Color => ("color", json!([v.x, v.y, v.z])),
            PropType::ColorWithAlpha => ("color_alpha", json!([v.x, v.y, v.z, v.w])),
            PropType::String => ("string", json!(p.value_str.to_string())),
            _ if p.flags.has_any(PropFlags::VALUE_STR) => ("string", json!(p.value_str.to_string())),
            _ if p.flags.has_any(PropFlags::VALUE_INT) => ("int", json!(p.value_int)),
            _ if p.flags.has_any(PropFlags::VALUE_REAL) => ("number", json!(v.x)),
            _ => {
                skipped += 1;
                continue;
            }
        };
        let finite = match &value {
            Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
            Value::Array(a) => a.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)),
            Value::Null => false,
            _ => true,
        };
        if !finite {
            skipped += 1;
            continue;
        }
        m.insert(p.name.to_string(), json!({ "type": ty, "value": value, "user": p.flags.has_any(PropFlags::USER_DEFINED) }));
    }
    ((!m.is_empty()).then_some(Value::Object(m)), skipped)
}

/// User-defined properties of a model (Bonewrite's own are read into the IR).
fn user_props(e: &ufbx::Element) -> (Option<Value>, usize) {
    kept_props(e, |p| p.flags.has_any(PropFlags::USER_DEFINED) && !p.name.starts_with("bonewrite_"))
}

pub(crate) fn mat(m: &ufbx::Matrix) -> Mat4 {
    [m.m00, m.m10, m.m20, 0.0, m.m01, m.m11, m.m21, 0.0, m.m02, m.m12, m.m22, 0.0, m.m03, m.m13, m.m23, 1.0]
}

pub(crate) fn rig(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

/// Decompose; the flag is set when TRS cannot represent `m` (shear).
fn decompose(m: &Mat4) -> (Trs, bool) {
    let (trs, err) = Trs::from_mat4(m);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| m[i].abs()).fold(1.0, f64::max);
    (trs, err > SHEAR_TOL * mag)
}

fn max_diff(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}

/// Linear part only (directions), then normalized.
fn transform_dir(m: &Mat4, v: [f64; 3]) -> [f64; 3] {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}

/// Inverse-transpose of the linear part, for normals.
fn normal_matrix(m: &Mat4) -> Mat4 {
    let lin = [m[0], m[1], m[2], 0.0, m[4], m[5], m[6], 0.0, m[8], m[9], m[10], 0.0, 0.0, 0.0, 0.0, 1.0];
    match mat4_inverse(&lin) {
        Some(inv) => {
            let mut t = IDENTITY;
            for c in 0..3 {
                for r in 0..3 {
                    t[c * 4 + r] = inv[r * 4 + c];
                }
            }
            t
        }
        None => lin,
    }
}

fn unit(v: [f64; 3]) -> [f64; 3] {
    bw_math::normalize(v).unwrap_or(v)
}

fn f32x3(v: [f64; 3]) -> [f32; 3] {
    v.map(|x| x as f32)
}

fn axis_name(a: CoordinateAxis) -> &'static str {
    match a {
        CoordinateAxis::PositiveX => "x",
        CoordinateAxis::NegativeX => "-x",
        CoordinateAxis::PositiveY => "y",
        CoordinateAxis::NegativeY => "-y",
        CoordinateAxis::PositiveZ => "z",
        CoordinateAxis::NegativeZ => "-z",
        CoordinateAxis::Unknown => "unknown",
    }
}

fn prop<'a>(e: &'a ufbx::Element, name: &str) -> Option<&'a ufbx::Prop> {
    ufbx::find_prop(&e.props, name)
}
fn prop_real(e: &ufbx::Element, name: &str) -> Option<f64> {
    prop(e, name).map(|p| p.value_vec4.x).filter(|v| v.is_finite())
}
fn prop_int(e: &ufbx::Element, name: &str) -> Option<i64> {
    prop(e, name).map(|p| p.value_int)
}

struct Note {
    category: u32,
    severity: u32,
    message: &'static str,
    count: usize,
}

struct Imp<'a> {
    w: SceneWriter<'a>,
    notes: BTreeMap<&'static str, Note>,
    /// ufbx texture-file index → IR image handle (None: unusable).
    images: Vec<Option<i32>>,
    /// Embedded images of textures without a file entry, by texture element id.
    loose_images: HashMap<u32, Option<i32>>,
    /// Material element id → UV set names of the first mesh using it.
    uv_names: HashMap<u32, Vec<String>>,
    /// Blend-channel element id → (mesh handle, morph index).
    morph_chan: HashMap<u32, (i32, usize)>,
    /// Mesh handle → default weight of each of its morphs.
    morph_defaults: HashMap<i32, Vec<f32>>,
}

impl Imp<'_> {
    fn fail(&mut self, code: &str, msg: impl AsRef<str>) -> i32 {
        self.w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, msg.as_ref());
        RIG_ERR_FORMAT
    }

    /// Count an occurrence; reported once per code at the end.
    fn tally(&mut self, code: &'static str, category: u32, severity: u32, message: &'static str) {
        self.tally_n(code, category, severity, message, 1);
    }
    fn tally_n(&mut self, code: &'static str, category: u32, severity: u32, message: &'static str, n: usize) {
        if n > 0 {
            self.notes.entry(code).or_insert(Note { category, severity, message, count: 0 }).count += n;
        }
    }

    fn flush(&mut self) {
        for (code, n) in std::mem::take(&mut self.notes) {
            self.w.report(n.category, n.severity, code, &format!("{} (count {})", n.message, n.count));
        }
    }
}

pub(crate) fn load_opts<'a>() -> ufbx::LoadOpts<'a> {
    ufbx::LoadOpts {
        load_external_files: false,
        ignore_missing_external_files: true,
        file_format: ufbx::FileFormat::Fbx,
        no_format_from_extension: true,
        target_axes: CoordinateAxes { right: CoordinateAxis::PositiveX, up: CoordinateAxis::PositiveY, front: CoordinateAxis::PositiveZ },
        target_unit_meters: 1.0,
        space_conversion: ufbx::SpaceConversion::ModifyGeometry,
        geometry_transform_handling: ufbx::GeometryTransformHandling::ModifyGeometry,
        inherit_mode_handling: ufbx::InheritModeHandling::Compensate,
        ..Default::default()
    }
}

fn error_text(e: &ufbx::Error) -> String {
    let mut buf = vec![0u8; 2048];
    let n = ufbx::format_error(&mut buf, e).min(buf.len());
    String::from_utf8_lossy(&buf[..n]).trim_end_matches('\0').trim().to_string()
}

// ------------------------------------------------------------------ entry

pub fn import(host: Host<'_>, path: &str, _opts: &Value, scene: *mut RigScene) -> R<()> {
    let mut im = Imp {
        w: SceneWriter::new(host, scene),
        notes: BTreeMap::new(),
        images: Vec::new(),
        loose_images: HashMap::new(),
        uv_names: HashMap::new(),
        morph_chan: HashMap::new(),
        morph_defaults: HashMap::new(),
    };
    let bytes = host.read_file(path)?;
    host.checkpoint(0.1, "parsing FBX")?;
    let root = match ufbx::load_memory(&bytes, load_opts()) {
        Ok(r) => r,
        Err(e) => return Err(im.fail("FBX_PARSE", format!("cannot parse FBX: {}", error_text(&e)))),
    };
    let sc: &ufbx::Scene = &root;
    host.checkpoint(0.3, "building scene")?;
    let r = build(&mut im, sc, path);
    im.flush();
    r?;
    host.progress(1.0, "FBX imported");
    Ok(())
}

// ------------------------------------------------------------------ graph

struct Graph<'s> {
    nodes: Vec<&'s Node>,
    /// ufbx element id → index in `nodes`.
    index: HashMap<u32, usize>,
    parent: Vec<Option<usize>>,
    world: Vec<Mat4>,
    is_bone: Vec<bool>,
    /// Bone → nearest bone ancestor.
    bone_parent: Vec<Option<usize>>,
}

impl<'s> Graph<'s> {
    fn new(sc: &'s ufbx::Scene) -> Self {
        let nodes: Vec<&Node> = sc.nodes.iter().map(|n| &**n).collect();
        let index: HashMap<u32, usize> = nodes.iter().enumerate().map(|(i, n)| (n.element.element_id, i)).collect();
        let parent = nodes.iter().map(|n| n.parent.as_ref().and_then(|p| index.get(&p.element.element_id).copied())).collect();
        let world = nodes.iter().map(|n| mat(&n.node_to_world)).collect();
        let mut is_bone: Vec<bool> = nodes.iter().map(|n| !n.is_root && (n.bone.is_some() || n.attrib_type == ElementType::Bone)).collect();
        for c in sc.skin_clusters.iter() {
            if let Some(i) = c.bone_node.as_ref().and_then(|b| index.get(&b.element.element_id))
                && !nodes[*i].is_root
            {
                is_bone[*i] = true;
            }
        }
        let mut g = Graph { nodes, index, parent, world, is_bone, bone_parent: Vec::new() };
        g.bone_parent = (0..g.nodes.len())
            .map(|i| {
                let mut p = g.parent[i];
                while let Some(q) = p {
                    if g.is_bone[q] {
                        return Some(q);
                    }
                    p = g.parent[q];
                }
                None
            })
            .collect();
        g
    }
    fn of(&self, n: &Node) -> Option<usize> {
        self.index.get(&n.element.element_id).copied()
    }
    /// File order, except that an ancestor in `v` always precedes its
    /// descendants (parent found through `up`). Files written parents-first
    /// keep their order exactly.
    fn parents_first(&self, mut v: Vec<usize>, up: impl Fn(usize) -> Option<usize>) -> Vec<usize> {
        v.sort_unstable();
        let member: std::collections::HashSet<usize> = v.iter().copied().collect();
        let mut done = std::collections::HashSet::with_capacity(v.len());
        let mut out = Vec::with_capacity(v.len());
        for &i in &v {
            let mut chain = Vec::new();
            let mut c = Some(i);
            while let Some(x) = c {
                if done.contains(&x) || !member.contains(&x) || chain.contains(&x) {
                    break;
                }
                chain.push(x);
                c = up(x);
            }
            for x in chain.into_iter().rev() {
                done.insert(x);
                out.push(x);
            }
        }
        out
    }
}

fn find(uf: &mut [usize], mut a: usize) -> usize {
    while uf[a] != a {
        uf[a] = uf[uf[a]];
        a = uf[a];
    }
    a
}
fn union(uf: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(uf, a), find(uf, b));
    if ra != rb {
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        uf[hi] = lo;
    }
}

struct Skel {
    handle: i32,
    /// Node indices in bone order.
    bones: Vec<usize>,
    /// ufbx node element id → bone index.
    by_element: HashMap<u32, u32>,
    bind_world: Vec<Mat4>,
}

// ------------------------------------------------------------------ build

fn build(im: &mut Imp<'_>, sc: &ufbx::Scene, path: &str) -> R<()> {
    let g = Graph::new(sc);
    metadata(im, sc)?;
    dropped(im, sc);
    images(im, sc, path)?;

    // UV set names per material (the first mesh using it), to resolve a
    // texture's `UVSet` to an IR UV set index.
    for m in sc.meshes.iter() {
        let names: Vec<String> = m.uv_sets.iter().filter(|s| s.vertex_uv.exists).take(MAX_UV_SETS).map(|s| s.name.to_string()).collect();
        for mm in m.materials.iter() {
            im.uv_names.entry(mm.element.element_id).or_insert_with(|| names.clone());
        }
    }

    // Materials, in scene order.
    let mut mat_index: HashMap<u32, i32> = HashMap::new();
    for m in sc.materials.iter() {
        let h = material(im, m)?;
        mat_index.insert(m.element.element_id, h);
    }

    let skels = skeletons(im, sc, &g)?;
    let node_skel: HashMap<usize, usize> = skels.iter().enumerate().flat_map(|(s, k)| k.bones.iter().map(move |&n| (n, s))).collect();

    // Meshes. A mesh is skinned when its first skin deformer has a usable cluster.
    let mut mesh_handle: HashMap<u32, (i32, Option<usize>)> = HashMap::new();
    for (mi, m) in sc.meshes.iter().enumerate() {
        im.w.host().checkpoint(0.3 + 0.6 * mi as f32 / sc.meshes.len().max(1) as f32, "converting meshes")?;
        let skin = m.skin_deformers.first().map(|d| &**d).filter(|d| d.clusters.iter().any(|c| c.bone_node.is_some()));
        let skel = skin.and_then(|d| {
            d.clusters.iter().find_map(|c| c.bone_node.as_ref().and_then(|b| g.of(b)).and_then(|n| node_skel.get(&n).copied()))
        });
        let h = mesh(im, m, skin.zip(skel.map(|s| &skels[s])), &mat_index)?;
        mesh_handle.insert(m.element.element_id, (h, skel));
    }

    let (ir_index, skinned) = nodes(im, &g, &mesh_handle, &skels)?;
    rig_data(im, sc, &g, &skels, &ir_index)?;
    animations(im, sc, &g, &Placed { ir_index: &ir_index, skinned: &skinned, skels: &skels, node_skel: &node_skel })?;
    Ok(())
}

/// Constraints and bone rotation limits through the rig data JSON (ABI v3;
/// ADR-0056). On an older host table they are reported as dropped.
fn rig_data(im: &mut Imp<'_>, sc: &ufbx::Scene, g: &Graph<'_>, skels: &[Skel], ir_index: &[Option<i32>]) -> R<()> {
    use crate::constraints::{Ref, Scope};
    let mut refs: HashMap<u32, Ref> = HashMap::new();
    for (i, idx) in ir_index.iter().enumerate() {
        if let Some(n) = idx {
            refs.insert(g.nodes[i].element.element_id, Ref::Node(*n));
        }
    }
    for k in skels {
        for (&e, &b) in &k.by_element {
            refs.insert(e, Ref::Bone(k.handle, b));
        }
    }
    let skeletons = skels
        .iter()
        .map(|k| {
            let parents = k.bones.iter().map(|&i| g.bone_parent[i].and_then(|p| k.by_element.get(&g.nodes[p].element.element_id).copied())).collect();
            (k.handle, (k.bones.iter().map(|&i| g.nodes[i]).collect(), parents))
        })
        .collect();
    let got = crate::constraints::import(sc, &Scope { refs, skeletons, unit: file_unit(sc), y_up: file_up_is_y(sc) });
    if im.w.host().version() < RIG_API_V3 {
        let limited = got.bones.len() + got.constraints.iter().filter(|c| c.pointer("/kind/type").and_then(Value::as_str) == Some("limit_rotation")).count();
        let c = sc.constraints.len();
        if c + limited > 0 {
            im.w.report(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "FBX_CONSTRAINTS_DROPPED",
                &format!("{c} constraint(s) and the rotation limits of {limited} bone(s) not imported: the host's plugin ABI (v{}) has no rig data (v3 needed)", im.w.host().version()),
            );
        }
        return Ok(());
    }
    for (code, category, severity, message) in &got.notes {
        im.w.report(*category, *severity, code, message);
    }
    if let Some(doc) = got.document() {
        // RIG_ERR_INVALID: some parts rejected (reported by the host); the rest applied.
        match im.w.set_rig_json(&doc.to_string()) {
            Ok(()) | Err(RIG_ERR_INVALID) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn raw_setting(sc: &ufbx::Scene, k: &str) -> Option<i64> {
    ufbx::find_prop(&sc.settings.props, k).filter(|p| !(p.flags & ufbx::PropFlags::NOT_FOUND).any()).map(|p| p.value_int)
}

/// Metres per unit of the file's own numbers (GlobalSettings; cm by default).
fn file_unit(sc: &ufbx::Scene) -> f64 {
    ufbx::find_prop(&sc.settings.props, "UnitScaleFactor")
        .filter(|p| !(p.flags & ufbx::PropFlags::NOT_FOUND).any())
        .map(|p| p.value_vec4.x * 0.01)
        .filter(|u| u.is_finite() && *u > 0.0)
        .unwrap_or(0.01)
}

/// The file's own up axis is +Y (the axes of numbers ufbx does not convert).
fn file_up_is_y(sc: &ufbx::Scene) -> bool {
    raw_setting(sc, "UpAxis") == Some(1) && raw_setting(sc, "UpAxisSign").unwrap_or(1) >= 0
}

fn metadata(im: &mut Imp<'_>, sc: &ufbx::Scene) -> R<()> {
    // The file's own GlobalSettings (ufbx's converted `axes` are the target).
    let s = &sc.settings;
    let raw = |k: &str| ufbx::find_prop(&s.props, k).filter(|p| !(p.flags & ufbx::PropFlags::NOT_FOUND).any());
    let up = match (raw("UpAxis").map(|p| p.value_int), raw("UpAxisSign").map_or(1, |p| p.value_int)) {
        (Some(0), sign) => if sign < 0 { "-x" } else { "x" },
        (Some(1), sign) => if sign < 0 { "-y" } else { "y" },
        (Some(2), sign) => if sign < 0 { "-z" } else { "z" },
        _ => axis_name(s.original_axis_up),
    };
    let unit = raw("UnitScaleFactor")
        .map(|p| p.value_vec4.x * 0.01)
        .or(Some(s.original_unit_meters))
        .filter(|u| u.is_finite() && *u > 0.0)
        .unwrap_or(0.01);
    im.w.set_metadata("format", "\"fbx\"")?;
    // The IR records Y/Z up only; the exact axis is in `fbx:source`.
    if matches!(up, "y" | "z") {
        im.w.set_metadata("source_up_axis", &Value::from(up).to_string())?;
    }
    im.w.set_metadata("source_unit_scale_meters", &Value::from(unit).to_string())?;
    let source = serde_json::json!({
        "version": sc.metadata.version,
        "creator": &*sc.metadata.creator,
        "ascii": sc.metadata.ascii,
        "up_axis": up,
        "unit_meters": unit,
    });
    im.w.set_extension(SOURCE_KEY, &source.to_string())?;
    if up != "y" || (unit - 1.0).abs() > 1e-9 {
        im.w.report(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "FBX_SPACE_CONVERTED",
            &format!("converted from {up}-up, {unit} m per unit to Y-up metres"),
        );
    }
    for w in sc.metadata.warnings.iter() {
        im.w.report(RIG_CAT_WARNING, RIG_SEV_LOW, "FBX_PARSER_WARNING", &format!("{} (count {})", &*w.description, w.count.max(1)));
    }
    Ok(())
}

/// Content the IR cannot carry, reported per kind.
fn dropped(im: &mut Imp<'_>, sc: &ufbx::Scene) {
    // Constraints are read by `rig_data` (ADR-0056).
    let kinds: [(&'static str, u32, &'static str, usize); 6] = [
        ("FBX_CAMERAS_DROPPED", RIG_SEV_LOW, "cameras are not imported", sc.cameras.len()),
        ("FBX_LIGHTS_DROPPED", RIG_SEV_LOW, "lights are not imported", sc.lights.len()),
        ("FBX_CURVES_DROPPED", RIG_SEV_LOW, "line/NURBS curves and surfaces are not imported", sc.line_curves.len() + sc.nurbs_curves.len() + sc.nurbs_surfaces.len()),
        ("FBX_CACHE_DROPPED", RIG_SEV_MEDIUM, "vertex cache deformers are not imported", sc.cache_deformers.len()),
        ("FBX_CHARACTERS_DROPPED", RIG_SEV_LOW, "character definitions are not imported", sc.characters.len()),
        ("FBX_LOD_GROUPS_DROPPED", RIG_SEV_LOW, "LOD groups are imported as plain nodes", sc.lod_groups.len()),
    ];
    for (code, sev, msg, n) in kinds {
        im.tally_n(code, RIG_CAT_DROPPED, sev, msg, n);
    }
}

fn material(im: &mut Imp<'_>, m: &ufbx::Material) -> R<i32> {
    let v4 = |mm: &ufbx::MaterialMap| [mm.value_vec4.x, mm.value_vec4.y, mm.value_vec4.z, mm.value_vec4.w];
    let factor = |mm: &ufbx::MaterialMap| if mm.has_value { mm.value_vec4.x } else { 1.0 };
    let rgb = if m.pbr.base_color.has_value {
        let c = v4(&m.pbr.base_color);
        let f = factor(&m.pbr.base_factor);
        [c[0] * f, c[1] * f, c[2] * f]
    } else if m.fbx.diffuse_color.has_value {
        let c = v4(&m.fbx.diffuse_color);
        let f = factor(&m.fbx.diffuse_factor);
        [c[0] * f, c[1] * f, c[2] * f]
    } else {
        [0.8, 0.8, 0.8]
    };
    let e = &m.element;
    let alpha = prop_real(e, "Opacity").unwrap_or(if m.pbr.opacity.has_value { m.pbr.opacity.value_vec4.x } else { 1.0 });
    let metallic = prop_real(e, "bonewrite_metallic").or(m.pbr.metalness.has_value.then_some(m.pbr.metalness.value_vec4.x)).unwrap_or(0.0);
    let roughness = prop_real(e, "bonewrite_roughness").or(m.pbr.roughness.has_value.then_some(m.pbr.roughness.value_vec4.x)).unwrap_or(0.5);
    let clamp = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) as f32 } else { 0.0 };
    let color = [clamp(rgb[0]), clamp(rgb[1]), clamp(rgb[2]), clamp(alpha)];
    let name = if e.name.is_empty() { format!("material_{}", e.typed_id) } else { e.name.to_string() };
    let h = im.w.add_material(&name, color, clamp(metallic), clamp(roughness))?;

    // Emissive factor (linear RGB); the colour times the factor.
    let emis_c = if m.pbr.emission_color.has_value { v4(&m.pbr.emission_color) } else { [0.0; 4] };
    let emis_f = factor(&m.pbr.emission_factor);
    let mut ext = RigMaterialExt::default();
    let ef = |v: f64| if v.is_finite() { v.max(0.0) as f32 } else { 0.0 };
    ext.emissive_factor = [ef(emis_c[0] * emis_f), ef(emis_c[1] * emis_f), ef(emis_c[2] * emis_f)];
    if let Some(v) = prop_real(e, "bonewrite_alpha_mode") {
        ext.alpha_mode = (v.round().clamp(0.0, 2.0)) as u32;
    }
    if let Some(v) = prop_real(e, "bonewrite_alpha_cutoff") {
        ext.alpha_cutoff = clamp(v);
    }
    if let Some(v) = prop_real(e, "bonewrite_normal_scale") {
        ext.normal_scale = ef(v);
    }
    if let Some(v) = prop_real(e, "bonewrite_occlusion_strength") {
        ext.occlusion_strength = clamp(v);
    }
    ext.double_sided = u32::from(prop_real(e, "bonewrite_double_sided").is_some_and(|v| v != 0.0));
    textures(im, m, h, &mut ext)?;
    if ext != RigMaterialExt::default() {
        im.w.set_material_ext(h, &ext)?;
    }

    // Every other channel (specular, ambient, user properties…) is kept.
    let (kept, skipped) = kept_props(e, |p| !MATERIAL_MAPPED.contains(&&*p.name));
    keep_props(im, props_key("material", h), kept, skipped)?;
    Ok(h)
}

// ------------------------------------------------------------------ images

/// A relative file name that stays inside the FBX's directory: `/`
/// separated, no `.` / `..` / empty components, no drive or absolute prefix.
pub(crate) fn safe_relative(s: &str) -> Option<String> {
    let s = s.replace('\\', "/");
    if s.starts_with('/') || s.contains(':') || s.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for c in s.split('/') {
        match c {
            "." => {}
            "" | ".." => return None,
            c => parts.push(c),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Last path component (either separator).
fn basename(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

fn image_mime(data: &[u8], name: &str) -> String {
    let m = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else if data.starts_with(b"DDS ") {
        "image/vnd-ms.dds"
    } else {
        match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("bmp") => "image/bmp",
            Some("tga") => "image/x-tga",
            Some("tif" | "tiff") => "image/tiff",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("dds") => "image/vnd-ms.dds",
            _ => "",
        }
    };
    m.to_string()
}

/// Add one image: embedded bytes first, then the file next to the FBX.
fn add_image(im: &mut Imp<'_>, base: &std::path::Path, label: &str, filename: &str, absolute: &str, relative: &str, content: &[u8]) -> Option<i32> {
    let rel = safe_relative(relative);
    let plain = [absolute, relative, filename].iter().map(|s| basename(s)).find(|s| !s.is_empty()).map(str::to_string);
    let uri = rel.clone().or_else(|| plain.clone());
    let name = plain.clone().unwrap_or_else(|| label.to_string());
    let mut data: Option<Vec<u8>> = (!content.is_empty()).then(|| content.to_vec());
    if data.is_none() {
        // Only paths inside the FBX's own directory are tried.
        let mut tried: Vec<String> = Vec::new();
        for cand in [rel.clone(), plain.as_deref().and_then(safe_relative)].into_iter().flatten() {
            if tried.contains(&cand) {
                continue;
            }
            if let Some(p) = base.join(&cand).to_str()
                && let Ok(bytes) = im.w.host().read_file(p)
                && !bytes.is_empty()
            {
                data = Some(bytes);
                break;
            }
            tried.push(cand);
        }
    }
    let missing = data.is_none();
    let bytes = data.unwrap_or_default();
    let info = ImageInfo { name: name.clone(), mime_type: image_mime(&bytes, &name), data: &bytes, uri };
    match im.w.add_image(&info) {
        Ok(h) => {
            if missing {
                im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_IMAGE_MISSING", &format!("image '{name}' has no embedded data and the file was not found next to the FBX; kept without pixels (uri only)"));
            }
            Some(h)
        }
        Err(_) => {
            im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_IMAGE_REJECTED", &format!("image '{name}' was rejected by the host (too large or invalid) and is dropped"));
            None
        }
    }
}

fn images(im: &mut Imp<'_>, sc: &ufbx::Scene, path: &str) -> R<()> {
    let base = std::path::Path::new(path).parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let mut out = Vec::with_capacity(sc.texture_files.len());
    for (i, f) in sc.texture_files.iter().enumerate() {
        im.w.host().checkpoint(0.3, "reading images")?;
        let h = add_image(im, &base, &format!("image_{i}"), &f.filename, &f.absolute_filename, &f.relative_filename, &f.content);
        out.push(h);
    }
    im.images = out;
    Ok(())
}

/// The IR image of a texture (None when it has no usable file or bytes).
fn image_of(im: &mut Imp<'_>, t: &ufbx::Texture) -> Option<i32> {
    if t.has_file {
        return im.images.get(t.file_index as usize).copied().flatten();
    }
    if t.content.is_empty() {
        return None;
    }
    if let Some(h) = im.loose_images.get(&t.element.element_id) {
        return *h;
    }
    let label = if t.element.name.is_empty() { format!("texture_{}", t.element.typed_id) } else { t.element.name.to_string() };
    let h = add_image(im, std::path::Path::new(""), &label, "", "", "", &t.content);
    im.loose_images.insert(t.element.element_id, h);
    h
}

/// Identity of the image a texture reads (same file ⇒ same key).
fn image_key(t: &ufbx::Texture) -> i64 {
    if t.has_file { i64::from(t.file_index) } else { -1 - i64::from(t.element.element_id) }
}

/// ufbx matrix → 2D affine `[[a, b, tx], [c, d, ty]]`.
fn affine2(m: &ufbx::Matrix) -> [[f64; 3]; 2] {
    [[m.m00, m.m01, m.m03], [m.m10, m.m11, m.m13]]
}

/// Decompose the sampling transform (`uv' = T·R·S·uv`, IR UV space, v down)
/// from the FBX one (v up): conjugation by `v → 1 - v`. The flag is set
/// when the matrix has shear and cannot be represented exactly.
fn uv_transform_ir(a: &[[f64; 3]; 2]) -> ([f32; 2], f32, [f32; 2], bool) {
    let (m00, m01, tx, m10, m11, ty) = (a[0][0], a[0][1], a[0][2], a[1][0], a[1][1], a[1][2]);
    // F·M·F
    let (ia, ib, itx) = (m00, -m01, tx + m01);
    let (ic, id, ity) = (-m10, m11, 1.0 - m11 - ty);
    let sx = ia.hypot(ic);
    let theta = ic.atan2(ia);
    let mut sy = ib.hypot(id);
    if ia * id - ib * ic < 0.0 {
        sy = -sy;
    }
    let (s, c) = theta.sin_cos();
    let shear = (ib + sy * s).abs().max((id - sy * c).abs()) > 1e-4 * (1.0 + sx.max(sy.abs()));
    ([itx as f32, ity as f32], theta as f32, [sx as f32, sy as f32], shear)
}

fn textures(im: &mut Imp<'_>, m: &ufbx::Material, h: i32, ext: &mut RigMaterialExt) -> R<()> {
    fn tex(mm: &ufbx::MaterialMap) -> Option<&ufbx::Texture> {
        if mm.texture_enabled { mm.texture.as_deref() } else { None }
    }
    let base = tex(&m.pbr.base_color).or_else(|| tex(&m.fbx.diffuse_color));
    let normal = tex(&m.pbr.normal_map).or_else(|| tex(&m.fbx.normal_map));
    let bump = if normal.is_none() { tex(&m.fbx.bump) } else { None };
    let emissive = tex(&m.pbr.emission_color).or_else(|| tex(&m.fbx.emission_color));
    let private = |name: &str| m.textures.iter().find(|t| &*t.material_prop == name).map(|t| &*t.texture);
    let occlusion = tex(&m.pbr.ambient_occlusion).or_else(|| private(PRIVATE_OCC_TEXTURE));
    let (rough, metal) = (tex(&m.pbr.roughness), tex(&m.pbr.metalness));
    let opacity = tex(&m.pbr.opacity).or_else(|| tex(&m.pbr.transmission_factor));

    let mut used: Vec<u32> = Vec::new();
    let mut slots: Vec<(u32, &ufbx::Texture)> = Vec::new();
    if let Some(t) = base {
        slots.push((RIG_TEX_BASE_COLOR, t));
    }
    if let Some(t) = normal {
        slots.push((RIG_TEX_NORMAL, t));
    } else if let Some(t) = bump {
        slots.push((RIG_TEX_NORMAL, t));
        im.tally("FBX_BUMP_AS_NORMAL", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "a bump map is carried in the normal-map slot (it is a height map, not a tangent-space normal map)");
    }
    if let Some(t) = emissive {
        slots.push((RIG_TEX_EMISSIVE, t));
        if ext.emissive_factor == [0.0; 3] {
            // FBX textures replace the colour; the IR multiplies by the factor.
            ext.emissive_factor = [1.0; 3];
            im.tally("FBX_EMISSIVE_FACTOR_SET", RIG_CAT_CONVERTED, RIG_SEV_INFO, "emissive texture on a black emissive colour: emissive factor set to 1 (IR multiplies texture by factor)");
        }
    }
    if let Some(t) = occlusion {
        slots.push((RIG_TEX_OCCLUSION, t));
    }
    match (private(PRIVATE_MR_TEXTURE), rough, metal) {
        (Some(t), _, _) => slots.push((RIG_TEX_METALLIC_ROUGHNESS, t)),
        (None, Some(r), Some(mt)) if image_key(r) == image_key(mt) => {
            slots.push((RIG_TEX_METALLIC_ROUGHNESS, r));
            im.tally("FBX_ROUGHNESS_METAL_MERGED", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "roughness and metalness textures sharing one image are carried as a metallic-roughness texture (channel layout assumed glTF-like)");
        }
        (None, None, None) => {}
        (None, r, mt) => {
            for t in [r, mt].into_iter().flatten() {
                im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_TEXTURE_UNMAPPED", &format!("material '{}': roughness/metalness texture '{}' cannot be mapped (needs one shared image)", &*m.element.name, &*t.element.name));
                used.push(t.element.element_id);
            }
        }
    }
    if let Some(o) = opacity {
        if base.is_some_and(|b| image_key(b) == image_key(o)) {
            ext.alpha_mode = ext.alpha_mode.max(RIG_ALPHA_BLEND);
            im.tally("FBX_OPACITY_AS_BLEND", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "opacity texture sharing the base-colour image: alpha mode set to Blend (the image's alpha channel is used)");
        } else {
            im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_TEXTURE_UNMAPPED", &format!("material '{}': opacity texture '{}' has no IR slot unless it shares the base-colour image", &*m.element.name, &*o.element.name));
        }
        used.push(o.element.element_id);
    }

    let names = im.uv_names.get(&m.element.element_id).cloned().unwrap_or_default();
    for (slot, t) in slots {
        used.push(t.element.element_id);
        let Some(image) = image_of(im, t) else {
            im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_TEXTURE_NO_IMAGE", &format!("material '{}': texture '{}' has no usable image (procedural, layered or without file) and is dropped", &*m.element.name, &*t.element.name));
            continue;
        };
        let mut d = RigTextureDesc::new(image);
        if !t.uv_set.is_empty() {
            match names.iter().position(|n| n.as_str() == &*t.uv_set) {
                Some(i) => d.uv_set = i as u32,
                None => im.tally("FBX_UV_SET_UNRESOLVED", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "a texture's UV set name matches no UV set of the mesh using the material; UV set 0 is used"),
            }
        }
        let wrap = |w: ufbx::WrapMode| if w == ufbx::WrapMode::Repeat { RIG_WRAP_REPEAT } else { RIG_WRAP_CLAMP_TO_EDGE };
        d.wrap_u = wrap(t.wrap_u);
        d.wrap_v = wrap(t.wrap_v);
        if t.has_uv_transform {
            let (offset, rotation, scale, shear) = uv_transform_ir(&affine2(&t.uv_to_texture));
            if [offset[0], offset[1], rotation, scale[0], scale[1]].iter().all(|v| v.is_finite()) {
                d.has_transform = 1;
                d.offset = offset;
                d.rotation = rotation;
                d.scale = scale;
                if shear {
                    im.tally("FBX_UV_TRANSFORM_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "a texture's UV transform has shear; carried as translation, rotation and scale only");
                }
            } else {
                im.tally("FBX_UV_TRANSFORM_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "a texture's non-finite UV transform is dropped");
            }
        }
        if im.w.set_material_texture(h, slot, &d).is_err() {
            im.tally("FBX_TEXTURE_REJECTED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "a texture slot was rejected by the host and is dropped");
        }
    }

    // Anything connected that no slot carries.
    for mt in m.textures.iter() {
        let t = &*mt.texture;
        if !used.contains(&t.element.element_id) {
            im.w.report(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "FBX_TEXTURE_UNMAPPED",
                &format!("material '{}': texture '{}' on property '{}' has no IR slot and is dropped", &*m.element.name, &*t.element.name, &*mt.material_prop),
            );
            used.push(t.element.element_id);
        }
    }
    Ok(())
}

fn keep_props(im: &mut Imp<'_>, key: String, kept: Option<Value>, skipped: usize) -> R<()> {
    im.tally_n("FBX_PROPERTIES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "properties without a portable value (blobs, references, compounds, non-finite numbers) are not imported", skipped);
    if let Some(v) = kept {
        im.tally("FBX_PROPERTIES_KEPT", RIG_CAT_READ, RIG_SEV_INFO, "user-defined and unmapped material properties kept in the extension bag (fbx:*:props) and written back on FBX export");
        im.w.set_extension(&key, &v.to_string())?;
    }
    Ok(())
}

// ------------------------------------------------------------------ skeletons

fn skeletons(im: &mut Imp<'_>, sc: &ufbx::Scene, g: &Graph<'_>) -> R<Vec<Skel>> {
    let n = g.nodes.len();
    let mut uf: Vec<usize> = (0..n).collect();
    for i in 0..n {
        if let (true, Some(p)) = (g.is_bone[i], g.bone_parent[i]) {
            union(&mut uf, i, p);
        }
    }
    for d in sc.skin_deformers.iter() {
        let bones: Vec<usize> = d.clusters.iter().filter_map(|c| c.bone_node.as_ref().and_then(|b| g.of(b))).filter(|&i| g.is_bone[i]).collect();
        for w in bones.windows(2) {
            union(&mut uf, w[0], w[1]);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in (0..n).filter(|&i| g.is_bone[i]) {
        let r = find(&mut uf, i);
        groups.entry(r).or_default().push(i);
    }
    // Bonewrite's own files: every root bone of one IR skeleton carries its
    // index, so roots no skin cluster ties together (unweighted IK/control
    // bones) rejoin it. Each part keeps its own order, parts in file order.
    let mut orders: Vec<Vec<usize>> = Vec::with_capacity(groups.len());
    let mut by_index: HashMap<i64, usize> = HashMap::new();
    for members in groups.into_values() {
        let order = g.parents_first(members, |i| g.bone_parent[i]);
        let index = order.iter().filter(|&&i| g.bone_parent[i].is_none()).find_map(|&i| prop_int(&g.nodes[i].element, SKELETON_INDEX_PROP));
        match index.and_then(|s| by_index.get(&s).copied()) {
            Some(at) => orders[at].extend(order),
            None => {
                if let Some(s) = index {
                    by_index.insert(s, orders.len());
                }
                orders.push(order);
            }
        }
    }

    // Bind worlds from the clusters (TransformLink), first one wins.
    let mut bind: HashMap<usize, Mat4> = HashMap::new();
    let mut deform: Vec<bool> = vec![false; n];
    for d in sc.skin_deformers.iter() {
        for c in d.clusters.iter() {
            let Some(b) = c.bone_node.as_ref().and_then(|b| g.of(b)) else { continue };
            deform[b] = true;
            let m = mat(&c.bind_to_world);
            match bind.get(&b) {
                Some(prev) if max_diff(prev, &m) > BIND_TOL => {
                    im.tally("FBX_BIND_MISMATCH", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "a bone's bind pose differs between skins; the first is used for bind_local (each mesh keeps its exact inverse bind matrices)");
                }
                Some(_) => {}
                None => {
                    bind.insert(b, m);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(orders.len());
    for (k, order) in orders.into_iter().enumerate() {
        let slot: HashMap<usize, u32> = order.iter().enumerate().map(|(b, &i)| (i, b as u32)).collect();
        let parent_of = |i: usize| g.bone_parent[i].and_then(|p| slot.get(&p).copied());

        // Ids: round-tripped `bonewrite_id`s when they are all valid and unique.
        let ids: Vec<Option<u32>> = order.iter().map(|&i| prop_int(&g.nodes[i].element, "bonewrite_id").and_then(|v| u32::try_from(v).ok())).collect();
        let unique = ids.iter().all(Option::is_some) && {
            let mut s: Vec<u32> = ids.iter().flatten().copied().collect();
            s.sort_unstable();
            s.windows(2).all(|w| w[0] != w[1])
        };

        let bind_world: Vec<Mat4> = order.iter().map(|i| bind.get(i).copied().unwrap_or(g.world[*i])).collect();
        let mut rest = Vec::with_capacity(order.len());
        let mut bindl = Vec::with_capacity(order.len());
        for (b, &i) in order.iter().enumerate() {
            let p = parent_of(i);
            let (rest_m, bind_m) = match p {
                Some(p) => {
                    let pi = order[p as usize];
                    let rl = mat4_inverse(&g.world[pi]).map(|inv| mat4_mul(&inv, &g.world[i]));
                    let bl = mat4_inverse(&bind_world[p as usize]).map(|inv| mat4_mul(&inv, &bind_world[b]));
                    match (rl, bl) {
                        (Some(r), Some(bl)) => (r, bl),
                        _ => return Err(im.fail("FBX_SKELETON", format!("bone '{}' has a singular parent transform", &*g.nodes[i].element.name))),
                    }
                }
                None => (g.world[i], bind_world[b]),
            };
            let (rt, rsh) = decompose(&rest_m);
            let (bt, bsh) = decompose(&bind_m);
            if rsh || bsh {
                im.tally("FBX_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared bone transform decomposed to TRS");
            }
            rest.push(rt);
            bindl.push(bt);
        }

        let mut len: Vec<Option<f64>> = order.iter().map(|&i| prop_real(&g.nodes[i].element, "bonewrite_length").filter(|l| *l >= 0.0)).collect();
        let mut derived = false;
        for b in 0..order.len() {
            if len[b].is_none() {
                len[b] = (0..order.len()).find(|&c| parent_of(order[c]) == Some(b as u32)).map(|c| bw_math::length(rest[c].t)).filter(|l| *l > 1e-9);
                derived = true;
            }
        }
        for b in 0..order.len() {
            if len[b].is_none() {
                len[b] = Some(parent_of(order[b]).and_then(|p| len[p as usize]).unwrap_or(0.1));
            }
        }
        if derived {
            im.tally("BONE_LENGTH_DERIVED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "FBX bones carry no reliable length; derived from child bone distances");
        }

        let root = &g.nodes[order[0]];
        let sname = prop(&root.element, "bonewrite_skeleton").map(|p| p.value_str.to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| {
            let top = g.parent[order[0]].filter(|&p| !g.nodes[p].is_root).map(|p| &g.nodes[p].element.name);
            match top {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => format!("skeleton_{k}"),
            }
        });
        let handle = im.w.add_skeleton(&sname)?;
        for (b, &i) in order.iter().enumerate() {
            let e = &g.nodes[i].element;
            let name = if e.name.is_empty() { format!("bone_{}", e.typed_id) } else { e.name.to_string() };
            im.w.add_bone(
                handle,
                &BoneArgs {
                    id: if unique { ids[b].unwrap_or(0) } else { e.typed_id },
                    parent_index: parent_of(i).map_or(-1, |p| p as i32),
                    name: &name,
                    rest_local: rig(&rest[b]),
                    bind_local: rig(&bindl[b]),
                    length: len[b].unwrap_or(0.1),
                    roll: prop_real(e, "bonewrite_roll").unwrap_or(0.0),
                    deform: prop_int(e, "bonewrite_deform").map_or(deform[i], |v| v != 0),
                    role: prop_int(e, "bonewrite_role").and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
                },
            )?;
            let (kept, skipped) = user_props(e);
            let id = if unique { ids[b].unwrap_or(0) } else { e.typed_id };
            keep_props(im, props_key("bone", format!("{handle}:{id}")), kept, skipped)?;
        }
        let by_element = order.iter().enumerate().map(|(b, &i)| (g.nodes[i].element.element_id, b as u32)).collect();
        out.push(Skel { handle, bones: order, by_element, bind_world });
    }
    Ok(out)
}

// ------------------------------------------------------------------ meshes

fn bits3(v: ufbx::Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

fn mesh(im: &mut Imp<'_>, m: &ufbx::Mesh, skin: Option<(&ufbx::SkinDeformer, &Skel)>, mat_index: &HashMap<u32, i32>) -> R<i32> {
    let e = &m.element;
    let name = if e.name.is_empty() { format!("mesh_{}", e.typed_id) } else { e.name.to_string() };
    let nv = m.vertices.len();
    if !m.vertex_position.exists {
        return Err(im.fail("FBX_MESH", format!("mesh '{name}' has no vertex positions")));
    }

    // Bind placement for skinned meshes: positions become G·v (ADR-0016).
    let g_mat = skin.and_then(|(d, _)| d.clusters.iter().find(|c| c.bone_node.is_some())).map(|c| mat4_mul(&mat(&c.bind_to_world), &mat(&c.geometry_to_bone)));
    let g_mat = g_mat.unwrap_or(IDENTITY);
    let nrm_m = normal_matrix(&g_mat);
    // Directions pass through untouched (bit-exact) unless G changes them.
    let moved = g_mat != IDENTITY;
    let dir = |m: &Mat4, v: [f64; 3]| if moved { unit(transform_dir(m, v)) } else { v };

    let uv_sets: Vec<&ufbx::UvSet> = m.uv_sets.iter().filter(|s| s.vertex_uv.exists).collect();
    let color_sets: Vec<&ufbx::ColorSet> = m.color_sets.iter().filter(|s| s.vertex_color.exists).collect();
    if uv_sets.len() > MAX_UV_SETS {
        im.tally_n("FBX_UV_SETS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "UV sets beyond the 8 the IR carries dropped", uv_sets.len() - MAX_UV_SETS);
    }
    if color_sets.len() > MAX_COLOR_SETS {
        im.tally_n("FBX_COLOR_SETS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "color sets beyond the 8 the IR carries dropped", color_sets.len() - MAX_COLOR_SETS);
    }
    let uv_sets = &uv_sets[..uv_sets.len().min(MAX_UV_SETS)];
    let color_sets = &color_sets[..color_sets.len().min(MAX_COLOR_SETS)];
    if !uv_sets.is_empty() {
        im.tally("FBX_UV_FLIPPED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "UV origin moved from bottom-left (FBX) to top-left (IR): v = 1 - v");
    }
    let normals = m.vertex_normal.exists;
    let tangents = m.vertex_tangent.exists && m.vertex_bitangent.exists && normals;

    // Triangulate and weld polygon-vertices.
    let mut weld: HashMap<Vec<u64>, u32> = HashMap::new();
    let mut corner_cp: Vec<u32> = Vec::new();
    let mut corner_ix: Vec<u32> = Vec::new();
    // (material slot, triangle's three welded vertices)
    let mut tris: Vec<(u32, [u32; 3])> = Vec::with_capacity(m.num_triangles);
    let mut scratch = vec![0u32; m.max_face_triangles.max(1) * 3];
    let mut polys = 0usize;
    let mut degenerate = 0usize;
    let mut bad_index = 0usize;
    for (f, face) in m.faces.iter().enumerate() {
        if face.num_indices < 3 {
            degenerate += 1;
            continue;
        }
        if face.num_indices > 3 {
            polys += 1;
        }
        let nt = ufbx::triangulate_face(&mut scratch, m, *face) as usize;
        let slot = m.face_material.get(f).copied().unwrap_or(0);
        for t in scratch[..nt * 3].as_chunks::<3>().0 {
            let mut tri = [0u32; 3];
            for (k, &ix) in t.iter().enumerate() {
                let ix = ix as usize;
                let Some(&cp) = m.vertex_indices.get(ix) else {
                    bad_index += 1;
                    continue;
                };
                if cp as usize >= nv {
                    bad_index += 1;
                    continue;
                }
                let mut key: Vec<u64> = Vec::with_capacity(4 + 3 + uv_sets.len() * 2 + color_sets.len() * 4);
                key.push(cp as u64);
                if normals {
                    key.extend(bits3(ufbx::get_vertex_vec3(&m.vertex_normal, ix)));
                }
                if tangents {
                    key.extend(bits3(ufbx::get_vertex_vec3(&m.vertex_tangent, ix)));
                    key.extend(bits3(ufbx::get_vertex_vec3(&m.vertex_bitangent, ix)));
                }
                for s in uv_sets {
                    let uv = ufbx::get_vertex_vec2(&s.vertex_uv, ix);
                    key.extend([uv.x.to_bits(), uv.y.to_bits()]);
                }
                for s in color_sets {
                    let c = ufbx::get_vertex_vec4(&s.vertex_color, ix);
                    key.extend([c.x.to_bits(), c.y.to_bits(), c.z.to_bits(), c.w.to_bits()]);
                }
                let next = corner_cp.len() as u32;
                tri[k] = *weld.entry(key).or_insert_with(|| {
                    corner_cp.push(cp);
                    corner_ix.push(ix as u32);
                    next
                });
            }
            tris.push((slot, tri));
        }
    }
    if bad_index > 0 {
        return Err(im.fail("FBX_MESH", format!("mesh '{name}': {bad_index} polygon-vertex index(es) out of range")));
    }
    if polys > 0 {
        im.tally_n("FBX_TRIANGULATED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "polygons with more than three corners triangulated", polys);
    }
    im.tally_n("FBX_POINT_LINE_FACES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "point and line faces dropped", degenerate);

    // Order welded vertices by control point (first appearance breaks ties),
    // so a file whose control points are already unique vertices keeps its
    // vertex order exactly.
    let mut perm: Vec<u32> = (0..corner_cp.len() as u32).collect();
    perm.sort_by_key(|&v| (corner_cp[v as usize], v));
    let mut remap = vec![0u32; perm.len()];
    for (new, &old) in perm.iter().enumerate() {
        remap[old as usize] = new as u32;
    }
    let corner_cp: Vec<u32> = perm.iter().map(|&o| corner_cp[o as usize]).collect();
    let corner_ix: Vec<u32> = perm.iter().map(|&o| corner_ix[o as usize]).collect();
    for t in &mut tris {
        t.1 = t.1.map(|v| remap[v as usize]);
    }
    let mut used = vec![false; nv];
    for &cp in &corner_cp {
        used[cp as usize] = true;
    }
    let loose = used.iter().filter(|u| !**u).count();
    im.tally_n("FBX_LOOSE_VERTICES_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "control points not used by any polygon dropped", loose);

    // Submeshes: stable order by material slot.
    let has_mats = !m.materials.is_empty();
    if has_mats {
        tris.sort_by_key(|t| t.0);
    }
    let indices: Vec<u32> = tris.iter().flat_map(|t| t.1).collect();
    let positions: Vec<[f32; 3]> = corner_cp
        .iter()
        .map(|&cp| {
            let v = m.vertices[cp as usize];
            f32x3(mat4_transform_point(&g_mat, [v.x, v.y, v.z]))
        })
        .collect();
    if positions.iter().flatten().any(|v| !v.is_finite()) {
        return Err(im.fail("FBX_MESH", format!("mesh '{name}' has non-finite vertex positions")));
    }
    let h = im.w.add_mesh(&name, &positions, &indices)?;

    if normals {
        let data: Vec<f32> = corner_ix
            .iter()
            .flat_map(|&ix| {
                let n = ufbx::get_vertex_vec3(&m.vertex_normal, ix as usize);
                f32x3(dir(&nrm_m, [n.x, n.y, n.z]))
            })
            .collect();
        if data.iter().all(|v| v.is_finite()) {
            im.w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, &data)?;
        } else {
            im.tally("FBX_BAD_NORMALS", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "non-finite normals dropped");
        }
    }
    if tangents {
        let data: Vec<f32> = corner_ix
            .iter()
            .flat_map(|&ix| {
                let ix = ix as usize;
                let v = |vv: &ufbx::VertexVec3| {
                    let a = ufbx::get_vertex_vec3(vv, ix);
                    [a.x, a.y, a.z]
                };
                let n = dir(&nrm_m, v(&m.vertex_normal));
                let t = dir(&g_mat, v(&m.vertex_tangent));
                let b = dir(&g_mat, v(&m.vertex_bitangent));
                let w = if bw_math::dot(bw_math::cross(n, t), b) < 0.0 { -1.0 } else { 1.0 };
                [t[0] as f32, t[1] as f32, t[2] as f32, w]
            })
            .collect();
        if data.iter().all(|v| v.is_finite()) {
            im.w.set_vertex_attr(h, RIG_ATTR_TANGENT, 0, &data)?;
        }
    }
    for (s, set) in uv_sets.iter().enumerate() {
        let data: Vec<f32> = corner_ix
            .iter()
            .flat_map(|&ix| {
                let uv = ufbx::get_vertex_vec2(&set.vertex_uv, ix as usize);
                [uv.x as f32, (1.0 - uv.y) as f32]
            })
            .collect();
        im.w.set_vertex_attr(h, RIG_ATTR_UV, s as u32, &data)?;
    }
    for (s, set) in color_sets.iter().enumerate() {
        let data: Vec<f32> = corner_ix
            .iter()
            .flat_map(|&ix| {
                let c = ufbx::get_vertex_vec4(&set.vertex_color, ix as usize);
                [c.x as f32, c.y as f32, c.z as f32, c.w as f32]
            })
            .collect();
        im.w.set_vertex_attr(h, RIG_ATTR_COLOR, s as u32, &data)?;
    }

    if has_mats {
        let mut start = 0usize;
        while start < tris.len() {
            let slot = tris[start].0;
            let end = tris[start..].iter().position(|t| t.0 != slot).map_or(tris.len(), |p| start + p);
            let mat = m.materials.get(slot as usize).and_then(|mm| mat_index.get(&mm.element.element_id)).copied().unwrap_or(-1);
            im.w.add_submesh(h, (start * 3) as u32, ((end - start) * 3) as u32, mat)?;
            start = end;
        }
    }

    if let Some((d, sk)) = skin {
        skin_weights(im, m, d, sk, h, &g_mat, &corner_cp)?;
    }
    if m.skin_deformers.len() > 1 {
        im.tally_n("FBX_EXTRA_SKIN_DROPPED", RIG_CAT_DROPPED, RIG_SEV_HIGH, "additional skin deformers on one mesh dropped (only the first is imported)", m.skin_deformers.len() - 1);
    }
    morphs(im, m, h, &g_mat, &corner_cp)?;
    Ok(h)
}

fn skin_weights(im: &mut Imp<'_>, m: &ufbx::Mesh, d: &ufbx::SkinDeformer, sk: &Skel, h: i32, g_mat: &Mat4, corner_cp: &[u32]) -> R<()> {
    if matches!(d.skinning_method, ufbx::SkinningMethod::DualQuaternion | ufbx::SkinningMethod::BlendedDqLinear) {
        im.tally("FBX_DQ_SKINNING", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "dual-quaternion skinning imported as linear blend skinning");
    }
    // Cluster index → bone slot.
    let cluster_bone: Vec<Option<u32>> =
        d.clusters.iter().map(|c| c.bone_node.as_ref().and_then(|b| sk.by_element.get(&b.element.element_id).copied())).collect();
    let Some(g_inv) = mat4_inverse(g_mat) else {
        return Err(im.fail("FBX_SKIN", format!("mesh '{}': singular bind placement", &*m.element.name)));
    };
    // IBMs: bones without clusters bind at their bind world.
    let mut ibm: Vec<Mat4> = sk.bind_world.iter().map(|w| mat4_inverse(w).unwrap_or(IDENTITY)).collect();
    for (ci, c) in d.clusters.iter().enumerate() {
        if let Some(b) = cluster_bone[ci] {
            ibm[b as usize] = mat4_mul(&mat(&c.geometry_to_bone), &g_inv);
        }
    }

    let mut counts = Vec::with_capacity(corner_cp.len());
    let mut bones = Vec::new();
    let mut weights = Vec::new();
    let mut orphan = 0usize;
    for &cp in corner_cp {
        let Some(sv) = d.vertices.get(cp as usize) else {
            counts.push(0);
            continue;
        };
        let mut acc: Vec<(u32, f32)> = Vec::with_capacity(sv.num_weights as usize);
        let begin = sv.weight_begin as usize;
        for w in d.weights.get(begin..begin + sv.num_weights as usize).unwrap_or(&[]) {
            match cluster_bone.get(w.cluster_index as usize).copied().flatten() {
                Some(b) if w.weight.is_finite() && w.weight > 0.0 => match acc.iter_mut().find(|a| a.0 == b) {
                    Some(a) => a.1 += w.weight as f32,
                    None => acc.push((b, w.weight as f32)),
                },
                Some(_) => {}
                None => orphan += 1,
            }
        }
        counts.push(acc.len() as u32);
        for (b, w) in acc {
            bones.push(b);
            weights.push(w);
        }
    }
    im.tally_n("FBX_ORPHAN_WEIGHTS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "skin weights of clusters without a bone dropped", orphan);
    im.w.set_skin(h, sk.handle, &counts, &bones, &weights, &ibm)
}

fn morphs(im: &mut Imp<'_>, m: &ufbx::Mesh, h: i32, g_mat: &Mat4, corner_cp: &[u32]) -> R<()> {
    let nrm_m = normal_matrix(g_mat);
    for d in m.blend_deformers.iter() {
        for ch in d.channels.iter() {
            let shape = ch.keyframes.last().map(|k| &k.shape).or(ch.target_shape.as_ref());
            let Some(shape) = shape else { continue };
            if ch.keyframes.len() > 1 {
                im.tally("FBX_INBETWEEN_SHAPES", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "in-between blend shapes dropped; the full-weight shape is kept");
            }
            let mut pos: HashMap<u32, ufbx::Vec3> = HashMap::with_capacity(shape.offset_vertices.len());
            let mut nrm: HashMap<u32, ufbx::Vec3> = HashMap::new();
            for (k, &v) in shape.offset_vertices.iter().enumerate() {
                if let Some(p) = shape.position_offsets.get(k) {
                    let wgt = shape.offset_weights.get(k).copied().unwrap_or(1.0);
                    pos.insert(v, ufbx::Vec3 { x: p.x * wgt, y: p.y * wgt, z: p.z * wgt });
                }
                if let Some(n) = shape.normal_offsets.get(k) {
                    nrm.insert(v, *n);
                }
            }
            let zero = ufbx::Vec3 { x: 0.0, y: 0.0, z: 0.0 };
            let pd: Vec<[f32; 3]> = corner_cp
                .iter()
                .map(|cp| {
                    let p = pos.get(cp).copied().unwrap_or(zero);
                    f32x3(transform_dir(g_mat, [p.x, p.y, p.z]))
                })
                .collect();
            let nd: Option<Vec<[f32; 3]>> = (!nrm.is_empty()).then(|| {
                corner_cp
                    .iter()
                    .map(|cp| {
                        let n = nrm.get(cp).copied().unwrap_or(zero);
                        f32x3(transform_dir(&nrm_m, [n.x, n.y, n.z]))
                    })
                    .collect()
            });
            if pd.iter().flatten().chain(nd.iter().flatten().flatten()).any(|v| !v.is_finite()) {
                im.tally("FBX_BAD_MORPH", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "blend shapes with non-finite offsets dropped");
                continue;
            }
            let name = if ch.element.name.is_empty() { shape.element.name.to_string() } else { ch.element.name.to_string() };
            let weight = if ch.weight.is_finite() { ch.weight as f32 } else { 0.0 };
            im.w.add_morph(h, &name, &pd, nd.as_deref(), weight)?;
            let defaults = im.morph_defaults.entry(h).or_default();
            im.morph_chan.insert(ch.element.element_id, (h, defaults.len()));
            defaults.push(weight);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ nodes

/// (IR node handle per ufbx node, whether the node is a skinned-mesh root).
type Placement = (Vec<Option<i32>>, Vec<bool>);

fn nodes(im: &mut Imp<'_>, g: &Graph<'_>, mesh_handle: &HashMap<u32, (i32, Option<usize>)>, skels: &[Skel]) -> R<Placement> {
    let n = g.nodes.len();
    let candidates: Vec<usize> = (0..n).filter(|&i| !g.nodes[i].is_root && (!g.is_bone[i] || g.nodes[i].mesh.is_some())).collect();
    let order = g.parents_first(candidates, |i| g.parent[i]);
    let mut ir_index: Vec<Option<i32>> = vec![None; n];
    let mut ir_world: Vec<Mat4> = vec![IDENTITY; n];
    let mut skinned: Vec<bool> = vec![false; n];
    for i in order {
        let node = g.nodes[i];
        let mesh = node.mesh.as_ref().and_then(|m| mesh_handle.get(&m.element.element_id)).copied();
        let is_skinned = mesh.is_some_and(|(_, s)| s.is_some());
        let parent = g.parent[i].filter(|&p| !g.nodes[p].is_root);
        let (ir_parent, local) = if is_skinned {
            if parent.is_some() {
                im.tally("FBX_SKINNED_MESH_REROOTED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "skinned mesh nodes become identity root nodes (skinning is in scene space)");
            }
            (None, IDENTITY)
        } else {
            match parent {
                Some(p) if g.is_bone[p] && ir_index[p].is_none() => {
                    im.tally("FBX_NODE_UNDER_BONE", RIG_CAT_CONVERTED, RIG_SEV_LOW, "node parented to a bone re-rooted with its world transform baked in");
                    (None, g.world[i])
                }
                Some(p) if skinned[p] => {
                    im.tally("FBX_NODE_UNDER_SKINNED_MESH", RIG_CAT_CONVERTED, RIG_SEV_LOW, "child of a skinned mesh node re-rooted with its world transform baked in");
                    (None, g.world[i])
                }
                Some(p) => match (ir_index[p], mat4_inverse(&ir_world[p])) {
                    (Some(pi), Some(inv)) => (Some(pi), mat4_mul(&inv, &g.world[i])),
                    _ => (None, g.world[i]),
                },
                None => (None, g.world[i]),
            }
        };
        let (trs, sh) = decompose(&local);
        if sh {
            im.tally("FBX_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared node transform decomposed to TRS");
        }
        let e = &node.element;
        let name = if e.name.is_empty() { format!("node_{}", e.typed_id) } else { e.name.to_string() };
        let skel = mesh.and_then(|(_, s)| s).map_or(-1, |s| skels[s].handle);
        let idx = im.w.add_node(&name, ir_parent.unwrap_or(-1), rig(&trs), mesh.map_or(-1, |m| m.0), skel)?;
        ir_index[i] = Some(idx);
        let (kept, skipped) = user_props(e);
        keep_props(im, props_key("node", idx), kept, skipped)?;
        ir_world[i] = if is_skinned { IDENTITY } else { g.world[i] };
        skinned[i] = is_skinned;
    }
    Ok((ir_index, skinned))
}

// ------------------------------------------------------------------ animation

/// Where each ufbx node ended up in the IR.
struct Placed<'a> {
    ir_index: &'a [Option<i32>],
    skinned: &'a [bool],
    skels: &'a [Skel],
    node_skel: &'a HashMap<usize, usize>,
}

/// A key: time (seconds, f32 as stored) and up to four components.
type Key = (f32, [f64; 4]);

fn keys_v3(k: &[ufbx::BakedVec3]) -> Vec<Key> {
    strictly_increasing(k.iter().map(|k| (k.time, [k.value.x, k.value.y, k.value.z, 0.0])))
}
fn keys_q(k: &[ufbx::BakedQuat]) -> Vec<Key> {
    strictly_increasing(k.iter().map(|k| (k.time, [k.value.x, k.value.y, k.value.z, k.value.w])))
}

/// f32 times, finite values, strictly increasing (later duplicates dropped).
fn strictly_increasing(it: impl Iterator<Item = (f64, [f64; 4])>) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::new();
    for (t, v) in it {
        let t = t as f32;
        if t.is_finite() && v.iter().all(|x| x.is_finite()) && out.last().is_none_or(|l| t > l.0) {
            out.push((t, v));
        }
    }
    out
}

/// Linear (or spherical) sample, clamped to the key range.
fn sample_keys(k: &[Key], t: f32, quat: bool) -> Option<[f64; 4]> {
    let (first, last) = (k.first()?, k.last()?);
    if t <= first.0 {
        return Some(first.1);
    }
    if t >= last.0 {
        return Some(last.1);
    }
    let i = k.partition_point(|x| x.0 <= t) - 1;
    let (a, b) = (&k[i], &k[i + 1]);
    let u = f64::from(t - a.0) / f64::from(b.0 - a.0);
    if quat {
        let mut bq = b.1;
        if a.1.iter().zip(&bq).map(|(x, y)| x * y).sum::<f64>() < 0.0 {
            bq = bq.map(|x| -x);
        }
        Some(bw_math::quat_slerp(a.1, bq, u))
    } else {
        Some([0, 1, 2, 3].map(|c| a.1[c] + (b.1[c] - a.1[c]) * u))
    }
}

fn union_times(lists: &[&[Key]]) -> Vec<f32> {
    let mut t: Vec<f32> = lists.iter().flat_map(|l| l.iter().map(|k| k.0)).collect();
    t.sort_by(f32::total_cmp);
    t.dedup();
    t
}

/// Unit quaternion, keeping the hemisphere of `prev` (no flips between keys).
fn continuous(q: [f64; 4], prev: Option<[f64; 4]>) -> [f64; 4] {
    let q = bw_math::quat_normalize(q).unwrap_or(bw_math::QUAT_IDENTITY);
    match prev {
        Some(p) if p.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>() < 0.0 => q.map(|x| -x),
        _ => q,
    }
}

struct Chan {
    kind: u32,
    target: i32,
    bone: i32,
}

/// A channel waiting for the deterministic emission order.
struct Pending {
    kind: u32,
    target: i32,
    bone: i32,
    path: u32,
    times: Vec<f32>,
    values: Vec<f32>,
}

/// Stack property naming the targets in the order the exporter received them.
pub(crate) const CHANNEL_ORDER_PROP: &str = "bonewrite_channel_order";

/// Target token used in `CHANNEL_ORDER_PROP` (`b<skeleton>.<bone>`, `n<node>`, `m<mesh>`).
pub(crate) fn target_token(kind: u32, target: i32, bone: i32) -> String {
    match kind {
        RIG_ANIM_TARGET_BONE => format!("b{target}.{bone}"),
        RIG_ANIM_TARGET_NODE => format!("n{target}"),
        _ => format!("m{target}"),
    }
}

impl Pending {
    fn token(&self) -> String {
        target_token(self.kind, self.target, self.bone)
    }
    fn new(c: &Chan, path: u32, times: &[f32], values: &[f32]) -> Self {
        Self { kind: c.kind, target: c.target, bone: c.bone, path, times: times.to_vec(), values: values.to_vec() }
    }
}

fn add_channel(im: &mut Imp<'_>, clip: i32, c: &Chan, path: u32, times: &[f32], values: &[f32]) -> R<bool> {
    if times.is_empty() {
        return Ok(false);
    }
    let info = ChannelInfo { target_kind: c.kind, target: c.target, bone: c.bone, path, interpolation: RIG_INTERP_LINEAR, times, values };
    match im.w.add_anim_channel(clip, &info) {
        Ok(_) => Ok(true),
        Err(RIG_ERR_INVALID) => {
            im.tally("FBX_ANIMATION_CHANNEL_REJECTED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "an animation channel was rejected by the host as inconsistent and is dropped");
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// True when every baked key of the node holds one value per path.
fn baked_node_is_constant(b: &ufbx::BakedNode) -> bool {
    let same = |v: &[[f64; 4]]| v.windows(2).all(|w| w[0].iter().zip(&w[1]).all(|(a, b)| (a - b).abs() <= 1e-9));
    let t: Vec<[f64; 4]> = b.translation_keys.iter().map(|k| [k.value.x, k.value.y, k.value.z, 0.0]).collect();
    let r: Vec<[f64; 4]> = b.rotation_keys.iter().map(|k| [k.value.x, k.value.y, k.value.z, k.value.w]).collect();
    let s: Vec<[f64; 4]> = b.scale_keys.iter().map(|k| [k.value.x, k.value.y, k.value.z, 0.0]).collect();
    same(&t) && same(&r) && same(&s)
}

/// World matrices of every node with the stack's curves evaluated at time 0
/// (for nodes whose curves hold one value, the value the curves hold).
fn held_worlds(sc: &ufbx::Scene, anim: &ufbx::Anim, g: &Graph<'_>) -> Vec<Mat4> {
    match ufbx::evaluate_scene(sc, anim, 0.0, Default::default()) {
        Ok(ev) => {
            let mut w = g.world.clone();
            for n in ev.nodes.iter() {
                if let Some(&i) = g.index.get(&n.element.element_id) {
                    w[i] = mat(&n.node_to_world);
                }
            }
            w
        }
        Err(_) => g.world.clone(),
    }
}

fn animations(im: &mut Imp<'_>, sc: &ufbx::Scene, g: &Graph<'_>, p: &Placed<'_>) -> R<()> {
    let mut resampled = false;
    for (si, stack) in sc.anim_stacks.iter().enumerate() {
        if stack.layers.is_empty() {
            continue;
        }
        im.w.host().checkpoint(0.95, "baking animation")?;
        let baked = match ufbx::bake_anim(sc, &stack.anim, ufbx::BakeOpts::default()) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("animation stack '{}' could not be baked: {}", &*stack.element.name, error_text(&e));
                im.w.report(RIG_CAT_DROPPED, RIG_SEV_HIGH, "FBX_ANIMATION_BAKE_FAILED", &msg);
                continue;
            }
        };
        let name = if stack.element.name.is_empty() { format!("animation_{si}") } else { stack.element.name.to_string() };
        let clip = im.w.add_animation(&name)?;
        let animated: std::collections::HashSet<usize> = baked.nodes.iter().filter_map(|b| g.index.get(&b.element_id).copied()).collect();
        let constant: std::collections::HashSet<usize> = baked.nodes.iter().filter(|b| baked_node_is_constant(b)).filter_map(|b| g.index.get(&b.element_id).copied()).collect();
        let mut worlds0: Option<Vec<Mat4>> = None;
        let mut emitted = 0usize;
        let mut pending: Vec<Pending> = Vec::new();

        for bn in baked.nodes.iter() {
            let Some(&i) = g.index.get(&bn.element_id) else { continue };
            if g.nodes[i].is_root {
                continue;
            }
            // Target and the IR parent's ufbx node.
            let (chan, stop, irp_world): (Chan, Option<usize>, Mat4) = if g.is_bone[i] {
                let Some(&s) = p.node_skel.get(&i) else {
                    im.tally("FBX_ANIMATION_TARGET_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation of a node that was not imported is dropped");
                    continue;
                };
                let parent = g.bone_parent[i];
                let Some(&b) = p.skels[s].by_element.get(&g.nodes[i].element.element_id) else { continue };
                (Chan { kind: RIG_ANIM_TARGET_BONE, target: p.skels[s].handle, bone: b as i32 }, parent, parent.map_or(IDENTITY, |q| g.world[q]))
            } else if let Some(idx) = p.ir_index[i].filter(|_| !p.skinned[i]) {
                let parent = g.parent[i].filter(|&q| !g.nodes[q].is_root);
                let attached = parent.filter(|&q| p.ir_index[q].is_some() && !p.skinned[q] && mat4_inverse(&g.world[q]).is_some());
                (Chan { kind: RIG_ANIM_TARGET_NODE, target: idx, bone: -1 }, attached, attached.map_or(IDENTITY, |q| g.world[q]))
            } else {
                im.tally("FBX_ANIMATION_TARGET_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation of skinned-mesh nodes and nodes without an IR counterpart is dropped (the IR skins in scene space)");
                continue;
            };

            // Animated nodes between the IR parent and this node are lost,
            // unless their curves hold one value (Blender writes the armature
            // object with two equal keys): those are static, at the value the
            // curves hold rather than the node's default pose.
            let mut irp_world = irp_world;
            let mut fbx_parent_world = g.parent[i].map_or(IDENTITY, |q| g.world[q]);
            let mut q = g.parent[i];
            let mut indirect = false;
            let mut held = false;
            while let Some(x) = q {
                if Some(x) == stop {
                    break;
                }
                if animated.contains(&x) {
                    if constant.contains(&x) {
                        held = true;
                    } else {
                        indirect = true;
                    }
                }
                q = g.parent[x];
            }
            if held && !indirect {
                let ev = match &mut worlds0 {
                    Some(w) => w,
                    None => worlds0.insert(held_worlds(sc, &stack.anim, g)),
                };
                irp_world = stop.map_or(IDENTITY, |s| ev[s]);
                fbx_parent_world = g.parent[i].map_or(IDENTITY, |p| ev[p]);
            }
            if indirect {
                im.tally("FBX_ANIMATION_INDIRECT_DROPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation of a node whose IR parent differs from its FBX parent and whose FBX ancestors are animated is dropped (the IR cannot follow animated ancestors it does not contain)");
                continue;
            }

            // Static offset between the IR parent and the FBX parent.
            let offset = if stop.is_some() && stop == g.parent[i] {
                None
            } else {
                mat4_inverse(&irp_world).map(|inv| mat4_mul(&inv, &fbx_parent_world)).filter(|k| max_diff(k, &IDENTITY) > 1e-9)
            };

            let local = &g.nodes[i].local_transform;
            let (t_keys, r_keys, s_keys) = (keys_v3(&bn.translation_keys), keys_q(&bn.rotation_keys), keys_v3(&bn.scale_keys));
            let rest_t = [local.translation.x, local.translation.y, local.translation.z, 0.0];
            let rest_r = [local.rotation.x, local.rotation.y, local.rotation.z, local.rotation.w];
            let rest_s = [local.scale.x, local.scale.y, local.scale.z, 0.0];
            let dropped_keys = bn.translation_keys.len() + bn.rotation_keys.len() + bn.scale_keys.len() - (t_keys.len() + r_keys.len() + s_keys.len());
            im.tally_n("FBX_ANIMATION_KEYS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "baked keys with non-finite values or non-increasing f32 times dropped", dropped_keys);

            match offset {
                None => {
                    if !t_keys.is_empty() {
                        let v: Vec<f32> = t_keys.iter().flat_map(|k| [k.1[0] as f32, k.1[1] as f32, k.1[2] as f32]).collect();
                        let t: Vec<f32> = t_keys.iter().map(|k| k.0).collect();
                        pending.push(Pending::new(&chan, RIG_ANIM_PATH_TRANSLATION, &t, &v));
                    }
                    if !r_keys.is_empty() {
                        let mut prev = None;
                        let mut v: Vec<f32> = Vec::with_capacity(r_keys.len() * 4);
                        for k in &r_keys {
                            let q = continuous(k.1, prev);
                            prev = Some(q);
                            v.extend(q.map(|x| x as f32));
                        }
                        let t: Vec<f32> = r_keys.iter().map(|k| k.0).collect();
                        pending.push(Pending::new(&chan, RIG_ANIM_PATH_ROTATION, &t, &v));
                    }
                    if !s_keys.is_empty() {
                        let v: Vec<f32> = s_keys.iter().flat_map(|k| [k.1[0] as f32, k.1[1] as f32, k.1[2] as f32]).collect();
                        let t: Vec<f32> = s_keys.iter().map(|k| k.0).collect();
                        pending.push(Pending::new(&chan, RIG_ANIM_PATH_SCALE, &t, &v));
                    }
                }
                Some(k) => {
                    im.tally("FBX_ANIMATION_REPARENTED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "animation keys of re-parented nodes were composed with the static offset to their IR parent");
                    let times = union_times(&[&t_keys, &r_keys, &s_keys]);
                    let mut tv: Vec<f32> = Vec::new();
                    let mut rv: Vec<f32> = Vec::new();
                    let mut sv: Vec<f32> = Vec::new();
                    let mut prev = None;
                    let mut sheared = false;
                    for &t in &times {
                        let tt = sample_keys(&t_keys, t, false).unwrap_or(rest_t);
                        let rr = bw_math::quat_normalize(sample_keys(&r_keys, t, true).unwrap_or(rest_r)).unwrap_or(bw_math::QUAT_IDENTITY);
                        let ss = sample_keys(&s_keys, t, false).unwrap_or(rest_s);
                        let l = Trs { t: [tt[0], tt[1], tt[2]], r: rr, s: [ss[0], ss[1], ss[2]] }.to_mat4();
                        let (trs, sh) = decompose(&mat4_mul(&k, &l));
                        sheared |= sh;
                        let q = continuous(trs.r, prev);
                        prev = Some(q);
                        tv.extend(trs.t.map(|x| x as f32));
                        rv.extend(q.map(|x| x as f32));
                        sv.extend(trs.s.map(|x| x as f32));
                    }
                    if sheared {
                        im.tally("FBX_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared animated transform decomposed to TRS");
                    }
                    // Composition mixes the paths, so all three are written.
                    for (path, v) in [(RIG_ANIM_PATH_TRANSLATION, &tv), (RIG_ANIM_PATH_ROTATION, &rv), (RIG_ANIM_PATH_SCALE, &sv)] {
                        emitted += usize::from(add_channel(im, clip, &chan, path, &times, v)?);
                    }
                }
            }
        }

        // Blend-shape weights, one channel per mesh over all its morphs.
        let mut per_mesh: BTreeMap<i32, Vec<(usize, Vec<Key>)>> = BTreeMap::new();
        let mut other_props = 0usize;
        for be in baked.elements.iter() {
            let morph = p_morph(im, be.element_id);
            for prop in be.props.iter() {
                match (morph, &*prop.name) {
                    (Some((mesh, mi)), "DeformPercent") => {
                        let keys = strictly_increasing(prop.keys.iter().map(|k| (k.time, [k.value.x * 0.01, 0.0, 0.0, 0.0])));
                        per_mesh.entry(mesh).or_default().push((mi, keys));
                    }
                    _ => other_props += 1,
                }
            }
        }
        im.tally_n("FBX_ANIMATION_PROPS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "animated properties of non-node elements (materials, cameras, lights, custom properties) are not imported", other_props);
        for (mesh, chans) in per_mesh {
            let Some(defaults) = im.morph_defaults.get(&mesh).cloned() else { continue };
            let lists: Vec<&[Key]> = chans.iter().map(|c| c.1.as_slice()).collect();
            let times = union_times(&lists);
            let mut values: Vec<f32> = Vec::with_capacity(times.len() * defaults.len());
            for &t in &times {
                let mut row = defaults.clone();
                for (mi, keys) in &chans {
                    if let (Some(slot), Some(v)) = (row.get_mut(*mi), sample_keys(keys, t, false)) {
                        *slot = v[0] as f32;
                    }
                }
                values.extend(row);
            }
            let chan = Chan { kind: RIG_ANIM_TARGET_MORPH, target: mesh, bone: -1 };
            pending.push(Pending::new(&chan, RIG_ANIM_PATH_WEIGHTS, &times, &values));
        }
        // Emission order: the exporter's own channel order when the file
        // records it (`bonewrite_channel_order`), then, for everything else,
        // bones by skeleton and bone index, nodes by IR index, morphs by mesh,
        // each translation, rotation, scale. Never the file's object order.
        let hint: HashMap<&str, usize> = prop(&stack.element, CHANNEL_ORDER_PROP).map(|p| p.value_str.split(',').enumerate().map(|(i, s)| (s, i)).collect()).unwrap_or_default();
        pending.sort_by_cached_key(|c| (hint.get(c.token().as_str()).copied().unwrap_or(usize::MAX), c.kind != RIG_ANIM_TARGET_BONE, c.kind, c.target, c.bone, c.path));
        for c in &pending {
            let chan = Chan { kind: c.kind, target: c.target, bone: c.bone };
            emitted += usize::from(add_channel(im, clip, &chan, c.path, &c.times, &c.values)?);
        }
        resampled |= emitted > 0;
    }
    if resampled {
        im.tally("FBX_ANIMATION_RESAMPLED", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "animation baked to linear TRS / weight keys (resampled at 30 Hz or more; FBX curves, rotation orders, pivots and interpolation are not kept)");
    }
    Ok(())
}

fn p_morph(im: &Imp<'_>, element_id: u32) -> Option<(i32, usize)> {
    im.morph_chan.get(&element_id).copied()
}
