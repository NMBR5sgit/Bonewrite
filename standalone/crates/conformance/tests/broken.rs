//! Broken packages produce `Fail` checks with a reason, never a panic.

mod common;
use bw_conformance::{ConformanceOptions, Status, run};
use bw_plugin_host::Registry;
use common::*;

const PACK: &str = "id = \"com.example.broken-pack\"\nname = \"Broken pack\"\nversion = \"0.1.0\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n";

#[test]
fn bad_manifests_fail_the_manifest_check() {
    let tmp = Tmp::new("broken_manifest");
    let cases = [
        ("not_toml", "id = = 3"),
        ("bad_id", "id = \"Not A Reverse DNS\"\nname = \"x\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n"),
        ("unknown_kind", "id = \"com.example.x\"\nname = \"x\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"teleporter\"]\n"),
        ("importer_without_table", "id = \"com.example.x\"\nname = \"x\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"importer\"]\n"),
    ];
    for (name, manifest) in cases {
        let pkg = package(&tmp.0, name, manifest, None);
        let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
        assert_eq!(r.failures(), ["manifest"], "{name}:\n{}", r.to_text());
        assert_eq!(ids(&r), ["manifest", "load"], "{name}");
        assert_skip(&r, "load");
        assert_eq!(r.exit_code(), 1);
        assert!(r.plugin_id.is_none());
        assert!(r.get("manifest").unwrap().details[0].starts_with("plugin.toml is invalid"), "{name}: {}", r.to_text());
    }
    // No plugin.toml at all.
    let empty = tmp.0.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let r = run(&mut Registry::default(), &empty, &ConformanceOptions::default());
    assert!(r.get("manifest").unwrap().details[0].starts_with("cannot read plugin.toml"));
    assert_eq!(r.exit_code(), 1);
}

#[test]
fn missing_binary_fails() {
    let tmp = Tmp::new("broken_bin");
    let pkg = package(&tmp.0, "bvh", &std::fs::read_to_string(root().join("plugins/examples/bvh/plugin.toml")).unwrap(), None);
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_eq!(r.failures(), ["manifest"], "{}", r.to_text());
    let d = &r.get("manifest").unwrap().details[0];
    assert!(d.starts_with("no library for this platform"), "{d}");
    assert_portable(&r, &[&pkg]);

    // A file that is not a library at the right place fails at load.
    let bin = pkg.join("bin").join(bw_plugin_host::manifest::platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join(lib_file("bw_example_bvh")), b"this is not a shared library").unwrap();
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_pass(&r, "manifest");
    assert_eq!(r.failures(), ["load"], "{}", r.to_text());
    assert_eq!(ids(&r), ["manifest", "load"]);
}

#[test]
fn duplicate_id_fails_load_and_keeps_the_registered_plugin() {
    let tmp = Tmp::new("broken_dup");
    let lib = build_workspace_lib("fmt_stl_plugin", "fmt_stl_plugin");
    let pkg = package(&tmp.0, "stl", fmt_stl::MANIFEST, Some(&lib));
    let mut reg = Registry::default();
    reg.register_builtin(fmt_stl::ENTRY).unwrap();
    let r = run(&mut reg, &pkg, &ConformanceOptions::default());
    assert_eq!(r.failures(), ["load"], "{}", r.to_text());
    assert!(r.get("load").unwrap().details[0].contains("already registered"));
    assert!(reg.get(fmt_stl::PLUGIN_ID).is_some(), "the existing plugin is not unloaded");
}

#[test]
fn broken_templates_fail_per_file() {
    let tmp = Tmp::new("broken_templates");
    let pkg = package(&tmp.0, "pack", PACK, None);
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_eq!(r.failures(), ["templates"], "no templates/ directory:\n{}", r.to_text());

    let dir = pkg.join("templates");
    std::fs::create_dir_all(&dir).unwrap();
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_eq!(r.failures(), ["templates"], "empty templates/:\n{}", r.to_text());

    let good = std::fs::read_to_string(root().join("plugins/examples/creature-pack/templates/bat.toml")).unwrap();
    std::fs::write(dir.join("a_good.toml"), &good).unwrap();
    std::fs::write(dir.join("b_syntax.toml"), "format = \"bonewrite.template/1\"\nid = [").unwrap();
    std::fs::write(dir.join("c_dangling.toml"), good.replace("attach = \"arm@last\"", "attach = \"nothing@last\"")).unwrap();
    std::fs::write(dir.join("d_same_id.toml"), &good).unwrap();
    std::fs::write(dir.join("e_binary.toml"), [0xFFu8, 0xFE, 0x00]).unwrap();
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_pass(&r, "templates");
    assert_pass(&r, "templates:a_good.toml");
    for f in ["b_syntax.toml", "c_dangling.toml", "d_same_id.toml", "e_binary.toml"] {
        assert_fail(&r, &format!("templates:{f}"));
    }
    assert!(r.get("templates:d_same_id.toml").unwrap().details[0].contains("already defined"), "{}", r.to_text());
    assert!(r.get("templates").unwrap().details[0].starts_with("5 template file(s), 1 loaded"));
    assert_portable(&r, &[&pkg]);
    assert!(r.checks.iter().all(|c| c.status != Status::Skip(String::new())));
}

#[test]
fn importer_without_samples_fails() {
    let tmp = Tmp::new("broken_samples");
    let lib = build_workspace_lib("fmt_stl_plugin", "fmt_stl_plugin");
    let pkg = package(&tmp.0, "stl", fmt_stl::MANIFEST, Some(&lib));
    let r = run(&mut Registry::default(), &pkg, &ConformanceOptions::default());
    assert_fail(&r, "samples");
    // The sample-independent robustness checks still run.
    assert_pass(&r, "robust.empty");
    assert_pass(&r, "robust.random");
    assert_skip(&r, "cancel.import");
}
