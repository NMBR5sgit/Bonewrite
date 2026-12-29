//! Typed animation clips (IR 1.4, ADR-0049): evaluation and baking.
//!
//! * [`sample_clip`] evaluates an [`IrAnimationClip`] at a time: bone and
//!   node local transforms (absolute, canonical space) and morph weights.
//!   Paths a clip does not animate keep the rest value; channels that fail
//!   [`IrAnimChannel::problem`] or target something missing are skipped and
//!   counted, never guessed.
//! * [`bake_motion`] turns a procedural [`TestMotion`] into a real clip:
//!   the motion is sampled with constraints applied at a fixed frame rate
//!   over a whole number of loops, the last key landing exactly on the loop
//!   end so playback loops seamlessly. Only bones and paths that move are
//!   keyed. The output is deterministic.

use crate::motion::{MotionPlan, MotionSettings, TestMotion};
use crate::{ScenePose, apply_constraints};
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrScene};
use bw_math::Trs;

/// Result of [`sample_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClipSample {
    /// Bone local transforms, per skeleton.
    pub pose: ScenePose,
    /// Local transform per scene node (`IrScene::nodes` order).
    pub nodes: Vec<Trs>,
    /// Morph weights per mesh (`IrScene::meshes` order); `None` = the
    /// mesh's default weights (not animated).
    pub morph_weights: Vec<Option<Vec<f32>>>,
    /// Channels skipped as inconsistent or aimed at a missing target.
    pub skipped: usize,
}

pub(crate) fn write_path(local: &mut Trs, path: AnimPath, v: &[f32]) -> bool {
    let f = |i: usize| v.get(i).map(|x| *x as f64);
    match path {
        AnimPath::Translation | AnimPath::Scale => {
            let (Some(x), Some(y), Some(z)) = (f(0), f(1), f(2)) else { return false };
            if path == AnimPath::Translation {
                local.t = [x, y, z];
            } else {
                local.s = [x, y, z];
            }
            true
        }
        AnimPath::Rotation => {
            let (Some(x), Some(y), Some(z), Some(w)) = (f(0), f(1), f(2), f(3)) else { return false };
            match bw_math::quat_normalize([x, y, z, w]) {
                Some(q) => {
                    local.r = q;
                    true
                }
                None => false,
            }
        }
        AnimPath::Weights => false,
    }
}

/// Evaluate `clip` at `t` seconds (clamped to each channel's key range).
pub fn sample_clip(scene: &IrScene, clip: &IrAnimationClip, t: f32) -> ClipSample {
    let mut out = ClipSample {
        pose: ScenePose::rest(scene),
        nodes: scene.nodes.iter().map(|n| n.local).collect(),
        morph_weights: vec![None; scene.meshes.len()],
        skipped: 0,
    };
    let t = if t.is_finite() { t } else { 0.0 };
    for ch in &clip.channels {
        if ch.problem().is_some() {
            out.skipped += 1;
            continue;
        }
        let v = ch.sample(t);
        let ok = match ch.target {
            AnimTarget::Bone { skeleton, bone_id } => scene
                .skeletons
                .iter()
                .position(|s| s.id == skeleton)
                .and_then(|s| Some((s, scene.skeletons[s].index_of(bone_id)?)))
                .and_then(|(s, b)| out.pose.skeletons.get_mut(s)?.locals.get_mut(b))
                .is_some_and(|local| write_path(local, ch.path, &v)),
            AnimTarget::Node { node } => {
                scene.nodes.iter().position(|n| n.id == node).and_then(|i| out.nodes.get_mut(i)).is_some_and(|local| write_path(local, ch.path, &v))
            }
            AnimTarget::Morph { mesh } => match scene.meshes.iter().position(|m| m.id == mesh) {
                Some(i) if ch.path == AnimPath::Weights && v.len() == scene.meshes[i].blend_shapes.len() => {
                    out.morph_weights[i] = Some(v);
                    true
                }
                _ => false,
            },
        };
        if !ok {
            out.skipped += 1;
        }
    }
    out
}

/// Settings for [`bake_motion`].
#[derive(Debug, Clone, PartialEq)]
pub struct BakeSettings {
    /// Keys per second (1..=240).
    pub fps: f64,
    /// Whole loops to bake (1..=100).
    pub loops: u32,
    /// Clip name; empty = the motion's name.
    pub name: String,
}

impl Default for BakeSettings {
    fn default() -> Self {
        Self { fps: 30.0, loops: 1, name: String::new() }
    }
}

/// Result of [`bake_motion`].
#[derive(Debug, Clone, PartialEq)]
pub struct BakedMotion {
    pub clip: IrAnimationClip,
    /// Keys per channel (frames + 1: the last key closes the loop).
    pub keys: usize,
    /// Seconds covered by the clip.
    pub duration: f64,
    /// Motion plan and bake notes, for the user.
    pub notes: Vec<String>,
}

/// Most keys a bake may produce per channel.
pub const MAX_BAKE_KEYS: usize = 100_000;
/// A path counts as animated when any key moves further than this from rest.
const MOVE_EPS: f64 = 1e-7;

/// Bake `motion` on `scene` into a clip of absolute local bone keys.
pub fn bake_motion(scene: &IrScene, motion: TestMotion, settings: &MotionSettings, bake: &BakeSettings) -> Result<BakedMotion, String> {
    if !(bake.fps.is_finite() && (1.0..=240.0).contains(&bake.fps)) {
        return Err(format!("fps {} is outside 1..=240", bake.fps));
    }
    if !(1..=100).contains(&bake.loops) {
        return Err(format!("loops {} is outside 1..=100", bake.loops));
    }
    let plan = MotionPlan::new(scene, motion, settings);
    if !plan.applicable() || motion == TestMotion::RestCheck {
        return Err(format!("{} does not apply to this rig: it needs {}", motion.name(), motion.requirement()));
    }
    let period = plan.loop_period();
    if !(period.is_finite() && period > 0.0) {
        return Err(format!("{} has no finite loop (speed is 0?)", motion.name()));
    }
    let duration = period * bake.loops as f64;
    let frames = (duration * bake.fps).round().max(1.0) as usize;
    if frames + 1 > MAX_BAKE_KEYS {
        return Err(format!("{} keys per channel exceed the limit of {MAX_BAKE_KEYS}; lower fps or loops", frames + 1));
    }
    let times: Vec<f64> = (0..=frames).map(|k| duration * k as f64 / frames as f64).collect();

    // Sample every frame with constraints applied (as the preview does).
    let mut notes = Vec::new();
    let mut frames_pose: Vec<ScenePose> = Vec::with_capacity(times.len());
    for (k, &t) in times.iter().enumerate() {
        let mut s = plan.sample(t);
        if k == 0 {
            notes.extend(s.notes.iter().cloned());
        }
        if s.attributes.is_empty() {
            apply_constraints(scene, &mut s.pose);
        } else {
            let mut sc = scene.clone();
            for a in &mut sc.rig.attributes {
                if let Some(v) = s.attributes.get(&a.name) {
                    a.value = *v;
                }
            }
            apply_constraints(&sc, &mut s.pose);
            if k == 0 {
                notes.push(format!("{} rig attribute(s) driven by the motion are baked into the bone keys", s.attributes.len()));
            }
        }
        frames_pose.push(s.pose);
    }

    let mut channels = Vec::new();
    let times_f32: Vec<f32> = times.iter().map(|t| *t as f32).collect();
    for (si, sk) in scene.skeletons.iter().enumerate() {
        for (bi, bone) in sk.bones.iter().enumerate() {
            let local = |f: &ScenePose| f.skeletons.get(si).and_then(|p| p.locals.get(bi)).copied().unwrap_or(bone.rest_local);
            let target = AnimTarget::Bone { skeleton: sk.id, bone_id: bone.id };
            let rest = bone.rest_local;
            let moved = |get: &dyn Fn(&Trs) -> Vec<f64>, rest_v: Vec<f64>| frames_pose.iter().any(|f| get(&local(f)).iter().zip(&rest_v).any(|(a, b)| (a - b).abs() > MOVE_EPS));
            if moved(&|x: &Trs| x.t.to_vec(), rest.t.to_vec()) {
                let values = frames_pose.iter().flat_map(|f| local(f).t.map(|v| v as f32)).collect();
                channels.push(IrAnimChannel { target, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
            }
            // q and -q are the same rotation: compare by |dot|.
            let rot_moved = frames_pose.iter().any(|f| {
                let q = local(f).r;
                (1.0 - q.iter().zip(&rest.r).map(|(a, b)| a * b).sum::<f64>().abs()) > MOVE_EPS
            });
            if rot_moved {
                let mut values = Vec::with_capacity(frames_pose.len() * 4);
                let mut prev: Option<[f64; 4]> = None;
                for f in &frames_pose {
                    let mut q = local(f).r;
                    if let Some(p) = prev
                        && p.iter().zip(&q).map(|(a, b)| a * b).sum::<f64>() < 0.0
                    {
                        q = q.map(|x| -x);
                    }
                    prev = Some(q);
                    values.extend(q.map(|v| v as f32));
                }
                channels.push(IrAnimChannel { target, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
            }
            if moved(&|x: &Trs| x.s.to_vec(), rest.s.to_vec()) {
                let values = frames_pose.iter().flat_map(|f| local(f).s.map(|v| v as f32)).collect();
                channels.push(IrAnimChannel { target, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
            }
        }
    }
    if channels.is_empty() {
        return Err(format!("{} produced no movement on this rig", motion.name()));
    }
    let name = if bake.name.trim().is_empty() { motion.name().to_string() } else { bake.name.trim().to_string() };
    notes.push(format!("baked {} channel(s), {} key(s) each at {} fps over {duration:.3} s", channels.len(), times.len(), bake.fps));
    Ok(BakedMotion { clip: IrAnimationClip { name, channels }, keys: times.len(), duration, notes })
}

/// Motions tried, in order, when the caller asks for an automatic choice:
/// the first that applies to the rig is baked.
pub const AUTO_MOTIONS: [TestMotion; 6] = [TestMotion::Walk, TestMotion::TailSway, TestMotion::WingFlap, TestMotion::WheelSpin, TestMotion::HingeSweep, TestMotion::Idle];

/// The first of [`AUTO_MOTIONS`] that drives something on `scene`.
pub fn auto_motion(scene: &IrScene) -> Option<TestMotion> {
    AUTO_MOTIONS.into_iter().find(|m| crate::motion::applicable(scene, *m))
}

/// Add `clip` to the scene; a clip with the same name is replaced in
/// place. Returns the replaced clip's index, if any.
pub fn put_clip(scene: &mut IrScene, clip: IrAnimationClip) -> Option<usize> {
    match scene.animations.iter().position(|c| c.name == clip.name) {
        Some(i) => {
            scene.animations[i] = clip;
            Some(i)
        }
        None => {
            scene.animations.push(clip);
            None
        }
    }
}

/// Bake each of `motions` (an empty list = [`auto_motion`]) and add it to
/// the scene with [`put_clip`]. All-or-nothing: on error the scene is
/// unchanged. Returns one note list per baked clip.
pub fn animate_scene(scene: &mut IrScene, motions: &[TestMotion], settings: &MotionSettings, bake: &BakeSettings) -> Result<Vec<BakedMotion>, String> {
    if scene.skeletons.iter().all(|s| s.bones.is_empty()) {
        return Err("the scene has no skeleton to animate; rig it first".into());
    }
    let list: Vec<TestMotion> = if motions.is_empty() {
        vec![auto_motion(scene).ok_or_else(|| format!("none of {} applies to this rig (bone roles decide)", AUTO_MOTIONS.map(TestMotion::id).join(", ")))?]
    } else {
        motions.to_vec()
    };
    if !bake.name.trim().is_empty() && list.len() > 1 {
        return Err("a clip name can only be given for a single motion".into());
    }
    let mut baked = Vec::with_capacity(list.len());
    for m in list {
        baked.push(bake_motion(scene, m, settings, bake)?);
    }
    for b in &mut baked {
        if put_clip(scene, b.clip.clone()).is_some() {
            b.notes.push(format!("replaced the existing clip '{}'", b.clip.name));
        }
    }
    Ok(baked)
}

/// Slice a clip to `[from, to]` seconds (roadmap feature 17): the keys inside
/// the window are kept and shifted so `from` becomes 0; a channel that spans
/// an edge gains an interpolated key there. The result is named
/// `"{clip name} slice"`.
pub fn slice_clip(clip: &IrAnimationClip, from: f32, to: f32) -> Result<IrAnimationClip, String> {
    if !(from.is_finite() && to.is_finite()) || from < 0.0 || to <= from {
        return Err(format!("slice needs 0 <= from < to (got {from}..{to})"));
    }
    let eps = 1e-6;
    let mut channels = Vec::new();
    for ch in &clip.channels {
        let Some(width) = ch.width() else { continue };
        let mut times: Vec<f32> = Vec::new();
        let mut values: Vec<f32> = Vec::new();
        for (k, t) in ch.times.iter().enumerate() {
            if *t >= from - eps && *t <= to + eps {
                times.push((*t - from).clamp(0.0, to - from));
                values.extend_from_slice(&ch.values[k * width..(k + 1) * width]);
            }
        }
        // Interpolated keys where the channel crosses the window edges.
        if let (Some(&first), Some(&last)) = (ch.times.first(), ch.times.last()) {
            if first < from - eps {
                let v = ch.sample(from);
                times.insert(0, 0.0);
                values.splice(0..0, v);
            }
            if last > to + eps {
                let v = ch.sample(to);
                times.push(to - from);
                values.extend_from_slice(&v);
            }
        }
        if times.is_empty() {
            continue;
        }
        channels.push(IrAnimChannel { target: ch.target, path: ch.path, interpolation: ch.interpolation, times, values });
    }
    if channels.is_empty() {
        return Err(format!("clip '{}' has no keys in {from}..{to}", clip.name));
    }
    Ok(IrAnimationClip { name: format!("{} slice", clip.name), channels })
}

/// Retime a clip (roadmap feature 28): scale every key time by `factor`
/// (0.5 halves the duration, 2.0 doubles it). Targets, interpolation, values
/// and the name are kept. `factor` must be finite and positive.
pub fn retime_clip(clip: &IrAnimationClip, factor: f64) -> Result<IrAnimationClip, String> {
    if !(factor.is_finite() && factor > 0.0) {
        return Err(format!("retime needs a finite positive factor (got {factor})"));
    }
    let f = factor as f32;
    let channels = clip
        .channels
        .iter()
        .map(|ch| IrAnimChannel { target: ch.target, path: ch.path, interpolation: ch.interpolation, times: ch.times.iter().map(|t| t * f).collect(), values: ch.values.clone() })
        .collect();
    Ok(IrAnimationClip { name: clip.name.clone(), channels })
}

/// Smooth a clip's channel values (roadmap feature 28): every key's values
/// become the mean of its `window` neighbours on each side (the window
/// shrinks at the ends). Times, targets and the name are kept; `window` 0
/// changes nothing. Channels with no derivable width are kept as they are.
pub fn smooth_clip(clip: &IrAnimationClip, window: usize) -> Result<IrAnimationClip, String> {
    let mut channels = Vec::with_capacity(clip.channels.len());
    for ch in &clip.channels {
        let Some(width) = ch.width() else {
            channels.push(ch.clone());
            continue;
        };
        let groups = ch.interpolation.groups();
        let stride = groups * width;
        let n = ch.times.len();
        let mut values = ch.values.clone();
        if window > 0 && n > 1 {
            let mut out = vec![0.0f32; ch.values.len()];
            for k in 0..n {
                let (lo, hi) = (k.saturating_sub(window), (k + window).min(n - 1));
                let cnt = (hi - lo + 1) as f32;
                for s in 0..stride {
                    let mut sum = 0.0;
                    for j in lo..=hi {
                        sum += ch.values[j * stride + s];
                    }
                    out[k * stride + s] = sum / cnt;
                }
            }
            values = out;
        }
        channels.push(IrAnimChannel { target: ch.target, path: ch.path, interpolation: ch.interpolation, times: ch.times.clone(), values });
    }
    Ok(IrAnimationClip { name: clip.name.clone(), channels })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_ir::{BoneRole, BoneSide, IrBone, IrSkeleton};
    use bw_math::quat_from_axis_angle;

    /// Hips, spine and two two-bone legs reaching the ground.
    fn biped() -> IrScene {
        let t = |x: f64, y: f64| Trs { t: [x, y, 0.0], ..Trs::IDENTITY };
        let down = quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::PI);
        let mut bones = vec![IrBone::new(10, -1, "hips", t(0.0, 1.0), 0.2), IrBone::new(11, 0, "spine", t(0.0, 0.2), 0.3)];
        bones[0].role = BoneRole::Root;
        bones[1].role = BoneRole::Spine;
        for (k, x) in [-0.1, 0.1].into_iter().enumerate() {
            let side = if x < 0.0 { BoneSide::Left } else { BoneSide::Right };
            let mut up = IrBone::new(20 + k as u32 * 2, 0, format!("thigh{k}"), Trs { t: [x, 0.0, 0.0], r: down, s: [1.0; 3] }, 0.5);
            let mut lo = IrBone::new(21 + k as u32 * 2, bones.len() as i32, format!("shin{k}"), t(0.0, 0.5), 0.5);
            up.role = BoneRole::Limb;
            lo.role = BoneRole::Limb;
            up.side = side;
            lo.side = side;
            bones.push(up);
            bones.push(lo);
        }
        let mut sk = IrSkeleton { id: 7, name: "rig".into(), bones, root_count: 0 };
        sk.recount_roots();
        IrScene { skeletons: vec![sk], ..Default::default() }
    }

    #[test]
    fn sample_clip_writes_bones_and_skips_bad_channels() {
        let scene = biped();
        let q = quat_from_axis_angle([1.0, 0.0, 0.0], 0.5).map(|v| v as f32);
        let clip = IrAnimationClip {
            name: "c".into(),
            channels: vec![
                IrAnimChannel {
                    target: AnimTarget::Bone { skeleton: 7, bone_id: 11 },
                    path: AnimPath::Rotation,
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    values: [[0.0, 0.0, 0.0, 1.0], q].concat(),
                },
                IrAnimChannel {
                    target: AnimTarget::Bone { skeleton: 7, bone_id: 10 },
                    path: AnimPath::Translation,
                    interpolation: Interpolation::Step,
                    times: vec![0.0, 1.0],
                    values: vec![0.0, 1.0, 0.0, 0.0, 2.0, 0.0],
                },
                // Missing bone and an inconsistent channel: skipped.
                IrAnimChannel { target: AnimTarget::Bone { skeleton: 7, bone_id: 99 }, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: vec![0.0], values: vec![1.0; 3] },
                IrAnimChannel { target: AnimTarget::Bone { skeleton: 7, bone_id: 10 }, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![1.0; 5] },
            ],
        };
        let s = sample_clip(&scene, &clip, 1.0);
        assert_eq!(s.skipped, 2);
        let spine = s.pose.skeletons[0].locals[1];
        assert!(spine.r.iter().zip(q).all(|(a, b)| (a - b as f64).abs() < 1e-6));
        assert_eq!(spine.t, scene.skeletons[0].bones[1].rest_local.t, "unanimated path keeps rest");
        assert_eq!(s.pose.skeletons[0].locals[0].t, [0.0, 2.0, 0.0]);
        assert_eq!(sample_clip(&scene, &clip, 0.5).pose.skeletons[0].locals[0].t, [0.0, 1.0, 0.0], "step holds");
        assert_eq!(sample_clip(&scene, &clip, f32::NAN), sample_clip(&scene, &clip, 0.0));
    }

    #[test]
    fn baked_walk_loops_matches_the_preview_and_is_deterministic() {
        let scene = biped();
        let ms = MotionSettings::default();
        let b = bake_motion(&scene, TestMotion::Walk, &ms, &BakeSettings::default()).unwrap();
        assert_eq!(b.clip.name, "Walk");
        assert!((b.duration - 1.2).abs() < 1e-9);
        assert_eq!(b.keys, 37, "36 frames at 30 fps + the closing key");
        for c in &b.clip.channels {
            assert!(c.problem().is_none(), "{c:?}");
        }
        let thighs: Vec<_> = b.clip.channels.iter().filter(|c| matches!(c.target, AnimTarget::Bone { bone_id: 20 | 22, .. }) && c.path == AnimPath::Rotation).collect();
        assert_eq!(thighs.len(), 2, "both legs keyed");
        // Seamless loop: first and last keys are the same pose.
        for c in &b.clip.channels {
            let w = c.width().unwrap();
            let (first, last) = (&c.values[..w], &c.values[c.values.len() - w..]);
            assert!(first.iter().zip(last).all(|(a, b)| (a - b).abs() < 1e-5), "{:?} {:?}", c.target, c.path);
        }
        // Keys equal the constrained preview at a key time.
        let t = b.duration * 9.0 / 36.0;
        let (preview, _) = crate::motion::evaluate(&scene, TestMotion::Walk, t, &ms);
        let s = sample_clip(&scene, &b.clip, t as f32);
        for (a, p) in s.pose.skeletons[0].locals.iter().zip(&preview.pose.skeletons[0].locals) {
            assert!(a.r.iter().zip(&p.r).map(|(x, y)| x * y).sum::<f64>().abs() > 1.0 - 1e-6);
        }
        assert_eq!(bake_motion(&scene, TestMotion::Walk, &ms, &BakeSettings::default()).unwrap(), b, "deterministic");
    }

    #[test]
    fn bake_refuses_what_it_cannot_do() {
        let scene = biped();
        let ms = MotionSettings::default();
        assert!(bake_motion(&scene, TestMotion::JawTest, &ms, &BakeSettings::default()).unwrap_err().contains("Jaw"));
        assert!(bake_motion(&scene, TestMotion::RestCheck, &ms, &BakeSettings::default()).is_err());
        assert!(bake_motion(&scene, TestMotion::Walk, &ms, &BakeSettings { fps: 0.0, ..Default::default() }).is_err());
        assert!(bake_motion(&scene, TestMotion::Walk, &ms, &BakeSettings { loops: 0, ..Default::default() }).is_err());
        let frozen = MotionSettings { speed: 0.0, ..Default::default() };
        assert!(bake_motion(&scene, TestMotion::Walk, &frozen, &BakeSettings::default()).unwrap_err().contains("loop"));
        let named = bake_motion(&scene, TestMotion::Walk, &ms, &BakeSettings { name: " stroll ".into(), loops: 2, fps: 10.0 }).unwrap();
        assert_eq!((named.clip.name.as_str(), named.keys), ("stroll", 25));
    }

    #[test]
    fn animate_scene_picks_replaces_and_is_all_or_nothing() {
        let mut scene = biped();
        let ms = MotionSettings::default();
        let b = animate_scene(&mut scene, &[], &ms, &BakeSettings::default()).unwrap();
        assert_eq!((b.len(), scene.animations.len(), scene.animations[0].name.as_str()), (1, 1, "Walk"), "auto picks walk for legs");
        let again = animate_scene(&mut scene, &[TestMotion::Walk, TestMotion::Idle], &ms, &BakeSettings::default()).unwrap();
        assert_eq!(scene.animations.len(), 2, "walk replaced, idle added");
        assert!(again[0].notes.iter().any(|n| n.contains("replaced")));
        let before = scene.clone();
        assert!(animate_scene(&mut scene, &[TestMotion::Idle, TestMotion::JawTest], &ms, &BakeSettings::default()).is_err());
        assert_eq!(scene, before, "nothing added when one motion fails");
        assert!(animate_scene(&mut IrScene::default(), &[], &ms, &BakeSettings::default()).unwrap_err().contains("rig it first"));
        for m in TestMotion::ALL {
            assert_eq!(TestMotion::from_id(m.id()), Some(m));
        }
        assert_eq!(TestMotion::from_id(" Tail-Sway "), Some(TestMotion::TailSway));
    }

    /// A one-bone translation clip: keys at 0, 1, 2 s with a spike in the
    /// middle key's Y.
    fn spike_clip() -> IrAnimationClip {
        IrAnimationClip {
            name: "spike".into(),
            channels: vec![IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 7, bone_id: 10 },
                path: AnimPath::Translation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 1.0, 2.0],
                values: vec![0.0, 0.0, 0.0, 0.0, 9.0, 0.0, 0.0, 0.0, 0.0],
            }],
        }
    }

    #[test]
    fn retime_scales_the_key_times_and_keeps_the_rest() {
        let clip = spike_clip();
        let fast = retime_clip(&clip, 0.5).unwrap();
        assert_eq!(fast.name, "spike", "the name is kept");
        assert_eq!(fast.channels[0].times, vec![0.0, 0.5, 1.0]);
        assert_eq!(fast.channels[0].values, clip.channels[0].values, "values are untouched");
        let slow = retime_clip(&clip, 2.0).unwrap();
        assert_eq!(slow.channels[0].times, vec![0.0, 2.0, 4.0]);
        // A factor of 1 is the identity on times.
        assert_eq!(retime_clip(&clip, 1.0).unwrap().channels[0].times, clip.channels[0].times);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(retime_clip(&clip, bad).is_err(), "factor {bad}");
        }
    }

    #[test]
    fn smooth_averages_the_values_over_the_window() {
        let clip = spike_clip();
        // Window 1: each key is the mean of itself and its neighbours.
        let s = smooth_clip(&clip, 1).unwrap();
        assert_eq!(s.name, "spike");
        assert_eq!(s.channels[0].times, clip.channels[0].times, "times are untouched");
        let v = &s.channels[0].values;
        // y: (0+9)/2 at the ends, (0+9+0)/3 in the middle.
        assert!((v[1] - 4.5).abs() < 1e-6 && (v[4] - 3.0).abs() < 1e-6 && (v[7] - 4.5).abs() < 1e-6, "{v:?}");
        // Window 0 changes nothing.
        assert_eq!(smooth_clip(&clip, 0).unwrap().channels[0].values, clip.channels[0].values);
        // A window past the ends flattens every key to the full mean.
        let flat = smooth_clip(&clip, 2).unwrap();
        assert!((flat.channels[0].values[1] - 3.0).abs() < 1e-6, "the ends reach the full mean: {:?}", flat.channels[0].values);
    }
}
