//! Headless Studio tests: document flow (open → edit → undo → export), scene
//! evaluation and picking, and the egui UI run without a window, including
//! the AccessKit probe (P0-7).

use crate::document::{BoneRef, Document, Selection};
use crate::scene_view::SceneView;
use crate::studio::Studio;
use bw_plugin_host::{Registry, Trust};
use bw_render::OrbitCamera;
use eframe::egui;
use glam::Vec2;
use std::path::{Path, PathBuf};

pub(crate) fn registry() -> Registry {
    let none: [PathBuf; 0] = [];
    let (r, failed) = bw_builtins::registry(Trust::default(), &none);
    assert!(failed.is_empty(), "{failed:?}");
    r
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

/// A fixture GLB with at least one skeleton.
pub(crate) fn rigged_fixture() -> PathBuf {
    let reg = registry();
    let mut found: Vec<PathBuf> = std::fs::read_dir(fixtures())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "glb"))
        .collect();
    found.sort();
    found
        .into_iter()
        .find(|p| Document::open(&reg, p).is_ok_and(|d| d.scene.skeletons.iter().any(|s| s.bones.len() > 1) && d.scene.meshes.iter().any(|m| m.skin.is_some())))
        .expect("a skinned fixture")
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_{}_{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn open_edit_undo_redo_and_dirty_state() {
    let reg = registry();
    let mut d = Document::open(&reg, &rigged_fixture()).unwrap();
    assert!(!d.is_dirty());
    assert!(!d.reports.is_empty());
    let b = BoneRef { skeleton: 0, bone: 1 };
    let before = d.bone(b).unwrap().rest_local;
    d.rotate_bone(b, [0.0, 0.0, 1.0], 0.5).unwrap();
    assert!(d.is_dirty());
    assert!(d.title().ends_with(" *"));
    let after = d.bone(b).unwrap().rest_local;
    assert_ne!(after.r, before.r);
    assert_eq!(after.t, before.t, "rotation leaves translation alone");
    assert!(d.undo().unwrap());
    assert_eq!(d.bone(b).unwrap().rest_local, before);
    assert!(!d.is_dirty());
    assert!(d.redo().unwrap());
    assert_eq!(d.bone(b).unwrap().rest_local, after);
    assert!(!d.redo().unwrap());

    d.reset_to_bind(b).unwrap();
    assert_eq!(d.bone(b).unwrap().rest_local, d.bone(b).unwrap().bind_local);

    let missing = BoneRef { skeleton: 0, bone: 10_000 };
    assert!(d.rotate_bone(missing, [1.0, 0.0, 0.0], 0.1).is_err());
    let steps = d.history.undo_labels().len();
    assert!(d.rotate_bone(b, [0.0, 0.0, 0.0], 0.1).is_err(), "zero axis");
    assert!(d.rotate_bone(b, [1.0, 0.0, 0.0], f64::NAN).is_err(), "NaN angle");
    assert_eq!(d.history.undo_labels().len(), steps, "rejected edits record no undo step");
}

#[test]
fn open_failure_keeps_the_document_and_reports() {
    let reg = registry();
    let mut s = Studio::new(reg);
    let bad = tmp("bad").join("broken.glb");
    std::fs::write(&bad, b"glTF\x02\x00\x00\x00garbage").unwrap();
    assert!(!s.open_path(&bad));
    assert!(s.status.starts_with("Open failed"), "{}", s.status);
    assert!(s.doc.scene.meshes.is_empty());
    assert!(!s.open_path(&tmp("bad").join("nope.unknownext")));
}

#[test]
fn m0_round_trip_import_edit_export_reimport() {
    let reg = registry();
    let src = rigged_fixture();
    let mut d = Document::open(&reg, &src).unwrap();
    let b = BoneRef { skeleton: 0, bone: 1 };
    d.rotate_bone(b, [1.0, 0.0, 0.0], 0.25).unwrap();
    let edited = d.bone(b).unwrap().rest_local;

    let dir = tmp("rt");
    let glb = dir.join("edited.glb");
    d.export(&reg, &glb, false).unwrap();
    let back = Document::open(&reg, &glb).unwrap();
    let r = back.bone(b).unwrap().rest_local;
    for k in 0..4 {
        assert!((r.r[k] - edited.r[k]).abs() < 1e-6, "rotation survives export: {:?} vs {:?}", r.r, edited.r);
    }

    // Project save/load is exact and clears the dirty flag.
    let proj = dir.join("edited.bonewrite");
    d.export(&reg, &proj, false).unwrap();
    assert!(!d.is_dirty());
    assert_eq!(d.project_path.as_deref(), Some(proj.as_path()));
    let p = Document::open(&reg, &proj).unwrap();
    assert_eq!(p.bone(b).unwrap().rest_local, edited);
}

#[test]
fn rotating_a_bone_deforms_the_skinned_mesh() {
    let reg = registry();
    let mut d = Document::open(&reg, &rigged_fixture()).unwrap();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let mesh = d.scene.meshes.iter().position(|m| m.skin.is_some()).unwrap();
    let before = v.deformed[mesh].positions.clone();
    assert_eq!(before.len(), d.scene.meshes[mesh].positions.len());
    assert!(!v.bones.is_empty());
    let segs_before = v.bones.clone();
    // Rotate the root bone so every influenced vertex moves.
    d.rotate_bone(BoneRef { skeleton: 0, bone: 0 }, [0.0, 0.0, 1.0], 1.0).unwrap();
    v.evaluate(&d.scene);
    assert_ne!(v.deformed[mesh].positions, before);
    assert_ne!(v.bones, segs_before);
    assert_eq!(v.vertices(mesh).len(), before.len());
    assert!(v.vertices(usize::MAX).is_empty());
    assert!(v.bounds().is_some());
}

#[test]
fn bone_picking_finds_the_nearest_segment() {
    let reg = registry();
    let d = Document::open(&reg, &rigged_fixture()).unwrap();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let mut cam = OrbitCamera::default();
    let (lo, hi) = v.bounds().unwrap();
    cam.frame(lo, hi);
    let size = Vec2::new(800.0, 600.0);
    let s = v.bones.iter().find(|s| s.head.distance(s.tail) > 1e-4).unwrap();
    let mid = cam.project((s.head + s.tail) * 0.5, size).unwrap().0;
    let picked = v.pick_bone(&cam, mid, size, 8.0).unwrap();
    // Several bones may overlap on screen; the pick must be within reach.
    let ps = v.bones.iter().find(|x| x.bone == picked).unwrap();
    let (a, b) = (cam.project(ps.head, size).unwrap().0, cam.project(ps.tail, size).unwrap().0);
    assert!(bw_render::point_segment_distance(mid, a, b) <= 8.0);
    assert_eq!(v.pick_bone(&cam, Vec2::new(-1e4, -1e4), size, 8.0), None);
    // Imported bones use the default shape: one line each.
    assert_eq!(v.bone_lines(&d.scene, &[picked]).len(), v.bones.len() * 2);
}

#[test]
fn empty_scene_evaluates_and_has_no_bounds() {
    let mut v = SceneView::default();
    v.evaluate(&bw_ir::IrScene::default());
    assert!(v.items.is_empty() && v.bones.is_empty());
    assert_eq!(v.bounds(), None);
}

pub(crate) fn run_ui(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
        events,
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    // No painter headless: discard font-atlas uploads explicitly (egui
    // panics when unapplied texture deltas are dropped).
    out.textures_delta.clear();
    out
}

/// P0-7: the UI is exposed to assistive technology through AccessKit.
#[test]
fn headless_ui_and_accesskit_probe() {
    let mut s = Studio::new(registry());
    assert!(s.open_path(&rigged_fixture()));
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut out = run_ui(&mut s, &ctx, Vec::new());
    out = if out.platform_output.accesskit_update.is_some() { out } else { run_ui(&mut s, &ctx, Vec::new()) };
    let update = out.platform_output.accesskit_update.expect("accesskit tree update");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().map(str::to_string).or_else(|| n.value().map(str::to_string))).collect();
    for want in ["File", "Edit", "View", "Scene", "Inspector"] {
        assert!(labels.iter().any(|l| l == want), "missing accessible label {want:?} in {labels:?}");
    }
    assert!(labels.iter().any(|l| l.contains("Skeleton")), "outliner exposes the skeleton");
    assert!(labels.iter().any(|l| l.starts_with("3D viewport:") && l.contains("Nothing selected")), "viewport summary in {labels:?}");

    // Selecting a bone is reflected in the viewport's accessible summary.
    s.doc.selection = Some(Selection::Bone(BoneRef { skeleton: 0, bone: 0 }));
    let bone = s.doc.scene.skeletons[0].bones[0].name.clone();
    let out = run_ui(&mut s, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit tree update");
    let summary = update.nodes.iter().filter_map(|(_, n)| n.label()).find(|l| l.starts_with("3D viewport:")).map(str::to_string);
    assert_eq!(summary, Some(s.viewport_summary(false)));
    assert!(summary.unwrap().ends_with(&format!("Selected bone: {bone}. Rendering unavailable")));

    // Ctrl+Z with nothing to undo is harmless; then select, edit, undo via keyboard.
    s.doc.selection = Some(Selection::Bone(BoneRef { skeleton: 0, bone: 0 }));
    s.doc.rotate_bone(BoneRef { skeleton: 0, bone: 0 }, [0.0, 1.0, 0.0], 0.3).unwrap();
    assert!(s.doc.history.can_undo());
    let ctrl_z = egui::Event::Key { key: egui::Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
    run_ui(&mut s, &ctx, vec![ctrl_z]);
    assert!(!s.doc.history.can_undo(), "Ctrl+Z undid the edit: {}", s.status);
    assert!(!s.doc.is_dirty());
}

/// The Open dialog lists every extension a built-in importer reads.
#[test]
fn open_dialog_lists_every_builtin_import_extension() {
    let s = Studio::new(registry());
    let exts = s.import_filter();
    eprintln!("open filter: {exts:?}");
    for e in ["glb", "gltf", "vrm", "wrl", "x3d", "fbx", "obj", "3mf", "bonewrite"] {
        assert!(exts.iter().any(|x| x == e), "{e} missing from {exts:?}");
    }
}