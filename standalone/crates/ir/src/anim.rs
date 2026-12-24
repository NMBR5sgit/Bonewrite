//! Animation clips (schema 1.4, ADR-0049).
//!
//! A clip is a set of keyed channels, each animating one property of one
//! bone or node, the glTF 2.0 model. Values are absolute local transforms
//! in canonical space (metres, Y-up): translation xyz, rotation quaternion
//! xyzw, scale xyz, or one weight per morph target.

use serde::{Deserialize, Serialize};

use crate::{MeshId, NodeId, SkeletonId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AnimTarget {
    /// A bone, by its stable id (never its name or index).
    Bone { skeleton: SkeletonId, bone_id: u32 },
    /// A scene node.
    Node { node: NodeId },
    /// The morph target weights of a mesh (`path` must be `weights`).
    Morph { mesh: MeshId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimPath {
    Translation,
    Rotation,
    Scale,
    Weights,
}

impl AnimPath {
    pub const ALL: [AnimPath; 4] = [Self::Translation, Self::Rotation, Self::Scale, Self::Weights];
    /// Values per key for fixed-width paths (`None` for weights).
    pub fn width(self) -> Option<usize> {
        match self {
            Self::Translation | Self::Scale => Some(3),
            Self::Rotation => Some(4),
            Self::Weights => None,
        }
    }
    pub fn code(self) -> u32 {
        self as u32
    }
    pub fn from_code(c: u32) -> Option<Self> {
        Self::ALL.get(c as usize).copied()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interpolation {
    Step,
    #[default]
    Linear,
    /// Hermite: per key an in-tangent, the value and an out-tangent.
    CubicSpline,
}

impl Interpolation {
    pub const ALL: [Interpolation; 3] = [Self::Step, Self::Linear, Self::CubicSpline];
    pub fn code(self) -> u32 {
        self as u32
    }
    pub fn from_code(c: u32) -> Option<Self> {
        Self::ALL.get(c as usize).copied()
    }
    /// Value groups per key (3 for cubic spline).
    pub fn groups(self) -> usize {
        if self == Self::CubicSpline { 3 } else { 1 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IrAnimChannel {
    pub target: AnimTarget,
    pub path: AnimPath,
    #[serde(default)]
    pub interpolation: Interpolation,
    /// Key times in seconds, strictly increasing.
    pub times: Vec<f32>,
    /// `times.len() * groups * width` floats, key-major.
    pub values: Vec<f32>,
}

impl IrAnimChannel {
    /// Floats per key group (`None` when it cannot be derived: weights on
    /// zero keys).
    pub fn width(&self) -> Option<usize> {
        match self.path.width() {
            Some(w) => Some(w),
            None => {
                let g = self.times.len() * self.interpolation.groups();
                (g > 0 && self.values.len().is_multiple_of(g)).then(|| self.values.len() / g)
            }
        }
    }
    /// The channel's own consistency problem, if any.
    pub fn problem(&self) -> Option<String> {
        if self.times.is_empty() {
            return Some("has no keys".into());
        }
        if self.times.iter().any(|t| !t.is_finite()) || self.values.iter().any(|v| !v.is_finite()) {
            return Some("has a non-finite time or value".into());
        }
        if self.times.windows(2).any(|w| w[1] <= w[0]) {
            return Some("key times are not strictly increasing".into());
        }
        if matches!(self.path, AnimPath::Weights) != matches!(self.target, AnimTarget::Morph { .. }) {
            return Some("weights must target a mesh's morphs, and morphs only take weights".into());
        }
        let Some(w) = self.width() else { return Some(format!("{} values do not divide into {} keys", self.values.len(), self.times.len())) };
        let want = self.times.len() * self.interpolation.groups() * w;
        (self.values.len() != want).then(|| format!("has {} values, expected {want}", self.values.len()))
    }
    /// Value at time `t` (clamped to the key range).
    pub fn sample(&self, t: f32) -> Vec<f32> {
        let Some(w) = self.width() else { return Vec::new() };
        let g = self.interpolation.groups();
        let key = |i: usize, part: usize| -> &[f32] {
            let at = (i * g + part) * w;
            &self.values[at..at + w]
        };
        let mid = if g == 3 { 1 } else { 0 };
        let n = self.times.len();
        if n == 0 || self.values.len() < n * g * w {
            return Vec::new();
        }
        if t <= self.times[0] {
            return key(0, mid).to_vec();
        }
        if t >= self.times[n - 1] {
            return key(n - 1, mid).to_vec();
        }
        let i = self.times.partition_point(|&k| k <= t) - 1;
        let (t0, t1) = (self.times[i], self.times[i + 1]);
        let dt = t1 - t0;
        let u = (t - t0) / dt;
        let mut out: Vec<f32> = match self.interpolation {
            Interpolation::Step => key(i, 0).to_vec(),
            Interpolation::Linear => {
                if self.path == AnimPath::Rotation {
                    return slerp(key(i, 0), key(i + 1, 0), u);
                }
                key(i, 0).iter().zip(key(i + 1, 0)).map(|(a, b)| a + (b - a) * u).collect()
            }
            Interpolation::CubicSpline => {
                let (p0, m0, p1, m1) = (key(i, 1), key(i, 2), key(i + 1, 1), key(i + 1, 0));
                let (u2, u3) = (u * u, u * u * u);
                let (h00, h10, h01, h11) = (2.0 * u3 - 3.0 * u2 + 1.0, u3 - 2.0 * u2 + u, -2.0 * u3 + 3.0 * u2, u3 - u2);
                (0..w).map(|k| h00 * p0[k] + h10 * dt * m0[k] + h01 * p1[k] + h11 * dt * m1[k]).collect()
            }
        };
        if self.path == AnimPath::Rotation {
            normalize(&mut out);
        }
        out
    }
}

fn normalize(q: &mut [f32]) {
    let l = q.iter().map(|x| x * x).sum::<f32>().sqrt();
    if l > 0.0 {
        q.iter_mut().for_each(|x| *x /= l);
    }
}

fn slerp(a: &[f32], b: &[f32], u: f32) -> Vec<f32> {
    let mut d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let s = if d < 0.0 {
        d = -d;
        -1.0
    } else {
        1.0
    };
    let mut out: Vec<f32> = if d > 0.9995 {
        a.iter().zip(b).map(|(x, y)| x + (s * y - x) * u).collect()
    } else {
        let th = d.clamp(-1.0, 1.0).acos();
        let (wa, wb) = (((1.0 - u) * th).sin() / th.sin(), (u * th).sin() / th.sin());
        a.iter().zip(b).map(|(x, y)| wa * x + wb * s * y).collect()
    };
    normalize(&mut out);
    out
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IrAnimationClip {
    pub name: String,
    #[serde(default)]
    pub channels: Vec<IrAnimChannel>,
}

impl IrAnimationClip {
    /// Seconds from the first to the last key (0 for an empty clip).
    pub fn duration(&self) -> f32 {
        let lo = self.channels.iter().filter_map(|c| c.times.first()).copied().fold(f32::INFINITY, f32::min);
        let hi = self.channels.iter().filter_map(|c| c.times.last()).copied().fold(f32::NEG_INFINITY, f32::max);
        if lo.is_finite() && hi.is_finite() { (hi - lo).max(0.0) } else { 0.0 }
    }
    /// Latest key time (0 for an empty clip).
    pub fn end_time(&self) -> f32 {
        self.channels.iter().filter_map(|c| c.times.last()).copied().fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(path: AnimPath, interp: Interpolation, times: &[f32], values: &[f32]) -> IrAnimChannel {
        IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: 1 }, path, interpolation: interp, times: times.into(), values: values.into() }
    }

    #[test]
    fn linear_step_and_clamp() {
        let c = ch(AnimPath::Translation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 0.0, 0.0, 2.0, 4.0, 6.0]);
        assert!(c.problem().is_none());
        assert_eq!(c.sample(0.5), [1.0, 2.0, 3.0]);
        assert_eq!(c.sample(-1.0), [0.0, 0.0, 0.0]);
        assert_eq!(c.sample(9.0), [2.0, 4.0, 6.0]);
        let s = IrAnimChannel { interpolation: Interpolation::Step, ..c };
        assert_eq!(s.sample(0.99), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn rotation_slerps_and_stays_unit() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let c = ch(AnimPath::Rotation, Interpolation::Linear, &[0.0, 1.0], &[0.0, 0.0, 0.0, 1.0, 0.0, h, 0.0, h]);
        let q = c.sample(0.5);
        let len: f32 = q.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 1e-5);
        // Half of a 90 degree turn about Y is 45 degrees.
        assert!((q[1] - (std::f32::consts::FRAC_PI_8).sin()).abs() < 1e-5, "{q:?}");
    }

    #[test]
    fn cubic_spline_hits_keys_and_hermite_midpoint() {
        // Scalar-like use of translation x: in, value, out per key.
        let v = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, /* key 1 */ 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let c = ch(AnimPath::Translation, Interpolation::CubicSpline, &[0.0, 1.0], &v);
        assert!(c.problem().is_none());
        assert_eq!(c.sample(1.0)[0], 1.0);
        assert!((c.sample(0.5)[0] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn problems_are_found() {
        assert!(ch(AnimPath::Scale, Interpolation::Linear, &[], &[]).problem().is_some());
        assert!(ch(AnimPath::Scale, Interpolation::Linear, &[1.0, 1.0], &[1.0; 6]).problem().is_some());
        assert!(ch(AnimPath::Scale, Interpolation::Linear, &[0.0], &[1.0; 4]).problem().is_some());
        assert!(ch(AnimPath::Weights, Interpolation::Linear, &[0.0], &[1.0]).problem().is_some(), "weights on a bone");
        let w = IrAnimChannel { target: AnimTarget::Morph { mesh: 0 }, ..ch(AnimPath::Weights, Interpolation::Linear, &[0.0, 1.0], &[0.0, 1.0, 1.0, 0.0]) };
        assert_eq!(w.width(), Some(2));
        assert!(w.problem().is_none());
        assert_eq!(w.sample(0.5), [0.5, 0.5]);
    }

    #[test]
    fn duration() {
        let a = IrAnimationClip { name: "a".into(), channels: vec![ch(AnimPath::Scale, Interpolation::Linear, &[0.5, 2.0], &[1.0; 6])] };
        assert_eq!(a.duration(), 1.5);
        assert_eq!(a.end_time(), 2.0);
        assert_eq!(IrAnimationClip::default().duration(), 0.0);
    }
}
