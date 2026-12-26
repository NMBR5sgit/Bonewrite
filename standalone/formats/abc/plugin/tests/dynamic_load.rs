//! The Alembic plugin works as a separately built native library loaded
//! from a spec A9.5 package directory, and imports and exports exactly
//! like the built-in (same scenes, reports and bytes).

use bw_plugin_host::{OpOptions, Registry, manifest::platform_dir};
use std::path::{Path, PathBuf};

/// Build the cdylib (cargo does not build a cdylib-only crate's library for
/// its own integration tests) into this test's target directory and profile.
fn built_library() -> PathBuf {
    let name = format!("{}fmt_abc_plugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf(); // target/<profile>
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", "fmt_abc_plugin", "--lib"]).arg("--target-dir").arg(target_dir).current_dir(env!("CARGO_MANIFEST_DIR"));
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("run cargo build");
    assert!(status.success(), "building fmt_abc_plugin failed");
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
    let tmp = Tmp(std::env::temp_dir().join(format!("bw_abc_dyn_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let pkg = tmp.0.join("plugins").join(fmt_abc::PLUGIN_ID);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(pkg.join("plugin.toml"), fmt_abc::MANIFEST).unwrap();
    let lib = built_library();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();

    let mut trust = bw_plugin_host::Trust::default();
    trust.approve(fmt_abc::PLUGIN_ID, "read_files");
    trust.approve(fmt_abc::PLUGIN_ID, "write_files");
    let mut dynamic = Registry::new(trust);
    let res = dynamic.load_dir(&tmp.0.join("plugins"));
    assert_eq!(res.len(), 1);
    assert!(res[0].1.is_ok(), "{:?}", res[0].1);

    let mut builtin = Registry::default();
    builtin.register_builtin(fmt_abc::ENTRY).unwrap();

    let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates/conformance/tests/samples/abc");
    for (name, options) in [("hierarchy_anim", "{}"), ("uv_normals_facesets", "{}"), ("deform_cache", r#"{"point_cache":"morphs"}"#)] {
        let p = samples.join(format!("{name}.abc"));
        let op = || OpOptions { options_json: Some(options.to_string()), ..OpOptions::default() };
        let a = dynamic.import(&p, op()).unwrap();
        let b = builtin.import(&p, op()).unwrap();
        assert_eq!(a.plugin_id, fmt_abc::PLUGIN_ID);
        assert_eq!(a.scene, b.scene, "{name}");
        assert_eq!(a.report, b.report, "{name}");

        // Exporting through the library gives the built-in's bytes and report.
        for options in ["{}", r#"{"clip":-1}"#, r#"{"fps":12}"#] {
            let (pa, pb) = (tmp.0.join(format!("{name}_dyn.abc")), tmp.0.join(format!("{name}_builtin.abc")));
            let op = || OpOptions { options_json: Some(options.to_string()), ..OpOptions::default() };
            let ea = dynamic.export(&a.scene, &pa, op()).unwrap_or_else(|e| panic!("{name} {options}: {e:?}"));
            let eb = builtin.export(&b.scene, &pb, op()).unwrap_or_else(|e| panic!("{name} {options}: {e:?}"));
            assert_eq!(ea.plugin_id, fmt_abc::PLUGIN_ID);
            assert_eq!(ea.report, eb.report, "{name} {options}");
            assert_eq!(std::fs::read(&pa).unwrap(), std::fs::read(&pb).unwrap(), "{name} {options}");
        }
    }
}
