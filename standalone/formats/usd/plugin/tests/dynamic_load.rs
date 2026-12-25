//! The USD plugin works as a separately built native library loaded from a
//! spec A9.5 package directory, and behaves exactly like the built-in.

use bw_plugin_host::{OpOptions, Registry, manifest::platform_dir};
use std::path::{Path, PathBuf};

/// Build the cdylib (cargo does not build a cdylib-only crate's library for
/// its own integration tests) into this test's target directory and profile.
fn built_library() -> PathBuf {
    let name = format!("{}fmt_usd_plugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf(); // target/<profile>
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "fmt_usd_plugin", "--lib"]).arg("--target-dir").arg(target_dir).current_dir(env!("CARGO_MANIFEST_DIR"));
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("run cargo build");
    assert!(status.success(), "building fmt_usd_plugin failed");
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

#[test]
fn dynamic_plugin_matches_builtin() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_usd_dyn_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let pkg = tmp.0.join("plugins").join(fmt_usd::PLUGIN_ID);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(pkg.join("plugin.toml"), fmt_usd::MANIFEST).unwrap();
    let lib = built_library();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();

    let mut trust = bw_plugin_host::Trust::default();
    trust.approve(fmt_usd::PLUGIN_ID, "read_files");
    trust.approve(fmt_usd::PLUGIN_ID, "write_files");
    let mut dynamic = Registry::new(trust);
    let res = dynamic.load_dir(&tmp.0.join("plugins"));
    assert_eq!(res.len(), 1);
    assert!(res[0].1.is_ok(), "{:?}", res[0].1);
    dynamic.register_builtin(fmt_gltf::ENTRY).unwrap();

    let mut builtin = Registry::default();
    builtin.register_builtin(fmt_usd::ENTRY).unwrap();
    builtin.register_builtin(fmt_gltf::ENTRY).unwrap();

    // glTF fixture → USDZ through each, byte-identical; then USDZ → IR equal.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/fixtures/skinned_blend6.glb");
    let src = builtin.import(&fixture, OpOptions::default()).unwrap();
    // Same file name in two directories: the package's layer entry is named
    // after the file stem.
    let (da, db) = (tmp.0.join("dyn"), tmp.0.join("builtin"));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    let (oa, ob) = (da.join("out.usdz"), db.join("out.usdz"));
    dynamic.export(&src.scene, &oa, OpOptions::default()).unwrap();
    builtin.export(&src.scene, &ob, OpOptions::default()).unwrap();
    assert!(std::fs::read(&oa).unwrap() == std::fs::read(&ob).unwrap(), "dynamic and built-in exports differ");

    let a = dynamic.import(&oa, OpOptions::default()).unwrap();
    let b = builtin.import(&oa, OpOptions::default()).unwrap();
    assert_eq!(a.plugin_id, fmt_usd::PLUGIN_ID);
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
}
