//! Binary USD ("Crate", `.usdc`) layers (ADR-0075).
//!
//! [`parse`] turns a Crate file into the same [`crate::usda::Layer`] model
//! the USDA parser produces, so composition and scene building are shared;
//! [`write`] encodes such a layer as Crate. There is no published Crate
//! specification: every layout fact used here was observed in files
//! written by OpenUSD 26.08 (the `pxr` module bundled with Blender 5.3)
//! and is listed with its evidence in ADR-0075.

mod codec;
mod reader;
mod writer;

#[cfg(test)]
pub(crate) mod tests;

pub use reader::{MAX_VERSION, MIN_VERSION, ParseError, Parsed, parse};
pub use writer::{WRITE_VERSION, write};

/// Magic bytes of a Crate file.
pub const MAGIC: &[u8; 8] = b"PXR-USDC";

/// Crate value type ids (`crateDataTypes.h` order, each verified against a
/// pxr-written file; see ADR-0075).
pub(crate) mod ty {
    pub const BOOL: u8 = 1;
    pub const UCHAR: u8 = 2;
    pub const INT: u8 = 3;
    pub const UINT: u8 = 4;
    pub const INT64: u8 = 5;
    pub const UINT64: u8 = 6;
    pub const HALF: u8 = 7;
    pub const FLOAT: u8 = 8;
    pub const DOUBLE: u8 = 9;
    pub const STRING: u8 = 10;
    pub const TOKEN: u8 = 11;
    pub const ASSET: u8 = 12;
    pub const MATRIX2D: u8 = 13;
    pub const MATRIX3D: u8 = 14;
    pub const MATRIX4D: u8 = 15;
    pub const QUATD: u8 = 16;
    pub const QUATF: u8 = 17;
    pub const QUATH: u8 = 18;
    pub const VEC2D: u8 = 19;
    // Vec2f .. Vec4i follow in the order d, f, h, i for 2, 3, 4.
    pub const VEC4I: u8 = 30;
    pub const DICTIONARY: u8 = 31;
    pub const TOKEN_LIST_OP: u8 = 32;
    pub const STRING_LIST_OP: u8 = 33;
    pub const PATH_LIST_OP: u8 = 34;
    pub const REFERENCE_LIST_OP: u8 = 35;
    pub const TOKEN_VECTOR: u8 = 41;
    pub const SPECIFIER: u8 = 42;
    pub const VARIABILITY: u8 = 44;
    pub const VARIANT_SELECTION_MAP: u8 = 45;
    pub const TIME_SAMPLES: u8 = 46;
    pub const DOUBLE_VECTOR: u8 = 48;
    pub const LAYER_OFFSET_VECTOR: u8 = 49;
    pub const STRING_VECTOR: u8 = 50;
    pub const VALUE_BLOCK: u8 = 51;
    pub const PAYLOAD_LIST_OP: u8 = 55;
    pub const TIME_CODE: u8 = 56;

    /// (components, scalar kind) of a vector type id: kind 0 double,
    /// 1 float, 2 half, 3 int.
    pub fn vec_shape(t: u8) -> Option<(usize, u8)> {
        (VEC2D..=VEC4I).contains(&t).then(|| (2 + usize::from((t - VEC2D) / 4), (t - VEC2D) % 4))
    }

    /// USDA spelling of a value type (dictionary entries keep it).
    pub fn name(t: u8) -> Option<&'static str> {
        Some(match t {
            BOOL => "bool",
            UCHAR => "uchar",
            INT => "int",
            UINT => "uint",
            INT64 => "int64",
            UINT64 => "uint64",
            HALF => "half",
            FLOAT => "float",
            DOUBLE => "double",
            STRING => "string",
            TOKEN => "token",
            ASSET => "asset",
            MATRIX2D => "matrix2d",
            MATRIX3D => "matrix3d",
            MATRIX4D => "matrix4d",
            QUATD => "quatd",
            QUATF => "quatf",
            QUATH => "quath",
            DICTIONARY => "dictionary",
            TIME_CODE => "timecode",
            t => {
                let (n, k) = vec_shape(t)?;
                return Some(match (n, k) {
                    (2, 0) => "double2",
                    (2, 1) => "float2",
                    (2, 2) => "half2",
                    (2, _) => "int2",
                    (3, 0) => "double3",
                    (3, 1) => "float3",
                    (3, 2) => "half3",
                    (3, _) => "int3",
                    (4, 0) => "double4",
                    (4, 1) => "float4",
                    (4, 2) => "half4",
                    _ => "int4",
                });
            }
        })
    }

    /// Crate type id of a USDA value type name (role names map to their
    /// value type: `point3f` is a float3, `texCoord2h` a half2...).
    pub fn of_name(name: &str) -> Option<u8> {
        let n = match name {
            "point3f" | "normal3f" | "vector3f" | "color3f" | "texCoord3f" => "float3",
            "point3d" | "normal3d" | "vector3d" | "color3d" | "texCoord3d" => "double3",
            "point3h" | "normal3h" | "vector3h" | "color3h" | "texCoord3h" => "half3",
            "color4f" => "float4",
            "color4d" => "double4",
            "color4h" => "half4",
            "texCoord2f" => "float2",
            "texCoord2d" => "double2",
            "texCoord2h" => "half2",
            "frame4d" => "matrix4d",
            "opaque" | "group" => return None,
            n => n,
        };
        (1..=TIME_CODE).find(|&t| name_matches(t, n))
    }

    fn name_matches(t: u8, n: &str) -> bool {
        name(t) == Some(n)
    }
}

/// IEEE half bits to f32.
pub(crate) fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1F);
    let man = u32::from(h & 0x3FF);
    let bits = match (exp, man) {
        (0, 0) => sign,
        (0, m) => {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = m;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3FF) << 13)
        }
        (31, 0) => sign | 0x7F80_0000,
        (31, m) => sign | 0x7FC0_0000 | (m << 13),
        (e, m) => sign | ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// f32 to the nearest IEEE half (round to nearest even).
pub(crate) fn f32_to_half(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xFF) as i32;
    let man = b & 0x7F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 31 {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let rest = m & ((1 << shift) - 1);
        let mut r = m >> shift;
        if rest > half || (rest == half && r & 1 == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let mut r = ((e as u32) << 10) | (man >> 13);
    let rest = man & 0x1FFF;
    if rest > 0x1000 || (rest == 0x1000 && r & 1 == 1) {
        r += 1;
    }
    sign | r as u16
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn half_conversions_match_known_bits() {
        for (bits, v) in [(0x3C00u16, 1.0f32), (0x3800, 0.5), (0x4200, 3.0), (0x3400, 0.25), (0xC000, -2.0), (0x0001, 5.960_464_5e-8), (0x7BFF, 65504.0)] {
            assert_eq!(half_to_f32(bits), v);
            assert_eq!(f32_to_half(v), bits);
        }
        assert_eq!(f32_to_half(1e6), 0x7C00);
        assert!(half_to_f32(0x7E00).is_nan());
        for b in 0..0x7C00u16 {
            assert_eq!(f32_to_half(half_to_f32(b)), b);
        }
    }

    #[test]
    fn type_names_round_trip() {
        for t in 1..=ty::TIME_CODE {
            if let Some(n) = ty::name(t) {
                assert_eq!(ty::of_name(n), Some(t), "{n}");
            }
        }
        assert_eq!(ty::of_name("texCoord2f"), Some(ty::VEC2D + 1));
        assert_eq!(ty::of_name("point3f"), ty::of_name("float3"));
        assert_eq!(ty::name(ty::VEC4I), Some("int4"));
    }
}
