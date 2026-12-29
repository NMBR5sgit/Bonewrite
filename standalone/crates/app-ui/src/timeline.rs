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
use bw_ir::{IrNlaStrip, IrNlaTrack, IrScene, NlaBlend};
use bw_rig_engine::motion::{self, MotionSettings, TestMotion};
use bw_rig_engine::{BakeSettings, bake_motion, bake_nla, nla_end};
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
    /// New-track name buffer and the NLA preview toggle (roadmap feature 16).
    pub nla_new: String,
    pub nla_on: bool,
    /// Clip tools (roadmap feature 17): blend pickers and weight, slice
    /// window.
    pub blend_a: Option<String>,
    pub blend_b: Option<String>,
    pub blend_w: f32,
    pub slice_from: f32,
    pub slice_to: f32,
    /// Animation smoothing and retiming (roadmap feature 28): the time scale
    /// and the smoothing window (neighbours per side).
    pub retime_factor: f64,
    pub smooth_window: usize,
    /// Last bake / rename / delete error.
    pub error: Option<String>,
}

impl Default for TimelineUi {
    fn default() -> Self {
        Self { selected: None, looping: true, speed: 1.0, motion: TestMotion::Idle, fps: 30.0, loops: 1, name: String::new(), rename: String::new(), rename_for: None, nla_new: String::new(), nla_on: false, blend_a: None, blend_b: None, blend_w: 0.5, slice_from: 0.0, slice_to: 0.0, retime_factor: 1.0, smooth_window: 1, error: None }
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
        // Clip tools (roadmap feature 17): drop blend picks whose clip went
        // away; the slice window defaults to the selected clip's length.
        for pick in [&mut self.blend_a, &mut self.blend_b] {
            if !pick.as_ref().is_some_and(|n| scene.animations.iter().any(|c| &c.name == n)) {
                *pick = None;
            }
        }
        if self.slice_to <= 0.0
            && let Some(d) = self.selected.as_ref().and_then(|n| scene.animations.iter().find(|c| &c.name == n)).map(|c| f64::from(c.end_time()) as f32)
        {
            self.slice_to = d;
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

    /// Add an empty NLA track (roadmap feature 16) as one undo step.
    pub fn add_nla_track(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a track needs a name".into());
        }
        if self.scene.rig.nla_tracks.iter().any(|t| t.name == name) {
            return Err(format!("a track named '{name}' already exists"));
        }
        self.group("add NLA track", |d| d.run(Cmd::SetNlaTrack { name: name.to_string(), track: Some(IrNlaTrack { name: name.to_string(), strips: Vec::new() }), index: None }))
    }

    /// Remove the NLA track `name` as one undo step.
    pub fn remove_nla_track(&mut self, name: &str) -> Result<(), String> {
        if !self.scene.rig.nla_tracks.iter().any(|t| t.name == name) {
            return Err(format!("no NLA track named '{name}'"));
        }
        self.group("remove NLA track", |d| d.run(Cmd::SetNlaTrack { name: name.to_string(), track: None, index: None }))
    }

    /// Replace the NLA track wholesale (the strip edits), as one undo step.
    pub fn update_nla_track(&mut self, track: IrNlaTrack) -> Result<(), String> {
        if track.name.trim().is_empty() {
            return Err("a track needs a name".into());
        }
        let name = track.name.clone();
        self.group("edit NLA track", move |d| d.run(Cmd::SetNlaTrack { name, track: Some(track), index: None }))
    }

    /// Bake the NLA tracks into one clip (roadmap feature 16) as one undo
    /// step. Returns the clip's name and its key count.
    pub fn bake_nla_clip(&mut self, name: &str, fps: f64) -> Result<(String, usize), String> {
        let (clip, keys) = bake_nla(&self.scene, name, fps)?;
        let out = clip.name.clone();
        let cmd_name = out.clone();
        self.group("bake NLA", move |d| d.run(Cmd::SetClip { name: cmd_name, clip: Some(clip), index: None }))?;
        Ok((out, keys))
    }

    /// Move the clip `name` to list position `to` (roadmap feature 17), as
    /// one undo step.
    pub fn move_clip(&mut self, name: &str, to: usize) -> Result<(), String> {
        let Some(index) = self.scene.animations.iter().position(|c| c.name == name) else {
            return Err(format!("no clip named '{name}'"));
        };
        let to = to.min(self.scene.animations.len() - 1);
        if index == to {
            return Ok(());
        }
        let clip = self.scene.animations[index].clone();
        let name = name.to_string();
        self.group("move clip", move |d| {
            d.run(Cmd::SetClip { name: name.clone(), clip: None, index: None })?;
            d.run(Cmd::SetClip { name, clip: Some(clip), index: Some(to) })
        })
    }

    /// Blend two clips into one new clip (roadmap feature 17), as one undo
    /// step. Returns the new clip's name.
    pub fn blend_clips(&mut self, a: &str, b: &str, w: f32, fps: f64) -> Result<String, String> {
        let (clip, _keys) = bw_rig_engine::blend_clips(&self.scene, a, b, w, fps)?;
        let out = clip.name.clone();
        let name = out.clone();
        self.group("blend clips", move |d| d.run(Cmd::SetClip { name, clip: Some(clip), index: None }))?;
        Ok(out)
    }

    /// Slice the clip `name` to `[from, to]` seconds into a new clip (roadmap
    /// feature 17), as one undo step. Returns the new clip's name.
    pub fn slice_clip(&mut self, name: &str, from: f32, to: f32) -> Result<String, String> {
        let source = self.scene.animations.iter().find(|c| c.name == name).ok_or_else(|| format!("no clip named '{name}'"))?;
        let clip = bw_rig_engine::slice_clip(source, from, to)?;
        let out = clip.name.clone();
        let cmd_name = out.clone();
        self.group("slice clip", move |d| d.run(Cmd::SetClip { name: cmd_name, clip: Some(clip), index: None }))?;
        Ok(out)
    }

    /// Retime the clip `name` in place (roadmap feature 28): every key time
    /// is scaled by `factor`, as one undo step.
    pub fn retime_clip(&mut self, name: &str, factor: f64) -> Result<(), String> {
        let source = self.scene.animations.iter().find(|c| c.name == name).ok_or_else(|| format!("no clip named '{name}'"))?;
        let clip = bw_rig_engine::retime_clip(source, factor)?;
        let name = name.to_string();
        self.group("retime clip", move |d| d.run(Cmd::SetClip { name, clip: Some(clip), index: None }))
    }

    /// Smooth the clip `name` in place (roadmap feature 28): every key's
    /// values become the mean of its `window` neighbours, as one undo step.
    pub fn smooth_clip(&mut self, name: &str, window: usize) -> Result<(), String> {
        let source = self.scene.animations.iter().find(|c| c.name == name).ok_or_else(|| format!("no clip named '{name}'"))?;
        let clip = bw_rig_engine::smooth_clip(source, window)?;
        let name = name.to_string();
        self.group("smooth clip", move |d| d.run(Cmd::SetClip { name, clip: Some(clip), index: None }))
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
        self.clip_tools(ui, &sel, clips);
    }

    /// Reorder, blend and slice tools for the selected clip (roadmap
    /// feature 17).
    fn clip_tools(&mut self, ui: &mut egui::Ui, sel: &str, clips: &[(String, f32, usize)]) {
        let index = clips.iter().position(|c| c.0 == sel);
        let mut move_to = None;
        ui.horizontal(|ui| {
            if let Some(i) = index {
                if ui.add_enabled(i > 0, egui::Button::new("↑")).on_hover_text("Move the clip up (undoable)").clicked() {
                    move_to = Some(i - 1);
                }
                if ui.add_enabled(i + 1 < clips.len(), egui::Button::new("↓")).on_hover_text("Move the clip down (undoable)").clicked() {
                    move_to = Some(i + 1);
                }
            }
            let mut a = self.timeline.blend_a.clone();
            let mut b = self.timeline.blend_b.clone();
            egui::ComboBox::from_label("Blend A").selected_text(a.clone().unwrap_or_else(|| "—".to_string())).show_ui(ui, |ui| {
                for c in clips {
                    ui.selectable_value(&mut a, Some(c.0.clone()), c.0.clone());
                }
            });
            egui::ComboBox::from_label("B").selected_text(b.clone().unwrap_or_else(|| "—".to_string())).show_ui(ui, |ui| {
                for c in clips {
                    ui.selectable_value(&mut b, Some(c.0.clone()), c.0.clone());
                }
            });
            ui.add(egui::Slider::new(&mut self.timeline.blend_w, 0.0..=1.0).text("Weight"));
            let want_blend = ui.button("Blend").on_hover_text("Mix the two clips into a new clip (undoable)").clicked();
            self.timeline.blend_a = a;
            self.timeline.blend_b = b;
            if want_blend {
                match (&self.timeline.blend_a, &self.timeline.blend_b) {
                    (Some(a), Some(b)) if a != b => match self.doc.blend_clips(a, b, self.timeline.blend_w, self.timeline.fps) {
                        Ok(name) => {
                            self.status = format!("Blended '{a}' and '{b}' into '{name}' (Ctrl+Z to undo)");
                            self.timeline.selected = Some(name);
                            self.timeline.error = None;
                        }
                        Err(m) => self.timeline.error = Some(m),
                    },
                    _ => self.timeline.error = Some("pick two different clips to blend".to_string()),
                }
            }
        });
        let mut slice_to = self.timeline.slice_to;
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut self.timeline.slice_from).speed(0.05).range(0.0f32..=3600.0).prefix("from "));
            ui.add(egui::DragValue::new(&mut slice_to).speed(0.05).range(0.0f32..=3600.0).prefix("to "));
            let want_slice = ui.button("Slice").on_hover_text("Cut the selected clip to this window into a new clip (undoable)").clicked();
            if want_slice {
                self.doc.end_edit();
                match self.doc.slice_clip(sel, self.timeline.slice_from, slice_to) {
                    Ok(name) => {
                        self.status = format!("Sliced '{sel}' into '{name}' (Ctrl+Z to undo)");
                        self.timeline.selected = Some(name);
                        self.timeline.error = None;
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
        });
        self.timeline.slice_to = slice_to;
        // Animation smoothing and retiming (roadmap feature 28).
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut self.timeline.retime_factor).speed(0.05).range(0.1f64..=4.0).prefix("Retime ×"));
            if ui.button("Retime").on_hover_text("Scale the selected clip's key times in place (undoable)").clicked() {
                self.doc.end_edit();
                match self.doc.retime_clip(sel, self.timeline.retime_factor) {
                    Ok(()) => {
                        self.status = format!("Retimed '{sel}' (Ctrl+Z to undo)");
                        self.timeline.error = None;
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
            ui.add(egui::DragValue::new(&mut self.timeline.smooth_window).speed(1.0).range(0usize..=8).prefix("Smooth "));
            if ui.button("Smooth").on_hover_text("Average the selected clip's key values over this many neighbours (undoable)").clicked() {
                self.doc.end_edit();
                match self.doc.smooth_clip(sel, self.timeline.smooth_window) {
                    Ok(()) => {
                        self.status = format!("Smoothed '{sel}' (Ctrl+Z to undo)");
                        self.timeline.error = None;
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
        });
        if let Some(to) = move_to {
            self.doc.end_edit();
            if let Err(m) = self.doc.move_clip(sel, to) {
                self.timeline.error = Some(m);
            }
        }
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

    fn nla_section(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.strong("NLA layers");
        ui.label("Layer clips on tracks; the preview and the bake combine them.");
        let clips: Vec<String> = self.doc.scene.animations.iter().map(|c| c.name.clone()).collect();
        let default_clip = self.timeline.selected.clone().or_else(|| clips.first().cloned());
        let mut acts: Vec<Result<(), String>> = Vec::new();
        let mut tracks = self.doc.scene.rig.nla_tracks.clone();
        for (ti, track) in tracks.iter_mut().enumerate() {
            let mut changed = false;
            let mut remove_track = false;
            ui.horizontal(|ui| {
                ui.strong(&track.name);
                if ui.small_button("− track").on_hover_text("Delete this track (undoable)").clicked() {
                    remove_track = true;
                }
            });
            for si in 0..track.strips.len() {
                let mut removed = false;
                ui.horizontal(|ui| {
                    let s = &mut track.strips[si];
                    egui::ComboBox::from_id_salt(("nla_clip", ti, si)).selected_text(s.clip.clone()).show_ui(ui, |ui| {
                        for c in &clips {
                            ui.selectable_value(&mut s.clip, c.clone(), c);
                        }
                    });
                    ui.add(egui::DragValue::new(&mut s.start).speed(0.05).range(0.0f32..=3600.0).prefix("t "));
                    ui.add(egui::DragValue::new(&mut s.scale).speed(0.01).range(0.01..=10.0).suffix("x").prefix("scale "));
                    egui::ComboBox::from_id_salt(("nla_blend", ti, si)).selected_text(blend_label(s.blend)).show_ui(ui, |ui| {
                        for b in [NlaBlend::Replace, NlaBlend::Add, NlaBlend::Multiply, NlaBlend::Max] {
                            ui.selectable_value(&mut s.blend, b, blend_label(b));
                        }
                    });
                    ui.add(egui::DragValue::new(&mut s.fade_in).speed(0.02).range(0.0f32..=60.0).prefix("in "));
                    ui.add(egui::DragValue::new(&mut s.fade_out).speed(0.02).range(0.0f32..=60.0).prefix("out "));
                    if ui.small_button("−").on_hover_text("Remove this strip").clicked() {
                        changed = true;
                        removed = true;
                    }
                });
                if removed {
                    track.strips.remove(si);
                    break;
                }
            }
            if ui.small_button("+ strip").on_hover_text("Add the selected clip as a strip at the track's start").clicked()
                && let Some(c) = default_clip.clone()
            {
                track.strips.push(IrNlaStrip { clip: c, start: 0.0, scale: 1.0, blend: NlaBlend::default(), fade_in: 0.0, fade_out: 0.0 });
                changed = true;
            }
            if remove_track {
                let name = track.name.clone();
                acts.push(self.doc.remove_nla_track(&name));
            } else if changed {
                acts.push(self.doc.update_nla_track(track.clone()));
            }
        }
        ui.horizontal(|ui| {
            let label = ui.label("New track");
            ui.add(egui::TextEdit::singleline(&mut self.timeline.nla_new).desired_width(120.0)).labelled_by(label.id);
            if ui.button("Add track").on_hover_text("Add an empty NLA track (undoable)").clicked() {
                self.doc.end_edit();
                acts.push(self.doc.add_nla_track(&self.timeline.nla_new.clone()));
            }
        });
        let has_tracks = !self.doc.scene.rig.nla_tracks.is_empty();
        let mut nla_on = self.timeline.nla_on;
        if ui.checkbox(&mut nla_on, "Preview NLA").on_hover_text("Show the layered NLA result in the viewport (turns Pose mode on; nothing is saved to the scene)").changed() {
            self.timeline.nla_on = nla_on;
            self.doc.end_edit();
            if nla_on {
                if self.pose.is_none() {
                    self.set_pose_mode(true);
                }
                let (looping, speed) = (self.timeline.looping, self.timeline.speed);
                if let Some(p) = &mut self.pose {
                    p.set_nla(Some(ClipClock::new(looping, speed)));
                }
            } else if let Some(p) = &mut self.pose {
                p.set_nla(None);
            }
        }
        if self.timeline.nla_on {
            let dur = nla_end(&self.doc.scene);
            let Some(p) = &mut self.pose else { self.timeline.nla_on = false; return };
            let Some(clock) = p.nla.as_mut() else { self.timeline.nla_on = false; return };
            ui.horizontal_wrapped(|ui| {
                if ui.button(if clock.playing { "Pause" } else { "Play" }).on_hover_text("Play or pause the NLA preview").clicked() {
                    clock.toggle_play(dur);
                }
                if ui.button("Stop").on_hover_text("Back to the start").clicked() {
                    clock.stop();
                }
            });
            let mut t = clock.time.clamp(0.0, dur.max(0.0));
            if ui.add_enabled(dur > 0.0, egui::Slider::new(&mut t, 0.0..=dur.max(1e-6)).text("Time (s)")).changed() {
                clock.seek(t, dur);
            }
            p.revision += 1;
        }
        ui.horizontal(|ui| {
            let button = ui.add_enabled(has_tracks, egui::Button::new("Bake NLA"));
            let button = if has_tracks { button.on_hover_text("Bake the layered result into one clip at the timeline's fps (undoable)") } else { button.on_disabled_hover_text("Add a track with strips first") };
            if button.clicked() {
                self.doc.end_edit();
                let name = if self.timeline.name.trim().is_empty() { "NLA bake".to_string() } else { self.timeline.name.trim().to_string() };
                match self.doc.bake_nla_clip(&name, self.timeline.fps) {
                    Ok((name, keys)) => {
                        self.status = format!("Baked NLA into '{name}' ({keys} keys; Ctrl+Z to undo)");
                        self.timeline.selected = Some(name);
                        self.timeline.error = None;
                    }
                    Err(m) => self.timeline.error = Some(m),
                }
            }
        });
        if let Some(e) = &self.timeline.error {
            ui.colored_label(ui.visuals().error_fg_color, format!("Error: {e}"));
        }
        for r in acts {
            if let Err(m) = r {
                self.timeline.error = Some(m);
            }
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
        self.nla_section(ui);
    }
}

/// Label of an NLA blend mode in the strip editor.
fn blend_label(b: NlaBlend) -> &'static str {
    match b {
        NlaBlend::Replace => "Replace",
        NlaBlend::Add => "Add",
        NlaBlend::Multiply => "Multiply",
        NlaBlend::Max => "Max",
    }
}
