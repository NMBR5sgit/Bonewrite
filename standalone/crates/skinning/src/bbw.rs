//! Bounded biharmonic weights, surface variant (after Jacobson, Baran,
//! Popović & Sorkine, "Bounded Biharmonic Weights for Real-Time
//! Deformation", 2011).
//!
//! For each bone `b`: minimise `wᵀ Q w` with `Q = L M⁻¹ L` (bi-Laplacian),
//! `w = 1` on `b`'s handle vertices, `w = 0` on every other bone's handles,
//! and `0 ≤ w ≤ 1` elsewhere. The bound constraints are solved with a
//! primal active-set method: solve the equality-constrained problem, clamp
//! violators to their bound, release bound vertices whose multiplier has
//! the wrong sign, repeat. Weights are normalised per vertex afterwards
//! (the paper's separate-solve variant). Non-convergence within
//! `bbw_max_iterations` is reported, and the last iterate is clamped.
//!
//! Handles: vertices whose nearest bone is `b`, whose closest point lies in
//! the middle 70 % of the bone, that are clearly nearer to `b` than to any
//! other bone (×1.25), and that are within 1.5× the nearest such distance.
//! Joints are left free so weights blend there. A bone with no such vertex
//! uses its single nearest vertex.

use crate::Note;
use crate::auto::{Ctx, Fail, Progress, Raw};
use crate::bones::seg_distance;
use crate::solve::{SpdSolver, mul};
use crate::spatial::closest_on_segment;
use crate::topology::{Rows, accumulate_rows, cotan_laplacian};
use bw_core::Category;

pub(crate) fn solve(ctx: &Ctx<'_>, out: &mut Raw, notes: &mut Vec<Note>, pr: &mut Progress<'_>) -> Result<(), Fail> {
    let topo = ctx.topo;
    let wn = topo.welded_len();
    pr.tick(0.0, "BBW: bi-Laplacian")?;
    let (lap, mass) = cotan_laplacian(topo);
    let verts: Vec<usize> = (0..wn).filter(|&w| ctx.active[w]).collect();
    if verts.iter().any(|&w| topo.neighbours(w as u32).is_empty() || mass[w] <= 0.0) {
        return Err(Fail::Failed("isolated vertices".into()));
    }
    let n = verts.len();
    let mut index = vec![u32::MAX; wn];
    for (k, &w) in verts.iter().enumerate() {
        index[w] = k as u32;
    }
    let avg_mass = verts.iter().map(|&w| mass[w]).sum::<f64>() / n.max(1) as f64;
    // Q = L M⁻¹ L, restricted to the active vertices (whole islands).
    let mut entries: Vec<(u32, u32, f64)> = Vec::new();
    for (i, &w) in verts.iter().enumerate() {
        let (ls, le) = lap.row_range(w);
        for m in ls..le {
            let (k, lik) = (lap.cols[m], lap.vals[m]);
            let mk = mass[k as usize].max(avg_mass * 1e-9);
            let (ks, ke) = lap.row_range(k as usize);
            for p in ks..ke {
                let (j, lkj) = (lap.cols[p], lap.vals[p]);
                let jj = index[j as usize];
                if jj != u32::MAX {
                    entries.push((i as u32, jj, lik * lkj / mk));
                }
            }
        }
    }
    let q = accumulate_rows(n, entries);

    // Nearest / second-nearest bone per vertex.
    pr.tick(0.1, "BBW: handles")?;
    let segs = &ctx.segs;
    let mut near: Vec<(usize, f64, f64, f64)> = Vec::with_capacity(n); // (seg, d1, d2, t)
    for &w in &verts {
        let p = topo.positions[w];
        let (mut b1, mut d1, mut d2) = (0usize, f64::INFINITY, f64::INFINITY);
        for (k, s) in segs.iter().enumerate() {
            let d = seg_distance(p, s);
            if d < d1 {
                d2 = d1;
                d1 = d;
                b1 = k;
            } else if d < d2 {
                d2 = d;
            }
        }
        let (_, t) = closest_on_segment(p, segs[b1].head, segs[b1].tail);
        near.push((b1, d1, d2, t));
    }
    let mut handle: Vec<Option<usize>> = vec![None; n];
    let mut no_handle = Vec::new();
    for (bk, s) in segs.iter().enumerate() {
        let ok = |k: usize| {
            let (b, d1, d2, t) = near[k];
            b == bk && (0.15..=0.85).contains(&t) && d2 >= 1.25 * d1
        };
        let dmin = (0..n).filter(|&k| ok(k)).map(|k| near[k].1).fold(f64::INFINITY, f64::min);
        let mut any = false;
        if dmin.is_finite() {
            for k in 0..n {
                if ok(k) && near[k].1 <= 1.5 * dmin + 1e-12 {
                    handle[k] = Some(bk);
                    any = true;
                }
            }
        }
        if !any {
            // Single nearest free vertex.
            let pick = (0..n).filter(|&k| handle[k].is_none()).min_by(|&a, &b| seg_distance(topo.positions[verts[a]], s).total_cmp(&seg_distance(topo.positions[verts[b]], s)).then(a.cmp(&b)));
            match pick {
                Some(k) => handle[k] = Some(bk),
                None => no_handle.push(s.index),
            }
        }
    }
    // Every island needs a constrained vertex or Q_FF is singular.
    let mut island_ok = vec![false; topo.island_count];
    for (k, &w) in verts.iter().enumerate() {
        if handle[k].is_some() {
            island_ok[topo.island[w] as usize] = true;
        }
    }
    if verts.iter().any(|&w| !island_ok[topo.island[w] as usize]) {
        return Err(Fail::Failed("an island has no bone handle".into()));
    }
    if !no_handle.is_empty() {
        notes.push(Note::new(Category::Warning, "BBW_BONE_NO_HANDLE", format!("{} bone(s) got no handle vertex and receive no weight", no_handle.len())));
    }

    let max_it = ctx.settings.bbw_max_iterations.max(1);
    let mut weights: Vec<Vec<f64>> = Vec::with_capacity(segs.len());
    let mut unconverged = 0usize;
    for (bk, _) in segs.iter().enumerate() {
        // Fixed values: handles (1 for this bone, 0 for others), then bounds.
        let mut fixed: Vec<Option<f64>> = handle.iter().map(|h| h.map(|b| if b == bk { 1.0 } else { 0.0 })).collect();
        let is_handle: Vec<bool> = handle.iter().map(Option::is_some).collect();
        let mut x = vec![0.0f64; n];
        let mut converged = false;
        for _ in 0..max_it {
            let free: Vec<usize> = (0..n).filter(|&k| fixed[k].is_none()).collect();
            let mut fidx = vec![u32::MAX; n];
            for (i, &k) in free.iter().enumerate() {
                fidx[k] = i as u32;
            }
            for k in 0..n {
                if let Some(v) = fixed[k] {
                    x[k] = v;
                }
            }
            if !free.is_empty() {
                let mut rows = Rows { indptr: vec![0u32; free.len() + 1], cols: Vec::new(), vals: Vec::new() };
                let mut rhs = Vec::with_capacity(free.len());
                for (i, &k) in free.iter().enumerate() {
                    let (s, e) = q.row_range(k);
                    let mut acc = 0.0;
                    for m in s..e {
                        let (j, v) = (q.cols[m], q.vals[m]);
                        if fidx[j as usize] == u32::MAX {
                            acc += v * x[j as usize];
                        } else {
                            rows.cols.push(fidx[j as usize]);
                            rows.vals.push(v);
                        }
                    }
                    rhs.push(-acc);
                    rows.indptr[i + 1] = rows.cols.len() as u32;
                }
                let solver = SpdSolver::new(&rows).map_err(Fail::Failed)?;
                let mut cols = vec![rhs];
                solver.solve_columns(&mut cols);
                for (i, &k) in free.iter().enumerate() {
                    x[k] = cols[0][i];
                }
            }
            if x.iter().any(|v| !v.is_finite()) {
                return Err(Fail::Failed("non-finite BBW solution".into()));
            }
            // Clamp violators; release bound vertices with the wrong multiplier.
            let grad = mul(&q, &x);
            let mut changed = false;
            for k in 0..n {
                if is_handle[k] {
                    continue;
                }
                match fixed[k] {
                    None if x[k] < -1e-9 => {
                        fixed[k] = Some(0.0);
                        changed = true;
                    }
                    None if x[k] > 1.0 + 1e-9 => {
                        fixed[k] = Some(1.0);
                        changed = true;
                    }
                    Some(v) if v == 0.0 && grad[k] < -1e-10 => {
                        fixed[k] = None;
                        changed = true;
                    }
                    Some(v) if v == 1.0 && grad[k] > 1e-10 => {
                        fixed[k] = None;
                        changed = true;
                    }
                    _ => {}
                }
            }
            if !changed {
                converged = true;
                break;
            }
        }
        if !converged {
            unconverged += 1;
        }
        weights.push(x.iter().map(|v| v.clamp(0.0, 1.0)).collect());
        pr.tick(0.15 + 0.85 * (bk + 1) as f32 / segs.len() as f32, "BBW: solving")?;
    }
    if unconverged > 0 {
        notes.push(Note::new(Category::Approximated, "BBW_NOT_CONVERGED", format!("{unconverged} bone(s) did not converge in {max_it} active-set iterations; bounds clamped")));
    }
    for (k, &w) in verts.iter().enumerate() {
        let list: Vec<(u32, f64)> = segs.iter().enumerate().filter(|&(bk, _)| weights[bk][k] > 1e-9).map(|(bk, s)| (s.index, weights[bk][k])).collect();
        let sum: f64 = list.iter().map(|x| x.1).sum();
        out[w] = if sum > 0.0 { list.into_iter().map(|(b, v)| (b, v / sum)).collect() } else { Vec::new() };
    }
    Ok(())
}
