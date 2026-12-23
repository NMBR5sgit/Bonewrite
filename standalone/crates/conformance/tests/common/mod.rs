#![allow(dead_code)]

use bw_conformance::{Check, ConformanceOptions, ConformanceReport, Status};
use bw_plugin_host::manifest::platform_dir;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The workspace root, without the Windows `\\?\` prefix (external tools
/// such as `cl` do not accept verbatim paths).
pub fn root() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("workspace root");
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map_or(p, PathBuf::from)
}

/// `target/<profile>` of this test binary.
fn profile_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().parent().unwrap().to_path_buf()
}

fn release() -> bool {
    profile_dir().file_name().is_some_and(|p| p == "release")
}

pub fn lib_file(stem: &str) -> String {
    format!("{}{stem}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX)
}

/// Build a workspace cdylib (cargo does not build a cdylib-only crate's
/// library for other crates' tests) into this test's target directory.
pub fn build_workspace_lib(package: &str, stem: &str) -> PathBuf {
    let profile = profile_dir();
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", package, "--lib"]).arg("--target-dir").arg(profile.parent().unwrap()).current_dir(root());
    if release() {
        cmd.arg("--release");
    }
    assert!(cmd.status().expect("run cargo build").success(), "building {package} failed");
    let lib = profile.join(lib_file(stem));
    assert!(lib.is_file(), "{} missing after build", lib.display());
    lib
}

/// Build a crate with its own workspace (third-party style) into a
/// dedicated target directory, so it never shares the workspace lock.
pub fn build_external(manifest: &Path, stem: &str) -> PathBuf {
    let target = profile_dir().parent().unwrap().join("conformance-ext");
    let mut cmd = Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "--lib", "--manifest-path"]).arg(manifest).arg("--target-dir").arg(&target).current_dir(root());
    if release() {
        cmd.arg("--release");
    }
    let out = cmd.output().expect("run cargo build");
    assert!(out.status.success(), "building {} failed:\n{}", manifest.display(), String::from_utf8_lossy(&out.stderr));
    let lib = target.join(if release() { "release" } else { "debug" }).join(lib_file(stem));
    assert!(lib.is_file(), "{} missing after build", lib.display());
    lib
}

/// A temp directory removed on drop.
pub struct Tmp(pub PathBuf);

impl Tmp {
    pub fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_conf_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A §9.5 package: `<dir>/<name>/plugin.toml` + `bin/<platform>/<lib>`.
pub fn package(dir: &Path, name: &str, manifest: &str, lib: Option<&Path>) -> PathBuf {
    let pkg = dir.join(name);
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("plugin.toml"), manifest).unwrap();
    if let Some(lib) = lib {
        let bin = pkg.join("bin").join(platform_dir());
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::copy(lib, bin.join(lib.file_name().unwrap())).unwrap();
    }
    pkg
}

/// Options honouring `BW_BLESS`, reading samples from `samples`.
pub fn options(samples: &Path) -> ConformanceOptions {
    ConformanceOptions { samples_dir: Some(samples.to_path_buf()), ..ConformanceOptions::from_env() }
}

pub fn status<'a>(r: &'a ConformanceReport, id: &str) -> &'a Status {
    &r.get(id).unwrap_or_else(|| panic!("no check '{id}' in\n{}", r.to_text())).status
}

pub fn assert_pass(r: &ConformanceReport, id: &str) {
    assert_eq!(*status(r, id), Status::Pass, "check '{id}' did not pass:\n{}", r.to_text());
}

pub fn assert_fail(r: &ConformanceReport, id: &str) {
    assert_eq!(*status(r, id), Status::Fail, "check '{id}' did not fail:\n{}", r.to_text());
}

pub fn assert_skip(r: &ConformanceReport, id: &str) {
    assert!(matches!(status(r, id), Status::Skip(_)), "check '{id}' was not skipped:\n{}", r.to_text());
}

pub fn ids(r: &ConformanceReport) -> Vec<&str> {
    r.checks.iter().map(|c: &Check| c.id.as_str()).collect()
}

/// The report must not mention machine-specific paths.
pub fn assert_portable(r: &ConformanceReport, paths: &[&Path]) {
    let text = r.to_text() + &r.to_json_string();
    for p in paths {
        let s = p.display().to_string();
        assert!(!text.contains(&s), "report mentions {s}:\n{text}");
    }
    let tmp = std::env::temp_dir().display().to_string();
    assert!(!text.contains(tmp.trim_end_matches(['\\', '/'])), "report mentions the temp dir:\n{text}");
}
