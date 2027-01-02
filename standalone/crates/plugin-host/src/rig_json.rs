//! Rig data JSON channel of plugin ABI v3 (ADR-0053, docs/RIG_DATA_JSON.md).
//!
//! The IR addresses skeletons, meshes and nodes by stable id and bones by
//! (skeleton id, bone id). The C ABI addresses them by handle (array
//! index) and bones by (skeleton handle, bone index), so every reference is
//! converted here, in both directions. Morph targets are referenced by
//! (mesh handle, morph index) instead of the IR's shape name.
//!
//! Output is deterministic: the same scene always gives the same text.

use std::collections::BTreeMap;

use bw_core::FidelityReport;
use bw_ir::*;
use bw_plugin_abi::{RIG_DATA_SCHEMA, RIG_ERR_INVALID, RIG_ERR_UNSUPPORTED, RIG_OK};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Most unresolved references named in one export report entry.
const MAX_LISTED: usize = 10;

// ---------------------------------------------------------------- references

/// One direction of the id <-> ABI conversion. `None` = the reference does
/// not exist on the other side.
trait Dir {
    fn bone(&self, skeleton: u32, bone: u32) -> Option<(u32, u32)>;
    fn node(&self, node: u32) -> Option<u32>;
    fn mesh(&self, mesh: u32) -> Option<u32>;
}

/// IR ids -> ABI handles / indices.
struct ToAbi<'a>(&'a IrScene);
/// ABI handles / indices -> IR ids.
struct FromAbi<'a>(&'a IrScene);

impl Dir for ToAbi<'_> {
    fn bone(&self, skeleton: u32, bone: u32) -> Option<(u32, u32)> {
        let si = self.0.skeletons.iter().position(|s| s.id == skeleton)?;
        let bi = self.0.skeletons[si].index_of(bone)?;
        Some((si as u32, bi as u32))
    }
    fn node(&self, node: u32) -> Option<u32> {
        self.0.nodes.iter().position(|n| n.id == node).map(|i| i as u32)
    }
    fn mesh(&self, mesh: u32) -> Option<u32> {
        self.0.meshes.iter().position(|m| m.id == mesh).map(|i| i as u32)
    }
}

impl Dir for FromAbi<'_> {
    fn bone(&self, skeleton: u32, bone: u32) -> Option<(u32, u32)> {
        let sk = self.0.skeletons.get(skeleton as usize)?;
        Some((sk.id, sk.bones.get(bone as usize)?.id))
    }
    fn node(&self, node: u32) -> Option<u32> {
        self.0.nodes.get(node as usize).map(|n| n.id)
    }
    fn mesh(&self, mesh: u32) -> Option<u32> {
        self.0.meshes.get(mesh as usize).map(|m| m.id)
    }
}

fn map_key(d: &dyn Dir, k: BoneKey) -> Option<BoneKey> {
    d.bone(k.skeleton, k.bone).map(|(skeleton, bone)| BoneKey { skeleton, bone })
}

fn map_target(d: &dyn Dir, t: &Target) -> Option<Target> {
    match *t {
        Target::Bone { skeleton, bone } => d.bone(skeleton, bone).map(|(skeleton, bone)| Target::Bone { skeleton, bone }),
        Target::Node { node } => d.node(node).map(|node| Target::Node { node }),
        Target::Point { .. } => Some(*t),
    }
}

fn map_opt_target(d: &dyn Dir, t: &Option<Target>) -> Option<Option<Target>> {
    match t {
        None => Some(None),
        Some(t) => map_target(d, t).map(Some),
    }
}

/// Every bone or node reference of a constraint kind, converted.
fn map_kind(d: &dyn Dir, k: &ConstraintKind) -> Option<ConstraintKind> {
    let mut k = k.clone();
    match &mut k {
        ConstraintKind::TwoBoneIk { target, pole } => {
            *target = map_target(d, target)?;
            *pole = map_opt_target(d, pole)?;
        }
        ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => {
            *target = map_target(d, target)?;
        }
        ConstraintKind::Aim { target, up_target, .. } => {
            *target = map_target(d, target)?;
            *up_target = map_opt_target(d, up_target)?;
        }
        ConstraintKind::EyeLookAt { target, .. } => *target = map_target(d, target)?,
        ConstraintKind::CopyTransform { source, .. } => *source = map_target(d, source)?,
        ConstraintKind::ChildOf { spaces, .. } => {
            for s in spaces.iter_mut() {
                *s = map_target(d, s)?;
            }
        }
        ConstraintKind::Driver { source, .. } => {
            if let DriverSource::Bone { skeleton, bone, .. } = source {
                (*skeleton, *bone) = d.bone(*skeleton, *bone)?;
            }
        }
        ConstraintKind::LimitRotation { .. }
        | ConstraintKind::Path { .. }
        | ConstraintKind::Hinge { .. }
        | ConstraintKind::Ball { .. }
        | ConstraintKind::Slider { .. }
        | ConstraintKind::Spring { .. }
        | ConstraintKind::Fixed => {}
    }
    Some(k)
}

/// A morph binding in ABI terms (the IR keys shapes by name).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MorphRef {
    mesh: u32,
    morph: u32,
    #[serde(default = "one_f32")]
    weight: f32,
}

fn one_f32() -> f32 {
    1.0
}

/// A rigid attachment in ABI terms.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RigidRef {
    mesh: u32,
    #[serde(default)]
    island: Option<u32>,
    skeleton: u32,
    bone: u32,
}

fn to_value<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------- get

/// The scene's rig data and the references that cannot be expressed in ABI
/// terms (they point at bones, nodes, meshes or morph targets that do not
/// exist; `bw_ir::validate` warns about the same records).
fn build(sc: &IrScene) -> (Value, Vec<String>) {
    let d = ToAbi(sc);
    let mut unresolved = Vec::new();

    let mut bones = Vec::new();
    for (si, sk) in sc.skeletons.iter().enumerate() {
        for (bi, b) in sk.bones.iter().enumerate() {
            let partner = match b.symmetry_partner {
                None => Value::Null,
                Some(p) => match sk.index_of(p) {
                    Some(i) => Value::from(i as u64),
                    None => {
                        unresolved.push(format!("bones (skeleton {si}, bone {bi}).symmetry_partner: bone id {p} does not exist"));
                        Value::Null
                    }
                },
            };
            let mut m = Map::new();
            m.insert("skeleton".into(), Value::from(si as u64));
            m.insert("bone".into(), Value::from(bi as u64));
            m.insert("side".into(), to_value(&b.side));
            m.insert("semantic_tags".into(), to_value(&b.semantic_tags));
            m.insert("standard_map".into(), to_value(&b.standard_map));
            m.insert("limits".into(), to_value(&b.limits));
            m.insert("symmetry_partner".into(), partner);
            m.insert("display".into(), to_value(&b.display));
            m.insert("envelope".into(), to_value(&b.envelope));
            m.insert("extensions".into(), to_value(&b.extensions));
            bones.push(Value::Object(m));
        }
    }

    let rig = &sc.rig;
    let mut constraints = Vec::new();
    for c in &rig.constraints {
        match (map_key(&d, c.owner), map_kind(&d, &c.kind)) {
            (Some(owner), Some(kind)) => constraints.push(to_value(&IrConstraint { owner, kind, ..c.clone() })),
            _ => unresolved.push(format!("rig.constraints: constraint {} '{}' refers to a bone or node that does not exist", c.id, c.name)),
        }
    }

    let mut sets = Vec::new();
    for s in &rig.selection_sets {
        let mut keys = Vec::new();
        for k in &s.bones {
            match map_key(&d, *k) {
                Some(k) => keys.push(k),
                None => unresolved.push(format!("rig.selection_sets: set '{}' bone {}/{} does not exist", s.name, k.skeleton, k.bone)),
            }
        }
        sets.push(to_value(&SelectionSet { name: s.name.clone(), bones: keys }));
    }

    let mut expressions = Vec::new();
    for x in &rig.expressions {
        let mut morphs = Vec::new();
        for m in &x.morphs {
            let mi = d.mesh(m.mesh);
            let morph = mi.and_then(|mi| sc.meshes[mi as usize].blend_shapes.iter().position(|b| b.name == m.shape));
            match (mi, morph) {
                (Some(mesh), Some(morph)) => morphs.push(to_value(&MorphRef { mesh, morph: morph as u32, weight: m.weight })),
                _ => unresolved.push(format!("rig.expressions: expression {} '{}' morph '{}' of mesh {} does not exist", x.id, x.name, m.shape, m.mesh)),
            }
        }
        let mut offsets = Vec::new();
        for b in &x.bones {
            match d.bone(b.skeleton, b.bone) {
                Some((skeleton, bone)) => offsets.push(BonePoseOffset { skeleton, bone, offset: b.offset }),
                None => unresolved.push(format!("rig.expressions: expression {} '{}' bone {}/{} does not exist", x.id, x.name, b.skeleton, b.bone)),
            }
        }
        let mut v = to_value(&IrExpression { morphs: Vec::new(), bones: offsets, ..x.clone() });
        if let Value::Object(o) = &mut v {
            o.insert("morphs".into(), Value::Array(morphs));
        }
        expressions.push(v);
    }

    let mut drivers = Vec::new();
    for x in &rig.pose_drivers {
        let Some((skeleton, bone)) = d.bone(x.bone.skeleton, x.bone.bone) else {
            unresolved.push(format!("rig.pose_drivers: driver {} '{}' bone {}/{} does not exist", x.id, x.name, x.bone.skeleton, x.bone.bone));
            continue;
        };
        let mut poses = Vec::new();
        for p in &x.poses {
            let mut morphs = Vec::new();
            for m in &p.morphs {
                let mi = d.mesh(m.mesh);
                let morph = mi.and_then(|mi| sc.meshes[mi as usize].blend_shapes.iter().position(|b| b.name == m.shape));
                match (mi, morph) {
                    (Some(mesh), Some(morph)) => morphs.push(to_value(&MorphRef { mesh, morph: morph as u32, weight: m.weight })),
                    _ => unresolved.push(format!("rig.pose_drivers: driver {} '{}' morph '{}' of mesh {} does not exist", x.id, x.name, m.shape, m.mesh)),
                }
            }
            let mut pv = Map::new();
            pv.insert("rotation".into(), to_value(&p.rotation));
            pv.insert("morphs".into(), Value::Array(morphs));
            let mut bones = Vec::new();
            for b in &p.bones {
                match d.bone(b.bone.skeleton, b.bone.bone) {
                    Some((skeleton, bone)) => bones.push(to_value(&bw_ir::BoneScaleBinding { bone: BoneKey { skeleton, bone }, ..b.clone() })),
                    None => unresolved.push(format!("rig.pose_drivers: driver {} '{}' scales bone {}/{}, which does not exist", x.id, x.name, b.bone.skeleton, b.bone.bone)),
                }
            }
            if !bones.is_empty() {
                pv.insert("bones".into(), Value::Array(bones));
            }
            poses.push(Value::Object(pv));
        }
        let mut v = to_value(&IrPoseDriver { bone: BoneKey { skeleton, bone }, poses: Vec::new(), ..x.clone() });
        if let Value::Object(o) = &mut v {
            o.insert("poses".into(), Value::Array(poses));
        }
        drivers.push(v);
    }

    let mut rigid = Vec::new();
    for a in &rig.rigid {
        match (d.mesh(a.mesh), d.bone(a.skeleton, a.bone_id)) {
            (Some(mesh), Some((skeleton, bone))) => rigid.push(to_value(&RigidRef { mesh, island: a.island, skeleton, bone })),
            _ => unresolved.push(format!("rig.rigid: attachment of mesh {} to bone {}/{} refers to something that does not exist", a.mesh, a.skeleton, a.bone_id)),
        }
    }

    let mut ik_fk = Vec::new();
    for e in &rig.ik_fk {
        match (d.bone(e.upper.skeleton, e.upper.bone), d.bone(e.lower.skeleton, e.lower.bone)) {
            (Some(u), Some(l)) => ik_fk.push(to_value(&IrIkFk { upper: BoneKey { skeleton: u.0, bone: u.1 }, lower: BoneKey { skeleton: l.0, bone: l.1 }, blend: e.blend })),
            _ => unresolved.push(format!("rig.ik_fk: chain {}/{}–{}/{} refers to a bone that does not exist", e.upper.skeleton, e.upper.bone, e.lower.skeleton, e.lower.bone)),
        }
    }
    let mut stretch = Vec::new();
    for e in &rig.stretch {
        match (d.bone(e.upper.skeleton, e.upper.bone), d.bone(e.lower.skeleton, e.lower.bone)) {
            (Some(u), Some(l)) => stretch.push(to_value(&IrStretch { upper: BoneKey { skeleton: u.0, bone: u.1 }, lower: BoneKey { skeleton: l.0, bone: l.1 }, max: e.max, squash: e.squash })),
            _ => unresolved.push(format!("rig.stretch: chain {}/{}–{}/{} refers to a bone that does not exist", e.upper.skeleton, e.upper.bone, e.lower.skeleton, e.lower.bone)),
        }
    }
    let mut poses = Vec::new();
    for p in &rig.pose_library {
        let mut bones = Vec::new();
        let mut ok = true;
        for b in &p.bones {
            match d.bone(b.skeleton, b.bone) {
                Some((skeleton, bone)) => bones.push(LibraryBonePose { skeleton, bone, pose: b.pose }),
                None => {
                    unresolved.push(format!("rig.pose_library: pose '{}' bone {}/{} does not exist", p.name, b.skeleton, b.bone));
                    ok = false;
                }
            }
        }
        if ok {
            poses.push(to_value(&IrLibraryPose { id: p.id, name: p.name.clone(), bones }));
        }
    }

    let mut r = Map::new();
    r.insert("constraints".into(), Value::Array(constraints));
    r.insert("opaque_constraints".into(), Value::Array(rig.opaque_constraints.clone()));
    r.insert("attributes".into(), to_value(&rig.attributes));
    r.insert("selection_sets".into(), Value::Array(sets));
    r.insert("symmetry".into(), to_value(&rig.symmetry));
    r.insert("expressions".into(), Value::Array(expressions));
    r.insert("rigid".into(), Value::Array(rigid));
    // Written only when used, so plugins that predate them see no change.
    if !drivers.is_empty() {
        r.insert("pose_drivers".into(), Value::Array(drivers));
    }
    if !ik_fk.is_empty() {
        r.insert("ik_fk".into(), Value::Array(ik_fk));
    }
    if !stretch.is_empty() {
        r.insert("stretch".into(), Value::Array(stretch));
    }
    if !rig.nla_tracks.is_empty() {
        r.insert("nla_tracks".into(), to_value(&rig.nla_tracks));
    }
    if !poses.is_empty() {
        r.insert("pose_library".into(), Value::Array(poses));
    }

    let mut top = Map::new();
    top.insert("schema".into(), Value::from(RIG_DATA_SCHEMA));
    top.insert("bones".into(), Value::Array(bones));
    top.insert("rig".into(), Value::Object(r));
    top.insert("unresolved".into(), unresolved.iter().cloned().map(Value::from).collect());
    (Value::Object(top), unresolved)
}

/// The rig data JSON `scene_get_rig_json` returns.
pub fn to_json(sc: &IrScene) -> Value {
    build(sc).0
}

/// Rig references a v3 exporter cannot see (listed in `"unresolved"`).
pub fn unresolved(sc: &IrScene) -> Vec<String> {
    build(sc).1
}

/// Export report entry for [`unresolved`] references (the host reports
/// them because the exporter never receives them).
pub fn report_unresolved(sc: &IrScene, report: &mut FidelityReport) {
    let u = unresolved(sc);
    if u.is_empty() {
        return;
    }
    let mut msg = format!("{} rig reference(s) point at missing bones, nodes, meshes or morph targets and are not passed to the exporter: ", u.len());
    msg += &u.iter().take(MAX_LISTED).cloned().collect::<Vec<_>>().join("; ");
    if u.len() > MAX_LISTED {
        msg += &format!("; and {} more", u.len() - MAX_LISTED);
    }
    report.dropped("EXPORT_RIG_REFERENCES_UNRESOLVED", msg);
}

// ---------------------------------------------------------------- set

/// Report sink of one `scene_set_rig_json` call.
struct Cx<'r> {
    report: &'r mut FidelityReport,
    rejected: usize,
}

impl Cx<'_> {
    fn reject(&mut self, path: &str, why: &str) {
        self.report.dropped("RIG_JSON_REJECTED", format!("{path}: {why}"));
        self.rejected += 1;
    }
    fn unknown(&mut self, path: &str) {
        self.report.warning("RIG_JSON_UNKNOWN_FIELD", format!("{path}: unknown field, ignored"));
    }
}

/// Null, `[]` and `{}` carry no data; a key with such a value that the
/// type does not write back (skipped defaults) is not reported as unknown.
fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Compare the input with the parsed value written back: keys the type
/// does not know are reported, numbers that became null were not finite
/// for their field (for example 1e300 in an `f32`).
fn diff(cx: &mut Cx<'_>, path: &str, input: &Value, back: &Value, nonfinite: &mut Vec<String>) {
    match (input, back) {
        (Value::Object(i), Value::Object(b)) => {
            for (k, v) in i {
                let p = format!("{path}.{k}");
                match b.get(k) {
                    Some(bv) => diff(cx, &p, v, bv, nonfinite),
                    None if is_empty(v) => {}
                    None => cx.unknown(&p),
                }
            }
        }
        (Value::Array(i), Value::Array(b)) if i.len() == b.len() => {
            for (n, (iv, bv)) in i.iter().zip(b).enumerate() {
                diff(cx, &format!("{path}[{n}]"), iv, bv, nonfinite);
            }
        }
        (Value::Number(_), Value::Null) => nonfinite.push(path.to_string()),
        _ => {}
    }
}

/// Parse `v` as `T`; reject it (reported) on a type error or a non-finite
/// number, warn about unknown keys.
fn parse<T: DeserializeOwned + Serialize>(cx: &mut Cx<'_>, path: &str, v: &Value) -> Option<T> {
    match serde_json::from_value::<T>(v.clone()) {
        Err(e) => {
            cx.reject(path, &e.to_string());
            None
        }
        Ok(t) => {
            let mut nonfinite = Vec::new();
            diff(cx, path, v, &to_value(&t), &mut nonfinite);
            if nonfinite.is_empty() {
                Some(t)
            } else {
                cx.reject(path, &format!("number out of range at {}", nonfinite.join(", ")));
                None
            }
        }
    }
}

fn array<'v>(cx: &mut Cx<'_>, path: &str, v: &'v Value) -> Option<&'v Vec<Value>> {
    let a = v.as_array();
    if a.is_none() {
        cx.reject(path, "expected an array");
    }
    a
}

fn index(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
}

/// Merge rig data JSON into `sc` (semantics in docs/RIG_DATA_JSON.md).
/// Returns `RIG_OK`, `RIG_ERR_INVALID` (unparsable, or some part rejected;
/// valid parts applied) or `RIG_ERR_UNSUPPORTED` (unknown schema).
pub fn apply(sc: &mut IrScene, report: &mut FidelityReport, text: &str) -> i32 {
    let root: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            report.error("RIG_JSON_INVALID", format!("rig data is not valid JSON, nothing applied: {e}"));
            return RIG_ERR_INVALID;
        }
    };
    let Some(top) = root.as_object() else {
        report.error("RIG_JSON_INVALID", "rig data must be a JSON object, nothing applied");
        return RIG_ERR_INVALID;
    };
    match top.get("schema").and_then(Value::as_str) {
        Some(RIG_DATA_SCHEMA) => {}
        Some(other) => {
            report.error("RIG_JSON_SCHEMA_UNSUPPORTED", format!("rig data schema '{other}' is not supported (this host reads '{RIG_DATA_SCHEMA}'), nothing applied"));
            return RIG_ERR_UNSUPPORTED;
        }
        None => {
            report.error("RIG_JSON_INVALID", format!("rig data has no \"schema\": \"{RIG_DATA_SCHEMA}\" field, nothing applied"));
            return RIG_ERR_INVALID;
        }
    }
    let mut cx = Cx { report, rejected: 0 };
    for (k, v) in top {
        match k.as_str() {
            // `unresolved` is informational output of `scene_get_rig_json`.
            "schema" | "unresolved" => {}
            "bones" => apply_bones(sc, &mut cx, v),
            "rig" => apply_rig(sc, &mut cx, v),
            _ => cx.unknown(k),
        }
    }
    if cx.rejected > 0 { RIG_ERR_INVALID } else { RIG_OK }
}

fn apply_bones(sc: &mut IrScene, cx: &mut Cx<'_>, v: &Value) {
    let Some(list) = array(cx, "bones", v) else { return };
    for (n, e) in list.iter().enumerate() {
        let at = format!("bones[{n}]");
        let Some(o) = e.as_object() else {
            cx.reject(&at, "expected an object");
            continue;
        };
        let (Some(si), Some(bi)) = (index(o.get("skeleton")), index(o.get("bone"))) else {
            cx.reject(&at, "needs \"skeleton\" (skeleton handle) and \"bone\" (bone index)");
            continue;
        };
        let Some(sk) = sc.skeletons.get_mut(si as usize).filter(|sk| (bi as usize) < sk.bones.len()) else {
            cx.reject(&at, &format!("skeleton {si} bone {bi} does not exist"));
            continue;
        };
        let ids: Vec<u32> = sk.bones.iter().map(|b| b.id).collect();
        let b = &mut sk.bones[bi as usize];
        for (k, fv) in o {
            let p = format!("{at}.{k}");
            match k.as_str() {
                "skeleton" | "bone" => {}
                "side" => {
                    if let Some(x) = parse(cx, &p, fv) {
                        b.side = x;
                    }
                }
                "semantic_tags" => {
                    if let Some(x) = parse(cx, &p, fv) {
                        b.semantic_tags = x;
                    }
                }
                "standard_map" => {
                    if let Some(x) = parse(cx, &p, fv) {
                        b.standard_map = x;
                    }
                }
                "limits" => match parse::<Option<JointLimits>>(cx, &p, fv) {
                    // JSON numbers are finite, so the comparison is total.
                    Some(Some(l)) if l.lower > l.upper => cx.reject(&p, &format!("lower {} > upper {}", l.lower, l.upper)),
                    Some(x) => b.limits = x,
                    None => {}
                },
                "symmetry_partner" => match parse::<Option<u32>>(cx, &p, fv) {
                    Some(None) => b.symmetry_partner = None,
                    Some(Some(i)) => match ids.get(i as usize) {
                        Some(&id) if i != bi => b.symmetry_partner = Some(id),
                        _ => cx.reject(&p, &format!("bone index {i} is the bone itself or does not exist in skeleton {si}")),
                    },
                    None => {}
                },
                "display" => {
                    if let Some(x) = parse(cx, &p, fv) {
                        b.display = x;
                    }
                }
                "envelope" => match parse::<Option<Envelope>>(cx, &p, fv) {
                    Some(Some(e)) if !e.is_valid() => cx.reject(&p, "radii and falloff must be finite and >= 0"),
                    Some(x) => b.envelope = x,
                    None => {}
                },
                "extensions" => {
                    if let Some(x) = parse::<BTreeMap<String, Value>>(cx, &p, fv) {
                        let mut keep = BTreeMap::new();
                        for (key, val) in x {
                            if IrExtensionBag::is_valid_key(&key) {
                                keep.insert(key, val);
                            } else {
                                cx.reject(&format!("{p}.{key}"), "key is not 'namespace:key'");
                            }
                        }
                        b.extensions = keep;
                    }
                }
                _ => cx.unknown(&p),
            }
        }
    }
}

/// Parse every element of a list; rejected elements are reported and left out.
fn items<T, F>(cx: &mut Cx<'_>, path: &str, v: &Value, mut f: F) -> Option<Vec<T>>
where
    F: FnMut(&mut Cx<'_>, &str, &Value) -> Option<T>,
{
    let list = array(cx, path, v)?;
    Some(list.iter().enumerate().filter_map(|(n, e)| f(cx, &format!("{path}[{n}]"), e)).collect())
}

fn apply_rig(sc: &mut IrScene, cx: &mut Cx<'_>, v: &Value) {
    let Some(o) = v.as_object() else {
        cx.reject("rig", "expected an object");
        return;
    };
    for (k, fv) in o {
        let p = format!("rig.{k}");
        match k.as_str() {
            "constraints" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let c: IrConstraint = parse(cx, at, e)?;
                    let Some(owner) = map_key(&d, c.owner) else {
                        cx.reject(at, &format!("owner skeleton {} bone {} does not exist", c.owner.skeleton, c.owner.bone));
                        return None;
                    };
                    let Some(kind) = map_kind(&d, &c.kind) else {
                        cx.reject(at, "a target refers to a skeleton, bone or node that does not exist");
                        return None;
                    };
                    Some(IrConstraint { owner, kind, ..c })
                });
                if let Some(list) = list {
                    sc.rig.constraints = list;
                }
            }
            "opaque_constraints" => {
                if let Some(list) = array(cx, &p, fv) {
                    sc.rig.opaque_constraints = list.clone();
                }
            }
            "attributes" => {
                if let Some(list) = items(cx, &p, fv, parse::<IrAttribute>) {
                    sc.rig.attributes = list;
                }
            }
            "selection_sets" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let s: SelectionSet = parse(cx, at, e)?;
                    let mut bones = Vec::new();
                    for (n, k) in s.bones.iter().enumerate() {
                        match map_key(&d, *k) {
                            Some(k) => bones.push(k),
                            None => cx.reject(&format!("{at}.bones[{n}]"), &format!("skeleton {} bone {} does not exist", k.skeleton, k.bone)),
                        }
                    }
                    Some(SelectionSet { name: s.name, bones })
                });
                if let Some(list) = list {
                    sc.rig.selection_sets = list;
                }
            }
            "symmetry" => {
                if let Some(s) = parse(cx, &p, fv) {
                    sc.rig.symmetry = s;
                }
            }
            "expressions" => {
                let list = items(cx, &p, fv, |cx, at, e| expression(sc, cx, at, e));
                if let Some(list) = list {
                    sc.rig.expressions = list;
                }
            }
            "pose_drivers" => {
                let list = items(cx, &p, fv, |cx, at, e| pose_driver(sc, cx, at, e));
                if let Some(list) = list {
                    sc.rig.pose_drivers = list;
                }
            }
            "ik_fk" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let x: IrIkFk = parse(cx, at, e)?;
                    let Some(u) = map_key(&d, x.upper) else {
                        cx.reject(at, &format!("upper skeleton {} bone {} does not exist", x.upper.skeleton, x.upper.bone));
                        return None;
                    };
                    let Some(l) = map_key(&d, x.lower) else {
                        cx.reject(at, &format!("lower skeleton {} bone {} does not exist", x.lower.skeleton, x.lower.bone));
                        return None;
                    };
                    Some(IrIkFk { upper: u, lower: l, blend: x.blend })
                });
                if let Some(list) = list {
                    sc.rig.ik_fk = list;
                }
            }
            "stretch" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let x: IrStretch = parse(cx, at, e)?;
                    let Some(u) = map_key(&d, x.upper) else {
                        cx.reject(at, &format!("upper skeleton {} bone {} does not exist", x.upper.skeleton, x.upper.bone));
                        return None;
                    };
                    let Some(l) = map_key(&d, x.lower) else {
                        cx.reject(at, &format!("lower skeleton {} bone {} does not exist", x.lower.skeleton, x.lower.bone));
                        return None;
                    };
                    Some(IrStretch { upper: u, lower: l, max: x.max, squash: x.squash })
                });
                if let Some(list) = list {
                    sc.rig.stretch = list;
                }
            }
            "nla_tracks" => {
                let list = items(cx, &p, fv, |cx, at, e| {
                    let x: IrNlaTrack = parse(cx, at, e)?;
                    Some(x)
                });
                if let Some(list) = list {
                    sc.rig.nla_tracks = list;
                }
            }
            "pose_library" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let x: IrLibraryPose = parse(cx, at, e)?;
                    let mut bones = Vec::new();
                    for (n, b) in x.bones.iter().enumerate() {
                        match map_key(&d, BoneKey { skeleton: b.skeleton, bone: b.bone }) {
                            Some(k) => bones.push(LibraryBonePose { skeleton: k.skeleton, bone: k.bone, pose: b.pose }),
                            None => cx.reject(&format!("{at}.bones[{n}]"), &format!("skeleton {} bone {} does not exist", b.skeleton, b.bone)),
                        }
                    }
                    Some(IrLibraryPose { id: x.id, name: x.name, bones })
                });
                if let Some(list) = list {
                    sc.rig.pose_library = list;
                }
            }
            "rigid" => {
                let d = FromAbi(sc);
                let list = items(cx, &p, fv, |cx, at, e| {
                    let r: RigidRef = parse(cx, at, e)?;
                    match (d.mesh(r.mesh), d.bone(r.skeleton, r.bone)) {
                        (Some(mesh), Some((skeleton, bone_id))) => Some(IrRigidAttachment { mesh, island: r.island, skeleton, bone_id }),
                        _ => {
                            cx.reject(at, &format!("mesh {} or skeleton {} bone {} does not exist", r.mesh, r.skeleton, r.bone));
                            None
                        }
                    }
                });
                if let Some(list) = list {
                    sc.rig.rigid = list;
                }
            }
            _ => cx.unknown(&p),
        }
    }
}

/// ABI shape and morph indices back to a morph binding.
fn morph_refs(sc: &IrScene, cx: &mut Cx<'_>, at: &str, mv: &Value) -> Vec<MorphBinding> {
    items(cx, at, mv, |cx, mat, me| {
        let m: MorphRef = parse(cx, mat, me)?;
        let shape = sc.meshes.get(m.mesh as usize).and_then(|mesh| mesh.blend_shapes.get(m.morph as usize).map(|b| (mesh.id, b.name.clone())));
        match shape {
            Some((mesh, shape)) => Some(MorphBinding { mesh, shape, weight: m.weight }),
            None => {
                cx.reject(mat, &format!("mesh {} morph {} does not exist", m.mesh, m.morph));
                None
            }
        }
    })
    .unwrap_or_default()
}

fn pose_driver(sc: &IrScene, cx: &mut Cx<'_>, at: &str, e: &Value) -> Option<IrPoseDriver> {
    let Some(o) = e.as_object() else {
        cx.reject(at, "expected an object");
        return None;
    };
    let mut rest = o.clone();
    let poses = rest.remove("poses");
    let mut x: IrPoseDriver = parse(cx, at, &Value::Object(rest))?;
    let Some((skeleton, bone)) = FromAbi(sc).bone(x.bone.skeleton, x.bone.bone) else {
        cx.reject(&format!("{at}.bone"), &format!("skeleton {} bone {} does not exist", x.bone.skeleton, x.bone.bone));
        return None;
    };
    x.bone = BoneKey { skeleton, bone };
    if let Some(pv) = poses {
        let pp = format!("{at}.poses");
        x.poses = items(cx, &pp, &pv, |cx, pat, pe| {
            let Some(po) = pe.as_object() else {
                cx.reject(pat, "expected an object");
                return None;
            };
            let rotation: [f64; 4] = parse(cx, &format!("{pat}.rotation"), po.get("rotation").unwrap_or(&Value::Null))?;
            let morphs = po.get("morphs").map(|mv| morph_refs(sc, cx, &format!("{pat}.morphs"), mv)).unwrap_or_default();
            let bones = match po.get("bones") {
                Some(bv) => items(cx, &format!("{pat}.bones"), bv, |cx, bat, be| {
                    let mut b: bw_ir::BoneScaleBinding = parse(cx, bat, be)?;
                    let Some((skeleton, bone)) = FromAbi(sc).bone(b.bone.skeleton, b.bone.bone) else {
                        cx.reject(&format!("{bat}.bone"), &format!("skeleton {} bone {} does not exist", b.bone.skeleton, b.bone.bone));
                        return None;
                    };
                    b.bone = BoneKey { skeleton, bone };
                    Some(b)
                })
                .unwrap_or_default(),
                None => Vec::new(),
            };
            Some(DriverPose { rotation, morphs, bones })
        })
        .unwrap_or_default();
    }
    Some(x)
}

fn expression(sc: &IrScene, cx: &mut Cx<'_>, at: &str, e: &Value) -> Option<IrExpression> {
    let Some(o) = e.as_object() else {
        cx.reject(at, "expected an object");
        return None;
    };
    let mut rest = o.clone();
    let morphs = rest.remove("morphs");
    let mut x: IrExpression = parse(cx, at, &Value::Object(rest))?;
    let d = FromAbi(sc);
    let mut bones = Vec::new();
    for (n, b) in x.bones.iter().enumerate() {
        match d.bone(b.skeleton, b.bone) {
            Some((skeleton, bone)) => bones.push(BonePoseOffset { skeleton, bone, offset: b.offset }),
            None => cx.reject(&format!("{at}.bones[{n}]"), &format!("skeleton {} bone {} does not exist", b.skeleton, b.bone)),
        }
    }
    x.bones = bones;
    if let Some(mv) = morphs {
        let mp = format!("{at}.morphs");
        let list = items(cx, &mp, &mv, |cx, mat, me| {
            let m: MorphRef = parse(cx, mat, me)?;
            let shape = sc.meshes.get(m.mesh as usize).and_then(|mesh| mesh.blend_shapes.get(m.morph as usize).map(|b| (mesh.id, b.name.clone())));
            match shape {
                Some((mesh, shape)) => Some(MorphBinding { mesh, shape, weight: m.weight }),
                None => {
                    cx.reject(mat, &format!("mesh {} morph {} does not exist", m.mesh, m.morph));
                    None
                }
            }
        });
        x.morphs = list.unwrap_or_default();
    }
    Some(x)
}
