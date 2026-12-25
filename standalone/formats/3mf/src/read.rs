//! Package → parsed parts → IR through the host scene API.

use crate::archive::{Fail, Package, fail, norm, resolve_target};
use crate::limits::{self, Limits};
use crate::model::{self, Errors, Geom, Model, Stop, TriProp};
use crate::tally::Tally;
use crate::tex;
use crate::vendor::{self, VendorConfig};
use bw_math::{Mat4, Trs};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{BTreeSet, HashMap};
use std::io::Read as _;

type R<T> = Result<T, i32>;

pub(crate) const REL_MODEL: &str = "http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel";
const REL_THUMBNAIL: &str = "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail";
pub(crate) const REL_TEXTURE: &str = "http://schemas.microsoft.com/3dmanufacturing/2013/01/3dtexture";
const REL_MUST_PRESERVE: &str = "http://schemas.openxmlformats.org/package/2006/relationships/mustpreserve";
const DEFAULT_MODEL: &str = "3D/3dmodel.model";
/// Relative reconstruction error above which a transform counts as sheared.
const SHEAR_TOL: f64 = 1e-5;

const C: u32 = RIG_CAT_CONVERTED;
const D: u32 = RIG_CAT_DROPPED;
const W: u32 = RIG_CAT_WARNING;

/// One parsed model part.
pub(crate) struct Part {
    /// Entry name as stored in the ZIP.
    pub name: String,
    pub model: Model,
}

/// A texture image part read from the package (kept encoded).
pub(crate) struct ImageSlot {
    /// File name of the part.
    pub name: String,
    /// Part name inside the package, without the leading `/`.
    pub uri: String,
    /// `None`: the part is missing or unreadable.
    pub data: Option<Vec<u8>>,
}

/// Outcome of resolving one `texture2d@path`.
pub(crate) enum Img {
    /// The path is not a safe part name; never looked up.
    Rejected,
    Slot(ImageSlot),
}

/// Everything read from the package.
pub(crate) struct Doc {
    /// Texture images by normalised part name.
    pub images: HashMap<String, Img>,
    pub parts: Vec<Part>,
    pub vendor: Option<(&'static str, &'static str, VendorConfig)>,
    pub entries: usize,
    pub decompressed: u64,
}

/// Targets of relationships, by kind, as normalised part names.
#[derive(Default)]
struct Rels {
    thumbnails: BTreeSet<String>,
    textures: BTreeSet<String>,
    must_preserve: BTreeSet<String>,
}

fn rels_name(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn dir_of(part: &str) -> &str {
    part.trim_start_matches('/').rsplit_once('/').map_or("", |(d, _)| d)
}

/// `(Type, Target)` of every `<Relationship>`.
fn parse_rels(bytes: &[u8], part: &str) -> Result<Vec<(String, String)>, Fail> {
    let mut r = Reader::from_reader(bytes);
    r.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut depth = 0usize;
    loop {
        buf.clear();
        let (e, start) = match r.read_event_into(&mut buf).map_err(|e| fail("3MF_RELS", format!("{part}: malformed XML at byte {}: {e}", r.error_position())))? {
            Event::Start(e) => (e, true),
            Event::Empty(e) => (e, false),
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Event::DocType(_) => return Err(fail("3MF_RELS", format!("{part}: DOCTYPE declarations are not accepted"))),
            Event::Eof => break,
            _ => continue,
        };
        if start {
            depth += 1;
            if depth > limits::MAX_XML_DEPTH {
                return Err(fail("3MF_RELS", format!("{part}: elements nest too deeply")));
            }
        }
        if e.local_name().as_ref() == b"Relationship" {
            let mut ty = String::new();
            let mut target = String::new();
            for a in e.attributes().flatten() {
                match a.key.as_ref() {
                    b"Type" => ty = crate::xml::text(&a).unwrap_or_default(),
                    b"Target" => target = crate::xml::text(&a).unwrap_or_default(),
                    _ => {}
                }
            }
            out.push((ty, target));
        }
    }
    Ok(out)
}

/// Read a part's relationships (if any) and record their targets.
fn part_rels(pkg: &mut Package<'_>, part: &str, rels: &mut Rels, tally: &mut Tally) -> Result<Vec<(String, String)>, Fail> {
    let Some(i) = pkg.find(&rels_name(part)) else { return Ok(Vec::new()) };
    let bytes = pkg.read_small(i)?;
    let list = parse_rels(&bytes, &pkg.names[i])?;
    let base = dir_of(part);
    for (ty, target) in &list {
        let t = norm(&resolve_target(base, target));
        match ty.as_str() {
            REL_THUMBNAIL => {
                rels.thumbnails.insert(t);
            }
            REL_TEXTURE => {
                rels.textures.insert(t);
            }
            REL_MUST_PRESERVE => {
                rels.must_preserve.insert(t);
            }
            REL_MODEL => {}
            other => tally.keyword("3MF_RELATIONSHIPS_DROPPED", D, RIG_SEV_INFO, "relationship types not understood (their targets are reported below)", other),
        }
    }
    Ok(list)
}

fn load(host: Host<'_>, bytes: &[u8], limits: Limits, tally: &mut Tally, errors: &mut Errors) -> Result<Doc, Stop> {
    let mut pkg = Package::open(bytes, limits)?;
    for d in &pkg.duplicates {
        tally.keyword("3MF_DUPLICATE_ENTRIES", W, RIG_SEV_MEDIUM, "ZIP entries whose names differ only in case or escaping: the first was used", d);
    }
    match pkg.find("[Content_Types].xml") {
        Some(i) => {
            pkg.read_small(i)?;
        }
        None => tally.add("3MF_CONTENT_TYPES_MISSING", W, RIG_SEV_LOW, "[Content_Types].xml missing (not a conforming OPC package); read anyway", 1),
    }
    let mut rels = Rels::default();
    let root_name = match pkg.find("_rels/.rels") {
        Some(_) => {
            let list = part_rels(&mut pkg, "", &mut rels, tally)?;
            let models: Vec<&(String, String)> = list.iter().filter(|(t, _)| t == REL_MODEL).collect();
            if models.len() > 1 {
                tally.add("3MF_MULTIPLE_ROOT_MODELS", W, RIG_SEV_MEDIUM, "more than one 3D model relationship in _rels/.rels: the first was used", models.len() - 1);
            }
            match models.first() {
                Some((_, target)) => resolve_target("", target),
                None => {
                    tally.add("3MF_RELS_MISSING", W, RIG_SEV_MEDIUM, "no 3D model relationship found: the default part 3D/3dmodel.model was used", 1);
                    DEFAULT_MODEL.to_string()
                }
            }
        }
        None => {
            tally.add("3MF_RELS_MISSING", W, RIG_SEV_MEDIUM, "_rels/.rels missing: the default part 3D/3dmodel.model was used", 1);
            DEFAULT_MODEL.to_string()
        }
    };
    let Some(root) = pkg.find(&root_name) else {
        return Err(fail("3MF_NO_MODEL", format!("the 3D model part '{root_name}' is not in the package")).into());
    };

    // Root part, then parts referenced through p:path, breadth first.
    let mut parts: Vec<Part> = Vec::new();
    let mut queue: Vec<usize> = vec![root];
    let mut seen: BTreeSet<usize> = BTreeSet::from([root]);
    let mut next = 0usize;
    while next < queue.len() {
        let i = queue[next];
        next += 1;
        let name = pkg.names[i].clone();
        part_rels(&mut pkg, &name, &mut rels, tally)?;
        let (lo, hi) = if next == 1 { (0.05f32, 0.85f32) } else { (0.85, 0.9) };
        let model = pkg.stream(i, limits.entry, |r, declared| {
            model::parse(r, &name, declared, tally, errors, &mut |f| host.checkpoint(lo + (hi - lo) * f, "parsing 3MF model"))
        })?;
        let mut refs: Vec<&str> = model.items.iter().filter_map(|it| it.path.as_deref()).collect();
        for o in &model.objects {
            if let Geom::Components(cs) = &o.geom {
                refs.extend(cs.iter().filter_map(|c| c.path.as_deref()));
            }
        }
        for r in refs {
            match pkg.find(r) {
                Some(j) => {
                    if seen.insert(j) {
                        if queue.len() >= limits::MAX_PARTS {
                            return Err(fail("3MF_SIZE_LIMIT", format!("more than {} model parts referenced", limits::MAX_PARTS)).into());
                        }
                        queue.push(j);
                    }
                }
                None => errors.push(fail("3MF_MISSING_PART", format!("{name}: p:path '{r}' names a part that is not in the package"))),
            }
        }
        parts.push(Part { name, model });
    }

    // Texture images named by a texture2dgroup, read once per part name.
    host.checkpoint(0.88, "texture images").map_err(Stop::Code)?;
    let mut images: HashMap<String, Img> = HashMap::new();
    for p in &parts {
        for g in &p.model.groups {
            let Some(t) = p.model.textures.iter().find(|t| t.id == g.texid) else { continue };
            let key = norm(&t.path);
            if images.contains_key(&key) {
                continue;
            }
            let shown: String = t.path.chars().take(200).collect();
            let img = match tex::safe_part(&t.path) {
                Err(why) => {
                    tally.keyword(
                        "3MF_IMAGE_PATH_REJECTED",
                        D,
                        RIG_SEV_MEDIUM,
                        "texture paths that are URLs, drive or network paths or escape the package are never looked up; those textures are dropped",
                        &format!("{shown} ({why})"),
                    );
                    Img::Rejected
                }
                Ok(rel) => {
                    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
                    let data = match pkg.find(&rel) {
                        None => {
                            tally.keyword("3MF_IMAGE_MISSING", D, RIG_SEV_MEDIUM, "texture parts named by texture2d@path that are not in the package; the images are kept without pixels", &rel);
                            None
                        }
                        Some(i) => {
                            let read = pkg.stream(i, limits.entry, |r, declared| -> Result<Vec<u8>, Fail> {
                                let mut v = Vec::with_capacity(usize::try_from(declared).unwrap_or(0));
                                r.read_to_end(&mut v).map_err(|e| fail("3MF_ZIP", format!("cannot read texture '{rel}': {e}")))?;
                                Ok(v)
                            });
                            match read {
                                Ok(v) => {
                                    tally.add("3MF_IMAGES_READ", RIG_CAT_READ, RIG_SEV_INFO, "texture image parts read (kept encoded, never decoded)", 1);
                                    Some(v)
                                }
                                Err(f) => {
                                    tally.keyword("3MF_IMAGE_UNREADABLE", D, RIG_SEV_MEDIUM, "texture parts that could not be read (damaged or over the size limit); the images are kept without pixels", &format!("{rel}: {}", f.message));
                                    None
                                }
                            }
                        }
                    };
                    Img::Slot(ImageSlot { name, uri: rel, data })
                }
            };
            images.insert(key, img);
        }
    }

    host.checkpoint(0.9, "vendor configs").map_err(Stop::Code)?;
    let mut vendor_cfg = None;
    for (file, who) in vendor::CONFIGS {
        let Some(i) = pkg.find(file) else { continue };
        let bytes = pkg.read_small(i)?;
        match vendor::parse(&bytes, file) {
            Ok(c) => {
                if vendor_cfg.is_none() {
                    vendor_cfg = Some((file, who, c));
                } else {
                    tally.keyword("3MF_VENDOR_FILES_DROPPED", D, RIG_SEV_LOW, "vendor (slicer) files not imported", file);
                }
            }
            Err(f) => tally.keyword("3MF_VENDOR_CONFIG_UNREADABLE", W, RIG_SEV_LOW, "vendor config unreadable: its object names were not used", &format!("{file}: {}", f.message)),
        }
    }

    // Every entry not consumed is reported by kind.
    for i in 0..pkg.names.len() {
        if pkg.consumed[i] || pkg.dirs[i] {
            continue;
        }
        let name = pkg.names[i].as_str();
        let key = norm(name);
        let ext = key.rsplit_once('.').map_or("", |(_, e)| e);
        if rels.must_preserve.contains(&key) {
            tally.keyword("3MF_MUST_PRESERVE_DROPPED", W, RIG_SEV_MEDIUM, "parts the producer marked MustPreserve are not carried into the scene", name);
        }
        if rels.thumbnails.contains(&key) || (key.starts_with("metadata/") && matches!(ext, "png" | "jpg" | "jpeg")) {
            tally.keyword("3MF_THUMBNAILS_DROPPED", D, RIG_SEV_LOW, "thumbnail images not imported", name);
        } else if rels.textures.contains(&key) || key.contains("/textures/") || key.starts_with("textures/") {
            tally.keyword("3MF_TEXTURES_DROPPED", D, RIG_SEV_MEDIUM, "texture images not imported (materials extension)", name);
        } else if ext == "model" {
            tally.keyword("3MF_UNREFERENCED_PARTS_DROPPED", D, RIG_SEV_MEDIUM, "model parts not referenced from the root model were not read", name);
        } else if key.starts_with("metadata/") {
            tally.keyword("3MF_VENDOR_FILES_DROPPED", D, RIG_SEV_LOW, "vendor (slicer) files not imported", name);
        } else if ext == "rels" {
            tally.keyword("3MF_RELATIONSHIPS_DROPPED", D, RIG_SEV_INFO, "relationship types not understood (their targets are reported below)", name);
        } else {
            tally.keyword("3MF_PARTS_DROPPED", D, RIG_SEV_LOW, "other package parts not imported", name);
        }
    }
    let decompressed = pkg.used();
    Ok(Doc { images, parts, vendor: vendor_cfg, entries: pkg.names.len(), decompressed })
}

// ------------------------------------------------------------------ transforms

/// 3MF row-vector transform (`[x y z 1] · M`, model units, Z-up) → the
/// canonical column-major local matrix (metres, Y-up): `P · M · Pᵀ` with
/// `P: (x, y, z) → (x, z, −y)`. Exact: P only permutes and negates.
pub(crate) fn canonical_matrix(m: &[f64; 12], unit: f64) -> Mat4 {
    // Column-vector form: A[r][c] = m_cr, t = (m30, m31, m32).
    let a = |r: usize, c: usize| m[c * 3 + r];
    let t = [m[9] * unit, m[10] * unit, m[11] * unit];
    // P = rows (1,0,0), (0,0,1), (0,-1,0).
    let p = |v: [f64; 3]| [v[0], v[2], -v[1]];
    // Columns of A·Pᵀ: Pᵀ e0 = e0, Pᵀ e1 = e2, Pᵀ e2 = -e1.
    let col = |c: usize| [a(0, c), a(1, c), a(2, c)];
    let neg = |v: [f64; 3]| [-v[0], -v[1], -v[2]];
    let cols = [p(col(0)), p(col(2)), p(neg(col(1)))];
    let tt = p(t);
    let mut out = [0.0; 16];
    for (c, v) in cols.iter().enumerate() {
        out[c * 4..c * 4 + 3].copy_from_slice(v);
    }
    out[12..15].copy_from_slice(&tt);
    out[15] = 1.0;
    // `-0.0` from the negations compares equal but prints oddly; normalise.
    out.map(|x| x + 0.0)
}

fn local(tr: Option<&[f64; 12]>, unit: f64, tally: &mut Tally) -> RigTrs {
    let Some(m) = tr else { return RigTrs::IDENTITY };
    let mat = canonical_matrix(m, unit);
    let (trs, err) = Trs::from_mat4(&mat);
    let mag = [0, 1, 2, 4, 5, 6, 8, 9, 10].iter().map(|&i| mat[i].abs()).fold(1.0, f64::max);
    if err > SHEAR_TOL * mag {
        tally.add("3MF_SHEAR", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "sheared transforms decomposed to translation/rotation/scale (the shear is lost)", 1);
    }
    if trs.s.iter().any(|s| *s < 0.0) {
        tally.add("3MF_MIRRORED", W, RIG_SEV_LOW, "mirroring transforms (negative determinant) kept as a negative scale; consumers flip the winding as 3MF requires", 1);
    }
    RigTrs { t: trs.t, r: trs.r, s: trs.s }
}

// ------------------------------------------------------------------ emission

type Key = (usize, u32);

struct Graph<'d> {
    doc: &'d Doc,
    /// (part, object id) → object index in that part.
    index: HashMap<Key, usize>,
    /// Normalised part name → part index.
    parts: HashMap<String, usize>,
}

impl<'d> Graph<'d> {
    fn new(doc: &'d Doc, errors: &mut Errors) -> Self {
        let mut index = HashMap::new();
        for (pi, p) in doc.parts.iter().enumerate() {
            for (oi, o) in p.model.objects.iter().enumerate() {
                if index.insert((pi, o.id), oi).is_some() {
                    errors.push(fail("3MF_DUPLICATE_ID", format!("{}: object id {} is defined twice", p.name, o.id)));
                }
            }
        }
        let parts = doc.parts.iter().enumerate().map(|(i, p)| (norm(&p.name), i)).collect();
        Self { doc, index, parts }
    }

    fn obj(&self, k: Key) -> &'d model::Object {
        &self.doc.parts[k.0].model.objects[self.index[&k]]
    }

    /// The object a reference in part `from` points at.
    fn target(&self, from: usize, id: u32, path: Option<&str>) -> Option<Key> {
        let part = match path {
            Some(p) => *self.parts.get(&norm(p))?,
            None => from,
        };
        self.index.contains_key(&(part, id)).then_some((part, id))
    }

    fn children(&self, k: Key) -> Vec<(Key, Option<&'d [f64; 12]>)> {
        match &self.obj(k).geom {
            Geom::Components(cs) => cs.iter().filter_map(|c| self.target(k.0, c.objectid, c.path.as_deref()).map(|t| (t, c.transform.as_ref()))).collect(),
            _ => Vec::new(),
        }
    }

    /// Check references, cycles and depth below `k`; `state`: 1 = on the
    /// current path, 2 = done.
    fn check(&self, k: Key, depth: usize, state: &mut HashMap<Key, u8>, errors: &mut Errors) -> bool {
        match state.get(&k) {
            Some(2) => return true,
            Some(_) => {
                errors.push(fail("3MF_COMPONENT_CYCLE", format!("{}: object {} contains itself through its components", self.doc.parts[k.0].name, k.1)));
                return false;
            }
            None => {}
        }
        if depth > limits::MAX_NESTING {
            errors.push(fail("3MF_NESTING_TOO_DEEP", format!("components nest deeper than {} levels below a build item", limits::MAX_NESTING)));
            return false;
        }
        state.insert(k, 1);
        let mut ok = true;
        if let Geom::Components(cs) = &self.obj(k).geom {
            for c in cs {
                match self.target(k.0, c.objectid, c.path.as_deref()) {
                    Some(t) => ok &= self.check(t, depth + 1, state, errors),
                    None => {
                        let at = c.path.as_deref().unwrap_or(&self.doc.parts[k.0].name);
                        errors.push(fail("3MF_MISSING_OBJECT", format!("{}: object {} has a component referencing object {} not defined in {at}", self.doc.parts[k.0].name, k.1, c.objectid)));
                        ok = false;
                    }
                }
            }
        }
        state.insert(k, 2);
        ok
    }

    /// Nodes one instance of `k` expands to (saturating).
    fn count(&self, k: Key, memo: &mut HashMap<Key, u64>) -> u64 {
        if let Some(&n) = memo.get(&k) {
            return n;
        }
        let n = self.children(k).iter().fold(1u64, |acc, (c, _)| acc.saturating_add(self.count(*c, memo)));
        memo.insert(k, n);
        n
    }
}

struct Emit<'a, 'd> {
    w: SceneWriter<'a>,
    g: &'d Graph<'d>,
    names: HashMap<Key, String>,
    meshes: HashMap<Key, i32>,
    tally: Tally,
    nodes: usize,
    instances: HashMap<Key, usize>,
    /// (part, resource id) → index of a texture2dgroup whose texture has an image.
    groups: HashMap<Key, usize>,
    /// (part, resource id) → index of a texture2d whose path was accepted.
    texes: HashMap<Key, usize>,
    /// Image handle by normalised part name.
    img_handles: HashMap<String, i32>,
    /// (part, texture2d id) → material handle.
    mats: HashMap<Key, i32>,
}

/// A mesh with per-corner texture coordinates: vertices split where one
/// vertex carries several coordinates, triangles in their original order,
/// and runs of triangles by texture: (first index, index count, texture id).
struct Split {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    uvs: Vec<[f32; 2]>,
    runs: Vec<(u32, u32, Option<u32>)>,
}

/// What a triangle's property attributes resolve to.
enum Prop {
    /// No property.
    None,
    /// Properties that are not texture coordinates of an imported texture.
    Dropped,
    /// texture2d id and the corner coordinates, v already flipped to top-left.
    Tex(u32, [[f32; 2]; 3]),
}

fn wrap_of(tile: &str, tally: &mut Tally) -> u32 {
    match tile {
        "wrap" => RIG_WRAP_REPEAT,
        "mirror" => RIG_WRAP_MIRRORED_REPEAT,
        // "none" behaves as "clamp" for a single (non-layered) property (Materials 6).
        "clamp" | "none" => RIG_WRAP_CLAMP_TO_EDGE,
        other => {
            tally.keyword("3MF_TILESTYLE_UNKNOWN", W, RIG_SEV_LOW, "unknown tilestyle values read as wrap", other);
            RIG_WRAP_REPEAT
        }
    }
}

impl Emit<'_, '_> {
    fn resolve(&self, part: usize, o: &model::Object, own: Option<&TriProp>) -> Prop {
        let (pid, p) = match own {
            Some(t) => {
                let p1 = t.p[0].or(o.pindex);
                (t.pid.or(o.pid), [p1, t.p[1].or(p1), t.p[2].or(p1)])
            }
            None => (o.pid, [o.pindex; 3]),
        };
        let unresolved = if own.is_some() { Prop::Dropped } else { Prop::None };
        let Some(&gi) = pid.and_then(|id| self.groups.get(&(part, id))) else { return unresolved };
        let g = &self.g.doc.parts[part].model.groups[gi];
        let uv = |i: Option<u32>| -> Option<[f32; 2]> {
            let c = g.coords.get(usize::try_from(i?).ok()?)?;
            Some([c[0], 1.0 - c[1]])
        };
        match (uv(p[0]), uv(p[1]), uv(p[2])) {
            (Some(a), Some(b), Some(c)) => Prop::Tex(g.texid, [a, b, c]),
            _ => unresolved,
        }
    }

    /// The textured form of a mesh, or `None` when no triangle maps to a
    /// texture (triangle properties that cannot be imported are counted).
    fn split(&mut self, part: usize, o: &model::Object, positions: &[[f32; 3]], indices: &[u32], props: &[(u32, TriProp)]) -> Option<Split> {
        const DROPPED: &str = "per-triangle property assignments that are not texture coordinates of an imported texture (colours, base materials, unresolvable references) not imported";
        if props.is_empty() && o.pid.is_none() {
            return None;
        }
        if self.groups.is_empty() {
            self.tally.add("3MF_TRIANGLE_PROPERTIES_DROPPED", D, RIG_SEV_MEDIUM, DROPPED, props.len());
            return None;
        }
        let mut s = Split { positions: Vec::new(), indices: Vec::with_capacity(indices.len()), uvs: Vec::new(), runs: Vec::new() };
        let mut seen: HashMap<(u32, u32, u32), u32> = HashMap::new();
        let (mut j, mut dropped, mut textured) = (0usize, 0usize, 0usize);
        for t in 0..indices.len() / 3 {
            let own = match props.get(j) {
                Some((k, p)) if *k as usize == t => {
                    j += 1;
                    Some(p)
                }
                _ => None,
            };
            let (key, uv) = match self.resolve(part, o, own) {
                Prop::Tex(id, uv) => {
                    textured += 1;
                    (Some(id), uv)
                }
                Prop::Dropped => {
                    dropped += 1;
                    (None, [[0.0; 2]; 3])
                }
                Prop::None => (None, [[0.0; 2]; 3]),
            };
            for (c, uv) in uv.iter().enumerate() {
                let v = indices[3 * t + c];
                let ix = *seen.entry((v, uv[0].to_bits(), uv[1].to_bits())).or_insert_with(|| {
                    s.positions.push(positions.get(v as usize).copied().unwrap_or([0.0; 3]));
                    s.uvs.push(*uv);
                    (s.positions.len() - 1) as u32
                });
                s.indices.push(ix);
            }
            match s.runs.last_mut() {
                Some(r) if r.2 == key => r.1 += 3,
                _ => s.runs.push(((3 * t) as u32, 3, key)),
            }
        }
        self.tally.add("3MF_TRIANGLE_PROPERTIES_DROPPED", D, RIG_SEV_MEDIUM, DROPPED, dropped);
        if textured == 0 {
            return None;
        }
        self.tally.add("3MF_UV_FLIPPED", C, RIG_SEV_INFO, "texture coordinates: origin moved from bottom-left (3MF) to top-left (IR), v = 1 - v", 1);
        self.tally.add("3MF_VERTICES_SPLIT", C, RIG_SEV_LOW, "vertices duplicated because one vertex carries several per-triangle texture coordinates (IR UVs are per vertex)", s.positions.len().saturating_sub(positions.len()));
        Some(s)
    }

    /// The base-colour texture material of one texture2d (created on first use).
    fn material(&mut self, part: usize, texid: u32) -> R<i32> {
        if let Some(&m) = self.mats.get(&(part, texid)) {
            return Ok(m);
        }
        let doc = self.g.doc;
        let Some(&ti) = self.texes.get(&(part, texid)) else { return Ok(-1) };
        let t = &doc.parts[part].model.textures[ti];
        let key = norm(&t.path);
        let Some(Img::Slot(s)) = doc.images.get(&key) else { return Ok(-1) };
        let image = match self.img_handles.get(&key) {
            Some(&h) => h,
            None => {
                let bytes = s.data.as_deref().unwrap_or(&[]);
                let mut mime = tex::mime_for(&s.name, bytes).to_string();
                if mime.is_empty() && t.contenttype.starts_with("image/") {
                    mime = t.contenttype.clone();
                }
                if !matches!(t.contenttype.as_str(), "image/png" | "image/jpeg") {
                    self.tally.keyword("3MF_TEXTURE_CONTENTTYPE", W, RIG_SEV_LOW, "texture2d content types other than image/png and image/jpeg (3MF Materials 6): imported by the bytes' own type", &t.contenttype);
                }
                let h = self.w.add_image(&ImageInfo { name: s.name.clone(), mime_type: mime, data: bytes, uri: Some(s.uri.clone()) })?;
                self.img_handles.insert(key, h);
                h
            }
        };
        let m = self.w.add_material(&format!("texture {}", t.id), [1.0; 4], 0.0, 1.0)?;
        let mut d = RigTextureDesc::new(image);
        d.wrap_u = wrap_of(&t.tile[0], &mut self.tally);
        d.wrap_v = wrap_of(&t.tile[1], &mut self.tally);
        let f = match t.filter.as_str() {
            "linear" => RIG_FILTER_LINEAR,
            "nearest" => RIG_FILTER_NEAREST,
            "auto" => RIG_FILTER_UNSET,
            other => {
                self.tally.keyword("3MF_FILTER_UNKNOWN", W, RIG_SEV_LOW, "unknown texture filter values read as auto", other);
                RIG_FILTER_UNSET
            }
        };
        (d.mag_filter, d.min_filter) = (f, f);
        self.w.set_material_texture(m, RIG_TEX_BASE_COLOR, &d)?;
        self.tally.add("3MF_TEXTURES_READ", RIG_CAT_READ, RIG_SEV_INFO, "texture2d resources imported as the base-colour texture of new materials", 1);
        self.mats.insert((part, texid), m);
        Ok(m)
    }

    fn node(&mut self, k: Key, parent: i32, local: RigTrs) -> R<()> {
        let mesh = self.meshes.get(&k).copied().unwrap_or(-1);
        if mesh >= 0 {
            *self.instances.entry(k).or_default() += 1;
        }
        let n = self.w.add_node(&self.names[&k], parent, local, mesh, -1)?;
        self.nodes += 1;
        let unit = self.g.doc.parts[k.0].model.unit;
        for (c, tr) in self.g.children(k) {
            let l = local_of(tr, unit, &mut self.tally);
            self.node(c, n, l)?;
        }
        Ok(())
    }
}

fn local_of(tr: Option<&[f64; 12]>, unit: f64, tally: &mut Tally) -> RigTrs {
    local(tr, unit, tally)
}

fn object_name(o: &model::Object, part: usize, vendor: Option<&VendorConfig>, tally: &mut Tally) -> String {
    if let Some(n) = o.name.as_deref().filter(|n| !n.trim().is_empty()) {
        return n.to_string();
    }
    if part == 0
        && let Some(n) = vendor.and_then(|v| v.names.get(&o.id))
    {
        tally.add("3MF_VENDOR_NAMES", C, RIG_SEV_LOW, "object names taken from the slicer's vendor config (the model part has none)", 1);
        return n.clone();
    }
    tally.add("3MF_GENERATED_NAMES", C, RIG_SEV_LOW, "objects without a name were named 'object <id>'", 1);
    format!("object {}", o.id)
}

fn report_errors(w: &mut SceneWriter<'_>, errors: &Errors) {
    for e in &errors.listed {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, e.code, &e.message);
    }
    if errors.count > errors.listed.len() {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "3MF_ERRORS_TRUNCATED", &format!("{} further error(s) not listed", errors.count - errors.listed.len()));
    }
}

fn code_for(f: &Fail) -> i32 {
    if f.code == "3MF_REQUIRED_EXTENSION" { RIG_ERR_UNSUPPORTED } else { RIG_ERR_FORMAT }
}

pub fn import(host: Host<'_>, path: &str, opts: &str, scene: *mut RigScene) -> R<()> {
    let mut w = SceneWriter::new(host, scene);
    let limits = match Limits::from_options(opts) {
        Ok(l) => l,
        Err(m) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "3MF_OPTIONS", &m);
            return Err(RIG_ERR_INVALID);
        }
    };
    let bytes = host.read_file(path)?;
    host.checkpoint(0.02, "opening 3MF package")?;
    let size = bytes.len();
    let mut tally = Tally::default();
    let mut errors = Errors::default();
    let doc = match load(host, &bytes, limits, &mut tally, &mut errors) {
        Ok(d) => d,
        Err(Stop::Code(c)) => return Err(c),
        Err(Stop::Fail(f)) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, f.code, &f.message);
            report_errors(&mut w, &errors);
            tally.flush(&mut w);
            return Err(code_for(&f));
        }
    };
    drop(bytes);
    host.checkpoint(0.92, "building scene")?;

    let g = Graph::new(&doc, &mut errors);
    let root = &doc.parts[0];
    let mut state = HashMap::new();
    for (i, it) in root.model.items.iter().enumerate() {
        match g.target(0, it.objectid, it.path.as_deref()) {
            Some(k) => {
                g.check(k, 0, &mut state, &mut errors);
                if g.obj(k).otype == "other" {
                    tally.add("3MF_OTHER_IN_BUILD", W, RIG_SEV_LOW, "build items reference objects of type 'other' (Core §4.1 forbids it); imported anyway", 1);
                }
            }
            None => errors.push(fail("3MF_MISSING_OBJECT", format!("{}: build item {i} references object {} which is not defined", root.name, it.objectid))),
        }
    }
    if errors.count > 0 {
        report_errors(&mut w, &errors);
        tally.flush(&mut w);
        return Err(RIG_ERR_FORMAT);
    }
    let mut memo = HashMap::new();
    let total = root.model.items.iter().filter_map(|it| g.target(0, it.objectid, it.path.as_deref())).fold(0u64, |a, k| a.saturating_add(g.count(k, &mut memo)));
    if total > limits::MAX_NODES {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "3MF_SIZE_LIMIT", &format!("the build expands to {total} scene nodes (limit {})", limits::MAX_NODES));
        tally.flush(&mut w);
        return Err(RIG_ERR_FORMAT);
    }

    // Reachable objects (state 2 after the checks).
    let reachable: BTreeSet<Key> = state.iter().filter(|&(_, s)| *s == 2).map(|(k, _)| *k).collect();

    w.set_metadata("format", "\"3mf\"")?;
    w.set_metadata("source_up_axis", "\"z\"")?;
    w.set_metadata("source_unit_scale_meters", &serde_json::Value::from(root.model.unit).to_string())?;
    w.set_metadata("source_right_handed", "true")?;

    let unit_name = root.model.unit_name.clone();
    if root.model.unit == 1.0 {
        w.report(RIG_CAT_READ, RIG_SEV_INFO, "3MF_UNITS", "model unit meter: no scaling");
    } else {
        w.report(C, RIG_SEV_LOW, "3MF_UNITS", &format!("model unit {unit_name}: coordinates scaled by {} to metres", root.model.unit));
    }
    w.report(C, RIG_SEV_LOW, "3MF_AXES", "3MF is right-handed Z-up: positions and transforms converted to Y-up, (x, y, z) -> (x, z, -y)");
    for p in &doc.parts[1..] {
        if p.model.unit != root.model.unit {
            tally.keyword("3MF_PART_UNITS_DIFFER", W, RIG_SEV_MEDIUM, "model parts use a unit other than the root part's; each part's own unit was applied to its content", &format!("{} ({})", p.name, p.model.unit_name));
        }
        if !p.model.items.is_empty() {
            tally.add("3MF_PART_BUILD_IGNORED", W, RIG_SEV_LOW, "build items in non-root model parts ignored (only the root part's build is output)", p.model.items.len());
        }
        tally.add("3MF_PART_METADATA_DROPPED", D, RIG_SEV_LOW, "metadata of non-root model parts not kept", p.model.metadata.len());
    }
    if !root.model.has_build {
        tally.add("3MF_NO_BUILD", W, RIG_SEV_MEDIUM, "the model has no <build>: nothing is output", 1);
    }

    // Model metadata → extension bag.
    if !root.model.metadata.is_empty() {
        let map: serde_json::Map<String, serde_json::Value> = root.model.metadata.iter().map(|(k, v)| (k.clone(), serde_json::Value::from(v.as_str()))).collect();
        w.set_extension("3mf:metadata", &serde_json::Value::Object(map).to_string())?;
        let names: Vec<&str> = root.model.metadata.iter().map(|(k, _)| k.as_str()).collect();
        w.report(C, RIG_SEV_INFO, "3MF_METADATA", &format!("model metadata kept in the extension bag key 3mf:metadata ({})", names.join(", ")));
    }

    // Vendor config: names used, the rest reported.
    let vendor = doc.vendor.as_ref().map(|(_, _, c)| c);
    if let Some((file, who, c)) = &doc.vendor {
        w.report(
            D,
            RIG_SEV_LOW,
            "3MF_VENDOR_SETTINGS_DROPPED",
            &format!("{who} config {file}: {} volume(s) and {} per-object/volume/plate setting(s) not imported (only object names are used)", c.volumes, c.settings),
        );
        if !c.special_volumes.is_empty() {
            let list: Vec<&str> = c.special_volumes.iter().map(String::as_str).collect();
            w.report(
                W,
                RIG_SEV_MEDIUM,
                "3MF_VENDOR_VOLUME_TYPES",
                &format!("{who} non-printing volume types present ({}): their triangles are part of the object mesh and were imported as ordinary geometry", list.join(", ")),
            );
        }
    }

    // Names and meshes, in part and document order.
    let (mut groups, mut texes) = (HashMap::new(), HashMap::new());
    for (pi, p) in doc.parts.iter().enumerate() {
        for (ti, t) in p.model.textures.iter().enumerate() {
            if matches!(doc.images.get(&norm(&t.path)), Some(Img::Slot(_))) {
                texes.entry((pi, t.id)).or_insert(ti);
            }
        }
        for (gi, grp) in p.model.groups.iter().enumerate() {
            if texes.contains_key(&(pi, grp.texid)) {
                groups.entry((pi, grp.id)).or_insert(gi);
            } else if !p.model.textures.iter().any(|t| t.id == grp.texid) {
                tally.keyword("3MF_TEXTURE_MISSING", D, RIG_SEV_MEDIUM, "texture2dgroups naming a texid that no texture2d defines; their triangles are untextured", &format!("{}: group {} -> texid {}", p.name, grp.id, grp.texid));
            }
        }
    }
    let mut em = Emit { w, g: &g, names: HashMap::new(), meshes: HashMap::new(), tally, nodes: 0, instances: HashMap::new(), groups, texes, img_handles: HashMap::new(), mats: HashMap::new() };
    let (mut verts, mut tris, mut unreferenced) = (0usize, 0usize, 0usize);
    let (mut mesh_objs, mut comp_objs) = (0usize, 0usize);
    for (pi, p) in doc.parts.iter().enumerate() {
        for o in &p.model.objects {
            match o.geom {
                Geom::Mesh { .. } => mesh_objs += 1,
                Geom::Components(_) => comp_objs += 1,
                Geom::None => {}
            }
            let k = (pi, o.id);
            // Object-level pid/pindex that name no imported texture group.
            if !o.prop_attrs.is_empty() && !o.pid.is_some_and(|id| em.groups.contains_key(&(pi, id))) {
                for a in &o.prop_attrs {
                    em.tally.keyword("3MF_MATERIALS_DROPPED", D, RIG_SEV_MEDIUM, "materials, colours and textures (materials extension) not imported", a);
                }
            }
            if !reachable.contains(&k) {
                unreferenced += 1;
                continue;
            }
            let name = object_name(o, pi, vendor, &mut em.tally);
            match &o.geom {
                Geom::Mesh { positions, indices, props } if !indices.is_empty() => {
                    let split = em.split(pi, o, positions, indices, props);
                    let (h, n_verts) = match split {
                        Some(s) => {
                            let h = em.w.add_mesh(&name, &s.positions, &s.indices)?;
                            em.w.set_vertex_attr(h, RIG_ATTR_UV, 0, s.uvs.as_flattened())?;
                            for &(start, count, key) in &s.runs {
                                let m = match key {
                                    Some(id) => em.material(pi, id)?,
                                    None => -1,
                                };
                                em.w.add_submesh(h, start, count, m)?;
                            }
                            (h, s.positions.len())
                        }
                        None => {
                            let h = em.w.add_mesh(&name, positions, indices)?;
                            let count = u32::try_from(indices.len()).map_err(|_| RIG_ERR_INVALID)?;
                            em.w.add_submesh(h, 0, count, -1)?;
                            (h, positions.len())
                        }
                    };
                    em.meshes.insert(k, h);
                    verts += n_verts;
                    tris += indices.len() / 3;
                    if o.otype != "model" {
                        em.tally.keyword("3MF_OBJECT_TYPE", W, RIG_SEV_LOW, "objects of a type other than 'model' imported as ordinary meshes", &o.otype);
                    }
                }
                Geom::Mesh { .. } => em.tally.add("3MF_EMPTY_MESHES", W, RIG_SEV_LOW, "objects whose mesh has no triangles: nodes without a mesh", 1),
                Geom::None => em.tally.add("3MF_EMPTY_OBJECTS", D, RIG_SEV_MEDIUM, "objects with neither a mesh nor components (e.g. slice-only): nodes without geometry", 1),
                Geom::Components(_) => {}
            }
            em.names.insert(k, name);
        }
    }
    em.tally.add("3MF_UNREFERENCED_OBJECTS", D, RIG_SEV_LOW, "objects not referenced by any build item are not output (Core §3.5)", unreferenced);

    // One root node per build item.
    for it in &root.model.items {
        let Some(k) = g.target(0, it.objectid, it.path.as_deref()) else { continue };
        let l = local(it.transform.as_ref(), root.model.unit, &mut em.tally);
        em.node(k, -1, l)?;
    }
    let shared = em.instances.values().filter(|&&n| n > 1).count();
    let Emit { mut w, mut tally, nodes, meshes, mats, .. } = em;
    let parts = doc.parts.len();
    let objects: usize = doc.parts.iter().map(|p| p.model.objects.len()).sum();
    w.report(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "3MF_READ",
        &format!(
            "3MF package, {size} bytes, {} entries ({} bytes decompressed); root part '{}' (unit {unit_name}), {parts} model part(s): {objects} object(s) ({mesh_objs} mesh, {comp_objs} with components), {} build item(s) -> {} mesh(es) ({shared} shared by several nodes), {nodes} node(s), {verts} vertices, {tris} triangles; {} texture material(s); no normals (consumers compute them) or skeleton",
            doc.entries,
            doc.decompressed,
            root.name,
            root.model.items.len(),
            meshes.len(),
            mats.len(),
        ),
    );
    tally.flush(&mut w);
    host.progress(1.0, "3MF imported");
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;
    use bw_math::mat4_transform_point;

    #[test]
    fn row_vector_transform_maps_to_canonical() {
        // 90° about +Z (x → y, y → −x) then (10, 20, 30) mm, row-vector form.
        let m = [0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 10.0, 20.0, 30.0];
        let mat = canonical_matrix(&m, 1e-3);
        // Local (1, 0, 0) mm → 3MF world (10, 21, 30) mm → Y-up (x, z, −y) m.
        let p = model::to_canonical([1.0, 0.0, 0.0], 1e-3);
        let q = mat4_transform_point(&mat, p);
        let want = [0.010, 0.030, -0.021];
        assert!(q.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-12), "{q:?}");
        // Identity stays identity.
        let id = canonical_matrix(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 1.0);
        assert_eq!(id, bw_math::IDENTITY);
    }

    #[test]
    fn rels_parse() {
        let r = br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="r1" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;
        assert_eq!(parse_rels(r, "x").unwrap(), [(REL_MODEL.to_string(), "/3D/3dmodel.model".to_string())]);
        assert!(parse_rels(b"<!DOCTYPE x><Relationships/>", "x").is_err());
        assert_eq!(rels_name("3D/3dmodel.model"), "3D/_rels/3dmodel.model.rels");
        assert_eq!(rels_name(""), "_rels/.rels");
    }
}
