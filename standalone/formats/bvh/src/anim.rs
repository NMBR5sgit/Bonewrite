//! Exporter-side animation channels: one translation or rotation channel of
//! a bone, sampled with its own interpolation (the same rules as
//! `bw_ir::IrAnimChannel::sample`, in f64), plus the frame-time helpers.
//!
//! Typed clips (plugin ABI v2) and the legacy `bvh:animation` extension both
//! become [`Chan`]s, so the writer has a single sampling path.

use bw_math::quat_slerp;
use bw_plugin_abi::{RIG_INTERP_CUBIC_SPLINE, RIG_INTERP_LINEAR, RIG_INTERP_STEP};

/// One sampled path. `values` are key-major: `groups()` (1, or 3 for cubic
/// spline: in-tangent, value, out-tangent) groups of `width` floats per key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Chan {
    pub interp: u32,
    pub times: Vec<f64>,
    pub values: Vec<f64>,
    /// 3 (translation) or 4 (rotation, quaternion x y z w).
    pub width: usize,
}

impl Chan {
    pub fn linear(times: Vec<f64>, values: Vec<f64>, width: usize) -> Self {
        Self { interp: RIG_INTERP_LINEAR, times, values, width }
    }

    fn groups(&self) -> usize {
        if self.interp == RIG_INTERP_CUBIC_SPLINE { 3 } else { 1 }
    }

    /// Keys present, finite, non-decreasing times, matching value count.
    pub fn valid(&self) -> bool {
        !self.times.is_empty()
            && (self.width == 3 || self.width == 4)
            && self.values.len() == self.times.len() * self.groups() * self.width
            && self.times.iter().chain(&self.values).all(|x| x.is_finite())
            && self.times.windows(2).all(|w| w[0] <= w[1])
    }

    /// Value at `t`, clamped to the key range (unused lanes are 0).
    /// `rotation` selects slerp and renormalisation. Requires [`Chan::valid`].
    pub fn sample(&self, t: f64, rotation: bool) -> [f64; 4] {
        let (w, g) = (self.width, self.groups());
        let key = |i: usize, part: usize| -> [f64; 4] {
            let at = (i * g + part) * w;
            let mut o = [0.0; 4];
            for (d, s) in o.iter_mut().zip(&self.values[at..at + w]) {
                *d = *s;
            }
            o
        };
        let mid = usize::from(g == 3);
        let n = self.times.len();
        if t <= self.times[0] {
            return key(0, mid);
        }
        if t >= self.times[n - 1] {
            return key(n - 1, mid);
        }
        let i = self.times.partition_point(|&k| k <= t) - 1;
        let (t0, t1) = (self.times[i], self.times[i + 1]);
        let dt = t1 - t0;
        let u = if dt > 0.0 { (t - t0) / dt } else { 0.0 };
        let mut out = match self.interp {
            RIG_INTERP_STEP => key(i, 0),
            RIG_INTERP_CUBIC_SPLINE => {
                let (p0, m0, p1, m1) = (key(i, 1), key(i, 2), key(i + 1, 1), key(i + 1, 0));
                let (u2, u3) = (u * u, u * u * u);
                let (h00, h10, h01, h11) = (2.0 * u3 - 3.0 * u2 + 1.0, u3 - 2.0 * u2 + u, -2.0 * u3 + 3.0 * u2, u3 - u2);
                let mut o = [0.0; 4];
                for k in 0..w {
                    o[k] = h00 * p0[k] + h10 * dt * m0[k] + h01 * p1[k] + h11 * dt * m1[k];
                }
                o
            }
            _ => {
                let (a, b) = (key(i, 0), key(i + 1, 0));
                if rotation {
                    return quat_slerp(a, b, u);
                }
                let mut o = [0.0; 4];
                for k in 0..w {
                    o[k] = a[k] + (b[k] - a[k]) * u;
                }
                o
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

/// The shortest decimal (at most 7 significant digits) within f32 time
/// noise of `dt`: keys stored as f32 seconds give a frame time that is only
/// accurate to ~1e-7 relative, and the written `Frame Time` must not depend
/// on that noise (re-export must be byte-identical).
pub(crate) fn snap_frame_time(dt: f64) -> f64 {
    if !(dt.is_finite() && dt > 0.0) {
        return dt;
    }
    for sig in 1..=7usize {
        let s = format!("{:.*e}", sig - 1, dt);
        if let Ok(v) = s.parse::<f64>()
            && (v - dt).abs() <= 3e-7 * dt
        {
            return v;
        }
    }
    dt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_step_linear_cubic_and_clamp() {
        let l = Chan::linear(vec![0.0, 2.0], vec![0.0, 0.0, 0.0, 2.0, 4.0, 6.0], 3);
        assert!(l.valid());
        assert_eq!(l.sample(1.0, false), [1.0, 2.0, 3.0, 0.0]);
        assert_eq!(l.sample(-1.0, false), [0.0; 4]);
        assert_eq!(l.sample(9.0, false), [2.0, 4.0, 6.0, 0.0]);
        let s = Chan { interp: RIG_INTERP_STEP, ..l.clone() };
        assert_eq!(s.sample(1.9, false), [0.0; 4]);
        // Cubic with zero tangents is smoothstep between the values.
        let mut v = vec![0.0; 18];
        // key 0: (in, value, out) = zeros; key 1: tangents 0, value (1, 1, 1).
        v[12..15].fill(1.0);
        let c = Chan { interp: RIG_INTERP_CUBIC_SPLINE, times: vec![0.0, 1.0], values: v, width: 3 };
        assert!(c.valid());
        assert!((c.sample(0.5, false)[0] - 0.5).abs() < 1e-12);
        assert!((c.sample(0.25, false)[0] - 0.15625).abs() < 1e-12);
    }

    #[test]
    fn rotation_sampling_slerps_and_validity_rules() {
        let q = bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], 1.0);
        let r = Chan::linear(vec![0.0, 1.0], [[0.0, 0.0, 0.0, 1.0], q].concat(), 4);
        let h = r.sample(0.5, true);
        let want = bw_math::quat_from_axis_angle([0.0, 1.0, 0.0], 0.5);
        assert!((0..4).all(|k| (h[k] - want[k]).abs() < 1e-12), "{h:?}");
        assert!(!Chan::linear(vec![], vec![], 3).valid());
        assert!(!Chan::linear(vec![1.0, 0.0], vec![0.0; 6], 3).valid());
        assert!(!Chan::linear(vec![0.0, 1.0], vec![0.0; 5], 3).valid());
        assert!(!Chan::linear(vec![0.0, f64::NAN], vec![0.0; 6], 3).valid());
    }

    #[test]
    fn frame_time_snaps_to_the_short_decimal() {
        assert_eq!(snap_frame_time(0.5), 0.5);
        assert_eq!(snap_frame_time(0.0416667), 0.0416667);
        assert_eq!(snap_frame_time(0.041_666_7 * (1.0 + 1e-7)), 0.0416667);
        assert_eq!(snap_frame_time(0.1_f32 as f64), 0.1);
        assert_eq!(snap_frame_time(-1.0), -1.0);
    }
}
