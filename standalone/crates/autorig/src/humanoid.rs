//! Humanoid landmark estimation and the fitted biped proposal (spec §11.2
//! Stage B "Estimate humanoid landmarks"; ADR-0031).
//!
//! # Algorithm
//!
//! Works on the *surface*, not on mesh connectivity, so characters built
//! from separate pieces (body, head, limbs as islands) work as well as one
//! welded mesh.
//!
//! 1. **Samples.** Every triangle is cut into `k²` sub-triangles
//!    (`k = ceil(longest edge / spacing)`), one sample at each centroid,
//!    weighted by area. The spacing is `height / 150`, raised until at most
//!    [`MAX_SAMPLES`] samples remain. Deterministic, no randomness.
//! 2. **Body frame.** `up` from the settings. The lateral axis is the
//!    horizontal part of the given symmetry plane normal, or else the
//!    horizontal principal axis of the samples (arms and shoulders make a
//!    body wider than deep), through the samples' mean. *Forward* is
//!    `up × lateral`, flipped so that the feet (lowest 6 %) reach further
//!    forward than the shins (12–30 %); when they do not, the facing is
//!    reported as ambiguous. *Left* is `forward × up`, the template
//!    convention (biped: +X left, forward −Z).
//! 3. **Slices.** 64 height bins; within a bin, samples sorted by lateral
//!    coordinate split into intervals at gaps wider than 2.5 % of the
//!    height. The *crotch* is the lowest bin (from 12 % of the height up)
//!    whose interval spans the symmetry plane; below it at least three
//!    bins must hold separate left and right intervals (the legs), or the
//!    input is not a standing humanoid ([`AutoError::Unsuitable`]).
//! 4. **Legs** (innermost interval per side and bin, so hanging hands are
//!    not legs): hip = centroid just below the crotch; ankle = lowest bin
//!    whose front-to-back extent is at most 1.3 × the shin's; toe = the
//!    most forward foot sample; ball = 65 % of the way from ankle to toe;
//!    knee = centroid halfway between hip and ankle.
//! 5. **Arms**: samples above the crotch farther from the plane than
//!    `1.25 × torso half-width + 2 % height` (torso half-width measured a
//!    quarter of the way from crotch to top). Shoulder = the arm's
//!    innermost samples, slid back along the arm to `1.1 ×` the torso
//!    half-width; hand tip = the farthest arm sample from the shoulder;
//!    wrist at 87 % and elbow = centroid at 42–50 % of the shoulder → tip
//!    line. A side without an arm keeps the template default (warning).
//! 6. **Centre**: neck (head base) = the narrowest central bin between
//!    the shoulders and the top 6 %; head top = the top; pelvis just above
//!    the crotch; chest just below the shoulders.
//!
//! The landmarks are expressed in the body frame, the biped template is
//! fitted and generated there (one `Cmd::Batch`), and the result is placed
//! rigidly in the world, so a rotated character gets a rotated rig.
//!
//! # Confidence
//!
//! `(0.3 + 0.25·arms + 0.25·symmetry + 0.2·inside) · (0.5 + 0.5·ratios) ·
//! 0.85^(feet missing)`, times 0.75 when the facing is ambiguous. `arms` is
//! the share of the two arms found; `symmetry = 1 − clamp(error / 0.04)`
//! with `error` the mean distance between a left landmark mirrored and its
//! right partner, over the height; `inside` the share of inner joints
//! inside the mesh volume; `ratios` the share of [`RATIO_RANGES`] met
//! (multiplicative: a body with non-human proportions, such as a quadruped
//! seen as legs plus "arms", must not outrank the curve skeleton); a foot is
//! missing when no toe reaches forward of the ankle. Legs are required,
//! hence the base 0.3.
use std::collections::BTreeMap;

use bw_core::Cmd;
use bw_ir::{IrScene, MeshId};
use bw_math::{Mat4, Vec3, add, cross, dot, length, normalize, scale, sub};
use bw_templates::{LandmarkPositions, ParamValue, ParamValues, Target, Template, generate};
use serde::{Deserialize, Serialize};

use crate::proposal::{AutoError, Limits, Metric, Preview, PreviewPlane, Proposal, ProposalKind};
use crate::skeleton::{Geo, Volume, frame_matrix, light, place_rigidly, preview_bones};

/// Most surface samples (the spacing grows until they fit).
pub const MAX_SAMPLES: usize = 300_000;

/// Typical proportions (fractions of the height): id, low, high.
pub const RATIO_RANGES: [(&str, f64, f64); 4] = [("crotch", 0.38, 0.58), ("leg", 0.35, 0.58), ("arm", 0.25, 0.5), ("head", 0.08, 0.22)];

const BINS: usize = 64;

#[derive(Debug, Clone)]
pub struct HumanoidSettings {
    /// World up.
    pub up: Vec3,
    /// From the symmetry analyser; `None`: horizontal principal axis.
    pub plane: Option<PreviewPlane>,
    /// Template parameters; `size` defaults to the measured height.
    pub params: ParamValues,
    pub skeleton_name: String,
    /// The template to fit; `None`: the built-in `biped`.
    pub template: Option<Template>,
}

impl Default for HumanoidSettings {
    fn default() -> Self {
        Self { up: [0.0, 1.0, 0.0], plane: None, params: ParamValues::new(), skeleton_name: "Humanoid".to_string(), template: None }
    }
}

/// The body frame: `left`, `up`, `forward` (world, orthonormal), `origin`
/// on the symmetry plane at ground level.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BodyFrame {
    pub origin: Vec3,
    pub left: Vec3,
    pub up: Vec3,
    pub forward: Vec3,
    pub height: f64,
}

impl BodyFrame {
    /// Body coordinates (template convention: +X left, +Y up, −Z forward).
    pub fn to_body(&self, p: Vec3) -> Vec3 {
        let d = sub(p, self.origin);
        [dot(d, self.left), dot(d, self.up), -dot(d, self.forward)]
    }

    pub fn to_world(&self, c: Vec3) -> Vec3 {
        add(add(add(self.origin, scale(self.left, c[0])), scale(self.up, c[1])), scale(self.forward, -c[2]))
    }

    /// Body → world as a rigid matrix.
    pub fn matrix(&self) -> Mat4 {
        frame_matrix(self.left, self.up, scale(self.forward, -1.0), self.origin)
    }
}

/// Estimated landmarks, named as the biped template's (`shoulder` is the
/// left one, `shoulder_r` the right).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanoidLandmarks {
    pub frame: BodyFrame,
    /// World space.
    pub world: BTreeMap<String, Vec3>,
    /// Body frame (what the template is fitted with).
    pub body: BTreeMap<String, Vec3>,
    pub arms_found: u32,
    /// Feet (0-2) with a toe reaching forward of the ankle; the others got
    /// a default foot.
    pub feet_found: u32,
    pub facing_ambiguous: bool,
    pub plane_guessed: bool,
    pub crotch_height: f64,
    pub samples: usize,
    pub warnings: Vec<String>,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HumanoidOutput {
    pub landmarks: HumanoidLandmarks,
    pub proposal: Proposal,
}

// ---------------------------------------------------------------- samples

/// Area-weighted surface samples (world space).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Samples {
    pub points: Vec<Vec3>,
    pub weights: Vec<f64>,
}

/// Deterministic surface samples about `spacing` apart, at most `cap`.
pub(crate) fn surface_samples(tris: &[[Vec3; 3]], spacing: f64, cap: usize, limits: &Limits) -> Result<Samples, AutoError> {
    let longest = |t: &[Vec3; 3]| length(sub(t[1], t[0])).max(length(sub(t[2], t[1]))).max(length(sub(t[0], t[2])));
    let mut s = spacing.max(1e-12);
    let mut ks: Vec<usize> = Vec::new();
    for _ in 0..16 {
        ks = tris.iter().map(|t| ((longest(t) / s).ceil() as usize).clamp(1, 64)).collect();
        let total: usize = ks.iter().map(|k| k * k).sum();
        if total <= cap.max(tris.len()) {
            break;
        }
        s *= (total as f64 / cap.max(1) as f64).sqrt() * 1.05;
    }
    limits.check()?;
    let mut points = Vec::new();
    let mut weights = Vec::new();
    for (t, &k) in tris.iter().zip(&ks) {
        let area = 0.5 * length(cross(sub(t[1], t[0]), sub(t[2], t[0])));
        let w = area / (k * k) as f64;
        let (e1, e2) = (sub(t[1], t[0]), sub(t[2], t[0]));
        let kf = k as f64;
        let mut push = |u: f64, v: f64| {
            points.push(add(t[0], add(scale(e1, u / kf), scale(e2, v / kf))));
            weights.push(w);
        };
        for i in 0..k {
            for j in 0..k - i {
                push(i as f64 + 1.0 / 3.0, j as f64 + 1.0 / 3.0);
                if i + j + 1 < k {
                    push(i as f64 + 2.0 / 3.0, j as f64 + 2.0 / 3.0);
                }
            }
        }
    }
    Ok(Samples { points, weights })
}

// ------------------------------------------------------------- body frame

fn horizontal_basis(up: Vec3) -> (Vec3, Vec3) {
    let seed = if up[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let e1 = normalize(sub(seed, scale(up, dot(seed, up)))).unwrap_or([1.0, 0.0, 0.0]);
    (e1, cross(up, e1))
}

fn weighted_mean(values: impl Iterator<Item = (f64, f64)>) -> Option<f64> {
    let (mut s, mut w) = (0.0, 0.0);
    for (v, wt) in values {
        s += v * wt;
        w += wt;
    }
    (w > 0.0).then(|| s / w)
}

/// One lateral interval of a height bin: sample ids sorted by lateral coordinate.
#[derive(Debug, Clone)]
struct Interval {
    lo: f64,
    hi: f64,
    members: Vec<u32>,
}

struct Body<'a> {
    c: Vec<Vec3>,
    w: &'a [f64],
    h: f64,
    bh: f64,
    bins: Vec<Vec<Interval>>,
}

impl Body<'_> {
    fn bin_of(&self, y: f64) -> usize {
        ((y / self.bh).floor().max(0.0) as usize).min(BINS - 1)
    }

    fn eps(&self) -> f64 {
        0.01 * self.h
    }

    fn central(&self, b: usize) -> Option<&Interval> {
        let e = self.eps();
        self.bins[b].iter().find(|i| i.lo <= e && i.hi >= -e)
    }

    /// The interval closest to the plane on side `s` (+1 left, −1 right)
    /// that does not span the plane.
    fn innermost(&self, b: usize, s: f64) -> Option<&Interval> {
        let e = self.eps();
        self.bins[b].iter().filter(|i| !(i.lo <= e && i.hi >= -e) && (0.5 * (i.lo + i.hi)) * s > 0.0).min_by(|a, b| (a.lo.abs().min(a.hi.abs())).total_cmp(&b.lo.abs().min(b.hi.abs())))
    }

    fn centroid(&self, ids: impl Iterator<Item = u32>) -> Option<Vec3> {
        let (mut acc, mut ws) = ([0.0; 3], 0.0);
        for i in ids {
            acc = add(acc, scale(self.c[i as usize], self.w[i as usize]));
            ws += self.w[i as usize];
        }
        (ws > 0.0).then(|| scale(acc, 1.0 / ws))
    }
}

fn intervals(c: &[Vec3], ids: &mut [u32], gap: f64) -> Vec<Interval> {
    ids.sort_by(|&a, &b| c[a as usize][0].total_cmp(&c[b as usize][0]).then(a.cmp(&b)));
    let mut out: Vec<Interval> = Vec::new();
    for &i in ids.iter() {
        let x = c[i as usize][0];
        match out.last_mut() {
            Some(iv) if x - iv.hi <= gap => {
                iv.hi = x;
                iv.members.push(i);
            }
            _ => out.push(Interval { lo: x, hi: x, members: vec![i] }),
        }
    }
    out
}

fn unsuitable(why: &str) -> AutoError {
    AutoError::Unsuitable(format!("{why}; this does not look like a standing humanoid. Try the curve skeleton or a template instead"))
}

/// Estimate humanoid landmarks on mesh `mesh` (world space).
pub fn estimate_landmarks(scene: &IrScene, mesh: MeshId, settings: &HumanoidSettings, limits: &Limits) -> Result<HumanoidLandmarks, AutoError> {
    let geo = Geo::from_scene(scene, mesh)?;
    limits.vertices(geo.positions.len())?;
    estimate_in(&geo, settings, limits)
}

fn estimate_in(geo: &Geo, settings: &HumanoidSettings, limits: &Limits) -> Result<HumanoidLandmarks, AutoError> {
    let up = normalize(settings.up).ok_or_else(|| AutoError::Unsuitable("the up direction is zero".to_string()))?;
    let tris = geo.triangles();
    if tris.is_empty() {
        return Err(AutoError::NoMesh);
    }
    let (lo_u, hi_u) = tris.iter().flatten().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(dot(*p, up)), b.max(dot(*p, up))));
    let h0 = hi_u - lo_u;
    if !(h0 > 0.0 && h0.is_finite()) {
        return Err(unsuitable("the mesh has no height along the up direction"));
    }
    let smp = surface_samples(&tris, h0 / 150.0, MAX_SAMPLES, limits)?;
    limits.check()?;
    let mut warnings = Vec::new();
    let mut evidence = Vec::new();
    // Lateral axis.
    let (e1, e2) = horizontal_basis(up);
    let mut plane_guessed = true;
    let mut lateral = None;
    if let Some(pl) = settings.plane {
        let n_h = sub(pl.normal, scale(up, dot(pl.normal, up)));
        if length(n_h) >= 0.7 * length(pl.normal) {
            lateral = normalize(n_h).map(|l| (l, dot(l, scale(pl.normal, pl.offset / dot(pl.normal, pl.normal).max(1e-300)))));
            plane_guessed = false;
        } else {
            warnings.push("the given symmetry plane is not vertical; the left/right axis was guessed instead".to_string());
        }
    }
    let lateral = match lateral {
        Some(l) => l,
        None => {
            let mx = weighted_mean(smp.points.iter().zip(&smp.weights).map(|(p, w)| (dot(*p, e1), *w))).unwrap_or(0.0);
            let my = weighted_mean(smp.points.iter().zip(&smp.weights).map(|(p, w)| (dot(*p, e2), *w))).unwrap_or(0.0);
            let (mut a, mut b, mut c, mut ws) = (0.0, 0.0, 0.0, 0.0);
            for (p, w) in smp.points.iter().zip(&smp.weights) {
                let (x, y) = (dot(*p, e1) - mx, dot(*p, e2) - my);
                a += w * x * x;
                b += w * x * y;
                c += w * y * y;
                ws += w;
            }
            let ws = ws.max(1e-300);
            let theta = 0.5 * (2.0 * b / ws).atan2((a - c) / ws);
            let l = add(scale(e1, theta.cos()), scale(e2, theta.sin()));
            let l = normalize(l).unwrap_or(e1);
            evidence.push("left/right axis: the horizontal principal axis (no symmetry plane given)".to_string());
            (l, mx * dot(l, e1) + my * dot(l, e2))
        }
    };
    let (mut left, l0) = lateral;
    let mut l0 = l0;
    // Facing from the feet.
    let mut forward = cross(up, left);
    let height_of = |p: Vec3| dot(p, up) - lo_u;
    let feet = weighted_mean(smp.points.iter().zip(&smp.weights).filter(|(p, _)| height_of(**p) < 0.06 * h0).map(|(p, w)| (dot(*p, forward), *w)));
    let shins = weighted_mean(smp.points.iter().zip(&smp.weights).filter(|(p, _)| (0.12 * h0..=0.3 * h0).contains(&height_of(**p))).map(|(p, w)| (dot(*p, forward), *w)));
    let score = match (feet, shins) {
        (Some(f), Some(s)) => f - s,
        _ => 0.0,
    };
    let facing_ambiguous = score.abs() < 0.01 * h0;
    if score < 0.0 {
        left = scale(left, -1.0);
        l0 = -l0;
        forward = scale(forward, -1.0);
    }
    if facing_ambiguous {
        warnings.push("the feet do not point clearly forward: front and back may be swapped".to_string());
    } else {
        evidence.push(format!("facing: the feet reach {:.0}% of the height further forward than the shins", 100.0 * score.abs() / h0));
    }
    let f0 = weighted_mean(smp.points.iter().zip(&smp.weights).filter(|(p, _)| (0.55 * h0..=0.75 * h0).contains(&height_of(**p))).map(|(p, w)| (dot(*p, forward), *w)))
        .or_else(|| weighted_mean(smp.points.iter().zip(&smp.weights).map(|(p, w)| (dot(*p, forward), *w))))
        .unwrap_or(0.0);
    let origin = add(add(scale(left, l0), scale(up, lo_u)), scale(forward, f0));
    let frame = BodyFrame { origin, left, up, forward, height: h0 };
    let c: Vec<Vec3> = smp.points.iter().map(|p| frame.to_body(*p)).collect();
    // Lying down?
    let span = |k: usize| c.iter().map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max) - c.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min);
    let wide = span(0).max(span(2));
    if h0 < 0.35 * wide {
        return Err(unsuitable(&format!("it is {:.1}× wider than tall (lying down or flat)", wide / h0)));
    }
    // Slices.
    let bh = h0 / BINS as f64;
    let mut by_bin: Vec<Vec<u32>> = vec![Vec::new(); BINS];
    for (i, p) in c.iter().enumerate() {
        by_bin[((p[1] / bh).floor().max(0.0) as usize).min(BINS - 1)].push(i as u32);
    }
    limits.check()?;
    let gap = 0.025 * h0;
    let bins = by_bin.iter_mut().map(|ids| intervals(&c, ids, gap)).collect();
    let body = Body { c, w: &smp.weights, h: h0, bh, bins };
    // Crotch and legs.
    let mut crotch = None;
    let mut leg_bins = 0;
    for b in body.bin_of(0.12 * h0)..=body.bin_of(0.75 * h0) {
        if body.central(b).is_some() {
            crotch = Some(b);
            break;
        }
        if body.innermost(b, 1.0).is_some() && body.innermost(b, -1.0).is_some() {
            leg_bins += 1;
        }
    }
    let crotch = match crotch {
        Some(b) if leg_bins >= 3 => b,
        _ => return Err(unsuitable("no two separate legs were found under one body")),
    };
    let crotch_y = crotch as f64 * bh;
    evidence.push(format!("legs: separate left and right up to {:.0}% of the height", 100.0 * crotch_y / h0));
    let mut lm: BTreeMap<String, Vec3> = BTreeMap::new();
    let name = |base: &str, s: f64| if s > 0.0 { base.to_string() } else { format!("{base}_r") };
    let mut feet_found = 0u32;
    for s in [1.0, -1.0] {
        let leg_ids = |b0: usize, b1: usize| -> Vec<u32> { (b0..b1.min(crotch)).filter_map(|b| body.innermost(b, s)).flat_map(|i| i.members.iter().copied()).collect() };
        let hip_c = body.centroid(leg_ids(body.bin_of(crotch_y - 0.08 * h0), crotch).into_iter()).ok_or_else(|| unsuitable("a leg has no top"))?;
        let hip = [hip_c[0], crotch_y, hip_c[2]];
        let zr = |b: usize| -> Option<f64> {
            let iv = body.innermost(b, s)?;
            let zs = iv.members.iter().map(|&i| body.c[i as usize][2]);
            Some(zs.clone().fold(f64::NEG_INFINITY, f64::max) - zs.fold(f64::INFINITY, f64::min))
        };
        let mut shin: Vec<f64> = (body.bin_of(0.2 * h0)..=body.bin_of(0.35 * h0)).filter(|&b| b < crotch).filter_map(zr).collect();
        shin.sort_by(f64::total_cmp);
        let shin_extent = shin.get(shin.len() / 2).copied().unwrap_or(0.1 * h0);
        // Walk down the leg column from the shin; the ankle is the last bin
        // before the section widens into the foot.
        let start = body.bin_of(0.2 * h0).min(crotch.saturating_sub(1));
        let mut ankle_bin = None;
        for b in (0..=start).rev() {
            match zr(b) {
                Some(z) if z <= 1.3 * shin_extent => ankle_bin = Some(b),
                _ => break,
            }
        }
        let ankle_bin = match ankle_bin {
            Some(b) => b,
            None => {
                warnings.push(format!("the {} ankle was not found; it was placed at the bottom of the leg", if s > 0.0 { "left" } else { "right" }));
                (0..crotch).find(|&b| body.innermost(b, s).is_some()).unwrap_or(0)
            }
        };
        let ankle_c = body.centroid(body.innermost(ankle_bin, s).map(|i| i.members.clone()).unwrap_or_default().into_iter()).unwrap_or(hip);
        let ankle = [ankle_c[0], (ankle_bin as f64 + 0.5) * bh, ankle_c[2]];
        let foot: Vec<u32> = leg_ids(0, ankle_bin);
        let mut toe = foot.iter().copied().min_by(|&a, &b| body.c[a as usize][2].total_cmp(&body.c[b as usize][2]).then(a.cmp(&b))).map(|i| body.c[i as usize]).unwrap_or([ankle[0], 0.0, ankle[2]]);
        if ankle[2] - toe[2] < 0.04 * h0 {
            // No foot reaching forward: a short default foot, flagged.
            warnings.push(format!("no {} foot reaches forward; the toe was placed {:.0}% of the height in front of the ankle", if s > 0.0 { "left" } else { "right" }, 8.0));
            toe = [ankle[0], 0.0, ankle[2] - 0.08 * h0];
        } else {
            feet_found += 1;
        }
        let ball = [ankle[0] + 0.65 * (toe[0] - ankle[0]), toe[1], ankle[2] + 0.65 * (toe[2] - ankle[2])];
        let ky = 0.5 * (hip[1] + ankle[1]);
        let knee_c = body.centroid(leg_ids(body.bin_of(ky - 0.03 * h0), body.bin_of(ky + 0.03 * h0) + 1).into_iter()).unwrap_or(scale(add(hip, ankle), 0.5));
        lm.insert(name("hip", s), hip);
        lm.insert(name("knee", s), [knee_c[0], ky, knee_c[2]]);
        lm.insert(name("ankle", s), ankle);
        lm.insert(name("toe", s), toe);
        lm.insert(name("ball", s), ball);
    }
    limits.check()?;
    // Torso width.
    let yt = crotch_y + 0.25 * (h0 - crotch_y);
    let bt = body.bin_of(yt);
    let torso = (0..=3).flat_map(|d| [bt + d, bt.saturating_sub(d)]).find_map(|b| body.central(b.min(BINS - 1))).ok_or_else(|| unsuitable("no torso above the legs"))?;
    let half = torso.lo.abs().max(torso.hi.abs());
    // Arms.
    let reach_min = 1.25 * half + 0.02 * h0;
    let mut arms_found = 0;
    let mut shoulder_ys = Vec::new();
    for s in [1.0, -1.0] {
        let side = if s > 0.0 { "left" } else { "right" };
        let ids: Vec<u32> = (0..body.c.len() as u32).filter(|&i| {
            let p = body.c[i as usize];
            p[1] >= crotch_y && p[0] * s > reach_min
        }).collect();
        let reach = ids.iter().map(|&i| body.c[i as usize][0] * s).fold(0.0, f64::max);
        if ids.len() < 20 || reach - half < 0.08 * h0 {
            warnings.push(format!("no {side} arm stands out from the body; its landmarks keep the template defaults"));
            continue;
        }
        let inner = ids.iter().map(|&i| body.c[i as usize][0] * s).fold(f64::INFINITY, f64::min);
        let root = body.centroid(ids.iter().copied().filter(|&i| body.c[i as usize][0] * s < inner + 0.04 * h0)).ok_or_else(|| unsuitable("internal: empty arm"))?;
        let far = ids.iter().copied().max_by(|&a, &b| length(sub(body.c[a as usize], root)).total_cmp(&length(sub(body.c[b as usize], root))).then(b.cmp(&a))).map(|i| body.c[i as usize]).unwrap_or(root);
        let dir = normalize(sub(far, root)).unwrap_or([s, 0.0, 0.0]);
        let back = if dir[0].abs() > 1e-6 { ((root[0] * s - 1.1 * half) / (dir[0] * s).abs()).clamp(0.0, 0.1 * h0) } else { 0.0 };
        let shoulder = sub(root, scale(dir, back));
        let tip = far;
        let len = length(sub(tip, shoulder)).max(1e-12);
        let t_of = |p: Vec3| dot(sub(p, shoulder), dir) / len;
        let elbow = body.centroid(ids.iter().copied().filter(|&i| (0.42..=0.5).contains(&t_of(body.c[i as usize])))).unwrap_or(add(shoulder, scale(sub(tip, shoulder), 0.46)));
        let wrist = add(shoulder, scale(sub(tip, shoulder), 0.87));
        lm.insert(name("shoulder", s), shoulder);
        lm.insert(name("elbow", s), elbow);
        lm.insert(name("wrist", s), wrist);
        lm.insert(name("hand_tip", s), tip);
        shoulder_ys.push(shoulder[1]);
        arms_found += 1;
    }
    if arms_found > 0 {
        evidence.push(format!("arms: {arms_found} found beyond the torso half-width {:.3}", half));
    }
    // Centre line.
    let shoulder_y = if shoulder_ys.is_empty() { crotch_y + 0.58 * (h0 - crotch_y) } else { shoulder_ys.iter().sum::<f64>() / shoulder_ys.len() as f64 };
    let central_half = |b: usize| body.central(b).map_or(0.0, |i| i.lo.abs().max(i.hi.abs()));
    let (n0, n1) = (body.bin_of(shoulder_y + 0.03 * h0), body.bin_of(h0 - 0.06 * h0));
    let neck_bin = (n0..=n1.max(n0)).min_by(|&a, &b| central_half(a).total_cmp(&central_half(b)).then(a.cmp(&b))).unwrap_or(n0);
    let z_at = |b0: usize, b1: usize| -> f64 { body.centroid((b0..=b1.min(BINS - 1)).filter_map(|b| body.central(b)).flat_map(|i| i.members.iter().copied())).map_or(0.0, |p| p[2]) };
    let neck_y = (neck_bin as f64 + 0.5) * bh;
    lm.insert("head_base".to_string(), [0.0, neck_y, z_at(neck_bin.saturating_sub(1), neck_bin + 1)]);
    let top_z = body.centroid((0..body.c.len() as u32).filter(|&i| body.c[i as usize][1] > 0.97 * h0)).map_or(0.0, |p| p[2]);
    lm.insert("head_top".to_string(), [0.0, h0, top_z]);
    lm.insert("pelvis".to_string(), [0.0, crotch_y + 0.03 * h0, z_at(crotch, body.bin_of(crotch_y + 0.1 * h0))]);
    let chest_y = if shoulder_ys.is_empty() { lm["pelvis"][1] + 0.7 * (neck_y - lm["pelvis"][1]) } else { shoulder_y - 0.01 * h0 };
    lm.insert("chest".to_string(), [0.0, chest_y, z_at(body.bin_of(chest_y) - 1, body.bin_of(chest_y) + 1)]);
    let world = lm.iter().map(|(k, v)| (k.clone(), frame.to_world(*v))).collect();
    Ok(HumanoidLandmarks { frame, world, body: lm, arms_found, feet_found, facing_ambiguous, plane_guessed, crotch_height: crotch_y, samples: body.c.len(), warnings, evidence })
}

// --------------------------------------------------------------- proposal

fn dist(m: &BTreeMap<String, Vec3>, a: &str, b: &str) -> Option<f64> {
    Some(length(sub(*m.get(a)?, *m.get(b)?)))
}

/// Mean mirror error of the left/right pairs over the height.
fn symmetry_error(l: &HumanoidLandmarks) -> f64 {
    let mut errs = Vec::new();
    for (k, p) in &l.body {
        if let Some(q) = l.body.get(&format!("{k}_r")) {
            errs.push(length(sub([-p[0], p[1], p[2]], *q)) / l.frame.height);
        }
    }
    if errs.is_empty() { 0.0 } else { errs.iter().sum::<f64>() / errs.len() as f64 }
}

/// Proportions as fractions of the height, by [`RATIO_RANGES`] id.
pub fn proportions(l: &HumanoidLandmarks) -> BTreeMap<String, f64> {
    let h = l.frame.height;
    let b = &l.body;
    let mut out = BTreeMap::new();
    out.insert("crotch".to_string(), l.crotch_height / h);
    let mut legs = Vec::new();
    let mut arms = Vec::new();
    for sfx in ["", "_r"] {
        if let (Some(a), Some(c)) = (dist(b, &format!("hip{sfx}"), &format!("knee{sfx}")), dist(b, &format!("knee{sfx}"), &format!("ankle{sfx}"))) {
            legs.push((a + c) / h);
        }
        if let (Some(a), Some(c)) = (dist(b, &format!("shoulder{sfx}"), &format!("elbow{sfx}")), dist(b, &format!("elbow{sfx}"), &format!("wrist{sfx}"))) {
            arms.push((a + c) / h);
        }
    }
    if !legs.is_empty() {
        out.insert("leg".to_string(), legs.iter().sum::<f64>() / legs.len() as f64);
    }
    if !arms.is_empty() {
        out.insert("arm".to_string(), arms.iter().sum::<f64>() / arms.len() as f64);
    }
    if let Some(hb) = b.get("head_base") {
        out.insert("head".to_string(), (h - hb[1]) / h);
    }
    out
}

/// Landmarks of joints that should lie inside the body (tips excluded).
const INNER: [&str; 9] = ["pelvis", "chest", "head_base", "hip", "knee", "ankle", "shoulder", "elbow", "wrist"];

/// Estimate the landmarks of `mesh`, fit the biped template to them and
/// propose it as a new skeleton (one undo step). Formulas: module docs.
pub fn propose_humanoid(scene: &IrScene, mesh: MeshId, settings: &HumanoidSettings, limits: &Limits) -> Result<HumanoidOutput, AutoError> {
    let geo = Geo::from_scene(scene, mesh)?;
    limits.vertices(geo.positions.len())?;
    let l = estimate_in(&geo, settings, limits)?;
    limits.check()?;
    let template = match &settings.template {
        Some(t) => t.clone(),
        None => bw_templates::builtin().find("biped").ok_or_else(|| AutoError::Unsuitable("the built-in biped template is missing".to_string()))?.clone(),
    };
    let template = &template;
    let mut params = settings.params.clone();
    if params.get("size").is_none() {
        params.set("size", ParamValue::Float(l.frame.height));
    }
    let known: Vec<&str> = template.landmarks.iter().flat_map(|d| std::iter::once(d.name.as_str()).chain(d.mirror.as_deref())).collect();
    let placed: LandmarkPositions = l.body.iter().filter(|(k, _)| known.contains(&k.as_str())).map(|(k, v)| (k.clone(), *v)).collect();
    let mut canon = light(scene);
    canon.rig.symmetry.normal = [1.0, 0.0, 0.0];
    canon.rig.symmetry.offset = 0.0;
    let generated = generate(&canon, template, &params, &placed, Target::NewSkeleton { name: settings.skeleton_name.clone() }).map_err(|e| AutoError::Unsuitable(format!("the template could not be fitted: {e}")))?;
    let sk_id = generated.skeleton;
    let notes = generated.notes.clone();
    let cmds = place_rigidly(scene, generated.cmd, sk_id, &l.frame.matrix())?;
    let cmd = Cmd::Batch { label: "autorig:humanoid".to_string(), cmds };
    let mut work = light(scene);
    cmd.clone().apply(&mut work).map_err(|e| AutoError::Unsuitable(format!("the fitted rig does not apply: {}", e.message)))?;
    let bones = preview_bones(&work, sk_id, true);
    // Metrics.
    let sym = symmetry_error(&l);
    let props = proportions(&l);
    let mut met = 0usize;
    let mut checked = 0usize;
    let mut warnings = l.warnings.clone();
    for (id, lo, hi) in RATIO_RANGES {
        if let Some(v) = props.get(id) {
            checked += 1;
            if (lo..=hi).contains(v) {
                met += 1;
            } else {
                warnings.push(format!("{id} proportion {:.2} of the height is outside the usual {lo:.2}–{hi:.2}", v));
            }
        }
    }
    let ratios = if checked == 0 { 0.0 } else { met as f64 / checked as f64 };
    let inner: Vec<Vec3> = l.world.iter().filter(|(k, _)| INNER.contains(&k.trim_end_matches("_r"))).map(|(_, v)| *v).collect();
    let volume = Volume::new(&geo);
    let inside = volume.inside_ratio(&inner);
    let arms = l.arms_found as f64 / 2.0;
    let sym_score = 1.0 - (sym / 0.04).clamp(0.0, 1.0);
    let feet = 0.85f64.powi(2 - l.feet_found.min(2) as i32);
    let mut confidence = (0.3 + 0.25 * arms + 0.25 * sym_score + 0.2 * inside) * (0.5 + 0.5 * ratios) * feet;
    if l.facing_ambiguous {
        confidence *= 0.75;
    }
    let confidence = confidence.clamp(0.0, 1.0);
    if sym > 0.04 {
        warnings.push(format!("left and right landmarks differ by {:.1}% of the height", 100.0 * sym));
    }
    if volume.open {
        warnings.push("the mesh is not closed: the inside-volume measure is approximate".to_string());
    }
    let mut metrics = vec![
        Metric::new("humanoid.height", l.frame.height, "m", "height along the up direction"),
        Metric::new("humanoid.symmetry_error", sym, "", "mean left/right landmark mirror error over the height"),
        Metric::new("humanoid.joints_inside", inside, "", "share of inner joints inside the mesh volume (ray parity)"),
        Metric::new("humanoid.arms_found", l.arms_found as f64, "", "arms standing out from the body (0-2)"),
        Metric::new("humanoid.feet_found", l.feet_found as f64, "", "feet reaching forward of the ankle (0-2)"),
        Metric::new("humanoid.ratios_met", ratios, "", "share of body proportions in their usual range"),
        Metric::new("humanoid.facing_ambiguous", if l.facing_ambiguous { 1.0 } else { 0.0 }, "", "1 when front and back could not be told apart"),
        Metric::new("humanoid.samples", l.samples as f64, "", "surface samples analysed"),
        Metric::new("humanoid.bones", bones.len() as f64, "", "deforming bones proposed"),
    ];
    for (id, v) in &props {
        metrics.push(Metric::new(format!("humanoid.ratio.{id}"), *v, "", "fraction of the height"));
    }
    let mut evidence = l.evidence.clone();
    evidence.extend(notes);
    evidence.push("the symmetry plane of the scene is not changed; use the symmetry proposal for that".to_string());
    let preview = Preview { bones, points: l.world.iter().map(|(k, v)| (k.clone(), *v)).collect(), plane: Some(PreviewPlane { normal: l.frame.left, offset: dot(l.frame.left, l.frame.origin) }), regions: Vec::new() };
    let proposal = Proposal {
        id: "humanoid.biped".to_string(),
        kind: ProposalKind::Humanoid,
        label: format!("Humanoid rig ({} bones, {} arms found)", preview.bones.len(), l.arms_found),
        confidence,
        metrics,
        evidence,
        warnings,
        preview,
        cmd,
    };
    Ok(HumanoidOutput { landmarks: l, proposal })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::{TriMesh, humanoid, rotation_y, scene_of};
    use bw_math::mat4_transform_point;

    /// Ground truth of `testmesh::humanoid` (faces +Z, so its left is −X).
    fn truth() -> BTreeMap<String, Vec3> {
        let mut t = BTreeMap::new();
        let mut put = |k: &str, p: Vec3| {
            t.insert(k.to_string(), p);
        };
        put("head_top", [0.0, 1.8, 0.0]);
        put("head_base", [0.0, 1.53, 0.0]);
        put("chest", [0.0, 1.41, 0.0]);
        put("pelvis", [0.0, 0.93, 0.0]);
        for (sfx, x) in [("", -1.0), ("_r", 1.0)] {
            put(&format!("shoulder{sfx}"), [0.2 * x, 1.42, 0.0]);
            put(&format!("elbow{sfx}"), [0.5 * x, 1.42, 0.0]);
            put(&format!("wrist{sfx}"), [0.76 * x, 1.42, 0.0]);
            put(&format!("hand_tip{sfx}"), [0.85 * x, 1.42, 0.0]);
            put(&format!("hip{sfx}"), [0.1 * x, 0.92, 0.0]);
            put(&format!("knee{sfx}"), [0.1 * x, 0.5, 0.0]);
            put(&format!("ankle{sfx}"), [0.1 * x, 0.08, 0.0]);
            put(&format!("toe{sfx}"), [0.1 * x, 0.05, 0.3]);
        }
        t
    }

    /// An A-posed variant: arms 40° below horizontal.
    fn a_pose() -> TriMesh {
        let (rings, segs) = (8, 12);
        let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, rings, segs);
        let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, 8, segs)];
        let (c, s) = (40f64.to_radians().cos(), 40f64.to_radians().sin());
        for x in [-1.0, 1.0] {
            parts.push(tube([x * 0.2, 1.42, 0.0], [x * (0.2 + 0.6 * c), 1.42 - 0.6 * s, 0.0], 0.05));
            parts.push(tube([x * 0.1, 0.92, 0.0], [x * 0.1, 0.06, 0.0], 0.07));
            parts.push(tube([x * 0.1, 0.05, -0.04], [x * 0.1, 0.05, 0.26], 0.05));
        }
        TriMesh::union(&parts)
    }

    fn check(l: &HumanoidLandmarks, truth: &BTreeMap<String, Vec3>, m: &Mat4) {
        let tol = 0.06 * 1.8;
        for (k, t) in truth {
            let got = l.world.get(k).unwrap_or_else(|| panic!("missing landmark {k}"));
            let want = mat4_transform_point(m, *t);
            let e = length(sub(*got, want));
            assert!(e < tol, "{k}: got {got:?}, want {want:?} (error {e:.3})");
        }
    }

    #[test]
    fn t_pose_landmarks_match_ground_truth_and_rotate() {
        for deg in [0.0, 30.0] {
            let m = rotation_y(deg);
            let scene = scene_of(vec![humanoid(4).transformed(&m)]);
            let l = estimate_landmarks(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
            assert_eq!(l.arms_found, 2);
            assert!(!l.facing_ambiguous, "{:?}", l.warnings);
            check(&l, &truth(), &m);
        }
    }

    #[test]
    fn a_pose_landmarks_match_ground_truth() {
        let scene = scene_of(vec![a_pose()]);
        let l = estimate_landmarks(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
        let (c, s) = (40f64.to_radians().cos(), 40f64.to_radians().sin());
        let mut t = truth();
        for (sfx, x) in [("", -1.0), ("_r", 1.0)] {
            for (k, f) in [("elbow", 0.3), ("wrist", 0.56), ("hand_tip", 0.65)] {
                t.insert(format!("{k}{sfx}"), [x * (0.2 + f * c), 1.42 - f * s, 0.0]);
            }
        }
        check(&l, &t, &bw_math::IDENTITY);
    }

    #[test]
    fn humanoid_proposal_applies_validates_and_undoes() {
        let scene = scene_of(vec![humanoid(3).transformed(&rotation_y(30.0))]);
        let out = propose_humanoid(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
        let p = &out.proposal;
        assert_eq!(p.kind, ProposalKind::Humanoid);
        assert!(p.confidence >= 0.6, "{} {:?} {:?}", p.confidence, p.metrics, p.warnings);
        assert!(p.metric("humanoid.symmetry_error").unwrap() < 0.04);
        let mut s = scene.clone();
        let inverse = p.cmd.clone().apply(&mut s).unwrap();
        let issues = bw_ir::validate(&s);
        assert!(issues.iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{issues:?}");
        let sk = s.skeletons.last().unwrap();
        assert!(sk.bones.len() >= 15);
        assert!(sk.bones.iter().any(|b| b.symmetry_partner.is_some()));
        // The left hand ends up near the estimated left wrist.
        let w = sk.world_rest_matrices();
        let wrist = out.landmarks.world["wrist"];
        let near = sk.bones.iter().enumerate().map(|(i, _)| length(sub(bw_core::rig_tools::head_of(&w[i]), wrist))).fold(f64::INFINITY, f64::min);
        assert!(near < 0.05, "no bone starts at the wrist ({near})");
        // Normal edits still work, and the inverse restores the scene.
        let b = sk.bones[1].id;
        let id = sk.id;
        let mut s2 = s.clone();
        bw_core::Cmd::RenameBone { skeleton: id, bone_id: b, name: "edited".into() }.apply(&mut s2).unwrap();
        inverse.apply(&mut s).unwrap();
        assert_eq!(s, scene);
    }

    #[test]
    fn snake_is_unsuitable_with_a_reason() {
        let snake = TriMesh::tube([0.0, 0.1, -1.5], [0.0, 0.1, 1.5], 0.1, 24, 12);
        let scene = scene_of(vec![snake]);
        match propose_humanoid(&scene, 1, &HumanoidSettings::default(), &Limits::default()) {
            Err(AutoError::Unsuitable(m)) => assert!(m.contains("humanoid"), "{m}"),
            other => panic!("expected Unsuitable, got {:?}", other.map(|o| o.proposal.label)),
        }
        // Standing up, a pole has no legs.
        let pole = scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.2, 12, 12)]);
        assert!(matches!(estimate_landmarks(&pole, 1, &HumanoidSettings::default(), &Limits::default()), Err(AutoError::Unsuitable(_))));
    }

    #[test]
    fn armless_and_featureless_feet_lower_confidence_with_warnings() {
        // No arms, feet without toes: facing is ambiguous, arms missing.
        let mut parts = vec![TriMesh::tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18, 8, 12), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, 8, 12)];
        for x in [-1.0, 1.0] {
            parts.push(TriMesh::tube([x * 0.1, 0.92, 0.0], [x * 0.1, 0.0, 0.0], 0.07, 8, 12));
        }
        let scene = scene_of(vec![TriMesh::union(&parts)]);
        let out = propose_humanoid(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
        assert_eq!(out.landmarks.arms_found, 0);
        assert!(out.landmarks.facing_ambiguous);
        assert!(out.proposal.confidence < 0.6, "{}", out.proposal.confidence);
        assert!(out.proposal.warnings.iter().any(|w| w.contains("arm")));
        assert!(out.proposal.warnings.iter().any(|w| w.contains("front and back")));
        let mut s = scene.clone();
        out.proposal.cmd.clone().apply(&mut s).unwrap();
    }

    #[test]
    fn deterministic_cancellable_and_bounded() {
        let scene = scene_of(vec![humanoid(3)]);
        let a = propose_humanoid(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
        let b = propose_humanoid(&scene, 1, &HumanoidSettings::default(), &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&a.proposal).unwrap(), serde_json::to_string(&b.proposal).unwrap());
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(propose_humanoid(&scene, 1, &HumanoidSettings::default(), &l).unwrap_err(), AutoError::Cancelled);
        let l = Limits { max_vertices: 10, ..Default::default() };
        assert!(matches!(propose_humanoid(&scene, 1, &HumanoidSettings::default(), &l), Err(AutoError::TooLarge(_))));
        assert_eq!(propose_humanoid(&scene, 99, &HumanoidSettings::default(), &Limits::default()).unwrap_err(), AutoError::NoMesh);
    }

    #[test]
    fn a_given_plane_is_used() {
        let m = rotation_y(30.0);
        let scene = scene_of(vec![humanoid(3).transformed(&m)]);
        let n = mat4_transform_point(&m, [1.0, 0.0, 0.0]);
        let s = HumanoidSettings { plane: Some(PreviewPlane { normal: n, offset: 0.0 }), ..Default::default() };
        let l = estimate_landmarks(&scene, 1, &s, &Limits::default()).unwrap();
        assert!(!l.plane_guessed);
        assert!(length(sub(l.frame.left, scale(n, -1.0))) < 1e-9, "{:?}", l.frame.left);
    }

    #[test]
    fn samples_cover_the_surface_and_respect_the_cap() {
        let tris = [[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]];
        // Longest edge √2 at spacing 0.1: k = 15, k² samples.
        let s = surface_samples(&tris, 0.1, 10_000, &Limits::default()).unwrap();
        assert_eq!(s.points.len(), 225);
        assert!((s.weights.iter().sum::<f64>() - 0.5).abs() < 1e-12);
        assert!(s.points.iter().all(|p| p[0] >= 0.0 && p[1] >= 0.0 && p[0] + p[1] <= 1.0));
        let s = surface_samples(&tris, 0.001, 50, &Limits::default()).unwrap();
        assert!(s.points.len() <= 64, "{}", s.points.len());
    }
}
