//! The suite on the first-party X3D / VRML package (ADR-0062): the
//! importer, built as a cdylib and loaded from a package directory like any
//! third-party plugin. X3D is import-only here, so the export checks and
//! round trips are skipped by the suite.
//!
//! The samples are hand-written CC0 scenes: `textured_instances.x3d`
//! (IndexedFaceSet, DEF/USE, ImageTexture `checker.png`, TextureTransform,
//! an Inline of `tetra.x3dv`, a ROUTE animation), `hanim_figure.x3d` (an
//! HAnim 2.0 skinned figure), `primitives.wrl` (VRML97 primitives,
//! ElevationGrid, Switch, PROTO) and `tetra.x3dv` (ClassicVRML with a UNIT
//! statement).

mod common;
use bw_conformance::{Status, run};
use bw_plugin_host::Registry;
use common::*;

const SAMPLES: [&str; 4] = ["hanim_figure.x3d", "primitives.wrl", "tetra.x3dv", "textured_instances.x3d"];

#[test]
fn x3d_package_conforms() {
    let tmp = Tmp::new("x3d");
    let lib = build_workspace_lib("fmt_x3d_plugin", "fmt_x3d_plugin");
    let pkg = package(&tmp.0, "bonewrite.x3d", fmt_x3d::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/x3d");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_x3d::PLUGIN_ID));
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
    assert!(reg.get(fmt_x3d::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
