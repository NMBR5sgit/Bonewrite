//! Typed access to file blocks through the SDNA (ADR-0068): struct views
//! that read fields by name, pointer resolution through the old-address
//! map (pointers may point inside a block), list bases and pointer arrays.
//! Reads never index out of range: a missing field or a bad pointer gives
//! `None`, and list walks stop at a cycle or after as many steps as there
//! are blocks.

use crate::file::{self, BHead, Compression, Endian, Error, Header};
use crate::sdna::{Field, Sdna, Struct};
use std::collections::HashMap;

pub struct Blend<'d> {
    pub data: &'d [u8],
    pub header: Header,
    pub compression: Compression,
    pub blocks: Vec<BHead>,
    pub sdna: Sdna,
    pub e: Endian,
    /// Blocks sorted by old address, for interior pointers.
    sorted: Vec<(u64, usize)>,
    /// Old address -> block, ID blocks first (first occurrence wins).
    exact: HashMap<u64, usize>,
    /// (owning ID block, old address) -> block. Blender 5.x writes
    /// per-ID addresses for `DATA` blocks: two meshes' attribute arrays can
    /// share an old address, so a pointer is resolved in the scope of the ID
    /// whose blocks hold it first (verified on the 5.3 fixtures).
    scoped: HashMap<(usize, u64), usize>,
    /// The same, sorted by (owner, old address), for interior pointers.
    scoped_sorted: Vec<(usize, u64, usize)>,
    /// Owning ID block of every block (`usize::MAX` before the first ID).
    owner: Vec<usize>,
}

/// Pointers handed out by [`S::ptr`] and [`Blend::ptr_array`] are not the
/// file's old addresses but resolved positions: `(block + 1) << 32 | offset`
/// (blocks are under 4 GiB: decompression is capped at 2 GiB). Unresolvable
/// (dangling) pointers become 0.
const BLOCK_SHIFT: u32 = 32;

impl<'d> Blend<'d> {
    /// Parse a raw (decompressed) stream.
    pub fn parse(data: &'d [u8], compression: Compression) -> Result<Blend<'d>, Error> {
        let header = file::parse_header(data)?;
        let blocks = file::parse_blocks(data, &header)?;
        let e = Endian(header.little_endian);
        let dna = blocks.iter().find(|b| &b.code == b"DNA1").ok_or_else(|| Error::Corrupt("no DNA1 block".into()))?;
        let sdna = Sdna::parse(&data[dna.at..dna.at + dna.len], e, header.ptr_size)?;
        let mut sorted: Vec<(u64, usize)> = blocks.iter().enumerate().filter(|(_, b)| b.old != 0 && b.len > 0).map(|(i, b)| (b.old, i)).collect();
        sorted.sort_unstable();
        let mut exact = HashMap::with_capacity(blocks.len());
        for pass_ids in [true, false] {
            for (i, b) in blocks.iter().enumerate() {
                if b.old != 0 && b.id_code().is_some() == pass_ids {
                    exact.entry(b.old).or_insert(i);
                }
            }
        }
        let mut owner = Vec::with_capacity(blocks.len());
        let mut scoped = HashMap::with_capacity(blocks.len());
        let mut cur = usize::MAX;
        for (i, b) in blocks.iter().enumerate() {
            if b.id_code().is_some() {
                cur = i;
            }
            owner.push(cur);
            if b.old != 0 {
                scoped.entry((cur, b.old)).or_insert(i);
            }
        }
        let mut scoped_sorted: Vec<(usize, u64, usize)> =
            blocks.iter().enumerate().filter(|(_, b)| b.old != 0 && b.len > 0).map(|(i, b)| (owner[i], b.old, i)).collect();
        scoped_sorted.sort_unstable();
        Ok(Blend { data, header, compression, blocks, sdna, e, sorted, exact, scoped, scoped_sorted, owner })
    }

    /// Index of the block containing the absolute stream offset `at`.
    fn block_index_at(&self, at: usize) -> Option<usize> {
        let k = self.blocks.partition_point(|b| b.at <= at);
        let i = k.checked_sub(1)?;
        (at < self.blocks[i].at + self.blocks[i].len.max(1)).then_some(i)
    }

    /// The resolved pointer of the absolute stream offset `at` (0 outside blocks).
    pub fn addr_of(&self, at: usize) -> u64 {
        self.block_index_at(at).map_or(0, |i| Self::encode(i, at - self.blocks[i].at))
    }

    fn encode(i: usize, off: usize) -> u64 {
        ((i as u64 + 1) << BLOCK_SHIFT) | off as u64
    }

    /// Resolve the old address `raw`, stored in the block holding stream
    /// offset `from`: the owning ID's own blocks first, then any block
    /// (exactly, then as an interior pointer).
    pub fn resolve(&self, raw: u64, from: usize) -> u64 {
        if raw == 0 {
            return 0;
        }
        let scope = self.block_index_at(from).map_or(usize::MAX, |i| self.owner[i]);
        if let Some(&i) = self.scoped.get(&(scope, raw)) {
            return Self::encode(i, 0);
        }
        if let Some(&i) = self.exact.get(&raw) {
            return Self::encode(i, 0);
        }
        let k = self.scoped_sorted.partition_point(|&(s, o, _)| (s, o) <= (scope, raw));
        if let Some(&(s, o, i)) = k.checked_sub(1).and_then(|k| self.scoped_sorted.get(k))
            && s == scope
            && raw - o < self.blocks[i].len as u64
        {
            return Self::encode(i, (raw - o) as usize);
        }
        let k = self.sorted.partition_point(|&(o, _)| o <= raw);
        let Some(&(o, i)) = k.checked_sub(1).and_then(|k| self.sorted.get(k)) else { return 0 };
        let off = raw - o;
        if off < self.blocks[i].len as u64 { Self::encode(i, off as usize) } else { 0 }
    }

    pub fn ptr_size(&self) -> usize {
        self.header.ptr_size
    }

    /// The block `ptr` points into, and the offset of `ptr` inside it.
    pub fn block_of(&self, ptr: u64) -> Option<(&BHead, usize)> {
        let i = usize::try_from(ptr >> BLOCK_SHIFT).ok()?.checked_sub(1)?;
        let off = (ptr & ((1u64 << BLOCK_SHIFT) - 1)) as usize;
        let b = self.blocks.get(i)?;
        (off < b.len).then_some((b, off))
    }

    /// Bytes from `ptr` to the end of its block.
    pub fn bytes_at(&self, ptr: u64) -> Option<&'d [u8]> {
        let (b, off) = self.block_of(ptr)?;
        self.data.get(b.at + off..b.at + b.len)
    }

    /// The SDNA struct of a block.
    pub fn block_struct(&self, b: &BHead) -> Option<&Struct> {
        self.sdna.structs.get(b.sdna as usize)
    }

    /// View of the struct `name` at `ptr` (it must fit inside the block).
    pub fn deref(&self, ptr: u64, name: &str) -> Option<S<'_, 'd>> {
        let st = self.sdna.index(name)?;
        let (b, off) = self.block_of(ptr)?;
        (off + self.sdna.structs[st].size <= b.len).then(|| S { b: self, st, at: b.at + off })
    }

    /// View of `ptr` as the struct recorded in its block header.
    pub fn deref_any(&self, ptr: u64) -> Option<S<'_, 'd>> {
        let (b, off) = self.block_of(ptr)?;
        let st = b.sdna as usize;
        let size = self.sdna.structs.get(st)?.size;
        (off + size <= b.len).then(|| S { b: self, st, at: b.at + off })
    }

    /// Struct name recorded for the block `ptr` points into.
    pub fn struct_name_at(&self, ptr: u64) -> Option<&str> {
        let (b, _) = self.block_of(ptr)?;
        self.block_struct(b).map(|s| s.name.as_str())
    }

    /// The first element of every ID block with `code`.
    pub fn ids(&self, code: &[u8; 2]) -> Vec<S<'_, 'd>> {
        self.blocks
            .iter()
            .filter(|b| b.id_code() == Some(*code))
            .filter_map(|b| {
                let st = b.sdna as usize;
                let size = self.sdna.structs.get(st)?.size;
                (size <= b.len).then_some(S { b: self, st, at: b.at })
            })
            .collect()
    }

    /// `n` pointers stored at `ptr` (a `T **` array).
    pub fn ptr_array(&self, ptr: u64, n: usize) -> Vec<u64> {
        let Some((b, off)) = self.block_of(ptr) else { return Vec::new() };
        let Some(bytes) = self.data.get(b.at + off..b.at + b.len) else { return Vec::new() };
        let p = self.ptr_size();
        let from = b.at + off;
        (0..n.min(bytes.len() / p)).filter_map(|i| self.e.ptr(bytes, i * p, p)).map(|raw| self.resolve(raw, from)).collect()
    }

    /// `n` consecutive structs `name` starting at `ptr`, clamped to the block.
    pub fn array(&self, ptr: u64, name: &str, n: usize) -> Vec<S<'_, 'd>> {
        let Some(st) = self.sdna.index(name) else { return Vec::new() };
        let size = self.sdna.structs[st].size;
        let Some((b, off)) = self.block_of(ptr) else { return Vec::new() };
        if size == 0 {
            return Vec::new();
        }
        let fit = (b.len - off) / size;
        (0..n.min(fit)).map(|i| S { b: self, st, at: b.at + off + i * size }).collect()
    }

    /// Walk a `ListBase` whose elements are `name` structs linked by `next`.
    pub fn list(&self, first: u64, name: &str) -> Vec<S<'_, 'd>> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut p = first;
        while p != 0 && seen.insert(p) && out.len() <= self.blocks.len() {
            let Some(s) = self.deref(p, name) else { break };
            p = s.ptr("next");
            out.push(s);
        }
        out
    }

    /// NUL-terminated string at `ptr` (a `char *`).
    pub fn cstr(&self, ptr: u64) -> Option<String> {
        let b = self.bytes_at(ptr)?;
        let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Some(String::from_utf8_lossy(&b[..n]).into_owned())
    }
}

/// A struct instance in the file.
#[derive(Clone, Copy)]
pub struct S<'b, 'd> {
    pub b: &'b Blend<'d>,
    pub st: usize,
    /// Absolute offset in the stream.
    pub at: usize,
}

impl<'b, 'd> S<'b, 'd> {
    pub fn def(&self) -> &'b Struct {
        &self.b.sdna.structs[self.st]
    }
    pub fn name(&self) -> &'b str {
        &self.def().name
    }
    pub fn has(&self, f: &str) -> bool {
        self.def().field(f).is_some()
    }
    pub fn field(&self, f: &str) -> Option<&'b Field> {
        self.def().field(f)
    }
    /// Stable identity of this instance (its offset in the stream).
    pub fn key(&self) -> usize {
        self.at
    }
    fn raw(&self, f: &Field) -> Option<&'d [u8]> {
        self.b.data.get(self.at + f.offset..self.at + f.offset + f.size)
    }

    /// Element `i` of a numeric field as f64, whatever its DNA type.
    pub fn num_at(&self, f: &str, i: usize) -> Option<f64> {
        let fd = self.field(f)?;
        if fd.ptr > 0 || i >= fd.count {
            return None;
        }
        let d = self.raw(fd)?;
        let e = self.b.e;
        let w = fd.size / fd.count.max(1);
        let at = i * w;
        Some(match (fd.type_name.as_str(), w) {
            ("float", 4) => e.f32(d, at)? as f64,
            ("double", 8) => e.f64(d, at)?,
            ("char" | "int8_t", 1) => d.get(at).map(|&c| c as i8)? as f64,
            ("uchar" | "uint8_t", 1) => *d.get(at)? as f64,
            ("short" | "int16_t", 2) => e.u16(d, at)? as i16 as f64,
            ("ushort" | "uint16_t", 2) => e.u16(d, at)? as f64,
            ("int" | "int32_t", 4) => e.u32(d, at)? as i32 as f64,
            ("uint" | "uint32_t", 4) => e.u32(d, at)? as f64,
            ("int64_t" | "long", 8) => e.u64(d, at)? as i64 as f64,
            ("uint64_t" | "ulong", 8) => e.u64(d, at)? as f64,
            _ => return None,
        })
    }
    pub fn num(&self, f: &str) -> Option<f64> {
        self.num_at(f, 0)
    }
    pub fn f(&self, f: &str) -> f64 {
        self.num(f).unwrap_or(0.0)
    }
    pub fn i(&self, f: &str) -> i64 {
        self.num(f).map_or(0, |v| v as i64)
    }
    /// A float array field (`loc[3]`, `parentinv[4][4]`).
    pub fn fs<const N: usize>(&self, f: &str) -> Option<[f64; N]> {
        let fd = self.field(f)?;
        if fd.count < N {
            return None;
        }
        let mut out = [0.0; N];
        for (i, o) in out.iter_mut().enumerate() {
            *o = self.num_at(f, i)?;
        }
        Some(out)
    }
    pub fn ptr(&self, f: &str) -> u64 {
        let Some(fd) = self.field(f) else { return 0 };
        if fd.ptr == 0 {
            return 0;
        }
        self.raw(fd).and_then(|d| self.b.e.ptr(d, 0, self.b.ptr_size())).map_or(0, |raw| self.b.resolve(raw, self.at))
    }
    /// A `char name[N]` field.
    pub fn str(&self, f: &str) -> String {
        let Some(d) = self.field(f).filter(|fd| fd.ptr == 0).and_then(|fd| self.raw(fd)) else { return String::new() };
        let n = d.iter().position(|&c| c == 0).unwrap_or(d.len());
        String::from_utf8_lossy(&d[..n]).into_owned()
    }
    /// An embedded struct field.
    pub fn sub(&self, f: &str) -> Option<S<'b, 'd>> {
        let fd = self.field(f)?;
        let st = self.b.sdna.embedded(fd)?;
        Some(S { b: self.b, st, at: self.at + fd.offset })
    }
    /// The `first` pointer of an embedded `ListBase`.
    pub fn list_first(&self, f: &str) -> u64 {
        self.sub(f).map_or(0, |l| l.ptr("first"))
    }
    /// Elements of an embedded `ListBase` of `name` structs.
    pub fn list(&self, f: &str, name: &str) -> Vec<S<'b, 'd>> {
        self.b.list(self.list_first(f), name)
    }
    /// Follow a pointer field to a struct `name`.
    pub fn to(&self, f: &str, name: &str) -> Option<S<'b, 'd>> {
        self.b.deref(self.ptr(f), name)
    }
    /// The ID name without its two-letter type prefix (`OBCube` -> `Cube`).
    pub fn id_name(&self) -> String {
        let n = self.sub("id").map(|id| id.str("name")).unwrap_or_default();
        n.get(2..).unwrap_or("").to_string()
    }
}
