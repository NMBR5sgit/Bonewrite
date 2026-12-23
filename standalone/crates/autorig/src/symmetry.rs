//! Mirror-plane detection (spec §11.1 symmetry detection, §11.2 "identify
//! likely left/right symmetry"; ADR-0030).
//!
//! 1. **Candidates**: planes through the area-weighted centroid with normal
//!    along world X, Y, Z and each principal axis (near-duplicates, within
//!    0.5°, are dropped; the earlier one is kept).
//! 2. **Score** (mirror residual): reflect a deterministic sample of surface
//!    vertices through the plane and measure the distance `d` from each
//!    reflection to the nearest surface point (triangle BVH). With `D` the
//!    bounding-box diagonal: `residual = RMS(min(d, 0.1·D)) / D`,
//!    `matched_fraction = share of samples with d ≤ tolerance·D`.
//! 3. **Refine** the best candidate by ICP on the plane: pair each sample `s`
//!    with the surface point `q` nearest its reflection; the new normal is
//!    the dominant direction of the differences `s − q` (largest eigenvector
//!    of `Σ (s−q)(s−q)ᵀ`, sign kept), the offset the mean of `n·(s+q)/2`. A
//!    step is kept only if it lowers the residual, so refining never makes
//!    the plane worse. Fixed iteration count: deterministic.
//! 4. **Snap**: a plane within `snap_degrees` of a world axis is replaced by
//!    the axis-aligned plane when that costs at most 5 % residual (reported).
//! 5. **Confidence** `= clamp(1 − residual / 0.02, 0, 1) · matched² · a`,
//!    where `a = 0.7` when another candidate at more than 30° is almost as
//!    good (ambiguous: e.g. a box, or a figure also front/back symmetric),
//!    else 1.

use crate::analysis::{Bounds, WorldGeometry, surface_frame, world_geometry};
use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewPlane, Proposal, ProposalKind};
use bw_core::Cmd;
use bw_ir::{IrScene, SymmetrySettings};
use bw_math::{Vec3, add, dot, normalize, scale, sub};
use bw_skinning::rigid::eigen_sym3;
use bw_skinning::spatial::closest_point_triangle;
use serde::{Deserialize, Serialize};

/// Residual (fraction of the diagonal) at which the residual factor of the
/// confidence reaches zero.
pub const RESIDUAL_ZERO: f64 = 0.02;
/// Distances are capped at this fraction of the diagonal before the RMS,
/// so one far outlier cannot dominate.
pub const DISTANCE_CAP: f64 = 0.1;
/// Confidence factor for an ambiguous plane.
pub const AMBIGUITY_FACTOR: f64 = 0.7;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymmetryOptions {
    /// Most vertices reflected per score (also capped by
    /// `Limits::max_vertices`).
    pub samples: usize,
    /// A reflected sample within `tolerance · diagonal` of the surface
    /// counts as matched.
    pub tolerance: f64,
    /// ICP refinement iterations (0 = keep the best candidate as is).
    pub iterations: usize,
    /// Snap to a world-axis plane within this many degrees.
    pub snap_degrees: f64,
}

impl Default for SymmetryOptions {
    fn default() -> Self {
        Self { samples: 1500, tolerance: 0.01, iterations: 6, snap_degrees: 1.0 }
    }
}

/// The detected plane and how well the mesh mirrors through it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymmetryResult {
    /// Unit normal (largest component positive), `normal · p = offset`.
    pub plane: PreviewPlane,
    /// RMS mirror distance / bounding-box diagonal (see module docs).
    pub residual: f64,
    /// Share of samples whose reflection lies on the surface.
    pub matched_fraction: f64,
    /// 0..=1, formula in the module docs.
    pub confidence: f64,
    /// Every evaluated candidate and its residual, in evaluation order.
    pub candidates: Vec<(PreviewPlane, f64)>,
    /// Name of each candidate ("world X", "principal 1", ...).
    pub candidate_labels: Vec<String>,
    /// Best candidate more than 30° from `plane`, if any.
    pub runner_up: Option<(PreviewPlane, f64)>,
    pub ambiguous: bool,
    /// Angle from `plane` to the nearest world axis plane, degrees.
    pub axis_angle_deg: f64,
    /// Index (0 = X) of the world axis the plane was snapped to.
    pub snapped_to: Option<usize>,
    /// ICP steps that improved the residual.
    pub refined_steps: usize,
    pub samples: usize,
    pub diagonal: f64,
    pub centroid: Vec3,
    pub evidence: Vec<String>,
    pub warnings: Vec<String>,
}

fn reflect(p: Vec3, pl: &PreviewPlane) -> Vec3 {
    sub(p, scale(pl.normal, 2.0 * (dot(pl.normal, p) - pl.offset)))
}

fn canonical(n: Vec3, offset: f64) -> PreviewPlane {
    let k = (0..3).fold(0, |best, i| if n[i].abs() > n[best].abs() + 1e-12 { i } else { best });
    if n[k] < 0.0 { PreviewPlane { normal: scale(n, -1.0), offset: -offset } } else { PreviewPlane { normal: n, offset } }
}

fn angle_deg(a: Vec3, b: Vec3) -> f64 {
    dot(a, b).abs().min(1.0).acos().to_degrees()
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `k` of `items`, spread by a full-cycle stride (≈ golden ratio of the
/// length, coprime with it), so regular meshes do not alias. Deterministic.
pub fn spread_sample<T: Copy>(items: &[T], k: usize) -> Vec<T> {
    let n = items.len();
    if k >= n {
        return items.to_vec();
    }
    let mut step = ((n as f64 * 0.618_033_988_749_895) as usize).max(1);
    while gcd(step, n) != 1 {
        step += 1;
    }
    (0..k).map(|i| items[(i * step) % n]).collect()
}

/// Morton-ordered (linear) BVH for capped closest-point queries. It gives
/// the same distances as `bw_skinning::spatial::TriBvh::closest` (ties go
/// to the lowest triangle index) but builds with one sort instead of one
/// per level: ~0.3 s instead of ~5 s for 400k triangles in a debug build.
struct SurfaceIndex<'a> {
    points: &'a [Vec3],
    tris: &'a [[u32; 3]],
    order: Vec<u32>,
    nodes: Vec<LNode>,
}

#[derive(Clone, Copy)]
struct LNode {
    lo: Vec3,
    hi: Vec3,
    /// Inner: children; leaf: `count > 0` triangles from `start` in `order`.
    left: u32,
    right: u32,
    start: u32,
    count: u32,
}

fn spread_bits(v: u32) -> u32 {
    let mut x = v & 0x3ff;
    x = (x | (x << 16)) & 0x0300_00ff;
    x = (x | (x << 8)) & 0x0300_f00f;
    x = (x | (x << 4)) & 0x030c_30c3;
    x = (x | (x << 2)) & 0x0924_9249;
    x
}

fn box_dist2(lo: Vec3, hi: Vec3, p: Vec3) -> f64 {
    let mut d = 0.0;
    for k in 0..3 {
        let v = (lo[k] - p[k]).max(p[k] - hi[k]).max(0.0);
        d += v * v;
    }
    d
}

impl<'a> SurfaceIndex<'a> {
    const LEAF: usize = 4;

    fn new(points: &'a [Vec3], tris: &'a [[u32; 3]]) -> Self {
        let cent: Vec<Vec3> = tris.iter().map(|t| scale(add(add(points[t[0] as usize], points[t[1] as usize]), points[t[2] as usize]), 1.0 / 3.0)).collect();
        let b = Bounds::of(cent.iter().copied());
        let ext = b.size().map(|e| if e > 0.0 { e } else { 1.0 });
        let mut keys: Vec<u64> = cent
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let q = |k: usize| (((c[k] - b.min[k]) / ext[k]) * 1023.0).clamp(0.0, 1023.0) as u32;
                let code = spread_bits(q(0)) | (spread_bits(q(1)) << 1) | (spread_bits(q(2)) << 2);
                ((code as u64) << 32) | i as u64
            })
            .collect();
        keys.sort_unstable();
        let order: Vec<u32> = keys.iter().map(|k| (*k & 0xffff_ffff) as u32).collect();
        let mut s = Self { points, tris, order, nodes: Vec::new() };
        if !tris.is_empty() {
            s.build(0, tris.len());
        }
        s
    }

    fn build(&mut self, start: usize, end: usize) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(LNode { lo: [0.0; 3], hi: [0.0; 3], left: 0, right: 0, start: start as u32, count: (end - start) as u32 });
        let (lo, hi) = if end - start <= Self::LEAF {
            let pts = self.order[start..end].iter().flat_map(|&t| self.tris[t as usize].map(|v| self.points[v as usize]));
            let b = Bounds::of(pts);
            (b.min, b.max)
        } else {
            let mid = (start + end) / 2;
            let l = self.build(start, mid);
            let r = self.build(mid, end);
            let (a, c) = (self.nodes[l as usize], self.nodes[r as usize]);
            let n = &mut self.nodes[id as usize];
            n.left = l;
            n.right = r;
            n.count = 0;
            ([a.lo[0].min(c.lo[0]), a.lo[1].min(c.lo[1]), a.lo[2].min(c.lo[2])], [a.hi[0].max(c.hi[0]), a.hi[1].max(c.hi[1]), a.hi[2].max(c.hi[2])])
        };
        let n = &mut self.nodes[id as usize];
        n.lo = lo;
        n.hi = hi;
        id
    }

    /// Closest surface point within `max` of `p`: `(point, distance)`.
    fn closest(&self, p: Vec3, max: f64) -> Option<(Vec3, f64)> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut best: Option<(u32, Vec3, f64)> = None;
        let mut bound = max * max;
        let mut stack = vec![0u32];
        while let Some(i) = stack.pop() {
            let n = self.nodes[i as usize];
            if box_dist2(n.lo, n.hi, p) > bound {
                continue;
            }
            if n.count == 0 {
                let (l, r) = (self.nodes[n.left as usize], self.nodes[n.right as usize]);
                // Nearer child last, so it is visited first.
                if box_dist2(l.lo, l.hi, p) <= box_dist2(r.lo, r.hi, p) {
                    stack.push(n.right);
                    stack.push(n.left);
                } else {
                    stack.push(n.left);
                    stack.push(n.right);
                }
                continue;
            }
            for &t in &self.order[n.start as usize..(n.start + n.count) as usize] {
                let [a, b, c] = self.tris[t as usize].map(|v| self.points[v as usize]);
                let (q, _) = closest_point_triangle(p, a, b, c);
                let d = sub(p, q);
                let d2 = dot(d, d);
                if d2 <= bound && best.is_none_or(|(bt, _, bd)| d2 < bd || (d2 == bd && t < bt)) {
                    best = Some((t, q, d2));
                    bound = d2;
                }
            }
        }
        best.map(|(_, q, d2)| (q, d2.sqrt()))
    }
}

struct Scorer<'a> {
    bvh: &'a SurfaceIndex<'a>,
    samples: &'a [Vec3],
    diag: f64,
    tol: f64,
    limits: &'a Limits,
}

impl Scorer<'_> {
    /// `(residual, matched_fraction)`.
    fn score(&self, pl: &PreviewPlane) -> Result<(f64, f64), AutoError> {
        let cap = DISTANCE_CAP * self.diag;
        let (mut sum, mut matched) = (0.0, 0usize);
        for (k, s) in self.samples.iter().enumerate() {
            if k % 256 == 0 {
                self.limits.check()?;
            }
            let d = self.bvh.closest(reflect(*s, pl), cap).map_or(cap, |c| c.1).min(cap);
            sum += d * d;
            if d <= self.tol * self.diag {
                matched += 1;
            }
        }
        let n = self.samples.len().max(1) as f64;
        Ok(((sum / n).sqrt() / self.diag, matched as f64 / n))
    }

    /// One ICP step from `pl`; `None` when too few pairs.
    fn step(&self, pl: &PreviewPlane) -> Result<Option<PreviewPlane>, AutoError> {
        let gate = 5.0 * self.tol * self.diag;
        let mut m = [[0.0f64; 3]; 3];
        let mut mids = Vec::with_capacity(self.samples.len());
        for (k, s) in self.samples.iter().enumerate() {
            if k % 256 == 0 {
                self.limits.check()?;
            }
            let Some((q, _)) = self.bvh.closest(reflect(*s, pl), gate) else { continue };
            let diff = sub(*s, q);
            for (i, row) in m.iter_mut().enumerate() {
                for (j, x) in row.iter_mut().enumerate() {
                    *x += diff[i] * diff[j];
                }
            }
            mids.push(scale(add(*s, q), 0.5));
        }
        if mids.len() < 8 {
            return Ok(None);
        }
        let (vals, vecs) = eigen_sym3(m);
        if vals[0].is_nan() || vals[0] <= 0.0 {
            return Ok(None);
        }
        let mut n = vecs[0];
        if dot(n, pl.normal) < 0.0 {
            n = scale(n, -1.0);
        }
        let Some(n) = normalize(n) else { return Ok(None) };
        let offset = mids.iter().map(|p| dot(n, *p)).sum::<f64>() / mids.len() as f64;
        Ok(Some(canonical(n, offset)))
    }
}

/// Detect the mirror plane of `meshes` (by id; `None` = every visible mesh).
pub fn detect_symmetry(scene: &IrScene, meshes: Option<&[u32]>, opts: &SymmetryOptions, limits: &Limits) -> Result<SymmetryResult, AutoError> {
    let g = world_geometry(scene, meshes, limits)?;
    detect_symmetry_in(&g, opts, limits)
}

/// [`detect_symmetry`] on gathered geometry.
pub fn detect_symmetry_in(g: &WorldGeometry, opts: &SymmetryOptions, limits: &Limits) -> Result<SymmetryResult, AutoError> {
    limits.check()?;
    if !(opts.tolerance > 0.0 && opts.tolerance.is_finite()) || opts.samples == 0 || !opts.snap_degrees.is_finite() {
        return Err(AutoError::Unsuitable("symmetry options need samples > 0, a positive tolerance and a finite snap angle".into()));
    }
    let Some(frame) = surface_frame(&g.points, &g.tris) else {
        return Err(AutoError::Unsuitable(if g.points.is_empty() {
            "no vertices to mirror".into()
        } else {
            format!("point cloud or degenerate mesh: {} vertices but no usable triangles; symmetry needs a surface", g.points.len())
        }));
    };
    let used = g.surface_points();
    let diag = Bounds::of(used.iter().map(|&i| g.points[i as usize])).diagonal();
    if !(diag > 0.0 && diag.is_finite()) {
        return Err(AutoError::Unsuitable("the mesh has no extent".into()));
    }
    let k = opts.samples.min(limits.max_vertices).max(1);
    let samples: Vec<Vec3> = spread_sample(&used, k).into_iter().map(|i| g.points[i as usize]).collect();
    limits.check()?;
    let bvh = SurfaceIndex::new(&g.points, &g.tris);
    limits.check()?;
    let sc = Scorer { bvh: &bvh, samples: &samples, diag, tol: opts.tolerance, limits };
    let c = frame.centroid;

    // 1–2. Candidates and scores.
    let world = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mut normals: Vec<(String, Vec3)> = Vec::new();
    for (i, n) in world.iter().enumerate() {
        normals.push((format!("world {}", ["X", "Y", "Z"][i]), *n));
    }
    for (i, n) in frame.axes.iter().enumerate() {
        if normals.iter().all(|(_, m)| angle_deg(*m, *n) > 0.5) {
            normals.push((format!("principal {}", i + 1), *n));
        }
    }
    let mut candidates = Vec::new();
    let mut labels = Vec::new();
    let mut matched = Vec::new();
    for (label, n) in normals {
        let pl = canonical(n, dot(n, c));
        let (r, m) = sc.score(&pl)?;
        candidates.push((pl, r));
        matched.push(m);
        labels.push(label);
    }
    let best_i = (0..candidates.len()).min_by(|&a, &b| candidates[a].1.total_cmp(&candidates[b].1).then(a.cmp(&b))).unwrap_or(0);
    let (mut plane, mut residual) = candidates[best_i];
    let mut matched_fraction = matched[best_i];
    let mut evidence = vec![format!("best of {} candidate planes: {} (residual {:.4})", candidates.len(), labels[best_i], residual)];

    // 3. ICP refinement.
    let mut refined_steps = 0;
    for _ in 0..opts.iterations {
        let Some(next) = sc.step(&plane)? else { break };
        let (r, m) = sc.score(&next)?;
        if r < residual - 1e-12 {
            (plane, residual, matched_fraction) = (next, r, m);
            refined_steps += 1;
        } else {
            break;
        }
    }
    if refined_steps > 0 {
        evidence.push(format!("refined in {refined_steps} ICP step(s) to residual {residual:.4}"));
    }

    // 4. Snap to a world axis.
    let nearest_axis = (0..3).max_by(|&a, &b| plane.normal[a].abs().total_cmp(&plane.normal[b].abs()).then(b.cmp(&a))).unwrap_or(0);
    let mut axis_angle_deg = angle_deg(plane.normal, world[nearest_axis]);
    let mut snapped_to = None;
    if plane.normal != world[nearest_axis] && axis_angle_deg <= opts.snap_degrees {
        let e = world[nearest_axis];
        // The point of the plane nearest the centroid stays on it.
        let p0 = sub(c, scale(plane.normal, dot(plane.normal, c) - plane.offset));
        let snapped = PreviewPlane { normal: e, offset: dot(e, p0) };
        let (r, m) = sc.score(&snapped)?;
        if r <= residual * 1.05 + 1e-9 {
            evidence.push(format!("snapped to the world {} plane ({axis_angle_deg:.3}° away, residual {r:.4})", ["X", "Y", "Z"][nearest_axis]));
            (plane, residual, matched_fraction) = (snapped, r, m);
            snapped_to = Some(nearest_axis);
            axis_angle_deg = 0.0;
        }
    }

    // 5. Ambiguity and confidence.
    let runner_up = candidates.iter().enumerate().filter(|(_, (p, _))| angle_deg(p.normal, plane.normal) > 30.0).min_by(|a, b| a.1.1.total_cmp(&b.1.1).then(a.0.cmp(&b.0))).map(|(i, x)| (i, *x));
    let ambiguous = runner_up.is_some_and(|(i, (_, r))| r <= (2.0 * residual).max(0.002) && matched[i] >= 0.9);
    let residual_factor = (1.0 - residual / RESIDUAL_ZERO).clamp(0.0, 1.0);
    let confidence = residual_factor * matched_fraction * matched_fraction * if ambiguous { AMBIGUITY_FACTOR } else { 1.0 };
    evidence.push(format!("{:.0}% of {} sampled vertices mirror onto the surface (within {:.1}% of the size)", matched_fraction * 100.0, samples.len(), opts.tolerance * 100.0));

    let mut warnings = Vec::new();
    if confidence < crate::Confidence::MEDIUM {
        warnings.push(format!(
            "the mesh does not look mirror-symmetric (residual {:.1}% of its size, {:.0}% matched); check the plane or set it manually",
            residual * 100.0,
            matched_fraction * 100.0
        ));
    } else if matched_fraction < 0.95 {
        warnings.push(format!("{:.0}% of the sampled vertices have no mirror partner (asymmetric props or pose)", (1.0 - matched_fraction) * 100.0));
    }
    if let Some((i, (p, r))) = runner_up
        && ambiguous
    {
        warnings.push(format!("also nearly symmetric about the {} plane (normal {:.3?}, residual {r:.4}); make sure this is the left/right plane", labels[i], p.normal));
    }
    if axis_angle_deg > opts.snap_degrees {
        warnings.push(format!("the plane is {axis_angle_deg:.1}° from the nearest world axis; mirror tools use the exact plane, the rig panel's axis buttons show X/Y/Z only"));
    }
    Ok(SymmetryResult {
        plane,
        residual,
        matched_fraction,
        confidence,
        candidates,
        candidate_labels: labels,
        runner_up: runner_up.map(|x| x.1),
        ambiguous,
        axis_angle_deg,
        snapped_to,
        refined_steps,
        samples: samples.len(),
        diagonal: diag,
        centroid: c,
        evidence,
        warnings,
    })
}

impl SymmetryResult {
    /// The proposal: `Cmd::SetSymmetry` with this plane, keeping the
    /// current pairing tolerance and linked-editing flag.
    pub fn proposal(&self, current: &SymmetrySettings) -> Proposal {
        let n = self.plane.normal;
        let label = match self.snapped_to.or_else(|| (self.axis_angle_deg == 0.0).then(|| (0..3).find(|&k| n[k] == 1.0)).flatten()) {
            Some(k) => format!("Mirror plane {} = {:.4}", ["X", "Y", "Z"][k], self.plane.offset),
            None => format!("Mirror plane normal ({:.3}, {:.3}, {:.3}), offset {:.4}", n[0], n[1], n[2], self.plane.offset),
        };
        let mut metrics = vec![
            Metric::new("symmetry.residual", self.residual, "", "RMS mirror distance / bounding-box diagonal"),
            Metric::new("symmetry.matched_fraction", self.matched_fraction, "", "share of sampled vertices whose reflection lies on the surface"),
            Metric::new("symmetry.samples", self.samples as f64, "", "vertices reflected"),
            Metric::new("symmetry.axis_angle", self.axis_angle_deg, "deg", "angle to the nearest world axis plane"),
            Metric::new("symmetry.refined_steps", self.refined_steps as f64, "", "ICP steps that improved the plane"),
            Metric::new("symmetry.diagonal", self.diagonal, "m", "bounding-box diagonal"),
        ];
        if let Some((_, r)) = self.runner_up {
            metrics.push(Metric::new("symmetry.runner_up_residual", r, "", "best other plane (more than 30° away)"));
        }
        Proposal {
            id: "symmetry.plane".into(),
            kind: ProposalKind::Symmetry,
            label,
            confidence: self.confidence,
            metrics,
            evidence: self.evidence.clone(),
            warnings: self.warnings.clone(),
            preview: Preview { plane: Some(self.plane), points: vec![("centroid".into(), self.centroid)], ..Default::default() },
            cmd: Cmd::SetSymmetry { settings: SymmetrySettings { normal: n, offset: self.plane.offset, ..current.clone() } },
        }
    }
}

/// Detect and propose in one call, with default options.
pub fn symmetry_proposal(scene: &IrScene, meshes: Option<&[u32]>, limits: &Limits) -> Result<Proposal, AutoError> {
    Ok(detect_symmetry(scene, meshes, &SymmetryOptions::default(), limits)?.proposal(&scene.rig.symmetry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Confidence;
    use crate::testmesh::{self, TriMesh, rotation_y, scene_of};
    use bw_math::Trs;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn detect(m: TriMesh) -> SymmetryResult {
        detect_symmetry(&scene_of(vec![m]), None, &SymmetryOptions::default(), &Limits::default()).unwrap()
    }

    #[test]
    fn humanoid_plane_is_x_with_high_confidence() {
        let r = detect(testmesh::humanoid(4));
        assert!(angle_deg(r.plane.normal, [1.0, 0.0, 0.0]) < 0.5, "{r:#?}");
        assert!(r.plane.offset.abs() < 1e-3, "{}", r.plane.offset);
        assert!(r.residual < 0.002 && r.matched_fraction > 0.97, "{} {}", r.residual, r.matched_fraction);
        assert!(r.confidence >= Confidence::HIGH && !r.ambiguous, "{r:#?}");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.candidates.len(), r.candidate_labels.len());
        // Front/back is clearly worse (feet and nose).
        let z = r.candidates[2].1;
        assert!(z > 5.0 * r.residual.max(1e-4), "{:?}", r.candidates);
    }

    #[test]
    fn plane_follows_a_moved_and_rotated_model() {
        let m = testmesh::humanoid(4).transformed(&Trs { t: [2.0, 0.0, -1.0], ..Trs::IDENTITY }.to_mat4()).transformed(&rotation_y(30.0));
        let r = detect(m);
        // Rotating +30° about Y takes the X axis to (cos30, 0, -sin30).
        let expect = [30f64.to_radians().cos(), 0.0, -30f64.to_radians().sin()];
        assert!(angle_deg(r.plane.normal, expect) < 0.5, "{r:#?}");
        // The plane passes through the moved centre line.
        let c = bw_math::mat4_transform_point(&rotation_y(30.0), [2.0, 1.0, -1.0]);
        assert!((dot(r.plane.normal, c) - r.plane.offset).abs() < 5e-3);
        assert!(r.confidence >= Confidence::HIGH, "{r:#?}");
        assert!(r.snapped_to.is_none() && (r.axis_angle_deg - 30.0).abs() < 0.5);
        assert!(r.warnings.iter().any(|w| w.contains("from the nearest world axis")), "{:?}", r.warnings);
        // The same rotation applied by the node, not the vertices.
        let mut s = scene_of(vec![testmesh::humanoid(4)]);
        s.nodes[0].local = Trs { r: bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], 30f64.to_radians()), ..Trs::IDENTITY };
        let r2 = detect_symmetry(&s, None, &SymmetryOptions::default(), &Limits::default()).unwrap();
        assert!(angle_deg(r2.plane.normal, expect) < 0.5);
    }

    #[test]
    fn icp_refines_a_slightly_tilted_model_and_snaps_near_axes() {
        // 7° about Y: no candidate is exact (world X is 7° off, principal
        // axes are tilted by the asymmetric feet), refinement must recover.
        let r = detect(testmesh::humanoid(4).transformed(&rotation_y(7.0)));
        let expect = [7f64.to_radians().cos(), 0.0, -7f64.to_radians().sin()];
        assert!(angle_deg(r.plane.normal, expect) < 0.3, "{r:#?}");
        assert!(r.confidence >= Confidence::HIGH);
        // A model really turned by 0.4° is not snapped: snapping would cost
        // residual, and the mirror must follow the mesh.
        let r = detect(testmesh::humanoid(4).transformed(&rotation_y(0.4)));
        assert_eq!(r.snapped_to, None, "{r:#?}");
        assert!(angle_deg(r.plane.normal, [0.4f64.to_radians().cos(), 0.0, -0.4f64.to_radians().sin()]) < 0.1);
        // Numerical noise around an exact axis is snapped away, and said so.
        let r = detect(testmesh::humanoid(4).translated([0.25, 0.0, 0.0]));
        assert_eq!(r.plane.normal, [1.0, 0.0, 0.0], "{r:#?}");
        if r.snapped_to.is_some() {
            assert!(r.evidence.iter().any(|e| e.contains("snapped to the world X plane")));
        }
    }

    #[test]
    fn asymmetric_mesh_gets_low_confidence_and_a_warning() {
        let r = detect(testmesh::asymmetric());
        assert!(r.confidence < Confidence::MEDIUM, "{r:#?}");
        assert!(r.warnings.iter().any(|w| w.contains("does not look mirror-symmetric")), "{:?}", r.warnings);
        let p = r.proposal(&SymmetrySettings::default());
        assert_eq!(p.level(), Confidence::Low);
        assert!(!p.warnings.is_empty());
    }

    #[test]
    fn a_box_is_ambiguous_not_confident() {
        let r = detect(TriMesh::cuboid([0.0; 3], [1.0, 0.8, 0.6]));
        assert!(r.ambiguous && r.residual < 1e-6, "{r:#?}");
        assert!(r.confidence <= AMBIGUITY_FACTOR + 1e-12);
        assert!(r.warnings.iter().any(|w| w.contains("also nearly symmetric")));
    }

    #[test]
    fn proposal_applies_as_one_set_symmetry_and_undoes() {
        let mut m = testmesh::humanoid(3);
        m = m.translated([0.25, 0.0, 0.0]);
        let mut s = scene_of(vec![m]);
        s.rig.symmetry.tolerance = 0.01;
        s.rig.symmetry.linked = true;
        let p = symmetry_proposal(&s, None, &Limits::default()).unwrap();
        assert_eq!(p.kind, ProposalKind::Symmetry);
        assert!(p.label.starts_with("Mirror plane X = 0.25"), "{}", p.label);
        assert!(p.metric("symmetry.residual").is_some() && p.metric("symmetry.matched_fraction").is_some());
        assert!(p.preview.plane.is_some());
        let before = s.clone();
        let inverse = p.cmd.clone().apply(&mut s).unwrap();
        assert_eq!(s.rig.symmetry.normal, [1.0, 0.0, 0.0]);
        assert!((s.rig.symmetry.offset - 0.25).abs() < 1e-3);
        assert!(s.rig.symmetry.linked && s.rig.symmetry.tolerance == 0.01, "pairing settings kept");
        inverse.apply(&mut s).unwrap();
        assert_eq!(s, before);
    }

    #[test]
    fn bad_input_fails_with_reasons() {
        let l = Limits::default();
        let o = SymmetryOptions::default();
        assert_eq!(detect_symmetry(&IrScene::default(), None, &o, &l), Err(AutoError::NoMesh));
        assert!(matches!(detect_symmetry(&scene_of(vec![testmesh::point_cloud(30)]), None, &o, &l), Err(AutoError::Unsuitable(m)) if m.contains("point cloud")));
        assert!(matches!(detect_symmetry(&scene_of(vec![testmesh::degenerate()]), None, &o, &l), Err(AutoError::Unsuitable(_))));
        let bad = SymmetryOptions { tolerance: 0.0, ..Default::default() };
        assert!(matches!(detect_symmetry(&scene_of(vec![testmesh::humanoid(1)]), None, &bad, &l), Err(AutoError::Unsuitable(_))));
        // Non-manifold input still works (it is a surface).
        assert!(detect_symmetry(&scene_of(vec![testmesh::non_manifold()]), None, &o, &l).is_ok());
    }

    #[test]
    fn cancellation_and_determinism() {
        let s = scene_of(vec![testmesh::humanoid(3).transformed(&rotation_y(12.0))]);
        let flag = Arc::new(AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(detect_symmetry(&s, None, &SymmetryOptions::default(), &l), Err(AutoError::Cancelled));
        let a = detect_symmetry(&s, None, &SymmetryOptions::default(), &Limits::default()).unwrap();
        let b = detect_symmetry(&s, None, &SymmetryOptions::default(), &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
        assert_eq!(a.proposal(&s.rig.symmetry), b.proposal(&s.rig.symmetry));
    }

    #[test]
    fn surface_index_matches_tri_bvh_distances() {
        let g = world_geometry(&scene_of(vec![testmesh::humanoid(2), testmesh::asymmetric()]), None, &Limits::default()).unwrap();
        let ours = SurfaceIndex::new(&g.points, &g.tris);
        let reference = bw_skinning::spatial::TriBvh::new(g.points.clone(), g.tris.clone());
        for i in 0..400 {
            let t = i as f64 * 0.731;
            let p = [1.2 * t.sin(), 0.9 + 0.9 * (1.3 * t).cos(), 0.6 * (0.7 * t).sin()];
            let want = reference.closest(p).unwrap().3;
            let got = ours.closest(p, f64::INFINITY).unwrap().1;
            assert!((want - got).abs() < 1e-12, "{p:?}: {want} vs {got}");
            // Capped: nothing beyond the cap.
            assert_eq!(ours.closest(p, want * 0.5).is_some(), want == 0.0);
        }
        assert!(SurfaceIndex::new(&[], &[]).closest([0.0; 3], 1.0).is_none());
    }

    #[test]
    fn spread_sample_is_a_scattered_subset() {
        let v: Vec<u32> = (0..100).collect();
        let s = spread_sample(&v, 10);
        let mut u = s.clone();
        u.sort_unstable();
        u.dedup();
        assert_eq!(u.len(), 10);
        assert!(s.iter().any(|&x| x > 50) && s.iter().any(|&x| x < 50));
        assert_eq!(spread_sample(&v, 500).len(), 100);
        // A ring structure of 8 does not alias onto one column.
        let cols: std::collections::BTreeSet<u32> = spread_sample(&(0..800).collect::<Vec<u32>>(), 40).iter().map(|x| x % 8).collect();
        assert!(cols.len() >= 6, "{cols:?}");
    }

    #[test]
    fn large_mesh_pipeline_stays_within_sample_caps() {
        // ~200k vertices: gather once, then analyse, mirror and profile
        // (about 3 s in a debug build, mostly welding).
        let s = scene_of(vec![testmesh::humanoid(52).transformed(&rotation_y(-20.0))]);
        let l = Limits::default();
        let g = world_geometry(&s, None, &l).unwrap();
        assert!(g.source_vertices > 195_000);
        let a = crate::analysis::analyze_geometry(&g, &l).unwrap();
        assert_eq!(a.islands, 9);
        let r = detect_symmetry_in(&g, &SymmetryOptions::default(), &l).unwrap();
        assert_eq!(r.samples, SymmetryOptions::default().samples);
        assert!(r.confidence >= Confidence::HIGH, "{r:#?}");
        assert!(angle_deg(r.plane.normal, [20f64.to_radians().cos(), 0.0, 20f64.to_radians().sin()]) < 0.5);
        // The sample cap also honours Limits::max_vertices.
        let small = Limits { max_vertices: 250_000, ..Default::default() };
        let opts = SymmetryOptions { samples: 1_000_000, iterations: 0, ..Default::default() };
        let tiny = Limits { max_vertices: 300, ..small.clone() };
        assert!(matches!(detect_symmetry(&s, None, &opts, &tiny), Err(AutoError::TooLarge(_))));
        let capped = detect_symmetry_in(&g, &SymmetryOptions { samples: 300, iterations: 0, ..Default::default() }, &small).unwrap();
        assert_eq!(capped.samples, 300);
        let p = crate::profile::profile_geometry(&g, &crate::profile::ProfileOptions::default(), &l).unwrap();
        assert_eq!(p.sections.len(), 32);
    }

    #[test]
    #[ignore = "timing probe: cargo test -p bw_autorig -- --ignored --nocapture"]
    fn timing_200k_vertices() {
        // Timing only (wall clock never feeds a result).
        let m = testmesh::humanoid(52);
        let n = m.vertex_count();
        let s = scene_of(vec![m]);
        let l = Limits::default();
        let t0 = std::time::Instant::now();
        let g = world_geometry(&s, None, &l).unwrap();
        let t1 = std::time::Instant::now();
        let a = crate::analysis::analyze_geometry(&g, &l).unwrap();
        let t2 = std::time::Instant::now();
        let r = detect_symmetry_in(&g, &SymmetryOptions::default(), &l).unwrap();
        let t3 = std::time::Instant::now();
        let p = crate::profile::profile_geometry(&g, &crate::profile::ProfileOptions::default(), &l).unwrap();
        let t4 = std::time::Instant::now();
        println!("{n} vertices, {} triangles: gather {:?}, analyze {:?}, symmetry {:?}, profile {:?}", a.triangles, t1 - t0, t2 - t1, t3 - t2, t4 - t3);
        assert!(r.confidence >= Confidence::HIGH && !p.sections.is_empty());
    }
}
