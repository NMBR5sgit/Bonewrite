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

/// A stored RAR 5 archive of `(name, bytes)` files (format note:
/// <https://www.rarlab.com/technote.htm>; the builtins tests check the
/// same layout against 7-Zip and bsdtar).
fn write_rar(path: &Path, files: &[(&str, &[u8])]) {
    fn vint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn crc32(data: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    fn block(body: &[u8], out: &mut Vec<u8>) {
        let mut h = Vec::new();
        vint(body.len() as u64, &mut h);
        h.extend_from_slice(body);
        out.extend(crc32(&h).to_le_bytes());
        out.extend(h);
    }
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    block(&[1, 0, 0], &mut out);
    for (name, data) in files {
        let mut b = Vec::new();
        for v in [2, 0x0002, data.len() as u64, 0x0004, data.len() as u64, 0o100644] {
            vint(v, &mut b);
        }
        b.extend(crc32(data).to_le_bytes());
        for v in [0, 1, name.len() as u64] {
            vint(v, &mut b);
        }
        b.extend_from_slice(name.as_bytes());
        block(&b, &mut out);
        out.extend_from_slice(data);
    }
    block(&[5, 0, 0], &mut out);
    std::fs::write(path, out).unwrap();
}

#[test]
fn a_dropped_rar_opens_its_model_or_the_picker() {
    let t = Tmp::new("rar");
    let (glb, obj) = (fixture("chain_3bone.glb"), fixture("quad_ngon.obj"));
    let one = t.0.join("one.rar");
    write_rar(&one, &[("source/model.glb", &glb), ("readme.txt", b"hi")]);
    let (mut s, ctx) = studio();
    run(&mut s, &ctx, Vec::new(), vec![one.clone()]);
    assert!(s.zip_pick.is_none());
    assert!(s.status.starts_with("Opened"), "{}", s.status);
    assert_eq!(s.doc.source.as_deref(), Some(one.as_path()));
    assert!(!s.doc.scene.skeletons.is_empty());
    assert!(s.doc.reports.last().unwrap().entries[0].message.contains("'one.rar'"));
    let two = t.0.join("two.rar");
    write_rar(&two, &[("extra/quad.obj", &obj), ("source/model.glb", &glb)]);
    run(&mut s, &ctx, Vec::new(), vec![two]);
    let pick = s.zip_pick.as_ref().expect("the picker is shown");
    assert_eq!(pick.listing.candidates.iter().map(|c| c.entry.as_str()).collect::<Vec<_>>(), ["source/model.glb", "extra/quad.obj"]);
    assert!(s.import_filter().contains(&"rar".to_string()), "File > Open offers .rar");
}

#[test]
fn every_kind_of_file_studio_reads_can_be_dropped() {
    use crate::studio::drop_files::DropKind;
    let t = Tmp::new("kinds");
    let (s, _) = studio();
    let rar_named_dat = t.0.join("pack.dat");
    write_rar(&rar_named_dat, &[("m.glb", &fixture("chain_3bone.glb"))]);
    let cases = [
        ("model.glb", DropKind::Open),
        ("MODEL.FBX", DropKind::Open),
        ("scene.gltf", DropKind::Open),
        ("rig.vrm", DropKind::Open),
        ("motion.bvh", DropKind::Open),
        ("x.obj", DropKind::Open),
        ("save.bonewrite", DropKind::Open),
        ("pack.zip", DropKind::Open),
        ("pack.RAR", DropKind::Open),
        ("rig.bwskel", DropKind::Skeleton),
        ("tool.rigplugin", DropKind::Plugin),
        ("skin.PNG", DropKind::Image),
        ("skin.jpeg", DropKind::Image),
        ("guess.json", DropKind::Suggestion),
        ("notes.txt", DropKind::Unsupported),
    ];
    for (name, kind) in cases {
        assert_eq!(s.drop_kind(&t.0.join(name)), kind, "{name}");
    }
    assert_eq!(s.drop_kind(&t.0), DropKind::Open, "a folder");
    assert_eq!(s.drop_kind(&rar_named_dat), DropKind::Unsupported, "archives are known by name");
    // Every importer's extension opens.
    for ext in s.import_filter() {
        assert_eq!(s.drop_kind(&t.0.join(format!("a.{ext}"))), DropKind::Open, "{ext}");
    }
}

#[test]
fn dropped_skeletons_plugins_images_and_suggestions_go_to_their_buttons() {
    let t = Tmp::new("routes");
    let (mut s, ctx) = studio();
    let glb = t.0.join("model.glb");
    std::fs::write(&glb, fixture("chain_3bone.glb")).unwrap();
    assert!(s.open_path(&glb));
    let skel = t.0.join("rig.bwskel");
    s.doc.save_skeleton_file(0, &skel).unwrap();
    let with_meshes = !s.doc.scene.meshes.is_empty();

    // .bwskel on an empty scene: Load skeleton (one undo step).
    let (mut e, ectx) = studio();
    run(&mut e, &ectx, Vec::new(), vec![skel.clone()]);
    assert_eq!(e.doc.scene.skeletons.len(), 1, "{}", e.status);
    assert!(e.status.starts_with("Loaded skeleton"), "{}", e.status);
    e.doc.undo().unwrap();
    assert!(e.doc.scene.skeletons.is_empty());

    // .bwskel on a scene with meshes: the fit dialog.
    if with_meshes {
        run(&mut s, &ctx, Vec::new(), vec![skel.clone()]);
        assert!(s.fit.is_some(), "{}", s.status);
        s.fit = None;
    }

    // .rigplugin: the install review (this one is not a package).
    s.attach_plugin_store(&t.0.join("store"));
    let bogus = t.0.join("tool.rigplugin");
    std::fs::write(&bogus, b"not a package").unwrap();
    run(&mut s, &ctx, Vec::new(), vec![bogus]);
    assert!(s.pending_install.is_none());
    assert!(s.status.starts_with("Cannot install"), "{}", s.status);

    // .json: Load skeleton suggestion (after the open's Analyse finishes).
    while s.analysis_running() {
        s.poll_analysis(true);
    }
    let json = t.0.join("guess.json");
    std::fs::write(&json, b"{\"format\": \"something else\"}").unwrap();
    run(&mut s, &ctx, Vec::new(), vec![json]);
    assert_eq!(s.assist.suggestion.as_ref().map(|x| x.name.as_str()), Some("guess.json"), "{}", s.status);
    while s.analysis_running() {
        s.poll_analysis(true);
    }

    // Anything else says what Studio reads.
    run(&mut s, &ctx, Vec::new(), vec![t.0.join("notes.txt"), glb.clone()]);
    assert!(s.status.contains("cannot be read") && s.status.contains(".rar") && s.status.contains(".bwskel"), "{}", s.status);
    assert!(s.status.contains("only the first of 2"), "{}", s.status);
}

#[test]
fn a_dropped_image_textures_the_one_material_it_can_mean() {
    let t = Tmp::new("image");
    let png = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/blend/textures/ext.png");
    let (mut s, ctx) = studio();
    // No material: nothing changes, the status says why.
    run(&mut s, &ctx, Vec::new(), vec![png.clone()]);
    assert!(s.status.contains("no material"), "{}", s.status);
    // One material in the scene: it gets the texture (one undo step).
    let dir = t.0.join("m");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tri.obj"), "mtllib tri.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl skin\nf 1 2 3\n").unwrap();
    std::fs::write(dir.join("tri.mtl"), "newmtl skin\nKd 1 1 1\n").unwrap();
    assert!(s.open_path(&dir.join("tri.obj")), "{}", s.status);
    assert_eq!(s.doc.scene.materials.len(), 1);
    run(&mut s, &ctx, Vec::new(), vec![png.clone()]);
    assert!(s.status.starts_with("Texture set"), "{}", s.status);
    let mesh = s.doc.scene.meshes[0].id;
    let m = &s.doc.mesh_materials(mesh)[0];
    assert!(m.base_color.as_ref().is_some_and(|(_, _, has)| *has), "{m:?}");
    s.doc.undo().unwrap();
    assert!(s.doc.mesh_materials(mesh)[0].base_color.is_none(), "one undo step");
    // Two materials: ambiguous, a hint instead (selected mesh or not).
    std::fs::write(dir.join("quad.obj"), fixture("quad_ngon.obj")).unwrap();
    std::fs::write(dir.join("quad_ngon.mtl"), fixture("quad_ngon.mtl")).unwrap();
    assert!(s.open_path(&dir.join("quad.obj")), "{}", s.status);
    assert_eq!(s.doc.scene.materials.len(), 2);
    s.doc.selection = None;
    run(&mut s, &ctx, Vec::new(), vec![png.clone()]);
    assert!(s.status.contains("the scene has 2 materials"), "{}", s.status);
    let node = s.doc.scene.nodes.iter().find(|n| n.mesh.is_some()).map(|n| n.id).expect("a mesh node");
    s.doc.selection = Some(crate::document::Selection::Node(node));
    assert!(s.doc.selected_mesh().is_some());
    run(&mut s, &ctx, Vec::new(), vec![png]);
    assert!(s.status.contains("the selected mesh has 2 materials"), "{}", s.status);
}
