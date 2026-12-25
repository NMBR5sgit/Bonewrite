//! fmt_bvh tests: the pure parser, the importer/exporter through the real
//! plugin host, hostile input, round trips and determinism.

use super::*;
use crate::clip::{ANIMATION_KEY, Clip, JOINTS_KEY};
use crate::parse::Channel;
use bw_core::{Category, FidelityReport};
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrScene, IrSkeleton};
use bw_math::{Quat, Trs, quat_from_axis_angle, quat_mul, quat_rotate};
use bw_plugin_host::{ExportOutcome, HostError, ImportOutcome, OpOptions, Registry};
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ helpers

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn reg() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(ENTRY).unwrap();
    r
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_bvh_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn opts(json: &str) -> OpOptions {
    OpOptions { options_json: Some(json.into()), ..Default::default() }
}

fn import_with(text: &str, o: &str) -> Result<ImportOutcome, HostError> {
    let t = Tmp::new("in");
    let p = t.write("x.bvh", text);
    reg().import(&p, opts(o))
}

fn import(text: &str) -> ImportOutcome {
    import_with(text, "{}").unwrap_or_else(|e| panic!("{e:?}"))
}

fn export_with(scene: &IrScene, o: &str) -> Result<(String, ExportOutcome), HostError> {
    let t = Tmp::new("out");
    let p = t.0.join("out.bvh");
    let out = reg().export(scene, &p, opts(o))?;
    Ok((std::fs::read_to_string(&p).unwrap(), out))
}

fn export(scene: &IrScene) -> (String, ExportOutcome) {
    export_with(scene, "{}").unwrap_or_else(|e| panic!("{e:?}"))
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a bw_core::ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code} missing from:\n{}", r.to_text()))
}

fn plugin_err(r: Result<ImportOutcome, HostError>) -> (i32, FidelityReport) {
    match r {
        Err(HostError::Plugin { code, report, .. }) => (code, report),
        other => panic!("expected plugin error, got {:?}", other.map(|o| o.report.to_text())),
    }
}

/// The scene's typed clips in the per-bone track shape of [`Clip`] (all of
/// a track's channels share the key times).
fn clips(scene: &IrScene) -> Vec<Clip> {
    scene
        .animations
        .iter()
        .map(|a| {
            let times: Vec<f64> = a.channels.first().map(|c| c.times.iter().map(|t| f64::from(*t)).collect()).unwrap_or_default();
            let mut tracks: Vec<clip::Track> = Vec::new();
            for ch in &a.channels {
                assert_eq!(ch.times.iter().map(|t| f64::from(*t)).collect::<Vec<_>>(), times, "channels share key times");
                let AnimTarget::Bone { skeleton, bone_id } = ch.target else { panic!("not a bone channel") };
                let name = scene.skeletons.iter().find(|s| s.id == skeleton).and_then(|s| s.bones.iter().find(|b| b.id == bone_id)).map(|b| b.name.clone()).unwrap();
                let at = match tracks.iter().position(|t| t.bone_id == bone_id) {
                    Some(i) => i,
                    None => {
                        tracks.push(clip::Track { bone_id, bone: name, translation: None, rotation: None });
                        tracks.len() - 1
                    }
                };
                let v: Vec<f64> = ch.values.iter().map(|x| f64::from(*x)).collect();
                match ch.path {
                    AnimPath::Translation => tracks[at].translation = Some(v.chunks(3).map(|c| [c[0], c[1], c[2]]).collect()),
                    AnimPath::Rotation => tracks[at].rotation = Some(v.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect()),
                    p => panic!("unexpected path {p:?}"),
                }
            }
            let frame_time = (times.len() > 1).then(|| times[1] - times[0]);
            Clip { name: a.name.clone(), skeleton: Some(0), frame_time, times, tracks }
        })
        .collect()
}

/// A typed clip for skeleton id `sk` from per-bone tracks.
fn typed_clip(sk: u32, c: &Clip) -> IrAnimationClip {
    let times: Vec<f32> = c.times.iter().map(|t| *t as f32).collect();
    let mut channels = Vec::new();
    for t in &c.tracks {
        let target = AnimTarget::Bone { skeleton: sk, bone_id: t.bone_id };
        if let Some(v) = &t.translation {
            channels.push(IrAnimChannel {
                target,
                path: AnimPath::Translation,
                interpolation: Interpolation::Linear,
                times: times.clone(),
                values: v.iter().flatten().map(|x| *x as f32).collect(),
            });
        }
        if let Some(v) = &t.rotation {
            channels.push(IrAnimChannel {
                target,
                path: AnimPath::Rotation,
                interpolation: Interpolation::Linear,
                times: times.clone(),
                values: v.iter().flatten().map(|x| *x as f32).collect(),
            });
        }
    }
    IrAnimationClip { name: c.name.clone(), channels }
}

fn close3(a: [f64; 3], b: [f64; 3], eps: f64) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= eps)
}

/// Angle between two rotations (radians), sign-independent.
fn qdist(a: Quat, b: Quat) -> f64 {
    let s = if a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>() < 0.0 { -1.0 } else { 1.0 };
    2.0 * a.iter().zip(&b).map(|(x, y)| (x - s * y).abs()).fold(0.0, f64::max)
}

/// Hand-written: two ROOTs, End Sites, a name with a space, a brace on the
/// name line, mixed channel orders and subsets, a joint with no channels.
const SAMPLE: &str = "HIERARCHY
ROOT Hips
{
\tOFFSET 1 2 3
\tCHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation
\tJOINT Left Leg
\t{
\t\tOFFSET 10 -40 0
\t\tCHANNELS 3 Xrotation Yrotation Zrotation
\t\tEnd Site
\t\t{
\t\t\tOFFSET 0 -30 0
\t\t}
\t}
\tJOINT Spine {
\t\tOFFSET 0 20 0
\t\tCHANNELS 3 Yrotation Zrotation Xrotation
\t\tJOINT Fixed
\t\t{
\t\t\tOFFSET 0 15 0
\t\t\tCHANNELS 0
\t\t\tEnd Site
\t\t\t{
\t\t\t\tOFFSET 0 5 0
\t\t\t}
\t\t}
\t}
}
ROOT Prop
{
\tOFFSET 50 0 0
\tCHANNELS 3 Yrotation Xposition Zposition
\tEnd Site
\t{
\t\tOFFSET 0 0 10
\t}
}
MOTION
Frames: 3
Frame Time: 0.5
0 90 0 0 0 0 0 0 0 0 0 0 0 50 0
1 91 2 10 20 30 30 -20 10 5 6 7 45 51 1
2 92 4 -90 45 180 0 0 90 0 90 0 90 52
2
";

// ------------------------------------------------------------------ parser

#[test]
fn parses_two_roots_end_sites_and_mixed_channels() {
    let d = parse::parse(SAMPLE).unwrap();
    let names: Vec<&str> = d.joints.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["Hips", "Left Leg", "Spine", "Fixed", "Prop"]);
    let parents: Vec<Option<usize>> = d.joints.iter().map(|j| j.parent).collect();
    assert_eq!(parents, [None, Some(0), Some(0), Some(2), None]);
    assert_eq!(d.joints[1].offset, [10.0, -40.0, 0.0]);
    assert_eq!(d.joints[1].channels, [Channel::Rot(0), Channel::Rot(1), Channel::Rot(2)]);
    assert_eq!(d.joints[2].channels, [Channel::Rot(1), Channel::Rot(2), Channel::Rot(0)]);
    assert_eq!(d.joints[4].channels, [Channel::Rot(1), Channel::Pos(0), Channel::Pos(2)]);
    assert!(d.joints[3].channels.is_empty());
    let first: Vec<usize> = d.joints.iter().map(|j| j.first_value).collect();
    assert_eq!(first, [0, 6, 9, 12, 12]);
    assert_eq!(d.channel_count, 15);
    assert_eq!(d.joints[1].end_site, Some([0.0, -30.0, 0.0]));
    assert_eq!(d.joints[0].end_site, None);
    assert_eq!(d.joints[4].end_site, Some([0.0, 0.0, 10.0]));
    let m = d.motion.as_ref().unwrap();
    assert_eq!((m.frames_declared, m.frames, m.frame_time, m.partial_values, m.extra_tokens), (3, 3, 0.5, 0, 0));
    // Line breaks in the data are not significant ("52\n2").
    assert_eq!(d.frame(2).unwrap(), [2.0, 92.0, 4.0, -90.0, 45.0, 180.0, 0.0, 0.0, 90.0, 0.0, 90.0, 0.0, 90.0, 52.0, 2.0]);
    assert_eq!(d.frame(3), None);
}

#[test]
fn frame_values_follow_channel_semantics() {
    let d = parse::parse(SAMPLE).unwrap();
    let f1 = d.frame(1).unwrap();
    // Position channels replace the OFFSET on their axes only.
    assert_eq!(frame_translation(&d.joints[0], f1), [1.0, 91.0, 2.0]);
    assert_eq!(frame_translation(&d.joints[4], f1), [51.0, 0.0, 1.0]);
    assert_eq!(frame_translation(&d.joints[1], f1), [10.0, -40.0, 0.0]);
    // Rotations compose in channel order.
    let close = |a: Quat, b: Quat| qdist(a, b) < 1e-12;
    assert!(close(frame_rotation(&d.joints[0], f1), rot::compose([(2, 10.0), (0, 20.0), (1, 30.0)])));
    assert!(close(frame_rotation(&d.joints[1], f1), rot::compose([(0, 30.0), (1, -20.0), (2, 10.0)])));
    assert!(close(frame_rotation(&d.joints[2], f1), rot::compose([(1, 5.0), (2, 6.0), (0, 7.0)])));
    assert!(close(frame_rotation(&d.joints[4], f1), rot::axis_quat(1, 45.0)));
    assert!(close(frame_rotation(&d.joints[3], f1), bw_math::QUAT_IDENTITY));
}

/// Every prefix and a set of corruptions parse to Ok or a coded error,
/// never a panic.
#[test]
fn hostile_input_never_panics() {
    let codes = ["BVH_NOT_BVH", "BVH_TRUNCATED", "BVH_STRUCTURE", "BVH_BAD_NUMBER", "BVH_BAD_CHANNELS", "BVH_MOTION", "BVH_NO_JOINTS", "BVH_TOO_LARGE"];
    for cut in 0..=SAMPLE.len() {
        if let Err(e) = parse::parse(&SAMPLE[..cut]) {
            assert!(codes.contains(&e.code), "{}: {e:?}", cut);
        }
    }
    let bytes = SAMPLE.as_bytes();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    for _ in 0..2000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let mut b = bytes.to_vec();
        let at = (seed as usize) % b.len();
        b[at] = (seed >> 32) as u8;
        let text = String::from_utf8_lossy(&b);
        if let Err(e) = parse::parse(&text) {
            assert!(codes.contains(&e.code), "{e:?}");
        }
    }
}

#[test]
fn malformed_files_report_coded_errors() {
    let cases: [(&str, &str); 12] = [
        ("", "BVH_NOT_BVH"),
        ("garbage \u{1} \u{2}", "BVH_NOT_BVH"),
        ("HIERARCHY\n", "BVH_NO_JOINTS"),
        ("HIERARCHY\nMOTION\nFrames: 0\nFrame Time: 1\n", "BVH_NO_JOINTS"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0", "BVH_TRUNCATED"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 x\n}\n", "BVH_BAD_NUMBER"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 NaN\n}\n", "BVH_BAD_NUMBER"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 1 Wrotation\n}\n", "BVH_BAD_CHANNELS"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 2 Xrotation Xrotation\n}\n", "BVH_BAD_CHANNELS"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 12\n}\n", "BVH_BAD_CHANNELS"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\n}\nMOTION\nFrames: 99999999999\nFrame Time: 0.1\n0\n", "BVH_TOO_LARGE"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\n}\nMOTION\nFrames: 1\nFrame Time: 0.1\nzz\n", "BVH_BAD_NUMBER"),
    ];
    for (text, code) in cases {
        let (rc, report) = plugin_err(import_with(text, "{}"));
        assert_eq!(rc, RIG_ERR_FORMAT, "{text:?}");
        let e = entry(&report, code);
        assert_eq!(e.category, Category::Error, "{text:?}");
    }
    // frames x channels over the value limit.
    let many = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation\n}\nMOTION\nFrames: 9000000\nFrame Time: 0.1\n";
    assert_eq!(parse::parse(many).unwrap_err().code, "BVH_TOO_LARGE");
    // Missing structure pieces.
    for (t, code) in [
        ("HIERARCHY\nROOT a\n{\nCHANNELS 0\n}\n", "BVH_STRUCTURE"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nOFFSET 0 0 0\n}\n", "BVH_STRUCTURE"),
        ("HIERARCHY\nJOINT a\n{\nOFFSET 0 0 0\n}\n", "BVH_STRUCTURE"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nEnd Sight\n{\nOFFSET 0 0 0\n}\n}\n", "BVH_STRUCTURE"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\n}\nMOTION\nFrame Time: 1\n", "BVH_MOTION"),
        ("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\n}\nMOTION\nFrames: -1\nFrame Time: 1\n", "BVH_MOTION"),
    ] {
        assert_eq!(parse::parse(t).unwrap_err().code, code, "{t:?}");
    }
}

#[test]
fn nesting_and_joint_limits() {
    let deep = parse::MAX_DEPTH + 1;
    let mut s = String::from("HIERARCHY\n");
    for i in 0..deep {
        s.push_str(if i == 0 { "ROOT j\n{\nOFFSET 0 1 0\n" } else { "JOINT j\n{\nOFFSET 0 1 0\n" });
    }
    s.push_str(&"}\n".repeat(deep));
    assert_eq!(parse::parse(&s).unwrap_err().code, "BVH_TOO_LARGE");

    let mut s = String::from("HIERARCHY\nROOT r\n{\nOFFSET 0 0 0\n");
    for _ in 0..parse::MAX_JOINTS {
        s.push_str("JOINT j\n{\nOFFSET 0 0 0\n}\n");
    }
    s.push_str("}\n");
    assert_eq!(parse::parse(&s).unwrap_err().code, "BVH_TOO_LARGE");
}

// ------------------------------------------------------------------ import

#[test]
fn imports_multi_root_skeleton_and_clip() {
    let out = import(SAMPLE);
    let s = &out.scene;
    assert_eq!(s.skeletons.len(), 1);
    let sk = &s.skeletons[0];
    assert_eq!(sk.name, "Hips");
    assert_eq!(sk.root_count, 2);
    assert_eq!(sk.bones.len(), 5);
    assert!(sk.bones.iter().enumerate().all(|(i, b)| b.id == i as u32 && b.rest_local == b.bind_local));
    assert!(close3(sk.bones[1].rest_local.t, [0.1, -0.4, 0.0], 1e-15));
    assert_eq!(sk.bones[1].rest_local.r, [0.0, 0.0, 0.0, 1.0]);
    let lens: Vec<f64> = sk.bones.iter().map(|b| b.length).collect();
    let want = [(10.0f64 * 10.0 + 40.0 * 40.0).sqrt() * 0.01, 0.30, 0.15, 0.05, 0.10];
    assert!(lens.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-12), "{lens:?}");
    assert_eq!(s.source_metadata.format.as_deref(), Some("bvh"));
    assert_eq!(s.source_metadata.source_unit_scale_meters, Some(0.01));
    assert!(!s.extensions.data.contains_key(ANIMATION_KEY), "motion is a typed clip, not the legacy extension");
    assert_eq!(s.animations.len(), 1);
    assert_eq!(s.animations[0].name, "x", "clip is named after the file stem");
    assert!(s.animations[0].channels.iter().all(|c| c.interpolation == Interpolation::Linear && c.problem().is_none()));
    // Hips and Prop have translation + rotation, Left Leg and Spine rotation only; Fixed has none.
    assert_eq!(s.animations[0].channels.len(), 2 + 1 + 1 + 2);

    let c = clips(s);
    assert_eq!(c.len(), 1);
    let c = &c[0];
    assert_eq!(c.times, [0.0, 0.5, 1.0]);
    assert_eq!(c.frame_time, Some(0.5));
    // Fixed (no channels) has no track.
    let ids: Vec<u32> = c.tracks.iter().map(|t| t.bone_id).collect();
    assert_eq!(ids, [0, 1, 2, 4]);
    let hips = &c.tracks[0];
    assert!(close3(hips.translation.as_ref().unwrap()[1], [0.01, 0.91, 0.02], 1e-6));
    assert!(qdist(hips.rotation.as_ref().unwrap()[1], rot::compose([(2, 10.0), (0, 20.0), (1, 30.0)])) < 1e-6);
    let leg = &c.tracks[1];
    assert!(leg.translation.is_none());
    assert!(qdist(leg.rotation.as_ref().unwrap()[1], rot::compose([(0, 30.0), (1, -20.0), (2, 10.0)])) < 1e-6);
    let prop = &c.tracks[3];
    assert!(close3(prop.translation.as_ref().unwrap()[2], [0.52, 0.0, 0.02], 1e-6));

    // bvh:joints keeps CHANNELS and End Sites (metres).
    let j = &s.extensions.data[JOINTS_KEY];
    assert_eq!(j[1]["channels"], serde_json::json!(["Xrotation", "Yrotation", "Zrotation"]));
    assert_eq!(j[1]["end_site"], serde_json::json!([0.0, -0.3, 0.0]));
    assert!(j[0]["end_site"].is_null());

    let r = &out.report;
    assert_eq!(entry(r, "BVH_MOTION_AS_CLIP").category, Category::Converted);
    assert_eq!(entry(r, "BVH_UNITS_ASSUMED").category, Category::Read);
    assert_eq!(entry(r, "BVH_END_SITES_AS_LENGTH").category, Category::Converted);
    assert!(!has(r, "BVH_BONE_LENGTH_DEFAULTED"));
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
}

/// Intrinsic order through the whole importer: Zrotation 90 then
/// Xrotation 90 maps the bone's +Y to +Z.
#[test]
fn import_rotation_order_against_known_vector() {
    let t = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 2 Zrotation Xrotation\nEnd Site\n{\nOFFSET 0 1 0\n}\n}\nMOTION\nFrames: 1\nFrame Time: 0.1\n90 90\n";
    let c = clips(&import(t).scene);
    let q = c[0].tracks[0].rotation.as_ref().unwrap()[0];
    assert!(close3(quat_rotate(q, [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0], 1e-6));
}

#[test]
fn import_options_scale_and_z_up() {
    let out = import_with(SAMPLE, r#"{"scale":1.0,"up_axis":"z"}"#).unwrap();
    let b = &out.scene.skeletons[0].bones[1];
    // (x, y, z)_zup -> (x, z, -y)
    assert!(close3(b.rest_local.t, [10.0, 0.0, 40.0], 1e-12), "{:?}", b.rest_local.t);
    assert!(has(&out.report, "BVH_SPACE_CONVERTED"));
    assert_eq!(out.scene.source_metadata.source_unit_scale_meters, Some(1.0));
    // Bad option values are rejected by the host's schema check.
    assert!(import_with(SAMPLE, r#"{"scale":0}"#).is_err());
    assert!(import_with(SAMPLE, r#"{"up_axis":"x"}"#).is_err());
}

#[test]
fn motion_count_mismatches_are_reported() {
    let head = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 3 Xposition Yposition Zposition\nEnd Site\n{\nOFFSET 0 1 0\n}\n}\nMOTION\n";
    // Short: 2 complete frames of 4 declared, plus one partial value.
    let out = import(&format!("{head}Frames: 4\nFrame Time: 0.1\n1 2 3\n4 5 6\n7\n"));
    let e = entry(&out.report, "BVH_MOTION_TRUNCATED");
    assert_eq!(e.category, Category::Dropped);
    assert_eq!(clips(&out.scene)[0].times.len(), 2);
    // Long: extra values are reported, not read.
    let out = import(&format!("{head}Frames: 1\nFrame Time: 0.1\n1 2 3 4 5\n"));
    assert_eq!(entry(&out.report, "BVH_MOTION_EXTRA_DATA").category, Category::Dropped);
    assert_eq!(clips(&out.scene)[0].times.len(), 1);
    // Zero frame time with several frames.
    let out = import(&format!("{head}Frames: 2\nFrame Time: 0\n1 2 3 4 5 6\n"));
    assert_eq!(entry(&out.report, "BVH_FRAME_TIME_DEFAULTED").category, Category::Approximated);
    assert!((clips(&out.scene)[0].times[1] - DEFAULT_FRAME_TIME).abs() < 1e-7);
    // No MOTION, and MOTION with no complete frame.
    let out = import("HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\n}\n");
    assert!(has(&out.report, "BVH_NO_MOTION") && out.scene.animations.is_empty());
    assert!(has(&out.report, "BVH_BONE_LENGTH_DEFAULTED"));
    let out = import(&format!("{head}Frames: 2\nFrame Time: 0.1\n1 2\n"));
    assert!(has(&out.report, "BVH_NO_FRAMES") && has(&out.report, "BVH_MOTION_TRUNCATED"));
    // Scale channels are parsed and their data reported as dropped.
    let t = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 4 Xrotation Xscale Yscale Zscale\n}\nMOTION\nFrames: 1\nFrame Time: 0.1\n5 1 2 1\n";
    let out = import(t);
    assert_eq!(entry(&out.report, "BVH_SCALE_CHANNELS_DROPPED").category, Category::Dropped);
    assert!(qdist(clips(&out.scene)[0].tracks[0].rotation.as_ref().unwrap()[0], rot::axis_quat(0, 5.0)) < 1e-6);
}

#[test]
fn sniffing() {
    let p = |s: &[u8]| probe(std::ptr::null(), s.as_ptr(), s.len());
    assert_eq!(p(b"HIERARCHY\nROOT"), 90);
    assert_eq!(p(b"\xEF\xBB\xBF  hierarchy\r\n"), 90);
    assert_eq!(p(b"HIERARCHYX"), 0);
    assert_eq!(p(b"glTF"), 0);
    assert_eq!(p(b""), 0);
}

// ------------------------------------------------------------------ export

#[test]
fn number_formatting_is_stable() {
    assert_eq!(format_number(1.5), "1.5");
    assert_eq!(format_number(2.0), "2");
    assert_eq!(format_number(-0.0), "0");
    assert_eq!(format_number(-0.0000001), "0");
    assert_eq!(format_number(0.1 + 0.2), "0.3");
    assert_eq!(format_number(-12.3456789), "-12.345679");
    assert_eq!(format_number(1e7), "10000000");
}

/// BVH → IR → BVH → IR keeps joints, offsets, lengths and keys.
#[test]
fn round_trip_keeps_bones_offsets_and_keys() {
    let a = import(SAMPLE);
    let (text, out) = export(&a.scene);
    assert!(text.starts_with("HIERARCHY\nROOT Hips\n{\n\tOFFSET 1 2 3\n\tCHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation\n"), "{text}");
    assert!(text.contains("\tJOINT Left_Leg\n") && text.contains("ROOT Prop\n"), "{text}");
    assert!(text.contains("MOTION\nFrames: 3\nFrame Time: 0.5\n"), "{text}");
    let r = &out.report;
    assert!(has(r, "BVH_NAMES_SANITIZED") && has(r, "BVH_CHANNELS_NORMALIZED"), "{}", r.to_text());
    assert!(!has(r, "BVH_BONE_LENGTH_DERIVED") && !has(r, "BVH_REST_ROTATIONS_BAKED"), "{}", r.to_text());

    let b = import(&text);
    let (sa, sb) = (&a.scene.skeletons[0], &b.scene.skeletons[0]);
    assert_eq!(sa.bones.len(), sb.bones.len());
    assert_eq!(sb.root_count, 2);
    for (x, y) in sa.bones.iter().zip(&sb.bones) {
        assert_eq!(x.parent_index, y.parent_index);
        assert_eq!(x.name.replace(' ', "_"), y.name);
        assert!(close3(x.rest_local.t, y.rest_local.t, 1e-12), "{} {:?} {:?}", x.name, x.rest_local.t, y.rest_local.t);
        assert!((x.length - y.length).abs() < 1e-9, "{}", x.name);
    }
    let (ca, cb) = (&clips(&a.scene)[0], &clips(&b.scene)[0]);
    assert_eq!(ca.times, cb.times);
    for (i, bone) in sa.bones.iter().enumerate() {
        let ta = ca.tracks.iter().find(|t| t.bone_id == i as u32);
        let tb = cb.tracks.iter().find(|t| t.bone_id == i as u32).expect("every exported joint has rotation channels");
        for f in 0..ca.times.len() {
            let ra = ta.and_then(|t| t.rotation.as_ref()).map_or(bw_math::QUAT_IDENTITY, |v| v[f]);
            let ga = ta.and_then(|t| t.translation.as_ref()).map_or(bone.rest_local.t, |v| v[f]);
            let rb = tb.rotation.as_ref().unwrap()[f];
            let gb = tb.translation.as_ref().map_or(sb.bones[i].rest_local.t, |v| v[f]);
            assert!(qdist(ra, rb) < 1e-6, "{} frame {f}: {ra:?} vs {rb:?}", bone.name);
            assert!(close3(ga, gb, 2e-6), "{} frame {f}: {ga:?} vs {gb:?}", bone.name);
        }
    }
    // End Sites come back from bvh:joints.
    assert_eq!(b.scene.extensions.data[JOINTS_KEY][1]["end_site"], serde_json::json!([0.0, -0.3, 0.0]));
}

#[test]
fn export_is_deterministic_and_idempotent() {
    let a = import(SAMPLE);
    let (t1, r1) = export(&a.scene);
    let (t2, r2) = export(&a.scene);
    assert_eq!(t1, t2);
    assert_eq!(r1.report, r2.report);
    // Importing the same file twice gives the same scene and report.
    let t = Tmp::new("det");
    let p = t.write("same.bvh", SAMPLE);
    let (x, y) = (reg().import(&p, OpOptions::default()).unwrap(), reg().import(&p, OpOptions::default()).unwrap());
    assert_eq!((x.scene, x.report), (y.scene, y.report));
    // export(import(export(x))) == export(x): values are already on the grid.
    let (t3, _) = export(&import(&t1).scene);
    assert_eq!(t1, t3);
}

fn bone(id: u32, parent: i32, name: &str, t: [f64; 3], r: Quat, length: f64) -> IrBone {
    IrBone::new(id, parent, name, Trs { t, r, s: [1.0; 3] }, length)
}

/// World head positions per frame of a skeleton under a clip (FK).
fn world_heads(sk: &IrSkeleton, c: &Clip) -> Vec<Vec<[f64; 3]>> {
    (0..c.times.len())
        .map(|f| {
            let mut w: Vec<([f64; 3], Quat)> = Vec::new();
            for (i, b) in sk.bones.iter().enumerate() {
                let tr = c.tracks.iter().find(|t| t.bone_id == b.id);
                let t = tr.and_then(|t| t.translation.as_ref()).map_or(b.rest_local.t, |v| v[f]);
                let r = tr.and_then(|t| t.rotation.as_ref()).map_or(b.rest_local.r, |v| v[f]);
                let g = if b.parent_index >= 0 {
                    let (pp, pq) = w[b.parent_index as usize];
                    let d = quat_rotate(pq, t);
                    ([pp[0] + d[0], pp[1] + d[1], pp[2] + d[2]], quat_mul(pq, r))
                } else {
                    (t, r)
                };
                assert!(i == w.len());
                w.push(g);
            }
            w.into_iter().map(|(p, _)| p).collect()
        })
        .collect()
}

/// An IR scene that is not from BVH: rest rotations, keyed translation and
/// rotation, plus data BVH cannot hold. Its motion is a typed clip.
fn ir_scene() -> IrScene {
    let mut s = ir_scene_legacy();
    let (c, rej) = clip::from_json(&s.extensions.data.remove(ANIMATION_KEY).unwrap());
    assert_eq!(rej, clip::Rejected::default());
    s.animations.push(typed_clip(0, &c[0]));
    s
}

/// The same scene with its motion in the legacy `bvh:animation` extension
/// (what ABI v1 builds of this plugin imported).
fn ir_scene_legacy() -> IrScene {
    let qz = quat_from_axis_angle([0.0, 0.0, 1.0], 0.5);
    let qx = quat_from_axis_angle([1.0, 0.0, 0.0], 0.3);
    let mut s = IrScene::default();
    let bones = vec![
        bone(10, -1, "root", [0.0, 1.0, 0.0], qz, 0.5),
        bone(11, 0, "mid", [0.0, 0.5, 0.0], qx, 0.4),
        bone(12, 1, "tip", [0.0, 0.4, 0.0], bw_math::QUAT_IDENTITY, 0.3),
    ];
    s.skeletons.push(IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 1 });
    s.skeletons.push(IrSkeleton { id: 1, name: "other".into(), bones: vec![bone(0, -1, "o", [0.0; 3], bw_math::QUAT_IDENTITY, 1.0)], root_count: 1 });
    let c = Clip {
        name: "wave".into(),
        skeleton: Some(0),
        frame_time: None,
        times: vec![0.0, 0.25, 0.5],
        tracks: vec![
            clip::Track {
                bone_id: 10,
                bone: "root".into(),
                translation: Some(vec![[0.0, 1.0, 0.0], [0.1, 1.1, 0.0], [0.2, 1.0, -0.1]]),
                rotation: Some(vec![qz, quat_mul(qz, quat_from_axis_angle([0.0, 1.0, 0.0], 0.7)), qx]),
            },
            clip::Track {
                bone_id: 11,
                bone: "mid".into(),
                translation: Some(vec![[0.0, 0.5, 0.0], [0.0, 0.6, 0.0], [0.0, 0.5, 0.05]]),
                rotation: Some(vec![qx, bw_math::QUAT_IDENTITY, quat_from_axis_angle([1.0, 1.0, 0.0], -1.2)]),
            },
        ],
    };
    s.extensions.data.insert(ANIMATION_KEY.into(), clip::to_json(&[c]));
    s.extensions.data.insert("other:thing".into(), serde_json::json!(1));
    s
}

#[test]
fn ir_export_keeps_posed_world_positions_and_reports_losses() {
    let mut s = ir_scene();
    s.meshes.push(bw_ir::IrMesh {
        id: 0,
        name: "m".into(),
        positions: vec![[0.0; 3]; 3],
        indices: vec![0, 1, 2],
        skin: Some(bw_ir::IrSkinBinding {
            skeleton: 0,
            influences_per_vertex: vec![vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }]; 3],
            inverse_bind_matrices: vec![bw_math::IDENTITY; 3],
        }),
        blend_shapes: vec![bw_ir::IrBlendShape { name: "b".into(), position_deltas: vec![[0.0; 3]; 3], ..Default::default() }],
        ..Default::default()
    });
    s.materials.push(bw_ir::IrMaterial { name: "mat".into(), base_color: [1.0; 4], metallic: 0.0, roughness: 1.0, ..bw_ir::IrMaterial::default() });
    let (text, out) = export(&s);
    let r = &out.report;
    for code in [
        "BVH_MESHES_DROPPED",
        "BVH_SKIN_DROPPED",
        "BVH_MORPHS_DROPPED",
        "BVH_MATERIALS_DROPPED",
        "BVH_EXTRA_SKELETONS_DROPPED",
        "BVH_EXTENSIONS_DROPPED",
        "BVH_SKELETON_NAME_DROPPED",
    ] {
        assert_eq!(entry(r, code).category, Category::Dropped, "{code}");
    }
    assert_eq!(entry(r, "BVH_REST_ROTATIONS_BAKED").category, Category::Approximated);
    assert!(has(r, "BVH_BONE_IDS_RENUMBERED") && has(r, "BVH_JOINT_POSITION_CHANNELS"), "{}", r.to_text());
    assert!(!has(r, "BVH_BONE_LENGTH_DERIVED"), "{}", r.to_text());
    assert!(text.contains("\tJOINT mid\n\t{\n\t\tOFFSET"), "{text}");
    assert!(text.contains("CHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation"));

    let b = import(&text);
    let sb = &b.scene.skeletons[0];
    assert_eq!(sb.bones.len(), 3);
    let lens: Vec<f64> = sb.bones.iter().map(|b| b.length).collect();
    assert!(lens.iter().zip([0.5, 0.4, 0.3]).all(|(a, b)| (a - b).abs() < 1e-7), "{lens:?}");
    let wa = world_heads(&s.skeletons[0], &clips(&s)[0]);
    let wb = world_heads(sb, &clips(&b.scene)[0]);
    assert_eq!(wa.len(), wb.len());
    for (f, (x, y)) in wa.iter().zip(&wb).enumerate() {
        for (k, (p, q)) in x.iter().zip(y).enumerate() {
            assert!(close3(*p, *q, 2e-6), "frame {f} bone {k}: {p:?} vs {q:?}");
        }
    }
    // The tip End Site is the posed tail: check frame 0 world tail positions.
    let tail_a = {
        let mut q = bw_math::QUAT_IDENTITY;
        for b in &s.skeletons[0].bones {
            q = quat_mul(q, b.rest_local.r);
        }
        let d = quat_rotate(q, [0.0, 0.3, 0.0]);
        [wa[0][2][0] + d[0], wa[0][2][1] + d[1], wa[0][2][2] + d[2]]
    };
    let e = b.scene.extensions.data[JOINTS_KEY][2]["end_site"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    // Re-imported frames are world-aligned at rest; at frame 0 (the rest
    // pose) the BVH world rotation is identity, so tail = head + End Site.
    assert!(close3(tail_a, [wb[0][2][0] + e[0], wb[0][2][1] + e[1], wb[0][2][2] + e[2]], 2e-6));
}

#[test]
fn export_options_select_skeleton_clip_and_rate() {
    let s = ir_scene();
    // Second skeleton, rest frame only: option-dependent notes come from write.
    let (text, out) = export_with(&s, r#"{"skeleton":1,"clip":-1}"#).unwrap();
    assert!(text.contains("ROOT o\n") && text.contains("Frames: 1\n"), "{text}");
    assert!(has(&out.report, "BVH_REST_FRAME_ONLY") && has(&out.report, "BVH_ANIMATION_DROPPED"));
    assert!(has(&out.report, "BVH_TRACKS_UNMATCHED") || !text.contains("ROOT root"));
    // Resampling at 8 frames/s over 0.5 s gives 5 frames.
    let (text, out) = export_with(&s, r#"{"frame_rate":8}"#).unwrap();
    assert!(text.contains("Frames: 5\nFrame Time: 0.125\n"), "{text}");
    assert_eq!(entry(&out.report, "BVH_ANIMATION_RESAMPLED").category, Category::Approximated);
    // Out-of-range selections fail with a coded error.
    for (o, code) in [(r#"{"skeleton":5}"#, "BVH_SKELETON_OPTION"), (r#"{"clip":3}"#, "BVH_CLIP_OPTION")] {
        match export_with(&s, o) {
            Err(HostError::Plugin { code: rc, report, .. }) => {
                assert_eq!(rc, RIG_ERR_INVALID);
                assert_eq!(entry(&report, code).category, Category::Error);
            }
            other => panic!("{o}: {:?}", other.map(|x| x.1.report.to_text())),
        }
    }
    // No skeleton at all is blocked by the pre-flight.
    assert!(matches!(export_with(&IrScene::default(), "{}"), Err(HostError::ExportBlocked { .. })));
}

#[test]
fn uneven_keys_and_z_up_export() {
    let mut s = ir_scene();
    let mut c = clips(&s).remove(0);
    c.times = vec![0.0, 0.1, 0.5];
    s.animations[0] = typed_clip(0, &c);
    let (text, out) = export(&s);
    assert!(text.contains("Frames: 6\nFrame Time: 0.1\n"), "{text}");
    assert!(has(&out.report, "BVH_ANIMATION_RESAMPLED"));

    let a = import(SAMPLE);
    let (text, out) = export_with(&a.scene, r#"{"up_axis":"z","scale":0.01}"#).unwrap();
    assert!(has(&out.report, "BVH_SPACE_CONVERTED"));
    let back = import_with(&text, r#"{"up_axis":"z"}"#).unwrap();
    for (x, y) in a.scene.skeletons[0].bones.iter().zip(&back.scene.skeletons[0].bones) {
        assert!(close3(x.rest_local.t, y.rest_local.t, 1e-12));
    }
}

// ------------------------------------------------------------------ fixture

/// The committed `assets/fixtures/walk_cycle.bvh` (MIT OR Apache-2.0,
/// generated here, not captured): a 17-joint biped walking one cycle in
/// 24 frames at 24 frames/s.
fn walk_cycle() -> String {
    struct J {
        name: &'static str,
        parent: Option<usize>,
        offset: [f64; 3],
        end: Option<[f64; 3]>,
    }
    let j = |name, parent, offset, end| J { name, parent, offset, end };
    let joints = [
        j("Hips", None, [0.0, 0.0, 0.0], None),
        j("Spine", Some(0), [0.0, 10.0, 0.0], None),
        j("Chest", Some(1), [0.0, 15.0, 0.0], None),
        j("Neck", Some(2), [0.0, 15.0, 0.0], None),
        j("Head", Some(3), [0.0, 8.0, 0.0], Some([0.0, 15.0, 0.0])),
        j("LeftShoulder", Some(2), [5.0, 12.0, 0.0], None),
        j("LeftArm", Some(5), [12.0, 0.0, 0.0], None),
        j("LeftForeArm", Some(6), [25.0, 0.0, 0.0], Some([22.0, 0.0, 0.0])),
        j("RightShoulder", Some(2), [-5.0, 12.0, 0.0], None),
        j("RightArm", Some(8), [-12.0, 0.0, 0.0], None),
        j("RightForeArm", Some(9), [-25.0, 0.0, 0.0], Some([-22.0, 0.0, 0.0])),
        j("LeftUpLeg", Some(0), [9.0, -6.0, 0.0], None),
        j("LeftLeg", Some(11), [0.0, -42.0, 0.0], None),
        j("LeftFoot", Some(12), [0.0, -40.0, 0.0], Some([0.0, -6.0, 14.0])),
        j("RightUpLeg", Some(0), [-9.0, -6.0, 0.0], None),
        j("RightLeg", Some(14), [0.0, -42.0, 0.0], None),
        j("RightFoot", Some(15), [0.0, -40.0, 0.0], Some([0.0, -6.0, 14.0])),
    ];
    let f4 = |x: f64| {
        let s = format!("{x:.4}");
        if s == "-0.0000" { "0.0000".to_string() } else { s }
    };
    let mut s = String::from("HIERARCHY\n");
    // Depth-first; children are listed after their parent in `joints`.
    fn emit(s: &mut String, joints: &[J], i: usize, d: usize, f4: &dyn Fn(f64) -> String) {
        let t = "\t".repeat(d);
        let jt = &joints[i];
        s.push_str(&format!("{t}{} {}\n{t}{{\n", if d == 0 { "ROOT" } else { "JOINT" }, jt.name));
        s.push_str(&format!("{t}\tOFFSET {} {} {}\n", f4(jt.offset[0]), f4(jt.offset[1]), f4(jt.offset[2])));
        if d == 0 {
            s.push_str(&format!("{t}\tCHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation\n"));
        } else {
            s.push_str(&format!("{t}\tCHANNELS 3 Zrotation Xrotation Yrotation\n"));
        }
        for c in (0..joints.len()).filter(|&c| joints[c].parent == Some(i)) {
            emit(s, joints, c, d + 1, f4);
        }
        if let Some(e) = jt.end {
            s.push_str(&format!("{t}\tEnd Site\n{t}\t{{\n{t}\t\tOFFSET {} {} {}\n{t}\t}}\n", f4(e[0]), f4(e[1]), f4(e[2])));
        }
        s.push_str(&format!("{t}}}\n"));
    }
    emit(&mut s, &joints, 0, 0, &f4);
    let frames = 24;
    s.push_str(&format!("MOTION\nFrames: {frames}\nFrame Time: 0.0416667\n"));
    let order = [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    for f in 0..frames {
        let ph = std::f64::consts::TAU * f as f64 / frames as f64;
        let (sn, cs) = ph.sin_cos();
        let mut v: Vec<f64> = vec![0.0, 92.0 + 2.0 * (2.0 * ph).cos(), 120.0 * f as f64 / frames as f64, 2.0 * sn, 3.0, 6.0 * sn];
        for &i in &order[1..] {
            let (z, x, y) = match joints[i].name {
                "Spine" => (-sn, -2.0, -3.0 * sn),
                "Chest" => (-sn, -1.0, -3.0 * sn),
                "Head" => (0.5 * sn, 4.0, 2.0 * sn),
                "LeftArm" => (-70.0, -20.0 * sn, 0.0),
                "RightArm" => (70.0, 20.0 * sn, 0.0),
                "LeftForeArm" => (0.0, 0.0, -15.0 - 10.0 * (sn.max(0.0))),
                "RightForeArm" => (0.0, 0.0, 15.0 + 10.0 * ((-sn).max(0.0))),
                "LeftUpLeg" => (0.0, 25.0 * sn, 0.0),
                "RightUpLeg" => (0.0, -25.0 * sn, 0.0),
                // Positive X bends the knee: the shin swings back (-Z) while
                // the character walks and faces +Z (toes, root travel).
                "LeftLeg" => (0.0, 30.0 * (0.5 - 0.5 * (ph - 1.0).cos()), 0.0),
                "RightLeg" => (0.0, 30.0 * (0.5 + 0.5 * (ph - 1.0).cos()), 0.0),
                "LeftFoot" => (0.0, 10.0 * cs, 0.0),
                "RightFoot" => (0.0, -10.0 * cs, 0.0),
                _ => (0.0, 0.0, 0.0),
            };
            v.extend([z, x, y]);
        }
        let line: Vec<String> = v.into_iter().map(f4).collect();
        s.push_str(&line.join(" "));
        s.push('\n');
    }
    s
}

#[test]
fn walk_cycle_fixture_is_current_and_round_trips() {
    let path = fixtures().join("walk_cycle.bvh");
    let want = walk_cycle();
    if std::env::var_os("BW_BLESS").is_some() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(have, want, "walk_cycle.bvh is stale: run with BW_BLESS=1");

    let a = reg().import(&path, OpOptions::default()).unwrap();
    let sk = &a.scene.skeletons[0];
    assert_eq!((sk.bones.len(), sk.root_count), (17, 1));
    let c = &clips(&a.scene)[0];
    assert_eq!(c.times.len(), 24);
    assert_eq!(c.tracks.len(), 17);
    assert!(!a.report.has_errors());

    let (text, out) = export(&a.scene);
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
    // Same layout as the source: nothing to normalise or rename.
    assert!(!has(&out.report, "BVH_CHANNELS_NORMALIZED") && !has(&out.report, "BVH_NAMES_SANITIZED"), "{}", out.report.to_text());
    let b = import(&text);
    let wa = world_heads(sk, c);
    let wb = world_heads(&b.scene.skeletons[0], &clips(&b.scene)[0]);
    for (x, y) in wa.iter().zip(&wb) {
        for (p, q) in x.iter().zip(y) {
            assert!(close3(*p, *q, 2e-6));
        }
    }
    // The fixture's own numbers come back exactly (4-decimal source values).
    let src = parse::parse(&have).unwrap();
    let back = parse::parse(&text).unwrap();
    assert_eq!(src.joints.len(), back.joints.len());
    for (x, y) in src.joints.iter().zip(&back.joints) {
        assert_eq!((x.name.as_str(), x.parent, x.offset, x.end_site), (y.name.as_str(), y.parent, y.offset, y.end_site));
    }
    let (ms, mb) = (src.motion.unwrap(), back.motion.unwrap());
    assert_eq!(ms.frames, mb.frames);
    for (x, y) in ms.values.iter().zip(&mb.values) {
        assert!((x - y).abs() < 2e-6, "{x} vs {y}");
    }
}

// ------------------------------------------------------------------ typed clips (plugin ABI v2)

/// A one-joint file whose Xrotation passes 180 degrees: the raw quaternion
/// signs flip, the imported keys must stay continuous.
#[test]
fn import_quaternions_are_continuous_and_positions_follow_the_space_options() {
    let t = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 4 Xposition Yposition Zposition Xrotation\nEnd Site\n{\nOFFSET 0 1 0\n}\n}\nMOTION\nFrames: 4\nFrame Time: 0.25\n10 20 30 0\n10 20 30 150\n10 20 30 300\n10 20 30 450\n";
    let out = import(t);
    let ch = &out.scene.animations[0].channels;
    let rot = ch.iter().find(|c| c.path == AnimPath::Rotation).unwrap();
    assert_eq!(rot.times, [0.0, 0.25, 0.5, 0.75]);
    for k in 1..4 {
        let dot: f32 = (0..4).map(|i| rot.values[(k - 1) * 4 + i] * rot.values[k * 4 + i]).sum();
        assert!(dot > 0.0, "keys {} and {k} flip sign", k - 1);
    }
    // Same space as the rest pose: scale 0.01, then Z-up -> Y-up (x, z, -y).
    let out = import_with(t, r#"{"up_axis":"z"}"#).unwrap();
    let tr = out.scene.animations[0].channels.iter().find(|c| c.path == AnimPath::Translation).unwrap();
    assert!(close3([tr.values[0] as f64, tr.values[1] as f64, tr.values[2] as f64], [0.1, 0.3, -0.2], 1e-6), "{:?}", &tr.values[..3]);
    // The rotation about the file's X axis is a rotation about IR X (x is unchanged by the conversion).
    let rot = out.scene.animations[0].channels.iter().find(|c| c.path == AnimPath::Rotation).unwrap();
    let q = [rot.values[4] as f64, rot.values[5] as f64, rot.values[6] as f64, rot.values[7] as f64];
    assert!(qdist(q, rot::axis_quat(0, 150.0)) < 1e-6 || qdist(q, rot::axis_quat(0, -210.0)) < 1e-6, "{q:?}");
    // Targets are the skeleton handle and bone index.
    assert!(out.scene.animations[0].channels.iter().all(|c| c.target == AnimTarget::Bone { skeleton: out.scene.skeletons[0].id, bone_id: 0 }));
}

#[test]
fn import_clip_name_uses_the_file_stem() {
    let t = Tmp::new("stem");
    let p = t.write("My Walk.bvh", SAMPLE);
    let out = reg().import(&p, OpOptions::default()).unwrap();
    assert_eq!(out.scene.animations[0].name, "My Walk");
}

/// Import -> export -> import gives the same clip, and a second export is
/// byte-identical to the first (the f32 key noise is absorbed).
#[test]
fn clip_round_trip_is_stable_and_exports_are_byte_identical() {
    for text in [SAMPLE.to_string(), walk_cycle()] {
        let a = import(&text);
        let (t1, _) = export(&a.scene);
        let b = import(&t1);
        let (t2, _) = export(&b.scene);
        assert_eq!(t1, t2);
        let (ca, cb) = (&a.scene.animations[0], &b.scene.animations[0]);
        assert_eq!(ca.name, cb.name);
        assert_eq!(ca.channels[0].times, cb.channels[0].times);
    }
    let a = import(SAMPLE);
    let (t1, _) = export(&a.scene);
    let b = import(&t1);
    let (ca, cb) = (&clips(&a.scene)[0], &clips(&b.scene)[0]);
    assert_eq!(ca.times, cb.times);
    for tb in &cb.tracks {
        let ta = ca.tracks.iter().find(|t| t.bone_id == tb.bone_id);
        for f in 0..ca.times.len() {
            let ra = ta.and_then(|t| t.rotation.as_ref()).map_or(bw_math::QUAT_IDENTITY, |v| v[f]);
            assert!(qdist(ra, tb.rotation.as_ref().unwrap()[f]) < 1e-5, "bone {} frame {f}", tb.bone_id);
        }
    }
    // A scene that is not from BVH (rest rotations, translation keys) is stable too.
    let (t1, _) = export(&ir_scene());
    let (t2, _) = export(&import(&t1).scene);
    assert_eq!(t1, t2);
    let (t3, _) = export(&import(&t2).scene);
    assert_eq!(t2, t3);
}

#[test]
fn legacy_extension_scenes_still_export_the_same_file() {
    let (typed, a) = export(&ir_scene());
    let legacy_scene = ir_scene_legacy();
    assert!(legacy_scene.animations.is_empty());
    let (legacy, b) = export(&legacy_scene);
    assert_eq!(typed, legacy);
    assert_eq!(a.report, b.report);
    // A scene with both uses the typed clip and reports the legacy one.
    let mut both = ir_scene();
    both.extensions.data.insert(ANIMATION_KEY.into(), ir_scene_legacy().extensions.data[ANIMATION_KEY].clone());
    let (text, out) = export(&both);
    assert_eq!(text, typed);
    assert_eq!(entry(&out.report, "BVH_ANIMATION_DROPPED").category, Category::Dropped);
}

fn morph_scene() -> IrScene {
    let mut s = ir_scene();
    s.meshes.push(bw_ir::IrMesh {
        id: 0,
        name: "m".into(),
        positions: vec![[0.0; 3]; 3],
        indices: vec![0, 1, 2],
        blend_shapes: vec![bw_ir::IrBlendShape { name: "b".into(), position_deltas: vec![[0.0; 3]; 3], ..Default::default() }],
        ..Default::default()
    });
    s
}

#[test]
fn export_reports_every_animation_loss() {
    let mut s = morph_scene();
    let bone_ch = |bone_id, path, interpolation, values: Vec<f32>| IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id },
        path,
        interpolation,
        times: vec![0.0, 1.0],
        values,
    };
    // Clip 0 targets the skeleton: a scale channel, a STEP translation, a morph channel and another skeleton's bone.
    let clip0 = IrAnimationClip {
        name: "main".into(),
        channels: vec![
            bone_ch(10, AnimPath::Scale, Interpolation::Linear, vec![1.0, 1.0, 1.0, 2.0, 2.0, 2.0]),
            bone_ch(11, AnimPath::Translation, Interpolation::Step, vec![0.0, 0.5, 0.0, 0.0, 0.9, 0.0]),
            IrAnimChannel { target: AnimTarget::Morph { mesh: 0 }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![0.0, 1.0] },
            IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 1, bone_id: 0 },
                path: AnimPath::Rotation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 1.0],
                values: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            },
        ],
    };
    let extra = IrAnimationClip {
        name: "extra take".into(),
        channels: vec![bone_ch(10, AnimPath::Translation, Interpolation::Linear, vec![0.0; 6])],
    };
    s.animations = vec![clip0, extra];
    let (text, out) = export(&s);
    let r = &out.report;
    assert_eq!(entry(r, "BVH_SCALE_KEYS_DROPPED").category, Category::Dropped);
    assert_eq!(entry(r, "BVH_INTERPOLATION_APPROXIMATED").category, Category::Approximated);
    let dropped: Vec<&bw_core::ReportEntry> = r.entries.iter().filter(|e| e.code == "BVH_ANIMATION_DROPPED").collect();
    assert!(dropped.iter().all(|e| e.category == Category::Dropped));
    assert!(dropped.iter().any(|e| e.message.contains("'extra take'")), "{}", r.to_text());
    assert!(dropped.iter().any(|e| e.message.contains("2 channel(s) of clip 'main'")), "{}", r.to_text());
    // Keys at 0 and 1 s: uniform, two frames at 1 s.
    assert!(text.contains("Frames: 2\nFrame Time: 1.0\n"), "{text}");
    // -1 writes the rest pose and reports both clips as dropped.
    let (text, out) = export_with(&s, r#"{"clip":-1}"#).unwrap();
    assert!(text.contains("Frames: 1\n"));
    let e = out.report.entries.iter().find(|e| e.code == "BVH_ANIMATION_DROPPED" && e.message.contains("2 animation clip(s)")).unwrap();
    assert!(e.message.contains("'main'") && e.message.contains("'extra take'"));
    // A clip index past the clips that target the skeleton is an option error.
    s.animations.truncate(1);
    assert!(matches!(export_with(&s, r#"{"clip":1}"#), Err(HostError::Plugin { code: RIG_ERR_INVALID, .. })));
}

#[test]
fn clips_with_other_targets_only_are_dropped_not_written() {
    let mut s = morph_scene();
    s.animations = vec![IrAnimationClip {
        name: "weights".into(),
        channels: vec![IrAnimChannel { target: AnimTarget::Morph { mesh: 0 }, path: AnimPath::Weights, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![0.0, 1.0] }],
    }];
    let (text, out) = export(&s);
    assert!(text.contains("Frames: 1\n") && has(&out.report, "BVH_REST_FRAME_ONLY"));
    assert!(entry(&out.report, "BVH_ANIMATION_DROPPED").message.contains("'weights'"));
}

#[test]
fn channels_with_different_key_sets_share_a_uniform_timeline() {
    let mut s = ir_scene();
    let q = quat_from_axis_angle([0.0, 1.0, 0.0], 0.4);
    let ch = |bone_id, path, times: Vec<f32>, values: Vec<f32>| IrAnimChannel {
        target: AnimTarget::Bone { skeleton: 0, bone_id },
        path,
        interpolation: Interpolation::Linear,
        times,
        values,
    };
    let q32 = q.map(|x| x as f32);
    s.animations = vec![IrAnimationClip {
        name: "mix".into(),
        channels: vec![
            ch(10, AnimPath::Translation, vec![0.0, 0.2, 0.4], vec![0.0, 1.0, 0.0, 0.2, 1.0, 0.0, 0.4, 1.0, 0.0]),
            ch(11, AnimPath::Rotation, vec![0.0, 0.1, 0.2, 0.3, 0.4], [[0.0, 0.0, 0.0, 1.0], q32, q32, q32, q32].concat()),
        ],
    }];
    let (text, out) = export(&s);
    // The union of the key times is a uniform 0.1 s grid: nothing is approximated.
    assert!(text.contains("Frames: 5\nFrame Time: 0.1\n"), "{text}");
    assert!(!has(&out.report, "BVH_ANIMATION_RESAMPLED"), "{}", out.report.to_text());
}

#[test]
fn z_up_motion_round_trips_through_the_typed_clip() {
    let a = import_with(SAMPLE, r#"{"scale":0.01,"up_axis":"z"}"#).unwrap();
    let (text, _) = export_with(&a.scene, r#"{"up_axis":"z"}"#).unwrap();
    let b = import_with(&text, r#"{"up_axis":"z"}"#).unwrap();
    let (ca, cb) = (&clips(&a.scene)[0], &clips(&b.scene)[0]);
    assert_eq!(ca.times, cb.times);
    for (i, bone) in a.scene.skeletons[0].bones.iter().enumerate() {
        for f in 0..ca.times.len() {
            let ta = ca.tracks.iter().find(|t| t.bone_id == i as u32);
            let tb = cb.tracks.iter().find(|t| t.bone_id == i as u32).unwrap();
            let ra = ta.and_then(|t| t.rotation.as_ref()).map_or(bw_math::QUAT_IDENTITY, |v| v[f]);
            assert!(qdist(ra, tb.rotation.as_ref().unwrap()[f]) < 1e-5, "{} frame {f}", bone.name);
            let ga = ta.and_then(|t| t.translation.as_ref()).map_or(bone.rest_local.t, |v| v[f]);
            let gb = tb.translation.as_ref().map_or(b.scene.skeletons[0].bones[i].rest_local.t, |v| v[f]);
            assert!(close3(ga, gb, 2e-6), "{} frame {f}: {ga:?} vs {gb:?}", bone.name);
        }
    }
}

#[test]
fn zero_frame_time_with_one_frame_still_imports_a_clip() {
    let t = "HIERARCHY\nROOT a\n{\nOFFSET 0 0 0\nCHANNELS 1 Xrotation\nEnd Site\n{\nOFFSET 0 1 0\n}\n}\nMOTION\nFrames: 1\nFrame Time: 0\n5\n";
    let out = import(t);
    assert_eq!(out.scene.animations[0].channels[0].times, [0.0]);
    assert!(has(&out.report, "BVH_MOTION_AS_CLIP"));
}