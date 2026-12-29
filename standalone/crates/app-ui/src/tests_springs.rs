//! Live spring bones in Pose mode (ADR-0078): FK posing settles, a playing
//! clip shows what the export bakes, seeking starts over.

use crate::pose_mode::{ClipPlayback, PoseMode, SPRING_SETTLE_SECONDS};
use crate::timeline::ClipClock;
use bw_ir::*;
use bw_math::{Trs, Vec3, mat4_transform_point, normalize, quat_from_axis_angle, sub};
use bw_rig_engine::{ScenePose, sample_clip};

const SK: u32 = 7;
const DT: f64 = 1.0 / 60.0;
const KEY: (u64, u64) = (1, 1);

/// `b0` up the Y axis, `b1` (1 m) pointing along +X with a spring.
fn scene(gravity: Vec3) -> IrScene {
    let mut sk = IrSkeleton { id: SK, name: "k".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "b0", Trs::IDENTITY, 0.5));
    let turn = Trs { t: [0.0, 0.5, 0.0], r: quat_from_axis_angle([0.0, 0.0, 1.0], -std::f64::consts::FRAC_PI_2), s: [1.0; 3] };
    sk.bones.push(IrBone::new(1, 0, "b1", turn, 1.0));
    sk.recount_roots();
    let mut s = IrScene { skeletons: vec![sk], ..Default::default() };
    let kind = ConstraintKind::Spring { stiffness: 100.0, damping: 0.3, mass: 1.0, gravity, rotation_limit: None, translation_limit: None };
    s.rig.constraints.push(IrConstraint { id: 1, name: "jiggle".into(), owner: BoneKey { skeleton: SK, bone: 1 }, enabled: true, influence: 1.0, kind, properties: Default::default() });
    s
}

fn lunge(s: &mut IrScene) {
    let values = [[0.0f32; 3], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]].into_iter().flatten().collect();
    let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: SK, bone_id: 0 }, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: vec![0.0, 0.5, 3.0], values };
    s.animations.push(IrAnimationClip { name: "lunge".into(), channels: vec![ch] });
}

fn tail(s: &IrScene, p: &ScenePose) -> Vec3 {
    mat4_transform_point(&p.skeletons[0].world(&s.skeletons[0])[1], [0.0, 1.0, 0.0])
}

fn droop(s: &IrScene, p: &ScenePose) -> f64 {
    let d = normalize(sub(tail(s, p), [0.0, 0.5, 0.0])).unwrap();
    (-d[1]).asin()
}

#[test]
fn fk_posing_shows_the_droop_at_once_and_settles() {
    let s = scene(default_gravity());
    let mut p = PoseMode::new(&s);
    assert!(p.tick_springs(DT, &s, KEY), "the first frame starts the springs");
    let first = p.preview_live(&s);
    assert!((droop(&s, &first.pose) - (9.81f64 / 100.0).atan()).abs() < 1e-3, "droop after the pre-roll: {}", droop(&s, &first.pose));
    assert_eq!(first.stats.dynamic, 1);
    let frames = ((SPRING_SETTLE_SECONDS + 0.5) / DT) as usize;
    let running: Vec<bool> = (0..frames).map(|_| p.tick_springs(DT, &s, KEY)).collect();
    assert!(running[0] && !running[frames - 1], "runs, then stops once settled");
    // Moving a bone wakes them up.
    let mut root = p.local(crate::document::BoneRef { skeleton: 0, bone: 0 }).unwrap();
    root.r = quat_from_axis_angle([0.0, 1.0, 0.0], 0.5);
    assert!(p.set_local(crate::document::BoneRef { skeleton: 0, bone: 0 }, root));
    assert!(p.tick_springs(DT, &s, KEY));
}

#[test]
fn a_playing_clip_shows_what_the_export_bakes() {
    let mut s = scene([0.0; 3]);
    lunge(&mut s);
    let baked = bw_dynamics::bake_springs_clip(&s, 0, 30.0).unwrap().clip;
    let mut plain = s.clone();
    bw_dynamics::strip_springs(&mut plain);
    let mut p = PoseMode::new(&s);
    p.set_clip(Some(ClipPlayback { name: "lunge".into(), clock: ClipClock { playing: true, ..ClipClock::new(false, 1.0) } }));
    p.tick_springs(0.0, &s, KEY);
    p.preview_live(&s);
    for _ in 0..60 {
        p.advance_clip(1.0 / 30.0, &s);
        p.tick_springs(1.0 / 30.0, &s, KEY);
        let t = p.clip.as_ref().unwrap().clock.time;
        let live = tail(&s, &p.preview_live(&s).pose);
        let want = tail(&plain, &sample_clip(&plain, &baked, t as f32).pose);
        assert!(bw_math::length(sub(live, want)) < 1e-5, "t {t}: {live:?} vs {want:?}");
    }
}

#[test]
fn seeking_starts_the_simulation_over() {
    let mut s = scene([0.0; 3]);
    lunge(&mut s);
    let fresh = |t: f64| {
        let mut p = PoseMode::new(&s);
        p.set_clip(Some(ClipPlayback { name: "lunge".into(), clock: ClipClock { time: t, ..ClipClock::new(false, 1.0) } }));
        p.tick_springs(0.0, &s, KEY);
        p.preview_live(&s).pose
    };
    let mut p = PoseMode::new(&s);
    p.set_clip(Some(ClipPlayback { name: "lunge".into(), clock: ClipClock { playing: true, ..ClipClock::new(false, 1.0) } }));
    for _ in 0..30 {
        p.advance_clip(1.0 / 30.0, &s);
        p.tick_springs(1.0 / 30.0, &s, KEY);
        p.preview_live(&s);
    }
    p.clip.as_mut().unwrap().clock.time = 0.25;
    p.tick_springs(0.0, &s, KEY);
    assert_eq!(p.preview_live(&s).pose, fresh(0.25));
}

#[test]
fn without_springs_the_live_preview_is_the_plain_one() {
    let mut s = scene(default_gravity());
    s.rig.constraints.clear();
    let mut p = PoseMode::new(&s);
    assert!(!p.tick_springs(DT, &s, KEY));
    assert_eq!(p.preview_live(&s).pose, p.preview(&s).pose);
}

#[test]
fn settle_physics_writes_the_settled_pose_back_into_fk() {
    let s = scene(default_gravity());
    let mut p = PoseMode::new(&s);
    // The FK rest pose points b1 along +X; settling lets gravity droop it.
    assert!(p.settle_physics(&s));
    let want = (9.81f64 / 100.0).atan();
    let d = droop(&s, &p.fk);
    assert!((d - want).abs() < 1e-3, "the working FK pose carries the droop: {d}");
    let d2 = droop(&s, &p.preview(&s).pose);
    assert!((d2 - want).abs() < 1e-3, "and the preview shows it: {d2}");
    // Settling again droops it one more gravity's worth (the target moved).
    assert!(p.settle_physics(&s));
    let d3 = droop(&s, &p.fk);
    assert!(d3 > d, "each settle adds its droop: {d} -> {d3}");
}

#[test]
fn settle_physics_without_springs_says_so() {
    let mut s = scene(default_gravity());
    s.rig.constraints.clear();
    let mut p = PoseMode::new(&s);
    assert!(!p.settle_physics(&s));
    assert_eq!(p.fk, ScenePose::rest(&s), "the pose is untouched");
}

#[test]
fn a_document_change_rebuilds_the_simulation() {
    let mut s = scene(default_gravity());
    let mut p = PoseMode::new(&s);
    p.tick_springs(DT, &s, KEY);
    let before = droop(&s, &p.preview_live(&s).pose);
    if let ConstraintKind::Spring { stiffness, .. } = &mut s.rig.constraints[0].kind {
        *stiffness = 25.0;
    }
    assert!(p.tick_springs(DT, &s, (1, 2)));
    let after = droop(&s, &p.preview_live(&s).pose);
    assert!(after > before * 2.0, "softer spring droops more: {before} -> {after}");
}


#[test]
fn add_jiggle_bone_adds_a_sprung_child_at_the_middle_in_one_undo_step() {
    let s = scene(default_gravity());
    let mut d = crate::document::Document::from_scene(s, None);
    let out = bw_core::rig_tools::add_jiggle_bone(&d.scene, SK, 0);
    d.apply_tool(out, &[]).unwrap();
    let sk = &d.scene.skeletons[0];
    let j = sk.bones.iter().position(|b| b.name == "b0_jiggle").expect("jiggle bone");
    assert_eq!(sk.bones[j].parent_index, 0);
    assert!((sk.bones[j].length - 0.25).abs() < 1e-9);
    let w = ScenePose::rest(&d.scene).skeletons[0].world(sk)[j];
    assert!(bw_math::length(sub([w[12], w[13], w[14]], [0.0, 0.25, 0.0])) < 1e-9, "head at the middle of b0");
    let c = d.scene.rig.constraints.iter().find(|c| c.owner.bone == sk.bones[j].id).expect("its spring");
    assert_eq!((c.kind.type_name(), c.name.as_str()), ("spring", "b0_jiggle_spring"));
    assert!(validate(&d.scene).iter().all(|i| i.level != IssueLevel::Error));
    // A second one gets its own name.
    let out = bw_core::rig_tools::add_jiggle_bone(&d.scene, SK, 0);
    d.apply_tool(out, &[]).unwrap();
    assert!(d.scene.skeletons[0].bones.iter().any(|b| b.name == "b0_jiggle_2"));
    assert!(d.undo().unwrap() && d.undo().unwrap());
    assert_eq!(d.scene.skeletons[0].bones.len(), 2);
    assert_eq!(d.scene.rig.constraints.len(), 1);
}

#[test]
fn the_rig_panel_shows_spring_fields_and_the_jiggle_button() {
    use crate::tests::{registry, run_ui};
    let mut st = crate::studio::Studio::new(registry());
    st.doc = crate::document::Document::from_scene(scene(default_gravity()), None);
    st.doc.click_bone(crate::document::BoneRef { skeleton: 0, bone: 1 }, false);
    st.set_pose_mode(true);
    st.open_tab(crate::studio::Tab::Rig);
    let ctx = eframe::egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut st, &ctx, Vec::new());
    let out = run_ui(&mut st, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for want in ["Add jiggle bone", "stiffness (N/m)", "damping", "mass (kg)", "swing limit", "move limit"] {
        assert!(labels.iter().any(|l| l.contains(want)), "missing {want:?} in {labels:?}");
    }
    // Studio's frame loop drives the springs: the tip droops in the viewport pose.
    for _ in 0..3 {
        run_ui(&mut st, &ctx, Vec::new());
    }
    let scene = st.doc.scene.clone();
    let live = st.pose.as_mut().expect("pose mode").preview_live(&scene);
    assert!((droop(&scene, &live.pose) - (9.81f64 / 100.0).atan()).abs() < 1e-3, "droop {}", droop(&scene, &live.pose));
}