//! The suite on the first-party FBX package with real Maya constraint
//! samples (ADR-0056, amendment): the package is loaded from a directory
//! like any third-party plugin.
//!
//! The samples are copies of `assets/fixtures/fbxcon` (FBX 7.5 ASCII files
//! written by Maya 2020 and published in the ufbx repository's `data/`,
//! MIT or public domain): `maya_constraint_zoo_7500_ascii.fbx` has one
//! constraint of each mapped kind, `maya_constraint_multi_7500_ascii.fbx`
//! a Position constraint blending two weighted sources on a Null node.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

const SAMPLES: [&str; 2] = ["maya_constraint_multi_7500_ascii.fbx", "maya_constraint_zoo_7500_ascii.fbx"];

#[test]
fn fbx_package_conforms_on_maya_constraint_samples() {
    let tmp = Tmp::new("fbxcon");
    let lib = build_workspace_lib("fmt_fbx_plugin", "fmt_fbx_plugin");
    let pkg = package(&tmp.0, "bonewrite.fbx", fmt_fbx::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/fbxcon");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_fbx::PLUGIN_ID));
    for s in SAMPLES {
        for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
            assert_pass(&r, &format!("{k}:{s}"));
        }
    }
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_fbx::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
