//! Spring bones (ADR-0078 slice 1).
//!
//! Each spring bone's tail (and, with a translation limit, its head) is a
//! point mass in scene space, pulled toward where the animation puts it:
//!
//! `a = ω²(target − x) − 2ζω(v − v_target) + g`, with `ω = √(k/m)`.
//!
//! The parent's motion enters through the moving target, so the bone lags,
//! overshoots and settles when its parent accelerates or stops; damping acts
//! on the velocity relative to the target, so steady motion causes no lag.
//! Semi-implicit Euler with implicit damping (stable for any damping). After
//! each step the tail is put back at the bone's length from its head and
//! inside the rotation limit, and the velocity is taken from the positions,
//! so the constraint never adds energy. The result is written back as the
//! bone's local transform; children follow the simulated bone.

use bw_ir::{ConstraintKind, IrScene};
use bw_math::{IDENTITY, Mat4, QUAT_IDENTITY, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, mat4_transform_point, normalize, quat_from_axis_angle, quat_from_to, quat_rotate, quat_slerp, scale, sub};
use bw_rig_engine::{Pose, ScenePose, node_world_matrices, skeleton_node_world};

pub const STEPS_PER_SECOND: f64 = 240.0;
/// Seconds per simulation step.
pub const STEP: f64 = 1.0 / STEPS_PER_SECOND;
/// Shortest pre-roll: seconds a simulation settles on its first pose
/// before it is shown, so gravity droop is already there at the first
/// frame. The pre-roll is critically damped and lasts at least 8/ω (the
/// start-up swing left is under 0.3 %), at most [`MAX_PRE_ROLL`].
pub const PRE_ROLL: f64 = 1.0;
pub const MAX_PRE_ROLL: f64 = 10.0;
/// Most steps one [`SpringSim::advance`] catches up (10 s); a longer jump
/// forward starts over, as a jump backward does.
pub const MAX_CATCH_UP: i64 = 2400;
/// Highest natural frequency simulated (rad/s). Stiffer springs behave as
/// this one: ω·Δt ≤ 1 keeps the integration stable.
pub const MAX_OMEGA: f64 = STEPS_PER_SECOND;

/// The settings of one `spring` constraint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
    pub gravity: Vec3,
    pub rotation_limit: Option<f64>,
    pub translation_limit: Option<f64>,
}

impl SpringParams {
    pub fn from_kind(kind: &ConstraintKind) -> Option<Self> {
        match *kind {
            ConstraintKind::Spring { stiffness, damping, mass, gravity, rotation_limit, translation_limit } => {
                Some(Self { stiffness, damping, mass, gravity, rotation_limit, translation_limit })
            }
            _ => None,
        }
    }

    /// Natural frequency √(k/m) in rad/s, at most [`MAX_OMEGA`]. Invalid
    /// settings (which validation reports) give a still spring.
    pub fn omega(&self) -> f64 {
        let w = (self.stiffness / self.mass).sqrt();
        if w.is_finite() { w.clamp(0.0, MAX_OMEGA) } else { 0.0 }
    }

    fn damping_ratio(&self) -> f64 {
        if self.damping.is_finite() { self.damping.max(0.0) } else { 0.0 }
    }

    fn gravity(&self) -> Vec3 {
        if self.gravity.iter().all(|g| g.is_finite()) { self.gravity } else { [0.0; 3] }
    }

    fn free_head(&self) -> Option<f64> {
        self.translation_limit.filter(|l| l.is_finite() && *l > 0.0)
    }

    fn swing_limit(&self) -> Option<f64> {
        self.rotation_limit.filter(|l| l.is_finite() && *l >= 0.0)
    }
}

#[derive(Debug, Clone)]
struct Spring {
    skeleton: usize,
    bone: usize,
    length: f64,
    influence: f64,
    p: SpringParams,
    head: Vec3,
    tail: Vec3,
    target_head: Vec3,
    target_tail: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Put the masses on the target, at rest.
    Start,
    /// Advance one step toward the target.
    Step,
    /// A pre-roll step: as `Step`, critically damped at least.
    Settle,
    /// Apply the current state to a pose without advancing.
    Show,
}

/// The running state of every spring bone of a scene.
#[derive(Debug, Clone)]
pub struct SpringSim {
    springs: Vec<Spring>,
    /// `at[skeleton][bone]` = index into `springs`.
    at: Vec<Vec<Option<usize>>>,
    skel_world: Vec<Mat4>,
    /// Steps since time 0 of the state; `None` before the first advance.
    step: Option<i64>,
    /// Previous tail/head positions for the velocity of the last step.
    velocity: Vec<(Vec3, Vec3)>,
}

impl SpringSim {
    /// The enabled springs of `scene` (the first per bone, in list order).
    pub fn new(scene: &IrScene) -> Self {
        let nodes = node_world_matrices(scene);
        let skel_world = (0..scene.skeletons.len()).map(|s| skeleton_node_world(scene, s, &nodes)).collect();
        let mut at: Vec<Vec<Option<usize>>> = scene.skeletons.iter().map(|sk| vec![None; sk.bones.len()]).collect();
        let mut springs = Vec::new();
        for c in &scene.rig.constraints {
            let Some(p) = SpringParams::from_kind(&c.kind) else { continue };
            if !c.enabled || c.influence.is_nan() || c.influence <= 0.0 {
                continue;
            }
            let Some(s) = scene.skeletons.iter().position(|k| k.id == c.owner.skeleton) else { continue };
            let Some(b) = scene.skeletons[s].index_of(c.owner.bone) else { continue };
            if at[s][b].is_some() {
                continue;
            }
            at[s][b] = Some(springs.len());
            let length = scene.skeletons[s].bones[b].length;
            let length = if length.is_finite() && length > 1e-4 { length } else { 1e-4 };
            springs.push(Spring { skeleton: s, bone: b, length, influence: c.influence.min(1.0), p, head: [0.0; 3], tail: [0.0; 3], target_head: [0.0; 3], target_tail: [0.0; 3] });
        }
        let velocity = vec![([0.0; 3], [0.0; 3]); springs.len()];
        Self { springs, at, skel_world, step: None, velocity }
    }

    /// No spring to simulate.
    pub fn is_empty(&self) -> bool {
        self.springs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.springs.len()
    }

    /// `(skeleton index, bone index)` of each simulated bone.
    pub fn bones(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.springs.iter().map(|s| (s.skeleton, s.bone))
    }

    /// Start over at the next advance (time jumped, or the scene changed).
    pub fn reset(&mut self) {
        self.step = None;
    }

    /// Seconds of the current state, once started.
    pub fn time(&self) -> Option<f64> {
        self.step.map(|s| s as f64 * STEP)
    }

    /// Advance to time `t` and apply the springs to `pose` (the animated
    /// pose at `t`). `pose_at(τ)` gives the animated pose (clip, expression
    /// offsets, constraints) at any time τ; it is called once per step. The
    /// first advance, a jump backward and a jump forward of more than
    /// [`MAX_CATCH_UP`] steps start over at `t`, after the pre-roll.
    pub fn advance(&mut self, scene: &IrScene, t: f64, pose_at: &mut dyn FnMut(f64) -> ScenePose, pose: &mut ScenePose) {
        if self.springs.is_empty() {
            return;
        }
        let t = if t.is_finite() { t.max(0.0) } else { 0.0 };
        // The epsilon keeps t = k/30 on step 8k despite rounding.
        let target = (t * STEPS_PER_SECOND + 1e-6).floor() as i64;
        let restart = self.step.is_none_or(|s| target < s || target - s > MAX_CATCH_UP);
        if restart {
            self.start(scene, target, pose_at);
        }
        let from = self.step.unwrap_or(target);
        for k in from + 1..=target {
            let mut p = pose_at(k as f64 * STEP);
            self.pass(scene, &mut p, Mode::Step);
        }
        self.step = Some(target);
        self.pass(scene, pose, Mode::Show);
    }

    fn start(&mut self, scene: &IrScene, step: i64, pose_at: &mut dyn FnMut(f64) -> ScenePose) {
        let hold = pose_at(step as f64 * STEP);
        self.pass(scene, &mut hold.clone(), Mode::Start);
        let slowest = self.springs.iter().map(|s| s.p.omega()).fold(f64::INFINITY, f64::min);
        let seconds = if slowest > 0.0 { (8.0 / slowest).clamp(PRE_ROLL, MAX_PRE_ROLL) } else { PRE_ROLL };
        for _ in 0..(seconds * STEPS_PER_SECOND).ceil() as usize {
            self.pass(scene, &mut hold.clone(), Mode::Settle);
        }
        self.step = Some(step);
    }

    /// Walk the skeletons with springs in bone order (parents first), so a
    /// child's target follows its simulated parent.
    fn pass(&mut self, scene: &IrScene, pose: &mut ScenePose, mode: Mode) {
        pad(scene, pose);
        for (s, sk) in scene.skeletons.iter().enumerate() {
            if self.at[s].iter().all(Option::is_none) {
                continue;
            }
            let sw = self.skel_world[s];
            let locals = &mut pose.skeletons[s].locals;
            let mut world: Vec<Mat4> = Vec::with_capacity(sk.bones.len());
            for (i, b) in sk.bones.iter().enumerate() {
                let pw = usize::try_from(b.parent_index).ok().filter(|&p| p < i).map_or(IDENTITY, |p| world[p]);
                let mut w = mat4_mul(&pw, &locals[i].to_mat4());
                if let Some(j) = self.at[s][i] {
                    let sp = &mut self.springs[j];
                    let m = mat4_mul(&sw, &w);
                    let head_t = mat4_transform_point(&m, [0.0; 3]);
                    let tail_t = mat4_transform_point(&m, [0.0, sp.length, 0.0]);
                    match mode {
                        Mode::Start => {
                            sp.start(head_t, tail_t);
                            self.velocity[j] = ([0.0; 3], [0.0; 3]);
                        }
                        Mode::Step => self.velocity[j] = sp.step(head_t, tail_t, self.velocity[j], false),
                        Mode::Settle => self.velocity[j] = sp.step(head_t, tail_t, self.velocity[j], true),
                        Mode::Show => {}
                    }
                    let (head, tail) = sp.shown(head_t, tail_t);
                    let parent_scene = mat4_mul(&sw, &pw);
                    if let Some(local) = local_for(&parent_scene, &m, head_t, tail_t, head, tail) {
                        let new = blend(locals[i], local, sp.influence);
                        locals[i] = new;
                        w = mat4_mul(&pw, &new.to_mat4());
                    }
                }
                world.push(w);
            }
        }
    }
}

impl Spring {
    fn start(&mut self, head: Vec3, tail: Vec3) {
        self.head = head;
        self.tail = tail;
        self.target_head = head;
        self.target_tail = tail;
    }

    /// One step toward the targets; returns the new (tail, head) velocity.
    fn step(&mut self, head_t: Vec3, tail_t: Vec3, (tail_v, head_v): (Vec3, Vec3), settle: bool) -> (Vec3, Vec3) {
        let w = self.p.omega();
        let zeta = if settle { self.p.damping_ratio().max(1.0) } else { self.p.damping_ratio() };
        let c = 2.0 * zeta * w;
        let g = self.p.gravity();
        let target_tail_v = scale(sub(tail_t, self.target_tail), STEPS_PER_SECOND);
        let target_head_v = scale(sub(head_t, self.target_head), STEPS_PER_SECOND);
        // The pull is toward the target at the start of the step, where x
        // is: a target moving steadily is then followed without lead or lag.
        let (from_tail, from_head) = (self.target_tail, self.target_head);
        self.target_tail = tail_t;
        self.target_head = head_t;
        let head = match self.p.free_head() {
            Some(limit) => {
                let x = integrate(self.head, head_v, from_head, target_head_v, w, c, g);
                let d = sub(x, head_t);
                let l = length(d);
                if l > limit { add(head_t, scale(d, limit / l)) } else { x }
            }
            None => head_t,
        };
        let x = integrate(self.tail, tail_v, from_tail, target_tail_v, w, c, g);
        let tail = constrain(x, head, head_t, tail_t, self.p.swing_limit());
        let v = (scale(sub(tail, self.tail), STEPS_PER_SECOND), scale(sub(head, self.head), STEPS_PER_SECOND));
        self.head = head;
        self.tail = tail;
        v
    }

    /// Head and tail as shown over the animated head/tail of the pose at
    /// hand (which may be a little later than the state's step).
    fn shown(&self, head_t: Vec3, tail_t: Vec3) -> (Vec3, Vec3) {
        let head = match self.p.free_head() {
            Some(limit) => {
                let d = sub(self.head, head_t);
                let l = length(d);
                if l > limit { add(head_t, scale(d, limit / l)) } else { self.head }
            }
            None => head_t,
        };
        (head, constrain(self.tail, head, head_t, tail_t, self.p.swing_limit()))
    }
}

/// Semi-implicit Euler with implicit damping: the new velocity solves
/// `v' = v + Δt(ω²(x* − x) + g) − cΔt(v' − v*)`, `x*` the target where
/// `x` was sampled and `v*` the target's velocity over the step.
fn integrate(x: Vec3, v: Vec3, target: Vec3, target_v: Vec3, w: f64, c: f64, g: Vec3) -> Vec3 {
    let f = add(scale(sub(target, x), w * w), g);
    let v = scale(add(add(v, scale(f, STEP)), scale(target_v, c * STEP)), 1.0 / (1.0 + c * STEP));
    add(x, scale(v, STEP))
}

/// `x` moved to the bone's length from `head`, at most `limit` radians from
/// the animated direction.
fn constrain(x: Vec3, head: Vec3, head_t: Vec3, tail_t: Vec3, limit: Option<f64>) -> Vec3 {
    let bone = sub(tail_t, head_t);
    let len = length(bone);
    let Some(d_t) = normalize(bone) else { return x };
    let mut d = normalize(sub(x, head)).unwrap_or(d_t);
    if let Some(limit) = limit {
        let angle = dot(d, d_t).clamp(-1.0, 1.0).acos();
        if angle > limit {
            let axis = normalize(cross(d_t, d)).or_else(|| normalize(cross(d_t, [1.0, 0.0, 0.0]))).or_else(|| normalize(cross(d_t, [0.0, 0.0, 1.0]))).unwrap_or([1.0, 0.0, 0.0]);
            d = quat_rotate(quat_from_axis_angle(axis, limit), d_t);
        }
    }
    add(head, scale(d, len))
}

/// Local transform of a bone animated at scene matrix `m` (head `head_t`,
/// tail `tail_t`) when it is swung to `tail` and moved to `head`: the
/// smallest rotation of its direction (twist kept), then the head offset.
fn local_for(parent_scene: &Mat4, m: &Mat4, head_t: Vec3, tail_t: Vec3, head: Vec3, tail: Vec3) -> Option<Trs> {
    let d_t = normalize(sub(tail_t, head_t))?;
    let d = normalize(sub(tail, head))?;
    let rot = Trs { t: [0.0; 3], r: quat_from_to(d_t, d), s: [1.0; 3] }.to_mat4();
    let to_origin = Trs { t: scale(head_t, -1.0), r: QUAT_IDENTITY, s: [1.0; 3] }.to_mat4();
    let to_head = Trs { t: head, r: QUAT_IDENTITY, s: [1.0; 3] }.to_mat4();
    let moved = mat4_mul(&to_head, &mat4_mul(&rot, &mat4_mul(&to_origin, m)));
    let inv = mat4_inverse(parent_scene)?;
    let local = Trs::from_mat4(&mat4_mul(&inv, &moved)).0;
    (local.t.iter().chain(&local.r).all(|v| v.is_finite())).then_some(local)
}

fn blend(a: Trs, b: Trs, influence: f64) -> Trs {
    if influence >= 1.0 {
        return Trs { s: a.s, ..b };
    }
    Trs { t: add(a.t, scale(sub(b.t, a.t), influence)), r: quat_slerp(a.r, b.r, influence), s: a.s }
}

/// Rest poses where `pose` has fewer skeletons or bones (as the
/// constraint solver does).
fn pad(scene: &IrScene, pose: &mut ScenePose) {
    for (s, sk) in scene.skeletons.iter().enumerate() {
        if pose.skeletons.len() <= s {
            pose.skeletons.push(Pose::rest(sk));
        }
        let p = &mut pose.skeletons[s];
        for b in p.locals.len()..sk.bones.len() {
            p.locals.push(sk.bones[b].rest_local);
        }
    }
}
