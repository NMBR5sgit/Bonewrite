//! Rotation conventions.
//!
//! BVH rotation channels are Euler angles in degrees, applied in the order
//! the channels are listed, each about the joint's *rotated* (intrinsic)
//! axes. With column vectors that is the product of the axis rotations in
//! channel order: `CHANNELS 3 Zrotation Xrotation Yrotation` with values
//! (z, x, y) means `R = Rz(z) · Rx(x) · Ry(y)`, i.e. `v' = Rz(Rx(Ry v))`.
//! A joint's local transform is `T(translation) · R`, its world transform
//! `parent_world · local` (Biovision convention, as used by MotionBuilder,
//! Blender and the CMU database).

use bw_math::{Quat, QUAT_IDENTITY, Trs, quat_from_axis_angle, quat_mul, quat_normalize};

const AXES: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// Rotation of `degrees` about axis 0/1/2 (X/Y/Z).
pub fn axis_quat(axis: usize, degrees: f64) -> Quat {
    quat_from_axis_angle(AXES[axis.min(2)], degrees.to_radians())
}

/// Compose rotation channels `(axis, degrees)` in channel order (intrinsic).
pub fn compose(channels: impl IntoIterator<Item = (usize, f64)>) -> Quat {
    let q = channels.into_iter().fold(QUAT_IDENTITY, |q, (a, d)| quat_mul(q, axis_quat(a, d)));
    quat_normalize(q).unwrap_or(QUAT_IDENTITY)
}

/// ZXY Euler degrees `[z, x, y]` of a unit quaternion, the inverse of
/// `compose([(2, z), (0, x), (1, y)])`. X is in [-90°, 90°]; at gimbal lock
/// Y is folded into Z.
pub fn euler_zxy_deg(q: Quat) -> [f64; 3] {
    let m = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
    // Column-major: R[row][col] = m[col * 4 + row].
    // R = Rz Rx Ry: R21 = sin x, R01 = -sin z cos x, R11 = cos z cos x,
    // R20 = -cos x sin y, R22 = cos x cos y.
    let sx = m[6].clamp(-1.0, 1.0);
    let cx = m[4].hypot(m[5]);
    let x = sx.atan2(cx);
    let (z, y) = if cx > 1e-9 { ((-m[4]).atan2(m[5]), (-m[2]).atan2(m[10])) } else { (m[1].atan2(m[0]), 0.0) };
    [z.to_degrees(), x.to_degrees(), y.to_degrees()]
}

/// `angle + k·360` closest to `previous` (keeps Euler curves continuous).
pub fn unwrap_deg(angle: f64, previous: f64) -> f64 {
    let k = ((previous - angle) / 360.0).round();
    if k.is_finite() { angle + k * 360.0 } else { angle }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_math::quat_rotate;

    type M3 = [[f64; 3]; 3];

    fn rx(d: f64) -> M3 {
        let (s, c) = d.to_radians().sin_cos();
        [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
    }
    fn ry(d: f64) -> M3 {
        let (s, c) = d.to_radians().sin_cos();
        [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
    }
    fn rz(d: f64) -> M3 {
        let (s, c) = d.to_radians().sin_cos();
        [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
    }
    fn mul(a: M3, b: M3) -> M3 {
        let mut o = [[0.0; 3]; 3];
        for (r, row) in o.iter_mut().enumerate() {
            for (c, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| a[r][k] * b[k][c]).sum();
            }
        }
        o
    }
    fn of_quat(q: Quat) -> M3 {
        let m = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
        let mut o = [[0.0; 3]; 3];
        for (r, row) in o.iter_mut().enumerate() {
            for (c, v) in row.iter_mut().enumerate() {
                *v = m[c * 4 + r];
            }
        }
        o
    }
    fn close(a: M3, b: M3) -> bool {
        a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-12)
    }

    /// Channel order is matrix order (intrinsic), against hand-written matrices.
    #[test]
    fn compose_matches_matrices_for_every_order() {
        let (a, b, c) = (31.0, -47.5, 112.25);
        let m = [rx, ry, rz];
        for order in [[2, 0, 1], [0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 1, 0]] {
            let q = compose([(order[0], a), (order[1], b), (order[2], c)]);
            let want = mul(mul(m[order[0]](a), m[order[1]](b)), m[order[2]](c));
            assert!(close(of_quat(q), want), "order {order:?}");
        }
        // Subsets: one and two channels.
        assert!(close(of_quat(compose([(1, 40.0)])), ry(40.0)));
        assert!(close(of_quat(compose([(0, 10.0), (2, 20.0)])), mul(rx(10.0), rz(20.0))));
        assert_eq!(compose([]), QUAT_IDENTITY);
    }

    /// Zrotation 90 then Xrotation 90 (intrinsic) takes +Y to +Z; the
    /// extrinsic reading would give -X.
    #[test]
    fn intrinsic_known_vector() {
        let v = quat_rotate(compose([(2, 90.0), (0, 90.0)]), [0.0, 1.0, 0.0]);
        assert!((v[0]).abs() < 1e-12 && (v[1]).abs() < 1e-12 && (v[2] - 1.0).abs() < 1e-12, "{v:?}");
    }

    #[test]
    fn euler_zxy_round_trips() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for _ in 0..500 {
            let (z, x, y) = (rnd() * 360.0 - 180.0, rnd() * 178.0 - 89.0, rnd() * 360.0 - 180.0);
            let q = compose([(2, z), (0, x), (1, y)]);
            let e = euler_zxy_deg(q);
            assert!((e[0] - z).abs() < 1e-7 && (e[1] - x).abs() < 1e-7 && (e[2] - y).abs() < 1e-7, "{z} {x} {y} -> {e:?}");
        }
        // Gimbal lock: the rotation is still reproduced.
        for x in [90.0, -90.0] {
            let q = compose([(2, 30.0), (0, x), (1, 20.0)]);
            let e = euler_zxy_deg(q);
            assert!(close(of_quat(compose([(2, e[0]), (0, e[1]), (1, e[2])])), of_quat(q)) || {
                let a = of_quat(compose([(2, e[0]), (0, e[1]), (1, e[2])]));
                a.iter().flatten().zip(of_quat(q).iter().flatten()).all(|(p, r)| (p - r).abs() < 1e-6)
            });
        }
    }

    #[test]
    fn unwrap_picks_nearest_turn() {
        assert_eq!(unwrap_deg(-179.0, 179.0), 181.0);
        assert_eq!(unwrap_deg(10.0, 0.0), 10.0);
        assert_eq!(unwrap_deg(10.0, 725.0), 730.0);
    }
}
