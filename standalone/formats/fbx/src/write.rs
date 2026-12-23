//! IR → FBX 7.4 binary with the in-house writer (ADR-0016). The same `build`
//! runs for `validate` (issues only) and `write`, so what the user is warned
//! about is exactly what gets written. Output is deterministic: object ids are
//! a counter, FileId/CreationTime are fixed, and every list is index-ordered.

use crate::binary::{self, Node, Prop};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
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
fn obj_name(name: &str, class: &str) -> Prop {
    let mut b: Vec<u8> = name.bytes().filter(|&c| c != 0 && c != 1).collect();
    b.extend_from_slice(b"\x00\x01");
    b.extend_from_slice(class.as_bytes());
    Prop::Str(b)
}

fn p(name: &str, ty: &str, label: &str, flags: &str) -> Node {
    Node::new("P").p(name).p(ty).p(label).p(flags)
}
fn p_vec(name: &str, ty: &str, label: &str, flags: &str, v: [f64; 3]) -> Node {
    p(name, ty, label, flags).p(v[0]).p(v[1]).p(v[2])
}
fn p_int(name: &str, v: i32) -> Node {
    p(name, "int", "Integer", "").p(v)
}
fn p_enum(name: &str, v: i32) -> Node {
    p(name, "enum", "", "").p(v)
}
fn p_double(name: &str, v: f64) -> Node {
    p(name, "double", "Number", "").p(v)
}
fn p_user_number(name: &str, v: f64) -> Node {
    p(name, "double", "Number", "U").p(v)
}
fn p_user_string(name: &str, v: &str) -> Node {
    p(name, "KString", "", "U").p(v)
}

fn props70(children: Vec<Node>) -> Node {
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

    let mut ids = Ids(FIRST_ID);
    let mut objects: Vec<Node> = Vec::new();
    let mut conns: Vec<(i64, i64, Option<&'static str>)> = Vec::new();

    // ---- materials
    let mut mat_ids: Vec<i64> = Vec::with_capacity(materials.len());
    let material_node = |id: i64, m: &MaterialInfo, extra: &mut dyn FnMut(&mut Vec<Node>)| {
        let [r_, g, b, a] = m.base_color.map(f64::from);
        let mut pr = vec![
            p_vec("DiffuseColor", "Color", "", "A", [r_, g, b]),
            p("DiffuseFactor", "Number", "", "A").p(1.0f64),
            p_double("Opacity", a),
            p("TransparencyFactor", "Number", "", "A").p(1.0 - a),
            p_user_number("bonewrite_metallic", f64::from(m.metallic)),
            p_user_number("bonewrite_roughness", f64::from(m.roughness)),
        ];
        extra(&mut pr);
        Node::new("Material").p(id).p(obj_name(&m.name, "Material")).p("").c(Node::new("Version").p(102i32)).c(Node::new("ShadingModel").p("lambert")).c(Node::new("MultiLayer").p(0i32)).c(props70(pr))
    };
    for (mi, m) in materials.iter().enumerate() {
        let id = ids.next();
        let key = crate::read::props_key("material", mi);
        objects.push(material_node(id, m, &mut |pr| kept.put(&key, pr)));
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
        objects.push(material_node(id, &MaterialInfo { name: "bonewrite_default".into(), base_color: [0.8, 0.8, 0.8, 1.0], metallic: 0.0, roughness: 0.5 }, &mut |_| {}));
        id
    });
    if needs_default {
        issue(RIG_CAT_CONVERTED, RIG_SEV_LOW, "FBX_DEFAULT_MATERIAL", "triangles without a material were given a 'bonewrite_default' material (FBX material layers cover every polygon)".into());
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
        for b in bones {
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
            }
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

    // ---- meshes
    let mut tangents_dropped = 0usize;
    let mut poses: Vec<(i64, Mat4)> = Vec::new();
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
                let ws_inv = mat4_inverse(&ws).unwrap_or(IDENTITY);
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
                    let ibm = skin.inverse_bind_matrices.get(b).copied().unwrap_or_else(|| mat4_inverse(&skel_bind[b]).unwrap_or(IDENTITY));
                    let default_ibm = mat4_inverse(&skel_bind[b]).unwrap_or(IDENTITY);
                    if idx.is_empty() && max_diff(&ibm, &default_ibm) <= IBM_TOL {
                        continue;
                    }
                    let link = match mat4_inverse(&ibm) {
                        Some(inv) => mat4_mul(&ws, &inv),
                        None => mat4_mul(&ws, &skel_bind[b]),
                    };
                    let transform = mat4_mul(&mat4_mul(&ibm, &ws_inv), &mesh_world);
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
    let top = document(objects, conns);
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

fn document(objects: Vec<Node>, conns: Vec<(i64, i64, Option<&'static str>)>) -> Vec<Node> {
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
        p("ActiveAnimStackName", "KString", "", "").p(""),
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
        Node::new("Takes").c(Node::new("Current").p("")),
    ]
}

/// Bag entries written back as element properties.
fn kept_consumed(bag: &[(String, String)], kept: &KeptProps) -> usize {
    bag.iter().filter(|(k, v)| k.starts_with("fbx:") && k.ends_with(":props") && serde_json::from_str::<serde_json::Value>(v).is_ok() && !kept.entries.contains_key(k)).count()
}
