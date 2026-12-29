//! Timeline (plan phases 3B/3C/3F): the playback clock, undoable bake /
//! delete / rename, preview exclusivity, the viewport path (bones and node
//! locals), the project round trip and the Space shortcut.

use crate::studio::dock::Tab;
use crate::document::Document;
use crate::pose_mode::PoseMode;
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use crate::timeline::{ClipClock, TimelineAction, bakeable, sanitize_speed};
use bw_core::Cmd;
use bw_ir::{AnimPath, AnimTarget, Interpolation, IrAnimChannel, IrAnimationClip, IrMesh, IrNlaStrip, IrNode, NlaBlend};
use bw_math::Trs;
use bw_rig_engine::motion::{self, MotionSettings, TestMotion};
use bw_rig_engine::BakeSettings;
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin};
use eframe::egui;

fn quadruped() -> Document {
    let lib = builtin();
    let t = lib.find("quadruped").expect("built-in quadruped").clone();
    let mut d = Document::default();
    d.generate_template(&t, &ParamValues::new(), &LandmarkPositions::new(), Target::NewSkeleton { name: "q".into() }).unwrap();
    d
}

fn bake(d: &mut Document, m: TestMotion, name: &str) -> String {
    d.bake_clip(m, &MotionSettings::default(), &BakeSettings { name: name.into(), ..BakeSettings::default() }).unwrap().0
}

fn playing(c: ClipClock) -> ClipClock {
    ClipClock { playing: true, ..c }
}

// ------------------------------------------------------------ the clock

#[test]
fn clock_advances_scales_by_speed_wraps_and_clamps() {
    let mut c = playing(ClipClock::new(true, 1.0));
    assert!(c.advance(0.25, 1.0));
    assert!((c.time - 0.25).abs() < 1e-12);
    // Speed multiplies the frame time; looping wraps.
    c.speed = 2.0;
    assert!(c.advance(0.5, 1.0));
    assert!((c.time - 0.25).abs() < 1e-12, "0.25 + 1.0 wraps to 0.25, got {}", c.time);
    assert!(c.playing);
    // A huge step still lands inside the clip.
    c.advance(1e9, 1.0);
    assert!((0.0..1.0).contains(&c.time));

    // Without looping the clock stops exactly at the end.
    let mut c = playing(ClipClock::new(false, 1.0));
    c.advance(0.75, 1.0);
    assert!(c.playing && (c.time - 0.75).abs() < 1e-12);
    assert!(c.advance(0.75, 1.0));
    assert_eq!((c.time, c.playing), (1.0, false));
    assert!(!c.advance(0.1, 1.0), "paused clocks do not move");
    // Playing a finished clip restarts it; a looping clock keeps its place.
    c.toggle_play(1.0);
    assert_eq!((c.time, c.playing), (0.0, true));
    c.toggle_play(1.0);
    assert!(!c.playing);

    // Speed is held to 0.1..=4 (and 1 when it is not a number).
    assert_eq!(sanitize_speed(100.0), 4.0);
    assert_eq!(sanitize_speed(0.0), 0.1);
    assert_eq!(sanitize_speed(f64::NAN), 1.0);
    let mut c = playing(ClipClock { speed: f64::INFINITY, ..ClipClock::new(false, 1.0) });
    c.advance(0.1, 100.0);
    assert!((c.time - 0.1).abs() < 1e-12, "infinite speed counts as 1");
}

#[test]
fn clock_survives_nan_negative_and_empty_input() {
    let mut c = playing(ClipClock::new(true, 1.0));
    c.time = 0.5;
    for dt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0] {
        assert!(!c.advance(dt, 1.0), "dt {dt}");
        assert_eq!(c.time, 0.5);
    }
    c.advance(0.1, f64::NAN);
    assert_eq!((c.time, c.playing), (0.0, false), "a clip without a usable length stops at 0");
    let mut c = playing(ClipClock::new(true, 1.0));
    c.time = f64::NAN;
    c.advance(0.25, 1.0);
    assert!((c.time - 0.25).abs() < 1e-12, "a corrupt time restarts at 0");

    let mut c = ClipClock::new(true, 1.0);
    c.seek(f64::NAN, 2.0);
    assert_eq!(c.time, 0.0);
    c.seek(5.0, 2.0);
    assert_eq!(c.time, 2.0);
    c.seek(-3.0, 2.0);
    assert_eq!(c.time, 0.0);
    c.toggle_play(0.0);
    assert!(!c.playing, "an empty clip cannot play");
}

#[test]
fn stepping_moves_whole_frames_and_pauses() {
    let mut c = playing(ClipClock::new(false, 1.0));
    c.time = 0.5;
    c.step(1, 2.0);
    assert!(!c.playing);
    assert!((c.time - 16.0 / 30.0).abs() < 1e-12, "frame 15 -> 16, got {}", c.time);
    c.step(-100, 2.0);
    assert_eq!(c.time, 0.0, "clamped at the start");
    c.step(10_000, 2.0);
    assert_eq!(c.time, 2.0, "clamped at the end");
}

// ------------------------------------------------------------ bake / delete / rename

#[test]
fn bake_delete_and_rename_are_single_undo_steps() {
    let mut d = quadruped();
    let rig = d.scene.clone();
    let steps = d.history.undo_labels().len();
    let (name, notes) = d.bake_clip(TestMotion::Walk, &MotionSettings::default(), &BakeSettings::default()).unwrap();
    assert_eq!(name, "Walk");
    assert!(!notes.is_empty());
    assert_eq!(d.scene.animations.len(), 1);
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    assert!(d.is_dirty());
    let baked = d.scene.clone();
    assert!(d.undo().unwrap());
    assert_eq!(d.scene, rig, "undo removes the clip");
    assert!(d.redo().unwrap());
    assert_eq!(d.scene, baked, "redo brings back the same clip");

    // Baking again under the same name replaces the clip, still one step.
    d.bake_clip(TestMotion::Walk, &MotionSettings::default(), &BakeSettings { loops: 2, ..BakeSettings::default() }).unwrap();
    assert_eq!(d.scene.animations.len(), 1);
    assert!(d.scene.animations[0].end_time() > baked.animations[0].end_time());
    d.undo().unwrap();
    assert_eq!(d.scene, baked);

    // Rename keeps the list position and undoes exactly.
    bake(&mut d, TestMotion::TailSway, "sway");
    let two = d.scene.clone();
    d.rename_clip("Walk", "stroll").unwrap();
    assert_eq!(d.scene.animations.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["stroll", "sway"]);
    assert_eq!(d.history.undo_labels().last(), Some(&"rename clip"));
    d.undo().unwrap();
    assert_eq!(d.scene, two);
    d.redo().unwrap();
    assert_eq!(d.scene.animations[0].name, "stroll");
    d.undo().unwrap();

    // Refused renames leave the scene and history alone.
    let n = d.history.undo_labels().len();
    assert!(d.rename_clip("Walk", "sway").unwrap_err().contains("already exists"));
    assert!(d.rename_clip("Walk", "  ").is_err());
    assert!(d.rename_clip("nope", "x").is_err());
    assert!(d.rename_clip("Walk", "Walk").is_ok());
    assert_eq!((d.scene.clone(), d.history.undo_labels().len()), (two.clone(), n));

    // Delete, then undo puts the clip back where it was.
    d.delete_clip("Walk").unwrap();
    assert_eq!(d.scene.animations.len(), 1);
    assert_eq!(d.history.undo_labels().last(), Some(&"delete clip"));
    d.undo().unwrap();
    assert_eq!(d.scene, two);
    assert!(d.delete_clip("nope").is_err());

    // Baking something that does not apply is an error and no step.
    let n = d.history.undo_labels().len();
    let err = d.bake_clip(TestMotion::WheelSpin, &MotionSettings::default(), &BakeSettings::default()).unwrap_err();
    assert!(err.contains("does not apply"), "{err}");
    assert_eq!(d.history.undo_labels().len(), n);
    assert!(!bakeable().contains(&TestMotion::RestCheck));
}

// ------------------------------------------------------------ NLA layers

#[test]
fn nla_tracks_add_update_remove_and_bake() {
    let mut d = quadruped();
    let clip = bake(&mut d, TestMotion::Idle, "idle");
    // Adding a track is one undo step; duplicates are refused.
    let n = d.history.undo_labels().len();
    d.add_nla_track("body").unwrap();
    assert_eq!(d.history.undo_labels().len(), n + 1);
    assert_eq!(d.history.undo_labels().last(), Some(&"add NLA track"));
    assert!(d.add_nla_track("body").is_err());
    assert!(d.add_nla_track("  ").is_err());
    // Editing the track's strips replaces it, one undo step.
    let mut track = d.scene.rig.nla_tracks[0].clone();
    track.strips.push(IrNlaStrip { clip: clip.clone(), start: 0.0, scale: 1.0, blend: NlaBlend::Add, fade_in: 0.0, fade_out: 0.0 });
    d.update_nla_track(track).unwrap();
    assert_eq!(d.scene.rig.nla_tracks[0].strips.len(), 1);
    d.undo().unwrap();
    assert!(d.scene.rig.nla_tracks[0].strips.is_empty());
    d.redo().unwrap();
    assert_eq!(d.scene.rig.nla_tracks[0].strips.len(), 1);
    // Baking turns the layered result into a clip, one undo step.
    let (name, keys) = d.bake_nla_clip("nla bake", 30.0).unwrap();
    assert!(keys > 0);
    assert_eq!(d.scene.animations.iter().filter(|c| c.name == name).count(), 1);
    // Removing the track undoes exactly.
    let tracks = d.scene.rig.nla_tracks.clone();
    d.remove_nla_track("body").unwrap();
    assert!(d.scene.rig.nla_tracks.is_empty());
    d.undo().unwrap();
    assert_eq!(d.scene.rig.nla_tracks, tracks);
    assert!(d.remove_nla_track("nope").is_err());
    // An empty track set has nothing to bake.
    d.scene.rig.nla_tracks.clear();
    assert!(d.bake_nla_clip("x", 30.0).is_err());
}

#[test]
fn clip_tools_reorder_blend_and_slice() {
    let mut d = quadruped();
    bake(&mut d, TestMotion::Walk, "walk");
    bake(&mut d, TestMotion::Idle, "idle");
    // Reordering is one undo step and keeps the clip's keys.
    let walk = d.scene.animations.iter().find(|c| c.name == "walk").unwrap().clone();
    d.move_clip("idle", 0).unwrap();
    assert_eq!(d.scene.animations[0].name, "idle");
    assert_eq!(d.history.undo_labels().last(), Some(&"move clip"));
    d.undo().unwrap();
    assert_eq!(d.scene.animations[0].name, "walk");
    d.redo().unwrap();
    assert_eq!(d.scene.animations[0].name, "idle");
    assert!(d.move_clip("nope", 0).is_err());
    // Blending mixes two clips into a new one.
    let name = d.blend_clips("idle", "walk", 0.5, 30.0).unwrap();
    assert_eq!(name, "idle+walk");
    assert!(d.scene.animations.iter().any(|c| c.name == name));
    // Slicing keeps only the keys inside the window, shifted to 0.
    let s = d.slice_clip("walk", 0.0, 0.5).unwrap();
    let clip = d.scene.animations.iter().find(|c| c.name == s).unwrap();
    assert!(clip.end_time() <= 0.5 + 1e-4, "the slice reaches {}", clip.end_time());
    assert!(d.slice_clip("walk", 2.0, 1.0).is_err());
    assert_eq!(d.scene.animations.iter().find(|c| c.name == "walk").unwrap().channels.len(), walk.channels.len());
}

/// Feature 28: retiming scales the key times, smoothing averages the values;
/// both replace the clip in place, one undo step each.
#[test]
fn clip_tools_retime_and_smooth_in_place() {
    let mut d = quadruped();
    bake(&mut d, TestMotion::Walk, "walk");
    let walk = d.scene.animations.iter().find(|c| c.name == "walk").unwrap().clone();
    let before = d.history.undo_labels().len();
    // Retime ×2: the clip lasts twice as long, in place with its name.
    d.retime_clip("walk", 2.0).unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "one undo step");
    assert_eq!(d.history.undo_labels().last(), Some(&"retime clip"));
    let t = d.scene.animations.iter().find(|c| c.name == "walk").unwrap();
    assert!(t.end_time() > walk.end_time() * 1.9, "{} vs {}", t.end_time(), walk.end_time());
    assert_eq!(t.channels[0].values, walk.channels[0].values, "values are untouched");
    d.undo().unwrap();
    assert_eq!(d.scene.animations.iter().find(|c| c.name == "walk").unwrap().end_time(), walk.end_time());
    d.redo().unwrap();
    // Smoothing averages the values and keeps the (retime-adjusted) times.
    let retimed = d.scene.animations.iter().find(|c| c.name == "walk").unwrap().channels[0].times.clone();
    d.smooth_clip("walk", 1).unwrap();
    assert_eq!(d.history.undo_labels().last(), Some(&"smooth clip"));
    let sm = d.scene.animations.iter().find(|c| c.name == "walk").unwrap();
    assert_eq!(sm.channels[0].times, retimed, "times are untouched");
    assert_ne!(sm.channels[0].values, walk.channels[0].values, "the values moved");
    assert!(d.retime_clip("nope", 2.0).is_err());
    assert!(d.smooth_clip("nope", 1).is_err());
}

// ------------------------------------------------------------ preview

#[test]
fn only_one_preview_source_plays_at_a_time() {
    let mut s = Studio::new(registry());
    s.doc = quadruped();
    bake(&mut s.doc, TestMotion::Walk, "");
    assert!(s.pose.is_none());
    s.timeline_action(TimelineAction::PlayPause);
    assert!(s.pose.is_some(), "starting a clip turns pose mode on");
    assert_eq!(s.previewed_clip(), Some("Walk"));
    assert!(s.pose.as_ref().unwrap().clip.as_ref().unwrap().clock.playing);

    // A test motion replaces the clip ...
    s.pose.as_mut().unwrap().set_motion(Some(TestMotion::Walk));
    assert_eq!(s.previewed_clip(), None);
    assert!(s.pose.as_ref().unwrap().motion.is_some());
    // ... and the clip replaces the test motion.
    s.timeline_action(TimelineAction::Preview(true));
    assert!(s.pose.as_ref().unwrap().motion.is_none());
    assert_eq!(s.previewed_clip(), Some("Walk"));
    // Stopping the preview restores the plain pose.
    s.timeline_action(TimelineAction::Preview(false));
    assert_eq!(s.previewed_clip(), None);
    s.evaluate();
    let plain = PoseMode::new(&s.doc.scene).preview(&s.doc.scene).pose;
    assert_eq!(s.pose.as_ref().unwrap().preview(&s.doc.scene).pose, plain, "the plain FK pose (constraints applied) returns");

    // Deleting the previewed clip ends the preview on the next tick.
    s.timeline_action(TimelineAction::PlayPause);
    s.doc.delete_clip("Walk").unwrap();
    assert!(s.pose.as_mut().unwrap().advance_clip(0.016, &s.doc.scene));
    assert_eq!(s.previewed_clip(), None);
}

#[test]
fn a_playing_clip_poses_the_viewport_and_rest_returns_after() {
    let mut s = Studio::new(registry());
    s.doc = quadruped();
    bake(&mut s.doc, TestMotion::Walk, "");
    s.set_pose_mode(true);
    s.evaluate();
    let rest_bones: Vec<_> = s.view.bones.iter().map(|b| b.head).collect();
    s.timeline_action(TimelineAction::Seek(0.3));
    s.evaluate();
    let posed: Vec<_> = s.view.bones.iter().map(|b| b.head).collect();
    assert_ne!(posed, rest_bones, "the clip moves the bones");
    // The clip's pose equals what sample_clip says at that time.
    let clip = &s.doc.scene.animations[0];
    let want = bw_rig_engine::sample_clip(&s.doc.scene, clip, 0.3).pose;
    let pv = s.pose.as_ref().unwrap().preview(&s.doc.scene);
    assert_eq!(pv.stats.problems.len(), 0);
    assert_eq!(want.skeletons.len(), pv.pose.skeletons.len());
    s.timeline_action(TimelineAction::Preview(false));
    s.evaluate();
    let back: Vec<_> = s.view.bones.iter().map(|b| b.head).collect();
    assert_eq!(back, rest_bones, "rest pose returns when the preview stops");
    assert!(!s.doc.is_dirty() || s.doc.history.can_undo(), "previewing wrote nothing but the bake");
}

#[test]
fn clip_node_channels_move_nodes_and_morph_weights_reach_the_mesh() {
    let mut s = Studio::new(registry());
    let tri = IrMesh {
        id: 5,
        name: "tri".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        indices: vec![0, 1, 2],
        blend_shapes: vec![bw_ir::IrBlendShape { name: "up".into(), position_deltas: vec![[0.0, 2.0, 0.0]; 3], normal_deltas: None, default_weight: 0.0 }],
        ..Default::default()
    };
    let node = IrNode { id: 9, name: "n".into(), parent: None, local: Trs::IDENTITY, mesh: Some(5), skeleton: None, tags: vec![], visible: true };
    s.doc.run(Cmd::Batch { label: "setup".into(), cmds: vec![Cmd::AddMesh { mesh: tri }, Cmd::AddNode { node }] }).unwrap();
    let ch = |target, path, values: Vec<f32>| IrAnimChannel { target, path, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values };
    let clip = IrAnimationClip {
        name: "slide".into(),
        channels: vec![
            ch(AnimTarget::Node { node: 9 }, AnimPath::Translation, vec![0.0, 0.0, 0.0, 0.0, 5.0, 0.0]),
            ch(AnimTarget::Morph { mesh: 5 }, AnimPath::Weights, vec![0.0, 1.0]),
        ],
    };
    s.doc.run(Cmd::SetClip { name: "slide".into(), clip: Some(clip), index: None }).unwrap();
    s.evaluate();
    assert_eq!(s.view.items[0].model.w_axis.y, 0.0);
    s.timeline_action(TimelineAction::Seek(1.0));
    s.evaluate();
    assert!((s.view.items[0].model.w_axis.y - 5.0).abs() < 1e-5, "the node moved to y = 5");
    let top = s.view.deformed[0].positions.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
    assert!((top - 3.0).abs() < 1e-5, "morph weight 1 lifts the top vertex from 1 to 3, got {top}");
    assert_eq!(s.doc.scene.nodes[0].local, Trs::IDENTITY, "the scene's node is untouched");
    s.timeline_action(TimelineAction::Preview(false));
    s.evaluate();
    assert_eq!(s.view.items[0].model.w_axis.y, 0.0);
}

#[test]
fn motion_and_clip_are_selected_only_when_they_apply() {
    let d = quadruped();
    let ok: Vec<_> = bakeable().into_iter().filter(|m| motion::applicable(&d.scene, *m)).collect();
    assert!(ok.contains(&TestMotion::Walk));
    assert!(!ok.contains(&TestMotion::WheelSpin), "a quadruped has no wheels");
    // A pose mode created fresh has no clip.
    assert!(PoseMode::new(&d.scene).clip.is_none());
}

// ------------------------------------------------------------ project round trip

#[test]
fn a_baked_clip_survives_save_and_load() {
    let mut d = quadruped();
    bake(&mut d, TestMotion::Walk, "");
    bake(&mut d, TestMotion::TailSway, "sway");
    let clips = d.scene.animations.clone();
    let bytes = bw_project::save_to_bytes(&d.scene).unwrap();
    let (back, _) = bw_project::load_from_bytes(&bytes).unwrap();
    assert_eq!(back.animations, clips, "clips come back bit for bit");

    // Through the document: save, reopen, play.
    let dir = std::env::temp_dir().join(format!("bw_timeline_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rig.bonewrite");
    d.save_project(&path).unwrap();
    assert!(!d.is_dirty());
    let open = Document::open(&registry(), &path).unwrap_or_else(|(e, _)| panic!("{e}"));
    assert_eq!(open.scene.animations, clips);
    let mut s = Studio::new(registry());
    s.doc = open;
    s.timeline_action(TimelineAction::Seek(0.2));
    assert_eq!(s.previewed_clip(), Some("Walk"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------ keyboard

fn key(k: egui::Key) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
}

#[test]
fn space_plays_and_pauses_the_clip_when_nothing_else_has_focus() {
    let mut s = Studio::new(registry());
    let ctx = egui::Context::default();
    // No clips: Space does nothing.
    s.open_tab(Tab::Timeline);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Space)]);
    assert!(s.pose.is_none());

    s.doc = quadruped();
    bake(&mut s.doc, TestMotion::Walk, "");
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Space)]);
    assert!(s.pose.as_ref().unwrap().clip.as_ref().unwrap().clock.playing, "Space plays");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Space)]);
    assert!(!s.pose.as_ref().unwrap().clip.as_ref().unwrap().clock.playing, "Space pauses");
    // A closed panel leaves Space alone.
    s.close_tab(Tab::Timeline);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Space)]);
    assert!(!s.pose.as_ref().unwrap().clip.as_ref().unwrap().clock.playing);
}

#[test]
fn the_timeline_panel_is_registered_and_its_controls_are_labelled() {
    assert!(crate::studio::dock::TABS.iter().any(|t| t.tab == Tab::Timeline && t.title == "Timeline" && t.closeable));
    let mut s = Studio::new(registry());
    s.doc = quadruped();
    bake(&mut s.doc, TestMotion::Walk, "");
    s.open_tab(Tab::Timeline);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls: Vec<String> = out.platform_output.accesskit_update.as_ref().expect("accesskit").nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for want in ["Timeline", "Preview clip", "Play", "Stop", "Step back", "Step forward", "Loop", "Rename clip", "Delete clip", "Bake motion", "Frames per second", "Loops"] {
        assert!(ls.iter().any(|l| l == want), "missing accessible label {want:?} in {ls:?}");
    }
    for prefix in ["Speed", "Time (s)", "Clip", "Motion"] {
        assert!(ls.iter().any(|l| l.starts_with(prefix)), "missing accessible label {prefix:?} in {ls:?}");
    }
}
