//! NLA sampling and baking (roadmap feature 16): clips layered on tracks.
//!
//! * [`sample_nla`] evaluates the scene's NLA tracks at a time into a
//!   [`ClipSample`]: every strip active at `t` contributes its clip's value
//!   through its blend mode and fade envelope, tracks in list order.
//! * [`nla_end`] is the latest time any track's strips reach (the preview
//!   clock's length).
//! * [`bake_nla`] samples the tracks at a fixed rate and bakes the layered
//!   result into one absolute-key clip, like [`crate::clip::bake_motion`].

use crate::clip::{ClipSample, sample_clip, write_path};
use crate::{Pose, ScenePose};
use bw_ir::{AnimPath, AnimTarget, IrScene, NlaBlend};
use bw_math::{QUAT_IDENTITY, Quat, Trs, quat_angle, quat_conj, quat_mul, quat_normalize, quat_slerp};

/// The fade weight of a strip at `since_start` / `until_end` seconds from
/// its edges (0 = no fade, 1 = full).
fn fade_weight(strip: &bw_ir::IrNlaStrip, since_start: f32, until_end: f32) -> f64 {
    let mut w = 1.0f64;
    if strip.fade_in > 0.0 {
        w = w.min((f64::from(since_start) / f64::from(strip.fade_in)).clamp(0.0, 1.0));
    }
    if strip.fade_out > 0.0 {
        w = w.min((f64::from(until_end) / f64::from(strip.fade_out)).clamp(0.0, 1.0));
    }
    w.max(0.0)
}

/// Combine one accumulated transform with a strip's value.
fn combine_trs(cur: Trs, new: Trs, rest: Trs, w: f64, blend: NlaBlend) -> Trs {
    let v3 = |a: [f64; 3], b: [f64; 3], r: [f64; 3]| -> [f64; 3] {
        [
            match blend {
                NlaBlend::Replace => a[0] + (b[0] - a[0]) * w,
                NlaBlend::Add => a[0] + w * (b[0] - r[0]),
                NlaBlend::Multiply => a[0] * b[0],
                NlaBlend::Max => a[0].max(b[0]),
            },
            match blend {
                NlaBlend::Replace => a[1] + (b[1] - a[1]) * w,
                NlaBlend::Add => a[1] + w * (b[1] - r[1]),
                NlaBlend::Multiply => a[1] * b[1],
                NlaBlend::Max => a[1].max(b[1]),
            },
            match blend {
                NlaBlend::Replace => a[2] + (b[2] - a[2]) * w,
                NlaBlend::Add => a[2] + w * (b[2] - r[2]),
                NlaBlend::Multiply => a[2] * b[2],
                NlaBlend::Max => a[2].max(b[2]),
            },
        ]
    };
    let r = match blend {
        NlaBlend::Replace => quat_slerp(cur.r, new.r, w),
        NlaBlend::Add => {
            // The strip's deviation from rest, weighted, applied on top.
            let delta = quat_mul(new.r, quat_conj(rest.r));
            quat_normalize(quat_mul(cur.r, quat_slerp(QUAT_IDENTITY, delta, w))).unwrap_or(cur.r)
        }
        NlaBlend::Multiply => quat_normalize(quat_mul(cur.r, new.r)).unwrap_or(cur.r),
        NlaBlend::Max => {
            let dev = |q: Quat| quat_angle(quat_mul(quat_conj(rest.r), q));
            if dev(new.r) > dev(cur.r) { new.r } else { cur.r }
        }
    };
    Trs { t: v3(cur.t, new.t, rest.t), r, s: v3(cur.s, new.s, rest.s) }
}

/// Combine morph weights: `cur` is the accumulated value (`None` = the
/// mesh's default, treated as zeros).
fn combine_weights(cur: Option<&Vec<f32>>, new: &[f32], w: f64, blend: NlaBlend) -> Vec<f32> {
    let base: Vec<f32> = cur.cloned().unwrap_or_else(|| vec![0.0; new.len()]);
    base.iter()
        .zip(new)
        .map(|(a, b)| match blend {
            NlaBlend::Replace => a + (b - a) * w as f32,
            NlaBlend::Add => a + w as f32 * b,
            NlaBlend::Multiply => a * *b,
            NlaBlend::Max => a.max(*b),
        })
        .collect()
}

/// Evaluate the scene's NLA tracks at `t` seconds. Strips outside their
/// [start, start + duration * scale] window contribute nothing; a strip
/// whose clip is missing is skipped and counted.
pub fn sample_nla(scene: &IrScene, t: f32) -> ClipSample {
    let mut out = ClipSample {
        pose: ScenePose::rest(scene),
        nodes: scene.nodes.iter().map(|n| n.local).collect(),
        morph_weights: vec![None; scene.meshes.len()],
        skipped: 0,
    };
    let t = if t.is_finite() { t } else { 0.0 };
    for track in &scene.rig.nla_tracks {
        for strip in &track.strips {
            let Some(clip) = scene.animations.iter().find(|c| c.name == strip.clip) else {
                out.skipped += 1;
                continue;
            };
            let scale = if strip.scale.is_finite() && strip.scale > 0.0 { strip.scale } else { 1.0 };
            let end = strip.start + clip.end_time() * scale;
            if !(t >= strip.start && t <= end) {
                continue;
            }
            let w = fade_weight(strip, t - strip.start, end - t);
            let local_t = (t - strip.start) / scale;
            for ch in &clip.channels {
                if ch.problem().is_some() {
                    out.skipped += 1;
                    continue;
                }
                let v = ch.sample(local_t);
                let ok = match ch.target {
                    AnimTarget::Bone { skeleton, bone_id } => scene
                        .skeletons
                        .iter()
                        .position(|s| s.id == skeleton)
                        .and_then(|s| Some((s, scene.skeletons[s].index_of(bone_id)?)))
                        .and_then(|(s, b)| out.pose.skeletons.get_mut(s)?.locals.get_mut(b).map(|l| {
                            let cur = *l;
                            let rest = scene.skeletons[s].bones[b].rest_local;
                            let mut new = rest;
                            if !write_path(&mut new, ch.path, &v) {
                                return false;
                            }
                            *l = combine_trs(cur, new, rest, w, strip.blend);
                            true
                        }))
                        .unwrap_or(false),
                    AnimTarget::Node { node } => match scene.nodes.iter().position(|n| n.id == node) {
                        Some(i) => {
                            let cur = out.nodes[i];
                            let rest = scene.nodes[i].local;
                            let mut new = rest;
                            if !write_path(&mut new, ch.path, &v) {
                                false
                            } else {
                                out.nodes[i] = combine_trs(cur, new, rest, w, strip.blend);
                                true
                            }
                        }
                        None => false,
                    },
                    AnimTarget::Morph { mesh } => match scene.meshes.iter().position(|m| m.id == mesh) {
                        Some(i) if ch.path == AnimPath::Weights && v.len() == scene.meshes[i].blend_shapes.len() => {
                            let cur = out.morph_weights[i].clone();
                            out.morph_weights[i] = Some(combine_weights(cur.as_ref(), &v, w, strip.blend));
                            true
                        }
                        _ => false,
                    },
                };
                if !ok {
                    out.skipped += 1;
                }
            }
        }
    }
    out
}

/// The latest time any track's strips reach (0 without tracks): the NLA
/// preview clock's length.
pub fn nla_end(scene: &IrScene) -> f64 {
    scene
        .rig
        .nla_tracks
        .iter()
        .flat_map(|t| &t.strips)
        .filter_map(|s| {
            let clip = scene.animations.iter().find(|c| c.name == s.clip)?;
            let scale = if s.scale.is_finite() && s.scale > 0.0 { s.scale } else { 1.0 };
            Some(f64::from(s.start + clip.end_time() * scale))
        })
        .fold(0.0, f64::max)
}

/// Bake the NLA tracks into one clip: the layered result sampled at `fps`
/// over `[0, nla_end]`, as absolute local bone keys (like
/// [`crate::clip::bake_motion`]). Returns the clip and its key count.
pub fn bake_nla(scene: &IrScene, name: &str, fps: f64) -> Result<(bw_ir::IrAnimationClip, usize), String> {
    if !(fps.is_finite() && (1.0..=240.0).contains(&fps)) {
        return Err(format!("fps {fps} is outside 1..=240"));
    }
    let end = nla_end(scene);
    if !(end.is_finite() && end > 0.0) {
        return Err("the NLA tracks have nothing to bake".into());
    }
    let frames = (end * fps).round().max(1.0) as usize;
    if frames + 1 > crate::clip::MAX_BAKE_KEYS {
        return Err(format!("{} keys per channel exceed the limit; lower fps", frames + 1));
    }
    let times: Vec<f32> = (0..=frames).map(|k| (end * k as f64 / frames as f64) as f32).collect();
    let samples: Vec<ClipSample> = times.iter().map(|&t| sample_nla(scene, t)).collect();
    let clip = keyed_clip(scene, name, &times, &samples, "the NLA tracks produced no movement on this rig")?;
    Ok((clip, times.len()))
}

/// Blend two clips into one (roadmap feature 17): both are sampled at `fps`
/// over `[0, max(end_a, end_b)]` and combined with the Replace rule at the
/// constant weight `w` (0 = all of `a`, 1 = all of `b`). Returns the clip
/// and its key count.
pub fn blend_clips(scene: &IrScene, a: &str, b: &str, w: f32, fps: f64) -> Result<(bw_ir::IrAnimationClip, usize), String> {
    if !(fps.is_finite() && (1.0..=240.0).contains(&fps)) {
        return Err(format!("fps {fps} is outside 1..=240"));
    }
    let w = if w.is_finite() { w.clamp(0.0, 1.0) } else { 0.0 };
    let ca = scene.animations.iter().find(|c| c.name == a).ok_or_else(|| format!("no clip named '{a}'"))?;
    let cb = scene.animations.iter().find(|c| c.name == b).ok_or_else(|| format!("no clip named '{b}'"))?;
    let end = f64::from(ca.end_time()).max(f64::from(cb.end_time()));
    if !(end.is_finite() && end > 0.0) {
        return Err("the clips have no keys to blend".into());
    }
    let frames = (end * fps).round().max(1.0) as usize;
    if frames + 1 > crate::clip::MAX_BAKE_KEYS {
        return Err(format!("{} keys per channel exceed the limit; lower fps", frames + 1));
    }
    let times: Vec<f32> = (0..=frames).map(|k| (end * k as f64 / frames as f64) as f32).collect();
    let samples: Vec<ClipSample> = times
        .iter()
        .map(|&t| {
            let sa = sample_clip(scene, ca, t);
            let sb = sample_clip(scene, cb, t);
            ClipSample {
                pose: ScenePose {
                    skeletons: sa
                        .pose
                        .skeletons
                        .iter()
                        .zip(&sb.pose.skeletons)
                        .map(|(a, b)| Pose { locals: a.locals.iter().zip(&b.locals).map(|(x, y)| combine_trs(*x, *y, *x, w as f64, NlaBlend::Replace)).collect() })
                        .collect(),
                },
                nodes: sa.nodes.iter().zip(&sb.nodes).map(|(a, b)| combine_trs(*a, *b, *a, w as f64, NlaBlend::Replace)).collect(),
                morph_weights: sa
                    .morph_weights
                    .iter()
                    .zip(&sb.morph_weights)
                    .map(|(a, b)| match (a, b) {
                        (Some(x), Some(y)) => Some(combine_weights(Some(x), y, w as f64, NlaBlend::Replace)),
                        (Some(x), None) => Some(x.clone()),
                        (None, Some(y)) => Some(y.clone()),
                        (None, None) => None,
                    })
                    .collect(),
                skipped: sa.skipped + sb.skipped,
            }
        })
        .collect();
    let name = format!("{a}+{b}");
    let clip = keyed_clip(scene, &name, &times, &samples, "the two clips produced no movement on this rig")?;
    Ok((clip, times.len()))
}

/// Key the sampled frames into one absolute-local clip: only channels that
/// move are keyed (like [`crate::clip::bake_motion`]).
fn keyed_clip(scene: &IrScene, name: &str, times: &[f32], samples: &[ClipSample], empty: &str) -> Result<bw_ir::IrAnimationClip, String> {
    use bw_ir::{Interpolation, IrAnimChannel, IrAnimationClip};
    let mut channels = Vec::new();
    for (si, sk) in scene.skeletons.iter().enumerate() {
        for (bi, bone) in sk.bones.iter().enumerate() {
            let local = |f: &ClipSample| f.pose.skeletons.get(si).and_then(|p| p.locals.get(bi)).copied().unwrap_or(bone.rest_local);
            let target = AnimTarget::Bone { skeleton: sk.id, bone_id: bone.id };
            let rest = bone.rest_local;
            let moved = |get: &dyn Fn(&Trs) -> Vec<f64>, rest_v: Vec<f64>| samples.iter().any(|f| get(&local(f)).iter().zip(&rest_v).any(|(a, b)| (a - b).abs() > 1e-7));
            if moved(&|x: &Trs| x.t.to_vec(), rest.t.to_vec()) {
                let values = samples.iter().flat_map(|f| local(f).t.map(|v| v as f32)).collect();
                channels.push(IrAnimChannel { target, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: times.to_vec(), values });
            }
            let rot_moved = samples.iter().any(|f| {
                let q = local(f).r;
                (1.0 - q.iter().zip(&rest.r).map(|(a, b)| a * b).sum::<f64>().abs()) > 1e-7
            });
            if rot_moved {
                let mut values = Vec::with_capacity(samples.len() * 4);
                let mut prev: Option<[f64; 4]> = None;
                for f in samples {
                    let mut q = local(f).r;
                    if let Some(p) = prev
                        && p.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>() < 0.0
                    {
                        q = q.map(|x| -x);
                    }
                    prev = Some(q);
                    values.extend(q.map(|v| v as f32));
                }
                channels.push(IrAnimChannel { target, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: times.to_vec(), values });
            }
            if moved(&|x: &Trs| x.s.to_vec(), rest.s.to_vec()) {
                let values = samples.iter().flat_map(|f| local(f).s.map(|v| v as f32)).collect();
                channels.push(IrAnimChannel { target, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: times.to_vec(), values });
            }
        }
    }
    if channels.is_empty() {
        return Err(empty.into());
    }
    Ok(IrAnimationClip { name: name.trim().to_string(), channels })
}