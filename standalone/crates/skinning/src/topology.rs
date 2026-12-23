//! Mesh topology for weighting: welded vertices (UV/normal seams share
//! weights), adjacency, islands and quality statistics (spec §6.1 "detect
//! disconnected mesh islands", "mesh repair assist").
//!
//! Everything is deterministic: welding visits vertices in index order and
//! a welded vertex takes the lowest original index as its representative.

use bw_math::{Vec3, cross, length, sub};
use std::collections::HashMap;

/// Welded mesh connectivity.
#[derive(Debug, Clone, PartialEq)]
pub struct Topology {
    /// Original vertex → welded vertex.
    pub weld: Vec<u32>,
    /// Welded vertex → representative (lowest) original vertex.
    pub representative: Vec<u32>,
    /// Welded positions (f64).
    pub positions: Vec<Vec3>,
    /// Non-degenerate triangles over welded vertices.
    pub triangles: Vec<[u32; 3]>,
    adj_offsets: Vec<u32>,
    adj: Vec<u32>,
    /// Welded vertex → island id (0-based, in order of first vertex).
    pub island: Vec<u32>,
    pub island_count: usize,
    pub stats: MeshStats,
}

/// Counts used to judge whether a smooth solver can run (skinning-solver
/// fallback chain) and shown by the mesh repair assist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MeshStats {
    pub vertices: usize,
    pub welded_vertices: usize,
    pub triangles: usize,
    /// Triangles dropped: repeated welded index, zero area or out-of-range index.
    pub degenerate_triangles: usize,
    pub invalid_indices: usize,
    /// Edges used by exactly one triangle (holes, open borders).
    pub boundary_edges: usize,
    /// Edges used by more than two triangles.
    pub non_manifold_edges: usize,
    /// Triangles touching a non-manifold edge.
    pub non_manifold_triangles: usize,
    /// Welded vertices not used by any triangle.
    pub isolated_vertices: usize,
}

impl MeshStats {
    /// Share of triangles touching a non-manifold edge.
    pub fn non_manifold_ratio(&self) -> f64 {
        if self.triangles == 0 { 0.0 } else { self.non_manifold_triangles as f64 / self.triangles as f64 }
    }
    /// Closed two-manifold with no degenerate faces.
    pub fn is_clean(&self) -> bool {
        self.triangles > 0 && self.boundary_edges == 0 && self.non_manifold_edges == 0 && self.degenerate_triangles == 0 && self.invalid_indices == 0
    }
}

pub fn to_f64(p: [f32; 3]) -> Vec3 {
    [p[0] as f64, p[1] as f64, p[2] as f64]
}

/// Default weld tolerance: 1e-6 of the bounding-box diagonal.
pub fn default_weld_eps(positions: &[[f32; 3]]) -> f64 {
    let (lo, hi) = bounds(positions.iter().map(|p| to_f64(*p)));
    (length(sub(hi, lo)) * 1e-6).max(1e-12)
}

pub fn bounds(points: impl Iterator<Item = Vec3>) -> (Vec3, Vec3) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    if lo[0] > hi[0] {
        return ([0.0; 3], [0.0; 3]);
    }
    (lo, hi)
}

impl Topology {
    /// Build from a triangle list. Vertices closer than `weld_eps` merge.
    pub fn new(positions: &[[f32; 3]], indices: &[u32], weld_eps: f64) -> Self {
        let n = positions.len();
        let eps = weld_eps.max(0.0);
        let cell = if eps > 0.0 { eps } else { 1.0 };
        let key = |p: Vec3| -> [i64; 3] { [(p[0] / cell).floor() as i64, (p[1] / cell).floor() as i64, (p[2] / cell).floor() as i64] };
        let mut grid: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
        let mut weld = vec![0u32; n];
        let mut representative = Vec::new();
        let mut welded_pos: Vec<Vec3> = Vec::new();
        for (v, p) in positions.iter().enumerate() {
            let p = to_f64(*p);
            let k = key(p);
            let mut found: Option<u32> = None;
            if p.iter().all(|c| c.is_finite()) {
                'search: for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            if let Some(list) = grid.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                                for &w in list {
                                    let q = welded_pos[w as usize];
                                    if length(sub(p, q)) <= eps && found.is_none_or(|f| w < f) {
                                        found = Some(w);
                                        if eps == 0.0 {
                                            break 'search;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let w = match found {
                Some(w) => w,
                None => {
                    let w = welded_pos.len() as u32;
                    welded_pos.push(p);
                    representative.push(v as u32);
                    grid.entry(k).or_default().push(w);
                    w
                }
            };
            weld[v] = w;
        }
        let wn = welded_pos.len();
        let mut stats = MeshStats { vertices: n, welded_vertices: wn, ..Default::default() };
        let mut triangles = Vec::with_capacity(indices.len() / 3);
        for t in indices.as_chunks::<3>().0 {
            if t.iter().any(|&i| i as usize >= n) {
                stats.invalid_indices += 1;
                continue;
            }
            let w = [weld[t[0] as usize], weld[t[1] as usize], weld[t[2] as usize]];
            let (a, b, c) = (welded_pos[w[0] as usize], welded_pos[w[1] as usize], welded_pos[w[2] as usize]);
            let area2 = length(cross(sub(b, a), sub(c, a)));
            if w[0] == w[1] || w[1] == w[2] || w[0] == w[2] || area2.is_nan() || area2 <= 1e-300 {
                stats.degenerate_triangles += 1;
                continue;
            }
            triangles.push(w);
        }
        stats.triangles = triangles.len();

        // Edges: sorted (min, max, triangle) list.
        let mut edges: Vec<(u32, u32, u32)> = Vec::with_capacity(triangles.len() * 3);
        for (ti, t) in triangles.iter().enumerate() {
            for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                edges.push((a.min(b), a.max(b), ti as u32));
            }
        }
        edges.sort_unstable();
        let mut nm_tri = vec![false; triangles.len()];
        let mut i = 0;
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(edges.len() * 2);
        while i < edges.len() {
            let mut j = i;
            while j < edges.len() && edges[j].0 == edges[i].0 && edges[j].1 == edges[i].1 {
                j += 1;
            }
            match j - i {
                1 => stats.boundary_edges += 1,
                2 => {}
                _ => {
                    stats.non_manifold_edges += 1;
                    for e in &edges[i..j] {
                        nm_tri[e.2 as usize] = true;
                    }
                }
            }
            pairs.push((edges[i].0, edges[i].1));
            pairs.push((edges[i].1, edges[i].0));
            i = j;
        }
        stats.non_manifold_triangles = nm_tri.iter().filter(|x| **x).count();
        pairs.sort_unstable();
        let mut adj_offsets = vec![0u32; wn + 1];
        for &(a, _) in &pairs {
            adj_offsets[a as usize + 1] += 1;
        }
        for k in 0..wn {
            adj_offsets[k + 1] += adj_offsets[k];
        }
        let adj: Vec<u32> = pairs.iter().map(|p| p.1).collect();
        stats.isolated_vertices = (0..wn).filter(|&k| adj_offsets[k] == adj_offsets[k + 1]).count();

        // Islands by union-find over edges.
        let mut parent: Vec<u32> = (0..wn as u32).collect();
        fn find(p: &mut [u32], mut x: u32) -> u32 {
            while p[x as usize] != x {
                p[x as usize] = p[p[x as usize] as usize];
                x = p[x as usize];
            }
            x
        }
        for &(a, b) in &pairs {
            let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
            if ra != rb {
                let (lo, hi) = (ra.min(rb), ra.max(rb));
                parent[hi as usize] = lo;
            }
        }
        let mut island = vec![u32::MAX; wn];
        let mut root_island: HashMap<u32, u32> = HashMap::new();
        let mut island_count = 0usize;
        // Ids are assigned in vertex order (the map is only looked up, never
        // iterated), so numbering is deterministic.
        for (v, slot) in island.iter_mut().enumerate() {
            let r = find(&mut parent, v as u32);
            *slot = *root_island.entry(r).or_insert_with(|| {
                island_count += 1;
                island_count as u32 - 1
            });
        }
        Self { weld, representative, positions: welded_pos, triangles, adj_offsets, adj, island, island_count, stats }
    }

    pub fn welded_len(&self) -> usize {
        self.positions.len()
    }

    /// Welded neighbours of welded vertex `w`, ascending.
    pub fn neighbours(&self, w: u32) -> &[u32] {
        let (a, b) = (self.adj_offsets[w as usize] as usize, self.adj_offsets[w as usize + 1] as usize);
        &self.adj[a..b]
    }

    /// Original vertices of every welded vertex, in ascending order.
    pub fn members(&self) -> Vec<Vec<u32>> {
        let mut m = vec![Vec::new(); self.welded_len()];
        for (v, &w) in self.weld.iter().enumerate() {
            m[w as usize].push(v as u32);
        }
        m
    }

    /// Welded vertices of each island.
    pub fn island_vertices(&self) -> Vec<Vec<u32>> {
        let mut out = vec![Vec::new(); self.island_count];
        for (w, &i) in self.island.iter().enumerate() {
            out[i as usize].push(w as u32);
        }
        out
    }

    /// Original vertices connected to original vertex `seed` (spec §6.3.3
    /// connected-region selection).
    pub fn connected(&self, seed: u32) -> Vec<u32> {
        let Some(&w) = self.weld.get(seed as usize) else { return Vec::new() };
        let isl = self.island[w as usize];
        self.weld.iter().enumerate().filter(|(_, x)| self.island[**x as usize] == isl).map(|(v, _)| v as u32).collect()
    }

    /// Per-island centroid, bounding box and principal axis (rigid binding
    /// pivots: bounding-box centre or cylinder axis, spec §6.2.1).
    pub fn island_info(&self) -> Vec<IslandInfo> {
        self.island_vertices()
            .into_iter()
            .map(|vs| {
                let pts: Vec<Vec3> = vs.iter().map(|&w| self.positions[w as usize]).collect();
                let n = pts.len().max(1) as f64;
                let mut c = [0.0; 3];
                for p in &pts {
                    for k in 0..3 {
                        c[k] += p[k] / n;
                    }
                }
                let (lo, hi) = bounds(pts.iter().copied());
                IslandInfo { vertices: vs, centroid: c, min: lo, max: hi, axis: principal_axis(&pts, c) }
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IslandInfo {
    /// Welded vertices.
    pub vertices: Vec<u32>,
    pub centroid: Vec3,
    pub min: Vec3,
    pub max: Vec3,
    /// Unit axis of largest variance (cylinder axis); +Y for degenerate input.
    pub axis: Vec3,
}

impl IslandInfo {
    pub fn bbox_center(&self) -> Vec3 {
        [(self.min[0] + self.max[0]) * 0.5, (self.min[1] + self.max[1]) * 0.5, (self.min[2] + self.max[2]) * 0.5]
    }
}

/// Largest-variance direction by power iteration on the covariance
/// (fixed 64 iterations from a fixed start: deterministic).
pub fn principal_axis(pts: &[Vec3], c: Vec3) -> Vec3 {
    let mut m = [[0.0f64; 3]; 3];
    for p in pts {
        let d = sub(*p, c);
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += d[i] * d[j];
            }
        }
    }
    let mut v = [0.577_350_269_189_625_8, 0.577_350_269_189_625_8, 0.577_350_269_189_625_8];
    for _ in 0..64 {
        let w = [m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2], m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2], m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2]];
        match bw_math::normalize(w) {
            Some(n) => v = n,
            None => return [0.0, 1.0, 0.0],
        }
    }
    // Canonical sign: largest component positive.
    let k = (0..3).max_by(|&a, &b| v[a].abs().total_cmp(&v[b].abs()).then(b.cmp(&a))).unwrap_or(1);
    if v[k] < 0.0 { [-v[0], -v[1], -v[2]] } else { v }
}

/// Cotangent Laplacian (stiffness, positive semi-definite) and lumped
/// barycentric mass over welded vertices. Returns `(rows, mass)`, where
/// `rows` lists `(col, value)` per row in column order, diagonal included.
pub fn cotan_laplacian(topo: &Topology) -> (Rows, Vec<f64>) {
    cotan_laplacian_with(topo, crate::parallel::default_threads())
}

/// [`cotan_laplacian`] on `threads` workers (ADR-0040). The result is
/// bit-identical for every thread count: triangle entries are generated per
/// contiguous triangle range and joined in order, and the lumped mass is
/// summed sequentially in triangle order.
pub fn cotan_laplacian_with(topo: &Topology, threads: usize) -> (Rows, Vec<f64>) {
    let n = topo.welded_len();
    let tri_points = |t: &[u32; 3]| [topo.positions[t[0] as usize], topo.positions[t[1] as usize], topo.positions[t[2] as usize]];
    let mut mass = vec![0.0f64; n];
    for t in &topo.triangles {
        let p = tri_points(t);
        let area = 0.5 * length(cross(sub(p[1], p[0]), sub(p[2], p[0])));
        for &v in t {
            mass[v as usize] += area / 3.0;
        }
    }
    let entries = crate::parallel::map_ranges(topo.triangles.len(), threads, 4096, |range| {
        let mut entries: Vec<(u32, u32, f64)> = Vec::with_capacity(range.len() * 12);
        for t in &topo.triangles[range] {
            let p = tri_points(t);
            for k in 0..3 {
                // Cotangent of the angle at vertex k weights the opposite edge.
                let (i, j) = ((k + 1) % 3, (k + 2) % 3);
                let (u, v) = (sub(p[i], p[k]), sub(p[j], p[k]));
                let cr = length(cross(u, v));
                let cot = if cr > 1e-300 { (bw_math::dot(u, v) / cr).clamp(-1e5, 1e5) } else { 0.0 };
                let w = 0.5 * cot;
                let (a, b) = (t[i], t[j]);
                entries.push((a, b, -w));
                entries.push((b, a, -w));
                entries.push((a, a, w));
                entries.push((b, b, w));
            }
        }
        entries
    });
    (accumulate_rows_with(n, entries, threads), mass)
}

/// Compressed sparse rows: row `i` holds `vals[indptr[i]..indptr[i+1]]`
/// with columns `cols[...]`, in column order. Flat storage avoids one
/// `Vec` per row, which dominates at 500k vertices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rows {
    /// `n + 1` row offsets into `cols`/`vals`.
    pub indptr: Vec<u32>,
    pub cols: Vec<u32>,
    pub vals: Vec<f64>,
}

impl Rows {
    /// Start/end of row `i` in `cols`/`vals` (zip them for `(col, value)`).
    pub fn row_range(&self, i: usize) -> (usize, usize) {
        (self.indptr[i] as usize, self.indptr[i + 1] as usize)
    }
}

/// Sum duplicate `(row, col)` entries into sorted CSR rows.
pub fn accumulate_rows(n: usize, entries: Vec<(u32, u32, f64)>) -> Rows {
    accumulate_rows_with(n, entries, crate::parallel::default_threads())
}

/// [`accumulate_rows`] on `threads` workers (ADR-0040). Entries are first
/// distributed to their rows by a stable counting sort (insertion order kept
/// inside a row); each contiguous row range is then merged independently:
/// stable sort by column, duplicates summed in insertion order. That is the
/// same per-row operation sequence as a global stable sort by `(row, col)`,
/// so the result is bit-identical for every thread count.
pub fn accumulate_rows_with(n: usize, entries: Vec<(u32, u32, f64)>, threads: usize) -> Rows {
    // Stable counting sort by row.
    let mut start = vec![0usize; n + 1];
    for e in &entries {
        start[e.0 as usize + 1] += 1;
    }
    for r in 0..n {
        start[r + 1] += start[r];
    }
    let mut next = start.clone();
    let mut by_row: Vec<(u32, f64)> = vec![(0, 0.0); entries.len()];
    for &(r, c, v) in &entries {
        by_row[next[r as usize]] = (c, v);
        next[r as usize] += 1;
    }
    drop(entries);

    struct Part {
        row_len: Vec<u32>,
        cols: Vec<u32>,
        vals: Vec<f64>,
    }
    let parts = crate::parallel::map_parts(n, threads, 4096, |rows| {
        let mut part = Part { row_len: Vec::with_capacity(rows.len()), cols: Vec::new(), vals: Vec::new() };
        let mut scratch: Vec<(u32, f64)> = Vec::new();
        for r in rows {
            scratch.clear();
            scratch.extend_from_slice(&by_row[start[r]..start[r + 1]]);
            // Stable: equal columns keep insertion order, so sums are reproducible.
            scratch.sort_by_key(|e| e.0);
            let before = part.cols.len();
            let mut last_c = u32::MAX;
            for &(c, v) in &scratch {
                if c == last_c {
                    if let Some(x) = part.vals.last_mut() {
                        *x += v;
                    }
                } else {
                    part.cols.push(c);
                    part.vals.push(v);
                    last_c = c;
                }
            }
            part.row_len.push((part.cols.len() - before) as u32);
        }
        part
    });
    let total: usize = parts.iter().map(|p| p.cols.len()).sum();
    let mut indptr = Vec::with_capacity(n + 1);
    indptr.push(0u32);
    let mut cols: Vec<u32> = Vec::with_capacity(total);
    let mut vals: Vec<f64> = Vec::with_capacity(total);
    for p in parts {
        for len in p.row_len {
            indptr.push(indptr.last().copied().unwrap_or(0) + len);
        }
        cols.extend(p.cols);
        vals.extend(p.vals);
    }
    Rows { indptr, cols, vals }
}
