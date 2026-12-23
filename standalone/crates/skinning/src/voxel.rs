//! Geodesic voxel weights (after Dionne & de Lasa, "Geodesic Voxel Binding
//! for Production Character Meshes", 2013), for non-manifold, multi-shell
//! and mechanical meshes.
//!
//! 1. Voxelise the surface (voxels whose centre is within half a voxel
//!    diagonal of a triangle) on a grid of `voxel_resolution` cells along the
//!    longest axis, then flood-fill the outside from the grid border: what
//!    is neither surface nor outside is interior. Open meshes simply have no
//!    interior; distances then run along the shell.
//! 2. Seed each bone with the solid voxels its segment passes through (or
//!    the solid voxel nearest to it) and run Dijkstra over solid voxels with
//!    26-neighbourhood steps of 1, √2, √3 voxels.
//! 3. A vertex's distance to a bone is the geodesic distance of its voxel
//!    plus the offset to the voxel centre; weight `= d^-falloff`.
//!
//! Only the strongest few bones per vertex are kept while accumulating, so
//! memory stays at `O(voxels + vertices)` per bone.

use crate::Note;
use crate::auto::{Ctx, Fail, Progress, Raw};
use crate::spatial::{closest_on_segment, closest_point_triangle};
use bw_core::Category;
use bw_math::{Vec3, length, sub};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Hard cap on voxels per axis (skinning-solver: 512³ final bake).
const MAX_RES: usize = 512;
/// Bones kept per vertex while accumulating (before the influence limit).
const KEEP: usize = 8;

struct Grid {
    lo: Vec3,
    h: f64,
    dims: [usize; 3],
}

impl Grid {
    fn index(&self, c: [usize; 3]) -> usize {
        (c[2] * self.dims[1] + c[1]) * self.dims[0] + c[0]
    }
    fn cell(&self, p: Vec3) -> Option<[usize; 3]> {
        let mut c = [0usize; 3];
        for k in 0..3 {
            let f = ((p[k] - self.lo[k]) / self.h).floor();
            if f.is_nan() || f < 0.0 || f as usize >= self.dims[k] {
                return None;
            }
            c[k] = f as usize;
        }
        Some(c)
    }
    fn center(&self, c: [usize; 3]) -> Vec3 {
        [self.lo[0] + (c[0] as f64 + 0.5) * self.h, self.lo[1] + (c[1] as f64 + 0.5) * self.h, self.lo[2] + (c[2] as f64 + 0.5) * self.h]
    }
    fn coords(&self, i: usize) -> [usize; 3] {
        let x = i % self.dims[0];
        let y = (i / self.dims[0]) % self.dims[1];
        let z = i / (self.dims[0] * self.dims[1]);
        [x, y, z]
    }
    fn len(&self) -> usize {
        self.dims[0] * self.dims[1] * self.dims[2]
    }
}

pub(crate) fn solve(ctx: &Ctx<'_>, out: &mut Raw, notes: &mut Vec<Note>, pr: &mut Progress<'_>) -> Result<(), Fail> {
    let topo = ctx.topo;
    let wn = topo.welded_len();
    let active: Vec<usize> = (0..wn).filter(|&w| ctx.active[w]).collect();
    if active.is_empty() {
        return Ok(());
    }
    let mut pts: Vec<Vec3> = active.iter().map(|&w| topo.positions[w]).collect();
    for s in &ctx.segs {
        pts.push(s.head);
        pts.push(s.tail);
    }
    let (mut lo, mut hi) = crate::topology::bounds(pts.into_iter());
    let ext = (0..3).map(|k| hi[k] - lo[k]).fold(0.0f64, f64::max);
    if !ext.is_finite() || ext <= 0.0 {
        return Err(Fail::Failed("degenerate volume".into()));
    }
    let res = ctx.settings.voxel_resolution.clamp(8, MAX_RES);
    let h = ext / res as f64;
    for k in 0..3 {
        lo[k] -= 2.0 * h;
        hi[k] += 2.0 * h;
    }
    let dims = [0, 1, 2].map(|k| (((hi[k] - lo[k]) / h).ceil() as usize).clamp(1, MAX_RES + 4));
    let grid = Grid { lo, h, dims };
    let total = grid.len();
    if total > 200_000_000 {
        return Err(Fail::Failed(format!("voxel grid too large ({total} cells)")));
    }
    pr.tick(0.0, "voxel: surface")?;

    // 1. Surface voxels of active triangles.
    let mut state = vec![0u8; total]; // 0 empty, 1 surface, 2 outside, 3 interior
    let reach = h * 0.866_025_403_784_438_6 + 1e-12;
    let tris: Vec<[u32; 3]> = topo.triangles.iter().filter(|t| ctx.active[t[0] as usize]).copied().collect();
    for (ti, t) in tris.iter().enumerate() {
        let (a, b, c) = (topo.positions[t[0] as usize], topo.positions[t[1] as usize], topo.positions[t[2] as usize]);
        let (tlo, thi) = crate::topology::bounds([a, b, c].into_iter());
        let c0 = [0, 1, 2].map(|k| (((tlo[k] - reach - grid.lo[k]) / h).floor().max(0.0)) as usize);
        let c1 = [0, 1, 2].map(|k| ((((thi[k] + reach - grid.lo[k]) / h).floor()) as usize).min(dims[k] - 1));
        for z in c0[2]..=c1[2] {
            for y in c0[1]..=c1[1] {
                for x in c0[0]..=c1[0] {
                    let cc = grid.center([x, y, z]);
                    let (q, _) = closest_point_triangle(cc, a, b, c);
                    if length(sub(cc, q)) <= reach {
                        state[grid.index([x, y, z])] = 1;
                    }
                }
            }
        }
        if ti % 8192 == 8191 {
            pr.tick(0.2 * ti as f32 / tris.len() as f32, "voxel: surface")?;
        }
    }
    // Active vertices that are in no triangle still need a voxel.
    for &w in &active {
        if let Some(c) = grid.cell(topo.positions[w]) {
            let i = grid.index(c);
            if state[i] == 0 {
                state[i] = 1;
            }
        }
    }
    pr.tick(0.2, "voxel: flood fill")?;
    // 2. Outside: 6-connected flood from the border through empty cells.
    let mut queue: Vec<usize> = Vec::new();
    for (i, s) in state.iter_mut().enumerate() {
        let c = grid.coords(i);
        let border = (0..3).any(|k| c[k] == 0 || c[k] == dims[k] - 1);
        if border && *s == 0 {
            *s = 2;
            queue.push(i);
        }
    }
    while let Some(i) = queue.pop() {
        let c = grid.coords(i);
        for k in 0..3 {
            for d in [-1i64, 1] {
                let v = c[k] as i64 + d;
                if v < 0 || v as usize >= dims[k] {
                    continue;
                }
                let mut n = c;
                n[k] = v as usize;
                let j = grid.index(n);
                if state[j] == 0 {
                    state[j] = 2;
                    queue.push(j);
                }
            }
        }
    }
    let mut interior = 0usize;
    for s in state.iter_mut() {
        if *s == 0 {
            *s = 3;
            interior += 1;
        }
    }
    // Compact solid index.
    let mut solid_of = vec![u32::MAX; total];
    let mut solid: Vec<usize> = Vec::new();
    for (i, &s) in state.iter().enumerate() {
        if s == 1 || s == 3 {
            solid_of[i] = solid.len() as u32;
            solid.push(i);
        }
    }
    notes.push(Note::new(Category::Read, "VOXEL_GRID", format!("{}×{}×{} voxels of {h:.4}; {} solid ({interior} interior)", dims[0], dims[1], dims[2], solid.len())));
    if interior == 0 {
        notes.push(Note::new(Category::Approximated, "VOXEL_NO_INTERIOR", "the mesh encloses no volume; distances run along the surface"));
    }

    // Vertex → (solid voxel, offset to its centre).
    let vert_voxel: Vec<Option<(u32, f64)>> = active
        .iter()
        .map(|&w| {
            let p = topo.positions[w];
            let c = grid.cell(p)?;
            let s = solid_of[grid.index(c)];
            (s != u32::MAX).then(|| (s, length(sub(p, grid.center(c)))))
        })
        .collect();

    let mut best: Vec<Vec<(u32, f64)>> = vec![Vec::new(); active.len()];
    let mut dist = vec![f64::INFINITY; solid.len()];
    let offsets: Vec<([i64; 3], f64)> = {
        let mut v = Vec::new();
        for dz in -1i64..=1 {
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    if dx == 0 && dy == 0 && dz == 0 {
                        continue;
                    }
                    let l = ((dx * dx + dy * dy + dz * dz) as f64).sqrt() * h;
                    v.push(([dx, dy, dz], l));
                }
            }
        }
        v
    };
    let falloff = ctx.settings.voxel_falloff.max(0.5);
    let mut unseeded = 0usize;
    for (bi, s) in ctx.segs.iter().enumerate() {
        dist.iter_mut().for_each(|d| *d = f64::INFINITY);
        let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();
        let seg_len = length(sub(s.tail, s.head));
        let steps = ((seg_len / (0.5 * h)).ceil() as usize).max(1);
        let mut seeded = false;
        for k in 0..=steps {
            let t = k as f64 / steps as f64;
            let p = [s.head[0] + (s.tail[0] - s.head[0]) * t, s.head[1] + (s.tail[1] - s.head[1]) * t, s.head[2] + (s.tail[2] - s.head[2]) * t];
            if let Some(c) = grid.cell(p) {
                let si = solid_of[grid.index(c)];
                if si != u32::MAX {
                    let d = length(sub(p, grid.center(c)));
                    if d < dist[si as usize] {
                        dist[si as usize] = d;
                        heap.push(Reverse((d.to_bits(), si)));
                        seeded = true;
                    }
                }
            }
        }
        if !seeded {
            // Bone outside the volume: seed the solid voxel nearest to it.
            let mut nearest: Option<(f64, u32)> = None;
            for (si, &i) in solid.iter().enumerate() {
                let cc = grid.center(grid.coords(i));
                let (q, _) = closest_on_segment(cc, s.head, s.tail);
                let d = length(sub(cc, q));
                if nearest.is_none_or(|(bd, _)| d < bd) {
                    nearest = Some((d, si as u32));
                }
            }
            if let Some((d, si)) = nearest {
                dist[si as usize] = d;
                heap.push(Reverse((d.to_bits(), si)));
                unseeded += 1;
            }
        }
        while let Some(Reverse((bits, si))) = heap.pop() {
            let d = f64::from_bits(bits);
            if d > dist[si as usize] {
                continue;
            }
            let c = grid.coords(solid[si as usize]);
            for (o, l) in &offsets {
                let n = [c[0] as i64 + o[0], c[1] as i64 + o[1], c[2] as i64 + o[2]];
                if (0..3).any(|k| n[k] < 0 || n[k] as usize >= dims[k]) {
                    continue;
                }
                let j = solid_of[grid.index([n[0] as usize, n[1] as usize, n[2] as usize])];
                if j == u32::MAX {
                    continue;
                }
                let nd = d + l;
                if nd < dist[j as usize] {
                    dist[j as usize] = nd;
                    heap.push(Reverse((nd.to_bits(), j)));
                }
            }
        }
        for (k, vv) in vert_voxel.iter().enumerate() {
            let Some((si, off)) = vv else { continue };
            let d = dist[*si as usize] + off;
            if !d.is_finite() {
                continue;
            }
            let wgt = 1.0 / d.max(0.5 * h).powf(falloff);
            let list = &mut best[k];
            list.push((s.index, wgt));
            if list.len() > KEEP {
                // Drop the weakest (ties: higher bone index).
                let (wi, _) = list.iter().enumerate().min_by(|a, b| a.1.1.total_cmp(&b.1.1).then(b.1.0.cmp(&a.1.0))).expect("non-empty");
                list.remove(wi);
            }
        }
        pr.tick(0.3 + 0.7 * (bi + 1) as f32 / ctx.segs.len() as f32, "voxel: geodesic distances")?;
    }
    if unseeded > 0 {
        notes.push(Note::new(Category::Approximated, "VOXEL_BONE_OUTSIDE", format!("{unseeded} bone(s) lie outside the mesh volume; seeded from the nearest solid voxel")));
    }
    let mut unreached = 0usize;
    for (k, &w) in active.iter().enumerate() {
        if best[k].is_empty() {
            unreached += 1;
            out[w] = vec![(ctx.nearest(topo.positions[w]).0, 1.0)];
        } else {
            let mut l = std::mem::take(&mut best[k]);
            l.sort_by_key(|x| x.0);
            // d^-falloff is unbounded: normalise here, before clamping.
            let sum: f64 = l.iter().map(|x| x.1).sum();
            for x in l.iter_mut() {
                x.1 /= sum;
            }
            out[w] = l;
        }
    }
    if unreached > 0 {
        notes.push(Note::new(Category::Approximated, "VOXEL_UNREACHED", format!("{unreached} vertex(es) unreachable through the volume took their nearest bone")));
    }
    Ok(())
}
