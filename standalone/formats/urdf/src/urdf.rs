//! URDF document → [`Robot`] (ADR-0059).
//!
//! Elements and defaults follow the URDF XML specification
//! (<http://wiki.ros.org/urdf/XML>) and its schema
//! (<https://github.com/ros/urdfdom/blob/master/xsd/urdf.xsd>): `origin`
//! `xyz`/`rpy` default to zero, `axis` to `1 0 0`, `mesh scale` to `1 1 1`,
//! `limit` attributes and `dynamics` to 0, `mimic multiplier` to 1 and
//! `offset` to 0. Robot-level elements other than `link`, `joint` and
//! `material` (`transmission`, `gazebo`, ...) are kept verbatim.

use crate::model::*;
use crate::read::Tally;
use crate::write::UNLIMITED;
use crate::xml::{Dom, ROOT};
use bw_math::{IDENTITY, Mat4, Vec3};
use bw_plugin_abi::*;
use serde_json::{Map, Value as J};
use std::collections::BTreeSet;

pub(crate) const JOINT_TYPES: [&str; 6] = ["revolute", "continuous", "prismatic", "fixed", "floating", "planar"];

pub(crate) fn floats(s: &str) -> Option<Vec<f64>> {
    s.split_whitespace().map(|x| x.parse::<f64>().ok().filter(|v| v.is_finite())).collect()
}

/// A space-separated number list attribute with exactly `n` values.
pub(crate) fn attr_n(d: &Dom, e: usize, key: &str, n: usize, t: &mut Tally) -> Option<Vec<f64>> {
    let v = d.attr(e, key)?;
    match floats(v) {
        Some(f) if f.len() == n => Some(f),
        _ => {
            t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "URDF_VALUE_INVALID",
                format!("<{} {key}=\"{v}\"> is not {n} finite number(s); the default is used", d.name(e)),
            );
            None
        }
    }
}

pub(crate) fn attr_f(d: &Dom, e: usize, key: &str, default: f64, t: &mut Tally) -> f64 {
    attr_n(d, e, key, 1, t).map_or(default, |v| v[0])
}

fn attr_v3(d: &Dom, e: usize, key: &str, default: Vec3, t: &mut Tally) -> Vec3 {
    attr_n(d, e, key, 3, t).map_or(default, |v| [v[0], v[1], v[2]])
}

fn origin(d: &Dom, e: usize, t: &mut Tally) -> Mat4 {
    match d.child(e, "origin") {
        Some(o) => pose(attr_v3(d, o, "xyz", [0.0; 3], t), attr_v3(d, o, "rpy", [0.0; 3], t)),
        None => IDENTITY,
    }
}

fn geometry(d: &Dom, e: usize, owner: &str, t: &mut Tally) -> Option<Geometry> {
    let Some(g) = d.child(e, "geometry") else {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_GEOMETRY_MISSING", format!("a <{}> of link '{owner}' has no <geometry>; skipped", d.name(e)));
        return None;
    };
    let Some(s) = d.children(g).next() else {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_GEOMETRY_MISSING", format!("a <{}> of link '{owner}' has an empty <geometry>; skipped", d.name(e)));
        return None;
    };
    Some(match d.name(s) {
        "box" => Geometry::Box { size: attr_v3(d, s, "size", [0.0; 3], t) },
        "cylinder" => Geometry::Cylinder { radius: attr_f(d, s, "radius", 0.0, t), length: attr_f(d, s, "length", 0.0, t) },
        "sphere" => Geometry::Sphere { radius: attr_f(d, s, "radius", 0.0, t) },
        "mesh" => {
            let Some(f) = d.attr(s, "filename").filter(|f| !f.trim().is_empty()) else {
                t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_GEOMETRY_MISSING", format!("a <mesh> of link '{owner}' has no filename; skipped"));
                return None;
            };
            Geometry::Mesh { filename: f.trim().to_string(), scale: attr_v3(d, s, "scale", [1.0; 3], t) }
        }
        other => {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "URDF_GEOMETRY_UNSUPPORTED",
                format!("<{other}> geometry is not part of URDF (box, cylinder, sphere, mesh); a <{}> of link '{owner}' skipped", d.name(e)),
            );
            return None;
        }
    })
}

fn material(d: &Dom, m: usize, t: &mut Tally) -> MaterialRef {
    let color = d.child(m, "color").and_then(|c| attr_n(d, c, "rgba", 4, t)).map(|v| [v[0], v[1], v[2], v[3]]);
    let texture = d.child(m, "texture").and_then(|x| d.attr(x, "filename")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    MaterialRef { name: d.attr(m, "name").map(str::to_string).filter(|s| !s.is_empty()), color, texture }
}

fn attrs_map(d: &Dom, e: usize, keys: &[&str], t: &mut Tally) -> Map<String, J> {
    let mut m = Map::new();
    for k in keys {
        if d.attr(e, k).is_some()
            && let Some(v) = attr_n(d, e, k, 1, t)
        {
            m.insert((*k).to_string(), J::from(v[0]));
        }
    }
    m
}

fn link(d: &Dom, e: usize, name: &str, t: &mut Tally) -> Link {
    let mut l = Link::new(name);
    for c in d.children(e) {
        match d.name(c) {
            "inertial" => {
                let mass = d.child(c, "mass").map_or(0.0, |m| attr_f(d, m, "value", 0.0, t));
                let mut inertia = [0.0; 6];
                if let Some(i) = d.child(c, "inertia") {
                    for (k, key) in ["ixx", "ixy", "ixz", "iyy", "iyz", "izz"].iter().enumerate() {
                        inertia[k] = attr_f(d, i, key, 0.0, t);
                    }
                }
                l.inertial = Some(Inertial { origin: origin(d, c, t), mass, inertia });
            }
            "visual" => {
                if let Some(geometry) = geometry(d, c, name, t) {
                    let material = d.child(c, "material").map(|m| material(d, m, t));
                    l.visuals.push(Visual { name: d.attr(c, "name").map(str::to_string), origin: origin(d, c, t), geometry, material });
                }
            }
            "collision" => {
                if let Some(geometry) = geometry(d, c, name, t) {
                    l.collisions.push(Collision { name: d.attr(c, "name").map(str::to_string), origin: origin(d, c, t), geometry });
                }
            }
            other => t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_ELEMENT_IGNORED", format!("<link> child <{other}> is not read")),
        }
    }
    l
}

fn joint(d: &Dom, e: usize, name: &str, t: &mut Tally) -> Option<Joint> {
    let kind = d.attr(e, "type").unwrap_or("").trim().to_string();
    let parent = d.child(e, "parent").and_then(|p| d.attr(p, "link")).map(str::to_string);
    let child = d.child(e, "child").and_then(|p| d.attr(p, "link")).map(str::to_string);
    let (Some(parent), Some(child)) = (parent, child) else {
        t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_JOINT_INVALID", format!("joint '{name}' lacks <parent link> or <child link>; skipped"));
        return None;
    };
    if !JOINT_TYPES.contains(&kind.as_str()) {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "URDF_JOINT_TYPE_UNKNOWN",
            format!("joint '{name}' has type '{kind}', which URDF does not define; kept in the bone extension urdf:joint without a constraint"),
        );
    }
    let mut j = Joint::new(name, &kind, Some(parent), &child);
    j.origin = origin(d, e, t);
    if let Some(a) = d.child(e, "axis") {
        let v = attr_v3(d, a, "xyz", [1.0, 0.0, 0.0], t);
        match norm(v) {
            Some(n) => {
                if ((v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt() - 1.0).abs() > 1e-9 {
                    t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "URDF_AXIS_NORMALIZED", "joint axes that are not unit length normalised");
                }
                j.axis = n;
            }
            None => t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_AXIS_INVALID", format!("joint '{name}' has a zero axis; 1 0 0 used")),
        }
    }
    if let Some(l) = d.child(e, "limit") {
        let (lower, upper) = (attr_f(d, l, "lower", 0.0, t), attr_f(d, l, "upper", 0.0, t));
        // ±1e16 (SDF's "unlimited", which the exporter writes for unlimited joints).
        let unlimited = lower <= -UNLIMITED && upper >= UNLIMITED;
        j.limit = Some(Limit {
            lower: if unlimited { f64::NEG_INFINITY } else { lower },
            upper: if unlimited { f64::INFINITY } else { upper },
            effort: attr_f(d, l, "effort", 0.0, t),
            velocity: attr_f(d, l, "velocity", 0.0, t),
        });
    } else if kind == "revolute" || kind == "prismatic" {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_LIMIT_MISSING", format!("{kind} joint '{name}' has no <limit> (required); read without limits"));
    }
    if let Some(dy) = d.child(e, "dynamics") {
        j.dynamics = Some((attr_f(d, dy, "damping", 0.0, t), attr_f(d, dy, "friction", 0.0, t)));
    }
    if let Some(m) = d.child(e, "mimic") {
        match d.attr(m, "joint").filter(|s| !s.is_empty()) {
            Some(other) => {
                j.mimic = Some(Mimic { joint: other.to_string(), multiplier: attr_f(d, m, "multiplier", 1.0, t), offset: attr_f(d, m, "offset", 0.0, t) })
            }
            None => t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "URDF_MIMIC_INVALID", format!("<mimic> of joint '{name}' names no joint; ignored")),
        }
    }
    if let Some(c) = d.child(e, "calibration") {
        j.calibration = Some(attrs_map(d, c, &["rising", "falling", "reference_position"], t));
    }
    if let Some(s) = d.child(e, "safety_controller") {
        j.safety = Some(attrs_map(d, s, &["soft_lower_limit", "soft_upper_limit", "k_position", "k_velocity"], t));
    }
    for c in d.children(e) {
        let n = d.name(c);
        if !["origin", "parent", "child", "axis", "limit", "dynamics", "mimic", "calibration", "safety_controller"].contains(&n) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "URDF_ELEMENT_IGNORED", format!("<joint> child <{n}> is not read"));
        }
    }
    Some(j)
}

/// Read a parsed URDF document.
pub(crate) fn read(d: &Dom, t: &mut Tally) -> Result<Robot, (&'static str, String)> {
    if d.any_name_prefix("xacro:") {
        return Err(("URDF_XACRO_UNSUPPORTED", "the file contains xacro macros; expand it first (`xacro robot.urdf.xacro > robot.urdf`)".into()));
    }
    if d.name(ROOT) != "robot" {
        return Err(("URDF_NOT_ROBOT", format!("the root element is <{}>, not <robot>", d.name(ROOT))));
    }
    let name = d.attr(ROOT, "name").filter(|s| !s.is_empty()).unwrap_or("robot").to_string();
    let mut r = Robot { name, links: vec![], joints: vec![], materials: vec![], extra_xml: vec![] };
    let (mut link_names, mut joint_names, mut mat_names) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut kept: BTreeSet<String> = BTreeSet::new();
    for c in d.children(ROOT) {
        match d.name(c) {
            "link" => {
                let n = d.attr(c, "name").unwrap_or("").to_string();
                if n.is_empty() || !link_names.insert(n.clone()) {
                    t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_LINK_INVALID", format!("a <link> with an empty or repeated name '{n}' skipped"));
                    continue;
                }
                r.links.push(link(d, c, &n, t));
            }
            "joint" => {
                let n = d.attr(c, "name").unwrap_or("").to_string();
                if n.is_empty() || !joint_names.insert(n.clone()) {
                    t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "URDF_JOINT_INVALID", format!("a <joint> with an empty or repeated name '{n}' skipped"));
                    continue;
                }
                if let Some(j) = joint(d, c, &n, t) {
                    r.joints.push(j);
                }
            }
            "material" => {
                let m = material(d, c, t);
                match m.name.clone() {
                    Some(n) if mat_names.insert(n.clone()) => r.materials.push((n, m)),
                    other => t.add(
                        RIG_CAT_WARNING,
                        RIG_SEV_LOW,
                        "URDF_MATERIAL_INVALID",
                        format!("a robot-level <material> with an empty or repeated name '{}' skipped", other.unwrap_or_default()),
                    ),
                }
            }
            other => {
                kept.insert(other.to_string());
                r.extra_xml.push(d.to_xml(c));
            }
        }
    }
    if !kept.is_empty() {
        let names: Vec<String> = kept.iter().map(|k| format!("<{k}>")).collect();
        t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "URDF_ELEMENTS_KEPT",
            format!(
                "{} robot-level element(s) ({}) kept verbatim in the scene extension urdf:extra_xml and written back on URDF export",
                r.extra_xml.len(),
                names.join(", ")
            ),
        );
    }
    Ok(r)
}
