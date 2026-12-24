//! `<geometry><mesh>` → split, triangulated vertex data (still in the
//! file's space; the importer applies the bind shape and unit/axis change).

use crate::doc::{Doc, Input, Source, attr_usize, inputs, uints};
use crate::tally::Tally;
use bw_plugin_abi::*;
use std::collections::HashMap;

/// UV and colour sets the IR carries.
pub(crate) const MAX_SETS: usize = 8;
/// Key slots: position, normal, 8 UV sets, 8 colour sets.
const KEY_SLOTS: usize = 2 + 2 * MAX_SETS;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Prim {
    pub start: u32,
    pub count: u32,
    /// The primitive's `material` symbol (bound per instance).
    pub material: Option<String>,
    /// COLLADA `set` number of each TEXCOORD input, in IR UV set order: the
    /// IR set index of COLLADA set `s` is its position in this list.
    pub uv_sets: Vec<u32>,
}

/// Split, triangulated mesh data.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Built {
    pub positions: Vec<[f64; 3]>,
    pub normals: Option<Vec<[f64; 3]>>,
    pub uvs: Vec<Vec<[f64; 2]>>,
    pub colors: Vec<Vec<[f64; 4]>>,
    /// POSITION source index of every output vertex (skin weights and morph
    /// targets are indexed by it).
    pub pos_index: Vec<u32>,
    /// The POSITION source, all entries.
    pub src_positions: Vec<[f64; 3]>,
    pub indices: Vec<u32>,
    pub prims: Vec<Prim>,
}

#[derive(Default)]
struct Sources {
    list: Vec<Source>,
    by_elem: HashMap<usize, usize>,
}

impl Sources {
    fn get(&mut self, doc: &Doc, url: &str) -> Result<usize, String> {
        let e = doc.url(url).map_err(|_| {
            format!("input source '{url}' does not name an element of this document")
        })?;
        if let Some(&k) = self.by_elem.get(&e) {
            return Ok(k);
        }
        if doc.dom.name(e) != "source" {
            return Err(format!(
                "input source '{url}' is a <{}>, not a <source>",
                doc.dom.name(e)
            ));
        }
        let s = Source::load(doc, e)?;
        self.list.push(s);
        self.by_elem.insert(e, self.list.len() - 1);
        Ok(self.list.len() - 1)
    }
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    src: usize,
    offset: usize,
}

enum Face {
    /// `n` corners from corner `start`, fan-triangulated.
    Poly(usize, usize),
    /// Triangle strip of `n` corners from corner `start`.
    Strip(usize, usize),
}

fn need_floats(s: &Source, min: usize, what: &str) -> Result<(), String> {
    if !s.is_float() || s.comps() < min {
        return Err(format!(
            "{what} source '{}' needs at least {min} float component(s)",
            s.id
        ));
    }
    Ok(())
}

/// Build the `<mesh>` of `geom`; `Ok(None)` for other geometry kinds
/// (reported Dropped).
pub(crate) fn build(doc: &Doc, geom: usize, t: &mut Tally) -> Result<Option<Built>, String> {
    let d = &doc.dom;
    let gname = doc.label(geom, || "geometry".into());
    let Some(mesh) = d.child(geom, "mesh") else {
        let kind = d
            .children(geom)
            .map(|c| d.name(c))
            .find(|n| *n != "asset" && *n != "extra")
            .unwrap_or("empty");
        t.name(
            "DAE_GEOMETRY_KIND_DROPPED",
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "geometry that is not a <mesh> (convex_mesh, spline, brep) dropped",
            &format!("{gname} ({kind})"),
        );
        return Ok(None);
    };
    let mut src = Sources::default();
    let verts = d
        .child(mesh, "vertices")
        .ok_or_else(|| format!("geometry '{gname}': <mesh> has no <vertices>"))?;
    let vin = inputs(d, verts)?;
    let pos_in = vin
        .iter()
        .find(|i| i.semantic == "POSITION")
        .ok_or_else(|| format!("geometry '{gname}': <vertices> has no POSITION input"))?;
    let pos_src = src.get(doc, &pos_in.source)?;
    need_floats(&src.list[pos_src], 3, "POSITION")?;
    let ps = &src.list[pos_src];
    let src_positions: Vec<[f64; 3]> = (0..ps.count)
        .map(|i| [ps.float(i, 0), ps.float(i, 1), ps.float(i, 2)])
        .collect();

    let mut b = Built {
        positions: Vec::new(),
        normals: None,
        uvs: Vec::new(),
        colors: Vec::new(),
        pos_index: Vec::new(),
        src_positions,
        indices: Vec::new(),
        prims: Vec::new(),
    };
    let mut normals: Vec<Option<[f64; 3]>> = Vec::new();
    let mut uvs: Vec<Vec<Option<[f64; 2]>>> = vec![Vec::new(); MAX_SETS];
    let mut colors: Vec<Vec<Option<[f64; 4]>>> = vec![Vec::new(); MAX_SETS];
    let mut seen: HashMap<[u64; KEY_SLOTS], u32> = HashMap::new();
    let mut counts = Counts::default();

    for p in d.children(mesh) {
        let kind = d.name(p);
        match kind {
            "triangles" | "polylist" | "polygons" | "trifans" | "tristrips" => {}
            "lines" | "linestrips" => {
                t.name(
                    "DAE_LINES_DROPPED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "line primitives dropped (IR meshes are triangle lists)",
                    &gname,
                );
                continue;
            }
            "source" | "vertices" | "extra" => continue,
            other => {
                t.name(
                    "DAE_MESH_ELEMENT_DROPPED",
                    RIG_CAT_DROPPED,
                    RIG_SEV_LOW,
                    "unknown <mesh> child element dropped",
                    other,
                );
                continue;
            }
        }
        let ins = inputs(d, p)?;
        let stride = ins.iter().map(|i| i.offset).max().map_or(0, |m| m + 1);
        if stride == 0 {
            return Err(format!("geometry '{gname}': <{kind}> has no inputs"));
        }
        // Resolve inputs into slots; VERTEX expands to the <vertices> inputs.
        let mut pos: Option<Slot> = None;
        let mut normal: Option<Slot> = None;
        let mut uv: Vec<(u32, usize, Slot)> = Vec::new();
        let mut col: Vec<(u32, usize, Slot)> = Vec::new();
        let mut expanded: Vec<(usize, Input)> = Vec::new();
        for (k, i) in ins.iter().enumerate() {
            if i.semantic == "VERTEX" {
                if doc.url(&i.source).ok() != Some(verts) {
                    return Err(format!(
                        "geometry '{gname}': VERTEX input '{}' does not name this mesh's <vertices>",
                        i.source
                    ));
                }
                for (j, v) in vin.iter().enumerate() {
                    expanded.push((
                        k * 64 + j,
                        Input {
                            offset: i.offset,
                            ..v.clone()
                        },
                    ));
                }
            } else {
                expanded.push((k * 64, i.clone()));
            }
        }
        for (order, i) in &expanded {
            match i.semantic.as_str() {
                "POSITION" if pos.is_none() => pos = Some(Slot { src: src.get(doc, &i.source)?, offset: i.offset }),
                "NORMAL" if normal.is_none() => {
                    let s = src.get(doc, &i.source)?;
                    need_floats(&src.list[s], 3, "NORMAL")?;
                    normal = Some(Slot { src: s, offset: i.offset });
                }
                "TEXCOORD" => {
                    let s = src.get(doc, &i.source)?;
                    need_floats(&src.list[s], 2, "TEXCOORD")?;
                    if src.list[s].comps() > 2 {
                        t.name("DAE_TEXCOORD_P_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "third (P/W) texture coordinate component dropped (IR UVs are 2D)", &src.list[s].id);
                    }
                    uv.push((i.set.unwrap_or(0), *order, Slot { src: s, offset: i.offset }));
                }
                "COLOR" => {
                    let s = src.get(doc, &i.source)?;
                    need_floats(&src.list[s], 3, "COLOR")?;
                    col.push((i.set.unwrap_or(0), *order, Slot { src: s, offset: i.offset }));
                }
                other => t.name("DAE_INPUT_DROPPED", RIG_CAT_DROPPED, RIG_SEV_LOW, "vertex input semantic not carried by the IR dropped (extra POSITION/NORMAL sets, tangents, binormals, ...)", other),
            }
        }
        let Some(pos) = pos else {
            return Err(format!(
                "geometry '{gname}': <{kind}> has no VERTEX/POSITION input"
            ));
        };
        if pos.src != pos_src {
            return Err(format!(
                "geometry '{gname}': <{kind}> positions do not come from the mesh's <vertices>"
            ));
        }
        uv.sort_by_key(|x| (x.0, x.1));
        col.sort_by_key(|x| (x.0, x.1));
        if uv.len() > MAX_SETS {
            t.add(
                "DAE_UV_SETS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "TEXCOORD sets beyond the 8 the IR carries dropped",
                uv.len() - MAX_SETS,
            );
            uv.truncate(MAX_SETS);
        }
        if col.len() > MAX_SETS {
            t.add(
                "DAE_COLOR_SETS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "COLOR sets beyond the 8 the IR carries dropped",
                col.len() - MAX_SETS,
            );
            col.truncate(MAX_SETS);
        }

        // Index streams → faces over corners.
        let (idx, faces) = faces(doc, p, kind, stride, &gname, t)?;
        let corners = idx.len() / stride;
        let declared = attr_usize(d, p, "count")?;

        // One output vertex per distinct index tuple.
        let mut corner_vertex: Vec<u32> = Vec::with_capacity(corners);
        for c in 0..corners {
            let at = |s: Slot, what: &str| -> Result<usize, String> {
                let v = idx[c * stride + s.offset] as usize;
                if v >= src.list[s.src].count {
                    return Err(format!(
                        "geometry '{gname}': {what} index {v} >= source '{}' count {}",
                        src.list[s.src].id, src.list[s.src].count
                    ));
                }
                Ok(v)
            };
            let mut key = [0u64; KEY_SLOTS];
            let pi = at(pos, "POSITION")?;
            key[0] = ((pos.src as u64 + 1) << 32) | pi as u64;
            let ni = match normal {
                Some(s) => {
                    let v = at(s, "NORMAL")?;
                    key[1] = ((s.src as u64 + 1) << 32) | v as u64;
                    Some((s, v))
                }
                None => None,
            };
            let mut uvi = [None; MAX_SETS];
            for (k, (_, _, s)) in uv.iter().enumerate() {
                let v = at(*s, "TEXCOORD")?;
                key[2 + k] = ((s.src as u64 + 1) << 32) | v as u64;
                uvi[k] = Some((*s, v));
            }
            let mut ci = [None; MAX_SETS];
            for (k, (_, _, s)) in col.iter().enumerate() {
                let v = at(*s, "COLOR")?;
                key[2 + MAX_SETS + k] = ((s.src as u64 + 1) << 32) | v as u64;
                ci[k] = Some((*s, v));
            }
            let next = b.positions.len();
            let vi = match seen.get(&key) {
                Some(&v) => v,
                None => {
                    let v = u32::try_from(next).map_err(|_| {
                        format!("geometry '{gname}': more than {} vertices", u32::MAX)
                    })?;
                    seen.insert(key, v);
                    b.positions.push(b.src_positions[pi]);
                    b.pos_index.push(pi as u32);
                    normals.push(ni.map(|(s, v)| {
                        let sr = &src.list[s.src];
                        [sr.float(v, 0), sr.float(v, 1), sr.float(v, 2)]
                    }));
                    for k in 0..MAX_SETS {
                        uvs[k].push(uvi[k].map(|(s, v)| {
                            let sr = &src.list[s.src];
                            [sr.float(v, 0), sr.float(v, 1)]
                        }));
                        colors[k].push(ci[k].map(|(s, v)| {
                            let sr = &src.list[s.src];
                            let a = if sr.comps() > 3 { sr.float(v, 3) } else { 1.0 };
                            [sr.float(v, 0), sr.float(v, 1), sr.float(v, 2), a]
                        }));
                    }
                    v
                }
            };
            corner_vertex.push(vi);
        }

        // Triangulate.
        let start = b.indices.len();
        let mut produced = 0usize;
        for f in &faces {
            match *f {
                Face::Poly(s, n) => {
                    produced += 1;
                    if n < 3 {
                        counts.degenerate += 1;
                        continue;
                    }
                    let cv = &corner_vertex[s..s + n];
                    if n > 3 {
                        counts.triangulated += 1;
                        if !convex(&b.positions, cv) {
                            counts.concave += 1;
                        }
                    }
                    for k in 1..n - 1 {
                        b.indices.extend_from_slice(&[cv[0], cv[k], cv[k + 1]]);
                    }
                }
                Face::Strip(s, n) => {
                    let cv = &corner_vertex[s..s + n];
                    for k in 0..n.saturating_sub(2) {
                        let tri = if k % 2 == 0 {
                            [cv[k], cv[k + 1], cv[k + 2]]
                        } else {
                            [cv[k + 1], cv[k], cv[k + 2]]
                        };
                        if tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2] {
                            b.indices.extend_from_slice(&tri);
                        }
                    }
                    produced += 1;
                }
            }
        }
        if kind == "triangles" {
            produced = corners / 3;
        }
        if declared.is_some_and(|n| n != produced) {
            t.name(
                "DAE_PRIMITIVE_COUNT_MISMATCH",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "primitive 'count' attribute differs from its index data; the index data was used",
                &gname,
            );
        }
        let count = b.indices.len() - start;
        let (Ok(start), Ok(count)) = (u32::try_from(start), u32::try_from(count)) else {
            return Err(format!(
                "geometry '{gname}': more than {} indices",
                u32::MAX
            ));
        };
        b.prims.push(Prim {
            start,
            count,
            material: d.attr(p, "material").map(str::to_string),
            uv_sets: uv.iter().map(|x| x.0).collect(),
        });
    }
    t.add(
        "DAE_TRIANGULATED",
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "polygons with more than three corners fan-triangulated",
        counts.triangulated,
    );
    t.add("DAE_CONCAVE_FAN", RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "non-convex polygons fan-triangulated; the surface may fold where the fan leaves the outline", counts.concave);
    t.add(
        "DAE_DEGENERATE_POLYGONS",
        RIG_CAT_DROPPED,
        RIG_SEV_LOW,
        "polygons with fewer than three corners dropped",
        counts.degenerate,
    );

    // Attributes missing on some primitives are filled.
    let mut filled = false;
    if normals.iter().any(Option::is_some) {
        filled |= normals.iter().any(Option::is_none);
        let mut renorm = 0usize;
        b.normals = Some(
            normals
                .into_iter()
                .map(|n| {
                    let n = n.unwrap_or([0.0; 3]);
                    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                    if len > 1e-12 && (len - 1.0).abs() > 1e-4 {
                        renorm += 1;
                        [n[0] / len, n[1] / len, n[2] / len]
                    } else {
                        n
                    }
                })
                .collect(),
        );
        t.add(
            "DAE_NORMALS_NORMALIZED",
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "non-unit normals normalised",
            renorm,
        );
    }
    let uv_sets = (0..MAX_SETS)
        .rposition(|k| uvs[k].iter().any(Option::is_some))
        .map_or(0, |m| m + 1);
    for set in uvs.into_iter().take(uv_sets) {
        filled |= set.iter().any(Option::is_none);
        b.uvs
            .push(set.into_iter().map(|v| v.unwrap_or([0.0; 2])).collect());
    }
    let color_sets = (0..MAX_SETS)
        .rposition(|k| colors[k].iter().any(Option::is_some))
        .map_or(0, |m| m + 1);
    for set in colors.into_iter().take(color_sets) {
        filled |= set.iter().any(Option::is_none);
        b.colors
            .push(set.into_iter().map(|v| v.unwrap_or([1.0; 4])).collect());
    }
    if filled {
        t.name("DAE_ATTR_FILLED", RIG_CAT_WARNING, RIG_SEV_LOW, "attribute missing on some primitives of a mesh; filled with zeros (colours with white)", &gname);
    }
    Ok(Some(b))
}

#[derive(Default)]
struct Counts {
    triangulated: usize,
    concave: usize,
    degenerate: usize,
}

/// Flattened index stream and the faces over its corners.
fn faces(
    doc: &Doc,
    p: usize,
    kind: &str,
    stride: usize,
    gname: &str,
    t: &mut Tally,
) -> Result<(Vec<u32>, Vec<Face>), String> {
    let d = &doc.dom;
    let mut idx: Vec<u32> = Vec::new();
    let mut faces = Vec::new();
    let whole = |v: &[u32], what: &str| -> Result<usize, String> {
        if !v.len().is_multiple_of(stride) {
            return Err(format!(
                "geometry '{gname}': <{kind}> {what} has {} indices, not a multiple of {stride} inputs",
                v.len()
            ));
        }
        Ok(v.len() / stride)
    };
    match kind {
        "triangles" => {
            let v = d
                .child(p, "p")
                .map_or(Ok(Vec::new()), |e| uints(d.text(e)))?;
            let n = whole(&v, "<p>")?;
            if !n.is_multiple_of(3) {
                return Err(format!(
                    "geometry '{gname}': <triangles> has {n} corners, not a multiple of 3"
                ));
            }
            faces.extend((0..n / 3).map(|k| Face::Poly(k * 3, 3)));
            idx = v;
        }
        "polylist" => {
            let v = d
                .child(p, "p")
                .map_or(Ok(Vec::new()), |e| uints(d.text(e)))?;
            let vc = d
                .child(p, "vcount")
                .map_or(Ok(Vec::new()), |e| uints(d.text(e)))?;
            let n = whole(&v, "<p>")?;
            let mut at = 0usize;
            for &c in &vc {
                let c = c as usize;
                faces.push(Face::Poly(at, c));
                at = at.checked_add(c).filter(|&a| a <= n).ok_or_else(|| format!("geometry '{gname}': <polylist> <vcount> needs more corners than <p> holds ({n})"))?;
            }
            if at != n {
                return Err(format!(
                    "geometry '{gname}': <polylist> <vcount> sums to {at} corners but <p> holds {n}"
                ));
            }
            idx = v;
        }
        "polygons" | "trifans" | "tristrips" => {
            for c in d.children(p) {
                let (pe, holes) = match d.name(c) {
                    "p" => (c, 0usize),
                    "ph" if kind == "polygons" => match d.child(c, "p") {
                        Some(pe) => (pe, d.children_named(c, "h").count()),
                        None => continue,
                    },
                    _ => continue,
                };
                if holes > 0 {
                    t.add(
                        "DAE_POLYGON_HOLES_DROPPED",
                        RIG_CAT_APPROXIMATED,
                        RIG_SEV_MEDIUM,
                        "polygon holes (<ph><h>) dropped; the outer outline was triangulated",
                        holes,
                    );
                }
                let v = uints(d.text(pe))?;
                let n = whole(&v, "<p>")?;
                let s = idx.len() / stride;
                if idx
                    .len()
                    .checked_add(v.len())
                    .is_none_or(|l| l > crate::doc::MAX_ARRAY_VALUES)
                {
                    return Err(format!(
                        "geometry '{gname}': <{kind}> holds too many indices"
                    ));
                }
                idx.extend_from_slice(&v);
                faces.push(if kind == "tristrips" {
                    Face::Strip(s, n)
                } else {
                    Face::Poly(s, n)
                });
            }
            if kind != "polygons" {
                t.name(
                    "DAE_STRIPS_FANS_CONVERTED",
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "triangle fans/strips converted to a triangle list",
                    gname,
                );
            }
        }
        _ => {}
    }
    Ok((idx, faces))
}

/// Every fan triangle faces the polygon's Newell normal.
fn convex(pos: &[[f64; 3]], cv: &[u32]) -> bool {
    let p = |i: usize| pos[cv[i] as usize];
    let mut n = [0.0f64; 3];
    for i in 0..cv.len() {
        let (a, b) = (p(i), p((i + 1) % cv.len()));
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    let o = p(0);
    (1..cv.len() - 1).all(|k| {
        let (a, b) = (p(k), p(k + 1));
        let u = [a[0] - o[0], a[1] - o[1], a[2] - o[2]];
        let v = [b[0] - o[0], b[1] - o[1], b[2] - o[2]];
        let c = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        c[0] * n[0] + c[1] * n[1] + c[2] * n[2] >= 0.0
    })
}
