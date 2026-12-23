//! STL bytes → solids of facets (host-independent). Linear in the file
//! size; binary allocations are bounded by the validated file size.

use crate::tally::Tally;
use bw_plugin_abi::*;

/// Error entries kept individually; the rest are summarised.
pub(crate) const MAX_ERRORS: usize = 20;
const HEADER: usize = 80;
const RECORD: usize = 50;
/// Facets between cancellation / progress checks.
const CHECK_EVERY: usize = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Facet {
    pub normal: [f32; 3],
    pub v: [[f32; 3]; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Solid {
    pub name: String,
    pub facets: Vec<Facet>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StlError {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Default)]
pub(crate) struct Stl {
    pub binary: bool,
    pub solids: Vec<Solid>,
    /// Printable part of the binary header.
    pub header: String,
    pub tally: Tally,
    pub errors: Vec<StlError>,
    pub error_count: usize,
}

impl Stl {
    fn err(&mut self, code: &'static str, message: String) {
        self.error_count += 1;
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(StlError { code, message });
        }
    }
}

fn starts_with_solid(bytes: &[u8]) -> bool {
    let t = bytes
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(bytes)
        .trim_ascii_start();
    t.len() >= 5
        && t[..5].eq_ignore_ascii_case(b"solid")
        && t.get(5).is_none_or(|b| b.is_ascii_whitespace())
}

/// Parse STL bytes. `stem` names unnamed solids; `check` is called
/// periodically with the fraction read and aborts on `Err` (cancel).
pub(crate) fn parse(
    bytes: &[u8],
    stem: &str,
    check: &mut dyn FnMut(f32) -> Result<(), i32>,
) -> Result<Stl, i32> {
    let stem = if stem.is_empty() { "stl" } else { stem };
    let mut out = Stl::default();
    let declared = (bytes.len() >= HEADER + 4)
        .then(|| u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as u64);
    let exact =
        declared.is_some_and(|n| (HEADER as u64 + 4) + n * RECORD as u64 == bytes.len() as u64);
    if !exact && starts_with_solid(bytes) && !bytes.contains(&0) {
        ascii(bytes, stem, &mut out, check)?;
        return Ok(out);
    }
    let Some(n) = declared else {
        out.err("STL_TRUNCATED", format!("file is {} bytes: neither ASCII STL nor long enough for the 84-byte binary STL header", bytes.len()));
        return Ok(out);
    };
    let need = (HEADER as u64 + 4) + n * RECORD as u64;
    let have = bytes.len() as u64;
    if have < need {
        out.err(
            "STL_TRUNCATED",
            format!("binary STL header declares {n} facets ({need} bytes) but the file has {have} bytes ({} complete facets)", (have - 84) / RECORD as u64),
        );
        return Ok(out);
    }
    if have > need {
        out.tally.add(
            "STL_TRAILING_BYTES",
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "bytes after the declared binary facets ignored",
            (have - need) as usize,
        );
    }
    binary(bytes, n as usize, stem, &mut out, check)?;
    Ok(out)
}

fn f3(b: &[u8]) -> [f32; 3] {
    let f = |i: usize| f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    [f(0), f(4), f(8)]
}

fn binary(
    bytes: &[u8],
    n: usize,
    stem: &str,
    out: &mut Stl,
    check: &mut dyn FnMut(f32) -> Result<(), i32>,
) -> Result<(), i32> {
    out.binary = true;
    let header = &bytes[..HEADER];
    let text_end = header.iter().position(|&b| b == 0).unwrap_or(HEADER);
    out.header = header[..text_end]
        .iter()
        .map(|&b| {
            if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    let upper = out.header.to_ascii_uppercase();
    if upper.contains("COLOR=") || upper.contains("MATERIAL=") {
        out.tally.add(
            "STL_HEADER_COLOR_DROPPED",
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "binary header COLOR=/MATERIAL= (Materialise Magics) values not imported",
            1,
        );
    }
    // `n` is bounded by the file size validated by the caller.
    let mut facets = Vec::with_capacity(n);
    let mut attrs = 0usize;
    for (i, r) in bytes[HEADER + 4..HEADER + 4 + n * RECORD]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .enumerate()
    {
        if i > 0 && i.is_multiple_of(CHECK_EVERY) {
            check(i as f32 / n as f32)?;
        }
        let f = Facet {
            normal: f3(&r[0..12]),
            v: [f3(&r[12..24]), f3(&r[24..36]), f3(&r[36..48])],
        };
        if u16::from_le_bytes([r[48], r[49]]) != 0 {
            attrs += 1;
        }
        if f.v.iter().flatten().any(|x| !x.is_finite()) {
            out.err(
                "STL_NON_FINITE",
                format!("facet {i}: non-finite vertex coordinate"),
            );
            continue;
        }
        let normal = if f.normal.iter().all(|x| x.is_finite()) {
            f.normal
        } else {
            [0.0; 3]
        };
        facets.push(Facet { normal, ..f });
    }
    out.tally.add(
        "STL_ATTRIBUTES_DROPPED",
        RIG_CAT_DROPPED,
        RIG_SEV_MEDIUM,
        "facets with a non-zero attribute byte count (e.g. VisCAM/SolidView colour) whose attribute is not imported",
        attrs,
    );
    out.solids.push(Solid {
        name: stem.to_string(),
        facets,
    });
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Outside,
    Solid,
    Facet,
    Loop,
    AfterLoop,
}

fn ascii(
    bytes: &[u8],
    stem: &str,
    out: &mut Stl,
    check: &mut dyn FnMut(f32) -> Result<(), i32>,
) -> Result<(), i32> {
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes));
    let mut state = State::Outside;
    let mut cur: Option<Solid> = None;
    let mut normal = [0.0f32; 3];
    let mut verts: Vec<[f32; 3]> = Vec::with_capacity(3);
    let total = text.len().max(1);
    let mut pos = 0usize;
    for (ln, raw) in text.split('\n').enumerate() {
        let line = ln + 1;
        pos += raw.len() + 1;
        if line.is_multiple_of(CHECK_EVERY) {
            check(pos as f32 / total as f32)?;
        }
        let l = raw.trim();
        if l.is_empty() {
            continue;
        }
        let (kw, rest) = match l.split_once(|c: char| c.is_ascii_whitespace()) {
            Some((k, r)) => (k, r.trim()),
            None => (l, ""),
        };
        let kw = kw.to_ascii_lowercase();
        let syntax = |out: &mut Stl, expected: &str| {
            out.err(
                "STL_ASCII_SYNTAX",
                format!(
                    "line {line}: expected {expected}, found '{}'",
                    l.chars().take(60).collect::<String>()
                ),
            );
        };
        let nums = |out: &mut Stl, rest: &str, after: &str| -> Option<[f32; 3]> {
            let toks: Vec<&str> = rest.split_ascii_whitespace().collect();
            if toks.len() != 3 {
                out.err(
                    "STL_BAD_NUMBER",
                    format!(
                        "line {line}: '{after}' needs 3 numbers, found {}",
                        toks.len()
                    ),
                );
                return None;
            }
            let mut v = [0.0f32; 3];
            for (k, t) in toks.iter().enumerate() {
                match t.parse::<f32>() {
                    Ok(x) if x.is_finite() => v[k] = x,
                    Ok(_) => {
                        out.err(
                            "STL_NON_FINITE",
                            format!("line {line}: non-finite value '{t}'"),
                        );
                        return None;
                    }
                    Err(_) => {
                        out.err(
                            "STL_BAD_NUMBER",
                            format!("line {line}: '{t}' is not a number"),
                        );
                        return None;
                    }
                }
            }
            Some(v)
        };
        match (state, kw.as_str()) {
            (State::Outside, "solid") => {
                let k = out.solids.len();
                let name = if !rest.is_empty() {
                    rest.to_string()
                } else if k == 0 {
                    stem.to_string()
                } else {
                    format!("{stem}_{k}")
                };
                cur = Some(Solid {
                    name,
                    facets: Vec::new(),
                });
                state = State::Solid;
            }
            (State::Solid, "facet") => {
                let r = rest
                    .get(..6)
                    .filter(|p| p.eq_ignore_ascii_case("normal"))
                    .map(|_| &rest[6..]);
                let Some(r) = r else {
                    syntax(out, "'facet normal'");
                    return Ok(());
                };
                // Non-finite / malformed stored normals are not fatal: they are not imported anyway.
                normal = match nums(&mut Stl::default(), r, "facet normal") {
                    Some(n) => n,
                    None => {
                        out.tally.add(
                            "STL_BAD_NORMALS",
                            RIG_CAT_WARNING,
                            RIG_SEV_LOW,
                            "malformed or non-finite facet normals ignored",
                            1,
                        );
                        [0.0; 3]
                    }
                };
                state = State::Facet;
            }
            (State::Solid, "endsolid") => {
                out.solids.extend(cur.take());
                state = State::Outside;
            }
            (State::Solid, _) => {
                out.tally.keyword(
                    "STL_UNKNOWN_STATEMENT",
                    RIG_CAT_WARNING,
                    RIG_SEV_LOW,
                    "unknown statements inside a solid ignored",
                    &kw,
                );
            }
            (State::Facet, "outer") if rest.eq_ignore_ascii_case("loop") => {
                verts.clear();
                state = State::Loop;
            }
            (State::Loop, "vertex") => {
                let Some(v) = nums(out, rest, "vertex") else {
                    return Ok(());
                };
                verts.push(v);
            }
            (State::Loop, "endloop") => state = State::AfterLoop,
            (State::AfterLoop, "endfacet") => {
                if verts.len() < 3 {
                    out.err(
                        "STL_BAD_FACET",
                        format!(
                            "line {line}: facet has {} vertices; at least 3 are required",
                            verts.len()
                        ),
                    );
                    return Ok(());
                }
                if verts.len() > 3 {
                    out.tally.add(
                        "STL_POLYGON_TRIANGULATED",
                        RIG_CAT_CONVERTED,
                        RIG_SEV_INFO,
                        "facets with more than three vertices triangulated as a fan",
                        1,
                    );
                }
                let s = cur.as_mut().expect("inside a solid");
                for i in 1..verts.len() - 1 {
                    s.facets.push(Facet {
                        normal,
                        v: [verts[0], verts[i], verts[i + 1]],
                    });
                }
                state = State::Solid;
            }
            (s, _) => {
                let expected = match s {
                    State::Outside => "'solid'",
                    State::Facet => "'outer loop'",
                    State::Loop => "'vertex' or 'endloop'",
                    _ => "'endfacet'",
                };
                syntax(out, expected);
                return Ok(());
            }
        }
    }
    match state {
        State::Outside => {}
        State::Solid => {
            out.tally.add(
                "STL_MISSING_ENDSOLID",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                "file ends without 'endsolid'; the open solid was kept",
                1,
            );
            out.solids.extend(cur.take());
        }
        _ => out.err("STL_TRUNCATED", "ASCII STL ends inside a facet".to_string()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(src: &[u8]) -> Stl {
        parse(src, "stem", &mut |_| Ok(())).unwrap()
    }

    const TRI: &str = "facet normal 0 0 1\n outer loop\n  vertex 0 0 0\n  vertex 1 0 0\n  vertex 0 1 0\n endloop\nendfacet\n";

    #[test]
    fn ascii_multiple_solids_and_names() {
        let src =
            format!("solid a b\n{TRI}endsolid a b\nsolid\n{TRI}{TRI}endsolid\n  SOLID\nENDSOLID\n");
        let s = p(src.as_bytes());
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        let names: Vec<&str> = s.solids.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a b", "stem_1", "stem_2"]);
        assert_eq!(
            s.solids.iter().map(|s| s.facets.len()).collect::<Vec<_>>(),
            [1, 2, 0]
        );
        assert_eq!(s.solids[0].facets[0].v[1], [1.0, 0.0, 0.0]);
        assert!(!s.binary);
    }

    #[test]
    fn ascii_quad_loop_is_fanned_and_missing_endsolid_is_reported() {
        let src = "solid q\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 1 1 0\nvertex 0 1 0\nendloop\nendfacet\ncolor 1 0 0\n";
        let s = p(src.as_bytes());
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        assert_eq!(s.solids[0].facets.len(), 2);
        assert!(
            s.tally.has("STL_POLYGON_TRIANGULATED")
                && s.tally.has("STL_MISSING_ENDSOLID")
                && s.tally.has("STL_UNKNOWN_STATEMENT")
        );
    }

    #[test]
    fn ascii_errors_carry_line_numbers() {
        for (src, code, line) in [
            (
                "solid\nfacet normal 0 0 1\nouter loop\nvertex 0 x 0\n",
                "STL_BAD_NUMBER",
                4,
            ),
            (
                "solid\nfacet normal 0 0 1\nouter loop\nvertex 0 0\n",
                "STL_BAD_NUMBER",
                4,
            ),
            (
                "solid\nfacet normal 0 0 1\nouter loop\nvertex 0 nan 0\n",
                "STL_NON_FINITE",
                4,
            ),
            (
                "solid\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nendloop\nendfacet\n",
                "STL_BAD_FACET",
                7,
            ),
            (
                "solid\nfacet normal 0 0 1\nvertex 0 0 0\n",
                "STL_ASCII_SYNTAX",
                3,
            ),
            ("solid\nendsolid\ngarbage\n", "STL_ASCII_SYNTAX", 3),
            ("solid\nfacet 0 0 1\n", "STL_ASCII_SYNTAX", 2),
        ] {
            let s = p(src.as_bytes());
            assert_eq!(s.errors.len(), 1, "{src}: {:?}", s.errors);
            assert_eq!(s.errors[0].code, code, "{src}");
            assert!(
                s.errors[0].message.starts_with(&format!("line {line}:")),
                "{src}: {:?}",
                s.errors[0]
            );
        }
        let s = p(b"solid\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\n");
        assert_eq!(s.errors[0].code, "STL_TRUNCATED");
        let s = p(b"solid\nfacet normal 0 nan 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid\n");
        assert!(s.errors.is_empty() && s.tally.has("STL_BAD_NORMALS"));
    }

    fn bin(header: &[u8], facets: &[([f32; 12], u16)], declared: Option<u32>) -> Vec<u8> {
        let mut b = vec![0u8; 80];
        b[..header.len()].copy_from_slice(header);
        b.extend(declared.unwrap_or(facets.len() as u32).to_le_bytes());
        for (f, a) in facets {
            for x in f {
                b.extend(x.to_le_bytes());
            }
            b.extend(a.to_le_bytes());
        }
        b
    }

    #[test]
    fn binary_detection_attributes_header_and_size_checks() {
        let f = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        // Header starting with "solid" is still binary when the size matches.
        let s = p(&bin(
            b"solid exported COLOR=\x01\x02\x03\xff",
            &[(f, 0), (f, 0x8001)],
            None,
        ));
        assert!(s.binary && s.errors.is_empty());
        assert_eq!(s.solids[0].name, "stem");
        assert_eq!(s.solids[0].facets.len(), 2);
        assert_eq!(s.header, "solid exported COLOR=");
        assert_eq!(s.tally.notes["STL_ATTRIBUTES_DROPPED"].count, 1);
        assert!(s.tally.has("STL_HEADER_COLOR_DROPPED"));

        // Truncated: declares 3, has 2.
        let s = p(&bin(b"x", &[(f, 0), (f, 0)], Some(3)));
        assert_eq!(s.errors[0].code, "STL_TRUNCATED");
        assert!(
            s.errors[0].message.contains("declares 3 facets"),
            "{:?}",
            s.errors
        );
        // Absurd count: no allocation, clean error.
        let s = p(&bin(b"x", &[(f, 0)], Some(u32::MAX)));
        assert_eq!(s.errors[0].code, "STL_TRUNCATED");
        // Short file.
        assert_eq!(p(b"\x01\x02").errors[0].code, "STL_TRUNCATED");
        assert_eq!(p(b"").errors[0].code, "STL_TRUNCATED");
        // Trailing bytes.
        let mut b = bin(b"x", &[(f, 0)], None);
        b.extend([7u8; 9]);
        let s = p(&b);
        assert!(s.errors.is_empty());
        assert_eq!(s.tally.notes["STL_TRAILING_BYTES"].count, 9);
        // Non-finite coordinate.
        let mut g = f;
        g[4] = f32::NAN;
        let s = p(&bin(b"x", &[(f, 0), (g, 0)], None));
        assert_eq!(s.errors[0].code, "STL_NON_FINITE");
        assert!(s.errors[0].message.starts_with("facet 1:"));
    }

    #[test]
    fn cancellation_aborts() {
        let f = [0.0f32; 12];
        let facets = vec![(f, 0u16); CHECK_EVERY + 1];
        assert_eq!(
            parse(&bin(b"x", &facets, None), "s", &mut |_| Err(
                RIG_ERR_CANCELLED
            ))
            .err(),
            Some(RIG_ERR_CANCELLED)
        );
    }
}
