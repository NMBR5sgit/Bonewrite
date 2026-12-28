//! Where a target model holds a limb that is not a humanoid arm (ADR-0073
//! amendment, generic limbs): the legs of a quadruped or a spider, wings,
//! mirrored tentacles.
//!
//! The arm reader ([`crate::arm_pose`]) knows where an arm goes (outward of
//! the shoulder, in the outward/up plane). A generic limb only knows its own
//! direction in the rig, so the model's limb is the densest direction
//! cluster of vertices around it:
//!
//! 1. Candidates are the vertices between half and 1.2 times the limb's
//!    reach from its root, within [`CONE_DEGREES`] of the rig's limb
//!    direction, and nearer this limb's root than any other limb root (so
//!    a neighbouring leg is not taken for this one).
//! 2. Each candidate direction (from the root) is a seed; the seed with the
//!    most candidates within +-[`WINDOW_DEGREES`] wins. Its share of the
//!    candidates is the confidence. A second cluster at least two windows
//!    away with [`AMBIGUOUS_SHARE`] of the winner's votes makes the read
//!    ambiguous, and it is refused.
//! 3. The limb's axis is the principal axis of the winning vertices,
//!    refined once on the vertices near it, and must be elongated (a tube,
//!    not the body).

use bw_math::{Vec3, add, dot, length, normalize, scale, sub};

/// Candidate band around the root, as fractions of the limb's reach.
const NEAR: f64 = 0.5;
const FAR: f64 = 1.2;
/// Half angle of the cone around the rig's limb direction.
pub const CONE_DEGREES: f64 = 70.0;
/// Half width of a direction cluster.
pub const WINDOW_DEGREES: f64 = 10.0;
/// Fewest vertices in the winning cluster.
pub const MIN_SUPPORT: usize = 30;
/// Least share of the candidates in the winning cluster.
pub const MIN_CONFIDENCE: f64 = 0.4;
/// A second cluster with this share of the winner's votes is a tie.
pub const AMBIGUOUS_SHARE: f64 = 0.8;
/// Along-axis spread over across-axis spread of a limb tube.
const MIN_ELONGATION: f64 = 1.5;
/// The refinement keeps vertices this close to the first axis (of the reach).
const AXIS_BAND: f64 = 0.2;
/// Most seeds tried (evenly spread over the candidates).
const MAX_SEEDS: usize = 600;

/// The target's limb direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimbDirection {
    /// World unit direction, pointing away from the root.
    pub dir: Vec3,
    /// Share of the candidate vertices in the winning cluster (0..1).
    pub confidence: f64,
    /// Vertices the axis was fitted on.
    pub support: usize,
}

/// Why a limb could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimbRefusal {
    /// Too few vertices around the limb, or no cluster with enough of them.
    Unclear,
    /// Two clusters with about the same support.
    Ambiguous,
    /// The cluster is not limb-shaped (not elongated).
    NotElongated,
}

impl LimbRefusal {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Unclear => "the limb direction is not clear on the mesh (too few vertices around it in one direction)",
            Self::Ambiguous => "two directions on the mesh fit it about equally well",
            Self::NotElongated => "the mesh around it is not limb-shaped",
        }
    }
}

/// Principal axis and (along, across) standard deviations of `pts`.
fn principal_axis(pts: &[Vec3], guess: Vec3) -> Option<(Vec3, Vec3, f64, f64)> {
    let n = pts.len() as f64;
    let c = scale(pts.iter().fold([0.0; 3], |s, p| add(s, *p)), 1.0 / n);
    let mut m = [[0.0f64; 3]; 3];
    for p in pts {
        let d = sub(*p, c);
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v += d[i] * d[j] / n;
            }
        }
    }
    let mut a = normalize(guess)?;
    for _ in 0..64 {
        a = normalize([dot(m[0], a), dot(m[1], a), dot(m[2], a)])?;
    }
    let along = dot([dot(m[0], a), dot(m[1], a), dot(m[2], a)], a).max(0.0).sqrt();
    let total = (m[0][0] + m[1][1] + m[2][2]).max(0.0);
    let across = ((total - along * along).max(0.0) / 2.0).sqrt();
    Some((a, c, along, across))
}

/// The direction of the model's limb from its vertices `points` (world),
/// given the limb's `root`, the rig's unit limb direction `source` (root
/// to the farthest joint), its `reach` and the roots of the other limbs
/// being read (`others`).
pub fn target_limb_direction(points: &[Vec3], root: Vec3, source: Vec3, reach: f64, others: &[Vec3]) -> Result<LimbDirection, LimbRefusal> {
    let source = normalize(source).ok_or(LimbRefusal::Unclear)?;
    if !(reach.is_finite() && reach > 0.0) {
        return Err(LimbRefusal::Unclear);
    }
    let cone = CONE_DEGREES.to_radians().cos();
    let mut cand: Vec<(Vec3, Vec3)> = Vec::new();
    for &v in points {
        let d = sub(v, root);
        let dist = length(d);
        if dist < NEAR * reach || dist > FAR * reach || dot(d, source) < cone * dist {
            continue;
        }
        let d2 = dist * dist;
        if others.iter().any(|o| {
            let e = sub(v, *o);
            dot(e, e) < d2
        }) {
            continue;
        }
        cand.push((scale(d, 1.0 / dist), v));
    }
    if cand.len() < MIN_SUPPORT {
        return Err(LimbRefusal::Unclear);
    }
    let window = WINDOW_DEGREES.to_radians().cos();
    let step = cand.len().div_ceil(MAX_SEEDS);
    let votes: Vec<(usize, Vec3)> = cand.iter().step_by(step).map(|(s, _)| (cand.iter().filter(|(d, _)| dot(*d, *s) >= window).count(), *s)).collect();
    // Most votes; ties go to the seed nearest the rig's direction, then the first.
    let (best, seed) = votes.iter().fold((0usize, source), |acc, &(n, s)| if n > acc.0 || (n == acc.0 && dot(s, source) > dot(acc.1, source)) { (n, s) } else { acc });
    let confidence = best as f64 / cand.len() as f64;
    if best < MIN_SUPPORT || confidence < MIN_CONFIDENCE {
        return Err(LimbRefusal::Unclear);
    }
    let apart = (2.0 * WINDOW_DEGREES).to_radians().cos();
    if votes.iter().any(|&(n, s)| dot(s, seed) < apart && n as f64 >= AMBIGUOUS_SHARE * best as f64) {
        return Err(LimbRefusal::Ambiguous);
    }
    let sel: Vec<Vec3> = cand.iter().filter(|(d, _)| dot(*d, seed) >= window).map(|(_, v)| *v).collect();
    let (mut axis, centre, mut along, mut across) = principal_axis(&sel, seed).ok_or(LimbRefusal::Unclear)?;
    let mut support = sel.len();
    let near: Vec<Vec3> = cand
        .iter()
        .map(|(_, v)| *v)
        .filter(|v| {
            let r = sub(*v, centre);
            length(sub(r, scale(axis, dot(r, axis)))) <= AXIS_BAND * reach
        })
        .collect();
    if near.len() >= MIN_SUPPORT
        && let Some((a, _, al, ac)) = principal_axis(&near, axis)
    {
        (axis, along, across) = (a, al, ac);
        support = near.len();
    }
    if across <= 1e-12 || along / across < MIN_ELONGATION {
        return Err(LimbRefusal::NotElongated);
    }
    let dir = if dot(axis, seed) < 0.0 { scale(axis, -1.0) } else { axis };
    Ok(LimbDirection { dir, confidence, support })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tube(from: Vec3, dir: Vec3, len: f64, r: f64) -> Vec<Vec3> {
        let d = normalize(dir).unwrap();
        let u = normalize(bw_math::cross(d, if d[1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] })).unwrap();
        let w = bw_math::cross(d, u);
        let mut out = Vec::new();
        for i in 0..=40 {
            let c = add(from, scale(d, len * i as f64 / 40.0));
            for k in 0..12 {
                let a = std::f64::consts::TAU * k as f64 / 12.0;
                out.push(add(c, add(scale(u, r * a.cos()), scale(w, r * a.sin()))));
            }
        }
        out
    }

    fn spread(deg: f64) -> Vec3 {
        let a = deg.to_radians();
        [a.sin(), -a.cos(), 0.0]
    }

    #[test]
    fn reads_a_leg_spread_differently_from_the_rig() {
        let pts = tube([0.0; 3], spread(35.0), 1.0, 0.05);
        let t = target_limb_direction(&pts, [0.0; 3], [0.0, -1.0, 0.0], 1.0, &[]).unwrap();
        assert!(dot(t.dir, spread(35.0)) > 0.999, "{:?}", t.dir);
        assert!(t.confidence > 0.9);
    }

    #[test]
    fn a_neighbouring_limb_nearer_its_own_root_is_not_taken() {
        // The other leg is 0.3 away and points the rig's way; it is in this
        // leg's cone but nearer its own root.
        let mut pts = tube([0.0; 3], spread(30.0), 1.0, 0.05);
        pts.extend(tube([-0.3, 0.0, 0.0], [0.0, -1.0, 0.0], 1.0, 0.05));
        let t = target_limb_direction(&pts, [0.0; 3], [0.0, -1.0, 0.0], 1.0, &[[-0.3, 0.0, 0.0]]).unwrap();
        assert!(dot(t.dir, spread(30.0)) > 0.999, "{:?}", t.dir);
    }

    #[test]
    fn two_equal_branches_and_no_limb_are_refused() {
        let mut pts = tube([0.0; 3], spread(30.0), 1.0, 0.05);
        pts.extend(tube([0.0; 3], spread(-30.0), 1.0, 0.05));
        assert_eq!(target_limb_direction(&pts, [0.0; 3], [0.0, -1.0, 0.0], 1.0, &[]), Err(LimbRefusal::Ambiguous));
        let up = tube([0.0; 3], [0.0, 1.0, 0.0], 1.0, 0.05);
        assert_eq!(target_limb_direction(&up, [0.0; 3], [0.0, -1.0, 0.0], 1.0, &[]), Err(LimbRefusal::Unclear));
    }
}
