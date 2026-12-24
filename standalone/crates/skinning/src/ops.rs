//! Weight cleanup and editing operations (spec §6.3.3). All are pure
//! functions over `Weights`, return what they changed, respect locked
//! bones, and are deterministic. Influence lists come out canonical:
//! sorted by bone index, no duplicates, finite weights > 0.

use crate::bones::{mirror_point, plane_side, rotate_about};
use crate::spatial::{KdTree, TriBvh};
use crate::topology::{Topology, to_f64};
use bw_ir::{Influence, SymmetrySettings};
use bw_math::Vec3;

/// Per-vertex influence lists (the IR representation).
pub type Weights = Vec<Vec<Influence>>;

/// Lock flags per bone index; missing entries are unlocked.
pub fn is_locked(locked: &[bool], bone: u32) -> bool {
    locked.get(bone as usize).copied().unwrap_or(false)
}

/// Sum duplicates, drop non-finite / ≤ 0 / out-of-range entries, sort by bone.
pub fn canonical(infl: &[Influence], bone_count: usize) -> Vec<Influence> {
    let mut out: Vec<Influence> = Vec::with_capacity(infl.len());
    let mut sorted: Vec<Influence> = infl.iter().copied().filter(|i| i.weight.is_finite() && i.weight > 0.0 && (i.bone_index as usize) < bone_count).collect();
    sorted.sort_by_key(|i| i.bone_index);
    for i in sorted {
        match out.last_mut() {
            Some(l) if l.bone_index == i.bone_index => l.weight += i.weight,
            _ => out.push(i),
        }
    }
    out
}

/// Weight of `bone` in a list (0 when absent).
pub fn weight_of(infl: &[Influence], bone: u32) -> f32 {
    infl.iter().filter(|i| i.bone_index == bone).map(|i| i.weight).sum()
}

/// Set `bone` to `w` (removing it at 0), keeping the list canonical.
pub fn set_weight(infl: &mut Vec<Influence>, bone: u32, w: f32) {
    infl.retain(|i| i.bone_index != bone);
    if w > 0.0 && w.is_finite() {
        let at = infl.partition_point(|i| i.bone_index < bone);
        infl.insert(at, Influence { bone_index: bone, weight: w });
    }
}

/// Normalise one list so it sums to 1. Locked weights are kept and the
/// unlocked ones share the remainder. Returns `false` when that is
/// impossible (no unlocked weight to scale, or locked weights already
/// exceed 1); the list is then scaled uniformly as a last resort, unless
/// everything is locked.
pub fn normalize_one(infl: &mut [Influence], locked: &[bool]) -> bool {
    let (mut ls, mut us) = (0.0f64, 0.0f64);
    for i in infl.iter() {
        if is_locked(locked, i.bone_index) { ls += i.weight as f64 } else { us += i.weight as f64 }
    }
    let total = ls + us;
    if total <= 0.0 {
        return false;
    }
    if ((total - 1.0).abs() as f32) <= f32::EPSILON * 4.0 {
        return true;
    }
    let remain = 1.0 - ls;
    if us > 0.0 && remain >= 0.0 {
        let f = remain / us;
        for i in infl.iter_mut().filter(|i| !is_locked(locked, i.bone_index)) {
            i.weight = (i.weight as f64 * f) as f32;
        }
        return true;
    }
    if us == 0.0 && ls > 0.0 && infl.iter().all(|i| is_locked(locked, i.bone_index)) && locked.iter().any(|x| *x) {
        return false;
    }
    for i in infl.iter_mut() {
        i.weight = (i.weight as f64 / total) as f32;
    }
    false
}

/// What an operation did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpStats {
    /// Vertices whose influences changed.
    pub changed: Vec<u32>,
    /// Vertices the operation could not fix (e.g. only locked weights).
    pub failed: Vec<u32>,
    /// Influences removed.
    pub removed: usize,
}

fn targets(n: usize, verts: Option<&[u32]>) -> Vec<u32> {
    match verts {
        Some(v) => {
            let mut v: Vec<u32> = v.iter().copied().filter(|&x| (x as usize) < n).collect();
            v.sort_unstable();
            v.dedup();
            v
        }
        None => (0..n as u32).collect(),
    }
}

/// Normalise selected (or all) vertices.
pub fn normalize(w: &mut Weights, verts: Option<&[u32]>, locked: &[bool], bone_count: usize) -> OpStats {
    let mut st = OpStats::default();
    for v in targets(w.len(), verts) {
        let before = w[v as usize].clone();
        let mut c = canonical(&before, bone_count);
        st.removed += before.len() - c.len();
        if c.is_empty() {
            continue;
        }
        if !normalize_one(&mut c, locked) {
            st.failed.push(v);
        }
        if c != before {
            w[v as usize] = c;
            st.changed.push(v);
        }
    }
    st
}

/// Keep the `max` strongest influences, locked bones first, then
/// renormalise (spec §6.3.3 influence limit). When the cut falls inside a
/// group of equal unlocked weights, the whole group goes, so the result
/// does not depend on bone order (a symmetrised vertex on the mirror plane
/// stays symmetric); only if that would leave nothing does the lower bone
/// index win.
pub fn limit(w: &mut Weights, max: usize, verts: Option<&[u32]>, locked: &[bool], bone_count: usize) -> OpStats {
    let mut st = OpStats::default();
    for v in targets(w.len(), verts) {
        let c = canonical(&w[v as usize], bone_count);
        if c.len() <= max {
            continue;
        }
        let mut order = c.clone();
        order.sort_by(|a, b| is_locked(locked, b.bone_index).cmp(&is_locked(locked, a.bone_index)).then(b.weight.total_cmp(&a.weight)).then(a.bone_index.cmp(&b.bone_index)));
        let boundary = order[max];
        order.truncate(max);
        if !is_locked(locked, boundary.bone_index) {
            let untied: Vec<Influence> = order.iter().copied().filter(|i| is_locked(locked, i.bone_index) || i.weight != boundary.weight).collect();
            if !untied.is_empty() {
                order = untied;
            }
        }
        order.sort_by_key(|i| i.bone_index);
        st.removed += c.len() - order.len();
        if !normalize_one(&mut order, locked) {
            st.failed.push(v);
        }
        w[v as usize] = order;
        st.changed.push(v);
    }
    st
}

/// Continuous influence limit for generated weights: keep the `max`
/// strongest and subtract the strongest dropped weight from each kept one
/// before renormalising. A hard top-`max` cut is discontinuous over the
/// surface: where two bones swap places for the last slot, neighbouring
/// vertices keep different bones at full weight and the skin creases along
/// that line when either bone moves. With the subtraction a kept weight that
/// ties with the first dropped one is 0, so weights stay continuous.
/// Lists with locked bones, and lists where the subtraction would leave
/// nothing (all candidates tied), fall back to [`limit`].
pub fn limit_continuous(w: &mut Weights, max: usize, verts: Option<&[u32]>, locked: &[bool], bone_count: usize) -> OpStats {
    let mut st = OpStats::default();
    let mut hard = Vec::new();
    for v in targets(w.len(), verts) {
        let c = canonical(&w[v as usize], bone_count);
        if c.len() <= max {
            continue;
        }
        if c.iter().any(|i| is_locked(locked, i.bone_index)) {
            hard.push(v);
            continue;
        }
        let mut order = c.clone();
        order.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.bone_index.cmp(&b.bone_index)));
        let cut = order[max].weight;
        order.truncate(max);
        let mut kept: Vec<Influence> = order.iter().map(|i| Influence { bone_index: i.bone_index, weight: i.weight - cut }).filter(|i| i.weight > 0.0).collect();
        if kept.is_empty() {
            hard.push(v);
            continue;
        }
        kept.sort_by_key(|i| i.bone_index);
        st.removed += c.len() - kept.len();
        if !normalize_one(&mut kept, locked) {
            st.failed.push(v);
        }
        w[v as usize] = kept;
        st.changed.push(v);
    }
    if !hard.is_empty() {
        let h = limit(w, max, Some(&hard), locked, bone_count);
        st.removed += h.removed;
        st.failed.extend(h.failed);
        st.changed.extend(h.changed);
        st.changed.sort_unstable();
    }
    st
}

/// Remove influences below `threshold` (never the last one of a vertex,
/// never locked ones), then renormalise.
pub fn prune(w: &mut Weights, threshold: f32, verts: Option<&[u32]>, locked: &[bool], bone_count: usize) -> OpStats {
    let mut st = OpStats::default();
    for v in targets(w.len(), verts) {
        let before = w[v as usize].clone();
        let mut c = canonical(&before, bone_count);
        let strongest = c.iter().map(|i| i.weight).fold(0.0f32, f32::max);
        c.retain(|i| i.weight >= threshold || is_locked(locked, i.bone_index) || i.weight == strongest);
        // Keep exactly one of equal strongest weights if all fell below.
        if c.len() > 1 && strongest < threshold {
            let keep = c.iter().filter(|i| i.weight == strongest).map(|i| i.bone_index).min();
            c.retain(|i| is_locked(locked, i.bone_index) || Some(i.bone_index) == keep);
        }
        if c.len() != before.len() || c != before {
            st.removed += before.len().saturating_sub(c.len());
            if !c.is_empty() && !normalize_one(&mut c, locked) {
                st.failed.push(v);
            }
            w[v as usize] = c;
            st.changed.push(v);
        }
    }
    st
}

/// Copy each welded group's representative weights to its seam duplicates
/// so split vertices never tear. Returns the vertices changed.
pub fn propagate_weld(w: &mut Weights, topo: &Topology) -> Vec<u32> {
    let mut changed = Vec::new();
    for v in 0..w.len().min(topo.weld.len()) {
        let r = topo.representative[topo.weld[v] as usize] as usize;
        if r != v && w[v] != w[r] {
            w[v] = w[r].clone();
            changed.push(v as u32);
        }
    }
    changed
}

/// Laplacian smoothing over welded adjacency: each pass moves every
/// selected vertex `factor` of the way to the average of its neighbours,
/// for all unlocked bones; locked weights are kept and the rest is
/// renormalised. Seam duplicates stay identical.
pub fn smooth(w: &mut Weights, topo: &Topology, verts: Option<&[u32]>, iterations: usize, factor: f32, locked: &[bool], bone_count: usize) -> OpStats {
    let n = w.len().min(topo.weld.len());
    let members = topo.members();
    let mut sel = vec![verts.is_none(); topo.welded_len()];
    if let Some(vs) = verts {
        for &v in vs {
            if let Some(&g) = topo.weld.get(v as usize) {
                sel[g as usize] = true;
            }
        }
    }
    // Work on welded vertices: dense per-bone rows would be too large, so
    // use canonical lists.
    let mut cur: Vec<Vec<Influence>> = (0..topo.welded_len()).map(|g| canonical(&w[topo.representative[g] as usize], bone_count)).collect();
    let f = factor.clamp(0.0, 1.0) as f64;
    for _ in 0..iterations {
        let mut next = cur.clone();
        for g in 0..cur.len() {
            if !sel[g] {
                continue;
            }
            let nb = topo.neighbours(g as u32);
            if nb.is_empty() {
                continue;
            }
            let mut acc: std::collections::BTreeMap<u32, f64> = std::collections::BTreeMap::new();
            for &o in nb {
                for i in &cur[o as usize] {
                    if !is_locked(locked, i.bone_index) {
                        *acc.entry(i.bone_index).or_insert(0.0) += i.weight as f64 / nb.len() as f64;
                    }
                }
            }
            let mut mine: std::collections::BTreeMap<u32, f64> = cur[g].iter().filter(|i| !is_locked(locked, i.bone_index)).map(|i| (i.bone_index, i.weight as f64)).collect();
            for b in acc.keys() {
                mine.entry(*b).or_insert(0.0);
            }
            let mut list: Vec<Influence> = cur[g].iter().copied().filter(|i| is_locked(locked, i.bone_index)).collect();
            for (b, m) in mine {
                let a = acc.get(&b).copied().unwrap_or(0.0);
                let v = m + f * (a - m);
                if v > 1e-7 {
                    list.push(Influence { bone_index: b, weight: v as f32 });
                }
            }
            list.sort_by_key(|i| i.bone_index);
            normalize_one(&mut list, locked);
            next[g] = list;
        }
        cur = next;
    }
    let mut st = OpStats::default();
    for (g, list) in cur.into_iter().enumerate() {
        if !sel[g] {
            continue;
        }
        for &v in &members[g] {
            if (v as usize) < n && w[v as usize] != list {
                w[v as usize] = list.clone();
                st.changed.push(v);
            }
        }
    }
    st.changed.sort_unstable();
    st
}

/// Which side of the plane is copied onto the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorDirection {
    /// Positive side (along the plane normal) → negative side.
    PositiveToNegative,
    NegativeToPositive,
}

/// Mirror weights across the symmetry plane. Every destination vertex takes
/// the influences of the source vertex nearest its reflection, with bones
/// swapped through `bone_map` (see [`crate::bones::mirror_bone_map`]).
/// Vertices on the plane (within `sym.tolerance`) are symmetrised: the
/// average of their own and their mirrored weights. Destination vertices
/// without a source within `max_distance`, or whose bones have no mirror,
/// are listed in `failed` and left unchanged. Locked destination bones are
/// kept.
pub fn mirror(w: &mut Weights, positions: &[[f32; 3]], sym: &SymmetrySettings, dir: MirrorDirection, bone_map: &[Option<u32>], max_distance: f64, locked: &[bool]) -> OpStats {
    let n = w.len().min(positions.len());
    let pts: Vec<Vec3> = positions[..n].iter().map(|p| to_f64(*p)).collect();
    let tol = sym.tolerance.max(0.0);
    let sign = if dir == MirrorDirection::PositiveToNegative { 1.0 } else { -1.0 };
    let src: Vec<u32> = (0..n as u32).filter(|&v| plane_side(sym, pts[v as usize]) * sign >= -tol).collect();
    let tree = KdTree::new(src.iter().map(|&v| pts[v as usize]).collect());
    let orig = w.clone();
    let mut st = OpStats::default();
    let map_list = |infl: &[Influence]| -> Option<Vec<Influence>> {
        let mut out = Vec::with_capacity(infl.len());
        for i in infl {
            out.push(Influence { bone_index: bone_map.get(i.bone_index as usize).copied().flatten()?, weight: i.weight });
        }
        Some(out)
    };
    for v in 0..n as u32 {
        let side = plane_side(sym, pts[v as usize]) * sign;
        let on_plane = side.abs() <= tol;
        if side > tol {
            continue; // source side
        }
        let m = mirror_point(sym, pts[v as usize]);
        let Some((k, d)) = tree.nearest(m) else {
            st.failed.push(v);
            continue;
        };
        if d > max_distance {
            st.failed.push(v);
            continue;
        }
        let s = src[k as usize];
        let Some(mapped) = map_list(&orig[s as usize]) else {
            st.failed.push(v);
            continue;
        };
        let bc = bone_map.len();
        let mut new = if on_plane {
            let mut both = orig[v as usize].clone();
            both.extend(mapped.iter().copied());
            let mut c = canonical(&both, bc);
            for i in c.iter_mut() {
                i.weight *= 0.5;
            }
            c
        } else {
            canonical(&mapped, bc)
        };
        // Locked destination bones keep their weights.
        if locked.iter().any(|x| *x) {
            new.retain(|i| !is_locked(locked, i.bone_index));
            new.extend(orig[v as usize].iter().copied().filter(|i| is_locked(locked, i.bone_index)));
            new = canonical(&new, bc);
            normalize_one(&mut new, locked);
        }
        if new != orig[v as usize] {
            w[v as usize] = new;
            st.changed.push(v);
        }
    }
    st
}

/// Radial mirror: copy the weights of the source sector onto `count - 1`
/// rotated copies around `axis` through `center`. `bone_maps[k]` maps a
/// source bone to its copy `k + 1` steps around (see
/// [`crate::bones::radial_bone_map`], composed per step). A vertex is in
/// the source sector when its angle about the axis, measured from
/// `reference` (a direction perpendicular to the axis), is within
/// `[-step/2, step/2)`.
#[allow(clippy::too_many_arguments)]
pub fn radial(w: &mut Weights, positions: &[[f32; 3]], axis: Vec3, center: Vec3, reference: Vec3, count: usize, bone_maps: &[Vec<Option<u32>>], max_distance: f64) -> OpStats {
    let mut st = OpStats::default();
    if count < 2 || bone_maps.len() + 1 < count {
        return st;
    }
    let n = w.len().min(positions.len());
    let pts: Vec<Vec3> = positions[..n].iter().map(|p| to_f64(*p)).collect();
    let a = bw_math::normalize(axis).unwrap_or([0.0, 1.0, 0.0]);
    let r0 = bw_math::normalize(bw_math::sub(reference, bw_math::scale(a, bw_math::dot(reference, a)))).unwrap_or_else(|| bw_math::normalize(bw_math::cross(a, [1.0, 0.0, 0.0])).unwrap_or([0.0, 0.0, 1.0]));
    let r1 = bw_math::cross(a, r0);
    let step = std::f64::consts::TAU / count as f64;
    let sector = |p: Vec3| -> usize {
        let d = bw_math::sub(p, center);
        let ang = bw_math::dot(d, r1).atan2(bw_math::dot(d, r0));
        (((ang + step * 0.5).rem_euclid(std::f64::consts::TAU)) / step).floor() as usize % count
    };
    let src: Vec<u32> = (0..n as u32).filter(|&v| sector(pts[v as usize]) == 0).collect();
    let tree = KdTree::new(src.iter().map(|&v| pts[v as usize]).collect());
    let orig = w.clone();
    for v in 0..n as u32 {
        let k = sector(pts[v as usize]);
        if k == 0 {
            continue;
        }
        // On the axis every sector meets: the vertex keeps its weights.
        let rel = bw_math::sub(pts[v as usize], center);
        if bw_math::length(bw_math::sub(rel, bw_math::scale(a, bw_math::dot(rel, a)))) <= max_distance {
            continue;
        }
        // Rotate back k steps into the source sector. Rotation about `a`
        // by +angle takes r0 towards r1, so sector k lies at +k·step.
        let back = rotate_about(pts[v as usize], a, center, -(k as f64) * step);
        let Some((i, d)) = tree.nearest(back) else {
            st.failed.push(v);
            continue;
        };
        if d > max_distance {
            st.failed.push(v);
            continue;
        }
        let map = &bone_maps[k - 1];
        let mapped: Option<Vec<Influence>> = orig[src[i as usize] as usize].iter().map(|x| map.get(x.bone_index as usize).copied().flatten().map(|b| Influence { bone_index: b, weight: x.weight })).collect();
        let Some(mapped) = mapped else {
            st.failed.push(v);
            continue;
        };
        let new = canonical(&mapped, map.len());
        if new != orig[v as usize] {
            w[v as usize] = new;
            st.changed.push(v);
        }
    }
    st
}

/// Weight transfer (spec §6.3.2/§6.3.3): every destination vertex takes the
/// barycentric blend of the influences at the closest point of the source
/// surface (nearest vertex when the source has no triangles). Source bones
/// are remapped through `bone_map` (source index → destination index);
/// unmapped influences are dropped and counted. Vertices farther than
/// `max_distance` from the source are left unchanged and listed as failed.
pub struct TransferSource<'a> {
    pub positions: &'a [[f32; 3]],
    pub indices: &'a [u32],
    pub weights: &'a [Vec<Influence>],
}

pub fn transfer(src: &TransferSource<'_>, bone_map: &[Option<u32>], dst_positions: &[[f32; 3]], dst: &mut Weights, verts: Option<&[u32]>, max_distance: f64, dst_bone_count: usize) -> OpStats {
    let mut st = OpStats::default();
    let sp: Vec<Vec3> = src.positions.iter().map(|p| to_f64(*p)).collect();
    let n = sp.len();
    let tris: Vec<[u32; 3]> = src.indices.as_chunks::<3>().0.iter().filter(|t| t.iter().all(|&i| (i as usize) < n)).copied().collect();
    let bvh = TriBvh::new(sp.clone(), tris);
    let tree = KdTree::new(sp);
    let map = |i: &Influence, f: f64, acc: &mut Vec<Influence>, dropped: &mut usize| match bone_map.get(i.bone_index as usize).copied().flatten() {
        Some(b) => acc.push(Influence { bone_index: b, weight: (i.weight as f64 * f) as f32 }),
        None => *dropped += 1,
    };
    for v in targets(dst.len().min(dst_positions.len()), verts) {
        let p = to_f64(dst_positions[v as usize]);
        let mut acc = Vec::new();
        let mut dropped = 0;
        let hit = if bvh.is_empty() {
            tree.nearest(p).map(|(i, d)| (vec![(i, 1.0)], d))
        } else {
            bvh.closest(p).map(|(t, _, bary, d)| (bvh.tris[t as usize].iter().zip(bary).map(|(&i, b)| (i, b)).collect(), d))
        };
        let Some((corners, d)) = hit else {
            st.failed.push(v);
            continue;
        };
        if d > max_distance {
            st.failed.push(v);
            continue;
        }
        for (i, f) in corners {
            if f <= 0.0 {
                continue;
            }
            for infl in src.weights.get(i as usize).map_or(&[][..], Vec::as_slice) {
                map(infl, f, &mut acc, &mut dropped);
            }
        }
        st.removed += dropped;
        let mut c = canonical(&acc, dst_bone_count);
        if c.is_empty() {
            st.failed.push(v);
            continue;
        }
        normalize_one(&mut c, &[]);
        if c != dst[v as usize] {
            dst[v as usize] = c;
            st.changed.push(v);
        }
    }
    st
}

/// Bone map by name between two skeletons (transfer between rigs).
pub fn name_bone_map(src: &bw_ir::IrSkeleton, dst: &bw_ir::IrSkeleton) -> Vec<Option<u32>> {
    src.bones.iter().map(|b| dst.bones.iter().position(|d| d.name == b.name).map(|i| i as u32)).collect()
}

/// Paste one influence list onto vertices (spec §6.3.3 copy/paste).
pub fn paste(w: &mut Weights, verts: &[u32], infl: &[Influence], bone_count: usize) -> OpStats {
    let c = canonical(infl, bone_count);
    let mut st = OpStats::default();
    for v in targets(w.len(), Some(verts)) {
        if w[v as usize] != c {
            w[v as usize] = c.clone();
            st.changed.push(v);
        }
    }
    st
}

/// Influences changed between two weight sets, as `(vertex, new list)`
/// pairs ready for `Cmd::SetInfluences`.
pub fn diff(before: &[Vec<Influence>], after: &[Vec<Influence>]) -> Vec<(u32, Vec<Influence>)> {
    after.iter().enumerate().filter(|(v, a)| before.get(*v) != Some(*a)).map(|(v, a)| (v as u32, a.clone())).collect()
}
