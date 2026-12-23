//! M3 exit criterion (spec §14): "Quality weight workflow with
//! deterministic validation". A symmetric arm-span character is bound and
//! edited only through the Document calls the Skin panel uses, then:
//!
//! * every automatic method gives bit-identical, valid weights run to run,
//!   with the hands bound to the forearms,
//! * symmetric binding, a paint stroke, mirror, limit and normalize keep
//!   the skin valid and left/right symmetric,
//! * validation and the stress test are deterministic,
//! * every step undoes and redoes exactly,
//! * the native project is lossless, and glTF/FBX exports carry the
//!   weights (re-imported per vertex by bone name) without dropping any.

use crate::document::{Document, Selection};
use crate::document_skin::WeightOp;
use crate::paint_mode::WeightPaint;
use crate::tests::registry;
use bw_core::{Category, rig_tools};
use bw_ir::{IrMesh, IrNode, IrScene, MeshId, SkeletonId};
use bw_math::Trs;
use bw_skinning::AutoSettings;
use bw_skinning::auto::Method;
use bw_skinning::ops::MirrorDirection;
use bw_skinning::paint::Brush;
use std::collections::BTreeMap;

const MESH: MeshId = 1;

/// Closed tube along X from -1.5 to 1.5 (radius 0.3), one connected surface.
fn arm_span() -> IrMesh {
    let (rings, segs, r) = (31usize, 12usize, 0.3f32);
    let mut p = Vec::new();
    let mut idx = Vec::new();
    for i in 0..rings {
        let x = -1.5 + 3.0 * i as f32 / (rings - 1) as f32;
        for j in 0..segs {
            let a = std::f32::consts::TAU * j as f32 / segs as f32;
            p.push([x, r * a.cos(), r * a.sin()]);
        }
    }
    for i in 0..rings - 1 {
        for j in 0..segs {
            let a = (i * segs + j) as u32;
            let b = (i * segs + (j + 1) % segs) as u32;
            let (c, d) = (a + segs as u32, b + segs as u32);
            idx.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    let (left, right) = (p.len() as u32, p.len() as u32 + 1);
    p.push([-1.5, 0.0, 0.0]);
    p.push([1.5, 0.0, 0.0]);
    let last = ((rings - 1) * segs) as u32;
    for j in 0..segs as u32 {
        let k = (j + 1) % segs as u32;
        idx.extend_from_slice(&[left, k, j, right, last + j, last + k]);
    }
    IrMesh { id: MESH, name: "body".into(), normals: Vec::new(), positions: p, indices: idx, ..Default::default() }
}

fn character() -> (Document, SkeletonId) {
    let mut s = IrScene::default();
    s.meshes.push(arm_span());
    s.nodes.push(IrNode { id: 1, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(MESH), skeleton: None, tags: vec![], visible: true });
    let mut d = Document::from_scene(s, None);
    let sk = d.new_skeleton("rig", 0.25).unwrap();
    let root = d.scene.skeleton(sk).unwrap().bones[0].id;
    let add = |d: &mut Document, parent: u32, name: &str, h: [f64; 3], t: [f64; 3]| -> u32 {
        let out = rig_tools::add_bone(&d.scene, sk, Some(parent), name, h, t);
        d.apply_tool(out, &[]).unwrap();
        d.scene.skeleton(sk).unwrap().bones.iter().find(|b| b.name == name).unwrap().id
    };
    for (side, x) in [("L", 1.0), ("R", -1.0)] {
        let arm = add(&mut d, root, &format!("arm.{side}"), [0.1 * x, 0.0, 0.0], [0.75 * x, 0.0, 0.0]);
        add(&mut d, arm, &format!("forearm.{side}"), [0.75 * x, 0.0, 0.0], [1.4 * x, 0.0, 0.0]);
    }
    d.selection = Some(Selection::Node(1));
    (d, sk)
}

fn bone_index(d: &Document, sk: SkeletonId, name: &str) -> u32 {
    d.scene.skeleton(sk).unwrap().bones.iter().position(|b| b.name == name).unwrap() as u32
}

/// Weights of vertex `v` by bone name.
fn named(scene: &IrScene, mesh: usize, v: usize) -> BTreeMap<String, f32> {
    let m = &scene.meshes[mesh];
    let skin = m.skin.as_ref().unwrap();
    let sk = scene.skeleton(skin.skeleton).unwrap();
    skin.influences_per_vertex[v].iter().filter(|i| i.weight > 0.0).map(|i| (sk.bones[i.bone_index as usize].name.clone(), i.weight)).collect()
}

fn nearest(p: &[[f32; 3]], q: [f32; 3]) -> usize {
    let d = |a: [f32; 3]| (a[0] - q[0]).powi(2) + (a[1] - q[1]).powi(2) + (a[2] - q[2]).powi(2);
    (0..p.len()).min_by(|&a, &b| d(p[a]).total_cmp(&d(p[b]))).unwrap()
}

fn swap_side(n: &str) -> String {
    n.replace(".L", ".tmp").replace(".R", ".L").replace(".tmp", ".R")
}

fn assert_symmetric(d: &Document, tol: f32, tag: &str) {
    let p = &d.scene.meshes[0].positions;
    for v in 0..p.len() {
        let m = nearest(p, [-p[v][0], p[v][1], p[v][2]]);
        let (a, b) = (named(&d.scene, 0, v), named(&d.scene, 0, m));
        for (name, w) in &a {
            let o = b.get(&swap_side(name)).copied().unwrap_or(0.0);
            assert!((w - o).abs() <= tol, "{tag}: vertex {v} {name}={w} vs mirror {m} {}={o}", swap_side(name));
        }
    }
}

#[test]
fn every_method_is_deterministic_valid_and_plausible() {
    for method in [Method::Heat, Method::Voxel, Method::Bbw, Method::Envelope, Method::Auto] {
        let settings = AutoSettings { method, voxel_resolution: 48, ..AutoSettings::default() };
        let run = || {
            let (mut d, sk) = character();
            d.bind_auto(MESH, sk, &settings, false).unwrap().unwrap();
            (d, sk)
        };
        let ((a, sk), (b, _)) = (run(), run());
        assert_eq!(a.scene, b.scene, "{method:?}: bit-identical across runs");
        let check = a.check_skin(MESH, settings.max_influences).unwrap();
        assert!(check.is_valid(), "{method:?}: {check:?}");
        assert_eq!(check, b.check_skin(MESH, settings.max_influences).unwrap(), "{method:?}: deterministic validation");
        let (fl, fr) = (bone_index(&a, sk, "forearm.L"), bone_index(&a, sk, "forearm.R"));
        let p = &a.scene.meshes[0].positions;
        let w = a.weights(MESH).unwrap();
        for (v, q) in p.iter().enumerate() {
            if q[0] > 1.3 {
                assert!(bw_skinning::ops::weight_of(&w[v], fl) > 0.8, "{method:?}: left hand vertex {v} {:?}", w[v]);
            }
            if q[0] < -1.3 {
                assert!(bw_skinning::ops::weight_of(&w[v], fr) > 0.8, "{method:?}: right hand vertex {v} {:?}", w[v]);
            }
        }
    }
}

#[test]
fn weight_workflow_stays_valid_symmetric_undoable_and_exports() {
    let (mut d, sk) = character();
    let rest = d.scene.clone();
    let start = d.history.undo_labels().len();
    let mut settings = AutoSettings { method: Method::Heat, ..AutoSettings::default() };
    settings.symmetry = Some((d.scene.rig.symmetry.clone(), MirrorDirection::PositiveToNegative));
    d.bind_auto(MESH, sk, &settings, false).unwrap().unwrap();
    assert_symmetric(&d, 1e-5, "symmetric bind");

    // A paint stroke on the left elbow, then mirror it across.
    let mut p = WeightPaint::new(&d, MESH).unwrap();
    p.bone = bone_index(&d, sk, "arm.L");
    p.settings.brush = Brush::Add;
    p.settings.value = 0.3;
    p.settings.radius = 0.35;
    for x in [0.65, 0.75, 0.85] {
        p.dab([x, 0.3, 0.0], 1.0);
    }
    assert!(p.end_stroke(&mut d).unwrap() > 0);
    d.weight_op(MESH, WeightOp::Mirror(MirrorDirection::PositiveToNegative), &[]).unwrap();
    d.weight_op(MESH, WeightOp::Limit(4), &[]).unwrap();
    d.weight_op(MESH, WeightOp::Normalize, &[]).unwrap();
    let check = d.check_skin(MESH, 4).unwrap();
    assert!(check.is_valid() && check.over_limit.is_empty(), "{check:?}");
    assert_symmetric(&d, 1e-4, "after paint + mirror");
    assert_eq!(d.stress_test(MESH), d.stress_test(MESH), "stress test is deterministic");

    // Undo every skin step back to the unbound rig, redo exactly.
    let scene = d.scene.clone();
    let steps = d.history.undo_labels().len() - start;
    for _ in 0..steps {
        assert!(d.undo().unwrap());
    }
    assert_eq!(d.scene, rest, "undo to the unbound rig");
    for _ in 0..steps {
        assert!(d.redo().unwrap());
    }
    assert_eq!(d.scene, scene, "redo is exact");

    // Native project: lossless.
    let bytes = bw_project::save_to_bytes(&scene).unwrap();
    let (back, report) = bw_project::load_from_bytes(&bytes).unwrap();
    assert_eq!(back, scene, "project round trip");
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());

    // Exports carry every weight.
    let reg = registry();
    let dir = std::env::temp_dir().join(format!("bw_m3_exit_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for ext in ["glb", "fbx"] {
        let path = dir.join(format!("arms.{ext}"));
        d.export(&reg, &path, false).unwrap_or_else(|e| panic!("{ext}: {e}"));
        let report = d.reports.last().unwrap();
        let dropped: Vec<&str> = report.entries.iter().filter(|e| e.category == Category::Dropped).map(|e| e.code.as_str()).collect();
        assert!(!dropped.iter().any(|c| c.contains("SKIN") || c.contains("WEIGHT") || c.contains("INFLUENCE")), "{ext}: {dropped:?}");
        let back = Document::open(&reg, &path).unwrap_or_else(|(e, _)| panic!("{ext} re-import: {e}"));
        let mi = back.scene.meshes.iter().position(|m| m.skin.is_some()).unwrap_or_else(|| panic!("{ext}: skin lost"));
        let bp = &back.scene.meshes[mi].positions;
        let op = &scene.meshes[0].positions;
        for (v, q) in bp.iter().enumerate() {
            let o = nearest(op, *q);
            let dist = (0..3).map(|k| (op[o][k] - q[k]).powi(2)).sum::<f32>().sqrt();
            assert!(dist < 1e-4, "{ext}: vertex {v} at {q:?} has no source vertex");
            let (a, b) = (named(&back.scene, mi, v), named(&scene, 0, o));
            assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "{ext}: vertex {v} bones");
            for (k, w) in &a {
                assert!((w - b[k]).abs() < 2e-3, "{ext}: vertex {v} {k}: {w} vs {}", b[k]);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
