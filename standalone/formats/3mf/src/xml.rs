//! XML helpers over quick-xml: the namespaces 3MF uses, attribute access
//! and the number grammar.

use quick_xml::XmlVersion;
use quick_xml::events::attributes::Attribute;
use quick_xml::name::{NamespaceResolver, QName, ResolveResult};

pub(crate) const NS_CORE: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
pub(crate) const NS_MATERIAL: &str = "http://schemas.microsoft.com/3dmanufacturing/material/2015/02";
pub(crate) const NS_PRODUCTION: &str = "http://schemas.microsoft.com/3dmanufacturing/production/2015/06";
pub(crate) const NS_BEAM: &str = "http://schemas.microsoft.com/3dmanufacturing/beamlattice/2017/02";
pub(crate) const NS_BEAM_BALLS: &str = "http://schemas.microsoft.com/3dmanufacturing/beamlattice/balls/2020/07";
pub(crate) const NS_SLICE: &str = "http://schemas.microsoft.com/3dmanufacturing/slice/2015/07";
pub(crate) const NS_TRIANGLE_SETS: &str = "http://schemas.microsoft.com/3dmanufacturing/trianglesets/2021/07";

/// The namespace of an element or attribute, classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ns {
    /// No namespace (unprefixed attribute, or element without a default).
    None,
    Core,
    Material,
    Production,
    Beam,
    Slice,
    TriangleSets,
    /// Any other bound namespace URI (vendor or unsupported extension).
    Other(String),
    /// A prefix that is not declared.
    Undeclared(String),
}

impl Ns {
    pub fn of_uri(uri: &[u8]) -> Self {
        match uri {
            u if u == NS_CORE.as_bytes() => Self::Core,
            u if u == NS_MATERIAL.as_bytes() => Self::Material,
            u if u == NS_PRODUCTION.as_bytes() => Self::Production,
            u if u == NS_BEAM.as_bytes() || u == NS_BEAM_BALLS.as_bytes() => Self::Beam,
            u if u == NS_SLICE.as_bytes() => Self::Slice,
            u if u == NS_TRIANGLE_SETS.as_bytes() => Self::TriangleSets,
            u => Self::Other(String::from_utf8_lossy(u).into_owned()),
        }
    }

    pub fn of(r: &ResolveResult<'_>) -> Self {
        match r {
            ResolveResult::Unbound => Self::None,
            ResolveResult::Bound(ns) => Self::of_uri(ns.0),
            ResolveResult::Unknown(p) => Self::Undeclared(String::from_utf8_lossy(p).into_owned()),
        }
    }

    /// Human-readable extension name, for reports.
    pub fn label(&self) -> String {
        match self {
            Self::None => "no namespace".into(),
            Self::Core => "3MF core".into(),
            Self::Material => "materials and properties extension".into(),
            Self::Production => "production extension".into(),
            Self::Beam => "beam lattice extension".into(),
            Self::Slice => "slice extension".into(),
            Self::TriangleSets => "triangle sets".into(),
            Self::Other(u) => format!("namespace {u}"),
            Self::Undeclared(p) => format!("undeclared prefix '{p}'"),
        }
    }
}

/// Namespace of a `prefix` in the current scope (for `requiredextensions`).
pub(crate) fn prefix_ns(res: &NamespaceResolver, prefix: &str) -> Ns {
    let q = format!("{prefix}:x");
    let (r, _) = res.resolve_element(QName(q.as_bytes()));
    Ns::of(&r)
}

/// Qualified name of an attribute as written (`prefix:local`).
pub(crate) fn qname(a: &Attribute<'_>) -> String {
    String::from_utf8_lossy(a.key.as_ref()).into_owned()
}

/// Normalised, unescaped attribute text.
pub(crate) fn text(a: &Attribute<'_>) -> Result<String, String> {
    a.normalized_value(XmlVersion::Implicit1_0).map(|c| c.into_owned()).map_err(|e| format!("bad attribute value: {e}"))
}

/// `xs:double`-like number (3MF ST_Number); finite only.
pub(crate) fn number(v: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(v).ok()?.trim_ascii();
    // Rust accepts "inf"/"nan"/"infinity", the 3MF grammar does not.
    if s.is_empty() || s.bytes().any(|b| b.is_ascii_alphabetic() && b != b'e' && b != b'E') {
        return None;
    }
    s.parse::<f64>().ok().filter(|f| f.is_finite())
}

/// Non-negative integer (ST_ResourceID / ST_ResourceIndex).
pub(crate) fn index(v: &[u8]) -> Option<u32> {
    let s = std::str::from_utf8(v).ok()?.trim_ascii();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

/// A 3MF `ST_Matrix3D`: 12 finite numbers, row-vector layout
/// `m00 m01 m02 m10 m11 m12 m20 m21 m22 m30 m31 m32`.
pub(crate) fn matrix(v: &[u8]) -> Option<[f64; 12]> {
    let s = std::str::from_utf8(v).ok()?;
    let mut m = [0.0; 12];
    let mut n = 0usize;
    for tok in s.split_ascii_whitespace() {
        if n == 12 {
            return None;
        }
        m[n] = number(tok.as_bytes())?;
        n += 1;
    }
    (n == 12).then_some(m)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn numbers_and_matrices() {
        assert_eq!(number(b" 1.5e3 "), Some(1500.0));
        assert_eq!(number(b"-0.25"), Some(-0.25));
        assert_eq!(number(b"inf"), None);
        assert_eq!(number(b"NaN"), None);
        assert_eq!(number(b"1e999"), None);
        assert_eq!(number(b""), None);
        assert_eq!(index(b"42"), Some(42));
        assert_eq!(index(b"-1"), None);
        assert_eq!(index(b"4294967296"), None);
        assert_eq!(matrix(b"1 0 0 0 1 0 0 0 1 10 20 30").unwrap()[9..], [10.0, 20.0, 30.0]);
        assert!(matrix(b"1 0 0 0 1 0 0 0 1 10 20").is_none());
        assert!(matrix(b"1 0 0 0 1 0 0 0 1 10 20 30 40").is_none());
        assert!(matrix(b"1 0 0 0 1 0 0 0 1 10 20 x").is_none());
    }
}
