//! Centerline and cross-section profile along an axis (spec §11.1
//! centerline analysis; candidate limb junctions for skeleton fitting;
//! ADR-0030).
//!
//! The extent of the surface along the axis is cut into `bins` slabs of
//! equal width. Per slab:
//! - **centroid / area**: area-weighted centroid of the triangles whose
//!   centroid lies in the slab (falls back to the section centroid when no
//!   triangle centroid falls inside, e.g. long thin triangles);
//! - **section**: the mesh is cut by the plane through the slab centre.
//!   Each triangle crossing it gives a segment between two crossed edges;
//!   segments sharing a mesh edge are connected (union-find over welded
//!   edge keys), so every closed loop is one *loop*. Loops whose in-plane
//!   bounding boxes overlap are merged into one *component* (nested or
//!   interpenetrating parts, e.g. separately modelled limbs pushed into a
//!   torso, count once). Per component: length-weighted centroid, mean
//!   radius, max radius, perimeter.
//! - **branch points**: between consecutive non-empty slabs whose component
//!   counts differ (1 → 2 is a fork such as legs leaving the pelvis).
//!
//! A vertex counts as above the plane when `axis·p ≥ h`, so a plane through
//! a vertex never produces a degenerate crossing. Deterministic: triangles
//! are visited in index order and hash maps are only used for lookups.

use crate::analysis::{WorldGeometry, surface_frame, triangle_area, world_geometry};
use crate::proposal::{AutoError, Limits};
use bw_ir::IrScene;
use bw_math::{Vec3, add, cross, dot, length, normalize, scale, sub};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const MAX_BINS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileOptions {
    /// Slice axis (normalised here); `None` = the main principal axis of
    /// the area-weighted surface.
    pub axis: Option<Vec3>,
    /// Slab count, 2..=4096.
    pub bins: usize,
    /// Merge loops whose in-plane bounds overlap (see module docs).
    pub merge_overlapping: bool,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        Self { axis: None, bins: 32, merge_overlapping: true }
    }
}

/// One connected piece of a cross-section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionPart {
    /// Length-weighted centroid of the section curve, world space.
    pub centroid: Vec3,
    /// Length-weighted mean distance of the curve from `centroid`.
    pub radius: f64,
    pub max_radius: f64,
    /// Total curve length.
    pub perimeter: f64,
    /// Closed loops merged into this part.
    pub loops: usize,
}

/// One slab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub index: usize,
    /// Axis coordinate of the cutting plane (slab centre).
    pub height: f64,
    /// Area-weighted centroid of the slab's surface (or the section
    /// centroid, see module docs); `None` for an empty slab.
    pub centroid: Option<Vec3>,
    /// Surface area assigned to the slab.
    pub area: f64,
    /// Width of the section along the two in-plane axes (`Profile::u`, `v`).
    pub extent: [f64; 2],
    /// Largest part radius (0 when empty).
    pub radius: f64,
    /// Parts after merging; ordered by first crossing triangle.
    pub parts: Vec<SectionPart>,
    /// Closed loops before merging.
    pub loops: usize,
}

impl Section {
    pub fn components(&self) -> usize {
        self.parts.len()
    }
}

/// Where the component count changes between two consecutive slabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchPoint {
    /// Slab indices before and after.
    pub between: [usize; 2],
    /// Axis coordinate midway between the two cutting planes.
    pub height: f64,
    /// Midpoint of the two slab centroids.
    pub position: Vec3,
    pub from: usize,
    pub to: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Unit slicing axis.
    pub axis: Vec3,
    /// In-plane axes (`u × v = axis`).
    pub u: Vec3,
    pub v: Vec3,
    /// "principal" or "given".
    pub axis_source: String,
    /// Axis coordinate range of the surface.
    pub range: [f64; 2],
    pub bin_width: f64,
    pub sections: Vec<Section>,
    /// Centroids of the non-empty slabs, in axis order.
    pub centerline: Vec<Vec3>,
    pub branches: Vec<BranchPoint>,
}

fn basis(w: Vec3) -> (Vec3, Vec3) {
    let e = if w[0].abs() <= w[1].abs() && w[0].abs() <= w[2].abs() {
        [1.0, 0.0, 0.0]
    } else if w[1].abs() <= w[2].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let u = normalize(cross(e, w)).unwrap_or([1.0, 0.0, 0.0]);
    (u, cross(w, u))
}

fn find(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        p[x as usize] = p[p[x as usize] as usize];
        x = p[x as usize];
    }
    x
}

fn union(p: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(p, a), find(p, b));
    if ra != rb {
        p[ra.max(rb) as usize] = ra.min(rb);
    }
}

struct Cut {
    /// Segment end points and their edge-node ids.
    segs: Vec<(Vec3, Vec3, u32, u32)>,
}

/// Profile `meshes` (by id; `None` = every visible mesh).
pub fn profile(scene: &IrScene, meshes: Option<&[u32]>, opts: &ProfileOptions, limits: &Limits) -> Result<Profile, AutoError> {
    let g = world_geometry(scene, meshes, limits)?;
    profile_geometry(&g, opts, limits)
}

/// [`profile`] on gathered geometry.
pub fn profile_geometry(g: &WorldGeometry, opts: &ProfileOptions, limits: &Limits) -> Result<Profile, AutoError> {
    limits.check()?;
    if opts.bins < 2 {
        return Err(AutoError::Unsuitable(format!("profile needs at least 2 bins (got {})", opts.bins)));
    }
    if opts.bins > MAX_BINS {
        return Err(AutoError::TooLarge(format!("{} bins (limit {MAX_BINS})", opts.bins)));
    }
    let Some(frame) = surface_frame(&g.points, &g.tris) else {
        return Err(AutoError::Unsuitable(format!("no usable triangles among {} vertices; a profile needs a surface", g.points.len())));
    };
    let (axis, axis_source) = match opts.axis {
        Some(a) => match normalize(a).filter(|n| n.iter().all(|c| c.is_finite())) {
            Some(n) => (n, "given"),
            None => return Err(AutoError::Unsuitable("the profile axis must be a finite non-zero vector".into())),
        },
        None => (frame.axes[0], "principal"),
    };
    let (u, v) = basis(axis);
    let proj: Vec<f64> = g.points.iter().map(|p| dot(axis, *p)).collect();
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for t in &g.tris {
        for &i in t {
            lo = lo.min(proj[i as usize]);
            hi = hi.max(proj[i as usize]);
        }
    }
    let span = hi - lo;
    if !(span > 0.0 && span.is_finite()) {
        return Err(AutoError::Unsuitable("the surface is flat along the profile axis; pick another axis".into()));
    }
    let n = opts.bins;
    let w = span / n as f64;
    let height = |i: usize| lo + (i as f64 + 0.5) * w;

    // Slab area and centroid sums; crossing segments per cutting plane.
    let mut area = vec![0.0f64; n];
    let mut csum = vec![[0.0f64; 3]; n];
    let mut cuts: Vec<Cut> = (0..n).map(|_| Cut { segs: Vec::new() }).collect();
    let mut edge_ids: Vec<HashMap<(u32, u32), u32>> = vec![HashMap::new(); n];
    for (ti, t) in g.tris.iter().enumerate() {
        if ti % 4096 == 0 {
            limits.check()?;
        }
        let p = [g.points[t[0] as usize], g.points[t[1] as usize], g.points[t[2] as usize]];
        let s = [proj[t[0] as usize], proj[t[1] as usize], proj[t[2] as usize]];
        let a = triangle_area(p[0], p[1], p[2]);
        let cbin = ((((s[0] + s[1] + s[2]) / 3.0 - lo) / w).floor().max(0.0) as usize).min(n - 1);
        area[cbin] += a;
        csum[cbin] = add(csum[cbin], scale(add(add(p[0], p[1]), p[2]), a / 3.0));
        let (smin, smax) = (s[0].min(s[1]).min(s[2]), s[0].max(s[1]).max(s[2]));
        let first = (((smin - lo) / w - 0.5).floor().max(0.0) as usize).min(n - 1);
        let last = (((smax - lo) / w - 0.5).ceil().max(0.0) as usize).min(n - 1);
        for i in first..=last {
            let h = height(i);
            let above = [s[0] >= h, s[1] >= h, s[2] >= h];
            if above[0] == above[1] && above[1] == above[2] {
                continue;
            }
            let mut ends: Vec<(Vec3, u32)> = Vec::with_capacity(2);
            for (x, y) in [(0usize, 1usize), (1, 2), (2, 0)] {
                if above[x] == above[y] {
                    continue;
                }
                let f = (h - s[x]) / (s[y] - s[x]);
                let q = add(p[x], scale(sub(p[y], p[x]), f));
                let key = (t[x].min(t[y]), t[x].max(t[y]));
                let ids = &mut edge_ids[i];
                let next = ids.len() as u32;
                let id = *ids.entry(key).or_insert(next);
                ends.push((q, id));
            }
            if let [(qa, ia), (qb, ib)] = ends[..] {
                cuts[i].segs.push((qa, qb, ia, ib));
            }
        }
    }

    let mut sections = Vec::with_capacity(n);
    for i in 0..n {
        if i % 16 == 0 {
            limits.check()?;
        }
        sections.push(section(i, height(i), &cuts[i], edge_ids[i].len(), (area[i], csum[i]), (u, v), opts.merge_overlapping));
    }
    let centerline: Vec<Vec3> = sections.iter().filter_map(|s| s.centroid).collect();
    let mut branches = Vec::new();
    for i in 0..n.saturating_sub(1) {
        let (a, b) = (&sections[i], &sections[i + 1]);
        if a.components() > 0 && b.components() > 0 && a.components() != b.components() {
            let (ca, cb) = (a.centroid.unwrap_or_default(), b.centroid.unwrap_or_default());
            branches.push(BranchPoint { between: [i, i + 1], height: 0.5 * (a.height + b.height), position: scale(add(ca, cb), 0.5), from: a.components(), to: b.components() });
        }
    }
    Ok(Profile { axis, u, v, axis_source: axis_source.into(), range: [lo, hi], bin_width: w, sections, centerline, branches })
}

/// `slab` is the slab's (area, area-weighted centroid sum).
fn section(index: usize, height: f64, cut: &Cut, nodes: usize, (area, csum): (f64, Vec3), (u, v): (Vec3, Vec3), merge: bool) -> Section {
    // Loops: union-find over crossed-edge nodes.
    let mut parent: Vec<u32> = (0..nodes as u32).collect();
    for s in &cut.segs {
        union(&mut parent, s.2, s.3);
    }
    // Loop ids in order of first segment.
    let mut loop_of_root: HashMap<u32, usize> = HashMap::new();
    let mut seg_loop = Vec::with_capacity(cut.segs.len());
    for s in &cut.segs {
        let r = find(&mut parent, s.2);
        let next = loop_of_root.len();
        seg_loop.push(*loop_of_root.entry(r).or_insert(next));
    }
    let loops = loop_of_root.len();
    // In-plane bounds per loop, then merge overlapping loops.
    let mut bb = vec![[f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY]; loops];
    for (s, &l) in cut.segs.iter().zip(&seg_loop) {
        for q in [s.0, s.1] {
            let (x, y) = (dot(u, q), dot(v, q));
            let b = &mut bb[l];
            b[0] = b[0].min(x);
            b[1] = b[1].max(x);
            b[2] = b[2].min(y);
            b[3] = b[3].max(y);
        }
    }
    let mut group: Vec<u32> = (0..loops as u32).collect();
    if merge {
        for a in 0..loops {
            for b in a + 1..loops {
                let (p, q) = (bb[a], bb[b]);
                if p[0] <= q[1] && q[0] <= p[1] && p[2] <= q[3] && q[2] <= p[3] {
                    union(&mut group, a as u32, b as u32);
                }
            }
        }
    }
    let mut part_of_root: HashMap<u32, usize> = HashMap::new();
    let mut loop_part = Vec::with_capacity(loops);
    for l in 0..loops {
        let r = find(&mut group, l as u32);
        let next = part_of_root.len();
        loop_part.push(*part_of_root.entry(r).or_insert(next));
    }
    let parts_n = part_of_root.len();
    let mut len = vec![0.0f64; parts_n];
    let mut sum = vec![[0.0f64; 3]; parts_n];
    let mut loops_in = vec![0usize; parts_n];
    for &p in &loop_part {
        loops_in[p] += 1;
    }
    for (s, &l) in cut.segs.iter().zip(&seg_loop) {
        let p = loop_part[l];
        let sl = length(sub(s.1, s.0));
        len[p] += sl;
        sum[p] = add(sum[p], scale(add(s.0, s.1), 0.5 * sl));
    }
    let centroids: Vec<Vec3> = (0..parts_n)
        .map(|p| {
            if len[p] > 0.0 {
                scale(sum[p], 1.0 / len[p])
            } else {
                // Zero-length segments only: use their mean.
                let pts: Vec<Vec3> = cut.segs.iter().zip(&seg_loop).filter(|(_, l)| loop_part[**l] == p).map(|(s, _)| s.0).collect();
                scale(pts.iter().fold([0.0; 3], |a, b| add(a, *b)), 1.0 / pts.len().max(1) as f64)
            }
        })
        .collect();
    let mut rsum = vec![0.0f64; parts_n];
    let mut rmax = vec![0.0f64; parts_n];
    for (s, &l) in cut.segs.iter().zip(&seg_loop) {
        let p = loop_part[l];
        let sl = length(sub(s.1, s.0));
        let mid = scale(add(s.0, s.1), 0.5);
        rsum[p] += sl * length(sub(mid, centroids[p]));
        rmax[p] = rmax[p].max(length(sub(s.0, centroids[p]))).max(length(sub(s.1, centroids[p])));
    }
    let parts: Vec<SectionPart> = (0..parts_n)
        .map(|p| SectionPart { centroid: centroids[p], radius: if len[p] > 0.0 { rsum[p] / len[p] } else { 0.0 }, max_radius: rmax[p], perimeter: len[p], loops: loops_in[p] })
        .collect();
    let extent = if loops == 0 {
        [0.0, 0.0]
    } else {
        let (x0, x1, y0, y1) = bb.iter().fold((f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY), |a, b| (a.0.min(b[0]), a.1.max(b[1]), a.2.min(b[2]), a.3.max(b[3])));
        [x1 - x0, y1 - y0]
    };
    let total_len: f64 = len.iter().sum();
    let centroid = if area > 0.0 {
        Some(scale(csum, 1.0 / area))
    } else if total_len > 0.0 {
        Some(scale(sum.iter().fold([0.0; 3], |a, b| add(a, *b)), 1.0 / total_len))
    } else {
        None
    };
    Section { index, height, centroid, area, extent, radius: parts.iter().map(|p| p.radius).fold(0.0, f64::max), parts, loops }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{self, TriMesh, scene_of};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn run(m: TriMesh, opts: &ProfileOptions) -> Profile {
        profile(&scene_of(vec![m]), None, opts, &Limits::default()).unwrap()
    }

    #[test]
    fn tube_profile_is_a_straight_centerline_of_constant_radius() {
        let p = run(TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.3, 21, 24), &ProfileOptions { bins: 10, ..Default::default() });
        assert!((dot(p.axis, [0.0, 1.0, 0.0]) - 1.0).abs() < 1e-9 && p.axis_source == "principal");
        assert_eq!(p.sections.len(), 10);
        assert_eq!(p.centerline.len(), 10);
        assert!(p.branches.is_empty(), "{:?}", p.branches);
        for s in &p.sections {
            assert_eq!(s.components(), 1);
            let c = s.centroid.unwrap();
            assert!(c[0].abs() < 1e-6 && c[2].abs() < 1e-6, "{c:?}");
            // Polygon of 24 sides: mean radius slightly below 0.3.
            assert!((s.parts[0].radius - 0.3).abs() < 0.01, "{}", s.parts[0].radius);
            assert!((s.extent[0] - 0.6).abs() < 0.02 && (s.extent[1] - 0.6).abs() < 0.02, "{:?}", s.extent);
        }
        assert!((p.range[0] - 0.0).abs() < 1e-6 && (p.range[1] - 2.0).abs() < 1e-6);
        // Heights are increasing, slab centres.
        assert!((p.sections[0].height - 0.1).abs() < 1e-6);
    }

    #[test]
    fn y_shape_has_a_branch_near_the_junction() {
        let p = run(testmesh::y_shape(3), &ProfileOptions { axis: Some([0.0, 2.0, 0.0]), bins: 36, ..Default::default() });
        assert_eq!(p.axis_source, "given");
        assert_eq!(p.sections[2].components(), 1);
        assert_eq!(p.sections.last().unwrap().components(), 2);
        let forks: Vec<&BranchPoint> = p.branches.iter().filter(|b| b.from == 1 && b.to == 2).collect();
        assert_eq!(forks.len(), 1, "{:?}", p.branches);
        let b = forks[0];
        assert!(b.height > 0.95 && b.height < 1.35, "{b:?}");
        assert!(b.position[0].abs() < 0.05, "{b:?}");
        // Above the fork the two parts are left and right.
        let top = p.sections.last().unwrap();
        let xs: Vec<f64> = top.parts.iter().map(|q| q.centroid[0]).collect();
        assert!(xs.iter().any(|x| *x < -0.3) && xs.iter().any(|x| *x > 0.3), "{xs:?}");
        // Without merging, the ball and stem/branch starts count separately
        // near the junction.
        let raw = run(testmesh::y_shape(3), &ProfileOptions { axis: Some([0.0, 1.0, 0.0]), bins: 36, merge_overlapping: false });
        assert!(raw.sections.iter().any(|s| s.components() >= 3), "{:?}", raw.sections.iter().map(|s| s.components()).collect::<Vec<_>>());
    }

    #[test]
    fn humanoid_legs_fork_below_the_pelvis() {
        let p = run(testmesh::humanoid(3), &ProfileOptions { axis: Some([0.0, 1.0, 0.0]), bins: 24, ..Default::default() });
        // Low slabs cut two legs (feet pushed into them merge), the torso one.
        let at = |y: f64| p.sections.iter().min_by(|a, b| (a.height - y).abs().total_cmp(&(b.height - y).abs())).unwrap();
        assert_eq!(at(0.5).components(), 2);
        assert_eq!(at(1.2).components(), 1);
        assert!(p.branches.iter().any(|b| b.from == 2 && b.to == 1 && b.height > 0.8 && b.height < 1.0), "{:?}", p.branches);
    }

    #[test]
    fn options_and_bad_input() {
        let l = Limits::default();
        let s = scene_of(vec![TriMesh::cuboid([0.0; 3], [1.0; 3])]);
        assert!(matches!(profile(&s, None, &ProfileOptions { bins: 1, ..Default::default() }, &l), Err(AutoError::Unsuitable(_))));
        assert!(matches!(profile(&s, None, &ProfileOptions { bins: MAX_BINS + 1, ..Default::default() }, &l), Err(AutoError::TooLarge(_))));
        assert!(matches!(profile(&s, None, &ProfileOptions { axis: Some([0.0; 3]), ..Default::default() }, &l), Err(AutoError::Unsuitable(_))));
        assert!(matches!(profile(&s, None, &ProfileOptions { axis: Some([f64::NAN, 1.0, 0.0]), ..Default::default() }, &l), Err(AutoError::Unsuitable(_))));
        // A flat quad along its normal has no extent.
        let quad = TriMesh { positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]], indices: vec![0, 1, 2, 0, 2, 3] };
        assert!(matches!(profile(&scene_of(vec![quad.clone()]), None, &ProfileOptions { axis: Some([0.0, 0.0, 1.0]), ..Default::default() }, &l), Err(AutoError::Unsuitable(m)) if m.contains("flat")));
        // An open quad along X: one open "loop" (a segment) per slab.
        let q = profile(&scene_of(vec![quad]), None, &ProfileOptions { axis: Some([1.0, 0.0, 0.0]), bins: 4, ..Default::default() }, &l).unwrap();
        assert!(q.sections.iter().all(|s| s.components() == 1 && (s.parts[0].perimeter - 1.0).abs() < 1e-9));
        assert_eq!(profile(&IrScene::default(), None, &ProfileOptions::default(), &l), Err(AutoError::NoMesh));
        assert!(matches!(profile(&scene_of(vec![testmesh::point_cloud(9)]), None, &ProfileOptions::default(), &l), Err(AutoError::Unsuitable(_))));
        // Planes through vertices: the cube's mid plane hits no vertex but a
        // 2-bin cut of an 8-vertex box at y=0 must still be one clean loop.
        let c = profile(&s, None, &ProfileOptions { axis: Some([0.0, 1.0, 0.0]), bins: 3, ..Default::default() }, &l).unwrap();
        assert!(c.sections.iter().all(|s| s.components() == 1 && s.loops == 1 && (s.parts[0].perimeter - 8.0).abs() < 1e-9), "{:?}", c.sections);
    }

    #[test]
    fn cancellation_and_determinism() {
        let s = scene_of(vec![testmesh::y_shape(2), testmesh::asymmetric()]);
        let flag = Arc::new(AtomicBool::new(true));
        assert_eq!(profile(&s, None, &ProfileOptions::default(), &Limits { cancel: Some(flag), ..Default::default() }), Err(AutoError::Cancelled));
        let a = profile(&s, None, &ProfileOptions::default(), &Limits::default()).unwrap();
        let b = profile(&s, None, &ProfileOptions::default(), &Limits::default()).unwrap();
        let (ja, jb) = (serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
        assert_eq!(ja, jb);
        assert_eq!(serde_json::from_str::<Profile>(&ja).unwrap(), a);
    }
}
