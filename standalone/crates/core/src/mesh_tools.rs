//! Mesh editing helpers that restructure the scene graph.
//!
//! [`merge_meshes`] welds several meshes (typically one per node, as slicer
//! 3MF files, CAD exports and kit-bashed models store them) into a single
//! mesh in world space, so island-based analysers see each former mesh as
//! one island. Like every tool it reads the scene and returns one `Batch`
//! built from existing commands (one undo step); the caller's scene is
//! never mutated.
//!
//! # Extension key `bonewrite:merged_parts`
//!
//! The scene extension bag records which vertex and index range of a merged
//! mesh came from which node, so later tools can name the parts. The value
//! is a JSON array, one object per source node instance, in merge order:
//!
//! ```json
//! [{"mesh": 7, "node": "Wheel_L", "first_vertex": 0, "vertex_count": 24,
//!   "first_index": 0, "index_count": 36}]
//! ```
//!
//! `mesh` is the id of the merged mesh the ranges index into. Entries of an
//! earlier merge are kept when their mesh still exists (and was not itself
//! merged away); entries with a `mesh` that no longer exists are dropped.
//! An existing value that is not an array is a hard error
//! (`MERGE_EXTENSION_CONFLICT`) rather than being overwritten.
//!
//! # Units
//!
//! `Submesh::start` and `Submesh::count` count **indices** (multiples of 3),
//! so merged submeshes are shifted by the index offset of their source.

use std::collections::{BTreeMap, BTreeSet};

use bw_ir::{IrMesh, IrNode, IrScene, MeshId, NodeId, Submesh};
use bw_math::{Mat4, Trs, normalize};
use serde_json::{Value, json};

use crate::command::{Cmd, CmdError};
use crate::ops;
use crate::rig_tools::ToolOutput;

/// Extension key listing the parts of merged meshes (see the module docs).
pub const MERGED_PARTS_KEY: &str = "bonewrite:merged_parts";

fn e(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

fn label(m: &IrMesh) -> String {
    format!("'{}' (id {})", m.name, m.id)
}

fn too_large() -> CmdError {
    e("MERGE_TOO_LARGE", "merged mesh would exceed 4294967295 vertices or indices")
}

/// One node instance contributing geometry.
struct Source<'a> {
    node: &'a IrNode,
    mesh: &'a IrMesh,
    world: Mat4,
}

/// Linear part of a column-major matrix: `l[row][col]`.
fn linear(m: &Mat4) -> [[f64; 3]; 3] {
    let mut l = [[0.0; 3]; 3];
    for (r, row) in l.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = m[c * 4 + r];
        }
    }
    l
}

/// Cofactor matrix and determinant of `l` (cofactor = det · inverse-transpose).
fn cofactor(l: &[[f64; 3]; 3]) -> ([[f64; 3]; 3], f64) {
    let c = [
        [l[1][1] * l[2][2] - l[1][2] * l[2][1], -(l[1][0] * l[2][2] - l[1][2] * l[2][0]), l[1][0] * l[2][1] - l[1][1] * l[2][0]],
        [-(l[0][1] * l[2][2] - l[0][2] * l[2][1]), l[0][0] * l[2][2] - l[0][2] * l[2][0], -(l[0][0] * l[2][1] - l[0][1] * l[2][0])],
        [l[0][1] * l[1][2] - l[0][2] * l[1][1], -(l[0][0] * l[1][2] - l[0][2] * l[1][0]), l[0][0] * l[1][1] - l[0][1] * l[1][0]],
    ];
    let det = l[0][0] * c[0][0] + l[0][1] * c[0][1] + l[0][2] * c[0][2];
    (c, det)
}

fn mul3(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

fn f64v(v: [f32; 3]) -> [f64; 3] {
    v.map(f64::from)
}

fn unit_or_same(v: [f64; 3]) -> [f64; 3] {
    normalize(v).unwrap_or(v)
}

/// Per-node transform data derived once.
struct Xform {
    m: Mat4,
    lin: [[f64; 3]; 3],
    cof: [[f64; 3]; 3],
    sign: f64,
}

impl Xform {
    fn of(m: Mat4, who: &str) -> Result<Self, CmdError> {
        let lin = linear(&m);
        let (cof, det) = cofactor(&lin);
        if !det.is_finite() || det == 0.0 || m.iter().any(|v| !v.is_finite()) {
            return Err(e("MERGE_DEGENERATE_TRANSFORM", format!("node '{who}' has a singular or non-finite world transform")));
        }
        Ok(Self { m, lin, cof, sign: det.signum() })
    }

    fn point(&self, p: [f32; 3]) -> [f32; 3] {
        let p = f64v(p);
        let l = mul3(&self.lin, p);
        [(l[0] + self.m[12]) as f32, (l[1] + self.m[13]) as f32, (l[2] + self.m[14]) as f32]
    }

    fn normal(&self, n: [f32; 3]) -> [f32; 3] {
        let v = mul3(&self.cof, f64v(n)).map(|c| c * self.sign);
        unit_or_same(v).map(|c| c as f32)
    }

    fn tangent(&self, t: [f32; 4]) -> [f32; 4] {
        let v = unit_or_same(mul3(&self.lin, f64v([t[0], t[1], t[2]])));
        [v[0] as f32, v[1] as f32, v[2] as f32, t[3] * self.sign as f32]
    }
}

fn check_shape(m: &IrMesh) -> Result<(), CmdError> {
    let n = m.positions.len();
    let bad = |what: &str| Err(e("MERGE_SHAPE", format!("mesh {}: {what} is inconsistent with {n} vertices", label(m))));
    if (!m.normals.is_empty() && m.normals.len() != n) || (!m.tangents.is_empty() && m.tangents.len() != n) {
        return bad("normals/tangents");
    }
    if m.uvs.iter().any(|u| u.len() != n) || m.colors.iter().any(|c| c.len() != n) {
        return bad("uv/colour set");
    }
    if !m.indices.len().is_multiple_of(3) || m.indices.iter().any(|&i| i as usize >= n) {
        return bad("index buffer");
    }
    let len = m.indices.len() as u64;
    if m.submeshes.iter().any(|s| u64::from(s.start) + u64::from(s.count) > len) {
        return bad("submesh range");
    }
    Ok(())
}

/// Meshes the rig refers to (rigid attachments and expression morphs).
fn rig_meshes(scene: &IrScene) -> BTreeSet<MeshId> {
    let rigid = scene.rig.rigid.iter().map(|r| r.mesh);
    let morphs = scene.rig.expressions.iter().flat_map(|x| x.morphs.iter().map(|m| m.mesh));
    rigid.chain(morphs).collect()
}

/// Merge the meshes referenced by nodes into one mesh named `name`, baking
/// each node's world transform into the vertices.
///
/// `meshes` selects which meshes take part (`None` = every mesh referenced
/// by a node that has at least one triangle). The result is one `Batch`
/// ("Merge meshes") that adds the merged mesh on a new identity root node,
/// detaches the source nodes, removes the source meshes and then every
/// source node (and emptied parent) that is left with nothing.
///
/// Skinned, morphed or rig-referenced source meshes are hard errors
/// (`MERGE_SKINNED`, `MERGE_MORPHS`, `MERGE_RIGGED`); fewer than two source
/// node instances is `MERGE_NOTHING`. Anything not carried over is listed
/// in `ToolOutput::notes`.
pub fn merge_meshes(scene: &IrScene, meshes: Option<&[MeshId]>, name: &str) -> Result<ToolOutput, CmdError> {
    let mut notes: Vec<String> = Vec::new();

    // ---- selection -------------------------------------------------------
    let selected: Option<BTreeSet<MeshId>> = match meshes {
        Some(ids) => {
            if let Some(id) = ids.iter().find(|id| scene.mesh(**id).is_none()) {
                return Err(e("MESH_MISSING", format!("mesh {id}")));
            }
            Some(ids.iter().copied().collect())
        }
        None => None,
    };
    let in_selection = |m: &IrMesh| selected.as_ref().is_none_or(|s| s.contains(&m.id));

    // ---- sources, in node order -------------------------------------------
    let mut sources: Vec<Source> = Vec::new();
    let mut seen_unreferenced: BTreeSet<MeshId> = scene.meshes.iter().filter(|m| in_selection(m)).map(|m| m.id).collect();
    for node in &scene.nodes {
        let Some(mid) = node.mesh else { continue };
        let Some(mesh) = scene.mesh(mid) else {
            notes.push(format!("node '{}' references missing mesh {mid}; skipped", node.name));
            continue;
        };
        if !in_selection(mesh) {
            continue;
        }
        seen_unreferenced.remove(&mid);
        if mesh.indices.len() < 3 {
            if selected.is_some() {
                notes.push(format!("mesh {} has no triangles; not merged", label(mesh)));
            }
            continue;
        }
        sources.push(Source { node, mesh, world: ops::node_world(scene, node.id) });
    }
    if selected.is_some() {
        for id in &seen_unreferenced {
            if let Some(m) = scene.mesh(*id) {
                notes.push(format!("mesh {} is referenced by no node; not merged", label(m)));
            }
        }
    }
    if sources.len() < 2 {
        return Err(e("MERGE_NOTHING", format!("{} node instance(s) with geometry selected; need at least two to merge", sources.len())));
    }

    // ---- hard errors -------------------------------------------------------
    let rigged = rig_meshes(scene);
    for s in &sources {
        let m = s.mesh;
        if m.skin.is_some() {
            return Err(e("MERGE_SKINNED", format!("mesh {} is skinned", label(m))));
        }
        if !m.blend_shapes.is_empty() {
            return Err(e("MERGE_MORPHS", format!("mesh {} has blend shapes", label(m))));
        }
        if rigged.contains(&m.id) {
            return Err(e("MERGE_RIGGED", format!("mesh {} is referenced by rigid attachments or expressions", label(m))));
        }
        check_shape(m)?;
    }
    let xforms: Vec<Xform> = sources.iter().map(|s| Xform::of(s.world, &s.node.name)).collect::<Result<_, _>>()?;

    // ---- attribute intersection --------------------------------------------
    let has_normals = sources.iter().all(|s| !s.mesh.normals.is_empty());
    let has_tangents = sources.iter().all(|s| !s.mesh.tangents.is_empty());
    for (what, all, any, lacking) in [
        ("normals", has_normals, sources.iter().any(|s| !s.mesh.normals.is_empty()), sources.iter().find(|s| s.mesh.normals.is_empty())),
        ("tangents", has_tangents, sources.iter().any(|s| !s.mesh.tangents.is_empty()), sources.iter().find(|s| s.mesh.tangents.is_empty())),
    ] {
        if !all && any {
            let who = lacking.map(|s| label(s.mesh)).unwrap_or_default();
            notes.push(format!("dropped {what}: mesh {who} has none"));
        }
    }
    let uv_sets = sources.iter().map(|s| s.mesh.uvs.len()).min().unwrap_or(0);
    let colour_sets = sources.iter().map(|s| s.mesh.colors.len()).min().unwrap_or(0);
    let uv_max = sources.iter().map(|s| s.mesh.uvs.len()).max().unwrap_or(0);
    let colour_max = sources.iter().map(|s| s.mesh.colors.len()).max().unwrap_or(0);
    for k in uv_sets..uv_max {
        let who = sources.iter().find(|s| s.mesh.uvs.len() <= k).map(|s| label(s.mesh)).unwrap_or_default();
        notes.push(format!("dropped UV set {k}: mesh {who} lacks it"));
    }
    for k in colour_sets..colour_max {
        let who = sources.iter().find(|s| s.mesh.colors.len() <= k).map(|s| label(s.mesh)).unwrap_or_default();
        notes.push(format!("dropped colour set {k}: mesh {who} lacks it"));
    }

    // ---- merge geometry -----------------------------------------------------
    let any_submeshes = sources.iter().any(|s| !s.mesh.submeshes.is_empty());
    let mut merged = IrMesh { id: scene.next_mesh_id(), name: name.to_string(), ..Default::default() };
    merged.uvs = vec![Vec::new(); uv_sets];
    merged.colors = vec![Vec::new(); colour_sets];
    let mut parts: Vec<Value> = Vec::with_capacity(sources.len());
    let mut mirrored: Vec<&str> = Vec::new();
    for (s, x) in sources.iter().zip(&xforms) {
        let m = s.mesh;
        let first_vertex = u32::try_from(merged.positions.len()).map_err(|_| too_large())?;
        let first_index = u32::try_from(merged.indices.len()).map_err(|_| too_large())?;
        let vertex_count = u32::try_from(m.positions.len()).map_err(|_| too_large())?;
        let index_count = u32::try_from(m.indices.len()).map_err(|_| too_large())?;
        first_vertex.checked_add(vertex_count).ok_or_else(too_large)?;
        first_index.checked_add(index_count).ok_or_else(too_large)?;

        merged.positions.extend(m.positions.iter().map(|p| x.point(*p)));
        if has_normals {
            merged.normals.extend(m.normals.iter().map(|n| x.normal(*n)));
        }
        if has_tangents {
            merged.tangents.extend(m.tangents.iter().map(|t| x.tangent(*t)));
        }
        for (dst, src) in merged.uvs.iter_mut().zip(&m.uvs) {
            dst.extend_from_slice(src);
        }
        for (dst, src) in merged.colors.iter_mut().zip(&m.colors) {
            dst.extend_from_slice(src);
        }
        let flip = x.sign < 0.0;
        if flip {
            mirrored.push(&s.node.name);
        }
        for t in m.indices.as_chunks::<3>().0 {
            let (a, b, c) = (first_vertex + t[0], first_vertex + t[1], first_vertex + t[2]);
            merged.indices.extend(if flip { [a, c, b] } else { [a, b, c] });
        }
        if m.submeshes.is_empty() {
            if any_submeshes {
                merged.submeshes.push(Submesh { start: first_index, count: index_count, material: None });
            }
        } else {
            for sm in &m.submeshes {
                let start = first_index.checked_add(sm.start).ok_or_else(too_large)?;
                merged.submeshes.push(Submesh { start, count: sm.count, material: sm.material });
            }
        }
        parts.push(json!({
            "mesh": merged.id,
            "node": s.node.name,
            "first_vertex": first_vertex,
            "vertex_count": vertex_count,
            "first_index": first_index,
            "index_count": index_count,
        }));
    }

    // ---- notes about what the merge changes ----------------------------------
    let distinct: BTreeSet<MeshId> = sources.iter().map(|s| s.mesh.id).collect();
    notes.insert(
        0,
        format!(
            "merged {} node(s) using {} mesh(es) into '{}' (id {}): {} vertices, {} triangles",
            sources.len(),
            distinct.len(),
            name,
            merged.id,
            merged.positions.len(),
            merged.indices.len() / 3
        ),
    );
    let mut order: Vec<MeshId> = Vec::new();
    for s in &sources {
        if !order.contains(&s.mesh.id) {
            order.push(s.mesh.id);
        }
    }
    for id in &order {
        let copies = sources.iter().filter(|s| s.mesh.id == *id).count();
        if copies > 1
            && let Some(m) = scene.mesh(*id)
        {
            notes.push(format!("mesh {} is instanced by {copies} nodes; merged one copy per node", label(m)));
        }
    }
    if !mirrored.is_empty() {
        notes.push(format!("mirrored node(s) {}: triangle winding reversed to keep faces outward", mirrored.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")));
    }
    for s in sources.iter().filter(|s| !s.node.visible) {
        notes.push(format!("node '{}' was hidden; its geometry is visible in the merged mesh", s.node.name));
    }
    if !scene.animations.is_empty() {
        notes.push(format!("scene has {} animation clip(s); channels targeting removed nodes are not rewritten", scene.animations.len()));
    }

    // ---- the merged parts record ----------------------------------------------
    let consumed: BTreeSet<MeshId> = distinct.clone();
    let ext = match scene.extensions.data.get(MERGED_PARTS_KEY) {
        None => Value::Array(parts),
        Some(Value::Array(old)) => {
            let mut kept: Vec<Value> = old
                .iter()
                .filter(|v| match v.get("mesh").and_then(Value::as_u64) {
                    None => true,
                    Some(id) => u32::try_from(id).is_ok_and(|id| scene.mesh(id).is_some() && !consumed.contains(&id)),
                })
                .cloned()
                .collect();
            kept.extend(parts);
            Value::Array(kept)
        }
        Some(_) => return Err(e("MERGE_EXTENSION_CONFLICT", format!("extension '{MERGED_PARTS_KEY}' exists and is not an array"))),
    };

    // ---- commands -----------------------------------------------------------------
    let root_id = scene.next_node_id();
    let merged_id = merged.id;
    let mut cmds = vec![
        Cmd::AddMesh { mesh: merged },
        Cmd::AddNode { node: IrNode { id: root_id, name: name.to_string(), parent: None, local: Trs::IDENTITY, mesh: Some(merged_id), skeleton: None, tags: Vec::new(), visible: true } },
        Cmd::SetExtension { key: MERGED_PARTS_KEY.to_string(), value: Some(ext) },
    ];
    let source_ids: BTreeSet<NodeId> = sources.iter().map(|s| s.node.id).collect();
    for s in &sources {
        cmds.push(Cmd::SetNodeMesh { id: s.node.id, mesh: None });
    }
    for id in &order {
        if !scene.nodes.iter().any(|n| n.mesh == Some(*id) && !source_ids.contains(&n.id)) {
            cmds.push(Cmd::RemoveMesh { id: *id });
        }
    }

    // Remove emptied nodes bottom-up: a node goes once all its children are
    // gone; its parent then becomes a candidate if it is empty too.
    let mut children: BTreeMap<NodeId, usize> = BTreeMap::new();
    for n in &scene.nodes {
        if let Some(p) = n.parent {
            *children.entry(p).or_insert(0) += 1;
        }
    }
    let mut candidates: BTreeSet<NodeId> = source_ids.clone();
    let mut removed: BTreeSet<NodeId> = BTreeSet::new();
    let mut removed_nodes = 0usize;
    loop {
        let mut progress = false;
        for n in &scene.nodes {
            if removed.contains(&n.id) || !candidates.contains(&n.id) {
                continue;
            }
            let empty = n.skeleton.is_none() && (source_ids.contains(&n.id) || n.mesh.is_none());
            if !empty || children.get(&n.id).copied().unwrap_or(0) > 0 {
                continue;
            }
            cmds.push(Cmd::RemoveNode { id: n.id });
            removed.insert(n.id);
            removed_nodes += 1;
            progress = true;
            if !n.tags.is_empty() {
                notes.push(format!("node '{}' removed; its tags ({}) are dropped", n.name, n.tags.join(", ")));
            }
            if let Some(p) = n.parent {
                if let Some(c) = children.get_mut(&p) {
                    *c = c.saturating_sub(1);
                }
                candidates.insert(p);
            }
        }
        if !progress {
            break;
        }
    }
    if removed_nodes > 0 {
        notes.push(format!("removed {removed_nodes} emptied node(s); the merged mesh is on new root node '{name}' (id {root_id})"));
    }
    let kept: Vec<&str> = source_ids.iter().filter(|id| !removed.contains(id)).filter_map(|id| scene.nodes.iter().find(|n| n.id == *id)).map(|n| n.name.as_str()).collect();
    if !kept.is_empty() {
        notes.push(format!("kept node(s) {} (skeleton or children remain); their mesh was detached", kept.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ")));
    }

    Ok(ToolOutput { cmd: Cmd::Batch { label: "Merge meshes".into(), cmds }, created: Vec::new(), notes })
}

#[cfg(test)]
#[path = "mesh_tools_tests.rs"]
mod tests;
