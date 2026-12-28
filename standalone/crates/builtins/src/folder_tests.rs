//! Folder import and nearby-texture tests (ADR-0076), on real folders built
//! here from `assets/fixtures`.

use super::*;
use crate::batch;
use bw_plugin_host::Trust;

fn reg() -> Registry {
    let (reg, failed) = crate::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_folder_test_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

fn png() -> Vec<u8> {
    std::fs::read(fixtures().join("blend/textures/ext.png")).unwrap()
}

/// An FBX whose images name `Tex<i>.png` and carry no pixels, written to
/// `path`; returns the image file names.
fn textured_fbx(reg: &Registry, path: &Path) -> Vec<String> {
    let (mut src, _, _) = batch::import_one(reg, &fixtures().join("blend/packed_texture.blend"), None, None).unwrap();
    assert!(!src.images.is_empty());
    let names: Vec<String> = (0..src.images.len()).map(|i| format!("Tex{i}.png")).collect();
    for (img, n) in src.images.iter_mut().zip(&names) {
        img.data.clear();
        img.uri = Some(n.clone());
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    reg.export(&src, path, bw_plugin_host::OpOptions::default()).unwrap();
    names
}

/// Sketchfab layout: `X/source/model.fbx` + `X/textures/` (lower case).
fn sketchfab(reg: &Registry, x: &Path) -> Vec<String> {
    let names = textured_fbx(reg, &x.join("source/model.fbx"));
    std::fs::create_dir_all(x.join("textures")).unwrap();
    for n in &names {
        std::fs::write(x.join("textures").join(n.to_lowercase()), png()).unwrap();
    }
    std::fs::write(x.join("license.txt"), "CC-BY").unwrap();
    names
}

#[test]
fn a_model_file_gets_textures_from_a_textures_folder_beside_its_own() {
    let reg = reg();
    let x = scratch("nearby");
    sketchfab(&reg, &x);
    let (scene, rep, _) = batch::import_one(&reg, &x.join("source/model.fbx"), None, None).unwrap();
    assert!(scene.images.iter().all(|i| i.data == png()), "{}", rep.to_text());
    assert!(scene.images.iter().all(|i| i.mime_type == "image/png"));
    let found = rep.entries.iter().find(|e| e.code == "TEXTURES_FOUND_NEARBY").expect("reported");
    assert!(found.message.contains("'../textures/tex0.png'"), "{}", found.message);
    // The importer's own missing-image entries come first.
    let at = |c: &str| codes(&rep).iter().position(|x| *x == c);
    assert!(at("FBX_IMAGE_MISSING").unwrap() < at("TEXTURES_FOUND_NEARBY").unwrap(), "{}", rep.to_text());
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn textures_in_the_models_own_subfolders_win_over_those_beside_it() {
    let reg = reg();
    let x = scratch("own_first");
    let names = sketchfab(&reg, &x);
    let other = png().into_iter().rev().collect::<Vec<u8>>();
    std::fs::create_dir_all(x.join("source/maps/hi")).unwrap();
    std::fs::write(x.join("source/maps/hi").join(&names[0]), &other).unwrap();
    let (scene, rep, _) = batch::import_one(&reg, &x.join("source/model.fbx"), None, None).unwrap();
    assert_eq!(scene.images[0].data, other, "{}", rep.to_text());
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn an_unrelated_sibling_folder_and_hidden_files_are_not_searched() {
    let reg = reg();
    let x = scratch("unrelated");
    let names = textured_fbx(&reg, &x.join("source/model.fbx"));
    std::fs::create_dir_all(x.join("other")).unwrap();
    std::fs::create_dir_all(x.join("source/.cache")).unwrap();
    for n in &names {
        std::fs::write(x.join("other").join(n), png()).unwrap();
        std::fs::write(x.join("source/.cache").join(n), png()).unwrap();
    }
    let (scene, rep, _) = batch::import_one(&reg, &x.join("source/model.fbx"), None, None).unwrap();
    assert!(scene.images.iter().all(|i| i.data.is_empty()), "{}", rep.to_text());
    assert!(!codes(&rep).contains(&"TEXTURES_FOUND_NEARBY"));
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn a_folder_opens_like_an_unpacked_download() {
    let reg = reg();
    let x = scratch("open");
    sketchfab(&reg, &x);
    std::fs::copy(fixtures().join("quad_ngon.obj"), x.join("preview.obj")).unwrap();
    let l = list(&reg, &x).unwrap();
    assert_eq!(l.candidates.iter().map(|c| c.entry.as_str()).collect::<Vec<_>>(), ["source/model.fbx", "preview.obj"], "rig formats first");
    let (scene, rep, plugin) = batch::import_one(&reg, &x, None, None).unwrap();
    assert_eq!(plugin, fmt_fbx::PLUGIN_ID);
    assert!(scene.images.iter().all(|i| i.data == png()), "{}", rep.to_text());
    assert_eq!(rep.entries[0].code, "FOLDER_MODEL_IMPORTED", "{}", rep.to_text());
    assert!(codes(&rep).contains(&"FOLDER_OTHER_MODELS"));
    assert!(codes(&rep).contains(&"TEXTURES_FOUND_NEARBY"));
    // The caller picks the other model.
    let (_, rep, plugin) = import_folder(&reg, &x, Some("preview.obj"), None, None).unwrap();
    assert_eq!(plugin, fmt_obj::PLUGIN_ID);
    assert!(rep.entries[0].message.contains("chosen by the caller"));
    let (msg, rep) = import_folder(&reg, &x, Some("nope.fbx"), None, None).unwrap_err();
    assert!(msg.contains("the folder has no model file 'nope.fbx'"), "{msg}");
    assert!(codes(rep.as_ref().unwrap()).contains(&"FOLDER_ENTRY_NOT_FOUND"));
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn a_folder_without_models_is_refused() {
    let reg = reg();
    let x = scratch("empty");
    std::fs::write(x.join("readme.txt"), "hi").unwrap();
    std::fs::write(x.join(".hidden.fbx"), "x").unwrap();
    let (msg, rep) = batch::import_one(&reg, &x, None, None).unwrap_err();
    assert!(msg.contains("has no model file"), "{msg}");
    let rep = rep.unwrap();
    assert!(codes(&rep).contains(&"FOLDER_NO_MODEL"));
    assert!(codes(&rep).contains(&"FOLDER_SKIPPED"), "{}", rep.to_text());
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn the_walk_stops_at_its_limits() {
    let mut budget = 3;
    let x = scratch("limit");
    for i in 0..5 {
        std::fs::write(x.join(format!("f{i}.png")), "x").unwrap();
    }
    std::fs::create_dir_all(x.join("a/b")).unwrap();
    std::fs::write(x.join("a/b/deep.png"), "x").unwrap();
    let mut w = Walk::default();
    walk(&x, 8, &mut budget, &mut w);
    assert!(w.stopped);
    assert_eq!(w.files.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(), ["f0.png", "f1.png"], "in name order; 'a' counts as an entry");
    let (mut budget, mut w) = (100, Walk::default());
    walk(&x, 1, &mut budget, &mut w);
    assert!(!w.stopped);
    assert_eq!(w.too_deep, ["a/b"]);
    assert_eq!(w.files.len(), 5);
    let _ = std::fs::remove_dir_all(&x);
}

#[test]
fn missing_textures_are_found_in_a_chosen_folder_without_changing_the_scene() {
    let reg = reg();
    let x = scratch("chosen");
    let names = textured_fbx(&reg, &x.join("model/model.fbx"));
    let (scene, _, _) = batch::import_one(&reg, &x.join("model/model.fbx"), None, None).unwrap();
    assert!(scene.images.iter().all(|i| i.data.is_empty()), "nothing nearby yet");
    let elsewhere = x.join("downloads/pack/maps");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join(names[0].to_uppercase()), png()).unwrap();
    let before = scene.clone();
    let (found, rep) = find_missing_in(&scene, &x.join("downloads")).unwrap();
    assert_eq!(scene, before);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, 0);
    assert_eq!(found[0].1.data, png());
    assert!(rep[0].message.contains("'pack/maps/TEX0.PNG'"), "{}", rep[0].message);
    assert!(find_missing_in(&scene, &x.join("nope")).is_err());
    let _ = std::fs::remove_dir_all(&x);
}
