//! Polygon triangulation: ear clipping in the polygon's dominant plane,
//! with a fan fallback. Output triangles keep the input winding.

/// Polygons with more corners than this are fanned (ear clipping is cubic
/// in the worst case; this bounds it per polygon).
pub const MAX_EAR_CLIP: usize = 128;

/// How a polygon was triangulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Three corners: passed through.
    Triangle,
    EarClip,
    /// Fan from corner 0 (too many corners, degenerate or non-simple).
    Fan,
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Newell normal (twice the vector area) of a polygon.
pub fn newell(p: &[[f64; 3]]) -> [f64; 3] {
    let mut n = [0.0; 3];
    for (i, a) in p.iter().enumerate() {
        let b = p[(i + 1) % p.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

fn cross2(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn fan(n: usize, out: &mut Vec<[usize; 3]>) {
    for i in 1..n.saturating_sub(1) {
        out.push([0, i, i + 1]);
    }
}

/// Triangulate polygon `p` (corner positions in order); appends triangles of
/// corner indices to `out`.
pub fn triangulate(p: &[[f64; 3]], out: &mut Vec<[usize; 3]>) -> Method {
    let n = p.len();
    if n < 3 {
        return Method::Fan;
    }
    if n == 3 {
        out.push([0, 1, 2]);
        return Method::Triangle;
    }
    let nrm = newell(p);
    let mag = nrm.iter().map(|v| v.abs()).fold(0.0, f64::max);
    if n > MAX_EAR_CLIP || !mag.is_finite() || mag <= 0.0 {
        fan(n, out);
        return Method::Fan;
    }
    // Drop the dominant axis; with this cyclic choice the projected signed
    // area has the sign of nrm[axis].
    let axis = (0..3)
        .max_by(|&a, &b| nrm[a].abs().total_cmp(&nrm[b].abs()))
        .unwrap_or(2);
    let proj = |v: [f64; 3]| match axis {
        0 => [v[1], v[2]],
        1 => [v[2], v[0]],
        _ => [v[0], v[1]],
    };
    let sign = nrm[axis].signum();
    let q: Vec<[f64; 2]> = p.iter().map(|&v| proj(v)).collect();
    // Scale-relative tolerance for convexity.
    let extent = q
        .iter()
        .flatten()
        .map(|v| v.abs())
        .fold(0.0, f64::max)
        .max(1e-30);
    let eps = extent * extent * 1e-12;

    let start = out.len();
    let mut idx: Vec<usize> = (0..n).collect();
    while idx.len() > 3 {
        let m = idx.len();
        let mut clipped = false;
        for k in 0..m {
            let (a, b, c) = (idx[(k + m - 1) % m], idx[k], idx[(k + 1) % m]);
            let turn = cross2(q[a], q[b], q[c]) * sign;
            if turn <= eps {
                continue;
            }
            let inside = idx.iter().any(|&o| {
                if o == a || o == b || o == c || q[o] == q[a] || q[o] == q[b] || q[o] == q[c] {
                    return false;
                }
                let d0 = cross2(q[a], q[b], q[o]) * sign;
                let d1 = cross2(q[b], q[c], q[o]) * sign;
                let d2 = cross2(q[c], q[a], q[o]) * sign;
                d0 >= -eps && d1 >= -eps && d2 >= -eps
            });
            if inside {
                continue;
            }
            out.push([a, b, c]);
            idx.remove(k);
            clipped = true;
            break;
        }
        if !clipped {
            out.truncate(start);
            fan(n, out);
            return Method::Fan;
        }
    }
    out.push([idx[0], idx[1], idx[2]]);
    Method::EarClip
}

/// Twice the vector area of a triangle.
pub fn tri_cross(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let (u, v) = (sub(b, a), sub(c, a));
    [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area_z(p: &[[f64; 3]], tris: &[[usize; 3]]) -> (f64, bool) {
        let mut sum = 0.0;
        let mut all_pos = true;
        for t in tris {
            let z = tri_cross(p[t[0]], p[t[1]], p[t[2]])[2] / 2.0;
            all_pos &= z > 0.0;
            sum += z.abs();
        }
        (sum, all_pos)
    }

    #[test]
    fn concave_pentagon_is_ear_clipped_with_area_and_winding_kept() {
        // Concave at (2,1); a fan from corner 0 would flip a triangle.
        let p = [
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 4.0, 0.0],
            [2.0, 1.0, 0.0],
            [0.0, 4.0, 0.0],
        ];
        let mut fan_t = Vec::new();
        fan(5, &mut fan_t);
        assert!(!area_z(&p, &fan_t).1, "fixture must defeat a fan");
        let mut t = Vec::new();
        assert_eq!(triangulate(&p, &mut t), Method::EarClip);
        assert_eq!(t.len(), 3);
        let (a, ccw) = area_z(&p, &t);
        assert!((a - 10.0).abs() < 1e-12, "{a}");
        assert!(ccw, "winding kept: {t:?}");
    }

    #[test]
    fn clockwise_and_tilted_polygons_keep_their_winding() {
        // Clockwise square (normal -Z) in a tilted plane.
        let p: Vec<[f64; 3]> = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]]
            .iter()
            .map(|v| [v[0], v[1], 0.3 * v[0]])
            .collect();
        let mut t = Vec::new();
        triangulate(&p, &mut t);
        let poly_n = newell(&p);
        for tr in &t {
            let n = tri_cross(p[tr[0]], p[tr[1]], p[tr[2]]);
            assert!(n[0] * poly_n[0] + n[1] * poly_n[1] + n[2] * poly_n[2] > 0.0);
        }
    }

    #[test]
    fn degenerate_and_huge_polygons_fall_back_to_fan() {
        let line = [[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 0.0, 0.0]];
        let mut t = Vec::new();
        assert_eq!(triangulate(&line, &mut t), Method::Fan);
        assert_eq!(t.len(), 2);
        let n = MAX_EAR_CLIP + 1;
        let circle: Vec<[f64; 3]> = (0..n)
            .map(|i| {
                let a = i as f64 / n as f64 * std::f64::consts::TAU;
                [a.cos(), a.sin(), 0.0]
            })
            .collect();
        let mut t = Vec::new();
        assert_eq!(triangulate(&circle, &mut t), Method::Fan);
        assert_eq!(t.len(), n - 2);
    }
}
