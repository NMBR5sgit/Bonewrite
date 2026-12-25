//! VMD (Vocaloid Motion Data) reader (ADR-0061, Sources).
//!
//! Layout: 30-byte signature `"Vocaloid Motion Data 0002"` (NUL padded),
//! 20-byte Shift-JIS model name, then sections, each a u32 count followed
//! by fixed-size records: bone keys (111 bytes), morph keys (23), camera
//! keys (61), light keys (28), self-shadow keys (9) and IK-enable keys
//! (variable). Every section after the bone keys is optional: a file may
//! end before it (saba and three.js both stop at the end of the data).

use crate::bin::{R, Rd};

pub const MAGIC: &[u8] = b"Vocaloid Motion Data 0002";

#[derive(Debug, Clone, PartialEq)]
pub struct BoneKey {
    pub name: String,
    /// Raw Shift-JIS bytes of the name (matching is done on these).
    pub name_bytes: Vec<u8>,
    pub frame: u32,
    pub pos: [f32; 3],
    /// Quaternion x, y, z, w in MMD space.
    pub rot: [f32; 4],
    pub interp: [u8; 64],
}

#[derive(Debug, Clone, PartialEq)]
pub struct MorphKey {
    pub name: String,
    pub name_bytes: Vec<u8>,
    pub frame: u32,
    pub weight: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraKey {
    pub frame: u32,
    pub distance: f32,
    pub pos: [f32; 3],
    pub rot: [f32; 3],
    pub interp: [u8; 24],
    pub fov: u32,
    pub perspective: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LightKey {
    pub frame: u32,
    pub color: [f32; 3],
    pub pos: [f32; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowKey {
    pub frame: u32,
    pub mode: u8,
    pub distance: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IkKey {
    pub frame: u32,
    pub show: u8,
    pub iks: Vec<(String, u8)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Motion {
    pub model_name: String,
    pub bones: Vec<BoneKey>,
    pub morphs: Vec<MorphKey>,
    pub cameras: Vec<CameraKey>,
    pub lights: Vec<LightKey>,
    pub shadows: Vec<ShadowKey>,
    pub iks: Vec<IkKey>,
    pub lossy_text: bool,
    pub trailing_bytes: usize,
}

/// True when the 30-byte signature field is exactly the VMD 0002 magic
/// followed by NUL padding (three.js checks the same string).
pub fn is_vmd(b: &[u8]) -> bool {
    b.len() >= 30 && b.starts_with(MAGIC) && b[MAGIC.len()..30].iter().all(|&c| c == 0)
}

pub fn parse(bytes: &[u8]) -> R<Motion> {
    let mut r = Rd::new(bytes);
    let sig = r.take(30, "the VMD signature")?;
    if !sig.starts_with(MAGIC) || sig[MAGIC.len()..].iter().any(|&c| c != 0) {
        if sig.starts_with(b"Vocaloid Motion Data") {
            return Err("only \"Vocaloid Motion Data 0002\" files are supported; this is an older VMD signature".into());
        }
        return Err("not a VMD file (no \"Vocaloid Motion Data 0002\" signature)".into());
    }
    let mut m = Motion { model_name: r.sjis(20, "the model name")?.0, ..Default::default() };

    let n = r.count_u32("the bone key count", 111)?;
    for _ in 0..n {
        let w = "a bone key";
        let (name, name_bytes) = r.sjis(15, w)?;
        let frame = r.u32(w)?;
        let pos = r.v3(w)?;
        let rot = r.v4(w)?;
        let mut interp = [0u8; 64];
        interp.copy_from_slice(r.take(64, w)?);
        m.bones.push(BoneKey { name, name_bytes, frame, pos, rot, interp });
    }
    if !r.at_end() {
        let n = r.count_u32("the morph key count", 23)?;
        for _ in 0..n {
            let w = "a morph key";
            let (name, name_bytes) = r.sjis(15, w)?;
            m.morphs.push(MorphKey { name, name_bytes, frame: r.u32(w)?, weight: r.f32(w)? });
        }
    }
    if !r.at_end() {
        let n = r.count_u32("the camera key count", 61)?;
        for _ in 0..n {
            let w = "a camera key";
            let frame = r.u32(w)?;
            let distance = r.f32(w)?;
            let pos = r.v3(w)?;
            let rot = r.v3(w)?;
            let mut interp = [0u8; 24];
            interp.copy_from_slice(r.take(24, w)?);
            m.cameras.push(CameraKey { frame, distance, pos, rot, interp, fov: r.u32(w)?, perspective: r.u8(w)? });
        }
    }
    if !r.at_end() {
        let n = r.count_u32("the light key count", 28)?;
        for _ in 0..n {
            let w = "a light key";
            m.lights.push(LightKey { frame: r.u32(w)?, color: r.v3(w)?, pos: r.v3(w)? });
        }
    }
    if !r.at_end() {
        let n = r.count_u32("the self-shadow key count", 9)?;
        for _ in 0..n {
            let w = "a self-shadow key";
            m.shadows.push(ShadowKey { frame: r.u32(w)?, mode: r.u8(w)?, distance: r.f32(w)? });
        }
    }
    if !r.at_end() {
        let n = r.count_u32("the IK key count", 9)?;
        for _ in 0..n {
            let w = "an IK key";
            let frame = r.u32(w)?;
            let show = r.u8(w)?;
            let k = r.count_u32("an IK key entry count", 21)?;
            let mut iks = Vec::with_capacity(k);
            for _ in 0..k {
                let (name, _) = r.sjis(20, w)?;
                iks.push((name, r.u8(w)?));
            }
            m.iks.push(IkKey { frame, show, iks });
        }
    }
    m.trailing_bytes = r.remaining();
    m.lossy_text = r.lossy_text;
    Ok(m)
}

/// Cubic Bezier easing with control points (0,0), (x1,y1), (x2,y2), (1,1):
/// for progress `t` in [0, 1] find the curve parameter whose x is `t` by
/// bisection, then return its y. Deterministic (fixed 40 iterations).
pub fn bezier_eval(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    let cub = |a: f64, b: f64, s: f64| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    let t = t.clamp(0.0, 1.0);
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    let mut s = t;
    for _ in 0..40 {
        s = 0.5 * (lo + hi);
        if cub(x1, x2, s) < t {
            lo = s;
        } else {
            hi = s;
        }
    }
    cub(y1, y2, s)
}

/// The control points of channel `c` (0 X, 1 Y, 2 Z, 3 rotation) of a
/// bone key's 64-byte interpolation block, each divided by 127:
/// x1 = b[c], y1 = b[c + 4], x2 = b[c + 8], y2 = b[c + 12] (three.js
/// `pushInterpolation`, saba `SetVMDBezier`, MMDAgent).
pub fn bone_curve(interp: &[u8; 64], c: usize) -> [f64; 4] {
    [interp[c], interp[c + 4], interp[c + 8], interp[c + 12]].map(|v| f64::from(v) / 127.0)
}

/// A curve is linear when both control points lie on the diagonal.
pub fn is_linear(c: &[f64; 4]) -> bool {
    (c[0] - c[1]).abs() < 1e-9 && (c[2] - c[3]).abs() < 1e-9
}
