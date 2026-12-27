//! Crate file → [`Layer`] (ADR-0075).
//!
//! Layout (observed in OpenUSD 26.08 output, versions 0.4.0 to 0.13.0):
//! an 88-byte bootstrap (`PXR-USDC`, version bytes, table-of-contents
//! offset), the value data, then six sections named in the TOC: TOKENS
//! (count, sizes, one LZ4 block of NUL-separated text), STRINGS (token
//! indices), FIELDS (token indices plus 64-bit value reps), FIELDSETS
//! (field indices, each set ended by `!0`), PATHS (a pre-order tree of
//! path index, element token and sibling jump) and SPECS (path, field set
//! and spec type). A value rep holds flags (array, inlined, compressed),
//! a type id and a 48-bit payload: the value itself when inlined,
//! otherwise a file offset.
//!
//! Every count is checked against the bytes that remain and every offset
//! with checked arithmetic; decoded data has an overall budget, so broken
//! input fails with an error, never a panic or an unbounded allocation.
//! Value types the reader does not know are skipped and listed in
//! [`Parsed::notes`]; nothing is dropped silently.

use super::codec::{decode_ints, decompress, encoded_size};
use super::{MAGIC, half_to_f32, ty};
use crate::usda::{DictEntry, Layer, MAX_DEPTH, Meta, Prim, Prop, Spec, Value, VariantSet};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Oldest Crate version read: 0.4.0 introduced compressed structural
/// sections; older files are reported, not guessed at.
pub const MIN_VERSION: (u8, u8, u8) = (0, 4, 0);
/// Newest Crate version verified (written by OpenUSD 26.08).
pub const MAX_VERSION: (u8, u8, u8) = (0, 13, 0);

/// A parsed layer plus what could not be read.
pub struct Parsed {
    pub layer: Layer,
    pub version: (u8, u8, u8),
    /// One line per kind of unread data (deduplicated, with counts).
    pub notes: Vec<String>,
}

const BOOTSTRAP: usize = 88;

// Spec types (SdfSpecType), verified against pxr output.
const SPEC_ATTRIBUTE: u32 = 1;
const SPEC_PRIM: u32 = 6;
const SPEC_PSEUDO_ROOT: u32 = 7;
const SPEC_RELATIONSHIP: u32 = 8;
const SPEC_VARIANT: u32 = 10;
const SPEC_VARIANT_SET: u32 = 11;

// List-op header bits.
const LO_EXPLICIT: u8 = 1;
const LO_HAS_EXPLICIT: u8 = 2;
const LO_HAS_ADDED: u8 = 4;
const LO_HAS_DELETED: u8 = 8;
const LO_HAS_ORDERED: u8 = 16;
const LO_HAS_PREPENDED: u8 = 32;
const LO_HAS_APPENDED: u8 = 64;

#[derive(Clone, Copy)]
struct Rep(u64);

impl Rep {
    fn is_array(self) -> bool {
        self.0 >> 63 & 1 == 1
    }
    fn is_inlined(self) -> bool {
        self.0 >> 62 & 1 == 1
    }
    fn is_compressed(self) -> bool {
        self.0 >> 61 & 1 == 1
    }
    fn ty(self) -> u8 {
        (self.0 >> 48) as u8
    }
    fn payload(self) -> u64 {
        self.0 & 0xFFFF_FFFF_FFFF
    }
}

/// Why a value was not decoded.
enum Fail {
    /// A known-unknown: skip the field and note it.
    Unsupported(String),
    /// Broken file: stop.
    Corrupt(String),
}

type R<T> = Result<T, Fail>;

fn corrupt<T>(m: impl Into<String>) -> R<T> {
    Err(Fail::Corrupt(m.into()))
}

/// A bounds-checked little-endian cursor.
#[derive(Clone, Copy)]
struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn at(b: &'a [u8], p: u64) -> R<Self> {
        match usize::try_from(p) {
            Ok(p) if p <= b.len() => Ok(Cur { b, p }),
            _ => corrupt(format!("offset {p} is outside the file")),
        }
    }
    fn left(&self) -> usize {
        self.b.len() - self.p
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if n > self.left() {
            return corrupt(format!("{n} bytes needed at offset {}, {} left", self.p, self.left()));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> R<[u8; N]> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
    fn u8(&mut self) -> R<u8> {
        Ok(self.arr::<1>()?[0])
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> R<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn i64(&mut self) -> R<i64> {
        Ok(i64::from_le_bytes(self.arr()?))
    }
    fn f64(&mut self) -> R<f64> {
        Ok(f64::from_le_bytes(self.arr()?))
    }
    /// A count of items at least `min_bytes` long each that must fit in the
    /// rest of the file.
    fn count(&mut self, min_bytes: usize) -> R<usize> {
        let n = self.u64()?;
        let fits = usize::try_from(n).ok().filter(|&n| n.checked_mul(min_bytes.max(1)).is_some_and(|b| b <= self.left()));
        match fits {
            Some(n) => Ok(n),
            None => corrupt(format!("count {n} at offset {} does not fit in the file", self.p - 8)),
        }
    }
    /// Jump to `base + off` (a Crate relative offset).
    fn jump(&mut self, base: usize, off: i64) -> R<()> {
        match i64::try_from(base).ok().and_then(|b| b.checked_add(off)).and_then(|t| usize::try_from(t).ok()) {
            Some(t) if t <= self.b.len() => {
                self.p = t;
                Ok(())
            }
            _ => corrupt(format!("relative offset {off} from {base} leaves the file")),
        }
    }
}

struct File<'a> {
    b: &'a [u8],
    ver: (u8, u8, u8),
    tokens: Vec<String>,
    strings: Vec<u32>,
    paths: Vec<String>,
    /// Decoded scalars left in the budget.
    budget: std::cell::Cell<usize>,
}

impl<'a> File<'a> {
    fn spend(&self, n: usize) -> R<()> {
        let left = self.budget.get();
        if n > left {
            return corrupt("the file decodes to more data than the reader's limit");
        }
        self.budget.set(left - n);
        Ok(())
    }
    fn token(&self, i: u64) -> R<&str> {
        match usize::try_from(i).ok().and_then(|i| self.tokens.get(i)) {
            Some(t) => Ok(t),
            None => corrupt(format!("token index {i} out of range")),
        }
    }
    fn string(&self, i: u64) -> R<&str> {
        match usize::try_from(i).ok().and_then(|i| self.strings.get(i)) {
            Some(&t) => self.token(u64::from(t)),
            None => corrupt(format!("string index {i} out of range")),
        }
    }
    fn path(&self, i: u64) -> R<&str> {
        match usize::try_from(i).ok().and_then(|i| self.paths.get(i)) {
            Some(p) => Ok(p),
            None => corrupt(format!("path index {i} out of range")),
        }
    }

    /// Compressed integers: `u64` compressed size, then the block.
    fn cints(&self, c: &mut Cur, n: usize, wide: bool) -> R<Vec<i64>> {
        let size = usize::try_from(c.u64()?).map_err(|_| Fail::Corrupt("compressed size overflows".into()))?;
        let src = c.take(size)?;
        let raw = decompress(src, encoded_size(n, wide)).map_err(Fail::Corrupt)?;
        // Each value needs at least two bits of codes.
        if n > raw.len().saturating_mul(4) {
            return corrupt(format!("{n} integers cannot fit in {} decoded bytes", raw.len()));
        }
        self.spend(n)?;
        decode_ints(&raw, n, wide).map_err(Fail::Corrupt)
    }

    // ------------------------------------------------------------ values

    fn value(&self, rep: Rep, depth: usize) -> R<Value> {
        if depth > MAX_DEPTH {
            return corrupt("values nest too deeply");
        }
        let t = rep.ty();
        if rep.is_array() {
            return self.array(rep);
        }
        if rep.is_inlined() {
            return self.inlined(rep);
        }
        let mut c = Cur::at(self.b, rep.payload())?;
        self.spend(1)?;
        Ok(match t {
            ty::INT64 => Value::Num(c.i64()? as f64, true),
            ty::UINT64 => Value::Num(c.u64()? as f64, true),
            ty::DOUBLE | ty::TIME_CODE => Value::Num(c.f64()?, false),
            ty::MATRIX2D | ty::MATRIX3D | ty::MATRIX4D => self.scalar_elem(&mut c, t)?,
            ty::QUATD | ty::QUATF | ty::QUATH => self.scalar_elem(&mut c, t)?,
            t if ty::vec_shape(t).is_some() => self.scalar_elem(&mut c, t)?,
            ty::DICTIONARY => self.dict(&mut c, depth)?,
            ty::TOKEN_VECTOR => {
                let n = c.count(4)?;
                self.spend(n)?;
                Value::List((0..n).map(|_| Ok(Value::Str(self.token(u64::from(c.u32()?))?.to_string()))).collect::<R<_>>()?)
            }
            ty::STRING_VECTOR => {
                let n = c.count(4)?;
                self.spend(n)?;
                Value::List((0..n).map(|_| Ok(Value::Str(self.string(u64::from(c.u32()?))?.to_string()))).collect::<R<_>>()?)
            }
            ty::DOUBLE_VECTOR => {
                let n = c.count(8)?;
                self.spend(n)?;
                Value::List((0..n).map(|_| Ok(Value::Num(c.f64()?, false))).collect::<R<_>>()?)
            }
            ty::LAYER_OFFSET_VECTOR => {
                let n = c.count(16)?;
                self.spend(n)?;
                Value::List((0..n).map(|_| Ok(Value::Tuple(vec![Value::Num(c.f64()?, false), Value::Num(c.f64()?, false)]))).collect::<R<_>>()?)
            }
            ty::VARIANT_SELECTION_MAP => {
                let n = c.count(8)?;
                self.spend(n)?;
                let mut es = Vec::with_capacity(n);
                for _ in 0..n {
                    let key = self.string(u64::from(c.u32()?))?.to_string();
                    let v = self.string(u64::from(c.u32()?))?.to_string();
                    es.push(DictEntry { ty: "string".into(), key, value: Value::Str(v) });
                }
                Value::Dict(es)
            }
            t => return Err(Fail::Unsupported(format!("value type {t} (out of line)"))),
        })
    }

    fn inlined(&self, rep: Rep) -> R<Value> {
        let p = rep.payload();
        let b = p.to_le_bytes();
        Ok(match rep.ty() {
            ty::BOOL => Value::Ident(if p != 0 { "true" } else { "false" }.into()),
            ty::UCHAR => Value::Num(f64::from(b[0]), true),
            ty::INT => Value::Num(f64::from(p as u32 as i32), true),
            ty::UINT => Value::Num(f64::from(p as u32), true),
            ty::HALF => Value::Num(f64::from(half_to_f32(p as u16)), false),
            ty::FLOAT => Value::Num(f64::from(f32::from_bits(p as u32)), false),
            // Doubles are inlined when a float holds them exactly.
            ty::DOUBLE => Value::Num(f64::from(f32::from_bits(p as u32)), false),
            ty::STRING => Value::Str(self.string(p)?.to_string()),
            ty::TOKEN => Value::Str(self.token(p)?.to_string()),
            ty::ASSET => Value::Asset(self.token(p)?.to_string()),
            ty::SPECIFIER => Value::Ident(specifier_name(p).into()),
            ty::VARIABILITY => Value::Ident(if p == 1 { "uniform" } else { "varying" }.into()),
            ty::VALUE_BLOCK => Value::None,
            t if ty::vec_shape(t).is_some() => {
                let (n, kind) = ty::vec_shape(t).unwrap_or((0, 0));
                if kind == 2 && n == 2 {
                    // A half2 fits in 32 bits and is inlined as raw halves.
                    Value::Tuple((0..2).map(|i| Value::Num(f64::from(half_to_f32(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]))), false)).collect())
                } else {
                    // Otherwise each component is an exact int8.
                    Value::Tuple(b[..n].iter().map(|&x| Value::Num(f64::from(x as i8), kind == 3)).collect())
                }
            }
            t @ (ty::MATRIX2D | ty::MATRIX3D | ty::MATRIX4D) => {
                // Diagonal matrices with int8 entries: the diagonal only.
                let n = usize::from(t - ty::MATRIX2D) + 2;
                Value::Tuple(
                    (0..n).map(|r| Value::Tuple((0..n).map(|c| Value::Num(if r == c { f64::from(b[r] as i8) } else { 0.0 }, false)).collect())).collect(),
                )
            }
            ty::DICTIONARY if p == 0 => Value::Dict(vec![]),
            t => return Err(Fail::Unsupported(format!("value type {t} (inlined)"))),
        })
    }

    /// One element of a fixed-size type at the cursor.
    fn scalar_elem(&self, c: &mut Cur, t: u8) -> R<Value> {
        let f = |c: &mut Cur, kind: u8| -> R<Value> {
            Ok(match kind {
                0 => Value::Num(c.f64()?, false),
                1 => Value::Num(f64::from(f32::from_le_bytes(c.arr()?)), false),
                2 => Value::Num(f64::from(half_to_f32(u16::from_le_bytes(c.arr()?))), false),
                _ => Value::Num(f64::from(i32::from_le_bytes(c.arr()?)), true),
            })
        };
        Ok(match t {
            ty::MATRIX2D | ty::MATRIX3D | ty::MATRIX4D => {
                let n = usize::from(t - ty::MATRIX2D) + 2;
                Value::Tuple((0..n).map(|_| Ok(Value::Tuple((0..n).map(|_| f(c, 0)).collect::<R<_>>()?))).collect::<R<_>>()?)
            }
            ty::QUATD | ty::QUATF | ty::QUATH => {
                // Stored imaginary first (i, j, k, real); USDA order is (real, i, j, k).
                let kind = [0u8, 1, 2][usize::from(t - ty::QUATD)];
                let mut q: Vec<Value> = (0..4).map(|_| f(c, kind)).collect::<R<_>>()?;
                q.rotate_right(1);
                Value::Tuple(q)
            }
            t => {
                let (n, kind) = ty::vec_shape(t).ok_or_else(|| Fail::Unsupported(format!("value type {t}")))?;
                Value::Tuple((0..n).map(|_| f(c, kind)).collect::<R<_>>()?)
            }
        })
    }

    fn elem_size(t: u8) -> Option<usize> {
        Some(match t {
            ty::BOOL | ty::UCHAR => 1,
            ty::HALF => 2,
            ty::INT | ty::UINT | ty::FLOAT | ty::STRING | ty::TOKEN | ty::ASSET => 4,
            ty::INT64 | ty::UINT64 | ty::DOUBLE | ty::TIME_CODE => 8,
            ty::MATRIX2D => 32,
            ty::MATRIX3D => 72,
            ty::MATRIX4D => 128,
            ty::QUATD => 32,
            ty::QUATF => 16,
            ty::QUATH => 8,
            t => {
                let (n, kind) = ty::vec_shape(t)?;
                n * [8, 4, 2, 4][usize::from(kind)]
            }
        })
    }

    fn array(&self, rep: Rep) -> R<Value> {
        let t = rep.ty();
        let Some(size) = Self::elem_size(t) else { return Err(Fail::Unsupported(format!("array of value type {t}"))) };
        if rep.is_inlined() {
            return Err(Fail::Unsupported(format!("inlined array of value type {t}")));
        }
        if rep.payload() == 0 {
            return Ok(Value::List(vec![]));
        }
        let mut c = Cur::at(self.b, rep.payload())?;
        if self.ver < (0, 5, 0) {
            let _rank = c.u32()?;
        }
        let n = if self.ver < (0, 7, 0) { u64::from(c.u32()?) } else { c.u64()? };
        let Ok(n) = usize::try_from(n) else { return corrupt("array count overflows") };
        if rep.is_compressed() {
            return self.compressed_array(&mut c, t, n);
        }
        if n.checked_mul(size).is_none_or(|b| b > c.left()) {
            return corrupt(format!("array of {n} values at offset {} does not fit in the file", rep.payload()));
        }
        self.spend(n)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(match t {
                ty::BOOL => Value::Ident(if c.u8()? != 0 { "true" } else { "false" }.into()),
                ty::UCHAR => Value::Num(f64::from(c.u8()?), true),
                ty::INT => Value::Num(f64::from(c.u32()? as i32), true),
                ty::UINT => Value::Num(f64::from(c.u32()?), true),
                ty::INT64 => Value::Num(c.i64()? as f64, true),
                ty::UINT64 => Value::Num(c.u64()? as f64, true),
                ty::HALF => Value::Num(f64::from(half_to_f32(u16::from_le_bytes(c.arr()?))), false),
                ty::FLOAT => Value::Num(f64::from(f32::from_le_bytes(c.arr()?)), false),
                ty::DOUBLE | ty::TIME_CODE => Value::Num(c.f64()?, false),
                ty::STRING => Value::Str(self.string(u64::from(c.u32()?))?.to_string()),
                ty::TOKEN => Value::Str(self.token(u64::from(c.u32()?))?.to_string()),
                // Array elements of asset paths are string indices (a
                // scalar asset is a token index).
                ty::ASSET => Value::Asset(self.string(u64::from(c.u32()?))?.to_string()),
                t => self.scalar_elem(&mut c, t)?,
            });
        }
        Ok(Value::List(out))
    }

    fn compressed_array(&self, c: &mut Cur, t: u8, n: usize) -> R<Value> {
        let int = |v: Vec<i64>, unsigned: bool, wide: bool| -> Value {
            Value::List(
                v.into_iter()
                    .map(|x| {
                        let x = match (unsigned, wide) {
                            (true, false) => f64::from(x as u32),
                            (true, true) => x as u64 as f64,
                            _ => x as f64,
                        };
                        Value::Num(x, true)
                    })
                    .collect(),
            )
        };
        match t {
            ty::INT | ty::UINT if self.ver >= (0, 5, 0) => Ok(int(self.cints(c, n, false)?, t == ty::UINT, false)),
            ty::INT64 | ty::UINT64 if self.ver >= (0, 5, 0) => Ok(int(self.cints(c, n, true)?, t == ty::UINT64, true)),
            ty::HALF | ty::FLOAT | ty::DOUBLE if self.ver >= (0, 6, 0) => {
                let num = |x: f64| Value::Num(x, false);
                match c.u8()? {
                    // Every value is an integer: stored as compressed int32s.
                    b'i' => Ok(Value::List(self.cints(c, n, false)?.into_iter().map(|x| num(x as f64)).collect())),
                    // Few distinct values: a lookup table and compressed indices.
                    b't' => {
                        let size = Self::elem_size(t).unwrap_or(4);
                        let lut_n = usize::try_from(c.u32()?).unwrap_or(usize::MAX);
                        if lut_n.checked_mul(size).is_none_or(|b| b > c.left()) {
                            return corrupt("float lookup table does not fit in the file");
                        }
                        let lut: Vec<f64> = (0..lut_n)
                            .map(|_| {
                                Ok(match t {
                                    ty::HALF => f64::from(half_to_f32(u16::from_le_bytes(c.arr()?))),
                                    ty::FLOAT => f64::from(f32::from_le_bytes(c.arr()?)),
                                    _ => c.f64()?,
                                })
                            })
                            .collect::<R<_>>()?;
                        let idx = self.cints(c, n, false)?;
                        idx.into_iter()
                            .map(|i| match usize::try_from(i as u32).ok().and_then(|i| lut.get(i)) {
                                Some(&v) => Ok(num(v)),
                                None => corrupt("float lookup index out of range"),
                            })
                            .collect::<R<Vec<_>>>()
                            .map(Value::List)
                    }
                    code => corrupt(format!("unknown float array coding {code:#x}")),
                }
            }
            t => Err(Fail::Unsupported(format!("compressed array of value type {t}"))),
        }
    }

    /// `u64` count, then per entry a string key and a value written as a
    /// relative offset to its rep (nested data sits in between).
    fn dict(&self, c: &mut Cur, depth: usize) -> R<Value> {
        let n = c.count(12)?;
        self.spend(n)?;
        let mut es = Vec::with_capacity(n);
        for _ in 0..n {
            let key = self.string(u64::from(c.u32()?))?.to_string();
            let start = c.p;
            let off = c.i64()?;
            c.jump(start, off)?;
            let rep = Rep(c.u64()?);
            let tyname = match ty::name(rep.ty()) {
                Some(n) if rep.is_array() => format!("{n}[]"),
                Some(n) => n.to_string(),
                None => match rep.ty() {
                    ty::TOKEN_VECTOR => "token[]".into(),
                    ty::STRING_VECTOR => "string[]".into(),
                    ty::DOUBLE_VECTOR => "double[]".into(),
                    _ => String::new(),
                },
            };
            match self.value(rep, depth + 1) {
                Ok(value) => es.push(DictEntry { ty: tyname, key, value }),
                // An unknown entry type inside a dictionary drops that entry only.
                Err(Fail::Unsupported(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Value::Dict(es))
    }

    fn list_op(&self, rep: Rep) -> R<ListOp> {
        if rep.is_inlined() || rep.is_array() {
            return Err(Fail::Unsupported(format!("list op of value type {}", rep.ty())));
        }
        let mut c = Cur::at(self.b, rep.payload())?;
        let h = c.u8()?;
        let mut op = ListOp { explicit: h & LO_EXPLICIT != 0, ..Default::default() };
        // Lists follow the header in this order: explicit, added,
        // prepended, appended, deleted, ordered.
        for (bit, slot) in [(LO_HAS_EXPLICIT, 0), (LO_HAS_ADDED, 1), (LO_HAS_PREPENDED, 2), (LO_HAS_APPENDED, 3), (LO_HAS_DELETED, 4), (LO_HAS_ORDERED, 5)] {
            if h & bit != 0 {
                op.lists[slot] = self.list_items(&mut c, rep.ty())?;
            }
        }
        Ok(op)
    }

    fn list_items(&self, c: &mut Cur, t: u8) -> R<Vec<Value>> {
        let min = match t {
            ty::REFERENCE_LIST_OP => 32,
            ty::PAYLOAD_LIST_OP => 8,
            _ => 4,
        };
        let n = c.count(min)?;
        self.spend(n)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(match t {
                ty::TOKEN_LIST_OP => Value::Str(self.token(u64::from(c.u32()?))?.to_string()),
                ty::STRING_LIST_OP => Value::Str(self.string(u64::from(c.u32()?))?.to_string()),
                ty::PATH_LIST_OP => Value::Path(self.path(u64::from(c.u32()?))?.to_string()),
                ty::REFERENCE_LIST_OP | ty::PAYLOAD_LIST_OP => {
                    let asset = self.string(u64::from(c.u32()?))?.to_string();
                    let prim = self.path(u64::from(c.u32()?))?.to_string();
                    // Payloads carry a layer offset from 0.8.0 on; references always.
                    let mut offset = (0.0, 1.0);
                    if t == ty::REFERENCE_LIST_OP || self.ver >= (0, 8, 0) {
                        offset = (c.f64()?, c.f64()?);
                    }
                    let mut custom = false;
                    if t == ty::REFERENCE_LIST_OP {
                        custom = matches!(self.dict(c, 1)?, Value::Dict(ref d) if !d.is_empty());
                    }
                    out.push(arc_value(asset, prim));
                    if offset != (0.0, 1.0) || custom {
                        // Reported by the caller through the marker below.
                        out.push(Value::Ident(UNREAD_ARC_DETAIL.into()));
                    }
                    continue;
                }
                t => return Err(Fail::Unsupported(format!("list op of value type {t}"))),
            });
        }
        Ok(out)
    }
}

/// Marker pushed after an arc whose layer offset or customData is not read.
const UNREAD_ARC_DETAIL: &str = "\u{0}bw-unread-arc-detail";

fn arc_value(asset: String, prim: String) -> Value {
    match (asset.is_empty(), prim.is_empty()) {
        (true, _) => Value::Path(prim),
        (false, true) => Value::Asset(asset),
        (false, false) => Value::Ref(asset, prim),
    }
}

fn specifier_name(p: u64) -> &'static str {
    match p {
        0 => "def",
        1 => "over",
        _ => "class",
    }
}

#[derive(Default)]
struct ListOp {
    explicit: bool,
    /// explicit, added, prepended, appended, deleted, ordered
    lists: [Vec<Value>; 6],
}

impl ListOp {
    /// USDA-style metadata entries (`op` prefixes as the text parser keeps them).
    fn metas(self, key: &str) -> Vec<Meta> {
        let mut out = Vec::new();
        let [explicit, added, prepended, appended, deleted, ordered] = self.lists;
        if self.explicit {
            out.push(Meta { op: String::new(), key: key.into(), value: Value::List(explicit) });
            return out;
        }
        for (op, items) in [("delete", deleted), ("add", added), ("prepend", prepended), ("append", appended), ("reorder", ordered)] {
            if !items.is_empty() {
                out.push(Meta { op: op.into(), key: key.into(), value: Value::List(items) });
            }
        }
        out
    }
    /// Targets the way the text parser keeps them: every listed path
    /// except deletions; one path stays a single value.
    fn targets(self) -> Option<Value> {
        let [explicit, added, prepended, appended, _, _] = self.lists;
        let mut items: Vec<Value> = if self.explicit { explicit } else { prepended.into_iter().chain(added).chain(appended).collect() };
        match items.len() {
            0 if self.explicit => Some(Value::List(vec![])),
            0 => None,
            1 => items.pop(),
            _ => Some(Value::List(items)),
        }
    }
}

/// Field names whose USDA spelling differs.
fn text_key(field: &str) -> &str {
    match field {
        "documentation" => "doc",
        "inheritPaths" => "inherits",
        "variantSelection" => "variants",
        "variantSetNames" => "variantSets",
        f => f,
    }
}

struct Specs<'f, 'a> {
    f: &'f File<'a>,
    fields: Vec<(u32, Rep)>,
    fieldsets: Vec<u32>,
    /// path text -> (spec type, first field-set entry)
    by_path: HashMap<String, (u32, usize)>,
    visited: HashSet<String>,
    notes: BTreeMap<String, usize>,
}

impl Specs<'_, '_> {
    fn note(&mut self, m: String) {
        *self.notes.entry(m).or_default() += 1;
    }

    fn fields_of(&self, start: usize) -> R<Vec<(String, Rep)>> {
        let mut out = Vec::new();
        for &fi in self.fieldsets.get(start..).unwrap_or(&[]) {
            if fi == u32::MAX {
                return Ok(out);
            }
            let Some(&(tok, rep)) = self.fields.get(fi as usize) else { return corrupt(format!("field index {fi} out of range")) };
            out.push((self.f.token(u64::from(tok))?.to_string(), rep));
        }
        corrupt("field set is not terminated")
    }

    /// Decode a field value; unknown types are noted and skipped.
    fn val(&mut self, owner: &str, name: &str, rep: Rep) -> R<Option<Value>> {
        match self.f.value(rep, 0) {
            Ok(v) => Ok(Some(v)),
            Err(Fail::Unsupported(what)) => {
                self.note(format!("field '{name}' ({what}) is not read"));
                let _ = owner;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn list_op(&mut self, name: &str, rep: Rep) -> R<Option<ListOp>> {
        match self.f.list_op(rep) {
            Ok(mut op) => {
                for l in &mut op.lists {
                    let before = l.len();
                    l.retain(|v| !matches!(v, Value::Ident(s) if s == UNREAD_ARC_DETAIL));
                    if l.len() != before {
                        self.note(format!("layer offsets / customData of '{name}' arcs are not read"));
                    }
                }
                Ok(Some(op))
            }
            Err(Fail::Unsupported(what)) => {
                self.note(format!("field '{name}' ({what}) is not read"));
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn tokens(&mut self, name: &str, rep: Rep) -> R<Vec<String>> {
        Ok(self.val("", name, rep)?.map(|v| v.strings()).unwrap_or_default())
    }

    /// Metadata entries for a generic field.
    fn meta(&mut self, owner: &str, name: &str, rep: Rep) -> R<Vec<Meta>> {
        let key = text_key(name);
        if matches!(rep.ty(), ty::TOKEN_LIST_OP | ty::STRING_LIST_OP | ty::PATH_LIST_OP | ty::REFERENCE_LIST_OP | ty::PAYLOAD_LIST_OP) {
            return Ok(self.list_op(name, rep)?.map(|op| op.metas(key)).unwrap_or_default());
        }
        let value = match (name, self.val(owner, name, rep)?) {
            (_, None) => return Ok(vec![]),
            // subLayers are asset paths in USDA.
            ("subLayers", Some(v)) => Value::List(v.strings().into_iter().map(Value::Asset).collect()),
            (_, Some(v)) => v,
        };
        Ok(vec![Meta { op: String::new(), key: key.into(), value }])
    }

    fn take(&mut self, path: &str, want: &[u32]) -> Option<usize> {
        let &(t, fs) = self.by_path.get(path)?;
        if !want.contains(&t) {
            self.note(format!("a spec of type {t} where a {want:?} spec was expected is not read"));
            return None;
        }
        if !self.visited.insert(path.to_string()) {
            return None;
        }
        Some(fs)
    }

    /// The prim (or variant) at `path`; `child_base` is how child paths
    /// are spelled under it (`path/` for prims, `path` for variants).
    fn prim(&mut self, path: &str, fs: usize, mut p: Prim, depth: usize) -> R<Prim> {
        if depth > MAX_DEPTH {
            return corrupt("prims nest too deeply");
        }
        let mut children = Vec::new();
        let mut props = Vec::new();
        let mut sets = Vec::new();
        for (name, rep) in self.fields_of(fs)? {
            match name.as_str() {
                "specifier" => p.spec = if rep.is_inlined() { spec_of(rep.payload()) } else { Spec::Def },
                "typeName" => p.ty = self.val(path, &name, rep)?.and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(),
                "primChildren" => children = self.tokens(&name, rep)?,
                "properties" => props = self.tokens(&name, rep)?,
                "variantSetChildren" => sets = self.tokens(&name, rep)?,
                _ => p.meta.extend(self.meta(path, &name, rep)?),
            }
        }
        for name in props {
            let pp = format!("{path}.{name}");
            if let Some(fs) = self.take(&pp, &[SPEC_ATTRIBUTE, SPEC_RELATIONSHIP]) {
                let is_rel = self.by_path.get(&pp).is_some_and(|x| x.0 == SPEC_RELATIONSHIP);
                let prop = self.prop(&pp, fs, name, is_rel)?;
                p.props.push(prop);
            }
        }
        let base = if path.ends_with('}') { path.to_string() } else { format!("{path}/") };
        for name in children {
            let cp = format!("{base}{name}");
            if let Some(fs) = self.take(&cp, &[SPEC_PRIM]) {
                let c = self.prim(&cp, fs, Prim::new(Spec::Over, "", &name), depth + 1)?;
                p.children.push(c);
            }
        }
        for set in sets {
            let sp = format!("{path}{{{set}=}}");
            let Some(fs) = self.take(&sp, &[SPEC_VARIANT_SET]) else { continue };
            let mut vs = VariantSet { name: set.clone(), variants: vec![] };
            let mut names = Vec::new();
            for (name, rep) in self.fields_of(fs)? {
                if name == "variantChildren" {
                    names = self.tokens(&name, rep)?;
                } else {
                    self.note(format!("variant set field '{name}' is not read"));
                }
            }
            for v in names {
                let vp = format!("{path}{{{set}={v}}}");
                if let Some(fs) = self.take(&vp, &[SPEC_VARIANT]) {
                    let body = self.prim(&vp, fs, Prim::new(Spec::Over, "", &v), depth + 1)?;
                    vs.variants.push((v, body));
                }
            }
            p.variant_sets.push(vs);
        }
        Ok(p)
    }

    fn prop(&mut self, path: &str, fs: usize, name: String, is_rel: bool) -> R<Prop> {
        let mut pr = Prop { name, is_rel, ..Default::default() };
        for (field, rep) in self.fields_of(fs)? {
            match field.as_str() {
                "typeName" => {
                    let t = self.val(path, &field, rep)?.and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                    pr.array = t.ends_with("[]");
                    pr.ty = t.trim_end_matches("[]").to_string();
                }
                "default" => pr.default = self.val(path, &field, rep)?,
                "timeSamples" => pr.samples = self.samples(path, rep)?,
                "variability" => pr.uniform = rep.is_inlined() && rep.payload() == 1,
                "custom" => pr.custom = rep.is_inlined() && rep.payload() != 0,
                "connectionPaths" => pr.connect = self.list_op(&field, rep)?.and_then(ListOp::targets),
                "targetPaths" => pr.targets = self.list_op(&field, rep)?.and_then(ListOp::targets),
                "targetChildren" | "connectionChildren" => {}
                _ => pr.meta.extend(self.meta(path, &field, rep)?),
            }
        }
        if is_rel {
            // pxr stores `variability = uniform` on every relationship; USDA
            // has no spelling for it.
            pr.ty.clear();
            pr.uniform = false;
        }
        Ok(pr)
    }

    /// Time samples: a relative offset to the times rep (a shared double
    /// vector), then a relative offset to the value count and value reps.
    fn samples(&mut self, path: &str, rep: Rep) -> R<Option<Vec<(f64, Value)>>> {
        if rep.ty() != ty::TIME_SAMPLES || rep.is_inlined() || rep.is_array() {
            self.note(format!("time samples stored as value type {} are not read", rep.ty()));
            return Ok(None);
        }
        let f = self.f;
        let mut c = Cur::at(f.b, rep.payload())?;
        let start = c.p;
        let off = c.i64()?;
        c.jump(start, off)?;
        let times = match f.value(Rep(c.u64()?), 1) {
            Ok(Value::List(t)) => t.iter().map(|v| v.as_f64().unwrap_or(f64::NAN)).collect::<Vec<f64>>(),
            Ok(_) => return corrupt("time sample times are not a list"),
            Err(Fail::Unsupported(w)) => return corrupt(format!("time sample times: {w}")),
            Err(e) => return Err(e),
        };
        let start = c.p;
        let off = c.i64()?;
        c.jump(start, off)?;
        let n = c.count(8)?;
        if n != times.len() {
            return corrupt(format!("{} time sample times but {n} values", times.len()));
        }
        let mut out = Vec::with_capacity(n);
        for t in times {
            match f.value(Rep(c.u64()?), 1) {
                Ok(v) => out.push((t, v)),
                Err(Fail::Unsupported(w)) => self.note(format!("time samples of {path}: {w} not read")),
                Err(e) => return Err(e),
            }
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(Some(out))
    }
}

fn spec_of(p: u64) -> Spec {
    match p {
        0 => Spec::Def,
        1 => Spec::Over,
        _ => Spec::Class,
    }
}

fn section<'a>(b: &'a [u8], toc: &BTreeMap<String, (u64, u64)>, name: &str) -> R<Cur<'a>> {
    let Some(&(start, size)) = toc.get(name) else { return corrupt(format!("section {name} is missing")) };
    if start.checked_add(size).is_none_or(|e| e > b.len() as u64) {
        return corrupt(format!("section {name} lies outside the file"));
    }
    let end = (start + size) as usize;
    Cur::at(&b[..end], start)
}

/// Why a Crate file could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    /// The file is well formed but uses a version this reader does not
    /// support (as opposed to being truncated or corrupt).
    pub unsupported: bool,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Parse a Crate layer.
pub fn parse(b: &[u8]) -> Result<Parsed, ParseError> {
    parse_inner(b).map_err(|e| match e {
        Fail::Corrupt(message) => ParseError { unsupported: false, message },
        Fail::Unsupported(message) => ParseError { unsupported: true, message },
    })
}

fn parse_inner(b: &[u8]) -> R<Parsed> {
    if b.len() < BOOTSTRAP || !b.starts_with(MAGIC) {
        return corrupt("not a Crate file (no PXR-USDC bootstrap)");
    }
    let ver = (b[8], b[9], b[10]);
    if ver < MIN_VERSION || ver > MAX_VERSION {
        return Err(Fail::Unsupported(format!(
            "Crate version {}.{}.{} is not supported (Bonewrite reads {}.{}.{} to {}.{}.{})",
            ver.0, ver.1, ver.2, MIN_VERSION.0, MIN_VERSION.1, MIN_VERSION.2, MAX_VERSION.0, MAX_VERSION.1, MAX_VERSION.2
        )));
    }
    let mut c = Cur::at(b, 16)?;
    let toc_at = c.u64()?;
    let mut c = Cur::at(b, toc_at)?;
    let nsec = c.count(32)?;
    let mut toc = BTreeMap::new();
    for _ in 0..nsec {
        let name = c.take(16)?;
        let name = String::from_utf8_lossy(&name[..name.iter().position(|&x| x == 0).unwrap_or(16)]).into_owned();
        let (start, size) = (c.u64()?, c.u64()?);
        toc.insert(name, (start, size));
    }
    let mut f =
        File { b, ver, tokens: vec![], strings: vec![], paths: vec![], budget: std::cell::Cell::new(4_000_000usize.saturating_add(b.len().saturating_mul(8))) };

    // TOKENS
    let mut c = section(b, &toc, "TOKENS")?;
    let ntok = c.count(0)?;
    let usize_of = |v: u64| usize::try_from(v).map_err(|_| Fail::Corrupt("size overflows".into()));
    let raw_size = usize_of(c.u64()?)?;
    let comp_size = usize_of(c.u64()?)?;
    let raw = decompress(c.take(comp_size)?, raw_size).map_err(Fail::Corrupt)?;
    if raw.len() != raw_size || ntok > raw.len() {
        return corrupt("token block has the wrong size");
    }
    f.spend(ntok)?;
    f.tokens = raw.split(|&x| x == 0).take(ntok).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
    if f.tokens.len() != ntok {
        return corrupt("token block holds fewer tokens than declared");
    }

    // STRINGS
    let mut c = section(b, &toc, "STRINGS")?;
    let n = c.count(4)?;
    f.strings = (0..n).map(|_| c.u32()).collect::<R<_>>()?;

    // FIELDS
    let mut c = section(b, &toc, "FIELDS")?;
    let n = c.count(0)?;
    let toks = f.cints(&mut c, n, false)?;
    let reps_size = usize_of(c.u64()?)?;
    let reps = decompress(c.take(reps_size)?, n.saturating_mul(8)).map_err(Fail::Corrupt)?;
    if reps.len() != n * 8 {
        return corrupt("field value reps have the wrong size");
    }
    let fields: Vec<(u32, Rep)> = toks.iter().zip(reps.as_chunks::<8>().0).map(|(&t, r)| (t as u32, Rep(u64::from_le_bytes(*r)))).collect();

    // FIELDSETS
    let mut c = section(b, &toc, "FIELDSETS")?;
    let n = c.count(0)?;
    let fieldsets: Vec<u32> = f.cints(&mut c, n, false)?.into_iter().map(|x| x as u32).collect();

    // PATHS
    let mut c = section(b, &toc, "PATHS")?;
    let npaths = c.count(0)?;
    let nenc = c.count(0)?;
    if npaths > b.len().saturating_mul(4) || nenc > npaths {
        return corrupt("path counts are inconsistent");
    }
    let pidx = f.cints(&mut c, nenc, false)?;
    let elem = f.cints(&mut c, nenc, false)?;
    let jump = f.cints(&mut c, nenc, false)?;
    f.paths = build_paths(&f.tokens, npaths, &pidx, &elem, &jump)?;

    // SPECS
    let mut c = section(b, &toc, "SPECS")?;
    let n = c.count(0)?;
    let sp = f.cints(&mut c, n, false)?;
    let sf = f.cints(&mut c, n, false)?;
    let st = f.cints(&mut c, n, false)?;

    // A spec's field set is the position of its first entry in FIELDSETS.
    let mut by_path = HashMap::new();
    let mut root = None;
    for i in 0..n {
        let path = f.path(sp[i] as u32 as u64)?.to_string();
        let start = sf[i] as u32 as usize;
        if start >= fieldsets.len() || (start > 0 && fieldsets[start - 1] != u32::MAX) {
            return corrupt("field set index out of range");
        }
        let t = st[i] as u32;
        if t == SPEC_PSEUDO_ROOT {
            root = Some(start);
        }
        by_path.insert(path, (t, start));
    }
    let Some(root_fs) = root else { return corrupt("the layer has no pseudo-root spec") };

    let mut s = Specs { f: &f, fields, fieldsets, by_path, visited: HashSet::new(), notes: BTreeMap::new() };
    s.visited.insert("/".into());
    let mut layer = Layer::default();
    let mut roots = Vec::new();
    for (name, rep) in s.fields_of(root_fs)? {
        match name.as_str() {
            "primChildren" => roots = s.tokens(&name, rep)?,
            "subLayerOffsets" => {
                let v = s.val("/", &name, rep)?;
                let identity = v.as_ref().map(|v| v.floats().unwrap_or_default().chunks(2).all(|o| o == [0.0, 1.0])).unwrap_or(true);
                if !identity {
                    s.note("subLayer offsets are not applied".into());
                }
            }
            _ => layer.meta.extend(s.meta("/", &name, rep)?),
        }
    }
    for name in roots {
        let path = format!("/{name}");
        if let Some(fs) = s.take(&path, &[SPEC_PRIM]) {
            layer.prims.push(s.prim(&path, fs, Prim::new(Spec::Over, "", &name), 0)?);
        }
    }
    let orphans = s.by_path.len().saturating_sub(s.visited.len());
    if orphans > 0 {
        s.note(format!("{orphans} spec(s) not listed in their parent's children or properties are not read"));
    }
    let notes = s.notes.iter().map(|(m, n)| if *n > 1 { format!("{m} ({n}x)") } else { m.clone() }).collect();
    Ok(Parsed { layer, version: ver, notes })
}

/// Rebuild path texts from the pre-order tree: a jump of -1 means the next
/// entry is the first child, 0 the next sibling, -2 a leaf, and a positive
/// jump a child next plus a sibling `jump` entries ahead.
fn build_paths(tokens: &[String], npaths: usize, pidx: &[i64], elem: &[i64], jump: &[i64]) -> R<Vec<String>> {
    let n = pidx.len();
    let mut paths: Vec<String> = vec![String::new(); npaths];
    let mut work: Vec<(usize, Option<usize>)> = if n > 0 { vec![(0, None)] } else { vec![] };
    let mut steps = 0usize;
    while let Some((mut cur, mut parent)) = work.pop() {
        loop {
            steps += 1;
            if steps > n.saturating_mul(2).saturating_add(8) || cur >= n {
                return corrupt("the path tree is malformed");
            }
            let this = cur;
            cur += 1;
            let Some(pi) = usize::try_from(pidx[this]).ok().filter(|&p| p < npaths) else { return corrupt("path index out of range") };
            let text = match parent {
                None => "/".to_string(),
                Some(par) => {
                    let e = elem[this];
                    let name = usize::try_from(e.unsigned_abs()).ok().and_then(|i| tokens.get(i)).ok_or(Fail::Corrupt("path token out of range".into()))?;
                    let base = &paths[par];
                    if e < 0 {
                        format!("{base}.{name}")
                    } else if name.starts_with('{') || base.ends_with('}') || base == "/" {
                        if base == "/" { format!("/{name}") } else { format!("{base}{name}") }
                    } else {
                        format!("{base}/{name}")
                    }
                }
            };
            paths[pi] = text;
            let j = jump[this];
            let (child, sibling) = (j > 0 || j == -1, j >= 0);
            if child {
                if sibling {
                    let Some(s) = usize::try_from(j).ok().and_then(|j| this.checked_add(j)) else { return corrupt("path jump overflows") };
                    work.push((s, parent));
                }
                parent = Some(pi);
            }
            if !child && !sibling {
                break;
            }
        }
    }
    Ok(paths)
}
