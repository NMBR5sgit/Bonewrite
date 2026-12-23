//! PLY body: reads every element (mapped ones into typed arrays, the rest
//! skipped and counted) from ASCII or binary data. Declared counts are
//! checked against the bytes that remain before any allocation, so a hostile
//! header cannot make the reader allocate or loop beyond the file size.

use crate::header::{Element, Encoding, Header, Kind, PlyError, R, Ty, snippet};
use bw_plugin_abi::*;

/// Something present in the file that was not imported.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Dropped {
    pub code: &'static str,
    pub severity: u32,
    pub what: String,
    pub count: u64,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Stats {
    pub faces: u64,
    /// Faces with more than three corners (fan-triangulated).
    pub polygons: u64,
    /// Triangles produced from those polygons.
    pub fan_triangles: u64,
    /// Faces with fewer than three corners (dropped).
    pub short_faces: u64,
    /// Triangles that repeat a vertex index (kept).
    pub repeated_index: u64,
    /// Float colour channel values clamped into 0..1.
    pub clamped_colors: u64,
    /// Bytes left after the last element.
    pub trailing: usize,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Parsed {
    pub positions: Vec<[f32; 3]>,
    pub normals: Option<Vec<[f32; 3]>>,
    /// (data, names of the two source properties)
    pub uvs: Option<(Vec<[f32; 2]>, String)>,
    pub colors: Option<Vec<[f32; 4]>>,
    pub has_alpha: bool,
    pub indices: Vec<u32>,
    pub dropped: Vec<Dropped>,
    pub stats: Stats,
    pub face_property: Option<String>,
}

// ------------------------------------------------------------------ source

struct Src<'a> {
    d: &'a [u8],
    pos: usize,
    enc: Encoding,
}

fn eof() -> PlyError {
    PlyError::new("PLY_TRUNCATED", "unexpected end of data")
}

impl Src<'_> {
    fn remaining(&self) -> usize {
        self.d.len() - self.pos
    }

    fn take<const N: usize>(&mut self) -> R<[u8; N]> {
        let end = self.pos.checked_add(N).filter(|&e| e <= self.d.len()).ok_or_else(eof)?;
        let mut a = [0u8; N];
        a.copy_from_slice(&self.d[self.pos..end]);
        self.pos = end;
        Ok(a)
    }

    fn token(&mut self) -> R<&[u8]> {
        while self.d.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
        let start = self.pos;
        while self.d.get(self.pos).is_some_and(|b| !b.is_ascii_whitespace()) {
            self.pos += 1;
        }
        if start == self.pos { Err(eof()) } else { Ok(&self.d[start..self.pos]) }
    }

    /// One scalar as f64 (every PLY integer type is exactly representable).
    fn scalar(&mut self, ty: Ty) -> R<f64> {
        if self.enc == Encoding::Ascii {
            let tok = self.token()?;
            let text = std::str::from_utf8(tok).map_err(|_| PlyError::new("PLY_BAD_VALUE", "non-text value in an ascii body"))?;
            let bad = || PlyError::new("PLY_BAD_VALUE", format!("'{}' is not a valid {} value", snippet(text), ty.name()));
            if ty.is_float() {
                return text.parse::<f64>().map_err(|_| bad());
            }
            let v: i64 = text.parse().map_err(|_| bad())?;
            let (lo, hi) = ty.int_range();
            if v < lo || v > hi {
                return Err(PlyError::new("PLY_BAD_VALUE", format!("{v} is out of range for {}", ty.name())));
            }
            return Ok(v as f64);
        }
        let le = self.enc == Encoding::Little;
        macro_rules! num {
            ($t:ty, $n:literal) => {{
                let b = self.take::<$n>()?;
                (if le { <$t>::from_le_bytes(b) } else { <$t>::from_be_bytes(b) }) as f64
            }};
        }
        Ok(match ty {
            Ty::I8 => num!(i8, 1),
            Ty::U8 => num!(u8, 1),
            Ty::I16 => num!(i16, 2),
            Ty::U16 => num!(u16, 2),
            Ty::I32 => num!(i32, 4),
            Ty::U32 => num!(u32, 4),
            Ty::F32 => num!(f32, 4),
            Ty::F64 => num!(f64, 8),
        })
    }

    /// A list length, checked against the data left (each item needs at
    /// least one byte), so it can never drive an oversized loop.
    fn list_len(&mut self, count: Ty, item: Ty) -> R<usize> {
        let n = self.scalar(count)?;
        if n < 0.0 {
            return Err(PlyError::new("PLY_BAD_VALUE", format!("negative list length {n}")));
        }
        let n = n as u64;
        let item_min = if self.enc == Encoding::Ascii { 1 } else { item.size() as u64 };
        if n.checked_mul(item_min).is_none_or(|b| b > self.remaining() as u64) {
            return Err(PlyError::new("PLY_TRUNCATED", format!("list of {n} item(s) is longer than the {} byte(s) left", self.remaining())));
        }
        Ok(n as usize)
    }

    fn skip(&mut self, kind: Kind) -> R<()> {
        match kind {
            Kind::Scalar(t) => self.scalar(t).map(|_| ()),
            Kind::List { count, item } => {
                let n = self.list_len(count, item)?;
                if self.enc != Encoding::Ascii {
                    let bytes = (n as u64).checked_mul(item.size() as u64).filter(|&b| b <= self.remaining() as u64).ok_or_else(eof)?;
                    self.pos += bytes as usize;
                    return Ok(());
                }
                for _ in 0..n {
                    self.scalar(item)?;
                }
                Ok(())
            }
        }
    }
}

// ------------------------------------------------------------------ planning

#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Skip,
    Pos(usize),
    Nor(usize),
    Col(usize),
    Uv(usize),
}

struct VertexPlan {
    roles: Vec<Role>,
    has_normals: bool,
    has_colors: bool,
    has_alpha: bool,
    uv_names: Option<String>,
}

fn find(el: &Element, name: &str) -> Option<usize> {
    el.props.iter().position(|p| p.name == name && matches!(p.kind, Kind::Scalar(_)))
}

fn color_type_ok(t: Ty) -> bool {
    matches!(t, Ty::U8 | Ty::U16 | Ty::U32 | Ty::F32 | Ty::F64)
}

fn plan_vertex(el: &Element, dropped: &mut Vec<Dropped>) -> R<VertexPlan> {
    let mut roles = vec![Role::Skip; el.props.len()];
    let mut pos = [None; 3];
    for (i, n) in ["x", "y", "z"].into_iter().enumerate() {
        pos[i] = find(el, n);
    }
    let missing: Vec<&str> = ["x", "y", "z"].into_iter().zip(pos).filter(|(_, p)| p.is_none()).map(|(n, _)| n).collect();
    if !missing.is_empty() {
        return Err(PlyError::new("PLY_MISSING_POSITION", format!("element 'vertex' lacks scalar position propert{} {}", if missing.len() == 1 { "y" } else { "ies" }, missing.join(", "))));
    }
    for (i, p) in pos.into_iter().enumerate() {
        roles[p.unwrap_or(0)] = Role::Pos(i);
    }
    let mut note = |what: String, reason: &str| {
        dropped.push(Dropped { code: "PLY_PROPERTY_DROPPED", severity: RIG_SEV_LOW, what: format!("{what} ({reason})"), count: el.count });
    };

    // Normals: all three, or none.
    let nor = ["nx", "ny", "nz"].map(|n| find(el, n));
    let has_normals = nor.iter().all(Option::is_some);
    if has_normals {
        for (i, p) in nor.into_iter().enumerate() {
            roles[p.unwrap_or(0)] = Role::Nor(i);
        }
    } else {
        for (n, p) in ["nx", "ny", "nz"].into_iter().zip(nor) {
            if p.is_some() {
                note(format!("vertex property '{n}'"), "incomplete normal triple");
            }
        }
    }

    // Colours: red/green/blue required together; alpha optional.
    let rgb = ["red", "green", "blue"].map(|n| find(el, n));
    let alpha = find(el, "alpha");
    let type_of = |i: usize| match el.props[i].kind {
        Kind::Scalar(t) => t,
        Kind::List { .. } => Ty::F32,
    };
    let rgb_ok = rgb.iter().all(|p| p.is_some_and(|i| color_type_ok(type_of(i))));
    let has_colors = rgb_ok;
    let mut has_alpha = false;
    if rgb_ok {
        for (i, p) in rgb.into_iter().enumerate() {
            roles[p.unwrap_or(0)] = Role::Col(i);
        }
        if let Some(a) = alpha {
            if color_type_ok(type_of(a)) {
                roles[a] = Role::Col(3);
                has_alpha = true;
            } else {
                note("vertex property 'alpha'".into(), "signed integer colour type");
            }
        }
    } else {
        for (n, p) in ["red", "green", "blue", "alpha"].into_iter().zip(rgb.into_iter().chain([alpha])) {
            if let Some(i) = p {
                let why = if color_type_ok(type_of(i)) { "incomplete colour triple" } else { "signed integer colour type" };
                note(format!("vertex property '{n}'"), why);
            }
        }
    }

    // UVs: the first complete pair in priority order; other pairs are dropped.
    let pairs = [("s", "t"), ("u", "v"), ("texture_u", "texture_v"), ("texture_s", "texture_t")];
    let mut uv_names = None;
    for (a, b) in pairs {
        match (find(el, a), find(el, b)) {
            (Some(ia), Some(ib)) if uv_names.is_none() => {
                roles[ia] = Role::Uv(0);
                roles[ib] = Role::Uv(1);
                uv_names = Some(format!("{a}/{b}"));
            }
            (ia, ib) => {
                for (n, p) in [(a, ia), (b, ib)] {
                    if p.is_some() {
                        let why = if ia.is_some() && ib.is_some() { "extra texture coordinate set" } else { "incomplete texture coordinate pair" };
                        note(format!("vertex property '{n}'"), why);
                    }
                }
            }
        }
    }

    // Everything else.
    for (i, p) in el.props.iter().enumerate() {
        if roles[i] == Role::Skip && !dropped.iter().any(|d| d.what.starts_with(&format!("vertex property '{}'", p.name))) {
            dropped.push(Dropped {
                code: "PLY_PROPERTY_DROPPED",
                severity: RIG_SEV_LOW,
                what: format!("vertex property '{}' ({})", p.name, p.kind.describe()),
                count: el.count,
            });
        }
    }
    Ok(VertexPlan { roles, has_normals, has_colors, has_alpha, uv_names })
}

fn normalise_color(t: Ty, v: f64, clamped: &mut u64) -> R<f32> {
    if !v.is_finite() {
        return Err(PlyError::new("PLY_BAD_VALUE", "non-finite colour value"));
    }
    let n = match t {
        Ty::U8 => v / 255.0,
        Ty::U16 => v / 65535.0,
        Ty::U32 => v / 4_294_967_295.0,
        _ => {
            if !(0.0..=1.0).contains(&v) {
                *clamped += 1;
            }
            v.clamp(0.0, 1.0)
        }
    };
    Ok(n as f32)
}

fn finite32(v: f64, what: &str) -> R<f32> {
    let f = v as f32;
    if f.is_finite() { Ok(f) } else { Err(PlyError::new("PLY_BAD_VALUE", format!("non-finite or out-of-range {what} value {v}"))) }
}

// ------------------------------------------------------------------ reading

/// Check a declared count against the bytes left before touching it.
fn check_count(el: &Element, enc: Encoding, src: &Src<'_>) -> R<()> {
    let min = el.min_row_bytes(enc);
    if el.props.is_empty() || min == 0 {
        return Ok(());
    }
    if el.count.checked_mul(min).is_none_or(|b| b > src.remaining() as u64) {
        return Err(PlyError::new(
            "PLY_TRUNCATED",
            format!("element '{}' declares {} row(s) of at least {min} byte(s) but only {} byte(s) remain", el.name, el.count, src.remaining()),
        ));
    }
    Ok(())
}

fn read_vertices(el: &Element, plan: &VertexPlan, src: &mut Src<'_>, out: &mut Parsed) -> R<()> {
    if el.count > u64::from(u32::MAX) {
        return Err(PlyError::new("PLY_TOO_MANY_VERTICES", format!("{} vertices exceed the 32-bit index range", el.count)));
    }
    let n = el.count as usize; // bounded by check_count
    let mut positions = Vec::with_capacity(n);
    let mut normals = plan.has_normals.then(|| Vec::with_capacity(n));
    let mut colors = plan.has_colors.then(|| Vec::with_capacity(n));
    let mut uvs = plan.uv_names.is_some().then(|| Vec::with_capacity(n));
    for row in 0..el.count {
        let (mut p, mut nv, mut c, mut t) = ([0f32; 3], [0f32; 3], [1f32; 4], [0f32; 2]);
        for (prop, role) in el.props.iter().zip(&plan.roles) {
            let at = |e: PlyError| e.at(&el.name, row);
            match prop.kind {
                Kind::Scalar(ty) => {
                    let v = src.scalar(ty).map_err(at)?;
                    match *role {
                        Role::Skip => {}
                        Role::Pos(i) => p[i] = finite32(v, "position").map_err(at)?,
                        Role::Nor(i) => nv[i] = finite32(v, "normal").map_err(at)?,
                        Role::Col(i) => c[i] = normalise_color(ty, v, &mut out.stats.clamped_colors).map_err(at)?,
                        Role::Uv(i) => t[i] = finite32(v, "texture coordinate").map_err(at)?,
                    }
                }
                list @ Kind::List { .. } => src.skip(list).map_err(at)?,
            }
        }
        positions.push(p);
        if let Some(v) = normals.as_mut() {
            v.push(nv);
        }
        if let Some(v) = colors.as_mut() {
            v.push(c);
        }
        if let Some(v) = uvs.as_mut() {
            v.push(t);
        }
    }
    out.positions = positions;
    out.normals = normals;
    out.colors = colors;
    out.has_alpha = plan.has_alpha;
    out.uvs = uvs.zip(plan.uv_names.clone());
    Ok(())
}

fn read_faces(el: &Element, src: &mut Src<'_>, vertex_count: Option<u64>, out: &mut Parsed, max_index: &mut Option<u64>) -> R<()> {
    // Prefer `vertex_indices`; accept `vertex_index`.
    let pick = ["vertex_indices", "vertex_index"].into_iter().find_map(|n| {
        el.props.iter().position(|p| p.name == n && matches!(p.kind, Kind::List { item, .. } if !item.is_float()))
    });
    for (i, p) in el.props.iter().enumerate() {
        if Some(i) != pick {
            out.dropped.push(Dropped {
                code: "PLY_PROPERTY_DROPPED",
                severity: RIG_SEV_LOW,
                what: format!("face property '{}' ({})", p.name, p.kind.describe()),
                count: el.count,
            });
        }
    }
    let Some(pick) = pick else {
        // No usable index list: skip the rows, import no triangles.
        skip_element(el, src)?;
        if el.count > 0 {
            out.dropped.push(Dropped { code: "PLY_FACES_UNUSABLE", severity: RIG_SEV_HIGH, what: "face element without an integer 'vertex_indices' list".into(), count: el.count });
        }
        return Ok(());
    };
    out.face_property = Some(el.props[pick].name.clone());
    let mut poly: Vec<u32> = Vec::new();
    for row in 0..el.count {
        poly.clear();
        for (i, p) in el.props.iter().enumerate() {
            let at = |e: PlyError| e.at(&el.name, row);
            if i != pick {
                src.skip(p.kind).map_err(at)?;
                continue;
            }
            let Kind::List { count, item } = p.kind else { continue };
            let k = src.list_len(count, item).map_err(at)?;
            for _ in 0..k {
                let v = src.scalar(item).map_err(at)?;
                if v < 0.0 || v > f64::from(u32::MAX) {
                    return Err(PlyError::new("PLY_BAD_INDEX", format!("vertex index {v} is outside the 32-bit range")).at(&el.name, row));
                }
                let ix = v as u32;
                if vertex_count.is_some_and(|n| u64::from(ix) >= n) {
                    return Err(PlyError::new("PLY_BAD_INDEX", format!("vertex index {ix} is not below the vertex count {}", vertex_count.unwrap_or(0))).at(&el.name, row));
                }
                *max_index = Some(max_index.map_or(u64::from(ix), |m| m.max(u64::from(ix))));
                poly.push(ix);
            }
        }
        out.stats.faces += 1;
        match poly.len() {
            0..=2 => out.stats.short_faces += 1,
            k => {
                if k > 3 {
                    out.stats.polygons += 1;
                    out.stats.fan_triangles += (k - 2) as u64;
                }
                for i in 1..k - 1 {
                    let tri = [poly[0], poly[i], poly[i + 1]];
                    if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
                        out.stats.repeated_index += 1;
                    }
                    out.indices.extend_from_slice(&tri);
                }
                if out.indices.len() > u32::MAX as usize {
                    return Err(PlyError::new("PLY_TOO_MANY_INDICES", "more triangle corners than a 32-bit index count can hold").at(&el.name, row));
                }
            }
        }
    }
    Ok(())
}

fn skip_element(el: &Element, src: &mut Src<'_>) -> R<()> {
    if !el.props.is_empty() {
        for row in 0..el.count {
            for p in &el.props {
                src.skip(p.kind).map_err(|e| e.at(&el.name, row))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn parse(data: &[u8], h: &Header) -> R<Parsed> {
    let mut src = Src { d: data, pos: h.body_start, enc: h.encoding };
    let mut out = Parsed::default();
    let (mut seen_vertex, mut seen_face) = (false, false);
    let mut vertex_count: Option<u64> = None;
    let mut max_index: Option<u64> = None;
    for el in &h.elements {
        check_count(el, h.encoding, &src)?;
        match el.name.as_str() {
            "vertex" if !seen_vertex => {
                seen_vertex = true;
                let plan = plan_vertex(el, &mut out.dropped)?;
                read_vertices(el, &plan, &mut src, &mut out)?;
                vertex_count = Some(el.count);
            }
            "face" if !seen_face => {
                seen_face = true;
                read_faces(el, &mut src, vertex_count, &mut out, &mut max_index)?;
            }
            _ => {
                skip_element(el, &mut src)?;
                let props: Vec<String> = el.props.iter().map(|p| format!("{}:{}", p.name, p.kind.describe())).collect();
                let dup = if el.name == "vertex" || el.name == "face" { "duplicate " } else { "" };
                out.dropped.push(Dropped {
                    code: "PLY_ELEMENT_DROPPED",
                    severity: RIG_SEV_MEDIUM,
                    what: format!("{dup}element '{}' (properties: {})", el.name, if props.is_empty() { "none".to_string() } else { props.join(", ") }),
                    count: el.count,
                });
            }
        }
    }
    if !seen_vertex {
        return Err(PlyError::new("PLY_NO_VERTEX_ELEMENT", "the file has no 'vertex' element"));
    }
    if let (Some(m), Some(n)) = (max_index, vertex_count)
        && m >= n
    {
        return Err(PlyError::new("PLY_BAD_INDEX", format!("vertex index {m} is not below the vertex count {n}")));
    }
    let rest = &data[src.pos..];
    out.stats.trailing = if h.encoding == Encoding::Ascii { rest.trim_ascii().len() } else { rest.len() };
    Ok(out)
}
