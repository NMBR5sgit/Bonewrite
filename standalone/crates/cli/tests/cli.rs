//! End-to-end tests of the real `bonewrite` binary.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures")
}

fn bw(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

macro_rules! args {
    ($($a:expr),* $(,)?) => { &[$(std::ffi::OsStr::new(&$a)),*] };
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn help_and_version() {
    let o = bw(args!["--help"]);
    assert_eq!(code(&o), 0);
    assert!(text(&o.stdout).contains("USAGE"));
    let o = bw(args!["--version"]);
    assert_eq!(code(&o), 0);
    assert_eq!(text(&o.stdout).trim(), format!("bonewrite {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn list_plugins_as_json() {
    let o = bw(args!["--list-plugins", "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let ids: Vec<&str> = v["plugins"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"bonewrite.gltf") && ids.contains(&"bonewrite.fbx"), "{ids:?}");
}

#[test]
fn gltf_to_fbx_and_back() {
    let t = Tmp::new("fbx");
    let src = fixtures().join("skinned_blend6.glb").to_string_lossy().into_owned();
    let fbx = t.p("out.fbx");
    let o = bw(args!["--headless", "--import", src, "--export", fbx, "--report-file", t.p("r.json")]);
    assert_eq!(code(&o), 0, "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let r: Value = serde_json::from_str(&std::fs::read_to_string(t.p("r.json")).unwrap()).unwrap();
    assert_eq!(r["exports"][0]["plugin"], "bonewrite.fbx");
    assert!(std::fs::read(&fbx).unwrap().starts_with(b"Kaydara FBX Binary  \x00"));

    // FBX in, FBX and glTF out.
    let (fbx2, glb) = (t.p("again.fbx"), t.p("back.glb"));
    let o = bw(args!["--import", fbx, "--export", fbx2, "--export", glb, "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["plugin"], "bonewrite.fbx");
    assert_eq!(v["exports"][0]["plugin"], "bonewrite.fbx");
    assert_eq!(v["exports"][1]["plugin"], "bonewrite.gltf");
    assert!(std::fs::read(&fbx2).unwrap().starts_with(b"Kaydara FBX Binary  \x00"));
    assert!(std::fs::read(&glb).unwrap().starts_with(b"glTF"));
}

#[test]
fn obj_and_stl_to_glb() {
    let t = Tmp::new("geom");
    for (file, plugin, warn) in [("quad_ngon.obj", "bonewrite.obj", "OBJ_UNITS_ASSUMED"), ("cube_ascii.stl", "bonewrite.stl", "STL_UNITS_ASSUMED")] {
        let src = fixtures().join(file).to_string_lossy().into_owned();
        let glb = t.p(&format!("{file}.glb"));
        let rf = t.p(&format!("{file}.json"));
        let o = bw(args!["--headless", "--import", src, "--export", glb, "--report-file", rf]);
        assert_eq!(code(&o), 0, "{file}\nstdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
        let r: Value = serde_json::from_str(&std::fs::read_to_string(&rf).unwrap()).unwrap();
        assert_eq!(r["import"]["plugin"], plugin, "{file}");
        assert_eq!(r["exports"][0]["plugin"], "bonewrite.gltf", "{file}");
        let entries = r["import"]["report"]["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["code"] == warn), "{file}: {r}");
        assert!(std::fs::read(&glb).unwrap().starts_with(b"glTF"), "{file}");
    }
    // Geometry formats are export targets too (mesh only, loss reported).
    let src = fixtures().join("cube_ascii.stl").to_string_lossy().into_owned();
    for ext in ["obj", "stl", "ply"] {
        let out = t.p(&format!("x.{ext}"));
        let o = bw(args!["--import", src.clone(), "--export", out.clone()]);
        assert_eq!(code(&o), 0, "{ext}: {}", text(&o.stderr));
        assert!(std::path::Path::new(&out).is_file(), "{ext}");
    }
}

#[test]
fn import_export_and_project_round_trip() {
    let t = Tmp::new("rt");
    let src = fixtures().join("skinned_blend6.glb").to_string_lossy().into_owned();
    let (glb, gltf, proj) = (t.p("out.glb"), t.p("out.gltf"), t.p("scene.bonewrite"));
    let o = bw(args!["--headless", "--import", src, "--export", glb, "--export", gltf, "--export", proj, "--report-file", t.p("r.json")]);
    assert_eq!(code(&o), 0, "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let out = text(&o.stdout);
    assert!(out.contains("import report") && out.contains("export report"), "{out}");
    for f in [&glb, &gltf, &proj] {
        assert!(std::fs::metadata(f).unwrap().len() > 0, "{f}");
    }
    let r: Value = serde_json::from_str(&std::fs::read_to_string(t.p("r.json")).unwrap()).unwrap();
    assert_eq!(r["exit_code"], 0);
    assert_eq!(r["import"]["plugin"], "bonewrite.gltf");
    assert_eq!(r["exports"].as_array().unwrap().len(), 3);
    assert_eq!(r["exports"][2]["plugin"], "bonewrite.project");

    // Project → GLB equals the direct GLB export, byte for byte.
    let again = t.p("again.glb");
    let o = bw(args!["--import", proj, "--export", again]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert_eq!(std::fs::read(&glb).unwrap(), std::fs::read(&again).unwrap());
}

#[test]
fn malformed_input_fails_with_report() {
    let src = fixtures().join("malformed").join("truncated.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--report", "json"]);
    assert_eq!(code(&o), 3);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["import"]["ok"], false);
    let entries = v["import"]["report"]["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["category"] == "Error" || e["category"] == "error"), "{v}");
    assert!(text(&o.stderr).contains("failed"));
}

#[test]
fn missing_input_and_unknown_export_format() {
    let t = Tmp::new("bad");
    let o = bw(args!["--import", t.p("nope.glb")]);
    assert_eq!(code(&o), 3);

    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--export", t.p("x.unknownfmt"), "--export", t.p("ok.glb")]);
    assert_eq!(code(&o), 4, "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("x.unknownfmt"));
    assert!(Path::new(&t.p("ok.glb")).is_file(), "later exports still run");
}

#[test]
fn usage_error_exit_code() {
    let o = bw(args!["--import", "a.glb", "--auto-weight", "heat-diffusion"]);
    assert_eq!(code(&o), 2);
    assert!(text(&o.stderr).contains("unknown argument"));
}

#[test]
fn plugin_load_failures_are_reported_but_work_continues() {
    let t = Tmp::new("pdir");
    let broken = t.0.join("plugins").join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("plugin.toml"), "not = [valid").unwrap();
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--export", t.p("o.glb"), "--plugin-dir", t.p("plugins"), "--plugin-dir", t.p("missing")]);
    assert_eq!(code(&o), 5, "{}", text(&o.stderr));
    let err = text(&o.stderr);
    assert!(err.contains("broken") && err.contains("missing"), "{err}");
    assert!(Path::new(&t.p("o.glb")).is_file());
}

#[test]
fn bad_options_are_rejected_by_the_schema() {
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--import-options", r#"{"scene":-1}"#]);
    assert_eq!(code(&o), 3);
    assert!(text(&o.stderr).contains("scene"), "{}", text(&o.stderr));
}

#[test]
fn unwritable_report_file() {
    let t = Tmp::new("rf");
    let src = fixtures().join("chain_3bone.glb").to_string_lossy().into_owned();
    let o = bw(args!["--import", src, "--report-file", t.p("no/such/dir/r.json")]);
    assert_eq!(code(&o), 6);
}
