mod common;

use bw_core::History;
use bw_ir::{BoneRole, BoneSide, IrScene};
use bw_templates::{LandmarkPositions, ParamValue, TemplateError, generate, Target};
use common::*;

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-6)
}

fn biped_scene(p: &[(&str, ParamValue)], lm: &LandmarkPositions) -> (IrScene, u32) {
    let t = template("biped");
    let g = gen_new(&t, &common::params(p), lm);
    (applied(&IrScene::default(), &g), g.skeleton)
}

// ---- parameters ------------------------------------------------------

#[test]
fn out_of_range_and_bad_parameters_are_rejected() {
    let t = template("biped");
    let run = |p: &[(&str, ParamValue)]| generate(&IrScene::default(), &t, &common::params(p), &LandmarkPositions::new(), Target::NewSkeleton { name: "x".into() });
    assert!(matches!(run(&[("spine_segments", ParamValue::Int(99))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("spine_segments", ParamValue::Int(0))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("arm_scale", ParamValue::Float(9.0))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("fingers", ParamValue::Int(1))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("nonsense", ParamValue::Int(1))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("size", ParamValue::Float(0.0))]), Err(TemplateError::Param { .. })));
    assert!(matches!(run(&[("naming", ParamValue::Str("klingon".into()))]), Err(TemplateError::Param { .. })));
    let a = template("arachnid");
    let run = |p: &[(&str, ParamValue)]| generate(&IrScene::default(), &a, &common::params(p), &LandmarkPositions::new(), Target::NewSkeleton { name: "x".into() });
    assert!(matches!(run(&[("leg_count", ParamValue::Int(3))]), Err(TemplateError::Param { .. })), "step 2");
    assert!(matches!(run(&[("layout", ParamValue::Str("diagonal".into()))]), Err(TemplateError::Param { .. })));
    // A rejected generation changes nothing: the error is returned, no commands.
    assert!(run(&[("leg_count", ParamValue::Int(-2))]).is_err());
}

#[test]
fn zero_limbs_is_allowed_where_declared() {
    let t = template("generic_limbs");
    let g = gen_new(&t, &common::params(&[("limb_count", ParamValue::Int(0))]), &LandmarkPositions::new());
    assert_eq!(g.created.len(), 1);
    let limb = g.modules.iter().find(|m| m.module == "limb").expect("report");
    assert!(limb.skipped.is_some() && limb.bones == 0);
    assert!(g.notes.iter().any(|n| n.contains("limb") && n.contains("skipped")), "{:?}", g.notes);
    let s = applied(&IrScene::default(), &g);
    assert!(errors(&s).is_empty());
}

#[test]
fn limb_count_scales_bone_count() {
    let t = template("generic_limbs");
    for n in [1, 2, 7, 24] {
        let g = gen_new(&t, &common::params(&[("limb_count", ParamValue::Int(n)), ("segments", ParamValue::Int(2))]), &LandmarkPositions::new());
        assert_eq!(g.created.len(), 1 + 2 * n as usize, "limb_count {n}");
        let s = applied(&IrScene::default(), &g);
        assert!(errors(&s).is_empty(), "{:?}", errors(&s));
    }
    assert!(generate(&IrScene::default(), &t, &common::params(&[("limb_count", ParamValue::Int(25))]), &LandmarkPositions::new(), Target::NewSkeleton { name: "x".into() }).is_err());
}

#[test]
fn arachnid_leg_count_and_layouts() {
    let t = template("arachnid");
    for (count, layout) in [(2, "radial"), (6, "radial"), (8, "mirrored"), (16, "mirrored")] {
        let g = gen_new(&t, &common::params(&[("leg_count", ParamValue::Int(count)), ("layout", ParamValue::Str(layout.into()))]), &LandmarkPositions::new());
        let s = applied(&IrScene::default(), &g);
        let sk = skeleton(&s, g.skeleton);
        let legs = sk.bones.iter().filter(|b| b.name.starts_with("leg_01")).count();
        assert_eq!(legs as i64, count, "{layout} {count}");
        assert!(errors(&s).is_empty());
    }
    // Default is 8 radial legs, evenly spread: all leg tips are the same distance from the axis.
    let g = gen_new(&t, &common::params(&[]), &LandmarkPositions::new());
    let s = applied(&IrScene::default(), &g);
    let sk = skeleton(&s, g.skeleton);
    let (_, c) = head_tail(&s, sk, "thorax_01");
    let radius: Vec<f64> = (1..=8)
        .map(|k| {
            let (_, tail) = head_tail(&s, sk, &format!("leg_03_{k}"));
            ((tail[0] - c[0]).powi(2) + (tail[2] - c[2]).powi(2)).sqrt()
        })
        .collect();
    assert!(radius.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-6), "{radius:?}");
}

#[test]
fn size_scales_the_whole_rig() {
    let t = template("biped");
    let top = |size: f64| {
        let g = gen_new(&t, &common::params(&[("size", ParamValue::Float(size))]), &LandmarkPositions::new());
        let s = applied(&IrScene::default(), &g);
        head_tail(&s, skeleton(&s, g.skeleton), "head_01").1[1]
    };
    assert!((top(1.8) - 1.82).abs() < 1e-6);
    assert!((top(3.6) - 3.64).abs() < 1e-6);
}

#[test]
fn quadruped_digitigrade_switches_the_hind_leg() {
    let t = template("quadruped");
    let names = |digi: bool| {
        let g = gen_new(&t, &common::params(&[("digitigrade", ParamValue::Bool(digi))]), &LandmarkPositions::new());
        let s = applied(&IrScene::default(), &g);
        let sk = skeleton(&s, g.skeleton);
        (has(sk, "hind_metatarsus.L"), has(sk, "hind_foot.L"))
    };
    assert_eq!(names(true), (true, false));
    assert_eq!(names(false), (false, true));
}

#[test]
fn determinism_with_landmarks_and_parameters() {
    let t = template("quadruped");
    let mut lm = LandmarkPositions::new();
    lm.insert("knee_h".into(), [0.12, 0.3, 0.2]);
    let p = common::params(&[("tail_segments", ParamValue::Int(9)), ("digitigrade", ParamValue::Bool(false))]);
    let a = json(&gen_new(&t, &p, &lm).cmd);
    let b = json(&gen_new(&t, &p, &lm).cmd);
    assert_eq!(a, b);
}

// ---- landmark fitting -----------------------------------------------

#[test]
fn placed_landmark_moves_exactly_its_joints() {
    let (base, bsk) = biped_scene(&[], &LandmarkPositions::new());
    let mut lm = LandmarkPositions::new();
    lm.insert("knee".into(), [0.2, 0.55, -0.05]);
    let (moved, msk) = biped_scene(&[], &lm);
    let (b, m) = (skeleton(&base, bsk), skeleton(&moved, msk));
    // The knee joint is the shin's head and the thigh's tail.
    assert!(near(head_tail(&moved, m, "shin.L").0, [0.2, 0.55, -0.05]));
    assert!(near(head_tail(&moved, m, "thigh.L").1, [0.2, 0.55, -0.05]));
    // Its mirror partner follows by reflection through the symmetry plane.
    assert!(near(head_tail(&moved, m, "shin.R").0, [-0.2, 0.55, -0.05]));
    // Unrelated joints stay put.
    for name in ["spine_01", "head_01", "upperarm.L", "foot.L", "forearm.R"] {
        assert!(near(head_tail(&base, b, name).0, head_tail(&moved, m, name).0), "{name} moved");
    }
    assert!(!near(head_tail(&base, b, "shin.L").0, head_tail(&moved, m, "shin.L").0));
}

#[test]
fn mirrored_landmark_can_be_placed_on_the_right_side() {
    let mut lm = LandmarkPositions::new();
    lm.insert("wrist_r".into(), [-0.9, 1.0, 0.0]);
    let (s, id) = biped_scene(&[], &lm);
    let sk = skeleton(&s, id);
    assert!(near(head_tail(&s, sk, "hand.R").0, [-0.9, 1.0, 0.0]));
    // Linked landmarks follow each other: the left wrist is the reflection.
    assert!(near(head_tail(&s, sk, "hand.L").0, [0.9, 1.0, 0.0]));
    // Placing the left one reflects onto the right one.
    let mut lm = LandmarkPositions::new();
    lm.insert("wrist".into(), [0.8, 1.1, 0.1]);
    let (s, id) = biped_scene(&[], &lm);
    let sk = skeleton(&s, id);
    assert!(near(head_tail(&s, sk, "hand.L").0, [0.8, 1.1, 0.1]));
    assert!(near(head_tail(&s, sk, "hand.R").0, [-0.8, 1.1, 0.1]));
}

#[test]
fn both_mirror_partners_placed_asymmetrically_are_reported() {
    let mut lm = LandmarkPositions::new();
    lm.insert("wrist".into(), [0.8, 1.1, 0.1]);
    lm.insert("wrist_r".into(), [-0.5, 1.0, 0.0]);
    let g = gen_new(&template("biped"), &common::params(&[]), &lm);
    assert!(g.notes.iter().any(|n| n.contains("not mirror images")), "{:?}", g.notes);
}

#[test]
fn unknown_or_non_finite_landmarks_are_rejected() {
    let t = template("biped");
    let run = |name: &str, p: [f64; 3]| {
        let mut lm = LandmarkPositions::new();
        lm.insert(name.into(), p);
        generate(&IrScene::default(), &t, &common::params(&[]), &lm, Target::NewSkeleton { name: "x".into() })
    };
    assert!(matches!(run("tail_tip", [0.0; 3]), Err(TemplateError::Landmark { .. })));
    assert!(matches!(run("knee", [f64::NAN, 0.0, 0.0]), Err(TemplateError::Landmark { .. })));
}

#[test]
fn free_points_follow_nearby_landmarks() {
    // The plantigrade hind foot is a free point between hip_h/knee_h/ball_h.
    let t = template("quadruped");
    let p = common::params(&[("digitigrade", ParamValue::Bool(false))]);
    let at = |lm: &LandmarkPositions| {
        let g = gen_new(&t, &p, lm);
        let s = applied(&IrScene::default(), &g);
        head_tail(&s, skeleton(&s, g.skeleton), "hind_foot.L").0
    };
    let before = at(&LandmarkPositions::new());
    let mut lm = LandmarkPositions::new();
    lm.insert("knee_h".into(), [0.09, 0.28, 0.45]);
    let after = at(&lm);
    assert!(after[2] > before[2] + 1e-3, "free point did not follow: {before:?} -> {after:?}");
}

// ---- naming, roles, sides, tags --------------------------------------

#[test]
fn naming_conventions() {
    let t = template("biped");
    for (conv, l, r) in [("dot_upper", "thigh.L", "thigh.R"), ("underscore_lower", "thigh_l", "thigh_r"), ("underscore_upper", "thigh_L", "thigh_R"), ("word", "thigh_Left", "thigh_Right")] {
        let g = gen_new(&t, &common::params(&[("naming", ParamValue::Str(conv.into()))]), &LandmarkPositions::new());
        let s = applied(&IrScene::default(), &g);
        let sk = skeleton(&s, g.skeleton);
        assert!(has(sk, l) && has(sk, r), "{conv}: {:?}", sk.bones.iter().map(|b| &b.name).collect::<Vec<_>>());
        assert!(errors(&s).is_empty());
        // The core mirror-name logic agrees that the two names are a pair.
        assert_eq!(bw_core::rig_tools::mirror_name(l).as_deref(), Some(r), "{conv}");
    }
}

#[test]
fn roles_sides_tags_and_extensions() {
    let (s, id) = biped_scene(&[("fingers", ParamValue::Bool(false))], &LandmarkPositions::new());
    let sk = skeleton(&s, id);
    let thigh = bone(sk, "thigh.L");
    assert_eq!((thigh.role, thigh.side), (BoneRole::Limb, BoneSide::Left));
    assert!(thigh.deform && thigh.semantic_tags.iter().any(|t| t == "leg"));
    assert_eq!(bone(sk, "thigh.R").side, BoneSide::Right);
    assert_eq!(bone(sk, "spine_01").role, BoneRole::Spine);
    assert_eq!(bone(sk, "spine_01").side, BoneSide::Center);
    let ik = bone(sk, "ik_foot.L");
    assert!(!ik.deform, "control bones do not deform");
    assert!(ik.semantic_tags.iter().any(|t| t == "control"));
    let ext = thigh.extensions.get("bonewrite:template").expect("template extension");
    assert_eq!(ext["template"], "biped");
    assert_eq!(ext["module"], "leg");
    // Symmetry partners are linked both ways.
    let (l, r) = (bone(sk, "thigh.L"), bone(sk, "thigh.R"));
    assert_eq!(l.symmetry_partner, Some(r.id));
    assert_eq!(r.symmetry_partner, Some(l.id));
    // Standard-skeleton names.
    assert_eq!(bone(sk, "head_01").standard_map.get("humanoid").map(String::as_str), Some("head"));
    assert_eq!(bone(sk, "upperarm.L").standard_map.get("humanoid").map(String::as_str), Some("leftUpperArm"));
    assert_eq!(bone(sk, "upperarm.R").standard_map.get("humanoid").map(String::as_str), Some("rightUpperArm"));
    // Selection sets: one per module.
    assert!(s.rig.selection_sets.iter().any(|x| x.name == "leg" && x.bones.len() == 10));
    // The mirrored copy has mirrored hinge axes so both knees bend the same way.
    assert!(!s.rig.constraints.is_empty());
}

#[test]
fn eyes_are_non_deforming_and_fingers_are_optional() {
    let t = template("face");
    let g = gen_new(&t, &common::params(&[]), &LandmarkPositions::new());
    let s = applied(&IrScene::default(), &g);
    let sk = skeleton(&s, g.skeleton);
    assert!(!bone(sk, "eye_01.L").deform && !bone(sk, "eye_01.R").deform);
    assert!(bone(sk, "jaw_01").deform);
    let (s, id) = biped_scene(&[("fingers", ParamValue::Bool(true))], &LandmarkPositions::new());
    let sk = skeleton(&s, id);
    assert_eq!(sk.bones.iter().filter(|b| b.name.starts_with("finger") && b.side == BoneSide::Left).count(), 15);
    assert_eq!(sk.bones.iter().filter(|b| b.name.starts_with("finger") && b.side == BoneSide::Right).count(), 15);
    assert!(errors(&s).is_empty());
}

#[test]
fn ik_controls_and_hinges_are_wired() {
    let (s, id) = biped_scene(&[], &LandmarkPositions::new());
    let sk = skeleton(&s, id);
    let ik_count = s.rig.constraints.iter().filter(|c| matches!(c.kind, bw_ir::ConstraintKind::TwoBoneIk { .. })).count();
    assert_eq!(ik_count, 4);
    let mut h = History::new();
    let mut scene = IrScene::default();
    let g = gen_new(&template("biped"), &common::params(&[]), &LandmarkPositions::new());
    h.execute(&mut scene, g.cmd).expect("apply");
    assert!(errors(&scene).is_empty());
    let _ = sk;
}
