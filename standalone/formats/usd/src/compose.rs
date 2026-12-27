//! Composition: flattens a layer and the layers it pulls in into one prim
//! tree, so the importer sees a single stage.
//!
//! Supported (ADR-0058, ADR-0075): `subLayers`, `references` and `payload`
//! to local USDA or USDC layers (read through the host, so the capability gate applies) and
//! to prims of the same layer, the selected variant of each `variantSet`,
//! and `inherits` / `specializes` naming prims of the same stage. Opinions
//! merge strongest first in LIVRPS order (local, inherits, variants,
//! references, payloads, specializes); a weaker opinion only fills in what
//! a stronger one left unauthored, and paths inside a referenced prim are
//! remapped onto the referencing prim. Everything else (USDC layers of an
//! unsupported Crate version, remote assets, value clips, relocates, layer offsets) is reported in
//! [`Composer::notes`] with the arc's name; nothing is skipped silently.

use crate::usda::{self, Layer, Meta, Prim, Spec, Value};

/// Deepest chain of layers / arcs followed.
const MAX_ARC_DEPTH: usize = 32;

/// Where a layer came from: a file path, or an entry of the opened package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loc {
    File(String),
    Package(String),
}

impl Loc {
    pub fn label(&self) -> String {
        match self {
            Loc::File(p) => p.clone(),
            Loc::Package(e) => format!("[package]/{e}"),
        }
    }
}

/// Reads `asset` relative to `from`: the resolved location and its bytes.
pub type Fetch<'f> = dyn FnMut(&Loc, &str) -> Result<(Loc, Vec<u8>), String> + 'f;

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub code: &'static str,
    pub msg: String,
}

pub struct Composer<'f> {
    fetch: &'f mut Fetch<'f>,
    pub notes: Vec<Note>,
    /// Arc kinds that were applied, with counts (for the report).
    pub applied: std::collections::BTreeMap<&'static str, usize>,
    stack: Vec<Loc>,
}

/// A prim's arcs read from its metadata: (kind, value).
fn arcs(p: &Prim) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    for key in ["inherits", "references", "payload", "specializes"] {
        // Every list-op entry contributes; `delete` removes.
        let mut items: Vec<Value> = Vec::new();
        for m in p.meta.iter().filter(|m| m.key == key) {
            let vals: Vec<Value> = m.value.items().into_iter().cloned().collect();
            match m.op.as_str() {
                "delete" => items.retain(|x| !vals.contains(x)),
                "prepend" => {
                    let mut v = vals;
                    v.extend(items);
                    items = v;
                }
                "" => items = vals,
                _ => items.extend(vals),
            }
        }
        for v in items {
            out.push((
                match key {
                    "inherits" => "inherits",
                    "references" => "references",
                    "payload" => "payload",
                    _ => "specializes",
                },
                v,
            ));
        }
    }
    out
}

const ARC_KEYS: [&str; 6] = ["inherits", "references", "payload", "specializes", "variants", "subLayers"];

fn find<'a>(prims: &'a [Prim], path: &str) -> Option<&'a Prim> {
    let mut parts = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty());
    let first = parts.next()?;
    let mut cur = prims.iter().find(|p| p.name == first)?;
    for n in parts {
        cur = cur.child(n)?;
    }
    Some(cur)
}

/// Rewrite paths under `from` to the same place under `to`.
fn remap_value(v: &mut Value, from: &str, to: &str) {
    let map = |p: &mut String| {
        if p == from {
            *p = to.to_string();
        } else if let Some(rest) = p.strip_prefix(from)
            && (rest.starts_with('/') || rest.starts_with('.'))
        {
            *p = format!("{to}{rest}");
        }
    };
    match v {
        Value::Path(p) => map(p),
        Value::Ref(a, p) if a.is_empty() => map(p),
        Value::Tuple(xs) | Value::List(xs) => xs.iter_mut().for_each(|x| remap_value(x, from, to)),
        Value::Dict(es) => es.iter_mut().for_each(|e| remap_value(&mut e.value, from, to)),
        _ => {}
    }
}

fn remap_prim(p: &mut Prim, from: &str, to: &str) {
    for m in &mut p.meta {
        remap_value(&mut m.value, from, to);
    }
    for pr in &mut p.props {
        for v in [&mut pr.default, &mut pr.connect, &mut pr.targets].into_iter().flatten() {
            remap_value(v, from, to);
        }
        if let Some(s) = &mut pr.samples {
            s.iter_mut().for_each(|(_, v)| remap_value(v, from, to));
        }
        for m in &mut pr.meta {
            remap_value(&mut m.value, from, to);
        }
    }
    for c in &mut p.children {
        remap_prim(c, from, to);
    }
    for vs in &mut p.variant_sets {
        for (_, v) in &mut vs.variants {
            remap_prim(v, from, to);
        }
    }
}

fn merge_meta(strong: &mut Vec<Meta>, weak: &[Meta]) {
    for m in weak {
        if m.key == "apiSchemas" {
            let mut have: Vec<String> = strong.iter().filter(|x| x.key == "apiSchemas").flat_map(|x| x.value.strings()).collect();
            let add: Vec<String> = m.value.strings().into_iter().filter(|s| !have.contains(s)).collect();
            if !add.is_empty() {
                have.extend(add.iter().cloned());
                strong.push(Meta { op: "append".into(), key: "apiSchemas".into(), value: Value::List(add.into_iter().map(Value::Str).collect()) });
            }
            continue;
        }
        if m.key == "customData"
            && let Some(s) = strong.iter_mut().find(|x| x.key == "customData")
        {
            merge_dict(&mut s.value, &m.value);
            continue;
        }
        if !strong.iter().any(|x| x.key == m.key) {
            strong.push(m.clone());
        }
    }
}

fn merge_dict(strong: &mut Value, weak: &Value) {
    let (Value::Dict(s), Value::Dict(w)) = (strong, weak) else { return };
    for e in w {
        match s.iter_mut().find(|x| x.key == e.key) {
            Some(x) => merge_dict(&mut x.value, &e.value),
            None => s.push(e.clone()),
        }
    }
}

/// `weak` fills in what `strong` leaves unauthored.
pub fn merge(strong: &mut Prim, weak: &Prim) {
    if strong.ty.is_empty() {
        strong.ty = weak.ty.clone();
    }
    if strong.spec == Spec::Over && weak.spec == Spec::Def {
        strong.spec = Spec::Def;
    }
    merge_meta(&mut strong.meta, &weak.meta);
    for wp in &weak.props {
        match strong.props.iter_mut().find(|p| p.name == wp.name) {
            None => strong.props.push(wp.clone()),
            Some(sp) => {
                if sp.ty.is_empty() {
                    sp.ty = wp.ty.clone();
                    sp.array = wp.array;
                }
                sp.uniform |= wp.uniform;
                if sp.default.is_none() {
                    sp.default = wp.default.clone();
                }
                if sp.samples.is_none() {
                    sp.samples = wp.samples.clone();
                }
                if sp.connect.is_none() {
                    sp.connect = wp.connect.clone();
                }
                if sp.targets.is_none() {
                    sp.targets = wp.targets.clone();
                }
                merge_meta(&mut sp.meta, &wp.meta);
            }
        }
    }
    for wc in &weak.children {
        match strong.children.iter_mut().find(|c| c.name == wc.name) {
            Some(sc) => merge(sc, wc),
            None => strong.children.push(wc.clone()),
        }
    }
    for vs in &weak.variant_sets {
        if !strong.variant_sets.iter().any(|x| x.name == vs.name) {
            strong.variant_sets.push(vs.clone());
        }
    }
}

impl<'f> Composer<'f> {
    pub fn new(fetch: &'f mut Fetch<'f>) -> Self {
        Composer { fetch, notes: Vec::new(), applied: Default::default(), stack: Vec::new() }
    }

    fn note(&mut self, code: &'static str, msg: String) {
        if !self.notes.iter().any(|n| n.code == code && n.msg == msg) {
            self.notes.push(Note { code, msg });
        }
    }

    /// Load `asset` relative to `from` and compose it.
    fn load(&mut self, from: &Loc, asset: &str, arc: &str) -> Option<(Loc, Layer)> {
        if asset.contains("://") {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{arc} to '{asset}': only local layers are followed; its opinions are not applied"));
            return None;
        }
        if self.stack.len() >= MAX_ARC_DEPTH {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{arc} to '{asset}': more than {MAX_ARC_DEPTH} nested layers; not followed"));
            return None;
        }
        let (loc, bytes) = match (self.fetch)(from, asset) {
            Ok(x) => x,
            Err(e) => {
                self.note("USD_COMPOSITION_UNRESOLVED", format!("{arc} to '{asset}' could not be read ({e}); its opinions are not applied"));
                return None;
            }
        };
        if self.stack.contains(&loc) {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{arc} to '{asset}' forms a cycle; not followed"));
            return None;
        }
        if bytes.starts_with(crate::usdz::ZIP_MAGIC) {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{arc} to the package '{asset}' is not followed (open the .usdz directly)"));
            return None;
        }
        let layer = match crate::parse_layer(&bytes) {
            Ok(r) => {
                for n in r.notes {
                    self.note("USD_USDC_UNREAD", format!("{arc} layer '{asset}': {n}"));
                }
                r.layer
            }
            Err(e) => {
                let code = if e.unsupported { "USD_USDC_VERSION_UNSUPPORTED" } else { "USD_COMPOSITION_UNRESOLVED" };
                self.note(code, format!("{arc} to '{asset}': {}; its opinions are not applied", e.message));
                return None;
            }
        };
        self.stack.push(loc.clone());
        let layer = self.compose(&loc, layer);
        self.stack.pop();
        Some((loc, layer))
    }

    /// Flatten `layer` (read from `loc`): its sublayers, then every arc.
    pub fn compose(&mut self, loc: &Loc, mut layer: Layer) -> Layer {
        if self.stack.is_empty() {
            self.stack.push(loc.clone());
        }
        for key in ["relocates", "layerRelocates"] {
            if layer.meta.iter().any(|m| m.key == key) {
                self.note("USD_COMPOSITION_UNSUPPORTED", format!("layer metadata '{key}' in {} is not applied", loc.label()));
            }
        }
        let subs: Vec<String> =
            layer.meta.iter().filter(|m| m.key == "subLayers").flat_map(|m| m.value.items().into_iter().filter_map(asset_of).collect::<Vec<_>>()).collect();
        for s in subs {
            if let Some((_, sub)) = self.load(loc, &s, "subLayers") {
                *self.applied.entry("subLayers").or_default() += 1;
                for wp in &sub.prims {
                    match layer.prims.iter_mut().find(|p| p.name == wp.name) {
                        Some(sp) => merge(sp, wp),
                        None => layer.prims.push(wp.clone()),
                    }
                }
                merge_meta(
                    &mut layer.meta,
                    &sub.meta.iter().filter(|m| !ARC_KEYS.contains(&m.key.as_str()) && m.key != "defaultPrim").cloned().collect::<Vec<_>>(),
                );
            }
        }
        layer.meta.retain(|m| m.key != "subLayers");
        let snapshot = layer.prims.clone();
        let names: Vec<String> = layer.prims.iter().map(|p| p.name.clone()).collect();
        for (i, n) in names.iter().enumerate() {
            let path = format!("/{n}");
            let mut p = std::mem::replace(&mut layer.prims[i], Prim::new(Spec::Over, "", ""));
            self.resolve(loc, &snapshot, &mut p, &path, 0);
            layer.prims[i] = p;
        }
        layer
    }

    fn resolve(&mut self, loc: &Loc, snapshot: &[Prim], p: &mut Prim, path: &str, depth: usize) {
        if depth > usda::MAX_DEPTH {
            return;
        }
        for key in ["clips", "clipSets"] {
            if p.meta.iter().any(|m| m.key == key) {
                self.note("USD_COMPOSITION_UNSUPPORTED", format!("value clips ('{key}') on {path} are not applied"));
            }
        }
        // Several passes: an arc can bring in further arcs.
        for _ in 0..MAX_ARC_DEPTH {
            let list = arcs(p);
            let selection = p.meta("variants").cloned();
            p.meta.retain(|m| !matches!(m.key.as_str(), "inherits" | "references" | "payload" | "specializes"));
            let mut weak: Vec<Prim> = Vec::new();
            // Inherits, then variants, then references / payloads, then specializes.
            for (kind, v) in list.iter().filter(|(k, _)| *k == "inherits") {
                if let Some(w) = self.internal(snapshot, v, kind, path) {
                    weak.push(w);
                }
            }
            let sets = std::mem::take(&mut p.variant_sets);
            for vs in &sets {
                let sel = selection.as_ref().and_then(|s| s.dict_get(&vs.name)).and_then(Value::as_str).map(str::to_string);
                match sel {
                    Some(s) if !s.is_empty() => match vs.variants.iter().find(|(n, _)| *n == s) {
                        Some((_, body)) => {
                            *self.applied.entry("variants").or_default() += 1;
                            weak.push(body.clone());
                        }
                        None => self.note("USD_COMPOSITION_UNRESOLVED", format!("{path}: variant '{s}' of set '{}' does not exist", vs.name)),
                    },
                    _ => {
                        self.note("USD_COMPOSITION_UNSUPPORTED", format!("{path}: variant set '{}' has no selection; none of its variants is applied", vs.name))
                    }
                }
            }
            for (kind, v) in list.iter().filter(|(k, _)| matches!(*k, "references" | "payload")) {
                let w = match v {
                    Value::Ref(a, _) | Value::Asset(a) if !a.is_empty() => self.external(loc, v, a, kind, path),
                    _ => self.internal(snapshot, v, kind, path),
                };
                if let Some(w) = w {
                    weak.push(w);
                }
            }
            for (kind, v) in list.iter().filter(|(k, _)| *k == "specializes") {
                if let Some(w) = self.internal(snapshot, v, kind, path) {
                    weak.push(w);
                }
            }
            if weak.is_empty() {
                break;
            }
            for w in &weak {
                merge(p, w);
            }
        }
        let names: Vec<String> = p.children.iter().map(|c| c.name.clone()).collect();
        for (i, n) in names.iter().enumerate() {
            let cp = format!("{path}/{n}");
            let mut c = std::mem::replace(&mut p.children[i], Prim::new(Spec::Over, "", ""));
            self.resolve(loc, snapshot, &mut c, &cp, depth + 1);
            p.children[i] = c;
        }
    }

    /// A same-stage arc target, remapped onto `path`.
    fn internal(&mut self, snapshot: &[Prim], v: &Value, kind: &'static str, path: &str) -> Option<Prim> {
        let Some(target) = v.as_path() else {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{path}: {kind} value {v:?} is not understood; not applied"));
            return None;
        };
        if target.is_empty() || path == target || path.starts_with(&format!("{target}/")) {
            self.note("USD_COMPOSITION_UNSUPPORTED", format!("{path}: {kind} to '{target}' targets itself or an ancestor; not applied"));
            return None;
        }
        let Some(src) = find(snapshot, target) else {
            self.note("USD_COMPOSITION_UNRESOLVED", format!("{path}: {kind} target <{target}> does not exist"));
            return None;
        };
        let mut w = src.clone();
        remap_prim(&mut w, target, path);
        *self.applied.entry(kind).or_default() += 1;
        Some(w)
    }

    fn external(&mut self, loc: &Loc, v: &Value, asset: &str, kind: &'static str, path: &str) -> Option<Prim> {
        let (_, sub) = self.load(loc, asset, kind)?;
        let target = match v {
            Value::Ref(_, p) if !p.is_empty() => p.clone(),
            _ => match sub.meta("defaultPrim").and_then(Value::as_str) {
                Some(d) => format!("/{d}"),
                None => match sub.prims.iter().find(|p| p.spec != Spec::Class) {
                    Some(p) => {
                        self.note(
                            "USD_COMPOSITION_UNRESOLVED",
                            format!("{path}: {kind} to '{asset}' names no prim and the layer has no defaultPrim; its first root prim '{}' is used", p.name),
                        );
                        format!("/{}", p.name)
                    }
                    None => {
                        self.note("USD_COMPOSITION_UNRESOLVED", format!("{path}: {kind} to '{asset}': the layer has no prims"));
                        return None;
                    }
                },
            },
        };
        let Some(src) = find(&sub.prims, &target) else {
            self.note("USD_COMPOSITION_UNRESOLVED", format!("{path}: {kind} target <{target}> is not in '{asset}'"));
            return None;
        };
        let mut w = src.clone();
        remap_prim(&mut w, &target, path);
        // The referenced prim's own name and specifier do not carry over.
        w.name = String::new();
        *self.applied.entry(kind).or_default() += 1;
        Some(w)
    }
}

fn asset_of(v: &Value) -> Option<String> {
    match v {
        Value::Asset(a) | Value::Ref(a, _) => Some(a.clone()),
        Value::Str(s) => Some(s.clone()),
        _ => None,
    }
}
