//! Skins that list the same joint nodes are one skeleton (ADR-0072), checked
//! end to end through the real plugin host: a glTF built here with two
//! meshes and two overlapping skins (same and different inverse bind
//! matrices) imports as one skeleton, both meshes deform exactly as with one
//! skeleton per skin at several animation times, and the merged scene
//! survives export to glb, fbx and usda and a re-import. The owner-file
//! smoke tests at the end only read files in place and print counts.

use bw_core::skeleton_merge::{MergeOptions, merge_skeletons};
use bw_ir::IrScene;
use bw_plugin_host::{OpOptions, Registry, Trust};
use bw_rig_engine::{Deformed, deform_mesh, sample_clip};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn reg() -> Registry {
    let (reg, failed) = bw_builtins::registry(Trust::default(), &[] as &[&Path]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_merged_skins_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn b64(d: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            if k <= c.len() { s.push(A[((n >> (18 - 6 * k)) & 63) as usize] as char) } else { s.push('=') }
        }
    }
    s
}

#[derive(Default)]
struct Bin {
    bytes: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}
impl Bin {
    fn add(&mut self, data: &[u8], component: u32, count: usize, ty: &str, extra: Value) -> usize {
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
        self.views.push(json!({ "buffer": 0, "byteOffset": self.bytes.len(), "byteLength": data.len() }));
        self.bytes.extend_from_slice(data);
        let mut a = json!({ "bufferView": self.views.len() - 1, "componentType": component, "count": count, "type": ty });
        if let (Value::Object(a), Value::Object(e)) = (&mut a, extra) {
            a.extend(e);
        }
        self.accessors.push(a);
        self.accessors.len() - 1
    }
    fn f32s(&mut self, d: &[f32], comps: usize, ty: &str) -> usize {
        let bytes: Vec<u8> = d.iter().flat_map(|v| v.to_le_bytes()).collect();
        let extra = if ty == "VEC3" {
            let col = |c: usize| d.iter().skip(c).step_by(3).copied();
            json!({ "min": (0..3).map(|c| col(c).fold(f32::MAX, f32::min)).collect::<Vec<_>>(), "max": (0..3).map(|c| col(c).fold(f32::MIN, f32::max)).collect::<Vec<_>>() })
        } else {
            json!({})
        };
        self.add(&bytes, 5126, d.len() / comps, ty, extra)
    }
    fn u16s(&mut self, d: &[u16], comps: usize, ty: &str) -> usize {
        let bytes: Vec<u8> = d.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.add(&bytes, 5123, d.len() / comps, ty, json!({}))
    }
}

/// Column-major translation matrix.
fn tr(x: f32, y: f32, z: f32) -> [f32; 16] {
    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, y, z, 1.0]
}

/// Nodes: hips(0) > spine(1) > head(2) and hand(3); mesh nodes 4 and 5.
/// Skin 0 lists hips, spine, head; skin 1 lists hips, spine, hand. With
/// `different_ibms` skin 1 was bound against another pose (its own matrices
/// for the shared joints). Animation keys the spine, head and hand.
fn two_skin_gltf(different_ibms: bool) -> String {
    let mut b = Bin::default();
    let pos = b.f32s(&[0.0, 1.1, 0.0, 0.3, 1.6, 0.0, 0.0, 2.1, 0.2, 0.2, 1.4, 0.1, 0.1, 1.9, 0.0, 0.0, 1.7, 0.3], 3, "VEC3");
    let pos_b = b.f32s(&[0.5, 1.1, 0.0, 0.8, 1.6, 0.0, 0.5, 2.1, 0.2], 3, "VEC3");
    let ja = b.u16s(&[0, 1, 0, 0, 1, 2, 0, 0, 2, 2, 0, 0, 0, 1, 0, 0, 1, 2, 0, 0, 2, 0, 0, 0], 4, "VEC4");
    let wa = b.f32s(&[0.5, 0.5, 0.0, 0.0, 0.3, 0.7, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.6, 0.4, 0.0, 0.0, 0.2, 0.8, 0.0, 0.0, 0.75, 0.25, 0.0, 0.0], 4, "VEC4");
    let jb = b.u16s(&[0, 1, 0, 0, 1, 2, 0, 0, 2, 2, 0, 0], 4, "VEC4");
    let wb = b.f32s(&[0.5, 0.5, 0.0, 0.0, 0.3, 0.7, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 4, "VEC4");
    let ibm0: Vec<f32> = [tr(0.0, -1.0, 0.0), tr(0.0, -1.5, 0.0), tr(0.0, -2.0, 0.0)].concat();
    let ibm1: Vec<f32> = if different_ibms {
        [tr(0.0, -1.0, 0.0), tr(-0.1, -1.4, 0.0), tr(-0.3, -1.7, 0.0)].concat()
    } else {
        [tr(0.0, -1.0, 0.0), tr(0.0, -1.5, 0.0), tr(-0.3, -1.7, 0.0)].concat()
    };
    let (i0, i1) = (b.f32s(&ibm0, 16, "MAT4"), b.f32s(&ibm1, 16, "MAT4"));
    let times = b.f32s(&[0.0, 0.5, 1.0], 1, "SCALAR");
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let rot = b.f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.382_683_4, 0.923_879_5, 0.0, 0.0, s, s], 4, "VEC4");
    let rot2 = b.f32s(&[0.0, 0.0, 0.0, 1.0, 0.258819, 0.0, 0.0, 0.9659258, 0.0, 0.5, 0.0, 0.8660254], 4, "VEC4");
    let lift = b.f32s(&[0.0, 0.3, 0.0, 0.0, 0.5, 0.0, 0.1, 0.5, 0.0], 3, "VEC3");
    let root = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0, 4, 5] }],
        "nodes": [
            { "name": "hips", "children": [1], "translation": [0.0, 1.0, 0.0] },
            { "name": "spine", "children": [2, 3], "translation": [0.0, 0.5, 0.0] },
            { "name": "head", "translation": [0.0, 0.5, 0.0] },
            { "name": "hand", "translation": [0.3, 0.2, 0.0] },
            { "name": "bodyA", "mesh": 0, "skin": 0 },
            { "name": "bodyB", "mesh": 1, "skin": 1 },
        ],
        "skins": [{ "name": "skinA", "joints": [0, 1, 2], "inverseBindMatrices": i0 }, { "name": "skinB", "joints": [0, 1, 3], "inverseBindMatrices": i1 }],
        "meshes": [
            { "name": "A", "primitives": [{ "attributes": { "POSITION": pos, "JOINTS_0": ja, "WEIGHTS_0": wa } }] },
            { "name": "B", "primitives": [{ "attributes": { "POSITION": pos_b, "JOINTS_0": jb, "WEIGHTS_0": wb } }] },
        ],
        "animations": [{
            "name": "wave",
            "samplers": [{ "input": times, "output": rot }, { "input": times, "output": rot2 }, { "input": times, "output": lift }],
            "channels": [
                { "sampler": 0, "target": { "node": 1, "path": "rotation" } },
                { "sampler": 1, "target": { "node": 3, "path": "rotation" } },
                { "sampler": 2, "target": { "node": 2, "path": "translation" } },
            ],
        }],
        "buffers": [{ "byteLength": b.bytes.len(), "uri": format!("data:application/octet-stream;base64,{}", b64(&b.bytes)) }],
        "bufferViews": b.views,
        "accessors": b.accessors,
    });
    root.to_string()
}

fn import_with(reg: &Registry, path: &Path, merge: bool) -> bw_plugin_host::ImportOutcome {
    let o = OpOptions { options_json: Some(json!({ "merge_skeletons": merge }).to_string()), ..OpOptions::default() };
    reg.import(path, o).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()))
}

/// Skinned vertex positions of every mesh (in mesh order) at time `t` of the first clip.
fn deformed(s: &IrScene, t: f32) -> Vec<Vec<[f32; 3]>> {
    let sample = sample_clip(s, &s.animations[0], t);
    (0..s.meshes.len())
        .map(|i| {
            let mut out = Deformed::default();
            deform_mesh(s, i, &sample.pose, None, None, &mut out).expect("skinned mesh");
            out.positions
        })
        .collect()
}

fn assert_same_deformation(a: &IrScene, b: &IrScene, tol: f32, what: &str) {
    assert_same_deformation_at(a, b, tol, what, &[0.0, 0.1, 0.35, 0.5, 0.75, 1.0]);
}

fn assert_same_deformation_at(a: &IrScene, b: &IrScene, tol: f32, what: &str, times: &[f32]) {
    assert_eq!(a.meshes.len(), b.meshes.len(), "{what}: meshes");
    for &t in times {
        let (da, db) = (deformed(a, t), deformed(b, t));
        for (m, (x, y)) in da.iter().zip(&db).enumerate() {
            assert_eq!(x.len(), y.len(), "{what}: mesh {m} vertex count");
            for (p, q) in x.iter().zip(y) {
                assert!((0..3).all(|k| (p[k] - q[k]).abs() <= tol), "{what}: mesh {m} t={t}: {p:?} vs {q:?}");
            }
        }
    }
}

fn run_case(different_ibms: bool) {
    let tag = if different_ibms { "diff" } else { "same" };
    let t = Tmp::new(tag);
    let src = t.0.join("two.gltf");
    std::fs::write(&src, two_skin_gltf(different_ibms)).unwrap();
    let reg = reg();

    let split = import_with(&reg, &src, false);
    let merged = import_with(&reg, &src, true);
    assert!(!merged.report.has_errors(), "{}", merged.report.to_text());
    assert_eq!(split.scene.skeletons.len(), 2, "merge_skeletons=false keeps one skeleton per skin");
    assert_eq!(merged.scene.skeletons.len(), 1, "{}", merged.report.to_text());
    let names: Vec<&str> = merged.scene.skeletons[0].bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["hips", "spine", "head", "hand"]);
    let codes: Vec<&str> = merged.report.entries.iter().map(|e| e.code.as_str()).collect();
    assert!(codes.contains(&"GLTF_SKINS_MERGED"), "{codes:?}");
    assert_eq!(codes.contains(&"GLTF_SKIN_IBM_DIFFERS"), different_ibms, "{codes:?}");
    assert!(!split.report.entries.iter().any(|e| e.code == "GLTF_SKINS_MERGED"));
    // One IBM list per binding, one entry per merged bone; the bindings really differ when asked to.
    let (a, b) = (merged.scene.meshes[0].skin.as_ref().unwrap(), merged.scene.meshes[1].skin.as_ref().unwrap());
    assert!(a.inverse_bind_matrices.len() == 4 && b.inverse_bind_matrices.len() == 4 && a.skeleton == b.skeleton);
    assert_eq!(a.inverse_bind_matrices[1] != b.inverse_bind_matrices[1], different_ibms);
    // One channel per joint, not one per skin copy.
    let before: usize = split.scene.animations[0].channels.len();
    let after: usize = merged.scene.animations[0].channels.len();
    assert_eq!((before, after), (4, 3), "joints shared by both skins are animated once");

    assert_same_deformation(&split.scene, &merged.scene, 1e-6, "merged vs one skeleton per skin");

    // Export the merged scene, read it back, and deform the same way.
    for ext in ["glb", "fbx", "usda"] {
        let out = t.0.join(format!("out.{ext}"));
        let x = reg.export(&merged.scene, &out, OpOptions::default()).unwrap_or_else(|e| panic!("{ext}: {e:?}"));
        assert!(!x.report.has_errors(), "{ext}: {}", x.report.to_text());
        let back = reg.import(&out, OpOptions::default()).unwrap_or_else(|e| panic!("{ext} re-import: {e:?}"));
        assert!(!back.report.has_errors(), "{ext} re-import: {}", back.report.to_text());
        assert_eq!(back.scene.meshes.len(), 2, "{ext}");
        // The USD writer gives each SkelRoot its own copy of a skeleton placed by
        // several nodes, and the reader reads them back as separate skeletons with
        // the clip on the first only (a limit of the USD adapter that exists for any
        // shared skeleton, see ADR-0072). The name based merge refuses to guess
        // there, and the animated mesh still deforms exactly.
        if ext == "usda" {
            assert_eq!(back.scene.skeletons.len(), 2, "usda copies: {}", x.report.to_text());
            let m = merge_skeletons(&back.scene, &MergeOptions::default()).unwrap();
            assert_eq!(m.report.skipped.iter().map(|s| s.code).collect::<Vec<_>>(), ["ANIMATION_ONE_SIDED"], "{:?}", m.report.lines());
            // USD has one bind pose per skeleton: meshes bound with different
            // matrices are approximated, and the export says so (never silently).
            let approximated = x.report.entries.iter().any(|e| e.code == "USD_IBM_APPROXIMATED" || e.code == "USD_BIND_FROM_IBM");
            assert_eq!(approximated, different_ibms, "{}", x.report.to_text());
            if approximated {
                continue;
            }
            for t in [0.0, 0.1, 0.35, 0.5, 0.75, 1.0] {
                let (a, b) = (deformed(&merged.scene, t), deformed(&back.scene, t));
                assert!(a[0].iter().zip(&b[0]).all(|(p, q)| (0..3).all(|k| (p[k] - q[k]).abs() <= 2e-5)), "usda mesh 0 t={t}");
            }
            continue;
        }
        assert_eq!(back.scene.skeletons.len(), 1, "{ext}: {:?}", back.scene.skeletons.iter().map(|s| (s.name.clone(), s.bones.len())).collect::<Vec<_>>());
        // FBX stores rotations as Euler curves, so between keys it interpolates differently (about 2e-3); on the keys it must agree.
        let times: &[f32] = if ext == "fbx" { &[0.0, 0.5, 1.0] } else { &[0.0, 0.1, 0.35, 0.5, 0.75, 1.0] };
        assert_same_deformation_at(&merged.scene, &back.scene, 2e-5, ext, times);
    }
}

#[test]
fn two_skins_sharing_joints_with_the_same_ibms_are_one_skeleton() {
    run_case(false);
}

#[test]
fn two_skins_sharing_joints_with_different_ibms_keep_their_own_matrices() {
    run_case(true);
}

#[test]
fn name_based_merge_of_the_unmerged_import_matches_the_import_merge_for_these_skins() {
    // With merge_skeletons=false the two copies differ in bones (head vs hand
    // after the shared hips and spine), so the name rule merges them too.
    let t = Tmp::new("name");
    let src = t.0.join("two.gltf");
    std::fs::write(&src, two_skin_gltf(false)).unwrap();
    let reg = reg();
    let mut s = import_with(&reg, &src, false).scene;
    let before = s.clone();
    let m = merge_skeletons(&s, &MergeOptions::default()).unwrap();
    // The two copies animate hips/spine identically (once per copy), so they merge.
    assert_eq!(m.report.skeletons_after, 1, "{:?}", m.report.lines());
    m.cmd.clone().apply(&mut s).unwrap();
    assert_same_deformation(&before, &s, 1e-6, "name based");
}

// ---------------------------------------------------------------- owner files

fn smoke(path: &str) -> Option<(PathBuf, IrScene)> {
    let p = PathBuf::from(path);
    if !p.exists() {
        eprintln!("skipped (not present): {path}");
        return None;
    }
    let reg = reg();
    let out = reg.import(&p, OpOptions::default()).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    Some((p, out.scene))
}

#[test]
fn owner_file_johnny_5_counts_skeletons_before_and_after() {
    let Some((p, merged)) = smoke("H:\\Downloads\\johnny-5.glb") else { return };
    let split = import_with(&reg(), &p, false).scene;
    let name = merge_skeletons(&merged, &MergeOptions::default()).unwrap();
    eprintln!(
        "johnny-5.glb: skeletons one per skin = {}, import merged = {}, bones {} -> {}, name-based merge on top: {} -> {} ({} skipped)",
        split.skeletons.len(),
        merged.skeletons.len(),
        split.skeletons.iter().map(|s| s.bones.len()).sum::<usize>(),
        merged.skeletons.iter().map(|s| s.bones.len()).sum::<usize>(),
        name.report.skeletons_before,
        name.report.skeletons_after,
        name.report.skipped.len()
    );
    assert!(merged.skeletons.len() <= split.skeletons.len());
}

#[test]
fn owner_file_girls_in_action_blend_counts_skeletons_before_and_after() {
    let Some((_, scene)) = smoke("H:\\Downloads\\3d rigging app\\beautiful-realistic-undressed-girls-14-anims\\source\\GirlsInAction\\GirlsInAction.blend")
    else {
        return;
    };
    let m = merge_skeletons(&scene, &MergeOptions::default()).unwrap();
    let mut after = scene.clone();
    m.cmd.clone().apply(&mut after).unwrap();
    eprintln!(
        "GirlsInAction.blend: {} skeletons, {} meshes; name-based merge -> {} skeletons, {} bones unified, {} skipped",
        m.report.skeletons_before,
        scene.meshes.len(),
        after.skeletons.len(),
        m.report.bones_unified,
        m.report.skipped.len()
    );
    for l in m.report.lines().iter().take(12) {
        eprintln!("  {l}");
    }
    assert_eq!(after.skeletons.len(), m.report.skeletons_after);
    assert!(after.skeletons.len() <= scene.skeletons.len());
}
