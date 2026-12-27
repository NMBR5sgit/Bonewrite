//! The suite on the first-party USD package with binary samples (ADR-0075):
//! the Crate reader behind the same `bonewrite.usd` cdylib, loaded from a
//! package directory like any third-party plugin.
//!
//! The samples are copies of CC0 fixtures from `assets/fixtures/usdc`,
//! written by the `pxr` module of Blender 5.3 (OpenUSD 26.08, Crate 0.8.0):
//! `skinned_anim.usdc` (a skinned, animated mesh with a blend shape and a
//! material, Z-up) and `hierarchy.usdc` (nested transforms and two meshes).
//! The textured `.usdz` with a `.usdc` root is checked in `fmt_usd`'s own
//! tests instead: this suite's determinism check exports to two different
//! file names, and `.usda` sibling textures are named after the output
//! file (ADR-0058), so a textured sample can never be byte-identical here.

mod common;
use bw_conformance::run;
use bw_plugin_host::Registry;
use common::*;

const SAMPLES: [&str; 2] = ["hierarchy.usdc", "skinned_anim.usdc"];

#[test]
fn usd_package_conforms_on_usdc_samples() {
    let tmp = Tmp::new("usdc");
    let lib = build_workspace_lib("fmt_usd_plugin", "fmt_usd_plugin");
    let pkg = package(&tmp.0, "bonewrite.usd", fmt_usd::MANIFEST, Some(&lib));
    let samples = root().join("crates/conformance/tests/samples/usdc");
    let opts = options(&samples);

    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    assert_eq!(r.plugin_id.as_deref(), Some(fmt_usd::PLUGIN_ID));
    for s in SAMPLES {
        for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
            assert_pass(&r, &format!("{k}:{s}"));
        }
        let rt = &r.get(&format!("roundtrip:{s}")).unwrap().details[0];
        assert!(rt.ends_with(": lossless"), "{s}: {rt}");
    }
    assert_eq!(r.exit_code(), 0);
    assert!(reg.get(fmt_usd::PLUGIN_ID).is_none(), "unloaded afterwards");

    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
    assert_portable(&r, &[&pkg, &samples]);
}
