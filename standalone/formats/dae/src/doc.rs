//! Document-level helpers: the id index, URL fragments, number lists and
//! `<source>`/`<accessor>` data with every range checked up front.

use crate::xml::Dom;
use bw_math::Mat4;
use std::collections::HashMap;

/// Values in one array (floats, ints or names) at most.
pub(crate) const MAX_ARRAY_VALUES: usize = 1 << 27;

pub(crate) struct Doc {
    pub dom: Dom,
    ids: HashMap<String, usize>,
    /// Ids declared more than once (the first declaration wins).
    pub duplicate_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlErr {
    /// Not a same-document `#fragment` (external files are not followed).
    External,
    /// `#id` that names no element.
    Missing,
}

impl Doc {
    pub fn new(dom: Dom) -> Self {
        let mut ids = HashMap::new();
        let mut duplicate_ids = Vec::new();
        for (i, e) in dom.elems.iter().enumerate() {
            if let Some((_, id)) = e.attrs.iter().find(|(k, _)| k == "id") {
                if ids.contains_key(id) {
                    duplicate_ids.push(id.clone());
                } else {
                    ids.insert(id.clone(), i);
                }
            }
        }
        Self {
            dom,
            ids,
            duplicate_ids,
        }
    }

    pub fn by_id(&self, id: &str) -> Option<usize> {
        self.ids.get(id).copied()
    }

    /// Resolve a `url`/`source` attribute value.
    pub fn url(&self, url: &str) -> Result<usize, UrlErr> {
        let url = url.trim();
        match url.strip_prefix('#') {
            Some(id) if !id.is_empty() => self.by_id(id).ok_or(UrlErr::Missing),
            _ => Err(UrlErr::External),
        }
    }

    /// The element's `name`, else its `id`, else `fallback`.
    pub fn label(&self, e: usize, fallback: impl FnOnce() -> String) -> String {
        let d = &self.dom;
        d.attr(e, "name")
            .filter(|s| !s.is_empty())
            .or_else(|| d.attr(e, "id").filter(|s| !s.is_empty()))
            .map_or_else(fallback, str::to_string)
    }
}

// ------------------------------------------------------------------ numbers

pub(crate) fn floats(s: &str) -> Result<Vec<f64>, String> {
    let mut out = Vec::with_capacity((s.len() / 4).min(1 << 16));
    for tok in s.split_ascii_whitespace() {
        if out.len() >= MAX_ARRAY_VALUES {
            return Err(format!("more than {MAX_ARRAY_VALUES} values in one list"));
        }
        out.push(
            tok.parse::<f64>()
                .map_err(|_| format!("'{}' is not a number", short(tok)))?,
        );
    }
    Ok(out)
}

pub(crate) fn ints(s: &str) -> Result<Vec<i64>, String> {
    let mut out = Vec::with_capacity((s.len() / 2).min(1 << 16));
    for tok in s.split_ascii_whitespace() {
        if out.len() >= MAX_ARRAY_VALUES {
            return Err(format!("more than {MAX_ARRAY_VALUES} values in one list"));
        }
        out.push(
            tok.parse::<i64>()
                .map_err(|_| format!("'{}' is not an integer", short(tok)))?,
        );
    }
    Ok(out)
}

/// Non-negative integers that fit in `u32`.
pub(crate) fn uints(s: &str) -> Result<Vec<u32>, String> {
    ints(s)?
        .into_iter()
        .map(|v| u32::try_from(v).map_err(|_| format!("index {v} is negative or too large")))
        .collect()
}

pub(crate) fn names(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for tok in s.split_ascii_whitespace() {
        if out.len() >= MAX_ARRAY_VALUES {
            return Err(format!("more than {MAX_ARRAY_VALUES} names in one list"));
        }
        out.push(tok.to_string());
    }
    Ok(out)
}

fn short(t: &str) -> String {
    t.chars().take(32).collect()
}

/// COLLADA matrices are written row-major; `Mat4` is column-major.
pub(crate) fn mat_from_row_major(v: &[f64]) -> Mat4 {
    let mut m = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            m[c * 4 + r] = v[r * 4 + c];
        }
    }
    m
}

/// Parse an optional numeric attribute.
pub(crate) fn attr_usize(d: &Dom, e: usize, key: &str) -> Result<Option<usize>, String> {
    match d.attr(e, key) {
        None => Ok(None),
        Some(v) => v.trim().parse::<usize>().map(Some).map_err(|_| {
            format!(
                "<{}> {key}=\"{}\" is not a non-negative integer",
                d.name(e),
                short(v)
            )
        }),
    }
}

// ------------------------------------------------------------------ sources

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Array {
    Float(Vec<f64>),
    Name(Vec<String>),
    Int(Vec<i64>),
    /// An array kind whose values are not needed (bool, token, SIDREF); its
    /// element name and value count are kept for reporting.
    Other(String, usize),
}

impl Array {
    fn len(&self) -> usize {
        match self {
            Array::Float(v) => v.len(),
            Array::Name(v) => v.len(),
            Array::Int(v) => v.len(),
            Array::Other(_, n) => *n,
        }
    }
}

/// One `<source>` with a validated accessor.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Source {
    pub id: String,
    pub array: Array,
    pub count: usize,
    pub stride: usize,
    pub offset: usize,
    /// Array positions (within one stride) of the named params, in order.
    pub picks: Vec<usize>,
    /// The single param is a `float4x4`.
    pub matrix: bool,
    /// The array holds more values than its `count` attribute declares
    /// (fewer is an error).
    pub extra_values: bool,
}

const ARRAYS: [&str; 7] = [
    "float_array",
    "Name_array",
    "IDREF_array",
    "int_array",
    "bool_array",
    "SIDREF_array",
    "token_array",
];

fn load_array(doc: &Doc, a: usize) -> Result<(Array, bool), String> {
    let d = &doc.dom;
    let kind = d.name(a);
    let text = d.text(a);
    let arr = match kind {
        "float_array" => Array::Float(floats(text)?),
        "Name_array" | "IDREF_array" => Array::Name(names(text)?),
        "int_array" => Array::Int(ints(text)?),
        _ => Array::Other(kind.to_string(), names(text)?.len()),
    };
    let mut extra = false;
    if let Some(n) = attr_usize(d, a, "count")? {
        if arr.len() < n {
            return Err(format!(
                "<{kind} id=\"{}\"> declares {n} values but has {}",
                d.attr(a, "id").unwrap_or(""),
                arr.len()
            ));
        }
        extra = arr.len() > n;
    }
    if let Array::Float(v) = &arr
        && v.iter().any(|x| !x.is_finite())
    {
        return Err(format!(
            "<{kind} id=\"{}\"> has a non-finite value",
            d.attr(a, "id").unwrap_or("")
        ));
    }
    Ok((arr, extra))
}

impl Source {
    pub fn load(doc: &Doc, s: usize) -> Result<Source, String> {
        let d = &doc.dom;
        let id = d.attr(s, "id").unwrap_or("").to_string();
        let what = || format!("<source id=\"{id}\">");
        let local = d.children(s).find(|&c| ARRAYS.contains(&d.name(c)));
        let acc = d.path(s, &["technique_common", "accessor"]);
        let arr_el = match acc.and_then(|a| d.attr(a, "source")) {
            Some(url) => match doc.url(url) {
                Ok(a) if ARRAYS.contains(&d.name(a)) => a,
                _ => local.ok_or_else(|| {
                    format!("{}: accessor source '{url}' is not an array", what())
                })?,
            },
            None => local.ok_or_else(|| format!("{} has no data array", what()))?,
        };
        let (array, extra_values) = load_array(doc, arr_el)?;
        let len = array.len();
        let Some(acc) = acc else {
            return Ok(Source {
                id,
                array,
                count: len,
                stride: 1,
                offset: 0,
                picks: vec![0],
                matrix: false,
                extra_values,
            });
        };
        let count = attr_usize(d, acc, "count")?
            .ok_or_else(|| format!("{}: accessor has no count", what()))?;
        let stride = attr_usize(d, acc, "stride")?.unwrap_or(1);
        let offset = attr_usize(d, acc, "offset")?.unwrap_or(0);
        if stride == 0 {
            return Err(format!("{}: accessor stride is 0", what()));
        }
        let params: Vec<usize> = d.children_named(acc, "param").collect();
        let named: Vec<usize> = (0..params.len())
            .filter(|&k| d.attr(params[k], "name").is_some_and(|n| !n.is_empty()))
            .collect();
        let picks: Vec<usize> = if params.is_empty() {
            (0..stride).collect()
        } else if named.is_empty() {
            (0..params.len()).collect()
        } else {
            named
        };
        let matrix =
            params.len() == 1 && d.attr(params[0], "type").is_some_and(|t| t == "float4x4");
        let extent = if matrix {
            16
        } else {
            picks.iter().max().map_or(1, |m| m + 1)
        };
        if extent > stride {
            return Err(format!(
                "{}: accessor params need {extent} values per element but stride is {stride}",
                what()
            ));
        }
        if count > 0 {
            let last = (count - 1)
                .checked_mul(stride)
                .and_then(|x| x.checked_add(offset))
                .and_then(|x| x.checked_add(extent));
            if last.is_none_or(|l| l > len) {
                return Err(format!(
                    "{}: accessor reads {count} element(s) of stride {stride} past the {len} values of its array",
                    what()
                ));
            }
        }
        Ok(Source {
            id,
            array,
            count,
            stride,
            offset,
            picks,
            matrix,
            extra_values,
        })
    }

    /// Named components per element.
    pub fn comps(&self) -> usize {
        self.picks.len()
    }

    /// Component `c` of element `i` (0.0 when the source has fewer
    /// components or is not a float source). `i < count` is checked by the
    /// caller.
    pub fn float(&self, i: usize, c: usize) -> f64 {
        let (Array::Float(v), Some(&p)) = (&self.array, self.picks.get(c)) else {
            return 0.0;
        };
        v.get(self.offset + i * self.stride + p)
            .copied()
            .unwrap_or(0.0)
    }

    pub fn name(&self, i: usize) -> Option<&str> {
        let Array::Name(v) = &self.array else {
            return None;
        };
        let p = *self.picks.first()?;
        v.get(self.offset + i.checked_mul(self.stride)? + p)
            .map(String::as_str)
    }

    /// Element `i` of a `float4x4` source (16 row-major floats).
    pub fn matrix(&self, i: usize) -> Option<Mat4> {
        let Array::Float(v) = &self.array else {
            return None;
        };
        let at = self.offset.checked_add(i.checked_mul(self.stride)?)?;
        v.get(at..at.checked_add(16)?).map(mat_from_row_major)
    }

    pub fn is_float(&self) -> bool {
        matches!(self.array, Array::Float(_))
    }
}

/// One `<input>` of a primitive, `<vertices>`, `<joints>` or `<vertex_weights>`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Input {
    pub semantic: String,
    pub source: String,
    pub offset: usize,
    pub set: Option<u32>,
}

pub(crate) fn inputs(d: &Dom, e: usize) -> Result<Vec<Input>, String> {
    let mut out = Vec::new();
    for i in d.children_named(e, "input") {
        let semantic = d
            .attr(i, "semantic")
            .ok_or_else(|| format!("<{}> has an <input> without semantic", d.name(e)))?
            .to_string();
        let source = d
            .attr(i, "source")
            .ok_or_else(|| format!("<{}> input {semantic} has no source", d.name(e)))?
            .to_string();
        let offset = attr_usize(d, i, "offset")?.unwrap_or(0);
        if offset > 1 << 16 {
            return Err(format!(
                "<{}> input {semantic} offset {offset} is unreasonably large",
                d.name(e)
            ));
        }
        let set = match d.attr(i, "set") {
            None => None,
            Some(v) => Some(v.trim().parse::<u32>().map_err(|_| {
                format!(
                    "<{}> input {semantic} set=\"{}\" is invalid",
                    d.name(e),
                    short(v)
                )
            })?),
        };
        out.push(Input {
            semantic,
            source,
            offset,
            set,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::{LIMITS, parse};

    fn doc(s: &str) -> Doc {
        Doc::new(parse(s, &LIMITS).unwrap())
    }

    #[test]
    fn accessor_picks_named_params_and_checks_ranges() {
        let d = doc(
            "<source id='s'><float_array id='a' count='8'>0 1 2 3 4 5 6 7</float_array><technique_common>\
             <accessor source='#a' count='2' stride='4' offset='0'><param name='X' type='float'/><param type='float'/><param name='Z' type='float'/></accessor>\
             </technique_common></source>",
        );
        let s = Source::load(&d, 0).unwrap();
        assert_eq!((s.count, s.stride, s.comps()), (2, 4, 2));
        assert_eq!((s.float(1, 0), s.float(1, 1)), (4.0, 6.0));
        assert_eq!(d.url("#a"), Ok(1));
        assert_eq!(d.url("#zz"), Err(UrlErr::Missing));
        assert_eq!(d.url("file.dae#a"), Err(UrlErr::External));

        let bad = doc(
            "<source id='s'><float_array id='a' count='3'>0 1 2</float_array><technique_common><accessor source='#a' count='2' stride='3'><param name='X'/></accessor></technique_common></source>",
        );
        assert!(Source::load(&bad, 0).unwrap_err().contains("past"));
        let short =
            doc("<source id='s'><float_array id='a' count='9'>0 1 2</float_array></source>");
        assert!(Source::load(&short, 0).unwrap_err().contains("declares 9"));
        let huge = doc(
            "<source id='s'><float_array id='a' count='3'>0 1 2</float_array><technique_common><accessor source='#a' count='18446744073709551615' stride='3'><param name='X'/></accessor></technique_common></source>",
        );
        assert!(Source::load(&huge, 0).is_err());
        assert!(floats("1 2 x").is_err());
        assert!(uints("1 -2").is_err());
    }

    #[test]
    fn matrices_are_transposed_from_row_major() {
        let m = mat_from_row_major(&[
            1.0, 0.0, 0.0, 5.0, 0.0, 1.0, 0.0, 6.0, 0.0, 0.0, 1.0, 7.0, 0.0, 0.0, 0.0, 1.0,
        ]);
        assert_eq!([m[12], m[13], m[14]], [5.0, 6.0, 7.0]);
    }
}
