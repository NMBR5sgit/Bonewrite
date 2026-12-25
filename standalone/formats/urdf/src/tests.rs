//! Crate tests: parsing defaults, frames, package resolution, the joint
//! mapping and IR Ã¢â€ â€™ URDF/SDF Ã¢â€ â€™ IR round trips through the plugin host.

use crate::model::*;
use crate::read::{Tally, candidates, normalize};
use crate::xml;
use bw_ir::IrScene;
use bw_math::{IDENTITY, mat4_inverse, mat4_max_abs_diff, mat4_mul};
use bw_plugin_host::{OpOptions, Registry};
use serde_json::Value as J;
use std::path::{Path, PathBuf};

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn tmp(tag: &str) -> Tmp {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("bw_urdf_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}

fn registry() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(crate::ENTRY).unwrap();
    r
}

fn parse_urdf(text: &str) -> (Result<Robot, (&'static str, String)>, Vec<&'static str>) {
    let d = xml::parse(text, &xml::LIMITS).unwrap();
    let mut t = Tally::default();
    let r = crate::urdf::read(&d, &mut t);
    (r, t.codes())
}

fn import(path: &Path, options: &str) -> bw_plugin_host::ImportOutcome {
    let opts = OpOptions { options_json: Some(options.to_string()), ..OpOptions::default() };
    registry().import(path, opts).unwrap()
}

fn codes(report: &bw_core::FidelityReport) -> Vec<String> {
    report.entries.iter().map(|e| e.code.clone()).collect()
}

fn rig(scene: &IrScene) -> J {
    serde_json::to_value(&scene.rig).unwrap()
}

#[test]
fn urdf_defaults_and_missing_origins() {
    let (r, c) = parse_urdf(
        r#"<robot name="r"><link name="a"/><link name="b"><visual><geometry><mesh filename="m.stl"/></geometry></visual></link>
           <joint name="j" type="revolute"><parent link="a"/><child link="b"/></joint></robot>"#,
    );
    let r = r.unwrap();
    let j = &r.joints[0];
    assert_eq!(j.origin, IDENTITY, "missing <origin> is identity");
    assert_eq!(j.axis, [1.0, 0.0, 0.0], "missing <axis> is 1 0 0");
    assert!(j.limit.is_none());
    assert!(c.contains(&"URDF_LIMIT_MISSING"), "{c:?}");
    assert_eq!(r.links[1].visuals[0].geometry, Geometry::Mesh { filename: "m.stl".into(), scale: [1.0; 3] });
    assert_eq!(r.links[1].visuals[0].origin, IDENTITY);
    // Partial origin: rpy defaults to zero.
    let (r, _) = parse_urdf(
        r#"<robot name="r"><link name="a"/><link name="b"/><joint name="j" type="fixed"><origin xyz="1 2 3"/><parent link="a"/><child link="b"/></joint></robot>"#,
    );
    assert_eq!(r.unwrap().joints[0].origin, pose([1.0, 2.0, 3.0], [0.0; 3]));
    // Limits: lower/upper default 0; Ã‚Â±1e16 means unlimited.
    let (r, _) = parse_urdf(
        r#"<robot name="r"><link name="a"/><link name="b"/><joint name="j" type="prismatic"><parent link="a"/><child link="b"/><limit effort="1" velocity="2" lower="-1e16" upper="1e16"/></joint></robot>"#,
    );
    let l = r.unwrap().joints[0].limit.unwrap();
    assert!(l.lower.is_infinite() && l.upper.is_infinite() && l.effort == 1.0 && l.velocity == 2.0);
}

#[test]
fn xacro_and_non_robot_are_rejected() {
    let (r, _) = parse_urdf(r#"<robot name="r" xmlns:xacro="http://www.ros.org/wiki/xacro"><xacro:property name="w" value="1"/><link name="a"/></robot>"#);
    assert_eq!(r.unwrap_err().0, "URDF_XACRO_UNSUPPORTED");
    let (r, _) = parse_urdf("<model/>");
    assert_eq!(r.unwrap_err().0, "URDF_NOT_ROBOT");
}

#[test]
fn package_uris_resolve_against_paths_and_ancestors() {
    let c = candidates("package://pkg/meshes/m.stl", "/w/ws/src/pkg/urdf", &["../..".into()]).unwrap();
    assert_eq!(c[0], "/w/ws/src/pkg/meshes/m.stl", "package_paths entry holding the package folder");
    assert!(c.contains(&"/w/ws/src/pkg/meshes/m.stl".to_string()));
    assert!(c.iter().any(|p| p == "/w/ws/src/pkg/urdf/pkg/meshes/m.stl"), "the file's own folder");
    let c = candidates("meshes/m.stl", "C:\\r\\urdf", &[]).unwrap();
    assert_eq!(c, vec!["C:\\r\\urdf\\meshes\\m.stl".to_string()]);
    assert_eq!(candidates("file:///abs/m.stl", "/x", &[]).unwrap(), vec!["/abs/m.stl".to_string()]);
    assert!(candidates("https://example.com/m.stl", "/x", &[]).is_err());
    assert!(candidates("package://pkg", "/x", &[]).is_err());
    assert_eq!(normalize("/a/./b/../c", '/'), "/a/c");
}

#[test]
fn package_mesh_loads_from_below_the_file_and_unresolved_is_reported() {
    let t = tmp("pkg");
    let root = t.0.join("ws");
    std::fs::create_dir_all(root.join("my_pkg/meshes")).unwrap();
    std::fs::create_dir_all(root.join("my_pkg/urdf")).unwrap();
    // A one-triangle ASCII STL in the link frame (Z-up).
    std::fs::write(
        root.join("my_pkg/meshes/tri.stl"),
        "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n",
    )
    .unwrap();
    let urdf = r#"<robot name="p"><link name="a"><visual><geometry><mesh filename="package://my_pkg/meshes/tri.stl"/></geometry></visual>
        <visual><geometry><mesh filename="package://other/missing.stl"/></geometry></visual></link></robot>"#;
    // The description at the workspace root: the package is a subfolder.
    std::fs::write(root.join("robot.urdf"), urdf).unwrap();
    let out = import(&root.join("robot.urdf"), "{}");
    assert_eq!(out.scene.meshes.len(), 1, "only the resolved mesh is imported, no placeholder");
    let p = &out.scene.meshes[0].positions;
    // (x, y, z) Z-up Ã¢â€ â€™ (x, z, -y) Y-up.
    assert!(p.iter().any(|v| (v[0] - 1.0).abs() < 1e-6 && v[1].abs() < 1e-6));
    assert!(p.iter().any(|v| v[0].abs() < 1e-6 && (v[2] + 1.0).abs() < 1e-6), "{p:?}");
    let c = codes(&out.report);
    assert!(c.iter().any(|c| c == "URDF_MESH_UNRESOLVED"), "{c:?}");
    assert!(!c.iter().any(|c| c == "STL_UNITS_ASSUMED"), "{c:?}");
    // From inside the package, with package_paths pointing at the package's parent.
    std::fs::write(root.join("my_pkg/urdf/robot.urdf"), urdf).unwrap();
    let out = import(&root.join("my_pkg/urdf/robot.urdf"), r#"{"package_paths":["."]}"#);
    assert_eq!(out.scene.meshes.len(), 0, "the package root is above the file's folder: not readable");
    let msg: Vec<&str> = out.report.entries.iter().filter(|e| e.code == "URDF_MESH_UNRESOLVED").map(|e| e.message.as_str()).collect();
    assert!(msg.iter().any(|m| m.contains("outside that folder")), "{msg:?}");
}

#[test]
fn arm_fixture_maps_joints_limits_and_frames() {
    let out = import(&fixture("arm_2link.urdf"), "{}");
    let s = &out.scene;
    assert_eq!(s.skeletons.len(), 1);
    let names: Vec<&str> = s.skeletons[0].bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["base", "upper_arm", "forearm", "tool"]);
    assert_eq!(s.meshes.len(), 4);
    let rj = rig(s);
    let cons = rj["constraints"].as_array().unwrap();
    let kinds: Vec<&str> = cons.iter().map(|c| c["kind"]["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["hinge", "hinge", "fixed"], "{rj}");
    // Shoulder: axis 0 1 0 (Z-up) Ã¢â€ â€™ 0 0 -1 (Y-up), limits Ã‚Â±1.57.
    let k = &cons[0]["kind"];
    let axis: Vec<f64> = k["axis"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!((axis[2] + 1.0).abs() < 1e-12 && axis[0].abs() < 1e-12, "{axis:?}");
    assert_eq!(k["limits"]["min"].as_f64(), Some(-1.57));
    // Rest transforms: elbow origin xyz 0 0 0.4 rpy 0.3 0 0, converted.
    let elbow = &s.skeletons[0].bones[2];
    let m = elbow.rest_local.to_mat4();
    assert!(mat4_max_abs_diff(&m, &to_canon(&pose([0.0, 0.0, 0.4], [0.3, 0.0, 0.0]))) < 1e-9);
    let c = codes(&out.report);
    for want in ["URDF_COLLISIONS_KEPT", "URDF_INERTIALS_KEPT", "URDF_ELEMENTS_KEPT", "URDF_AXES_CONVERTED"] {
        assert!(c.iter().any(|c| c == want), "{want} missing in {c:?}");
    }
}

#[test]
fn rover_fixture_mimic_becomes_driver_and_prismatic_slider() {
    let out = import(&fixture("rover_4wheel.urdf"), "{}");
    let rj = rig(&out.scene);
    let cons = rj["constraints"].as_array().unwrap();
    let kinds: Vec<&str> = cons.iter().map(|c| c["kind"]["type"].as_str().unwrap()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "driver").count(), 2, "{kinds:?}");
    assert!(kinds.contains(&"slider"));
    let d = cons.iter().find(|c| c["kind"]["type"] == "driver").unwrap();
    assert_eq!(d["kind"]["ratio"].as_f64(), Some(1.0));
    assert_eq!(d["kind"]["channel"], "rotate_z");
}

/// Import, export to `ext`, import again: the scenes match.
fn round_trip(src: &Path, ext: &str) -> (IrScene, IrScene, Vec<String>, String) {
    let t = tmp(&format!("rt_{ext}_{}", src.file_stem().unwrap().to_string_lossy()));
    let reg = registry();
    let a = reg.import(src, OpOptions::default()).unwrap();
    let out = t.0.join(format!("out.{ext}"));
    let e = reg.export(&a.scene, &out, OpOptions::default()).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    let b = reg.import(&out, OpOptions::default()).unwrap();
    (a.scene, b.scene, codes(&e.report), text)
}

fn same_rig(a: &IrScene, b: &IrScene) {
    assert_eq!(a.skeletons.len(), b.skeletons.len());
    for (sa, sb) in a.skeletons.iter().zip(&b.skeletons) {
        assert_eq!(sa.bones.len(), sb.bones.len());
        for (x, y) in sa.bones.iter().zip(&sb.bones) {
            assert_eq!(x.name, y.name);
            assert!(mat4_max_abs_diff(&x.rest_local.to_mat4(), &y.rest_local.to_mat4()) < 1e-9, "{}", x.name);
        }
    }
    assert_eq!(rig(a)["constraints"], rig(b)["constraints"]);
    assert_eq!(a.meshes.len(), b.meshes.len());
    for (x, y) in a.meshes.iter().zip(&b.meshes) {
        assert_eq!(x.name, y.name);
        assert_eq!(x.positions, y.positions, "{}", x.name);
    }
}

#[test]
fn urdf_fixtures_round_trip_through_urdf() {
    for f in ["arm_2link.urdf", "rover_4wheel.urdf"] {
        let (a, b, c, text) = round_trip(&fixture(f), "urdf");
        same_rig(&a, &b);
        let d = bw_roundtrip::diff_scenes(&a, &b, &bw_roundtrip::DiffOptions::default());
        assert!(d.is_empty(), "{f}: lossless round trip\n{d:#?}\n{c:?}\n{text}");
    }
}

#[test]
fn sdf_fixture_round_trips_through_sdf_and_urdf() {
    let (a, b, c, text) = round_trip(&fixture("pendulum.sdf"), "sdf");
    same_rig(&a, &b);
    let d = bw_roundtrip::diff_scenes(&a, &b, &bw_roundtrip::DiffOptions::default());
    assert!(d.is_empty(), "lossless SDF round trip\n{d:#?}\n{c:?}\n{text}");
    let (a, b, c, _) = round_trip(&fixture("pendulum.sdf"), "urdf");
    assert_eq!(a.meshes.len(), b.meshes.len());
    assert!(c.iter().any(|c| c == "URDF_PRIMITIVE_AS_MESH"), "capsule Ã¢â€ â€™ OBJ: {c:?}");
    assert!(c.iter().any(|c| c == "URDF_ROOT_JOINT_DROPPED"), "world joint: {c:?}");
}

#[test]
fn sdf_frames_relative_to_and_joint_axes() {
    let out = import(&fixture("pendulum.sdf"), "{}");
    let bones = &out.scene.skeletons[0].bones;
    let names: Vec<&str> = bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["post", "arm1", "arm2"]);
    // arm2 is posed relative to arm1: 0 0.05 -0.4 from it.
    let m = bones[2].rest_local.to_mat4();
    assert!(mat4_max_abs_diff(&m, &to_canon(&pose([0.0, 0.05, -0.4], [0.0; 3]))) < 1e-9);
    let rj = rig(&out.scene);
    let cons = rj["constraints"].as_array().unwrap();
    // hinge1 limits Ã‚Â±1e16 Ã¢â€ â€™ unlimited.
    let h1 = cons.iter().find(|c| c["name"] == "hinge1").unwrap();
    assert!(h1["kind"]["limits"].is_null());
    let h2 = cons.iter().find(|c| c["name"] == "hinge2").unwrap();
    assert_eq!(h2["kind"]["limits"]["max"].as_f64(), Some(2.0));
    assert_eq!(h2["properties"]["urdf:effort"].as_f64(), Some(5.0));
}

#[test]
fn ir_to_urdf_to_ir_keeps_joints_limits_and_transforms() {
    let (a, b, _, text) = round_trip(&fixture("arm_2link.urdf"), "urdf");
    assert!(text.contains("<joint name=\"shoulder\" type=\"revolute\">"), "{text}");
    assert!(text.contains("<limit lower=\"-1.57\" upper=\"1.57\" effort=\"30\" velocity=\"1.5\"/>"), "{text}");
    assert!(text.contains("<transmission"), "extra XML written back");
    // FK: world rest of the tool bone is the same.
    let world = |s: &IrScene| {
        let bs = &s.skeletons[0].bones;
        let mut w = IDENTITY;
        for b in bs {
            w = mat4_mul(&w, &b.rest_local.to_mat4());
        }
        w
    };
    assert!(mat4_max_abs_diff(&world(&a), &world(&b)) < 1e-9);
    assert!(mat4_inverse(&world(&a)).is_some());
}

#[test]
fn unsupported_joints_are_kept_and_reported() {
    let t = tmp("joints");
    let p = t.0.join("r.urdf");
    std::fs::write(
        &p,
        r#"<robot name="r"><link name="a"/><link name="b"/><link name="c"/>
           <joint name="f" type="floating"><parent link="a"/><child link="b"/></joint>
           <joint name="p" type="planar"><parent link="b"/><child link="c"/><axis xyz="0 0 1"/></joint></robot>"#,
    )
    .unwrap();
    let out = import(&p, "{}");
    assert!(codes(&out.report).iter().any(|c| c == "URDF_JOINT_UNMAPPED"));
    let rj = rig(&out.scene);
    assert!(rj["constraints"].as_array().unwrap().is_empty());
    let ext = &out.scene.skeletons[0].bones[2].extensions;
    let j = serde_json::to_value(ext).unwrap();
    assert_eq!(j["urdf:joint"]["type"], "planar", "{j}");
    // Written back as the same joint types.
    let o = t.0.join("o.urdf");
    registry().export(&out.scene, &o, OpOptions::default()).unwrap();
    let text = std::fs::read_to_string(&o).unwrap();
    assert!(text.contains("type=\"floating\"") && text.contains("type=\"planar\""), "{text}");
}

#[test]
fn export_reports_dropped_skinning_and_animation() {
    let t = tmp("skin");
    let glb = fixture("skinned_blend6.glb");
    if !glb.is_file() {
        return;
    }
    let mut reg = registry();
    reg.register_builtin(fmt_gltf::ENTRY).unwrap();
    let scene = reg.import(&glb, OpOptions::default()).unwrap().scene;
    for ext in ["urdf", "sdf"] {
        let o = t.0.join(format!("o.{ext}"));
        let e = reg.export(&scene, &o, OpOptions::default()).unwrap();
        let c = codes(&e.report);
        assert!(c.iter().any(|c| c == "URDF_SKINNING_DROPPED"), "{c:?}");
        assert!(c.iter().any(|c| c == "URDF_MORPHS_DROPPED" || c == "URDF_ANIMATION_DROPPED"), "{c:?}");
        // Every written visual re-imports (the OBJ files are siblings).
        let back = reg.import(&o, OpOptions::default()).unwrap();
        assert!(!back.scene.meshes.is_empty());
        let diff = bw_roundtrip::diff_scenes(&scene, &back.scene, &bw_roundtrip::DiffOptions::default());
        assert!(!diff.is_empty(), "a skinned glTF cannot be lossless");
    }
}
