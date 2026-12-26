//! SDNA: the file's own description of every struct it stores (ADR-0068).
//!
//! The `DNA1` block holds `SDNA`, then `NAME` (count, NUL-terminated field
//! names such as `*next`, `name[64]`, `(*func)()`), `TYPE` (count, type
//! names), `TLEN` (one `u16` size per type) and `STRC` (count, then per
//! struct: `u16` type index, `u16` field count, and per field `u16` type,
//! `u16` name). Each section after `NAME` starts on a 4-byte boundary
//! relative to the start of the block. Field offsets are the running sum of
//! the field sizes (pointers take the file's pointer size, arrays multiply).
//! Everything else in the reader looks fields up by name through this
//! table, so struct layout changes between Blender versions need no code.

use crate::file::{Endian, Error, corrupt};
use std::collections::HashMap;

/// Upper bounds that keep a corrupt `DNA1` block from allocating much.
const MAX_ENTRIES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Bare name (`next`, `name`, `func`).
    pub name: String,
    pub type_name: String,
    pub offset: usize,
    /// Total size in bytes (all array elements).
    pub size: usize,
    /// Pointer depth (`*x` = 1, `**x` = 2; function pointers count as 1).
    pub ptr: u8,
    /// Product of the array dimensions (1 when not an array).
    pub count: usize,
    /// Type index (for embedded structs).
    pub type_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Struct {
    pub name: String,
    pub size: usize,
    pub fields: Vec<Field>,
    by_name: HashMap<String, usize>,
}

impl Struct {
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.by_name.get(name).map(|&i| &self.fields[i])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sdna {
    pub types: Vec<String>,
    pub tlen: Vec<usize>,
    pub structs: Vec<Struct>,
    /// Struct index by type index.
    pub struct_of_type: HashMap<usize, usize>,
    by_name: HashMap<String, usize>,
}

/// (bare name, pointer depth, element count) of a DNA field name.
fn parse_name(n: &str) -> (String, u8, usize) {
    let func = n.starts_with("(*");
    let ptr = if func { 1 } else { n.bytes().take_while(|&c| c == b'*').count() as u8 };
    let body = n.trim_start_matches(['(', '*']);
    let bare: String = body.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    let mut count = 1usize;
    if !func {
        let mut rest = &body[bare.len()..];
        while let Some(s) = rest.strip_prefix('[') {
            let Some(end) = s.find(']') else { break };
            count = count.saturating_mul(s[..end].trim().parse::<usize>().unwrap_or(1));
            rest = &s[end + 1..];
        }
    }
    (bare, ptr, count)
}

impl Sdna {
    pub fn parse(d: &[u8], e: Endian, ptr_size: usize) -> Result<Sdna, Error> {
        let base = 0usize;
        let mut at = 0usize;
        let tag = |at: &mut usize, t: &[u8; 4]| -> Result<(), Error> {
            if d.get(*at..*at + 4) != Some(&t[..]) {
                return corrupt(format!("SDNA: '{}' section missing", String::from_utf8_lossy(t)));
            }
            *at += 4;
            Ok(())
        };
        let count = |at: &mut usize| -> Result<usize, Error> {
            let n = e.u32(d, *at).ok_or_else(|| Error::Corrupt("SDNA truncated".into()))? as usize;
            *at += 4;
            if n > MAX_ENTRIES {
                return corrupt("SDNA: implausible entry count");
            }
            Ok(n)
        };
        let strings = |at: &mut usize, n: usize| -> Result<Vec<String>, Error> {
            let mut v = Vec::with_capacity(n.min(65536));
            for _ in 0..n {
                let rest = d.get(*at..).unwrap_or(&[]);
                let len = rest.iter().position(|&c| c == 0).ok_or_else(|| Error::Corrupt("SDNA: unterminated name".into()))?;
                v.push(String::from_utf8_lossy(&rest[..len]).into_owned());
                *at += len + 1;
            }
            Ok(v)
        };
        let align = |at: &mut usize| *at = base + (*at - base).div_ceil(4) * 4;
        tag(&mut at, b"SDNA")?;
        tag(&mut at, b"NAME")?;
        let n = count(&mut at)?;
        let names = strings(&mut at, n)?;
        align(&mut at);
        tag(&mut at, b"TYPE")?;
        let n = count(&mut at)?;
        let types = strings(&mut at, n)?;
        align(&mut at);
        tag(&mut at, b"TLEN")?;
        let mut tlen = Vec::with_capacity(types.len());
        for i in 0..types.len() {
            tlen.push(e.u16(d, at + 2 * i).ok_or_else(|| Error::Corrupt("SDNA: TLEN truncated".into()))? as usize);
        }
        at += 2 * types.len();
        align(&mut at);
        tag(&mut at, b"STRC")?;
        let n = count(&mut at)?;
        let mut raw: Vec<(usize, Vec<(usize, usize)>)> = Vec::with_capacity(n.min(65536));
        for _ in 0..n {
            let ty = e.u16(d, at).ok_or_else(|| Error::Corrupt("SDNA: STRC truncated".into()))? as usize;
            let nf = e.u16(d, at + 2).ok_or_else(|| Error::Corrupt("SDNA: STRC truncated".into()))? as usize;
            at += 4;
            let mut fields = Vec::with_capacity(nf);
            for _ in 0..nf {
                let t = e.u16(d, at).ok_or_else(|| Error::Corrupt("SDNA: STRC truncated".into()))? as usize;
                let nm = e.u16(d, at + 2).ok_or_else(|| Error::Corrupt("SDNA: STRC truncated".into()))? as usize;
                if t >= types.len() || nm >= names.len() {
                    return corrupt("SDNA: field index out of range");
                }
                fields.push((t, nm));
                at += 4;
            }
            if ty >= types.len() {
                return corrupt("SDNA: struct type out of range");
            }
            raw.push((ty, fields));
        }
        let mut structs = Vec::with_capacity(raw.len());
        let mut struct_of_type = HashMap::new();
        let mut by_name = HashMap::new();
        for (i, (ty, fs)) in raw.iter().enumerate() {
            let mut fields = Vec::with_capacity(fs.len());
            let mut fmap = HashMap::new();
            let mut off = 0usize;
            for &(t, nm) in fs {
                let (bare, ptr, cnt) = parse_name(&names[nm]);
                let elem = if ptr > 0 { ptr_size } else { tlen[t] };
                let size = elem.saturating_mul(cnt);
                fmap.entry(bare.clone()).or_insert(fields.len());
                fields.push(Field { name: bare, type_name: types[t].clone(), offset: off, size, ptr, count: cnt, type_index: t });
                off = off.saturating_add(size);
            }
            struct_of_type.insert(*ty, i);
            by_name.entry(types[*ty].clone()).or_insert(i);
            structs.push(Struct { name: types[*ty].clone(), size: tlen[*ty], fields, by_name: fmap });
        }
        Ok(Sdna { types, tlen, structs, struct_of_type, by_name })
    }

    pub fn index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }
    pub fn get(&self, name: &str) -> Option<&Struct> {
        self.index(name).map(|i| &self.structs[i])
    }
    /// The struct embedded by `f` (a non-pointer field of struct type).
    pub fn embedded(&self, f: &Field) -> Option<usize> {
        if f.ptr > 0 { None } else { self.struct_of_type.get(&f.type_index).copied() }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_name;

    #[test]
    fn field_names() {
        assert_eq!(parse_name("*next"), ("next".into(), 1, 1));
        assert_eq!(parse_name("**mat"), ("mat".into(), 2, 1));
        assert_eq!(parse_name("name[64]"), ("name".into(), 0, 64));
        assert_eq!(parse_name("parentinv[4][4]"), ("parentinv".into(), 0, 16));
        assert_eq!(parse_name("(*vert_coords_prev)()"), ("vert_coords_prev".into(), 1, 1));
        assert_eq!(parse_name("(*vert_coords_prev)[3]"), ("vert_coords_prev".into(), 1, 1));
        assert_eq!(parse_name("totvert"), ("totvert".into(), 0, 1));
    }
}
