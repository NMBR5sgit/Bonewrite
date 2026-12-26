//! IR -> Alembic mesh cache (ADR-0065).
//!
//! The scene is evaluated the way the Studio previews it
//! (`app-ui/src/pose_mode.rs`, `PoseMode::preview`): `sample_clip`, then
//! `apply_constraints`, then `deform_mesh` (morph targets, then linear-blend
//! skinning) per mesh, at uniform times. Every sample is written to one
//! Ogawa archive ([`crate::ogawa_write`]):
//!
//! * each node is an `AbcGeom_Xform_v3` object with one matrix op (its
//!   local transform per sample; `.inherits` true);
//! * each mesh is an `AbcGeom_PolyMesh_v1` child of the node that carries
//!   it, holding the deformed points in the space the renderer draws them
//!   in (the carrying node's space, ADR-0012). Faces are the IR triangles
//!   with their corners reversed (Alembic winds clockwise); one Alembic
//!   point per IR vertex. `N` (face-varying, indexed: one value per vertex
//!   and sample, the corner indices stored once), `uv` (face-varying, indexed,
//!   V flipped back to Alembic's bottom-left origin), extra UV sets and
//!   colour sets in `.arbGeomParams`, `.selfBnds` per sample;
//! * submeshes become `AbcGeom_FaceSet_v1` children named after their
//!   material, which the importer turns back into submeshes and materials;
//! * the top object carries `.childBnds` (world-space bounds per sample).
//!
//! The skeleton, morph targets, rig data and materials are not written:
//! their effect is baked into the samples and each loss is reported with
//! counts. Output is byte-identical for identical input: no timestamps (the
//! archive has no `_ai_DateWritten`), fixed iteration order, and a
//! deterministic rig engine (ADR-0040).

use crate::archive::Pod;
use crate::ogawa_write::{Kind, Leaf, Obj, Prop, Writer, meta, sanitize};
use bw_ir::{IrAnimationClip, IrScene};
use bw_math::{IDENTITY, Mat4, mat4_mul, mat4_transform_point};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use bw_rig_engine::{Deformed, ScenePose, SkinCache, apply_constraints, deform_mesh, sample_clip};
use serde_json::Value as J;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub category: u32,
    pub severity: u32,
    pub code: &'static str,
    pub message: String,
}

fn issue(category: u32, severity: u32, code: &'static str, message: impl Into<String>) -> Issue {
    Issue { category, severity, code, message: message.into() }
}

/// `_ai_AlembicVersion` of written archives: who wrote it and which
/// layout it follows (this is not the Alembic library).
pub const GENERATOR: &str = concat!("Bonewrite Alembic writer ", env!("CARGO_PKG_VERSION"), " (Ogawa, Alembic 1.8 layout)");
/// Most samples one export may bake.
pub const MAX_FRAMES: usize = 100_000;
/// Frame rate used when the option is 0 and the clip's keys do not sit on
/// a whole frame rate.
pub const DEFAULT_FPS: f64 = 30.0;
/// Names quoted in one "names changed" message.
const MAX_LISTED: usize = 8;

// ------------------------------------------------------------------ options

/// Export options as validated (and defaulted) by the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExportOptions {
    /// Clip index to bake; -1 = rest pose.
    pub clip: i64,
    /// Samples per second; 0 = the clip's rate, else [`DEFAULT_FPS`].
    pub fps: f64,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { clip: 0, fps: 0.0 }
    }
}

impl ExportOptions {
    pub fn parse(json: &str) -> Self {
        let v: J = serde_json::from_str(json).unwrap_or(J::Null);
        let clip = v.get("clip").and_then(J::as_i64).unwrap_or(0);
        let fps = v.get("fps").and_then(J::as_f64).filter(|f| f.is_finite() && *f > 0.0).unwrap_or(0.0);
        Self { clip, fps }
    }
}

/// Export options schema (every property has a default, so `{}` is valid).
pub const EXPORT_SCHEMA: &str = concat!(
    "{\"type\":\"object\",\"additionalProperties\":false,\"properties\":{",
    "\"clip\":{\"type\":\"integer\",\"minimum\":-1,\"default\":0,\"description\":\"Animation clip baked into the mesh cache (index in the scene's clip list); -1 writes the rest pose as one sample. A scene without clips always writes one sample\"},",
    "\"fps\":{\"type\":\"number\",\"minimum\":0,\"maximum\":1000,\"default\":0,\"description\":\"Samples per second (uniform time sampling); 0 uses the clip's frame rate when its keys sit on whole frames, else 30\"}",
    "}}\0"
);

// ------------------------------------------------------------------ names

/// Sibling names: `/` and NUL are replaced, empty names get a fallback,
/// duplicates a numeric suffix. Changes are counted for the report.
#[derive(Default)]
struct Renames {
    changed: usize,
    examples: Vec<String>,
}

impl Renames {
    fn unique(&mut self, used: &mut BTreeSet<String>, raw: &str, fallback: &str) -> String {
        let mut base: String = raw.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect();
        if base.is_empty() {
            base = fallback.to_string();
        }
        let mut name = base.clone();
        let mut k = 1u32;
        while used.contains(&name) {
            name = format!("{base}_{k}");
            k += 1;
        }
        if name != raw {
            self.changed += 1;
            if self.examples.len() < MAX_LISTED {
                self.examples.push(format!("'{raw}' -> '{name}'"));
            }
        }
        used.insert(name.clone());
        name
    }
}

// ------------------------------------------------------------------ plan

/// A mesh's faces and attributes as written (independent of the pose).
struct MeshPlan {
    mi: usize,
    /// Corner vertex indices, three per face, already clockwise.
    corners: Vec<u32>,
    normals: bool,
    uvs: Vec<usize>,
    colors: Vec<usize>,
    /// (name, face numbers)
    face_sets: Vec<(String, Vec<i32>)>,
    cache: Option<SkinCache>,
}

enum Tree {
    /// `xf` indexes [`Plan::xforms`].
    X { xf: usize, name: String, kids: Vec<Tree> },
    /// `inst` indexes [`Plan::instances`].
    M { inst: usize, name: String },
}

struct Plan {
    meshes: Vec<MeshPlan>,
    /// (node, parent xform), parents first.
    xforms: Vec<(usize, Option<usize>)>,
    /// (mesh plan, carrying xform)
    instances: Vec<(usize, Option<usize>)>,
    roots: Vec<Tree>,
}

fn plan_mesh(sc: &IrScene, mi: usize, issues: &mut Vec<Issue>, renames: &mut Renames) -> Option<MeshPlan> {
    let m = &sc.meshes[mi];
    let nv = m.positions.len();
    let label = if m.name.is_empty() { format!("mesh {mi}") } else { format!("mesh '{}'", m.name) };
    let ntri = m.indices.len() / 3;
    let mut kept: Vec<usize> = Vec::with_capacity(ntri);
    for t in 0..ntri {
        if m.indices[3 * t..3 * t + 3].iter().all(|&v| (v as usize) < nv) {
            kept.push(t);
        }
    }
    let bad = ntri - kept.len() + usize::from(!m.indices.len().is_multiple_of(3));
    if bad > 0 {
        issues.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "ABC_FACES_DROPPED",
            format!("{label}: {bad} triangle(s) with an out-of-range or incomplete index list are not written"),
        ));
    }
    if kept.is_empty() {
        issues.push(issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_MESH_EMPTY", format!("{label}: no valid triangles; the mesh is not written")));
        return None;
    }
    let mut corners = Vec::with_capacity(kept.len() * 3);
    for &t in &kept {
        corners.extend([m.indices[3 * t + 2], m.indices[3 * t + 1], m.indices[3 * t]]);
    }
    let mut dropped_attr: Vec<String> = Vec::new();
    let normals = !m.normals.is_empty() && m.normals.len() == nv;
    if !m.normals.is_empty() && !normals {
        dropped_attr.push("normals".into());
    }
    let uvs: Vec<usize> = (0..m.uvs.len()).filter(|&s| m.uvs[s].len() == nv).collect();
    for s in (0..m.uvs.len()).filter(|s| !uvs.contains(s)) {
        dropped_attr.push(format!("UV set {s}"));
    }
    let colors: Vec<usize> = (0..m.colors.len()).filter(|&s| m.colors[s].len() == nv).collect();
    for s in (0..m.colors.len()).filter(|s| !colors.contains(s)) {
        dropped_attr.push(format!("colour set {s}"));
    }
    if !dropped_attr.is_empty() {
        issues.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "ABC_ATTRIBUTE_DROPPED",
            format!("{label}: {} not written: the value count does not match the {nv} vertices", dropped_attr.join(", ")),
        ));
    }

    // Face sets: one per material (or per submesh without one), in order of
    // first appearance; face numbers follow the written faces.
    let mut face_of_tri: Vec<Option<i32>> = vec![None; ntri];
    for (f, &t) in kept.iter().enumerate() {
        face_of_tri[t] = i32::try_from(f).ok();
    }
    let mut assigned = vec![false; ntri];
    let mut keys: Vec<(Option<u32>, usize)> = Vec::new();
    let mut sets: Vec<(String, Vec<i32>)> = Vec::new();
    let mut used = BTreeSet::new();
    for (k, sm) in m.submeshes.iter().enumerate() {
        let (start, end) = (sm.start as usize, sm.start as usize + sm.count as usize);
        let key = match sm.material {
            Some(mat) if (mat as usize) < sc.materials.len() => (Some(mat), 0),
            _ => (None, k),
        };
        let g = match keys.iter().position(|x| *x == key) {
            Some(g) => g,
            None => {
                let raw = match key.0 {
                    Some(mat) => sc.materials[mat as usize].name.clone(),
                    None => format!("submesh_{k}"),
                };
                let name = renames.unique(&mut used, &raw, &format!("material_{}", keys.len()));
                keys.push(key);
                sets.push((name, Vec::new()));
                keys.len() - 1
            }
        };
        for t in start.div_ceil(3)..end.min(m.indices.len()) / 3 {
            if !assigned[t]
                && let Some(f) = face_of_tri[t]
            {
                assigned[t] = true;
                sets[g].1.push(f);
            }
        }
    }
    for s in &mut sets {
        s.1.sort_unstable();
    }
    sets.retain(|s| !s.1.is_empty());
    let cache = m.skin.as_ref().and_then(|skin| sc.skeleton(skin.skeleton).map(|sk| SkinCache::new(skin, nv, sk.bones.len())));
    if let Some(c) = &cache {
        let s = c.stats;
        if s.unweighted > 0 {
            issues.push(issue(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_SKIN_UNWEIGHTED",
                format!("{label}: {} vertex(es) without a usable skin weight keep their bind position", s.unweighted),
            ));
        }
        if s.invalid_influences > 0 {
            issues.push(issue(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_SKIN_INFLUENCES_IGNORED",
                format!("{label}: {} influence(s) with a missing bone or a non-positive weight are ignored", s.invalid_influences),
            ));
        }
        if s.renormalized > 0 {
            issues.push(issue(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "ABC_SKIN_RENORMALIZED",
                format!("{label}: {} vertex weight set(s) normalised to sum to 1 for the bake", s.renormalized),
            ));
        }
    } else if m.skin.is_some() {
        issues.push(issue(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "ABC_SKIN_UNRESOLVED",
            format!("{label}: the skin names a missing skeleton; the mesh is written undeformed"),
        ));
    }
    Some(MeshPlan { mi, corners, normals, uvs, colors, face_sets: sets, cache })
}

fn plan(sc: &IrScene) -> (Plan, Vec<Issue>) {
    let mut issues = Vec::new();
    let mut renames = Renames::default();
    let mut meshes = Vec::new();
    let mut plan_of: Vec<Option<usize>> = vec![None; sc.meshes.len()];
    for (mi, slot) in plan_of.iter_mut().enumerate() {
        if let Some(p) = plan_mesh(sc, mi, &mut issues, &mut renames) {
            *slot = Some(meshes.len());
            meshes.push(p);
        }
    }

    // Node hierarchy (parents by id; a cycle is cut at its first node).
    let n = sc.nodes.len();
    let index_of = |id: u32| sc.nodes.iter().position(|x| x.id == id);
    let parent: Vec<Option<usize>> = sc.nodes.iter().map(|x| x.parent.and_then(index_of)).collect();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots: Vec<usize> = Vec::new();
    for (i, &pa) in parent.iter().enumerate() {
        match pa {
            Some(p) if p != i => kids[p].push(i),
            _ => roots.push(i),
        }
    }
    let mut p = Plan { meshes, xforms: Vec::new(), instances: Vec::new(), roots: Vec::new() };
    let mut seen = vec![false; n];
    let mut used_root = BTreeSet::new();
    let mut carried = vec![0usize; sc.meshes.len()];
    let mut cycles = 0usize;
    let mut start = 0usize;
    let mut queue = roots.clone();
    loop {
        for r in std::mem::take(&mut queue) {
            if seen[r] {
                continue;
            }
            let t = build_tree(sc, r, None, &kids, &plan_of, &mut seen, &mut p, &mut used_root, &mut renames, &mut carried);
            p.roots.push(t);
        }
        // Nodes in a parent cycle are reached from no root.
        while start < n && seen[start] {
            start += 1;
        }
        if start == n {
            break;
        }
        cycles += 1;
        queue.push(start);
    }
    if cycles > 0 {
        issues.push(issue(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "ABC_NODE_CYCLE",
            format!("{cycles} node parent cycle(s) cut: the first node of each is written as a root"),
        ));
    }
    let mut unplaced = 0usize;
    for (mi, slot) in plan_of.iter().enumerate() {
        if let Some(mp) = *slot
            && carried[mi] == 0
        {
            unplaced += 1;
            let inst = p.instances.len();
            p.instances.push((mp, None));
            let name = renames.unique(&mut used_root, &sc.meshes[mi].name, &format!("mesh_{mi}"));
            p.roots.push(Tree::M { inst, name });
        }
    }
    if unplaced > 0 {
        issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "ABC_MESH_UNPLACED",
            format!("{unplaced} mesh(es) carried by no node are written at the archive root (identity transform)"),
        ));
    }
    let shared = carried.iter().filter(|&&c| c > 1).count();
    if shared > 0 {
        issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "ABC_MESH_INSTANCES",
            format!("{shared} mesh(es) carried by several nodes are written under each node (identical samples are stored once)"),
        ));
    }
    if renames.changed > 0 {
        issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "ABC_NAMES_CHANGED",
            format!(
                "{} object name(s) changed (Alembic names cannot be empty or contain '/', and siblings must differ): {}{}",
                renames.changed,
                renames.examples.join(", "),
                if renames.changed > renames.examples.len() { ", ..." } else { "" }
            ),
        ));
    }
    issues.extend(scene_issues(sc, &p));
    (p, issues)
}

#[allow(clippy::too_many_arguments)]
fn build_tree(
    sc: &IrScene,
    i: usize,
    parent_xf: Option<usize>,
    kids: &[Vec<usize>],
    plan_of: &[Option<usize>],
    seen: &mut [bool],
    p: &mut Plan,
    used: &mut BTreeSet<String>,
    renames: &mut Renames,
    carried: &mut [usize],
) -> Tree {
    seen[i] = true;
    let node = &sc.nodes[i];
    let name = renames.unique(used, &node.name, &format!("node_{i}"));
    let xf = p.xforms.len();
    p.xforms.push((i, parent_xf));
    let mut out = Vec::new();
    let mut used_here = BTreeSet::new();
    if let Some(mi) = node.mesh.and_then(|id| sc.meshes.iter().position(|m| m.id == id)) {
        carried[mi] += 1;
        if let Some(mp) = plan_of[mi] {
            let inst = p.instances.len();
            p.instances.push((mp, Some(xf)));
            let mname = renames.unique(&mut used_here, &sc.meshes[mi].name, &format!("mesh_{mi}"));
            out.push(Tree::M { inst, name: mname });
        }
    }
    for &k in &kids[i] {
        if !seen[k] {
            out.push(build_tree(sc, k, Some(xf), kids, plan_of, seen, p, &mut used_here, renames, carried));
        }
    }
    Tree::X { xf, name, kids: out }
}

/// What the archive cannot hold, independent of the export options.
fn scene_issues(sc: &IrScene, p: &Plan) -> Vec<Issue> {
    let mut v = vec![issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "ABC_AXES", "written Y-up in metres (Alembic stores no units or up axis)")];
    let skinned = sc.meshes.iter().filter(|m| m.skin.is_some()).count();
    let bones: usize = sc.skeletons.iter().map(|s| s.bones.len()).sum();
    if !sc.skeletons.is_empty() || skinned > 0 {
        v.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "ABC_SKELETON_BAKED",
            format!(
                "the deformation is baked into vertex samples; the skeleton is not written ({} skeleton(s), {bones} bone(s), {skinned} skinned mesh(es); bone names, rest and bind transforms, labels, limits and display are lost)",
                sc.skeletons.len()
            ),
        ));
    }
    let morph_meshes = sc.meshes.iter().filter(|m| !m.blend_shapes.is_empty()).count();
    if morph_meshes > 0 {
        let targets: usize = sc.meshes.iter().map(|m| m.blend_shapes.len()).sum();
        v.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "ABC_MORPHS_BAKED",
            format!("{targets} morph target(s) on {morph_meshes} mesh(es) are baked into the points at their animated or default weights; the targets are not written"),
        ));
        let with_normals = sc.meshes.iter().flat_map(|m| &m.blend_shapes).filter(|b| b.normal_deltas.is_some()).count();
        if with_normals > 0 {
            v.push(issue(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "ABC_MORPH_NORMALS_IGNORED",
                format!("{with_normals} morph target(s) carry normal deltas; the baked normals are the rest (or skinned) normals, as in the Studio preview"),
            ));
        }
    }
    let tangents = sc.meshes.iter().filter(|m| !m.tangents.is_empty()).count();
    if tangents > 0 {
        v.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "ABC_TANGENTS_DROPPED",
            format!("{tangents} mesh(es): tangents are not written (Alembic has no tangent parameter; recompute them from normals and UVs)"),
        ));
    }
    if !sc.materials.is_empty() || !sc.images.is_empty() {
        v.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "ABC_MATERIALS_DROPPED",
            format!(
                "{} material(s) and {} texture image(s) are not written: Alembic stores no material data; face sets keep the material names",
                sc.materials.len(),
                sc.images.len()
            ),
        ));
    }
    let sets: usize = p.meshes.iter().map(|m| m.face_sets.len()).sum();
    if sets > 0 {
        v.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "ABC_FACESETS",
            format!("{sets} face set(s) written from submeshes, named after their material (submeshes without one are named submesh_<index>)"),
        ));
    }
    let rig = &sc.rig;
    let mut parts: Vec<String> = Vec::new();
    let mut part = |n: usize, what: &str| {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    };
    part(rig.constraints.len(), "constraint(s) (evaluated in the samples)");
    part(rig.opaque_constraints.len(), "opaque constraint record(s)");
    part(rig.expressions.len(), "expression(s)");
    part(rig.attributes.len(), "rig attribute(s)");
    part(rig.selection_sets.len(), "selection set(s)");
    part(rig.rigid.len(), "rigid attachment record(s) (the meshes move by their skin weights)");
    part(usize::from(rig.symmetry != bw_ir::SymmetrySettings::default()), "custom symmetry setting");
    if !parts.is_empty() {
        v.push(issue(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "ABC_RIG_DATA_DROPPED", format!("rig data is not written (Alembic has no rig): {}", parts.join(", "))));
    }
    if !sc.extensions.data.is_empty() {
        let keys: Vec<&str> = sc.extensions.data.keys().map(String::as_str).collect();
        v.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "ABC_EXTENSIONS_DROPPED",
            format!("{} scene extension(s) are not written: {}", keys.len(), keys.join(", ")),
        ));
    }
    v
}

/// Issues that do not depend on the export options (what `validate`
/// reports).
pub fn plan_issues(sc: &IrScene) -> Vec<Issue> {
    plan(sc).1
}

// ------------------------------------------------------------------ timing

struct Timing {
    clip: Option<usize>,
    /// Sample times in seconds.
    times: Vec<f64>,
    fps: f64,
}

/// The clip's frame rate when every key sits on a whole frame of it.
pub fn clip_fps(clip: &IrAnimationClip) -> Option<f64> {
    let mut t: Vec<f64> = clip.channels.iter().flat_map(|c| c.times.iter().map(|&x| f64::from(x))).filter(|x| x.is_finite()).collect();
    t.sort_by(f64::total_cmp);
    t.dedup();
    let gap = t.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
    if !gap.is_finite() || gap <= 0.0 {
        return None;
    }
    let f = (1.0 / gap).round();
    if !(1.0..=1000.0).contains(&f) {
        return None;
    }
    let t0 = t[0];
    t.iter().all(|&x| ((x - t0) * f - ((x - t0) * f).round()).abs() < 1e-3).then_some(f)
}

fn fmt_fps(f: f64) -> String {
    if f.fract() == 0.0 { format!("{f:.0}") } else { format!("{f:.3}") }
}

fn timing(sc: &IrScene, opt: &ExportOptions, issues: &mut Vec<Issue>) -> Option<Timing> {
    let nclips = sc.animations.len();
    if opt.clip < 0 || nclips == 0 {
        let why = if nclips == 0 { "the scene has no animation clips" } else { "clip = -1" };
        issues.push(issue(RIG_CAT_CONVERTED, RIG_SEV_INFO, "ABC_REST_POSE", format!("the rest pose is written as one sample ({why})")));
        if nclips > 0 {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "ABC_CLIPS_NOT_EXPORTED",
                format!("{nclips} animation clip(s) not exported (choose one with the clip option)"),
            ));
        }
        return Some(Timing { clip: None, times: vec![0.0], fps: 0.0 });
    }
    let Some(ci) = usize::try_from(opt.clip).ok().filter(|&c| c < nclips) else {
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "ABC_CLIP_MISSING",
            format!("clip {} does not exist; the scene has {nclips} clip(s) (0 to {})", opt.clip, nclips - 1),
        ));
        return None;
    };
    let clip = &sc.animations[ci];
    let (fps, source) = if opt.fps > 0.0 {
        (opt.fps, "the fps option")
    } else {
        match clip_fps(clip) {
            Some(f) => (f, "the clip's key spacing"),
            None => (DEFAULT_FPS, "default; the keys sit on no whole frame rate"),
        }
    };
    let lo = clip.channels.iter().filter_map(|c| c.times.first()).map(|&x| f64::from(x)).filter(|x| x.is_finite()).fold(f64::INFINITY, f64::min);
    let hi = clip.channels.iter().filter_map(|c| c.times.last()).map(|&x| f64::from(x)).filter(|x| x.is_finite()).fold(f64::NEG_INFINITY, f64::max);
    let (lo, hi) = if lo.is_finite() && hi.is_finite() && hi >= lo { (lo, hi) } else { (0.0, 0.0) };
    let frames = ((hi - lo) * fps - 1e-6).ceil().max(0.0) + 1.0;
    if frames > MAX_FRAMES as f64 {
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "ABC_TOO_MANY_SAMPLES",
            format!("clip '{}' at {} fps needs {frames:.0} samples, more than {MAX_FRAMES}; lower the fps option", clip.name, fmt_fps(fps)),
        ));
        return None;
    }
    let n = frames as usize;
    let times: Vec<f64> = (0..n).map(|i| lo + i as f64 / fps).collect();
    issues.push(issue(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "ABC_ANIMATION_BAKED",
        format!(
            "clip '{}' (index {ci}) baked to {n} sample(s) at {} fps ({source}) from {lo:.3} s to {:.3} s: points, normals and transforms per sample",
            clip.name,
            fmt_fps(fps),
            times[n - 1]
        ),
    ));
    if nclips > 1 {
        issues.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "ABC_CLIPS_NOT_EXPORTED",
            format!("{} other animation clip(s) not exported (one clip per archive; choose it with the clip option)", nclips - 1),
        ));
    }
    Some(Timing { clip: Some(ci), times, fps })
}

// ------------------------------------------------------------------ bake

fn bytes_f32<'a>(v: impl IntoIterator<Item = &'a f32>) -> Vec<u8> {
    v.into_iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn bytes_f64(v: &[f64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

const EMPTY_BOX: [f64; 6] = [f64::MAX, f64::MAX, f64::MAX, -f64::MAX, -f64::MAX, -f64::MAX];

fn grow(b: &mut [f64; 6], p: [f64; 3]) {
    for k in 0..3 {
        b[k] = b[k].min(p[k]);
        b[k + 3] = b[k + 3].max(p[k]);
    }
}

fn bounds<'a>(pts: impl IntoIterator<Item = &'a [f32; 3]>) -> [f64; 6] {
    let mut b = EMPTY_BOX;
    for p in pts {
        grow(&mut b, p.map(f64::from));
    }
    b
}

fn world_bounds(b: &[f64; 6], m: &Mat4, into: &mut [f64; 6]) {
    if b[0] > b[3] {
        return;
    }
    for c in 0..8 {
        let p = [b[if c & 1 == 0 { 0 } else { 3 }], b[if c & 2 == 0 { 1 } else { 4 }], b[if c & 4 == 0 { 2 } else { 5 }]];
        grow(into, mat4_transform_point(m, p));
    }
}

struct XfLeaves {
    inherits: Leaf,
    ops: Leaf,
    vals: Leaf,
}

struct MeshLeaves {
    bnds: Leaf,
    p: Leaf,
    fi: Leaf,
    fc: Leaf,
    /// Indexed face-varying normals: (`.vals` per vertex, `.indices` per corner).
    n: Option<(Leaf, Leaf)>,
    uvs: Vec<(Leaf, Leaf)>,
    colors: Vec<Leaf>,
    sets: Vec<(Leaf, Leaf)>,
}

/// `XformOperationType::kMatrixOperation` (3) with `kMatrixHint` (0),
/// encoded as `(type << 4) | hint` (`AbcGeom/XformOp.cpp`, `getOpEncoding`).
const MATRIX_OP: u8 = 3 << 4;

const XFORM_META: &[(&str, &str)] = &[("schema", "AbcGeom_Xform_v3"), ("schemaObjTitle", "AbcGeom_Xform_v3:.xform")];
const MESH_META: &[(&str, &str)] =
    &[("schema", "AbcGeom_PolyMesh_v1"), ("schemaBaseType", "AbcGeom_GeomBase_v1"), ("schemaObjTitle", "AbcGeom_PolyMesh_v1:.geom")];
const FACESET_META: &[(&str, &str)] =
    &[("schema", "AbcGeom_FaceSet_v1"), ("schemaBaseType", "AbcGeom_GeomBase_v1"), ("schemaObjTitle", "AbcGeom_FaceSet_v1:.faceset")];

fn box_meta() -> String {
    meta(&[("interpretation", "box")])
}

fn param_meta(scope: &str, interp: &str, extent: &str, source: &str) -> String {
    let source = sanitize(source);
    meta(&[
        ("arrayExtent", "1"),
        ("geoScope", scope),
        ("interpretation", interp),
        ("isGeomParam", "true"),
        ("podExtent", extent),
        ("podName", "float32_t"),
        ("sourceName", &source),
    ])
}

fn uv_name(set: usize) -> String {
    if set == 0 { "UVMap".to_string() } else { format!("UVMap_{set}") }
}

/// Result of [`build`]: the archive, or `None` when an error issue stops
/// the export.
pub struct Built {
    pub bytes: Option<Vec<u8>>,
    pub issues: Vec<Issue>,
}

/// Bake and encode. `tick` gets the fraction done after each sample and may
/// cancel (`Err`).
pub fn build(sc: &IrScene, opt: &ExportOptions, tick: &mut dyn FnMut(f32) -> Result<(), i32>) -> Result<Built, i32> {
    let (plan, mut issues) = plan(sc);
    let Some(tm) = timing(sc, opt, &mut issues) else { return Ok(Built { bytes: None, issues }) };
    match encode(sc, &plan, &tm, &mut issues, tick)? {
        Ok(bytes) => Ok(Built { bytes: Some(bytes), issues }),
        Err(e) => {
            issues.push(issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "ABC_WRITE_FAILED", format!("the archive could not be encoded: {e}")));
            Ok(Built { bytes: None, issues })
        }
    }
}

type Enc<T> = Result<T, String>;

fn encode(sc: &IrScene, plan: &Plan, tm: &Timing, issues: &mut Vec<Issue>, tick: &mut dyn FnMut(f32) -> Result<(), i32>) -> Result<Enc<Vec<u8>>, i32> {
    let mut w = Writer::new();
    macro_rules! tr {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(e) => return Ok(Err(e)),
            }
        };
    }
    let ts = match tm.clip {
        Some(_) => tr!(w.time_sampling(1.0 / tm.fps, &tm.times[..1])),
        None => 0,
    };
    let mut xl: Vec<XfLeaves> = Vec::with_capacity(plan.xforms.len());
    for _ in &plan.xforms {
        xl.push(XfLeaves {
            inherits: tr!(w.leaf(Kind::Scalar, Pod::Bool, 1, ts)),
            ops: tr!(w.leaf(Kind::Scalar, Pod::U8, 1, ts)),
            vals: tr!(w.leaf(Kind::Scalar, Pod::F64, 16, ts)),
        });
    }
    let mut ml: Vec<MeshLeaves> = Vec::with_capacity(plan.instances.len());
    for &(mp, _) in &plan.instances {
        let m = &plan.meshes[mp];
        let mut l = MeshLeaves {
            bnds: tr!(w.leaf(Kind::Scalar, Pod::F64, 6, ts)),
            p: tr!(w.leaf(Kind::Array, Pod::F32, 3, ts)),
            fi: tr!(w.leaf(Kind::Array, Pod::I32, 1, ts)),
            fc: tr!(w.leaf(Kind::Array, Pod::I32, 1, ts)),
            n: None,
            uvs: Vec::new(),
            colors: Vec::new(),
            sets: Vec::new(),
        };
        if m.normals {
            l.n = Some((tr!(w.leaf(Kind::Array, Pod::F32, 3, ts)), tr!(w.leaf(Kind::Array, Pod::U32, 1, ts))));
        }
        for _ in &m.uvs {
            l.uvs.push((tr!(w.leaf(Kind::Array, Pod::F32, 2, ts)), tr!(w.leaf(Kind::Array, Pod::U32, 1, ts))));
        }
        for _ in &m.colors {
            l.colors.push(tr!(w.leaf(Kind::Array, Pod::F32, 4, ts)));
        }
        for _ in &m.face_sets {
            l.sets.push((tr!(w.leaf(Kind::Scalar, Pod::F64, 6, ts)), tr!(w.leaf(Kind::Array, Pod::I32, 1, ts))));
        }
        ml.push(l);
    }
    let mut top_bnds = tr!(w.leaf(Kind::Scalar, Pod::F64, 6, ts));

    // Constant per-mesh data, encoded once.
    struct Fixed {
        fi: Vec<u8>,
        fc: Vec<u8>,
        uv_vals: Vec<Vec<u8>>,
        uv_idx: Vec<u8>,
        colors: Vec<Vec<u8>>,
        sets: Vec<Vec<u8>>,
    }
    let fixed: Vec<Fixed> = plan
        .meshes
        .iter()
        .map(|m| {
            let mesh = &sc.meshes[m.mi];
            Fixed {
                fi: m.corners.iter().flat_map(|&c| (c as i32).to_le_bytes()).collect(),
                fc: std::iter::repeat_n(3i32.to_le_bytes(), m.corners.len() / 3).flatten().collect(),
                uv_vals: m.uvs.iter().map(|&s| mesh.uvs[s].iter().flat_map(|t| [t[0], 1.0 - t[1]]).flat_map(f32::to_le_bytes).collect()).collect(),
                uv_idx: m.corners.iter().flat_map(|c| c.to_le_bytes()).collect(),
                colors: m.colors.iter().map(|&s| bytes_f32(mesh.colors[s].iter().flatten())).collect(),
                sets: m.face_sets.iter().map(|(_, f)| f.iter().flat_map(|x| x.to_le_bytes()).collect()).collect(),
            }
        })
        .collect();

    let clip = tm.clip.map(|c| &sc.animations[c]);
    let rest_locals: Vec<bw_math::Trs> = sc.nodes.iter().map(|n| n.local).collect();
    let mut def = Deformed::default();
    let mut skipped = 0usize;
    let mut problems: BTreeSet<u32> = BTreeSet::new();
    let mut unreached: BTreeSet<u32> = BTreeSet::new();
    let nframes = tm.times.len();
    for (fi, &t) in tm.times.iter().enumerate() {
        let (mut pose, locals, weights) = match clip {
            Some(c) => {
                let s = sample_clip(sc, c, t as f32);
                skipped = skipped.max(s.skipped);
                (s.pose, s.nodes, s.morph_weights)
            }
            None => (ScenePose::rest(sc), rest_locals.clone(), vec![None; sc.meshes.len()]),
        };
        let stats = apply_constraints(sc, &mut pose);
        problems.extend(stats.problems.iter().map(|(id, _)| *id));
        unreached.extend(stats.unreached.iter().copied());

        let mut worlds: Vec<Mat4> = Vec::with_capacity(plan.xforms.len());
        for (k, &(node, parent)) in plan.xforms.iter().enumerate() {
            let local = locals.get(node).copied().unwrap_or(sc.nodes[node].local).to_mat4();
            worlds.push(parent.map_or(local, |p| mat4_mul(&worlds[p], &local)));
            let l = &mut xl[k];
            tr!(w.sample(&mut l.inherits, &[1]));
            tr!(w.sample(&mut l.ops, &[MATRIX_OP]));
            tr!(w.sample(&mut l.vals, &bytes_f64(&local)));
        }

        let mut top = EMPTY_BOX;
        for (mp, m) in plan.meshes.iter().enumerate() {
            let mesh = &sc.meshes[m.mi];
            let skinned = deform_mesh(sc, m.mi, &pose, weights.get(m.mi).and_then(|w| w.as_deref()), m.cache.as_ref(), &mut def).is_some();
            let pos: &[[f32; 3]] = if skinned { &def.positions } else { &def.morphed };
            let nrm: &[[f32; 3]] = if skinned && def.normals.len() == pos.len() { &def.normals } else { &mesh.normals };
            let p_bytes = bytes_f32(pos.iter().flatten());
            let n_bytes: Vec<u8> = if m.normals { bytes_f32(nrm.iter().flatten()) } else { Vec::new() };
            let b = bounds(pos);
            let set_bounds: Vec<[f64; 6]> = m
                .face_sets
                .iter()
                .map(|(_, faces)| bounds(faces.iter().flat_map(|&f| (0..3).map(move |k| &pos[m.corners[f as usize * 3 + k] as usize]))))
                .collect();
            let fx = &fixed[mp];
            for (inst, &(ip, xf)) in plan.instances.iter().enumerate() {
                if ip != mp {
                    continue;
                }
                world_bounds(&b, xf.map_or(&IDENTITY, |x| &worlds[x]), &mut top);
                let l = &mut ml[inst];
                tr!(w.sample(&mut l.bnds, &bytes_f64(&b)));
                tr!(w.sample(&mut l.p, &p_bytes));
                tr!(w.sample(&mut l.fi, &fx.fi));
                tr!(w.sample(&mut l.fc, &fx.fc));
                if let Some((vals, idx)) = &mut l.n {
                    tr!(w.sample(vals, &n_bytes));
                    tr!(w.sample(idx, &fx.uv_idx));
                }
                for (k, (vals, idx)) in l.uvs.iter_mut().enumerate() {
                    tr!(w.sample(vals, &fx.uv_vals[k]));
                    tr!(w.sample(idx, &fx.uv_idx));
                }
                for (k, c) in l.colors.iter_mut().enumerate() {
                    tr!(w.sample(c, &fx.colors[k]));
                }
                for (k, (sb, faces)) in l.sets.iter_mut().enumerate() {
                    tr!(w.sample(sb, &bytes_f64(&set_bounds[k])));
                    tr!(w.sample(faces, &fx.sets[k]));
                }
            }
        }
        tr!(w.sample(&mut top_bnds, &bytes_f64(&top)));
        tick((fi + 1) as f32 / nframes as f32)?;
    }
    if skipped > 0 {
        issues.push(issue(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "ABC_CHANNELS_SKIPPED",
            format!("{skipped} animation channel(s) are inconsistent or aim at something missing and were not evaluated"),
        ));
    }
    if !problems.is_empty() {
        issues.push(issue(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "ABC_CONSTRAINTS_UNSOLVED",
            format!("{} constraint(s) could not be evaluated in some samples (missing target or invalid settings)", problems.len()),
        ));
    }
    if !unreached.is_empty() {
        issues.push(issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "ABC_CONSTRAINTS_UNREACHED",
            format!("{} IK / distance constraint(s) had their target out of reach in some samples (the chain points at it)", unreached.len()),
        ));
    }

    // Assemble the object tree.
    let mut xl: Vec<Option<XfLeaves>> = xl.into_iter().map(Some).collect();
    let mut ml: Vec<Option<MeshLeaves>> = ml.into_iter().map(Some).collect();
    let mut kids = Vec::with_capacity(plan.roots.len());
    for t in &plan.roots {
        kids.push(tr!(assemble(t, plan, &mut xl, &mut ml)));
    }
    let top = Obj { name: "ABC".into(), meta: String::new(), props: vec![Prop::leaf(".childBnds", box_meta(), top_bnds)], kids };
    let fps_text = format!("{:.6}", tm.fps);
    let mut am: Vec<(&str, &str)> = vec![("_ai_Application", "Bonewrite"), ("_ai_AlembicVersion", GENERATOR)];
    if tm.clip.is_some() {
        am.push(("FramesPerTimeUnit", &fps_text));
    }
    Ok(w.finish(&top, &meta(&am)))
}

fn assemble(t: &Tree, plan: &Plan, xl: &mut [Option<XfLeaves>], ml: &mut [Option<MeshLeaves>]) -> Enc<Obj> {
    match t {
        Tree::X { xf, name, kids } => {
            let l = xl[*xf].take().ok_or("xform assembled twice")?;
            let xform = Prop::compound(
                ".xform",
                meta(&[("schema", "AbcGeom_Xform_v3")]),
                vec![Prop::leaf(".inherits", String::new(), l.inherits), Prop::leaf(".ops", String::new(), l.ops), Prop::leaf(".vals", String::new(), l.vals)],
            );
            let mut out = Vec::with_capacity(kids.len());
            for k in kids {
                out.push(assemble(k, plan, xl, ml)?);
            }
            Ok(Obj { name: name.clone(), meta: meta(XFORM_META), props: vec![xform], kids: out })
        }
        Tree::M { inst, name } => {
            let l = ml[*inst].take().ok_or("mesh assembled twice")?;
            let m = &plan.meshes[plan.instances[*inst].0];
            let mut geom = vec![
                Prop::leaf(".selfBnds", box_meta(), l.bnds),
                Prop::leaf("P", meta(&[("geoScope", "vtx"), ("interpretation", "point")]), l.p),
                Prop::leaf(".faceIndices", String::new(), l.fi),
                Prop::leaf(".faceCounts", String::new(), l.fc),
            ];
            if let Some((vals, idx)) = l.n {
                let pm = param_meta("fvr", "normal", "3", "");
                geom.push(Prop::compound("N", pm.clone(), vec![Prop::leaf(".vals", pm, vals), Prop::leaf(".indices", String::new(), idx)]));
            }
            let mut arb = Vec::new();
            for (k, (vals, idx)) in l.uvs.into_iter().enumerate() {
                let source = uv_name(m.uvs[k]);
                let pm = param_meta("fvr", "vector", "2", &source);
                let p = Prop::compound(
                    if k == 0 { "uv" } else { &source },
                    pm.clone(),
                    vec![Prop::leaf(".vals", pm, vals), Prop::leaf(".indices", String::new(), idx)],
                );
                if k == 0 {
                    geom.push(p);
                } else {
                    arb.push(p);
                }
            }
            for (k, c) in l.colors.into_iter().enumerate() {
                let name = if m.colors[k] == 0 { "Col".to_string() } else { format!("Col_{}", m.colors[k]) };
                arb.push(Prop::leaf(&name, param_meta("vtx", "rgba", "4", ""), c));
            }
            if !arb.is_empty() {
                geom.push(Prop::compound(".arbGeomParams", String::new(), arb));
            }
            let geom = Prop::compound(".geom", meta(&MESH_META[..2]), geom);
            let mut sets = Vec::with_capacity(l.sets.len());
            for (k, (bnds, faces)) in l.sets.into_iter().enumerate() {
                let fs = Prop::compound(
                    ".faceset",
                    meta(&FACESET_META[..2]),
                    vec![Prop::leaf(".selfBnds", box_meta(), bnds), Prop::leaf(".faces", String::new(), faces)],
                );
                sets.push(Obj { name: m.face_sets[k].0.clone(), meta: meta(FACESET_META), props: vec![fs], kids: Vec::new() });
            }
            Ok(Obj { name: name.clone(), meta: meta(MESH_META), props: vec![geom], kids: sets })
        }
    }
}

// ------------------------------------------------------------------ plugin

fn scene_report(host: Host<'_>, scene: *const RigScene, i: &Issue) {
    let (c, m) = (c_string(i.code), c_string(&i.message));
    (host.raw().scene_report)(scene as *mut RigScene, i.category, i.severity, c.as_ptr(), m.as_ptr());
}

/// `validate`: the issues that hold for any options.
pub fn validate_issues(r: &SceneReader) -> Vec<Issue> {
    match crate::scene::read_scene(r) {
        Ok((sc, mut v)) => {
            v.extend(plan_issues(&sc));
            v
        }
        Err(e) => vec![issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "ABC_SCENE_UNREADABLE", e)],
    }
}

pub fn export(host: Host<'_>, scene: *const RigScene, path: &str, options: &str) -> Result<(), i32> {
    let r = SceneReader::new(host, scene);
    let opt = ExportOptions::parse(options);
    host.progress(0.05, "reading the scene");
    let (sc, _) = match crate::scene::read_scene(&r) {
        Ok(v) => v,
        Err(e) => {
            scene_report(host, scene, &issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "ABC_SCENE_UNREADABLE", e));
            return Err(RIG_ERR_INTERNAL);
        }
    };
    // `validate` already reported these.
    let known: BTreeSet<(&str, String)> = plan_issues(&sc).into_iter().map(|i| (i.code, i.message)).collect();
    let built = build(&sc, &opt, &mut |f| host.checkpoint(0.1 + 0.8 * f, "baking samples"))?;
    for i in &built.issues {
        if !known.contains(&(i.code, i.message.clone())) {
            scene_report(host, scene, i);
        }
    }
    let Some(bytes) = built.bytes else { return Err(RIG_ERR_INVALID) };
    host.checkpoint(0.95, "writing")?;
    host.write_file(path, &bytes)?;
    host.progress(1.0, "Alembic written");
    Ok(())
}
