//! Setting textures by hand (ADR-0076 amendment): a material's base colour
//! texture from a file, and missing textures from a chosen folder; one
//! undo step each, kept by a saved project, offered in the Inspector.

use crate::document::{Document, Selection};
use crate::studio::Studio;
use crate::tests::registry;
use bw_ir::{IrImage, IrMaterial, IrMesh, IrNode, IrScene, IrTextureRef, Submesh};
use eframe::egui;
use std::path::{Path, PathBuf};

fn png() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/blend/textures/ext.png")).unwrap()
}

fn tmp(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("bw_ui_tex_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// One triangle with two materials: `skin` names a missing `skin.png`,
/// `cloth` has no texture.
fn scene() -> IrScene {
    let mut s = IrScene::default();
    s.meshes.push(IrMesh {
        id: 1,
        name: "body".into(),
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]],
        indices: vec![0, 1, 2, 1, 3, 2],
        uvs: vec![vec![[0.0; 2]; 4]],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }, Submesh { start: 3, count: 3, material: Some(1) }],
        ..Default::default()
    });
    s.nodes.push(IrNode { id: 1, name: "body".into(), parent: None, local: bw_math::Trs::IDENTITY, mesh: Some(1), skeleton: None, tags: Vec::new(), visible: true });
    s.materials = vec![
        IrMaterial { name: "skin".into(), base_color_texture: Some(IrTextureRef { uv_set: 0, ..IrTextureRef::new(0) }), ..Default::default() },
        IrMaterial { name: "cloth".into(), ..Default::default() },
    ];
    s.images = vec![IrImage { name: "skin.png".into(), uri: Some("skin.png".into()), ..Default::default() }];
    s
}

#[test]
fn a_texture_file_fills_a_missing_image_or_is_added_as_one_undo_step() {
    let dir = tmp("set");
    let file = dir.join("Painted.png");
    std::fs::write(&file, png()).unwrap();
    let mut d = Document::from_scene(scene(), None);
    let s0 = d.scene.clone();
    let mats = d.mesh_materials(1);
    assert_eq!(mats.iter().map(|m| (m.name.as_str(), m.base_color.clone())).collect::<Vec<_>>(), [("skin", Some((0, "skin.png".into(), false))), ("cloth", None)]);
    // The missing image is filled in place.
    d.set_base_color_texture(0, &file).unwrap();
    assert_eq!(d.scene.images.len(), 1);
    assert_eq!((d.scene.images[0].data.clone(), d.scene.images[0].mime_type.as_str()), (png(), "image/png"));
    assert_eq!(d.missing_images(), 0);
    // A material without a texture gets a new image.
    d.set_base_color_texture(1, &file).unwrap();
    assert_eq!(d.scene.images.len(), 2);
    assert_eq!(d.scene.materials[1].base_color_texture.map(|r| r.image), Some(1));
    assert!(d.is_dirty());
    // Each was one undo step.
    d.undo().unwrap();
    assert_eq!(d.scene.images.len(), 1);
    assert!(d.scene.materials[1].base_color_texture.is_none());
    d.undo().unwrap();
    assert_eq!(d.scene, s0);
    d.redo().unwrap();
    d.redo().unwrap();
    // A saved project keeps the bytes.
    let proj = dir.join("p.bonewrite");
    d.save_project(&proj).unwrap();
    let (loaded, _) = bw_project::load(&proj).unwrap();
    assert_eq!(loaded.images, d.scene.images);
    // Not an image: refused, nothing changes.
    let txt = dir.join("notes.png");
    std::fs::write(&txt, "not a picture").unwrap();
    let before = d.scene.clone();
    assert!(d.set_base_color_texture(0, &txt).unwrap_err().contains("not a PNG"));
    assert!(d.set_base_color_texture(9, &file).is_err());
    assert_eq!(d.scene, before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_textures_are_filled_from_a_chosen_folder() {
    let dir = tmp("find");
    std::fs::create_dir_all(dir.join("pack/Textures")).unwrap();
    std::fs::write(dir.join("pack/Textures/SKIN.png"), png()).unwrap();
    let mut s = Studio::new(registry());
    s.adopt(Document::from_scene(scene(), None));
    s.find_textures_in(&dir.join("pack"));
    assert_eq!(s.doc.scene.images[0].data, png());
    assert!(s.status.starts_with("Found 1 of 1 missing textures"), "{}", s.status);
    assert!(s.doc.reports.last().unwrap().entries.iter().any(|e| e.code == "TEXTURES_FOUND_NEARBY"));
    s.doc.undo().unwrap();
    assert!(s.doc.scene.images[0].data.is_empty(), "one undo step");
    // Nothing to find: no edit, the status says so.
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let rev = s.doc.history.revision();
    s.find_textures_in(&dir.join("empty"));
    assert!(s.status.starts_with("Found 0 of 1"), "{}", s.status);
    assert_eq!(s.doc.history.revision(), rev);
    s.find_textures_in(&dir.join("missing"));
    assert!(s.status.starts_with("Find textures failed"), "{}", s.status);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_inspector_lists_a_meshs_materials_with_the_texture_button() {
    let mut s = Studio::new(registry());
    s.adopt(Document::from_scene(scene(), None));
    s.doc.selection = Some(Selection::Node(1));
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let input = || egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0))), ..Default::default() };
    ctx.run_ui(input(), |ui| s.show(ui, None)).textures_delta.clear();
    let mut out = ctx.run_ui(input(), |ui| s.show(ui, None));
    out.textures_delta.clear();
    let labels: Vec<String> =
        out.platform_output.accesskit_update.as_ref().unwrap().nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    assert!(labels.iter().any(|l| l == "base colour: skin.png (missing)"), "{labels:?}");
    assert!(labels.iter().any(|l| l == "no base colour texture"), "{labels:?}");
    assert_eq!(labels.iter().filter(|l| *l == "Set base colour texture…").count(), 2, "{labels:?}");
}
