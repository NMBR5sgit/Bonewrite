//! Batch export end to end (ADR-0069): real fixtures, several inputs to
//! several formats with export profiles, every output imported back; exit
//! codes, failure isolation, the overwrite rule and a golden projection of
//! the JSON run report.
//!
//! Regenerate the golden only on purpose:
//! `BW_UPDATE_GOLDEN=1 cargo test -p bw_cli --test batch`.

use bw_plugin_host::{Registry, Trust};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FIXTURES: [&str; 3] = ["chain_3bone.glb", "cylinder_2bone.glb", "quadruped_skeleton.glb"];

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_batch_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    /// A folder with copies of the three fixtures (and a non-model file).
    fn inputs(&self) -> PathBuf {
        let dir = self.0.join("in");
        std::fs::create_dir_all(&dir).unwrap();
        for f in FIXTURES {
            std::fs::copy(fixture(f), dir.join(f)).unwrap();
        }
        std::fs::write(dir.join("readme.txt"), "not a model").unwrap();
        dir
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run the binary with its own user-data folder (no presets, no plugins).
fn bw(t: &Tmp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).env("BONEWRITE_DATA_DIR", t.0.join("data")).output().expect("run bonewrite")
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn reg() -> Registry {
    let none: [PathBuf; 0] = [];
    bw_builtins::registry(Trust::default(), &none).0
}

fn bone_count(reg: &Registry, p: &Path) -> usize {
    let s = reg.import(p, Default::default()).unwrap_or_else(|e| panic!("import {}: {e}", p.display())).scene;
    s.skeletons.iter().map(|k| k.bones.len()).sum()
}

/// Every output, one line each; paths relative to the output folder with
/// `/`, so the golden is the same on every machine.
fn projection(report: &Value) -> String {
    let b = &report["batch"];
    let out_dir = PathBuf::from(b["output_dir"].as_str().unwrap());
    let mut lines = vec![format!("schema {} pattern {} summary {}", b["schema"].as_str().unwrap(), b["pattern"].as_str().unwrap(), b["summary"])];
    for i in b["inputs"].as_array().unwrap() {
        let file = i["path"].as_str().map(|p| Path::new(p).file_name().unwrap().to_string_lossy().into_owned()).unwrap_or_default();
        lines.push(format!("input {file} ok={} plugin={}", i["ok"], i["plugin"].as_str().unwrap_or("-")));
        for o in i["outputs"].as_array().unwrap() {
            let rel = o["path"].as_str().map_or("-".into(), |p| Path::new(p).strip_prefix(&out_dir).unwrap().to_string_lossy().replace('\\', "/"));
            let mut codes: Vec<&str> = o["profile_step"]["report"]["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(o["report"]["entries"].as_array().into_iter().flatten())
                .filter_map(|e| e["code"].as_str())
                .collect();
            codes.sort_unstable();
            codes.dedup();
            lines.push(format!(
                "  target {} .{} profile={} {} plugin={} counts={} {rel} codes=[{}]",
                o["target"],
                o["format"].as_str().unwrap(),
                o["profile"].as_str().unwrap(),
                o["status"].as_str().unwrap(),
                o["plugin"].as_str().unwrap_or("-"),
                o["counts"],
                codes.join(",")
            ));
        }
    }
    lines.join("\n") + "\n"
}

fn check_golden(got: &str, name: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name);
    if std::env::var_os("BW_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n");
    assert_eq!(got, want, "the batch report changed");
}

const TARGET_ARGS: [&str; 8] = ["--target", "glb", "--export-profile", "godot", "--target", "fbx", "--export-profile", "unity"];

#[test]
fn a_folder_goes_to_every_target_and_every_output_imports_back() {
    let t = Tmp::new("folder");
    let dir = t.inputs();
    let out = t.p("out");
    let mut args = vec!["--import", dir.to_str().unwrap()];
    args.extend(TARGET_ARGS);
    args.extend(["--target", "usda", "--out-dir", &out, "--name-pattern", "{profile}/{name}.{ext}", "--report", "json"]);
    let o = bw(&t, &args);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let report = json(&o);
    let b = &report["batch"];
    assert_eq!(b["summary"]["written"], 9);
    let names: Vec<&str> = b["inputs"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["chain_3bone", "cylinder_2bone", "quadruped_skeleton"], "sorted by path; readme.txt is not an input");
    let r = reg();
    for (i, f) in FIXTURES.iter().enumerate() {
        let want = bone_count(&r, &fixture(f));
        for o in b["inputs"][i]["outputs"].as_array().unwrap() {
            assert_eq!(o["status"], "written");
            assert!(o["report"]["entries"].is_array(), "the export's own fidelity report is kept");
            let p = PathBuf::from(o["path"].as_str().unwrap());
            assert!(bone_count(&r, &p) >= want.min(1), "{} imports back with its rig", p.display());
        }
        assert_eq!(b["inputs"][i]["outputs"][1]["profile_step"]["name"], "unity");
    }
    assert!(
        t.0.join("out/godot/chain_3bone.glb").is_file()
            && t.0.join("out/unity/quadruped_skeleton.fbx").is_file()
            && t.0.join("out/none/cylinder_2bone.usda").is_file()
    );
    check_golden(&projection(&report), "batch_three_fixtures.txt");
}

#[test]
fn failing_inputs_and_targets_do_not_stop_the_rest() {
    let t = Tmp::new("failing");
    let dir = t.inputs();
    std::fs::write(dir.join("broken.glb"), b"glTF but not really").unwrap();
    let out = t.p("out");
    let glob = dir.join("*.glb");
    let mut args = vec!["--import", glob.to_str().unwrap()];
    args.extend(TARGET_ARGS);
    args.extend(["--target", "xyz", "--out-dir", &out, "--report", "json"]);
    let o = bw(&t, &args);
    // broken.glb sorts first: its import failure decides the exit code.
    assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    let b = &json(&o)["batch"];
    assert_eq!(b["summary"]["inputs"], 4);
    assert_eq!(b["summary"]["inputs_failed"], 1);
    assert_eq!(b["inputs"][0]["outputs"][0]["status"], "skipped");
    for i in 1..4 {
        let st: Vec<&str> = b["inputs"][i]["outputs"].as_array().unwrap().iter().map(|o| o["status"].as_str().unwrap()).collect();
        assert_eq!(st, ["written", "written", "failed"]);
    }
    assert_eq!(b["summary"]["written"], 6);
    assert!(String::from_utf8_lossy(&o.stderr).contains("target 3 (.xyz)"));

    // Without the broken input, the failing target alone gives exit 4.
    let mut args = vec!["--import".to_string(), fixture(FIXTURES[0]).to_string_lossy().into_owned()];
    args.extend(["--target", "xyz", "--target", "glb", "--out-dir", &t.p("out2")].map(String::from));
    let o = bw(&t, &args.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(o.status.code(), Some(4));
    assert!(t.0.join("out2/chain_3bone_none.glb").is_file(), "the target after the failing one is written");
}

#[test]
fn outputs_are_never_replaced_without_overwrite() {
    let t = Tmp::new("overwrite");
    let out = t.p("out");
    let src = fixture(FIXTURES[1]);
    let base = ["--import", src.to_str().unwrap(), "--target", "glb", "--profile", "web", "--out-dir", &out, "--report", "json"];
    assert_eq!(bw(&t, &base).status.code(), Some(0));
    let file = t.0.join("out/cylinder_2bone_web.glb");
    std::fs::write(&file, b"keep me").unwrap();
    let o = bw(&t, &base);
    assert_eq!(o.status.code(), Some(4));
    let b = &json(&o)["batch"];
    assert_eq!(b["inputs"][0]["outputs"][0]["status"], "exists");
    assert!(String::from_utf8_lossy(&o.stderr).contains("--overwrite"));
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    let mut again = base.to_vec();
    again.push("--overwrite");
    assert_eq!(bw(&t, &again).status.code(), Some(0));
    assert_ne!(std::fs::read(&file).unwrap(), b"keep me");
}

#[test]
fn per_input_steps_run_on_each_input_and_text_mode_summarises() {
    let t = Tmp::new("steps");
    let (a, b) = (fixture(FIXTURES[0]), fixture(FIXTURES[2]));
    let out = t.p("out");
    let args = ["--import", a.to_str().unwrap(), "--import", b.to_str().unwrap(), "--place-on-grid", "--target", "bonewrite", "--out-dir", &out];
    let o = bw(&t, &args);
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("input 1/2:") && text.contains("input 2/2:"), "{text}");
    assert!(text.contains("batch: 2 input(s) (0 failed), 1 target(s): 2 written, 0 not written"), "{text}");
    let mut with_json = args.to_vec();
    with_json.extend(["--overwrite", "--report", "json"]);
    let rep = json(&bw(&t, &with_json));
    for i in 0..2 {
        assert_eq!(rep["batch"]["inputs"][i]["steps"]["place_on_grid"]["ok"], true, "{}", rep["batch"]["inputs"][i]["steps"]);
    }
    // The projects were written from the placed scenes, not the originals.
    let (scene, _) = bw_project::load(&t.0.join("out/chain_3bone_none.bonewrite")).unwrap();
    assert!(!scene.skeletons.is_empty());
}

#[test]
fn usage_errors_in_batch_mode() {
    let t = Tmp::new("usage");
    let a = fixture(FIXTURES[0]);
    let a = a.to_str().unwrap();
    for (args, want) in [
        (vec!["--import", a, "--target", "glb"], "--out-dir"),
        (vec!["--import", a, "--target", "glb", "--export-profile", "nope", "--out-dir", "o"], "export profile for --target glb"),
        (vec!["--import", a, "--targets", "nothing", "--out-dir", "o"], "no export target preset 'nothing'"),
    ] {
        let o = bw(&t, &args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains(want), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }
}
