//! The suite on the first-party 3MF package (ADR-0043 importer, ADR-0060
//! exporter), built as a cdylib and loaded from a package directory like
//! any third-party plugin. The round trip writes `.3mf`.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

/// Meshes, a components assembly, build items with transforms and model
/// metadata: lossless through `.3mf`.
const SAMPLE: &str = "parts_plate.3mf";

#[test]
fn three_mf_package_conforms() {
    let tmp = Tmp::new("3mf");
    let lib = build_workspace_lib("fmt_3mf_plugin", "fmt_3mf_plugin");
    let pkg = package(&tmp.0, "bonewrite.3mf", fmt_3mf::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/3mf");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_3mf::PLUGIN_ID));
    assert_eq!(r.backend.as_deref(), Some("native"));
    for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
        assert_pass(&r, &format!("{k}:{SAMPLE}"));
    }
    let rt = &r.get(&format!("roundtrip:{SAMPLE}")).unwrap().details[0];
    assert!(rt.ends_with(": lossless"), "{rt}");
    for id in ["manifest", "load", "options.import", "options.export", "robust.empty", "robust.random", "robust.export_empty", "cancel.import", "cancel.export"]
    {
        assert_pass(&r, id);
    }
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_3mf::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
