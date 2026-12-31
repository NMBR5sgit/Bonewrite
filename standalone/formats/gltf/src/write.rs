//! IR → glTF 2.0 with an in-house writer (ADR-0012). The same `build` runs
//! for `validate` (issues only) and `write`, so what the user is warned
//! about is exactly what gets written. The output is deterministic: no
//! timestamps and a fixed key order, so identical scenes give identical bytes.

use crate::b64;
use crate::constraints;
use crate::vrm::{NODE_FREE_ROOT_EXTENSIONS, Resolver};
use crate::vrm_export::{self, Layout, Target};
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_max_abs_diff, mat4_mul, QUAT_IDENTITY};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

pub(crate) const GENERATOR_PREFIX: &str = "Bonewrite glTF exporter";
const GENERATOR: &str = concat!("Bonewrite glTF exporter ", env!("CARGO_PKG_VERSION"));
const ARRAY_BUFFER: u32 = 34962;
const ELEMENT_ARRAY_BUFFER: u32 = 34963;
const FLOAT: u32 = 5126;
const UNSIGNED_SHORT: u32 = 5123;
const UNSIGNED_INT: u32 = 5125;
const MAX_JOINTS: usize = u16::MAX as usize + 1;

/// Issues `validate` reports: a plain glTF build without export options.
/// The rig-data reports (`EXPORT_*` drops, where constraints go) depend on
/// what the actual export writes (a `.vrm` keeps humanoid and expressions and
/// writes more `VRMC_node_constraint`), so `write` reports them.
pub(crate) fn plan_issues(r: &SceneReader) -> Vec<Issue> {
    build(r, &Target::default()).1.into_iter().filter(|i| !i.code.starts_with("EXPORT_") && !RIG_TARGET_CODES.contains(&i.code)).collect()
}

/// Constraint reports whose content depends on the export target.
const RIG_TARGET_CODES: [&str; 2] = ["GLTF_CONSTRAINT_EXTRAS_ONLY", "GLTF_VRM_CONSTRAINT_APPROXIMATED"];

/// Write `path`: `.vrm` writes VRM 1.0 (validated), `.gltf` embedded JSON,
/// anything else GLB. `opts` are the validated export options.
pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, opts: &Value) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    host.progress(0.1, "building glTF");
    let lower = path.to_ascii_lowercase();
    let t = Target {
        vrm: lower.ends_with(".vrm"),
        meta: opts.get("meta").and_then(Value::as_object).cloned(),
        node_constraints: opts.get("vrm_node_constraints").and_then(Value::as_bool),
    };
    // `validate` already reported the plan; report only what differs here.
    let plan: std::collections::BTreeSet<(&str, String)> = plan_issues(&r).into_iter().map(|i| (i.code, i.message)).collect();
    let (out, issues) = build(&r, &t);
    let mut failed = out.is_none();
    for i in &issues {
        failed |= i.category == RIG_CAT_ERROR && (t.vrm || out.is_none());
        if !plan.contains(&(i.code, i.message.clone())) {
            let (c, m) = (c_string(i.code), c_string(&i.message));
            (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
        }
    }
    let Some((root, bin)) = out.filter(|_| !failed) else {
        return Err(RIG_ERR_FORMAT);
    };
    host.checkpoint(0.8, "encoding")?;
    let bytes = if lower.ends_with(".gltf") { embedded(root, &bin) } else { glb(&root, &bin) };
    host.write_file(path, &bytes)?;
    host.progress(1.0, "glTF written");
    Ok(())
}

fn to_json(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

fn glb(root: &Value, bin: &[u8]) -> Vec<u8> {
    let mut root = root.clone();
    if !bin.is_empty() {
        root["buffers"] = json!([{ "byteLength": bin.len() }]);
    }
    let mut j = to_json(&root);
    j.resize(j.len().next_multiple_of(4), b' ');
    let mut b = bin.to_vec();
    b.resize(b.len().next_multiple_of(4), 0);
    let total = 12 + 8 + j.len() + if b.is_empty() { 0 } else { 8 + b.len() };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(j.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&j);
    if !b.is_empty() {
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&b);
    }
    out
}

fn embedded(mut root: Value, bin: &[u8]) -> Vec<u8> {
    if !bin.is_empty() {
        root["buffers"] = json!([{
            "byteLength": bin.len(),
            "uri": format!("data:application/octet-stream;base64,{}", b64::encode(bin)),
        }]);
    }
    to_json(&root)
}

// ------------------------------------------------------------------ binary builder

#[derive(Default)]
struct Bin {
    data: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Bin {
    fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        self.data.resize(self.data.len().next_multiple_of(4), 0);
        let mut v = json!({ "buffer": 0, "byteOffset": self.data.len(), "byteLength": bytes.len() });
        if let Some(t) = target {
            v["target"] = t.into();
        }
        self.data.extend_from_slice(bytes);
        self.views.push(v);
        self.views.len() - 1
    }

    fn accessor(&mut self, view: usize, component: u32, count: usize, ty: &str, minmax: Option<(Vec<f32>, Vec<f32>)>) -> usize {
        let mut a = json!({ "bufferView": view, "componentType": component, "count": count, "type": ty });
        if let Some((mn, mx)) = minmax {
            a["min"] = json!(mn);
            a["max"] = json!(mx);
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }

    fn floats(&mut self, data: &[f32], comps: usize, ty: &str, with_bounds: bool, target: Option<u32>) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|f| f.to_le_bytes()).collect();
        let view = self.view(&bytes, target);
        let bounds = with_bounds.then(|| {
            let (mut mn, mut mx) = (vec![f32::INFINITY; comps], vec![f32::NEG_INFINITY; comps]);
            for e in data.chunks(comps) {
                for (c, v) in e.iter().enumerate() {
                    mn[c] = mn[c].min(*v);
                    mx[c] = mx[c].max(*v);
                }
            }
            (mn, mx)
        });
        self.accessor(view, FLOAT, data.len() / comps, ty, bounds)
    }

    fn u32s(&mut self, data: &[u32]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, Some(ELEMENT_ARRAY_BUFFER));
        self.accessor(view, UNSIGNED_INT, data.len(), "SCALAR", None)
    }

    fn u16x4(&mut self, data: &[u16]) -> usize {
        let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, Some(ARRAY_BUFFER));
        self.accessor(view, UNSIGNED_SHORT, data.len() / 4, "VEC4", None)
    }
}

// ------------------------------------------------------------------ helpers

/// PNG / JPEG magic (the only types core glTF holds).
fn sniff_mime(d: &[u8]) -> Option<String> {
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png".into())
    } else if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg".into())
    } else {
        None
    }
}

pub(crate) fn wrap_gl(c: u32) -> u32 {
    match c {
        RIG_WRAP_CLAMP_TO_EDGE => 33071,
        RIG_WRAP_MIRRORED_REPEAT => 33648,
        _ => 10497,
    }
}

pub(crate) fn filter_gl(c: u32) -> Option<u32> {
    match c {
        RIG_FILTER_NEAREST => Some(9728),
        RIG_FILTER_LINEAR => Some(9729),
        RIG_FILTER_NEAREST_MIPMAP_NEAREST => Some(9984),
        RIG_FILTER_LINEAR_MIPMAP_NEAREST => Some(9985),
        RIG_FILTER_NEAREST_MIPMAP_LINEAR => Some(9986),
        RIG_FILTER_LINEAR_MIPMAP_LINEAR => Some(9987),
        _ => None,
    }
}

fn trs_of(t: &RigTrs) -> Trs {
    Trs { t: t.t, r: t.r, s: t.s }
}

fn put_trs(o: &mut Map<String, Value>, t: &RigTrs) {
    // Defaults are judged on the f32 values actually written, so a value
    // that only rounds to the default is omitted the same way on re-export.
    let (tt, r, s) = (t.t.map(|v| v as f32), t.r.map(|v| v as f32), t.s.map(|v| v as f32));
    if tt != [0.0; 3] {
        o.insert("translation".into(), json!(tt));
    }
    if r != [0.0, 0.0, 0.0, 1.0] {
        o.insert("rotation".into(), json!(r));
    }
    if s != [1.0; 3] {
        o.insert("scale".into(), json!(s));
    }
}



/// A raw (sheared) matrix from the bag is written back only while the
/// node's TRS still equals its decomposition, i.e. the node is unedited.
fn matrix_if_unedited(v: Option<&Value>, t: &RigTrs) -> Option<Mat4> {
    let a = v?.as_array()?;
    if a.len() != 16 {
        return None;
    }
    let mut m = [0.0; 16];
    for (i, x) in a.iter().enumerate() {
        m[i] = x.as_f64()?;
    }
    let (d, _) = Trs::from_mat4(&m);
    let close = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
    let same_rot = close(&d.r, &t.r) || close(&d.r.map(|v| -v), &t.r);
    (close(&d.t, &t.t) && close(&d.s, &t.s) && same_rot).then_some(m)
}

/// Take a bag entry if it is a JSON object (otherwise it stays in the bag).
fn take_object(bag: &mut BTreeMap<String, Value>, key: &str) -> Option<Map<String, Value>> {
    if matches!(bag.get(key), Some(Value::Object(_))) {
        match bag.remove(key) {
            Some(Value::Object(m)) => Some(m),
            _ => None,
        }
    } else {
        None
    }
}

/// Collect extension names from every `extensions` object outside `extras`.
fn extensions_used(v: &Value, out: &mut std::collections::BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == "extras" {
                    continue;
                }
                if k == "extensions"
                    && let Value::Object(e) = x
                {
                    out.extend(e.keys().cloned());
                }
                extensions_used(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| extensions_used(x, out)),
        _ => {}
    }
}

/// World matrices along a bone chain built from the per-bone TRS `pick`
/// selects, composed parent-first. The TRS are the f32-rounded values
/// actually written to the file, so derived matrices are bit-stable across
/// export/import cycles.
fn chain_of(bones: &[BoneInfo], pick: impl Fn(&BoneInfo) -> &RigTrs) -> Vec<Mat4> {
    let mut out: Vec<Mat4> = Vec::with_capacity(bones.len());
    for b in bones {
        let r = pick(b);
        let l = Trs {
            t: r.t.map(|v| v as f32 as f64),
            r: r.r.map(|v| v as f32 as f64),
            s: r.s.map(|v| v as f32 as f64),
        }
        .to_mat4();
        let w = match usize::try_from(b.parent_index).ok().and_then(|p| out.get(p)) {
            Some(p) => mat4_mul(p, &l),
            None => l,
        };
        out.push(w);
    }
    out
}

/// World matrices along the rest chain — the same chain the joint node TRS
/// are emitted from, so marker/derived IBMs stay consistent with the graph.
fn world_bind(bones: &[BoneInfo]) -> Vec<Mat4> {
    chain_of(bones, |b| &b.rest_local)
}

/// World matrices along the bind chain: the skeleton's bind pose in scene
/// space (the bind_local chain), which is what the file's inverse bind
/// matrices invert. Composed in raw f64 from the bind_local TRS — the same
/// raw values the reader reconstructs from the emitted IBMs — so the reader's
/// per-level rebuild noise telescopes (psi_i = theta_i - theta_{i-1}) instead
/// of accumulating with depth, and the writer's next pass recomposes exactly
/// the same chain, which is what makes `skin_ibms` a fixed point of the
/// export/import cycle.
fn bind_chain(bones: &[BoneInfo]) -> Vec<Mat4> {
    if bones.iter().any(|b| b.bind_local != RigTrs::IDENTITY) {
        chain_of_trs(bones, &bones.iter().map(|b| b.bind_local).collect::<Vec<_>>())
    } else {
        world_bind(bones)
    }
}

/// Chain composed from a precomputed per-bone TRS list in raw f64 (no f32
/// rounding of the components). Used both for the initial bind chain and for
/// the `skin_ibms` iteration recomposition, so every composition in the
/// export/import cycle sees the same values: the reader reconstructs
/// `bind_local` as a raw f64 decompose of the emitted IBMs, and the writer's
/// next pass must recompose exactly that, or the fixed point drifts by the
/// rounding difference each pass.
fn chain_of_trs(bones: &[BoneInfo], trs: &[RigTrs]) -> Vec<Mat4> {
    let mut out: Vec<Mat4> = Vec::with_capacity(bones.len());
    for (b, r) in bones.iter().zip(trs) {
        let l = Trs { t: r.t, r: r.r, s: r.s }.to_mat4();
        let w = match usize::try_from(b.parent_index).ok().and_then(|p| out.get(p)) {
            Some(p) => mat4_mul(p, &l),
            None => l,
        };
        out.push(w);
    }
    out
}

/// Inverse bind matrices for one skeleton, in bone order, as the f32 values
/// the file stores.
///
/// The IBMs start as the inverses of the bind chain (the bind_local chain
/// composed in raw f64), snapped to a uniform 2^-24 grid in f32 arithmetic,
/// then iterate the reader's rebuild: the reader rebuilds bind_local from
/// the emitted IBMs as `decompose(inv(bind_world[parent]) * bind_world[b])`,
/// and recomposing that rebuilt chain must reproduce the emitted IBMs.
///
/// The grid is what makes the iteration converge. Without it the map has no
/// fixed point on rotating chains: the f32 rounding of the emitted IBMs
/// feeds back through the reader's decompose as a ~1-ulp-per-iteration
/// ratchet that grows with chain depth (the quadruped tail ratchets
/// monotonically, the 17-bone snake drifts), so repeated exports drift
/// apart. The 2^-24 grid is coarse enough that the ratchet cannot walk the
/// snapped value, and running the snap in f32 arithmetic makes every snapped
/// entry exactly representable in the f32 the file stores — the value
/// survives the round trip bit-identically, so the map is idempotent and the
/// fixed point is reached in a few iterations. A single unsnapped pass is
/// not a fixed point on deep skeletons like snake_16bone either.
fn skin_ibms(bones: &[BoneInfo]) -> Vec<Mat4> {
    let inv = |w: &Mat4| mat4_inverse(w).unwrap_or(IDENTITY);
    // The f32 projection is part of the map: the file stores f32 IBMs and
    // the reader rebuilds from those, so the fixed point must be reached on
    // f32-exact values. The snap runs entirely in f32 arithmetic — a uniform
    // 2^-24 grid whose multiples are f32-exact by construction (the old
    // f64 snap produced non-exact multiples for entries above 1) — and is
    // coarse enough that the ~1-ulp-per-iteration decompose ratchet (the
    // f32 rounding of the emitted IBMs feeding back through the reader's
    // decompose, growing with chain depth) cannot walk the snapped value:
    // the fixed point is reached in a few iterations even on the 17-bone
    // snake. Without any grid the map has no fixed point on rotating chains
    // at all (the quadruped tail ratchets monotonically).
    let step = snap_ibm_grid;
    let initial: Vec<Mat4> = bind_chain(bones).iter().map(|w| step(&inv(w))).collect();
    let mut ibms = initial.clone();
    // A chain the grid cannot hold still (long rotated chains such as a
    // T-pose arm out to the fingertips) ratchets ~1 ulp per pass instead of
    // converging; 512 passes walked a fingertip's bind 3e-5 away from the
    // skeleton's (run-17 muscle transplant). Stop as soon as the iteration
    // has drifted measurably from the exact inverse and emit the exact
    // inverse instead: accurate, and a re-export moves it by at most one
    // pass, never by an accumulated ratchet.
    const MAX_DRIFT: f64 = 1e-6;
    let drift = |a: &[Mat4]| a.iter().zip(&initial).flat_map(|(x, y)| x.iter().zip(y).map(|(p, q)| (p - q).abs())).fold(0.0, f64::max);
    for _ in 0..512 {
        if drift(&ibms) > MAX_DRIFT {
            return initial;
        }
        let world: Vec<Mat4> = ibms.iter().map(inv).collect();
        let mut trs: Vec<RigTrs> = Vec::with_capacity(bones.len());
        for (i, b) in bones.iter().enumerate() {
            let bind_m = match usize::try_from(b.parent_index).ok().and_then(|p| world.get(p)) {
                Some(pw) => mat4_mul(&inv(pw), &world[i]),
                None => world[i],
            };
            let (t, _) = Trs::from_mat4(&bind_m);
            trs.push(RigTrs { t: t.t, r: t.r, s: t.s });
        }
        let next: Vec<Mat4> = chain_of_trs(bones, &trs).iter().map(|w| step(&inv(w))).collect();
        if next == ibms {
            break;
        }
        ibms = next;
    }
    ibms
}

/// The uniform 2^-24 grid snap in f32 arithmetic (see `skin_ibms`): every
/// snapped entry is f32-exact by construction, so the value survives the
/// round trip bit-identically and the export/import cycle is idempotent.
fn snap_ibm_grid(m: &Mat4) -> Mat4 {
    m.map(|v| {
        let x = v as f32;
        if !(x.abs() > 1e-12) {
            return v;
        }
        ((x * 16777216.0f32).round() / 16777216.0f32) as f64
    })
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
                let l = trs_of(&nodes[c].local).to_mat4();
                let pw = usize::try_from(nodes[c].parent).ok().filter(|&p| p < n && p != c).and_then(|p| world[p]);
                world[c] = Some(pw.map_or(l, |p| mat4_mul(&p, &l)));
            }
        }
    }
    world.into_iter().map(|w| w.unwrap_or(IDENTITY)).collect()
}

// ------------------------------------------------------------------ build

type Built = (Option<(Value, Vec<u8>)>, Vec<Issue>);

fn build(r: &SceneReader, t: &Target) -> Built {
    let mut issues = Vec::new();
    let rig: Option<Value> = r.rig_json().and_then(|s| serde_json::from_str(&s).ok());
    let mut issue = |category, severity, code, message: String| issues.push(Issue { category, severity, code, message });

    let mut bag: BTreeMap<String, Value> = (0..r.extension_count())
        .filter_map(|i| r.extension(i))
        .map(|(k, v)| {
            let val = serde_json::from_str(&v).unwrap_or(Value::String(v));
            (k, val)
        })
        .collect();
    let nodes: Vec<NodeInfo> = (0..r.node_count()).filter_map(|i| r.node(i)).collect();
    let skels: Vec<(String, Vec<BoneInfo>)> =
        (0..r.skeleton_count()).filter_map(|s| r.skeleton(s).map(|(name, n)| (name, (0..n).filter_map(|b| r.bone(s, b)).collect()))).collect();
    let mesh_count = r.mesh_count();

    let mut fatal = false;
    for (s, (name, bones)) in skels.iter().enumerate() {
        if bones.len() > MAX_JOINTS {
            fatal = true;
            issue(
                RIG_CAT_ERROR,
                RIG_SEV_HIGH,
                "GLTF_TOO_MANY_JOINTS",
                format!("skeleton {s} '{name}' has {} bones; glTF JOINTS are u16 (max {MAX_JOINTS})", bones.len()),
            );
        }
    }
    if fatal {
        return (None, issues);
    }

    // glTF node layout: IR nodes first, then each skeleton's bones.
    let mut bone_base = Vec::with_capacity(skels.len());
    let mut next = nodes.len();
    for (_, bones) in &skels {
        bone_base.push(next);
        next += bones.len();
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); next];
    let mut scene_roots = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        match usize::try_from(n.parent).ok().filter(|&p| p < nodes.len() && p != i) {
            Some(p) => children[p].push(i),
            None => scene_roots.push(i),
        }
    }
    let mesh_skel = |m: i32| usize::try_from(m).ok().and_then(|m| r.mesh(m)).map_or(-1, |m| m.skin_skeleton);
    let worlds = node_worlds(&nodes);
    // The node joints hang under in the emitted graph (first user of the
    // skeleton), used to derive each skin's absolute inverse bind matrices.
    let mut owners: Vec<Option<usize>> = Vec::with_capacity(skels.len());
    for (s, (name, bones)) in skels.iter().enumerate() {
        let users: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].skeleton == s as i32 || mesh_skel(nodes[i].mesh) == s as i32).collect();
        let owner = users.first().copied();
        owners.push(owner);
        if users.iter().any(|&u| bw_math::mat4_max_abs_diff(&worlds[u], &worlds[users[0]]) > 1e-6) {
            issue(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "GLTF_SKELETON_SHARED",
                format!("skeleton '{name}' is used by {} nodes with different transforms; glTF joints follow the first one", users.len()),
            );
        }
        // glTF skins live in world space: a skinned mesh node's own transform
        // is ignored, and only a node holding a skinned mesh marks a skeleton
        // instance. Readers therefore see such a node as a root at the
        // identity, joints under any other placement with that placement
        // baked in, and a mesh-less skeleton node as a plain node.
        let off_identity = |i: usize| bw_math::mat4_max_abs_diff(&worlds[i], &IDENTITY) > 1e-9;
        let placed_off_root = users.iter().any(|&u| mesh_skel(nodes[u].mesh) == s as i32 && (nodes[u].parent >= 0 || off_identity(u)));
        let bare = users.iter().filter(|&&u| nodes[u].skeleton == s as i32 && mesh_skel(nodes[u].mesh) != s as i32).count();
        let baked = owner.is_some_and(off_identity);
        if placed_off_root || bare > 0 || baked {
            issue(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "GLTF_SKIN_REROOTED",
                format!(
                    "skeleton '{name}' is placed below the scene root or by a node without its skinned mesh; glTF skins are world-space, so its skinned mesh nodes become roots at the identity, \
                     the placement is baked into the root joints and {bare} mesh-less skeleton node(s) become plain nodes (the deformed result is unchanged)"
                ),
            );
        }
        for (b, bone) in bones.iter().enumerate() {
            let g = bone_base[s] + b;
            match usize::try_from(bone.parent_index).ok().filter(|&p| p < bones.len()) {
                Some(p) => children[bone_base[s] + p].push(g),
                None => match owner {
                    Some(o) => children[o].push(g),
                    None => scene_roots.push(g),
                },
            }
        }
    }
    // Leaf deform bones get a tail-marker child joint. Readers (Blender and
    // most engines) derive a bone's tail from its child node; a leaf has
    // none, so its tail falls back to its own node translation — which
    // encodes the PARENT's length (a short toe bone would render stretched
    // to the foot's length). The marker node sits at the bone's true tail.
    let mut markers: Vec<(usize, usize, Mat4)> = Vec::new();
    for (s, (_, bones)) in skels.iter().enumerate() {
        let wb = world_bind(bones);
        for (b, bone) in bones.iter().enumerate() {
            let g = bone_base[s] + b;
            if !children[g].is_empty() || !bone.deform || bone.length <= 1e-9 {
                continue;
            }
            // Readers infer a leaf's length from its node translation, which
            // is the parent's length; a marker is only needed when they differ.
            let parent_len = usize::try_from(bone.parent_index)
                .ok()
                .filter(|&p| p < bones.len())
                .map_or(0.0, |p| bones[p].length);
            if (bone.length - parent_len).abs() <= 1e-6 {
                continue;
            }
            let local = Trs { t: [0.0, bone.length, 0.0], r: QUAT_IDENTITY, s: [1.0; 3] }.to_mat4();
            markers.push((s, b, mat4_mul(&wb[b], &local)));
        }
    }
    let marker_base = next;
    next += markers.len();
    children.resize(next, Vec::new());
    for (i, &(s, b, _)) in markers.iter().enumerate() {
        children[bone_base[s] + b].push(marker_base + i);
    }

    let mut bin = Bin::default();
    // One skin per skeleton, in skeleton order, even when no mesh is skinned
    // to it: a glTF skin is the only thing that marks nodes as joints, so
    // this keeps skeleton identity and order across a round trip. Its IBMs
    // are the inverses of the skeleton's bind worlds (the bind_local chain):
    // readers take a file's IBM as the inverse of a joint's scene-space bind
    // pose, so emitting this form preserves the bind exactly (including a
    // bind pose that differs from the rest pose), and canonicalising them
    // against the emitted rest chain reproduces the same relative form.
    let skins: Vec<(usize, Vec<[f64; 16]>)> =
        skels.iter().enumerate().map(|(s, (_, bones))| (s, skin_ibms(bones))).collect();
    // Extra skins for meshes whose own inverse bind matrices differ from the
    // skeleton's canonical one (several skins bound against different poses
    // sharing joints, ADR-0072): the mesh keeps its own matrices, and the
    // reader merges the copies back into one skeleton on re-import.
    let mut extra_skins: Vec<(usize, Vec<Mat4>)> = Vec::new();
    let mut gl_meshes: Vec<Value> = Vec::new();
    let mut mesh_map: Vec<Option<(usize, Option<usize>)>> = vec![None; mesh_count];
    let mut mesh_targets = vec![0usize; mesh_count];
    for (mi, slot) in mesh_map.iter_mut().enumerate() {
        let Some(m) = r.mesh(mi) else { continue };
        let name = r.mesh_name(mi).unwrap_or_default();
        let vc = m.positions.len();
        if vc == 0 {
            issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "GLTF_EMPTY_MESH", format!("mesh {mi} '{name}' has no vertices; glTF cannot store an empty mesh"));
            continue;
        }
        let mut attrs = Map::new();
        attrs.insert("POSITION".into(), bin.floats(m.positions.as_flattened(), 3, "VEC3", true, Some(ARRAY_BUFFER)).into());
        if let Some(n) = r.vertex_attr(mi, RIG_ATTR_NORMAL, 0) {
            attrs.insert("NORMAL".into(), bin.floats(n, 3, "VEC3", false, Some(ARRAY_BUFFER)).into());
        }
        if let Some(t) = r.vertex_attr(mi, RIG_ATTR_TANGENT, 0) {
            attrs.insert("TANGENT".into(), bin.floats(t, 4, "VEC4", false, Some(ARRAY_BUFFER)).into());
        }
        for set in 0..m.uv_set_count as u32 {
            if let Some(uv) = r.vertex_attr(mi, RIG_ATTR_UV, set) {
                attrs.insert(format!("TEXCOORD_{set}"), bin.floats(uv, 2, "VEC2", false, Some(ARRAY_BUFFER)).into());
            }
        }
        for set in 0..m.color_set_count as u32 {
            if let Some(c) = r.vertex_attr(mi, RIG_ATTR_COLOR, set) {
                attrs.insert(format!("COLOR_{set}"), bin.floats(c, 4, "VEC4", false, Some(ARRAY_BUFFER)).into());
            }
        }

        let mut skin_index = None;
        if let (Some(sk), Some(s)) = (r.skin(mi), usize::try_from(m.skin_skeleton).ok().filter(|&s| s < skels.len())) {
            let bones = &skels[s].1;
            let max = sk.counts.iter().copied().max().unwrap_or(0) as usize;
            let sets = max.div_ceil(4).max(1);
            let mut js = vec![vec![0u16; vc * 4]; sets];
            let mut ws = vec![vec![0f32; vc * 4]; sets];
            let mut at = 0usize;
            // Garbage in the IR skin (zero-weight vertices carrying stale bone
            // ids, denormal weights) would tear the rest pose apart in any
            // glTF viewer: keep only real influences, renormalise, and say so.
            // Clean data is written bit-exact: no divide-by-sum on weights that
            // already sum to 1, or the f32 round trip would shift every weight
            // by an ulp and break lossless round trips.
            let mut sanitized = 0usize;
            let mut unnormalized = 0usize;
            for (v, &c) in sk.counts.iter().enumerate() {
                let mut infl: Vec<(u32, f32)> = Vec::new();
                for k in 0..c as usize {
                    let (b, w) = (sk.bones[at + k], sk.weights[at + k]);
                    if w.is_finite() && w > 1e-6 && (b as usize) < bones.len() {
                        infl.push((b, w));
                    }
                }
                let sum: f32 = infl.iter().map(|&(_, w)| w).sum();
                let dropped = infl.len() != c as usize;
                if dropped {
                    sanitized += 1;
                } else if (sum - 1.0).abs() > 1e-3 {
                    unnormalized += 1;
                }
                let renorm = dropped || (sum - 1.0).abs() > 1e-4;
                for (k, &(b, w)) in infl.iter().enumerate().take(sets * 4) {
                    js[k / 4][v * 4 + k % 4] = b as u16;
                    ws[k / 4][v * 4 + k % 4] = if renorm && sum > 1e-6 { w / sum } else { w };
                }
                at += c as usize;
            }
            if sanitized > 0 {
                issue(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "GLTF_SKIN_SANITIZED",
                    format!(
                        "mesh {mi}: {sanitized} vertex/vertices had zero-weight or out-of-range bone influences; dropped and renormalised"
                    ),
                );
            }
            if unnormalized > 0 {
                issue(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "GLTF_WEIGHTS_NOT_NORMALIZED",
                    format!(
                        "mesh {mi}: {unnormalized} vertex weight set(s) do not sum to 1; renormalised on write (glTF requires normalized weights)"
                    ),
                );
            }
            for k in 0..sets {
                attrs.insert(format!("JOINTS_{k}"), bin.u16x4(&js[k]).into());
                attrs.insert(format!("WEIGHTS_{k}"), bin.floats(&ws[k], 4, "VEC4", false, Some(ARRAY_BUFFER)).into());
            }
            // Default: the mesh's skin is the skeleton's skin (one skin per
            // skeleton, so re-import never sees duplicate joint lists to
            // merge). A mesh whose own IBMs differ from the skeleton's
            // canonical ones — several skins bound against different poses
            // sharing joints (ADR-0072) — keeps its own as an extra skin.
            // Both forms are absolute (inv of each bone's bind chain world),
            // so the reader merges the copies back into one skeleton with
            // each mesh's own binding.
            let differs = sk.inverse_bind_matrices.len() == bones.len()
                && (0..bones.len()).any(|b| mat4_max_abs_diff(&sk.inverse_bind_matrices[b], &skins[s].1[b]) > 1e-6);
            if differs {
                let ibms: Vec<Mat4> = sk.inverse_bind_matrices.iter().map(|m| snap_ibm_grid(m)).collect();
                extra_skins.push((s, ibms));
                skin_index = Some(skels.len() + extra_skins.len() - 1);
                issue(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "GLTF_SKIN_VARIANT",
                    format!(
                        "mesh {mi}: own inverse bind matrices differ from skeleton '{}'s canonical ones; written as an extra skin (re-import merges it back into one skeleton)",
                        skels[s].0
                    ),
                );
            } else {
                skin_index = Some(s);
            }
        }

        let mut targets = Vec::new();
        let (mut names, mut weights) = (Vec::new(), Vec::new());
        for k in 0..m.morph_count {
            let Some(mt) = r.morph(mi, k) else { continue };
            let mut t = Map::new();
            t.insert("POSITION".into(), bin.floats(mt.position_deltas.as_flattened(), 3, "VEC3", true, Some(ARRAY_BUFFER)).into());
            if let Some(n) = mt.normal_deltas {
                t.insert("NORMAL".into(), bin.floats(n.as_flattened(), 3, "VEC3", false, Some(ARRAY_BUFFER)).into());
            }
            targets.push(Value::Object(t));
            names.push(Value::String(mt.name));
            weights.push(json!(mt.default_weight));
        }

        // One primitive per submesh; triangles no submesh covers get their own.
        let tri_count = m.indices.len() / 3;
        let mut ranges: Vec<(usize, usize, i32)> = Vec::new();
        let mut covered = vec![false; tri_count];
        for k in 0..m.submesh_count {
            if let Some((start, count, mat)) = r.submesh(mi, k) {
                let (s, c) = (start as usize, count as usize);
                if s % 3 == 0 && c % 3 == 0 && s + c <= m.indices.len() && c > 0 {
                    covered[s / 3..(s + c) / 3].iter_mut().for_each(|x| *x = true);
                    ranges.push((s, c, mat));
                }
            }
        }
        let mut rest = Vec::new();
        for (t, c) in covered.iter().enumerate() {
            if !c {
                rest.extend_from_slice(&m.indices[t * 3..t * 3 + 3]);
            }
        }
        if !ranges.is_empty() && !rest.is_empty() {
            issue(
                RIG_CAT_CONVERTED,
                RIG_SEV_LOW,
                "GLTF_UNASSIGNED_TRIANGLES",
                format!("mesh {mi}: triangles outside every submesh written as an extra primitive"),
            );
        }
        let mut prims = Vec::new();
        let mut prim = |idx: &[u32], mat: i32, bin: &mut Bin| {
            let mut p = json!({ "attributes": Value::Object(attrs.clone()), "mode": 4 });
            if idx.is_empty() {
                p["mode"] = 0.into();
            } else {
                p["indices"] = bin.u32s(idx).into();
            }
            if mat >= 0 {
                p["material"] = mat.into();
            }
            if !targets.is_empty() {
                p["targets"] = Value::Array(targets.clone());
            }
            prims.push(p);
        };
        for &(s, c, mat) in &ranges {
            prim(&m.indices[s..s + c], mat, &mut bin);
        }
        if !rest.is_empty() || ranges.is_empty() {
            if m.indices.is_empty() {
                issue(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "GLTF_MESH_NO_TRIANGLES", format!("mesh {mi} '{name}' has no triangles; written as points"));
            }
            prim(&rest, -1, &mut bin);
        }

        let mut mj = json!({ "name": name, "primitives": prims });
        let mut extras = take_object(&mut bag, &format!("gltf:mesh:{mi}:extras")).unwrap_or_default();
        if !names.is_empty() {
            extras.insert("targetNames".into(), Value::Array(names));
            mj["weights"] = Value::Array(weights);
        }
        if !extras.is_empty() {
            mj["extras"] = Value::Object(extras);
        }
        if let Some(e) = take_object(&mut bag, &format!("gltf:mesh:{mi}:extensions")) {
            mj["extensions"] = Value::Object(e);
        }
        mesh_targets[mi] = targets.len();
        *slot = Some((gl_meshes.len(), skin_index));
        gl_meshes.push(mj);
    }
    // Nodes.
    let mut gl_nodes: Vec<Value> = Vec::with_capacity(next);
    for (i, n) in nodes.iter().enumerate() {
        let mut o = Map::new();
        o.insert("name".into(), n.name.clone().into());
        let mk = format!("gltf:node:{i}:matrix");
        match matrix_if_unedited(bag.get(&mk), &n.local) {
            Some(m) => {
                bag.remove(&mk);
                o.insert("matrix".into(), json!(m.map(|v| v as f32)));
            }
            None => put_trs(&mut o, &n.local),
        }
        if let Some((gm, skin)) = usize::try_from(n.mesh).ok().and_then(|m| mesh_map.get(m).copied().flatten()) {
            o.insert("mesh".into(), gm.into());
            if let Some(s) = skin {
                o.insert("skin".into(), s.into());
            }
        }
        if !children[i].is_empty() {
            o.insert("children".into(), json!(children[i]));
        }
        if let Some(x) = bag.remove(&format!("gltf:node:{i}:extras")) {
            o.insert("extras".into(), x);
        }
        if let Some(e) = take_object(&mut bag, &format!("gltf:node:{i}:extensions")) {
            o.insert("extensions".into(), Value::Object(e));
        }
        gl_nodes.push(Value::Object(o));
    }
    for (s, (_, bones)) in skels.iter().enumerate() {
        for (b, bone) in bones.iter().enumerate() {
            let g = bone_base[s] + b;
            let mut o = Map::new();
            o.insert("name".into(), bone.name.clone().into());
            let key = |k: &str| format!("gltf:bone:{s}:{}:{k}", bone.id);
            match matrix_if_unedited(bag.get(&key("matrix")), &bone.rest_local) {
                Some(m) => {
                    bag.remove(&key("matrix"));
                    o.insert("matrix".into(), json!(m.map(|v| v as f32)));
                }
                None => put_trs(&mut o, &bone.rest_local),
            }
            if !children[g].is_empty() {
                o.insert("children".into(), json!(children[g]));
            }
            let mut extras = take_object(&mut bag, &key("extras")).unwrap_or_default();
            extras.insert("bonewrite".into(), json!({ "id": bone.id, "length": bone.length, "roll": bone.roll, "role": bone.role, "deform": bone.deform }));
            o.insert("extras".into(), Value::Object(extras));
            if let Some(e) = take_object(&mut bag, &key("extensions")) {
                o.insert("extensions".into(), Value::Object(e));
            }
            gl_nodes.push(Value::Object(o));
        }
    }
    // Tail markers for leaf bones (see the marker computation above): plain
    // child joints at each leaf's true tail, no mesh of their own.
    for &(s, b, _) in &markers {
        let bone = &skels[s].1[b];
        let mut o = Map::new();
        o.insert("name".into(), format!("{}_end", bone.name).into());
        put_trs(&mut o, &RigTrs { t: [0.0, bone.length, 0.0], r: [0.0, 0.0, 0.0, 1.0], s: [1.0; 3] });
        let mut extras = Map::new();
        extras.insert(
            "bonewrite".into(),
            json!({ "id": bone.id.saturating_add(1_000_000), "length": bone.length, "roll": 0.0, "role": 0, "deform": false }),
        );
        o.insert("extras".into(), Value::Object(extras));
        gl_nodes.push(Value::Object(o));
    }
    // A mesh that no node places would be written but never instanced:
    // invisible in every viewer and, when skinned, without its skin (a glTF
    // skin hangs on the node). Each such mesh gets a new root node at the
    // origin, after the bone nodes so no index above moves.
    let mut placed_node: BTreeMap<usize, usize> = BTreeMap::new();
    let placed: std::collections::BTreeSet<usize> = nodes.iter().filter_map(|n| usize::try_from(n.mesh).ok()).collect();
    for (mi, slot) in mesh_map.iter().enumerate() {
        let Some((gm, skin)) = *slot else { continue };
        if placed.contains(&mi) {
            continue;
        }
        let name = r.mesh_name(mi).unwrap_or_default();
        let mut o = Map::new();
        o.insert("name".into(), name.clone().into());
        o.insert("mesh".into(), gm.into());
        if let Some(s) = skin {
            o.insert("skin".into(), s.into());
        }
        scene_roots.push(gl_nodes.len());
        placed_node.insert(mi, gl_nodes.len());
        gl_nodes.push(Value::Object(o));
        let keeps = if skin.is_some() { " and keeps its skin" } else { "" };
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "GLTF_MESH_PLACED",
            format!("mesh {mi} '{name}' is on no node; written on a new root node at the origin so it is visible{keeps}"),
        );
    }

    // Inverse bind matrices: the absolute bind matrices of the emitted graph
    // (see the skin construction above); markers join the joint list with the
    // same convention, so the rest palette (joint world · IBM) is the identity.
    let gl_skins: Vec<Value> = skins
        .iter()
        .chain(extra_skins.iter())
        .enumerate()
        .map(|(si, (s, ibms))| {
            let ow = owners[*s].map_or(IDENTITY, |o| worlds[o]);
            let mut ibms = ibms.clone();
            let mut joints: Vec<usize> = (0..skels[*s].1.len()).map(|b| bone_base[*s] + b).collect();
            for (i, &(ms, _, w)) in markers.iter().enumerate() {
                if ms == *s {
                    joints.push(marker_base + i);
                    ibms.push(mat4_inverse(&mat4_mul(&ow, &w)).unwrap_or(IDENTITY));
                }
            }
            let flat: Vec<f32> = ibms.iter().flatten().map(|v| *v as f32).collect();
            let acc = bin.floats(&flat, 16, "MAT4", false, None);
            // Canonical skins keep the skeleton's name; variant skins (meshes
            // with their own IBMs for shared joints) are marked as such.
            let name = if si < skins.len() { skels[*s].0.clone() } else { format!("{} (variant)", skels[*s].0) };
            json!({ "name": name, "joints": joints, "inverseBindMatrices": acc })
        })
        .collect();

    // Images: PNG and JPEG are core glTF; anything else has no core place.
    let mut gl_images = Vec::new();
    let mut image_map: Vec<Option<usize>> = Vec::new();
    for k in 0..r.image_count() {
        let Some(img) = r.image(k) else {
            image_map.push(None);
            continue;
        };
        let mime = if img.mime_type.is_empty() { sniff_mime(img.data).unwrap_or_default() } else { img.mime_type.clone() };
        let mut o = json!({ "name": img.name });
        if img.data.is_empty() {
            match &img.uri {
                Some(u) if !u.contains("://") => {
                    o["uri"] = u.clone().into();
                    issue(
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "GLTF_IMAGE_EXTERNAL",
                        format!("image {k} ('{}') has no pixels; written as a reference to '{u}'", img.name),
                    );
                }
                _ => {
                    issue(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "GLTF_IMAGE_EMPTY",
                        format!("image {k} ('{}') has no pixels and no file reference; dropped with its texture uses", img.name),
                    );
                    image_map.push(None);
                    continue;
                }
            }
        } else if mime == "image/png" || mime == "image/jpeg" {
            o["bufferView"] = bin.view(img.data, None).into();
            o["mimeType"] = mime.into();
            // Where the pixels originally came from (provenance only).
            if let Some(u) = &img.uri {
                o["extras"] = json!({ "bonewrite": { "source_uri": u } });
            }
        } else {
            let what = if mime.is_empty() { "unknown type" } else { mime.as_str() };
            issue(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "GLTF_IMAGE_TYPE",
                format!("image {k} ('{}', {what}): core glTF holds PNG and JPEG only; dropped with its texture uses", img.name),
            );
            image_map.push(None);
            continue;
        }
        if let Some(e) = take_object(&mut bag, &format!("gltf:image:{k}:extensions")) {
            o["extensions"] = Value::Object(e);
        }
        gl_images.push(o);
        image_map.push(Some(gl_images.len() - 1));
    }
    let mut gl_samplers: Vec<Value> = Vec::new();
    let mut gl_textures: Vec<Value> = Vec::new();
    let mut texture_info = |t: &RigTextureDesc| -> Option<Value> {
        let image = (*image_map.get(usize::try_from(t.image).ok()?)?)?;
        let mut s = json!({ "wrapS": wrap_gl(t.wrap_u), "wrapT": wrap_gl(t.wrap_v) });
        if let Some(f) = filter_gl(t.mag_filter) {
            s["magFilter"] = f.into();
        }
        if let Some(f) = filter_gl(t.min_filter) {
            s["minFilter"] = f.into();
        }
        let sampler = gl_samplers.iter().position(|x| *x == s).unwrap_or_else(|| {
            gl_samplers.push(s);
            gl_samplers.len() - 1
        });
        let tex = json!({ "sampler": sampler, "source": image });
        let index = gl_textures.iter().position(|x| *x == tex).unwrap_or_else(|| {
            gl_textures.push(tex);
            gl_textures.len() - 1
        });
        let mut info = json!({ "index": index });
        if t.uv_set != 0 {
            info["texCoord"] = t.uv_set.into();
        }
        if t.has_transform != 0 {
            info["extensions"] = json!({ "KHR_texture_transform": { "offset": t.offset, "rotation": t.rotation, "scale": t.scale } });
        }
        Some(info)
    };
    let mut lost_textures = 0usize;
    let mut materials: Vec<Value> = (0..r.material_count())
        .filter_map(|k| r.material(k).map(|m| (k, m)))
        .map(|(k, m)| {
            let mut o = json!({
                "name": m.name,
                "pbrMetallicRoughness": { "baseColorFactor": m.base_color, "metallicFactor": m.metallic, "roughnessFactor": m.roughness },
            });
            // Bag first (older projects kept alpha and emissive there), then
            // the native fields, which win.
            if let Some(props) = take_object(&mut bag, &format!("gltf:material:{k}")) {
                for (pk, pv) in props {
                    if matches!(pk.as_str(), "alphaMode" | "alphaCutoff" | "doubleSided" | "emissiveFactor" | "extensions" | "extras") {
                        o[pk.as_str()] = pv;
                    }
                }
            }
            if let Some(x) = r.material_ext(k) {
                if x.emissive_factor != [0.0; 3] {
                    o["emissiveFactor"] = json!(x.emissive_factor);
                }
                match x.alpha_mode {
                    RIG_ALPHA_MASK => {
                        o["alphaMode"] = "MASK".into();
                        o["alphaCutoff"] = json!(x.alpha_cutoff);
                    }
                    RIG_ALPHA_BLEND => o["alphaMode"] = "BLEND".into(),
                    _ => {}
                }
                if x.double_sided != 0 {
                    o["doubleSided"] = true.into();
                }
            }
            let ext = r.material_ext(k).unwrap_or_default();
            for slot in [RIG_TEX_BASE_COLOR, RIG_TEX_METALLIC_ROUGHNESS, RIG_TEX_NORMAL, RIG_TEX_OCCLUSION, RIG_TEX_EMISSIVE] {
                let Some(t) = r.material_texture(k, slot) else { continue };
                let Some(mut info) = texture_info(&t) else {
                    lost_textures += 1;
                    continue;
                };
                match slot {
                    RIG_TEX_BASE_COLOR => o["pbrMetallicRoughness"]["baseColorTexture"] = info,
                    RIG_TEX_METALLIC_ROUGHNESS => o["pbrMetallicRoughness"]["metallicRoughnessTexture"] = info,
                    RIG_TEX_NORMAL => {
                        if ext.normal_scale != 1.0 {
                            info["scale"] = json!(ext.normal_scale);
                        }
                        o["normalTexture"] = info;
                    }
                    RIG_TEX_OCCLUSION => {
                        if ext.occlusion_strength != 1.0 {
                            info["strength"] = json!(ext.occlusion_strength);
                        }
                        o["occlusionTexture"] = info;
                    }
                    _ => o["emissiveTexture"] = info,
                }
            }
            o
        })
        .collect();
    if lost_textures > 0 {
        issue(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "GLTF_TEXTURES_DROPPED",
            format!("{lost_textures} texture slot(s) dropped because their image could not be written"),
        );
    }
    // Animations: one glTF animation per clip, one sampler per channel
    // (input accessors shared between channels with identical key times).
    // Bone and node values are local TRS, which is exactly what the joint
    // and node transforms written above hold.
    let mut gl_anims: Vec<Value> = Vec::new();
    let mut time_acc: BTreeMap<Vec<u32>, usize> = BTreeMap::new();
    let (mut lost_channels, mut empty_clips) = (0usize, Vec::new());
    for ci in 0..r.animation_count() {
        let Some((name, count)) = r.animation(ci) else {
            continue;
        };
        let (mut samplers, mut channels) = (Vec::new(), Vec::new());
        for k in 0..count {
            let Some(ch) = r.anim_channel(ci, k) else {
                lost_channels += 1;
                continue;
            };
            let path = match ch.path {
                RIG_ANIM_PATH_TRANSLATION => "translation",
                RIG_ANIM_PATH_ROTATION => "rotation",
                RIG_ANIM_PATH_SCALE => "scale",
                _ => "weights",
            };
            let groups = if ch.interpolation == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 };
            let width = if ch.times.is_empty() { 0 } else { ch.values.len() / (ch.times.len() * groups) };
            let targets: Vec<usize> = match ch.target_kind {
                RIG_ANIM_TARGET_BONE => usize::try_from(ch.target)
                    .ok()
                    .zip(usize::try_from(ch.bone).ok())
                    .filter(|&(s, b)| s < skels.len() && b < skels[s].1.len())
                    .map(|(s, b)| bone_base[s] + b)
                    .into_iter()
                    .collect(),
                RIG_ANIM_TARGET_NODE => usize::try_from(ch.target).ok().filter(|&n| n < nodes.len()).into_iter().collect(),
                _ => match usize::try_from(ch.target).ok().filter(|&m| m < mesh_count && mesh_map[m].is_some() && mesh_targets[m] == width) {
                    Some(m) => (0..nodes.len()).filter(|&i| nodes[i].mesh == m as i32).chain(placed_node.get(&m).copied()).collect(),
                    None => Vec::new(),
                },
            };
            if targets.is_empty() || width == 0 {
                lost_channels += 1;
                continue;
            }
            let key: Vec<u32> = ch.times.iter().map(|t| t.to_bits()).collect();
            let input = *time_acc.entry(key).or_insert_with(|| bin.floats(ch.times, 1, "SCALAR", true, None));
            let ty = match ch.path {
                RIG_ANIM_PATH_ROTATION => ("VEC4", 4),
                RIG_ANIM_PATH_WEIGHTS => ("SCALAR", 1),
                _ => ("VEC3", 3),
            };
            let output = bin.floats(ch.values, ty.1, ty.0, false, None);
            let interpolation = match ch.interpolation {
                RIG_INTERP_STEP => "STEP",
                RIG_INTERP_CUBIC_SPLINE => "CUBICSPLINE",
                _ => "LINEAR",
            };
            samplers.push(json!({ "input": input, "output": output, "interpolation": interpolation }));
            let sampler = samplers.len() - 1;
            for node in targets {
                // glTF: a node with a matrix must not be TRS-animated.
                if ch.path != RIG_ANIM_PATH_WEIGHTS
                    && let Some(o) = gl_nodes.get_mut(node).and_then(Value::as_object_mut)
                    && o.remove("matrix").is_some()
                {
                    let local = match node.checked_sub(nodes.len()) {
                        None => nodes[node].local,
                        Some(_) => {
                            let s = bone_base.iter().rposition(|&b| b <= node).unwrap_or(0);
                            skels[s].1[node - bone_base[s]].rest_local
                        }
                    };
                    put_trs(o, &local);
                    issue(
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "GLTF_ANIMATED_MATRIX",
                        format!("glTF node {node} is animated, so its sheared rest matrix is written as TRS (glTF forbids animating a matrix node)"),
                    );
                }
                channels.push(json!({ "sampler": sampler, "target": { "node": node, "path": path } }));
            }
        }
        if channels.is_empty() {
            empty_clips.push(name);
            continue;
        }
        let mut a = json!({ "name": name, "samplers": samplers, "channels": channels });
        if let Some(x) = bag.remove(&format!("gltf:animation:{ci}:extras")) {
            a["extras"] = x;
        }
        if let Some(e) = take_object(&mut bag, &format!("gltf:animation:{ci}:extensions")) {
            a["extensions"] = Value::Object(e);
        }
        gl_anims.push(a);
    }
    if lost_channels > 0 {
        issue(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "GLTF_ANIMATION_CHANNEL_DROPPED",
            format!("{lost_channels} animation channel(s) dropped: their bone, node or mesh is not written, or the morph weight count does not match the mesh"),
        );
    }
    if !empty_clips.is_empty() {
        issue(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "GLTF_ANIMATION_EMPTY",
            format!(
                "{} clip(s) with no writable channel not written (a glTF animation needs at least one channel): {}",
                empty_clips.len(),
                empty_clips.join(", ")
            ),
        );
    }

    let mut scene = json!({ "nodes": scene_roots });
    let mut scene_extras = Map::new();
    if let Some(sc) = take_object(&mut bag, "gltf:scene") {
        if let Some(n) = sc.get("name") {
            scene["name"] = n.clone();
        }
        if let Some(Value::Object(x)) = sc.get("extras") {
            scene_extras = x.clone();
        } else if let Some(x) = sc.get("extras") {
            bag.insert("gltf:scene".into(), json!({ "extras": x }));
        }
    }
    // Root extensions: kept ones, then VRM composed from rig data + bag.
    let mut root_ext = take_object(&mut bag, "gltf:root:extensions").unwrap_or_default();
    let verbatim: Vec<String> = root_ext.keys().filter(|k| !NODE_FREE_ROOT_EXTENSIONS.contains(&k.as_str())).cloned().collect();
    let node_order = bag.remove("gltf:root:node_order");
    let mesh_node: Vec<Option<usize>> = (0..mesh_count)
        .map(|m| mesh_map[m].and_then(|_| (0..nodes.len()).find(|&i| nodes[i].mesh == m as i32).or_else(|| placed_node.get(&m).copied())))
        .collect();
    let lay = Layout { bone_base: &bone_base, mesh_map: &mesh_map, mesh_node: &mesh_node };
    let composed = vrm_export::compose(&mut bag, &mut root_ext, rig.as_ref(), &lay, t);
    for i in composed.issues {
        issue(i.category, i.severity, i.code, i.message);
    }
    let mut rig_extras = None;
    if let Some(rig) = &rig {
        for i in vrm_export::rig_drops(rig, composed.written) {
            issue(i.category, i.severity, i.code, i.message);
        }
        // Constraints (ADR-0056): VRMC_node_constraint on bone nodes, exact copy in scene extras.
        let bone_counts: Vec<usize> = skels.iter().map(|s| s.1.len()).collect();
        let gl = constraints::GlLayout { bone_base: &bone_base, bone_counts: &bone_counts, node_count: nodes.len() };
        let (x, found) = constraints::export(rig, &mut gl_nodes, &gl, constraints::VrmcPolicy::new(t.node_constraints, t.vrm));
        rig_extras = x;
        for i in found {
            issue(i.category, i.severity, i.code, i.message);
        }
    }

    // Symbolic references (ADR-0054) → indices of this output.
    let material_count = materials.len();
    let mut resolve = |m: &Map<String, Value>| -> Result<Value, String> {
        let get = |k: &str| m.get(k).and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok());
        let kind = m.get("$bw").and_then(Value::as_str).unwrap_or_default();
        let found = match kind {
            "node" => get("node").filter(|&h| h < nodes.len()),
            "bone" => get("skeleton").filter(|&s| s < skels.len()).and_then(|s| {
                let id = m.get("id").and_then(Value::as_u64)?;
                skels[s].1.iter().position(|b| u64::from(b.id) == id).map(|b| bone_base[s] + b)
            }),
            "mesh" => get("mesh").and_then(|h| mesh_map.get(h).copied().flatten()).map(|x| x.0),
            "material" => get("material").filter(|&h| h < material_count),
            "image" => get("image").and_then(|h| image_map.get(h).copied().flatten()),
            "texture" => get("image").and_then(|h| image_map.get(h).copied().flatten()).map(|image| {
                let s = m.get("sampler").filter(|s| s.is_object()).cloned().unwrap_or_else(|| json!({ "wrapS": 10497, "wrapT": 10497 }));
                let sampler = gl_samplers.iter().position(|x| *x == s).unwrap_or_else(|| {
                    gl_samplers.push(s);
                    gl_samplers.len() - 1
                });
                let tex = json!({ "sampler": sampler, "source": image });
                gl_textures.iter().position(|x| *x == tex).unwrap_or_else(|| {
                    gl_textures.push(tex);
                    gl_textures.len() - 1
                })
            }),
            other => return Err(format!("unknown reference kind '{other}'")),
        };
        let what = m.get("name").and_then(Value::as_str).map_or_else(String::new, |n| format!(" '{n}'"));
        found.map(Value::from).ok_or_else(|| format!("the {kind}{what} it refers to is not written"))
    };
    let mut res = Resolver::new(&mut resolve);
    for (list, what) in [(&mut gl_nodes, "nodes"), (&mut gl_meshes, "meshes"), (&mut materials, "materials")] {
        for (i, v) in list.iter_mut().enumerate() {
            if !res.run(v, &format!("{what}[{i}]"))
                && let Some(o) = v.as_object_mut()
            {
                o.remove("extensions");
            }
        }
    }
    let keys: Vec<String> = root_ext.keys().cloned().collect();
    for k in keys {
        if let Some(v) = root_ext.get_mut(&k)
            && !res.run(v, &format!("extensions.{k}"))
        {
            root_ext.remove(&k);
        }
    }
    let dropped = std::mem::take(&mut res.dropped);
    drop(res);
    for d in dropped {
        issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "GLTF_EXTENSION_REF_UNRESOLVED", d);
    }
    // Root extensions kept verbatim hold indices of the source node order.
    if let Some(Value::Array(order)) = node_order
        && !verbatim.is_empty()
    {
        let moved = order.iter().enumerate().find_map(|(i, v)| {
            let now = v.as_object().and_then(|m| resolve(m).ok()).and_then(|x| x.as_u64());
            (now != Some(i as u64)).then_some((i, now))
        });
        if let Some((i, now)) = moved {
            let now = now.map_or_else(|| "not written".to_string(), |j| format!("node {j}"));
            issue(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "GLTF_EXTENSION_NODE_INDICES",
                format!(
                    "root extension(s) {} are written as read, but the glTF node order changed (source node {i} is now {now}); node indices inside them may point at the wrong nodes",
                    verbatim.join(", ")
                ),
            );
        }
    }
    let mut asset = json!({ "version": "2.0", "generator": GENERATOR });
    if let Some(c) = bag.get("gltf:asset").and_then(|a| a.get("copyright")).and_then(Value::as_str) {
        asset["copyright"] = c.into();
    }
    // Attribution (license/credit) lives in the source asset's extras; keep it
    // on the exported asset so redistributed files carry the credit.
    if let Some(x) = bag.get("gltf:asset").and_then(|a| a.get("extras")) {
        asset["extras"] = x.clone();
    }
    let mut bw = Map::new();
    if let Some(x) = rig_extras {
        bw.insert("rig".into(), x);
    }
    if !bag.is_empty() {
        issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "GLTF_BAG_IN_EXTRAS",
            format!("{} extension-bag entr(ies) without a native glTF place stored in scene extras.bonewrite", bag.len()),
        );
        bw.insert("extensions".into(), json!(bag));
    }
    if !bw.is_empty() {
        scene_extras.insert("bonewrite".into(), Value::Object(bw));
    }
    if !scene_extras.is_empty() {
        scene["extras"] = Value::Object(scene_extras);
    }

    let mut root = Map::new();
    root.insert("asset".into(), asset);
    root.insert("scene".into(), 0.into());
    root.insert("scenes".into(), json!([scene]));
    let mut put = |k: &str, v: Vec<Value>| {
        if !v.is_empty() {
            root.insert(k.into(), Value::Array(v));
        }
    };
    put("nodes", gl_nodes);
    put("meshes", gl_meshes);
    put("skins", gl_skins);
    put("animations", gl_anims);
    put("materials", materials);
    put("textures", gl_textures);
    put("images", gl_images);
    put("samplers", gl_samplers);
    let Bin { data, views, accessors } = bin;
    put("bufferViews", views);
    put("accessors", accessors);
    if !root_ext.is_empty() {
        root.insert("extensions".into(), Value::Object(root_ext));
    }
    let mut root = Value::Object(root);
    let mut used = std::collections::BTreeSet::new();
    extensions_used(&root, &mut used);
    if !used.is_empty() {
        root["extensionsUsed"] = json!(used);
    }
    if t.vrm {
        vrm_export::validate(&root, &mut issues);
    }
    (Some((root, data)), issues)
}
