//! MTL material library parsing (`newmtl`, `Kd`, `Ke`, `d`, `Tr`, `Pm`,
//! `Pr` and the texture maps `map_Kd`, `map_Bump`/`bump`/`norm`, `map_Ke`,
//! `map_d`, `map_Pr`, `map_Pm`). Everything else is tallied as dropped or
//! unknown.

use crate::parse::logical_lines;
use crate::tally::Tally;
use bw_plugin_abi::*;

/// One texture statement: file name (as written) plus the options the IR
/// can carry.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MapRef {
    pub file: String,
    /// `-bm` (bump multiplier), bump maps only.
    pub bump_mult: Option<f32>,
    /// `-o` / `-s` when either was given: (offset u v, scale u v).
    pub xform: Option<([f32; 2], [f32; 2])>,
    /// `-clamp on`.
    pub clamp: bool,
    /// The statement keyword was `bump` / `map_Bump` (not `norm`).
    pub assumed_normal: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MtlMaterial {
    pub name: String,
    /// Directory of the library file (images are read relative to it).
    pub dir: std::path::PathBuf,
    pub kd: Option<[f32; 3]>,
    pub ke: Option<[f32; 3]>,
    /// Dissolve (alpha).
    pub d: Option<f32>,
    /// Transparency (1 - alpha).
    pub tr: Option<f32>,
    pub metallic: Option<f32>,
    pub roughness: Option<f32>,
    pub map_kd: Option<MapRef>,
    pub map_bump: Option<MapRef>,
    pub map_ke: Option<MapRef>,
    pub map_d: Option<MapRef>,
    pub map_pr: Option<MapRef>,
    pub map_pm: Option<MapRef>,
}

impl MtlMaterial {
    fn new(name: String) -> Self {
        Self {
            name,
            dir: std::path::PathBuf::new(),
            kd: None,
            ke: None,
            d: None,
            tr: None,
            metallic: None,
            roughness: None,
            map_kd: None,
            map_bump: None,
            map_ke: None,
            map_d: None,
            map_pr: None,
            map_pm: None,
        }
    }
    /// IR base colour (rgba), metallic, roughness. Values are clamped to 0..1
    /// (`clamped` is set when that changed one).
    pub fn ir(&self, clamped: &mut bool) -> ([f32; 4], f32, f32) {
        let mut c = |v: f32| {
            let r = v.clamp(0.0, 1.0);
            if r != v {
                *clamped = true;
            }
            r
        };
        let kd = self.kd.unwrap_or([0.8, 0.8, 0.8]);
        let alpha = self.d.or(self.tr.map(|t| 1.0 - t)).unwrap_or(1.0);
        let col = [c(kd[0]), c(kd[1]), c(kd[2]), c(alpha)];
        let metallic = c(self.metallic.unwrap_or(0.0));
        let roughness = c(self.roughness.unwrap_or(0.5));
        (col, metallic, roughness)
    }
    /// IR emissive factor: `Ke`, or white when only a `map_Ke` exists (so
    /// the texture is visible), else black. Clamped to 0..1.
    pub fn emissive(&self, clamped: &mut bool) -> [f32; 3] {
        let ke = self.ke.unwrap_or(if self.map_ke.is_some() { [1.0; 3] } else { [0.0; 3] });
        ke.map(|v| {
            let r = v.clamp(0.0, 1.0);
            if r != v {
                *clamped = true;
            }
            r
        })
    }
}

/// Properties with no IR slot.
const DROPPED_PROPS: &[&str] = &[
    "ka",
    "ks",
    "ns",
    "ni",
    "illum",
    "tf",
    "sharpness",
    "ps",
    "pc",
    "pcr",
    "aniso",
    "anisor",
    "km",
    "tr_ior",
];
const UNKNOWN_MSG: &str = "unknown or misplaced (before any newmtl) MTL statements ignored";
const TEXTURES_MSG: &str = "texture map statements with no IR texture slot dropped (only map_Kd, map_Bump/bump/norm, map_Ke, map_d, map_Pr and map_Pm are imported)";
const OPTION_MSG: &str = "texture options with no IR equivalent ignored";

/// Texture statements.
fn is_texture(k: &str) -> bool {
    k.starts_with("map_") || matches!(k, "bump" | "disp" | "decal" | "refl" | "norm")
}

fn floats(rest: &str) -> Option<Vec<f32>> {
    rest.split_ascii_whitespace()
        .map(|t| t.parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect()
}

fn num(t: &str) -> Option<f32> {
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Parse the argument of a texture statement: options, then the file name
/// (the rest of the line, so names with spaces work). `Err` is a warning.
fn parse_map(rest: &str, tally: &mut Tally, assumed_normal: bool) -> Result<MapRef, String> {
    let toks: Vec<(usize, &str)> = {
        let mut v = Vec::new();
        let mut start = None;
        for (i, c) in rest.char_indices() {
            match (c.is_ascii_whitespace(), start) {
                (false, None) => start = Some(i),
                (true, Some(s)) => {
                    v.push((s, &rest[s..i]));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            v.push((s, &rest[s..]));
        }
        v
    };
    let mut m = MapRef { file: String::new(), bump_mult: None, xform: None, clamp: false, assumed_normal };
    let (mut offset, mut scale, mut have_xf) = ([0.0f32; 2], [1.0f32; 2], false);
    let mut i = 0;
    while i < toks.len() && toks[i].1.len() > 1 && toks[i].1.starts_with('-') && num(toks[i].1).is_none() {
        let opt = toks[i].1.to_ascii_lowercase();
        i += 1;
        match opt.as_str() {
            "-clamp" => match toks.get(i).map(|t| t.1.to_ascii_lowercase()) {
                Some(v) if v == "on" || v == "off" => {
                    m.clamp = v == "on";
                    i += 1;
                }
                _ => return Err("-clamp needs on or off".into()),
            },
            "-bm" => match toks.get(i).and_then(|t| num(t.1)) {
                Some(v) => {
                    m.bump_mult = Some(v);
                    i += 1;
                }
                None => return Err("-bm needs a number".into()),
            },
            "-o" | "-s" | "-t" => {
                let mut vals = Vec::new();
                while vals.len() < 3 && let Some(v) = toks.get(i).and_then(|t| num(t.1)) {
                    vals.push(v);
                    i += 1;
                }
                if vals.is_empty() {
                    return Err(format!("{opt} needs 1 to 3 numbers"));
                }
                match opt.as_str() {
                    "-o" => {
                        offset = [vals[0], vals.get(1).copied().unwrap_or(0.0)];
                        have_xf = true;
                    }
                    "-s" => {
                        scale = [vals[0], vals.get(1).copied().unwrap_or(1.0)];
                        have_xf = true;
                    }
                    _ => tally.keyword("OBJ_MAP_OPTION_IGNORED", RIG_CAT_DROPPED, RIG_SEV_LOW, OPTION_MSG, "-t"),
                }
            }
            other => {
                // Known options with a fixed number of arguments, then unknown ones (no arguments).
                let args = match other {
                    "-blendu" | "-blendv" | "-cc" | "-texres" | "-imfchan" | "-type" | "-boost" => 1,
                    "-mm" => 2,
                    _ => 0,
                };
                i = (i + args).min(toks.len());
                tally.keyword("OBJ_MAP_OPTION_IGNORED", RIG_CAT_DROPPED, RIG_SEV_LOW, OPTION_MSG, other);
            }
        }
    }
    let Some(&(at, _)) = toks.get(i) else {
        return Err("texture statement names no file".into());
    };
    m.file = rest[at..].trim().to_string();
    if have_xf {
        m.xform = Some((offset, scale));
    }
    Ok(m)
}

/// Parse one MTL library. Problems are reported as warnings (a bad material
/// value never fails the import); `lib` names the file in messages.
pub(crate) fn parse(
    bytes: &[u8],
    lib: &str,
    tally: &mut Tally,
    warnings: &mut Vec<String>,
) -> Vec<MtlMaterial> {
    let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes));
    let mut out: Vec<MtlMaterial> = Vec::new();
    let bad = |line: usize, what: &str, warnings: &mut Vec<String>| {
        if warnings.len() < 20 {
            warnings.push(format!("{lib}:{line}: {what}"));
        }
    };
    for (line, l) in logical_lines(&text) {
        let (kw, rest) = match l.split_once(|c: char| c.is_ascii_whitespace()) {
            Some((k, r)) => (k, r.trim()),
            None => (l.as_str(), ""),
        };
        let k = kw.to_ascii_lowercase();
        if k == "newmtl" {
            out.push(MtlMaterial::new(if rest.is_empty() {
                format!("material_{}", out.len())
            } else {
                rest.to_string()
            }));
            continue;
        }
        let Some(cur) = out.last_mut() else {
            tally.keyword(
                "OBJ_MTL_UNKNOWN_STATEMENT",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                UNKNOWN_MSG,
                kw,
            );
            continue;
        };
        match k.as_str() {
            "kd" | "ke" => {
                if rest.split_ascii_whitespace().next().is_some_and(|t| {
                    t.eq_ignore_ascii_case("spectral") || t.eq_ignore_ascii_case("xyz")
                }) {
                    tally.keyword(
                        "OBJ_MTL_PROPERTIES_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "MTL properties without an IR material slot dropped",
                        if k == "kd" { "Kd spectral/xyz" } else { "Ke spectral/xyz" },
                    );
                    continue;
                }
                let v = match floats(rest).as_deref() {
                    Some([g]) => Some([*g; 3]),
                    Some([r, g, b, ..]) => Some([*r, *g, *b]),
                    _ => None,
                };
                match v {
                    Some(v) if k == "kd" => cur.kd = Some(v),
                    Some(v) => cur.ke = Some(v),
                    None => bad(line, &format!("{kw} needs 1 or 3 finite numbers"), warnings),
                }
            }
            "d" | "tr" | "pm" | "pr" => {
                // `d -halo f` is a dissolve variant: keep the factor.
                let v = rest
                    .split_ascii_whitespace()
                    .rfind(|t| !t.starts_with('-') || t.parse::<f32>().is_ok());
                match v
                    .and_then(|t| t.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                {
                    Some(v) => match k.as_str() {
                        "d" => cur.d = Some(v),
                        "tr" => cur.tr = Some(v),
                        "pm" => cur.metallic = Some(v),
                        _ => cur.roughness = Some(v),
                    },
                    None => bad(line, &format!("{kw} needs a finite number"), warnings),
                }
            }
            "map_kd" | "map_bump" | "bump" | "norm" | "map_ke" | "map_d" | "map_pr" | "map_pm" => {
                match parse_map(rest, tally, matches!(k.as_str(), "map_bump" | "bump")) {
                    Ok(m) => {
                        let slot = match k.as_str() {
                            "map_kd" => &mut cur.map_kd,
                            "map_bump" | "bump" | "norm" => &mut cur.map_bump,
                            "map_ke" => &mut cur.map_ke,
                            "map_d" => &mut cur.map_d,
                            "map_pr" => &mut cur.map_pr,
                            _ => &mut cur.map_pm,
                        };
                        *slot = Some(m);
                    }
                    Err(why) => bad(line, &format!("{kw}: {why}"), warnings),
                }
            }
            k if is_texture(k) => tally.keyword(
                "OBJ_TEXTURES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                TEXTURES_MSG,
                kw,
            ),
            k if DROPPED_PROPS.contains(&k) => tally.keyword(
                "OBJ_MTL_PROPERTIES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_LOW,
                "MTL properties without an IR material slot dropped",
                kw,
            ),
            _ => tally.keyword(
                "OBJ_MTL_UNKNOWN_STATEMENT",
                RIG_CAT_WARNING,
                RIG_SEV_LOW,
                UNKNOWN_MSG,
                kw,
            ),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_colour_alpha_pbr_and_tallies_the_rest() {
        let src = b"# lib\nKa 1 1 1\nnewmtl red\nKd 1 0 0\nd 0.5\nNs 10\nmap_Ks red.png\nnewmtl grey\nKd 0.25\nTr 0.25\nPm 2\nPr 0.1\nfoo 1\nKd x y z\n";
        let mut t = Tally::default();
        let mut w = Vec::new();
        let m = parse(src, "a.mtl", &mut t, &mut w);
        assert_eq!(m.len(), 2);
        let mut clamped = false;
        assert_eq!(m[0].ir(&mut clamped), ([1.0, 0.0, 0.0, 0.5], 0.0, 0.5));
        assert!(!clamped);
        assert_eq!(m[1].ir(&mut clamped), ([0.25, 0.25, 0.25, 0.75], 1.0, 0.1));
        assert!(clamped, "Pm 2 clamped");
        for c in [
            "OBJ_MTL_PROPERTIES_DROPPED",
            "OBJ_TEXTURES_DROPPED",
            "OBJ_MTL_UNKNOWN_STATEMENT",
        ] {
            assert!(t.has(c), "{c}");
        }
        assert_eq!(
            t.notes["OBJ_MTL_UNKNOWN_STATEMENT"].count, 2,
            "Ka before newmtl + foo"
        );
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("a.mtl:14:"), "{w:?}");
    }

    #[test]
    fn map_options_and_names_with_spaces() {
        let src = b"newmtl m\nKe 0.5 0.25 0\nmap_Kd -o 0.5 0.25 -s 2 3 -clamp on -blendu off my tex.png\nmap_Bump -bm 0.75 n.png\nnorm -mm 0 1 -foo nn.png\nmap_d\nmap_Ke -clamp maybe e.png\n";
        let mut t = Tally::default();
        let mut w = Vec::new();
        let m = parse(src, "a.mtl", &mut t, &mut w);
        let kd = m[0].map_kd.as_ref().unwrap();
        assert_eq!(kd.file, "my tex.png");
        assert_eq!(kd.xform, Some(([0.5, 0.25], [2.0, 3.0])));
        assert!(kd.clamp);
        let b = m[0].map_bump.as_ref().unwrap();
        assert_eq!((b.file.as_str(), b.bump_mult, b.assumed_normal), ("nn.png", None, false), "norm replaced the bump map");
        assert_eq!(m[0].ke, Some([0.5, 0.25, 0.0]));
        assert!(m[0].map_d.is_none() && m[0].map_ke.is_none());
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(t.has("OBJ_MAP_OPTION_IGNORED"));
        let n = &t.notes["OBJ_MAP_OPTION_IGNORED"];
        assert!(n.keywords.contains("-blendu") && n.keywords.contains("-mm") && n.keywords.contains("-foo"));
    }
}
