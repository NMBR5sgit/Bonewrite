//! Little-endian byte reader shared by the PMX, PMD and VMD parsers.
//!
//! Every read is bounds-checked; a short file is a format error naming the
//! field and byte offset, never a panic. Element counts are checked
//! against the bytes left before anything is allocated, so a corrupt count
//! cannot request gigabytes.

use encoding_rs::SHIFT_JIS;

pub struct Rd<'a> {
    b: &'a [u8],
    pub p: usize,
    /// Set when some text was not valid in its declared encoding (decoded
    /// with U+FFFD replacements).
    pub lossy_text: bool,
}

pub type R<T> = Result<T, String>;

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0, lossy_text: false }
    }
    pub fn remaining(&self) -> usize {
        self.b.len() - self.p
    }
    pub fn at_end(&self) -> bool {
        self.p >= self.b.len()
    }
    pub fn take(&mut self, n: usize, what: &str) -> R<&'a [u8]> {
        if n > self.remaining() {
            return Err(format!("the file ends at byte {} while reading {what} ({n} byte(s) needed, {} left)", self.b.len(), self.remaining()));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self, what: &str) -> R<[u8; N]> {
        let s = self.take(N, what)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }
    pub fn u8(&mut self, what: &str) -> R<u8> {
        Ok(self.arr::<1>(what)?[0])
    }
    pub fn i8(&mut self, what: &str) -> R<i8> {
        Ok(i8::from_le_bytes(self.arr(what)?))
    }
    pub fn u16(&mut self, what: &str) -> R<u16> {
        Ok(u16::from_le_bytes(self.arr(what)?))
    }
    pub fn i16(&mut self, what: &str) -> R<i16> {
        Ok(i16::from_le_bytes(self.arr(what)?))
    }
    pub fn u32(&mut self, what: &str) -> R<u32> {
        Ok(u32::from_le_bytes(self.arr(what)?))
    }
    pub fn i32(&mut self, what: &str) -> R<i32> {
        Ok(i32::from_le_bytes(self.arr(what)?))
    }
    pub fn f32(&mut self, what: &str) -> R<f32> {
        Ok(f32::from_le_bytes(self.arr(what)?))
    }
    pub fn v2(&mut self, what: &str) -> R<[f32; 2]> {
        Ok([self.f32(what)?, self.f32(what)?])
    }
    pub fn v3(&mut self, what: &str) -> R<[f32; 3]> {
        Ok([self.f32(what)?, self.f32(what)?, self.f32(what)?])
    }
    pub fn v4(&mut self, what: &str) -> R<[f32; 4]> {
        Ok([self.f32(what)?, self.f32(what)?, self.f32(what)?, self.f32(what)?])
    }

    /// A signed 32-bit element count (PMX) checked against the bytes left:
    /// every element takes at least `min_size` bytes.
    pub fn count_i32(&mut self, what: &str, min_size: usize) -> R<usize> {
        let at = self.p;
        let n = self.i32(what)?;
        if n < 0 {
            return Err(format!("{what} is negative ({n}) at byte {at}"));
        }
        self.check_count(n as usize, what, min_size, at)
    }
    /// An unsigned element count (PMD, VMD) checked the same way.
    pub fn count_u32(&mut self, what: &str, min_size: usize) -> R<usize> {
        let at = self.p;
        let n = self.u32(what)? as usize;
        self.check_count(n, what, min_size, at)
    }
    pub fn check_count(&self, n: usize, what: &str, min_size: usize, at: usize) -> R<usize> {
        if n.saturating_mul(min_size.max(1)) > self.remaining() {
            return Err(format!("{what} {n} at byte {at} needs at least {} byte(s), only {} left", n.saturating_mul(min_size.max(1)), self.remaining()));
        }
        Ok(n)
    }

    /// A fixed-size Shift-JIS field, cut at the first NUL. Returns the
    /// decoded text and the raw bytes before the NUL (VMD names are matched
    /// on bytes, see `vmd`).
    pub fn sjis(&mut self, n: usize, what: &str) -> R<(String, Vec<u8>)> {
        let raw = self.take(n, what)?;
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        let bytes = &raw[..end];
        let (mut text, had_errors) = SHIFT_JIS.decode_without_bom_handling(bytes);
        if had_errors {
            // MMD cuts names at a byte count, which may split the last
            // double-byte character; that lead byte alone is not an error.
            let whole = sjis_truncate(bytes, bytes.len());
            let (t2, e2) = SHIFT_JIS.decode_without_bom_handling(whole);
            if !e2 && whole.len() + 1 == bytes.len() {
                text = t2;
            } else {
                self.lossy_text = true;
            }
        }
        Ok((text.into_owned(), bytes.to_vec()))
    }
}

/// Shift-JIS bytes of `s` (unmappable characters become HTML numeric
/// references, as encoding_rs specifies; they never match a VMD name).
pub fn sjis_bytes(s: &str) -> Vec<u8> {
    SHIFT_JIS.encode(s).0.into_owned()
}

/// The first `n` bytes of a Shift-JIS byte string without splitting a
/// double-byte character (lead bytes 0x81-0x9F and 0xE0-0xFC).
pub fn sjis_truncate(b: &[u8], n: usize) -> &[u8] {
    let mut i = 0;
    while i < b.len() {
        let w = if matches!(b[i], 0x81..=0x9F | 0xE0..=0xFC) { 2 } else { 1 };
        if i + w > n {
            break;
        }
        i += w;
    }
    &b[..i.min(b.len())]
}
