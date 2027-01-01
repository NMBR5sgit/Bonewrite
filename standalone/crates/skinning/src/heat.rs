//! Heat-diffusion weights (Baran & Popović, "Automatic Rigging and
//! Animation of 3D Characters", 2007).
//!
//! For each bone `b`, solve `(L + M·H) w_b = M·H·p_b` over the welded
//! surface: `L` is the cotangent Laplacian (stiffness), `M` the lumped
//! vertex area, `H_jj = c / d_j²` with `d_j` the distance from vertex `j`
//! to its nearest *visible* bone (the segment to the bone does not cross
//! the mesh), and `p_b(j) = 1` when that bone is `b`. The matrix is the
//! same for every bone, so it is factorised once and back-substituted in
//! batches.
//!
//! Islands where no vertex sees a bone use the nearest bone regardless of
//! visibility (reported); vertices in no triangle cannot diffuse and take
//! their nearest bone.

use crate::Note;
use crate::auto::{Ctx, Fail, Progress, Raw};
use crate::bones::seg_distance;
use crate::solve::SpdSolver;
use crate::spatial::{TriBvh, closest_on_segment};
use crate::topology::{Rows, cotan_laplacian_with};
use bw_core::Category;

/// How far `p` lies behind the head of `s` (on its parent's side of the
/// joint, against the bone's direction); 0 in front of the head plane.
pub(crate) fn behind_head(p: bw_math::Vec3, s: &crate::bones::BoneSeg) -> f64 {
    let Some(u) = bw_math::normalize(bw_math::sub(s.tail, s.head)) else { return 0.0 };
    (-bw_math::dot(bw_math::sub(p, s.head), u)).max(0.0)
}

/// Per candidate segment: whether its parent bone is a candidate too (skin
/// behind its head can be handed up the chain).
pub(crate) fn handoff(ctx: &Ctx<'_>) -> Vec<bool> {
    let cand: std::collections::HashSet<u32> = ctx.segs.iter().map(|s| s.index).collect();
    ctx.segs
        .iter()
        .map(|s| u32::try_from(ctx.skeleton.bones[s.index as usize].parent_index).is_ok_and(|p| cand.contains(&p)))
        .collect()
}

/// Nearest bone(s) of a vertex: `(bone, distance)`; two bones when they are
/// equally near (within 1e-6 relative), each then gets half the source.
///
/// Skin behind a bone's head belongs to its parent's side of the joint: for
/// choosing, the distance to such a bone grows by how far behind its head
/// the vertex lies (when the parent can take it). Plain nearest-bone gave
/// the thighs her lower belly, their heads sitting forward of the short,
/// deep pelvis (run 18: thigh_l 0.60 / thigh_r 0.28 on the belly front
/// against the author's pelvis 0.9; the legs spreading in a jumping jack
/// tore it). The returned distance (the heat strength) stays the true one.
fn sources(ctx: &Ctx<'_>, bvh: &TriBvh, w: usize, visible_only: bool, hand: &[bool]) -> Vec<(u32, f64)> {
    let p = ctx.topo.positions[w];
    let mut cand: Vec<(f64, u32, usize)> = ctx
        .segs
        .iter()
        .enumerate()
        .map(|(k, s)| (seg_distance(p, s) + if hand.get(k).copied().unwrap_or(false) { behind_head(p, s) } else { 0.0 }, s.index, k))
        .collect();
    let order = |a: &(f64, u32, usize), b: &(f64, u32, usize)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
    // Only the nearest `take` candidates are ever read: select them first so
    // 500 bones cost O(bones) per vertex instead of a full sort. Bone indices
    // are unique, so the order is total and the kept prefix is identical.
    let take = if visible_only { 6 } else { 1 };
    if cand.len() > take {
        cand.select_nth_unstable_by(take - 1, order);
        cand.truncate(take);
    }
    cand.sort_by(order);
    let skip = [w as u32];
    // (bone, choosing distance, true distance)
    let mut out: Vec<(u32, f64, f64)> = Vec::new();
    for &(d, b, k) in &cand {
        if let Some(first) = out.first()
            && d > first.1 * (1.0 + 1e-6) + 1e-12
        {
            break;
        }
        let s = &ctx.segs[k];
        if visible_only {
            let (q, _) = closest_on_segment(p, s.head, s.tail);
            if bvh.segment_blocked(p, q, &skip, 1e-6) {
                continue;
            }
        }
        out.push((b, d, seg_distance(p, s)));
        if out.len() == 2 {
            break;
        }
    }
    out.into_iter().map(|(b, _, d)| (b, d)).collect()
}

/// Vertices per bone-visibility slab (progress and cancellation granularity).
const VISIBILITY_SLAB: usize = 1 << 14;

/// Working-set budget for the batches solved at once (right-hand sides plus
/// the dense solver matrix, 16 bytes per entry).
const SOLVE_BUDGET_BYTES: usize = 1 << 30;

/// One batch of back-substitutions: heat source columns for `bones`, solved
/// together, reduced to the sparse `(vertex, weight)` entries above 1e-9 per
/// bone, in vertex order.
fn solve_batch(solver: &SpdSolver, src: &[Vec<(u32, f64)>], mh: &[f64], bones: &[u32]) -> Result<Vec<Vec<(u32, f64)>>, Fail> {
    let mut cols: Vec<Vec<f64>> = bones
        .iter()
        .map(|&b| {
            src.iter()
                .zip(mh)
                .map(|(s, &m)| {
                    let share = s.iter().filter(|x| x.0 == b).count() as f64 / s.len().max(1) as f64;
                    m * share
                })
                .collect()
        })
        .collect();
    solver.solve_columns(&mut cols);
    let mut out = Vec::with_capacity(cols.len());
    for col in &cols {
        let mut sparse = Vec::new();
        for (k, &x) in col.iter().enumerate() {
            if !x.is_finite() {
                return Err(Fail::Failed("non-finite heat solution".into()));
            }
            if x > 1e-9 {
                sparse.push((k as u32, x.min(1.0)));
            }
        }
        out.push(sparse);
    }
    Ok(out)
}

pub(crate) fn solve(ctx: &Ctx<'_>, out: &mut Raw, notes: &mut Vec<Note>, pr: &mut Progress<'_>) -> Result<(), Fail> {
    let topo = ctx.topo;
    let wn = topo.welded_len();
    let threads = crate::parallel::resolve(ctx.settings.threads);
    pr.tick(0.0, "heat: Laplacian")?;
    let (lap, mass) = cotan_laplacian_with(topo, threads);
    let bvh = TriBvh::new(topo.positions.clone(), topo.triangles.clone());
    let hand = handoff(ctx);
    // Solve over active vertices that belong to at least one triangle.
    let mut index = vec![u32::MAX; wn];
    let mut verts: Vec<usize> = Vec::new();
    let mut isolated = 0usize;
    for w in 0..wn {
        if !ctx.active[w] {
            continue;
        }
        if topo.neighbours(w as u32).is_empty() || mass[w] <= 0.0 {
            out[w] = vec![(ctx.nearest(topo.positions[w]).0, 1.0)];
            isolated += 1;
            continue;
        }
        index[w] = verts.len() as u32;
        verts.push(w);
    }
    if isolated > 0 {
        notes.push(Note::new(Category::Approximated, "HEAT_ISOLATED_VERTICES", format!("{isolated} vertex(es) in no triangle took their nearest bone")));
    }
    if verts.is_empty() {
        return Ok(());
    }
    let n = verts.len();
    pr.tick(0.1, "heat: bone visibility")?;
    // Vertices are independent: each slab is split into contiguous ranges
    // over the worker threads and joined in order, with a progress tick (and
    // so a cancellation point) between slabs.
    let mut src: Vec<Vec<(u32, f64)>> = Vec::with_capacity(n);
    for lo in (0..n).step_by(VISIBILITY_SLAB) {
        let hi = (lo + VISIBILITY_SLAB).min(n);
        src.extend(crate::parallel::map_ranges(hi - lo, threads, 256, |r| r.map(|k| sources(ctx, &bvh, verts[lo + k], true, &hand)).collect()));
        pr.tick(0.1 + 0.3 * hi as f32 / n as f32, "heat: bone visibility")?;
    }
    // Islands where nothing is visible: ignore visibility there.
    let mut island_has = vec![false; topo.island_count];
    for (k, &w) in verts.iter().enumerate() {
        if !src[k].is_empty() {
            island_has[topo.island[w] as usize] = true;
        }
    }
    let mut blind = 0usize;
    for (k, &w) in verts.iter().enumerate() {
        if !island_has[topo.island[w] as usize] {
            src[k] = sources(ctx, &bvh, w, false, &hand);
            blind += 1;
        }
    }
    if blind > 0 {
        notes.push(Note::new(Category::Approximated, "HEAT_NO_VISIBLE_BONE", format!("{blind} vertex(es) on islands that see no bone used the nearest bone instead")));
    }
    let c = ctx.settings.heat_strength.max(1e-12);
    // System matrix and per-vertex heat term M·H, built directly as CSR.
    let mut mh = vec![0.0f64; n];
    for (k, &w) in verts.iter().enumerate() {
        if let Some(&(_, d)) = src[k].first() {
            mh[k] = mass[w] * c / (d * d).max(1e-12);
        }
    }
    let mut rows = Rows { indptr: vec![0u32; n + 1], cols: Vec::new(), vals: Vec::new() };
    rows.cols.reserve(lap.cols.len());
    rows.vals.reserve(lap.vals.len());
    for (k, &w) in verts.iter().enumerate() {
        let (s, e) = lap.row_range(w);
        for m in s..e {
            let j = lap.cols[m];
            let jj = index[j as usize];
            if jj == u32::MAX {
                continue;
            }
            let v = if jj as usize == k { lap.vals[m] + mh[k] } else { lap.vals[m] };
            rows.cols.push(jj);
            rows.vals.push(v);
        }
        rows.indptr[k + 1] = rows.cols.len() as u32;
    }
    pr.tick(0.45, "heat: factorising")?;
    let solver = SpdSolver::new(&rows).map_err(Fail::Failed)?;
    // Right-hand sides per bone, in batches. The batches are fixed by
    // `bones_per_batch` alone (never by the thread count), so every column is
    // solved in the same block shape whatever the parallelism. Whole batches
    // run on separate threads, a group at a time, and their sparse results are
    // merged in bone order. Groups are sized to a memory budget.
    let bones: Vec<u32> = ctx.segs.iter().map(|s| s.index).collect();
    let batch = ctx.settings.bones_per_batch.max(1);
    let tasks: Vec<&[u32]> = bones.chunks(batch).collect();
    let per_task = batch.min(bones.len()) * n * 2 * std::mem::size_of::<f64>();
    let in_flight = (SOLVE_BUDGET_BYTES / per_task.max(1)).clamp(1, threads);
    let mut acc: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n];
    for lo in (0..tasks.len()).step_by(in_flight) {
        let hi = (lo + in_flight).min(tasks.len());
        let solved = crate::parallel::map_tasks(lo..hi, |ti| solve_batch(&solver, &src, &mh, tasks[ti]));
        for (chunk, columns) in tasks[lo..hi].iter().zip(solved) {
            for (&b, column) in chunk.iter().zip(columns?) {
                for (k, x) in column {
                    acc[k as usize].push((b, x));
                }
            }
        }
        let done: usize = tasks[..hi].iter().map(|c| c.len()).sum();
        pr.tick(0.5 + 0.5 * done as f32 / bones.len() as f32, "heat: solving")?;
    }
    for (k, &w) in verts.iter().enumerate() {
        out[w] = std::mem::take(&mut acc[k]);
    }
    Ok(())
}
