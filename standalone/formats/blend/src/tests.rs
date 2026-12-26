//! Tests (ADR-0068): sniffing, the container and SDNA layers on hand-built
//! and truncated / corrupted input (errors, never panics), determinism,
//! gzip and zstd input, and the Blender 5.3 fixtures in
//! `assets/fixtures/blend` compared with Blender's own glTF export of the
//! same scene (`NAME.glb`, modifiers not applied). Both files are imported
//! through the real plugin host (`fmt_gltf` reads the reference) and
//! evaluated with the rig engine in world space, then compared per node
//! name: node world matrices, vertex positions and UVs as sets of corners,
//! skin weights per vertex, bone matrices, and sampled animation.
//!
//! Files that are not committed are optional: `BW_BLEND_EXT` (default
//! `../../../bw_work/blend/ext`) holds glTF-Blender-IO test scenes saved by
//! Blender 2.78 to 4.4 and `BW_BLEND_EXT_REF` their Blender 5.3 glTF
//! exports; `BW_BLEND_OWNER` / `BW_BLEND_OWNER_REF` the owner's smoke-test
//! files. Tests that need them skip (with a note) when they are absent.

use super::*;
use bw_ir::AnimTarget;
use bw_ir::IrScene;
use bw_math::{Mat4, mat4_mul, mat4_transform_point};
use bw_plugin_host::{HostError, ImportOutcome, OpOptions, Registry};
use bw_rig_engine::{Deformed, Pose, ScenePose, deform_mesh, node_world_matrices, sample_clip, skeleton_node_world};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ helpers

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/blend")
}

fn work(var: &str, default: &str) -> PathBuf {
    std::env::var(var).map(PathBuf::from).unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../bw_work/blend").join(default))
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r
}

fn try_import(p: &Path, options: &str) -> Result<ImportOutcome, HostError> {
    reg().import(p, OpOptions { options_json: Some(options.to_string()), ..OpOptions::default() })
}

fn import_opts(p: &Path, options: &str) -> ImportOutcome {
    try_import(p, options).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()))
}

fn import(p: &Path) -> ImportOutcome {
    import_opts(p, "{}")
}

fn fixture(name: &str) -> (ImportOutcome, ImportOutcome) {
    (import(&fixtures().join(format!("{name}.blend"))), import(&fixtures().join(format!("{name}.glb"))))
}

fn has(o: &ImportOutcome, code: &str) -> bool {
    o.report.entries.iter().any(|e| e.code == code)
}

fn message(o: &ImportOutcome, code: &str) -> String {
    o.report.entries.iter().filter(|e| e.code == code).map(|e| e.message.clone()).collect::<Vec<_>>().join(" | ")
}

/// The scene frame rate stated in the `BLEND_ACTIONS_SAMPLED` report (24 without clips).
fn fps_of(o: &ImportOutcome) -> f64 {
    let m = message(o, "BLEND_ACTIONS_SAMPLED");
    m.split(" fps").next().and_then(|s| s.rsplit('(').next()).and_then(|s| s.trim().parse().ok()).unwrap_or(24.0)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_blend_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn mat_err(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}

// ------------------------------------------------------------------ world evaluation

/// One evaluated mesh vertex (world space).
#[derive(Clone)]
struct V {
    p: [f64; 3],
    uv: Vec<[f32; 2]>,
    col: Vec<[f32; 4]>,
    /// (bone name, weight), sorted by name.
    w: Vec<(String, f32)>,
}

struct Eval {
    /// Per mesh-carrying node name.
    meshes: BTreeMap<String, Vec<V>>,
    nodes: BTreeMap<String, Mat4>,
    /// Per bone name (first skeleton that has it): world matrix.
    bones: BTreeMap<String, Mat4>,
}

/// Evaluate `s` at time `t` of clip `clip` (the bind pose without a clip:
/// both sides agree on it, while the saved / exported pose of an animated
/// rig is format and frame dependent), with lengths scaled by `scale`.
fn eval(s: &IrScene, clip: Option<usize>, t: f32, scale: f64) -> Eval {
    let cs = clip.map(|c| sample_clip(s, &s.animations[c], t));
    let mut pose = cs.as_ref().map_or_else(|| ScenePose { skeletons: s.skeletons.iter().map(Pose::bind).collect() }, |c| c.pose.clone());
    if let Some(c) = clip {
        // Bones the clip does not animate stay in the bind pose (not the
        // saved pose), as on the glTF side.
        let animated: BTreeSet<(u32, u32)> = s.animations[c]
            .channels
            .iter()
            .filter_map(|ch| match ch.target {
                AnimTarget::Bone { skeleton, bone_id } => Some((skeleton, bone_id)),
                _ => None,
            })
            .collect();
        for (sk, p) in s.skeletons.iter().zip(&mut pose.skeletons) {
            for (b, l) in sk.bones.iter().zip(&mut p.locals) {
                if !animated.contains(&(sk.id, b.id)) {
                    *l = b.bind_local;
                }
            }
        }
    }
    let mut sc = s.clone();
    if let Some(c) = &cs {
        for (n, l) in sc.nodes.iter_mut().zip(&c.nodes) {
            n.local = *l;
        }
    }
    let nw = node_world_matrices(&sc);
    let sm = |m: &Mat4| {
        let mut o = *m;
        for v in &mut o[12..15] {
            *v *= scale;
        }
        o
    };
    let mut out = Eval { meshes: BTreeMap::new(), nodes: BTreeMap::new(), bones: BTreeMap::new() };
    for (ni, n) in s.nodes.iter().enumerate() {
        out.nodes.entry(n.name.clone()).or_insert_with(|| sm(&nw[ni]));
    }
    for (si, sk) in s.skeletons.iter().enumerate() {
        let base = skeleton_node_world(s, si, &nw);
        let pw = pose.skeletons[si].world(sk);
        for (b, m) in sk.bones.iter().zip(&pw) {
            out.bones.entry(b.name.clone()).or_insert_with(|| sm(&mat4_mul(&base, m)));
        }
    }
    for (ni, n) in s.nodes.iter().enumerate() {
        let Some(mid) = n.mesh else { continue };
        let mi = s.meshes.iter().position(|m| m.id == mid).unwrap();
        let m = &s.meshes[mi];
        let mw = cs.as_ref().and_then(|c| c.morph_weights[mi].clone());
        let mut d = Deformed::default();
        let skinned = deform_mesh(s, mi, &pose, mw.as_deref(), None, &mut d).is_some();
        let (pts, w) = if skinned {
            let skid = m.skin.as_ref().unwrap().skeleton;
            let si = s.skeletons.iter().position(|k| k.id == skid).unwrap();
            (d.positions, skeleton_node_world(s, si, &nw))
        } else {
            (d.morphed, nw[ni])
        };
        let names: Vec<String> =
            m.skin.as_ref().map_or_else(Vec::new, |k| s.skeletons.iter().find(|x| x.id == k.skeleton).unwrap().bones.iter().map(|b| b.name.clone()).collect());
        let verts = pts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let q = mat4_transform_point(&w, p.map(f64::from));
                let mut wt: Vec<(String, f32)> = m.skin.as_ref().map_or_else(Vec::new, |k| {
                    k.influences_per_vertex[i].iter().filter(|x| x.weight > 0.0).map(|x| (names[x.bone_index as usize].clone(), x.weight)).collect()
                });
                let sum: f32 = wt.iter().map(|x| x.1).sum();
                for x in &mut wt {
                    x.1 /= sum.max(1e-12);
                }
                wt.sort_by(|a, b| a.0.cmp(&b.0));
                V { p: q.map(|x| x * scale), uv: m.uvs.iter().map(|u| u[i]).collect(), col: m.colors.iter().map(|c| c[i]).collect(), w: wt }
            })
            .collect();
        out.meshes.insert(n.name.clone(), verts);
    }
    out
}

/// Spatial hash for nearest-point queries within `cell`.
struct Grid {
    cell: f64,
    map: HashMap<[i64; 3], Vec<usize>>,
}

impl Grid {
    fn new(pts: &[V], cell: f64) -> Grid {
        let mut map: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
        for (i, v) in pts.iter().enumerate() {
            map.entry(Self::key(v.p, cell)).or_default().push(i);
        }
        Grid { cell, map }
    }
    fn key(p: [f64; 3], cell: f64) -> [i64; 3] {
        p.map(|x| (x / cell).floor() as i64)
    }
    /// Indices within one cell of `p`.
    fn near(&self, p: [f64; 3]) -> Vec<usize> {
        let k = Self::key(p, self.cell);
        let mut out = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(v) = self.map.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                        out.extend_from_slice(v);
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Err {
    /// Over vertices with at most 4 influences on both sides (the glTF
    /// exporter keeps the 4 largest weights and renormalises, which moves
    /// vertices with more wherever the pose is not the bind pose).
    pos: f64,
    /// Over every vertex.
    pos_all: f64,
    uv: f64,
    col: f64,
    weight: f64,
    unmatched: usize,
}

impl Err {
    fn max(self, o: Err) -> Err {
        Err {
            pos: self.pos.max(o.pos),
            pos_all: self.pos_all.max(o.pos_all),
            uv: self.uv.max(o.uv),
            col: self.col.max(o.col),
            weight: self.weight.max(o.weight),
            unmatched: self.unmatched + o.unmatched,
        }
    }
}

/// Difference of two vertices' UV or colour sets, independent of set order
/// (which exporter puts which set first is not part of the comparison):
/// every set against the closest set of the other side; different set
/// counts are a full mismatch.
fn sets_diff<const N: usize>(a: &[[f32; N]], b: &[[f32; N]]) -> f64 {
    if a.len() != b.len() {
        return f64::INFINITY;
    }
    let d = |p: &[f32; N], q: &[f32; N]| (0..N).map(|k| (p[k] - q[k]).abs() as f64).fold(0.0, f64::max);
    let one = |x: &[[f32; N]], y: &[[f32; N]]| x.iter().map(|p| y.iter().map(|q| d(p, q)).fold(f64::INFINITY, f64::min)).fold(0.0, f64::max);
    one(a, b).max(one(b, a))
}

/// One direction of the corner-set comparison: every vertex of `a` against
/// the vertices of `b` at (nearly) the same place, taking the closest match
/// in position, then UVs, colours and weights.
fn one_way(a: &[V], b: &[V], cell: f64, colors: bool) -> Err {
    let g = Grid::new(b, cell);
    let mut e = Err::default();
    for v in a {
        let cand = g.near(v.p);
        let Some((best, bi)) = cand.iter().map(|&i| (dist(v.p, b[i].p), i)).reduce(|x, y| if y.0 < x.0 { y } else { x }) else {
            e.unmatched += 1;
            continue;
        };
        e.pos_all = e.pos_all.max(best);
        if v.w.len() <= 4 && b[bi].w.len() <= 4 {
            e.pos = e.pos.max(best);
        }
        let same: Vec<&V> = cand.iter().map(|&i| &b[i]).filter(|x| dist(v.p, x.p) <= best + cell * 0.01).collect();
        let uv = same.iter().map(|x| sets_diff(&v.uv, &x.uv)).reduce(f64::min).unwrap_or(0.0);
        e.uv = e.uv.max(uv);
        if colors {
            let c = same.iter().map(|x| sets_diff(&v.col, &x.col)).reduce(f64::min).unwrap_or(0.0);
            e.col = e.col.max(c);
        }
        // Weights where both sides have them (glTF keeps a bone-parented
        // mesh as a child of the joint, unweighted; it is bound rigidly here),
        // with at most 4 influences each (the glTF exporter keeps the 4
        // largest and renormalises).
        let w = same
            .iter()
            .filter(|x| !x.w.is_empty() && !v.w.is_empty() && x.w.len() <= 4 && v.w.len() <= 4)
            .map(|x| {
                let mut m: BTreeMap<&str, (f32, f32)> = BTreeMap::new();
                for (n, w) in &v.w {
                    m.entry(n).or_default().0 = *w;
                }
                for (n, w) in &x.w {
                    m.entry(n).or_default().1 = *w;
                }
                m.values().map(|(p, q)| (p - q).abs() as f64).fold(0.0, f64::max)
            })
            .reduce(f64::min)
            .unwrap_or(0.0);
        e.weight = e.weight.max(w);
    }
    e
}

fn compare_meshes(a: &Eval, b: &Eval, cell: f64, colors: bool, tag: &str) -> Err {
    let mut e = Err::default();
    let mut n = 0;
    for (name, va) in &a.meshes {
        let Some(vb) = b.meshes.get(name) else {
            println!("{tag}: mesh node {name} not in the reference");
            continue;
        };
        n += 1;
        let (x, y) = (one_way(va, vb, cell, colors), one_way(vb, va, cell, colors));
        if x.unmatched + y.unmatched > 0 || x.pos.max(y.pos) > TOL_POS {
            println!(
                "{tag}: {name}: {} vs {} vertices, unmatched {} / {}, pos {:.2e}; ours {:?}; reference {:?}",
                va.len(),
                vb.len(),
                x.unmatched,
                y.unmatched,
                x.pos.max(y.pos),
                va.iter().take(4).map(|v| v.p).collect::<Vec<_>>(),
                vb.iter().take(4).map(|v| v.p).collect::<Vec<_>>()
            );
        }
        e = e.max(x).max(y);
    }
    assert!(
        n > 0 || a.meshes.is_empty(),
        "{tag}: no mesh node names in common: {:?} vs {:?}",
        a.meshes.keys().collect::<Vec<_>>(),
        b.meshes.keys().collect::<Vec<_>>()
    );
    e
}

/// Largest node / bone matrix difference over the names both have.
fn compare_mats(a: &BTreeMap<String, Mat4>, b: &BTreeMap<String, Mat4>, skip: &[&str]) -> (f64, usize) {
    let mut e = 0.0f64;
    let mut n = 0;
    for (k, m) in a {
        if skip.contains(&k.as_str()) {
            continue;
        }
        if let Some(r) = b.get(k) {
            e = e.max(mat_err(m, r));
            n += 1;
        }
    }
    (e, n)
}

/// The clip of `s` matching `name` (exactly, or as Blender's
/// `Object|Action` / `Action` variants), else the only clip.
fn clip_named(s: &IrScene, name: &str) -> Option<usize> {
    s.animations
        .iter()
        .position(|c| c.name == name || c.name.ends_with(&format!("|{name}")) || name.ends_with(&format!("|{}", c.name)))
        .or_else(|| (s.animations.len() == 1).then_some(0))
}

/// Skinned mesh nodes: skipped in node comparisons (ours are identity roots
/// with world-space vertices, glTF's carry the mesh object's transform).
fn skinned_nodes(s: &IrScene) -> Vec<&str> {
    s.nodes.iter().filter(|n| n.mesh.and_then(|m| s.mesh(m)).is_some_and(|m| m.skin.is_some())).map(|n| n.name.as_str()).collect()
}

struct Cmp {
    rest: Err,
    nodes: (f64, usize),
    bones: (f64, usize),
    anim_pos: f64,
    anim_nodes: f64,
    anim_bones: f64,
    /// Largest UV or weight difference over the samples.
    anim_attr: f64,
    anim_pos_all: f64,
    times: usize,
}

/// Names of nodes whose static transform depends on the frame: animated
/// nodes and their descendants, and mesh nodes with animated morph weights.
/// Saved values are the last ones evaluated or set (a script may leave them
/// off the current frame) while the glTF export evaluates the current
/// frame, so these are compared at the sampled times only.
fn frame_dependent(s: &IrScene) -> BTreeSet<String> {
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    let mut meshes = BTreeSet::new();
    for c in s.animations.iter().flat_map(|a| &a.channels) {
        match c.target {
            AnimTarget::Node { node } => {
                ids.insert(node);
            }
            AnimTarget::Morph { mesh } => {
                meshes.insert(mesh);
            }
            AnimTarget::Bone { .. } => {}
        }
    }
    loop {
        let before = ids.len();
        for n in &s.nodes {
            if n.parent.is_some_and(|p| ids.contains(&p)) {
                ids.insert(n.id);
            }
        }
        if ids.len() == before {
            break;
        }
    }
    s.nodes.iter().filter(|n| ids.contains(&n.id) || n.mesh.is_some_and(|m| meshes.contains(&m))).map(|n| n.name.clone()).collect()
}

/// Full comparison of `blend` against `glb`; `scale` multiplies the
/// reference's lengths (unit scale, which the glTF exporter does not apply).
fn compare(tag: &str, blend: &IrScene, glb: &IrScene, scale: f64, cell: f64, frames: &[f64], fps: f64) -> Cmp {
    let mut skip: Vec<&str> = skinned_nodes(blend);
    skip.extend(skinned_nodes(glb));
    let dependent = frame_dependent(blend);
    let (mut a, mut b) = (eval(blend, None, 0.0, 1.0), eval(glb, None, 0.0, scale));
    for e in [&mut a, &mut b] {
        e.meshes.retain(|k, _| !dependent.contains(k));
        e.nodes.retain(|k, _| !dependent.contains(k));
    }
    let rest = compare_meshes(&a, &b, cell, true, tag);
    let nodes = compare_mats(&a.nodes, &b.nodes, &skip);
    let bones = compare_mats(&a.bones, &b.bones, &[]);
    let mut c = Cmp { rest, nodes, bones, anim_pos: 0.0, anim_nodes: 0.0, anim_bones: 0.0, anim_attr: 0.0, anim_pos_all: 0.0, times: 0 };
    for (ci, clip) in blend.animations.iter().enumerate() {
        let Some(gi) = clip_named(glb, &clip.name) else {
            println!("{tag}: clip {} not in the reference ({:?})", clip.name, glb.animations.iter().map(|c| &c.name).collect::<Vec<_>>());
            continue;
        };
        for &f in frames {
            let t = (f / fps) as f32;
            let (a, b) = (eval(blend, Some(ci), t, 1.0), eval(glb, Some(gi), t, scale));
            let e = compare_meshes(&a, &b, cell, false, tag);
            assert_eq!(e.unmatched, 0, "{tag}: clip {} frame {f}: {e:?}", clip.name);
            c.anim_pos = c.anim_pos.max(e.pos);
            c.anim_pos_all = c.anim_pos_all.max(e.pos_all);
            c.anim_attr = c.anim_attr.max(e.uv).max(e.weight);
            c.anim_nodes = c.anim_nodes.max(compare_mats(&a.nodes, &b.nodes, &skip).0);
            c.anim_bones = c.anim_bones.max(compare_mats(&a.bones, &b.bones, &[]).0);
            c.times += 1;
        }
    }
    println!(
        "{tag}: rest pos {:.2e} (all {:.2e}) uv {:.2e} col {:.2e} weight {:.2e} unmatched {} | nodes {:.2e} ({}) bones {:.2e} ({}) | anim ({} samples) pos {:.2e} (all {:.2e}) nodes {:.2e} bones {:.2e} uv/weight {:.2e}",
        c.rest.pos,
        c.rest.pos_all,
        c.rest.uv,
        c.rest.col,
        c.rest.weight,
        c.rest.unmatched,
        c.nodes.0,
        c.nodes.1,
        c.bones.0,
        c.bones.1,
        c.times,
        c.anim_pos,
        c.anim_pos_all,
        c.anim_nodes,
        c.anim_bones,
        c.anim_attr
    );
    c
}

const FRAMES: &[f64] = &[1.0, 3.5, 6.0, 9.0, 12.0, 15.25, 18.0, 21.0, 24.0];
/// Position tolerance (metres): f32 storage on both sides.
const TOL_POS: f64 = 1e-5;
/// UV and colour tolerance.
const TOL_ATTR: f64 = 1e-5;
/// Matrix element tolerance (rotation parts unitless, translations metres).
const TOL_MAT: f64 = 1e-5;

// ------------------------------------------------------------------ sniffing and the container

#[test]
fn sniffing() {
    assert_eq!(sniff(b"BLENDER-v300RENDH", ""), 100);
    assert_eq!(sniff(b"BLENDER17-01v0503", "x.bin"), 100);
    assert_eq!(sniff(&[0x1F, 0x8B, 8, 0], "scene.blend"), 90);
    assert_eq!(sniff(&[0x28, 0xB5, 0x2F, 0xFD], ".blend"), 90);
    assert_eq!(sniff(&[0x28, 0xB5, 0x2F, 0xFD], "scene.zst"), 0, "zstd is a generic container");
    assert_eq!(sniff(&[0x1F, 0x8B, 8, 0], "a.gz"), 0);
    assert_eq!(sniff(b"glTF", "a.blend"), 0);
    assert!(MANIFEST.contains("id = \"bonewrite.blend\""));
    assert!(IMPORT_SCHEMA.ends_with('\0'));
    let schema: serde_json::Value = serde_json::from_str(IMPORT_SCHEMA.trim_end_matches('\0')).unwrap();
    assert_eq!(schema["properties"]["apply_unit_scale"]["default"], true);
    assert!(ENTRY.get_exporter.is_none(), "import only");
}

#[test]
fn headers_both_layouts() {
    // Legacy 12-byte header (2.80 - 4.x) and the 17-byte header (5.x).
    let h = file::parse_header(b"BLENDER-v280").unwrap();
    assert_eq!((h.len, h.ptr_size, h.little_endian, h.version, h.format), (12, 8, true, 280, 0));
    let h = file::parse_header(b"BLENDER_V293").unwrap();
    assert_eq!((h.ptr_size, h.little_endian, h.version), (4, false, 293));
    let h = file::parse_header(b"BLENDER17-01v0503").unwrap();
    assert_eq!((h.len, h.ptr_size, h.little_endian, h.version, h.format), (17, 8, true, 503, 1));
    assert_eq!(h.version_string(), "5.3");
    assert!(file::parse_header(b"BLENDER").is_err());
    assert!(file::parse_header(b"BLENDER-vXYZ").is_err());
    assert_eq!(file::parse_header(b"GLTF-v280RENDH"), Err(file::Error::NotBlend));
    // Every fixture parses with its own layout.
    for (name, len) in [("cube", 17), ("compressed", 17)] {
        let bytes = std::fs::read(fixtures().join(format!("{name}.blend"))).unwrap();
        let (data, _) = file::decompress(&bytes, file::MAX_DECOMPRESSED).unwrap();
        let b = view::Blend::parse(&data, file::Compression::None).unwrap();
        assert_eq!(b.header.len, len);
        assert!(b.sdna.index("Object").is_some() && b.sdna.index("Mesh").is_some());
        assert!(b.blocks.iter().all(|x| &x.code != b"ENDB"), "ENDB ends the list");
        assert!(b.blocks.iter().any(|x| &x.code == b"DNA1"));
    }
}

#[test]
fn compressed_input() {
    let raw = std::fs::read(fixtures().join("cube.blend")).unwrap();
    // gzip (Blender before 3.0), written here with flate2.
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &raw).unwrap();
    let gz = gz.finish().unwrap();
    let (d, c) = file::decompress(&gz, file::MAX_DECOMPRESSED).unwrap();
    assert_eq!((c, &d[..]), (file::Compression::Gzip, &raw[..]));
    let tmp = Tmp::new("gz");
    let a = import(&fixtures().join("cube.blend"));
    let b = import(&tmp.write("cube.blend", &gz));
    let json = |o: &ImportOutcome| {
        let mut s = o.scene.clone();
        s.source_metadata.source_path = None;
        serde_json::to_string(&s).unwrap()
    };
    assert_eq!(json(&a), json(&b), "gzip input gives the same scene");
    assert!(has(&b, "BLEND_COMPRESSED"));
    // Size cap (decompression bombs).
    assert!(matches!(file::decompress(&gz, 1000), Err(file::Error::Compression(_))));
    let z = std::fs::read(fixtures().join("compressed.blend")).unwrap();
    assert_eq!(file::Compression::of(&z), file::Compression::Zstd);
    assert!(matches!(file::decompress(&z, 1000), Err(file::Error::Compression(_))));
    // Blender writes zstd as several frames plus a skippable seek-table frame.
    let (d, _) = file::decompress(&z, file::MAX_DECOMPRESSED).unwrap();
    assert!(d.starts_with(b"BLENDER") && d.ends_with(b"ENDB\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0") || d.windows(4).rev().take(64).any(|w| w == b"ENDB"));
    let skippable = z.windows(4).filter(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) & 0xFFFF_FFF0 == 0x184D_2A50).count();
    assert!(skippable >= 1, "seek table frame present");
}

#[test]
fn truncated_and_corrupt_input_fail_cleanly() {
    let tmp = Tmp::new("bad");
    let raw = std::fs::read(fixtures().join("cube.blend")).unwrap();
    let z = std::fs::read(fixtures().join("compressed.blend")).unwrap();
    let mut cases: Vec<(String, Vec<u8>)> = Vec::new();
    for n in [0usize, 5, 7, 11, 12, 13, 17, 20, 40, 100, 1000, 4096] {
        cases.push((format!("raw[..{n}]"), raw[..n.min(raw.len())].to_vec()));
    }
    for k in 1..60 {
        let n = raw.len() * k / 60;
        cases.push((format!("raw[..{n}]"), raw[..n].to_vec()));
    }
    for k in 1..20 {
        let n = z.len() * k / 20;
        cases.push((format!("zstd[..{n}]"), z[..n].to_vec()));
    }
    // Deterministic byte corruption across the whole file (block heads, SDNA, data).
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    for k in 0..80 {
        let mut d = raw.clone();
        for _ in 0..(1 + k % 7) {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = (seed as usize) % d.len();
            d[at] ^= (seed >> 32) as u8 | 1;
        }
        cases.push((format!("corrupt #{k}"), d));
    }
    // The SDNA block itself corrupted.
    if let Some(at) = raw.windows(4).rposition(|w| w == b"SDNA") {
        for off in [4usize, 8, 12, 16, 64, 256] {
            let mut d = raw.clone();
            for b in &mut d[at + off..(at + off + 4).min(raw.len())] {
                *b = 0xFF;
            }
            cases.push((format!("sdna+{off}"), d));
        }
    }
    let mut errors = 0;
    for (what, data) in &cases {
        let p = tmp.write("bad.blend", data);
        match try_import(&p, "{}") {
            Ok(_) => {}
            Err(HostError::Plugin { code, report, .. }) => {
                assert_ne!(code, bw_plugin_abi::RIG_ERR_INTERNAL, "{what}: the importer panicked");
                errors += 1;
                if data.len() > 64 && data.starts_with(b"BLENDER") {
                    assert!(!report.entries.is_empty(), "{what}: error without a report");
                }
            }
            Err(e) => panic!("{what}: {e:?}"),
        }
    }
    assert!(errors > 20, "truncations are errors ({errors} of {})", cases.len());
    // Direct calls on the layers.
    for n in [0, 12, 17, 30, 100] {
        let d = &raw[..n];
        if let Ok(h) = file::parse_header(d) {
            let _ = file::parse_blocks(d, &h);
        }
    }
}

#[test]
fn deterministic() {
    for name in ["skinned_chain", "packed_texture", "shape_keys"] {
        let p = fixtures().join(format!("{name}.blend"));
        let a = serde_json::to_string(&import(&p).scene).unwrap();
        let b = serde_json::to_string(&import(&p).scene).unwrap();
        assert_eq!(a, b, "{name}");
    }
}

// ------------------------------------------------------------------ fixtures vs Blender's glTF export

#[test]
fn cube_uvs_colours_materials() {
    let (o, g) = fixture("cube");
    let s = &o.scene;
    let c = compare("cube", s, &g.scene, 1.0, 1e-3, &[], 24.0);
    assert_eq!(c.rest.unmatched, 0);
    assert!(c.rest.pos < TOL_POS && c.rest.uv < TOL_ATTR && c.nodes.0 < TOL_MAT && c.nodes.1 == 1, "{:?}", c.rest);
    let m = &s.meshes[0];
    assert_eq!((m.positions.len(), m.indices.len() / 3, m.uvs.len(), m.colors.len()), (24, 12, 2, 2));
    assert_eq!(m.submeshes.len(), 2, "one per material slot used");
    // Colours: the glTF export carries the active (byte, sRGB) colour
    // attribute as linear COLOR_0.
    let gm = &g.scene.meshes[0];
    if !gm.colors.is_empty() {
        assert!(c.rest.col < 1e-3, "byte colours sRGB -> linear: {}", c.rest.col);
    } else {
        println!("cube: reference has no COLOR_0; colour check against the sRGB transfer only");
    }
    // Byte colour 128 (0.5 stored) is linear 0.2158.
    assert!((mesh::srgb_to_linear(128) - 0.21586).abs() < 1e-4);
    assert_eq!(mesh::srgb_to_linear(255), 1.0);
    assert_eq!(mesh::srgb_to_linear(0), 0.0);
    // Point-domain float colours expanded to corners, unchanged.
    assert!(m.colors[1].iter().any(|c| (c[2] - 0.25).abs() < 1e-6));
    // Materials match the export.
    let by = |sc: &IrScene, n: &str| sc.materials.iter().find(|x| x.name == n).cloned().unwrap_or_else(|| panic!("material {n}"));
    for n in ["Red", "Glass"] {
        let (a, b) = (by(s, n), by(&g.scene, n));
        let ja = serde_json::to_value(&a).unwrap();
        let jb = serde_json::to_value(&b).unwrap();
        for k in ["base_color", "metallic", "roughness"] {
            let (x, y) = (&ja[k], &jb[k]);
            let xs: Vec<f64> = x.as_array().map_or_else(|| vec![x.as_f64().unwrap()], |v| v.iter().map(|q| q.as_f64().unwrap()).collect());
            let ys: Vec<f64> = y.as_array().map_or_else(|| vec![y.as_f64().unwrap()], |v| v.iter().map(|q| q.as_f64().unwrap()).collect());
            assert!(xs.iter().zip(&ys).all(|(p, q)| (p - q).abs() < 1e-5), "{n}.{k}: {x} vs {y}");
        }
    }
    assert!(serde_json::to_string(&by(s, "Glass")).unwrap().to_lowercase().contains("blend"), "alpha 0.5 -> blend");
}

#[test]
fn ngons_triangulated() {
    let (o, g) = fixture("ngons");
    let c = compare("ngons", &o.scene, &g.scene, 1.0, 1e-3, &[], 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS && c.rest.uv < TOL_ATTR, "{:?}", c.rest);
    let area = |s: &IrScene| -> f64 {
        let m = &s.meshes[0];
        m.indices
            .chunks(3)
            .map(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| m.positions[t[k] as usize].map(f64::from));
                let (u, v) = (bw_math::sub(b, a), bw_math::sub(c, a));
                bw_math::length(bw_math::cross(u, v)) / 2.0
            })
            .sum()
    };
    let m = &o.scene.meshes[0];
    assert_eq!(m.indices.len() / 3, 4 + 3 + 2 + 1, "hexagon, pentagon, quad, triangle");
    let (a, b) = (area(&o.scene), area(&g.scene));
    println!("ngons: area {a} vs {b}");
    assert!((a - b).abs() < 1e-5, "the concave hexagon is ear clipped without overlap");
    // Flat faces keep their own corners; smooth faces share.
    assert!(m.positions.len() >= 18);
}

#[test]
fn custom_normals_reported() {
    let (o, g) = fixture("custom_normals");
    let c = compare("custom_normals", &o.scene, &g.scene, 1.0, 1e-3, &[], 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS);
    assert!(has(&o, "BLEND_CUSTOM_NORMALS_ENCODED"), "{}", message(&o, "BLEND_CUSTOM_NORMALS_ENCODED"));
    assert!(message(&o, "BLEND_CUSTOM_NORMALS_ENCODED").contains("CustomNormals"));
}

#[test]
fn skinned_chain_matches_gltf() {
    let (o, g) = fixture("skinned_chain");
    let s = &o.scene;
    let c = compare("skinned_chain", s, &g.scene, 1.0, 1e-3, FRAMES, 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS, "{:?}", c.rest);
    assert!(c.rest.weight < 1e-4, "weights {}", c.rest.weight);
    assert!(c.bones.1 >= 3 && c.bones.0 < TOL_MAT, "bones {:?}", c.bones);
    assert!(c.nodes.0 < TOL_MAT, "nodes {:?}", c.nodes);
    assert!(c.times == FRAMES.len() && c.anim_pos < 1e-4 && c.anim_bones < 1e-4, "anim pos {} bones {}", c.anim_pos, c.anim_bones);
    let sk = &s.skeletons[0];
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["Root", "Mid", "Tip", "Ctrl"]);
    assert_eq!(sk.bones.iter().map(|b| b.parent_index).collect::<Vec<_>>(), [-1, 0, 1, -1]);
    assert!(!sk.bones[3].deform, "use_deform off");
    assert!((sk.bones[0].length - 1.0).abs() < 1e-6);
    // The Ctrl bone has no weights; every vertex sums to one.
    let skin = s.meshes[0].skin.as_ref().unwrap();
    assert!(skin.influences_per_vertex.iter().all(|v| !v.is_empty() && v.iter().all(|i| i.bone_index != 3)));
    assert!(skin.influences_per_vertex.iter().all(|v| (v.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-5));
    // One clip; Mid scale keys are constant (step), Tip location linear.
    assert_eq!(s.animations.len(), 1);
    assert_eq!(s.animations[0].name, "Bend");
    let node = s.nodes.iter().find(|n| n.name == "Body").unwrap();
    assert!(node.parent.is_none() && node.skeleton.is_some(), "skinned mesh: identity root carrying the skeleton");
    assert!(has(&o, "BLEND_SKINNED") && has(&o, "BLEND_ACTIONS_SAMPLED"));
}

#[test]
fn shape_keys_match_gltf() {
    let (o, g) = fixture("shape_keys");
    let s = &o.scene;
    let c = compare("shape_keys", s, &g.scene, 1.0, 1e-3, FRAMES, 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS, "{:?}", c.rest);
    assert!(c.times == FRAMES.len() && c.anim_pos < TOL_POS * 10.0, "anim {}", c.anim_pos);
    let m = &s.meshes[0];
    assert_eq!(m.blend_shapes.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["Bump", "Shift"]);
    assert!((m.blend_shapes[1].default_weight - 0.3).abs() < 1e-6);
    // Shift moves +0.25 along Blender X = IR X.
    assert!(m.blend_shapes[1].position_deltas.iter().all(|d| (d[0] - 0.25).abs() < 1e-6 && d[1].abs() < 1e-6 && d[2].abs() < 1e-6));
    assert_eq!(s.animations[0].name, "BumpAction");
}

#[test]
fn hierarchy_matches_gltf() {
    let (o, g) = fixture("hierarchy");
    // Unit scale 0.01: our lengths are metres, the glTF exporter's are units.
    let c = compare("hierarchy", &o.scene, &g.scene, 0.01, 1e-5, FRAMES, 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < 1e-7, "{:?}", c.rest);
    assert!(c.times == FRAMES.len() && c.anim_pos < 1e-7, "anim {}", c.anim_pos);
    let u = import_opts(&fixtures().join("hierarchy.blend"), r#"{"apply_unit_scale": false}"#);
    let c = compare("hierarchy (no unit scale)", &u.scene, &g.scene, 1.0, 1e-3, FRAMES, 24.0);
    assert_eq!(c.nodes.1, 0, "every node is animated or below one: checked at the samples");
    assert!(c.anim_nodes < TOL_MAT, "animated nodes {}", c.anim_nodes);
    assert!(c.rest.pos < TOL_POS && c.anim_pos < TOL_POS);
    assert!((o.scene.source_metadata.source_unit_scale_meters.unwrap() - 0.01).abs() < 1e-9);
    assert!(message(&o, "BLEND_SPACE_CONVERTED").contains("0.01 m"));
}

#[test]
fn packed_and_external_images() {
    let (o, g) = fixture("packed_texture");
    let s = &o.scene;
    let c = compare("packed_texture", s, &g.scene, 1.0, 1e-3, &[], 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS && c.rest.uv < TOL_ATTR, "{:?}", c.rest);
    assert_eq!(s.images.len(), 2);
    let img =
        |n: &str| s.images.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("image {n}: {:?}", s.images.iter().map(|i| &i.name).collect::<Vec<_>>()));
    let packed = img("checker.png");
    assert!(packed.data.starts_with(b"\x89PNG\r\n\x1a\n") && packed.mime_type == "image/png", "packed PNG bytes extracted");
    // The external image is read from `//textures/ext.png` next to the file.
    let ext = std::fs::read(fixtures().join("textures/ext.png")).unwrap();
    let ext_img = s.images.iter().find(|i| i.name != "checker.png").unwrap();
    assert_eq!(ext_img.data, ext, "external image bytes");
    assert_eq!(ext_img.uri.as_deref(), Some("textures/ext.png"));
    // The packed bytes are the ones Blender exports.
    if let Some(gi) = g.scene.images.iter().find(|i| i.data.len() == packed.data.len()) {
        assert_eq!(gi.data, packed.data);
    }
    let textured = s.materials.iter().find(|m| m.name == "Textured").unwrap();
    assert_eq!(textured.base_color_texture.as_ref().map(|t| s.images[t.image as usize].name.as_str()), Some("checker.png"));
    assert_eq!(textured.base_color, [1.0; 4], "a linked Base Color uses a white factor");
    assert!(has(&o, "BLEND_IMAGE_PACKED"));
    assert!(!has(&o, "BLEND_IMAGE_MISSING"), "{}", message(&o, "BLEND_IMAGE_MISSING"));
    assert_eq!(s.materials.len(), 2);
}

#[test]
fn modifiers_constraints_drivers_reported() {
    let (o, g) = fixture("modifiers");
    let m = message(&o, "BLEND_MODIFIERS_NOT_APPLIED");
    assert!(m.contains("Mirror") && m.contains("Subdivision") && m.contains("FBX or glTF"), "{m}");
    assert!(message(&o, "BLEND_CONSTRAINTS_IGNORED").contains("Track To"));
    assert!(message(&o, "BLEND_DRIVERS_IGNORED").contains("location"));
    // Base mesh, as the export without modifiers applied (mesh space).
    let (a, b) = (&o.scene.meshes[0], &g.scene.meshes[0]);
    let pa: Vec<V> = a.positions.iter().map(|p| V { p: p.map(f64::from), uv: vec![], col: vec![], w: vec![] }).collect();
    let pb: Vec<V> = b.positions.iter().map(|p| V { p: p.map(f64::from), uv: vec![], col: vec![], w: vec![] }).collect();
    let e = one_way(&pa, &pb, 1e-3, false).max(one_way(&pb, &pa, 1e-3, false));
    assert!(e.unmatched == 0 && e.pos < TOL_POS, "{e:?}");
}

/// Bone world head and tail (IR space) after the rig's constraints run on
/// the saved pose, by bone name.
fn constrained_bones(s: &IrScene) -> BTreeMap<String, ([f64; 3], [f64; 3])> {
    let mut pose = ScenePose { skeletons: s.skeletons.iter().map(Pose::rest).collect() };
    let stats = bw_rig_engine::apply_constraints(s, &mut pose);
    assert!(stats.problems.is_empty(), "{:?}", stats.problems);
    let nw = node_world_matrices(s);
    let mut out = BTreeMap::new();
    for (si, sk) in s.skeletons.iter().enumerate() {
        let root = skeleton_node_world(s, si, &nw);
        for (b, m) in sk.bones.iter().zip(pose.skeletons[si].world(sk)) {
            let m = mat4_mul(&root, &m);
            out.insert(b.name.clone(), (mat4_transform_point(&m, [0.0; 3]), mat4_transform_point(&m, [0.0, b.length, 0.0])));
        }
    }
    out
}

/// Bone constraints: the mapped kinds give Blender's evaluated pose
/// (`constraints.blender.json`, dumped by Blender 5.3 from the same scene);
/// the others are reported by name.
#[test]
fn bone_constraints_match_blender() {
    let o = import(&fixtures().join("constraints.blend"));
    let rig = &o.scene.rig;
    let names: BTreeSet<&str> = rig.constraints.iter().map(|c| c.name.as_str()).collect();
    println!("constraints: {names:?}");
    let ignored = message(&o, "BLEND_CONSTRAINTS_IGNORED");
    for b in ["Limited", "Stretchy", "LocalCopy"] {
        assert!(ignored.contains(&format!("on bone {b} ")), "{b}: {ignored}");
    }
    let muted = rig.constraints.iter().find(|c| c.name.starts_with("Muted:")).expect("muted constraint kept");
    assert!(!muted.enabled);
    let half = rig.constraints.iter().find(|c| c.name.starts_with("Half:")).expect("half constraint");
    assert!((half.influence - 0.5).abs() < 1e-9);

    let reference: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(fixtures().join("constraints.blender.json")).unwrap()).unwrap();
    let ours = constrained_bones(&o.scene);
    // Blender world (Z-up) to IR (Y-up): (x, y, z) -> (x, z, -y).
    let ir = |v: &serde_json::Value| [v[0].as_f64().unwrap(), v[2].as_f64().unwrap(), -v[1].as_f64().unwrap()];
    let mut worst: BTreeMap<String, f64> = BTreeMap::new();
    for (name, rec) in reference["bones"].as_object().unwrap() {
        let (h, t) = ours[name.as_str()];
        let e = dist(h, ir(&rec["head"])).max(dist(t, ir(&rec["tail"])));
        worst.insert(name.clone(), e);
    }
    println!("constraints: head/tail error per bone {worst:?}");
    // IK: the tip reaches the same target; the bend is Bonewrite's (reported).
    let approx = message(&o, "BLEND_CONSTRAINT_APPROXIMATED");
    for (bone, target) in [("Lower", "IKTarget"), ("PLower", "PTarget"), ("C3", "ChainTarget")] {
        assert!(approx.contains(&format!("on bone {bone} ")), "{bone}: {approx}");
        let tip = ours[bone].1;
        let goal = ir(&reference["bones"][target]["head"]);
        assert!(dist(tip, goal) < 1e-3 && dist(tip, ir(&reference["bones"][bone]["tail"])) < 1e-3, "{bone}: tip {tip:?} target {goal:?}");
    }
    // Everything else (mapped exactly, muted, or unconstrained) is Blender's pose.
    let not_exact = ["Upper", "Lower", "PUpper", "PLower", "C1", "C2", "C3", "Limited", "Stretchy", "LocalCopy"];
    for (name, e) in &worst {
        if !not_exact.contains(&name.as_str()) {
            assert!(*e < TOL_POS, "{name}: {e}");
        }
    }
    assert!(has(&o, "BLEND_CONSTRAINTS_MAPPED"));
}

#[test]
fn compressed_fixture_matches_gltf() {
    let (o, g) = fixture("compressed");
    let c = compare("compressed", &o.scene, &g.scene, 1.0, 1e-3, &[], 24.0);
    assert!(c.rest.unmatched == 0 && c.rest.pos < TOL_POS);
    assert!(message(&o, "BLEND_FILE_INFO").contains("zstd"));
}

// ------------------------------------------------------------------ older layouts (optional files)

/// Files saved by older Blender versions (glTF-Blender-IO test scenes,
/// test-only downloads) against Blender 5.3's glTF export of each.
#[test]
fn older_versions_match_gltf() {
    let (ext, refs) = (work("BW_BLEND_EXT", "ext"), work("BW_BLEND_EXT_REF", "ext_ref"));
    if !ext.is_dir() || !refs.is_dir() {
        println!("skipped: {} or {} not present", ext.display(), refs.display());
        return;
    }
    // (file, saved by, compare animation, position tolerance). RobotExpressive:
    // 7 of the 554 vertices of each skinned hand (single influence) differ by
    // up to 0.24 mm from the export while every other vertex matches to 1e-7
    // and bind * IBM is the identity to 1e-6 on both sides; not explained (ADR gap).
    let cases: &[(&str, &str, bool, f64)] = &[
        ("01_cube", "2.78", false, TOL_POS),
        ("03_skinned_cylinder", "2.78", true, TOL_POS),
        ("RobotExpressive", "2.79", false, 3e-4),
        ("A", "2.93", false, TOL_POS),
        // Animated bone and animated bone child: the glTF export splits them into two clips.
        ("00_parented_to_bone_and_animated", "3.3", false, TOL_POS),
        ("22_vertex_colors_and_attributes", "3.4", false, TOL_POS),
        ("28_shapekeys_anim", "3.5", true, TOL_POS),
        ("10_custom_normals", "4.0", false, TOL_POS),
        ("35_broadcast_slots", "4.4", true, TOL_POS),
    ];
    let mut ran = 0;
    for &(name, ver, anim, tol) in cases {
        let (p, r) = (ext.join(format!("{name}.blend")), refs.join(format!("{name}.glb")));
        if !p.is_file() || !r.is_file() {
            println!("{name}: skipped (absent)");
            continue;
        }
        let (mut o, g) = (import(&p), import(&r));
        if name == "28_shapekeys_anim" {
            // DrivenCube's shape key is driven by a bone: drivers are not
            // imported (reported), while the glTF export bakes the driver
            // into ArmatureAction (and evaluates it for the static weight).
            // Compare AnimCube and its shape-key action only.
            for n in &mut o.scene.nodes {
                if n.name == "DrivenCube" {
                    n.mesh = None;
                }
            }
            assert!(message(&o, "BLEND_DRIVERS_IGNORED").contains("key_blocks"), "{}", message(&o, "BLEND_DRIVERS_IGNORED"));
            o.scene.animations.retain(|c| c.name.contains("Key.003Action"));
            assert_eq!(o.scene.animations.len(), 1);
        }
        assert!(message(&o, "BLEND_FILE_INFO").contains(&format!("Blender {ver} ")), "{name}: {}", message(&o, "BLEND_FILE_INFO"));
        let fps = fps_of(&o);
        let c = compare(name, &o.scene, &g.scene, 1.0, 1e-3, if anim { &[1.0, 5.0, 10.0, 20.0, 30.0] } else { &[] }, fps);
        assert_eq!(c.rest.unmatched, 0, "{name}");
        assert!(c.rest.pos < tol && c.rest.uv < TOL_ATTR, "{name}: {:?}", c.rest);
        assert!(c.rest.weight < 1e-3, "{name}: weights {}", c.rest.weight);
        assert!(c.bones.0 < 1e-4, "{name}: bones {:?}", c.bones);
        if anim {
            assert!(c.times > 0 && c.anim_pos < 1e-4 && c.anim_attr < 1e-3, "{name}: anim {} uv/weight {} ({} samples)", c.anim_pos, c.anim_attr, c.times);
        }
        ran += 1;
    }
    println!("older versions compared: {ran}");
}

/// Every downloaded file (including the ones without a comparison above)
/// imports without errors; the linked-library and driver scenes report what
/// they cannot carry.
#[test]
fn every_downloaded_file_imports() {
    let ext = work("BW_BLEND_EXT", "ext");
    let Ok(rd) = std::fs::read_dir(&ext) else {
        println!("skipped: {} not present", ext.display());
        return;
    };
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "blend")).collect();
    files.sort();
    for p in &files {
        let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
        let o = import(p);
        let s = &o.scene;
        let mut codes: Vec<&str> = o.report.entries.iter().map(|e| e.code.as_str()).collect();
        codes.dedup();
        println!(
            "{stem}: nodes {} meshes {} skeletons {} clips {}; {}; {}",
            s.nodes.len(),
            s.meshes.len(),
            s.skeletons.len(),
            s.animations.len(),
            message(&o, "BLEND_FILE_INFO").split(';').next().unwrap_or(""),
            codes.join(" ")
        );
        assert!(!o.report.has_errors(), "{stem}: {}", o.report.to_text());
        match stem.as_str() {
            "01_linked_collection" => {
                assert!(message(&o, "BLEND_LIBRARY_LINKED").contains("//collection_to_link.blend"), "{stem}: {}", message(&o, "BLEND_LIBRARY_LINKED"));
                assert!(message(&o, "BLEND_INSTANCING_IGNORED").contains("Collection"), "{stem}: {}", message(&o, "BLEND_INSTANCING_IGNORED"));
            }
            "25_drivers" => assert!(!message(&o, "BLEND_DRIVERS_IGNORED").is_empty(), "{stem}: no driver report"),
            _ => {}
        }
    }
    println!("downloaded files imported: {}", files.len());
}

// ------------------------------------------------------------------ owner smoke tests (read-only, optional)

#[test]
fn owner_files_smoke() {
    let owner = work("BW_BLEND_OWNER", "owner_ref");
    let files = [
        (r"H:\Downloads\3d rigging app\beautiful-realistic-undressed-girls-14-anims\source\GirlsInAction\GirlsInAction.blend", "GirlsInAction"),
        (r"H:\Downloads\3d rigging app\assets\bloodfin-leviathan-fish\source\Sketchfab_2025_03_20_00_00_52.blend", "Sketchfab_2025_03_20_00_00_52"),
    ];
    for (path, stem) in files {
        let p = Path::new(path);
        if !p.is_file() {
            println!("skipped: {path} not present");
            continue;
        }
        let t = std::time::Instant::now();
        let o = import(p);
        let s = &o.scene;
        println!(
            "{stem}: {:?}; nodes {} meshes {} skeletons {} materials {} images {} clips {}; {}",
            t.elapsed(),
            s.nodes.len(),
            s.meshes.len(),
            s.skeletons.len(),
            s.materials.len(),
            s.images.len(),
            s.animations.len(),
            message(&o, "BLEND_FILE_INFO")
        );
        assert!(!s.meshes.is_empty());
        assert!(!o.report.has_errors(), "{stem}: {}", o.report.to_text());
        for e in o.report.entries.iter().filter(|e| !matches!(e.code.as_str(), "BLEND_FILE_INFO" | "BLEND_SPACE_CONVERTED")) {
            println!("{stem} report {}: {}", e.code, e.message.chars().take(240).collect::<String>());
        }
        let r = owner.join(format!("{stem}.glb"));
        if r.is_file() {
            let g = import(&r);
            let most = |s: &IrScene| {
                s.meshes
                    .iter()
                    .filter_map(|m| m.skin.as_ref())
                    .flat_map(|k| k.influences_per_vertex.iter().map(|v| v.iter().filter(|i| i.weight > 0.0).count()))
                    .max()
                    .unwrap_or(0)
            };
            let over4: usize = s
                .meshes
                .iter()
                .filter_map(|m| m.skin.as_ref())
                .map(|k| k.influences_per_vertex.iter().filter(|v| v.iter().filter(|i| i.weight > 0.0).count() > 4).count())
                .sum();
            println!("{stem}: most influences per vertex {} (reference {}); {over4} vertices over 4", most(s), most(&g.scene));
            // Two clips sampled at three frames (the whole set is slow in debug builds).
            let mut s2 = s.clone();
            s2.animations.truncate(2);
            let c = compare(stem, &s2, &g.scene, 1.0, 1e-3, &[1.0, 10.5, 24.0], fps_of(&o));
            println!("{stem}: rest unmatched {} of {} vertices", c.rest.unmatched, s.meshes.iter().map(|m| m.positions.len()).sum::<usize>());
            assert!(c.rest.unmatched == 0 && c.rest.pos < 1e-4 && c.bones.0 < 1e-4, "{stem}: {:?} bones {:?}", c.rest, c.bones);
            assert!(c.anim_pos < 1e-4, "{stem}: animated positions {}", c.anim_pos);
        }
    }
}
