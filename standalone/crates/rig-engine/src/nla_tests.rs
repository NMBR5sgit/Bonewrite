//! NLA layers (roadmap feature 16): sampling, fades, windows and the bake.

use crate::clip::slice_clip;
use crate::nla::{bake_nla, blend_clips, nla_end, sample_nla};
use crate::sample_clip;
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrBone, IrNlaStrip, IrNlaTrack, IrScene, IrSkeleton, NlaBlend};
use bw_math::{Quat, Trs, Vec3, quat_from_axis_angle};

fn deg(x: f64) -> f64 {
    x * std::f64::consts::PI / 180.0
}

fn rx(a: f64) -> Quat {
    quat_from_axis_angle([1.0, 0.0, 0.0], a)
}

/// Two bones: a root and a child, both at rest with identity rotations.
fn scene() -> IrScene {
    let at = |t: Vec3| Trs { t, ..Trs::IDENTITY };
    let bones = vec![IrBone::new(0, -1, "root", at([0.0, 1.0, 0.0]), 0.5), IrBone::new(1, 0, "child", at([0.0, -0.5, 0.0]), 0.5)];
    let mut sk = IrSkeleton { id: 0, name: "rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    IrScene { skeletons: vec![sk], ..IrScene::default() }
}

fn rot_clip(name: &str, bone: u32, times: Vec<f32>, angles: Vec<f64>) -> IrAnimationClip {
    let mut values = Vec::new();
    for a in &angles {
        values.extend(rx(*a).map(|x| x as f32));
    }
    IrAnimationClip {
        name: name.into(),
        channels: vec![IrAnimChannel { target: AnimTarget::Bone { skeleton: 0, bone_id: bone }, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times, values }],
    }
}

fn qclose(a: Quat, b: Quat) -> bool {
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>().abs() > 1.0 - 1e-6
}

fn trs_close(a: Trs, b: Trs) -> bool {
    (0..3).all(|i| (a.t[i] - b.t[i]).abs() < 1e-3 && (a.s[i] - b.s[i]).abs() < 1e-3) && qclose(a.r, b.r)
}

fn strip(clip: &str, start: f32, blend: NlaBlend) -> IrNlaStrip {
    IrNlaStrip { clip: clip.into(), start, scale: 1.0, blend, fade_in: 0.0, fade_out: 0.0 }
}

#[test]
fn nla_layers_replace_add_and_fade() {
    let mut sc = scene();
    sc.animations = vec![rot_clip("base", 0, vec![0.0, 1.0], vec![0.0, deg(30.0)]), rot_clip("wave", 1, vec![0.0, 1.0], vec![0.0, deg(-60.0)])];
    sc.rig.nla_tracks = vec![
        IrNlaTrack { name: "body".into(), strips: vec![strip("base", 0.0, NlaBlend::Replace)] },
        IrNlaTrack { name: "arm".into(), strips: vec![strip("wave", 0.5, NlaBlend::Add)] },
    ];
    let s = sample_nla(&sc, 1.0);
    assert_eq!(s.skipped, 0);
    // The base strip is fully applied at t = 1: bone 0 is rotated 30°.
    assert!(qclose(s.pose.skeletons[0].locals[0].r, rx(deg(30.0))));
    // The wave strip started at 0.5 s, so its local time is 0.5 s: Add
    // contributes the -30° deviation on top of the rest pose.
    assert!(qclose(s.pose.skeletons[0].locals[1].r, rx(deg(-30.0))));

    // Fade-in: at t = 0.25 the clip itself is a quarter of the way to 30°
    // (7.5°) and the fade is at half weight, so Replace lands at 3.75°.
    sc.rig.nla_tracks[0].strips[0].fade_in = 0.5;
    let s = sample_nla(&sc, 0.25);
    assert!(qclose(s.pose.skeletons[0].locals[0].r, rx(deg(3.75))));

    // Outside the window the strip contributes nothing.
    sc.rig.nla_tracks[0].strips[0].fade_in = 0.0;
    let s = sample_nla(&sc, 2.0);
    assert!(qclose(s.pose.skeletons[0].locals[0].r, [0.0, 0.0, 0.0, 1.0]));

    // A missing clip is skipped, never guessed.
    sc.rig.nla_tracks[0].strips[0].clip = "nope".into();
    let s = sample_nla(&sc, 0.25);
    assert_eq!(s.skipped, 1);
}

#[test]
fn nla_end_and_bake_round_trip() {
    let mut sc = scene();
    sc.animations = vec![rot_clip("base", 0, vec![0.0, 2.0], vec![0.0, deg(45.0)])];
    assert_eq!(nla_end(&sc), 0.0, "no tracks means no length");
    sc.rig.nla_tracks = vec![IrNlaTrack { name: "body".into(), strips: vec![IrNlaStrip { clip: "base".into(), start: 1.0, scale: 2.0, blend: NlaBlend::Replace, fade_in: 0.0, fade_out: 0.0 }] }];
    // Start 1 s plus 2 s of clip at scale 2 reaches 5 s.
    assert_eq!(nla_end(&sc), 5.0);
    let (clip, keys) = bake_nla(&sc, "baked", 30.0).unwrap();
    assert!(keys > 0);
    assert!(clip.channels.iter().any(|c| matches!(c.target, AnimTarget::Bone { skeleton: 0, bone_id: 0, .. })));
    // The baked clip reproduces the layered sample.
    for t in [0.0, 1.0, 2.5, 4.0, 5.0] {
        let a = sample_nla(&sc, t).pose.skeletons[0].locals[0];
        let b = sample_clip(&sc, &clip, t).pose.skeletons[0].locals[0];
        assert!(trs_close(a, b), "the bake differs from the NLA at t = {t}");
    }
}

#[test]
fn slice_keeps_the_window_and_blend_mixes_two_clips() {
    let mut sc = scene();
    let a = rot_clip("a", 0, vec![0.0, 1.0, 2.0], vec![0.0, deg(30.0), deg(60.0)]);
    let b = rot_clip("b", 0, vec![0.0, 2.0], vec![0.0, deg(-30.0)]);
    sc.animations = vec![a.clone(), b.clone()];
    // Slice [0.5, 1.5]: the inner key stays (shifted), the edges get
    // interpolated keys.
    let s = slice_clip(&a, 0.5, 1.5).unwrap();
    assert_eq!(s.name, "a slice");
    let ch = &s.channels[0];
    assert_eq!(ch.times, vec![0.0, 0.5, 1.0]);
    for (k, angle) in [15.0f64, 30.0, 45.0].into_iter().enumerate() {
        let v = &ch.values[k * 4..k * 4 + 4];
        let q: Quat = [v[0] as f64, v[1] as f64, v[2] as f64, v[3] as f64];
        assert!(qclose(q, rx(deg(angle))), "slice key {k}");
    }
    assert!(slice_clip(&a, 1.0, 1.0).is_err(), "an empty window is refused");
    assert!(slice_clip(&a, -1.0, 1.0).is_err());

    // Blend at w = 0.5: at t = 1 the clips are at +30° and -15°, so the mix
    // is at +7.5°.
    let (mix, keys) = blend_clips(&sc, "a", "b", 0.5, 30.0).unwrap();
    assert!(keys > 0);
    let q = sample_clip(&sc, &mix, 1.0).pose.skeletons[0].locals[0].r;
    assert!(qclose(q, rx(deg(7.5))));
    // The ends reproduce the source clips.
    let (only_a, _) = blend_clips(&sc, "a", "b", 0.0, 30.0).unwrap();
    assert!(qclose(sample_clip(&sc, &only_a, 1.0).pose.skeletons[0].locals[0].r, rx(deg(30.0))));
    let (only_b, _) = blend_clips(&sc, "a", "b", 1.0, 30.0).unwrap();
    assert!(qclose(sample_clip(&sc, &only_b, 1.0).pose.skeletons[0].locals[0].r, rx(deg(-15.0))));
    assert!(blend_clips(&sc, "a", "gone", 0.5, 30.0).is_err());
}