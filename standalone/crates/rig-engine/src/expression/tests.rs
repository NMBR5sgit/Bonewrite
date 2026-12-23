use super::presets::{aliases, key};
use super::*;
use bw_ir::{BonePoseOffset, IrBlendShape, IrBone, IrMesh, IrSkeleton, MorphBinding, validate};
use bw_math::{QUAT_IDENTITY, quat_from_axis_angle};
use std::collections::BTreeSet;

fn shape(name: &str, default_weight: f32) -> IrBlendShape {
    IrBlendShape { name: name.into(), position_deltas: vec![[0.0, 1.0, 0.0]; 3], normal_deltas: None, default_weight }
}

fn mesh(id: u32, names: &[&str]) -> IrMesh {
    IrMesh {
        id,
        name: format!("m{id}"),
        positions: vec![[0.0; 3]; 3],
        indices: vec![0, 1, 2],
        blend_shapes: names.iter().map(|n| shape(n, 0.0)).collect(),
        ..Default::default()
    }
}

fn scene_with(names: &[&str]) -> IrScene {
    let mut s = IrScene::default();
    let mut sk = IrSkeleton { id: 4, name: "face".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(10, -1, "head", Trs::IDENTITY, 1.0));
    sk.bones.push(IrBone::new(11, 0, "jaw", Trs { t: [0.0, -0.1, 0.0], ..Trs::IDENTITY }, 0.1));
    sk.recount_roots();
    s.skeletons.push(sk);
    s.meshes.push(mesh(1, names));
    s
}

fn expr(id: u32, name: &str, morphs: &[(u32, &str, f32)]) -> IrExpression {
    let mut x = IrExpression::new(id, name);
    x.morphs = morphs.iter().map(|(m, s, w)| MorphBinding { mesh: *m, shape: (*s).into(), weight: *w }).collect();
    x
}

fn w(pairs: &[(u32, f32)]) -> BTreeMap<u32, f32> {
    pairs.iter().copied().collect()
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-6
}

// ------------------------------------------------------------ presets

#[test]
fn preset_lists_have_exact_counts_and_no_duplicates() {
    assert_eq!(ARKIT_BLENDSHAPES.len(), 52);
    assert_eq!(VRM_PRESETS.len(), 18);
    for list in [&ARKIT_BLENDSHAPES[..], &VRM_PRESETS[..]] {
        let set: BTreeSet<&str> = list.iter().copied().collect();
        assert_eq!(set.len(), list.len(), "duplicates");
        let keys: BTreeSet<String> = list.iter().map(|n| key(n)).collect();
        assert_eq!(keys.len(), list.len(), "normalised keys collide");
    }
    for n in ["eyeBlinkLeft", "jawOpen", "mouthSmileRight", "browInnerUp", "cheekPuff", "noseSneerLeft", "tongueOut"] {
        assert!(ARKIT_BLENDSHAPES.contains(&n), "{n}");
    }
    // Region counts of Apple's list.
    let count = |p: &str| ARKIT_BLENDSHAPES.iter().filter(|n| n.starts_with(p)).count();
    assert_eq!((count("eye"), count("jaw"), count("mouth"), count("brow"), count("cheek"), count("nose"), count("tongue")), (14, 4, 23, 5, 3, 2, 1));
    for n in VRM_PRESETS {
        assert_ne!(vrm_category(n), ExpressionCategory::Custom, "{n}");
    }
    // Alias keys never collide with each other or with a preset key.
    let mut seen: BTreeSet<&str> = VRM_PRESETS.iter().map(|n| Box::leak(key(n).into_boxed_str()) as &str).collect();
    for n in VRM_PRESETS {
        for a in aliases(PresetSet::Vrm, n) {
            assert!(seen.insert(a), "alias {a} collides");
        }
    }
}

#[test]
fn key_normalisation() {
    for raw in ["eyeBlinkLeft", "EyeBlink_Left", "eyeblink.L", "blendShape1.eyeBlink_L", "CTRL_expressions_eyeBlinkLeft", "eye blink left"] {
        assert_eq!(key(raw), "eyeblinkleft", "{raw}");
    }
    assert_eq!(key("jaw_open"), key("JawOpen"));
    assert_eq!(key("L"), "l", "a lone token stays");
}

#[test]
fn arkit_names_map_completely() {
    let s = scene_with(&ARKIT_BLENDSHAPES);
    let (xs, rep) = propose_expressions(&s, PresetSet::Arkit);
    assert_eq!(xs.len(), 52);
    assert_eq!(rep.matched.len(), 52);
    assert!(rep.unmatched.is_empty() && rep.ambiguous.is_empty() && rep.skipped_existing.is_empty());
    assert!(rep.matched.iter().all(|m| m.kind == PresetKind::Exact && m.preset == m.shape));
    let ids: BTreeSet<u32> = xs.iter().map(|x| x.id).collect();
    assert_eq!(ids.len(), 52);
    assert_eq!(xs[0].preset.as_deref(), Some("arkit:eyeBlinkLeft"));
    assert_eq!(xs[0].category, ExpressionCategory::Blink);
    assert_eq!(xs[17].name, "jawOpen");
    // They validate cleanly once applied.
    let mut s = s;
    s.rig.expressions = xs;
    assert!(validate(&s).is_empty(), "{:?}", validate(&s));
}

#[test]
fn mixed_naming_styles_and_vrm_aliases() {
    let s = scene_with(&["Jaw_Open", "mouthSmile.L", "MouthSmile_R", "blendShape1.browInnerUp", "unrelated"]);
    let (xs, rep) = propose_expressions(&s, PresetSet::Arkit);
    let names: Vec<&str> = xs.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["jawOpen", "mouthSmileLeft", "mouthSmileRight", "browInnerUp"]);
    assert_eq!(rep.unmatched.len(), 52 - 4);
    assert!(!rep.unmatched.contains(&"jawOpen".to_string()));

    let s = scene_with(&["Joy", "A", "viseme_ih", "Blink_L", "Blink_R", "lookUp", "unrelated"]);
    let (xs, rep) = propose_expressions(&s, PresetSet::Vrm);
    let got: Vec<(&str, &str, PresetKind)> = rep.matched.iter().map(|m| (m.preset.as_str(), m.shape.as_str(), m.kind)).collect();
    assert_eq!(
        got,
        [
            ("happy", "Joy", PresetKind::Alias),
            ("aa", "A", PresetKind::Alias),
            ("ih", "viseme_ih", PresetKind::Alias),
            ("blinkLeft", "Blink_L", PresetKind::Exact),
            ("blinkRight", "Blink_R", PresetKind::Exact),
            ("lookUp", "lookUp", PresetKind::Exact),
        ]
    );
    assert_eq!(xs.iter().find(|x| x.name == "happy").unwrap().category, ExpressionCategory::Emotion);
    assert_eq!(xs.iter().find(|x| x.name == "aa").unwrap().category, ExpressionCategory::LipSync);
    assert_eq!(xs.iter().find(|x| x.name == "ih").unwrap().preset.as_deref(), Some("vrm:ih"));
    for missing in ["angry", "sad", "ou", "ee", "oh", "blink", "neutral", "lookDown"] {
        assert!(rep.unmatched.contains(&missing.to_string()), "{missing}");
    }
}

#[test]
fn exact_beats_alias_and_ambiguity_is_reported_not_guessed() {
    // "aa" present: the alias "mouthOpen" is not considered.
    let s = scene_with(&["aa", "mouthOpen"]);
    let (_, rep) = propose_expressions(&s, PresetSet::Vrm);
    assert_eq!(rep.matched.len(), 1);
    assert_eq!(rep.matched[0].shape, "aa");
    assert!(rep.ambiguous.is_empty());

    // Two shapes normalising to the same name in one mesh.
    let s = scene_with(&["jawOpen", "jaw_open", "jawLeft"]);
    let (xs, rep) = propose_expressions(&s, PresetSet::Arkit);
    assert_eq!(xs.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["jawLeft"]);
    assert_eq!(rep.ambiguous, [AmbiguousPreset { preset: "jawOpen".into(), mesh: 1, candidates: vec!["jawOpen".into(), "jaw_open".into()] }]);
    assert!(!rep.unmatched.contains(&"jawOpen".to_string()), "ambiguous is not 'unmatched'");

    // Two alias candidates of equal rank.
    let s = scene_with(&["A", "mouthOpen"]);
    let (xs, rep) = propose_expressions(&s, PresetSet::Vrm);
    assert!(xs.is_empty());
    assert_eq!(rep.ambiguous.len(), 1);
    assert_eq!(rep.ambiguous[0].preset, "aa");
}

#[test]
fn multiple_meshes_bind_per_mesh_and_ambiguity_is_per_mesh() {
    let mut s = scene_with(&["jawOpen"]);
    s.meshes.push(mesh(2, &["JawOpen"]));
    s.meshes.push(mesh(3, &["jawOpen", "jaw_open"]));
    s.meshes.push(mesh(4, &[]));
    let (xs, rep) = propose_expressions(&s, PresetSet::Arkit);
    assert_eq!(xs.len(), 1);
    let meshes: Vec<u32> = xs[0].morphs.iter().map(|m| m.mesh).collect();
    assert_eq!(meshes, [1, 2]);
    assert_eq!(rep.ambiguous.len(), 1);
    assert_eq!(rep.ambiguous[0].mesh, 3);
}

#[test]
fn no_shapes_reports_everything_unmatched() {
    let s = scene_with(&[]);
    for (set, n) in [(PresetSet::Arkit, 52), (PresetSet::Vrm, 18)] {
        let (xs, rep) = propose_expressions(&s, set);
        assert!(xs.is_empty());
        assert_eq!(rep.unmatched.len(), n);
        assert!(rep.matched.is_empty() && rep.ambiguous.is_empty());
        assert!(rep.summary().contains(&format!("{n} unmatched")));
    }
    let (xs, rep) = propose_expressions(&IrScene::default(), PresetSet::Vrm);
    assert!(xs.is_empty() && rep.unmatched.len() == 18);
}

#[test]
fn existing_expressions_are_skipped_and_ids_continue() {
    let mut s = scene_with(&["jawOpen", "jawLeft", "jawRight"]);
    s.rig.expressions.push(expr(7, "jawOpen", &[(1, "jawOpen", 1.0)]));
    let mut renamed = expr(3, "my left", &[(1, "jawLeft", 1.0)]);
    renamed.preset = Some("arkit:jawLeft".into());
    s.rig.expressions.push(renamed);
    let (xs, rep) = propose_expressions(&s, PresetSet::Arkit);
    assert_eq!(rep.skipped_existing, ["jawLeft", "jawOpen"]);
    assert_eq!(xs.len(), 1);
    assert_eq!((xs[0].id, xs[0].name.as_str()), (8, "jawRight"));
}

// ------------------------------------------------------------ evaluation

#[test]
fn morph_weights_are_additive_clamped_and_start_from_defaults() {
    let mut s = scene_with(&["a", "b", "c"]);
    s.meshes[0].blend_shapes[2].default_weight = 0.4;
    s.rig.expressions.push(expr(0, "x", &[(1, "a", 0.5), (1, "b", -1.0)]));
    s.rig.expressions.push(expr(1, "y", &[(1, "a", 0.5), (1, "c", 0.5)]));
    s.rig.expressions.push(expr(2, "z", &[(1, "a", 1.0), (9, "a", 1.0), (1, "nope", 1.0)]));
    let r = evaluate_expressions(&s, &BTreeMap::new());
    assert_eq!(r.morph_weights, [vec![0.0, 0.0, 0.4]], "nothing active: defaults");
    let r = evaluate_expressions(&s, &w(&[(0, 1.0), (1, 1.0)]));
    assert!(near(r.morph_weights[0][0], 1.0));
    assert!(near(r.morph_weights[0][1], 0.0), "negative contribution clamps to 0");
    assert!(near(r.morph_weights[0][2], 0.9));
    let r = evaluate_expressions(&s, &w(&[(0, 0.5), (1, 0.25)]));
    assert!(near(r.morph_weights[0][0], 0.375), "{:?}", r.morph_weights);
    assert!(near(r.morph_weights[0][2], 0.525));
    // Out-of-range / non-finite inputs are clamped, stale bindings skipped.
    let r = evaluate_expressions(&s, &w(&[(2, 7.0), (0, f32::NAN), (99, 1.0)]));
    assert_eq!(r.morph_weights, [vec![1.0, 0.0, 0.4]]);
    // Output is aligned with every mesh.
    s.meshes.push(mesh(2, &[]));
    assert_eq!(evaluate_expressions(&s, &BTreeMap::new()).morph_weights.len(), 2);
}

#[test]
fn binary_expressions_snap() {
    let mut s = scene_with(&["a"]);
    let mut x = expr(0, "on_off", &[(1, "a", 1.0)]);
    x.is_binary = true;
    s.rig.expressions.push(x);
    let at = |v: f32| evaluate_expressions(&s, &w(&[(0, v)])).morph_weights[0][0];
    assert_eq!((at(0.0), at(0.5), at(0.51), at(1.0), at(0.2)), (0.0, 0.0, 1.0, 1.0, 0.0));
}

#[test]
fn overrides_block_and_blend_like_vrm() {
    let mut s = scene_with(&["happy", "blink", "aa", "look", "custom"]);
    let mut happy = expr(0, "happy", &[(1, "happy", 1.0)]);
    happy.category = ExpressionCategory::Emotion;
    happy.override_blink = ExpressionOverride::Block;
    happy.override_mouth = ExpressionOverride::Blend;
    happy.override_look_at = ExpressionOverride::Blend;
    let mut blink = expr(1, "blink", &[(1, "blink", 1.0)]);
    blink.category = ExpressionCategory::Blink;
    let mut aa = expr(2, "aa", &[(1, "aa", 1.0)]);
    aa.category = ExpressionCategory::LipSync;
    let mut look = expr(3, "look", &[(1, "look", 1.0)]);
    look.category = ExpressionCategory::LookAt;
    let custom = expr(4, "custom", &[(1, "custom", 1.0)]);
    s.rig.expressions = vec![happy, blink, aa, look, custom];
    let all = |h: f32| evaluate_expressions(&s, &w(&[(0, h), (1, 1.0), (2, 1.0), (3, 1.0), (4, 1.0)])).morph_weights.remove(0);

    assert_eq!(all(0.0), [0.0, 1.0, 1.0, 1.0, 1.0], "inactive overrider changes nothing");
    let r = all(0.25);
    assert!(near(r[0], 0.25) && near(r[1], 0.0), "block mutes blink as soon as happy > 0: {r:?}");
    assert!(near(r[2], 0.75) && near(r[3], 0.75), "blend scales by 1 - weight: {r:?}");
    assert!(near(r[4], 1.0), "custom is never overridden");

    // Two blenders multiply; an expression never overrides itself.
    let mut sad = expr(5, "sad", &[]);
    sad.override_mouth = ExpressionOverride::Blend;
    sad.category = ExpressionCategory::LipSync;
    s.rig.expressions.push(sad);
    let r = evaluate_expressions(&s, &w(&[(0, 0.5), (2, 1.0), (5, 0.5)])).morph_weights.remove(0);
    assert!(near(r[2], 0.25), "{r:?}");
    let r = evaluate_expressions(&s, &w(&[(5, 1.0)])).morph_weights.remove(0);
    assert_eq!(r[2], 0.0);
}

#[test]
fn override_applies_to_bone_offsets_too() {
    let mut s = scene_with(&["a"]);
    let mut emotion = expr(0, "e", &[]);
    emotion.override_mouth = ExpressionOverride::Block;
    let mut mouth = expr(1, "aa", &[]);
    mouth.category = ExpressionCategory::LipSync;
    mouth.bones.push(BonePoseOffset { skeleton: 4, bone: 11, offset: Trs { t: [0.0, -0.05, 0.0], ..Trs::IDENTITY } });
    s.rig.expressions = vec![emotion, mouth];
    assert_eq!(evaluate_expressions(&s, &w(&[(1, 1.0)])).bone_offsets.len(), 1);
    assert!(evaluate_expressions(&s, &w(&[(0, 0.1), (1, 1.0)])).bone_offsets.is_empty());
}

#[test]
fn bone_offsets_scale_combine_and_compose_onto_pose() {
    let mut s = scene_with(&[]);
    let rot = quat_from_axis_angle([1.0, 0.0, 0.0], 0.8);
    let mut open = IrExpression::new(0, "open");
    open.bones.push(BonePoseOffset { skeleton: 4, bone: 11, offset: Trs { t: [0.0, -0.02, 0.0], r: rot, s: [1.0, 3.0, 1.0] } });
    let mut wide = IrExpression::new(1, "wide");
    wide.bones.push(BonePoseOffset { skeleton: 4, bone: 11, offset: Trs { t: [0.01, 0.0, 0.0], r: rot, s: [1.0, 1.0, 1.0] } });
    wide.bones.push(BonePoseOffset { skeleton: 4, bone: 10, offset: Trs { t: [0.0, 0.0, 0.5], ..Trs::IDENTITY } });
    wide.bones.push(BonePoseOffset { skeleton: 4, bone: 99, offset: Trs::IDENTITY }); // stale: skipped
    wide.bones.push(BonePoseOffset { skeleton: 4, bone: 10, offset: Trs { t: [f64::NAN, 0.0, 0.0], ..Trs::IDENTITY } }); // invalid: skipped
    s.rig.expressions = vec![open, wide];

    // Half weight: translation, slerp'd rotation and interpolated scale halve.
    let r = evaluate_expressions(&s, &w(&[(0, 0.5)]));
    assert_eq!(r.bone_offsets.len(), 1);
    let o = r.bone_offsets[0];
    assert_eq!((o.key, o.skeleton_index, o.bone_index), (BoneKey { skeleton: 4, bone: 11 }, 0, 1));
    assert!((o.offset.t[1] + 0.01).abs() < 1e-12 && (o.offset.s[1] - 2.0).abs() < 1e-12);
    let half = quat_from_axis_angle([1.0, 0.0, 0.0], 0.4);
    assert!(o.offset.r.iter().zip(half).all(|(a, b)| (a - b).abs() < 1e-9));
    assert_eq!(evaluate_expressions(&s, &w(&[(0, 0.0)])).bone_offsets, []);

    // Both at full weight: translations add, rotations compose (0.8 + 0.8), sorted by bone.
    let r = evaluate_expressions(&s, &w(&[(0, 1.0), (1, 1.0)]));
    assert_eq!(r.bone_offsets.iter().map(|o| o.bone_index).collect::<Vec<_>>(), [0, 1]);
    let jaw = r.bone_offsets[1].offset;
    assert!((jaw.t[0] - 0.01).abs() < 1e-12 && (jaw.t[1] + 0.02).abs() < 1e-12);
    let full = quat_from_axis_angle([1.0, 0.0, 0.0], 1.6);
    assert!(jaw.r.iter().zip(full).all(|(a, b)| (a - b).abs() < 1e-9));
    assert!((jaw.s[1] - 3.0).abs() < 1e-12);

    // Compose onto a pose that is already moved.
    let mut pose = ScenePose::rest(&s);
    pose.skeletons[0].locals[1].t = [1.0, 2.0, 3.0];
    pose.skeletons[0].locals[1].r = quat_from_axis_angle([0.0, 1.0, 0.0], 0.3);
    pose.skeletons[0].locals[1].s = [2.0, 2.0, 2.0];
    let before = pose.clone();
    apply_to_pose(&mut pose, &r);
    let l = pose.skeletons[0].locals[1];
    assert!((l.t[0] - 1.01).abs() < 1e-12 && (l.t[1] - 1.98).abs() < 1e-12 && (l.t[2] - 3.0).abs() < 1e-12);
    assert!((l.s[1] - 6.0).abs() < 1e-12 && (l.s[0] - 2.0).abs() < 1e-12);
    let want = quat_mul(before.skeletons[0].locals[1].r, full);
    assert!(l.r.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-9), "post-multiplied");
    assert!((l.r.iter().map(|v| v * v).sum::<f64>() - 1.0).abs() < 1e-12);
    assert_eq!(pose.skeletons[0].locals[0].t, [0.0, 0.0, 0.5], "head moved by 'wide'");

    // No expression active = identity composition.
    let mut p = ScenePose::rest(&s);
    apply_to_pose(&mut p, &evaluate_expressions(&s, &BTreeMap::new()));
    assert_eq!(p, ScenePose::rest(&s));
    // An out-of-range offset cannot panic.
    let bad = ExpressionResult { morph_weights: vec![], bone_offsets: vec![BoneOffset { key: BoneKey { skeleton: 0, bone: 0 }, skeleton_index: 5, bone_index: 9, offset: Trs::IDENTITY }] };
    apply_to_pose(&mut p, &bad);
    assert_eq!(p.skeletons[0].locals[0].r, QUAT_IDENTITY);
}

#[test]
fn evaluation_is_deterministic_and_feeds_the_deformer() {
    let mut s = scene_with(&["up"]);
    s.rig.expressions.push(expr(0, "up", &[(1, "up", 1.0)]));
    let weights = w(&[(0, 0.5)]);
    let a = evaluate_expressions(&s, &weights);
    assert_eq!(a, evaluate_expressions(&s, &weights));
    let mut out = crate::Deformed::default();
    crate::deform_mesh(&s, 0, &ScenePose::rest(&s), Some(&a.morph_weights[0]), None, &mut out);
    assert!(out.morphed.iter().all(|p| (p[1] - 0.5).abs() < 1e-6), "{:?}", out.morphed);
}
