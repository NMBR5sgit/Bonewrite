use super::*;
use bw_ir::{ConstraintKind, Influence, IrAnimChannel, IrAnimationClip, IrConstraint, IrMesh, IrNode, IrSkeleton, IrSkinBinding, Interpolation, Target};
use bw_math::{IDENTITY, mat4_inverse, quat_from_axis_angle};

fn bone(id: u32, parent: i32, name: &str, t: [f64; 3]) -> IrBone {
    IrBone::new(id, parent, name, Trs { t, ..Trs::IDENTITY }, 0.1)
}

/// hips -> spine -> tip, plus a non-deform root control `ctrl` with a
/// non-deform child `helper` that has a deform child `twist`; one skinned
/// mesh whose vertex 0 has six influences.
fn scene() -> IrScene {
    let mut bones = vec![
        bone(0, -1, "hips", [0.0, 1.0, 0.0]),
        bone(1, 0, "spine", [0.0, 0.2, 0.0]),
        bone(2, 1, "tip", [0.0, 0.2, 0.0]),
        bone(3, -1, "ctrl", [0.5, 0.0, 0.0]),
        bone(4, 1, "helper", [0.1, 0.0, 0.0]),
        bone(5, 4, "twist", [0.1, 0.0, 0.0]),
    ];
    bones[3].deform = false;
    bones[4].deform = false;
    bones[4].rest_local.r = quat_from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2);
    bones[4].bind_local = bones[4].rest_local;
    bones[0].standard_map.insert("humanoid".into(), "hips".into());
    bones[1].standard_map.insert("humanoid".into(), "spine".into());
    let mut sk = IrSkeleton { id: 7, name: "Rig".into(), bones, root_count: 0 };
    sk.recount_roots();
    let ibm: Vec<_> = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap()).collect();
    let w = |b: u32, w: f32| Influence { bone_index: b, weight: w };
    let skin = IrSkinBinding {
        skeleton: 7,
        influences_per_vertex: vec![vec![w(0, 0.3), w(1, 0.25), w(2, 0.0), w(5, 0.2), w(0, 0.15), w(1, 0.1)], vec![w(1, 0.5), w(5, 0.25)], vec![w(0, 1.0)]],
        inverse_bind_matrices: ibm,
    };
    let mesh = IrMesh { id: 1, name: "body".into(), positions: vec![[0.0; 3], [0.0, 1.0, 0.0], [0.0, 2.0, 0.0]], indices: vec![0, 1, 2], skin: Some(skin), ..IrMesh::default() };
    let node = |id: u32, name: &str, mesh: Option<u32>, skeleton: Option<u32>| IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true };
    let mut s = IrScene { meshes: vec![mesh], skeletons: vec![sk], ..IrScene::default() };
    s.nodes = vec![node(0, "Rig", None, Some(7)), node(1, "body.mesh", Some(1), None)];
    s
}

fn names(s: &IrScene) -> Vec<String> {
    s.skeletons[0].bones.iter().map(|b| b.name.clone()).collect()
}

fn codes(r: &FidelityReport) -> Vec<&str> {
    r.entries.iter().map(|e| e.code.as_str()).collect()
}

fn world_of(s: &IrScene, name: &str) -> [f64; 3] {
    let sk = &s.skeletons[0];
    let i = sk.bones.iter().position(|b| b.name == name).unwrap();
    let m = sk.world_rest_matrices()[i];
    [m[12], m[13], m[14]]
}

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-6)
}

#[test]
fn builtins_are_valid_and_listed_in_order() {
    let all = builtins();
    assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), BUILTIN_NAMES);
    for p in &all {
        p.validate().unwrap();
        assert!(is_builtin(&p.name));
        assert_eq!(from_json(&serde_json::to_value(p).unwrap()).unwrap(), *p);
    }
    assert_eq!(builtin("unity").unwrap().max_influences, Some(4));
    assert_eq!(builtin("unreal").unwrap().single_root, RootRule::Add);
    assert_eq!(builtin("godot").unwrap().extension.as_deref(), Some("glb"));
    assert!(builtin("Unity").is_none());
}

#[test]
fn generic_writes_the_scene_unchanged() {
    let s = scene();
    let p = prepare(&s, &builtin("generic").unwrap(), Some(Path::new("out.fbx")));
    assert_eq!(p.scene, s);
    assert!(p.changes.is_empty());
    assert_eq!(codes(&p.report), ["PROFILE_APPLIED"]);
}

#[test]
fn deform_only_removes_unweighted_controls_and_keeps_world_transforms() {
    let s = scene();
    let twist_before = world_of(&s, "twist");
    let p = prepare(&s, &builtin("unreal").unwrap(), Some(Path::new("out.fbx")));
    assert_eq!(s, scene(), "the input scene is never changed");
    let n = names(&p.scene);
    assert!(!n.contains(&"ctrl".to_string()) && !n.contains(&"helper".to_string()), "{n:?}");
    assert!(n.contains(&"tip".to_string()), "deform leaf bones stay without strip_leaf_bones");
    assert!(near(world_of(&p.scene, "twist"), twist_before));
    assert_eq!(p.changes.removed_bones.iter().map(|b| b.bone.as_str()).collect::<Vec<_>>(), ["ctrl", "helper"]);
    assert_eq!(codes(&p.report).iter().filter(|c| **c == "PROFILE_BONE_REMOVED").count(), 2);
    let skin = p.scene.meshes[0].skin.as_ref().unwrap();
    assert_eq!(skin.inverse_bind_matrices.len(), p.scene.skeletons[0].bones.len());
    let twist = p.scene.skeletons[0].bones.iter().position(|b| b.name == "twist").unwrap() as u32;
    assert!(skin.influences_per_vertex[1].iter().any(|i| i.bone_index == twist && i.weight > 0.0));
    assert!(bw_ir::validate(&p.scene).iter().all(|i| i.level != bw_ir::IssueLevel::Error), "{:?}", bw_ir::validate(&p.scene));
}

#[test]
fn weighted_non_deform_bones_are_kept_and_reported() {
    let mut s = scene();
    s.skeletons[0].bones[1].deform = false;
    let p = prepare(&s, &builtin("unity").unwrap(), None);
    assert!(names(&p.scene).contains(&"spine".to_string()));
    assert!(codes(&p.report).contains(&"PROFILE_NONDEFORM_BONE_KEPT"));
}

#[test]
fn leaf_filter_removes_unweighted_end_bones_only() {
    let mut prof = builtin("generic").unwrap();
    prof.strip_leaf_bones = true;
    let p = prepare(&scene(), &prof, None);
    let n = names(&p.scene);
    assert!(!n.contains(&"tip".to_string()), "{n:?}");
    assert!(n.contains(&"twist".to_string()), "weighted leaves stay");
    assert!(n.contains(&"ctrl".to_string()), "roots stay");
}

#[test]
fn children_animation_moves_into_the_grandparent_frame() {
    let mut s = scene();
    let key = |path, values: Vec<f32>| IrAnimChannel { target: AnimTarget::Bone { skeleton: 7, bone_id: 5 }, path, interpolation: Interpolation::Linear, times: vec![0.0], values };
    s.animations.push(IrAnimationClip {
        name: "wave".into(),
        channels: vec![key(AnimPath::Translation, vec![0.1, 0.0, 0.0]), key(AnimPath::Rotation, vec![0.0, 0.0, 0.0, 1.0]), IrAnimChannel { target: AnimTarget::Bone { skeleton: 7, bone_id: 4 }, ..key(AnimPath::Scale, vec![1.0, 1.0, 1.0]) }],
    });
    let p = prepare(&s, &builtin("unity").unwrap(), None);
    let ch = &p.scene.animations[0].channels;
    assert_eq!(ch.len(), 2, "the helper's own channel is dropped");
    // helper rest: t (0.1, 0, 0), 90 degrees about Z: (0.1, 0, 0) -> (0, 0.1, 0).
    let t = &ch[0].values;
    assert!((t[0] - 0.1).abs() < 1e-6 && (t[1] - 0.1).abs() < 1e-6 && t[2].abs() < 1e-6, "{t:?}");
    let r = &ch[1].values;
    assert!((r[2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6, "{r:?}");
    let c = codes(&p.report);
    assert!(c.contains(&"PROFILE_ANIMATION_CHANNELS_DROPPED") && c.contains(&"PROFILE_ANIMATION_REPARENTED") && c.contains(&"PROFILE_ANIMATION_APPROXIMATED"), "{c:?}");
    assert_eq!(p.changes.dropped_channels, 1);
}

#[test]
fn influences_are_trimmed_largest_first_and_renormalised() {
    let p = prepare(&scene(), &builtin("unity").unwrap(), None);
    let v0 = &p.scene.meshes[0].skin.as_ref().unwrap().influences_per_vertex[0];
    assert_eq!(v0.len(), 4);
    assert!((v0.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-6);
    assert!(v0[0].weight >= v0[1].weight && v0[1].weight >= v0[2].weight);
    assert_eq!(p.changes.trimmed_vertices, 1);
    // Vertex 1 sums to 0.75: normalised.
    assert_eq!(p.changes.normalized_vertices, 1);
    let c = codes(&p.report);
    assert!(c.contains(&"PROFILE_INFLUENCES_TRIMMED") && c.contains(&"PROFILE_NON_NORMALIZED_WEIGHTS"), "{c:?}");
    let unreal = prepare(&scene(), &builtin("unreal").unwrap(), None);
    assert_eq!(unreal.scene.meshes[0].skin.as_ref().unwrap().influences_per_vertex[0].len(), 6, "8 allowed");
}

#[test]
fn unnormalised_weights_are_only_warned_without_normalize() {
    let mut prof = builtin("web").unwrap();
    prof.normalize_weights = false;
    let p = prepare(&scene(), &prof, None);
    let e = p.report.entries.iter().find(|e| e.code == "PROFILE_NON_NORMALIZED_WEIGHTS").unwrap();
    assert_eq!(e.category, Category::Warning);
}

#[test]
fn single_root_is_added_or_required() {
    let mut prof = builtin("generic").unwrap();
    prof.single_root = RootRule::Add;
    let p = prepare(&scene(), &prof, None);
    let sk = &p.scene.skeletons[0];
    assert_eq!(sk.root_count, 1);
    assert_eq!(sk.bones[0].name, "root");
    assert_eq!(p.changes.added_roots, ["Rig"]);
    assert!(near(world_of(&p.scene, "ctrl"), [0.5, 0.0, 0.0]));
    assert_eq!(p.scene.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices.len(), sk.bones.len());
    // Unreal: the controls are removed first, so one root is left.
    let u = prepare(&scene(), &builtin("unreal").unwrap(), None);
    assert!(u.changes.added_roots.is_empty());
    assert_eq!(u.scene.skeletons[0].root_count, 1);
    prof.single_root = RootRule::Require;
    let r = prepare(&scene(), &prof, None);
    assert!(r.report.has_errors() && codes(&r.report).contains(&"PROFILE_MULTIPLE_ROOTS"));
}

#[test]
fn added_root_name_is_unique() {
    let mut s = scene();
    s.skeletons[0].bones[2].name = "root".into();
    let mut prof = builtin("generic").unwrap();
    prof.single_root = RootRule::Add;
    assert_eq!(prepare(&s, &prof, None).scene.skeletons[0].bones[0].name, "root_2");
}

#[test]
fn godot_renames_humanoid_bones_and_resolves_conflicts() {
    let mut s = scene();
    s.skeletons[0].bones[2].name = "Spine".into();
    s.skeletons[0].bones[5].name = "twist:L/1".into();
    s.nodes[1].name = "body.mesh".into();
    let p = prepare(&s, &builtin("godot").unwrap(), Some(Path::new("x.glb")));
    let n = names(&p.scene);
    assert!(n.contains(&"Hips".to_string()) && n.contains(&"Spine".to_string()), "{n:?}");
    assert!(n.contains(&"Spine_2".to_string()), "the unmapped 'Spine' steps aside: {n:?}");
    assert!(n.contains(&"twist_L_1".to_string()), "{n:?}");
    assert_eq!(p.scene.nodes[1].name, "body_mesh");
    let c = codes(&p.report);
    assert!(c.contains(&"PROFILE_BONE_RENAMED") && c.contains(&"PROFILE_NAME_CONFLICT") && c.contains(&"PROFILE_NAME_SANITIZED"), "{c:?}");
    assert_eq!(godot_humanoid_name("leftUpperArm"), Some("LeftUpperArm"));
    assert_eq!(godot_humanoid_name("rightThumbMetacarpal"), Some("RightThumbMetacarpal"));
    assert_eq!(godot_humanoid_name("root"), None);
    assert_eq!(godot_humanoid_name("Hips"), None);
}

#[test]
fn humanoid_checks_name_the_missing_bones() {
    let p = prepare(&scene(), &builtin("unity").unwrap(), None);
    let e = p.report.entries.iter().find(|e| e.code == "PROFILE_UNITY_HUMANOID_MISSING").unwrap();
    assert!(e.message.contains("head") && !e.message.contains("hips,"), "{}", e.message);
    let g = prepare(&scene(), &builtin("godot").unwrap(), None);
    assert!(g.report.entries.iter().any(|e| e.code == "PROFILE_GODOT_HUMANOID_MISSING" && e.message.contains("LeftShoulder")));
    let mut s = scene();
    for b in &mut s.skeletons[0].bones {
        b.standard_map.clear();
    }
    assert!(codes(&prepare(&s, &builtin("unity").unwrap(), None).report).contains(&"PROFILE_HUMANOID_UNMAPPED"));
}

#[test]
fn constraints_are_warned_and_dangling_ones_removed() {
    let mut s = scene();
    let c = |id, owner, target| IrConstraint {
        id,
        name: format!("c{id}"),
        owner: BoneKey { skeleton: 7, bone: owner },
        enabled: true,
        influence: 1.0,
        kind: ConstraintKind::Aim { target: Target::Bone { skeleton: 7, bone: target }, aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None },
        properties: BTreeMap::new(),
    };
    s.rig.constraints = vec![c(0, 1, 3), c(1, 1, 0)];
    let p = prepare(&s, &builtin("unity").unwrap(), None);
    assert_eq!(p.scene.rig.constraints.len(), 1);
    assert_eq!(p.changes.removed_constraints, ["c0"]);
    let codes = codes(&p.report);
    assert!(codes.contains(&"PROFILE_CONSTRAINT_REMOVED") && codes.contains(&"PROFILE_CONSTRAINTS_UNSUPPORTED"), "{codes:?}");
}

#[test]
fn format_mismatch_and_import_hints() {
    let p = prepare(&scene(), &builtin("unity").unwrap(), Some(Path::new("a.glb")));
    assert!(p.report.entries.iter().any(|e| e.code == "PROFILE_FORMAT_MISMATCH" && e.message.contains("glTFast")));
    let u = prepare(&scene(), &builtin("unreal").unwrap(), Some(Path::new("a.FBX")));
    assert!(!codes(&u.report).contains(&"PROFILE_FORMAT_MISMATCH"));
    assert!(u.report.entries.iter().any(|e| e.code == "PROFILE_IMPORT_SETTINGS" && e.message.contains("Convert Scene Unit")));
    let g = builtin("godot").unwrap();
    assert!(extension_matches(&g, Path::new("a.gltf")));
    assert_eq!(with_extension(&g, Path::new("dir/a.fbx")), Path::new("dir/a.glb"));
    assert_eq!(with_extension(&builtin("generic").unwrap(), Path::new("a.fbx")), Path::new("a.fbx"));
}

#[test]
fn resample_runs_for_every_clip() {
    let mut s = scene();
    s.animations.push(IrAnimationClip {
        name: "a".into(),
        channels: vec![IrAnimChannel { target: AnimTarget::Bone { skeleton: 7, bone_id: 0 }, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values: vec![0.0; 6] }],
    });
    let mut prof = builtin("generic").unwrap();
    prof.fps = Some(10.0);
    let p = prepare(&s, &prof, None);
    assert_eq!(p.changes.resampled_clips, ["a"]);
    assert_eq!(p.scene.animations[0].channels[0].times.len(), 11);
}

#[test]
fn schema_errors_are_clear() {
    let e = from_json_str(r#"{"name":"x","bogus":1}"#).unwrap_err();
    assert!(e.code == "PROFILE_INVALID" && e.message.contains("bogus"), "{e}");
    let e = from_json_str(r#"{"name":"x","max_influences":0}"#).unwrap_err();
    assert!(e.message.contains("max_influences"), "{e}");
    let e = from_json_str(r#"{"name":"x","engine":"unity","humanoid_names":true}"#).unwrap_err();
    assert!(e.message.contains("humanoid_names"), "{e}");
    let e = from_json_str(r#"{"name":"bad name"}"#).unwrap_err();
    assert!(e.message.contains("name"), "{e}");
    let e = from_json_str(r#"{"name":"x","engine":"cryengine"}"#).unwrap_err();
    assert!(e.message.contains("cryengine"), "{e}");
    let e = from_json_str(r#"{"name":"x","schema":"other/2"}"#).unwrap_err();
    assert!(e.message.contains("schema"), "{e}");
    let p = from_json_str(r#"{"name":"mine","engine":"godot","humanoid_names":true,"extension":"gltf"}"#).unwrap();
    assert_eq!(p.schema, SCHEMA);
    assert!(!p.deform_only);
}

#[test]
fn user_presets_save_list_resolve() {
    let dir = std::env::temp_dir().join(format!("bw_profiles_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut p = builtin("unity").unwrap();
    assert_eq!(save_user(&dir, &p).unwrap_err().code, "PROFILE_READ_ONLY");
    p.name = "studio-unity".into();
    p.max_influences = Some(6);
    let path = save_user(&dir, &p).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.ends_with("}\n") && !text.contains('\r'));
    assert_eq!(resolve("studio-unity", Some(&dir)).unwrap(), p);
    assert_eq!(resolve(path.to_str().unwrap(), None).unwrap(), p);
    assert_eq!(resolve("unity", Some(&dir)).unwrap(), builtin("unity").unwrap());
    let nf = resolve("nope", Some(&dir)).unwrap_err();
    assert!(nf.code == "PROFILE_NOT_FOUND" && nf.message.contains("studio-unity"), "{nf}");
    std::fs::write(dir.join("broken.json"), "{").unwrap();
    std::fs::write(dir.join("unity.json"), r#"{"name":"unity"}"#).unwrap();
    let (ok, failed) = list_user(&dir);
    assert_eq!(ok.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["studio-unity"]);
    assert_eq!(failed.len(), 2);
    assert!(failed.iter().any(|(_, e)| e.code == "PROFILE_READ_ONLY"));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(list_user(&dir).0.is_empty(), "a missing directory has no presets");
}

#[test]
fn prepare_is_deterministic() {
    let a = prepare(&scene(), &builtin("godot").unwrap(), None);
    let b = prepare(&scene(), &builtin("godot").unwrap(), None);
    assert_eq!(a.scene, b.scene);
    assert_eq!(a.report, b.report);
    assert_eq!(serde_json::to_string(&a.changes).unwrap(), serde_json::to_string(&b.changes).unwrap());
    let _ = IDENTITY;
}
