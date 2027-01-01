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

/// The centre of the first node labelled `label`, whatever its role.
fn centre_of(out: &egui::FullOutput, label: &str) -> egui::Pos2 {
    let (_, n) = nodes(out).iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("no {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0)
}

/// Foot locking (ADR-0071) through the panel: off by default, opened and
/// turned on with the pointer, its settings reach the request, and the
/// retarget reports what it locked.
#[test]
fn foot_locking_is_set_in_the_panel_and_reported() {
    let (mut s, ctx) = panel_studio();
    let reg = registry();
    s.retarget.load(&reg, &bvh()).unwrap();
    s.retarget.name = "locked_walk".into();
    assert!(!s.retarget.request().options.foot_lock.enabled, "off by default");
    let out = settle(&mut s, &ctx);
    click_tall(&mut s, &ctx, centre_of(&out, "Foot locking"));
    let out = settle(&mut s, &ctx);
    let enable = "Lock feet in contact (pin them with two-bone IK)";
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::CheckBox, enable).center());
    assert!(s.retarget.foot_lock.enabled, "the checkbox turns it on");
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    for want in [
        "Left foot",
        "Right foot",
        "Left hand",
        "Right hand",
        "Contact height (leg lengths)",
        "Contact speed (leg lengths per second)",
        "Release factor (hysteresis)",
        "Shortest contact (seconds)",
        "Blend keys",
        "Set the ground height (otherwise the lowest rest joint)",
    ] {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    // Hands are off by default; a click adds one.
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::CheckBox, "Left hand").center());
    assert_eq!(s.retarget.foot_lock.effectors, [bw_rig_engine::Effector::LeftFoot, bw_rig_engine::Effector::RightFoot, bw_rig_engine::Effector::LeftHand]);
    s.retarget.foot_lock.effectors.retain(|e| e.is_foot());
    s.retarget.foot_lock.blend_frames = 2;
    s.retarget.use_ground = true;
    s.retarget.ground = 0.0;
    let req = s.retarget.request();
    assert_eq!((req.options.foot_lock.enabled, req.options.foot_lock.blend_frames, req.options.foot_lock.ground), (true, 2, Some(0.0)));

    let out = settle(&mut s, &ctx);
    let steps = s.doc.history.undo_labels().len();
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::Button, "Retarget clip").center());
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1, "one undo step");
    assert!(s.doc.scene.animations.iter().any(|c| c.name == "locked_walk"));
    let text = s.doc.reports.last().unwrap().to_text();
    assert!(text.contains("RETARGET_FOOT_LOCK"), "{text}");
    assert!(s.status.contains("contact(s) locked"), "{}", s.status);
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
fn check_retarget_scores_the_result_before_committing() {
    let d = biped();
    let (clips, steps) = (d.scene.animations.len(), d.history.undo_labels().len());
    let reg = registry();
    let m = crate::studio::retarget_panel::read_motion(&reg, &bvh()).unwrap();
    let req = bw_core::retarget::request_from_json(&serde_json::json!({ "name": "q_walk" })).unwrap();
    let q = d.check_retarget_quality(&m.scene, &req).unwrap();
    assert!((0.0..=1.0).contains(&q.score), "score {}", q.score);
    assert!(q.issues.iter().all(|i| !i.suggestion.is_empty()));
    assert_eq!((d.scene.animations.len(), d.history.undo_labels().len()), (clips, steps), "checking changes nothing");

    // Unmapping the root is a bone count mismatch, and it is reported.
    let root = d.scene.skeletons[0].bones[0].name.clone();
    let req = bw_core::retarget::request_from_json(&serde_json::json!({ "name": "q_walk", "map": { root.as_str(): null } })).unwrap();
    let q = d.check_retarget_quality(&m.scene, &req).unwrap();
    assert!(q.issues.iter().any(|i| i.code == bw_rig_engine::retarget_quality::QualityCode::BoneCountMismatch && i.message.contains(&root)), "{:?}", q.issues);
    assert!(q.score < 1.0);

    // The panel shows it: one click, no undo step.
    let (mut s, ctx) = panel_studio();
    s.retarget.load(&reg, &bvh()).unwrap();
    let out = settle(&mut s, &ctx);
    let steps = s.doc.history.undo_labels().len();
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::Button, "Check retarget").center());
    assert!(s.retarget.quality.is_some());
    assert_eq!(s.doc.history.undo_labels().len(), steps);
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("Retarget quality")), "{l:?}");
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

#[test]
fn a_loaded_motion_is_kept_in_the_motion_library_and_browse_opens_there() {
    let root = std::env::temp_dir().join(format!("bw_motion_panel_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let lib = root.join("motions");
    let (mut s, ctx) = panel_studio();
    s.enable_motion_library(&lib);
    assert!(!lib.exists(), "nothing is created before it is needed");
    assert_eq!(s.retarget.browse_dir(), Some(lib.clone()), "Browse… opens in the library");
    assert!(lib.is_dir(), "which is created for it");
    let reg = registry();
    s.retarget.load(&reg, &bvh()).unwrap();
    let kept = lib.join("walk_cycle.bvh");
    assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(bvh()).unwrap(), "a byte-for-byte copy");
    assert_eq!(s.retarget.motion.as_ref().unwrap().path, kept, "the motion points at the copy");
    assert_eq!(s.retarget.path_text, kept.display().to_string());
    assert!(s.retarget.library_note.as_deref().unwrap().starts_with("Kept in the motion library"), "{:?}", s.retarget.library_note);
    let (_, map) = s.retarget.preview(&s.doc.scene).unwrap();
    assert!(map.mapped() > 10, "the copy retargets like the original: {} mapped", map.mapped());
    // Loading it again from the library: no second copy.
    s.retarget.load(&reg, &kept).unwrap();
    assert_eq!(s.retarget.library_note.as_deref(), Some("Loaded from the motion library."));
    // A file that does not import is not kept.
    let bad = root.join("broken.bvh");
    std::fs::write(&bad, "not a bvh").unwrap();
    assert!(s.retarget.load(&reg, &bad).is_err());
    let names: Vec<String> = std::fs::read_dir(&lib).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names, ["walk_cycle.bvh"], "only the good motion, once");
    // The panel shows where it went and offers the folder.
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Open motion library"), "{l:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn without_a_library_a_motion_loads_in_place() {
    let (mut s, _) = panel_studio();
    s.retarget.load(&registry(), &bvh()).unwrap();
    assert_eq!(s.retarget.motion.as_ref().unwrap().path, bvh());
    assert_eq!((s.retarget.library_note.as_ref(), s.retarget.browse_dir()), (None, None));
}
#[test]
fn humanoid_names_set_by_hand_let_a_rig_with_plain_bone_names_retarget() {
    let (mut s, _) = panel_studio();
    let reg = registry();
    s.retarget.load(&reg, &bvh()).unwrap();
    let (_, named) = s.retarget.preview(&s.doc.scene).unwrap();
    // The owner's kind of rig: bone, bone_01, ... and no humanoid names.
    // The template's neck carries no humanoid name (it matches by name), so
    // the owner names it by hand like every other bone.
    let humanoid: Vec<Option<String>> =
        s.doc.scene.skeletons[0].bones.iter().map(|b| b.standard_map.get("humanoid").cloned().or_else(|| (b.name == "neck_01").then(|| "neck".to_string()))).collect();
    for (i, b) in s.doc.scene.skeletons[0].bones.iter_mut().enumerate() {
        b.name = if i == 0 { "bone".into() } else { format!("bone_{i:02}") };
        b.standard_map.remove("humanoid");
    }
    let (_, plain) = s.retarget.preview(&s.doc.scene).unwrap();
    assert!(plain.mapped() < 4, "plain names match almost nothing: {} of {}", plain.mapped(), named.mapped());
    for (i, h) in humanoid.iter().enumerate() {
        if let Some(h) = h {
            s.doc.set_humanoid(crate::document::BoneRef { skeleton: 0, bone: i }, Some(h)).unwrap();
        }
    }
    let (_, fixed) = s.retarget.preview(&s.doc.scene).unwrap();
    let lost: Vec<_> = named.entries.iter().filter(|e| e.source_bone.is_some()).filter(|e| fixed.entries.iter().find(|f| f.target_bone == e.target_bone).is_none_or(|f| f.source_bone.is_none())).map(|e| (e.target_name.clone(), e.source_name.clone(), e.rule)).collect();
    assert_eq!(fixed.mapped(), named.mapped(), "the humanoid names alone bring the whole map back; lost {lost:?}");
    assert!(fixed.entries.iter().filter(|e| e.source_bone.is_some()).all(|e| e.rule == Some(bw_rig_engine::retarget::MapRule::Humanoid) || e.rule == Some(bw_rig_engine::retarget::MapRule::HumanoidAlias) || e.rule == Some(bw_rig_engine::retarget::MapRule::Structure)), "{:?}", fixed.entries.iter().map(|e| (&e.target_name, e.rule)).collect::<Vec<_>>());
}
#[test]
fn the_library_is_the_folder_the_user_chose_and_it_survives_a_restart() {
    let root = std::env::temp_dir().join(format!("bw_motion_choose_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (settings, default, mine) = (root.join("data").join("settings.json"), root.join("data").join("motions"), root.join("My motions"));
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::copy(bvh(), mine.join("walk_cycle.bvh")).unwrap();
    let (mut s, ctx) = panel_studio();
    s.enable_settings_file(&settings);
    s.enable_motion_library(&default);
    assert_eq!(s.retarget.library.as_ref(), Some(&default), "without a choice: the user data folder");
    assert!(s.set_motion_library(&root.join("nowhere")).unwrap_err().contains("not a folder"));
    assert_eq!(s.retarget.library.as_ref(), Some(&default), "a missing folder changes nothing");
    s.set_motion_library(&mine).unwrap();
    assert_eq!(s.retarget.browse_dir(), Some(mine.clone()), "Browse… opens in the chosen folder");
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| *x == format!("Motion library: {}", mine.display())), "the panel shows it: {l:?}");
    assert!(l.iter().any(|x| x == "Choose library folder…"), "{l:?}");
    // A motion already there is used where it is: nothing is copied.
    let reg = registry();
    s.retarget.load(&reg, &mine.join("walk_cycle.bvh")).unwrap();
    assert_eq!(s.retarget.motion.as_ref().unwrap().path, mine.join("walk_cycle.bvh"));
    assert_eq!(std::fs::read_dir(&mine).unwrap().count(), 1, "no copy in the chosen folder");
    assert!(!default.exists(), "and nothing in the default one");
    // The next start uses the chosen folder, not the default.
    let (mut s2, _) = panel_studio();
    s2.enable_settings_file(&settings);
    s2.enable_motion_library(&default);
    assert_eq!(s2.retarget.library.as_ref(), Some(&mine), "the choice is kept in {}", settings.display());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_library_lists_its_motions_and_one_click_loads_one() {
    let root = std::env::temp_dir().join(format!("bw_motion_list_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let lib = root.join("Motions");
    std::fs::create_dir_all(lib.join("Dance").join("textures")).unwrap();
    std::fs::copy(bvh(), lib.join("walk_cycle.bvh")).unwrap();
    std::fs::copy(bvh(), lib.join("Dance").join("Salsa.bvh")).unwrap();
    // Not motions: an image, a text file, a plain mesh.
    std::fs::write(lib.join("Dance").join("textures").join("skin.png"), [0u8]).unwrap();
    std::fs::write(lib.join("readme.txt"), "hi").unwrap();
    std::fs::write(lib.join("prop.obj"), "v 0 0 0").unwrap();
    let (mut s, ctx) = panel_studio();
    s.enable_motion_library(&lib);
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    assert!(l.iter().any(|x| x == "Motions in the library (2)"), "{l:?}");
    for want in ["Dance/Salsa.bvh", "walk_cycle.bvh"] {
        assert!(l.iter().any(|x| x == want), "{want} listed: {l:?}");
    }
    for not in ["skin.png", "Dance/textures/skin.png", "readme.txt", "prop.obj"] {
        assert!(!l.iter().any(|x| x == not), "{not} is not a motion: {l:?}");
    }
    assert_eq!(crate::motion_library::list(&lib, &s.import_filter()), [lib.join("Dance").join("Salsa.bvh"), lib.join("walk_cycle.bvh")], "sorted by the name shown");
    // One click loads it, from where it is.
    let steps = s.doc.history.undo_labels().len();
    click_tall(&mut s, &ctx, centre_of(&out, "Dance/Salsa.bvh"));
    let m = s.retarget.motion.as_ref().expect("the clicked motion is loaded");
    assert_eq!(m.path, lib.join("Dance").join("Salsa.bvh"));
    assert!(s.status.starts_with("Motion loaded"), "{}", s.status);
    assert_eq!(s.doc.history.undo_labels().len(), steps, "loading changes nothing in the scene");
    let (_, map) = s.retarget.preview(&s.doc.scene).unwrap();
    assert!(map.mapped() > 10, "and it is ready to retarget: {} mapped", map.mapped());
    assert_eq!(std::fs::read_dir(&lib).unwrap().count(), 4, "nothing copied");
    // A motion added to the folder shows after Refresh.
    std::fs::copy(bvh(), lib.join("Jog.bvh")).unwrap();
    let out = settle(&mut s, &ctx);
    assert!(labels(&out).iter().any(|x| x == "Motions in the library (2)"), "the list is not read every frame");
    click_tall(&mut s, &ctx, centre_of(&out, "Refresh"));
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Motions in the library (3)") && l.iter().any(|x| x == "Jog.bvh"), "{l:?}");
    let _ = std::fs::remove_dir_all(&root);
}