//! FBX constraints and rotation limits (ADR-0056).
//!
//! Export writes the IR constraints that have a matching FBX `Constraint`
//! object. It uses only the type strings, property names and connection
//! properties that ufbx 0.11.8 reads (`ufbx.c`: `ufbxi_constraint_types` /
//! `ufbxi_read_constraint`, `ufbxi_constraint_props` /
//! `ufbxi_add_constraint_prop`, `ufbxi_update_constraint`), so the importer
//! below reads every written constraint back:
//!
//! | IR | FBX `Type` | connections (OP, object → constraint) |
//! |---|---|---|
//! | `aim` | `Aim` | Constrained Object, Aim At Object, World Up Object |
//! | `copy_transform`, one channel | `Position From Positions`, `Rotation From Rotations`, `Scale From Scales` | Constrained Object, Source |
//! | `copy_transform`, several channels; `child_of`, one or more spaces | `Parent-Child` | Constrained object (Child), Source (Parent) per space |
//! | `two_bone_ik`, `fabrik` (chain of n bones) | `Single Chain IK` | First Joint, End Joint, Effector, Pole Vector Object |
//!
//! What the IR kind cannot hold (Lock, per-axis `Affect*` flags, the
//! `Translation`/`Rotation`/`Scaling` and aim `RotationOffset` offsets,
//! per-source `<Name>.Weight`) lives in the IR constraint's property
//! `fbx:constraint` (import) and is written back (export). rig-engine
//! ignores it.
//!
//! Bone joint limits and `limit_rotation` constraints become the bone's
//! `RotationMin` / `RotationMax` properties (with `RotationMinX` … flags),
//! offset by the bone's written rest rotation because FBX limits clamp the
//! absolute `Lcl Rotation`. Everything else is reported `FBX_CONSTRAINT_DROPPED`.
//!
//! Bonewrite's own data rides in user properties: `bonewrite_constraint` on
//! a Constraint object, `bonewrite_limits` / `bonewrite_limit_constraint` on
//! a bone. They hold the id, list position, properties and the exact
//! numbers, so a Bonewrite file re-imports to the same constraints. A value
//! another tool changed wins over the stored copy (`snap`).

use crate::binary::Node;
use crate::write::{Issue, euler_xyz_deg, obj_name, p, p_enum, p_user_string, p_vec, props70};
use bw_plugin_abi::sdk::{BoneInfo, NodeInfo};
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::PI;

/// User property of a Constraint object: `{id, order, influence, kind, properties?}`.
pub(crate) const CONSTRAINT_MARKER: &str = "bonewrite_constraint";
/// User property of a bone whose rotation limits are the IR joint limits: `{lower, upper}`.
pub(crate) const LIMITS_MARKER: &str = "bonewrite_limits";
/// User property of a bone whose rotation limits are a `limit_rotation`
/// constraint: `{id, order, name, enabled, influence, axes, properties?}`.
pub(crate) const LIMIT_CONSTRAINT_MARKER: &str = "bonewrite_limit_constraint";
/// Plugin property on an IR constraint: what the FBX constraint holds beyond
/// its IR kind (lock, per-axis flags, offsets, source weights). rig-engine
/// ignores it; the exporter writes it back.
pub(crate) const FBX_KEY: &str = "fbx:constraint";
const AXES: [&str; 3] = ["X", "Y", "Z"];
/// Numbers within this of the stored copy are taken from the copy.
const SNAP_TOL: f64 = 1e-9;

fn p_bool(name: &str, v: bool) -> Node {
    p(name, "bool", "", "").p(i32::from(v))
}
fn p_number(name: &str, v: f64) -> Node {
    p(name, "Number", "", "A").p(v)
}
fn p_vector(name: &str, v: [f64; 3]) -> Node {
    p_vec(name, "Vector3D", "Vector", "", v)
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}
fn index(v: Option<&Value>) -> Option<usize> {
    v.and_then(Value::as_u64).and_then(|x| usize::try_from(x).ok())
}
fn arr<'a>(v: Option<&'a Value>, key: &str) -> &'a [Value] {
    v.and_then(|v| v.get(key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}
fn vec3(v: Option<&Value>) -> Option<[f64; 3]> {
    let a = v?.as_array()?;
    let x: Vec<f64> = a.iter().filter_map(|x| x.as_f64()).filter(|x| x.is_finite()).collect();
    (a.len() == 3 && x.len() == 3).then(|| [x[0], x[1], x[2]])
}
fn flag(k: &Value, key: &str, default: bool) -> bool {
    k.get(key).and_then(Value::as_bool).unwrap_or(default)
}
fn non_empty(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => false,
    }
}
/// FBX object name as ufbx reports it (the writer strips the separators).
fn fbx_name(name: &str) -> String {
    name.chars().filter(|&c| c != '\0' && c != '\u{1}').collect()
}

/// Constraint names listed per reason in a report line; the count is exact.
const NAMES_SHOWN: usize = 6;

/// Counts per reason (with the first constraint names), for one report line.
#[derive(Default)]
struct Tally(BTreeMap<String, (usize, Vec<String>)>);

impl Tally {
    fn add(&mut self, why: impl Into<String>) {
        self.add_named(why, "");
    }
    /// Counts `why` for the constraint `name` (empty: not named).
    fn add_named(&mut self, why: impl Into<String>, name: &str) {
        let e = self.0.entry(why.into()).or_default();
        e.0 += 1;
        if !name.is_empty() && e.1.len() < NAMES_SHOWN && !e.1.iter().any(|n| n == name) {
            e.1.push(name.to_string());
        }
    }
    fn total(&self) -> usize {
        self.0.values().map(|e| e.0).sum()
    }
    fn text(&self) -> String {
        let one = |(why, (n, names)): (&String, &(usize, Vec<String>))| {
            if names.is_empty() {
                format!("{why} ({n})")
            } else {
                format!("{why} ({n}: {}{})", names.join(", "), if *n > names.len() { ", ..." } else { "" })
            }
        };
        self.0.iter().map(one).collect::<Vec<_>>().join("; ")
    }
}

fn issue(category: u32, severity: u32, code: &'static str, message: String) -> Issue {
    Issue { category, severity, code, message }
}

// ------------------------------------------------------------------ export

#[derive(Clone, Copy)]
enum Obj {
    Bone(usize, usize),
    Node(usize),
}

struct Planned {
    name: String,
    type_name: &'static str,
    props: Vec<Node>,
    links: Vec<(Obj, &'static str)>,
}

/// Per-axis rotation range in radians relative to the rest rotation.
type Axes = [Option<(f64, f64)>; 3];

/// What the writer adds for the rig data: rotation-limit properties on
/// bones, Constraint objects, and the issues.
#[derive(Default)]
pub(crate) struct Plan {
    planned: Vec<Planned>,
    limits: HashMap<(usize, usize), (Axes, Node)>,
    pub(crate) issues: Vec<Issue>,
}

struct Ctx<'a> {
    skels: &'a [(String, Vec<BoneInfo>)],
    nodes: &'a [NodeInfo],
}

impl Ctx<'_> {
    fn bone_ok(&self, s: usize, b: usize) -> bool {
        self.skels.get(s).is_some_and(|k| b < k.1.len())
    }
    fn obj(&self, t: Option<&Value>) -> Result<Obj, String> {
        let t = t.ok_or("a constraint without its target")?;
        match t.get("kind").and_then(Value::as_str) {
            Some("bone") => match (index(t.get("skeleton")), index(t.get("bone"))) {
                (Some(s), Some(b)) if self.bone_ok(s, b) => Ok(Obj::Bone(s, b)),
                _ => Err("a target bone that is not in the scene".into()),
            },
            Some("node") => match index(t.get("node")) {
                Some(n) if n < self.nodes.len() => Ok(Obj::Node(n)),
                _ => Err("a target node that is not in the scene".into()),
            },
            Some("point") => Err("a fixed world-point target (FBX constraints follow objects)".into()),
            _ => Err("a malformed target".into()),
        }
    }
    fn opt_obj(&self, t: Option<&Value>) -> Result<Option<Obj>, String> {
        match t {
            None | Some(Value::Null) => Ok(None),
            Some(v) => self.obj(Some(v)).map(Some),
        }
    }
    fn name(&self, o: Obj) -> String {
        fbx_name(match o {
            Obj::Bone(s, b) => &self.skels[s].1[b].name,
            Obj::Node(n) => &self.nodes[n].name,
        })
    }
}

fn limit_axes(k: &Value) -> Option<Axes> {
    let a = k.get("axes")?.as_array()?;
    if a.len() != 3 {
        return None;
    }
    let mut out: Axes = [None; 3];
    for (i, r) in a.iter().enumerate() {
        if r.is_null() {
            continue;
        }
        let (lo, hi) = (num(r.get("min"))?, num(r.get("max"))?);
        out[i] = Some((lo, hi));
    }
    Some(out)
}

type Mapped = (&'static str, Vec<Node>, Vec<(Obj, &'static str)>);

/// One IR constraint as an FBX Constraint object (type, properties without
/// Weight/Active/marker, connections), or why it has none.
fn map_one(cx: &Ctx<'_>, (s, b): (usize, usize), k: &Value, fx: &Value, marker: &mut Map<String, Value>, approx: &mut Tally) -> Result<Mapped, String> {
    let owner = Obj::Bone(s, b);
    let ty = k.get("type").and_then(Value::as_str).unwrap_or("");
    // Per-axis flags kept from an FBX import (`fbx:constraint`.affect.<channel>), else all on.
    let axes_on = |chan: &str, default: bool| -> [bool; 3] {
        let a = fx.get("affect").and_then(|a| a.get(chan)).and_then(Value::as_array).filter(|a| a.len() == 3);
        std::array::from_fn(|i| a.map_or(default, |a| a[i].as_bool().unwrap_or(default)))
    };
    let affect = |prefix: &str, on: [bool; 3]| AXES.iter().enumerate().map(|(i, a)| p_bool(&format!("{prefix}{a}"), on[i])).collect::<Vec<_>>();
    let offset = |key: &str| vec3(fx.get("offset").and_then(|o| o.get(key)));
    let deg = |v: [f64; 3]| v.map(f64::to_degrees);
    match ty {
        "aim" => {
            let target = cx.obj(k.get("target"))?;
            let up = cx.opt_obj(k.get("up_target"))?;
            let mut props = affect("Affect", axes_on("rotation", true));
            if let Some(r) = offset("r") {
                props.push(p_vector("RotationOffset", deg(r)));
            }
            props.push(p_vector("AimVector", vec3(k.get("aim_axis")).unwrap_or([0.0, 1.0, 0.0])));
            props.push(p_vector("UpVector", vec3(k.get("up_axis")).unwrap_or([0.0, 0.0, 1.0])));
            // WorldUpType 0: scene up (+Y, the IR look-at default); 1: towards the up object.
            props.push(p_enum("WorldUpType", if up.is_some() { 1 } else { 0 }));
            let mut links = vec![(owner, "Constrained Object"), (target, "Aim At Object")];
            links.extend(up.map(|u| (u, "World Up Object")));
            Ok(("Aim", props, links))
        }
        "copy_transform" => {
            let source = cx.obj(k.get("source"))?;
            let (l, r, s) = (flag(k, "location", true), flag(k, "rotation", true), flag(k, "scale", false));
            let single = match (l, r, s) {
                (true, false, false) => Some("Position From Positions"),
                (false, true, false) => Some("Rotation From Rotations"),
                (false, false, true) => Some("Scale From Scales"),
                _ => None,
            };
            Ok(match single {
                Some(t) => {
                    let (chan, off) = match t {
                        "Position From Positions" => ("translation", "Translation"),
                        "Rotation From Rotations" => ("rotation", "Rotation"),
                        _ => ("scale", "Scaling"),
                    };
                    let mut props = affect("Affect", axes_on(chan, true));
                    let key = &chan[..1];
                    if let Some(v) = offset(key) {
                        props.push(p_vector(off, if key == "r" { deg(v) } else { v }));
                    }
                    (t, props, vec![(owner, "Constrained Object"), (source, "Source")])
                }
                None => {
                    let mut props = affect("AffectTranslation", axes_on("translation", l));
                    props.extend(affect("AffectRotation", axes_on("rotation", r)));
                    props.extend(affect("AffectScale", axes_on("scale", s)));
                    ("Parent-Child", props, vec![(owner, "Constrained object (Child)"), (source, "Source (Parent)")])
                }
            })
        }
        "child_of" => {
            let spaces = arr(Some(k), "spaces");
            if spaces.is_empty() {
                return Err("child_of without spaces".into());
            }
            let active = index(k.get("active")).filter(|&a| a < spaces.len()).unwrap_or(0);
            // Per-source weights (0-100): kept from an FBX import, else the active space alone.
            let kept: Vec<f64> = arr(Some(fx), "weights").iter().filter_map(Value::as_f64).collect();
            let mut props = affect("AffectTranslation", axes_on("translation", true));
            props.extend(affect("AffectRotation", axes_on("rotation", true)));
            props.extend(affect("AffectScale", axes_on("scale", true)));
            let mut links = vec![(owner, "Constrained object (Child)")];
            let mut seen = HashSet::new();
            for (i, sp) in spaces.iter().enumerate() {
                let source = cx.obj(Some(sp))?;
                let n = cx.name(source);
                if !seen.insert(n.clone()) {
                    return Err("child_of with two spaces of the same name (FBX names the per-source properties after the object)".into());
                }
                let off = arr(Some(k), "offsets").get(i);
                let t = vec3(off.and_then(|o| o.get("t"))).unwrap_or([0.0; 3]);
                let s = vec3(off.and_then(|o| o.get("s"))).unwrap_or([1.0; 3]);
                let q = off
                    .and_then(|o| o.get("r"))
                    .and_then(Value::as_array)
                    .filter(|a| a.len() == 4)
                    .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect::<Vec<_>>());
                let r = q.map_or([0.0; 3], |q| euler_xyz_deg([q[0], q[1], q[2], q[3]]));
                props.push(p_vector(&format!("{n}.Offset T"), t));
                props.push(p_vector(&format!("{n}.Offset R"), r));
                props.push(p_vector(&format!("{n}.Offset S"), s));
                let w = if kept.len() == spaces.len() { kept[i] } else if i == active { 100.0 } else { 0.0 };
                props.push(p_number(&format!("{n}.Weight"), w));
                links.push((source, "Source (Parent)"));
            }
            if spaces.len() > 1 && kept.len() != spaces.len() {
                approx.add("child_of with several spaces written as an FBX Parent-Child with only the active space at weight 100 (FBX blends sources by weight; Bonewrite switches)");
            }
            marker.insert("type".into(), json!("child_of"));
            Ok(("Parent-Child", props, links))
        }
        "two_bone_ik" | "fabrik" => {
            let target = cx.obj(k.get("target"))?;
            let (pole, chain) = if ty == "fabrik" {
                let n = index(k.get("chain_len")).filter(|&n| n >= 2).ok_or("fabrik with a chain shorter than two bones (FBX IK needs a first joint above the owner)")?;
                approx.add("fabrik written as a Single Chain IK over the same bones (FBX has no solver choice; the solver is the reader's)");
                (None, n)
            } else {
                (cx.opt_obj(k.get("pole"))?, 2)
            };
            let bones = &cx.skels[s].1;
            // The first joint: `chain - 1` bones above the owner.
            let mut first = b;
            for _ in 1..chain {
                first = usize::try_from(bones[first].parent_index)
                    .ok()
                    .filter(|&p| p < bones.len())
                    .ok_or_else(|| format!("{ty} on a root bone or a chain that runs past the root (FBX IK needs a first joint above the owner)"))?;
            }
            let parent = first;
            let tail = [0.0, bones[b].length, 0.0];
            let dist = |c: usize| bw_math::length(bw_math::sub(bones[c].rest_local.t, tail));
            let end = (0..bones.len())
                .filter(|&c| bones[c].parent_index == b as i32)
                .min_by(|&x, &y| dist(x).total_cmp(&dist(y)))
                .ok_or_else(|| format!("{ty} on a bone without a child bone (FBX IK needs an end joint at the owner's tail)"))?;
            if dist(end) > 1e-6 + 1e-4 * bones[b].length.abs() {
                approx.add("IK whose owner's nearest child bone is not at its tail (FBX IK reaches the effector with that child's head)");
            }
            let mut links = vec![(Obj::Bone(s, parent), "First Joint"), (Obj::Bone(s, end), "End Joint"), (target, "Effector")];
            links.extend(pole.map(|p| (p, "Pole Vector Object")));
            Ok(("Single Chain IK", Vec::new(), links))
        }
        "" => Err("a malformed constraint kind".into()),
        other => Err(format!("{other} (FBX has no constraint type for it)")),
    }
}

/// Plans the rig data of an export. `rig`: the scene's rig data JSON (None
/// on a v1/v2 host, where the host reports what the exporter never sees).
pub(crate) fn plan(rig: Option<&Value>, skels: &[(String, Vec<BoneInfo>)], nodes: &[NodeInfo]) -> Plan {
    let mut plan = Plan::default();
    let Some(rig) = rig else { return plan };
    let cx = Ctx { skels, nodes };
    let (mut dropped, mut approx) = (Tally::default(), Tally::default());

    // Joint limits: one range for the bone, written on all three axes.
    let mut bone_limits = 0usize;
    for b in arr(Some(rig), "bones") {
        let Some(l) = b.get("limits").filter(|l| !l.is_null()) else { continue };
        let (Some(s), Some(i), Some(lo), Some(hi)) = (index(b.get("skeleton")), index(b.get("bone")), num(l.get("lower")), num(l.get("upper"))) else {
            continue;
        };
        if cx.bone_ok(s, i) && lo <= hi {
            plan.limits.insert((s, i), ([Some((lo, hi)); 3], p_user_string(LIMITS_MARKER, &json!({ "lower": lo, "upper": hi }).to_string())));
            bone_limits += 1;
        }
    }

    let r = rig.get("rig");
    let (mut written, mut limit_written) = (0usize, 0usize);
    for (order, c) in arr(r, "constraints").iter().enumerate() {
        let k = c.get("kind").unwrap_or(&Value::Null);
        let name = c.get("name").and_then(Value::as_str).unwrap_or("").to_string();
        let id = c.get("id").and_then(Value::as_u64).unwrap_or(order as u64);
        let enabled = flag(c, "enabled", true);
        let influence = num(c.get("influence")).unwrap_or(1.0).clamp(0.0, 1.0);
        let Some((s, b)) = c.get("owner").and_then(|o| Some((index(o.get("skeleton"))?, index(o.get("bone"))?))).filter(|&(s, b)| cx.bone_ok(s, b)) else {
            dropped.add("an owner bone that is not in the scene");
            continue;
        };
        let mut marker = Map::new();
        marker.insert("id".into(), json!(id));
        marker.insert("order".into(), json!(order));
        if non_empty(c.get("properties")) {
            marker.insert("properties".into(), c["properties"].clone());
        }

        if k.get("type").and_then(Value::as_str) == Some("limit_rotation") {
            if plan.limits.contains_key(&(s, b)) {
                dropped.add("limit_rotation on a bone that already has rotation limits (FBX has one set per bone)");
                continue;
            }
            let Some(axes) = limit_axes(k) else {
                dropped.add("a malformed limit_rotation");
                continue;
            };
            if !enabled || influence < 1.0 {
                approx.add("disabled or partial-influence limit_rotation written as always-on FBX rotation limits");
            }
            marker.insert("name".into(), json!(name));
            marker.insert("enabled".into(), json!(enabled));
            marker.insert("influence".into(), json!(influence));
            marker.insert("axes".into(), k["axes"].clone());
            plan.limits.insert((s, b), (axes, p_user_string(LIMIT_CONSTRAINT_MARKER, &Value::Object(marker).to_string())));
            limit_written += 1;
            continue;
        }

        let fx = c.get("properties").and_then(|p| p.get(FBX_KEY)).unwrap_or(&Value::Null);
        match map_one(&cx, (s, b), k, fx, &mut marker, &mut approx) {
            Ok((type_name, mut props, links)) => {
                if fx.get("lock").and_then(Value::as_bool).unwrap_or(false) {
                    props.push(p_bool("Lock", true));
                }
                marker.insert("influence".into(), json!(influence));
                marker.insert("kind".into(), k.clone());
                props.splice(0..0, [p_number("Weight", influence * 100.0), p_bool("Active", enabled)]);
                props.push(p_user_string(CONSTRAINT_MARKER, &Value::Object(marker).to_string()));
                plan.planned.push(Planned { name, type_name, props, links });
                written += 1;
            }
            Err(why) => dropped.add(why),
        }
    }

    if written + limit_written > 0 {
        plan.issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "FBX_CONSTRAINTS_WRITTEN",
            format!(
                "{written} constraint(s) written as FBX Constraint objects (Aim, Position/Rotation/Scale From, Parent-Child, Single Chain IK) and {limit_written} limit_rotation constraint(s) as bone rotation limits; Bonewrite's id, order and properties are in the user properties '{CONSTRAINT_MARKER}' / '{LIMIT_CONSTRAINT_MARKER}'"
            ),
        ));
    }
    if approx.total() > 0 {
        plan.issues.push(issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "FBX_CONSTRAINT_APPROXIMATED",
            format!("{} constraint(s) written approximately: {}", approx.total(), approx.text()),
        ));
    }
    if dropped.total() > 0 {
        plan.issues.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "FBX_CONSTRAINT_DROPPED",
            format!(
                "{} constraint(s) not written: {} (keep the native project, or export glTF, which keeps every constraint in its extras)",
                dropped.total(),
                dropped.text()
            ),
        ));
    }
    if bone_limits > 0 {
        plan.issues.push(issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "FBX_BONE_LIMITS_APPROXIMATED",
            format!("{bone_limits} bone joint limit(s) written as RotationMin/RotationMax on all three Euler axes around the rest rotation (FBX tools clamp each axis; the IR range is one angle)"),
        ));
    }
    plan.issues.extend(rig_drops(rig));
    plan
}

impl Plan {
    /// Rotation-limit properties for bone `b` of skeleton `s`, whose written
    /// `Lcl Rotation` is `rest_deg` (XYZ Euler degrees).
    pub(crate) fn limit_props(&self, s: usize, b: usize, rest_deg: [f64; 3]) -> Vec<Node> {
        let Some((axes, marker)) = self.limits.get(&(s, b)) else { return Vec::new() };
        let (mut min, mut max) = (rest_deg, rest_deg);
        for (i, a) in axes.iter().enumerate() {
            if let Some((lo, hi)) = a {
                min[i] += lo.to_degrees();
                max[i] += hi.to_degrees();
            }
        }
        let mut v = vec![p_bool("RotationActive", true), p_vector("RotationMin", min), p_vector("RotationMax", max)];
        for (i, a) in AXES.iter().enumerate() {
            v.push(p_bool(&format!("RotationMin{a}"), axes[i].is_some()));
        }
        for (i, a) in AXES.iter().enumerate() {
            v.push(p_bool(&format!("RotationMax{a}"), axes[i].is_some()));
        }
        v.push(marker.clone());
        v
    }

    /// The Constraint objects and their connections; ids from `next_id`.
    pub(crate) fn emit(
        &self,
        next_id: &mut dyn FnMut() -> i64,
        objects: &mut Vec<Node>,
        conns: &mut Vec<(i64, i64, Option<&'static str>)>,
        bone_ids: &[Vec<i64>],
        node_ids: &[i64],
    ) {
        for c in &self.planned {
            let id = next_id();
            objects.push(
                Node::new("Constraint")
                    .p(id)
                    .p(obj_name(&c.name, "Constraint"))
                    .p("Constraint")
                    .c(Node::new("Type").p(c.type_name))
                    .c(Node::new("MultiLayer").p(0i32))
                    .c(props70(c.props.clone())),
            );
            for &(o, prop) in &c.links {
                let src = match o {
                    Obj::Bone(s, b) => bone_ids[s][b],
                    Obj::Node(n) => node_ids[n],
                };
                conns.push((src, id, Some(prop)));
            }
        }
    }
}

/// What an FBX export cannot write of the rest of the rig data. A v3
/// exporter reports this itself (ADR-0053); the codes match the host's
/// `report_unexposed_for`.
fn rig_drops(rig: &Value) -> Vec<Issue> {
    let bones = arr(Some(rig), "bones");
    let r = rig.get("rig");
    let count = |f: &dyn Fn(&Value) -> bool| bones.iter().filter(|b| f(b)).count();
    let some = |b: &Value, k: &str| b.get(k).is_some_and(|v| !v.is_null());
    let numd = |v: Option<&Value>, d: f64| v.and_then(Value::as_f64).unwrap_or(d);
    let display_default = |b: &Value| match b.get("display") {
        None | Some(Value::Null) => true,
        Some(d) => {
            d.get("shape").and_then(Value::as_str).unwrap_or("octahedral") == "octahedral"
                && d.get("color").is_none_or(Value::is_null)
                && numd(d.get("size"), 1.0) == 1.0
                && !d.get("hidden").and_then(Value::as_bool).unwrap_or(false)
                && !non_empty(d.get("collections"))
                && !non_empty(d.get("custom"))
        }
    };
    let symmetry = r.and_then(|r| r.get("symmetry")).is_some_and(|s| {
        let n: Vec<f64> = arr(Some(s), "normal").iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect();
        let normal = s.get("normal").is_none() || n == [1.0, 0.0, 0.0];
        !(normal && numd(s.get("offset"), 0.0) == 0.0 && numd(s.get("tolerance"), 1e-3) == 1e-3 && !s.get("linked").and_then(Value::as_bool).unwrap_or(false))
    });
    let items: [(&'static str, usize, &str); 12] = [
        ("EXPORT_OPAQUE_CONSTRAINTS_DROPPED", arr(r, "opaque_constraints").len(), "opaque constraint record(s)"),
        ("EXPORT_ATTRIBUTES_DROPPED", arr(r, "attributes").len(), "rig attribute(s)"),
        (
            "EXPORT_EXPRESSIONS_DROPPED",
            arr(r, "expressions").len(),
            "expression(s) (blend-shape and bone-pose sets; keep the native project or bake them in the target tool)",
        ),
        ("EXPORT_BONE_ENVELOPES_DROPPED", count(&|b| some(b, "envelope")), "bone envelope(s)"),
        ("EXPORT_RIGID_ATTACHMENTS_DROPPED", arr(r, "rigid").len(), "rigid attachment(s)"),
        ("EXPORT_SYMMETRY_DROPPED", usize::from(symmetry), "custom symmetry setting"),
        ("EXPORT_SELECTION_SETS_DROPPED", arr(r, "selection_sets").len(), "selection set(s)"),
        ("EXPORT_BONE_SIDE_DROPPED", count(&|b| b.get("side").and_then(Value::as_str).is_some_and(|s| s != "none")), "bone side label(s)"),
        (
            "EXPORT_BONE_TAGS_DROPPED",
            count(&|b| non_empty(b.get("semantic_tags")) || non_empty(b.get("standard_map"))),
            "bone(s) with semantic tags or standard mappings",
        ),
        ("EXPORT_BONE_PARTNERS_DROPPED", count(&|b| some(b, "symmetry_partner")), "bone symmetry partner link(s)"),
        ("EXPORT_BONE_DISPLAY_DROPPED", count(&|b| !display_default(b)), "bone display setting(s) (control shapes, colours, collections)"),
        ("EXPORT_BONE_PROPERTIES_DROPPED", count(&|b| non_empty(b.get("extensions"))), "bone(s) with plugin properties"),
    ];
    items
        .into_iter()
        .filter(|(_, n, _)| *n > 0)
        .map(|(code, n, what)| issue(RIG_CAT_DROPPED, RIG_SEV_HIGH, code, format!("{n} {what}: the FBX exporter has no place for them")))
        .collect()
}

// ------------------------------------------------------------------ import

/// Where an FBX node ended up in the IR (ABI terms).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ref {
    Bone(i32, u32),
    Node(i32),
}

impl Ref {
    fn target(self) -> Value {
        match self {
            Ref::Bone(s, b) => json!({ "kind": "bone", "skeleton": s, "bone": b }),
            Ref::Node(n) => json!({ "kind": "node", "node": n }),
        }
    }
}

/// The imported scene, as the constraint import needs it.
pub(crate) struct Scope<'a> {
    /// ufbx node element id → IR reference (a bone wins over its node).
    pub(crate) refs: HashMap<u32, Ref>,
    /// Skeleton handle → (bone nodes in bone order, parent bone index of each).
    pub(crate) skeletons: BTreeMap<i32, (Vec<&'a ufbx::Node>, Vec<Option<u32>>)>,
    /// Metres per file unit: lengths in constraint properties (offsets, pole
    /// vectors) are raw file numbers, ufbx converts nodes only.
    pub(crate) unit: f64,
    /// The file's up axis is +Y, so vectors in constraint properties are
    /// already in canonical axes (other files: those numbers are not imported).
    pub(crate) y_up: bool,
}

/// Rig data for `set_rig_json` and the report lines.
#[derive(Default)]
pub(crate) struct Imported {
    /// IR constraints (ABI references, ids assigned).
    pub(crate) constraints: Vec<Value>,
    /// Bone records carrying joint limits.
    pub(crate) bones: Vec<Value>,
    pub(crate) notes: Vec<(&'static str, u32, u32, String)>,
}

impl Imported {
    /// The `bonewrite.rig/1` document, or None when there is nothing to set.
    pub(crate) fn document(&self) -> Option<Value> {
        if self.constraints.is_empty() && self.bones.is_empty() {
            return None;
        }
        let mut d = json!({ "schema": "bonewrite.rig/1" });
        if !self.bones.is_empty() {
            d["bones"] = json!(self.bones);
        }
        if !self.constraints.is_empty() {
            d["rig"] = json!({ "constraints": self.constraints });
        }
        Some(d)
    }
}

/// Replaces every number of `v` that is within [`SNAP_TOL`] of the number
/// at the same place in `exact` (the copy Bonewrite stored) by that number.
fn snap(v: &mut Value, exact: &Value) {
    match (v, exact) {
        (Value::Number(a), Value::Number(b)) => {
            if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64())
                && (x - y).abs() <= SNAP_TOL * (1.0 + y.abs())
                && let Some(n) = serde_json::Number::from_f64(y).filter(|_| !b.is_u64() && !b.is_i64())
            {
                *a = n;
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a.iter_mut().zip(b).for_each(|(x, y)| snap(x, y)),
        (Value::Object(a), Value::Object(b)) => {
            for (k, x) in a.iter_mut() {
                if let Some(y) = b.get(k) {
                    snap(x, y);
                }
            }
        }
        _ => {}
    }
}

fn marker_of(e: &ufbx::Element, name: &str) -> Option<Map<String, Value>> {
    let p = ufbx::find_prop(&e.props, name)?;
    match serde_json::from_str(&p.value_str) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

fn v3(v: ufbx::Vec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

type Got = Result<((i32, u32), Value), String>;

struct Entry {
    order: Option<u64>,
    id: Option<u32>,
    value: Map<String, Value>,
}

fn entry(name: String, owner: (i32, u32), enabled: bool, influence: f64, kind: Value, marker: Option<&Map<String, Value>>) -> Entry {
    let mut value = Map::new();
    value.insert("name".into(), json!(name));
    value.insert("owner".into(), json!({ "skeleton": owner.0, "bone": owner.1 }));
    value.insert("enabled".into(), json!(enabled));
    value.insert("influence".into(), json!(influence.clamp(0.0, 1.0)));
    value.insert("kind".into(), kind);
    if let Some(m) = marker {
        if let Some(i) = m.get("influence") {
            snap(&mut value["influence"], i);
        }
        if let Some(k) = m.get("kind") {
            snap(&mut value["kind"], k);
        }
        if let Some(p) = m.get("properties").filter(|p| p.is_object()) {
            value.insert("properties".into(), p.clone());
        }
    }
    Entry {
        order: marker.and_then(|m| m.get("order")).and_then(Value::as_u64),
        id: marker.and_then(|m| m.get("id")).and_then(Value::as_u64).and_then(|i| u32::try_from(i).ok()),
        value,
    }
}

/// Reads the scene's constraints and bone rotation limits.
pub(crate) fn import(sc: &ufbx::Scene, scope: &Scope<'_>) -> Imported {
    let mut out = Imported::default();
    let (mut unsupported, mut approx) = (Tally::default(), Tally::default());
    let look = |n: &ufbx::Node| scope.refs.get(&n.element.element_id).copied();
    let bone = |n: Option<&ufbx::Node>| match n.and_then(look) {
        Some(Ref::Bone(s, b)) => Some((s, b)),
        _ => None,
    };
    let mut entries: Vec<Entry> = Vec::new();

    for c in sc.constraints.iter() {
        let e = &c.element;
        let name = if e.name.is_empty() { format!("constraint_{}", e.typed_id) } else { e.name.to_string() };
        let marker = marker_of(e, CONSTRAINT_MARKER);
        let ty = c.type_;
        let is_ik = ty == ufbx::ConstraintType::SingleChainIk;
        // The strongest target (the first of equals); IK targets are poles.
        let mut strongest: Option<&ufbx::ConstraintTarget> = None;
        for t in c.targets.iter() {
            if strongest.is_none_or(|s| t.weight > s.weight) {
                strongest = Some(t);
            }
        }
        // Targets with weight: a parent-child constraint whose weights switch
        // between its sources keeps them all (child_of); any other blend of
        // several sources has no IR kind and keeps its strongest source.
        let blended = !is_ik && c.targets.iter().filter(|t| t.weight > 0.0).count() > 1;
        if blended && ty != ufbx::ConstraintType::Parent {
            approx.add_named(format!("{} blending several weighted sources imported with its strongest source", c.type_name), &name);
        }
        let weight = if is_ik { c.weight } else { c.weight * strongest.map_or(1.0, |t| t.weight) };
        let source = strongest.and_then(|t| look(&t.node));
        let owner = bone(c.node.as_deref());
        let all = |a: [bool; 3]| a.iter().all(|&x| x);
        let any = |a: [bool; 3]| a.iter().any(|&x| x);
        // What the IR kind cannot hold, as numbers only (`fbx:constraint`).
        let mut carry = Map::new();
        let prop = |n: &str| ufbx::find_prop(&e.props, n).filter(|p| !(p.flags & ufbx::PropFlags::NOT_FOUND).any());
        let vec_prop = |n: &str| prop(n).map(|p| [p.value_vec4.x, p.value_vec4.y, p.value_vec4.z]);
        if prop("Lock").is_some_and(|p| p.value_int != 0) {
            carry.insert("lock".into(), json!(true));
        }
        // Per-axis flags of one channel, only when some but not all axes are on.
        let mut partial = Map::new();
        // An offset in the constraint's own properties; None when identity.
        let offset_of = |what: &str, id: [f64; 3]| -> Option<[f64; 3]> { vec_prop(what).filter(|v| *v != id) };
        let mut unconverted = false;
        let kind: Got = match ty {
            ufbx::ConstraintType::Aim => (|| -> Got {
                let owner = owner.ok_or("an aim constraint on an object that is not a bone")?;
                let target = source.ok_or("an aim constraint whose target object is not imported")?;
                let up_node = c.aim_up_node.as_deref().and_then(look);
                // World-up modes (FbxConstraintAim::EWorldUp): 0 scene up, 1 object up,
                // 2 object rotation up, 3 vector, 4 none.
                let up = match c.aim_up_type {
                    ufbx::ConstraintAimUpType::Scene => None,
                    ufbx::ConstraintAimUpType::ToNode => {
                        if up_node.is_none() {
                            approx.add_named("aim world-up object not imported; scene up used", &name);
                        }
                        up_node
                    }
                    ufbx::ConstraintAimUpType::AlignNode => {
                        approx.add_named("aim 'object rotation up' imported as up towards the object (its rotation is not used)", &name);
                        up_node
                    }
                    ufbx::ConstraintAimUpType::Vector => {
                        approx.add_named("aim world-up vector imported as scene up (the vector is not read)", &name);
                        None
                    }
                    ufbx::ConstraintAimUpType::None => {
                        approx.add_named("aim without a world-up reference imported as scene up", &name);
                        None
                    }
                };
                if !all(c.constrain_rotation) {
                    partial.insert("rotation".into(), json!(c.constrain_rotation));
                    approx.add_named("aim affecting only some axes imported as a full aim (the axes are kept for FBX export)", &name);
                }
                if let Some(v) = offset_of("RotationOffset", [0.0; 3]) {
                    carry.insert("offset".into(), json!({ "r": v.map(f64::to_radians) }));
                    approx.add_named("aim rotation offset kept for FBX export only (the IR aim has none)", &name);
                }
                Ok((
                    owner,
                    json!({ "type": "aim", "target": target.target(), "aim_axis": v3(c.aim_vector), "up_axis": v3(c.aim_up_vector), "up_target": up.map(Ref::target) }),
                ))
            })(),
            ufbx::ConstraintType::Position | ufbx::ConstraintType::Rotation | ufbx::ConstraintType::Scale => (|| -> Got {
                let owner = owner.ok_or("a position/rotation/scale constraint on an object that is not a bone")?;
                let source = source.ok_or("a position/rotation/scale constraint whose source object is not imported")?;
                let (axes, l, r, s, chan, off, id) = match ty {
                    ufbx::ConstraintType::Position => (c.constrain_translation, true, false, false, "translation", "Translation", [0.0; 3]),
                    ufbx::ConstraintType::Rotation => (c.constrain_rotation, false, true, false, "rotation", "Rotation", [0.0; 3]),
                    _ => (c.constrain_scale, false, false, true, "scale", "Scaling", [1.0; 3]),
                };
                if !all(axes) {
                    partial.insert(chan.into(), json!(axes));
                    approx.add_named("constraint affecting only some axes imported as affecting all three (the axes are kept for FBX export)", &name);
                }
                if let Some(v) = offset_of(off, id) {
                    // Offsets are in the constrained object's frame: lengths in file units, angles in degrees.
                    let key = match chan {
                        "translation" => ("t", v.map(|x| x * scope.unit)),
                        "rotation" => ("r", v.map(f64::to_radians)),
                        _ => ("s", v),
                    };
                    if scope.y_up || chan == "scale" {
                        carry.insert("offset".into(), json!({ key.0: key.1 }));
                        approx.add_named("constraint offset kept for FBX export only (copy_transform has none)", &name);
                    } else {
                        unconverted = true;
                        approx.add_named("constraint offset not imported (the file's up axis is not +Y)", &name);
                    }
                }
                Ok((owner, json!({ "type": "copy_transform", "source": source.target(), "location": l, "rotation": r, "scale": s })))
            })(),
            ufbx::ConstraintType::Parent => {
                (|| -> Got {
                    let owner = owner.ok_or("a parent-child constraint on an object that is not a bone")?;
                    let source = source.ok_or("a parent-child constraint whose parent object is not imported")?;
                    // Every source that is imported, in file order. The strongest is active:
                    // weights that switch between sources are a parent switch (child_of).
                    let mut spaces: Vec<(Ref, &ufbx::Transform, f64)> = Vec::new();
                    for t in c.targets.iter() {
                        match look(&t.node) {
                            Some(r) => spaces.push((r, &t.transform, t.weight)),
                            None => approx.add_named("parent-child source that is not imported dropped", &name),
                        }
                    }
                    let active = spaces.iter().enumerate().fold(None::<usize>, |best, (i, s)| if best.is_none_or(|b| s.2 > spaces[b].2) { Some(i) } else { best });
                    let active = active.filter(|&i| spaces[i].0 == source).ok_or("a parent-child constraint whose strongest parent is not imported")?;
                    let identity = |t: &ufbx::Transform| v3(t.translation) == [0.0; 3] && v3(t.scale) == [1.0; 3] && [t.rotation.x, t.rotation.y, t.rotation.z] == [0.0; 3];
                    let child_of =
                        spaces.len() > 1 || marker.as_ref().is_some_and(|m| m.get("type").and_then(Value::as_str) == Some("child_of")) || !spaces.iter().all(|s| identity(s.1));
                    let (ct, cr, cs) = (c.constrain_translation, c.constrain_rotation, c.constrain_scale);
                    for (chan, a) in [("translation", ct), ("rotation", cr), ("scale", cs)] {
                        if any(a) && !all(a) {
                            partial.insert(chan.into(), json!(a));
                        }
                    }
                    if child_of {
                        if !(all(ct) && all(cr) && all(cs)) {
                            approx.add_named("parent-child constraint with an offset or several sources and not affecting every channel imported as child_of (which follows the full transform)", &name);
                        }
                        let mut offsets = Vec::new();
                        for (_, t, _) in &spaces {
                            if !scope.y_up && !identity(t) {
                                unconverted = true;
                                approx.add_named("parent-child offset not imported (the file's up axis is not +Y)", &name);
                                offsets.push(json!({ "t": [0.0, 0.0, 0.0], "r": [0.0, 0.0, 0.0, 1.0], "s": [1.0, 1.0, 1.0] }));
                                continue;
                            }
                            let mut q = [t.rotation.x, t.rotation.y, t.rotation.z, t.rotation.w];
                            if q[3] < 0.0 {
                                q = q.map(|x| -x);
                            }
                            offsets.push(json!({ "t": v3(t.translation).map(|x| x * scope.unit), "r": q, "s": v3(t.scale) }));
                        }
                        if blended {
                            carry.insert("weights".into(), json!(spaces.iter().map(|s| s.2).collect::<Vec<_>>()));
                        }
                        let spaces_json: Vec<Value> = spaces.iter().map(|s| s.0.target()).collect();
                        Ok((owner, json!({ "type": "child_of", "spaces": spaces_json, "offsets": offsets, "active": active })))
                    } else {
                        if !partial.is_empty() {
                            approx.add_named("parent-child constraint affecting only some axes of a channel imported as affecting all three (the axes are kept for FBX export)", &name);
                        }
                        Ok((owner, json!({ "type": "copy_transform", "source": source.target(), "location": any(ct), "rotation": any(cr), "scale": any(cs) })))
                    }
                })()
            }
            ufbx::ConstraintType::SingleChainIk => (|| -> Got {
                let (s, first) = bone(c.node.as_deref()).ok_or("an IK constraint whose first joint is not a bone")?;
                let (s2, end) = bone(c.ik_end_node.as_deref()).ok_or("an IK constraint whose end joint is not a bone")?;
                let effector = c.ik_effector.as_deref().and_then(look).ok_or("an IK constraint whose effector is not imported")?;
                let parents = &scope.skeletons.get(&s).ok_or("an IK constraint on an unknown skeleton")?.1;
                let owner = parents
                    .get(end as usize)
                    .copied()
                    .flatten()
                    .filter(|_| s == s2)
                    .ok_or("an IK constraint whose end joint has no parent bone in the first joint's skeleton")?;
                // Bones from the owner up to the first joint.
                let (mut len, mut at) = (1u32, owner);
                while at != first {
                    at = parents.get(at as usize).copied().flatten().ok_or("an IK constraint whose first joint is not above its end joint")?;
                    len += 1;
                }
                if len < 2 {
                    return Err("an IK constraint whose first joint is its end joint's parent (a one-bone chain)".into());
                }
                let pole = c.targets.first().and_then(|t| look(&t.node)).map(Ref::target);
                if c.targets.len() > usize::from(pole.is_some()) {
                    approx.add_named("IK pole objects that are not imported, or more than one, dropped", &name);
                }
                if pole.is_none() && prop("PoleVectorType").is_some_and(|p| p.value_int == 0) {
                    approx.add_named("IK pole given as a vector (PoleVector) not imported", &name);
                }
                let kind = if len == 2 {
                    json!({ "type": "two_bone_ik", "target": effector.target(), "pole": pole })
                } else {
                    if pole.is_some() {
                        approx.add_named("IK chain that is not two bones long imported as FABRIK over the same bones (the pole is dropped)", &name);
                    } else {
                        approx.add_named("IK chain that is not two bones long imported as FABRIK over the same bones", &name);
                    }
                    json!({ "type": "fabrik", "target": effector.target(), "chain_len": len })
                };
                Ok(((s, owner), kind))
            })(),
            _ => Err(format!("the constraint type '{}'", &*c.type_name)),
        };
        match kind {
            Ok((owner, kind)) => {
                if !partial.is_empty() {
                    carry.insert("affect".into(), Value::Object(partial));
                }
                let mut en = entry(name, owner, c.active, weight, kind, marker.as_ref());
                if !carry.is_empty() && !unconverted {
                    let props = en.value.entry("properties").or_insert_with(|| json!({}));
                    if let Some(p) = props.as_object_mut() {
                        p.entry(FBX_KEY).or_insert(Value::Object(carry));
                    }
                }
                entries.push(en);
            }
            Err(why) => unsupported.add(why),
        }
    }

    // Rotation limits.
    let (mut limit_constraints, mut foreign) = (0usize, 0usize);
    let mut inactive = 0usize;
    for (&h, (nodes, _)) in &scope.skeletons {
        for (b, n) in nodes.iter().enumerate() {
            let e = &n.element;
            let int = |name: &str| ufbx::find_prop(&e.props, name).map(|p| p.value_int);
            let vec_of = |name: &str| ufbx::find_prop(&e.props, name).map_or([0.0; 3], |p| [p.value_vec4.x, p.value_vec4.y, p.value_vec4.z]);
            let on = |pre: &str| AXES.map(|a| int(&format!("{pre}{a}")).unwrap_or(0) != 0);
            let (min_on, max_on) = (on("RotationMin"), on("RotationMax"));
            let lc = marker_of(e, LIMIT_CONSTRAINT_MARKER);
            if !min_on.iter().chain(&max_on).any(|&x| x) && lc.is_none() {
                continue;
            }
            if int("RotationActive").unwrap_or(1) == 0 {
                inactive += 1;
                continue;
            }
            let rest = v3(n.euler_rotation);
            let (lo, hi) = (vec_of("RotationMin"), vec_of("RotationMax"));
            let mut axes: Vec<Value> = Vec::with_capacity(3);
            for i in 0..3 {
                if !(min_on[i] || max_on[i]) {
                    axes.push(Value::Null);
                    continue;
                }
                if min_on[i] != max_on[i] {
                    approx.add("one-sided rotation limit imported with the open side at ±180°");
                }
                let a = if min_on[i] { (lo[i] - rest[i]).to_radians() } else { -PI };
                let z = if max_on[i] { (hi[i] - rest[i]).to_radians() } else { PI };
                if a > z {
                    approx.add("rotation limit with min above max not imported for that axis");
                    axes.push(Value::Null);
                } else {
                    axes.push(json!({ "min": a, "max": z }));
                }
            }
            let bone_name = if e.name.is_empty() { format!("bone_{b}") } else { e.name.to_string() };
            let mut limits_value = None;
            if lc.is_none()
                && let Some(m) = marker_of(e, LIMITS_MARKER)
                && axes.iter().all(|a| !a.is_null())
                && axes.windows(2).all(|w| {
                    (w[0]["min"].as_f64().unwrap_or(0.0) - w[1]["min"].as_f64().unwrap_or(0.0)).abs() <= SNAP_TOL
                        && (w[0]["max"].as_f64().unwrap_or(0.0) - w[1]["max"].as_f64().unwrap_or(0.0)).abs() <= SNAP_TOL
                })
            {
                let mut l = json!({ "lower": axes[0]["min"], "upper": axes[0]["max"] });
                snap(&mut l, &Value::Object(m));
                limits_value = Some(l);
            }
            match limits_value {
                Some(l) => out.bones.push(json!({ "skeleton": h, "bone": b, "limits": l })),
                None => {
                    let mut kind = json!({ "type": "limit_rotation", "axes": axes });
                    let m = lc.as_ref();
                    if let Some(x) = m.and_then(|m| m.get("axes")) {
                        snap(&mut kind["axes"], x);
                    }
                    let name = m.and_then(|m| m.get("name")).and_then(Value::as_str).map_or_else(|| format!("{bone_name}_rotation_limits"), str::to_string);
                    let enabled = m.and_then(|m| m.get("enabled")).and_then(Value::as_bool).unwrap_or(true);
                    let influence = m.and_then(|m| m.get("influence")).and_then(Value::as_f64).unwrap_or(1.0);
                    let mut en = entry(name, (h, b as u32), enabled, influence, kind, None);
                    if let Some(m) = m {
                        en.order = m.get("order").and_then(Value::as_u64);
                        en.id = m.get("id").and_then(Value::as_u64).and_then(|i| u32::try_from(i).ok());
                        if let Some(p) = m.get("properties").filter(|p| p.is_object()) {
                            en.value.insert("properties".into(), p.clone());
                        }
                        limit_constraints += 1;
                    } else {
                        foreign += 1;
                    }
                    entries.push(en);
                }
            }
        }
    }

    // List order and ids: Bonewrite's own when every entry has them.
    if entries.iter().all(|e| e.order.is_some()) {
        entries.sort_by_key(|e| e.order);
    }
    let ids: Vec<u32> = entries.iter().filter_map(|e| e.id).collect();
    let unique = ids.len() == entries.len() && ids.iter().collect::<HashSet<_>>().len() == ids.len();
    for (i, mut e) in entries.into_iter().enumerate() {
        e.value.insert("id".into(), json!(if unique { e.id.unwrap_or(0) } else { i as u32 }));
        out.constraints.push(Value::Object(e.value));
    }

    let n = out.constraints.len() - limit_constraints - foreign;
    if n + limit_constraints > 0 {
        out.notes.push((
            "FBX_CONSTRAINTS_IMPORTED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            format!("{n} FBX constraint(s) and {limit_constraints} Bonewrite limit_rotation constraint(s) imported"),
        ));
    }
    if foreign > 0 {
        out.notes.push((
            "FBX_ROTATION_LIMITS_IMPORTED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            format!("{foreign} bone(s) with FBX rotation limits imported as limit_rotation constraints (relative to the rest rotation)"),
        ));
    }
    if approx.total() > 0 {
        out.notes.push((
            "FBX_CONSTRAINT_APPROXIMATED",
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            format!("{} constraint detail(s) approximated: {}", approx.total(), approx.text()),
        ));
    }
    if unsupported.total() > 0 {
        out.notes.push((
            "FBX_CONSTRAINT_UNSUPPORTED",
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            format!("{} constraint(s) not imported: {}", unsupported.total(), unsupported.text()),
        ));
    }
    if inactive > 0 {
        out.notes.push((
            "FBX_ROTATION_LIMITS_INACTIVE",
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            format!("{inactive} bone(s) have rotation limits switched off (RotationActive 0); not imported"),
        ));
    }
    out
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn snap_takes_close_numbers_from_the_copy_only() {
        let mut v = json!({ "a": 0.30000000000000004, "b": [1.0, 2.5], "c": 3, "d": 0.5 });
        snap(&mut v, &json!({ "a": 0.3, "b": [1.0, 2.0], "c": 4, "d": 0.5000000001 }));
        assert_eq!(v, json!({ "a": 0.3, "b": [1.0, 2.5], "c": 3, "d": 0.5000000001 }));
        // Integers (references) never snap.
        let mut v = json!({ "bone": 2 });
        snap(&mut v, &json!({ "bone": 2 }));
        assert_eq!(v, json!({ "bone": 2 }));
    }

    #[test]
    fn tally_text_is_sorted_with_counts() {
        let mut t = Tally::default();
        t.add("b");
        t.add("a");
        t.add("b");
        assert_eq!((t.total(), t.text()), (3, "a (1); b (2)".to_string()));
    }
}
