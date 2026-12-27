//! VRM tests (ADR-0054) on synthetic documents built here: a 19-joint
//! humanoid whose skinned body node comes after the joints, so the writer's
//! own node order (IR nodes first, then bones) renumbers every node.

use super::*;
use bw_plugin_host::ExportOutcome;

/// (humanoid name, parent joint, local translation); node names are `J_<name>`.
const BONES: [(&str, Option<usize>, [f32; 3]); 19] = [
    ("hips", None, [0.0, 1.0, 0.0]),
    ("spine", Some(0), [0.0, 0.1, 0.0]),
    ("chest", Some(1), [0.0, 0.1, 0.0]),
    ("neck", Some(2), [0.0, 0.2, 0.0]),
    ("head", Some(3), [0.0, 0.1, 0.0]),
    ("leftUpperArm", Some(2), [0.2, 0.15, 0.0]),
    ("leftLowerArm", Some(5), [0.25, 0.0, 0.0]),
    ("leftHand", Some(6), [0.25, 0.0, 0.0]),
    ("rightUpperArm", Some(2), [-0.2, 0.15, 0.0]),
    ("rightLowerArm", Some(8), [-0.25, 0.0, 0.0]),
    ("rightHand", Some(9), [-0.25, 0.0, 0.0]),
    ("leftUpperLeg", Some(0), [0.1, -0.05, 0.0]),
    ("leftLowerLeg", Some(11), [0.0, -0.45, 0.0]),
    ("leftFoot", Some(12), [0.0, -0.45, 0.0]),
    ("rightUpperLeg", Some(0), [-0.1, -0.05, 0.0]),
    ("rightLowerLeg", Some(14), [0.0, -0.45, 0.0]),
    ("rightFoot", Some(15), [0.0, -0.45, 0.0]),
    ("leftThumbMetacarpal", Some(7), [0.05, 0.0, 0.05]),
    ("leftThumbProximal", Some(17), [0.03, 0.0, 0.0]),
];
const BODY: usize = 19;

fn joint(name: &str) -> usize {
    BONES.iter().position(|b| b.0 == name).unwrap()
}

/// The humanoid document; `ext` = its root extensions (`extensionsUsed` is
/// derived from them).
fn humanoid_doc(ext: Value, node_constraint: bool) -> String {
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let j = d.u16s(&[0; 12], 4, "VEC4");
    let w = d.f32s(&[1.0, 0.0, 0.0, 0.0].repeat(3), 4, "VEC4");
    let t0 = d.f32s(&[0.0, 0.1, 0.0].repeat(3), 3, "VEC3");
    let t1 = d.f32s(&[0.1, 0.0, 0.0].repeat(3), 3, "VEC3");
    d.bin.resize(d.bin.len().next_multiple_of(4), 0);
    d.views.push(json!({ "buffer": 0, "byteOffset": d.bin.len(), "byteLength": PNG.len() }));
    d.bin.extend_from_slice(PNG);
    let png_view = d.views.len() - 1;
    let mut nodes: Vec<Value> = BONES
        .iter()
        .enumerate()
        .map(|(i, (name, _, t))| {
            let children: Vec<usize> = (0..BONES.len()).filter(|&c| BONES[c].1 == Some(i)).collect();
            let mut n = json!({ "name": format!("J_{name}"), "translation": t });
            if !children.is_empty() {
                n["children"] = json!(children);
            }
            n
        })
        .collect();
    if node_constraint {
        nodes[joint("leftLowerArm")]["extensions"] =
            json!({ "VRMC_node_constraint": { "specVersion": "1.0", "constraint": { "rotation": { "source": joint("leftUpperArm"), "weight": 0.5 } } } });
    }
    nodes.push(json!({ "name": "body", "mesh": 0, "skin": 0 }));
    let mut used: Vec<String> = ext.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    used.extend(["VRMC_materials_mtoon".to_string()]);
    if node_constraint {
        used.push("VRMC_node_constraint".into());
    }
    let root = json!({
        "scenes": [{ "nodes": [0, BODY] }],
        "nodes": nodes,
        "skins": [{ "name": "Armature", "joints": (0..BONES.len()).collect::<Vec<_>>() }],
        "meshes": [{
            "name": "Body",
            "primitives": [{ "attributes": { "POSITION": pos, "JOINTS_0": j, "WEIGHTS_0": w }, "material": 0, "targets": [{ "POSITION": t0 }, { "POSITION": t1 }] }],
            "extras": { "targetNames": ["A", "Blink"] },
        }],
        "images": [{ "name": "shade", "bufferView": png_view, "mimeType": "image/png" }],
        "samplers": [{ "magFilter": 9728, "wrapS": 33071, "wrapT": 33071 }],
        "textures": [{ "source": 0, "sampler": 0 }],
        "materials": [{
            "name": "mat",
            "extensions": { "VRMC_materials_mtoon": { "specVersion": "1.0", "shadeColorFactor": [0.5, 0.5, 0.5], "shadeMultiplyTexture": { "index": 0 } } },
        }],
        "extensions": ext,
        "extensionsUsed": used,
    });
    d.finish(root, None).0
}

fn vrm1_ext() -> Value {
    let bones: serde_json::Map<String, Value> = BONES.iter().enumerate().map(|(i, b)| (b.0.to_string(), json!({ "node": i }))).collect();
    json!({
        "VRMC_vrm": {
            "specVersion": "1.0",
            "meta": { "name": "Synth", "authors": ["Bonewrite tests"], "licenseUrl": "https://vrm.dev/licenses/1.0/", "avatarPermission": "onlyAuthor", "thumbnailImage": 0 },
            "humanoid": { "humanBones": bones },
            "expressions": {
                "preset": {
                    "aa": { "morphTargetBinds": [{ "node": BODY, "index": 0, "weight": 1.0 }], "overrideBlink": "block" },
                    "blink": {
                        "morphTargetBinds": [{ "node": BODY, "index": 1, "weight": 1.0 }],
                        "materialColorBinds": [{ "material": 0, "type": "color", "targetValue": [1.0, 0.0, 0.0, 1.0] }],
                        "isBinary": true,
                    },
                },
                "custom": { "smirk": { "morphTargetBinds": [{ "node": BODY, "index": 0, "weight": 0.5 }] } },
            },
            "lookAt": { "type": "bone", "offsetFromHeadBone": [0.0, 0.06, 0.0] },
            "firstPerson": { "meshAnnotations": [{ "node": BODY, "type": "auto" }] },
        },
        "VRMC_springBone": {
            "specVersion": "1.0",
            "colliders": [{ "node": joint("head"), "shape": { "sphere": { "offset": [0.0, 0.0, 0.0], "radius": 0.1 } } }],
            "colliderGroups": [{ "colliders": [0] }],
            "springs": [{ "name": "hair", "joints": [{ "node": joint("neck") }, { "node": joint("head") }], "colliderGroups": [0], "center": joint("hips") }],
        },
    })
}

fn vrm0_ext() -> Value {
    let mut bones: Vec<Value> =
        BONES.iter().enumerate().filter(|(_, b)| !b.0.contains("Thumb")).map(|(i, b)| json!({ "bone": b.0, "node": i, "useDefaultValues": true })).collect();
    bones.push(json!({ "bone": "leftThumbProximal", "node": joint("leftThumbMetacarpal"), "useDefaultValues": true }));
    bones.push(json!({ "bone": "leftThumbIntermediate", "node": joint("leftThumbProximal"), "useDefaultValues": true }));
    json!({ "VRM": {
        "exporterVersion": "UniVRM-0.99",
        "specVersion": "0.0",
        "meta": { "title": "Old", "author": "someone", "licenseName": "CC0", "texture": 0 },
        "humanoid": { "humanBones": bones, "armStretch": 0.05 },
        "blendShapeMaster": { "blendShapeGroups": [
            { "name": "A", "presetName": "a", "binds": [{ "mesh": 0, "index": 0, "weight": 100.0 }], "materialValues": [] },
            { "name": "Blink", "presetName": "blink", "binds": [{ "mesh": 0, "index": 1, "weight": 50.0 }],
              "materialValues": [{ "materialName": "mat", "propertyName": "_Color", "targetValue": [1.0, 0.0, 0.0, 1.0] }] },
            { "name": "Joy", "presetName": "joy", "binds": [] },
            { "name": "Smirk", "presetName": "unknown", "binds": [{ "mesh": 0, "index": 0, "weight": 30.0 }] },
        ]},
        "secondaryAnimation": {
            "boneGroups": [{ "comment": "hair", "stiffiness": 1.0, "bones": [joint("neck")], "center": -1, "colliderGroups": [0] }],
            "colliderGroups": [{ "node": joint("head"), "colliders": [{ "offset": { "x": 0.0, "y": 0.0, "z": 0.0 }, "radius": 0.1 }] }],
        },
        "firstPerson": { "firstPersonBone": joint("head"), "meshAnnotations": [{ "mesh": 0, "firstPersonFlag": "Auto" }] },
        "materialProperties": [{ "name": "mat", "shader": "VRM/MToon", "textureProperties": { "_MainTex": 0 } }],
    }})
}

const META: &str = r#"{"meta":{"name":"Synth export","authors":["Bonewrite tests"],"licenseUrl":"https://vrm.dev/licenses/1.0/"}}"#;

fn opts(json: &str) -> OpOptions {
    OpOptions { options_json: Some(json.into()), ..Default::default() }
}

fn glb_json(p: &Path) -> Value {
    let g = std::fs::read(p).unwrap();
    assert_eq!(&g[..4], b"glTF", "{} is GLB", p.display());
    let n = u32::from_le_bytes(g[12..16].try_into().unwrap()) as usize;
    serde_json::from_slice(&g[20..20 + n]).unwrap()
}

fn export_err(r: Result<ExportOutcome, HostError>) -> bw_core::FidelityReport {
    match r {
        Err(HostError::Plugin { report, .. }) => report,
        other => panic!("expected the export to fail, got {:?}", other.map(|o| o.report.to_text())),
    }
}

/// Humanoid name per bone name, from the IR.
fn humanoid_of(s: &IrScene) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> =
        s.skeletons.iter().flat_map(|k| &k.bones).filter_map(|b| Some((b.name.clone(), b.standard_map.get("humanoid")?.clone()))).collect();
    v.sort();
    v
}

/// Every `humanBones` entry of a written document names the node it sits on.
fn assert_bones_on_named_nodes(root: &Value, ctx: &str) {
    let hb = root.pointer("/extensions/VRMC_vrm/humanoid/humanBones").and_then(Value::as_object).unwrap_or_else(|| panic!("{ctx}: no humanBones"));
    assert_eq!(hb.len(), BONES.len(), "{ctx}");
    for (name, e) in hb {
        let i = e["node"].as_u64().unwrap() as usize;
        assert_eq!(root["nodes"][i]["name"], json!(format!("J_{name}")), "{ctx}: humanBone {name}");
    }
}

fn node_name(root: &Value, i: &Value) -> String {
    root["nodes"][i.as_u64().unwrap() as usize]["name"].as_str().unwrap().to_string()
}

// ------------------------------------------------------------------ import

#[test]
fn vrm1_import_maps_humanoid_and_expressions() {
    use bw_ir::{ExpressionCategory, ExpressionOverride, MorphBinding};
    let t = Tmp::new("vrm1");
    let out = import(&t.write("a.gltf", humanoid_doc(vrm1_ext(), true)));
    let (s, r) = (&out.scene, out.report.to_text());
    let want: Vec<(String, String)> = {
        let mut v: Vec<_> = BONES.iter().map(|b| (format!("J_{}", b.0), b.0.to_string())).collect();
        v.sort();
        v
    };
    assert_eq!(humanoid_of(s), want, "{r}");

    let x = &s.rig.expressions;
    assert_eq!(x.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["aa", "blink", "smirk"], "{r}");
    let body = s.nodes.iter().find(|n| n.name == "body").unwrap().mesh.unwrap();
    assert_eq!(x[0].morphs, [MorphBinding { mesh: body, shape: "A".into(), weight: 1.0 }]);
    assert_eq!((x[0].preset.as_deref(), x[0].category, x[0].override_blink), (Some("vrm:aa"), ExpressionCategory::LipSync, ExpressionOverride::Block));
    assert_eq!((x[1].preset.as_deref(), x[1].category, x[1].is_binary), (Some("vrm:blink"), ExpressionCategory::Blink, true));
    assert_eq!((x[2].preset.as_deref(), x[2].category, x[2].morphs[0].weight), (None, ExpressionCategory::Custom, 0.5));

    let bag = &s.extensions.data;
    assert!(!bag.contains_key("gltf:root:extensions"), "VRM extensions leave gltf:root:extensions: {:?}", bag.keys());
    assert!(!bag.contains_key("gltf:root:node_order"), "no verbatim root extension, no node order");
    let v = &bag["vrm:VRMC_vrm"];
    assert!(v.get("humanoid").is_none() && v.get("expressions").is_none(), "converted parts leave the bag: {v}");
    assert_eq!(v["meta"]["thumbnailImage"], json!({ "$bw": "image", "image": 0 }));
    assert_eq!(v["firstPerson"]["meshAnnotations"][0]["node"], json!({ "$bw": "node", "node": 0 }));
    assert_eq!(bag["vrm:expressions"]["blink"]["materialColorBinds"][0]["material"], json!({ "$bw": "material", "material": 0 }));
    let sb = &bag["vrm:VRMC_springBone"];
    assert_eq!(sb["colliders"][0]["node"]["$bw"], "bone");
    assert_eq!(sb["colliders"][0]["node"]["name"], "J_head");
    assert_eq!(sb["springs"][0]["center"]["name"], "J_hips");
    // VRMC_node_constraint rotation → rotation-only copy transform (ADR-0056).
    assert!(!bag.keys().any(|k| k.starts_with("gltf:bone:") && k.ends_with(":extensions")), "mapped constraint leaves the bag: {:?}", bag.keys());
    let [c] = s.rig.constraints.as_slice() else { panic!("one constraint: {:?}", s.rig.constraints) };
    let bone = |k: bw_ir::BoneKey| s.skeletons.iter().find(|x| x.id == k.skeleton).unwrap().bones.iter().find(|b| b.id == k.bone).unwrap().name.clone();
    assert_eq!(bone(c.owner), "J_leftLowerArm");
    let bw_ir::ConstraintKind::CopyTransform { source: bw_ir::Target::Bone { skeleton, bone: b }, location: false, rotation: true, scale: false } = c.kind else {
        panic!("{:?}", c.kind)
    };
    assert_eq!(bone(bw_ir::BoneKey { skeleton, bone: b }), "J_leftUpperArm");
    assert_eq!((c.influence, c.name.as_str()), (0.5, "vrm_rotation_J_leftLowerArm"));
    assert_eq!(c.properties["vrm:node_constraint"], json!({ "specVersion": "1.0", "constraint": {} }));
    let mt = &bag["gltf:material:0"]["extensions"]["VRMC_materials_mtoon"]["shadeMultiplyTexture"]["index"];
    assert_eq!(mt["$bw"], "texture");
    assert_eq!(mt["sampler"], json!({ "wrapS": 33071, "wrapT": 33071, "magFilter": 9728 }));
    let c = codes(&out.report);
    assert!(c.contains(&"VRM_EXPRESSION_MATERIAL_BINDS_KEPT"), "{r}");
    assert!(!c.iter().any(|c| *c == "VRM_REF_UNRESOLVED" || *c == "VRM_RIG_API_UNAVAILABLE"), "{r}");
}

#[test]
fn vrm0_import_follows_the_univrm_migration() {
    use bw_ir::ExpressionCategory;
    let t = Tmp::new("vrm0");
    let out = import(&t.write("a.gltf", humanoid_doc(vrm0_ext(), false)));
    let (s, r) = (&out.scene, out.report.to_text());
    let hm = humanoid_of(s);
    assert_eq!(hm.len(), BONES.len(), "{r}");
    // 0.x thumbProximal / thumbIntermediate are 1.0 thumbMetacarpal / thumbProximal.
    assert!(hm.contains(&("J_leftThumbMetacarpal".into(), "leftThumbMetacarpal".into())), "{hm:?}");
    assert!(hm.contains(&("J_leftThumbProximal".into(), "leftThumbProximal".into())), "{hm:?}");

    let body = s.nodes.iter().find(|n| n.name == "body").unwrap().mesh.unwrap();
    type Row<'a> = (&'a str, Option<&'a str>, ExpressionCategory, Vec<(String, f32)>);
    let x: Vec<Row> = s
        .rig
        .expressions
        .iter()
        .map(|e| (e.name.as_str(), e.preset.as_deref(), e.category, e.morphs.iter().map(|m| (m.shape.clone(), m.weight)).collect()))
        .collect();
    assert_eq!(
        x,
        [
            ("aa", Some("vrm:aa"), ExpressionCategory::LipSync, vec![("A".to_string(), 1.0)]),
            ("blink", Some("vrm:blink"), ExpressionCategory::Blink, vec![("Blink".to_string(), 0.5)]),
            ("happy", Some("vrm:happy"), ExpressionCategory::Emotion, vec![]),
            ("Smirk", None, ExpressionCategory::Custom, vec![("A".to_string(), 0.3)]),
        ],
        "{r}"
    );
    assert!(s.rig.expressions.iter().flat_map(|e| &e.morphs).all(|m| m.mesh == body), "mesh binds land on the mesh's node");

    let c = codes(&out.report);
    assert!(c.contains(&"VRM_LEGACY_0X"), "{r}");
    assert!(c.contains(&"VRM_EXPRESSION_MATERIAL_BINDS_KEPT"), "{r}");
    let bag = &s.extensions.data;
    let v0 = &bag["vrm:VRM0"];
    assert!(v0["humanoid"].get("humanBones").is_none(), "all bones mapped: {v0}");
    assert_eq!(v0["humanoid"]["armStretch"], json!(0.05));
    assert_eq!(v0["secondaryAnimation"]["boneGroups"][0]["bones"][0]["name"], "J_neck");
    assert_eq!(v0["secondaryAnimation"]["boneGroups"][0]["center"], json!(-1), "-1 means none and stays");
    assert_eq!(v0["firstPerson"]["firstPersonBone"]["name"], "J_head");
    assert_eq!(v0["firstPerson"]["meshAnnotations"][0]["mesh"], json!({ "$bw": "mesh", "mesh": body }));
    assert_eq!(v0["materialProperties"][0]["textureProperties"]["_MainTex"]["$bw"], "texture");
    assert_eq!(v0["meta"]["texture"]["$bw"], "texture");
    assert_eq!(bag["vrm:expressions"]["blink"]["vrm0"]["presetName"], "blink");
    assert_eq!(bag["vrm:expressions"]["happy"]["vrm0"]["name"], "Joy");
}

// ------------------------------------------------------------------ round trips

#[test]
fn vrm1_round_trip_keeps_human_bones_on_their_nodes() {
    let t = Tmp::new("vrm1rt");
    let a = import(&t.write("a.gltf", humanoid_doc(vrm1_ext(), true))).scene;
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    let r = out.report.to_text();
    let c = codes(&out.report);
    assert!(!c.iter().any(|c| c.contains("UNRESOLVED") || *c == "EXPORT_EXPRESSIONS_DROPPED" || *c == "EXPORT_BONE_TAGS_DROPPED"), "{r}");
    let root = glb_json(&o);
    assert_eq!(root["nodes"][0]["name"], "body", "the writer renumbers: IR nodes first");
    assert_bones_on_named_nodes(&root, "glb");

    // Every other reference follows the renumbering too.
    let ext = &root["extensions"];
    let sb = &ext["VRMC_springBone"];
    assert_eq!(node_name(&root, &sb["colliders"][0]["node"]), "J_head");
    assert_eq!(node_name(&root, &sb["springs"][0]["joints"][0]["node"]), "J_neck");
    assert_eq!(node_name(&root, &sb["springs"][0]["center"]), "J_hips");
    let vrm = &ext["VRMC_vrm"];
    assert_eq!(vrm["specVersion"], "1.0");
    assert_eq!(node_name(&root, &vrm["firstPerson"]["meshAnnotations"][0]["node"]), "body");
    assert_eq!(node_name(&root, &vrm["expressions"]["preset"]["aa"]["morphTargetBinds"][0]["node"]), "body");
    assert_eq!(vrm["expressions"]["preset"]["blink"]["materialColorBinds"][0]["material"], json!(0));
    assert_eq!(vrm["expressions"]["custom"]["smirk"]["morphTargetBinds"][0]["weight"], json!(0.5));
    assert_eq!(vrm["meta"]["thumbnailImage"], json!(0));
    let la = root["nodes"].as_array().unwrap().iter().find(|n| n["name"] == "J_leftLowerArm").unwrap();
    assert_eq!(node_name(&root, &la["extensions"]["VRMC_node_constraint"]["constraint"]["rotation"]["source"]), "J_leftUpperArm");
    let mt = &root["materials"][0]["extensions"]["VRMC_materials_mtoon"]["shadeMultiplyTexture"]["index"];
    let tex = &root["textures"][mt.as_u64().unwrap() as usize];
    assert_eq!(root["samplers"][tex["sampler"].as_u64().unwrap() as usize], json!({ "wrapS": 33071, "wrapT": 33071, "magFilter": 9728 }));
    assert_eq!(tex["source"], json!(0));
    let used: Vec<&str> = root["extensionsUsed"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for e in ["VRMC_vrm", "VRMC_springBone", "VRMC_node_constraint", "VRMC_materials_mtoon"] {
        assert!(used.contains(&e), "{e} in {used:?}");
    }

    // Re-import equals the first import; the second export is identical.
    let b = import(&o).scene;
    assert_eq!(humanoid_of(&a), humanoid_of(&b));
    assert_eq!(a.rig.expressions, b.rig.expressions);
    assert_eq!(a.extensions.data.get("vrm:VRMC_vrm"), b.extensions.data.get("vrm:VRMC_vrm"));
    assert_eq!(a.extensions.data.get("vrm:expressions"), b.extensions.data.get("vrm:expressions"));
    let o2 = t.0.join("o2.glb");
    reg().export(&b, &o2, OpOptions::default()).unwrap();
    assert_same_bytes(&o, &o2, "vrm glb export idempotent");
}

#[test]
fn vrm_export_writes_vrm1_and_reimports_equal() {
    let t = Tmp::new("vrmx");
    let a = import(&t.write("a.gltf", humanoid_doc(vrm1_ext(), true))).scene;
    let o = t.0.join("o.vrm");
    let out = reg().export(&a, &o, opts(r#"{"meta":{"name":"Renamed","version":"2"}}"#)).unwrap();
    let r = out.report.to_text();
    assert!(!out.report.has_errors(), "{r}");
    assert!(!codes(&out.report).iter().any(|c| c.starts_with("VRM_NOT_") || *c == "VRM_FEET_NOT_ON_GROUND"), "T-pose, +Z, grounded: {r}");
    let root = glb_json(&o);
    assert_bones_on_named_nodes(&root, "vrm");
    let meta = &root["extensions"]["VRMC_vrm"]["meta"];
    assert_eq!(
        (meta["name"].as_str(), meta["version"].as_str(), meta["authors"][0].as_str()),
        (Some("Renamed"), Some("2"), Some("Bonewrite tests")),
        "options over the imported meta"
    );
    assert!(root["extensionsUsed"].as_array().unwrap().contains(&json!("VRMC_vrm")));

    let b = import(&o).scene;
    assert_eq!(humanoid_of(&a), humanoid_of(&b));
    assert_eq!(a.rig.expressions, b.rig.expressions);
    assert_eq!(a.extensions.data.get("vrm:VRMC_springBone"), b.extensions.data.get("vrm:VRMC_springBone"));
    assert_eq!(b.extensions.data["vrm:VRMC_vrm"]["meta"]["name"], "Renamed");
}

#[test]
fn vrm0_exports_regenerate_vrm0_or_write_vrm1() {
    let t = Tmp::new("vrm0x");
    let a = import(&t.write("a.gltf", humanoid_doc(vrm0_ext(), false))).scene;

    // Plain glTF: the VRM 0.x extension is rebuilt with 0.x names and weights.
    let o = t.0.join("o.glb");
    reg().export(&a, &o, OpOptions::default()).unwrap();
    let root = glb_json(&o);
    let v0 = &root["extensions"]["VRM"];
    let hb = v0["humanoid"]["humanBones"].as_array().unwrap();
    let find = |b: &str| hb.iter().find(|x| x["bone"] == b).map(|x| node_name(&root, &x["node"]));
    assert_eq!(find("leftThumbProximal").as_deref(), Some("J_leftThumbMetacarpal"));
    assert_eq!(find("leftThumbIntermediate").as_deref(), Some("J_leftThumbProximal"));
    assert_eq!(find("hips").as_deref(), Some("J_hips"));
    let groups = v0["blendShapeMaster"]["blendShapeGroups"].as_array().unwrap();
    let g = |n: &str| groups.iter().find(|g| g["name"] == n).unwrap();
    assert_eq!((g("Blink")["presetName"].as_str(), g("Blink")["binds"][0]["weight"].as_f64()), (Some("blink"), Some(50.0)));
    assert_eq!(g("Joy")["presetName"], "joy");
    assert_eq!(g("Smirk")["presetName"], "unknown");
    assert_eq!(g("Blink")["materialValues"][0]["propertyName"], "_Color");
    assert_eq!(node_name(&root, &v0["secondaryAnimation"]["boneGroups"][0]["bones"][0]), "J_neck");
    let b = import(&o).scene;
    assert_eq!(humanoid_of(&a), humanoid_of(&b));
    assert_eq!(a.rig.expressions, b.rig.expressions);

    // .vrm: VRM 1.0 from the rig; the 0.x-only data is reported, its meta not reused.
    let ov = t.0.join("o.vrm");
    let rep = export_err(reg().export(&a, &ov, OpOptions::default()));
    let m = rep.entries.iter().find(|e| e.code == "VRM_META_REQUIRED").unwrap_or_else(|| panic!("{}", rep.to_text()));
    assert!(m.message.contains("name, authors, licenseUrl") && m.message.contains("VRM 0.x meta"), "{}", m.message);
    let out = reg().export(&a, &ov, opts(META)).unwrap();
    let r = out.report.to_text();
    let nc = out.report.entries.iter().find(|e| e.code == "VRM_LEGACY_0X_NOT_CONVERTED").unwrap_or_else(|| panic!("{r}"));
    for part in ["secondaryAnimation", "firstPerson", "materialProperties", "materialValues"] {
        assert!(nc.message.contains(part), "{part}: {}", nc.message);
    }
    let root = glb_json(&ov);
    assert!(root["extensions"].get("VRM").is_none());
    assert_bones_on_named_nodes(&root, "0.x as vrm");
    let pre = &root["extensions"]["VRMC_vrm"]["expressions"]["preset"];
    assert_eq!(pre["blink"]["morphTargetBinds"][0]["weight"], json!(0.5));
    assert!(pre.get("happy").is_some());
    assert_eq!(root["extensions"]["VRMC_vrm"]["expressions"]["custom"]["Smirk"]["morphTargetBinds"][0]["weight"], json!(0.3));
}

#[test]
fn shared_joints_are_one_bone_by_default() {
    // A face skin listed first shares the head joint (as in UniVRM's
    // Seed-san sample): ADR-0072 makes both skins one skeleton, so the
    // humanoid has one head and nothing is left to warn about.
    let t = Tmp::new("vrmmerged");
    let mut root: Value = serde_json::from_str(&humanoid_doc(vrm1_ext(), false)).unwrap();
    let skins_before = root["skins"].as_array().unwrap().len();
    root["skins"].as_array_mut().unwrap().insert(0, json!({ "name": "Face", "joints": [joint("head")] }));
    root["nodes"][BODY]["skin"] = json!(1);
    let out = import(&t.write("a.gltf", root.to_string()));
    let r = out.report.to_text();
    assert!(out.report.entries.iter().all(|e| e.code != "VRM_SHARED_JOINTS"), "{r}");
    assert!(out.report.entries.iter().any(|e| e.code == "GLTF_SKINS_MERGED"), "{r}");
    assert_eq!(out.scene.skeletons.len(), skins_before, "{r}");
    let o = t.0.join("o.vrm");
    let x = reg().export(&out.scene, &o, opts(META)).unwrap();
    assert!(!x.report.has_errors(), "{}", x.report.to_text());
    let root = glb_json(&o);
    assert_bones_on_named_nodes(&root, "merged");
    let hb = &root["extensions"]["VRMC_vrm"]["humanoid"]["humanBones"];
    let head = hb["head"]["node"].as_u64().unwrap() as usize;
    let neck = hb["neck"]["node"].as_u64().unwrap() as usize;
    assert!(root["nodes"][neck]["children"].as_array().unwrap().contains(&json!(head)), "head under neck");
}

#[test]
fn shared_joints_resolve_to_the_largest_skin_when_merging_is_off() {
    // merge_skeletons=false keeps one skeleton per skin: the face skin's copy
    // of the head must not win, the humanoid stays on the full skeleton's copy.
    let t = Tmp::new("vrmshared");
    let mut root: Value = serde_json::from_str(&humanoid_doc(vrm1_ext(), false)).unwrap();
    root["skins"].as_array_mut().unwrap().insert(0, json!({ "name": "Face", "joints": [joint("head")] }));
    root["nodes"][BODY]["skin"] = json!(1);
    let out = reg().import(&t.write("a.gltf", root.to_string()), OpOptions { options_json: Some(json!({ "merge_skeletons": false }).to_string()), ..OpOptions::default() }).unwrap();
    let r = out.report.to_text();
    let w = out.report.entries.iter().find(|e| e.code == "VRM_SHARED_JOINTS").unwrap_or_else(|| panic!("{r}"));
    assert!(w.message.starts_with("1 joint node(s)"), "{}", w.message);
    let o = t.0.join("o.vrm");
    let x = reg().export(&out.scene, &o, opts(META)).unwrap();
    assert!(!x.report.has_errors(), "{}", x.report.to_text());
    let root = glb_json(&o);
    assert_bones_on_named_nodes(&root, "shared");
    let hb = &root["extensions"]["VRMC_vrm"]["humanoid"]["humanBones"];
    let head = hb["head"]["node"].as_u64().unwrap() as usize;
    let neck = hb["neck"]["node"].as_u64().unwrap() as usize;
    assert!(root["nodes"][neck]["children"].as_array().unwrap().contains(&json!(head)), "head under neck");
}

// ------------------------------------------------------------------ validator

#[test]
fn vrm_export_validates_meta_and_the_humanoid() {
    let t = Tmp::new("vrmval");
    let base = import(&t.write("a.gltf", humanoid_doc(vrm1_ext(), false))).scene;
    let o = t.0.join("o.vrm");
    let fails = |s: &IrScene, o_json: &str, code: &str| -> String {
        let rep = export_err(reg().export(s, &o, opts(o_json)));
        let e = rep.entries.iter().find(|e| e.code == code).unwrap_or_else(|| panic!("{code}: {}", rep.to_text()));
        assert_eq!(e.category, bw_core::Category::Error);
        e.message.clone()
    };

    // Missing meta: never guessed.
    let mut s = base.clone();
    s.extensions.data.get_mut("vrm:VRMC_vrm").unwrap().as_object_mut().unwrap().remove("meta");
    let m = fails(&s, "{}", "VRM_META_REQUIRED");
    assert!(m.contains("name, authors, licenseUrl"), "{m}");
    let m = fails(&s, r#"{"meta":{"name":"x","authors":[""],"licenseUrl":"u"}}"#, "VRM_META_REQUIRED");
    assert!(m.contains("missing authors"), "{m}");
    let m = fails(&base, r#"{"meta":{"commercialUsage":"sometimes","allowRedistribution":"yes"}}"#, "VRM_META_INVALID");
    assert!(m.contains("commercialUsage must be one of personalNonProfit") && m.contains("allowRedistribution must be true or false"), "{m}");
    // An options value of null removes an imported field.
    fails(&base, r#"{"meta":{"licenseUrl":null}}"#, "VRM_META_REQUIRED");
    assert!(!o.exists(), "nothing written on failure");

    // A required bone not mapped.
    let mut s = base.clone();
    for b in s.skeletons.iter_mut().flat_map(|k| &mut k.bones) {
        if b.name == "J_leftHand" {
            b.standard_map.clear();
        }
    }
    let m = fails(&s, "{}", "VRM_HUMANOID_REQUIRED");
    assert!(m.contains("leftHand"), "{m}");
    // The thumb chain needs its parent: proximal without metacarpal.
    let mut s = base.clone();
    for b in s.skeletons.iter_mut().flat_map(|k| &mut k.bones) {
        if b.name == "J_leftThumbMetacarpal" {
            b.standard_map.clear();
        }
    }
    assert!(fails(&s, "{}", "VRM_HUMANOID_DEPENDENCY").contains("leftThumbProximal needs leftThumbMetacarpal"));
    // Humanoid parent order.
    let mut s = base.clone();
    for b in s.skeletons.iter_mut().flat_map(|k| &mut k.bones) {
        match b.name.as_str() {
            "J_head" => b.standard_map.insert("humanoid".into(), "neck".into()),
            "J_neck" => b.standard_map.insert("humanoid".into(), "head".into()),
            _ => None,
        };
    }
    assert!(fails(&s, "{}", "VRM_HUMANOID_HIERARCHY").contains("head is not below neck"));

    // Facing -Z: the model turned 180 degrees about Y.
    let mut s = base.clone();
    let hips = s.skeletons[0].bones.iter_mut().find(|b| b.name == "J_hips").unwrap();
    hips.rest_local.r = [0.0, 1.0, 0.0, 0.0];
    let m = fails(&s, "{}", "VRM_NOT_FACING_PLUS_Z");
    assert!(m.contains("rotate the model 180 degrees about Y"), "{m}");

    // Non-uniform scale.
    let mut s = base.clone();
    s.nodes.iter_mut().find(|n| n.name == "body").unwrap().local.s = [1.0, 2.0, 1.0];
    assert!(fails(&s, "{}", "VRM_NODE_SCALE").contains("'body'"));

    // Warnings only: arms down (not a T-pose), feet below the ground.
    let mut s = base.clone();
    for b in s.skeletons.iter_mut().flat_map(|k| &mut k.bones) {
        match b.name.as_str() {
            "J_leftLowerArm" => b.rest_local.t = [0.0, -0.25, 0.0],
            "J_hips" => b.rest_local.t = [0.0, 2.0, 0.0],
            _ => {}
        }
    }
    let out = reg().export(&s, &o, OpOptions::default()).unwrap();
    let c = codes(&out.report);
    assert!(c.contains(&"VRM_NOT_T_POSE") && c.contains(&"VRM_FEET_NOT_ON_GROUND"), "{}", out.report.to_text());
    assert!(!out.report.has_errors(), "{}", out.report.to_text());
}

// ------------------------------------------------------------------ verbatim root extensions

#[test]
fn verbatim_root_extensions_warn_when_node_indices_move() {
    let t = Tmp::new("vrmext");
    let ext = json!({ "EXT_example_rig": { "rootNode": 0 }, "KHR_lights_punctual": { "lights": [{ "type": "point" }] } });
    let a = import(&t.write("a.gltf", humanoid_doc(ext, false))).scene;
    assert!(a.extensions.data.contains_key("gltf:root:node_order"));
    let o = t.0.join("o.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    let w = out.report.entries.iter().find(|e| e.code == "GLTF_EXTENSION_NODE_INDICES").unwrap_or_else(|| panic!("{}", out.report.to_text()));
    assert_eq!(w.category, bw_core::Category::Warning);
    assert!(w.message.contains("EXT_example_rig") && !w.message.contains("KHR_lights_punctual"), "{}", w.message);
    let root = glb_json(&o);
    assert_eq!(root["extensions"]["EXT_example_rig"], json!({ "rootNode": 0 }), "kept as read");
    assert!(root["scenes"][0]["extras"]["bonewrite"]["extensions"].get("gltf:root:node_order").is_none(), "node order never written");

    // Node-free root extensions only: no node order, no warning.
    let a = import(&t.write("b.gltf", humanoid_doc(json!({ "KHR_lights_punctual": { "lights": [] } }), false))).scene;
    assert!(!a.extensions.data.contains_key("gltf:root:node_order"));
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    assert!(!codes(&out.report).contains(&"GLTF_EXTENSION_NODE_INDICES"));
}

#[test]
fn unchanged_node_order_does_not_warn() {
    let t = Tmp::new("vrmext2");
    // A document already in the writer's order (one plain node): nothing moves.
    let mut d = Doc::default();
    let pos = d.f32s(&TRI, 3, "VEC3");
    let root = json!({
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": "n", "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": pos } }] }],
        "extensions": { "EXT_example_rig": { "rootNode": 0 } },
    });
    let a = import(&t.write("a.gltf", d.finish(root, None).0)).scene;
    let out = reg().export(&a, &t.0.join("o.glb"), OpOptions::default()).unwrap();
    assert!(!codes(&out.report).contains(&"GLTF_EXTENSION_NODE_INDICES"), "{}", out.report.to_text());
}

// ------------------------------------------------------------------ v2 host

static INFO_V2: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"bonewrite.gltf".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };
extern "C" fn info_v2() -> *const RigPluginInfo {
    &INFO_V2
}

#[test]
fn v2_host_keeps_vrm_unmapped_in_the_bag() {
    let manifest: &'static str = Box::leak(MANIFEST.replace("api_version = \"3\"", "api_version = \"2\"").into_boxed_str());
    let mut r2 = bw_plugin_host::Registry::default();
    r2.register_builtin(PluginEntry { info: info_v2, manifest_toml: manifest, ..ENTRY }).unwrap();
    let t = Tmp::new("vrmv2");
    let out = r2.import(&t.write("a.gltf", humanoid_doc(vrm1_ext(), false)), OpOptions::default()).unwrap();
    let (s, r) = (&out.scene, out.report.to_text());
    assert!(codes(&out.report).contains(&"VRM_RIG_API_UNAVAILABLE"), "{r}");
    assert!(humanoid_of(s).is_empty() && s.rig.expressions.is_empty(), "no rig data on v2");
    let v = &s.extensions.data["vrm:VRMC_vrm"];
    assert_eq!(v["humanoid"]["humanBones"]["hips"]["node"]["name"], "J_hips", "{v}");
    assert!(v["expressions"]["preset"]["aa"]["morphTargetBinds"][0]["node"]["$bw"] == "node");

    // The kept data is still written with this output's indices.
    let o = t.0.join("o.glb");
    r2.export(s, &o, OpOptions::default()).unwrap();
    let root = glb_json(&o);
    assert_bones_on_named_nodes(&root, "v2");
    assert_eq!(node_name(&root, &root["extensions"]["VRMC_vrm"]["expressions"]["preset"]["aa"]["morphTargetBinds"][0]["node"]), "body");
}

// ------------------------------------------------------------------ VRMC_node_constraint (ADR-0056)

/// The humanoid with aim, rotation and roll constraints on joints, and an
/// aim whose source is the (non-joint) body node.
fn constrained_doc() -> String {
    let mut root: Value = serde_json::from_str(&humanoid_doc(vrm1_ext(), true)).unwrap();
    let nc = |c: Value| json!({ "VRMC_node_constraint": { "specVersion": "1.0", "constraint": c } });
    root["nodes"][joint("head")]["extensions"] =
        nc(json!({ "aim": { "name": "look", "source": joint("leftHand"), "aimAxis": "NegativeZ", "weight": 0.75, "extras": { "tool": "x" } } }));
    root["nodes"][joint("rightLowerArm")]["extensions"] = nc(json!({ "roll": { "source": joint("rightHand"), "rollAxis": "X", "weight": 0.5 } }));
    root["nodes"][joint("neck")]["extensions"] = nc(json!({ "aim": { "source": BODY, "aimAxis": "PositiveX" } }));
    serde_json::to_string(&root).unwrap()
}

#[test]
fn vrmc_node_constraint_import_maps_aim_and_rotation_and_keeps_roll() {
    let t = Tmp::new("vrmc");
    let out = import(&t.write("a.gltf", constrained_doc()));
    let (s, r) = (&out.scene, out.report.to_text());
    let c = codes(&out.report);
    assert!(c.contains(&"GLTF_VRM_CONSTRAINT_MAPPED") && c.contains(&"GLTF_VRM_CONSTRAINT_KEPT"), "{r}");
    let bone = |k: bw_ir::BoneKey| s.skeletons.iter().find(|x| x.id == k.skeleton).unwrap().bones.iter().find(|b| b.id == k.bone).unwrap().name.clone();
    let by_owner = |n: &str| s.rig.constraints.iter().find(|c| bone(c.owner) == n).unwrap_or_else(|| panic!("{n}: {:?}", s.rig.constraints));
    assert_eq!(s.rig.constraints.len(), 3, "{r}");
    let look = by_owner("J_head");
    assert_eq!((look.name.as_str(), look.influence), ("look", 0.75));
    let bw_ir::ConstraintKind::Aim { target: bw_ir::Target::Bone { skeleton, bone: b }, aim_axis, up_target: None, .. } = look.kind else { panic!("{:?}", look.kind) };
    assert_eq!((bone(bw_ir::BoneKey { skeleton, bone: b }), aim_axis), ("J_leftHand".to_string(), [0.0, 0.0, -1.0]));
    assert_eq!(look.properties["vrm:node_constraint"], json!({ "specVersion": "1.0", "constraint": { "name": "look", "extras": { "tool": "x" } } }));
    let neck = by_owner("J_neck");
    let bw_ir::ConstraintKind::Aim { target: bw_ir::Target::Node { node }, aim_axis: [1.0, 0.0, 0.0], .. } = neck.kind else { panic!("{:?}", neck.kind) };
    assert_eq!(s.nodes.iter().find(|n| n.id == node).unwrap().name, "body");
    assert!(matches!(by_owner("J_leftLowerArm").kind, bw_ir::ConstraintKind::CopyTransform { rotation: true, location: false, scale: false, .. }));
    // Roll has no IR kind: it stays on its node in the bag.
    let kept: Vec<&Value> = s.extensions.data.iter().filter(|(k, _)| k.starts_with("gltf:bone:") && k.ends_with(":extensions")).map(|(_, v)| v).collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["VRMC_node_constraint"]["constraint"]["roll"]["source"]["name"], "J_rightHand");

    // A .glb export writes all four back (the three from VRMC by default), with this file's indices.
    let o = t.0.join("o.glb");
    let out = reg().export(s, &o, OpOptions::default()).unwrap();
    assert!(!codes(&out.report).contains(&"GLTF_VRM_CONSTRAINT_APPROXIMATED"), "came from VRM: {}", out.report.to_text());
    let root = glb_json(&o);
    let ext = |n: &str| root["nodes"].as_array().unwrap().iter().find(|x| x["name"] == n).unwrap()["extensions"]["VRMC_node_constraint"].clone();
    let h = ext("J_head");
    assert_eq!(h["constraint"]["aim"]["aimAxis"], "NegativeZ");
    assert_eq!((h["constraint"]["aim"]["weight"].clone(), h["constraint"]["aim"]["name"].clone()), (json!(0.75), json!("look")));
    assert_eq!(h["constraint"]["aim"]["extras"]["tool"], "x");
    assert_eq!(node_name(&root, &h["constraint"]["aim"]["source"]), "J_leftHand");
    assert_eq!(node_name(&root, &ext("J_neck")["constraint"]["aim"]["source"]), "body");
    assert_eq!(node_name(&root, &ext("J_rightLowerArm")["constraint"]["roll"]["source"]), "J_rightHand");
    assert_eq!(ext("J_rightLowerArm")["constraint"]["roll"]["rollAxis"], "X");
    assert_eq!(node_name(&root, &ext("J_leftLowerArm")["constraint"]["rotation"]["source"]), "J_leftUpperArm");

    // Re-import: the same constraints, nothing doubled; the next export is identical.
    let b = import(&o).scene;
    assert_eq!(super::constraints::named(s), super::constraints::named(&b));
    let o2 = t.0.join("o2.glb");
    reg().export(&b, &o2, OpOptions::default()).unwrap();
    assert_same_bytes(&o, &o2, "vrmc export idempotent");

    // Option false: VRMC only for the kept roll; the rest is in the extras copy.
    let out = reg().export(s, &o, opts(r#"{"vrm_node_constraints":false}"#)).unwrap();
    assert!(codes(&out.report).contains(&"GLTF_CONSTRAINT_EXTRAS_ONLY"), "{}", out.report.to_text());
    let root = glb_json(&o);
    let with: Vec<&str> =
        root["nodes"].as_array().unwrap().iter().filter(|n| n.pointer("/extensions/VRMC_node_constraint").is_some()).filter_map(|n| n["name"].as_str()).collect();
    assert_eq!(with, ["J_rightLowerArm"]);
    assert_eq!(super::constraints::named(s), super::constraints::named(&import(&o).scene));
}

#[test]
fn v2_host_keeps_vrmc_node_constraints_in_the_bag() {
    let manifest: &'static str = Box::leak(MANIFEST.replace("api_version = \"3\"", "api_version = \"2\"").into_boxed_str());
    let mut r2 = bw_plugin_host::Registry::default();
    r2.register_builtin(PluginEntry { info: info_v2, manifest_toml: manifest, ..ENTRY }).unwrap();
    let t = Tmp::new("vrmcv2");
    let s = r2.import(&t.write("a.gltf", constrained_doc()), OpOptions::default()).unwrap().scene;
    assert!(s.rig.constraints.is_empty());
    let kept = s.extensions.data.iter().filter(|(k, _)| k.starts_with("gltf:bone:") && k.ends_with(":extensions")).count();
    assert_eq!(kept, 4);
}
