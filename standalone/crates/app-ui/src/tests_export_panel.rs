//! The Export panel (ADR-0057): the registered tab and its help topic, the
//! profile picker and preview through AccessKit, validation before writing,
//! the export itself (the document never changes) and "Save as preset".

use crate::document::Document;
use crate::studio::{Studio, Tab};
use crate::tests::registry;
use bw_templates::Target;
use eframe::egui;
use std::path::PathBuf;

fn biped() -> Document {
    let t = bw_templates::builtin().templates.into_iter().find(|t| t.id == "biped").expect("built-in biped");
    let mut d = Document::default();
    d.generate_template(&t, &Default::default(), &Default::default(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    d
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_ui_export_{tag}_{}", std::process::id()));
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

fn node<'a>(out: &'a egui::FullOutput, role: egui::accesskit::Role, label: &str) -> &'a egui::accesskit::Node {
    nodes(out).iter().map(|(_, n)| n).find(|n| n.role() == role && n.label() == Some(label)).unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)))
}

fn rect_of(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let b = node(out, role, label).bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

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

/// The biped in the Studio with the Export panel open and presets in `dir`.
fn panel_studio(dir: &Tmp) -> (Studio, egui::Context) {
    let mut s = Studio::new(registry());
    s.doc = biped();
    s.export.preset_dir = Some(dir.0.join("export-profiles"));
    s.export.reload();
    s.open_export();
    (s, accesskit_ctx())
}

fn non_deform(d: &Document) -> Vec<String> {
    d.scene.skeletons[0].bones.iter().filter(|b| !b.deform).map(|b| b.name.clone()).collect()
}

#[test]
fn the_panel_is_a_registered_tab_with_a_help_topic() {
    let spec = Tab::Export.spec().expect("registered");
    assert_eq!((spec.title, spec.closeable, spec.help), ("Export", true, "Export profiles"));
    assert!(crate::help::topic_for_tab(Tab::Export) != crate::help::topic_for_tab(Tab::Viewport), "the user guide has an 'Export profiles' section");
    assert!(Studio::new(registry()).tab_open(Tab::Export), "open in the default layout");
}

#[test]
fn picking_a_profile_previews_the_changes_and_changes_nothing() {
    let dir = Tmp::new("preview");
    let (mut s, ctx) = panel_studio(&dir);
    let l = labels(&settle(&mut s, &ctx));
    for want in ["Export profile", "Output file", "Browse…", "Reload presets", "Export", "Preset name", "Save preset"] {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    assert!(l.iter().any(|x| x == "Preview: no changes"), "generic changes nothing: {l:?}");
    assert!(s.export.path_text.ends_with("untitled.glb"), "{}", s.export.path_text);
    let removed = non_deform(&s.doc);
    assert!(!removed.is_empty(), "the biped has IK controls");
    let steps = s.doc.history.undo_labels().len();
    let bones = s.doc.scene.skeletons[0].bones.len();

    assert!(s.export.select("unity"));
    assert!(s.export.path_text.ends_with("untitled.fbx"), "the output follows the profile's format: {}", s.export.path_text);
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == &format!("Removed bones ({})", removed.len())), "{l:?}");
    assert!(l.iter().any(|x| x.contains(&removed[0]) && x.contains("not a deform bone")), "{l:?}");
    assert!(l.iter().any(|x| x.starts_with("PROFILE_IMPORT_SETTINGS")), "findings are listed: {l:?}");

    assert!(s.export.select("godot"));
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("Renamed bones (")), "{l:?}");
    assert!(l.iter().any(|x| x.contains("→ Hips")), "{l:?}");
    assert_eq!((s.doc.history.undo_labels().len(), s.doc.scene.skeletons[0].bones.len()), (steps, bones), "previewing changes nothing");
    assert!(!s.export.select("no-such-profile"));
}

#[test]
fn the_export_button_writes_the_prepared_copy() {
    let dir = Tmp::new("write");
    let (mut s, ctx) = panel_studio(&dir);
    let out_path = dir.0.join("biped.fbx");
    s.export.select("unreal");
    s.export.path_text = out_path.display().to_string();
    let out = settle(&mut s, &ctx);
    let reports = s.doc.reports.len();
    let removed = non_deform(&s.doc);
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::Button, "Export").center());
    assert!(out_path.is_file(), "status: {}", s.status);
    assert!(s.status.contains("with profile 'unreal'") && s.status.contains("bone(s) removed"), "{}", s.status);
    assert_eq!(s.doc.reports.len(), reports + 2, "the profile report, then the export report");
    assert!(s.doc.reports[reports].to_text().contains("PROFILE_BONE_REMOVED"));
    assert_eq!(non_deform(&s.doc), removed, "the document keeps its control bones");
    let back = registry().import(&out_path, Default::default()).unwrap().scene;
    let names: Vec<&str> = back.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| b.name.as_str())).collect();
    assert!(removed.iter().all(|r| !names.contains(&r.as_str())), "{names:?}");
    assert_eq!(back.skeletons[0].bones.iter().filter(|b| b.parent_index < 0).count(), 1);
}

#[test]
fn profile_errors_block_the_export_until_forced() {
    let dir = Tmp::new("block");
    let presets = dir.0.join("export-profiles");
    std::fs::create_dir_all(&presets).unwrap();
    std::fs::write(presets.join("strict.json"), r#"{"name":"strict","engine":"unreal","single_root":"require"}"#).unwrap();
    let (mut s, ctx) = panel_studio(&dir);
    assert!(s.export.select("strict"), "{:?}", s.export.profiles.iter().map(|p| &p.0.name).collect::<Vec<_>>());
    s.export.path_text = dir.0.join("strict.fbx").display().to_string();
    let out = settle(&mut s, &ctx);
    assert!(labels(&out).iter().any(|x| x.starts_with("PROFILE_MULTIPLE_ROOTS")), "{:?}", labels(&out));
    assert!(node(&out, egui::accesskit::Role::Button, "Export").is_disabled(), "validation blocks the write");
    assert!(!s.export_with_selected_profile());
    assert!(!dir.0.join("strict.fbx").exists());
    let out = settle(&mut s, &ctx);
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::CheckBox, "Write despite errors").center());
    assert!(s.export.force);
    let out = settle(&mut s, &ctx);
    assert!(!node(&out, egui::accesskit::Role::Button, "Export").is_disabled());
    assert!(s.export_with_selected_profile(), "{}", s.status);
    assert!(dir.0.join("strict.fbx").is_file());
}

#[test]
fn save_as_preset_writes_a_reusable_profile() {
    let dir = Tmp::new("preset");
    let (mut s, ctx) = panel_studio(&dir);
    s.export.select("godot");
    s.export.preset_name = "my-godot".into();
    let out = settle(&mut s, &ctx);
    click_tall(&mut s, &ctx, rect_of(&out, egui::accesskit::Role::Button, "Save preset").center());
    let file = dir.0.join("export-profiles").join("my-godot.json");
    assert!(file.is_file(), "{:?}", s.export.message);
    assert_eq!(s.export.profile, "my-godot", "the new preset is selected");
    let p = bw_core::export_profile::load_file(&file).unwrap();
    assert!(p.humanoid_names && p.max_influences == Some(8));
    assert!(s.export.profiles.iter().any(|(p, src)| p.name == "my-godot" && *src == "preset"));
    let e = s.export.save_preset("unity").unwrap_err();
    assert!(e.contains("PROFILE_READ_ONLY"), "{e}");
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("Preset 'my-godot' saved")), "{l:?}");
}
