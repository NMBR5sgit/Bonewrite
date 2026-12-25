//! The suite on the first-party URDF / SDF package (ADR-0059): the importer
//! and exporter, built as a cdylib and loaded from a package directory like
//! any third-party plugin. The round trip writes `.urdf` (the first exporter
//! extension).

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

/// URDF samples round-trip losslessly through `.urdf`.
const URDF_SAMPLES: [&str; 2] = ["arm_2link.urdf", "rover_4wheel.urdf"];
/// The SDF sample loses its world joint and its capsule primitive in URDF;
/// both are reported, so the round trip is lossy but not silent.
const SDF_SAMPLE: &str = "pendulum.sdf";

#[test]
fn urdf_package_conforms() {
    let tmp = Tmp::new("urdf");
    let lib = build_workspace_lib("fmt_urdf_plugin", "fmt_urdf_plugin");
    let pkg = package(&tmp.0, "bonewrite.urdf", fmt_urdf::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/urdf");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_urdf::PLUGIN_ID));
    assert_eq!(r.backend.as_deref(), Some("native"));
    for s in URDF_SAMPLES.iter().chain([&SDF_SAMPLE]) {
        for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
            assert_pass(&r, &format!("{k}:{s}"));
        }
    }
    for s in URDF_SAMPLES {
        let rt = &r.get(&format!("roundtrip:{s}")).unwrap().details[0];
        assert!(rt.ends_with(": lossless"), "{s}: {rt}");
    }
    for id in ["manifest", "load", "options.import", "options.export", "robust.empty", "robust.random", "robust.export_empty", "cancel.import", "cancel.export"]
    {
        assert_pass(&r, id);
    }
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_urdf::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
