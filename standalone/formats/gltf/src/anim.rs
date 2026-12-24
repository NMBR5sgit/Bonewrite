//! Animation helpers shared by the glTF reader: channel checks, sampling
//! (the same rules as `bw_ir::IrAnimChannel::sample`, in f64) and baking a
//! node's TRS animation through a static parent matrix.
//!
//! Baking is needed when a glTF node's local transform is not the IR local
//! transform: a joint whose glTF parent is not its parent joint (an
//! intermediate non-joint node or the skinned mesh node sits between them),
//! or a node re-rooted at its world transform. The IR local is then
//! `pre * local(t)`, which is generally not separable per path, so all three
//! paths are resampled at the union of the source key times and written as
//! LINEAR keys (reported as approximated by the reader).

use bw_math::{Mat4, Trs, mat4_mul, quat_slerp};
use bw_plugin_abi::{RIG_INTERP_CUBIC_SPLINE, RIG_INTERP_LINEAR, RIG_INTERP_STEP};

/// One sampler's data: `values` are key-major, `groups` (1, or 3 for cubic
/// spline: in-tangent, value, out-tangent) groups of `width` floats per key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Track {
    pub interp: u32,
    pub times: Vec<f32>,
    pub values: Vec<f32>,
    pub width: usize,
}

pub(crate) fn groups(interp: u32) -> usize {
    if interp == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 }
}

impl Track {
    /// What is wrong with the track, if anything (the IR's channel rules).
    pub fn problem(&self) -> Option<String> {
        if self.times.is_empty() {
            return Some("has no keys".into());
        }
        if self.width == 0 {
            return Some("has zero-width values".into());
        }
        if self.times.iter().any(|t| !t.is_finite()) || self.values.iter().any(|v| !v.is_finite()) {
            return Some("has a non-finite time or value".into());
        }
        if self.times.windows(2).any(|w| w[1] <= w[0]) {
            return Some("key times are not strictly increasing".into());
        }
        let want = self.times.len() * groups(self.interp) * self.width;
        (self.values.len() != want).then(|| format!("has {} output values, expected {want}", self.values.len()))
    }

    /// Normalise each key's quaternion value (not cubic tangents) when it is
    /// measurably off unit length. Keys already unit length within f32
    /// precision are left bit-exact so round trips are idempotent; a zero
    /// quaternion is left alone.
    pub fn normalize_rotations(&mut self) {
        let g = groups(self.interp);
        let mid = if g == 3 { 1 } else { 0 };
        for k in 0..self.times.len() {
            let at = (k * g + mid) * 4;
            let Some(q) = self.values.get_mut(at..at + 4) else { return };
            let l = q.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>().sqrt();
            if l > 0.0 && (l - 1.0).abs() > 1e-6 {
                q.iter_mut().for_each(|x| *x = (*x as f64 / l) as f32);
            }
        }
    }

    /// Value at `t`, clamped to the key range. `rotation` selects slerp and
    /// renormalisation. The track must have passed [`Track::problem`].
    pub fn sample(&self, t: f32, rotation: bool) -> Vec<f64> {
        let (w, g) = (self.width, groups(self.interp));
        let key = |i: usize, part: usize| -> Vec<f64> {
            let at = (i * g + part) * w;
            self.values[at..at + w].iter().map(|v| *v as f64).collect()
        };
        let mid = if g == 3 { 1 } else { 0 };
        let n = self.times.len();
        if t <= self.times[0] {
            return key(0, mid);
        }
        if t >= self.times[n - 1] {
            return key(n - 1, mid);
        }
        let i = self.times.partition_point(|&k| k <= t) - 1;
        let (t0, t1) = (self.times[i] as f64, self.times[i + 1] as f64);
        let dt = t1 - t0;
        let u = (t as f64 - t0) / dt;
        let mut out = match self.interp {
            RIG_INTERP_STEP => key(i, 0),
            RIG_INTERP_LINEAR if rotation => {
                let (a, b) = (key(i, 0), key(i + 1, 0));
                return quat_slerp([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]], u).to_vec();
            }
            RIG_INTERP_CUBIC_SPLINE => {
                let (p0, m0, p1, m1) = (key(i, 1), key(i, 2), key(i + 1, 1), key(i + 1, 0));
                let (u2, u3) = (u * u, u * u * u);
                let (h00, h10, h01, h11) = (2.0 * u3 - 3.0 * u2 + 1.0, u3 - 2.0 * u2 + u, -2.0 * u3 + 3.0 * u2, u3 - u2);
                (0..w).map(|k| h00 * p0[k] + h10 * dt * m0[k] + h01 * p1[k] + h11 * dt * m1[k]).collect()
            }
            _ => {
                let (a, b) = (key(i, 0), key(i + 1, 0));
                a.iter().zip(&b).map(|(x, y)| x + (y - x) * u).collect()
            }
        };
        if rotation {
            let l = out.iter().map(|x| x * x).sum::<f64>().sqrt();
            if l > 0.0 {
                out.iter_mut().for_each(|x| *x /= l);
            }
        }
        out
    }
}

/// Baked LINEAR translation, rotation and scale keys at shared times.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Baked {
    pub times: Vec<f32>,
    pub t: Vec<f32>,
    pub r: Vec<f32>,
    pub s: Vec<f32>,
    /// A sampled `pre * local` had shear the TRS cannot hold.
    pub sheared: bool,
}

/// Bake `pre * TRS(t)` where each path comes from its track, or from `rest`
/// when the path is not animated. Quaternion signs are kept continuous so
/// linear interpolation between baked keys takes the short way.
pub(crate) fn bake(pre: &Mat4, rest: &Trs, tr: Option<&Track>, rot: Option<&Track>, sc: Option<&Track>, shear_tol: f64) -> Baked {
    let mut times: Vec<f32> = [tr, rot, sc].iter().flatten().flat_map(|k| k.times.iter().copied()).collect();
    times.sort_by(f32::total_cmp);
    times.dedup();
    let mut out = Baked { times: Vec::with_capacity(times.len()), t: Vec::new(), r: Vec::new(), s: Vec::new(), sheared: false };
    let mut prev: Option<[f64; 4]> = None;
    for &time in &times {
        let v3 = |k: Option<&Track>, d: [f64; 3]| k.map_or(d, |k| {
            let v = k.sample(time, false);
            [v[0], v[1], v[2]]
        });
        let r = rot.map_or(rest.r, |k| {
            let v = k.sample(time, true);
            [v[0], v[1], v[2], v[3]]
        });
        let local = Trs { t: v3(tr, rest.t), r, s: v3(sc, rest.s) };
        let m = mat4_mul(pre, &local.to_mat4());
        let (mut trs, err) = Trs::from_mat4(&m);
        let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| m[i].abs()).fold(1.0, f64::max);
        out.sheared |= err > shear_tol * mag;
        if let Some(p) = prev
            && p.iter().zip(&trs.r).map(|(a, b)| a * b).sum::<f64>() < 0.0
        {
            trs.r = trs.r.map(|x| -x);
        }
        prev = Some(trs.r);
        out.times.push(time);
        out.t.extend(trs.t.map(|v| v as f32));
        out.r.extend(trs.r.map(|v| v as f32));
        out.s.extend(trs.s.map(|v| v as f32));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_math::{IDENTITY, quat_from_axis_angle};

    fn lin(times: &[f32], values: &[f32], width: usize) -> Track {
        Track { interp: RIG_INTERP_LINEAR, times: times.into(), values: values.into(), width }
    }

    #[test]
    fn problems_match_the_ir_rules() {
        assert!(lin(&[0.0, 1.0], &[0.0; 6], 3).problem().is_none());
        assert!(lin(&[], &[], 3).problem().unwrap().contains("no keys"));
        assert!(lin(&[1.0, 1.0], &[0.0; 6], 3).problem().unwrap().contains("increasing"));
        assert!(lin(&[0.0, 1.0], &[0.0; 5], 3).problem().unwrap().contains("expected 6"));
        assert!(lin(&[0.0, f32::NAN], &[0.0; 6], 3).problem().unwrap().contains("non-finite"));
        let cubic = Track { interp: RIG_INTERP_CUBIC_SPLINE, times: vec![0.0, 1.0], values: vec![0.0; 18], width: 3 };
        assert!(cubic.problem().is_none());
    }

    #[test]
    fn sampling_step_linear_cubic_and_clamp() {
        let l = lin(&[0.0, 2.0], &[0.0, 0.0, 0.0, 2.0, 4.0, 6.0], 3);
        assert_eq!(l.sample(1.0, false), vec![1.0, 2.0, 3.0]);
        assert_eq!(l.sample(-1.0, false), vec![0.0, 0.0, 0.0]);
        assert_eq!(l.sample(9.0, false), vec![2.0, 4.0, 6.0]);
        let s = Track { interp: RIG_INTERP_STEP, ..l.clone() };
        assert_eq!(s.sample(1.9, false), vec![0.0, 0.0, 0.0]);
        // Cubic with zero tangents is smoothstep between the values.
        let c = Track { interp: RIG_INTERP_CUBIC_SPLINE, times: vec![0.0, 1.0], values: vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0], width: 1 };
        assert!((c.sample(0.5, false)[0] - 0.5).abs() < 1e-9);
        assert!((c.sample(0.25, false)[0] - 0.15625).abs() < 1e-9);
    }

    #[test]
    fn bake_through_identity_reproduces_the_keys_and_through_a_parent_composes() {
        let q = quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
        let rot = lin(&[0.0, 1.0], &[0.0, 0.0, 0.0, 1.0, q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32], 4);
        let rest = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
        let b = bake(&IDENTITY, &rest, None, Some(&rot), None, 1e-5);
        assert_eq!(b.times, vec![0.0, 1.0]);
        assert!(!b.sheared);
        for (x, y) in b.r[4..].iter().zip(q) {
            assert!((*x as f64 - y).abs() < 1e-6);
        }
        assert_eq!(&b.t[..3], &[0.0, 1.0, 0.0]);
        // A parent offset moves the translation, rotation keys stay.
        let pre = Trs { t: [5.0, 0.0, 0.0], ..Trs::IDENTITY }.to_mat4();
        let b = bake(&pre, &rest, None, Some(&rot), None, 1e-5);
        assert_eq!(&b.t[..3], &[5.0, 1.0, 0.0]);
        // Union of key times from all three paths.
        let tr = lin(&[0.5, 2.0], &[0.0; 6], 3);
        assert_eq!(bake(&pre, &rest, Some(&tr), Some(&rot), None, 1e-5).times, vec![0.0, 0.5, 1.0, 2.0]);
    }
}
