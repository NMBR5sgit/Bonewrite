//! Deterministic tessellation of URDF/SDF primitive shapes, in the shape's
//! own frame (Z-up, centred at the origin; cylinders and capsules along
//! Z), with outward normals, counter-clockwise front faces and UVs
//! (top-left origin, as the IR stores them).

use crate::model::{Geometry, norm};
use bw_math::Vec3;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Segments around a cylinder, sphere or capsule.
pub const SLICES: usize = 32;
/// Rings from pole to pole of a sphere (a capsule uses half per cap).
pub const STACKS: usize = 16;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tess {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<[f64; 2]>,
    pub indices: Vec<u32>,
}

impl Tess {
    fn vert(&mut self, p: Vec3, n: Vec3, uv: [f64; 2]) -> u32 {
        self.positions.push(p);
        self.normals.push(n);
        self.uvs.push(uv);
        (self.positions.len() - 1) as u32
    }
    fn tri(&mut self, a: u32, b: u32, c: u32) {
        self.indices.extend([a, b, c]);
    }
}

/// `None` for a mesh file (not a primitive).
pub fn tessellate(g: &Geometry) -> Option<Tess> {
    Some(match g {
        Geometry::Box { size } => cuboid(*size),
        Geometry::Cylinder { radius, length } => cylinder(*radius, *length),
        Geometry::Sphere { radius } => ellipsoid([*radius; 3]),
        Geometry::Ellipsoid { radii } => ellipsoid(*radii),
        Geometry::Capsule { radius, length } => capsule(*radius, *length),
        Geometry::Plane { normal, size } => plane(*normal, *size),
        Geometry::Mesh { .. } => return None,
    })
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn cuboid(size: Vec3) -> Tess {
    let mut t = Tess::default();
    let h = [size[0].abs() / 2.0, size[1].abs() / 2.0, size[2].abs() / 2.0];
    // (normal axis, sign, u axis, u sign, v axis, v sign) with u × v = n.
    let faces: [(usize, f64, usize, f64, usize, f64); 6] = [
        (0, 1.0, 1, 1.0, 2, 1.0),
        (0, -1.0, 1, -1.0, 2, 1.0),
        (1, 1.0, 2, 1.0, 0, 1.0),
        (1, -1.0, 2, -1.0, 0, 1.0),
        (2, 1.0, 0, 1.0, 1, 1.0),
        (2, -1.0, 0, -1.0, 1, 1.0),
    ];
    for (na, ns, ua, us, va, vs) in faces {
        let mut n = [0.0; 3];
        n[na] = ns;
        let base = t.positions.len() as u32;
        for (s, q) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let mut p = [0.0; 3];
            p[na] = ns * h[na];
            p[ua] = us * (2.0 * s - 1.0) * h[ua];
            p[va] = vs * (2.0 * q - 1.0) * h[va];
            t.vert(p, n, [s, 1.0 - q]);
        }
        t.tri(base, base + 1, base + 2);
        t.tri(base, base + 2, base + 3);
    }
    t
}

fn cylinder(r: f64, l: f64) -> Tess {
    let mut t = Tess::default();
    let hz = l / 2.0;
    let ring = |i: usize| {
        let a = TAU * i as f64 / SLICES as f64;
        if i == SLICES { (1.0, 0.0) } else { (a.cos(), a.sin()) }
    };
    for i in 0..=SLICES {
        let (c, s) = ring(i);
        let u = i as f64 / SLICES as f64;
        t.vert([r * c, r * s, -hz], [c, s, 0.0], [u, 1.0]);
        t.vert([r * c, r * s, hz], [c, s, 0.0], [u, 0.0]);
    }
    for i in 0..SLICES as u32 {
        let (b0, t0, b1, t1) = (2 * i, 2 * i + 1, 2 * i + 2, 2 * i + 3);
        t.tri(b0, b1, t1);
        t.tri(b0, t1, t0);
    }
    for (z, nz) in [(hz, 1.0), (-hz, -1.0)] {
        let centre = t.vert([0.0, 0.0, z], [0.0, 0.0, nz], [0.5, 0.5]);
        let first = t.positions.len() as u32;
        for i in 0..=SLICES {
            let (c, s) = ring(i);
            t.vert([r * c, r * s, z], [0.0, 0.0, nz], [0.5 + 0.5 * c, 0.5 - 0.5 * s * nz]);
        }
        for i in 0..SLICES as u32 {
            if nz > 0.0 {
                t.tri(centre, first + i, first + i + 1);
            } else {
                t.tri(centre, first + i + 1, first + i);
            }
        }
    }
    t
}

/// Latitude-longitude grid over rows `(polar angle, z offset, v)`.
fn grid(t: &mut Tess, rows: &[(f64, f64, f64)], radii: Vec3) {
    let cols = SLICES + 1;
    let base = t.positions.len() as u32;
    for &(phi, dz, v) in rows {
        for j in 0..cols {
            let th = TAU * j as f64 / SLICES as f64;
            let (st, ct) = if j == SLICES { (0.0, 1.0) } else { th.sin_cos() };
            let unit = [phi.sin() * ct, phi.sin() * st, phi.cos()];
            let p = add([unit[0] * radii[0], unit[1] * radii[1], unit[2] * radii[2]], [0.0, 0.0, dz]);
            let n = norm([unit[0] / radii[0], unit[1] / radii[1], unit[2] / radii[2]]).unwrap_or(unit);
            t.vert(p, n, [j as f64 / SLICES as f64, v]);
        }
    }
    let last = rows.len() - 1;
    for i in 0..last {
        for j in 0..SLICES {
            let at = |r: usize, c: usize| base + (r * cols + c) as u32;
            let (a, b, c, d) = (at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1));
            if i + 1 != last || rows[last].0 < PI - 1e-12 {
                t.tri(a, b, c);
            }
            if i != 0 || rows[0].0 > 1e-12 {
                t.tri(a, c, d);
            }
        }
    }
}

fn ellipsoid(radii: Vec3) -> Tess {
    let mut t = Tess::default();
    let rows: Vec<(f64, f64, f64)> = (0..=STACKS)
        .map(|i| {
            let v = i as f64 / STACKS as f64;
            (if i == STACKS { PI } else { PI * v }, 0.0, v)
        })
        .collect();
    grid(&mut t, &rows, radii);
    t
}

fn capsule(r: f64, l: f64) -> Tess {
    let mut t = Tess::default();
    let half = STACKS / 2;
    let total = l + 2.0 * r;
    let v_of = |z: f64| if total > 0.0 { (l / 2.0 + r - z) / total } else { 0.0 };
    let mut rows = vec![];
    for i in 0..=half {
        let phi = if i == half { FRAC_PI_2 } else { FRAC_PI_2 * i as f64 / half as f64 };
        rows.push((phi, l / 2.0, v_of(l / 2.0 + r * phi.cos())));
    }
    for i in half..=STACKS {
        let phi = if i == STACKS { PI } else { FRAC_PI_2 + FRAC_PI_2 * (i - half) as f64 / half as f64 };
        rows.push((phi, -l / 2.0, v_of(-l / 2.0 + r * phi.cos())));
    }
    grid(&mut t, &rows, [r; 3]);
    t
}

fn plane(n: Vec3, size: [f64; 2]) -> Tess {
    let mut t = Tess::default();
    let n = norm(n).unwrap_or([0.0, 0.0, 1.0]);
    let seed = if n[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let d = seed[0] * n[0] + seed[1] * n[1] + seed[2] * n[2];
    let u = norm(add(seed, mul(n, -d))).unwrap_or([1.0, 0.0, 0.0]);
    let v = [n[1] * u[2] - n[2] * u[1], n[2] * u[0] - n[0] * u[2], n[0] * u[1] - n[1] * u[0]];
    for (s, q) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
        let p = add(mul(u, (s - 0.5) * size[0]), mul(v, (q - 0.5) * size[1]));
        t.vert(p, n, [s, 1.0 - q]);
    }
    t.tri(0, 1, 2);
    t.tri(0, 2, 3);
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(a: Vec3, b: Vec3) -> Vec3 {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }
    fn cross(a: Vec3, b: Vec3) -> Vec3 {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    }

    /// Every triangle faces away from the centre and agrees with its normals.
    fn outward(t: &Tess) {
        assert_eq!(t.indices.len() % 3, 0);
        for f in t.indices.chunks(3) {
            let [a, b, c] = [f[0], f[1], f[2]].map(|i| t.positions[i as usize]);
            let n = cross(sub(b, a), sub(c, a));
            let centroid = mul(add(add(a, b), c), 1.0 / 3.0);
            let vn = t.normals[f[0] as usize];
            assert!(n[0] * vn[0] + n[1] * vn[1] + n[2] * vn[2] > 0.0, "winding agrees with the normal");
            let out = n[0] * centroid[0] + n[1] * centroid[1] + n[2] * centroid[2];
            assert!(out > -1e-12, "faces outward");
        }
    }

    #[test]
    fn primitives_have_the_right_extent_and_winding() {
        let b = cuboid([1.0, 2.0, 4.0]);
        assert_eq!((b.positions.len(), b.indices.len()), (24, 36));
        assert!(b.positions.iter().all(|p| p[0].abs() == 0.5 && p[1].abs() == 1.0 && p[2].abs() == 2.0), "every corner");
        outward(&b);
        let c = cylinder(0.5, 2.0);
        assert!(c.positions.iter().all(|p| p[2].abs() <= 1.0 + 1e-12 && (p[0] * p[0] + p[1] * p[1]).sqrt() <= 0.5 + 1e-12));
        outward(&c);
        let s = ellipsoid([1.0; 3]);
        assert!(s.positions.iter().all(|p| ((p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt() - 1.0).abs() < 1e-12));
        assert_eq!(s.indices.len(), 3 * 2 * SLICES * (STACKS - 1));
        outward(&s);
        let k = capsule(0.25, 1.0);
        assert!(k.positions.iter().map(|p| p[2]).fold(0.0f64, f64::max) - 0.75 < 1e-12);
        outward(&k);
        outward(&ellipsoid([1.0, 2.0, 0.5]));
        let p = plane([0.0, 0.0, 1.0], [2.0, 4.0]);
        assert_eq!(p.positions[2], [1.0, 2.0, 0.0]);
        assert!(p.normals.iter().all(|n| *n == [0.0, 0.0, 1.0]));
        assert_eq!(tessellate(&Geometry::Mesh { filename: "m.stl".into(), scale: [1.0; 3] }), None);
        assert_eq!(tessellate(&Geometry::Box { size: [1.0; 3] }), tessellate(&Geometry::Box { size: [1.0; 3] }), "deterministic");
    }
}
