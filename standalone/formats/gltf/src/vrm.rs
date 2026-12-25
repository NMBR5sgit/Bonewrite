//! VRM on top of the glTF adapter (ADR-0054): shared tables, symbolic
//! references, and the importer side.
//!
//! VRM 1.0 (`VRMC_vrm`) humanoid bones become bone `standard_map["humanoid"]`
//! and its expressions become IR expressions, both through the v3 rig data
//! JSON. VRM 0.x (`VRM`) is converted the way UniVRM's migration does
//! (`Packages/VRM10/Runtime/Migration/MigrationVrmHumanoid.cs`,
//! `MigrationVrmExpression.cs`): thumb bones renamed, presets renamed,
//! bind weights divided by 100, mesh binds moved to the first node with the
//! mesh. Everything the IR does not model (meta, lookAt, firstPerson,
//! spring bones, node constraints, MToon, expression material binds) stays
//! in the extension bag, with every glTF index replaced by a symbolic
//! reference (`{"$bw": "node" | "bone" | "mesh" | "material" | "image" |
//! "texture", ...}`) that the writer resolves against its own output
//! layout, so indices never go stale.

use bw_plugin_abi::{RIG_CAT_CONVERTED, RIG_CAT_DROPPED, RIG_CAT_WARNING, RIG_SEV_LOW, RIG_SEV_MEDIUM};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The 18 VRM 1.0 preset expression names (`VRMC_vrm.expressions.preset`).
pub(crate) const PRESETS: [&str; 18] = [
    "happy",
    "angry",
    "sad",
    "relaxed",
    "surprised",
    "aa",
    "ih",
    "ou",
    "ee",
    "oh",
    "blink",
    "blinkLeft",
    "blinkRight",
    "lookUp",
    "lookDown",
    "lookLeft",
    "lookRight",
    "neutral",
];

/// IR expression category of a VRM preset.
pub(crate) fn category(preset: Option<&str>) -> &'static str {
    match preset {
        Some("happy" | "angry" | "sad" | "relaxed" | "surprised" | "neutral") => "emotion",
        Some("aa" | "ih" | "ou" | "ee" | "oh") => "lip_sync",
        Some("blink" | "blinkLeft" | "blinkRight") => "blink",
        Some("lookUp" | "lookDown" | "lookLeft" | "lookRight") => "look_at",
        _ => "custom",
    }
}

/// VRM 0.x preset name (lowercased) → VRM 1.0 preset (MigrationVrmExpression.cs).
pub(crate) fn preset_from_vrm0(p: &str) -> Option<&'static str> {
    Some(match p {
        "a" => "aa",
        "i" => "ih",
        "u" => "ou",
        "e" => "ee",
        "o" => "oh",
        "blink" => "blink",
        "blink_l" => "blinkLeft",
        "blink_r" => "blinkRight",
        "joy" => "happy",
        "angry" => "angry",
        "sorrow" => "sad",
        "fun" => "relaxed",
        "surprised" => "surprised",
        "lookup" => "lookUp",
        "lookdown" => "lookDown",
        "lookleft" => "lookLeft",
        "lookright" => "lookRight",
        "neutral" => "neutral",
        _ => return None,
    })
}

/// VRM 1.0 preset → VRM 0.x `presetName` (0.x has no `surprised`).
pub(crate) fn preset_to_vrm0(p: &str) -> Option<&'static str> {
    Some(match p {
        "aa" => "a",
        "ih" => "i",
        "ou" => "u",
        "ee" => "e",
        "oh" => "o",
        "blink" => "blink",
        "blinkLeft" => "blink_l",
        "blinkRight" => "blink_r",
        "happy" => "joy",
        "angry" => "angry",
        "sad" => "sorrow",
        "relaxed" => "fun",
        "lookUp" => "lookup",
        "lookDown" => "lookdown",
        "lookLeft" => "lookleft",
        "lookRight" => "lookright",
        "neutral" => "neutral",
        _ => return None,
    })
}

/// VRM 0.x humanoid bone name → VRM 1.0 (MigrationVrmHumanoid.cs: only
/// the thumb segments were renamed).
pub(crate) fn bone_from_vrm0(b: &str) -> String {
    let swap = |side: &str, seg: &str| -> Option<String> {
        Some(format!(
            "{side}Thumb{}",
            match seg {
                "Proximal" => "Metacarpal",
                "Intermediate" => "Proximal",
                "Distal" => "Distal",
                _ => return None,
            }
        ))
    };
    for side in ["left", "right"] {
        if let Some(seg) = b.strip_prefix(side).and_then(|r| r.strip_prefix("Thumb"))
            && let Some(n) = swap(side, seg)
        {
            return n;
        }
    }
    b.to_string()
}

/// VRM 1.0 humanoid bone name → VRM 0.x.
pub(crate) fn bone_to_vrm0(b: &str) -> String {
    for side in ["left", "right"] {
        if let Some(seg) = b.strip_prefix(side).and_then(|r| r.strip_prefix("Thumb")) {
            let s = match seg {
                "Metacarpal" => "Proximal",
                "Proximal" => "Intermediate",
                "Distal" => "Distal",
                _ => continue,
            };
            return format!("{side}Thumb{s}");
        }
    }
    b.to_string()
}

/// One VRM 1.0 humanoid bone (specification/VRMC_vrm-1.0/humanoid.md).
pub(crate) struct HumanBone {
    pub name: String,
    pub parent: Option<String>,
    pub required: bool,
    /// "Needs Parent Bone: Yes": the bone may exist only when its parent does.
    pub needs_parent: bool,
}

/// All 55 VRM 1.0 humanoid bones with the specification's parent table.
pub(crate) fn human_bones() -> Vec<HumanBone> {
    let mut out = Vec::with_capacity(55);
    let mut add = |name: &str, parent: Option<&str>, required: bool, needs_parent: bool| {
        out.push(HumanBone { name: name.into(), parent: parent.map(Into::into), required, needs_parent });
    };
    add("hips", None, true, false);
    add("spine", Some("hips"), true, false);
    add("chest", Some("spine"), false, false);
    add("upperChest", Some("chest"), false, true);
    add("neck", Some("upperChest"), false, false);
    add("head", Some("neck"), true, false);
    add("leftEye", Some("head"), false, false);
    add("rightEye", Some("head"), false, false);
    add("jaw", Some("head"), false, false);
    for s in ["left", "right"] {
        add(&format!("{s}UpperLeg"), Some("hips"), true, false);
        add(&format!("{s}LowerLeg"), Some(&format!("{s}UpperLeg")), true, false);
        add(&format!("{s}Foot"), Some(&format!("{s}LowerLeg")), true, false);
        add(&format!("{s}Toes"), Some(&format!("{s}Foot")), false, false);
    }
    for s in ["left", "right"] {
        add(&format!("{s}Shoulder"), Some("upperChest"), false, false);
        add(&format!("{s}UpperArm"), Some(&format!("{s}Shoulder")), true, false);
        add(&format!("{s}LowerArm"), Some(&format!("{s}UpperArm")), true, false);
        add(&format!("{s}Hand"), Some(&format!("{s}LowerArm")), true, false);
    }
    for s in ["left", "right"] {
        let hand = format!("{s}Hand");
        add(&format!("{s}ThumbMetacarpal"), Some(&hand), false, false);
        add(&format!("{s}ThumbProximal"), Some(&format!("{s}ThumbMetacarpal")), false, true);
        add(&format!("{s}ThumbDistal"), Some(&format!("{s}ThumbProximal")), false, true);
        for f in ["Index", "Middle", "Ring", "Little"] {
            add(&format!("{s}{f}Proximal"), Some(&hand), false, false);
            add(&format!("{s}{f}Intermediate"), Some(&format!("{s}{f}Proximal")), false, true);
            add(&format!("{s}{f}Distal"), Some(&format!("{s}{f}Intermediate")), false, true);
        }
    }
    out
}

// ------------------------------------------------------------------ references

/// A glTF index inside imported extension JSON before it is made symbolic.
fn gl_marker(kind: &str, index: u64) -> Value {
    json!({ "$bw": "gl", "kind": kind, "index": index })
}

/// `Some(object)` when `v` is a reference marker.
fn as_marker(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object().filter(|o| o.get("$bw").is_some_and(Value::is_string))
}

/// Replace the non-negative integers at the dotted `path` (`*` = every
/// array element or object value) with gl markers of `kind`.
pub(crate) fn mark(v: &mut Value, path: &str, kind: &str) {
    let segs: Vec<&str> = path.split('.').collect();
    mark_at(v, &segs, kind);
}

fn mark_at(v: &mut Value, path: &[&str], kind: &str) {
    match path.split_first() {
        None => {
            if let Some(i) = v.as_u64() {
                *v = gl_marker(kind, i);
            }
        }
        Some((&"*", rest)) => match v {
            Value::Array(a) => a.iter_mut().for_each(|x| mark_at(x, rest, kind)),
            Value::Object(o) => o.values_mut().for_each(|x| mark_at(x, rest, kind)),
            _ => {}
        },
        Some((k, rest)) => {
            if let Some(x) = v.get_mut(*k) {
                mark_at(x, rest, kind);
            }
        }
    }
}

/// Mark the `index` of every glTF textureInfo (`*Texture: {"index": n}`)
/// in material extension JSON, outside `extras`.
pub(crate) fn mark_textures(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                if k == "extras" {
                    continue;
                }
                if k.ends_with("Texture")
                    && let Some(i) = x.get_mut("index")
                {
                    mark_at(i, &[], "texture");
                }
                mark_textures(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(mark_textures),
        _ => {}
    }
}

/// Map entries whose loss is contained: a failing reference below one of
/// these keys drops that one entry.
const MAP_CONTAINERS: [&str; 5] = ["humanBones", "preset", "custom", "textureProperties", "extensions"];
/// Optional reference fields that are simply left out when unresolved.
const OPTIONAL_FIELDS: [&str; 4] = ["center", "thumbnailImage", "firstPersonBone", "texture"];

/// Rewrites every reference marker through `f`. A reference that `f`
/// cannot map drops the smallest enclosing entry that keeps the rest
/// valid: an optional field, a textureInfo, a map entry (one humanoid bone,
/// one expression, one extension) or an array element (one collider, one
/// spring joint). Every drop is recorded in `dropped`.
pub(crate) struct Resolver<'f> {
    f: &'f mut ResolveFn<'f>,
    pub dropped: Vec<String>,
}

/// Maps one reference marker to its value, or says why it cannot.
pub(crate) type ResolveFn<'f> = dyn FnMut(&Map<String, Value>) -> Result<Value, String> + 'f;

impl<'f> Resolver<'f> {
    pub fn new(f: &'f mut ResolveFn<'f>) -> Self {
        Self { f, dropped: Vec::new() }
    }

    /// Resolve inside `v`; `false` when a failure reached the top (the
    /// caller drops `v` as a whole; that drop is already recorded).
    pub fn run(&mut self, v: &mut Value, path: &str) -> bool {
        if let Some(m) = as_marker(v) {
            return match (self.f)(m) {
                Ok(x) => {
                    *v = x;
                    true
                }
                Err(e) => {
                    self.dropped.push(format!("{path} dropped: {e}"));
                    false
                }
            };
        }
        match self.walk(v, path, None) {
            Ok(()) => true,
            Err(e) => {
                self.dropped.push(format!("{path} dropped: {e}"));
                false
            }
        }
    }

    fn walk(&mut self, v: &mut Value, path: &str, parent_key: Option<&str>) -> Result<(), String> {
        match v {
            Value::Object(o) => {
                let keys: Vec<String> = o.keys().cloned().collect();
                for k in keys {
                    if k == "extras" {
                        continue;
                    }
                    let at = format!("{path}.{k}");
                    let Some(child) = o.get_mut(&k) else { continue };
                    let res = match as_marker(child) {
                        Some(m) => (self.f)(m).map(|x| *child = x),
                        None => self.walk(child, &at, Some(&k)),
                    };
                    if let Err(e) = res {
                        let contained =
                            OPTIONAL_FIELDS.contains(&k.as_str()) || k.ends_with("Texture") || parent_key.is_some_and(|p| MAP_CONTAINERS.contains(&p));
                        if !contained {
                            return Err(e);
                        }
                        o.remove(&k);
                        self.dropped.push(format!("{at} dropped: {e}"));
                    }
                }
                Ok(())
            }
            Value::Array(a) => {
                let mut keep = Vec::with_capacity(a.len());
                for (i, mut x) in std::mem::take(a).into_iter().enumerate() {
                    let at = format!("{path}[{i}]");
                    let res = match as_marker(&x) {
                        Some(m) => (self.f)(m).map(|r| x = r),
                        None => self.walk(&mut x, &at, None),
                    };
                    match res {
                        Ok(()) => keep.push(x),
                        Err(e) => self.dropped.push(format!("{at} dropped: {e}")),
                    }
                }
                *a = keep;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

// ------------------------------------------------------------------ import

/// What the importer knows about the document it read, per glTF index.
pub(crate) struct ImportRefs<'a> {
    /// Per glTF node: its symbolic reference (the bone when it is a joint).
    pub node: &'a [Option<Value>],
    /// Per glTF node: (skeleton handle, bone index) when it is a joint.
    pub bone: &'a [Option<(i32, u32)>],
    /// Per glTF node: (IR mesh handle, morph count) of the mesh it places.
    pub morph: &'a [Option<(i32, usize)>],
    /// Per glTF mesh: the first glTF node that places it.
    pub mesh_node: &'a [Option<usize>],
    /// Per glTF mesh: the IR mesh handle.
    pub mesh: &'a [Option<i32>],
    /// Per glTF texture: its symbolic reference.
    pub texture: &'a [Option<Value>],
    pub images: usize,
    pub materials: usize,
    /// Joint nodes listed by more than one skin (duplicated in the IR).
    pub shared_joints: usize,
    /// The host offers v3 rig data.
    pub v3: bool,
    pub api_version: u32,
}

impl ImportRefs<'_> {
    /// gl marker → symbolic reference.
    pub fn symbolic(&self, m: &Map<String, Value>) -> Result<Value, String> {
        let kind = m.get("kind").and_then(Value::as_str).unwrap_or_default();
        let i = m.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX);
        let at = usize::try_from(i).unwrap_or(usize::MAX);
        let missing = || format!("glTF {kind} {i} is not part of the imported scene");
        match kind {
            "node" => self.node.get(at).cloned().flatten().ok_or_else(missing),
            "mesh" => self.mesh.get(at).copied().flatten().map(|h| json!({ "$bw": "mesh", "mesh": h })).ok_or_else(missing),
            "material" if at < self.materials => Ok(json!({ "$bw": "material", "material": at })),
            "image" if at < self.images => Ok(json!({ "$bw": "image", "image": at })),
            "texture" => self.texture.get(at).cloned().flatten().ok_or_else(missing),
            _ => Err(missing()),
        }
    }
}

#[derive(Default)]
pub(crate) struct Imported {
    pub bag: Vec<(String, Value)>,
    /// `bonewrite.rig/1` document for `set_rig_json`.
    pub rig: Option<Value>,
    /// (category, severity, code, message)
    pub notes: Vec<(u32, u32, &'static str, String)>,
}

struct Ctx<'a> {
    refs: &'a ImportRefs<'a>,
    out: Imported,
    bones: Vec<Value>,
    assigned: BTreeSet<(i32, u32)>,
    exprs: Vec<Value>,
    names: BTreeSet<String>,
    expr_bag: Map<String, Value>,
    binds_dropped: usize,
    material_binds: usize,
    duplicates: Vec<String>,
}

impl Ctx<'_> {
    fn note(&mut self, category: u32, severity: u32, code: &'static str, message: String) {
        self.out.notes.push((category, severity, code, message));
    }

    /// Make the gl markers in `v` symbolic and store it under `key`.
    fn keep(&mut self, key: &str, mut v: Value) {
        let refs = self.refs;
        let mut f = |m: &Map<String, Value>| refs.symbolic(m);
        let mut r = Resolver::new(&mut f);
        let ok = r.run(&mut v, key);
        let dropped = std::mem::take(&mut r.dropped);
        for d in dropped {
            self.note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VRM_REF_UNRESOLVED", d);
        }
        if ok {
            self.out.bag.push((key.to_string(), v));
        }
    }

    /// Map one humanoid bone; `false` when it is not a (free) skin joint.
    fn human_bone(&mut self, name: &str, node: Option<u64>) -> bool {
        let Some((s, b)) = node.and_then(|i| usize::try_from(i).ok()).and_then(|i| self.refs.bone.get(i).copied().flatten()) else {
            return false;
        };
        if !self.assigned.insert((s, b)) {
            return false;
        }
        self.bones.push(json!({ "skeleton": s, "bone": b, "standard_map": { "humanoid": name } }));
        true
    }

    /// One morph bind → IR morph reference.
    fn morph(&self, node: Option<usize>, index: Option<u64>, weight: f64) -> Option<Value> {
        let (mesh, count) = node.and_then(|n| self.refs.morph.get(n).copied().flatten())?;
        let index = index.filter(|&i| (i as usize) < count)?;
        weight.is_finite().then(|| json!({ "mesh": mesh, "morph": index, "weight": weight }))
    }

    fn expression(&mut self, name: &str, preset: Option<&str>, morphs: Vec<Value>, is_binary: bool, overrides: [&str; 3]) -> bool {
        if !self.names.insert(name.to_string()) {
            self.duplicates.push(name.to_string());
            return false;
        }
        self.exprs.push(json!({
            "id": self.exprs.len(),
            "name": name,
            "category": category(preset),
            "is_binary": is_binary,
            "override_blink": overrides[0],
            "override_look_at": overrides[1],
            "override_mouth": overrides[2],
            "morphs": morphs,
            "bones": [],
            "preset": preset.map(|p| format!("vrm:{p}")),
        }));
        true
    }
}

fn override_of(e: &Map<String, Value>, k: &str) -> &'static str {
    match e.get(k).and_then(Value::as_str) {
        Some("block") => "block",
        Some("blend") => "blend",
        _ => "none",
    }
}

/// Convert the VRM root extensions in `ext` (removed from it) to rig data
/// and bag entries.
pub(crate) fn import(ext: &mut Map<String, Value>, refs: &ImportRefs<'_>) -> Imported {
    let mut cx = Ctx {
        refs,
        out: Imported::default(),
        bones: Vec::new(),
        assigned: BTreeSet::new(),
        exprs: Vec::new(),
        names: BTreeSet::new(),
        expr_bag: Map::new(),
        binds_dropped: 0,
        material_binds: 0,
        duplicates: Vec::new(),
    };
    let has1 = ext.contains_key("VRMC_vrm");
    if let Some(v) = ext.remove("VRMC_vrm") {
        vrm1(&mut cx, v);
    }
    if let Some(mut v) = ext.remove("VRMC_springBone") {
        for (p, k) in [("colliders.*.node", "node"), ("springs.*.joints.*.node", "node"), ("springs.*.center", "node")] {
            mark(&mut v, p, k);
        }
        cx.keep("vrm:VRMC_springBone", v);
    }
    if let Some(v) = ext.remove("VRM") {
        vrm0(&mut cx, v, has1);
    }
    let is_vrm = has1 || cx.out.bag.iter().any(|(k, _)| k == "vrm:VRM0");
    if is_vrm && refs.shared_joints > 0 {
        cx.note(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "VRM_SHARED_JOINTS",
            format!("{} joint node(s) belong to several skins; Bonewrite makes one skeleton per skin, so these joints are duplicated on export. Humanoid, spring-bone and constraint references use the copy in the largest skin; meshes bound to the other copies do not follow spring bones or constraints", refs.shared_joints),
        );
    }
    if !refs.v3 && is_vrm {
        cx.note(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "VRM_RIG_API_UNAVAILABLE",
            format!("the host offers plugin ABI v{}: VRM humanoid and expression mapping needs v3 rig data, so both are kept unmapped in the vrm:* extension bag entries", refs.api_version),
        );
    }
    if cx.binds_dropped > 0 {
        let n = cx.binds_dropped;
        cx.note(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "VRM_EXPRESSION_BIND_DROPPED",
            format!("{n} expression morph bind(s) point at a node without that morph target; dropped"),
        );
    }
    if !cx.duplicates.is_empty() {
        let d = cx.duplicates.join(", ");
        cx.note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VRM_EXPRESSION_DUPLICATE", format!("expression name(s) used twice, the first kept: {d}"));
    }
    if cx.material_binds > 0 {
        let n = cx.material_binds;
        cx.note(
            RIG_CAT_CONVERTED,
            RIG_SEV_LOW,
            "VRM_EXPRESSION_MATERIAL_BINDS_KEPT",
            format!("{n} expression(s) with material color / texture transform binds: the IR has no material expressions, so the binds are kept in vrm:expressions and written back by the glTF/VRM exporter"),
        );
    }
    let mut rig = Map::new();
    if !cx.bones.is_empty() {
        rig.insert("bones".into(), Value::Array(std::mem::take(&mut cx.bones)));
    }
    if !cx.exprs.is_empty() {
        rig.insert("rig".into(), json!({ "expressions": std::mem::take(&mut cx.exprs) }));
    }
    if !rig.is_empty() {
        rig.insert("schema".into(), "bonewrite.rig/1".into());
        cx.out.rig = Some(Value::Object(rig));
    }
    if !cx.expr_bag.is_empty() {
        let b = std::mem::take(&mut cx.expr_bag);
        cx.keep("vrm:expressions", Value::Object(b));
    }
    cx.out
}

fn vrm1(cx: &mut Ctx, v: Value) {
    let Value::Object(mut o) = v else {
        cx.note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VRM_INVALID", "VRMC_vrm is not a JSON object; dropped".into());
        return;
    };
    match o.get("specVersion").and_then(Value::as_str) {
        Some("1.0") => {}
        other => cx.note(RIG_CAT_WARNING, RIG_SEV_LOW, "VRM_SPEC_VERSION", format!("VRMC_vrm specVersion {other:?} is not \"1.0\"; read as 1.0")),
    }
    if cx.refs.v3 {
        // Humanoid → standard_map["humanoid"]; non-joint targets stay in the bag.
        let bones = o.get_mut("humanoid").and_then(|h| h.as_object_mut()).and_then(|h| h.remove("humanBones"));
        let mut leftover = Map::new();
        let mut props = 0usize;
        if let Some(Value::Object(hb)) = bones {
            for (name, entry) in hb {
                let node = entry.get("node").and_then(Value::as_u64);
                if cx.human_bone(&name, node) {
                    props += usize::from(entry.as_object().is_some_and(|e| e.keys().any(|k| k != "node")));
                } else {
                    leftover.insert(name, entry);
                }
            }
        }
        if props > 0 {
            cx.note(RIG_CAT_DROPPED, RIG_SEV_LOW, "VRM_HUMANOID_PROPS_DROPPED", format!("{props} humanoid bone entr(ies) carry extensions/extras; dropped"));
        }
        if !leftover.is_empty() {
            let names: Vec<&str> = leftover.keys().map(String::as_str).collect();
            let msg = format!("humanoid bone(s) {} point at nodes that are not (free) skin joints; kept unmapped in vrm:VRMC_vrm", names.join(", "));
            cx.note(RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "VRM_HUMANOID_NOT_JOINT", msg);
            if let Some(Value::Object(h)) = o.get_mut("humanoid") {
                h.insert("humanBones".into(), Value::Object(leftover));
            }
        }
        if o.get("humanoid").and_then(Value::as_object).is_some_and(Map::is_empty) {
            o.remove("humanoid");
        }
        // Expressions → IR expressions; material binds stay in the bag.
        if let Some(Value::Object(ex)) = o.remove("expressions") {
            for group in ["preset", "custom"] {
                let Some(Value::Object(g)) = ex.get(group) else {
                    continue;
                };
                for (name, e) in g {
                    let Some(e) = e.as_object() else { continue };
                    let preset = (group == "preset").then_some(name.as_str());
                    let mut morphs = Vec::new();
                    for b in e.get("morphTargetBinds").and_then(Value::as_array).into_iter().flatten() {
                        let node = b.get("node").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
                        let w = b.get("weight").and_then(Value::as_f64).unwrap_or(1.0);
                        match cx.morph(node, b.get("index").and_then(Value::as_u64), w) {
                            Some(m) => morphs.push(m),
                            None => cx.binds_dropped += 1,
                        }
                    }
                    let ov = [override_of(e, "overrideBlink"), override_of(e, "overrideLookAt"), override_of(e, "overrideMouth")];
                    let binary = e.get("isBinary").and_then(Value::as_bool).unwrap_or(false);
                    if !cx.expression(name, preset, morphs, binary, ov) {
                        continue;
                    }
                    let mut rest: Map<String, Value> = e
                        .iter()
                        .filter(|(k, _)| !matches!(k.as_str(), "morphTargetBinds" | "isBinary" | "overrideBlink" | "overrideLookAt" | "overrideMouth"))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let non_empty = |k: &str| rest.get(k).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                    if non_empty("materialColorBinds") || non_empty("textureTransformBinds") {
                        cx.material_binds += 1;
                    }
                    if !rest.is_empty() {
                        let mut r = Value::Object(std::mem::take(&mut rest));
                        mark(&mut r, "materialColorBinds.*.material", "material");
                        mark(&mut r, "textureTransformBinds.*.material", "material");
                        cx.expr_bag.insert(name.clone(), r);
                    }
                }
            }
        }
    }
    let mut v = Value::Object(o);
    mark(&mut v, "meta.thumbnailImage", "image");
    mark(&mut v, "firstPerson.meshAnnotations.*.node", "node");
    mark(&mut v, "humanoid.humanBones.*.node", "node");
    mark(&mut v, "expressions.*.*.morphTargetBinds.*.node", "node");
    mark(&mut v, "expressions.*.*.materialColorBinds.*.material", "material");
    mark(&mut v, "expressions.*.*.textureTransformBinds.*.material", "material");
    cx.keep("vrm:VRMC_vrm", v);
}

fn vrm0(cx: &mut Ctx, v: Value, has1: bool) {
    let Value::Object(mut o) = v else {
        cx.note(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "VRM_INVALID", "VRM (0.x) is not a JSON object; dropped".into());
        return;
    };
    cx.note(
        RIG_CAT_CONVERTED,
        RIG_SEV_MEDIUM,
        "VRM_LEGACY_0X",
        "VRM 0.x model: humanoid bones and blend shape groups mapped to VRM 1.0 names (UniVRM migration rules); the model is not rotated, so it still faces -Z as stored. A .vrm (VRM 1.0) export needs it turned 180 degrees about Y and VRM 1.0 meta".into(),
    );
    if cx.refs.v3 && !has1 {
        let mut leftover = Vec::new();
        let mut props = 0usize;
        if let Some(Value::Array(hb)) = o.get_mut("humanoid").and_then(Value::as_object_mut).and_then(|h| h.remove("humanBones")) {
            for entry in hb {
                let Some(name) = entry.get("bone").and_then(Value::as_str).map(bone_from_vrm0) else {
                    leftover.push(entry);
                    continue;
                };
                if cx.human_bone(&name, entry.get("node").and_then(Value::as_u64)) {
                    let trivial = entry.as_object().is_some_and(|e| {
                        e.iter().all(|(k, x)| match k.as_str() {
                            "bone" | "node" => true,
                            "useDefaultValues" => x.as_bool() != Some(false),
                            "axisLength" => x.as_f64().is_none_or(|l| l == 0.0),
                            "min" | "max" | "center" => ["x", "y", "z"].iter().all(|c| x.get(c).and_then(Value::as_f64).is_none_or(|v| v == 0.0)),
                            _ => false,
                        })
                    });
                    props += usize::from(!trivial);
                } else {
                    leftover.push(entry);
                }
            }
        }
        if props > 0 {
            cx.note(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "VRM_HUMANOID_PROPS_DROPPED",
                format!("{props} VRM 0.x humanoid bone entr(ies) with custom limits (useDefaultValues false, min/max/center/axisLength); dropped"),
            );
        }
        if !leftover.is_empty() {
            let msg = format!("{} VRM 0.x humanoid bone(s) point at nodes that are not (free) skin joints; kept unmapped in vrm:VRM0", leftover.len());
            cx.note(RIG_CAT_CONVERTED, RIG_SEV_MEDIUM, "VRM_HUMANOID_NOT_JOINT", msg);
            if let Some(Value::Object(h)) = o.get_mut("humanoid") {
                h.insert("humanBones".into(), Value::Array(leftover));
            }
        }
        let groups = o.get_mut("blendShapeMaster").and_then(Value::as_object_mut).and_then(|b| b.remove("blendShapeGroups"));
        for (k, g) in groups.and_then(|g| if let Value::Array(a) = g { Some(a) } else { None }).into_iter().flatten().enumerate() {
            let Some(g) = g.as_object() else { continue };
            let gname = g.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map_or_else(|| format!("expression_{k}"), str::to_string);
            let raw = g.get("presetName").and_then(Value::as_str).unwrap_or("unknown");
            let key = if raw.eq_ignore_ascii_case("unknown") || raw.is_empty() { gname.to_lowercase() } else { raw.to_lowercase() };
            let preset = preset_from_vrm0(&key);
            let name = preset.map_or_else(|| gname.clone(), str::to_string);
            let mut morphs = Vec::new();
            for b in g.get("binds").and_then(Value::as_array).into_iter().flatten() {
                let node = b.get("mesh").and_then(Value::as_u64).and_then(|m| cx.refs.mesh_node.get(m as usize).copied().flatten());
                let w = b.get("weight").and_then(Value::as_f64).unwrap_or(100.0) * 0.01;
                match cx.morph(node, b.get("index").and_then(Value::as_u64), w) {
                    Some(m) => morphs.push(m),
                    None => cx.binds_dropped += 1,
                }
            }
            let binary = g.get("isBinary").and_then(Value::as_bool).unwrap_or(false);
            if !cx.expression(&name, preset, morphs, binary, ["none"; 3]) {
                continue;
            }
            let mut v0 = Map::new();
            v0.insert("name".into(), gname.into());
            v0.insert("presetName".into(), raw.into());
            if let Some(mv) = g.get("materialValues").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                cx.material_binds += 1;
                v0.insert("materialValues".into(), Value::Array(mv.clone()));
            }
            for (gk, gv) in g {
                if !matches!(gk.as_str(), "name" | "presetName" | "binds" | "materialValues" | "isBinary") {
                    v0.insert(gk.clone(), gv.clone());
                }
            }
            cx.expr_bag.insert(name, json!({ "vrm0": v0 }));
        }
        if o.get("blendShapeMaster").and_then(Value::as_object).is_some_and(Map::is_empty) {
            o.remove("blendShapeMaster");
        }
    }
    let mut v = Value::Object(o);
    mark(&mut v, "meta.texture", "texture");
    mark(&mut v, "humanoid.humanBones.*.node", "node");
    mark(&mut v, "firstPerson.firstPersonBone", "node");
    mark(&mut v, "firstPerson.meshAnnotations.*.mesh", "mesh");
    mark(&mut v, "blendShapeMaster.blendShapeGroups.*.binds.*.mesh", "mesh");
    mark(&mut v, "secondaryAnimation.boneGroups.*.bones.*", "node");
    mark(&mut v, "secondaryAnimation.boneGroups.*.center", "node");
    mark(&mut v, "secondaryAnimation.colliderGroups.*.node", "node");
    mark(&mut v, "materialProperties.*.textureProperties.*", "texture");
    cx.keep("vrm:VRM0", v);
}

/// Node-level extensions: `VRMC_node_constraint` sources become symbolic.
pub(crate) fn mark_node_extensions(e: &mut Value) {
    for k in ["roll", "aim", "rotation"] {
        mark(e, &format!("VRMC_node_constraint.constraint.{k}.source"), "node");
    }
}

/// Root extensions that cannot hold glTF node indices: no warning when the
/// node order changes.
pub(crate) const NODE_FREE_ROOT_EXTENSIONS: [&str; 4] = ["KHR_lights_punctual", "KHR_materials_variants", "KHR_xmp_json_ld", "EXT_lights_image_based"];

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn thumb_names_follow_univrm_migration() {
        assert_eq!(bone_from_vrm0("leftThumbProximal"), "leftThumbMetacarpal");
        assert_eq!(bone_from_vrm0("rightThumbIntermediate"), "rightThumbProximal");
        assert_eq!(bone_from_vrm0("leftThumbDistal"), "leftThumbDistal");
        assert_eq!(bone_from_vrm0("leftIndexProximal"), "leftIndexProximal");
        for b in human_bones() {
            assert_eq!(bone_from_vrm0(&bone_to_vrm0(&b.name)), b.name);
        }
    }

    #[test]
    fn bone_table_has_55_bones_and_15_required() {
        let t = human_bones();
        assert_eq!(t.len(), 55);
        assert_eq!(t.iter().filter(|b| b.required).count(), 15);
        let names: BTreeSet<&str> = t.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names.len(), 55);
        assert!(t.iter().all(|b| b.parent.as_deref().is_none_or(|p| names.contains(p))));
    }

    #[test]
    fn presets_round_trip_except_surprised() {
        for p in PRESETS {
            match preset_to_vrm0(p) {
                Some(o) => assert_eq!(preset_from_vrm0(o), Some(p)),
                None => assert_eq!(p, "surprised"),
            }
        }
    }

    #[test]
    fn resolver_drops_the_smallest_entry() {
        let mut v = json!({
            "springs": [{ "joints": [{ "node": { "$bw": "x", "ok": 1 } }, { "node": { "$bw": "x", "ok": 0 } }], "center": { "$bw": "x", "ok": 0 } }],
            "humanBones": { "hips": { "node": { "$bw": "x", "ok": 0 } }, "spine": { "node": { "$bw": "x", "ok": 2 } } },
            "extras": { "keep": { "$bw": "x", "ok": 0 } },
        });
        let mut f = |m: &Map<String, Value>| match m["ok"].as_u64() {
            Some(0) | None => Err("missing".to_string()),
            Some(n) => Ok(json!(n)),
        };
        let mut r = Resolver::new(&mut f);
        assert!(r.run(&mut v, "x"));
        assert_eq!(v["springs"][0]["joints"], json!([{ "node": 1 }]));
        assert!(v["springs"][0].get("center").is_none());
        assert_eq!(v["humanBones"], json!({ "spine": { "node": 2 } }));
        assert_eq!(v["extras"]["keep"]["$bw"], "x");
        assert_eq!(r.dropped.len(), 3, "{:?}", r.dropped);
    }
}
