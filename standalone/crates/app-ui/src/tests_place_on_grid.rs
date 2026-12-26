//! Place on grid in the Studio (ADR-0067): the off-grid notice after an
//! import (shown for an off-grid model, not for a grounded one, a project
//! or with the setting off), its buttons driven by pointer clicks through
//! AccessKit bounds, undo, the Edit menu actions, and the viewport bounds
//! agreeing with the core's drawn bounds. Files are temp copies of the
//! fixtures; the real user data dir is never touched.

use crate::document::Document;
use crate::scene_view::SceneView;
use crate::settings::Settings;
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use bw_core::placement::{PlaceOptions, drawn_bounds, offset_scene};
use bw_ir::IrScene;
use bw_plugin_host::OpOptions;
use eframe::egui;
use std::path::{Path, PathBuf};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_ui_grid_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

/// The grounded fixture moved 150 m down (and a little sideways), written as
/// a GLB the Studio then imports.
fn off_grid_glb(dir: &Path) -> PathBuf {
    let reg = registry();
    let mut s = reg.import(&fixture("cylinder_2bone.glb"), OpOptions::default()).unwrap().scene;
    offset_scene(&s, [0.0, -150.0, 0.0]).unwrap().cmd.apply(&mut s).unwrap();
    let out = dir.join("under.glb");
    reg.export(&s, &out, OpOptions::default()).unwrap();
    out
}

fn min_y(s: &IrScene) -> f64 {
    drawn_bounds(s).placement().unwrap().0[1]
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output.accesskit_update.as_ref().expect("accesskit").nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn centre_of(out: &egui::FullOutput, label: &str) -> egui::Pos2 {
    let u = out.platform_output.accesskit_update.as_ref().expect("accesskit");
    let (_, n) = u.nodes.iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("no node {label:?}"));
    let b = n.bounds().unwrap_or_else(|| panic!("{label:?} has no bounds"));
    egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32)
}

fn click(s: &mut Studio, ctx: &egui::Context, at: egui::Pos2) {
    let none = egui::Modifiers::NONE;
    run_ui(s, ctx, vec![egui::Event::PointerMoved(at)]);
    let b = egui::PointerButton::Primary;
    run_ui(s, ctx, vec![egui::Event::PointerButton { pos: at, button: b, pressed: true, modifiers: none }]);
    run_ui(s, ctx, vec![egui::Event::PointerButton { pos: at, button: b, pressed: false, modifiers: none }]);
}

/// Two frames: the AccessKit tree settles over the first ones.
fn frame(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_ui(s, ctx, vec![]);
    run_ui(s, ctx, vec![])
}

fn ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

#[test]
fn the_notice_appears_for_an_off_grid_import_and_not_for_a_grounded_one() {
    let tmp = Tmp::new("notice");
    let ctx = ctx();
    let mut s = Studio::new(registry());
    assert!(s.open_path(&fixture("cylinder_2bone.glb")));
    assert_eq!(s.grid_notice, None, "a grounded model is not offered");
    assert!(!labels(&frame(&mut s, &ctx)).iter().any(|l| l == "Off the grid"));

    assert!(s.open_path(&off_grid_glb(&tmp.0)));
    let msg = s.grid_notice.clone().expect("an off-grid model is offered");
    assert_eq!(msg, "This model sits 150 m below the grid.");
    assert!(!s.doc.history.can_undo(), "nothing moved by itself");
    assert!(min_y(&s.doc.scene) < -149.0);
    let ls = labels(&frame(&mut s, &ctx));
    for want in ["Off the grid", msg.as_str(), "Place on grid", "Leave as is"] {
        assert!(ls.iter().any(|l| l == want), "{want:?} in {ls:?}");
    }
    // Opening another (grounded) file hides it again.
    assert!(s.open_path(&fixture("cylinder_2bone.glb")));
    assert_eq!(s.grid_notice, None);
}

#[test]
fn place_on_grid_grounds_the_model_frames_it_and_undo_restores() {
    let tmp = Tmp::new("place");
    let ctx = ctx();
    let mut s = Studio::new(registry());
    assert!(s.open_path(&off_grid_glb(&tmp.0)));
    let before = s.doc.scene.clone();
    let out = frame(&mut s, &ctx);
    click(&mut s, &ctx, centre_of(&out, "Place on grid"));
    assert_eq!(s.grid_notice, None, "the notice closes");
    assert!(min_y(&s.doc.scene).abs() < 1e-5, "grounded: {}", min_y(&s.doc.scene));
    assert!(s.status.starts_with("Placed on grid: moved 150 m"), "{}", s.status);
    assert!(s.doc.is_dirty() && s.doc.history.undo_labels().last().is_some_and(|l| *l == "Place on grid"), "{:?}", s.doc.history.undo_labels());
    // The camera is framed on the placed model.
    frame(&mut s, &ctx);
    let (lo, hi) = s.view.bounds().unwrap();
    assert!((s.camera.target - (lo + hi) * 0.5).length() < 1e-3, "camera target {:?} frames {lo:?}..{hi:?}", s.camera.target);
    assert!(!labels(&frame(&mut s, &ctx)).iter().any(|l| l == "Off the grid"));

    // Ctrl+Z restores the scene exactly.
    let ctrl_z = egui::Event::Key { key: egui::Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
    run_ui(&mut s, &ctx, vec![ctrl_z]);
    assert_eq!(s.doc.scene, before, "undo restores: {}", s.status);
    assert!(!s.doc.is_dirty());
}

#[test]
fn leave_as_is_leaves_the_model_untouched() {
    let tmp = Tmp::new("leave");
    let ctx = ctx();
    let mut s = Studio::new(registry());
    assert!(s.open_path(&off_grid_glb(&tmp.0)));
    let before = s.doc.scene.clone();
    let out = frame(&mut s, &ctx);
    click(&mut s, &ctx, centre_of(&out, "Leave as is"));
    assert_eq!(s.grid_notice, None);
    assert_eq!(s.doc.scene, before);
    assert!(!s.doc.history.can_undo() && !s.doc.is_dirty());
    assert!(!labels(&frame(&mut s, &ctx)).iter().any(|l| l == "Off the grid"));
}

#[test]
fn projects_and_the_setting_off_are_not_offered() {
    let tmp = Tmp::new("quiet");
    let glb = off_grid_glb(&tmp.0);
    let mut s = Studio::new(registry());
    s.settings = Settings { offer_place_on_grid: false, ..Settings::default() };
    assert!(s.open_path(&glb));
    assert_eq!(s.grid_notice, None, "turned off in Settings");

    // A project keeps the place it was saved at ("Leave as is" sticks).
    let mut s = Studio::new(registry());
    let proj = tmp.0.join("under.bonewrite");
    assert!(s.open_path(&glb));
    s.leave_off_grid();
    assert!(s.export_path(&proj));
    assert!(s.open_path(&proj));
    assert_eq!(s.grid_notice, None, "projects are not offered");
    assert!(min_y(&s.doc.scene) < -149.0);
}

#[test]
fn the_edit_menu_actions_ground_or_place_and_are_saved_and_exported() {
    let tmp = Tmp::new("menu");
    let mut s = Studio::new(registry());
    assert!(s.open_path(&off_grid_glb(&tmp.0)));
    let (lo0, hi0) = drawn_bounds(&s.doc.scene).placement().unwrap();
    s.place_on_grid(PlaceOptions::GROUND);
    let (lo, hi) = drawn_bounds(&s.doc.scene).placement().unwrap();
    assert!(lo[1].abs() < 1e-5);
    assert!((lo[0] - lo0[0]).abs() < 1e-9 && (hi[2] - hi0[2]).abs() < 1e-9, "x and z stay");
    assert_eq!(s.grid_notice, None);
    s.place_on_grid(PlaceOptions::GROUND);
    assert!(s.status.starts_with("Already on the grid"), "{}", s.status);
    assert_eq!(s.doc.history.undo_labels().len(), 1, "a no-op adds no undo step");

    // A real edit: the project and an export both carry it.
    let proj = tmp.0.join("placed.bonewrite");
    let glb = tmp.0.join("placed.glb");
    assert!(s.export_path(&proj) && s.export_path(&glb));
    let reg = registry();
    for p in [&proj, &glb] {
        let d = Document::open(&reg, p).unwrap();
        assert!(min_y(&d.scene).abs() < 1e-4, "{}: {}", p.display(), min_y(&d.scene));
    }
}

/// The viewport frames exactly what the core grounds: `SceneView::bounds`
/// is the union of the core's drawn mesh and bone bounds.
#[test]
fn viewport_bounds_match_the_core_drawn_bounds() {
    let reg = registry();
    for name in [
        "chain_3bone.glb",
        "cylinder_2bone.glb",
        "quadruped_skeleton.glb",
        "multiroot_skeleton.glb",
        "rigid_parts_piston.glb",
        "morph_cube.glb",
        "shear_node.glb",
        "walk_cycle.bvh",
    ] {
        let d = Document::open(&reg, &fixture(name)).unwrap();
        let mut v = SceneView::default();
        v.evaluate(&d.scene);
        let (vlo, vhi) = v.bounds().unwrap();
        let (clo, chi) = drawn_bounds(&d.scene).union().unwrap();
        let size = (vhi - vlo).length().max(1.0);
        for k in 0..3 {
            assert!((f64::from(vlo[k]) - clo[k]).abs() <= 1e-5 * f64::from(size), "{name} min {vlo:?} vs {clo:?}");
            assert!((f64::from(vhi[k]) - chi[k]).abs() <= 1e-5 * f64::from(size), "{name} max {vhi:?} vs {chi:?}");
        }
    }
}
