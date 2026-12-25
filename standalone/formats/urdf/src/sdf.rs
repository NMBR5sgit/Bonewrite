//! SDFormat document → [`Robot`]s (ADR-0059).
//!
//! Elements, defaults and frame semantics follow the SDFormat
//! specification (<http://sdformat.org/spec>, versions 1.6 to 1.9; element
//! descriptions from <https://github.com/gazebosim/sdformat/tree/sdf14/sdf>):
//! `<pose>` is `x y z roll pitch yaw` (or `quat_xyzw`, optionally in
//! degrees) expressed in `@relative_to` (1.7+) or the parent element's
//! frame; a link pose defaults to the model frame, a joint pose to the
//! child link frame, a `<frame>` pose to its `@attached_to` frame; a joint
//! `<axis><xyz>` (default `0 0 1`) is in the joint frame unless
//! `@expressed_in` (1.7+) or `<use_parent_model_frame>` (1.6) says
//! otherwise; `<limit>` defaults are `lower -1e16`, `upper 1e16`,
//! `effort -1`, `velocity -1`.
//!
//! The bone of a link that is the child of a joint has the joint frame
//! (that is the frame the axis rotates about), so link-relative visuals,
//! collisions and inertials are re-expressed in it. Every `<model>` of a
//! file (top level or in a `<world>`) becomes one [`Robot`]; the rest of a
//! world is reported, not read.

use crate::model::*;
use crate::read::Tally;
use crate::urdf::floats;
use crate::xml::{Dom, ROOT};
use bw_math::{IDENTITY, Mat4, Vec3, mat4_inverse, mat4_mul};
use bw_plugin_abi::*;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeSet, HashMap};

/// SDF's "no limit" magnitude (`<lower>`/`<upper>` defaults).
const UNLIMITED: f64 = 1e16;

/// (name, element) pairs in document order.
type Named = Vec<(String, usize)>;

struct Ctx<'a> {
    d: &'a Dom,
    minor: u32,
}

fn text_f(c: &Ctx, e: usize, name: &str, default: f64, t: &mut Tally) -> f64 {
    let Some(s) = c.d.child_text(e, name) else { return default };
    match floats(s) {
        Some(v) if v.len() == 1 => v[0],
        _ => {
            t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VALUE_INVALID", format!("<{name}>{s}</{name}> is not a finite number; the default is used"));
            default
        }
    }
}

fn text_n(c: &Ctx, e: usize, name: &str, n: usize, t: &mut Tally) -> Option<Vec<f64>> {
    let s = c.d.child_text(e, name)?;
    match floats(s) {
        Some(v) if v.len() == n => Some(v),
        _ => {
            t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VALUE_INVALID", format!("<{name}>{s}</{name}> is not {n} finite numbers; the default is used"));
            None
        }
    }
}

fn v3(c: &Ctx, e: usize, name: &str, default: Vec3, t: &mut Tally) -> Vec3 {
    text_n(c, e, name, 3, t).map_or(default, |v| [v[0], v[1], v[2]])
}

/// `<pose>` of element `e`: (transform, `relative_to` frame if named).
fn pose_of(c: &Ctx, e: usize, t: &mut Tally) -> (Mat4, Option<String>) {
    let Some(p) = c.d.child(e, "pose") else { return (IDENTITY, None) };
    let d = c.d;
    let mut rel = d.attr(p, "relative_to").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if rel.is_none()
        && let Some(f) = d.attr(p, "frame").map(str::trim).filter(|s| !s.is_empty())
    {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "SDF_POSE_FRAME_ATTRIBUTE", "SDF 1.5/1.6 <pose frame=\"...\"> read as SDF 1.7 relative_to");
        rel = Some(f.to_string());
    }
    if rel.is_some() && c.minor < 7 {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "SDF_RELATIVE_TO_EARLY", "@relative_to is an SDF 1.7 attribute; honoured in an older file");
    }
    let text = d.text(p).trim();
    let Some(v) = floats(text) else {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VALUE_INVALID", format!("<pose>{text}</pose> is not numeric; identity used"));
        return (IDENTITY, rel);
    };
    let degrees = matches!(d.attr(p, "degrees").map(str::trim), Some("true" | "1"));
    let quat = d.attr(p, "rotation_format").map(str::trim) == Some("quat_xyzw");
    let m = match (quat, v.len()) {
        (_, 0) => IDENTITY,
        (false, 6) => {
            let k = if degrees { std::f64::consts::PI / 180.0 } else { 1.0 };
            pose([v[0], v[1], v[2]], [v[3] * k, v[4] * k, v[5] * k])
        }
        (true, 7) => pose_q([v[0], v[1], v[2]], [v[3], v[4], v[5], v[6]]),
        _ => {
            t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VALUE_INVALID", format!("<pose>{text}</pose> has the wrong number of values; identity used"));
            IDENTITY
        }
    };
    (m, rel)
}

#[derive(Clone)]
struct FrameDef {
    pose: Mat4,
    rel: Option<String>,
    /// Frame used when `rel` is absent.
    default_rel: Option<String>,
}

/// Model-scope frame graph (links, joints, `<frame>`s).
struct Frames {
    defs: HashMap<String, FrameDef>,
    memo: HashMap<String, Mat4>,
}

impl Frames {
    /// Pose of frame `name` in the model frame.
    fn resolve(&mut self, name: &str, depth: usize, t: &mut Tally) -> Mat4 {
        if name.is_empty() || name == "__model__" {
            return IDENTITY;
        }
        if let Some(m) = self.memo.get(name) {
            return *m;
        }
        let Some(def) = self.defs.get(name).cloned() else {
            t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "SDF_FRAME_UNKNOWN",
                format!("frame '{name}' is not a link, joint or frame of the model; the model frame is used"),
            );
            return IDENTITY;
        };
        if depth > 64 {
            t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_FRAME_CYCLE", format!("the pose graph through '{name}' has a cycle; the model frame is used"));
            return IDENTITY;
        }
        let base = match def.rel.as_deref().or(def.default_rel.as_deref()) {
            Some(r) if r != name => self.resolve(r, depth + 1, t),
            _ => IDENTITY,
        };
        let m = mat4_mul(&base, &def.pose);
        self.memo.insert(name.to_string(), m);
        m
    }
}

fn geometry(c: &Ctx, e: usize, owner: &str, t: &mut Tally) -> Option<Geometry> {
    let d = c.d;
    let what = d.name(e).to_string();
    let Some(s) = d.child(e, "geometry").and_then(|g| d.children(g).next()) else {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_GEOMETRY_MISSING", format!("a <{what}> of link '{owner}' has no geometry; skipped"));
        return None;
    };
    Some(match d.name(s) {
        "box" => Geometry::Box { size: v3(c, s, "size", [1.0; 3], t) },
        "cylinder" => Geometry::Cylinder { radius: text_f(c, s, "radius", 1.0, t), length: text_f(c, s, "length", 1.0, t) },
        "sphere" => Geometry::Sphere { radius: text_f(c, s, "radius", 1.0, t) },
        "capsule" => Geometry::Capsule { radius: text_f(c, s, "radius", 0.5, t), length: text_f(c, s, "length", 1.0, t) },
        "ellipsoid" => Geometry::Ellipsoid { radii: v3(c, s, "radii", [1.0; 3], t) },
        "plane" => {
            let size = text_n(c, s, "size", 2, t).map_or([1.0, 1.0], |v| [v[0], v[1]]);
            Geometry::Plane { normal: norm(v3(c, s, "normal", [0.0, 0.0, 1.0], t)).unwrap_or([0.0, 0.0, 1.0]), size }
        }
        "mesh" => {
            let Some(uri) = d.child_text(s, "uri").filter(|u| !u.is_empty()) else {
                t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_GEOMETRY_MISSING", format!("a <mesh> of link '{owner}' has no <uri>; skipped"));
                return None;
            };
            if d.child(s, "submesh").is_some() {
                t.add(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "SDF_SUBMESH_IGNORED", "<mesh><submesh> selection is not supported; the whole mesh file is used");
            }
            Geometry::Mesh { filename: uri.to_string(), scale: v3(c, s, "scale", [1.0; 3], t) }
        }
        other => {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "SDF_GEOMETRY_UNSUPPORTED",
                format!("<{other}> geometry is not supported; a <{what}> of link '{owner}' skipped"),
            );
            return None;
        }
    })
}

fn material(c: &Ctx, m: usize, t: &mut Tally) -> MaterialRef {
    let d = c.d;
    let col = |name: &str, t: &mut Tally| -> Option<[f64; 4]> {
        let s = d.child_text(m, name)?;
        match floats(s) {
            Some(v) if v.len() == 4 => Some([v[0], v[1], v[2], v[3]]),
            Some(v) if v.len() == 3 => Some([v[0], v[1], v[2], 1.0]),
            _ => {
                t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VALUE_INVALID", format!("<{name}>{s}</{name}> is not a colour"));
                None
            }
        }
    };
    let color = col("diffuse", t).or_else(|| col("ambient", t));
    let texture = d.path_text(m, &["pbr", "metal", "albedo_map"]).or_else(|| d.path_text(m, &["pbr", "specular", "albedo_map"]));
    if d.child(m, "script").is_some() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "SDF_MATERIAL_SCRIPT_IGNORED",
            "<material><script> (OGRE material scripts) is not read; the diffuse colour is used",
        );
    }
    for n in ["specular", "emissive", "shader", "pbr"] {
        if d.child(m, n).is_some() && !(n == "pbr" && texture.is_some()) {
            t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "SDF_MATERIAL_PARTS_IGNORED",
                "material <specular>, <emissive>, <shader> and <pbr> parameters other than the albedo map are not read",
            );
        }
    }
    MaterialRef { name: None, color, texture: texture.map(str::to_string) }
}

fn ignored(c: &Ctx, e: usize, known: &[&str], t: &mut Tally) {
    for k in c.d.children(e) {
        let n = c.d.name(k);
        if !known.contains(&n) {
            t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "SDF_ELEMENT_IGNORED", format!("<{}> child <{n}> is not read", c.d.name(e)));
        }
    }
}

fn axis_json(c: &Ctx, a: usize, frame_rot: &Mat4, t: &mut Tally) -> (Vec3, J) {
    let xyz = norm(rot_vec(frame_rot, v3(c, a, "xyz", [0.0, 0.0, 1.0], t))).unwrap_or([0.0, 0.0, 1.0]);
    let mut o = Map::new();
    o.insert("xyz".into(), json!(xyz));
    if let Some(l) = c.d.child(a, "limit") {
        let mut lim = Map::new();
        for (k, def) in [("lower", -UNLIMITED), ("upper", UNLIMITED), ("effort", -1.0), ("velocity", -1.0)] {
            lim.insert(k.into(), J::from(text_f(c, l, k, def, t)));
        }
        o.insert("limit".into(), J::Object(lim));
    }
    if let Some(dy) = c.d.child(a, "dynamics") {
        let mut m = Map::new();
        for k in ["damping", "friction", "spring_reference", "spring_stiffness"] {
            m.insert(k.into(), J::from(text_f(c, dy, k, 0.0, t)));
        }
        o.insert("dynamics".into(), J::Object(m));
    }
    (xyz, J::Object(o))
}

fn model(c: &Ctx, m: usize, placement: Mat4, t: &mut Tally) -> Robot {
    let d = c.d;
    let name = d.attr(m, "name").filter(|s| !s.is_empty()).unwrap_or("model").to_string();
    let mut frames = Frames { defs: HashMap::new(), memo: HashMap::new() };
    let (mut links, mut joints): (Named, Named) = (vec![], vec![]);
    let mut seen = BTreeSet::new();
    for k in d.children(m) {
        let kind = d.name(k);
        if !["link", "joint", "frame"].contains(&kind) {
            match kind {
                "pose" => {}
                "model" | "include" => t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "SDF_NESTED_MODEL_UNSUPPORTED",
                    format!("nested <{kind}> inside model '{name}' is not read (flatten the model or import it on its own)"),
                ),
                other => t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "SDF_ELEMENT_IGNORED", format!("<model> child <{other}> is not read")),
            }
            continue;
        }
        let n = d.attr(k, "name").unwrap_or("").to_string();
        if n.is_empty() || !seen.insert(n.clone()) {
            t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "SDF_NAME_INVALID", format!("a <{kind}> with an empty or repeated name '{n}' in model '{name}' skipped"));
            continue;
        }
        let (p, rel) = pose_of(c, k, t);
        let default_rel = match kind {
            "link" => None,
            "joint" => d.child_text(k, "child").map(str::to_string),
            _ => d.attr(k, "attached_to").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        };
        frames.defs.insert(n.clone(), FrameDef { pose: p, rel, default_rel });
        match kind {
            "link" => links.push((n, k)),
            "joint" => joints.push((n, k)),
            _ => {}
        }
    }
    let link_set: BTreeSet<&str> = links.iter().map(|(n, _)| n.as_str()).collect();

    // Joints first: they decide each child link's bone frame.
    let mut out_joints: Vec<Joint> = vec![];
    let mut bone_frame: HashMap<String, Mat4> = HashMap::new();
    for (jn, k) in &joints {
        let kind = d.attr(*k, "type").unwrap_or("").trim().to_string();
        let parent = d.child_text(*k, "parent").unwrap_or("").to_string();
        let child = d.child_text(*k, "child").unwrap_or("").to_string();
        if !link_set.contains(child.as_str()) || !(parent == "world" || link_set.contains(parent.as_str())) {
            t.add(
                RIG_CAT_ERROR,
                RIG_SEV_HIGH,
                "SDF_JOINT_INVALID",
                format!("joint '{jn}' connects '{parent}' to '{child}', which are not links of model '{name}' (or 'world'); skipped"),
            );
            continue;
        }
        if bone_frame.contains_key(&child) {
            t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "SDF_JOINT_INVALID", format!("link '{child}' is the child of more than one joint; joint '{jn}' skipped"));
            continue;
        }
        let xj = frames.resolve(jn, 0, t);
        bone_frame.insert(child.clone(), xj);
        let mut j = Joint::new(jn, &kind, (parent != "world").then_some(parent), &child);
        let inv_j = mat4_inverse(&xj).unwrap_or(IDENTITY);
        let axis_frame = |a: usize, frames: &mut Frames, t: &mut Tally| -> Mat4 {
            let e = d.child(a, "xyz").and_then(|x| d.attr(x, "expressed_in")).map(str::trim).filter(|s| !s.is_empty());
            let parent_model = matches!(d.child_text(a, "use_parent_model_frame"), Some("true" | "1"));
            match (e, parent_model) {
                (Some(f), _) => mat4_mul(&inv_j, &frames.resolve(f, 0, t)),
                (None, true) => inv_j,
                _ => IDENTITY,
            }
        };
        if let Some(a) = d.child(*k, "axis") {
            let f = axis_frame(a, &mut frames, t);
            let (xyz, extra) = axis_json(c, a, &f, t);
            j.axis = xyz;
            let lim = extra.get("limit");
            let g = |k: &str, def: f64| lim.and_then(|l| l.get(k)).and_then(J::as_f64).unwrap_or(def);
            let (lo, hi) = (g("lower", -UNLIMITED), g("upper", UNLIMITED));
            let unlimited = lo <= -UNLIMITED && hi >= UNLIMITED;
            j.limit = Some(Limit {
                lower: if unlimited { f64::NEG_INFINITY } else { lo },
                upper: if unlimited { f64::INFINITY } else { hi },
                effort: g("effort", -1.0),
                velocity: g("velocity", -1.0),
            });
            if let Some(dy) = extra.get("dynamics") {
                let g = |k: &str| dy.get(k).and_then(J::as_f64).unwrap_or(0.0);
                j.dynamics = Some((g("damping"), g("friction")));
                if g("spring_reference") != 0.0 || g("spring_stiffness") != 0.0 {
                    j.extra.insert("spring".into(), json!({ "reference": g("spring_reference"), "stiffness": g("spring_stiffness") }));
                }
            }
        } else {
            j.axis = [0.0, 0.0, 1.0];
        }
        if let Some(a) = d.child(*k, "axis2") {
            let f = axis_frame(a, &mut frames, t);
            j.extra.insert("axis2".into(), axis_json(c, a, &f, t).1);
        }
        for key in ["thread_pitch", "gearbox_ratio"] {
            if d.child(*k, key).is_some() {
                j.extra.insert(key.into(), J::from(text_f(c, *k, key, 1.0, t)));
            }
        }
        if let Some(r) = d.child_text(*k, "gearbox_reference_body") {
            j.extra.insert("gearbox_reference_body".into(), J::from(r));
        }
        ignored(c, *k, &["pose", "parent", "child", "axis", "axis2", "thread_pitch", "gearbox_ratio", "gearbox_reference_body"], t);
        out_joints.push(j);
    }

    let mut out_links = vec![];
    for (ln, k) in &links {
        let xl = frames.resolve(ln, 0, t);
        let b = bone_frame.get(ln).copied().unwrap_or(xl);
        let inv_b = mat4_inverse(&b).unwrap_or(IDENTITY);
        // Element pose (link-relative unless relative_to) in the bone frame.
        let local = |e: usize, frames: &mut Frames, t: &mut Tally| -> Mat4 {
            let (p, rel) = pose_of(c, e, t);
            let base = match rel {
                Some(r) => frames.resolve(&r, 0, t),
                None => xl,
            };
            mat4_mul(&inv_b, &mat4_mul(&base, &p))
        };
        let mut l = Link::new(ln);
        l.root_origin = mat4_mul(&placement, &b);
        for e in d.children(*k) {
            match d.name(e) {
                "visual" => {
                    if let Some(geometry) = geometry(c, e, ln, t) {
                        let material = d.child(e, "material").map(|m| material(c, m, t));
                        let origin = local(e, &mut frames, t);
                        l.visuals.push(Visual { name: d.attr(e, "name").map(str::to_string), origin, geometry, material });
                        ignored(c, e, &["pose", "geometry", "material"], t);
                    }
                }
                "collision" => {
                    if let Some(geometry) = geometry(c, e, ln, t) {
                        let origin = local(e, &mut frames, t);
                        l.collisions.push(Collision { name: d.attr(e, "name").map(str::to_string), origin, geometry });
                    }
                }
                "inertial" => {
                    let mass = text_f(c, e, "mass", 1.0, t);
                    let mut inertia = [1.0, 0.0, 0.0, 1.0, 0.0, 1.0];
                    if let Some(i) = d.child(e, "inertia") {
                        for (n, key) in ["ixx", "ixy", "ixz", "iyy", "iyz", "izz"].iter().enumerate() {
                            inertia[n] = text_f(c, i, key, inertia[n], t);
                        }
                    }
                    let origin = local(e, &mut frames, t);
                    l.inertial = Some(Inertial { origin, mass, inertia });
                }
                "pose" => {}
                other => t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "SDF_ELEMENT_IGNORED", format!("<link> child <{other}> is not read")),
            }
        }
        out_links.push(l);
    }
    // Joint origins: child bone frame in the parent bone frame.
    for j in &mut out_joints {
        let child = bone_frame[&j.child];
        j.origin = match &j.parent {
            None => mat4_mul(&placement, &child),
            Some(p) => {
                let pb = bone_frame.get(p).copied().unwrap_or_else(|| frames.resolve(p, 0, t));
                mat4_mul(&mat4_inverse(&pb).unwrap_or(IDENTITY), &child)
            }
        };
    }
    Robot { name, links: out_links, joints: out_joints, materials: vec![], extra_xml: vec![] }
}

/// Read a parsed SDF document: every model in it.
pub(crate) fn read(d: &Dom, t: &mut Tally) -> Result<Vec<Robot>, (&'static str, String)> {
    if d.name(ROOT) != "sdf" {
        return Err(("SDF_NOT_SDF", format!("the root element is <{}>, not <sdf>", d.name(ROOT))));
    }
    let version = d.attr(ROOT, "version").unwrap_or("").trim().to_string();
    let (major, minor) = version.split_once('.').and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))).unwrap_or((0, 0));
    if major != 1 || !(6..=9).contains(&minor) {
        t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "SDF_VERSION", format!("SDF version '{version}' is outside 1.6-1.9; read with the 1.9 rules"));
    }
    let c = Ctx { d, minor: if major == 1 { minor } else { 9 } };
    let mut models: Vec<(usize, Mat4)> = vec![];
    let mut dropped: BTreeSet<String> = BTreeSet::new();
    for k in d.children(ROOT) {
        match d.name(k) {
            "model" => models.push((k, pose_of(&c, k, t).0)),
            "world" => {
                for w in d.children(k) {
                    match d.name(w) {
                        "model" => models.push((w, pose_of(&c, w, t).0)),
                        "include" => t.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_HIGH,
                            "SDF_INCLUDE_UNSUPPORTED",
                            format!(
                                "<include> of '{}' is not resolved (Fuel and model:// includes are not fetched); import the model file directly",
                                d.child_text(w, "uri").unwrap_or("")
                            ),
                        ),
                        other => {
                            dropped.insert(other.to_string());
                        }
                    }
                }
            }
            other => {
                dropped.insert(other.to_string());
            }
        }
    }
    if !dropped.is_empty() {
        let names: Vec<String> = dropped.iter().map(|n| format!("<{n}>")).collect();
        t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "SDF_WORLD_ELEMENTS_DROPPED", format!("world content other than models is not read: {}", names.join(", ")));
    }
    if models.is_empty() {
        return Err(("SDF_NO_MODEL", "the file has no <model> (at the top level or in a <world>)".into()));
    }
    Ok(models.into_iter().map(|(m, p)| model(&c, m, p, t)).collect())
}
