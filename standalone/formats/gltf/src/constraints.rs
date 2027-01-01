//! Constraints, opaque constraint records and rig attributes in glTF
//! (ADR-0056).
//!
//! * Exact copy: scene `extras.bonewrite.rig` holds every constraint, opaque
//!   constraint record and attribute of the rig data, in the
//!   `bonewrite.rig/1` forms (`docs/RIG_DATA_JSON.md`). Bone and node
//!   references are rewritten as `{"gltf_node": index, "name": node name}`
//!   in the numbering of the written file (a node target keeps
//!   `"kind": "node"`). The importer maps them back by index; when the node
//!   at that index has another name (a tool renumbered the nodes), by the
//!   unique node of that name.
//! * Interop: aim and rotation-only copy-transform constraints are also
//!   written as `VRMC_node_constraint` 1.0 on the owner bone's node (export
//!   option `vrm_node_constraints`), and imported `VRMC_node_constraint` aim
//!   and rotation constraints become IR constraints. A constraint written
//!   that way carries `extras.bonewrite.constraint` (its id), so a re-import
//!   that also reads the exact copy does not import it twice.

use crate::write::Issue;
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};

pub(crate) const SCHEMA: &str = "bonewrite.rig/1";
pub(crate) const VRMC: &str = "VRMC_node_constraint";
/// Constraint property with the `VRMC_node_constraint` fields the IR has no
/// field for (spec version, names, extensions, extras), written back on export.
pub(crate) const VRM_PROP: &str = "vrm:node_constraint";
const AXES: [(&str, [f64; 3]); 6] = [
    ("PositiveX", [1.0, 0.0, 0.0]),
    ("NegativeX", [-1.0, 0.0, 0.0]),
    ("PositiveY", [0.0, 1.0, 0.0]),
    ("NegativeY", [0.0, -1.0, 0.0]),
    ("PositiveZ", [0.0, 0.0, 1.0]),
    ("NegativeZ", [0.0, 0.0, -1.0]),
];
/// Most constraint names listed in one report message.
const MAX_NAMES: usize = 8;

fn issue(category: u32, severity: u32, code: &'static str, message: String) -> Issue {
    Issue { category, severity, code, message }
}

fn arr<'v>(v: Option<&'v Value>, k: &str) -> &'v [Value] {
    v.and_then(|v| v.get(k)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn idx(o: &Map<String, Value>, k: &str) -> Option<usize> {
    o.get(k).and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok())
}

fn names_list(v: &[String]) -> String {
    let mut s = v.iter().take(MAX_NAMES).map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ");
    if v.len() > MAX_NAMES {
        s.push_str(&format!(" and {} more", v.len() - MAX_NAMES));
    }
    s
}

fn constraint_name(c: &Value) -> String {
    c.get("name").and_then(Value::as_str).unwrap_or_default().to_string()
}

// ------------------------------------------------------------------ export

/// Which constraints the writer also writes as `VRMC_node_constraint`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum VrmcPolicy {
    /// Every mappable constraint (`.vrm` default, or the option set to true).
    All,
    /// Only constraints read from `VRMC_node_constraint` (`.glb` / `.gltf` default).
    FromVrm,
    /// None (the option set to false).
    Off,
}

impl VrmcPolicy {
    pub fn new(option: Option<bool>, vrm: bool) -> Self {
        match option {
            Some(true) => Self::All,
            Some(false) => Self::Off,
            None if vrm => Self::All,
            None => Self::FromVrm,
        }
    }
}

/// Where the rig's references land in the written glTF.
pub(crate) struct GlLayout<'a> {
    /// First glTF node of each skeleton's bones.
    pub bone_base: &'a [usize],
    /// Bone count of each skeleton.
    pub bone_counts: &'a [usize],
    /// IR nodes are glTF nodes `0..node_count` (index = handle).
    pub node_count: usize,
}

impl GlLayout<'_> {
    fn bone(&self, s: usize, b: usize) -> Option<usize> {
        (b < *self.bone_counts.get(s)?).then(|| self.bone_base[s] + b)
    }

    /// The glTF node of an ABI reference object (bone, node target, owner).
    fn of(&self, o: &Map<String, Value>) -> Option<Option<usize>> {
        if let (Some(s), Some(b)) = (idx(o, "skeleton"), idx(o, "bone")) {
            return Some(self.bone(s, b));
        }
        if o.get("kind").and_then(Value::as_str) == Some("node") {
            return Some(idx(o, "node").filter(|&h| h < self.node_count));
        }
        None
    }
}

fn node_name(gl_nodes: &[Value], g: usize) -> String {
    gl_nodes.get(g).and_then(|n| n.get("name")).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// ABI references → `{"gltf_node", "name"}`, outside `properties`.
fn encode(v: &mut Value, lay: &GlLayout, gl_nodes: &[Value]) -> Result<(), String> {
    match v {
        Value::Object(o) => {
            if let Some(g) = lay.of(o) {
                let g = g.ok_or_else(|| format!("reference {} is not written", Value::Object(o.clone())))?;
                for k in ["skeleton", "bone", "node"] {
                    o.remove(k);
                }
                o.insert("gltf_node".into(), g.into());
                o.insert("name".into(), node_name(gl_nodes, g).into());
                return Ok(());
            }
            for (k, x) in o.iter_mut() {
                if k != "properties" {
                    encode(x, lay, gl_nodes)?;
                }
            }
            Ok(())
        }
        Value::Array(a) => a.iter_mut().try_for_each(|x| encode(x, lay, gl_nodes)),
        _ => Ok(()),
    }
}

/// The glTF node of a bone or node target.
fn target_node(t: &Value, lay: &GlLayout) -> Option<usize> {
    let o = t.as_object()?;
    match o.get("kind").and_then(Value::as_str)? {
        "bone" | "node" => lay.of(o).flatten(),
        _ => None,
    }
}

/// `(owner glTF node, VRMC_node_constraint object)` of one constraint, or why not.
fn vrmc_of(c: &Value, lay: &GlLayout) -> Result<(usize, Value), &'static str> {
    if !c.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return Err("disabled");
    }
    let owner = c.get("owner").and_then(Value::as_object).and_then(|o| lay.of(o)).flatten().ok_or("owner not written")?;
    let k = c.get("kind").ok_or("no kind")?;
    let (ty, source, axis) = match k.get("type").and_then(Value::as_str) {
        Some("aim") => {
            if k.get("up_target").is_some_and(|u| !u.is_null()) {
                return Err("aim with an up target (VRM aim has no up vector)");
            }
            let a: Vec<f64> = arr(Some(k), "aim_axis").iter().filter_map(Value::as_f64).collect();
            let a = if k.get("aim_axis").is_none() { vec![0.0, 1.0, 0.0] } else { a };
            let axis =
                AXES.iter().find(|(_, v)| v.iter().zip(&a).all(|(x, y)| (x - y).abs() < 1e-9) && a.len() == 3).ok_or("aim axis not a coordinate axis")?;
            ("aim", k.get("target"), Some(axis.0))
        }
        Some("copy_transform") => {
            let flag = |f: &str, d: bool| k.get(f).and_then(Value::as_bool).unwrap_or(d);
            if !(flag("rotation", true) && !flag("location", true) && !flag("scale", false)) {
                return Err("copy transform of location or scale");
            }
            ("rotation", k.get("source"), None)
        }
        _ => return Err("kind has no VRMC_node_constraint equivalent"),
    };
    let source = source.and_then(|t| target_node(t, lay)).ok_or("target is a point or not written")?;
    if source == owner {
        return Err("source is the constrained node");
    }
    let stored = c.get("properties").and_then(|p| p.get(VRM_PROP)).and_then(Value::as_object).cloned().unwrap_or_default();
    let mut inner = stored.get("constraint").and_then(Value::as_object).cloned().unwrap_or_default();
    for f in ["source", "weight", "aimAxis", "rollAxis"] {
        inner.remove(f);
    }
    let id = c.get("id").cloned().unwrap_or(Value::Null);
    match inner.get_mut("extras") {
        None => {
            inner.insert("extras".into(), json!({ "bonewrite": { "constraint": id } }));
        }
        Some(Value::Object(x)) => {
            x.insert("bonewrite".into(), json!({ "constraint": id }));
        }
        Some(_) => return Err("its kept VRM extras are not an object"),
    }
    inner.insert("source".into(), source.into());
    inner.insert("weight".into(), c.get("influence").and_then(Value::as_f64).unwrap_or(1.0).clamp(0.0, 1.0).into());
    if let Some(a) = axis {
        inner.insert("aimAxis".into(), a.into());
    }
    let mut ext = Map::new();
    ext.insert("specVersion".into(), stored.get("specVersion").cloned().unwrap_or_else(|| "1.0".into()));
    ext.insert("constraint".into(), json!({ ty: inner }));
    for f in ["extensions", "extras"] {
        if let Some(x) = stored.get(f) {
            ext.insert(f.into(), x.clone());
        }
    }
    Ok((owner, Value::Object(ext)))
}

/// Writes the rig's constraints: `VRMC_node_constraint` on the nodes in
/// `gl_nodes` (by `policy`), and returns the scene `extras.bonewrite.rig`
/// value with every constraint, opaque record and attribute.
pub(crate) fn export(rig: &Value, gl_nodes: &mut [Value], lay: &GlLayout, policy: VrmcPolicy) -> (Option<Value>, Vec<Issue>) {
    let mut issues = Vec::new();
    let r = rig.get("rig");
    let (cons, opaque, attrs) = (arr(r, "constraints"), arr(r, "opaque_constraints"), arr(r, "attributes"));
    // Bone records ride along in the same copy: a rig with tagged bones but
    // no constraints must still write it (run 18: the muscle transplant's
    // muscle/ease tags vanished once her old IK constraints were removed).
    let filled = |b: &Value, k: &str| match b.get(k) {
        None | Some(Value::Null) => false,
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::String(s)) => s != "none",
        Some(_) => true,
    };
    let bone_data = arr(Some(rig), "bones").iter().any(|b| ["semantic_tags", "standard_map", "side", "limits", "envelope"].iter().any(|k| filled(b, k)));
    if cons.is_empty() && opaque.is_empty() && attrs.is_empty() && !bone_data {
        return (None, issues);
    }
    let mut written = Vec::with_capacity(cons.len());
    let mut unwritten = Vec::new();
    for c in cons {
        let mut e = c.clone();
        match encode(&mut e, lay, gl_nodes) {
            Ok(()) => written.push((c, e)),
            Err(why) => unwritten.push(format!("'{}' ({why})", constraint_name(c))),
        }
    }
    if !unwritten.is_empty() {
        issues.push(issue(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "GLTF_CONSTRAINT_REF_UNRESOLVED",
            format!("{} constraint(s) not written, a reference has no glTF node: {}", unwritten.len(), unwritten.join(", ")),
        ));
    }

    let mut extras_only: Vec<String> = Vec::new();
    let mut approximated: Vec<String> = Vec::new();
    for (c, _) in &written {
        let from_vrm = c.get("properties").and_then(|p| p.get(VRM_PROP)).is_some();
        let wanted = match policy {
            VrmcPolicy::All => true,
            VrmcPolicy::FromVrm => from_vrm,
            VrmcPolicy::Off => false,
        };
        let name = constraint_name(c);
        if !wanted {
            extras_only.push(name);
            continue;
        }
        match vrmc_of(c, lay) {
            Ok((g, ext)) => {
                let Some(node) = gl_nodes.get_mut(g).and_then(Value::as_object_mut) else {
                    extras_only.push(name);
                    continue;
                };
                let exts = node.entry("extensions").or_insert_with(|| Value::Object(Map::new()));
                match exts.as_object_mut() {
                    Some(m) if !m.contains_key(VRMC) => {
                        m.insert(VRMC.into(), ext);
                        if !from_vrm {
                            approximated.push(name);
                        }
                    }
                    // VRM allows one constraint per node; a kept one (a roll
                    // constraint, or an earlier constraint here) wins.
                    _ => extras_only.push(format!("{name} (its node already has a VRMC_node_constraint)")),
                }
            }
            Err(why) => extras_only.push(format!("{name} ({why})")),
        }
    }
    if !extras_only.is_empty() || !opaque.is_empty() {
        let mut what = Vec::new();
        if !extras_only.is_empty() {
            what.push(format!("{} constraint(s): {}", extras_only.len(), names_list(&extras_only)));
        }
        if !opaque.is_empty() {
            what.push(format!("{} opaque constraint record(s)", opaque.len()));
        }
        let hint = if policy == VrmcPolicy::Off {
            ""
        } else {
            " (VRMC_node_constraint carries only enabled aim constraints along a coordinate axis without up target, and rotation-only copy-transform constraints, one per node)"
        };
        issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_MEDIUM,
            "GLTF_CONSTRAINT_EXTRAS_ONLY",
            format!("{} stored only in scene extras.bonewrite.rig: Bonewrite reads them back exactly, other tools ignore them{hint}", what.join(" and ")),
        ));
    }
    if !approximated.is_empty() {
        issues.push(issue(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "GLTF_VRM_CONSTRAINT_APPROXIMATED",
            format!(
                "{} constraint(s) also written as VRMC_node_constraint, which differs from the IR solver (VRM aim keeps no up axis; VRM rotation copies the source's rotation relative to its rest pose, not its world rotation): {}",
                approximated.len(),
                names_list(&approximated)
            ),
        ));
    }
    if !attrs.is_empty() {
        issues.push(issue(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "GLTF_ATTRIBUTES_IN_EXTRAS",
            format!("{} rig attribute(s) stored in scene extras.bonewrite.rig (glTF has no rig attributes)", attrs.len()),
        ));
    }

    let mut out = Map::new();
    out.insert("schema".into(), SCHEMA.into());
    let mut put = |k: &str, v: Vec<Value>| {
        if !v.is_empty() {
            out.insert(k.into(), Value::Array(v));
        }
    };
    put("constraints", written.into_iter().map(|(_, e)| e).collect());
    put("opaque_constraints", opaque.to_vec());
    put("attributes", attrs.to_vec());
    // Bone records (side, semantic_tags, standard_map, limits, ...) ride along
    // so tags survive the round trip; the host re-applies them on import.
    // The host's records name bones by IR index; the importer numbers bones
    // its own way, so each record (and its symmetry partner) names its glTF
    // node instead, like constraint references (v1.11.5 wrote raw indices:
    // a ribcage file's "ribcage" tags landed on the arm bones on import).
    if let Some(bones) = rig.get("bones").and_then(Value::as_array) {
        let mut list = Vec::with_capacity(bones.len());
        for b in bones {
            let Some(o) = b.as_object() else { continue };
            let (Some(s), Some(bi)) = (idx(o, "skeleton"), idx(o, "bone")) else { continue };
            let Some(g) = lay.bone(s, bi) else { continue };
            let mut e = o.clone();
            e.remove("skeleton");
            e.remove("bone");
            e.insert("gltf_node".into(), g.into());
            e.insert("name".into(), node_name(gl_nodes, g).into());
            if let Some(p) = e.get("symmetry_partner").and_then(Value::as_u64) {
                let pv = lay.bone(s, p as usize).map_or(Value::Null, |pg| json!({ "gltf_node": pg, "name": node_name(gl_nodes, pg) }));
                e.insert("symmetry_partner".into(), pv);
            }
            list.push(Value::Object(e));
        }
        out.insert("bones".into(), Value::Array(list));
    }
    (Some(Value::Object(out)), issues)
}

/// One bone record of scene extras.bonewrite.rig in ABI form (importer bone
/// indices), or `None` when its bone was not imported. `legacy` maps a raw
/// `(skeleton, bone)` pair of a v1.11.5-or-older record (the writer's IR
/// index) to its glTF node.
fn decode_bone(b: &Value, lk: &Lookup, legacy: &dyn Fn(usize, usize) -> Option<usize>) -> Option<Value> {
    let o = b.as_object()?;
    let mut e = o.clone();
    let at = |g: Option<usize>, name: Option<&str>| -> Option<(i32, u32)> {
        match name {
            Some(n) => {
                let m = lk.resolve(g, n, false)?;
                Some((m.get("skeleton")?.as_i64()? as i32, m.get("bone")?.as_u64()? as u32))
            }
            None => lk.bone.get(g?).copied().flatten(),
        }
    };
    let (s, bi) = if o.contains_key("gltf_node") {
        let sb = at(idx(o, "gltf_node"), o.get("name").and_then(Value::as_str))?;
        e.remove("gltf_node");
        e.remove("name");
        match e.get("symmetry_partner").and_then(Value::as_object) {
            Some(p) => {
                let pb = at(idx(p, "gltf_node"), p.get("name").and_then(Value::as_str)).filter(|pb| pb.0 == sb.0);
                e.insert("symmetry_partner".into(), pb.map_or(Value::Null, |pb| pb.1.into()));
            }
            None => {
                e.insert("symmetry_partner".into(), Value::Null);
            }
        }
        sb
    } else {
        let sb = at(legacy(idx(o, "skeleton")?, idx(o, "bone")?), None)?;
        if let Some(p) = e.get("symmetry_partner").and_then(Value::as_u64) {
            let pb = at(legacy(idx(o, "skeleton")?, p as usize), None).filter(|pb| pb.0 == sb.0);
            e.insert("symmetry_partner".into(), pb.map_or(Value::Null, |pb| pb.1.into()));
        }
        sb
    };
    e.insert("skeleton".into(), s.into());
    e.insert("bone".into(), bi.into());
    Some(Value::Object(e))
}

// ------------------------------------------------------------------ import

/// What the importer knows per glTF node.
pub(crate) struct Lookup<'a> {
    /// (skeleton handle, bone index) when the node is a joint.
    pub bone: &'a [Option<(i32, u32)>],
    /// IR node handle when the node is an IR node.
    pub node: &'a [Option<i32>],
    /// glTF node names (`""` when unnamed).
    pub names: &'a [String],
}

impl Lookup<'_> {
    /// The ABI fields of the node `g` named `name`; by unique name when the
    /// node at `g` is not of that kind or has another name.
    fn resolve(&self, g: Option<usize>, name: &str, want_node: bool) -> Option<Map<String, Value>> {
        let fits = |i: usize| if want_node { self.node.get(i).copied().flatten().is_some() } else { self.bone.get(i).copied().flatten().is_some() };
        let at = g.filter(|&i| fits(i) && self.names.get(i).is_some_and(|n| n == name));
        let at = at.or_else(|| {
            let mut hits = (0..self.names.len()).filter(|&i| fits(i) && self.names[i] == name);
            let first = hits.next();
            if hits.next().is_some() { None } else { first }
        })?;
        let mut m = Map::new();
        if want_node {
            m.insert("node".into(), self.node[at]?.into());
        } else {
            let (s, b) = self.bone[at]?;
            m.insert("skeleton".into(), s.into());
            m.insert("bone".into(), b.into());
        }
        Some(m)
    }

    fn target(&self, g: usize) -> Option<Value> {
        if let Some((s, b)) = self.bone.get(g).copied().flatten() {
            return Some(json!({ "kind": "bone", "skeleton": s, "bone": b }));
        }
        self.node.get(g).copied().flatten().map(|h| json!({ "kind": "node", "node": h }))
    }
}

/// `{"gltf_node", "name"}` → ABI references, outside `properties`.
fn decode(v: &mut Value, lk: &Lookup) -> Result<(), String> {
    match v {
        Value::Object(o) => {
            if o.contains_key("gltf_node") {
                let g = idx(o, "gltf_node");
                let name = o.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                let want_node = o.get("kind").and_then(Value::as_str) == Some("node");
                let m = lk.resolve(g, &name, want_node).ok_or_else(|| {
                    let at = g.map_or_else(|| "?".to_string(), |g| g.to_string());
                    format!("glTF node {at} '{name}' is not an imported {}", if want_node { "node" } else { "bone" })
                })?;
                o.remove("gltf_node");
                o.remove("name");
                o.extend(m);
                return Ok(());
            }
            for (k, x) in o.iter_mut() {
                if k != "properties" {
                    decode(x, lk)?;
                }
            }
            Ok(())
        }
        Value::Array(a) => a.iter_mut().try_for_each(|x| decode(x, lk)),
        _ => Ok(()),
    }
}

/// The `rig` part of a `bonewrite.rig/1` document, read from scene extras.
#[derive(Default)]
pub(crate) struct Read {
    pub constraints: Vec<Value>,
    pub opaque: Vec<Value>,
    pub attributes: Vec<Value>,
    /// Per-bone records (side, semantic_tags, standard_map, limits, ...) from
    /// the source rig copy; re-applied on import so tags survive the trip.
    pub bones: Vec<Value>,
    /// The extras held a rig copy (its lists replace the scene's).
    pub present: bool,
    /// (category, severity, code, message)
    pub notes: Vec<(u32, u32, &'static str, String)>,
}

impl Read {
    /// Next free constraint id.
    pub fn next_id(&self) -> u64 {
        self.constraints.iter().filter_map(|c| c.get("id").and_then(Value::as_u64)).max().map_or(0, |m| m + 1)
    }

    /// The `set_rig_json` document, or `None` when there is nothing to set.
    pub fn document(&self) -> Option<Value> {
        let mut rig = Map::new();
        if self.present {
            rig.insert("opaque_constraints".into(), Value::Array(self.opaque.clone()));
            rig.insert("attributes".into(), Value::Array(self.attributes.clone()));
        }
        if self.present || !self.constraints.is_empty() {
            rig.insert("constraints".into(), Value::Array(self.constraints.clone()));
        }
        let mut doc = Map::new();
        if self.present || !self.constraints.is_empty() || !self.bones.is_empty() {
            doc.insert("schema".into(), Value::from(SCHEMA));
            if !self.bones.is_empty() {
                doc.insert("bones".into(), Value::Array(self.bones.clone()));
            }
            doc.insert("rig".into(), Value::Object(rig));
        }
        (!doc.is_empty()).then(|| Value::Object(doc))
    }
}

/// Number of constraints, opaque records and attributes in a rig copy.
pub(crate) fn arr_len(v: &Value) -> usize {
    ["constraints", "opaque_constraints", "attributes"].iter().map(|k| arr(Some(v), k).len()).sum()
}

/// Reads scene `extras.bonewrite.rig`.
pub(crate) fn import_extras(v: &Value, lk: &Lookup) -> Read {
    let mut out = Read { present: true, ..Read::default() };
    if v.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        out.present = false;
        out.notes.push((
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "GLTF_RIG_EXTRAS_UNSUPPORTED",
            format!(
                "scene extras.bonewrite.rig has schema {} (this importer reads {SCHEMA}); not imported",
                v.get("schema").map_or_else(|| "none".to_string(), Value::to_string)
            ),
        ));
        return out;
    }
    let mut unresolved = Vec::new();
    for c in arr(Some(v), "constraints") {
        let mut d = c.clone();
        match decode(&mut d, lk) {
            Ok(()) => out.constraints.push(d),
            Err(why) => {
                unresolved.push(format!("'{}' ({why})", constraint_name(c)));
                out.opaque.push(c.clone());
            }
        }
    }
    if !unresolved.is_empty() {
        out.notes.push((
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "GLTF_CONSTRAINT_REF_UNRESOLVED",
            format!(
                "{} constraint(s) from scene extras.bonewrite.rig kept as opaque constraint records, a reference names no imported node: {}",
                unresolved.len(),
                unresolved.join(", ")
            ),
        ));
    }
    out.opaque.extend(arr(Some(v), "opaque_constraints").iter().cloned());
    out.attributes = arr(Some(v), "attributes").to_vec();
    // Older records name (writer skeleton, writer bone index). The writer laid
    // each skeleton's bones out contiguously, in skeleton order, after the IR
    // nodes: the runs of joint nodes (split where the imported skeleton
    // changes) are the writer's skeletons, and bone b is node run_start + b.
    let mut runs: Vec<(usize, usize)> = Vec::new(); // (first node, len)
    let mut last: Option<(usize, i32)> = None;
    for (g, sb) in lk.bone.iter().enumerate() {
        let Some((s, _)) = sb else { continue };
        match (last, runs.last_mut()) {
            (Some((pg, ps)), Some(r)) if pg + 1 == g && ps == *s => r.1 += 1,
            _ => runs.push((g, 1)),
        }
        last = Some((g, *s));
    }
    let legacy = |s: usize, b: usize| runs.get(s).filter(|r| b < r.1).map(|r| r.0 + b);
    let mut lost = 0usize;
    for b in arr(Some(v), "bones") {
        match decode_bone(b, lk, &legacy) {
            Some(d) => out.bones.push(d),
            None => lost += 1,
        }
    }
    if lost > 0 {
        out.notes.push((RIG_CAT_DROPPED, RIG_SEV_LOW, "GLTF_BONE_RECORD_UNRESOLVED", format!("{lost} bone record(s) in scene extras.bonewrite.rig name no imported bone; not applied")));
    }
    out
}

/// What became of one node's `VRMC_node_constraint`.
pub(crate) enum Vrmc {
    /// Kept on the node in the extension bag (roll, or not mappable).
    Keep,
    /// Written by Bonewrite next to an exact copy in the scene extras: dropped here.
    Duplicate,
    /// Mapped to this IR constraint (ABI form).
    Mapped(Value),
}

/// Maps the raw `VRMC_node_constraint` of node extensions `ext` (glTF
/// indices) on the bone `owner`.
pub(crate) fn import_vrmc(ext: &Map<String, Value>, owner: (i32, u32), owner_name: &str, lk: &Lookup, id: u64, have_extras: bool) -> Vrmc {
    let Some(vc) = ext.get(VRMC).and_then(Value::as_object) else { return Vrmc::Keep };
    let Some(con) = vc.get("constraint").and_then(Value::as_object).filter(|c| c.len() == 1) else { return Vrmc::Keep };
    let Some((ty, Value::Object(inner))) = con.iter().next() else { return Vrmc::Keep };
    if have_extras && inner.get("extras").and_then(|x| x.get("bonewrite")).and_then(|b| b.get("constraint")).is_some_and(Value::is_u64) {
        return Vrmc::Duplicate;
    }
    let Some(source) = idx(inner, "source").and_then(|g| lk.target(g)) else { return Vrmc::Keep };
    if source.get("skeleton").and_then(Value::as_i64) == Some(i64::from(owner.0)) && source.get("bone").and_then(Value::as_u64) == Some(u64::from(owner.1)) {
        return Vrmc::Keep;
    }
    let kind = match ty.as_str() {
        "aim" => {
            let Some((_, axis)) = inner.get("aimAxis").and_then(Value::as_str).and_then(|a| AXES.iter().find(|(n, _)| *n == a)) else { return Vrmc::Keep };
            let up = if axis[1] != 0.0 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
            json!({ "type": "aim", "target": source, "aim_axis": axis, "up_axis": up, "up_target": null })
        }
        "rotation" => json!({ "type": "copy_transform", "source": source, "location": false, "rotation": true, "scale": false }),
        _ => return Vrmc::Keep,
    };
    let weight = inner.get("weight").and_then(Value::as_f64).unwrap_or(1.0).clamp(0.0, 1.0);
    let mut kept = inner.clone();
    for f in ["source", "weight", "aimAxis"] {
        kept.remove(f);
    }
    let mut stored = Map::new();
    stored.insert("specVersion".into(), vc.get("specVersion").cloned().unwrap_or_else(|| "1.0".into()));
    stored.insert("constraint".into(), Value::Object(kept));
    for f in ["extensions", "extras"] {
        if let Some(x) = vc.get(f) {
            stored.insert(f.into(), x.clone());
        }
    }
    let name = inner.get("name").and_then(Value::as_str).map_or_else(|| format!("vrm_{ty}_{owner_name}"), str::to_string);
    Vrmc::Mapped(json!({
        "id": id,
        "name": name,
        "owner": { "skeleton": owner.0, "bone": owner.1 },
        "enabled": true,
        "influence": weight,
        "kind": kind,
        "properties": { VRM_PROP: stored },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults() {
        assert_eq!(VrmcPolicy::new(None, true), VrmcPolicy::All);
        assert_eq!(VrmcPolicy::new(None, false), VrmcPolicy::FromVrm);
        assert_eq!(VrmcPolicy::new(Some(true), false), VrmcPolicy::All);
        assert_eq!(VrmcPolicy::new(Some(false), true), VrmcPolicy::Off);
    }

    #[test]
    fn references_round_trip_through_gltf_nodes() {
        let gl_nodes = vec![json!({"name": "n0"}), json!({"name": "a"}), json!({"name": "b"})];
        let lay = GlLayout { bone_base: &[1], bone_counts: &[2], node_count: 1 };
        let c = json!({ "id": 0, "name": "c", "owner": { "skeleton": 0, "bone": 1 }, "kind": { "type": "child_of", "spaces": [
            { "kind": "bone", "skeleton": 0, "bone": 0 }, { "kind": "node", "node": 0 }, { "kind": "point", "position": [1.0, 2.0, 3.0] } ],
            "offsets": [], "active": 0 }, "properties": { "x:y": { "skeleton": 9, "bone": 9 } } });
        let mut e = c.clone();
        encode(&mut e, &lay, &gl_nodes).unwrap();
        assert_eq!(e["owner"], json!({ "gltf_node": 2, "name": "b" }));
        assert_eq!(e["kind"]["spaces"][1], json!({ "kind": "node", "gltf_node": 0, "name": "n0" }));
        assert_eq!(e["properties"], c["properties"], "properties are opaque");
        // Import with another numbering: names decide.
        let names = ["b".to_string(), "a".to_string(), "n0".to_string()];
        let lk = Lookup { bone: &[Some((3, 1)), Some((3, 0)), None], node: &[None, None, Some(7)], names: &names };
        decode(&mut e, &lk).unwrap();
        assert_eq!(e["owner"], json!({ "skeleton": 3, "bone": 1 }));
        assert_eq!(e["kind"]["spaces"][0], json!({ "kind": "bone", "skeleton": 3, "bone": 0 }));
        assert_eq!(e["kind"]["spaces"][1], json!({ "kind": "node", "node": 7 }));
        let mut bad = json!({ "owner": { "gltf_node": 5, "name": "zz" } });
        assert!(decode(&mut bad, &lk).is_err());
    }
}
