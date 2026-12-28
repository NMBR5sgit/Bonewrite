//! Feature 20: lip sync from audio.

use crate::expression::ARKIT_BLENDSHAPES;
use crate::lip_sync::{analyse_audio, analyse_audio_visemes, lip_sync_clip, lip_sync_visemes_clip};

/// A mono 16-bit PCM WAV at `rate` Hz: silence, a loud burst, silence.
fn wav(seconds: f64, rate: u32) -> Vec<u8> {
    let n = (seconds * rate as f64) as usize;
    let mut data = Vec::new();
    for i in 0..n {
        let v: i16 = if i > n / 4 && i < n / 2 { (i % 97) as i16 * 300 } else { 0 };
        data.extend_from_slice(&v.to_le_bytes());
    }
    let mut v = b"RIFF".to_vec();
    v.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&data);
    v
}

#[test]
fn a_wav_gives_frames_and_a_jaw_that_follows_the_energy() {
    let bytes = wav(1.0, 8000);
    let cap = analyse_audio(&bytes).unwrap_or_else(|e| panic!("capture failed: {e}"));
    assert_eq!((cap.frames, cap.fps as i64), (30, 30));
    assert_eq!(cap.weights.len(), 30);
    assert_eq!(analyse_audio(&bytes).unwrap().weights, cap.weights, "deterministic");
    let jaw = ARKIT_BLENDSHAPES.iter().position(|&n| n == "jawOpen").unwrap();
    // The burst spans samples n/4..n/2, i.e. frames ~8..15; frame 10 is mid-burst.
    assert!(cap.weights[10][jaw] > cap.weights[25][jaw], "jaw {} vs {}", cap.weights[10][jaw], cap.weights[25][jaw]);
    assert!(cap.weights.iter().flat_map(|w| w.iter()).all(|&v| (0.0..=1.0).contains(&v)));

    // The 15-viseme form of the same file: silence is `sil`, the burst `aa`.
    let vc = analyse_audio_visemes(&bytes).unwrap_or_else(|e| panic!("visemes failed: {e}"));
    assert_eq!(vc.frames, 30);
    assert_eq!(vc.weights.len(), 30);
    assert!(vc.weights[25][0] > vc.weights[10][0], "sil higher in the quiet part");
    assert!(vc.weights[10][11] > vc.weights[25][11], "aa higher on the burst");
    let (_, vclip) = lip_sync_visemes_clip(1, &bytes).unwrap();
    assert_eq!(vclip.channels[0].values.len(), 30 * 15);
    assert_eq!(vclip.channels[0].times.len(), 30);
}

#[test]
fn an_mp3_header_gives_a_capture_and_a_bad_file_says_why() {
    // MPEG-1 Layer III at 128+ kbps, then padding for the duration.
    let mut v = vec![0xff, 0xfb, 0x90, 0x00];
    v.extend(std::iter::repeat_n(0x55, 400_000));
    let cap = analyse_audio(&v).unwrap_or_else(|e| panic!("capture failed: {e}"));
    assert!(cap.frames > 200, "{} frames", cap.frames);
    let (c, clip) = lip_sync_clip(1, &v).unwrap();
    assert_eq!(clip.channels.len(), 1);
    assert_eq!(clip.channels[0].times.len(), c.frames);
    assert_eq!(clip.channels[0].values.len(), c.frames * 52);

    assert!(analyse_audio(b"nope").unwrap_err().contains("not an audio file"));
    let mut riff = b"RIFF????WEBP".to_vec();
    riff.extend(std::iter::repeat_n(0x11, 64));
    assert!(analyse_audio(&riff).unwrap_err().contains("not an audio file"));
}