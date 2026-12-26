//! IR → PMX model (ADR-0064), the inverse of [`crate::read`].
//!
//! The scene is read once into a [`Snap`], mapped onto a [`Model`] and
//! serialised by [`crate::encode::pmx`]. Space: canonical right-handed
//! Y-up metres become MMD left-handed units, `(x, y, z) / scale → (x, y,
//! -z)`, quaternions `(x, y, z, w) → (-x, -y, z, w)`, winding reversed.
//!
//! One skeleton is written (option `skeleton`, by default the first that
//! skins a mesh); every mesh is merged into the one vertex list, skinned
//! meshes with their weights (bind pose baked to the rest pose when they
//! differ), other meshes bound to a bone (their rigid attachment, else the
//! first root bone). Data the importer kept in the extension bag (bone
//! records, materials, morphs, display frames, physics, per-vertex SDEF /
//! QDEF / edge / additional UVs) is written back where it still fits the
//! scene; what was edited is rebuilt from the IR. Everything else is
//! reported.

use crate::model::*;
use crate::read::{DEFAULT_SCALE, MOVE, ROT, cdir, cpos, cquat, ik_limit, principal, same_rot, srgb_to_linear, unique_names};
use bw_math::{
    IDENTITY, Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, add, cross, length, mat4_max_abs_diff, mat4_mul, mat4_transform_point, normalize, quat_conj, quat_mul,
    quat_rotate, quat_slerp, scale, sub,
};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::PI;

// ------------------------------------------------------------------ options

/// Export options (both targets).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Opts {
    /// Metres per MMD unit.
    pub scale: f64,
    /// Text as UTF-8 instead of UTF-16LE.
    pub utf8: bool,
    /// Write PMX 2.1 data (QDEF, flip / impulse morphs, soft bodies) when
    /// the scene has it.
    pub allow_pmx21: bool,
    /// Skeleton index; `None` = the first skeleton that skins a mesh.
    pub skeleton: Option<usize>,
    /// VMD: animation clip index.
    pub clip: usize,
}

impl Default for Opts {
    fn default() -> Self {
        Self { scale: DEFAULT_SCALE, utf8: false, allow_pmx21: false, skeleton: None, clip: 0 }
    }
}

pub(crate) fn parse_opts(json: &str) -> Result<Opts, String> {
    let v: J = serde_json::from_str(json).map_err(|e| format!("options are not JSON: {e}"))?;
    let o = v.as_object().ok_or("options must be a JSON object")?;
    let mut out = Opts::default();
    for (k, v) in o {
        match k.as_str() {
            "scale" => out.scale = v.as_f64().filter(|s| s.is_finite() && *s > 0.0).ok_or("scale must be a positive number (metres per MMD unit)")?,
            "encoding" => {
                out.utf8 = match v.as_str() {
                    Some("utf-16le") => false,
                    Some("utf-8") => true,
                    _ => return Err("encoding must be \"utf-16le\" or \"utf-8\"".into()),
                }
            }
            "allow_pmx21" => out.allow_pmx21 = v.as_bool().ok_or("allow_pmx21 must be true or false")?,
            "skeleton" => {
                let s = v.as_i64().filter(|s| *s >= -1).ok_or("skeleton must be an integer: a skeleton index, or -1 for the first skinning skeleton")?;
                out.skeleton = usize::try_from(s).ok();
            }
            "clip" => out.clip = v.as_u64().and_then(|c| usize::try_from(c).ok()).ok_or("clip must be an animation clip index (an integer >= 0)")?,
            other => return Err(format!("unknown option '{other}' (known: scale, encoding, allow_pmx21, skeleton, clip)")),
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ issues

/// Report entries with per-message counts, emitted in a fixed order.
#[derive(Default)]
pub(crate) struct Issues {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
}

impl Issues {
    pub fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    /// Add `msg` (with `{n}` replaced) when `n > 0`.
    pub fn count(&mut self, n: usize, cat: u32, sev: u32, code: &'static str, msg: &str) {
        if n > 0 {
            self.add(cat, sev, code, msg.replace("{n}", &n.to_string()));
        }
    }
    pub fn emit(&self, mut f: impl FnMut(u32, u32, &str, &str)) {
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            f(*cat, *sev, code, &m);
        }
    }
    /// Move the entries of `other` with one of `codes` into `self`.
    pub fn take_codes(&mut self, other: Issues, codes: &[&str]) {
        for ((code, msg), (cat, sev, n)) in other.entries {
            if codes.contains(&code) {
                self.entries.entry((code, msg)).or_insert((cat, sev, 0)).2 += n;
            }
        }
    }
    #[cfg(test)]
    pub fn codes(&self) -> Vec<&'static str> {
        self.entries.keys().map(|k| k.0).collect()
    }
}

/// Expression members: (morph position, weight).
type Members = Vec<(usize, f32)>;
/// Expression bone offsets: (bone, translation, rotation), canonical space.
type BoneOffsets = Vec<(usize, Vec3, Quat)>;
/// PMX bone morph offsets: (bone, translation, rotation), MMD space.
type BoneMorphOffsets = Vec<(i32, [f32; 3], [f32; 4])>;
/// Vertex morph offsets: (vertex, delta).
type VertexOffsets = Vec<(u32, [f32; 3])>;
/// IK links: (bone, optional (lower, upper) angle limits).
type IkLinkLimits = Vec<(usize, Option<([f32; 3], [f32; 3])>)>;

// ------------------------------------------------------------------ space

fn nz(x: f64) -> f32 {
    let v = x as f32;
    if v == 0.0 { 0.0 } else { v }
}
/// Canonical direction → MMD direction.
pub(crate) fn to_dir(v: Vec3) -> [f32; 3] {
    [nz(v[0]), nz(v[1]), nz(-v[2])]
}
/// Canonical point (metres) → MMD point (units).
pub(crate) fn to_pos(v: Vec3, s: f64) -> [f32; 3] {
    [nz(v[0] / s), nz(v[1] / s), nz(-v[2] / s)]
}
/// Canonical quaternion → MMD quaternion.
pub(crate) fn to_quat(q: Quat) -> [f32; 4] {
    [nz(-q[0]), nz(-q[1]), nz(q[2]), nz(q[3])]
}
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}
fn v64(p: [f32; 3]) -> Vec3 {
    p.map(f64::from)
}
fn near(a: Vec3, b: Vec3, tol: f64) -> bool {
    length(sub(a, b)) <= tol
}
fn trs_m(t: &RigTrs) -> Mat4 {
    Trs { t: t.t, r: t.r, s: t.s }.to_mat4()
}
fn lin(m: &Mat4, v: Vec3) -> Vec3 {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}
fn is_identity(m: &Mat4) -> bool {
    mat4_max_abs_diff(m, &IDENTITY) < 1e-9
}

// ------------------------------------------------------------------ json

fn num(v: &J, k: &str) -> Option<f64> {
    v.get(k).and_then(J::as_f64)
}
fn jf(v: &J) -> f32 {
    v.as_f64().unwrap_or(0.0) as f32
}
fn j3(v: &J) -> Option<[f32; 3]> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    Some([jf(&a[0]), jf(&a[1]), jf(&a[2])])
}
fn jvec(v: &J) -> Option<Vec3> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
}
fn jquat(v: &J) -> Option<Quat> {
    let a = v.as_array().filter(|a| a.len() == 4)?;
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?])
}
fn arr<'j>(v: Option<&'j J>, k: &str) -> &'j [J] {
    v.and_then(|v| v.get(k)).and_then(J::as_array).map_or(&[], Vec::as_slice)
}
/// `{"index": i, ...}` → i.
fn ref_index(v: &J) -> Option<i64> {
    v.get("index").and_then(J::as_i64)
}

// ------------------------------------------------------------------ snapshot

pub(crate) struct SMesh<'a> {
    pub name: String,
    pub pos: &'a [[f32; 3]],
    pub idx: &'a [u32],
    pub normals: Option<&'a [f32]>,
    pub uvs: Vec<Option<&'a [f32]>>,
    pub colors: usize,
    pub tangents: bool,
    pub subs: Vec<(u32, u32, i32)>,
    pub morphs: Vec<MorphInfo<'a>>,
    pub skin: Option<(usize, SkinInfo<'a>)>,
    pub node: Option<usize>,
}

pub(crate) struct SSkel {
    pub name: String,
    pub bones: Vec<BoneInfo>,
    /// Rest world matrix and rotation (skeleton space).
    pub world: Vec<Mat4>,
    pub wr: Vec<Quat>,
    pub node: Option<usize>,
}

impl SSkel {
    fn parent(&self, i: usize) -> Option<usize> {
        usize::try_from(self.bones[i].parent_index).ok().filter(|&p| p < self.bones.len() && p != i)
    }
}

pub(crate) struct SMat {
    pub info: MaterialInfo,
    pub ext: RigMaterialExt,
    pub base: Option<RigTextureDesc>,
    pub other_slots: usize,
}

/// Everything the exporters read, copied once from the host scene.
pub(crate) struct Snap<'a> {
    pub node_world: Vec<Mat4>,
    pub meshes: Vec<SMesh<'a>>,
    pub skels: Vec<SSkel>,
    pub mats: Vec<SMat>,
    pub images: Vec<ImageInfo<'a>>,
    pub ext: Vec<(String, J)>,
    pub rig: J,
    pub bone_recs: HashMap<(usize, usize), J>,
    pub anims: Vec<(String, Vec<ChannelInfo<'a>>)>,
}

impl Snap<'_> {
    pub fn ext(&self, key: &str) -> Option<&J> {
        self.ext.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn rig_list(&self, k: &str) -> &[J] {
        arr(self.rig.get("rig"), k)
    }
}

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let n = nodes.len();
    let mut out: Vec<Option<Mat4>> = vec![None; n];
    for start in 0..n {
        let mut chain = vec![];
        let mut at = start;
        while out[at].is_none() && chain.len() <= n {
            chain.push(at);
            match usize::try_from(nodes[at].parent).ok().filter(|&p| p < n && p != at) {
                Some(p) => at = p,
                None => break,
            }
        }
        for &i in chain.iter().rev() {
            if out[i].is_some() {
                continue;
            }
            let local = trs_m(&nodes[i].local);
            let parent = usize::try_from(nodes[i].parent).ok().filter(|&p| p < n && p != i).and_then(|p| out[p]);
            out[i] = Some(parent.map_or(local, |p| mat4_mul(&p, &local)));
        }
    }
    out.into_iter().map(|m| m.unwrap_or(IDENTITY)).collect()
}

fn skel_worlds(bones: &[BoneInfo]) -> (Vec<Mat4>, Vec<Quat>) {
    let n = bones.len();
    let mut m: Vec<Option<(Mat4, Quat)>> = vec![None; n];
    for start in 0..n {
        let mut chain = vec![];
        let mut at = start;
        while m[at].is_none() && chain.len() <= n {
            chain.push(at);
            match usize::try_from(bones[at].parent_index).ok().filter(|&p| p < n && p != at) {
                Some(p) => at = p,
                None => break,
            }
        }
        for &i in chain.iter().rev() {
            if m[i].is_some() {
                continue;
            }
            let local = trs_m(&bones[i].rest_local);
            let r = bones[i].rest_local.r;
            let parent = usize::try_from(bones[i].parent_index).ok().filter(|&p| p < n && p != i).and_then(|p| m[p]);
            m[i] = Some(match parent {
                Some((pm, pr)) => (mat4_mul(&pm, &local), quat_mul(pr, r)),
                None => (local, r),
            });
        }
    }
    m.into_iter().map(|x| x.unwrap_or((IDENTITY, QUAT_IDENTITY))).unzip()
}

pub(crate) fn snapshot<'a>(r: &SceneReader<'a>) -> Snap<'a> {
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let node_world = node_worlds(&nodes);
    let skels: Vec<SSkel> = (0..r.skeleton_count())
        .map(|k| {
            let (name, n) = r.skeleton(k).unwrap_or_default();
            let bones: Vec<BoneInfo> = (0..n).filter_map(|i| r.bone(k, i)).collect();
            let (world, wr) = skel_worlds(&bones);
            let node = nodes.iter().position(|x| x.skeleton == k as i32);
            SSkel { name, bones, world, wr, node }
        })
        .collect();
    let meshes = (0..r.mesh_count())
        .filter_map(|i| {
            let info = r.mesh(i)?;
            let skin = usize::try_from(info.skin_skeleton).ok().filter(|&s| s < skels.len()).and_then(|s| r.skin(i).map(|k| (s, k)));
            Some(SMesh {
                name: r.mesh_name(i).unwrap_or_default(),
                pos: info.positions,
                idx: info.indices,
                normals: r.vertex_attr(i, RIG_ATTR_NORMAL, 0),
                uvs: (0..info.uv_set_count as u32).map(|s| r.vertex_attr(i, RIG_ATTR_UV, s)).collect(),
                colors: info.color_set_count,
                tangents: r.vertex_attr(i, RIG_ATTR_TANGENT, 0).is_some(),
                subs: (0..info.submesh_count).filter_map(|k| r.submesh(i, k)).collect(),
                morphs: (0..info.morph_count).filter_map(|k| r.morph(i, k)).collect(),
                skin,
                node: nodes.iter().position(|x| x.mesh == i as i32),
            })
        })
        .collect();
    let mats = (0..r.material_count())
        .filter_map(|i| {
            let info = r.material(i)?;
            let other_slots = (1..RIG_TEX_SLOT_COUNT).filter(|&s| r.material_texture(i, s).is_some()).count();
            Some(SMat { info, ext: r.material_ext(i).unwrap_or_default(), base: r.material_texture(i, RIG_TEX_BASE_COLOR), other_slots })
        })
        .collect();
    let images = (0..r.image_count()).filter_map(|i| r.image(i)).collect();
    let ext = (0..r.extension_count()).filter_map(|i| r.extension(i)).map(|(k, j)| (k, serde_json::from_str(&j).unwrap_or(J::Null))).collect();
    let rig: J = r.rig_json().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(J::Null);
    let mut bone_recs = HashMap::new();
    for b in arr(Some(&rig), "bones") {
        if let (Some(s), Some(i)) = (b.get("skeleton").and_then(J::as_u64), b.get("bone").and_then(J::as_u64)) {
            bone_recs.insert((s as usize, i as usize), b.clone());
        }
    }
    let anims = (0..r.animation_count())
        .filter_map(|c| {
            let (name, n) = r.animation(c)?;
            Some((name, (0..n).filter_map(|i| r.anim_channel(c, i)).collect()))
        })
        .collect();
    Snap { node_world, meshes, skels, mats, images, ext, rig, bone_recs, anims }
}

// ------------------------------------------------------------------ plan

/// One written bone.
pub(crate) struct XBone {
    /// IR bone index in the written skeleton; `None` for a bone the
    /// exporter adds (root, IK effector).
    pub ir: Option<usize>,
    /// Rest head (metres) and orientation in export space.
    pub head: Vec3,
    pub w: Quat,
    pub len: f64,
    /// The `pmx:bone` record the importer kept.
    pub bag: Option<J>,
    pub b: Bone,
}

/// The skeleton mapping shared by the PMX and VMD exporters.
pub(crate) struct Plan {
    pub skel: Option<usize>,
    pub bones: Vec<XBone>,
    /// IR bone → written bone.
    pub of_ir: Vec<usize>,
    /// Bag source index (`pmx:bone.index`) → written bone.
    pub src: HashMap<i64, usize>,
    /// Skeleton node rotation and uniform scale.
    pub rn: Quat,
    pub sigma: f64,
    pub s: f64,
    /// (mesh, blend shape) → written morph index.
    pub shape_morph: BTreeMap<(usize, usize), usize>,
    pub morph_names: Vec<String>,
    pub model_name: String,
}

impl Plan {
    fn parent_w(&self, x: usize) -> Quat {
        usize::try_from(self.bones[x].b.parent).ok().and_then(|p| self.bones.get(p)).map_or(self.rn, |p| p.w)
    }
    /// The written bone for a bag `{"index", "name"}` reference.
    fn by_ref(&self, v: &J) -> Option<usize> {
        let i = ref_index(v)?;
        if i < 0 {
            return None;
        }
        self.src.get(&i).copied().or_else(|| v.get("name").and_then(J::as_str).and_then(|n| self.bones.iter().position(|b| b.b.name == n)))
    }
    /// MMD local rotation and offset of IR bone `ir` from its IR local
    /// rotation `l` and translation `t` (ADR-0064, VMD).
    pub fn mmd_key(&self, sk: &SSkel, ir: usize, l: Quat, t: Vec3) -> ([f32; 3], [f32; 4]) {
        let x = self.of_ir[ir];
        let wp = self.parent_w(x);
        let q = quat_mul(wp, quat_mul(l, quat_conj(self.bones[x].w)));
        let d = scale(quat_rotate(wp, sub(t, sk.bones[ir].rest_local.t)), self.sigma);
        (to_pos(d, self.s), to_quat(q))
    }
}

fn skeleton_choice(snap: &Snap, o: &Opts, t: &mut Issues) -> Option<usize> {
    if snap.skels.is_empty() {
        return None;
    }
    let pick = match o.skeleton {
        Some(k) if k < snap.skels.len() => k,
        Some(k) => {
            t.add(
                RIG_CAT_WARNING,
                RIG_SEV_HIGH,
                "PMX_SKELETON_OPTION",
                format!("option 'skeleton' = {k} but the scene has {} skeleton(s); skeleton 0 is written", snap.skels.len()),
            );
            0
        }
        None => snap.meshes.iter().find_map(|m| m.skin.as_ref().map(|s| s.0)).unwrap_or(0),
    };
    let others: Vec<&str> = snap.skels.iter().enumerate().filter(|(k, _)| *k != pick).map(|(_, s)| s.name.as_str()).collect();
    if !others.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "PMX_SKELETON_DROPPED",
            format!("a PMX model has one skeleton; {} other skeleton(s) not written ({}); option 'skeleton' selects", others.len(), others.join(", ")),
        );
    }
    Some(pick)
}

/// PMX names: the IR names, with the importer's uniquifying undone where
/// the bag shows it (`bone_<index>` for an empty name, `<name>_<k>` for a
/// repeated one).
fn bone_names(sk: &SSkel, bags: &[Option<J>]) -> Vec<String> {
    let src = |i: usize| bags[i].as_ref().and_then(|b| b.get("index")).and_then(J::as_i64);
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    (0..names.len())
        .map(|i| {
            let n = names[i];
            let Some(si) = src(i) else { return n.to_string() };
            if n == format!("bone_{si}") {
                return String::new();
            }
            if let Some((base, k)) = n.rsplit_once('_')
                && k.parse::<u32>().is_ok_and(|k| k >= 2)
                && (0..names.len()).any(|j| j != i && names[j] == base && src(j).is_some_and(|sj| sj < si))
            {
                return base.to_string();
            }
            n.to_string()
        })
        .collect()
}

fn translated_bones(snap: &Snap, sk: usize, n: usize) -> Vec<bool> {
    let mut out = vec![false; n];
    for (_, chans) in &snap.anims {
        for c in chans {
            if c.target_kind == RIG_ANIM_TARGET_BONE
                && c.target == sk as i32
                && c.path == RIG_ANIM_PATH_TRANSLATION
                && let Some(e) = usize::try_from(c.bone).ok().and_then(|b| out.get_mut(b))
            {
                *e = true;
            }
        }
    }
    out
}

const BAG_FLAGS: u16 = FLAG_ROTATE | FLAG_TRANSLATE | FLAG_VISIBLE | FLAG_CONTROL | FLAG_AFTER_PHYSICS;

fn new_bone(name: String, name_en: String, pos: [f32; 3], parent: i32, flags: u16) -> Bone {
    Bone {
        name,
        name_en,
        pos,
        parent,
        layer: 0,
        flags,
        tail: Tail::Offset([0.0; 3]),
        append: None,
        fixed_axis: None,
        local_axis: None,
        external_parent: None,
        ik: None,
        pmd: None,
    }
}

/// The written skeleton without constraints: order, names, positions,
/// tails, flags, layers, local axes and external parents.
fn plan_bones(snap: &Snap, o: &Opts, t: &mut Issues) -> Plan {
    let s = o.scale;
    let skel = skeleton_choice(snap, o, t);
    let mut plan = Plan {
        skel,
        bones: vec![],
        of_ir: vec![],
        src: HashMap::new(),
        rn: QUAT_IDENTITY,
        sigma: 1.0,
        s,
        shape_morph: BTreeMap::new(),
        morph_names: vec![],
        model_name: String::new(),
    };
    let Some(k) = skel else { return plan };
    let sk = &snap.skels[k];
    let n = sk.bones.len();
    let nw = sk.node.map_or(IDENTITY, |i| snap.node_world[i]);
    let (ntrs, err) = Trs::from_mat4(&nw);
    let uniform = ntrs.s.iter().all(|c| (c - ntrs.s[0]).abs() <= 1e-9 * ntrs.s[0].abs().max(1.0)) && ntrs.s[0] > 0.0;
    if err > 1e-6 || !uniform {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "PMX_NODE_TRANSFORM_APPROXIMATED",
            format!(
                "the node carrying skeleton '{}' has a non-uniform scale or shear; bone positions keep it, motion uses its rotation and mean scale",
                sk.name
            ),
        );
    }
    plan.rn = ntrs.r;
    plan.sigma = if uniform { ntrs.s[0] } else { ntrs.s.iter().map(|c| c.abs()).sum::<f64>() / 3.0 };
    if sk.bones.iter().any(|b| b.rest_local.s.iter().any(|c| (c - 1.0).abs() > 1e-6)) {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "PMX_BONE_SCALE_DROPPED",
            "MMD bones have no scale: rest-pose bone scales are kept in the bone positions only",
        );
    }
    let bags: Vec<Option<J>> = (0..n).map(|i| snap.bone_recs.get(&(k, i)).and_then(|r| r.get("extensions")).and_then(|e| e.get("pmx:bone")).cloned()).collect();
    let name_en: Vec<Option<String>> = (0..n)
        .map(|i| snap.bone_recs.get(&(k, i)).and_then(|r| r.get("extensions")).and_then(|e| e.get("pmx:name_en")).and_then(J::as_str).map(str::to_string))
        .collect();
    // Source order when the bag numbers every bone exactly once.
    let idx: Vec<Option<i64>> = bags.iter().map(|b| b.as_ref().and_then(|b| b.get("index")).and_then(J::as_i64)).collect();
    let mut order: Vec<usize> = (0..n).collect();
    let distinct: BTreeSet<i64> = idx.iter().flatten().copied().collect();
    if n > 0 && idx.iter().all(Option::is_some) && distinct.len() == n && distinct.iter().copied().eq(0..n as i64) {
        order.sort_by_key(|&i| idx[i]);
    }
    let names = bone_names(sk, &bags);
    let translated = translated_bones(snap, k, n);
    plan.of_ir = vec![0; n];
    for (x, &i) in order.iter().enumerate() {
        plan.of_ir[i] = x;
        if let Some(si) = idx[i] {
            plan.src.insert(si, x);
        }
    }
    for &i in &order {
        let head = mat4_transform_point(&nw, [sk.world[i][12], sk.world[i][13], sk.world[i][14]]);
        let w = quat_mul(plan.rn, sk.wr[i]);
        let parent = sk.parent(i).map_or(-1, |p| plan.of_ir[p] as i32);
        let bag = bags[i].clone();
        let flags = match &bag {
            Some(b) => b.get("flags").and_then(J::as_u64).map_or(FLAG_ROTATE | FLAG_VISIBLE | FLAG_CONTROL, |f| f as u16 & BAG_FLAGS),
            None => FLAG_ROTATE | FLAG_VISIBLE | FLAG_CONTROL | if parent < 0 || translated[i] { FLAG_TRANSLATE } else { 0 },
        };
        let hidden = snap.bone_recs.get(&(k, i)).and_then(|r| r.get("display")).and_then(|d| d.get("hidden")).and_then(J::as_bool).unwrap_or(false);
        let flags = if hidden { flags & !FLAG_VISIBLE } else { flags };
        let en = name_en[i].clone().unwrap_or_else(|| if bag.is_some() { String::new() } else { sk.bones[i].name.clone() });
        let mut b = new_bone(names[i].clone(), en, to_pos(head, s), parent, flags);
        if let Some(bg) = &bag {
            b.layer = bg.get("layer").and_then(J::as_i64).map_or(0, |l| l as i32);
            let f = bg.get("flags").and_then(J::as_u64).unwrap_or(0) as u16;
            if f & FLAG_LOCAL_AXIS != 0
                && let Some(la) = bg.get("local_axis")
                && let (Some(x), Some(z)) = (la.get("x").and_then(j3), la.get("z").and_then(j3))
            {
                b.local_axis = Some((x, z));
                b.flags |= FLAG_LOCAL_AXIS;
            }
            if f & FLAG_EXTERNAL_PARENT != 0
                && let Some(key) = bg.get("external_parent_key").and_then(J::as_i64)
            {
                b.external_parent = Some(key as i32);
                b.flags |= FLAG_EXTERNAL_PARENT;
            }
        }
        plan.bones.push(XBone { ir: Some(i), head, w, len: sk.bones[i].length * plan.sigma, bag, b });
    }
    // Tails.
    for x in 0..plan.bones.len() {
        let tail = tail_of(&plan, x, snap.ext("pmx:model").and_then(|m| num(m, "scale")));
        if matches!(tail, Tail::Bone(_)) {
            plan.bones[x].b.flags |= FLAG_TAIL_IS_BONE;
        }
        plan.bones[x].b.tail = tail;
    }
    // A PMX bone has no orientation: readers derive +Y along the tail (no
    // roll), or take the parent's for a zero tail.
    let mut derived: Vec<Option<Quat>> = vec![None; plan.bones.len()];
    let mut rolled = 0usize;
    for x in 0..plan.bones.len() {
        let mut chain = vec![];
        let mut at = Some(x);
        while let Some(i) = at.filter(|&i| derived[i].is_none() && !chain.contains(&i)) {
            chain.push(i);
            at = usize::try_from(plan.bones[i].b.parent).ok().filter(|&p| p < plan.bones.len());
        }
        for &i in chain.iter().rev() {
            let xb = &plan.bones[i];
            let v = match xb.b.tail {
                Tail::Offset(o) => scale(cdir(o), s),
                Tail::Bone(j) => usize::try_from(j).ok().and_then(|j| plan.bones.get(j)).map_or([0.0; 3], |j| sub(j.head, xb.head)),
            };
            let pa = usize::try_from(xb.b.parent).ok().and_then(|p| derived.get(p).copied().flatten()).unwrap_or(QUAT_IDENTITY);
            derived[i] = Some(if length(v) > 1e-9 { bw_math::quat_from_to([0.0, 1.0, 0.0], v) } else { pa });
        }
        if derived[x].is_some_and(|a| !same_rot(a, plan.bones[x].w)) {
            rolled += 1;
        }
    }
    t.count(
        rolled,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "PMX_BONE_ORIENTATION_DROPPED",
        "{n} bone(s) oriented other than +Y along the tail (a roll, or a tail off the bone axis): PMX stores no bone orientation, so readers derive it from the tail; skin, morphs and VMD motion are written so the deformation is unchanged",
    );
    plan
}

fn tail_of(plan: &Plan, x: usize, bag_scale: Option<f64>) -> Tail {
    let xb = &plan.bones[x];
    let s = plan.s;
    let vec = quat_rotate(xb.w, [0.0, xb.len, 0.0]);
    let off = to_dir(scale(vec, 1.0 / s));
    let tol = 1e-4 * xb.len.max(1e-6) + 1e-9;
    if let Some(bag) = &xb.bag {
        let tail = bag.get("tail");
        let zero_ok = || {
            // The importer gave a tail-less bone its parent's orientation and one MMD unit.
            bag_scale.is_some_and(|bs| (xb.len - bs * plan.sigma).abs() <= 1e-9 * bs.max(1.0)) && same_rot(xb.w, plan.parent_w(x))
        };
        if let Some(o) = tail.and_then(|t| t.get("offset")).and_then(j3) {
            if o == [0.0; 3] && zero_ok() {
                return Tail::Offset([0.0; 3]);
            }
            if near(scale(cdir(o), s), vec, tol) {
                return Tail::Offset(o);
            }
        }
        if let Some(r) = tail.and_then(|t| t.get("bone")) {
            if ref_index(r) == Some(-1) && zero_ok() {
                return Tail::Bone(-1);
            }
            if let Some(j) = plan.by_ref(r)
                && j != x
            {
                let d = sub(plan.bones[j].head, xb.head);
                // A tail bone at the head (an IK bone on its target) is a zero tail.
                if near(d, vec, tol) || (length(d) <= 1e-6 * s && zero_ok()) {
                    return Tail::Bone(j as i32);
                }
            }
        }
    } else if xb.len > 0.0 {
        // A child at the tail: MMD's usual connected bone.
        if let Some(j) = (0..plan.bones.len()).find(|&j| j != x && plan.bones[j].b.parent == x as i32 && near(sub(plan.bones[j].head, xb.head), vec, tol)) {
            return Tail::Bone(j as i32);
        }
    }
    Tail::Offset(off)
}

// ------------------------------------------------------------------ constraints

const IK_DEFAULT_LOOPS: i32 = 40;

/// An IR limit (`limit_rotation` or `hinge`, bone-local) as MMD IK link
/// limits (the inverse of [`crate::read::ik_limit`]); `None` when an axis
/// of the bone frame is not along a world axis.
fn link_limits(kind: &J, w: Quat) -> Option<([f32; 3], [f32; 3])> {
    let e = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let range = |v: &J| -> Option<(f64, f64)> { Some((num(v, "min")?, num(v, "max")?)) };
    let mut world = [(-PI, PI); 3];
    match kind.get("type").and_then(J::as_str)? {
        "limit_rotation" => {
            let axes = arr(Some(kind), "axes");
            for (j, &ej) in e.iter().enumerate() {
                let Some((mn, mx)) = axes.get(j).and_then(range) else { continue };
                let (k, sg) = principal(quat_rotate(w, ej))?;
                world[k] = if sg > 0.0 { (mn, mx) } else { (-mx, -mn) };
            }
        }
        "hinge" => {
            let axis = normalize(kind.get("axis").and_then(jvec)?)?;
            let (k, sg) = principal(quat_rotate(w, axis))?;
            let (mn, mx) = kind.get("limits").and_then(range).unwrap_or((-PI, PI));
            world = [(0.0, 0.0); 3];
            world[k] = if sg > 0.0 { (mn, mx) } else { (-mx, -mn) };
        }
        _ => return None,
    }
    let lo = [nz(-world[0].1), nz(-world[1].1), nz(world[2].0)];
    let hi = [nz(-world[0].0), nz(-world[1].0), nz(world[2].1)];
    Some((lo, hi))
}

struct Con<'j> {
    j: &'j J,
    ty: &'j str,
    owner: usize,
}

fn props<'j>(c: &'j J, k: &str) -> Option<&'j J> {
    c.get("properties").and_then(|p| p.get(k))
}

fn bone_target(v: Option<&J>, k: usize) -> Option<usize> {
    let v = v?;
    (v.get("kind").and_then(J::as_str) == Some("bone") && v.get("skeleton").and_then(J::as_u64) == Some(k as u64))
        .then(|| v.get("bone").and_then(J::as_u64).map(|b| b as usize))
        .flatten()
}

/// IK, IK link limits, fixed axes and append bones from the rig
/// constraints, then what the bag kept that the importer could not map.
fn plan_constraints(snap: &Snap, plan: &mut Plan, t: &mut Issues) {
    let Some(k) = plan.skel else {
        t.count(
            snap.rig_list("constraints").len(),
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "EXPORT_CONSTRAINTS_DROPPED",
            "{n} constraint(s) not written: no skeleton is written",
        );
        return;
    };
    let nb = snap.skels[k].bones.len();
    let mut dropped: BTreeMap<String, usize> = BTreeMap::new();
    let drop = |d: &mut BTreeMap<String, usize>, why: &str| *d.entry(why.to_string()).or_default() += 1;
    let mut cons: Vec<Con> = vec![];
    for c in snap.rig_list("constraints") {
        let ty = c.get("kind").and_then(|k| k.get("type")).and_then(J::as_str).unwrap_or("unknown");
        let owner = c.get("owner").filter(|o| o.get("skeleton").and_then(J::as_u64) == Some(k as u64)).and_then(|o| o.get("bone")).and_then(J::as_u64);
        let Some(owner) = owner.map(|b| b as usize).filter(|&b| b < nb) else {
            drop(&mut dropped, &format!("{ty} (owner not in the written skeleton)"));
            continue;
        };
        if c.get("enabled").and_then(J::as_bool) == Some(false) {
            drop(&mut dropped, &format!("{ty} (disabled)"));
            continue;
        }
        cons.push(Con { j: c, ty, owner });
    }
    let x_of = |plan: &Plan, b: usize| plan.of_ir[b];
    let mut used = vec![false; cons.len()];
    let mut ik_bones: Vec<usize> = vec![];
    // ---- IK solvers
    for (ci, c) in cons.iter().enumerate() {
        if !matches!(c.ty, "ccd" | "two_bone_ik" | "fabrik") {
            continue;
        }
        used[ci] = true;
        let kind = &c.j["kind"];
        let chain_len = if c.ty == "two_bone_ik" { 2 } else { kind.get("chain_len").and_then(J::as_u64).unwrap_or(2).max(1) as usize };
        let mut links = vec![];
        let mut at = Some(x_of(plan, c.owner));
        while links.len() < chain_len {
            let Some(x) = at else { break };
            links.push(x);
            at = usize::try_from(plan.bones[x].b.parent).ok();
        }
        let Some(goal) = bone_target(kind.get("target"), k).filter(|&b| b < nb).map(|b| x_of(plan, b)) else {
            drop(&mut dropped, &format!("{} (target is not a bone of the written skeleton; a PMX IK bone is a bone)", c.ty));
            continue;
        };
        if links.len() < chain_len {
            drop(&mut dropped, &format!("{} (chain longer than the bone's ancestry)", c.ty));
            continue;
        }
        if links.contains(&goal) {
            drop(&mut dropped, &format!("{} (the target bone is in its own chain)", c.ty));
            continue;
        }
        if plan.bones[goal].b.ik.is_some() {
            drop(&mut dropped, &format!("{} (a second IK solver on the same target bone)", c.ty));
            continue;
        }
        let owner_x = links[0];
        let ob = &plan.bones[owner_x];
        let tip = add(ob.head, quat_rotate(ob.w, [0.0, ob.len, 0.0]));
        let named = props(c.j, "pmx:target").and_then(J::as_str).and_then(|n| {
            (0..plan.bones.len()).find(|&x| plan.bones[x].ir.is_some_and(|i| snap.skels[k].bones[i].name == n) && x != goal && !links.contains(&x))
        });
        let tol = 1e-4 * ob.len.max(1e-6) + 1e-9;
        let child = || (0..plan.bones.len()).find(|&x| plan.bones[x].b.parent == owner_x as i32 && x != goal && near(plan.bones[x].head, tip, tol));
        let eff = match named.or_else(child) {
            Some(e) => e,
            None => {
                let name = format!("{}_tip", plan.bones[owner_x].b.name);
                let mut b = new_bone(name.clone(), name, to_pos(tip, plan.s), owner_x as i32, FLAG_ROTATE);
                b.layer = plan.bones[owner_x].b.layer;
                plan.bones.push(XBone { ir: None, head: tip, w: plan.bones[owner_x].w, len: 0.0, bag: None, b });
                t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "PMX_IK_EFFECTOR_ADDED",
                    "a PMX IK moves an effector bone's head: a hidden '<bone>_tip' bone is added at the tail of the IK chain's first bone",
                );
                plan.bones.len() - 1
            }
        };
        let bag_ik = plan.bones[goal].bag.as_ref().and_then(|b| b.get("ik")).cloned();
        let (loops, limit_angle) = match c.ty {
            "ccd" => {
                let it = kind.get("iterations").and_then(J::as_i64).unwrap_or(i64::from(IK_DEFAULT_LOOPS)) as i32;
                let bag_loops = bag_ik.as_ref().and_then(|b| b.get("loops")).and_then(J::as_i64).map(|l| l as i32).filter(|l| (*l).clamp(1, 1000) == it);
                let angle = props(c.j, "pmx:limit_angle").and_then(J::as_f64).map_or(PI as f32, |a| a as f32);
                if props(c.j, "pmx:limit_angle").is_none() {
                    t.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_INFO,
                        "PMX_IK_WRITTEN",
                        "CCD constraints are PMX IK (loops = iterations); without a kept pmx:limit_angle the per-iteration limit is pi (no limit, as the IR solver)",
                    );
                }
                (bag_loops.unwrap_or(it.max(1)), angle)
            }
            _ => {
                t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "PMX_IK_APPROXIMATED",
                    format!(
                        "{} constraints are written as PMX (CCD) IK with {IK_DEFAULT_LOOPS} loops and a limit angle of pi; poles and tolerances are not written",
                        if c.ty == "fabrik" { "FABRIK" } else { "two-bone IK" }
                    ),
                );
                (IK_DEFAULT_LOOPS, PI as f32)
            }
        };
        if c.ty == "two_bone_ik" && kind.get("pole").is_some_and(|p| !p.is_null()) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_IK_POLE_DROPPED", "two-bone IK pole targets have no PMX equivalent; not written");
        }
        if num(c.j, "influence").is_some_and(|f| f < 1.0) {
            t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "PMX_IK_INFLUENCE_DROPPED",
                "PMX IK has no influence: IK constraints with influence below 1 are written at full influence",
            );
        }
        let b = &mut plan.bones[goal].b;
        b.ik = Some(Ik { target: eff as i32, loops, limit_angle, links: links.iter().map(|&l| IkLink { bone: l as i32, limits: None }).collect() });
        b.flags |= FLAG_IK;
        ik_bones.push(goal);
    }
    // ---- limits and hinges
    let mut fixed = 0usize;
    for (ci, c) in cons.iter().enumerate() {
        if !matches!(c.ty, "limit_rotation" | "hinge") {
            continue;
        }
        used[ci] = true;
        let x = x_of(plan, c.owner);
        let named_ik = props(c.j, "pmx:ik").and_then(J::as_str);
        let bag_fixed = plan.bones[x].bag.as_ref().and_then(|b| b.get("flags")).and_then(J::as_u64).is_some_and(|f| f as u16 & FLAG_FIXED_AXIS != 0);
        let ik_of = ik_bones
            .iter()
            .copied()
            .filter(|&g| plan.bones[g].b.ik.as_ref().is_some_and(|ik| ik.links.iter().any(|l| l.bone == x as i32)))
            .min_by_key(|&g| (named_ik.is_none_or(|n| plan.bones[g].ir.is_none_or(|i| snap.skels[k].bones[i].name != n)), g));
        let as_link = ik_of.filter(|_| c.ty == "limit_rotation" || named_ik.is_some() || !bag_fixed);
        if let Some(g) = as_link {
            match link_limits(&c.j["kind"], plan.bones[x].w) {
                Some(lim) => {
                    if let Some(l) = plan.bones[g].b.ik.as_mut().and_then(|ik| ik.links.iter_mut().find(|l| l.bone == x as i32)) {
                        l.limits = Some(lim);
                    }
                    t.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_INFO,
                        "PMX_IK_LIMIT_WRITTEN",
                        "limit and hinge constraints on IK chain bones are PMX IK link angle limits",
                    );
                }
                None => drop(&mut dropped, &format!("{} (IK link limit about axes that are not world axes)", c.ty)),
            }
            continue;
        }
        if c.ty == "limit_rotation" {
            drop(&mut dropped, "limit_rotation (PMX limits rotation only on IK chain bones)");
            continue;
        }
        // A hinge off an IK chain: a fixed-axis bone.
        let kind = &c.j["kind"];
        let Some(world) = kind.get("axis").and_then(jvec).and_then(normalize).map(|a| quat_rotate(plan.bones[x].w, a)) else {
            drop(&mut dropped, "hinge (zero axis)");
            continue;
        };
        let bag_axis =
            plan.bones[x].bag.as_ref().and_then(|b| b.get("fixed_axis")).and_then(j3).filter(|a| normalize(cdir(*a)).is_some_and(|d| near(d, world, 1e-6)));
        let b = &mut plan.bones[x].b;
        b.fixed_axis = Some(bag_axis.unwrap_or_else(|| to_dir(world)));
        b.flags |= FLAG_FIXED_AXIS;
        fixed += 1;
        if kind.get("limits").is_some_and(|l| !l.is_null()) || num(kind, "spring").is_some_and(|v| v != 0.0) || num(kind, "damping").is_some_and(|v| v != 0.0) {
            t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "PMX_FIXED_AXIS_LIMITS_DROPPED",
                "fixed-axis bones have no angle limits, spring or damping; hinge limits not written",
            );
        }
    }
    t.count(fixed, RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_FIXED_AXIS_WRITTEN", "{n} hinge constraint(s) written as fixed-axis bones");
    // ---- drivers → append
    struct Drv {
        fam: usize,
        src: usize,
        own_ch: usize,
        src_ch: usize,
        ratio: f64,
        exact: bool,
    }
    let mut per: BTreeMap<usize, Vec<Drv>> = BTreeMap::new();
    for (ci, c) in cons.iter().enumerate() {
        if c.ty != "driver" {
            continue;
        }
        used[ci] = true;
        let kind = &c.j["kind"];
        let src = kind.get("source");
        let src_bone = (src.and_then(|s| s.get("kind")).and_then(J::as_str) == Some("bone")
            && src.and_then(|s| s.get("skeleton")).and_then(J::as_u64) == Some(k as u64))
        .then(|| src.and_then(|s| s.get("bone")).and_then(J::as_u64))
        .flatten()
        .map(|b| b as usize)
        .filter(|&b| b < nb && b != c.owner);
        let ch = |v: Option<&J>| -> Option<(usize, usize)> {
            let n = v?.as_str()?;
            ROT.iter().position(|c| *c == n).map(|i| (0, i)).or_else(|| MOVE.iter().position(|c| *c == n).map(|i| (1, i)))
        };
        let (Some(sb), Some((fo, own_ch)), Some((fs, src_ch))) = (src_bone, ch(kind.get("channel")), ch(src.and_then(|s| s.get("channel")))) else {
            drop(&mut dropped, "driver (source is not a bone of the written skeleton, or a scale channel)");
            continue;
        };
        if fo != fs {
            drop(&mut dropped, "driver (drives a rotation from a translation or the reverse)");
            continue;
        }
        let ratio = num(kind, "ratio").unwrap_or(1.0) * num(c.j, "influence").unwrap_or(1.0);
        let exact = num(kind, "offset").unwrap_or(0.0) == 0.0 && kind.get("clamp").is_none_or(J::is_null) && num(c.j, "influence").unwrap_or(1.0) == 1.0;
        per.entry(c.owner).or_default().push(Drv { fam: fo, src: sb, own_ch, src_ch, ratio, exact });
    }
    let mut appended = 0usize;
    for (owner, ds) in per {
        let x = x_of(plan, owner);
        let mut chosen: Option<(usize, f64)> = None;
        for fam in 0..2 {
            let fd: Vec<&Drv> = ds.iter().filter(|d| d.fam == fam).collect();
            let Some(first) = fd.first() else { continue };
            let src = chosen.map_or(first.src, |c| c.0);
            let same: Vec<&&Drv> = fd.iter().filter(|d| d.src == src).collect();
            if same.is_empty() || chosen.is_some_and(|c| (same[0].ratio - c.1).abs() > 1e-12) {
                drop(&mut dropped, "driver (PMX appends rotation and translation from one bone with one ratio)");
                continue;
            }
            let ratio = same[0].ratio;
            let chans: BTreeSet<usize> = same.iter().filter(|d| d.own_ch == d.src_ch).map(|d| d.own_ch).collect();
            let sx = x_of(plan, src);
            let frames = if fam == 0 { same_rot(plan.bones[x].w, plan.bones[sx].w) } else { same_rot(plan.parent_w(x), plan.parent_w(sx)) };
            let exact = chans.len() == 3 && same.len() == 3 && same.iter().all(|d| d.exact && (d.ratio - ratio).abs() <= 1e-12) && frames;
            if !exact {
                t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "PMX_APPEND_APPROXIMATED",
                    "drivers are PMX append bones: the whole rotation or translation of the source times one ratio; drivers of single channels, with offsets, clamps, mixed ratios or between differently oriented bones are approximated",
                );
            }
            let rest = fd.len() - same.len();
            for _ in 0..rest {
                drop(&mut dropped, "driver (a second source bone for the same bone)");
            }
            let b = &mut plan.bones[x].b;
            b.flags |= if fam == 0 { FLAG_APPEND_ROTATE } else { FLAG_APPEND_TRANSLATE };
            b.append = Some((sx as i32, ratio as f32));
            chosen = Some((src, ratio));
            appended += 1;
        }
    }
    t.count(appended, RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_APPEND_WRITTEN", "driver constraints written as {n} PMX append rotation / translation(s)");
    for (ci, c) in cons.iter().enumerate() {
        if !used[ci] {
            drop(&mut dropped, &format!("{} (no PMX equivalent)", c.ty));
        }
    }
    restore_bag_rig(plan, t);
    let total: usize = dropped.values().sum();
    if total > 0 {
        let list: Vec<String> = dropped.iter().map(|(w, n)| format!("{n} {w}")).collect();
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "EXPORT_CONSTRAINTS_DROPPED",
            format!("{total} constraint(s) not written: {}; PMX has IK, IK link limits, fixed axes and append bones", list.join(", ")),
        );
    }
    let opaque = snap.rig_list("opaque_constraints").len();
    t.count(
        opaque,
        RIG_CAT_DROPPED,
        RIG_SEV_HIGH,
        "EXPORT_OPAQUE_CONSTRAINTS_DROPPED",
        "{n} opaque constraint record(s): the PMX exporter has no place for them",
    );
}

/// Bag records the importer could not map to constraints (local append,
/// append between differently oriented bones, IK that is not a parent
/// chain, IK limits off the world axes): written back as kept.
fn restore_bag_rig(plan: &mut Plan, t: &mut Issues) {
    let n = plan.bones.len();
    let mut restored = 0usize;
    let mut lost = 0usize;
    for x in 0..n {
        let Some(bag) = plan.bones[x].bag.clone() else { continue };
        let flags = bag.get("flags").and_then(J::as_u64).unwrap_or(0) as u16;
        // Append.
        let fam = flags & (FLAG_APPEND_ROTATE | FLAG_APPEND_TRANSLATE);
        if fam != 0
            && plan.bones[x].b.append.is_none()
            && let Some(ap) = bag.get("append")
        {
            match ap.get("bone").and_then(|r| plan.by_ref(r)).filter(|&s| s != x) {
                Some(sx) => {
                    let local = flags & FLAG_APPEND_LOCAL != 0;
                    let frames_differ = (fam & FLAG_APPEND_ROTATE != 0 && !same_rot(plan.bones[x].w, plan.bones[sx].w))
                        || (fam & FLAG_APPEND_TRANSLATE != 0 && !same_rot(plan.parent_w(x), plan.parent_w(sx)));
                    if local || frames_differ {
                        let b = &mut plan.bones[x].b;
                        b.append = Some((sx as i32, ap.get("ratio").map_or(1.0, jf)));
                        b.flags |= fam | (flags & FLAG_APPEND_LOCAL);
                        restored += 1;
                    }
                }
                None => lost += 1,
            }
        }
        // IK the importer could not map.
        if plan.bones[x].b.ik.is_none()
            && let Some(ik) = bag.get("ik")
        {
            let links: Option<IkLinkLimits> = arr(Some(ik), "links")
                .iter()
                .map(|l| {
                    let b = l.get("bone").and_then(|r| plan.by_ref(r))?;
                    let lim = match (l.get("lower").and_then(j3), l.get("upper").and_then(j3)) {
                        (Some(a), Some(b)) => Some((a, b)),
                        _ => None,
                    };
                    Some((b, lim))
                })
                .collect();
            let target = ik.get("target").and_then(|r| plan.by_ref(r));
            match (links, target) {
                (Some(links), Some(target)) => {
                    let chain = !links.is_empty() && !links.iter().any(|l| l.0 == x) && links.windows(2).all(|w| plan.bones[w[0].0].b.parent == w[1].0 as i32);
                    if !chain {
                        plan.bones[x].b.ik = Some(Ik {
                            target: target as i32,
                            loops: ik.get("loops").and_then(J::as_i64).unwrap_or(i64::from(IK_DEFAULT_LOOPS)) as i32,
                            limit_angle: ik.get("limit_angle").map_or(PI as f32, jf),
                            links: links.into_iter().map(|(b, limits)| IkLink { bone: b as i32, limits }).collect(),
                        });
                        plan.bones[x].b.flags |= FLAG_IK;
                        restored += 1;
                    }
                }
                _ => lost += 1,
            }
        }
        // IK link limits the importer could not map.
        let Some(ik_bag) = bag.get("ik") else { continue };
        let Some(ik) = plan.bones[x].b.ik.clone() else { continue };
        let mut ik = ik;
        for l in &mut ik.links {
            if l.limits.is_some() {
                continue;
            }
            let lb = l.bone as usize;
            let rec = arr(Some(ik_bag), "links").iter().find(|r| r.get("bone").and_then(|v| plan.by_ref(v)) == Some(lb));
            if let Some(rec) = rec
                && let (Some(lo), Some(hi)) = (rec.get("lower").and_then(j3), rec.get("upper").and_then(j3))
                && ik_limit(lo, hi, plan.bones[lb].w).is_err()
            {
                l.limits = Some((lo, hi));
                restored += 1;
            }
        }
        plan.bones[x].b.ik = Some(ik);
    }
    t.count(
        restored,
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "PMX_BONE_RECORD_RESTORED",
        "{n} append / IK record(s) the importer kept in pmx:bone (local append, unmappable IK or limits) written back",
    );
    t.count(lost, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_BONE_RECORD_DROPPED", "{n} kept append / IK record(s) name bones that no longer exist; not written");
}

/// The rig data PMX has no place for (ADR-0053: a v3 exporter reports it;
/// codes as the host's `report_unexposed_for`).
fn rig_drops(snap: &Snap, plan: &Plan, t: &mut Issues) {
    let recs: Vec<&J> = snap.bone_recs.values().collect();
    let count = |f: &dyn Fn(&J) -> bool| recs.iter().filter(|b| f(b)).count();
    let some = |b: &J, k: &str| b.get(k).is_some_and(|v| !v.is_null());
    let display_lost = |b: &J| match b.get("display") {
        None | Some(J::Null) => false,
        Some(d) => {
            d.get("shape").and_then(J::as_str).unwrap_or("octahedral") != "octahedral"
                || d.get("color").is_some_and(|c| !c.is_null())
                || num(d, "size").unwrap_or(1.0) != 1.0
                || d.get("custom").and_then(J::as_array).is_some_and(|a| !a.is_empty())
        }
    };
    let foreign = |b: &J| b.get("extensions").and_then(J::as_object).is_some_and(|e| e.keys().any(|k| k != "pmx:bone" && k != "pmx:name_en"));
    let tags = |b: &J| {
        b.get("semantic_tags").and_then(J::as_array).is_some_and(|a| !a.is_empty())
            || b.get("standard_map").and_then(J::as_object).is_some_and(|m| !m.is_empty())
    };
    let r = snap.rig.get("rig");
    let symmetry = r.and_then(|r| r.get("symmetry")).is_some_and(|s| {
        let normal = s.get("normal").is_none_or(|n| jvec(n) == Some([1.0, 0.0, 0.0]));
        !(normal
            && num(s, "offset").unwrap_or(0.0) == 0.0
            && num(s, "tolerance").unwrap_or(1e-3) == 1e-3
            && !s.get("linked").and_then(J::as_bool).unwrap_or(false))
    });
    let rigid_lost = arr(r, "rigid")
        .iter()
        .filter(|e| !(e.get("island").is_none_or(J::is_null) && plan.skel.is_some_and(|k| e.get("skeleton").and_then(J::as_u64) == Some(k as u64))))
        .count();
    let items: [(&'static str, usize, &str); 10] = [
        ("EXPORT_BONE_ENVELOPES_DROPPED", count(&|b| some(b, "envelope")), "bone envelope(s)"),
        ("EXPORT_RIGID_ATTACHMENTS_DROPPED", rigid_lost, "rigid attachment(s) of mesh islands or to other skeletons"),
        ("EXPORT_SYMMETRY_DROPPED", usize::from(symmetry), "custom symmetry setting"),
        ("EXPORT_SELECTION_SETS_DROPPED", arr(r, "selection_sets").len(), "selection set(s)"),
        ("EXPORT_BONE_SIDE_DROPPED", count(&|b| b.get("side").and_then(J::as_str).is_some_and(|s| s != "none")), "bone side label(s)"),
        ("EXPORT_BONE_TAGS_DROPPED", count(&tags), "bone(s) with semantic tags or standard mappings"),
        ("EXPORT_BONE_LIMITS_DROPPED", count(&|b| some(b, "limits")), "bone joint limit(s) (PMX limits rotation per axis on IK chain bones only)"),
        ("EXPORT_BONE_PARTNERS_DROPPED", count(&|b| some(b, "symmetry_partner")), "bone symmetry partner link(s)"),
        ("EXPORT_BONE_DISPLAY_DROPPED", count(&display_lost), "bone display setting(s) (shapes, colours, sizes; collections become display frames)"),
        ("EXPORT_BONE_PROPERTIES_DROPPED", count(&foreign), "bone(s) with plugin properties other than pmx:bone / pmx:name_en"),
    ];
    for (code, n, what) in items {
        t.count(n, RIG_CAT_DROPPED, RIG_SEV_HIGH, code, &format!("{{n}} {what}: the PMX exporter has no place for them"));
    }
    t.count(
        arr(r, "attributes").len(),
        RIG_CAT_DROPPED,
        RIG_SEV_HIGH,
        "EXPORT_ATTRIBUTES_DROPPED",
        "{n} rig attribute(s): the PMX exporter has no place for them",
    );
}

// ------------------------------------------------------------------ mesh

struct Merged {
    vertices: Vec<Vertex>,
    /// Per material bucket (IR material index, -1 last): triangle indices.
    buckets: BTreeMap<i64, Vec<u32>>,
    /// (IR mesh, first written vertex)
    meshes: Vec<(usize, u32)>,
    add_uv: u8,
}

fn bucket_key(m: i32) -> i64 {
    if m < 0 { i64::MAX } else { i64::from(m) }
}

fn bag_vertex_ok(snap: &Snap, meshes: &[usize]) -> bool {
    if snap.ext("pmx:model").is_none() || meshes.len() != 1 {
        return false;
    }
    let nv = snap.meshes[meshes[0]].pos.len();
    let len_ok = |k: &str| snap.ext(k).and_then(J::as_array).is_none_or(|a| a.len() == nv);
    let auv_ok = snap.ext("pmx:additional_uv").and_then(J::as_array).is_none_or(|sets| sets.iter().all(|s| s.as_array().is_some_and(|a| a.len() == nv)));
    len_ok("pmx:edge_scale") && len_ok("pmx:pmd_edge_flag") && auv_ok
}

/// Influences of vertex `v` as written bone indices, normalised.
fn deform_of(list: &mut Vec<(i32, f32)>, trimmed: &mut usize) -> Deform {
    if list.len() > 4 {
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        list.truncate(4);
        *trimmed += 1;
    }
    // The importer divides the weights it reads by their f32 sum. Write a
    // fixed point of that read (weights it gives back unchanged), so a
    // re-export is byte-identical.
    let mut w: Vec<f32> = list.iter().map(|e| e.1).collect();
    for _ in 0..8 {
        let read: Vec<f32> = match w.len() {
            2 => vec![w[0], 1.0 - w[0]],
            _ => w.clone(),
        };
        let sum: f32 = read.iter().sum();
        let back: Vec<f32> = read.iter().map(|x| x / sum).collect();
        if back == w {
            break;
        }
        w = back;
    }
    match list.len() {
        1 => Deform::Bdef1(list[0].0),
        2 => Deform::Bdef2([list[0].0, list[1].0], w[0]),
        n => {
            let mut b = [0i32; 4];
            let mut x = [0f32; 4];
            for k in 0..n {
                b[k] = list[k].0;
                x[k] = w[k];
            }
            Deform::Bdef4(b, x)
        }
    }
}

fn merge_meshes(snap: &Snap, plan: &mut Plan, o: &Opts, t: &mut Issues) -> Merged {
    let s = o.scale;
    let skel = plan.skel;
    let mut out = Merged { vertices: vec![], buckets: BTreeMap::new(), meshes: vec![], add_uv: 0 };
    if snap.meshes.is_empty() {
        return out;
    }
    let included: Vec<usize> = (0..snap.meshes.len()).filter(|&i| !snap.meshes[i].pos.is_empty()).collect();
    if included.is_empty() {
        return out;
    }
    // A model with vertices needs a bone.
    if plan.bones.is_empty() {
        plan.bones.push(XBone {
            ir: None,
            head: [0.0; 3],
            w: QUAT_IDENTITY,
            len: s,
            bag: None,
            b: {
                let mut b = new_bone("Root".into(), "Root".into(), [0.0; 3], -1, FLAG_ROTATE | FLAG_TRANSLATE | FLAG_VISIBLE | FLAG_CONTROL);
                b.tail = Tail::Offset([0.0, 1.0, 0.0]);
                b
            },
        });
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "PMX_ROOT_BONE_ADDED",
            "the scene has no skeleton: every vertex is bound to an added bone 'Root' (PMX vertices need a bone)",
        );
    }
    let root = plan.bones.iter().position(|b| b.b.parent < 0).unwrap_or(0) as i32;
    let bag_ok = bag_vertex_ok(snap, &included);
    let rigid: HashMap<usize, usize> = arr(snap.rig.get("rig"), "rigid")
        .iter()
        .filter(|e| e.get("island").is_none_or(J::is_null) && skel.is_some_and(|k| e.get("skeleton").and_then(J::as_u64) == Some(k as u64)))
        .filter_map(|e| Some((e.get("mesh")?.as_u64()? as usize, e.get("bone")?.as_u64()? as usize)))
        .collect();
    let sdef: HashMap<usize, &J> = if bag_ok {
        snap.ext("pmx:sdef").and_then(J::as_array).into_iter().flatten().filter_map(|e| Some((e.get("vertex")?.as_u64()? as usize, e))).collect()
    } else {
        HashMap::new()
    };
    let qdef: BTreeSet<usize> = if bag_ok {
        snap.ext("pmx:qdef").and_then(J::as_array).into_iter().flatten().filter_map(|v| v.as_u64().map(|v| v as usize)).collect()
    } else {
        BTreeSet::new()
    };
    let bag_s = snap.ext("pmx:model").and_then(|m| num(m, "scale")).unwrap_or(s);
    let sdef_k = (bag_s / s) as f32;
    let edge: Option<Vec<f32>> = if bag_ok {
        snap.ext("pmx:edge_scale")
            .and_then(J::as_array)
            .map(|a| a.iter().map(jf).collect())
            .or_else(|| snap.ext("pmx:pmd_edge_flag").and_then(J::as_array).map(|a| a.iter().map(|v| if jf(v) != 0.0 { 0.0 } else { 1.0 }).collect()))
    } else {
        None
    };
    let bag_auv: Vec<Vec<[f32; 4]>> = if bag_ok {
        snap.ext("pmx:additional_uv")
            .and_then(J::as_array)
            .map(|sets| {
                sets.iter()
                    .map(|set| {
                        set.as_array()
                            .map_or(&[][..], Vec::as_slice)
                            .iter()
                            .map(|v| {
                                let a = v.as_array().map_or(&[][..], Vec::as_slice);
                                [0, 1, 2, 3].map(|k| a.get(k).map_or(0.0, jf))
                            })
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    let extra_uv = included.iter().map(|&i| snap.meshes[i].uvs.len().saturating_sub(1)).max().unwrap_or(0);
    let n_auv = (bag_auv.len() + extra_uv).min(4);
    if bag_auv.len() + extra_uv > 4 {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_UV_SET_DROPPED", "PMX holds at most 4 additional UVs; further UV sets not written");
    }
    if extra_uv > 0 {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "PMX_UV_SET_AS_ADDITIONAL_UV",
            "UV sets after the first are PMX additional UVs (u, v, 0, 0), which MMD readers treat as shader data",
        );
    }
    out.add_uv = n_auv as u8;
    let (mut unweighted, mut trimmed, mut bad, mut baked, mut static_bound, mut other_skin, mut misplaced, mut qdef_b4, mut normals_made) =
        (0, 0, 0, 0, 0, 0, 0, 0, 0);
    let skel_node = skel.and_then(|k| snap.skels[k].node);
    for &mi in &included {
        let m = &snap.meshes[mi];
        let base = out.vertices.len() as u32;
        out.meshes.push((mi, base));
        let nw = m.node.map_or(IDENTITY, |i| snap.node_world[i]);
        // Per-vertex affine transform into export space.
        let mut aff: Vec<Option<Mat4>> = vec![None; m.pos.len()];
        let mut infl: Vec<Vec<(i32, f32)>> = vec![vec![]; m.pos.len()];
        match &m.skin {
            Some((sk, skin)) => {
                let sks = &snap.skels[*sk];
                let own = Some(*sk) == skel;
                if !own {
                    other_skin += 1;
                }
                if own && m.node != skel_node && m.node.zip(skel_node).is_none_or(|(a, b)| mat4_max_abs_diff(&snap.node_world[a], &snap.node_world[b]) > 1e-9) {
                    misplaced += 1;
                }
                // Bind → rest per bone (identity when bind = rest).
                let to_rest: Vec<Mat4> =
                    (0..sks.bones.len()).map(|b| skin.inverse_bind_matrices.get(b).map_or(IDENTITY, |ibm| mat4_mul(&sks.world[b], ibm))).collect();
                let rest_eq = to_rest.iter().all(|m| mat4_max_abs_diff(m, &IDENTITY) < 1e-6);
                let mut at = 0usize;
                for v in 0..m.pos.len() {
                    let c = skin.counts.get(v).copied().unwrap_or(0) as usize;
                    let mut blend = [0.0f64; 16];
                    let mut sum = 0.0f64;
                    for j in at..(at + c).min(skin.bones.len()) {
                        let (b, w) = (skin.bones[j] as usize, skin.weights.get(j).copied().unwrap_or(0.0));
                        if b >= sks.bones.len() || !w.is_finite() || w <= 0.0 {
                            bad += 1;
                            continue;
                        }
                        for (e, x) in blend.iter_mut().zip(&to_rest[b]) {
                            *e += f64::from(w) * x;
                        }
                        sum += f64::from(w);
                        if own {
                            let x = plan.of_ir[b] as i32;
                            match infl[v].iter_mut().find(|e| e.0 == x) {
                                Some(e) => e.1 += w,
                                None => infl[v].push((x, w)),
                            }
                        }
                    }
                    at += c;
                    let mut a = if rest_eq || sum <= 0.0 { IDENTITY } else { blend.map(|e| e / sum) };
                    if !rest_eq && sum > 0.0 {
                        baked += 1;
                    }
                    if !is_identity(&nw) {
                        a = mat4_mul(&nw, &a);
                    }
                    aff[v] = (!is_identity(&a)).then_some(a);
                }
            }
            None => {
                let bone = rigid.get(&mi).filter(|&&b| skel.is_some_and(|k| b < snap.skels[k].bones.len())).map(|&b| plan.of_ir[b] as i32);
                if bone.is_none() {
                    static_bound += 1;
                }
                let x = bone.unwrap_or(root);
                for (v, e) in infl.iter_mut().enumerate() {
                    e.push((x, 1.0));
                    aff[v] = (!is_identity(&nw)).then_some(nw);
                }
            }
        }
        // Normals (computed in export space when the mesh has none).
        let mut made: Option<Vec<Vec3>> = None;
        if m.normals.is_none_or(|n| n.len() < m.pos.len() * 3) {
            normals_made += 1;
            let p: Vec<Vec3> = (0..m.pos.len()).map(|v| aff[v].map_or(v64(m.pos[v]), |a| mat4_transform_point(&a, v64(m.pos[v])))).collect();
            let mut acc = vec![[0.0; 3]; m.pos.len()];
            for tri in m.idx.as_chunks::<3>().0 {
                let [a, b, c] = tri.map(|x| x as usize);
                if a.max(b).max(c) >= p.len() {
                    continue;
                }
                let nrm = cross(sub(p[b], p[a]), sub(p[c], p[a]));
                for i in [a, b, c] {
                    acc[i] = add(acc[i], nrm);
                }
            }
            made = Some(acc.into_iter().map(|n| normalize(n).unwrap_or([0.0, 1.0, 0.0])).collect());
        }
        for v in 0..m.pos.len() {
            let p = aff[v].map_or(v64(m.pos[v]), |a| mat4_transform_point(&a, v64(m.pos[v])));
            let n = match &made {
                Some(n) => n[v],
                None => {
                    let nn = m.normals.map_or([0.0, 1.0, 0.0], |n| [f64::from(n[v * 3]), f64::from(n[v * 3 + 1]), f64::from(n[v * 3 + 2])]);
                    normalize(aff[v].map_or(nn, |a| lin(&a, nn))).unwrap_or([0.0, 1.0, 0.0])
                }
            };
            let uv = m.uvs.first().copied().flatten().filter(|u| u.len() >= (v + 1) * 2).map_or([0.0, 0.0], |u| [u[v * 2], u[v * 2 + 1]]);
            let mut add_uv: Vec<[f32; 4]> = bag_auv.iter().map(|set| set.get(v).copied().unwrap_or([0.0; 4])).collect();
            for set in 1..=extra_uv {
                if add_uv.len() >= 4 {
                    break;
                }
                let u = m.uvs.get(set).copied().flatten().filter(|u| u.len() >= (v + 1) * 2).map_or([0.0; 4], |u| [u[v * 2], u[v * 2 + 1], 0.0, 0.0]);
                add_uv.push(u);
            }
            add_uv.resize(n_auv, [0.0; 4]);
            let mut list = std::mem::take(&mut infl[v]);
            let deform = if list.is_empty() {
                unweighted += 1;
                Deform::Bdef1(root)
            } else {
                let d = deform_of(&mut list, &mut trimmed);
                match (d, sdef.get(&v), qdef.contains(&v)) {
                    (Deform::Bdef2(b, w), Some(e), _) => {
                        let g = |k: &str| e.get(k).and_then(j3).map_or([0.0; 3], |p| p.map(|c| c * sdef_k));
                        Deform::Sdef { bones: b, w, c: g("c"), r0: g("r0"), r1: g("r1") }
                    }
                    (d, _, true) if o.allow_pmx21 => match d {
                        Deform::Bdef1(b) => Deform::Qdef([b, 0, 0, 0], [1.0, 0.0, 0.0, 0.0]),
                        Deform::Bdef2(b, w) => Deform::Qdef([b[0], b[1], 0, 0], [w, 1.0 - w, 0.0, 0.0]),
                        Deform::Bdef4(b, w) => Deform::Qdef(b, w),
                        other => other,
                    },
                    (d, _, true) => {
                        qdef_b4 += 1;
                        d
                    }
                    (d, _, _) => d,
                }
            };
            let edge = edge.as_ref().and_then(|e| e.get(v).copied()).unwrap_or(1.0);
            out.vertices.push(Vertex { pos: to_pos(p, s), normal: to_dir(n), uv, add_uv, deform, edge });
        }
        // Triangles per material, winding reversed.
        let mut covered = vec![false; m.idx.len() / 3];
        for &(start, count, mat) in &m.subs {
            let key = if usize::try_from(mat).is_ok_and(|x| x < snap.mats.len()) { bucket_key(mat) } else { i64::MAX };
            let (lo, hi) = (start as usize / 3, ((start + count) as usize / 3).min(covered.len()));
            for (tri, seen) in covered.iter_mut().enumerate().take(hi).skip(lo) {
                if *seen {
                    continue;
                }
                *seen = true;
                let i = &m.idx[tri * 3..tri * 3 + 3];
                if i.iter().all(|&k| (k as usize) < m.pos.len()) {
                    out.buckets.entry(key).or_default().extend([base + i[2], base + i[1], base + i[0]]);
                }
            }
        }
        for (tri, c) in covered.iter().enumerate() {
            if !c {
                let i = &m.idx[tri * 3..tri * 3 + 3];
                if i.iter().all(|&k| (k as usize) < m.pos.len()) {
                    out.buckets.entry(i64::MAX).or_default().extend([base + i[2], base + i[1], base + i[0]]);
                }
            }
        }
        if m.colors > 0 {
            t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "PMX_VERTEX_COLORS_DROPPED", "PMX has no vertex colours; colour sets not written");
        }
        if m.tangents {
            t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "PMX_TANGENTS_DROPPED", "PMX has no tangents; readers derive them");
        }
    }
    if included.len() > 1 {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "PMX_MESHES_MERGED",
            format!("{} meshes merged into the one PMX vertex list (faces grouped by material)", included.len()),
        );
    }
    t.count(
        unweighted,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "PMX_VERTEX_UNWEIGHTED",
        "{n} vertex(es) without a valid influence bound to the first root bone (PMX vertices need a bone)",
    );
    t.count(
        trimmed,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "PMX_INFLUENCES_TRIMMED",
        "{n} vertex(es) with more than 4 influences cut to the 4 largest and renormalised (BDEF4)",
    );
    t.count(bad, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_WEIGHT_INVALID", "{n} influence(s) with a bad bone or a weight <= 0 dropped");
    t.count(baked, RIG_CAT_CONVERTED, RIG_SEV_LOW, "PMX_BIND_POSE_BAKED", "{n} vertex(es) moved from the bind pose to the rest pose (MMD binds at rest)");
    t.count(
        static_bound,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "PMX_STATIC_MESH_BOUND",
        "{n} unskinned mesh(es) bound to the first root bone (PMX vertices need a bone)",
    );
    t.count(
        other_skin,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_HIGH,
        "PMX_SKIN_DROPPED",
        "{n} mesh(es) skinned to a skeleton that is not written: placed at rest and bound to the first root bone",
    );
    t.count(
        misplaced,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_MEDIUM,
        "PMX_NODE_TRANSFORM_APPROXIMATED",
        "{n} skinned mesh(es) sit on a node other than the skeleton's; written where they appear",
    );
    t.count(
        qdef_b4,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_PMX21_FEATURE_DROPPED",
        "{n} QDEF vertex(es) written as BDEF4 (QDEF needs PMX 2.1: option allow_pmx21)",
    );
    t.count(normals_made, RIG_CAT_CONVERTED, RIG_SEV_LOW, "PMX_NORMALS_COMPUTED", "{n} mesh(es) without normals: area-weighted face normals written");
    if !sdef.is_empty() {
        t.add(RIG_CAT_READ, RIG_SEV_INFO, "PMX_SDEF_RESTORED", "SDEF vertices kept in pmx:sdef written back as SDEF");
    }
    out
}

// ------------------------------------------------------------------ materials

/// A file name for texture `img`: its URI's (else its name's) last
/// component with characters Windows forbids replaced, unique in `used`.
fn image_file(img: &ImageInfo, used: &mut BTreeSet<String>) -> String {
    let raw = img.uri.as_deref().filter(|u| !u.starts_with("data:")).unwrap_or(&img.name);
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut name: String = last.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    name = name.trim_start_matches('.').trim().to_string();
    if name.is_empty() {
        name = "texture".into();
    }
    if !name.contains('.') {
        let ext = match img.mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/bmp" => "bmp",
            "image/x-tga" => "tga",
            "image/vnd-ms.dds" => "dds",
            "image/webp" => "webp",
            _ if img.data.starts_with(b"\x89PNG") => "png",
            _ if img.data.starts_with(&[0xFF, 0xD8]) => "jpg",
            _ => "bin",
        };
        name = format!("{name}.{ext}");
    }
    let (stem, ext) = name.rsplit_once('.').map_or((name.clone(), String::new()), |(a, b)| (a.to_string(), format!(".{b}")));
    let mut cand = name.clone();
    let mut k = 2;
    while used.contains(&cand.to_lowercase()) {
        cand = format!("{stem}_{k}{ext}");
        k += 1;
    }
    used.insert(cand.to_lowercase());
    cand
}

struct Textures {
    table: Vec<String>,
    files: Vec<(String, Vec<u8>)>,
    by_image: HashMap<usize, i32>,
    used: BTreeSet<String>,
}

impl Textures {
    fn path(&mut self, p: &str) -> i32 {
        if let Some(i) = self.table.iter().position(|x| x == p) {
            return i as i32;
        }
        self.table.push(p.to_string());
        self.table.len() as i32 - 1
    }
}

fn materials(snap: &Snap, merged: &Merged, t: &mut Issues) -> (Vec<Material>, Vec<u32>, Textures) {
    let mut tex = Textures { table: vec![], files: vec![], by_image: HashMap::new(), used: BTreeSet::new() };
    let bag: Vec<J> = snap.ext("pmx:materials").and_then(J::as_array).cloned().unwrap_or_default();
    let (bag_names, _) = unique_names(&bag.iter().map(|m| m.get("name").and_then(J::as_str).unwrap_or("").to_string()).collect::<Vec<_>>(), "material");
    let mut out = vec![];
    let mut indices = vec![];
    let (mut kept_refs, mut flattened, mut pbr, mut extras, mut missing_data) = (0usize, 0usize, 0usize, 0usize, 0usize);
    let mut keys: Vec<i64> = (0..snap.mats.len() as i64).collect();
    if merged.buckets.contains_key(&i64::MAX) {
        keys.push(i64::MAX);
    }
    for key in keys {
        let tris = merged.buckets.get(&key).cloned().unwrap_or_default();
        let ir = usize::try_from(key).ok().filter(|&k| k < snap.mats.len());
        let rec = ir.and_then(|k| bag.get(k).filter(|_| snap.mats[k].info.name == bag_names[k]));
        let (name, base) = match ir {
            Some(k) => (snap.mats[k].info.name.clone(), snap.mats[k].info.base_color),
            None => ("default".to_string(), [1.0; 4]),
        };
        let srgb = [linear_to_srgb(base[0]), linear_to_srgb(base[1]), linear_to_srgb(base[2]), base[3].clamp(0.0, 1.0)];
        let mut m = Material {
            name: name.clone(),
            name_en: name,
            diffuse: srgb,
            specular: [0.0; 3],
            specular_power: 5.0,
            ambient: [srgb[0] * 0.4, srgb[1] * 0.4, srgb[2] * 0.4],
            flags: 0x02 | 0x04 | 0x08,
            edge_color: [0.0, 0.0, 0.0, 1.0],
            edge_size: 1.0,
            texture: -1,
            sphere: -1,
            sphere_mode: 0,
            toon: Toon::Texture(-1),
            memo: String::new(),
            index_count: tris.len() as u32,
            pmd_texture_field: None,
        };
        if let Some(r) = rec {
            m.name = r.get("name").and_then(J::as_str).unwrap_or("").to_string();
            m.name_en = r.get("name_en").and_then(J::as_str).unwrap_or("").to_string();
            if let Some(d) = r.get("diffuse").and_then(J::as_array).filter(|a| a.len() == 4) {
                let d = [jf(&d[0]), jf(&d[1]), jf(&d[2]), jf(&d[3])];
                let lin = [srgb_to_linear(d[0]), srgb_to_linear(d[1]), srgb_to_linear(d[2]), d[3].clamp(0.0, 1.0)];
                if lin.iter().zip(&base).all(|(a, b)| (a - b).abs() <= 1e-6) {
                    m.diffuse = d;
                }
            }
            if let Some(v) = r.get("specular").and_then(j3) {
                m.specular = v;
            }
            m.specular_power = r.get("specular_power").map_or(m.specular_power, jf);
            if let Some(v) = r.get("ambient").and_then(j3) {
                m.ambient = v;
            }
            m.flags = r.get("flags").and_then(J::as_u64).map_or(m.flags, |f| f as u8);
            if let Some(e) = r.get("edge_color").and_then(J::as_array).filter(|a| a.len() == 4) {
                m.edge_color = [jf(&e[0]), jf(&e[1]), jf(&e[2]), jf(&e[3])];
            }
            m.edge_size = r.get("edge_size").map_or(m.edge_size, jf);
            m.memo = r.get("memo").and_then(J::as_str).unwrap_or("").to_string();
        } else if ir.is_some() {
            pbr += 1;
        }
        if let Some(k) = ir {
            let sm = &snap.mats[k];
            m.flags = (m.flags & !0x01) | u8::from(sm.ext.double_sided != 0);
            if sm.ext.emissive_factor != [0.0; 3]
                || sm.ext.alpha_mode == RIG_ALPHA_MASK
                || sm.other_slots > 0
                || sm.ext.normal_scale != 1.0
                || sm.ext.occlusion_strength != 1.0
            {
                extras += 1;
            }
            if let Some(td) = sm.base {
                match usize::try_from(td.image).ok().and_then(|i| snap.images.get(i).map(|img| (i, img))) {
                    Some((i, img)) => {
                        let idx = match tex.by_image.get(&i) {
                            Some(&x) => x,
                            None => {
                                let file = if img.data.is_empty() {
                                    missing_data += 1;
                                    img.uri.clone().unwrap_or_else(|| img.name.clone())
                                } else {
                                    let f = image_file(img, &mut tex.used);
                                    if img.uri.as_deref().is_some_and(|u| u.contains(['/', '\\'])) {
                                        flattened += 1;
                                    }
                                    tex.files.push((f.clone(), img.data.to_vec()));
                                    f
                                };
                                let x = tex.path(&file);
                                tex.by_image.insert(i, x);
                                x
                            }
                        };
                        m.texture = idx;
                        if td.uv_set != 0 {
                            t.add(
                                RIG_CAT_APPROXIMATED,
                                RIG_SEV_LOW,
                                "PMX_TEXTURE_UV_SET",
                                "PMX textures read the first UV set; textures on other sets are written on it",
                            );
                        }
                    }
                    None => {
                        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_TEXTURE_DROPPED", "a base-colour texture names an image that does not exist; not written")
                    }
                }
            }
        } else {
            m.flags &= !0x01;
        }
        // Sphere and toon after the base texture: the source's table order.
        if let Some(r) = rec {
            let mut kept = |p: &J, tex: &mut Textures| -> i32 {
                match p.get("path").and_then(J::as_str) {
                    Some(path) => {
                        kept_refs += 1;
                        tex.path(path)
                    }
                    None => -1,
                }
            };
            if let Some(sp) = r.get("sphere") {
                m.sphere = kept(sp, &mut tex);
                m.sphere_mode = if m.sphere >= 0 { r.get("sphere_mode").and_then(J::as_u64).unwrap_or(0) as u8 } else { 0 };
            }
            match r.get("toon") {
                Some(tn) if tn.get("shared").is_some() => m.toon = Toon::Shared(tn["shared"].as_u64().unwrap_or(0).min(9) as u8),
                Some(tn) => m.toon = Toon::Texture(tn.get("texture").map_or(-1, |p| kept(p, &mut tex))),
                None => {}
            }
        }
        indices.extend(tris);
        out.push(m);
    }
    if merged.buckets.contains_key(&i64::MAX) {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "PMX_DEFAULT_MATERIAL", "faces without a material are written with an added white material 'default'");
    }
    t.count(
        pbr,
        RIG_CAT_APPROXIMATED,
        RIG_SEV_LOW,
        "PMX_MATERIAL_APPROXIMATED",
        "{n} material(s) written as MMD diffuse (base colour linear → sRGB, alpha), specular black, power 5, ambient 0.4 x diffuse, no sphere / toon, edge off; metallic and roughness not written",
    );
    t.count(
        extras,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_MATERIAL_EXTRAS_DROPPED",
        "{n} material(s) with emissive, alpha-mask, normal, occlusion or metallic-roughness data PMX has no place for",
    );
    t.count(
        kept_refs,
        RIG_CAT_WARNING,
        RIG_SEV_LOW,
        "PMX_TEXTURE_REFERENCE_KEPT",
        "{n} sphere / toon texture path(s) kept in pmx:materials written as paths only; the importer did not read those files, copy them next to the model",
    );
    t.count(
        flattened,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "PMX_TEXTURE_PATH_FLATTENED",
        "{n} texture(s) from a sub-folder written next to the .pmx and referenced by file name",
    );
    t.count(
        missing_data,
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "PMX_TEXTURE_REFERENCE_KEPT",
        "{n} texture(s) without image data written as their original path only",
    );
    t.count(tex.files.len(), RIG_CAT_READ, RIG_SEV_INFO, "PMX_TEXTURES_WRITTEN", "{n} texture file(s) written next to the .pmx");
    (out, indices, tex)
}

// ------------------------------------------------------------------ morphs

struct Mo {
    morph: Morph,
    /// Bag record index this morph came from.
    src: Option<i64>,
}

fn panel_of(category: &str) -> u8 {
    match category {
        "blink" | "look_at" => 2,
        "lip_sync" => 3,
        _ => 4,
    }
}

fn flatten(ms: &[Mo], gi: usize, w: f32, stack: &mut Vec<usize>, out: &mut Vec<(usize, f32)>) {
    let MorphData::Group(items) = &ms[gi].morph.data else { return };
    stack.push(gi);
    for &(k, wk) in items {
        match usize::try_from(k).ok().filter(|&k| k < ms.len()) {
            Some(k) if stack.contains(&k) => {}
            Some(k) if matches!(ms[k].morph.data, MorphData::Group(_)) => flatten(ms, k, w * wk, stack, out),
            Some(k) => out.push((k, w * wk)),
            None => {}
        }
    }
    stack.pop();
}

/// IR offset of an MMD bone-morph entry (the importer's `bone_offset`).
fn ir_bone_offset(plan: &Plan, x: usize, tr: [f32; 3], q: [f32; 4], w: f32) -> (Vec3, Quat) {
    let a = plan.bones[x].w;
    let mut r = quat_mul(quat_conj(a), quat_mul(cquat(q), a));
    let mut tt = scale(quat_rotate(quat_conj(plan.parent_w(x)), cpos(tr, plan.s)), 1.0 / plan.sigma);
    if (w - 1.0).abs() > 1e-9 {
        r = quat_slerp(QUAT_IDENTITY, r, f64::from(w));
        tt = scale(tt, f64::from(w));
    }
    (tt, r)
}

/// MMD bone-morph entry of an IR expression bone offset.
fn mmd_bone_offset(plan: &Plan, x: usize, t: Vec3, r: Quat) -> ([f32; 3], [f32; 4]) {
    let a = plan.bones[x].w;
    let q = quat_mul(a, quat_mul(r, quat_conj(a)));
    let d = scale(quat_rotate(plan.parent_w(x), t), plan.sigma);
    (to_pos(d, plan.s), to_quat(q))
}

/// The bone morph of IR expression bone offsets.
fn bone_morph(plan: &Plan, bs: &[(usize, Vec3, Quat)]) -> MorphData {
    MorphData::Bone(
        bs.iter()
            .map(|&(x, tt, rr)| {
                let (a, b) = mmd_bone_offset(plan, x, tt, rr);
                (x as i32, a, b)
            })
            .collect(),
    )
}

/// Whether morph `pos` as written gives the IR expression `(ms, bs)`
/// (the importer's flattening, [`crate::read::flatten_group`] and
/// `bone_offset`).
fn expression_matches(plan: &Plan, out: &[Mo], pos: usize, ms: &[(usize, f32)], bs: &[(usize, Vec3, Quat)]) -> bool {
    let mut members = vec![];
    match &out[pos].morph.data {
        MorphData::Group(_) => flatten(out, pos, 1.0, &mut vec![], &mut members),
        _ => members.push((pos, 1.0)),
    }
    let (mut exp_m, mut exp_b) = (vec![], vec![]);
    for (k, wk) in members {
        match &out[k].morph.data {
            MorphData::Vertex(_) => exp_m.push((k, wk)),
            MorphData::Bone(v) => {
                for &(b, tr, q) in v {
                    let Some(x) = usize::try_from(b).ok().filter(|&x| x < plan.bones.len()) else { return false };
                    let (tt, rr) = ir_bone_offset(plan, x, tr, q, wk);
                    exp_b.push((x, tt, rr));
                }
            }
            _ => {}
        }
    }
    exp_m.len() == ms.len()
        && exp_m.iter().zip(ms).all(|(a, b)| a.0 == b.0 && (a.1 - b.1).abs() <= 1e-6)
        && exp_b.len() == bs.len()
        && exp_b
            .iter()
            .zip(bs)
            .all(|(a, b)| a.0 == b.0 && near(a.1, b.1, 1e-6 * length(b.1).max(1.0)) && (crate::read::dot4(a.2, b.2).abs() - 1.0).abs() <= 1e-9)
}
fn morphs(snap: &Snap, plan: &mut Plan, merged: &Merged, o: &Opts, n_mats: usize, n_rigid: usize, t: &mut Issues) -> Vec<Mo> {
    let s = o.scale;
    let mut out: Vec<Mo> = vec![];
    let bag: Vec<J> = snap.ext("pmx:morphs").and_then(J::as_array).cloned().unwrap_or_default();
    let mesh_ids: Vec<usize> = merged.meshes.iter().map(|m| m.0).collect();
    let bag_v = bag_vertex_ok(snap, &mesh_ids);
    let nv = merged.vertices.len();
    // Blend shapes → vertex morphs, merged by name across meshes.
    let mut by_name: BTreeMap<String, usize> = BTreeMap::new();
    let mut shape_data: Vec<(String, VertexOffsets)> = vec![];
    let (mut normal_d, mut default_w, mut merged_names) = (0usize, 0usize, 0usize);
    // Vertex transforms for deltas: the linear part of the export transform.
    for &(mi, base) in &merged.meshes {
        let m = &snap.meshes[mi];
        let nw = m.node.map_or(IDENTITY, |i| snap.node_world[i]);
        for (k, mo) in m.morphs.iter().enumerate() {
            if mo.normal_deltas.is_some() {
                normal_d += 1;
            }
            if mo.default_weight != 0.0 {
                default_w += 1;
            }
            let mut d: Vec<(u32, [f32; 3])> = vec![];
            for (v, dl) in mo.position_deltas.iter().enumerate() {
                if *dl == [0.0; 3] {
                    continue;
                }
                let dv = if is_identity(&nw) { v64(*dl) } else { lin(&nw, v64(*dl)) };
                d.push((base + v as u32, to_pos(dv, s)));
            }
            let idx = match by_name.get(&mo.name) {
                Some(&i) => {
                    merged_names += 1;
                    shape_data[i].1.extend(d);
                    i
                }
                None => {
                    shape_data.push((mo.name.clone(), d));
                    by_name.insert(mo.name.clone(), shape_data.len() - 1);
                    shape_data.len() - 1
                }
            };
            plan.shape_morph.insert((mi, k), idx);
        }
    }
    t.count(
        normal_d,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_MORPH_NORMALS_DROPPED",
        "{n} blend shape(s) with normal deltas: PMX vertex morphs move positions only",
    );
    t.count(
        default_w,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_MORPH_DEFAULT_WEIGHT_DROPPED",
        "{n} blend shape(s) with a non-zero default weight: PMX morphs rest at 0",
    );
    t.count(
        merged_names,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "PMX_MORPHS_MERGED",
        "{n} blend shape(s) of other meshes merged into the vertex morph of the same name",
    );
    // Shape → its written position.
    let mut shape_pos: Vec<Option<usize>> = vec![None; shape_data.len()];
    let exprs: Vec<J> = snap.rig_list("expressions").to_vec();
    let mut expr_used = vec![false; exprs.len()];
    let (mut kept, mut rebuilt, mut lost_records, mut pmx21) = (0usize, 0usize, 0usize, 0usize);
    // Pending bag records and their source indices (resolved after the list is known).
    let mut deferred: Vec<(usize, J)> = vec![];
    let vm_names: Vec<String> =
        bag.iter().filter(|r| r.get("blend_shape").is_some()).map(|r| r.get("name").and_then(J::as_str).unwrap_or("").to_string()).collect();
    let (vm_unique, _) = unique_names(&vm_names, "morph");
    let ex_names: Vec<String> =
        bag.iter().filter(|r| r.get("expression").is_some()).map(|r| r.get("name").and_then(J::as_str).unwrap_or("").to_string()).collect();
    let (ex_unique, _) = unique_names(&ex_names, "expression");
    let first_mesh = mesh_ids.first().copied();
    let (mut vm_i, mut ex_i) = (0usize, 0usize);
    for r in &bag {
        let src = r.get("index").and_then(J::as_i64);
        let name = r.get("name").and_then(J::as_str).unwrap_or("").to_string();
        let name_en = r.get("name_en").and_then(J::as_str).unwrap_or("").to_string();
        let panel = r.get("panel").and_then(J::as_u64).unwrap_or(4) as u8;
        let ty = r.get("type").and_then(J::as_str).unwrap_or("");
        if let Some(k) = r.get("blend_shape").and_then(J::as_u64) {
            let unique = vm_unique.get(vm_i).cloned().unwrap_or_default();
            vm_i += 1;
            let Some(&si) = first_mesh.filter(|_| mesh_ids.len() == 1).and_then(|m| plan.shape_morph.get(&(m, k as usize))) else {
                lost_records += 1;
                continue;
            };
            if shape_pos[si].is_some() {
                continue;
            }
            shape_pos[si] = Some(out.len());
            let ir_name = &shape_data[si].0;
            let nm = if *ir_name == unique { name } else { ir_name.clone() };
            let en = if *ir_name == unique { name_en } else { String::new() };
            out.push(Mo { morph: Morph { name: nm, name_en: en, panel, kind: 1, data: MorphData::Vertex(shape_data[si].1.clone()) }, src });
            continue;
        }
        if let Some(e) = r.get("expression").and_then(J::as_u64) {
            let unique = ex_unique.get(ex_i).cloned().unwrap_or_default();
            ex_i += 1;
            let e = e as usize;
            if e < exprs.len() && !expr_used[e] {
                expr_used[e] = true;
                let ir_name = exprs[e].get("name").and_then(J::as_str).unwrap_or("");
                let (nm, en) = if ir_name == unique { (name, name_en) } else { (ir_name.to_string(), String::new()) };
                let kind = if ty == "bone" { 2 } else { 0 };
                // Placeholder; offsets resolved once every morph has its index.
                out.push(Mo { morph: Morph { name: nm, name_en: en, panel, kind, data: MorphData::Group(vec![]) }, src });
                deferred.push((out.len() - 1, r.clone()));
            } else {
                lost_records += 1;
            }
            continue;
        }
        // UV, material, flip and impulse records (no IR equivalent).
        let kind = r
            .get("type")
            .and_then(J::as_str)
            .and_then(|k| {
                ["group", "vertex", "bone", "uv", "additional_uv1", "additional_uv2", "additional_uv3", "additional_uv4", "material", "flip", "impulse"]
                    .iter()
                    .position(|x| *x == k)
            })
            .unwrap_or(99) as u8;
        let needs21 = kind == 9 || kind == 10;
        if needs21 && !o.allow_pmx21 {
            pmx21 += 1;
            continue;
        }
        if (3..=7).contains(&kind) && (!bag_v || (kind >= 4 && usize::from(kind - 3) > usize::from(merged.add_uv))) {
            lost_records += 1;
            continue;
        }
        if kind > 10 {
            lost_records += 1;
            continue;
        }
        out.push(Mo { morph: Morph { name, name_en, panel, kind, data: MorphData::Group(vec![]) }, src });
        deferred.push((out.len() - 1, r.clone()));
    }
    // Blend shapes and expressions the bag does not list.
    for (si, (name, d)) in shape_data.iter().enumerate() {
        if shape_pos[si].is_none() {
            shape_pos[si] = Some(out.len());
            out.push(Mo { morph: Morph { name: name.clone(), name_en: name.clone(), panel: 4, kind: 1, data: MorphData::Vertex(d.clone()) }, src: None });
        }
    }
    let shape_index: Vec<usize> = shape_pos.iter().map(|p| p.unwrap_or(0)).collect();
    for v in plan.shape_morph.values_mut() {
        *v = shape_index[*v];
    }
    let src_map: HashMap<i64, usize> = out.iter().enumerate().filter_map(|(i, m)| m.src.map(|s| (s, i))).collect();
    let skel = plan.skel;
    // IR expression → (vertex-morph members, bone entries).
    let ir_expr = |plan: &Plan, e: &J| -> (Members, BoneOffsets, usize) {
        let mut lost = 0;
        let mut ms = vec![];
        for m in arr(Some(e), "morphs") {
            let key = (m.get("mesh").and_then(J::as_u64).unwrap_or(u64::MAX) as usize, m.get("morph").and_then(J::as_u64).unwrap_or(u64::MAX) as usize);
            match plan.shape_morph.get(&key) {
                Some(&i) => ms.push((i, num(m, "weight").unwrap_or(1.0) as f32)),
                None => lost += 1,
            }
        }
        let mut bs = vec![];
        for b in arr(Some(e), "bones") {
            let ok = skel.is_some_and(|k| b.get("skeleton").and_then(J::as_u64) == Some(k as u64));
            let bi = b.get("bone").and_then(J::as_u64).map(|x| x as usize).filter(|&x| ok && x < plan.of_ir.len());
            let off = b.get("offset");
            match (bi, off.and_then(|o| o.get("t")).and_then(jvec), off.and_then(|o| o.get("r")).and_then(jquat)) {
                (Some(x), Some(tt), Some(rr)) => {
                    if off.and_then(|o| o.get("s")).and_then(jvec).is_some_and(|sv| sv.iter().any(|c| (c - 1.0).abs() > 1e-9)) {
                        lost += 1;
                    }
                    bs.push((plan.of_ir[x], tt, rr));
                }
                _ => lost += 1,
            }
        }
        (ms, bs, lost)
    };
    let mut expr_lost = 0usize;
    let mut extra: Vec<Mo> = vec![];
    // Expression records: (position, IR members, IR bone offsets, bag data usable).
    let mut checks: Vec<(usize, Members, BoneOffsets, bool)> = vec![];
    for (pos, r) in &deferred {
        let pos = *pos;
        let ty = r.get("type").and_then(J::as_str).unwrap_or("");
        let offsets = arr(Some(r), "offsets");
        let remap_m = |v: &J| v.get("morph").and_then(ref_index).and_then(|i| src_map.get(&i).copied());
        match r.get("expression").and_then(J::as_u64) {
            Some(e) => {
                let e = e as usize;
                let (ms, bs, lost) = ir_expr(plan, &exprs[e]);
                expr_lost += lost;
                // The bag's offsets, if they still give this expression.
                let bag_data = if ty == "bone" {
                    let v: Option<BoneMorphOffsets> = offsets
                        .iter()
                        .map(|o| {
                            let b = o.get("bone").and_then(|r| plan.by_ref(r))?;
                            let q = o.get("rotation").and_then(J::as_array).filter(|a| a.len() == 4)?;
                            Some((b as i32, o.get("translation").and_then(j3)?, [jf(&q[0]), jf(&q[1]), jf(&q[2]), jf(&q[3])]))
                        })
                        .collect();
                    v.map(MorphData::Bone)
                } else {
                    let v: Option<Vec<(i32, f32)>> = offsets.iter().map(|o| Some((remap_m(o)? as i32, num(o, "weight")? as f32))).collect();
                    v.map(MorphData::Group)
                };
                let has_bag = bag_data.is_some();
                out[pos].morph.data = bag_data.unwrap_or(MorphData::Group(vec![]));
                checks.push((pos, ms, bs, has_bag));
            }
            None => {
                let kind = out[pos].morph.kind;
                let vert = |o: &J| -> Option<u32> { o.get("vertex").and_then(J::as_u64).map(|v| v as u32).filter(|&v| (v as usize) < nv) };
                let data = match kind {
                    3..=7 => offsets
                        .iter()
                        .map(|o| {
                            let d = o.get("offset").and_then(J::as_array).filter(|a| a.len() == 4)?;
                            Some((vert(o)?, [jf(&d[0]), jf(&d[1]), jf(&d[2]), jf(&d[3])]))
                        })
                        .collect::<Option<Vec<_>>>()
                        .map(|v| MorphData::Uv(kind - 3, v)),
                    8 => offsets
                        .iter()
                        .map(|o| {
                            let mi = o.get("material").and_then(J::as_i64)?;
                            if mi >= n_mats as i64 || mi < -1 {
                                return None;
                            }
                            let v4 = |k: &str| o.get(k).and_then(J::as_array).filter(|a| a.len() == 4).map(|a| [jf(&a[0]), jf(&a[1]), jf(&a[2]), jf(&a[3])]);
                            Some(MaterialOffset {
                                material: mi as i32,
                                op: o.get("operation").and_then(J::as_u64).unwrap_or(0) as u8,
                                diffuse: v4("diffuse")?,
                                specular: o.get("specular").and_then(j3)?,
                                specular_power: o.get("specular_power").map_or(0.0, jf),
                                ambient: o.get("ambient").and_then(j3)?,
                                edge_color: v4("edge_color")?,
                                edge_size: o.get("edge_size").map_or(0.0, jf),
                                texture: v4("texture")?,
                                sphere: v4("sphere")?,
                                toon: v4("toon")?,
                            })
                        })
                        .collect::<Option<Vec<_>>>()
                        .map(MorphData::Material),
                    9 => offsets.iter().map(|o| Some((remap_m(o)? as i32, num(o, "weight")? as f32))).collect::<Option<Vec<_>>>().map(MorphData::Flip),
                    10 => offsets
                        .iter()
                        .map(|o| {
                            let rb = o.get("rigid_body").and_then(J::as_i64).filter(|&rb| rb >= 0 && (rb as usize) < n_rigid)?;
                            Some((
                                rb as i32,
                                o.get("local").and_then(J::as_u64).unwrap_or(0) as u8,
                                o.get("velocity").and_then(j3)?,
                                o.get("torque").and_then(j3)?,
                            ))
                        })
                        .collect::<Option<Vec<_>>>()
                        .map(MorphData::Impulse),
                    _ => None,
                };
                match data {
                    Some(d) => {
                        out[pos].morph.data = d;
                        kept += 1;
                    }
                    None => {
                        out[pos].morph.data = MorphData::Group(vec![]);
                        out[pos].morph.kind = 99;
                        lost_records += 1;
                    }
                }
            }
        }
    }
    // Keep a bag record while the written morphs still give its IR
    // expression; rebuild the rest, until no rebuild changes another check.
    let mut redone = vec![false; checks.len()];
    loop {
        let mut changed = false;
        for (ci, (pos, ms, bs, has_bag)) in checks.iter().enumerate() {
            if redone[ci] || (*has_bag && expression_matches(plan, &out, *pos, ms, bs)) {
                continue;
            }
            redone[ci] = true;
            changed = true;
            rebuilt += usize::from(*has_bag);
            let pos = *pos;
            if ms.is_empty() && !bs.is_empty() {
                out[pos].morph.kind = 2;
                out[pos].morph.data = bone_morph(plan, bs);
            } else {
                out[pos].morph.kind = 0;
                let mut g: Vec<(i32, f32)> = ms.iter().map(|&(i, w)| (i as i32, w)).collect();
                if !bs.is_empty() {
                    g.push((-2, 1.0));
                    let nm = format!("{}_bones", out[pos].morph.name);
                    extra.push(Mo { morph: Morph { name: nm.clone(), name_en: nm, panel: 0, kind: 2, data: bone_morph(plan, bs) }, src: None });
                }
                out[pos].morph.data = MorphData::Group(g);
            }
        }
        if !changed {
            break;
        }
    }
    kept += redone.iter().filter(|r| !**r).count();
    // Expressions the bag does not list.
    let (expr_names, _) = unique_names(&exprs.iter().map(|e| e.get("name").and_then(J::as_str).unwrap_or("").to_string()).collect::<Vec<_>>(), "expression");
    let mut meta = 0usize;
    for (e, ex) in exprs.iter().enumerate() {
        if ex.get("is_binary").and_then(J::as_bool) == Some(true)
            || ["override_blink", "override_look_at", "override_mouth"].iter().any(|k| ex.get(*k).and_then(J::as_str).is_some_and(|v| v != "none"))
            || ex.get("preset").is_some_and(|p| !p.is_null())
        {
            meta += 1;
        }
        if expr_used[e] {
            continue;
        }
        expr_used[e] = true;
        let (ms, bs, lost) = ir_expr(plan, ex);
        expr_lost += lost;
        let panel = panel_of(ex.get("category").and_then(J::as_str).unwrap_or("custom"));
        let name = expr_names[e].clone();
        let bone_data = bone_morph(plan, &bs);
        if ms.is_empty() && !bs.is_empty() {
            out.push(Mo { morph: Morph { name: name.clone(), name_en: name, panel, kind: 2, data: bone_data }, src: None });
        } else {
            let mut g: Vec<(i32, f32)> = ms.iter().map(|&(i, w)| (i as i32, w)).collect();
            if !bs.is_empty() {
                g.push((-2, 1.0));
                let nm = format!("{name}_bones");
                extra.push(Mo { morph: Morph { name: nm.clone(), name_en: nm, panel: 0, kind: 2, data: bone_data }, src: None });
            }
            out.push(Mo { morph: Morph { name: name.clone(), name_en: name, panel, kind: 0, data: MorphData::Group(g) }, src: None });
        }
    }
    // Synthetic bone morphs go last; each group's `-2` member names the next one.
    let base = out.len();
    let mut next = 0usize;
    for m in &mut out {
        if let MorphData::Group(g) = &mut m.morph.data {
            for e in g.iter_mut() {
                if e.0 == -2 {
                    e.0 = (base + next) as i32;
                    next += 1;
                }
            }
        }
    }
    out.extend(extra);
    let split = out.len() - base;
    // Records that could not be kept are removed, with group members remapped.
    let keep: Vec<bool> = out.iter().map(|m| m.morph.kind != 99).collect();
    let mut new_index = vec![-1i32; out.len()];
    let mut k = 0;
    for (i, &kp) in keep.iter().enumerate() {
        if kp {
            new_index[i] = k;
            k += 1;
        }
    }
    let mut members_lost = 0usize;
    let mut final_out: Vec<Mo> = vec![];
    for (i, mut m) in out.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if let MorphData::Group(g) | MorphData::Flip(g) = &mut m.morph.data {
            let before = g.len();
            g.retain_mut(|e| match usize::try_from(e.0).ok().and_then(|j| new_index.get(j)).copied().filter(|&j| j >= 0) {
                Some(j) => {
                    e.0 = j;
                    true
                }
                None => false,
            });
            members_lost += before - g.len();
        }
        final_out.push(m);
    }
    for v in plan.shape_morph.values_mut() {
        *v = new_index.get(*v).copied().filter(|&j| j >= 0).unwrap_or(0) as usize;
    }
    plan.morph_names = final_out.iter().map(|m| m.morph.name.clone()).collect();
    t.count(kept, RIG_CAT_READ, RIG_SEV_INFO, "PMX_MORPH_RECORD_RESTORED", "{n} morph record(s) kept in pmx:morphs written back as they were");
    t.count(
        rebuilt,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "PMX_EXPRESSION_REBUILT",
        "{n} expression(s) changed since import rebuilt from the IR (nested groups flattened)",
    );
    t.count(
        split,
        RIG_CAT_CONVERTED,
        RIG_SEV_LOW,
        "PMX_EXPRESSION_SPLIT",
        "{n} expression(s) with blend shapes and bone poses written as a group morph plus a '<name>_bones' bone morph",
    );
    t.count(
        expr_lost,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "PMX_EXPRESSION_MEMBER_DROPPED",
        "{n} expression member(s) name a blend shape or bone that is not written, or scale a bone; dropped",
    );
    t.count(
        meta,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_EXPRESSION_METADATA_DROPPED",
        "{n} expression(s) with binary, override or preset settings PMX has no place for (the category becomes the morph panel)",
    );
    t.count(
        lost_records,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "PMX_MORPH_RECORD_DROPPED",
        "{n} morph record(s) kept in pmx:morphs no longer match the scene (vertices, materials or rigid bodies changed); not written",
    );
    t.count(
        pmx21,
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "PMX_PMX21_FEATURE_DROPPED",
        "{n} flip / impulse morph(s) not written (they need PMX 2.1: option allow_pmx21)",
    );
    t.count(
        members_lost,
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "PMX_GROUP_MORPH_MEMBER_DROPPED",
        "{n} group morph member(s) name a morph that is not written; dropped",
    );
    if !shape_data.is_empty() {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_MORPHS_WRITTEN", "blend shapes are vertex morphs; expressions are group or bone morphs");
    }
    final_out
}

// ------------------------------------------------------------------ frames, physics

fn display_frames(snap: &Snap, plan: &Plan, morph_src: &HashMap<i64, usize>, n_morphs: usize, morph_panels: &[u8], t: &mut Issues) -> Vec<J> {
    let item_b = |x: usize| json!({ "bone": { "index": x } });
    let item_m = |x: usize| json!({ "morph": { "index": x } });
    if let Some(frames) = snap.ext("pmx:display_frames").and_then(J::as_array) {
        let mut lost = 0usize;
        let out: Vec<J> = frames
            .iter()
            .map(|f| {
                let items: Vec<J> = arr(Some(f), "items")
                    .iter()
                    .filter_map(|it| {
                        let r = if let Some(b) = it.get("bone") {
                            plan.by_ref(b).map(item_b)
                        } else {
                            it.get("morph").and_then(ref_index).and_then(|i| morph_src.get(&i)).map(|&x| item_m(x))
                        };
                        if r.is_none() {
                            lost += 1;
                        }
                        r
                    })
                    .collect();
                json!({ "name": f.get("name").cloned().unwrap_or(J::from("")), "name_en": f.get("name_en").cloned().unwrap_or(J::from("")), "special": f.get("special").and_then(J::as_u64).unwrap_or(0), "items": items })
            })
            .collect();
        t.count(lost, RIG_CAT_DROPPED, RIG_SEV_LOW, "PMX_DISPLAY_ITEM_DROPPED", "{n} display frame item(s) name a bone or morph that is not written; dropped");
        return out;
    }
    let root = plan.bones.iter().position(|b| b.b.parent < 0);
    let mut frames = vec![json!({ "name": "Root", "name_en": "Root", "special": 1, "items": root.map(item_b).into_iter().collect::<Vec<_>>() })];
    let morphs: Vec<J> = (0..n_morphs).filter(|&i| morph_panels.get(i).is_some_and(|&p| p != 0)).map(item_m).collect();
    frames.push(json!({ "name": "表情", "name_en": "Exp", "special": 1, "items": morphs }));
    let mut groups: Vec<(String, Vec<usize>)> = vec![];
    let mut other = vec![];
    for (x, b) in plan.bones.iter().enumerate() {
        if Some(x) == root || b.ir.is_none() {
            continue;
        }
        let cols: Vec<String> =
            b.ir.and_then(|i| plan.skel.and_then(|k| snap.bone_recs.get(&(k, i))))
                .and_then(|r| r.get("display"))
                .map(|d| arr(Some(d), "collections").iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
        if cols.is_empty() {
            other.push(x);
        }
        for c in cols {
            match groups.iter_mut().find(|g| g.0 == c) {
                Some(g) => g.1.push(x),
                None => groups.push((c, vec![x])),
            }
        }
    }
    if !other.is_empty() {
        groups.push(("Other".into(), other));
    }
    for (name, bones) in groups {
        frames.push(json!({ "name": name, "name_en": name, "special": 0, "items": bones.into_iter().map(item_b).collect::<Vec<_>>() }));
    }
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "PMX_DISPLAY_FRAMES_GENERATED",
        "display frames generated: 'Root' (the first root bone), '表情' (every morph), one per bone collection, and 'Other' for the remaining bones",
    );
    frames
}

/// Rigid bodies, joints and soft bodies the importer kept (MMD units of
/// the import scale; rescaled when the export scale differs).
fn physics(snap: &Snap, plan: &Plan, o: &Opts, n_mats: usize, nv: usize, bag_v: bool, t: &mut Issues) -> (Vec<J>, Vec<J>, Vec<J>) {
    let k = snap.ext("pmx:model").and_then(|m| num(m, "scale")).map_or(1.0, |bs| bs / o.scale);
    let sc = |v: &J, keys: &[&str]| -> J {
        let mut v = v.clone();
        if (k - 1.0).abs() > 1e-12 {
            for key in keys {
                if let Some(a) = v.get(*key).and_then(J::as_array) {
                    let s: Vec<J> = a.iter().map(|x| x.as_f64().map_or(J::Null, |f| J::from(f64::from((f * k) as f32)))).collect();
                    v[*key] = J::Array(s);
                }
            }
        }
        v
    };
    let mut lost_bone = 0usize;
    let rigid: Vec<J> = snap
        .ext("pmx:rigid_bodies")
        .and_then(J::as_array)
        .into_iter()
        .flatten()
        .map(|r| {
            let mut r = sc(r, &["size", "position"]);
            let b = r.get("bone").and_then(|b| plan.by_ref(b));
            if b.is_none() && r.get("bone").and_then(ref_index).is_some_and(|i| i >= 0) {
                lost_bone += 1;
            }
            r["bone"] = json!({ "index": b.map_or(-1, |x| x as i64) });
            r
        })
        .collect();
    let joints: Vec<J> =
        snap.ext("pmx:joints").and_then(J::as_array).into_iter().flatten().map(|j| sc(j, &["position", "translation_min", "translation_max"])).collect();
    let mut soft = vec![];
    if let Some(list) = snap.ext("pmx:soft_bodies").and_then(J::as_array).filter(|l| !l.is_empty()) {
        if !o.allow_pmx21 {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMX_PMX21_FEATURE_DROPPED",
                format!("{} soft bod(y/ies) not written (they need PMX 2.1: option allow_pmx21)", list.len()),
            );
        } else if !bag_v {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "PMX_SOFT_BODY_DROPPED",
                "soft bodies kept in pmx:soft_bodies name vertices of a mesh that changed; not written",
            );
        } else {
            for s in list {
                let ok = s.get("material").and_then(J::as_i64).is_some_and(|m| m >= -1 && m < n_mats as i64)
                    && arr(Some(s), "anchors").iter().all(|a| {
                        a.get("vertex").and_then(J::as_u64).is_some_and(|v| (v as usize) < nv)
                            && a.get("rigid_body").and_then(J::as_i64).is_some_and(|r| r < rigid.len() as i64)
                    })
                    && arr(Some(s), "pinned_vertices").iter().all(|v| v.as_u64().is_some_and(|v| (v as usize) < nv));
                if ok {
                    soft.push(s.clone());
                } else {
                    t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "PMX_SOFT_BODY_DROPPED",
                        "a soft body names a material, vertex or rigid body that is not written; dropped",
                    );
                }
            }
        }
    }
    t.count(
        lost_bone,
        RIG_CAT_WARNING,
        RIG_SEV_MEDIUM,
        "PMX_RIGID_BODY_BONE_DROPPED",
        "{n} rigid bod(y/ies) follow a bone that is not written; written without a bone",
    );
    if !rigid.is_empty() || !joints.is_empty() || !soft.is_empty() {
        let what = if (k - 1.0).abs() > 1e-12 { "rescaled to the export scale (positions, sizes, joint translation limits)" } else { "as kept" };
        t.add(
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "PMX_PHYSICS_RESTORED",
            format!(
                "{} rigid bod(y/ies), {} joint(s) and {} soft bod(y/ies) kept in the extension bag written back, {what}",
                rigid.len(),
                joints.len(),
                soft.len()
            ),
        );
    }
    (rigid, joints, soft)
}

// ------------------------------------------------------------------ build

fn index_size(max_index: usize, unsigned: bool) -> u8 {
    let (one, two) = if unsigned { (255, 65535) } else { (127, 32767) };
    if max_index <= one {
        1
    } else if max_index <= two {
        2
    } else {
        4
    }
}

pub(crate) struct Built {
    pub model: Model,
    pub files: Vec<(String, Vec<u8>)>,
    pub plan: Plan,
}

/// The skeleton plan with names, constraints and morph names, for the VMD
/// exporter (no mesh output).
pub(crate) fn build(snap: &Snap, o: &Opts, t: &mut Issues) -> Built {
    let mut plan = plan_bones(snap, o, t);
    plan_constraints(snap, &mut plan, t);
    rig_drops(snap, &plan, t);
    let merged = merge_meshes(snap, &mut plan, o, t);
    let (mats, indices, tex) = materials(snap, &merged, t);
    let n_rigid = snap.ext("pmx:rigid_bodies").and_then(J::as_array).map_or(0, Vec::len);
    let mos = morphs(snap, &mut plan, &merged, o, mats.len(), n_rigid, t);
    let morph_src: HashMap<i64, usize> = mos.iter().enumerate().filter_map(|(i, m)| m.src.map(|s| (s, i))).collect();
    let panels: Vec<u8> = mos.iter().map(|m| m.morph.panel).collect();
    let frames = display_frames(snap, &plan, &morph_src, mos.len(), &panels, t);
    let mesh_ids: Vec<usize> = merged.meshes.iter().map(|m| m.0).collect();
    let bag_v = bag_vertex_ok(snap, &mesh_ids);
    let (rigid, joints, soft) = physics(snap, &plan, o, mats.len(), merged.vertices.len(), bag_v, t);
    let mrec = snap.ext("pmx:model");
    let text = |k: &str| mrec.and_then(|m| m.get(k)).and_then(J::as_str).map(str::to_string);
    let fallback = plan
        .skel
        .map(|k| snap.skels[k].name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| snap.meshes.first().map(|m| m.name.clone()))
        .unwrap_or_else(|| "model".into());
    let name = text("name").unwrap_or_else(|| fallback.clone());
    plan.model_name = name.clone();
    if mrec.is_some_and(|m| m.get("format").and_then(J::as_str) == Some("pmd")) {
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "PMX_FROM_PMD",
            "a PMD model is written as PMX 2.0 (bone types as flags, the edge flag as per-vertex edge scale)",
        );
        if mrec.and_then(|m| m.get("pmd")).is_some_and(|p| !p.is_null()) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "PMX_PMD_EXTRA_DROPPED", "PMD-only records kept in pmx:model.pmd (base morph, toon file list, extra IK, material texture fields) and pmx:bone.pmd (bone types, IK parents) have no PMX field; not written");
        }
    }
    let uses21 =
        merged.vertices.iter().any(|v| matches!(v.deform, Deform::Qdef(..))) || mos.iter().any(|m| m.morph.kind == 9 || m.morph.kind == 10) || !soft.is_empty();
    let version = if o.allow_pmx21 && uses21 { 2.1 } else { 2.0 };
    let bones: Vec<Bone> = plan.bones.iter().map(|b| b.b.clone()).collect();
    let max = |n: usize| n.saturating_sub(1);
    let index_sizes = [
        index_size(max(merged.vertices.len()), true),
        index_size(max(tex.table.len()), false),
        index_size(max(mats.len()), false),
        index_size(max(bones.len()), false),
        index_size(max(mos.len()), false),
        index_size(max(rigid.len()), false),
    ];
    // Extension keys no PMX field holds.
    let known = [
        "pmx:model",
        "pmx:materials",
        "pmx:morphs",
        "pmx:display_frames",
        "pmx:rigid_bodies",
        "pmx:joints",
        "pmx:soft_bodies",
        "pmx:sdef",
        "pmx:qdef",
        "pmx:edge_scale",
        "pmx:pmd_edge_flag",
        "pmx:additional_uv",
    ];
    let foreign: Vec<&str> = snap.ext.iter().map(|(k, _)| k.as_str()).filter(|k| !known.contains(k)).collect();
    if !foreign.is_empty() {
        t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "PMX_EXTENSION_DROPPED", format!("scene extension(s) with no PMX field not written: {}", foreign.join(", ")));
    }
    if !snap.anims.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "PMX_ANIMATION_DROPPED",
            format!("{} animation clip(s) not written: a .pmx holds no motion (export a .vmd for each clip)", snap.anims.len()),
        );
    }
    if merged.vertices.is_empty() && bones.is_empty() {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "PMX_EMPTY", "the scene has no mesh and no skeleton; the model is empty");
    }
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "PMX_AXES_CONVERTED",
        "right-handed Y-up converted to left-handed MMD space: (x, y, z) → (x, y, -z), quaternions (x, y, z, w) → (-x, -y, z, w), triangle winding reversed",
    );
    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "PMX_UNITS_SCALED", format!("metres divided by {} m per MMD unit (export option 'scale')", o.scale));
    let model = Model {
        format: Format::Pmx,
        version,
        encoding: if o.utf8 { "utf-8" } else { "utf-16le" },
        additional_uv: merged.add_uv,
        index_sizes,
        name,
        name_en: text("name_en").unwrap_or(fallback),
        comment: text("comment").unwrap_or_default(),
        comment_en: text("comment_en").unwrap_or_default(),
        vertices: merged.vertices,
        indices,
        textures: tex.table,
        materials: mats,
        bones,
        morphs: mos.into_iter().map(|m| m.morph).collect(),
        display_frames: frames,
        rigid_bodies: rigid,
        joints,
        soft_bodies: soft,
        pmd_extra: None,
        lossy_text: false,
        trailing_bytes: 0,
    };
    Built { model, files: tex.files, plan }
}

/// Export a `.pmx` (or, by extension, a `.vmd`: [`crate::write_vmd`]).
pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, options: &str) -> Result<(), i32> {
    host.checkpoint(0.0, "reading the scene")?;
    let report = |cat: u32, sev: u32, code: &str, msg: &str| {
        let (c, m) = (c_string(code), c_string(msg));
        (host.raw().scene_report)(scene as *mut RigScene, cat, sev, c.as_ptr(), m.as_ptr());
    };
    let o = match parse_opts(options) {
        Ok(o) => o,
        Err(e) => {
            report(RIG_CAT_ERROR, RIG_SEV_HIGH, "PMX_OPTIONS_INVALID", &e);
            return Err(RIG_ERR_INVALID);
        }
    };
    let r = SceneReader::new(host, scene);
    let snap = snapshot(&r);
    let mut t = Issues::default();
    if path.to_ascii_lowercase().ends_with(".vmd") {
        host.checkpoint(0.3, "building the motion")?;
        let out = crate::write_vmd::build_vmd(&snap, &o, &mut t);
        t.emit(report);
        let Some(bytes) = out else { return Err(RIG_ERR_INVALID) };
        host.checkpoint(0.9, "writing the motion")?;
        host.write_file(path, &bytes)?;
        host.progress(1.0, "VMD written");
        return Ok(());
    }
    host.checkpoint(0.3, "building the model")?;
    let b = build(&snap, &o, &mut t);
    t.emit(report);
    let bytes = crate::encode::pmx(&b.model);
    host.checkpoint(0.8, "writing files")?;
    // Textures first, so a failure never leaves a model naming a missing file.
    let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
    for (file, data) in &b.files {
        host.write_file(&format!("{dir}{file}"), data)?;
    }
    host.write_file(path, &bytes)?;
    host.progress(1.0, "PMX written");
    Ok(())
}
