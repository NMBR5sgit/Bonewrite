//! The Retarget panel and the document commands behind it (ADR-0055): the
//! registered tab, loading the BVH fixture onto the built-in biped, the bone
//! map preview and overrides, the retarget and resample undo steps, and the
//! panel through AccessKit and pointer input.

use crate::document::Document;
use crate::document_retarget::{RESAMPLE_LABEL, RETARGET_LABEL};
use crate::studio::{Studio, Tab};
use crate::tests::registry;
use bw_ir::Interpolation;
use bw_templates::Target;
use eframe::egui;
use std::path::{Path, PathBuf};

fn bvh() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/walk_cycle.bvh")
}

fn biped() -> Document {
    let t = bw_templates::builtin().templates.into_iter().find(|t| t.id == "biped").expect("built-in biped");
    let mut d = Document::default();
    d.generate_template(&t, &Default::default(), &Default::default(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    d
}

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn rect_of(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let (_, n) =
        nodes(out).iter().find(|(_, n)| n.role() == role && n.label() == Some(label)).unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

/// One frame in a window tall enough for the whole panel.
fn run_tall(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn click_tall(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    run_tall(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_tall(s, ctx, vec![press(pos, true)]);
    run_tall(s, ctx, vec![press(pos, false)])
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_tall(s, ctx, Vec::new());
    run_tall(s, ctx, Vec::new())
}

fn panel_studio() -> (Studio, egui::Context) {
    let mut s = Studio::new(registry());
    s.doc = biped();
    s.open_tab(Tab::Retarget);
    (s, accesskit_ctx())
}

#[test]
fn the_panel_is_a_registered_tab_with_a_help_topic() {
    let spec = Tab::Retarget.spec().expect("registered");
    assert_eq!((spec.title, spec.closeable, spec.help), ("Retarget", true, "Retargeting"));
    assert!(crate::help::topic_for_tab(Tab::Retarget) != crate::help::topic_for_tab(Tab::Viewport));
    assert!(Studio::new(registry()).tab_open(Tab::Retarget), "open in the default layout");
}

#[test]
fn loading_the_bvh_previews_the_map_and_changes_nothing() {
    let (mut s, ctx) = panel_studio();
    let l = labels(&settle(&mut s, &ctx));
    for want in ["Motion file", "Load motion", "Browse…", "No motion file loaded."] {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    let steps = s.doc.history.undo_labels().len();
    let clips = s.doc.scene.animations.len();
    let reg = registry();
    s.retarget.load(&reg, &bvh()).unwrap();
    let l = labels(&settle(&mut s, &ctx));
    for want in
        ["Source clip", "Retarget clip", "Reset map", "In place (remove horizontal root motion)", "Align rest poses (T-pose onto A-pose)", "New clip name"]
    {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    assert!(l.iter().any(|x| x.ends_with("target bones mapped")), "{l:?}");
    assert!(l.iter().any(|x| x.starts_with("Hips (")), "the hips row names its source and rule: {l:?}");
    assert_eq!((s.doc.history.undo_labels().len(), s.doc.scene.animations.len()), (steps, clips), "previewing changes nothing");

    // An explicit "unmapped" override wins over the automatic map.
    let (_, map) = s.retarget.preview(&s.doc.scene).unwrap();
    let hips = map.entries.iter().find(|e| e.source_name.as_deref() == Some("Hips")).expect("hips mapped").target_name.clone();
    s.retarget.overrides.insert(hips.clone(), None);
    let (_, map) = s.retarget.preview(&s.doc.scene).unwrap();
    let e = map.entries.iter().find(|e| e.target_name == hips).unwrap();
    assert_eq!((e.source_name.as_deref(), e.rule), (None, None));
    // A source name that does not exist is reported, not guessed.
    s.retarget.overrides.insert(hips, Some("NoSuchBone".into()));
    assert!(s.retarget.preview(&s.doc.scene).unwrap_err().contains("RETARGET_MAP_NAME_UNKNOWN"));
}

#[test]
fn the_retarget_button_adds_one_clip_as_one_undo_step() {
    let (mut s, ctx) = panel_studio();
    let reg = registry();
    s.retarget.load(&reg, &bvh()).unwrap();
    s.retarget.name = "bvh_walk".into();
    let out = settle(&mut s, &ctx);
    let steps = s.doc.history.undo_labels().len();
    let reports = s.doc.reports.len();
    let button = rect_of(&out, egui::accesskit::Role::Button, "Retarget clip");
    click_tall(&mut s, &ctx, button.center());
    let clip = s.doc.scene.animations.iter().find(|c| c.name == "bvh_walk").expect("the retargeted clip");
    assert!(!clip.channels.is_empty());
    assert!(clip.channels.iter().all(|c| c.interpolation == Interpolation::Linear));
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1);
    assert_eq!(s.doc.history.undo_labels().last().copied(), Some(RETARGET_LABEL));
    assert!(s.doc.reports.len() >= reports + 2, "the import and the retarget reports are kept");
    let text = s.doc.reports.last().unwrap().to_text();
    assert!(text.contains("RETARGET_MAPPED") && text.contains("RETARGET_NO_CONTACT_SOLVE"), "{text}");
    assert_eq!(s.timeline.selected.as_deref(), Some("bvh_walk"));
    s.doc.undo().unwrap();
    assert!(s.doc.scene.animations.iter().all(|c| c.name != "bvh_walk"));
}

#[test]
fn resampling_is_one_undo_step_and_a_failure_is_reported() {
    let mut d = biped();
    let reg = registry();
    let m = crate::studio::retarget_panel::read_motion(&reg, &bvh()).unwrap();
    let req = bw_core::retarget::request_from_json(&serde_json::json!({ "name": "w" })).unwrap();
    let plan = d.retarget_from(&m.scene, &req).unwrap();
    assert_eq!(plan.clip_name, "w");
    let keys = d.resample_clip("w", 10.0).unwrap();
    assert!(keys >= 2, "{keys}");
    assert_eq!(d.history.undo_labels().last().copied(), Some(RESAMPLE_LABEL));
    let clip = d.scene.animations.iter().find(|c| c.name == "w").unwrap();
    assert!(clip.channels.iter().all(|c| c.times.len() == keys));
    d.undo().unwrap();
    assert!(d.scene.animations.iter().find(|c| c.name == "w").unwrap().channels[0].times.len() > keys, "undo restores the 24-frame clip");

    let before = d.reports.len();
    let e = d.resample_clip("no such clip", 10.0).unwrap_err();
    assert!(!e.is_empty());
    assert_eq!(d.reports.len(), before + 1, "the error report is kept");
    assert!(d.reports.last().unwrap().has_errors());

    // A motion without a skeleton cannot be retargeted; nothing changes.
    let clips = d.scene.animations.len();
    let err = d.retarget_from(&bw_ir::IrScene::default(), &bw_core::retarget::request_from_json(&serde_json::Value::Null).unwrap()).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(d.scene.animations.len(), clips);
}

#[test]
fn a_bad_motion_path_shows_an_error_in_the_panel() {
    let (mut s, ctx) = panel_studio();
    let reg = registry();
    assert!(s.retarget.load(&reg, Path::new("Z:/no/such/motion.bvh")).is_err());
    assert!(s.retarget.motion.is_none());
    s.retarget.error = Some("Cannot load the motion".into());
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Cannot load the motion"), "{l:?}");
}
