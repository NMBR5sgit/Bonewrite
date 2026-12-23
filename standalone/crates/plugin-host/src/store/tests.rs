//! Plugin store tests with data-only packages and a fake native package
//! whose "library" cannot load. Real native packages are exercised in
//! `tests/store_native.rs`.

use super::*;
use crate::manifest;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, AtomicOrdering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_store_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(p: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn caps_toml(caps: &[&str]) -> String {
    format!("[{}]", caps.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", "))
}

/// A data-only template pack.
fn data_pkg(dir: &Path, id: &str, version: &str, caps: &[&str]) -> PathBuf {
    let _ = std::fs::remove_dir_all(dir);
    write(
        &dir.join("plugin.toml"),
        format!("id = \"{id}\"\nname = \"Test pack\"\nversion = \"{version}\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\ncapabilities = {}\n", caps_toml(caps)).as_bytes(),
    );
    write(&dir.join("templates/biped.json"), format!("{{\"version\": \"{version}\"}}").as_bytes());
    dir.to_path_buf()
}

/// An importer package whose library is garbage: it never loads.
fn broken_native_pkg(dir: &Path, id: &str, version: &str) -> PathBuf {
    let _ = std::fs::remove_dir_all(dir);
    write(
        &dir.join("plugin.toml"),
        format!("id = \"{id}\"\nname = \"Broken\"\nversion = \"{version}\"\napi_version = \"1\"\nkinds = [\"importer\"]\nlibrary = \"fake\"\n[importer]\nextensions = [\"zzq\"]\n").as_bytes(),
    );
    let lib = format!("{}fake{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    write(&dir.join("bin").join(manifest::platform_dir()).join(lib), b"this is not a library");
    dir.to_path_buf()
}

/// A zip with `plugin.toml` from `pkg_manifest` plus raw entries.
fn raw_zip(out: &Path, manifest_text: &str, entries: &[(&str, &[u8])]) {
    let mut zw = zip::ZipWriter::new(std::fs::File::create(out).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    zw.start_file("plugin.toml", o).unwrap();
    zw.write_all(manifest_text.as_bytes()).unwrap();
    for (name, bytes) in entries {
        zw.start_file(*name, o).unwrap();
        zw.write_all(bytes).unwrap();
    }
    zw.finish().unwrap();
}

const DATA_MANIFEST: &str = "id = \"test.zip\"\nname = \"Zip\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n";

fn staging_is_empty(store: &PluginStore) -> bool {
    std::fs::read_dir(store.staging_root()).map(|mut r| r.next().is_none()).unwrap_or(true)
}

#[test]
fn version_ordering_is_numeric_per_part() {
    assert_eq!(compare_versions("1.10.0", "1.9.9"), Ordering::Greater);
    assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Less);
    assert_eq!(compare_versions("2.0.0", "2.0.0"), Ordering::Equal);
    assert_eq!(compare_versions("1.0.0-beta", "1.0.0-alpha"), Ordering::Greater);
    let mut v = vec!["10.0.0", "2.0.0", "1.2.0", "1.10.0"];
    v.sort_by(|a, b| compare_versions(a, b));
    assert_eq!(v, ["1.2.0", "1.10.0", "2.0.0", "10.0.0"]);
}

#[test]
fn entry_names_are_checked() {
    for bad in ["", "/abs", "\\abs", "a\\b", "C:/x", "c:x", "a/../b", "../x", "./x", "a//b", "CON", "con.txt", "lpt1.dll", "a./b", "a /b", "x\0y"] {
        assert!(package::check_entry_name(bad).is_err(), "{bad:?} accepted");
    }
    for good in ["plugin.toml", "bin/windows-x86_64/a.dll", "docs/", "icons/console.png", "a.b.c"] {
        assert!(package::check_entry_name(good).is_ok(), "{good:?} rejected");
    }
}

#[test]
fn inspect_has_no_side_effects() {
    let t = Tmp::new("inspect");
    let pkg = data_pkg(&t.path("src/pack"), "test.pack", "1.0.0", &["read_files"]);
    write(&pkg.join(".git/HEAD"), b"ref: main");
    let root = t.path("plugins");
    let store = PluginStore::open(&root).unwrap();
    let p = store.inspect(&pkg).unwrap();
    assert_eq!(p.manifest.id, "test.pack");
    assert_eq!(p.backend, Backend::Data);
    assert_eq!(p.capabilities, ["read_files"]);
    assert_eq!(p.kinds, ["template_pack"]);
    assert!(p.contents.data_only && !p.contents.wasm && p.contents.platforms.is_empty());
    assert_eq!(p.installed_version, None);
    assert_eq!(p.files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["plugin.toml", "templates/biped.json"]);
    assert!(p.notes.iter().any(|n| n.contains(".git/")), "{:?}", p.notes);

    let bundle = t.path("pack.rigplugin");
    pack(&pkg, &bundle).unwrap();
    let z = store.inspect(&bundle).unwrap();
    assert_eq!(z.manifest, p.manifest);
    assert_eq!(z.files, p.files);
    assert!(!root.exists(), "inspect created the store root");
}

#[test]
fn hostile_bundles_are_rejected_before_anything_changes() {
    let t = Tmp::new("hostile");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    let bad: &[&str] = &["../evil.txt", "/abs.txt", "C:/x.txt", "a\\..\\..\\b.txt", "templates/../../b.txt", "NUL.txt", "templates/./x"];
    for (i, name) in bad.iter().enumerate() {
        let z = t.path(&format!("bad{i}.rigplugin"));
        raw_zip(&z, DATA_MANIFEST, &[(name, b"x")]);
        assert!(matches!(store.inspect(&z), Err(StoreError::Invalid(_))), "{name}: inspect accepted");
        let e = store.install(&mut reg, &z, &[] as &[&str]).unwrap_err();
        assert!(matches!(e, StoreError::Invalid(_)), "{name}: {e}");
    }
    // Symbolic link entries.
    let z = t.path("link.rigplugin");
    {
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zw.start_file("plugin.toml", o).unwrap();
        zw.write_all(DATA_MANIFEST.as_bytes()).unwrap();
        zw.add_symlink("templates/link", "../../../etc/passwd", o).unwrap();
        zw.finish().unwrap();
    }
    let e = store.inspect(&z).unwrap_err();
    assert!(e.to_string().contains("symbolic link"), "{e}");
    // Duplicate and case-colliding names.
    let z = t.path("dup.rigplugin");
    raw_zip(&z, DATA_MANIFEST, &[("templates/A.json", b"1"), ("templates/a.json", b"2")]);
    assert!(store.inspect(&z).unwrap_err().to_string().contains("letter case"));
    // Not a zip at all / no manifest.
    let z = t.path("junk.rigplugin");
    write(&z, b"PK? no");
    assert!(matches!(store.inspect(&z), Err(StoreError::Invalid(_))));
    let z = t.path("nomanifest.rigplugin");
    {
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        zw.start_file("readme.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zw.finish().unwrap();
    }
    assert!(store.inspect(&z).unwrap_err().to_string().contains("no plugin.toml"));

    assert!(!t.path("evil.txt").exists() && !t.path("b.txt").exists());
    assert!(reg.plugins().is_empty());
    assert!(store.list().is_empty());
    assert!(staging_is_empty(&store));
}

#[test]
fn size_and_entry_limits_are_enforced() {
    let t = Tmp::new("limits");
    let root = t.path("plugins");
    let small = Limits { max_total_bytes: 500, max_entries: 4 };
    let mut store = PluginStore::open(&root).unwrap().with_limits(small);
    let mut reg = Registry::default();
    let big = vec![b'x'; 1000];
    let z = t.path("big.rigplugin");
    raw_zip(&z, DATA_MANIFEST, &[("templates/big.bin", &big)]);
    let e = store.install(&mut reg, &z, &[] as &[&str]).unwrap_err();
    assert!(e.to_string().contains("expands beyond 500 bytes"), "{e}");
    let pkg = data_pkg(&t.path("src/big"), "test.big", "1.0.0", &[]);
    write(&pkg.join("templates/big.bin"), &big);
    assert!(store.inspect(&pkg).unwrap_err().to_string().contains("expands beyond"));
    assert!(pack_with_limits(&pkg, &t.path("big2.rigplugin"), small).is_err());
    let many: Vec<(String, Vec<u8>)> = (0..6).map(|i| (format!("templates/{i}.json"), b"{}".to_vec())).collect();
    let refs: Vec<(&str, &[u8])> = many.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    let z = t.path("many.rigplugin");
    raw_zip(&z, DATA_MANIFEST, &refs);
    assert!(store.inspect(&z).unwrap_err().to_string().contains("entries"));
    assert!(reg.plugins().is_empty() && !root.join("test.zip").exists() && !root.join("test.big").exists());
    assert!(staging_is_empty(&store));
}

#[test]
fn fresh_install_update_and_reinstall() {
    let t = Tmp::new("update");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    let v1 = data_pkg(&t.path("src/v1"), "test.pack", "1.0.0", &["read_files"]);
    let out = store.install(&mut reg, &v1, &["read_files"]).unwrap();
    assert_eq!((out.version.as_str(), out.previous_version.as_deref(), out.backend, out.loaded), ("1.0.0", None, Backend::Data, true));
    assert_eq!(out.approved, ["read_files"]);
    let p = reg.get("test.pack").unwrap();
    assert_eq!(p.manifest.version, "1.0.0");
    assert_eq!(p.package.as_deref(), Some(root.join("test.pack").as_path()));
    assert!(p.granted.read_files);
    assert!(root.join("test.pack/templates/biped.json").is_file());

    // Update through a bundle: the old version is archived, approvals kept.
    let v2 = data_pkg(&t.path("src/v2"), "test.pack", "2.0.0", &["read_files"]);
    let bundle = t.path("v2.rigplugin");
    pack(&v2, &bundle).unwrap();
    assert_eq!(store.inspect(&bundle).unwrap().installed_version.as_deref(), Some("1.0.0"));
    let out = store.install(&mut reg, &bundle, &[] as &[&str]).unwrap();
    assert_eq!(out.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(out.approved, ["read_files"]);
    assert_eq!(reg.get("test.pack").unwrap().manifest.version, "2.0.0");
    assert!(reg.get("test.pack").unwrap().granted.read_files);
    assert_eq!(store.versions("test.pack"), ["1.0.0"]);
    let archived = std::fs::read_to_string(root.join(".store/versions/test.pack/1.0.0/templates/biped.json")).unwrap();
    assert!(archived.contains("1.0.0"));

    // Reinstalling the active version archives it too (replacing nothing).
    let out = store.install(&mut reg, &bundle, &[] as &[&str]).unwrap();
    assert_eq!(out.previous_version.as_deref(), Some("2.0.0"));
    assert_eq!(store.versions("test.pack"), ["1.0.0", "2.0.0"]);
    // ... and once more: the archived 2.0.0 copy is replaced, with a note.
    let out = store.install(&mut reg, &bundle, &[] as &[&str]).unwrap();
    assert!(out.notes.iter().any(|n| n.contains("replaced the previously archived copy of version 2.0.0")), "{:?}", out.notes);
    assert_eq!(store.versions("test.pack"), ["1.0.0", "2.0.0"]);

    let actions: Vec<Action> = store.state().history.iter().map(|h| h.action).collect();
    assert_eq!(actions, [Action::Install, Action::Update, Action::Update, Action::Update]);
    assert_eq!(store.state().history.iter().map(|h| h.seq).collect::<Vec<_>>(), [1, 2, 3, 4]);
    assert!(staging_is_empty(&store));
    assert_eq!(reg.plugins().len(), 1);
}

#[test]
fn dropped_capabilities_lose_their_approval_on_update() {
    let t = Tmp::new("dropcap");
    let mut store = PluginStore::open(t.path("plugins")).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a"), "test.pack", "1.0.0", &["read_files", "write_files"]), &["read_files", "write_files"]).unwrap();
    let out = store.install(&mut reg, &data_pkg(&t.path("b"), "test.pack", "1.1.0", &["read_files"]), &[] as &[&str]).unwrap();
    assert_eq!(out.approved, ["read_files"]);
    assert!(out.notes.iter().any(|n| n.contains("'write_files' dropped")), "{:?}", out.notes);
    assert_eq!(store.trust().approvals["test.pack"].iter().collect::<Vec<_>>(), ["read_files"]);
}

#[test]
fn approving_an_undeclared_capability_installs_nothing() {
    let t = Tmp::new("undeclared");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    let pkg = data_pkg(&t.path("src"), "test.pack", "1.0.0", &["read_files"]);
    let e = store.install(&mut reg, &pkg, &["write_files"]).unwrap_err();
    assert!(matches!(&e, StoreError::Invalid(m) if m.contains("'write_files' is not declared")), "{e}");
    assert!(!root.join("test.pack").exists() && reg.plugins().is_empty());
    assert!(store.state().history.is_empty());
}

#[test]
fn failed_update_rolls_back_automatically() {
    let t = Tmp::new("rollback_auto");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("v1"), "test.flaky", "1.0.0", &[]), &[] as &[&str]).unwrap();
    let state_before = std::fs::read(root.join(".store/state.json")).unwrap();

    let bad = broken_native_pkg(&t.path("v2"), "test.flaky", "2.0.0");
    assert_eq!(store.inspect(&bad).unwrap().backend, Backend::Native);
    let e = store.install(&mut reg, &bad, &[] as &[&str]).unwrap_err();
    match &e {
        StoreError::LoadFailed { id, recovery, .. } => {
            assert_eq!(id, "test.flaky");
            assert!(recovery.contains("rolled back to version 1.0.0, which is loaded again"), "{recovery}");
        }
        other => panic!("{other}"),
    }
    assert!(e.to_string().contains("failed to load"));
    assert_eq!(reg.get("test.flaky").unwrap().manifest.version, "1.0.0");
    assert_eq!(store.installed("test.flaky").unwrap().version, "1.0.0");
    assert!(store.versions("test.flaky").is_empty(), "archive must move back");
    assert_eq!(std::fs::read(root.join(".store/state.json")).unwrap(), state_before, "state unchanged");
    assert!(staging_is_empty(&store));

    // A fresh install that cannot load leaves nothing behind.
    let fresh = broken_native_pkg(&t.path("v3"), "test.broken", "1.0.0");
    let e = store.install(&mut reg, &fresh, &[] as &[&str]).unwrap_err();
    assert!(matches!(&e, StoreError::LoadFailed { recovery, .. } if recovery == "nothing was installed"), "{e}");
    assert!(!root.join("test.broken").exists());
    assert!(reg.get("test.broken").is_none());
    assert!(staging_is_empty(&store));
}

#[test]
fn uninstall_then_rollback_reinstalls() {
    let t = Tmp::new("uninstall");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("v1"), "test.pack", "1.0.0", &["read_files"]), &["read_files"]).unwrap();
    store.disable(&mut reg, "test.pack").unwrap();
    store.enable(&mut reg, "test.pack").unwrap();
    let ch = store.uninstall(&mut reg, "test.pack").unwrap();
    assert_eq!(ch.version.as_deref(), Some("1.0.0"));
    assert!(reg.get("test.pack").is_none());
    assert!(!root.join("test.pack").exists());
    assert_eq!(store.versions("test.pack"), ["1.0.0"]);
    assert!(!store.trust().approvals.contains_key("test.pack"));
    assert!(!reg.trust().approvals.contains_key("test.pack"));
    assert!(matches!(store.uninstall(&mut reg, "test.pack"), Err(StoreError::NotInstalled(_))));
    let listed = store.list();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].installed && listed[0].archived == ["1.0.0"]);

    let ch = store.rollback(&mut reg, "test.pack").unwrap();
    assert_eq!((ch.version.as_deref(), ch.previous_version.as_deref(), ch.loaded), (Some("1.0.0"), None, true));
    assert!(ch.notes.iter().any(|n| n.contains("not approved: read_files")), "{:?}", ch.notes);
    assert!(reg.get("test.pack").is_some_and(|p| !p.granted.read_files));
    assert!(store.versions("test.pack").is_empty());
    assert!(matches!(store.rollback(&mut reg, "test.pack"), Err(StoreError::NoArchive(_))));
    assert!(matches!(store.rollback(&mut reg, "test.none"), Err(StoreError::NoArchive(m)) if m.contains("not installed")));
}

#[test]
fn rollback_steps_back_through_versions() {
    let t = Tmp::new("steps");
    let mut store = PluginStore::open(t.path("plugins")).unwrap();
    let mut reg = Registry::default();
    for v in ["1.0.0", "1.10.0", "1.9.0"] {
        store.install(&mut reg, &data_pkg(&t.path(v), "test.pack", v, &[]), &[] as &[&str]).unwrap();
    }
    // Active 1.9.0; archived 1.0.0 and 1.10.0 → the newest older one is 1.0.0.
    assert_eq!(store.versions("test.pack"), ["1.0.0", "1.10.0"]);
    let ch = store.rollback(&mut reg, "test.pack").unwrap();
    assert_eq!((ch.previous_version.as_deref(), ch.version.as_deref()), (Some("1.9.0"), Some("1.0.0")));
    assert_eq!(reg.get("test.pack").unwrap().manifest.version, "1.0.0");
    // Nothing older than 1.0.0 → the newest archive (1.10.0).
    let ch = store.rollback(&mut reg, "test.pack").unwrap();
    assert_eq!(ch.version.as_deref(), Some("1.10.0"));
    assert_eq!(store.versions("test.pack"), ["1.0.0", "1.9.0"]);
    let ch = store.rollback_to(&mut reg, "test.pack", "1.9.0").unwrap();
    assert_eq!(ch.version.as_deref(), Some("1.9.0"));
    assert!(matches!(store.rollback_to(&mut reg, "test.pack", "1.9.0"), Err(StoreError::NoArchive(_))));
    assert!(matches!(store.rollback_to(&mut reg, "test.pack", "../x"), Err(StoreError::Invalid(_))));
    assert_eq!(reg.plugins().len(), 1);
}

#[test]
fn enable_and_disable_take_effect_immediately_and_persist() {
    let t = Tmp::new("toggle");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a"), "test.a", "1.0.0", &[]), &[] as &[&str]).unwrap();
    store.install(&mut reg, &data_pkg(&t.path("b"), "test.b", "1.0.0", &[]), &[] as &[&str]).unwrap();
    let ch = store.disable(&mut reg, "test.a").unwrap();
    assert!(!ch.loaded && ch.notes.contains(&"unloaded".to_string()));
    assert!(reg.get("test.a").is_none() && reg.get("test.b").is_some());
    assert!(store.disable(&mut reg, "test.a").unwrap().notes.contains(&"already disabled".to_string()));

    // A restart: the disabled plugin stays unloaded.
    let reopened = PluginStore::open(&root).unwrap();
    assert!(!reopened.is_enabled("test.a"));
    let mut fresh = Registry::default();
    let loaded = reopened.load_into(&mut fresh);
    assert_eq!(loaded.len(), 1, "{loaded:?}");
    assert_eq!(loaded[0].1.as_ref().unwrap(), "test.b");
    assert!(fresh.get("test.a").is_none());

    // Updating a disabled plugin keeps it disabled and unloaded.
    let out = store.install(&mut reg, &data_pkg(&t.path("a2"), "test.a", "1.1.0", &[]), &[] as &[&str]).unwrap();
    assert!(!out.loaded && out.notes.iter().any(|n| n.contains("disabled")), "{:?}", out.notes);
    assert!(reg.get("test.a").is_none());

    let ch = store.enable(&mut reg, "test.a").unwrap();
    assert!(ch.loaded);
    assert_eq!(reg.get("test.a").unwrap().manifest.version, "1.1.0");
    assert!(PluginStore::open(&root).unwrap().is_enabled("test.a"));
    assert!(matches!(store.enable(&mut reg, "test.nope"), Err(StoreError::NotInstalled(_))));
}

#[test]
fn enabling_a_package_that_cannot_load_keeps_it_disabled() {
    let t = Tmp::new("enable_fail");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a"), "test.a", "1.0.0", &[]), &[] as &[&str]).unwrap();
    store.disable(&mut reg, "test.a").unwrap();
    // The files on disk get broken while disabled.
    broken_native_pkg(&root.join("test.a"), "test.a", "1.0.0");
    let e = store.enable(&mut reg, "test.a").unwrap_err();
    assert!(matches!(&e, StoreError::LoadFailed { recovery, .. } if recovery == "it stays disabled"), "{e}");
    assert!(!store.is_enabled("test.a") && !PluginStore::open(&root).unwrap().is_enabled("test.a"));
}

#[test]
fn approvals_persist_and_take_effect_after_reload() {
    let t = Tmp::new("approve");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a"), "test.a", "1.0.0", &["read_files", "write_files"]), &[] as &[&str]).unwrap();
    assert!(!reg.get("test.a").unwrap().granted.read_files);
    let ch = store.set_approval(&mut reg, "test.a", "read_files", true).unwrap();
    assert!(ch.loaded && ch.notes.contains(&"reloaded".to_string()));
    let p = reg.get("test.a").unwrap();
    assert!(p.granted.read_files && !p.granted.write_files);
    assert!(matches!(store.set_approval(&mut reg, "test.a", "network", true), Err(StoreError::Invalid(_))));
    assert!(matches!(store.set_approval(&mut reg, "test.zz", "read_files", true), Err(StoreError::NotInstalled(_))));
    assert!(store.set_approval(&mut reg, "test.a", "read_files", true).unwrap().notes[0].contains("already approved"));

    // Persisted: a new process sees the grant.
    let reopened = PluginStore::open(&root).unwrap();
    let mut fresh = Registry::default();
    assert!(reopened.load_into(&mut fresh).iter().all(|r| r.1.is_ok()));
    assert!(fresh.get("test.a").unwrap().granted.read_files);

    store.set_approval(&mut reg, "test.a", "read_files", false).unwrap();
    assert!(!reg.get("test.a").unwrap().granted.read_files);
    let actions: Vec<(Action, Option<String>)> = store.state().history.iter().map(|h| (h.action, h.detail.clone())).collect();
    assert_eq!(actions[1..], [(Action::Approve, Some("read_files".into())), (Action::Revoke, Some("read_files".into()))]);
    let mut fresh = Registry::default();
    PluginStore::open(&root).unwrap().load_into(&mut fresh);
    assert!(!fresh.get("test.a").unwrap().granted.read_files);
}

#[test]
fn load_into_keeps_existing_trust_and_skips_store_metadata() {
    let t = Tmp::new("load_into");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a1"), "test.a", "1.0.0", &["read_files"]), &["read_files"]).unwrap();
    store.install(&mut reg, &data_pkg(&t.path("a2"), "test.a", "2.0.0", &["read_files"]), &[] as &[&str]).unwrap();
    // A package whose directory does not match its id is reported.
    data_pkg(&root.join("wrong.name"), "test.other", "1.0.0", &[]);
    assert!(root.join(".store/versions/test.a/1.0.0/plugin.toml").is_file());

    // Plain load_dir already ignores .store (no plugin.toml at its top).
    let mut plain = Registry::default();
    let res = plain.load_dir(&root);
    assert!(res.iter().all(|(p, _)| !p.ends_with(STORE_DIR)), "{res:?}");
    assert_eq!(res.len(), 2);

    let mut trust = Trust::default();
    trust.approve("cli.given", "write_files");
    let mut fresh = Registry::new(trust);
    let res = PluginStore::open(&root).unwrap().load_into(&mut fresh);
    assert_eq!(res.len(), 2, "{res:?}");
    assert_eq!(res[0].1.as_ref().unwrap(), "test.a");
    let e = res[1].1.as_ref().unwrap_err().to_string();
    assert!(e.contains("differs from manifest id 'test.other'"), "{e}");
    assert!(fresh.get("test.other").is_none());
    assert_eq!(fresh.get("test.a").unwrap().manifest.version, "2.0.0");
    assert!(fresh.trust().is_approved("cli.given", "write_files") && fresh.trust().is_approved("test.a", "read_files"));
    let listed = store.list();
    let ids: Vec<&str> = listed.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["test.a", "wrong.name"]);
    assert_eq!(listed[0].archived, ["1.0.0"]);
    assert_eq!(listed[0].approved, ["read_files"]);
    assert_eq!(listed[0].path.as_deref(), Some(root.join("test.a").as_path()));
    assert_eq!(listed[1].version.as_deref(), Some("1.0.0"));
}

mod builtin {
    use bw_plugin_abi::*;
    pub const MANIFEST: &str = "id = \"test.builtin\"\nname = \"B\"\nversion = \"1.0.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n";
    static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_VERSION, plugin_id: c"test.builtin".as_ptr(), kinds: RIG_KIND_TEMPLATE_PACK };
    extern "C" fn info() -> *const RigPluginInfo {
        &INFO
    }
    extern "C" fn init(_h: *mut RigHost) -> i32 {
        RIG_OK
    }
    extern "C" fn shutdown() {}
    pub const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: None, get_exporter: None, manifest_toml: MANIFEST };
}

#[test]
fn ids_owned_elsewhere_are_conflicts() {
    let t = Tmp::new("conflict");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    reg.register_builtin(builtin::ENTRY).unwrap();
    let e = store.install(&mut reg, &data_pkg(&t.path("b"), "test.builtin", "2.0.0", &[]), &[] as &[&str]).unwrap_err();
    assert!(matches!(&e, StoreError::Conflict(m) if m.contains("built-in")), "{e}");
    assert!(!root.join("test.builtin").exists());

    // Loaded from another plugin directory.
    let other = t.path("other");
    data_pkg(&other.join("test.x"), "test.x", "1.0.0", &[]);
    reg.load_dir(&other);
    let e = store.install(&mut reg, &data_pkg(&t.path("x"), "test.x", "1.0.0", &[]), &[] as &[&str]).unwrap_err();
    assert!(matches!(&e, StoreError::Conflict(m) if m.contains("outside this store")), "{e}");
    // Installing from inside the store is refused.
    store.install(&mut reg, &data_pkg(&t.path("y"), "test.y", "1.0.0", &[]), &[] as &[&str]).unwrap();
    assert!(matches!(store.install(&mut reg, &root.join("test.y"), &[] as &[&str]), Err(StoreError::Invalid(m)) if m.contains("inside the plugin store")));
}

#[test]
fn pack_is_deterministic_and_installs() {
    let t = Tmp::new("pack");
    let pkg = data_pkg(&t.path("src/pack"), "test.pack", "1.2.3", &[]);
    write(&pkg.join(".git/config"), b"[core]");
    write(&pkg.join(".store/state.json"), b"{}");
    write(&pkg.join("docs/readme.md"), b"# hi");
    let (a, b) = (t.path("a.rigplugin"), t.path("b.rigplugin"));
    let ra = pack(&pkg, &a).unwrap();
    // Touch the files (new mtimes) and pack again.
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&pkg.join("docs/readme.md"), b"# hi");
    let rb = pack(&pkg, &b).unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), "pack must be byte-identical");
    assert_eq!(ra.files, rb.files);
    assert_eq!((ra.id.as_str(), ra.version.as_str()), ("test.pack", "1.2.3"));
    assert_eq!(ra.files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["docs/readme.md", "plugin.toml", "templates/biped.json"]);
    assert_eq!(ra.skipped, [".git/", ".store/"]);
    assert!(ra.contents.data_only);
    assert_eq!(ra.archive_bytes, std::fs::metadata(&a).unwrap().len());
    // Entry names and timestamps inside.
    let mut z = zip::ZipArchive::new(std::fs::File::open(&a).unwrap()).unwrap();
    let names: Vec<String> = (0..z.len()).map(|i| z.by_index(i).unwrap().name().unwrap().into_owned()).collect();
    assert_eq!(names, ["docs/readme.md", "plugin.toml", "templates/biped.json"]);
    assert_eq!(z.by_index(0).unwrap().last_modified(), Some(zip::DateTime::default()));

    let mut store = PluginStore::open(t.path("plugins")).unwrap();
    let mut reg = Registry::default();
    let out = store.install(&mut reg, &a, &[] as &[&str]).unwrap();
    assert_eq!(out.version, "1.2.3");
    assert_eq!(std::fs::read(t.path("plugins/test.pack/docs/readme.md")).unwrap(), b"# hi");
    assert!(!t.path("plugins/test.pack/.git").exists());

    // Refusals: output inside the package, a package with no code, a bad manifest.
    assert!(pack(&pkg, &pkg.join("self.rigplugin")).unwrap_err().to_string().contains("inside the package"));
    let nocode = t.path("src/nocode");
    write(&nocode.join("plugin.toml"), b"id = \"test.nocode\"\nname = \"N\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"importer\"]\n[importer]\nextensions = [\"q\"]\n");
    assert!(pack(&nocode, &t.path("n.rigplugin")).unwrap_err().to_string().contains("has no code"));
    write(&nocode.join("plugin.toml"), b"id = \"NoDots\"");
    assert!(matches!(pack(&nocode, &t.path("n.rigplugin")), Err(StoreError::Invalid(_))));
    assert!(!t.path("n.rigplugin").exists() && !t.path("n.rigplugin.tmp").exists());
    // Cross-platform binaries are reported per platform; a foreign-only
    // package packs but does not install here.
    let foreign = t.path("src/foreign");
    write(&foreign.join("plugin.toml"), b"id = \"test.foreign\"\nname = \"F\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"importer\"]\n[importer]\nextensions = [\"q\"]\n");
    write(&foreign.join("bin/plan9-mips/libf.so"), b"\x7fELF");
    let r = pack(&foreign, &t.path("f.rigplugin")).unwrap();
    assert_eq!(r.contents.platforms, ["plan9-mips"]);
    let e = store.inspect(&t.path("f.rigplugin")).unwrap_err().to_string();
    assert!(e.contains("no code for this platform") && e.contains("plan9-mips"), "{e}");
}

#[test]
fn wasm_packages_are_accepted() {
    let t = Tmp::new("wasm");
    let pkg = t.path("src/w");
    write(&pkg.join("plugin.toml"), b"id = \"test.wasm\"\nname = \"W\"\nversion = \"0.1.0\"\napi_version = \"1\"\nkinds = [\"importer\"]\n[importer]\nextensions = [\"wq\"]\n");
    write(&pkg.join("module.wasm"), b"\0asm\x01\0\0\0");
    let store = PluginStore::open(t.path("plugins")).unwrap();
    let p = store.inspect(&pkg).unwrap();
    assert_eq!(p.backend, Backend::Wasm);
    assert!(p.contents.wasm);
    assert!(pack(&pkg, &t.path("w.rigplugin")).unwrap().contents.wasm);
    // Without a WASM loader in the registry, installing fails and rolls back.
    let mut store = store;
    let mut reg = Registry::default();
    let e = store.install(&mut reg, &pkg, &[] as &[&str]).unwrap_err();
    assert!(matches!(e, StoreError::LoadFailed { .. }), "{e}");
    assert!(!t.path("plugins/test.wasm").exists());
}

#[test]
fn state_survives_reopen_and_newer_formats_are_refused() {
    let t = Tmp::new("state");
    let root = t.path("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    store.install(&mut reg, &data_pkg(&t.path("a"), "test.a", "1.0.0", &["read_files"]), &["read_files"]).unwrap();
    store.disable(&mut reg, "test.a").unwrap();
    let reopened = PluginStore::open(&root).unwrap();
    assert_eq!(reopened.state(), store.state());
    assert_eq!(reopened.state().format, STATE_FORMAT);
    assert!(!root.join(".store/state.json.tmp").exists());

    // Unknown keys written by a later minor version are kept.
    let path = root.join(".store/state.json");
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["future"] = serde_json::json!({"x": 1});
    std::fs::write(&path, v.to_string()).unwrap();
    let mut s = PluginStore::open(&root).unwrap();
    s.enable(&mut reg, "test.a").unwrap();
    let back: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(back["future"]["x"], 1);

    v["format_version"] = serde_json::json!(STATE_FORMAT_VERSION + 1);
    std::fs::write(&path, v.to_string()).unwrap();
    assert!(matches!(PluginStore::open(&root), Err(StoreError::State(m)) if m.contains("newer")));
    std::fs::write(&path, "{ not json").unwrap();
    assert!(matches!(PluginStore::open(&root), Err(StoreError::State(_))));
}
