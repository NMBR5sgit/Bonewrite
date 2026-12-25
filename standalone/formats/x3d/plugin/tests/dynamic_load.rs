//! The X3D plugin works as a separately built native library loaded from a
//! spec A9.5 package directory, and imports exactly like the built-in.

use bw_plugin_host::{OpOptions, Registry, manifest::platform_dir};
use std::path::{Path, PathBuf};

/// Build the cdylib (cargo does not build a cdylib-only crate's library for
/// its own integration tests) into this test's target directory and profile.
fn built_library() -> PathBuf {
    let name = format!("{}fmt_x3d_plugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf(); // target/<profile>
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "fmt_x3d_plugin", "--lib"]).arg("--target-dir").arg(target_dir).current_dir(env!("CARGO_MANIFEST_DIR"));
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("run cargo build");
    assert!(status.success(), "building fmt_x3d_plugin failed");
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
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_x3d_dyn_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let pkg = tmp.0.join("plugins").join(fmt_x3d::PLUGIN_ID);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(pkg.join("plugin.toml"), fmt_x3d::MANIFEST).unwrap();
    let lib = built_library();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();

    let mut trust = bw_plugin_host::Trust::default();
    trust.approve(fmt_x3d::PLUGIN_ID, "read_files");
    let mut dynamic = Registry::new(trust);
    let res = dynamic.load_dir(&tmp.0.join("plugins"));
    assert_eq!(res.len(), 1);
    assert!(res[0].1.is_ok(), "{:?}", res[0].1);

    let mut builtin = Registry::default();
    builtin.register_builtin(fmt_x3d::ENTRY).unwrap();

    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates/conformance/tests/samples/x3d");
    for f in ["hanim_figure.x3d", "textured_instances.x3d", "primitives.wrl"] {
        let fixture = samples.join(f);
        let a = dynamic.import(&fixture, OpOptions::default()).unwrap();
        let b = builtin.import(&fixture, OpOptions::default()).unwrap();
        assert_eq!(a.plugin_id, fmt_x3d::PLUGIN_ID);
        assert_eq!(a.scene, b.scene, "{f}");
        assert_eq!(a.report, b.report, "{f}");
    }
}
