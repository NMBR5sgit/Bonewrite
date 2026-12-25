//! X3D / VRML scene → IR (ADR-0062).
//!
//! The file is decoded ([`decode`]: gzip, encoding detection) into a
//! [`Doc`] and walked from the scene root: Transform-like nodes become IR
//! nodes (X3D's `T·C·R·SR·S·−SR·−C` decomposed to TRS), Shapes become nodes
//! carrying a mesh built once per (geometry, appearance) pair so `DEF` /
//! `USE` instances share it, Inline files are read below the imported
//! file's folder, and each HAnimHumanoid becomes one skeleton
//! ([`Builder::humanoid`]). TimeSensor → interpolator → transform ROUTEs
//! become clips ([`Builder::animations`]). X3D is Y-up and right-handed,
//! like the IR; `UNIT length` becomes a scale on a root node.

use crate::geom::{self, Attrs, Geo, Input, Poly};
use crate::hanim;
use crate::prim;
use crate::tree::{Doc, Encoding, LIMITS};
use bw_math::{IDENTITY, Mat4, Quat, Trs, Vec3, mat4_inverse, mat4_mul, quat_from_axis_angle, quat_normalize};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;

/// Reporting with per-code counts, flushed once at the end.
#[derive(Default)]
pub(crate) struct Tally {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
}

impl Tally {
    pub fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    pub fn flush(&self, w: &mut SceneWriter) {
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            w.report(*cat, *sev, code, &m);
        }
    }
}

/// Cap on decompressed `.x3dz` / `.wrz` data.
pub(crate) const MAX_INFLATED: u64 = 1 << 30;
/// Inline files nested deeper than this are not read.
pub(crate) const MAX_INLINE_DEPTH: usize = 8;
/// Joints per humanoid.
const MAX_JOINTS: usize = 4096;

// ---------------------------------------------------------------- decoding

pub(crate) fn is_gzip(b: &[u8]) -> bool {
    b.starts_with(&[0x1F, 0x8B])
}

/// Fast Infoset (X3D compressed binary encoding, ISO/IEC 19776-3) magic.
pub(crate) fn is_fast_infoset(b: &[u8]) -> bool {
    b.starts_with(&[0xE0, 0x00, 0x00, 0x01])
}

/// Inflate gzip data (at most `limit` bytes). With `partial`, a truncated
/// stream yields what was decoded so far (used for sniffing a file head).
pub(crate) fn gunzip(b: &[u8], limit: u64, partial: bool) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut d = flate2::read::GzDecoder::new(b).take(limit + 1);
    if partial {
        let mut buf = [0u8; 4096];
        loop {
            match d.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
            if out.len() as u64 > limit {
                break;
            }
        }
        return Ok(out);
    }
    d.read_to_end(&mut out).map_err(|e| format!("gzip data is corrupt: {e}"))?;
    if out.len() as u64 > limit {
        return Err(format!("the gzip data inflates to more than {} MiB", limit >> 20));
    }
    Ok(out)
}

/// How a byte stream looks: which encoding, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Xml,
    Classic,
    Vrml97,
    Vrml1,
    Json,
    Binary,
    Unknown,
}

/// Skip `<?...?>`, comments and `<!DOCTYPE ...>` before the root element.
fn xml_root(text: &str) -> &str {
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("<?") {
            let Some(end) = r.find("?>") else { return "" };
            rest = &r[end + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            let Some(end) = r.find("-->") else { return "" };
            rest = &r[end + 3..];
        } else if let Some(r) = rest.strip_prefix("<!") {
            let Some(end) = r.find('>') else { return "" };
            rest = &r[end + 1..];
        } else {
            return rest;
        }
    }
}

/// Classify an (inflated) head of a file.
pub(crate) fn kind(head: &[u8]) -> Kind {
    if is_fast_infoset(head) {
        return Kind::Binary;
    }
    let b = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let text = String::from_utf8_lossy(b);
    let t = text.trim_start();
    if t.starts_with("#X3D V") {
        return Kind::Classic;
    }
    if t.starts_with("#VRML V2.0") {
        return Kind::Vrml97;
    }
    if t.starts_with("#VRML V1.0") {
        return Kind::Vrml1;
    }
    if t.starts_with('<') {
        let r = xml_root(t);
        if let Some(after) = r.strip_prefix("<X3D")
            && (after.is_empty() || after.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/'))
        {
            return Kind::Xml;
        }
        return Kind::Unknown;
    }
    if t.starts_with('{') {
        let compact: String = t.chars().filter(|c| !c.is_whitespace()).take(16).collect();
        if compact.starts_with("{\"X3D\"") {
            return Kind::Json;
        }
    }
    Kind::Unknown
}

/// Bytes of a file → document, or (report code, message).
pub(crate) fn decode(bytes: &[u8]) -> Result<Doc, (&'static str, String)> {
    let raw;
    let b = if is_gzip(bytes) {
        raw = gunzip(bytes, MAX_INFLATED, false).map_err(|e| ("X3D_GZIP_INVALID", e))?;
        &raw[..]
    } else {
        bytes
    };
    match kind(b) {
        Kind::Binary => {
            return Err((
                "X3D_BINARY_UNSUPPORTED",
                "the X3D compressed binary encoding (Fast Infoset, .x3db) is not supported; save the scene as .x3d, .x3dv or .x3dj".into(),
            ));
        }
        Kind::Vrml1 => {
            return Err(("X3D_VRML1_UNSUPPORTED", "VRML 1.0 is not supported (only VRML97 and X3D); convert the file to VRML97 (.wrl) or X3D first".into()));
        }
        Kind::Unknown => {
            return Err(("X3D_PARSE_ERROR", "not an X3D or VRML97 file (no <X3D> root, '#X3D' / '#VRML V2.0' header or {\"X3D\": ...} object)".into()));
        }
        _ => {}
    }
    let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b);
    let text = std::str::from_utf8(b).map_err(|_| ("X3D_NOT_UTF8", "the file is not UTF-8 text".to_string()))?;
    let parsed = match kind(b) {
        Kind::Xml => crate::tree::parse_xml(text, &LIMITS),
        Kind::Json => crate::tree::parse_json(text, &LIMITS),
        _ => crate::classic::parse(text, &LIMITS),
    };
    parsed.map_err(|e| ("X3D_PARSE_ERROR", e))
}

// ------------------------------------------------------------------ paths

fn sep_of(base: &str) -> char {
    if base.contains('\\') { '\\' } else { '/' }
}

/// Lexical normalisation: `.` removed, `..` applied, one separator.
pub(crate) fn normalize(p: &str, sep: char) -> String {
    let p = p.replace(['/', '\\'], &sep.to_string());
    let lead = if p.starts_with(sep) { sep.to_string() } else { String::new() };
    let mut parts: Vec<&str> = vec![];
    for s in p.split(sep) {
        match s {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != ".." && !l.ends_with(':')) => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("{lead}{}", parts.join(&sep.to_string()))
}

fn is_absolute(p: &str) -> bool {
    p.starts_with('/') || p.starts_with('\\') || (p.len() > 2 && p.as_bytes()[1] == b':')
}

fn parent_dir(p: &str) -> Option<&str> {
    let i = p.rfind(['/', '\\'])?;
    Some(&p[..i])
}

fn last_component(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

pub(crate) fn inside(path: &str, dir: &str) -> bool {
    let (p, d) = (path.to_ascii_lowercase(), dir.to_ascii_lowercase());
    p.starts_with(&d) && p[d.len()..].starts_with(['/', '\\'])
}

/// Decode `%XX` escapes of a URL path.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// The local file a URL names, relative to `dir`, or why it is not one.
pub(crate) fn resolve(url: &str, dir: &str) -> Result<String, String> {
    let u = url.trim();
    if u.is_empty() {
        return Err("empty URL".into());
    }
    let lower = u.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return Err("data: URLs are not read".into());
    }
    let path = if let Some(p) = lower.strip_prefix("file://").map(|_| &u[7..]) {
        // file:///C:/x and file:///home/x
        let p = p.strip_prefix('/').filter(|r| r.len() > 1 && r.as_bytes()[1] == b':').unwrap_or(p);
        percent_decode(p)
    } else if let Some((scheme, _)) = u.split_once("://") {
        return Err(format!("{scheme}:// URLs are not fetched (only files below the imported file's folder are read)"));
    } else if lower.starts_with("urn:") {
        return Err("urn: URLs are not resolved".into());
    } else {
        percent_decode(u.split(['?', '#']).next().unwrap_or(u))
    };
    let sep = sep_of(dir);
    Ok(if is_absolute(&path) { normalize(&path, sep) } else { normalize(&format!("{dir}{sep}{path}"), sep) })
}

fn mime_of(name: &str, data: &[u8]) -> String {
    if data.starts_with(b"\x89PNG") {
        return "image/png".into();
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg".into();
    }
    if data.starts_with(b"GIF8") {
        return "image/gif".into();
    }
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "ktx2" => "image/ktx2",
        _ => "",
    }
    .into()
}

/// Colour channels of an image, from its header (PNG IHDR colour type,
/// JPEG SOF component count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channels {
    Grey,
    GreyAlpha,
    Rgb,
    Rgba,
    Unknown,
}

pub(crate) fn channels(data: &[u8]) -> Channels {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() > 25 && &data[12..16] == b"IHDR" {
        return match data[25] {
            0 => Channels::Grey,
            4 => Channels::GreyAlpha,
            2 | 3 => {
                // A tRNS chunk adds alpha to RGB / palette images.
                if data.windows(4).take(1 << 16).any(|w| w == b"tRNS") { Channels::Rgba } else { Channels::Rgb }
            }
            6 => Channels::Rgba,
            _ => Channels::Unknown,
        };
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = data[i + 1];
            if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                return match data[i + 9] {
                    1 => Channels::Grey,
                    3 => Channels::Rgb,
                    _ => Channels::Unknown,
                };
            }
            if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) || m == 0xFF {
                i += if m == 0xFF { 1 } else { 2 };
                continue;
            }
            let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            i += 2 + len;
        }
    }
    Channels::Unknown
}

// --------------------------------------------------------------- matrices

fn rig_trs(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

fn translate(v: Vec3) -> Mat4 {
    Trs { t: v, ..Trs::IDENTITY }.to_mat4()
}

fn rotate(q: Quat) -> Mat4 {
    Trs { r: q, ..Trs::IDENTITY }.to_mat4()
}

/// SFRotation (axis, angle in radians) → quaternion; a zero axis is the
/// identity.
pub(crate) fn axis_angle(v: [f64; 4]) -> Quat {
    let axis = [v[0], v[1], v[2]];
    if bw_math::length(axis) < 1e-12 || v[3] == 0.0 {
        return bw_math::QUAT_IDENTITY;
    }
    quat_normalize(quat_from_axis_angle(bw_math::normalize(axis).unwrap_or([0.0, 0.0, 1.0]), v[3])).unwrap_or(bw_math::QUAT_IDENTITY)
}

/// The fields of an X3D Transform (or HAnimJoint, HAnimHumanoid, ...).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Xf {
    pub t: Vec3,
    pub r: Quat,
    pub s: Vec3,
    pub so: Quat,
    pub c: Vec3,
}

impl Xf {
    /// `P' = T·C·R·SR·S·−SR·−C·P` (19775-1, 10.4.4 Transform).
    pub fn matrix(&self) -> Mat4 {
        let srs = mat4_mul(&mat4_mul(&rotate(self.so), &Trs { s: self.s, ..Trs::IDENTITY }.to_mat4()), &rotate(bw_math::quat_conj(self.so)));
        let m = mat4_mul(&translate(bw_math::add(self.t, self.c)), &mat4_mul(&rotate(self.r), &srs));
        mat4_mul(&m, &translate(bw_math::scale(self.c, -1.0)))
    }
    fn so_identity(&self) -> bool {
        bw_math::quat_angle(self.so) < 1e-9
    }
    fn uniform(&self) -> bool {
        (self.s[0] - self.s[1]).abs() < 1e-12 && (self.s[1] - self.s[2]).abs() < 1e-12
    }
}

// ------------------------------------------------------------------ fields

/// Default container field of a node type (XML elements without an
/// explicit `containerField`; 19776-1, 4.3.5).
pub(crate) fn default_field(ty: &str) -> &'static str {
    match ty {
        "Box"
        | "Cone"
        | "Cylinder"
        | "Sphere"
        | "IndexedFaceSet"
        | "IndexedTriangleSet"
        | "TriangleSet"
        | "IndexedTriangleStripSet"
        | "IndexedTriangleFanSet"
        | "TriangleStripSet"
        | "TriangleFanSet"
        | "IndexedQuadSet"
        | "QuadSet"
        | "ElevationGrid"
        | "Extrusion"
        | "Text"
        | "PointSet"
        | "IndexedLineSet"
        | "LineSet"
        | "Arc2D"
        | "ArcClose2D"
        | "Circle2D"
        | "Disk2D"
        | "Polyline2D"
        | "Polypoint2D"
        | "Rectangle2D"
        | "TriangleSet2D"
        | "GeoElevationGrid"
        | "NurbsPatchSurface"
        | "NurbsTrimmedSurface"
        | "NurbsCurve"
        | "NurbsSweptSurface"
        | "NurbsSwungSurface" => "geometry",
        "Appearance" => "appearance",
        "Material" | "PhysicalMaterial" | "UnlitMaterial" | "TwoSidedMaterial" => "material",
        "ImageTexture"
        | "PixelTexture"
        | "MovieTexture"
        | "MultiTexture"
        | "ComposedTexture3D"
        | "ImageTexture3D"
        | "PixelTexture3D"
        | "GeneratedCubeMapTexture"
        | "ComposedCubeMapTexture"
        | "ImageCubeMapTexture" => "texture",
        "TextureTransform" | "MultiTextureTransform" | "TextureTransformMatrix3D" | "TextureTransform3D" => "textureTransform",
        "Coordinate" | "CoordinateDouble" | "GeoCoordinate" => "coord",
        "Normal" => "normal",
        "TextureCoordinate" | "MultiTextureCoordinate" | "TextureCoordinateGenerator" | "TextureCoordinate3D" | "TextureCoordinate4D" => "texCoord",
        "Color" | "ColorRGBA" => "color",
        "TextureProperties" => "textureProperties",
        "FontStyle" | "ScreenFontStyle" => "fontStyle",
        "LineProperties" => "lineProperties",
        "FillProperties" => "fillProperties",
        "HAnimDisplacer" => "displacers",
        t if t.starts_with("Metadata") => "metadata",
        t if t.ends_with("Shader") => "shaders",
        _ => "children",
    }
}

/// Node types that are read only for their effect elsewhere or are
/// interactive / environmental: reported, not converted.
fn ignored_kind(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "Viewpoint" | "OrthoViewpoint" | "GeoViewpoint" | "ViewpointGroup" => "viewpoint",
        "NavigationInfo" => "navigation",
        "Background" | "TextureBackground" | "Fog" | "LocalFog" => "environment",
        "DirectionalLight" | "PointLight" | "SpotLight" | "EnvironmentLight" => "light",
        "Sound" | "SpatialSound" | "AudioClip" | "ListenerPointSource" | "StreamAudioSource" | "MicrophoneSource" => "sound",
        t if t.ends_with("Sensor") => "sensor",
        t if t.ends_with("Interpolator") || t.ends_with("Chaser") || t.ends_with("Damper") || t.ends_with("Follower") => "interpolator",
        t if t.ends_with("Sequencer") || t.ends_with("Trigger") || t.ends_with("Filter") || t.ends_with("Toggle") => "event utility",
        t if t.starts_with("Metadata") => "metadata",
        "WorldInfo" => "world info",
        _ => return None,
    })
}

const UNSUPPORTED_GEOMETRY: [&str; 21] = [
    "Extrusion",
    "Text",
    "PointSet",
    "IndexedLineSet",
    "LineSet",
    "Arc2D",
    "ArcClose2D",
    "Circle2D",
    "Disk2D",
    "Polyline2D",
    "Polypoint2D",
    "Rectangle2D",
    "TriangleSet2D",
    "GeoElevationGrid",
    "NurbsPatchSurface",
    "NurbsTrimmedSurface",
    "NurbsCurve",
    "NurbsSweptSurface",
    "NurbsSwungSurface",
    "CADFace",
    "ParticleSystem",
];

// ------------------------------------------------------------------ builder

/// One parsed file (the imported file, or an Inline).
struct Loaded {
    doc: Doc,
    dir: String,
    /// Metres per length unit (`UNIT length`), 1 by default.
    length: f64,
    /// Radians per angle unit (`UNIT angle`).
    angle: f64,
    /// X3D 4 lighting and texturing rules (texture modulates diffuse).
    v4: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MatKey {
    doc: usize,
    app: usize,
    solid: bool,
    color: bool,
}

/// What an animation target is.
#[derive(Debug, Clone, Copy)]
enum Target {
    /// IR node, with the Transform fields (for the centre offset).
    Node(i32, Xf),
    /// Bone: skeleton handle, bone index, joint fields, centre of the
    /// parent joint.
    Bone(i32, i32, Xf, Vec3),
}

struct Joint {
    el: usize,
    parent: Option<usize>,
    name: String,
    xf: Xf,
    world: Mat4,
}

struct Builder<'a> {
    host: Host<'a>,
    w: SceneWriter<'a>,
    t: Tally,
    root_dir: String,
    docs: Vec<Loaded>,
    doc_by_path: HashMap<String, usize>,
    inline_stack: Vec<String>,
    images: HashMap<String, (i32, Channels)>,
    materials: HashMap<MatKey, i32>,
    meshes: HashMap<(usize, usize, usize), Option<i32>>,
    mesh_names: BTreeSet<String>,
    targets: HashMap<(usize, usize), Vec<Target>>,
    bones_json: Vec<J>,
    rigid: Vec<J>,
    skeletons: usize,
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}...", s.chars().take(n).collect::<String>()) }
}

impl<'a> Builder<'a> {
    fn doc(&self, d: usize) -> &Doc {
        &self.docs[d].doc
    }

    // ---- typed field access (invalid values are reported, defaults used)

    fn nums(&mut self, d: usize, e: usize, key: &str) -> Option<Vec<f64>> {
        match self.doc(d).nums(e, key) {
            Ok(v) => v,
            Err(m) => {
                self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_FIELD_INVALID", format!("{m}; the default is used"));
                None
            }
        }
    }
    fn fixed<const N: usize>(&mut self, d: usize, e: usize, key: &str, default: [f64; N]) -> [f64; N] {
        match self.nums(d, e, key) {
            None => default,
            Some(v) if v.len() == N => {
                let mut o = [0.0; N];
                o.copy_from_slice(&v);
                o
            }
            Some(v) => {
                let n = self.doc(d).name(e).to_string();
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_FIELD_INVALID",
                    format!("{n}.{key}: {} values where {N} are expected; the default is used", v.len()),
                );
                default
            }
        }
    }
    fn float(&mut self, d: usize, e: usize, key: &str, default: f64) -> f64 {
        self.fixed(d, e, key, [default])[0]
    }
    fn flag(&mut self, d: usize, e: usize, key: &str, default: bool) -> bool {
        match self.doc(d).boolean(e, key) {
            Ok(v) => v.unwrap_or(default),
            Err(m) => {
                self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_FIELD_INVALID", format!("{m}; the default is used"));
                default
            }
        }
    }
    fn ints(&mut self, d: usize, e: usize, key: &str) -> Vec<i64> {
        let v = self.nums(d, e, key).unwrap_or_default();
        if v.iter().any(|x| x.fract() != 0.0 || x.abs() > i64::from(u32::MAX) as f64) {
            let n = self.doc(d).name(e).to_string();
            self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_FIELD_INVALID", format!("{n}.{key}: a value is not a 32-bit integer; it is truncated"));
        }
        v.iter().map(|&x| x as i64).collect()
    }
    fn tuples<const N: usize>(&mut self, d: usize, e: usize, key: &str) -> Vec<[f64; N]> {
        let v = self.nums(d, e, key).unwrap_or_default();
        if !v.len().is_multiple_of(N) {
            let n = self.doc(d).name(e).to_string();
            self.t.add(
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "X3D_FIELD_INVALID",
                format!("{n}.{key}: {} values is not a multiple of {N}; the last {} are ignored", v.len(), v.len() % N),
            );
        }
        v.as_chunks::<N>().0.to_vec()
    }
    /// SFRotation in radians (the file's `UNIT angle` applied).
    fn rotation(&mut self, d: usize, e: usize, key: &str) -> Quat {
        let mut r = self.fixed(d, e, key, [0.0, 0.0, 1.0, 0.0]);
        r[3] *= self.docs[d].angle;
        axis_angle(r)
    }
    fn xf(&mut self, d: usize, e: usize) -> Xf {
        Xf {
            t: self.fixed(d, e, "translation", [0.0; 3]),
            r: self.rotation(d, e, "rotation"),
            s: self.fixed(d, e, "scale", [1.0; 3]),
            so: self.rotation(d, e, "scaleOrientation"),
            c: self.fixed(d, e, "center", [0.0; 3]),
        }
    }

    /// Children of `e` in container field `field`.
    fn kids(&self, d: usize, e: usize, field: &str) -> Vec<usize> {
        let doc = self.doc(d);
        doc.children(e).iter().copied().filter(|&c| doc.els[c].field.as_deref().unwrap_or_else(|| default_field(doc.name(c))) == field).collect()
    }
    /// First node of field `field`, resolved through USE (unresolved USE
    /// is reported).
    fn kid(&mut self, d: usize, e: usize, field: &str) -> Option<usize> {
        let c = *self.kids(d, e, field).first()?;
        self.resolve_use(d, c)
    }
    fn resolve_use(&mut self, d: usize, c: usize) -> Option<usize> {
        if let Some(m) = self.doc(d).els[c].use_missing.clone() {
            self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_USE_UNRESOLVED", format!("USE '{m}' names no earlier DEF; the node is skipped"));
            return None;
        }
        Some(self.doc(d).target(c))
    }

    fn label(&self, d: usize, e: usize) -> String {
        let doc = self.doc(d);
        doc.sf(e, "DEF").filter(|s| !s.is_empty()).unwrap_or_else(|| doc.name(e).to_string())
    }

    fn add_node(&mut self, name: &str, parent: i32, m: &Mat4, mesh: i32, skel: i32) -> Result<i32, i32> {
        let (trs, err) = Trs::from_mat4(m);
        let tol = 1e-6 * trs.s.iter().fold(1.0f64, |a, s| a.max(s.abs()));
        if err > tol {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "X3D_SHEAR_APPROXIMATED",
                format!("'{name}': non-uniform scale with scaleOrientation (or under a rotation) is a shear; the nearest translation / rotation / scale is used (error {err:.2e})"),
            );
        }
        self.w.add_node(name, parent, rig_trs(&trs), mesh, skel)
    }

    // ---------------------------------------------------------- traversal

    fn children(&mut self, d: usize, e: usize, field: &str, parent: i32) -> Result<(), i32> {
        for c in self.kids(d, e, field) {
            self.child(d, c, parent)?;
        }
        Ok(())
    }

    fn child(&mut self, d: usize, c: usize, parent: i32) -> Result<(), i32> {
        let Some(e) = self.resolve_use(d, c) else { return Ok(()) };
        let ty = self.doc(d).name(e).to_string();
        let name = self.label(d, e);
        match ty.as_str() {
            "Transform" | "CADPart" | "HAnimSite" => {
                let xf = self.xf(d, e);
                let n = self.add_node(&name, parent, &xf.matrix(), -1, -1)?;
                self.targets.entry((d, e)).or_default().push(Target::Node(n, xf));
                self.children(d, e, "children", n)?;
            }
            "Group" | "StaticGroup" | "CADAssembly" | "CADLayer" | "Anchor" | "Billboard" | "Collision" | "Layer" | "LayerSet" => {
                match ty.as_str() {
                    "Anchor" => self.t.add(RIG_CAT_DROPPED, RIG_SEV_INFO, "X3D_GROUP_BEHAVIOUR", "Anchor links are not kept; its children are read as a Group"),
                    "Billboard" => self.t.add(
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_LOW,
                        "X3D_GROUP_BEHAVIOUR",
                        "Billboard rotation towards the viewer is not kept; its children are read unrotated, as a Group",
                    ),
                    "Collision" => self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_INFO,
                        "X3D_GROUP_BEHAVIOUR",
                        "Collision behaviour and proxy geometry are not kept; its children are read as a Group",
                    ),
                    "LayerSet" | "Layer" => self.t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "X3D_GROUP_BEHAVIOUR", "layers are merged into one scene"),
                    _ => {}
                }
                let n = self.add_node(&name, parent, &IDENTITY, -1, -1)?;
                self.targets
                    .entry((d, e))
                    .or_default()
                    .push(Target::Node(n, Xf { t: [0.0; 3], r: bw_math::QUAT_IDENTITY, s: [1.0; 3], so: bw_math::QUAT_IDENTITY, c: [0.0; 3] }));
                let field = if ty == "LayerSet" { "layers" } else { "children" };
                self.children(d, e, field, n)?;
            }
            "Switch" => {
                let which = self.float(d, e, "whichChoice", -1.0);
                let mut list = self.kids(d, e, "children");
                list.extend(self.kids(d, e, "choice"));
                let n = self.add_node(&name, parent, &IDENTITY, -1, -1)?;
                if which >= 0.0 && (which as usize) < list.len() {
                    if list.len() > 1 {
                        self.t.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_LOW,
                            "X3D_SWITCH_CHOICE",
                            format!("Switch '{name}': only the active choice ({which}) of {} is read", list.len()),
                        );
                    }
                    self.child(d, list[which as usize], n)?;
                } else if !list.is_empty() {
                    self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "X3D_SWITCH_CHOICE",
                        format!("Switch '{name}': whichChoice {which} selects none of its {} children", list.len()),
                    );
                }
            }
            "LOD" => {
                let mut list = self.kids(d, e, "children");
                list.extend(self.kids(d, e, "level"));
                let n = self.add_node(&name, parent, &IDENTITY, -1, -1)?;
                if let Some(&first) = list.first() {
                    if list.len() > 1 {
                        self.t.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_LOW,
                            "X3D_LOD_FIRST_LEVEL",
                            format!("LOD '{name}': only the most detailed level of {} is read", list.len()),
                        );
                    }
                    self.child(d, first, n)?;
                }
            }
            "Shape" => {
                let geo = self.kid(d, e, "geometry");
                let app = self.kid(d, e, "appearance");
                if let Some(g) = geo
                    && let Some(h) = self.shared_mesh(d, g, app, &name)?
                {
                    self.w.add_node(&name, parent, RigTrs::IDENTITY, h, -1)?;
                }
            }
            "Inline" => self.inline(d, e, parent, &name)?,
            "HAnimHumanoid" => self.humanoid(d, e, parent, &name)?,
            "HAnimJoint" | "HAnimSegment" => {
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "X3D_HANIM_OUTSIDE_HUMANOID",
                    format!("{ty} outside an HAnimHumanoid is read as a Transform / Group"),
                );
                let xf = if ty == "HAnimJoint" {
                    self.xf(d, e)
                } else {
                    Xf { t: [0.0; 3], r: bw_math::QUAT_IDENTITY, s: [1.0; 3], so: bw_math::QUAT_IDENTITY, c: [0.0; 3] }
                };
                let n = self.add_node(&name, parent, &xf.matrix(), -1, -1)?;
                self.targets.entry((d, e)).or_default().push(Target::Node(n, xf));
                self.children(d, e, "children", n)?;
            }
            "Script" => self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_SCRIPT_UNSUPPORTED", "Script nodes are not run"),
            "TimeSensor" => {}
            t if t == "ProtoInstance" || self.doc(d).protos.contains(t) => {
                let pname = if t == "ProtoInstance" { self.doc(d).sf(e, "name").unwrap_or_default() } else { t.to_string() };
                self.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_HIGH,
                    "X3D_PROTO_UNSUPPORTED",
                    format!("prototype instance '{pname}' is not expanded (PROTO / EXTERNPROTO are not supported); its content is missing"),
                );
            }
            t => {
                if let Some(kind) = ignored_kind(t) {
                    if kind != "interpolator" && kind != "metadata" {
                        self.t.add(RIG_CAT_DROPPED, RIG_SEV_INFO, "X3D_NODE_IGNORED", format!("{kind} node {t} is not converted"));
                    }
                } else if default_field(t) == "geometry" {
                    self.t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "X3D_NODE_MISPLACED", format!("geometry node {t} outside a Shape is skipped"));
                } else {
                    self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_NODE_UNKNOWN", format!("node type {t} is not supported; it and its children are skipped"));
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- inline

    fn inline(&mut self, d: usize, e: usize, parent: i32, name: &str) -> Result<(), i32> {
        if !self.flag(d, e, "load", true) {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_INLINE_DISABLED", format!("Inline '{name}' has load FALSE and is not read"));
            return Ok(());
        }
        let urls = self.doc(d).mf_strings(e, "url");
        if self.inline_stack.len() >= MAX_INLINE_DEPTH {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_INLINE_DEPTH", format!("Inline files nested deeper than {MAX_INLINE_DEPTH} are not read"));
            return Ok(());
        }
        let dir = self.docs[d].dir.clone();
        let mut why = Vec::new();
        for u in &urls {
            let path = match resolve(u, &dir) {
                Ok(p) => p,
                Err(w) => {
                    why.push(format!("'{u}': {w}"));
                    continue;
                }
            };
            if !inside(&path, &self.root_dir) {
                why.push(format!("'{u}': outside the imported file's folder (the host only grants reads below it)"));
                continue;
            }
            if self.inline_stack.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_INLINE_CYCLE", format!("Inline '{u}' includes itself; the cycle is not followed"));
                return Ok(());
            }
            let child = match self.doc_by_path.get(&path) {
                Some(&c) => c,
                None => {
                    let Ok(bytes) = self.host.read_file(&path) else {
                        why.push(format!("'{u}': no such file"));
                        continue;
                    };
                    let doc = match decode(&bytes) {
                        Ok(doc) => doc,
                        Err((code, m)) => {
                            let code = if code == "X3D_PARSE_ERROR" { "X3D_INLINE_INVALID" } else { code };
                            self.t.add(RIG_CAT_DROPPED, RIG_SEV_HIGH, code, format!("Inline '{u}': {m}"));
                            return Ok(());
                        }
                    };
                    let c = self.load(doc, parent_dir(&path).unwrap_or(".").to_string());
                    self.doc_by_path.insert(path.clone(), c);
                    self.t.add(
                        RIG_CAT_READ,
                        RIG_SEV_INFO,
                        "X3D_INLINE_READ",
                        format!("Inline '{}' read ({})", last_component(&path), self.doc(c).encoding.label()),
                    );
                    c
                }
            };
            // Each file keeps its own UNIT length; scale the inlined scene
            // into the including file's units (19775-1, 7.2.5.5).
            let ratio = self.docs[child].length / self.docs[d].length;
            let m = Trs { s: [ratio; 3], ..Trs::IDENTITY }.to_mat4();
            let n = self.add_node(name, parent, &m, -1, -1)?;
            self.inline_stack.push(path);
            let scene = self.doc(child).scene;
            let r = self.children(child, scene, "children", n);
            self.inline_stack.pop();
            return r;
        }
        let msg = if why.is_empty() { format!("Inline '{name}' has no url") } else { format!("Inline '{name}': {}", why.join("; ")) };
        self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_INLINE_UNRESOLVED", msg);
        Ok(())
    }

    /// Register a parsed file; reports its statements the parser skipped.
    fn load(&mut self, doc: Doc, dir: String) -> usize {
        let unit = |cat: &str| doc.units.iter().rev().find(|u| u.category == cat);
        let mut length = 1.0;
        let mut angle = 1.0;
        for u in &doc.units {
            if u.factor <= 0.0 || !u.factor.is_finite() {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_UNIT_INVALID",
                    format!("UNIT {} {} {}: the factor must be positive; ignored", u.category, u.name, u.factor),
                );
            }
        }
        if let Some(u) = unit("length").filter(|u| u.factor > 0.0 && u.factor.is_finite()) {
            length = u.factor;
        }
        if let Some(u) = unit("angle").filter(|u| u.factor > 0.0 && u.factor.is_finite()) {
            angle = u.factor;
            if (angle - 1.0).abs() > 1e-15 {
                self.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "X3D_UNIT_ANGLE", format!("UNIT angle {} ({} rad): angles converted to radians", u.name, u.factor));
            }
        }
        for cat in ["mass", "force"] {
            if let Some(u) = unit(cat) {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_INFO, "X3D_UNIT_IGNORED", format!("UNIT {cat} {}: no {cat} values are imported", u.name));
            }
        }
        for (what, n) in &doc.skipped {
            let (code, sev) = if what.contains("PROTO") { ("X3D_PROTO_UNSUPPORTED", RIG_SEV_MEDIUM) } else { ("X3D_STATEMENT_SKIPPED", RIG_SEV_LOW) };
            self.t.add(RIG_CAT_DROPPED, sev, code, format!("{n} {what}(s) not supported; skipped"));
        }
        let major = doc.version.split('.').next().and_then(|m| m.parse::<u32>().ok()).unwrap_or(3);
        let v4 = doc.encoding != Encoding::Vrml97 && major >= 4;
        self.docs.push(Loaded { doc, dir, length, angle, v4 });
        self.docs.len() - 1
    }

    // ----------------------------------------------------------- geometry

    fn points(&mut self, d: usize, g: usize) -> Option<Vec<Vec3>> {
        let c = self.kid(d, g, "coord")?;
        let ty = self.doc(d).name(c).to_string();
        match ty.as_str() {
            "Coordinate" | "CoordinateDouble" => Some(self.tuples::<3>(d, c, "point")),
            other => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_GEOMETRY_UNSUPPORTED", format!("{other} coordinates are not supported"));
                None
            }
        }
    }
    fn normals(&mut self, d: usize, g: usize) -> Option<Vec<Vec3>> {
        let c = self.kid(d, g, "normal")?;
        (self.doc(d).name(c) == "Normal").then(|| self.tuples::<3>(d, c, "vector"))
    }
    fn texcoords(&mut self, d: usize, g: usize) -> Option<Vec<[f64; 2]>> {
        let mut c = self.kid(d, g, "texCoord")?;
        if self.doc(d).name(c) == "MultiTextureCoordinate" {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_MULTITEXTURE", "MultiTextureCoordinate: only the first texture coordinate set is read");
            c = self.kid(d, c, "texCoord")?;
        }
        match self.doc(d).name(c).to_string().as_str() {
            "TextureCoordinate" => Some(self.tuples::<2>(d, c, "point")),
            other => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_TEXCOORD_UNSUPPORTED", format!("{other} is not supported; the default texture mapping is used"));
                None
            }
        }
    }
    fn colors(&mut self, d: usize, g: usize) -> Option<Vec<[f64; 4]>> {
        let c = self.kid(d, g, "color")?;
        match self.doc(d).name(c) {
            "Color" => Some(self.tuples::<3>(d, c, "color").into_iter().map(|v| [v[0], v[1], v[2], 1.0]).collect()),
            "ColorRGBA" => Some(self.tuples::<4>(d, c, "color")),
            _ => None,
        }
    }

    fn report_stats(&mut self, ty: &str, st: geom::Stats) {
        if st.bad_index > 0 {
            self.t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "X3D_GEOMETRY_INVALID",
                format!("{ty}: {} polygon(s) with an index outside its array dropped", st.bad_index),
            );
        }
        if st.degenerate > 0 {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_INFO,
                "X3D_GEOMETRY_DEGENERATE",
                format!("{ty}: {} polygon(s) with fewer than three corners or no area dropped", st.degenerate),
            );
        }
        if st.fanned > 0 {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "X3D_POLYGON_FANNED",
                format!("{ty}: {} non-convex polygon(s) could not be ear-clipped and were fanned", st.fanned),
            );
        }
    }

    /// Geometry node → mesh data, `solid`, and whether it has colours.
    fn geometry(&mut self, d: usize, g: usize, textured: bool) -> Option<(Geo, bool)> {
        let ty = self.doc(d).name(g).to_string();
        let solid = self.flag(d, g, "solid", true);
        let tess = |b: &mut Self| {
            b.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_INFO,
                "X3D_PRIMITIVE_TESSELLATED",
                format!("{ty} tessellated ({} segments around, {} sphere bands) with the specification's texture mapping", prim::SEGMENTS, prim::STACKS),
            )
        };
        let geo = match ty.as_str() {
            "Box" => {
                let s = self.fixed(d, g, "size", [2.0; 3]);
                tess(self);
                prim::cuboid(s)
            }
            "Sphere" => {
                let r = self.float(d, g, "radius", 1.0);
                tess(self);
                prim::sphere(r)
            }
            "Cylinder" => {
                let (r, h) = (self.float(d, g, "radius", 1.0), self.float(d, g, "height", 2.0));
                let (side, top, bottom) = (self.flag(d, g, "side", true), self.flag(d, g, "top", true), self.flag(d, g, "bottom", true));
                tess(self);
                prim::cylinder(r, h, side, top, bottom)
            }
            "Cone" => {
                let (r, h) = (self.float(d, g, "bottomRadius", 1.0), self.float(d, g, "height", 2.0));
                let (side, bottom) = (self.flag(d, g, "side", true), self.flag(d, g, "bottom", true));
                tess(self);
                prim::cone(r, h, side, bottom)
            }
            "IndexedFaceSet"
            | "IndexedTriangleSet"
            | "TriangleSet"
            | "IndexedTriangleStripSet"
            | "IndexedTriangleFanSet"
            | "TriangleStripSet"
            | "TriangleFanSet"
            | "IndexedQuadSet"
            | "QuadSet"
            | "ElevationGrid" => self.polygon_set(d, g, &ty, textured)?,
            t if UNSUPPORTED_GEOMETRY.contains(&t) => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_GEOMETRY_UNSUPPORTED", format!("{t} geometry is not supported; the shape is skipped"));
                return None;
            }
            t => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_GEOMETRY_UNSUPPORTED", format!("geometry node {t} is not supported; the shape is skipped"));
                return None;
            }
        };
        for f in ["attrib", "fogCoord"] {
            if !self.kids(d, g, f).is_empty() {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_ATTRIB_DROPPED", format!("{ty}.{f} (shader attributes / fog depth) is not imported"));
            }
        }
        Some((geo, solid))
    }

    fn polygon_set(&mut self, d: usize, g: usize, ty: &str, textured: bool) -> Option<Geo> {
        let ccw = self.flag(d, g, "ccw", true);
        let npv = self.flag(d, g, "normalPerVertex", true);
        let cpv = self.flag(d, g, "colorPerVertex", true);
        let normals = self.normals(d, g);
        let tex = self.texcoords(d, g);
        let colors = self.colors(d, g);
        let a = Attrs { normals: normals.is_some(), texcoords: tex.is_some(), colors: colors.is_some(), normal_per_vertex: npv, color_per_vertex: cpv };
        type Parts = (Vec<Vec3>, Vec<Poly>, f64, bool, Option<Vec<[f64; 2]>>);
        let (points, polys, crease, convex, grid_uv): Parts = if ty == "ElevationGrid" {
            let xd = self.float(d, g, "xDimension", 0.0).max(0.0) as usize;
            let zd = self.float(d, g, "zDimension", 0.0).max(0.0) as usize;
            let (xs, zs) = (self.float(d, g, "xSpacing", 1.0), self.float(d, g, "zSpacing", 1.0));
            let h = self.nums(d, g, "height").unwrap_or_default();
            if h.len() != xd.saturating_mul(zd) {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_GEOMETRY_INVALID",
                    format!("ElevationGrid: {} heights for a {xd} x {zd} grid; missing heights are 0", h.len()),
                );
            }
            if xd.saturating_mul(zd) > 50_000_000 {
                self.t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "X3D_GEOMETRY_INVALID", format!("ElevationGrid of {xd} x {zd} points is too large; skipped"));
                return None;
            }
            let crease = self.float(d, g, "creaseAngle", 0.0) * self.docs[d].angle;
            let mut a = a;
            a.texcoords = true;
            let (pts, uv, polys) = geom::elevation_grid(xd, zd, xs, zs, &h, a);
            (pts, polys, crease, true, Some(uv))
        } else {
            let points = self.points(d, g)?;
            let n = points.len() as u32;
            let smooth = if npv { std::f64::consts::PI } else { 0.0 };
            match ty {
                "IndexedFaceSet" => {
                    let (ci, ni, ti, ki) =
                        (self.ints(d, g, "coordIndex"), self.ints(d, g, "normalIndex"), self.ints(d, g, "texCoordIndex"), self.ints(d, g, "colorIndex"));
                    let crease = if npv { self.float(d, g, "creaseAngle", 0.0) * self.docs[d].angle } else { 0.0 };
                    let convex = self.flag(d, g, "convex", true);
                    (points, geom::ifs_polys(&ci, &ni, &ti, &ki, a), crease, convex, None)
                }
                "IndexedTriangleSet" | "IndexedQuadSet" | "TriangleSet" | "QuadSet" => {
                    let k = if ty.contains("Triangle") { 3 } else { 4 };
                    let idx: Vec<u32> = if ty.starts_with("Indexed") {
                        self.ints(d, g, "index").into_iter().map(|i| u32::try_from(i).unwrap_or(u32::MAX)).collect()
                    } else {
                        (0..n).collect()
                    };
                    let (polys, rest) = geom::chunk_polys(&idx, k, a);
                    if rest > 0 {
                        self.t.add(
                            RIG_CAT_WARNING,
                            RIG_SEV_LOW,
                            "X3D_GEOMETRY_INVALID",
                            format!("{ty}: {rest} trailing index(es) do not make a whole polygon; ignored"),
                        );
                    }
                    (points, polys, smooth, true, None)
                }
                _ => {
                    let fan = ty.contains("Fan");
                    let lists = if ty.starts_with("Indexed") {
                        geom::split_lists(&self.ints(d, g, "index"))
                    } else {
                        let counts = self.ints(d, g, if fan { "fanCount" } else { "stripCount" });
                        match geom::counted_lists(&counts, points.len()) {
                            Ok(l) => l,
                            Err(m) => {
                                self.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "X3D_GEOMETRY_INVALID", format!("{ty}: {m}; skipped"));
                                return None;
                            }
                        }
                    };
                    let (polys, short) = geom::strip_fan_polys(&lists, fan, a);
                    if short > 0 {
                        self.t.add(
                            RIG_CAT_WARNING,
                            RIG_SEV_LOW,
                            "X3D_GEOMETRY_INVALID",
                            format!("{ty}: {short} strip(s) / fan(s) with fewer than 3 vertices ignored"),
                        );
                    }
                    (points, polys, smooth, true, None)
                }
            }
        };
        if normals.is_none() {
            self.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "X3D_NORMALS_GENERATED", "normals generated from the faces (creaseAngle / normalPerVertex rules)");
        }
        let tex_ref = grid_uv.as_deref().map(|g| tex.as_deref().unwrap_or(g)).or(tex.as_deref());
        let inp = Input {
            points: &points,
            normals: normals.as_deref(),
            texcoords: tex_ref,
            colors: colors.as_deref(),
            ccw,
            convex,
            crease,
            default_uv: textured && tex_ref.is_none(),
        };
        if textured && tex_ref.is_none() {
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_TEXCOORD_GENERATED",
                format!("{ty} without texture coordinates: the default bounding-box mapping is generated"),
            );
        }
        let (geo, st) = geom::build(&inp, &polys);
        self.report_stats(ty, st);
        Some(geo)
    }

    // ------------------------------------------------------------ textures

    fn image(&mut self, d: usize, tex: usize) -> Option<(i32, Channels)> {
        let urls = self.doc(d).mf_strings(tex, "url");
        let dir = self.docs[d].dir.clone();
        let mut why = Vec::new();
        for u in &urls {
            let path = match resolve(u, &dir) {
                Ok(p) => p,
                Err(w) => {
                    why.push(format!("'{u}': {w}"));
                    continue;
                }
            };
            if let Some(&h) = self.images.get(&path) {
                return Some(h);
            }
            if !inside(&path, &self.root_dir) {
                why.push(format!("'{u}': outside the imported file's folder (the host only grants reads below it)"));
                continue;
            }
            let Ok(bytes) = self.host.read_file(&path) else {
                why.push(format!("'{u}': no such file"));
                continue;
            };
            let name = last_component(&path).to_string();
            let ch = channels(&bytes);
            let info = ImageInfo { mime_type: mime_of(&name, &bytes), name, data: &bytes, uri: Some(u.clone()) };
            let h = self.w.add_image(&info).ok()?;
            self.images.insert(path, (h, ch));
            return Some((h, ch));
        }
        let msg = if why.is_empty() { "ImageTexture without a url".to_string() } else { format!("texture {}", why.join("; ")) };
        self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_TEXTURE_UNRESOLVED", trunc(&msg, 600));
        None
    }

    /// Texture node → texture binding (ImageTexture only).
    fn texture(&mut self, d: usize, tex: usize) -> Option<(RigTextureDesc, Channels)> {
        let mut tex = tex;
        if self.doc(d).name(tex) == "MultiTexture" {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_MULTITEXTURE", "MultiTexture: only the first texture is read, without its blending modes");
            tex = self.kid(d, tex, "texture")?;
        }
        let ty = self.doc(d).name(tex).to_string();
        if ty != "ImageTexture" {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_TEXTURE_UNSUPPORTED", format!("{ty} is not supported (only ImageTexture)"));
            return None;
        }
        let (img, ch) = self.image(d, tex)?;
        let mut desc = RigTextureDesc::new(img);
        let wrap = |r: bool| if r { RIG_WRAP_REPEAT } else { RIG_WRAP_CLAMP_TO_EDGE };
        desc.wrap_u = wrap(self.flag(d, tex, "repeatS", true));
        desc.wrap_v = wrap(self.flag(d, tex, "repeatT", true));
        if !self.kids(d, tex, "textureProperties").is_empty() {
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "X3D_TEXTURE_PROPERTIES_DROPPED",
                "TextureProperties (filtering, boundary modes, anisotropy) are not imported",
            );
        }
        Some((desc, ch))
    }

    /// Does the appearance bind any texture (so meshes need UVs)?
    fn textured(&self, d: usize, app: Option<usize>) -> bool {
        let Some(a) = app else { return false };
        if !self.kids(d, a, "texture").is_empty() {
            return true;
        }
        let doc = self.doc(d);
        self.kids(d, a, "material")
            .first()
            .map(|&m| doc.target(m))
            .is_some_and(|m| doc.children(m).iter().any(|&c| doc.els[c].field.as_deref().unwrap_or("").ends_with("Texture")))
    }

    // ----------------------------------------------------------- materials

    fn material(&mut self, d: usize, app: Option<usize>, solid: bool, color: bool) -> Result<i32, i32> {
        let key = MatKey { doc: d, app: app.unwrap_or(usize::MAX), solid, color };
        if let Some(&h) = self.materials.get(&key) {
            return Ok(h);
        }
        let v4 = self.docs[d].v4;
        let mat = app.and_then(|a| self.kid(d, a, "material"));
        let mty = mat.map(|m| self.doc(d).name(m).to_string()).unwrap_or_default();
        let mut base = [1.0f64, 1.0, 1.0, 1.0];
        let (mut metallic, mut roughness) = (0.0f64, 1.0f64);
        let mut ext = RigMaterialExt { double_sided: u32::from(!solid), ..Default::default() };
        // (field, slot) pairs of the material's own texture fields.
        let mut tex_fields: Vec<(&str, u32)> = Vec::new();
        let mut dropped_tex: Vec<&str> = Vec::new();
        let name = mat.map(|m| self.label(d, m)).or_else(|| app.map(|a| self.label(d, a))).unwrap_or_else(|| "X3D default".into());
        match (mat, mty.as_str()) {
            (Some(m), "Material" | "TwoSidedMaterial") => {
                let dc = self.fixed(d, m, "diffuseColor", [0.8; 3]);
                let tr = self.float(d, m, "transparency", 0.0);
                let sh = self.float(d, m, "shininess", 0.2);
                base = [dc[0], dc[1], dc[2], 1.0 - tr];
                roughness = (1.0 - sh).clamp(0.0, 1.0);
                ext.emissive_factor = self.fixed(d, m, "emissiveColor", [0.0; 3]).map(|c| c as f32);
                self.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_LOW,
                    "X3D_MATERIAL_PHONG",
                    "Material (Phong) → metallic-roughness: base = diffuseColor, alpha = 1 − transparency, roughness = 1 − shininess, metallic 0; specularColor and ambientIntensity are not kept",
                );
                if mty == "TwoSidedMaterial" {
                    ext.double_sided = 1;
                    if self.flag(d, m, "separateBackColor", false) {
                        self.t.add(
                            RIG_CAT_APPROXIMATED,
                            RIG_SEV_LOW,
                            "X3D_MATERIAL_TWO_SIDED",
                            "TwoSidedMaterial back colours are not kept; the front colours are used on both sides",
                        );
                    }
                } else {
                    tex_fields = vec![
                        ("diffuseTexture", RIG_TEX_BASE_COLOR),
                        ("emissiveTexture", RIG_TEX_EMISSIVE),
                        ("normalTexture", RIG_TEX_NORMAL),
                        ("occlusionTexture", RIG_TEX_OCCLUSION),
                    ];
                    dropped_tex = vec!["ambientTexture", "shininessTexture", "specularTexture"];
                    ext.normal_scale = self.float(d, m, "normalScale", 1.0) as f32;
                    ext.occlusion_strength = self.float(d, m, "occlusionStrength", 1.0) as f32;
                }
            }
            (Some(m), "PhysicalMaterial") => {
                let bc = self.fixed(d, m, "baseColor", [1.0; 3]);
                let tr = self.float(d, m, "transparency", 0.0);
                base = [bc[0], bc[1], bc[2], 1.0 - tr];
                metallic = self.float(d, m, "metallic", 1.0);
                roughness = self.float(d, m, "roughness", 1.0);
                ext.emissive_factor = self.fixed(d, m, "emissiveColor", [0.0; 3]).map(|c| c as f32);
                ext.normal_scale = self.float(d, m, "normalScale", 1.0) as f32;
                ext.occlusion_strength = self.float(d, m, "occlusionStrength", 1.0) as f32;
                tex_fields = vec![
                    ("baseTexture", RIG_TEX_BASE_COLOR),
                    ("metallicRoughnessTexture", RIG_TEX_METALLIC_ROUGHNESS),
                    ("emissiveTexture", RIG_TEX_EMISSIVE),
                    ("normalTexture", RIG_TEX_NORMAL),
                    ("occlusionTexture", RIG_TEX_OCCLUSION),
                ];
            }
            (Some(m), "UnlitMaterial") => {
                let ec = self.fixed(d, m, "emissiveColor", [1.0; 3]);
                let tr = self.float(d, m, "transparency", 0.0);
                base = [ec[0], ec[1], ec[2], 1.0 - tr];
                tex_fields = vec![("emissiveTexture", RIG_TEX_BASE_COLOR)];
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "X3D_MATERIAL_UNLIT",
                    "UnlitMaterial → a lit material with base colour = emissiveColor (and emissiveTexture as the base texture)",
                );
            }
            (Some(_), other) => {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_MATERIAL_UNSUPPORTED", format!("material node {other} is not supported; white is used"));
            }
            (None, _) => {
                self.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "X3D_MATERIAL_DEFAULT",
                    "a Shape without Material is unlit white in X3D; it is imported as a white lit material",
                );
            }
        }
        for c in base.iter_mut() {
            *c = c.clamp(0.0, 1.0);
        }
        if let Some(a) = app {
            if !self.kids(d, a, "shaders").is_empty() {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_SHADER_DROPPED", "programmable shaders are not imported");
            }
            if !self.kids(d, a, "backMaterial").is_empty() {
                self.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_LOW,
                    "X3D_MATERIAL_TWO_SIDED",
                    "Appearance backMaterial is not kept; the front material is used on both sides",
                );
            }
        }
        // Textures: the material's own texture fields, then Appearance.texture.
        let mut bound: Vec<(u32, RigTextureDesc, Channels)> = Vec::new();
        if let Some(m) = mat {
            for (f, slot) in &tex_fields {
                if let Some(t) = self.kid(d, m, f)
                    && let Some((desc, ch)) = self.texture(d, t)
                {
                    bound.push((*slot, desc, ch));
                    let mapping = format!("{}Mapping", f);
                    if self.doc(d).sf(m, &mapping).is_some_and(|s| !s.is_empty()) {
                        self.t.add(
                            RIG_CAT_APPROXIMATED,
                            RIG_SEV_LOW,
                            "X3D_TEXTURE_MAPPING",
                            format!("{mty}.{mapping} is not kept; every texture reads the first texture coordinate set"),
                        );
                    }
                }
            }
            for f in dropped_tex {
                if !self.kids(d, m, f).is_empty() {
                    self.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "X3D_TEXTURE_UNSUPPORTED",
                        format!("Material.{f} has no metallic-roughness equivalent; not imported"),
                    );
                }
            }
        }
        let mut appearance_texture = None;
        if let Some(a) = app
            && let Some(t) = self.kid(d, a, "texture")
        {
            if bound.iter().any(|(s, _, _)| *s == RIG_TEX_BASE_COLOR) {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_TEXTURE_UNSUPPORTED", "Appearance.texture ignored: the material has its own base texture");
            } else if let Some((desc, ch)) = self.texture(d, t) {
                appearance_texture = Some(ch);
                bound.push((RIG_TEX_BASE_COLOR, desc, ch));
            }
        }
        // VRML97 / X3D 3: an RGB(A) texture replaces the diffuse colour, a
        // grey one modulates it (17.2.2.x "lighting model"); X3D 4
        // modulates always.
        if let Some(ch) = appearance_texture
            && !v4
            && mat.is_some()
            && matches!(ch, Channels::Rgb | Channels::Rgba | Channels::Unknown)
        {
            base[0] = 1.0;
            base[1] = 1.0;
            base[2] = 1.0;
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_TEXTURE_REPLACES_DIFFUSE",
                "X3D 3 / VRML97: an RGB texture replaces the diffuse colour, so the base colour factor is white",
            );
        }
        if color {
            base[0] = 1.0;
            base[1] = 1.0;
            base[2] = 1.0;
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_COLOR_REPLACES_DIFFUSE",
                "Color / ColorRGBA replace the diffuse colour: imported as vertex colours over a white base colour",
            );
        }
        // Alpha: X3D 4 Appearance.alphaMode, else blending when anything is translucent.
        let has_alpha_tex = bound.iter().any(|(s, _, ch)| *s == RIG_TEX_BASE_COLOR && matches!(ch, Channels::Rgba | Channels::GreyAlpha));
        let mode = app.and_then(|a| self.doc(d).sf(a, "alphaMode")).unwrap_or_else(|| "AUTO".into());
        ext.alpha_mode = match mode.trim() {
            "OPAQUE" => RIG_ALPHA_OPAQUE,
            "MASK" => RIG_ALPHA_MASK,
            "BLEND" => RIG_ALPHA_BLEND,
            _ => {
                if base[3] < 1.0 || has_alpha_tex {
                    RIG_ALPHA_BLEND
                } else {
                    RIG_ALPHA_OPAQUE
                }
            }
        };
        if let Some(a) = app {
            ext.alpha_cutoff = self.float(d, a, "alphaCutoff", 0.5) as f32;
        }
        let h = self.w.add_material(&name, base.map(|c| c as f32), metallic.clamp(0.0, 1.0) as f32, roughness.clamp(0.0, 1.0) as f32)?;
        for (slot, desc, _) in &bound {
            let _ = self.w.set_material_texture(h, *slot, desc);
        }
        let _ = self.w.set_material_ext(h, &ext);
        self.materials.insert(key, h);
        Ok(h)
    }

    // --------------------------------------------------------------- meshes

    fn unique_mesh_name(&mut self, want: &str) -> String {
        let mut n = want.to_string();
        let mut k = 2;
        while !self.mesh_names.insert(n.clone()) {
            n = format!("{want}_{k}");
            k += 1;
        }
        n
    }

    /// The mesh of (geometry, appearance), built once per pair.
    fn shared_mesh(&mut self, d: usize, g: usize, app: Option<usize>, shape_name: &str) -> Result<Option<i32>, i32> {
        let key = (d, g, app.unwrap_or(usize::MAX));
        if let Some(h) = self.meshes.get(&key) {
            return Ok(*h);
        }
        let h = self.build_mesh(d, g, app, shape_name, None)?.map(|(h, _)| h);
        self.meshes.insert(key, h);
        Ok(h)
    }

    /// Build and add a mesh; `bake` transforms the positions first.
    /// Returns the handle and the per-vertex source coordinate indices.
    fn build_mesh(&mut self, d: usize, g: usize, app: Option<usize>, shape_name: &str, bake: Option<&Mat4>) -> Result<Option<(i32, Vec<u32>)>, i32> {
        let textured = self.textured(d, app);
        let Some((mut geo, solid)) = self.geometry(d, g, textured) else { return Ok(None) };
        if let Some(m) = bake {
            geom::transform(&mut geo, m);
        }
        if geo.idx.is_empty() {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_GEOMETRY_EMPTY", format!("'{shape_name}': the geometry has no triangles"));
            return Ok(None);
        }
        if geo.pos.len() > u32::MAX as usize || geo.pos.iter().any(|p| p.iter().any(|c| !c.is_finite() || c.abs() >= f32::MAX as f64)) {
            self.t.add(RIG_CAT_ERROR, RIG_SEV_HIGH, "X3D_GEOMETRY_INVALID", format!("'{shape_name}': coordinates are not finite 32-bit floats; skipped"));
            return Ok(None);
        }
        // TextureTransform is baked into the UVs (exact per mesh).
        if let (Some(a), Some(uv)) = (app, geo.uv.as_mut())
            && let Some(tt) = self.kid(d, a, "textureTransform")
        {
            let mut tt = tt;
            if self.doc(d).name(tt) == "MultiTextureTransform" {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_MULTITEXTURE", "MultiTextureTransform: only the first transform is read");
                match self.kid(d, tt, "textureTransform") {
                    Some(x) => tt = x,
                    None => tt = usize::MAX,
                }
            }
            if tt != usize::MAX && self.doc(d).name(tt) == "TextureTransform" {
                let c = self.fixed(d, tt, "center", [0.0; 2]);
                let r = self.float(d, tt, "rotation", 0.0) * self.docs[d].angle;
                let s = self.fixed(d, tt, "scale", [1.0; 2]);
                let tr = self.fixed(d, tt, "translation", [0.0; 2]);
                geom::texture_transform(uv, c, r, s, tr);
                self.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "X3D_TEXTURE_TRANSFORM_BAKED", "TextureTransform baked into the mesh UVs");
            } else if tt != usize::MAX {
                let n = self.doc(d).name(tt).to_string();
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_TEXTURE_UNSUPPORTED", format!("{n} is not supported"));
            }
        }
        let mat = self.material(d, app, solid, geo.col.is_some())?;
        let gname = self.doc(d).sf(g, "DEF").filter(|s| !s.is_empty()).unwrap_or_else(|| shape_name.to_string());
        let name = self.unique_mesh_name(&gname);
        let pos: Vec<[f32; 3]> = geo.pos.iter().map(|p| p.map(|c| c as f32)).collect();
        let h = self.w.add_mesh(&name, &pos, &geo.idx)?;
        let nrm: Vec<f32> = geo.nrm.iter().flat_map(|n| n.map(|c| c as f32)).collect();
        self.w.set_vertex_attr(h, RIG_ATTR_NORMAL, 0, &nrm)?;
        if let Some(uv) = &geo.uv {
            // X3D texture space has its origin bottom-left; the IR's is top-left.
            let flat: Vec<f32> = uv.iter().flat_map(|t| [t[0] as f32, (1.0 - t[1]) as f32]).collect();
            self.w.set_vertex_attr(h, RIG_ATTR_UV, 0, &flat)?;
        }
        if let Some(col) = &geo.col {
            let flat: Vec<f32> = col.iter().flat_map(|c| c.map(|x| x as f32)).collect();
            self.w.set_vertex_attr(h, RIG_ATTR_COLOR, 0, &flat)?;
        }
        self.w.add_submesh(h, 0, geo.idx.len() as u32, mat)?;
        Ok(Some((h, geo.src)))
    }

    // ---------------------------------------------------------------- HAnim

    fn humanoid(&mut self, d: usize, e: usize, parent: i32, name: &str) -> Result<(), i32> {
        let hname = self.doc(d).sf(e, "name").filter(|s| !s.is_empty()).unwrap_or_else(|| name.to_string());
        let version = self.doc(d).sf(e, "version").unwrap_or_default();
        let hxf = self.xf(d, e);
        let sk = self.w.add_skeleton(&hname)?;
        let node = self.add_node(&hname, parent, &hxf.matrix(), -1, sk)?;
        self.targets.entry((d, e)).or_default().push(Target::Node(node, hxf));
        self.skeletons += 1;
        // Children by field. Joints without a field (or `children`) that
        // are not USE references are skeleton roots, as in X3D 3.0 files.
        let doc = self.doc(d);
        let mut roots = Vec::new();
        let mut skin = Vec::new();
        for &c in doc.children(e) {
            let f = doc.els[c].field.clone().unwrap_or_else(|| default_field(doc.name(c)).to_string());
            let is_use = doc.els[c].use_of.is_some() || doc.els[c].use_missing.is_some();
            match (f.as_str(), doc.name(c)) {
                ("skeleton", _) => roots.push(c),
                ("children", "HAnimJoint" | "HAnimSite") if !is_use => roots.push(c),
                ("skin", _) => skin.push(c),
                ("children", "Shape" | "Group" | "Transform") => skin.push(c),
                _ => {}
            }
        }
        if roots.is_empty() {
            // Only the `joints` list: its joints that no listed joint has as a child.
            let listed: Vec<usize> = self.kids(d, e, "joints").into_iter().filter_map(|c| self.resolve_use(d, c)).collect();
            let doc = self.doc(d);
            let inner: BTreeSet<usize> = listed.iter().flat_map(|&j| doc.children(j).iter().map(|&c| doc.target(c))).collect();
            roots = listed.into_iter().filter(|j| !inner.contains(j)).collect();
        }
        let skin_coord = self.kid(d, e, "skinCoord");
        for (f, what) in [
            ("skinBindingCoords", "skinBindingCoords / skinBindingNormals"),
            ("skinBindingNormals", "skinBindingCoords / skinBindingNormals"),
            ("motions", "HAnimMotion"),
        ] {
            if !self.kids(d, e, f).is_empty() {
                self.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "X3D_HANIM_BINDING_IGNORED",
                    format!("HAnimHumanoid '{hname}': {what} not supported; skinCoord is taken as the skin at the default (all joints identity) pose"),
                );
            }
        }
        for f in ["jointBindingPositions", "jointBindingRotations", "jointBindingScales"] {
            if self.doc(d).has(e, f) {
                self.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "X3D_HANIM_BINDING_IGNORED",
                    format!("HAnimHumanoid '{hname}': {f} not supported; the bind pose is the default pose (all joints identity)"),
                );
            }
        }
        // Depth-first joint tree; attached geometry per joint (rigid).
        let mut joints: Vec<Joint> = Vec::new();
        let mut attached: Vec<(usize, usize, Mat4)> = Vec::new(); // (joint, element, local)
        let mut sites: Vec<(usize, J)> = Vec::new();
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut stack: Vec<(usize, Option<usize>)> = roots.iter().rev().map(|&r| (r, None)).collect();
        while let Some((c, parent_j)) = stack.pop() {
            let Some(el) = self.resolve_use(d, c) else { continue };
            let ty = self.doc(d).name(el).to_string();
            if ty == "HAnimSite" {
                match parent_j {
                    Some(j) => {
                        let xf = self.xf(d, el);
                        let sname = self.doc(d).sf(el, "name").unwrap_or_else(|| self.label(d, el));
                        sites.push((j, json!({ "name": sname, "translation": xf.t, "rotation": xf.r })));
                        attached.push((j, el, xf.matrix()));
                    }
                    None => self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_HANIM_SITE", "an HAnimSite at the skeleton root has no joint; skipped"),
                }
                continue;
            }
            if ty != "HAnimJoint" {
                match parent_j {
                    Some(j) if !matches!(ty.as_str(), "HAnimDisplacer") => attached.push((j, c, IDENTITY)),
                    _ => self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_NODE_IGNORED", format!("{ty} in an HAnim skeleton is not converted")),
                }
                continue;
            }
            if !seen.insert(el) {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_HANIM_JOINT_REUSED",
                    format!("HAnimHumanoid '{hname}': a joint appears twice in the skeleton; the second use is skipped"),
                );
                continue;
            }
            if joints.len() >= MAX_JOINTS {
                self.t.add(
                    RIG_CAT_ERROR,
                    RIG_SEV_HIGH,
                    "X3D_HANIM_TOO_MANY_JOINTS",
                    format!("HAnimHumanoid '{hname}': more than {MAX_JOINTS} joints; the rest are skipped"),
                );
                break;
            }
            let xf = self.xf(d, el);
            let pw = parent_j.map_or(IDENTITY, |p| joints[p].world);
            let jname = self.doc(d).sf(el, "name").filter(|s| !s.is_empty()).unwrap_or_else(|| self.label(d, el));
            joints.push(Joint { el, parent: parent_j, name: jname, xf, world: mat4_mul(&pw, &xf.matrix()) });
            let me = joints.len() - 1;
            if !self.kids(d, el, "displacers").is_empty() {
                self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_HANIM_DISPLACER_DROPPED", "HAnimDisplacer morphs are not imported");
            }
            let kids = self.kids(d, el, "children");
            for &k in kids.iter().rev() {
                let Some(kt) = self.resolve_use(d, k) else { continue };
                if self.doc(d).name(kt) == "HAnimSegment" {
                    if !self.kids(d, kt, "displacers").is_empty() {
                        self.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "X3D_HANIM_DISPLACER_DROPPED", "HAnimDisplacer morphs are not imported");
                    }
                    for s in self.kids(d, kt, "children") {
                        stack.push((s, Some(me)));
                    }
                } else {
                    stack.push((k, Some(me)));
                }
            }
        }
        // Children order: DFS pushes reversed lists, so `joints` is in
        // pre-order with siblings in document order.
        let mut names: BTreeSet<String> = BTreeSet::new();
        let mut ibms = Vec::with_capacity(joints.len());
        let mut mapped = 0usize;
        for (i, j) in joints.iter().enumerate() {
            let c = j.xf.c;
            let pc = j.parent.map_or([0.0; 3], |p| joints[p].xf.c);
            let pframe = j.parent.map_or(IDENTITY, |p| mat4_mul(&joints[p].world, &translate(joints[p].xf.c)));
            let frame = mat4_mul(&j.world, &translate(c));
            let rest = mat4_mul(&mat4_inverse(&pframe).unwrap_or(IDENTITY), &frame);
            let (rest_trs, err) = Trs::from_mat4(&rest);
            if err > 1e-6 * rest_trs.s.iter().fold(1.0f64, |a, s| a.max(s.abs())) {
                self.t.add(
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_MEDIUM,
                    "X3D_SHEAR_APPROXIMATED",
                    format!("joint '{}': non-uniform scale with scaleOrientation is a shear; the nearest TRS is used", j.name),
                );
            }
            let child_c = joints.iter().find(|k| k.parent == Some(i)).map(|k| k.xf.c);
            let length = child_c.map(|k| bw_math::length(bw_math::sub(k, c))).filter(|l| *l > 1e-9).unwrap_or(0.0);
            let mut bname = j.name.clone();
            let mut k = 2;
            while !names.insert(bname.clone()) {
                bname = format!("{}_{k}", j.name);
                k += 1;
            }
            if bname != j.name {
                self.t.add(RIG_CAT_CONVERTED, RIG_SEV_LOW, "X3D_HANIM_NAME_DUPLICATE", format!("joint name '{}' used twice; renamed '{bname}'", j.name));
            }
            let bind = Trs { t: bw_math::sub(c, pc), ..Trs::IDENTITY };
            let b = self.w.add_bone(
                sk,
                &BoneArgs {
                    id: i as u32,
                    parent_index: j.parent.map_or(-1, |p| p as i32),
                    name: &bname,
                    rest_local: rig_trs(&rest_trs),
                    bind_local: rig_trs(&bind),
                    length: if length > 0.0 { length } else { leaf_length(&joints, i) },
                    roll: 0.0,
                    deform: true,
                    role: 0,
                },
            )?;
            ibms.push(translate(bw_math::scale(c, -1.0)));
            self.targets.entry((d, j.el)).or_default().push(Target::Bone(sk, b, j.xf, pc));
            let mut hext = Map::new();
            hext.insert("name".into(), J::from(j.name.clone()));
            hext.insert("center".into(), json!(c));
            if let Some(def) = self.doc(d).sf(j.el, "DEF").filter(|s| !s.is_empty()) {
                hext.insert("def".into(), J::from(def));
            }
            for f in ["llimit", "ulimit", "stiffness"] {
                if let Some(v) = self.nums(d, j.el, f).filter(|v| !v.is_empty()) {
                    hext.insert(f.into(), json!(v));
                }
            }
            if self.doc(d).has(j.el, "limitOrientation") {
                let q = self.rotation(d, j.el, "limitOrientation");
                hext.insert("limitOrientation".into(), json!(q));
            }
            let js: Vec<J> = sites.iter().filter(|(sj, _)| *sj == i).map(|(_, s)| s.clone()).collect();
            if !js.is_empty() {
                hext.insert("sites".into(), J::Array(js));
            }
            let mut rec = json!({ "skeleton": sk, "bone": b, "side": hanim::side(&j.name), "extensions": { "x3d:hanim": hext } });
            if let Some(role) = hanim::humanoid(&j.name) {
                rec["standard_map"] = json!({ "humanoid": role });
                mapped += 1;
            }
            self.bones_json.push(rec);
        }
        if joints.iter().any(|j| self.doc(d).has(j.el, "llimit") || self.doc(d).has(j.el, "ulimit")) {
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_HANIM_LIMITS_KEPT",
                "joint llimit / ulimit / limitOrientation / stiffness kept in the bone extension x3d:hanim",
            );
        }
        self.t.add(
            RIG_CAT_READ,
            RIG_SEV_INFO,
            "X3D_HANIM_SKELETON",
            format!(
                "HAnimHumanoid '{hname}'{}: {} joints → skeleton; {mapped} mapped to VRM humanoid bones; bind pose = all joints identity, rest pose = the file's joint transforms",
                if version.is_empty() { String::new() } else { format!(" (HAnim {version})") },
                joints.len()
            ),
        );
        // Skin weights per skinCoord point, in bone order.
        let mut infl: HashMap<u32, Vec<(u32, f32)>> = HashMap::new();
        let mut weighted_joints = 0usize;
        for (b, j) in joints.iter().enumerate() {
            let idx = self.ints(d, j.el, "skinCoordIndex");
            if idx.is_empty() {
                continue;
            }
            weighted_joints += 1;
            let w = self.nums(d, j.el, "skinCoordWeight").unwrap_or_default();
            if w.len() != idx.len() {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_HANIM_WEIGHTS_INVALID",
                    format!(
                        "joint '{}': {} skinCoordIndex values but {} skinCoordWeight values; indices without a weight are skipped",
                        j.name,
                        idx.len(),
                        w.len()
                    ),
                );
            }
            for (k, &v) in idx.iter().enumerate() {
                let (Ok(v), Some(&wt)) = (u32::try_from(v), w.get(k)) else { continue };
                if wt > 0.0 && wt.is_finite() {
                    infl.entry(v).or_default().push((b as u32, wt as f32));
                }
            }
        }
        if weighted_joints > 0 && skin_coord.is_none() {
            self.t.add(
                RIG_CAT_WARNING,
                RIG_SEV_MEDIUM,
                "X3D_HANIM_SKIN_UNBOUND",
                format!("HAnimHumanoid '{hname}': joints carry skin weights but there is no skinCoord"),
            );
        }
        // Skin shapes (any Transform / Group around them is baked).
        let mut skin_shapes: Vec<(usize, Mat4)> = Vec::new();
        let mut todo: Vec<(usize, Mat4, usize)> = skin.iter().rev().map(|&s| (s, IDENTITY, 0)).collect();
        while let Some((c, m, depth)) = todo.pop() {
            let Some(el) = self.resolve_use(d, c) else { continue };
            match self.doc(d).name(el).to_string().as_str() {
                "Shape" => skin_shapes.push((el, m)),
                "Transform" | "Group" | "StaticGroup" if depth < 64 => {
                    let mm = if self.doc(d).name(el) == "Transform" { mat4_mul(&m, &self.xf(d, el).matrix()) } else { m };
                    for k in self.kids(d, el, "children").into_iter().rev() {
                        todo.push((k, mm, depth + 1));
                    }
                }
                other => self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_NODE_IGNORED", format!("{other} in HAnimHumanoid.skin is not converted")),
            }
        }
        let (mut unweighted, mut renorm) = (0usize, 0usize);
        for (s, m) in skin_shapes {
            let Some(g) = self.kid(d, s, "geometry") else { continue };
            let app = self.kid(d, s, "appearance");
            let sname = self.label(d, s);
            let coord = self.kid(d, g, "coord");
            let bake = (m != IDENTITY).then_some(m);
            let Some((h, src)) = self.build_mesh(d, g, app, &sname, bake.as_ref())? else { continue };
            self.w.add_node(&sname, node, RigTrs::IDENTITY, h, -1)?;
            if coord.is_none() || coord != skin_coord {
                self.t.add(
                    RIG_CAT_WARNING,
                    RIG_SEV_MEDIUM,
                    "X3D_HANIM_SKIN_UNBOUND",
                    format!("skin shape '{sname}' does not use the humanoid's skinCoord; it is not skinned (stays in humanoid space)"),
                );
                continue;
            }
            let (mut counts, mut bones, mut weights) = (Vec::with_capacity(src.len()), Vec::new(), Vec::new());
            for v in &src {
                let list = infl.get(v).map_or(&[][..], Vec::as_slice);
                counts.push(list.len() as u32);
                let sum: f32 = list.iter().map(|x| x.1).sum();
                if list.is_empty() {
                    unweighted += 1;
                } else if (sum - 1.0).abs() > 1e-3 {
                    renorm += 1;
                }
                for &(b, w) in list {
                    bones.push(b);
                    weights.push(w);
                }
            }
            self.w.set_skin(h, sk, &counts, &bones, &weights, &ibms)?;
        }
        if unweighted > 0 {
            self.t.add(
                RIG_CAT_READ,
                RIG_SEV_LOW,
                "X3D_HANIM_UNWEIGHTED",
                format!("HAnimHumanoid '{hname}': {unweighted} skin vertices have no joint weight and stay in humanoid space"),
            );
        }
        if renorm > 0 {
            self.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "X3D_HANIM_WEIGHTS_RENORMALIZED",
                format!("HAnimHumanoid '{hname}': {renorm} skin vertices have weights that do not sum to 1; skinning normalises them"),
            );
        }
        // Segment / site geometry: bound rigidly to its joint, in the
        // joint's frame at the default pose (PoseWorld·IBM = joint world).
        let mut rigid = 0usize;
        let mut todo: Vec<(usize, usize, Mat4, usize)> = attached.into_iter().rev().map(|(j, c, m)| (j, c, m, 0)).collect();
        while let Some((j, c, m, depth)) = todo.pop() {
            let Some(el) = self.resolve_use(d, c) else { continue };
            let ty = self.doc(d).name(el).to_string();
            match ty.as_str() {
                "Shape" => {
                    let Some(g) = self.kid(d, el, "geometry") else { continue };
                    let app = self.kid(d, el, "appearance");
                    let sname = self.label(d, el);
                    let Some((h, src)) = self.build_mesh(d, g, app, &sname, Some(&m))? else { continue };
                    self.w.add_node(&sname, node, RigTrs::IDENTITY, h, -1)?;
                    let n = src.len();
                    self.w.set_skin(h, sk, &vec![1; n], &vec![j as u32; n], &vec![1.0; n], &ibms)?;
                    self.rigid.push(json!({ "mesh": h, "island": null, "skeleton": sk, "bone": j }));
                    rigid += 1;
                }
                "Transform" | "Group" | "StaticGroup" | "HAnimSite" if depth < 64 => {
                    let mm = if ty == "Group" || ty == "StaticGroup" { m } else { mat4_mul(&m, &self.xf(d, el).matrix()) };
                    // An HAnimSite's own transform is already in `m` at depth 0.
                    let mm = if ty == "HAnimSite" && depth == 0 { m } else { mm };
                    for k in self.kids(d, el, "children").into_iter().rev() {
                        todo.push((j, k, mm, depth + 1));
                    }
                }
                "HAnimJoint" => {}
                other => {
                    if ignored_kind(other).is_none() {
                        self.t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "X3D_NODE_IGNORED", format!("{other} in an HAnim segment is not converted"));
                    }
                }
            }
        }
        if rigid > 0 {
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_HANIM_SEGMENT_RIGID",
                "HAnimSegment / HAnimSite geometry is a mesh at the default pose bound rigidly to its joint (100 % weights and a rig.rigid attachment)",
            );
        }
        // Other humanoid content (viewpoints, ...) is not converted.
        if !self.kids(d, e, "viewpoints").is_empty() {
            self.t.add(RIG_CAT_DROPPED, RIG_SEV_INFO, "X3D_NODE_IGNORED", "HAnimHumanoid.viewpoints (HAnimSite viewpoints) are not converted");
        }
        Ok(())
    }

    // ------------------------------------------------------------ animation

    /// TimeSensor → interpolator → Transform / HAnimJoint routes → clips.
    fn animations(&mut self) -> Result<(), i32> {
        let mut clips = 0usize;
        let mut ignored: BTreeMap<String, usize> = BTreeMap::new();
        for d in 0..self.docs.len() {
            let routes = self.doc(d).routes.clone();
            let def = |b: &Self, n: &str| b.doc(d).defs.get(n).copied();
            // Interpolator → (sensor) and → [(target, field)].
            let mut driven: BTreeMap<String, Vec<String>> = BTreeMap::new(); // sensor → interpolators
            let mut outs: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new(); // interp → (target, field)
            let mut used = vec![false; routes.len()];
            for (i, r) in routes.iter().enumerate() {
                let (Some(f), Some(t)) = (def(self, &r.from_node), def(self, &r.to_node)) else { continue };
                let (fty, tty) = (self.doc(d).name(f).to_string(), self.doc(d).name(t).to_string());
                if fty == "TimeSensor"
                    && r.from_field == "fraction_changed"
                    && tty.ends_with("Interpolator")
                    && matches!(r.to_field.as_str(), "set_fraction" | "fraction")
                {
                    driven.entry(r.from_node.clone()).or_default().push(r.to_node.clone());
                    used[i] = true;
                } else if matches!(fty.as_str(), "PositionInterpolator" | "OrientationInterpolator")
                    && r.from_field == "value_changed"
                    && matches!(tty.as_str(), "Transform" | "HAnimJoint" | "HAnimHumanoid" | "CADPart")
                {
                    let field = r.to_field.strip_prefix("set_").unwrap_or(&r.to_field).to_string();
                    if matches!(field.as_str(), "translation" | "rotation" | "scale") {
                        outs.entry(r.from_node.clone()).or_default().push((r.to_node.clone(), field));
                        used[i] = true;
                    }
                }
            }
            for (sensor, interps) in &driven {
                let Some(se) = def(self, sensor) else { continue };
                let cycle = self.float(d, se, "cycleInterval", 1.0);
                let mut channels: Vec<(ChannelSpec, Vec<f32>, Vec<f32>)> = Vec::new();
                for ip in interps {
                    let Some(ie) = def(self, ip) else { continue };
                    let Some(targets) = outs.get(ip).cloned() else { continue };
                    let ity = self.doc(d).name(ie).to_string();
                    let key = self.nums(d, ie, "key").unwrap_or_default();
                    let n = key.len();
                    let mut times: Vec<f32> = key.iter().map(|k| (k * cycle) as f32).collect();
                    // Repeated keys (a jump) become 0.1 ms apart: IR key times increase strictly.
                    if times.windows(2).all(|w| w[1] >= w[0]) && times.windows(2).any(|w| w[1] <= w[0]) {
                        for i in 1..times.len() {
                            if times[i] <= times[i - 1] {
                                times[i] = times[i - 1] + 1e-4;
                            }
                        }
                        self.t.add(
                            RIG_CAT_APPROXIMATED,
                            RIG_SEV_LOW,
                            "X3D_INTERPOLATOR_KEYS_NUDGED",
                            format!("{ip}: repeated keys (a jump) are 0.1 ms apart in the clip"),
                        );
                    }
                    let rot = ity == "OrientationInterpolator";
                    let raw = self.nums(d, ie, "keyValue").unwrap_or_default();
                    let width = if rot { 4 } else { 3 };
                    if n == 0 || raw.len() != n * width || times.windows(2).any(|w| w[1] < w[0]) {
                        self.t.add(
                            RIG_CAT_DROPPED,
                            RIG_SEV_MEDIUM,
                            "X3D_INTERPOLATOR_INVALID",
                            format!("{ity} '{ip}': {n} keys, {} keyValue numbers (need {}), keys must not decrease; not converted", raw.len(), n * width),
                        );
                        continue;
                    }
                    for (tn, field) in targets {
                        let Some(te) = def(self, &tn) else { continue };
                        if rot != (field == "rotation") {
                            *ignored.entry(format!("{ip}.value_changed TO {tn}.{field} (value type mismatch)")).or_default() += 1;
                            continue;
                        }
                        let list = self.targets.get(&(d, te)).cloned().unwrap_or_default();
                        if list.is_empty() {
                            *ignored.entry(format!("{ip}.value_changed TO {tn}.{field} (target not imported)")).or_default() += 1;
                        }
                        for target in list {
                            match self.channel_values(&target, &field, &raw, d) {
                                Ok((spec, vals)) => channels.push((spec, times.clone(), vals)),
                                Err(why) => {
                                    self.t.add(
                                        RIG_CAT_DROPPED,
                                        RIG_SEV_MEDIUM,
                                        "X3D_ROUTE_UNSUPPORTED",
                                        format!("ROUTE {ip}.value_changed TO {tn}.{field}: {why}"),
                                    );
                                }
                            }
                        }
                    }
                }
                if channels.is_empty() {
                    continue;
                }
                let clip = self.w.add_animation(sensor)?;
                for (spec, times, values) in &channels {
                    self.w.add_anim_channel(
                        clip,
                        &ChannelInfo {
                            target_kind: spec.kind,
                            target: spec.target,
                            bone: spec.bone,
                            path: spec.path,
                            interpolation: RIG_INTERP_LINEAR,
                            times,
                            values,
                        },
                    )?;
                }
                clips += 1;
            }
            for (i, r) in routes.iter().enumerate() {
                if !used[i] {
                    *ignored.entry(format!("{}.{} TO {}.{}", r.from_node, r.from_field, r.to_node, r.to_field)).or_default() += 1;
                }
            }
        }
        if clips > 0 {
            self.t.add(
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "X3D_ANIMATION_CONVERTED",
                format!("{clips} TimeSensor(s) → clips (time = key × cycleInterval, linear; loop and start / stop times are not kept)"),
            );
        }
        if !ignored.is_empty() {
            let list: Vec<&str> = ignored.keys().take(8).map(String::as_str).collect();
            let more = if ignored.len() > 8 { format!(" and {} more", ignored.len() - 8) } else { String::new() };
            self.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "X3D_ROUTE_IGNORED",
                format!("{} ROUTE(s) not converted (events, sensors, scripts): {}{more}", ignored.len(), list.join(", ")),
            );
        }
        Ok(())
    }

    /// IR channel for an X3D field animation of `target`; values are the
    /// interpolator's keyValue (rotation in the file's angle unit).
    fn channel_values(&self, target: &Target, field: &str, raw: &[f64], d: usize) -> Result<(ChannelSpec, Vec<f32>), String> {
        let angle = self.docs[d].angle;
        let (kind, tgt, bone, xf) = match *target {
            Target::Node(n, xf) => (RIG_ANIM_TARGET_NODE, n, -1, xf),
            Target::Bone(s, b, xf, _) => (RIG_ANIM_TARGET_BONE, s, b, xf),
        };
        let is_bone = matches!(target, Target::Bone(..));
        let centred = bw_math::length(xf.c) > 1e-12;
        let spec = |path| ChannelSpec { kind, target: tgt, bone, path };
        match field {
            "translation" => {
                // IR translation = t + offset, where the offset is the
                // translation part of the transform with t = 0 (node), or
                // the joint centre relative to its parent's (bone).
                let off = match *target {
                    Target::Bone(_, _, xf, pc) => bw_math::sub(xf.c, pc),
                    Target::Node(..) => {
                        let m = Xf { t: [0.0; 3], ..xf }.matrix();
                        [m[12], m[13], m[14]]
                    }
                };
                Ok((
                    spec(RIG_ANIM_PATH_TRANSLATION),
                    raw.as_chunks::<3>().0.iter().flat_map(|v| [v[0] + off[0], v[1] + off[1], v[2] + off[2]].map(|x| x as f32)).collect(),
                ))
            }
            "rotation" => {
                if !is_bone && centred {
                    return Err("rotating a Transform with a non-zero center moves its origin; not converted".into());
                }
                if !(xf.so_identity() || xf.uniform()) {
                    return Err("rotation under a non-uniform scale with scaleOrientation; not converted".into());
                }
                Ok((
                    spec(RIG_ANIM_PATH_ROTATION),
                    raw.as_chunks::<4>().0.iter().flat_map(|v| axis_angle([v[0], v[1], v[2], v[3] * angle]).map(|x| x as f32)).collect(),
                ))
            }
            _ => {
                if (!is_bone && centred) || !xf.so_identity() {
                    return Err("scaling with a non-zero center or a scaleOrientation; not converted".into());
                }
                Ok((spec(RIG_ANIM_PATH_SCALE), raw.iter().map(|&x| x as f32).collect()))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ChannelSpec {
    kind: u32,
    target: i32,
    bone: i32,
    path: u32,
}

/// Length of a leaf joint: half its parent's, or 0.1 at the root.
fn leaf_length(joints: &[Joint], i: usize) -> f64 {
    let Some(p) = joints[i].parent else { return 0.1 };
    let pc = joints[p].xf.c;
    let l = bw_math::length(bw_math::sub(joints[i].xf.c, pc));
    if l > 1e-9 { l * 0.5 } else { 0.1 }
}

/// Import options: an object; no options are defined yet.
pub fn check_options(json: &str) -> Result<(), String> {
    if json.trim().is_empty() {
        return Ok(());
    }
    let v: J = serde_json::from_str(json).map_err(|e| format!("options are not JSON: {e}"))?;
    match v.as_object() {
        Some(o) if o.is_empty() => Ok(()),
        Some(o) => Err(format!("unknown import option '{}'", o.keys().next().map_or("", String::as_str))),
        None => Err("options must be a JSON object".into()),
    }
}

/// Read the X3D / VRML file at `path` into `scene`.
pub fn import(host: Host<'_>, path: &str, options: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    host.checkpoint(0.0, "reading X3D")?;
    if let Err(e) = check_options(options) {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "X3D_OPTIONS_INVALID", &e);
        return Err(RIG_ERR_INVALID);
    }
    let bytes = host.read_file(path)?;
    let doc = match decode(&bytes) {
        Ok(d) => d,
        Err((code, msg)) => {
            w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &msg);
            return Err(if code.ends_with("UNSUPPORTED") { RIG_ERR_UNSUPPORTED } else { RIG_ERR_FORMAT });
        }
    };
    host.checkpoint(0.2, "building scene")?;
    let format = match doc.encoding {
        Encoding::Vrml97 => "vrml",
        _ => "x3d",
    };
    w.set_metadata("format", &J::from(format).to_string())?;
    w.set_metadata("source_up_axis", "\"y\"")?;
    w.set_metadata("source_right_handed", "true")?;
    let dir = parent_dir(path).unwrap_or(".").to_string();
    let mut b = Builder {
        host,
        w,
        t: Tally::default(),
        root_dir: dir.clone(),
        docs: Vec::new(),
        doc_by_path: HashMap::new(),
        inline_stack: vec![normalize(path, sep_of(path))],
        images: HashMap::new(),
        materials: HashMap::new(),
        meshes: HashMap::new(),
        mesh_names: BTreeSet::new(),
        targets: HashMap::new(),
        bones_json: Vec::new(),
        rigid: Vec::new(),
        skeletons: 0,
    };
    let root = b.load(doc, dir);
    let length = b.docs[root].length;
    b.w.set_metadata("source_unit_scale_meters", &J::from(length).to_string())?;
    let info = {
        let doc = b.doc(root);
        let units: Vec<J> = doc.units.iter().map(|u| json!({ "category": u.category, "name": u.name, "conversionFactor": u.factor })).collect();
        let meta: Map<String, J> = doc.meta.iter().map(|(k, v)| (k.clone(), J::from(v.clone()))).collect();
        json!({ "encoding": doc.encoding.label(), "version": doc.version, "profile": doc.profile, "units": units, "meta": meta })
    };
    let label = format!(
        "{} {}{}",
        b.doc(root).encoding.label(),
        b.doc(root).version,
        if b.doc(root).profile.is_empty() { String::new() } else { format!(", profile {}", b.doc(root).profile) }
    );
    b.t.add(RIG_CAT_READ, RIG_SEV_INFO, "X3D_ENCODING", format!("{label}; Y-up, right-handed (no axis conversion)"));
    let top = if (length - 1.0).abs() > 1e-15 {
        let unit_name = b.doc(root).units.iter().rev().find(|u| u.category == "length").map(|u| u.name.clone()).unwrap_or_default();
        b.t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "X3D_UNIT_CONVERTED", format!("UNIT length {unit_name} ({length} m): a root node scales the scene to metres"));
        let m = Trs { s: [length; 3], ..Trs::IDENTITY }.to_mat4();
        match b.add_node("X3D", -1, &m, -1, -1) {
            Ok(n) => n,
            Err(e) => {
                b.t.flush(&mut b.w);
                return Err(e);
            }
        }
    } else {
        -1
    };
    let scene_el = b.doc(root).scene;
    let kids = b.kids(root, scene_el, "children");
    let total = kids.len().max(1);
    for (i, c) in kids.into_iter().enumerate() {
        if let Err(e) = host.checkpoint(0.2 + 0.7 * i as f32 / total as f32, "building scene").and_then(|_| b.child(root, c, top)) {
            b.t.flush(&mut b.w);
            return Err(e);
        }
    }
    if let Err(e) = b.animations() {
        b.t.flush(&mut b.w);
        return Err(e);
    }
    let _ = b.w.set_extension("x3d:meta", &info.to_string());
    if b.skeletons > 0 || !b.bones_json.is_empty() {
        let rig = json!({ "schema": RIG_DATA_SCHEMA, "bones": b.bones_json, "rig": { "rigid": b.rigid } });
        match b.w.set_rig_json(&rig.to_string()) {
            Ok(()) | Err(RIG_ERR_INVALID) | Err(RIG_ERR_UNSUPPORTED) => {}
            Err(e) => {
                b.t.flush(&mut b.w);
                return Err(e);
            }
        }
    }
    b.t.flush(&mut b.w);
    host.progress(1.0, "X3D read");
    Ok(())
}
