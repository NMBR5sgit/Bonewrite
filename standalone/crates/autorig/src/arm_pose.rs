//! Where a target model holds its arm (ADR-0073, arm pose matching).
//!
//! The fit of a skeleton to a model scales and moves the skeleton, so an
//! A-pose skeleton lands with its arms hanging 45 degrees below the
//! shoulders of a T-pose model (or the reverse). This reads the model's own
//! arm direction from its mesh so the fit can turn the skeleton's arms to it
//! first.
//!
//! The mesh is the evidence, not a curve skeleton or a chain classifier:
//! those need a clean, connected, watertight body, while the arm tube is
//! what dominates the vertices that lie outward of the shoulder.
//!
//! 1. Candidates are the vertices outward of the shoulder, between half
//!    and 1.2 times the arm's reach from it and within 30 degrees of the
//!    plane through the shoulder that holds "outward" and "up". The torso
//!    and head lie inward of the shoulder; the legs lie below the elevation
//!    the arm takes.
//! 2. Their elevation (angle above the horizontal, in that plane) is
//!    histogrammed with a +-10 degree window; the busiest window is the arm.
//!    Its share of the candidates is the confidence.
//! 3. The arm's axis is the principal axis of the vertices in the window,
//!    refined once on the vertices near that axis, so a shoulder pivot that
//!    sits a few centimetres off the true arm centre line does not tilt it.

use bw_math::{Vec3, add, cross, dot, length, normalize, scale, sub};

const Y: Vec3 = [0.0, 1.0, 0.0];

/// Candidate band around the shoulder, as fractions of the arm's reach.
const NEAR: f64 = 0.5;
const FAR: f64 = 1.2;
/// A candidate must lie outward by at least this fraction of its distance
/// (within about 78 degrees of the horizontal) ...
const MIN_OUTWARD: f64 = 0.2;
/// ... and off the shoulder's outward/up plane by at most this fraction.
const MAX_DEPTH: f64 = 0.5;
/// Half width of the elevation window, degrees.
const WINDOW: f64 = 10.0;
/// Fewest vertices in the winning window.
pub const MIN_SUPPORT: usize = 30;
/// Least share of the candidates in the winning window.
pub const MIN_CONFIDENCE: f64 = 0.5;
/// Along-axis spread over across-axis spread of an arm tube.
const MIN_ELONGATION: f64 = 1.5;
/// The refinement keeps vertices this close to the first axis (of the reach).
const AXIS_BAND: f64 = 0.2;

/// The target's arm direction on one side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmDirection {
    /// World unit direction, pointing away from the body.
    pub dir: Vec3,
    /// Share of the candidate vertices in the winning window (0..1).
    pub confidence: f64,
    /// Vertices the axis was fitted on.
    pub support: usize,
    /// A point on the arm's axis (the centre of those vertices), world.
    pub point: Vec3,
}

/// Elevation of `d` above the horizontal, degrees.
pub fn elevation_degrees(d: Vec3) -> f64 {
    normalize(d).map_or(0.0, |u| u[1].clamp(-1.0, 1.0).asin().to_degrees())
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
        let b = [dot(m[0], a), dot(m[1], a), dot(m[2], a)];
        a = normalize(b)?;
    }
    let along = dot([dot(m[0], a), dot(m[1], a), dot(m[2], a)], a)
        .max(0.0)
        .sqrt();
    let total = (m[0][0] + m[1][1] + m[2][2]).max(0.0);
    let across = ((total - along * along).max(0.0) / 2.0).sqrt();
    Some((a, c, along, across))
}

/// The arm direction of a model from its vertices `points` (world), given
/// the `shoulder` pivot, the horizontal unit direction `outward` from the
/// body toward this arm and the arm's `reach` (shoulder to fingertips).
/// `None` when the evidence is not clear: too few candidates, no window
/// holding at least [`MIN_CONFIDENCE`] of them, or no limb-like (elongated)
/// shape in it.
pub fn target_arm_direction(
    points: &[Vec3],
    shoulder: Vec3,
    outward: Vec3,
    reach: f64,
) -> Option<ArmDirection> {
    if !(reach.is_finite() && reach > 0.0) {
        return None;
    }
    let outward = normalize([outward[0], 0.0, outward[2]])?;
    let side = normalize(cross(Y, outward))?;
    let mut cand: Vec<(f64, Vec3)> = Vec::new();
    for &v in points {
        let d = sub(v, shoulder);
        let dist = length(d);
        if dist < NEAR * reach || dist > FAR * reach {
            continue;
        }
        let dl = dot(d, outward);
        if dl < MIN_OUTWARD * dist || dot(d, side).abs() > MAX_DEPTH * dist {
            continue;
        }
        cand.push((d[1].atan2(dl).to_degrees(), v));
    }
    if cand.len() < MIN_SUPPORT {
        return None;
    }
    let (mut best, mut at) = (0usize, 0.0);
    let mut c = -80.0;
    while c <= 80.0 {
        let n = cand.iter().filter(|a| (a.0 - c).abs() <= WINDOW).count();
        if n > best {
            (best, at) = (n, c);
        }
        c += 2.5;
    }
    let confidence = best as f64 / cand.len() as f64;
    if best < MIN_SUPPORT || confidence < MIN_CONFIDENCE {
        return None;
    }
    let mut sel: Vec<Vec3> = cand
        .iter()
        .filter(|a| (a.0 - at).abs() <= WINDOW)
        .map(|a| a.1)
        .collect();
    let guess = [
        outward[0] * at.to_radians().cos(),
        at.to_radians().sin(),
        outward[2] * at.to_radians().cos(),
    ];
    let (mut axis, mut centre, mut along, mut across) = principal_axis(&sel, guess)?;
    // Refine on the vertices near the first axis.
    let near: Vec<Vec3> = cand
        .iter()
        .map(|a| a.1)
        .filter(|v| {
            let r = sub(*v, centre);
            length(sub(r, scale(axis, dot(r, axis)))) <= AXIS_BAND * reach
        })
        .collect();
    if near.len() >= MIN_SUPPORT {
        let (a, c, al, ac) = principal_axis(&near, axis)?;
        (axis, centre, along, across) = (a, c, al, ac);
        sel = near;
    }
    if across <= 1e-12 || along / across < MIN_ELONGATION {
        return None;
    }
    let dir = if dot(axis, outward) < 0.0 {
        scale(axis, -1.0)
    } else {
        axis
    };
    Some(ArmDirection {
        dir,
        confidence,
        support: sel.len(),
        point: centre,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tube of vertices from `from` along `dir`, radius `r`.
    fn tube(from: Vec3, dir: Vec3, len: f64, r: f64) -> Vec<Vec3> {
        let d = normalize(dir).unwrap();
        let a = normalize(cross(d, [0.0, 0.0, 1.0])).unwrap_or([1.0, 0.0, 0.0]);
        let b = cross(d, a);
        let mut v = Vec::new();
        for i in 0..=40 {
            for k in 0..12 {
                let t = len * i as f64 / 40.0;
                let q = k as f64 * std::f64::consts::TAU / 12.0;
                v.push(add(
                    from,
                    add(
                        scale(d, t),
                        add(scale(a, r * q.cos()), scale(b, r * q.sin())),
                    ),
                ));
            }
        }
        v
    }

    #[test]
    fn finds_the_arm_axis_among_torso_and_legs() {
        let shoulder = [0.2, 1.4, 0.0];
        for degrees in [0.0f64, -45.0, 30.0] {
            let d = [degrees.to_radians().cos(), degrees.to_radians().sin(), 0.0];
            let mut pts = tube([0.2, 1.4, 0.03], d, 0.75, 0.05);
            pts.extend(tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 1.6, 0.2));
            pts.extend(tube([0.1, 0.9, 0.0], [0.0, -1.0, 0.0], 0.9, 0.08));
            let a = target_arm_direction(&pts, shoulder, [1.0, 0.0, 0.0], 0.75).expect("clear arm");
            assert!(dot(a.dir, d) > 0.995, "{degrees}: {:?}", a.dir);
            assert!(a.confidence > 0.8);
            // The point is on the tube's axis (through [0.2, 1.4, 0.03]),
            // not on the shoulder pivot 3 cm beside it.
            let r = sub(a.point, [0.2, 1.4, 0.03]);
            let off = length(sub(r, scale(d, dot(r, d))));
            assert!(off < 0.005, "{degrees}: point {:?} is {off} m off the axis", a.point);
        }
    }

    #[test]
    fn no_arm_means_no_direction() {
        // Only a torso and legs: nothing outward of the shoulder.
        let mut pts = tube([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 1.6, 0.2);
        pts.extend(tube([0.1, 0.9, 0.0], [0.0, -1.0, 0.0], 0.9, 0.08));
        assert!(target_arm_direction(&pts, [0.2, 1.4, 0.0], [1.0, 0.0, 0.0], 0.75).is_none());
        assert!(target_arm_direction(&[], [0.2, 1.4, 0.0], [1.0, 0.0, 0.0], 0.75).is_none());
    }
}
