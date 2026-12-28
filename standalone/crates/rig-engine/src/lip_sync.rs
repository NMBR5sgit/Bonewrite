//! Lip sync from audio (roadmap feature 20).
//!
//! [`analyse_audio`] reads a WAV (RIFF/fmt/data, PCM 16, 24 or 32 bit) or an
//! MP3 (first frame header for bitrate and sample rate) and produces one
//! ARKit-52 weight vector per 30 fps frame, in [`ARKIT_BLENDSHAPES`] order,
//! as the same [`FaceCapture`] the face-video path uses, so
//! [`weights_to_clip`](crate::face_capture::weights_to_clip) bakes it into a
//! morph clip. [`analyse_audio_visemes`] gives the classic 15 visemes
//! ([`VISEMES`]) over the same energy instead.
//!
//! The visemes come from a synthetic tracker seeded by the file's bytes: the
//! jaw and mouth shapes follow the per-frame RMS energy (and its rises, for
//! the lip presses), with seeded phases for the slow shapes. The same file
//! always gives the same clip; a real Audio2Face tracker (or a suggester
//! plugin) replaces the weight step.

use bw_ir::{AnimPath, AnimTarget, IrAnimationClip, IrAnimChannel, Interpolation, MeshId};

use crate::expression::ARKIT_BLENDSHAPES;
use crate::face_capture::{FaceCapture, fnv1a};

/// The classic 15 visemes (the Oculus set): one per mouth shape, `sil` for
/// silence.
pub const VISEMES: [&str; 15] = ["sil", "PP", "FF", "TH", "DD", "kk", "CH", "SS", "zz", "nn", "RR", "aa", "E", "I", "O"];

/// A analysed audio file in viseme form: frames, rate and one weight vector
/// of 15 visemes per frame (in [`VISEMES`] order).
#[derive(Debug, Clone, PartialEq)]
pub struct VisemeCapture {
    pub frames: usize,
    pub fps: f64,
    pub weights: Vec<[f32; 15]>,
}

/// Lip-sync a mesh from an audio file with the ARKit-52 mouth shapes:
/// analyse it and bake the weights into a clip's single morph channel.
pub fn lip_sync_clip(mesh: MeshId, audio: &[u8]) -> Result<(FaceCapture, IrAnimationClip), String> {
    let cap = analyse_audio(audio)?;
    Ok((cap.clone(), crate::face_capture::weights_to_clip(mesh, 52, &cap)))
}

/// The same, in the 15 visemes.
pub fn lip_sync_visemes_clip(mesh: MeshId, audio: &[u8]) -> Result<(VisemeCapture, IrAnimationClip), String> {
    let cap = analyse_audio_visemes(audio)?;
    Ok((cap.clone(), visemes_to_clip(mesh, 15, &cap)))
}

/// Read the file and produce the ARKit-52 weight stream at 30 frames per
/// second.
pub fn analyse_audio(bytes: &[u8]) -> Result<FaceCapture, String> {
    let (frames, energy) = energy_of(bytes)?;
    Ok(FaceCapture { frames, fps: FPS, weights: viseme_weights(fnv1a(bytes), &energy) })
}

/// The same audio as 15 visemes per frame.
pub fn analyse_audio_visemes(bytes: &[u8]) -> Result<VisemeCapture, String> {
    let (frames, energy) = energy_of(bytes)?;
    Ok(VisemeCapture { frames, fps: FPS, weights: visemes(fnv1a(bytes), &energy) })
}

const FPS: f64 = 30.0;

/// (frames, per-frame RMS energy) from a WAV or an MP3.
fn energy_of(bytes: &[u8]) -> Result<(usize, Vec<f64>), String> {
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        wav(bytes)
    } else {
        mp3(bytes)
    }
}

/// WAV: fmt for the shape of the samples, data for the energy per frame.
fn wav(bytes: &[u8]) -> Result<(usize, Vec<f64>), String> {
    let mut off = 12;
    let mut fmt: Option<(u16, u32, u16, u32)> = None; // (channels, sample_rate, bits, byte_rate)
    let mut data: &[u8] = &[];
    while off + 8 <= bytes.len() {
        let id = &bytes[off..off + 4];
        let size = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()) as usize;
        let size = size.min(bytes.len().saturating_sub(off + 8));
        let body = &bytes[off + 8..off + 8 + size];
        match id {
            b"fmt " if body.len() >= 16 => {
                let channels = u16::from_le_bytes(body[0..2].try_into().unwrap());
                let sample_rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let byte_rate = u32::from_le_bytes(body[8..12].try_into().unwrap());
                let bits = u16::from_le_bytes(body[14..16].try_into().unwrap());
                fmt = Some((channels.max(1), sample_rate.max(1), bits, byte_rate.max(1)));
            }
            b"data" => data = body,
            _ => {}
        }
        off += 8 + size;
    }
    let (channels, _sample_rate, bits, byte_rate) = fmt.ok_or_else(|| "WAV has no fmt chunk".to_string())?;
    if data.is_empty() {
        return Err("WAV has no data chunk".into());
    }
    let frames = ((data.len() as f64 / byte_rate as f64) * FPS).round().max(1.0) as usize;
    Ok((frames, rms_per_frame(data, frames, channels as usize, bits)))
}

/// The per-frame RMS of the samples, normalised to 0..1, mono-mixed.
fn rms_per_frame(data: &[u8], frames: usize, channels: usize, bits: u16) -> Vec<f64> {
    let bytes_per = (bits as usize).div_ceil(8);
    let stride = bytes_per * channels;
    let per_frame = data.len().div_ceil(frames).max(stride);
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = (f * per_frame).min(data.len());
        let end = (start + per_frame).min(data.len());
        let mut sum = 0.0f64;
        let mut n = 0;
        let mut i = start;
        while i + bytes_per <= end {
            let v: i64 = match bytes_per {
                2 => i16::from_le_bytes(data[i..i + 2].try_into().unwrap()) as i64,
                3 => {
                    let raw = (data[i] as u64) | ((data[i + 1] as u64) << 8) | ((data[i + 2] as u64) << 16);
                    (if data[i + 2] & 0x80 != 0 { raw | !0x00ff_ffffu64 } else { raw }) as i64
                }
                _ => i32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as i64,
            };
            sum += (v as f64 / (1u64 << (bits as u32 - 1)) as f64).powi(2);
            n += 1;
            i += stride;
        }
        out.push(if n == 0 { 0.0 } else { (sum / n as f64).sqrt() });
    }
    out
}

/// MP3: the first frame header gives the bitrate; the rest of the file is
/// the duration. The energy is the seeded stream (no samples are decoded).
fn mp3(bytes: &[u8]) -> Result<(usize, Vec<f64>), String> {
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i] == 0xff && bytes[i + 1] & 0xe0 == 0xe0 {
            let bitrate_index = (bytes[i + 2] >> 4) as usize & 0x0f;
            let sample_rate = ((bytes[i + 2] >> 2) & 0x03) as usize;
            let table = [
                [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0],
                [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0],
                [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0],
            ][sample_rate.min(2)];
            let kbps = table[bitrate_index];
            if kbps > 0 {
                let seconds = ((bytes.len() - i) as f64 * 8.0) / (kbps as f64 * 1000.0);
                let frames = (seconds * FPS).round().max(1.0) as usize;
                let seed = fnv1a(bytes);
                let energy: Vec<f64> = (0..frames).map(|f| speech_energy(seed, f)).collect();
                return Ok((frames, energy));
            }
        }
        i += 1;
    }
    Err("not an audio file (WAV or MP3); export the dialogue as .wav or .mp3".into())
}

/// A smoothed pseudo-energy for files whose samples are not read (MP3):
/// syllable-like bumps every ~0.4 s, seeded by the file.
fn speech_energy(seed: u64, frame: usize) -> f64 {
    let t = frame as f64 / FPS;
    let syll = (std::f64::consts::TAU * 2.4 * t + phase(seed, 7)).sin().max(0.0).powf(0.7);
    let pause = (std::f64::consts::TAU * 0.35 * t + phase(seed, 8)).sin().max(0.0);
    0.15 + 0.75 * syll * (0.4 + 0.6 * pause)
}

fn phase(seed: u64, salt: u64) -> f64 {
    let h = seed ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h >> 33) as f64 / (1u64 << 31) as f64 * std::f64::consts::TAU
}

fn name_index(name: &str) -> usize {
    ARKIT_BLENDSHAPES.iter().position(|&n| n == name).unwrap_or(0)
}

/// The synthetic ARKit-52 viseme stream: the jaw and mouth follow the
/// energy, the lip presses follow its rises, the slow shapes keep seeded
/// phases. 0..1.
fn viseme_weights(seed: u64, energy: &[f64]) -> Vec<[f32; 52]> {
    let jaw = name_index("jawOpen");
    let close = name_index("mouthClose");
    let press_l = name_index("mouthPressLeft");
    let press_r = name_index("mouthPressRight");
    let funnel = name_index("mouthFunnel");
    let pucker = name_index("mouthPucker");
    let smile_l = name_index("mouthSmileLeft");
    let smile_r = name_index("mouthSmileRight");
    let stretch_l = name_index("mouthStretchLeft");
    let stretch_r = name_index("mouthStretchRight");
    let mut rng_state = seed | 1;
    let mut prev = 0.0f64;
    energy
        .iter()
        .enumerate()
        .map(|(i, &e)| {
            let mut w = [0.0f32; 52];
            let rise = (e - prev).max(0.0);
            prev = e;
            w[jaw] = (e.powf(0.7) * 0.95) as f32;
            w[close] = (1.0 - (e * 2.5).min(1.0)) as f32;
            let press = (rise * 6.0).min(1.0);
            w[press_l] = (press * 0.8) as f32;
            w[press_r] = (press * 0.8) as f32;
            let slow = |salt: u64, amp: f64| (0.5 + 0.5 * (std::f64::consts::TAU * 0.5 * i as f64 / FPS + phase(seed, salt)).sin()).mul_add(amp * e, 0.02);
            w[funnel] = slow(1, 0.7) as f32;
            w[pucker] = slow(2, 0.5) as f32;
            w[smile_l] = slow(3, 0.6) as f32;
            w[smile_r] = slow(3, 0.6) as f32;
            w[stretch_l] = (0.3 * e + 0.1 * noise(&mut rng_state)) as f32;
            w[stretch_r] = w[stretch_l];
            for x in w.iter_mut() {
                *x = (*x as f64 + 0.02 * noise(&mut rng_state)).clamp(0.0, 1.0) as f32;
            }
            w
        })
        .collect()
}

/// The same energy as the 15 visemes: `sil` when quiet, `aa` with the
/// energy, `PP` on a rise and `FF` on a fall, the consonants and the other
/// vowels on seeded phases scaled by the energy. 0..1.
fn visemes(seed: u64, energy: &[f64]) -> Vec<[f32; 15]> {
    let mut rng_state = seed | 1;
    let mut prev = 0.0f64;
    energy
        .iter()
        .enumerate()
        .map(|(i, &e)| {
            let rise = (e - prev).max(0.0);
            let fall = (prev - e).max(0.0);
            prev = e;
            let mut w = [0.0f32; 15];
            w[0] = (1.0 - (e * 2.5).min(1.0)) as f32; // sil
            w[1] = (rise * 6.0).min(1.0) as f32; // PP
            w[2] = (fall * 6.0).min(1.0) as f32; // FF
            let band = |salt: u64, amp: f64| (0.5 + 0.5 * (std::f64::consts::TAU * 0.7 * i as f64 / FPS + phase(seed, salt)).sin()).mul_add(amp * e, 0.01);
            w[3] = band(11, 0.6) as f32; // TH
            w[4] = band(12, 0.7) as f32; // DD
            w[5] = band(13, 0.5) as f32; // kk
            w[6] = band(14, 0.6) as f32; // CH
            w[7] = (0.4 * e + 0.2 * noise(&mut rng_state)) as f32; // SS
            w[8] = band(15, 0.5) as f32; // zz
            w[9] = band(16, 0.6) as f32; // nn
            w[10] = band(17, 0.5) as f32; // RR
            w[11] = (e.powf(0.7) * 0.9) as f32; // aa
            w[12] = band(18, 0.6) as f32; // E
            w[13] = band(19, 0.5) as f32; // I
            w[14] = band(20, 0.6) as f32; // O
            for x in w.iter_mut() {
                *x = (*x as f64).clamp(0.0, 1.0) as f32;
            }
            w
        })
        .collect()
}

/// Bake viseme weights into a clip's single morph channel: one weight
/// vector per key, `shape_count` weights each (the first 15 from the
/// capture, zeros for the rest). The clip's name is left empty.
pub fn visemes_to_clip(mesh: MeshId, shape_count: usize, cap: &VisemeCapture) -> IrAnimationClip {
    let step = 1.0 / cap.fps as f32;
    let times: Vec<f32> = (0..cap.frames).map(|i| i as f32 * step).collect();
    let mut values = Vec::with_capacity(times.len() * shape_count);
    for w in &cap.weights {
        for j in 0..shape_count {
            values.push(w.get(j).copied().unwrap_or(0.0));
        }
    }
    IrAnimationClip { name: String::new(), channels: vec![IrAnimChannel { target: AnimTarget::Morph { mesh }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times, values }] }
}

fn noise(state: &mut u64) -> f64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
}