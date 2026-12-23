//! Synthetic meshes for tests, benchmarks and examples (public so every
//! analyser in this crate, and its integration tests, can share them).
//!
//! Every builder is deterministic and produces closed, consistently wound
//! triangle meshes unless its name says otherwise (`non_manifold`,
//! `point_cloud`, `degenerate`). Coordinates are Y-up, metres; characters
//! face +Z and are mirror-symmetric about the plane X = 0.

use bw_ir::{IrMesh, IrNode, IrScene, MeshId};
use bw_math::{Mat4, Trs, Vec3, add, cross, mat4_transform_point, normalize, quat_from_axis_angle, scale, sub};
use std::f64::consts::{PI, TAU};

/// A triangle list in `IrMesh` layout (f32 positions, u32 indices).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriMesh {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

fn f32x3(p: Vec3) -> [f32; 3] {
    [p[0] as f32, p[1] as f32, p[2] as f32]
}

/// Two unit vectors perpendicular to `w` and to each other (deterministic).
fn basis(w: Vec3) -> (Vec3, Vec3) {
    let e = if w[0].abs() <= w[1].abs() && w[0].abs() <= w[2].abs() {
        [1.0, 0.0, 0.0]
    } else if w[1].abs() <= w[2].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let u = normalize(cross(w, e)).unwrap_or([1.0, 0.0, 0.0]);
    let v = cross(w, u);
    (u, v)
}

impl TriMesh {
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Axis-aligned box: 8 vertices, 12 triangles.
    pub fn cuboid(center: Vec3, half: Vec3) -> Self {
        let mut positions = Vec::with_capacity(8);
        for i in 0..8 {
            let s = |bit: usize| if i & bit != 0 { 1.0 } else { -1.0 };
            positions.push(f32x3([center[0] + s(1) * half[0], center[1] + s(2) * half[1], center[2] + s(4) * half[2]]));
        }
        // Faces as quads (outward winding), split into two triangles each.
        let quads: [[u32; 4]; 6] = [[0, 2, 3, 1], [4, 5, 7, 6], [0, 1, 5, 4], [2, 6, 7, 3], [0, 4, 6, 2], [1, 3, 7, 5]];
        let mut indices = Vec::with_capacity(36);
        for q in quads {
            indices.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
        }
        Self { positions, indices }
    }

    /// Closed, capped cylinder from `a` to `b` with radius `r`: `rings`
    /// circles (at least 2) of `segs` vertices (at least 3) plus two cap
    /// centres.
    pub fn tube(a: Vec3, b: Vec3, r: f64, rings: usize, segs: usize) -> Self {
        let (rings, segs) = (rings.max(2), segs.max(3));
        let w = normalize(sub(b, a)).unwrap_or([0.0, 1.0, 0.0]);
        let (u, v) = basis(w);
        let mut positions = Vec::with_capacity(rings * segs + 2);
        for i in 0..rings {
            let c = add(a, scale(sub(b, a), i as f64 / (rings - 1) as f64));
            for j in 0..segs {
                let t = TAU * j as f64 / segs as f64;
                positions.push(f32x3(add(c, add(scale(u, r * t.cos()), scale(v, r * t.sin())))));
            }
        }
        let mut indices = Vec::with_capacity((rings - 1) * segs * 6 + segs * 6);
        for i in 0..rings - 1 {
            for j in 0..segs {
                let p = (i * segs + j) as u32;
                let q = (i * segs + (j + 1) % segs) as u32;
                let s = segs as u32;
                indices.extend_from_slice(&[p, q, q + s, p, q + s, p + s]);
            }
        }
        let (bottom, top) = (positions.len() as u32, positions.len() as u32 + 1);
        positions.push(f32x3(a));
        positions.push(f32x3(b));
        let last = ((rings - 1) * segs) as u32;
        for j in 0..segs as u32 {
            let k = (j + 1) % segs as u32;
            indices.extend_from_slice(&[bottom, k, j, top, last + j, last + k]);
        }
        Self { positions, indices }
    }

    /// UV sphere: `stacks` (at least 2) latitude bands, `slices` (at least
    /// 3) longitudes, two poles.
    pub fn sphere(center: Vec3, r: f64, stacks: usize, slices: usize) -> Self {
        let (stacks, slices) = (stacks.max(2), slices.max(3));
        let mut positions = Vec::with_capacity((stacks - 1) * slices + 2);
        for i in 1..stacks {
            let phi = PI * i as f64 / stacks as f64;
            for j in 0..slices {
                let t = TAU * j as f64 / slices as f64;
                positions.push(f32x3(add(center, [r * phi.sin() * t.cos(), r * phi.cos(), r * phi.sin() * t.sin()])));
            }
        }
        let (top, bottom) = (positions.len() as u32, positions.len() as u32 + 1);
        positions.push(f32x3(add(center, [0.0, r, 0.0])));
        positions.push(f32x3(add(center, [0.0, -r, 0.0])));
        let s = slices as u32;
        let mut indices = Vec::new();
        for j in 0..s {
            let k = (j + 1) % s;
            indices.extend_from_slice(&[top, k, j]);
        }
        for i in 0..(stacks - 2) as u32 {
            for j in 0..s {
                let k = (j + 1) % s;
                let (p, q) = (i * s + j, i * s + k);
                indices.extend_from_slice(&[p, q, q + s, p, q + s, p + s]);
            }
        }
        let last = (stacks as u32 - 2) * s;
        for j in 0..s {
            let k = (j + 1) % s;
            indices.extend_from_slice(&[bottom, last + j, last + k]);
        }
        Self { positions, indices }
    }

    /// Closed torus (genus 1) around `center`, axis +Y: ring radius `big`,
    /// tube radius `small`, `ring` × `tube` vertices (at least 3 each).
    pub fn torus(center: Vec3, big: f64, small: f64, ring: usize, tube: usize) -> Self {
        let (ring, tube) = (ring.max(3), tube.max(3));
        let mut positions = Vec::with_capacity(ring * tube);
        for i in 0..ring {
            let a = TAU * i as f64 / ring as f64;
            for j in 0..tube {
                let b = TAU * j as f64 / tube as f64;
                let rr = big + small * b.cos();
                positions.push(f32x3(add(center, [rr * a.cos(), small * b.sin(), rr * a.sin()])));
            }
        }
        let at = |i: usize, j: usize| ((i % ring) * tube + (j % tube)) as u32;
        let mut indices = Vec::with_capacity(ring * tube * 6);
        for i in 0..ring {
            for j in 0..tube {
                indices.extend_from_slice(&[at(i, j), at(i, j + 1), at(i + 1, j + 1), at(i, j), at(i + 1, j + 1), at(i + 1, j)]);
            }
        }
        Self { positions, indices }
    }

    /// All parts in one mesh (each part stays its own island).
    pub fn union(parts: &[TriMesh]) -> Self {
        let mut out = Self::default();
        for p in parts {
            let base = out.positions.len() as u32;
            out.positions.extend_from_slice(&p.positions);
            out.indices.extend(p.indices.iter().map(|i| i + base));
        }
        out
    }

    /// A copy with every position transformed by `m`.
    pub fn transformed(&self, m: &Mat4) -> Self {
        let positions = self.positions.iter().map(|p| f32x3(mat4_transform_point(m, [p[0] as f64, p[1] as f64, p[2] as f64]))).collect();
        Self { positions, indices: self.indices.clone() }
    }

    pub fn translated(&self, t: Vec3) -> Self {
        self.transformed(&Trs { t, ..Trs::IDENTITY }.to_mat4())
    }

    pub fn to_mesh(&self, id: MeshId, name: &str) -> IrMesh {
        IrMesh { id, name: name.into(), positions: self.positions.clone(), indices: self.indices.clone(), ..Default::default() }
    }
}

/// Rotation about +Y by `degrees`, as a matrix.
pub fn rotation_y(degrees: f64) -> Mat4 {
    Trs { r: quat_from_axis_angle([0.0, 1.0, 0.0], degrees.to_radians()), ..Trs::IDENTITY }.to_mat4()
}

/// Mesh `i` (id `i + 1`) under node `i + 1` at the origin, one node per mesh.
pub fn scene_of(meshes: Vec<TriMesh>) -> IrScene {
    let mut s = IrScene::default();
    for (i, m) in meshes.iter().enumerate() {
        let id = i as u32 + 1;
        s.meshes.push(m.to_mesh(id, &format!("mesh{id}")));
        s.nodes.push(IrNode { id, name: format!("node{id}"), parent: None, local: Trs::IDENTITY, mesh: Some(id), skeleton: None, tags: vec![], visible: true });
    }
    s
}

/// A T-posed humanoid of tubes and a sphere, 1.8 tall, facing +Z and
/// mirror-symmetric about X = 0. Feet and a nose point forward, so it is
/// clearly *not* front/back symmetric. `detail` scales the tessellation
/// (about `48 · detail²` vertices; 4 gives ~800).
pub fn humanoid(detail: usize) -> TriMesh {
    let d = detail.max(1);
    let (rings, segs) = (2 * d + 2, 4 * d);
    let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, rings, segs);
    let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, 2 * d + 2, segs), tube([0.0, 1.68, 0.1], [0.0, 1.66, 0.17], 0.025)];
    for side in [-1.0, 1.0] {
        parts.push(tube([side * 0.2, 1.42, 0.0], [side * 0.8, 1.42, 0.0], 0.05));
        parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        parts.push(tube([side * 0.1, 0.05, -0.04], [side * 0.1, 0.05, 0.26], 0.05));
    }
    TriMesh::union(&parts)
}

/// A "Y": a stem along +Y from 0 to 1 and two branches from (0, 1, 0)
/// out to (±0.6, 1.8, 0), joined by a ball. The junction is at y ≈ 1.
pub fn y_shape(detail: usize) -> TriMesh {
    let d = detail.max(1);
    let (rings, segs) = (4 * d, 4 * d + 4);
    TriMesh::union(&[
        TriMesh::tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.12, rings, segs),
        TriMesh::sphere([0.0, 1.0, 0.0], 0.13, 2 * d + 2, segs),
        TriMesh::tube([0.0, 1.0, 0.0], [-0.6, 1.8, 0.0], 0.1, rings, segs),
        TriMesh::tube([0.0, 1.0, 0.0], [0.6, 1.8, 0.0], 0.1, rings, segs),
    ])
}

/// Deliberately chiral clutter (no mirror plane): boxes, a ball and an
/// oblique rod of different sizes at generic positions.
pub fn asymmetric() -> TriMesh {
    TriMesh::union(&[
        TriMesh::cuboid([0.0, 0.0, 0.0], [0.5, 0.3, 0.2]),
        TriMesh::cuboid([0.62, 0.45, 0.12], [0.15, 0.25, 0.1]),
        TriMesh::sphere([-0.35, 0.22, 0.42], 0.25, 10, 16),
        TriMesh::tube([0.2, -0.3, -0.2], [0.95, -0.12, -0.62], 0.08, 12, 12),
        TriMesh::cuboid([-0.45, -0.55, 0.05], [0.1, 0.2, 0.35]),
        TriMesh::sphere([0.3, 0.75, -0.4], 0.12, 8, 12),
    ])
}

/// A box with a fin sharing one of its edges: 1 non-manifold edge (three
/// triangles) and 3 boundary edges.
pub fn non_manifold() -> TriMesh {
    let mut m = TriMesh::cuboid([0.0, 0.0, 0.0], [0.5, 0.5, 0.5]);
    // Box vertices 0 (-,-,-) and 1 (+,-,-) share the bottom-back edge.
    let base = m.positions.len() as u32;
    m.positions.push([0.5, -0.5, -1.5]);
    m.positions.push([-0.5, -0.5, -1.5]);
    m.indices.extend_from_slice(&[0, 1, base, 0, base, base + 1]);
    m
}

/// `n` vertices on a jittered spiral and no triangles.
pub fn point_cloud(n: usize) -> TriMesh {
    let positions = (0..n)
        .map(|i| {
            let t = i as f64 * 0.37;
            f32x3([t.cos() * (1.0 + 0.1 * (i % 7) as f64), i as f64 * 0.01, t.sin()])
        })
        .collect();
    TriMesh { positions, indices: Vec::new() }
}

/// Only degenerate triangles: repeated indices and collinear vertices.
pub fn degenerate() -> TriMesh {
    TriMesh { positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 1.0, 0.0]], indices: vec![0, 1, 2, 0, 0, 3, 1, 1, 1] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_skinning::Topology;

    fn topo(m: &TriMesh) -> Topology {
        Topology::new(&m.positions, &m.indices, 1e-7)
    }

    #[test]
    fn closed_builders_are_clean_two_manifolds() {
        for m in [TriMesh::cuboid([0.0; 3], [1.0, 2.0, 3.0]), TriMesh::tube([0.0; 3], [1.0, 1.0, 0.0], 0.2, 5, 7), TriMesh::sphere([1.0; 3], 0.5, 6, 9)] {
            let t = topo(&m);
            assert!(t.stats.is_clean(), "{:?}", t.stats);
            assert_eq!(t.island_count, 1);
        }
        let h = humanoid(2);
        assert_eq!(topo(&h).island_count, 9);
        assert!(topo(&h).stats.is_clean());
        assert!(h.vertex_count() > 48 * 4 / 2);
    }

    #[test]
    fn broken_builders_are_broken_as_documented() {
        let s = topo(&non_manifold()).stats;
        assert_eq!((s.non_manifold_edges, s.boundary_edges), (1, 3));
        assert_eq!(topo(&degenerate()).stats.triangles, 0);
        assert!(point_cloud(10).indices.is_empty());
    }

    #[test]
    fn transforms_and_scenes() {
        let m = TriMesh::cuboid([0.0; 3], [1.0; 3]).transformed(&rotation_y(90.0));
        assert!((m.positions[1][2] - 1.0).abs() < 1e-6 || (m.positions[1][2] + 1.0).abs() < 1e-6);
        let s = scene_of(vec![m.translated([1.0, 0.0, 0.0]), y_shape(1)]);
        assert_eq!(s.meshes.len(), 2);
        assert_eq!(s.nodes[1].mesh, Some(2));
    }
}
