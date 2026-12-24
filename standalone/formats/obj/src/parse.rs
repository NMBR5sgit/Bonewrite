//! OBJ text → objects of welded corners and triangles (host-independent).
//!
//! Single pass, linear in the file size: vertex data is appended to global
//! arrays, each face is resolved, triangulated and welded into the current
//! object immediately. Nothing is preallocated from numbers in the file.

use crate::tally::Tally;
use crate::tri::{self, Method};
use bw_plugin_abi::*;
use std::collections::HashMap;

/// Missing uv / normal index.
pub(crate) const NONE: u32 = u32::MAX;
/// Error entries kept individually; the rest are summarised.
pub(crate) const MAX_ERRORS: usize = 20;
/// Lines between cancellation / progress checks.
const CHECK_EVERY: usize = 1 << 16;

// ------------------------------------------------------------------ lines

/// Logical lines: `#` comments stripped, `\` continuations joined, blank
/// lines skipped. Accepts `\n`, `\r\n` and `\r` line ends. Yields
/// (1-based number of the first physical line, trimmed text).
pub(crate) struct LogicalLines<'a> {
    text: &'a str,
    /// Byte offset of the next unread physical line.
    pub pos: usize,
    line: usize,
}

pub(crate) fn logical_lines(text: &str) -> LogicalLines<'_> {
    LogicalLines {
        text,
        pos: 0,
        line: 0,
    }
}

impl<'a> LogicalLines<'a> {
    fn physical(&mut self) -> Option<&'a str> {
        if self.pos >= self.text.len() {
            return None;
        }
        let text: &'a str = self.text;
        let rest = &text[self.pos..];
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let line = &rest[..end];
        let mut adv = end;
        if rest[end..].starts_with("\r\n") {
            adv += 2;
        } else if end < rest.len() {
            adv += 1;
        }
        self.pos += adv;
        self.line += 1;
        Some(line)
    }
}

impl Iterator for LogicalLines<'_> {
    type Item = (usize, String);
    fn next(&mut self) -> Option<(usize, String)> {
        loop {
            let first = self.physical()?;
            let start = self.line;
            let mut acc = String::new();
            let mut cur = first.to_string();
            loop {
                let body = match cur.find('#') {
                    Some(i) => &cur[..i],
                    None => cur.as_str(),
                };
                let body = body.trim_end();
                match body.strip_suffix('\\') {
                    Some(b) => {
                        acc.push_str(b);
                        acc.push(' ');
                        match self.physical() {
                            Some(next) => cur = next.to_string(),
                            None => break,
                        }
                    }
                    None => {
                        acc.push_str(body);
                        break;
                    }
                }
            }
            let t = acc.trim();
            if !t.is_empty() {
                return Some((start, t.to_string()));
            }
        }
    }
}

// ------------------------------------------------------------------ model

/// One welded corner of an object: global position / uv / normal indices,
/// and the face normal used when the corner has no `vn` of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Corner {
    pub v: u32,
    pub vt: u32,
    pub vn: u32,
    pub fill: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    v: u32,
    vt: u32,
    vn: u32,
    fill: [u32; 3],
}

#[derive(Debug, Default)]
pub(crate) struct Object {
    pub name: String,
    pub corners: Vec<Corner>,
    map: HashMap<Key, u32>,
    pub tris: Vec<[u32; 3]>,
    /// Material slot (index into `Obj::materials`) per triangle, or NONE.
    pub tri_mat: Vec<u32>,
    pub any_uv: bool,
    pub any_normal: bool,
}

impl Object {
    fn corner(&mut self, c: Corner) -> u32 {
        let key = Key {
            v: c.v,
            vt: c.vt,
            vn: c.vn,
            fill: if c.vn == NONE {
                c.fill.map(f32::to_bits)
            } else {
                [0; 3]
            },
        };
        let next = self.corners.len() as u32;
        *self.map.entry(key).or_insert_with(|| {
            self.corners.push(c);
            next
        })
    }

    /// When the object has no normals at all, face-normal fills are not
    /// used: re-weld on (position, uv) only, keeping first-appearance order.
    pub fn finish(&mut self) {
        self.map = HashMap::new();
        if self.any_normal {
            return;
        }
        let mut seen: HashMap<(u32, u32), u32> = HashMap::with_capacity(self.corners.len());
        let mut remap = Vec::with_capacity(self.corners.len());
        let mut kept = Vec::new();
        for c in &self.corners {
            let next = kept.len() as u32;
            let i = *seen.entry((c.v, c.vt)).or_insert_with(|| {
                kept.push(Corner {
                    fill: [0.0; 3],
                    ..*c
                });
                next
            });
            remap.push(i);
        }
        self.corners = kept;
        for t in &mut self.tris {
            *t = t.map(|v| remap[v as usize]);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParseError {
    pub code: &'static str,
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Default)]
pub(crate) struct Obj {
    pub positions: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 4]>,
    pub colored: Vec<bool>,
    pub uvs: Vec<[f32; 2]>,
    pub normals: Vec<[f32; 3]>,
    pub objects: Vec<Object>,
    /// `usemtl` names, in first-use order.
    pub materials: Vec<String>,
    /// `mtllib` arguments with their line numbers, in file order.
    pub mtllibs: Vec<(usize, String)>,
    pub faces: usize,
    pub tally: Tally,
    pub errors: Vec<ParseError>,
    pub error_count: usize,
}

struct Parser {
    o: Obj,
    stem: String,
    cur: Option<usize>,
    by_name: HashMap<String, usize>,
    mat: u32,
    mat_index: HashMap<String, u32>,
    scratch: Vec<[usize; 3]>,
}

enum IndexError {
    NotInteger,
    Range(String),
}

fn resolve(tok: &str, count: usize) -> Result<u32, IndexError> {
    let i: i64 = tok.parse().map_err(|_| IndexError::NotInteger)?;
    let r = match i {
        0 => {
            return Err(IndexError::Range(
                "index 0 is invalid (OBJ indices start at 1)".into(),
            ));
        }
        i if i > 0 => i - 1,
        i => count as i64 + i,
    };
    if r < 0 || r >= count as i64 {
        return Err(IndexError::Range(format!(
            "index {i} out of range ({count} defined so far)"
        )));
    }
    Ok(r as u32)
}

/// Free-form curve / surface statements (no IR representation).
const FREEFORM: &[&str] = &[
    "vp", "cstype", "deg", "bmat", "step", "curv", "curv2", "surf", "parm", "trim", "hole", "scrv",
    "sp", "end", "con",
];
/// Display / render attributes.
const RENDER_ATTRS: &[&str] = &[
    "mg",
    "bevel",
    "c_interp",
    "d_interp",
    "lod",
    "shadow_obj",
    "trace_obj",
    "ctech",
    "stech",
];

impl Parser {
    fn err(&mut self, code: &'static str, line: usize, message: impl Into<String>) {
        self.o.error_count += 1;
        if self.o.errors.len() < MAX_ERRORS {
            self.o.errors.push(ParseError {
                code,
                line,
                message: message.into(),
            });
        }
    }

    /// Parse `rest` as finite floats; reports and returns None on failure.
    fn floats(&mut self, line: usize, kw: &str, rest: &str) -> Option<Vec<f32>> {
        let mut v = Vec::with_capacity(4);
        for t in rest.split_ascii_whitespace() {
            match t.parse::<f32>() {
                Ok(x) if x.is_finite() => v.push(x),
                Ok(_) => {
                    self.err(
                        "OBJ_NON_FINITE",
                        line,
                        format!("line {line}: '{kw}' has a non-finite value '{t}'"),
                    );
                    return None;
                }
                Err(_) => {
                    self.err(
                        "OBJ_BAD_NUMBER",
                        line,
                        format!("line {line}: '{kw}' value '{t}' is not a number"),
                    );
                    return None;
                }
            }
        }
        Some(v)
    }

    fn select(&mut self, name: &str) {
        let name = if name.is_empty() { "default" } else { name };
        if let Some(&i) = self.by_name.get(name) {
            self.cur = Some(i);
            return;
        }
        if let Some(i) = self.cur.filter(|&i| self.o.objects[i].tris.is_empty()) {
            let old = std::mem::replace(&mut self.o.objects[i].name, name.to_string());
            self.by_name.remove(&old);
            self.by_name.insert(name.to_string(), i);
            return;
        }
        self.o.objects.push(Object {
            name: name.to_string(),
            ..Default::default()
        });
        let i = self.o.objects.len() - 1;
        self.by_name.insert(name.to_string(), i);
        self.cur = Some(i);
    }

    fn vertex(&mut self, line: usize, rest: &str) {
        let Some(v) = self.floats(line, "v", rest) else {
            self.push_position([0.0; 3], None);
            return;
        };
        match v.len() {
            3 => self.push_position([v[0], v[1], v[2]], None),
            4 => {
                if v[3] != 1.0 {
                    self.o.tally.add(
                        "OBJ_VERTEX_W_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "rational vertex weights (v x y z w, w != 1) dropped",
                        1,
                    );
                }
                self.push_position([v[0], v[1], v[2]], None)
            }
            6 => self.push_position([v[0], v[1], v[2]], Some([v[3], v[4], v[5], 1.0])),
            7 => self.push_position([v[0], v[1], v[2]], Some([v[3], v[4], v[5], v[6]])),
            n => {
                self.err(
                    "OBJ_BAD_VERTEX",
                    line,
                    format!("line {line}: 'v' has {n} values (expected 3, 4, 6 or 7)"),
                );
                self.push_position([0.0; 3], None)
            }
        }
    }

    fn push_position(&mut self, p: [f32; 3], c: Option<[f32; 4]>) {
        self.o.positions.push(p);
        self.o.colors.push(c.unwrap_or([1.0; 4]));
        self.o.colored.push(c.is_some());
    }

    fn uv(&mut self, line: usize, rest: &str) {
        let v = self.floats(line, "vt", rest);
        let uv = match v.as_deref() {
            Some([u]) => [*u, 0.0],
            Some([u, v]) => [*u, *v],
            Some([u, v, w]) => {
                if *w != 0.0 {
                    self.o.tally.add(
                        "OBJ_UV_W_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "third texture coordinate (vt u v w, w != 0) dropped",
                        1,
                    );
                }
                [*u, *v]
            }
            Some(other) => {
                self.err(
                    "OBJ_BAD_UV",
                    line,
                    format!(
                        "line {line}: 'vt' has {} values (expected 1 to 3)",
                        other.len()
                    ),
                );
                [0.0; 2]
            }
            None => [0.0; 2],
        };
        self.o.uvs.push(uv);
    }

    fn normal(&mut self, line: usize, rest: &str) {
        let v = self.floats(line, "vn", rest);
        let n = match v.as_deref() {
            Some([x, y, z]) => [*x, *y, *z],
            Some(other) => {
                self.err(
                    "OBJ_BAD_NORMAL",
                    line,
                    format!("line {line}: 'vn' has {} values (expected 3)", other.len()),
                );
                [0.0; 3]
            }
            None => [0.0; 3],
        };
        self.o.normals.push(n);
    }

    fn index(
        &mut self,
        line: usize,
        tok: &str,
        part: &str,
        count: usize,
        what: &str,
    ) -> Option<u32> {
        match resolve(part, count) {
            Ok(i) => Some(i),
            Err(IndexError::NotInteger) => {
                self.err(
                    "OBJ_BAD_NUMBER",
                    line,
                    format!(
                        "line {line}: face corner '{tok}': {what} index '{part}' is not an integer"
                    ),
                );
                None
            }
            Err(IndexError::Range(m)) => {
                self.err(
                    "OBJ_INDEX_OUT_OF_RANGE",
                    line,
                    format!("line {line}: face corner '{tok}': {what} {m}"),
                );
                None
            }
        }
    }

    fn face(&mut self, line: usize, rest: &str) {
        let toks: Vec<&str> = rest.split_ascii_whitespace().collect();
        if toks.len() < 3 {
            self.err(
                "OBJ_BAD_FACE",
                line,
                format!(
                    "line {line}: face has {} corner(s); at least 3 are required",
                    toks.len()
                ),
            );
            return;
        }
        let (np, nt, nn) = (
            self.o.positions.len(),
            self.o.uvs.len(),
            self.o.normals.len(),
        );
        let mut corners: Vec<(u32, u32, u32)> = Vec::with_capacity(toks.len());
        for tok in &toks {
            let parts: Vec<&str> = tok.split('/').collect();
            if parts.len() > 3 || parts[0].is_empty() {
                self.err(
                    "OBJ_BAD_FACE",
                    line,
                    format!("line {line}: malformed face corner '{tok}'"),
                );
                return;
            }
            let Some(v) = self.index(line, tok, parts[0], np, "position") else {
                return;
            };
            let vt = match parts.get(1) {
                Some(p) if !p.is_empty() => {
                    match self.index(line, tok, p, nt, "texture coordinate") {
                        Some(i) => i,
                        None => return,
                    }
                }
                _ => NONE,
            };
            let vn = match parts.get(2) {
                Some(p) if !p.is_empty() => match self.index(line, tok, p, nn, "normal") {
                    Some(i) => i,
                    None => return,
                },
                _ => NONE,
            };
            corners.push((v, vt, vn));
        }
        if self.cur.is_none() {
            let stem = self.stem.clone();
            self.select(&stem);
        }
        let pts: Vec<[f64; 3]> = corners
            .iter()
            .map(|c| self.o.positions[c.0 as usize].map(f64::from))
            .collect();
        self.scratch.clear();
        match tri::triangulate(&pts, &mut self.scratch) {
            Method::Triangle => {}
            Method::EarClip => self.o.tally.add(
                "OBJ_TRIANGULATED",
                RIG_CAT_CONVERTED,
                RIG_SEV_INFO,
                "polygons with more than three corners triangulated (ear clipping, winding kept)",
                1,
            ),
            Method::Fan => {
                self.o.tally.add("OBJ_TRIANGULATED", RIG_CAT_CONVERTED, RIG_SEV_INFO, "polygons with more than three corners triangulated (ear clipping, winding kept)", 1);
                self.o.tally.add(
                    "OBJ_TRIANGULATION_FAN",
                    RIG_CAT_APPROXIMATED,
                    RIG_SEV_LOW,
                    "polygons that are degenerate, non-simple or have more than 128 corners triangulated as a fan from their first corner",
                    1,
                );
            }
        }
        let fill = {
            let n = tri::newell(&pts);
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len > 0.0 && len.is_finite() {
                n.map(|x| (x / len) as f32)
            } else {
                [0.0; 3]
            }
        };
        self.o.faces += 1;
        let mat = self.mat;
        let ob = &mut self.o.objects[self.cur.expect("selected above")];
        let mut local = Vec::with_capacity(corners.len());
        for &(v, vt, vn) in &corners {
            ob.any_uv |= vt != NONE;
            ob.any_normal |= vn != NONE;
            local.push(ob.corner(Corner { v, vt, vn, fill }));
        }
        for t in &self.scratch {
            ob.tris.push([local[t[0]], local[t[1]], local[t[2]]]);
            ob.tri_mat.push(mat);
        }
    }

    fn statement(&mut self, line: usize, l: &str) {
        let (kw, rest) = match l.split_once(|c: char| c.is_ascii_whitespace()) {
            Some((k, r)) => (k, r.trim()),
            None => (l, ""),
        };
        match kw {
            "v" => self.vertex(line, rest),
            "vt" => self.uv(line, rest),
            "vn" => self.normal(line, rest),
            "f" | "fo" => self.face(line, rest),
            "o" | "g" => self.select(rest),
            "usemtl" => {
                if rest.is_empty() {
                    self.mat = NONE;
                } else {
                    let n = self.o.materials.len() as u32;
                    self.mat = *self.mat_index.entry(rest.to_string()).or_insert_with(|| {
                        self.o.materials.push(rest.to_string());
                        n
                    });
                }
            }
            "mtllib" => {
                if !rest.is_empty() {
                    self.o.mtllibs.push((line, rest.to_string()));
                }
            }
            "l" => self.o.tally.add(
                "OBJ_LINES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "line elements ('l') dropped (the IR has triangle meshes only)",
                1,
            ),
            "p" => self.o.tally.add(
                "OBJ_POINTS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "point elements ('p') dropped (the IR has triangle meshes only)",
                1,
            ),
            "s" => self.o.tally.add(
                "OBJ_SMOOTHING_GROUPS_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "smoothing group statements ('s') ignored; shading comes from 'vn' normals only",
                1,
            ),
            "maplib" | "usemap" => self.o.tally.keyword(
                "OBJ_TEXTURES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "texture map library statements (maplib/usemap) have no IR representation and were dropped",
                kw,
            ),
            k if FREEFORM.contains(&k) => self.o.tally.keyword(
                "OBJ_FREEFORM_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "free-form curve/surface statements dropped",
                kw,
            ),
            k if RENDER_ATTRS.contains(&k) => self.o.tally.keyword(
                "OBJ_RENDER_ATTRIBUTES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "display/render attribute statements dropped",
                kw,
            ),
            _ => self.o.tally.keyword(
                "OBJ_UNKNOWN_STATEMENT",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "unknown OBJ statements ignored",
                kw,
            ),
        }
    }
}

/// Parse OBJ bytes. `stem` names faces outside any `o`/`g`. `check` is
/// called periodically with the fraction read; an `Err` aborts (cancel).
pub(crate) fn parse(
    bytes: &[u8],
    stem: &str,
    check: &mut dyn FnMut(f32) -> Result<(), i32>,
) -> Result<Obj, i32> {
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes));
    let mut p = Parser {
        o: Obj::default(),
        stem: if stem.is_empty() {
            "obj".into()
        } else {
            stem.to_string()
        },
        cur: None,
        by_name: HashMap::new(),
        mat: NONE,
        mat_index: HashMap::new(),
        scratch: Vec::new(),
    };
    if matches!(text, std::borrow::Cow::Owned(_)) {
        p.o.tally.add(
            "OBJ_INVALID_UTF8",
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "invalid UTF-8 replaced by U+FFFD in names",
            1,
        );
    }
    let mut lines = logical_lines(&text);
    let mut n = 0usize;
    while let Some((line, l)) = lines.next() {
        n += 1;
        if n.is_multiple_of(CHECK_EVERY) {
            check(lines.pos as f32 / text.len().max(1) as f32)?;
        }
        if p.o.positions.len() >= NONE as usize
            || p.o.uvs.len() >= NONE as usize
            || p.o.normals.len() >= NONE as usize
        {
            p.err(
                "OBJ_TOO_LARGE",
                line,
                format!("line {line}: more than {} elements of one kind", NONE - 1),
            );
            break;
        }
        p.statement(line, &l);
    }
    for ob in &mut p.o.objects {
        ob.finish();
    }
    Ok(p.o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(src: &str) -> Obj {
        let o = parse(src.as_bytes(), "stem", &mut |_| Ok(())).unwrap();
        assert!(o.errors.is_empty(), "{:?}", o.errors);
        o
    }

    #[test]
    fn logical_lines_handle_comments_continuations_and_line_ends() {
        let t = "# c\r\nv 1 2 \\\r\n 3 # tail\r\rf 1 2 3\nlast";
        let v: Vec<(usize, String)> = logical_lines(t).collect();
        assert_eq!(
            v,
            vec![
                (2, "v 1 2   3".to_string()),
                (5, "f 1 2 3".into()),
                (6, "last".into())
            ]
        );
    }

    #[test]
    fn every_corner_form_and_negative_indices() {
        let o = ok(
            "v 0 0 0\nv 1 0 0\nv 1 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nvn 0 0 1\n\
                    f 1 2 3\nf 1/1 2/2 3/3\nf 1//1 2//1 3//1\nf 1/1/1 2/2/1 3/3/1\nf -3/-3/-1 -2/-2/-1 -1/-1/-1\n",
        );
        assert_eq!(o.faces, 5);
        let ob = &o.objects[0];
        assert_eq!(ob.name, "stem");
        // (v), (v,vt), (v,vn), (v,vt,vn) are distinct corners; the last face reuses the fourth set.
        assert_eq!(ob.corners.len(), 12);
        assert_eq!(
            &ob.tris[3], &ob.tris[4],
            "negative indices resolve to the same corners"
        );
        assert!(ob.any_uv && ob.any_normal);
    }

    #[test]
    fn welding_is_first_appearance_and_shared_corners_dedupe() {
        let o = ok("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 4 1 2\nf 4 2 3\n");
        let ob = &o.objects[0];
        let order: Vec<u32> = ob.corners.iter().map(|c| c.v).collect();
        assert_eq!(order, vec![3, 0, 1, 2]);
        assert_eq!(ob.tris, vec![[0, 1, 2], [0, 2, 3]]);
    }

    #[test]
    fn objects_groups_and_materials() {
        let o = ok(
            "v 0 0 0\nv 1 0 0\nv 1 1 0\no A\ng A_body\nusemtl red\nf 1 2 3\ng B\nusemtl blue\nf 1 2 3\nusemtl red\nf 3 2 1\ng A_body\nf 1 3 2\n",
        );
        let names: Vec<&str> = o.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(
            names,
            ["A_body", "B"],
            "empty 'o A' renamed by the following 'g'; re-selected names append"
        );
        assert_eq!(o.materials, ["red", "blue"]);
        assert_eq!(o.objects[0].tri_mat, vec![0, 0]);
        assert_eq!(o.objects[1].tri_mat, vec![1, 0]);
    }

    #[test]
    fn vertex_colours_w_and_uvw() {
        let o =
            ok("v 0 0 0 1 0 0\nv 1 0 0 2\nv 1 1 0 0 1 0 0.5\nvt 0.5\nvt 0 1 0.25\nf 1/1 2/2 3/2\n");
        assert_eq!(o.colors[0], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(o.colors[2], [0.0, 1.0, 0.0, 0.5]);
        assert_eq!(o.colored, [true, false, true]);
        assert_eq!(o.uvs, [[0.5, 0.0], [0.0, 1.0]]);
        assert!(o.tally.has("OBJ_VERTEX_W_DROPPED") && o.tally.has("OBJ_UV_W_DROPPED"));
    }

    #[test]
    fn ignored_statements_are_tallied() {
        let o = ok(
            "v 0 0 0\nv 1 0 0\nv 1 1 0\nl 1 2\np 1\ns 1\ns off\ncstype bezier\ncurv 0 1 1 2\nsurf 0 1 0 1 1 2 3\nend\nusemap m\nmaplib a.map\nlod 1\nbevel on\nfrobnicate 3\nzap\nf 1 2 3\n",
        );
        let t = &o.tally.notes;
        assert_eq!(t["OBJ_LINES_DROPPED"].count, 1);
        assert_eq!(t["OBJ_POINTS_DROPPED"].count, 1);
        assert_eq!(t["OBJ_SMOOTHING_GROUPS_DROPPED"].count, 2);
        assert_eq!(t["OBJ_FREEFORM_DROPPED"].count, 4);
        assert_eq!(t["OBJ_TEXTURES_DROPPED"].count, 2);
        assert_eq!(t["OBJ_RENDER_ATTRIBUTES_DROPPED"].count, 2);
        let u = &t["OBJ_UNKNOWN_STATEMENT"];
        assert_eq!(u.count, 2);
        assert_eq!(
            u.keywords.iter().map(String::as_str).collect::<Vec<_>>(),
            ["frobnicate", "zap"]
        );
        assert_eq!(u.category, RIG_CAT_WARNING);
    }

    #[test]
    fn malformed_input_reports_errors_with_line_numbers() {
        let cases: &[(&str, &str, usize)] = &[
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 4\n",
                "OBJ_INDEX_OUT_OF_RANGE",
                4,
            ),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 0\n",
                "OBJ_INDEX_OUT_OF_RANGE",
                4,
            ),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 -4\n",
                "OBJ_INDEX_OUT_OF_RANGE",
                4,
            ),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1/2 2 3\n",
                "OBJ_INDEX_OUT_OF_RANGE",
                4,
            ),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1//1 2 3\n",
                "OBJ_INDEX_OUT_OF_RANGE",
                4,
            ),
            ("v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 x\n", "OBJ_BAD_NUMBER", 4),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 99999999999999999999999\n",
                "OBJ_BAD_NUMBER",
                4,
            ),
            ("v 0 zero 0\n", "OBJ_BAD_NUMBER", 1),
            ("\nv 0 nan 0\n", "OBJ_NON_FINITE", 2),
            ("v 0 inf 0\n", "OBJ_NON_FINITE", 1),
            ("v 0 0\n", "OBJ_BAD_VERTEX", 1),
            ("vt 1 2 3 4\n", "OBJ_BAD_UV", 1),
            ("vn 1 2\n", "OBJ_BAD_NORMAL", 1),
            ("v 0 0 0\nv 1 0 0\nf 1 2\n", "OBJ_BAD_FACE", 3),
            (
                "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1/1/1/1 2 3\n",
                "OBJ_BAD_FACE",
                4,
            ),
            ("v 0 0 0\nv 1 0 0\nv 1 1 0\nf /1 2 3\n", "OBJ_BAD_FACE", 4),
        ];
        for (src, code, line) in cases {
            let o = parse(src.as_bytes(), "s", &mut |_| Ok(())).unwrap();
            assert_eq!(o.errors.len(), 1, "{src}: {:?}", o.errors);
            assert_eq!(
                (o.errors[0].code, o.errors[0].line),
                (*code, *line),
                "{src}: {:?}",
                o.errors
            );
            assert!(
                o.errors[0].message.starts_with(&format!("line {line}:")),
                "{:?}",
                o.errors[0]
            );
        }
    }

    #[test]
    fn error_list_is_capped_but_counted() {
        let src = "f 1 2 3\n".repeat(100);
        let o = parse(src.as_bytes(), "s", &mut |_| Ok(())).unwrap();
        assert_eq!(o.errors.len(), MAX_ERRORS);
        assert_eq!(o.error_count, 100);
    }

    #[test]
    fn huge_indices_and_garbage_never_panic() {
        let src = format!(
            "v 0 0 0\nf {} {} {}\nf -{} 1 1\nf 1/{}/ 1 1\n\0\u{1}garbage\nf ////\n",
            u64::MAX,
            i64::MAX,
            i64::MIN,
            u32::MAX,
            u32::MAX
        );
        let o = parse(src.as_bytes(), "s", &mut |_| Ok(())).unwrap();
        assert!(o.error_count >= 4, "{:?}", o.errors);
        let bytes: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        let _ = parse(&bytes, "s", &mut |_| Ok(()));
    }

    #[test]
    fn cancellation_aborts() {
        let src = "v 0 0 0\n".repeat(CHECK_EVERY + 1);
        assert_eq!(
            parse(src.as_bytes(), "s", &mut |_| Err(RIG_ERR_CANCELLED)).err(),
            Some(RIG_ERR_CANCELLED)
        );
    }

    #[test]
    fn mixed_normals_fill_and_no_normals_reweld() {
        // Two faces sharing an edge, no vn: corners weld on position only.
        let o = ok("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 0 1\nf 1 2 3\nf 2 1 4\n");
        assert_eq!(o.objects[0].corners.len(), 4);
        // Some vn present: corner 4 has none and gets its face normal.
        let o = ok("v 0 0 0\nv 1 0 0\nv 1 1 0\nvn 0 0 1\nf 1//1 2//1 3//1\nf 1 2 3\n");
        let ob = &o.objects[0];
        assert_eq!(ob.corners.len(), 6);
        assert_eq!(ob.corners[3].vn, NONE);
        assert_eq!(ob.corners[3].fill, [0.0, 0.0, 1.0]);
    }
}
