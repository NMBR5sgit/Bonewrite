//! Curve skeleton (spec §11.2 Stage B "Medial-axis/skeleton extraction ...
//! to propose a starting skeleton, always editable"; ADR-0031).
//!
//! # Algorithm (geodesic level-set Reeb graph)
//!
//! Per mesh island, largest first:
//!
//! 1. Weld ([`Topology`]) and pick the *root point*: the caller's hint, or
//!    the area-weighted centroid of the island. The root vertex is the
//!    welded vertex nearest to it (ties: lowest index).
//! 2. Geodesic distance from the root vertex with Dijkstra over edge
//!    lengths, bucketed into level sets `floor(d / w)`. The width `w` is
//!    `resolution × bbox diagonal`, raised to twice the island's median
//!    edge length on coarse meshes (a band thinner than an edge falls apart).
//! 3. Connected components of each level set are the graph *nodes*, placed
//!    at their area-weighted centroid, with the area-weighted mean distance
//!    to it as the cross-section radius. Two nodes are joined when a mesh
//!    edge connects their components.
//! 4. The graph is reduced to a tree by breadth-first search from the root
//!    vertex's node (cycles: handles, holes, tessellation noise). A broken
//!    cycle longer than twice the minimum branch length is a loop
//!    candidate; on a manifold island the count is capped by the genus
//!    from the Euler characteristic (`V − E + F = 2 − 2g − b`), because a
//!    level-set graph of a genus-g surface has exactly g independent
//!    cycles and the rest is sampling noise. Real loops (torus, handle) are
//!    reported and lower the confidence.
//! 5. The tree is re-rooted at the node nearest the root point, then short
//!    spurs are pruned one at a time, shortest first: a leaf branch shorter
//!    than `max(min_branch × diag, spur_radius_factor × junction radius)`.
//!    Pruned nodes hand their vertices to the junction, so the segmentation
//!    keeps every vertex. A tree that ends up a simple path is re-rooted at
//!    its thicker end (a snake's head, not its tail tip).
//! 6. Chains run between the root, junctions (3+ neighbours) and ends; their
//!    interior points are lightly smoothed and resampled into bones.
//!
//! Level sets of geodesic distance follow the shape (a ring travels along a
//! limb) and need no voxelisation, so the method is cheap, deterministic and
//! works on open or non-manifold meshes (it only needs edge adjacency). It
//! is not a true medial axis: node centroids lie inside tubes but may leave
//! a strongly bent or very flat part; the `joints_inside` metric measures
//! that.
//!
//! Islands below `min_island_fraction` of the total area are reported and
//! left unassigned; every other island gets its own tree (its own root
//! bone in the proposal).

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, VecDeque};

use bw_core::rig_tools;
use bw_core::{BoneProps, Cmd, CmdError};
use bw_ir::{BoneRole, BoneSide, ConstraintKind, IrScene, IrSkeleton, MeshId, SkeletonId, Target};
use bw_math::{IDENTITY, Mat4, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, scale, sub};
use bw_skinning::topology::{Topology, default_weld_eps, to_f64};
use serde::{Deserialize, Serialize};

use crate::classify::{ChainKind, Classification, ClassifySettings, classify};
use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewBone, PreviewPlane, PreviewRegion, Proposal, ProposalKind};

/// "No node / no chain" in the segmentation arrays.
pub const NONE: u32 = u32::MAX;

/// How chains are cut into bones.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Segments {
    /// Exactly this many bones per chain (at least 1).
    Count(u32),
    /// Bones about this long, as a fraction of the bounding-box diagonal.
    Length(f64),
}

/// Curve-skeleton settings. Lengths are fractions of the mesh's
/// bounding-box diagonal, so they work at any scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkeletonSettings {
    /// Level-set width (fraction of the diagonal). Smaller: more nodes,
    /// finer detail, more noise.
    pub resolution: f64,
    /// Leaf branches shorter than this (fraction of the diagonal) are spurs.
    pub min_branch: f64,
    /// Leaf branches shorter than this many junction radii are spurs too
    /// (bumps and the surface-to-axis stub at the root vertex).
    pub spur_radius_factor: f64,
    pub segments: Segments,
    /// Upper bound of bones per chain.
    pub max_bones_per_chain: u32,
    /// Root point (world space); default: the largest island's centroid.
    pub root_hint: Option<Vec3>,
    /// Up direction (world); legs are the chains whose ends are lowest.
    pub up: Vec3,
    /// Symmetry plane (e.g. from the symmetry analyser); `None`: guessed.
    pub plane: Option<PreviewPlane>,
    /// Islands with less than this share of the total area are reported
    /// and skipped.
    pub min_island_fraction: f64,
    /// Name of the proposed skeleton.
    pub skeleton_name: String,
}

impl Default for SkeletonSettings {
    fn default() -> Self {
        Self {
            resolution: 0.02,
            min_branch: 0.05,
            spur_radius_factor: 1.25,
            segments: Segments::Length(0.08),
            max_bones_per_chain: 16,
            root_hint: None,
            up: [0.0, 1.0, 0.0],
            plane: None,
            min_island_fraction: 0.02,
            skeleton_name: "Curve skeleton".to_string(),
        }
    }
}

/// A graph node: one level-set component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkelNode {
    /// Area-weighted centroid (world).
    pub position: Vec3,
    /// Area-weighted mean distance of its vertices to `position`.
    pub radius: f64,
    /// Surface area it covers (after pruned spurs were merged in).
    pub area: f64,
    /// Level-set index (geodesic distance / level width).
    pub level: u32,
    pub island: u32,
    /// Original mesh vertices assigned to it.
    pub vertices: u32,
}

/// A run of nodes between the root, junctions and ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkelChain {
    /// Node ids; the first is the junction (or root) it starts from.
    pub nodes: Vec<u32>,
    /// Smoothed positions, one per node.
    pub points: Vec<Vec3>,
    /// Cross-section radius per node.
    pub radii: Vec<f64>,
    /// The chain ending where this one starts.
    pub parent: Option<u32>,
    /// Arc length of `points`.
    pub length: f64,
    /// Ends in a leaf (an extremity).
    pub terminal: bool,
    pub island: u32,
}

impl SkelChain {
    pub fn base(&self) -> Vec3 {
        self.points[0]
    }

    pub fn tip(&self) -> Vec3 {
        self.points[self.points.len() - 1]
    }

    /// Mean cross-section radius, the start junction excluded.
    pub fn mean_radius(&self) -> f64 {
        let r = if self.radii.len() > 1 { &self.radii[1..] } else { &self.radii[..] };
        if r.is_empty() { 0.0 } else { r.iter().sum::<f64>() / r.len() as f64 }
    }

    /// The point at arc length `s` (clamped).
    pub fn at(&self, s: f64) -> Vec3 {
        point_at(&self.points, s)
    }
}

/// What happened to one mesh island.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandReport {
    /// [`Topology`] island index.
    pub island: u32,
    pub vertices: u32,
    pub area: f64,
    /// Root node, when the island was processed.
    pub root: Option<u32>,
    /// Level-set width used (world units), when processed.
    pub level_width: Option<f64>,
    /// Why it was skipped.
    pub skipped: Option<String>,
}

/// The extracted graph and the vertex segmentation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveSkeleton {
    pub mesh: MeshId,
    /// Bounding-box diagonal of the analysed geometry.
    pub diag: f64,
    pub up: Vec3,
    pub nodes: Vec<SkelNode>,
    /// Tree edges `[parent, child]`.
    pub edges: Vec<[u32; 2]>,
    /// In depth-first order from each root; parents before children.
    pub chains: Vec<SkelChain>,
    /// Root node per processed island, largest island first.
    pub roots: Vec<u32>,
    /// Per original mesh vertex: its node, or [`NONE`] (skipped island,
    /// unused vertex). Public so weighting can use it as influence regions.
    pub vertex_node: Vec<u32>,
    pub islands: Vec<IslandReport>,
    /// Graph cycles removed to get a tree.
    pub cycles_broken: u32,
    /// Of those, real loops (longer than twice the minimum branch).
    pub large_cycles: u32,
    pub spurs_pruned: u32,
    pub warnings: Vec<String>,
    pub evidence: Vec<String>,
}

impl CurveSkeleton {
    /// Per node: the chain it belongs to (a junction belongs to the chain
    /// ending in it; a root to its first chain).
    pub fn node_chain(&self) -> Vec<u32> {
        let mut out = vec![NONE; self.nodes.len()];
        for (ci, c) in self.chains.iter().enumerate() {
            for &n in &c.nodes[1..] {
                out[n as usize] = ci as u32;
            }
        }
        for (ci, c) in self.chains.iter().enumerate() {
            let n = c.nodes[0] as usize;
            if out[n] == NONE {
                out[n] = ci as u32;
            }
        }
        out
    }

    /// Per original mesh vertex: its chain, or [`NONE`].
    pub fn vertex_chain(&self) -> Vec<u32> {
        let nc = self.node_chain();
        self.vertex_node.iter().map(|&n| if n == NONE { NONE } else { nc[n as usize] }).collect()
    }

    /// Share of mesh vertices assigned to a node.
    pub fn coverage(&self) -> f64 {
        if self.vertex_node.is_empty() {
            return 0.0;
        }
        self.vertex_node.iter().filter(|&&n| n != NONE).count() as f64 / self.vertex_node.len() as f64
    }

    /// Chains of one island.
    pub fn island_chains(&self, island: u32) -> Vec<u32> {
        (0..self.chains.len() as u32).filter(|&c| self.chains[c as usize].island == island).collect()
    }

    /// Sorted original vertices of every chain.
    pub fn chain_vertices(&self) -> Vec<Vec<u32>> {
        let mut out = vec![Vec::new(); self.chains.len()];
        for (v, c) in self.vertex_chain().into_iter().enumerate() {
            if c != NONE {
                out[c as usize].push(v as u32);
            }
        }
        out
    }
}

// ---------------------------------------------------------------- geometry

/// World-space triangles of one mesh (crate-internal input of every
/// Stage B analyser).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Geo {
    pub mesh: MeshId,
    pub positions: Vec<Vec3>,
    pub indices: Vec<u32>,
}

impl Geo {
    /// Mesh `mesh` in world space (the first node showing it places it).
    pub(crate) fn from_scene(scene: &IrScene, mesh: MeshId) -> Result<Self, AutoError> {
        let m = scene.mesh(mesh).ok_or(AutoError::NoMesh)?;
        if m.indices.len() < 3 || m.positions.is_empty() {
            return Err(AutoError::NoMesh);
        }
        let w = scene.nodes.iter().find(|n| n.mesh == Some(mesh)).map_or(IDENTITY, |n| bw_core::ops::node_world(scene, n.id));
        let positions = m.positions.iter().map(|p| mat4_transform_point(&w, to_f64(*p))).collect();
        Ok(Self { mesh, positions, indices: m.indices.clone() })
    }

    /// The triangles whose three corners are all in `keep` (a submesh with
    /// the same vertex numbering).
    pub(crate) fn restricted(&self, keep: &[bool]) -> Self {
        let indices = self
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|t| t.iter().all(|&i| keep.get(i as usize).copied().unwrap_or(false)))
            .flatten()
            .copied()
            .collect();
        Self { mesh: self.mesh, positions: self.positions.clone(), indices }
    }

    pub(crate) fn f32_positions(&self) -> Vec<[f32; 3]> {
        self.positions.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect()
    }

    pub(crate) fn topology(&self) -> Topology {
        let p = self.f32_positions();
        Topology::new(&p, &self.indices, default_weld_eps(&p))
    }

    /// Valid, non-degenerate triangles as corner positions.
    pub(crate) fn triangles(&self) -> Vec<[Vec3; 3]> {
        let n = self.positions.len();
        self.indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|t| t.iter().all(|&i| (i as usize) < n))
            .map(|t| [self.positions[t[0] as usize], self.positions[t[1] as usize], self.positions[t[2] as usize]])
            .filter(|t| t.iter().flatten().all(|v| v.is_finite()) && length(cross(sub(t[1], t[0]), sub(t[2], t[0]))) > 1e-300)
            .collect()
    }
}

/// Bounding-box diagonal of finite points.
pub(crate) fn diagonal(points: impl Iterator<Item = Vec3>) -> f64 {
    let (lo, hi) = bw_skinning::topology::bounds(points.filter(|p| p.iter().all(|v| v.is_finite())));
    length(sub(hi, lo))
}

/// Arc length of a polyline.
pub(crate) fn arc_length(points: &[Vec3]) -> f64 {
    points.windows(2).map(|w| length(sub(w[1], w[0]))).sum()
}

/// The point at arc length `s` along `points` (clamped to the ends).
pub(crate) fn point_at(points: &[Vec3], s: f64) -> Vec3 {
    if points.is_empty() {
        return [0.0; 3];
    }
    let mut acc = 0.0;
    for w in points.windows(2) {
        let l = length(sub(w[1], w[0]));
        if acc + l >= s && l > 0.0 {
            let t = ((s - acc) / l).clamp(0.0, 1.0);
            return add(w[0], scale(sub(w[1], w[0]), t));
        }
        acc += l;
    }
    if s <= 0.0 { points[0] } else { points[points.len() - 1] }
}

/// `n` equal-arc-length segments of `points`: `n + 1` joints.
pub fn resample(points: &[Vec3], n: usize) -> Vec<Vec3> {
    let n = n.max(1);
    let total = arc_length(points);
    (0..=n).map(|k| point_at(points, total * k as f64 / n as f64)).collect()
}

/// Inside test by ray parity: three axis-aligned rays, majority vote.
/// Each axis has a uniform grid over the projected bounding box, so a query
/// only visits the triangles over its cell.
pub(crate) struct Volume {
    tris: Vec<[Vec3; 3]>,
    grids: Vec<Grid2>,
    /// The mesh has boundary edges: parity is approximate.
    pub open: bool,
}

struct Grid2 {
    axis: usize,
    lo: [f64; 2],
    cell: [f64; 2],
    n: usize,
    cells: Vec<Vec<u32>>,
}

const GRID: usize = 48;

impl Volume {
    pub(crate) fn new(geo: &Geo) -> Self {
        let tris = geo.triangles();
        let topo = geo.topology();
        let open = topo.stats.boundary_edges > 0;
        let mut grids = Vec::new();
        for axis in 0..3 {
            let (i, j) = ((axis + 1) % 3, (axis + 2) % 3);
            let mut lo = [f64::INFINITY; 2];
            let mut hi = [f64::NEG_INFINITY; 2];
            for t in &tris {
                for p in t {
                    lo = [lo[0].min(p[i]), lo[1].min(p[j])];
                    hi = [hi[0].max(p[i]), hi[1].max(p[j])];
                }
            }
            if tris.is_empty() {
                lo = [0.0; 2];
                hi = [1.0; 2];
            }
            let cell = [((hi[0] - lo[0]) / GRID as f64).max(1e-12), ((hi[1] - lo[1]) / GRID as f64).max(1e-12)];
            let mut cells = vec![Vec::new(); GRID * GRID];
            let clampc = |v: f64, k: usize| (((v - lo[k]) / cell[k]).floor().max(0.0) as usize).min(GRID - 1);
            for (ti, t) in tris.iter().enumerate() {
                let (a0, a1) = (t.iter().map(|p| p[i]).fold(f64::INFINITY, f64::min), t.iter().map(|p| p[i]).fold(f64::NEG_INFINITY, f64::max));
                let (b0, b1) = (t.iter().map(|p| p[j]).fold(f64::INFINITY, f64::min), t.iter().map(|p| p[j]).fold(f64::NEG_INFINITY, f64::max));
                for x in clampc(a0, 0)..=clampc(a1, 0) {
                    for y in clampc(b0, 1)..=clampc(b1, 1) {
                        cells[x * GRID + y].push(ti as u32);
                    }
                }
            }
            grids.push(Grid2 { axis, lo, cell, n: GRID, cells });
        }
        Self { tris, grids, open }
    }

    fn crossings(&self, g: &Grid2, p: Vec3) -> usize {
        let (i, j, k) = ((g.axis + 1) % 3, (g.axis + 2) % 3, g.axis);
        let cx = ((p[i] - g.lo[0]) / g.cell[0]).floor();
        let cy = ((p[j] - g.lo[1]) / g.cell[1]).floor();
        if cx < 0.0 || cy < 0.0 || cx >= g.n as f64 || cy >= g.n as f64 {
            return 0;
        }
        let mut count = 0;
        for &ti in &g.cells[cx as usize * g.n + cy as usize] {
            let t = &self.tris[ti as usize];
            let (ax, ay, bx, by, qx, qy) = (t[0][i], t[0][j], t[1][i], t[1][j], t[2][i], t[2][j]);
            let area = (bx - ax) * (qy - ay) - (qx - ax) * (by - ay);
            if area.abs() < 1e-300 {
                continue;
            }
            let w0 = ((bx - p[i]) * (qy - p[j]) - (qx - p[i]) * (by - p[j])) / area;
            let w1 = ((qx - p[i]) * (ay - p[j]) - (ax - p[i]) * (qy - p[j])) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let z = w0 * t[0][k] + w1 * t[1][k] + w2 * t[2][k];
            if z > p[k] {
                count += 1;
            }
        }
        count
    }

    pub(crate) fn inside(&self, p: Vec3) -> bool {
        if self.tris.is_empty() || p.iter().any(|v| !v.is_finite()) {
            return false;
        }
        let votes = self.grids.iter().filter(|g| self.crossings(g, p) % 2 == 1).count();
        votes >= 2
    }

    /// Share of `points` inside (1 when there are none).
    pub(crate) fn inside_ratio(&self, points: &[Vec3]) -> f64 {
        if points.is_empty() {
            return 1.0;
        }
        points.iter().filter(|p| self.inside(**p)).count() as f64 / points.len() as f64
    }
}

// ------------------------------------------------------------- extraction

struct UnionFind(Vec<u32>);

impl UnionFind {
    fn new(n: usize) -> Self {
        Self((0..n as u32).collect())
    }
    fn find(&mut self, mut x: u32) -> u32 {
        while self.0[x as usize] != x {
            let p = self.0[self.0[x as usize] as usize];
            self.0[x as usize] = p;
            x = p;
        }
        x
    }
    fn union(&mut self, a: u32, b: u32) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            let (lo, hi) = (ra.min(rb), ra.max(rb));
            self.0[hi as usize] = lo;
        }
    }
}

fn dijkstra(topo: &Topology, src: u32, limits: &Limits) -> Result<Vec<f64>, AutoError> {
    let mut dist = vec![f64::INFINITY; topo.welded_len()];
    let mut heap = BinaryHeap::new();
    dist[src as usize] = 0.0;
    heap.push(Reverse((0.0f64.to_bits(), src)));
    let mut pops = 0usize;
    while let Some(Reverse((bits, v))) = heap.pop() {
        let d = f64::from_bits(bits);
        if d > dist[v as usize] {
            continue;
        }
        pops += 1;
        if pops.is_multiple_of(4096) {
            limits.check()?;
        }
        let pv = topo.positions[v as usize];
        for &w in topo.neighbours(v) {
            let nd = d + length(sub(pv, topo.positions[w as usize]));
            // Distances are non-negative and finite, so their bit patterns
            // order like the values (deterministic heap order).
            if nd.is_finite() && nd < dist[w as usize] {
                dist[w as usize] = nd;
                heap.push(Reverse((nd.to_bits(), w)));
            }
        }
    }
    Ok(dist)
}

/// One island's graph in local node numbering.
struct Graph {
    pos: Vec<Vec3>,
    radius: Vec<f64>,
    area: Vec<f64>,
    level: Vec<u32>,
    /// Tree adjacency (undirected), sorted.
    adj: Vec<Vec<u32>>,
    alive: Vec<bool>,
    /// Pruned node → the node that took its vertices.
    merged: Vec<u32>,
}

impl Graph {
    fn degree(&self, n: u32) -> usize {
        self.adj[n as usize].iter().filter(|&&m| self.alive[m as usize]).count()
    }

    fn live_neighbours(&self, n: u32) -> impl Iterator<Item = u32> + '_ {
        self.adj[n as usize].iter().copied().filter(|&m| self.alive[m as usize])
    }

    fn seg(&self, a: u32, b: u32) -> f64 {
        length(sub(self.pos[a as usize], self.pos[b as usize]))
    }

    fn resolve(&self, mut n: u32) -> u32 {
        while !self.alive[n as usize] {
            n = self.merged[n as usize];
        }
        n
    }

    /// From leaf `l`, walk through degree-2 nodes. Returns the path (leaf
    /// first, stop node last) and its length.
    fn walk(&self, l: u32) -> (Vec<u32>, f64) {
        let mut path = vec![l];
        let mut len = 0.0;
        let mut prev = NONE;
        let mut cur = l;
        loop {
            let next = self.live_neighbours(cur).find(|&m| m != prev);
            let Some(next) = next else { break };
            len += self.seg(cur, next);
            path.push(next);
            if self.degree(next) != 2 {
                break;
            }
            prev = cur;
            cur = next;
        }
        (path, len)
    }
}

struct IslandOut {
    graph: Graph,
    root: u32,
    /// Welded vertex → local node (before pruning).
    vnode: Vec<(u32, u32)>,
    width: f64,
    cycles: u32,
    large_cycles: u32,
    spurs: u32,
    notes: Vec<String>,
}

/// Genus of island `island` from its Euler characteristic,
/// `V − E + F = 2 − 2g − b` with `b` boundary loops; `None` when the island
/// has a non-manifold edge (the formula does not hold) or the count is not
/// a whole non-negative number.
pub(crate) fn island_genus(topo: &Topology, island: u32) -> Option<u32> {
    let mut edges: std::collections::HashMap<(u32, u32), u32> = std::collections::HashMap::new();
    let mut faces = 0i64;
    let mut verts = BTreeSet::new();
    for t in topo.triangles.iter().filter(|t| topo.island[t[0] as usize] == island) {
        faces += 1;
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            verts.insert(a);
            *edges.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }
    if faces == 0 || edges.values().any(|&c| c > 2) {
        return None;
    }
    // Boundary loops: components of the boundary-edge graph.
    let mut uf = UnionFind::new(topo.welded_len());
    let mut bverts = BTreeSet::new();
    for (&(a, b), _) in edges.iter().filter(|(_, c)| **c == 1) {
        uf.union(a, b);
        bverts.insert(a);
        bverts.insert(b);
    }
    let loops = bverts.iter().map(|&v| uf.find(v)).collect::<BTreeSet<_>>().len() as i64;
    let chi = verts.len() as i64 - edges.len() as i64 + faces;
    let twice = 2 - chi - loops;
    (twice >= 0 && twice % 2 == 0).then_some((twice / 2) as u32)
}

fn extract_island(topo: &Topology, verts: &[u32], varea: &[f64], root_point: Vec3, diag: f64, s: &SkeletonSettings, limits: &Limits) -> Result<IslandOut, AutoError> {
    let p = &topo.positions;
    let root_v = verts
        .iter()
        .copied()
        .min_by(|&a, &b| length(sub(p[a as usize], root_point)).total_cmp(&length(sub(p[b as usize], root_point))).then(a.cmp(&b)))
        .ok_or(AutoError::NoMesh)?;
    let dist = dijkstra(topo, root_v, limits)?;
    let mut edges: Vec<f64> = Vec::new();
    for &v in verts {
        for &w in topo.neighbours(v) {
            if w > v {
                edges.push(length(sub(p[v as usize], p[w as usize])));
            }
        }
    }
    edges.sort_by(f64::total_cmp);
    let median = edges.get(edges.len() / 2).copied().unwrap_or(0.0);
    let asked = (s.resolution.max(1e-4)) * diag;
    let width = asked.max(2.0 * median).max(1e-12);
    let mut notes = Vec::new();
    if width > asked * 1.0001 {
        notes.push(format!("level width raised from {asked:.4} to {width:.4} (twice the median edge length) because the mesh is coarse"));
    }
    let level = |v: u32| -> u32 {
        let d = dist[v as usize];
        if d.is_finite() { (d / width).floor().min(u32::MAX as f64 - 1.0) as u32 } else { u32::MAX - 1 }
    };
    // Components of each level set.
    let mut uf = UnionFind::new(topo.welded_len());
    for &v in verts {
        for &w in topo.neighbours(v) {
            if w > v && level(v) == level(w) {
                uf.union(v, w);
            }
        }
    }
    let mut firsts: Vec<(u32, u32, u32)> = Vec::new(); // (level, min vertex, root)
    let mut seen = BTreeSet::new();
    for &v in verts {
        let r = uf.find(v);
        if seen.insert(r) {
            firsts.push((level(v), v, r));
        }
    }
    firsts.sort_unstable();
    let mut comp_of_root = std::collections::BTreeMap::new();
    for (i, f) in firsts.iter().enumerate() {
        comp_of_root.insert(f.2, i as u32);
    }
    let k = firsts.len();
    let mut vnode = Vec::with_capacity(verts.len());
    let (mut asum, mut psum, mut cnt) = (vec![0.0; k], vec![[0.0; 3]; k], vec![0usize; k]);
    let mut plain = vec![[0.0; 3]; k];
    for &v in verts {
        let c = comp_of_root[&uf.find(v)];
        vnode.push((v, c));
        let a = varea[v as usize];
        asum[c as usize] += a;
        psum[c as usize] = add(psum[c as usize], scale(p[v as usize], a));
        plain[c as usize] = add(plain[c as usize], p[v as usize]);
        cnt[c as usize] += 1;
    }
    let pos: Vec<Vec3> = (0..k).map(|c| if asum[c] > 0.0 { scale(psum[c], 1.0 / asum[c]) } else { scale(plain[c], 1.0 / cnt[c].max(1) as f64) }).collect();
    let mut rsum = vec![0.0; k];
    let mut rplain = vec![0.0; k];
    for &(v, c) in &vnode {
        let d = length(sub(p[v as usize], pos[c as usize]));
        rsum[c as usize] += d * varea[v as usize];
        rplain[c as usize] += d;
    }
    let radius: Vec<f64> = (0..k).map(|c| if asum[c] > 0.0 { rsum[c] / asum[c] } else { rplain[c] / cnt[c].max(1) as f64 }).collect();
    let levels: Vec<u32> = firsts.iter().map(|f| f.0).collect();
    // Node graph.
    let comp: std::collections::BTreeMap<u32, u32> = vnode.iter().copied().collect();
    let mut gedges = BTreeSet::new();
    for &v in verts {
        for &w in topo.neighbours(v) {
            let (a, b) = (comp[&v], comp[&w]);
            if a != b {
                gedges.insert((a.min(b), a.max(b)));
            }
        }
    }
    let mut full: Vec<Vec<u32>> = vec![Vec::new(); k];
    for &(a, b) in &gedges {
        full[a as usize].push(b);
        full[b as usize].push(a);
    }
    for l in &mut full {
        l.sort_unstable();
    }
    limits.check()?;
    // BFS spanning tree from the root vertex's node.
    let src = comp[&root_v];
    let mut parent = vec![NONE; k];
    let mut depth = vec![0u32; k];
    let mut visited = vec![false; k];
    let mut queue = VecDeque::from([src]);
    visited[src as usize] = true;
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); k];
    while let Some(n) = queue.pop_front() {
        for &m in &full[n as usize] {
            if !visited[m as usize] {
                visited[m as usize] = true;
                parent[m as usize] = n;
                depth[m as usize] = depth[n as usize] + 1;
                adj[n as usize].push(m);
                adj[m as usize].push(n);
                queue.push_back(m);
            }
        }
    }
    for l in &mut adj {
        l.sort_unstable();
    }
    let seg = |a: u32, b: u32| length(sub(pos[a as usize], pos[b as usize]));
    let min_branch = s.min_branch.max(0.0) * diag;
    let (mut cycles, mut large) = (0u32, 0u32);
    let mut longest_loop = 0.0f64;
    for &(a, b) in &gedges {
        if parent[a as usize] == b || parent[b as usize] == a {
            continue;
        }
        cycles += 1;
        // Loop length through the tree.
        let (mut x, mut y) = (a, b);
        let mut len = seg(a, b);
        while x != y {
            if depth[x as usize] >= depth[y as usize] {
                let px = parent[x as usize];
                if px == NONE {
                    break;
                }
                len += seg(x, px);
                x = px;
            } else {
                let py = parent[y as usize];
                if py == NONE {
                    break;
                }
                len += seg(y, py);
                y = py;
            }
        }
        if len > 2.0 * min_branch.max(width * 4.0) {
            large += 1;
            longest_loop = longest_loop.max(len);
        }
    }
    // A level-set graph of a surface of genus g has exactly g independent
    // cycles; more come from sampling noise (level sets split and rejoin
    // within a band). On a manifold island the genus is exact, so it bounds
    // the real loops; elsewhere the graph count stands.
    if let Some(g) = verts.first().and_then(|&v| island_genus(topo, topo.island[v as usize])) {
        large = large.min(g);
    }
    if large > 0 {
        notes.push(format!("the shape has {large} loop(s) (a hole or handle; longest {longest_loop:.3}); each was cut open to get a tree, so check the bones around it"));
    }
    let mut g = Graph { pos, radius, area: asum, level: levels, adj, alive: vec![true; k], merged: (0..k as u32).collect() };
    // Re-root at the node nearest the root point.
    let mut root = (0..k as u32).min_by(|&a, &b| length(sub(g.pos[a as usize], root_point)).total_cmp(&length(sub(g.pos[b as usize], root_point))).then(a.cmp(&b))).unwrap_or(0);
    // Spur pruning, shortest first.
    let mut spurs = 0u32;
    for _ in 0..k {
        limits.check()?;
        let mut best: Option<(f64, u32, Vec<u32>)> = None;
        for l in 0..k as u32 {
            if !g.alive[l as usize] || g.degree(l) != 1 {
                continue;
            }
            let (path, len) = g.walk(l);
            let j = *path.last().unwrap_or(&l);
            if g.degree(j) < 3 {
                continue; // the whole tree is a path
            }
            let threshold = min_branch.max(s.spur_radius_factor * g.radius[j as usize]);
            if len < threshold && best.as_ref().is_none_or(|b| len < b.0 || (len == b.0 && l < b.1)) {
                best = Some((len, l, path));
            }
        }
        let Some((_, _, path)) = best else { break };
        let j = path[path.len() - 1];
        for &n in &path[..path.len() - 1] {
            g.alive[n as usize] = false;
            g.merged[n as usize] = j;
            g.area[j as usize] += g.area[n as usize];
            if n == root {
                root = j;
            }
        }
        spurs += 1;
    }
    // A simple path is rooted at its thicker end.
    let live: Vec<u32> = (0..k as u32).filter(|&n| g.alive[n as usize]).collect();
    if live.len() > 1 && live.iter().all(|&n| g.degree(n) <= 2) {
        let ends: Vec<u32> = live.iter().copied().filter(|&n| g.degree(n) <= 1).collect();
        let thickness = |e: u32| -> f64 {
            let (path, _) = g.walk(e);
            let m = path.len().min(3);
            path[..m].iter().map(|&n| g.radius[n as usize]).sum::<f64>() / m.max(1) as f64
        };
        if let Some(&e) = ends.iter().max_by(|&&a, &&b| thickness(a).total_cmp(&thickness(b)).then(b.cmp(&a))) {
            root = e;
        }
    }
    Ok(IslandOut { graph: g, root, vnode, width, cycles, large_cycles: large, spurs, notes })
}

/// Extract the curve skeleton of `geo`.
pub(crate) fn extract(geo: &Geo, s: &SkeletonSettings, limits: &Limits) -> Result<CurveSkeleton, AutoError> {
    limits.vertices(geo.positions.len())?;
    limits.check()?;
    let topo = geo.topology();
    if topo.triangles.is_empty() {
        return Err(AutoError::NoMesh);
    }
    let up = normalize(s.up).unwrap_or([0.0, 1.0, 0.0]);
    let wn = topo.welded_len();
    let mut varea = vec![0.0; wn];
    let mut used = vec![false; wn];
    for t in &topo.triangles {
        let (a, b, c) = (topo.positions[t[0] as usize], topo.positions[t[1] as usize], topo.positions[t[2] as usize]);
        let ar = 0.5 * length(cross(sub(b, a), sub(c, a)));
        for &v in t {
            varea[v as usize] += ar / 3.0;
            used[v as usize] = true;
        }
    }
    let diag = diagonal((0..wn).filter(|&v| used[v]).map(|v| topo.positions[v]));
    if !(diag > 0.0 && diag.is_finite()) {
        return Err(AutoError::Unsuitable("the mesh has no extent (all vertices coincide)".to_string()));
    }
    let islands = topo.island_vertices();
    let total: f64 = varea.iter().sum();
    let mut order: Vec<usize> = (0..islands.len()).collect();
    let iarea: Vec<f64> = islands.iter().map(|vs| vs.iter().map(|&v| varea[v as usize]).sum()).collect();
    order.sort_by(|&a, &b| iarea[b].total_cmp(&iarea[a]).then(a.cmp(&b)));
    let members = topo.members();
    let mut out = CurveSkeleton {
        mesh: geo.mesh,
        diag,
        up,
        nodes: Vec::new(),
        edges: Vec::new(),
        chains: Vec::new(),
        roots: Vec::new(),
        vertex_node: vec![NONE; geo.positions.len()],
        islands: Vec::new(),
        cycles_broken: 0,
        large_cycles: 0,
        spurs_pruned: 0,
        warnings: Vec::new(),
        evidence: Vec::new(),
    };
    if topo.stats.non_manifold_edges > 0 {
        out.warnings.push(format!("{} non-manifold edge(s): the skeleton follows edge connectivity and may branch there", topo.stats.non_manifold_edges));
    }
    // The hint goes to the processed island nearest to it.
    let hint_island = s.root_hint.and_then(|h| (0..wn).filter(|&v| used[v]).min_by(|&a, &b| length(sub(topo.positions[a], h)).total_cmp(&length(sub(topo.positions[b], h))).then(a.cmp(&b))).map(|v| topo.island[v] as usize));
    let mut skipped_vertices = 0usize;
    let mut processed = 0usize;
    for &i in &order {
        limits.check()?;
        let vs: Vec<u32> = islands[i].iter().copied().filter(|&v| used[v as usize]).collect();
        let nverts: u32 = islands[i].iter().map(|&w| members[w as usize].len() as u32).sum();
        let mut rep = IslandReport { island: i as u32, vertices: nverts, area: iarea[i], root: None, level_width: None, skipped: None };
        if vs.len() < 4 || iarea[i] <= 0.0 {
            if !vs.is_empty() {
                rep.skipped = Some("fewer than 4 vertices or no area".to_string());
                skipped_vertices += nverts as usize;
            } else {
                rep.skipped = Some("not used by any triangle".to_string());
            }
            out.islands.push(rep);
            continue;
        }
        if iarea[i] < s.min_island_fraction * total {
            rep.skipped = Some(format!("{:.2}% of the surface area, below the {:.2}% minimum", 100.0 * iarea[i] / total, 100.0 * s.min_island_fraction));
            skipped_vertices += nverts as usize;
            out.islands.push(rep);
            continue;
        }
        let root_point = match (s.root_hint, hint_island) {
            (Some(h), Some(hi)) if hi == i => h,
            _ => {
                let a: f64 = vs.iter().map(|&v| varea[v as usize]).sum();
                scale(vs.iter().fold([0.0; 3], |acc, &v| add(acc, scale(topo.positions[v as usize], varea[v as usize]))), 1.0 / a)
            }
        };
        let isl = extract_island(&topo, &vs, &varea, root_point, diag, s, limits)?;
        let island_id = i as u32;
        // Global numbering of the live nodes.
        let base = out.nodes.len() as u32;
        let mut gid = vec![NONE; isl.graph.pos.len()];
        let mut next = base;
        for (n, slot) in gid.iter_mut().enumerate() {
            if isl.graph.alive[n] {
                *slot = next;
                next += 1;
                out.nodes.push(SkelNode { position: isl.graph.pos[n], radius: isl.graph.radius[n], area: isl.graph.area[n], level: isl.graph.level[n], island: island_id, vertices: 0 });
            }
        }
        for &(w, n) in &isl.vnode {
            let g = gid[isl.graph.resolve(n) as usize];
            for &v in &members[w as usize] {
                out.vertex_node[v as usize] = g;
                out.nodes[g as usize].vertices += 1;
            }
        }
        // Chains, depth first from the root; children by node id.
        let g = &isl.graph;
        let root = isl.root;
        let mut children: Vec<Vec<u32>> = vec![Vec::new(); g.pos.len()];
        let mut stack = vec![(root, NONE)];
        let mut seen = vec![false; g.pos.len()];
        seen[root as usize] = true;
        while let Some((n, par)) = stack.pop() {
            for m in g.live_neighbours(n) {
                if m != par && !seen[m as usize] {
                    seen[m as usize] = true;
                    children[n as usize].push(m);
                    stack.push((m, n));
                }
            }
        }
        for c in &mut children {
            c.sort_unstable();
        }
        for (n, cs) in children.iter().enumerate() {
            for &c in cs {
                out.edges.push([gid[n], gid[c as usize]]);
            }
        }
        let mut work: Vec<(u32, Option<u32>)> = vec![(root, None)];
        while let Some((start, parent_chain)) = work.pop() {
            let mut pending = Vec::new();
            for &c in &children[start as usize] {
                let mut nodes = vec![start, c];
                let mut cur = c;
                while children[cur as usize].len() == 1 {
                    cur = children[cur as usize][0];
                    nodes.push(cur);
                }
                let terminal = children[cur as usize].is_empty();
                let raw: Vec<Vec3> = nodes.iter().map(|&n| g.pos[n as usize]).collect();
                let points = smooth(&raw);
                let id = out.chains.len() as u32;
                out.chains.push(SkelChain {
                    nodes: nodes.iter().map(|&n| gid[n as usize]).collect(),
                    radii: nodes.iter().map(|&n| g.radius[n as usize]).collect(),
                    length: arc_length(&points),
                    points,
                    parent: parent_chain,
                    terminal,
                    island: island_id,
                });
                if !terminal {
                    pending.push((cur, Some(id)));
                }
            }
            // Reverse so the first child's subtree is visited first.
            work.extend(pending.into_iter().rev());
        }
        rep.root = Some(gid[root as usize]);
        rep.level_width = Some(isl.width);
        out.roots.push(gid[root as usize]);
        out.cycles_broken += isl.cycles;
        out.large_cycles += isl.large_cycles;
        out.spurs_pruned += isl.spurs;
        for n in isl.notes {
            if n.contains("loop") {
                out.warnings.push(format!("island {i}: {n}"));
            } else {
                out.evidence.push(format!("island {i}: {n}"));
            }
        }
        if out.chains.iter().all(|c| c.island != island_id) {
            out.warnings.push(format!("island {i} is too small for a chain at this resolution (one level set)"));
        }
        out.islands.push(rep);
        processed += 1;
    }
    if processed == 0 {
        return Err(AutoError::Unsuitable("no island is large enough to analyse".to_string()));
    }
    let skipped: Vec<&IslandReport> = out.islands.iter().filter(|r| r.skipped.is_some() && r.vertices > 0).collect();
    if processed > 1 || !skipped.is_empty() {
        out.warnings.push(format!(
            "the mesh has {} islands: {processed} got their own root{}",
            out.islands.iter().filter(|r| r.vertices > 0).count(),
            if skipped.is_empty() { String::new() } else { format!(", {} were skipped ({} vertices left unassigned)", skipped.len(), skipped_vertices) }
        ));
    }
    out.evidence.push(format!("{} nodes, {} chains, {} spur(s) pruned, {} cycle(s) broken", out.nodes.len(), out.chains.len(), out.spurs_pruned, out.cycles_broken));
    Ok(out)
}

/// Two passes of `p = p/2 + (prev + next)/4` on interior points.
fn smooth(points: &[Vec3]) -> Vec<Vec3> {
    let mut p = points.to_vec();
    for _ in 0..2 {
        let q = p.clone();
        for i in 1..p.len().saturating_sub(1) {
            p[i] = add(scale(q[i], 0.5), scale(add(q[i - 1], q[i + 1]), 0.25));
        }
    }
    p
}

/// Extract the curve skeleton of mesh `mesh` (world space).
pub fn curve_skeleton(scene: &IrScene, mesh: MeshId, settings: &SkeletonSettings, limits: &Limits) -> Result<CurveSkeleton, AutoError> {
    let geo = Geo::from_scene(scene, mesh)?;
    extract(&geo, settings, limits)
}

// ----------------------------------------------------------- bone building

/// One bone to create, world space. `parent` and `partner` index the plan.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlannedBone {
    pub name: String,
    pub head: Vec3,
    pub tail: Vec3,
    pub parent: Option<usize>,
    pub role: BoneRole,
    pub side: BoneSide,
    pub tags: Vec<String>,
    pub partner: Option<usize>,
}

fn cmd_err(e: CmdError) -> AutoError {
    AutoError::Unsuitable(format!("could not build the bones: {} ({})", e.message, e.code))
}

/// A skeleton-and-rig-only copy (the rig tools never need meshes for a
/// new, unbound skeleton).
pub(crate) fn light(scene: &IrScene) -> IrScene {
    IrScene { skeletons: scene.skeletons.clone(), rig: scene.rig.clone(), nodes: scene.nodes.clone(), ..IrScene::default() }
}

/// A new skeleton holding `bones`, as commands from the existing rig
/// tools (`chain_through_points` for connected runs, `add_bone` otherwise),
/// with the tools' `AddBone`s filled in with names, roles and sides, and
/// partners linked with `SetBoneProps`. Returns the commands (in order)
/// and the skeleton id.
pub(crate) fn build_new_skeleton(scene: &IrScene, name: &str, bones: &[PlannedBone]) -> Result<(Vec<Cmd>, SkeletonId, Vec<u32>), AutoError> {
    let mut work = light(scene);
    let id = work.next_skeleton_id();
    let mut cmds = Vec::new();
    let add = Cmd::AddSkeleton { skeleton: IrSkeleton { id, name: name.to_string(), bones: Vec::new(), root_count: 0 } };
    add.clone().apply(&mut work).map_err(cmd_err)?;
    cmds.push(add);
    let mut ids: Vec<u32> = Vec::with_capacity(bones.len());
    let mut i = 0;
    while i < bones.len() {
        if bones[i].parent.is_some_and(|p| p >= i) {
            return Err(AutoError::Unsuitable("internal: bone plan is not parent-first".to_string()));
        }
        let mut j = i;
        while j + 1 < bones.len() && bones[j + 1].parent == Some(j) && length(sub(bones[j + 1].head, bones[j].tail)) < 1e-9 {
            j += 1;
        }
        let parent = bones[i].parent.map(|p| ids[p]);
        let out = if j > i {
            let mut pts = vec![bones[i].head];
            pts.extend(bones[i..=j].iter().map(|b| b.tail));
            rig_tools::chain_through_points(&work, id, parent, "bone", &pts)
        } else {
            rig_tools::add_bone(&work, id, parent, &bones[i].name, bones[i].head, bones[i].tail)
        }
        .map_err(cmd_err)?;
        let mut k = i;
        for mut c in flatten(out.cmd) {
            if let Cmd::AddBone { bone, .. } = &mut c {
                let b = &bones[k.min(j)];
                bone.name = b.name.clone();
                bone.role = b.role;
                bone.side = b.side;
                bone.semantic_tags = b.tags.clone();
                ids.push(bone.id);
                k += 1;
            }
            c.clone().apply(&mut work).map_err(cmd_err)?;
            cmds.push(c);
        }
        if k != j + 1 {
            return Err(AutoError::Unsuitable("internal: the rig tool created an unexpected number of bones".to_string()));
        }
        i = j + 1;
    }
    for (bi, b) in bones.iter().enumerate() {
        if let Some(p) = b.partner {
            let sk = work.skeleton(id).ok_or_else(|| AutoError::Unsuitable("internal: skeleton vanished".to_string()))?;
            let Some(idx) = sk.index_of(ids[bi]) else { continue };
            let mut props = BoneProps::of(&sk.bones[idx]);
            props.symmetry_partner = Some(ids[p]);
            let c = Cmd::SetBoneProps { skeleton: id, bone_id: ids[bi], props };
            c.clone().apply(&mut work).map_err(cmd_err)?;
            cmds.push(c);
        }
    }
    Ok((cmds, id, ids))
}

/// The leaves of nested batches, in order.
pub(crate) fn flatten(cmd: Cmd) -> Vec<Cmd> {
    match cmd {
        Cmd::Batch { cmds, .. } => cmds.into_iter().flat_map(flatten).collect(),
        c => vec![c],
    }
}

/// Bones of skeleton `id` in `scene` as preview bones (skeleton space).
pub(crate) fn preview_bones(scene: &IrScene, id: SkeletonId, deform_only: bool) -> Vec<PreviewBone> {
    let Some(sk) = scene.skeleton(id) else { return Vec::new() };
    let w = sk.world_rest_matrices();
    let mut map = vec![None; sk.bones.len()];
    let mut out = Vec::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if deform_only && !b.deform {
            continue;
        }
        let parent = usize::try_from(b.parent_index).ok().and_then(|p| map[p]);
        map[i] = Some(out.len());
        out.push(PreviewBone { name: b.name.clone(), head: rig_tools::head_of(&w[i]), tail: rig_tools::tail_of(&w[i], b.length), parent });
    }
    out
}

/// Rigidly move what `generated` created (bones whose parent it did not create,
/// with everything below them, and the world-space points of the
/// constraints it added) by `m` (skeleton space). Returns `generated`'s commands
/// followed by `SetBoneLocals` / `SetConstraint` edits, ready for one batch.
pub(crate) fn place_rigidly(before: &IrScene, generated: Cmd, skeleton: SkeletonId, m: &Mat4) -> Result<Vec<Cmd>, AutoError> {
    let mut cmds = flatten(generated);
    if bw_math::mat4_max_abs_diff(m, &IDENTITY) < 1e-12 {
        return Ok(cmds);
    }
    let mut work = light(before);
    for c in &cmds {
        c.clone().apply(&mut work).map_err(cmd_err)?;
    }
    let old: BTreeSet<u32> = before.skeleton(skeleton).map(|s| s.bones.iter().map(|b| b.id).collect()).unwrap_or_default();
    let sk = work.skeleton(skeleton).ok_or_else(|| AutoError::Unsuitable("internal: generated skeleton missing".to_string()))?;
    let rest = sk.world_rest_matrices();
    let bind = sk.world_bind_matrices();
    let bound = before.meshes.iter().any(|mm| mm.skin.as_ref().is_some_and(|s| s.skeleton == skeleton));
    let mut post = Vec::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if old.contains(&b.id) {
            continue;
        }
        let parent = usize::try_from(b.parent_index).ok();
        if parent.is_some_and(|p| !old.contains(&sk.bones[p].id)) {
            continue; // moves with its created parent
        }
        let local = |world: &[Mat4]| -> Result<Trs, AutoError> {
            let target = mat4_mul(m, &world[i]);
            let l = match parent {
                Some(p) => mat4_mul(&mat4_inverse(&world[p]).ok_or_else(|| AutoError::Unsuitable("parent transform is singular".to_string()))?, &target),
                None => target,
            };
            Ok(Trs::from_mat4(&l).0)
        };
        let r = local(&rest)?;
        let bl = if bound { local(&bind)? } else { r };
        post.push(Cmd::SetBoneLocals { skeleton, bone_id: b.id, rest_local: r, bind_local: bl });
    }
    let old_c: BTreeSet<u32> = before.rig.constraints.iter().map(|c| c.id).collect();
    for c in &work.rig.constraints {
        if old_c.contains(&c.id) {
            continue;
        }
        let mut c2 = c.clone();
        if move_points(&mut c2.kind, m) {
            post.push(Cmd::SetConstraint { constraint: c2 });
        }
    }
    cmds.extend(post);
    Ok(cmds)
}

fn move_points(kind: &mut ConstraintKind, m: &Mat4) -> bool {
    let mut changed = false;
    let mut fix = |t: &mut Target| {
        if let Target::Point { position } = t {
            *position = mat4_transform_point(m, *position);
            changed = true;
        }
    };
    match kind {
        ConstraintKind::TwoBoneIk { target, pole } => {
            fix(target);
            if let Some(p) = pole {
                fix(p);
            }
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => fix(target),
        ConstraintKind::Aim { target, up_target, .. } => {
            fix(target);
            if let Some(u) = up_target {
                fix(u);
            }
        }
        ConstraintKind::CopyTransform { source, .. } => fix(source),
        ConstraintKind::ChildOf { spaces, .. } => spaces.iter_mut().for_each(&mut fix),
        ConstraintKind::Path { points, .. } => {
            for p in points.iter_mut() {
                *p = mat4_transform_point(m, *p);
            }
            changed |= !points.is_empty();
        }
        _ => {}
    }
    changed
}

/// A rigid transform with columns `x, y, z` and translation `t`.
pub(crate) fn frame_matrix(x: Vec3, y: Vec3, z: Vec3, t: Vec3) -> Mat4 {
    [x[0], x[1], x[2], 0.0, y[0], y[1], y[2], 0.0, z[0], z[1], z[2], 0.0, t[0], t[1], t[2], 1.0]
}

// --------------------------------------------------------------- proposal

/// Everything the curve-skeleton analysis produced.
#[derive(Debug, Clone, PartialEq)]
pub struct SkeletonOutput {
    pub skeleton: CurveSkeleton,
    pub classes: Classification,
    pub proposal: Proposal,
}

/// Bone count for a chain of length `len`.
pub(crate) fn segment_count(len: f64, diag: f64, s: &SkeletonSettings) -> usize {
    let n = match s.segments {
        Segments::Count(c) => c.max(1) as usize,
        Segments::Length(f) => {
            let l = (f * diag).max(1e-9);
            (len / l).ceil().max(1.0) as usize
        }
    };
    n.clamp(1, s.max_bones_per_chain.max(1) as usize)
}

fn side_suffix(side: BoneSide) -> &'static str {
    match side {
        BoneSide::Left => ".L",
        BoneSide::Right => ".R",
        _ => "",
    }
}

/// The curve skeleton of `mesh`, its classification, and a proposal that
/// creates it as a new skeleton in one undo step.
///
/// Confidence (0..1):
/// `0.4·inside + 0.2·coverage + 0.15·pairing + 0.15·labelled + 0.1·clean`,
/// where `inside` is the share of joints inside the volume, `coverage` the
/// share of vertices assigned, `pairing` the symmetry pairing quality (1
/// without lateral chains), `labelled` the share of chains with a known
/// label, and `clean` is 1 for one island without loops, 0.5 otherwise.
/// Each real loop (torus, handle) multiplies the result by 0.6. The result
/// is then scaled by `0.4 + 0.6·limbs`: `limbs = clamp((a − 3) / 5)` with `a`
/// the largest length / mean radius of a terminal chain. Limbs, tails and
/// necks are long and thin (`a` of 9 or more on the corpus); the bumps of a
/// featureless blob are not (`a` ≤ 3.5), so a blob stays Low.
pub fn propose_skeleton(scene: &IrScene, mesh: MeshId, settings: &SkeletonSettings, limits: &Limits) -> Result<SkeletonOutput, AutoError> {
    let geo = Geo::from_scene(scene, mesh)?;
    let sk = extract(&geo, settings, limits)?;
    limits.check()?;
    let classes = classify(&sk, &ClassifySettings { up: settings.up, plane: settings.plane });
    limits.check()?;
    let volume = Volume::new(&geo);
    let up = sk.up;
    // Plan: per island a root bone, then chains depth first.
    let mut plan: Vec<PlannedBone> = Vec::new();
    let mut chain_bones: Vec<Vec<usize>> = vec![Vec::new(); sk.chains.len()];
    let mut names = BTreeSet::new();
    let mut claim = |n: String| -> String {
        let mut name = n.clone();
        let mut k = 2;
        while names.contains(&name) {
            name = format!("{n}_{k}");
            k += 1;
        }
        names.insert(name.clone());
        name
    };
    for (ri, &root) in sk.roots.iter().enumerate() {
        let island = sk.nodes[root as usize].island;
        let chains = sk.island_chains(island);
        if chains.is_empty() {
            continue;
        }
        let rp = sk.nodes[root as usize].position;
        let ground = (0..sk.vertex_node.len())
            .filter(|&v| sk.vertex_node[v] != NONE && sk.nodes[sk.vertex_node[v] as usize].island == island)
            .map(|v| dot(geo.positions[v], up))
            .fold(f64::INFINITY, f64::min);
        let mut head = sub(rp, scale(up, dot(rp, up) - ground));
        if !ground.is_finite() || length(sub(rp, head)) < 0.02 * sk.diag {
            head = sub(rp, scale(up, 0.05 * sk.diag));
        }
        let root_name = claim(if ri == 0 { "root".to_string() } else { format!("root_island{}", island) });
        let root_idx = plan.len();
        plan.push(PlannedBone { name: root_name, head, tail: rp, parent: None, role: BoneRole::Root, side: BoneSide::Center, tags: vec!["autorig:curve".into(), "root".into()], partner: None });
        for &c in &chains {
            let ch = &sk.chains[c as usize];
            let label = &classes.labels[c as usize];
            let len = match label.partner {
                Some(p) => 0.5 * (ch.length + sk.chains[p as usize].length),
                None => ch.length,
            };
            let n = segment_count(len, sk.diag, settings);
            let joints = resample(&ch.points, n);
            let mut parent = match ch.parent {
                Some(pc) => chain_bones[pc as usize].last().copied(),
                None => Some(root_idx),
            };
            for (k, w) in joints.windows(2).enumerate() {
                if length(sub(w[1], w[0])) < 1e-9 {
                    continue;
                }
                let name = claim(format!("{}_{:02}{}", label.name, k + 1, side_suffix(label.side)));
                let idx = plan.len();
                plan.push(PlannedBone { name, head: w[0], tail: w[1], parent, role: label.kind.role(), side: label.side, tags: vec!["autorig:curve".into(), label.kind.tag().into()], partner: None });
                chain_bones[c as usize].push(idx);
                parent = Some(idx);
            }
        }
    }
    // Bone-to-bone partners for paired chains with equal bone counts.
    for l in &classes.labels {
        if let Some(p) = l.partner {
            let (a, b) = (&chain_bones[l.chain as usize], &chain_bones[p as usize]);
            if a.len() == b.len() {
                for (&x, &y) in a.iter().zip(b) {
                    plan[x].partner = Some(y);
                }
            }
        }
    }
    if plan.is_empty() {
        return Err(AutoError::Unsuitable("no chain could be extracted; try a finer resolution".to_string()));
    }
    let (cmds, sk_id, _) = build_new_skeleton(scene, &settings.skeleton_name, &plan)?;
    let cmd = Cmd::Batch { label: "autorig:curve_skeleton".to_string(), cmds };
    // Metrics.
    let mut joints: Vec<Vec3> = Vec::new();
    for b in &plan {
        if b.role == BoneRole::Root {
            joints.push(b.tail);
            continue;
        }
        joints.push(b.head);
        joints.push(b.tail);
    }
    joints.sort_by(|a, b| a.iter().zip(b).fold(std::cmp::Ordering::Equal, |o, (x, y)| o.then(x.total_cmp(y))));
    joints.dedup_by(|a, b| length(sub(*a, *b)) < 1e-9);
    let inside = volume.inside_ratio(&joints);
    let coverage = sk.coverage();
    let labelled = if sk.chains.is_empty() { 0.0 } else { classes.labels.iter().filter(|l| l.kind != ChainKind::Unknown).count() as f64 / sk.chains.len() as f64 };
    let clean = if sk.roots.len() == 1 && sk.large_cycles == 0 { 1.0 } else { 0.5 };
    let mut confidence = 0.4 * inside + 0.2 * coverage + 0.15 * classes.pairing_quality + 0.15 * labelled + 0.1 * clean;
    for _ in 0..sk.large_cycles.min(4) {
        confidence *= 0.6;
    }
    let aspect = sk
        .chains
        .iter()
        .filter(|c| c.terminal && !c.radii.is_empty())
        .map(|c| c.length / (c.radii.iter().sum::<f64>() / c.radii.len() as f64).max(1e-12))
        .fold(0.0f64, f64::max);
    let limbs = ((aspect - 3.0) / 5.0).clamp(0.0, 1.0);
    confidence *= 0.4 + 0.6 * limbs;
    let confidence = confidence.clamp(0.0, 1.0);
    let metrics = vec![
        Metric::new("skeleton.joints_inside", inside, "", "share of joints inside the mesh volume (ray parity)"),
        Metric::new("skeleton.coverage", coverage, "", "share of mesh vertices assigned to a skeleton node"),
        Metric::new("skeleton.spurs_pruned", sk.spurs_pruned as f64, "", "short side branches removed"),
        Metric::new("skeleton.cycles_broken", sk.cycles_broken as f64, "", "graph cycles cut to get a tree"),
        Metric::new("skeleton.loops", sk.large_cycles as f64, "", "real loops in the shape (holes, handles)"),
        Metric::new("skeleton.symmetry_pairing", classes.pairing_quality, "", "how well lateral chains pair across the symmetry plane (1 = perfect or none)"),
        Metric::new("skeleton.elongation", aspect, "", "largest length / mean radius of an extremity chain (limbs are long and thin)"),
        Metric::new("skeleton.labelled", labelled, "", "share of chains with a recognised label"),
        Metric::new("skeleton.chains", sk.chains.len() as f64, "", "chains between junctions and ends"),
        Metric::new("skeleton.bones", plan.len() as f64, "", "bones proposed"),
    ];
    let mut warnings = sk.warnings.clone();
    warnings.extend(classes.warnings.iter().cloned());
    if volume.open {
        warnings.push("the mesh is not closed: the inside-volume measure is approximate".to_string());
    }
    if inside < 0.8 {
        warnings.push(format!("{:.0}% of the joints are outside the mesh; check bent or flat parts", 100.0 * (1.0 - inside)));
    }
    let mut evidence = sk.evidence.clone();
    evidence.extend(classes.evidence.iter().cloned());
    let mut preview = Preview { bones: plan.iter().map(|b| PreviewBone { name: b.name.clone(), head: b.head, tail: b.tail, parent: b.parent }).collect(), plane: Some(classes.plane), ..Preview::default() };
    for (c, vs) in sk.chain_vertices().into_iter().enumerate() {
        let l = &classes.labels[c];
        preview.regions.push(PreviewRegion { label: format!("{}{}", l.name, side_suffix(l.side)), mesh, vertices: vs });
    }
    for &r in &sk.roots {
        preview.points.push((format!("root_node_{r}"), sk.nodes[r as usize].position));
    }
    let _ = sk_id;
    let proposal = Proposal {
        id: "skeleton.curve".to_string(),
        kind: ProposalKind::Skeleton,
        label: format!("Curve skeleton ({} bones, {} chains)", plan.len(), sk.chains.len()),
        confidence,
        metrics,
        evidence,
        warnings,
        preview,
        cmd,
    };
    Ok(SkeletonOutput { skeleton: sk, classes, proposal })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_is_equal_arc_length() {
        let pts = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 3.0, 0.0]];
        let r = resample(&pts, 4);
        assert_eq!(r.len(), 5);
        assert!(length(sub(r[1], [1.0, 0.0, 0.0])) < 1e-12);
        assert!(length(sub(r[4], [1.0, 3.0, 0.0])) < 1e-12);
        assert!((arc_length(&pts) - 4.0).abs() < 1e-12);
        assert_eq!(point_at(&pts, -1.0), pts[0]);
        assert_eq!(point_at(&pts, 99.0), pts[2]);
    }

    fn cube_geo() -> Geo {
        let mut positions = Vec::new();
        for i in 0..8 {
            let s = |bit: usize| if i & bit != 0 { 1.0 } else { -1.0 };
            positions.push([s(1), s(2), s(4)]);
        }
        let quads: [[u32; 4]; 6] = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let mut indices = Vec::new();
        for q in quads {
            indices.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
        }
        Geo { mesh: 1, positions, indices }
    }

    #[test]
    fn ray_parity_inside_test() {
        let v = Volume::new(&cube_geo());
        assert!(!v.open);
        assert!(v.inside([0.1, 0.2, -0.3]));
        assert!(v.inside([0.9, -0.9, 0.9]));
        assert!(!v.inside([1.5, 0.0, 0.0]));
        assert!(!v.inside([0.0, -3.0, 0.0]));
        assert!(!v.inside([f64::NAN, 0.0, 0.0]));
        assert_eq!(v.inside_ratio(&[]), 1.0);
    }

    #[test]
    fn union_find_and_smoothing() {
        let mut u = UnionFind::new(5);
        u.union(3, 1);
        u.union(4, 3);
        assert_eq!(u.find(4), 1);
        assert_ne!(u.find(0), u.find(4));
        let s = smooth(&[[0.0; 3], [1.0, 1.0, 0.0], [2.0, 0.0, 0.0]]);
        assert_eq!(s[0], [0.0; 3]);
        assert!(s[1][1] < 1.0 && s[1][1] > 0.0);
    }

    #[test]
    fn segment_rules() {
        let s = SkeletonSettings { segments: Segments::Length(0.1), max_bones_per_chain: 5, ..Default::default() };
        assert_eq!(segment_count(0.25, 1.0, &s), 3);
        assert_eq!(segment_count(9.0, 1.0, &s), 5);
        let s = SkeletonSettings { segments: Segments::Count(0), ..Default::default() };
        assert_eq!(segment_count(9.0, 1.0, &s), 1);
    }

    fn topo_of(m: &crate::testmesh::TriMesh) -> Topology {
        Topology::new(&m.positions, &m.indices, 1e-6)
    }

    #[test]
    fn genus_from_euler_characteristic() {
        use crate::testmesh::TriMesh;
        assert_eq!(island_genus(&topo_of(&TriMesh::sphere([0.0; 3], 1.0, 8, 12)), 0), Some(0));
        assert_eq!(island_genus(&topo_of(&TriMesh::tube([0.0; 3], [0.0, 1.0, 0.0], 0.2, 5, 8)), 0), Some(0));
        assert_eq!(island_genus(&topo_of(&TriMesh::torus([0.0; 3], 1.0, 0.3, 24, 10)), 0), Some(1));
        // An open strip (one boundary loop) is a disc: genus 0.
        let mut open = TriMesh::sphere([0.0; 3], 1.0, 8, 12);
        open.indices.truncate(open.indices.len() - 36);
        assert_eq!(island_genus(&topo_of(&open), 0), Some(0));
        assert_eq!(island_genus(&topo_of(&crate::testmesh::non_manifold()), 0), None);
    }

    fn corpus_skeleton(name: &str) -> SkeletonOutput {
        let item = crate::corpus::item(name, &crate::corpus::CorpusSettings { resolution: 32.0 }).unwrap();
        propose_skeleton(&item.scene, crate::corpus::CORPUS_MESH, &SkeletonSettings::default(), &Limits::default()).unwrap()
    }

    fn count(o: &SkeletonOutput, kind: ChainKind, side: BoneSide) -> usize {
        o.classes.labels.iter().filter(|l| l.kind == kind && l.side == side).count()
    }

    #[test]
    fn spider_gets_eight_legs_paired_left_and_right() {
        let o = corpus_skeleton("spider");
        let (l, r) = (count(&o, ChainKind::Leg, BoneSide::Left), count(&o, ChainKind::Leg, BoneSide::Right));
        assert_eq!((l, r), (4, 4), "{:?}", o.classes.labels.iter().map(|l| (&l.name, l.kind, l.side)).collect::<Vec<_>>());
        let paired = o.classes.labels.iter().filter(|l| l.kind == ChainKind::Leg && l.partner.is_some()).count();
        assert_eq!(paired, 8);
        // Loops never exceed the surface genus (graph noise is not a loop).
        let item = crate::corpus::item("spider", &crate::corpus::CorpusSettings { resolution: 32.0 }).unwrap();
        let m = &item.scene.meshes[0];
        let genus = island_genus(&Topology::new(&m.positions, &m.indices, bw_skinning::topology::default_weld_eps(&m.positions)), 0).unwrap();
        assert!(o.skeleton.large_cycles <= genus, "{} loops, genus {genus}", o.skeleton.large_cycles);
        assert!(o.proposal.confidence >= 0.4, "{}", o.proposal.confidence);
    }

    #[test]
    fn bird_gets_a_pair_of_wings() {
        let o = corpus_skeleton("bird");
        let (l, r) = (count(&o, ChainKind::Wing, BoneSide::Left), count(&o, ChainKind::Wing, BoneSide::Right));
        assert_eq!((l, r), (1, 1), "{:?}", o.classes.labels.iter().map(|l| (&l.name, l.kind, l.side)).collect::<Vec<_>>());
        assert!(o.proposal.preview.bones.iter().any(|b| b.name.starts_with("wing")));
    }

    #[test]
    fn torus_reports_its_loop_and_loses_confidence() {
        use crate::testmesh::{TriMesh, scene_of};
        let ring = scene_of(vec![TriMesh::torus([0.0, 1.0, 0.0], 0.6, 0.15, 48, 16)]);
        let o = propose_skeleton(&ring, 1, &SkeletonSettings::default(), &Limits::default()).unwrap();
        assert_eq!(o.skeleton.large_cycles, 1);
        assert!(o.proposal.warnings.iter().any(|w| w.contains("loop")), "{:?}", o.proposal.warnings);
        let rod = scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.15, 24, 16)]);
        let p = propose_skeleton(&rod, 1, &SkeletonSettings::default(), &Limits::default()).unwrap();
        assert_eq!(p.skeleton.large_cycles, 0);
        assert!(o.proposal.confidence < p.proposal.confidence, "{} vs {}", o.proposal.confidence, p.proposal.confidence);
    }

    #[test]
    fn two_islands_get_two_roots_and_are_reported() {
        use crate::testmesh::{TriMesh, scene_of};
        let two = TriMesh::union(&[TriMesh::tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.1, 12, 12), TriMesh::tube([2.0, 0.0, 0.0], [2.0, 1.5, 0.0], 0.1, 16, 12)]);
        let o = propose_skeleton(&scene_of(vec![two]), 1, &SkeletonSettings::default(), &Limits::default()).unwrap();
        assert_eq!(o.skeleton.roots.len(), 2);
        let roots: Vec<&str> = o.proposal.preview.bones.iter().filter(|b| b.name.starts_with("root")).map(|b| b.name.as_str()).collect();
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert!(o.proposal.evidence.iter().chain(&o.proposal.warnings).any(|w| w.contains("island")), "{:?} {:?}", o.proposal.evidence, o.proposal.warnings);
        // Applies, undoes and stays editable.
        let mut s = scene_of(vec![TriMesh::union(&[TriMesh::tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.1, 12, 12), TriMesh::tube([2.0, 0.0, 0.0], [2.0, 1.5, 0.0], 0.1, 16, 12)])]);
        let before = s.clone();
        let undo = o.proposal.cmd.clone().apply(&mut s).unwrap();
        assert_eq!(s.skeletons.len(), 1);
        undo.apply(&mut s).unwrap();
        assert_eq!(s, before);
    }

    #[test]
    fn rigid_placement_moves_roots_and_points() {
        let scene = IrScene::default();
        let plan = vec![
            PlannedBone { name: "a".into(), head: [0.0; 3], tail: [0.0, 1.0, 0.0], parent: None, role: BoneRole::Spine, side: BoneSide::Center, tags: vec![], partner: None },
            PlannedBone { name: "b".into(), head: [0.0, 1.0, 0.0], tail: [0.0, 2.0, 0.0], parent: Some(0), role: BoneRole::Spine, side: BoneSide::Center, tags: vec![], partner: None },
        ];
        let (cmds, id, _) = build_new_skeleton(&scene, "t", &plan).unwrap();
        let m = frame_matrix([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [5.0, 0.0, 0.0]);
        let all = place_rigidly(&scene, Cmd::Batch { label: "x".into(), cmds }, id, &m).unwrap();
        let mut s = scene.clone();
        Cmd::Batch { label: "x".into(), cmds: all }.apply(&mut s).unwrap();
        let pb = preview_bones(&s, id, false);
        assert_eq!(pb.len(), 2);
        assert!(length(sub(pb[1].tail, [5.0, 2.0, 0.0])) < 1e-9, "{:?}", pb[1]);
        assert_eq!(pb[1].name, "b");
        let mut k = ConstraintKind::Path { points: vec![[1.0, 0.0, 0.0]], closed: false, offset: 0.0, follow: false };
        assert!(move_points(&mut k, &m));
        assert!(!move_points(&mut ConstraintKind::Fixed, &m));
    }
}
