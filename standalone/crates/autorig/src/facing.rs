//! Which way a model faces, for Fit skeleton to model (ADR-0073
//! amendment). Deterministic; up is canonical +Y.
//!
//! **Lateral axis** (left/right): the horizontal part of the mirror plane's
//! normal ([`crate::symmetry`]) when the model is clearly symmetric
//! (confidence ≥ [`crate::fit_skeleton::SYMMETRIC_CONFIDENCE`], not
//! ambiguous, plane within 17° of vertical). Otherwise the horizontal
//! principal axis of the surface when it is clearly longest (≥ 2× the
//! variance across it: the arm span of a T- or A-pose), at a weight below
//! the turning threshold (a hint only).
//! Neither: the facing is unknown.
//!
//! **Forward** is one of the two horizontal directions perpendicular to the
//! lateral axis. The sign comes from the feet, the cue the humanoid
//! analyser already uses (ADR-0031):
//!
//! - *feet*: the mean surface position of the lowest 6 % of the height
//!   minus that of the shins (12–30 %), along the candidate, over the
//!   height. Feet reach forward of the legs on every standing character.
//! - *toes*: within the lowest 6 %, how much further the surface reaches
//!   ahead of the shins than behind them (toe tips against heels), over the
//!   height. A second opinion: it agrees with *feet* on a normal foot and
//!   catches flat feet whose mean barely moves.
//!
//! The sign is that of `feet + toes`; the confidence is
//! `w · clamp(|feet + toes| / 0.04) · agreement`, with `w` 1 for a
//! symmetry axis and [`ARM_SPAN_WEIGHT`] (0.45) for an arm span axis, and `agreement` 0.5 when the
//! two cues have opposite signs and both exceed 0.5 % of the height (else
//! 1). Below [`FACING_CONFIDENT`] the facing is reported but not used.
//! Head-height cues (nose, face) were measured and rejected: hair, helmets
//! and ponytails outweigh the nose (see the ADR amendment).

use bw_math::{Vec3, cross, dot, normalize, scale};
use serde::{Deserialize, Serialize};

use crate::analysis::WorldGeometry;
use crate::humanoid::surface_samples;
use crate::proposal::{AutoError, Limits};
use crate::symmetry::SymmetryResult;

/// Confidence from which a detected facing is used to turn the skeleton.
pub const FACING_CONFIDENT: f64 = 0.5;

/// Combined foot score (fraction of the height) that gives full confidence.
pub const FEET_FULL: f64 = 0.04;

/// Weight of an arm span lateral axis (no clear mirror plane). Below
/// [`FACING_CONFIDENT`] on purpose: without a mirror plane the left/right
/// axis is a guess (chiral clutter has a widest direction too), so such a
/// facing is reported as a hint and never turns a skeleton by itself.
pub const ARM_SPAN_WEIGHT: f64 = 0.45;

/// Most surface samples for the facing cues.
const MAX_FACING_SAMPLES: usize = 120_000;

const UP: Vec3 = [0.0, 1.0, 0.0];

/// Where the lateral axis came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LateralFrom {
    /// The mirror plane's normal.
    Symmetry,
    /// The horizontal principal axis (arm span).
    ArmSpan,
}

/// The detected facing of a mesh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeshFacing {
    /// Best guess: horizontal unit forward. `None` when there is no lateral
    /// axis or the feet give no sign.
    pub forward: Option<Vec3>,
    /// Horizontal unit lateral axis (sign arbitrary).
    pub lateral: Option<Vec3>,
    pub lateral_from: Option<LateralFrom>,
    /// 0..=1; the facing is used from [`FACING_CONFIDENT`].
    pub confidence: f64,
    /// Feet cue along `forward` (fraction of the height; positive = agrees).
    pub feet: f64,
    /// Toes cue along `forward` (fraction of the height).
    pub toes: f64,
    pub evidence: Vec<String>,
    pub warnings: Vec<String>,
}

impl MeshFacing {
    fn unknown(why: String) -> Self {
        Self { forward: None, lateral: None, lateral_from: None, confidence: 0.0, feet: 0.0, toes: 0.0, evidence: Vec::new(), warnings: vec![why] }
    }

    /// Whether the facing is clear enough to turn a skeleton by it.
    pub fn confident(&self) -> bool {
        self.forward.is_some() && self.confidence >= FACING_CONFIDENT
    }
}

fn horizontal(v: Vec3) -> Option<Vec3> {
    normalize([v[0], 0.0, v[2]])
}

/// Weighted mean of `f(p)` over the samples whose height is in `range`.
fn mean_in(points: &[Vec3], weights: &[f64], range: std::ops::RangeInclusive<f64>, f: impl Fn(Vec3) -> f64) -> Option<f64> {
    let (mut s, mut w) = (0.0, 0.0);
    for (p, wt) in points.iter().zip(weights) {
        if range.contains(&p[1]) {
            s += f(*p) * wt;
            w += wt;
        }
    }
    (w > 0.0).then(|| s / w)
}

/// Detect the facing of `g` (world space, +Y up). `sym` is the mirror
/// plane analysis of the same geometry, if run.
pub fn mesh_facing(g: &WorldGeometry, sym: Option<&SymmetryResult>, limits: &Limits) -> Result<MeshFacing, AutoError> {
    let tris: Vec<[Vec3; 3]> = g.tris.iter().map(|t| t.map(|i| g.points[i as usize])).collect();
    if tris.is_empty() {
        return Err(AutoError::NoMesh);
    }
    let (lo, hi) = tris.iter().flatten().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[1]), b.max(p[1])));
    let h = hi - lo;
    if !(h > 0.0 && h.is_finite()) {
        return Ok(MeshFacing::unknown("the model has no height: its facing cannot be read".into()));
    }
    let smp = surface_samples(&tris, h / 150.0, MAX_FACING_SAMPLES, limits)?;
    limits.check()?;
    let mut evidence = Vec::new();
    let mut warnings = Vec::new();

    // Lateral axis.
    let from_symmetry = sym.filter(|s| s.confidence >= crate::fit_skeleton::SYMMETRIC_CONFIDENCE && !s.ambiguous).and_then(|s| {
        let n = s.plane.normal;
        (n[1].abs() <= 0.3 * bw_math::length(n)).then(|| horizontal(n)).flatten().map(|l| (l, s.confidence))
    });
    let (lateral, weight, lateral_from) = match from_symmetry {
        Some((l, c)) => {
            evidence.push(format!("left/right axis: the mirror plane normal ({:.3}, 0, {:.3}), symmetry confidence {c:.2}", l[0], l[2]));
            (l, 1.0, LateralFrom::Symmetry)
        }
        None => {
            if let Some(s) = sym {
                warnings.push(format!("no clear mirror plane (confidence {:.2}{})", s.confidence, if s.ambiguous { ", ambiguous" } else { "" }));
            }
            let w: f64 = smp.weights.iter().sum::<f64>().max(1e-300);
            let mx = smp.points.iter().zip(&smp.weights).map(|(p, wt)| p[0] * wt).sum::<f64>() / w;
            let mz = smp.points.iter().zip(&smp.weights).map(|(p, wt)| p[2] * wt).sum::<f64>() / w;
            let (mut a, mut b, mut c) = (0.0, 0.0, 0.0);
            for (p, wt) in smp.points.iter().zip(&smp.weights) {
                let (x, z) = (p[0] - mx, p[2] - mz);
                a += wt * x * x;
                b += wt * x * z;
                c += wt * z * z;
            }
            let (a, b, c) = (a / w, b / w, c / w);
            let mid = 0.5 * (a + c);
            let rad = (0.25 * (a - c) * (a - c) + b * b).sqrt();
            let (l1, l2) = (mid + rad, (mid - rad).max(0.0));
            if l1 <= 0.0 || l1 < 2.0 * l2 {
                let mut f = MeshFacing::unknown(format!(
                    "no left/right axis: no clearly widest horizontal direction either (variance ratio {:.2})",
                    if l2 > 0.0 { l1 / l2 } else { 0.0 }
                ));
                f.warnings.splice(0..0, warnings);
                return Ok(f);
            }
            let theta = 0.5 * (2.0 * b).atan2(a - c);
            let l = [theta.cos(), 0.0, theta.sin()];
            evidence.push(format!("left/right axis: the widest horizontal direction ({:.3}, 0, {:.3}), variance ratio {:.2}", l[0], l[2], l1 / l2.max(1e-300)));
            warnings.push("the left/right axis is only guessed from the widest horizontal direction, so the facing is a hint".into());
            (l, ARM_SPAN_WEIGHT, LateralFrom::ArmSpan)
        }
    };

    // Forward sign from the feet.
    let cand = normalize(cross(UP, lateral)).unwrap_or([0.0, 0.0, 1.0]);
    let along = |p: Vec3| dot(p, cand);
    let feet_band = lo..=lo + 0.06 * h;
    let shins = mean_in(&smp.points, &smp.weights, lo + 0.12 * h..=lo + 0.3 * h, along);
    let feet = mean_in(&smp.points, &smp.weights, feet_band.clone(), along);
    let (Some(shins), Some(feet)) = (shins, feet) else {
        let mut f = MeshFacing::unknown("no feet or shins found at the bottom of the model: its front cannot be told from its back".into());
        f.lateral = Some(lateral);
        f.lateral_from = Some(lateral_from);
        f.evidence = evidence;
        f.warnings.splice(0..0, warnings);
        return Ok(f);
    };
    let (mut ahead, mut behind) = (f64::NEG_INFINITY, f64::INFINITY);
    for p in smp.points.iter().filter(|p| feet_band.contains(&p[1])) {
        ahead = ahead.max(along(*p));
        behind = behind.min(along(*p));
    }
    let feet_cue = (feet - shins) / h;
    let toes_cue = ((ahead - shins) - (shins - behind)) / h;
    let sum = feet_cue + toes_cue;
    let sign = if sum < 0.0 { -1.0 } else { 1.0 };
    let disagree = feet_cue * toes_cue < 0.0 && feet_cue.abs() > 0.005 && toes_cue.abs() > 0.005;
    let agreement = if disagree { 0.5 } else { 1.0 };
    let confidence = weight * (sum.abs() / FEET_FULL).clamp(0.0, 1.0) * agreement;
    let forward = scale(cand, sign);
    evidence.push(format!(
        "front: the feet reach {:.1}% of the height ahead of the shins and the toes {:.1}% further ahead than the heels, towards ({:.3}, 0, {:.3})",
        100.0 * feet_cue * sign,
        100.0 * toes_cue * sign,
        forward[0],
        forward[2]
    ));
    if disagree {
        warnings.push("the feet and the toe tips disagree about the front".into());
    }
    if confidence < FACING_CONFIDENT {
        warnings.push(format!("the facing is unclear (confidence {confidence:.2}); set the forward direction or place landmarks"));
    }
    let usable = sum.abs() > 1e-9;
    Ok(MeshFacing {
        forward: usable.then_some(forward),
        lateral: Some(lateral),
        lateral_from: Some(lateral_from),
        confidence: if usable { confidence } else { 0.0 },
        feet: feet_cue * sign,
        toes: toes_cue * sign,
        evidence,
        warnings,
    })
}

/// The turn about +Y (radians, in `(-π, π]`) taking horizontal `from` onto
/// horizontal `to`.
pub fn turn_between(from: Vec3, to: Vec3) -> Option<f64> {
    let (a, b) = (horizontal(from)?, horizontal(to)?);
    Some(cross(a, b)[1].atan2(dot(a, b)))
}

/// `angle` rounded to the nearest multiple of 90° when it is within
/// `tolerance_deg` of one.
pub fn snap_quarter(angle: f64, tolerance_deg: f64) -> Option<f64> {
    let q = std::f64::consts::FRAC_PI_2;
    let k = (angle / q).round();
    ((angle - k * q).abs().to_degrees() <= tolerance_deg).then(|| {
        let a = k * q;
        // Keep the result in (-π, π].
        if a <= -std::f64::consts::PI + 1e-12 { std::f64::consts::PI } else { a }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::world_geometry;
    use crate::symmetry::{SymmetryOptions, detect_symmetry_in};
    use crate::testmesh::{TriMesh, humanoid, rotation_y, scene_of};

    fn facing_of(m: TriMesh) -> MeshFacing {
        let limits = Limits::default();
        let g = world_geometry(&scene_of(vec![m]), None, &limits).unwrap();
        let sym = detect_symmetry_in(&g, &SymmetryOptions::default(), &limits).unwrap();
        mesh_facing(&g, Some(&sym), &limits).unwrap()
    }

    #[test]
    fn the_humanoid_faces_its_feet_at_every_quarter_turn() {
        for deg in [0.0, 90.0, 180.0, 270.0] {
            let f = facing_of(humanoid(3).transformed(&rotation_y(deg)));
            let want = [deg.to_radians().sin(), 0.0, deg.to_radians().cos()];
            let got = f.forward.expect("a facing");
            assert!(bw_math::length(bw_math::sub(got, want)) < 0.05, "{deg}: {got:?} {:?}", f.evidence);
            assert!(f.confident() && f.lateral_from == Some(LateralFrom::Symmetry), "{deg}: {f:?}");
        }
    }

    #[test]
    fn quarter_snapping() {
        let d = f64::to_radians;
        assert_eq!(snap_quarter(d(85.0), 20.0), Some(d(90.0)));
        assert_eq!(snap_quarter(d(-179.0), 20.0), Some(std::f64::consts::PI));
        assert_eq!(snap_quarter(d(45.0), 20.0), None);
        assert!((turn_between([0.0, 0.0, 1.0], [1.0, 0.0, 0.0]).unwrap() - d(90.0)).abs() < 1e-12);
    }
}
