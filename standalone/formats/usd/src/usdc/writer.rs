//! [`Layer`] → Crate file (ADR-0075).
//!
//! The writer encodes the layer model the USDA parser produces, so the
//! `.usdc` exporter is the USDA exporter's text parsed back and re-encoded:
//! one scene mapping, two encodings. The layout is the one the reader
//! accepts (and pxr reads, checked with Blender 5.3's OpenUSD 26.08):
//! the bootstrap, the value data (each distinct value written once), then
//! TOKENS, STRINGS, FIELDS, FIELDSETS, PATHS and SPECS and the table of
//! contents. Integer sections use the Crate integer coding and every
//! structural section is LZ4 compressed. Typed values follow the attribute
//! type or, for metadata, the Sdf field type; anything without a Crate
//! encoding is listed in the returned notes instead of being dropped
//! silently. Output depends only on the layer, so it is deterministic.

use super::codec::{compress, encode_ints};
use super::{MAGIC, f32_to_half, ty};
use crate::usda::{DictEntry, Layer, Meta, Prim, Prop, Spec, Value};
use std::collections::{BTreeMap, HashMap};

/// Crate version written: 0.8.0 (payload list ops with layer offsets),
/// raised to 0.9.0 only when a `timecode` value is present, as pxr does.
pub const WRITE_VERSION: (u8, u8, u8) = (0, 8, 0);
const TIMECODE_VERSION: (u8, u8, u8) = (0, 9, 0);

const BOOTSTRAP: usize = 88;
const ARRAY: u64 = 1 << 63;
const INLINED: u64 = 1 << 62;

const SPEC_ATTRIBUTE: i64 = 1;
const SPEC_PRIM: i64 = 6;
const SPEC_PSEUDO_ROOT: i64 = 7;
const SPEC_RELATIONSHIP: i64 = 8;
const SPEC_VARIANT: i64 = 10;
const SPEC_VARIANT_SET: i64 = 11;

fn rep(t: u8, flags: u64, payload: u64) -> u64 {
    flags | (u64::from(t) << 48) | (payload & 0xFFFF_FFFF_FFFF)
}

/// Sdf metadata fields the writer knows: USDA key, Crate field name and
/// how the value is typed.
#[derive(Clone, Copy)]
enum Kind {
    /// A plain value of this Crate type.
    Val(u8),
    /// An array of this Crate type.
    Arr(u8),
    Dict,
    ListOp(u8),
    StringVec,
    VariantMap,
}

fn field_of(key: &str) -> Option<(&'static str, Kind)> {
    use Kind::*;
    Some(match key {
        "doc" => ("documentation", Val(ty::STRING)),
        "comment" => ("comment", Val(ty::STRING)),
        "defaultPrim" => ("defaultPrim", Val(ty::TOKEN)),
        "upAxis" => ("upAxis", Val(ty::TOKEN)),
        "metersPerUnit" => ("metersPerUnit", Val(ty::DOUBLE)),
        "kilogramsPerUnit" => ("kilogramsPerUnit", Val(ty::DOUBLE)),
        "timeCodesPerSecond" => ("timeCodesPerSecond", Val(ty::DOUBLE)),
        "framesPerSecond" => ("framesPerSecond", Val(ty::DOUBLE)),
        "startTimeCode" => ("startTimeCode", Val(ty::DOUBLE)),
        "endTimeCode" => ("endTimeCode", Val(ty::DOUBLE)),
        "customLayerData" => ("customLayerData", Dict),
        "subLayers" => ("subLayers", StringVec),
        "kind" => ("kind", Val(ty::TOKEN)),
        "active" => ("active", Val(ty::BOOL)),
        "hidden" => ("hidden", Val(ty::BOOL)),
        "instanceable" => ("instanceable", Val(ty::BOOL)),
        "displayName" => ("displayName", Val(ty::STRING)),
        "displayGroup" => ("displayGroup", Val(ty::STRING)),
        "customData" => ("customData", Dict),
        "assetInfo" => ("assetInfo", Dict),
        "apiSchemas" => ("apiSchemas", ListOp(ty::TOKEN_LIST_OP)),
        "references" => ("references", ListOp(ty::REFERENCE_LIST_OP)),
        "payload" => ("payload", ListOp(ty::PAYLOAD_LIST_OP)),
        "inherits" => ("inheritPaths", ListOp(ty::PATH_LIST_OP)),
        "specializes" => ("specializes", ListOp(ty::PATH_LIST_OP)),
        "variantSets" => ("variantSetNames", ListOp(ty::STRING_LIST_OP)),
        "variants" => ("variantSelection", VariantMap),
        "interpolation" => ("interpolation", Val(ty::TOKEN)),
        "elementSize" => ("elementSize", Val(ty::INT)),
        "colorSpace" => ("colorSpace", Val(ty::TOKEN)),
        "connectability" => ("connectability", Val(ty::TOKEN)),
        "renderType" => ("renderType", Val(ty::TOKEN)),
        "allowedTokens" => ("allowedTokens", Arr(ty::TOKEN)),
        _ => return None,
    })
}

#[derive(Default)]
struct Paths {
    /// (parent, signed element token, text, children)
    nodes: Vec<(usize, i64, String, Vec<usize>)>,
    by_text: HashMap<String, usize>,
    /// Index of the empty path, when one is referenced (not encoded).
    empty: Option<usize>,
}

struct W {
    data: Vec<u8>,
    blobs: HashMap<Vec<u8>, u64>,
    tokens: Vec<String>,
    tok_ix: HashMap<String, u32>,
    strings: Vec<u32>,
    str_ix: HashMap<String, u32>,
    paths: Paths,
    fields: Vec<(u32, u64)>,
    field_ix: HashMap<(u32, u64), u32>,
    fieldsets: Vec<u32>,
    fs_ix: HashMap<Vec<u32>, u32>,
    /// (path, field set, spec type)
    specs: Vec<(i64, i64, i64)>,
    notes: BTreeMap<String, usize>,
    timecode: bool,
}

type Res<T> = Result<T, String>;

fn num(v: &Value) -> Res<f64> {
    v.as_f64().ok_or_else(|| format!("{v:?} is not a number"))
}

impl W {
    fn note(&mut self, m: String) {
        *self.notes.entry(m).or_default() += 1;
    }

    fn token(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.tok_ix.get(s) {
            return i;
        }
        let i = self.tokens.len() as u32;
        self.tokens.push(s.to_string());
        self.tok_ix.insert(s.to_string(), i);
        i
    }

    fn string(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.str_ix.get(s) {
            return i;
        }
        let t = self.token(s);
        let i = self.strings.len() as u32;
        self.strings.push(t);
        self.str_ix.insert(s.to_string(), i);
        i
    }

    /// Path index of an absolute path text (prims, variant selections and
    /// one trailing property), adding its ancestors to the tree.
    fn path(&mut self, text: &str) -> Res<u32> {
        if text.is_empty() {
            if self.paths.empty.is_none() {
                self.paths.empty = Some(self.paths.nodes.len());
                self.paths.nodes.push((usize::MAX, 0, String::new(), vec![]));
            }
            return Ok(self.paths.empty.unwrap_or(0) as u32);
        }
        if let Some(&i) = self.paths.by_text.get(text) {
            return Ok(i as u32);
        }
        let Some(mut s) = text.strip_prefix('/') else { return Err(format!("path <{text}> is not absolute")) };
        let mut cur = 0usize;
        while !s.is_empty() {
            let (elem, prop, rest) = if s.starts_with('{') {
                let end = s.find('}').ok_or_else(|| format!("path <{text}> has an unclosed variant selection"))?;
                (&s[..=end], false, &s[end + 1..])
            } else if let Some(p) = s.strip_prefix('.') {
                (p, true, "")
            } else if let Some(r) = s.strip_prefix('/') {
                s = r;
                continue;
            } else {
                let end = s.find(['/', '.', '{']).unwrap_or(s.len());
                (&s[..end], false, &s[end..])
            };
            if elem.is_empty() || elem.contains('[') {
                return Err(format!("path <{text}> is not a prim or property path"));
            }
            cur = self.child(cur, elem, prop);
            s = rest;
        }
        Ok(cur as u32)
    }

    fn child(&mut self, parent: usize, elem: &str, prop: bool) -> usize {
        let base = self.paths.nodes[parent].2.clone();
        let text = if prop {
            format!("{base}.{elem}")
        } else if base == "/" {
            format!("/{elem}")
        } else if elem.starts_with('{') || base.ends_with('}') {
            format!("{base}{elem}")
        } else {
            format!("{base}/{elem}")
        };
        if let Some(&i) = self.paths.by_text.get(&text) {
            return i;
        }
        let t = i64::from(self.token(elem));
        let i = self.paths.nodes.len();
        self.paths.nodes.push((parent, if prop { -t } else { t }, text.clone(), vec![]));
        self.paths.nodes[parent].3.push(i);
        self.paths.by_text.insert(text, i);
        i
    }

    /// Out-of-line data, each distinct byte string written once.
    fn blob(&mut self, b: Vec<u8>) -> u64 {
        if let Some(&o) = self.blobs.get(&b) {
            return o;
        }
        let o = self.data.len() as u64;
        self.data.extend_from_slice(&b);
        self.blobs.insert(b, o);
        o
    }

    // ------------------------------------------------------------ values

    /// One element of type `t` (arrays and out-of-line scalars).
    fn elem(&mut self, t: u8, v: &Value, out: &mut Vec<u8>) -> Res<()> {
        match t {
            ty::BOOL => out.push(u8::from(v.as_bool().ok_or_else(|| format!("{v:?} is not a bool"))?)),
            ty::UCHAR => out.push(num(v)? as u8),
            ty::INT => out.extend((num(v)? as i32).to_le_bytes()),
            ty::UINT => out.extend((num(v)? as u32).to_le_bytes()),
            ty::INT64 => out.extend((num(v)? as i64).to_le_bytes()),
            ty::UINT64 => out.extend((num(v)? as u64).to_le_bytes()),
            ty::HALF => out.extend(f32_to_half(num(v)? as f32).to_le_bytes()),
            ty::FLOAT => out.extend((num(v)? as f32).to_le_bytes()),
            ty::DOUBLE | ty::TIME_CODE => out.extend(num(v)?.to_le_bytes()),
            ty::STRING | ty::ASSET => {
                let s = str_of(v)?;
                out.extend(self.string(s).to_le_bytes());
            }
            ty::TOKEN => {
                let s = str_of(v)?;
                out.extend(self.token(s).to_le_bytes());
            }
            ty::MATRIX2D | ty::MATRIX3D | ty::MATRIX4D => {
                let n = usize::from(t - ty::MATRIX2D) + 2;
                let f = v.floats().filter(|f| f.len() == n * n).ok_or_else(|| format!("{v:?} is not a {n}x{n} matrix"))?;
                f.iter().for_each(|x| out.extend(x.to_le_bytes()));
            }
            ty::QUATD | ty::QUATF | ty::QUATH => {
                // USDA (real, i, j, k) → Crate (i, j, k, real).
                let mut f = v.floats().filter(|f| f.len() == 4).ok_or_else(|| format!("{v:?} is not a quaternion"))?;
                f.rotate_left(1);
                comps(out, &f, [0u8, 1, 2][usize::from(t - ty::QUATD)]);
            }
            t => {
                let (n, kind) = ty::vec_shape(t).ok_or_else(|| format!("value type {t} has no Crate encoding"))?;
                let f = v.floats().filter(|f| f.len() == n).ok_or_else(|| format!("{v:?} does not have {n} components"))?;
                comps(out, &f, kind);
            }
        }
        Ok(())
    }

    /// Rep of a typed value: arrays and non-trivial scalars out of line.
    fn typed(&mut self, t: u8, array: bool, v: &Value) -> Res<u64> {
        if t == ty::TIME_CODE {
            self.timecode = true;
        }
        if matches!(v, Value::None) {
            return Ok(rep(ty::VALUE_BLOCK, INLINED, 0));
        }
        if array {
            let items = match v {
                Value::List(xs) => xs.as_slice(),
                _ => return Err(format!("{v:?} is not an array")),
            };
            if items.is_empty() {
                return Ok(rep(t, ARRAY, 0));
            }
            let mut b = (items.len() as u64).to_le_bytes().to_vec();
            for x in items {
                self.elem(t, x, &mut b)?;
            }
            let at = self.blob(b);
            return Ok(rep(t, ARRAY, at));
        }
        let inl = |p: u64| Ok(rep(t, INLINED, p));
        match t {
            ty::BOOL => inl(u64::from(v.as_bool().ok_or_else(|| format!("{v:?} is not a bool"))?)),
            ty::UCHAR => inl(u64::from(num(v)? as u8)),
            ty::INT => inl(u64::from(num(v)? as i32 as u32)),
            ty::UINT => inl(u64::from(num(v)? as u32)),
            ty::HALF => inl(u64::from(f32_to_half(num(v)? as f32))),
            ty::FLOAT => inl(u64::from((num(v)? as f32).to_bits())),
            ty::STRING => {
                let s = self.string(str_of(v)?);
                inl(u64::from(s))
            }
            ty::TOKEN | ty::ASSET => {
                let s = self.token(str_of(v)?);
                inl(u64::from(s))
            }
            // A double that a float holds exactly is inlined, as pxr does
            // (pxr reads time codes out of line only).
            ty::DOUBLE if (num(v)? as f32) as f64 == num(v)? || num(v)?.is_nan() => inl(u64::from((num(v)? as f32).to_bits())),
            // pxr reads values of 4 bytes or less from the rep itself, so a
            // half2 is always inlined as its two halves.
            t if t == ty::VEC2D + 2 => {
                let f = v.floats().filter(|f| f.len() == 2).ok_or_else(|| format!("{v:?} does not have 2 components"))?;
                inl(u64::from(f32_to_half(f[0] as f32)) | (u64::from(f32_to_half(f[1] as f32)) << 16))
            }
            t => {
                let mut b = Vec::new();
                self.elem(t, v, &mut b)?;
                let at = self.blob(b);
                Ok(rep(t, 0, at))
            }
        }
    }

    /// Rep of a value spelled with a USDA type name (`float3[]`, `dictionary`...).
    fn named(&mut self, name: &str, v: &Value) -> Res<u64> {
        if name == "dictionary" {
            return match v {
                Value::Dict(es) => self.dict(es),
                Value::None => Ok(rep(ty::VALUE_BLOCK, INLINED, 0)),
                _ => Err(format!("{v:?} is not a dictionary")),
            };
        }
        let (base, array) = match name.strip_suffix("[]") {
            Some(b) => (b, true),
            None => (name, false),
        };
        let t = ty::of_name(base).ok_or_else(|| format!("value type '{name}' has no Crate encoding"))?;
        self.typed(t, array, v)
    }

    fn dict(&mut self, es: &[DictEntry]) -> Res<u64> {
        let mut b = (es.len() as u64).to_le_bytes().to_vec();
        for e in es {
            let name = if e.ty.is_empty() { infer(&e.value).ok_or_else(|| format!("dictionary entry '{}' has no type", e.key))? } else { e.ty.clone() };
            let r = self.named(&name, &e.value).map_err(|m| format!("dictionary entry '{}': {m}", e.key))?;
            b.extend(self.string(&e.key).to_le_bytes());
            // The rep follows its relative offset directly.
            b.extend(8i64.to_le_bytes());
            b.extend(r.to_le_bytes());
        }
        let at = self.blob(b);
        Ok(rep(ty::DICTIONARY, 0, at))
    }

    fn samples(&mut self, t: u8, array: bool, s: &[(f64, Value)]) -> Res<u64> {
        let mut times = (s.len() as u64).to_le_bytes().to_vec();
        s.iter().for_each(|(t, _)| times.extend(t.to_le_bytes()));
        let times_at = self.blob(times);
        let mut reps = Vec::with_capacity(s.len());
        for (_, v) in s {
            reps.push(self.typed(t, array, v)?);
        }
        let mut b = 8i64.to_le_bytes().to_vec();
        b.extend(rep(ty::DOUBLE_VECTOR, 0, times_at).to_le_bytes());
        b.extend(8i64.to_le_bytes());
        b.extend((reps.len() as u64).to_le_bytes());
        reps.iter().for_each(|r| b.extend(r.to_le_bytes()));
        let at = self.blob(b);
        Ok(rep(ty::TIME_SAMPLES, 0, at))
    }

    /// A list op from metadata entries with their op prefixes.
    fn list_op(&mut self, t: u8, ms: &[&Meta]) -> Res<u64> {
        // explicit, added, prepended, appended, deleted, ordered
        let mut lists: [Option<&Value>; 6] = [None; 6];
        let mut explicit = false;
        for m in ms {
            let slot = match m.op.as_str() {
                "" => {
                    explicit = true;
                    0
                }
                "add" => 1,
                "prepend" => 2,
                "append" => 3,
                "delete" => 4,
                "reorder" => 5,
                op => return Err(format!("list op '{op}' is unknown")),
            };
            lists[slot] = Some(&m.value);
        }
        if explicit {
            lists[1..].iter_mut().for_each(|l| *l = None);
        }
        let mut b = vec![0u8];
        if explicit {
            b[0] |= 1;
        }
        for (i, l) in lists.iter().enumerate() {
            let Some(v) = l else { continue };
            if i == 0 && matches!(v, Value::None) {
                b[0] |= 2;
                b.extend(0u64.to_le_bytes());
                continue;
            }
            b[0] |= [2u8, 4, 32, 64, 8, 16][i];
            let items = v.items();
            b.extend((items.len() as u64).to_le_bytes());
            for x in items {
                match t {
                    ty::TOKEN_LIST_OP => b.extend(self.token(str_of(x)?).to_le_bytes()),
                    ty::STRING_LIST_OP => b.extend(self.string(str_of(x)?).to_le_bytes()),
                    ty::PATH_LIST_OP => {
                        let p = x.as_path().ok_or_else(|| format!("{x:?} is not a path"))?.to_string();
                        b.extend(self.path(&p)?.to_le_bytes());
                    }
                    _ => {
                        let (asset, prim) = match x {
                            Value::Ref(a, p) => (a.clone(), p.clone()),
                            Value::Asset(a) => (a.clone(), String::new()),
                            Value::Path(p) => (String::new(), p.clone()),
                            x => return Err(format!("{x:?} is not a reference")),
                        };
                        b.extend(self.string(&asset).to_le_bytes());
                        b.extend(self.path(&prim)?.to_le_bytes());
                        // Identity layer offset (the USDA parser keeps none).
                        b.extend(0f64.to_le_bytes());
                        b.extend(1f64.to_le_bytes());
                        if t == ty::REFERENCE_LIST_OP {
                            // Empty customData dictionary.
                            b.extend(0u64.to_le_bytes());
                        }
                    }
                }
            }
        }
        let at = self.blob(b);
        Ok(rep(t, 0, at))
    }

    /// Rep of a metadata field, grouped by key (several list-op entries
    /// form one list op; otherwise the last entry wins, as in USDA).
    fn meta_field(&mut self, kind: Kind, ms: &[&Meta]) -> Res<u64> {
        let last = &ms[ms.len() - 1].value;
        match kind {
            Kind::Val(t) => self.typed(t, false, last),
            Kind::Arr(t) => {
                let v = match last {
                    Value::List(_) => last.clone(),
                    v => Value::List(vec![v.clone()]),
                };
                self.typed(t, true, &v)
            }
            Kind::Dict => self.named("dictionary", last),
            Kind::ListOp(t) => self.list_op(t, ms),
            Kind::StringVec => {
                let items = last.items();
                let mut b = (items.len() as u64).to_le_bytes().to_vec();
                for x in items {
                    let s = match x {
                        Value::Asset(a) => a.as_str(),
                        x => str_of(x)?,
                    };
                    b.extend(self.string(s).to_le_bytes());
                }
                let at = self.blob(b);
                Ok(rep(ty::STRING_VECTOR, 0, at))
            }
            Kind::VariantMap => {
                let Value::Dict(es) = last else { return Err(format!("{last:?} is not a variant selection")) };
                let mut b = (es.len() as u64).to_le_bytes().to_vec();
                for e in es {
                    b.extend(self.string(&e.key).to_le_bytes());
                    b.extend(self.string(str_of(&e.value)?).to_le_bytes());
                }
                let at = self.blob(b);
                Ok(rep(ty::VARIANT_SELECTION_MAP, 0, at))
            }
        }
    }

    fn metas(&mut self, at: &str, meta: &[Meta], out: &mut Vec<(String, u64)>) {
        let mut keys: Vec<&str> = Vec::new();
        for m in meta {
            if !keys.contains(&m.key.as_str()) {
                keys.push(&m.key);
            }
        }
        for key in keys {
            let ms: Vec<&Meta> = meta.iter().filter(|m| m.key == key).collect();
            let Some((field, kind)) = field_of(key) else {
                self.note(format!("metadata '{key}' has no known Crate type and is not written"));
                continue;
            };
            match self.meta_field(kind, &ms) {
                Ok(r) => out.push((field.to_string(), r)),
                Err(e) => self.note(format!("metadata '{key}' of {at} is not written: {e}")),
            }
        }
    }

    /// Store a field set and return its index (its first entry).
    fn field_set(&mut self, fields: Vec<(String, u64)>) -> i64 {
        let ids: Vec<u32> = fields
            .into_iter()
            .map(|(name, r)| {
                let t = self.token(&name);
                let next = self.fields.len() as u32;
                *self.field_ix.entry((t, r)).or_insert_with(|| {
                    self.fields.push((t, r));
                    next
                })
            })
            .collect();
        if let Some(&i) = self.fs_ix.get(&ids) {
            return i64::from(i);
        }
        let start = self.fieldsets.len() as u32;
        self.fieldsets.extend(&ids);
        self.fieldsets.push(u32::MAX);
        self.fs_ix.insert(ids, start);
        i64::from(start)
    }

    fn spec(&mut self, path: &str, fields: Vec<(String, u64)>, t: i64) -> Res<()> {
        let p = i64::from(self.path(path)?);
        let fs = self.field_set(fields);
        self.specs.push((p, fs, t));
        Ok(())
    }

    fn tokens_field(&mut self, name: &str, items: &[String], out: &mut Vec<(String, u64)>) {
        if items.is_empty() {
            return;
        }
        let mut b = (items.len() as u64).to_le_bytes().to_vec();
        for s in items {
            b.extend(self.token(s).to_le_bytes());
        }
        let at = self.blob(b);
        out.push((name.to_string(), rep(ty::TOKEN_VECTOR, 0, at)));
    }

    /// A prim (`variant`: a variant body, which has no specifier or type).
    fn prim(&mut self, path: &str, p: &Prim, variant: bool) -> Res<()> {
        let mut f = Vec::new();
        if !variant {
            let s = match p.spec {
                Spec::Def => 0,
                Spec::Over => 1,
                Spec::Class => 2,
            };
            f.push(("specifier".to_string(), rep(ty::SPECIFIER, INLINED, s)));
            if !p.ty.is_empty() {
                let t = self.token(&p.ty);
                f.push(("typeName".to_string(), rep(ty::TOKEN, INLINED, u64::from(t))));
            }
        }
        self.metas(path, &p.meta, &mut f);
        let props: Vec<String> = p.props.iter().map(|x| x.name.clone()).collect();
        let kids: Vec<String> = p.children.iter().map(|x| x.name.clone()).collect();
        let sets: Vec<String> = p.variant_sets.iter().map(|x| x.name.clone()).collect();
        self.tokens_field("properties", &props, &mut f);
        self.tokens_field("primChildren", &kids, &mut f);
        self.tokens_field("variantSetChildren", &sets, &mut f);
        self.spec(path, f, if variant { SPEC_VARIANT } else { SPEC_PRIM })?;
        for pr in &p.props {
            self.prop(&format!("{path}.{}", pr.name), pr)?;
        }
        let base = if path.ends_with('}') { path.to_string() } else { format!("{path}/") };
        for c in &p.children {
            self.prim(&format!("{base}{}", c.name), c, false)?;
        }
        for vs in &p.variant_sets {
            let mut f = Vec::new();
            let names: Vec<String> = vs.variants.iter().map(|v| v.0.clone()).collect();
            self.tokens_field("variantChildren", &names, &mut f);
            self.spec(&format!("{path}{{{}=}}", vs.name), f, SPEC_VARIANT_SET)?;
            for (name, body) in &vs.variants {
                self.prim(&format!("{path}{{{}={name}}}", vs.name), body, true)?;
            }
        }
        Ok(())
    }

    fn prop(&mut self, path: &str, pr: &Prop) -> Res<()> {
        let mut f = Vec::new();
        if pr.custom {
            f.push(("custom".to_string(), rep(ty::BOOL, INLINED, 1)));
        }
        if pr.is_rel {
            // pxr marks every relationship uniform.
            f.push(("variability".to_string(), rep(ty::VARIABILITY, INLINED, 1)));
            if let Some(t) = &pr.targets {
                match self.path_list(t) {
                    Ok(r) => f.push(("targetPaths".to_string(), r)),
                    Err(e) => self.note(format!("targets of {path} are not written: {e}")),
                }
            }
        } else {
            let tn = if pr.array { format!("{}[]", pr.ty) } else { pr.ty.clone() };
            let t = self.token(&tn);
            f.push(("typeName".to_string(), rep(ty::TOKEN, INLINED, u64::from(t))));
            if pr.uniform {
                f.push(("variability".to_string(), rep(ty::VARIABILITY, INLINED, 1)));
            }
            let ct = ty::of_name(&pr.ty);
            if let Some(v) = &pr.default {
                match ct.ok_or_else(|| format!("type '{tn}' has no Crate encoding")).and_then(|t| self.typed(t, pr.array, v)) {
                    Ok(r) => f.push(("default".to_string(), r)),
                    Err(e) => self.note(format!("default of {path} is not written: {e}")),
                }
            }
            if let Some(s) = &pr.samples {
                match ct.ok_or_else(|| format!("type '{tn}' has no Crate encoding")).and_then(|t| self.samples(t, pr.array, s)) {
                    Ok(r) => f.push(("timeSamples".to_string(), r)),
                    Err(e) => self.note(format!("time samples of {path} are not written: {e}")),
                }
            }
            if let Some(c) = &pr.connect {
                match self.path_list(c) {
                    Ok(r) => f.push(("connectionPaths".to_string(), r)),
                    Err(e) => self.note(format!("connections of {path} are not written: {e}")),
                }
            }
        }
        self.metas(path, &pr.meta, &mut f);
        self.spec(path, f, if pr.is_rel { SPEC_RELATIONSHIP } else { SPEC_ATTRIBUTE })
    }

    /// Explicit path list op (USDA `rel x = [...]` / `.connect = ...`).
    fn path_list(&mut self, v: &Value) -> Res<u64> {
        let m = Meta { op: String::new(), key: String::new(), value: if matches!(v, Value::None) { Value::List(vec![]) } else { v.clone() } };
        self.list_op(ty::PATH_LIST_OP, &[&m])
    }

    // ------------------------------------------------------------ sections

    fn cints(out: &mut Vec<u8>, v: &[i64]) {
        let c = compress(&encode_ints(v, false));
        out.extend((c.len() as u64).to_le_bytes());
        out.extend(c);
    }

    fn encode_paths(&self) -> (Vec<i64>, Vec<i64>, Vec<i64>) {
        let n = &self.paths.nodes;
        let mut size = vec![1usize; n.len()];
        // Children always come after their parent, so a reverse sweep sums subtrees.
        for i in (1..n.len()).rev() {
            if Some(i) != self.paths.empty {
                let p = n[i].0;
                size[p] += size[i];
            }
        }
        let (mut pi, mut el, mut jm) = (Vec::new(), Vec::new(), Vec::new());
        // (node, has a next sibling)
        let mut stack = vec![(0usize, false)];
        while let Some((i, sib)) = stack.pop() {
            let kids = &n[i].3;
            pi.push(i as i64);
            el.push(n[i].1);
            jm.push(match (kids.is_empty(), sib) {
                (true, false) => -2,
                (true, true) => 0,
                (false, false) => -1,
                (false, true) => size[i] as i64,
            });
            for (k, &c) in kids.iter().enumerate().rev() {
                stack.push((c, k + 1 < kids.len()));
            }
        }
        (pi, el, jm)
    }
}

fn comps(out: &mut Vec<u8>, f: &[f64], kind: u8) {
    for &x in f {
        match kind {
            0 => out.extend(x.to_le_bytes()),
            1 => out.extend((x as f32).to_le_bytes()),
            2 => out.extend(f32_to_half(x as f32).to_le_bytes()),
            _ => out.extend((x as i32).to_le_bytes()),
        }
    }
}

fn str_of(v: &Value) -> Res<&str> {
    match v {
        Value::Str(s) | Value::Ident(s) | Value::Asset(s) => Ok(s),
        v => Err(format!("{v:?} is not text")),
    }
}

/// A USDA type for an untyped dictionary value.
fn infer(v: &Value) -> Option<String> {
    Some(
        match v {
            Value::Str(_) => "string",
            Value::Asset(_) => "asset",
            Value::Num(_, true) => "int",
            Value::Num(_, false) => "double",
            Value::Ident(s) if s == "true" || s == "false" => "bool",
            Value::Dict(_) => "dictionary",
            Value::List(xs) if xs.iter().all(|x| matches!(x, Value::Str(_))) => "string[]",
            _ => return None,
        }
        .to_string(),
    )
}

/// Encode a layer as Crate. Returns the file and one note per kind of
/// data that has no Crate encoding (with counts).
pub fn write(layer: &Layer) -> Result<(Vec<u8>, Vec<String>), String> {
    let mut w = W {
        data: vec![0u8; BOOTSTRAP],
        blobs: HashMap::new(),
        tokens: vec![],
        tok_ix: HashMap::new(),
        strings: vec![],
        str_ix: HashMap::new(),
        paths: Paths::default(),
        fields: vec![],
        field_ix: HashMap::new(),
        fieldsets: vec![],
        fs_ix: HashMap::new(),
        specs: vec![],
        notes: BTreeMap::new(),
        timecode: false,
    };
    // Token 0 is the empty token, so no property element is ever `-0`.
    w.token("");
    w.paths.nodes.push((usize::MAX, 0, "/".into(), vec![]));
    w.paths.by_text.insert("/".into(), 0);

    let mut f = Vec::new();
    w.metas("the layer", &layer.meta, &mut f);
    let roots: Vec<String> = layer.prims.iter().map(|p| p.name.clone()).collect();
    w.tokens_field("primChildren", &roots, &mut f);
    w.spec("/", f, SPEC_PSEUDO_ROOT)?;
    for p in &layer.prims {
        w.prim(&format!("/{}", p.name), p, false)?;
    }

    // Structural sections.
    let mut sections: Vec<(&str, Vec<u8>)> = Vec::new();
    let raw: Vec<u8> = w.tokens.iter().flat_map(|t| t.bytes().chain([0])).collect();
    let mut s = (w.tokens.len() as u64).to_le_bytes().to_vec();
    let c = compress(&raw);
    s.extend((raw.len() as u64).to_le_bytes());
    s.extend((c.len() as u64).to_le_bytes());
    s.extend(c);
    sections.push(("TOKENS", s));

    let mut s = (w.strings.len() as u64).to_le_bytes().to_vec();
    w.strings.iter().for_each(|t| s.extend(t.to_le_bytes()));
    sections.push(("STRINGS", s));

    let mut s = (w.fields.len() as u64).to_le_bytes().to_vec();
    W::cints(&mut s, &w.fields.iter().map(|f| i64::from(f.0)).collect::<Vec<_>>());
    let reps: Vec<u8> = w.fields.iter().flat_map(|f| f.1.to_le_bytes()).collect();
    let c = compress(&reps);
    s.extend((c.len() as u64).to_le_bytes());
    s.extend(c);
    sections.push(("FIELDS", s));

    let mut s = (w.fieldsets.len() as u64).to_le_bytes().to_vec();
    W::cints(&mut s, &w.fieldsets.iter().map(|&x| i64::from(x)).collect::<Vec<_>>());
    sections.push(("FIELDSETS", s));

    let (pi, el, jm) = w.encode_paths();
    let mut s = (w.paths.nodes.len() as u64).to_le_bytes().to_vec();
    s.extend((pi.len() as u64).to_le_bytes());
    W::cints(&mut s, &pi);
    W::cints(&mut s, &el);
    W::cints(&mut s, &jm);
    sections.push(("PATHS", s));

    let mut s = (w.specs.len() as u64).to_le_bytes().to_vec();
    W::cints(&mut s, &w.specs.iter().map(|x| x.0).collect::<Vec<_>>());
    W::cints(&mut s, &w.specs.iter().map(|x| x.1).collect::<Vec<_>>());
    W::cints(&mut s, &w.specs.iter().map(|x| x.2).collect::<Vec<_>>());
    sections.push(("SPECS", s));

    let mut out = std::mem::take(&mut w.data);
    let mut toc = (sections.len() as u64).to_le_bytes().to_vec();
    for (name, body) in sections {
        let mut n = [0u8; 16];
        n[..name.len()].copy_from_slice(name.as_bytes());
        toc.extend(n);
        toc.extend((out.len() as u64).to_le_bytes());
        toc.extend((body.len() as u64).to_le_bytes());
        out.extend(body);
    }
    let toc_at = out.len() as u64;
    out.extend(toc);
    let v = if w.timecode { TIMECODE_VERSION } else { WRITE_VERSION };
    out[..8].copy_from_slice(MAGIC);
    out[8..11].copy_from_slice(&[v.0, v.1, v.2]);
    out[16..24].copy_from_slice(&toc_at.to_le_bytes());
    let notes = w.notes.iter().map(|(m, n)| if *n > 1 { format!("{m} ({n}x)") } else { m.clone() }).collect();
    Ok((out, notes))
}
