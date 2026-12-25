//! IR → URDF or SDF (ADR-0059).
//!
//! One link per bone of every skeleton (plus a synthetic `base_link` when
//! URDF needs one tree: several roots or no skeleton at all). A joint per
//! non-root link from the bone's hinge / slider / fixed / ball constraint
//! (a driver becomes `<mimic>`), the joint origin from the rest pose
//! (Y-up → Z-up by conjugation with `C⁻¹`), and everything the importer
//! kept in the bone extension `urdf:joint` (limits' effort and velocity
//! come from the constraint properties `urdf:effort` / `urdf:velocity`).
//! A bone without any of that becomes a fixed joint (reported).
//!
//! Meshes are split per link and material: a triangle goes to the link its
//! three vertices are rigidly bound to (or, for a blended skin, to the
//! bone with the most weight, reported). A visual the importer made from a
//! primitive and that is unchanged (same name and geometry hash, still
//! rigid on its bone, bind pose = rest pose) is written back as that
//! primitive; every other visual is written as a sibling OBJ file in the
//! link frame. `build` runs for `validate` and for `write`, so the user is
//! warned about exactly what is written.

use crate::model::*;
use crate::read::{MOVE, ROT, geometry_hash, principal};
use crate::xml::escape;
use bw_math::{IDENTITY, Mat4, Trs, Vec3, mat4_inverse, mat4_max_abs_diff, mat4_mul, mat4_transform_point};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value as J};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

#[derive(Default)]
struct Issues {
    list: Vec<Issue>,
    seen: BTreeSet<(&'static str, String)>,
}

impl Issues {
    fn add(&mut self, category: u32, severity: u32, code: &'static str, message: impl Into<String>) {
        let message = message.into();
        if self.seen.insert((code, message.clone())) {
            self.list.push(Issue { category, severity, code, message });
        }
    }
}

pub const GENERATOR: &str = concat!("Bonewrite URDF/SDF exporter ", env!("CARGO_PKG_VERSION"));

/// SDF's "unlimited" joint limit, also written for unlimited URDF
/// revolute / prismatic joints (URDF requires a `<limit>`).
pub const UNLIMITED: f64 = 1e16;

/// What the build writes.
#[derive(Clone, Default)]
pub struct Target {
    pub sdf: bool,
    /// Prepended to every sibling file name in the written URIs.
    pub uri_prefix: String,
}

pub struct Built {
    pub main: String,
    /// (file name beside the main file, bytes)
    pub files: Vec<(String, Vec<u8>)>,
}

/// Export options: `mesh_uri_prefix` (string).
pub fn parse_opts(json: &str) -> Result<String, String> {
    let v: J = serde_json::from_str(json).map_err(|e| format!("options are not JSON: {e}"))?;
    match v.get("mesh_uri_prefix") {
        None | Some(J::Null) => Ok(String::new()),
        Some(J::String(s)) => Ok(s.clone()),
        Some(_) => Err("mesh_uri_prefix must be a string".into()),
    }
}

pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, &Target::default()).1
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, options: &str) -> Result<(), i32> {
    host.checkpoint(0.0, "building robot description")?;
    let r = SceneReader::new(host, scene);
    let report = |cat: u32, sev: u32, code: &str, msg: &str| {
        let (c, m) = (c_string(code), c_string(msg));
        (host.raw().scene_report)(scene as *mut RigScene, cat, sev, c.as_ptr(), m.as_ptr());
    };
    let prefix = match parse_opts(options) {
        Ok(p) => p,
        Err(e) => {
            report(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_OPTIONS_INVALID", &e);
            return Err(RIG_ERR_INVALID);
        }
    };
    let t = Target { sdf: path.to_ascii_lowercase().ends_with(".sdf"), uri_prefix: prefix };
    let plan: BTreeSet<(&str, String)> = plan_issues(&r).into_iter().map(|i| (i.code, i.message)).collect();
    let (out, issues) = build(&r, &t);
    for i in &issues {
        if !plan.contains(&(i.code, i.message.clone())) {
            report(i.category, i.severity, i.code, &i.message);
        }
    }
    let Some(out) = out else { return Err(RIG_ERR_FORMAT) };
    host.checkpoint(0.8, "writing files")?;
    // Sibling files first, so a failure never leaves a description naming a missing file.
    let dir = &path[..path.rfind(['/', '\\']).map_or(0, |i| i + 1)];
    for (file, data) in &out.files {
        host.write_file(&format!("{dir}{file}"), data)?;
    }
    host.write_file(path, out.main.as_bytes())?;
    host.progress(1.0, "robot description written");
    Ok(())
}

// ------------------------------------------------------------------ helpers

fn trs_m(t: &RigTrs) -> Mat4 {
    Trs { t: t.t, r: t.r, s: t.s }.to_mat4()
}

fn scaled(m: &Mat4) -> bool {
    let (t, _) = Trs::from_mat4(m);
    t.s.iter().any(|s| (s - 1.0).abs() > 1e-6)
}

/// File-name-safe form of a name.
pub(crate) fn sanitize(s: &str) -> String {
    let o: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    if o.is_empty() { "_".into() } else { o }
}

fn unique(set: &mut BTreeSet<String>, want: &str, fallback: &str) -> String {
    let base = if want.is_empty() { fallback } else { want };
    let mut n = base.to_string();
    let mut k = 2;
    while set.contains(&n) {
        n = format!("{base}_{k}");
        k += 1;
    }
    set.insert(n.clone());
    n
}

fn f32s(x: f64) -> String {
    let v = x as f32;
    if v == 0.0 { "0".into() } else { format!("{v}") }
}

fn node_worlds(nodes: &[NodeInfo]) -> Vec<Mat4> {
    let mut out: Vec<Option<Mat4>> = vec![None; nodes.len()];
    for start in 0..nodes.len() {
        let mut chain = vec![];
        let mut at = start;
        while out[at].is_none() && chain.len() <= nodes.len() {
            chain.push(at);
            match usize::try_from(nodes[at].parent).ok().filter(|&p| p < nodes.len()) {
                Some(p) => at = p,
                None => break,
            }
        }
        for &i in chain.iter().rev() {
            let local = trs_m(&nodes[i].local);
            let parent = usize::try_from(nodes[i].parent).ok().filter(|&p| p < nodes.len() && p != i).and_then(|p| out[p]);
            out[i] = Some(match parent {
                Some(p) => mat4_mul(&p, &local),
                None => local,
            });
        }
    }
    out.into_iter().map(|m| m.unwrap_or(IDENTITY)).collect()
}

/// A tiny indenting XML writer.
struct X {
    s: String,
    depth: usize,
}

impl X {
    fn attrs(a: &[(&str, String)]) -> String {
        a.iter().map(|(k, v)| format!(" {k}=\"{}\"", escape(v))).collect()
    }
    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.s.push_str("  ");
        }
        self.s.push_str(text);
        self.s.push('\n');
    }
    fn open(&mut self, tag: &str, a: &[(&str, String)]) {
        self.line(&format!("<{tag}{}>", Self::attrs(a)));
        self.depth += 1;
    }
    fn close(&mut self, tag: &str) {
        self.depth -= 1;
        self.line(&format!("</{tag}>"));
    }
    fn empty(&mut self, tag: &str, a: &[(&str, String)]) {
        self.line(&format!("<{tag}{}/>", Self::attrs(a)));
    }
    fn text(&mut self, tag: &str, text: &str) {
        self.line(&format!("<{tag}>{}</{tag}>", escape(text)));
    }
}

fn v3(v: &[f64]) -> String {
    nums(v)
}

fn jf(v: Option<&J>) -> Option<f64> {
    v.and_then(J::as_f64)
}

fn jv3(v: Option<&J>) -> Option<Vec3> {
    let a = v?.as_array()?;
    (a.len() == 3).then_some(())?;
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
}

// ------------------------------------------------------------------ model

struct LinkOut {
    name: String,
    /// (skeleton, bone)
    bone: Option<(usize, usize)>,
    parent: Option<usize>,
    /// Rigid canonical (Y-up) world frame.
    w: Mat4,
    ext: Map<String, J>,
    visuals: Vec<VisOut>,
}

enum GeomOut {
    Prim(Geometry),
    /// Sibling OBJ file name.
    File(String),
}

struct VisOut {
    /// Source mesh index.
    mesh: usize,
    name: Option<String>,
    /// In the link frame, Z-up.
    origin: Mat4,
    geom: GeomOut,
    material: i32,
}

struct JointOut {
    name: String,
    kind: String,
    /// `None`: the world (SDF only).
    parent: Option<usize>,
    child: usize,
    origin: Mat4,
    axis: Option<Vec3>,
    /// (lower, upper), ±[`UNLIMITED`] when unbounded.
    limit: Option<(f64, f64)>,
    effort: Option<f64>,
    velocity: Option<f64>,
    dynamics: Option<(f64, f64)>,
    mimic: Option<(String, f64, f64)>,
    calibration: Option<Map<String, J>>,
    safety: Option<Map<String, J>>,
    sdf: Map<String, J>,
}

const MECHANICAL: [&str; 4] = ["hinge", "slider", "fixed", "ball"];
const IMPORT_MAPPED: [&str; 5] = ["revolute", "continuous", "prismatic", "fixed", "ball"];
const URDF_TYPES: [&str; 6] = ["revolute", "continuous", "prismatic", "fixed", "floating", "planar"];
const SDF_TYPES: [&str; 9] = ["continuous", "revolute", "gearbox", "revolute2", "prismatic", "ball", "screw", "universal", "fixed"];
const URDF_EXT_KEYS: [&str; 4] = ["urdf:joint", "urdf:visuals", "urdf:collisions", "urdf:inertial"];

fn owner_of(c: &J) -> Option<(usize, usize)> {
    let o = c.get("owner")?;
    Some((o.get("skeleton")?.as_u64()? as usize, o.get("bone")?.as_u64()? as usize))
}

fn ctype(c: &J) -> &str {
    c.get("kind").and_then(|k| k.get("type")).and_then(J::as_str).unwrap_or("")
}

/// Per-vertex skin: (bone, weight) lists.
fn influences(s: &SkinInfo) -> Vec<Vec<(usize, f64)>> {
    let mut out = Vec::with_capacity(s.counts.len());
    let mut at = 0usize;
    for &c in s.counts {
        let c = c as usize;
        let mut v = vec![];
        for k in at..(at + c).min(s.bones.len()) {
            if s.weights[k] > 0.0 {
                v.push((s.bones[k] as usize, f64::from(s.weights[k])));
            }
        }
        at += c;
        out.push(v);
    }
    out
}

fn normal_rot(m: &Mat4, n: [f64; 3]) -> [f64; 3] {
    // Inverse transpose of the linear part.
    let inv = mat4_inverse(m).unwrap_or(IDENTITY);
    let r = [inv[0] * n[0] + inv[1] * n[1] + inv[2] * n[2], inv[4] * n[0] + inv[5] * n[1] + inv[6] * n[2], inv[8] * n[0] + inv[9] * n[1] + inv[10] * n[2]];
    norm(r).unwrap_or(n)
}

fn blend(ms: &[(Mat4, f64)]) -> Mat4 {
    let total: f64 = ms.iter().map(|(_, w)| w).sum();
    let mut out = [0.0; 16];
    for (m, w) in ms {
        for k in 0..16 {
            out[k] += m[k] * w / total;
        }
    }
    out
}

/// Build the description. `None` only when nothing can be written.
pub(crate) fn build(r: &SceneReader, t: &Target) -> (Option<Built>, Vec<Issue>) {
    let mut is = Issues::default();
    // Validate cannot know the target, so shared messages name both formats.
    let fmt = "URDF/SDF";
    let rig: J = r.rig_json().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(J::Null);
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let nworld = node_worlds(&nodes);

    // ---- bone records (extensions and other fields)
    let mut records: HashMap<(usize, usize), &Map<String, J>> = HashMap::new();
    for b in rig.get("bones").and_then(J::as_array).into_iter().flatten() {
        if let (Some(s), Some(i), Some(o)) = (b.get("skeleton").and_then(J::as_u64), b.get("bone").and_then(J::as_u64), b.as_object()) {
            records.insert((s as usize, i as usize), o);
        }
    }

    // ---- links from bones
    let nsk = r.skeleton_count();
    let mut skels: Vec<(String, Vec<BoneInfo>)> = vec![];
    for s in 0..nsk {
        let (name, n) = r.skeleton(s).unwrap_or_default();
        skels.push((name, (0..n).filter_map(|b| r.bone(s, b)).collect()));
    }
    // Sibling files are named after the robot, not the output file, so the
    // main file's bytes do not depend on its own name.
    let stem = sanitize(&skels.first().map(|s| s.0.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "robot".into()));
    let root_count: usize = skels
        .iter()
        .map(|(_, bs)| {
            bs.iter().enumerate().filter(|(i, b)| b.parent_index < 0 || b.parent_index as usize >= bs.len() || b.parent_index as usize == *i).count()
        })
        .sum();
    let need_base = if t.sdf { root_count == 0 } else { root_count != 1 };
    let mut names = BTreeSet::new();
    let mut links: Vec<LinkOut> = vec![];
    if need_base {
        let name = unique(&mut names, "base_link", "base_link");
        links.push(LinkOut { name, bone: None, parent: None, w: IDENTITY, ext: Map::new(), visuals: vec![] });
        if root_count == 0 {
            is.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "URDF_NO_SKELETON", format!("the scene has no skeleton; one {fmt} link 'base_link' holds every mesh"));
        } else {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_MEDIUM,
                "URDF_ROOTS_JOINED",
                "the scene has several root bones or skeletons; URDF describes one tree, so a link 'base_link' joins them with fixed joints at their rest placement",
            );
        }
    }
    let base = need_base.then_some(0usize);
    let mut link_of: HashMap<(usize, usize), usize> = HashMap::new();
    let mut renamed = false;
    let mut scale_dropped = false;
    for (s, (_, bones)) in skels.iter().enumerate() {
        let holder = nodes.iter().position(|n| n.skeleton == s as i32);
        let nw = holder.map_or(IDENTITY, |h| nworld[h]);
        scale_dropped |= scaled(&nw);
        // Rest world chain with a cycle guard.
        let mut rw: Vec<Option<Mat4>> = vec![None; bones.len()];
        for start in 0..bones.len() {
            let mut chain = vec![];
            let mut at = start;
            while rw[at].is_none() && chain.len() <= bones.len() {
                chain.push(at);
                match usize::try_from(bones[at].parent_index).ok().filter(|&p| p < bones.len() && p != at) {
                    Some(p) => at = p,
                    None => break,
                }
            }
            for &i in chain.iter().rev() {
                let local = trs_m(&bones[i].rest_local);
                scale_dropped |= scaled(&local);
                let p = usize::try_from(bones[i].parent_index).ok().filter(|&p| p < bones.len() && p != i).and_then(|p| rw[p]);
                rw[i] = Some(p.map_or(local, |p| mat4_mul(&p, &local)));
            }
        }
        for (b, bone) in bones.iter().enumerate() {
            let name = unique(&mut names, &bone.name, "link");
            renamed |= name != bone.name;
            let w = rigid(&mat4_mul(&nw, &rw[b].unwrap_or(IDENTITY)));
            let ext = records.get(&(s, b)).and_then(|r| r.get("extensions")).and_then(J::as_object).cloned().unwrap_or_default();
            link_of.insert((s, b), links.len());
            links.push(LinkOut { name, bone: Some((s, b)), parent: None, w, ext, visuals: vec![] });
        }
    }
    for l in &mut links {
        let Some((s, b)) = l.bone else { continue };
        let p = skels[s].1[b].parent_index;
        l.parent = usize::try_from(p).ok().filter(|&p| p != b).and_then(|p| link_of.get(&(s, p)).copied()).or(base);
    }
    if renamed {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_NAME_UNIQUIFIED",
            format!("{fmt} link names must be unique; repeated or empty bone names were made unique"),
        );
    }
    if scale_dropped {
        is.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "URDF_SCALE_DROPPED",
            format!("{fmt} frames are rigid: scale in bone rest transforms and skeleton node transforms is dropped"),
        );
    }
    let roots: Vec<usize> = (0..links.len()).filter(|&l| links[l].parent.is_none()).collect();
    if !t.sdf && roots.len() == 1 && !is_identity(&links[roots[0]].w, 1e-9) {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_ROOT_PLACEMENT_DROPPED",
            "URDF has no placement for the root link: the root bone's rest placement (and its skeleton node's) is dropped; the robot is written at the origin",
        );
    }
    // Depth-first order check (the importer lists bones in that order).
    {
        if depth_first(&links, &roots) != (0..links.len()).collect::<Vec<_>>() {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "URDF_BONES_REORDERED",
                "links are read back in depth-first order of the joint tree, so the re-imported bones are in a different order",
            );
        }
    }

    // ---- bone fields the format does not carry
    let mut fields_derived = false;
    let mut ext_dropped = BTreeSet::new();
    let default_display = serde_json::json!({ "shape": "octahedral", "color": null, "size": 1.0, "hidden": false, "collections": [] });
    let mut record_dropped = false;
    for (s, (_, bones)) in skels.iter().enumerate() {
        for (b, bone) in bones.iter().enumerate() {
            let first_child = bones.iter().position(|c| c.parent_index == b as i32);
            let want_len = first_child.map_or(0.05, |c| {
                let tt = bones[c].rest_local.t;
                (tt[0] * tt[0] + tt[1] * tt[1] + tt[2] * tt[2]).sqrt().max(1e-3)
            });
            let li = link_of[&(s, b)];
            let rest = trs_m(&bone.rest_local);
            let bind = trs_m(&bone.bind_local);
            if bone.id != (li - usize::from(need_base)) as u32
                || (bone.length - want_len).abs() > 1e-6
                || bone.roll != 0.0
                || !bone.deform
                || mat4_max_abs_diff(&rest, &bind) > 1e-6
            {
                fields_derived = true;
            }
            if let Some(rec) = records.get(&(s, b)) {
                for (k, v) in rec.iter() {
                    match k.as_str() {
                        "skeleton" | "bone" => {}
                        "extensions" => {
                            for key in v.as_object().into_iter().flat_map(|o| o.keys()) {
                                if !URDF_EXT_KEYS.contains(&key.as_str()) {
                                    ext_dropped.insert(key.clone());
                                }
                            }
                        }
                        "side" => record_dropped |= v.as_str() != Some("none"),
                        "display" => {
                            let mut d = v.clone();
                            if let Some(o) = d.as_object_mut()
                                && o.get("custom").and_then(J::as_array).is_some_and(Vec::is_empty)
                            {
                                o.remove("custom");
                            }
                            record_dropped |= d != default_display;
                        }
                        _ => record_dropped |= !(v.is_null() || v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(Map::is_empty)),
                    }
                }
            }
        }
    }
    if fields_derived {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_BONE_FIELDS_DERIVED",
            format!("bone ids, lengths, rolls, deform flags, roles and bind transforms are not stored in {fmt}; the importer derives them (bind = rest)"),
        );
    }
    if record_dropped {
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "URDF_BONE_DATA_DROPPED",
            format!("bone sides, tags, standard names, bone limits, symmetry partners, display settings and envelopes have no {fmt} element"),
        );
    }
    if !ext_dropped.is_empty() {
        let k: Vec<String> = ext_dropped.into_iter().collect();
        is.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "URDF_BONE_EXTENSIONS_DROPPED",
            format!("bone extensions other than urdf:joint/visuals/collisions/inertial are not written: {}", k.join(", ")),
        );
    }

    // ---- constraints
    let constraints: Vec<&J> = rig.get("rig").and_then(|g| g.get("constraints")).and_then(J::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let mut owned: HashMap<usize, Vec<&J>> = HashMap::new();
    for c in &constraints {
        match owner_of(c).and_then(|o| link_of.get(&o)) {
            Some(&l) => owned.entry(l).or_default().push(c),
            None => is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_CONSTRAINT_DROPPED", "a constraint without a valid owner bone is not written"),
        }
    }
    for (k, label) in
        [("opaque_constraints", "opaque constraints"), ("attributes", "rig attributes"), ("selection_sets", "selection sets"), ("expressions", "expressions")]
    {
        if rig.get("rig").and_then(|g| g.get(k)).and_then(J::as_array).is_some_and(|a| !a.is_empty()) {
            is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_RIG_DATA_DROPPED", format!("{label} have no {fmt} element and are not written"));
        }
    }
    if let Some(sym) = rig.get("rig").and_then(|g| g.get("symmetry"))
        && *sym != serde_json::json!({ "normal": [1.0, 0.0, 0.0], "offset": 0.0, "tolerance": 0.001, "linked": false })
    {
        is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_RIG_DATA_DROPPED", format!("the symmetry plane has no {fmt} element and is not written"));
    }

    // Joint names first (mimic refers to them).
    let mut jnames = BTreeSet::new();
    let mut joint_name: Vec<Option<String>> = vec![None; links.len()];
    for li in 0..links.len() {
        let mech = owned.get(&li).and_then(|v| v.iter().find(|c| MECHANICAL.contains(&ctype(c))));
        let ext = links[li].ext.get("urdf:joint");
        let has_parent = links[li].parent.is_some();
        let to_world = !has_parent && t.sdf && (mech.is_some() || ext.and_then(|e| e.get("type")).is_some());
        if !has_parent && !to_world {
            continue;
        }
        let want = ext
            .and_then(|e| e.get("name"))
            .and_then(J::as_str)
            .map(str::to_string)
            .or_else(|| mech.and_then(|c| c.get("name")).and_then(J::as_str).filter(|s| !s.is_empty()).map(str::to_string))
            .unwrap_or_else(|| format!("{}_joint", links[li].name));
        joint_name[li] = Some(unique(&mut jnames, &want, "joint"));
    }

    let mut joints: Vec<JointOut> = vec![];
    // Constraint list the importer will rebuild: (type, link) in bone order.
    let mut rebuilt: Vec<(String, usize, String)> = vec![];
    let mut drivers_rebuilt: Vec<(String, usize, String)> = vec![];
    let mut mapped_axis: HashMap<usize, (&'static str, Vec3)> = HashMap::new();
    for li in 0..links.len() {
        let Some(jn) = joint_name[li].clone() else {
            if links[li].parent.is_none() {
                let own = owned.get(&li).map_or(0, |v| v.iter().filter(|c| MECHANICAL.contains(&ctype(c))).count());
                let ext_kind = links[li].ext.get("urdf:joint").is_some();
                if own > 0 || ext_kind {
                    is.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "URDF_ROOT_JOINT_DROPPED",
                        "a root bone's joint (to the world or with no parent link) has no URDF element; its constraint and urdf:joint data are not written",
                    );
                }
            }
            continue;
        };
        let ext = links[li].ext.get("urdf:joint").and_then(J::as_object).cloned().unwrap_or_default();
        let ext_type = ext.get("type").and_then(J::as_str).map(str::to_string);
        let parent = links[li].parent;
        let pw = parent.map_or(IDENTITY, |p| links[p].w);
        let rel = mat4_mul(&mat4_inverse(&pw).unwrap_or(IDENTITY), &links[li].w);
        let origin = from_canon(&rel);
        let own: Vec<&J> = owned.get(&li).cloned().unwrap_or_default();
        let mech: Vec<&J> = own.iter().copied().filter(|c| MECHANICAL.contains(&ctype(c))).collect();
        if mech.len() > 1 {
            is.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "URDF_CONSTRAINT_EXTRA",
                "a bone has more than one hinge/slider/fixed/ball constraint; only the first becomes its joint",
            );
        }
        for c in &own {
            let ty = ctype(c);
            if !MECHANICAL.contains(&ty) && ty != "driver" {
                is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_CONSTRAINT_DROPPED", format!("{ty} constraints have no {fmt} element and are not written"));
            }
            if c.get("enabled").and_then(J::as_bool) == Some(false) || jf(c.get("influence")).is_some_and(|i| (i - 1.0).abs() > 1e-9) {
                is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "URDF_CONSTRAINT_STATE_DROPPED",
                    format!("{fmt} joints are always enabled at full influence; disabled or partial constraints are written as active"),
                );
            }
        }
        let mut j = JointOut {
            name: jn.clone(),
            kind: "fixed".into(),
            parent,
            child: li,
            origin,
            axis: None,
            limit: None,
            effort: None,
            velocity: None,
            dynamics: None,
            mimic: None,
            calibration: ext.get("calibration").and_then(J::as_object).cloned(),
            safety: ext.get("safety_controller").and_then(J::as_object).cloned(),
            sdf: ext.get("sdf").and_then(J::as_object).cloned().unwrap_or_default(),
        };
        match mech.first() {
            Some(c) => {
                let k = c.get("kind").cloned().unwrap_or(J::Null);
                let props = c.get("properties").and_then(J::as_object);
                for key in props.into_iter().flat_map(|p| p.keys()) {
                    if !["urdf:effort", "urdf:velocity", "urdf:damping", "urdf:friction"].contains(&key.as_str()) {
                        is.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_LOW,
                            "URDF_CONSTRAINT_PROPERTIES_DROPPED",
                            "constraint properties other than urdf:effort/velocity/damping/friction are not written",
                        );
                    }
                }
                j.effort = jf(props.and_then(|p| p.get("urdf:effort")));
                j.velocity = jf(props.and_then(|p| p.get("urdf:velocity")));
                if let (Some(d), Some(f)) = (jf(props.and_then(|p| p.get("urdf:damping"))), jf(props.and_then(|p| p.get("urdf:friction")))) {
                    j.dynamics = Some((d, f));
                }
                let limits = k.get("limits").filter(|l| !l.is_null()).and_then(|l| Some((jf(l.get("min"))?, jf(l.get("max"))?)));
                let ty = ctype(c);
                if ["hinge", "slider"].contains(&ty) && (!k.get("spring").is_none_or(J::is_null) || !k.get("damping").is_none_or(J::is_null)) {
                    is.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "URDF_SPRING_DROPPED",
                        format!("constraint spring/damping values have no {fmt} field (joint damping comes from urdf:damping)"),
                    );
                }
                match ty {
                    "hinge" => {
                        let a = norm(jv3(k.get("axis")).unwrap_or([1.0, 0.0, 0.0])).unwrap_or([1.0, 0.0, 0.0]);
                        mapped_axis.insert(li, ("hinge", a));
                        j.axis = Some(uncanon_vec(a));
                        let want_rev = ext_type.as_deref() == Some("revolute");
                        j.kind = if limits.is_some() || want_rev { "revolute".into() } else { "continuous".into() };
                        if j.kind == "revolute" {
                            j.limit = Some(limits.unwrap_or((-UNLIMITED, UNLIMITED)));
                        }
                    }
                    "slider" => {
                        let a = norm(jv3(k.get("axis")).unwrap_or([1.0, 0.0, 0.0])).unwrap_or([1.0, 0.0, 0.0]);
                        mapped_axis.insert(li, ("slider", a));
                        let inv = mat4_inverse(&origin).unwrap_or(IDENTITY);
                        j.axis = Some(norm(rot_vec(&inv, uncanon_vec(a))).unwrap_or([1.0, 0.0, 0.0]));
                        j.kind = "prismatic".into();
                        j.limit = Some(limits.unwrap_or((-UNLIMITED, UNLIMITED)));
                    }
                    "ball" => {
                        if ["swing_limit", "twist", "spring", "damping"].iter().any(|f| !k.get(*f).is_none_or(J::is_null)) {
                            is.add(
                                RIG_CAT_DROPPED,
                                RIG_SEV_LOW,
                                "URDF_SPRING_DROPPED",
                                format!("ball constraint swing/twist limits and springs have no {fmt} field"),
                            );
                        }
                        j.kind = "ball".into();
                    }
                    _ => j.kind = "fixed".into(),
                }
                if j.limit.is_some_and(|(lo, hi)| lo <= -UNLIMITED && hi >= UNLIMITED) && !t.sdf {
                    is.add(
                        RIG_CAT_CONVERTED,
                        RIG_SEV_INFO,
                        "URDF_LIMIT_UNBOUNDED",
                        "unlimited revolute/prismatic joints are written with limits ±1e16 (URDF requires a <limit>; read back as unlimited)",
                    );
                }
                let import_kind = match ty {
                    "hinge" | "slider" | "ball" | "fixed" => ty,
                    _ => "fixed",
                };
                rebuilt.push((import_kind.to_string(), li, jn.clone()));
            }
            None => match ext_type.as_deref().filter(|k| !IMPORT_MAPPED.contains(k)) {
                Some(k) => {
                    j.kind = k.to_string();
                    j.axis = jv3(ext.get("axis"));
                    if let Some(l) = ext.get("limit").and_then(J::as_object) {
                        let lo = jf(l.get("lower")).unwrap_or(-UNLIMITED);
                        let hi = jf(l.get("upper")).unwrap_or(UNLIMITED);
                        j.limit = Some((lo, hi));
                        j.effort = jf(l.get("effort"));
                        j.velocity = jf(l.get("velocity"));
                    }
                    if let Some(d) = ext.get("dynamics") {
                        j.dynamics = Some((jf(d.get("damping")).unwrap_or(0.0), jf(d.get("friction")).unwrap_or(0.0)));
                    }
                    if let Some(m) = ext.get("mimic")
                        && let Some(other) = m.get("joint").and_then(J::as_str)
                    {
                        j.mimic = Some((other.to_string(), jf(m.get("multiplier")).unwrap_or(1.0), jf(m.get("offset")).unwrap_or(0.0)));
                    }
                }
                None => {
                    if ext_type.as_deref() != Some("fixed") {
                        is.add(
                            RIG_CAT_CONVERTED,
                            RIG_SEV_LOW,
                            "URDF_JOINT_DEFAULTED_FIXED",
                            "bones without a hinge, slider, fixed or ball constraint are written as fixed joints (re-import adds a fixed constraint)",
                        );
                    }
                    rebuilt.push(("fixed".into(), li, jn.clone()));
                }
            },
        }
        // Format-specific types.
        if t.sdf {
            if !SDF_TYPES.contains(&j.kind.as_str()) {
                is.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "URDF_JOINT_APPROXIMATED",
                    "SDF has no floating, planar or unknown joint types; such links are written without a joint (free bodies in the model frame)",
                );
                rebuilt.retain(|(_, l, _)| *l != li);
                continue;
            }
        } else if j.kind == "ball" {
            is.add(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "URDF_BALL_AS_FLOATING", "URDF has no ball joint; ball constraints are written as floating joints");
            j.kind = "floating".into();
        } else if !URDF_TYPES.contains(&j.kind.as_str()) {
            is.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "URDF_JOINT_APPROXIMATED",
                "joint types URDF does not define (SDF revolute2, universal, screw, gearbox, ...) are written as floating joints",
            );
            j.kind = "floating".into();
        }
        if !t.sdf {
            if ["revolute", "prismatic"].contains(&j.kind.as_str()) && (j.effort.is_none() || j.velocity.is_none()) {
                is.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "URDF_LIMIT_DEFAULTED",
                    "URDF requires a joint limit effort and velocity; missing values are written as 0",
                );
                j.effort = Some(j.effort.unwrap_or(0.0));
                j.velocity = Some(j.velocity.unwrap_or(0.0));
            }
            if !j.sdf.is_empty() {
                is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "URDF_SDF_JOINT_DATA_DROPPED",
                    "SDF joint data (axis2, spring, thread pitch, gearbox) has no URDF element",
                );
            }
            if parent.is_none() {
                continue;
            }
        } else if j.calibration.is_some() || j.safety.is_some() {
            is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_JOINT_DATA_DROPPED", "URDF <calibration> and <safety_controller> have no SDF element");
        }
        if parent.is_none() && ext.get("parent_world").is_none() {
            is.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "URDF_ROOT_JOINT_TO_WORLD", "a root bone's constraint is written as an SDF joint to the world");
        }
        joints.push(j);
    }
    // Drivers → mimic.
    let joint_of_link: HashMap<usize, usize> = joints.iter().enumerate().map(|(k, j)| (j.child, k)).collect();
    for li in 0..links.len() {
        let drivers: Vec<&J> = owned.get(&li).map(|v| v.iter().copied().filter(|c| ctype(c) == "driver").collect()).unwrap_or_default();
        for (n, d) in drivers.iter().enumerate() {
            let k = d.get("kind").cloned().unwrap_or(J::Null);
            let src = k.get("source");
            let src_link = src
                .filter(|s| s.get("kind").and_then(J::as_str) == Some("bone"))
                .and_then(|s| Some((s.get("skeleton")?.as_u64()? as usize, s.get("bone")?.as_u64()? as usize)))
                .and_then(|o| link_of.get(&o).copied());
            let chan = |kind: &str, axis: Vec3| -> Option<(&'static str, f64)> {
                let (i, s) = principal(axis)?;
                Some((if kind == "hinge" { ROT[i] } else { MOVE[i] }, s))
            };
            let ok = (|| {
                let sl = src_link?;
                let (ko, ao) = mapped_axis.get(&li)?;
                let (ks, as_) = mapped_axis.get(&sl)?;
                let (co, so) = chan(ko, *ao)?;
                let (cs, ss) = chan(ks, *as_)?;
                (k.get("channel").and_then(J::as_str) == Some(co) && src?.get("channel").and_then(J::as_str) == Some(cs)).then_some(())?;
                let other = joints.get(*joint_of_link.get(&sl)?)?.name.clone();
                let ratio = jf(k.get("ratio")).unwrap_or(1.0);
                let offset = jf(k.get("offset")).unwrap_or(0.0);
                Some((other, ratio * so * ss, offset * so))
            })();
            let Some(jk) = joint_of_link.get(&li).copied() else {
                is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_DRIVER_DROPPED", "drivers on bones that are not written as joints are dropped");
                continue;
            };
            match ok {
                Some(m) if n == 0 && !t.sdf => {
                    if !k.get("clamp").is_none_or(J::is_null) {
                        is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_DRIVER_CLAMP_DROPPED", "URDF <mimic> has no clamp; driver clamps are dropped");
                    }
                    let name = format!("{}_mimic", joints[jk].name);
                    joints[jk].mimic = Some(m);
                    drivers_rebuilt.push(("driver".into(), li, name));
                }
                Some(_) if t.sdf => is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_DRIVER_DROPPED", "SDF 1.9 has no mimic joints; drivers are dropped"),
                _ => is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "URDF_DRIVER_DROPPED",
                    "only one driver per bone between the principal axes of two hinge/slider joints can be written as <mimic>; other drivers are dropped",
                ),
            }
        }
        if t.sdf && joint_of_link.get(&li).is_some_and(|&k| joints[k].mimic.is_some()) {
            is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_DRIVER_DROPPED", "SDF 1.9 has no mimic joints; drivers are dropped");
        }
    }
    if t.sdf {
        for j in &mut joints {
            j.mimic = None;
        }
    }
    // Would the importer rebuild exactly this constraint list?
    {
        let pos: HashMap<usize, usize> = depth_first(&links, &roots).iter().enumerate().map(|(i, l)| (*l, i)).collect();
        rebuilt.sort_by_key(|(_, l, _)| pos.get(l).copied().unwrap_or(usize::MAX));
        drivers_rebuilt.sort_by_key(|(_, l, _)| pos.get(l).copied().unwrap_or(usize::MAX));
        let want: Vec<(String, usize, String)> = rebuilt.into_iter().chain(drivers_rebuilt).collect();
        let have: Vec<(String, usize, String)> = constraints
            .iter()
            .filter_map(|c| Some((ctype(c).to_string(), *link_of.get(&owner_of(c)?)?, c.get("name").and_then(J::as_str).unwrap_or("").to_string())))
            .collect();
        let ids_ok = constraints.iter().enumerate().all(|(i, c)| c.get("id").and_then(J::as_u64) == Some(i as u64));
        if want != have || !ids_ok {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "URDF_CONSTRAINTS_REBUILT",
                "constraints are rebuilt from the joints on re-import (one per joint in tree order, named after the joint, then mimic drivers)",
            );
        }
    }

    // ---- materials
    let nmat = r.material_count();
    let mut mat_names = BTreeSet::new();
    let mut materials: Vec<(String, MaterialInfo, Option<i32>)> = vec![];
    let mut used_images: BTreeMap<i32, String> = BTreeMap::new();
    let mut image_files: BTreeSet<String> = BTreeSet::new();
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    let mut mat_renamed = false;
    for m in 0..nmat {
        let Some(info) = r.material(m) else { continue };
        let name = unique(&mut mat_names, &info.name, "material");
        mat_renamed |= name != info.name;
        if info.metallic != 0.0 || info.roughness != 1.0 {
            is.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "URDF_MATERIAL_PBR_DROPPED",
                format!("{fmt} materials are a colour and a texture; metallic and roughness are dropped"),
            );
        }
        if r.material_ext(m).is_some_and(|e| e != RigMaterialExt::default()) {
            is.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "URDF_MATERIAL_PBR_DROPPED",
                format!("{fmt} materials have no emissive, alpha mode, double-sided or normal/occlusion strengths; dropped"),
            );
        }
        for slot in 0..RIG_TEX_SLOT_COUNT {
            if slot != RIG_TEX_BASE_COLOR && r.material_texture(m, slot).is_some() {
                is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "URDF_TEXTURES_DROPPED",
                    format!("only base-colour textures are written to {fmt}; other texture slots are dropped"),
                );
            }
        }
        let mut tex = None;
        if let Some(td) = r.material_texture(m, RIG_TEX_BASE_COLOR) {
            let d = RigTextureDesc::new(td.image);
            if td.uv_set != 0
                || td.has_transform != 0
                || td.wrap_u != d.wrap_u
                || td.wrap_v != d.wrap_v
                || td.mag_filter != d.mag_filter
                || td.min_filter != d.min_filter
            {
                is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "URDF_TEXTURE_SAMPLER_DROPPED",
                    format!("{fmt} textures use UV set 0 with default sampling; UV sets, transforms, wrap and filter modes are dropped"),
                );
            }
            match r.image(td.image as usize) {
                Some(img) if !img.data.is_empty() => {
                    let file = match used_images.get(&td.image) {
                        Some(f) => f.clone(),
                        None => {
                            let ext = match img.mime_type.as_str() {
                                "image/png" => "png".to_string(),
                                "image/jpeg" => "jpg".to_string(),
                                _ => img.name.rsplit_once('.').map(|(_, e)| sanitize(e).to_ascii_lowercase()).unwrap_or_else(|| "bin".into()),
                            };
                            let base = img.name.rsplit_once('.').map_or(img.name.as_str(), |(s, _)| s);
                            let f = unique(&mut image_files, &format!("{stem}_{}.{ext}", sanitize(base)), "texture");
                            used_images.insert(td.image, f.clone());
                            files.push((f.clone(), img.data.to_vec()));
                            f
                        }
                    };
                    tex = Some(td.image);
                    let _ = file;
                }
                _ => is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_TEXTURES_DROPPED", "textures whose image has no data are dropped"),
            }
        }
        materials.push((name, info, tex));
    }
    if mat_renamed {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_NAME_UNIQUIFIED",
            format!("{fmt} material names must be unique; repeated or empty names were made unique"),
        );
    }
    if !used_images.is_empty() {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "URDF_IMAGES_WRITTEN",
            "texture images are written beside the output, named after it; the re-imported images take those file names",
        );
    }
    if (0..r.image_count()).any(|i| !used_images.contains_key(&(i as i32))) {
        is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_IMAGES_DROPPED", "images not used as a base-colour texture are not written");
    }

    // ---- meshes
    let rigid_list: Vec<&J> = rig.get("rig").and_then(|g| g.get("rigid")).and_then(J::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let root_link = roots.first().copied().unwrap_or(0);
    let mut obj_files: BTreeSet<String> = image_files.clone();
    let mut wrote_obj = false;
    let mut sequence: Vec<usize> = vec![];
    let mut binding_rebuilt = false;
    let mut vis_names = BTreeSet::new();
    let mut sdf_names_added = false;
    let mut flags: BTreeSet<&'static str> = BTreeSet::new();
    let nmesh = r.mesh_count();
    let mut mesh_names: Vec<String> = vec![];
    for mi in 0..nmesh {
        let (Some(mesh), mname) = (r.mesh(mi), r.mesh_name(mi).unwrap_or_default()) else { continue };
        mesh_names.push(mname.clone());
        if mesh.morph_count > 0 {
            flags.insert("morphs");
        }
        if mesh.uv_set_count > 1 {
            flags.insert("uvs");
        }
        if mesh.color_set_count > 0 {
            flags.insert("colors");
        }
        if r.vertex_attr(mi, RIG_ATTR_TANGENT, 0).is_some() {
            flags.insert("tangents");
        }
        let pos: Vec<[f64; 3]> = mesh.positions.iter().map(|p| p.map(f64::from)).collect();
        let nrm: Option<Vec<[f64; 3]>> = r
            .vertex_attr(mi, RIG_ATTR_NORMAL, 0)
            .filter(|n| n.len() == pos.len() * 3)
            .map(|n| n.chunks(3).map(|v| [v[0], v[1], v[2]].map(f64::from)).collect());
        let uv: Option<Vec<[f32; 2]>> =
            r.vertex_attr(mi, RIG_ATTR_UV, 0).filter(|n| n.len() == pos.len() * 2).map(|n| n.chunks(2).map(|v| [v[0], v[1]]).collect());
        let ntri = mesh.indices.len() / 3;
        let mut tri_mat = vec![-1i32; ntri];
        for k in 0..mesh.submesh_count {
            let Some((start, count, m)) = r.submesh(mi, k) else { continue };
            let m = if m >= 0 && (m as usize) < nmat { m } else { -1 };
            let (lo, hi) = (start as usize / 3, ((start as usize + count as usize) / 3).min(ntri));
            if lo < hi {
                tri_mat[lo..hi].fill(m);
            }
        }
        // Instances: (vertex transforms, per-triangle link).
        let skin = (mesh.skin_skeleton >= 0).then(|| r.skin(mi)).flatten();
        let mut instances: Vec<(Vec<Mat4>, Vec<usize>, Option<usize>)> = vec![];
        match (skin, usize::try_from(mesh.skin_skeleton).ok().filter(|&s| s < skels.len())) {
            (Some(sk), Some(s)) if sk.counts.len() == pos.len() => {
                let infl = influences(&sk);
                let holder = nodes.iter().position(|n| n.skeleton == s as i32);
                let nw = holder.map_or(IDENTITY, |h| nworld[h]);
                let joint_m: Vec<Mat4> = (0..skels[s].1.len())
                    .map(|b| {
                        let ibm = sk.inverse_bind_matrices.get(b).copied().unwrap_or(IDENTITY);
                        let l = link_of[&(s, b)];
                        // Rest world (unscaled frame is links[l].w; the skin uses the full chain).
                        let mut chain = IDENTITY;
                        let mut at = Some(b);
                        let mut guard = 0;
                        while let Some(i) = at {
                            chain = mat4_mul(&trs_m(&skels[s].1[i].rest_local), &chain);
                            at = usize::try_from(skels[s].1[i].parent_index).ok().filter(|&p| p < skels[s].1.len() && p != i);
                            guard += 1;
                            if guard > skels[s].1.len() {
                                break;
                            }
                        }
                        if mat4_max_abs_diff(&mat4_mul(&chain, &ibm), &IDENTITY) > 1e-5 {
                            is.add(
                                RIG_CAT_CONVERTED,
                                RIG_SEV_LOW,
                                "URDF_BIND_POSE_DROPPED",
                                "inverse bind matrices that are not the inverse rest pose are baked: meshes are written at their skinned rest shape",
                            );
                        }
                        let _ = l;
                        mat4_mul(&nw, &mat4_mul(&chain, &ibm))
                    })
                    .collect();
                let mut vm = Vec::with_capacity(pos.len());
                let mut dominant = Vec::with_capacity(pos.len());
                let mut blended = false;
                for v in &infl {
                    let total: f64 = v.iter().map(|(_, w)| w).sum();
                    let valid: Vec<(Mat4, f64)> = v.iter().filter(|(b, _)| *b < joint_m.len()).map(|(b, w)| (joint_m[*b], *w)).collect();
                    if valid.is_empty() || total <= 0.0 {
                        vm.push(nw);
                        dominant.push(None);
                        flags.insert("unweighted");
                        continue;
                    }
                    vm.push(blend(&valid));
                    let (b, w) = v.iter().filter(|(b, _)| *b < joint_m.len()).fold((usize::MAX, -1.0), |acc, (b, w)| if *w > acc.1 { (*b, *w) } else { acc });
                    if w < 0.999 * total {
                        blended = true;
                    }
                    dominant.push(Some((b, w >= 0.999 * total)));
                }
                if blended {
                    is.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_HIGH,
                        "URDF_SKINNING_DROPPED",
                        format!("{fmt} links are rigid: blended skin weights are dropped and each triangle follows the bone with the most weight"),
                    );
                    binding_rebuilt = true;
                }
                let tri_link: Vec<usize> = (0..ntri)
                    .map(|tri| {
                        let ids = [0, 1, 2].map(|c| mesh.indices[tri * 3 + c] as usize);
                        let d: Vec<Option<(usize, bool)>> = ids.iter().map(|&v| dominant.get(v).copied().flatten()).collect();
                        if let Some(Some((b, true))) = d.first()
                            && d.iter().all(|x| *x == Some((*b, true)))
                        {
                            return link_of[&(s, *b)];
                        }
                        let mut sum: BTreeMap<usize, f64> = BTreeMap::new();
                        for &v in &ids {
                            for (b, w) in infl.get(v).into_iter().flatten() {
                                if *b < joint_m.len() {
                                    *sum.entry(*b).or_default() += w;
                                }
                            }
                        }
                        let best = sum.iter().fold(None, |acc: Option<(usize, f64)>, (b, w)| if acc.is_none_or(|a| *w > a.1) { Some((*b, *w)) } else { acc });
                        best.map_or(root_link, |(b, _)| link_of[&(s, b)])
                    })
                    .collect();
                instances.push((vm, tri_link, None));
            }
            _ => {
                if skin.is_some() {
                    flags.insert("badskin");
                }
                binding_rebuilt = true;
                let bound = rigid_list
                    .iter()
                    .find(|e| e.get("mesh").and_then(J::as_u64) == Some(mi as u64))
                    .and_then(|e| Some((e.get("skeleton")?.as_u64()? as usize, e.get("bone")?.as_u64()? as usize)))
                    .and_then(|o| link_of.get(&o).copied());
                let link = match bound {
                    Some(l) => l,
                    None => {
                        is.add(
                            RIG_CAT_CONVERTED,
                            RIG_SEV_LOW,
                            "URDF_MESH_UNBOUND",
                            "meshes bound to no bone are attached to the root link at their rest placement",
                        );
                        root_link
                    }
                };
                let inst: Vec<usize> = (0..nodes.len()).filter(|&n| nodes[n].mesh == mi as i32).collect();
                if inst.is_empty() {
                    instances.push((vec![IDENTITY; pos.len()], vec![link; ntri], None));
                }
                for n in inst {
                    instances.push((vec![nworld[n]; pos.len()], vec![link; ntri], Some(n)));
                }
            }
        }
        if rigid_list.iter().any(|e| e.get("mesh").and_then(J::as_u64) == Some(mi as u64) && !e.get("island").is_none_or(J::is_null)) {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "URDF_RIGID_ISLANDS_MERGED",
                "rigid bindings of single mesh islands are written per triangle and read back as one binding per visual",
            );
        }
        // Groups: (instance, link, material) → triangles, in first-appearance order.
        let mut groups: Vec<(usize, usize, i32, Vec<usize>)> = vec![];
        for (ii, (_, tri_link, _)) in instances.iter().enumerate() {
            for tri in 0..ntri {
                let key = (ii, tri_link[tri], tri_mat[tri]);
                match groups.iter_mut().find(|g| (g.0, g.1, g.2) == key) {
                    Some(g) => g.3.push(tri),
                    None => groups.push((key.0, key.1, key.2, vec![tri])),
                }
            }
        }
        if ntri * 3 != mesh.indices.len() || ntri == 0 {
            flags.insert("empty");
        }
        let split = groups.len() > 1;
        if split {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "URDF_MESH_SPLIT",
                format!("meshes spanning several links, materials or instances are written as one {fmt} visual each"),
            );
        }
        // Primitive written back?
        let mut prim: Option<(Geometry, Mat4, Option<String>)> = None;
        let mut record_name: Option<Option<String>> = None;
        if let [(_, link, _, _)] = groups.as_slice()
            && let Some((s, b)) = links[*link].bone
        {
            let rec = links[*link]
                .ext
                .get("urdf:visuals")
                .and_then(J::as_array)
                .and_then(|a| a.iter().find(|v| v.get("mesh").and_then(J::as_str) == Some(mname.as_str())));
            if let Some(rec) = rec {
                record_name = Some(rec.get("name").and_then(J::as_str).map(str::to_string));
                let geom = rec.get("geometry").and_then(Geometry::from_json);
                let hash_ok = rec.get("hash").and_then(J::as_str) == Some(geometry_hash(mesh.positions, mesh.indices).as_str());
                let skin_ok = skin
                    .is_some_and(|sk| sk.inverse_bind_matrices.get(b).is_some_and(|ibm| mat4_max_abs_diff(&mat4_mul(&links[*link].w, ibm), &IDENTITY) < 1e-6))
                    && mesh.skin_skeleton == s as i32;
                if let Some(g) = geom.filter(|g| g.is_primitive() && hash_ok && skin_ok) {
                    if !t.sdf && !g.in_urdf() {
                        is.add(
                            RIG_CAT_CONVERTED,
                            RIG_SEV_LOW,
                            "URDF_PRIMITIVE_AS_MESH",
                            "SDF capsule, ellipsoid and plane visuals have no URDF element; written as OBJ meshes",
                        );
                    } else {
                        prim = Some((g, origin_from_json(rec.get("origin")), None));
                    }
                }
            }
        }
        for (ii, link, mat, tris) in &groups {
            let k = links[*link].visuals.len();
            let default_name = format!("{}_visual{k}", links[*link].name);
            let want = if split { format!("{mname}_{}", links[*link].name) } else { mname.clone() };
            let want = unique(&mut vis_names, &want, "visual");
            let name = if !t.sdf && want == default_name && record_name.clone().flatten().is_none() {
                None
            } else {
                if t.sdf && record_name.clone().flatten().as_deref() != Some(want.as_str()) && want == default_name {
                    sdf_names_added = true;
                }
                Some(want.clone())
            };
            sequence.push(mi);
            if let Some((g, origin, _)) = &prim {
                links[*link].visuals.push(VisOut { mesh: mi, name, origin: *origin, geom: GeomOut::Prim(g.clone()), material: *mat });
                continue;
            }
            // OBJ in the link frame (Z-up), vertices in first-use order.
            let to_link = mat4_mul(&C_INV, &mat4_inverse(&links[*link].w).unwrap_or(IDENTITY));
            let vm = &instances[*ii].0;
            let mut remap: HashMap<usize, usize> = HashMap::new();
            let mut order: Vec<usize> = vec![];
            for &tri in tris {
                for c in 0..3 {
                    let v = mesh.indices[tri * 3 + c] as usize;
                    remap.entry(v).or_insert_with(|| {
                        order.push(v);
                        order.len() - 1
                    });
                }
            }
            if split || order.len() != pos.len() || order.iter().enumerate().any(|(i, v)| i != *v) {
                is.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "URDF_VERTICES_REORDERED",
                    "OBJ visuals list their vertices in first-use order without unused vertices; the re-imported vertex order can differ",
                );
            }
            let mut o = String::new();
            o.push_str(&format!("# {GENERATOR}\n# link '{}', frame Z-up, metres\no {}\n", links[*link].name.replace(['\n', '\r'], " "), sanitize(&want)));
            for &v in &order {
                let p = mat4_transform_point(&mat4_mul(&to_link, &vm[v]), pos[v]);
                o.push_str(&format!("v {} {} {}\n", f32s(p[0]), f32s(p[1]), f32s(p[2])));
            }
            if let Some(uv) = &uv {
                for &v in &order {
                    o.push_str(&format!("vt {} {}\n", f32s(f64::from(uv[v][0])), f32s(1.0 - f64::from(uv[v][1]))));
                }
            }
            if let Some(n) = &nrm {
                for &v in &order {
                    let m = mat4_mul(&to_link, &vm[v]);
                    let q = normal_rot(&m, n[v]);
                    o.push_str(&format!("vn {} {} {}\n", f32s(q[0]), f32s(q[1]), f32s(q[2])));
                }
            }
            for &tri in tris {
                let f: Vec<String> = (0..3)
                    .map(|c| {
                        let i = remap[&(mesh.indices[tri * 3 + c] as usize)] + 1;
                        match (uv.is_some(), nrm.is_some()) {
                            (true, true) => format!("{i}/{i}/{i}"),
                            (true, false) => format!("{i}/{i}"),
                            (false, true) => format!("{i}//{i}"),
                            (false, false) => format!("{i}"),
                        }
                    })
                    .collect();
                o.push_str(&format!("f {}\n", f.join(" ")));
            }
            let file = unique(&mut obj_files, &format!("{stem}_{}.obj", sanitize(&want)), "mesh.obj");
            files.push((file.clone(), o.into_bytes()));
            wrote_obj = true;
            links[*link].visuals.push(VisOut { mesh: mi, name, origin: IDENTITY, geom: GeomOut::File(file), material: *mat });
        }
        // Rigid binding the importer will rebuild?
        let bound_ok = groups.len() == 1
            && links[groups[0].1].bone.is_some_and(|(s, b)| {
                rigid_list.iter().any(|e| {
                    e.get("mesh").and_then(J::as_u64) == Some(mi as u64)
                        && e.get("island").is_none_or(J::is_null)
                        && e.get("skeleton").and_then(J::as_u64) == Some(s as u64)
                        && e.get("bone").and_then(J::as_u64) == Some(b as u64)
                })
            });
        binding_rebuilt |= !bound_ok;
    }
    if rigid_list.iter().any(|e| e.get("mesh").and_then(J::as_u64).is_none_or(|m| m as usize >= nmesh)) {
        binding_rebuilt = true;
    }
    if binding_rebuilt && nmesh > 0 {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_BINDING_REBUILT",
            "re-import binds every visual rigidly to its link's bone (100 % skin weights and a rig.rigid attachment)",
        );
    }
    if wrote_obj {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "URDF_VISUALS_AS_OBJ",
            "visuals are written as OBJ mesh files beside the output, in the link frame (re-import records them in the bone extension urdf:visuals)",
        );
    }
    // Re-import creates meshes in depth-first link order, then visual order.
    let reimported: Vec<usize> = depth_first(&links, &roots).iter().flat_map(|&l| links[l].visuals.iter().map(|v| v.mesh)).collect();
    if reimported != (0..nmesh).collect::<Vec<_>>() && !sequence.is_empty() {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_MESHES_REORDERED",
            "re-imported meshes are ordered by link, then visual, which differs from the scene's mesh order",
        );
    }
    if sdf_names_added {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "URDF_SDF_NAMES_ADDED",
            "SDF requires visual and collision names; unnamed ones are written with generated names",
        );
    }
    for (flag, code, msg) in [
        ("morphs", "URDF_MORPHS_DROPPED", "morph targets have no {fmt} element and are dropped"),
        ("uvs", "URDF_ATTRIBUTES_DROPPED", "UV sets after the first are dropped (OBJ visuals carry one)"),
        ("colors", "URDF_ATTRIBUTES_DROPPED", "vertex colours are dropped (OBJ visuals carry none)"),
        ("tangents", "URDF_ATTRIBUTES_DROPPED", "tangents are dropped (OBJ visuals carry none)"),
        ("unweighted", "URDF_SKINNING_DROPPED", "skinned vertices without weights are written at the skeleton's placement"),
        ("badskin", "URDF_SKINNING_DROPPED", "skins that do not match their mesh are ignored; the mesh is written unskinned"),
        ("empty", "URDF_MESH_EMPTY", "meshes without whole triangles are not written"),
    ] {
        if flags.contains(flag) {
            is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, code, msg.replace("{fmt}", fmt));
        }
    }
    let nanim = r.animation_count();
    if nanim > 0 {
        is.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "URDF_ANIMATION_DROPPED", format!("{fmt} has no animation; {nanim} clip(s) are not written"));
    }
    // Node layout the importer rebuilds: one robot node, one node per visual.
    {
        let robot = skels.first().map(|s| s.0.clone()).unwrap_or_default();
        let ok = nodes.len() == 1 + nmesh
            && skels.len() == 1
            && !need_base
            && nodes.iter().enumerate().all(|(i, n)| {
                let id = is_identity(&trs_m(&n.local), 1e-9);
                if i == 0 {
                    n.parent == -1 && n.mesh == -1 && n.skeleton == 0 && n.name == robot && id
                } else {
                    n.parent == 0 && n.mesh == (i - 1) as i32 && n.skeleton == -1 && Some(&n.name) == mesh_names.get(i - 1) && id
                }
            });
        if !ok && (!nodes.is_empty() || nmesh > 0) {
            is.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "URDF_NODES_FLATTENED",
                format!("{fmt} has no node hierarchy: node transforms are baked into the visuals and re-import makes one robot node with one child per visual"),
            );
        }
    }

    // ---- scene bag
    let mut extra_xml: Vec<String> = vec![];
    for i in 0..r.extension_count() {
        let Some((k, v)) = r.extension(i) else { continue };
        if k == "urdf:extra_xml" {
            let parsed: Vec<String> = serde_json::from_str::<J>(&v)
                .ok()
                .and_then(|j| j.as_array().map(|a| a.iter().filter_map(|e| e.get("xml").and_then(J::as_str).map(str::to_string)).collect()))
                .unwrap_or_default();
            if t.sdf {
                is.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "URDF_EXTRA_XML_DROPPED",
                    "URDF <transmission>, <gazebo> and other robot-level elements kept on import are not written to SDF",
                );
            } else {
                extra_xml.extend(parsed);
            }
        } else {
            is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_EXTENSIONS_DROPPED", format!("scene extension data other than urdf:extra_xml is not written to {fmt}"));
        }
    }

    // ---- collisions / inertials from bone extensions
    let mut coll_mesh = false;
    for l in &links {
        for c in l.ext.get("urdf:collisions").and_then(J::as_array).into_iter().flatten() {
            match c.get("geometry").and_then(Geometry::from_json) {
                Some(g) if !t.sdf && !g.in_urdf() => {
                    is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_COLLISION_DROPPED", "SDF capsule, ellipsoid and plane collisions have no URDF element")
                }
                Some(Geometry::Mesh { .. }) => coll_mesh = true,
                Some(_) => {}
                None => is.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_COLLISION_DROPPED", "urdf:collisions entries without a valid geometry are not written"),
            }
            if t.sdf && c.get("name").is_none_or(J::is_null) {
                is.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "URDF_SDF_NAMES_ADDED",
                    "SDF requires visual and collision names; unnamed ones are written with generated names",
                );
            }
        }
    }
    if coll_mesh {
        is.add(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "URDF_COLLISION_MESH_URI_KEPT",
            "collision mesh URIs are written as read; those files are not copied beside the output",
        );
    }
    if t.sdf && !materials.is_empty() {
        is.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_SDF_MATERIALS_INLINE",
            "SDF materials are unnamed and inline per visual; re-import names them after the visual and does not keep unused materials",
        );
    }

    // ---- text
    let robot_name = skels.first().map(|s| s.0.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "robot".into());
    let uri = |f: &str| format!("{}{f}", t.uri_prefix);
    let mut x = X { s: String::new(), depth: 0 };
    x.line("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    x.line(&format!("<!-- {} -->", GENERATOR));
    let origin_attrs = |m: &Mat4| -> Vec<(&'static str, String)> {
        let (xyz, rpy) = xyz_rpy(m);
        vec![("xyz", v3(&xyz)), ("rpy", v3(&rpy))]
    };
    let pose_text = |m: &Mat4| -> String {
        let (xyz, rpy) = xyz_rpy(m);
        v3(&[xyz[0], xyz[1], xyz[2], rpy[0], rpy[1], rpy[2]])
    };
    let rgba = |m: &MaterialInfo| m.base_color.iter().map(|c| f32s(f64::from(*c))).collect::<Vec<_>>().join(" ");
    if !t.sdf {
        x.open("robot", &[("name", robot_name.clone())]);
        for (name, info, tex) in &materials {
            x.open("material", &[("name", name.clone())]);
            x.empty("color", &[("rgba", rgba(info))]);
            if let Some(f) = tex.and_then(|i| used_images.get(&i)) {
                x.empty("texture", &[("filename", uri(f))]);
            }
            x.close("material");
        }
        for l in &links {
            let empty = l.visuals.is_empty() && l.ext.get("urdf:collisions").is_none() && l.ext.get("urdf:inertial").is_none();
            if empty {
                x.empty("link", &[("name", l.name.clone())]);
                continue;
            }
            x.open("link", &[("name", l.name.clone())]);
            if let Some(i) = l.ext.get("urdf:inertial") {
                x.open("inertial", &[]);
                let o = origin_from_json(i.get("origin"));
                if !is_identity(&o, 0.0) {
                    x.empty("origin", &origin_attrs(&o));
                }
                x.empty("mass", &[("value", num(jf(i.get("mass")).unwrap_or(0.0)))]);
                let it: Vec<f64> = (0..6).map(|k| i.get("inertia").and_then(|a| a.get(k)).and_then(J::as_f64).unwrap_or(0.0)).collect();
                let keys = ["ixx", "ixy", "ixz", "iyy", "iyz", "izz"];
                let a: Vec<(&str, String)> = keys.iter().zip(&it).map(|(k, v)| (*k, num(*v))).collect();
                x.empty("inertia", &a);
                x.close("inertial");
            }
            for v in &l.visuals {
                let a: Vec<(&str, String)> = v.name.iter().map(|n| ("name", n.clone())).collect();
                x.open("visual", &a);
                if !is_identity(&v.origin, 0.0) {
                    x.empty("origin", &origin_attrs(&v.origin));
                }
                x.open("geometry", &[]);
                match &v.geom {
                    GeomOut::Prim(g) => urdf_geom(&mut x, g),
                    GeomOut::File(f) => x.empty("mesh", &[("filename", uri(f))]),
                }
                x.close("geometry");
                if let Some((n, _, _)) = usize::try_from(v.material).ok().and_then(|m| materials.get(m)) {
                    x.empty("material", &[("name", n.clone())]);
                }
                x.close("visual");
            }
            for c in l.ext.get("urdf:collisions").and_then(J::as_array).into_iter().flatten() {
                let Some(g) = c.get("geometry").and_then(Geometry::from_json).filter(Geometry::in_urdf) else { continue };
                let a: Vec<(&str, String)> = c.get("name").and_then(J::as_str).map(|n| ("name", n.to_string())).into_iter().collect();
                x.open("collision", &a);
                let o = origin_from_json(c.get("origin"));
                if !is_identity(&o, 0.0) {
                    x.empty("origin", &origin_attrs(&o));
                }
                x.open("geometry", &[]);
                urdf_geom(&mut x, &g);
                x.close("geometry");
                x.close("collision");
            }
            x.close("link");
        }
        for j in &joints {
            let Some(p) = j.parent else { continue };
            x.open("joint", &[("name", j.name.clone()), ("type", j.kind.clone())]);
            if !is_identity(&j.origin, 0.0) {
                x.empty("origin", &origin_attrs(&j.origin));
            }
            x.empty("parent", &[("link", links[p].name.clone())]);
            x.empty("child", &[("link", links[j.child].name.clone())]);
            if let Some(a) = j.axis.filter(|_| j.kind != "fixed" && j.kind != "floating") {
                x.empty("axis", &[("xyz", v3(&a))]);
            }
            if let Some(c) = &j.calibration {
                let a: Vec<(&str, String)> = ["rising", "falling", "reference_position"].iter().filter_map(|k| Some((*k, num(c.get(*k)?.as_f64()?)))).collect();
                x.empty("calibration", &a);
            }
            if let Some((d, f)) = j.dynamics {
                x.empty("dynamics", &[("damping", num(d)), ("friction", num(f))]);
            }
            let mut la: Vec<(&str, String)> = vec![];
            if let Some((lo, hi)) = j.limit.filter(|_| ["revolute", "prismatic"].contains(&j.kind.as_str())) {
                la.push(("lower", num(lo)));
                la.push(("upper", num(hi)));
            }
            if let Some(e) = j.effort {
                la.push(("effort", num(e)));
            }
            if let Some(v) = j.velocity {
                la.push(("velocity", num(v)));
            }
            if !la.is_empty() {
                x.empty("limit", &la);
            }
            if let Some((other, m, o)) = &j.mimic {
                x.empty("mimic", &[("joint", other.clone()), ("multiplier", num(*m)), ("offset", num(*o))]);
            }
            if let Some(s) = &j.safety {
                let a: Vec<(&str, String)> =
                    ["soft_lower_limit", "soft_upper_limit", "k_position", "k_velocity"].iter().filter_map(|k| Some((*k, num(s.get(*k)?.as_f64()?)))).collect();
                x.empty("safety_controller", &a);
            }
            x.close("joint");
        }
        for e in &extra_xml {
            x.line(e);
        }
        x.close("robot");
    } else {
        x.open("sdf", &[("version", "1.9".into())]);
        x.open("model", &[("name", robot_name.clone())]);
        for l in &links {
            x.open("link", &[("name", l.name.clone())]);
            if !is_identity(&from_canon(&l.w), 1e-12) {
                x.text("pose", &pose_text(&from_canon(&l.w)));
            }
            if let Some(i) = l.ext.get("urdf:inertial") {
                x.open("inertial", &[]);
                let o = origin_from_json(i.get("origin"));
                if !is_identity(&o, 0.0) {
                    x.text("pose", &pose_text(&o));
                }
                x.text("mass", &num(jf(i.get("mass")).unwrap_or(0.0)));
                x.open("inertia", &[]);
                for (k, key) in ["ixx", "ixy", "ixz", "iyy", "iyz", "izz"].iter().enumerate() {
                    x.text(key, &num(i.get("inertia").and_then(|a| a.get(k)).and_then(J::as_f64).unwrap_or(0.0)));
                }
                x.close("inertia");
                x.close("inertial");
            }
            for (vi, v) in l.visuals.iter().enumerate() {
                x.open("visual", &[("name", v.name.clone().unwrap_or_else(|| format!("visual{vi}")))]);
                if !is_identity(&v.origin, 0.0) {
                    x.text("pose", &pose_text(&v.origin));
                }
                x.open("geometry", &[]);
                match &v.geom {
                    GeomOut::Prim(g) => sdf_geom(&mut x, g),
                    GeomOut::File(f) => {
                        x.open("mesh", &[]);
                        x.text("uri", &uri(f));
                        x.close("mesh");
                    }
                }
                x.close("geometry");
                if let Some((_, info, tex)) = usize::try_from(v.material).ok().and_then(|m| materials.get(m)) {
                    x.open("material", &[]);
                    x.text("diffuse", &rgba(info));
                    if let Some(f) = tex.and_then(|i| used_images.get(&i)) {
                        x.open("pbr", &[]);
                        x.open("metal", &[]);
                        x.text("albedo_map", &uri(f));
                        x.close("metal");
                        x.close("pbr");
                    }
                    x.close("material");
                }
                x.close("visual");
            }
            for (ci, c) in l.ext.get("urdf:collisions").and_then(J::as_array).into_iter().flatten().enumerate() {
                let Some(g) = c.get("geometry").and_then(Geometry::from_json) else { continue };
                let name = c.get("name").and_then(J::as_str).map_or_else(|| format!("collision{ci}"), str::to_string);
                x.open("collision", &[("name", name)]);
                let o = origin_from_json(c.get("origin"));
                if !is_identity(&o, 0.0) {
                    x.text("pose", &pose_text(&o));
                }
                x.open("geometry", &[]);
                sdf_geom(&mut x, &g);
                x.close("geometry");
                x.close("collision");
            }
            x.close("link");
        }
        for j in &joints {
            x.open("joint", &[("name", j.name.clone()), ("type", j.kind.clone())]);
            x.text("parent", &j.parent.map_or_else(|| "world".to_string(), |p| links[p].name.clone()));
            x.text("child", &links[j.child].name);
            for key in ["thread_pitch", "gearbox_ratio"] {
                if let Some(v) = jf(j.sdf.get(key)) {
                    x.text(key, &num(v));
                }
            }
            if let Some(r) = j.sdf.get("gearbox_reference_body").and_then(J::as_str) {
                x.text("gearbox_reference_body", r);
            }
            if j.kind != "fixed" && j.kind != "ball" {
                x.open("axis", &[]);
                x.text("xyz", &v3(&j.axis.unwrap_or([0.0, 0.0, 1.0])));
                let (lo, hi) = j.limit.unwrap_or((-UNLIMITED, UNLIMITED));
                if j.dynamics.is_some() || j.sdf.get("spring").is_some() {
                    let (d, f) = j.dynamics.unwrap_or((0.0, 0.0));
                    let sp = j.sdf.get("spring");
                    x.open("dynamics", &[]);
                    x.text("damping", &num(d));
                    x.text("friction", &num(f));
                    x.text("spring_reference", &num(jf(sp.and_then(|s| s.get("reference"))).unwrap_or(0.0)));
                    x.text("spring_stiffness", &num(jf(sp.and_then(|s| s.get("stiffness"))).unwrap_or(0.0)));
                    x.close("dynamics");
                }
                x.open("limit", &[]);
                x.text("lower", &num(if j.kind == "continuous" { -UNLIMITED } else { lo }));
                x.text("upper", &num(if j.kind == "continuous" { UNLIMITED } else { hi }));
                if let Some(e) = j.effort {
                    x.text("effort", &num(e));
                }
                if let Some(v) = j.velocity {
                    x.text("velocity", &num(v));
                }
                x.close("limit");
                x.close("axis");
            }
            if let Some(a2) = j.sdf.get("axis2") {
                x.open("axis2", &[]);
                x.text("xyz", &v3(&jv3(a2.get("xyz")).unwrap_or([0.0, 0.0, 1.0])));
                if let Some(d) = a2.get("dynamics") {
                    x.open("dynamics", &[]);
                    for k in ["damping", "friction", "spring_reference", "spring_stiffness"] {
                        x.text(k, &num(jf(d.get(k)).unwrap_or(0.0)));
                    }
                    x.close("dynamics");
                }
                x.open("limit", &[]);
                let l = a2.get("limit");
                for (k, def) in [("lower", -UNLIMITED), ("upper", UNLIMITED)] {
                    x.text(k, &num(jf(l.and_then(|l| l.get(k))).unwrap_or(def)));
                }
                for k in ["effort", "velocity"] {
                    if let Some(v) = jf(l.and_then(|l| l.get(k))) {
                        x.text(k, &num(v));
                    }
                }
                x.close("limit");
                x.close("axis2");
            }
            x.close("joint");
        }
        x.close("model");
        x.close("sdf");
    }
    (Some(Built { main: x.s, files }), is.list)
}

/// Links in the order the importer creates bones: depth first from the
/// roots, children in link order.
fn depth_first(links: &[LinkOut], roots: &[usize]) -> Vec<usize> {
    let mut order = vec![];
    let mut stack: Vec<usize> = roots.iter().rev().copied().collect();
    let mut seen = vec![false; links.len()];
    while let Some(l) = stack.pop() {
        if std::mem::replace(&mut seen[l], true) {
            continue;
        }
        order.push(l);
        for c in (0..links.len()).rev().filter(|&c| links[c].parent == Some(l)) {
            stack.push(c);
        }
    }
    order
}

fn urdf_geom(x: &mut X, g: &Geometry) {
    match g {
        Geometry::Box { size } => x.empty("box", &[("size", v3(size))]),
        Geometry::Cylinder { radius, length } => x.empty("cylinder", &[("radius", num(*radius)), ("length", num(*length))]),
        Geometry::Sphere { radius } => x.empty("sphere", &[("radius", num(*radius))]),
        Geometry::Mesh { filename, scale } => {
            let mut a = vec![("filename", filename.clone())];
            if *scale != [1.0; 3] {
                a.push(("scale", v3(scale)));
            }
            x.empty("mesh", &a);
        }
        // Callers filter on `in_urdf`.
        Geometry::Capsule { .. } | Geometry::Ellipsoid { .. } | Geometry::Plane { .. } => {}
    }
}

fn sdf_geom(x: &mut X, g: &Geometry) {
    match g {
        Geometry::Box { size } => {
            x.open("box", &[]);
            x.text("size", &v3(size));
            x.close("box");
        }
        Geometry::Cylinder { radius, length } | Geometry::Capsule { radius, length } => {
            let tag = if matches!(g, Geometry::Cylinder { .. }) { "cylinder" } else { "capsule" };
            x.open(tag, &[]);
            x.text("radius", &num(*radius));
            x.text("length", &num(*length));
            x.close(tag);
        }
        Geometry::Sphere { radius } => {
            x.open("sphere", &[]);
            x.text("radius", &num(*radius));
            x.close("sphere");
        }
        Geometry::Ellipsoid { radii } => {
            x.open("ellipsoid", &[]);
            x.text("radii", &v3(radii));
            x.close("ellipsoid");
        }
        Geometry::Plane { normal, size } => {
            x.open("plane", &[]);
            x.text("normal", &v3(normal));
            x.text("size", &v3(size));
            x.close("plane");
        }
        Geometry::Mesh { filename, scale } => {
            x.open("mesh", &[]);
            x.text("uri", filename);
            if *scale != [1.0; 3] {
                x.text("scale", &v3(scale));
            }
            x.close("mesh");
        }
    }
}
