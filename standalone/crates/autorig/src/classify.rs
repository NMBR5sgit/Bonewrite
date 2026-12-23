//! Chain classification (spec §11.2 "Classify likely appendages and body
//! regions; suggest root, spine, limbs, wings, tail, jaw, and repeated
//! chains"; ADR-0031).
//!
//! Rules, in order, per island (`h` is height along `up`, normalised to the
//! island's skeleton; `lat` the signed distance to the symmetry plane):
//!
//! 1. **Side.** A chain whose mean `|lat|` (start junction excluded) exceeds
//!    `max(0.75 × its mean radius, 2% of the island size)` is Left
//!    (`lat > 0`) or Right; otherwise Center. The plane is oriented so that
//!    +normal is the character's left in the template convention (biped:
//!    +X left, forward −Z): when feet are found, forward is the mean
//!    horizontal ankle→toe direction and left = forward × up.
//! 2. **Pairs.** Left and right chains are matched greedily by mirror cost
//!    (mean distance between one chain and the reflection of the other,
//!    both resampled to 8 points, over the mean length); accepted below
//!    0.25 with lengths within 1.5×.
//! 3. **Legs**: terminal chains whose tip is in the lowest quarter
//!    (`h < 0.25`) and that descend by at least a quarter of their length.
//! 4. **Arms / wings**: other lateral terminal chains; a wing when its tip
//!    reaches farther from the plane than 0.8 × the island's height.
//! 5. **Head**: the central terminal chain with the best
//!    `h(tip) + 0.5 × relative radius`. **Tail**: another central terminal
//!    chain pointing away from the head (horizontal cosine < −0.2).
//!    **Jaw**: a central terminal chain that starts where the head starts,
//!    is shorter and ends lower; never claimed otherwise.
//! 6. **Core** (non-terminal) chains: *neck* when it ends where only the
//!    head starts; *pelvis* when it is a root chain ending where legs start;
//!    otherwise *spine*. An island with one chain is a spine.
//! 7. **Repeated chains**: three or more legs (arms, wings) are numbered
//!    front to back (`leg_1` … `leg_k`; a left/right pair shares its number).
//!
//! Every label carries a confidence (formulas on [`ChainKind`]) and the
//! evidence behind it. Anything else stays `chain_N` with confidence 0:
//! never forced.

use bw_ir::{BoneRole, BoneSide};
use bw_math::{Vec3, cross, dot, length, normalize, scale, sub};
use serde::{Deserialize, Serialize};

use crate::proposal::PreviewPlane;
use crate::skeleton::{CurveSkeleton, NONE, SkelChain, resample};

/// What a chain is.
///
/// Confidence formulas (`paired` is 1 for a matched left/right pair, `h`
/// the normalised tip height):
/// - leg `0.5 + 0.3·clamp((0.25 − h)/0.25) + 0.2·paired`
/// - arm `0.45 + 0.25·paired + 0.3·clamp(1 − |h − 0.65|/0.65)`
/// - wing `0.45 + 0.25·paired + 0.3·clamp((reach/height − 0.8)/0.8)`
/// - head `0.4 + 0.4·h + 0.2·[only candidate]`
/// - tail `0.4 + 0.4·clamp(−cos to head) + 0.2·[tapers]`
/// - jaw 0.4; neck, pelvis, spine 0.6 (0.5 for a lone chain); unknown 0.
/// - Repeated chains are scaled by `1 − 0.5·clamp(length spread)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainKind {
    Pelvis,
    Spine,
    Neck,
    Head,
    Tail,
    Leg,
    Arm,
    Wing,
    Jaw,
    Unknown,
}

impl ChainKind {
    pub fn role(self) -> BoneRole {
        match self {
            Self::Pelvis | Self::Spine | Self::Neck | Self::Head => BoneRole::Spine,
            Self::Tail => BoneRole::Tail,
            Self::Leg | Self::Arm => BoneRole::Limb,
            Self::Wing => BoneRole::Wing,
            Self::Jaw => BoneRole::Jaw,
            Self::Unknown => BoneRole::Free,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Pelvis => "pelvis",
            Self::Spine => "spine",
            Self::Neck => "neck",
            Self::Head => "head",
            Self::Tail => "tail",
            Self::Leg => "leg",
            Self::Arm => "arm",
            Self::Wing => "wing",
            Self::Jaw => "jaw",
            Self::Unknown => "chain",
        }
    }
}

/// The label of one chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainLabel {
    pub chain: u32,
    pub kind: ChainKind,
    /// Bone-name stem: `leg`, `leg_2`, `spine_2`, `chain_7` ...
    pub name: String,
    /// Number within a repeated group (1-based).
    pub index: Option<u32>,
    pub side: BoneSide,
    /// The mirrored chain.
    pub partner: Option<u32>,
    pub confidence: f64,
    pub evidence: Vec<String>,
}

/// A matched left/right pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainPair {
    pub left: u32,
    pub right: u32,
    /// Mirror cost (0 = perfect mirror images).
    pub cost: f64,
}

/// k similar chains of one kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepeatGroup {
    pub kind: ChainKind,
    pub island: u32,
    /// In numbering order.
    pub chains: Vec<u32>,
    /// `(max − min) / median` of their lengths.
    pub length_spread: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClassifySettings {
    pub up: Vec3,
    /// From the symmetry analyser; `None`: guessed from the skeleton.
    pub plane: Option<PreviewPlane>,
}

impl Default for ClassifySettings {
    fn default() -> Self {
        Self { up: [0.0, 1.0, 0.0], plane: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Classification {
    pub up: Vec3,
    /// Oriented: +normal is the character's left.
    pub plane: PreviewPlane,
    pub plane_guessed: bool,
    /// Horizontal forward (−Z in the template convention).
    pub forward: Vec3,
    /// Forward came from the feet (otherwise it is `up × normal`).
    pub forward_from_feet: bool,
    /// One per chain, same order as [`CurveSkeleton::chains`].
    pub labels: Vec<ChainLabel>,
    pub pairs: Vec<ChainPair>,
    /// `(2·pairs / lateral chains) × mean(1 − cost/0.25)`; 1 without
    /// lateral chains.
    pub pairing_quality: f64,
    pub repeated: Vec<RepeatGroup>,
    pub evidence: Vec<String>,
    pub warnings: Vec<String>,
}

impl Classification {
    pub fn of_kind(&self, kind: ChainKind) -> Vec<&ChainLabel> {
        self.labels.iter().filter(|l| l.kind == kind).collect()
    }
}

const PAIR_COST_MAX: f64 = 0.25;

fn clamp01(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

fn reflect(pl: &PreviewPlane, p: Vec3) -> Vec3 {
    sub(p, scale(pl.normal, 2.0 * (dot(pl.normal, p) - pl.offset)))
}

/// Orthonormal horizontal basis for `up`.
fn horizontal_basis(up: Vec3) -> (Vec3, Vec3) {
    let x = if dot(up, [1.0, 0.0, 0.0]).abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 0.0, 1.0] };
    let e1 = normalize(sub(x, scale(up, dot(x, up)))).unwrap_or([1.0, 0.0, 0.0]);
    let e2 = cross(up, e1);
    (e1, e2)
}

/// Mean distance from each reflected point to the nearest point.
fn mirror_residual(points: &[Vec3], pl: &PreviewPlane) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0;
    for p in points {
        let r = reflect(pl, *p);
        sum += points.iter().map(|q| length(sub(r, *q))).fold(f64::INFINITY, f64::min);
    }
    sum / points.len() as f64
}

/// A symmetry plane through the centroid of `points`, normal to one of the
/// two horizontal principal directions: whichever mirrors the points onto
/// themselves best (ties: the first).
pub fn guess_plane(points: &[Vec3], up: Vec3) -> PreviewPlane {
    let up = normalize(up).unwrap_or([0.0, 1.0, 0.0]);
    let (e1, e2) = horizontal_basis(up);
    if points.is_empty() {
        return PreviewPlane { normal: e1, offset: 0.0 };
    }
    let n = points.len() as f64;
    let c = scale(points.iter().fold([0.0; 3], |a, p| bw_math::add(a, *p)), 1.0 / n);
    let (mut a, mut b, mut d) = (0.0, 0.0, 0.0);
    for p in points {
        let q = sub(*p, c);
        let (x, y) = (dot(q, e1), dot(q, e2));
        a += x * x;
        b += x * y;
        d += y * y;
    }
    let th = 0.5 * (2.0 * b).atan2(a - d);
    let v1 = bw_math::add(scale(e1, th.cos()), scale(e2, th.sin()));
    let v2 = bw_math::add(scale(e1, -th.sin()), scale(e2, th.cos()));
    let mut best: Option<(f64, PreviewPlane)> = None;
    for v in [v1, v2] {
        let k = (0..3).max_by(|&i, &j| v[i].abs().total_cmp(&v[j].abs()).then(j.cmp(&i))).unwrap_or(0);
        let v = if v[k] < 0.0 { scale(v, -1.0) } else { v };
        let pl = PreviewPlane { normal: v, offset: dot(v, c) };
        let r = mirror_residual(points, &pl);
        if best.as_ref().is_none_or(|b| r < b.0 - 1e-12) {
            best = Some((r, pl));
        }
    }
    best.map_or(PreviewPlane { normal: e1, offset: dot(e1, c) }, |b| b.1)
}

/// The point of `ch` farthest from its base→tip chord (an ankle in an L-
/// shaped leg), searched over the lower `from..` part of the arc.
pub(crate) fn corner(ch: &SkelChain, from: f64) -> Option<Vec3> {
    let (a, b) = (ch.base(), ch.tip());
    let d = normalize(sub(b, a))?;
    let mut acc = 0.0;
    let mut best: Option<(f64, Vec3)> = None;
    for w in ch.points.windows(2) {
        acc += length(sub(w[1], w[0]));
        if acc < from * ch.length {
            continue;
        }
        let q = sub(w[1], a);
        let dist = length(sub(q, scale(d, dot(q, d))));
        if best.is_none_or(|x| dist > x.0) {
            best = Some((dist, w[1]));
        }
    }
    best.filter(|b| b.0 > 1e-9).map(|b| b.1)
}

struct Feat {
    tip_h: f64,
    descent: f64,
    mean_lat: f64,
    tip_lat: f64,
    radius: f64,
}

/// Label every chain of `sk`.
pub fn classify(sk: &CurveSkeleton, s: &ClassifySettings) -> Classification {
    let up = normalize(s.up).unwrap_or([0.0, 1.0, 0.0]);
    let main_island = sk.roots.first().map(|&r| sk.nodes[r as usize].island);
    let main_points: Vec<Vec3> = sk.chains.iter().filter(|c| Some(c.island) == main_island).flat_map(|c| c.points.iter().copied()).collect();
    let (mut plane, plane_guessed) = match s.plane.and_then(|p| normalize(p.normal).map(|n| (n, p))) {
        Some((n, p)) => {
            let len = length(p.normal);
            (PreviewPlane { normal: n, offset: p.offset / len }, false)
        }
        None => (guess_plane(&main_points, up), true),
    };
    let mut evidence = Vec::new();
    let mut warnings = Vec::new();
    if plane_guessed {
        evidence.push(format!("symmetry plane guessed from the skeleton: normal {:?}", round3(plane.normal)));
    }
    let n = sk.chains.len();
    let mut labels: Vec<ChainLabel> = (0..n as u32)
        .map(|c| ChainLabel { chain: c, kind: ChainKind::Unknown, name: format!("chain_{c}"), index: None, side: BoneSide::Center, partner: None, confidence: 0.0, evidence: Vec::new() })
        .collect();
    // Height ranges per island.
    let islands: Vec<u32> = {
        let mut v: Vec<u32> = sk.chains.iter().map(|c| c.island).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut range = std::collections::BTreeMap::new();
    for &i in &islands {
        let hs: Vec<f64> = sk.chains.iter().filter(|c| c.island == i).flat_map(|c| c.points.iter().map(|p| dot(*p, up))).collect();
        let lo = hs.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = hs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let pts: Vec<Vec3> = sk.chains.iter().filter(|c| c.island == i).flat_map(|c| c.points.iter().copied()).collect();
        let size = crate::skeleton::diagonal(pts.into_iter());
        range.insert(i, (lo, (hi - lo).max(1e-12), size.max(1e-12)));
    }
    let hn = |c: &SkelChain, p: Vec3| {
        let (lo, he, _) = range[&c.island];
        (dot(p, up) - lo) / he
    };
    // Legs first: they give forward, which orients the plane.
    let mut is_leg = vec![false; n];
    for (i, c) in sk.chains.iter().enumerate() {
        let tip_h = hn(c, c.tip());
        let descent = dot(sub(c.base(), c.tip()), up);
        if c.terminal && tip_h < 0.25 && descent > 0.25 * c.length {
            is_leg[i] = true;
        }
    }
    let mut fsum = [0.0; 3];
    let mut fabs = 0.0;
    for (i, c) in sk.chains.iter().enumerate() {
        if !is_leg[i] {
            continue;
        }
        if let Some(k) = corner(c, 0.5) {
            let f = sub(c.tip(), k);
            let fh = sub(f, scale(up, dot(f, up)));
            if length(fh) > 0.1 * c.length {
                fsum = bw_math::add(fsum, fh);
                fabs += length(fh);
            }
        }
    }
    let mut forward_from_feet = false;
    if fabs > 0.0 && length(fsum) > 0.5 * fabs
        && let Some(f) = normalize(fsum)
    {
        let left = normalize(cross(f, up));
        if let Some(left) = left
            && dot(left, plane.normal).abs() > 0.5
        {
            forward_from_feet = true;
            if dot(left, plane.normal) < 0.0 {
                plane = PreviewPlane { normal: scale(plane.normal, -1.0), offset: -plane.offset };
            }
            evidence.push("forward direction taken from the feet".to_string());
        }
    }
    let forward = normalize(cross(up, plane.normal)).unwrap_or([0.0, 0.0, -1.0]);
    let lat = |p: Vec3| dot(plane.normal, p) - plane.offset;
    let feats: Vec<Feat> = sk
        .chains
        .iter()
        .map(|c| {
            let inner: &[Vec3] = if c.points.len() > 1 { &c.points[1..] } else { &c.points[..] };
            let mean_lat = inner.iter().map(|p| lat(*p)).sum::<f64>() / inner.len().max(1) as f64;
            Feat { tip_h: hn(c, c.tip()), descent: dot(sub(c.base(), c.tip()), up), mean_lat, tip_lat: lat(c.tip()), radius: c.mean_radius() }
        })
        .collect();
    for (i, c) in sk.chains.iter().enumerate() {
        let size = range[&c.island].2;
        let tol = (0.75 * feats[i].radius).max(0.02 * size);
        labels[i].side = if feats[i].mean_lat > tol {
            BoneSide::Left
        } else if feats[i].mean_lat < -tol {
            BoneSide::Right
        } else {
            BoneSide::Center
        };
    }
    // Pairs.
    let mut cands: Vec<(f64, u32, u32)> = Vec::new();
    for (i, a) in sk.chains.iter().enumerate() {
        if labels[i].side != BoneSide::Left {
            continue;
        }
        for (j, b) in sk.chains.iter().enumerate() {
            if labels[j].side != BoneSide::Right || a.island != b.island || a.terminal != b.terminal {
                continue;
            }
            let ratio = a.length / b.length.max(1e-12);
            if !(1.0 / 1.5..=1.5).contains(&ratio) {
                continue;
            }
            let pa = resample(&a.points, 7);
            let pb = resample(&b.points, 7);
            let d = pa.iter().zip(&pb).map(|(x, y)| length(sub(*x, reflect(&plane, *y)))).sum::<f64>() / pa.len() as f64;
            let cost = d / (0.5 * (a.length + b.length)).max(1e-12);
            if cost < PAIR_COST_MAX {
                cands.push((cost, i as u32, j as u32));
            }
        }
    }
    cands.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut pairs = Vec::new();
    for (cost, a, b) in cands {
        if labels[a as usize].partner.is_none() && labels[b as usize].partner.is_none() {
            labels[a as usize].partner = Some(b);
            labels[b as usize].partner = Some(a);
            pairs.push(ChainPair { left: a, right: b, cost });
        }
    }
    let lateral = labels.iter().filter(|l| matches!(l.side, BoneSide::Left | BoneSide::Right)).count();
    let pairing_quality = if lateral == 0 {
        1.0
    } else {
        let mean = pairs.iter().map(|p| 1.0 - p.cost / PAIR_COST_MAX).sum::<f64>() / pairs.len().max(1) as f64;
        clamp01((2.0 * pairs.len() as f64 / lateral as f64) * if pairs.is_empty() { 0.0 } else { mean })
    };
    let paired = |l: &ChainLabel| if l.partner.is_some() { 1.0 } else { 0.0 };
    // Per-island labelling.
    for &isl in &islands {
        let ids: Vec<usize> = (0..n).filter(|&i| sk.chains[i].island == isl).collect();
        let (_, height, _) = range[&isl];
        if ids.len() == 1 {
            let i = ids[0];
            set(&mut labels[i], ChainKind::Spine, 0.5, "the island has a single chain: its body axis".to_string());
            labels[i].side = BoneSide::Center;
            continue;
        }
        for &i in &ids {
            let c = &sk.chains[i];
            let f = &feats[i];
            if is_leg[i] {
                let conf = 0.5 + 0.3 * clamp01((0.25 - f.tip_h) / 0.25) + 0.2 * paired(&labels[i]);
                set(&mut labels[i], ChainKind::Leg, conf, format!("ends lowest (tip height {:.2} of the body) and descends {:.0}% of its length", f.tip_h, 100.0 * f.descent / c.length.max(1e-12)));
            } else if c.terminal && labels[i].side != BoneSide::Center {
                let ratio = f.tip_lat.abs() / height;
                if ratio > 0.8 {
                    let conf = 0.45 + 0.25 * paired(&labels[i]) + 0.3 * clamp01((ratio - 0.8) / 0.8);
                    set(&mut labels[i], ChainKind::Wing, conf, format!("lateral, reaching {ratio:.2}× the body height from the plane (wide, bird-like)"));
                } else {
                    let conf = 0.45 + 0.25 * paired(&labels[i]) + 0.3 * clamp01(1.0 - (f.tip_h - 0.65).abs() / 0.65);
                    set(&mut labels[i], ChainKind::Arm, conf, format!("lateral, mid-height (tip height {:.2}), reaching {ratio:.2}× the body height", f.tip_h));
                }
            }
        }
        // Head, tail, jaw among the central extremities.
        let central: Vec<usize> = ids.iter().copied().filter(|&i| sk.chains[i].terminal && labels[i].kind == ChainKind::Unknown && labels[i].side == BoneSide::Center).collect();
        let rmax = central.iter().map(|&i| feats[i].radius).fold(0.0, f64::max).max(1e-12);
        let score = |i: usize| feats[i].tip_h + 0.5 * feats[i].radius / rmax;
        let head = central.iter().copied().max_by(|&a, &b| score(a).total_cmp(&score(b)).then(b.cmp(&a)));
        if let Some(h) = head {
            let conf = 0.4 + 0.4 * clamp01(feats[h].tip_h) + if central.len() == 1 { 0.2 } else { 0.0 };
            set(&mut labels[h], ChainKind::Head, conf, format!("central extremity, highest and thickest (tip height {:.2})", feats[h].tip_h));
            let hc = &sk.chains[h];
            let hdir = horiz(sub(hc.tip(), hc.base()), up);
            for &i in &central {
                if i == h {
                    continue;
                }
                let c = &sk.chains[i];
                if c.nodes[0] == hc.nodes[0] && c.length < hc.length && dot(c.tip(), up) < dot(hc.tip(), up) {
                    set(&mut labels[i], ChainKind::Jaw, 0.4, "central extremity forking from the head's base, shorter and lower than the head".to_string());
                    continue;
                }
                let cdir = horiz(sub(c.tip(), c.base()), up);
                let cos = match (hdir, cdir) {
                    (Some(a), Some(b)) => dot(a, b),
                    _ => 0.0,
                };
                if cos < -0.2 {
                    let tapers = c.radii.last().copied().unwrap_or(0.0) < c.radii.get(1).copied().unwrap_or(0.0);
                    let conf = 0.4 + 0.4 * clamp01(-cos) + if tapers { 0.2 } else { 0.0 };
                    set(&mut labels[i], ChainKind::Tail, conf, format!("central extremity pointing away from the head (cos {cos:.2}){}", if tapers { ", tapering" } else { "" }));
                }
            }
        }
        // Core chains.
        let starts = |node: u32, kind: ChainKind, labels: &[ChainLabel]| ids.iter().any(|&j| sk.chains[j].nodes[0] == node && labels[j].kind == kind);
        let head_start = head.map(|h| sk.chains[h].nodes[0]);
        for &i in &ids {
            let c = &sk.chains[i];
            if c.terminal || labels[i].kind != ChainKind::Unknown {
                continue;
            }
            let end = c.nodes[c.nodes.len() - 1];
            let lateral_here = starts(end, ChainKind::Arm, &labels) || starts(end, ChainKind::Wing, &labels);
            if Some(end) == head_start && !lateral_here && !starts(end, ChainKind::Leg, &labels) {
                set(&mut labels[i], ChainKind::Neck, 0.6, "ends where only the head starts".to_string());
            } else if c.parent.is_none() && starts(end, ChainKind::Leg, &labels) && !lateral_here && head_start != Some(end) {
                set(&mut labels[i], ChainKind::Pelvis, 0.6, "runs from the root to where the legs start".to_string());
            } else {
                set(&mut labels[i], ChainKind::Spine, 0.6, "joins two branch points of the body".to_string());
            }
        }
        // Mixed pairs follow the more confident member.
        for p in &pairs {
            let (a, b) = (p.left as usize, p.right as usize);
            if sk.chains[a].island != isl || labels[a].kind == labels[b].kind {
                continue;
            }
            let (from, to) = if labels[a].confidence >= labels[b].confidence { (a, b) } else { (b, a) };
            warnings.push(format!("chains {from} and {to} mirror each other but were labelled {} and {}; both are now {}", labels[from].kind.tag(), labels[to].kind.tag(), labels[from].kind.tag()));
            let (k, conf) = (labels[from].kind, labels[from].confidence * 0.8);
            set(&mut labels[to], k, conf, format!("mirror partner of chain {from}"));
        }
    }
    // Names, numbering and repeated groups.
    let mut repeated = Vec::new();
    for &isl in &islands {
        for kind in [ChainKind::Pelvis, ChainKind::Spine, ChainKind::Neck, ChainKind::Head, ChainKind::Tail, ChainKind::Leg, ChainKind::Arm, ChainKind::Wing, ChainKind::Jaw] {
            let mut ids: Vec<usize> = (0..n).filter(|&i| sk.chains[i].island == isl && labels[i].kind == kind).collect();
            if ids.is_empty() {
                continue;
            }
            let stem = kind.tag();
            let limb = matches!(kind, ChainKind::Leg | ChainKind::Arm | ChainKind::Wing);
            let clash = ids.iter().enumerate().any(|(x, &i)| ids[x + 1..].iter().any(|&j| labels[i].side == labels[j].side));
            if limb && (ids.len() >= 3 || clash) {
                // Front to back; a pair shares its number.
                let key = |i: usize| -> f64 {
                    let c = &sk.chains[i];
                    let b = match labels[i].partner {
                        Some(p) => scale(bw_math::add(c.base(), sk.chains[p as usize].base()), 0.5),
                        None => c.base(),
                    };
                    -dot(b, forward)
                };
                ids.sort_by(|&a, &b| key(a).total_cmp(&key(b)).then(side_rank(labels[a].side).cmp(&side_rank(labels[b].side))).then(a.cmp(&b)));
                let lens: Vec<f64> = ids.iter().map(|&i| sk.chains[i].length).collect();
                let mut sorted = lens.clone();
                sorted.sort_by(f64::total_cmp);
                let median = sorted[sorted.len() / 2].max(1e-12);
                let spread = (sorted[sorted.len() - 1] - sorted[0]) / median;
                let mut next = 1u32;
                let mut order = Vec::new();
                for &i in &ids {
                    if labels[i].index.is_some() {
                        continue;
                    }
                    let k = next;
                    next += 1;
                    let scale_c = 1.0 - 0.5 * clamp01(spread);
                    for j in std::iter::once(i).chain(labels[i].partner.map(|p| p as usize)) {
                        if labels[j].kind != kind {
                            continue;
                        }
                        labels[j].index = Some(k);
                        labels[j].name = format!("{stem}_{k}");
                        if ids.len() >= 3 {
                            labels[j].confidence *= scale_c;
                            labels[j].evidence.push(format!("one of {} similar {stem} chains (length spread {spread:.2})", ids.len()));
                        }
                        order.push(j as u32);
                    }
                }
                if ids.len() >= 3 {
                    repeated.push(RepeatGroup { kind, island: isl, chains: order, length_spread: spread });
                }
            } else if ids.len() == 1 || limb {
                for &i in &ids {
                    labels[i].name = stem.to_string();
                }
            } else {
                for (k, &i) in ids.iter().enumerate() {
                    labels[i].name = if k == 0 { stem.to_string() } else { format!("{stem}_{}", k + 1) };
                }
            }
        }
    }
    // Central chains never carry a side; unknown chains keep their geometric side.
    for l in &mut labels {
        if matches!(l.kind, ChainKind::Pelvis | ChainKind::Spine | ChainKind::Neck | ChainKind::Head | ChainKind::Tail | ChainKind::Jaw) && l.partner.is_none() {
            l.side = BoneSide::Center;
        }
        if l.kind == ChainKind::Unknown {
            l.evidence.push("no rule matched; left as a generic chain".to_string());
        }
    }
    let counts: Vec<String> = [ChainKind::Leg, ChainKind::Arm, ChainKind::Wing, ChainKind::Head, ChainKind::Tail, ChainKind::Jaw]
        .iter()
        .filter_map(|&k| {
            let c = labels.iter().filter(|l| l.kind == k).count();
            (c > 0).then(|| format!("{c} {}", k.tag()))
        })
        .collect();
    if !counts.is_empty() {
        evidence.push(format!("labelled: {}", counts.join(", ")));
    }
    let unknown = labels.iter().filter(|l| l.kind == ChainKind::Unknown).count();
    if unknown > 0 {
        warnings.push(format!("{unknown} chain(s) could not be labelled and are named chain_N"));
    }
    let _ = NONE;
    Classification { up, plane, plane_guessed, forward, forward_from_feet, labels, pairs, pairing_quality, repeated, evidence, warnings }
}

fn side_rank(s: BoneSide) -> u8 {
    match s {
        BoneSide::Left => 0,
        BoneSide::Right => 1,
        _ => 2,
    }
}

fn horiz(v: Vec3, up: Vec3) -> Option<Vec3> {
    normalize(sub(v, scale(up, dot(v, up))))
}

fn set(l: &mut ChainLabel, kind: ChainKind, confidence: f64, why: String) {
    l.kind = kind;
    l.confidence = clamp01(confidence);
    l.evidence.push(why);
}

fn round3(v: Vec3) -> Vec3 {
    v.map(|x| (x * 1000.0).round() / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessed_plane_mirrors_points() {
        let pts = [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [2.0, 1.0, 0.3], [-2.0, 1.0, 0.3], [0.0, 2.0, 0.1]];
        let p = guess_plane(&pts, [0.0, 1.0, 0.0]);
        assert!(p.normal[0].abs() > 0.99, "{p:?}");
        assert!(p.offset.abs() < 1e-9);
        assert!(mirror_residual(&pts, &p) < 0.05);
    }

    #[test]
    fn roles_and_tags() {
        assert_eq!(ChainKind::Leg.role(), BoneRole::Limb);
        assert_eq!(ChainKind::Wing.role(), BoneRole::Wing);
        assert_eq!(ChainKind::Unknown.tag(), "chain");
    }
}
