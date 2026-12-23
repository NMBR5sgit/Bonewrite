//! Ray casting against scene meshes and volume snapping (spec §6.2.1,
//! §6.2.3, §11.1 landmark snapping; ADR-0024, moved here by ADR-0030).
//!
//! Pure functions, generic over [`RayScene`]: an [`IrScene`] casts against
//! its visible rest-pose meshes; a slice of [`RayMesh`] casts against any
//! positions (the viewport passes its deformed vertices).
//!
//! Brute force with per-mesh AABB rejection: a cast is a one-off query on
//! data that changes every frame (deformation), so building a triangle BVH
//! per cast costs more (O(T log T)) than the O(T) test it would replace.

use crate::analysis::mesh_instances;
use bw_ir::IrScene;
use bw_math::{Mat4, Vec3, add, cross, dot, length, mat4_inverse, mat4_transform_point, normalize, scale, sub};

/// Ray / triangle intersection (Möller–Trumbore, both faces). Returns the
/// ray parameter of the hit (`t ≥ 0`).
pub fn ray_triangle(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f64> {
    let (e1, e2) = (sub(b, a), sub(c, a));
    let p = cross(d, e2);
    let det = dot(e1, p);
    // Relative test: parallel rays and degenerate triangles miss.
    if det.abs() <= 1e-12 * length(e1) * length(e2) * length(d) || det.abs() < 1e-300 {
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
    let t = dot(e2, q) * inv;
    (t >= 0.0).then_some(t)
}

/// Ray parameter range inside an axis-aligned box (slab test).
pub fn ray_aabb(o: Vec3, d: Vec3, lo: Vec3, hi: Vec3) -> Option<(f64, f64)> {
    let (mut near, mut far) = (0.0f64, f64::INFINITY);
    for k in 0..3 {
        let inv = 1.0 / d[k];
        let (t1, t2) = ((lo[k] - o[k]) * inv, (hi[k] - o[k]) * inv);
        // NaN (0 · ∞ on a slab boundary) is ignored by min/max and the
        // final comparison treats a NaN range as a miss.
        near = near.max(t1.min(t2));
        far = far.min(t1.max(t2));
        if t1.is_nan() && t2.is_nan() {
            return None;
        }
    }
    (near <= far).then_some((near, far))
}

/// Sorts ray parameters and merges hits closer than a tiny world distance
/// (a ray through a shared edge or vertex reports each adjacent triangle).
/// `d_len` converts parameters to world distance; non-finite and negative
/// values are dropped.
pub fn merge_hits(mut ts: Vec<f64>, d_len: f64) -> Vec<f64> {
    ts.retain(|t| t.is_finite() && *t >= 0.0);
    ts.sort_by(f64::total_cmp);
    let eps = 1e-5 / d_len.max(f64::MIN_POSITIVE);
    let mut out: Vec<f64> = Vec::with_capacity(ts.len());
    for t in ts {
        if out.last().is_none_or(|&l| t - l > eps) {
            out.push(t);
        }
    }
    out
}

/// One mesh to cast against: positions in its own space, placed by `model`.
#[derive(Debug, Clone, Copy)]
pub struct RayMesh<'a> {
    pub model: Mat4,
    pub positions: &'a [[f32; 3]],
    /// Triangle list.
    pub indices: &'a [u32],
}

/// Anything rays can be cast against.
pub trait RayScene {
    fn ray_meshes(&self) -> Vec<RayMesh<'_>>;
}

/// Visible mesh placements (a hidden node hides its subtree), rest pose.
impl RayScene for IrScene {
    fn ray_meshes(&self) -> Vec<RayMesh<'_>> {
        mesh_instances(self)
            .into_iter()
            .filter(|i| i.node.is_some() && !i.hidden)
            .map(|i| RayMesh { model: i.model, positions: &self.meshes[i.mesh_index].positions, indices: &self.meshes[i.mesh_index].indices })
            .collect()
    }
}

impl RayScene for [RayMesh<'_>] {
    fn ray_meshes(&self) -> Vec<RayMesh<'_>> {
        self.to_vec()
    }
}

fn transform_vector(m: &Mat4, v: Vec3) -> Vec3 {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}

fn f64x3(p: [f32; 3]) -> Vec3 {
    [p[0] as f64, p[1] as f64, p[2] as f64]
}

/// Every ray parameter (world units along `d`) where the ray `o + t·d`
/// crosses a triangle, sorted, with hits on shared edges merged.
pub fn ray_hits<S: RayScene + ?Sized>(scene: &S, o: Vec3, d: Vec3) -> Vec<f64> {
    let dd = dot(d, d);
    if !(dd > 0.0 && dd.is_finite()) || !o.iter().all(|c| c.is_finite()) {
        return Vec::new();
    }
    let mut ts = Vec::new();
    for m in scene.ray_meshes() {
        let Some(inv) = mat4_inverse(&m.model).filter(|x| x.iter().all(|c| c.is_finite())) else { continue };
        let (lo, hi) = bw_skinning::topology::bounds(m.positions.iter().map(|p| f64x3(*p)));
        if m.positions.is_empty() || !(lo.iter().chain(&hi).all(|c| c.is_finite())) {
            continue;
        }
        let (lo_o, lo_d) = (mat4_transform_point(&inv, o), transform_vector(&inv, d));
        if ray_aabb(lo_o, lo_d, lo, hi).is_none() {
            continue;
        }
        for t3 in m.indices.as_chunks::<3>().0 {
            let (Some(a), Some(b), Some(c)) = (m.positions.get(t3[0] as usize), m.positions.get(t3[1] as usize), m.positions.get(t3[2] as usize)) else { continue };
            if let Some(t) = ray_triangle(lo_o, lo_d, f64x3(*a), f64x3(*b), f64x3(*c)) {
                let w = mat4_transform_point(&m.model, add(lo_o, scale(lo_d, t)));
                ts.push(dot(sub(w, o), d) / dd);
            }
        }
    }
    merge_hits(ts, dd.sqrt())
}

/// Nearest hit point along the ray, if any.
pub fn first_hit<S: RayScene + ?Sized>(scene: &S, o: Vec3, d: Vec3) -> Option<Vec3> {
    let t = *ray_hits(scene, o, d).first()?;
    Some(add(o, scale(d, t)))
}

/// Volume snapping (ADR-0024): the point inside the mesh under the ray,
/// centred in its cross-section. Along the ray it is the midpoint of the
/// first entry and exit. It is then centred between the walls along
/// whichever of the two view-perpendicular axes (right = `d × Y`, up) the
/// part is thinner in, so a click on a limb lands on the limb's axis while
/// the position along the limb is kept. A ray that enters but never exits
/// (open mesh) gives the surface point; a miss gives `None`.
pub fn volume_snap<S: RayScene + ?Sized>(scene: &S, o: Vec3, d: Vec3) -> Option<Vec3> {
    let d = normalize(d).filter(|v| v.iter().all(|c| c.is_finite()))?;
    let hits = ray_hits(scene, o, d);
    let (&enter, rest) = hits.split_first()?;
    let Some(&exit) = rest.first() else { return Some(add(o, scale(d, enter))) };
    let mut p = add(o, scale(d, 0.5 * (enter + exit)));
    let right = normalize(cross(d, [0.0, 1.0, 0.0])).unwrap_or([1.0, 0.0, 0.0]);
    let up = normalize(cross(right, d)).unwrap_or([0.0; 3]);
    let walls = |axis: Vec3| {
        let ahead = ray_hits(scene, p, axis).first().copied()?;
        let behind = ray_hits(scene, p, scale(axis, -1.0)).first().copied()?;
        Some((axis, ahead, behind))
    };
    let thinnest = [walls(right), walls(up)].into_iter().flatten().min_by(|x, y| (x.1 + x.2).total_cmp(&(y.1 + y.2)));
    if let Some((axis, ahead, behind)) = thinnest {
        p = add(p, scale(axis, 0.5 * (ahead - behind)));
    }
    p.iter().all(|c| c.is_finite()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{TriMesh, scene_of};
    use bw_math::Trs;

    /// The ADR-0024 test tube: capped, along +Y from 0 to 2, radius 0.3,
    /// 11 rings of 8.
    fn tube_scene() -> IrScene {
        scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.3, 11, 8)])
    }

    #[test]
    fn ray_primitives() {
        let (a, b, c) = ([-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]);
        let t = ray_triangle([0.0, 0.0, 5.0], [0.0, 0.0, -1.0], a, b, c).unwrap();
        assert!((t - 5.0).abs() < 1e-12);
        assert!(ray_triangle([0.0, 0.0, -5.0], [0.0, 0.0, -1.0], a, b, c).is_none(), "behind");
        assert!(ray_triangle([5.0, 0.0, 5.0], [0.0, 0.0, -1.0], a, b, c).is_none(), "outside");
        assert!(ray_triangle([0.0, 0.0, 5.0], [1.0, 0.0, 0.0], a, b, c).is_none(), "parallel");
        assert!(ray_triangle([0.0; 3], [0.0, 0.0, 1.0], a, a, a).is_none(), "degenerate");
        // Back faces hit too.
        assert!(ray_triangle([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], a, b, c).is_some());
        let (lo, hi) = ([-1.0; 3], [1.0; 3]);
        assert_eq!(ray_aabb([0.0, 0.0, 5.0], [0.0, 0.0, -1.0], lo, hi), Some((4.0, 6.0)));
        assert_eq!(ray_aabb([0.0; 3], [1.0, 0.0, 0.0], lo, hi), Some((0.0, 1.0)), "inside");
        assert_eq!(ray_aabb([5.0, 5.0, 5.0], [0.0, 0.0, -1.0], lo, hi), None);
        // Flat box (a quad) along an axis-aligned ray still hits.
        assert!(ray_aabb([0.0, 0.0, 5.0], [0.0, 0.0, -1.0], [-1.0, -1.0, 0.0], [1.0, 1.0, 0.0]).is_some());
        // Ray in a slab boundary plane (0 · ∞) is a miss, not a panic.
        assert_eq!(ray_aabb([1.0, 5.0, 0.0], [0.0, -1.0, 0.0], [1.0, -1.0, -1.0], [1.0, 1.0, 1.0]), None);
        assert_eq!(merge_hits(vec![2.0, f64::NAN, 1.0, 1.0 + 1e-9, -1.0, f64::INFINITY], 1.0), vec![1.0, 2.0]);
    }

    #[test]
    fn ray_hits_are_sorted_merged_and_follow_nodes() {
        let mut s = tube_scene();
        // Straight through the axis: front and back walls (shared edges merged).
        let h = ray_hits(&s, [0.0, 1.0, 5.0], [0.0, 0.0, -1.0]);
        assert_eq!(h.len(), 2, "{h:?}");
        assert!(h[0] < h[1] && (h[0] - (5.0 - 0.3)).abs() < 0.03 && (h[1] - (5.0 + 0.3)).abs() < 0.03);
        // A scaled direction gives parameters in its own units.
        let h2 = ray_hits(&s, [0.0, 1.0, 5.0], [0.0, 0.0, -2.0]);
        assert!((h2[0] * 2.0 - h[0]).abs() < 1e-9);
        assert!(ray_hits(&s, [0.0; 3], [0.0; 3]).is_empty());
        assert!(ray_hits(&s, [f64::NAN, 0.0, 0.0], [0.0, 0.0, 1.0]).is_empty());
        assert!(ray_hits(&s, [5.0, 1.0, 5.0], [0.0, 0.0, -1.0]).is_empty(), "AABB rejection");
        // Moving the node moves the hits.
        s.nodes[0].local = Trs { t: [3.0, 0.0, 0.0], ..Trs::IDENTITY };
        assert!(ray_hits(&s, [0.0, 1.0, 5.0], [0.0, 0.0, -1.0]).is_empty());
        assert_eq!(ray_hits(&s, [3.0, 1.0, 5.0], [0.0, 0.0, -1.0]).len(), 2);
        assert!(first_hit(&s, [3.0, 1.0, 5.0], [0.0, 0.0, -1.0]).is_some_and(|p| (p[2] - 0.3).abs() < 0.03));
        // Hidden nodes are not hit; singular node matrices are skipped.
        s.nodes[0].visible = false;
        assert!(ray_hits(&s, [3.0, 1.0, 5.0], [0.0, 0.0, -1.0]).is_empty());
        s.nodes[0].visible = true;
        s.nodes[0].local.s = [0.0; 3];
        assert!(ray_hits(&s, [3.0, 1.0, 5.0], [0.0, 0.0, -1.0]).is_empty());
    }

    #[test]
    fn volume_snap_lands_on_the_limb_axis_and_keeps_height() {
        let s = tube_scene();
        // A slightly oblique view ray hitting the tube off-centre, high up.
        let (o, d) = ([0.12, 1.5, 4.0], [-0.02, -0.03, -1.0]);
        let surface = first_hit(&s, o, d).expect("hit");
        let p = volume_snap(&s, o, d).expect("inside");
        assert!((p[0] * p[0] + p[2] * p[2]).sqrt() < 0.03, "centred on the axis: {p:?}");
        assert!((p[1] - surface[1]).abs() < 0.05 && p[1] > 1.1, "height along the limb kept: {p:?} vs {surface:?}");
        // Misses and bad rays.
        assert_eq!(volume_snap(&s, [5.0, 1.0, 4.0], [0.0, 0.0, -1.0]), None);
        assert_eq!(volume_snap(&s, o, [0.0; 3]), None);
        // Looking straight down the tube (`d × Y` is zero: right falls back
        // to X). Entry/exit midpoint is the tube's middle; one cross axis is
        // centred, the other kept (ADR-0024 centres the thinner axis only).
        let down = volume_snap(&s, [0.05, 5.0, 0.02], [0.0, -1.0, 0.0]).unwrap();
        assert!((down[1] - 1.0).abs() < 1e-6, "{down:?}");
        assert!((down[0].abs() < 0.03 && (down[2] - 0.02).abs() < 1e-9) || (down[2].abs() < 0.03 && (down[0] - 0.05).abs() < 1e-9), "{down:?}");
    }

    #[test]
    fn open_mesh_snaps_to_the_surface_and_slices_work() {
        let quad = TriMesh { positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]], indices: vec![0, 1, 2, 0, 2, 3] };
        let s = scene_of(vec![quad.clone()]);
        let p = volume_snap(&s, [0.2, 0.3, 4.0], [0.0, 0.0, -1.0]).unwrap();
        assert!((p[0] - 0.2).abs() < 1e-9 && (p[1] - 0.3).abs() < 1e-9 && p[2].abs() < 1e-9);
        // Through the shared diagonal: one merged hit.
        assert_eq!(ray_hits(&s, [0.0, 0.0, 4.0], [0.0, 0.0, -1.0]).len(), 1);
        // Explicit meshes (e.g. deformed positions) work the same.
        let pos: Vec<[f32; 3]> = quad.positions.iter().map(|q| [q[0], q[1], q[2] - 1.0]).collect();
        let meshes = [RayMesh { model: bw_math::IDENTITY, positions: &pos, indices: &quad.indices }];
        let h = ray_hits(&meshes[..], [0.0, 0.0, 4.0], [0.0, 0.0, -1.0]);
        assert_eq!(h, vec![5.0]);
        // Out-of-range indices are skipped, not a panic.
        let bad = [RayMesh { model: bw_math::IDENTITY, positions: &pos, indices: &[0, 1, 9] }];
        assert!(ray_hits(&bad[..], [0.0, 0.0, 4.0], [0.0, 0.0, -1.0]).is_empty());
    }
}
