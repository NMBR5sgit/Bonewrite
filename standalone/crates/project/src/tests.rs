use super::*;
use bw_core::Category;
use bw_ir::*;
use bw_math::Trs;

fn sample() -> IrScene {
    let mut s = IrScene::default();
    let mut sk = IrSkeleton { id: 3, name: "rig".into(), bones: vec![], root_count: 0 };
    sk.bones.push(IrBone::new(0, -1, "root", Trs::IDENTITY, 1.0));
    sk.bones.push(IrBone::new(1, 0, "tip", Trs { t: [0.0, 1.0, 0.0], ..Trs::IDENTITY }, 0.5));
    sk.recount_roots();
    let ibm: Vec<_> = sk.world_bind_matrices().iter().map(|m| bw_math::mat4_inverse(m).unwrap()).collect();
    s.skeletons.push(sk);
    s.meshes.push(IrMesh {
        id: 9,
        name: "body".into(),
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.25]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        uvs: vec![vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]], vec![[0.5, 0.5]; 3]],
        colors: vec![vec![[1.0, 0.5, 0.25, 1.0]; 3]],
        indices: vec![0, 1, 2],
        submeshes: vec![Submesh { start: 0, count: 3, material: Some(0) }],
        blend_shapes: vec![IrBlendShape {
            name: "smile".into(),
            position_deltas: vec![[0.0, 0.1, 0.0]; 3],
            normal_deltas: Some(vec![[0.0; 3]; 3]),
            default_weight: 0.0,
        }],
        skin: Some(IrSkinBinding {
            skeleton: 3,
            influences_per_vertex: vec![
                vec![Influence { bone_index: 0, weight: 1.0 }],
                vec![Influence { bone_index: 0, weight: 0.25 }, Influence { bone_index: 1, weight: 0.75 }],
                vec![],
            ],
            inverse_bind_matrices: ibm,
        }),
        ..Default::default()
    });
    s.nodes.push(IrNode { id: 0, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(9), skeleton: Some(3), tags: vec![], visible: true });
    s.materials.push(IrMaterial { name: "steel".into(), base_color: [0.8, 0.8, 0.8, 1.0], metallic: 1.0, roughness: 0.3, ..IrMaterial::default() });
    s.extensions.data.insert("vrm:springBone:0".into(), serde_json::json!({"stiffness": 0.5}));
    s.extensions.data.insert("unknownplugin:blob".into(), serde_json::json!([1, 2, {"x": null}]));
    s
}

#[test]
fn roundtrip_is_exact() {
    let s = sample();
    let bytes = save_to_bytes(&s).unwrap();
    let (back, report) = load_from_bytes(&bytes).unwrap();
    assert_eq!(back, s);
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
}

#[test]
fn save_is_byte_deterministic() {
    let a = save_to_bytes(&sample()).unwrap();
    let b = save_to_bytes(&sample()).unwrap();
    assert_eq!(a, b);
    let (back, _) = load_from_bytes(&a).unwrap();
    assert_eq!(save_to_bytes(&back).unwrap(), a, "save -> open -> save is byte-identical");
}

#[test]
fn empty_scene_roundtrips() {
    let s = IrScene::default();
    let (back, _) = load_from_bytes(&save_to_bytes(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

#[test]
fn identical_buffers_are_deduplicated() {
    let mut s = sample();
    let mut m2 = s.meshes[0].clone();
    m2.id = 10;
    s.meshes.push(m2);
    let bytes = save_to_bytes(&s).unwrap();
    let zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let n_single = zip::ZipArchive::new(Cursor::new(save_to_bytes(&sample()).unwrap())).unwrap().len();
    assert_eq!(zip.len(), n_single, "second identical mesh adds no new buffer entries");
    assert_eq!(load_from_bytes(&bytes).unwrap().0, s);
}

/// Rebuild an archive, replacing (or adding) one entry.
fn patched(bytes: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut src = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut out);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut found = false;
        for i in 0..src.len() {
            let mut f = src.by_index(i).unwrap();
            let fname = f.name().expect("entry name").to_string();
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).unwrap();
            zw.start_file(fname.clone(), opts).unwrap();
            if fname == name {
                zw.write_all(data).unwrap();
                found = true;
            } else {
                zw.write_all(&buf).unwrap();
            }
        }
        if !found {
            zw.start_file(name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap();
    }
    out.into_inner()
}

fn entry(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut f = z.by_name(name).unwrap();
    let mut b = Vec::new();
    f.read_to_end(&mut b).unwrap();
    b
}

#[test]
fn corrupted_buffer_is_detected() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let manifest: Manifest = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    let hash = &manifest.buffers["mesh/9/positions"].hash;
    let name = format!("buffers/{hash}.bin");
    let mut data = entry(&bytes, &name);
    data[0] ^= 0xFF;
    let err = load_from_bytes(&patched(&bytes, &name, &data)).unwrap_err();
    assert!(err.to_string().contains("hash mismatch"), "{err}");
}

#[test]
fn unknown_fields_are_reported_not_silent() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut scene: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    scene["future_feature"] = serde_json::json!({"a": 1});
    scene["skeletons"][0]["bones"][0]["future_bone_field"] = serde_json::json!(true);
    let (_, report) = load_from_bytes(&patched(&bytes, "scene.json", &serde_json::to_vec(&scene).unwrap())).unwrap();
    let dropped: Vec<_> = report.entries.iter().filter(|e| e.category == Category::Dropped).map(|e| e.message.clone()).collect();
    assert_eq!(dropped.len(), 2, "{dropped:?}");
    assert!(dropped.iter().any(|m| m.contains("'future_feature'")));
    assert!(dropped.iter().any(|m| m.contains("skeletons[0].bones[0].future_bone_field")));
}

/// `sample()` plus a typed rig using every constraint kind and bone field.
fn rigged_sample() -> IrScene {
    let mut s = sample();
    let k = |bone| BoneKey { skeleton: 3, bone };
    let tgt = Target::Point { position: [0.0, 2.0, 1.0] };
    {
        let b = &mut s.skeletons[0].bones[1];
        b.side = BoneSide::Left;
        b.symmetry_partner = Some(0);
        b.semantic_tags = vec!["limb".into()];
        b.display = BoneDisplay { shape: BoneShape::Custom, color: Some([1.0, 0.0, 0.0, 1.0]), size: 2.0, hidden: true, collections: vec!["arms".into()], custom: vec![[0.0; 3], [1.0, 0.0, 0.0]] };
        b.extensions.insert("myplugin:stiffness".into(), serde_json::json!(0.25));
    }
    let kinds = vec![
        ConstraintKind::TwoBoneIk { target: tgt, pole: Some(Target::Node { node: 0 }) },
        ConstraintKind::Fabrik { target: tgt, chain_len: 2, iterations: 8, tolerance: 1e-3 },
        ConstraintKind::Ccd { target: tgt, chain_len: 2, iterations: 8, tolerance: 1e-3 },
        ConstraintKind::Aim { target: tgt, aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: Some(Target::bone(k(0))) },
        ConstraintKind::CopyTransform { source: Target::bone(k(0)), location: true, rotation: false, scale: true },
        ConstraintKind::LimitRotation { axes: [Some(Range { min: -1.0, max: 1.0 }), None, Some(Range { min: 0.0, max: 0.5 })] },
        ConstraintKind::Distance { target: tgt, range: Range { min: 0.5, max: 2.0 } },
        ConstraintKind::Path { points: vec![[0.0; 3], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]], closed: true, offset: 0.25, follow: true },
        ConstraintKind::Hinge { axis: [1.0, 0.0, 0.0], limits: Some(Range { min: -0.5, max: 2.0 }), spring: Some(10.0), damping: None },
        ConstraintKind::Ball { swing_limit: Some(0.7), twist: Some(Range { min: -0.2, max: 0.2 }), spring: None, damping: Some(0.1) },
        ConstraintKind::Slider { axis: [0.0, 1.0, 0.0], limits: Some(Range { min: 0.0, max: 0.3 }), spring: None, damping: None },
        ConstraintKind::Fixed,
        ConstraintKind::Driver { source: DriverSource::Attribute { name: "open".into() }, channel: Channel::RotateX, ratio: 2.0, offset: 0.1, clamp: Some(Range { min: 0.0, max: 1.5 }) },
        ConstraintKind::Driver { source: DriverSource::Bone { skeleton: 3, bone: 0, channel: Channel::TranslateZ }, channel: Channel::RotateX, ratio: -4.0, offset: 0.0, clamp: None },
        ConstraintKind::ChildOf { spaces: vec![Target::bone(k(0)), Target::Node { node: 0 }], offsets: vec![Trs::IDENTITY; 2], active: 1 },
    ];
    for (i, kind) in kinds.into_iter().enumerate() {
        let mut c = IrConstraint { id: i as u32, name: kind.type_name().into(), owner: k(1), enabled: i % 2 == 0, influence: 0.75, kind, properties: Default::default() };
        if i == 0 {
            c.properties.insert("myplugin:note".into(), serde_json::json!("x"));
        }
        s.rig.constraints.push(c);
    }
    s.rig.attributes.push(IrAttribute { name: "open".into(), value: 0.5, default: 0.0, range: Some(Range { min: 0.0, max: 1.0 }) });
    s.rig.selection_sets.push(SelectionSet { name: "all".into(), bones: vec![k(0), k(1)] });
    s.rig.symmetry = SymmetrySettings { normal: [0.0, 0.0, 1.0], offset: 0.5, tolerance: 0.01, linked: true };
    s
}

#[test]
fn typed_rig_roundtrips_exactly_and_validates() {
    let s = rigged_sample();
    let issues = bw_ir::validate(&s);
    // sample() has a deliberately unweighted vertex; only rig issues matter here.
    let errors: Vec<_> = issues.iter().filter(|i| i.level == IssueLevel::Error && !i.code.starts_with("SKIN_")).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let bytes = save_to_bytes(&s).unwrap();
    let (back, report) = load_from_bytes(&bytes).unwrap();
    assert_eq!(back, s);
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    assert_eq!(save_to_bytes(&back).unwrap(), bytes, "deterministic");
    let json: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    assert_eq!(json["rig"]["constraints"][0]["kind"]["type"], "two_bone_ik", "stable tagged JSON");
    assert_eq!(json["schema_version"], SCHEMA_VERSION);
}

#[test]
fn schema_1_0_rig_data_migrates_to_opaque_and_is_reported() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut man: serde_json::Value = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    man["schema_version"] = "1.0".into();
    let mut scene: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    scene["schema_version"] = "1.0".into();
    let joint = serde_json::json!({"id": 1, "kind": "revolute", "skeleton": 3, "parent_bone": 0, "child_bone": 1,
        "origin": {"t": [0.0, 0.0, 0.0], "r": [0.0, 0.0, 0.0, 1.0], "s": [1.0, 1.0, 1.0]}, "axis": [1.0, 0.0, 0.0], "limits": null, "spring": null, "damping": null});
    scene["rig"] = serde_json::json!({"mech_joints": [joint], "rigid": [], "constraints": [{"ik": "whatever"}]});
    let b = patched(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap()), "scene.json", &serde_json::to_vec(&scene).unwrap());
    let (s, report) = load_from_bytes(&b).unwrap();
    assert_eq!(s.schema_version, SCHEMA_VERSION);
    assert!(s.rig.constraints.is_empty());
    assert_eq!(s.rig.opaque_constraints.len(), 2);
    assert_eq!(s.rig.opaque_constraints[0], serde_json::json!({"ik": "whatever"}));
    assert_eq!(s.rig.opaque_constraints[1]["legacy"], "mech_joint");
    assert_eq!(s.rig.opaque_constraints[1]["record"], joint);
    let codes: Vec<_> = report.entries.iter().map(|e| e.code.as_str()).collect();
    assert!(codes.contains(&"PROJECT_CONSTRAINTS_OPAQUE") && codes.contains(&"PROJECT_MIGRATED"), "{codes:?}");
    assert_eq!(report.count(Category::Dropped), 0, "nothing dropped: {}", report.to_text());
    // Kept verbatim on the next save.
    let (again, _) = load_from_bytes(&save_to_bytes(&s).unwrap()).unwrap();
    assert_eq!(again.rig.opaque_constraints, s.rig.opaque_constraints);
    // A 1.0 file without rig data migrates silently apart from the note.
    let mut plain: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    plain["schema_version"] = "1.0".into();
    let b = patched(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap()), "scene.json", &serde_json::to_vec(&plain).unwrap());
    let (s, report) = load_from_bytes(&b).unwrap();
    assert_eq!(s, sample());
    assert!(!report.entries.iter().any(|e| e.code == "PROJECT_CONSTRAINTS_OPAQUE"));
}

#[test]
fn skeleton_files_round_trip_and_renumber() {
    let s = rigged_sample();
    let (bytes, report) = save_skeleton(&s, 3).unwrap();
    assert!(report.entries.iter().any(|e| e.code == "SKELETON_EXTERNAL_TARGET"), "node targets are flagged");
    assert_eq!(save_skeleton(&s, 3).unwrap().0, bytes, "deterministic");
    assert!(matches!(save_skeleton(&s, 42), Err(ProjectError::Format(_))));
    // 1.2: the source mesh box is optional; a file without it (older or
    // with no skinned mesh) still loads.
    let has_skin = s.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|k| k.skeleton == 3));
    assert_eq!(crate::skeleton_source_bounds(&bytes).unwrap().is_some(), has_skin);
    if !has_skin {
        assert!(report.entries.iter().any(|e| e.code == "SKELETON_NO_SOURCE_MESH"), "{}", report.to_text());
    }
    let mut old: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    old.as_object_mut().unwrap().remove("source_bounds");
    old["version"] = "1.1".into();
    let old = serde_json::to_vec(&old).unwrap();
    assert!(crate::skeleton_source_bounds(&old).unwrap().is_none());
    assert!(load_skeleton(&IrScene::default(), &old).is_ok());
    // 1.3: the facing is optional too; without one the save says so.
    assert!(crate::skeleton_source_facing(&bytes).unwrap().is_none());
    assert!(report.entries.iter().any(|e| e.code == "SKELETON_NO_FACING"), "{}", report.to_text());
    let facing = crate::SavedFacing { forward: [0.0, 0.0, 1.0], from: "bones".into(), confidence: 1.0, evidence: "toes".into() };
    let (with, r) = crate::save_skeleton_with_facing(&s, 3, Some(facing.clone())).unwrap();
    assert!(r.entries.iter().any(|e| e.code == "SKELETON_FACING_SAVED"), "{}", r.to_text());
    assert_eq!(crate::skeleton_source_facing(&with).unwrap(), Some(facing));
    let (cmd_a, _) = load_skeleton(&IrScene::default(), &with).unwrap();
    let (cmd_b, _) = load_skeleton(&IrScene::default(), &bytes).unwrap();
    assert_eq!(format!("{cmd_a:?}"), format!("{cmd_b:?}"), "the facing does not change what loads");
    // A vertical facing is refused, and reported, not saved.
    let up = crate::SavedFacing { forward: [0.0, 1.0, 0.0], from: "bones".into(), confidence: 1.0, evidence: String::new() };
    let (no, r) = crate::save_skeleton_with_facing(&s, 3, Some(up)).unwrap();
    assert!(crate::skeleton_source_facing(&no).unwrap().is_none());
    assert!(r.entries.iter().any(|e| e.code == "SKELETON_FACING_INVALID" && e.category == Category::Dropped), "{}", r.to_text());
    // A 1.2 build reads a 1.3 file: same major version; the facing is an
    // unknown field it reports. Emulated: a 1.2 file still loads here.
    let mut v12: serde_json::Value = serde_json::from_slice(&with).unwrap();
    v12.as_object_mut().unwrap().remove("source_facing");
    v12["version"] = "1.2".into();
    assert!(load_skeleton(&IrScene::default(), &serde_json::to_vec(&v12).unwrap()).is_ok());

    // Into an empty scene: same skeleton, constraints owned by it.
    let empty = IrScene::default();
    let (cmd, report) = load_skeleton(&empty, &bytes).unwrap();
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    let mut t = empty.clone();
    let inv = cmd.apply(&mut t).unwrap();
    assert_eq!(t.skeletons.len(), 1);
    assert_eq!(t.skeletons[0].id, 0);
    assert_eq!(t.skeletons[0].bones, s.skeletons[0].bones);
    assert_eq!(t.rig.constraints.len(), s.rig.constraints.len());
    assert!(t.rig.constraints.iter().all(|c| c.owner.skeleton == 0));
    let ConstraintKind::Aim { up_target, .. } = &t.rig.constraints[3].kind else { panic!() };
    assert_eq!(*up_target, Some(Target::Bone { skeleton: 0, bone: 0 }), "bone targets follow the new id");
    assert_eq!(t.rig.attributes, s.rig.attributes, "driver attributes come along");
    assert_eq!(t.rig.selection_sets[0].bones, [BoneKey { skeleton: 0, bone: 0 }, BoneKey { skeleton: 0, bone: 1 }]);
    inv.apply(&mut t).unwrap();
    assert_eq!(t, empty, "one undo step");

    // Into the scene it came from: fresh ids, clashes reported.
    let (cmd, report) = load_skeleton(&s, &bytes).unwrap();
    let codes: Vec<_> = report.entries.iter().map(|e| e.code.as_str()).collect();
    assert!(codes.contains(&"SKELETON_ATTRIBUTE_SHARED") && codes.contains(&"SKELETON_SET_RENAMED"), "{codes:?}");
    let mut t = s.clone();
    cmd.apply(&mut t).unwrap();
    assert_eq!(t.skeletons[1].id, 4);
    let ids: std::collections::BTreeSet<u32> = t.rig.constraints.iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), 2 * s.rig.constraints.len(), "constraint ids stay unique");
    assert!(t.rig.selection_sets.iter().any(|x| x.name == "all (2)"));

    // Malformed input.
    assert!(matches!(load_skeleton(&empty, b"{"), Err(ProjectError::Json(_))));
    let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v["future_field"] = serde_json::json!(1);
    let (_, report) = load_skeleton(&empty, &serde_json::to_vec(&v).unwrap()).unwrap();
    assert!(report.entries.iter().any(|e| e.code == "SKELETON_UNKNOWN_FIELD" && e.category == Category::Dropped));
    v["version"] = "2.0".into();
    assert!(matches!(load_skeleton(&empty, &serde_json::to_vec(&v).unwrap()), Err(ProjectError::UnsupportedVersion(_))));
    v["format"] = "bonewrite.project".into();
    assert!(matches!(load_skeleton(&empty, &serde_json::to_vec(&v).unwrap()), Err(ProjectError::Format(_))));
}

#[test]
fn version_policy() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut man: serde_json::Value = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    man["schema_version"] = "2.0".into();
    let err = load_from_bytes(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap())).unwrap_err();
    assert!(matches!(err, ProjectError::UnsupportedVersion(_)));

    man["schema_version"] = "1.7".into();
    let (_, report) = load_from_bytes(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap())).unwrap();
    assert!(report.entries.iter().any(|e| e.code == "PROJECT_NEWER_MINOR"));

    man["schema_version"] = "garbage".into();
    assert!(load_from_bytes(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap())).is_err());
}

#[test]
fn wrong_format_and_garbage_rejected() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut man: serde_json::Value = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    man["format"] = "something.else".into();
    assert!(matches!(
        load_from_bytes(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap())).unwrap_err(),
        ProjectError::Format(_)
    ));
    assert!(load_from_bytes(b"not a zip").is_err());
    assert!(load_from_bytes(&bytes[..bytes.len() / 2]).is_err(), "truncated archive");
    assert!(load_from_bytes(&[]).is_err());
}

#[test]
fn inconsistent_skin_buffers_rejected() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut man: Manifest = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    // Point skin/counts at the bones buffer (valid hash, wrong content).
    let bones = man.buffers["mesh/9/skin/bones"].clone();
    man.buffers.insert("mesh/9/skin/counts".into(), bones);
    let err = load_from_bytes(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap())).unwrap_err();
    assert!(err.to_string().contains("skin buffers inconsistent"), "{err}");
}

#[test]
fn atomic_file_save_and_load() {
    let dir = std::env::temp_dir().join(format!("bw_project_test_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.bonewrite");
    save(&sample(), &path).unwrap();
    save(&sample(), &path).unwrap(); // overwrite existing
    assert!(!path.with_extension("bonewrite.tmp").exists());
    assert_eq!(load(&path).unwrap().0, sample());
    std::fs::remove_dir_all(&dir).unwrap();
}

fn with_expressions() -> IrScene {
    let mut s = sample();
    let mut a = IrExpression::new(0, "jawOpen");
    a.category = ExpressionCategory::LipSync;
    a.is_binary = true;
    a.override_blink = ExpressionOverride::Blend;
    a.preset = Some("arkit:jawOpen".into());
    a.morphs.push(MorphBinding { mesh: 9, shape: "smile".into(), weight: 0.75 });
    a.bones.push(BonePoseOffset { skeleton: 3, bone: 1, offset: Trs { t: [0.0, -0.02, 0.0], r: bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 0.3), s: [1.0, 1.1, 1.0] } });
    let mut b = IrExpression::new(5, "morph only");
    b.morphs.push(MorphBinding { mesh: 9, shape: "smile".into(), weight: 1.0 });
    s.rig.expressions = vec![a, b];
    s
}

#[test]
fn expressions_roundtrip_in_projects() {
    let s = with_expressions();
    assert!(bw_ir::validate(&s).iter().all(|i| i.level != IssueLevel::Error || i.code.starts_with("SKIN_")));
    let bytes = save_to_bytes(&s).unwrap();
    let (back, report) = load_from_bytes(&bytes).unwrap();
    assert_eq!(back, s);
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    assert_eq!(save_to_bytes(&back).unwrap(), bytes, "deterministic");
    let json: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    assert_eq!(json["rig"]["expressions"][0]["category"], "lip_sync");
    // Scenes without expressions keep the 1.2 shape.
    let plain: serde_json::Value = serde_json::from_slice(&entry(&save_to_bytes(&sample()).unwrap(), "scene.json")).unwrap();
    assert!(plain["rig"].get("expressions").is_none());
}

#[test]
fn schema_1_2_project_migrates_to_current() {
    let bytes = save_to_bytes(&rigged_sample()).unwrap();
    let mut man: serde_json::Value = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    man["schema_version"] = "1.2".into();
    let mut scene: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    scene["schema_version"] = "1.2".into();
    let b = patched(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap()), "scene.json", &serde_json::to_vec(&scene).unwrap());
    let (s, report) = load_from_bytes(&b).unwrap();
    assert_eq!(s.schema_version, SCHEMA_VERSION);
    assert_eq!(s, rigged_sample(), "additive: nothing else changes");
    assert!(s.rig.expressions.is_empty());
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    assert!(report.entries.iter().any(|e| e.code == "PROJECT_MIGRATED"));
    // The migrated project can then carry expressions.
    let (again, _) = load_from_bytes(&save_to_bytes(&with_expressions()).unwrap()).unwrap();
    assert_eq!(again.rig.expressions.len(), 2);
}

#[test]
fn skeleton_files_carry_bone_parts_of_expressions() {
    let s = with_expressions();
    let (bytes, report) = save_skeleton(&s, 3).unwrap();
    let codes: Vec<_> = report.entries.iter().map(|e| e.code.as_str()).collect();
    assert!(codes.contains(&"SKELETON_EXPRESSIONS_NOT_SAVED") && codes.contains(&"SKELETON_EXPRESSION_PARTIAL"), "{codes:?}");
    assert_eq!(save_skeleton(&s, 3).unwrap().0, bytes, "deterministic");
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["version"], "1.3");
    assert_eq!(v["expressions"].as_array().unwrap().len(), 1);
    assert_eq!(v["expressions"][0]["morphs"].as_array().unwrap().len(), 0);

    // Into an empty scene, and into a scene that already has the name.
    let empty = IrScene::default();
    let (cmd, report) = load_skeleton(&empty, &bytes).unwrap();
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    let mut t = empty.clone();
    let inv = cmd.apply(&mut t).unwrap();
    assert_eq!(t.rig.expressions.len(), 1);
    let x = &t.rig.expressions[0];
    assert_eq!((x.name.as_str(), x.preset.as_deref(), x.is_binary), ("jawOpen", Some("arkit:jawOpen"), true));
    assert!(x.morphs.is_empty() && x.bones[0].skeleton == 0);
    assert!(bw_ir::validate(&t).iter().all(|i| i.level != IssueLevel::Error));
    inv.apply(&mut t).unwrap();
    assert_eq!(t, empty, "one undo step");

    let (cmd, report) = load_skeleton(&s, &bytes).unwrap();
    assert!(report.entries.iter().any(|e| e.code == "SKELETON_EXPRESSION_RENAMED"));
    let mut t = s.clone();
    cmd.apply(&mut t).unwrap();
    assert_eq!(t.rig.expressions.len(), 3);
    assert_eq!(t.rig.expressions[2].name, "jawOpen (2)");
    assert_eq!(t.rig.expressions[2].id, 6);
    assert_eq!(t.rig.expressions[2].bones[0].skeleton, 4, "follows the new skeleton id");

    // A hand-edited file with foreign data reports instead of dropping silently.
    let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v["expressions"][0]["morphs"] = serde_json::json!([{"mesh": 9, "shape": "smile", "weight": 1.0}]);
    v["expressions"][0]["bones"][0]["bone"] = 99.into();
    v["expressions"].as_array_mut().unwrap().push(serde_json::json!({"id": 1, "name": "ghost"}));
    let (_, report) = load_skeleton(&empty, &serde_json::to_vec(&v).unwrap()).unwrap();
    let codes: Vec<_> = report.entries.iter().map(|e| e.code.as_str()).collect();
    for c in ["SKELETON_EXPRESSION_MORPHS", "SKELETON_EXPRESSION_ORPHAN", "SKELETON_EXPRESSION_EMPTY"] {
        assert!(codes.contains(&c), "{c} in {codes:?}");
    }
    // A 1.0 file (no expressions field) still loads.
    let mut old: serde_json::Value = serde_json::from_slice(&save_skeleton(&sample(), 3).unwrap().0).unwrap();
    old["version"] = "1.0".into();
    assert!(old.get("expressions").is_none());
    load_skeleton(&empty, &serde_json::to_vec(&old).unwrap()).unwrap();
}

fn textured_animated() -> IrScene {
    let mut s = sample();
    let png = b"\x89PNG\r\n\x1a\nfake-image-bytes".to_vec();
    s.images.push(IrImage { name: "albedo".into(), mime_type: "image/png".into(), data: png, uri: Some("tex/albedo.png".into()) });
    s.images.push(IrImage { name: "missing".into(), mime_type: String::new(), data: vec![], uri: Some("gone.jpg".into()) });
    let m = &mut s.materials[0];
    m.base_color_texture = Some(IrTextureRef { uv_set: 1, transform: Some(IrUvTransform { offset: [0.5, 0.0], rotation: 0.25, scale: [2.0, 2.0] }), ..IrTextureRef::new(0) });
    m.normal_texture = Some(IrTextureRef { sampler: IrSampler { wrap_u: WrapMode::ClampToEdge, mag_filter: Some(MagFilter::Nearest), ..IrSampler::default() }, ..IrTextureRef::new(0) });
    m.normal_scale = 0.5;
    m.alpha_mode = AlphaMode::Mask;
    m.double_sided = true;
    s.animations.push(IrAnimationClip {
        name: "wave".into(),
        channels: vec![
            IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 3, bone_id: 1 },
                path: AnimPath::Rotation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 0.5, 1.0],
                values: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.38268343, 0.9238795, 0.0, 0.0, 0.0, 1.0],
            },
            IrAnimChannel { target: AnimTarget::Morph { mesh: 9 }, path: AnimPath::Weights, interpolation: Interpolation::Step, times: vec![0.0, 1.0], values: vec![0.0, 1.0] },
        ],
    });
    s
}

#[test]
fn images_materials_and_clips_roundtrip_in_projects() {
    let s = textured_animated();
    let bytes = save_to_bytes(&s).unwrap();
    let (back, report) = load_from_bytes(&bytes).unwrap();
    assert_eq!(back, s);
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
    assert_eq!(save_to_bytes(&back).unwrap(), bytes, "deterministic");
    // Image bytes and keys are buffers, not base64 inside scene.json.
    let man: Manifest = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    assert_eq!(man.buffers["image/0"].dtype, Dtype::U8);
    assert!(!man.buffers.contains_key("image/1"), "an image without bytes stores no buffer");
    assert_eq!(man.buffers["anim/0/0/values"].count, 12);
    let json: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    assert!(json["images"][0].get("data").is_none());
    assert_eq!(json["animations"][0]["channels"][0]["times"], serde_json::json!([]));
    assert_eq!(json["materials"][0]["base_color_texture"]["uv_set"], 1);
    // Scenes without images keep the old shape.
    let plain: serde_json::Value = serde_json::from_slice(&entry(&save_to_bytes(&sample()).unwrap(), "scene.json")).unwrap();
    assert!(plain.get("images").is_none());
    assert_eq!(plain["materials"][0].as_object().unwrap().len(), 4);
}

#[test]
fn damaged_image_and_key_buffers_are_reported_not_fatal() {
    let s = textured_animated();
    let bytes = save_to_bytes(&s).unwrap();
    let man: Manifest = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    let img = format!("buffers/{}.bin", man.buffers["image/0"].hash);
    let (back, report) = load_from_bytes(&patched(&bytes, &img, b"tampered")).unwrap();
    assert!(back.images[0].data.is_empty(), "image kept, bytes dropped");
    assert_eq!(back.materials, s.materials, "texture slots survive");
    assert!(report.entries.iter().any(|e| e.code == "PROJECT_BUFFER_DAMAGED" && e.message.contains("albedo")), "{}", report.to_text());

    let keys = format!("buffers/{}.bin", man.buffers["anim/0/1/times"].hash);
    let (back, report) = load_from_bytes(&patched(&bytes, &keys, b"xx")).unwrap();
    assert_eq!(back.animations[0].channels.len(), 1, "only the damaged channel is lost");
    assert!(report.entries.iter().any(|e| e.code == "PROJECT_BUFFER_DAMAGED" && e.message.contains("channel 1")), "{}", report.to_text());
}

#[test]
fn schema_1_3_opaque_channels_migrate_to_an_extension() {
    let bytes = save_to_bytes(&sample()).unwrap();
    let mut man: serde_json::Value = serde_json::from_slice(&entry(&bytes, "manifest.json")).unwrap();
    man["schema_version"] = "1.3".into();
    let mut scene: serde_json::Value = serde_json::from_slice(&entry(&bytes, "scene.json")).unwrap();
    scene["schema_version"] = "1.3".into();
    scene["animations"] = serde_json::json!([{"name": "old", "channels": [{"anything": 1}]}, {"name": "empty", "channels": []}]);
    let b = patched(&patched(&bytes, "manifest.json", &serde_json::to_vec(&man).unwrap()), "scene.json", &serde_json::to_vec(&scene).unwrap());
    let (s, report) = load_from_bytes(&b).unwrap();
    assert_eq!(s.animations.len(), 2);
    assert!(s.animations.iter().all(|a| a.channels.is_empty()));
    assert_eq!(s.extensions.data["bonewrite:legacy_animation_channels"]["0:old"], serde_json::json!([{"anything": 1}]));
    assert!(report.entries.iter().any(|e| e.code == "PROJECT_ANIMATION_OPAQUE"));
    assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());
}