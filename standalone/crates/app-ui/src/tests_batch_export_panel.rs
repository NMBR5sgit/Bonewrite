//! Export targets, Export all and Batch export… (ADR-0069) through the
//! Studio harness: the target list in the Export panel, results per
//! target, the overwrite rule, undo, presets, the project round trip and a
//! cancelled batch over real fixtures.

use crate::document::Document;
use crate::studio::Studio;
use crate::tests::registry;
use bw_builtins::batch::{self, Status, TARGETS_KEY, Target, TargetList};
use bw_templates::Target as TemplateTarget;
use eframe::egui;
use std::path::{Path, PathBuf};

fn biped() -> Document {
    let t = bw_templates::builtin().templates.into_iter().find(|t| t.id == "biped").expect("built-in biped");
    let mut d = Document::default();
    d.generate_template(&t, &Default::default(), &Default::default(), TemplateTarget::NewSkeleton { name: "biped".into() }).unwrap();
    d
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_ui_batch_{tag}_{}", std::process::id()));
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

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn node<'a>(out: &'a egui::FullOutput, role: egui::accesskit::Role, label: &str) -> &'a egui::accesskit::Node {
    nodes(out)
        .iter()
        .map(|(_, n)| n)
        .find(|n| n.role() == role && n.label() == Some(label))
        .unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)))
}

fn rect_of(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let b = node(out, role, label).bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

/// A very tall screen, so the whole Export panel (targets included) is laid out.
fn run_tall(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 4000.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn click(s: &mut Studio, ctx: &egui::Context, label: &str) -> egui::FullOutput {
    let out = settle(s, ctx);
    let pos = rect_of(&out, egui::accesskit::Role::Button, label).center();
    run_tall(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_tall(s, ctx, vec![press(pos, true)]);
    run_tall(s, ctx, vec![press(pos, false)])
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_tall(s, ctx, Vec::new());
    run_tall(s, ctx, Vec::new())
}

/// The biped with the Export panel open; presets and outputs under `dir`.
fn studio(dir: &Tmp) -> (Studio, egui::Context) {
    let mut s = Studio::new(registry());
    s.doc = biped();
    s.export.preset_dir = Some(dir.0.join("export-profiles"));
    s.export.reload();
    s.batch.preset_dir = Some(dir.0.join("export-targets"));
    s.open_export();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    (s, ctx)
}

/// Store `targets` and `out` in the project, as the panel does.
fn set_targets(s: &mut Studio, ctx: &egui::Context, targets: &[(&str, Option<&str>)], out: &Path, pattern: &str) {
    settle(s, ctx);
    s.batch.list.targets = targets.iter().map(|(f, p)| Target::new(f, *p)).collect();
    s.batch.out_dir_text = out.display().to_string();
    s.batch.pattern_text = pattern.into();
    s.batch.take_text().unwrap();
    s.batch.store(&mut s.doc).unwrap();
}

fn statuses(s: &Studio) -> Vec<Status> {
    s.batch.last.as_ref().expect("a finished run").outputs().map(|(_, o)| o.status).collect()
}

#[test]
fn the_targets_section_edits_the_project_list_with_undo() {
    let dir = Tmp::new("section");
    let (mut s, ctx) = studio(&dir);
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    for want in
        ["Export targets", "Output folder", "File name pattern", "Add target", "Export all", "Replace existing files", "Batch export…", "Target list presets"]
    {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    assert!(node(&out, egui::accesskit::Role::Button, "Export all").is_disabled(), "nothing to export without targets");
    assert!(!s.doc.scene.extensions.data.contains_key(TARGETS_KEY), "an empty list is not stored");

    s.export.select("unity");
    let steps = s.doc.history.undo_labels().len();
    click(&mut s, &ctx, "Add target");
    let out = settle(&mut s, &ctx);
    assert_eq!(s.batch.list.targets, [Target::new("fbx", Some("unity"))], "a new target takes the selected profile and its format");
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1, "one undo step");
    assert_eq!(TargetList::from_scene(&s.doc.scene).unwrap().unwrap().0.targets.len(), 1, "stored in the project");
    let l = labels(&out);
    assert!(l.iter().any(|x| x == "Target 1 format") && l.iter().any(|x| x == "Target 1 profile") && l.iter().any(|x| x == "Remove target 1"), "{l:?}");

    click(&mut s, &ctx, "Add target");
    assert_eq!(s.batch.list.targets.len(), 2);
    let out = click(&mut s, &ctx, "Remove target 1");
    assert_eq!(s.batch.list.targets.len(), 1, "{:?} {:?}", s.batch.message, labels(&out).iter().filter(|l| l.contains("arget")).collect::<Vec<_>>());
    s.doc.undo().unwrap();
    settle(&mut s, &ctx);
    assert_eq!(s.batch.list.targets.len(), 2, "undo brings the removed target back into the panel");

    s.batch.pattern_text = "{name}.{nope}".into();
    assert!(s.batch.take_text().unwrap_err().contains("unknown placeholder"));
}

#[test]
fn export_all_writes_every_target_and_shows_each_result() {
    let dir = Tmp::new("all");
    let (mut s, ctx) = studio(&dir);
    let out_dir = dir.0.join("out");
    // The third target fails (no exporter for .xyz); the others still run.
    set_targets(&mut s, &ctx, &[("glb", Some("godot")), ("fbx", Some("unity")), ("xyz", None), ("bonewrite", None)], &out_dir, "{profile}/{name}.{ext}");
    let bones = s.doc.scene.skeletons[0].bones.len();
    let reports = s.doc.reports.len();
    click(&mut s, &ctx, "Export all");
    assert!(s.batch.running(), "the run is stepped, one output per frame");
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("Export all: ")) && l.iter().any(|x| x == "Cancel"), "progress and Cancel while running: {l:?}");
    s.finish_batch();
    assert_eq!(statuses(&s), [Status::Written, Status::Written, Status::Failed, Status::Written]);
    for f in ["godot/untitled.glb", "unity/untitled.fbx", "none/untitled.bonewrite"] {
        assert!(out_dir.join(f).is_file(), "{f}");
    }
    assert!(s.status.contains("3 written, 1 not written"), "{}", s.status);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), bones, "the document is not changed by the profiles");
    assert!(s.doc.reports.len() >= reports + 5, "the profile and export reports go to the Fidelity report window");

    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "untitled → .glb (godot): written"), "{l:?}");
    assert!(l.iter().any(|x| x == "untitled → .xyz (none): failed"), "{l:?}");
    assert!(l.iter().any(|x| x == "no exporter for extension 'xyz'"), "a failed result is open with its error: {l:?}");
    assert!(l.iter().any(|x| x == &format!("File: {}", out_dir.join("none").join("untitled.xyz").display())), "{l:?}");
    let last = s.batch.last.as_ref().unwrap();
    let glb = last.inputs[0].outputs[0].report.as_ref().unwrap();
    assert!(glb.entries.iter().any(|e| e.code == batch::TARGETS_NOT_WRITTEN), "each result has its own fidelity report: {}", glb.to_text());
    assert_eq!(last.inputs[0].outputs[1].profile_step.as_ref().unwrap().name, "unity");

    // The re-imported glTF keeps the rig and not the project's target list.
    let back = registry().import(&out_dir.join("godot/untitled.glb"), Default::default()).unwrap().scene;
    assert!(!back.skeletons.is_empty() && !back.extensions.data.contains_key(TARGETS_KEY));
    // The project copy does keep it.
    let (project, _) = bw_project::load(&out_dir.join("none/untitled.bonewrite")).unwrap();
    assert_eq!(TargetList::from_scene(&project).unwrap().unwrap().0, s.batch.list);
}

#[test]
fn existing_files_are_replaced_only_when_asked() {
    let dir = Tmp::new("overwrite");
    let (mut s, ctx) = studio(&dir);
    set_targets(&mut s, &ctx, &[("glb", None)], &dir.0, "{name}.{ext}");
    let file = dir.0.join("untitled.glb");
    std::fs::write(&file, b"keep me").unwrap();
    click(&mut s, &ctx, "Export all");
    s.finish_batch();
    assert_eq!(statuses(&s), [Status::Exists]);
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    let out = settle(&mut s, &ctx);
    let pos = rect_of(&out, egui::accesskit::Role::CheckBox, "Replace existing files").center();
    run_tall(&mut s, &ctx, vec![egui::Event::PointerMoved(pos)]);
    run_tall(&mut s, &ctx, vec![press(pos, true)]);
    run_tall(&mut s, &ctx, vec![press(pos, false)]);
    assert!(s.batch.overwrite);
    click(&mut s, &ctx, "Export all");
    s.finish_batch();
    assert_eq!(statuses(&s), [Status::Written]);
    assert_ne!(std::fs::read(&file).unwrap(), b"keep me");
}

#[test]
fn the_list_survives_a_project_round_trip_and_newer_lists_are_kept() {
    let dir = Tmp::new("project");
    let (mut s, ctx) = studio(&dir);
    set_targets(&mut s, &ctx, &[("glb", Some("web")), ("fbx", Some("unreal"))], &dir.0.join("o"), "{name}-{profile}.{ext}");
    let file = dir.0.join("hero.bonewrite");
    s.doc.save_project(&file).unwrap();
    let mut t = Studio::new(registry());
    assert!(t.open_path(&file), "{}", t.status);
    t.open_export();
    settle(&mut t, &ctx);
    assert_eq!(t.batch.list, s.batch.list);
    assert_eq!(t.batch.pattern_text, "{name}-{profile}.{ext}");
    assert!(t.batch.out_dir_text.ends_with('o'));

    // A list written by a newer build: shown read-only, never rewritten.
    let mut scene = s.doc.scene.clone();
    let newer = serde_json::json!({ "schema": "bonewrite.export-targets/2", "targets": [{ "format": "glb", "variant": "lod1" }] });
    scene.extensions.data.insert(TARGETS_KEY.into(), newer.clone());
    let newer_file = dir.0.join("newer.bonewrite");
    bw_project::save(&scene, &newer_file).unwrap();
    assert!(t.open_path(&newer_file));
    let l = labels(&settle(&mut t, &ctx));
    assert!(l.iter().any(|x| x.starts_with("Read-only: ") && x.contains("newer")), "{l:?}");
    assert!(t.batch.store(&mut t.doc).is_err() && !t.export_all());
    assert_eq!(t.doc.scene.extensions.data[TARGETS_KEY], newer);
}

#[test]
fn target_lists_save_and_load_as_presets() {
    let dir = Tmp::new("presets");
    let (mut s, ctx) = studio(&dir);
    set_targets(&mut s, &ctx, &[("glb", Some("godot"))], &dir.0, batch::DEFAULT_PATTERN);
    let p = s.save_target_preset("engines").unwrap();
    assert!(p.ends_with("export-targets/engines.json") || p.ends_with("export-targets\\engines.json"));
    assert_eq!(s.batch.presets, ["engines"]);
    s.batch.list.targets.clear();
    s.batch.store(&mut s.doc).unwrap();
    s.load_target_preset("engines").unwrap();
    assert_eq!(TargetList::from_scene(&s.doc.scene).unwrap().unwrap().0.targets, [Target::new("glb", Some("godot"))]);
    assert!(s.save_target_preset("bad name").is_err());
}

#[test]
fn batch_export_reads_each_file_fresh_and_can_be_cancelled() {
    let dir = Tmp::new("dialog");
    let inputs = dir.0.join("in");
    std::fs::create_dir_all(&inputs).unwrap();
    for f in ["chain_3bone.glb", "cylinder_2bone.glb", "quadruped_skeleton.glb"] {
        std::fs::copy(fixture(f), inputs.join(f)).unwrap();
    }
    let (mut s, ctx) = studio(&dir);
    let out_dir = dir.0.join("out");
    set_targets(&mut s, &ctx, &[("glb", Some("web")), ("usda", None)], &out_dir, batch::DEFAULT_PATTERN);
    let doc_bones = s.doc.scene.skeletons[0].bones.len();

    s.open_batch_dialog();
    s.batch.inputs_text = format!("{}\n", inputs.display());
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Inputs") && l.iter().any(|x| x == "Start"), "{l:?}");
    assert!(l.iter().any(|x| x == "Targets: .glb (web), .usda (none)"), "{l:?}");
    click(&mut s, &ctx, "Start");
    assert!(s.batch.running());
    s.finish_batch();
    let report = s.batch.last.as_ref().unwrap();
    assert_eq!(report.summary.written, 6, "{:?}", report.outputs().map(|(_, o)| &o.error).collect::<Vec<_>>());
    let reg = registry();
    for f in ["chain_3bone_web.glb", "cylinder_2bone_none.usda", "quadruped_skeleton_web.glb"] {
        let back = reg.import(&out_dir.join(f), Default::default()).unwrap_or_else(|e| panic!("{f}: {e}")).scene;
        assert!(!back.skeletons.is_empty(), "{f}");
    }
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), doc_bones, "the open document is not touched");

    // Cancel after the first output: the rest is reported, not written.
    s.batch.overwrite = true;
    assert!(s.start_batch_export());
    assert!(s.tick_batch() && s.tick_batch(), "read the first input, write its first output");
    // Each frame steps once more (2 here), so 4 of 9 steps are done.
    let out = settle(&mut s, &ctx);
    assert!(!node(&out, egui::accesskit::Role::Button, "Cancel").is_disabled());
    s.cancel_batch();
    s.finish_batch();
    let r = s.batch.last.as_ref().unwrap();
    assert!(r.cancelled, "{}", s.status);
    assert!(r.summary.cancelled > 0 && r.summary.written < 6, "{:?}", r.summary);
    assert!(s.status.contains("(cancelled)"), "{}", s.status);

    // A missing input is reported (its outputs skipped), like the CLI's exit code 3.
    s.batch.inputs_text = dir.0.join("nothing-here.glb").display().to_string();
    assert!(s.start_batch_export());
    s.finish_batch();
    assert_eq!(s.batch.last.as_ref().unwrap().summary.inputs_failed, 1);
    assert_eq!(statuses(&s), [Status::Skipped, Status::Skipped]);
    s.batch.inputs_text = dir.0.join("*.nothing").display().to_string();
    assert!(!s.start_batch_export(), "a pattern that matches nothing is refused");
    s.batch.inputs_text.clear();
    assert!(!s.start_batch_export());
}
