//! Polygon and triangle sets → indexed triangle meshes.
//!
//! Every X3D surface geometry node reduces to a list of polygons whose
//! corners carry a coordinate index and, optionally, a normal, texture
//! coordinate and colour index ([`Corner`]): `IndexedFaceSet` (polygons
//! separated by `-1`, attribute index arrays aligned with `coordIndex` or
//! per face), the triangle / strip / fan / quad sets of the Rendering and
//! CADGeometry components, and `ElevationGrid`. [`build`] triangulates
//! (fans for convex polygons, ear clipping otherwise), flips the winding
//! when `ccw` is FALSE, generates missing normals with the crease-angle
//! rule (19775-1, 13.3.6 IndexedFaceSet / 11.2.3 rendering) and welds
//! corners with identical attributes. `src` keeps each output vertex's
//! coordinate index, which HAnim skin weights refer to.

use bw_math::{Vec3, add, cross, dot, length, normalize};
#[cfg(test)]
use bw_math::{scale, sub};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Corner {
    pub c: u32,
    pub n: Option<u32>,
    pub t: Option<u32>,
    pub k: Option<u32>,
}

impl Corner {
    pub fn at(c: u32) -> Self {
        Self { c, n: None, t: None, k: None }
    }
}

pub(crate) type Poly = Vec<Corner>;

/// Attribute arrays and options for [`build`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Input<'a> {
    pub points: &'a [Vec3],
    pub normals: Option<&'a [Vec3]>,
    pub texcoords: Option<&'a [[f64; 2]]>,
    pub colors: Option<&'a [[f64; 4]]>,
    pub ccw: bool,
    pub convex: bool,
    /// Radians; normals are averaged across faces meeting at a smaller
    /// angle. Only used when `normals` is `None`.
    pub crease: f64,
    /// Without texture coordinates, generate the default bounding-box
    /// mapping (13.3.6: S along the longest extent, T along the second).
    pub default_uv: bool,
}

/// One mesh: positions, normals, optional UVs (X3D `s t`, bottom-left
/// origin) and RGBA colours, triangle indices and the source coordinate
/// index of each vertex.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Geo {
    pub pos: Vec<Vec3>,
    pub nrm: Vec<Vec3>,
    pub uv: Option<Vec<[f64; 2]>>,
    pub col: Option<Vec<[f64; 4]>>,
    pub idx: Vec<u32>,
    pub src: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    /// Polygons dropped for an index outside its array.
    pub bad_index: usize,
    /// Polygons with fewer than three corners, or zero area.
    pub degenerate: usize,
    /// Non-convex polygons ear clipping could not resolve (fanned).
    pub fanned: usize,
}

/// Newell normal (area-weighted, not normalised) of a polygon.
fn newell(p: &[Vec3]) -> Vec3 {
    let mut n = [0.0; 3];
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

/// Ear clipping in the polygon's dominant plane. `None` when no ear is
/// found (self-intersecting or degenerate input).
fn ear_clip(p: &[Vec3], n: Vec3) -> Option<Vec<[usize; 3]>> {
    let ax = (0..3).max_by(|&a, &b| n[a].abs().total_cmp(&n[b].abs())).unwrap_or(2);
    let (u, v) = match ax {
        0 => (1, 2),
        1 => (2, 0),
        _ => (0, 1),
    };
    let sign = if n[ax] >= 0.0 { 1.0 } else { -1.0 };
    let q: Vec<[f64; 2]> = p.iter().map(|x| [x[u], x[v]]).collect();
    let area = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])) * sign;
    let inside = |pt: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]| area(a, b, pt) >= 0.0 && area(b, c, pt) >= 0.0 && area(c, a, pt) >= 0.0;
    let mut rest: Vec<usize> = (0..p.len()).collect();
    let mut out = Vec::with_capacity(p.len().saturating_sub(2));
    while rest.len() > 3 {
        let m = rest.len();
        let mut found = None;
        for i in 0..m {
            let (a, b, c) = (rest[(i + m - 1) % m], rest[i], rest[(i + 1) % m]);
            if area(q[a], q[b], q[c]) <= 0.0 {
                continue;
            }
            let blocked = rest.iter().any(|&o| o != a && o != b && o != c && q[o] != q[a] && q[o] != q[b] && q[o] != q[c] && inside(q[o], q[a], q[b], q[c]));
            if !blocked {
                found = Some(i);
                break;
            }
        }
        let i = found?;
        let m = rest.len();
        out.push([rest[(i + m - 1) % m], rest[i], rest[(i + 1) % m]]);
        rest.remove(i);
    }
    out.push([rest[0], rest[1], rest[2]]);
    Some(out)
}

/// Triangulate, generate normals and weld. Polygons with an index outside
/// its array are dropped and counted.
pub(crate) fn build(inp: &Input<'_>, polys: &[Poly]) -> (Geo, Stats) {
    let mut st = Stats::default();
    let np = inp.points.len();
    let ok = |c: &Corner| {
        (c.c as usize) < np
            && c.n.is_none_or(|n| inp.normals.is_some_and(|a| (n as usize) < a.len()))
            && c.t.is_none_or(|t| inp.texcoords.is_some_and(|a| (t as usize) < a.len()))
            && c.k.is_none_or(|k| inp.colors.is_some_and(|a| (k as usize) < a.len()))
    };
    // Valid polygons with the front-face winding counter-clockwise.
    let mut faces: Vec<Poly> = Vec::with_capacity(polys.len());
    for p in polys {
        if !p.iter().all(ok) {
            st.bad_index += 1;
            continue;
        }
        if p.len() < 3 {
            st.degenerate += 1;
            continue;
        }
        let mut f = p.clone();
        if !inp.ccw {
            f.reverse();
        }
        faces.push(f);
    }
    let face_n: Vec<Vec3> = faces.iter().map(|f| newell(&f.iter().map(|c| inp.points[c.c as usize]).collect::<Vec<_>>())).collect();
    let unit = |v: Vec3| normalize(v).unwrap_or([0.0, 1.0, 0.0]);
    // Faces around each coordinate, for generated smooth normals.
    let mut around: HashMap<u32, Vec<usize>> = HashMap::new();
    if inp.normals.is_none() && inp.crease > 0.0 {
        for (fi, f) in faces.iter().enumerate() {
            for c in f {
                let v = around.entry(c.c).or_default();
                if v.last() != Some(&fi) && !v.contains(&fi) {
                    v.push(fi);
                }
            }
        }
    }
    let cos_crease = inp.crease.min(std::f64::consts::PI).cos() - 1e-9;
    let mut g = Geo::default();
    let want_uv = inp.texcoords.is_some() || inp.default_uv;
    let mut uv = Vec::new();
    let mut col = Vec::new();
    let mut weld: HashMap<(u32, [u64; 3], u32, u32), u32> = HashMap::new();
    for (fi, f) in faces.iter().enumerate() {
        let fpos: Vec<Vec3> = f.iter().map(|c| inp.points[c.c as usize]).collect();
        let nf = face_n[fi];
        if length(nf) <= 1e-30 {
            st.degenerate += 1;
            continue;
        }
        let tris = if f.len() == 3 {
            vec![[0, 1, 2]]
        } else if inp.convex {
            (1..f.len() - 1).map(|i| [0, i, i + 1]).collect()
        } else {
            match ear_clip(&fpos, nf) {
                Some(t) => t,
                None => {
                    st.fanned += 1;
                    (1..f.len() - 1).map(|i| [0, i, i + 1]).collect()
                }
            }
        };
        let un = unit(nf);
        let mut vid = Vec::with_capacity(f.len());
        for c in f {
            let n = match (c.n, inp.normals) {
                (Some(i), Some(a)) => a[i as usize],
                _ if inp.crease > 0.0 => {
                    let mut s = [0.0; 3];
                    for &o in around.get(&c.c).map_or(&[][..], Vec::as_slice) {
                        if o == fi || dot(un, unit(face_n[o])) >= cos_crease {
                            s = add(s, face_n[o]);
                        }
                    }
                    unit(s)
                }
                _ => un,
            };
            let key = (c.c, n.map(f64::to_bits), c.t.unwrap_or(u32::MAX), c.k.unwrap_or(u32::MAX));
            let id = *weld.entry(key).or_insert_with(|| {
                g.pos.push(inp.points[c.c as usize]);
                g.nrm.push(n);
                g.src.push(c.c);
                if let (Some(t), Some(a)) = (c.t, inp.texcoords) {
                    uv.push(a[t as usize]);
                } else if want_uv {
                    uv.push([f64::NAN; 2]);
                }
                if let (Some(k), Some(a)) = (c.k, inp.colors) {
                    col.push(a[k as usize]);
                } else if inp.colors.is_some() {
                    col.push([1.0; 4]);
                }
                (g.pos.len() - 1) as u32
            });
            vid.push(id);
        }
        for t in tris {
            g.idx.extend([vid[t[0]], vid[t[1]], vid[t[2]]]);
        }
    }
    if want_uv {
        if uv.iter().any(|t| t[0].is_nan()) {
            let bb = bbox_uv(&g.pos);
            for (i, t) in uv.iter_mut().enumerate() {
                if t[0].is_nan() {
                    *t = bb(g.pos[i]);
                }
            }
        }
        g.uv = Some(uv);
    }
    if inp.colors.is_some() {
        g.col = Some(col);
    }
    (g, st)
}

/// The default texture mapping of IndexedFaceSet (13.3.6): S runs 0..1
/// along the longest bounding-box extent, T along the second longest,
/// scaled by the same factor (so 0..ratio).
fn bbox_uv(pos: &[Vec3]) -> impl Fn(Vec3) -> [f64; 2] {
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in pos {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    // Ties prefer X over Y over Z (the specification leaves them open).
    let mut order = [0usize, 1, 2];
    order.sort_by(|&a, &b| size[b].total_cmp(&size[a]));
    let (s, t) = (order[0], order[1]);
    let d = if size[s] > 0.0 { size[s] } else { 1.0 };
    move |p: Vec3| [(p[s] - lo[s]) / d, (p[t] - lo[t]) / d]
}

// --------------------------------------------------------- polygon lists

/// Index of an attribute: an explicit index array aligned with
/// `coordIndex` (when not empty) or the coordinate index itself.
fn aligned(index: &[i64], at: usize, coord: i64) -> Option<u32> {
    let v = if index.is_empty() { coord } else { *index.get(at)? };
    u32::try_from(v).ok()
}

/// Index of a per-face attribute: `index[face]` or the face number.
fn per_face(index: &[i64], face: usize) -> Option<u32> {
    if index.is_empty() { u32::try_from(face).ok() } else { index.get(face).and_then(|&v| u32::try_from(v).ok()) }
}

/// What the attribute arrays of a polygon list look like.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Attrs {
    pub normals: bool,
    pub texcoords: bool,
    pub colors: bool,
    pub normal_per_vertex: bool,
    pub color_per_vertex: bool,
}

/// An attribute index that is missing (index array too short or negative)
/// becomes `u32::MAX`, which [`build`] rejects as out of range.
const MISSING: u32 = u32::MAX;

/// IndexedFaceSet polygons (13.3.6). Faces are separated by `-1`; an
/// empty face (two separators in a row) is skipped.
pub(crate) fn ifs_polys(coord: &[i64], normal: &[i64], tex: &[i64], color: &[i64], a: Attrs) -> Vec<Poly> {
    let mut out = Vec::new();
    let mut cur: Poly = Vec::new();
    let mut face = 0usize;
    let flush = |cur: &mut Poly, face: &mut usize, out: &mut Vec<Poly>| {
        if !cur.is_empty() {
            if a.normals && !a.normal_per_vertex {
                let n = per_face(normal, *face).unwrap_or(MISSING);
                cur.iter_mut().for_each(|c| c.n = Some(n));
            }
            if a.colors && !a.color_per_vertex {
                let k = per_face(color, *face).unwrap_or(MISSING);
                cur.iter_mut().for_each(|c| c.k = Some(k));
            }
            out.push(std::mem::take(cur));
            *face += 1;
        }
    };
    for (at, &ci) in coord.iter().enumerate() {
        if ci < 0 {
            flush(&mut cur, &mut face, &mut out);
            continue;
        }
        let mut c = Corner::at(u32::try_from(ci).unwrap_or(MISSING));
        if a.normals && a.normal_per_vertex {
            c.n = Some(aligned(normal, at, ci).unwrap_or(MISSING));
        }
        if a.texcoords {
            c.t = Some(aligned(tex, at, ci).unwrap_or(MISSING));
        }
        if a.colors && a.color_per_vertex {
            c.k = Some(aligned(color, at, ci).unwrap_or(MISSING));
        }
        cur.push(c);
    }
    flush(&mut cur, &mut face, &mut out);
    out
}

/// The triangle / quad sets: every attribute uses the vertex index (or the
/// face number when not per vertex).
fn set_corner(i: u32, face: usize, a: Attrs) -> Corner {
    let f = u32::try_from(face).unwrap_or(MISSING);
    Corner {
        c: i,
        n: a.normals.then_some(if a.normal_per_vertex { i } else { f }),
        t: a.texcoords.then_some(i),
        k: a.colors.then_some(if a.color_per_vertex { i } else { f }),
    }
}

/// Polygons of `n` corners from a flat index list (IndexedTriangleSet,
/// IndexedQuadSet; TriangleSet / QuadSet with `0..count`). A trailing
/// partial polygon is returned as the second value.
pub(crate) fn chunk_polys(index: &[u32], n: usize, a: Attrs) -> (Vec<Poly>, usize) {
    let polys = index.chunks_exact(n).enumerate().map(|(f, ch)| ch.iter().map(|&i| set_corner(i, f, a)).collect()).collect();
    (polys, index.len() % n)
}

/// Triangles of strips or fans (each list one strip / fan). Strip
/// triangles alternate winding so all face the same way (11.4.x).
pub(crate) fn strip_fan_polys(lists: &[Vec<u32>], fan: bool, a: Attrs) -> (Vec<Poly>, usize) {
    let mut out = Vec::new();
    let mut short = 0;
    for s in lists {
        if s.len() < 3 {
            short += 1;
            continue;
        }
        for i in 2..s.len() {
            let tri = if fan {
                [s[0], s[i - 1], s[i]]
            } else if i % 2 == 0 {
                [s[i - 2], s[i - 1], s[i]]
            } else {
                [s[i - 1], s[i - 2], s[i]]
            };
            let f = out.len();
            out.push(tri.iter().map(|&v| set_corner(v, f, a)).collect());
        }
    }
    (out, short)
}

/// Split an index list at negative entries (IndexedTriangleStripSet /
/// IndexedTriangleFanSet).
pub(crate) fn split_lists(index: &[i64]) -> Vec<Vec<u32>> {
    let mut out = vec![];
    let mut cur = vec![];
    for &i in index {
        match u32::try_from(i) {
            Ok(v) => cur.push(v),
            Err(_) => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Consecutive lists of the given lengths over `0..` (TriangleStripSet
/// stripCount, TriangleFanSet fanCount). `Err` when the counts need more
/// vertices than `available`.
pub(crate) fn counted_lists(counts: &[i64], available: usize) -> Result<Vec<Vec<u32>>, String> {
    let mut out = vec![];
    let mut at = 0usize;
    for &c in counts {
        let c = usize::try_from(c).map_err(|_| format!("negative count {c}"))?;
        if at + c > available {
            return Err(format!("the counts need {} vertices, the coordinate node has {available}", at + c));
        }
        out.push((at as u32..(at + c) as u32).collect());
        at += c;
    }
    Ok(out)
}

/// ElevationGrid (13.3.4): points at `(i·xSpacing, height[i + j·xDim],
/// j·zSpacing)`, one quad per cell; vertex attributes use the grid index,
/// per-face ones the cell index. Default UVs are `(i/(xDim−1), j/(zDim−1))`.
pub(crate) fn elevation_grid(xd: usize, zd: usize, xs: f64, zs: f64, height: &[f64], a: Attrs) -> (Vec<Vec3>, Vec<[f64; 2]>, Vec<Poly>) {
    let mut pts = Vec::with_capacity(xd * zd);
    let mut uv = Vec::with_capacity(xd * zd);
    for j in 0..zd {
        for i in 0..xd {
            pts.push([i as f64 * xs, height.get(i + j * xd).copied().unwrap_or(0.0), j as f64 * zs]);
            uv.push([if xd > 1 { i as f64 / (xd - 1) as f64 } else { 0.0 }, if zd > 1 { j as f64 / (zd - 1) as f64 } else { 0.0 }]);
        }
    }
    let mut polys = Vec::new();
    for j in 0..zd.saturating_sub(1) {
        for i in 0..xd.saturating_sub(1) {
            let face = i + j * (xd - 1);
            let id = |i: usize, j: usize| (i + j * xd) as u32;
            // (i,j) (i,j+1) (i+1,j+1) (i+1,j): counter-clockwise seen from +Y.
            let poly = [id(i, j), id(i, j + 1), id(i + 1, j + 1), id(i + 1, j)];
            polys.push(
                poly.iter()
                    .map(|&v| {
                        let mut c = set_corner(v, face, a);
                        c.t = Some(v);
                        c
                    })
                    .collect(),
            );
        }
    }
    (pts, uv, polys)
}

/// Apply a TextureTransform (18.4.10): `Tc' = −C × S × R × C × T × Tc`,
/// rotation in radians.
pub(crate) fn texture_transform(uv: &mut [[f64; 2]], center: [f64; 2], rotation: f64, scale_: [f64; 2], translation: [f64; 2]) {
    let (s, c) = rotation.sin_cos();
    for t in uv {
        let p = [t[0] + translation[0] + center[0], t[1] + translation[1] + center[1]];
        let r = [c * p[0] - s * p[1], s * p[0] + c * p[1]];
        *t = [r[0] * scale_[0] - center[0], r[1] * scale_[1] - center[1]];
    }
}

/// Transform a mesh in place (positions by `m`, normals by its inverse
/// transpose); flips the winding when `m` mirrors.
pub(crate) fn transform(g: &mut Geo, m: &bw_math::Mat4) {
    let lin =
        |v: Vec3, k: &[f64; 16]| [k[0] * v[0] + k[4] * v[1] + k[8] * v[2], k[1] * v[0] + k[5] * v[1] + k[9] * v[2], k[2] * v[0] + k[6] * v[1] + k[10] * v[2]];
    let nm = bw_math::mat4_inverse(m).map(|i| {
        let mut t = [0.0; 16];
        for r in 0..4 {
            for c in 0..4 {
                t[c * 4 + r] = i[r * 4 + c];
            }
        }
        t
    });
    for p in &mut g.pos {
        *p = bw_math::mat4_transform_point(m, *p);
    }
    if let Some(nm) = nm {
        for n in &mut g.nrm {
            *n = normalize(lin(*n, &nm)).unwrap_or(*n);
        }
    }
    let det = dot(cross([m[0], m[1], m[2]], [m[4], m[5], m[6]]), [m[8], m[9], m[10]]);
    if det < 0.0 {
        for t in g.idx.as_chunks_mut::<3>().0 {
            t.swap(1, 2);
        }
    }
}

/// Total triangle area, used by tests.
#[cfg(test)]
pub(crate) fn area(g: &Geo) -> f64 {
    g.idx
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| length(cross(sub(g.pos[t[1] as usize], g.pos[t[0] as usize]), sub(g.pos[t[2] as usize], g.pos[t[0] as usize]))) * 0.5)
        .sum()
}

/// Mean of the triangle normals (winding) of a mesh, used by tests.
#[cfg(test)]
pub(crate) fn winding_normal(g: &Geo) -> Vec3 {
    let mut s = [0.0; 3];
    for t in g.idx.as_chunks::<3>().0 {
        s = add(s, cross(sub(g.pos[t[1] as usize], g.pos[t[0] as usize]), sub(g.pos[t[2] as usize], g.pos[t[0] as usize])));
    }
    scale(s, 1.0 / (g.idx.len() / 3).max(1) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inp(points: &[Vec3]) -> Input<'_> {
        Input { points, ccw: true, convex: true, ..Default::default() }
    }

    #[test]
    fn ifs_faces_flat_and_smooth() {
        // A unit cube's six quads.
        let p: Vec<Vec3> = (0..8).map(|i| [(i & 1) as f64, ((i >> 1) & 1) as f64, ((i >> 2) & 1) as f64]).collect();
        let ci = [0, 2, 3, 1, -1, 4, 5, 7, 6, -1, 0, 1, 5, 4, -1, 2, 6, 7, 3, -1, 0, 4, 6, 2, -1, 1, 3, 7, 5, -1];
        let polys = ifs_polys(&ci, &[], &[], &[], Attrs::default());
        assert_eq!(polys.len(), 6);
        let (g, st) = build(&inp(&p), &polys);
        assert_eq!(st, Stats::default());
        assert_eq!((g.pos.len(), g.idx.len()), (24, 36), "creaseAngle 0: flat, 4 vertices per face");
        assert!((area(&g) - 6.0).abs() < 1e-12);
        // Outward winding: the -Z face (0 2 3 1) has normal -Z.
        assert!(g.nrm[0][2] < -0.99);
        let mut smooth = inp(&p);
        smooth.crease = 3.2;
        let (g, _) = build(&smooth, &polys);
        assert_eq!(g.pos.len(), 8, "crease above 90 degrees: one normal per corner");
        let mut cw = inp(&p);
        cw.ccw = false;
        let (g2, _) = build(&cw, &polys);
        assert!(g2.nrm[0][2] > 0.99, "ccw FALSE flips the front side");
    }

    #[test]
    fn concave_polygon_and_bad_indices() {
        // An L shape (concave), counter-clockwise in XY.
        let p = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 2.0, 0.0]];
        let polys = ifs_polys(&[0, 1, 2, 3, 4, 5, -1, 0, 1, 9, -1, 0, 1, -1], &[], &[], &[], Attrs::default());
        let mut i = inp(&p);
        i.convex = false;
        let (g, st) = build(&i, &polys);
        assert_eq!((st.bad_index, st.degenerate, st.fanned), (1, 1, 0));
        assert!((area(&g) - 3.0).abs() < 1e-12, "ear clipping keeps the L's area");
        assert!(winding_normal(&g)[2] > 0.0);
    }

    #[test]
    fn attribute_indices_per_vertex_and_per_face() {
        let p = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]];
        let tc = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let cols = [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]];
        let a = Attrs { texcoords: true, colors: true, color_per_vertex: false, ..Default::default() };
        let polys = ifs_polys(&[0, 1, 2, -1, 0, 2, 3, -1], &[], &[3, 2, 1, -1, 0, 0, 0, -1], &[1, 0], a);
        let mut i = inp(&p);
        i.texcoords = Some(&tc);
        i.colors = Some(&cols);
        let (g, st) = build(&i, &polys);
        assert_eq!(st, Stats::default());
        let uv = g.uv.unwrap();
        assert_eq!(uv[0], [0.0, 1.0], "texCoordIndex aligned with coordIndex");
        assert_eq!(g.col.as_ref().unwrap()[0], cols[1], "colorIndex per face");
        assert_eq!(g.col.unwrap()[g.idx[3] as usize], cols[0]);
    }

    #[test]
    fn strips_fans_grid_and_default_uv() {
        let lists = split_lists(&[0, 1, 2, 3, -1, 4, 5, -1]);
        assert_eq!(lists, vec![vec![0, 1, 2, 3], vec![4, 5]]);
        let (t, short) = strip_fan_polys(&lists, false, Attrs::default());
        assert_eq!((t.len(), short), (2, 1));
        assert_eq!(t[1].iter().map(|c| c.c).collect::<Vec<_>>(), vec![2, 1, 3], "odd strip triangles swap");
        let (f, _) = strip_fan_polys(&[vec![0, 1, 2, 3]], true, Attrs::default());
        assert_eq!(f[1].iter().map(|c| c.c).collect::<Vec<_>>(), vec![0, 2, 3]);
        assert_eq!(counted_lists(&[3, 4], 7).unwrap()[1], vec![3, 4, 5, 6]);
        assert!(counted_lists(&[3, 5], 7).is_err());
        let (pts, uv, polys) = elevation_grid(3, 2, 1.0, 2.0, &[0.0, 1.0, 0.0, 0.0, 1.0, 0.0], Attrs { texcoords: true, ..Default::default() });
        assert_eq!((pts.len(), polys.len()), (6, 2));
        let mut i = inp(&pts);
        i.texcoords = Some(&uv);
        let (g, _) = build(&i, &polys);
        assert!(winding_normal(&g)[1] > 0.0, "the grid's top is the front");
        // Without texture indices: the bounding-box default mapping.
        let (flat, _, mut cells) = elevation_grid(3, 2, 1.0, 2.0, &[0.0; 6], Attrs::default());
        cells.iter_mut().flatten().for_each(|c| c.t = None);
        let (g, _) = build(&Input { default_uv: true, ..inp(&flat) }, &cells);
        let uv = g.uv.unwrap();
        // The X and Z extents tie (2): S along X, T along Z.
        let far = g.pos.iter().position(|p| *p == [2.0, 0.0, 2.0]).unwrap();
        assert_eq!(uv[far], [1.0, 1.0]);
    }

    #[test]
    fn texture_transform_order() {
        let mut uv = [[1.0, 0.0]];
        texture_transform(&mut uv, [0.0, 0.0], std::f64::consts::FRAC_PI_2, [2.0, 2.0], [0.0, 0.0]);
        assert!((uv[0][0]).abs() < 1e-12 && (uv[0][1] - 2.0).abs() < 1e-12);
        let mut uv = [[0.0, 0.0]];
        texture_transform(&mut uv, [0.5, 0.5], 0.0, [1.0, 1.0], [0.25, 0.0]);
        assert!((uv[0][0] - 0.25).abs() < 1e-12);
    }
}
