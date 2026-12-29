//! Pose mode: a transient FK pose the animator moves bones in, evaluated
//! with the rig's constraints (spec Â§6.2.4). The pose is not scene data:
//! it is not saved and not part of undo. Rest edits stay in rig mode.

use crate::document::BoneRef;
use bw_ir::IrScene;
use bw_math::{Trs, Vec3};
use bw_rig_engine::expression::{apply_to_pose, evaluate_expressions_on};
use crate::timeline::ClipClock;
use bw_rig_engine::motion::{self, MotionSettings, TestMotion};
use bw_rig_engine::{nla_end, sample_clip, sample_nla};
use bw_rig_engine::{ConstraintStats, Pose, ScenePose, apply_constraints};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default)]
pub struct PoseMode {
    /// FK locals the user set, one pose per skeleton.
    pub fk: ScenePose,
    /// Test motion replacing the FK pose while it is chosen.
    pub motion: Option<MotionPlayback>,
    /// Animation clip replacing the FK pose while it is previewed. Never set
    /// together with motion: only one preview source plays at a time.
    pub clip: Option<ClipPlayback>,
    /// NLA preview (roadmap feature 16): the scene's NLA tracks replace the
    /// FK pose while this clock runs. Never set together with clip or motion.
    pub nla: Option<ClipClock>,
    /// Expression preview sliders (expression id â†’ weight).
    pub expression_weights: BTreeMap<u32, f32>,
    /// Bone ids per skeleton the pose was built for (detects rig edits).
    layout: Vec<(u32, Vec<u32>)>,
    /// Bumped on every pose change (viewport re-evaluation key).
    pub revision: u64,
    /// Live spring bones (ADR-0078); `None` without springs.
    springs: Option<LiveSprings>,
}

/// Seconds the springs keep running in plain FK posing after the last
/// pose change, so they settle after you let go of a bone.
pub const SPRING_SETTLE_SECONDS: f64 = 3.0;
/// A clock jump larger than this (seek, scrub) restarts the simulation.
pub const SPRING_MAX_JUMP: f64 = 0.25;

#[derive(Debug, Clone, PartialEq)]
enum SpringSource {
    Fk,
    Clip(String),
    Motion(TestMotion),
}

#[derive(Debug, Clone)]
struct LiveSprings {
    sim: bw_dynamics::SpringSim,
    /// Document state the simulation was built for.
    doc_key: (u64, u64),
    source: SpringSource,
    /// Simulation time of the next evaluation.
    time: f64,
    /// Free clock for FK posing.
    fk_clock: f64,
    /// Pose revision after the last tick (changes since are the user's).
    seen: u64,
    /// Seconds since the last pose change (FK posing).
    idle: f64,
}

/// Pose drivers set corrective shape weights from the final pose (after
/// constraints and springs), on top of the clip and expression weights.
fn apply_drivers(scene: &IrScene, pv: &mut Preview) {
    if scene.rig.pose_drivers.is_empty() {
        return;
    }
    let mut w = bw_rig_engine::full_weights(scene, pv.morph_weights.as_deref());
    if bw_rig_engine::apply_pose_drivers(scene, &pv.pose, &mut w) > 0 {
        pv.morph_weights = Some(w);
    }
}

fn layout(scene: &IrScene) -> Vec<(u32, Vec<u32>)> {
    scene.skeletons.iter().map(|s| (s.id, s.bones.iter().map(|b| b.id).collect())).collect()
}

/// Linear blend of two vectors (used for pose-library blending).
fn lerp3(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    let t = t as f64;
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

impl PoseMode {
    pub fn new(scene: &IrScene) -> Self {
        Self { fk: ScenePose::rest(scene), motion: None, clip: None, nla: None, expression_weights: BTreeMap::new(), layout: layout(scene), revision: 0, springs: None }
    }

    /// Follow structural rig edits: a skeleton whose bones changed keeps
    /// the locals of bones that still exist; new bones start at rest.
    pub fn sync(&mut self, scene: &IrScene) {
        let now = layout(scene);
        if now == self.layout {
            return;
        }
        let old: std::collections::HashMap<(u32, u32), Trs> = self
            .layout
            .iter()
            .zip(&self.fk.skeletons)
            .flat_map(|((sid, ids), p)| ids.iter().zip(&p.locals).map(move |(b, t)| ((*sid, *b), *t)))
            .collect();
        self.fk.skeletons = scene
            .skeletons
            .iter()
            .map(|s| Pose { locals: s.bones.iter().map(|b| old.get(&(s.id, b.id)).copied().unwrap_or(b.rest_local)).collect() })
            .collect();
        self.layout = now;
        self.revision += 1;
    }

    pub fn local(&self, b: BoneRef) -> Option<Trs> {
        self.fk.skeletons.get(b.skeleton)?.locals.get(b.bone).copied()
    }

    pub fn set_local(&mut self, b: BoneRef, t: Trs) -> bool {
        let Some(slot) = self.fk.skeletons.get_mut(b.skeleton).and_then(|p| p.locals.get_mut(b.bone)) else { return false };
        if *slot != t {
            *slot = t;
            self.revision += 1;
        }
        true
    }

    /// Back to the rest pose.
    pub fn reset(&mut self, scene: &IrScene) {
        self.fk = ScenePose::rest(scene);
        self.layout = layout(scene);
        self.revision += 1;
    }

    /// Blend the FK pose toward a saved library pose (roadmap feature 4):
    /// `blend` 0 leaves the pose as it is, 1 sets every covered bone to its
    /// stored transform. Bones the pose does not cover keep their locals.
    pub fn apply_library(&mut self, scene: &IrScene, p: &bw_ir::IrLibraryPose, blend: f32) -> bool {
        let blend = blend.clamp(0.0, 1.0);
        let mut changed = false;
        for b in &p.bones {
            let Some(si) = scene.skeletons.iter().position(|s| s.id == b.skeleton) else { continue };
            let Some(bi) = scene.skeletons[si].index_of(b.bone) else { continue };
            let Some(slot) = self.fk.skeletons.get_mut(si).and_then(|pose| pose.locals.get_mut(bi)) else { continue };
            let next = Trs {
                t: lerp3(slot.t, b.pose.t, blend),
                r: bw_math::quat_slerp(slot.r, b.pose.r, blend as f64),
                s: lerp3(slot.s, b.pose.s, blend),
            };
            if *slot != next {
                *slot = next;
                changed = true;
            }
        }
        if changed {
            self.revision += 1;
        }
        changed
    }

    /// The FK pose with constraints applied (no test motion or
    /// expressions; see [`Self::preview`]).
    pub fn evaluate(&self, scene: &IrScene) -> (ScenePose, ConstraintStats) {
        let mut pose = self.fk.clone();
        let stats = apply_constraints(scene, &mut pose);
        (pose, stats)
    }

    /// Choose a test motion (spec Â§6.3.4), or `None` to go back to the FK
    /// pose. The clock restarts and playback starts.
    pub fn set_motion(&mut self, motion: Option<TestMotion>) {
        if motion.is_some() {
            self.clip = None;
            self.nla = None;
        }
        self.motion = motion.map(|motion| MotionPlayback { motion, time: 0.0, playing: true, settings: self.motion.as_ref().map(|m| m.settings.clone()).unwrap_or_default() });
        self.revision += 1;
    }

    /// Advance a playing test motion by `dt` seconds. True when the pose
    /// changed (the caller re-evaluates and repaints).
    pub fn advance(&mut self, dt: f64) -> bool {
        let Some(m) = &mut self.motion else { return false };
        if !m.playing || !(dt.is_finite() && dt > 0.0) {
            return false;
        }
        // Keep the clock small so f64 precision never degrades the loop.
        m.time = (m.time + dt) % 3600.0;
        self.revision += 1;
        true
    }

    /// Scrub a test motion to `t` seconds (pauses playback).
    pub fn set_motion_time(&mut self, t: f64) {
        if let Some(m) = &mut self.motion
            && t.is_finite()
        {
            m.time = t.max(0.0);
            m.playing = false;
            self.revision += 1;
        }
    }

    /// Preview an animation clip (or `None` to stop). Starting a clip stops
    /// the test motion: only one preview source at a time.
    pub fn set_clip(&mut self, clip: Option<ClipPlayback>) {
        if clip.is_some() {
            self.motion = None;
            self.nla = None;
        }
        self.clip = clip;
        self.revision += 1;
    }

    /// Preview the NLA tracks (roadmap feature 16): `Some(clock)` starts the
    /// layered preview, `None` stops it. Starting stops the clip and motion.
    pub fn set_nla(&mut self, on: Option<ClipClock>) {
        if on.is_some() {
            self.motion = None;
            self.clip = None;
        }
        self.nla = on;
        self.revision += 1;
    }

    /// Advance a playing NLA preview by `dt` seconds over the tracks' length.
    /// True when the pose changed.
    pub fn advance_nla(&mut self, dt: f64, scene: &IrScene) -> bool {
        let Some(c) = &mut self.nla else { return false };
        if c.advance(dt, nla_end(scene)) {
            self.revision += 1;
            return true;
        }
        false
    }

    /// Advance a playing clip by `dt` seconds. A clip that no longer exists
    /// (deleted, undone) ends the preview. True when the pose changed.
    pub fn advance_clip(&mut self, dt: f64, scene: &IrScene) -> bool {
        let Some(c) = &mut self.clip else { return false };
        let Some(clip) = scene.animations.iter().find(|a| a.name == c.name) else {
            self.clip = None;
            self.revision += 1;
            return true;
        };
        if c.clock.advance(dt, f64::from(clip.end_time())) {
            self.revision += 1;
            return true;
        }
        false
    }

    /// Preview weight of expression `id` (0..1; 0 removes it).
    pub fn set_expression_weight(&mut self, id: u32, w: f32) {
        let w = if w.is_finite() { w.clamp(0.0, 1.0) } else { 0.0 };
        let old = self.expression_weights.get(&id).copied().unwrap_or(0.0);
        if w == old {
            return;
        }
        if w == 0.0 {
            self.expression_weights.remove(&id);
        } else {
            self.expression_weights.insert(id, w);
        }
        self.revision += 1;
    }

    pub fn expression_weight(&self, id: u32) -> f32 {
        self.expression_weights.get(&id).copied().unwrap_or(0.0)
    }

    /// The full preview: the FK pose (or the test motion's pose when one is
    /// chosen), plus expression bone offsets, then constraints with the
    /// motion's attribute overrides; plus expression morph weights for
    /// deformation. Nothing is written to the scene.
    pub fn preview(&self, scene: &IrScene) -> Preview {
        let mut pv = self.preview_at(scene, None);
        apply_drivers(scene, &mut pv);
        pv
    }

    /// [`Self::preview`] with the clip or test motion at `time` instead of
    /// its clock (the springs sample their target pose with this).
    /// The preview before pose drivers: what a new corrective is measured
    /// against (clip, expressions and constraints applied).
    pub fn preview_without_drivers(&self, scene: &IrScene) -> Preview {
        self.preview_at(scene, None)
    }

    fn preview_at(&self, scene: &IrScene, time: Option<f64>) -> Preview {
        let mut node_locals = None;
        let mut clip_morphs = None;
        let playing_clip = self.clip.as_ref().and_then(|c| scene.animations.iter().find(|a| a.name == c.name).map(|a| (a, time.unwrap_or(c.clock.time))));
        let (mut pose, attributes, mut notes) = if let Some((clip, time)) = playing_clip {
            let s = sample_clip(scene, clip, time as f32);
            let notes = if s.skipped > 0 { vec![format!("clip '{}': {} channel(s) skipped (inconsistent or aimed at something missing)", clip.name, s.skipped)] } else { Vec::new() };
            node_locals = Some(s.nodes);
            if s.morph_weights.iter().any(Option::is_some) {
                clip_morphs = Some(s.morph_weights.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>());
            }
            (s.pose, BTreeMap::new(), notes)
        } else if let Some(clock) = self.nla {
            // NLA preview (roadmap feature 16): the layered tracks replace
            // the FK pose, like a clip does.
            let s = sample_nla(scene, time.unwrap_or(clock.time) as f32);
            let notes = if s.skipped > 0 { vec![format!("NLA: {} channel(s) skipped (inconsistent or aimed at something missing)", s.skipped)] } else { Vec::new() };
            node_locals = Some(s.nodes);
            if s.morph_weights.iter().any(Option::is_some) {
                clip_morphs = Some(s.morph_weights.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>());
            }
            (s.pose, BTreeMap::new(), notes)
        } else {
            match &self.motion {
                Some(m) => {
                    let s = motion::sample(scene, m.motion, time.unwrap_or(m.time), &m.settings);
                    (s.pose, s.attributes, s.notes)
                }
                None => (self.fk.clone(), BTreeMap::new(), Vec::new()),
            }
        };
        // Expressions add onto the clip's weights (ADR-0078: clip, then
        // expressions, then pose drivers).
        let morph_weights = if self.expression_weights.is_empty() {
            clip_morphs
        } else {
            let r = evaluate_expressions_on(scene, &self.expression_weights, clip_morphs.as_deref());
            apply_to_pose(&mut pose, &r);
            Some(r.morph_weights)
        };
        let stats = if attributes.is_empty() {
            apply_constraints(scene, &mut pose)
        } else {
            let mut sc = scene.clone();
            for a in &mut sc.rig.attributes {
                if let Some(v) = attributes.get(&a.name) {
                    a.value = *v;
                }
            }
            apply_constraints(&sc, &mut pose)
        };
        notes.dedup();
        Preview { pose, stats, morph_weights, node_locals, notes }
    }

    fn spring_source(&self) -> (SpringSource, Option<f64>) {
        match (&self.clip, &self.nla, &self.motion) {
            (Some(c), _, _) => (SpringSource::Clip(c.name.clone()), Some(c.clock.time)),
            (None, Some(c), _) => (SpringSource::Clip("\u{1b}nla".to_string()), Some(c.time)),
            (None, None, Some(m)) => (SpringSource::Motion(m.motion), Some(m.time)),
            (None, None, None) => (SpringSource::Fk, None),
        }
    }

    /// Follow the clock for the spring bones (ADR-0078), once per frame
    /// before evaluation. `doc_key` changes whenever the document does (the
    /// simulation then starts over). A playing clip or test motion drives
    /// them; in FK posing a free clock runs for [`SPRING_SETTLE_SECONDS`]
    /// after the last pose change. True when the pose changed and the
    /// caller should repaint.
    pub fn tick_springs(&mut self, dt: f64, scene: &IrScene, doc_key: (u64, u64)) -> bool {
        if !scene.rig.constraints.iter().any(|c| c.enabled && c.kind.is_dynamic()) {
            self.springs = None;
            return false;
        }
        let (source, clock) = self.spring_source();
        let revision = self.revision;
        let live = match &mut self.springs {
            Some(l) if l.doc_key == doc_key && l.source == source => l,
            slot => slot.insert(LiveSprings { sim: bw_dynamics::SpringSim::new(scene), doc_key, source, time: 0.0, fk_clock: 0.0, seen: revision.wrapping_sub(1), idle: 0.0 }),
        };
        let dt = if dt.is_finite() { dt.clamp(0.0, SPRING_MAX_JUMP) } else { 0.0 };
        if revision != live.seen {
            live.idle = 0.0;
        } else {
            live.idle += dt;
        }
        let t = match clock {
            Some(t) => t,
            None => {
                if live.idle > SPRING_SETTLE_SECONDS {
                    live.seen = revision;
                    return false;
                }
                live.fk_clock += dt;
                live.fk_clock
            }
        };
        if t < live.time || t - live.time > SPRING_MAX_JUMP {
            live.sim.reset();
        }
        let moved = t != live.time || live.sim.time().is_none();
        live.time = t;
        if moved && clock.is_none() {
            self.revision += 1;
        }
        if let Some(l) = &mut self.springs {
            l.seen = self.revision;
        }
        moved && clock.is_none()
    }

    /// Physics-assisted posing (roadmap feature 24): settle the spring bones
    /// onto the current FK pose — the gravity droop and the spring relaxation
    /// applied once, pre-rolled — and write the result back as the working FK
    /// pose, so it can be posed further. The live simulation starts over on
    /// the next tick. True when the scene has springs.
    pub fn settle_physics(&mut self, scene: &IrScene) -> bool {
        let mut sim = bw_dynamics::SpringSim::new(scene);
        if sim.is_empty() {
            return false;
        }
        let fixed = self.fk.clone();
        let mut pose = fixed.clone();
        let mut pose_at = |_: f64| fixed.clone();
        sim.advance(scene, 0.0, &mut pose_at, &mut pose);
        self.fk = pose;
        self.springs = None;
        true
    }

    /// [`Self::preview`] with the spring bones simulated up to the time of
    /// the last [`Self::tick_springs`]. Without springs, the same as
    /// `preview`.
    pub fn preview_live(&mut self, scene: &IrScene) -> Preview {
        let mut pv = self.preview_at(scene, None);
        let Some(mut live) = self.springs.take() else {
            apply_drivers(scene, &mut pv);
            return pv;
        };
        let (_, clock) = self.spring_source();
        let fixed = pv.pose.clone();
        let mut pose_at = |tau: f64| if clock.is_some() { self.preview_at(scene, Some(tau)).pose } else { fixed.clone() };
        live.sim.advance(scene, live.time, &mut pose_at, &mut pv.pose);
        self.springs = Some(live);
        apply_drivers(scene, &mut pv);
        pv
    }
}

/// An animation clip being previewed, by name (indices shift when clips
/// are added or deleted).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPlayback {
    pub name: String,
    pub clock: ClipClock,
}

/// A test motion being previewed.
#[derive(Debug, Clone)]
pub struct MotionPlayback {
    pub motion: TestMotion,
    /// Seconds since the motion started.
    pub time: f64,
    pub playing: bool,
    pub settings: MotionSettings,
}

/// Result of [`PoseMode::preview`].
#[derive(Debug, Clone)]
pub struct Preview {
    pub pose: ScenePose,
    pub stats: ConstraintStats,
    /// Per-mesh morph weights when expressions are previewed.
    pub morph_weights: Option<Vec<Vec<f32>>>,
    /// Node local transforms of a previewed clip (`IrScene::nodes` order);
    /// `None` when no clip plays (the scene's own locals apply).
    pub node_locals: Option<Vec<Trs>>,
    /// Notes from the test motion (bad settings repaired and so on).
    pub notes: Vec<String>,
}
