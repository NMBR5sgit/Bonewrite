//! Crash isolation end to end (spec §9.9, ADR-0029): real native packages
//! run through `bonewrite-worker` must give the in-process results, and a
//! misbehaving plugin must fail only its own operation.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bw_core::{FidelityReport, ReportEntry};
use bw_ir::IrScene;
use bw_plugin_abi::{RIG_ERR_INTERNAL, RIG_ERR_UNSUPPORTED};
use bw_plugin_host::manifest::platform_dir;
use bw_plugin_host::{Adapter, Failure, Granted, HostError, ImportCall, OpContext, OpOptions, PluginManifest, ProgressCallback, Registry, Trust};
use bw_worker::{WorkerAdapter, WorkerLoader, WorkerPolicy};

const CRASHY: &str = "bonewrite.test.crashy";
const WORKER: &str = env!("CARGO_BIN_EXE_bonewrite-worker");
const ONE_TRI: &str = "0 0 0 1 0 0 0 1 0\n";

// ------------------------------------------------------------------ setup

/// Build a cdylib-only crate into this test's target directory (cargo does
/// not build it for another crate's integration tests).
fn build(package: &str, lib: &str) -> PathBuf {
    let name = format!("{}{lib}{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().unwrap().parent().unwrap().to_path_buf();
    let target_dir = profile_dir.parent().unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO"));
    cmd.args(["build", "--quiet", "-p", package, "--lib"]).arg("--target-dir").arg(target_dir).current_dir(env!("CARGO_MANIFEST_DIR"));
    if profile_dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    assert!(cmd.status().expect("run cargo build").success(), "building {package} failed");
    let path = profile_dir.join(&name);
    assert!(path.is_file(), "{} missing after build", path.display());
    path
}

fn libs() -> &'static (PathBuf, PathBuf) {
    static LIBS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    LIBS.get_or_init(|| (build("bw_worker_testplugin", "bw_worker_testplugin"), build("fmt_stl_plugin", "fmt_stl_plugin")))
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(name: &str) -> Tmp {
    let p = std::env::temp_dir().join(format!("bw_worker_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn package(root: &Path, id: &str, manifest: &str, lib: &Path) -> PathBuf {
    let pkg = root.join("plugins").join(id);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(pkg.join("plugin.toml"), manifest).unwrap();
    std::fs::copy(lib, bin.join(lib.file_name().unwrap())).unwrap();
    pkg
}

fn crashy_manifest() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("testplugin/plugin.toml")).unwrap()
}

fn crashy_pkg(root: &Path) -> PathBuf {
    package(root, CRASHY, &crashy_manifest(), &libs().0)
}

fn trust(caps: &[&str]) -> Trust {
    let mut t = Trust::default();
    for c in caps {
        t.approve(CRASHY, c);
        t.approve(fmt_stl::PLUGIN_ID, c);
    }
    t
}

fn in_process(t: Trust, pkg: &Path) -> Registry {
    let mut r = Registry::new(t);
    r.load_package(pkg).unwrap();
    r
}

fn isolated(t: Trust, pkg: &Path, policy: WorkerPolicy) -> Registry {
    let mut r = Registry::new(t);
    r.add_loader(Box::new(WorkerLoader::new(WORKER).with_policy(policy)));
    let p = r.load_package(pkg).unwrap();
    assert_eq!(p.backend(), "worker");
    r
}

fn file(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

fn with_id() -> OpOptions {
    OpOptions { plugin_id: Some(CRASHY.into()), ..Default::default() }
}

type Seen = Arc<Mutex<Vec<(f32, String)>>>;

fn recorder() -> (Seen, ProgressCallback) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    (seen, Box::new(move |f, m| s.lock().unwrap().push((f, m.to_string()))))
}

fn plugin_err(e: HostError) -> (i32, FidelityReport) {
    match e {
        HostError::Plugin { code, report, .. } => (code, report),
        other => panic!("expected a plugin failure, got {other:?}"),
    }
}

fn entry<'a>(r: &'a FidelityReport, code: &str) -> &'a ReportEntry {
    r.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("no {code} in {:#?}", r.entries))
}

fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}

fn quick_policy() -> WorkerPolicy {
    WorkerPolicy { op_timeout: Duration::from_secs(60), cancel_grace: Duration::from_secs(2), ..Default::default() }
}

/// After a failure the same registry must work again (a new worker).
fn assert_recovers(reg: &Registry, dir: &Path) {
    let ok = file(dir, "after.tri", &format!("TRI\n{ONE_TRI}"));
    let o = reg.import(&ok, with_id()).expect("the next import works with a restarted worker");
    assert_eq!(o.scene.meshes[0].positions.len(), 3);
}

// ------------------------------------------------------------------ parity

#[test]
fn import_and_export_match_in_process() {
    let t = tmp("parity");
    let pkg = crashy_pkg(&t.0);
    let all = trust(&["read_files", "write_files"]);
    let native = in_process(all.clone(), &pkg);
    let worker = isolated(all, &pkg, WorkerPolicy::default());
    assert_eq!(native.get(CRASHY).unwrap().backend(), "native");
    let (wp, np) = (worker.get(CRASHY).unwrap(), native.get(CRASHY).unwrap());
    assert_eq!((wp.has_importer(), wp.has_exporter()), (true, true));
    assert_eq!(wp.import_schema(), np.import_schema());
    assert_eq!(wp.export_schema(), np.export_schema());
    assert_eq!(wp.granted, np.granted);

    let src = file(&t.0, "a.tri", &format!("TRI\n!LOG\n{ONE_TRI}1 1 1 2 1 1 1 2 1\n"));
    let opts = || Some(r#"{"scale":2}"#.to_string());
    let (seen_n, cb_n) = recorder();
    let (seen_w, cb_w) = recorder();
    // Selection goes through can_read / probe in the worker too.
    assert_eq!(worker.select_importer(&src).unwrap().id(), CRASHY);
    let a = native.import(&src, OpOptions { options_json: opts(), progress: Some(cb_n), ..Default::default() }).unwrap();
    let b = worker.import(&src, OpOptions { options_json: opts(), progress: Some(cb_w), ..Default::default() }).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    assert_eq!(a.logs, b.logs);
    assert_eq!(a.plugin_id, b.plugin_id);
    assert_eq!(a.scene.meshes[0].positions[1], [2.0, 0.0, 0.0], "scale option applied");
    assert_eq!(b.scene.source_metadata.adapter_id.as_deref(), Some(CRASHY));
    // Progress and logs streamed from the worker.
    assert_eq!(*seen_w.lock().unwrap(), *seen_n.lock().unwrap());
    assert_eq!(*seen_w.lock().unwrap(), vec![(0.5, "half".to_string()), (1.0, "read".to_string())]);
    assert!(b.logs.iter().any(|(_, m)| m == "tri: warning from the plugin"));
    assert!(b.logs.iter().any(|(_, m)| m == "tri: info from the plugin"));
    assert!(has(&b.report, "PLUGIN_LOG"));

    std::fs::create_dir_all(t.0.join("n")).unwrap();
    std::fs::create_dir_all(t.0.join("w")).unwrap();
    let (seen_x, cb_x) = recorder();
    let xa = native.export(&a.scene, &t.0.join("n/out.tri"), OpOptions::default()).unwrap();
    let xb = worker.export(&b.scene, &t.0.join("w/out.tri"), OpOptions { progress: Some(cb_x), ..Default::default() }).unwrap();
    assert_eq!(xa.report, xb.report);
    assert_eq!(xa.logs, xb.logs);
    assert!(has(&xb.report, "TRI_VALIDATED"));
    assert_eq!(std::fs::read(t.0.join("n/out.tri")).unwrap(), std::fs::read(t.0.join("w/out.tri")).unwrap());
    assert_eq!(*seen_x.lock().unwrap(), vec![(0.5, "encoded".to_string()), (1.0, "written".to_string())]);
}

#[test]
fn the_real_stl_package_matches_in_process() {
    let t = tmp("stl");
    let pkg = package(&t.0, fmt_stl::PLUGIN_ID, fmt_stl::MANIFEST, &libs().1);
    let native = in_process(trust(&["read_files", "write_files"]), &pkg);
    let worker = isolated(trust(&["read_files", "write_files"]), &pkg, WorkerPolicy::default());
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/cube_ascii.stl");
    assert_eq!(worker.select_importer(&fixture).unwrap().id(), fmt_stl::PLUGIN_ID);
    let a = native.import(&fixture, OpOptions::default()).unwrap();
    let b = worker.import(&fixture, OpOptions::default()).unwrap();
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    assert_eq!(a.logs, b.logs);
    assert_eq!(b.scene.meshes[0].positions.len(), 8);
    let wp = worker.get(fmt_stl::PLUGIN_ID).unwrap();
    assert!(wp.has_importer() && wp.has_exporter());
    // Export through the worker writes the same bytes and report.
    std::fs::create_dir_all(t.0.join("n")).unwrap();
    std::fs::create_dir_all(t.0.join("w")).unwrap();
    let xa = native.export(&a.scene, &t.0.join("n/out.stl"), OpOptions::default()).unwrap();
    let xb = worker.export(&b.scene, &t.0.join("w/out.stl"), OpOptions::default()).unwrap();
    assert_eq!(xa.report, xb.report);
    assert_eq!(std::fs::read(t.0.join("n/out.stl")).unwrap(), std::fs::read(t.0.join("w/out.stl")).unwrap());
}

#[test]
fn plugin_failures_keep_their_report() {
    let t = tmp("fail");
    let pkg = crashy_pkg(&t.0);
    let native = in_process(trust(&["read_files"]), &pkg);
    let worker = isolated(trust(&["read_files"]), &pkg, WorkerPolicy::default());
    for body in ["TRI\n!FAIL\n", "TRI\n!PANIC\n", "TRI\n1 2\n"] {
        let f = file(&t.0, "f.tri", body);
        let (ca, ra) = plugin_err(native.import(&f, with_id()).unwrap_err());
        let (cb, rb) = plugin_err(worker.import(&f, with_id()).unwrap_err());
        assert_eq!((ca, &ra), (cb, &rb), "{body}");
    }
    let f = file(&t.0, "f.tri", "TRI\n!FAIL\n");
    let (_, r) = plugin_err(worker.import(&f, with_id()).unwrap_err());
    assert!(has(&r, "TRI_FAIL"));
}

#[test]
fn capability_denial_inside_the_worker() {
    let t = tmp("caps");
    let pkg = crashy_pkg(&t.0);
    let src = file(&t.0, "a.tri", &format!("TRI\n{ONE_TRI}"));
    // Nothing approved: reading is denied in both runtimes.
    let native = in_process(Trust::default(), &pkg);
    let worker = isolated(Trust::default(), &pkg, WorkerPolicy::default());
    let (ca, ra) = plugin_err(native.import(&src, with_id()).unwrap_err());
    let (cb, rb) = plugin_err(worker.import(&src, with_id()).unwrap_err());
    assert_eq!((ca, &ra), (cb, &rb));
    assert!(entry(&rb, "CAPABILITY_DENIED").message.contains("read_files not granted"));

    // Read approved, write not: the export is denied inside the worker.
    let native = in_process(trust(&["read_files"]), &pkg);
    let worker = isolated(trust(&["read_files"]), &pkg, WorkerPolicy::default());
    let scene = worker.import(&src, with_id()).unwrap().scene;
    let out = t.0.join("out.tri");
    let (ca, ra) = plugin_err(native.export(&scene, &out, OpOptions::default()).unwrap_err());
    let (cb, rb) = plugin_err(worker.export(&scene, &out, OpOptions::default()).unwrap_err());
    assert_eq!((ca, &ra), (cb, &rb));
    assert!(entry(&rb, "CAPABILITY_DENIED").message.contains("write_files not granted"));
    assert!(!out.exists());
}

#[test]
fn blocked_and_forced_exports_match_in_process() {
    let t = tmp("blocked");
    let pkg = crashy_pkg(&t.0);
    let all = trust(&["read_files", "write_files"]);
    let native = in_process(all.clone(), &pkg);
    let worker = isolated(all, &pkg, WorkerPolicy::default());
    let empty = IrScene::default();
    let blocked = |r: Result<bw_plugin_host::ExportOutcome, HostError>| match r {
        Err(HostError::ExportBlocked { report }) => report,
        other => panic!("expected a blocked export, got {other:?}"),
    };
    let ra = blocked(native.export(&empty, &t.0.join("n.tri"), OpOptions::default()));
    let rb = blocked(worker.export(&empty, &t.0.join("w.tri"), OpOptions::default()));
    assert_eq!(ra, rb);
    assert!(has(&rb, "EXPORT_REQUIREMENT") && has(&rb, "TRI_EMPTY"), "{rb:#?}");
    assert_eq!(rb.entries.iter().filter(|e| e.code == "EXPORT_REQUIREMENT").count(), 1, "pre-flight not duplicated");

    let force = || OpOptions { force: true, ..Default::default() };
    let a = native.export(&empty, &t.0.join("n.tri"), force()).unwrap();
    let b = worker.export(&empty, &t.0.join("w.tri"), force()).unwrap();
    assert_eq!(a.report, b.report);
    assert_eq!(std::fs::read(t.0.join("n.tri")).unwrap(), std::fs::read(t.0.join("w.tri")).unwrap());
}

// ------------------------------------------------------------------ isolation

#[test]
fn abort_fails_only_that_import_and_the_worker_restarts() {
    let t = tmp("abort");
    let pkg = crashy_pkg(&t.0);
    let worker = isolated(trust(&["read_files"]), &pkg, quick_policy());
    let f = file(&t.0, "c.tri", "TRI\n!LOG\n!STDERR before the crash\n!CRASH\n");
    let (code, r) = plugin_err(worker.import(&f, with_id()).unwrap_err());
    assert_eq!(code, RIG_ERR_INTERNAL);
    let crashed = &entry(&r, "WORKER_CRASHED").message;
    assert!(crashed.contains(CRASHY) && crashed.contains("import"), "{crashed}");
    // The exit status is named (NTSTATUS on Windows, the signal on Unix).
    assert!(crashed.contains("NTSTATUS") || crashed.contains("signal") || crashed.contains("exit code"), "{crashed}");
    let stderr = &entry(&r, "WORKER_STDERR").message;
    assert!(stderr.contains("before the crash") && stderr.contains("aborting on request"), "{stderr}");
    // What reached the editor before the crash is kept.
    assert!(entry(&r, "WORKER_LAST_PROGRESS").message.contains("50% half"));
    assert_recovers(&worker, &t.0);
}

#[test]
fn abort_during_export_keeps_the_host_report() {
    let t = tmp("abort_export");
    let pkg = crashy_pkg(&t.0);
    let worker = isolated(trust(&["read_files", "write_files"]), &pkg, quick_policy());
    let mut scene = worker.import(&file(&t.0, "a.tri", &format!("TRI\n{ONE_TRI}")), with_id()).unwrap().scene;
    scene.meshes[0].name = "CRASH_WRITE".into();
    scene.diagnostics.push(bw_ir::IrDiagnostic { code: "X".into(), level: bw_ir::IssueLevel::Info, message: "kept in the project".into() });
    let (_, r) = plugin_err(worker.export(&scene, &t.0.join("x.tri"), OpOptions::default()).unwrap_err());
    assert!(has(&r, "EXPORT_DIAGNOSTICS_DROPPED"), "host pre-flight kept: {r:#?}");
    assert!(entry(&r, "WORKER_CRASHED").message.contains("export"));
    assert!(entry(&r, "WORKER_STDERR").message.contains("aborting in write"));
    assert!(!t.0.join("x.tri").exists());
    // Crash in the plugin's validate step too.
    scene.meshes[0].name = "CRASH".into();
    let (_, r) = plugin_err(worker.export(&scene, &t.0.join("x.tri"), OpOptions::default()).unwrap_err());
    assert!(entry(&r, "WORKER_STDERR").message.contains("aborting in validate"));
    scene.meshes[0].name = "fine".into();
    worker.export(&scene, &t.0.join("x.tri"), OpOptions::default()).expect("export works after the crashes");
    assert!(t.0.join("x.tri").is_file());
}

#[test]
fn a_hanging_plugin_times_out() {
    let t = tmp("hang");
    let pkg = crashy_pkg(&t.0);
    let policy = WorkerPolicy { op_timeout: Duration::from_secs(2), ..quick_policy() };
    let worker = isolated(trust(&["read_files"]), &pkg, policy);
    let t0 = Instant::now();
    let (_, r) = plugin_err(worker.import(&file(&t.0, "h.tri", "TRI\n!HANG\n"), with_id()).unwrap_err());
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(entry(&r, "WORKER_TIMEOUT").message.contains("within 2 s"));
    assert_recovers(&worker, &t.0);
}

#[test]
fn cancel_stops_a_slow_import() {
    let t = tmp("cancel");
    let pkg = crashy_pkg(&t.0);
    let worker = isolated(trust(&["read_files"]), &pkg, quick_policy());
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    let progress: ProgressCallback = Box::new(move |_, m| {
        if m == "slow" {
            c.store(true, Ordering::Relaxed);
        }
    });
    let t0 = Instant::now();
    let r = worker.import(&file(&t.0, "s.tri", "TRI\n!SLOW\n"), OpOptions { cancel: Some(cancel), progress: Some(progress), ..with_id() });
    assert!(matches!(r, Err(HostError::Cancelled)), "{r:?}");
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_recovers(&worker, &t.0);
}

#[test]
fn cancel_kills_a_plugin_that_ignores_it() {
    let t = tmp("cancel_hang");
    let pkg = crashy_pkg(&t.0);
    let policy = WorkerPolicy { cancel_grace: Duration::from_millis(500), ..quick_policy() };
    let worker = isolated(trust(&["read_files"]), &pkg, policy);
    let cancel = Arc::new(AtomicBool::new(true));
    let t0 = Instant::now();
    let r = worker.import(&file(&t.0, "h.tri", "TRI\n!HANG\n"), OpOptions { cancel: Some(cancel), ..with_id() });
    assert!(matches!(r, Err(HostError::Cancelled)), "{r:?}");
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_recovers(&worker, &t.0);
}

#[test]
fn stdout_noise_is_reported_and_garbage_is_a_clean_failure() {
    let t = tmp("noise");
    let pkg = crashy_pkg(&t.0);
    let worker = isolated(trust(&["read_files"]), &pkg, quick_policy());
    let o = worker.import(&file(&t.0, "n.tri", &format!("TRI\n!NOISE\n{ONE_TRI}")), with_id()).unwrap();
    assert!(entry(&o.report, "WORKER_STDOUT_NOISE").message.contains("plugin chatter on stdout"));
    assert_eq!(o.scene.meshes[0].positions.len(), 3);

    let t0 = Instant::now();
    let (_, r) = plugin_err(worker.import(&file(&t.0, "g.tri", "TRI\n!GARBAGE\n"), with_id()).unwrap_err());
    assert!(entry(&r, "WORKER_PROTOCOL").message.contains("out of range"), "{r:#?}");
    assert!(t0.elapsed() < Duration::from_secs(8), "killed at once, not after the plugin's sleep: {:?}", t0.elapsed());
    assert_recovers(&worker, &t.0);
}

#[test]
fn a_scene_json_cannot_carry_is_a_reported_failure() {
    let t = tmp("nan");
    let pkg = crashy_pkg(&t.0);
    // The RigHost scene API refuses non-finite numbers, so an import can
    // never produce one; an edited scene handed to an exporter can.
    let src = file(&t.0, "nan.tri", "TRI\nNaN 0 0 1 0 0 0 1 0\n");
    let native = in_process(trust(&["read_files", "write_files"]), &pkg);
    let worker = isolated(trust(&["read_files", "write_files"]), &pkg, quick_policy());
    let (ca, ra) = plugin_err(native.import(&src, with_id()).unwrap_err());
    let (cb, rb) = plugin_err(worker.import(&src, with_id()).unwrap_err());
    assert_eq!((ca, ra), (cb, rb));

    let mut scene = worker.import(&file(&t.0, "a.tri", &format!("TRI\n{ONE_TRI}")), with_id()).unwrap().scene;
    scene.meshes[0].positions[0][0] = f32::NAN;
    let (_, r) = plugin_err(worker.export(&scene, &t.0.join("x.tri"), OpOptions::default()).unwrap_err());
    let refused = &entry(&r, "WORKER_REQUEST_REFUSED").message;
    assert!(refused.contains("could not be decoded") && refused.contains("in-process"), "{refused}");
    assert!(!t.0.join("x.tri").exists());
    assert_recovers(&worker, &t.0);
}

#[test]
fn a_crash_while_sniffing_is_reported_in_the_next_import() {
    let t = tmp("sniff");
    let pkg = crashy_pkg(&t.0);
    let worker = isolated(trust(&["read_files"]), &pkg, quick_policy());
    let src = file(&t.0, "s.tri", &format!("TRI\n# CANREAD_CRASH\n{ONE_TRI}"));
    // can_read aborts the worker; the extension still selects the plugin,
    // probe and import run in a new worker.
    let o = worker.import(&src, OpOptions::default()).unwrap();
    let inc = &entry(&o.report, "WORKER_INCIDENT").message;
    assert!(inc.contains("WORKER_CRASHED") && inc.contains("can_read") && inc.contains("aborting in can_read"), "{inc}");
    assert_eq!(o.scene.meshes[0].positions.len(), 3);
}

#[test]
fn a_package_the_worker_cannot_load_is_a_load_error() {
    let t = tmp("badlib");
    let junk = t.0.join(format!("{}bw_worker_testplugin{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
    std::fs::write(&junk, b"not a library").unwrap();
    let pkg = package(&t.0, CRASHY, &crashy_manifest(), &junk);
    let mut reg = Registry::default();
    reg.add_loader(Box::new(WorkerLoader::new(WORKER)));
    let err = reg.load_package(&pkg).err().expect("load fails");
    let s = err.to_string();
    assert!(matches!(err, HostError::Load { .. }) && s.contains("WORKER_START_FAILED"), "{s}");
    assert!(reg.get(CRASHY).is_none());

    // Disabled isolation leaves the package to the in-process loader.
    let mut reg = Registry::default();
    reg.add_loader(Box::new(WorkerLoader::new(WORKER).with_policy(WorkerPolicy { enabled: false, ..Default::default() })));
    let good_dir = tmp("badlib_good");
    let good = crashy_pkg(&good_dir.0);
    assert_eq!(reg.load_package(&good).unwrap().backend(), "native");
}

#[test]
fn the_adapter_restarts_on_demand_and_honours_grants_and_roots() {
    let t = tmp("adapter");
    let pkg = crashy_pkg(&t.0);
    let m = PluginManifest::parse(&crashy_manifest()).unwrap();
    let a = WorkerAdapter::start(Path::new(WORKER), &pkg, &m, quick_policy()).unwrap();
    assert_eq!(a.backend(), "worker");
    assert_eq!(a.spawn_count(), 1);
    assert!(a.pid().is_some());
    assert!(a.can_read(b"TRI\n", "tri"));
    assert!(!a.can_read(b"solid", "stl"));
    assert_eq!(a.probe(Path::new("x.tri"), b"TRI"), 80);
    assert_eq!(a.spawn_count(), 1, "one long-lived process");
    assert!(!a.can_read(b"TRI CANREAD_CRASH", "tri"));
    assert_eq!(a.pid(), None, "the crashed worker is gone");
    assert!(a.can_read(b"TRI", "tri"));
    assert_eq!(a.spawn_count(), 2);

    let src = std::fs::canonicalize(file(&t.0, "a.tri", &format!("TRI\n{ONE_TRI}"))).unwrap();
    let call = |granted: Granted, read_roots: Vec<PathBuf>| ImportCall {
        path: &src,
        options_json: "{\"scale\":1.0}",
        report: FidelityReport::new("import", "x"),
        ctx: OpContext { granted, read_roots, write_roots: vec![], cancel: Arc::default(), progress: None },
    };
    let read = Granted { read_files: true, write_files: false };
    // Roots the worker's registry would not use are refused, not widened.
    // (A separate directory: the temp dir itself may already be the file's
    // canonical parent, e.g. on Linux.)
    let elsewhere = t.0.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let elsewhere = std::fs::canonicalize(elsewhere).unwrap();
    let Err(Failure::Plugin { code, report }) = a.import(call(read.clone(), vec![elsewhere])) else { panic!("roots accepted") };
    assert_eq!(code, RIG_ERR_UNSUPPORTED);
    assert!(entry(&report, "WORKER_REQUEST_REFUSED").message.contains("read roots"));
    assert_eq!(a.spawn_count(), 3, "new grants start a worker with those approvals");
    let parent = src.parent().unwrap().to_path_buf();
    let done = a.import(call(read.clone(), vec![parent.clone()])).unwrap();
    assert_eq!(done.value.meshes[0].positions.len(), 3);
    assert_eq!(a.spawn_count(), 3);
    // Quick requests reuse the last grants instead of restarting again.
    assert!(a.can_read(b"TRI", "tri"));
    assert_eq!(a.spawn_count(), 3);
    let Err(Failure::Plugin { report, .. }) = a.import(call(Granted::default(), vec![parent])) else { panic!("read without grant") };
    assert!(has(&report, "CAPABILITY_DENIED"));
    assert_eq!(a.spawn_count(), 4);
}

#[test]
fn find_exe_locates_the_worker_from_a_test_binary() {
    let found = WorkerLoader::find_exe().expect("cargo builds bonewrite-worker next to deps/");
    assert_eq!(std::fs::canonicalize(found).unwrap(), std::fs::canonicalize(WORKER).unwrap());
    assert!(WorkerLoader::discover().is_some());
}

/// Rough cost of carrying a scene across the protocol (ADR-0029).
#[test]
fn scene_json_round_trip_cost_for_100k_vertices() {
    let n = 100_000usize;
    let mut scene = IrScene::default();
    let positions: Vec<[f32; 3]> = (0..n).map(|i| [i as f32 * 0.001, (i % 317) as f32 * 0.37, (i % 1009) as f32 / 7.0]).collect();
    let normals = vec![[0.0, 1.0, 0.0]; n];
    let uvs = vec![(0..n).map(|i| [(i % 100) as f32 / 100.0, (i / 100) as f32 / 1000.0]).collect::<Vec<_>>()];
    let indices: Vec<u32> = (0..(n as u32 - 2)).flat_map(|i| [i, i + 1, i + 2]).collect();
    scene.meshes.push(bw_ir::IrMesh { name: "big".into(), positions, normals, uvs, indices, ..Default::default() });
    let t0 = Instant::now();
    let bytes = serde_json::to_vec(&scene).unwrap();
    let enc = t0.elapsed();
    let t1 = Instant::now();
    let back: IrScene = serde_json::from_slice(&bytes).unwrap();
    let dec = t1.elapsed();
    assert_eq!(back, scene);
    println!("100k vertices (positions, normals, 1 UV set) + ~100k triangles: {} MB JSON, encode {:?}, decode {:?}", bytes.len() / 1_000_000, enc, dec);
}
