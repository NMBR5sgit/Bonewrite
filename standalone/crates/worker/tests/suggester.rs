//! ABI v4 suggesters end to end (ADR-0066 slice 2): the echo suggester
//! runs only in `bonewrite-worker`, gives the in-process result there, and
//! a crashing, panicking or hanging suggester fails only its own call (the
//! editor process carries on and the next call gets a new worker).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bw_core::FidelityReport;
use bw_ir::{IrMesh, IrScene};
use bw_plugin_abi::{RIG_ERR_INTERNAL, RIG_ERR_PERMISSION};
use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::{HostError, OpOptions, Registry, Trust};
use bw_worker::{WorkerLoader, WorkerPolicy};

const ECHO: &str = "bonewrite.example.echo-suggester";
const WORKER: &str = env!("CARGO_BIN_EXE_bonewrite-worker");

/// A recorded suggestion (golden input; no model runs anywhere).
const RECORDED: &str = r#"{
  "schema": "bonewrite.suggestion/1",
  "mesh": 1,
  "space": "world",
  "joints": [
    { "name": "root", "position": [0.0, 0.0, 0.0], "parent": null, "confidence": 0.9 },
    { "name": "tip", "position": [0.0, 1.0, 0.0], "parent": 0 }
  ],
  "provenance": { "tool": "recorded-fixture" }
}"#;

fn echo_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/echo-suggester")
}

/// Build the echo cdylib into this test's target directory.
fn echo_lib() -> &'static PathBuf {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        let name = format!("{}bw_example_echo_suggester{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
        let exe = std::env::current_exe().unwrap();
        let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
        let mut cmd = std::process::Command::new(env!("CARGO"));
        cmd.args(["build", "--quiet", "-p", "bw_example_echo_suggester", "--lib"])
            .arg("--target-dir")
            .arg(profile_dir.parent().unwrap())
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if profile_dir.file_name().is_some_and(|p| p == "release") {
            cmd.arg("--release");
        }
        assert!(cmd.status().expect("run cargo build").success(), "building the echo suggester failed");
        let path = profile_dir.join(&name);
        assert!(path.is_file(), "{} missing after build", path.display());
        path
    })
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(name: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_suggest_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn echo_pkg(root: &Path) -> PathBuf {
    let pkg = root.join("plugins").join(ECHO);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(echo_dir().join("plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(echo_lib(), bin.join(echo_lib().file_name().unwrap())).unwrap();
    pkg
}

fn trust(read: bool) -> Trust {
    let mut t = Trust::default();
    if read {
        t.approve(ECHO, "read_files");
    }
    t
}

fn isolated(t: Trust, pkg: &Path, policy: WorkerPolicy) -> Registry {
    let mut r = Registry::new(t);
    r.add_loader(Box::new(WorkerLoader::new(WORKER).with_policy(policy)));
    let p = r.load_package(pkg).unwrap();
    assert_eq!(p.backend(), "worker");
    assert!(p.has_suggester() && !p.has_importer() && !p.has_exporter());
    r
}

fn quick() -> WorkerPolicy {
    WorkerPolicy { op_timeout: Duration::from_secs(60), cancel_grace: Duration::from_secs(2), ..Default::default() }
}

/// Mesh ids differ from handles: handle 0 is id 4, handle 1 is id 9.
fn scene() -> IrScene {
    let tri = vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let mut s = IrScene::default();
    s.meshes.push(IrMesh { id: 4, name: "a".into(), positions: tri.clone(), indices: vec![0, 1, 2], ..Default::default() });
    s.meshes.push(IrMesh { id: 9, name: "b".into(), positions: tri, indices: vec![0, 1, 2], ..Default::default() });
    s
}

fn file(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

fn op(f: &Path) -> OpOptions {
    OpOptions { plugin_id: Some(ECHO.into()), options_json: Some(serde_json::json!({ "file": f }).to_string()), ..Default::default() }
}

fn plugin_err(e: HostError) -> (i32, FidelityReport) {
    match e {
        HostError::Plugin { code, report, .. } => (code, report),
        other => panic!("expected a plugin failure, got {other:?}"),
    }
}

fn message<'a>(r: &'a FidelityReport, code: &str) -> &'a str {
    &r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("no {code} in {:#?}", r.entries)).message
}

fn mesh_of(json: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(json).unwrap()["mesh"].clone()
}

#[test]
fn the_editor_never_loads_a_suggester_in_process() {
    let t = tmp("refuse");
    let pkg = echo_pkg(&t.0);
    let e = Registry::new(trust(true)).load_package(&pkg).err().unwrap().to_string();
    assert!(e.contains("suggesters run only in bonewrite-worker"), "{e}");
    // The worker turned off is the same as no worker.
    let mut r = Registry::new(trust(true));
    r.add_loader(Box::new(WorkerLoader::new(WORKER).with_policy(WorkerPolicy { enabled: false, ..Default::default() })));
    assert!(r.load_package(&pkg).is_err());
}

#[test]
fn worker_result_matches_in_process_and_maps_the_mesh() {
    let t = tmp("match");
    let pkg = echo_pkg(&t.0);
    let f = file(&t.0, "rec.json", RECORDED);
    let worker = isolated(trust(true), &pkg, quick());
    let w = worker.suggest(&scene(), 9, op(&f)).unwrap();
    // Handle 1 -> IR mesh 9; nothing else changes.
    assert_eq!(mesh_of(&w.json), serde_json::json!(9));
    let mut want: serde_json::Value = serde_json::from_str(RECORDED).unwrap();
    want["mesh"] = serde_json::json!(9);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&w.json).unwrap(), want);
    assert_eq!(w.plugin_id, ECHO);

    let mut in_proc = Registry::new(trust(true));
    in_proc.allow_in_process_suggesters();
    assert_eq!(in_proc.load_package(&pkg).unwrap().backend(), "native");
    let n = in_proc.suggest(&scene(), 9, op(&f)).unwrap();
    assert_eq!(n.json, w.json);
    assert_eq!(n.report.entries, w.report.entries);
    // `run_suggester` returns the plugin's text unchanged.
    assert_eq!(in_proc.run_suggester(&scene(), 1, op(&f)).unwrap().json, RECORDED);
}

#[test]
fn the_capability_and_file_roots_apply_in_the_worker() {
    let t = tmp("caps");
    let pkg = echo_pkg(&t.0);
    let f = file(&t.0, "rec.json", RECORDED);
    let worker = isolated(trust(false), &pkg, quick());
    let (code, r) = plugin_err(worker.suggest(&scene(), 9, op(&f)).unwrap_err());
    assert_eq!(code, RIG_ERR_PERMISSION);
    assert!(message(&r, "CAPABILITY_DENIED").contains("read_files"), "{r:#?}");
    // Options are checked before the worker runs anything.
    let bad = OpOptions { plugin_id: Some(ECHO.into()), options_json: Some("{\"model\":\"x\"}".into()), ..Default::default() };
    assert!(matches!(worker.suggest(&scene(), 9, bad), Err(HostError::Options(_))));
}

#[test]
fn a_crashing_suggester_fails_only_its_call() {
    let t = tmp("crash");
    let pkg = echo_pkg(&t.0);
    let worker = isolated(trust(true), &pkg, quick());
    let (code, r) = plugin_err(worker.suggest(&scene(), 4, op(&file(&t.0, "c.json", "!CRASH\n"))).unwrap_err());
    assert_eq!(code, RIG_ERR_INTERNAL);
    let crashed = message(&r, "WORKER_CRASHED");
    assert!(crashed.contains(ECHO) && crashed.contains("suggest") && crashed.contains("editor is unaffected"), "{crashed}");
    assert!(message(&r, "WORKER_STDERR").contains("aborting on request"));
    assert_eq!(r.operation, "suggest");
    // This process is still here and the next call starts a new worker.
    let ok = worker.suggest(&scene(), 4, op(&file(&t.0, "ok.json", RECORDED))).expect("the next suggest works");
    assert_eq!(mesh_of(&ok.json), serde_json::json!(9));
}

#[test]
fn a_panicking_suggester_is_a_plugin_error_and_the_worker_lives_on() {
    let t = tmp("panic");
    let pkg = echo_pkg(&t.0);
    let worker = isolated(trust(true), &pkg, quick());
    let (code, _) = plugin_err(worker.suggest(&scene(), 4, op(&file(&t.0, "p.json", "!PANIC\n"))).unwrap_err());
    assert_eq!(code, RIG_ERR_INTERNAL);
    let (code, r) = plugin_err(worker.suggest(&scene(), 4, op(&file(&t.0, "f.json", "!FAIL\n"))).unwrap_err());
    assert_eq!(code, bw_plugin_abi::RIG_ERR_FORMAT);
    assert!(message(&r, "PLUGIN_LOG").contains("failure requested"), "{r:#?}");
    assert!(!r.entries.iter().any(|e| e.code.starts_with("WORKER_")), "no worker incident: {r:#?}");
    worker.suggest(&scene(), 4, op(&file(&t.0, "ok.json", RECORDED))).unwrap();
}

#[test]
fn a_hanging_suggester_times_out() {
    let t = tmp("hang");
    let pkg = echo_pkg(&t.0);
    let worker = isolated(trust(true), &pkg, WorkerPolicy { op_timeout: Duration::from_secs(2), ..quick() });
    let t0 = Instant::now();
    let (_, r) = plugin_err(worker.suggest(&scene(), 4, op(&file(&t.0, "h.json", "!HANG\n"))).unwrap_err());
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(message(&r, "WORKER_TIMEOUT").contains("within 2 s"));
    worker.suggest(&scene(), 4, op(&file(&t.0, "ok.json", RECORDED))).expect("works after the timeout");
}
