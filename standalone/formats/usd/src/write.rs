//! IR → USDA (and USDZ) with an in-house deterministic writer (ADR-0058).
//!
//! Layout: stage metadata `upAxis = "Y"`, `metersPerUnit = 1`,
//! `defaultPrim`; one prim per IR node (`Xform`, or `Mesh` when the node
//! only places a mesh); each skeleton's users (owner nodes and skinned
//! meshes) inside one `SkelRoot` (a root node when it holds them all,
//! otherwise a wrapper marked `synthetic`); the skeleton as a `Skeleton`
//! child of its owner node with world-space (skeleton-space) `bindTransforms`
//! and joint-local `restTransforms`; skin weights as `SkelBindingAPI`
//! primvars; morphs as `BlendShape` children; clips as `SkelAnimation`
//! prims (node animation of the first clip as xformOp time samples);
//! materials as `UsdPreviewSurface` networks. What USD has no field for
//! goes under `customData` / `customLayerData` key `bonewrite`, which the
//! importer reads back. `build` runs for `validate` and for `write`, so
//! the user is warned about exactly what is written.

use crate::usda::{self, Names, array32, f32s, f64s, ints, matrix, quote, tokens, tuple32, tuple64};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul, quat_normalize, quat_slerp};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

pub const GENERATOR: &str = concat!("Bonewrite USD exporter ", env!("CARGO_PKG_VERSION"));

/// What the build writes: plain `.usda` with sibling texture files, or a
/// `.usdz` package.
#[derive(Clone)]
pub struct Target {
    pub usdz: bool,
    /// File stem of the output; names the sibling texture files.
    pub stem: String,
}

impl Default for Target {
    fn default() -> Self {
        Target { usdz: false, stem: "scene".into() }
    }
}

pub struct Built {
    pub layer: String,
    /// (asset path relative to the layer, bytes)
    pub files: Vec<(String, Vec<u8>)>,
}

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, &Target::default()).1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building USD");
    let lower = path.to_ascii_lowercase();
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s).to_string();
    let t = Target { usdz: lower.ends_with(".usdz"), stem: stem.clone() };
    let plan: BTreeSet<(&str, String)> = plan_issues(&r).into_iter().map(|i| (i.code, i.message)).collect();
    let (out, issues) = build(&r, &t);
    for i in &issues {
        if !plan.contains(&(i.code, i.message.clone())) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
    }
    let Some(out) = out else { return Err(RIG_ERR_FORMAT) };
    host.checkpoint(0.8, "encoding")?;
    if t.usdz {
        let mut entries = vec![(format!("{}.usda", usda::sanitize(&stem)), out.layer.into_bytes())];
        entries.extend(out.files);
        let bytes = crate::usdz::write(&entries).map_err(|_| RIG_ERR_INTERNAL)?;
        host.write_file(path, &bytes)?;
    } else if lower.ends_with(".usdc") {
        // Binary Crate (ADR-0075): the same layer, parsed back from the text
        // and re-encoded, so both encodings carry one mapping.
        let layer = usda::parse(out.layer.as_bytes()).map_err(|_| RIG_ERR_INTERNAL)?;
        let (bytes, notes) = crate::usdc::write(&layer).map_err(|e| {
            let (c, m) = (c_string("USD_USDC_WRITE_FAILED"), c_string(&format!("the layer could not be encoded as USDC: {e}")));
            (host.raw().scene_report)(scene as *mut RigScene, RIG_CAT_ERROR, RIG_SEV_HIGH, c.as_ptr(), m.as_ptr());
            RIG_ERR_INTERNAL
        })?;
        for n in notes {
            let (c, m) = (c_string("USD_USDC_NOT_WRITTEN"), c_string(&n));
            (host.raw().scene_report)(scene as *mut RigScene, RIG_CAT_DROPPED, RIG_SEV_MEDIUM, c.as_ptr(), m.as_ptr());
        }
        let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
        for (file, data) in &out.files {
            host.write_file(&format!("{dir}{}", file.trim_start_matches("./")), data)?;
        }
        host.write_file(path, &bytes)?;
    } else {
        // Textures first, so a failure never leaves a layer naming a missing file.
        let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
        for (file, data) in &out.files {
            host.write_file(&format!("{dir}{}", file.trim_start_matches("./")), data)?;
        }
        host.write_file(path, out.layer.as_bytes())?;
    }
    host.progress(1.0, "USD written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn trs_of(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

fn world_bind(bones: &[BoneInfo]) -> Vec<Mat4> {
    let mut out: Vec<Mat4> = Vec::with_capacity(bones.len());
    for b in bones {
        let l = trs_of(&b.bind_local).to_mat4();
        let w = match usize::try_from(b.parent_index).ok().filter(|&p| p < out.len()) {
            Some(p) => mat4_mul(&out[p], &l),
            None => l,
        };
        out.push(w);
    }
    out
}

/// `f32` rounded to the nearest IEEE half (USD `half3` storage).
pub fn half_round(x: f32) -> f32 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let a = f64::from(x.abs());
    let bits = x.abs().to_bits();
    let e = (((bits >> 23) & 0xFF) as i32 - 127).max(-14);
    let q = 2f64.powi(e - 10);
    let r = (a / q).round_ties_even() * q;
    let r = if r > 65504.0 { f64::INFINITY } else { r };
    (r as f32).copysign(x)
}

/// One IR channel sampled at `t` (exact at its own keys).
fn sample(ch: &ChannelInfo, width: usize, t: f32) -> Vec<f32> {
    let n = ch.times.len();
    let cubic = ch.interpolation == RIG_INTERP_CUBIC_SPLINE;
    let g = if cubic { 3 } else { 1 };
    let key = |k: usize, part: usize| -> &[f32] {
        let at = (k * g + part) * width;
        ch.values.get(at..at + width).unwrap_or(&[])
    };
    let mid = if cubic { 1 } else { 0 };
    if n == 0 {
        return vec![0.0; width];
    }
    if let Some(k) = ch.times.iter().position(|&x| x == t) {
        return key(k, mid).to_vec();
    }
    if t <= ch.times[0] {
        return key(0, mid).to_vec();
    }
    if t >= ch.times[n - 1] {
        return key(n - 1, mid).to_vec();
    }
    let i = ch.times.iter().rposition(|&x| x <= t).unwrap_or(0).min(n - 2);
    let (t0, t1) = (ch.times[i], ch.times[i + 1]);
    let f = f64::from((t - t0) / (t1 - t0));
    let (a, b) = (key(i, mid), key(i + 1, mid));
    if a.len() != width || b.len() != width {
        return vec![0.0; width];
    }
    let mut out: Vec<f32> = if ch.interpolation == RIG_INTERP_STEP {
        a.to_vec()
    } else if cubic {
        let dt = f64::from(t1 - t0);
        let (o0, i1) = (key(i, 2), key(i + 1, 0));
        let (f2, f3) = (f * f, f * f * f);
        let (h00, h10, h01, h11) = (2.0 * f3 - 3.0 * f2 + 1.0, f3 - 2.0 * f2 + f, -2.0 * f3 + 3.0 * f2, f3 - f2);
        (0..width).map(|c| (h00 * f64::from(a[c]) + h10 * dt * f64::from(o0[c]) + h01 * f64::from(b[c]) + h11 * dt * f64::from(i1[c])) as f32).collect()
    } else if ch.path == RIG_ANIM_PATH_ROTATION && width == 4 {
        let q = quat_slerp([a[0], a[1], a[2], a[3]].map(f64::from), [b[0], b[1], b[2], b[3]].map(f64::from), f);
        q.map(|x| x as f32).to_vec()
    } else {
        (0..width).map(|c| (f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * f) as f32).collect()
    };
    if ch.path == RIG_ANIM_PATH_ROTATION && width == 4 {
        let q = quat_normalize([out[0], out[1], out[2], out[3]].map(f64::from)).unwrap_or([0.0, 0.0, 0.0, 1.0]);
        out = q.map(|x| x as f32).to_vec();
    }
    out
}

fn width_of(ch: &ChannelInfo) -> usize {
    let g = if ch.interpolation == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 };
    if ch.times.is_empty() { 0 } else { ch.values.len() / (ch.times.len() * g) }
}

/// Sorted union of key times (by value).
fn union_times<'x>(chs: impl Iterator<Item = &'x ChannelInfo<'x>>) -> Vec<f32> {
    let mut s: Vec<f32> = chs.flat_map(|c| c.times.iter().copied()).filter(|t| t.is_finite()).collect();
    s.sort_by(f32::total_cmp);
    s.dedup();
    s
}

/// `xyzw` quaternion as USDA `(w, x, y, z)`.
fn quat_text(q: &[f32]) -> String {
    tuple32(&[q[3], q[0], q[1], q[2]])
}
fn quatd_text(q: &[f64; 4]) -> String {
    tuple64(&[q[3], q[0], q[1], q[2]])
}

fn mime_ext(mime: &str, uri: Option<&str>) -> String {
    match mime {
        "image/png" => "png".into(),
        "image/jpeg" => "jpg".into(),
        "image/x-exr" | "image/exr" => "exr".into(),
        "image/avif" => "avif".into(),
        _ => uri
            .and_then(|u| u.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase())
            .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "bin".into()),
    }
}

fn sniff_mime(d: &[u8]) -> &'static str {
    if d.starts_with(b"\x89PNG") {
        "image/png"
    } else if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if d.starts_with(&[0x76, 0x2F, 0x31, 0x01]) {
        "image/x-exr"
    } else {
        ""
    }
}

/// A material texture slot: (slot, shader name, colour space, scale, bias).
type TexSlot<'s> = (u32, &'s str, &'s str, [f64; 4], [f64; 4]);

/// A text buffer with indentation.
struct Out {
    s: String,
    ind: usize,
}

impl Out {
    fn line(&mut self, t: &str) {
        for _ in 0..self.ind {
            self.s.push_str("    ");
        }
        self.s.push_str(t);
        self.s.push('\n');
    }
    fn open(&mut self, t: &str) {
        self.line(t);
        self.line("{");
        self.ind += 1;
    }
    fn close(&mut self) {
        self.ind = self.ind.saturating_sub(1);
        self.line("}");
    }
}

/// `customData = { dictionary bonewrite = { ... } }` entries, sorted.
#[derive(Default)]
struct Custom(BTreeMap<String, String>);

impl Custom {
    fn int(&mut self, k: &str, v: usize) {
        self.0.insert(k.into(), format!("int {k} = {v}"));
    }
    fn flag(&mut self, k: &str) {
        self.0.insert(k.into(), format!("bool {k} = 1"));
    }
    fn string(&mut self, k: &str, v: &str) {
        self.0.insert(k.into(), format!("string {k} = {}", quote(v)));
    }
    fn double(&mut self, k: &str, v: f64) {
        self.0.insert(k.into(), format!("double {k} = {}", f64s(v)));
    }
    fn lines(&self, key: &str) -> Vec<String> {
        if self.0.is_empty() {
            return vec![];
        }
        let mut v = vec![format!("{key} = {{"), "    dictionary bonewrite = {".into()];
        v.extend(self.0.values().map(|x| format!("        {x}")));
        v.push("    }".into());
        v.push("}".into());
        v
    }
}

/// Prim header with metadata (`apiSchemas`, `customData`).
fn prim_head(o: &mut Out, head: &str, api: &[&str], custom: &Custom) {
    let cd = custom.lines("customData");
    if api.is_empty() && cd.is_empty() {
        o.open(head);
        return;
    }
    o.line(head);
    o.line("(");
    o.ind += 1;
    if !api.is_empty() {
        o.line(&format!("prepend apiSchemas = {}", tokens(api)));
    }
    for l in cd {
        o.line(&l);
    }
    o.ind -= 1;
    o.line(")");
    o.line("{");
    o.ind += 1;
}

// ------------------------------------------------------------------ build

struct MeshD<'a> {
    name: String,
    info: MeshInfo<'a>,
    normals: Option<&'a [f32]>,
    tangents: Option<&'a [f32]>,
    uvs: Vec<&'a [f32]>,
    colors: Vec<&'a [f32]>,
    subs: Vec<(u32, u32, i32)>,
    morphs: Vec<MorphInfo<'a>>,
    skin: Option<SkinInfo<'a>>,
}

/// Who a SkelRoot / Skeleton binding belongs to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum SkelKey {
    Real(usize),
    /// A joint-less skeleton driving the morph weights of mesh `.0`.
    Morph(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// The default prim wrapper (`synthetic`).
    Root,
    Node(usize),
    /// A `SkelRoot` wrapper (`synthetic`) of a group.
    Wrapper,
    /// A Skeleton prim: (key, marker: 0 fold, 1 unowned, 2 synthetic).
    Skel(SkelKey, u8),
    /// A mesh prim: (mesh, owning node or none when unplaced).
    MeshPrim(usize, Option<usize>),
    Materials,
    Animations,
}

struct P {
    name: String,
    kind: Kind,
    children: Vec<usize>,
    path: String,
    /// `Node` prims written as a `Mesh` (the node only places a mesh).
    inline_mesh: bool,
    skelroot: bool,
}

/// UsdSkel joint paths (`root/child/...`) built from sanitised,
/// sibling-unique bone names, and how many bones were renamed. The original
/// names are written to `jointNames`.
fn joint_paths(bones: &[BoneInfo]) -> (Vec<String>, usize) {
    let mut joint: Vec<String> = Vec::with_capacity(bones.len());
    let mut sib: BTreeMap<i64, Names> = BTreeMap::new();
    let mut renamed = 0;
    for (k, b) in bones.iter().enumerate() {
        let p = usize::try_from(b.parent_index).ok().filter(|&p| p < k);
        let n = sib.entry(p.map_or(-1, |p| p as i64)).or_default().take(&b.name);
        if n != b.name {
            renamed += 1;
        }
        joint.push(match p {
            Some(p) => format!("{}/{n}", joint[p]),
            None => n,
        });
    }
    (joint, renamed)
}

fn build(r: &SceneReader, t: &Target) -> (Option<Built>, Vec<Issue>) {
    let mut issues: Vec<Issue> = Vec::new();
    let mut issue = |category, severity, code, message: String| issues.push(Issue { category, severity, code, message });

    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let skels: Vec<(String, Vec<BoneInfo>)> =
        (0..r.skeleton_count()).filter_map(|s| r.skeleton(s).map(|(name, n)| (name, (0..n).filter_map(|b| r.bone(s, b)).collect()))).collect();
    let meshes: Vec<MeshD> = (0..r.mesh_count())
        .filter_map(|i| {
            let info = r.mesh(i)?;
            Some(MeshD {
                name: r.mesh_name(i).unwrap_or_default(),
                info,
                normals: r.vertex_attr(i, RIG_ATTR_NORMAL, 0),
                tangents: r.vertex_attr(i, RIG_ATTR_TANGENT, 0),
                uvs: (0..info.uv_set_count as u32).filter_map(|s| r.vertex_attr(i, RIG_ATTR_UV, s)).collect(),
                colors: (0..info.color_set_count as u32).filter_map(|s| r.vertex_attr(i, RIG_ATTR_COLOR, s)).collect(),
                subs: (0..info.submesh_count).filter_map(|k| r.submesh(i, k)).collect(),
                morphs: (0..info.morph_count).filter_map(|k| r.morph(i, k)).collect(),
                skin: r.skin(i).filter(|_| info.skin_skeleton >= 0 && (info.skin_skeleton as usize) < r.skeleton_count()),
            })
        })
        .collect();
    let nn = nodes.len();
    let clips: Vec<(String, Vec<ChannelInfo>)> =
        (0..r.animation_count()).filter_map(|c| r.animation(c).map(|(name, n)| (name, (0..n).filter_map(|k| r.anim_channel(c, k)).collect()))).collect();

    // ---- node forest (unplaced meshes are extra roots)
    let parent_of = |i: usize| usize::try_from(nodes[i].parent).ok().filter(|&p| p < nn && p != i);
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); nn];
    let mut roots: Vec<usize> = Vec::new();
    for i in 0..nn {
        match parent_of(i) {
            Some(p) => kids[p].push(i),
            None => roots.push(i),
        }
    }
    // Parent cycles: nodes no root reaches become roots.
    let mut reached = vec![false; nn];
    let mut stack: Vec<usize> = roots.clone();
    while let Some(n) = stack.pop() {
        if !std::mem::replace(&mut reached[n], true) {
            stack.extend(kids[n].iter().copied());
        }
    }
    for i in 0..nn {
        if !reached[i] {
            roots.push(i);
            kids.iter_mut().for_each(|k| k.retain(|&c| c != i));
            issue(RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "USD_NODE_CYCLE", format!("node {i} '{}' is in a parent cycle; written as a root", nodes[i].name));
            let mut st = vec![i];
            while let Some(n) = st.pop() {
                if !std::mem::replace(&mut reached[n], true) {
                    st.extend(kids[n].iter().copied());
                }
            }
        }
    }
    let mesh_of = |i: usize| usize::try_from(nodes[i].mesh).ok().filter(|&m| m < meshes.len());
    let placed: BTreeSet<usize> = (0..nn).filter_map(mesh_of).collect();
    let unplaced: Vec<usize> = (0..meshes.len()).filter(|m| !placed.contains(m)).collect();
    let root_of = |mut i: usize| {
        let mut steps = 0;
        while let Some(p) = parent_of(i) {
            if steps > nn || !reached[p] {
                break;
            }
            i = p;
            steps += 1;
        }
        i
    };
    // Forest roots: nodes 0..nn, unplaced mesh m as nn + k.
    let instanced = (0..nn).filter_map(mesh_of).count() - placed.len();
    if instanced > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_MESH_INSTANCED",
            format!("{instanced} node(s) share a mesh with another node; the mesh is written once per node (Bonewrite reads them back as one mesh)"),
        );
    }

    // ---- skeleton groups → SkelRoots
    // UsdSkel applies blend shapes only through SkelBindingAPI inside a
    // SkelRoot, so an unskinned mesh with morphs gets a joint-less Skeleton.
    let bind_key = |m: usize| -> Option<SkelKey> {
        let md = &meshes[m];
        if md.skin.is_some() {
            Some(SkelKey::Real(md.info.skin_skeleton as usize))
        } else if !md.morphs.is_empty() {
            Some(SkelKey::Morph(m))
        } else {
            None
        }
    };
    let mut groups: BTreeMap<SkelKey, BTreeSet<usize>> = BTreeMap::new(); // key → forest roots
    let mut owners: Vec<Vec<usize>> = vec![Vec::new(); skels.len()];
    for (i, node) in nodes.iter().enumerate() {
        if let Some(s) = usize::try_from(node.skeleton).ok().filter(|&s| s < skels.len()) {
            owners[s].push(i);
            groups.entry(SkelKey::Real(s)).or_default().insert(root_of(i));
        }
        if let Some(m) = mesh_of(i)
            && let Some(k) = bind_key(m)
        {
            groups.entry(k).or_default().insert(root_of(i));
        }
    }
    for (k, &m) in unplaced.iter().enumerate() {
        if let Some(key) = bind_key(m) {
            groups.entry(key).or_default().insert(nn + k);
        }
    }
    for s in 0..skels.len() {
        groups.entry(SkelKey::Real(s)).or_default();
        if owners[s].len() > 1 {
            issue(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "USD_SKELETON_SHARED",
                format!(
                    "skeleton {s} '{}' is placed by {} nodes; each gets a copy of the Skeleton prim (Bonewrite reads them back as one skeleton)",
                    skels[s].0,
                    owners[s].len()
                ),
            );
        }
    }
    // Merge groups that share a forest root (union-find over keys).
    let keys: Vec<SkelKey> = groups.keys().copied().collect();
    let mut uf: Vec<usize> = (0..keys.len()).collect();
    fn find(uf: &mut [usize], mut i: usize) -> usize {
        while uf[i] != i {
            uf[i] = uf[uf[i]];
            i = uf[i];
        }
        i
    }
    for a in 0..keys.len() {
        for b in a + 1..keys.len() {
            if !groups[&keys[a]].is_disjoint(&groups[&keys[b]]) {
                let (x, y) = (find(&mut uf, a), find(&mut uf, b));
                uf[y] = x;
            }
        }
    }
    let mut merged: BTreeMap<usize, (Vec<SkelKey>, BTreeSet<usize>)> = BTreeMap::new();
    for (k, key) in keys.iter().enumerate() {
        let g = find(&mut uf, k);
        let e = merged.entry(g).or_default();
        e.0.push(*key);
        e.1.extend(groups[key].iter().copied());
    }
    let skeleton_merges = merged.values().filter(|(ks, _)| ks.iter().filter(|k| matches!(k, SkelKey::Real(_))).count() > 1).count();
    if skeleton_merges > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_SKELROOT_SHARED",
            format!("{skeleton_merges} SkelRoot(s) hold more than one Skeleton because their meshes and owners share a root node"),
        );
    }

    // ---- prim tree
    let mut prims: Vec<P> = Vec::new();
    fn push(prims: &mut Vec<P>, name: String, kind: Kind) -> usize {
        prims.push(P { name, kind, children: vec![], path: String::new(), inline_mesh: false, skelroot: false });
        prims.len() - 1
    }
    // Node subtrees (children, fold skeletons, fold meshes).
    let mut root_skel_of_node: BTreeMap<usize, Vec<SkelKey>> = BTreeMap::new();
    for (s, os) in owners.iter().enumerate() {
        for &o in os {
            root_skel_of_node.entry(o).or_default().push(SkelKey::Real(s));
        }
    }
    let mut group_of_root: BTreeMap<usize, usize> = BTreeMap::new();
    for (g, (_, rs)) in &merged {
        for &rt in rs {
            group_of_root.insert(rt, *g);
        }
    }
    // A group's SkelRoot is its only root node when that holds everything.
    let mut skelroot_node: BTreeMap<usize, usize> = BTreeMap::new();
    for (g, (ks, rs)) in &merged {
        let unowned = ks.iter().any(|k| match k {
            SkelKey::Real(s) => owners[*s].is_empty(),
            SkelKey::Morph(_) => true,
        });
        if rs.len() == 1 && !unowned {
            let rt = *rs.iter().next().unwrap_or(&usize::MAX);
            if rt < nn {
                skelroot_node.insert(*g, rt);
            }
        }
    }
    /// The node forest a prim subtree is built from.
    struct Tree<'t> {
        nodes: &'t [NodeInfo],
        kids: &'t [Vec<usize>],
        mesh_of: &'t dyn Fn(usize) -> Option<usize>,
        root_skel_of_node: &'t BTreeMap<usize, Vec<SkelKey>>,
    }
    fn add_node(prims: &mut Vec<P>, t: &Tree, i: usize, skelroot: bool) -> usize {
        let (nodes, kids, mesh_of) = (t.nodes, t.kids, t.mesh_of);
        let p = push(prims, nodes[i].name.clone(), Kind::Node(i));
        prims[p].skelroot = skelroot;
        let sk = t.root_skel_of_node.get(&i).cloned().unwrap_or_default();
        let inline = kids[i].is_empty() && sk.is_empty() && !skelroot && mesh_of(i).is_some();
        prims[p].inline_mesh = inline;
        for key in sk {
            let c = push(prims, "Skeleton".into(), Kind::Skel(key, 0));
            prims[p].children.push(c);
        }
        if let Some(m) = mesh_of(i).filter(|_| !inline) {
            let c = push(prims, nodes[i].name.clone(), Kind::MeshPrim(m, Some(i)));
            prims[p].children.push(c);
        }
        for &k in &kids[i] {
            let c = add_node(prims, t, k, false);
            prims[p].children.push(c);
        }
        p
    }
    let tree = Tree { nodes: &nodes, kids: &kids, mesh_of: &mesh_of, root_skel_of_node: &root_skel_of_node };
    let mut top: Vec<usize> = Vec::new();
    let mut emitted_groups: BTreeSet<usize> = BTreeSet::new();
    let forest: Vec<usize> = roots.iter().copied().chain((0..unplaced.len()).map(|k| nn + k)).collect();
    for &rt in &forest {
        let group = group_of_root.get(&rt).copied();
        match group {
            Some(g) if skelroot_node.get(&g) == Some(&rt) => {
                let p = add_node(&mut prims, &tree, rt, true);
                top.push(p);
            }
            Some(g) => {
                if !emitted_groups.insert(g) {
                    continue;
                }
                let wpr = push(&mut prims, "SkelRoot".into(), Kind::Wrapper);
                prims[wpr].skelroot = true;
                for key in &merged[&g].0 {
                    let unowned = match key {
                        SkelKey::Real(s) => owners[*s].is_empty(),
                        SkelKey::Morph(_) => true,
                    };
                    if unowned {
                        let marker = if matches!(key, SkelKey::Morph(_)) { 2 } else { 1 };
                        let name = match key {
                            SkelKey::Real(s) => skels[*s].0.clone(),
                            SkelKey::Morph(_) => "MorphSkeleton".into(),
                        };
                        let c = push(&mut prims, name, Kind::Skel(*key, marker));
                        prims[wpr].children.push(c);
                    }
                }
                for &member in &merged[&g].1 {
                    let c = if member < nn {
                        add_node(&mut prims, &tree, member, false)
                    } else {
                        let m = unplaced[member - nn];
                        push(&mut prims, meshes[m].name.clone(), Kind::MeshPrim(m, None))
                    };
                    prims[wpr].children.push(c);
                }
                top.push(wpr);
            }
            None => {
                let p = if rt < nn {
                    add_node(&mut prims, &tree, rt, false)
                } else {
                    let m = unplaced[rt - nn];
                    push(&mut prims, meshes[m].name.clone(), Kind::MeshPrim(m, None))
                };
                top.push(p);
            }
        }
    }
    // Groups with no forest root at all (a skeleton nothing uses).
    for (g, (ks, rs)) in &merged {
        if !rs.is_empty() || emitted_groups.contains(g) {
            continue;
        }
        let wpr = push(&mut prims, "SkelRoot".into(), Kind::Wrapper);
        prims[wpr].skelroot = true;
        for key in ks {
            if let SkelKey::Real(s) = key {
                let c = push(&mut prims, skels[*s].0.clone(), Kind::Skel(*key, 1));
                prims[wpr].children.push(c);
            }
        }
        top.push(wpr);
    }
    if !unplaced.is_empty() {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_MESH_UNPLACED",
            format!("{} mesh(es) on no node written as prims at the origin (marked 'unplaced'; Bonewrite reads them back without a node)", unplaced.len()),
        );
    }
    let has_materials = r.material_count() > 0;
    let has_anims = !clips.is_empty();
    // Default prim: the only top prim when it can hold the scopes, else a wrapper.
    let single = top.len() == 1 && !prims[top[0]].inline_mesh && !matches!(prims[top[0]].kind, Kind::MeshPrim(..));
    let root = if single {
        top[0]
    } else {
        let rp = push(&mut prims, "Root".into(), Kind::Root);
        prims[rp].children = top.clone();
        rp
    };
    if has_materials {
        let c = push(&mut prims, "Materials".into(), Kind::Materials);
        prims[root].children.push(c);
    }
    let anim_scope = if has_anims {
        let c = push(&mut prims, "Animations".into(), Kind::Animations);
        prims[root].children.push(c);
        Some(c)
    } else {
        None
    };
    // Unique sanitised names and paths.
    let mut sanitized = 0usize;
    {
        let mut names = Names::default();
        let n = names.take(&prims[root].name);
        if n != prims[root].name {
            sanitized += 1;
        }
        prims[root].name = n.clone();
        prims[root].path = format!("/{n}");
        let mut stack = vec![root];
        while let Some(p) = stack.pop() {
            let mut sib = Names::default();
            let kids_p = prims[p].children.clone();
            for c in kids_p {
                let orig = prims[c].name.clone();
                let n = sib.take(&orig);
                if n != orig && matches!(prims[c].kind, Kind::Node(_)) {
                    sanitized += 1;
                }
                prims[c].name = n.clone();
                prims[c].path = format!("{}/{n}", prims[p].path);
                stack.push(c);
            }
        }
    }
    let joints_renamed: usize = skels.iter().map(|(_, b)| joint_paths(b).1).sum();
    if joints_renamed > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_JOINTS_SANITIZED",
            format!(
                "{joints_renamed} bone name(s) are not valid USD joint path elements (or repeat a sibling's); joint paths use sanitised names ([A-Za-z0-9_], unique suffix _N) and jointNames keeps the originals"
            ),
        );
    }
    if sanitized > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_NAMES_SANITIZED",
            format!(
                "{sanitized} node name(s) are not valid USD prim names (or repeat a sibling's); written sanitised ([A-Za-z0-9_], unique suffix _N) with the original in customData"
            ),
        );
    }
    let skel_prim_path: BTreeMap<SkelKey, String> = {
        let mut m = BTreeMap::new();
        for p in &prims {
            if let Kind::Skel(k, _) = p.kind {
                m.entry(k).or_insert_with(|| p.path.clone());
            }
        }
        m
    };
    let mesh_prim_path: BTreeMap<usize, String> = {
        let mut m = BTreeMap::new();
        for p in &prims {
            match p.kind {
                Kind::MeshPrim(mi, _) => {
                    m.entry(mi).or_insert_with(|| p.path.clone());
                }
                Kind::Node(i) if p.inline_mesh => {
                    if let Some(mi) = mesh_of(i) {
                        m.entry(mi).or_insert_with(|| p.path.clone());
                    }
                }
                _ => {}
            }
        }
        m
    };

    // ---- images
    let mut images_json: Vec<J> = Vec::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut image_asset: Vec<Option<String>> = Vec::new();
    let mut file_names = Names::default();
    for k in 0..r.image_count() {
        let Some(img) = r.image(k) else {
            image_asset.push(None);
            images_json.push(json!({ "name": "", "mime": "", "file": "" }));
            continue;
        };
        let mime = if img.mime_type.is_empty() { sniff_mime(img.data).to_string() } else { img.mime_type.clone() };
        let mut entry = json!({ "name": img.name, "mime": img.mime_type });
        if let Some(u) = &img.uri {
            entry["uri"] = u.clone().into();
        }
        let mut asset = None;
        if img.data.is_empty() {
            match &img.uri {
                Some(u) if !u.contains("://") && !t.usdz => {
                    asset = Some(u.clone());
                    issue(
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "USD_IMAGE_EXTERNAL",
                        format!("image {k} ('{}') has no pixels; written as a reference to its original file", img.name),
                    );
                }
                _ => issue(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "USD_IMAGE_EMPTY",
                    format!(
                        "image {k} ('{}') has no pixels{}; dropped with its texture uses",
                        img.name,
                        if t.usdz { " (a USDZ package holds embedded files only)" } else { " and no file reference" }
                    ),
                ),
            }
        } else {
            let ext = mime_ext(&mime, img.uri.as_deref());
            if t.usdz && !matches!(ext.as_str(), "png" | "jpg" | "exr" | "avif") {
                issue(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "USD_IMAGE_TYPE",
                    format!(
                        "image {k} ('{}', {}): a USDZ package holds PNG, JPEG, EXR and AVIF images only; dropped with its texture uses",
                        img.name,
                        if mime.is_empty() { "unknown type" } else { mime.as_str() }
                    ),
                );
            } else {
                let base = file_names.take(
                    &format!("{}_{}", if t.usdz { "tex" } else { t.stem.as_str() }, if img.name.is_empty() { format!("image{k}") } else { img.name.clone() })
                        .to_ascii_lowercase(),
                );
                let a = if t.usdz { format!("textures/{base}.{ext}") } else { format!("./{base}.{ext}") };
                files.push((a.clone(), img.data.to_vec()));
                asset = Some(a);
            }
        }
        entry["file"] = asset.clone().unwrap_or_default().into();
        images_json.push(entry);
        image_asset.push(asset);
    }

    // ---- skins: bind transforms and per-mesh geomBindTransform
    let mut bind_w: Vec<Vec<Mat4>> = skels.iter().map(|(_, b)| world_bind(b)).collect();
    let mut geom_bind: BTreeMap<usize, Mat4> = BTreeMap::new();
    let consistent = |bind: &[Mat4], ibms: &[[f64; 16]], used: &BTreeSet<usize>| -> (Option<Mat4>, bool) {
        // (G, unused joints disagree)
        let g: Vec<Mat4> = bind.iter().zip(ibms).map(|(b, i)| mat4_mul(b, i)).collect();
        let Some(&first_used) = used.iter().next() else { return (Some(g.first().copied().unwrap_or(IDENTITY)), false) };
        let g0 = g[first_used];
        let tol = |a: &Mat4, b: &Mat4| mat4_max_abs_diff(a, b) <= 1e-6 * a.iter().fold(1.0f64, |m, x| m.max(x.abs()));
        let used_ok = used.iter().all(|&j| tol(&g[j], &g0));
        let all_ok = g.iter().all(|x| tol(x, &g0));
        (used_ok.then_some(g0), used_ok && !all_ok)
    };
    let mut ibm_rebased = BTreeSet::new();
    let mut ibm_unused = 0usize;
    let mut ibm_approx = 0usize;
    for (mi, md) in meshes.iter().enumerate() {
        let Some(sk) = &md.skin else { continue };
        let s = md.info.skin_skeleton as usize;
        let nb = skels[s].1.len();
        if sk.inverse_bind_matrices.len() != nb {
            issue(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "USD_IBM_DERIVED",
                format!("mesh {mi}: {} inverse bind matrices for {nb} bones; the skeleton's bind pose is used", sk.inverse_bind_matrices.len()),
            );
            geom_bind.insert(mi, IDENTITY);
            continue;
        }
        let used: BTreeSet<usize> = sk.bones.iter().zip(sk.weights).filter(|(_, w)| **w != 0.0).map(|(b, _)| *b as usize).filter(|&b| b < nb).collect();
        match consistent(&bind_w[s], sk.inverse_bind_matrices, &used) {
            (Some(g), unused) => {
                geom_bind.insert(mi, g);
                ibm_unused += usize::from(unused);
            }
            (None, _) if !ibm_rebased.contains(&s) => {
                // Bind transforms from this mesh's inverse binds (exact skinning for it).
                bind_w[s] = sk.inverse_bind_matrices.iter().map(|m| mat4_inverse(m).unwrap_or(IDENTITY)).collect();
                ibm_rebased.insert(s);
                geom_bind.insert(mi, IDENTITY);
            }
            (None, _) => {
                ibm_approx += 1;
                geom_bind.insert(mi, IDENTITY);
            }
        }
    }
    // Meshes checked before a rebase are checked again against the new binds.
    for (mi, md) in meshes.iter().enumerate() {
        let Some(sk) = &md.skin else { continue };
        let s = md.info.skin_skeleton as usize;
        if !ibm_rebased.contains(&s) || sk.inverse_bind_matrices.len() != skels[s].1.len() {
            continue;
        }
        let used: BTreeSet<usize> = sk.bones.iter().map(|b| *b as usize).filter(|&b| b < skels[s].1.len()).collect();
        if let (Some(g), _) = consistent(&bind_w[s], sk.inverse_bind_matrices, &used) {
            geom_bind.insert(mi, g);
        }
    }
    for s in &ibm_rebased {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "USD_BIND_FROM_IBM",
            format!(
                "skeleton {s} '{}': its bind pose does not match the inverse bind matrices; bindTransforms are written from the inverse bind matrices (skinning exact, bind pose re-derived on import)",
                skels[*s].0
            ),
        );
    }
    if ibm_approx > 0 {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_HIGH,
            "USD_IBM_APPROXIMATED",
            format!(
                "{ibm_approx} mesh(es) bind the same skeleton with incompatible inverse bind matrices; USD has one bind pose per skeleton, so their skinning is approximated"
            ),
        );
    }
    if ibm_unused > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_IBM_UNUSED_JOINTS",
            format!(
                "{ibm_unused} mesh(es) have inverse bind matrices for joints they do not use that differ from the bind pose; re-imported from the bind pose"
            ),
        );
    }
    let mut mirrored = 0usize;
    for (_, bones) in &skels {
        for b in bones {
            for t in [&b.rest_local, &b.bind_local] {
                let neg = t.s.iter().filter(|x| **x < 0.0).count();
                if neg > 0 && !(neg == 1 && t.s[0] < 0.0) {
                    mirrored += 1;
                }
            }
        }
    }
    if mirrored > 0 {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "USD_JOINT_MIRROR",
            format!(
                "{mirrored} joint transform(s) with negative scale: USD stores matrices, which decompose back with the mirror on X (same matrix, different TRS)"
            ),
        );
    }

    // ---- clips: time codes
    let all_times: Vec<f32> = clips.iter().flat_map(|(_, chs)| chs.iter().flat_map(|c| c.times.iter().copied())).filter(|t| t.is_finite()).collect();
    let tcps = [24.0f64, 30.0, 60.0, 25.0, 50.0, 120.0]
        .into_iter()
        .find(|f| all_times.iter().all(|t| (f64::from(*t) * f - (f64::from(*t) * f).round()).abs() < 1e-3))
        .unwrap_or(24.0);
    // Time code of a key: the whole frame when that reads back as the same
    // f32 time (keys stored as f32 seconds are rarely exact multiples).
    let tc = |t: f32| {
        let x = f64::from(t) * tcps;
        let r = x.round();
        if (x - r).abs() < 1e-3 && (r / tcps) as f32 == t { r } else { x }
    };
    let (t_min, t_max) = all_times.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), &t| (a.min(tc(t)), b.max(tc(t))));

    // Blend shape tokens per mesh (unique within each skeleton binding).
    let mut shape_tokens: Vec<Vec<String>> = meshes.iter().map(|m| m.morphs.iter().map(|x| x.name.clone()).collect()).collect();
    for toks in shape_tokens.iter_mut() {
        let mut seen = BTreeSet::new();
        for (k, tk) in toks.iter_mut().enumerate() {
            if tk.is_empty() {
                *tk = format!("shape{k}");
            }
            if !seen.insert(tk.clone()) {
                *tk = format!("{tk}_{k}");
                seen.insert(tk.clone());
            }
        }
    }
    let binding_of_mesh: Vec<Option<SkelKey>> = (0..meshes.len()).map(bind_key).collect();
    {
        let mut by_key: BTreeMap<SkelKey, Vec<usize>> = BTreeMap::new();
        for (m, k) in binding_of_mesh.iter().enumerate() {
            if let Some(k) = k {
                by_key.entry(*k).or_default().push(m);
            }
        }
        for ms in by_key.values() {
            let mut count: BTreeMap<String, usize> = BTreeMap::new();
            for &m in ms {
                for tk in &shape_tokens[m] {
                    *count.entry(tk.clone()).or_default() += 1;
                }
            }
            for &m in ms {
                for tk in shape_tokens[m].iter_mut() {
                    if count.get(tk).copied().unwrap_or(0) > 1 {
                        *tk = format!("{}_{tk}", usda::sanitize(&meshes[m].name));
                    }
                }
            }
        }
    }

    // SkelAnimations: (clip, skeleton key) with something to animate.
    struct Anim {
        clip: usize,
        key: SkelKey,
        name: String,
        path: String,
        bones: Vec<usize>,
        meshes: Vec<usize>,
    }
    let mut anims: Vec<Anim> = Vec::new();
    let mut anim_names = Names::default();
    let mut clip_json: Vec<J> = Vec::new();
    let (mut lost, mut cubic, mut resampled, mut half_kept, mut node_json) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for (ci, (cname, chs)) in clips.iter().enumerate() {
        let mut per_key: BTreeMap<SkelKey, (BTreeSet<usize>, BTreeSet<usize>)> = BTreeMap::new();
        let mut cj: Vec<J> = Vec::new();
        for ch in chs {
            let wdt = width_of(ch);
            let interp = match ch.interpolation {
                RIG_INTERP_STEP => "step",
                _ => "linear",
            };
            if ch.interpolation == RIG_INTERP_CUBIC_SPLINE {
                cubic += 1;
            }
            let path = match ch.path {
                RIG_ANIM_PATH_TRANSLATION => "translation",
                RIG_ANIM_PATH_ROTATION => "rotation",
                RIG_ANIM_PATH_SCALE => "scale",
                _ => "weights",
            };
            let mut e = json!({ "path": path, "interp": interp, "times": ch.times, "target": ch.target, "bone": ch.bone });
            let ok = match ch.target_kind {
                RIG_ANIM_TARGET_BONE => {
                    e["kind"] = "bone".into();
                    let ok = usize::try_from(ch.target).ok().zip(usize::try_from(ch.bone).ok()).filter(|&(s, b)| {
                        s < skels.len()
                            && b < skels[s].1.len()
                            && ch.path != RIG_ANIM_PATH_WEIGHTS
                            && wdt == if ch.path == RIG_ANIM_PATH_ROTATION { 4 } else { 3 }
                    });
                    if let Some((s, b)) = ok {
                        per_key.entry(SkelKey::Real(s)).or_default().0.insert(b);
                        if ch.path == RIG_ANIM_PATH_SCALE {
                            let vals: Vec<f32> = (0..ch.times.len()).flat_map(|k| sample(ch, wdt, ch.times[k])).collect();
                            if vals.iter().any(|v| half_round(*v) != *v) {
                                e["values"] = json!(vals);
                                half_kept += 1;
                            }
                        }
                    }
                    ok.is_some()
                }
                RIG_ANIM_TARGET_NODE => {
                    e["kind"] = "node".into();
                    let ok = usize::try_from(ch.target)
                        .ok()
                        .filter(|&n| n < nn && ch.path != RIG_ANIM_PATH_WEIGHTS && wdt == if ch.path == RIG_ANIM_PATH_ROTATION { 4 } else { 3 });
                    if ok.is_some() && ci > 0 {
                        let vals: Vec<f32> = (0..ch.times.len()).flat_map(|k| sample(ch, wdt, ch.times[k])).collect();
                        e["values"] = json!(vals);
                        node_json += 1;
                    }
                    ok.is_some()
                }
                _ => {
                    e["kind"] = "morph".into();
                    let ok = usize::try_from(ch.target)
                        .ok()
                        .filter(|&m| m < meshes.len() && wdt == meshes[m].morphs.len() && wdt > 0)
                        .filter(|&m| binding_of_mesh[m].is_some());
                    if let Some(m) = ok
                        && let Some(k) = binding_of_mesh[m]
                    {
                        per_key.entry(k).or_default().1.insert(m);
                    }
                    ok.is_some()
                }
            };
            if ok {
                cj.push(e);
            } else {
                lost += 1;
            }
        }
        for (key, (bones, ms)) in per_key {
            let label = match key {
                SkelKey::Real(s) => skels[s].0.clone(),
                SkelKey::Morph(m) => meshes[m].name.clone(),
            };
            let name = anim_names.take(&format!("{cname}_{label}"));
            let path = format!("{}/{name}", anim_scope.map_or(String::new(), |a| prims[a].path.clone()));
            anims.push(Anim { clip: ci, key, name, path, bones: bones.into_iter().collect(), meshes: ms.into_iter().collect() });
        }
        clip_json.push(json!({ "name": cname, "channels": cj }));
    }
    if lost > 0 {
        issue(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "USD_ANIMATION_CHANNEL_DROPPED",
            format!("{lost} animation channel(s) dropped: their bone, node or mesh is not written, or the value count does not match"),
        );
    }
    if cubic > 0 {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "USD_ANIM_CUBIC_SAMPLED",
            format!("{cubic} cubic-spline channel(s): USD time samples interpolate linearly; written as the spline's values at the keys (tangents dropped)"),
        );
    }
    if half_kept > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_SCALE_HALF",
            format!(
                "{half_kept} joint scale channel(s) are not exact in SkelAnimation's half3 scales; the exact values are kept in customLayerData 'bonewrite'"
            ),
        );
    }
    if node_json > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_NODE_ANIM_CUSTOMDATA",
            format!(
                "{node_json} node animation channel(s) of clips after the first: a USD stage has one timeline for xformOps, so they are kept in customLayerData 'bonewrite' only"
            ),
        );
    }
    let first_anim: BTreeMap<SkelKey, String> = {
        let mut m = BTreeMap::new();
        for a in &anims {
            m.entry(a.key).or_insert_with(|| a.path.clone());
        }
        m
    };

    // ---- materials
    let mat_scope = prims.iter().find(|p| p.kind == Kind::Materials).map(|p| p.path.clone());
    let mut mat_path: Vec<String> = Vec::new();
    let mut mat_names = Names::default();
    let mut mat_text = Out { s: String::new(), ind: 0 };
    let mut double_sided_mat = BTreeSet::new();
    let mut lost_tex = 0usize;
    for k in 0..r.material_count() {
        let Some(m) = r.material(k) else {
            mat_path.push(String::new());
            continue;
        };
        let name = mat_names.take(&m.name);
        let path = format!("{}/{name}", mat_scope.clone().unwrap_or_default());
        mat_path.push(path.clone());
        let ext = r.material_ext(k).unwrap_or_default();
        let mut cd = Custom::default();
        cd.int("index", k);
        if name != m.name {
            cd.string("name", &m.name);
        }
        cd.string(
            "alpha_mode",
            match ext.alpha_mode {
                RIG_ALPHA_MASK => "mask",
                RIG_ALPHA_BLEND => "blend",
                _ => "opaque",
            },
        );
        if ext.alpha_mode == RIG_ALPHA_MASK {
            cd.double("alpha_cutoff", f64::from(ext.alpha_cutoff));
        }
        if ext.double_sided != 0 {
            cd.flag("double_sided");
            double_sided_mat.insert(k);
        }
        let tex = |slot| r.material_texture(k, slot).filter(|d| usize::try_from(d.image).ok().and_then(|i| image_asset.get(i)).is_some_and(Option::is_some));
        for slot in [RIG_TEX_BASE_COLOR, RIG_TEX_METALLIC_ROUGHNESS, RIG_TEX_NORMAL, RIG_TEX_OCCLUSION, RIG_TEX_EMISSIVE] {
            if r.material_texture(k, slot).is_some() && tex(slot).is_none() {
                lost_tex += 1;
            }
        }
        let base_tex = tex(RIG_TEX_BASE_COLOR);
        let alpha_used = ext.alpha_mode != RIG_ALPHA_OPAQUE;
        if !alpha_used && m.base_color[3] != 1.0 {
            cd.double("base_alpha", f64::from(m.base_color[3]));
        }
        let o = &mut mat_text;
        o.ind = 2;
        prim_head(o, &format!("def Material {}", quote(&name)), &[], &cd);
        o.line(&format!("token outputs:surface.connect = <{path}/PreviewSurface.outputs:surface>"));
        o.open("def Shader \"PreviewSurface\"");
        o.line("uniform token info:id = \"UsdPreviewSurface\"");
        let shader = |n: &str| format!("<{path}/{n}");
        match &base_tex {
            Some(_) => o.line(&format!("color3f inputs:diffuseColor.connect = {}.outputs:rgb>", shader("BaseColorTexture"))),
            None => o.line(&format!("color3f inputs:diffuseColor = {}", tuple32(&m.base_color[..3]))),
        }
        if ext.emissive_factor != [0.0; 3] || tex(RIG_TEX_EMISSIVE).is_some() {
            match tex(RIG_TEX_EMISSIVE) {
                Some(_) => o.line(&format!("color3f inputs:emissiveColor.connect = {}.outputs:rgb>", shader("EmissiveTexture"))),
                None => o.line(&format!("color3f inputs:emissiveColor = {}", tuple32(&ext.emissive_factor))),
            }
        }
        match tex(RIG_TEX_METALLIC_ROUGHNESS) {
            Some(_) => {
                o.line(&format!("float inputs:metallic.connect = {}.outputs:b>", shader("MetallicRoughnessTexture")));
                o.line(&format!("float inputs:roughness.connect = {}.outputs:g>", shader("MetallicRoughnessTexture")));
            }
            None => {
                o.line(&format!("float inputs:metallic = {}", f32s(m.metallic)));
                o.line(&format!("float inputs:roughness = {}", f32s(m.roughness)));
            }
        }
        if tex(RIG_TEX_NORMAL).is_some() {
            o.line(&format!("normal3f inputs:normal.connect = {}.outputs:rgb>", shader("NormalTexture")));
        }
        if tex(RIG_TEX_OCCLUSION).is_some() {
            o.line(&format!("float inputs:occlusion.connect = {}.outputs:r>", shader("OcclusionTexture")));
        }
        if alpha_used {
            match &base_tex {
                Some(_) => o.line(&format!("float inputs:opacity.connect = {}.outputs:a>", shader("BaseColorTexture"))),
                None => o.line(&format!("float inputs:opacity = {}", f32s(m.base_color[3]))),
            }
            if ext.alpha_mode == RIG_ALPHA_MASK {
                o.line(&format!("float inputs:opacityThreshold = {}", f32s(ext.alpha_cutoff)));
            }
        }
        o.line("int inputs:useSpecularWorkflow = 0");
        o.line("token outputs:surface");
        o.close();
        // Texture shaders, primvar readers and UV transforms.
        let mut readers: BTreeSet<u32> = BTreeSet::new();
        let ns = f64::from(ext.normal_scale);
        let occ = f64::from(ext.occlusion_strength);
        let slots: [TexSlot; 5] = [
            (RIG_TEX_BASE_COLOR, "BaseColorTexture", "sRGB", m.base_color.map(f64::from), [0.0; 4]),
            (RIG_TEX_METALLIC_ROUGHNESS, "MetallicRoughnessTexture", "raw", [1.0, f64::from(m.roughness), f64::from(m.metallic), 1.0], [0.0; 4]),
            (RIG_TEX_NORMAL, "NormalTexture", "raw", [2.0 * ns, 2.0 * ns, 2.0, 1.0], [-ns, -ns, -1.0, 0.0]),
            (RIG_TEX_OCCLUSION, "OcclusionTexture", "raw", [occ, occ, occ, 1.0], [1.0 - occ, 1.0 - occ, 1.0 - occ, 0.0]),
            (
                RIG_TEX_EMISSIVE,
                "EmissiveTexture",
                "sRGB",
                [f64::from(ext.emissive_factor[0]), f64::from(ext.emissive_factor[1]), f64::from(ext.emissive_factor[2]), 1.0],
                [0.0; 4],
            ),
        ];
        for (slot, sname, space, scale, bias) in slots {
            let Some(d) = tex(slot) else { continue };
            let asset = image_asset[d.image as usize].clone().unwrap_or_default();
            let mut tcd = Custom::default();
            if d.mag_filter != RIG_FILTER_UNSET {
                tcd.int("mag_filter", d.mag_filter as usize);
            }
            if d.min_filter != RIG_FILTER_UNSET {
                tcd.int("min_filter", d.min_filter as usize);
            }
            prim_head(o, &format!("def Shader \"{sname}\""), &[], &tcd);
            o.line("uniform token info:id = \"UsdUVTexture\"");
            o.line(&format!("asset inputs:file = {}", usda::asset(&asset)));
            let reader = format!("PrimvarReader_st{}", if d.uv_set == 0 { String::new() } else { d.uv_set.to_string() });
            readers.insert(d.uv_set);
            let st_src = if d.has_transform != 0 { format!("{sname}_Transform") } else { reader.clone() };
            o.line(&format!("float2 inputs:st.connect = <{path}/{st_src}.outputs:result>"));
            let wrap = |w: u32| match w {
                RIG_WRAP_CLAMP_TO_EDGE => "clamp",
                RIG_WRAP_MIRRORED_REPEAT => "mirror",
                _ => "repeat",
            };
            o.line(&format!("token inputs:wrapS = \"{}\"", wrap(d.wrap_u)));
            o.line(&format!("token inputs:wrapT = \"{}\"", wrap(d.wrap_v)));
            o.line(&format!("token inputs:sourceColorSpace = \"{space}\""));
            if scale != [1.0; 4] {
                o.line(&format!("float4 inputs:scale = {}", tuple32(&scale.map(|x| x as f32))));
            }
            if bias != [0.0; 4] {
                o.line(&format!("float4 inputs:bias = {}", tuple32(&bias.map(|x| x as f32))));
            }
            for out in ["float3 outputs:rgb", "float outputs:r", "float outputs:g", "float outputs:b", "float outputs:a"] {
                o.line(out);
            }
            o.close();
            if d.has_transform != 0 {
                // IR UV space (v down) → USD st space (v up), ADR-0058.
                let (r0, s) = (f64::from(d.rotation), [f64::from(d.scale[0]), f64::from(d.scale[1])]);
                let tr = [f64::from(d.offset[0]) + s[1] * r0.sin(), 1.0 - f64::from(d.offset[1]) - s[1] * r0.cos()];
                o.open(&format!("def Shader \"{sname}_Transform\""));
                o.line("uniform token info:id = \"UsdTransform2d\"");
                o.line(&format!("float2 inputs:in.connect = <{path}/{reader}.outputs:result>"));
                o.line(&format!("float inputs:rotation = {}", f32s(r0.to_degrees() as f32)));
                o.line(&format!("float2 inputs:scale = {}", tuple32(&[s[0] as f32, s[1] as f32])));
                o.line(&format!("float2 inputs:translation = {}", tuple32(&[tr[0] as f32, tr[1] as f32])));
                o.line("float2 outputs:result");
                o.close();
            }
        }
        for set in readers {
            let suffix = if set == 0 { String::new() } else { set.to_string() };
            o.open(&format!("def Shader \"PrimvarReader_st{suffix}\""));
            o.line("uniform token info:id = \"UsdPrimvarReader_float2\"");
            o.line(&format!("string inputs:varname = \"st{suffix}\""));
            o.line("float2 outputs:result");
            o.close();
        }
        o.close();
    }
    if lost_tex > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_TEXTURES_DROPPED", format!("{lost_tex} texture slot(s) dropped because their image could not be written"));
    }

    // ---- per-node animation of the first clip (xformOp samples)
    let mut node_anim: BTreeMap<usize, Vec<&ChannelInfo>> = BTreeMap::new();
    if let Some((_, chs)) = clips.first() {
        for ch in chs {
            if ch.target_kind == RIG_ANIM_TARGET_NODE
                && let Some(n) = usize::try_from(ch.target).ok().filter(|&n| n < nn)
                && ch.path != RIG_ANIM_PATH_WEIGHTS
            {
                node_anim.entry(n).or_default().push(ch);
            }
        }
    }

    // ---- weights statistics
    let (mut normalized, mut unweighted, mut bad_bones) = (0usize, 0usize, 0usize);

    // ---- emit the layer
    let mut o = Out { s: String::new(), ind: 0 };
    o.line("#usda 1.0");
    o.line("(");
    o.ind = 1;
    let rig_json = r.rig_json();
    let bag: BTreeMap<String, J> =
        (0..r.extension_count()).filter_map(|i| r.extension(i)).map(|(k, v)| (k, serde_json::from_str(&v).unwrap_or(J::String(v)))).collect();
    let mut layer_cd = Custom::default();
    if !clip_json.is_empty() {
        layer_cd.string("clips", &J::Array(clip_json).to_string());
    }
    if !bag.is_empty() {
        layer_cd.string("extensions", &json!(bag).to_string());
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "USD_BAG_IN_CUSTOMDATA",
            format!("{} extension-bag entr(ies) without a USD place stored in customLayerData 'bonewrite'", bag.len()),
        );
    }
    if !images_json.is_empty() {
        layer_cd.string("images", &J::Array(images_json).to_string());
    }
    if let Some(rj) = &rig_json {
        layer_cd.string("rig", rj);
        let v: J = serde_json::from_str(rj).unwrap_or(J::Null);
        let non_empty = v.get("rig").and_then(J::as_object).is_some_and(|m| m.values().any(|x| x.as_array().is_some_and(|a| !a.is_empty())));
        if non_empty {
            issue(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "USD_RIG_IN_CUSTOMDATA",
                "constraints, rigid parts and other rig data have no UsdSkel schema; stored in customLayerData 'bonewrite' (Bonewrite reads them back)".into(),
            );
        }
    }
    layer_cd.int("version", 1);
    for l in layer_cd.lines("customLayerData") {
        o.line(&l);
    }
    o.line(&format!("defaultPrim = {}", quote(&prims[root].name)));
    o.line(&format!("doc = {}", quote(GENERATOR)));
    if t_min.is_finite() {
        o.line(&format!("endTimeCode = {}", f64s(t_max)));
    }
    o.line("metersPerUnit = 1");
    if t_min.is_finite() {
        o.line(&format!("startTimeCode = {}", f64s(t_min)));
    }
    o.line(&format!("timeCodesPerSecond = {}", f64s(tcps)));
    o.line("upAxis = \"Y\"");
    o.ind = 0;
    o.line(")");
    o.line("");

    struct Ctx<'c, 'a> {
        prims: &'c [P],
        nodes: &'c [NodeInfo],
        skels: &'c [(String, Vec<BoneInfo>)],
        meshes: &'c [MeshD<'a>],
        bind_w: &'c [Vec<Mat4>],
        geom_bind: &'c BTreeMap<usize, Mat4>,
        skel_prim_path: &'c BTreeMap<SkelKey, String>,
        first_anim: &'c BTreeMap<SkelKey, String>,
        mat_path: &'c [String],
        shape_tokens: &'c [Vec<String>],
        binding_of_mesh: &'c [Option<SkelKey>],
        node_anim: &'c BTreeMap<usize, Vec<&'c ChannelInfo<'a>>>,
        double_sided_mat: &'c BTreeSet<usize>,
        mesh_prim_path: &'c BTreeMap<usize, String>,
        tc: &'c dyn Fn(f32) -> f64,
    }
    struct Stats {
        normalized: usize,
        unweighted: usize,
        bad_bones: usize,
        unassigned: usize,
        reordered: usize,
        odd_ranges: usize,
    }
    let mut stats = Stats { normalized: 0, unweighted: 0, bad_bones: 0, unassigned: 0, reordered: 0, odd_ranges: 0 };

    fn xform_ops(o: &mut Out, local: &RigTrs, anim: Option<&Vec<&ChannelInfo>>, tc: &dyn Fn(f32) -> f64) {
        let mut order = Vec::new();
        let ch = |p: u32| anim.and_then(|a| a.iter().find(|c| c.path == p).copied());
        let (tch, rch, sch) = (ch(RIG_ANIM_PATH_TRANSLATION), ch(RIG_ANIM_PATH_ROTATION), ch(RIG_ANIM_PATH_SCALE));
        let samples = |o: &mut Out, head: &str, c: &ChannelInfo, w: usize, f: &dyn Fn(&[f32]) -> String| {
            o.line(&format!("{head}.timeSamples = {{"));
            o.ind += 1;
            for &t in c.times {
                let v = sample(c, w, t);
                o.line(&format!("{}: {},", f64s(tc(t)), f(&v)));
            }
            o.ind -= 1;
            o.line("}");
        };
        let d3 = |v: &[f32]| tuple64(&v.iter().map(|x| f64::from(*x)).collect::<Vec<_>>());
        if local.t != [0.0; 3] || tch.is_some() {
            o.line(&format!("double3 xformOp:translate = {}", tuple64(&local.t)));
            if let Some(c) = tch {
                samples(o, "double3 xformOp:translate", c, 3, &d3);
            }
            order.push("xformOp:translate");
        }
        if local.r != [0.0, 0.0, 0.0, 1.0] || rch.is_some() {
            o.line(&format!("quatd xformOp:orient = {}", quatd_text(&local.r)));
            if let Some(c) = rch {
                samples(o, "quatd xformOp:orient", c, 4, &|v| quatd_text(&[f64::from(v[0]), f64::from(v[1]), f64::from(v[2]), f64::from(v[3])]));
            }
            order.push("xformOp:orient");
        }
        if local.s != [1.0; 3] || sch.is_some() {
            o.line(&format!("double3 xformOp:scale = {}", tuple64(&local.s)));
            if let Some(c) = sch {
                samples(o, "double3 xformOp:scale", c, 3, &d3);
            }
            order.push("xformOp:scale");
        }
        o.line(&format!("uniform token[] xformOpOrder = {}", tokens(&order)));
    }

    fn emit_mesh(o: &mut Out, cx: &Ctx, st: &mut Stats, mi: usize, mut cd: Custom, node: Option<usize>, prim_name: &str) {
        let md = &cx.meshes[mi];
        cd.int("mesh", mi);
        if md.name != prim_name {
            cd.string("mesh_name", &md.name);
        }
        let skinned = md.skin.is_some();
        let binding = cx.binding_of_mesh[mi];
        let has_shapes = !md.morphs.is_empty();
        let mut api: Vec<&str> = Vec::new();
        if skinned || has_shapes || binding.is_some() {
            api.push("SkelBindingAPI");
        }
        let idx = md.info.indices;
        let tri_count = idx.len() / 3;
        // Submeshes → whole-mesh binding or GeomSubsets.
        let mut subsets: Vec<(Vec<usize>, i32)> = Vec::new();
        let mut mesh_mat: i32 = -1;
        let valid: Vec<(u32, u32, i32)> =
            md.subs.iter().copied().filter(|&(s, c, _)| s % 3 == 0 && c % 3 == 0 && (s + c) as usize <= idx.len() && c > 0).collect();
        st.odd_ranges += md.subs.len() - valid.len();
        if let [(0, c, m)] = valid.as_slice()
            && *c as usize == idx.len()
        {
            mesh_mat = *m;
        } else if !valid.is_empty() {
            let mut covered = vec![false; tri_count];
            let mut last_end = 0u32;
            for &(s, c, m) in &valid {
                if s < last_end {
                    st.reordered += 1;
                }
                last_end = last_end.max(s + c);
                let faces: Vec<usize> = ((s / 3) as usize..((s + c) / 3) as usize).filter(|&f| !std::mem::replace(&mut covered[f], true)).collect();
                subsets.push((faces, m));
            }
            if covered.iter().any(|c| !c) {
                st.unassigned += 1;
            }
            let contiguous_from_zero = valid.first().is_some_and(|v| v.0 == 0);
            if !contiguous_from_zero {
                st.reordered += 1;
            }
        }
        let mat_ok = |m: i32| usize::try_from(m).ok().filter(|&m| m < cx.mat_path.len() && !cx.mat_path[m].is_empty());
        if mat_ok(mesh_mat).is_some() || subsets.iter().any(|(_, m)| mat_ok(*m).is_some()) {
            api.push("MaterialBindingAPI");
        }
        prim_head(o, &format!("def Mesh {}", quote(prim_name)), &api, &cd);
        let ds = std::iter::once(mesh_mat).chain(subsets.iter().map(|s| s.1)).filter_map(mat_ok).any(|m| cx.double_sided_mat.contains(&m));
        if ds {
            o.line("uniform bool doubleSided = 1");
        }
        let pos = md.info.positions;
        if !pos.is_empty() {
            let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for p in pos {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            o.line(&format!("float3[] extent = [{}, {}]", tuple32(&lo), tuple32(&hi)));
        }
        o.line(&format!("int[] faceVertexCounts = {}", ints(&vec![3; tri_count])));
        o.line(&format!("int[] faceVertexIndices = {}", ints(&idx[..tri_count * 3])));
        if let Some(n) = md.normals.filter(|n| n.len() == pos.len() * 3) {
            o.line(&format!("normal3f[] normals = {} (", array32(n, 3)));
            o.line("    interpolation = \"vertex\"");
            o.line(")");
        }
        o.line(&format!("point3f[] points = {}", array32(pos.as_flattened(), 3)));
        for (k, uv) in md.uvs.iter().enumerate().filter(|(_, uv)| uv.len() == pos.len() * 2) {
            let flipped: Vec<f32> = uv.chunks(2).flat_map(|t| [t[0], 1.0 - t[1]]).collect();
            let name = if k == 0 { "st".to_string() } else { format!("st{k}") };
            o.line(&format!("texCoord2f[] primvars:{name} = {} (", array32(&flipped, 2)));
            o.line("    interpolation = \"vertex\"");
            o.line(")");
        }
        for (k, c) in md.colors.iter().enumerate().filter(|(_, c)| c.len() == pos.len() * 4) {
            if k == 0 {
                let rgb: Vec<f32> = c.chunks(4).flat_map(|x| [x[0], x[1], x[2]]).collect();
                let a: Vec<f32> = c.chunks(4).map(|x| x[3]).collect();
                o.line(&format!("color3f[] primvars:displayColor = {} (", array32(&rgb, 3)));
                o.line("    interpolation = \"vertex\"");
                o.line(")");
                o.line(&format!("float[] primvars:displayOpacity = {} (", array32(&a, 1)));
                o.line("    interpolation = \"vertex\"");
                o.line(")");
            } else {
                o.line(&format!("color4f[] primvars:color{k} = {} (", array32(c, 4)));
                o.line("    interpolation = \"vertex\"");
                o.line(")");
            }
        }
        if let Some(tg) = md.tangents.filter(|t| t.len() == pos.len() * 4) {
            o.line(&format!("float4[] primvars:bonewrite:tangent = {} (", array32(tg, 4)));
            o.line("    interpolation = \"vertex\"");
            o.line(")");
        }
        // Skin.
        if let Some(sk) = &md.skin {
            let s = md.info.skin_skeleton as usize;
            let nb = cx.skels[s].1.len();
            let mut per: Vec<Vec<(u32, f32)>> = Vec::with_capacity(pos.len());
            let mut at = 0usize;
            for &c in sk.counts {
                let mut v: Vec<(u32, f32)> = Vec::new();
                for k in 0..c as usize {
                    let (b, w) = (sk.bones.get(at + k).copied().unwrap_or(0), sk.weights.get(at + k).copied().unwrap_or(0.0));
                    if (b as usize) < nb {
                        v.push((b, w));
                    } else {
                        st.bad_bones += 1;
                    }
                }
                at += c as usize;
                v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                let sum: f64 = v.iter().map(|x| f64::from(x.1)).sum();
                if v.is_empty() || sum <= 0.0 {
                    st.unweighted += 1;
                } else if (sum - 1.0).abs() > 1e-4 {
                    st.normalized += 1;
                    v.iter_mut().for_each(|x| x.1 = (f64::from(x.1) / sum) as f32);
                }
                per.push(v);
            }
            per.resize(pos.len(), Vec::new());
            let es = per.iter().map(Vec::len).max().unwrap_or(0).max(1);
            let mut ji = Vec::with_capacity(pos.len() * es);
            let mut jw = Vec::with_capacity(pos.len() * es);
            for v in &per {
                for k in 0..es {
                    let (b, w) = v.get(k).copied().unwrap_or((0, 0.0));
                    ji.push(b);
                    jw.push(w);
                }
            }
            o.line(&format!("matrix4d primvars:skel:geomBindTransform = {}", matrix(cx.geom_bind.get(&mi).unwrap_or(&IDENTITY))));
            o.line(&format!("int[] primvars:skel:jointIndices = {} (", ints(&ji)));
            o.line(&format!("    elementSize = {es}"));
            o.line("    interpolation = \"vertex\"");
            o.line(")");
            o.line(&format!("float[] primvars:skel:jointWeights = {} (", array32(&jw, 1)));
            o.line(&format!("    elementSize = {es}"));
            o.line("    interpolation = \"vertex\"");
            o.line(")");
        }
        // Blend shapes.
        let mut shape_names = Names::default();
        let shape_prims: Vec<String> = md.morphs.iter().map(|m| shape_names.take(if m.name.is_empty() { "shape" } else { &m.name })).collect();
        let mesh_path = cx.mesh_prim_path.get(&mi).cloned().unwrap_or_default();
        if has_shapes {
            o.line(&format!("uniform token[] skel:blendShapes = {}", tokens(&cx.shape_tokens[mi])));
            let targets: Vec<String> = shape_prims.iter().map(|n| format!("<{mesh_path}/{n}>")).collect();
            o.line(&format!("rel skel:blendShapeTargets = [{}]", targets.join(", ")));
        }
        if let Some(k) = binding
            && let Some(p) = cx.skel_prim_path.get(&k)
        {
            o.line(&format!("rel skel:skeleton = <{p}>"));
        }
        if let Some(m) = mat_ok(mesh_mat) {
            o.line(&format!("rel material:binding = <{}>", cx.mat_path[m]));
        }
        if !subsets.is_empty() {
            o.line("uniform token subsetFamily:materialBind:familyType = \"nonOverlapping\"");
        }
        o.line("uniform token subdivisionScheme = \"none\"");
        if let Some(n) = node {
            xform_ops(o, &cx.nodes[n].local, cx.node_anim.get(&n), cx.tc);
        }
        let mut sub_names = Names::default();
        for n in &shape_prims {
            sub_names.reserve(n);
        }
        for (k, m) in md.morphs.iter().enumerate() {
            let mut bcd = Custom::default();
            if m.name != shape_prims[k] {
                bcd.string("name", &m.name);
            }
            if m.default_weight != 0.0 {
                bcd.double("default_weight", f64::from(m.default_weight));
            }
            prim_head(o, &format!("def BlendShape {}", quote(&shape_prims[k])), &[], &bcd);
            let nz: Vec<usize> =
                (0..m.position_deltas.len()).filter(|&v| m.position_deltas[v] != [0.0; 3] || m.normal_deltas.is_some_and(|n| n[v] != [0.0; 3])).collect();
            let sparse = nz.len() < m.position_deltas.len();
            let pick = |d: &[[f32; 3]]| -> Vec<f32> { if sparse { nz.iter().flat_map(|&v| d[v]).collect() } else { d.as_flattened().to_vec() } };
            if let Some(n) = m.normal_deltas {
                o.line(&format!("uniform vector3f[] normalOffsets = {}", array32(&pick(n), 3)));
            }
            o.line(&format!("uniform vector3f[] offsets = {}", array32(&pick(m.position_deltas), 3)));
            if sparse {
                o.line(&format!("uniform int[] pointIndices = {}", ints(&nz)));
            }
            o.close();
        }
        for (k, (faces, m)) in subsets.iter().enumerate() {
            let label = mat_ok(*m).map_or_else(|| format!("subset{k}"), |mm| cx.mat_path[mm].rsplit('/').next().unwrap_or("subset").to_string());
            let sn = sub_names.take(&label);
            let api: &[&str] = if mat_ok(*m).is_some() { &["MaterialBindingAPI"] } else { &[] };
            let mut scd = Custom::default();
            scd.int("submesh", k);
            prim_head(o, &format!("def GeomSubset {}", quote(&sn)), api, &scd);
            o.line("uniform token elementType = \"face\"");
            o.line("uniform token familyName = \"materialBind\"");
            o.line(&format!("int[] indices = {}", ints(faces)));
            if let Some(mm) = mat_ok(*m) {
                o.line(&format!("rel material:binding = <{}>", cx.mat_path[mm]));
            }
            o.close();
        }
    }

    fn emit_skel(o: &mut Out, cx: &Ctx, key: SkelKey, marker: u8, name: &str) {
        let mut cd = Custom::default();
        let anim = cx.first_anim.get(&key);
        let api: &[&str] = &["SkelBindingAPI"];
        match key {
            SkelKey::Real(s) => {
                let (sname, bones) = &cx.skels[s];
                cd.int("skeleton", s);
                if sname != name {
                    cd.string("name", sname);
                }
                match marker {
                    0 => cd.flag("fold"),
                    _ => cd.flag("unowned"),
                }
                let extra: Vec<J> =
                    bones.iter().map(|b| json!({ "id": b.id, "length": b.length, "roll": b.roll, "role": b.role, "deform": b.deform })).collect();
                cd.string("bones", &J::Array(extra).to_string());
                prim_head(o, &format!("def Skeleton {}", quote(name)), api, &cd);
                let joint = joint_paths(bones).0;
                let names: Vec<&str> = bones.iter().map(|b| b.name.as_str()).collect();
                let bind: Vec<String> = cx.bind_w[s].iter().map(matrix).collect();
                let rest: Vec<String> = bones.iter().map(|b| matrix(&trs_of(&b.rest_local).to_mat4())).collect();
                o.line(&format!("uniform matrix4d[] bindTransforms = [{}]", bind.join(", ")));
                o.line(&format!("uniform token[] jointNames = {}", tokens(&names)));
                o.line(&format!("uniform token[] joints = {}", tokens(&joint)));
                o.line(&format!("uniform matrix4d[] restTransforms = [{}]", rest.join(", ")));
            }
            SkelKey::Morph(_) => {
                cd.flag("synthetic");
                prim_head(o, &format!("def Skeleton {}", quote(name)), api, &cd);
                o.line("uniform token[] joints = []");
            }
        }
        if let Some(a) = anim {
            o.line(&format!("rel skel:animationSource = <{a}>"));
        }
        o.close();
    }

    fn emit(o: &mut Out, cx: &Ctx, st: &mut Stats, p: usize, mat_text: &str, anim_text: &str) {
        let pr = &cx.prims[p];
        let name = pr.name.as_str();
        match pr.kind {
            Kind::Root | Kind::Wrapper => {
                let mut cd = Custom::default();
                cd.flag("synthetic");
                let ty = if pr.kind == Kind::Wrapper { "SkelRoot" } else { "Xform" };
                prim_head(o, &format!("def {ty} {}", quote(name)), &[], &cd);
            }
            Kind::Node(i) => {
                let n = &cx.nodes[i];
                let mut cd = Custom::default();
                cd.int("node", i);
                if n.name != name {
                    cd.string("name", &n.name);
                }
                if pr.inline_mesh {
                    let mi = usize::try_from(n.mesh).unwrap_or(0);
                    emit_mesh(o, cx, st, mi, cd, Some(i), name);
                } else {
                    let ty = if pr.skelroot { "SkelRoot" } else { "Xform" };
                    prim_head(o, &format!("def {ty} {}", quote(name)), &[], &cd);
                    xform_ops(o, &n.local, cx.node_anim.get(&i), cx.tc);
                }
            }
            Kind::Skel(key, marker) => {
                emit_skel(o, cx, key, marker, name);
                return;
            }
            Kind::MeshPrim(mi, node) => {
                let mut cd = Custom::default();
                if node.is_some() {
                    cd.flag("fold");
                } else {
                    cd.flag("unplaced");
                }
                emit_mesh(o, cx, st, mi, cd, None, name);
                o.close();
                return;
            }
            Kind::Materials | Kind::Animations => {
                let mut cd = Custom::default();
                cd.flag("synthetic");
                prim_head(o, &format!("def Scope {}", quote(name)), &[], &cd);
                o.s.push_str(if pr.kind == Kind::Materials { mat_text } else { anim_text });
            }
        }
        for &c in &pr.children {
            emit(o, cx, st, c, mat_text, anim_text);
        }
        o.close();
    }

    // SkelAnimation text (inside the Animations scope, two levels deep at least).
    let anim_depth = anim_scope.map_or(0, |a| prims[a].path.matches('/').count());
    let mut at = Out { s: String::new(), ind: anim_depth };
    for a in &anims {
        let chs = &clips[a.clip].1;
        let mut cd = Custom::default();
        cd.int("clip", a.clip);
        cd.string("clip_name", &clips[a.clip].0);
        if let Some(p) = skel_prim_path.get(&a.key) {
            cd.string("skeleton", p);
        }
        prim_head(&mut at, &format!("def SkelAnimation {}", quote(&a.name)), &[], &cd);
        if let SkelKey::Real(s) = a.key {
            let bones = &skels[s].1;
            let jpaths = joint_paths(bones).0;
            if !a.bones.is_empty() {
                let toks: Vec<&str> = a.bones.iter().map(|&b| jpaths[b].as_str()).collect();
                at.line(&format!("uniform token[] joints = {}", tokens(&toks)));
                for (path, attr) in [
                    (RIG_ANIM_PATH_ROTATION, "quatf[] rotations"),
                    (RIG_ANIM_PATH_SCALE, "half3[] scales"),
                    (RIG_ANIM_PATH_TRANSLATION, "float3[] translations"),
                ] {
                    let mine: Vec<&ChannelInfo> =
                        chs.iter().filter(|c| c.target_kind == RIG_ANIM_TARGET_BONE && c.target == s as i32 && c.path == path).collect();
                    let grid = union_times(mine.iter().copied());
                    let rest_val = |b: usize| -> Vec<f32> {
                        let r = &bones[b].rest_local;
                        match path {
                            RIG_ANIM_PATH_ROTATION => r.r.map(|x| x as f32).to_vec(),
                            RIG_ANIM_PATH_SCALE => r.s.map(|x| x as f32).to_vec(),
                            _ => r.t.map(|x| x as f32).to_vec(),
                        }
                    };
                    let fmt = |v: &[f32]| match path {
                        RIG_ANIM_PATH_ROTATION => quat_text(v),
                        RIG_ANIM_PATH_SCALE => tuple32(&v.iter().map(|x| half_round(*x)).collect::<Vec<_>>()),
                        _ => tuple32(v),
                    };
                    let value_at = |b: usize, t: Option<f32>| -> Vec<f32> {
                        match (mine.iter().find(|c| c.bone == b as i32), t) {
                            (Some(c), Some(t)) => sample(c, width_of(c), t),
                            _ => rest_val(b),
                        }
                    };
                    let row = |t: Option<f32>| -> String {
                        let parts: Vec<String> = a.bones.iter().map(|&b| fmt(&value_at(b, t))).collect();
                        format!("[{}]", parts.join(", "))
                    };
                    if grid.is_empty() {
                        at.line(&format!("{attr} = {}", row(None)));
                        continue;
                    }
                    if mine.iter().any(|c| c.times != grid.as_slice()) {
                        resampled += 1;
                    }
                    at.line(&format!("{attr}.timeSamples = {{"));
                    at.ind += 1;
                    for &t in &grid {
                        at.line(&format!("{}: {},", f64s(tc(t)), row(Some(t))));
                    }
                    at.ind -= 1;
                    at.line("}");
                }
            }
        }
        if !a.meshes.is_empty() {
            let mut toks: Vec<String> = Vec::new();
            let mut src: Vec<(usize, usize)> = Vec::new(); // (mesh, morph)
            for &m in &a.meshes {
                for (k, tk) in shape_tokens[m].iter().enumerate() {
                    toks.push(tk.clone());
                    src.push((m, k));
                }
            }
            let mine: Vec<&ChannelInfo> = chs.iter().filter(|c| c.target_kind == RIG_ANIM_TARGET_MORPH && a.meshes.contains(&(c.target as usize))).collect();
            let grid = union_times(mine.iter().copied());
            at.line(&format!("uniform token[] blendShapes = {}", tokens(&toks)));
            at.line("float[] blendShapeWeights.timeSamples = {");
            at.ind += 1;
            if mine.iter().any(|c| c.times != grid.as_slice()) {
                resampled += 1;
            }
            for &t in &grid {
                let mut vals = Vec::with_capacity(src.len());
                let mut cache: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
                for &(m, k) in &src {
                    let v = cache.entry(m).or_insert_with(|| match mine.iter().find(|c| c.target == m as i32) {
                        Some(c) => sample(c, width_of(c), t),
                        None => meshes[m].morphs.iter().map(|x| x.default_weight).collect(),
                    });
                    vals.push(v.get(k).copied().unwrap_or(0.0));
                }
                at.line(&format!("{}: {},", f64s(tc(t)), array32(&vals, 1)));
            }
            at.ind -= 1;
            at.line("}");
        }
        at.close();
    }
    if resampled > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_ANIM_RESAMPLED",
            format!(
                "{resampled} SkelAnimation attribute(s) hold joints keyed at different times: written on the union of the key times (the original key times are kept in customLayerData 'bonewrite')"
            ),
        );
    }

    let tc_ref: &dyn Fn(f32) -> f64 = &tc;
    let cx = Ctx {
        prims: &prims,
        nodes: &nodes,
        skels: &skels,
        meshes: &meshes,
        bind_w: &bind_w,
        geom_bind: &geom_bind,
        skel_prim_path: &skel_prim_path,
        first_anim: &first_anim,
        mat_path: &mat_path,
        shape_tokens: &shape_tokens,
        binding_of_mesh: &binding_of_mesh,
        node_anim: &node_anim,
        double_sided_mat: &double_sided_mat,
        mesh_prim_path: &mesh_prim_path,
        tc: tc_ref,
    };
    // Material text was rendered at indent 2 (inside root + scope); re-indent for its depth.
    let mat_depth = prims.iter().find(|p| p.kind == Kind::Materials).map_or(2, |p| p.path.matches('/').count());
    let mat_text = reindent(&mat_text.s, 2, mat_depth);
    emit(&mut o, &cx, &mut stats, root, &mat_text, &at.s);
    normalized += stats.normalized;
    unweighted += stats.unweighted;
    bad_bones += stats.bad_bones;
    if normalized > 0 {
        issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "USD_WEIGHTS_NORMALIZED",
            format!("{normalized} vertex weight set(s) did not sum to 1; normalised (UsdSkel expects normalised weights)"),
        );
    }
    if unweighted > 0 {
        issue(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "USD_UNWEIGHTED_VERTICES",
            format!("{unweighted} skinned vertex(es) have no influence; written with zero weights (UsdSkel leaves them in bind space)"),
        );
    }
    if bad_bones > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "USD_INFLUENCE_INVALID", format!("{bad_bones} influence(s) name a bone the skeleton does not have; dropped"));
    }
    if stats.unassigned > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_UNASSIGNED_TRIANGLES",
            format!("{} mesh(es) have triangles outside every submesh; they are in no GeomSubset and read back as one extra submesh", stats.unassigned),
        );
    }
    if stats.reordered > 0 {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "USD_SUBMESH_REORDERED",
            format!(
                "{} mesh(es) have submeshes out of index order or overlapping; GeomSubsets are face sets, so they read back as contiguous ranges in submesh order",
                stats.reordered
            ),
        );
    }
    if stats.odd_ranges > 0 {
        issue(RIG_CAT_DROPPED, RIG_SEV_LOW, "USD_SUBMESH_INVALID", format!("{} submesh range(s) not on triangle boundaries dropped", stats.odd_ranges));
    }
    if meshes.iter().any(|m| !m.uvs.is_empty()) {
        issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "USD_UV_FLIPPED", "UV origin moved from top-left (IR) to bottom-left (USD st): v = 1 - v".into());
    }
    (Some(Built { layer: o.s, files }), issues)
}

/// Re-indent a pre-rendered block from `from` to `to` levels.
fn reindent(s: &str, from: usize, to: usize) -> String {
    let mut out = String::with_capacity(s.len());
    for l in s.lines() {
        let body = l.strip_prefix(&"    ".repeat(from)).unwrap_or(l);
        if !body.is_empty() {
            out.push_str(&"    ".repeat(to));
        }
        out.push_str(body);
        out.push('\n');
    }
    out
}
