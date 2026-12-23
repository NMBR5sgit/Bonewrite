//! Bone geometry in skeleton space at the bind pose, plus the bone
//! correspondences used to mirror weights (left/right name mapping and
//! geometric matching, radial steps).

use bw_core::rig_tools::{head_of, tail_of};
use bw_ir::{IrSkeleton, SymmetrySettings};
use bw_math::{Vec3, dot, length, quat_from_axis_angle, quat_rotate, scale, sub};

/// A bone as a segment at the bind pose (skeleton space).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneSeg {
    pub index: u32,
    pub head: Vec3,
    pub tail: Vec3,
    pub deform: bool,
}

pub fn bind_segments(sk: &IrSkeleton) -> Vec<BoneSeg> {
    sk.world_bind_matrices().iter().zip(&sk.bones).enumerate().map(|(i, (m, b))| BoneSeg { index: i as u32, head: head_of(m), tail: tail_of(m, b.length), deform: b.deform }).collect()
}

/// Distance from `p` to the segment.
pub fn seg_distance(p: Vec3, s: &BoneSeg) -> f64 {
    let (q, _) = crate::spatial::closest_on_segment(p, s.head, s.tail);
    length(sub(p, q))
}

/// Reflect a point in the symmetry plane `dot(n, p) = offset`.
pub fn mirror_point(sym: &SymmetrySettings, p: Vec3) -> Vec3 {
    let n = bw_math::normalize(sym.normal).unwrap_or([1.0, 0.0, 0.0]);
    let d = dot(n, p) - sym.offset;
    sub(p, scale(n, 2.0 * d))
}

/// Signed distance to the symmetry plane.
pub fn plane_side(sym: &SymmetrySettings, p: Vec3) -> f64 {
    let n = bw_math::normalize(sym.normal).unwrap_or([1.0, 0.0, 0.0]);
    dot(n, p) - sym.offset
}

/// Default left/right name pairs, tried in order (spec §6.3.3
/// "configurable left/right name mapping").
pub fn default_name_rules() -> Vec<(String, String)> {
    [(".L", ".R"), ("_L", "_R"), (".l", ".r"), ("_l", "_r"), ("Left", "Right"), ("left", "right"), ("LEFT", "RIGHT")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// The mirrored name, if a rule applies (suffix first, then anywhere).
pub fn mirror_name(name: &str, rules: &[(String, String)]) -> Option<String> {
    for (a, b) in rules {
        for (x, y) in [(a, b), (b, a)] {
            if let Some(stem) = name.strip_suffix(x.as_str()) {
                return Some(format!("{stem}{y}"));
            }
        }
    }
    // Anywhere in the name only for word tokens ("LeftHand"); short tokens
    // like ".l" would corrupt names such as "spine.lower".
    for (a, b) in rules.iter().filter(|(a, b)| a.len() >= 4 && b.len() >= 4) {
        for (x, y) in [(a, b), (b, a)] {
            if name.contains(x.as_str()) {
                return Some(name.replacen(x.as_str(), y, 1));
            }
        }
    }
    None
}

/// For every bone, its mirror counterpart: the symmetry partner, else the
/// bone with the mirrored name, else a bone whose head and tail match the
/// reflected segment, else itself when it lies on the plane.
pub fn mirror_bone_map(sk: &IrSkeleton, sym: &SymmetrySettings, rules: &[(String, String)]) -> Vec<Option<u32>> {
    let segs = bind_segments(sk);
    let tol = |s: &BoneSeg| (length(sub(s.tail, s.head)) * 0.05).max(sym.tolerance.max(1e-9));
    sk.bones
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if let Some(p) = b.symmetry_partner.and_then(|id| sk.index_of(id)) {
                return Some(p as u32);
            }
            if let Some(n) = mirror_name(&b.name, rules)
                && let Some(j) = sk.bones.iter().position(|x| x.name == n)
            {
                return Some(j as u32);
            }
            let s = &segs[i];
            let (mh, mt) = (mirror_point(sym, s.head), mirror_point(sym, s.tail));
            let t = tol(s);
            if let Some(j) = segs.iter().position(|o| o.index != s.index && length(sub(o.head, mh)) <= t && length(sub(o.tail, mt)) <= t) {
                return Some(j as u32);
            }
            (plane_side(sym, s.head).abs() <= t && plane_side(sym, s.tail).abs() <= t).then_some(i as u32)
        })
        .collect()
}

/// Rotate `p` by `angle` about the axis through `center`.
pub fn rotate_about(p: Vec3, axis: Vec3, center: Vec3, angle: f64) -> Vec3 {
    let a = bw_math::normalize(axis).unwrap_or([0.0, 1.0, 0.0]);
    let q = quat_from_axis_angle(a, angle);
    bw_math::add(center, quat_rotate(q, sub(p, center)))
}

/// For every bone, the bone that sits where it lands after rotating by
/// `angle` about `axis` through `center` (radial arrays). Bones on the axis
/// map to themselves; bones without a match map to `None`.
pub fn radial_bone_map(sk: &IrSkeleton, axis: Vec3, center: Vec3, angle: f64) -> Vec<Option<u32>> {
    let segs = bind_segments(sk);
    segs.iter()
        .map(|s| {
            let t = (length(sub(s.tail, s.head)) * 0.05).max(1e-9);
            let (rh, rt) = (rotate_about(s.head, axis, center, angle), rotate_about(s.tail, axis, center, angle));
            segs.iter().position(|o| length(sub(o.head, rh)) <= t && length(sub(o.tail, rt)) <= t).map(|j| j as u32)
        })
        .collect()
}
