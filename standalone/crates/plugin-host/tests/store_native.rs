//! The plugin store with a real native package (the STL plugin built as a
//! cdylib): install from a `.rigplugin`, approvals, update while loaded
//! (Windows cannot replace a loaded DLL), rollback, disable/enable and
//! uninstall — all in one running registry, without a restart.

use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::store::{Backend, PluginStore, pack};
use bw_plugin_host::{HostError, OpOptions, Registry};
use std::path::{Path, PathBuf};

const STL_ID: &str = "bonewrite.stl";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Build the STL cdylib into this test's target directory and profile.
fn built_library() -> PathBuf {
    let name = format!("{}fmt_stl_plugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf(); // target/<profile>
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "fmt_stl_plugin", "--lib"]).arg("--target-dir").arg(target_dir).current_dir(workspace());
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    assert!(cmd.status().expect("run cargo build").success(), "building fmt_stl_plugin failed");
    let lib = profile_dir.join(&name);
    assert!(lib.is_file(), "{} missing after build", lib.display());
    lib
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn package(dir: &Path, lib: &Path, version: &str) {
    let _ = std::fs::remove_dir_all(dir);
    let bin = dir.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    let manifest = std::fs::read_to_string(workspace().join("formats/stl/plugin.toml")).unwrap();
    let manifest = manifest.replacen("version = \"0.1.0\"", &format!("version = \"{version}\""), 1);
    assert!(manifest.contains(&format!("version = \"{version}\"")));
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    std::fs::copy(lib, bin.join(lib.file_name().unwrap())).unwrap();
}

fn import_ok(reg: &Registry) -> Result<usize, String> {
    let fixture = workspace().join("assets/fixtures/cube_ascii.stl");
    let out = reg.import(&fixture, OpOptions::default()).map_err(|e| e.to_string())?;
    if out.report.has_errors() {
        return Err(out.report.to_text());
    }
    Ok(out.scene.meshes[0].positions.len())
}

#[test]
fn native_package_lifecycle_without_restart() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_store_native_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let lib = built_library();
    let (v1, v2) = (tmp.0.join("src/v1"), tmp.0.join("src/v2"));
    package(&v1, &lib, "0.1.0");
    package(&v2, &lib, "0.2.0");
    let bundle = tmp.0.join("stl-0.1.0.rigplugin");
    let report = pack(&v1, &bundle).unwrap();
    assert_eq!(report.contents.platforms, [platform_dir()]);

    let root = tmp.0.join("plugins");
    let mut store = PluginStore::open(&root).unwrap();
    let mut reg = Registry::default();
    let preview = store.inspect(&bundle).unwrap();
    assert_eq!(preview.backend, Backend::Native);
    // The STL plugin imports and exports (ADR-0046).
    assert_eq!(preview.capabilities, ["read_files", "write_files"]);

    // Installed without approval: loaded, but reading files is denied.
    let out = store.install(&mut reg, &bundle, &[] as &[&str]).unwrap();
    assert_eq!(out.unapproved, ["read_files", "write_files"]);
    assert_eq!(reg.get(STL_ID).unwrap().backend(), "native");
    let e = import_ok(&reg).unwrap_err();
    assert!(e.contains("CAPABILITY_DENIED") || e.contains("permission") || e.contains("PERMISSION"), "{e}");

    // Approve: reloaded in place, import works.
    store.set_approval(&mut reg, STL_ID, "read_files", true).unwrap();
    assert_eq!(import_ok(&reg).unwrap(), 8);

    // Update while the DLL is loaded.
    let out = store.install(&mut reg, &v2, &[] as &[&str]).unwrap();
    assert_eq!(out.previous_version.as_deref(), Some("0.1.0"));
    assert_eq!(out.approved, ["read_files"]);
    assert_eq!(reg.get(STL_ID).unwrap().manifest.version, "0.2.0");
    assert_eq!(import_ok(&reg).unwrap(), 8);
    assert_eq!(store.versions(STL_ID), ["0.1.0"]);

    // Roll back to 0.1.0 and forward again.
    let ch = store.rollback(&mut reg, STL_ID).unwrap();
    assert_eq!(ch.version.as_deref(), Some("0.1.0"));
    assert_eq!(reg.get(STL_ID).unwrap().manifest.version, "0.1.0");
    assert_eq!(import_ok(&reg).unwrap(), 8);
    store.rollback(&mut reg, STL_ID).unwrap();
    assert_eq!(reg.get(STL_ID).unwrap().manifest.version, "0.2.0");

    // Disable: gone immediately; enable: back immediately.
    store.disable(&mut reg, STL_ID).unwrap();
    assert!(reg.get(STL_ID).is_none());
    let fixture = workspace().join("assets/fixtures/cube_ascii.stl");
    assert!(matches!(reg.import(&fixture, OpOptions::default()), Err(HostError::NoImporter(_))));
    store.enable(&mut reg, STL_ID).unwrap();
    assert_eq!(import_ok(&reg).unwrap(), 8);

    // A second process view of the same store.
    let mut other = Registry::default();
    let loaded = PluginStore::open(&root).unwrap().load_into(&mut other);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].1.as_ref().unwrap(), STL_ID);
    assert_eq!(import_ok(&other).unwrap(), 8);
    drop(other);

    // Uninstall removes the loaded library's directory.
    store.uninstall(&mut reg, STL_ID).unwrap();
    assert!(reg.get(STL_ID).is_none());
    assert!(!root.join(STL_ID).exists());
    assert_eq!(store.versions(STL_ID), ["0.1.0", "0.2.0"]);
}
