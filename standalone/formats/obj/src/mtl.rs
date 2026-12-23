//! MTL material library parsing (`newmtl`, `Kd`, `d`, `Tr`, `Pm`, `Pr`).
//! Everything else is tallied as dropped or unknown.

use crate::parse::logical_lines;
use crate::tally::Tally;
use bw_plugin_abi::*;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MtlMaterial {
    pub name: String,
    pub kd: Option<[f32; 3]>,
    /// Dissolve (alpha).
    pub d: Option<f32>,
    /// Transparency (1 - alpha).
    pub tr: Option<f32>,
    pub metallic: Option<f32>,
    pub roughness: Option<f32>,
}

impl MtlMaterial {
    fn new(name: String) -> Self {
        Self {
            name,
            kd: None,
            d: None,
            tr: None,
            metallic: None,
            roughness: None,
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
}

/// Properties with no IR slot (ABI v1 materials are base colour + metallic + roughness).
const DROPPED_PROPS: &[&str] = &[
    "ka",
    "ks",
    "ke",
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

/// Texture statements (ABI v1 materials have no texture slots).
fn is_texture(k: &str) -> bool {
    k.starts_with("map_") || matches!(k, "bump" | "disp" | "decal" | "refl" | "norm")
}

fn floats(rest: &str) -> Option<Vec<f32>> {
    rest.split_ascii_whitespace()
        .map(|t| t.parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect()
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
            "kd" => {
                if rest.split_ascii_whitespace().next().is_some_and(|t| {
                    t.eq_ignore_ascii_case("spectral") || t.eq_ignore_ascii_case("xyz")
                }) {
                    tally.keyword(
                        "OBJ_MTL_PROPERTIES_DROPPED",
                        RIG_CAT_DROPPED,
                        RIG_SEV_LOW,
                        "MTL properties without an IR material slot dropped",
                        "Kd spectral/xyz",
                    );
                    continue;
                }
                match floats(rest).as_deref() {
                    Some([g]) => cur.kd = Some([*g; 3]),
                    Some([r, g, b, ..]) => cur.kd = Some([*r, *g, *b]),
                    _ => bad(line, "Kd needs 1 or 3 finite numbers", warnings),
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
            k if is_texture(k) => tally.keyword(
                "OBJ_TEXTURES_DROPPED",
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "texture maps not imported (ABI v1 materials have no texture slots)",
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
        let src = b"# lib\nKa 1 1 1\nnewmtl red\nKd 1 0 0\nd 0.5\nNs 10\nmap_Kd red.png\nnewmtl grey\nKd 0.25\nTr 0.25\nPm 2\nPr 0.1\nfoo 1\nKd x y z\n";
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
}
