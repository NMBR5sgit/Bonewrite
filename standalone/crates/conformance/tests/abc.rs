//! The suite on the first-party Alembic package (ADR-0063): the importer,
//! built as a cdylib and loaded from a package directory like any
//! third-party plugin. Alembic is import-only (a baked-cache format), so
//! the export checks and round trips are skipped by the suite.
//!
//! The samples are Blender 5.3 exports of primitives (CC0, made by
//! `samples/abc/gen_fixtures.py`); `*.blender.json` is what Blender's own
//! Alembic importer read back (`dump_blender.py`), the independent
//! reference the `fmt_abc` unit tests compare against.

mod common;
use bw_conformance::{Status, run};
use bw_plugin_host::Registry;
use common::*;

const SAMPLES: [&str; 5] = ["deform_cache.abc", "hierarchy_anim.abc", "misc_schemas.abc", "static_cube.abc", "uv_normals_facesets.abc"];

#[test]
fn abc_package_conforms() {
    let tmp = Tmp::new("abc");
    let lib = build_workspace_lib("fmt_abc_plugin", "fmt_abc_plugin");
    let pkg = package(&tmp.0, "bonewrite.abc", fmt_abc::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/abc");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_abc::PLUGIN_ID));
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
    assert!(reg.get(fmt_abc::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
