//! `.blend` container layer (ADR-0068): decompression, the file header and
//! the block headers (BHead). Every fact here was checked on files written
//! by Blender 2.78, 2.80, 2.93, 3.3, 3.5, 4.0, 4.3, 4.4 and 5.3 (see the ADR).
//!
//! * A file is the raw stream, or that stream gzip-compressed (magic
//!   `1F 8B`, Blender before 3.0) or zstd-compressed (magic `28 B5 2F FD`,
//!   Blender 3.0+; several frames followed by a skippable seek-table frame).
//! * Legacy header, 12 bytes: `BLENDER`, pointer size (`_` = 4 bytes,
//!   `-` = 8 bytes), endianness (`v` = little, `V` = big), three version
//!   digits (`293` = 2.93).
//! * Large header (Blender 5.0+), 17 bytes: `BLENDER`, two digits header
//!   size (`17`), `-`, two digits file-format version (`01`), endianness,
//!   four version digits (`0503` = 5.3). Pointers are 8 bytes.
//! * Block header, legacy layout: `code[4]`, `len: i32`, `old: ptr`,
//!   `sdna: i32`, `nr: i32` (20 bytes with 4-byte pointers, 24 with 8).
//!   File-format 1 layout: `code[4]`, `sdna: i32`, `old: u64`, `len: i64`,
//!   `nr: i64` (32 bytes). The data follows the header; `ENDB` ends the file.

use std::io::Read;

/// Largest decompressed size accepted (a guard against decompression bombs).
pub const MAX_DECOMPRESSED: u64 = 2 << 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not a `.blend` file (no `BLENDER` magic after decompression).
    NotBlend,
    /// A decompression failure or a stream over [`MAX_DECOMPRESSED`].
    Compression(String),
    /// Truncated or inconsistent structure.
    Corrupt(String),
    /// A layout this reader does not know (reported, not guessed).
    Unsupported(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotBlend => write!(f, "not a Blender file (no BLENDER header)"),
            Error::Compression(m) => write!(f, "decompression failed: {m}"),
            Error::Corrupt(m) => write!(f, "corrupt .blend file: {m}"),
            Error::Unsupported(m) => write!(f, "unsupported .blend layout: {m}"),
        }
    }
}

pub fn corrupt<T>(m: impl Into<String>) -> Result<T, Error> {
    Err(Error::Corrupt(m.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Zstd,
}

impl Compression {
    pub fn of(head: &[u8]) -> Self {
        if head.starts_with(&[0x1F, 0x8B]) {
            Compression::Gzip
        } else if head.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Compression::Zstd
        } else {
            Compression::None
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Compression::None => "uncompressed",
            Compression::Gzip => "gzip",
            Compression::Zstd => "zstd",
        }
    }
}

fn read_capped(r: impl Read, cap: u64) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    r.take(cap + 1).read_to_end(&mut out).map_err(|e| Error::Compression(e.to_string()))?;
    if out.len() as u64 > cap {
        return Err(Error::Compression(format!("more than {cap} bytes when decompressed")));
    }
    Ok(out)
}

/// zstd frames one after another; skippable frames (magic `0x184D2A5?`,
/// used by Blender for its seek table) are skipped.
fn zstd_all(mut input: &[u8], cap: u64) -> Result<Vec<u8>, Error> {
    let mut out: Vec<u8> = Vec::new();
    while !input.is_empty() {
        if input.len() < 8 {
            return Err(Error::Compression("truncated zstd frame".into()));
        }
        let magic = u32::from_le_bytes([input[0], input[1], input[2], input[3]]);
        if magic & 0xFFFF_FFF0 == 0x184D_2A50 {
            let n = u32::from_le_bytes([input[4], input[5], input[6], input[7]]) as usize;
            if n > input.len() - 8 {
                return Err(Error::Compression("truncated skippable zstd frame".into()));
            }
            input = &input[8 + n..];
            continue;
        }
        let before = input.len();
        let left = cap - out.len() as u64;
        let mut dec = ruzstd::decoding::StreamingDecoder::new(&mut input).map_err(|e| Error::Compression(e.to_string()))?;
        let mut chunk = Vec::new();
        (&mut dec).take(left + 1).read_to_end(&mut chunk).map_err(|e| Error::Compression(e.to_string()))?;
        drop(dec);
        if chunk.len() as u64 > left {
            return Err(Error::Compression(format!("more than {cap} bytes when decompressed")));
        }
        out.extend_from_slice(&chunk);
        if input.len() == before {
            return Err(Error::Compression("zstd frame made no progress".into()));
        }
    }
    Ok(out)
}

/// The raw `.blend` stream of `bytes` (decompressed when needed).
pub fn decompress(bytes: &[u8], cap: u64) -> Result<(std::borrow::Cow<'_, [u8]>, Compression), Error> {
    let c = Compression::of(bytes);
    let data = match c {
        Compression::None => std::borrow::Cow::Borrowed(bytes),
        Compression::Gzip => std::borrow::Cow::Owned(read_capped(flate2::read::MultiGzDecoder::new(bytes), cap)?),
        Compression::Zstd => std::borrow::Cow::Owned(zstd_all(bytes, cap)?),
    };
    Ok((data, c))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Header length in bytes (12 or 17).
    pub len: usize,
    pub ptr_size: usize,
    pub little_endian: bool,
    /// Blender version times 100 (293 = 2.93, 503 = 5.3).
    pub version: u32,
    /// 0 for the legacy layout, else the file-format version (1).
    pub format: u32,
}

impl Header {
    pub fn version_string(&self) -> String {
        format!("{}.{}", self.version / 100, self.version % 100)
    }
}

fn digits(b: &[u8]) -> Option<u32> {
    b.iter().try_fold(0u32, |a, &c| c.is_ascii_digit().then(|| a * 10 + (c - b'0') as u32))
}

pub fn parse_header(d: &[u8]) -> Result<Header, Error> {
    if !d.starts_with(b"BLENDER") {
        return Err(Error::NotBlend);
    }
    if d.len() < 12 {
        return corrupt("header truncated");
    }
    let endian = |c: u8| match c {
        b'v' => Ok(true),
        b'V' => Ok(false),
        _ => Err(Error::Corrupt(format!("unknown endianness byte 0x{c:02x}"))),
    };
    match d[7] {
        b'_' | b'-' => {
            let version = digits(&d[9..12]).ok_or_else(|| Error::Corrupt("header version is not three digits".into()))?;
            Ok(Header { len: 12, ptr_size: if d[7] == b'_' { 4 } else { 8 }, little_endian: endian(d[8])?, version, format: 0 })
        }
        c if c.is_ascii_digit() => {
            let len = digits(&d[7..9]).ok_or_else(|| Error::Corrupt("header size is not two digits".into()))? as usize;
            if len != 17 || d.len() < 17 {
                return Err(Error::Unsupported(format!("header size {len} (only the 17-byte header is known)")));
            }
            if d[9] != b'-' {
                return corrupt("header separator missing");
            }
            let format = digits(&d[10..12]).ok_or_else(|| Error::Corrupt("file format version is not two digits".into()))?;
            if format != 1 {
                return Err(Error::Unsupported(format!("file format version {format} (only 01 is known)")));
            }
            let version = digits(&d[13..17]).ok_or_else(|| Error::Corrupt("header version is not four digits".into()))?;
            Ok(Header { len, ptr_size: 8, little_endian: endian(d[12])?, version, format })
        }
        c => corrupt(format!("unknown pointer-size byte 0x{c:02x}")),
    }
}

/// One file block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BHead {
    pub code: [u8; 4],
    pub sdna: u32,
    pub old: u64,
    /// Data length in bytes.
    pub len: usize,
    pub nr: usize,
    /// Offset of the data in the stream.
    pub at: usize,
}

impl BHead {
    /// The two-letter ID code (`OB`, `ME`, ...) when the block is an ID.
    pub fn id_code(&self) -> Option<[u8; 2]> {
        (self.code[2] == 0 && self.code[3] == 0 && self.code[0].is_ascii_uppercase()).then_some([self.code[0], self.code[1]])
    }
}

/// Little/big endian readers over a byte slice; out-of-range reads are `None`.
#[derive(Debug, Clone, Copy)]
pub struct Endian(pub bool);

impl Endian {
    pub fn bytes<const N: usize>(self, d: &[u8], at: usize) -> Option<[u8; N]> {
        let s: [u8; N] = d.get(at..at.checked_add(N)?)?.try_into().ok()?;
        Some(s)
    }
    pub fn u16(self, d: &[u8], at: usize) -> Option<u16> {
        self.bytes::<2>(d, at).map(|b| if self.0 { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }
    pub fn u32(self, d: &[u8], at: usize) -> Option<u32> {
        self.bytes::<4>(d, at).map(|b| if self.0 { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
    pub fn u64(self, d: &[u8], at: usize) -> Option<u64> {
        self.bytes::<8>(d, at).map(|b| if self.0 { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) })
    }
    pub fn f32(self, d: &[u8], at: usize) -> Option<f32> {
        self.u32(d, at).map(f32::from_bits)
    }
    pub fn f64(self, d: &[u8], at: usize) -> Option<f64> {
        self.u64(d, at).map(f64::from_bits)
    }
    pub fn ptr(self, d: &[u8], at: usize, size: usize) -> Option<u64> {
        if size == 4 { self.u32(d, at).map(u64::from) } else { self.u64(d, at) }
    }
}

/// Every block up to `ENDB`.
pub fn parse_blocks(d: &[u8], h: &Header) -> Result<Vec<BHead>, Error> {
    let e = Endian(h.little_endian);
    let mut out = Vec::new();
    let mut at = h.len;
    loop {
        let hl = if h.format >= 1 { 32 } else { 16 + h.ptr_size };
        if at.checked_add(hl).is_none_or(|end| end > d.len()) {
            // Some writers stop right after the ENDB code.
            if d.get(at..at + 4) == Some(b"ENDB") {
                break;
            }
            return corrupt(format!("block header at byte {at} is truncated (no ENDB block)"));
        }
        let code: [u8; 4] = d[at..at + 4].try_into().unwrap_or([0; 4]);
        let (sdna, old, len, nr) = if h.format >= 1 {
            let len = e.u64(d, at + 16).unwrap_or(u64::MAX);
            let nr = e.u64(d, at + 24).unwrap_or(u64::MAX);
            (e.u32(d, at + 4).unwrap_or(0), e.u64(d, at + 8).unwrap_or(0), len, nr)
        } else {
            let len = e.u32(d, at + 4).unwrap_or(0) as i32;
            let p = h.ptr_size;
            let old = e.ptr(d, at + 8, p).unwrap_or(0);
            let sdna = e.u32(d, at + 8 + p).unwrap_or(0);
            let nr = e.u32(d, at + 12 + p).unwrap_or(0) as i32;
            if len < 0 || nr < 0 {
                return corrupt(format!("block at byte {at} has a negative length or count"));
            }
            (sdna, old, len as u64, nr as u64)
        };
        if &code == b"ENDB" {
            break;
        }
        let data = at + hl;
        let len = usize::try_from(len).ok().filter(|&l| l <= d.len() - data).ok_or_else(|| {
            Error::Corrupt(format!("block {} at byte {at} claims {len} bytes past the end of the file", String::from_utf8_lossy(&code).trim_end_matches('\0')))
        })?;
        let nr = usize::try_from(nr).map_err(|_| Error::Corrupt(format!("block at byte {at} has an invalid count")))?;
        out.push(BHead { code, sdna, old, len, nr, at: data });
        at = data + len;
    }
    Ok(out)
}
