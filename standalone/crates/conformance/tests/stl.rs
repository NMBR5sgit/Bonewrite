//! The suite on a real first-party package: the STL importer, built as a
//! cdylib and loaded from a §9.5 package directory like any third-party
//! plugin.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

#[test]
fn stl_package_conforms() {
    let tmp = Tmp::new("stl");
    let lib = build_workspace_lib("fmt_stl_plugin", "fmt_stl_plugin");
    let pkg = package(&tmp.0, "bonewrite.stl", fmt_stl::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/stl");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_stl::PLUGIN_ID));
    assert_eq!(r.backend.as_deref(), Some("native"));
    for id in ["manifest", "load", "options.import", "import:cube_ascii.stl", "golden:cube_ascii.stl", "determinism:cube_ascii.stl", "robust.truncated:cube_ascii.stl", "robust.empty", "robust.random", "cancel.import"] {
        assert_pass(&r, id);
    }
    // Importer only: export-side checks are skipped or absent, not failed.
    assert_skip(&r, "options.export");
    assert_skip(&r, "roundtrip:cube_ascii.stl");
    assert!(r.get("robust.export_empty").is_none() && r.get("cancel.export").is_none());
    assert_eq!(r.exit_code(), 0);
    // Unloaded afterwards.
    assert!(reg.get(fmt_stl::PLUGIN_ID).is_none());

    // Deterministic and machine-independent: a second run renders the same.
    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_text(), r.to_text());
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}

#[test]
fn golden_mismatch_is_reported() {
    let tmp = Tmp::new("stl_golden");
    let lib = build_workspace_lib("fmt_stl_plugin", "fmt_stl_plugin");
    let pkg = package(&tmp.0, "bonewrite.stl", fmt_stl::MANIFEST, Some(&lib));
    // A copy of the sample whose golden is edited: one vertex moved.
    let samples = tmp.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let src = root().join("crates/conformance/tests/samples/stl");
    std::fs::copy(src.join("cube_ascii.stl"), samples.join("cube_ascii.stl")).unwrap();
    let golden = std::fs::read_to_string(src.join("cube_ascii.stl.expected.json")).unwrap();
    let mut doc: serde_json::Value = serde_json::from_str(&golden).unwrap();
    let x = doc["scene"]["meshes"][0]["positions"][0][0].as_f64().unwrap();
    doc["scene"]["meshes"][0]["positions"][0][0] = (x + 0.5).into();
    doc["report"] = serde_json::json!([{ "category": "dropped", "code": "MADE_UP" }]);
    std::fs::write(samples.join("cube_ascii.stl.expected.json"), doc.to_string()).unwrap();

    let opts = bw_conformance::ConformanceOptions { samples_dir: Some(samples.clone()), ..Default::default() };
    let r = run(&mut Registry::default(), &pkg, &opts);
    assert_fail(&r, "golden:cube_ascii.stl");
    let d = &r.get("golden:cube_ascii.stl").unwrap().details;
    assert!(d.iter().any(|l| l.contains("meshes[0].positions[0][0]")), "{d:?}");
    assert!(d.iter().any(|l| l.contains("report codes differ")), "{d:?}");
    assert_eq!(r.failures(), ["golden:cube_ascii.stl"], "{}", r.to_text());
    assert_eq!(r.exit_code(), 1);

    // Missing golden: fails with the bless hint.
    std::fs::remove_file(samples.join("cube_ascii.stl.expected.json")).unwrap();
    let r = run(&mut Registry::default(), &pkg, &opts);
    assert_fail(&r, "golden:cube_ascii.stl");
    assert!(r.get("golden:cube_ascii.stl").unwrap().details[0].contains("BW_BLESS=1"));

    // Blessing writes it, and the next run passes.
    let bless = bw_conformance::ConformanceOptions { bless: true, ..opts.clone() };
    assert_pass(&run(&mut Registry::default(), &pkg, &bless), "golden:cube_ascii.stl");
    assert_pass(&run(&mut Registry::default(), &pkg, &opts), "golden:cube_ascii.stl");
}
