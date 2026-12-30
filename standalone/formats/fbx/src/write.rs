//! IR → FBX 7.4 binary with the in-house writer (ADR-0016). The same `build`
//! runs for `validate` (issues only) and `write`, so what the user is warned
//! about is exactly what gets written. Output is deterministic: object ids are
//! a counter, FileId/CreationTime are fixed, and every list is index-ordered.

use crate::binary::{self, Node, Prop};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use crate::read::{CHANNEL_ORDER_PROP, PRIVATE_MR_TEXTURE, target_token, PRIVATE_OCC_TEXTURE, safe_relative};
use std::collections::BTreeMap;

pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

pub const CREATOR_PREFIX: &str = "Bonewrite FBX exporter";
const CREATOR: &str = concat!("Bonewrite FBX exporter ", env!("CARGO_PKG_VERSION"));
const SHEAR_TOL: f64 = 1e-5;
/// IBMs within this of the bind pose need no explicit cluster.
const IBM_TOL: f64 = 1e-6;
const FIRST_ID: i64 = 1_000_000;

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r).1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building FBX");
    let (out, issues) = build(&r);
    let Some(bytes) = out else {
        for i in issues.iter().filter(|i| i.category == RIG_CAT_ERROR) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
        return Err(RIG_ERR_FORMAT);
    };
    host.checkpoint(0.8, "writing")?;
    host.write_file(path, &bytes)?;
    host.progress(1.0, "FBX written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn trs(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

/// FBX object name: `name\0\x01Class`. Embedded separators are removed.
pub(crate) fn obj_name(name: &str, class: &str) -> Prop {
    let mut b: Vec<u8> = name.bytes().filter(|&c| c != 0 && c != 1).collect();
    b.extend_from_slice(b"\x00\x01");
    b.extend_from_slice(class.as_bytes());
    Prop::Str(b)
}

pub(crate) fn p(name: &str, ty: &str, label: &str, flags: &str) -> Node {
    Node::new("P").p(name).p(ty).p(label).p(flags)
}
pub(crate) fn p_vec(name: &str, ty: &str, label: &str, flags: &str, v: [f64; 3]) -> Node {
    p(name, ty, label, flags).p(v[0]).p(v[1]).p(v[2])
}
fn p_int(name: &str, v: i32) -> Node {
    p(name, "int", "Integer", "").p(v)
}
pub(crate) fn p_enum(name: &str, v: i32) -> Node {
    p(name, "enum", "", "").p(v)
}
fn p_double(name: &str, v: f64) -> Node {
    p(name, "double", "Number", "").p(v)
}
fn p_user_number(name: &str, v: f64) -> Node {
    p(name, "double", "Number", "U").p(v)
}
pub(crate) fn p_user_string(name: &str, v: &str) -> Node {
    p(name, "KString", "", "U").p(v)
}

pub(crate) fn props70(children: Vec<Node>) -> Node {
    Node { name: "Properties70".into(), props: vec![], children }
}

/// One property kept by the importer (`{type, value, user}`, see
/// `read::kept_props`) back as a `P` node; None when the JSON is not one.
fn kept_prop(name: &str, v: &serde_json::Value) -> Option<Node> {
    let flags = if v.get("user").and_then(serde_json::Value::as_bool).unwrap_or(false) { "U" } else { "" };
    let value = v.get("value")?;
    let nums = |n: usize| -> Option<Vec<f64>> {
        let a = value.as_array()?;
        let out: Vec<f64> = a.iter().filter_map(serde_json::Value::as_f64).filter(|x| x.is_finite()).collect();
        (a.len() == n && out.len() == n).then_some(out)
    };
    Some(match v.get("type")?.as_str()? {
        "bool" => p(name, "bool", "", flags).p(i32::from(value.as_bool()?)),
        "int" => {
            let i = value.as_i64()?;
            let n = p(name, "int", "Integer", flags);
            match i32::try_from(i) {
                Ok(small) => n.p(small),
                Err(_) => n.p(i),
            }
        }
        "number" => p(name, "double", "Number", flags).p(value.as_f64().filter(|x| x.is_finite())?),
        "vector" => p_vec(name, "Vector3D", "Vector", flags, nums(3)?.try_into().ok()?),
        "color" => p_vec(name, "ColorRGB", "Color", flags, nums(3)?.try_into().ok()?),
        "color_alpha" => {
            let c = nums(4)?;
            p(name, "ColorAndAlpha", "", flags).p(c[0]).p(c[1]).p(c[2]).p(c[3])
        }
        "string" => p(name, "KString", "", flags).p(value.as_str()?),
        _ => return None,
    })
}

/// `fbx:*:props` bag entries, consumed as the elements they belong to are
/// written; whatever is left at the end is reported as dropped.
struct KeptProps {
    entries: BTreeMap<String, serde_json::Value>,
    invalid: usize,
}

impl KeptProps {
    /// Appends the entry's properties to `props`, skipping names already there.
    fn put(&mut self, key: &str, props: &mut Vec<Node>) {
        let m = match self.entries.remove(key) {
            None => return,
            Some(serde_json::Value::Object(m)) => m,
            Some(_) => {
                self.invalid += 1;
                return;
            }
        };
        for (name, v) in &m {
            if props.iter().any(|n| n.props.first().and_then(Prop::as_str) == Some(name.as_str())) {
                continue;
            }
            match kept_prop(name, v) {
                Some(n) => props.push(n),
                None => self.invalid += 1,
            }
        }
    }
}

fn mat_prop(m: &Mat4) -> Prop {
    Prop::F64s(m.to_vec())
}

fn max_diff(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}

/// XYZ Euler degrees (FBX eEulerXYZ: R = Rz · Ry · Rx) of a unit quaternion.
pub(crate) fn euler_xyz_deg(q: [f64; 4]) -> [f64; 3] {
    bw_math::quat_to_euler_xyz(q).map(f64::to_degrees)
}

fn lcl(t: &Trs) -> Vec<Node> {
    vec![
        p_vec("Lcl Translation", "Lcl Translation", "", "A", t.t),
        p_vec("Lcl Rotation", "Lcl Rotation", "", "A", euler_xyz_deg(t.r)),
        p_vec("Lcl Scaling", "Lcl Scaling", "", "A", t.s),
        p_enum("RotationOrder", 0),
        p_enum("InheritType", 1),
    ]
}

fn decompose(m: &Mat4) -> (Trs, bool) {
    let (t, err) = Trs::from_mat4(m);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| m[i].abs()).fold(1.0, f64::max);
    (t, err > SHEAR_TOL * mag)
}

struct Ids(i64);
impl Ids {
    fn next(&mut self) -> i64 {
        self.0 += 1;
        self.0
    }
}

struct MeshData<'a> {
    name: String,
    info: MeshInfo<'a>,
    normals: Option<&'a [f32]>,
    tangents: Option<&'a [f32]>,
    uvs: Vec<&'a [f32]>,
    colors: Vec<&'a [f32]>,
    submeshes: Vec<(u32, u32, i32)>,
    morphs: Vec<MorphInfo<'a>>,
    skin: Option<SkinInfo<'a>>,
}

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    for start in 0..n {
        // Walk up to the first resolved ancestor (bounded: cycles count as roots).
        let mut chain = vec![start];
        while let Some(&i) = chain.last() {
            if world[i].is_some() {
                break;
            }
            let p = nodes[i].parent;
            if p < 0 || p as usize >= n || chain.contains(&(p as usize)) || chain.len() > n {
                break;
            }
            chain.push(p as usize);
        }
        while let Some(i) = chain.pop() {
            if world[i].is_some() {
                continue;
            }
            let local = trs(&nodes[i].local).to_mat4();
            let p = nodes[i].parent;
            let pw = (p >= 0 && (p as usize) < n).then(|| world[p as usize]).flatten();
            world[i] = Some(pw.map_or(local, |pw| mat4_mul(&pw, &local)));
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

fn chain_worlds(bones: &[BoneInfo], local: impl Fn(&BoneInfo) -> Mat4) -> Vec<Mat4> {
    let mut w: Vec<Mat4> = Vec::with_capacity(bones.len());
    for b in bones {
        let l = local(b);
        let m = match usize::try_from(b.parent_index).ok().filter(|&p| p < w.len()) {
            Some(p) => mat4_mul(&w[p], &l),
            None => l,
        };
        w.push(m);
    }
    w
}

// ------------------------------------------------------------------ build

type Built = (Option<Vec<u8>>, Vec<Issue>);

fn build(r: &SceneReader) -> Built {
    let mut issues = Vec::new();
    let mut issue = |category, severity, code, message: String| issues.push(Issue { category, severity, code, message });

    // `fbx:source` describes the file this scene came from; the output gets
    // its own header, so that entry is regenerated rather than dropped.
    // `fbx:*:props` entries go back onto their elements; the rest is reported
    // once everything is written.
    let mut bag: Vec<(String, String)> = (0..r.extension_count()).filter_map(|i| r.extension(i)).collect();
    // Re-importing an FBX always records its header as `fbx:source`, so the
    // entry is replaced (or created) either way; say so.
    let src = crate::read::SOURCE_KEY;
    let message = match bag.iter().position(|(k, _)| k == src) {
        Some(i) => {
            bag.remove(i);
            format!("'{src}' described the original file; it is replaced by this file's header (creator, version, Y-up metres)")
        }
        None => format!("this file's header (creator, version, Y-up metres) is recorded as '{src}' when it is imported"),
    };
    issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "FBX_SOURCE_REGENERATED", message);
    let mut kept = KeptProps {
        entries: bag.iter().filter(|(k, _)| k.starts_with("fbx:") && k.ends_with(":props")).filter_map(|(k, v)| Some((k.clone(), serde_json::from_str(v).ok()?))).collect(),
        invalid: 0,
    };
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let world = node_worlds(&nodes);
    let skels: Vec<(String, Vec<BoneInfo>)> =
        (0..r.skeleton_count()).filter_map(|s| r.skeleton(s).map(|(name, n)| (name, (0..n).filter_map(|b| r.bone(s, b)).collect()))).collect();
    let materials: Vec<MaterialInfo> = (0..r.material_count()).filter_map(|i| r.material(i)).collect();
    let meshes: Vec<MeshData> = (0..r.mesh_count())
        .filter_map(|i| {
            let info = r.mesh(i)?;
            Some(MeshData {
                name: r.mesh_name(i).unwrap_or_default(),
                info,
                normals: r.vertex_attr(i, RIG_ATTR_NORMAL, 0),
                tangents: r.vertex_attr(i, RIG_ATTR_TANGENT, 0),
                uvs: (0..info.uv_set_count).filter_map(|s| r.vertex_attr(i, RIG_ATTR_UV, s as u32)).collect(),
                colors: (0..info.color_set_count).filter_map(|s| r.vertex_attr(i, RIG_ATTR_COLOR, s as u32)).collect(),
                submeshes: (0..info.submesh_count).filter_map(|s| r.submesh(i, s)).collect(),
                morphs: (0..info.morph_count).filter_map(|m| r.morph(i, m)).collect(),
                skin: (info.skin_skeleton >= 0).then(|| r.skin(i)).flatten(),
            })
        })
        .collect();

    // Hard limits first.
    for m in &meshes {
        if m.info.positions.len() > i32::MAX as usize || m.info.indices.len() > i32::MAX as usize {
            issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "FBX_MESH_TOO_LARGE", format!("mesh '{}' exceeds FBX's 32-bit index range", m.name));
            return (None, issues);
        }
    }

    // Rig data (ABI v3 only): constraints and rotation limits, ADR-0056.
    let rig: Option<serde_json::Value> = r.rig_json().and_then(|s| serde_json::from_str(&s).ok());
    let mut rig_plan = crate::constraints::plan(rig.as_ref(), &skels, &nodes);
    for i in std::mem::take(&mut rig_plan.issues) {
        issue(i.category, i.severity, i.code, i.message);
    }

    let mut ids = Ids(FIRST_ID);
    let mut objects: Vec<Node> = Vec::new();
    let mut conns: Vec<(i64, i64, Option<&'static str>)> = Vec::new();

    // ---- materials
    let mut mat_ids: Vec<i64> = Vec::with_capacity(materials.len());
    let mut extras_private = false;
    let mut material_node = |id: i64, m: &MaterialInfo, ext: &RigMaterialExt, extra: &mut dyn FnMut(&mut Vec<Node>)| {
        let [r_, g, b, a] = m.base_color.map(f64::from);
        let mut pr = vec![
            p_vec("DiffuseColor", "Color", "", "A", [r_, g, b]),
            p("DiffuseFactor", "Number", "", "A").p(1.0f64),
            p_double("Opacity", a),
            p("TransparencyFactor", "Number", "", "A").p(1.0 - a),
            p_vec("EmissiveColor", "Color", "", "A", ext.emissive_factor.map(f64::from)),
            p("EmissiveFactor", "Number", "", "A").p(1.0f64),
            p_user_number("bonewrite_metallic", f64::from(m.metallic)),
            p_user_number("bonewrite_roughness", f64::from(m.roughness)),
        ];
        // FBX has no alpha mode, cutoff, sidedness, normal scale or occlusion
        // strength: Bonewrite's own properties carry them.
        let before = pr.len();
        if ext.alpha_mode != RIG_ALPHA_OPAQUE {
            pr.push(p_user_number("bonewrite_alpha_mode", f64::from(ext.alpha_mode)));
        }
        if (ext.alpha_cutoff - 0.5).abs() > 1e-6 {
            pr.push(p_user_number("bonewrite_alpha_cutoff", f64::from(ext.alpha_cutoff)));
        }
        if ext.double_sided != 0 {
            pr.push(p_user_number("bonewrite_double_sided", 1.0));
        }
        if (ext.normal_scale - 1.0).abs() > 1e-6 {
            pr.push(p_user_number("bonewrite_normal_scale", f64::from(ext.normal_scale)));
        }
        if (ext.occlusion_strength - 1.0).abs() > 1e-6 {
            pr.push(p_user_number("bonewrite_occlusion_strength", f64::from(ext.occlusion_strength)));
        }
        extras_private |= pr.len() > before;
        extra(&mut pr);
        Node::new("Material").p(id).p(obj_name(&m.name, "Material")).p("").c(Node::new("Version").p(102i32)).c(Node::new("ShadingModel").p("lambert")).c(Node::new("MultiLayer").p(0i32)).c(props70(pr))
    };
    let mat_ext: Vec<RigMaterialExt> = (0..materials.len()).map(|i| r.material_ext(i).unwrap_or_default()).collect();
    for (mi, m) in materials.iter().enumerate() {
        let id = ids.next();
        let key = crate::read::props_key("material", mi);
        objects.push(material_node(id, m, &mat_ext[mi], &mut |pr| kept.put(&key, pr)));
        mat_ids.push(id);
    }
    // Triangles outside any material-carrying submesh need a slot of their own.
    let needs_default = meshes.iter().any(|m| {
        let any = m.submeshes.iter().any(|s| s.2 >= 0 && (s.2 as usize) < materials.len());
        let covered: u64 = m.submeshes.iter().filter(|s| s.2 >= 0 && (s.2 as usize) < materials.len()).map(|s| u64::from(s.1)).sum();
        any && covered < m.info.indices.len() as u64
    });
    let default_mat = needs_default.then(|| {
        let id = ids.next();
        objects.push(material_node(id, &MaterialInfo { name: "bonewrite_default".into(), base_color: [0.8, 0.8, 0.8, 1.0], metallic: 0.0, roughness: 0.5 }, &RigMaterialExt::default(), &mut |_| {}));
        id
    });
    if needs_default {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "FBX_DEFAULT_MATERIAL", "triangles without a material were given a 'bonewrite_default' material (FBX material layers cover every polygon)".into());
    }
    if extras_private {
        issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "FBX_MATERIAL_EXTRAS_PRIVATE", "alpha mode, alpha cutoff, double-sided, normal scale and occlusion strength have no FBX field; kept as bonewrite_* user properties (other FBX tools ignore them)".into());
    }

    // ---- images and textures
    let images: Vec<Option<ImageInfo>> = (0..r.image_count()).map(|i| r.image(i)).collect();
    let mut image_video: Vec<Option<(i64, String)>> = vec![None; images.len()];
    let mut used_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let (mut filters_dropped, mut mirrored, mut private_slots, mut invalid_tex, mut uv_dropped, mut no_data) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut uv_sheared = 0usize;
    for (mi, m) in materials.iter().enumerate() {
        for slot in 0..RIG_TEX_SLOT_COUNT {
            let Some(d) = r.material_texture(mi, slot) else { continue };
            let Some(img) = usize::try_from(d.image).ok().and_then(|i| images.get(i)).and_then(Option::as_ref) else {
                invalid_tex += 1;
                continue;
            };
            let ii = d.image as usize;
            let conn_prop = match slot {
                RIG_TEX_BASE_COLOR => "DiffuseColor",
                RIG_TEX_NORMAL => "NormalMap",
                RIG_TEX_EMISSIVE => "EmissiveColor",
                RIG_TEX_METALLIC_ROUGHNESS => {
                    private_slots += 1;
                    PRIVATE_MR_TEXTURE
                }
                _ => {
                    private_slots += 1;
                    PRIVATE_OCC_TEXTURE
                }
            };
            if image_video[ii].is_none() {
                let vid = ids.next();
                let file = image_file_name(img, ii, &mut used_files);
                let mut v = Node::new("Video")
                    .p(vid)
                    .p(obj_name(&img.name, "Video"))
                    .p("Clip")
                    .c(Node::new("Type").p("Clip"))
                    .c(props70(vec![p("Path", "KString", "XRefUrl", "").p(file.as_str())]))
                    .c(Node::new("UseMipMap").p(0i32))
                    .c(Node::new("Filename").p(file.as_str()))
                    .c(Node::new("RelativeFilename").p(file.as_str()));
                if img.data.is_empty() {
                    no_data += 1;
                } else {
                    v.push(Node::new("Content").p(Prop::Raw(img.data.to_vec())));
                }
                objects.push(v);
                image_video[ii] = Some((vid, file));
            }
            let Some((vid, file)) = image_video[ii].clone() else { continue };
            let uvset = if d.uv_set == 0 { "UVMap".to_string() } else { format!("UVMap{}", d.uv_set) };
            let mut wrap = |w: u32| {
                if w == RIG_WRAP_CLAMP_TO_EDGE {
                    1
                } else {
                    if w == RIG_WRAP_MIRRORED_REPEAT {
                        mirrored += 1;
                    }
                    0
                }
            };
            let (wu, wv) = (wrap(d.wrap_u), wrap(d.wrap_v));
            if d.mag_filter != RIG_FILTER_UNSET || d.min_filter != RIG_FILTER_UNSET {
                filters_dropped += 1;
            }
            let mut pr = vec![p("UVSet", "KString", "", "").p(uvset.as_str()), p_enum("WrapModeU", wu), p_enum("WrapModeV", wv)];
            if d.has_transform != 0 {
                match uv_transform_fbx(d.offset, d.rotation, d.scale) {
                    Some((t, rot, s, shear)) => {
                        uv_sheared += usize::from(shear);
                        pr.push(p_vec("Translation", "Vector3D", "Vector", "A", t));
                        pr.push(p_vec("Rotation", "Vector3D", "Vector", "A", rot));
                        pr.push(p_vec("Scaling", "Vector3D", "Vector", "A", s));
                    }
                    None => uv_dropped += 1,
                }
            }
            let tid = ids.next();
            let tname = format!("{}_{}", m.name, conn_prop);
            objects.push(
                Node::new("Texture")
                    .p(tid)
                    .p(obj_name(&tname, "Texture"))
                    .p("")
                    .c(Node::new("Type").p("TextureVideoClip"))
                    .c(Node::new("Version").p(202i32))
                    .c(Node::new("TextureName").p(obj_name(&tname, "Texture")))
                    .c(props70(pr))
                    .c(Node::new("Media").p(obj_name(&img.name, "Video")))
                    .c(Node::new("FileName").p(file.as_str()))
                    .c(Node::new("RelativeFilename").p(file.as_str()))
                    .c(Node::new("ModelUVTranslation").p(0.0f64).p(0.0f64))
                    .c(Node::new("ModelUVScaling").p(1.0f64).p(1.0f64))
                    .c(Node::new("Texture_Alpha_Source").p("None"))
                    .c(Node::new("Cropping").p(0i32).p(0i32).p(0i32).p(0i32)),
            );
            conns.push((vid, tid, None));
            conns.push((tid, mat_ids[mi], Some(conn_prop)));
        }
    }
    let unused = image_video.iter().zip(&images).filter(|(v, i)| v.is_none() && i.is_some()).count();
    if unused > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_IMAGE_UNUSED", format!("{unused} image(s) are not used by any material texture slot; FBX only carries images through textures, so they were not written"));
    }
    if invalid_tex > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_TEXTURE_INVALID", format!("{invalid_tex} texture slot(s) reference a missing image and were not written"));
    }
    if no_data > 0 {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "FBX_IMAGE_REFERENCE_ONLY", format!("{no_data} image(s) have no pixel data; written as file references only"));
    }
    if private_slots > 0 {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "FBX_TEXTURE_PRIVATE_SLOT",
            format!("{private_slots} metallic-roughness / occlusion texture(s) have no FBX slot; connected under the private names {PRIVATE_MR_TEXTURE} / {PRIVATE_OCC_TEXTURE} (only Bonewrite reads them back)"),
        );
    }
    if mirrored > 0 {
        issue(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "FBX_WRAP_MIRRORED", format!("{mirrored} mirrored-repeat wrap mode(s) written as repeat (FBX has repeat and clamp only)"));
    }
    if filters_dropped > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "FBX_SAMPLER_FILTER_DROPPED", format!("{filters_dropped} texture(s) carry magnification/minification filters; FBX textures have none"));
    }
    if uv_sheared > 0 {
        issue(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "FBX_UV_TRANSFORM_SHEAR", format!("{uv_sheared} texture UV transform(s) combine rotation with non-uniform scale; FBX texture placement cannot hold that exactly, so a nearby translate/rotate/scale was written"));
    }
    if uv_dropped > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "FBX_UV_TRANSFORM_DROPPED", format!("{uv_dropped} degenerate texture UV transform(s) were not written"));
    }

    // ---- skeleton placement: the world of the first node that references it.
    let mut skel_world: Vec<Mat4> = vec![IDENTITY; skels.len()];
    for (s, w) in skel_world.iter_mut().enumerate() {
        let users: Vec<usize> = (0..nodes.len())
            .filter(|&i| {
                let n = &nodes[i];
                n.skeleton == s as i32 || (n.mesh >= 0 && meshes.get(n.mesh as usize).is_some_and(|m| m.skin.is_some() && m.info.skin_skeleton == s as i32))
            })
            .collect();
        if let Some(&first) = users.first() {
            *w = world[first];
            if users.iter().any(|&u| max_diff(&world[u], &world[first]) > 1e-9) {
                issue(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "FBX_SKELETON_INSTANCED", format!("skeleton {s} '{}' is used under several different transforms; FBX bones exist once, placed under the first", skels[s].0));
            }
        }
    }

    // ---- bones
    let mut bone_ids: Vec<Vec<i64>> = Vec::with_capacity(skels.len());
    let mut bind_worlds: Vec<Vec<Mat4>> = Vec::with_capacity(skels.len());
    let mut sheared = 0usize;
    for (s, (sname, bones)) in skels.iter().enumerate() {
        let bw = chain_worlds(bones, |b| trs(&b.bind_local).to_mat4());
        bind_worlds.push(bw.iter().map(|m| mat4_mul(&skel_world[s], m)).collect());
        let mut ids_s = Vec::with_capacity(bones.len());
        for (bi, b) in bones.iter().enumerate() {
            let id = ids.next();
            let attr = ids.next();
            let parent = usize::try_from(b.parent_index).ok().filter(|&p| p < ids_s.len());
            let local = match parent {
                Some(_) => trs(&b.rest_local),
                None => {
                    let m = mat4_mul(&skel_world[s], &trs(&b.rest_local).to_mat4());
                    let (t, sh) = decompose(&m);
                    sheared += usize::from(sh);
                    t
                }
            };
            let mut pr = lcl(&local);
            pr.push(p_user_number("bonewrite_id", f64::from(b.id)));
            pr.push(p_user_number("bonewrite_length", b.length));
            pr.push(p_user_number("bonewrite_roll", b.roll));
            pr.push(p_user_number("bonewrite_role", f64::from(b.role)));
            pr.push(p_user_number("bonewrite_deform", if b.deform { 1.0 } else { 0.0 }));
            if parent.is_none() {
                pr.push(p_user_string("bonewrite_skeleton", sname));
                // Several roots of one skeleton (unweighted IK/control bones get no
                // cluster) are tied back together by this index on import.
                pr.push(p_user_number(crate::read::SKELETON_INDEX_PROP, s as f64));
            }
            pr.extend(rig_plan.limit_props(s, bi, euler_xyz_deg(local.r)));
            kept.put(&crate::read::props_key("bone", format!("{s}:{}", b.id)), &mut pr);
            objects.push(
                Node::new("NodeAttribute").p(attr).p(obj_name(&b.name, "NodeAttribute")).p("LimbNode").c(props70(vec![p_double("Size", b.length.max(1e-4))])).c(Node::new("TypeFlags").p("Skeleton")),
            );
            objects.push(model(id, &b.name, "LimbNode", pr));
            conns.push((attr, id, None));
            conns.push((id, parent.map_or(0, |p| ids_s[p]), None));
            ids_s.push(id);
        }
        bone_ids.push(ids_s);
    }
    if sheared > 0 {
        issue(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "FBX_SHEAR", format!("{sheared} root bone placement(s) have shear; decomposed to TRS"));
    }

    // ---- nodes
    let mut node_ids: Vec<i64> = Vec::with_capacity(nodes.len());
    for (ni, n) in nodes.iter().enumerate() {
        let id = ids.next();
        node_ids.push(id);
        let class = if n.mesh >= 0 && (n.mesh as usize) < meshes.len() { "Mesh" } else { "Null" };
        let mut pr = lcl(&trs(&n.local));
        kept.put(&crate::read::props_key("node", ni), &mut pr);
        objects.push(model(id, &n.name, class, pr));
    }
    for (i, n) in nodes.iter().enumerate() {
        let parent = usize::try_from(n.parent).ok().filter(|&p| p < nodes.len() && p != i);
        conns.push((node_ids[i], parent.map_or(0, |p| node_ids[p]), None));
    }
    rig_plan.emit(&mut || ids.next(), &mut objects, &mut conns, &bone_ids, &node_ids);

    // ---- meshes
    let mut tangents_dropped = 0usize;
    let mut poses: Vec<(i64, Mat4)> = Vec::new();
    // Blend-channel object ids per mesh, in morph order (animation targets).
    let mut morph_ids: Vec<Vec<i64>> = vec![Vec::new(); meshes.len()];
    for (mi, m) in meshes.iter().enumerate() {
        let mut users: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].mesh == mi as i32).collect();
        if users.is_empty() {
            // Unplaced meshes still get a Model so the geometry is not lost.
            let id = ids.next();
            objects.push(model(id, &m.name, "Mesh", lcl(&Trs::IDENTITY)));
            conns.push((id, 0, None));
            node_ids.push(id);
            users.push(usize::MAX);
            issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "FBX_UNPLACED_MESH", format!("mesh '{}' is not referenced by a node; written under a new root Model", m.name));
        }
        let model_of = |u: usize| if u == usize::MAX { *node_ids.last().unwrap_or(&0) } else { node_ids[u] };
        let mesh_world = users.first().map_or(IDENTITY, |&u| if u == usize::MAX { IDENTITY } else { world[u] });

        // Material slots, in order of first use.
        let valid = |s: &(u32, u32, i32)| s.2 >= 0 && (s.2 as usize) < materials.len();
        let mut slots: Vec<i64> = Vec::new();
        let mut tri_slot: Vec<i32> = Vec::new();
        if m.submeshes.iter().any(valid) {
            let ntri = m.info.indices.len() / 3;
            tri_slot = vec![-1; ntri];
            for s in m.submeshes.iter().filter(|s| valid(s)) {
                let id = mat_ids[s.2 as usize];
                let slot = slots.iter().position(|&x| x == id).unwrap_or_else(|| {
                    slots.push(id);
                    slots.len() - 1
                });
                let (a, b) = ((s.0 / 3) as usize, ((s.0 + s.1) / 3) as usize);
                for t in tri_slot.iter_mut().take(b.min(ntri)).skip(a) {
                    *t = slot as i32;
                }
            }
            if tri_slot.contains(&-1)
                && let Some(d) = default_mat
            {
                slots.push(d);
                let ds = (slots.len() - 1) as i32;
                tri_slot.iter_mut().filter(|t| **t < 0).for_each(|t| *t = ds);
            }
        }

        if tri_slot.is_empty() && (m.submeshes.len() > 1 || m.submeshes.first().is_some_and(|s| s.0 != 0 || s.1 as usize != m.info.indices.len())) {
            issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "FBX_SUBMESHES_MERGED", format!("mesh '{}': {} submesh(es) without materials have no FBX representation; written as one polygon list", m.name, m.submeshes.len()));
        }
        let gid = ids.next();
        let (geom, dropped_t) = geometry(gid, m, &tri_slot);
        tangents_dropped += usize::from(dropped_t);
        objects.push(geom);
        for &u in &users {
            let mid = model_of(u);
            conns.push((gid, mid, None));
            for &s in &slots {
                conns.push((s, mid, None));
            }
        }

        // Skin.
        if let Some(skin) = &m.skin {
            let s = m.info.skin_skeleton as usize;
            if let Some((_, bones)) = skels.get(s) {
                let skin_id = ids.next();
                objects.push(Node::new("Deformer").p(skin_id).p(obj_name(&m.name, "Deformer")).p("Skin").c(Node::new("Version").p(101i32)).c(Node::new("Link_DeformAcuracy").p(50.0f64)));
                conns.push((skin_id, gid, None));
                let ws = skel_world[s];
                let skel_bind = chain_worlds(bones, |b| trs(&b.bind_local).to_mat4());
                let mut per_bone: Vec<(Vec<i32>, Vec<f64>)> = vec![(Vec::new(), Vec::new()); bones.len()];
                let mut at = 0usize;
                for (v, &c) in skin.counts.iter().enumerate() {
                    for k in at..at + c as usize {
                        if let (Some(&b), Some(&w)) = (skin.bones.get(k), skin.weights.get(k))
                            && let Some(pb) = per_bone.get_mut(b as usize)
                            && w > 0.0
                        {
                            pb.0.push(v as i32);
                            pb.1.push(f64::from(w));
                        }
                    }
                    at += c as usize;
                }
                for (b, (idx, wts)) in per_bone.into_iter().enumerate() {
                    // IR invariant: mesh IBMs are absolute — the inverse of each
                    // bone's bind chain world (ibm = inv(bind_world), so the
                    // rest palette bind_world · ibm is the identity). The
                    // skeleton's default in that form is inv(skel_bind[b]).
                    let skel_ibm = mat4_inverse(&skel_bind[b]).unwrap_or(IDENTITY);
                    let default_ibm = skel_ibm;
                    let ibm = skin.inverse_bind_matrices.get(b).copied().unwrap_or(default_ibm);
                    if idx.is_empty() && max_diff(&ibm, &default_ibm) <= IBM_TOL {
                        continue;
                    }
                    // TransformLink is what the FBX reader takes as the bone's
                    // bind world: inv(ibm) is the bind chain world (skeleton
                    // space), so the re-imported bind_local and the absolute
                    // IBMs reproduce the source. Transform maps mesh space into
                    // bone bind space: inv(link) · mesh_world.
                    let link = match mat4_inverse(&ibm) {
                        Some(inv) => inv,
                        None => mat4_mul(&ws, &skel_bind[b]),
                    };
                    let transform = mat4_mul(&mat4_inverse(&link).unwrap_or(IDENTITY), &mesh_world);
                    let cid = ids.next();
                    objects.push(
                        Node::new("Deformer")
                            .p(cid)
                            .p(obj_name(&bones[b].name, "SubDeformer"))
                            .p("Cluster")
                            .c(Node::new("Version").p(100i32))
                            .c(Node::new("UserData").p("").p(""))
                            .c(Node::new("Indexes").p(idx))
                            .c(Node::new("Weights").p(wts))
                            .c(Node::new("Transform").p(mat_prop(&transform)))
                            .c(Node::new("TransformLink").p(mat_prop(&link))),
                    );
                    conns.push((cid, skin_id, None));
                    conns.push((bone_ids[s][b], cid, None));
                }
                // Bind pose: the mesh and every bone of its skeleton.
                poses.push((model_of(users[0]), mesh_world));
                for (b, &bid) in bone_ids[s].iter().enumerate() {
                    poses.push((bid, bind_worlds[s][b]));
                }
            }
        }

        // Morphs.
        if !m.morphs.is_empty() {
            let bs = ids.next();
            objects.push(Node::new("Deformer").p(bs).p(obj_name(&m.name, "Deformer")).p("BlendShape").c(Node::new("Version").p(100i32)));
            conns.push((bs, gid, None));
            for mo in &m.morphs {
                let ch = ids.next();
                let sh = ids.next();
                morph_ids[mi].push(ch);
                let pct = f64::from(mo.default_weight) * 100.0;
                objects.push(
                    Node::new("Deformer")
                        .p(ch)
                        .p(obj_name(&mo.name, "SubDeformer"))
                        .p("BlendShapeChannel")
                        .c(Node::new("Version").p(100i32))
                        .c(Node::new("DeformPercent").p(pct))
                        .c(Node::new("FullWeights").p(vec![100.0f64]))
                        .c(props70(vec![p("DeformPercent", "Number", "", "A").p(pct)])),
                );
                let mut idx = Vec::new();
                let mut dv = Vec::new();
                let mut dn = Vec::new();
                for (v, d) in mo.position_deltas.iter().enumerate() {
                    let n = mo.normal_deltas.and_then(|n| n.get(v)).copied().unwrap_or([0.0; 3]);
                    if d.iter().chain(n.iter()).any(|x| *x != 0.0) {
                        idx.push(v as i32);
                        dv.extend(d.map(f64::from));
                        dn.extend(n.map(f64::from));
                    }
                }
                let mut shape = Node::new("Geometry").p(sh).p(obj_name(&mo.name, "Geometry")).p("Shape").c(Node::new("Version").p(100i32)).c(Node::new("Indexes").p(idx)).c(Node::new("Vertices").p(dv));
                if mo.normal_deltas.is_some() {
                    shape.push(Node::new("Normals").p(dn));
                }
                objects.push(shape);
                conns.push((sh, ch, None));
                conns.push((ch, bs, None));
            }
        }
    }
    if tangents_dropped > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "FBX_TANGENTS_DROPPED", format!("{tangents_dropped} mesh(es) have tangents but no normals; FBX tangents need normals, so they were not written"));
    }

    // ---- animation
    let clips: Vec<(String, usize)> = (0..r.animation_count()).filter_map(|i| r.animation(i)).collect();
    let mut takes: Vec<(String, f32, f32)> = Vec::new();
    {
        let place = AnimPlace {
            node_ids: &node_ids[..nodes.len().min(node_ids.len())],
            bone_ids: &bone_ids,
            morph_ids: &morph_ids,
            nodes: &nodes,
            skels: &skels,
            skel_world: &skel_world,
        };
        let mut notes = AnimNotes::default();
        for (ci, (cname, nch)) in clips.iter().enumerate() {
            let chans: Vec<ChannelInfo> = (0..*nch).filter_map(|k| r.anim_channel(ci, k)).collect();
            let span = emit_clip(&mut ids, &mut objects, &mut conns, &place, cname, &chans, &mut notes);
            takes.push((cname.clone(), span.0, span.1));
        }
        for (code, cat, sev, n, msg) in [
            ("FBX_ANIMATION_CUBIC_AS_LINEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, notes.cubic, "cubic-spline channel(s) written as linear keys through the key values (tangents dropped)"),
            ("FBX_ANIMATION_STEP_RESAMPLED", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, notes.composed_step, "step channel(s) of root bones were composed with the skeleton placement and written as linear keys"),
            ("FBX_ANIMATION_STEP_HELD", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, notes.held, "step track(s) written as linear keys with a hold key 1 ms before each change (FBX constant keys are not used)"),
            ("FBX_ROTATION_SUBDIVIDED", RIG_CAT_CONVERTED, RIG_SEV_INFO, notes.subdivided, "rotation key(s) added so FBX's per-axis Euler interpolation follows the quaternion path"),
            ("FBX_ANIMATION_CHANNEL_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, notes.invalid, "inconsistent animation channel(s) were not written"),
            ("FBX_ANIMATION_CHANNEL_DUPLICATE", RIG_CAT_DROPPED, RIG_SEV_LOW, notes.duplicate, "channel(s) repeating a target property within one clip were not written (the first is used)"),
            ("FBX_ANIMATION_TARGET_MISSING", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, notes.target_missing, "channel(s) target a bone, node or mesh with no FBX object and were not written"),
            ("FBX_ANIMATION_MORPH_MISMATCH", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, notes.morph_mismatch, "weight channel(s) whose width differs from the mesh's morph count were not written"),
        ] {
            if n > 0 {
                issue(cat, sev, code, format!("{n} {msg}"));
            }
        }
    }

    if !poses.is_empty() {
        let pid = ids.next();
        // A node appears once even when several skins share it.
        let mut seen = std::collections::BTreeSet::new();
        poses.retain(|(id, _)| seen.insert(*id));
        let mut pose = Node::new("Pose").p(pid).p(obj_name("BindPose", "Pose")).p("BindPose").c(Node::new("Type").p("BindPose")).c(Node::new("Version").p(100i32)).c(Node::new("NbPoseNodes").p(poses.len() as i32));
        for (id, m) in &poses {
            pose.push(Node::new("PoseNode").c(Node::new("Node").p(*id)).c(Node::new("Matrix").p(mat_prop(m))));
        }
        objects.push(pose);
    }

    let ext = bag.len() - kept_consumed(&bag, &kept);
    if ext > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "FBX_EXTENSIONS_DROPPED", format!("{ext} extension-bag entr(y/ies) have no FBX representation; use .bonewrite or glTF to keep them"));
    }
    if kept.invalid > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "FBX_PROPERTIES_INVALID", format!("{} kept FBX propert(y/ies) in the extension bag are malformed and were not written", kept.invalid));
    }
    let top = document(objects, conns, &takes);
    match binary::encode(&top) {
        Ok(b) => (Some(b), issues),
        Err(e) => {
            issues.push(Issue { category: RIG_CAT_ERROR, severity: RIG_SEV_HIGH, code: "FBX_ENCODE", message: e });
            (None, issues)
        }
    }
}

fn model(id: i64, name: &str, class: &str, props: Vec<Node>) -> Node {
    Node::new("Model")
        .p(id)
        .p(obj_name(name, "Model"))
        .p(class)
        .c(Node::new("Version").p(232i32))
        .c(props70(props))
        .c(Node::new("Shading").p(true))
        .c(Node::new("Culling").p("CullingOff"))
}

fn layer_element(kind: &str, set: usize, name: &str, mapping: &str, reference: &str) -> Node {
    Node::new(kind)
        .p(set as i32)
        .c(Node::new("Version").p(101i32))
        .c(Node::new("Name").p(name))
        .c(Node::new("MappingInformationType").p(mapping))
        .c(Node::new("ReferenceInformationType").p(reference))
}

/// The Geometry node; the flag reports tangents dropped for lack of normals.
fn geometry(id: i64, m: &MeshData, tri_slot: &[i32]) -> (Node, bool) {
    let pos: Vec<f64> = m.info.positions.iter().flat_map(|p| p.map(f64::from)).collect();
    let idx = m.info.indices;
    let pvi: Vec<i32> = idx.iter().enumerate().map(|(k, &v)| if k % 3 == 2 { !(v as i32) } else { v as i32 }).collect();
    let corners: Vec<i32> = idx.iter().map(|&v| v as i32).collect();
    let mut g = Node::new("Geometry").p(id).p(obj_name(&m.name, "Geometry")).p("Mesh").c(Node::new("GeometryVersion").p(124i32)).c(Node::new("Vertices").p(pos)).c(Node::new("PolygonVertexIndex").p(pvi));
    let mut layer0: Vec<(&str, usize)> = Vec::new();
    let per_corner = |data: &[f32], comps: usize| -> Vec<f64> { idx.iter().flat_map(|&v| data[v as usize * comps..v as usize * comps + comps].iter().map(|&x| f64::from(x))).collect() };

    if let Some(n) = m.normals {
        g.push(layer_element("LayerElementNormal", 0, "", "ByPolygonVertex", "Direct").c(Node::new("Normals").p(per_corner(n, 3))));
        layer0.push(("LayerElementNormal", 0));
    }
    let mut dropped_t = false;
    if let Some(t) = m.tangents {
        match m.normals {
            Some(n) => {
                let tan: Vec<f64> = idx.iter().flat_map(|&v| t[v as usize * 4..v as usize * 4 + 3].iter().map(|&x| f64::from(x))).collect();
                let bin: Vec<f64> = idx
                    .iter()
                    .flat_map(|&v| {
                        let v = v as usize;
                        let nn = [n[v * 3], n[v * 3 + 1], n[v * 3 + 2]].map(f64::from);
                        let tt = [t[v * 4], t[v * 4 + 1], t[v * 4 + 2]].map(f64::from);
                        let w = if t[v * 4 + 3] < 0.0 { -1.0 } else { 1.0 };
                        bw_math::scale(bw_math::cross(nn, tt), w)
                    })
                    .collect();
                g.push(layer_element("LayerElementTangent", 0, "", "ByPolygonVertex", "Direct").c(Node::new("Tangents").p(tan)));
                g.push(layer_element("LayerElementBinormal", 0, "", "ByPolygonVertex", "Direct").c(Node::new("Binormals").p(bin)));
                layer0.push(("LayerElementTangent", 0));
                layer0.push(("LayerElementBinormal", 0));
            }
            None => dropped_t = true,
        }
    }
    for (s, uv) in m.uvs.iter().enumerate() {
        let vals: Vec<f64> = uv.as_chunks::<2>().0.iter().flat_map(|c| [f64::from(c[0]), 1.0 - f64::from(c[1])]).collect();
        g.push(layer_element("LayerElementUV", s, &format!("UVMap{}", if s == 0 { String::new() } else { s.to_string() }), "ByPolygonVertex", "IndexToDirect").c(Node::new("UV").p(vals)).c(Node::new("UVIndex").p(corners.clone())));
    }
    for (s, c) in m.colors.iter().enumerate() {
        let vals: Vec<f64> = c.iter().map(|&x| f64::from(x)).collect();
        g.push(layer_element("LayerElementColor", s, &format!("Color{s}"), "ByPolygonVertex", "IndexToDirect").c(Node::new("Colors").p(vals)).c(Node::new("ColorIndex").p(corners.clone())));
    }
    if !tri_slot.is_empty() {
        g.push(layer_element("LayerElementMaterial", 0, "", "ByPolygon", "IndexToDirect").c(Node::new("Materials").p(tri_slot.to_vec())));
        layer0.push(("LayerElementMaterial", 0));
    }
    let layers = m.uvs.len().max(m.colors.len()).max(1);
    for l in 0..layers {
        let mut layer = Node::new("Layer").p(l as i32).c(Node::new("Version").p(100i32));
        let mut entries: Vec<(&str, usize)> = if l == 0 { layer0.clone() } else { Vec::new() };
        if l < m.uvs.len() {
            entries.push(("LayerElementUV", l));
        }
        if l < m.colors.len() {
            entries.push(("LayerElementColor", l));
        }
        for (kind, i) in entries {
            layer.push(Node::new("LayerElement").c(Node::new("Type").p(kind)).c(Node::new("TypedIndex").p(i as i32)));
        }
        g.push(layer);
    }
    (g, dropped_t)
}

fn document(objects: Vec<Node>, conns: Vec<(i64, i64, Option<&'static str>)>, takes: &[(String, f32, f32)]) -> Vec<Node> {
    let active = takes.first().map_or("", |t| t.0.as_str()).to_string();
    let mut takes_node = Node::new("Takes").c(Node::new("Current").p(active.as_str()));
    for (name, a, b) in takes {
        let (a, b) = (ktime(*a), ktime(*b));
        takes_node.push(
            Node::new("Take")
                .p(name.as_str())
                .c(Node::new("FileName").p(format!("{}.tak", name.replace(['/', '\\', ':'], "_")).as_str()))
                .c(Node::new("LocalTime").p(a).p(b))
                .c(Node::new("ReferenceTime").p(a).p(b)),
        );
    }
    let header = Node::new("FBXHeaderExtension")
        .c(Node::new("FBXHeaderVersion").p(1003i32))
        .c(Node::new("FBXVersion").p(binary::VERSION as i32))
        .c(Node::new("EncryptionType").p(0i32))
        .c(Node::new("CreationTimeStamp")
            .c(Node::new("Version").p(1000i32))
            .c(Node::new("Year").p(1970i32))
            .c(Node::new("Month").p(1i32))
            .c(Node::new("Day").p(1i32))
            .c(Node::new("Hour").p(10i32))
            .c(Node::new("Minute").p(0i32))
            .c(Node::new("Second").p(0i32))
            .c(Node::new("Millisecond").p(0i32)))
        .c(Node::new("Creator").p(CREATOR));
    let settings = Node::new("GlobalSettings").c(Node::new("Version").p(1000i32)).c(props70(vec![
        p_int("UpAxis", 1),
        p_int("UpAxisSign", 1),
        p_int("FrontAxis", 2),
        p_int("FrontAxisSign", 1),
        p_int("CoordAxis", 0),
        p_int("CoordAxisSign", 1),
        p_int("OriginalUpAxis", 1),
        p_int("OriginalUpAxisSign", 1),
        p_double("UnitScaleFactor", 100.0),
        p_double("OriginalUnitScaleFactor", 100.0),
    ]));
    let documents = Node::new("Documents").c(Node::new("Count").p(1i32)).c(Node::new("Document").p(FIRST_ID).p("Scene").p("Scene").c(props70(vec![
        p("SourceObject", "object", "", ""),
        p("ActiveAnimStackName", "KString", "", "").p(active.as_str()),
    ])).c(Node::new("RootNode").p(0i64)));

    let mut counts: BTreeMap<String, i32> = BTreeMap::new();
    for o in &objects {
        *counts.entry(o.name.clone()).or_default() += 1;
    }
    let total: i32 = counts.values().sum::<i32>() + 1;
    let mut defs = Node::new("Definitions").c(Node::new("Version").p(100i32)).c(Node::new("Count").p(total)).c(Node::new("ObjectType").p("GlobalSettings").c(Node::new("Count").p(1i32)));
    for (k, n) in counts {
        defs.push(Node::new("ObjectType").p(k.as_str()).c(Node::new("Count").p(n)));
    }

    let mut cn = Node::new("Connections");
    for (child, parent, prop) in conns {
        let c = match prop {
            Some(pn) => Node::new("C").p("OP").p(child).p(parent).p(pn),
            None => Node::new("C").p("OO").p(child).p(parent),
        };
        cn.push(c);
    }
    vec![
        header,
        Node::new("FileId").p(Prop::Raw(binary::FILE_ID.to_vec())),
        Node::new("CreationTime").p(binary::CREATION_TIME),
        Node::new("Creator").p(CREATOR),
        settings,
        documents,
        Node::new("References"),
        defs,
        Node { name: "Objects".into(), props: vec![], children: objects },
        cn,
        takes_node,
    ]
}

// ------------------------------------------------------------------ images

fn mime_ext(m: &str) -> &'static str {
    match m {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tif",
        "image/x-tga" => "tga",
        "image/vnd-ms.dds" => "dds",
        _ => "bin",
    }
}

/// A unique, relative file name for an image (its safe relative `uri`, else
/// a name made from the image name), with an extension from the media type.
fn image_file_name(img: &ImageInfo<'_>, index: usize, used: &mut std::collections::BTreeSet<String>) -> String {
    let mut name = img.uri.as_deref().and_then(safe_relative).unwrap_or_else(|| {
        let s: String = img.name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
        if s.trim_matches('.').is_empty() { format!("image_{index}") } else { s }
    });
    if !name.rsplit('/').next().unwrap_or("").contains('.') {
        name.push('.');
        name.push_str(mime_ext(&img.mime_type));
    }
    if used.contains(&name.to_ascii_lowercase()) {
        match name.rfind('.') {
            Some(p) => name.insert_str(p, &format!("_{index}")),
            None => name.push_str(&format!("_{index}")),
        }
    }
    used.insert(name.to_ascii_lowercase());
    name
}

/// FBX texture Translation, Rotation (degrees), Scaling, and whether it is only approximate.
type UvFbx = ([f64; 3], [f64; 3], [f64; 3], bool);

/// IR UV transform (`uv' = T·R·S·uv`, v down) as FBX texture
/// Translation / Rotation (degrees about Z) / Scaling, which ufbx composes
/// into `texture_to_uv` (the inverse of the sampling transform, v up).
fn uv_transform_fbx(offset: [f32; 2], rotation: f32, scale: [f32; 2]) -> Option<UvFbx> {
    let (ox, oy, rot, sx, sy) = (f64::from(offset[0]), f64::from(offset[1]), f64::from(rotation), f64::from(scale[0]), f64::from(scale[1]));
    let (s, c) = rot.sin_cos();
    let (a, b, tx, cc, d, ty) = (sx * c, -sy * s, ox, sx * s, sy * c, oy);
    // Conjugate by v → 1 - v: the same sampling transform in FBX's v-up space.
    let (fa, fb, ftx, fc, fd, fty) = (a, -b, tx + b, -cc, d, 1.0 - d - ty);
    let det = fa * fd - fb * fc;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let (ia, ib, ic, id) = (fd / det, -fb / det, -fc / det, fa / det);
    let (itx, ity) = (-(ia * ftx + ib * fty), -(ic * ftx + id * fty));
    let sx2 = ia.hypot(ic);
    let theta = ic.atan2(ia);
    let mut sy2 = ib.hypot(id);
    if det < 0.0 {
        sy2 = -sy2;
    }
    // The inverse of a rotated, non-uniformly scaled transform shears; FBX
    // texture placement (translate, rotate, scale) cannot hold that exactly.
    let shear = (ia * ib + ic * id).abs() > 1e-4 * (1.0 + sx2 * sy2.abs());
    let out = ([itx, ity, 0.0], [0.0, 0.0, theta.to_degrees()], [sx2, sy2, 1.0]);
    out.0.iter().chain(&out.1).chain(&out.2).all(|v| v.is_finite()).then_some((out.0, out.1, out.2, shear))
}

// ------------------------------------------------------------------ animation

/// FBX time units per second.
const KTIME_PER_SEC: f64 = 46_186_158_000.0;

fn ktime(t: f32) -> i64 {
    (f64::from(t) * KTIME_PER_SEC).round() as i64
}

fn ktime_secs(k: i64) -> f32 {
    (k as f64 / KTIME_PER_SEC) as f32
}

struct AnimPlace<'a> {
    node_ids: &'a [i64],
    bone_ids: &'a [Vec<i64>],
    morph_ids: &'a [Vec<i64>],
    nodes: &'a [NodeInfo],
    skels: &'a [(String, Vec<BoneInfo>)],
    skel_world: &'a [Mat4],
}

#[derive(Default)]
struct AnimNotes {
    cubic: usize,
    composed_step: usize,
    held: usize,
    subdivided: usize,
    invalid: usize,
    duplicate: usize,
    target_missing: usize,
    morph_mismatch: usize,
}

/// One animated FBX property: times and one value list per axis.
struct Track {
    prop: &'static str,
    node: &'static str,
    times: Vec<f32>,
    comps: Vec<Vec<f32>>,
    step: bool,
}

fn groups(c: &ChannelInfo) -> usize {
    if c.interpolation == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 }
}

fn chan_width(c: &ChannelInfo) -> Option<usize> {
    match c.path {
        RIG_ANIM_PATH_TRANSLATION | RIG_ANIM_PATH_SCALE => Some(3),
        RIG_ANIM_PATH_ROTATION => Some(4),
        RIG_ANIM_PATH_WEIGHTS => {
            let g = c.times.len() * groups(c);
            (g > 0 && c.values.len().is_multiple_of(g)).then(|| c.values.len() / g).filter(|w| *w > 0)
        }
        _ => None,
    }
}

fn chan_valid(c: &ChannelInfo) -> bool {
    let n = c.times.len();
    if n == 0 || c.times.iter().any(|t| !t.is_finite()) || c.times.windows(2).any(|w| w[1] <= w[0]) || c.values.iter().any(|v| !v.is_finite()) {
        return false;
    }
    chan_width(c).is_some_and(|w| c.values.len() == n * groups(c) * w)
}

/// Value of key `i` (cubic splines: the key's value, not its tangents).
fn chan_key<'a>(c: &'a ChannelInfo, w: usize, i: usize) -> &'a [f32] {
    let at = (i * groups(c) + usize::from(groups(c) == 3)) * w;
    &c.values[at..at + w]
}

/// Value at `t` with the channel's own interpolation (cubic: linear through
/// the key values), clamped to the key range.
fn chan_sample(c: &ChannelInfo, w: usize, t: f32) -> Vec<f64> {
    let n = c.times.len();
    let key = |i: usize| chan_key(c, w, i).iter().map(|&v| f64::from(v)).collect::<Vec<f64>>();
    if t <= c.times[0] {
        return key(0);
    }
    if t >= c.times[n - 1] {
        return key(n - 1);
    }
    let i = c.times.partition_point(|&k| k <= t) - 1;
    if c.interpolation == RIG_INTERP_STEP {
        return key(i);
    }
    let u = f64::from(t - c.times[i]) / f64::from(c.times[i + 1] - c.times[i]);
    let (a, b) = (key(i), key(i + 1));
    if c.path == RIG_ANIM_PATH_ROTATION {
        let mut bq = [b[0], b[1], b[2], b[3]];
        if a.iter().zip(&bq).map(|(x, y)| x * y).sum::<f64>() < 0.0 {
            bq = bq.map(|x| -x);
        }
        return bw_math::quat_slerp([a[0], a[1], a[2], a[3]], bq, u).to_vec();
    }
    a.iter().zip(&b).map(|(x, y)| x + (y - x) * u).collect()
}

/// Unit quaternion in the hemisphere of `prev`.
fn continuous(q: [f64; 4], prev: Option<[f64; 4]>) -> [f64; 4] {
    let q = bw_math::quat_normalize(q).unwrap_or(bw_math::QUAT_IDENTITY);
    match prev {
        Some(p) if p.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>() < 0.0 => q.map(|x| -x),
        _ => q,
    }
}

/// Euler angles within 180° of the previous key's (no wrap-around jumps).
fn unwrap_euler(prev: Option<[f64; 3]>, mut e: [f64; 3]) -> [f64; 3] {
    if let Some(p) = prev {
        for c in 0..3 {
            while e[c] - p[c] > 180.0 {
                e[c] -= 360.0;
            }
            while e[c] - p[c] < -180.0 {
                e[c] += 360.0;
            }
        }
    }
    e
}

fn vec3_track(c: &ChannelInfo, prop: &'static str, node: &'static str) -> Track {
    let n = c.times.len();
    Track {
        prop,
        node,
        times: c.times.to_vec(),
        comps: (0..3).map(|j| (0..n).map(|i| chan_key(c, 3, i)[j]).collect()).collect(),
        step: c.interpolation == RIG_INTERP_STEP,
    }
}

fn rotation_track(c: &ChannelInfo, notes: &mut AnimNotes) -> Track {
    let step = c.interpolation == RIG_INTERP_STEP;
    let mut keys: Vec<(f32, [f64; 4])> = Vec::new();
    for i in 0..c.times.len() {
        let k = chan_key(c, 4, i);
        let q = continuous([f64::from(k[0]), f64::from(k[1]), f64::from(k[2]), f64::from(k[3])], keys.last().map(|l| l.1));
        // Euler channels interpolate per axis; keep them close to the slerp.
        if let (false, Some(&(t0, q0))) = (step, keys.last()) {
            let angle = 2.0 * q0.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>().abs().min(1.0).acos();
            let parts = (angle / 0.5).ceil() as usize;
            for s in 1..parts.min(64) {
                let u = s as f64 / parts as f64;
                let t = t0 + (c.times[i] - t0) * u as f32;
                if t > keys.last().map_or(f32::MIN, |l| l.0) && t < c.times[i] {
                    keys.push((t, bw_math::quat_slerp(q0, q, u)));
                    notes.subdivided += 1;
                }
            }
        }
        keys.push((c.times[i], q));
    }
    euler_track(&keys, step)
}

fn euler_track(keys: &[(f32, [f64; 4])], step: bool) -> Track {
    let mut comps: Vec<Vec<f32>> = (0..3).map(|_| Vec::with_capacity(keys.len())).collect();
    let mut prev = None;
    for (_, q) in keys {
        let e = unwrap_euler(prev, euler_xyz_deg(*q));
        prev = Some(e);
        for (c, v) in comps.iter_mut().zip(e) {
            c.push(v as f32);
        }
    }
    Track { prop: "Lcl Rotation", node: "R", times: keys.iter().map(|k| k.0).collect(), comps, step }
}

/// Tracks for one bone/node target. `k` is a static placement the keys must
/// be composed with (root bones: the skeleton's world); `rest` fills the
/// paths that are not animated in that case.
fn target_tracks(chs: &[Option<&ChannelInfo>; 3], rest: &Trs, k: Option<&Mat4>, notes: &mut AnimNotes) -> Vec<Track> {
    for c in chs.iter().flatten() {
        notes.cubic += usize::from(c.interpolation == RIG_INTERP_CUBIC_SPLINE);
    }
    let Some(k) = k else {
        let mut out = Vec::new();
        if let Some(c) = chs[0] {
            out.push(vec3_track(c, "Lcl Translation", "T"));
        }
        if let Some(c) = chs[1] {
            out.push(rotation_track(c, notes));
        }
        if let Some(c) = chs[2] {
            out.push(vec3_track(c, "Lcl Scaling", "S"));
        }
        return out;
    };
    notes.composed_step += chs.iter().flatten().filter(|c| c.interpolation == RIG_INTERP_STEP).count();
    let mut times: Vec<f32> = chs.iter().flatten().flat_map(|c| c.times.iter().copied()).collect();
    times.sort_by(f32::total_cmp);
    times.dedup();
    let (mut tc, mut sc): (Vec<Vec<f32>>, Vec<Vec<f32>>) = (vec![Vec::new(); 3], vec![Vec::new(); 3]);
    let mut quats: Vec<(f32, [f64; 4])> = Vec::with_capacity(times.len());
    for &t in &times {
        let tv = chs[0].map_or(rest.t.to_vec(), |c| chan_sample(c, 3, t));
        let rv = chs[1].map_or(rest.r.to_vec(), |c| chan_sample(c, 4, t));
        let sv = chs[2].map_or(rest.s.to_vec(), |c| chan_sample(c, 3, t));
        let q = bw_math::quat_normalize([rv[0], rv[1], rv[2], rv[3]]).unwrap_or(bw_math::QUAT_IDENTITY);
        let local = Trs { t: [tv[0], tv[1], tv[2]], r: q, s: [sv[0], sv[1], sv[2]] }.to_mat4();
        let (placed, _) = decompose(&mat4_mul(k, &local));
        for j in 0..3 {
            tc[j].push(placed.t[j] as f32);
            sc[j].push(placed.s[j] as f32);
        }
        quats.push((t, continuous(placed.r, quats.last().map(|l| l.1))));
    }
    let mut rot = euler_track(&quats, false);
    rot.times = times.clone();
    vec![
        Track { prop: "Lcl Translation", node: "T", times: times.clone(), comps: tc, step: false },
        rot,
        Track { prop: "Lcl Scaling", node: "S", times, comps: sc, step: false },
    ]
}

fn anim_curve(id: i64, times: &[f32], vals: &[f32], step: bool) -> Node {
    // Strictly increasing FBX times (rounding could merge two f32 keys).
    let mut kt: Vec<i64> = Vec::with_capacity(times.len());
    let mut kv: Vec<f32> = Vec::with_capacity(times.len());
    for (&t, &v) in times.iter().zip(vals) {
        let k = ktime(t);
        // A step is a hold: repeat the previous value just before this key
        // (at most 1 ms, never past the midpoint) so linear keys reproduce it.
        if let (true, Some(&l), Some(&pv)) = (step, kt.last(), kv.last()) {
            // Computed on the f32 second grid so the key survives a re-import.
            let prev_s = ktime_secs(l);
            let hold = (t - ((t - prev_s) / 2.0).min(0.001)).max(prev_s);
            let kh = ktime(hold);
            if kh > l && kh < k {
                kt.push(kh);
                kv.push(pv);
            }
        }
        if kt.last().is_none_or(|&l| k > l) {
            kt.push(k);
            kv.push(v);
        }
    }
    let n = kt.len() as i32;
    Node::new("AnimationCurve")
        .p(id)
        .p(obj_name("", "AnimCurve"))
        .p("")
        .c(Node::new("Default").p(kv.first().map_or(0.0, |v| f64::from(*v))))
        .c(Node::new("KeyVer").p(4008i32))
        .c(Node::new("KeyTime").p(kt))
        .c(Node::new("KeyValueFloat").p(Prop::F32s(kv)))
        // One attribute group for all keys: linear (0x4).
        .c(Node::new("KeyAttrFlags").p(vec![0x4i32]))
        .c(Node::new("KeyAttrDataFloat").p(Prop::F32s(vec![0.0; 4])))
        .c(Node::new("KeyAttrRefCount").p(vec![n]))
}

type Conns = Vec<(i64, i64, Option<&'static str>)>;

#[allow(clippy::too_many_arguments)]
fn emit_track(ids: &mut Ids, objects: &mut Vec<Node>, conns: &mut Conns, layer: i64, model: i64, tr: &Track, axes: &[&'static str], notes: &mut AnimNotes) {
    notes.held += usize::from(tr.step);
    let cn = ids.next();
    let props: Vec<Node> = axes.iter().zip(&tr.comps).map(|(a, c)| p(a, "Number", "", "A").p(c.first().map_or(0.0, |v| f64::from(*v)))).collect();
    objects.push(Node::new("AnimationCurveNode").p(cn).p(obj_name(tr.node, "AnimCurveNode")).p("").c(props70(props)));
    conns.push((cn, layer, None));
    conns.push((cn, model, Some(tr.prop)));
    for (a, c) in axes.iter().zip(&tr.comps) {
        let cid = ids.next();
        objects.push(anim_curve(cid, &tr.times, c, tr.step));
        conns.push((cid, cn, Some(a)));
    }
}

/// One clip as AnimationStack + AnimationLayer + curve nodes + curves.
/// Returns the clip's (start, end) in seconds.
fn emit_clip(ids: &mut Ids, objects: &mut Vec<Node>, conns: &mut Conns, place: &AnimPlace<'_>, name: &str, chans: &[ChannelInfo<'_>], notes: &mut AnimNotes) -> (f32, f32) {
    let valid: Vec<&ChannelInfo> = chans
        .iter()
        .filter(|c| {
            let ok = chan_valid(c);
            notes.invalid += usize::from(!ok);
            ok
        })
        .collect();
    let lo = valid.iter().map(|c| c.times[0]).fold(f32::MAX, f32::min);
    let hi = valid.iter().map(|c| c.times[c.times.len() - 1]).fold(f32::MIN, f32::max);
    let (lo, hi) = if valid.is_empty() { (0.0, 0.0) } else { (lo, hi) };
    let mut seen: Vec<String> = Vec::new();
    for c in chans {
        let tok = target_token(c.target_kind, c.target, c.bone);
        if !seen.contains(&tok) {
            seen.push(tok);
        }
    }
    let order = seen.join(",");
    let (stack, layer) = (ids.next(), ids.next());
    let kt = |t: f32| ktime(t);
    objects.push(Node::new("AnimationStack").p(stack).p(obj_name(name, "AnimStack")).p("").c(props70(vec![
        p("LocalStart", "KTime", "Time", "").p(kt(lo)),
        p("LocalStop", "KTime", "Time", "").p(kt(hi)),
        p("ReferenceStart", "KTime", "Time", "").p(kt(lo)),
        p("ReferenceStop", "KTime", "Time", "").p(kt(hi)),
        // Target order of the source clip, so a re-import emits the same order.
        p(CHANNEL_ORDER_PROP, "KString", "", "U").p(order.as_str()),
    ])));
    objects.push(Node::new("AnimationLayer").p(layer).p(obj_name("BaseLayer", "AnimLayer")).p(""));
    conns.push((layer, stack, None));

    let mut targets: BTreeMap<(u32, i32, i32), [Option<&ChannelInfo>; 3]> = BTreeMap::new();
    let mut morphs: BTreeMap<i32, &ChannelInfo> = BTreeMap::new();
    for c in valid {
        match c.target_kind {
            RIG_ANIM_TARGET_BONE | RIG_ANIM_TARGET_NODE => {
                let slot = match c.path {
                    RIG_ANIM_PATH_TRANSLATION => 0,
                    RIG_ANIM_PATH_ROTATION => 1,
                    RIG_ANIM_PATH_SCALE => 2,
                    _ => {
                        notes.invalid += 1;
                        continue;
                    }
                };
                let e = targets.entry((c.target_kind, c.target, c.bone)).or_default();
                if e[slot].is_some() {
                    notes.duplicate += 1;
                } else {
                    e[slot] = Some(c);
                }
            }
            RIG_ANIM_TARGET_MORPH if c.path == RIG_ANIM_PATH_WEIGHTS => {
                if morphs.insert(c.target, c).is_some() {
                    notes.duplicate += 1;
                }
            }
            _ => notes.invalid += 1,
        }
    }

    for ((kind, target, bone), chs) in targets {
        let present = chs.iter().flatten().count();
        let resolved: Option<(i64, Trs, Option<Mat4>)> = if kind == RIG_ANIM_TARGET_BONE {
            (|| {
                let (s, b) = (usize::try_from(target).ok()?, usize::try_from(bone).ok()?);
                let info = place.skels.get(s)?.1.get(b)?;
                let model = *place.bone_ids.get(s)?.get(b)?;
                let is_root = usize::try_from(info.parent_index).ok().filter(|&q| q < b).is_none();
                let k = is_root.then(|| place.skel_world[s]).filter(|k| max_diff(k, &IDENTITY) > 1e-12);
                Some((model, trs(&info.rest_local), k))
            })()
        } else {
            (|| {
                let n = usize::try_from(target).ok()?;
                Some((*place.node_ids.get(n)?, trs(&place.nodes.get(n)?.local), None))
            })()
        };
        let Some((model, rest, k)) = resolved else {
            notes.target_missing += present;
            continue;
        };
        for tr in target_tracks(&chs, &rest, k.as_ref(), notes) {
            emit_track(ids, objects, conns, layer, model, &tr, &["d|X", "d|Y", "d|Z"], notes);
        }
    }

    for (mesh, c) in morphs {
        let chans_of_mesh = usize::try_from(mesh).ok().and_then(|m| place.morph_ids.get(m));
        let w = chan_width(c).unwrap_or(0);
        let Some(mids) = chans_of_mesh.filter(|m| m.len() == w) else {
            notes.morph_mismatch += 1;
            continue;
        };
        notes.cubic += usize::from(c.interpolation == RIG_INTERP_CUBIC_SPLINE);
        for (j, &model) in mids.iter().enumerate() {
            let vals: Vec<f32> = (0..c.times.len()).map(|i| chan_key(c, w, i)[j] * 100.0).collect();
            let tr = Track { prop: "DeformPercent", node: "DeformPercent", times: c.times.to_vec(), comps: vec![vals], step: c.interpolation == RIG_INTERP_STEP };
            emit_track(ids, objects, conns, layer, model, &tr, &["d|DeformPercent"], notes);
        }
    }
    (lo, hi)
}

/// Bag entries written back as element properties.
fn kept_consumed(bag: &[(String, String)], kept: &KeptProps) -> usize {
    bag.iter().filter(|(k, v)| k.starts_with("fbx:") && k.ends_with(":props") && serde_json::from_str::<serde_json::Value>(v).is_ok() && !kept.entries.contains_key(k)).count()
}
