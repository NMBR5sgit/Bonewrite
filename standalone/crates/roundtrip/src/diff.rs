//! Tolerance-aware structural diff of two `IrScene`s.
//!
//! Both scenes are put in a canonical form first, so that representation
//! choices with identical meaning do not count as differences:
//! - quaternions have a non-negative w (q and -q are the same rotation);
//! - each vertex's influences are sorted by bone and zero weights removed;
//! - a single material-less submesh covering the whole mesh equals none;
//! - nodes are keyed by their name path (`root/child`) instead of their
//!   position and id, and `parent` becomes the parent's path, so a format
//!   that renumbers or reorders nodes is not reported for that alone.
//!
//! The canonical forms are then compared as JSON trees. Every field the IR
//! serialises is covered without per-field code, so a new IR field is diffed
//! as soon as it exists. Nothing here panics; every mismatch becomes a
//! [`Difference`].

use bw_ir::IrScene;
use bw_math::Trs;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct DiffOptions {
    /// Numbers equal within this absolute difference...
    pub abs_tol: f64,
    /// ...or within this fraction of the larger magnitude.
    pub rel_tol: f64,
    /// Paths (and everything below them) that are not compared, e.g.
    /// `source_metadata`. Matched on whole path segments.
    pub ignore: Vec<String>,
}

impl Default for DiffOptions {
    /// f32 storage tolerance; provenance and diagnostics describe where a
    /// scene came from, not what it contains, so they are not compared.
    fn default() -> Self {
        Self { abs_tol: 1e-5, rel_tol: 1e-6, ignore: vec!["source_metadata".into(), "diagnostics".into()] }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffKind {
    /// Same place, different value (beyond tolerance).
    Changed,
    /// Present in the original only.
    Missing,
    /// Present in the result only.
    Added,
    /// Arrays of different lengths; elements are not compared further.
    Length,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Difference {
    /// e.g. `meshes[0].normals[3][1]`, `nodes["root/arm"].local.t[0]`.
    pub path: String,
    pub kind: DiffKind,
    /// Value in the original (lengths for [`DiffKind::Length`]).
    pub left: Value,
    /// Value in the result.
    pub right: Value,
    /// Absolute numeric difference, for changed numbers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<f64>,
}

/// Differences sharing a path pattern (indices replaced by `*`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffGroup {
    pub pattern: String,
    pub kind: DiffKind,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_delta: Option<f64>,
    /// The first difference of the group, as an example.
    pub first: Difference,
}

/// Every difference between `a` (original) and `b` (result), in path order.
pub fn diff_scenes(a: &IrScene, b: &IrScene, opt: &DiffOptions) -> Vec<Difference> {
    let mut out = Vec::new();
    diff_value(&canonical(a), &canonical(b), "", opt, &mut out);
    out
}

/// The canonical JSON form compared by [`diff_scenes`].
pub fn canonical(scene: &IrScene) -> Value {
    let mut s = scene.clone();
    for n in &mut s.nodes {
        canon_trs(&mut n.local);
    }
    for b in s.skeletons.iter_mut().flat_map(|k| k.bones.iter_mut()) {
        canon_trs(&mut b.rest_local);
        canon_trs(&mut b.bind_local);
    }
    for m in &mut s.meshes {
        // One material-less submesh over every index says nothing extra.
        if let [only] = m.submeshes.as_slice()
            && only.material.is_none()
            && only.start == 0
            && only.count as usize == m.indices.len()
        {
            m.submeshes.clear();
        }
    }
    for skin in s.meshes.iter_mut().filter_map(|m| m.skin.as_mut()) {
        for v in &mut skin.influences_per_vertex {
            v.retain(|i| i.weight != 0.0);
            v.sort_by(|x, y| x.bone_index.cmp(&y.bone_index).then(x.weight.total_cmp(&y.weight)));
        }
    }
    let paths = node_paths(&s);
    let mut v = serde_json::to_value(&s).unwrap_or(Value::Null);
    if let Some(Value::Array(nodes)) = v.get_mut("nodes").map(std::mem::take) {
        let mut keyed = Map::new();
        for (mut n, path) in nodes.into_iter().zip(&paths) {
            if let Value::Object(o) = &mut n {
                o.remove("id");
                let parent = o.get("parent").and_then(Value::as_u64).and_then(|p| s.nodes.iter().position(|x| u64::from(x.id) == p)).map(|i| paths[i].clone());
                o.insert("parent".into(), parent.map_or(Value::Null, Value::String));
            }
            keyed.insert(path.clone(), n);
        }
        v["nodes"] = Value::Object(keyed);
    }
    v
}

fn canon_trs(t: &mut Trs) {
    let r = &mut t.r;
    let first = r.iter().rev().copied().find(|c| *c != 0.0).unwrap_or(1.0);
    if first < 0.0 {
        *r = r.map(|c| -c);
    }
}

/// `a/b/c` name path per node; repeated paths get `#2`, `#3`... in order.
fn node_paths(s: &IrScene) -> Vec<String> {
    let index: BTreeMap<u32, usize> = s.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::with_capacity(s.nodes.len());
    for i in 0..s.nodes.len() {
        let mut names = Vec::new();
        let mut cur = Some(i);
        // Bounded walk: a parent cycle cannot loop forever.
        while let Some(c) = cur
            && names.len() <= s.nodes.len()
        {
            names.push(s.nodes[c].name.as_str());
            cur = s.nodes[c].parent.and_then(|p| index.get(&p).copied());
        }
        names.reverse();
        let path = names.join("/");
        let n = seen.entry(path.clone()).or_insert(0);
        *n += 1;
        out.push(if *n == 1 { path } else { format!("{path}#{n}") });
    }
    out
}

fn ignored(path: &str, opt: &DiffOptions) -> bool {
    opt.ignore.iter().any(|p| path == p || path.strip_prefix(p.as_str()).is_some_and(|rest| rest.starts_with(['.', '['])))
}

fn key_path(base: &str, key: &str) -> String {
    let plain = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match (plain, base.is_empty()) {
        (true, true) => key.to_string(),
        (true, false) => format!("{base}.{key}"),
        (false, _) => format!("{base}[{}]", Value::String(key.to_string())),
    }
}

fn numbers_close(x: f64, y: f64, opt: &DiffOptions) -> bool {
    let d = (x - y).abs();
    x == y || d <= opt.abs_tol || d <= opt.rel_tol * x.abs().max(y.abs())
}

fn diff_value(a: &Value, b: &Value, path: &str, opt: &DiffOptions, out: &mut Vec<Difference>) {
    if ignored(path, opt) {
        return;
    }
    let mut push = |kind, left: &Value, right: &Value, delta| out.push(Difference { path: path.to_string(), kind, left: left.clone(), right: right.clone(), delta });
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            // Both key sets, in sorted order (serde_json maps are sorted).
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let p = key_path(path, k);
                match (x.get(k), y.get(k)) {
                    (Some(l), Some(r)) => diff_value(l, r, &p, opt, out),
                    (Some(l), None) if !ignored(&p, opt) => out.push(Difference { path: p, kind: DiffKind::Missing, left: l.clone(), right: Value::Null, delta: None }),
                    (None, Some(r)) if !ignored(&p, opt) => out.push(Difference { path: p, kind: DiffKind::Added, left: Value::Null, right: r.clone(), delta: None }),
                    _ => {}
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                push(DiffKind::Length, &x.len().into(), &y.len().into(), None);
                return;
            }
            for (i, (l, r)) in x.iter().zip(y).enumerate() {
                diff_value(l, r, &format!("{path}[{i}]"), opt, out);
            }
        }
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN));
            if !numbers_close(x, y, opt) {
                push(DiffKind::Changed, a, b, Some((x - y).abs()));
            }
        }
        _ if a == b => {}
        _ => push(DiffKind::Changed, a, b, None),
    }
}

/// `meshes[0].positions[12][1]` → `meshes[*].positions[*][*]`.
pub fn pattern(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '[' && chars.peek().is_some_and(char::is_ascii_digit) {
            while chars.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
            }
            out.push('*');
        }
    }
    out
}

/// Groups differences by (pattern, kind), in first-occurrence order.
pub fn summarize(diffs: &[Difference]) -> Vec<DiffGroup> {
    let mut groups: Vec<DiffGroup> = Vec::new();
    let mut index: BTreeMap<(String, DiffKind), usize> = BTreeMap::new();
    for d in diffs {
        let key = (pattern(&d.path), d.kind);
        match index.get(&key) {
            Some(&g) => {
                let g = &mut groups[g];
                g.count += 1;
                g.max_delta = match (g.max_delta, d.delta) {
                    (Some(m), Some(x)) => Some(m.max(x)),
                    (m, x) => m.or(x),
                };
            }
            None => {
                index.insert(key.clone(), groups.len());
                groups.push(DiffGroup { pattern: key.0, kind: d.kind, count: 1, max_delta: d.delta, first: d.clone() });
            }
        }
    }
    groups
}
