//! Ogawa container and Alembic archive writer (ADR-0065).
//!
//! Written from the layout of the BSD-3 Alembic reference implementation
//! without copying code (file and function names are cited per item):
//!
//! * Ogawa (`Ogawa/OArchive.cpp`, `Ogawa/OGroup.cpp`, `Ogawa/OData.cpp`):
//!   `Ogawa` magic, frozen byte `0xff`, version `0x00 0x01`, root group
//!   offset at bytes 8..16; group = `u64` count + `u64` child offsets, data
//!   = `u64` size + bytes; data offsets carry bit 63; the empty group is
//!   offset 0 and the empty data `1 << 63`. Children are written before
//!   their parents, so a group only references bytes already written.
//! * Archive root (`AbcCoreOgawa/AwImpl.cpp`, `AwImpl::init` and
//!   `AwImpl::~AwImpl`): file version `i32` 0 (`ALEMBIC_OGAWA_FILE_VERSION`
//!   in `Foundation.h`; readers refuse anything newer), library version
//!   `i32`, top object, archive metadata, time samplings
//!   (`WriteUtil.cpp`, `WriteTimeSampling`), indexed metadata
//!   (`MetaDataMap.cpp`, `MetaDataMap::getIndex` / `write`).
//! * Objects (`OwData.cpp`, `OwData::writeHeaders`; `OwImpl.cpp`,
//!   `OwImpl::~OwImpl`): group = [top compound, children..., headers]; the
//!   headers data ends with the properties digest and the children digest.
//! * Compound / scalar / array properties (`CpwData.cpp`, `CpwImpl.cpp`,
//!   `SpwImpl.cpp`, `ApwImpl.cpp`; `WriteUtil.cpp`, `WritePropertyInfo`,
//!   `WriteDimensions`, `WriteData`, `HashPropertyHeader`,
//!   `HashDimensions`): a sample block is the 16-byte key followed by the
//!   bytes; consecutive repeats are not stored (first / last changed
//!   indices); identical blocks anywhere in the archive are written once.
//! * Hashes: sample keys are MurmurHash3 x64 128 with seed 0
//!   (`Util/Murmur3.cpp`, `AbcCoreAbstract/ArraySample.cpp`,
//!   `ArraySample::getKey`); property and object digests are SpookyHash V2
//!   (`Util/SpookyV2.cpp`).
//!
//! Every input is checked; problems are `Err(String)`, never a panic. The
//! output depends only on the input (no clock, no addresses, no hash-map
//! iteration order).

use crate::archive::Pod;
use std::collections::HashMap;

/// Bit 63 of a child offset marks a data block.
pub const DATA: u64 = 1 << 63;
/// `ALEMBIC_OGAWA_FILE_VERSION`.
pub const FILE_VERSION: i32 = 0;
/// Library version recorded in the archive: the layout written here is
/// that of Alembic 1.8.3 (the version Blender 5.3 writes).
pub const LIBRARY_VERSION: i32 = 10803;
/// Object and compound nesting limit, equal to the reader's.
pub const MAX_DEPTH: usize = crate::archive::MAX_DEPTH;

// ------------------------------------------------------------------ Ogawa

/// Append-only Ogawa stream.
#[derive(Debug, Clone)]
pub struct Og {
    buf: Vec<u8>,
}

impl Default for Og {
    fn default() -> Self {
        Self::new()
    }
}

impl Og {
    pub fn new() -> Self {
        let mut buf = b"Ogawa\xff\x00\x01".to_vec();
        buf.extend_from_slice(&[0; 8]);
        Self { buf }
    }
    /// One data block; the empty block is not written.
    pub fn data(&mut self, d: &[u8]) -> u64 {
        self.data_parts(&[d])
    }
    /// One data block made of `parts`, concatenated.
    pub fn data_parts(&mut self, parts: &[&[u8]]) -> u64 {
        let n: usize = parts.iter().map(|p| p.len()).sum();
        if n == 0 {
            return DATA;
        }
        let pos = self.buf.len() as u64;
        self.buf.extend_from_slice(&(n as u64).to_le_bytes());
        for p in parts {
            self.buf.extend_from_slice(p);
        }
        DATA | pos
    }
    /// One group of already written children; the empty group is not written.
    pub fn group(&mut self, kids: &[u64]) -> u64 {
        if kids.is_empty() {
            return 0;
        }
        let pos = self.buf.len() as u64;
        self.buf.extend_from_slice(&(kids.len() as u64).to_le_bytes());
        for k in kids {
            self.buf.extend_from_slice(&k.to_le_bytes());
        }
        pos
    }
    /// Bytes written so far (the offset of the next block).
    pub fn len(&self) -> u64 {
        self.buf.len() as u64
    }
    /// Never true: the header is always present.
    pub fn is_empty(&self) -> bool {
        false
    }
    pub fn finish(mut self, root: u64) -> Vec<u8> {
        self.buf[8..16].copy_from_slice(&root.to_le_bytes());
        self.buf
    }
}

// ------------------------------------------------------------------ MurmurHash3

fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

fn le_pad(b: &[u8]) -> u64 {
    b.iter().enumerate().fold(0u64, |a, (i, &x)| a | (u64::from(x) << (8 * i)))
}

/// MurmurHash3 x64 128, seed 0 (little-endian words).
pub fn murmur3_x64_128(data: &[u8]) -> [u64; 2] {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let (mut h1, mut h2) = (0u64, 0u64);
    let (blocks, tail) = data.as_chunks::<16>();
    for b in blocks {
        let k1 = le_pad(&b[..8]).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        let k2 = le_pad(&b[8..]).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }
    if tail.len() > 8 {
        h2 ^= le_pad(&tail[8..]).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    }
    if !tail.is_empty() {
        h1 ^= le_pad(&tail[..tail.len().min(8)]).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    }
    h1 ^= data.len() as u64;
    h2 ^= data.len() as u64;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    [h1, h2]
}

// ------------------------------------------------------------------ SpookyHash V2

const SC_NUM_VARS: usize = 12;
const SC_BLOCK: usize = SC_NUM_VARS * 8;
const SC_BUF: usize = 2 * SC_BLOCK;
const SC_CONST: u64 = 0xdead_beef_dead_beef;

fn words(b: &[u8]) -> [u64; SC_NUM_VARS] {
    let mut w = [0u64; SC_NUM_VARS];
    for (i, c) in b.as_chunks::<8>().0.iter().take(SC_NUM_VARS).enumerate() {
        w[i] = u64::from_le_bytes(*c);
    }
    w
}

fn mix(d: &[u64; SC_NUM_VARS], s: &mut [u64; SC_NUM_VARS]) {
    const R: [u32; SC_NUM_VARS] = [11, 32, 43, 31, 17, 28, 39, 57, 55, 54, 22, 46];
    for i in 0..SC_NUM_VARS {
        s[i] = s[i].wrapping_add(d[i]);
        s[(i + 2) % 12] ^= s[(i + 10) % 12];
        s[(i + 11) % 12] ^= s[i];
        s[i] = s[i].rotate_left(R[i]);
        s[(i + 11) % 12] = s[(i + 11) % 12].wrapping_add(s[(i + 1) % 12]);
    }
}

fn end_partial(h: &mut [u64; SC_NUM_VARS]) {
    const R: [u32; SC_NUM_VARS] = [44, 15, 34, 21, 38, 33, 10, 13, 38, 53, 42, 54];
    for (i, &r) in R.iter().enumerate() {
        let (a, b, c) = ((i + 11) % 12, (i + 1) % 12, (i + 2) % 12);
        h[a] = h[a].wrapping_add(h[b]);
        h[c] ^= h[a];
        h[b] = h[b].rotate_left(r);
    }
}

fn end(d: &[u64; SC_NUM_VARS], h: &mut [u64; SC_NUM_VARS]) {
    for i in 0..SC_NUM_VARS {
        h[i] = h[i].wrapping_add(d[i]);
    }
    end_partial(h);
    end_partial(h);
    end_partial(h);
}

fn short_mix(h: &mut [u64; 4]) {
    const R: [u32; 12] = [50, 52, 30, 41, 54, 48, 38, 37, 62, 34, 5, 36];
    for (i, r) in R.iter().enumerate() {
        let (a, b, c) = ((i + 2) % 4, (i + 3) % 4, i % 4);
        h[a] = h[a].rotate_left(*r).wrapping_add(h[b]);
        h[c] ^= h[a];
    }
}

/// `SpookyHash::ShortEnd`; Alembic chains per-sample digests with it.
pub fn short_end(h: &mut [u64; 4]) {
    const R: [u32; 11] = [15, 52, 26, 51, 28, 9, 47, 54, 32, 25, 63];
    for (i, r) in R.iter().enumerate() {
        let (a, b) = ((i + 3) % 4, (i + 2) % 4);
        h[a] ^= h[b];
        h[b] = h[b].rotate_left(*r);
        h[a] = h[a].wrapping_add(h[b]);
    }
}

fn spooky_short(msg: &[u8], seed: [u64; 2]) -> [u64; 2] {
    let len = msg.len();
    let mut rem = len % 32;
    let mut h = [seed[0], seed[1], SC_CONST, SC_CONST];
    let mut p = 0usize;
    let w = |at: usize| le_pad(&msg[at..at + 8]);
    if len > 15 {
        while p < (len / 32) * 32 {
            h[2] = h[2].wrapping_add(w(p));
            h[3] = h[3].wrapping_add(w(p + 8));
            short_mix(&mut h);
            h[0] = h[0].wrapping_add(w(p + 16));
            h[1] = h[1].wrapping_add(w(p + 24));
            p += 32;
        }
        if rem >= 16 {
            h[2] = h[2].wrapping_add(w(p));
            h[3] = h[3].wrapping_add(w(p + 8));
            short_mix(&mut h);
            p += 16;
            rem -= 16;
        }
    }
    h[3] = h[3].wrapping_add((len as u64) << 56);
    let t = &msg[p..p + rem];
    if rem == 0 {
        h[2] = h[2].wrapping_add(SC_CONST);
        h[3] = h[3].wrapping_add(SC_CONST);
    } else {
        h[2] = h[2].wrapping_add(le_pad(&t[..rem.min(8)]));
        if rem > 8 {
            h[3] = h[3].wrapping_add(le_pad(&t[8..]));
        }
    }
    short_end(&mut h);
    [h[0], h[1]]
}

/// Incremental SpookyHash V2 (`Init` / `Update` / `Final`), seeds 0.
#[derive(Clone)]
pub struct Spooky {
    data: [u8; SC_BUF],
    state: [u64; SC_NUM_VARS],
    length: usize,
    remainder: usize,
}

impl Default for Spooky {
    fn default() -> Self {
        Self::new()
    }
}

impl Spooky {
    pub fn new() -> Self {
        Self { data: [0; SC_BUF], state: [0; SC_NUM_VARS], length: 0, remainder: 0 }
    }
    pub fn update(&mut self, msg: &[u8]) {
        let new_len = msg.len() + self.remainder;
        if new_len < SC_BUF {
            self.data[self.remainder..new_len].copy_from_slice(msg);
            self.length += msg.len();
            self.remainder = new_len;
            return;
        }
        let mut h = if self.length < SC_BUF {
            let (a, b) = (self.state[0], self.state[1]);
            [a, b, SC_CONST, a, b, SC_CONST, a, b, SC_CONST, a, b, SC_CONST]
        } else {
            self.state
        };
        self.length += msg.len();
        let mut rest = msg;
        if self.remainder > 0 {
            let prefix = SC_BUF - self.remainder;
            self.data[self.remainder..].copy_from_slice(&msg[..prefix]);
            mix(&words(&self.data[..SC_BLOCK]), &mut h);
            mix(&words(&self.data[SC_BLOCK..]), &mut h);
            rest = &msg[prefix..];
        }
        let blocks = rest.len() / SC_BLOCK;
        for b in 0..blocks {
            mix(&words(&rest[b * SC_BLOCK..(b + 1) * SC_BLOCK]), &mut h);
        }
        let tail = &rest[blocks * SC_BLOCK..];
        self.data[..tail.len()].copy_from_slice(tail);
        self.remainder = tail.len();
        self.state = h;
    }
    /// The digest so far (does not change the state).
    pub fn finish(&self) -> [u64; 2] {
        if self.length < SC_BUF {
            return spooky_short(&self.data[..self.length], [self.state[0], self.state[1]]);
        }
        let mut data = self.data;
        let mut h = self.state;
        let mut rem = self.remainder;
        let mut off = 0usize;
        if rem >= SC_BLOCK {
            mix(&words(&data[..SC_BLOCK]), &mut h);
            off = SC_BLOCK;
            rem -= SC_BLOCK;
        }
        data[off + rem..off + SC_BLOCK].fill(0);
        data[off + SC_BLOCK - 1] = rem as u8;
        end(&words(&data[off..off + SC_BLOCK]), &mut h);
        [h[0], h[1]]
    }
}

fn hash_bytes(h: &[[u64; 2]]) -> Vec<u8> {
    h.iter().flat_map(|w| w.iter().flat_map(|x| x.to_le_bytes())).collect()
}

fn spooky_of(parts: &[&[u8]]) -> [u64; 2] {
    let mut s = Spooky::new();
    for p in parts {
        s.update(p);
    }
    s.finish()
}

// ------------------------------------------------------------------ metadata

/// Alembic metadata text (`AbcCoreAbstract/MetaData.h`, `serialize`;
/// `Util/TokenMap.cpp`, `TokenMap::get`): keys sorted, empty values
/// skipped, `key=value` pairs joined by `;`. Values must not contain the
/// separators; [`sanitize`] them first.
pub fn meta(pairs: &[(&str, &str)]) -> String {
    let mut v: Vec<(&str, &str)> = pairs.iter().copied().filter(|(_, x)| !x.is_empty()).collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    v.dedup_by(|a, b| a.0 == b.0);
    v.iter().map(|(k, x)| format!("{k}={x}")).collect::<Vec<_>>().join(";")
}

/// `value` with `;` and `=` (metadata separators) and NUL replaced by `_`.
pub fn sanitize(value: &str) -> String {
    value.replace([';', '=', '\0'], "_")
}

fn check_meta(what: &str, m: &str) -> Result<(), String> {
    for pair in m.split(';').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some((k, v)) if !k.is_empty() && !v.contains('=') => {}
            _ => return Err(format!("{what}: malformed metadata pair '{pair}'")),
        }
    }
    if m.contains('\0') {
        return Err(format!("{what}: metadata contains a NUL character"));
    }
    Ok(())
}

// ------------------------------------------------------------------ tree

/// Scalar (one value of `extent` PODs per sample) or array property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Scalar,
    Array,
}

#[derive(Debug, Clone, Copy)]
struct Written {
    pos: u64,
    key: [u64; 2],
    len: usize,
    points: u64,
}

/// A scalar or array property being sampled. Create it with
/// [`Writer::leaf`], add samples with [`Writer::sample`] and friends, then
/// place it in the tree with [`Prop::leaf`].
#[derive(Debug, Clone)]
pub struct Leaf {
    kind: Kind,
    pod: Pod,
    extent: u8,
    ts: u32,
    kids: Vec<u64>,
    next: u32,
    first: u32,
    last: u32,
    prev: Option<Written>,
    dims: Vec<u64>,
    dims_data: u64,
    hash: [u64; 2],
    scalar_like: bool,
    homogenous: bool,
}

impl Leaf {
    /// Number of samples set so far.
    pub fn num_samples(&self) -> u32 {
        self.next
    }
}

#[derive(Debug, Clone)]
pub enum Body {
    Compound(Vec<Prop>),
    Leaf(Leaf),
}

#[derive(Debug, Clone)]
pub struct Prop {
    pub name: String,
    pub meta: String,
    pub body: Body,
}

impl Prop {
    pub fn compound(name: &str, meta: String, kids: Vec<Prop>) -> Self {
        Self { name: name.to_string(), meta, body: Body::Compound(kids) }
    }
    pub fn leaf(name: &str, meta: String, leaf: Leaf) -> Self {
        Self { name: name.to_string(), meta, body: Body::Leaf(leaf) }
    }
}

/// An object: its top compound's properties and its child objects.
#[derive(Debug, Clone, Default)]
pub struct Obj {
    pub name: String,
    pub meta: String,
    pub props: Vec<Prop>,
    pub kids: Vec<Obj>,
}

struct Ts {
    tpc: f64,
    times: Vec<f64>,
    max: u32,
}

/// Archive writer: sample data is streamed into the Ogawa buffer as it is
/// set; headers, groups and digests are written by [`Writer::finish`].
pub struct Writer {
    og: Og,
    written: HashMap<([u64; 2], usize, bool), Written>,
    ts: Vec<Ts>,
    meta_map: Vec<String>,
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

fn put(v: &mut Vec<u8>, hint: u32, x: u32) {
    match hint {
        0 => v.push(x as u8),
        1 => v.extend_from_slice(&(x as u16).to_le_bytes()),
        _ => v.extend_from_slice(&x.to_le_bytes()),
    }
}

fn check_name(what: &str, name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('/') || name.contains('\0') || name.len() > u32::MAX as usize {
        return Err(format!("{what} name '{name}' is empty or contains '/' or NUL"));
    }
    Ok(())
}

fn check_unique<'a>(what: &str, names: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for n in names {
        if !seen.insert(n) {
            return Err(format!("{what}: two children are named '{n}'"));
        }
    }
    Ok(())
}

impl Writer {
    /// A writer with the identity time sampling at index 0.
    pub fn new() -> Self {
        Self { og: Og::new(), written: HashMap::new(), ts: vec![Ts { tpc: 1.0, times: vec![0.0], max: 0 }], meta_map: Vec::new() }
    }

    /// Index of a cyclic / uniform time sampling (`AwImpl::addTimeSampling`
    /// returns an existing equal one).
    pub fn time_sampling(&mut self, time_per_cycle: f64, times: &[f64]) -> Result<u32, String> {
        if !(time_per_cycle.is_finite() && time_per_cycle > 0.0) {
            return Err("time per cycle must be finite and positive".into());
        }
        if times.is_empty() || times.iter().any(|t| !t.is_finite()) || times.windows(2).any(|w| w[0] >= w[1]) {
            return Err("sample times must be finite and strictly increasing".into());
        }
        if let Some(i) = self.ts.iter().position(|t| t.tpc == time_per_cycle && t.times == times) {
            return Ok(i as u32);
        }
        self.ts.push(Ts { tpc: time_per_cycle, times: times.to_vec(), max: 0 });
        Ok(self.ts.len() as u32 - 1)
    }

    pub fn leaf(&self, kind: Kind, pod: Pod, extent: u8, ts: u32) -> Result<Leaf, String> {
        if ts as usize >= self.ts.len() {
            return Err(format!("time sampling {ts} does not exist"));
        }
        if extent == 0 {
            return Err("extent 0".into());
        }
        Ok(Leaf {
            kind,
            pod,
            extent,
            ts,
            kids: Vec::new(),
            next: 0,
            first: 0,
            last: 0,
            prev: None,
            dims: Vec::new(),
            dims_data: DATA,
            hash: [0; 2],
            scalar_like: true,
            homogenous: true,
        })
    }

    /// One sample of plain values (array: rank 1, as many points as the
    /// bytes hold).
    pub fn sample(&mut self, leaf: &mut Leaf, bytes: &[u8]) -> Result<(), String> {
        let elem = leaf.pod.size() * usize::from(leaf.extent);
        if leaf.pod.is_string() {
            return Err("string samples go through sample_strings".into());
        }
        if !bytes.len().is_multiple_of(elem) {
            return Err(format!("{} bytes are not whole {}x{} elements", bytes.len(), leaf.pod.name(), leaf.extent));
        }
        self.sample_dims(leaf, bytes, &[(bytes.len() / elem) as u64])
    }

    /// One sample of strings (each stored NUL-terminated).
    pub fn sample_strings(&mut self, leaf: &mut Leaf, strings: &[&str]) -> Result<(), String> {
        if leaf.pod != Pod::String {
            return Err("not a string property".into());
        }
        if strings.iter().any(|s| s.contains('\0')) {
            return Err("strings must not contain NUL".into());
        }
        let bytes: Vec<u8> = strings.iter().flat_map(|s| s.bytes().chain([0])).collect();
        let n = (strings.len() / usize::from(leaf.extent)) as u64;
        self.sample_dims(leaf, &bytes, &[n])
    }

    /// One sample with explicit dimensions (`ApwImpl::setSample`,
    /// `SpwImpl::setSample`).
    pub fn sample_dims(&mut self, leaf: &mut Leaf, bytes: &[u8], dims: &[u64]) -> Result<(), String> {
        if leaf.next == u32::MAX {
            return Err("more than 2^32 - 1 samples".into());
        }
        let points = dims.iter().try_fold(1u64, |a, &d| a.checked_mul(d)).ok_or("dimensions overflow")?;
        let units = points.checked_mul(u64::from(leaf.extent)).ok_or("dimensions overflow")?;
        let string = leaf.pod.is_string();
        if string {
            if bytes.iter().filter(|&&b| b == 0).count() as u64 != units || bytes.last().is_some_and(|&b| b != 0) {
                return Err(format!("string sample: expected {units} NUL-terminated strings"));
            }
        } else if units.checked_mul(leaf.pod.size() as u64) != Some(bytes.len() as u64) {
            return Err(format!("sample of {} bytes does not match dimensions {dims:?} of {}x{}", bytes.len(), leaf.pod.name(), leaf.extent));
        }
        match leaf.kind {
            Kind::Scalar if points != 1 || dims.len() != 1 => return Err("a scalar sample holds exactly one value".into()),
            Kind::Array if dims.is_empty() => return Err("an array sample needs dimensions".into()),
            _ => {}
        }
        let key = murmur3_x64_128(bytes);
        let same = leaf.prev.is_some_and(|p| p.key == key && p.len == bytes.len());
        if leaf.next == 0 || !same {
            if leaf.first != 0
                && let Some(p) = leaf.prev
            {
                for _ in leaf.last + 1..leaf.next {
                    leaf.kids.push(p.pos);
                    if leaf.kind == Kind::Array {
                        leaf.kids.push(leaf.dims_data);
                    }
                }
            }
            let id = (key, bytes.len(), string);
            let w = match self.written.get(&id) {
                Some(w) => *w,
                None => {
                    let k = hash_bytes(&[key]);
                    let pos = self.og.data_parts(&[&k, bytes]);
                    let w = Written { pos, key, len: bytes.len(), points };
                    self.written.insert(id, w);
                    w
                }
            };
            leaf.kids.push(w.pos);
            if leaf.kind == Kind::Array {
                leaf.dims = dims.to_vec();
                leaf.dims_data = if string || dims.len() > 1 {
                    let d: Vec<u8> = dims.iter().flat_map(|x| x.to_le_bytes()).collect();
                    self.og.data(&d)
                } else {
                    DATA
                };
                leaf.kids.push(leaf.dims_data);
                if points != 1 {
                    leaf.scalar_like = false;
                }
                // `ApwImpl::setSample` compares against the written sample
                // it just recorded (equal unless the block was shared).
                if points != w.points {
                    leaf.homogenous = false;
                }
            }
            leaf.prev = Some(w);
            if leaf.first == 0 {
                leaf.first = leaf.next;
            }
            leaf.last = leaf.next;
        }
        let mut digest = leaf.prev.map_or([0; 2], |p| p.key);
        if leaf.kind == Kind::Array && !leaf.dims.is_empty() {
            let d: Vec<u8> = leaf.dims.iter().flat_map(|x| x.to_le_bytes()).collect();
            digest = spooky_of(&[&d, &hash_bytes(&[digest])]);
        }
        if leaf.next == 0 {
            leaf.hash = digest;
        } else {
            let mut h = [leaf.hash[0], leaf.hash[1], digest[0], digest[1]];
            short_end(&mut h);
            leaf.hash = [h[0], h[1]];
        }
        leaf.next += 1;
        Ok(())
    }

    fn meta_index(&mut self, m: &str) -> u32 {
        if m.is_empty() {
            return 0;
        }
        if m.len() < 256 {
            if let Some(i) = self.meta_map.iter().position(|x| x == m) {
                return i as u32 + 1;
            }
            if self.meta_map.len() < 254 {
                self.meta_map.push(m.to_string());
                return self.meta_map.len() as u32;
            }
        }
        0xff
    }

    /// `HashPropertyHeader` bytes.
    fn header_hash_bytes(&self, p: &Prop) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(p.name.as_bytes());
        d.extend_from_slice(p.meta.as_bytes());
        if let Body::Leaf(l) = &p.body {
            d.push(l.pod.code() as u8);
            d.push(l.extent);
            if l.kind == Kind::Scalar {
                d.push(0);
            }
            let ts = &self.ts[l.ts as usize];
            d.extend_from_slice(&ts.tpc.to_le_bytes());
            d.extend_from_slice(&(ts.times.len() as u32).to_le_bytes());
            for t in &ts.times {
                d.extend_from_slice(&t.to_le_bytes());
            }
        }
        d
    }

    /// Writes property `p`; appends its header to `headers`; returns its
    /// group and digest.
    fn write_prop(&mut self, p: &Prop, headers: &mut Vec<u8>, depth: usize) -> Result<(u64, [u64; 2]), String> {
        check_name("property", &p.name)?;
        check_meta(&format!("property '{}'", p.name), &p.meta)?;
        if depth > MAX_DEPTH {
            return Err(format!("compound properties nested deeper than {MAX_DEPTH}"));
        }
        let (group, hash, leaf) = match &p.body {
            Body::Compound(kids) => {
                check_unique(&format!("compound '{}'", p.name), kids.iter().map(|k| k.name.as_str()))?;
                let (group, hashes) = self.write_compound(kids, depth + 1)?;
                let hash = spooky_of(&[&hash_bytes(&hashes), &self.header_hash_bytes(p)]);
                (group, hash, None)
            }
            Body::Leaf(l) => {
                let n = if l.last == 0 && l.next > 0 { 1 } else { l.next };
                let ts = &mut self.ts[l.ts as usize];
                ts.max = ts.max.max(n);
                let h = self.header_hash_bytes(p);
                let hash = if n != 0 { spooky_of(&[&h, &hash_bytes(&[l.hash])]) } else { spooky_of(&[&h]) };
                (self.og.group(&l.kids), hash, Some(l))
            }
        };
        // `WritePropertyInfo`.
        let mi = self.meta_index(&p.meta);
        let num = leaf.map_or(0, |l| l.next);
        let ts = leaf.map_or(0, |l| l.ts);
        let max = (p.meta.len() as u64).max(p.name.len() as u64).max(u64::from(num)).max(u64::from(ts));
        let hint = match max {
            0..=255 => 0u32,
            256..=65535 => 1,
            _ => 2,
        };
        let mut info = (hint << 2) | (mi << 20);
        let mut first_last = false;
        if let Some(l) = leaf {
            info |= match l.kind {
                Kind::Scalar => 1,
                Kind::Array => 2,
            };
            info |= u32::from(l.scalar_like);
            info |= l.pod.code() << 4;
            if l.ts != 0 {
                info |= 0x100;
            }
            if l.first == 0 && l.last == 0 {
                info |= 0x800;
            } else if l.first != 1 || l.last != l.next - 1 {
                info |= 0x200;
                first_last = true;
            }
            info |= u32::from(l.extent) << 12;
            if l.homogenous {
                info |= 0x400;
            }
        }
        headers.extend_from_slice(&info.to_le_bytes());
        if let Some(l) = leaf {
            put(headers, hint, l.next);
            if first_last {
                put(headers, hint, l.first);
                put(headers, hint, l.last);
            }
            if l.ts != 0 {
                put(headers, hint, l.ts);
            }
        }
        put(headers, hint, p.name.len() as u32);
        headers.extend_from_slice(p.name.as_bytes());
        if mi == 0xff {
            put(headers, hint, p.meta.len() as u32);
            headers.extend_from_slice(p.meta.as_bytes());
        }
        Ok((group, hash))
    }

    /// A compound's group (children, then the headers) and child digests.
    fn write_compound(&mut self, props: &[Prop], depth: usize) -> Result<(u64, Vec<[u64; 2]>), String> {
        let mut groups = Vec::with_capacity(props.len() + 1);
        let mut hashes = Vec::with_capacity(props.len());
        let mut headers = Vec::new();
        for p in props {
            let (g, h) = self.write_prop(p, &mut headers, depth)?;
            groups.push(g);
            hashes.push(h);
        }
        if !headers.is_empty() {
            groups.push(self.og.data(&headers));
        }
        Ok((self.og.group(&groups), hashes))
    }

    fn write_obj(&mut self, o: &Obj, depth: usize) -> Result<(u64, [u64; 2]), String> {
        if depth > MAX_DEPTH {
            return Err(format!("objects nested deeper than {MAX_DEPTH}"));
        }
        check_unique(&format!("object '{}'", o.name), o.props.iter().map(|p| p.name.as_str()))?;
        check_unique(&format!("object '{}'", o.name), o.kids.iter().map(|k| k.name.as_str()))?;
        let (props_group, prop_hashes) = self.write_compound(&o.props, depth + 1)?;
        let props_hash = spooky_of(&[&hash_bytes(&prop_hashes)]);
        let mut kids = vec![props_group];
        let mut child_hashes = Vec::with_capacity(o.kids.len());
        let mut headers = Vec::new();
        for c in &o.kids {
            check_name("object", &c.name)?;
            check_meta(&format!("object '{}'", c.name), &c.meta)?;
            let (g, h) = self.write_obj(c, depth + 1)?;
            kids.push(g);
            child_hashes.push(h);
            // `WriteObjectHeader`.
            headers.extend_from_slice(&(c.name.len() as u32).to_le_bytes());
            headers.extend_from_slice(c.name.as_bytes());
            let mi = self.meta_index(&c.meta);
            headers.push(mi as u8);
            if mi == 0xff {
                headers.extend_from_slice(&(c.meta.len() as u32).to_le_bytes());
                headers.extend_from_slice(c.meta.as_bytes());
            }
        }
        let children_bytes = hash_bytes(&child_hashes);
        let children_hash = if child_hashes.is_empty() { [0; 2] } else { spooky_of(&[&children_bytes]) };
        headers.extend_from_slice(&hash_bytes(&[props_hash, children_hash]));
        kids.push(self.og.data(&headers));
        let group = self.og.group(&kids);
        let own = spooky_of(&[&children_bytes, &hash_bytes(&[props_hash]), o.meta.as_bytes(), o.name.as_bytes()]);
        Ok((group, own))
    }

    /// Writes the tree under the top object (`top.name` / `top.meta` are
    /// not stored) and the archive tables; returns the file bytes.
    pub fn finish(mut self, top: &Obj, archive_meta: &str) -> Result<Vec<u8>, String> {
        check_meta("archive", archive_meta)?;
        let (top_group, _) = self.write_obj(top, 0)?;
        let v0 = self.og.data(&FILE_VERSION.to_le_bytes());
        let v1 = self.og.data(&LIBRARY_VERSION.to_le_bytes());
        let md = self.og.data(archive_meta.as_bytes());
        let mut tsb = Vec::new();
        for t in &self.ts {
            tsb.extend_from_slice(&t.max.to_le_bytes());
            tsb.extend_from_slice(&t.tpc.to_le_bytes());
            tsb.extend_from_slice(&(t.times.len() as u32).to_le_bytes());
            for x in &t.times {
                tsb.extend_from_slice(&x.to_le_bytes());
            }
        }
        let tsd = self.og.data(&tsb);
        let mut im = Vec::new();
        for m in &self.meta_map {
            im.push(m.len() as u8);
            im.extend_from_slice(m.as_bytes());
        }
        let imd = self.og.data(&im);
        let root = self.og.group(&[v0, v1, top_group, md, tsd, imd]);
        Ok(self.og.finish(root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn murmur3_reference_vectors() {
        // MurmurHash3_x64_128 with seed 0, from the reference implementation.
        assert_eq!(murmur3_x64_128(b""), [0, 0]);
        let h = murmur3_x64_128(b"hello");
        assert_eq!(h, [0xcbd8_a7b3_41bd_9b02, 0x5b1e_906a_48ae_1d19]);
        let h = murmur3_x64_128(b"The quick brown fox jumps over the lazy dog");
        assert_eq!(h, [0xe34b_bc7b_bc07_1b6c, 0x7a43_3ca9_c49a_9347]);
    }

    #[test]
    fn spooky_incremental_equals_one_shot_and_final_is_pure() {
        let msg: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
        for n in [0usize, 1, 15, 16, 31, 32, 95, 96, 191, 192, 193, 300, 1000] {
            let one = spooky_of(&[&msg[..n]]);
            for cut in [0usize, 1, 7, 96, 150, 191, 192, 500] {
                let cut = cut.min(n);
                let mut s = Spooky::new();
                s.update(&msg[..cut]);
                let _ = s.finish();
                s.update(&msg[cut..n]);
                assert_eq!(s.finish(), one, "n {n} cut {cut}");
            }
        }
    }

    #[test]
    fn metadata_text_is_sorted_and_skips_empty_values() {
        assert_eq!(meta(&[("b", "2"), ("a", "1"), ("c", "")]), "a=1;b=2");
        assert_eq!(sanitize("a;b=c"), "a_b_c");
        assert!(check_meta("x", "a=1;b").is_err());
    }
}
