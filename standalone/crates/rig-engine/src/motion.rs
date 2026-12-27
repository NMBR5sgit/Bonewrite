//! Procedural test motion (spec §6.3.4 "Deformation testing"): built-in
//! loops (Idle, Walk, Run, Jaw test, Wing flap, Tail sway, Wheel spin,
//! Hinge sweep, Twist/Bend stress, T/A-pose rest check) plus an A/T-pose
//! normaliser.
//!
//! Everything is driven by semantic data only — [`BoneRole`], [`BoneSide`]
//! and rest geometry — never by bone names, so it works on any skeleton:
//! bipeds, quadrupeds, hexapods, octopods, birds, snakes, vehicles.
//!
//! The output is a *preview*: [`sample`] returns a [`ScenePose`] of local
//! transforms (before constraints) plus rig-attribute overrides; the caller
//! runs [`apply_constraints`] on it (see [`evaluate`]). Nothing is written
//! into the IR and no `IrAnimationClip` is produced.
//!
//! # Conventions
//! * Skeleton frame = the skeleton's own space (canonical UISG: Y up,
//!   forward −Z, so a character's right is +X). Node transforms are ignored.
//! * A bone points along its local +Y (tail = head + Y · length).
//! * A motion rotates a bone by `delta` about one bone-local axis:
//!   `local.r = rest.r · delta`; translations are added to `rest.t` in the
//!   parent frame.
//! * Time maps to a cycle phase `u = frac(t · speed / period + phase_offset)`
//!   and every channel is a periodic function of `u`, so
//!   `sample(t) == sample(t + loop_period)` (as rotations; wheel angles
//!   wrap at ±π) and the result is bit-identical across runs.
//!
//! # Limits
//! Every sampled rotation is clamped before it is returned:
//! * [`IrBone::limits`](bw_ir::IrBone) bounds the angle about the axis the
//!   motion drives (radians);
//! * an enabled `Hinge` constraint retargets the drive onto the hinge axis
//!   and its limits intersect the bone limits (stress motions skip bones
//!   whose test axis is not the hinge axis);
//! * enabled `Ball` and `LimitRotation` constraints are applied exactly as
//!   the solver applies them;
//! * `Fixed` bones and rotation drives on `Slider` bones are skipped;
//!   `Slider` translations stay within the slider limits.
//!
//! # Gait grouping
//! Limb chains are maximal runs of `Limb`-role bones; a chain is a *leg*
//! when it points down (more than 10° below horizontal, so sprawling
//! spider and lizard legs count) and reaches the
//! ground (its lowest point is within 15 % of the longest chain of the
//! lowest limb point in that skeleton); other limb chains are *arms*.
//! Each leg's side comes from `BoneSide` (else the sign of its root's X:
//! +X = right). Legs of one side are ranked front to back by root Z (−Z is
//! front) and get phase `0.5 · ((rank + side) mod 2)` cycles (left = 0,
//! right = 1, centre legs alternate by rank). That one rule yields the
//! biped alternation, the quadruped trot (diagonal couplets in phase), the
//! hexapod tripod and the alternating octopod gait. Arms use the opposite
//! parity so they counter-swing the leg on their side.

use crate::constraints::{ConstraintStats, apply_constraints};
use crate::pose::{Pose, ScenePose};
use bw_ir::{BoneRole, BoneSide, Channel, ConstraintKind, DriverSource, IrBone, IrScene, IrSkeleton, Range, SkeletonId};
use bw_math::{
    Mat4, QUAT_IDENTITY, Quat, Trs, Vec3, cross, dot, length, mat4_transform_point, normalize, quat_angle, quat_canonical, quat_conj, quat_from_axis_angle,
    quat_from_euler_xyz, quat_from_to, quat_mul, quat_normalize, quat_rotate, quat_slerp, quat_swing_twist, quat_to_euler_xyz, scale, sub,
};
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_4, PI, TAU};

const X: Vec3 = [1.0, 0.0, 0.0];
const Y: Vec3 = [0.0, 1.0, 0.0];
const Z: Vec3 = [0.0, 0.0, 1.0];
/// A limb chain is leg-like when its direction's downward component
/// exceeds this (sin 10°).
const LEG_MIN_SLOPE_SIN: f64 = 0.173_648_177_666_930_3;

/// Built-in procedural test loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TestMotion {
    Idle,
    Walk,
    Run,
    JawTest,
    WingFlap,
    TailSway,
    WheelSpin,
    HingeSweep,
    Twist,
    Bend,
    /// T/A-pose check: the rest pose, with a report of limb angles.
    RestCheck,
}

impl TestMotion {
    pub const COUNT: usize = 11;
    pub const ALL: [TestMotion; Self::COUNT] = [
        Self::Idle,
        Self::Walk,
        Self::Run,
        Self::JawTest,
        Self::WingFlap,
        Self::TailSway,
        Self::WheelSpin,
        Self::HingeSweep,
        Self::Twist,
        Self::Bend,
        Self::RestCheck,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable machine id (CLI, MCP): snake case of the name.
    pub fn id(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Walk => "walk",
            Self::Run => "run",
            Self::JawTest => "jaw_test",
            Self::WingFlap => "wing_flap",
            Self::TailSway => "tail_sway",
            Self::WheelSpin => "wheel_spin",
            Self::HingeSweep => "hinge_sweep",
            Self::Twist => "twist",
            Self::Bend => "bend",
            Self::RestCheck => "rest_check",
        }
    }

    /// Inverse of [`TestMotion::id`] (ASCII case-insensitive; `-` = `_`).
    pub fn from_id(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        Self::ALL.into_iter().find(|m| m.id() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Walk => "Walk",
            Self::Run => "Run",
            Self::JawTest => "Jaw test",
            Self::WingFlap => "Wing flap",
            Self::TailSway => "Tail sway",
            Self::WheelSpin => "Wheel spin",
            Self::HingeSweep => "Hinge sweep",
            Self::Twist => "Twist stress",
            Self::Bend => "Bend stress",
            Self::RestCheck => "T/A-pose check",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Idle => "Subtle breathing: spine pitch, arm and wing sway, slow tail sway.",
            Self::Walk => "Walk cycle for any number of legs: alternating sides and rows (biped, trot, tripod), counter-swinging arms, spine and tail sway, root bob.",
            Self::Run => "Faster, larger gait than Walk with spine flexion and a stronger root bob.",
            Self::JawTest => "Opens and closes every Jaw bone.",
            Self::WingFlap => "Flaps every Wing chain up and down, tips lagging the roots.",
            Self::TailSway => "Travelling side-to-side wave along Spine and Tail chains (also slithers snakes).",
            Self::WheelSpin => "Spins every Wheel bone about its axle (hinge axis, else local X) and advances attribute-driven wheels.",
            Self::HingeSweep => "Sweeps Hinge/Piston bones and Hinge/Slider constraint owners through their limits.",
            Self::Twist => "Stress test: twists each deform bone in turn about its own axis (local Y).",
            Self::Bend => "Stress test: bends each deform bone in turn about its local X.",
            Self::RestCheck => "Shows the rest pose and reports whether arm chains are in T-pose (horizontal) or A-pose (45° down).",
        }
    }

    /// What a skeleton needs for this motion to drive anything.
    pub fn requirement(self) -> &'static str {
        match self {
            Self::Idle => "Spine, Tail, arm-like Limb or Wing bones",
            Self::Walk | Self::Run => "at least one Limb chain that reaches the ground (a leg)",
            Self::JawTest => "a Jaw bone",
            Self::WingFlap => "a Wing bone",
            Self::TailSway => "Spine or Tail bones",
            Self::WheelSpin => "a Wheel bone",
            Self::HingeSweep => "Hinge or Piston bones, or Hinge/Slider constraints",
            Self::Twist | Self::Bend => "deform bones",
            Self::RestCheck => "a skeleton with bones",
        }
    }

    /// Default loop length in seconds (for Twist/Bend: seconds per bone).
    pub const fn default_cycle_seconds(self) -> f64 {
        match self {
            Self::Idle => 4.0,
            Self::Walk => 1.2,
            Self::Run => 0.7,
            Self::JawTest => 2.0,
            Self::WingFlap => 0.8,
            Self::TailSway => 2.0,
            Self::WheelSpin => 2.0,
            Self::HingeSweep => 3.0,
            Self::Twist | Self::Bend => 1.0,
            Self::RestCheck => 1.0,
        }
    }
}

/// Playback and shape settings. Use [`MotionSettings::sanitized`] (done by
/// [`MotionPlan::new`]) to repair non-finite values.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionSettings {
    /// Time multiplier: 1 = real time, 0 = frozen at `phase_offset`,
    /// negative = backwards.
    pub speed: f64,
    /// Scale on every angle and offset, clamped to [0, 4].
    pub amplitude: f64,
    /// Loop length per motion in seconds (indexed by [`TestMotion::index`];
    /// Twist/Bend: seconds per bone).
    pub cycle_seconds: [f64; TestMotion::COUNT],
    /// Phase shift in cycles added to the time-derived phase.
    pub phase_offset: f64,
    /// Phase lag (cycles) per chain depth of travelling waves.
    pub travel_lag: f64,
    /// Whole wheel turns per WheelSpin cycle (negative reverses).
    pub wheel_revolutions: i32,
    /// Peak Twist/Bend stress angle in radians, clamped to [0, π].
    pub stress_angle: f64,
}

impl Default for MotionSettings {
    fn default() -> Self {
        Self {
            speed: 1.0,
            amplitude: 1.0,
            cycle_seconds: TestMotion::ALL.map(TestMotion::default_cycle_seconds),
            phase_offset: 0.0,
            travel_lag: 0.12,
            wheel_revolutions: 1,
            stress_angle: PI / 2.0,
        }
    }
}

impl MotionSettings {
    pub fn cycle(&self, m: TestMotion) -> f64 {
        self.cycle_seconds[m.index()]
    }

    pub fn set_cycle(&mut self, m: TestMotion, seconds: f64) {
        self.cycle_seconds[m.index()] = seconds;
    }

    /// A copy with every invalid value replaced, plus a note per repair.
    pub fn sanitized(&self) -> (Self, Vec<String>) {
        let d = Self::default();
        let mut notes = Vec::new();
        let mut s = self.clone();
        if !s.speed.is_finite() {
            notes.push(format!("speed {} is not finite; using {}", s.speed, d.speed));
            s.speed = d.speed;
        }
        if !s.amplitude.is_finite() {
            notes.push(format!("amplitude {} is not finite; using {}", s.amplitude, d.amplitude));
            s.amplitude = d.amplitude;
        } else if !(0.0..=4.0).contains(&s.amplitude) {
            let c = s.amplitude.clamp(0.0, 4.0);
            notes.push(format!("amplitude {} clamped to {c}", s.amplitude));
            s.amplitude = c;
        }
        for m in TestMotion::ALL {
            let c = s.cycle(m);
            if !c.is_finite() || c < 0.01 {
                notes.push(format!("{} cycle {c} s is invalid (needs >= 0.01 s); using {} s", m.name(), m.default_cycle_seconds()));
                s.set_cycle(m, m.default_cycle_seconds());
            }
        }
        if !s.phase_offset.is_finite() {
            notes.push("phase offset is not finite; using 0".into());
            s.phase_offset = 0.0;
        }
        if !s.travel_lag.is_finite() {
            notes.push(format!("travel lag is not finite; using {}", d.travel_lag));
            s.travel_lag = d.travel_lag;
        }
        if !s.stress_angle.is_finite() {
            notes.push("stress angle is not finite; using 90°".into());
            s.stress_angle = d.stress_angle;
        } else if !(0.0..=PI).contains(&s.stress_angle) {
            notes.push(format!("stress angle {} clamped to [0, π]", s.stress_angle));
            s.stress_angle = s.stress_angle.clamp(0.0, PI);
        }
        (s, notes)
    }
}

/// A periodic channel value as a function of the cycle phase `u` ∈ [0, 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wave {
    /// `bias + amp · sin(2π (freq · u + phase))`.
    Sine { bias: f64, amp: f64, freq: u32, phase: f64 },
    /// `amp · max(0, sin(2π (u + phase)))` (one-sided flexion).
    Flex { amp: f64, phase: f64 },
    /// `amp · (1 − cos 2πu) / 2`: from 0 to `amp` and back.
    Open { amp: f64 },
    /// `revolutions` whole turns per cycle, wrapped to [−π, π).
    Spin { revolutions: i32 },
    /// Active in slot `index` of `count` equal slots: `amp · sin(2π s)`
    /// over the slot's local phase `s`, 0 elsewhere.
    Slot { index: usize, count: usize, amp: f64 },
}

impl Wave {
    pub fn eval(&self, u: f64) -> f64 {
        match *self {
            Self::Sine { bias, amp, freq, phase } => bias + amp * (TAU * (f64::from(freq) * u + phase)).sin(),
            Self::Flex { amp, phase } => amp * (TAU * (u + phase)).sin().max(0.0),
            Self::Open { amp } => amp * 0.5 * (1.0 - (TAU * u).cos()),
            Self::Spin { revolutions } => wrap_pi(TAU * f64::from(revolutions) * u),
            Self::Slot { index, count, amp } => {
                if count == 0 {
                    return 0.0;
                }
                let x = u * count as f64;
                let k = x.floor();
                if k >= 0.0 && (k as usize) == index { amp * (TAU * (x - k)).sin() } else { 0.0 }
            }
        }
    }
}

/// Angle wrapped to [−π, π).
fn wrap_pi(a: f64) -> f64 {
    let w = (a + PI).rem_euclid(TAU) - PI;
    if w >= PI { w - TAU } else { w }
}

/// What a drive moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DriveChannel {
    /// Rotation about a unit bone-local axis.
    Rotate { axis: Vec3 },
    /// Translation along a unit parent-frame axis.
    Translate { axis: Vec3 },
}

/// One bone driven by a motion (also the "which bones does it drive"
/// report).
#[derive(Debug, Clone, PartialEq)]
pub struct DrivenBone {
    /// Index into `IrScene::skeletons`.
    pub skeleton: usize,
    /// Index into the skeleton's bones.
    pub bone: usize,
    pub bone_id: u32,
    pub name: String,
    pub channel: DriveChannel,
    pub wave: Wave,
    /// Multiplier on the wave (−1 when retargeted onto an opposed hinge axis).
    pub sign: f64,
    /// Clamp on the angle (radians) or distance (metres); bounds may be
    /// infinite.
    pub range: Option<Range>,
    /// Human-readable grouping ("leg L1 phase 0.5", "tail depth 3", ...).
    pub group: String,
}

/// Side used for gait parity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GaitSide {
    Left,
    Right,
    Center,
}

/// A classified limb chain with its gait phase.
#[derive(Debug, Clone, PartialEq)]
pub struct LimbGroup {
    pub skeleton: usize,
    /// Chain root bone index.
    pub root: usize,
    /// Chain bones (bone index, depth from the root), in bone order.
    pub members: Vec<(usize, usize)>,
    pub side: GaitSide,
    /// Front-to-back rank among chains of the same kind and side.
    pub rank: usize,
    /// Gait phase in cycles (0 or 0.5).
    pub phase: f64,
    /// Reaches the ground (leg) or not (arm).
    pub leg: bool,
}

/// Result of [`sample`].
#[derive(Debug, Clone, PartialEq)]
pub struct MotionSample {
    /// Local transforms per skeleton, before constraints.
    pub pose: ScenePose,
    /// Rig-attribute values to use while evaluating constraints.
    pub attributes: BTreeMap<String, f64>,
    /// Plan and sampling notes (repairs, skipped bones, applicability).
    pub notes: Vec<String>,
    /// Cycle phase in [0, 1) that was evaluated.
    pub phase: f64,
}

#[derive(Debug, Clone, Default)]
struct Lock {
    fixed: bool,
    slider: Option<(Vec3, Option<Range>)>,
    hinge: Option<(Vec3, Option<Range>)>,
    euler: Vec<[Option<Range>; 3]>,
    ball: Vec<(Option<f64>, Option<Range>)>,
}

/// Extra clamps applied to a drive's final quaternion.
#[derive(Debug, Clone, Default)]
struct QuatClamps {
    euler: Vec<[Option<Range>; 3]>,
    ball: Vec<(Option<f64>, Option<Range>)>,
}

/// Rig attribute advanced together with a wheel.
#[derive(Debug, Clone)]
struct AttrLink {
    name: String,
    drive: usize,
    /// Sign of the driver channel axis against the wheel axis.
    channel_sign: f64,
    ratio: f64,
    offset: f64,
    range: Option<Range>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AxisMode {
    /// Move onto a hinge axis when the bone is hinged.
    Retarget,
    /// Skip the bone when its hinge axis is not the test axis.
    Strict,
}

/// Sanitised range: NaN bounds become unbounded; `None` when invalid.
fn sane_range(min: f64, max: f64) -> Option<Range> {
    let lo = if min.is_nan() { f64::NEG_INFINITY } else { min };
    let hi = if max.is_nan() { f64::INFINITY } else { max };
    (lo <= hi).then_some(Range { min: lo, max: hi })
}

fn opt_range(r: &Option<Range>) -> Option<Range> {
    r.and_then(|r| sane_range(r.min, r.max))
}

/// Intersection; `Err` when the ranges do not overlap.
fn intersect(a: Option<Range>, b: Option<Range>) -> Result<Option<Range>, ()> {
    match (a, b) {
        (None, x) | (x, None) => Ok(x),
        (Some(a), Some(b)) => {
            let r = Range { min: a.min.max(b.min), max: a.max.min(b.max) };
            if r.min <= r.max { Ok(Some(r)) } else { Err(()) }
        }
    }
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

/// Per-skeleton analysis in the rest pose.
struct Skel<'a> {
    sk: &'a IrSkeleton,
    si: usize,
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    world: Vec<Mat4>,
    wrot: Vec<Quat>,
    locks: Vec<Lock>,
}

impl<'a> Skel<'a> {
    fn new(scene: &'a IrScene, si: usize) -> Self {
        let sk = &scene.skeletons[si];
        let n = sk.bones.len();
        let parent: Vec<Option<usize>> = sk.bones.iter().enumerate().map(|(i, b)| usize::try_from(b.parent_index).ok().filter(|&p| p < i)).collect();
        let mut children = vec![Vec::new(); n];
        for (i, p) in parent.iter().enumerate() {
            if let Some(p) = *p {
                children[p].push(i);
            }
        }
        let world = Pose::rest(sk).world(sk);
        let wrot = world.iter().map(|m| quat_normalize(Trs::from_mat4(m).0.r).unwrap_or(QUAT_IDENTITY)).collect();
        let mut locks = vec![Lock::default(); n];
        for c in &scene.rig.constraints {
            if !c.enabled || c.influence.is_nan() || c.influence <= 0.0 || c.owner.skeleton != sk.id {
                continue;
            }
            let Some(b) = sk.index_of(c.owner.bone) else { continue };
            let l = &mut locks[b];
            match &c.kind {
                ConstraintKind::Fixed => l.fixed = true,
                ConstraintKind::Hinge { axis, limits, .. } => {
                    if let (Some(a), None) = (normalize(*axis), l.hinge) {
                        l.hinge = Some((a, opt_range(limits)));
                    }
                }
                ConstraintKind::Slider { axis, limits, .. } => {
                    if let (Some(a), None) = (normalize(*axis), l.slider) {
                        l.slider = Some((a, opt_range(limits)));
                    }
                }
                ConstraintKind::LimitRotation { axes } => l.euler.push(axes.map(|r| opt_range(&r))),
                ConstraintKind::Ball { swing_limit, twist, .. } => l.ball.push((swing_limit.filter(|v| !v.is_nan()), opt_range(twist))),
                _ => {}
            }
        }
        Self { sk, si, parent, children, world, wrot, locks }
    }

    fn bone(&self, i: usize) -> &IrBone {
        &self.sk.bones[i]
    }

    fn head(&self, i: usize) -> Vec3 {
        head_of(&self.world[i])
    }

    fn tail(&self, i: usize) -> Vec3 {
        let l = self.bone(i).length;
        mat4_transform_point(&self.world[i], [0.0, if l.is_finite() { l } else { 0.0 }, 0.0])
    }

    /// Unit skeleton-frame direction of the bone's +Y.
    fn dir(&self, i: usize) -> Vec3 {
        let m = &self.world[i];
        normalize([m[4], m[5], m[6]]).unwrap_or(Y)
    }

    /// A skeleton-frame direction in bone `i`'s local frame.
    fn to_local(&self, i: usize, v: Vec3) -> Vec3 {
        normalize(quat_rotate(quat_conj(self.wrot[i]), v)).unwrap_or(X)
    }

    /// A skeleton-frame direction in bone `i`'s parent frame.
    fn to_parent(&self, i: usize, v: Vec3) -> Vec3 {
        match self.parent[i] {
            Some(p) => normalize(quat_rotate(quat_conj(self.wrot[p]), v)).unwrap_or(v),
            None => v,
        }
    }

    /// Maximal runs of `role` bones: (root, members with depth), in bone order.
    fn chains(&self, role: BoneRole) -> Vec<(usize, Vec<(usize, usize)>)> {
        let mut out = Vec::new();
        for (i, b) in self.sk.bones.iter().enumerate() {
            if b.role != role || self.parent[i].is_some_and(|p| self.bone(p).role == role) {
                continue;
            }
            let mut members = Vec::new();
            let mut stack = vec![(i, 0usize)];
            while let Some((b, d)) = stack.pop() {
                members.push((b, d));
                for &c in self.children[b].iter().rev() {
                    if self.bone(c).role == role {
                        stack.push((c, d + 1));
                    }
                }
            }
            members.sort_unstable();
            out.push((i, members));
        }
        out
    }

    /// Number of ancestors whose role is Spine or Tail (travelling-wave depth).
    fn axial_depth(&self, i: usize) -> usize {
        let mut d = 0;
        let mut cur = self.parent[i];
        while let Some(p) = cur {
            if matches!(self.bone(p).role, BoneRole::Spine | BoneRole::Tail) {
                d += 1;
            }
            cur = self.parent[p];
        }
        d
    }

    /// Limb chains classified into legs and arms with gait phases.
    fn limb_groups(&self) -> Vec<LimbGroup> {
        struct Raw {
            root: usize,
            members: Vec<(usize, usize)>,
            low: f64,
            extent: f64,
            dir: Vec3,
            side: GaitSide,
            z: f64,
        }
        let mut raw = Vec::new();
        for (root, members) in self.chains(BoneRole::Limb) {
            let h0 = self.head(root);
            let mut low = h0[1];
            let mut far = (0.0, self.tail(root));
            let mut extent = 0.0;
            for &(b, _) in &members {
                let (h, t) = (self.head(b), self.tail(b));
                low = low.min(h[1]).min(t[1]);
                let l = self.bone(b).length;
                if l.is_finite() {
                    extent += l.abs();
                }
                let d = length(sub(t, h0));
                if d > far.0 {
                    far = (d, t);
                }
            }
            let dir = normalize(sub(far.1, h0)).unwrap_or_else(|| self.dir(root));
            let eps = 1e-6 * extent.max(1e-3);
            let side = match self.bone(root).side {
                BoneSide::Left => GaitSide::Left,
                BoneSide::Right => GaitSide::Right,
                _ if h0[0] > eps => GaitSide::Right,
                _ if h0[0] < -eps => GaitSide::Left,
                _ => GaitSide::Center,
            };
            raw.push(Raw { root, members, low, extent, dir, side, z: h0[2] });
        }
        let ground = raw.iter().map(|r| r.low).fold(f64::INFINITY, f64::min);
        let tol = 0.15 * raw.iter().map(|r| r.extent).fold(0.0, f64::max).max(1e-6);
        // sin 10°: sprawling arthropod legs slope only ~20-25° down.
        let is_leg: Vec<bool> = raw.iter().map(|r| r.dir[1] < -LEG_MIN_SLOPE_SIN && r.low <= ground + tol).collect();
        let mut out = Vec::with_capacity(raw.len());
        for (k, r) in raw.iter().enumerate() {
            let rank = raw
                .iter()
                .enumerate()
                .filter(|&(j, o)| is_leg[j] == is_leg[k] && o.side == r.side && (o.z < r.z || (o.z == r.z && o.root < r.root)))
                .count();
            let side_bit = match r.side {
                GaitSide::Left | GaitSide::Center => 0,
                GaitSide::Right => 1,
            };
            let arm_bit = usize::from(!is_leg[k]);
            let phase = 0.5 * ((rank + side_bit + arm_bit) % 2) as f64;
            out.push(LimbGroup { skeleton: self.si, root: r.root, members: r.members.clone(), side: r.side, rank, phase, leg: is_leg[k] });
        }
        out
    }
}

/// Side-to-side sway axis for a bone pointing along `d`: vertical, unless
/// the bone itself is near-vertical (then forward/back, Z).
fn sway_axis(d: Vec3) -> Vec3 {
    if dot(d, Y).abs() > 0.9 { Z } else { Y }
}

/// Forward/back swing axis: lateral X, unless the bone is near-lateral.
fn swing_axis(d: Vec3) -> Vec3 {
    if dot(d, X).abs() > 0.9 { Y } else { X }
}

/// Precomputed drives of one motion on one scene; sample it many times.
#[derive(Debug, Clone)]
pub struct MotionPlan<'a> {
    scene: &'a IrScene,
    pub motion: TestMotion,
    pub settings: MotionSettings,
    /// Driven bones, at most one drive per bone.
    pub drives: Vec<DrivenBone>,
    /// Limb chains with gait phases (all skeletons).
    pub limbs: Vec<LimbGroup>,
    /// Notes from planning (repairs, skipped bones, applicability).
    pub notes: Vec<String>,
    /// Cycle length in seconds of scaled time (Twist/Bend: per-bone cycle ×
    /// bone count).
    pub period: f64,
    clamps: Vec<QuatClamps>,
    attr_links: Vec<AttrLink>,
}

struct Builder<'s> {
    drives: Vec<DrivenBone>,
    clamps: Vec<QuatClamps>,
    claimed: Vec<Vec<bool>>,
    notes: &'s mut Vec<String>,
}

impl Builder<'_> {
    fn claim(&mut self, sk: &Skel<'_>, b: usize) -> bool {
        let c = &mut self.claimed[sk.si][b];
        if *c {
            return false;
        }
        if sk.locks[b].fixed {
            self.notes.push(format!("bone '{}' has a Fixed constraint; left at rest", sk.bone(b).name));
            *c = true;
            return false;
        }
        true
    }

    fn rotate(&mut self, sk: &Skel<'_>, b: usize, axis: Vec3, wave: Wave, mode: AxisMode, group: String) {
        if !self.claim(sk, b) {
            return;
        }
        let bone = sk.bone(b);
        let lock = &sk.locks[b];
        if lock.slider.is_some() {
            self.notes.push(format!("bone '{}' is a Slider; rotation test skipped", bone.name));
            return;
        }
        let mut axis = normalize(axis).unwrap_or(X);
        let mut sign = 1.0;
        let mut range = match bone.limits {
            Some(l) => match sane_range(l.lower, l.upper) {
                Some(r) => Some(r),
                None => {
                    self.notes.push(format!("bone '{}' has invalid joint limits (lower > upper); ignored", bone.name));
                    None
                }
            },
            None => None,
        };
        if let Some((h, hl)) = lock.hinge {
            let d = dot(axis, h);
            if d.abs() < 0.999 && mode == AxisMode::Strict {
                self.notes.push(format!("bone '{}' is hinged about another axis; skipped", bone.name));
                return;
            }
            sign = if d < 0.0 { -1.0 } else { 1.0 };
            axis = h;
            match intersect(range, hl) {
                Ok(r) => range = r,
                Err(()) => {
                    self.notes.push(format!("bone '{}': joint limits and hinge limits do not overlap; left at rest", bone.name));
                    return;
                }
            }
        }
        self.claimed[sk.si][b] = true;
        self.drives.push(DrivenBone { skeleton: sk.si, bone: b, bone_id: bone.id, name: bone.name.clone(), channel: DriveChannel::Rotate { axis }, wave, sign, range, group });
        self.clamps.push(QuatClamps { euler: lock.euler.clone(), ball: lock.ball.clone() });
    }

    fn translate(&mut self, sk: &Skel<'_>, b: usize, axis: Vec3, wave: Wave, range: Option<Range>, group: String) {
        if !self.claim(sk, b) {
            return;
        }
        let bone = sk.bone(b);
        self.claimed[sk.si][b] = true;
        self.drives.push(DrivenBone {
            skeleton: sk.si,
            bone: b,
            bone_id: bone.id,
            name: bone.name.clone(),
            channel: DriveChannel::Translate { axis: normalize(axis).unwrap_or(Y) },
            wave,
            sign: 1.0,
            range,
            group,
        });
        self.clamps.push(QuatClamps::default());
    }
}

fn deg(d: f64) -> f64 {
    d.to_radians()
}

impl<'a> MotionPlan<'a> {
    pub fn new(scene: &'a IrScene, motion: TestMotion, settings: &MotionSettings) -> Self {
        let (settings, mut notes) = settings.sanitized();
        let skels: Vec<Skel<'_>> = (0..scene.skeletons.len()).map(|s| Skel::new(scene, s)).collect();
        let limbs: Vec<LimbGroup> = skels.iter().flat_map(Skel::limb_groups).collect();
        let mut b = Builder { drives: Vec::new(), clamps: Vec::new(), claimed: skels.iter().map(|s| vec![false; s.sk.bones.len()]).collect(), notes: &mut notes };
        let amp = settings.amplitude;
        let lag = settings.travel_lag;
        let mut slots = 1usize;
        match motion {
            TestMotion::Walk | TestMotion::Run => {
                let run = motion == TestMotion::Run;
                let (hip, knee, ankle, arm, elbow) = if run { (40.0, 70.0, 15.0, 30.0, 15.0) } else { (25.0, 40.0, 10.0, 15.0, 0.0) };
                let any_leg = limbs.iter().any(|l| l.leg);
                if any_leg {
                    for sk in &skels {
                        let mine: Vec<&LimbGroup> = limbs.iter().filter(|l| l.skeleton == sk.si).collect();
                        let legs: Vec<&&LimbGroup> = mine.iter().filter(|l| l.leg).collect();
                        for g in &mine {
                            let tag = format!("{} {:?}{} phase {}", if g.leg { "leg" } else { "arm" }, g.side, g.rank + 1, g.phase);
                            for &(m, depth) in &g.members {
                                let axis = sk.to_local(m, swing_axis(sk.dir(g.root)));
                                let wave = match (g.leg, depth) {
                                    (true, 0) => Wave::Sine { bias: 0.0, amp: deg(hip) * amp, freq: 1, phase: g.phase },
                                    (true, 1) => Wave::Flex { amp: -deg(knee) * amp, phase: g.phase + 0.25 },
                                    (true, _) => Wave::Sine { bias: 0.0, amp: deg(ankle) * amp, freq: 1, phase: g.phase - 0.25 },
                                    (false, 0) => Wave::Sine { bias: 0.0, amp: deg(arm) * amp, freq: 1, phase: g.phase },
                                    (false, 1) if elbow > 0.0 => Wave::Flex { amp: -deg(elbow) * amp, phase: g.phase },
                                    (false, _) => continue,
                                };
                                b.rotate(sk, m, axis, wave, AxisMode::Retarget, format!("{tag} depth {depth}"));
                            }
                        }
                        for (root, members) in [sk.chains(BoneRole::Spine), sk.chains(BoneRole::Tail)].concat() {
                            let tail = sk.bone(root).role == BoneRole::Tail;
                            for (m, _) in members {
                                let depth = sk.axial_depth(m);
                                let phase = -(depth as f64) * lag;
                                let (axis, wave) = if tail {
                                    (sway_axis(sk.dir(m)), Wave::Sine { bias: 0.0, amp: deg(if run { 15.0 } else { 10.0 }) * amp, freq: 1, phase })
                                } else if run {
                                    (swing_axis(sk.dir(m)), Wave::Sine { bias: 0.0, amp: deg(4.0) * amp, freq: 2, phase })
                                } else {
                                    (sway_axis(sk.dir(m)), Wave::Sine { bias: 0.0, amp: deg(3.0) * amp, freq: 1, phase })
                                };
                                b.rotate(sk, m, sk.to_local(m, axis), wave, AxisMode::Retarget, format!("{} depth {depth}", if tail { "tail" } else { "spine" }));
                            }
                        }
                        if !legs.is_empty() {
                            let mean = legs.iter().map(|g| g.members.iter().map(|&(m, _)| sk.bone(m).length.abs()).filter(|l| l.is_finite()).sum::<f64>()).sum::<f64>() / legs.len() as f64;
                            let bob = mean * if run { 0.05 } else { 0.02 } * amp;
                            for (root, _) in sk.chains(BoneRole::Root) {
                                if sk.locks[root].slider.is_some() {
                                    continue;
                                }
                                b.translate(sk, root, sk.to_parent(root, Y), Wave::Sine { bias: 0.0, amp: bob, freq: 2, phase: 0.25 }, None, "root bob".into());
                            }
                        }
                    }
                }
            }
            TestMotion::Idle => {
                for sk in &skels {
                    for (root, members) in [sk.chains(BoneRole::Spine), sk.chains(BoneRole::Tail)].concat() {
                        let tail = sk.bone(root).role == BoneRole::Tail;
                        for (m, _) in members {
                            let depth = sk.axial_depth(m);
                            let phase = -(depth as f64) * lag;
                            let (axis, a) = if tail { (sway_axis(sk.dir(m)), 6.0) } else { (swing_axis(sk.dir(m)), 1.5) };
                            let wave = Wave::Sine { bias: 0.0, amp: deg(a) * amp, freq: 1, phase };
                            b.rotate(sk, m, sk.to_local(m, axis), wave, AxisMode::Retarget, format!("{} breathe depth {depth}", if tail { "tail" } else { "spine" }));
                        }
                    }
                    for g in limbs.iter().filter(|l| l.skeleton == sk.si && !l.leg) {
                        let wave = Wave::Sine { bias: 0.0, amp: deg(2.0) * amp, freq: 1, phase: g.phase };
                        b.rotate(sk, g.root, sk.to_local(g.root, swing_axis(sk.dir(g.root))), wave, AxisMode::Retarget, "arm idle".into());
                    }
                    for (root, _) in sk.chains(BoneRole::Wing) {
                        let wave = Wave::Sine { bias: 0.0, amp: deg(3.0) * amp, freq: 1, phase: 0.0 };
                        b.rotate(sk, root, sk.to_local(root, flap_axis(sk.dir(root))), wave, AxisMode::Retarget, "wing idle".into());
                    }
                }
            }
            TestMotion::JawTest => {
                for sk in &skels {
                    for (root, members) in sk.chains(BoneRole::Jaw) {
                        let d = sk.dir(root);
                        let axis = normalize(cross(Y, d)).unwrap_or(X);
                        for (m, _) in members {
                            b.rotate(sk, m, sk.to_local(m, axis), Wave::Open { amp: deg(25.0) * amp }, AxisMode::Retarget, "jaw open".into());
                        }
                    }
                }
            }
            TestMotion::WingFlap => {
                for sk in &skels {
                    for (root, members) in sk.chains(BoneRole::Wing) {
                        let axis = flap_axis(sk.dir(root));
                        for (m, depth) in members {
                            let a = if depth == 0 { 40.0 } else { 20.0 };
                            let wave = Wave::Sine { bias: 0.0, amp: deg(a) * amp, freq: 1, phase: -(depth as f64) * lag };
                            b.rotate(sk, m, sk.to_local(m, axis), wave, AxisMode::Retarget, format!("wing depth {depth}"));
                        }
                    }
                }
            }
            TestMotion::TailSway => {
                for sk in &skels {
                    for (root, members) in [sk.chains(BoneRole::Spine), sk.chains(BoneRole::Tail)].concat() {
                        let tail = sk.bone(root).role == BoneRole::Tail;
                        for (m, _) in members {
                            let depth = sk.axial_depth(m);
                            let wave = Wave::Sine { bias: 0.0, amp: deg(if tail { 20.0 } else { 8.0 }) * amp, freq: 1, phase: -(depth as f64) * lag };
                            b.rotate(sk, m, sk.to_local(m, sway_axis(sk.dir(m))), wave, AxisMode::Retarget, format!("{} wave depth {depth}", if tail { "tail" } else { "spine" }));
                        }
                    }
                }
            }
            TestMotion::WheelSpin => {
                for sk in &skels {
                    for i in 0..sk.sk.bones.len() {
                        if sk.bone(i).role != BoneRole::Wheel {
                            continue;
                        }
                        let axis = sk.locks[i].hinge.map_or(X, |h| h.0);
                        let before = b.drives.len();
                        b.rotate(sk, i, axis, Wave::Spin { revolutions: settings.wheel_revolutions }, AxisMode::Retarget, "wheel".into());
                        if let Some(d) = b.drives.get(before)
                            && d.range.is_some_and(|r| r.min > -PI || r.max < PI)
                        {
                            b.notes.push(format!("wheel '{}' has rotation limits; the spin is clamped", d.name));
                        }
                    }
                }
            }
            TestMotion::HingeSweep => {
                for sk in &skels {
                    for i in 0..sk.sk.bones.len() {
                        let bone = sk.bone(i);
                        let lock = &sk.locks[i];
                        if bone.role == BoneRole::Wheel {
                            continue;
                        }
                        let len = if bone.length.is_finite() && bone.length.abs() > 1e-9 { bone.length.abs() } else { 0.1 };
                        if let Some((axis, lim)) = lock.slider {
                            b.translate(sk, i, axis, sweep(lim, 0.25 * len * amp, amp), lim, "slider sweep".into());
                        } else if bone.role == BoneRole::Piston {
                            let axis = quat_rotate(bone.rest_local.r, Y);
                            b.translate(sk, i, axis, Wave::Open { amp: 0.5 * len * amp }, None, "piston stroke".into());
                        } else if bone.role == BoneRole::Hinge || lock.hinge.is_some() {
                            let axis = lock.hinge.map_or(X, |h| h.0);
                            // Conflicting limits are reported (and the bone skipped) by `rotate`.
                            let lim = intersect(bone.limits.and_then(|l| sane_range(l.lower, l.upper)), lock.hinge.and_then(|h| h.1)).ok().flatten();
                            b.rotate(sk, i, axis, sweep(lim, deg(45.0) * amp, amp), AxisMode::Retarget, "hinge sweep".into());
                        }
                    }
                }
            }
            TestMotion::Twist | TestMotion::Bend => {
                let axis = if motion == TestMotion::Twist { Y } else { X };
                let deform: Vec<(usize, usize)> = skels.iter().flat_map(|sk| (0..sk.sk.bones.len()).filter(|&i| sk.bone(i).deform).map(move |i| (sk.si, i))).collect();
                slots = deform.len().max(1);
                let peak = (settings.stress_angle * amp).min(PI);
                for (index, &(s, i)) in deform.iter().enumerate() {
                    let wave = Wave::Slot { index, count: deform.len(), amp: peak };
                    b.rotate(&skels[s], i, axis, wave, AxisMode::Strict, format!("stress slot {}/{}", index + 1, deform.len()));
                }
            }
            TestMotion::RestCheck => {
                for c in rest_pose_check(scene) {
                    b.notes.push(format!(
                        "limb '{}' ({:?}) is {:.1}° below horizontal: {}",
                        scene.skeletons[c.skeleton].bones[c.bone].name,
                        c.side,
                        c.degrees_below_horizontal,
                        match c.kind {
                            RestKind::TPose => "T-pose",
                            RestKind::APose => "A-pose",
                            RestKind::Other => "neither T nor A",
                        }
                    ));
                }
            }
        }
        let Builder { drives, clamps, .. } = b;
        let applicable = if motion == TestMotion::RestCheck { scene.skeletons.iter().any(|s| !s.bones.is_empty()) } else { !drives.is_empty() };
        if !applicable {
            notes.push(format!("{} is not applicable: needs {}", motion.name(), motion.requirement()));
        }
        let attr_links = if motion == TestMotion::WheelSpin { wheel_attr_links(scene, &drives, &mut notes) } else { Vec::new() };
        let period = settings.cycle(motion) * slots as f64;
        Self { scene, motion, settings, drives, limbs, notes, period, clamps, attr_links }
    }

    /// Does this motion drive anything (RestCheck: is there a skeleton)?
    pub fn applicable(&self) -> bool {
        if self.motion == TestMotion::RestCheck { self.scene.skeletons.iter().any(|s| !s.bones.is_empty()) } else { !self.drives.is_empty() }
    }

    /// Seconds of real time per loop (`period / |speed|`; infinite when
    /// speed is 0).
    pub fn loop_period(&self) -> f64 {
        if self.settings.speed == 0.0 { f64::INFINITY } else { self.period / self.settings.speed.abs() }
    }

    /// Cycle phase in [0, 1) at `t_seconds`; non-finite time counts as 0.
    pub fn phase_at(&self, t_seconds: f64) -> (f64, Option<String>) {
        let (t, note) = if t_seconds.is_finite() { (t_seconds, None) } else { (0.0, Some(format!("time {t_seconds} is not finite; treated as 0"))) };
        let mut tau = t * self.settings.speed / self.period + self.settings.phase_offset;
        let mut note = note;
        if !tau.is_finite() {
            note = Some("time is out of range; treated as 0".into());
            tau = self.settings.phase_offset;
        }
        let u = tau.rem_euclid(1.0);
        (if (0.0..1.0).contains(&u) { u } else { 0.0 }, note)
    }

    pub fn sample(&self, t_seconds: f64) -> MotionSample {
        let (u, note) = self.phase_at(t_seconds);
        let mut notes = self.notes.clone();
        notes.extend(note);
        let mut pose = ScenePose::rest(self.scene);
        let mut values = vec![0.0; self.drives.len()];
        for (k, (d, c)) in self.drives.iter().zip(&self.clamps).enumerate() {
            let Some(local) = pose.skeletons.get_mut(d.skeleton).and_then(|p| p.locals.get_mut(d.bone)) else { continue };
            let rest = self.scene.skeletons[d.skeleton].bones[d.bone].rest_local;
            let mut v = d.sign * d.wave.eval(u);
            if let Some(r) = d.range {
                v = r.clamp(v);
            }
            if !v.is_finite() {
                v = 0.0;
            }
            values[k] = v;
            match d.channel {
                DriveChannel::Rotate { axis } => {
                    let q = clamp_quat(quat_from_axis_angle(axis, v), c);
                    local.r = quat_canonical(quat_normalize(quat_mul(rest.r, q)).unwrap_or(rest.r));
                }
                DriveChannel::Translate { axis } => local.t = bw_math::add(rest.t, scale(axis, v)),
            }
        }
        let mut attributes = BTreeMap::new();
        for l in &self.attr_links {
            let mut a = (l.channel_sign * values[l.drive] - l.offset) / l.ratio;
            if let Some(r) = l.range {
                a = r.clamp(a);
            }
            if a.is_finite() {
                attributes.insert(l.name.clone(), a);
            }
        }
        MotionSample { pose, attributes, notes, phase: u }
    }
}

/// Wing flap axis: lifts a bone pointing along `d` (horizontal ⟂ to it).
fn flap_axis(d: Vec3) -> Vec3 {
    normalize(cross(d, Y)).unwrap_or(Z)
}

/// Sweep through `range` (scaled by `amp` up to 1); unbounded sides use
/// `span` from the bounded one (or ±span around 0).
fn sweep(range: Option<Range>, span: f64, amp: f64) -> Wave {
    let (lo, hi) = range.map_or((f64::NEG_INFINITY, f64::INFINITY), |r| (r.min, r.max));
    let (lo, hi, f) = match (lo.is_finite(), hi.is_finite()) {
        (true, true) => (lo, hi, amp.min(1.0)),
        (true, false) => (lo, lo + 2.0 * span, 1.0),
        (false, true) => (hi - 2.0 * span, hi, 1.0),
        (false, false) => (-span, span, 1.0),
    };
    Wave::Sine { bias: 0.5 * (lo + hi), amp: 0.5 * (hi - lo) * f, freq: 1, phase: 0.0 }
}

/// Ball then LimitRotation clamps, as the solver applies them.
fn clamp_quat(mut q: Quat, c: &QuatClamps) -> Quat {
    for &(swing_limit, twist) in &c.ball {
        let (mut swing, mut th) = quat_swing_twist(q, Y);
        if let Some(r) = twist {
            th = r.clamp(th);
        }
        if let Some(lim) = swing_limit {
            let a = quat_angle(swing);
            if a > lim && a > 1e-12 {
                swing = quat_slerp(QUAT_IDENTITY, swing, lim.max(0.0) / a);
            }
        }
        q = quat_mul(swing, quat_from_axis_angle(Y, th));
    }
    for axes in &c.euler {
        let mut e = quat_to_euler_xyz(q);
        for (v, r) in e.iter_mut().zip(axes) {
            if let Some(r) = r {
                *v = r.clamp(*v);
            }
        }
        q = quat_from_euler_xyz(e);
    }
    q
}

/// Drivers that read a rig attribute and rotate a spinning wheel about its
/// axle: the attribute is advanced so the driver reproduces the spin.
fn wheel_attr_links(scene: &IrScene, drives: &[DrivenBone], notes: &mut Vec<String>) -> Vec<AttrLink> {
    let mut out: Vec<AttrLink> = Vec::new();
    for c in &scene.rig.constraints {
        let ConstraintKind::Driver { source: DriverSource::Attribute { name }, channel, ratio, offset, .. } = &c.kind else { continue };
        if !c.enabled || c.influence.is_nan() || c.influence <= 0.0 || out.iter().any(|l| &l.name == name) {
            continue;
        }
        let Some(s) = scene.skeletons.iter().position(|k| k.id == c.owner.skeleton) else { continue };
        let Some(b) = scene.skeletons[s].index_of(c.owner.bone) else { continue };
        let Some(k) = drives.iter().position(|d| d.skeleton == s && d.bone == b) else { continue };
        let DriveChannel::Rotate { axis } = drives[k].channel else { continue };
        let basis = match channel {
            Channel::RotateX => X,
            Channel::RotateY => Y,
            Channel::RotateZ => Z,
            _ => continue,
        };
        let d = dot(axis, basis);
        if d.abs() < 0.999 || !ratio.is_finite() || ratio.abs() < 1e-12 || !offset.is_finite() {
            notes.push(format!("driver '{}' on wheel '{}' cannot be inverted; its attribute is not advanced", c.name, drives[k].name));
            continue;
        }
        let Some(attr) = scene.rig.attribute(name) else {
            notes.push(format!("driver '{}' reads missing attribute '{name}'", c.name));
            continue;
        };
        let range = opt_range(&attr.range);
        if range.is_some() {
            notes.push(format!("attribute '{name}' has a range; the wheel spin it drives is clamped to it"));
        }
        out.push(AttrLink { name: name.clone(), drive: k, channel_sign: d.signum(), ratio: *ratio, offset: *offset, range });
    }
    out
}

/// Plan and sample in one call.
pub fn sample(scene: &IrScene, motion: TestMotion, t_seconds: f64, settings: &MotionSettings) -> MotionSample {
    MotionPlan::new(scene, motion, settings).sample(t_seconds)
}

/// [`sample`] followed by [`apply_constraints`] with the attribute
/// overrides. Clones the scene only when there are overrides; for
/// per-frame playback of attribute-driven rigs keep a scratch scene and
/// apply [`MotionSample::attributes`] yourself.
pub fn evaluate(scene: &IrScene, motion: TestMotion, t_seconds: f64, settings: &MotionSettings) -> (MotionSample, ConstraintStats) {
    let mut s = sample(scene, motion, t_seconds, settings);
    let stats = if s.attributes.is_empty() {
        apply_constraints(scene, &mut s.pose)
    } else {
        let mut sc = scene.clone();
        for a in &mut sc.rig.attributes {
            if let Some(v) = s.attributes.get(&a.name) {
                a.value = *v;
            }
        }
        apply_constraints(&sc, &mut s.pose)
    };
    (s, stats)
}

/// Does `motion` drive anything on `scene`?
pub fn applicable(scene: &IrScene, motion: TestMotion) -> bool {
    MotionPlan::new(scene, motion, &MotionSettings::default()).applicable()
}

/// The bones `motion` drives on `scene` (empty when not applicable).
pub fn driven_bones(scene: &IrScene, motion: TestMotion, settings: &MotionSettings) -> Vec<DrivenBone> {
    MotionPlan::new(scene, motion, settings).drives
}

/// Limb chains of every skeleton with their gait grouping.
pub fn limb_groups(scene: &IrScene) -> Vec<LimbGroup> {
    (0..scene.skeletons.len()).flat_map(|s| Skel::new(scene, s).limb_groups()).collect()
}

// ---------------------------------------------------------------- T/A pose

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferencePose {
    /// Arms horizontal.
    T,
    /// Arms 45° below horizontal.
    A,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestKind {
    TPose,
    APose,
    Other,
}

/// Rest angle of one arm-like limb chain root.
#[derive(Debug, Clone, PartialEq)]
pub struct LimbRestCheck {
    pub skeleton: usize,
    pub bone: usize,
    pub bone_id: u32,
    pub side: BoneSide,
    /// Elevation of the root bone below the horizontal plane, degrees.
    pub degrees_below_horizontal: f64,
    /// Within 10° of 0 (T) or 45° (A).
    pub kind: RestKind,
}

/// Classify every Left/Right arm-like limb chain (not a leg) by its rest
/// angle.
pub fn rest_pose_check(scene: &IrScene) -> Vec<LimbRestCheck> {
    let mut out = Vec::new();
    for s in 0..scene.skeletons.len() {
        let sk = Skel::new(scene, s);
        for g in sk.limb_groups() {
            let side = sk.bone(g.root).side;
            if g.leg || !matches!(side, BoneSide::Left | BoneSide::Right) {
                continue;
            }
            let d = sk.dir(g.root);
            let below = (-d[1]).clamp(-1.0, 1.0).asin().to_degrees();
            let kind = if below.abs() <= 10.0 {
                RestKind::TPose
            } else if (below - 45.0).abs() <= 10.0 {
                RestKind::APose
            } else {
                RestKind::Other
            };
            out.push(LimbRestCheck { skeleton: s, bone: g.root, bone_id: sk.bone(g.root).id, side, degrees_below_horizontal: below, kind });
        }
    }
    out
}

/// A new rest local for one bone, to be applied by the caller (as an
/// undoable command); the IR is never edited here.
#[derive(Debug, Clone, PartialEq)]
pub struct RestAdjustment {
    pub skeleton: usize,
    pub skeleton_id: SkeletonId,
    pub bone: usize,
    pub bone_id: u32,
    pub rest_local: Trs,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NormalizeResult {
    /// Changed bones only, in skeleton then bone order.
    pub adjustments: Vec<RestAdjustment>,
    pub notes: Vec<String>,
}

/// Rest adjustments that straighten every arm-like limb chain (Limb role,
/// not a leg, root side Left/Right) along the horizontal lateral direction
/// (T) or 45° below it (A), in the skeleton frame.
///
/// Only the rotation of chain bones changes (minimal arc, so bone roll is
/// kept); translations and every non-limb bone are untouched, though their
/// descendants (hands' digits, …) follow. The lateral direction is the
/// sign of the chain's rest X extent, falling back to the side label
/// (right = +X).
///
/// Limitations: needs Limb roles and Left/Right sides (unlabelled chains
/// are skipped with a note); legs are detected by reaching the ground, so a
/// legless upper-body rig with arms hanging down may have them treated as
/// legs and left alone; world rotations ignore non-uniform parent scale;
/// skin bind data is not recomputed (the caller re-binds if wanted).
pub fn normalize_rest_pose(scene: &IrScene, target: ReferencePose) -> NormalizeResult {
    let mut res = NormalizeResult::default();
    for s in 0..scene.skeletons.len() {
        let sk = Skel::new(scene, s);
        let mut targets: BTreeMap<usize, Vec3> = BTreeMap::new();
        for g in sk.limb_groups() {
            if g.leg {
                continue;
            }
            let root = sk.bone(g.root);
            if !matches!(root.side, BoneSide::Left | BoneSide::Right) {
                res.notes.push(format!("limb chain '{}' has no Left/Right side; skipped", root.name));
                continue;
            }
            let h0 = sk.head(g.root);
            let dx = g.members.iter().map(|&(m, _)| sk.tail(m)[0] - h0[0]).fold(0.0, |a: f64, v| if v.abs() > a.abs() { v } else { a });
            let lateral = if dx.abs() > 1e-6 { dx.signum() } else if root.side == BoneSide::Right { 1.0 } else { -1.0 };
            let dir = match target {
                ReferencePose::T => [lateral, 0.0, 0.0],
                ReferencePose::A => [lateral * FRAC_PI_4.cos(), -FRAC_PI_4.sin(), 0.0],
            };
            for &(m, _) in &g.members {
                targets.insert(m, dir);
            }
        }
        if targets.is_empty() {
            continue;
        }
        res.adjustments.extend(aim_bones(scene, s, &targets));
    }
    res
}

/// The core of [`normalize_rest_pose`]: rest adjustments that turn each bone
/// of skeleton `skeleton` (index) listed in `targets` so its +Y points along
/// the given skeleton-frame direction (minimal arc, so bone roll is kept;
/// translations are untouched and descendants follow). Changed bones only,
/// in bone order. Shared with the fit to a model's arm pose (ADR-0073).
pub fn aim_bones(scene: &IrScene, skeleton: usize, targets: &BTreeMap<usize, Vec3>) -> Vec<RestAdjustment> {
    let mut out = Vec::new();
    let bones = &scene.skeletons[skeleton].bones;
    let mut wr: Vec<Quat> = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let parent = usize::try_from(b.parent_index).ok().filter(|&p| p < i);
        let pr = parent.map_or(QUAT_IDENTITY, |p| wr[p]);
        let mut cur = quat_normalize(quat_mul(pr, b.rest_local.r)).unwrap_or(pr);
        if let Some(&t) = targets.get(&i) {
            let d = quat_rotate(cur, Y);
            let new = quat_normalize(quat_mul(quat_from_to(d, t), cur)).unwrap_or(cur);
            let local = quat_canonical(quat_normalize(quat_mul(quat_conj(pr), new)).unwrap_or(b.rest_local.r));
            let old = b.rest_local.r;
            let same = (local[0] * old[0] + local[1] * old[1] + local[2] * old[2] + local[3] * old[3]).abs() > 1.0 - 1e-12;
            if !same {
                out.push(RestAdjustment { skeleton, skeleton_id: scene.skeletons[skeleton].id, bone: i, bone_id: b.id, rest_local: Trs { r: local, ..b.rest_local } });
            }
            cur = new;
        }
        wr.push(cur);
    }
    out
}

pub fn normalize_to_t_pose(scene: &IrScene) -> NormalizeResult {
    normalize_rest_pose(scene, ReferencePose::T)
}

pub fn normalize_to_a_pose(scene: &IrScene) -> NormalizeResult {
    normalize_rest_pose(scene, ReferencePose::A)
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
