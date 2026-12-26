//! Mesh data in Blender's own space (ADR-0068), from any of the three
//! layouts the files use:
//!
//! * Blender 5.x: `Mesh.attribute_storage` (`Attribute` entries with a name,
//!   an attribute type, a domain and an `AttributeArray` or
//!   `AttributeSingle`). Types seen in 5.3 files: 0 bool, 2 int16 pair,
//!   3 int32, 4 int32 pair, 6 float2, 7 float3, 9 byte colour, 10 float
//!   colour; domains 0 point, 1 edge, 2 face, 3 corner.
//! * Blender 3.5 to 4.x: generic `CustomData` layers in `vdata` / `edata` /
//!   `pdata` / `ldata` (`position`, `.corner_vert`, `material_index`,
//!   `sharp_face`, UV maps, colour attributes). Layer types seen: 11 int32,
//!   17 byte colour, 41 custom normal (int16 pair), 46 int32 pair, 47 float
//!   colour, 48 float3, 49 float2, 50 bool.
//! * Blender 2.80 to 3.4 (and 3.5 / 3.6, which still write it): `MVert`
//!   (type 0), `MEdge` (3), `MPoly` (25; bit 0 of `flag` = smooth),
//!   `MLoop` (26), `MLoopUV` (16), `MLoopCol` (17).
//!
//! Vertex weights are `MDeformVert` layers (type 2) or `Mesh.dvert` in
//! every version. Face offsets come from `poly_offset_indices` (3.6+) or
//! `MPoly`. Names starting with `.` are Blender-internal (selection,
//! topology) and are not attributes.

use crate::view::{Blend, S};

/// Element count cap for one mesh domain (corrupt counts stop here).
pub const MAX_ELEMENTS: usize = 50_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    Point,
    Edge,
    Face,
    Corner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int32,
    Int2,
    Short2,
    Float2,
    Float3,
    ByteColor,
    FloatColor,
}

impl Kind {
    fn size(self) -> usize {
        match self {
            Kind::Bool => 1,
            Kind::Int32 | Kind::Short2 | Kind::ByteColor => 4,
            Kind::Int2 | Kind::Float2 => 8,
            Kind::Float3 => 12,
            Kind::FloatColor => 16,
        }
    }
    /// 5.x attribute type code.
    fn from_attr(t: i64) -> Option<Kind> {
        Some(match t {
            0 => Kind::Bool,
            2 => Kind::Short2,
            3 => Kind::Int32,
            4 => Kind::Int2,
            6 => Kind::Float2,
            7 => Kind::Float3,
            9 => Kind::ByteColor,
            10 => Kind::FloatColor,
            _ => return None,
        })
    }
    /// 3.x / 4.x CustomData generic layer type.
    fn from_layer(t: i64) -> Option<Kind> {
        Some(match t {
            11 => Kind::Int32,
            17 => Kind::ByteColor,
            41 => Kind::Short2,
            46 => Kind::Int2,
            47 => Kind::FloatColor,
            48 => Kind::Float3,
            49 => Kind::Float2,
            50 => Kind::Bool,
            _ => return None,
        })
    }
}

/// One generic attribute, decoded.
struct Attr<'d> {
    name: String,
    kind: Kind,
    domain: Domain,
    /// Element bytes (`len` elements) or one element broadcast.
    bytes: &'d [u8],
    single: bool,
}

impl Attr<'_> {
    fn elem(&self, i: usize) -> Option<&[u8]> {
        let s = self.kind.size();
        let i = if self.single { 0 } else { i };
        self.bytes.get(i * s..i * s + s)
    }
}

#[derive(Debug, Default, Clone)]
pub struct MeshData {
    pub positions: Vec<[f64; 3]>,
    /// `faces + 1` corner offsets.
    pub face_offsets: Vec<usize>,
    pub corner_verts: Vec<u32>,
    /// (name, per corner).
    pub uvs: Vec<(String, Vec<[f32; 2]>)>,
    /// (name, per corner), linear RGBA.
    pub colors: Vec<(String, Vec<[f32; 4]>)>,
    /// Per corner, when stored as plain vectors.
    pub normals: Option<Vec<[f32; 3]>>,
    /// Custom normals stored encoded (relative to Blender's corner normal
    /// spaces); not decoded.
    pub encoded_normals: bool,
    pub mat_index: Vec<i32>,
    pub sharp_face: Vec<bool>,
    pub sharp_edges: bool,
    /// Per vertex: (group index, weight).
    pub dverts: Vec<Vec<(i32, f32)>>,
    /// Attributes not mapped (name, why).
    pub skipped: Vec<String>,
    /// Problems that made parts unreadable.
    pub problems: Vec<String>,
}

fn f32s<const N: usize>(e: crate::file::Endian, b: &[u8]) -> [f32; N] {
    let mut o = [0.0f32; N];
    for (i, v) in o.iter_mut().enumerate() {
        *v = e.f32(b, i * 4).unwrap_or(0.0);
    }
    o
}

/// sRGB byte to linear (the transfer function of IEC 61966-2-1).
pub fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn byte_color(b: &[u8]) -> [f32; 4] {
    [srgb_to_linear(b[0]), srgb_to_linear(b[1]), srgb_to_linear(b[2]), b[3] as f32 / 255.0]
}

fn count(s: &S, names: &[&str]) -> usize {
    names.iter().find_map(|n| s.num(n)).map_or(0, |v| (v.max(0.0) as usize).min(MAX_ELEMENTS))
}

/// Read the mesh `me` (a `Mesh` view).
pub fn read(b: &Blend, me: &S) -> MeshData {
    let e = b.e;
    let mut out = MeshData::default();
    let nv = count(me, &["totvert", "verts_num"]);
    let ne = count(me, &["totedge", "edges_num"]);
    let nf = count(me, &["totpoly", "faces_num"]);
    let nc = count(me, &["totloop", "corners_num"]);
    let dom_len = |d: Domain| match d {
        Domain::Point => nv,
        Domain::Edge => ne,
        Domain::Face => nf,
        Domain::Corner => nc,
    };

    let mut attrs: Vec<Attr> = Vec::new();
    let (mut legacy_vert, mut legacy_poly, mut legacy_loop) = (0u64, 0u64, 0u64);
    let mut legacy_uv: Vec<(String, u64)> = Vec::new();
    let mut dvert_ptr = 0u64;

    // 5.x attribute storage.
    if let Some(st) = me.sub("attribute_storage") {
        let n = (st.i("dna_attributes_num").max(0) as usize).min(65536);
        for a in b.array(st.ptr("dna_attributes"), "Attribute", n) {
            let name = b.cstr(a.ptr("name")).unwrap_or_default();
            let domain = match a.i("domain") {
                0 => Domain::Point,
                1 => Domain::Edge,
                2 => Domain::Face,
                3 => Domain::Corner,
                d => {
                    out.skipped.push(format!("{name} (domain {d})"));
                    continue;
                }
            };
            let Some(kind) = Kind::from_attr(a.i("data_type")) else {
                if !name.starts_with('.') {
                    out.skipped.push(format!("{name} (attribute type {})", a.i("data_type")));
                }
                continue;
            };
            let single = a.i("storage_type") == 1;
            let holder = if single { b.deref(a.ptr("data"), "AttributeSingle") } else { b.deref(a.ptr("data"), "AttributeArray") };
            let Some(h) = holder else {
                out.problems.push(format!("attribute '{name}' has no data"));
                continue;
            };
            let want = if single { kind.size() } else { dom_len(domain).saturating_mul(kind.size()) };
            match b.bytes_at(h.ptr("data")).filter(|d| d.len() >= want) {
                Some(bytes) => attrs.push(Attr { name, kind, domain, bytes: &bytes[..want], single }),
                None if want == 0 => {}
                None => out.problems.push(format!("attribute '{name}' data is missing or short")),
            }
        }
    }

    // CustomData layers (all versions before 5.0; vertex weights in 5.x too).
    for (cd, domain) in [("vdata", Domain::Point), ("edata", Domain::Edge), ("pdata", Domain::Face), ("ldata", Domain::Corner)] {
        let Some(c) = me.sub(cd) else { continue };
        let n = (c.i("totlayer").max(0) as usize).min(4096);
        for l in b.array(c.ptr("layers"), "CustomDataLayer", n) {
            let t = l.i("type");
            let name = l.str("name");
            let data = l.ptr("data");
            let len = dom_len(domain);
            match (t, domain) {
                (0, Domain::Point) => legacy_vert = data,
                (2, Domain::Point) => dvert_ptr = data,
                (25, Domain::Face) => legacy_poly = data,
                (26, Domain::Corner) => legacy_loop = data,
                (16, Domain::Corner) => legacy_uv.push((name, data)),
                (17, _) if b.struct_name_at(data) == Some("MLoopCol") || Kind::from_layer(t).is_some() => {
                    if let Some(bytes) = b.bytes_at(data).filter(|d| d.len() >= len * 4) {
                        attrs.push(Attr { name, kind: Kind::ByteColor, domain, bytes: &bytes[..len * 4], single: false });
                    }
                }
                (3 | 15 | 34, _) => {}
                _ => match Kind::from_layer(t) {
                    Some(kind) => {
                        let want = len.saturating_mul(kind.size());
                        match b.bytes_at(data).filter(|d| d.len() >= want) {
                            Some(bytes) => attrs.push(Attr { name, kind, domain, bytes: &bytes[..want], single: false }),
                            None if want == 0 => {}
                            None => out.problems.push(format!("layer '{name}' (type {t}) data is missing or short")),
                        }
                    }
                    None if !name.starts_with('.') && !name.is_empty() => out.skipped.push(format!("{name} (layer type {t})")),
                    None => {}
                },
            }
        }
    }
    if dvert_ptr == 0 {
        dvert_ptr = me.ptr("dvert");
    }
    let find = |name: &str, kind: Kind, domain: Domain| attrs.iter().find(|a| a.name == name && a.kind == kind && a.domain == domain);

    // Positions.
    if let Some(a) = find("position", Kind::Float3, Domain::Point) {
        out.positions = (0..nv).map(|i| a.elem(i).map_or([0.0; 3], |x| f32s::<3>(e, x).map(f64::from))).collect();
    } else if legacy_vert != 0 {
        let all = b.array(legacy_vert, "MVert", nv);
        if all.len() < nv {
            out.problems.push("vertex array is short".into());
        }
        out.positions = all.iter().map(|m| m.fs::<3>("co").unwrap_or([0.0; 3])).collect();
    } else if nv > 0 {
        out.problems.push("no vertex positions".into());
    }
    let nv = out.positions.len();

    // Faces.
    let po = me.ptr("poly_offset_indices");
    if po != 0 {
        if let Some(d) = b.bytes_at(po).filter(|d| d.len() >= (nf + 1) * 4) {
            out.face_offsets = (0..=nf).map(|i| e.u32(d, i * 4).unwrap_or(0) as usize).collect();
        } else {
            out.problems.push("face offsets are short".into());
        }
    } else if legacy_poly != 0 {
        let polys = b.array(legacy_poly, "MPoly", nf);
        let mut offs = Vec::with_capacity(nf + 1);
        let mut ok = true;
        for (k, m) in polys.iter().enumerate() {
            let start = m.i("loopstart").max(0) as usize;
            if k == 0 {
                offs.push(start);
            }
            if offs.last() != Some(&start) {
                ok = false;
            }
            offs.push(start + m.i("totloop").max(0) as usize);
        }
        if !ok {
            out.problems.push("faces are not stored in corner order".into());
        }
        out.mat_index = polys.iter().map(|m| m.i("mat_nr") as i32).collect();
        out.sharp_face = polys.iter().map(|m| m.i("flag") & 1 == 0).collect();
        out.face_offsets = offs;
    }
    if out.face_offsets.windows(2).any(|w| w[1] < w[0]) || out.face_offsets.last().is_some_and(|&l| l > nc) {
        out.problems.push("face offsets are out of order or past the corner count".into());
        out.face_offsets.clear();
    }

    // Corners.
    if let Some(a) = find(".corner_vert", Kind::Int32, Domain::Corner) {
        out.corner_verts = (0..nc).map(|i| a.elem(i).and_then(|x| e.u32(x, 0)).unwrap_or(u32::MAX)).collect();
    } else if legacy_loop != 0 {
        out.corner_verts = b.array(legacy_loop, "MLoop", nc).iter().map(|m| m.i("v") as u32).collect();
    }
    if out.corner_verts.iter().any(|&v| v as usize >= nv) {
        out.problems.push("a face corner references a vertex out of range".into());
        out.corner_verts.clear();
        out.face_offsets.clear();
    }

    // Face attributes.
    if let Some(a) = find("material_index", Kind::Int32, Domain::Face) {
        out.mat_index = (0..nf).map(|i| a.elem(i).and_then(|x| e.u32(x, 0)).unwrap_or(0) as i32).collect();
    }
    if let Some(a) = find("sharp_face", Kind::Bool, Domain::Face) {
        out.sharp_face = (0..nf).map(|i| a.elem(i).is_some_and(|x| x[0] != 0)).collect();
    }
    if let Some(a) = find("sharp_edge", Kind::Bool, Domain::Edge) {
        out.sharp_edges = (0..ne).any(|i| a.elem(i).is_some_and(|x| x[0] != 0));
    }

    // UV maps: legacy MLoopUV layers, then float2 corner attributes.
    for (name, p) in &legacy_uv {
        let uv = b.array(*p, "MLoopUV", nc).iter().map(|m| m.fs::<2>("uv").map_or([0.0; 2], |u| [u[0] as f32, u[1] as f32])).collect::<Vec<_>>();
        if uv.len() == nc {
            out.uvs.push((name.clone(), uv));
        }
    }
    for a in attrs.iter().filter(|a| a.kind == Kind::Float2 && !a.name.starts_with('.')) {
        if out.uvs.iter().any(|(n, _)| *n == a.name) {
            continue;
        }
        if a.domain != Domain::Corner {
            out.skipped.push(format!("{} (2D vector on the {:?} domain)", a.name, a.domain));
            continue;
        }
        out.uvs.push((a.name.clone(), (0..nc).map(|i| a.elem(i).map_or([0.0; 2], |x| f32s::<2>(e, x))).collect()));
    }

    // Colour attributes, expanded to corners.
    for a in attrs.iter().filter(|a| matches!(a.kind, Kind::ByteColor | Kind::FloatColor) && !a.name.starts_with('.')) {
        let col = |i: usize| -> [f32; 4] {
            match a.elem(i) {
                Some(x) if a.kind == Kind::ByteColor => byte_color(x),
                Some(x) => f32s::<4>(e, x),
                None => [1.0; 4],
            }
        };
        let per_corner: Vec<[f32; 4]> = match a.domain {
            Domain::Corner => (0..nc).map(col).collect(),
            Domain::Point => out.corner_verts.iter().map(|&v| col(v as usize)).collect(),
            Domain::Face => {
                let mut v = vec![[1.0; 4]; nc];
                for (f, w) in out.face_offsets.windows(2).enumerate() {
                    for c in &mut v[w[0]..w[1]] {
                        *c = col(f);
                    }
                }
                v
            }
            Domain::Edge => {
                out.skipped.push(format!("{} (colour on the edge domain)", a.name));
                continue;
            }
        };
        out.colors.push((a.name.clone(), per_corner));
    }
    // The render colour attribute first (`Mesh.default_color_attribute`,
    // 3.2+; else the active one), as Blender's exporters treat set 0.
    for f in ["default_color_attribute", "active_color_attribute"] {
        let Some(n) = me.has(f).then(|| b.cstr(me.ptr(f))).flatten().filter(|n| !n.is_empty()) else { continue };
        if let Some(k) = out.colors.iter().position(|(c, _)| *c == n) {
            let c = out.colors.remove(k);
            out.colors.insert(0, c);
            break;
        }
    }

    // Normals.
    if let Some(a) = find("custom_normal", Kind::Float3, Domain::Corner) {
        out.normals = Some((0..nc).map(|i| a.elem(i).map_or([0.0, 0.0, 1.0], |x| f32s::<3>(e, x))).collect());
    } else if attrs.iter().any(|a| a.kind == Kind::Short2 && (a.name.is_empty() || a.name == "custom_normal")) {
        out.encoded_normals = true;
    }

    // Other named attributes are not mapped.
    for a in &attrs {
        let known = matches!(a.name.as_str(), "position" | "material_index" | "sharp_face" | "sharp_edge" | "custom_normal" | "UVMap")
            || a.name.starts_with('.')
            || a.name.is_empty()
            || matches!(a.kind, Kind::Float2 | Kind::ByteColor | Kind::FloatColor);
        if !known {
            out.skipped.push(format!("{} ({:?} on the {:?} domain)", a.name, a.kind, a.domain).to_lowercase());
        }
    }

    // Vertex weights.
    if dvert_ptr != 0 {
        let dv = b.array(dvert_ptr, "MDeformVert", nv);
        if dv.len() == nv {
            out.dverts = dv
                .iter()
                .map(|d| {
                    let n = (d.i("totweight").max(0) as usize).min(1024);
                    b.array(d.ptr("dw"), "MDeformWeight", n).iter().map(|w| (w.i("def_nr") as i32, w.f("weight") as f32)).collect()
                })
                .collect();
        } else {
            out.problems.push("vertex weight array is short".into());
        }
    }
    out
}

/// Shape keys of `me` (a `Mesh`): (name, absolute positions, relative key
/// index, current value, vertex group, slider range) in list order, plus
/// the reference key index and whether keys are relative.
pub struct Keys {
    pub blocks: Vec<KeyBlock>,
    pub reference: usize,
    pub relative: bool,
}

pub struct KeyBlock {
    pub name: String,
    pub positions: Vec<[f64; 3]>,
    pub relative_to: usize,
    pub value: f32,
    pub vgroup: String,
    pub muted: bool,
}

pub fn keys(b: &Blend, key: &S, nv: usize) -> Keys {
    let list = key.list("block", "KeyBlock");
    let refp = key.ptr("refkey");
    let reference = list.iter().position(|k| b.block_of(refp).is_some_and(|(bl, off)| bl.at + off == k.at)).unwrap_or(0);
    let blocks = list
        .iter()
        .map(|k| {
            let n = (k.i("totelem").max(0) as usize).min(nv);
            let positions = match b.bytes_at(k.ptr("data")) {
                Some(d) if d.len() >= n * 12 && n == nv => (0..n).map(|i| f32s::<3>(b.e, &d[i * 12..]).map(f64::from)).collect(),
                _ => Vec::new(),
            };
            KeyBlock {
                name: k.str("name"),
                positions,
                relative_to: k.i("relative").max(0) as usize,
                value: k.f("curval") as f32,
                vgroup: k.str("vgroup"),
                // KEYBLOCK_MUTE is bit 0 of KeyBlock.flag (shape_key.mute).
                muted: k.i("flag") & 1 != 0,
            }
        })
        .collect();
    // Key.type: 1 = relative (observed on every relative-key file).
    Keys { blocks, reference, relative: key.i("type") == 1 }
}
