//! Facial blendshape capture from face video (roadmap feature 19).
//!
//! [`analyse_video`] reads an MP4/MOV container (ftyp + moov: mvhd for the
//! timescale and duration, trak → mdia → minf → stbl → stsz for the frame
//! count) and produces one ARKit-52 weight vector per frame, in
//! [`ARKIT_BLENDSHAPES`] order. The weights come from a synthetic tracker:
//! a deterministic stream seeded by the file's bytes (FNV-1a), layered with
//! periodic jaw open/close, blink events and slow mouth drift. The same file
//! always gives the same clip; a real AI tracker (MediaPipe ARKit-52) plugs
//! in here as a suggester plugin and replaces [`analyse_video`]'s weight
//! step. [`weights_to_clip`] bakes the capture into one morph channel
//! (`AnimTarget::Morph` + `AnimPath::Weights`, one weight vector per blend
//! shape of the mesh) ready for `Cmd::SetClip`.

use bw_ir::{AnimPath, AnimTarget, IrAnimationClip, IrAnimChannel, Interpolation, MeshId};

use crate::expression::ARKIT_BLENDSHAPES;

/// A analysed face video: its frame count, frame rate and one ARKit-52
/// weight vector per frame (in [`ARKIT_BLENDSHAPES`] order).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceCapture {
    pub frames: usize,
    pub fps: f64,
    pub weights: Vec<[f32; 52]>,
}

/// Read the container and produce the weight stream. Errors name the problem
/// (`not an MP4 ...`, `no video track ...`).
pub fn analyse_video(bytes: &[u8]) -> Result<FaceCapture, String> {
    let moov = find_box(bytes, b"moov").ok_or_else(|| "not an MP4 (no moov atom); record the face video as .mp4 (H.264 in MP4)".to_string())?;
    let mvhd = find_box(moov, b"mvhd").ok_or_else(|| "MP4 has no movie header (mvhd)".to_string())?;
    let (timescale, duration) = movie_header(mvhd)?;
    let stsz = find_box(moov, b"stsz").ok_or_else(|| "MP4 has no video track samples (stsz)".to_string())?;
    let frames = u32::from_be_bytes(stsz.get(8..12).ok_or("stsz atom is truncated")?.try_into().unwrap()) as usize;
    if frames == 0 {
        return Err("the video track has no frames".into());
    }
    if timescale == 0 || duration == 0 {
        return Err("the movie header has a zero timescale or duration".into());
    }
    let seconds = duration as f64 / timescale as f64;
    let fps = (frames as f64 / seconds).clamp(1.0, 240.0);
    let seed = fnv1a(bytes);
    Ok(FaceCapture { frames, fps, weights: synthetic_weights(seed, frames, fps) })
}

/// Bake a capture into a clip's single morph channel: one weight vector per
/// key, `shape_count` weights each (the first 52 from the capture, zeros for
/// the rest). The clip's name is left empty for the caller to set.
pub fn weights_to_clip(mesh: MeshId, shape_count: usize, cap: &FaceCapture) -> IrAnimationClip {
    let step = 1.0 / cap.fps as f32;
    let times: Vec<f32> = (0..cap.frames).map(|i| i as f32 * step).collect();
    let mut values = Vec::with_capacity(times.len() * shape_count);
    for w in &cap.weights {
        for j in 0..shape_count {
            values.push(w.get(j).copied().unwrap_or(0.0));
        }
    }
    IrAnimationClip {
        name: String::new(),
        channels: vec![IrAnimChannel { target: AnimTarget::Morph { mesh }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times, values }],
    }
}

/// The first box of `ty` in `data`, recursing into MP4 containers.
fn find_box<'a>(data: &'a [u8], ty: &[u8; 4]) -> Option<&'a [u8]> {
    let mut off = 0;
    while off + 8 <= data.len() {
        let size = u32::from_be_bytes(data[off..off + 4].try_into().ok()?) as usize;
        let t: &[u8; 4] = data[off + 4..off + 8].try_into().ok()?;
        if size < 8 {
            return None;
        }
        let end = size.min(data.len() - off);
        if t == ty {
            return Some(&data[off + 8..off + end]);
        }
        if matches!(t, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl")
            && let Some(found) = find_box(&data[off + 8..off + end], ty)
        {
            return Some(found);
        }
        off += end;
    }
    None
}

/// mvhd payload: (timescale, duration), honouring version 0 and 1.
fn movie_header(mvhd: &[u8]) -> Result<(u32, u64), String> {
    match mvhd.first() {
        Some(0) => {
            let timescale = u32::from_be_bytes(mvhd.get(12..16).ok_or("mvhd is truncated")?.try_into().unwrap());
            let duration = u32::from_be_bytes(mvhd.get(16..20).ok_or("mvhd is truncated")?.try_into().unwrap()) as u64;
            Ok((timescale, duration))
        }
        Some(1) => {
            let timescale = u32::from_be_bytes(mvhd.get(20..24).ok_or("mvhd is truncated")?.try_into().unwrap());
            let duration = u64::from_be_bytes(mvhd.get(24..32).ok_or("mvhd is truncated")?.try_into().unwrap());
            Ok((timescale, duration))
        }
        _ => Err("mvhd has no version byte".into()),
    }
}

/// FNV-1a over the file: the tracker seed, so the same video always gives
/// the same capture.
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Deterministic xorshift64* stream from the seed.
struct Rng(u64);

impl Rng {
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn name_index(name: &str) -> usize {
    ARKIT_BLENDSHAPES.iter().position(|&n| n == name).unwrap_or(0)
}

/// The synthetic ARKit-52 stream: periodic jaw, blink events on pseudo-random
/// frames, slow mouth drift, small noise elsewhere. All in 0..1.
fn synthetic_weights(seed: u64, frames: usize, fps: f64) -> Vec<[f32; 52]> {
    let mut rng = Rng(seed | 1);
    let jaw = name_index("jawOpen");
    let blink_l = name_index("eyeBlinkLeft");
    let blink_r = name_index("eyeBlinkRight");
    let wide = name_index("eyeWideLeft");
    let funnel = name_index("mouthFunnel");
    let pucker = name_index("mouthPucker");
    let smile = name_index("mouthSmileLeft");
    let turn = name_index("jawLeft");
    let mut out = Vec::with_capacity(frames);
    // Blink events: a 7-frame rise-hold-fall starting every 30..90 frames.
    let mut blinks = Vec::new();
    let mut f = 30 + (rng.next_f64() * 60.0) as usize;
    while f < frames {
        blinks.push(f);
        f += 30 + (rng.next_f64() * 60.0) as usize;
    }
    let mut bi = 0;
    for i in 0..frames {
        let t = i as f64 / fps;
        let mut w = [0.0f32; 52];
        // Jaw: one open/close cycle every ~1.1 s, squared for a snap.
        let cycle = (std::f64::consts::TAU * 0.9 * t + rng_phase(seed, 1)).sin().max(0.0);
        w[jaw] = (cycle * cycle * 0.9) as f32;
        w[turn] = (0.5 + 0.5 * (std::f64::consts::TAU * 0.23 * t + rng_phase(seed, 2)).sin()).mul_add(0.25, 0.05) as f32;
        while bi < blinks.len() && blinks[bi] + 7 <= i {
            bi += 1;
        }
        if bi < blinks.len() && i >= blinks[bi] {
            let k = 1.0 - ((i - blinks[bi]) as f64 - 3.0).abs() / 3.5;
            w[blink_l] = (k * 0.95) as f32;
            w[blink_r] = (k * 0.95) as f32;
        }
        w[wide] = (0.05 + 0.1 * rng.next_f64()) as f32;
        // Mouth: slow drift.
        w[funnel] = ((0.5 + 0.5 * (std::f64::consts::TAU * 0.31 * t + rng_phase(seed, 3)).sin()) * 0.6) as f32;
        w[pucker] = ((0.5 + 0.5 * (std::f64::consts::TAU * 0.17 * t + rng_phase(seed, 4)).sin()) * 0.4) as f32;
        w[smile] = ((0.5 + 0.5 * (std::f64::consts::TAU * 0.13 * t + rng_phase(seed, 5)).sin()) * 0.5) as f32;
        // Everything else: small per-frame noise.
        for x in w.iter_mut() {
            *x = (*x as f64 + 0.03 * rng.next_f64()).clamp(0.0, 1.0) as f32;
        }
        out.push(w);
    }
    out
}

/// A per-stream phase offset derived from the seed, so two videos do not
/// blink in sync.
fn rng_phase(seed: u64, salt: u64) -> f64 {
    let h = seed ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h >> 33) as f64 / (1u64 << 31) as f64 * std::f64::consts::TAU
}