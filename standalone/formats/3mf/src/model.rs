//! Streaming parser for one 3MF model part (3MF Core 1.3 §3–4 plus the
//! production extension's `p:path`). One pass, constant memory beyond the
//! geometry itself: vertices are converted to canonical Y-up metres as they
//! are read.

use crate::archive::{Fail, fail};
use crate::limits::{MAX_LISTED_ERRORS, MAX_XML_DEPTH};
use crate::tally::Tally;
use crate::xml::{self, Ns};
use bw_plugin_abi::*;
use quick_xml::NsReader;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::NamespaceResolver;
use std::io::BufRead;

/// Why parsing stopped early.
#[derive(Debug)]
pub(crate) enum Stop {
    Fail(Fail),
    /// Host code (cancellation).
    Code(i32),
}

impl From<Fail> for Stop {
    fn from(f: Fail) -> Self {
        Self::Fail(f)
    }
}

/// Collected object-level errors (the import fails at the end if any).
#[derive(Debug, Default)]
pub(crate) struct Errors {
    pub listed: Vec<Fail>,
    pub count: usize,
}

impl Errors {
    pub fn push(&mut self, f: Fail) {
        self.count += 1;
        if self.listed.len() < MAX_LISTED_ERRORS {
            self.listed.push(f);
        }
    }
}

/// `model@unit` (ST_Unit) in metres.
pub(crate) fn unit_metres(name: &str) -> Option<f64> {
    Some(match name {
        "micron" => 1e-6,
        "millimeter" => 1e-3,
        "centimeter" => 1e-2,
        "inch" => 0.0254,
        "foot" => 0.3048,
        "meter" => 1.0,
        _ => return None,
    })
}

/// 3MF Z-up model units → canonical Y-up metres: (x, y, z) → (x, z, −y).
pub(crate) fn to_canonical(p: [f64; 3], unit: f64) -> [f64; 3] {
    [p[0] * unit, p[2] * unit, -(p[1] * unit)]
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Geom {
    /// Neither mesh nor components (e.g. slice-only objects).
    None,
    /// `props`: (triangle index, own property attributes), sorted by
    /// triangle; only triangles that wrote `pid`/`p1`/`p2`/`p3`.
    Mesh { positions: Vec<[f32; 3]>, indices: Vec<u32>, props: Vec<(u32, TriProp)> },
    Components(Vec<Comp>),
}

/// `triangle@pid` / `p1` / `p2` / `p3` as written (None: absent or invalid).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TriProp {
    pub pid: Option<u32>,
    pub p: [Option<u32>; 3],
}

/// `<m:texture2d>` (materials extension): an image part and its sampler.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Tex2d {
    pub id: u32,
    pub path: String,
    pub contenttype: String,
    /// `tilestyleu` / `tilestylev` as written (default "wrap").
    pub tile: [String; 2],
    /// `filter` as written (default "auto").
    pub filter: String,
}

/// `<m:texture2dgroup>`: per-index texture coordinates for one texture.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Tex2dGroup {
    pub id: u32,
    pub texid: u32,
    /// (u, v) as written: origin bottom-left.
    pub coords: Vec<[f32; 2]>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Comp {
    pub objectid: u32,
    /// Production extension: absolute part name of the referenced model.
    pub path: Option<String>,
    pub transform: Option<[f64; 12]>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Object {
    pub id: u32,
    pub name: Option<String>,
    /// ST_ObjectType as written (default "model").
    pub otype: String,
    pub geom: Geom,
    /// Failed validation; reported, never emitted.
    pub bad: bool,
    /// `object@pid` / `pindex`: the default property of its triangles.
    pub pid: Option<u32>,
    pub pindex: Option<u32>,
    /// Which of `pid` / `pindex` were written (for the dropped report).
    pub prop_attrs: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    pub objectid: u32,
    pub path: Option<String>,
    pub transform: Option<[f64; 12]>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Model {
    pub unit_name: String,
    pub unit: f64,
    pub objects: Vec<Object>,
    pub items: Vec<Item>,
    /// `<metadata name>` → text, in document order.
    pub metadata: Vec<(String, String)>,
    /// A `<build>` element was present.
    pub has_build: bool,
    /// `<m:texture2d>` resources, in document order.
    pub textures: Vec<Tex2d>,
    /// `<m:texture2dgroup>` resources, in document order.
    pub groups: Vec<Tex2dGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Model,
    ModelMeta,
    Resources,
    Object,
    Mesh,
    Vertices,
    Triangles,
    Components,
    Build,
    ObjMetaGroup,
    Tex2Group,
    /// A vertex / triangle / component / item / object metadata written as
    /// a start tag: children are unexpected.
    Leaf,
    /// Inside a reported, dropped element: nothing below is looked at.
    Skip,
}

struct ObjBuilder {
    id: u32,
    name: Option<String>,
    otype: String,
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    comps: Vec<Comp>,
    props: Vec<(u32, TriProp)>,
    pid: Option<u32>,
    pindex: Option<u32>,
    prop_attrs: Vec<&'static str>,
    has_mesh: bool,
    has_comps: bool,
    first_error: Option<String>,
    errors: usize,
    degenerate: usize,
}

impl ObjBuilder {
    fn error(&mut self, msg: String) {
        self.errors += 1;
        if self.first_error.is_none() {
            self.first_error = Some(msg);
        }
    }
}

struct Parser<'s> {
    part: String,
    tally: &'s mut Tally,
    errors: &'s mut Errors,
    model: Model,
    obj: Option<ObjBuilder>,
    group: Option<Tex2dGroup>,
    meta_name: Option<String>,
    meta_text: String,
    seen_model: bool,
}

/// A parsed component / item reference: object id (None if invalid),
/// production `p:path`, transform, and whether the transform was invalid.
type Ref = (Option<u32>, Option<String>, Option<[f64; 12]>, bool);

const D: u32 = RIG_CAT_DROPPED;
const W: u32 = RIG_CAT_WARNING;

/// Parse one model part. `size_hint` (declared size) only drives progress.
pub(crate) fn parse(
    r: impl BufRead,
    part: &str,
    size_hint: u64,
    tally: &mut Tally,
    errors: &mut Errors,
    progress: &mut dyn FnMut(f32) -> Result<(), i32>,
) -> Result<Model, Stop> {
    let mut p = Parser {
        part: part.to_string(),
        tally,
        errors,
        model: Model { unit_name: "millimeter".into(), unit: 1e-3, objects: Vec::new(), items: Vec::new(), metadata: Vec::new(), has_build: false, textures: Vec::new(), groups: Vec::new() },
        obj: None,
        group: None,
        meta_name: None,
        meta_text: String::new(),
        seen_model: false,
    };
    let mut reader = NsReader::from_reader(r);
    reader.config_mut().check_end_names = true;
    reader.config_mut().expand_empty_elements = false;
    let mut buf = Vec::with_capacity(4096);
    let mut stack: Vec<Ctx> = Vec::with_capacity(16);
    let mut events: u32 = 0;
    loop {
        buf.clear();
        let ev = match reader.read_resolved_event_into(&mut buf) {
            Ok((res, ev)) => {
                let ns = Ns::of(&res);
                (ns, ev)
            }
            Err(e) => return Err(p.xml_fail(&e.to_string(), reader.error_position()).into()),
        };
        let (ns, ev) = ev;
        events = events.wrapping_add(1);
        if events.is_multiple_of(1 << 16) {
            let pos = reader.buffer_position();
            progress(if size_hint > 0 { (pos as f64 / size_hint as f64).min(1.0) as f32 } else { 0.0 }).map_err(Stop::Code)?;
        }
        match ev {
            Event::Start(e) => {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err(fail("3MF_XML_DEPTH", format!("{}: elements nest deeper than {MAX_XML_DEPTH} levels", p.part)).into());
                }
                let parent = stack.last().copied();
                let ctx = p.open(parent, &ns, &e, reader.resolver())?;
                stack.push(ctx);
            }
            Event::Empty(e) => {
                let parent = stack.last().copied();
                let ctx = p.open(parent, &ns, &e, reader.resolver())?;
                p.close(ctx);
            }
            Event::End(_) => {
                let Some(ctx) = stack.pop() else {
                    return Err(p.xml_fail("unmatched end tag", reader.buffer_position()).into());
                };
                p.close(ctx);
            }
            Event::Text(t) => {
                let s = t.xml10_content().map_err(|e| p.xml_fail(&e.to_string(), reader.buffer_position()))?;
                p.text(stack.last().copied(), &s);
            }
            Event::CData(t) => {
                let s = t.xml10_content().map_err(|e| p.xml_fail(&e.to_string(), reader.buffer_position()))?;
                p.text(stack.last().copied(), &s);
            }
            Event::GeneralRef(r) => {
                let s = match r.resolve_char_ref() {
                    Ok(Some(c)) => c.to_string(),
                    Ok(None) => {
                        let name = r.decode().map_err(|e| p.xml_fail(&e.to_string(), reader.buffer_position()))?;
                        match quick_xml::escape::resolve_predefined_entity(&name) {
                            Some(v) => v.to_string(),
                            None => return Err(p.xml_fail(&format!("undefined entity '&{name};'"), reader.buffer_position()).into()),
                        }
                    }
                    Err(e) => return Err(p.xml_fail(&e.to_string(), reader.buffer_position()).into()),
                };
                p.text(stack.last().copied(), &s);
            }
            Event::Comment(_) => p.tally.add("3MF_XML_COMMENTS_DROPPED", D, RIG_SEV_INFO, "XML comments in model parts not kept", 1),
            Event::PI(_) => p.tally.add("3MF_XML_PI_DROPPED", D, RIG_SEV_INFO, "XML processing instructions in model parts not kept", 1),
            Event::Decl(d) => {
                if let Some(Ok(enc)) = d.encoding()
                    && !enc.eq_ignore_ascii_case(b"utf-8")
                {
                    return Err(fail("3MF_XML", format!("{}: encoding '{}' declared; 3MF XML must be UTF-8", p.part, String::from_utf8_lossy(&enc))).into());
                }
            }
            Event::DocType(_) => return Err(fail("3MF_DTD", format!("{}: DOCTYPE declarations are not allowed in 3MF (Core §3.1)", p.part)).into()),
            Event::Eof => break,
        }
    }
    if !stack.is_empty() {
        return Err(p.xml_fail("unexpected end of document (unclosed elements)", reader.buffer_position()).into());
    }
    if !p.seen_model {
        return Err(fail("3MF_MODEL", format!("{}: no <model> element", p.part)).into());
    }
    Ok(p.model)
}

impl Parser<'_> {
    fn xml_fail(&self, msg: &str, pos: u64) -> Fail {
        fail("3MF_XML", format!("{}: malformed XML at byte {pos}: {msg}", self.part))
    }

    fn unexpected(&mut self, e: &BytesStart<'_>, ns: &Ns) -> Ctx {
        let q = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        match ns {
            Ns::Material => self.tally.keyword("3MF_MATERIALS_DROPPED", D, RIG_SEV_MEDIUM, "materials, colours and textures (materials extension) not imported", &q),
            Ns::Beam => self.tally.keyword("3MF_BEAM_LATTICE_DROPPED", D, RIG_SEV_MEDIUM, "beam lattice geometry not imported", &q),
            Ns::Slice => self.tally.keyword("3MF_SLICES_DROPPED", D, RIG_SEV_MEDIUM, "slice stacks not imported", &q),
            Ns::TriangleSets => self.tally.keyword("3MF_TRIANGLE_SETS_DROPPED", D, RIG_SEV_LOW, "triangle sets (named triangle groups) not imported", &q),
            _ => self.tally.keyword("3MF_ELEMENTS_DROPPED", D, RIG_SEV_MEDIUM, "unsupported or unexpected elements not imported (with their content)", &q),
        }
        Ctx::Skip
    }

    /// Core elements may be unqualified only when the file declares no
    /// default namespace at all (non-conforming, tolerated).
    fn core(&mut self, ns: &Ns) -> bool {
        match ns {
            Ns::Core => true,
            Ns::None => {
                self.tally.add("3MF_NO_NAMESPACE", W, RIG_SEV_LOW, "elements without the 3MF core namespace read as core elements", 1);
                true
            }
            _ => false,
        }
    }

    fn open(&mut self, parent: Option<Ctx>, ns: &Ns, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<Ctx, Stop> {
        let name = e.local_name();
        let name = name.as_ref();
        let Some(parent) = parent else {
            if name == b"model" && self.core(ns) && !self.seen_model {
                self.seen_model = true;
                self.model_attrs(e, res)?;
                return Ok(Ctx::Model);
            }
            return Err(fail("3MF_MODEL", format!("{}: root element is <{}>, not <model>", self.part, String::from_utf8_lossy(e.name().as_ref()))).into());
        };
        if parent == Ctx::Skip {
            return Ok(Ctx::Skip);
        }
        let core = matches!(ns, Ns::Core | Ns::None) && self.core(ns);
        Ok(match (parent, core, name) {
            (Ctx::Model, true, b"metadata") => {
                self.meta_name = None;
                self.meta_text.clear();
                self.attrs(e, res, "metadata", |p, ns, l, a| match (ns, l) {
                    (Ns::None, b"name") => {
                        p.meta_name = Some(xml::text(a).map_err(|m| fail("3MF_XML", format!("{}: {m}", p.part)))?);
                        Ok(true)
                    }
                    (Ns::None, b"preserve" | b"type") => {
                        p.tally.add("3MF_METADATA_ATTRIBUTES_DROPPED", D, RIG_SEV_INFO, "metadata 'preserve' / 'type' attributes not kept", 1);
                        Ok(true)
                    }
                    _ => Ok(false),
                })?;
                Ctx::ModelMeta
            }
            (Ctx::Model, true, b"resources") => Ctx::Resources,
            (Ctx::Model, true, b"build") => {
                self.model.has_build = true;
                self.attrs(e, res, "build", |_, _, _, _| Ok(false))?;
                Ctx::Build
            }
            (Ctx::Resources, true, b"object") => {
                self.open_object(e, res)?;
                Ctx::Object
            }
            (Ctx::Resources, true, b"basematerials") => {
                self.tally.keyword("3MF_MATERIALS_DROPPED", D, RIG_SEV_MEDIUM, "materials, colours and textures (materials extension) not imported", "basematerials");
                Ctx::Skip
            }
            (Ctx::Resources, false, b"texture2d") if ns == &Ns::Material => {
                self.texture2d(e, res)?;
                Ctx::Leaf
            }
            (Ctx::Resources, false, b"texture2dgroup") if ns == &Ns::Material => {
                self.texture2dgroup(e, res)?;
                Ctx::Tex2Group
            }
            (Ctx::Tex2Group, false, b"tex2coord") if ns == &Ns::Material => {
                self.tex2coord(e, res)?;
                Ctx::Leaf
            }
            (Ctx::Object, true, b"mesh") => {
                if let Some(o) = self.obj.as_mut() {
                    if o.has_mesh || o.has_comps {
                        o.error("has more than one <mesh>/<components>".into());
                    }
                    o.has_mesh = true;
                }
                Ctx::Mesh
            }
            (Ctx::Object, true, b"components") => {
                if let Some(o) = self.obj.as_mut() {
                    if o.has_mesh || o.has_comps {
                        o.error("has more than one <mesh>/<components>".into());
                    }
                    o.has_comps = true;
                }
                Ctx::Components
            }
            (Ctx::Object, true, b"metadatagroup") => Ctx::ObjMetaGroup,
            (Ctx::ObjMetaGroup, true, b"metadata") => {
                let mut n = String::new();
                self.attrs(e, res, "metadata", |p, ns, l, a| {
                    if ns == &Ns::None && l == b"name" {
                        n = xml::text(a).map_err(|m| fail("3MF_XML", format!("{}: {m}", p.part)))?;
                    }
                    Ok(true)
                })?;
                self.tally.keyword("3MF_OBJECT_METADATA_DROPPED", D, RIG_SEV_LOW, "per-object metadata not imported", &n);
                Ctx::Leaf
            }
            (Ctx::Mesh, true, b"vertices") => Ctx::Vertices,
            (Ctx::Mesh, true, b"triangles") => Ctx::Triangles,
            (Ctx::Vertices, true, b"vertex") => {
                self.vertex(e, res)?;
                Ctx::Leaf
            }
            (Ctx::Triangles, true, b"triangle") => {
                self.triangle(e, res)?;
                Ctx::Leaf
            }
            (Ctx::Components, true, b"component") => {
                self.component(e, res)?;
                Ctx::Leaf
            }
            (Ctx::Build, true, b"item") => {
                self.item(e, res)?;
                Ctx::Leaf
            }
            _ => self.unexpected(e, ns),
        })
    }

    fn close(&mut self, ctx: Ctx) {
        match ctx {
            Ctx::ModelMeta => {
                let text = std::mem::take(&mut self.meta_text);
                match self.meta_name.take() {
                    Some(n) if !n.is_empty() => {
                        if self.model.metadata.iter().any(|(k, _)| *k == n) {
                            self.tally.keyword("3MF_METADATA_DUPLICATE", W, RIG_SEV_LOW, "duplicate model metadata names: the first value was kept", &n);
                        } else {
                            self.model.metadata.push((n, text));
                        }
                    }
                    _ => self.tally.add("3MF_METADATA_UNNAMED", D, RIG_SEV_LOW, "model metadata without a name not imported", 1),
                }
            }
            Ctx::Object => self.close_object(),
            Ctx::Tex2Group => {
                if let Some(g) = self.group.take() {
                    self.model.groups.push(g);
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, ctx: Option<Ctx>, s: &str) {
        match ctx {
            Some(Ctx::ModelMeta) => self.meta_text.push_str(s),
            Some(Ctx::Skip) => {}
            _ if s.trim().is_empty() => {}
            _ => self.tally.add("3MF_TEXT_DROPPED", D, RIG_SEV_LOW, "character data outside metadata not imported", 1),
        }
    }

    /// Visit every attribute: namespace declarations are skipped,
    /// `p:UUID` is counted, `f` handles the rest (returns whether it used
    /// the attribute); anything unhandled is reported by qualified name.
    fn attrs(
        &mut self,
        e: &BytesStart<'_>,
        res: &NamespaceResolver,
        elem: &str,
        mut f: impl FnMut(&mut Self, &Ns, &[u8], &quick_xml::events::attributes::Attribute<'_>) -> Result<bool, Stop>,
    ) -> Result<(), Stop> {
        for a in e.attributes() {
            let a = a.map_err(|err| fail("3MF_XML", format!("{}: bad attribute on <{elem}>: {err}", self.part)))?;
            if a.key.as_namespace_binding().is_some() {
                continue;
            }
            let (ns, local) = if a.key.prefix().is_some() {
                let (r, l) = res.resolve_attribute(a.key);
                (Ns::of(&r), l)
            } else {
                (Ns::None, a.key.local_name())
            };
            let local = local.as_ref();
            if ns == Ns::Production && local == b"UUID" {
                self.tally.add("3MF_UUIDS_DROPPED", D, RIG_SEV_INFO, "production-extension UUIDs (p:UUID) not kept", 1);
                continue;
            }
            if !f(self, &ns, local, &a)? {
                let k = format!("{elem}@{}", xml::qname(&a));
                match ns {
                    Ns::Slice => self.tally.keyword("3MF_SLICES_DROPPED", D, RIG_SEV_MEDIUM, "slice stacks not imported", &k),
                    Ns::Material => self.tally.keyword("3MF_MATERIALS_DROPPED", D, RIG_SEV_MEDIUM, "materials, colours and textures (materials extension) not imported", &k),
                    _ => self.tally.keyword("3MF_ATTRIBUTES_DROPPED", D, RIG_SEV_LOW, "unsupported or vendor attributes not imported", &k),
                }
            }
        }
        Ok(())
    }

    fn model_attrs(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        // Declared namespaces nobody here understands.
        for a in e.attributes().flatten() {
            if a.key.as_namespace_binding().is_some()
                && let Ns::Other(uri) = Ns::of_uri(&a.value)
            {
                self.tally.keyword("3MF_UNKNOWN_NAMESPACES", W, RIG_SEV_LOW, "namespaces declared that this importer does not understand (their content is reported as dropped)", &uri);
            }
        }
        let mut required: Option<String> = None;
        let mut recommended: Option<String> = None;
        self.attrs(e, res, "model", |p, ns, l, a| {
            let v = || xml::text(a).map_err(|m| Stop::Fail(fail("3MF_XML", m)));
            match (ns, l) {
                (Ns::None, b"unit") => {
                    let u = v()?;
                    let m = unit_metres(&u).ok_or_else(|| fail("3MF_UNIT", format!("{}: unknown unit '{u}' (micron, millimeter, centimeter, inch, foot or meter)", p.part)))?;
                    p.model.unit_name = u;
                    p.model.unit = m;
                }
                (Ns::None, b"requiredextensions") => required = Some(v()?),
                (Ns::None, b"recommendedextensions") => recommended = Some(v()?),
                (Ns::Other(u), b"lang") if u == "http://www.w3.org/XML/1998/namespace" => {
                    p.tally.add("3MF_LANGUAGE_DROPPED", D, RIG_SEV_INFO, "xml:lang (language of the model's text) not kept", 1);
                }
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        // The materials extension is understood for texture2d / texture2dgroup;
        // its colour and material groups are dropped with a report.
        let supported = |n: &Ns| matches!(n, Ns::Core | Ns::Production | Ns::Material);
        if let Some(req) = required {
            let bad: Vec<String> = req.split_ascii_whitespace().filter(|pfx| !supported(&xml::prefix_ns(res, pfx))).map(|pfx| format!("{pfx} ({})", xml::prefix_ns(res, pfx).label())).collect();
            if !bad.is_empty() {
                return Err(fail(
                    "3MF_REQUIRED_EXTENSION",
                    format!("{}: the model requires unsupported extension(s): {}; 3MF Core §3.4 forbids processing it without them", self.part, bad.join(", ")),
                )
                .into());
            }
        }
        if let Some(rec) = recommended {
            for pfx in rec.split_ascii_whitespace() {
                let n = xml::prefix_ns(res, pfx);
                if !supported(&n) {
                    self.tally.keyword("3MF_RECOMMENDED_EXTENSION", W, RIG_SEV_MEDIUM, "recommended extensions not supported: design intent they carry is lost", &format!("{pfx} ({})", n.label()));
                }
            }
        }
        Ok(())
    }

    fn open_object(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let mut b = ObjBuilder {
            id: 0,
            name: None,
            otype: "model".into(),
            positions: Vec::new(),
            indices: Vec::new(),
            comps: Vec::new(),
            props: Vec::new(),
            pid: None,
            pindex: None,
            prop_attrs: Vec::new(),
            has_mesh: false,
            has_comps: false,
            first_error: None,
            errors: 0,
            degenerate: 0,
        };
        let mut id_ok = false;
        self.attrs(e, res, "object", |p, ns, l, a| {
            if ns != &Ns::None {
                return Ok(false);
            }
            match l {
                b"id" => {
                    if let Some(id) = xml::index(&a.value).filter(|&i| i > 0) {
                        b.id = id;
                        id_ok = true;
                    } else {
                        b.error(format!("invalid id '{}'", String::from_utf8_lossy(&a.value)));
                    }
                }
                b"name" => b.name = Some(xml::text(a).map_err(|m| fail("3MF_XML", format!("{}: {m}", p.part)))?),
                b"type" => b.otype = xml::text(a).map_err(|m| fail("3MF_XML", format!("{}: {m}", p.part)))?,
                b"thumbnail" => p.tally.add("3MF_THUMBNAILS_DROPPED", D, RIG_SEV_LOW, "thumbnail images not imported", 1),
                b"partnumber" => p.tally.add("3MF_PARTNUMBERS_DROPPED", D, RIG_SEV_LOW, "object / item part numbers not kept", 1),
                // Resolved against the texture groups at emission; whatever is
                // not a texture reference is reported there.
                b"pid" => {
                    b.pid = xml::index(&a.value);
                    b.prop_attrs.push("object@pid");
                }
                b"pindex" => {
                    b.pindex = xml::index(&a.value);
                    b.prop_attrs.push("object@pindex");
                }
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        if !id_ok && b.first_error.is_none() {
            b.error("has no id".into());
        }
        if !matches!(b.otype.as_str(), "model" | "solidsupport" | "support" | "surface" | "other") {
            b.error(format!("unknown object type '{}'", b.otype));
        }
        self.obj = Some(b);
        Ok(())
    }

    fn close_object(&mut self) {
        let Some(mut b) = self.obj.take() else { return };
        let n = b.positions.len();
        if n > u32::MAX as usize {
            b.error(format!("has {n} vertices (more than 2^32)"));
        } else if let Some((t, &v)) = b.indices.iter().enumerate().find(|&(_, &v)| v as usize >= n) {
            b.error(format!("triangle {} references vertex {v}, but the mesh has {n} vertices", t / 3));
        }
        if b.has_comps && b.otype != "model" {
            // The type is ignored on component objects (Core §4.1).
            self.tally.add("3MF_COMPONENT_TYPE_IGNORED", D, RIG_SEV_INFO, "object type on component objects ignored (Core §4.1)", 1);
        }
        self.tally.add("3MF_DEGENERATE_TRIANGLES", D, RIG_SEV_LOW, "triangles repeating a vertex index (zero area, Core §4.1.4 forbids them) dropped", b.degenerate);
        let bad = b.errors > 0;
        if let Some(first) = &b.first_error {
            let label = match &b.name {
                Some(nm) => format!("object {} ('{nm}')", b.id),
                None => format!("object {}", b.id),
            };
            let more = if b.errors > 1 { format!(" (+{} more problem(s) in this object)", b.errors - 1) } else { String::new() };
            self.errors.push(fail("3MF_BAD_OBJECT", format!("{}: {label} {first}{more}", self.part)));
        }
        let geom = if b.has_comps {
            Geom::Components(b.comps)
        } else if b.has_mesh {
            Geom::Mesh { positions: b.positions, indices: b.indices, props: b.props }
        } else {
            Geom::None
        };
        self.model.objects.push(Object { id: b.id, name: b.name, otype: b.otype, geom, bad, pid: b.pid, pindex: b.pindex, prop_attrs: b.prop_attrs });
    }

    fn vertex(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let mut v = [f64::NAN; 3];
        self.attrs(e, res, "vertex", |_, ns, l, a| {
            if ns != &Ns::None {
                return Ok(false);
            }
            let i = match l {
                b"x" => 0,
                b"y" => 1,
                b"z" => 2,
                _ => return Ok(false),
            };
            v[i] = xml::number(&a.value).unwrap_or(f64::INFINITY);
            Ok(true)
        })?;
        let unit = self.model.unit;
        let Some(o) = self.obj.as_mut() else { return Ok(()) };
        if v.iter().any(|c| !c.is_finite()) {
            o.error(format!("vertex {} has a missing or invalid coordinate", o.positions.len()));
            o.positions.push([0.0; 3]);
            return Ok(());
        }
        let c = to_canonical(v, unit);
        let f = c.map(|x| x as f32);
        if f.iter().any(|x| !x.is_finite()) {
            o.error(format!("vertex {} is out of the f32 range", o.positions.len()));
            o.positions.push([0.0; 3]);
            return Ok(());
        }
        o.positions.push(f);
        Ok(())
    }

    fn triangle(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let mut t: [Option<u32>; 3] = [None; 3];
        let mut bad = false;
        let mut prop = TriProp { pid: None, p: [None; 3] };
        let mut props = false;
        self.attrs(e, res, "triangle", |_, ns, l, a| {
            if ns != &Ns::None {
                return Ok(false);
            }
            let i = match l {
                b"v1" => 0,
                b"v2" => 1,
                b"v3" => 2,
                b"pid" => {
                    props = true;
                    prop.pid = xml::index(&a.value);
                    return Ok(true);
                }
                b"p1" | b"p2" | b"p3" => {
                    props = true;
                    prop.p[usize::from(l[1] - b'1')] = xml::index(&a.value);
                    return Ok(true);
                }
                _ => return Ok(false),
            };
            t[i] = xml::index(&a.value);
            bad |= t[i].is_none();
            Ok(true)
        })?;
        let Some(o) = self.obj.as_mut() else { return Ok(()) };
        let tri = o.indices.len() / 3;
        match t {
            [Some(a), Some(b), Some(c)] if !bad => {
                if a == b || b == c || a == c {
                    o.degenerate += 1;
                } else {
                    if props && let Ok(k) = u32::try_from(tri) {
                        o.props.push((k, prop));
                    }
                    o.indices.extend([a, b, c]);
                }
            }
            _ => o.error(format!("triangle {tri} has a missing or invalid vertex index")),
        }
        Ok(())
    }

    fn texture2d(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let (mut id, mut path, mut ct) = (None, None, String::new());
        let (mut tile, mut filter) = (["wrap".to_string(), "wrap".to_string()], "auto".to_string());
        self.attrs(e, res, "texture2d", |p, ns, l, a| {
            let v = || xml::text(a).map_err(|m| Stop::Fail(fail("3MF_XML", format!("{}: {m}", p.part))));
            match (ns, l) {
                (Ns::None, b"id") => id = xml::index(&a.value),
                (Ns::None, b"path") => path = Some(v()?),
                (Ns::None, b"contenttype") => ct = v()?,
                (Ns::None, b"tilestyleu") => tile[0] = v()?,
                (Ns::None, b"tilestylev") => tile[1] = v()?,
                (Ns::None, b"filter") => filter = v()?,
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        match (id, path) {
            (Some(id), Some(path)) => self.model.textures.push(Tex2d { id, path, contenttype: ct, tile, filter }),
            _ => self.tally.add("3MF_TEXTURE_INVALID", D, RIG_SEV_MEDIUM, "texture2d resources without a valid id or path not imported", 1),
        }
        Ok(())
    }

    fn texture2dgroup(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let (mut id, mut texid) = (None, None);
        self.attrs(e, res, "texture2dgroup", |_, ns, l, a| {
            match (ns, l) {
                (Ns::None, b"id") => id = xml::index(&a.value),
                (Ns::None, b"texid") => texid = xml::index(&a.value),
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        match (id, texid) {
            (Some(id), Some(texid)) => self.group = Some(Tex2dGroup { id, texid, coords: Vec::new() }),
            _ => {
                self.tally.add("3MF_TEXTURE_INVALID", D, RIG_SEV_MEDIUM, "texture2d resources without a valid id or path not imported", 1);
                self.group = None;
            }
        }
        Ok(())
    }

    fn tex2coord(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let mut uv = [f64::NAN; 2];
        self.attrs(e, res, "tex2coord", |_, ns, l, a| {
            let i = match (ns, l) {
                (Ns::None, b"u") => 0,
                (Ns::None, b"v") => 1,
                _ => return Ok(false),
            };
            uv[i] = xml::number(&a.value).unwrap_or(f64::NAN);
            Ok(true)
        })?;
        let f = uv.map(|x| x as f32);
        let ok = f.iter().all(|x| x.is_finite());
        if !ok {
            self.tally.add("3MF_TEXCOORD_INVALID", W, RIG_SEV_LOW, "tex2coord elements with a missing or invalid u/v replaced by (0, 0)", 1);
        }
        if let Some(g) = self.group.as_mut() {
            g.coords.push(if ok { f } else { [0.0, 0.0] });
        }
        Ok(())
    }

    fn reference(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver, elem: &str) -> Result<Ref, Stop> {
        let (mut id, mut path, mut tr, mut bad_tr) = (None, None, None, false);
        let mut id_bad = false;
        self.attrs(e, res, elem, |p, ns, l, a| {
            match (ns, l) {
                (Ns::None, b"objectid") => {
                    id = xml::index(&a.value);
                    id_bad = id.is_none();
                }
                (Ns::None, b"transform") => {
                    tr = xml::matrix(&a.value);
                    bad_tr = tr.is_none();
                }
                (Ns::None, b"partnumber") => p.tally.add("3MF_PARTNUMBERS_DROPPED", D, RIG_SEV_LOW, "object / item part numbers not kept", 1),
                (Ns::Production, b"path") => path = Some(xml::text(a).map_err(|m| fail("3MF_XML", format!("{}: {m}", p.part)))?),
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        Ok((if id_bad { None } else { id }, path, tr, bad_tr))
    }

    fn component(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let (id, path, transform, bad_tr) = self.reference(e, res, "component")?;
        let Some(o) = self.obj.as_mut() else { return Ok(()) };
        let k = o.comps.len();
        match id {
            None => o.error(format!("component {k} has a missing or invalid objectid")),
            Some(_) if bad_tr => o.error(format!("component {k} has an invalid transform (12 finite numbers required)")),
            Some(objectid) => o.comps.push(Comp { objectid, path, transform }),
        }
        Ok(())
    }

    fn item(&mut self, e: &BytesStart<'_>, res: &NamespaceResolver) -> Result<(), Stop> {
        let (id, path, transform, bad_tr) = self.reference(e, res, "item")?;
        let k = self.model.items.len();
        match id {
            None => self.errors.push(fail("3MF_BAD_ITEM", format!("{}: build item {k} has a missing or invalid objectid", self.part))),
            Some(_) if bad_tr => self.errors.push(fail("3MF_BAD_ITEM", format!("{}: build item {k} has an invalid transform (12 finite numbers required)", self.part))),
            Some(objectid) => self.model.items.push(Item { objectid, path, transform }),
        }
        Ok(())
    }
}
