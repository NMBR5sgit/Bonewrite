//! The Timeline panel (plan phases 3B/3C/3F): play animation clips in the
//! viewport and bake test motions into clips.
//!
//! * [`ClipClock`] is the playback state machine (no UI, no scene).
//! * [`Document::bake_clip`], [`Document::delete_clip`] and
//!   [`Document::rename_clip`] edit `IrScene::animations` through
//!   `Cmd::SetClip`, so every change is one undo step, marks the project
//!   dirty and survives the undo journal.
//! * Preview lives in [`crate::pose_mode::PoseMode::clip`], next to the test
//!   motions it is mutually exclusive with. Bones and morph weights pose the
//!   deformation, node locals move the nodes (`SceneView::evaluate_pose_nodes`).
//!   Clips are never written to the scene by playing them.

use crate::document::Document;
use crate::pose_mode::ClipPlayback;
use crate::studio::Studio;
use bw_core::Cmd;
use bw_ir::IrScene;
use bw_rig_engine::motion::{self, MotionSettings, TestMotion};
use bw_rig_engine::{BakeSettings, bake_motion};
use eframe::egui;
use std::ops::RangeInclusive;

/// Frame rate of the step buttons and the frame readout.
pub const FRAME_RATE: f64 = 30.0;
/// Playback speed limits of the panel.
pub const SPEED_RANGE: RangeInclusive<f64> = 0.1..=4.0;

/// Playback clock of a clip: time in seconds, play state, loop and speed.
/// All inputs may be hostile (NaN, infinite, negative): they are ignored or
/// clamped, never propagated into `time`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipClock {
    pub time: f64,
    pub playing: bool,
    pub looping: bool,
    pub speed: f64,
}

/// `speed` clamped to [`SPEED_RANGE`]; a non-finite value is 1.
pub fn sanitize_speed(speed: f64) -> f64 {
    if speed.is_finite() { speed.clamp(*SPEED_RANGE.start(), *SPEED_RANGE.end()) } else { 1.0 }
}

impl ClipClock {
    /// A paused clock at time 0.
    pub fn new(looping: bool, speed: f64) -> Self {
        Self { time: 0.0, playing: false, looping, speed: sanitize_speed(speed) }
    }

    /// Advance by `dt` real seconds over a clip of `duration` seconds.
    /// Looping wraps; otherwise the clock clamps at the end and pauses.
    /// True when the clock changed (the pose must be re-evaluated).
    pub fn advance(&mut self, dt: f64, duration: f64) -> bool {
        if !self.playing || !(dt.is_finite() && dt > 0.0) {
            return false;
        }
        let before = *self;
        if !(duration.is_finite() && duration > 0.0) {
            self.time = 0.0;
            self.playing = false;
            return *self != before;
        }
        let t0 = if self.time.is_finite() { self.time } else { 0.0 };
        let t = t0 + dt * sanitize_speed(self.speed);
        if self.looping {
            self.time = t.rem_euclid(duration);
        } else if t >= duration {
            self.time = duration;
            self.playing = false;
        } else {
            self.time = t;
        }
        true
    }

    /// Jump to `t` seconds (clamped to the clip) and pause. A non-finite
    /// `t` is ignored.
    pub fn seek(&mut self, t: f64, duration: f64) {
        if t.is_finite() {
            self.time = t.clamp(0.0, duration.max(0.0));
            self.playing = false;
        }
    }

    /// Back to 0, paused.
    pub fn stop(&mut self) {
        self.time = 0.0;
        self.playing = false;
    }

    /// Play or pause. Playing a finished non-looping clip restarts it.
    pub fn toggle_play(&mut self, duration: f64) {
        if self.playing {
            self.playing = false;
            return;
        }
        if !self.looping && self.time >= duration {
            self.time = 0.0;
        }
        self.playing = duration > 0.0;
    }

    /// Move by whole frames of [`FRAME_RATE`] (negative = back), snapped to
    /// the frame grid and clamped to the clip. Pauses.
    pub fn step(&mut self, frames: i32, duration: f64) {
        let frame = (self.time * FRAME_RATE).round() + f64::from(frames);
        self.seek(frame / FRAME_RATE, duration);
    }
}

/// The motions the bake section offers (everything but the rest check).
pub fn bakeable() -> Vec<TestMotion> {
    TestMotion::ALL.into_iter().filter(|m| *m != TestMotion::RestCheck).collect()
}

/// What the panel (and the Space shortcut) can do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimelineAction {
    /// Show (true) or stop showing (false) the selected clip in the viewport.
    Preview(bool),
    PlayPause,
    /// Back to time 0, paused.
    Stop,
    /// Whole frames at 30 fps.
    Step(i32),
    Seek(f64),
    Loop(bool),
    Speed(f64),
}

/// Timeline panel state (not scene data, not saved).
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineUi {
    /// Name of the selected clip.
    pub selected: Option<String>,
    pub looping: bool,
    pub speed: f64,
    pub motion: TestMotion,
    pub fps: f64,
    pub loops: u32,
    /// Bake name; empty = the motion's name.
    pub name: String,
    /// Rename buffer and the clip it was filled for.
    pub rename: String,
    rename_for: Option<String>,
    /// Last bake / rename / delete error.
    pub error: Option<String>,
}

impl Default for TimelineUi {
    fn default() -> Self {
        Self { selected: None, looping: true, speed: 1.0, motion: TestMotion::Idle, fps: 30.0, loops: 1, name: String::new(), rename: String::new(), rename_for: None, error: None }
    }
}

impl TimelineUi {
    /// Keep the selection valid: a missing clip falls back to the first one.
    pub fn sync(&mut self, scene: &IrScene) {
        if !self.selected.as_ref().is_some_and(|n| scene.animations.iter().any(|c| &c.name == n)) {
            self.selected = scene.animations.first().map(|c| c.name.clone());
        }
        if self.rename_for != self.selected {
            self.rename = self.selected.clone().unwrap_or_default();
            self.rename_for = self.selected.clone();
        }
    }
}

// ------------------------------------------------------------------ document

impl Document {
    /// Bake `motion` into a clip and add it (or replace the clip of the same
    /// name) as one undo step. Returns the clip's name and the bake notes.
    pub fn bake_clip(&mut self, motion: TestMotion, settings: &MotionSettings, bake: &BakeSettings) -> Result<(String, Vec<String>), String> {
        let baked = bake_motion(&self.scene, motion, settings, bake)?;
        let name = baked.clip.name.clone();
        let mut notes = baked.notes;
        if self.scene.animations.iter().any(|c| c.name == name) {
            notes.push(format!("replaced the existing clip '{name}'"));
        }
        let cmd = Cmd::SetClip { name: name.clone(), clip: Some(baked.clip), index: None };
        self.group("bake motion", |d| d.run(cmd))?;
        Ok((name, notes))
    }

    /// Delete the clip `name` as one undo step.
    pub fn delete_clip(&mut self, name: &str) -> Result<(), String> {
        if !self.scene.animations.iter().any(|c| c.name == name) {
            return Err(format!("no clip named '{name}'"));
        }
        self.group("delete clip", |d| d.run(Cmd::SetClip { name: name.to_string(), clip: None, index: None }))
    }

    /// Rename a clip, keeping its place in the list, as one undo step.
    pub fn rename_clip(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim();
        if new.is_empty() {
            return Err("a clip needs a name".into());
        }
        let Some(index) = self.scene.animations.iter().position(|c| c.name == old) else { return Err(format!("no clip named '{old}'")) };
        if new == old {
            return Ok(());
        }
        if self.scene.animations.iter().any(|c| c.name == new) {
            return Err(format!("a clip named '{new}' already exists"));
        }
        let mut clip = self.scene.animations[index].clone();
        clip.name = new.to_string();
        let cmds = vec![Cmd::SetClip { name: old.to_string(), clip: None, index: None }, Cmd::SetClip { name: new.to_string(), clip: Some(clip), index: Some(index) }];
        self.group("rename clip", |d| d.run(Cmd::Batch { label: "rename clip".into(), cmds }))
    }
}

// -------------------------------------------------------------------- studio

impl Studio {
    /// Start previewing `name` (pose mode on, test motion off) unless it is
    /// already the previewed clip.
    fn ensure_clip_preview(&mut self, name: &str) {
        if self.pose.is_none() {
            self.set_pose_mode(true);
        }
        let (looping, speed) = (self.timeline.looping, self.timeline.speed);
        if let Some(p) = &mut self.pose
            && p.clip.as_ref().is_none_or(|c| c.name != name)
        {
            p.set_clip(Some(ClipPlayback { name: name.to_string(), clock: ClipClock::new(looping, speed) }));
        }
    }

    /// Apply a timeline action to the selected clip. Does nothing without a
    /// clip.
    pub fn timeline_action(&mut self, action: TimelineAction) {
        self.timeline.sync(&self.doc.scene);
        let Some(name) = self.timeline.selected.clone() else { return };
        let Some(duration) = self.doc.scene.animations.iter().find(|c| c.name == name).map(|c| f64::from(c.end_time())) else { return };
        match action {
            TimelineAction::Preview(false) => {
                if let Some(p) = &mut self.pose {
                    p.set_clip(None);
                }
                return;
            }
            TimelineAction::Loop(on) => self.timeline.looping = on,
            TimelineAction::Speed(v) => self.timeline.speed = sanitize_speed(v),
            _ => {}
        }
        if !matches!(action, TimelineAction::Loop(_) | TimelineAction::Speed(_)) {
            self.ensure_clip_preview(&name);
        }
        let (looping, speed) = (self.timeline.looping, self.timeline.speed);
        let Some(p) = &mut self.pose else { return };
        let Some(c) = &mut p.clip else { return };
        match action {
            TimelineAction::Preview(_) => {}
            TimelineAction::PlayPause => c.clock.toggle_play(duration),
            TimelineAction::Stop => c.clock.stop(),
            TimelineAction::Step(n) => c.clock.step(n, duration),
            TimelineAction::Seek(t) => c.clock.seek(t, duration),
            TimelineAction::Loop(_) | TimelineAction::Speed(_) => {
                c.clock.looping = looping;
                c.clock.speed = speed;
            }
        }
        p.revision += 1;
    }

    /// Clip name currently shown in the viewport, if any.
    pub fn previewed_clip(&self) -> Option<&str> {
        self.pose.as_ref().and_then(|p| p.clip.as_ref()).map(|c| c.name.as_str())
    }

    fn timeline_transport(&mut self, ui: &mut egui::Ui, clips: &[(String, f32, usize)]) {
        let Some(sel) = self.timeline.selected.clone() else { return };
        let duration = clips.iter().find(|c| c.0 == sel).map_or(0.0, |c| f64::from(c.1));
        let clip_label = |c: &(String, f32, usize)| format!("{} ({:.2} s, {} channels)", c.0, c.1, c.2);
        let mut pick = sel.clone();
        let current = clips.iter().find(|c| c.0 == sel).map(clip_label).unwrap_or_default();
        egui::ComboBox::from_label("Clip").selected_text(current).show_ui(ui, |ui| {
            for c in clips {
                ui.selectable_value(&mut pick, c.0.clone(), clip_label(c));
            }
        });
        let live = self.pose.as_ref().and_then(|p| p.clip.as_ref()).filter(|c| c.name == sel).map(|c| c.clock);
        if pick != sel {
            self.timeline.selected = Some(pick.clone());
            self.timeline.sync(&self.doc.scene);
            if live.is_some() {
                self.timeline_action(TimelineAction::Preview(true));
            }
            return;
        }
        let mut previewing = live.is_some();
        if ui.checkbox(&mut previewing, "Preview clip").on_hover_text("Show the clip in the viewport (turns Pose mode on; nothing is saved to the scene)").changed() {
            self.timeline_action(TimelineAction::Preview(previewing));
        }
        let clock = live.unwrap_or_else(|| ClipClock::new(self.timeline.looping, self.timeline.speed));
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button(if clock.playing { "Pause" } else { "Play" }).on_hover_text("Play or pause (Space)").clicked() {
                action = Some(TimelineAction::PlayPause);
            }
            if ui.button("Stop").on_hover_text("Back to the start").clicked() {
                action = Some(TimelineAction::Stop);
            }
            if ui.button("Step back").on_hover_text("One frame back (1/30 s)").clicked() {
                action = Some(TimelineAction::Step(-1));
            }
            if ui.button("Step forward").on_hover_text("One frame forward (1/30 s)").clicked() {
                action = Some(TimelineAction::Step(1));
            }
        });
        let mut looping = self.timeline.looping;
        if ui.checkbox(&mut looping, "Loop").on_hover_text("Wrap at the end instead of stopping").changed() {
            action = Some(TimelineAction::Loop(looping));
        }
        let mut speed = self.timeline.speed;
        if ui.add(egui::Slider::new(&mut speed, SPEED_RANGE).logarithmic(true).suffix("x").text("Speed")).changed() {
            action = Some(TimelineAction::Speed(speed));
        }
        let mut t = clock.time.clamp(0.0, duration.max(0.0));
        if ui.add_enabled(duration > 0.0, egui::Slider::new(&mut t, 0.0..=duration.max(1e-6)).text("Time (s)")).changed() {
            action = Some(TimelineAction::Seek(t));
        }
        let frame = |s: f64| (s * FRAME_RATE).round() as i64;
        ui.label(format!("{:.2} s / {:.2} s  (frame {} of {})", t, duration, frame(t), frame(duration)));
        if let Some(a) = action {
            self.timeline_action(a);
        }

        ui.horizontal(|ui| {
            let label = ui.label("Clip name");
            ui.add(egui::TextEdit::singleline(&mut self.timeline.rename).desired_width(140.0)).labelled_by(label.id);
        });
        ui.horizontal(|ui| {
            if ui.button("Rename clip").on_hover_text("Rename the selected clip (undoable)").clicked() {
                self.doc.end_edit();
                let new = self.timeline.rename.clone();
                match self.doc.rename_clip(&sel, &new) {
                    Ok(()) => {
                        let new = new.trim().to_string();
                        if let Some(c) = self.pose.as_mut().and_then(|p| p.clip.as_mut()).filter(|c| c.name == sel) {
                            c.name.clone_from(&new);
                        }
                        self.timeline.selected = Some(new.clone());
                        self.timeline.error = None;
                        self.status = format!("Renamed clip to '{new}' (Ctrl+Z to undo)");
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
            if ui.button("Delete clip").on_hover_text("Delete the selected clip (undoable)").clicked() {
                self.doc.end_edit();
                match self.doc.delete_clip(&sel) {
                    Ok(()) => {
                        if let Some(p) = self.pose.as_mut().filter(|p| p.clip.as_ref().is_some_and(|c| c.name == sel)) {
                            p.set_clip(None);
                        }
                        self.timeline.error = None;
                        self.status = format!("Deleted clip '{sel}' (Ctrl+Z to undo)");
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
        });
    }

    fn timeline_bake(&mut self, ui: &mut egui::Ui) {
        ui.strong("Bake motion");
        let usable = bakeable();
        let selected = self.timeline.motion;
        let mut pick = selected;
        let scene = &self.doc.scene;
        egui::ComboBox::from_label("Motion").selected_text(selected.name()).show_ui(ui, |ui| {
            for m in &usable {
                let ok = motion::applicable(scene, *m);
                ui.add_enabled_ui(ok, |ui| {
                    let r = ui.selectable_value(&mut pick, *m, m.name());
                    if ok {
                        r.on_hover_text(m.description());
                    } else {
                        r.on_disabled_hover_text(format!("Does not apply to this rig: it needs {}", m.requirement()));
                    }
                });
            }
        });
        self.timeline.motion = pick;
        let applicable = motion::applicable(&self.doc.scene, pick);
        ui.horizontal(|ui| {
            let label = ui.label("Frames per second");
            ui.add(egui::DragValue::new(&mut self.timeline.fps).range(1.0..=240.0).speed(0.5)).labelled_by(label.id);
            let label = ui.label("Loops");
            ui.add(egui::DragValue::new(&mut self.timeline.loops).range(1..=100)).labelled_by(label.id);
        });
        ui.horizontal(|ui| {
            let label = ui.label("Name");
            ui.add(egui::TextEdit::singleline(&mut self.timeline.name).hint_text(pick.name()).desired_width(140.0)).labelled_by(label.id);
        });
        let button = ui.add_enabled(applicable, egui::Button::new("Bake motion"));
        let button = if applicable { button.on_hover_text("Sample the motion into an animation clip (undoable)") } else { button.on_disabled_hover_text(format!("{} does not apply to this rig: it needs {}", pick.name(), pick.requirement())) };
        if button.clicked() {
            self.doc.end_edit();
            let bake = BakeSettings { fps: self.timeline.fps, loops: self.timeline.loops, name: self.timeline.name.clone() };
            match self.doc.bake_clip(pick, &MotionSettings::default(), &bake) {
                Ok((name, notes)) => {
                    self.status = format!("Baked clip '{name}' (Ctrl+Z to undo){}", notes.last().map(|n| format!(": {n}")).unwrap_or_default());
                    self.timeline.selected = Some(name);
                    self.timeline.error = None;
                }
                Err(m) => self.timeline.error = Some(m),
            }
        }
        if let Some(e) = &self.timeline.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Error: {e}"));
        }
    }

    pub(crate) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Timeline");
        self.timeline.sync(&self.doc.scene);
        let clips: Vec<(String, f32, usize)> = self.doc.scene.animations.iter().map(|c| (c.name.clone(), c.end_time(), c.channels.len())).collect();
        if clips.is_empty() {
            ui.label("No animation clips yet. Bake a test motion below, or open a file that has animations.");
        } else {
            self.timeline_transport(ui, &clips);
        }
        ui.separator();
        self.timeline_bake(ui);
    }
}
