//! glTF 2.0 → IR through the host scene API. The mapping is ADR-0012.
//!
//! Untrusted input: every accessor range is checked before the gltf crate's
//! readers touch it, so malformed files produce `RIG_ERR_FORMAT` plus a
//! report entry, never a panic. `guard` stays as the backstop.

use crate::anim::Track;
use crate::b64;
use bw_math::{IDENTITY, Mat4, Trs, mat4_inverse, mat4_mul};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use gltf::accessor::{DataType, Dimensions};
use gltf::material::AlphaMode;
use gltf::mesh::{Mode, Semantic};
use gltf::{Accessor, Document};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

type R<T> = Result<T, i32>;

/// Relative reconstruction error above which a matrix counts as sheared.
const SHEAR_TOL: f64 = 1e-5;
/// Looser for bind matrices, which are f32 IBMs inverted.
const IBM_SHEAR_TOL: f64 = 1e-4;
const MAX_UV_SETS: u32 = 8;
const MAX_COLOR_SETS: u32 = 8;
const MAX_WEIGHT_SETS: u32 = 16;

pub(crate) fn cols_to_mat(c: [[f32; 4]; 4]) -> Mat4 {
    let mut m = [0.0; 16];
    for (i, col) in c.iter().enumerate() {
        for (j, v) in col.iter().enumerate() {
            m[i * 4 + j] = *v as f64;
        }
    }
    m
}

pub(crate) fn rig(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

/// Decompose; `Some(matrix)` when the TRS cannot represent it (shear).
fn decompose(m: &Mat4, tol: f64) -> (Trs, bool) {
    let (trs, err) = Trs::from_mat4(m);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| m[i].abs()).fold(1.0, f64::max);
    (trs, err > tol * mag)
}

/// f32 quaternions are rarely exactly unit length; fix precision noise
/// here and leave real denormalization for the host to report.
fn quat_from_f32(r: [f32; 4]) -> [f64; 4] {
    let q = r.map(|v| v as f64);
    let len = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    if (len - 1.0).abs() < 1e-5 { q.map(|v| v / len) } else { q }
}

fn extras(e: &gltf::json::Extras) -> Option<Value> {
    e.as_ref().and_then(|r| serde_json::from_str(r.get()).ok())
}

/// Extras with the `bonewrite` key split off.
fn split_extras(e: &gltf::json::Extras) -> (Option<Value>, Option<Map<String, Value>>) {
    match extras(e) {
        Some(Value::Object(mut m)) => {
            let bw = match m.remove("bonewrite") {
                Some(Value::Object(b)) => Some(b),
                _ => None,
            };
            ((!m.is_empty()).then_some(Value::Object(m)), bw)
        }
        other => (other, None),
    }
}

fn ext_map(e: Option<&Map<String, Value>>) -> Option<Value> {
    e.filter(|m| !m.is_empty()).map(|m| Value::Object(m.clone()))
}

struct Note {
    category: u32,
    severity: u32,
    message: &'static str,
    count: usize,
}

struct Imp<'a> {
    host: Host<'a>,
    w: SceneWriter<'a>,
    notes: BTreeMap<&'static str, Note>,
    /// Bag entries that hold glTF indices: made symbolic once every node
    /// has its IR handle (node/bone extensions, material extensions).
    deferred: Vec<(String, Value)>,
    /// Scene `extras.bonewrite.rig` (ADR-0056), read once every node is known.
    rig_extras: Option<Value>,
}

impl Imp<'_> {
    fn fail(&mut self, code: &str, msg: impl AsRef<str>) -> i32 {
        self.w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, msg.as_ref());
        RIG_ERR_FORMAT
    }

    /// Count an occurrence; reported once per code at the end.
    fn tally(&mut self, code: &'static str, category: u32, severity: u32, message: &'static str) {
        self.notes.entry(code).or_insert(Note { category, severity, message, count: 0 }).count += 1;
    }

    fn flush(&mut self) {
        for (code, n) in std::mem::take(&mut self.notes) {
            self.w.report(n.category, n.severity, code, &format!("{} (count {})", n.message, n.count));
        }
    }

    fn bag(&mut self, key: String, v: &Value) -> R<()> {
        self.w.set_extension(&key, &v.to_string())
    }
}

/// `extensionsRequired` entries the reader really reads. `gltf-json` accepts
/// only the extensions of its own Cargo features, and the one that exists for
/// `KHR_texture_transform` would move it out of the raw extension map this
/// reader takes the transform from, so the check is done here instead.
/// Anything else a file requires stays a hard error.
const REQUIRED_EXTENSIONS_READ: &[&str] = &["KHR_texture_transform"];

/// `gltf::Gltf::from_slice` with one change: an `extensionsRequired` entry in
/// [`REQUIRED_EXTENSIONS_READ`] is not "Unsupported". Every other validation
/// error, including any other unsupported required extension, is kept.
fn parse(bytes: &[u8]) -> Result<gltf::Gltf, gltf::Error> {
    use gltf::json::validation::{Error as Invalid, Validate};
    let g = gltf::Gltf::from_slice_without_validation(bytes)?;
    let root = g.document.as_json();
    let allowed: Vec<String> =
        root.extensions_required.iter().enumerate().filter(|(_, n)| REQUIRED_EXTENSIONS_READ.contains(&n.as_str())).map(|(i, n)| format!("extensionsRequired[{i}] = \"{n}\"")).collect();
    let mut errors = Vec::new();
    root.validate(root, gltf::json::Path::new, &mut |path, error| {
        let path = path();
        if !(error == Invalid::Unsupported && allowed.iter().any(|a| a == path.as_str())) {
            errors.push((path, error));
        }
    });
    if errors.is_empty() { Ok(g) } else { Err(gltf::Error::Validation(errors)) }
}
// ------------------------------------------------------------------ entry

pub fn import(host: Host<'_>, path: &str, opts: &Value, scene: *mut RigScene) -> R<()> {
    let mut im = Imp { host, w: SceneWriter::new(host, scene), notes: BTreeMap::new(), deferred: Vec::new(), rig_extras: None };
    let bytes = host.read_file(path)?;
    host.checkpoint(0.05, "parsing glTF")?;
    let gltf::Gltf { document: doc, blob } = parse(&bytes).map_err(|e| im.fail("GLTF_PARSE", format!("not a valid glTF 2.0 file: {e}")))?;
    drop(bytes);
    let buffers = im.load_buffers(&doc, blob, path)?;
    check_accessors(&doc, &buffers).map_err(|m| im.fail("GLTF_ACCESSOR", m))?;
    let graph = Graph::new(&doc).map_err(|m| im.fail("GLTF_NODE_GRAPH", m))?;
    host.checkpoint(0.2, "materials and skeletons")?;

    im.w.set_metadata("format", "\"gltf\"")?;
    im.w.set_metadata("source_up_axis", "\"y\"")?;
    im.w.set_metadata("source_unit_scale_meters", "1.0")?;
    im.w.set_metadata("source_right_handed", "true")?;

    im.images(&doc, &buffers, path)?;
    im.materials(&doc)?;
    // ADR-0072: skins that list the same joint node are one skeleton unless the option says no.
    let merge_skeletons = opts.get("merge_skeletons").and_then(Value::as_bool).unwrap_or(true);
    let skels = im.skins(&doc, &buffers, &graph, merge_skeletons)?;
    host.checkpoint(0.4, "meshes")?;

    // Scene choice (spec: the default scene; option `scene` overrides).
    let scene_count = doc.scenes().len();
    let chosen = match opts.get("scene").and_then(Value::as_u64) {
        Some(i) if i as usize >= scene_count => {
            return Err(im.fail("GLTF_SCENE", format!("option scene={i} but the file has {scene_count} scene(s)")));
        }
        Some(i) => doc.scenes().nth(i as usize),
        None => doc.default_scene().or_else(|| doc.scenes().next()),
    };
    let n = graph.parent.len();
    let roots: Vec<usize> = match &chosen {
        Some(s) => s.nodes().map(|n| n.index()).collect(),
        None => (0..n).filter(|&i| graph.parent[i].is_none()).collect(),
    };
    let mut in_scene = vec![false; n];
    let nodes: Vec<gltf::Node> = doc.nodes().collect();
    let mut stack = roots;
    while let Some(i) = stack.pop() {
        if !std::mem::replace(&mut in_scene[i], true) {
            stack.extend(nodes[i].children().map(|c| c.index()));
        }
    }
    let mut is_joint = vec![false; n];
    for s in doc.skins() {
        for j in s.joints() {
            is_joint[j.index()] = true;
        }
    }
    let is_ir = |i: usize| in_scene[i] && (!is_joint[i] || nodes[i].mesh().is_some());
    let skinned = |i: usize| nodes[i].mesh().is_some() && nodes[i].skin().is_some();

    // Meshes in glTF mesh order; one IR mesh per (mesh, skin) use.
    let mut variants: BTreeSet<(usize, Option<usize>)> = BTreeSet::new();
    for i in (0..n).filter(|&i| is_ir(i)) {
        if let Some(m) = nodes[i].mesh() {
            variants.insert((m.index(), if skinned(i) { nodes[i].skin().map(|s| s.index()) } else { None }));
        }
    }
    for m in doc.meshes() {
        if !variants.iter().any(|v| v.0 == m.index()) {
            variants.insert((m.index(), None));
        }
    }
    let meshes: Vec<gltf::Mesh> = doc.meshes().collect();
    let mut mesh_handle = HashMap::new();
    for (k, &(mi, si)) in variants.iter().enumerate() {
        host.checkpoint(0.4 + 0.4 * k as f32 / variants.len() as f32, "meshes")?;
        let h = im.mesh(&meshes[mi], si.map(|s| &skels[s]), &buffers)?;
        mesh_handle.insert((mi, si), h);
    }

    // Nodes: parents first (depth, then glTF order) for stable round trips.
    host.checkpoint(0.85, "nodes")?;
    let mut order: Vec<usize> = (0..n).filter(|&i| is_ir(i)).collect();
    order.sort_by_key(|&i| (graph.depth[i], i));
    let mut ir: Vec<Option<(i32, bool)>> = vec![None; n];
    let mut node_anim = vec![NodeAnim::Skip; n];
    for i in order {
        let node = &nodes[i];
        let reroot = |im: &mut Imp, code: &'static str, msg: &'static str| {
            im.tally(code, RIG_CAT_CONVERTED, RIG_SEV_LOW, msg);
            let (t, sh) = decompose(&graph.world[i], SHEAR_TOL);
            (-1, t, true, sh.then_some(graph.world[i]))
        };
        let (parent, local, world_ok, matrix) = if skinned(i) {
            // glTF ignores a skinned mesh node's transform (skeleton space = world).
            (-1, Trs::IDENTITY, false, None)
        } else if is_joint[i] {
            reroot(&mut im, "GLTF_NODE_UNDER_JOINT", "mesh on a joint node kept as a static root node at its world transform")
        } else {
            match graph.parent[i] {
                Some(p) => match ir[p] {
                    Some((h, true)) => (h, graph.local[i], true, graph.raw[i]),
                    _ if is_joint[p] => reroot(
                        &mut im,
                        "GLTF_NODE_UNDER_JOINT",
                        "node parented to a joint re-rooted at its world transform (IR nodes cannot have bone parents)",
                    ),
                    _ => reroot(&mut im, "GLTF_NODE_REROOTED", "node re-rooted at its world transform (parent is a skinned mesh or outside the scene)"),
                },
                None => (-1, graph.local[i], true, graph.raw[i]),
            }
        };
        let mesh = node.mesh().map_or(-1, |m| {
            let skin = if skinned(i) { node.skin().map(|s| s.index()) } else { None };
            mesh_handle[&(m.index(), skin)]
        });
        let skeleton = if skinned(i) { node.skin().map_or(-1, |s| skels[s.index()].handle) } else { -1 };
        let name = node.name().map_or_else(|| format!("node_{i}"), str::to_string);
        let h = im.w.add_node(&name, parent, rig(&local), mesh, skeleton)?;
        ir[i] = Some((h, world_ok));
        node_anim[i] = if !world_ok {
            NodeAnim::Ignored
        } else if parent < 0 {
            // A root, or re-rooted: IR local = world = parent world * glTF local.
            NodeAnim::Ir { handle: h, pre: graph.parent[i].and_then(|p| non_identity(graph.world[p], 1e-9)) }
        } else {
            NodeAnim::Ir { handle: h, pre: None }
        };
        if let Some(m) = matrix {
            im.tally("GLTF_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared node matrix decomposed to TRS; raw matrix kept in gltf:node:*:matrix");
            im.bag(format!("gltf:node:{h}:matrix"), &json!(m))?;
        }
        let (x, _) = split_extras(node.extras());
        if let Some(x) = x {
            im.bag(format!("gltf:node:{h}:extras"), &x)?;
        }
        if let Some(e) = ext_map(node.extensions()) {
            im.deferred.push((format!("gltf:node:{h}:extensions"), e));
        }
        if node.weights().is_some() {
            im.tally("GLTF_NODE_MORPH_WEIGHTS", RIG_CAT_DROPPED, RIG_SEV_LOW, "per-node morph weight overrides dropped (mesh default weights kept)");
        }
    }
    let skipped = (0..n).filter(|&i| !in_scene[i] && !is_joint[i]).count();
    if skipped > 0 {
        im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "GLTF_SCENE_SKIPPED", &format!("{skipped} node(s) outside the imported scene skipped"));
    }

    // Morph targets per node: the IR mesh it instances and its morph count.
    let morph_of: Vec<Option<(i32, usize)>> = (0..n)
        .map(|i| {
            let m = nodes[i].mesh()?;
            let skin = if skinned(i) && is_ir(i) { nodes[i].skin().map(|s| s.index()) } else { None };
            let h = mesh_handle.get(&(m.index(), skin)).or_else(|| mesh_handle.get(&(m.index(), None)))?;
            Some((*h, m.primitives().map(|p| p.morph_targets().len()).max().unwrap_or(0)))
        })
        .collect();
    host.checkpoint(0.9, "animations")?;
    im.animations(&doc, &buffers, &graph, &skels, &node_anim, &morph_of)?;

    // Symbolic references for extension data that holds glTF indices.
    let mut node_ref: Vec<Option<Value>> = vec![None; n];
    let mut bone_of: Vec<Option<(i32, u32)>> = vec![None; n];
    // Skins that list the same joint are one skeleton (ADR-0072), so a joint
    // has one bone. With `merge_skeletons` off a joint shared by several
    // skins is duplicated and references use its copy in the largest such
    // skin, which for a VRM file is the one that holds the humanoid.
    let mut by_size: Vec<&Skel> = skels.iter().collect();
    by_size.sort_by_key(|sk| std::cmp::Reverse(sk.members.len()));
    let mut skins_of = vec![0usize; n];
    for sk in &skels {
        for &(node, _, _) in &sk.members {
            skins_of[node] += 1;
        }
    }
    let shared_joints = skins_of.iter().filter(|&&c| c > 1).count();
    for sk in by_size {
        for &(node, b, id) in &sk.members {
            if node_ref[node].is_none() {
                let name = nodes[node].name().map_or_else(|| format!("joint_{node}"), str::to_string);
                node_ref[node] = Some(json!({ "$bw": "bone", "skeleton": sk.handle, "id": id, "name": name }));
                bone_of[node] = Some((sk.handle, b));
            }
        }
    }
    for i in 0..n {
        if node_ref[i].is_none()
            && let Some((h, _)) = ir[i]
        {
            node_ref[i] = Some(json!({ "$bw": "node", "node": h }));
        }
    }
    let mesh_node: Vec<Option<usize>> = meshes.iter().map(|m| (0..n).find(|&i| nodes[i].mesh().is_some_and(|x| x.index() == m.index()))).collect();
    let mesh_ir: Vec<Option<i32>> = meshes
        .iter()
        .zip(&mesh_node)
        .map(|(m, at)| at.and_then(|i| morph_of[i]).map(|x| x.0).or_else(|| mesh_handle.get(&(m.index(), None)).copied()))
        .collect();
    let textures: Vec<Option<Value>> = doc.textures().map(|t| Some(texture_ref(&t))).collect();
    let refs = crate::vrm::ImportRefs {
        node: &node_ref,
        bone: &bone_of,
        morph: &morph_of,
        mesh_node: &mesh_node,
        mesh: &mesh_ir,
        texture: &textures,
        images: doc.images().len(),
        materials: doc.materials().len(),
        shared_joints,
        v3: host.version() >= RIG_API_V3,
        api_version: host.version(),
    };
    im.document_level(&doc, chosen.as_ref(), &refs)?;

    // Constraints (ADR-0056): the exact copy in scene extras, then
    // VRMC_node_constraint aim / rotation on bone nodes.
    let names: Vec<String> = (0..n).map(|i| nodes[i].name().unwrap_or_default().to_string()).collect();
    let ir_node: Vec<Option<i32>> = ir.iter().map(|x| x.map(|(h, _)| h)).collect();
    let lk = crate::constraints::Lookup { bone: &bone_of, node: &ir_node, names: &names };
    let mut cons = crate::constraints::Read::default();
    if let Some(x) = im.rig_extras.take() {
        if refs.v3 {
            cons = crate::constraints::import_extras(&x, &lk);
        } else {
            let n = crate::constraints::arr_len(&x);
            im.w.report(
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "GLTF_CONSTRAINTS_DROPPED",
                &format!("the host offers plugin ABI v{}: the {n} constraint(s), opaque record(s) and attribute(s) in scene extras.bonewrite.rig need v3 rig data and are not imported", host.version()),
            );
        }
    }
    let have_extras = cons.present;
    let mut next_id = cons.next_id();
    // Deferred bone-extension key → (skeleton handle, bone index, glTF node).
    let owner_of: BTreeMap<String, (i32, u32, usize)> =
        skels.iter().flat_map(|sk| sk.members.iter().map(move |&(node, b, id)| (format!("gltf:bone:{}:{id}:extensions", sk.handle), (sk.handle, b, node)))).collect();
    let (mut mapped, mut kept_vrmc) = (0usize, 0usize);
    for (key, mut v) in std::mem::take(&mut im.deferred) {
        if refs.v3
            && let Some(&(h, b, node)) = owner_of.get(&key)
            && let Value::Object(e) = &mut v
            && e.contains_key(crate::constraints::VRMC)
        {
            // A joint shared by several skins maps once, on its reference copy;
            // the other copies drop it too when it is mapped.
            match crate::constraints::import_vrmc(e, (h, b), &names[node], &lk, next_id, have_extras) {
                crate::constraints::Vrmc::Mapped(c) => {
                    e.remove(crate::constraints::VRMC);
                    if bone_of[node] == Some((h, b)) {
                        cons.constraints.push(c);
                        next_id += 1;
                        mapped += 1;
                    }
                }
                crate::constraints::Vrmc::Duplicate => {
                    e.remove(crate::constraints::VRMC);
                }
                crate::constraints::Vrmc::Keep => kept_vrmc += usize::from(bone_of[node] == Some((h, b))),
            }
            if e.is_empty() {
                continue;
            }
        }
        if key.ends_with(":extensions") {
            crate::vrm::mark_node_extensions(&mut v);
        } else {
            crate::vrm::mark_textures(&mut v);
        }
        let mut f = |m: &Map<String, Value>| refs.symbolic(m);
        let mut r = crate::vrm::Resolver::new(&mut f);
        let ok = r.run(&mut v, &key);
        for d in std::mem::take(&mut r.dropped) {
            im.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "GLTF_EXTENSION_REF_UNRESOLVED", &d);
        }
        if ok {
            im.bag(key, &v)?;
        }
    }
    for (category, severity, code, msg) in &cons.notes {
        im.w.report(*category, *severity, code, msg);
    }
    if mapped > 0 {
        im.w.report(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "GLTF_VRM_CONSTRAINT_MAPPED",
            &format!("{mapped} VRMC_node_constraint aim/rotation constraint(s) imported as aim / rotation-only copy-transform constraints (VRM aim has no up axis and VRM rotation is relative to the rest pose, so the Bonewrite solver result can differ); the VRM fields are kept in the constraint property '{}' and written back on export", crate::constraints::VRM_PROP),
        );
    }
    if kept_vrmc > 0 {
        im.w.report(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "GLTF_VRM_CONSTRAINT_KEPT",
            &format!("{kept_vrmc} VRMC_node_constraint(s) without an IR constraint kind (roll, or a source outside the imported bones and nodes) kept on their node in the extension bag and written back on export"),
        );
    }
    if let Some(doc) = cons.document() {
        // RIG_ERR_INVALID: some parts rejected (reported by the host); the rest applied.
        match im.w.set_rig_json(&doc.to_string()) {
            Ok(()) | Err(RIG_ERR_INVALID) => {}
            Err(e) => return Err(e),
        }
    }
    im.flush();
    host.progress(1.0, "glTF imported");
    Ok(())
}

// ------------------------------------------------------------------ buffers

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl Imp<'_> {
    fn load_buffers(&mut self, doc: &Document, blob: Option<Vec<u8>>, path: &str) -> R<Vec<Vec<u8>>> {
        let dir = Path::new(path).parent().unwrap_or(Path::new(""));
        let mut out = Vec::new();
        for b in doc.buffers() {
            let i = b.index();
            let data = match b.source() {
                gltf::buffer::Source::Bin => match &blob {
                    Some(d) => d.clone(),
                    None => {
                        return Err(self.fail("GLTF_BUFFER", format!("buffer {i} refers to the GLB BIN chunk, which is missing")));
                    }
                },
                gltf::buffer::Source::Uri(uri) => {
                    if let Some(rest) = uri.strip_prefix("data:") {
                        let Some((_, payload)) = rest.split_once(";base64,") else {
                            return Err(self.fail("GLTF_BUFFER", format!("buffer {i}: data URI is not base64")));
                        };
                        match b64::decode(payload) {
                            Some(d) => d,
                            None => {
                                return Err(self.fail("GLTF_BUFFER", format!("buffer {i}: invalid base64 payload")));
                            }
                        }
                    } else {
                        let Some(rel) = percent_decode(uri).filter(|r| !r.contains("://") && !r.is_empty()) else {
                            return Err(self.fail("GLTF_BUFFER", format!("buffer {i}: unsupported URI '{uri}'")));
                        };
                        let p = dir.join(rel);
                        match self.host.read_file(&p.to_string_lossy()) {
                            Ok(d) => d,
                            Err(rc) => {
                                self.w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "GLTF_BUFFER", &format!("buffer {i}: cannot read '{}' (rc {rc})", p.display()));
                                return Err(rc);
                            }
                        }
                    }
                }
            };
            if data.len() < b.length() {
                return Err(self.fail("GLTF_BUFFER", format!("buffer {i}: {} bytes available, {} declared", data.len(), b.length())));
            }
            out.push(data);
        }
        Ok(out)
    }
}

fn view_ok(v: &gltf::buffer::View, buffers: &[Vec<u8>]) -> bool {
    let len = buffers.get(v.buffer().index()).map_or(0, Vec::len);
    v.offset().checked_add(v.length()).is_some_and(|e| e <= len)
}

/// `offset + stride*(count-1) + size <= view length`, overflow-safe.
fn span_ok(v: &gltf::buffer::View, offset: usize, count: usize, size: usize) -> bool {
    let stride = v.stride().unwrap_or(size);
    stride >= size && (count - 1).checked_mul(stride).and_then(|x| x.checked_add(size)).and_then(|x| x.checked_add(offset)).is_some_and(|e| e <= v.length())
}

fn index_size(t: gltf::accessor::sparse::IndexType) -> usize {
    match t {
        gltf::accessor::sparse::IndexType::U8 => 1,
        gltf::accessor::sparse::IndexType::U16 => 2,
        gltf::accessor::sparse::IndexType::U32 => 4,
    }
}

fn check_accessors(doc: &Document, buffers: &[Vec<u8>]) -> Result<(), String> {
    for a in doc.accessors() {
        let (i, count, size) = (a.index(), a.count(), a.size());
        if count == 0 {
            return Err(format!("accessor {i}: count is 0"));
        }
        if let Some(v) = a.view()
            && !(view_ok(&v, buffers) && span_ok(&v, a.offset(), count, size))
        {
            return Err(format!("accessor {i}: {count} element(s) of {size} bytes exceed buffer view {}", v.index()));
        }
        if let Some(s) = a.sparse() {
            let n = s.count();
            if n == 0 || n > count {
                return Err(format!("accessor {i}: sparse count {n} invalid for {count} elements"));
            }
            let (iv, ix) = (s.indices().view(), index_size(s.indices().index_type()));
            let vv = s.values().view();
            if !(view_ok(&iv, buffers) && span_ok(&iv, s.indices().offset(), n, ix) && view_ok(&vv, buffers) && span_ok(&vv, s.values().offset(), n, size)) {
                return Err(format!("accessor {i}: sparse data out of range"));
            }
            let data = &buffers[iv.buffer().index()][iv.offset()..iv.offset() + iv.length()];
            let stride = iv.stride().unwrap_or(ix);
            for k in 0..n {
                let at = s.indices().offset() + k * stride;
                let b = &data[at..at + ix];
                let idx = match ix {
                    1 => b[0] as usize,
                    2 => u16::from_le_bytes([b[0], b[1]]) as usize,
                    _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize,
                };
                if idx >= count {
                    return Err(format!("accessor {i}: sparse index {idx} >= count {count}"));
                }
            }
        }
    }
    Ok(())
}

fn expect(a: &Accessor, what: &str, types: &[DataType], dims: &[Dimensions]) -> Result<(), String> {
    if types.contains(&a.data_type()) && dims.contains(&a.dimensions()) {
        Ok(())
    } else {
        Err(format!("{what}: accessor {} is {:?} {:?}, expected one of {types:?} × {dims:?}", a.index(), a.data_type(), a.dimensions()))
    }
}

// ------------------------------------------------------------------ node graph

struct Graph {
    parent: Vec<Option<usize>>,
    /// Local TRS (decomposed when the node stores a matrix).
    local: Vec<Trs>,
    /// Raw local matrix when it carries shear.
    raw: Vec<Option<Mat4>>,
    world: Vec<Mat4>,
    depth: Vec<usize>,
}

impl Graph {
    fn new(doc: &Document) -> Result<Self, String> {
        let n = doc.nodes().len();
        let mut parent = vec![None; n];
        let (mut local, mut local_m, mut raw) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for node in doc.nodes() {
            let i = node.index();
            for c in node.children() {
                if c.index() == i {
                    return Err(format!("node {i} lists itself as a child"));
                }
                if parent[c.index()].replace(i).is_some() {
                    return Err(format!("node {} has more than one parent", c.index()));
                }
            }
            let (t, m, r) = match node.transform() {
                gltf::scene::Transform::Matrix { matrix } => {
                    let m = cols_to_mat(matrix);
                    let (t, sheared) = decompose(&m, SHEAR_TOL);
                    (t, m, sheared.then_some(m))
                }
                gltf::scene::Transform::Decomposed { translation, rotation, scale } => {
                    let t = Trs { t: translation.map(|v| v as f64), r: quat_from_f32(rotation), s: scale.map(|v| v as f64) };
                    (t, t.to_mat4(), None)
                }
            };
            if !m.iter().all(|v| v.is_finite()) {
                return Err(format!("node {i}: transform is not finite"));
            }
            local.push(t);
            local_m.push(m);
            raw.push(r);
        }
        let mut depth = vec![0usize; n];
        for (i, d) in depth.iter_mut().enumerate() {
            let mut p = parent[i];
            while let Some(q) = p {
                *d += 1;
                if *d > n {
                    return Err(format!("node {i} is part of a cycle"));
                }
                p = parent[q];
            }
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| depth[i]);
        let mut world = vec![IDENTITY; n];
        for i in order {
            world[i] = match parent[i] {
                Some(p) => mat4_mul(&world[p], &local_m[i]),
                None => local_m[i],
            };
        }
        Ok(Self { parent, local, raw, world, depth })
    }
}

// ------------------------------------------------------------------ materials

/// (encoded bytes, media type, source file relative to the document).
type ImageBytes = (Vec<u8>, String, Option<String>);

/// Encoded bytes of one glTF image, or why they are unavailable.
fn image_bytes(img: &gltf::Image, buffers: &[Vec<u8>], dir: &Path, host: Host<'_>) -> Result<ImageBytes, String> {
    match img.source() {
        gltf::image::Source::View { view, mime_type } => {
            if !view_ok(&view, buffers) {
                return Err(format!("bufferView {} is out of range", view.index()));
            }
            let b = &buffers[view.buffer().index()];
            Ok((b[view.offset()..view.offset() + view.length()].to_vec(), mime_type.to_string(), None))
        }
        gltf::image::Source::Uri { uri, mime_type } => {
            let mime = mime_type.unwrap_or_default().to_string();
            if let Some(rest) = uri.strip_prefix("data:") {
                let (head, payload) = rest.split_once(";base64,").ok_or("data URI is not base64")?;
                let data = b64::decode(payload).ok_or("invalid base64 payload")?;
                Ok((data, if mime.is_empty() { head.to_string() } else { mime }, None))
            } else {
                let rel = percent_decode(uri).filter(|r| !r.contains("://") && !r.is_empty()).ok_or_else(|| format!("unsupported URI '{uri}'"))?;
                let p = dir.join(&rel);
                match host.read_file(&p.to_string_lossy()) {
                    Ok(d) => Ok((d, mime, Some(rel))),
                    Err(rc) => Err(format!("cannot read '{}' (rc {rc})", p.display())),
                }
            }
        }
    }
}

fn wrap_code(w: gltf::texture::WrappingMode) -> u32 {
    use gltf::texture::WrappingMode as W;
    match w {
        W::Repeat => RIG_WRAP_REPEAT,
        W::ClampToEdge => RIG_WRAP_CLAMP_TO_EDGE,
        W::MirroredRepeat => RIG_WRAP_MIRRORED_REPEAT,
    }
}

fn mag_code(f: Option<gltf::texture::MagFilter>) -> u32 {
    use gltf::texture::MagFilter as M;
    match f {
        None => RIG_FILTER_UNSET,
        Some(M::Nearest) => RIG_FILTER_NEAREST,
        Some(M::Linear) => RIG_FILTER_LINEAR,
    }
}

fn min_code(f: Option<gltf::texture::MinFilter>) -> u32 {
    use gltf::texture::MinFilter as M;
    match f {
        None => RIG_FILTER_UNSET,
        Some(M::Nearest) => RIG_FILTER_NEAREST,
        Some(M::Linear) => RIG_FILTER_LINEAR,
        Some(M::NearestMipmapNearest) => RIG_FILTER_NEAREST_MIPMAP_NEAREST,
        Some(M::LinearMipmapNearest) => RIG_FILTER_LINEAR_MIPMAP_NEAREST,
        Some(M::NearestMipmapLinear) => RIG_FILTER_NEAREST_MIPMAP_LINEAR,
        Some(M::LinearMipmapLinear) => RIG_FILTER_LINEAR_MIPMAP_LINEAR,
    }
}

/// Symbolic reference of a glTF texture: its image handle plus the sampler
/// in the writer's own form, so the writer can rebuild the texture.
fn texture_ref(t: &gltf::Texture) -> Value {
    use crate::write::{filter_gl, wrap_gl};
    let s = t.sampler();
    let mut sj = json!({ "wrapS": wrap_gl(wrap_code(s.wrap_s())), "wrapT": wrap_gl(wrap_code(s.wrap_t())) });
    if let Some(f) = filter_gl(mag_code(s.mag_filter())) {
        sj["magFilter"] = f.into();
    }
    if let Some(f) = filter_gl(min_code(s.min_filter())) {
        sj["minFilter"] = f.into();
    }
    json!({ "$bw": "texture", "image": t.source().index(), "sampler": sj })
}

/// glTF texture reference fields shared by every slot type.
struct TexUse<'a> {
    texture: gltf::Texture<'a>,
    tex_coord: u32,
    transform: Option<&'a Value>,
}

/// KHR_texture_transform as (offset, rotation, scale, texCoord override).
type TexTransform = ([f32; 2], f32, [f32; 2], Option<u32>);

fn texture_transform(v: &Value) -> Option<TexTransform> {
    let pair = |k: &str, d: [f32; 2]| -> Option<[f32; 2]> {
        match v.get(k) {
            None => Some(d),
            Some(a) => {
                let a = a.as_array().filter(|a| a.len() == 2)?;
                Some([a[0].as_f64()? as f32, a[1].as_f64()? as f32])
            }
        }
    };
    let rot = match v.get("rotation") {
        None => 0.0,
        Some(r) => r.as_f64()? as f32,
    };
    let tc = match v.get("texCoord") {
        None => None,
        Some(t) => Some(u32::try_from(t.as_u64()?).ok()?),
    };
    Some((pair("offset", [0.0, 0.0])?, rot, pair("scale", [1.0, 1.0])?, tc))
}

impl Imp<'_> {
    /// Every glTF image becomes one IR image in document order, so image
    /// handles equal glTF image indices. Unreadable images are kept with
    /// empty data and reported, so texture references stay valid.
    fn images(&mut self, doc: &Document, buffers: &[Vec<u8>], path: &str) -> R<()> {
        let dir = Path::new(path).parent().unwrap_or(Path::new(""));
        for img in doc.images() {
            let i = img.index();
            let name = img.name().map_or_else(|| format!("image_{i}"), str::to_string);
            let (data, mime, uri) = match image_bytes(&img, buffers, dir, self.host) {
                Ok((d, m, None)) => {
                    // A Bonewrite export records the original file of embedded pixels.
                    let (_, bw) = split_extras(img.extras());
                    let src = bw.and_then(|b| b.get("source_uri").and_then(Value::as_str).map(str::to_string));
                    (d, m, src)
                }
                Ok(v) => v,
                Err(why) => {
                    self.w.report(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "GLTF_IMAGE_MISSING", &format!("image {i} ('{name}'): {why}; kept without pixels"));
                    let uri = match img.source() {
                        gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => Some(uri.to_string()),
                        _ => None,
                    };
                    (Vec::new(), String::new(), uri)
                }
            };
            let h = self.w.add_image(&ImageInfo { name, mime_type: mime, data: &data, uri })?;
            debug_assert_eq!(h as usize, i);
            if let Some(e) = ext_map(img.extensions()) {
                self.bag(format!("gltf:image:{h}:extensions"), &e)?;
            }
        }
        Ok(())
    }

    fn set_texture(&mut self, material: i32, slot: u32, t: TexUse<'_>) -> R<bool> {
        let tex = &t.texture;
        let s = tex.sampler();
        let mut d = RigTextureDesc {
            uv_set: t.tex_coord,
            wrap_u: wrap_code(s.wrap_s()),
            wrap_v: wrap_code(s.wrap_t()),
            mag_filter: mag_code(s.mag_filter()),
            min_filter: min_code(s.min_filter()),
            ..RigTextureDesc::new(tex.source().index() as i32)
        };
        if let Some(v) = t.transform {
            match texture_transform(v) {
                Some((offset, rotation, scale, tc)) => {
                    d.has_transform = 1;
                    d.offset = offset;
                    d.rotation = rotation;
                    d.scale = scale;
                    if let Some(tc) = tc {
                        d.uv_set = tc;
                    }
                }
                None => self.tally("GLTF_TEXTURE_TRANSFORM_INVALID", RIG_CAT_DROPPED, RIG_SEV_LOW, "malformed KHR_texture_transform ignored"),
            }
        }
        if d.uv_set >= MAX_UV_SETS {
            self.tally("GLTF_TEXTURE_UV_SET", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture reference on a UV set beyond 8 dropped");
            return Ok(false);
        }
        match self.w.set_material_texture(material, slot, &d) {
            Ok(()) => Ok(true),
            Err(RIG_ERR_INVALID) => {
                self.tally("GLTF_TEXTURE_INVALID", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "texture reference with non-finite transform or bad sampler dropped");
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn materials(&mut self, doc: &Document) -> R<()> {
        for m in doc.materials() {
            let i = m.index().unwrap_or(0);
            let pbr = m.pbr_metallic_roughness();
            let name = m.name().map_or_else(|| format!("material_{i}"), str::to_string);
            let h = self.w.add_material(&name, pbr.base_color_factor(), pbr.metallic_factor(), pbr.roughness_factor())?;
            let tt = "KHR_texture_transform";
            if let Some(t) = pbr.base_color_texture() {
                self.set_texture(h, RIG_TEX_BASE_COLOR, TexUse { texture: t.texture(), tex_coord: t.tex_coord(), transform: t.extension_value(tt) })?;
            }
            if let Some(t) = pbr.metallic_roughness_texture() {
                self.set_texture(h, RIG_TEX_METALLIC_ROUGHNESS, TexUse { texture: t.texture(), tex_coord: t.tex_coord(), transform: t.extension_value(tt) })?;
            }
            if let Some(t) = m.normal_texture() {
                self.set_texture(h, RIG_TEX_NORMAL, TexUse { texture: t.texture(), tex_coord: t.tex_coord(), transform: t.extension_value(tt) })?;
            }
            if let Some(t) = m.occlusion_texture() {
                self.set_texture(h, RIG_TEX_OCCLUSION, TexUse { texture: t.texture(), tex_coord: t.tex_coord(), transform: t.extension_value(tt) })?;
            }
            if let Some(t) = m.emissive_texture() {
                self.set_texture(h, RIG_TEX_EMISSIVE, TexUse { texture: t.texture(), tex_coord: t.tex_coord(), transform: t.extension_value(tt) })?;
            }
            let ext = RigMaterialExt {
                emissive_factor: m.emissive_factor(),
                normal_scale: m.normal_texture().map_or(1.0, |t| t.scale()),
                occlusion_strength: m.occlusion_texture().map_or(1.0, |t| t.strength()),
                alpha_mode: match m.alpha_mode() {
                    AlphaMode::Opaque => RIG_ALPHA_OPAQUE,
                    AlphaMode::Mask => RIG_ALPHA_MASK,
                    AlphaMode::Blend => RIG_ALPHA_BLEND,
                },
                alpha_cutoff: m.alpha_cutoff().unwrap_or(0.5),
                double_sided: u32::from(m.double_sided()),
            };
            if self.w.set_material_ext(h, &ext) == Err(RIG_ERR_INVALID) {
                self.tally(
                    "GLTF_MATERIAL_NON_FINITE",
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "non-finite emissive, alpha cutoff, normal scale or occlusion strength reset to the glTF defaults",
                );
            }
            let mut props = Map::new();
            if let Some(e) = ext_map(m.extensions()) {
                props.insert("extensions".into(), e);
            }
            if let Some(x) = extras(m.extras()) {
                props.insert("extras".into(), x);
            }
            if !props.is_empty() {
                self.deferred.push((format!("gltf:material:{h}"), Value::Object(props)));
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ skins → skeletons

struct Skel {
    handle: i32,
    /// skin joint position → bone index
    remap: Vec<u32>,
    /// in bone order
    ibms: Vec<[f64; 16]>,
    /// Per joint, how its node animation maps onto the bone.
    joints: Vec<JointAnim>,
    /// (glTF node, bone index, bone id) in bone order.
    members: Vec<(usize, u32, u32)>,
}

/// How a joint node's glTF animation maps to its IR bone.
struct JointAnim {
    node: usize,
    bone: u32,
    /// `Some(pre)`: bone local = pre * node local (baked); `None`: equal.
    pre: Option<Mat4>,
    /// The parent joint's node: ancestors below it are folded into `pre`.
    stop: Option<usize>,
}

/// How a glTF node's TRS animation maps to its IR node.
#[derive(Clone, Copy)]
pub(crate) enum NodeAnim {
    /// Not imported (outside the scene, or a pure joint).
    Skip,
    /// A skinned mesh node: glTF ignores its transform.
    Ignored,
    Ir {
        handle: i32,
        pre: Option<Mat4>,
    },
}

/// `None` when `m` is the identity within `tol`.
fn non_identity(m: Mat4, tol: f64) -> Option<Mat4> {
    (bw_math::mat4_max_abs_diff(&m, &IDENTITY) > tol).then_some(m)
}

/// One glTF skin as read: its joint nodes, the inverse bind matrices as
/// canonicalised for the IR, and the file's own IBMs (used to derive the
/// skeleton's bind pose, which lives in scene space).
struct SkinIn {
    index: usize,
    joints: Vec<usize>,
    ibms: Vec<Mat4>,
    file: Vec<Mat4>,
}

/// Groups of skin indices that list at least one common joint node, each
/// group ascending, groups ordered by their first skin. With `merge` off
/// every skin is its own group (the pre-ADR-0072 behaviour).
fn skin_groups(ins: &[SkinIn], merge: bool) -> Vec<Vec<usize>> {
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    let mut parent: Vec<usize> = (0..ins.len()).collect();
    if merge {
        let mut owner: HashMap<usize, usize> = HashMap::new();
        for (k, s) in ins.iter().enumerate() {
            for &j in &s.joints {
                match owner.get(&j) {
                    Some(&o) => {
                        let (a, b) = (find(&mut parent, o), find(&mut parent, k));
                        if a != b {
                            parent[a.max(b)] = a.min(b);
                        }
                    }
                    None => {
                        owner.insert(j, k);
                    }
                }
            }
        }
    }
    let mut by_root: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for k in 0..ins.len() {
        let r = find(&mut parent, k);
        by_root.entry(r).or_default().push(k);
    }
    let mut groups: Vec<Vec<usize>> = by_root.into_values().collect();
    groups.sort_by_key(|g| g[0]);
    groups
}

impl Imp<'_> {
    /// Skins → skeletons. Skins that list the same joint node are one
    /// skeleton (ADR-0072; a node is the identity of its joint) unless
    /// `merge` is off. Each skin keeps its own inverse bind matrices.
    fn skins(&mut self, doc: &Document, buffers: &[Vec<u8>], g: &Graph, merge: bool) -> R<Vec<Skel>> {
        let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
        let nodes: Vec<gltf::Node> = doc.nodes().collect();
        let docs: Vec<gltf::Skin> = doc.skins().collect();
        let mut ins: Vec<SkinIn> = Vec::with_capacity(docs.len());
        for skin in &docs {
            let si = skin.index();
            let joints: Vec<usize> = skin.joints().map(|n| n.index()).collect();
            let n = joints.len();
            if n == 0 {
                return Err(self.fail("GLTF_SKIN", format!("skin {si} has no joints")));
            }
            let mut seen: BTreeSet<usize> = BTreeSet::new();
            for &j in &joints {
                if !seen.insert(j) {
                    return Err(self.fail("GLTF_SKIN", format!("skin {si} lists node {j} twice")));
                }
            }
            let mut ibms: Vec<Mat4> = match skin.inverse_bind_matrices() {
                Some(acc) => {
                    expect(&acc, "inverseBindMatrices", &[DataType::F32], &[Dimensions::Mat4]).map_err(|m| self.fail("GLTF_ACCESSOR_TYPE", m))?;
                    if acc.count() < n {
                        return Err(self.fail("GLTF_SKIN", format!("skin {si}: {} inverse bind matrices for {n} joints", acc.count())));
                    }
                    match skin.reader(get).read_inverse_bind_matrices() {
                        Some(it) => it.take(n).map(cols_to_mat).collect(),
                        None => {
                            return Err(self.fail("GLTF_ACCESSOR", format!("skin {si}: inverse bind matrices have no data")));
                        }
                    }
                }
                None => joints.iter().map(|&j| mat4_inverse(&g.world[j]).unwrap_or(IDENTITY)).collect(),
            };
            // The IR's inverse bind matrices are the absolute inverses of each
            // joint's bind-chain world (ibm = inv(bind_world), rest palette =
            // identity), which is exactly the form glTF stores for canonical
            // files: the file's own IBMs pass through bit-exact. A skin without
            // IBMs falls back to inv(node graph world), the same absolute form.
            let file_ibms = ibms.clone();
            if ibms.iter().flatten().any(|v| !v.is_finite()) {
                return Err(self.fail("GLTF_SKIN", format!("skin {si}: non-finite inverse bind matrix")));
            }
            ins.push(SkinIn { index: si, joints, ibms, file: file_ibms });
        }

        let groups = skin_groups(&ins, merge);
        let mut out: Vec<Option<Skel>> = (0..ins.len()).map(|_| None).collect();
        // (skeletons built from several skins, skins merged, joints unified, joints whose IBMs differ between skins)
        let (mut merged_skeletons, mut merged_skins, mut unified, mut ibm_differs) = (0usize, 0usize, 0usize, 0usize);
        for group in groups {
            let mut members_in: Vec<&SkinIn> = group.iter().map(|&k| &ins[k]).collect();
            // Largest skin first (ties: lowest index): it names the skeleton
            // and, for a VRM file, is the one that holds the humanoid.
            members_in.sort_by_key(|s| (std::cmp::Reverse(s.joints.len()), s.index));
            // The union of the joints in first-seen order, and the first skin
            // that lists each one (its IBM is the skeleton's bind pose there).
            let mut joints: Vec<usize> = Vec::new();
            let mut pos_of: HashMap<usize, usize> = HashMap::new();
            // `primary` holds the file's IBMs: the skeleton's bind pose is the
            // joint's scene-space world at bind time, which is the inverse of
            // the file's (absolute) IBM. `norm_primary` holds the canonicalised
            // IBMs, which is what a skin that does not list a joint falls back to.
            let mut primary: Vec<Mat4> = Vec::new();
            let mut norm_primary: Vec<Mat4> = Vec::new();
            let mut listed = 0usize;
            for s in &members_in {
                listed += s.joints.len();
                for (p, &j) in s.joints.iter().enumerate() {
                    match pos_of.get(&j) {
                        Some(&u) => ibm_differs += usize::from(bw_math::mat4_max_abs_diff(&norm_primary[u], &s.ibms[p]) > 1e-6),
                        None => {
                            pos_of.insert(j, joints.len());
                            joints.push(j);
                            primary.push(s.file[p]);
                            norm_primary.push(s.ibms[p]);
                        }
                    }
                }
            }
            let n = joints.len();
            if members_in.len() > 1 {
                merged_skeletons += 1;
                merged_skins += members_in.len();
                unified += listed - n;
            }

            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by_key(|&p| (g.depth[joints[p]], p));
            let mut remap = vec![0u32; n];
            for (b, &p) in order.iter().enumerate() {
                remap[p] = b as u32;
            }
            let parent_joint = |p: usize| {
                let mut q = g.parent[joints[p]];
                while let Some(node) = q {
                    if let Some(&pj) = pos_of.get(&node) {
                        return Some(pj);
                    }
                    q = g.parent[node];
                }
                None
            };

            let extras: Vec<SplitExtras> = joints.iter().map(|&j| split_extras(nodes[j].extras())).collect();
            // Tail markers ("{name}_end", deform:false leaf joints) are an
            // export-only hint for readers that infer leaf lengths from the
            // node graph; fold them away so a skeleton round-trips to exactly
            // the exported bones (a parent's length comes from its extras).
            let mut has_child = vec![false; n];
            for &q in &order {
                if let Some(pj) = parent_joint(q) {
                    has_child[pj] = true;
                }
            }
            let is_marker = |p: usize| {
                !has_child[p]
                    && nodes[joints[p]].name().is_some_and(|nm| nm.ends_with("_end"))
                    && extras[p].1.as_ref().and_then(|b| b.get("deform")).and_then(Value::as_bool) == Some(false)
            };
            order.retain(|&p| !is_marker(p));
            let nbones = order.len();
            remap = vec![u32::MAX; n];
            for (b, &p) in order.iter().enumerate() {
                remap[p] = b as u32;
            }
            let bw_ids: Vec<Option<u32>> =
                extras.iter().map(|(_, b)| b.as_ref().and_then(|b| b.get("id")).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok())).collect();
            let unique: BTreeSet<u32> = bw_ids.iter().flatten().copied().collect();
            let use_bw_ids = bw_ids.iter().all(Option::is_some) && unique.len() == n;
            let id_of = |p: usize| {
                if use_bw_ids { bw_ids[p].unwrap_or(0) } else { joints[p] as u32 }
            };

            let mut bind_world = Vec::with_capacity(n);
            for p in 0..n {
                bind_world.push(match mat4_inverse(&primary[p]) {
                    Some(m) => m,
                    None => {
                        self.tally("GLTF_IBM_SINGULAR", RIG_CAT_APPROXIMATED, RIG_SEV_HIGH, "singular inverse bind matrix; bind pose taken from the rest pose");
                        g.world[joints[p]]
                    }
                });
            }

            struct B {
                p: usize,
                parent: i32,
                rest: Trs,
                bind: Trs,
                rest_raw: Option<Mat4>,
            }
            let si = members_in[0].index;
            let mut bones: Vec<B> = Vec::with_capacity(n);
            for &p in &order {
                let node = joints[p];
                let pj = parent_joint(p);
                let (rest, rest_raw) = match pj {
                    Some(pj) if g.parent[node] == Some(joints[pj]) && g.raw[node].is_none() => (g.local[node], None),
                    Some(pj) if g.parent[node] == Some(joints[pj]) => (g.local[node], g.raw[node]),
                    Some(pj) => {
                        let Some(inv) = mat4_inverse(&g.world[joints[pj]]) else {
                            return Err(self.fail("GLTF_SKIN", format!("skin {si}: joint node {} has a singular world transform", joints[pj])));
                        };
                        let m = mat4_mul(&inv, &g.world[node]);
                        let (t, sh) = decompose(&m, SHEAR_TOL);
                        (t, sh.then_some(m))
                    }
                    None => {
                        let (t, sh) = decompose(&g.world[node], SHEAR_TOL);
                        (t, sh.then_some(g.world[node]))
                    }
                };
                let bind_m = match pj {
                    Some(pj) => match mat4_inverse(&bind_world[pj]) {
                        Some(inv) => mat4_mul(&inv, &bind_world[p]),
                        None => bind_world[p],
                    },
                    None => bind_world[p],
                };
                let (bind, bsh) = decompose(&bind_m, IBM_SHEAR_TOL);
                if bsh {
                    self.tally(
                        "GLTF_BIND_SHEAR",
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "bind pose derived from the IBMs has shear; decomposed to TRS (IBMs kept exactly)",
                    );
                }
                bones.push(B { p, parent: pj.map_or(-1, |q| remap[q] as i32), rest, bind, rest_raw });
            }
            let mut joint_anim = Vec::with_capacity(n);
            for &p in &order {
                let node = joints[p];
                let pj = parent_joint(p);
                let pre = match (pj, g.parent[node]) {
                    (Some(pj), Some(par)) if par == joints[pj] => None,
                    (Some(pj), Some(par)) => mat4_inverse(&g.world[joints[pj]]).and_then(|inv| non_identity(mat4_mul(&inv, &g.world[par]), 1e-9)),
                    (None, Some(par)) => non_identity(g.world[par], 1e-9),
                    _ => None,
                };
                joint_anim.push(JointAnim { node, bone: remap[p], pre, stop: pj.map(|q| joints[q]) });
            }

            // Lengths: Bonewrite extras, else first child distance, else parent's, else 0.1.
            let mut len: Vec<Option<f64>> = bones
                .iter()
                .map(|b| extras[b.p].1.as_ref().and_then(|x| x.get("length")).and_then(Value::as_f64).filter(|l| l.is_finite() && *l >= 0.0))
                .collect();
            let mut derived = false;
            for (b, l) in len.iter_mut().enumerate() {
                if l.is_none() {
                    *l = bones.iter().find(|c| c.parent == b as i32).map(|c| bw_math::length(c.rest.t)).filter(|l| *l > 1e-9);
                    derived |= l.is_some();
                }
            }
            for b in 0..bones.len() {
                if len[b].is_none() {
                    derived = true;
                    len[b] = Some(if bones[b].parent >= 0 { len[bones[b].parent as usize].unwrap_or(0.1) } else { 0.1 });
                }
            }
            if derived {
                self.tally("BONE_LENGTH_DERIVED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "glTF has no bone lengths; derived from child joint distances");
            }

            let name = docs[si].name().map_or_else(|| format!("skin_{si}"), str::to_string);
            let handle = self.w.add_skeleton(&name)?;
            let mut members = Vec::with_capacity(n);
            for (b, bone) in bones.iter().enumerate() {
                let node = joints[bone.p];
                let bw = extras[bone.p].1.as_ref();
                let field = |k: &str| bw.and_then(|x| x.get(k));
                let id = id_of(bone.p);
                let bname = nodes[node].name().map_or_else(|| format!("joint_{node}"), str::to_string);
                self.w.add_bone(
                    handle,
                    &BoneArgs {
                        id,
                        parent_index: bone.parent,
                        name: &bname,
                        rest_local: rig(&bone.rest),
                        bind_local: rig(&bone.bind),
                        length: len[b].unwrap_or(0.1),
                        roll: field("roll").and_then(Value::as_f64).filter(|r| r.is_finite()).unwrap_or(0.0),
                        deform: field("deform").and_then(Value::as_bool).unwrap_or(true),
                        role: field("role").and_then(Value::as_u64).and_then(|r| u32::try_from(r).ok()).unwrap_or(0),
                    },
                )?;
                if let Some(m) = bone.rest_raw {
                    self.tally(
                        "GLTF_SHEAR",
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "sheared joint transform decomposed to TRS; raw matrix kept in gltf:bone:*:matrix",
                    );
                    self.bag(format!("gltf:bone:{handle}:{id}:matrix"), &json!(m))?;
                }
                if let Some(x) = &extras[bone.p].0 {
                    self.bag(format!("gltf:bone:{handle}:{id}:extras"), x)?;
                }
                if let Some(e) = ext_map(nodes[node].extensions()) {
                    self.deferred.push((format!("gltf:bone:{handle}:{id}:extensions"), e));
                }
                members.push((node, b as u32, id));
            }
            // Skin-level data the IR has no field for is kept, not lost. A
            // skeleton built from several skins keeps each skin's own under
            // `gltf:skin:<skeleton>:<skin>:...`.
            for s in &members_in {
                let skin = &docs[s.index];
                let prefix = if members_in.len() > 1 { format!("gltf:skin:{handle}:{}", s.index) } else { format!("gltf:skin:{handle}") };
                if let Some(x) = self::extras(skin.extras()) {
                    self.bag(format!("{prefix}:extras"), &x)?;
                }
                if let Some(e) = ext_map(skin.extensions()) {
                    self.bag(format!("{prefix}:extensions"), &e)?;
                }
                if let Some(root) = skin.skeleton() {
                    self.bag(format!("{prefix}:skeleton"), &json!({ "node": root.index(), "name": root.name() }))?;
                }
            }
            // Every skin keeps its own inverse bind matrices, in bone order.
            // A joint the skin does not list gets the skeleton's bind pose.
            let mut joint_anim = Some(joint_anim);
            let mut members = Some(members);
            for (m, s) in members_in.iter().enumerate() {
                let own: HashMap<usize, usize> = s.joints.iter().enumerate().map(|(p, &j)| (j, p)).collect();
                // One IBM per skeleton bone; folded tail markers contribute none.
                let mut sorted = vec![IDENTITY; nbones];
                let mut skin_remap = vec![0u32; s.joints.len()];
                for p in 0..n {
                    if remap[p] != u32::MAX {
                        sorted[remap[p] as usize] = own.get(&joints[p]).map_or(norm_primary[p], |&q| s.ibms[q]);
                    }
                    if let Some(&q) = own.get(&joints[p]) {
                        skin_remap[q] = remap[p];
                    }
                }
                // Animation and references are per skeleton, so the first
                // skin of a group carries them for all its skins.
                let (joints_of, members_of) = if m == 0 { (joint_anim.take().unwrap_or_default(), members.take().unwrap_or_default()) } else { (Vec::new(), Vec::new()) };
                out[s.index] = Some(Skel { handle, remap: skin_remap, ibms: sorted, joints: joints_of, members: members_of });
            }
        }
        if merged_skeletons > 0 {
            self.w.report(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "GLTF_SKINS_MERGED",
                &format!(
                    "{merged_skins} skins that list the same joint nodes became {merged_skeletons} skeleton(s) ({unified} joint(s) unified); every mesh keeps its own inverse bind matrices. Import option merge_skeletons=false keeps one skeleton per skin"
                ),
            );
        }
        if ibm_differs > 0 {
            self.w.report(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "GLTF_SKIN_IBM_DIFFERS",
                &format!("{ibm_differs} shared joint(s) have different inverse bind matrices in different skins; each mesh keeps its own, the skeleton's bind pose is the first skin's"),
            );
        }
        Ok(out.into_iter().flatten().collect())
    }
}

// ------------------------------------------------------------------ meshes

#[derive(Default)]
struct Prim {
    pos: Vec<[f32; 3]>,
    idx: Vec<u32>,
    normals: Option<Vec<[f32; 3]>>,
    tangents: Option<Vec<[f32; 4]>>,
    uvs: Vec<Option<Vec<[f32; 2]>>>,
    colors: Vec<Option<Vec<[f32; 4]>>>,
    infl: Vec<Vec<(u32, f32)>>,
    morphs: Vec<MorphData>,
    material: i32,
}

/// Position deltas and optional normal deltas of one morph target.
type MorphData = (Vec<[f32; 3]>, Option<Vec<[f32; 3]>>);
/// Foreign extras (minus `bonewrite`) and the `extras.bonewrite` object.
type SplitExtras = (Option<Value>, Option<Map<String, Value>>);

/// Concatenate per-primitive optional attributes; `None` when no primitive has it.
fn merge<T: Copy>(prims: &[Prim], fill: T, get: impl Fn(&Prim) -> Option<&Vec<T>>) -> (Option<Vec<T>>, bool) {
    if !prims.iter().any(|p| get(p).is_some()) {
        return (None, false);
    }
    let mut out = Vec::new();
    let mut filled = false;
    for p in prims {
        match get(p) {
            Some(v) => out.extend_from_slice(v),
            None => {
                filled = true;
                out.extend(std::iter::repeat_n(fill, p.pos.len()));
            }
        }
    }
    (Some(out), filled)
}

impl Imp<'_> {
    fn read_all<T, I: Iterator<Item = T>>(&mut self, what: &str, it: Option<I>, count: usize) -> R<Vec<T>> {
        let Some(it) = it else {
            return Err(self.fail("GLTF_ACCESSOR", format!("{what}: accessor has no data")));
        };
        let v: Vec<T> = it.collect();
        if v.len() != count {
            return Err(self.fail("GLTF_ACCESSOR", format!("{what}: {} element(s), expected {count}", v.len())));
        }
        Ok(v)
    }

    fn check(&mut self, a: Option<Accessor>, what: &str, types: &[DataType], dims: &[Dimensions], count: usize) -> R<bool> {
        let Some(a) = a else { return Ok(false) };
        expect(&a, what, types, dims).map_err(|m| self.fail("GLTF_ACCESSOR_TYPE", m))?;
        if a.count() != count {
            return Err(self.fail("GLTF_ACCESSOR", format!("{what}: accessor {} has {} element(s), POSITION has {count}", a.index(), a.count())));
        }
        Ok(true)
    }

    fn triangulate(&mut self, mode: Mode, raw: Vec<u32>) -> Vec<u32> {
        match mode {
            Mode::TriangleStrip | Mode::TriangleFan => {
                self.tally("GLTF_TRIANGULATED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "triangle strip/fan converted to a triangle list");
                let mut out = Vec::new();
                for k in 0..raw.len().saturating_sub(2) {
                    let t = if mode == Mode::TriangleFan {
                        [raw[0], raw[k + 1], raw[k + 2]]
                    } else if k % 2 == 0 {
                        [raw[k], raw[k + 1], raw[k + 2]]
                    } else {
                        [raw[k + 1], raw[k], raw[k + 2]]
                    };
                    if t[0] != t[1] && t[1] != t[2] && t[0] != t[2] {
                        out.extend_from_slice(&t);
                    }
                }
                out
            }
            _ => {
                let mut raw = raw;
                if !raw.len().is_multiple_of(3) {
                    self.tally("GLTF_INDEX_TRUNCATED", RIG_CAT_WARNING, RIG_SEV_MEDIUM, "triangle index count not a multiple of 3; trailing indices dropped");
                    raw.truncate(raw.len() / 3 * 3);
                }
                raw
            }
        }
    }

    /// Triangle-list indices of a primitive with `vc` vertices.
    fn indices(&mut self, mi: usize, p: &gltf::Primitive, vc: usize, buffers: &[Vec<u8>]) -> R<Vec<u32>> {
        let what = format!("mesh {mi} primitive {} indices", p.index());
        let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
        let r = p.reader(get);
        let raw: Vec<u32> = match p.indices() {
            Some(ia) => {
                expect(&ia, &what, &[DataType::U8, DataType::U16, DataType::U32], &[Dimensions::Scalar]).map_err(|m| self.fail("GLTF_ACCESSOR_TYPE", m))?;
                let n = ia.count();
                self.read_all(&what, r.read_indices().map(|i| i.into_u32()), n)?
            }
            None => (0..vc as u32).collect(),
        };
        if let Some(bad) = raw.iter().find(|&&i| i as usize >= vc) {
            return Err(self.fail("GLTF_INDEX_RANGE", format!("{what}: index {bad} >= vertex count {vc}")));
        }
        Ok(self.triangulate(p.mode(), raw))
    }

    fn primitive(&mut self, mi: usize, p: &gltf::Primitive, skin: Option<&Skel>, buffers: &[Vec<u8>]) -> R<Option<Prim>> {
        use DataType::{F32, U8, U16};
        use Dimensions::{Vec2, Vec3, Vec4};
        let Some(pa) = p.get(&Semantic::Positions) else {
            self.tally("GLTF_PRIMITIVE_NO_POSITIONS", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "primitive without POSITION dropped");
            return Ok(None);
        };
        let what = |s: &str| format!("mesh {mi} primitive {} {s}", p.index());
        expect(&pa, &what("POSITION"), &[F32], &[Vec3]).map_err(|m| self.fail("GLTF_ACCESSOR_TYPE", m))?;
        let vc = pa.count();
        let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
        let r = p.reader(get);
        let mut out = Prim { pos: self.read_all(&what("POSITION"), r.read_positions(), vc)?, ..Default::default() };
        if out.pos.iter().flatten().any(|v| !v.is_finite()) {
            return Err(self.fail("GLTF_ACCESSOR", format!("{}: non-finite value", what("POSITION"))));
        }
        if self.check(p.get(&Semantic::Normals), &what("NORMAL"), &[F32], &[Vec3], vc)? {
            out.normals = Some(self.read_all(&what("NORMAL"), r.read_normals(), vc)?);
        }
        if self.check(p.get(&Semantic::Tangents), &what("TANGENT"), &[F32], &[Vec4], vc)? {
            out.tangents = Some(self.read_all(&what("TANGENT"), r.read_tangents(), vc)?);
        }
        for set in 0..MAX_UV_SETS {
            let w = what(&format!("TEXCOORD_{set}"));
            out.uvs.push(if self.check(p.get(&Semantic::TexCoords(set)), &w, &[F32, U8, U16], &[Vec2], vc)? {
                Some(self.read_all(&w, r.read_tex_coords(set).map(|t| t.into_f32()), vc)?)
            } else {
                None
            });
        }
        for set in 0..MAX_COLOR_SETS {
            let w = what(&format!("COLOR_{set}"));
            out.colors.push(if self.check(p.get(&Semantic::Colors(set)), &w, &[F32, U8, U16], &[Vec3, Vec4], vc)? {
                Some(self.read_all(&w, r.read_colors(set).map(|c| c.into_rgba_f32()), vc)?)
            } else {
                None
            });
        }
        for (s, _) in p.attributes() {
            match s {
                Semantic::TexCoords(n) if n >= MAX_UV_SETS => self.tally("GLTF_UV_SETS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "UV sets beyond 8 dropped"),
                Semantic::Colors(n) if n >= MAX_COLOR_SETS => {
                    self.tally("GLTF_COLOR_SETS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "color sets beyond 8 dropped")
                }
                _ => {}
            }
        }

        out.idx = self.indices(mi, p, vc, buffers)?;

        match skin {
            Some(sk) => {
                out.infl = vec![Vec::new(); vc];
                if p.get(&Semantic::Joints(0)).is_none() {
                    self.tally(
                        "GLTF_PRIMITIVE_UNSKINNED",
                        RIG_CAT_WARNING,
                        RIG_SEV_MEDIUM,
                        "primitive of a skinned mesh has no JOINTS_0; its vertices are unweighted",
                    );
                }
                for set in 0..MAX_WEIGHT_SETS {
                    let (ja, wa) = (p.get(&Semantic::Joints(set)), p.get(&Semantic::Weights(set)));
                    if ja.is_none() && wa.is_none() {
                        break;
                    }
                    let (wj, ww) = (what(&format!("JOINTS_{set}")), what(&format!("WEIGHTS_{set}")));
                    if ja.is_none() || wa.is_none() {
                        return Err(self.fail("GLTF_SKIN_ATTRIBUTES", format!("{wj}/WEIGHTS_{set} must come in pairs")));
                    }
                    self.check(ja, &wj, &[U8, U16], &[Vec4], vc)?;
                    self.check(wa, &ww, &[F32, U8, U16], &[Vec4], vc)?;
                    let js = self.read_all(&wj, r.read_joints(set).map(|j| j.into_u16()), vc)?;
                    let ws = self.read_all(&ww, r.read_weights(set).map(|w| w.into_f32()), vc)?;
                    for (v, (jv, wv)) in js.iter().zip(&ws).enumerate() {
                        for k in 0..4 {
                            let w = wv[k];
                            if !w.is_finite() || w < 0.0 {
                                return Err(self.fail("GLTF_WEIGHT", format!("{ww}: vertex {v} weight {w} is invalid")));
                            }
                            if w == 0.0 {
                                continue;
                            }
                            let j = jv[k] as usize;
                            let Some(&bone) = sk.remap.get(j) else {
                                return Err(self.fail("GLTF_JOINT_RANGE", format!("{wj}: vertex {v} joint {j} >= skin joint count {}", sk.remap.len())));
                            };
                            if let Some(e) = out.infl[v].iter_mut().find(|e| e.0 == bone) {
                                e.1 += w;
                                self.tally("GLTF_DUPLICATE_JOINT", RIG_CAT_CONVERTED, RIG_SEV_LOW, "duplicate joint within a vertex; weights summed");
                            } else {
                                out.infl[v].push((bone, w));
                            }
                        }
                    }
                }
                if p.get(&Semantic::Joints(MAX_WEIGHT_SETS)).is_some() {
                    self.tally("GLTF_WEIGHT_SETS_DROPPED", RIG_CAT_DROPPED, RIG_SEV_HIGH, "JOINTS/WEIGHTS sets beyond 16 dropped");
                }
            }
            None if p.get(&Semantic::Joints(0)).is_some() => {
                self.tally(
                    "GLTF_JOINTS_WITHOUT_SKIN",
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "mesh with JOINTS_0 instanced without a skin; weights dropped for that instance",
                );
            }
            None => {}
        }

        let targets: Vec<gltf::mesh::MorphTarget> = p.morph_targets().collect();
        for (k, t) in targets.iter().enumerate() {
            self.check(t.positions(), &what(&format!("target {k} POSITION")), &[F32], &[Vec3], vc)?;
            self.check(t.normals(), &what(&format!("target {k} NORMAL")), &[F32], &[Vec3], vc)?;
        }
        for (k, (mp, mn, mt)) in r.read_morph_targets().enumerate() {
            let pos = match mp {
                Some(it) => self.read_all(&what(&format!("target {k} POSITION")), Some(it), vc)?,
                None => vec![[0.0; 3]; vc],
            };
            let nrm = match mn {
                Some(it) => Some(self.read_all(&what(&format!("target {k} NORMAL")), Some(it), vc)?),
                None => None,
            };
            if mt.is_some() {
                self.tally("GLTF_MORPH_TANGENTS", RIG_CAT_DROPPED, RIG_SEV_LOW, "morph target tangent deltas dropped (not in IR)");
            }
            if pos.iter().chain(nrm.iter().flatten()).flatten().any(|v| !v.is_finite()) {
                return Err(self.fail("GLTF_ACCESSOR", format!("{}: non-finite morph delta", what(&format!("target {k}")))));
            }
            out.morphs.push((pos, nrm));
        }
        out.material = p.material().index().map_or(-1, |i| i as i32);
        Ok(Some(out))
    }

    fn mesh(&mut self, mesh: &gltf::Mesh, skin: Option<&Skel>, buffers: &[Vec<u8>]) -> R<i32> {
        let mi = mesh.index();
        // Primitives that reference the same vertex accessors (attributes and
        // morph targets) share one vertex range instead of duplicating it.
        let mut prims: Vec<Prim> = Vec::new();
        let mut shared: Vec<Option<usize>> = Vec::new();
        let mut seen: HashMap<Vec<String>, usize> = HashMap::new();
        // Primitive extras/extensions (e.g. KHR_materials_variants), kept in the bag.
        let mut prim_bag: Vec<(String, Value)> = Vec::new();
        for p in mesh.primitives() {
            if let Some(x) = extras(p.extras()) {
                prim_bag.push((format!("primitive:{}:extras", p.index()), x));
            }
            if let Some(e) = ext_map(p.extensions()) {
                prim_bag.push((format!("primitive:{}:extensions", p.index()), e));
            }
            if matches!(p.mode(), Mode::Points | Mode::Lines | Mode::LineLoop | Mode::LineStrip) {
                self.tally("GLTF_PRIMITIVE_NOT_TRIANGLES", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "point/line primitive dropped (IR meshes are triangle lists)");
                continue;
            }
            let mut key: Vec<String> = p.attributes().map(|(s, a)| format!("{s:?}={}", a.index())).collect();
            key.sort();
            key.extend(p.morph_targets().map(|t| format!("t{:?}/{:?}", t.positions().map(|a| a.index()), t.normals().map(|a| a.index()))));
            if let Some(&j) = seen.get(&key) {
                let vc = prims[j].pos.len();
                let idx = self.indices(mi, &p, vc, buffers)?;
                prims.push(Prim { idx, material: p.material().index().map_or(-1, |i| i as i32), ..Default::default() });
                shared.push(Some(j));
                continue;
            }
            if let Some(pr) = self.primitive(mi, &p, skin, buffers)? {
                seen.insert(key, prims.len());
                prims.push(pr);
                shared.push(None);
            }
        }
        let total: usize = prims.iter().map(|p| p.pos.len()).sum();
        if total > u32::MAX as usize {
            return Err(self.fail("GLTF_MESH_SIZE", format!("mesh {mi}: {total} vertices exceed u32")));
        }
        let mut positions = Vec::with_capacity(total);
        let mut indices = Vec::new();
        let mut submeshes = Vec::new();
        let mut bases = Vec::with_capacity(prims.len());
        for (k, p) in prims.iter().enumerate() {
            let base = match shared[k] {
                Some(j) => bases[j],
                None => positions.len() as u32,
            };
            bases.push(base);
            let start = indices.len() as u32;
            positions.extend_from_slice(&p.pos);
            indices.extend(p.idx.iter().map(|i| i + base));
            submeshes.push((start, p.idx.len() as u32, p.material));
        }
        // Sharing primitives contribute no vertices of their own.
        let prims: Vec<Prim> = prims.into_iter().zip(&shared).filter(|(_, s)| s.is_none()).map(|(p, _)| p).collect();
        let name = mesh.name().map_or_else(|| format!("mesh_{mi}"), str::to_string);
        let h = self.w.add_mesh(&name, &positions, &indices)?;

        let mut zero_filled = false;
        let (normals, f) = merge(&prims, [0.0f32; 3], |p| p.normals.as_ref());
        zero_filled |= f;
        if let Some(n) = normals {
            self.w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, n.as_flattened())?;
        }
        let (tangents, f) = merge(&prims, [0.0f32; 4], |p| p.tangents.as_ref());
        zero_filled |= f;
        if let Some(t) = tangents {
            self.w.set_vertex_attr(h, RIG_ATTR_TANGENT, 0, t.as_flattened())?;
        }
        let uv_sets = prims.iter().filter_map(|p| p.uvs.iter().rposition(Option::is_some)).max().map_or(0, |m| m + 1);
        for set in 0..uv_sets {
            let (uv, f) = merge(&prims, [0.0f32; 2], |p| p.uvs[set].as_ref());
            zero_filled |= f;
            // A set absent from every primitive (gap below a higher set) is zero-filled too.
            let uv = uv.unwrap_or_else(|| {
                zero_filled = true;
                vec![[0.0; 2]; total]
            });
            self.w.set_vertex_attr(h, RIG_ATTR_UV, set as u32, uv.as_flattened())?;
        }
        let color_sets = prims.iter().filter_map(|p| p.colors.iter().rposition(Option::is_some)).max().map_or(0, |m| m + 1);
        for set in 0..color_sets {
            let (c, f) = merge(&prims, [1.0f32; 4], |p| p.colors[set].as_ref());
            zero_filled |= f;
            let c = c.unwrap_or_else(|| {
                zero_filled = true;
                vec![[1.0; 4]; total]
            });
            self.w.set_vertex_attr(h, RIG_ATTR_COLOR, set as u32, c.as_flattened())?;
        }
        if zero_filled {
            self.tally(
                "GLTF_ATTR_ZERO_FILLED",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "attribute missing on some primitives of a mesh; filled with zeros (colors with white)",
            );
        }
        for (start, count, mat) in submeshes {
            if count > 0 {
                self.w.add_submesh(h, start, count, mat)?;
            }
        }

        let (x, _) = split_extras(mesh.extras());
        let mut names: Vec<String> = Vec::new();
        let mut rest_extras = x;
        if let Some(Value::Object(m)) = &mut rest_extras {
            if let Some(Value::Array(a)) = m.remove("targetNames") {
                names = a.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect();
            }
            if m.is_empty() {
                rest_extras = None;
            }
        }
        let targets = prims.iter().map(|p| p.morphs.len()).max().unwrap_or(0);
        let weights = mesh.weights().unwrap_or(&[]);
        for k in 0..targets {
            let mut pos = Vec::with_capacity(total);
            let any_n = prims.iter().any(|p| p.morphs.get(k).is_some_and(|m| m.1.is_some()));
            let mut nrm = Vec::new();
            for p in &prims {
                match p.morphs.get(k) {
                    Some((dp, dn)) => {
                        pos.extend_from_slice(dp);
                        if any_n {
                            nrm.extend_from_slice(dn.as_deref().unwrap_or(&vec![[0.0; 3]; p.pos.len()]));
                        }
                    }
                    None => {
                        pos.extend(std::iter::repeat_n([0.0; 3], p.pos.len()));
                        if any_n {
                            nrm.extend(std::iter::repeat_n([0.0; 3], p.pos.len()));
                        }
                    }
                }
            }
            let name = names.get(k).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| format!("target_{k}"));
            let wgt = weights.get(k).copied().filter(|w| w.is_finite()).unwrap_or(0.0);
            self.w.add_morph(h, &name, &pos, any_n.then_some(&nrm[..]), wgt)?;
        }

        if let Some(sk) = skin {
            let mut counts = Vec::with_capacity(total);
            let (mut bones, mut wts) = (Vec::new(), Vec::new());
            for v in prims.iter().flat_map(|p| p.infl.iter()) {
                counts.push(v.len() as u32);
                for &(b, w) in v {
                    bones.push(b);
                    wts.push(w);
                }
            }
            self.w.set_skin(h, sk.handle, &counts, &bones, &wts, &sk.ibms)?;
        }
        if let Some(x) = rest_extras {
            self.bag(format!("gltf:mesh:{h}:extras"), &x)?;
        }
        if let Some(e) = ext_map(mesh.extensions()) {
            self.bag(format!("gltf:mesh:{h}:extensions"), &e)?;
        }
        for (k, v) in prim_bag {
            self.bag(format!("gltf:mesh:{h}:{k}"), &v)?;
        }
        Ok(h)
    }

    // -------------------------------------------------------------- document level

    fn document_level(&mut self, doc: &Document, scene: Option<&gltf::Scene>, refs: &crate::vrm::ImportRefs<'_>) -> R<()> {
        let root = doc.as_json();
        let cameras = doc.cameras().len();
        if cameras > 0 {
            self.w.report(RIG_CAT_DROPPED, RIG_SEV_LOW, "GLTF_CAMERAS", &format!("{cameras} camera(s) dropped"));
        }
        let mut asset = Map::new();
        // Our own exporter's stamp is not source provenance.
        if let Some(g) = root.asset.generator.as_ref().filter(|g| !g.starts_with(crate::write::GENERATOR_PREFIX)) {
            asset.insert("generator".into(), g.clone().into());
        }
        if let Some(c) = &root.asset.copyright {
            asset.insert("copyright".into(), c.clone().into());
        }
        if let Some(x) = extras(&root.asset.extras) {
            asset.insert("extras".into(), x);
        }
        if !asset.is_empty() {
            self.bag("gltf:asset".into(), &Value::Object(asset))?;
        }
        if let Ok(Value::Object(mut r)) = serde_json::to_value(root)
            && let Some(Value::Object(mut e)) = r.remove("extensions")
            && !e.is_empty()
        {
            let vrm = crate::vrm::import(&mut e, refs);
            for (category, severity, code, msg) in &vrm.notes {
                self.w.report(*category, *severity, code, msg);
            }
            for (k, v) in &vrm.bag {
                self.bag(k.clone(), v)?;
            }
            if let Some(rig) = &vrm.rig {
                // RIG_ERR_INVALID: some parts rejected (reported by the host); the rest applied.
                match self.w.set_rig_json(&rig.to_string()) {
                    Ok(()) | Err(RIG_ERR_INVALID) => {}
                    Err(e) => return Err(e),
                }
            }
            if !e.is_empty() {
                // Root extensions this adapter does not understand are kept
                // verbatim. Any glTF node index inside them is only valid in
                // the source node order, so that order is recorded (as
                // symbolic references) for the writer to compare with its own.
                if e.keys().any(|k| !crate::vrm::NODE_FREE_ROOT_EXTENSIONS.contains(&k.as_str())) {
                    let order: Vec<Value> = refs.node.iter().map(|r| r.clone().unwrap_or(Value::Null)).collect();
                    self.bag("gltf:root:node_order".into(), &Value::Array(order))?;
                }
                self.bag("gltf:root:extensions".into(), &Value::Object(e))?;
            }
        }
        let Some(s) = scene else { return Ok(()) };
        let (x, bw) = split_extras(s.extras());
        let mut sc = Map::new();
        if let Some(n) = s.name() {
            sc.insert("name".into(), n.into());
        }
        if let Some(x) = x {
            sc.insert("extras".into(), x);
        }
        if !sc.is_empty() {
            self.bag("gltf:scene".into(), &Value::Object(sc))?;
        }
        self.rig_extras = bw.as_ref().and_then(|b| b.get("rig")).cloned();
        // Bag entries a Bonewrite export could not place natively.
        if let Some(Value::Object(ext)) = bw.as_ref().and_then(|b| b.get("extensions")) {
            for (k, v) in ext {
                if self.w.set_extension(k, &v.to_string()).is_err() {
                    self.tally(
                        "GLTF_BAG_KEY_REJECTED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "extras.bonewrite.extensions entry rejected by the host (key must be namespaced)",
                    );
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ animations

/// The TRS tracks of one node in one animation.
#[derive(Default)]
struct NodeTracks {
    trs: [Option<Track>; 3],
    weights: Option<Track>,
}

/// One IR thing a glTF node's TRS animation drives.
struct Target {
    kind: u32,
    handle: i32,
    bone: i32,
    /// Static matrix baked in front of the node's local transform.
    pre: Option<Mat4>,
    /// Stop node for the animated-ancestor check.
    stop: Option<usize>,
}

const TRS_PATHS: [u32; 3] = [RIG_ANIM_PATH_TRANSLATION, RIG_ANIM_PATH_ROTATION, RIG_ANIM_PATH_SCALE];

/// Is any node from `from` up to (not including) `stop` animated?
fn chain_animated(g: &Graph, from: Option<usize>, stop: Option<usize>, animated: &BTreeMap<usize, NodeTracks>) -> bool {
    let mut q = from;
    while let Some(n) = q {
        if Some(n) == stop {
            return false;
        }
        if animated.get(&n).is_some_and(|t| t.trs.iter().any(Option::is_some)) {
            return true;
        }
        q = g.parent[n];
    }
    false
}

impl Imp<'_> {
    /// Read and check one channel's sampler; `Err` = a message for the
    /// dropped-channel report.
    fn track(&mut self, ch: &gltf::animation::Channel, buffers: &[Vec<u8>]) -> Result<(u32, Track), String> {
        use gltf::animation::{Interpolation as I, Property, util::ReadOutputs};
        let get = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
        let s = ch.sampler();
        expect(&s.input(), "input", &[DataType::F32], &[Dimensions::Scalar])?;
        let norm = [DataType::F32, DataType::I8, DataType::U8, DataType::I16, DataType::U16];
        let (path, width) = match ch.target().property() {
            Property::Translation => (RIG_ANIM_PATH_TRANSLATION, 3),
            Property::Rotation => (RIG_ANIM_PATH_ROTATION, 4),
            Property::Scale => (RIG_ANIM_PATH_SCALE, 3),
            Property::MorphTargetWeights => (RIG_ANIM_PATH_WEIGHTS, 0),
        };
        match path {
            RIG_ANIM_PATH_ROTATION => expect(&s.output(), "output", &norm, &[Dimensions::Vec4])?,
            RIG_ANIM_PATH_WEIGHTS => expect(&s.output(), "output", &norm, &[Dimensions::Scalar])?,
            _ => expect(&s.output(), "output", &[DataType::F32], &[Dimensions::Vec3])?,
        }
        let interp = match s.interpolation() {
            I::Step => RIG_INTERP_STEP,
            I::Linear => RIG_INTERP_LINEAR,
            I::CubicSpline => RIG_INTERP_CUBIC_SPLINE,
        };
        let reader = ch.reader(get);
        let times: Vec<f32> = reader.read_inputs().ok_or("input accessor has no data")?.collect();
        let values: Vec<f32> = match reader.read_outputs().ok_or("output accessor has no data")? {
            ReadOutputs::Translations(it) => it.flatten().collect(),
            ReadOutputs::Rotations(it) => it.into_f32().flatten().collect(),
            ReadOutputs::Scales(it) => it.flatten().collect(),
            ReadOutputs::MorphTargetWeights(it) => it.into_f32().collect(),
        };
        let width = if width > 0 {
            width
        } else {
            let g = times.len() * crate::anim::groups(interp);
            if g == 0 || !values.len().is_multiple_of(g) {
                return Err(format!("{} weight values do not divide into {} key(s)", values.len(), times.len()));
            }
            values.len() / g
        };
        let mut t = Track { interp, times, values, width };
        if let Some(p) = t.problem() {
            return Err(p);
        }
        if path == RIG_ANIM_PATH_ROTATION {
            t.normalize_rotations();
        }
        Ok((path, t))
    }

    fn channel(&mut self, clip: i32, tg: &Target, path: u32, interpolation: u32, times: &[f32], values: &[f32]) -> bool {
        let info = ChannelInfo { target_kind: tg.kind, target: tg.handle, bone: tg.bone, path, interpolation, times, values };
        self.w.add_anim_channel(clip, &info).is_ok()
    }

    /// Animations → typed IR clips (one per glTF animation, in order).
    /// Joint and node TRS keys are kept exactly when the glTF local is the
    /// IR local, and baked through the static parent matrix otherwise.
    fn animations(&mut self, doc: &Document, buffers: &[Vec<u8>], g: &Graph, skels: &[Skel], nodes: &[NodeAnim], morph_of: &[Option<(i32, usize)>]) -> R<()> {
        let mut bones_of: BTreeMap<usize, Vec<(i32, &JointAnim)>> = BTreeMap::new();
        for sk in skels {
            for j in &sk.joints {
                bones_of.entry(j.node).or_default().push((sk.handle, j));
            }
        }
        for anim in doc.animations() {
            let ai = anim.index();
            let name = anim.name().map_or_else(|| format!("animation_{ai}"), str::to_string);
            let clip = self.w.add_animation(&name)?;
            if let Some(x) = extras(anim.extras()) {
                self.bag(format!("gltf:animation:{clip}:extras"), &x)?;
            }
            if let Some(e) = ext_map(anim.extensions()) {
                self.bag(format!("gltf:animation:{clip}:extensions"), &e)?;
            }
            // Channels grouped per node, nodes in order of first appearance,
            // so a round trip through the writer keeps the clip's order.
            let mut by_node: BTreeMap<usize, NodeTracks> = BTreeMap::new();
            let mut node_order: Vec<usize> = Vec::new();
            for ch in anim.channels() {
                let node = ch.target().node().index();
                if !node_order.contains(&node) {
                    node_order.push(node);
                }
                match self.track(&ch, buffers) {
                    Ok((path, t)) => {
                        let e = by_node.entry(node).or_default();
                        let slot = match path {
                            RIG_ANIM_PATH_WEIGHTS => &mut e.weights,
                            p => &mut e.trs[p as usize],
                        };
                        if slot.is_some() {
                            self.tally(
                                "GLTF_ANIMATION_DUPLICATE",
                                RIG_CAT_DROPPED,
                                RIG_SEV_MEDIUM,
                                "second channel for the same node and path in one animation dropped (glTF forbids it)",
                            );
                        } else {
                            *slot = Some(t);
                        }
                    }
                    Err(m) => self.w.report(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "GLTF_ANIMATION_INVALID",
                        &format!("animation {ai} '{name}' channel {}: {m}; dropped", ch.index()),
                    ),
                }
            }
            let mut morph_done = BTreeSet::new();
            for (node, tracks) in node_order.iter().filter_map(|n| by_node.get(n).map(|t| (*n, t))) {
                if let Some(w) = &tracks.weights {
                    match morph_of.get(node).copied().flatten() {
                        Some((mesh, count)) if count == w.width => {
                            if !morph_done.insert(mesh) {
                                self.tally(
                                    "GLTF_ANIMATION_MORPH_SHARED",
                                    RIG_CAT_DROPPED,
                                    RIG_SEV_LOW,
                                    "morph weight animation of a second node sharing the same mesh dropped (IR morph animation is per mesh)",
                                );
                            } else if !self.channel(
                                clip,
                                &Target { kind: RIG_ANIM_TARGET_MORPH, handle: mesh, bone: -1, pre: None, stop: None },
                                RIG_ANIM_PATH_WEIGHTS,
                                w.interp,
                                &w.times,
                                &w.values,
                            ) {
                                self.tally("GLTF_ANIMATION_REJECTED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation channel rejected by the host; dropped");
                            }
                        }
                        Some((_, count)) => self.w.report(
                            RIG_CAT_DROPPED,
                            RIG_SEV_MEDIUM,
                            "GLTF_ANIMATION_INVALID",
                            &format!(
                                "animation {ai} '{name}': node {node} weights keys have {} value(s), the mesh has {count} morph target(s); dropped",
                                w.width
                            ),
                        ),
                        None => self.w.report(
                            RIG_CAT_DROPPED,
                            RIG_SEV_MEDIUM,
                            "GLTF_ANIMATION_INVALID",
                            &format!("animation {ai} '{name}': node {node} has no mesh with morph targets; weights channel dropped"),
                        ),
                    }
                }
                if tracks.trs.iter().all(Option::is_none) {
                    continue;
                }
                let mut targets: Vec<Target> = Vec::new();
                for (skel, j) in bones_of.get(&node).into_iter().flatten() {
                    targets.push(Target { kind: RIG_ANIM_TARGET_BONE, handle: *skel, bone: j.bone as i32, pre: j.pre, stop: j.stop });
                }
                match nodes.get(node).copied().unwrap_or(NodeAnim::Skip) {
                    NodeAnim::Ir { handle, pre } => targets.push(Target { kind: RIG_ANIM_TARGET_NODE, handle, bone: -1, pre, stop: None }),
                    NodeAnim::Ignored => self.tally(
                        "GLTF_ANIMATION_IGNORED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "TRS animation of a skinned mesh node dropped: glTF ignores that node's transform",
                    ),
                    NodeAnim::Skip if targets.is_empty() => {
                        self.tally("GLTF_ANIMATION_TARGET_SKIPPED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation of a node outside the imported scene dropped")
                    }
                    NodeAnim::Skip => {}
                }
                for tg in &targets {
                    let ok = match tg.pre {
                        None => TRS_PATHS
                            .iter()
                            .zip(&tracks.trs)
                            .filter_map(|(p, t)| t.as_ref().map(|t| (p, t)))
                            .all(|(&p, t)| self.channel(clip, tg, p, t.interp, &t.times, &t.values)),
                        Some(pre) => {
                            let [tr, rot, sc] = &tracks.trs;
                            let b = crate::anim::bake(&pre, &g.local[node], tr.as_ref(), rot.as_ref(), sc.as_ref(), SHEAR_TOL);
                            self.tally("GLTF_ANIMATION_BAKED", RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "animation of a node whose glTF parent is not its IR parent baked through the parent transform to linear keys at the source key times");
                            if b.sheared {
                                self.tally("GLTF_ANIMATION_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "baked animation keys have shear; decomposed to TRS");
                            }
                            if chain_animated(g, g.parent[node], tg.stop, &by_node) {
                                self.tally(
                                    "GLTF_ANIMATION_ANCESTOR",
                                    RIG_CAT_APPROXIMATED,
                                    RIG_SEV_MEDIUM,
                                    "an animated non-joint ancestor between a joint and its parent joint is baked at its rest transform",
                                );
                            }
                            [(RIG_ANIM_PATH_TRANSLATION, &b.t), (RIG_ANIM_PATH_ROTATION, &b.r), (RIG_ANIM_PATH_SCALE, &b.s)]
                                .iter()
                                .all(|(p, v)| self.channel(clip, tg, *p, RIG_INTERP_LINEAR, &b.times, v))
                        }
                    };
                    if !ok {
                        self.tally("GLTF_ANIMATION_REJECTED", RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "animation channel rejected by the host; dropped");
                    }
                }
            }
        }
        Ok(())
    }
}
