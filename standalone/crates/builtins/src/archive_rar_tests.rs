//! RAR archive import tests (ADR-0077). The archives are RAR 5, stored
//! (no compression), written here byte by byte from the format note
//! (<https://www.rarlab.com/technote.htm>): signature, main header, file
//! headers with their data, end header. Compressed RAR data is decoded by
//! `rar_reader` (tested upstream against libarchive's archives, bsdtar and
//! 7-Zip) and checked here on the owner's downloads (`smoke_owner_archives`).

use super::*;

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

/// A block: CRC32, size, then `body` (type, flags, fields, extra area).
fn block(body: &[u8]) -> Vec<u8> {
    let mut h = Vec::new();
    vint(body.len() as u64, &mut h);
    h.extend_from_slice(body);
    let mut out = crc32(&h).to_le_bytes().to_vec();
    out.extend(h);
    out
}

/// One entry of a test archive.
#[derive(Clone, Copy)]
enum Item<'a> {
    File(&'a str, &'a [u8]),
    Dir(&'a str),
    /// A Unix symbolic link to the target.
    Link(&'a str, &'a str),
    /// A file whose data is marked encrypted (the data is plain).
    Encrypted(&'a str, &'a [u8]),
    /// A file whose stored checksum is wrong.
    BadCrc(&'a str, &'a [u8]),
}

fn rar_bytes(items: &[Item<'_>]) -> Vec<u8> {
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    out.extend(block(&[1, 0, 0])); // main header: type 1, no flags, no archive flags
    for item in items {
        let (name, data, dir, extra, crc) = match *item {
            Item::File(n, d) => (n, d, false, Vec::new(), crc32(d)),
            Item::BadCrc(n, d) => (n, d, false, Vec::new(), crc32(d) ^ 1),
            Item::Dir(n) => (n, &[][..], true, Vec::new(), 0),
            Item::Link(n, target) => {
                // Redirection record (type 5): Unix symlink (1), no flags, target.
                let mut r = Vec::new();
                vint(5, &mut r);
                vint(1, &mut r);
                vint(0, &mut r);
                vint(target.len() as u64, &mut r);
                r.extend_from_slice(target.as_bytes());
                let mut rec = Vec::new();
                vint(r.len() as u64, &mut rec);
                rec.extend(r);
                (n, &[][..], false, rec, 0)
            }
            Item::Encrypted(n, d) => {
                // Encryption record (type 1): version 0, no flags, KDF count, salt, IV.
                let mut r = Vec::new();
                vint(1, &mut r);
                vint(0, &mut r);
                vint(0, &mut r);
                r.push(15);
                r.extend_from_slice(&[0u8; 32]);
                let mut rec = Vec::new();
                vint(r.len() as u64, &mut rec);
                rec.extend(r);
                (n, d, false, rec, crc32(d))
            }
        };
        let mut b = Vec::new();
        vint(2, &mut b); // file header
        // Header flags: extra area (0x0001) when there is one; a data area
        // (0x0002) always, empty for directories and links, as RAR writes.
        vint(if extra.is_empty() { 0x0002 } else { 0x0003 }, &mut b);
        if !extra.is_empty() {
            vint(extra.len() as u64, &mut b);
        }
        vint(data.len() as u64, &mut b);
        let file_flags = if dir { 0x0001 } else { 0x0004 };
        vint(file_flags, &mut b);
        vint(data.len() as u64, &mut b); // unpacked size
        vint(if dir { 0o40755 } else { 0o100644 }, &mut b); // Unix mode
        if !dir {
            b.extend_from_slice(&crc.to_le_bytes());
        }
        vint(0, &mut b); // compression: version 0, stored
        vint(1, &mut b); // host OS: Unix
        vint(name.len() as u64, &mut b);
        b.extend_from_slice(name.as_bytes());
        b.extend(extra);
        out.extend(block(&b));
        out.extend_from_slice(data);
    }
    out.extend(block(&[5, 0, 0])); // end of archive
    out
}

fn write_rar(path: &Path, items: &[Item<'_>]) {
    std::fs::write(path, rar_bytes(items)).unwrap();
}

/// RAR the folder `dir` (its files, relative paths).
fn rar_dir(dir: &Path, out: &Path) {
    let files = tree(dir);
    let items: Vec<Item<'_>> = files.iter().map(|(n, b)| Item::File(n.as_str(), b.as_slice())).collect();
    write_rar(out, &items);
}

#[test]
fn the_test_writer_makes_archives_rar_reader_reads() {
    let bytes = rar_bytes(&[Item::Dir("a"), Item::File("a/x.txt", b"hello"), Item::File("empty.txt", b"")]);
    let mut a = rar_reader::Archive::new(Cursor::new(bytes)).unwrap();
    let names: Vec<&str> = a.entries().iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a", "a/x.txt", "empty.txt"]);
    assert_eq!(a.extract_to_vec(1).unwrap(), b"hello");
    assert_eq!(a.extract_to_vec(2).unwrap(), b"");
}

#[test]
fn extensions_and_detection() {
    assert!(is_rar(Path::new("a/B.RAR")) && is_archive(Path::new("x.rar")) && is_archive(Path::new("x.zip")));
    assert!(!is_archive(Path::new("x.r00")) && !is_archive(Path::new("x.7z")));
    let reg = reg();
    assert!(batch::importable_extensions(&reg).contains("rar"));
    assert!(!model_extensions(&reg).contains("rar") && !model_extensions(&reg).contains("zip"));
}

#[test]
fn gltf_with_external_bin_and_texture_in_a_rar_matches_a_direct_import() {
    let reg = reg();
    let root = scratch("rar_gltf");
    let (files, temp) = (root.join("files"), root.join("temp"));
    gltf_folder(&files);
    let r = root.join("johnny.rar");
    rar_dir(&files, &r);
    let (direct, _, _) = batch::import_one(&reg, &files.join("scene.gltf"), None, None).unwrap();
    let (scene, rep, plugin) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap();
    assert_eq!(plugin, fmt_gltf::PLUGIN_ID);
    assert!(!rep.has_errors(), "{}", rep.to_text());
    assert_same(&scene, &direct);
    assert_eq!(rep.entries[0].code, "ZIP_ENTRY_IMPORTED", "{}", rep.to_text());
    assert!(rep.entries[0].message.contains("'johnny.rar'"), "{}", rep.entries[0].message);
    assert!(scene.source_metadata.source_path.as_deref().is_some_and(|s| s.ends_with("johnny.rar!/scene.gltf")));
    // The same through the batch entry point (CLI, MCP, Studio).
    let (scene2, _, _) = batch::import_one(&reg, &r, None, None).unwrap();
    assert_same(&scene2, &direct);
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn textures_elsewhere_in_the_rar_are_found_by_name() {
    let reg = reg();
    let root = scratch("rar_textures");
    let temp = root.join("temp");
    let files = root.join("files");
    gltf_folder(&files);
    let png = std::fs::read(files.join("textures/ext.png")).unwrap();
    let json = std::fs::read(files.join("scene.gltf")).unwrap();
    let bin = std::fs::read(files.join("scene.bin")).unwrap();
    // The model in source/, its texture in a sibling folder.
    let r = root.join("pack.rar");
    write_rar(&r, &[Item::File("source/scene.gltf", &json), Item::File("source/scene.bin", &bin), Item::File("maps/ext.png", &png)]);
    let (scene, rep, _) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap();
    assert_eq!(scene.images.len(), 1);
    assert_eq!(scene.images[0].data, png, "{}", rep.to_text());
    assert!(codes(&rep).contains(&"ZIP_IMAGES_FROM_ARCHIVE"), "{}", rep.to_text());
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rar_in_zip_and_zip_in_rar_are_opened() {
    let reg = reg();
    let root = scratch("rar_nested");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let obj = std::fs::read(fixtures().join("quad_ngon.obj")).unwrap();
    let inner_rar = rar_bytes(&[Item::File("model.glb", &glb)]);
    let z = root.join("outer.zip");
    write_zip(&z, &[("source/inner.rar", &inner_rar), ("readme.txt", b"x")]);
    let l = list(&reg, &z, &Limits::default()).unwrap();
    assert_eq!(l.nested, ["source/inner.rar"]);
    assert_eq!(l.candidates[0].entry, "source/inner.rar!/model.glb");
    let (scene, rep, _) = import_zip(&reg, &z, &opts(&temp), None, None).unwrap();
    let (direct, _, _) = batch::import_one(&reg, &fixtures().join("chain_3bone.glb"), None, None).unwrap();
    assert_same(&scene, &direct);
    assert!(codes(&rep).contains(&"ZIP_NESTED_OPENED"), "{}", rep.to_text());
    let inner_zip = zip_bytes(&[("deep/quad.obj", &obj)]);
    let r = root.join("outer.rar");
    write_rar(&r, &[Item::File("inner.zip", &inner_zip), Item::File("top.glb", &glb)]);
    let l = list(&reg, &r, &Limits::default()).unwrap();
    let names: Vec<&str> = l.candidates.iter().map(|c| c.entry.as_str()).collect();
    assert_eq!(names, ["top.glb", "inner.zip!/deep/quad.obj"]);
    let o = ZipOptions { entry: Some("inner.zip!/deep/quad.obj".into()), ..opts(&temp) };
    let (scene, _, plugin) = import_zip(&reg, &r, &o, None, None).unwrap();
    assert_eq!((plugin.as_str(), scene.meshes.len()), (fmt_obj::PLUGIN_ID, 1));
    // A nested RAR that is not one is reported, not fatal.
    let r = root.join("bad_nested.rar");
    write_rar(&r, &[Item::File("broken.rar", b"Rar!\x1a\x07\x01\x00garbage"), Item::File("top.glb", &glb)]);
    let (_, rep, _) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap();
    assert!(codes(&rep).contains(&"ZIP_SKIPPED_NESTED_UNREADABLE"), "{}", rep.to_text());
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unsafe_rar_paths_refuse_the_whole_archive() {
    let reg = reg();
    let root = scratch("rar_traversal");
    let temp = root.join("temp");
    std::fs::create_dir_all(&temp).unwrap();
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    for (i, bad) in ["../evil.txt", "a/../../evil.txt", "/etc/evil.txt", "C:/evil.txt", "a\\..\\..\\evil.txt"].into_iter().enumerate() {
        let r = root.join(format!("bad{i}.rar"));
        write_rar(&r, &[Item::File("model.glb", &glb), Item::File(bad, b"x")]);
        let (msg, rep) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap_err();
        assert!(msg.contains("was not opened"), "{bad}: {msg}");
        assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_UNSAFE_PATH"], "{bad}");
        assert_empty(&temp);
    }
    assert!(!root.join("evil.txt").exists() && !root.parent().unwrap().join("evil.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rar_links_programs_hidden_and_duplicate_entries_are_skipped() {
    let reg = reg();
    let root = scratch("rar_names");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let r = root.join("names.rar");
    write_rar(
        &r,
        &[
            Item::Dir("models"),
            Item::File("models/Model.glb", &glb),
            Item::File("models/model.GLB", b"second"),
            Item::Link("models/link.obj", "/etc/passwd"),
            Item::File("run.exe", b"MZ"),
            Item::File("__MACOSX/._Model.glb", b"fork"),
            Item::File("CON.txt", b"x"),
        ],
    );
    let l = list(&reg, &r, &Limits::default()).unwrap();
    let names: Vec<&str> = l.candidates.iter().map(|c| c.entry.as_str()).collect();
    assert_eq!(names, ["models/Model.glb"]);
    let reason = |n: &str| l.skipped.iter().find(|s| s.entry == n).map(|s| s.reason);
    assert_eq!(reason("models/model.GLB"), Some(SkipReason::Duplicate));
    assert_eq!(reason("models/link.obj"), Some(SkipReason::Symlink));
    assert_eq!(reason("run.exe"), Some(SkipReason::Executable));
    assert_eq!(reason("__MACOSX/._Model.glb"), Some(SkipReason::Hidden));
    assert_eq!(reason("CON.txt"), Some(SkipReason::InvalidName));
    let (scene, _, _) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap();
    let (direct, _, _) = batch::import_one(&reg, &fixtures().join("chain_3bone.glb"), None, None).unwrap();
    assert_same(&scene, &direct);
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn encrypted_damaged_and_non_rar_files_give_clear_errors() {
    let reg = reg();
    let root = scratch("rar_errors");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    // Encrypted model: skipped and named.
    let r = root.join("locked.rar");
    write_rar(&r, &[Item::Encrypted("model.glb", &glb)]);
    let (msg, rep) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("encrypted") && msg.contains("password"), "{msg}");
    assert!(codes(rep.as_ref().unwrap()).contains(&"ZIP_ENTRY_ENCRYPTED"));
    // A wrong checksum: the model is not extracted, nothing is left behind.
    let r = root.join("damaged.rar");
    write_rar(&r, &[Item::BadCrc("model.glb", &glb)]);
    let (msg, rep) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("could not be extracted") && msg.contains("checksum"), "{msg}");
    assert!(codes(rep.as_ref().unwrap()).contains(&"ZIP_EXTRACT_FAILED"));
    // A damaged texture beside a good model: a note, and no partial file.
    let r = root.join("damaged_tex.rar");
    write_rar(&r, &[Item::File("model.glb", &glb), Item::BadCrc("tex.png", b"png bytes")]);
    let (_, rep, _) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap();
    assert!(codes(&rep).contains(&"ZIP_EXTRACT_FAILED"), "{}", rep.to_text());
    // Not a RAR at all.
    let r = root.join("fake.rar");
    std::fs::write(&r, b"not a rar").unwrap();
    let (msg, rep) = import_zip(&reg, &r, &opts(&temp), None, None).unwrap_err();
    assert!(msg.contains("not a readable RAR"), "{msg}");
    assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_UNREADABLE"]);
    // A RAR named .zip is read as the RAR it is.
    let z = root.join("really_a_rar.zip");
    write_rar(&z, &[Item::File("model.glb", &glb)]);
    assert!(import_zip(&reg, &z, &opts(&temp), None, None).is_ok());
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rar_limits_are_the_zip_limits() {
    let reg = reg();
    let root = scratch("rar_limits");
    let temp = root.join("temp");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    let r = root.join("pack.rar");
    write_rar(&r, &[Item::File("model.glb", &glb), Item::File("textures/a.png", &[7u8; 5000])]);
    let tight = |l: Limits| ZipOptions { limits: l, ..opts(&temp) };
    let (_, rep) = import_zip(&reg, &r, &tight(Limits { max_total_bytes: 1000, ..Limits::default() }), None, None).unwrap_err();
    assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_LIMIT_TOTAL_SIZE"]);
    let (_, rep) = import_zip(&reg, &r, &tight(Limits { max_entry_bytes: 1000, ..Limits::default() }), None, None).unwrap_err();
    assert!(codes(rep.as_ref().unwrap()).contains(&"ZIP_LIMIT_ENTRY_SIZE"));
    let (_, rep) = import_zip(&reg, &r, &tight(Limits { max_entries: 1, ..Limits::default() }), None, None).unwrap_err();
    assert_eq!(codes(rep.as_ref().unwrap()), ["ZIP_LIMIT_ENTRIES"]);
    assert_empty(&temp);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn batch_folders_include_rar_archives() {
    let reg = reg();
    let root = scratch("rar_folder");
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    std::fs::write(root.join("a.glb"), &glb).unwrap();
    write_rar(&root.join("b.rar"), &[Item::File("x.glb", &glb)]);
    write_zip(&root.join("c.zip"), &[("x.glb", &glb)]);
    let got = batch::collect_inputs(&reg, std::slice::from_ref(&root)).unwrap();
    assert_eq!(got, [root.join("a.glb"), root.join("b.rar"), root.join("c.zip")]);
    let _ = std::fs::remove_dir_all(&root);
}

/// BSD-2-Clause: binary distributions must reproduce rar-reader's notices.
/// `THIRD_PARTY_NOTICES.txt` (shipped in every package) must hold the
/// locked crate's LICENSE and NOTICE verbatim, under its version.
#[test]
fn third_party_notices_reproduce_rar_readers_license_and_notice() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // The locked version from Cargo.lock and its source in the cargo
    // registry: `cargo metadata` would need every platform's crates (the
    // Linux CI cache has no iOS-only ones).
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let version = lock
        .split("[[package]]")
        .find(|p| p.lines().any(|l| l.trim() == r#"name = "rar-reader""#))
        .and_then(|p| p.lines().find_map(|l| l.trim().strip_prefix("version = \"")?.strip_suffix('"')))
        .expect("rar-reader is in Cargo.lock")
        .to_string();
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| PathBuf::from(h).join(".cargo"))).expect("cargo home");
    let dir = std::fs::read_dir(home.join("registry/src"))
        .expect("cargo registry sources")
        .flatten()
        .map(|d| d.path().join(format!("rar-reader-{version}")))
        .find(|p| p.join("Cargo.toml").is_file())
        .unwrap_or_else(|| panic!("rar-reader {version} source under {}", home.display()));
    let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    assert!(manifest.lines().any(|l| l.trim() == r#"license = "BSD-2-Clause""#), "re-check ADR-0015 if the licence changed");
    let lf = |p: &Path| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n");
    let notices = lf(&root.join("THIRD_PARTY_NOTICES.txt"));
    assert!(notices.contains(&format!("rar-reader {version} ")), "THIRD_PARTY_NOTICES.txt names another rar-reader version than {version}");
    for f in ["LICENSE", "NOTICE"] {
        assert!(notices.contains(&lf(&dir.join(f))), "THIRD_PARTY_NOTICES.txt lacks rar-reader {version}'s {f} verbatim; copy it from {}", dir.display());
    }
}

/// `BW_RAR_WRITE=<folder>` writes the test archives there, so another RAR
/// reader (7-Zip, bsdtar) can check the test writer.
#[test]
#[ignore = "needs BW_RAR_WRITE=<folder>"]
fn write_test_archives_for_other_readers() {
    let Some(dir) = std::env::var_os("BW_RAR_WRITE") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let glb = std::fs::read(fixtures().join("chain_3bone.glb")).unwrap();
    write_rar(&dir.join("plain.rar"), &[Item::Dir("models"), Item::File("models/model.glb", &glb), Item::File("empty.txt", b"")]);
    write_rar(&dir.join("link.rar"), &[Item::File("a.txt", b"a"), Item::Link("l.txt", "a.txt")]);
}
