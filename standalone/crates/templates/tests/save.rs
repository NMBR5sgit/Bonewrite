//! Save as template (ADR-0073): skeleton -> template -> skeleton.

use std::collections::BTreeMap;

use bw_ir::{ConstraintKind, IrBone, IrConstraint, IrScene, IrSkeleton, Range, Target as IrTarget};
use bw_math::{Trs, Vec3, length, mat4_transform_point, sub};
use bw_templates::{LandmarkPositions, ParamValue, ParamValues, Target, Template, builtin, generate, load_dir, save_template};

fn ends(sk: &IrSkeleton) -> BTreeMap<String, (Vec3, Vec3)> {
    let w = sk.world_rest_matrices();
    sk.bones.iter().zip(&w).map(|(b, m)| (b.name.clone(), ([m[12], m[13], m[14]], mat4_transform_point(m, [0.0, b.length, 0.0])))).collect()
}

fn generated(t: &Template, params: &ParamValues, landmarks: &LandmarkPositions) -> IrScene {
    let g = generate(&IrScene::default(), t, params, landmarks, Target::NewSkeleton { name: "rig".into() }).expect("generates");
    let mut s = IrScene::default();
    g.cmd.apply(&mut s).expect("applies");
    s
}

#[test]
fn biped_round_trip_reproduces_the_skeleton() {
    let biped = builtin().find("biped").expect("biped").clone();
    let mut params = ParamValues::default();
    params.0.insert("size".into(), ParamValue::Float(1.62));
    params.0.insert("fingers".into(), ParamValue::Bool(true));
    let src = generated(&biped, &params, &LandmarkPositions::new());
    let sk = &src.skeletons[0];
    let names: Vec<&str> = sk.bones.iter().map(|b| b.name.as_str()).collect();
    let landmarks = vec![
        "thigh.L".to_string(),
        "thigh.R".to_string(),
        "spine_01".to_string(),
        "hand.L".to_string(),
        "hand.R".to_string(),
        "foot.L".to_string(),
        "foot.R".to_string(),
        "head_01#tail".to_string(),
    ];
    let saved = save_template(&src, sk.id, "my_biped", "My biped", &landmarks).unwrap_or_else(|e| panic!("{e}; bones {names:?}"));
    eprintln!(
        "biped round trip: {} modules, {} landmarks, max joint error {:.3e} m; notes: {:?}",
        saved.template.modules.len(),
        saved.template.landmarks.len(),
        saved.max_joint_error,
        saved.notes
    );
    assert!(saved.max_joint_error < 1e-5, "{}", saved.max_joint_error);
    assert!(
        (saved.template.reference_size
            - (ends(sk).values().flat_map(|(h, t)| [h[1], t[1]]).fold(f64::MIN, f64::max)
                - ends(sk).values().flat_map(|(h, t)| [h[1], t[1]]).fold(f64::MAX, f64::min)))
        .abs()
            < 1e-9
    );

    // The text loads through the normal loader and regenerates the same
    // names, hierarchy, joints and IK at the default size.
    let dir = std::env::temp_dir().join(format!("bw_templates_save_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("my_biped.toml"), &saved.text).unwrap();
    let report = load_dir(&dir).expect("loads");
    assert!(report.is_clean(), "{:?}", report.errors);
    let t = report.find("my_biped").expect("listed").clone();
    let _ = std::fs::remove_dir_all(&dir);
    let out = generated(&t, &ParamValues::default(), &LandmarkPositions::new());
    let (a, b) = (ends(sk), ends(&out.skeletons[0]));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "same bone names");
    let mut worst: f64 = 0.0;
    for (n, (h, tl)) in &a {
        let (h2, t2) = b[n];
        worst = worst.max(length(sub(*h, h2)));
        if !n.starts_with("ik_") && !n.contains("_ik") {
            worst = worst.max(length(sub(*tl, t2)));
        }
    }
    assert!(worst < 1e-5, "{worst}");
    let parent = |sk: &IrSkeleton| {
        sk.bones
            .iter()
            .map(|b| (b.name.clone(), (usize::try_from(b.parent_index).ok().map(|p| sk.bones[p].name.clone()), b.side, b.role, b.deform)))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(parent(sk), parent(&out.skeletons[0]));
    let iks = |s: &IrScene| s.rig.constraints.iter().filter(|c| matches!(c.kind, ConstraintKind::TwoBoneIk { .. })).count();
    assert_eq!(iks(&src), iks(&out));
    let kinds = |s: &IrScene| {
        let mut v: Vec<String> = s.rig.constraints.iter().map(|c| format!("{:?}", std::mem::discriminant(&c.kind))).collect();
        v.sort();
        v
    };
    assert_eq!(kinds(&src), kinds(&out), "same constraint types");

    // Its landmarks fit it: moving the left hand moves only what follows it.
    let mut placed = LandmarkPositions::new();
    let hand = t.landmarks.iter().find(|l| l.name == "hand.L").expect("hand landmark");
    placed.insert("hand.L".into(), [hand.pos[0] + 0.1, hand.pos[1], hand.pos[2]]);
    let moved = generated(&t, &ParamValues::default(), &placed);
    let m = ends(&moved.skeletons[0]);
    assert!(length(sub(m["hand.L"].0, placed["hand.L"])) < 1e-9);
}

#[test]
fn unsupported_rig_data_is_listed_not_dropped_silently() {
    let mut sk = IrSkeleton { id: 0, name: "arm".into(), bones: Vec::new(), root_count: 0 };
    let at = |t: Vec3| Trs { t, ..Trs::IDENTITY };
    sk.bones.push(IrBone::new(0, -1, "base", at([0.0, 0.0, 0.0]), 0.5));
    sk.bones.push(IrBone::new(1, 0, "upper", at([0.0, 0.5, 0.0]), 0.4));
    sk.bones.push(IrBone::new(2, 1, "lower", at([0.0, 0.4, 0.0]), 0.3));
    sk.bones.push(IrBone::new(3, 0, "side.L", at([0.2, 0.1, 0.0]), 0.2));
    sk.bones[3].side = bw_ir::BoneSide::Left;
    sk.bones[2].limits = Some(bw_ir::JointLimits { lower: -1.0, upper: 1.0 });
    sk.recount_roots();
    let mut scene = IrScene { skeletons: vec![sk], ..IrScene::default() };
    let key = |bone| bw_ir::BoneKey { skeleton: 0, bone };
    let c = |id, name: &str, bone, kind| IrConstraint {
        id,
        name: name.into(),
        owner: key(bone),
        enabled: true,
        influence: 1.0,
        kind,
        properties: Default::default(),
    };
    scene.rig.constraints.push(c(
        1,
        "elbow",
        2,
        ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: 0.0, max: 2.0 }), spring: None, damping: None },
    ));
    scene.rig.constraints.push(c(
        2,
        "keep",
        1,
        ConstraintKind::Distance { target: IrTarget::Point { position: [1.0, 0.0, 0.0] }, range: Range { min: 0.1, max: 0.5 } },
    ));
    let saved = save_template(&scene, 0, "arm", "Arm", &["lower#tail".to_string()]).expect("saves");
    let notes = saved.notes.join("\n");
    assert!(notes.contains("'keep' (distance) cannot be expressed"), "{notes}");
    assert!(notes.contains("joint limit"), "{notes}");
    assert!(saved.max_joint_error < 1e-9, "{}", saved.max_joint_error);
    assert!(saved.template.modules.iter().any(|m| m.constraints.iter().any(|c| c.kind == "hinge")));
    assert_eq!(saved.template.landmarks[0].name, "lower_tail");
    // Deterministic text.
    assert_eq!(save_template(&scene, 0, "arm", "Arm", &["lower#tail".to_string()]).unwrap().text, saved.text);
    // Unknown landmark joints are an error.
    assert!(save_template(&scene, 0, "arm", "Arm", &["nope".to_string()]).is_err());
}
