//! Face tracker suggester skeleton (roadmap feature 19, owner's answer):
//! the ABI v4 `suggester` kind (ADR-0066 slice 2) with a face-tracking
//! pipeline. `suggest` reads the face video named by the `file` option,
//! parses the MP4 container for the frame count and rate, runs the ARKit-52
//! tracker slot and answers a `bonewrite.suggestion/1` document: a face-bone
//! skeleton (head, jaw, eyes, mouth) placed on the mesh's bounding box, with
//! every vertex weighted to its nearest face bone and the mid-frame
//! ARKit-52 weights recorded in the provenance.
//!
//! The tracker is a trait ([`FaceTracker`]). [`SyntheticTracker`] is the
//! shipped deterministic stream (seeded by the file's bytes: periodic jaw,
//! blink events, slow mouth drift). [`MediaPipeArkit52`] is the plug-in
//! point: replace its `sample` with MediaPipe Face Landmarker inference
//! (the ARKit-52 regression) and the whole pipeline — container parse,
//! skeleton, weights, intake — stays as it is.
//!
//! Test directives (first line of the video file, like the echo suggester):
//! `!FAIL` reports an error and returns `RIG_ERR_FORMAT`.

use std::ffi::c_char;

use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V4, plugin_id: c"bonewrite.example.face-tracker".as_ptr(), kinds: RIG_KIND_SUGGESTER };

/// Keeps the returned text alive until the next call (ABI v4 ownership).
static OUT: SuggestionSlot = SuggestionSlot::new();

/// The 52 ARKit blend shapes, in the order the weight stream uses
/// (mirrors `bw_rig_engine::expression::ARKIT_BLENDSHAPES`).
const ARKIT52: [&str; 52] = [
    "eyeBlinkLeft", "eyeLookDownLeft", "eyeLookInLeft", "eyeLookOutLeft", "eyeLookUpLeft", "eyeSquintLeft", "eyeWideLeft",
    "eyeBlinkRight", "eyeLookDownRight", "eyeLookInRight", "eyeLookOutRight", "eyeLookUpRight", "eyeSquintRight", "eyeWideRight",
    "jawForward", "jawLeft", "jawRight", "jawOpen",
    "mouthClose", "mouthFunnel", "mouthPucker", "mouthLeft", "mouthRight", "mouthSmileLeft", "mouthSmileRight",
    "mouthFrownLeft", "mouthFrownRight", "mouthDimpleLeft", "mouthDimpleRight", "mouthStretchLeft", "mouthStretchRight",
    "mouthRollLower", "mouthRollUpper", "mouthShrugLower", "mouthShrugUpper", "mouthPressLeft", "mouthPressRight",
    "mouthLowerDownLeft", "mouthLowerDownRight", "mouthUpperUpLeft", "mouthUpperUpRight",
    "browDownLeft", "browDownRight", "browInnerUp", "browOuterUpLeft", "browOuterUpRight",
    "cheekPuff", "cheekSquintLeft", "cheekSquintRight", "noseSneerLeft", "noseSneerRight", "tongueOut",
];

/// One tracked frame: 52 ARKit weights, 0..1, in [`ARKIT52`] order.
pub type FrameWeights = [f32; 52];

/// The tracker slot: one weight vector per frame, deterministic given the
/// seed (the file's FNV-1a hash).
pub trait FaceTracker {
    fn sample(&self, frame: usize, frames: usize, seed: u64) -> FrameWeights;
}

/// The shipped tracker: a synthetic stream seeded by the file. The jaw opens
/// and closes periodically, blinks are short events, the mouth drifts slowly.
pub struct SyntheticTracker;

impl FaceTracker for SyntheticTracker {
    fn sample(&self, frame: usize, frames: usize, seed: u64) -> FrameWeights {
        let mut w = [0.0f32; 52];
        let t = frame as f64 / 30.0;
        let jaw = (std::f64::consts::TAU * 1.1 * t + phase(seed, 1)).sin().max(0.0).powi(2);
        w[idx("jawOpen")] = jaw as f32;
        let blink = (((t * 0.7 + phase(seed, 2)) % 1.0) < 0.06) as u8;
        w[idx("eyeBlinkLeft")] = blink as f32;
        w[idx("eyeBlinkRight")] = blink as f32;
        let drift = |salt: u64| (0.5 + 0.5 * (std::f64::consts::TAU * 0.4 * t + phase(seed, salt)).sin()) as f32;
        w[idx("mouthFunnel")] = drift(3);
        w[idx("mouthSmileLeft")] = drift(4);
        w[idx("mouthSmileRight")] = drift(4);
        w[idx("browInnerUp")] = drift(5) * 0.5;
        let _ = frames;
        w
    }
}

/// The MediaPipe plug-in point. Until a real tracker is linked, it delegates
/// to [`SyntheticTracker`] so the pipeline is testable end to end.
pub struct MediaPipeArkit52;

impl FaceTracker for MediaPipeArkit52 {
    fn sample(&self, frame: usize, frames: usize, seed: u64) -> FrameWeights {
        // TODO(plug in): run MediaPipe Face Landmarker over the video frame
        // and return its ARKit-52 regression here. Everything downstream
        // (skeleton, weights, provenance, intake) already consumes this.
        SyntheticTracker.sample(frame, frames, seed)
    }
}

fn idx(name: &str) -> usize {
    ARKIT52.iter().position(|&n| n == name).unwrap_or(0)
}

fn phase(seed: u64, salt: u64) -> f64 {
    let h = seed ^ salt.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h >> 33) as f64 / (1u64 << 31) as f64 * std::f64::consts::TAU
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// (frames, fps) from an MP4/MOV container: mvhd for the timescale and
/// duration, stsz for the sample count. Errors name the problem.
fn mp4_frames_fps(bytes: &[u8]) -> Result<(usize, f64), String> {
    let moov = find_box(bytes, b"moov").ok_or_else(|| "not an MP4 (no moov atom); record the face video as .mp4".to_string())?;
    let mvhd = find_box(moov, b"mvhd").ok_or_else(|| "MP4 has no movie header (mvhd)".to_string())?;
    let (timescale, duration) = match mvhd.first() {
        Some(0) => (
            u32::from_be_bytes(mvhd.get(12..16).ok_or("mvhd is truncated")?.try_into().unwrap()),
            u32::from_be_bytes(mvhd.get(16..20).ok_or("mvhd is truncated")?.try_into().unwrap()) as u64,
        ),
        Some(1) => (
            u32::from_be_bytes(mvhd.get(20..24).ok_or("mvhd is truncated")?.try_into().unwrap()),
            u64::from_be_bytes(mvhd.get(24..32).ok_or("mvhd is truncated")?.try_into().unwrap()),
        ),
        _ => return Err("mvhd has no version byte".into()),
    };
    let stsz = find_box(moov, b"stsz").ok_or_else(|| "MP4 has no video track samples (stsz)".to_string())?;
    let frames = u32::from_be_bytes(stsz.get(8..12).ok_or("stsz atom is truncated")?.try_into().unwrap()) as usize;
    if frames == 0 || timescale == 0 || duration == 0 {
        return Err("the video has no frames or the header has a zero field".into());
    }
    Ok((frames, (frames as f64 / (duration as f64 / timescale as f64)).clamp(1.0, 240.0)))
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

/// The face-bone suggestion: five joints on the mesh's bounding box (the jaw
/// drops with the mid-frame jaw opening) and every vertex weighted to its
/// nearest joint. Positions are in the mesh's own vertex space.
fn face_suggestion(mesh: i32, positions: &[[f32; 3]], weights: &FrameWeights) -> serde_json::Value {
    let (min, max) = positions.iter().fold(
        ([f32::MAX; 3], [f32::MIN; 3]),
        |(mut lo, mut hi), &p| {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
            (lo, hi)
        },
    );
    let h = (max[1] - min[1]).max(1e-6);
    let w = (max[0] - min[0]).max(1e-6);
    let d = (max[2] - min[2]).max(1e-6);
    let cx = (min[0] + max[0]) / 2.0;
    let cz = (min[2] + max[2]) / 2.0;
    let jaw = weights[idx("jawOpen")] as f64;
    let joints = [
        ([cx, max[1], cz], None),
        ([cx, max[1] - (0.12 + 0.06 * jaw) as f32 * h, cz + 0.05 * d], Some(0)),
        ([cx - 0.09 * w, max[1] - 0.22 * h, cz], Some(0)),
        ([cx + 0.09 * w, max[1] - 0.22 * h, cz], Some(0)),
        ([cx, max[1] - 0.32 * h, cz + 0.05 * d], Some(1)),
    ];
    let names = ["head", "jaw", "eye_left", "eye_right", "mouth"];
    let joint_json: Vec<serde_json::Value> = joints
        .iter()
        .enumerate()
        .map(|(i, (p, parent))| {
            serde_json::json!({
                "name": names[i],
                "position": [p[0] as f64, p[1] as f64, p[2] as f64],
                "parent": parent.map(serde_json::Value::from).unwrap_or(serde_json::Value::Null),
            })
        })
        .collect();
    // Every vertex to its nearest joint: a rigid-ish face binding the user
    // can repaint afterwards.
    let weight_json: Vec<serde_json::Value> = positions
        .iter()
        .enumerate()
        .map(|(v, &p)| {
            let best = joints
                .iter()
                .enumerate()
                .map(|(j, (jp, _))| {
                    let dist = ((p[0] - jp[0]) as f64).powi(2) + ((p[1] - jp[1]) as f64).powi(2) + ((p[2] - jp[2]) as f64).powi(2);
                    (j, dist)
                })
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
                .map(|(j, _)| j)
                .unwrap_or(0);
            serde_json::json!({ "vertex": v, "joint": best, "w": 1.0 })
        })
        .collect();
    serde_json::json!({
        "schema": RIG_SUGGESTION_SCHEMA,
        "mesh": mesh,
        "space": "mesh",
        "joints": joint_json,
        "weights": weight_json,
        "provenance": {
            "tool": "bonewrite-face-tracker",
            "tool_version": "0.1.0",
            "model": "mediapipe-arkit52 (slot; synthetic stub until a tracker is linked)",
            "model_licence": "Apache-2.0: MediaPipe Face Landmarker",
            "runtime": "bonewrite-worker",
            "settings": {
                "arkit52": ARKIT52.iter().zip(weights.iter()).filter(|(_, x)| **x > 0.05).map(|(n, &x)| ((*n).to_string(), serde_json::json!((x * 100.0).round() / 100.0))).collect::<serde_json::Map<String, _>>(),
            },
        },
    })
}

extern "C" fn options_schema() -> *const c_char {
    c"{\"type\":\"object\",\"additionalProperties\":false,\"required\":[\"file\"],\"properties\":{\"file\":{\"type\":\"string\",\"description\":\"Face video (MP4) to track\"},\"tracker\":{\"type\":\"string\",\"description\":\"Tracker slot: 'mediapipe' (default) or 'synthetic'\"}}}"
        .as_ptr()
}

fn run(host: Host<'_>, scene: *const RigScene, mesh: i32, opts: &str) -> Result<String, i32> {
    let r = SceneReader::new(host, scene);
    let index = usize::try_from(mesh).map_err(|_| RIG_ERR_INVALID)?;
    let Some(m) = r.mesh(index) else {
        host.log(RIG_LOG_ERROR, &format!("face-tracker: mesh handle {mesh} does not exist ({} mesh(es))", r.mesh_count()));
        return Err(RIG_ERR_INVALID);
    };
    if m.positions.is_empty() {
        host.log(RIG_LOG_ERROR, "face-tracker: the mesh has no vertices");
        return Err(RIG_ERR_INVALID);
    }
    let v: serde_json::Value = serde_json::from_str(opts).map_err(|_| RIG_ERR_INVALID)?;
    let file = v.get("file").and_then(|f| f.as_str()).ok_or(RIG_ERR_INVALID)?;
    let tracker_mediapipe = v.get("tracker").and_then(|t| t.as_str()).is_none_or(|t| t != "synthetic");
    let bytes = host.read_file(file)?;
    if bytes.starts_with(b"!FAIL") {
        host.log(RIG_LOG_ERROR, "face-tracker: failure requested by the file");
        return Err(RIG_ERR_FORMAT);
    }
    let (frames, fps) = mp4_frames_fps(&bytes).map_err(|e| {
        host.log(RIG_LOG_ERROR, &e);
        RIG_ERR_FORMAT
    })?;
    let seed = fnv1a(&bytes);
    let tracker: Box<dyn FaceTracker> = if tracker_mediapipe { Box::new(MediaPipeArkit52) } else { Box::new(SyntheticTracker) };
    let mid = tracker.sample(frames / 2, frames, seed);
    host.progress(1.0, &format!("tracked {frames} frames at {fps:.1} fps"));
    Ok(face_suggestion(mesh, m.positions, &mid).to_string())
}

extern "C" fn suggest(h: *mut RigHost, scene: *const RigScene, mesh: i32, options_json: *const c_char, out: *mut *const c_char) -> i32 {
    guard(|| {
        // SAFETY: host-provided pointers.
        let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
        // SAFETY: as above; never null per the ABI ("{}" when empty).
        let opts = unsafe { cstr_arg(options_json) }.unwrap_or("{}");
        match run(host, scene, mesh, opts) {
            // SAFETY: `out` is the host's out_suggestion_json argument.
            Ok(text) => unsafe { OUT.hand_out(&text, out) },
            Err(e) => e,
        }
    })
}

static SUGGESTER: RigSuggesterV1 = RigSuggesterV1 { suggest, options_schema_json: options_schema };

extern "C" fn get_suggester() -> *const RigSuggesterV1 {
    &SUGGESTER
}

extern "C" fn info() -> *const RigPluginInfo {
    &INFO
}
extern "C" fn init(_h: *mut RigHost) -> i32 {
    RIG_OK
}
extern "C" fn shutdown() {
    OUT.clear();
}

const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: None, get_exporter: None, manifest_toml: include_str!("../plugin.toml") };

bw_plugin_abi::export_plugin!(ENTRY);
bw_plugin_abi::export_suggester!(get_suggester);

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal MP4: ftyp + moov(mvhd v0, stsz) with `frames` samples at
    /// 30 fps over `frames`/30 seconds.
    fn mp4(frames: u32) -> Vec<u8> {
        // mvhd payload: version+flags(4), creation/modification(8),
        // timescale(12..16), duration(16..20).
        let mut body = vec![0u8; 100];
        body[12..16].copy_from_slice(&30u32.to_be_bytes());
        body[16..20].copy_from_slice(&frames.to_be_bytes());
        let mut mvhd_box = (8 + body.len() as u32).to_be_bytes().to_vec();
        mvhd_box.extend_from_slice(b"mvhd");
        mvhd_box.extend_from_slice(&body);
        let mut stsz_body = vec![0u8; 20];
        stsz_body[8..12].copy_from_slice(&frames.to_be_bytes());
        let mut stsz = (8 + stsz_body.len() as u32).to_be_bytes().to_vec();
        stsz.extend_from_slice(b"stsz");
        stsz.extend_from_slice(&stsz_body);
        let mut moov_body = mvhd_box;
        moov_body.extend_from_slice(&stsz);
        let mut moov = (8 + moov_body.len() as u32).to_be_bytes().to_vec();
        moov.extend_from_slice(b"moov");
        moov.extend_from_slice(&moov_body);
        let mut ftyp_body = b"isom".to_vec();
        ftyp_body.extend_from_slice(&0u32.to_be_bytes());
        let mut ftyp = (8 + ftyp_body.len() as u32).to_be_bytes().to_vec();
        ftyp.extend_from_slice(b"ftyp");
        ftyp.extend_from_slice(&ftyp_body);
        let mut v = ftyp;
        v.extend_from_slice(&moov);
        v
    }

    #[test]
    fn the_container_gives_frames_and_a_clamped_rate() {
        let (frames, fps) = mp4_frames_fps(&mp4(90)).unwrap();
        assert_eq!((frames, fps as i64), (90, 30));
        assert!(mp4_frames_fps(b"junk").unwrap_err().contains("not an MP4"));
    }

    #[test]
    fn the_tracker_is_deterministic_and_the_jaw_moves() {
        let a = SyntheticTracker.sample(0, 90, 12345);
        let b = SyntheticTracker.sample(0, 90, 12345);
        assert_eq!(a, b, "deterministic");
        let jaw = idx("jawOpen");
        assert!(a.iter().all(|&x| (0.0..=1.0).contains(&x)));
        // The jaw opens somewhere in the first second and is not always shut.
        let open: Vec<usize> = (0..30).filter(|&f| SyntheticTracker.sample(f, 90, 12345)[jaw] > 0.1).collect();
        assert!(!open.is_empty(), "the jaw never opens");
        // The MediaPipe slot currently delegates, so it agrees.
        assert_eq!(MediaPipeArkit52.sample(7, 90, 999), SyntheticTracker.sample(7, 90, 999));
    }

    #[test]
    fn the_suggestion_has_a_face_skeleton_and_full_weights() {
        let positions: Vec<[f32; 3]> = (0..10).map(|i| [i as f32 * 0.01, i as f32 * 0.02, 0.0]).collect();
        let weights = SyntheticTracker.sample(45, 90, 7);
        let doc = face_suggestion(3, &positions, &weights);
        assert_eq!(doc["schema"], RIG_SUGGESTION_SCHEMA);
        assert_eq!(doc["mesh"], 3);
        assert_eq!(doc["space"], "mesh");
        assert_eq!(doc["joints"].as_array().unwrap().len(), 5);
        assert_eq!(doc["weights"].as_array().unwrap().len(), 10);
        assert_eq!(doc["provenance"]["tool"], "bonewrite-face-tracker");
        assert!(doc["provenance"]["settings"]["arkit52"].is_object());
        // The jaw joint sits below the head, and drops when the jaw opens.
        let head = doc["joints"][0]["position"][1].as_f64().unwrap();
        let jaw_y = doc["joints"][1]["position"][1].as_f64().unwrap();
        assert!(jaw_y < head);
        let open_doc = face_suggestion(3, &positions, &{
            let mut w = [0.0f32; 52];
            w[idx("jawOpen")] = 1.0;
            w
        });
        assert!(open_doc["joints"][1]["position"][1].as_f64().unwrap() < jaw_y);
    }
}