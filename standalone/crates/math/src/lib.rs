//! Bonewrite transform math.
//!
//! Conventions (canonical space UISG, spec §9.3):
//! * right-handed, Y-up, 1 unit = 1 metre, forward = -Z;
//! * `Mat4` is **column-major** `[f64; 16]` (same memory layout as glTF);
//!   element (row r, col c) is at index `c * 4 + r`;
//! * quaternions are `[x, y, z, w]` (glTF order), unit length;
//! * all math is f64 for determinism; geometry buffers elsewhere are f32.

use serde::{Deserialize, Serialize};

pub type Vec3 = [f64; 3];
pub type Quat = [f64; 4];
pub type Mat4 = [f64; 16];

pub const IDENTITY: Mat4 = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];
pub const QUAT_IDENTITY: Quat = [0.0, 0.0, 0.0, 1.0];

// ---------------------------------------------------------------- vectors

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn scale(a: Vec3, s: f64) -> Vec3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn length(a: Vec3) -> f64 {
    dot(a, a).sqrt()
}
pub fn normalize(a: Vec3) -> Option<Vec3> {
    let l = length(a);
    if l > 1e-12 && l.is_finite() { Some(scale(a, 1.0 / l)) } else { None }
}

// ---------------------------------------------------------------- quaternions

pub fn quat_mul(a: Quat, b: Quat) -> Quat {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}
pub fn quat_conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}
pub fn quat_normalize(q: Quat) -> Option<Quat> {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-12 && l.is_finite() { Some([q[0] / l, q[1] / l, q[2] / l, q[3] / l]) } else { None }
}
/// Rotate a vector by a unit quaternion.
pub fn quat_rotate(q: Quat, v: Vec3) -> Vec3 {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}
/// Axis-angle (radians) → unit quaternion. `axis` need not be normalised.
pub fn quat_from_axis_angle(axis: Vec3, angle: f64) -> Quat {
    match normalize(axis) {
        Some(a) => {
            let (s, c) = (angle * 0.5).sin_cos();
            [a[0] * s, a[1] * s, a[2] * s, c]
        }
        None => QUAT_IDENTITY,
    }
}
/// Quaternion from XYZ Euler angles in radians, X applied first:
/// R = Rz · Ry · Rx (FBX eEulerXYZ, Blender "XYZ").
pub fn quat_from_euler_xyz(e: Vec3) -> Quat {
    let q = quat_mul(quat_from_axis_angle([0.0, 0.0, 1.0], e[2]), quat_mul(quat_from_axis_angle([0.0, 1.0, 0.0], e[1]), quat_from_axis_angle([1.0, 0.0, 0.0], e[0])));
    quat_normalize(q).unwrap_or(QUAT_IDENTITY)
}

/// XYZ Euler angles in radians of a unit quaternion (inverse of
/// [`quat_from_euler_xyz`]); Y is in [-π/2, π/2]. At gimbal lock (|Y| = 90°)
/// Z is folded into X.
pub fn quat_to_euler_xyz(q: Quat) -> Vec3 {
    let m = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
    // Column-major: R[row][col] = m[col * 4 + row].
    let cy = m[0].hypot(m[1]);
    let y = (-m[2]).atan2(cy);
    let (x, z) = if cy > 1e-9 { (m[6].atan2(m[10]), m[1].atan2(m[0])) } else { ((-m[9]).atan2(m[5]), 0.0) };
    [x, y, z]
}

/// Shortest-arc rotation taking direction `a` to direction `b` (need not
/// be unit). Opposite directions turn 180° about an axis perpendicular to
/// `a`; a zero vector gives identity.
pub fn quat_from_to(a: Vec3, b: Vec3) -> Quat {
    let (Some(a), Some(b)) = (normalize(a), normalize(b)) else { return QUAT_IDENTITY };
    let d = dot(a, b);
    if d < -1.0 + 1e-12 {
        // Any perpendicular axis: cross with the least-aligned basis vector.
        let basis = if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        return quat_from_axis_angle(cross(a, basis), std::f64::consts::PI);
    }
    let c = cross(a, b);
    quat_normalize([c[0], c[1], c[2], 1.0 + d]).unwrap_or(QUAT_IDENTITY)
}

/// Spherical interpolation (shortest path), `t` in [0, 1].
pub fn quat_slerp(a: Quat, b: Quat, t: f64) -> Quat {
    let mut d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let b = if d < 0.0 {
        d = -d;
        [-b[0], -b[1], -b[2], -b[3]]
    } else {
        b
    };
    let (wa, wb) = if d > 0.9995 {
        (1.0 - t, t)
    } else {
        let th = d.min(1.0).acos();
        let s = th.sin();
        (((1.0 - t) * th).sin() / s, (t * th).sin() / s)
    };
    quat_normalize([a[0] * wa + b[0] * wb, a[1] * wa + b[1] * wb, a[2] * wa + b[2] * wb, a[3] * wa + b[3] * wb]).unwrap_or(a)
}

/// Swing-twist split of `q` about unit `axis`: `q = swing · twist`, where
/// `twist` rotates about `axis` only. Returns (swing, twist angle radians
/// in (-π, π]).
pub fn quat_swing_twist(q: Quat, axis: Vec3) -> (Quat, f64) {
    let Some(a) = normalize(axis) else { return (q, 0.0) };
    let p = dot([q[0], q[1], q[2]], a);
    let twist = match quat_normalize([a[0] * p, a[1] * p, a[2] * p, q[3]]) {
        Some(t) => t,
        None => return (q, 0.0), // 180° swing: no defined twist
    };
    let mut angle = 2.0 * dot([twist[0], twist[1], twist[2]], a).atan2(twist[3]);
    if angle > std::f64::consts::PI {
        angle -= std::f64::consts::TAU;
    } else if angle <= -std::f64::consts::PI {
        angle += std::f64::consts::TAU;
    }
    (quat_mul(q, quat_conj(twist)), angle)
}

/// Rotation angle of a unit quaternion, radians in [0, π].
pub fn quat_angle(q: Quat) -> f64 {
    2.0 * q[3].abs().min(1.0).acos()
}

/// Canonical sign (w >= 0) so equal rotations compare equal.
pub fn quat_canonical(q: Quat) -> Quat {
    if q[3] < 0.0 { [-q[0], -q[1], -q[2], -q[3]] } else { q }
}

// ---------------------------------------------------------------- TRS

/// Translation / rotation / scale; composes as `T * R * S` (glTF order).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Trs {
    pub t: Vec3,
    pub r: Quat,
    pub s: Vec3,
}

impl Default for Trs {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Trs {
    pub const IDENTITY: Trs = Trs { t: [0.0; 3], r: QUAT_IDENTITY, s: [1.0; 3] };

    pub fn to_mat4(&self) -> Mat4 {
        let [x, y, z, w] = self.r;
        let (x2, y2, z2) = (x + x, y + y, z + z);
        let (xx, xy, xz) = (x * x2, x * y2, x * z2);
        let (yy, yz, zz) = (y * y2, y * z2, z * z2);
        let (wx, wy, wz) = (w * x2, w * y2, w * z2);
        let [sx, sy, sz] = self.s;
        [
            (1.0 - (yy + zz)) * sx, (xy + wz) * sx, (xz - wy) * sx, 0.0,
            (xy - wz) * sy, (1.0 - (xx + zz)) * sy, (yz + wx) * sy, 0.0,
            (xz + wy) * sz, (yz - wx) * sz, (1.0 - (xx + yy)) * sz, 0.0,
            self.t[0], self.t[1], self.t[2], 1.0,
        ]
    }

    /// Decompose an affine matrix. Returns the TRS and the max absolute
    /// reconstruction error; callers report shear as `Approximated` when the
    /// error exceeds their tolerance (ISSUE-002).
    pub fn from_mat4(m: &Mat4) -> (Trs, f64) {
        let t = [m[12], m[13], m[14]];
        let c0 = [m[0], m[1], m[2]];
        let c1 = [m[4], m[5], m[6]];
        let c2 = [m[8], m[9], m[10]];
        let mut s = [length(c0), length(c1), length(c2)];
        if dot(cross(c0, c1), c2) < 0.0 {
            s[0] = -s[0]; // negative determinant → mirror on X
        }
        let safe = |v: f64| if v.abs() > 1e-12 { v } else { 1.0 };
        let r0 = scale(c0, 1.0 / safe(s[0]));
        let r1 = scale(c1, 1.0 / safe(s[1]));
        let r2 = scale(c2, 1.0 / safe(s[2]));
        let r = quat_from_rot_cols(r0, r1, r2);
        let trs = Trs { t, r, s };
        let back = trs.to_mat4();
        let err = m.iter().zip(back.iter()).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        (trs, err)
    }
}

/// Rotation matrix columns → quaternion (Shepperd's method).
fn quat_from_rot_cols(c0: Vec3, c1: Vec3, c2: Vec3) -> Quat {
    let (m00, m10, m20) = (c0[0], c0[1], c0[2]);
    let (m01, m11, m21) = (c1[0], c1[1], c1[2]);
    let (m02, m12, m22) = (c2[0], c2[1], c2[2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [(m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s]
    };
    quat_canonical(quat_normalize(q).unwrap_or(QUAT_IDENTITY))
}

// ---------------------------------------------------------------- Mat4

pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            let mut acc = 0.0;
            for k in 0..4 {
                acc += a[k * 4 + r] * b[c * 4 + k];
            }
            out[c * 4 + r] = acc;
        }
    }
    out
}

pub fn mat4_transform_point(m: &Mat4, p: Vec3) -> Vec3 {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

/// General 4x4 inverse (cofactor expansion). `None` if singular.
pub fn mat4_inverse(m: &Mat4) -> Option<Mat4> {
    let a = m;
    let mut inv = [0.0; 16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15]
        + a[9] * a[7] * a[14] + a[13] * a[6] * a[11] - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15]
        - a[8] * a[7] * a[14] - a[12] * a[6] * a[11] + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15]
        + a[8] * a[7] * a[13] + a[12] * a[5] * a[11] - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14]
        - a[8] * a[6] * a[13] - a[12] * a[5] * a[10] + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15]
        - a[9] * a[3] * a[14] - a[13] * a[2] * a[11] + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15]
        + a[8] * a[3] * a[14] + a[12] * a[2] * a[11] - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15]
        - a[8] * a[3] * a[13] - a[12] * a[1] * a[11] + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14]
        + a[8] * a[2] * a[13] + a[12] * a[1] * a[10] - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15]
        + a[5] * a[3] * a[14] + a[13] * a[2] * a[7] - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15]
        - a[4] * a[3] * a[14] - a[12] * a[2] * a[7] + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15]
        + a[4] * a[3] * a[13] + a[12] * a[1] * a[7] - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14]
        - a[4] * a[2] * a[13] - a[12] * a[1] * a[6] + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11]
        - a[5] * a[3] * a[10] - a[9] * a[2] * a[7] + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11]
        + a[4] * a[3] * a[10] + a[8] * a[2] * a[7] - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11]
        - a[4] * a[3] * a[9] - a[8] * a[1] * a[7] + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10]
        + a[4] * a[2] * a[9] + a[8] * a[1] * a[6] - a[8] * a[2] * a[5];
    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    if det.abs() < 1e-300 || !det.is_finite() {
        return None;
    }
    let inv_det = 1.0 / det;
    for v in inv.iter_mut() {
        *v *= inv_det;
    }
    Some(inv)
}

pub fn mat4_max_abs_diff(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}

// ---------------------------------------------------------------- axis conversion

/// Source up-axis conventions handled at adapter boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpAxis {
    Y,
    Z,
}

/// Matrix converting a right-handed Z-up frame into UISG (Y-up):
/// (x, y, z)_zup → (x, z, -y)_yup. Rotation of -90° about X.
pub fn zup_to_yup() -> Mat4 {
    Trs { t: [0.0; 3], r: quat_from_axis_angle([1.0, 0.0, 0.0], -std::f64::consts::FRAC_PI_2), s: [1.0; 3] }
        .to_mat4()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f64], b: &[f64], eps: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= eps)
    }

    #[test]
    fn from_to_slerp_and_swing_twist() {
        let x = [1.0, 0.0, 0.0];
        let y = [0.0, 1.0, 0.0];
        assert!(close(&quat_rotate(quat_from_to(x, y), x), &y, 1e-12));
        assert!(close(&quat_rotate(quat_from_to([2.0, 0.0, 0.0], [0.0, 0.0, -3.0]), x), &[0.0, 0.0, -1.0], 1e-12), "non-unit inputs");
        let flip = quat_from_to(x, [-1.0, 0.0, 0.0]);
        assert!(close(&quat_rotate(flip, x), &[-1.0, 0.0, 0.0], 1e-12), "opposite");
        assert_eq!(quat_from_to([0.0; 3], x), QUAT_IDENTITY);
        assert!(close(&quat_from_to(y, y), &QUAT_IDENTITY, 1e-15));

        let a = QUAT_IDENTITY;
        let b = quat_from_axis_angle(y, 1.0);
        assert!(close(&quat_slerp(a, b, 0.0), &a, 1e-12) && close(&quat_slerp(a, b, 1.0), &b, 1e-12));
        assert!((quat_angle(quat_slerp(a, b, 0.25)) - 0.25).abs() < 1e-12);
        let neg_b = b.map(|v| -v);
        assert!((quat_angle(quat_slerp(a, neg_b, 0.5)) - 0.5).abs() < 1e-12, "shortest path");

        // q = swing(about X) · twist(about Y, 0.7)
        let q = quat_mul(quat_from_axis_angle(x, 0.3), quat_from_axis_angle(y, 0.7));
        let (swing, twist) = quat_swing_twist(q, y);
        assert!((twist - 0.7).abs() < 1e-12, "{twist}");
        assert!(close(&quat_mul(swing, quat_from_axis_angle(y, twist)), &q, 1e-12));
        assert!(quat_rotate(swing, y)[1] < 1.0, "swing tilts the axis");
        assert!((quat_swing_twist(quat_from_axis_angle(y, -3.0), y).1 + 3.0).abs() < 1e-12);
    }

    #[test]
    fn euler_xyz_round_trips_including_gimbal_lock() {
        let m = |q: Quat| Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
        for deg in [[10.0, 20.0, 30.0], [-170.0, 45.0, 5.0], [0.0, 90.0, 0.0], [33.0, -90.0, 12.0], [0.0; 3], [179.0, -1.0, -179.0]] {
            let e: Vec3 = deg.map(|d: f64| d.to_radians());
            let q = quat_from_euler_xyz(e);
            let back = quat_from_euler_xyz(quat_to_euler_xyz(q));
            assert!(mat4_max_abs_diff(&m(q), &m(back)) < 1e-9, "{deg:?}");
        }
        // Away from gimbal lock the angles themselves come back.
        let e = [0.1, -0.4, 1.2];
        assert!(close(&quat_to_euler_xyz(quat_from_euler_xyz(e)), &e, 1e-12));
        // X first: rotating +Y by X(90°) then Z(90°) gives Rz·Rx·Y = Rz·Z = Z.
        let q = quat_from_euler_xyz([std::f64::consts::FRAC_PI_2, 0.0, std::f64::consts::FRAC_PI_2]);
        assert!(close(&quat_rotate(q, [0.0, 1.0, 0.0]), &[0.0, 0.0, 1.0], 1e-12));
    }

    #[test]
    fn trs_roundtrip() {
        let trs = Trs {
            t: [1.0, -2.0, 3.5],
            r: quat_from_axis_angle([0.3, 1.0, -0.2], 1.1),
            s: [1.0, 2.0, 0.5],
        };
        let (back, err) = Trs::from_mat4(&trs.to_mat4());
        assert!(err < 1e-12, "err {err}");
        assert!(close(&back.t, &trs.t, 1e-12));
        assert!(close(&back.s, &trs.s, 1e-12));
        assert!(close(&back.r, &quat_canonical(trs.r), 1e-12));
    }

    #[test]
    fn inverse_identity() {
        let m = Trs { t: [4.0, 5.0, 6.0], r: quat_from_axis_angle([0.0, 1.0, 0.0], 0.7), s: [2.0, 2.0, 2.0] }
            .to_mat4();
        let inv = mat4_inverse(&m).unwrap();
        assert!(mat4_max_abs_diff(&mat4_mul(&m, &inv), &IDENTITY) < 1e-12);
    }

    #[test]
    fn quat_rotate_matches_matrix() {
        let q = quat_from_axis_angle([1.0, 1.0, 0.0], 0.9);
        let v = [0.2, -0.4, 1.3];
        let m = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
        assert!(close(&quat_rotate(q, v), &mat4_transform_point(&m, v), 1e-12));
    }

    #[test]
    fn zup_conversion() {
        let p = mat4_transform_point(&zup_to_yup(), [1.0, 2.0, 3.0]);
        assert!(close(&p, &[1.0, 3.0, -2.0], 1e-12), "{p:?}");
    }

    #[test]
    fn shear_detected() {
        let mut m = IDENTITY;
        m[4] = 0.5; // shear: x += 0.5*y
        let (_, err) = Trs::from_mat4(&m);
        assert!(err > 1e-3);
    }
}
