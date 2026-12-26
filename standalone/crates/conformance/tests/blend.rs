//! The suite on the first-party Blender package (ADR-0068): the in-house
//! .blend reader, built as a cdylib and loaded from a package directory like
//! any third-party plugin. It is import-only, so the export checks and round
//! trips are skipped by the suite.
//!
//! The samples are copies of three CC0 fixtures from `assets/fixtures/blend`
//! (saved by Blender 5.3 with zstd compression): `compressed.blend` (a mesh),
//! `shape_keys.blend` (two shape keys and a key action) and `hierarchy.blend`
//! (four nested objects, object actions, unit scale 0.01).

mod common;
use bw_conformance::{Status, run};
use bw_plugin_host::Registry;
use common::*;

const SAMPLES: [&str; 3] = ["compressed.blend", "hierarchy.blend", "shape_keys.blend"];

#[test]
fn blend_package_conforms() {
    let tmp = Tmp::new("blend");
    let lib = build_workspace_lib("fmt_blend_plugin", "fmt_blend_plugin");
    let pkg = package(&tmp.0, "bonewrite.blend", fmt_blend::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/blend");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_blend::PLUGIN_ID));
    assert_eq!(r.backend.as_deref(), Some("native"));
    for s in SAMPLES {
        for k in ["import", "golden", "determinism", "robust.truncated"] {
            assert_pass(&r, &format!("{k}:{s}"));
        }
        // No exporter: nothing to round-trip through.
        assert_skip(&r, &format!("roundtrip:{s}"));
    }
    for id in ["manifest", "load", "options.import", "robust.empty", "robust.random", "cancel.import"] {
        assert_pass(&r, id);
    }
    // The only skips are the ones an import-only plugin implies.
    let skipped: Vec<&str> = r.checks.iter().filter(|c| matches!(c.status, Status::Skip(_))).map(|c| c.id.as_str()).collect();
    assert!(skipped.iter().all(|id| id.starts_with("roundtrip:") || *id == "options.export"), "{skipped:?}");
    assert!(ids(&r).iter().all(|id| *id != "cancel.export" && *id != "robust.export_empty"));
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_blend::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
