//! Plugin ABI v3 (ADR-0053): the rig data JSON channel. Round trips of
//! every field, id <-> ABI reference conversion, rejection and reporting
//! of bad input, the version gate, and the version-aware export report.

use super::*;
use crate::scene_api::{HostScene, host_table};
use bw_core::Category;
use bw_ir::*;
use bw_math::Trs;
use bw_plugin_abi::sdk::{Host, SceneReader, SceneWriter};
use serde_json::{Value, json};

/// Ids deliberately differ from handles / indices, so every conversion
/// is visible: skeletons 7 and 3, meshes 5 and 2, nodes 9 and 4, bone ids
/// 10/20/30 and 100/200.
fn base_scene() -> IrScene {
    let mut s = IrScene::default();
    let shape = |n: &str| IrBlendShape { name: n.into(), position_deltas: vec![[0.0; 3]; 3], normal_deltas: None, default_weight: 0.0 };
    let tri = vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    s.meshes.push(IrMesh { id: 5, name: "body".into(), positions: tri.clone(), indices: vec![0, 1, 2], blend_shapes: vec![shape("smile"), shape("blink")], ..Default::default() });
    s.meshes.push(IrMesh { id: 2, name: "head".into(), positions: tri, indices: vec![0, 1, 2], blend_shapes: vec![shape("aa")], ..Default::default() });
    let up = Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY };
    let mut body = IrSkeleton { id: 7, name: "body".into(), bones: vec![IrBone::new(10, -1, "hips", Trs::IDENTITY, 1.0), IrBone::new(20, 0, "leftArm", up, 1.0), IrBone::new(30, 0, "rightArm", up, 1.0)], root_count: 0 };
    body.recount_roots();
    let mut face = IrSkeleton { id: 3, name: "face".into(), bones: vec![IrBone::new(100, -1, "jaw", Trs::IDENTITY, 1.0), IrBone::new(200, 0, "tip", up, 1.0)], root_count: 0 };
    face.recount_roots();
    s.skeletons = vec![body, face];
    let node = |id, name: &str, mesh, skeleton| IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true };
    s.nodes = vec![node(9, "body", Some(5), Some(7)), node(4, "head", Some(2), Some(3))];
    s
}

fn trs_json(r: [f64; 4]) -> Value {
    json!({ "t": [0.0, 0.0, 0.0], "r": r, "s": [1.0, 1.0, 1.0] })
}

/// Every field type, in ABI terms (handles and indices).
fn full_input() -> Value {
    json!({
        "schema": "bonewrite.rig/1",
        "bones": [
            {
                "skeleton": 0, "bone": 1,
                "side": "left",
                "semantic_tags": ["arm", "upper"],
                "standard_map": { "humanoid": "leftUpperArm", "vrm": "leftUpperArm" },
                "limits": { "lower": -1.0, "upper": 1.5 },
                "symmetry_partner": 2,
                "display": { "shape": "circle", "color": [1.0, 0.0, 0.0, 1.0], "size": 2.0, "hidden": false, "collections": ["arms"] },
                "envelope": { "head_radius": 0.1, "tail_radius": 0.05, "falloff": 0.2 },
                "extensions": { "vrm:spring": { "stiffness": 0.5 } }
            },
            { "skeleton": 0, "bone": 2, "side": "right", "symmetry_partner": 1, "standard_map": { "humanoid": "rightUpperArm" } },
            { "skeleton": 1, "bone": 0, "standard_map": { "humanoid": "jaw" }, "side": "center" }
        ],
        "rig": {
            "constraints": [
                { "id": 0, "name": "ik", "owner": { "skeleton": 0, "bone": 1 },
                  "kind": { "type": "two_bone_ik", "target": { "kind": "bone", "skeleton": 1, "bone": 1 }, "pole": { "kind": "node", "node": 1 } } },
                { "id": 1, "name": "aim", "owner": { "skeleton": 1, "bone": 0 }, "influence": 0.5,
                  "kind": { "type": "aim", "target": { "kind": "point", "position": [0.0, 1.0, 0.0] } } },
                { "id": 2, "name": "drv", "owner": { "skeleton": 1, "bone": 1 },
                  "kind": { "type": "driver", "source": { "kind": "bone", "skeleton": 0, "bone": 2, "channel": "rotate_x" }, "channel": "rotate_z", "ratio": 2.0 } },
                { "id": 3, "name": "space", "owner": { "skeleton": 0, "bone": 2 }, "enabled": false,
                  "kind": { "type": "child_of", "spaces": [{ "kind": "bone", "skeleton": 0, "bone": 0 }, { "kind": "node", "node": 0 }],
                            "offsets": [trs_json([0.0, 0.0, 0.0, 1.0]), trs_json([0.0, 0.0, 0.0, 1.0])], "active": 1 } },
                { "id": 4, "name": "hinge", "owner": { "skeleton": 1, "bone": 1 }, "properties": { "urdf:effort": 3.0 },
                  "kind": { "type": "hinge", "axis": [1.0, 0.0, 0.0], "limits": { "min": -0.5, "max": 0.5 } } },
                { "id": 5, "name": "smile_drv", "owner": { "skeleton": 1, "bone": 0 },
                  "kind": { "type": "driver", "source": { "kind": "attribute", "name": "smile" }, "channel": "rotate_x" } }
            ],
            "opaque_constraints": [{ "type": "future_kind", "x": 1 }],
            "attributes": [{ "name": "smile", "value": 0.25, "default": 0.0, "range": { "min": 0.0, "max": 1.0 } }],
            "selection_sets": [{ "name": "arms", "bones": [{ "skeleton": 0, "bone": 1 }, { "skeleton": 0, "bone": 2 }] }],
            "symmetry": { "normal": [1.0, 0.0, 0.0], "offset": 0.1, "tolerance": 0.01, "linked": true },
            "expressions": [{
                "id": 0, "name": "happy", "category": "emotion", "override_blink": "blend", "preset": "vrm:happy",
                "morphs": [{ "mesh": 0, "morph": 0, "weight": 1.0 }, { "mesh": 1, "morph": 0, "weight": 0.5 }],
                "bones": [{ "skeleton": 1, "bone": 0, "offset": trs_json([0.0, 0.0, 0.6, 0.8]) }]
            }],
            "rigid": [{ "mesh": 1, "island": null, "skeleton": 1, "bone": 1 }]
        }
    })
}

fn set(table: &RigHost, hs: &mut HostScene, v: &str) -> Result<(), i32> {
    // SAFETY: valid table for this scope.
    let host = unsafe { Host::from_raw(table) }.unwrap();
    SceneWriter::new(host, hs.as_raw()).set_rig_json(v)
}

fn get(table: &RigHost, hs: &mut HostScene) -> Option<String> {
    // SAFETY: valid table for this scope.
    let host = unsafe { Host::from_raw(table) }.unwrap();
    SceneReader::new(host, hs.as_raw()).rig_json()
}

fn codes(r: &FidelityReport, c: Category) -> Vec<String> {
    r.entries.iter().filter(|e| e.category == c).map(|e| e.code.clone()).collect()
}

#[test]
fn v3_round_trips_every_rig_field_with_id_conversion() {
    let table = host_table(RIG_API_V3);
    let mut hs = HostScene::new(base_scene(), true, FidelityReport::default());
    assert_eq!(set(&table, &mut hs, &full_input().to_string()), Ok(()));
    assert!(hs.report.entries.is_empty(), "clean input reports nothing: {}", hs.report.to_text());

    // ABI handles / indices became IR ids.
    let sc = &hs.scene;
    let arm = &sc.skeletons[0].bones[1];
    assert_eq!((arm.side, arm.symmetry_partner, arm.limits), (BoneSide::Left, Some(30), Some(JointLimits { lower: -1.0, upper: 1.5 })));
    assert_eq!(arm.standard_map.get("humanoid").map(String::as_str), Some("leftUpperArm"));
    assert_eq!(arm.semantic_tags, ["arm", "upper"]);
    assert_eq!((arm.display.shape, arm.display.color, arm.display.collections.as_slice()), (BoneShape::Circle, Some([1.0, 0.0, 0.0, 1.0]), ["arms".to_string()].as_slice()));
    assert_eq!(arm.envelope, Some(Envelope { head_radius: 0.1, tail_radius: 0.05, falloff: 0.2 }));
    assert_eq!(arm.extensions["vrm:spring"], json!({ "stiffness": 0.5 }));
    assert_eq!(sc.skeletons[0].bones[2].symmetry_partner, Some(20));
    assert_eq!(sc.skeletons[1].bones[0].side, BoneSide::Center);
    assert_eq!(sc.skeletons[0].bones[0], base_scene().skeletons[0].bones[0], "bones not listed are unchanged");

    let rig = &sc.rig;
    assert_eq!(rig.constraints.len(), 6);
    assert_eq!(rig.constraints[0].owner, BoneKey { skeleton: 7, bone: 20 });
    assert_eq!(rig.constraints[0].kind, ConstraintKind::TwoBoneIk { target: Target::Bone { skeleton: 3, bone: 200 }, pole: Some(Target::Node { node: 4 }) });
    assert_eq!(rig.constraints[1].influence, 0.5);
    match &rig.constraints[2].kind {
        ConstraintKind::Driver { source, ratio, .. } => assert_eq!((source, *ratio), (&DriverSource::Bone { skeleton: 7, bone: 30, channel: Channel::RotateX }, 2.0)),
        k => panic!("{k:?}"),
    }
    match &rig.constraints[3].kind {
        ConstraintKind::ChildOf { spaces, active, .. } => assert_eq!((spaces.as_slice(), *active), ([Target::Bone { skeleton: 7, bone: 10 }, Target::Node { node: 9 }].as_slice(), 1)),
        k => panic!("{k:?}"),
    }
    assert!(!rig.constraints[3].enabled);
    assert_eq!(rig.constraints[4].properties["urdf:effort"], json!(3.0));
    assert_eq!(rig.opaque_constraints, [json!({ "type": "future_kind", "x": 1 })]);
    assert_eq!(rig.attributes[0], IrAttribute { name: "smile".into(), value: 0.25, default: 0.0, range: Some(Range { min: 0.0, max: 1.0 }) });
    assert_eq!(rig.selection_sets[0].bones, [BoneKey { skeleton: 7, bone: 20 }, BoneKey { skeleton: 7, bone: 30 }]);
    assert_eq!(rig.symmetry, SymmetrySettings { normal: [1.0, 0.0, 0.0], offset: 0.1, tolerance: 0.01, linked: true });
    let x = &rig.expressions[0];
    assert_eq!((x.category, x.override_blink, x.preset.as_deref()), (ExpressionCategory::Emotion, ExpressionOverride::Blend, Some("vrm:happy")));
    assert_eq!(x.morphs, [MorphBinding { mesh: 5, shape: "smile".into(), weight: 1.0 }, MorphBinding { mesh: 2, shape: "aa".into(), weight: 0.5 }]);
    assert_eq!(x.bones, [BonePoseOffset { skeleton: 3, bone: 100, offset: Trs { r: [0.0, 0.0, 0.6, 0.8], ..Trs::IDENTITY } }]);
    assert_eq!(rig.rigid, [IrRigidAttachment { mesh: 2, island: None, skeleton: 3, bone_id: 200 }]);
    let errors: Vec<_> = bw_ir::validate(sc).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
    assert!(errors.is_empty(), "{errors:?}");

    // Get: everything, in ABI terms, deterministic.
    let text = get(&table, &mut hs).unwrap();
    assert_eq!(get(&table, &mut hs).unwrap(), text, "deterministic");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["schema"], "bonewrite.rig/1");
    assert_eq!(v["unresolved"], json!([]));
    assert_eq!(v["bones"].as_array().unwrap().len(), 5, "every bone of every skeleton");
    let input = full_input();
    let b1 = &v["bones"][1];
    for k in ["skeleton", "bone", "side", "semantic_tags", "standard_map", "limits", "symmetry_partner", "envelope", "extensions"] {
        assert_eq!(b1[k], input["bones"][0][k], "bones[1].{k}");
    }
    assert_eq!(v["bones"][0]["side"], "none");
    assert_eq!(v["bones"][0]["symmetry_partner"], Value::Null);
    assert_eq!((&v["bones"][3]["skeleton"], &v["bones"][3]["bone"]), (&json!(1), &json!(0)));
    let r = &v["rig"];
    assert_eq!(r["constraints"][0]["owner"], json!({ "skeleton": 0, "bone": 1 }));
    assert_eq!(r["constraints"][0]["kind"], input["rig"]["constraints"][0]["kind"]);
    assert_eq!(r["constraints"][2]["kind"]["source"], input["rig"]["constraints"][2]["kind"]["source"]);
    assert_eq!(r["constraints"][3]["kind"]["spaces"], input["rig"]["constraints"][3]["kind"]["spaces"]);
    for k in ["opaque_constraints", "attributes", "selection_sets", "symmetry", "rigid"] {
        assert_eq!(r[k], input["rig"][k], "rig.{k}");
    }
    assert_eq!(r["expressions"][0]["morphs"], input["rig"]["expressions"][0]["morphs"]);
    assert_eq!(r["expressions"][0]["bones"], input["rig"]["expressions"][0]["bones"]);

    // Set(get) on a fresh scene reproduces the same IR (round trip).
    let mut again = HostScene::new(base_scene(), true, FidelityReport::default());
    assert_eq!(set(&table, &mut again, &text), Ok(()));
    assert!(again.report.entries.is_empty(), "{}", again.report.to_text());
    assert_eq!(again.scene, hs.scene);
}

#[test]
fn get_lists_references_without_an_abi_equivalent() {
    let mut s = base_scene();
    s.skeletons[0].bones[1].symmetry_partner = Some(99);
    s.rig.selection_sets.push(SelectionSet { name: "set".into(), bones: vec![BoneKey { skeleton: 7, bone: 10 }, BoneKey { skeleton: 7, bone: 11 }] });
    let fixed = |owner| IrConstraint { id: 0, name: "c".into(), owner, enabled: true, influence: 1.0, kind: ConstraintKind::Fixed, properties: Default::default() };
    s.rig.constraints.push(fixed(BoneKey { skeleton: 8, bone: 10 }));
    s.rig.constraints.push(fixed(BoneKey { skeleton: 3, bone: 100 }));
    let mut x = IrExpression::new(0, "x");
    x.morphs.push(MorphBinding { mesh: 5, shape: "gone".into(), weight: 1.0 });
    x.morphs.push(MorphBinding { mesh: 5, shape: "blink".into(), weight: 1.0 });
    s.rig.expressions.push(x);
    s.rig.rigid.push(IrRigidAttachment { mesh: 6, island: Some(1), skeleton: 7, bone_id: 10 });

    let v = rig_json::to_json(&s);
    let u = rig_json::unresolved(&s);
    assert_eq!(u.len(), 5, "{u:#?}");
    assert_eq!(v["unresolved"].as_array().unwrap().len(), 5);
    assert_eq!(v["bones"][1]["symmetry_partner"], Value::Null);
    assert_eq!(v["rig"]["selection_sets"][0]["bones"], json!([{ "skeleton": 0, "bone": 0 }]));
    assert_eq!(v["rig"]["constraints"].as_array().unwrap().len(), 1);
    assert_eq!(v["rig"]["constraints"][0]["owner"], json!({ "skeleton": 1, "bone": 0 }));
    assert_eq!(v["rig"]["expressions"][0]["morphs"], json!([{ "mesh": 0, "morph": 1, "weight": 1.0 }]));
    assert_eq!(v["rig"]["rigid"], json!([]));

    // A v3 exporter is told by the host what it could not receive.
    let mut r = FidelityReport::new("export", "x");
    report_unexposed_for(&s, RIG_API_V3, &mut r);
    assert_eq!(codes(&r, Category::Dropped), ["EXPORT_RIG_REFERENCES_UNRESOLVED"]);
    assert!(r.entries[0].message.starts_with("5 rig reference(s)"), "{}", r.entries[0].message);
}

#[test]
fn spring_constraints_reach_plugins_and_come_back() {
    // ADR-0078: a plugin sees unbaked spring settings like any other kind.
    let mut s = base_scene();
    let kind = ConstraintKind::Spring { stiffness: 80.0, damping: 0.4, mass: 2.0, gravity: [0.0, -9.81, 0.0], rotation_limit: Some(1.0), translation_limit: Some(0.05) };
    s.rig.constraints.push(IrConstraint { id: 0, name: "tail".into(), owner: BoneKey { skeleton: 7, bone: 10 }, enabled: true, influence: 1.0, kind, properties: Default::default() });
    let v = rig_json::to_json(&s);
    let k = &v["rig"]["constraints"][0]["kind"];
    assert_eq!(k["type"], "spring");
    assert_eq!((k["stiffness"].as_f64(), k["mass"].as_f64(), k["translation_limit"].as_f64()), (Some(80.0), Some(2.0), Some(0.05)));
    let mut back = base_scene();
    let mut report = FidelityReport::default();
    assert_eq!(rig_json::apply(&mut back, &mut report, &v.to_string()), bw_plugin_abi::RIG_OK, "{}", report.to_text());
    assert_eq!(back.rig.constraints, s.rig.constraints);
}

#[test]
fn pose_drivers_reach_plugins_in_abi_terms_and_come_back() {
    // ADR-0078: bones as skeleton/bone indices, shapes as mesh/morph indices.
    let mut s = base_scene();
    let bent = bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 1.0);
    s.rig.pose_drivers.push(IrPoseDriver {
        id: 4,
        name: "shoulder".into(),
        bone: BoneKey { skeleton: 7, bone: 20 },
        enabled: true,
        mode: PoseDriverMode::Swing,
        radius: Some(0.8),
        poses: vec![DriverPose { rotation: bent, morphs: vec![MorphBinding { mesh: 5, shape: "blink".into(), weight: 0.5 }], bones: vec![bw_ir::BoneScaleBinding { bone: BoneKey { skeleton: 7, bone: 10 }, scale: [1.5, 1.0, 1.0], weight: 0.75 }] }],
    });
    let v = rig_json::to_json(&s);
    let d = &v["rig"]["pose_drivers"][0];
    assert_eq!(d["bone"], json!({ "skeleton": 0, "bone": 1 }));
    assert_eq!(d["mode"], "swing");
    assert_eq!(d["poses"][0]["morphs"], json!([{ "mesh": 0, "morph": 1, "weight": 0.5 }]));
    // ADR-0090: scaled bones in ABI indices too.
    assert_eq!(d["poses"][0]["bones"], json!([{ "bone": { "skeleton": 0, "bone": 0 }, "scale": [1.5, 1.0, 1.0], "weight": 0.75 }]));
    let mut back = base_scene();
    let mut report = FidelityReport::default();
    assert_eq!(rig_json::apply(&mut back, &mut report, &v.to_string()), bw_plugin_abi::RIG_OK, "{}", report.to_text());
    assert_eq!(back.rig.pose_drivers, s.rig.pose_drivers);
    // Scenes without drivers send no key, so older plugins see no change.
    assert!(rig_json::to_json(&base_scene())["rig"].get("pose_drivers").is_none());
    // A driver on a missing bone is listed as unresolved, not sent.
    s.rig.pose_drivers[0].bone.bone = 99;
    let v = rig_json::to_json(&s);
    assert!(v["rig"].get("pose_drivers").is_none());
    assert!(v["unresolved"].as_array().unwrap().iter().any(|u| u.as_str().unwrap().contains("rig.pose_drivers")));
}

#[test]
fn ik_fk_and_pose_library_reach_plugins_and_come_back() {
    let mut s = base_scene();
    s.rig.ik_fk.push(IrIkFk { upper: BoneKey { skeleton: 7, bone: 10 }, lower: BoneKey { skeleton: 7, bone: 20 }, blend: 0.5 });
    s.rig.stretch.push(IrStretch { upper: BoneKey { skeleton: 7, bone: 10 }, lower: BoneKey { skeleton: 7, bone: 20 }, max: 1.5, squash: true });
    s.rig.pose_library.push(IrLibraryPose {
        id: 2,
        name: "T-pose".into(),
        bones: vec![LibraryBonePose { skeleton: 7, bone: 10, pose: Trs { t: [0.1, 0.0, 0.0], ..Trs::IDENTITY } }],
    });
    s.rig.nla_tracks.push(IrNlaTrack {
        name: "body".into(),
        strips: vec![IrNlaStrip { clip: "walk".into(), start: 0.5, scale: 2.0, blend: NlaBlend::Add, fade_in: 0.25, fade_out: 0.5 }],
    });
    let v = rig_json::to_json(&s);
    assert_eq!(v["rig"]["ik_fk"][0], json!({ "upper": { "skeleton": 0, "bone": 0 }, "lower": { "skeleton": 0, "bone": 1 }, "blend": 0.5 }));
    assert_eq!(v["rig"]["stretch"][0], json!({ "upper": { "skeleton": 0, "bone": 0 }, "lower": { "skeleton": 0, "bone": 1 }, "max": 1.5, "squash": true }));
    assert_eq!(v["rig"]["pose_library"][0]["name"], "T-pose");
    assert_eq!(v["rig"]["nla_tracks"][0]["name"], "body");
    let mut back = base_scene();
    let mut report = FidelityReport::default();
    assert_eq!(rig_json::apply(&mut back, &mut report, &v.to_string()), bw_plugin_abi::RIG_OK, "{}", report.to_text());
    assert_eq!(back.rig.ik_fk, s.rig.ik_fk);
    assert_eq!(back.rig.stretch, s.rig.stretch);
    assert_eq!(back.rig.pose_library, s.rig.pose_library);
    assert_eq!(back.rig.nla_tracks, s.rig.nla_tracks);
    // Scenes without them send no key.
    assert!(rig_json::to_json(&base_scene())["rig"].get("ik_fk").is_none());
    assert!(rig_json::to_json(&base_scene())["rig"].get("stretch").is_none());
    assert!(rig_json::to_json(&base_scene())["rig"].get("pose_library").is_none());
    assert!(rig_json::to_json(&base_scene())["rig"].get("nla_tracks").is_none());
    // A pose on a missing bone is listed as unresolved, not sent.
    s.rig.pose_library[0].bones[0].bone = 99;
    let v = rig_json::to_json(&s);
    assert!(v["rig"].get("pose_library").is_none());
    assert!(v["unresolved"].as_array().unwrap().iter().any(|u| u.as_str().unwrap().contains("rig.pose_library")));
}

#[test]
fn invalid_rig_json_is_rejected_and_reported() {
    let table = host_table(RIG_API_V3);
    let base = base_scene();
    for (text, rc, code) in [
        ("{bad", RIG_ERR_INVALID, "RIG_JSON_INVALID"),
        ("[1, 2]", RIG_ERR_INVALID, "RIG_JSON_INVALID"),
        (r#"{"bones": []}"#, RIG_ERR_INVALID, "RIG_JSON_INVALID"),
        (r#"{"schema": "bonewrite.rig/9", "bones": []}"#, RIG_ERR_UNSUPPORTED, "RIG_JSON_SCHEMA_UNSUPPORTED"),
    ] {
        let mut hs = HostScene::new(base.clone(), true, FidelityReport::default());
        assert_eq!(set(&table, &mut hs, text), Err(rc), "{text}");
        assert_eq!(codes(&hs.report, Category::Error), [code], "{text}");
        assert_eq!(hs.scene, base, "nothing applied: {text}");
    }
    let mut hs = HostScene::new(base.clone(), true, FidelityReport::default());
    assert_eq!((table.scene_set_rig_json)(hs.as_raw(), std::ptr::null()), RIG_ERR_INVALID);
    assert_eq!(codes(&hs.report, Category::Error), ["RIG_JSON_INVALID"]);
    let mut out: *const std::ffi::c_char = std::ptr::null();
    assert_eq!((table.scene_get_rig_json)(std::ptr::null(), &mut out), RIG_ERR_INVALID);
    assert_eq!((table.scene_get_rig_json)(hs.as_raw(), std::ptr::null_mut()), RIG_ERR_INVALID);

    // Mixed input: every bad part is rejected with its path, the rest applies.
    let mixed = json!({
        "schema": "bonewrite.rig/1",
        "colour": "red",
        "bones": [
            { "skeleton": 0, "bone": 1, "side": "left", "favourite": true, "display": { "shape": "box", "glow": 1 }, "limits": { "lower": 2.0, "upper": 1.0 } },
            { "skeleton": 5, "bone": 0, "side": "left" },
            { "skeleton": 0, "bone": 2, "side": "sideways", "symmetry_partner": 2, "envelope": { "head_radius": -1.0, "tail_radius": 0.0, "falloff": 0.0 } },
            { "skeleton": 1, "bone": 1, "extensions": { "ok:key": 1, "no namespace": 2 } },
            { "skeleton": 1, "bone": 0, "display": { "size": 1e300 } },
            "not an object"
        ],
        "rig": {
            "constraints": [
                { "id": 0, "name": "ok", "owner": { "skeleton": 0, "bone": 1 }, "kind": { "type": "fixed" } },
                { "id": 1, "name": "dangling target", "owner": { "skeleton": 0, "bone": 1 }, "kind": { "type": "copy_transform", "source": { "kind": "node", "node": 7 } } },
                { "id": 2, "name": "dangling owner", "owner": { "skeleton": 2, "bone": 0 }, "kind": { "type": "fixed" } },
                { "id": 3, "name": "unknown type", "owner": { "skeleton": 0, "bone": 1 }, "kind": { "type": "teleport" } }
            ],
            "attributes": [{ "name": "a", "value": "x" }, { "name": "b", "value": 1.0 }],
            "selection_sets": [{ "name": "s", "bones": [{ "skeleton": 0, "bone": 0 }, { "skeleton": 0, "bone": 9 }] }],
            "expressions": [{ "id": 0, "name": "e", "morphs": [{ "mesh": 0, "morph": 5 }, { "mesh": 1, "morph": 0 }], "bones": [{ "skeleton": 3, "bone": 0, "offset": trs_json([0.0, 0.0, 0.0, 1.0]) }] }],
            "rigid": [{ "mesh": 4, "skeleton": 0, "bone": 0 }],
            "symmetry": "mirror",
            "springs": []
        }
    });
    let mut hs = HostScene::new(base.clone(), true, FidelityReport::default());
    assert_eq!(set(&table, &mut hs, &mixed.to_string()), Err(RIG_ERR_INVALID));
    let rejected: Vec<String> = hs.report.entries.iter().filter(|e| e.code == "RIG_JSON_REJECTED").map(|e| e.message.clone()).collect();
    let paths: Vec<&str> = rejected.iter().map(|m| m.split(':').next().unwrap()).collect();
    assert_eq!(
        paths,
        [
            "bones[0].limits",
            "bones[1]",
            "bones[2].envelope",
            "bones[2].side",
            "bones[2].symmetry_partner",
            "bones[3].extensions.no namespace",
            "bones[4].display",
            "bones[5]",
            "rig.attributes[0]",
            "rig.constraints[1]",
            "rig.constraints[2]",
            "rig.constraints[3]",
            "rig.expressions[0].bones[0]",
            "rig.expressions[0].morphs[0]",
            "rig.rigid[0]",
            "rig.selection_sets[0].bones[1]",
            "rig.symmetry",
        ],
        "{rejected:#?}"
    );
    assert!(hs.report.entries.iter().filter(|e| e.code == "RIG_JSON_REJECTED").all(|e| e.category == Category::Dropped));
    let unknown: Vec<String> = hs.report.entries.iter().filter(|e| e.code == "RIG_JSON_UNKNOWN_FIELD").map(|e| e.message.split(':').next().unwrap().to_string()).collect();
    assert_eq!(unknown, ["bones[0].display.glow", "bones[0].favourite", "colour", "rig.springs"], "{}", hs.report.to_text());
    assert!(codes(&hs.report, Category::Warning).iter().all(|c| c == "RIG_JSON_UNKNOWN_FIELD"));

    // The valid parts were applied.
    let sc = &hs.scene;
    let arm = &sc.skeletons[0].bones[1];
    assert_eq!((arm.side, arm.display.shape, arm.limits), (BoneSide::Left, BoneShape::Box, None));
    assert_eq!(sc.skeletons[0].bones[2], base.skeletons[0].bones[2], "every field of bones[2] was rejected");
    assert_eq!(sc.skeletons[1].bones[1].extensions.keys().collect::<Vec<_>>(), ["ok:key"]);
    assert_eq!(sc.skeletons[1].bones[0].display, BoneDisplay::default());
    assert_eq!(sc.rig.constraints.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["ok"]);
    assert_eq!(sc.rig.attributes.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["b"]);
    assert_eq!(sc.rig.selection_sets[0].bones, [BoneKey { skeleton: 7, bone: 10 }]);
    assert_eq!(sc.rig.expressions[0].morphs, [MorphBinding { mesh: 2, shape: "aa".into(), weight: 1.0 }]);
    assert!(sc.rig.expressions[0].bones.is_empty() && sc.rig.rigid.is_empty());
    assert_eq!(sc.rig.symmetry, SymmetrySettings::default());

    // Export scenes are read-only.
    let mut ro = HostScene::new(base_scene(), false, FidelityReport::default());
    assert_eq!(set(&table, &mut ro, &full_input().to_string()), Err(RIG_ERR_PERMISSION));
    assert_eq!(ro.scene, base_scene());
}

#[test]
fn older_tables_gate_v3_calls_in_the_sdk() {
    for v in [RIG_API_V1, RIG_API_V2] {
        let table = host_table(v);
        // SAFETY: valid table for this scope.
        let host = unsafe { Host::from_raw(&table) }.unwrap();
        assert_eq!(host.require_v3().err(), Some(RIG_ERR_UNSUPPORTED));
        let mut hs = HostScene::new(base_scene(), true, FidelityReport::default());
        assert_eq!(SceneWriter::new(host, hs.as_raw()).set_rig_json(&full_input().to_string()), Err(RIG_ERR_UNSUPPORTED), "v{v}");
        assert_eq!(SceneReader::new(host, hs.as_raw()).rig_json(), None, "v{v}");
        assert_eq!(hs.scene, base_scene());
        assert!(hs.report.entries.is_empty());
    }
    let table = host_table(RIG_API_V3);
    // SAFETY: valid table for this scope.
    assert_eq!(unsafe { Host::from_raw(&table) }.unwrap().version(), 3);
}

// ------------------------------------------------------------ via the registry

/// A test format whose files are rig data JSON, built for v2 and v3.
mod rj {
    use bw_plugin_abi::sdk::*;
    use bw_plugin_abi::*;
    use std::ffi::c_char;

    const fn manifest(v: u32) -> &'static str {
        match v {
            2 => "id = \"test.rj2\"\nname = \"RJ v2\"\nversion = \"0.1.0\"\napi_version = \"2\"\nkinds = [\"importer\", \"exporter\"]\ncapabilities = [\"read_files\", \"write_files\"]\n[importer]\nextensions = [\"rj2\"]\n[exporter]\nextensions = [\"rj2\"]\n",
            _ => "id = \"test.rj3\"\nname = \"RJ v3\"\nversion = \"0.1.0\"\napi_version = \"3\"\nkinds = [\"importer\", \"exporter\"]\ncapabilities = [\"read_files\", \"write_files\"]\n[importer]\nextensions = [\"rj3\"]\n[exporter]\nextensions = [\"rj3\"]\n",
        }
    }
    const KINDS: u32 = RIG_KIND_IMPORTER | RIG_KIND_EXPORTER;
    static INFO_V2: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"test.rj2".as_ptr(), kinds: KINDS };
    static INFO_V3: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V3, plugin_id: c"test.rj3".as_ptr(), kinds: KINDS };
    extern "C" fn info_v2() -> *const RigPluginInfo {
        &INFO_V2
    }
    extern "C" fn info_v3() -> *const RigPluginInfo {
        &INFO_V3
    }
    extern "C" fn init(_h: *mut RigHost) -> i32 {
        RIG_OK
    }
    extern "C" fn shutdown() {}
    extern "C" fn can_read(_head: *const u8, _n: usize, _ext: *const c_char) -> i32 {
        0
    }
    extern "C" fn probe(_p: *const c_char, _head: *const u8, _n: usize) -> i32 {
        0
    }
    extern "C" fn schema() -> *const c_char {
        c"{\"type\":\"object\"}".as_ptr()
    }

    extern "C" fn read(h: *mut RigHost, path: *const c_char, _opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
        guard(|| match read_impl(h, path, scene) {
            Ok(()) => RIG_OK,
            Err(e) => e,
        })
    }
    fn read_impl(h: *mut RigHost, path: *const c_char, scene: *mut RigScene) -> Result<(), i32> {
        // SAFETY: host-provided.
        let host = unsafe { Host::from_raw(h) }.ok_or(RIG_ERR_INVALID)?;
        let path = unsafe { cstr_arg(path) }.ok_or(RIG_ERR_INVALID)?;
        let text = String::from_utf8_lossy(&host.read_file(path)?).into_owned();
        let mut w = SceneWriter::new(host, scene);
        let sk = w.add_skeleton("rig")?;
        for (id, parent, name) in [(10, -1, "hips"), (20, 0, "spine")] {
            let b = BoneArgs { id, parent_index: parent, name, rest_local: RigTrs::IDENTITY, bind_local: RigTrs::IDENTITY, length: 1.0, roll: 0.0, deform: true, role: 0 };
            w.add_bone(sk, &b)?;
        }
        // Rejected parts are already in the import report; keep the rest.
        match w.set_rig_json(&text) {
            Ok(()) | Err(RIG_ERR_INVALID) => Ok(()),
            Err(e) => Err(e),
        }
    }
    extern "C" fn validate(_h: *mut RigHost, _scene: *const RigScene, _report: *mut RigReport) -> i32 {
        RIG_OK
    }
    extern "C" fn write(h: *mut RigHost, scene: *const RigScene, path: *const c_char, _opt: *const RigExportOptions) -> i32 {
        guard(|| {
            // SAFETY: host-provided.
            let Some(host) = (unsafe { Host::from_raw(h) }) else { return RIG_ERR_INVALID };
            let Some(path) = (unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
            let text = SceneReader::new(host, scene).rig_json().unwrap_or_else(|| "unavailable".into());
            host.write_file(path, text.as_bytes()).err().unwrap_or(RIG_OK)
        })
    }
    static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read, options_schema_json: schema };
    static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write, options_schema_json: schema };
    extern "C" fn get_importer() -> *const RigImporterV1 {
        &IMPORTER
    }
    extern "C" fn get_exporter() -> *const RigExporterV1 {
        &EXPORTER
    }
    pub const ENTRY_V2: PluginEntry = PluginEntry { info: info_v2, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: manifest(2) };
    pub const ENTRY_V3: PluginEntry = PluginEntry { info: info_v3, ..ENTRY_V2 };
    pub const ENTRY_V3_MANIFEST: &str = manifest(3);
}

struct Tmp(std::path::PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_v3_{tag}_{}", std::process::id()));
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

fn rj_registry() -> Registry {
    let mut r = Registry::default();
    r.register_builtin(rj::ENTRY_V2).unwrap();
    r.register_builtin(PluginEntry { manifest_toml: rj::ENTRY_V3_MANIFEST, ..rj::ENTRY_V3 }).unwrap();
    r
}

fn rig_scene() -> IrScene {
    let mut s = base_scene();
    let mut hs = HostScene::new(s.clone(), true, FidelityReport::default());
    set(&host_table(RIG_API_V3), &mut hs, &full_input().to_string()).unwrap();
    s.rig = hs.scene.rig.clone();
    s.skeletons = hs.scene.skeletons.clone();
    s.nodes[0].tags.push("prop".into());
    s
}

#[test]
fn v2_exporter_gets_host_drop_reports_and_v3_exporter_does_not() {
    let d = Tmp::new("export");
    let r = rj_registry();
    let s = rig_scene();
    let rig_codes = [
        "EXPORT_EXPRESSIONS_DROPPED",
        "EXPORT_BONE_ENVELOPES_DROPPED",
        "EXPORT_RIGID_ATTACHMENTS_DROPPED",
        "EXPORT_SYMMETRY_DROPPED",
        "EXPORT_CONSTRAINTS_DROPPED",
        "EXPORT_OPAQUE_CONSTRAINTS_DROPPED",
        "EXPORT_ATTRIBUTES_DROPPED",
        "EXPORT_SELECTION_SETS_DROPPED",
        "EXPORT_BONE_SIDE_DROPPED",
        "EXPORT_BONE_TAGS_DROPPED",
        "EXPORT_BONE_LIMITS_DROPPED",
        "EXPORT_BONE_PARTNERS_DROPPED",
        "EXPORT_BONE_DISPLAY_DROPPED",
        "EXPORT_BONE_PROPERTIES_DROPPED",
    ];

    let p2 = d.0.join("a.rj2");
    let o2 = r.export(&s, &p2, OpOptions { plugin_id: Some("test.rj2".into()), ..Default::default() }).unwrap();
    let dropped2 = codes(&o2.report, Category::Dropped);
    for c in rig_codes {
        assert!(dropped2.iter().any(|d| d == c), "v2 exporter: host reports {c}: {dropped2:?}");
    }
    assert!(dropped2.iter().any(|d| d == "EXPORT_NODE_TAGS_DROPPED"));
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), "unavailable", "a v2 plugin cannot read rig data");

    let p3 = d.0.join("a.rj3");
    let o3 = r.export(&s, &p3, OpOptions { plugin_id: Some("test.rj3".into()), ..Default::default() }).unwrap();
    let dropped3 = codes(&o3.report, Category::Dropped);
    assert_eq!(dropped3, ["EXPORT_NODE_TAGS_DROPPED"], "a v3 exporter receives the rig data and reports its own losses");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&p3).unwrap()).unwrap();
    assert_eq!(written, rig_json::to_json(&s));
    assert_eq!(written["rig"]["constraints"].as_array().unwrap().len(), 6);
}

#[test]
fn v3_importer_sets_rig_data_and_rejections_reach_the_import_report() {
    let d = Tmp::new("import");
    let input = json!({
        "schema": "bonewrite.rig/1",
        "bones": [{ "skeleton": 0, "bone": 1, "standard_map": { "humanoid": "spine" }, "side": "center" }, { "skeleton": 0, "bone": 7, "side": "left" }],
        "rig": { "selection_sets": [{ "name": "core", "bones": [{ "skeleton": 0, "bone": 0 }, { "skeleton": 0, "bone": 1 }] }] }
    });
    let f = d.0.join("in.rj3");
    std::fs::write(&f, input.to_string()).unwrap();
    let out = rj_registry().import(&f, OpOptions { plugin_id: Some("test.rj3".into()), ..Default::default() }).unwrap();
    let spine = &out.scene.skeletons[0].bones[1];
    assert_eq!((spine.side, spine.standard_map.get("humanoid").map(String::as_str)), (BoneSide::Center, Some("spine")));
    assert_eq!(out.scene.rig.selection_sets[0].bones, [BoneKey { skeleton: 0, bone: 10 }, BoneKey { skeleton: 0, bone: 20 }]);
    let rejected: Vec<_> = out.report.entries.iter().filter(|e| e.code == "RIG_JSON_REJECTED").collect();
    assert_eq!(rejected.len(), 1, "{}", out.report.to_text());
    assert!(rejected[0].message.starts_with("bones[1]: skeleton 0 bone 7 does not exist"), "{}", rejected[0].message);

    // The same file through the v2 build: the SDK refuses, the plugin fails.
    let f2 = d.0.join("in.rj2");
    std::fs::write(&f2, input.to_string()).unwrap();
    match rj_registry().import(&f2, OpOptions { plugin_id: Some("test.rj2".into()), ..Default::default() }) {
        Err(HostError::Plugin { code, .. }) => assert_eq!(code, RIG_ERR_UNSUPPORTED),
        other => panic!("{other:?}"),
    }
}
