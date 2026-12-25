//! VRM on the writer side (ADR-0054): `VRMC_vrm` / `VRM` composed from the
//! rig data (humanoid `standard_map`, expressions) and the kept bag data,
//! VRM 1.0 meta from the export options, and the `.vrm` validator that
//! checks the finished glTF document.

use crate::vrm::{self, PRESETS};
use crate::write::Issue;
use bw_math::{Mat4, Trs, mat4_mul};
use bw_plugin_abi::*;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Where IR things land in the written glTF.
pub(crate) struct Layout<'a> {
    /// First glTF node of each skeleton's bones (bone index order).
    pub bone_base: &'a [usize],
    /// IR mesh → (glTF mesh, skin).
    pub mesh_map: &'a [Option<(usize, Option<usize>)>],
    /// IR mesh → the glTF node that places it.
    pub mesh_node: &'a [Option<usize>],
}

/// What the export call asks for.
#[derive(Default)]
pub(crate) struct Target {
    /// Writing a `.vrm` file: VRM 1.0 is written and validated.
    pub vrm: bool,
    /// `{"meta": {...}}` from the export options.
    pub meta: Option<Map<String, Value>>,
}

fn issue(category: u32, severity: u32, code: &'static str, message: String) -> Issue {
    Issue { category, severity, code, message }
}

fn arr<'v>(v: Option<&'v Value>, k: &str) -> &'v [Value] {
    v.and_then(|v| v.get(k)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `(name, glTF node)` of every bone mapped to a humanoid name, in rig order.
fn rig_humanoid(rig: Option<&Value>, lay: &Layout) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for b in arr(rig, "bones") {
        let Some(name) = b.get("standard_map").and_then(|m| m.get("humanoid")).and_then(Value::as_str) else {
            continue;
        };
        let s = b.get("skeleton").and_then(Value::as_u64).and_then(|s| lay.bone_base.get(s as usize));
        if let (Some(base), Some(bi)) = (s, b.get("bone").and_then(Value::as_u64)) {
            out.push((name.to_string(), base + bi as usize));
        }
    }
    out
}

fn expressions(rig: Option<&Value>) -> &[Value] {
    arr(rig.and_then(|r| r.get("rig")), "expressions")
}

/// The VRM 1.0 preset an IR expression stands for.
fn preset_of(x: &Value) -> Option<&'static str> {
    let p = x.get("preset").and_then(Value::as_str)?.strip_prefix("vrm:")?;
    PRESETS.iter().copied().find(|&q| q == p)
}

fn f32_weight(v: &Value) -> f64 {
    v.get("weight").and_then(Value::as_f64).unwrap_or(1.0)
}

/// Round to 6 decimals, so f32 noise does not show in the JSON.
fn tidy(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// The pieces composed into the root extensions.
pub(crate) struct Composed {
    pub issues: Vec<Issue>,
    /// Humanoid mapping and expressions were written (VRM 1.0 or 0.x).
    pub written: bool,
}

/// Compose the VRM root extensions into `root_ext` from the bag (entries
/// consumed) and the rig data. References stay symbolic; the caller
/// resolves them with the rest of the document.
pub(crate) fn compose(bag: &mut BTreeMap<String, Value>, root_ext: &mut Map<String, Value>, rig: Option<&Value>, lay: &Layout, t: &Target) -> Composed {
    let mut issues = Vec::new();
    let base1 = bag.remove("vrm:VRMC_vrm");
    let base0 = bag.remove("vrm:VRM0");
    let spring = bag.remove("vrm:VRMC_springBone");
    let expr_bag = match bag.remove("vrm:expressions") {
        Some(Value::Object(m)) => m,
        Some(other) => {
            bag.insert("vrm:expressions".into(), other);
            Map::new()
        }
        None => Map::new(),
    };
    let legacy = base0.is_some() && base1.is_none();
    let write1 = t.vrm || base1.is_some();
    let write0 = !t.vrm && base0.is_some();
    if write1 {
        let base = match base1 {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let v = vrmc_vrm(base, rig, lay, &expr_bag, t, legacy, &mut issues);
        root_ext.insert("VRMC_vrm".into(), v);
    }
    if write0 && let Some(Value::Object(m)) = base0.clone() {
        root_ext.insert("VRM".into(), vrm0(m, rig, lay, &expr_bag, &mut issues));
    }
    if t.vrm
        && let Some(Value::Object(m)) = &base0
    {
        let mut parts: Vec<String> =
            ["secondaryAnimation", "firstPerson", "materialProperties", "meta"].iter().filter(|k| m.contains_key(**k)).map(|k| (*k).to_string()).collect();
        let mv = expr_bag.values().filter(|e| e.get("vrm0").and_then(|v| v.get("materialValues")).is_some()).count();
        if mv > 0 {
            parts.push(format!("materialValues of {mv} blend shape group(s)"));
        }
        if !parts.is_empty() {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "VRM_LEGACY_0X_NOT_CONVERTED",
                format!("VRM 0.x data not converted to VRM 1.0 and not written: {} (humanoid and expressions are written as VRM 1.0)", parts.join(", ")),
            ));
        }
    }
    if let Some(s) = spring {
        if write1 || write0 {
            root_ext.insert("VRMC_springBone".into(), s);
        } else {
            bag.insert("vrm:VRMC_springBone".into(), s);
        }
    }
    if !(write1 || write0) && !expr_bag.is_empty() {
        bag.insert("vrm:expressions".into(), Value::Object(expr_bag));
    }
    Composed { issues, written: (write1 || write0) && rig.is_some() }
}

fn vrmc_vrm(
    mut o: Map<String, Value>,
    rig: Option<&Value>,
    lay: &Layout,
    expr_bag: &Map<String, Value>,
    t: &Target,
    legacy: bool,
    issues: &mut Vec<Issue>,
) -> Value {
    o.insert("specVersion".into(), "1.0".into());

    // Humanoid: kept (unmapped) bones from the bag, then the rig's mapping.
    let mut hb = match o.get_mut("humanoid").and_then(Value::as_object_mut).and_then(|h| h.remove("humanBones")) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut dups = BTreeSet::new();
    for (name, node) in rig_humanoid(rig, lay) {
        match seen.entry(name) {
            std::collections::btree_map::Entry::Occupied(e) => {
                dups.insert(e.key().clone());
            }
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(node);
            }
        }
    }
    if !dups.is_empty() {
        let d: Vec<&str> = dups.iter().map(String::as_str).collect();
        let (cat, sev) = if t.vrm { (RIG_CAT_ERROR, RIG_SEV_HIGH) } else { (RIG_CAT_WARNING, RIG_SEV_MEDIUM) };
        issues.push(issue(
            cat,
            sev,
            "VRM_HUMANOID_DUPLICATE",
            format!("humanoid bone name(s) mapped on more than one bone: {}; the first is written", d.join(", ")),
        ));
    }
    for (name, node) in seen {
        hb.insert(name, json!({ "node": node }));
    }
    let h = o.entry("humanoid").or_insert_with(|| json!({}));
    if let Value::Object(h) = h {
        h.insert("humanBones".into(), Value::Object(hb));
    }

    // Expressions: from the rig (v3), else the bag's own copy (v2 host).
    let rig_x = expressions(rig);
    if rig.is_some() && (!rig_x.is_empty() || !o.contains_key("expressions")) {
        let (mut preset, mut custom) = (Map::new(), Map::new());
        let (mut lost, mut bone_offsets, mut dup) = (0usize, 0usize, Vec::new());
        let mut used = BTreeSet::new();
        for x in rig_x {
            let name = x.get("name").and_then(Value::as_str).unwrap_or_default();
            let p = preset_of(x);
            let (group, key) = match p {
                Some(p) => (&mut preset, p.to_string()),
                None => (&mut custom, name.to_string()),
            };
            if group.contains_key(&key) || (p.is_none() && PRESETS.contains(&name)) {
                dup.push(name.to_string());
                continue;
            }
            let mut binds = Vec::new();
            for m in arr(Some(x), "morphs") {
                let node = m.get("mesh").and_then(Value::as_u64).and_then(|mi| lay.mesh_node.get(mi as usize).copied().flatten());
                match (node, m.get("morph").and_then(Value::as_u64)) {
                    (Some(node), Some(index)) => binds.push(json!({ "node": node, "index": index, "weight": tidy(f32_weight(m)) })),
                    _ => lost += 1,
                }
            }
            bone_offsets += arr(Some(x), "bones").len();
            let s = |k: &str| x.get(k).and_then(Value::as_str).unwrap_or("none").to_string();
            let mut e = Map::new();
            e.insert("morphTargetBinds".into(), Value::Array(binds));
            e.insert("isBinary".into(), x.get("is_binary").and_then(Value::as_bool).unwrap_or(false).into());
            e.insert("overrideBlink".into(), s("override_blink").into());
            e.insert("overrideLookAt".into(), s("override_look_at").into());
            e.insert("overrideMouth".into(), s("override_mouth").into());
            if let Some(Value::Object(kept)) = expr_bag.get(name) {
                used.insert(name.to_string());
                for (k, v) in kept {
                    if k != "vrm0" {
                        e.insert(k.clone(), v.clone());
                    }
                }
            }
            group.insert(key, Value::Object(e));
        }
        if lost > 0 {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "VRM_EXPRESSION_BIND_DROPPED",
                format!("{lost} expression morph bind(s) on a mesh no written node places; dropped"),
            ));
        }
        if bone_offsets > 0 {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "VRM_EXPRESSION_BONES_DROPPED",
                format!("{bone_offsets} expression bone offset(s): VRM expressions have morph and material binds only; dropped"),
            ));
        }
        if !dup.is_empty() {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "VRM_EXPRESSION_DUPLICATE",
                format!("expression(s) that clash with a preset or an earlier expression, not written: {}", dup.join(", ")),
            ));
        }
        let orphans: Vec<&str> = expr_bag
            .iter()
            .filter(|(k, v)| !used.contains(*k) && v.as_object().is_some_and(|o| o.keys().any(|k| k != "vrm0")))
            .map(|(k, _)| k.as_str())
            .collect();
        if !orphans.is_empty() {
            issues.push(issue(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "VRM_EXPRESSION_BINDS_ORPHANED",
                format!("kept material binds of expression(s) no longer in the rig: {}; dropped", orphans.join(", ")),
            ));
        }
        let mut ex = Map::new();
        if !preset.is_empty() {
            ex.insert("preset".into(), Value::Object(preset));
        }
        if !custom.is_empty() {
            ex.insert("custom".into(), Value::Object(custom));
        }
        if ex.is_empty() {
            o.remove("expressions");
        } else {
            o.insert("expressions".into(), Value::Object(ex));
        }
    }

    // Meta: the export options over the imported VRM 1.0 meta.
    let mut meta = match o.remove("meta") {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for (k, v) in t.meta.iter().flatten() {
        match (k.as_str(), v) {
            (_, Value::Null) => {
                meta.remove(k);
            }
            ("thumbnailImage", Value::Number(n)) if n.as_u64().is_some() => {
                meta.insert(k.clone(), json!({ "$bw": "image", "image": n }));
            }
            _ => {
                meta.insert(k.clone(), v.clone());
            }
        }
    }
    if t.vrm {
        check_meta(&meta, legacy, issues);
    }
    o.insert("meta".into(), Value::Object(meta));
    Value::Object(o)
}

fn vrm0(mut o: Map<String, Value>, rig: Option<&Value>, lay: &Layout, expr_bag: &Map<String, Value>, issues: &mut Vec<Issue>) -> Value {
    if rig.is_some() {
        let h = o.entry("humanoid").or_insert_with(|| json!({}));
        if let Value::Object(h) = h {
            let kept = match h.remove("humanBones") {
                Some(Value::Array(a)) => a,
                _ => Vec::new(),
            };
            let mut seen = BTreeMap::new();
            for (name, node) in rig_humanoid(rig, lay) {
                seen.entry(name).or_insert(node);
            }
            let mut bones: Vec<Value> =
                seen.into_iter().map(|(n, node)| json!({ "bone": vrm::bone_to_vrm0(&n), "node": node, "useDefaultValues": true })).collect();
            bones.extend(kept);
            h.insert("humanBones".into(), Value::Array(bones));
        }
        let rig_x = expressions(rig);
        let has_groups = o.get("blendShapeMaster").and_then(|b| b.get("blendShapeGroups")).is_some();
        if !rig_x.is_empty() || !has_groups {
            let mut groups = Vec::new();
            let mut overrides = 0usize;
            for x in rig_x {
                let name = x.get("name").and_then(Value::as_str).unwrap_or_default();
                let kept = expr_bag.get(name).and_then(|e| e.get("vrm0")).and_then(Value::as_object);
                let p0 = preset_of(x).and_then(vrm::preset_to_vrm0);
                let preset_name = match (kept.and_then(|k| k.get("presetName")).and_then(Value::as_str), p0) {
                    (Some(orig), Some(p)) if orig.eq_ignore_ascii_case(p) => orig.to_string(),
                    (_, Some(p)) => p.to_string(),
                    (_, None) => "unknown".to_string(),
                };
                let mut g = Map::new();
                g.insert("name".into(), kept.and_then(|k| k.get("name")).cloned().unwrap_or_else(|| name.into()));
                g.insert("presetName".into(), preset_name.into());
                let binds: Vec<Value> = arr(Some(x), "morphs")
                    .iter()
                    .filter_map(|m| {
                        let gm = m.get("mesh").and_then(Value::as_u64).and_then(|mi| lay.mesh_map.get(mi as usize).copied().flatten())?.0;
                        Some(json!({ "mesh": gm, "index": m.get("morph")?, "weight": tidy(f32_weight(m) * 100.0) }))
                    })
                    .collect();
                g.insert("binds".into(), Value::Array(binds));
                g.insert("materialValues".into(), kept.and_then(|k| k.get("materialValues")).cloned().unwrap_or_else(|| json!([])));
                g.insert("isBinary".into(), x.get("is_binary").and_then(Value::as_bool).unwrap_or(false).into());
                for (k, v) in kept.into_iter().flatten() {
                    if !g.contains_key(k) {
                        g.insert(k.clone(), v.clone());
                    }
                }
                overrides += ["override_blink", "override_look_at", "override_mouth"]
                    .iter()
                    .filter(|k| x.get(**k).and_then(Value::as_str).is_some_and(|v| v != "none"))
                    .count()
                    .min(1);
                groups.push(Value::Object(g));
            }
            if overrides > 0 {
                issues.push(issue(
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "VRM0_EXPRESSION_OVERRIDES_DROPPED",
                    format!("{overrides} expression(s) with blink/lookAt/mouth overrides: VRM 0.x has no overrides; dropped"),
                ));
            }
            let b = o.entry("blendShapeMaster").or_insert_with(|| json!({}));
            if let Value::Object(b) = b {
                b.insert("blendShapeGroups".into(), Value::Array(groups));
            }
        }
    }
    Value::Object(o)
}

// ------------------------------------------------------------------ meta

const META_STRINGS: [&str; 7] = ["name", "version", "copyrightInformation", "contactInformation", "thirdPartyLicenses", "licenseUrl", "otherLicenseUrl"];
const META_BOOLS: [&str; 5] =
    ["allowExcessivelyViolentUsage", "allowExcessivelySexualUsage", "allowPoliticalOrReligiousUsage", "allowAntisocialOrHateUsage", "allowRedistribution"];
const META_ENUMS: [(&str, &[&str]); 4] = [
    ("avatarPermission", &["onlyAuthor", "onlySeparatelyLicensedPerson", "everyone"]),
    ("commercialUsage", &["personalNonProfit", "personalProfit", "corporation"]),
    ("creditNotation", &["required", "unnecessary"]),
    ("modification", &["prohibited", "allowModification", "allowModificationRedistribution"]),
];

/// VRM 1.0 meta (VRMC_vrm.meta.schema.json): the three required fields
/// are never filled in, every present field must have the schema's type.
pub(crate) fn check_meta(meta: &Map<String, Value>, legacy: bool, issues: &mut Vec<Issue>) {
    let non_empty = |k: &str| meta.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let authors_ok =
        meta.get("authors").and_then(Value::as_array).is_some_and(|a| !a.is_empty() && a.iter().all(|x| x.as_str().is_some_and(|s| !s.is_empty())));
    let mut missing = Vec::new();
    if !non_empty("name") {
        missing.push("name");
    }
    if !authors_ok {
        missing.push("authors");
    }
    if !non_empty("licenseUrl") {
        missing.push("licenseUrl");
    }
    if !missing.is_empty() {
        let mut msg = format!(
            "VRM 1.0 meta is missing {}: pass it with --export-options '{{\"meta\":{{\"name\":\"...\",\"authors\":[\"...\"],\"licenseUrl\":\"https://vrm.dev/licenses/1.0/\"}}}}' (Bonewrite never guesses names or licence terms)",
            missing.join(", ")
        );
        if legacy {
            msg.push_str("; the scene's VRM 0.x meta is not converted to VRM 1.0 licence fields, so give the VRM 1.0 meta explicitly");
        }
        issues.push(issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "VRM_META_REQUIRED", msg));
    }
    let mut bad = Vec::new();
    for (k, v) in meta {
        let ok = match k.as_str() {
            k if META_STRINGS.contains(&k) => v.is_string(),
            k if META_BOOLS.contains(&k) => v.is_boolean(),
            "authors" => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            "references" => v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string)),
            "thumbnailImage" => v.get("$bw").is_some() || v.as_u64().is_some(),
            "extensions" | "extras" => v.is_object(),
            other => match META_ENUMS.iter().find(|(e, _)| *e == other) {
                Some((_, allowed)) => v.as_str().is_some_and(|s| allowed.contains(&s)),
                None => {
                    bad.push(format!("{other} (not a VRM 1.0 meta field)"));
                    continue;
                }
            },
        };
        if !ok {
            let want = match META_ENUMS.iter().find(|(e, _)| e == k) {
                Some((_, allowed)) => format!("one of {}", allowed.join(", ")),
                None if META_BOOLS.contains(&k.as_str()) => "true or false".into(),
                None if k == "thumbnailImage" => "an image index".into(),
                None if k == "authors" || k == "references" => "a list of strings".into(),
                None if k == "extensions" || k == "extras" => "an object".into(),
                None => "a string".into(),
            };
            bad.push(format!("{k} must be {want}"));
        }
    }
    if !bad.is_empty() {
        issues.push(issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "VRM_META_INVALID", format!("VRM 1.0 meta: {}", bad.join("; "))));
    }
}

// ------------------------------------------------------------------ validator

fn local_of(n: &Value) -> Mat4 {
    if let Some(m) = n.get("matrix").and_then(Value::as_array).filter(|a| a.len() == 16) {
        let mut out = [0.0; 16];
        for (i, x) in m.iter().enumerate() {
            out[i] = x.as_f64().unwrap_or(0.0);
        }
        return out;
    }
    trs_of(n).to_mat4()
}

fn trs_of(n: &Value) -> Trs {
    let get = |k: &str, d: &[f64]| -> Vec<f64> {
        match n.get(k).and_then(Value::as_array) {
            Some(a) if a.len() == d.len() => a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect(),
            _ => d.to_vec(),
        }
    };
    let (t, r, s) = (get("translation", &[0.0; 3]), get("rotation", &[0.0, 0.0, 0.0, 1.0]), get("scale", &[1.0; 3]));
    Trs { t: [t[0], t[1], t[2]], r: [r[0], r[1], r[2], r[3]], s: [s[0], s[1], s[2]] }
}

/// Relative spread of a node's scale components still taken as uniform.
const SCALE_TOL: f64 = 1e-2;

/// Check a finished `.vrm` document: humanoid completeness and hierarchy
/// (VRMC_vrm-1.0/humanoid.md), positive uniform node scale, +Z facing,
/// T-pose and grounding.
pub(crate) fn validate(root: &Value, issues: &mut Vec<Issue>) {
    let nodes = root.get("nodes").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let n = nodes.len();
    let mut parent = vec![None; n];
    for (i, node) in nodes.iter().enumerate() {
        for c in arr(Some(node), "children") {
            if let Some(c) = c.as_u64().map(|c| c as usize).filter(|&c| c < n) {
                parent[c] = Some(i);
            }
        }
    }
    let mut world: Vec<Option<Mat4>> = vec![None; n];
    fn world_of(i: usize, nodes: &[Value], parent: &[Option<usize>], world: &mut [Option<Mat4>], depth: usize) -> Mat4 {
        if let Some(w) = world[i] {
            return w;
        }
        let l = local_of(&nodes[i]);
        let w = match parent[i] {
            Some(p) if depth < nodes.len() => mat4_mul(&world_of(p, nodes, parent, world, depth + 1), &l),
            _ => l,
        };
        world[i] = Some(w);
        w
    }
    let pos = |i: usize, world: &mut Vec<Option<Mat4>>| -> [f64; 3] {
        let w = world_of(i, nodes, &parent, world, 0);
        [w[12], w[13], w[14]]
    };

    // Positive uniform scale on every node.
    let mut scaled = Vec::new();
    for node in nodes {
        let s = if node.get("matrix").is_some() { Trs::from_mat4(&local_of(node)).0.s } else { trs_of(node).s };
        let (lo, hi) = (s.iter().copied().fold(f64::INFINITY, f64::min), s.iter().copied().fold(f64::NEG_INFINITY, f64::max));
        // VRM requires positive scale on humanoid bones (humanoid.md);
        // uniform within 1%, so float noise from other exporters (UniVRM's
        // samples carry 0.1%) passes and a real non-uniform scale does not.
        if lo <= 0.0 || hi - lo > SCALE_TOL * hi {
            scaled.push(format!("'{}' {s:?}", node.get("name").and_then(Value::as_str).unwrap_or("?")));
        }
    }
    if !scaled.is_empty() {
        let shown: Vec<&str> = scaled.iter().take(8).map(String::as_str).collect();
        let more = if scaled.len() > 8 { format!(" and {} more", scaled.len() - 8) } else { String::new() };
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "VRM_NODE_SCALE",
            format!(
                "VRM needs a positive, uniform scale on every node; not so on {}{more}: apply the scale (freeze transforms) before a .vrm export",
                shown.join(", ")
            ),
        ));
    }

    let hb: BTreeMap<String, usize> = root
        .pointer("/extensions/VRMC_vrm/humanoid/humanBones")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.get("node")?.as_u64()? as usize)))
        .filter(|(_, i)| *i < n)
        .collect();
    let table = vrm::human_bones();
    let known: BTreeSet<&str> = table.iter().map(|b| b.name.as_str()).collect();
    let unknown: Vec<&str> = hb.keys().map(String::as_str).filter(|k| !known.contains(k)).collect();
    if !unknown.is_empty() {
        issues.push(issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "VRM_HUMANOID_UNKNOWN_BONE", format!("not VRM 1.0 humanoid bone names: {}", unknown.join(", "))));
    }
    let missing: Vec<&str> = table.iter().filter(|b| b.required && !hb.contains_key(&b.name)).map(|b| b.name.as_str()).collect();
    if !missing.is_empty() {
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "VRM_HUMANOID_REQUIRED",
            format!("required VRM humanoid bone(s) not mapped: {}; map them (bone standard mapping \"humanoid\", e.g. the auto-rig's humanoid map) before a .vrm export", missing.join(", ")),
        ));
    }
    let mut by_node: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for (k, &i) in &hb {
        by_node.entry(i).or_default().push(k);
    }
    let shared: Vec<String> = by_node.values().filter(|v| v.len() > 1).map(|v| v.join("+")).collect();
    if !shared.is_empty() {
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "VRM_HUMANOID_DUPLICATE",
            format!("humanoid bones must be unique; one node carries {}", shared.join(", ")),
        ));
    }
    let parent_of: BTreeMap<&str, Option<&str>> = table.iter().map(|b| (b.name.as_str(), b.parent.as_deref())).collect();
    let mut dep = Vec::new();
    for b in table.iter().filter(|b| b.needs_parent && hb.contains_key(&b.name)) {
        if let Some(p) = &b.parent
            && !hb.contains_key(p)
        {
            dep.push(format!("{} needs {p}", b.name));
        }
    }
    if !dep.is_empty() {
        issues.push(issue(
            RIG_CAT_ERROR,
            RIG_SEV_HIGH,
            "VRM_HUMANOID_DEPENDENCY",
            format!("humanoid bone(s) mapped without their parent bone: {}", dep.join(", ")),
        ));
    }
    let is_ancestor = |a: usize, mut x: usize| {
        let mut steps = 0;
        while let Some(p) = parent[x] {
            if p == a {
                return true;
            }
            x = p;
            steps += 1;
            if steps > n {
                break;
            }
        }
        false
    };
    let mut order = Vec::new();
    for (name, &node) in &hb {
        let mut p = parent_of.get(name.as_str()).copied().flatten();
        while let Some(q) = p {
            if let Some(&qn) = hb.get(q) {
                if !is_ancestor(qn, node) {
                    order.push(format!("{name} is not below {q}"));
                }
                break;
            }
            p = parent_of.get(q).copied().flatten();
        }
    }
    if !order.is_empty() {
        issues.push(issue(RIG_CAT_ERROR, RIG_SEV_HIGH, "VRM_HUMANOID_HIERARCHY", format!("humanoid bones out of the VRM parent order: {}", order.join("; "))));
    }

    // Facing, T-pose and ground (need the arm / leg bones).
    let at = |k: &str, world: &mut Vec<Option<Mat4>>| hb.get(k).map(|&i| pos(i, world));
    if let (Some(l), Some(r)) = (at("leftUpperArm", &mut world), at("rightUpperArm", &mut world)) {
        if l[0] <= r[0] {
            issues.push(issue(
                RIG_CAT_ERROR,
                RIG_SEV_HIGH,
                "VRM_NOT_FACING_PLUS_Z",
                format!(
                    "VRM 1.0 models face +Z (the left arm on +X), but leftUpperArm is at x={:.3} and rightUpperArm at x={:.3}: rotate the model 180 degrees about Y (VRM 0.x and many -Z-facing rigs need this) and apply the rotation",
                    l[0], r[0]
                ),
            ));
        }
        for (side, sign, upper) in [("left", 1.0, l), ("right", -1.0, r)] {
            let Some(lower) = at(&format!("{side}LowerArm"), &mut world) else {
                continue;
            };
            let d = [lower[0] - upper[0], lower[1] - upper[1], lower[2] - upper[2]];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if len > 1e-9 && d[0] * sign / len < 30f64.to_radians().cos() {
                issues.push(issue(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "VRM_NOT_T_POSE",
                    format!(
                        "{side} upper arm points {:.0} degrees away from {}X; VRM expects a T-pose rest pose",
                        (d[0] * sign / len).clamp(-1.0, 1.0).acos().to_degrees(),
                        if sign > 0.0 { "+" } else { "-" }
                    ),
                ));
            }
        }
    }
    let feet: Vec<f64> = ["leftFoot", "rightFoot", "leftToes", "rightToes"].iter().filter_map(|k| at(k, &mut world)).map(|p| p[1]).collect();
    if let Some(low) = feet.iter().copied().reduce(f64::min)
        && low.abs() > 0.2
    {
        issues.push(issue(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "VRM_FEET_NOT_ON_GROUND",
            format!("the lowest foot bone is at y={low:.3}; VRM models stand on the ground plane (feet near y=0)"),
        ));
    }
}

// ------------------------------------------------------------------ rig drops

/// What a v3 glTF export cannot write of the rig data (ADR-0053: a v3
/// exporter reports this itself; the codes match the host's
/// `report_unexposed_for`). `vrm_written`: humanoid mapping and
/// expressions went into a VRM extension.
pub(crate) fn rig_drops(rig: &Value, vrm_written: bool) -> Vec<Issue> {
    let bones = arr(Some(rig), "bones");
    let r = rig.get("rig");
    let count = |f: &dyn Fn(&Value) -> bool| bones.iter().filter(|b| f(b)).count();
    let some = |b: &Value, k: &str| b.get(k).is_some_and(|v| !v.is_null());
    let non_empty = |b: &Value, k: &str| match b.get(k) {
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => false,
    };
    let num = |v: Option<&Value>, d: f64| v.and_then(Value::as_f64).unwrap_or(d);
    let display_default = |b: &Value| match b.get("display") {
        None | Some(Value::Null) => true,
        Some(d) => {
            d.get("shape").and_then(Value::as_str).unwrap_or("octahedral") == "octahedral"
                && d.get("color").is_none_or(Value::is_null)
                && num(d.get("size"), 1.0) == 1.0
                && !d.get("hidden").and_then(Value::as_bool).unwrap_or(false)
                && !non_empty(d, "collections")
                && !non_empty(d, "custom")
        }
    };
    let tags = |b: &Value| {
        non_empty(b, "semantic_tags") || b.get("standard_map").and_then(Value::as_object).is_some_and(|m| m.keys().any(|k| !(vrm_written && k == "humanoid")))
    };
    let symmetry = r.and_then(|r| r.get("symmetry")).is_some_and(|s| {
        let n: Vec<f64> = arr(Some(s), "normal").iter().map(|x| x.as_f64().unwrap_or(f64::NAN)).collect();
        let normal = s.get("normal").is_none() || n == [1.0, 0.0, 0.0];
        !(normal && num(s.get("offset"), 0.0) == 0.0 && num(s.get("tolerance"), 1e-3) == 1e-3 && !s.get("linked").and_then(Value::as_bool).unwrap_or(false))
    });
    let expressions = if vrm_written { 0 } else { arr(r, "expressions").len() };
    let items: [(&'static str, usize, &str); 14] = [
        (
            "EXPORT_EXPRESSIONS_DROPPED",
            expressions,
            "expression(s) (blend-shape and bone-pose sets; glTF has none, a .vrm export writes them as VRM expressions)",
        ),
        ("EXPORT_BONE_ENVELOPES_DROPPED", count(&|b| some(b, "envelope")), "bone envelope(s)"),
        ("EXPORT_RIGID_ATTACHMENTS_DROPPED", arr(r, "rigid").len(), "rigid attachment(s)"),
        ("EXPORT_SYMMETRY_DROPPED", usize::from(symmetry), "custom symmetry setting"),
        ("EXPORT_CONSTRAINTS_DROPPED", arr(r, "constraints").len(), "constraint(s) (bake the pose in the target tool, or keep the native project)"),
        ("EXPORT_OPAQUE_CONSTRAINTS_DROPPED", arr(r, "opaque_constraints").len(), "opaque constraint record(s)"),
        ("EXPORT_ATTRIBUTES_DROPPED", arr(r, "attributes").len(), "rig attribute(s)"),
        ("EXPORT_SELECTION_SETS_DROPPED", arr(r, "selection_sets").len(), "selection set(s)"),
        ("EXPORT_BONE_SIDE_DROPPED", count(&|b| b.get("side").and_then(Value::as_str).is_some_and(|s| s != "none")), "bone side label(s)"),
        (
            "EXPORT_BONE_TAGS_DROPPED",
            count(&tags),
            if vrm_written { "bone(s) with semantic tags or non-humanoid standard mappings" } else { "bone(s) with semantic tags or standard mappings" },
        ),
        ("EXPORT_BONE_LIMITS_DROPPED", count(&|b| some(b, "limits")), "bone joint limit(s)"),
        ("EXPORT_BONE_PARTNERS_DROPPED", count(&|b| some(b, "symmetry_partner")), "bone symmetry partner link(s)"),
        ("EXPORT_BONE_DISPLAY_DROPPED", count(&|b| !display_default(b)), "bone display setting(s) (control shapes, colours, collections)"),
        ("EXPORT_BONE_PROPERTIES_DROPPED", count(&|b| non_empty(b, "extensions")), "bone(s) with plugin properties"),
    ];
    items
        .into_iter()
        .filter(|(_, n, _)| *n > 0)
        .map(|(code, n, what)| issue(RIG_CAT_DROPPED, RIG_SEV_HIGH, code, format!("{n} {what}: the glTF exporter has no place for them")))
        .collect()
}
