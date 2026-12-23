//! The STL plugin works as a separately built native library, loaded at
//! runtime from a spec §9.5 package directory. Its results must equal the
//! statically registered built-in's.

use bw_plugin_host::{OpOptions, Registry, manifest::platform_dir};
use std::path::{Path, PathBuf};

/// Build the cdylib (cargo does not build a cdylib-only crate's library for
/// its own integration tests) into this test's target directory and profile.
fn built_library() -> PathBuf {
    let name = format!(
        "{}fmt_stl_plugin{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf(); // target/<profile>
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "fmt_stl_plugin", "--lib"])
        .arg("--target-dir")
        .arg(target_dir)
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("run cargo build");
    assert!(status.success(), "building fmt_stl_plugin failed");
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

fn package(root: &Path) -> PathBuf {
    let pkg = root.join("plugins").join("bonewrite.stl");
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(pkg.join("plugin.toml"), fmt_stl::MANIFEST).unwrap();
    let lib = built_library();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();
    pkg
}

#[test]
fn dynamic_plugin_matches_builtin() {
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_stl_dyn_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    package(&tmp.0);

    let mut dynamic = Registry::default();
    let loaded = dynamic.load_dir(&tmp.0.join("plugins"));
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].1.as_ref().unwrap(), fmt_stl::PLUGIN_ID);
    let p = dynamic.get(fmt_stl::PLUGIN_ID).unwrap();
    // Package plugins are not auto-trusted.
    assert!(!p.granted.read_files);
    assert!(p.has_importer() && p.has_exporter());
    assert!(!p.granted.write_files);

    let mut trust = bw_plugin_host::Trust::default();
    trust.approve(fmt_stl::PLUGIN_ID, "read_files");
    trust.approve(fmt_stl::PLUGIN_ID, "write_files");
    let mut dynamic = Registry::new(trust);
    let res = dynamic.load_dir(&tmp.0.join("plugins"));
    assert!(res[0].1.is_ok(), "{:?}", res[0].1);

    let mut builtin = Registry::default();
    builtin.register_builtin(fmt_stl::ENTRY).unwrap();

    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/fixtures/cube_ascii.stl");
    let a = dynamic.import(&fixture, OpOptions::default()).unwrap();
    let b = builtin.import(&fixture, OpOptions::default()).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    assert_eq!(a.scene.meshes[0].positions.len(), 8);

    // Export matches too, binary and ASCII with a scale.
    for (name, json) in [
        ("bin.stl", ""),
        ("asc.stl", r#"{"format":"ascii","scale":1000}"#),
    ] {
        let (oa, ob) = (
            tmp.0.join(format!("dyn_{name}")),
            tmp.0.join(format!("builtin_{name}")),
        );
        let o = || OpOptions {
            options_json: (!json.is_empty()).then(|| json.to_string()),
            ..Default::default()
        };
        let ra = dynamic.export(&a.scene, &oa, o()).unwrap();
        let rb = builtin.export(&b.scene, &ob, o()).unwrap();
        assert_eq!(ra.report, rb.report);
        assert_eq!(
            std::fs::read(&oa).unwrap(),
            std::fs::read(&ob).unwrap(),
            "{name}"
        );
    }

    // Duplicate id from a second source is refused.
    assert!(matches!(
        dynamic.register_builtin(fmt_stl::ENTRY),
        Err(bw_plugin_host::HostError::Duplicate(_))
    ));
}
