//! Baking spring bones into clips (ADR-0078): engines do not read
//! Bonewrite's springs, so exports carry the simulated motion as keys.

use crate::spring::{SpringParams, SpringSim};
use bw_ir::{AnimPath, AnimTarget, IrAnimChannel, IrAnimationClip, IrScene, Interpolation};
use bw_rig_engine::{ScenePose, apply_constraints, sample_clip};

/// Most keys a bake may write per channel.
pub const MAX_KEYS: usize = 100_000;

/// The animated pose of `clip` at `t`: clip keys, then constraints (the
/// stateless part the springs follow).
pub fn animated_pose(scene: &IrScene, clip: &IrAnimationClip, t: f64) -> ScenePose {
    let mut p = sample_clip(scene, clip, t as f32).pose;
    apply_constraints(scene, &mut p);
    p
}

/// A clip loops when its last pose equals its first: translations within
/// 0.1 % of the skeleton's size (at least 1e-5), rotations within ~0.16°,
/// scales within 1e-5. Relative, because a mocap loop rarely closes
/// exactly: her jumping_jack ends 0.9 mm off (of 1.9 m) and its springs
/// snapped back each cycle.
pub fn is_loop(scene: &IrScene, clip: &IrAnimationClip) -> bool {
    let end = f64::from(clip.end_time());
    if end.is_nan() || end <= 0.0 {
        return false;
    }
    let (a, b) = (animated_pose(scene, clip, 0.0), animated_pose(scene, clip, end));
    a.skeletons.iter().zip(&b.skeletons).zip(&scene.skeletons).all(|((pa, pb), sk)| {
        let heads: Vec<[f64; 3]> = pa.world(sk).iter().map(|m| [m[12], m[13], m[14]]).collect();
        let size = (0..3)
            .map(|i| {
                let (lo, hi) = heads.iter().fold((f64::MAX, f64::MIN), |(lo, hi), h| (lo.min(h[i]), hi.max(h[i])));
                if hi >= lo { (hi - lo).powi(2) } else { 0.0 }
            })
            .sum::<f64>()
            .sqrt();
        let tol = (1e-3 * size).max(1e-5);
        pa.locals.iter().zip(&pb.locals).all(|(x, y)| {
            let dq = x.r.iter().zip(&y.r).map(|(p, q)| p * q).sum::<f64>().abs();
            x.t.iter().zip(&y.t).all(|(p, q)| (p - q).abs() <= tol) && x.s.iter().zip(&y.s).all(|(p, q)| (p - q).abs() <= 1e-5) && dq >= 1.0 - 1e-6
        })
    })
}

/// Result of [`bake_springs_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpringBake {
    /// The clip with the spring bones' rotation (and, where they may move,
    /// translation) channels replaced by the simulated motion.
    pub clip: IrAnimationClip,
    /// Simulated twice and the second pass kept (no jump at the loop).
    pub looped: bool,
    /// Spring bones keyed.
    pub bones: usize,
    pub keys: usize,
}

/// The clip's length and its key times at `fps` (first and last key on the
/// clip's ends).
pub fn key_times(clip: &IrAnimationClip, fps: f64) -> Result<(f64, Vec<f64>), String> {
    if !(fps.is_finite() && (1.0..=240.0).contains(&fps)) {
        return Err(format!("fps {fps} is outside 1..=240"));
    }
    let duration = f64::from(clip.end_time()).max(0.0);
    let frames = (duration * fps).round() as usize;
    if frames + 1 > MAX_KEYS {
        return Err(format!("clip '{}': {} keys per channel exceed the limit of {MAX_KEYS}", clip.name, frames + 1));
    }
    Ok((duration, if frames == 0 { vec![0.0] } else { (0..=frames).map(|k| duration * k as f64 / frames as f64).collect() }))
}

/// Simulate the springs over clip `index` at `fps` and key the result.
pub fn bake_springs_clip(scene: &IrScene, index: usize, fps: f64) -> Result<SpringBake, String> {
    let clip = scene.animations.get(index).ok_or_else(|| format!("no clip {index}"))?;
    if !(fps.is_finite() && (1.0..=240.0).contains(&fps)) {
        return Err(format!("fps {fps} is outside 1..=240"));
    }
    let mut sim = SpringSim::new(scene);
    if sim.is_empty() {
        return Ok(SpringBake { clip: clip.clone(), looped: false, bones: 0, keys: 0 });
    }
    let (duration, times) = key_times(clip, fps)?;
    let looped = is_loop(scene, clip);
    // A loop is simulated over a first pass, then keyed on the second, so
    // the motion entering the loop is the motion leaving it.
    let mut pose_at = |tau: f64| animated_pose(scene, clip, if looped && tau > duration { tau - duration } else { tau });
    let offset = if looped { duration } else { 0.0 };
    if looped {
        for &t in &times {
            let mut p = pose_at(t);
            sim.advance(scene, t, &mut pose_at, &mut p);
        }
    }
    let bones: Vec<(usize, usize)> = sim.bones().collect();
    let mut frames_pose: Vec<ScenePose> = Vec::with_capacity(times.len());
    for &t in &times {
        let mut p = pose_at(t + offset);
        sim.advance(scene, t + offset, &mut pose_at, &mut p);
        frames_pose.push(p);
    }

    let mut out = clip.clone();
    let times_f32: Vec<f32> = times.iter().map(|t| *t as f32).collect();
    for &(s, b) in &bones {
        let sk = &scene.skeletons[s];
        let bone_id = sk.bones[b].id;
        let target = AnimTarget::Bone { skeleton: sk.id, bone_id };
        let moves = scene.rig.constraints.iter().filter(|c| c.enabled && c.owner.skeleton == sk.id && c.owner.bone == bone_id).find_map(|c| SpringParams::from_kind(&c.kind)).and_then(|p| p.translation_limit).is_some_and(|l| l > 0.0);
        out.channels.retain(|ch| !(ch.target == target && (ch.path == AnimPath::Rotation || (moves && ch.path == AnimPath::Translation))));
        let local = |f: &ScenePose| f.skeletons[s].locals[b];
        let mut values = Vec::with_capacity(times.len() * 4);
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
        out.channels.push(IrAnimChannel { target, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
        if moves {
            let values = frames_pose.iter().flat_map(|f| local(f).t.map(|v| v as f32)).collect();
            out.channels.push(IrAnimChannel { target, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
        }
    }
    Ok(SpringBake { clip: out, looped, bones: bones.len(), keys: times.len() })
}

/// Bake the springs into every clip of `scene` at `fps`, then remove the
/// spring constraints. Returns one bake per clip, in clip order.
/// All-or-nothing: on error the scene is unchanged.
pub fn bake_springs(scene: &mut IrScene, fps: f64) -> Result<Vec<SpringBake>, String> {
    let bakes = (0..scene.animations.len()).map(|i| bake_springs_clip(scene, i, fps)).collect::<Result<Vec<_>, _>>()?;
    for (clip, b) in scene.animations.iter_mut().zip(&bakes) {
        *clip = b.clip.clone();
    }
    strip_springs(scene);
    Ok(bakes)
}

/// Remove every spring constraint; returns how many there were.
pub fn strip_springs(scene: &mut IrScene) -> usize {
    let before = scene.rig.constraints.len();
    scene.rig.constraints.retain(|c| !c.kind.is_dynamic());
    before - scene.rig.constraints.len()
}

/// Result of [`bake_pose_drivers_clip`].
#[derive(Debug, Clone, PartialEq)]
pub struct DriverBake {
    /// The clip with a morph weight channel per driven mesh (replacing any
    /// the clip had): the clip's own weights plus the drivers' output.
    pub clip: IrAnimationClip,
    /// Meshes keyed.
    pub meshes: usize,
    /// Bones whose scale a driver sets, keyed (ADR-0090).
    pub bones: usize,
    pub keys: usize,
}

/// Evaluate the pose drivers over clip `index` at `fps` (after the clip's
/// keys and constraints, as Studio shows it) and key the weights.
pub fn bake_pose_drivers_clip(scene: &IrScene, index: usize, fps: f64) -> Result<DriverBake, String> {
    let clip = scene.animations.get(index).ok_or_else(|| format!("no clip {index}"))?;
    let meshes = bw_rig_engine::pose_driver::driven_meshes(scene);
    let bones = driven_bones(scene);
    if meshes.is_empty() && bones.is_empty() {
        return Ok(DriverBake { clip: clip.clone(), meshes: 0, bones: 0, keys: 0 });
    }
    let (_, times) = key_times(clip, fps)?;
    let mut values: Vec<Vec<f32>> = vec![Vec::new(); meshes.len()];
    let mut scales: Vec<Vec<f32>> = vec![Vec::new(); bones.len()];
    for &t in &times {
        let s = sample_clip(scene, clip, t as f32);
        let mut pose = s.pose;
        // Also sets the driven bones' scale.
        apply_constraints(scene, &mut pose);
        for (v, &(sk, b)) in scales.iter_mut().zip(&bones) {
            v.extend(pose.skeletons[sk].locals[b].s.map(|x| x as f32));
        }
        let base: Vec<Vec<f32>> = s.morph_weights.into_iter().map(Option::unwrap_or_default).collect();
        let mut w = bw_rig_engine::full_weights(scene, Some(&base));
        bw_rig_engine::apply_pose_drivers(scene, &pose, &mut w);
        for (v, &mi) in values.iter_mut().zip(&meshes) {
            v.extend_from_slice(&w[mi]);
        }
    }
    let mut out = clip.clone();
    let times_f32: Vec<f32> = times.iter().map(|t| *t as f32).collect();
    for (&mi, values) in meshes.iter().zip(values) {
        let target = AnimTarget::Morph { mesh: scene.meshes[mi].id };
        out.channels.retain(|ch| !(ch.target == target && ch.path == AnimPath::Weights));
        out.channels.push(IrAnimChannel { target, path: AnimPath::Weights, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
    }
    for (&(sk, b), values) in bones.iter().zip(scales) {
        let skel = &scene.skeletons[sk];
        let target = AnimTarget::Bone { skeleton: skel.id, bone_id: skel.bones[b].id };
        out.channels.retain(|ch| !(ch.target == target && ch.path == AnimPath::Scale));
        out.channels.push(IrAnimChannel { target, path: AnimPath::Scale, interpolation: Interpolation::Linear, times: times_f32.clone(), values });
    }
    Ok(DriverBake { clip: out, meshes: meshes.len(), bones: bones.len(), keys: times.len() })
}

/// (skeleton index, bone index) of every bone an enabled pose driver
/// scales, sorted, no duplicates.
pub fn driven_bones(scene: &IrScene) -> Vec<(usize, usize)> {
    let mut b: Vec<(usize, usize)> = bw_rig_engine::pose_driver::solve_drivers(scene).iter().flat_map(|d| d.bones.iter().map(|(k, _)| *k)).collect();
    b.sort_unstable();
    b.dedup();
    b
}

/// Bake the pose drivers into every clip of `scene` at `fps`, then remove
/// them. All-or-nothing: on error the scene is unchanged.
pub fn bake_pose_drivers(scene: &mut IrScene, fps: f64) -> Result<Vec<DriverBake>, String> {
    let bakes = (0..scene.animations.len()).map(|i| bake_pose_drivers_clip(scene, i, fps)).collect::<Result<Vec<_>, _>>()?;
    for (clip, b) in scene.animations.iter_mut().zip(&bakes) {
        *clip = b.clip.clone();
    }
    scene.rig.pose_drivers.clear();
    Ok(bakes)
}