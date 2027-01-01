//! Constraint tests (ADR-0056): the exact copy in scene
//! `extras.bonewrite.rig` and `VRMC_node_constraint` export.

use super::*;
use bw_ir::{BoneKey, Channel, ConstraintKind as K, DriverSource, IrAttribute, IrConstraint, IrNode, Range, Target};
use bw_math::Trs;

/// `chain_3bone` plus a second skeleton inserted first (so skeleton ids,
/// skeleton handles, bone ids and glTF node indices all differ), a free
/// node, and one constraint of every kind across both skeletons.
pub(super) fn rig_scene() -> IrScene {
    let mut s = import(&fixtures().join("chain_3bone.glb")).scene;
    let mut k = s.skeletons[0].clone();
    k.id = s.next_skeleton_id() + 5;
    k.name = "second".into();
    for b in &mut k.bones {
        b.name = format!("second_{}", b.name);
        b.id += 10;
    }
    for b in &mut s.skeletons[0].bones {
        b.id += 3;
    }
    s.skeletons.insert(0, k);
    let id = s.next_node_id() + 2;
    s.nodes.push(IrNode { id, name: "goal".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: None, tags: vec![], visible: true });
    let (a, b) = (&s.skeletons[1], &s.skeletons[0]);
    let ka = |i: usize| BoneKey { skeleton: a.id, bone: a.bones[i].id };
    let kb = |i: usize| BoneKey { skeleton: b.id, bone: b.bones[i].id };
    let node = Target::Node { node: id };
    let point = Target::Point { position: [0.25, 1.5, -0.125] };
    let r = |min, max| Some(Range { min, max });
    let trs = |x: f64| Trs { t: [x, 0.5, 0.0], r: [0.0, 0.0, 0.38268343236508984, 0.9238795325112867], s: [1.0, 2.0, 1.0] };
    let kinds: Vec<(BoneKey, K)> = vec![
        (ka(2), K::TwoBoneIk { target: Target::bone(kb(2)), pole: Some(node) }),
        (ka(2), K::Fabrik { target: point, chain_len: 3, iterations: 8, tolerance: 1e-3 }),
        (kb(2), K::Ccd { target: Target::bone(ka(0)), chain_len: 2, iterations: 16, tolerance: 1e-4 }),
        (ka(1), K::Aim { target: Target::bone(kb(1)), aim_axis: [1.0, 0.0, 0.0], up_axis: [0.0, 1.0, 0.0], up_target: Some(node) }),
        (kb(1), K::Aim { target: Target::bone(ka(1)), aim_axis: [0.0, 0.0, -1.0], up_axis: [0.0, 1.0, 0.0], up_target: None }),
        (kb(2), K::CopyTransform { source: node, location: false, rotation: true, scale: false }),
        (ka(0), K::CopyTransform { source: Target::bone(kb(0)), location: true, rotation: true, scale: true }),
        (ka(1), K::LimitRotation { axes: [r(-0.5, 0.5), None, r(0.0, 1.25)] }),
        (kb(0), K::Distance { target: node, range: Range { min: 0.1, max: 2.0 } }),
        (kb(1), K::Path { points: vec![[0.0, 0.0, 0.0], [1.0, 0.5, 0.0], [2.0, 0.0, 1.0]], closed: true, offset: 0.25, follow: true }),
        (ka(1), K::Hinge { axis: [0.0, 0.0, 1.0], limits: r(-1.0, 0.5), spring: Some(10.0), damping: Some(0.5) }),
        (ka(2), K::Ball { swing_limit: Some(0.75), twist: r(-0.25, 0.25), spring: None, damping: Some(1.0) }),
        (kb(2), K::Slider { axis: [0.0, 1.0, 0.0], limits: r(0.0, 0.3), spring: None, damping: None }),
        (kb(0), K::Fixed),
        (
            ka(0),
            K::Driver {
                source: DriverSource::Bone { skeleton: b.id, bone: b.bones[1].id, channel: Channel::RotateZ },
                channel: Channel::TranslateX,
                ratio: -2.0,
                offset: 0.5,
                clamp: r(-1.0, 1.0),
            },
        ),
        (kb(1), K::Driver { source: DriverSource::Attribute { name: "wheel".into() }, channel: Channel::RotateX, ratio: 1.0, offset: 0.0, clamp: None }),
        (ka(2), K::ChildOf { spaces: vec![Target::bone(kb(0)), node, point], offsets: vec![trs(0.0), trs(1.0), trs(-1.0)], active: 1 }),
    ];
    s.rig.constraints = kinds
        .into_iter()
        .enumerate()
        .map(|(i, (owner, kind))| IrConstraint {
            id: 100 + 2 * i as u32,
            name: format!("{}_{i}", kind.type_name()),
            owner,
            enabled: i != 7,
            influence: if i == 3 { 0.25 } else { 1.0 },
            kind,
            properties: if i == 1 { [("test:note".to_string(), json!({ "skeleton": 99, "bone": 99 }))].into() } else { Default::default() },
        })
        .collect();
    s.rig.opaque_constraints = vec![json!({ "type": "maya:spline_ik", "curve": "c1", "nodes": [3, 4] })];
    s.rig.attributes = vec![IrAttribute { name: "wheel".into(), value: 0.5, default: 0.0, range: r(-1.0, 1.0) }];
    s
}

/// Constraints with every bone / node reference replaced by names, so
/// scenes with other ids compare equal.
pub(super) fn named(s: &IrScene) -> Vec<Value> {
    fn walk(v: &mut Value, s: &IrScene) {
        match v {
            Value::Object(o) => {
                if let (Some(sk), Some(b)) = (o.get("skeleton").and_then(Value::as_u64), o.get("bone").and_then(Value::as_u64)) {
                    let k = s.skeletons.iter().find(|k| u64::from(k.id) == sk).expect("skeleton");
                    let bone = k.bones.iter().find(|x| u64::from(x.id) == b).expect("bone");
                    o.remove("skeleton");
                    o.insert("bone".into(), format!("{}/{}", k.name, bone.name).into());
                } else if o.get("kind").and_then(Value::as_str) == Some("node") {
                    let id = o["node"].as_u64().unwrap();
                    o.insert("node".into(), s.nodes.iter().find(|n| u64::from(n.id) == id).expect("node").name.clone().into());
                }
                for (k, x) in o.iter_mut() {
                    if k != "properties" {
                        walk(x, s);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, s)),
            _ => {}
        }
    }
    s.rig
        .constraints
        .iter()
        .map(|c| {
            let mut v = serde_json::to_value(c).unwrap();
            walk(&mut v, s);
            v
        })
        .collect()
}

fn assert_same_rig(a: &IrScene, b: &IrScene, ctx: &str) {
    assert_eq!(named(a), named(b), "{ctx}: constraints");
    assert_eq!(a.rig.opaque_constraints, b.rig.opaque_constraints, "{ctx}: opaque constraints");
    assert_eq!(a.rig.attributes, b.rig.attributes, "{ctx}: attributes");
}

fn doc_of(p: &Path) -> Value {
    let d = std::fs::read(p).unwrap();
    if d.starts_with(b"glTF") {
        let n = u32::from_le_bytes([d[12], d[13], d[14], d[15]]) as usize;
        serde_json::from_slice(&d[20..20 + n]).unwrap()
    } else {
        serde_json::from_slice(&d).unwrap()
    }
}

fn node_named<'a>(root: &'a Value, name: &str) -> &'a Value {
    root["nodes"].as_array().unwrap().iter().find(|n| n["name"] == name).unwrap_or_else(|| panic!("node {name}"))
}

#[test]
fn every_constraint_kind_round_trips_through_glb() {
    let t = Tmp::new("cons");
    let a = rig_scene();
    assert_eq!(a.rig.constraints.len(), 17);
    let o = t.0.join("a.glb");
    let out = reg().export(&a, &o, OpOptions::default()).unwrap();
    let (r, c) = (out.report.to_text(), codes(&out.report));
    for gone in ["EXPORT_CONSTRAINTS_DROPPED", "EXPORT_OPAQUE_CONSTRAINTS_DROPPED", "EXPORT_ATTRIBUTES_DROPPED", "GLTF_VRM_CONSTRAINT_APPROXIMATED"] {
        assert!(!c.contains(&gone), "{gone}: {r}");
    }
    assert!(c.contains(&"GLTF_CONSTRAINT_EXTRAS_ONLY") && c.contains(&"GLTF_ATTRIBUTES_IN_EXTRAS"), "{r}");
    let root = doc_of(&o);
    let x = &root["scenes"][0]["extras"]["bonewrite"]["rig"];
    assert_eq!(x["schema"], "bonewrite.rig/1");
    assert_eq!(x["constraints"].as_array().unwrap().len(), 17);
    // References are glTF nodes plus names.
    let owner = &x["constraints"][0]["owner"];
    assert_eq!(root["nodes"][owner["gltf_node"].as_u64().unwrap() as usize]["name"], owner["name"]);
    assert!(!root.to_string().contains("VRMC_node_constraint"), "a .glb writes no VRMC by default");

    let b = import(&o);
    assert!(!codes(&b.report).iter().any(|c| c.contains("UNRESOLVED") || c.starts_with("RIG_JSON")), "{}", b.report.to_text());
    let b = b.scene;
    assert_same_rig(&a, &b, "glb");
    let ids: Vec<u32> = b.rig.constraints.iter().map(|c| c.id).collect();
    assert_eq!(ids, (0..17).map(|i| 100 + 2 * i).collect::<Vec<_>>(), "ids kept");
    let o2 = t.0.join("b.glb");
    reg().export(&b, &o2, OpOptions::default()).unwrap();
    assert_same_bytes(&o, &o2, "constraint export idempotent");
}

#[test]
fn bone_tags_survive_a_rig_without_constraints() {
    // Run 18: tags rode along only in the constraints' extras copy, so a
    // tagged rig without constraints lost them.
    let t = Tmp::new("constags");
    let mut a = import(&fixtures().join("chain_3bone.glb")).scene;
    assert!(a.rig.constraints.is_empty() && a.rig.attributes.is_empty() && a.rig.opaque_constraints.is_empty());
    {
        let b = &mut a.skeletons[0].bones;
        b[0].semantic_tags = vec!["muscle".into()];
        b[1].standard_map.insert("humanoid".into(), "spine".into());
        b[1].side = bw_ir::BoneSide::Left;
        b[2].limits = Some(bw_ir::JointLimits { lower: -0.5, upper: 1.25 });
    }
    let o = t.0.join("a.glb");
    reg().export(&a, &o, OpOptions::default()).unwrap();
    let x = &doc_of(&o)["scenes"][0]["extras"]["bonewrite"]["rig"];
    assert_eq!(x["schema"], "bonewrite.rig/1", "the rig copy is written for the bones alone");
    assert!(x.get("constraints").is_none(), "no empty constraint list");
    let b = import(&o).scene;
    let (x, y) = (&a.skeletons[0].bones, &b.skeletons[0].bones);
    assert_eq!(y[0].semantic_tags, x[0].semantic_tags);
    assert_eq!(y[1].standard_map, x[1].standard_map);
    assert_eq!(y[1].side, x[1].side);
    assert_eq!(y[2].limits, x[2].limits);
    // An untagged rig still writes no rig copy.
    let plain = import(&fixtures().join("chain_3bone.glb")).scene;
    let o2 = t.0.join("plain.glb");
    reg().export(&plain, &o2, OpOptions::default()).unwrap();
    assert!(doc_of(&o2)["scenes"][0]["extras"]["bonewrite"].get("rig").is_none(), "nothing to carry, nothing written");
}

/// A rig whose bone order is not the importer's (bones inserted mid-list and
/// appended under early parents, as `add_ribcage` does): every bone record
/// (tags, side, partner, humanoid map, limits) lands on the bone of the same
/// name. v1.11.5 applied them by the writer's index, and a ribcage file's
/// "ribcage" tags landed on the arm and shoulder-blade bones.
#[test]
fn bone_records_follow_their_bone_when_the_importer_orders_bones_differently() {
    let t = Tmp::new("consorder");
    let mut a = import(&fixtures().join("chain_3bone.glb")).scene;
    let names0: Vec<String> = a.skeletons[0].bones.iter().map(|b| b.name.clone()).collect();
    {
        let sk = &mut a.skeletons[0];
        let mut id = sk.next_bone_id();
        let mut mk = |parent: i32, name: &str, x: f64| {
            let b = bw_ir::IrBone::new(id, parent, name, Trs { t: [x, 0.1, 0.0], ..Trs::IDENTITY }, 0.1);
            id += 1;
            b
        };
        // Appended under the root, one under the other, then a sibling of the
        // root's child inserted at index 1.
        let (l, r) = (mk(0, "rib_01_l", 0.1), mk(0, "rib_01_r", -0.1));
        sk.bones.push(l);
        sk.bones.push(r);
        let tip = mk(3, "rib_01_end_l", 0.1);
        sk.bones.push(tip);
        let st = mk(0, "sternum", 0.0);
        sk.bones.insert(1, st);
        for b in sk.bones.iter_mut().skip(2) {
            if b.parent_index >= 1 {
                b.parent_index += 1;
            }
        }
        let find = |sk: &bw_ir::IrSkeleton, n: &str| sk.bones.iter().position(|b| b.name == n).unwrap();
        let (il, ir, is, it) = (find(sk, "rib_01_l"), find(sk, "rib_01_r"), find(sk, "sternum"), find(sk, "rib_01_end_l"));
        let (idl, idr) = (sk.bones[il].id, sk.bones[ir].id);
        for i in [il, ir, is, it] {
            sk.bones[i].semantic_tags = vec!["ribcage".into()];
        }
        sk.bones[il].side = bw_ir::BoneSide::Left;
        sk.bones[ir].side = bw_ir::BoneSide::Right;
        sk.bones[il].symmetry_partner = Some(idr);
        sk.bones[ir].symmetry_partner = Some(idl);
        sk.bones[is].standard_map.insert("humanoid".into(), "upperChest".into());
        sk.bones[it].limits = Some(bw_ir::JointLimits { lower: -0.25, upper: 0.5 });
        sk.recount_roots();
    }
    let o = t.0.join("a.glb");
    reg().export(&a, &o, OpOptions::default()).unwrap();
    // Records name their glTF node (and partner) by index and name.
    let root = doc_of(&o);
    let recs = root["scenes"][0]["extras"]["bonewrite"]["rig"]["bones"].as_array().unwrap().clone();
    for r in &recs {
        assert!(r.get("bone").is_none() && r.get("skeleton").is_none(), "{r}");
        assert_eq!(root["nodes"][r["gltf_node"].as_u64().unwrap() as usize]["name"], r["name"], "{r}");
    }
    let b = import(&o);
    assert!(!codes(&b.report).iter().any(|c| c.contains("UNRESOLVED") || c.starts_with("RIG_JSON")), "{}", b.report.to_text());
    let (x, y) = (&a.skeletons[0], &b.scene.skeletons[0]);
    let xo: Vec<&str> = x.bones.iter().map(|b| b.name.as_str()).collect();
    let yo: Vec<&str> = y.bones.iter().map(|b| b.name.as_str()).collect();
    assert_ne!(xo, yo, "the importer must order these bones differently, or the test proves nothing");
    let partner = |sk: &bw_ir::IrSkeleton, bb: &bw_ir::IrBone| bb.symmetry_partner.map(|p| sk.bones[sk.index_of(p).unwrap()].name.clone());
    for xb in &x.bones {
        let yb = y.bones.iter().find(|b| b.name == xb.name).unwrap();
        let n = &xb.name;
        assert_eq!(yb.semantic_tags, xb.semantic_tags, "{n} tags");
        assert_eq!(yb.side, xb.side, "{n} side");
        assert_eq!(yb.standard_map, xb.standard_map, "{n} humanoid map");
        assert_eq!(yb.limits, xb.limits, "{n} limits");
        assert_eq!(partner(y, yb), partner(x, xb), "{n} partner");
    }
    assert!(names0.iter().all(|n| y.bones.iter().find(|b| &b.name == n).unwrap().semantic_tags.is_empty()), "the original bones stay untagged");

    // A v1.11.5 file: raw (skeleton, writer bone index) records. They map
    // through the writer's contiguous bone layout to the same bones.
    let mut old = root.clone();
    let base = recs.iter().map(|r| r["gltf_node"].as_u64().unwrap()).min().unwrap();
    for r in old["scenes"][0]["extras"]["bonewrite"]["rig"]["bones"].as_array_mut().unwrap() {
        let o = r.as_object_mut().unwrap();
        let g = o.remove("gltf_node").unwrap().as_u64().unwrap();
        o.remove("name");
        o.insert("skeleton".into(), json!(0));
        o.insert("bone".into(), json!(g - base));
        if let Some(p) = o.get("symmetry_partner").and_then(|p| p.get("gltf_node")).and_then(Value::as_u64) {
            o.insert("symmetry_partner".into(), json!(p - base));
        }
    }
    let legacy_glb = t.0.join("legacy.glb");
    {
        let d = std::fs::read(&o).unwrap();
        let n = u32::from_le_bytes([d[12], d[13], d[14], d[15]]) as usize;
        let mut js = serde_json::to_vec(&old).unwrap();
        while js.len() % 4 != 0 {
            js.push(b' ');
        }
        let bin = &d[20 + n..];
        let mut out = Vec::new();
        out.extend_from_slice(&d[0..8]);
        out.extend_from_slice(&((12 + 8 + js.len() + bin.len()) as u32).to_le_bytes());
        out.extend_from_slice(&(js.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&js);
        out.extend_from_slice(bin);
        std::fs::write(&legacy_glb, out).unwrap();
    }
    let c = import(&legacy_glb).scene;
    let z = &c.skeletons[0];
    for xb in &x.bones {
        let zb = z.bones.iter().find(|b| b.name == xb.name).unwrap();
        assert_eq!(zb.semantic_tags, xb.semantic_tags, "legacy {} tags", xb.name);
        assert_eq!(zb.side, xb.side, "legacy {} side", xb.name);
        assert_eq!(partner(z, zb), partner(x, xb), "legacy {} partner", xb.name);
    }
}

#[test]
fn renumbered_nodes_resolve_by_name_and_unresolvable_ones_stay_opaque() {
    let t = Tmp::new("consrn");
    let a = rig_scene();
    let o = t.0.join("a.gltf");
    reg().export(&a, &o, OpOptions::default()).unwrap();
    let mut root = doc_of(&o);
    // Another tool renumbered every node: indices are now wrong, names right.
    fn scramble(v: &mut Value) {
        match v {
            Value::Object(o) => {
                if let Some(g) = o.get_mut("gltf_node") {
                    *g = json!(g.as_u64().unwrap() + 1);
                }
                o.values_mut().for_each(scramble);
            }
            Value::Array(a) => a.iter_mut().for_each(scramble),
            _ => {}
        }
    }
    scramble(&mut root["scenes"][0]["extras"]["bonewrite"]["rig"]);
    let p = t.write("renumbered.gltf", serde_json::to_vec(&root).unwrap());
    let b = import(&p);
    assert!(!codes(&b.report).contains(&"GLTF_CONSTRAINT_REF_UNRESOLVED"), "{}", b.report.to_text());
    assert_same_rig(&a, &b.scene, "renumbered");

    // A name that no node has: that constraint is kept as an opaque record.
    root["scenes"][0]["extras"]["bonewrite"]["rig"]["constraints"][2]["owner"]["name"] = json!("no such bone");
    let p = t.write("broken.gltf", serde_json::to_vec(&root).unwrap());
    let b = import(&p);
    let r = b.report.to_text();
    assert!(codes(&b.report).contains(&"GLTF_CONSTRAINT_REF_UNRESOLVED"), "{r}");
    assert_eq!(b.scene.rig.constraints.len(), 16, "{r}");
    assert_eq!(b.scene.rig.opaque_constraints.len(), 2, "{r}");
    assert_eq!(b.scene.rig.opaque_constraints[0]["name"], "ccd_2");
}

#[test]
fn vrm_node_constraints_option_writes_mappable_constraints() {
    let t = Tmp::new("consvrmc");
    let a = rig_scene();
    let o = t.0.join("a.glb");
    let out = reg().export(&a, &o, OpOptions { options_json: Some(r#"{"vrm_node_constraints":true}"#.into()), ..Default::default() }).unwrap();
    let (r, c) = (out.report.to_text(), codes(&out.report));
    assert!(c.contains(&"GLTF_VRM_CONSTRAINT_APPROXIMATED") && c.contains(&"GLTF_CONSTRAINT_EXTRAS_ONLY"), "{r}");
    let root = doc_of(&o);
    // skeletons[0] is the inserted "second" skeleton (kb), skeletons[1] the original (ka).
    let aim = &node_named(&root, &a.skeletons[0].bones[1].name)["extensions"]["VRMC_node_constraint"];
    assert_eq!(aim["specVersion"], "1.0", "{root}");
    let inner = &aim["constraint"]["aim"];
    assert_eq!(inner["aimAxis"], "NegativeZ");
    assert_eq!(inner["weight"], json!(1.0));
    assert_eq!(root["nodes"][inner["source"].as_u64().unwrap() as usize]["name"], json!(a.skeletons[1].bones[1].name));
    assert_eq!(inner["extras"]["bonewrite"]["constraint"], json!(108));
    let rot = &node_named(&root, &a.skeletons[0].bones[2].name)["extensions"]["VRMC_node_constraint"]["constraint"]["rotation"];
    assert_eq!(root["nodes"][rot["source"].as_u64().unwrap() as usize]["name"], "goal");
    let vrmc = root["nodes"].as_array().unwrap().iter().filter(|n| n.pointer("/extensions/VRMC_node_constraint").is_some()).count();
    assert_eq!(vrmc, 2, "only the aim without up target and the rotation-only copy");
    assert!(root["extensionsUsed"].as_array().unwrap().contains(&json!("VRMC_node_constraint")));

    // The re-import reads the exact copy and does not import the VRMC ones twice.
    let b = import(&o);
    assert!(!codes(&b.report).contains(&"GLTF_VRM_CONSTRAINT_MAPPED"), "{}", b.report.to_text());
    assert_same_rig(&a, &b.scene, "vrmc");
    assert!(!b.scene.extensions.data.keys().any(|k| k.ends_with(":extensions")), "{:?}", b.scene.extensions.data.keys());

    // false: none, even for a .glb.
    let out = reg().export(&a, &o, OpOptions { options_json: Some(r#"{"vrm_node_constraints":false}"#.into()), ..Default::default() }).unwrap();
    assert!(!codes(&out.report).contains(&"GLTF_VRM_CONSTRAINT_APPROXIMATED"));
    assert!(!doc_of(&o).to_string().contains("VRMC_node_constraint"));
}
