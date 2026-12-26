//! Alembic archive layer over Ogawa (`lib/Alembic/AbcCoreOgawa`, ADR-0063).
//!
//! * Archive root group (`ArImpl.cpp`, `ArImpl::init`): child 0 data = the
//!   Alembic Ogawa file version (`i32`, 0 or 1), 1 data = the library
//!   version (`i32` >= 9999), 2 group = the top object, 3 data = archive
//!   metadata, 4 data = time samplings, 5 data = indexed metadata.
//! * Object group (`OrData.cpp`, `OrData::OrData` / `OrData::getChild`):
//!   child 0 group = the object's top compound property, children
//!   1..n-2 = child objects (header `i` -> child `i + 1`), last data =
//!   child object headers followed by two 16-byte digests
//!   (`ReadUtil.cpp`, `ReadObjectHeaders`).
//! * Compound property group (`CprData.cpp`): child `i` = the group of
//!   property header `i`, last data = property headers
//!   (`ReadUtil.cpp`, `ReadPropertyHeaders`: packed info word with property
//!   type, size hint, POD, time sampling flag, changed-index flags, extent
//!   and metadata index).
//! * Scalar property group (`SprImpl.cpp`): one data block per stored
//!   sample; array property group (`AprImpl.cpp`): data `2k` = values,
//!   data `2k + 1` = dimensions (`u64` each, empty = rank 1 from size).
//!   Every sample block starts with a 16-byte digest (`ReadData`). A sample
//!   index maps to a stored index through the first/last changed indices
//!   (`AbcCoreOgawa/Foundation.h`, `PropertyHeaderAndFriends::verifyIndex`).
//! * Time samplings (`ReadTimeSamplesAndMax`): per entry `u32` max sample
//!   count, `f64` time per cycle, `u32` count and that many `f64` times;
//!   acyclic when the time per cycle is `f64::MAX / 32`
//!   (`AbcCoreAbstract/TimeSamplingType.cpp`); sample times as in
//!   `AbcCoreAbstract/TimeSampling.cpp`, `TimeSampling::getSampleTime`.
//! * Metadata (`AbcCoreAbstract/MetaData.h`, `Util/TokenMap.cpp`):
//!   `key=value` pairs joined by `;`.
//!
//! The object tree with every property header is read eagerly (small);
//! sample bytes are read on demand. Depth and object/property counts are
//! capped so a hostile file cannot exhaust the stack or memory.

use crate::ogawa::{Child, Error, Ogawa, corrupt};

/// Library versions older than this are refused (`ArImpl::init`).
pub const MIN_LIBRARY_VERSION: i32 = 9999;
/// Newest Alembic Ogawa file version (`ALEMBIC_OGAWA_FILE_VERSION`).
pub const MAX_FILE_VERSION: i32 = 1;
/// `TimeSamplingType::AcyclicTimePerCycle()`.
pub const ACYCLIC_TIME_PER_CYCLE: f64 = f64::MAX / 32.0;
/// Nesting limit for objects and compound properties.
pub const MAX_DEPTH: usize = 256;
/// Limit on objects plus properties in one archive.
pub const MAX_NODES: usize = 1_000_000;

// ------------------------------------------------------------------ metadata

/// Ordered `key=value` pairs; the first occurrence of a key wins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetaData(pub Vec<(String, String)>);

impl MetaData {
    pub fn parse(s: &str) -> Self {
        let mut out: Vec<(String, String)> = Vec::new();
        for pair in s.split(';') {
            if let Some((k, v)) = pair.split_once('=')
                && !out.iter().any(|(x, _)| x == k)
            {
                out.push((k.to_string(), v.to_string()));
            }
        }
        Self(out)
    }
    /// The value of `key`, `""` when absent (Alembic's convention).
    pub fn get(&self, key: &str) -> &str {
        self.0.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str())
    }
}

// ------------------------------------------------------------------ time sampling

#[derive(Debug, Clone, PartialEq)]
pub struct TimeSampling {
    /// Highest sample count of any property using this sampling.
    pub max_samples: u32,
    pub time_per_cycle: f64,
    /// Sample times of one cycle (all times when acyclic).
    pub times: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplingKind {
    Uniform,
    Cyclic,
    Acyclic,
}

impl Default for TimeSampling {
    /// The identity sampling (uniform, 1 s per sample, starting at 0).
    fn default() -> Self {
        Self { max_samples: 0, time_per_cycle: 1.0, times: vec![0.0] }
    }
}

impl TimeSampling {
    pub fn kind(&self) -> SamplingKind {
        if self.time_per_cycle == ACYCLIC_TIME_PER_CYCLE {
            SamplingKind::Acyclic
        } else if self.times.len() <= 1 {
            SamplingKind::Uniform
        } else {
            SamplingKind::Cyclic
        }
    }
    /// Time in seconds of sample `i` (`None` past the end of acyclic times).
    pub fn sample_time(&self, i: usize) -> Option<f64> {
        let first = *self.times.first()?;
        match self.kind() {
            SamplingKind::Uniform => Some(first + self.time_per_cycle * i as f64),
            SamplingKind::Acyclic => self.times.get(i).copied(),
            SamplingKind::Cyclic => {
                let n = self.times.len();
                Some(self.times[i % n] + self.time_per_cycle * (i / n) as f64)
            }
        }
    }
}

// ------------------------------------------------------------------ POD

/// Plain old data types (`Util/PlainOldDataType.h`, `ReadPropertyHeaders`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pod {
    Bool,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F16,
    F32,
    F64,
    String,
    Wstring,
}

impl Pod {
    fn from_code(c: u32) -> Option<Self> {
        use Pod::*;
        Some(match c {
            0 => Bool,
            1 => U8,
            2 => I8,
            3 => U16,
            4 => I16,
            5 => U32,
            6 => I32,
            7 => U64,
            8 => I64,
            9 => F16,
            10 => F32,
            11 => F64,
            12 => String,
            13 => Wstring,
            _ => return None,
        })
    }
    /// The `PlainOldDataType` code stored in property headers.
    pub fn code(self) -> u32 {
        self as u32
    }
    /// Bytes per element (strings: 1 / 4 per code unit).
    pub fn size(self) -> usize {
        use Pod::*;
        match self {
            Bool | U8 | I8 | String => 1,
            U16 | I16 | F16 => 2,
            U32 | I32 | F32 | Wstring => 4,
            U64 | I64 | F64 => 8,
        }
    }
    pub fn is_string(self) -> bool {
        matches!(self, Pod::String | Pod::Wstring)
    }
    pub fn name(self) -> &'static str {
        use Pod::*;
        match self {
            Bool => "bool",
            U8 => "uint8",
            I8 => "int8",
            U16 => "uint16",
            I16 => "int16",
            U32 => "uint32",
            I32 => "int32",
            U64 => "uint64",
            I64 => "int64",
            F16 => "float16",
            F32 => "float32",
            F64 => "float64",
            String => "string",
            Wstring => "wstring",
        }
    }
}

/// IEEE 754 binary16 -> f32 (exact).
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exp = (h >> 10) & 0x1f;
    let man = f32::from(h & 0x3ff);
    match exp {
        0 => sign * man * 2f32.powi(-24),
        0x1f if man == 0.0 => sign * f32::INFINITY,
        0x1f => f32::NAN,
        e => sign * (1.0 + man / 1024.0) * 2f32.powi(i32::from(e) - 15),
    }
}

// ------------------------------------------------------------------ tree

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropType {
    Compound,
    Scalar,
    Array,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prop {
    pub name: String,
    pub meta: MetaData,
    pub ty: PropType,
    pub pod: Pod,
    pub extent: usize,
    /// Number of samples (`nextSampleIndex`).
    pub num_samples: u32,
    first_changed: u32,
    last_changed: u32,
    /// Index into [`Archive::time_samplings`].
    pub time_sampling: usize,
    /// Sub-properties (compounds only).
    pub children: Vec<Prop>,
    group: u64,
}

impl Prop {
    /// Whether every sample holds the same value.
    pub fn is_constant(&self) -> bool {
        self.first_changed == 0
    }
    pub fn child(&self, name: &str) -> Option<&Prop> {
        self.children.iter().find(|p| p.name == name)
    }
    /// Stored sample block of sample `i` (`verifyIndex`).
    fn stored_index(&self, i: u32) -> Result<usize, Error> {
        if i >= self.num_samples {
            return Err(corrupt(format!("property '{}': sample {i} of {}", self.name, self.num_samples)));
        }
        let (f, l) = (self.first_changed, self.last_changed);
        Ok(if i < f || (f == 0 && l == 0) {
            0
        } else if i >= l {
            l.saturating_sub(f) as usize + 1
        } else {
            (i - f) as usize + 1
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub name: String,
    /// Absolute path, e.g. `/Cube/CubeMesh`.
    pub path: String,
    pub meta: MetaData,
    /// Properties of the object's top compound.
    pub props: Vec<Prop>,
    pub children: Vec<Object>,
}

impl Object {
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }
    pub fn schema(&self) -> &str {
        self.meta.get("schema")
    }
}

/// One stored sample.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample<'a> {
    pub pod: Pod,
    pub extent: usize,
    /// Payload without the 16-byte digest.
    pub bytes: &'a [u8],
    /// Array dimensions (scalar samples: `[1]`).
    pub dims: Vec<u64>,
}

impl Sample<'_> {
    /// Numeric values as f64 (`extent` per element, element-major).
    pub fn f64s(&self) -> Result<Vec<f64>, Error> {
        let n = self.pod.size();
        if self.pod.is_string() {
            return Err(corrupt(format!("{} data where numbers were expected", self.pod.name())));
        }
        if !self.bytes.len().is_multiple_of(n) {
            return Err(corrupt(format!("{} bytes are not a whole number of {} values", self.bytes.len(), self.pod.name())));
        }
        let c = self.bytes.chunks_exact(n);
        Ok(match self.pod {
            Pod::Bool | Pod::U8 => c.map(|b| f64::from(b[0])).collect(),
            Pod::I8 => c.map(|b| f64::from(b[0] as i8)).collect(),
            Pod::U16 => c.map(|b| f64::from(u16::from_le_bytes([b[0], b[1]]))).collect(),
            Pod::I16 => c.map(|b| f64::from(i16::from_le_bytes([b[0], b[1]]))).collect(),
            Pod::F16 => c.map(|b| f64::from(f16_to_f32(u16::from_le_bytes([b[0], b[1]])))).collect(),
            Pod::U32 => c.map(|b| f64::from(u32::from_le_bytes(b.try_into().expect("4")))).collect(),
            Pod::I32 => c.map(|b| f64::from(i32::from_le_bytes(b.try_into().expect("4")))).collect(),
            Pod::F32 => c.map(|b| f64::from(f32::from_le_bytes(b.try_into().expect("4")))).collect(),
            Pod::U64 => c.map(|b| u64::from_le_bytes(b.try_into().expect("8")) as f64).collect(),
            Pod::I64 => c.map(|b| i64::from_le_bytes(b.try_into().expect("8")) as f64).collect(),
            Pod::F64 => c.map(|b| f64::from_le_bytes(b.try_into().expect("8"))).collect(),
            Pod::String | Pod::Wstring => unreachable!("rejected above"),
        })
    }
    /// Integer values (indices, counts); floats are rejected.
    pub fn i64s(&self) -> Result<Vec<i64>, Error> {
        let n = self.pod.size();
        if !matches!(self.pod, Pod::Bool | Pod::U8 | Pod::I8 | Pod::U16 | Pod::I16 | Pod::U32 | Pod::I32 | Pod::U64 | Pod::I64) {
            return Err(corrupt(format!("{} data where integers were expected", self.pod.name())));
        }
        if !self.bytes.len().is_multiple_of(n) {
            return Err(corrupt(format!("{} bytes are not a whole number of {} values", self.bytes.len(), self.pod.name())));
        }
        let c = self.bytes.chunks_exact(n);
        Ok(match self.pod {
            Pod::Bool | Pod::U8 => c.map(|b| i64::from(b[0])).collect(),
            Pod::I8 => c.map(|b| i64::from(b[0] as i8)).collect(),
            Pod::U16 => c.map(|b| i64::from(u16::from_le_bytes([b[0], b[1]]))).collect(),
            Pod::I16 => c.map(|b| i64::from(i16::from_le_bytes([b[0], b[1]]))).collect(),
            Pod::U32 => c.map(|b| i64::from(u32::from_le_bytes(b.try_into().expect("4")))).collect(),
            Pod::I32 => c.map(|b| i64::from(i32::from_le_bytes(b.try_into().expect("4")))).collect(),
            // Values above i64::MAX saturate; they are invalid as indices anyway.
            Pod::U64 => c.map(|b| i64::try_from(u64::from_le_bytes(b.try_into().expect("8"))).unwrap_or(i64::MAX)).collect(),
            Pod::I64 => c.map(|b| i64::from_le_bytes(b.try_into().expect("8"))).collect(),
            _ => unreachable!("rejected above"),
        })
    }
    /// NUL-terminated strings (`ReadData`); wstrings are UTF-32 code units.
    pub fn strings(&self) -> Result<Vec<String>, Error> {
        match self.pod {
            Pod::String => {
                let mut out = Vec::new();
                let mut rest = self.bytes;
                while let Some(end) = rest.iter().position(|&b| b == 0) {
                    out.push(String::from_utf8_lossy(&rest[..end]).into_owned());
                    rest = &rest[end + 1..];
                }
                Ok(out)
            }
            Pod::Wstring => {
                let mut out = Vec::new();
                let mut cur = String::new();
                for b in self.bytes.as_chunks::<4>().0 {
                    let u = u32::from_le_bytes(*b);
                    if u == 0 {
                        out.push(std::mem::take(&mut cur));
                    } else {
                        cur.push(char::from_u32(u).unwrap_or('\u{FFFD}'));
                    }
                }
                Ok(out)
            }
            p => Err(corrupt(format!("{} data where strings were expected", p.name()))),
        }
    }
}

// ------------------------------------------------------------------ archive

#[derive(Debug, Clone)]
pub struct Archive<'a> {
    og: Ogawa<'a>,
    /// Alembic Ogawa file version (0 or 1).
    pub file_version: i32,
    /// Alembic library version that wrote the file (e.g. 10708 = 1.7.8).
    pub library_version: i32,
    pub meta: MetaData,
    /// Index 0 always exists (the identity sampling when the file has none).
    pub time_samplings: Vec<TimeSampling>,
    /// The top object (`/`); its children are the scene roots.
    pub top: Object,
}

struct Budget {
    left: usize,
}

impl Budget {
    fn take(&mut self) -> Result<(), Error> {
        self.left = self.left.checked_sub(1).ok_or_else(|| corrupt(format!("more than {MAX_NODES} objects and properties")))?;
        Ok(())
    }
}

fn le_u32(b: &[u8], pos: usize) -> Result<u32, Error> {
    b.get(pos..pos + 4).map(|x| u32::from_le_bytes(x.try_into().expect("4"))).ok_or_else(|| corrupt("truncated header"))
}

fn le_f64(b: &[u8], pos: usize) -> Result<f64, Error> {
    b.get(pos..pos + 8).map(|x| f64::from_le_bytes(x.try_into().expect("8"))).ok_or_else(|| corrupt("truncated time sampling"))
}

/// `GetUint32WithHint`: 1, 2 or 4 bytes.
fn hinted(b: &[u8], hint: u32, pos: &mut usize) -> Result<u32, Error> {
    let (n, v) = match hint {
        0 => (1, b.get(*pos).map(|&x| u32::from(x))),
        1 => (2, b.get(*pos..*pos + 2).map(|x| u32::from(u16::from_le_bytes([x[0], x[1]])))),
        2 => (4, b.get(*pos..*pos + 4).map(|x| u32::from_le_bytes(x.try_into().expect("4")))),
        _ => (0, None),
    };
    let v = v.ok_or_else(|| corrupt("property header: bad or truncated sized integer"))?;
    *pos += n;
    Ok(v)
}

pub fn parse_time_samplings(b: &[u8]) -> Result<Vec<TimeSampling>, Error> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < b.len() {
        let max_samples = le_u32(b, pos)?;
        let time_per_cycle = le_f64(b, pos + 4)?;
        let n = le_u32(b, pos + 12)? as usize;
        pos += 16;
        if n < 1 || n > (b.len() - pos) / 8 {
            return Err(corrupt(format!("time sampling {} lists {n} sample times", out.len())));
        }
        let times: Vec<f64> = (0..n).map(|i| le_f64(b, pos + i * 8)).collect::<Result<_, _>>()?;
        pos += n * 8;
        if times.windows(2).any(|w| w[0].partial_cmp(&w[1]) != Some(std::cmp::Ordering::Less)) || times.iter().any(|t| !t.is_finite()) {
            return Err(corrupt(format!("time sampling {}: sample times are not finite and strictly increasing", out.len())));
        }
        if !(time_per_cycle.is_finite() && time_per_cycle > 0.0) {
            return Err(corrupt(format!("time sampling {}: time per cycle {time_per_cycle} is not positive", out.len())));
        }
        out.push(TimeSampling { max_samples, time_per_cycle, times });
    }
    if out.is_empty() {
        out.push(TimeSampling::default());
    }
    Ok(out)
}

pub fn parse_indexed_metadata(b: &[u8]) -> Result<Vec<MetaData>, Error> {
    if b.len() > 65536 {
        return Err(corrupt("the indexed metadata block is larger than 64 KiB"));
    }
    let mut out = vec![MetaData::default()];
    let mut pos = 0usize;
    while pos < b.len() {
        let n = usize::from(b[pos]);
        pos += 1;
        let s = b.get(pos..pos + n).ok_or_else(|| corrupt("indexed metadata string runs past its block"))?;
        out.push(MetaData::parse(&String::from_utf8_lossy(s)));
        pos += n;
    }
    Ok(out)
}

impl<'a> Archive<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, Error> {
        let og = Ogawa::open(bytes)?;
        let root = og.children(og.root)?;
        let shape_ok =
            root.len() > 5 && root[0].is_data() && root[1].is_data() && root[2].is_group() && root[3].is_data() && root[4].is_data() && root[5].is_data();
        if !shape_ok {
            return Err(corrupt(
                "the root group is not an Alembic archive (expected 6 children: versions, top object, metadata, time samplings, indexed metadata)",
            ));
        }
        let data = |c: Child| match c {
            Child::Data(p) => og.data(p),
            Child::Group(_) => Err(corrupt("expected data, found a group")),
        };
        let i32_of = |c: Child| -> Result<Option<i32>, Error> {
            let d = data(c)?;
            Ok((d.len() == 4).then(|| i32::from_le_bytes(d.try_into().expect("4"))))
        };
        let file_version = i32_of(root[0])?.ok_or_else(|| corrupt("missing Alembic file version"))?;
        if !(0..=MAX_FILE_VERSION).contains(&file_version) {
            return Err(Error::Version(format!("Alembic Ogawa file version {file_version} (supported: 0 to {MAX_FILE_VERSION})")));
        }
        let library_version = i32_of(root[1])?.unwrap_or(0);
        if library_version < MIN_LIBRARY_VERSION {
            return Err(Error::Version(format!("Alembic library version {library_version} (at least {MIN_LIBRARY_VERSION} required)")));
        }
        let time_samplings = parse_time_samplings(data(root[4])?)?;
        let indexed = parse_indexed_metadata(data(root[5])?)?;
        let meta = MetaData::parse(&String::from_utf8_lossy(data(root[3])?));
        let Child::Group(top_pos) = root[2] else { unreachable!("checked above") };
        let mut ar = Self {
            og,
            file_version,
            library_version,
            meta,
            time_samplings,
            top: Object { name: "ABC".into(), path: "/".into(), meta: MetaData::default(), props: Vec::new(), children: Vec::new() },
        };
        let mut budget = Budget { left: MAX_NODES };
        let (props, children) = ar.read_object(top_pos, "", &indexed, 0, &mut budget)?;
        ar.top.props = props;
        ar.top.children = children;
        Ok(ar)
    }

    fn read_object(&self, pos: u64, path: &str, indexed: &[MetaData], depth: usize, budget: &mut Budget) -> Result<(Vec<Prop>, Vec<Object>), Error> {
        if depth > MAX_DEPTH {
            return Err(corrupt(format!("objects nested deeper than {MAX_DEPTH}")));
        }
        let kids = self.og.children(pos)?;
        let props = match kids.first() {
            Some(Child::Group(g)) => self.read_compound(*g, indexed, depth, budget)?,
            _ => Vec::new(),
        };
        let mut children = Vec::new();
        if let Some(Child::Data(d)) = kids.last().copied() {
            let b = self.og.data(d)?;
            if b.len() > 32 {
                let b = &b[..b.len() - 32];
                let mut at = 0usize;
                let mut i = 0usize;
                while at < b.len() {
                    budget.take()?;
                    let n = le_u32(b, at)? as usize;
                    at += 4;
                    if n == 0 || at + n + 1 > b.len() {
                        return Err(corrupt(format!("{path}/: object header {i} has a bad name size")));
                    }
                    let name = String::from_utf8_lossy(&b[at..at + n]).into_owned();
                    at += n;
                    let mi = b[at];
                    at += 1;
                    let meta = if mi == 0xff {
                        let m = le_u32(b, at)? as usize;
                        at += 4;
                        let s = b.get(at..at + m).ok_or_else(|| corrupt(format!("{path}/{name}: metadata runs past its block")))?;
                        at += m;
                        MetaData::parse(&String::from_utf8_lossy(s))
                    } else {
                        indexed.get(usize::from(mi)).cloned().ok_or_else(|| corrupt(format!("{path}/{name}: metadata index {mi} is out of range")))?
                    };
                    let child_path = format!("{path}/{name}");
                    let Some(Child::Group(g)) = kids.get(i + 1).copied() else {
                        return Err(corrupt(format!("{child_path}: the object has no data group")));
                    };
                    let (props, grand) = self.read_object(g, &child_path, indexed, depth + 1, budget)?;
                    children.push(Object { name, path: child_path, meta, props, children: grand });
                    i += 1;
                }
            }
        }
        Ok((props, children))
    }

    fn read_compound(&self, pos: u64, indexed: &[MetaData], depth: usize, budget: &mut Budget) -> Result<Vec<Prop>, Error> {
        if depth > MAX_DEPTH {
            return Err(corrupt(format!("compound properties nested deeper than {MAX_DEPTH}")));
        }
        let kids = self.og.children(pos)?;
        let Some(Child::Data(d)) = kids.last().copied() else { return Ok(Vec::new()) };
        let b = self.og.data(d)?;
        let mut out = Vec::new();
        let mut at = 0usize;
        while at < b.len() {
            budget.take()?;
            let info = le_u32(b, at)?;
            at += 4;
            let ty = match info & 3 {
                0 => PropType::Compound,
                1 => PropType::Scalar,
                _ => PropType::Array,
            };
            let hint = (info & 0xc) >> 2;
            let (mut pod, mut extent, mut num_samples, mut first_changed, mut last_changed, mut ts) = (Pod::U8, 0usize, 0u32, 0u32, 0u32, 0usize);
            if ty != PropType::Compound {
                let code = (info & 0xf0) >> 4;
                pod = Pod::from_code(code).ok_or_else(|| corrupt(format!("property header {}: unknown POD code {code}", out.len())))?;
                extent = ((info & 0xff000) >> 12) as usize;
                num_samples = hinted(b, hint, &mut at)?;
                if info & 0x200 != 0 {
                    first_changed = hinted(b, hint, &mut at)?;
                    last_changed = hinted(b, hint, &mut at)?;
                } else if info & 0x800 != 0 {
                    first_changed = 0;
                    last_changed = 0;
                } else {
                    first_changed = 1;
                    last_changed = num_samples.wrapping_sub(1);
                }
                if info & 0x100 != 0 {
                    ts = hinted(b, hint, &mut at)? as usize;
                    if ts >= self.time_samplings.len() {
                        return Err(corrupt(format!("property header {}: time sampling {ts} does not exist", out.len())));
                    }
                }
            }
            let n = hinted(b, hint, &mut at)? as usize;
            if n == 0 || at + n > b.len() {
                return Err(corrupt(format!("property header {}: bad name size", out.len())));
            }
            let name = String::from_utf8_lossy(&b[at..at + n]).into_owned();
            at += n;
            let mi = ((info & 0xff00000) >> 20) as usize;
            let meta = if mi == 0xff {
                let m = hinted(b, hint, &mut at)? as usize;
                let s = b.get(at..at + m).ok_or_else(|| corrupt(format!("property '{name}': metadata runs past its block")))?;
                at += m;
                MetaData::parse(&String::from_utf8_lossy(s))
            } else {
                indexed.get(mi).cloned().ok_or_else(|| corrupt(format!("property '{name}': metadata index {mi} is out of range")))?
            };
            let group = match kids.get(out.len()).copied() {
                Some(Child::Group(g)) => g,
                _ => return Err(corrupt(format!("property '{name}' has no data group"))),
            };
            let children = if ty == PropType::Compound { self.read_compound(group, indexed, depth + 1, budget)? } else { Vec::new() };
            out.push(Prop { name, meta, ty, pod, extent, num_samples, first_changed, last_changed, time_sampling: ts, children, group });
        }
        Ok(out)
    }

    pub fn time_sampling(&self, p: &Prop) -> &TimeSampling {
        // Validated at parse time; index 0 always exists.
        &self.time_samplings[p.time_sampling.min(self.time_samplings.len() - 1)]
    }

    /// Sample `i` of a scalar or array property.
    pub fn sample(&self, p: &Prop, i: u32) -> Result<Sample<'a>, Error> {
        let k = p.stored_index(i)?;
        let kids = self.og.children(p.group)?;
        let block = |j: usize| -> Result<&'a [u8], Error> {
            match kids.get(j).copied() {
                Some(Child::Data(d)) => self.og.data(d),
                _ => Err(corrupt(format!("property '{}': stored sample {k} is missing", p.name))),
            }
        };
        let payload = |d: &'a [u8]| -> Result<&'a [u8], Error> {
            match d.len() {
                0 => Ok(&[][..]),
                1..16 => Err(corrupt(format!("property '{}': sample shorter than its 16-byte key", p.name))),
                _ => Ok(&d[16..]),
            }
        };
        let elem = p.pod.size() * p.extent.max(1);
        match p.ty {
            PropType::Compound => Err(corrupt(format!("property '{}' is a compound, not a sampled property", p.name))),
            PropType::Scalar => {
                let bytes = payload(block(k)?)?;
                if !p.pod.is_string() && bytes.len() != elem {
                    return Err(corrupt(format!("scalar property '{}': {} bytes, expected {elem}", p.name, bytes.len())));
                }
                Ok(Sample { pod: p.pod, extent: p.extent.max(1), bytes, dims: vec![1] })
            }
            PropType::Array => {
                let bytes = payload(block(2 * k)?)?;
                let dims_raw = match kids.get(2 * k + 1).copied() {
                    Some(Child::Data(d)) => self.og.data(d)?,
                    _ => &[][..],
                };
                let mut dims: Vec<u64> = dims_raw.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
                let points: Option<u64> = dims.iter().try_fold(1u64, |a, &d| a.checked_mul(d));
                if dims.is_empty() || (!p.pod.is_string() && points.and_then(|n| n.checked_mul(elem as u64)) != Some(bytes.len() as u64)) {
                    // ReadDimensions: rank 1 from the data size.
                    dims = vec![(bytes.len() / elem) as u64];
                }
                if !p.pod.is_string() && !bytes.len().is_multiple_of(elem) {
                    return Err(corrupt(format!("array property '{}': {} bytes are not whole {}x{} elements", p.name, bytes.len(), p.pod.name(), p.extent)));
                }
                Ok(Sample { pod: p.pod, extent: p.extent.max(1), bytes, dims })
            }
        }
    }

    /// All objects depth-first (top excluded).
    pub fn walk(&self) -> Vec<&Object> {
        fn go<'o>(o: &'o Object, out: &mut Vec<&'o Object>) {
            for c in &o.children {
                out.push(c);
                go(c, out);
            }
        }
        let mut out = Vec::new();
        go(&self.top, &mut out);
        out
    }

    /// The object at an absolute path (`/a/b`).
    pub fn find(&self, path: &str) -> Option<&Object> {
        let mut o = &self.top;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            o = o.children.iter().find(|c| c.name == part)?;
        }
        Some(o)
    }
}
