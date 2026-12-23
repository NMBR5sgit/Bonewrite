//! Stage A mesh analysis (spec §11.1: mesh island detection, centerline and
//! bounding-box analysis; ADR-0030).
//!
//! [`world_geometry`] gathers the meshes to analyse in world space (each
//! node that places a mesh is one *part*); [`analyze`] measures them:
//! bounds, area-weighted principal axes, islands and manifold quality, with
//! plain-language issues. Everything is deterministic and serde-friendly.

use crate::proposal::{AutoError, Limits};
use bw_core::ops::node_world;
use bw_ir::{IrScene, MeshId, NodeId};
use bw_math::{IDENTITY, Mat4, Vec3, add, cross, length, mat4_transform_point, scale, sub};
use bw_skinning::rigid::eigen_sym3;
use bw_skinning::topology::{Topology, default_weld_eps};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Where one mesh is placed in the scene.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshInstance {
    /// Index into `IrScene::meshes`.
    pub mesh_index: usize,
    /// The node placing it; `None` for a mesh no node references (it is
    /// analysed in its own space, identity transform).
    pub node: Option<NodeId>,
    /// Node world matrix (column-major).
    pub model: Mat4,
    /// The node or one of its ancestors is hidden.
    pub hidden: bool,
}

/// Every mesh placement, in node order, then unreferenced meshes in mesh
/// order. Node-less entries have `node: None`.
pub fn mesh_instances(scene: &IrScene) -> Vec<MeshInstance> {
    let mesh_index: HashMap<MeshId, usize> = scene.meshes.iter().enumerate().rev().map(|(i, m)| (m.id, i)).collect();
    let node_index: HashMap<NodeId, usize> = scene.nodes.iter().enumerate().rev().map(|(i, n)| (n.id, i)).collect();
    let mut referenced = vec![false; scene.meshes.len()];
    let mut out = Vec::new();
    for n in &scene.nodes {
        let Some(&mi) = n.mesh.and_then(|m| mesh_index.get(&m)) else { continue };
        referenced[mi] = true;
        let hidden = bw_core::ops::node_ancestors(scene, n.id).any(|a| node_index.get(&a).is_some_and(|&i| !scene.nodes[i].visible));
        out.push(MeshInstance { mesh_index: mi, node: Some(n.id), model: node_world(scene, n.id), hidden });
    }
    for (mi, r) in referenced.iter().enumerate() {
        if !r {
            out.push(MeshInstance { mesh_index: mi, node: None, model: IDENTITY, hidden: false });
        }
    }
    out
}

/// One placed mesh, welded, in world space.
#[derive(Debug, Clone)]
pub struct WorldPart {
    pub mesh: MeshId,
    pub node: Option<NodeId>,
    pub name: String,
    /// Welded topology; `topo.positions` are **world** positions.
    pub topo: Topology,
}

/// The parts to analyse, plus their welded points and triangles
/// concatenated (part after part) for whole-scene queries.
#[derive(Debug, Clone)]
pub struct WorldGeometry {
    pub parts: Vec<WorldPart>,
    /// Welded world positions of all parts.
    pub points: Vec<Vec3>,
    /// Non-degenerate triangles over `points`.
    pub tris: Vec<[u32; 3]>,
    /// `points` range of part `i` is `offsets[i]..offsets[i + 1]`.
    pub offsets: Vec<u32>,
    /// What was skipped or assumed while gathering (hidden nodes, meshes
    /// without a node). Never empty-handed: every skip is listed here.
    pub notes: Vec<String>,
    /// Original (unwelded) vertices gathered.
    pub source_vertices: usize,
}

impl WorldGeometry {
    /// Points used by at least one triangle, ascending.
    pub fn surface_points(&self) -> Vec<u32> {
        let mut used = vec![false; self.points.len()];
        for t in &self.tris {
            for &v in t {
                used[v as usize] = true;
            }
        }
        (0..self.points.len() as u32).filter(|&i| used[i as usize]).collect()
    }
}

/// Gather `meshes` (by `IrMesh::id`; `None` = every visible mesh) in
/// world space. Explicitly listed meshes are used even when hidden.
pub fn world_geometry(scene: &IrScene, meshes: Option<&[u32]>, limits: &Limits) -> Result<WorldGeometry, AutoError> {
    limits.check()?;
    if let Some(sel) = meshes {
        let missing: Vec<u32> = sel.iter().copied().filter(|id| scene.mesh(*id).is_none()).collect();
        if !missing.is_empty() {
            return Err(AutoError::Unsuitable(format!("mesh id(s) {missing:?} are not in the scene")));
        }
    }
    let mut notes = Vec::new();
    let mut chosen = Vec::new();
    let mut hidden = 0usize;
    for inst in mesh_instances(scene) {
        let m = &scene.meshes[inst.mesh_index];
        match meshes {
            Some(sel) if !sel.contains(&m.id) => continue,
            None if inst.hidden => {
                hidden += 1;
                notes.push(format!("'{}' is hidden (node {}); skipped", m.name, inst.node.unwrap_or_default()));
                continue;
            }
            _ => {}
        }
        if inst.node.is_none() {
            notes.push(format!("'{}' is not placed by any node; analysed in its own space", m.name));
        }
        chosen.push(inst);
    }
    if chosen.is_empty() {
        if hidden > 0 {
            return Err(AutoError::Unsuitable(format!("all {hidden} mesh placement(s) are hidden; show one or select it explicitly")));
        }
        return Err(AutoError::NoMesh);
    }
    let source_vertices: usize = chosen.iter().map(|i| scene.meshes[i.mesh_index].positions.len()).sum();
    limits.vertices(source_vertices)?;
    let mut g = WorldGeometry { parts: Vec::new(), points: Vec::new(), tris: Vec::new(), offsets: vec![0], notes, source_vertices };
    for inst in chosen {
        limits.check()?;
        let m = &scene.meshes[inst.mesh_index];
        let mut topo = Topology::new(&m.positions, &m.indices, default_weld_eps(&m.positions));
        for p in &mut topo.positions {
            *p = mat4_transform_point(&inst.model, *p);
        }
        let base = g.points.len() as u32;
        g.points.extend_from_slice(&topo.positions);
        g.tris.extend(topo.triangles.iter().map(|t| [t[0] + base, t[1] + base, t[2] + base]));
        g.offsets.push(g.points.len() as u32);
        g.parts.push(WorldPart { mesh: m.id, node: inst.node, name: m.name.clone(), topo });
    }
    Ok(g)
}

/// Axis-aligned bounds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}

impl Bounds {
    pub fn of(points: impl IntoIterator<Item = Vec3>) -> Self {
        let (min, max) = bw_skinning::topology::bounds(points.into_iter());
        Self { min, max }
    }
    pub fn center(&self) -> Vec3 {
        scale(add(self.min, self.max), 0.5)
    }
    pub fn size(&self) -> Vec3 {
        sub(self.max, self.min)
    }
    pub fn diagonal(&self) -> f64 {
        length(self.size())
    }
}

/// Principal frame: centroid, axes by decreasing variance, variances.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub centroid: Vec3,
    /// Unit axes, largest variance first; each with its largest component
    /// positive (stable sign).
    pub axes: [Vec3; 3],
    /// Variances along `axes` (descending).
    pub eigenvalues: [f64; 3],
    /// `true`: weighted by triangle area (uniform over the surface);
    /// `false`: by vertex (point clouds).
    pub area_weighted: bool,
}

fn canonical(v: Vec3) -> Vec3 {
    let k = (0..3).fold(0, |best, i| if v[i].abs() > v[best].abs() + 1e-12 { i } else { best });
    if v[k] < 0.0 { scale(v, -1.0) } else { v }
}

fn frame_from(centroid: Vec3, m: [[f64; 3]; 3], area_weighted: bool) -> Frame {
    let (vals, vecs) = eigen_sym3(m);
    Frame { centroid, axes: vecs.map(canonical), eigenvalues: vals.map(|v| v.max(0.0)), area_weighted }
}

pub fn triangle_area(a: Vec3, b: Vec3, c: Vec3) -> f64 {
    0.5 * length(cross(sub(b, a), sub(c, a)))
}

/// Area-weighted frame of a surface (exact second moments of uniformly
/// dense triangles). `None` when the total area is zero.
pub fn surface_frame(points: &[Vec3], tris: &[[u32; 3]]) -> Option<Frame> {
    let mut area = 0.0;
    let mut c = [0.0; 3];
    for t in tris {
        let (a, b, d) = (points[t[0] as usize], points[t[1] as usize], points[t[2] as usize]);
        let w = triangle_area(a, b, d);
        area += w;
        c = add(c, scale(add(add(a, b), d), w / 3.0));
    }
    if !(area > 0.0 && area.is_finite()) {
        return None;
    }
    c = scale(c, 1.0 / area);
    // ∫ x xᵀ dA over a triangle = A/12 · (Σ vᵢvᵢᵀ + s sᵀ), s = Σ vᵢ, taken
    // about the centroid to avoid cancellation.
    let mut m = [[0.0f64; 3]; 3];
    for t in tris {
        let v = [sub(points[t[0] as usize], c), sub(points[t[1] as usize], c), sub(points[t[2] as usize], c)];
        let w = triangle_area(points[t[0] as usize], points[t[1] as usize], points[t[2] as usize]) / 12.0;
        let s = add(add(v[0], v[1]), v[2]);
        for (i, row) in m.iter_mut().enumerate() {
            for (j, x) in row.iter_mut().enumerate() {
                *x += w * (v[0][i] * v[0][j] + v[1][i] * v[1][j] + v[2][i] * v[2][j] + s[i] * s[j]);
            }
        }
    }
    for row in &mut m {
        for x in row.iter_mut() {
            *x /= area;
        }
    }
    Some(frame_from(c, m, true))
}

/// Vertex-weighted frame. `None` for no points.
pub fn point_frame(points: &[Vec3]) -> Option<Frame> {
    if points.is_empty() {
        return None;
    }
    let n = points.len() as f64;
    let c = scale(points.iter().fold([0.0; 3], |acc, p| add(acc, *p)), 1.0 / n);
    let mut m = [[0.0f64; 3]; 3];
    for p in points {
        let d = sub(*p, c);
        for (i, row) in m.iter_mut().enumerate() {
            for (j, x) in row.iter_mut().enumerate() {
                *x += d[i] * d[j] / n;
            }
        }
    }
    Some(frame_from(c, m, false))
}

/// Serializable copy of [`bw_skinning::topology::MeshStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifoldStats {
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
    pub non_manifold_triangles: usize,
    pub degenerate_triangles: usize,
    pub invalid_indices: usize,
    pub isolated_vertices: usize,
}

/// One connected piece of a mesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandReport {
    /// Island id within its mesh (`Topology::island`).
    pub index: u32,
    pub bounds: Bounds,
    /// Area-weighted when the island has triangles, else vertex mean.
    pub frame: Frame,
    /// Welded vertices.
    pub vertices: usize,
    pub triangles: usize,
    pub area: f64,
}

/// One placed mesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshReport {
    pub mesh: MeshId,
    pub node: Option<NodeId>,
    pub name: String,
    pub vertices: usize,
    pub welded_vertices: usize,
    /// Non-degenerate triangles.
    pub triangles: usize,
    pub area: f64,
    pub bounds: Bounds,
    /// `None` only for a mesh without vertices.
    pub frame: Option<Frame>,
    pub islands: Vec<IslandReport>,
    pub stats: ManifoldStats,
    /// Plain-language issues, e.g. "3 non-manifold edges".
    pub quality: Vec<String>,
}

/// Result of [`analyze`]: per-mesh reports and the whole selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshAnalysis {
    pub meshes: Vec<MeshReport>,
    pub vertices: usize,
    pub welded_vertices: usize,
    pub triangles: usize,
    pub islands: usize,
    pub area: f64,
    pub bounds: Bounds,
    /// Area-weighted frame of every triangle together.
    pub frame: Frame,
    /// Every issue of every mesh (prefixed with the mesh name) and every
    /// gathering note.
    pub quality: Vec<String>,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn quality_of(r: &MeshReport) -> Vec<String> {
    let s = r.stats;
    let mut q = Vec::new();
    if r.vertices == 0 {
        q.push("empty: no vertices".to_string());
        return q;
    }
    if r.triangles == 0 {
        if s.degenerate_triangles + s.invalid_indices > 0 {
            q.push(format!("no usable triangles: all {} are degenerate or invalid", s.degenerate_triangles + s.invalid_indices));
        } else {
            q.push("point cloud: no triangles".to_string());
        }
    }
    if s.non_manifold_edges > 0 {
        q.push(format!("{} ({} triangles touch them)", plural(s.non_manifold_edges, "non-manifold edge", "non-manifold edges"), s.non_manifold_triangles));
    }
    if s.boundary_edges > 0 {
        q.push(format!("{} (open borders or holes)", plural(s.boundary_edges, "boundary edge", "boundary edges")));
    }
    if s.degenerate_triangles > 0 && r.triangles > 0 {
        q.push(format!("{} ignored (zero area or repeated vertex)", plural(s.degenerate_triangles, "degenerate triangle", "degenerate triangles")));
    }
    if s.invalid_indices > 0 && r.triangles > 0 {
        q.push(format!("{} ignored (index out of range)", plural(s.invalid_indices, "triangle with an invalid index", "triangles with invalid indices")));
    }
    if s.isolated_vertices > 0 && r.triangles > 0 {
        q.push(format!("{} not used by any triangle", plural(s.isolated_vertices, "vertex", "vertices")));
    }
    q
}

fn report_part(part: &WorldPart, limits: &Limits) -> Result<MeshReport, AutoError> {
    let t = &part.topo;
    let st = t.stats;
    let stats = ManifoldStats {
        boundary_edges: st.boundary_edges,
        non_manifold_edges: st.non_manifold_edges,
        non_manifold_triangles: st.non_manifold_triangles,
        degenerate_triangles: st.degenerate_triangles,
        invalid_indices: st.invalid_indices,
        isolated_vertices: st.isolated_vertices,
    };
    let mut by_island: Vec<Vec<[u32; 3]>> = vec![Vec::new(); t.island_count];
    for tri in &t.triangles {
        by_island[t.island[tri[0] as usize] as usize].push(*tri);
    }
    let mut islands = Vec::with_capacity(t.island_count);
    for (i, verts) in t.island_vertices().into_iter().enumerate() {
        if i % 64 == 0 {
            limits.check()?;
        }
        let pts: Vec<Vec3> = verts.iter().map(|&w| t.positions[w as usize]).collect();
        let tris = &by_island[i];
        let area: f64 = tris.iter().map(|x| triangle_area(t.positions[x[0] as usize], t.positions[x[1] as usize], t.positions[x[2] as usize])).sum();
        let Some(frame) = surface_frame(&t.positions, tris).or_else(|| point_frame(&pts)) else { continue };
        islands.push(IslandReport { index: i as u32, bounds: Bounds::of(pts.iter().copied()), frame, vertices: verts.len(), triangles: tris.len(), area });
    }
    let area = islands.iter().map(|i| i.area).sum();
    let mut r = MeshReport {
        mesh: part.mesh,
        node: part.node,
        name: part.name.clone(),
        vertices: st.vertices,
        welded_vertices: st.welded_vertices,
        triangles: st.triangles,
        area,
        bounds: Bounds::of(t.positions.iter().copied()),
        frame: surface_frame(&t.positions, &t.triangles).or_else(|| point_frame(&t.positions)),
        islands,
        stats,
        quality: Vec::new(),
    };
    r.quality = quality_of(&r);
    Ok(r)
}

/// Measure already-gathered geometry. Fails with `Unsuitable` when there
/// is no usable triangle at all (point clouds, all-degenerate input).
pub fn analyze_geometry(g: &WorldGeometry, limits: &Limits) -> Result<MeshAnalysis, AutoError> {
    let mut meshes = Vec::with_capacity(g.parts.len());
    for p in &g.parts {
        limits.check()?;
        meshes.push(report_part(p, limits)?);
    }
    let mut quality = g.notes.clone();
    for m in &meshes {
        quality.extend(m.quality.iter().map(|q| format!("{}: {q}", m.name)));
    }
    let vertices: usize = meshes.iter().map(|m| m.vertices).sum();
    if vertices == 0 {
        return Err(AutoError::NoMesh);
    }
    let Some(frame) = surface_frame(&g.points, &g.tris) else {
        let degenerate: usize = meshes.iter().map(|m| m.stats.degenerate_triangles + m.stats.invalid_indices).sum();
        return Err(AutoError::Unsuitable(if degenerate > 0 {
            format!("no usable triangles: all {degenerate} are degenerate or invalid; repair the mesh first")
        } else {
            format!("point cloud: {vertices} vertices but no triangles; automatic analysis needs a surface, place landmarks manually")
        }));
    };
    Ok(MeshAnalysis {
        vertices,
        welded_vertices: g.points.len(),
        triangles: g.tris.len(),
        islands: meshes.iter().map(|m| m.islands.len()).sum(),
        area: meshes.iter().map(|m| m.area).sum(),
        bounds: Bounds::of(g.points.iter().copied()),
        frame,
        meshes,
        quality,
    })
}

/// Stage A analysis of `meshes` (by id; `None` = every visible mesh).
pub fn analyze(scene: &IrScene, meshes: Option<&[u32]>, limits: &Limits) -> Result<MeshAnalysis, AutoError> {
    let g = world_geometry(scene, meshes, limits)?;
    analyze_geometry(&g, limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{self, TriMesh, scene_of};
    use bw_math::{Trs, dot};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn close(a: Vec3, b: Vec3, eps: f64) -> bool {
        length(sub(a, b)) <= eps
    }

    #[test]
    fn box_frame_bounds_and_counts() {
        let s = scene_of(vec![TriMesh::cuboid([1.0, 2.0, 3.0], [2.0, 0.5, 1.0])]);
        let a = analyze(&s, None, &Limits::default()).unwrap();
        assert_eq!((a.vertices, a.triangles, a.islands), (8, 12, 1));
        assert!(close(a.frame.centroid, [1.0, 2.0, 3.0], 1e-6));
        assert!(close(a.bounds.min, [-1.0, 1.5, 2.0], 1e-6) && close(a.bounds.max, [3.0, 2.5, 4.0], 1e-6));
        assert!((a.area - 2.0 * (4.0 * 1.0 + 4.0 * 2.0 + 1.0 * 2.0)).abs() < 1e-5);
        assert!(a.frame.area_weighted);
        // Longest side X, then Z, then Y.
        assert!(close(a.frame.axes[0], [1.0, 0.0, 0.0], 1e-6), "{:?}", a.frame.axes);
        assert!(close(a.frame.axes[1], [0.0, 0.0, 1.0], 1e-6) && close(a.frame.axes[2], [0.0, 1.0, 0.0], 1e-6));
        assert!(a.frame.eigenvalues[0] > a.frame.eigenvalues[1] && a.frame.eigenvalues[1] > a.frame.eigenvalues[2]);
        assert!(a.quality.is_empty(), "{:?}", a.quality);
        assert_eq!(a.meshes[0].islands.len(), 1);
    }

    #[test]
    fn area_weighting_ignores_vertex_density() {
        // A finely tessellated sphere on one side and a coarse box on the
        // other with equal areas: the centroid is midway, not pulled to the
        // dense sphere as a vertex mean would be.
        let r = 0.5f64;
        let area = 4.0 * std::f64::consts::PI * r * r;
        let h = (area / 6.0).sqrt() / 2.0;
        let m = TriMesh::union(&[TriMesh::sphere([-2.0, 0.0, 0.0], r, 40, 80), TriMesh::cuboid([2.0, 0.0, 0.0], [h, h, h])]);
        let a = analyze(&scene_of(vec![m]), None, &Limits::default()).unwrap();
        assert!(a.frame.centroid[0].abs() < 0.02, "{:?}", a.frame.centroid);
        let pts: Vec<Vec3> = a.meshes[0].islands.iter().map(|i| i.frame.centroid).collect();
        assert!(close(pts[0], [-2.0, 0.0, 0.0], 1e-3) && close(pts[1], [2.0, 0.0, 0.0], 1e-6));
        assert!(!point_frame(&[[0.0; 3], [1.0, 0.0, 0.0]]).unwrap().area_weighted);
    }

    #[test]
    fn islands_follow_node_transforms() {
        let mut s = scene_of(vec![testmesh::humanoid(2)]);
        s.nodes[0].local = Trs { t: [10.0, 0.0, 0.0], ..Trs::IDENTITY };
        let a = analyze(&s, None, &Limits::default()).unwrap();
        assert_eq!(a.islands, 9);
        let m = &a.meshes[0];
        assert_eq!(m.node, Some(1));
        assert!((a.frame.centroid[0] - 10.0).abs() < 1e-6, "{:?}", a.frame.centroid);
        // Height is the main axis.
        assert!(dot(a.frame.axes[0], [0.0, 1.0, 0.0]).abs() > 0.95, "{:?}", a.frame.axes);
        let torso = &m.islands[0];
        assert!(close(torso.frame.axes[0], [0.0, 1.0, 0.0], 1e-6) && torso.triangles > 0 && torso.area > 0.0);
        assert!(m.islands.iter().all(|i| i.bounds.min[0] >= 9.0));
    }

    #[test]
    fn quality_lists_manifold_problems_in_plain_words() {
        let s = scene_of(vec![testmesh::non_manifold(), TriMesh::cuboid([3.0; 3], [1.0; 3])]);
        let a = analyze(&s, None, &Limits::default()).unwrap();
        assert_eq!(a.meshes[0].stats.non_manifold_edges, 1);
        assert_eq!(a.meshes[0].stats.boundary_edges, 3);
        assert!(a.quality.iter().any(|q| q == "mesh1: 1 non-manifold edge (3 triangles touch them)"), "{:?}", a.quality);
        assert!(a.quality.iter().any(|q| q.contains("3 boundary edges")));
        assert!(a.meshes[1].quality.is_empty());
        // A mesh mixing good and degenerate triangles keeps the good ones.
        let mut m = TriMesh::cuboid([0.0; 3], [1.0; 3]);
        m.indices.extend_from_slice(&[0, 0, 1, 0, 1, 99]);
        let a = analyze(&scene_of(vec![m]), None, &Limits::default()).unwrap();
        assert_eq!(a.triangles, 12);
        assert!(a.quality.iter().any(|q| q.contains("1 degenerate triangle ignored")) && a.quality.iter().any(|q| q.contains("invalid index")), "{:?}", a.quality);
    }

    #[test]
    fn point_clouds_empty_and_missing_input_fail_with_reasons() {
        let l = Limits::default();
        assert_eq!(analyze(&IrScene::default(), None, &l), Err(AutoError::NoMesh));
        match analyze(&scene_of(vec![testmesh::point_cloud(50)]), None, &l) {
            Err(AutoError::Unsuitable(m)) => assert!(m.starts_with("point cloud: 50 vertices"), "{m}"),
            other => panic!("{other:?}"),
        }
        match analyze(&scene_of(vec![testmesh::degenerate()]), None, &l) {
            Err(AutoError::Unsuitable(m)) => assert!(m.contains("degenerate"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(analyze(&scene_of(vec![TriMesh::default()]), None, &l), Err(AutoError::NoMesh));
        assert!(matches!(analyze(&scene_of(vec![testmesh::humanoid(1)]), Some(&[42]), &l), Err(AutoError::Unsuitable(m)) if m.contains("[42]")));
        // A point cloud next to a real mesh is reported, not fatal.
        let a = analyze(&scene_of(vec![testmesh::point_cloud(5), TriMesh::cuboid([0.0; 3], [1.0; 3])]), None, &l).unwrap();
        assert!(a.quality.contains(&"mesh1: point cloud: no triangles".to_string()), "{:?}", a.quality);
        assert!(a.meshes[0].frame.is_some_and(|f| !f.area_weighted));
    }

    #[test]
    fn selection_hidden_and_unplaced_meshes_are_explicit() {
        let l = Limits::default();
        let mut s = scene_of(vec![TriMesh::cuboid([0.0; 3], [1.0; 3]), TriMesh::cuboid([5.0, 0.0, 0.0], [1.0; 3])]);
        s.nodes[1].visible = false;
        let a = analyze(&s, None, &l).unwrap();
        assert_eq!(a.meshes.len(), 1);
        assert!(a.quality.iter().any(|q| q.contains("'mesh2' is hidden")), "{:?}", a.quality);
        let b = analyze(&s, Some(&[2]), &l).unwrap();
        assert_eq!(b.meshes[0].mesh, 2);
        s.nodes[0].visible = false;
        assert!(matches!(analyze(&s, None, &l), Err(AutoError::Unsuitable(m)) if m.contains("hidden")));
        // A mesh without a node is analysed in its own space, with a note.
        s.nodes.clear();
        let c = analyze(&s, None, &l).unwrap();
        assert_eq!(c.meshes.len(), 2);
        assert!(c.meshes.iter().all(|m| m.node.is_none()));
        assert!(c.quality.iter().any(|q| q.contains("not placed by any node")));
        // Instanced twice: two parts.
        let mut s = scene_of(vec![TriMesh::cuboid([0.0; 3], [1.0; 3])]);
        let mut n2 = s.nodes[0].clone();
        n2.id = 9;
        n2.local.t = [4.0, 0.0, 0.0];
        s.nodes.push(n2);
        let d = analyze(&s, None, &l).unwrap();
        assert_eq!(d.meshes.len(), 2);
        assert!((d.frame.centroid[0] - 2.0).abs() < 1e-9);
    }

    #[test]
    fn limits_cancel_and_bound() {
        let s = scene_of(vec![testmesh::humanoid(2)]);
        let flag = Arc::new(AtomicBool::new(true));
        assert_eq!(analyze(&s, None, &Limits { cancel: Some(flag), ..Default::default() }), Err(AutoError::Cancelled));
        assert!(matches!(analyze(&s, None, &Limits { max_vertices: 10, ..Default::default() }), Err(AutoError::TooLarge(_))));
    }

    #[test]
    fn analysis_is_deterministic_and_serializes() {
        let s = scene_of(vec![testmesh::humanoid(3), testmesh::asymmetric(), testmesh::non_manifold()]);
        let a = analyze(&s, None, &Limits::default()).unwrap();
        let b = analyze(&s, None, &Limits::default()).unwrap();
        let (ja, jb) = (serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
        assert_eq!(ja, jb);
        assert_eq!(serde_json::from_str::<MeshAnalysis>(&ja).unwrap(), a);
    }
}
