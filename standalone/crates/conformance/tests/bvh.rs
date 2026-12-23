//! The third-party BVH example (plugins/examples/bvh), built from its own
//! workspace, must pass the whole suite. Its import mapping is also checked
//! here directly.

mod common;
use bw_conformance::run;
use bw_core::Category;
use bw_ir::IrScene;
use bw_math::{QUAT_IDENTITY, Trs, quat_from_axis_angle};
use bw_plugin_host::{OpOptions, Registry, Trust};
use common::*;
use std::path::{Path, PathBuf};

const ID: &str = "com.example.bvh";

fn bvh_dir() -> PathBuf {
    root().join("plugins/examples/bvh")
}

fn bvh_package(tmp: &Path) -> PathBuf {
    let lib = build_external(&bvh_dir().join("Cargo.toml"), "bw_example_bvh");
    let manifest = std::fs::read_to_string(bvh_dir().join("plugin.toml")).unwrap();
    package(tmp, "bvh", &manifest, Some(&lib))
}

/// A registry with the BVH package loaded and its file capabilities approved.
fn registry(pkg: &Path) -> Registry {
    let mut t = Trust::default();
    t.approve(ID, "read_files");
    t.approve(ID, "write_files");
    let mut reg = Registry::new(t);
    reg.load_package(pkg).unwrap();
    reg
}

fn import(reg: &Registry, file: &Path, options: Option<&str>) -> bw_plugin_host::ImportOutcome {
    let op = OpOptions { plugin_id: Some(ID.into()), options_json: options.map(str::to_string), ..Default::default() };
    reg.import(file, op).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

fn codes(r: &bw_core::FidelityReport, c: Category) -> Vec<&str> {
    r.entries.iter().filter(|e| e.category == c).map(|e| e.code.as_str()).collect()
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() < 1e-12)
}

#[test]
fn bvh_package_conforms() {
    let tmp = Tmp::new("bvh");
    let pkg = bvh_package(&tmp.0);
    let samples = bvh_dir().join("samples");
    let opts = options(&samples);
    let mut reg = Registry::default();
    let r = run(&mut reg, &pkg, &opts);
    println!("{}", r.to_text());
    assert!(r.is_pass(), "{}", r.to_text());
    assert_eq!(r.skipped(), 0, "{}", r.to_text());
    for s in ["arm_chain.bvh", "mini_biped.bvh"] {
        for k in ["import", "golden", "determinism", "roundtrip", "robust.truncated"] {
            assert_pass(&r, &format!("{k}:{s}"));
        }
        // The hierarchy survives export + re-import exactly.
        let rt = &r.get(&format!("roundtrip:{s}")).unwrap().details[0];
        assert!(rt.ends_with(": lossless"), "{rt}");
    }
    for id in ["options.import", "options.export", "robust.empty", "robust.random", "robust.export_empty", "cancel.import", "cancel.export"] {
        assert_pass(&r, id);
    }
    assert!(r.get("options.export").unwrap().details[0].contains("\"frame_time\""));
    assert!(r.get("robust.export_empty").unwrap().details[0].contains("BVH_NO_SKELETON"));
    let expected_order = [
        "manifest", "load", "options.import", "options.export",
        "import:arm_chain.bvh", "golden:arm_chain.bvh", "determinism:arm_chain.bvh", "roundtrip:arm_chain.bvh", "robust.truncated:arm_chain.bvh",
        "import:mini_biped.bvh", "golden:mini_biped.bvh", "determinism:mini_biped.bvh", "roundtrip:mini_biped.bvh", "robust.truncated:mini_biped.bvh",
        "robust.empty", "robust.random", "cancel.import", "cancel.export", "robust.export_empty",
    ];
    assert_eq!(ids(&r), expected_order);
    assert_portable(&r, &[&pkg, &samples]);
    let again = run(&mut reg, &pkg, &opts);
    assert_eq!(again.to_json_string(), r.to_json_string());
}

#[test]
fn bvh_hierarchy_maps_to_bones() {
    let tmp = Tmp::new("bvh_map");
    let pkg = bvh_package(&tmp.0);
    let reg = registry(&pkg);
    let o = import(&reg, &bvh_dir().join("samples/mini_biped.bvh"), None);
    let s = &o.scene;
    assert_eq!(s.skeletons.len(), 1);
    let sk = &s.skeletons[0];
    assert_eq!(sk.name, "Hips");
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["Hips", "Spine", "Head", "LeftArm", "RightArm", "LeftUpLeg", "LeftLeg", "RightUpLeg", "RightLeg"]);
    let parents: Vec<i32> = sk.bones.iter().map(|b| b.parent_index).collect();
    assert_eq!(parents, [-1, 0, 1, 1, 1, 0, 5, 0, 7]);
    assert_eq!(sk.root_count, 1);
    for (i, b) in sk.bones.iter().enumerate() {
        assert_eq!(b.id as usize, i);
        assert_eq!(b.rest_local, b.bind_local);
        assert_eq!(b.rest_local.r, QUAT_IDENTITY);
        assert_eq!(b.rest_local.s, [1.0; 3]);
        assert!(b.deform && b.roll == 0.0);
    }
    // OFFSET x scale (default 0.01: centimetres -> metres).
    let t = |i: usize| sk.bones[i].rest_local.t;
    assert!(close(t(0), [0.0, 0.95, 0.0]), "{:?}", t(0));
    assert!(close(t(2), [0.0, 0.45, 0.02]), "{:?}", t(2));
    assert!(close(t(4), [-0.18, 0.38, 0.0]), "{:?}", t(4));
    assert!(close(t(6), [0.0, -0.43, 0.005]), "{:?}", t(6));
    // Length: to the first child, else to the End Site.
    let len = |i: usize| sk.bones[i].length;
    assert!((len(0) - 0.12).abs() < 1e-12, "Hips -> Spine");
    assert!((len(1) - (0.45f64 * 0.45 + 0.02 * 0.02).sqrt()).abs() < 1e-12, "Spine -> Head");
    assert!((len(3) - 0.55).abs() < 1e-12, "LeftArm -> End Site");
    assert!((len(6) - (0.45f64 * 0.45 + 0.015 * 0.015).sqrt()).abs() < 1e-12);

    let md = &s.source_metadata;
    assert_eq!(md.format.as_deref(), Some("bvh"));
    assert_eq!(md.source_up_axis, Some(bw_math::UpAxis::Y));
    assert_eq!(md.source_unit_scale_meters, Some(0.01));
    // CHANNELS and End Sites are kept in the extension bag.
    let joints = &s.extensions.data["bvh:joints"];
    assert_eq!(joints.as_array().unwrap().len(), 9);
    assert_eq!(joints[0]["channels"].as_array().unwrap().len(), 6);
    assert_eq!(joints[1]["end_site"], serde_json::Value::Null);
    assert_eq!(joints[2]["end_site"], serde_json::json!([0, 0.2, 0]));

    // MOTION with real data is reported as dropped, never silently.
    assert_eq!(codes(&o.report, Category::Dropped), ["BVH_MOTION_DROPPED"]);
    let m = o.report.entries.iter().find(|e| e.code == "BVH_MOTION_DROPPED").unwrap();
    assert!(m.message.contains("3 MOTION frame(s)") && m.message.contains("0.04"), "{}", m.message);
    assert!(codes(&o.report, Category::Read).contains(&"BVH_UNITS_ASSUMED"));
    assert!(codes(&o.report, Category::Error).is_empty());

    // A rest-only MOTION is not data loss.
    let o = import(&reg, &bvh_dir().join("samples/arm_chain.bvh"), None);
    assert!(codes(&o.report, Category::Dropped).is_empty());
    assert!(codes(&o.report, Category::Read).contains(&"BVH_MOTION_REST_ONLY"));
}

#[test]
fn scale_option_and_bad_files() {
    let tmp = Tmp::new("bvh_opts");
    let pkg = bvh_package(&tmp.0);
    let reg = registry(&pkg);
    let o = import(&reg, &bvh_dir().join("samples/arm_chain.bvh"), Some(r#"{"scale": 1}"#));
    let sk = &o.scene.skeletons[0];
    assert_eq!(sk.bones[0].rest_local.t, [0.0, 150.0, 0.0]);
    assert_eq!(sk.bones[2].length, 8.0);
    assert_eq!(o.scene.source_metadata.source_unit_scale_meters, Some(1.0));
    // Out-of-schema options are refused by the host.
    let op = OpOptions { plugin_id: Some(ID.into()), options_json: Some(r#"{"scale": -1}"#.into()), ..Default::default() };
    assert!(matches!(reg.import(&bvh_dir().join("samples/arm_chain.bvh"), op), Err(bw_plugin_host::HostError::Options(_))));

    let cases = [
        ("no_hierarchy.bvh", "ROOT a { OFFSET 0 0 0 }", "BVH_NOT_BVH"),
        ("unclosed.bvh", "HIERARCHY\nROOT a\n{\n OFFSET 0 0 0\n", "BVH_TRUNCATED"),
        ("bad_channel.bvh", "HIERARCHY\nROOT a\n{\n OFFSET 0 0 0\n CHANNELS 1 Qrotation\n}\n", "BVH_BAD_CHANNELS"),
        ("short_motion.bvh", "HIERARCHY\nROOT a\n{\n OFFSET 0 0 0\n CHANNELS 1 Xrotation\n}\nMOTION\nFrames: 3\nFrame Time: 0.1\n1 2\n", "BVH_TRUNCATED"),
    ];
    for (name, text, code) in cases {
        let p = tmp.0.join(name);
        std::fs::write(&p, text).unwrap();
        let op = OpOptions { plugin_id: Some(ID.into()), ..Default::default() };
        match reg.import(&p, op) {
            Err(bw_plugin_host::HostError::Plugin { code: c, report, .. }) => {
                assert_eq!(bw_plugin_host::code_name(c), "RIG_ERR_FORMAT", "{name}");
                assert_eq!(codes(&report, Category::Error), [code], "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    // Invalid UTF-8 in a name: imported, reported as converted.
    let p = tmp.0.join("latin1.bvh");
    std::fs::write(&p, b"HIERARCHY\nROOT H\xFCfte\n{\n OFFSET 0 0 0\n}\n").unwrap();
    let o = import(&reg, &p, None);
    assert_eq!(o.scene.skeletons[0].bones[0].name, "H\u{FFFD}fte");
    assert!(codes(&o.report, Category::Converted).contains(&"BVH_TEXT_LOSSY"));
    assert!(codes(&o.report, Category::Read).contains(&"BVH_NO_MOTION"));
}

/// A scene that did not come from BVH: rotated rest frames, a bind pose,
/// a spaced name, no `bvh:joints`. Export bakes and reports all of it.
#[test]
fn export_of_a_foreign_skeleton_is_reported() {
    let tmp = Tmp::new("bvh_export");
    let pkg = bvh_package(&tmp.0);
    let reg = registry(&pkg);
    let mut scene = IrScene::default();
    let q = quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
    let root = bw_ir::IrBone::new(0, -1, "root bone", Trs { t: [0.0, 1.0, 0.0], r: q, s: [1.0; 3] }, 0.5);
    let mut tip = bw_ir::IrBone::new(1, 0, "tip", Trs { t: [0.0, 0.5, 0.0], r: QUAT_IDENTITY, s: [1.0; 3] }, 0.25);
    tip.bind_local.t = [0.0, 0.4, 0.0];
    scene.skeletons.push(bw_ir::IrSkeleton { id: 0, name: "Rig".into(), bones: vec![root, tip], root_count: 1 });

    let out = tmp.0.join("foreign.bvh");
    let op = OpOptions { plugin_id: Some(ID.into()), ..Default::default() };
    let e = reg.export(&scene, &out, op).unwrap();
    for (cat, code) in [
        (Category::Approximated, "BVH_REST_ROTATIONS_BAKED"),
        (Category::Dropped, "BVH_BIND_POSE_DROPPED"),
        (Category::Converted, "BVH_NAMES_SANITIZED"),
        (Category::Converted, "BVH_LAYOUT_DEFAULTED"),
        (Category::Dropped, "BVH_SKELETON_NAME_DROPPED"),
    ] {
        assert!(codes(&e.report, cat).contains(&code), "{code} missing:\n{}", e.report.to_text());
    }
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.starts_with("HIERARCHY\nROOT root_bone\n"), "{text}");
    assert!(text.contains("MOTION\nFrames: 1\nFrame Time: 0.0333333\n0 0 0 0 0 0 0 0 0\n"), "{text}");

    // Re-import: world head positions are kept (the rotation is baked into
    // the child's offset), the End Site sits at the rotated tail.
    let o = import(&reg, &out, None);
    let b = &o.scene.skeletons[0].bones;
    assert_eq!(b[0].name, "root_bone");
    assert!(close(b[0].rest_local.t, [0.0, 1.0, 0.0]));
    assert!(close(b[1].rest_local.t, [-0.5, 0.0, 0.0]), "{:?}", b[1].rest_local.t);
    let end = &o.scene.extensions.data["bvh:joints"][1]["end_site"];
    let end: Vec<f64> = end.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!(close([end[0], end[1], end[2]], [-0.25, 0.0, 0.0]), "{end:?}");

    // Nothing exportable: blocked by pre-flight with a clear code.
    let op = OpOptions { plugin_id: Some(ID.into()), ..Default::default() };
    match reg.export(&IrScene::default(), &tmp.0.join("none.bvh"), op) {
        Err(bw_plugin_host::HostError::ExportBlocked { report }) => assert!(codes(&report, Category::Error).contains(&"BVH_NO_SKELETON")),
        other => panic!("{other:?}"),
    }
}
