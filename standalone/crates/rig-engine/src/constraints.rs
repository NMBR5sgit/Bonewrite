//! Constraint evaluation (spec §6.2.4, ADR-0018).
//!
//! Constraints run in `IrRig::constraints` order on top of the incoming
//! (FK) pose. Each works in its owner skeleton's space: node and point
//! targets are world-space and are brought in through the skeleton's
//! carrying node ([`skeleton_node_world`]). The result is blended with the
//! incoming pose by `influence` (lerp / slerp of the local TRS).
//!
//! Deterministic: fixed iteration counts and order, no threads. A
//! constraint that cannot run (missing bones, degenerate geometry,
//! non-finite result) leaves the pose untouched and is listed in
//! [`ConstraintStats::problems`].

use crate::pose::{Pose, ScenePose, node_world_matrices};
use bw_ir::{BoneKey, Channel, ConstraintKind, DriverSource, IrConstraint, IrScene, Target};
use bw_math::{
    IDENTITY, Mat4, Quat, QUAT_IDENTITY, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_angle, quat_conj,
    quat_from_axis_angle, quat_from_euler_xyz, quat_from_to, quat_mul, quat_rotate, quat_slerp, quat_swing_twist, quat_to_euler_xyz, scale, sub,
};

/// The world matrix skeleton `s` lives under: the first node that
/// references it directly or through its mesh's skin, else identity.
pub fn skeleton_node_world(scene: &IrScene, s: usize, node_worlds: &[Mat4]) -> Mat4 {
    let Some(sk) = scene.skeletons.get(s) else { return IDENTITY };
    scene
        .nodes
        .iter()
        .position(|n| n.skeleton == Some(sk.id) || n.mesh.and_then(|m| scene.mesh(m)).and_then(|m| m.skin.as_ref()).is_some_and(|k| k.skeleton == sk.id))
        .and_then(|i| node_worlds.get(i).copied())
        .unwrap_or(IDENTITY)
}

/// Why a constraint did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    OwnerMissing,
    TargetMissing,
    /// Zero-length bones, coincident points or a zero axis.
    Degenerate,
    /// The solve produced NaN/∞ (reverted).
    NonFinite,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConstraintStats {
    pub applied: usize,
    /// Disabled or zero influence.
    pub skipped: usize,
    /// IK / distance constraints whose target was out of reach (the chain
    /// points at it as far as it can).
    pub unreached: Vec<u32>,
    pub problems: Vec<(u32, Problem)>,
    /// Simulated over time (springs, ADR-0078): left for `bw_dynamics`.
    pub dynamic: usize,
}

struct State<'a> {
    scene: &'a IrScene,
    node_worlds: Vec<Mat4>,
    skel_world: Vec<Mat4>,
    skel_inv: Vec<Mat4>,
    /// Current bone worlds per skeleton (skeleton space).
    world: Vec<Vec<Mat4>>,
}

fn head(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}
fn tail(m: &Mat4, len: f64) -> Vec3 {
    mat4_transform_point(m, [0.0, len, 0.0])
}
fn translation(p: Vec3) -> Mat4 {
    Trs { t: p, ..Trs::IDENTITY }.to_mat4()
}
fn vector(m: &Mat4, v: Vec3) -> Vec3 {
    sub(mat4_transform_point(m, v), mat4_transform_point(m, [0.0; 3]))
}
fn finite_trs(t: &Trs) -> bool {
    t.t.iter().chain(&t.r).chain(&t.s).all(|v| v.is_finite())
}
/// `w` rotated by `q` about the point `pivot`.
fn rotate_about(w: &Mat4, q: Quat, pivot: Vec3) -> Mat4 {
    let r = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
    mat4_mul(&translation(pivot), &mat4_mul(&r, &mat4_mul(&translation(scale(pivot, -1.0)), w)))
}

fn blend(a: &Trs, b: &Trs, w: f64) -> Trs {
    if w >= 1.0 {
        return *b;
    }
    let lerp = |x: [f64; 3], y: [f64; 3]| [x[0] + (y[0] - x[0]) * w, x[1] + (y[1] - x[1]) * w, x[2] + (y[2] - x[2]) * w];
    Trs { t: lerp(a.t, b.t), r: quat_slerp(a.r, b.r, w), s: lerp(a.s, b.s) }
}

impl<'a> State<'a> {
    fn new(scene: &'a IrScene, pose: &ScenePose) -> Self {
        let node_worlds = node_world_matrices(scene);
        let skel_world: Vec<Mat4> = (0..scene.skeletons.len()).map(|s| skeleton_node_world(scene, s, &node_worlds)).collect();
        let skel_inv = skel_world.iter().map(|m| mat4_inverse(m).unwrap_or(IDENTITY)).collect();
        let world = scene.skeletons.iter().zip(&pose.skeletons).map(|(sk, p)| p.world(sk)).collect();
        Self { scene, node_worlds, skel_world, skel_inv, world }
    }

    fn recompute(&mut self, pose: &ScenePose, s: usize) {
        self.world[s] = pose.skeletons[s].world(&self.scene.skeletons[s]);
    }

    fn parent_of(&self, s: usize, i: usize) -> Option<usize> {
        usize::try_from(self.scene.skeletons[s].bones[i].parent_index).ok().filter(|&p| p < i)
    }

    /// Local transform that puts bone `i` at skeleton-space world `w`.
    fn local_for_world(&self, s: usize, i: usize, w: &Mat4) -> Trs {
        let pw = self.parent_of(s, i).map_or(IDENTITY, |p| self.world[s][p]);
        let inv = mat4_inverse(&pw).unwrap_or(IDENTITY);
        Trs::from_mat4(&mat4_mul(&inv, w)).0
    }

    fn set_world(&mut self, pose: &mut ScenePose, s: usize, i: usize, w: &Mat4) {
        pose.skeletons[s].locals[i] = self.local_for_world(s, i, w);
        self.recompute(pose, s);
    }

    /// Target transform in skeleton `s`'s space.
    fn target(&self, t: &Target, s: usize) -> Option<Mat4> {
        let world = match *t {
            Target::Bone { skeleton, bone } => {
                let ts = self.scene.skeletons.iter().position(|k| k.id == skeleton)?;
                let bi = self.scene.skeletons[ts].index_of(bone)?;
                mat4_mul(&self.skel_world[ts], self.world[ts].get(bi)?)
            }
            Target::Node { node } => *self.node_worlds.get(self.scene.nodes.iter().position(|n| n.id == node)?)?,
            Target::Point { position } => translation(position),
        };
        Some(mat4_mul(&self.skel_inv[s], &world))
    }

    fn target_pos(&self, t: &Target, s: usize) -> Option<Vec3> {
        self.target(t, s).map(|m| head(&m))
    }

    /// Chain of `n` bones ending at `owner`, root first.
    fn chain(&self, s: usize, owner: usize, n: u32) -> Option<Vec<usize>> {
        let mut out = vec![owner];
        while out.len() < n as usize {
            out.push(self.parent_of(s, *out.last()?)?);
        }
        out.reverse();
        Some(out)
    }
}

/// Evaluate every enabled constraint of `scene.rig` on `pose`, in order.
/// `pose` is padded with rest poses where it has fewer skeletons or bones.
pub fn apply_constraints(scene: &IrScene, pose: &mut ScenePose) -> ConstraintStats {
    for (s, sk) in scene.skeletons.iter().enumerate() {
        if pose.skeletons.len() <= s {
            pose.skeletons.push(Pose::rest(sk));
        }
        let p = &mut pose.skeletons[s];
        for b in p.locals.len()..sk.bones.len() {
            p.locals.push(sk.bones[b].rest_local);
        }
    }
    let mut stats = ConstraintStats::default();
    if scene.rig.constraints.is_empty() {
        // Pose drivers that scale bones run last (ADR-0090): they read the
        // final pose (an IK'd thigh) and no constraint reads their bones.
        crate::pose_driver::apply_driver_bones(scene, pose);
        return stats;
    }
    let mut st = State::new(scene, pose);
    for c in &scene.rig.constraints {
        if !c.enabled || c.influence <= 0.0 {
            stats.skipped += 1;
            continue;
        }
        if c.kind.is_dynamic() {
            stats.dynamic += 1;
            continue;
        }
        let Some(s) = scene.skeletons.iter().position(|k| k.id == c.owner.skeleton) else {
            stats.problems.push((c.id, Problem::OwnerMissing));
            continue;
        };
        let Some(owner) = scene.skeletons[s].index_of(c.owner.bone) else {
            stats.problems.push((c.id, Problem::OwnerMissing));
            continue;
        };
        let Some(chain) = st.chain(s, owner, c.kind.chain_len().max(1)) else {
            stats.problems.push((c.id, Problem::OwnerMissing));
            continue;
        };
        let before: Vec<Trs> = chain.iter().map(|&i| pose.skeletons[s].locals[i]).collect();
        let outcome = solve(&mut st, pose, c, s, owner, &chain);
        let after: Vec<Trs> = chain.iter().map(|&i| pose.skeletons[s].locals[i]).collect();
        match outcome {
            Ok(reached) => {
                if after.iter().all(finite_trs) {
                    for ((&i, a), b) in chain.iter().zip(&before).zip(&after) {
                        pose.skeletons[s].locals[i] = blend(a, b, c.influence.min(1.0));
                    }
                    stats.applied += 1;
                    if !reached {
                        stats.unreached.push(c.id);
                    }
                } else {
                    for (&i, a) in chain.iter().zip(&before) {
                        pose.skeletons[s].locals[i] = *a;
                    }
                    stats.problems.push((c.id, Problem::NonFinite));
                }
            }
            Err(p) => {
                for (&i, a) in chain.iter().zip(&before) {
                    pose.skeletons[s].locals[i] = *a;
                }
                stats.problems.push((c.id, p));
            }
        }
        st.recompute(pose, s);
    }
    crate::pose_driver::apply_driver_bones(scene, pose);
    stats
}

fn unit(v: Vec3) -> Result<Vec3, Problem> {
    normalize(v).ok_or(Problem::Degenerate)
}

/// Writes the solved pose into `pose`; returns whether the goal was reached.
fn solve(st: &mut State<'_>, pose: &mut ScenePose, c: &IrConstraint, s: usize, owner: usize, chain: &[usize]) -> Result<bool, Problem> {
    let sk = &st.scene.skeletons[s];
    let rest = sk.bones[owner].rest_local;
    let len = sk.bones[owner].length;
    let tpos = |st: &State<'_>, t: &Target| st.target_pos(t, s).ok_or(Problem::TargetMissing);
    match &c.kind {
        // Skipped by `apply_constraints` before solving.
        ConstraintKind::Spring { .. } => Ok(true),
        ConstraintKind::TwoBoneIk { target, pole } => {
            let t = tpos(st, target)?;
            let pole = pole.as_ref().map(|p| tpos(st, p)).transpose()?;
            // Stretch-to-length (roadmap feature 14): when the target is out
            // of reach, the owner bone stretches along its length (up to
            // `max` times the chain's rest total, optionally preserving
            // volume) instead of the target clamping. Only the owner scales:
            // scaling the root would shear the child's world decomposition.
            let key = |i: usize| BoneKey { skeleton: sk.id, bone: sk.bones[i].id };
            if let Some(e) = st.scene.rig.stretch.iter().find(|e| e.upper == key(chain[0]) && e.lower == key(owner)) {
                let (wu, wl) = (st.world[s][chain[0]], st.world[s][owner]);
                let (a, m) = (head(&wu), head(&wl));
                let l1 = length(sub(m, a));
                let l2 = length(sub(tail(&wl, sk.bones[owner].length), m));
                let raw = length(sub(t, a));
                let total = l1 + l2;
                if total > 1e-9 && raw > total + 1e-9 && l2 > 1e-9 {
                    // Reach with per = (raw - l1) / l2, clamped so the total
                    // stretch factor stays within `max`.
                    let per_max = (e.max.max(1.0) as f64 * total - l1) / l2;
                    let per = ((raw - l1) / l2).min(per_max).max(1.0);
                    let l = &mut pose.skeletons[s].locals[owner];
                    l.s[1] *= per;
                    if e.squash {
                        let inv = 1.0 / l.s[1].sqrt();
                        l.s[0] *= inv;
                        l.s[2] *= inv;
                    }
                    st.recompute(pose, s);
                }
            }
            let fk = (pose.skeletons[s].locals[chain[0]], pose.skeletons[s].locals[owner]);
            let reached = two_bone(st, pose, s, chain[0], owner, [0.0, len, 0.0], t, pole)?;
            let b = ik_fk_blend(st.scene, s, chain[0], owner);
            if b < 1.0 {
                let bb = b as f64;
                for (i, f) in [chain[0], owner].into_iter().zip([fk.0, fk.1]) {
                    let l = &mut pose.skeletons[s].locals[i];
                    l.t = add(scale(f.t, 1.0 - bb), scale(l.t, bb));
                    l.r = quat_slerp(f.r, l.r, bb);
                    l.s = add(scale(f.s, 1.0 - bb), scale(l.s, bb));
                }
            }
            Ok(reached)
        }
        ConstraintKind::Fabrik { target, iterations, tolerance, .. } => {
            let t = tpos(st, target)?;
            fabrik(st, pose, s, chain, len, t, *iterations, *tolerance)
        }
        ConstraintKind::Ccd { target, iterations, tolerance, .. } => {
            let t = tpos(st, target)?;
            let mut reached = false;
            for _ in 0..*iterations {
                for &b in chain.iter().rev() {
                    let w = st.world[s][b];
                    let e = tail(&st.world[s][owner], len);
                    let q = quat_from_to(sub(e, head(&w)), sub(t, head(&w)));
                    st.set_world(pose, s, b, &rotate_about(&w, q, head(&w)));
                }
                if length(sub(tail(&st.world[s][owner], len), t)) <= *tolerance {
                    reached = true;
                    break;
                }
            }
            Ok(reached)
        }
        ConstraintKind::Aim { target, aim_axis, up_axis, up_target } => {
            let w = st.world[s][owner];
            let h = head(&w);
            let dir = unit(sub(tpos(st, target)?, h))?;
            let r = Trs::from_mat4(&w).0.r;
            let q1 = quat_from_to(quat_rotate(r, unit(*aim_axis)?), dir);
            let want_up = match up_target {
                Some(u) => sub(tpos(st, u)?, h),
                None => vector(&st.skel_inv[s], [0.0, 1.0, 0.0]),
            };
            let cur_up = quat_rotate(q1, quat_rotate(r, *up_axis));
            let flat = |v: Vec3| normalize(sub(v, scale(dir, dot(v, dir))));
            let q = match (flat(cur_up), flat(want_up)) {
                (Some(a), Some(b)) => quat_mul(quat_from_axis_angle(dir, dot(cross(a, b), dir).atan2(dot(a, b))), q1),
                _ => q1, // up parallel to the aim: aim only
            };
            st.set_world(pose, s, owner, &rotate_about(&w, q, h));
            Ok(true)
        }
        ConstraintKind::EyeLookAt { target, cone } => {
            // Aim local +Z at the target, world +Y up as far as allowed...
            let w = st.world[s][owner];
            let h = head(&w);
            let dir = unit(sub(tpos(st, target)?, h))?;
            let r = Trs::from_mat4(&w).0.r;
            let q1 = quat_from_to(quat_rotate(r, [0.0, 0.0, 1.0]), dir);
            let want_up = vector(&st.skel_inv[s], [0.0, 1.0, 0.0]);
            let cur_up = quat_rotate(q1, quat_rotate(r, [0.0, 1.0, 0.0]));
            let flat = |v: Vec3| normalize(sub(v, scale(dir, dot(v, dir))));
            let q = match (flat(cur_up), flat(want_up)) {
                (Some(a), Some(b)) => quat_mul(quat_from_axis_angle(dir, dot(cross(a, b), dir).atan2(dot(a, b))), q1),
                _ => q1, // up parallel to the aim: aim only
            };
            // ...then clamp to the socket cone: the rotation from rest may
            // not exceed `cone` radians (a human eye is about 0.5 rad).
            let aimed = rotate_about(&w, q, h);
            let loc = st.local_for_world(s, owner, &aimed);
            let delta = quat_mul(quat_conj(rest.r), loc.r);
            let a = quat_angle(delta);
            let delta = if a > *cone && a > 1e-12 { quat_slerp(QUAT_IDENTITY, delta, cone.max(0.0) / a) } else { delta };
            pose.skeletons[s].locals[owner] = Trs { t: loc.t, r: quat_mul(rest.r, delta), s: loc.s };
            Ok(true)
        }
        ConstraintKind::CopyTransform { source, location, rotation, scale: copy_scale } => {
            let src = Trs::from_mat4(&st.target(source, s).ok_or(Problem::TargetMissing)?).0;
            let point = matches!(source, Target::Point { .. });
            let cur = Trs::from_mat4(&st.world[s][owner]).0;
            let new = Trs {
                t: if *location { src.t } else { cur.t },
                r: if *rotation && !point { src.r } else { cur.r },
                s: if *copy_scale && !point { src.s } else { cur.s },
            };
            st.set_world(pose, s, owner, &new.to_mat4());
            Ok(true)
        }
        ConstraintKind::LimitRotation { axes } => {
            let l = &mut pose.skeletons[s].locals[owner];
            let mut e = quat_to_euler_xyz(quat_mul(quat_conj(rest.r), l.r));
            for (v, r) in e.iter_mut().zip(axes) {
                if let Some(r) = r {
                    *v = r.clamp(*v);
                }
            }
            l.r = quat_mul(rest.r, quat_from_euler_xyz(e));
            Ok(true)
        }
        ConstraintKind::Distance { target, range } => {
            let t = tpos(st, target)?;
            let mut w = st.world[s][owner];
            let v = sub(head(&w), t);
            let d = length(v);
            if d < 1e-12 {
                return if range.min > 0.0 { Err(Problem::Degenerate) } else { Ok(true) };
            }
            let nd = range.clamp(d);
            let h = add(t, scale(v, nd / d));
            w[12..15].copy_from_slice(&h);
            st.set_world(pose, s, owner, &w);
            Ok(true)
        }
        ConstraintKind::Path { points, closed, offset, follow } => {
            let to_skel = |p: &[f64; 3]| mat4_transform_point(&st.skel_inv[s], *p);
            let pts: Vec<Vec3> = points.iter().map(to_skel).collect();
            let (p, tangent) = path_point(&pts, *closed, *offset).ok_or(Problem::Degenerate)?;
            let mut w = st.world[s][owner];
            if *follow {
                let y = vector(&w, [0.0, 1.0, 0.0]);
                w = rotate_about(&w, quat_from_to(y, tangent), head(&w));
            }
            w[12..15].copy_from_slice(&p);
            st.set_world(pose, s, owner, &w);
            Ok(true)
        }
        ConstraintKind::Hinge { axis, limits, .. } => {
            let a = unit(*axis)?;
            let l = &mut pose.skeletons[s].locals[owner];
            let (_, mut th) = quat_swing_twist(quat_mul(quat_conj(rest.r), l.r), a);
            if let Some(r) = limits {
                th = r.clamp(th);
            }
            l.r = quat_mul(rest.r, quat_from_axis_angle(a, th));
            l.t = rest.t;
            Ok(true)
        }
        ConstraintKind::Ball { swing_limit, twist, .. } => {
            let y = [0.0, 1.0, 0.0];
            let l = &mut pose.skeletons[s].locals[owner];
            let (mut swing, mut th) = quat_swing_twist(quat_mul(quat_conj(rest.r), l.r), y);
            if let Some(r) = twist {
                th = r.clamp(th);
            }
            if let Some(lim) = swing_limit {
                let a = quat_angle(swing);
                if a > *lim && a > 1e-12 {
                    swing = quat_slerp(QUAT_IDENTITY, swing, lim.max(0.0) / a);
                }
            }
            l.r = quat_mul(rest.r, quat_mul(swing, quat_from_axis_angle(y, th)));
            l.t = rest.t;
            Ok(true)
        }
        ConstraintKind::Slider { axis, limits, .. } => {
            let a = unit(*axis)?;
            let l = &mut pose.skeletons[s].locals[owner];
            let mut d = dot(sub(l.t, rest.t), a);
            if let Some(r) = limits {
                d = r.clamp(d);
            }
            l.t = add(rest.t, scale(a, d));
            l.r = rest.r;
            Ok(true)
        }
        ConstraintKind::Fixed => {
            pose.skeletons[s].locals[owner] = rest;
            Ok(true)
        }
        ConstraintKind::Driver { source, channel, ratio, offset, clamp } => {
            let v = match source {
                DriverSource::Attribute { name } => st.scene.rig.attribute(name).ok_or(Problem::TargetMissing)?.value,
                DriverSource::Bone { skeleton, bone, channel } => {
                    let ts = st.scene.skeletons.iter().position(|k| k.id == *skeleton).ok_or(Problem::TargetMissing)?;
                    let bi = st.scene.skeletons[ts].index_of(*bone).ok_or(Problem::TargetMissing)?;
                    read_channel(&pose.skeletons[ts].locals[bi], &st.scene.skeletons[ts].bones[bi].rest_local, *channel)
                }
            };
            let mut out = v * ratio + offset;
            if let Some(r) = clamp {
                out = r.clamp(out);
            }
            write_channel(&mut pose.skeletons[s].locals[owner], &rest, *channel, out);
            Ok(true)
        }
        ConstraintKind::ChildOf { spaces, offsets, active } => {
            let i = *active as usize;
            let (Some(space), Some(off)) = (spaces.get(i), offsets.get(i)) else { return Err(Problem::Degenerate) };
            let t = st.target(space, s).ok_or(Problem::TargetMissing)?;
            st.set_world(pose, s, owner, &mat4_mul(&t, &off.to_mat4()));
            Ok(true)
        }
    }
}

/// The IK/FK blend set for the chain (`upper`, `lower`) of skeleton `s`;
/// unset means 1 (pure IK).
fn ik_fk_blend(scene: &IrScene, s: usize, upper: usize, lower: usize) -> f32 {
    let Some(sk) = scene.skeletons.get(s) else { return 1.0 };
    let key = |i: usize| BoneKey { skeleton: sk.id, bone: sk.bones[i].id };
    scene.rig.ik_fk.iter().find(|e| e.upper == key(upper) && e.lower == key(lower)).map_or(1.0, |e| e.blend.clamp(0.0, 1.0))
}

/// The two-bone IK solver of [`ConstraintKind::TwoBoneIk`] on skeleton `s`
/// of `pose`, outside any constraint (foot locking, ADR-0071): turns `upper`
/// and then `lower` (a descendant of `upper`) so that the point `end` of
/// `lower` (in `lower`'s local frame; a constraint uses its tail, `[0, length,
/// 0]`) lands on `target`, bending towards `pole` (else the current knee).
/// `target` and `pole` are in the skeleton's space. Returns whether the
/// target was in reach (out of reach the chain points at it). A failure
/// leaves the pose unchanged.
#[allow(clippy::too_many_arguments)]
pub fn solve_two_bone(
    scene: &IrScene,
    pose: &mut ScenePose,
    s: usize,
    upper: usize,
    lower: usize,
    end: Vec3,
    target: Vec3,
    pole: Option<Vec3>,
) -> Result<bool, Problem> {
    let sk = scene.skeletons.get(s).ok_or(Problem::OwnerMissing)?;
    let descends = {
        let mut i = lower;
        loop {
            match usize::try_from(sk.bones.get(i).ok_or(Problem::OwnerMissing)?.parent_index).ok().filter(|&p| p < i) {
                Some(p) if p == upper => break true,
                Some(p) => i = p,
                None => break false,
            }
        }
    };
    if !descends || pose.skeletons.get(s).is_none_or(|p| p.locals.len() != sk.bones.len()) {
        return Err(Problem::OwnerMissing);
    }
    let before = (pose.skeletons[s].locals[upper], pose.skeletons[s].locals[lower]);
    let mut st = State::new(scene, pose);
    let out = two_bone(&mut st, pose, s, upper, lower, end, target, pole);
    let l = &pose.skeletons[s].locals;
    let out = match out {
        Ok(_) if !(finite_trs(&l[upper]) && finite_trs(&l[lower])) => Err(Problem::NonFinite),
        o => o,
    };
    if out.is_err() {
        (pose.skeletons[s].locals[upper], pose.skeletons[s].locals[lower]) = before;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn two_bone(st: &mut State<'_>, pose: &mut ScenePose, s: usize, upper: usize, lower: usize, end: Vec3, t: Vec3, pole: Option<Vec3>) -> Result<bool, Problem> {
    let wu = st.world[s][upper];
    let wl = st.world[s][lower];
    let (a, m, e) = (head(&wu), head(&wl), mat4_transform_point(&wl, end));
    let (l1, l2) = (length(sub(m, a)), length(sub(e, m)));
    if l1 < 1e-9 || l2 < 1e-9 {
        return Err(Problem::Degenerate);
    }
    let to_t = sub(t, a);
    let raw = length(to_t);
    let dir = unit(to_t)?;
    let (lo, hi) = ((l1 - l2).abs(), l1 + l2);
    let reached = raw >= lo - 1e-9 && raw <= hi + 1e-9;
    let d = raw.max(lo + 1e-9).min(hi * (1.0 - 1e-12));
    // Bend plane: towards the pole, else the current elbow, else the
    // upper bone's local +Z.
    let hint = pole.map_or(sub(m, a), |p| sub(p, a));
    let perp = |v: Vec3| normalize(sub(v, scale(dir, dot(v, dir))));
    let bend = perp(hint)
        .or_else(|| perp(vector(&wu, [0.0, 0.0, 1.0])))
        .or_else(|| perp([1.0, 0.0, 0.0]))
        .or_else(|| perp([0.0, 0.0, 1.0]))
        .ok_or(Problem::Degenerate)?;
    let cos_a = ((l1 * l1 + d * d - l2 * l2) / (2.0 * l1 * d)).clamp(-1.0, 1.0);
    let sin_a = (1.0 - cos_a * cos_a).max(0.0).sqrt();
    let elbow = add(a, add(scale(dir, l1 * cos_a), scale(bend, l1 * sin_a)));
    st.set_world(pose, s, upper, &rotate_about(&wu, quat_from_to(sub(m, a), sub(elbow, a)), a));
    let wl = st.world[s][lower];
    let (m2, e2) = (head(&wl), mat4_transform_point(&wl, end));
    let goal = add(a, scale(dir, d));
    st.set_world(pose, s, lower, &rotate_about(&wl, quat_from_to(sub(e2, m2), sub(goal, m2)), m2));
    Ok(reached)
}

#[allow(clippy::too_many_arguments)]
fn fabrik(st: &mut State<'_>, pose: &mut ScenePose, s: usize, chain: &[usize], len: f64, t: Vec3, iterations: u32, tol: f64) -> Result<bool, Problem> {
    let owner = *chain.last().ok_or(Problem::Degenerate)?;
    let n = chain.len();
    let mut p: Vec<Vec3> = chain.iter().map(|&b| head(&st.world[s][b])).collect();
    p.push(tail(&st.world[s][owner], len));
    let lens: Vec<f64> = p.windows(2).map(|w| length(sub(w[1], w[0]))).collect();
    if lens.iter().any(|&l| l < 1e-9) {
        return Err(Problem::Degenerate);
    }
    let root = p[0];
    let total: f64 = lens.iter().sum();
    let toward = |from: Vec3, to: Vec3, fallback: Vec3| normalize(sub(to, from)).unwrap_or(fallback);
    let reach_dir = unit(sub(t, root)).unwrap_or([0.0, 1.0, 0.0]);
    let mut reached = false;
    if length(sub(t, root)) >= total {
        for k in 0..n {
            p[k + 1] = add(p[k], scale(reach_dir, lens[k]));
        }
    } else {
        for _ in 0..iterations.max(1) {
            p[n] = t;
            for k in (0..n).rev() {
                p[k] = add(p[k + 1], scale(toward(p[k + 1], p[k], reach_dir), lens[k]));
            }
            p[0] = root;
            for k in 0..n {
                p[k + 1] = add(p[k], scale(toward(p[k], p[k + 1], reach_dir), lens[k]));
            }
            if length(sub(p[n], t)) <= tol {
                reached = true;
                break;
            }
        }
    }
    for k in 0..n {
        let w = st.world[s][chain[k]];
        let h = head(&w);
        let next = if k + 1 < n { head(&st.world[s][chain[k + 1]]) } else { tail(&st.world[s][owner], len) };
        st.set_world(pose, s, chain[k], &rotate_about(&w, quat_from_to(sub(next, h), sub(p[k + 1], h)), h));
    }
    Ok(reached)
}

/// Point and unit tangent on a polyline at normalised parameter `u`
/// (wrapped when closed, clamped otherwise).
pub fn path_point(pts: &[Vec3], closed: bool, u: f64) -> Option<(Vec3, Vec3)> {
    if pts.len() < 2 || !u.is_finite() {
        return None;
    }
    let mut segs: Vec<(Vec3, Vec3)> = pts.windows(2).map(|w| (w[0], w[1])).collect();
    if closed {
        segs.push((pts[pts.len() - 1], pts[0]));
    }
    let lens: Vec<f64> = segs.iter().map(|(a, b)| length(sub(*b, *a))).collect();
    let total: f64 = lens.iter().sum();
    if total < 1e-12 {
        return None;
    }
    let u = if closed { u.rem_euclid(1.0) } else { u.clamp(0.0, 1.0) };
    let mut d = u * total;
    for ((a, b), l) in segs.iter().zip(&lens) {
        if *l < 1e-12 {
            continue;
        }
        if d <= *l {
            let tan = scale(sub(*b, *a), 1.0 / l);
            return Some((add(*a, scale(tan, d)), tan));
        }
        d -= l;
    }
    let ((a, b), l) = segs.iter().zip(&lens).rev().find(|(_, l)| **l >= 1e-12)?;
    Some((*b, scale(sub(*b, *a), 1.0 / l)))
}

/// A pose channel relative to rest (see [`Channel`]).
pub fn read_channel(local: &Trs, rest: &Trs, ch: Channel) -> f64 {
    use Channel::*;
    match ch {
        TranslateX | TranslateY | TranslateZ => {
            let i = ch as usize;
            local.t[i] - rest.t[i]
        }
        RotateX | RotateY | RotateZ => quat_to_euler_xyz(quat_mul(quat_conj(rest.r), local.r))[ch as usize - 3],
        ScaleX | ScaleY | ScaleZ => {
            let i = ch as usize - 6;
            if rest.s[i].abs() > 1e-12 { local.s[i] / rest.s[i] } else { local.s[i] }
        }
    }
}

/// Set one channel relative to rest, keeping the others.
pub fn write_channel(local: &mut Trs, rest: &Trs, ch: Channel, v: f64) {
    use Channel::*;
    match ch {
        TranslateX | TranslateY | TranslateZ => {
            let i = ch as usize;
            local.t[i] = rest.t[i] + v;
        }
        RotateX | RotateY | RotateZ => {
            let mut e = quat_to_euler_xyz(quat_mul(quat_conj(rest.r), local.r));
            e[ch as usize - 3] = v;
            local.r = quat_mul(rest.r, quat_from_euler_xyz(e));
        }
        ScaleX | ScaleY | ScaleZ => {
            let i = ch as usize - 6;
            local.s[i] = rest.s[i] * v;
        }
    }
}
