//! Deterministic spatial queries: a triangle BVH (segment occlusion for
//! heat-diffusion visibility, closest surface point for weight transfer)
//! and a k-d tree over points (nearest vertex for mirroring and smearing).

use bw_math::{Vec3, add, cross, dot, length, scale, sub};

const LEAF: usize = 4;

#[derive(Debug, Clone, Copy)]
struct Aabb {
    lo: Vec3,
    hi: Vec3,
}

impl Aabb {
    const EMPTY: Self = Self { lo: [f64::INFINITY; 3], hi: [f64::NEG_INFINITY; 3] };
    fn grow(&mut self, p: Vec3) {
        for ((lo, hi), v) in self.lo.iter_mut().zip(self.hi.iter_mut()).zip(p) {
            *lo = lo.min(v);
            *hi = hi.max(v);
        }
    }
    fn union(a: Self, b: Self) -> Self {
        let mut r = a;
        r.grow(b.lo);
        r.grow(b.hi);
        r
    }
    fn dist2(&self, p: Vec3) -> f64 {
        let mut d = 0.0;
        for ((lo, hi), x) in self.lo.iter().zip(&self.hi).zip(p) {
            let v = if x < *lo {
                lo - x
            } else if x > *hi {
                x - hi
            } else {
                0.0
            };
            d += v * v;
        }
        d
    }
    /// Slab test for the segment `o + t·d`, t ∈ [0, tmax].
    fn hits(&self, o: Vec3, inv: Vec3, tmax: f64) -> bool {
        let (mut t0, mut t1) = (0.0f64, tmax);
        for k in 0..3 {
            if !inv[k].is_finite() {
                // Segment parallel to this slab: inside it or never.
                if o[k] < self.lo[k] || o[k] > self.hi[k] {
                    return false;
                }
                continue;
            }
            let (a, b) = ((self.lo[k] - o[k]) * inv[k], (self.hi[k] - o[k]) * inv[k]);
            let (a, b) = if a <= b { (a, b) } else { (b, a) };
            t0 = t0.max(a);
            t1 = t1.min(b);
            if t0 > t1 {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone)]
struct Node {
    bb: Aabb,
    /// Leaf: `start..start+count` into `order`; inner: children `left`, `left+1`… stored by index.
    left: u32,
    right: u32,
    start: u32,
    count: u32,
}

/// Bounding volume hierarchy over triangles (median split, fixed leaf size).
#[derive(Debug, Clone)]
pub struct TriBvh {
    pub points: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
    order: Vec<u32>,
    nodes: Vec<Node>,
}

thread_local! {
    /// Reused traversal stack, one per thread: queries run once per vertex,
    /// so a fresh `vec![0]` per query is the dominant allocation cost at 1M
    /// triangles. Per-thread storage keeps `TriBvh` `Sync` (parallel
    /// visibility, ADR-0040); the stack is cleared per query, so it never
    /// influences a result.
    static STACK: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Closest point on a triangle and its barycentric coordinates (Ericson,
/// Real-Time Collision Detection §5.1.5).
pub fn closest_point_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [f64; 3]) {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (add(a, scale(ab, v)), [1.0 - v, v, 0.0]);
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (add(a, scale(ac, w)), [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (add(b, scale(sub(c, b), w)), [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    (add(a, add(scale(ab, v), scale(ac, w))), [1.0 - v - w, v, w])
}

/// Möller–Trumbore: parameter `t` of the hit on segment `o + t·d`.
pub fn segment_triangle(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f64> {
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-300 {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(o, a);
    let u = dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = dot(d, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    Some(dot(e2, q) * inv)
}

/// Closest point on segment `a..b` to `p`: `(point, t)`.
pub fn closest_on_segment(p: Vec3, a: Vec3, b: Vec3) -> (Vec3, f64) {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 > 1e-300 { (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
    (add(a, scale(ab, t)), t)
}

impl TriBvh {
    pub fn new(points: Vec<Vec3>, tris: Vec<[u32; 3]>) -> Self {
        let centroids: Vec<Vec3> = tris.iter().map(|t| scale(add(add(points[t[0] as usize], points[t[1] as usize]), points[t[2] as usize]), 1.0 / 3.0)).collect();
        let mut order: Vec<u32> = (0..tris.len() as u32).collect();
        let mut bvh = Self { points, tris, order: Vec::new(), nodes: Vec::new() };
        if !order.is_empty() {
            let n = order.len();
            bvh.build(&mut order, 0, n, &centroids);
        }
        bvh.order = order;
        bvh
    }

    fn tri_box(&self, t: u32) -> Aabb {
        let mut b = Aabb::EMPTY;
        for &i in &self.tris[t as usize] {
            b.grow(self.points[i as usize]);
        }
        b
    }

    fn build(&mut self, order: &mut [u32], start: usize, end: usize, cent: &[Vec3]) -> u32 {
        let mut bb = Aabb::EMPTY;
        let mut cb = Aabb::EMPTY;
        for &t in &order[start..end] {
            bb = Aabb::union(bb, self.tri_box(t));
            cb.grow(cent[t as usize]);
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(Node { bb, left: 0, right: 0, start: start as u32, count: (end - start) as u32 });
        if end - start <= LEAF {
            return id;
        }
        let ext = sub(cb.hi, cb.lo);
        let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] { 0 } else if ext[1] >= ext[2] { 1 } else { 2 };
        let mid = (start + end) / 2;
        // Full sort on (centroid, index): deterministic regardless of input order.
        order[start..end].sort_by(|&a, &b| cent[a as usize][axis].total_cmp(&cent[b as usize][axis]).then(a.cmp(&b)));
        let l = self.build(order, start, mid, cent);
        let r = self.build(order, mid, end, cent);
        let n = &mut self.nodes[id as usize];
        n.left = l;
        n.right = r;
        n.count = 0;
        id
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Does the open segment `a..b` cross a triangle? Triangles using any
    /// vertex in `skip` are ignored (the segment starts on the surface), and
    /// hits within `eps` (parameter) of either end do not count.
    pub fn segment_blocked(&self, a: Vec3, b: Vec3, skip: &[u32], eps: f64) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let Self { points, tris, order, nodes } = self;
        let d = sub(b, a);
        let inv = [1.0 / d[0], 1.0 / d[1], 1.0 / d[2]];
        STACK.with_borrow_mut(|stack| {
            stack.clear();
            stack.push(0);
            while let Some(i) = stack.pop() {
                let n = &nodes[i as usize];
                if !n.bb.hits(a, inv, 1.0) {
                    continue;
                }
                if n.count == 0 {
                    stack.push(n.right);
                    stack.push(n.left);
                    continue;
                }
                for &t in &order[n.start as usize..(n.start + n.count) as usize] {
                    let tri = tris[t as usize];
                    if tri.iter().any(|v| skip.contains(v)) {
                        continue;
                    }
                    let (p, q, r) = (points[tri[0] as usize], points[tri[1] as usize], points[tri[2] as usize]);
                    if let Some(s) = segment_triangle(a, d, p, q, r)
                        && s > eps
                        && s < 1.0 - eps
                    {
                        return true;
                    }
                }
            }
            false
        })
    }

    /// Closest surface point: `(triangle, point, barycentric, distance)`.
    /// Ties go to the lowest triangle index.
    pub fn closest(&self, p: Vec3) -> Option<(u32, Vec3, [f64; 3], f64)> {
        if self.nodes.is_empty() {
            return None;
        }
        let Self { points, tris, order, nodes } = self;
        let mut best: Option<(u32, Vec3, [f64; 3], f64)> = None;
        STACK.with_borrow_mut(|stack| {
            stack.clear();
            stack.push(0);
            while let Some(i) = stack.pop() {
                let n = &nodes[i as usize];
                let bound = best.map_or(f64::INFINITY, |b| b.3 * b.3);
                if n.bb.dist2(p) > bound {
                    continue;
                }
                if n.count == 0 {
                    let (l, r) = (n.left, n.right);
                    let (dl, dr) = (nodes[l as usize].bb.dist2(p), nodes[r as usize].bb.dist2(p));
                    // Visit the nearer child first (pushed last).
                    if dl <= dr {
                        stack.push(r);
                        stack.push(l);
                    } else {
                        stack.push(l);
                        stack.push(r);
                    }
                    continue;
                }
                for &t in &order[n.start as usize..(n.start + n.count) as usize] {
                    let tri = tris[t as usize];
                    let (a, b, c) = (points[tri[0] as usize], points[tri[1] as usize], points[tri[2] as usize]);
                    let (q, bary) = closest_point_triangle(p, a, b, c);
                    let d = length(sub(p, q));
                    if best.is_none_or(|bb| d < bb.3 || (d == bb.3 && t < bb.0)) {
                        best = Some((t, q, bary, d));
                    }
                }
            }
        });
        best
    }
}

/// k-d tree over points; nearest neighbour with lowest-index tie break.
#[derive(Debug, Clone)]
pub struct KdTree {
    points: Vec<Vec3>,
    /// Implicit balanced tree: `idx` is a permutation, node = median of range.
    idx: Vec<u32>,
    axes: Vec<u8>,
}

impl KdTree {
    pub fn new(points: Vec<Vec3>) -> Self {
        let mut idx: Vec<u32> = (0..points.len() as u32).collect();
        let mut axes = vec![0u8; points.len()];
        fn build(points: &[Vec3], idx: &mut [u32], axes: &mut [u8]) {
            if idx.len() <= 1 {
                if let Some(a) = axes.first_mut() {
                    *a = 0;
                }
                return;
            }
            let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
            for &i in idx.iter() {
                for k in 0..3 {
                    lo[k] = lo[k].min(points[i as usize][k]);
                    hi[k] = hi[k].max(points[i as usize][k]);
                }
            }
            let e = sub(hi, lo);
            let axis = if e[0] >= e[1] && e[0] >= e[2] { 0 } else if e[1] >= e[2] { 1 } else { 2 };
            idx.sort_by(|&a, &b| points[a as usize][axis].total_cmp(&points[b as usize][axis]).then(a.cmp(&b)));
            let m = idx.len() / 2;
            axes[m] = axis as u8;
            let (l, r) = idx.split_at_mut(m);
            let (al, ar) = axes.split_at_mut(m);
            build(points, l, al);
            build(points, &mut r[1..], &mut ar[1..]);
        }
        build(&points, &mut idx, &mut axes);
        Self { points, idx, axes }
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Nearest point: `(index, distance)`.
    pub fn nearest(&self, p: Vec3) -> Option<(u32, f64)> {
        let mut best: Option<(u32, f64)> = None;
        self.search(p, 0, self.idx.len(), &mut best);
        best.map(|(i, d2)| (i, d2.sqrt()))
    }

    fn search(&self, p: Vec3, lo: usize, hi: usize, best: &mut Option<(u32, f64)>) {
        if lo >= hi {
            return;
        }
        let m = lo + (hi - lo) / 2;
        let i = self.idx[m];
        let q = self.points[i as usize];
        let d = sub(p, q);
        let d2 = dot(d, d);
        if best.is_none_or(|(bi, bd)| d2 < bd || (d2 == bd && i < bi)) {
            *best = Some((i, d2));
        }
        if hi - lo == 1 {
            return;
        }
        let axis = self.axes[m] as usize;
        let diff = p[axis] - q[axis];
        let (near, far) = if diff <= 0.0 { ((lo, m), (m + 1, hi)) } else { ((m + 1, hi), (lo, m)) };
        self.search(p, near.0, near.1, best);
        // `<=` so equal-distance points with lower indices are still found.
        if best.is_none_or(|(_, bd)| diff * diff <= bd) {
            self.search(p, far.0, far.1, best);
        }
    }

    /// Indices within `r` of `p`, ascending.
    pub fn within(&self, p: Vec3, r: f64) -> Vec<u32> {
        let mut out = Vec::new();
        self.collect(p, r * r, 0, self.idx.len(), &mut out);
        out.sort_unstable();
        out
    }

    fn collect(&self, p: Vec3, r2: f64, lo: usize, hi: usize, out: &mut Vec<u32>) {
        if lo >= hi {
            return;
        }
        let m = lo + (hi - lo) / 2;
        let i = self.idx[m];
        let q = self.points[i as usize];
        let d = sub(p, q);
        if dot(d, d) <= r2 {
            out.push(i);
        }
        if hi - lo == 1 {
            return;
        }
        let axis = self.axes[m] as usize;
        let diff = p[axis] - q[axis];
        if diff <= 0.0 || diff * diff <= r2 {
            self.collect(p, r2, lo, m, out);
        }
        if diff >= 0.0 || diff * diff <= r2 {
            self.collect(p, r2, m + 1, hi, out);
        }
    }
}
