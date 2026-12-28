//! Opening `.zip` model archives in Studio (ADR-0070) through the harness:
//! a dropped archive with several models shows the picker with the rule's
//! choice first, a click picks another and Open opens it; one model opens
//! directly; a hostile archive opens nothing and shows the report.

use crate::studio::Studio;
use crate::tests::registry;
use eframe::egui;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_ui_zip_{tag}_{}", std::process::id()));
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

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)).unwrap()
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zw = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (n, d) in entries {
        zw.start_file(*n, o).unwrap();
        zw.write_all(d).unwrap();
    }
    zw.finish().unwrap();
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn run(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>, dropped: Vec<PathBuf>) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
        events,
        dropped_files: dropped.into_iter().map(|p| Arc::new(Dropped(p)) as egui::DroppedFileHandle).collect(),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

/// Centre of the first `role` widget whose label starts with `label`.
fn center(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Pos2 {
    let n = nodes(out)
        .iter()
        .map(|(_, n)| n)
        .find(|n| n.role() == role && n.label().is_some_and(|l| l.starts_with(label)))
        .unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32)
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

fn click(s: &mut Studio, ctx: &egui::Context, role: egui::accesskit::Role, label: &str) {
    run(s, ctx, Vec::new(), Vec::new());
    let out = run(s, ctx, Vec::new(), Vec::new());
    let pos = center(&out, role, label);
    run(s, ctx, vec![egui::Event::PointerMoved(pos)], Vec::new());
    run(s, ctx, vec![press(pos, true)], Vec::new());
    run(s, ctx, vec![press(pos, false)], Vec::new());
}

fn studio() -> (Studio, egui::Context) {
    let s = Studio::new(registry());
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    (s, ctx)
}

#[test]
fn a_dropped_archive_with_several_models_opens_the_picked_one() {
    let t = Tmp::new("pick");
    let (glb, obj) = (fixture("chain_3bone.glb"), fixture("quad_ngon.obj"));
    let z = t.0.join("pack.zip");
    write_zip(&z, &[("extra/quad.obj", &obj), ("source/model.glb", &glb), ("readme.txt", b"hi")]);
    let (mut s, ctx) = studio();
    run(&mut s, &ctx, Vec::new(), vec![z.clone()]);
    let pick = s.zip_pick.as_ref().expect("the picker is shown");
    let entries: Vec<&str> = pick.listing.candidates.iter().map(|c| c.entry.as_str()).collect();
    assert_eq!(entries, ["source/model.glb", "extra/quad.obj"], "the rule's choice first");
    assert_eq!(pick.selected, 0);
    assert!(s.doc.source.is_none(), "nothing opened yet");
    let out = run(&mut s, &ctx, Vec::new(), Vec::new());
    assert!(labels(&out).iter().any(|l| l.contains("holds 2 model files")), "{:?}", labels(&out));
    // Pick the OBJ, then Open.
    click(&mut s, &ctx, egui::accesskit::Role::RadioButton, "extra/quad.obj");
    assert_eq!(s.zip_pick.as_ref().map(|p| p.selected), Some(1));
    click(&mut s, &ctx, egui::accesskit::Role::Button, "Open");
    assert!(s.zip_pick.is_none());
    assert_eq!(s.doc.source.as_deref(), Some(z.as_path()));
    assert_eq!(s.doc.scene.meshes.len(), 1);
    assert!(s.doc.scene.skeletons.is_empty(), "the OBJ, not the GLB");
    let rep = s.doc.reports.last().unwrap();
    assert_eq!(rep.entries[0].code, "ZIP_ENTRY_IMPORTED");
    assert!(rep.entries[0].message.contains("chosen by the caller"));
    assert!(s.status.starts_with("Opened"), "{}", s.status);
    // The picker's Cancel leaves the document alone.
    s.open_path(&z);
    assert!(s.zip_pick.is_some());
    click(&mut s, &ctx, egui::accesskit::Role::Button, "Cancel");
    assert!(s.zip_pick.is_none());
    assert!(s.doc.scene.skeletons.is_empty(), "still the OBJ");
}

#[test]
fn one_model_opens_directly_and_a_hostile_archive_opens_nothing() {
    let t = Tmp::new("direct");
    let glb = fixture("chain_3bone.glb");
    let z = t.0.join("one.zip");
    write_zip(&z, &[("scene.glb", &glb), ("textures/a.txt", b"x")]);
    let (mut s, ctx) = studio();
    assert!(s.open_path(&z));
    assert!(s.zip_pick.is_none());
    assert!(!s.doc.scene.skeletons.is_empty());
    assert!(s.doc.reports.last().unwrap().entries[0].message.contains("chosen by the archive rule"));
    let bad = t.0.join("bad.zip");
    write_zip(&bad, &[("scene.glb", &glb), ("../evil.txt", b"x")]);
    let before = s.doc.scene.skeletons.len();
    run(&mut s, &ctx, Vec::new(), vec![bad]);
    assert!(s.zip_pick.is_none());
    assert!(s.status.starts_with("Open failed") && s.status.contains("'..'"), "{}", s.status);
    assert!(s.show_report);
    assert_eq!(s.doc.reports.last().unwrap().entries[0].code, "ZIP_UNSAFE_PATH");
    assert_eq!(s.doc.scene.skeletons.len(), before, "the open document is kept");
    // The file dialog offers archives.
    assert!(s.import_filter().contains(&"zip".to_string()));
}

#[test]
fn a_dropped_folder_opens_its_model_or_the_picker() {
    let t = Tmp::new("folder");
    let one = t.0.join("one");
    std::fs::create_dir_all(one.join("source")).unwrap();
    std::fs::write(one.join("source/model.glb"), fixture("chain_3bone.glb")).unwrap();
    std::fs::write(one.join("readme.txt"), "hi").unwrap();
    let (mut s, ctx) = studio();
    run(&mut s, &ctx, Vec::new(), vec![one.clone()]);
    assert!(s.zip_pick.is_none());
    assert!(s.status.starts_with("Opened"), "{}", s.status);
    assert_eq!(s.doc.source.as_deref(), Some(one.as_path()));
    assert!(!s.doc.scene.skeletons.is_empty());
    assert_eq!(s.doc.reports.last().unwrap().entries[0].code, "FOLDER_MODEL_IMPORTED");
    // Two models: the picker, titled for a folder; Open opens the choice.
    std::fs::write(one.join("quad.obj"), fixture("quad_ngon.obj")).unwrap();
    s.open_path(&one);
    let pick = s.zip_pick.as_ref().expect("the picker is shown");
    assert_eq!(pick.listing.candidates.iter().map(|c| c.entry.as_str()).collect::<Vec<_>>(), ["source/model.glb", "quad.obj"]);
    run(&mut s, &ctx, Vec::new(), Vec::new());
    let out = run(&mut s, &ctx, Vec::new(), Vec::new());
    assert!(labels(&out).iter().any(|l| l.contains("one holds 2 model files")), "{:?}", labels(&out));
    click(&mut s, &ctx, egui::accesskit::Role::RadioButton, "quad.obj");
    click(&mut s, &ctx, egui::accesskit::Role::Button, "Open");
    assert!(s.doc.scene.skeletons.is_empty(), "the OBJ, not the GLB");
    assert!(s.doc.reports.last().unwrap().entries[0].message.contains("chosen by the caller"));
    // An empty folder opens nothing and says why.
    let empty = t.0.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(!s.open_path(&empty));
    assert!(s.status.contains("has no model file"), "{}", s.status);
}
