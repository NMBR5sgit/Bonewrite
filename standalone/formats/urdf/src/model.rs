//! The format-neutral robot description both readers produce and both
//! writers consume, plus the frame math (ADR-0059).
//!
//! Every transform here is in the robot's own convention: right-handed,
//! Z up, metres. A link frame here is the frame of the bone the link
//! becomes: for URDF the link frame itself (the joint frame is the child
//! link frame); for SDF the joint frame of the joint whose child the link
//! is (link-relative data is re-expressed in it by the SDF reader).
//! [`C`] converts into Bonewrite's Y-up space: `(x, y, z) → (x, z, -y)`.

use bw_math::{IDENTITY, Mat4, Quat, Trs, Vec3, mat4_mul, quat_from_axis_angle, quat_mul};
use serde_json::{Map, Value as J, json};

/// Z-up → Y-up basis change (column-major).
pub const C: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
/// Y-up → Z-up (the inverse of [`C`]).
pub const C_INV: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];

pub fn to_canon(m: &Mat4) -> Mat4 {
    mat4_mul(&mat4_mul(&C, m), &C_INV)
}
pub fn from_canon(m: &Mat4) -> Mat4 {
    mat4_mul(&mat4_mul(&C_INV, m), &C)
}
pub fn canon_vec(v: Vec3) -> Vec3 {
    [v[0], v[2], -v[1]]
}
pub fn uncanon_vec(v: Vec3) -> Vec3 {
    [v[0], -v[2], v[1]]
}

/// URDF/SDF roll-pitch-yaw: fixed axes X, then Y, then Z (`Rz·Ry·Rx`).
pub fn rpy_quat(rpy: Vec3) -> Quat {
    let qx = quat_from_axis_angle([1.0, 0.0, 0.0], rpy[0]);
    let qy = quat_from_axis_angle([0.0, 1.0, 0.0], rpy[1]);
    let qz = quat_from_axis_angle([0.0, 0.0, 1.0], rpy[2]);
    quat_mul(qz, quat_mul(qy, qx))
}

pub fn pose(xyz: Vec3, rpy: Vec3) -> Mat4 {
    Trs { t: xyz, r: rpy_quat(rpy), s: [1.0; 3] }.to_mat4()
}

/// A rigid transform from a quaternion (any norm) and a translation.
pub fn pose_q(xyz: Vec3, q: Quat) -> Mat4 {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let r = if n > 1e-12 && n.is_finite() { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] } else { [0.0, 0.0, 0.0, 1.0] };
    Trs { t: xyz, r, s: [1.0; 3] }.to_mat4()
}

fn clean(v: f64) -> f64 {
    if v.abs() < 1e-12 { 0.0 } else { v }
}

/// Translation and roll-pitch-yaw of a rigid transform (scale ignored).
pub fn xyz_rpy(m: &Mat4) -> (Vec3, Vec3) {
    let (trs, _) = Trs::from_mat4(m);
    let r = Trs { t: [0.0; 3], r: trs.r, s: [1.0; 3] }.to_mat4();
    let at = |row: usize, col: usize| r[col * 4 + row];
    let sp = -at(2, 0);
    let (roll, pitch, yaw) = if sp.abs() < 1.0 - 1e-12 {
        (at(2, 1).atan2(at(2, 2)), sp.asin(), at(1, 0).atan2(at(0, 0)))
    } else {
        (0.0, std::f64::consts::FRAC_PI_2.copysign(sp), (-at(0, 1)).atan2(at(1, 1)))
    };
    ([clean(m[12]), clean(m[13]), clean(m[14])], [clean(roll), clean(pitch), clean(yaw)])
}

/// Remove scale and shear: the rigid part of an affine transform.
pub fn rigid(m: &Mat4) -> Mat4 {
    let (trs, _) = Trs::from_mat4(m);
    Trs { t: trs.t, r: trs.r, s: [1.0; 3] }.to_mat4()
}

pub fn is_identity(m: &Mat4, tol: f64) -> bool {
    m.iter().zip(IDENTITY.iter()).all(|(a, b)| (a - b).abs() <= tol)
}

/// Linear part applied to a direction.
pub fn rot_vec(m: &Mat4, v: Vec3) -> Vec3 {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}

pub fn norm(v: Vec3) -> Option<Vec3> {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (l > 1e-12 && l.is_finite()).then(|| [v[0] / l, v[1] / l, v[2] / l])
}

/// Shortest text that reads back as the same `f64`; `-0` written as `0`.
pub fn num(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v };
    format!("{v}")
}
pub fn nums(v: &[f64]) -> String {
    v.iter().map(|x| num(*x)).collect::<Vec<_>>().join(" ")
}

// ------------------------------------------------------------------ data

#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    Box {
        size: Vec3,
    },
    Cylinder {
        radius: f64,
        length: f64,
    },
    Sphere {
        radius: f64,
    },
    /// SDF 1.9 `<capsule>`: a cylinder along Z with hemispherical caps.
    Capsule {
        radius: f64,
        length: f64,
    },
    /// SDF 1.9 `<ellipsoid>` (`radii`).
    Ellipsoid {
        radii: Vec3,
    },
    /// SDF `<plane>`: a finite rectangle (`size`) facing `normal`.
    Plane {
        normal: Vec3,
        size: [f64; 2],
    },
    Mesh {
        filename: String,
        scale: Vec3,
    },
}

impl Geometry {
    pub fn to_json(&self) -> J {
        match self {
            Self::Box { size } => json!({ "box": { "size": size } }),
            Self::Cylinder { radius, length } => json!({ "cylinder": { "radius": radius, "length": length } }),
            Self::Sphere { radius } => json!({ "sphere": { "radius": radius } }),
            Self::Capsule { radius, length } => json!({ "capsule": { "radius": radius, "length": length } }),
            Self::Ellipsoid { radii } => json!({ "ellipsoid": { "radii": radii } }),
            Self::Plane { normal, size } => json!({ "plane": { "normal": normal, "size": size } }),
            Self::Mesh { filename, scale } => json!({ "mesh": { "filename": filename, "scale": scale } }),
        }
    }
    pub fn from_json(v: &J) -> Option<Self> {
        let o = v.as_object()?;
        let (k, b) = o.iter().next()?;
        let f = |n: &str| b.get(n).and_then(J::as_f64);
        let v3 = |n: &str| -> Option<Vec3> {
            let a = b.get(n)?.as_array()?;
            (a.len() == 3).then_some(())?;
            Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
        };
        Some(match k.as_str() {
            "box" => Self::Box { size: v3("size")? },
            "cylinder" => Self::Cylinder { radius: f("radius")?, length: f("length")? },
            "sphere" => Self::Sphere { radius: f("radius")? },
            "capsule" => Self::Capsule { radius: f("radius")?, length: f("length")? },
            "ellipsoid" => Self::Ellipsoid { radii: v3("radii")? },
            "plane" => {
                let s = b.get("size")?.as_array()?;
                (s.len() == 2).then_some(())?;
                Self::Plane { normal: v3("normal")?, size: [s[0].as_f64()?, s[1].as_f64()?] }
            }
            "mesh" => Self::Mesh { filename: b.get("filename")?.as_str()?.to_string(), scale: v3("scale")? },
            _ => return None,
        })
    }
    pub fn is_primitive(&self) -> bool {
        !matches!(self, Self::Mesh { .. })
    }
    /// Whether URDF has an element for this shape.
    pub fn in_urdf(&self) -> bool {
        matches!(self, Self::Box { .. } | Self::Cylinder { .. } | Self::Sphere { .. } | Self::Mesh { .. })
    }
}

/// A material as written in the file: a name and/or an inline colour and
/// texture.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MaterialRef {
    pub name: Option<String>,
    pub color: Option<[f64; 4]>,
    pub texture: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Visual {
    pub name: Option<String>,
    /// Visual frame in the link (bone) frame.
    pub origin: Mat4,
    pub geometry: Geometry,
    pub material: Option<MaterialRef>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Collision {
    pub name: Option<String>,
    pub origin: Mat4,
    pub geometry: Geometry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Inertial {
    pub origin: Mat4,
    pub mass: f64,
    /// ixx, ixy, ixz, iyy, iyz, izz.
    pub inertia: [f64; 6],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub name: String,
    pub visuals: Vec<Visual>,
    pub collisions: Vec<Collision>,
    pub inertial: Option<Inertial>,
    /// Bone frame in the robot (world) frame when the link is a root of
    /// the tree (URDF: identity; SDF: model pose · link/joint pose).
    pub root_origin: Mat4,
}

impl Link {
    pub fn new(name: &str) -> Self {
        Link { name: name.to_string(), visuals: vec![], collisions: vec![], inertial: None, root_origin: IDENTITY }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    pub lower: f64,
    pub upper: f64,
    pub effort: f64,
    pub velocity: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mimic {
    pub joint: String,
    pub multiplier: f64,
    pub offset: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Joint {
    pub name: String,
    /// URDF/SDF type name as written (lower case).
    pub kind: String,
    /// `None` = the world (SDF `world` parent).
    pub parent: Option<String>,
    pub child: String,
    /// Child bone frame in the parent bone frame (for a world parent: in
    /// the robot frame).
    pub origin: Mat4,
    /// Unit axis in the joint (= child bone) frame.
    pub axis: Vec3,
    pub limit: Option<Limit>,
    /// (damping, friction)
    pub dynamics: Option<(f64, f64)>,
    pub mimic: Option<Mimic>,
    /// `<calibration>` / `<safety_controller>` attributes as numbers.
    pub calibration: Option<Map<String, J>>,
    pub safety: Option<Map<String, J>>,
    /// Format-specific extras kept verbatim (SDF `axis2`, `screw_thread_pitch`, ...).
    pub extra: Map<String, J>,
}

impl Joint {
    pub fn new(name: &str, kind: &str, parent: Option<String>, child: &str) -> Self {
        Joint {
            name: name.to_string(),
            kind: kind.to_string(),
            parent,
            child: child.to_string(),
            origin: IDENTITY,
            axis: [1.0, 0.0, 0.0],
            limit: None,
            dynamics: None,
            mimic: None,
            calibration: None,
            safety: None,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Robot {
    pub name: String,
    pub links: Vec<Link>,
    pub joints: Vec<Joint>,
    /// Robot-level named materials, in document order.
    pub materials: Vec<(String, MaterialRef)>,
    /// Robot-level elements kept verbatim (`<transmission>`, `<gazebo>`, ...).
    pub extra_xml: Vec<String>,
}

pub fn origin_json(m: &Mat4) -> J {
    let (xyz, rpy) = xyz_rpy(m);
    json!({ "xyz": xyz, "rpy": rpy })
}

pub fn origin_from_json(v: Option<&J>) -> Mat4 {
    let g = |k: &str| -> Vec3 {
        v.and_then(|v| v.get(k))
            .and_then(J::as_array)
            .filter(|a| a.len() == 3)
            .map_or([0.0; 3], |a| [a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0), a[2].as_f64().unwrap_or(0.0)])
    };
    pose(g("xyz"), g("rpy"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_math::{mat4_inverse, mat4_max_abs_diff, mat4_transform_point};

    fn close(a: &[f64], b: &[f64], eps: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= eps)
    }

    #[test]
    fn rpy_is_fixed_axis_xyz() {
        // roll about X maps +Y to +Z.
        let m = pose([0.0; 3], [std::f64::consts::FRAC_PI_2, 0.0, 0.0]);
        assert!(close(&rot_vec(&m, [0.0, 1.0, 0.0]), &[0.0, 0.0, 1.0], 1e-12));
        // yaw about Z maps +X to +Y.
        let m = pose([0.0; 3], [0.0, 0.0, std::f64::consts::FRAC_PI_2]);
        assert!(close(&rot_vec(&m, [1.0, 0.0, 0.0]), &[0.0, 1.0, 0.0], 1e-12));
        // Composition order: R = Rz(y)·Ry(p)·Rx(r) (urdfdom Rotation::setFromRPY).
        let (r, p, y) = (0.3, -0.7, 1.9);
        let m = pose([0.0; 3], [r, p, y]);
        let manual = mat4_mul(&pose([0.0; 3], [0.0, 0.0, y]), &mat4_mul(&pose([0.0; 3], [0.0, p, 0.0]), &pose([0.0; 3], [r, 0.0, 0.0])));
        assert!(mat4_max_abs_diff(&m, &manual) < 1e-12);
    }

    #[test]
    fn rpy_round_trips_including_gimbal_lock() {
        for rpy in [[0.3, -0.7, 1.9], [0.0, 0.0, 0.0], [-3.0, 1.2, -0.4], [0.5, std::f64::consts::FRAC_PI_2, 0.25], [0.0, -std::f64::consts::FRAC_PI_2, 1.0]] {
            let m = pose([1.0, -2.0, 0.5], rpy);
            let (xyz, back) = xyz_rpy(&m);
            assert!(close(&xyz, &[1.0, -2.0, 0.5], 1e-12));
            assert!(mat4_max_abs_diff(&pose(xyz, back), &m) < 1e-9, "{rpy:?} -> {back:?}");
        }
    }

    #[test]
    fn basis_change_is_z_up_to_y_up() {
        assert!(close(&mat4_transform_point(&C, [1.0, 2.0, 3.0]), &[1.0, 3.0, -2.0], 0.0));
        assert_eq!(canon_vec([1.0, 2.0, 3.0]), [1.0, 3.0, -2.0]);
        assert_eq!(uncanon_vec(canon_vec([1.0, 2.0, 3.0])), [1.0, 2.0, 3.0]);
        assert!(mat4_max_abs_diff(&mat4_mul(&C, &C_INV), &IDENTITY) == 0.0);
        assert!(mat4_max_abs_diff(&C_INV, &mat4_inverse(&C).unwrap()) < 1e-15);
        assert!(mat4_max_abs_diff(&C, &bw_math::zup_to_yup()) < 1e-15);
        let m = pose([1.0, 2.0, 3.0], [0.1, 0.2, 0.3]);
        assert!(mat4_max_abs_diff(&from_canon(&to_canon(&m)), &m) < 1e-15);
    }

    #[test]
    fn numbers_are_shortest_and_never_negative_zero() {
        assert_eq!(num(-0.0), "0");
        assert_eq!(num(0.1), "0.1");
        assert_eq!(nums(&[1.0, -2.5, 1e-3]), "1 -2.5 0.001");
    }

    #[test]
    fn geometry_json_round_trips() {
        for g in [
            Geometry::Box { size: [1.0, 2.0, 3.0] },
            Geometry::Cylinder { radius: 0.5, length: 2.0 },
            Geometry::Sphere { radius: 1.5 },
            Geometry::Capsule { radius: 0.1, length: 0.4 },
            Geometry::Ellipsoid { radii: [1.0, 2.0, 3.0] },
            Geometry::Plane { normal: [0.0, 0.0, 1.0], size: [2.0, 3.0] },
            Geometry::Mesh { filename: "package://p/m.stl".into(), scale: [1.0, 1.0, 1.0] },
        ] {
            assert_eq!(Geometry::from_json(&g.to_json()), Some(g));
        }
        assert_eq!(Geometry::from_json(&json!({"cone": {}})), None);
    }
}
