//! The suite on the first-party COLLADA package (ADR-0060): the importer and
//! exporter, built as a cdylib and loaded from a package directory like any
//! third-party plugin. The round trip writes `.dae`.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

/// The skinned sample round-trips with one reported difference: the
/// exporter regenerates `<asset>` (DAE_ASSET_REGENERATED), so the authoring
/// tool changes.
const SAMPLE: &str = "skinned_2bone.dae";

#[test]
fn dae_package_conforms() {
    let tmp = Tmp::new("dae");
    let lib = build_workspace_lib("fmt_dae_plugin", "fmt_dae_plugin");
    let pkg = package(&tmp.0, "bonewrite.dae", fmt_dae::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/dae");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_dae::PLUGIN_ID));
    assert_eq!(r.backend.as_deref(), Some("native"));
    for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
        assert_pass(&r, &format!("{k}:{SAMPLE}"));
    }
    let rt = r.get(&format!("roundtrip:{SAMPLE}")).unwrap().details.join("\n");
    assert!(rt.contains("DAE_ASSET_REGENERATED"), "{rt}");
    for id in ["manifest", "load", "options.import", "options.export", "robust.empty", "robust.random", "robust.export_empty", "cancel.import", "cancel.export"]
    {
        assert_pass(&r, id);
    }
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_dae::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
