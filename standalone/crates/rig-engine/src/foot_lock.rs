//! Foot locking: contact cleanup of a baked clip (ADR-0071).
//!
//! A retargeted foot slides when the target's legs are proportioned unlike
//! the source's. [`lock_contacts`] finds where an end effector (a foot,
//! optionally a hand) touches the ground and pins it there:
//!
//! * **Samples:** the clip's key times (the union over its channels). A
//!   retargeted clip has the same times on every channel, so every output
//!   key is a sample and nothing is resampled.
//! * **Effector point:** the head of the end bone (the ankle, the wrist), in
//!   world space (the skeleton's carrying node applied). The chain is the end
//!   bone's humanoid `lower` and `upper` bones (`leftLowerLeg`,
//!   `leftUpperLeg`, explicit or from a known naming convention), else its
//!   parent and grandparent. `reach` is the chain's rest length (hip to knee
//!   plus knee to ankle): every threshold is a multiple of it, so the same
//!   defaults suit a doll and a giant in any unit.
//! * **Contact:** the point's height above `ground + clearance` (clearance:
//!   a foot's rest height above the lowest rest joint, 0 for a hand) is at most
//!   `height x reach` and its horizontal speed (central differences over the
//!   key times) at most `speed x reach` per second. It stays in contact until
//!   the height or the speed exceeds `release` times its threshold
//!   (hysteresis), and contacts shorter than `min_contact` seconds are
//!   dropped (flicker). The ground is the lowest deforming rest joint (as the
//!   retarget's target ground) unless given.
//! * **Lock:** each contact pins the point to the mean of its positions over
//!   the contact: the correction is centred, so the largest one is about half
//!   of what pinning the touchdown point needs, the legs stay in reach more
//!   often and the blends in and out are of equal size.
//! * **Solve:** per locked key the chain is solved with the two-bone IK of
//!   the `two_bone_ik` constraint ([`solve_two_bone`]), bending towards a
//!   pole in front of the animated knee (the knee's offset from the
//!   hip-ankle line), so the knee stays in the motion's bend plane; the end
//!   bone keeps its animated world rotation (a flat foot stays flat).
//! * **Blend:** `blend_frames` keys before and after a contact move the
//!   point towards the lock with a smoothstep weight, so there is no pop.
//!   Keys further away are untouched (bit-identical).
//! * **Bake:** the solved rotations are written as ordinary keys of the
//!   upper, lower and end bones (a channel is added for a bone the clip did
//!   not animate), so every exporter carries them.
//!
//! A locked key the leg cannot reach (the lock is further from the hip than
//! the leg is long) points the leg at it and is counted as clamped; the
//! pelvis is not lowered. Deterministic: fixed order, no hashing, no
//! threads.

use crate::clip::sample_clip;
use crate::constraints::{skeleton_node_world, solve_two_bone};
use crate::pose::{Pose, node_world_matrices};
use crate::retarget::{RetargetError, humanoid_alias, humanoid_explicit, lowest_joint, worlds};
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrScene, IrSkeleton};
use bw_math::{Mat4, Quat, Trs, Vec3, add, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, scale, sub};
use std::collections::BTreeMap;

/// An end effector that can be locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Effector {
    LeftFoot,
    RightFoot,
    LeftHand,
    RightHand,
}

impl Effector {
    pub const ALL: [Effector; 4] = [Self::LeftFoot, Self::RightFoot, Self::LeftHand, Self::RightHand];

    pub fn id(self) -> &'static str {
        match self {
            Self::LeftFoot => "left_foot",
            Self::RightFoot => "right_foot",
            Self::LeftHand => "left_hand",
            Self::RightHand => "right_hand",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.id() == s)
    }

    /// Humanoid names of the end, lower and upper bones.
    fn humanoid(self) -> [&'static str; 3] {
        match self {
            Self::LeftFoot => ["leftFoot", "leftLowerLeg", "leftUpperLeg"],
            Self::RightFoot => ["rightFoot", "rightLowerLeg", "rightUpperLeg"],
            Self::LeftHand => ["leftHand", "leftLowerArm", "leftUpperArm"],
            Self::RightHand => ["rightHand", "rightLowerArm", "rightUpperArm"],
        }
    }

    pub fn is_foot(self) -> bool {
        matches!(self, Self::LeftFoot | Self::RightFoot)
    }
}

/// Default contact height, in reaches (leg lengths) above the ground plus
/// the foot's rest height: 5 % (4 cm for a 0.85 m leg).
pub const DEFAULT_HEIGHT: f64 = 0.05;
/// Default contact speed, in reaches per second: 0.5 (0.43 m/s for a
/// 0.85 m leg; a walking swing foot moves at 2 to 4 m/s, a sliding stance
/// foot of a retarget at a few cm/s to a few dm/s).
pub const DEFAULT_SPEED: f64 = 0.5;
/// Default hysteresis: a contact ends once the height or the speed exceeds
/// twice its threshold.
pub const DEFAULT_RELEASE: f64 = 2.0;
/// Default shortest contact, in seconds.
pub const DEFAULT_MIN_CONTACT: f64 = 0.1;
/// Default keys blended before and after a contact.
pub const DEFAULT_BLEND_FRAMES: u32 = 3;
/// Most blend keys on either side of a contact.
pub const MAX_BLEND_FRAMES: u32 = 60;

/// Settings for [`lock_contacts`] (and `RetargetOptions::foot_lock`).
#[derive(Debug, Clone, PartialEq)]
pub struct FootLockOptions {
    /// Off by default: the retarget's output stays what it was without
    /// foot locking, bit for bit.
    pub enabled: bool,
    /// Effectors to lock, each at most once.
    pub effectors: Vec<Effector>,
    /// Contact height in reaches (> 0).
    pub height: f64,
    /// Contact horizontal speed in reaches per second (> 0).
    pub speed: f64,
    /// Hysteresis factor (>= 1; 1 = none).
    pub release: f64,
    /// Shortest contact in seconds (>= 0).
    pub min_contact: f64,
    /// Keys blended before and after each contact (0..=60).
    pub blend_frames: u32,
    /// Ground height (world Y in scene units); `None` = the lowest
    /// deforming rest joint.
    pub ground: Option<f64>,
}

impl Default for FootLockOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            effectors: vec![Effector::LeftFoot, Effector::RightFoot],
            height: DEFAULT_HEIGHT,
            speed: DEFAULT_SPEED,
            release: DEFAULT_RELEASE,
            min_contact: DEFAULT_MIN_CONTACT,
            blend_frames: DEFAULT_BLEND_FRAMES,
            ground: None,
        }
    }
}

impl FootLockOptions {
    /// `RETARGET_OPTION_INVALID` for an out-of-range setting.
    pub fn validate(&self) -> Result<(), RetargetError> {
        let bad = |m: String| Err(RetargetError { code: "RETARGET_OPTION_INVALID", message: format!("foot_lock: {m}") });
        let positive = |v: f64| v.is_finite() && v > 0.0;
        if !positive(self.height) {
            return bad(format!("height {} must be a positive number of leg lengths", self.height));
        }
        if !positive(self.speed) {
            return bad(format!("speed {} must be a positive number of leg lengths per second", self.speed));
        }
        if !(self.release.is_finite() && self.release >= 1.0) {
            return bad(format!("release {} must be at least 1", self.release));
        }
        if !(self.min_contact.is_finite() && self.min_contact >= 0.0) {
            return bad(format!("min_contact {} must be zero or more seconds", self.min_contact));
        }
        if self.blend_frames > MAX_BLEND_FRAMES {
            return bad(format!("blend_frames {} is more than {MAX_BLEND_FRAMES}", self.blend_frames));
        }
        if let Some(g) = self.ground
            && !g.is_finite()
        {
            return bad(format!("ground {g} is not a number"));
        }
        if self.enabled && self.effectors.is_empty() {
            return bad("no effector to lock".into());
        }
        for (i, e) in self.effectors.iter().enumerate() {
            if self.effectors[..i].contains(e) {
                return bad(format!("effector '{}' is listed twice", e.id()));
            }
        }
        Ok(())
    }
}

/// Absolute contact thresholds (scene units, seconds) for [`detect_contacts`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContactThresholds {
    /// Largest height above the floor that starts a contact.
    pub height: f64,
    /// Largest horizontal speed that starts a contact.
    pub speed: f64,
    /// A contact ends above `release x height` or `release x speed`.
    pub release: f64,
    /// Contacts shorter than this (seconds, first to last key) are dropped.
    pub min_contact: f64,
}

/// Horizontal (X, Z) speed of `points` at each of `times`: central
/// differences, one-sided at the ends, 0 for a single key.
pub fn horizontal_speeds(times: &[f32], points: &[Vec3]) -> Vec<f64> {
    let n = times.len().min(points.len());
    (0..n)
        .map(|f| {
            let (a, b) = if n < 2 {
                return 0.0;
            } else if f == 0 {
                (0, 1)
            } else if f == n - 1 {
                (n - 2, n - 1)
            } else {
                (f - 1, f + 1)
            };
            let dt = times[b] as f64 - times[a] as f64;
            let d = sub(points[b], points[a]);
            if dt > 0.0 { length([d[0], 0.0, d[2]]) / dt } else { 0.0 }
        })
        .collect()
}

/// Contact intervals (first and last key, inclusive) of a point sampled at
/// `times`, by its height above `floor` (world Y) and its horizontal speed,
/// with hysteresis and a shortest duration (see [`ContactThresholds`]).
pub fn detect_contacts(times: &[f32], points: &[Vec3], floor: f64, th: &ContactThresholds) -> Vec<(usize, usize)> {
    let speeds = horizontal_speeds(times, points);
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (f, (p, v)) in points.iter().zip(&speeds).enumerate() {
        let h = p[1] - floor;
        if let Some(s) = start
            && (h > th.height * th.release || *v > th.speed * th.release)
        {
            out.push((s, f - 1));
            start = None;
        }
        if start.is_none() && h <= th.height && *v <= th.speed {
            start = Some(f);
        }
    }
    if let Some(s) = start {
        out.push((s, speeds.len() - 1));
    }
    out.retain(|&(a, b)| times[b] as f64 - times[a] as f64 + 1e-6 >= th.min_contact);
    out
}

/// What [`lock_contacts`] did for one effector.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectorLock {
    pub effector: Effector,
    /// Upper, lower and end bone names (empty when not found).
    pub chain: Vec<String>,
    /// Why the effector was not locked.
    pub skipped: Option<String>,
    /// Rest length of the chain (scene units).
    pub reach: f64,
    /// Contact intervals (first and last key time, seconds).
    pub contacts: Vec<(f32, f32)>,
    /// Keys inside a contact.
    pub frames_locked: usize,
    /// Keys in a blend before or after a contact.
    pub frames_blended: usize,
    /// Locked or blended keys out of the chain's reach (the chain points at
    /// the lock, the point is not pinned there).
    pub clamped_frames: usize,
    /// Keys whose solve failed (degenerate chain); left as they were.
    pub failed_frames: usize,
    /// Largest distance the point was moved (scene units).
    pub max_correction: f64,
    /// Largest distance the point travels from where a contact starts,
    /// before and after locking (scene units).
    pub slide_before: f64,
    pub slide_after: f64,
}

/// What [`lock_contacts`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct FootLockReport {
    /// Ground height used (world Y, scene units) and whether it was given.
    pub ground: f64,
    pub ground_given: bool,
    /// Keys examined.
    pub keys: usize,
    pub effectors: Vec<EffectorLock>,
    /// Channels of chain bones that were not linear on the clip's key times
    /// and were replaced by linear keys at those times.
    pub rekeyed_channels: usize,
}

impl FootLockReport {
    pub fn contacts(&self) -> usize {
        self.effectors.iter().map(|e| e.contacts.len()).sum()
    }
    pub fn clamped_frames(&self) -> usize {
        self.effectors.iter().map(|e| e.clamped_frames).sum()
    }
}

/// Result of [`lock_contacts`].
#[derive(Debug, Clone, PartialEq)]
pub struct Locked {
    pub clip: IrAnimationClip,
    pub report: FootLockReport,
    /// The key times examined.
    pub times: Vec<f32>,
    /// Indices into `times` of the keys that changed.
    pub changed: Vec<usize>,
}

fn parent_of(sk: &IrSkeleton, i: usize) -> Option<usize> {
    usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < i)
}

fn head(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn rot_of(m: &Mat4) -> Quat {
    Trs::from_mat4(m).0.r
}

/// The bone a humanoid name stands for: explicit `standard_map["humanoid"]`
/// first, else a bone without one whose name implies it ([`humanoid_alias`]).
fn find_humanoid(sk: &IrSkeleton, name: &str) -> Option<usize> {
    (0..sk.bones.len())
        .find(|&b| humanoid_explicit(&sk.bones[b]) == Some(name))
        .or_else(|| (0..sk.bones.len()).find(|&b| humanoid_explicit(&sk.bones[b]).is_none() && humanoid_alias(&sk.bones[b]).as_deref() == Some(name)))
}

/// The nearest ancestor of `b` named `name` (humanoid), else its parent.
fn chain_parent(sk: &IrSkeleton, b: usize, name: &str) -> Option<usize> {
    let mut up = parent_of(sk, b);
    while let Some(p) = up {
        let n = &sk.bones[p];
        if humanoid_explicit(n) == Some(name) || (humanoid_explicit(n).is_none() && humanoid_alias(n).as_deref() == Some(name)) {
            return Some(p);
        }
        up = parent_of(sk, p);
    }
    parent_of(sk, b)
}

struct Chain {
    upper: usize,
    lower: usize,
    end: usize,
    reach: f64,
    clearance: f64,
}

fn smoothstep(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Lock the contacts of skeleton `skeleton`'s effectors in `clip` (see the
/// module docs). The scene is not changed; the clip comes back with the
/// solved keys. With `enabled` off the clip comes back unchanged.
pub fn lock_contacts(scene: &IrScene, skeleton: usize, clip: &IrAnimationClip, opts: &FootLockOptions) -> Result<Locked, RetargetError> {
    opts.validate()?;
    let sk = scene.skeletons.get(skeleton).filter(|s| !s.bones.is_empty()).ok_or_else(|| RetargetError {
        code: "RETARGET_NO_TARGET_SKELETON",
        message: format!("the scene has no skeleton {skeleton} with bones to lock feet on"),
    })?;
    let mut times: Vec<f32> = clip.channels.iter().filter(|c| c.problem().is_none()).flat_map(|c| c.times.iter().copied()).collect();
    times.sort_by(f32::total_cmp);
    times.dedup();
    let nt = skeleton_node_world(scene, skeleton, &node_world_matrices(scene));
    let rest_w = worlds(&nt, sk, &Pose::rest(sk).locals);
    let rest_ground = lowest_joint(sk, &rest_w, &BTreeMap::new());
    let ground = opts.ground.unwrap_or(rest_ground);
    let mut report = FootLockReport { ground, ground_given: opts.ground.is_some(), keys: times.len(), effectors: Vec::new(), rekeyed_channels: 0 };
    let unchanged = |report: FootLockReport, times: Vec<f32>| Ok(Locked { clip: clip.clone(), report, times, changed: Vec::new() });
    if !opts.enabled {
        return unchanged(report, times);
    }
    let inv_nt = mat4_inverse(&nt);

    // Chains.
    let mut chains: Vec<Option<Chain>> = Vec::new();
    for &eff in &opts.effectors {
        let [end_name, lower_name, upper_name] = eff.humanoid();
        let mut rep = EffectorLock {
            effector: eff,
            chain: Vec::new(),
            skipped: None,
            reach: 0.0,
            contacts: Vec::new(),
            frames_locked: 0,
            frames_blended: 0,
            clamped_frames: 0,
            failed_frames: 0,
            max_correction: 0.0,
            slide_before: 0.0,
            slide_after: 0.0,
        };
        let found = find_humanoid(sk, end_name)
            .ok_or_else(|| format!("no bone stands for '{end_name}' (humanoid name or a known naming convention)"))
            .and_then(|end| {
                let lower = chain_parent(sk, end, lower_name).ok_or_else(|| format!("'{}' has no parent to bend", sk.bones[end].name))?;
                let upper = chain_parent(sk, lower, upper_name).ok_or_else(|| format!("'{}' has no parent to bend", sk.bones[lower].name))?;
                let (a, m, e) = (head(&rest_w[upper]), head(&rest_w[lower]), head(&rest_w[end]));
                let reach = length(sub(m, a)) + length(sub(e, m));
                rep.chain = [upper, lower, end].iter().map(|&b| sk.bones[b].name.clone()).collect();
                if reach < 1e-9 {
                    return Err("the chain has no length at rest".to_string());
                }
                if inv_nt.is_none() {
                    return Err("the skeleton's node matrix cannot be inverted".to_string());
                }
                // The ankle's rest height above the sole (the rest ground),
                // whatever ground the clip walks on.
                let clearance = if eff.is_foot() { (e[1] - rest_ground).max(0.0) } else { 0.0 };
                Ok(Chain { upper, lower, end, reach, clearance })
            });
        match found {
            Ok(c) => {
                rep.reach = c.reach;
                chains.push(Some(c));
            }
            Err(why) => {
                rep.skipped = Some(why);
                chains.push(None);
            }
        }
        report.effectors.push(rep);
    }
    let Some(inv_nt) = inv_nt else { return unchanged(report, times) };
    if times.is_empty() || chains.iter().all(Option::is_none) {
        return unchanged(report, times);
    }

    // Pass 1: the effector points and the chain bones' keyed rotations.
    let n = times.len();
    let mut points: Vec<Vec<Vec3>> = vec![Vec::with_capacity(n); chains.len()];
    let mut chain_bones: Vec<usize> = chains.iter().flatten().flat_map(|c| [c.upper, c.lower, c.end]).collect();
    chain_bones.sort_unstable();
    chain_bones.dedup();
    let mut base_rot: BTreeMap<usize, Vec<Quat>> = chain_bones.iter().map(|&b| (b, Vec::with_capacity(n))).collect();
    for &t in &times {
        let locals = &sample_clip(scene, clip, t).pose.skeletons[skeleton].locals;
        let w = worlds(&nt, sk, locals);
        for (c, ch) in chains.iter().enumerate() {
            if let Some(ch) = ch {
                points[c].push(head(&w[ch.end]));
            }
        }
        for (b, v) in &mut base_rot {
            v.push(locals[*b].r);
        }
    }

    // Contacts, locks and per-key weights.
    let blend = opts.blend_frames as usize;
    let mut plan: Vec<Vec<Option<(f64, Vec3)>>> = vec![vec![None; n]; chains.len()];
    for (c, ch) in chains.iter().enumerate() {
        let Some(ch) = ch else { continue };
        let th = ContactThresholds { height: opts.height * ch.reach, speed: opts.speed * ch.reach, release: opts.release, min_contact: opts.min_contact };
        let contacts = detect_contacts(&times, &points[c], ground + ch.clearance, &th);
        let rep = &mut report.effectors[c];
        for &(a, b) in &contacts {
            rep.contacts.push((times[a], times[b]));
            let k = (b - a + 1) as f64;
            let lock = scale(points[c][a..=b].iter().fold([0.0; 3], |s, p| add(s, *p)), 1.0 / k);
            let from = a.saturating_sub(blend);
            let to = (b + blend).min(n - 1);
            for (f, slot) in plan[c].iter_mut().enumerate().take(to + 1).skip(from) {
                let w = if f < a {
                    smoothstep(1.0 - (a - f) as f64 / (blend + 1) as f64)
                } else if f > b {
                    smoothstep(1.0 - (f - b) as f64 / (blend + 1) as f64)
                } else {
                    1.0
                };
                // The strongest contact wins; on a tie the earlier one.
                if slot.is_none_or(|(old, _)| w > old) {
                    *slot = Some((w, lock));
                }
            }
            rep.slide_before = rep.slide_before.max(points[c][a..=b].iter().map(|p| length(sub(*p, points[c][a]))).fold(0.0, f64::max));
        }
        for s in &plan[c] {
            match s {
                Some((w, _)) if *w >= 1.0 => rep.frames_locked += 1,
                Some(_) => rep.frames_blended += 1,
                None => {}
            }
        }
    }

    // Pass 2: solve the keys that have a lock.
    let mut new_rot: BTreeMap<usize, BTreeMap<usize, Quat>> = BTreeMap::new();
    let mut changed = Vec::new();
    for f in 0..n {
        if plan.iter().all(|p| p[f].is_none()) {
            continue;
        }
        let mut pose = sample_clip(scene, clip, times[f]).pose;
        let mut touched = false;
        for (c, ch) in chains.iter().enumerate() {
            let (Some(ch), Some((w, lock))) = (ch, plan[c][f]) else { continue };
            let motion = points[c][f];
            let goal = add(motion, scale(sub(lock, motion), w));
            let ws = Pose { locals: pose.skeletons[skeleton].locals.clone() }.world(sk);
            let (a, m, e) = (head(&ws[ch.upper]), head(&ws[ch.lower]), head(&ws[ch.end]));
            let Some(inv_lower) = mat4_inverse(&ws[ch.lower]) else {
                report.effectors[c].failed_frames += 1;
                continue;
            };
            let end_local = mat4_transform_point(&inv_lower, e);
            // Pole: in front of the animated knee, away from the hip-ankle
            // line, so the solve keeps the motion's bend plane.
            let axis = sub(e, a);
            let span = length(sub(m, a)) + length(sub(e, m));
            let off = if dot(axis, axis) > 1e-24 { sub(sub(m, a), scale(axis, dot(sub(m, a), axis) / dot(axis, axis))) } else { [0.0; 3] };
            let pole = (length(off) > 1e-6 * span).then(|| normalize(off).map(|d| add(m, scale(d, span)))).flatten();
            let end_world = ws[ch.end];
            let target = mat4_transform_point(&inv_nt, goal);
            match solve_two_bone(scene, &mut pose, skeleton, ch.upper, ch.lower, end_local, target, pole) {
                Ok(reached) => {
                    let ws = Pose { locals: pose.skeletons[skeleton].locals.clone() }.world(sk);
                    let pw = parent_of(sk, ch.end).map(|p| ws[p]);
                    if let Some(inv) = pw.and_then(|p| mat4_inverse(&p)) {
                        let r = rot_of(&mat4_mul(&inv, &end_world));
                        pose.skeletons[skeleton].locals[ch.end].r = r;
                    }
                    let rep = &mut report.effectors[c];
                    if !reached {
                        rep.clamped_frames += 1;
                    }
                    rep.max_correction = rep.max_correction.max(length(sub(goal, motion)));
                    for b in [ch.upper, ch.lower, ch.end] {
                        new_rot.entry(b).or_default().insert(f, pose.skeletons[skeleton].locals[b].r);
                    }
                    touched = true;
                }
                Err(_) => report.effectors[c].failed_frames += 1,
            }
        }
        if touched {
            changed.push(f);
        }
    }

    // Bake: overwrite the changed keys; a chain bone without a linear
    // channel on these times gets one.
    let mut out = clip.clone();
    for (b, keys) in &new_rot {
        let target = AnimTarget::Bone { skeleton: sk.id, bone_id: sk.bones[*b].id };
        let existing = out.channels.iter().position(|c| c.target == target && c.path == AnimPath::Rotation);
        let reusable = existing.filter(|&i| {
            let c = &out.channels[i];
            c.problem().is_none() && c.interpolation == Interpolation::Linear && c.times == times
        });
        let i = match reusable {
            Some(i) => i,
            None => {
                let values = base_rot[b].iter().flat_map(|q| q.map(|x| x as f32)).collect();
                let ch = IrAnimChannel { target, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: times.clone(), values };
                match existing {
                    Some(i) => {
                        report.rekeyed_channels += 1;
                        out.channels[i] = ch;
                        i
                    }
                    None => {
                        out.channels.push(ch);
                        out.channels.len() - 1
                    }
                }
            }
        };
        let values = &mut out.channels[i].values;
        for (f, q) in keys {
            values[4 * f..4 * f + 4].copy_from_slice(&q.map(|x| x as f32));
        }
        continuous_sign(values);
    }
    if out.channels.iter().any(|c| c.values.iter().any(|v| !v.is_finite())) {
        return Err(RetargetError { code: "RETARGET_NON_FINITE", message: "foot locking produced a non-finite value".into() });
    }

    // Pass 3: how far the points travel during each contact now.
    for (c, ch) in chains.iter().enumerate() {
        let Some(ch) = ch else { continue };
        let mut slide: f64 = 0.0;
        for &(a, b) in &report.effectors[c].contacts.clone() {
            let (Some(fa), Some(fb)) = (times.iter().position(|t| *t == a), times.iter().position(|t| *t == b)) else { continue };
            let at = |f: usize| head(&worlds(&nt, sk, &sample_clip(scene, &out, times[f]).pose.skeletons[skeleton].locals)[ch.end]);
            let p0 = at(fa);
            for f in fa + 1..=fb {
                slide = slide.max(length(sub(at(f), p0)));
            }
        }
        report.effectors[c].slide_after = slide;
    }
    Ok(Locked { clip: out, report, times, changed })
}

/// Negate each quaternion key (x, y, z, w groups) whose dot with the
/// previous one is negative.
pub(crate) fn continuous_sign(values: &mut [f32]) {
    for k in 1..values.len() / 4 {
        let d: f32 = (0..4).map(|j| values[4 * (k - 1) + j] * values[4 * k + j]).sum();
        if d < 0.0 {
            values[4 * k..4 * k + 4].iter_mut().for_each(|x| *x = -*x);
        }
    }
}
