//! The Geometry3D primitives (19775-1, 13.3), tessellated deterministically
//! about the Y axis with the specification's texture mapping.
//!
//! Box: each face upright as seen from outside; on the top face the top of
//! the texture points to −Z, on the bottom face to +Z (13.3.1).
//! Cylinder, Cone, Sphere: the side texture wraps counter-clockwise seen
//! from above, starting (S = 0) at the back (−Z), T running from bottom to
//! top; caps are mapped like the Box top / bottom (13.3.2, 13.3.3, 13.3.7).
//! The URDF adapter's tessellator is Z-axis-only and has no cone, so this
//! module is separate (ADR-0062).

use crate::geom::Geo;
use bw_math::{Vec3, normalize};
use std::f64::consts::TAU;

/// Segments around the axis of the round primitives.
pub(crate) const SEGMENTS: usize = 32;
/// Latitude bands of the sphere.
pub(crate) const STACKS: usize = 16;

struct B {
    g: Geo,
    uv: Vec<[f64; 2]>,
}

impl B {
    fn new() -> Self {
        B { g: Geo::default(), uv: Vec::new() }
    }
    fn v(&mut self, p: Vec3, n: Vec3, t: [f64; 2]) -> u32 {
        self.g.pos.push(p);
        self.g.nrm.push(n);
        self.g.src.push(self.g.src.len() as u32);
        self.uv.push(t);
        (self.g.pos.len() - 1) as u32
    }
    fn tri(&mut self, a: u32, b: u32, c: u32) {
        self.g.idx.extend([a, b, c]);
    }
    fn done(mut self) -> Geo {
        self.g.uv = Some(self.uv);
        self.g
    }
}

/// Point on the round side at fraction `s` (0 = −Z, counter-clockwise
/// seen from +Y): `(−r·sin θ, y, −r·cos θ)`, θ = 2π·s.
fn around(s: f64, r: f64, y: f64) -> Vec3 {
    let (sn, cs) = (TAU * s).sin_cos();
    [-r * sn, y, -r * cs]
}

/// Box of the given size centred on the origin.
pub(crate) fn cuboid(size: Vec3) -> Geo {
    let h = [size[0] / 2.0, size[1] / 2.0, size[2] / 2.0];
    // (outward normal, texture right, texture up), right × up = normal.
    let faces: [(Vec3, Vec3, Vec3); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
    ];
    let mut b = B::new();
    for (n, u, v) in faces {
        let base = b.g.pos.len() as u32;
        for (s, t) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let (a, c) = (2.0 * s - 1.0, 2.0 * t - 1.0);
            let p = [0, 1, 2].map(|k| (n[k] + u[k] * a + v[k] * c) * h[k]);
            b.v(p, n, [s, t]);
        }
        b.tri(base, base + 1, base + 2);
        b.tri(base, base + 2, base + 3);
    }
    b.done()
}

/// A disc cap at height `y` (`up`: facing +Y), fanned from its centre.
fn cap(b: &mut B, r: f64, y: f64, up: bool) {
    let n = [0.0, if up { 1.0 } else { -1.0 }, 0.0];
    // Top: S along +X, T along −Z; bottom: S along +X, T along +Z.
    let tc = |p: Vec3| [0.5 + p[0] / (2.0 * r), if up { 0.5 - p[2] / (2.0 * r) } else { 0.5 + p[2] / (2.0 * r) }];
    let c = b.v([0.0, y, 0.0], n, [0.5, 0.5]);
    let ring: Vec<u32> = (0..=SEGMENTS)
        .map(|i| {
            let p = around(i as f64 / SEGMENTS as f64, r, y);
            b.v(p, n, tc(p))
        })
        .collect();
    for i in 0..SEGMENTS {
        if up { b.tri(c, ring[i], ring[i + 1]) } else { b.tri(c, ring[i + 1], ring[i]) }
    }
}

pub(crate) fn cylinder(radius: f64, height: f64, side: bool, top: bool, bottom: bool) -> Geo {
    let mut b = B::new();
    let h = height / 2.0;
    if side {
        let mut lo = Vec::with_capacity(SEGMENTS + 1);
        let mut hi = Vec::with_capacity(SEGMENTS + 1);
        for i in 0..=SEGMENTS {
            let s = i as f64 / SEGMENTS as f64;
            let n = around(s, 1.0, 0.0);
            lo.push(b.v(around(s, radius, -h), n, [s, 0.0]));
            hi.push(b.v(around(s, radius, h), n, [s, 1.0]));
        }
        for i in 0..SEGMENTS {
            b.tri(lo[i], lo[i + 1], hi[i + 1]);
            b.tri(lo[i], hi[i + 1], hi[i]);
        }
    }
    if top {
        cap(&mut b, radius, h, true);
    }
    if bottom {
        cap(&mut b, radius, -h, false);
    }
    b.done()
}

pub(crate) fn cone(bottom_radius: f64, height: f64, side: bool, bottom: bool) -> Geo {
    let mut b = B::new();
    let h = height / 2.0;
    if side {
        // Outward normal of the slanted side: radial·height + Y·radius.
        let slope = |s: f64| {
            let r = around(s, 1.0, 0.0);
            normalize([r[0] * height, bottom_radius, r[2] * height]).unwrap_or([0.0, 1.0, 0.0])
        };
        for i in 0..SEGMENTS {
            let (s0, s1) = (i as f64 / SEGMENTS as f64, (i + 1) as f64 / SEGMENTS as f64);
            let a = b.v(around(s0, bottom_radius, -h), slope(s0), [s0, 0.0]);
            let c = b.v(around(s1, bottom_radius, -h), slope(s1), [s1, 0.0]);
            let sm = (s0 + s1) / 2.0;
            let apex = b.v([0.0, h, 0.0], slope(sm), [sm, 1.0]);
            b.tri(a, c, apex);
        }
    }
    if bottom {
        cap(&mut b, bottom_radius, -h, false);
    }
    b.done()
}

pub(crate) fn sphere(radius: f64) -> Geo {
    let mut b = B::new();
    let mut rows: Vec<Vec<u32>> = Vec::with_capacity(STACKS + 1);
    for j in 0..=STACKS {
        let t = j as f64 / STACKS as f64;
        let phi = (t - 0.5) * std::f64::consts::PI;
        let (y, rr) = (phi.sin(), phi.cos());
        let row = (0..=SEGMENTS)
            .map(|i| {
                // Pole vertices sit mid-segment so each pole triangle gets its own S.
                let s = if j == 0 || j == STACKS { (i as f64 + 0.5) / SEGMENTS as f64 } else { i as f64 / SEGMENTS as f64 };
                let n = if j == 0 {
                    [0.0, -1.0, 0.0]
                } else if j == STACKS {
                    [0.0, 1.0, 0.0]
                } else {
                    let a = around(s, rr, y);
                    normalize(a).unwrap_or(a)
                };
                b.v([n[0] * radius, n[1] * radius, n[2] * radius], n, [s, t])
            })
            .collect();
        rows.push(row);
    }
    for j in 0..STACKS {
        for i in 0..SEGMENTS {
            let (a, c, d, e) = (rows[j][i], rows[j][i + 1], rows[j + 1][i + 1], rows[j + 1][i]);
            if j == 0 {
                // Bottom band: `a` is the pole vertex of segment `i`.
                b.tri(a, d, e);
            } else if j + 1 == STACKS {
                // Top band: `e` is the pole vertex of segment `i`.
                b.tri(a, c, e);
            } else {
                b.tri(a, c, d);
                b.tri(a, d, e);
            }
        }
    }
    b.done()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{area, winding_normal};
    use bw_math::{cross, dot, sub};

    /// Every triangle's winding agrees with its vertex normals.
    fn outward(g: &Geo) -> bool {
        g.idx.as_chunks::<3>().0.iter().all(|t| {
            let p = |k: usize| g.pos[t[k] as usize];
            let w = cross(sub(p(1), p(0)), sub(p(2), p(0)));
            let n = g.nrm[t[0] as usize];
            dot(w, n) > -1e-12
        })
    }

    #[test]
    fn box_faces_and_mapping() {
        let g = cuboid([2.0, 4.0, 6.0]);
        assert_eq!((g.pos.len(), g.idx.len()), (24, 36));
        assert!(outward(&g));
        assert!((area(&g) - 2.0 * (8.0 + 12.0 + 24.0)).abs() < 1e-9);
        // Front face: S = 0 on the left (−X), T = 1 at the top.
        let uv = g.uv.as_ref().unwrap();
        assert_eq!((g.pos[0], uv[0]), ([-1.0, -2.0, 3.0], [0.0, 0.0]));
        // Top face: texture top (T = 1) towards −Z.
        let top = (0..24).find(|&i| g.nrm[i] == [0.0, 1.0, 0.0] && uv[i] == [0.0, 1.0]).unwrap();
        assert_eq!(g.pos[top], [-1.0, 2.0, -3.0]);
    }

    #[test]
    fn round_primitives_wind_outwards() {
        for g in [cylinder(1.0, 2.0, true, true, true), cone(1.0, 2.0, true, true), sphere(1.0)] {
            assert!(outward(&g));
            assert!(g.idx.iter().all(|&i| (i as usize) < g.pos.len()));
        }
        let s = sphere(2.0);
        let a = area(&s);
        assert!((a - 4.0 * std::f64::consts::PI * 4.0).abs() / a < 0.02, "sphere area {a}");
        assert!(winding_normal(&cylinder(1.0, 2.0, false, true, false))[1] > 0.0);
        assert!(cylinder(1.0, 2.0, false, false, false).idx.is_empty());
        // S = 0 is at the back (−Z); S = 0.25 at −X.
        let c = cylinder(1.0, 2.0, true, false, false);
        let uv = c.uv.as_ref().unwrap();
        let q = (0..c.pos.len()).find(|&i| (uv[i][0] - 0.25).abs() < 1e-12 && uv[i][1] == 0.0).unwrap();
        assert!((c.pos[q][0] + 1.0).abs() < 1e-12 && c.pos[q][2].abs() < 1e-12);
        assert!((c.pos[0][2] + 1.0).abs() < 1e-12);
    }
}
