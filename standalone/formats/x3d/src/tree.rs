//! One scene tree for every X3D encoding, and the XML and JSON front ends.
//!
//! The XML encoding (ISO/IEC 19776-1), the ClassicVRML / VRML97 encodings
//! ([`crate::classic`]) and the JSON encoding all produce a [`Doc`]: an
//! arena of [`El`]ements in document order. A node element names its node
//! type, keeps its simple-type fields as raw values ([`Val`], parsed by type
//! only when the importer reads them) and lists its node children with the
//! field each one fills (`containerField` in XML, the field name in the
//! text and JSON encodings). `USE` is resolved while parsing to the latest
//! `DEF` of that name seen so far, so instancing shares one element.
//!
//! Untrusted input: element count, nesting depth and attributes per element
//! are capped; XML resolves only the predefined entities and character
//! references (a DOCTYPE never expands anything); prototype bodies are
//! skipped, so their DEF names never leak into the scene's namespace.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Hard caps for one document.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub max_elements: usize,
    pub max_depth: usize,
    pub max_attrs: usize,
}

pub(crate) const LIMITS: Limits = Limits { max_elements: 2_000_000, max_depth: 256, max_attrs: 256 };

/// A raw field value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Val {
    /// Text as written (XML attribute, JSON scalar, ClassicVRML numbers and
    /// booleans joined by spaces).
    Text(String),
    /// Explicit strings (ClassicVRML quoted strings, JSON string arrays).
    Strs(Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct El {
    /// Node type (`Transform`) or statement (`ROUTE`, `ProtoInstance`).
    pub name: String,
    pub attrs: Vec<(String, Val)>,
    pub children: Vec<usize>,
    /// The parent's field this element fills, when the encoding says so
    /// (XML `containerField`, ClassicVRML / JSON field name).
    pub field: Option<String>,
    /// `USE` target (an earlier `DEF`), resolved while parsing.
    pub use_of: Option<usize>,
    /// `USE` name that did not resolve.
    pub use_missing: Option<String>,
}

impl El {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), attrs: Vec::new(), children: Vec::new(), field: None, use_of: None, use_missing: None }
    }
}

/// How the document was encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Xml,
    Classic,
    Vrml97,
    Json,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Xml => "X3D XML encoding",
            Encoding::Classic => "X3D ClassicVRML encoding",
            Encoding::Vrml97 => "VRML97",
            Encoding::Json => "X3D JSON encoding",
        }
    }
}

/// `UNIT` statement.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Unit {
    pub category: String,
    pub name: String,
    pub factor: f64,
}

/// `ROUTE` statement, field names as written.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Route {
    pub from_node: String,
    pub from_field: String,
    pub to_node: String,
    pub to_field: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Doc {
    pub els: Vec<El>,
    /// The scene root (a synthetic `Scene` element).
    pub scene: usize,
    pub encoding: Encoding,
    /// `X3D version` / header version (`"4.0"`, `"3.3"`, `"2.0"` for VRML97).
    pub version: String,
    pub profile: String,
    pub units: Vec<Unit>,
    pub meta: Vec<(String, String)>,
    pub routes: Vec<Route>,
    /// DEF name → element, the last definition in document order.
    pub defs: HashMap<String, usize>,
    /// PROTO / EXTERNPROTO names declared in the file.
    pub protos: BTreeSet<String>,
    /// Statements skipped by the parser: (what, count).
    pub skipped: BTreeMap<&'static str, usize>,
}

impl Doc {
    pub fn new(encoding: Encoding) -> Self {
        let mut d = Doc {
            els: Vec::new(),
            scene: 0,
            encoding,
            version: String::new(),
            profile: String::new(),
            units: Vec::new(),
            meta: Vec::new(),
            routes: Vec::new(),
            defs: HashMap::new(),
            protos: BTreeSet::new(),
            skipped: BTreeMap::new(),
        };
        d.els.push(El::new("Scene"));
        d
    }

    pub fn skip(&mut self, what: &'static str) {
        *self.skipped.entry(what).or_default() += 1;
    }

    /// Add an element (checked against the element cap).
    pub fn push(&mut self, el: El, lim: &Limits) -> Result<usize, String> {
        if self.els.len() >= lim.max_elements {
            return Err(format!("more than {} nodes", lim.max_elements));
        }
        self.els.push(el);
        Ok(self.els.len() - 1)
    }

    /// Register `DEF` / resolve `USE` for a new element.
    pub fn bind_def_use(&mut self, i: usize) {
        let (def, use_) = (self.sf(i, "DEF").filter(|s| !s.is_empty()), self.sf(i, "USE").filter(|s| !s.is_empty()));
        if let Some(u) = use_ {
            match self.defs.get(&u) {
                Some(&t) => self.els[i].use_of = Some(t),
                None => self.els[i].use_missing = Some(u),
            }
        } else if let Some(d) = def {
            self.defs.insert(d, i);
        }
    }

    /// The element a node stands for (its `USE` target, or itself).
    pub fn target(&self, e: usize) -> usize {
        self.els[e].use_of.unwrap_or(e)
    }

    pub fn name(&self, e: usize) -> &str {
        &self.els[e].name
    }

    pub fn attr(&self, e: usize, key: &str) -> Option<&Val> {
        self.els[e].attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn has(&self, e: usize, key: &str) -> bool {
        self.attr(e, key).is_some()
    }

    /// SFString value.
    pub fn sf(&self, e: usize, key: &str) -> Option<String> {
        match self.attr(e, key)? {
            Val::Text(t) => Some(t.clone()),
            Val::Strs(v) => Some(v.first().cloned().unwrap_or_default()),
        }
    }

    /// MFString value (XML: quoted strings; an unquoted value is one string).
    pub fn mf_strings(&self, e: usize, key: &str) -> Vec<String> {
        match self.attr(e, key) {
            None => Vec::new(),
            Some(Val::Strs(v)) => v.clone(),
            Some(Val::Text(t)) => parse_quoted(t),
        }
    }

    /// Numbers of a numeric field (commas are separators). `Err` names the
    /// first token that is not a number.
    pub fn nums(&self, e: usize, key: &str) -> Result<Option<Vec<f64>>, String> {
        let text = match self.attr(e, key) {
            None => return Ok(None),
            Some(Val::Text(t)) => t.as_str(),
            Some(Val::Strs(_)) => return Err(format!("{}.{key}: strings where numbers are expected", self.name(e))),
        };
        let mut out = Vec::new();
        for tok in text.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()) {
            match parse_number(tok) {
                Some(v) => out.push(v),
                None => return Err(format!("{}.{key}: '{}' is not a number", self.name(e), truncate(tok, 40))),
            }
        }
        Ok(Some(out))
    }

    /// SFBool value (`true`/`false` in XML and JSON, `TRUE`/`FALSE` in the
    /// text encodings).
    pub fn boolean(&self, e: usize, key: &str) -> Result<Option<bool>, String> {
        match self.attr(e, key) {
            None => Ok(None),
            Some(Val::Text(t)) => match t.trim() {
                "true" | "TRUE" => Ok(Some(true)),
                "false" | "FALSE" => Ok(Some(false)),
                other => Err(format!("{}.{key}: '{}' is not a boolean", self.name(e), truncate(other, 40))),
            },
            Some(Val::Strs(_)) => Err(format!("{}.{key}: a string where a boolean is expected", self.name(e))),
        }
    }

    /// Node children of `e` (USE elements included, unresolved).
    pub fn children(&self, e: usize) -> &[usize] {
        &self.els[e].children
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}...", s.chars().take(n).collect::<String>()) }
}

/// X3D numbers: decimal floats and integers, `0x` hexadecimal integers.
pub(crate) fn parse_number(tok: &str) -> Option<f64> {
    let (neg, body) = match tok.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, tok.strip_prefix('+').unwrap_or(tok)),
    };
    if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        let v = u64::from_str_radix(h, 16).ok()? as f64;
        return Some(if neg { -v } else { v });
    }
    if body.is_empty() || !body.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let v: f64 = tok.parse().ok()?;
    v.is_finite().then_some(v)
}

/// MFString in an XML attribute: `"a" "b \"c\""`; unquoted text is one
/// string (a common authoring slip the X3D validators also accept).
pub(crate) fn parse_quoted(t: &str) -> Vec<String> {
    let s = t.trim();
    if !s.starts_with('"') {
        return if s.is_empty() { Vec::new() } else { vec![s.to_string()] };
    }
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut cur = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                }
                '"' => break,
                c => cur.push(c),
            }
        }
        out.push(cur);
    }
    out
}

// ------------------------------------------------------------------ XML

/// Element name, its fields, and its `containerField`.
type XmlAttrs = (String, Vec<(String, Val)>, Option<String>);

fn xml_attrs(e: &BytesStart<'_>, lim: &Limits) -> Result<XmlAttrs, String> {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    let mut field = None;
    for a in e.attributes() {
        let a = a.map_err(|err| format!("<{name}>: bad attribute: {err}"))?;
        if attrs.len() >= lim.max_attrs {
            return Err(format!("<{name}> has more than {} attributes", lim.max_attrs));
        }
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let value = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|err| format!("<{name} {key}>: bad attribute value: {err}"))?.into_owned();
        if key == "containerField" {
            field = Some(value);
        } else {
            attrs.push((key, Val::Text(value)));
        }
    }
    Ok((name, attrs, field))
}

/// Statements of the XML encoding that are not scene-graph nodes.
const XML_SKIPPED: [(&str, &str); 6] = [
    ("ProtoDeclare", "PROTO declaration"),
    ("ExternProtoDeclare", "EXTERNPROTO declaration"),
    ("IMPORT", "IMPORT statement"),
    ("EXPORT", "EXPORT statement"),
    ("IS", "IS statement"),
    ("field", "field declaration"),
];

/// Parse an X3D XML document (root element `<X3D>`).
pub(crate) fn parse_xml(text: &str, lim: &Limits) -> Result<Doc, String> {
    let mut r = Reader::from_str(text);
    {
        let c = r.config_mut();
        c.check_end_names = true;
        c.expand_empty_elements = false;
        c.allow_unmatched_ends = false;
    }
    let mut doc = Doc::new(Encoding::Xml);
    // Stack of open elements: Some(element) for scene nodes, None for
    // statements whose content is not part of the scene graph.
    #[derive(Clone, Copy, PartialEq)]
    enum Open {
        Node(usize),
        Root,
        Head,
        Scene,
        Skip,
    }
    let mut stack: Vec<Open> = Vec::new();
    let mut seen_root = false;
    let mut closed_root = false;
    loop {
        let ev = r.read_event().map_err(|e| format!("XML error near byte {}: {e}", r.error_position()))?;
        let (e, empty) = match ev {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(_) => {
                stack.pop();
                if stack.is_empty() && seen_root {
                    closed_root = true;
                }
                continue;
            }
            Event::GeneralRef(g) => {
                if !g.is_char_ref() {
                    let name = g.decode().map_err(|e| format!("bad entity reference: {e}"))?;
                    if !["lt", "gt", "amp", "apos", "quot"].contains(&name.as_ref()) {
                        return Err(format!("undefined entity '&{name};' (DTD entities are not expanded)"));
                    }
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        if stack.len() >= lim.max_depth {
            return Err(format!("XML nesting deeper than {} elements", lim.max_depth));
        }
        let (name, attrs, field) = xml_attrs(&e, lim)?;
        let parent = stack.last().copied();
        let open = match parent {
            None => {
                if closed_root || seen_root {
                    return Err("more than one XML root element".into());
                }
                if name != "X3D" {
                    return Err(format!("the root element is <{name}>, not <X3D>"));
                }
                seen_root = true;
                for (k, v) in &attrs {
                    if let Val::Text(t) = v {
                        match k.as_str() {
                            "version" => doc.version = t.trim().to_string(),
                            "profile" => doc.profile = t.trim().to_string(),
                            _ => {}
                        }
                    }
                }
                Open::Root
            }
            Some(Open::Root) => match name.as_str() {
                "head" => Open::Head,
                "Scene" => Open::Scene,
                _ => Open::Skip,
            },
            Some(Open::Head) => {
                let get = |k: &str| attrs.iter().find(|(a, _)| a == k).and_then(|(_, v)| if let Val::Text(t) = v { Some(t.clone()) } else { None });
                match name.as_str() {
                    "unit" => {
                        let factor = get("conversionFactor").and_then(|f| parse_number(f.trim())).unwrap_or(1.0);
                        doc.units.push(Unit { category: get("category").unwrap_or_default(), name: get("name").unwrap_or_default(), factor });
                    }
                    "meta" => {
                        if let (Some(n), Some(c)) = (get("name"), get("content")) {
                            doc.meta.push((n, c));
                        }
                    }
                    _ => {}
                }
                Open::Skip
            }
            Some(Open::Skip) => Open::Skip,
            Some(Open::Scene) | Some(Open::Node(_)) => {
                let parent_el = match parent {
                    Some(Open::Node(p)) => p,
                    _ => doc.scene,
                };
                if let Some((_, what)) = XML_SKIPPED.iter().find(|(n, _)| *n == name) {
                    doc.skip(what);
                    if (name == "ProtoDeclare" || name == "ExternProtoDeclare")
                        && let Some((_, Val::Text(n))) = attrs.iter().find(|(k, _)| k == "name")
                    {
                        doc.protos.insert(n.clone());
                    }
                    Open::Skip
                } else if name == "ROUTE" {
                    let get = |k: &str| {
                        attrs
                            .iter()
                            .find(|(a, _)| a == k)
                            .map(|(_, v)| if let Val::Text(t) = v { t.trim().to_string() } else { String::new() })
                            .unwrap_or_default()
                    };
                    doc.routes.push(Route { from_node: get("fromNode"), from_field: get("fromField"), to_node: get("toNode"), to_field: get("toField") });
                    Open::Skip
                } else {
                    let mut el = El::new(name.clone());
                    el.attrs = attrs;
                    el.field = field;
                    let i = doc.push(el, lim)?;
                    doc.bind_def_use(i);
                    doc.els[parent_el].children.push(i);
                    // Script and shader source, and a ProtoInstance's field
                    // values, are not scene content.
                    if matches!(name.as_str(), "Script" | "ShaderPart" | "ShaderProgram" | "ProtoInstance") { Open::Skip } else { Open::Node(i) }
                }
            }
        };
        if !empty {
            stack.push(open);
        } else if stack.is_empty() {
            closed_root = true;
        }
    }
    if !stack.is_empty() {
        return Err("XML ends inside an open element".into());
    }
    if !seen_root {
        return Err("no XML root element".into());
    }
    Ok(doc)
}

// ------------------------------------------------------------------ JSON

/// A JSON value whose objects keep their members in document order.
/// `serde_json::Map` sorts keys (the workspace does not enable
/// `preserve_order`), which would let a `USE` field come before its `DEF`.
#[derive(Debug, Clone)]
enum J {
    Null,
    Bool(bool),
    /// The number as text (`u64` / `i64` exactly, `f64` shortest round trip).
    Number(String),
    String(String),
    Array(Vec<J>),
    Object(Obj),
}

/// Object members in document order.
#[derive(Debug, Clone, Default)]
struct Obj(Vec<(String, J)>);

impl Obj {
    fn get(&self, k: &str) -> Option<&J> {
        self.0.iter().find(|(n, _)| n == k).map(|(_, v)| v)
    }
}

impl<'a> IntoIterator for &'a Obj {
    type Item = &'a (String, J);
    type IntoIter = std::slice::Iter<'a, (String, J)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl J {
    fn get(&self, k: &str) -> Option<&J> {
        self.as_object().and_then(|o| o.get(k))
    }
    fn as_object(&self) -> Option<&Obj> {
        if let J::Object(o) = self { Some(o) } else { None }
    }
    fn as_str(&self) -> Option<&str> {
        if let J::String(s) = self { Some(s) } else { None }
    }
    fn as_f64(&self) -> Option<f64> {
        if let J::Number(n) = self { n.parse().ok() } else { None }
    }
}

impl<'de> serde::Deserialize<'de> for J {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_bool<E>(self, b: bool) -> Result<J, E> {
                Ok(J::Bool(b))
            }
            fn visit_u64<E>(self, n: u64) -> Result<J, E> {
                Ok(J::Number(n.to_string()))
            }
            fn visit_i64<E>(self, n: i64) -> Result<J, E> {
                Ok(J::Number(n.to_string()))
            }
            fn visit_f64<E>(self, n: f64) -> Result<J, E> {
                Ok(J::Number(n.to_string()))
            }
            fn visit_str<E>(self, s: &str) -> Result<J, E> {
                Ok(J::String(s.to_string()))
            }
            fn visit_string<E>(self, s: String) -> Result<J, E> {
                Ok(J::String(s))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(J::Array(v))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v = Vec::new();
                while let Some(kv) = a.next_entry::<String, J>()? {
                    v.push(kv);
                }
                Ok(J::Object(Obj(v)))
            }
        }
        d.deserialize_any(V)
    }
}

fn json_val(v: &J) -> Option<Val> {
    fn flat(v: &J, out: &mut Vec<String>, strs: &mut Vec<String>) {
        match v {
            J::Array(a) => a.iter().for_each(|x| flat(x, out, strs)),
            J::Number(n) => out.push(n.to_string()),
            J::Bool(b) => out.push(b.to_string()),
            J::String(s) => strs.push(s.clone()),
            J::Null | J::Object(_) => {}
        }
    }
    match v {
        J::String(s) => Some(Val::Text(s.clone())),
        J::Number(n) => Some(Val::Text(n.to_string())),
        J::Bool(b) => Some(Val::Text(b.to_string())),
        J::Array(_) => {
            let (mut nums, mut strs) = (Vec::new(), Vec::new());
            flat(v, &mut nums, &mut strs);
            Some(if strs.is_empty() || !nums.is_empty() { Val::Text(nums.join(" ")) } else { Val::Strs(strs) })
        }
        J::Null | J::Object(_) => None,
    }
}

/// Parse an X3D JSON document (`{"X3D": {...}}`).
pub(crate) fn parse_json(text: &str, lim: &Limits) -> Result<Doc, String> {
    let v: J = serde_json::from_str(text).map_err(|e| format!("JSON error: {e}"))?;
    let x3d = v.get("X3D").and_then(J::as_object).ok_or("the JSON document has no \"X3D\" object")?;
    let mut doc = Doc::new(Encoding::Json);
    doc.version = x3d.get("@version").and_then(J::as_str).unwrap_or_default().to_string();
    doc.profile = x3d.get("@profile").and_then(J::as_str).unwrap_or_default().to_string();
    if let Some(head) = x3d.get("head") {
        let list = |k: &str| head.get(k).map(|x| if let J::Array(a) = x { a.clone() } else { vec![x.clone()] }).unwrap_or_default();
        for u in list("unit") {
            let s = |k: &str| u.get(k).and_then(J::as_str).unwrap_or_default().to_string();
            let factor = u.get("@conversionFactor").and_then(|f| f.as_f64().or_else(|| f.as_str().and_then(parse_number))).unwrap_or(1.0);
            doc.units.push(Unit { category: s("@category"), name: s("@name"), factor });
        }
        for m in list("meta") {
            if let (Some(n), Some(c)) = (m.get("@name").and_then(J::as_str), m.get("@content").and_then(J::as_str)) {
                doc.meta.push((n.to_string(), c.to_string()));
            }
        }
    }
    let scene = x3d.get("Scene").ok_or("the JSON document has no \"Scene\"")?;
    let root = doc.scene;
    json_fields(&mut doc, root, scene, lim, 0)?;
    Ok(doc)
}

/// Node fields of a JSON object into element `parent`.
fn json_fields(doc: &mut Doc, parent: usize, obj: &J, lim: &Limits, depth: usize) -> Result<(), String> {
    let Some(map) = obj.as_object() else { return Ok(()) };
    for (k, v) in map {
        if let Some(field) = k.strip_prefix('-') {
            let items: Vec<&J> = match v {
                J::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            for item in items {
                let Some(o) = item.as_object() else { continue };
                for (ty, body) in o {
                    json_node(doc, parent, field, ty, body, lim, depth + 1)?;
                }
            }
        } else if let Some(attr) = k.strip_prefix('@')
            && parent != doc.scene
            && let Some(val) = json_val(v)
        {
            if doc.els[parent].attrs.len() >= lim.max_attrs {
                return Err(format!("{} has more than {} fields", doc.els[parent].name, lim.max_attrs));
            }
            doc.els[parent].attrs.push((attr.to_string(), val));
        }
    }
    Ok(())
}

fn json_node(doc: &mut Doc, parent: usize, field: &str, ty: &str, body: &J, lim: &Limits, depth: usize) -> Result<(), String> {
    if depth >= lim.max_depth {
        return Err(format!("JSON nesting deeper than {} nodes", lim.max_depth));
    }
    if ty.starts_with('#') {
        return Ok(());
    }
    if let Some((_, what)) = XML_SKIPPED.iter().find(|(n, _)| *n == ty) {
        doc.skip(what);
        if (ty == "ProtoDeclare" || ty == "ExternProtoDeclare")
            && let Some(n) = body.get("@name").and_then(J::as_str)
        {
            doc.protos.insert(n.to_string());
        }
        return Ok(());
    }
    if ty == "ROUTE" {
        let s = |k: &str| body.get(k).and_then(J::as_str).unwrap_or_default().trim().to_string();
        doc.routes.push(Route { from_node: s("@fromNode"), from_field: s("@fromField"), to_node: s("@toNode"), to_field: s("@toField") });
        return Ok(());
    }
    let mut el = El::new(ty);
    el.field = Some(field.to_string());
    let i = doc.push(el, lim)?;
    doc.els[parent].children.push(i);
    // Simple fields first, so DEF / USE bind before the children.
    if let Some(map) = body.as_object() {
        for (k, v) in map {
            if let Some(attr) = k.strip_prefix('@')
                && let Some(val) = json_val(v)
            {
                if doc.els[i].attrs.len() >= lim.max_attrs {
                    return Err(format!("{ty} has more than {} fields", lim.max_attrs));
                }
                doc.els[i].attrs.push((attr.to_string(), val));
            }
        }
    }
    doc.bind_def_use(i);
    if matches!(ty, "Script" | "ShaderPart" | "ShaderProgram" | "ProtoInstance") {
        return Ok(());
    }
    if let Some(map) = body.as_object() {
        for (k, v) in map {
            if let Some(f) = k.strip_prefix('-') {
                let items: Vec<&J> = match v {
                    J::Array(a) => a.iter().collect(),
                    other => vec![other],
                };
                for item in items {
                    let Some(o) = item.as_object() else { continue };
                    for (cty, cbody) in o {
                        json_node(doc, i, f, cty, cbody, lim, depth + 1)?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_tree_def_use_units_and_routes() {
        let d = parse_xml(
            r#"<?xml version="1.0"?><!DOCTYPE X3D PUBLIC "x" "y"><X3D profile='Immersive' version='4.0'><head><unit category='length' name='mm' conversionFactor='0.001'/><meta name='title' content='t'/></head>
            <Scene><Transform DEF='T' translation='1 2,3'><Shape DEF='S'><Box size='1 2 3'/></Shape></Transform><Transform><Shape USE='S'/></Transform>
            <ProtoDeclare name='P'><ProtoBody><Group DEF='Hidden'/></ProtoBody></ProtoDeclare><ROUTE fromNode='a' fromField='b' toNode='c' toField='d'/></Scene></X3D>"#,
            &LIMITS,
        )
        .unwrap();
        assert_eq!((d.version.as_str(), d.profile.as_str()), ("4.0", "Immersive"));
        assert_eq!(d.units, vec![Unit { category: "length".into(), name: "mm".into(), factor: 0.001 }]);
        assert_eq!(d.meta, vec![("title".into(), "t".into())]);
        let top = d.children(d.scene).to_vec();
        assert_eq!(top.len(), 2);
        assert_eq!(d.nums(top[0], "translation").unwrap().unwrap(), vec![1.0, 2.0, 3.0]);
        let s = d.children(top[0])[0];
        let u = d.children(top[1])[0];
        assert_eq!(d.target(u), s, "USE resolves to the DEF");
        assert!(!d.defs.contains_key("Hidden"), "prototype bodies have their own namespace");
        assert!(d.protos.contains("P"));
        assert_eq!(d.routes.len(), 1);
        assert!(parse_xml("<X3D><Scene><Box/></Scene></X3D><X3D/>", &LIMITS).is_err());
        assert!(parse_xml("<COLLADA/>", &LIMITS).unwrap_err().contains("not <X3D>"));
        assert!(parse_xml("<!DOCTYPE X3D [<!ENTITY x \"boom\">]><X3D>&x;</X3D>", &LIMITS).unwrap_err().contains("undefined entity"));
        let lim = Limits { max_elements: 4, max_depth: 8, max_attrs: 4 };
        assert!(parse_xml(&format!("<X3D><Scene>{}</Scene></X3D>", "<Group/>".repeat(10)), &lim).unwrap_err().contains("more than"));
    }

    #[test]
    fn values_parse_by_type() {
        let mut d = Doc::new(Encoding::Xml);
        let mut el = El::new("ImageTexture");
        el.attrs = vec![
            ("url".into(), Val::Text(r#""a b.png" "c\"d.jpg""#.into())),
            ("repeatS".into(), Val::Text("false".into())),
            ("bad".into(), Val::Text("1 x".into())),
            ("hex".into(), Val::Text("0xFF -0x10 1e2".into())),
        ];
        let i = d.push(el, &LIMITS).unwrap();
        assert_eq!(d.mf_strings(i, "url"), vec!["a b.png".to_string(), "c\"d.jpg".to_string()]);
        assert_eq!(d.boolean(i, "repeatS").unwrap(), Some(false));
        assert!(d.nums(i, "bad").is_err());
        assert_eq!(d.nums(i, "hex").unwrap().unwrap(), vec![255.0, -16.0, 100.0]);
        assert_eq!(parse_quoted("plain.png"), vec!["plain.png".to_string()]);
        assert_eq!(parse_number("nan"), None);
        assert_eq!(parse_number("inf"), None);
    }

    #[test]
    fn json_tree() {
        let d = parse_json(
            r##"{"X3D":{"@version":"4.0","head":{"unit":[{"@category":"length","@name":"cm","@conversionFactor":0.01}]},
              "Scene":{"-children":[{"#comment":"c"},{"Transform":{"@DEF":"T","@translation":[1,2,3],"-children":[{"Shape":{"-geometry":{"Sphere":{"@radius":2}},
              "-appearance":{"Appearance":{"-texture":{"ImageTexture":{"@url":["a.png","b.png"]}}}}}}]}},{"Transform":{"@USE":"T"}},
              {"ROUTE":{"@fromNode":"a","@fromField":"b","@toNode":"c","@toField":"d"}}]}}}"##,
            &LIMITS,
        )
        .unwrap();
        assert_eq!(d.units[0].factor, 0.01);
        let top = d.children(d.scene).to_vec();
        assert_eq!(top.len(), 2);
        assert_eq!(d.target(top[1]), top[0]);
        let shape = d.children(top[0])[0];
        let kids = d.children(shape).to_vec();
        assert_eq!(d.els[kids[0]].field.as_deref(), Some("geometry"));
        let tex = d.children(kids[1])[0];
        assert_eq!(d.mf_strings(tex, "url"), vec!["a.png".to_string(), "b.png".to_string()]);
        assert_eq!(d.routes.len(), 1);
        assert!(parse_json("{\"x\":1}", &LIMITS).is_err());
    }
}
