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
const MATERIAL_MAPPED: [&str; 6] = ["DiffuseColor", "DiffuseFactor", "Opacity", "TransparencyFactor", "bonewrite_metallic", "bonewrite_roughness"];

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

fn load_opts<'a>() -> ufbx::LoadOpts<'a> {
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
    let mut im = Imp { w: SceneWriter::new(host, scene), notes: BTreeMap::new() };
    let bytes = host.read_file(path)?;
    host.checkpoint(0.1, "parsing FBX")?;
    let root = match ufbx::load_memory(&bytes, load_opts()) {
        Ok(r) => r,
        Err(e) => return Err(im.fail("FBX_PARSE", format!("cannot parse FBX: {}", error_text(&e)))),
    };
    let sc: &ufbx::Scene = &root;
    host.checkpoint(0.3, "building scene")?;
    let r = build(&mut im, sc);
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

fn build(im: &mut Imp<'_>, sc: &ufbx::Scene) -> R<()> {
    let g = Graph::new(sc);
    metadata(im, sc)?;
    dropped(im, sc);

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

    nodes(im, &g, &mesh_handle, &skels)?;
    Ok(())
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

/// Content the IR (ABI v1) cannot carry, reported per kind.
fn dropped(im: &mut Imp<'_>, sc: &ufbx::Scene) {
    let anim = sc.anim_stacks.iter().filter(|s| !s.layers.is_empty()).count();
    let kinds: [(&'static str, u32, &'static str, usize); 9] = [
        ("FBX_ANIMATION_DROPPED", RIG_SEV_MEDIUM, "animation stacks are not imported (ABI v1 has no animation)", anim),
        ("FBX_CAMERAS_DROPPED", RIG_SEV_LOW, "cameras are not imported", sc.cameras.len()),
        ("FBX_LIGHTS_DROPPED", RIG_SEV_LOW, "lights are not imported", sc.lights.len()),
        ("FBX_TEXTURES_DROPPED", RIG_SEV_MEDIUM, "textures are not imported (ABI v1 materials have no texture slots)", sc.textures.len()),
        ("FBX_CONSTRAINTS_DROPPED", RIG_SEV_MEDIUM, "constraints are not imported", sc.constraints.len()),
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
    // Every other channel (emissive, specular, ambient, user properties…) is kept.
    let (kept, skipped) = kept_props(e, |p| !MATERIAL_MAPPED.contains(&&*p.name));
    keep_props(im, props_key("material", h), kept, skipped)?;
    Ok(h)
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

    let mut out = Vec::with_capacity(groups.len());
    for (k, members) in groups.into_values().enumerate() {
        let order = g.parents_first(members, |i| g.bone_parent[i]);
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
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ nodes

fn nodes(im: &mut Imp<'_>, g: &Graph<'_>, mesh_handle: &HashMap<u32, (i32, Option<usize>)>, skels: &[Skel]) -> R<()> {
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
    Ok(())
}
