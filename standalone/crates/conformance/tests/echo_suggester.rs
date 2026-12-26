//! The suite on the reference suggester (ABI v4, ADR-0066 slice 2): the
//! echo example returns the recorded suggestion its sample names, which
//! must pass the autorig intake, match its golden and be deterministic.
//! The suite loads it in-process here (the caller's choice; `bonewrite
//! plugin test` runs it through `bonewrite-worker`).

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;
use std::path::PathBuf;

const ECHO: &str = "bonewrite.example.echo-suggester";

fn echo_dir() -> PathBuf {
    root().join("plugins/examples/echo-suggester")
}

fn registry() -> Registry {
    let mut r = Registry::default();
    r.allow_in_process_suggesters();
    r
}

#[test]
fn echo_suggester_conforms() {
    let tmp = Tmp::new("echo");
    let lib = build_workspace_lib("bw_example_echo_suggester", "bw_example_echo_suggester");
    let manifest = std::fs::read_to_string(echo_dir().join("plugin.toml")).unwrap();
    let pkg = package(&tmp.0, ECHO, &manifest, Some(&lib));
    let samples = echo_dir().join("samples");
    let opts = options(&samples);
    let mut reg = registry();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    for id in [
        "manifest",
        "load",
        "options.suggest",
        "suggest:column.suggest.json",
        "intake:column.suggest.json",
        "golden:column.suggest.json",
        "determinism:column.suggest.json",
        "cancel.suggest",
    ] {
        assert_pass(&r, id);
    }
    // A suggester has no importer or exporter checks.
    assert_skip(&r, "options.import");
    assert!(!ids(&r).iter().any(|i| i.starts_with("import:") || i.starts_with("robust.")), "{}", r.to_text());
    assert!(reg.get(ECHO).is_none());
    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}

#[test]
fn bad_suggestions_fail_the_intake_and_missing_samples_fail() {
    let tmp = Tmp::new("echo_bad");
    let lib = build_workspace_lib("bw_example_echo_suggester", "bw_example_echo_suggester");
    let manifest = std::fs::read_to_string(echo_dir().join("plugin.toml")).unwrap();
    let pkg = package(&tmp.0, ECHO, &manifest, Some(&lib));
    let samples = tmp.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let opts = bw_conformance::ConformanceOptions { samples_dir: Some(samples.clone()), ..Default::default() };

    let r = run(&mut registry(), &pkg, &opts);
    assert_fail(&r, "samples");
    assert_skip(&r, "cancel.suggest");

    // A suggestion for a mesh handle that does not exist, and a document
    // the intake rejects: the plugin "works", the suggestion does not.
    std::fs::write(samples.join("far.recorded.json"), r#"{"schema":"bonewrite.suggestion/1","mesh":3,"joints":[]}"#).unwrap();
    std::fs::write(samples.join("far.suggest.json"), r#"{"file":"far.recorded.json"}"#).unwrap();
    std::fs::write(samples.join("bad.recorded.json"), r#"{"schema":"bonewrite.suggestion/9","mesh":0,"joints":[]}"#).unwrap();
    std::fs::write(samples.join("bad.suggest.json"), r#"{"file":"bad.recorded.json"}"#).unwrap();
    std::fs::write(samples.join("gone.suggest.json"), r#"{"file":"missing.json"}"#).unwrap();
    let r = run(&mut registry(), &pkg, &opts);
    assert_fail(&r, "suggest:far.suggest.json");
    assert!(r.get("suggest:far.suggest.json").unwrap().details.iter().any(|l| l.contains("SUGGESTION_MESH_INVALID")), "{}", r.to_text());
    assert_pass(&r, "suggest:bad.suggest.json");
    assert_fail(&r, "intake:bad.suggest.json");
    assert!(r.get("intake:bad.suggest.json").unwrap().details[0].contains("schema"), "{}", r.to_text());
    assert_fail(&r, "golden:bad.suggest.json");
    assert_fail(&r, "suggest:gone.suggest.json");
    assert_portable(&r, &[&pkg, &samples]);
}

#[test]
fn without_the_worker_a_suggester_does_not_load() {
    let tmp = Tmp::new("echo_refused");
    let lib = build_workspace_lib("bw_example_echo_suggester", "bw_example_echo_suggester");
    let manifest = std::fs::read_to_string(echo_dir().join("plugin.toml")).unwrap();
    let pkg = package(&tmp.0, ECHO, &manifest, Some(&lib));
    let r = run(&mut Registry::default(), &pkg, &options(&echo_dir().join("samples")));
    assert_fail(&r, "load");
    assert!(r.get("load").unwrap().details[0].contains("run only in bonewrite-worker"), "{}", r.to_text());
}
