//! Export tests (ADR-0064): PMX and VMD round trips through the plugin
//! host (IR → file → IR), byte-identical re-export, options, report
//! entries and the encoder's choices (version, encoding, index sizes).

use crate::model::{Deform, Format, MorphData};
use crate::write::{Issues, Opts, parse_opts};
use bw_core::report::FidelityReport;
use bw_ir::IrScene;
use bw_math::{IDENTITY, Mat4, mat4_max_abs_diff, mat4_mul, mat4_transform_point};
use bw_plugin_host::{HostError, OpOptions, Registry};
use bw_roundtrip::{DiffOptions, diff_scenes};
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
    let p = std::env::temp_dir().join(format!("bw_pmxw_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Tmp(p)
}
fn samples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/conformance/tests/samples/pmx")
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures").join(name)
}
/// The samples in a scratch folder, so exports and re-imports sit next to them.
fn copy_samples(dir: &Path) {
    std::fs::create_dir_all(dir.join("tex")).unwrap();
    for f in ["rig.pmx", "legacy.pmd", "walk.vmd", "tex/skin.png"] {
        std::fs::copy(samples().join(f), dir.join(f)).unwrap();
    }
}
fn registry() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(crate::ENTRY).unwrap();
    r.register_builtin(fmt_gltf::ENTRY).unwrap();
    r.register_builtin(fmt_fbx::ENTRY).unwrap();
    r
}
fn opts(json: Option<&str>) -> OpOptions {
    OpOptions { options_json: json.map(str::to_string), ..OpOptions::default() }
}
fn codes(r: &FidelityReport) -> Vec<String> {
    r.entries.iter().map(|e| e.code.clone()).collect()
}
fn has(r: &FidelityReport, code: &str) -> bool {
    r.entries.iter().any(|e| e.code == code)
}
fn import(reg: &Registry, p: &Path, o: Option<&str>) -> IrScene {
    reg.import(p, opts(o)).unwrap_or_else(|e| panic!("import {}: {e}", p.display())).scene
}
/// Export `scene` to `out` and return the report.
fn export(reg: &Registry, scene: &IrScene, out: &Path, o: Option<&str>) -> FidelityReport {
    reg.export(scene, out, opts(o)).unwrap_or_else(|e| panic!("export {}: {e}", out.display())).report
}
/// Every difference lies below one of `allowed` (path prefixes).
fn only_diffs(a: &IrScene, b: &IrScene, allowed: &[&str]) {
    let d = diff_scenes(a, b, &DiffOptions::default());
    let bad: Vec<String> =
        d.iter().filter(|x| !allowed.iter().any(|p| x.path.starts_with(p))).map(|x| format!("{} {:?}: {} -> {}", x.path, x.kind, x.left, x.right)).collect();
    assert!(bad.is_empty(), "unexpected differences:\n{}", bad.join("\n"));
}

fn node_world(s: &IrScene, i: usize) -> Mat4 {
    let n = &s.nodes[i];
    let local = n.local.to_mat4();
    match n.parent.and_then(|p| s.nodes.iter().position(|x| x.id == p)) {
        Some(p) if p != i => mat4_mul(&node_world(s, p), &local),
        _ => local,
    }
}
/// Rest-pose world head of every bone of skeleton 0, by name.
fn bone_heads(s: &IrScene) -> Vec<(String, [f64; 3])> {
    let sk = &s.skeletons[0];
    let nw = s.nodes.iter().position(|n| n.skeleton == Some(sk.id)).map_or(IDENTITY, |i| node_world(s, i));
    let mut w: Vec<Mat4> = vec![IDENTITY; sk.bones.len()];
    let mut out = vec![];
    for (i, b) in sk.bones.iter().enumerate() {
        let local = b.rest_local.to_mat4();
        w[i] = match usize::try_from(b.parent_index).ok().filter(|&p| p < i) {
            Some(p) => mat4_mul(&w[p], &local),
            None => mat4_mul(&nw, &local),
        };
        out.push((b.name.clone(), [w[i][12], w[i][13], w[i][14]]));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
/// World heads of the bones of the first skeleton posed by `clip` at `t`, by name.
fn posed_heads(s: &IrScene, clip: &bw_ir::IrAnimationClip, t: f32) -> Vec<(String, [f64; 3])> {
    let sample = bw_rig_engine::sample_clip(s, clip, t);
    let sk = &s.skeletons[0];
    let nodes = bw_rig_engine::node_world_matrices(s);
    let nw = s.nodes.iter().position(|n| n.skeleton == Some(sk.id)).map_or(IDENTITY, |i| nodes[i]);
    sample.pose.skeletons[0]
        .world(sk)
        .iter()
        .zip(&sk.bones)
        .map(|(w, b)| {
            let m = mat4_mul(&nw, w);
            (b.name.clone(), [m[12], m[13], m[14]])
        })
        .collect()
}
/// World positions of every mesh vertex, meshes in order.
fn world_vertices(s: &IrScene) -> Vec<[f64; 3]> {
    let mut out = vec![];
    for m in &s.meshes {
        let nw = s.nodes.iter().position(|n| n.mesh == Some(m.id)).map_or(IDENTITY, |i| node_world(s, i));
        out.extend(m.positions.iter().map(|p| mat4_transform_point(&nw, p.map(f64::from))));
    }
    out
}
fn close3(a: &[[f64; 3]], b: &[[f64; 3]], tol: f64) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (0..3).all(|k| (x[k] - y[k]).abs() <= tol))
}
fn parse_pmx(p: &Path) -> crate::model::Model {
    crate::pmx::parse(&std::fs::read(p).unwrap()).unwrap()
}

// ------------------------------------------------------------------ PMX

#[test]
fn rig_pmx_round_trips() {
    let reg = registry();
    let t = tmp("rig");
    copy_samples(&t.0);
    let a = import(&reg, &t.0.join("rig.pmx"), None);
    let out = t.0.join("out").join("rig.pmx");
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let r = export(&reg, &a, &out, None);
    // PMX 2.0 by default: the 2.1 data of the sample is reported, not written.
    for c in [
        "PMX_PMX21_FEATURE_DROPPED",
        "PMX_TEXTURE_PATH_FLATTENED",
        "PMX_TEXTURE_REFERENCE_KEPT",
        "PMX_SDEF_RESTORED",
        "PMX_PHYSICS_RESTORED",
        "PMX_MORPH_RECORD_RESTORED",
    ] {
        assert!(has(&r, c), "{c} missing: {:?}", codes(&r));
    }
    assert!(!has(&r, "PMX_EXPRESSION_REBUILT"), "an unedited import keeps its morph records: {:?}", codes(&r));
    assert!(t.0.join("out").join("skin.png").is_file(), "the base texture is written next to the .pmx");
    let m = parse_pmx(&out);
    assert_eq!((m.version, m.encoding), (2.0, "utf-16le"));
    let src = parse_pmx(&t.0.join("rig.pmx"));
    assert_eq!(m.bones.iter().map(|b| &b.name).collect::<Vec<_>>(), src.bones.iter().map(|b| &b.name).collect::<Vec<_>>(), "source bone names and order");
    assert_eq!(m.vertices.len(), src.vertices.len());
    assert_eq!(m.index_sizes[0], 1, "the smallest vertex index size");
    assert!(m.morphs.iter().all(|x| x.kind != 9 && x.kind != 10) && m.soft_bodies.is_empty());
    assert!(m.vertices.iter().all(|v| !matches!(v.deform, Deform::Qdef(..))));
    let b = import(&reg, &out, None);
    only_diffs(
        &a,
        &b,
        &[
            "extensions.data[\"pmx:model\"].version",
            "extensions.data[\"pmx:model\"].index_sizes",
            "extensions.data[\"pmx:model\"].textures",
            "extensions.data[\"pmx:materials\"][0].texture.path",
            "extensions.data[\"pmx:morphs\"]",
            "extensions.data[\"pmx:qdef\"]",
            "extensions.data[\"pmx:soft_bodies\"]",
            "images[0].uri",
        ],
    );
}

#[test]
fn allow_pmx21_keeps_the_21_data() {
    let reg = registry();
    let t = tmp("rig21");
    copy_samples(&t.0);
    let a = import(&reg, &t.0.join("rig.pmx"), None);
    let out = t.0.join("o.pmx");
    let r = export(&reg, &a, &out, Some(r#"{"allow_pmx21":true}"#));
    assert!(!has(&r, "PMX_PMX21_FEATURE_DROPPED"), "{:?}", codes(&r));
    let m = parse_pmx(&out);
    assert!((m.version - 2.1).abs() < 1e-6);
    assert!(m.vertices.iter().any(|v| matches!(v.deform, Deform::Qdef(..))));
    assert!(m.morphs.iter().any(|x| x.kind == 9) && m.morphs.iter().any(|x| x.kind == 10) && m.soft_bodies.len() == 1);
    let b = import(&reg, &out, None);
    only_diffs(
        &a,
        &b,
        &[
            "extensions.data[\"pmx:model\"].index_sizes",
            "extensions.data[\"pmx:model\"].textures",
            "extensions.data[\"pmx:materials\"][0].texture.path",
            "images[0].uri",
        ],
    );
    // Without 2.1 data in the scene the option still writes 2.0.
    let g = import(&reg, &fixture("skinned_blend4.glb"), None);
    export(&reg, &g, &t.0.join("g.pmx"), Some(r#"{"allow_pmx21":true}"#));
    assert_eq!(parse_pmx(&t.0.join("g.pmx")).version, 2.0);
}

#[test]
fn utf8_option_and_scale() {
    let reg = registry();
    let t = tmp("utf8");
    copy_samples(&t.0);
    let a = import(&reg, &t.0.join("rig.pmx"), None);
    let out = t.0.join("o.pmx");
    export(&reg, &a, &out, Some(r#"{"encoding":"utf-8","scale":0.04}"#));
    let (m, src) = (parse_pmx(&out), parse_pmx(&t.0.join("rig.pmx")));
    assert_eq!(m.encoding, "utf-8");
    assert_eq!(m.bones.iter().map(|b| &b.name).collect::<Vec<_>>(), src.bones.iter().map(|b| &b.name).collect::<Vec<_>>());
    // Half the metres per unit: twice the units; physics rescaled with it.
    for (x, y) in m.bones.iter().zip(&src.bones) {
        assert!((0..3).all(|k| (x.pos[k] - 2.0 * y.pos[k]).abs() <= 1e-4), "{:?} vs {:?}", x.pos, y.pos);
    }
    let size = |m: &crate::model::Model| m.rigid_bodies[0]["size"][0].as_f64().unwrap();
    assert!((size(&m) - 2.0 * size(&src)).abs() <= 1e-5);
    // Re-imported at the same scale, the skeleton is where it was.
    let b = import(&reg, &out, Some(r#"{"scale":0.04}"#));
    assert!(bone_heads(&a).iter().zip(bone_heads(&b)).all(|(x, y)| x.0 == y.0 && (0..3).all(|k| (x.1[k] - y.1[k]).abs() <= 1e-6)));
}

#[test]
fn pmd_exports_as_pmx() {
    let reg = registry();
    let t = tmp("pmd");
    copy_samples(&t.0);
    let a = import(&reg, &t.0.join("legacy.pmd"), None);
    let out = t.0.join("o.pmx");
    let r = export(&reg, &a, &out, None);
    assert!(has(&r, "PMX_FROM_PMD") && has(&r, "PMX_PMD_EXTRA_DROPPED"), "{:?}", codes(&r));
    let m = parse_pmx(&out);
    assert_eq!(m.format, Format::Pmx);
    // The PMD edge flag (1 = no outline) is the PMX edge scale 0.
    assert_eq!(m.vertices.iter().map(|v| v.edge).collect::<Vec<_>>(), vec![1.0, 1.0, 0.0, 1.0]);
    assert!(m.bones.iter().any(|b| b.ik.is_some()), "the PMD IK is a PMX IK bone");
    let b = import(&reg, &out, None);
    assert_eq!(bone_heads(&a), bone_heads(&b));
    assert!(close3(&world_vertices(&a), &world_vertices(&b), 1e-6));
    let d = diff_scenes(&a, &b, &DiffOptions::default());
    assert!(
        d.iter().all(|x| x.path.starts_with("extensions") || x.path.starts_with("images[0].uri") || x.path.contains("\"pmx:bone\"].pmd")),
        "{:?}",
        d.iter().map(|x| &x.path).collect::<Vec<_>>()
    );
}

#[test]
fn export_is_byte_identical_after_a_round_trip() {
    let reg = registry();
    let t = tmp("det");
    copy_samples(&t.0);
    let mut inputs = vec![t.0.join("rig.pmx"), t.0.join("legacy.pmd")];
    inputs.extend(
        [
            "skinned_blend4.glb",
            "skinned_blend6_inf8.glb",
            "morph_cube.glb",
            "quadruped_skeleton.glb",
            "robot_arm_hinges.glb",
            "chain_3bone.glb",
            "multiroot_skeleton.glb",
        ]
        .map(fixture),
    );
    for (k, input) in inputs.iter().enumerate() {
        for o in [None, Some(r#"{"allow_pmx21":true,"encoding":"utf-8"}"#)] {
            let a = import(&reg, input, None);
            let (p1, p2) = (t.0.join(format!("d{k}a.pmx")), t.0.join(format!("d{k}b.pmx")));
            let r1 = export(&reg, &a, &p1, o);
            let b = import(&reg, &p1, None);
            let r2 = export(&reg, &b, &p2, o);
            if std::fs::read(&p1).unwrap() != std::fs::read(&p2).unwrap() {
                let (m1, m2) = (parse_pmx(&p1), parse_pmx(&p2));
                let first = m1.vertices.iter().zip(&m2.vertices).find(|(x, y)| x != y);
                let bones = m1.bones.iter().zip(&m2.bones).find(|(x, y)| x != y);
                let morphs = m1.morphs.iter().zip(&m2.morphs).find(|(x, y)| x != y);
                panic!("{}: export(import(export(x))) differs; vertex {first:?}; bone {bones:?}; morph {morphs:?}", input.display());
            }
            // The same scene, the same report.
            let again = export(&reg, &a, &p2, o);
            assert_eq!(again, r1, "{}", input.display());
            let _ = r2;
        }
    }
}

#[test]
fn glb_fixtures_keep_skeleton_mesh_and_morphs() {
    let reg = registry();
    let t = tmp("glb");
    for f in ["skinned_blend4.glb", "skinned_blend6_inf8.glb", "quadruped_skeleton.glb", "robot_arm_hinges.glb", "morph_cube.glb", "multiroot_skeleton.glb"] {
        let a = import(&reg, &fixture(f), None);
        let out = t.0.join(f.replace(".glb", ".pmx"));
        let r = export(&reg, &a, &out, None);
        assert!(r.entries.iter().all(|e| !e.code.is_empty()));
        if !a.animations.is_empty() {
            assert!(has(&r, "PMX_ANIMATION_DROPPED"), "{f}");
        }
        let b = import(&reg, &out, None);
        let n = |s: &IrScene| s.meshes.iter().map(|m| m.positions.len()).sum::<usize>();
        assert_eq!(n(&a), n(&b), "{f}: vertex count");
        let shapes = |s: &IrScene| s.meshes.iter().flat_map(|m| m.blend_shapes.iter().map(|x| x.name.clone())).collect::<Vec<_>>();
        assert_eq!(shapes(&a), shapes(&b), "{f}: blend shapes");
        if a.skeletons.is_empty() {
            assert!(has(&r, "PMX_ROOT_BONE_ADDED"), "{f}");
            assert_eq!(b.skeletons[0].bones.len(), 1);
        } else {
            let (ha, hb) = (bone_heads(&a), bone_heads(&b));
            assert_eq!(ha.iter().map(|x| &x.0).collect::<Vec<_>>(), hb.iter().map(|x| &x.0).collect::<Vec<_>>(), "{f}: bone names");
            for (x, y) in ha.iter().zip(&hb) {
                assert!((0..3).all(|k| (x.1[k] - y.1[k]).abs() <= 1e-5), "{f}: bone {} at {:?} vs {:?}", x.0, x.1, y.1);
            }
        }
        if !has(&r, "PMX_BIND_POSE_BAKED") {
            assert!(close3(&world_vertices(&a), &world_vertices(&b), 1e-5), "{f}: vertex positions");
        }
        if f == "skinned_blend6_inf8.glb" {
            assert!(has(&r, "PMX_INFLUENCES_TRIMMED"), "{:?}", codes(&r));
        }
        if f == "quadruped_skeleton.glb" {
            assert!(has(&r, "PMX_BONE_ORIENTATION_DROPPED"), "{:?}", codes(&r));
        }
    }
}

#[test]
fn empty_scene_exports_an_empty_model() {
    let reg = registry();
    let t = tmp("empty");
    let out = t.0.join("e.pmx");
    let r = export(&reg, &IrScene::default(), &out, None);
    assert!(has(&r, "PMX_EMPTY"), "{:?}", codes(&r));
    let m = parse_pmx(&out);
    assert!(m.vertices.is_empty() && m.bones.is_empty());
    let r = export(&reg, &IrScene::default(), &t.0.join("e.vmd"), None);
    assert!(has(&r, "VMD_EMPTY"), "{:?}", codes(&r));
    assert!(crate::vmd::parse(&std::fs::read(t.0.join("e.vmd")).unwrap()).unwrap().bones.is_empty());
}

#[test]
fn options_are_checked() {
    assert_eq!(parse_opts("{}").unwrap(), Opts::default());
    let o = parse_opts(r#"{"scale":0.1,"encoding":"utf-8","allow_pmx21":true,"skeleton":-1,"clip":2}"#).unwrap();
    assert_eq!(o, Opts { scale: 0.1, utf8: true, allow_pmx21: true, skeleton: None, clip: 2 });
    for bad in [r#"{"scale":0}"#, r#"{"encoding":"latin1"}"#, r#"{"skeleton":-2}"#, r#"{"clip":-1}"#, r#"{"model":"x"}"#, "[]"] {
        assert!(parse_opts(bad).is_err(), "{bad}");
    }
    let reg = registry();
    let t = tmp("opt");
    let g = import(&reg, &fixture("skinned_blend4.glb"), None);
    let e = reg.export(&g, &t.0.join("o.pmx"), opts(Some(r#"{"encoding":"latin1"}"#)));
    assert!(e.is_err());
    // An out-of-range clip fails with an explanation.
    match reg.export(&g, &t.0.join("o.vmd"), opts(Some(r#"{"clip":7}"#))) {
        Err(HostError::Plugin { report, .. }) => assert!(has(&report, "VMD_CLIP_OPTION"), "{:?}", codes(&report)),
        other => panic!("expected a plugin error, got {other:?}"),
    }
    // A missing skeleton index falls back to the first and says so.
    let r = export(&reg, &g, &t.0.join("s.pmx"), Some(r#"{"skeleton":5}"#));
    assert!(has(&r, "PMX_SKELETON_OPTION"));
}

#[test]
fn issues_aggregate_deterministically() {
    let mut t = Issues::default();
    t.add(1, 0, "B", "b");
    t.add(1, 0, "A", "a");
    t.add(1, 0, "A", "a");
    t.count(0, 1, 0, "C", "{n} never");
    t.count(3, 1, 0, "D", "{n} things");
    assert_eq!(t.codes(), ["A", "B", "D"]);
    let mut out = vec![];
    t.emit(|_, _, c, m| out.push(format!("{c}:{m}")));
    assert_eq!(out, ["A:a (2x)", "B:b", "D:3 things"]);
}

/// World positions of every skinned mesh deformed by the rest pose.
fn rest_skinned(s: &IrScene) -> Vec<[f64; 3]> {
    let pose = bw_rig_engine::ScenePose::rest(s);
    let nodes = bw_rig_engine::node_world_matrices(s);
    let mut out = vec![];
    for (i, m) in s.meshes.iter().enumerate() {
        let Some(skin) = &m.skin else { continue };
        let mut d = bw_rig_engine::Deformed::default();
        bw_rig_engine::deform_mesh(s, i, &pose, None, None, &mut d).unwrap();
        let nw = s.nodes.iter().position(|n| n.skeleton == Some(skin.skeleton)).map_or(IDENTITY, |k| nodes[k]);
        out.extend(d.positions.iter().map(|p| mat4_transform_point(&nw, p.map(f64::from))));
    }
    out
}

#[test]
fn fbx_rigs_deform_the_same_at_rest() {
    // Blender FBX rigs: a scaled, rotated armature node and a bind pose
    // other than the rest pose, baked by the exporter.
    let reg = registry();
    let t = tmp("fbx");
    for f in ["chain_3bone.fbx", "snake_16bone.fbx", "skinned_blend4.fbx", "quadruped_skeleton.fbx"] {
        let a = import(&reg, &fixture(f), None);
        let out = t.0.join("f.pmx");
        let r = export(&reg, &a, &out, None);
        let b = import(&reg, &out, None);
        let (wa, wb) = (rest_skinned(&a), rest_skinned(&b));
        assert!(!wa.is_empty(), "{f} is skinned");
        let worst = wa.iter().zip(&wb).map(|(x, y)| (0..3).map(|k| (x[k] - y[k]).abs()).fold(0.0, f64::max)).fold(0.0, f64::max);
        assert!(wa.len() == wb.len() && worst <= 1e-4, "{f}: rest-pose skinned vertices differ by {worst} m ({:?})", codes(&r));
    }
}
// ------------------------------------------------------------------ VMD

#[test]
fn vmd_round_trips_walk() {
    let reg = registry();
    let t = tmp("vmd");
    copy_samples(&t.0);
    for model in [Some(r#"{"model":"rig.pmx"}"#), None] {
        let a = import(&reg, &t.0.join("walk.vmd"), model);
        let out = t.0.join("walk_out.vmd");
        let r = export(&reg, &a, &out, None);
        assert!(has(&r, "VMD_KEYS_RESTORED"), "{:?}", codes(&r));
        let b = import(&reg, &out, model);
        // The clip is named after the file; the key counts are those of the written file.
        only_diffs(
            &a,
            &b,
            &[
                "animations[0].name",
                "extensions.data[\"vmd:motion\"].clip",
                "extensions.data[\"vmd:motion\"].bone_keys",
                "extensions.data[\"vmd:motion\"].morph_keys",
            ],
        );
        let v = crate::vmd::parse(&std::fs::read(&out).unwrap()).unwrap();
        let src = crate::vmd::parse(&std::fs::read(t.0.join("walk.vmd")).unwrap()).unwrap();
        assert_eq!(v.model_name, src.model_name);
        assert_eq!((v.cameras.len(), v.lights.len(), v.shadows.len(), v.iks.len()), (src.cameras.len(), src.lights.len(), src.shadows.len(), src.iks.len()));
        assert!(v.bones.iter().all(|k| k.interp == crate::encode::linear_interp()));
        // Byte-identical after another round trip.
        let out2 = t.0.join("walk_out2.vmd");
        export(&reg, &b, &out2, None);
        assert!(std::fs::read(&out).unwrap() == std::fs::read(&out2).unwrap());
    }
}

#[test]
fn vmd_from_gltf_animation() {
    let reg = registry();
    let t = tmp("vmdg");
    let mut checked = 0usize;
    for f in ["robot_arm_hinges.glb", "quadruped_skeleton.glb", "skinned_blend4.glb"] {
        let a = import(&reg, &fixture(f), None);
        assert!(!a.animations.is_empty(), "{f} has a clip");
        for clip in 0..a.animations.len() {
            let pmx = t.0.join("m.pmx");
            export(&reg, &a, &pmx, None);
            let vmd = t.0.join("m.vmd");
            let o = format!(r#"{{"clip":{clip}}}"#);
            let r = export(&reg, &a, &vmd, Some(&o));
            if a.animations.len() > 1 {
                assert!(has(&r, "VMD_CLIP_DROPPED"));
            }
            assert!(has(&r, "VMD_MODEL_DROPPED"), "{f}: {:?}", codes(&r));
            // Bone keys resolve onto the exported model.
            let b = import(&reg, &vmd, Some(r#"{"model":"m.pmx"}"#));
            let rb = reg.import(&vmd, opts(Some(r#"{"model":"m.pmx"}"#))).unwrap().report;
            assert!(!has(&rb, "VMD_BONE_UNMATCHED"), "{f}: {:?}", codes(&rb));
            assert_eq!(b.animations.len(), 1);
            assert!(!b.animations[0].channels.is_empty(), "{f}");
            // On every whole frame (30 fps) the posed bones agree.
            let r_pmx = reg.export(&a, &pmx, opts(None)).unwrap().report;
            if has(&r_pmx, "PMX_SKELETON_DROPPED") {
                continue;
            }
            let dur = a.animations[clip].channels.iter().filter_map(|c| c.times.last().copied()).fold(0.0f32, f32::max);
            let frames = (dur * 30.0).floor() as usize;
            let (mut worst, mut compared) = (0.0f64, 0usize);
            for k in 0..=frames {
                let tt = k as f32 / 30.0;
                let (pa, pb) = (posed_heads(&a, &a.animations[clip], tt), posed_heads(&b, &b.animations[0], tt));
                for (x, y) in pa.iter().filter_map(|x| pb.iter().find(|y| y.0 == x.0).map(|y| (x, y))) {
                    compared += 1;
                    worst = worst.max((0..3).map(|i| (x.1[i] - y.1[i]).abs()).fold(0.0, f64::max));
                }
            }
            assert!(compared > frames, "{f} clip {clip}: no bones compared");
            assert!(worst <= 1e-4, "{f} clip {clip}: posed bones differ by {worst} m");
            checked += 1;
        }
    }
    assert!(checked >= 2, "only {checked} clip(s) pose-checked");
}

#[test]
fn bind_pose_differing_from_rest_is_baked() {
    // A skin whose inverse bind matrices are not the inverse rest pose: the
    // written vertices are where the rest pose puts them.
    let reg = registry();
    let t = tmp("bind");
    let mut a = import(&reg, &fixture("chain_3bone.glb"), None);
    let skin = a.meshes.iter_mut().find_map(|m| m.skin.as_mut()).expect("chain_3bone.glb is skinned");
    let shift: Mat4 = bw_math::Trs { t: [0.0, 0.1, 0.0], ..bw_math::Trs::IDENTITY }.to_mat4();
    for ibm in &mut skin.inverse_bind_matrices {
        *ibm = mat4_mul(ibm, &shift);
    }
    let out = t.0.join("b.pmx");
    let r = export(&reg, &a, &out, None);
    assert!(has(&r, "PMX_BIND_POSE_BAKED"), "{:?}", codes(&r));
    let b = import(&reg, &out, None);
    let (wa, wb) = (world_vertices(&a), world_vertices(&b));
    // Each vertex moved up by the shift (the rest pose of a bind pose 0.1 m lower).
    assert!(wa.iter().zip(&wb).all(|(x, y)| (y[1] - x[1] - 0.1).abs() <= 1e-5 && (y[0] - x[0]).abs() <= 1e-5), "baked positions");
    let _ = mat4_max_abs_diff;
}

#[test]
fn pmx_export_carries_morph_kinds() {
    let reg = registry();
    let t = tmp("morph");
    copy_samples(&t.0);
    let a = import(&reg, &t.0.join("rig.pmx"), None);
    let out = t.0.join("o.pmx");
    export(&reg, &a, &out, None);
    let m = parse_pmx(&out);
    let kinds: Vec<u8> = m.morphs.iter().map(|x| x.kind).collect();
    assert!(kinds.contains(&0) && kinds.contains(&1) && kinds.contains(&2) && kinds.contains(&3) && kinds.contains(&8), "{kinds:?}");
    assert!(m.morphs.iter().any(|x| matches!(&x.data, MorphData::Group(g) if !g.is_empty())));
}

// ---------------------------------------------------------- cross-check

/// The parser's view of a written file, in the field layout three.js'
/// MMDParser gives (skin weights as it expands them).
fn dump_pmx(m: &crate::model::Model) -> serde_json::Value {
    let skin = |d: &Deform| -> (Vec<i32>, Vec<f32>) {
        match d {
            Deform::Bdef1(b) => (vec![*b], vec![1.0]),
            Deform::Bdef2(b, w) => (b.to_vec(), vec![*w, 1.0 - *w]),
            Deform::Bdef4(b, w) | Deform::Qdef(b, w) => (b.to_vec(), w.to_vec()),
            Deform::Sdef { bones, w, .. } => (bones.to_vec(), vec![*w, 1.0 - *w]),
        }
    };
    serde_json::json!({
        "version": m.version, "encoding": m.encoding,
        "counts": [m.vertices.len(), m.indices.len() / 3, m.textures.len(), m.materials.len(), m.bones.len(), m.morphs.len(), m.display_frames.len(), m.rigid_bodies.len(), m.joints.len()],
        "vertices": m.vertices.iter().map(|v| { let (i, w) = skin(&v.deform); serde_json::json!([v.pos, v.uv, i, w]) }).collect::<Vec<_>>(),
        "faces": m.indices,
        "textures": m.textures,
        "materials": m.materials.iter().map(|x| serde_json::json!([x.name, x.diffuse, x.flags, x.index_count / 3])).collect::<Vec<_>>(),
        "bones": m.bones.iter().map(|b| serde_json::json!([b.name, b.parent, b.flags, b.pos, b.append.map(|a| serde_json::json!([a.0, a.1])), b.ik.as_ref().map(|k| serde_json::json!([k.target, k.loops, k.links.iter().map(|l| l.bone).collect::<Vec<_>>()]))])).collect::<Vec<_>>(),
        "morphs": m.morphs.iter().map(|x| serde_json::json!([x.name, x.kind, match &x.data { MorphData::Vertex(v) => v.len(), MorphData::Group(v) => v.len(), MorphData::Bone(v) => v.len(), MorphData::Uv(_, v) => v.len(), MorphData::Material(v) => v.len(), _ => 0 }])).collect::<Vec<_>>(),
    })
}

/// Writes exported files and our parser's dump of each into
/// `$BW_PMX_XDIR`, for `cross_export.mjs` (three.js MMDParser) to compare.
#[test]
#[ignore]
fn cross_check_dump() {
    let Ok(dir) = std::env::var("BW_PMX_XDIR") else { return };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let reg = registry();
    let t = tmp("xc");
    copy_samples(&t.0);
    let inputs = [
        t.0.join("rig.pmx"),
        t.0.join("legacy.pmd"),
        fixture("skinned_blend4.glb"),
        fixture("quadruped_skeleton.glb"),
        fixture("robot_arm_hinges.glb"),
        fixture("morph_cube.glb"),
        fixture("skinned_blend6_inf8.glb"),
    ];
    for input in inputs {
        let stem = input.file_stem().unwrap().to_string_lossy().into_owned();
        let a = import(&reg, &input, None);
        let out = dir.join(format!("{stem}.pmx"));
        export(&reg, &a, &out, None);
        std::fs::write(dir.join(format!("{stem}.pmx.json")), dump_pmx(&parse_pmx(&out)).to_string()).unwrap();
        if !a.animations.is_empty() {
            let v = dir.join(format!("{stem}.vmd"));
            export(&reg, &a, &v, None);
            let m = crate::vmd::parse(&std::fs::read(&v).unwrap()).unwrap();
            let j = serde_json::json!({
                "model": m.model_name,
                "motions": m.bones.iter().map(|k| serde_json::json!([k.name, k.frame, k.pos, k.rot])).collect::<Vec<_>>(),
                "morphs": m.morphs.iter().map(|k| serde_json::json!([k.name, k.frame, k.weight])).collect::<Vec<_>>(),
            });
            std::fs::write(dir.join(format!("{stem}.vmd.json")), j.to_string()).unwrap();
        }
    }
    let a = import(&reg, &t.0.join("walk.vmd"), Some(r#"{"model":"rig.pmx"}"#));
    let v = dir.join("walk.vmd");
    export(&reg, &a, &v, None);
    let m = crate::vmd::parse(&std::fs::read(&v).unwrap()).unwrap();
    let j = serde_json::json!({
        "model": m.model_name,
        "motions": m.bones.iter().map(|k| serde_json::json!([k.name, k.frame, k.pos, k.rot])).collect::<Vec<_>>(),
        "morphs": m.morphs.iter().map(|k| serde_json::json!([k.name, k.frame, k.weight])).collect::<Vec<_>>(),
    });
    std::fs::write(dir.join("walk.vmd.json"), j.to_string()).unwrap();
}
