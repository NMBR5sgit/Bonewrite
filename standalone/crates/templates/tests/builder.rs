mod common;

use bw_core::History;
use bw_ir::{BoneSide, IrScene};
use bw_templates::{AttachOptions, LandmarkPositions, ParamValue, TemplateError, attach_group, attach_module};
use common::*;

fn start(id: &str, p: &[(&str, ParamValue)]) -> (IrScene, u32) {
    let g = gen_new(&template(id), &common::params(p), &LandmarkPositions::new());
    (applied(&IrScene::default(), &g), g.skeleton)
}

fn bone_id(s: &IrScene, sk: u32, name: &str) -> u32 {
    bone(skeleton(s, sk), name).id
}

#[test]
fn six_arms_on_a_biped() {
    let t = template("biped");
    let (mut scene, sk) = start("biped", &[]);
    let mut history = History::new();
    let before = scene_json(&scene);
    // The biped already has two arms; add two mirrored pairs on spine bones.
    for (label, spine) in [("a", "spine_02"), ("b", "spine_01")] {
        let at = bone_id(&scene, sk, spine);
        let opts = AttachOptions { label: Some(label.to_string()), ..AttachOptions::default() };
        let g = attach_group(&scene, sk, at, &t, &["arm"], &common::params(&[]), &opts).expect("attach");
        assert!(g.notes.iter().any(|n| n.contains("attached to the chosen bone")), "{:?}", g.notes);
        history.execute(&mut scene, g.cmd).expect("apply");
    }
    let s = skeleton(&scene, sk);
    let uppers = s.bones.iter().filter(|b| b.name.starts_with("upperarm")).count();
    assert_eq!(uppers, 6);
    assert_eq!(s.bones.iter().filter(|b| b.name.starts_with("upperarm") && b.side == BoneSide::Left).count(), 3);
    assert!(has(s, "upperarm_a.L") && has(s, "upperarm_b.R"));
    assert!(errors(&scene).is_empty(), "{:?}", errors(&scene));
    // Each attach is one undo step.
    assert!(history.undo(&mut scene).expect("undo"));
    assert!(history.undo(&mut scene).expect("undo"));
    assert_eq!(scene_json(&scene), scene_json(&start("biped", &[]).0));
    let _ = before;
}

#[test]
fn attached_group_starts_on_the_bone_tail() {
    let t = template("biped");
    let (scene, sk) = start("biped", &[]);
    let at = bone_id(&scene, sk, "spine_02");
    let g = attach_group(&scene, sk, at, &t, &["arm"], &common::params(&[]), &AttachOptions { label: Some("x".into()), ..AttachOptions::default() }).expect("attach");
    let s = applied(&scene, &g);
    let k = skeleton(&s, sk);
    let (_, spine_tail) = head_tail(&s, k, "spine_02");
    assert!(head_tail(&s, k, "clavicle_x.L").0.iter().zip(spine_tail).all(|(a, b)| (a - b).abs() < 1e-6));
    assert_eq!(bone(k, "clavicle_x.L").parent_index, k.index_of(at).map_or(-1, |i| i as i32));
}

#[test]
fn centaur_is_a_quadruped_with_a_biped_torso() {
    let (scene, sk) = start("quadruped", &[]);
    let chest = bone_id(&scene, sk, "spine_04");
    let t = template("biped");
    let opts = AttachOptions { label: Some("human".into()), ..AttachOptions::default() };
    let g = attach_group(&scene, sk, chest, &t, &["spine", "neck", "head", "arm"], &common::params(&[]), &opts).expect("centaur");
    let s = applied(&scene, &g);
    let k = skeleton(&s, sk);
    assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    // Four animal legs plus two human arms (each with a hand IK control).
    assert!(has(k, "front_upperarm.L") && has(k, "hind_thigh.R"));
    assert!(has(k, "upperarm_human.L") && has(k, "upperarm_human.R"));
    assert!(has(k, "head_human_01"));
    // The human spine starts where the animal chest ends.
    let torso = bone(k, "spine_human_01");
    assert_eq!(torso.parent_index, k.index_of(chest).map_or(-1, |i| i as i32));
    // Torso rises above the horse body.
    let (h, _) = head_tail(&s, k, "head_human_01");
    assert!(h[1] > 0.7, "{h:?}");
    // Standard names of the second spine must not collide with the first rig's.
    let mut seen = std::collections::BTreeSet::new();
    assert!(k.bones.iter().all(|b| seen.insert(b.name.clone())), "duplicate bone names");
}

#[test]
fn three_headed_dragon() {
    let (mut scene, sk) = start("dragon", &[]);
    let tail_of_spine = bone_id(&scene, sk, "spine_04");
    let t = template("dragon");
    let mut history = History::new();
    for (label, deg) in [("left", 25.0), ("right", -25.0)] {
        let opts = AttachOptions { label: Some(label.to_string()), rotation: Some(([0.0, 1.0, 0.0], deg)), ..AttachOptions::default() };
        let g = attach_group(&scene, sk, tail_of_spine, &t, &["neck", "head", "jaw"], &common::params(&[]), &opts).expect("head");
        history.execute(&mut scene, g.cmd).expect("apply");
    }
    let k = skeleton(&scene, sk);
    let heads = k.bones.iter().filter(|b| b.semantic_tags.iter().any(|t| t == "head")).count();
    assert_eq!(heads, 3);
    assert!(errors(&scene).is_empty(), "{:?}", errors(&scene));
    // The extra heads swing to opposite sides of the centre line.
    let (l, _) = head_tail(&scene, k, "head_left_01");
    let (r, _) = head_tail(&scene, k, "head_right_01");
    assert!(l[0] * r[0] < 0.0, "{l:?} {r:?}");
    // Two attaches, two undo steps back to the single-headed dragon.
    assert!(history.undo(&mut scene).expect("undo") && history.undo(&mut scene).expect("undo"));
    assert_eq!(scene_json(&scene), scene_json(&start("dragon", &[]).0));
}

#[test]
fn duplicate_names_are_made_unique_with_a_note() {
    let t = template("biped");
    let (scene, sk) = start("biped", &[]);
    let at = bone_id(&scene, sk, "spine_02");
    let g = attach_group(&scene, sk, at, &t, &["arm"], &common::params(&[]), &AttachOptions::default()).expect("attach");
    assert!(g.notes.iter().any(|n| n.contains("made unique")), "{:?}", g.notes);
    let s = applied(&scene, &g);
    let k = skeleton(&s, sk);
    let mut seen = std::collections::BTreeSet::new();
    assert!(k.bones.iter().all(|b| seen.insert(b.name.clone())));
    assert!(has(k, "upperarm_2.L"));
}

#[test]
fn count_and_mirror_overrides_and_bad_targets() {
    let t = template("generic_limbs");
    let (scene, sk) = start("generic_limbs", &[("limb_count", ParamValue::Int(0))]);
    let at = bone_id(&scene, sk, "body_01");
    let opts = AttachOptions { count: Some(3), label: Some("x".into()), ..AttachOptions::default() };
    let g = attach_group(&scene, sk, at, &t, &["limb"], &common::params(&[]), &opts).expect("attach");
    assert_eq!(g.created.len(), 9);
    assert!(matches!(attach_group(&scene, sk, 9999, &t, &["limb"], &common::params(&[]), &AttachOptions::default()), Err(TemplateError::Target { .. })));
    assert!(matches!(attach_group(&scene, 77, at, &t, &["limb"], &common::params(&[]), &AttachOptions::default()), Err(TemplateError::Target { .. })));
    assert!(matches!(attach_group(&scene, sk, at, &t, &["nope"], &common::params(&[]), &AttachOptions::default()), Err(TemplateError::Module { .. })));
    assert!(attach_group(&scene, sk, at, &t, &[], &common::params(&[]), &AttachOptions::default()).is_err());
}

#[test]
fn a_lone_module_can_be_attached() {
    let t = template("generic_limbs");
    let (scene, sk) = start("generic_limbs", &[("limb_count", ParamValue::Int(0))]);
    let at = bone_id(&scene, sk, "body_01");
    let module = t.module("limb").expect("module").clone();
    let g = attach_module(&scene, sk, at, &module, &common::params(&[("size", ParamValue::Float(1.0)), ("limb_count", ParamValue::Int(5)), ("segments", ParamValue::Int(3)), ("limb_length", ParamValue::Float(1.0))]), &AttachOptions { count: Some(2), ..AttachOptions::default() }).expect("attach");
    let s = applied(&scene, &g);
    assert!(errors(&s).is_empty());
    assert_eq!(skeleton(&s, sk).bones.len(), 1 + 6);
}
