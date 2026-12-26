//! Animated bones whose FBX parent is an animated, non-IR node (Blender's
//! baked `*_demo.fbx` files: the armature object carries curves that hold
//! one value) must keep their curves. Checked against ufbx's own evaluation
//! (all demo fixtures, between keys too) and against numbers captured from
//! Blender 5.3's FBX importer (`blender_demo_fbx_heads.json`).

use super::tests::{codes, fixtures, import};
use bw_ir::{AnimPath, AnimTarget, IrScene};
use bw_math::{Trs, mat4_mul, mat4_transform_point};

/// World position of every bone's origin at time `t` (canonical space).
fn heads(scene: &IrScene, t: f32) -> Vec<(String, [f64; 3])> {
    let clip = &scene.animations[0];
    let mut out = Vec::new();
    for sk in &scene.skeletons {
        let mut worlds: Vec<bw_math::Mat4> = Vec::new();
        for b in &sk.bones {
            let mut trs: Trs = b.rest_local;
            for ch in clip.channels.iter().filter(|c| c.target == (AnimTarget::Bone { skeleton: sk.id, bone_id: b.id })) {
                let v = ch.sample(t).iter().map(|x| f64::from(*x)).collect::<Vec<_>>();
                match ch.path {
                    AnimPath::Translation => trs.t = [v[0], v[1], v[2]],
                    AnimPath::Rotation => trs.r = [v[0], v[1], v[2], v[3]],
                    AnimPath::Scale => trs.s = [v[0], v[1], v[2]],
                    AnimPath::Weights => {}
                }
            }
            let l = trs.to_mat4();
            let w = if b.parent_index >= 0 { mat4_mul(&worlds[b.parent_index as usize], &l) } else { l };
            out.push((b.name.clone(), mat4_transform_point(&w, [0.0; 3])));
            worlds.push(w);
        }
    }
    out
}

fn demo_fixtures() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(fixtures())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with("_demo.fbx"))
        .collect();
    v.sort();
    assert!(v.len() >= 7, "demo fixtures missing: {v:?}");
    v
}

#[test]
fn demo_fixtures_keep_root_bone_curves_and_match_ufbx_between_keys() {
    for name in demo_fixtures() {
        let p = fixtures().join(&name);
        let out = import(&p);
        let c = codes(&out.report);
        assert!(!c.contains(&"FBX_ANIMATION_INDIRECT_DROPPED"), "{name}: {c:?}");
        let bytes = std::fs::read(&p).unwrap();
        let root = ufbx::load_memory(&bytes, crate::read::load_opts()).unwrap();
        let sc: &ufbx::Scene = &root;
        let end = out.scene.animations[0].end_time();
        let mut worst = 0f64;
        // Quarter-frame steps at 24 fps: integer frames and between keys.
        let mut f = 0.0f64;
        while f / 24.0 <= f64::from(end) + 1e-9 {
            let t = f / 24.0;
            let ev = ufbx::evaluate_scene(sc, &sc.anim_stacks[0].anim, t, Default::default()).unwrap();
            for (n, p) in heads(&out.scene, t as f32) {
                let node = ev.nodes.iter().find(|x| *x.element.name == *n).unwrap();
                let w = &node.node_to_world;
                worst = worst.max(((p[0] - w.m03).powi(2) + (p[1] - w.m13).powi(2) + (p[2] - w.m23).powi(2)).sqrt());
            }
            f += 0.25;
        }
        assert!(worst < 1e-4, "{name}: bone origins differ from ufbx's evaluation by up to {worst} m");
    }
}

#[test]
fn demo_fixtures_match_blender_importer_numbers() {
    let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(fixtures().join("blender_demo_fbx_heads.json")).unwrap()).unwrap();
    let (fps, first) = (reference["fps"].as_f64().unwrap(), reference["first_frame"].as_f64().unwrap());
    let mut checked = 0;
    for (file, bones) in reference["samples"].as_object().unwrap() {
        let out = import(&fixtures().join(file));
        for (bone, samples) in bones.as_object().unwrap() {
            for s in samples.as_array().unwrap() {
                let s: Vec<f64> = s.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
                let t = ((s[0] - first) / fps) as f32;
                let (_, p) = heads(&out.scene, t).into_iter().find(|(n, _)| n == bone).unwrap();
                // Blender is Z-up: (x, y, z)_blender = (x, -z, y)_canonical.
                let e = ((s[1] - p[0]).powi(2) + (s[2] + p[2]).powi(2) + (s[3] - p[1]).powi(2)).sqrt();
                assert!(e < 1e-4, "{file} {bone} frame {}: {e} m from Blender", s[0]);
                checked += 1;
            }
        }
    }
    assert!(checked > 100, "{checked}");
}
