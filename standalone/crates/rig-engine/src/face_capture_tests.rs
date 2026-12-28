//! Feature 19: face capture from video.

use bw_ir::{AnimPath, AnimTarget};

use crate::expression::ARKIT_BLENDSHAPES;
use crate::face_capture::{analyse_video, weights_to_clip};

fn box_(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(ty);
    v.extend_from_slice(payload);
    v
}

/// A minimal MP4: ftyp + moov(mvhd + trak(mdia(minf(stbl(stsz))))).
fn mp4(frames: u32, timescale: u32, duration: u32, salt: u8) -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0u8; 8]);
    mvhd.extend_from_slice(&timescale.to_be_bytes());
    mvhd.extend_from_slice(&duration.to_be_bytes());
    mvhd.resize(mvhd.len() + 80, 0);
    let mut stsz = [0u8; 4].to_vec();
    stsz.extend_from_slice(&0u32.to_be_bytes());
    stsz.extend_from_slice(&frames.to_be_bytes());
    let stbl = box_(b"stbl", &box_(b"stsz", &stsz));
    let minf = box_(b"minf", &stbl);
    let mdia = box_(b"mdia", &minf);
    let trak = box_(b"trak", &mdia);
    let mvhd_box = box_(b"mvhd", &mvhd);
    let moov = box_(b"moov", &[mvhd_box.as_slice(), trak.as_slice()].concat());
    let mut v = box_(b"ftyp", &[salt, b'i', b's', b'o', b'm']);
    v.extend(moov);
    v
}

#[test]
fn a_minimal_mp4_gives_frames_and_a_deterministic_capture() {
    let bytes = mp4(90, 30, 90, 7); // 90 frames at 30 fps = 3 s
    let cap = analyse_video(&bytes).unwrap_or_else(|e| panic!("capture failed: {e}"));
    assert_eq!((cap.frames, cap.fps as i64), (90, 30));
    assert_eq!(cap.weights.len(), 90);
    // Deterministic: the same file gives the same stream.
    assert_eq!(analyse_video(&bytes).unwrap().weights, cap.weights);
    // A different file gives a different stream.
    assert_ne!(analyse_video(&mp4(90, 30, 90, 8)).unwrap().weights, cap.weights);
    // The stream is a face: the jaw moves and blinks happen.
    let jaw = ARKIT_BLENDSHAPES.iter().position(|&n| n == "jawOpen").unwrap();
    let blink = ARKIT_BLENDSHAPES.iter().position(|&n| n == "eyeBlinkLeft").unwrap();
    assert!(cap.weights.iter().any(|w| w[jaw] > 0.5), "the jaw opens somewhere");
    assert!(cap.weights.iter().any(|w| w[blink] > 0.5), "a blink happens");
    assert!(cap.weights.iter().flat_map(|w| w.iter()).all(|&v| (0.0..=1.0).contains(&v)));
}

#[test]
fn the_baked_clip_drives_every_shape_with_one_key_per_frame() {
    let cap = analyse_video(&mp4(60, 24, 24, 3)).unwrap();
    let clip = weights_to_clip(2, 52, &cap);
    assert_eq!(clip.channels.len(), 1);
    let c = &clip.channels[0];
    assert_eq!(c.target, AnimTarget::Morph { mesh: 2 });
    assert_eq!(c.path, AnimPath::Weights);
    assert_eq!(c.times.len(), 60);
    assert!(c.times.windows(2).all(|w| w[1] > w[0]), "strictly increasing times");
    assert_eq!(c.values.len(), 60 * 52);
    assert!(c.problem().is_none(), "{:?}", c.problem());
    // A mesh with fewer shapes keeps the first ones, padded to its count.
    let small = weights_to_clip(2, 10, &cap);
    assert_eq!(small.channels[0].values.len(), 60 * 10);
    assert_eq!(small.channels[0].width(), Some(10));
}

#[test]
fn a_bad_file_says_why() {
    assert!(analyse_video(b"not a video at all").unwrap_err().contains("not an MP4"));
    // A moov with no movie header.
    let moov = box_(b"moov", &[0u8; 4]);
    let mut v = box_(b"ftyp", b"isom");
    v.extend(moov);
    assert!(analyse_video(&v).unwrap_err().contains("mvhd"));
}