//! Constraint and rotation-limit tests (ADR-0056): IR → FBX → IR for every
//! constraint kind FBX has an object for, the reports for the rest, the
//! written FBX as ufbx sees it, and the v2-host fallback.

use super::*;
use bw_ir::{BoneKey, Channel, ConstraintKind as K, DriverSource, IrAttribute, IrConstraint, IrNode, JointLimits, Range, Target};
use serde_json::{Value, json};

fn node(id: u32, name: &str, t: [f64; 3]) -> IrNode {
    IrNode { id, name: name.into(), parent: None, local: Trs { t, ..Trs::IDENTITY }, mesh: None, skeleton: None, tags: vec![], visible: true }
}

/// `chain_3bone` with renumbered bone ids, two free nodes, and `kinds` as
/// constraints (ids 100, 102, …).
fn scene_with(kinds: impl FnOnce(&dyn Fn(usize) -> BoneKey, Target, Target) -> Vec<(BoneKey, K)>) -> IrScene {
    let mut s = import(&fixtures().join("chain_3bone.glb")).scene;
    for b in &mut s.skeletons[0].bones {
        b.id += 3;
    }
    let (g, u) = (s.next_node_id() + 2, s.next_node_id() + 5);
    s.nodes.push(node(g, "goal", [0.25, 1.5, -0.125]));
    s.nodes.push(node(u, "up", [0.0, 3.0, 0.0]));
    let sk = &s.skeletons[0];
    let key = |i: usize| BoneKey { skeleton: sk.id, bone: sk.bones[i].id };
    let list = kinds(&key, Target::Node { node: g }, Target::Node { node: u });
    s.rig.constraints = list
        .into_iter()
        .enumerate()
        .map(|(i, (owner, kind))| IrConstraint {
            id: 100 + 2 * i as u32,
            name: format!("{}_{i}", kind.type_name()),
            owner,
            enabled: i != 1,
            influence: match i {
                0 => 0.25,
                2 => 0.3,
                _ => 1.0,
            },
            kind,
            properties: if i == 1 { [("test:note".to_string(), json!({ "skeleton": 99, "bone": 99 }))].into() } else { Default::default() },
        })
        .collect();
    s
}

/// Every kind the FBX writer maps, plus joint limits on the last bone.
fn fbx_rig_scene() -> IrScene {
    let mut s = scene_with(|b, goal, up| {
        let offset = Trs { t: [0.1, 0.5, 0.0], r: [0.0, 0.0, 0.38268343236508984, 0.9238795325112867], s: [1.0, 2.0, 1.0] };
        let r = |min, max| Some(Range { min, max });
        vec![
            (b(2), K::Aim { target: goal, aim_axis: [1.0, 0.0, 0.0], up_axis: [0.0, 1.0, 0.0], up_target: None }),
            (b(1), K::Aim { target: Target::bone(b(0)), aim_axis: [0.0, 0.0, -1.0], up_axis: [0.0, 1.0, 0.0], up_target: Some(up) }),
            (b(2), K::CopyTransform { source: goal, location: true, rotation: false, scale: false }),
            (b(1), K::CopyTransform { source: Target::bone(b(0)), location: false, rotation: true, scale: false }),
            (b(2), K::CopyTransform { source: up, location: false, rotation: false, scale: true }),
            (b(0), K::CopyTransform { source: goal, location: true, rotation: true, scale: false }),
            (b(2), K::ChildOf { spaces: vec![goal], offsets: vec![offset], active: 0 }),
            (b(1), K::ChildOf { spaces: vec![up], offsets: vec![Trs::IDENTITY], active: 0 }),
            (b(1), K::TwoBoneIk { target: goal, pole: Some(up) }),
            (b(0), K::LimitRotation { axes: [r(-0.5, 0.5), None, r(0.0, 1.25)] }),
        ]
    });
    s.skeletons[0].bones[2].limits = Some(JointLimits { lower: -0.3, upper: 0.7 });
    s
}

/// Constraints with bone / node references replaced by names, so scenes
/// with other ids compare equal.
fn named(s: &IrScene) -> Vec<Value> {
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

fn limits(s: &IrScene) -> Vec<(String, Option<JointLimits>)> {
    s.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| (b.name.clone(), b.limits))).collect()
}

fn ufbx_scene(p: &Path) -> ufbx::SceneRoot {
    ufbx::load_memory(&std::fs::read(p).unwrap(), ufbx::LoadOpts::default()).unwrap()
}

#[test]
fn mapped_constraints_and_limits_round_trip_through_fbx() {
    let tmp = Tmp::new("cons");
    let a = fbx_rig_scene();
    let o = tmp.path("a.fbx");
    let r = export_fbx(&a, &o);
    let (text, c) = (r.to_text(), codes(&r));
    for gone in ["EXPORT_CONSTRAINTS_DROPPED", "EXPORT_BONE_LIMITS_DROPPED", "FBX_CONSTRAINT_DROPPED"] {
        assert!(!c.contains(&gone), "{gone}: {text}");
    }
    assert!(c.contains(&"FBX_CONSTRAINTS_WRITTEN") && c.contains(&"FBX_BONE_LIMITS_APPROXIMATED"), "{text}");
    let w = r.entries.iter().find(|e| e.code == "FBX_CONSTRAINTS_WRITTEN").unwrap();
    assert!(w.message.starts_with("9 constraint(s)") && w.message.contains("and 1 limit_rotation"), "{}", w.message);

    // What ufbx (and so any ufbx-based tool) reads from the file.
    let root = ufbx_scene(&o);
    let sc: &ufbx::Scene = &root;
    use ufbx::ConstraintType as T;
    let types: Vec<T> = sc.constraints.iter().map(|c| c.type_).collect();
    assert_eq!(types, [T::Aim, T::Aim, T::Position, T::Rotation, T::Scale, T::Parent, T::Parent, T::Parent, T::SingleChainIk]);
    let names = |n: Option<&ufbx::Node>| n.map(|n| n.element.name.to_string());
    let bone = |i: usize| a.skeletons[0].bones[i].name.clone();
    let aim = &sc.constraints[0];
    assert_eq!(
        (names(aim.node.as_deref()), aim.targets.iter().map(|t| t.node.element.name.to_string()).collect::<Vec<_>>()),
        (Some(bone(2)), vec!["goal".to_string()])
    );
    assert_eq!(([aim.aim_vector.x, aim.aim_vector.y, aim.aim_vector.z], aim.aim_up_type), ([1.0, 0.0, 0.0], ufbx::ConstraintAimUpType::Scene));
    assert!((aim.weight - 0.25).abs() < 1e-12 && aim.active);
    let aim2 = &sc.constraints[1];
    assert_eq!((aim2.aim_up_type, names(aim2.aim_up_node.as_deref())), (ufbx::ConstraintAimUpType::ToNode, Some("up".to_string())));
    assert!(!aim2.active);
    let pc = &sc.constraints[6];
    assert_eq!(pc.targets.len(), 1);
    let t = &pc.targets[0].transform;
    assert!(
        (t.translation.x - 0.1).abs() < 1e-12 && (t.scale.y - 2.0).abs() < 1e-12 && (t.rotation.z - 0.38268343236508984).abs() < 1e-9,
        "offset {:?}",
        [t.rotation.z, t.rotation.w]
    );
    let ik = &sc.constraints[8];
    assert_eq!(
        (names(ik.node.as_deref()), names(ik.ik_end_node.as_deref()), names(ik.ik_effector.as_deref())),
        (Some(bone(0)), Some(bone(2)), Some("goal".to_string()))
    );
    assert_eq!(ik.targets.iter().map(|t| t.node.element.name.to_string()).collect::<Vec<_>>(), ["up"]);
    let lim = sc.nodes.iter().find(|n| n.element.name.to_string() == bone(2)).unwrap();
    let flag = |k: &str| ufbx::find_prop(&lim.element.props, k).map(|p| p.value_int);
    assert_eq!([flag("RotationMinX"), flag("RotationMaxZ"), flag("RotationActive")], [Some(1), Some(1), Some(1)]);

    let b = import(&o);
    let (text, c) = (b.report.to_text(), codes(&b.report));
    assert!(c.contains(&"FBX_CONSTRAINTS_IMPORTED"), "{text}");
    for gone in ["FBX_CONSTRAINTS_DROPPED", "FBX_CONSTRAINT_UNSUPPORTED", "FBX_CONSTRAINT_APPROXIMATED", "FBX_ROTATION_LIMITS_IMPORTED"] {
        assert!(!c.contains(&gone), "{gone}: {text}");
    }
    assert!(!c.iter().any(|c| c.starts_with("RIG_JSON")), "{text}");
    assert_eq!(named(&a), named(&b.scene), "constraints");
    assert_eq!(limits(&a), limits(&b.scene), "joint limits");
    let ids: Vec<u32> = b.scene.rig.constraints.iter().map(|c| c.id).collect();
    assert_eq!(ids, (0..10).map(|i| 100 + 2 * i).collect::<Vec<_>>(), "ids kept");

    // Twice: stable, and the second file is the same as the first.
    let o2 = tmp.path("b.fbx");
    let r2 = export_fbx(&b.scene, &o2);
    assert!(!codes(&r2).contains(&"FBX_CONSTRAINT_DROPPED"), "{}", r2.to_text());
    let again = import(&o2).scene;
    assert_eq!(named(&a), named(&again));
    assert_eq!(limits(&a), limits(&again));
    assert_eq!(std::fs::read(&o).unwrap(), std::fs::read(&o2).unwrap(), "re-export is byte-identical");
}

#[test]
fn unmapped_constraints_and_rig_data_are_reported() {
    let tmp = Tmp::new("consdrop");
    let mut a = scene_with(|b, goal, up| {
        let r = |min, max| Some(Range { min, max });
        let point = Target::Point { position: [0.0, 1.0, 0.0] };
        vec![
            (b(2), K::Fabrik { target: goal, chain_len: 3, iterations: 8, tolerance: 1e-3 }),
            (b(2), K::Ccd { target: goal, chain_len: 2, iterations: 16, tolerance: 1e-4 }),
            (b(1), K::Distance { target: up, range: Range { min: 0.1, max: 2.0 } }),
            (b(1), K::Path { points: vec![[0.0; 3], [1.0, 0.0, 0.0]], closed: false, offset: 0.5, follow: false }),
            (b(1), K::Hinge { axis: [0.0, 0.0, 1.0], limits: r(-1.0, 0.5), spring: None, damping: None }),
            (b(2), K::Ball { swing_limit: Some(0.5), twist: None, spring: None, damping: None }),
            (b(2), K::Slider { axis: [0.0, 1.0, 0.0], limits: None, spring: None, damping: None }),
            (b(0), K::Fixed),
            (b(0), K::Driver { source: DriverSource::Attribute { name: "w".into() }, channel: Channel::RotateX, ratio: 1.0, offset: 0.0, clamp: None }),
            (b(2), K::ChildOf { spaces: vec![goal, up], offsets: vec![Trs::IDENTITY, Trs::IDENTITY], active: 1 }),
            (b(2), K::Aim { target: point, aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None }),
            (b(2), K::TwoBoneIk { target: goal, pole: None }),
            (b(0), K::TwoBoneIk { target: goal, pole: None }),
            (b(2), K::LimitRotation { axes: [r(-0.1, 0.1), None, None] }),
            (b(2), K::Aim { target: up, aim_axis: [0.0, 1.0, 0.0], up_axis: [0.0, 0.0, 1.0], up_target: None }),
        ]
    });
    a.skeletons[0].bones[2].limits = Some(JointLimits { lower: -0.3, upper: 0.7 });
    a.rig.opaque_constraints = vec![json!({ "type": "maya:spline_ik" })];
    a.rig.attributes = vec![IrAttribute { name: "w".into(), value: 0.5, default: 0.0, range: None }];
    let o = tmp.path("a.fbx");
    let r = export_fbx(&a, &o);
    let text = r.to_text();
    let dropped = r.entries.iter().find(|e| e.code == "FBX_CONSTRAINT_DROPPED").unwrap_or_else(|| panic!("{text}"));
    assert!(dropped.message.starts_with("13 constraint(s) not written"), "{}", dropped.message);
    for why in [
        "fabrik on a bone without a child bone",
        "ccd",
        "distance",
        "path",
        "hinge",
        "ball",
        "slider",
        "fixed",
        "driver",
        "world-point",
        "without a child",
        "root bone",
        "already has rotation limits",
    ] {
        assert!(dropped.message.contains(why), "{why}: {}", dropped.message);
    }
    let c = codes(&r);
    for code in ["EXPORT_OPAQUE_CONSTRAINTS_DROPPED", "EXPORT_ATTRIBUTES_DROPPED", "FBX_CONSTRAINTS_WRITTEN"] {
        assert!(c.contains(&code), "{code}: {text}");
    }
    // The host does not repeat what the v3 exporter reported.
    assert!(!c.contains(&"EXPORT_CONSTRAINTS_DROPPED"), "{text}");
    assert_eq!(c.iter().filter(|x| **x == "EXPORT_OPAQUE_CONSTRAINTS_DROPPED").count(), 1, "{text}");
    // validate (the export plan) says the same.
    let b = import(&o).scene;
    // The two-space child_of (ADR-0056 amendment) and the last aim are written.
    assert_eq!(b.rig.constraints.len(), 2, "{:?}", b.rig.constraints.iter().map(|c| &c.name).collect::<Vec<_>>());
    assert!(matches!(&b.rig.constraints[0].kind, K::ChildOf { spaces, active: 1, .. } if spaces.len() == 2), "{:?}", b.rig.constraints[0].kind);
    assert_eq!(b.rig.constraints[1].name, "aim_14");
}

/// A Maya-style file: constraints Bonewrite did not write (no markers),
/// with offsets, partial axes, several targets and rotation limits.
const FOREIGN: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension:  {
	FBXHeaderVersion: 1003
	FBXVersion: 7400
}
GlobalSettings:  {
	Version: 1000
	Properties70:  {
		P: "UpAxis", "int", "Integer", "",1
		P: "UpAxisSign", "int", "Integer", "",1
		P: "FrontAxis", "int", "Integer", "",2
		P: "FrontAxisSign", "int", "Integer", "",1
		P: "CoordAxis", "int", "Integer", "",0
		P: "CoordAxisSign", "int", "Integer", "",1
		P: "UnitScaleFactor", "double", "Number", "",100
	}
}
Objects:  {
	NodeAttribute: 10, "NodeAttribute::", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	NodeAttribute: 11, "NodeAttribute::", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	NodeAttribute: 12, "NodeAttribute::", "LimbNode" {
		TypeFlags: "Skeleton"
	}
	Model: 1, "Model::hip", "LimbNode" {
		Version: 232
	}
	Model: 2, "Model::knee", "LimbNode" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,1,0
			P: "Lcl Rotation", "Lcl Rotation", "", "A",10,0,0
			P: "RotationMinX", "bool", "", "",1
			P: "RotationMaxX", "bool", "", "",1
			P: "RotationMin", "Vector3D", "Vector", "",-20,0,0
			P: "RotationMax", "Vector3D", "Vector", "",100,0,0
		}
	}
	Model: 3, "Model::ankle", "LimbNode" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,1,0
		}
	}
	Model: 4, "Model::ctrl", "Null" {
		Version: 232
		Properties70:  {
			P: "Lcl Translation", "Lcl Translation", "", "A",0,0,2
		}
	}
	Model: 5, "Model::ctrl2", "Null" {
		Version: 232
	}
	Constraint: 20, "Constraint::follow", "Constraint" {
		Type: "Parent-Child"
		MultiLayer: 0
		Properties70:  {
			P: "Weight", "Number", "", "A",50
			P: "ctrl.Offset T", "Vector3D", "Vector", "",0,0.5,0
		}
	}
	Constraint: 21, "Constraint::point", "Constraint" {
		Type: "Position From Positions"
		MultiLayer: 0
		Properties70:  {
			P: "AffectY", "bool", "", "",0
			P: "ctrl.Weight", "Number", "", "A",25
			P: "ctrl2.Weight", "Number", "", "A",75
		}
	}
	Constraint: 22, "Constraint::leg_ik", "Constraint" {
		Type: "Single Chain IK"
		MultiLayer: 0
	}
	Constraint: 23, "Constraint::odd", "Constraint" {
		Type: "Expression"
		MultiLayer: 0
	}
}
Connections:  {
	C: "OO",10,1
	C: "OO",11,2
	C: "OO",12,3
	C: "OO",1,0
	C: "OO",2,1
	C: "OO",3,2
	C: "OO",4,0
	C: "OO",5,0
	C: "OP",1,20, "Constrained object (Child)"
	C: "OP",4,20, "Source (Parent)"
	C: "OP",2,21, "Constrained Object"
	C: "OP",4,21, "Source"
	C: "OP",5,21, "Source"
	C: "OP",1,22, "First Joint"
	C: "OP",3,22, "End Joint"
	C: "OP",4,22, "Effector"
	C: "OP",5,22, "Pole Vector Object"
	C: "OP",3,23, "Constrained Object"
}
"#;

#[test]
fn foreign_constraints_and_limits_are_imported_with_precise_reports() {
    let tmp = Tmp::new("consforeign");
    let out = import(&tmp.write("maya.fbx", FOREIGN));
    let (s, text, c) = (&out.scene, out.report.to_text(), codes(&out.report));
    assert!(!c.contains(&"FBX_CONSTRAINTS_DROPPED"), "{text}");
    for code in ["FBX_CONSTRAINTS_IMPORTED", "FBX_CONSTRAINT_APPROXIMATED", "FBX_CONSTRAINT_UNSUPPORTED", "FBX_ROTATION_LIMITS_IMPORTED"] {
        assert!(c.contains(&code), "{code}: {text}");
    }
    let un = out.report.entries.iter().find(|e| e.code == "FBX_CONSTRAINT_UNSUPPORTED").unwrap();
    assert!(un.message.starts_with("1 ") && un.message.contains("'Expression'"), "{}", un.message);
    let ap = &out.report.entries.iter().find(|e| e.code == "FBX_CONSTRAINT_APPROXIMATED").unwrap().message;
    assert!(ap.contains("strongest") && ap.contains("only some axes"), "{ap}");

    let by = |n: &str| s.rig.constraints.iter().find(|c| c.name == n).unwrap_or_else(|| panic!("{n}: {:?}", s.rig.constraints));
    let sk = &s.skeletons[0];
    let bone = |n: &str| BoneKey { skeleton: sk.id, bone: sk.bones.iter().find(|b| b.name == n).unwrap().id };
    let node_id = |n: &str| s.nodes.iter().find(|x| x.name == n).unwrap().id;
    // An offset makes Parent-Child a child_of; the weight is the influence.
    let f = by("follow");
    assert_eq!(f.owner, bone("hip"));
    assert!((f.influence - 0.5).abs() < 1e-12);
    match &f.kind {
        K::ChildOf { spaces, offsets, active } => {
            assert_eq!((spaces.as_slice(), *active), (&[Target::Node { node: node_id("ctrl") }][..], 0));
            assert!((offsets[0].t[1] - 0.5).abs() < 1e-9, "{offsets:?}");
        }
        k => panic!("{k:?}"),
    }
    // Two weighted sources: the strongest one, weight × constraint weight.
    let p = by("point");
    assert_eq!(p.kind, K::CopyTransform { source: Target::Node { node: node_id("ctrl2") }, location: true, rotation: false, scale: false });
    assert!((p.influence - 0.75).abs() < 1e-12);
    let ik = by("leg_ik");
    assert_eq!(
        (ik.owner, &ik.kind),
        (bone("knee"), &K::TwoBoneIk { target: Target::Node { node: node_id("ctrl") }, pole: Some(Target::Node { node: node_id("ctrl2") }) })
    );
    // Rotation limits of another tool: a limit_rotation relative to the rest rotation (10° about X).
    let l = by("knee_rotation_limits");
    match &l.kind {
        K::LimitRotation { axes } => {
            let x = axes[0].unwrap();
            assert!((x.min - (-30f64).to_radians()).abs() < 1e-9 && (x.max - 90f64.to_radians()).abs() < 1e-9, "{x:?}");
            assert!(axes[1].is_none() && axes[2].is_none());
        }
        k => panic!("{k:?}"),
    }
    assert!(sk.bones.iter().all(|b| b.limits.is_none()));
    assert_eq!(s.rig.constraints.iter().map(|c| c.id).collect::<Vec<_>>(), [0, 1, 2, 3], "sequential ids without markers");
}

static INFO_V2: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V2, plugin_id: c"bonewrite.fbx".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };
extern "C" fn info_v2() -> *const RigPluginInfo {
    &INFO_V2
}

#[test]
fn v2_host_reports_instead_of_writing_or_reading_rig_data() {
    let manifest: &'static str = Box::leak(MANIFEST.replace("api_version = \"3\"", "api_version = \"2\"").into_boxed_str());
    let mut r2 = Registry::default();
    r2.register_builtin(PluginEntry { info: info_v2, manifest_toml: manifest, ..ENTRY }).unwrap();
    r2.register_builtin(fmt_gltf::ENTRY).unwrap();
    let tmp = Tmp::new("consv2");
    let a = fbx_rig_scene();

    // Export: the plugin sees no rig data; the host reports it.
    let o = tmp.path("v2.fbx");
    let r = r2.export(&a, &o, OpOptions::default()).unwrap().report;
    let c = codes(&r);
    assert!(c.contains(&"EXPORT_CONSTRAINTS_DROPPED") && c.contains(&"EXPORT_BONE_LIMITS_DROPPED"), "{}", r.to_text());
    assert!(!c.contains(&"FBX_CONSTRAINTS_WRITTEN"), "{}", r.to_text());
    assert_eq!(ufbx_scene(&o).constraints.len(), 0);

    // Import of a file with constraints: reported, not applied.
    let v3 = tmp.path("v3.fbx");
    export_fbx(&a, &v3);
    let out = r2.import(&v3, OpOptions::default()).unwrap();
    let d = out.report.entries.iter().find(|e| e.code == "FBX_CONSTRAINTS_DROPPED").unwrap_or_else(|| panic!("{}", out.report.to_text()));
    assert!(d.message.starts_with("9 constraint(s) and the rotation limits of 2 bone(s)"), "{}", d.message);
    assert!(out.scene.rig.constraints.is_empty() && limits(&out.scene).iter().all(|(_, l)| l.is_none()));
}
