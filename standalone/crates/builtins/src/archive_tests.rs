//! Archive import tests (ADR-0070): real small archives built here from
//! `assets/fixtures`, compared with a direct import of the same files, and
//! crafted hostile archives.

use super::*;
use crate::batch;
use bw_plugin_host::Trust;
use std::io::Write;
use zip::write::SimpleFileOptions;

fn reg() -> Registry {
    let (reg, failed) = crate::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

/// A fresh, empty scratch folder for one test.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_archive_test_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn deflate() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

/// A ZIP of `(name, bytes)` entries, deflated.
fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        zw.start_file(*name, deflate()).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap().into_inner()
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    std::fs::write(path, zip_bytes(entries)).unwrap();
}

/// Every file under `dir` as (`/`-separated relative path, bytes), sorted.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, d: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v);
    v.sort();
    v
}

/// ZIP the folder `dir` (its files, relative paths).
fn zip_dir(dir: &Path, out: &Path) {
    let files = tree(dir);
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    write_zip(out, &refs);
}

fn opts(temp: &Path) -> ZipOptions {
    ZipOptions { temp_parent: Some(temp.to_path_buf()), ..Default::default() }
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

fn assert_empty(dir: &Path) {
    if !dir.exists() {
        return; // nothing was extracted at all
    }
    let left: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    assert!(left.is_empty(), "temporary files left behind: {left:?}");
}

/// The zip import gives exactly the scene a direct import of the extracted
/// files gives (meshes, materials, images; skeletons and animation too).
fn assert_same(zipped: &IrScene, direct: &IrScene) {
    assert_eq!(zipped.meshes, direct.meshes);
    assert_eq!(zipped.materials, direct.materials);
    assert_eq!(zipped.images, direct.images);
    assert_eq!(zipped.skeletons, direct.skeletons);
    assert_eq!(zipped.nodes, direct.nodes);
    assert_eq!(zipped.animations, direct.animations);
}

/// A one-triangle glTF with an external `.bin` and an external texture.
fn gltf_folder(dir: &Path) {
    let mut bin = Vec::new();
    for v in [[0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        v.iter().for_each(|f| bin.extend_from_slice(&f.to_le_bytes()));
    }
    for v in [[0f32, 0.0], [1.0, 0.0], [0.0, 1.0]] {
        v.iter().for_each(|f| bin.extend_from_slice(&f.to_le_bytes()));
    }
    for i in [0u16, 1, 2] {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    bin.extend_from_slice(&[0, 0]);
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"name":"tri","mesh":0}}],
"meshes":[{{"name":"tri","primitives":[{{"attributes":{{"POSITION":0,"TEXCOORD_0":1}},"indices":2,"material":0}}]}}],
"materials":[{{"name":"skin","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],
"textures":[{{"source":0}}],"images":[{{"uri":"textures/ext.png"}}],
"buffers":[{{"uri":"scene.bin","byteLength":{}}}],
"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":24}},{{"buffer":0,"byteOffset":60,"byteLength":6}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
{{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}},{{"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}}]}}"#,
        bin.len()
    );
    std::fs::create_dir_all(dir.join("textures")).unwrap();
    std::fs::write(dir.join("scene.gltf"), json).unwrap();
    std::fs::write(dir.join("scene.bin"), &bin).unwrap();
    std::fs::copy(fixtures().join("blend/textures/ext.png"), dir.join("textures/ext.png")).unwrap();
    std::fs::write(dir.join("license.txt"), "CC0").unwrap();
}

#[test]
fn gltf_with_external_bin_and_texture_matches_a_direct_import() {
    let reg = reg();
    let root = scratch("gltf");
    let (files, temp) = (root.join("files"), root.join("temp"));
    gltf_folder(&files);
    let z = root.join("johnny.zip");
    zip_dir(&files, &z);
    let (direct, drep, _) = batch::import_one(&reg, &files.join("scene.gltf"), None, None).unwrap();
    assert!(!drep.has_errors(), "{}", drep.to_text());
    assert_eq!(direct.images.len(), 1);
    assert!(!direct.images[0].data.is_empty(), "the direct import reads the texture");
    let (scene, rep, plugin) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    assert_eq!(plugin, fmt_gltf::PLUGIN_ID);
    assert!(!rep.has_errors(), "{}", rep.to_text());
    assert_same(&scene, &direct);
    assert_eq!(rep.entries[0].code, "ZIP_ENTRY_IMPORTED", "{}", rep.to_text());
    assert!(rep.entries[0].message.contains("'scene.gltf'"));
    assert!(!codes(&rep).contains(&"ZIP_OTHER_MODELS"));
    assert!(!codes(&rep).contains(&"ZIP_IMAGES_FROM_ARCHIVE"), "the importer found the texture itself");
    assert_eq!(scene.source_metadata.source_path.as_deref(), Some(format!("{}!/scene.gltf", z.display()).as_str()));
    assert_empty(&temp);
    // The same through the shared entry point every front end uses.
    let (again, _, _) = batch::import_one(&reg, &z, None, None).unwrap();
    assert_same(&again, &direct);
    // A project saved from the zip import does not need the archive (or the
    // deleted extraction folder): the image bytes are in the project.
    let proj = root.join("saved.bonewrite");
    bw_project::save(&scene, &proj).unwrap();
    std::fs::remove_file(&z).unwrap();
    let (loaded, _) = bw_project::load(&proj).unwrap();
    assert_eq!(loaded.images, direct.images);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn obj_with_mtl_and_texture_matches_a_direct_import() {
    let reg = reg();
    let root = scratch("obj");
    let (files, temp) = (root.join("files"), root.join("temp"));
    std::fs::create_dir_all(files.join("model")).unwrap();
    std::fs::copy(fixtures().join("quad_ngon.obj"), files.join("model/quad_ngon.obj")).unwrap();
    std::fs::copy(fixtures().join("quad_ngon.mtl"), files.join("model/quad_ngon.mtl")).unwrap();
    std::fs::copy(fixtures().join("blend/textures/ext.png"), files.join("model/blue.png")).unwrap();
    let z = root.join("obj.zip");
    zip_dir(&files, &z);
    let (direct, _, _) = batch::import_one(&reg, &files.join("model/quad_ngon.obj"), None, None).unwrap();
    assert!(direct.images.iter().any(|i| !i.data.is_empty()), "the fixture's map_Kd is read");
    let (scene, rep, plugin) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    assert_eq!(plugin, fmt_obj::PLUGIN_ID);
    assert!(!rep.has_errors(), "{}", rep.to_text());
    assert_same(&scene, &direct);
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

/// Sketchfab layout: `source/<model>.fbx` and a root `textures/` folder the
/// FBX importer does not look in. The texture is found by file name.
#[test]
fn fbx_with_textures_elsewhere_in_the_archive_gets_them_by_name() {
    let reg = reg();
    let root = scratch("fbx");
    let temp = root.join("temp");
    let (mut src, _, _) = batch::import_one(&reg, &fixtures().join("blend/packed_texture.blend"), None, None).unwrap();
    assert!(!src.images.is_empty());
    let names: Vec<String> = (0..src.images.len()).map(|i| format!("Tex{i}.png")).collect();
    for (img, n) in src.images.iter_mut().zip(&names) {
        img.data.clear();
        img.uri = Some(n.clone());
    }
    let png = std::fs::read(fixtures().join("blend/textures/ext.png")).unwrap();
    // Direct import: the textures next to the FBX.
    let side = root.join("side");
    std::fs::create_dir_all(&side).unwrap();
    reg.export(&src, &side.join("model.fbx"), bw_plugin_host::OpOptions::default()).unwrap();
    for n in &names {
        std::fs::write(side.join(n), &png).unwrap();
    }
    let (direct, drep, _) = batch::import_one(&reg, &side.join("model.fbx"), None, None).unwrap();
    let seen: Vec<_> = direct.images.iter().map(|i| (&i.name, &i.uri, i.data.len())).collect();
    assert!(
        !direct.images.is_empty() && direct.images.iter().all(|i| i.data == png),
        "direct import reads the side-by-side texture: {seen:?} {}",
        drep.to_text()
    );
    let fbx = std::fs::read(side.join("model.fbx")).unwrap();
    let z = root.join("sketchfab.zip");
    // Lower-case names in the archive: the match ignores case.
    let tex: Vec<String> = names.iter().map(|n| format!("textures/{}", n.to_lowercase())).collect();
    let mut entries: Vec<(&str, &[u8])> = vec![("source/model.fbx", &fbx), ("readme.txt", b"hi")];
    entries.extend(tex.iter().map(|t| (t.as_str(), png.as_slice())));
    write_zip(&z, &entries);
    let (scene, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    assert!(scene.images.iter().all(|i| i.data == png), "{}", rep.to_text());
    assert!(codes(&rep).contains(&"ZIP_IMAGES_FROM_ARCHIVE"), "{}", rep.to_text());
    assert_eq!(scene.meshes, direct.meshes);
    assert_eq!(scene.materials, direct.materials);
    assert_eq!(
        scene.images.iter().map(|i| (&i.data, &i.mime_type)).collect::<Vec<_>>(),
        direct.images.iter().map(|i| (&i.data, &i.mime_type)).collect::<Vec<_>>()
    );
    assert!(!rep.entries.iter().any(|e| e.message.contains(&temp.display().to_string())), "the private folder is not named: {}", rep.to_text());
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_model_two_archives_deep_imports_and_a_third_level_is_skipped() {
    // bom39-vivi.zip layout: source/outer.zip holds source/inner.zip, which
    // holds the model, its .bin and a texture.
    let reg = reg();
    let root = scratch("depth2");
    let temp = root.join("temp");
    let dir = root.join("model");
    gltf_folder(&dir);
    let gltf = dir.join("scene.gltf");
    zip_dir(&dir, &root.join("inner.zip"));
    let inner = std::fs::read(root.join("inner.zip")).unwrap();
    let outer = zip_bytes(&[("source/inner.zip", &inner), ("license.txt", b"x")]);
    let z = root.join("two.zip");
    write_zip(&z, &[("source/outer.zip", &outer)]);
    let l = list(&reg, &z, &Limits::default()).unwrap();
    assert_eq!(l.candidates.iter().map(|c| c.entry.as_str()).collect::<Vec<_>>(), ["source/outer.zip!/source/inner.zip!/scene.gltf"]);
    assert_eq!(l.nested, ["source/outer.zip", "source/outer.zip!/source/inner.zip"]);
    assert!(l.skipped.iter().all(|s| s.reason != SkipReason::NestedTooDeep), "{:?}", l.skipped);
    let (scene, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    let (direct, _, _) = batch::import_one(&reg, &gltf, None, None).unwrap();
    assert_same(&scene, &direct);
    assert!(!scene.images[0].data.is_empty(), "the texture and .bin came from the model's own level");
    assert!(codes(&rep).contains(&"ZIP_NESTED_OPENED"), "{}", rep.to_text());
    assert!(scene.source_metadata.source_path.unwrap().ends_with("two.zip!/source/outer.zip!/source/inner.zip!/scene.gltf"));
    assert_empty(&temp);
    // One more level is skipped and reported, the rest still imports.
    let third = zip_bytes(&[("deep.glb", &std::fs::read(fixtures().join("chain_3bone.glb")).unwrap())]);
    let inner3 = zip_bytes(&[("third.zip", &third)]);
    let outer3 = zip_bytes(&[("inner.zip", &inner3)]);
    let z3 = root.join("three.zip");
    write_zip(&z3, &[("outer.zip", &outer3), ("readme.txt", b"x")]);
    let l = list(&reg, &z3, &Limits::default()).unwrap();
    assert!(l.candidates.is_empty(), "{:?}", l.candidates);
    assert_eq!(l.nested, ["outer.zip", "outer.zip!/inner.zip"]);
    assert_eq!(l.skipped.iter().map(|s| (s.entry.as_str(), s.reason)).collect::<Vec<_>>(), [("outer.zip!/inner.zip!/third.zip", SkipReason::NestedTooDeep)]);
    let (msg, rep) = import_zip(&reg, &z3, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("no model"), "{msg}");
    assert!(codes(&rep.unwrap()).contains(&"ZIP_SKIPPED_NESTED_DEPTH"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn nested_archives_held_in_memory_are_capped() {
    let reg = reg();
    let root = scratch("nestmem");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let a = zip_bytes(&[("a.glb", &glb)]);
    let b = zip_bytes(&[("b.glb", &glb)]);
    let z = root.join("two_nested.zip");
    write_zip(&z, &[("a.zip", &a), ("b.zip", &b)]);
    // Both fit alone, not together.
    let cap = Limits { max_nested_total_bytes: a.len().max(b.len()) as u64, ..Limits::default() };
    let l = list(&reg, &z, &cap).unwrap();
    assert_eq!(l.nested, ["a.zip"]);
    assert_eq!(l.candidates.iter().map(|c| c.entry.as_str()).collect::<Vec<_>>(), ["a.zip!/a.glb"]);
    assert_eq!(l.skipped.iter().map(|s| (s.entry.as_str(), s.reason)).collect::<Vec<_>>(), [("b.zip", SkipReason::NestedMemory)]);
    assert_eq!(SkipReason::NestedMemory.code(), "ZIP_LIMIT_NESTED_MEMORY");
    // The default cap holds both.
    let l = list(&reg, &z, &Limits::default()).unwrap();
    assert_eq!(l.nested, ["a.zip", "b.zip"]);
    // A nested archive's own children count too: the cap is shared by all levels.
    let outer = zip_bytes(&[("inner.zip", &a)]);
    let z2 = root.join("chain.zip");
    write_zip(&z2, &[("outer.zip", &outer)]);
    let cap = Limits { max_nested_total_bytes: outer.len() as u64, ..Limits::default() };
    let l = list(&reg, &z2, &cap).unwrap();
    assert_eq!(l.nested, ["outer.zip"]);
    assert_eq!(l.skipped.iter().map(|s| s.reason).collect::<Vec<_>>(), [SkipReason::NestedMemory]);
    let _ = std::fs::remove_dir_all(&root);
}
#[test]
fn several_models_are_ranked_and_nested_archives_open_two_levels() {
    let reg = reg();
    let root = scratch("many");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let obj = std::fs::read(fixtures().join("quad_ngon.obj")).unwrap();
    let stl = std::fs::read(fixtures().join("cube_ascii.stl")).unwrap();
    let third = zip_bytes(&[("level3.glb", &glb)]);
    let deeper = zip_bytes(&[("deep.glb", &glb), ("third.zip", &third)]);
    let inner = zip_bytes(&[("Chain.glb", &glb), ("deeper.zip", &deeper)]);
    let z = root.join("many.zip");
    write_zip(&z, &[("files/b.stl", &stl), ("files/a.obj", &obj), ("source/inner.zip", &inner), ("extra.rar", b"Rar!"), ("extra.7z", b"7z"), ("model.glb", &glb)]);
    let l = list(&reg, &z, &Limits::default()).unwrap();
    let names: Vec<&str> = l.candidates.iter().map(|c| c.entry.as_str()).collect();
    assert_eq!(names, ["model.glb", "source/inner.zip!/Chain.glb", "source/inner.zip!/deeper.zip!/deep.glb", "files/a.obj", "files/b.stl"]);
    assert_eq!(l.nested, ["source/inner.zip", "source/inner.zip!/deeper.zip"]);
    let skipped: Vec<(&str, SkipReason)> = l.skipped.iter().map(|s| (s.entry.as_str(), s.reason)).collect();
    assert!(skipped.contains(&("source/inner.zip!/deeper.zip!/third.zip", SkipReason::NestedTooDeep)), "{skipped:?}");
    // A nested RAR is opened since ADR-0077 (this one is not a real RAR).
    assert!(skipped.contains(&("extra.rar", SkipReason::UnreadableArchive)), "{skipped:?}");
    assert!(skipped.contains(&("extra.7z", SkipReason::UnsupportedArchive)), "{skipped:?}");
    // The rule's choice, with the others reported.
    let (_, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    assert!(rep.entries[0].message.contains("'model.glb'"), "{}", rep.to_text());
    let others = rep.entries.iter().find(|e| e.code == "ZIP_OTHER_MODELS").expect("others reported");
    assert!(others.message.contains("4 other") && others.message.contains("files/b.stl"), "{}", others.message);
    assert!(codes(&rep).contains(&"ZIP_NESTED_OPENED") && codes(&rep).contains(&"ZIP_SKIPPED_NESTED_DEPTH"));
    // The caller's choice, inside the nested archive (case-insensitive).
    let o = ZipOptions { entry: Some("SOURCE/inner.zip!/chain.glb".into()), ..opts(&temp) };
    let (scene, rep, _) = import_zip(&reg, &z, &o, None, None).unwrap();
    let (direct, _, _) = batch::import_one(&reg, &fixtures().join("chain_3bone.glb"), None, None).unwrap();
    assert_same(&scene, &direct);
    assert!(rep.entries[0].message.contains("chosen by the caller"), "{}", rep.to_text());
    assert!(scene.source_metadata.source_path.unwrap().ends_with("many.zip!/source/inner.zip!/Chain.glb"));
    // A name that is not a model.
    let o = ZipOptions { entry: Some("nope.glb".into()), ..opts(&temp) };
    let (msg, rep) = import_zip(&reg, &z, &o, None, None).unwrap_err();
    assert!(msg.contains("no model file 'nope.glb'") && msg.contains("model.glb"), "{msg}");
    assert!(rep.unwrap().has_errors());
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_rule_prefers_rig_formats_then_shallow_then_scene() {
    let mut v =
        [("a/b/x.fbx", "fbx"), ("y.obj", "obj"), ("a/scene.gltf", "gltf"), ("a/thing.glb", "glb"), ("q.3mf", "3mf"), ("z.foo", "foo"), ("a/x.abc", "abc")];
    v.sort_by_key(|(e, f)| rank(e, f));
    let order: Vec<&str> = v.iter().map(|x| x.0).collect();
    // Tier first, then depth: the shallow plugin format beats the deeper
    // Alembic file; geometry-only formats come last in list order.
    assert_eq!(order, ["a/scene.gltf", "a/thing.glb", "a/b/x.fbx", "z.foo", "a/x.abc", "y.obj", "q.3mf"]);
}

#[test]
fn traversal_absolute_and_drive_paths_refuse_the_whole_archive() {
    let reg = reg();
    let root = scratch("traversal");
    let temp = root.join("temp");
    std::fs::create_dir_all(&temp).unwrap();
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    for (i, bad) in ["../evil.txt", "a/../../evil.txt", "/etc/evil.txt", "C:/evil.txt", "a\\..\\..\\evil.txt"].into_iter().enumerate() {
        let z = root.join(format!("bad{i}.zip"));
        write_zip(&z, &[("model.glb", &glb), (bad, b"x")]);
        let (msg, rep) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap_err();
        assert!(msg.contains("was not opened"), "{bad}: {msg}");
        assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_UNSAFE_PATH"], "{bad}");
        assert!(list(&reg, &z, &Limits::default()).is_err());
        assert_empty(&temp);
    }
    assert!(!root.join("evil.txt").exists() && !root.parent().unwrap().join("evil.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bombs_and_limits_are_reported() {
    let reg = reg();
    let root = scratch("bomb");
    let temp = root.join("temp");
    let zeros = vec![0u8; 20 << 20];
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    // Only a bomb: nothing to import, the ratio limit is named.
    let z = root.join("bomb.zip");
    write_zip(&z, &[("bomb.obj", &zeros)]);
    let (msg, rep) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap_err();
    let rep = rep.unwrap();
    assert!(msg.contains("no model file"), "{msg}");
    assert!(codes(&rep).contains(&"ZIP_LIMIT_RATIO"), "{}", rep.to_text());
    // A bomb beside a model: the model imports, the bomb is skipped.
    let z = root.join("mixed.zip");
    write_zip(&z, &[("model.glb", &glb), ("textures/huge.png", &zeros)]);
    let (_, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    assert!(codes(&rep).contains(&"ZIP_LIMIT_RATIO"), "{}", rep.to_text());
    // Total size, entry size and entry count limits.
    let tight = |l: Limits| ZipOptions { limits: l, ..opts(&temp) };
    let small = Limits { max_total_bytes: 1000, ..Limits::default() };
    let (_, rep) = import_zip(&reg, &z, &tight(small), None, None).unwrap_err();
    assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_LIMIT_TOTAL_SIZE"]);
    let small = Limits { max_entry_bytes: 1000, ..Limits::default() };
    let (msg, rep) = import_zip(&reg, &z, &tight(small), None, None).unwrap_err();
    assert!(codes(rep.as_ref().unwrap()).contains(&"ZIP_LIMIT_ENTRY_SIZE"), "{msg}");
    let small = Limits { max_entries: 1, ..Limits::default() };
    let (_, rep) = import_zip(&reg, &z, &tight(small), None, None).unwrap_err();
    assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_LIMIT_ENTRIES"]);
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn inflated_size_must_match_the_header() {
    assert!(check_len(10, 10).is_ok());
    assert!(check_len(11, 10).unwrap_err().contains("more than"));
    assert!(check_len(9, 10).unwrap_err().contains("not the 10"));
}

/// Set the "encrypted" flag (general purpose bit 0) of every entry.
fn mark_encrypted(mut b: Vec<u8>) -> Vec<u8> {
    for i in 0..b.len().saturating_sub(10) {
        if b[i..].starts_with(b"PK\x03\x04") {
            b[i + 6] |= 1;
        } else if b[i..].starts_with(b"PK\x01\x02") {
            b[i + 8] |= 1;
        }
    }
    b
}

#[test]
fn encrypted_entries_give_a_clear_error() {
    let reg = reg();
    let root = scratch("encrypted");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let z = root.join("locked.zip");
    std::fs::write(&z, mark_encrypted(zip_bytes(&[("model.glb", &glb), ("tex.png", b"png")]))).unwrap();
    let (msg, rep) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("encrypted") && msg.contains("password"), "{msg}");
    let rep = rep.unwrap();
    assert!(codes(&rep).contains(&"ZIP_ENTRY_ENCRYPTED") && codes(&rep).contains(&"ZIP_SKIPPED_ENCRYPTED"), "{}", rep.to_text());
    // Asked for by name.
    let o = ZipOptions { entry: Some("model.glb".into()), ..opts(&temp) };
    let (msg, _) = import_zip(&reg, &z, &o, None, None).unwrap_err();
    assert!(msg.contains("skipped") && msg.contains("Encrypted"), "{msg}");
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn duplicates_unsafe_kinds_and_non_utf8_names_are_skipped_and_reported() {
    let reg = reg();
    let root = scratch("names");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let obj = std::fs::read(fixtures().join("quad_ngon.obj")).unwrap();
    let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("Model.glb", glb.as_slice()),
        ("model.GLB", b"second".as_slice()),
        ("__MACOSX/._Model.glb", b"fork"),
        (".hidden.obj", &obj),
        ("run.exe", b"MZ"),
        ("tools/setup.bat", b"@echo off"),
        ("CON.txt", b"x"),
        ("bad|name.png", b"x"),
    ] {
        zw.start_file(name, deflate()).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.add_symlink("link.obj", "/etc/passwd", deflate()).unwrap();
    zw.start_file_with_options(deflate().name(b"caf\x82.obj")).unwrap();
    zw.write_all(&obj).unwrap();
    let z = root.join("names.zip");
    std::fs::write(&z, zw.finish().unwrap().into_inner()).unwrap();
    let l = list(&reg, &z, &Limits::default()).unwrap();
    let names: Vec<&str> = l.candidates.iter().map(|c| c.entry.as_str()).collect();
    assert_eq!(names, ["Model.glb", "café.obj"]);
    assert_eq!(l.non_utf8, ["café.obj"]);
    let reason = |n: &str| l.skipped.iter().find(|s| s.entry == n).map(|s| s.reason);
    assert_eq!(reason("model.GLB"), Some(SkipReason::Duplicate));
    assert_eq!(reason("__MACOSX/._Model.glb"), Some(SkipReason::Hidden));
    assert_eq!(reason(".hidden.obj"), Some(SkipReason::Hidden));
    assert_eq!(reason("run.exe"), Some(SkipReason::Executable));
    assert_eq!(reason("tools/setup.bat"), Some(SkipReason::Executable));
    assert_eq!(reason("CON.txt"), Some(SkipReason::InvalidName));
    assert_eq!(reason("bad|name.png"), Some(SkipReason::InvalidName));
    assert_eq!(reason("link.obj"), Some(SkipReason::Symlink));
    let (scene, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    let (direct, _, _) = batch::import_one(&reg, &fixtures().join("chain_3bone.glb"), None, None).unwrap();
    assert_same(&scene, &direct);
    for code in [
        "ZIP_SKIPPED_DUPLICATE",
        "ZIP_SKIPPED_HIDDEN",
        "ZIP_SKIPPED_EXECUTABLE",
        "ZIP_SKIPPED_NAME",
        "ZIP_SKIPPED_SYMLINK",
        "ZIP_NAMES_NOT_UTF8",
        "ZIP_OTHER_MODELS",
    ] {
        assert!(codes(&rep).contains(&code), "{code}: {}", rep.to_text());
    }
    // The non-UTF-8 entry imports by its decoded name.
    let o = ZipOptions { entry: Some("café.obj".into()), ..opts(&temp) };
    let (scene, _, plugin) = import_zip(&reg, &z, &o, None, None).unwrap();
    assert_eq!((plugin.as_str(), scene.meshes.len()), (fmt_obj::PLUGIN_ID, 1));
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_private_folder_is_removed_on_errors_and_panics() {
    let reg = reg();
    let root = scratch("cleanup");
    let temp = root.join("temp");
    let z = root.join("broken.zip");
    write_zip(&z, &[("model.glb", b"glTF but not really"), ("textures/a.png", b"png")]);
    let (msg, rep) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap_err();
    assert!(!msg.is_empty());
    let rep = rep.unwrap();
    assert_eq!(rep.entries[0].code, "ZIP_ENTRY_IMPORTED", "{}", rep.to_text());
    assert_empty(&temp);
    let r = std::panic::catch_unwind(|| {
        let t = TempDir::new(&temp).unwrap();
        std::fs::write(t.path().join("f"), b"x").unwrap();
        panic!("boom");
    });
    assert!(r.is_err());
    assert_empty(&temp);
    // Not a ZIP at all.
    std::fs::write(&z, b"not a zip").unwrap();
    let (msg, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("not a readable ZIP"), "{msg}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn folders_include_zip_archives() {
    let reg = reg();
    let root = scratch("folder");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    std::fs::write(root.join("a.glb"), &glb).unwrap();
    write_zip(&root.join("b.zip"), &[("x.glb", &glb)]);
    std::fs::write(root.join("notes.txt"), b"x").unwrap();
    let got = batch::collect_inputs(&reg, std::slice::from_ref(&root)).unwrap();
    assert_eq!(got, [root.join("a.glb"), root.join("b.zip")]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Owner smoke test: `BW_ZIP_SMOKE=<folder>` imports every `.zip` and
/// `.rar` in it (read-only; the archives are never copied) and prints
/// counts and timings only. `BW_ZIP_SMOKE_DEEP=1` also looks in its
/// sub-folders.
#[test]
#[ignore = "needs BW_ZIP_SMOKE=<folder of .zip/.rar archives>"]
fn smoke_owner_archives() {
    let Some(dir) = std::env::var_os("BW_ZIP_SMOKE") else { return };
    let reg = reg();
    fn walk(d: &Path, deep: bool, out: &mut Vec<PathBuf>) {
        for p in std::fs::read_dir(d).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())) {
            if p.is_dir() {
                if deep {
                    walk(&p, deep, out);
                }
            } else if is_archive(&p) {
                out.push(p);
            }
        }
    }
    let mut zips = Vec::new();
    walk(Path::new(&dir), std::env::var_os("BW_ZIP_SMOKE_DEEP").is_some(), &mut zips);
    zips.sort();
    let (mut ok, mut failed) = (0, 0);
    for (i, z) in zips.iter().enumerate() {
        let t = std::time::Instant::now();
        let listed = list(&reg, z, &Limits::default());
        let cands = listed.as_ref().map_or(0, |l| l.candidates.len());
        let skipped = listed.as_ref().map_or(0, |l| l.skipped.len());
        let r = import_zip(&reg, z, &ZipOptions::default(), None, None);
        let ms = t.elapsed().as_millis();
        match r {
            Ok((s, rep, plugin)) => {
                ok += 1;
                let filled = rep.entries.iter().any(|e| e.code == "ZIP_IMAGES_FROM_ARCHIVE");
                println!(
                    "#{i:02} ok   {ms:>6} ms  candidates {cands:>3}  skipped {skipped:>3}  plugin {plugin}  meshes {}  skeletons {}  images {} (missing {})  filled_from_archive {filled}  errors {}",
                    s.meshes.len(),
                    s.skeletons.len(),
                    s.images.len(),
                    s.images.iter().filter(|i| i.data.is_empty()).count(),
                    rep.has_errors()
                );
            }
            Err((_, rep)) => {
                failed += 1;
                let code =
                    rep.as_ref().and_then(|r| r.entries.iter().rev().find(|e| e.category == Category::Error)).map_or("-", |e| e.code.as_str()).to_string();
                println!("#{i:02} FAIL {ms:>6} ms  candidates {cands:>3}  skipped {skipped:>3}  error {code}");
            }
        }
    }
    println!("archives {}  imported {ok}  failed {failed}", zips.len());
}

#[path = "archive_rar_tests.rs"]
mod rar;
