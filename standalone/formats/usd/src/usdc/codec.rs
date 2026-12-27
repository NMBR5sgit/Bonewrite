//! Crate building blocks shared by the reader and the writer (ADR-0075):
//! the `TfFastCompression` LZ4 framing and the Crate integer coding.
//!
//! Both were checked byte by byte against files written by the `pxr`
//! module bundled with Blender 5.3 (OpenUSD 26.08):
//!
//! * A compressed block is one byte with the chunk count, then either a
//!   single raw LZ4 block (count 0) or `count` chunks, each an `i32` size
//!   followed by a raw LZ4 block of at most [`MAX_CHUNK`] input bytes.
//! * Integer lists are delta coded: the most common delta (`i32`/`i64`),
//!   then a 2-bit code per value (four per byte, lowest bits first:
//!   0 common delta, 1 small, 2 medium, 3 full width), then the
//!   non-common deltas as little-endian integers (small/medium are
//!   `i8`/`i16` for 32-bit lists and `i16`/`i32` for 64-bit lists).

/// Largest input of one LZ4 chunk (`LZ4_MAX_INPUT_SIZE`).
pub const MAX_CHUNK: usize = 0x7E00_0000;

/// LZ4 never expands more than this many output bytes per input byte.
const LZ4_MAX_RATIO: usize = 255;

/// Decompress a `TfFastCompression` block into at most `max_out` bytes.
pub fn decompress(src: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let (&chunks, rest) = src.split_first().ok_or("empty compressed block")?;
    let cap = max_out.min(src.len().saturating_mul(LZ4_MAX_RATIO).saturating_add(16));
    let mut out = vec![0u8; cap];
    let mut written = 0usize;
    if chunks == 0 {
        written = lz4_flex::block::decompress_into(rest, &mut out).map_err(|e| format!("LZ4 block: {e}"))?;
    } else {
        let mut p = rest;
        for _ in 0..chunks {
            let Some((size, tail)) = p.split_first_chunk::<4>() else { return Err("truncated LZ4 chunk header".into()) };
            let n = usize::try_from(i32::from_le_bytes(*size)).map_err(|_| "negative LZ4 chunk size")?;
            let chunk = tail.get(..n).ok_or("truncated LZ4 chunk")?;
            written += lz4_flex::block::decompress_into(chunk, &mut out[written..]).map_err(|e| format!("LZ4 chunk: {e}"))?;
            p = &tail[n..];
        }
    }
    out.truncate(written);
    Ok(out)
}

/// Compress `src` the way `TfFastCompression` frames it.
pub fn compress(src: &[u8]) -> Vec<u8> {
    if src.len() <= MAX_CHUNK {
        let mut v = vec![0u8];
        v.extend(lz4_flex::block::compress(src));
        return v;
    }
    let chunks: Vec<&[u8]> = src.chunks(MAX_CHUNK).collect();
    let mut v = vec![chunks.len() as u8];
    for c in chunks {
        let block = lz4_flex::block::compress(c);
        v.extend((block.len() as i32).to_le_bytes());
        v.extend(block);
    }
    v
}

/// Upper bound of the encoded size of `n` integers.
pub fn encoded_size(n: usize, wide: bool) -> usize {
    let w = if wide { 8 } else { 4 };
    n.saturating_mul(w).saturating_add(n.div_ceil(4)).saturating_add(w)
}

fn read_int(b: &[u8], p: &mut usize, size: usize) -> Result<i64, String> {
    let s = b.get(*p..p.saturating_add(size)).ok_or("truncated integer list")?;
    *p += size;
    Ok(match size {
        1 => i64::from(s[0] as i8),
        2 => i64::from(i16::from_le_bytes([s[0], s[1]])),
        4 => i64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]])),
        _ => i64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
    })
}

/// Decode `n` delta-coded integers (`wide`: 64-bit list). 32-bit lists
/// wrap like `int32_t`, so `uint32` values come back as their bit pattern.
pub fn decode_ints(b: &[u8], n: usize, wide: bool) -> Result<Vec<i64>, String> {
    let w = if wide { 8 } else { 4 };
    let ncodes = n.div_ceil(4);
    if b.len() < w + ncodes {
        return Err(format!("integer list of {n} values is truncated"));
    }
    let mut p = 0usize;
    let common = read_int(b, &mut p, w)?;
    let codes = &b[w..w + ncodes];
    p = w + ncodes;
    let (small, medium) = if wide { (2, 4) } else { (1, 2) };
    let mut out = Vec::with_capacity(n);
    let mut prev = 0i64;
    for i in 0..n {
        let code = (codes[i / 4] >> ((i % 4) * 2)) & 3;
        let d = match code {
            0 => common,
            1 => read_int(b, &mut p, small)?,
            2 => read_int(b, &mut p, medium)?,
            _ => read_int(b, &mut p, w)?,
        };
        prev = if wide { prev.wrapping_add(d) } else { i64::from((prev as i32).wrapping_add(d as i32)) };
        out.push(prev);
    }
    Ok(out)
}

/// Encode integers (`wide`: 64-bit list); the inverse of [`decode_ints`].
/// The common delta is the most frequent one (ties: the smallest), so
/// the output is deterministic.
pub fn encode_ints(vals: &[i64], wide: bool) -> Vec<u8> {
    let mut prev = 0i64;
    let deltas: Vec<i64> = vals
        .iter()
        .map(|&v| {
            let d = if wide { v.wrapping_sub(prev) } else { i64::from((v as i32).wrapping_sub(prev as i32)) };
            prev = v;
            d
        })
        .collect();
    let mut counts: std::collections::BTreeMap<i64, usize> = Default::default();
    for &d in &deltas {
        *counts.entry(d).or_default() += 1;
    }
    let common = counts.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map_or(0, |(d, _)| *d);
    let mut out = Vec::with_capacity(encoded_size(vals.len(), wide));
    if wide {
        out.extend(common.to_le_bytes());
    } else {
        out.extend((common as i32).to_le_bytes());
    }
    let codes_at = out.len();
    out.resize(codes_at + vals.len().div_ceil(4), 0);
    for (i, &d) in deltas.iter().enumerate() {
        let code: u8 = if d == common {
            0
        } else if (wide && i16::try_from(d).is_ok()) || (!wide && i8::try_from(d).is_ok()) {
            if wide {
                out.extend((d as i16).to_le_bytes());
            } else {
                out.push(d as i8 as u8);
            }
            1
        } else if (wide && i32::try_from(d).is_ok()) || (!wide && i16::try_from(d).is_ok()) {
            if wide {
                out.extend((d as i32).to_le_bytes());
            } else {
                out.extend((d as i16).to_le_bytes());
            }
            2
        } else {
            if wide {
                out.extend(d.to_le_bytes());
            } else {
                out.extend((d as i32).to_le_bytes());
            }
            3
        };
        out[codes_at + i / 4] |= code << ((i % 4) * 2);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_round_trip_both_widths() {
        let v: Vec<i64> = vec![0, 3, 6, 9, 7, 7, 7, -5, 100_000, -100_000, i64::from(i32::MAX), i64::from(i32::MIN), 1];
        for wide in [false, true] {
            let e = encode_ints(&v, wide);
            assert!(e.len() <= encoded_size(v.len(), wide));
            assert_eq!(decode_ints(&e, v.len(), wide).unwrap(), v);
        }
        let big = vec![i64::MIN, i64::MAX, 0, 40_000_000_000];
        assert_eq!(decode_ints(&encode_ints(&big, true), 4, true).unwrap(), big);
        assert!(decode_ints(&[0, 0, 0], 4, false).is_err());
    }

    #[test]
    fn lz4_framing_round_trips_and_rejects_garbage() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
        let c = compress(&data);
        assert_eq!(c[0], 0);
        assert_eq!(decompress(&c, data.len()).unwrap(), data);
        assert!(decompress(&c, 10).is_err(), "output larger than allowed");
        assert!(decompress(&[], 10).is_err());
        assert!(decompress(&[3, 1, 0], 10).is_err());
    }
}
