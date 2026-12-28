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
//!
//! An arm hanging at the side (from about 85 degrees down) leaves too
//! little outward of the shoulder; [`hanging_arm_direction`] reads it from
//! horizontal cross-sections of the mesh instead.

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

/// Hanging-arm reader: the first slab below the shoulder, the last and the
/// step between slabs, as fractions of the arm's reach.
const SLAB_FIRST: f64 = 0.15;
const SLAB_LAST: f64 = 0.95;
const SLAB_STEP: f64 = 0.05;
/// The arm must be found in at least this many consecutive slabs ...
const MIN_SLABS: usize = 7;
/// ... starting in one of the first this many.
const START_WITHIN: usize = 6;
/// Slabs down to 0.8 reach (where the hand ends) count for the confidence.
const CONFIDENCE_SLABS: f64 = 14.0;
/// Widest arm cross-section, of the reach (wider is the body).
const MAX_ARM_WIDTH: f64 = 0.4;
/// Shortest arm cross-section outline, of the reach (shorter is a strap, a
/// strand of hair, a stray shell).
const MIN_ARM_OUTLINE: f64 = 0.1;
/// The arm hangs within this lateral distance of the shoulder, of the reach.
const MAX_SIDEWAYS: f64 = 0.3;
/// Fastest the arm's centre may move sideways from one slab to the next, in
/// slab steps (about 56 degrees from the vertical).
const MAX_DRIFT: f64 = 1.5;

/// One cut segment: the two mesh edges it crosses (vertex pairs, sorted)
/// and its end points.
type Segment = ([(u32, u32); 2], Vec3, Vec3);

/// One closed outline of a horizontal cross-section.
struct Outline {
    lo: f64,
    hi: f64,
    /// Length-weighted centre of its segments (world).
    centre: Vec3,
    /// Its length.
    length: f64,
    segments: Vec<(Vec3, Vec3)>,
}

/// The outlines of one cut: segments chained through the mesh edges they
/// cross, so each separate surface (an arm, the torso) is its own outline
/// even where it touches another.
fn outlines(cut: &[Segment], lateral: &dyn Fn(Vec3) -> f64) -> Vec<Outline> {
    let mut id: std::collections::HashMap<(u32, u32), usize> = std::collections::HashMap::new();
    let mut parent: Vec<usize> = Vec::new();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut key = |e: (u32, u32), parent: &mut Vec<usize>| {
        *id.entry(e).or_insert_with(|| {
            parent.push(parent.len());
            parent.len() - 1
        })
    };
    let mut ends = Vec::with_capacity(cut.len());
    for (e, _, _) in cut {
        let (a, b) = (key(e[0], &mut parent), key(e[1], &mut parent));
        ends.push(a);
        let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
        if ra != rb {
            parent[ra] = rb;
        }
    }
    let mut by_root: std::collections::BTreeMap<usize, Outline> = std::collections::BTreeMap::new();
    for ((_, p, q), a) in cut.iter().zip(ends) {
        let r = find(&mut parent, a);
        let o = by_root.entry(r).or_insert(Outline { lo: f64::INFINITY, hi: f64::NEG_INFINITY, centre: [0.0; 3], length: 0.0, segments: Vec::new() });
        let w = length(sub(*q, *p));
        let (sp, sq) = (lateral(*p), lateral(*q));
        o.lo = o.lo.min(sp.min(sq));
        o.hi = o.hi.max(sp.max(sq));
        o.centre = add(o.centre, scale(add(*p, *q), 0.5 * w));
        o.length += w;
        o.segments.push((*p, *q));
    }
    by_root
        .into_values()
        .filter(|o| o.length > 0.0)
        .map(|mut o| {
            o.centre = scale(o.centre, 1.0 / o.length);
            o
        })
        .collect()
}

/// Whether `c` lies inside outline `o` (even-odd rule along `u`, in the
/// horizontal plane: `u` and `w` are two horizontal axes).
fn inside(c: Vec3, o: &Outline, u: Vec3, w: Vec3) -> bool {
    let (cu, cw) = (dot(c, u), dot(c, w));
    let mut odd = false;
    for (p, q) in &o.segments {
        let (pu, pw, qu, qw) = (dot(*p, u), dot(*p, w), dot(*q, u), dot(*q, w));
        if (pw > cw) != (qw > cw) && pu + (cw - pw) / (qw - pw) * (qu - pu) > cu {
            odd = !odd;
        }
    }
    odd
}

/// The direction of an arm hanging at the model's side, for when
/// [`target_arm_direction`] finds too little outward of the shoulder.
///
/// The mesh is cut by horizontal planes below the shoulder. Real
/// cross-sections are used, not vertices: the lateral gaps between the
/// vertex columns of a low-poly torso are wider than an armpit. Each cut's
/// segments are chained through the mesh edges they cross into outlines, so
/// an arm that is its own surface is its own outline even where it presses
/// against the hip (a projection on the lateral axis would merge them). In
/// a cut the arm is an outline wholly on this side of the centre line
/// `mid`, no wider than an arm, near the shoulder laterally and not inside
/// another outline (an inner wall, a sleeve). The arm is the run of such
/// cuts from near the shoulder down, each taking the outline nearest the
/// last (so a leg further down ends the run instead of joining it). Its
/// axis is the principal axis of the outline centres. `None` when the arm
/// and the body are one surface, or the run is too short.
pub fn hanging_arm_direction(points: &[Vec3], tris: &[[u32; 3]], shoulder: Vec3, mid: Vec3, outward: Vec3, reach: f64) -> Option<ArmDirection> {
    if !(reach.is_finite() && reach > 0.0) {
        return None;
    }
    let outward = normalize([outward[0], 0.0, outward[2]])?;
    let side = normalize(cross(Y, outward))?;
    let lateral = |p: Vec3| dot(sub(p, mid), outward);
    let levels = ((SLAB_LAST - SLAB_FIRST) / SLAB_STEP).round() as usize + 1;
    let height = |k: usize| shoulder[1] - reach * (SLAB_FIRST + SLAB_STEP * k as f64);
    let mut cuts: Vec<Vec<Segment>> = (0..levels).map(|_| Vec::new()).collect();
    let (top, bottom) = (height(0), height(levels - 1));
    for t in tris {
        let Some(c) = t.iter().map(|&i| points.get(i as usize).copied()).collect::<Option<Vec<Vec3>>>() else { continue };
        let (ymin, ymax) = c.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[1]), b.max(p[1])));
        if ymax < bottom || ymin > top {
            continue;
        }
        for (k, cut) in cuts.iter_mut().enumerate() {
            let y = height(k);
            if y < ymin || y > ymax {
                continue;
            }
            // A corner exactly on the plane counts as above it.
            let above: Vec<bool> = c.iter().map(|p| p[1] >= y).collect();
            let mut hit = Vec::with_capacity(2);
            for (a, b) in [(0, 1), (1, 2), (2, 0)] {
                if above[a] != above[b] {
                    let s = (c[a][1] - y) / (c[a][1] - c[b][1]);
                    let e = (t[a].min(t[b]), t[a].max(t[b]));
                    hit.push((e, add(c[a], scale(sub(c[b], c[a]), s))));
                }
            }
            if let [(ea, p), (eb, q)] = hit[..] {
                cut.push(([ea, eb], p, q));
            }
        }
    }
    let s_shoulder = lateral(shoulder);
    // Per cut: the candidate arm outlines (centre, lateral position, length).
    let candidates = |cut: &[Segment]| -> Vec<(Vec3, f64, f64)> {
        let all = outlines(cut, &lateral);
        all.iter()
            .enumerate()
            .filter(|(_, o)| o.lo > 0.0 && o.hi - o.lo <= MAX_ARM_WIDTH * reach && o.length >= MIN_ARM_OUTLINE * reach)
            .map(|(i, o)| (i, o, lateral(o.centre)))
            .filter(|(_, _, s)| (s - s_shoulder).abs() <= MAX_SIDEWAYS * reach)
            .filter(|(i, o, _)| !all.iter().enumerate().any(|(j, b)| j != *i && inside(o.centre, b, outward, side)))
            .map(|(_, o, s)| (o.centre, s, o.length))
            .collect()
    };
    let mut run: Vec<Vec3> = Vec::new();
    let mut last: Option<f64> = None;
    for (k, cut) in cuts.iter().enumerate() {
        let c = candidates(cut);
        // The first cut takes the longest outline, later ones the nearest.
        let pick = match last {
            None => c.iter().max_by(|a, b| a.2.total_cmp(&b.2)),
            Some(prev) => c.iter().min_by(|a, b| (a.1 - prev).abs().total_cmp(&(b.1 - prev).abs())),
        };
        match (pick, last) {
            (Some(&(_, s, _)), Some(prev)) if (s - prev).abs() > MAX_DRIFT * SLAB_STEP * reach => break,
            (Some(&(p, s, _)), _) => {
                run.push(p);
                last = Some(s);
            }
            (None, None) if k + 1 < START_WITHIN => {}
            (None, _) => break,
        }
    }
    if run.len() < MIN_SLABS {
        return None;
    }
    let (axis, centre, along, across) = principal_axis(&run, [0.0, -1.0, 0.0])?;
    if across > 1e-12 && along / across < MIN_ELONGATION {
        return None;
    }
    let dir = if axis[1] > 0.0 { scale(axis, -1.0) } else { axis };
    Some(ArmDirection { dir, confidence: (run.len() as f64 / CONFIDENCE_SLABS).min(1.0), support: run.len(), point: centre })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testmesh::TriMesh;

    /// Points and triangles of `m`, in the reader's layout.
    fn geometry(m: &TriMesh) -> (Vec<Vec3>, Vec<[u32; 3]>) {
        let p = m.positions.iter().map(|q| [f64::from(q[0]), f64::from(q[1]), f64::from(q[2])]).collect();
        let t = m.indices.as_chunks::<3>().0.to_vec();
        (p, t)
    }

    /// A torso, legs and arms hanging `degrees` below the horizontal from
    /// `[±x0, 1.42, 0]`, radius `r`.
    fn hanging_body(degrees: f64, x0: f64, r: f64) -> TriMesh {
        let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, 8, 12);
        let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18), TriMesh::sphere([0.0, 1.68, 0.0], 0.12, 8, 12)];
        let a = degrees.to_radians();
        for side in [-1.0, 1.0] {
            parts.push(tube([side * x0, 1.42, 0.0], [side * (x0 + 0.6 * a.cos()), 1.42 - 0.6 * a.sin(), 0.0], r));
            parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        }
        TriMesh::union(&parts)
    }

    #[test]
    fn reads_an_arm_hanging_at_the_side() {
        for degrees in [80.0f64, 85.0, 90.0] {
            let (p, t) = geometry(&hanging_body(degrees, 0.26, 0.05));
            // The rig's shoulder 4 cm inward of the arm's root.
            let shoulder = [0.22, 1.42, 0.0];
            let d = [degrees.to_radians().cos(), -degrees.to_radians().sin(), 0.0];
            // The outward reader gives up from about 85 degrees (too little
            // outward of the shoulder); where it still answers, it is right.
            match target_arm_direction(&p, shoulder, [1.0, 0.0, 0.0], 0.62) {
                Some(o) => assert!(degrees < 85.0 && dot(o.dir, d) > 0.99, "{degrees}: outward reader {:?}", o.dir),
                None => assert!(degrees >= 85.0, "{degrees}: the outward reader should still see this arm"),
            }
            let a = hanging_arm_direction(&p, &t, shoulder, [0.0, 1.42, 0.0], [1.0, 0.0, 0.0], 0.62).expect("hanging arm");
            assert!(dot(a.dir, d) > 0.995, "{degrees}: {:?}", a.dir);
            assert!(a.confidence >= 0.5 && a.support >= MIN_SLABS, "{degrees}: {a:?}");
            let r = sub(a.point, [0.26, 1.42, 0.0]);
            let off = length(sub(r, scale(d, dot(r, d))));
            assert!(off < 0.005, "{degrees}: point {:?} is {off} off the axis", a.point);
        }
    }

    #[test]
    fn an_arm_pressed_against_the_body_is_read_as_its_own_outline() {
        // Root at 0.2 with radius 0.05: the arm overlaps the torso (0.18)
        // sideways all the way down, so a projection on the lateral axis
        // merges them; as separate surfaces they are separate outlines.
        let (p, t) = geometry(&hanging_body(90.0, 0.2, 0.05));
        let a = hanging_arm_direction(&p, &t, [0.22, 1.42, 0.0], [0.0, 1.42, 0.0], [1.0, 0.0, 0.0], 0.62).expect("arm against the hip");
        assert!(dot(a.dir, [0.0, -1.0, 0.0]) > 0.995, "{:?}", a.dir);
        assert!(length(sub([a.point[0], 0.0, a.point[2]], [0.2, 0.0, 0.0])) < 0.005, "{:?}", a.point);
    }

    #[test]
    fn no_separate_arm_outline_is_refused() {
        // The arm inside the torso (an inner wall, not an arm beside it).
        let (p, t) = geometry(&hanging_body(90.0, 0.1, 0.05));
        assert!(hanging_arm_direction(&p, &t, [0.22, 1.42, 0.0], [0.0, 1.42, 0.0], [1.0, 0.0, 0.0], 0.62).is_none());
        // No arms: the legs are not taken for one.
        let tube = |a: Vec3, b: Vec3, r: f64| TriMesh::tube(a, b, r, 8, 12);
        let mut parts = vec![tube([0.0, 0.9, 0.0], [0.0, 1.5, 0.0], 0.18)];
        for side in [-1.0, 1.0] {
            parts.push(tube([side * 0.1, 0.92, 0.0], [side * 0.1, 0.06, 0.0], 0.07));
        }
        let (p, t) = geometry(&TriMesh::union(&parts));
        assert!(hanging_arm_direction(&p, &t, [0.22, 1.42, 0.0], [0.0, 1.42, 0.0], [1.0, 0.0, 0.0], 0.62).is_none());
        assert!(hanging_arm_direction(&[], &[], [0.22, 1.42, 0.0], [0.0, 1.42, 0.0], [1.0, 0.0, 0.0], 0.62).is_none());
    }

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
