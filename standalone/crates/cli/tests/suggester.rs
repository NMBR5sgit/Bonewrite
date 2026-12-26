//! ADR-0066 slice 2 through the unchanged `bonewrite` binary: the echo
//! suggester (`plugins/examples/echo-suggester`) is inspected, installed
//! into a store and run with `--suggester`; it runs in `bonewrite-worker`
//! and its JSON goes through the same intake as `--suggest`. No model runs:
//! the suggestion is the recorded `golden/suggester_column.json`.

use bw_plugin_host::manifest::platform_dir;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ECHO: &str = "bonewrite.example.echo-suggester";
const EXIT_USAGE: i32 = 2;
const EXIT_AUTOMATION: i32 = 10;

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn workspace() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map_or(p, PathBuf::from)
}

/// `target/<profile>/` of the `bonewrite` binary under test; the worker
/// must sit next to it to be found.
fn profile_dir() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_bonewrite")).parent().unwrap().to_path_buf()
}

/// Build the worker and the echo library with the same profile and target
/// directory as the binary under test.
fn build() -> PathBuf {
    let profile = profile_dir();
    // Two builds: `--bin` in one command would also limit the echo package
    // to binary targets, and its cdylib would not be built.
    for args in [&["-p", "bw_worker", "--bin", "bonewrite-worker"][..], &["-p", "bw_example_echo_suggester", "--lib"][..]] {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["build", "--quiet"]).args(args).arg("--target-dir").arg(profile.parent().unwrap()).current_dir(workspace());
        if profile.file_name().is_some_and(|p| p == "release") {
            cmd.arg("--release");
        }
        let out = cmd.output().expect("run cargo");
        assert!(out.status.success(), "cargo build {args:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    let lib = profile.join(format!("{}bw_example_echo_suggester{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX));
    assert!(lib.is_file(), "{} missing", lib.display());
    lib
}

fn bonewrite(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn show(o: &Output) -> String {
    format!("stdout:\n{}\nstderr:\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A 0.2 x 2 x 0.2 box column standing on y = 0.
fn column_obj() -> String {
    let mut t = String::new();
    for &(x, y, z) in
        &[(-0.1, 0.0, -0.1), (0.1, 0.0, -0.1), (0.1, 0.0, 0.1), (-0.1, 0.0, 0.1), (-0.1, 2.0, -0.1), (0.1, 2.0, -0.1), (0.1, 2.0, 0.1), (-0.1, 2.0, 0.1)]
    {
        t += &format!("v {x} {y} {z}\n");
    }
    for f in ["1 3 2", "1 4 3", "5 6 7", "5 7 8", "1 2 6", "1 6 5", "2 3 7", "2 7 6", "3 4 8", "3 8 7", "4 1 5", "4 5 8"] {
        t += &format!("f {f}\n");
    }
    t
}

fn recorded() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/suggester_column.json")).unwrap()
}

fn json_of(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("not JSON ({e}): {}", show(o)))
}

fn proposal_ids(rep: &Value) -> Vec<String> {
    rep["automation"]["runs"][0]["proposals"].as_array().map(|a| a.iter().filter_map(|p| p["id"].as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

#[test]
fn echo_suggester_installs_runs_in_the_worker_and_matches_a_suggestion_file() {
    let lib = build();
    let t = Tmp(std::env::temp_dir().join(format!("bw_cli_suggester_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&t.0);
    let pkg = t.0.join("pkg");
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(workspace().join("plugins/examples/echo-suggester/plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(&lib, bin.join(lib.file_name().unwrap())).unwrap();
    let root = t.0.join("store");

    // What the user sees before approving: the model fields and where it runs.
    let o = bonewrite(&["plugin", "inspect", s(&pkg), "--plugins-root", s(&root)]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let txt = String::from_utf8_lossy(&o.stdout);
    assert!(
        txt.contains("model licence: none: no model") && txt.contains("model sha256: not stated") && txt.contains("runs only in bonewrite-worker"),
        "{txt}"
    );
    let o = bonewrite(&["plugin", "inspect", s(&pkg), "--plugins-root", s(&root), "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v = &json_of(&o)["result"];
    assert_eq!(v["suggester"]["path_options"], json!(["file"]), "{v:#}");
    assert_eq!(v["suggester"]["model_licence"], "none: no model (returns a recorded file)");
    // Conformance through `bonewrite-worker` (the suite's registry has the worker loader).
    let samples = workspace().join("plugins/examples/echo-suggester/samples");
    let o = bonewrite(&["plugin", "test", s(&pkg), "--samples", s(&samples), "--report", "json"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let v = json_of(&o);
    assert_eq!(v["result"]["backend"], "worker", "{v:#}");
    let o = bonewrite(&["plugin", "install", s(&pkg), "--approve-all", "--plugins-root", s(&root)]);
    assert_eq!(code(&o), 0, "{}", show(&o));

    let mesh = t.0.join("column.obj");
    std::fs::write(&mesh, column_obj()).unwrap();
    let rec = t.0.join("rec.json");
    std::fs::write(&rec, recorded()).unwrap();
    let opts = |f: &Path| json!({ "file": f }).to_string();
    let base = ["--import", s(&mesh), "--report", "json", "--plugins-root", s(&root)];
    let run = |extra: &[&str]| bonewrite(&[&base[..], extra].concat());

    let o = run(&["--suggester", ECHO, "--suggester-options", &opts(&rec)]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    let rep = json_of(&o);
    assert_eq!(rep["suggester"]["ok"], json!(true), "{rep:#}");
    assert_eq!(rep["suggester"]["plugin"], ECHO);
    assert!(rep["suggester"]["report"]["entries"].as_array().unwrap().iter().all(|e| !e["code"].as_str().unwrap().starts_with("WORKER_")), "{rep:#}");
    assert!(proposal_ids(&rep).iter().any(|i| i == "skeleton.learned"), "{:?}", proposal_ids(&rep));

    // The same recorded document given as a file (mesh = the IR id the
    // host mapped the handle to) gives exactly the same automation result.
    let mut by_id: Value = serde_json::from_str(&recorded()).unwrap();
    by_id["mesh"] = rep["suggester"]["mesh"].clone();
    let file = t.0.join("by_id.json");
    std::fs::write(&file, by_id.to_string()).unwrap();
    let o = run(&["--suggest", s(&file)]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert_eq!(json_of(&o)["automation"], rep["automation"]);

    // --apply works on the plugin's proposal.
    let o = run(&["--suggester", ECHO, "--suggester-options", &opts(&rec), "--apply", "skeleton.learned"]);
    assert_eq!(code(&o), 0, "{}", show(&o));
    assert_eq!(json_of(&o)["automation"]["applied"][0]["id"], "skeleton.learned");

    // A crashing suggester fails the automation step; the editor process
    // (here the CLI) reports it and exits normally.
    let crash = t.0.join("crash.json");
    std::fs::write(&crash, "!CRASH\n").unwrap();
    let o = run(&["--suggester", ECHO, "--suggester-options", &opts(&crash)]);
    assert_eq!(code(&o), EXIT_AUTOMATION, "{}", show(&o));
    let rep = json_of(&o);
    assert_eq!(rep["suggester"]["ok"], json!(false));
    let codes: Vec<&str> = rep["suggester"]["report"]["entries"].as_array().unwrap().iter().filter_map(|e| e["code"].as_str()).collect();
    assert!(codes.contains(&"WORKER_CRASHED"), "{codes:?}");
    assert!(String::from_utf8_lossy(&o.stderr).contains("--suggester bonewrite.example.echo-suggester"), "{}", show(&o));

    // Not JSON at all: the intake's own error, recorded as the learned failure.
    let junk = t.0.join("junk.json");
    std::fs::write(&junk, "not a suggestion").unwrap();
    let o = run(&["--suggester", ECHO, "--suggester-options", &opts(&junk)]);
    let rep = json_of(&o);
    assert_eq!(rep["suggester"]["ok"], json!(true), "{}", show(&o));
    let failures = rep["automation"]["runs"][0]["failures"].as_array().unwrap();
    assert!(failures.iter().any(|f| f["analyser"] == "learned"), "{failures:?}");

    // Bad options and unknown plugins are errors before anything runs.
    let o = run(&["--suggester", ECHO, "--suggester-options", "{\"model\":1}"]);
    assert_eq!(code(&o), EXIT_AUTOMATION, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("invalid options"), "{}", show(&o));
    let o = run(&["--suggester", "nobody.here"]);
    assert_eq!(code(&o), EXIT_AUTOMATION, "{}", show(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not registered"), "{}", show(&o));
}

#[test]
fn suggester_flags_are_checked() {
    let cases: [(&[&str], &str); 3] = [
        (&["--import", "a.obj", "--suggester-options", "{}"], "--suggester-options needs --suggester"),
        (&["--import", "a.obj", "--suggest", "s.json", "--suggester", "x"], "use one"),
        (&["--import", "a.obj", "--suggester", "x", "--suggester", "y"], "given more than once"),
    ];
    for (args, want) in cases {
        let o = bonewrite(args);
        assert_eq!(code(&o), EXIT_USAGE, "{args:?}: {}", show(&o));
        assert!(String::from_utf8_lossy(&o.stderr).contains(want), "{args:?}: {}", show(&o));
    }
}
