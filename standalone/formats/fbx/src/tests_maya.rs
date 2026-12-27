//! Constraints of real Maya files (`assets/fixtures/fbxcon`, from the ufbx
//! repository's `data/`; see the README there): the 7500 ASCII "zoo" with
//! one constraint of each kind, and the "multi" file whose Position
//! constraint blends two weighted sources on a Null.
//!
//! Poses are checked per constraint, alone (`solo`): the engine applies
//! constraints in list order on one pose, and Maya's evaluation order is its
//! dependency graph, so only a single constraint has one expected pose.

use crate::tests::{Tmp, codes, export_fbx, fixtures, import};
use bw_ir::{BoneKey, ConstraintKind as K, IrConstraint, IrScene, Target};
use bw_math::Mat4;
use bw_rig_engine::{ScenePose, apply_constraints, node_world_matrices};
use serde_json::Value;

const ZOO: &str = "maya_constraint_zoo_7500_ascii.fbx";
const MULTI: &str = "maya_constraint_multi_7500_ascii.fbx";

fn load(f: &str) -> IrScene {
    import(&fixtures().join("fbxcon").join(f)).scene
}

fn by<'a>(s: &'a IrScene, name: &str) -> &'a IrConstraint {
    s.rig.constraints.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("{name}: {:?}", s.rig.constraints.iter().map(|c| &c.name).collect::<Vec<_>>()))
}

fn node_id(s: &IrScene, name: &str) -> u32 {
    s.nodes.iter().find(|n| n.name == name).unwrap().id
}

fn bone_key(s: &IrScene, name: &str) -> BoneKey {
    s.skeletons.iter().find_map(|k| k.bones.iter().find(|b| b.name == name).map(|b| BoneKey { skeleton: k.id, bone: b.id })).unwrap()
}

/// World matrix of the bone `key` in `pose`.
fn bone_world(s: &IrScene, pose: &ScenePose, key: BoneKey) -> Mat4 {
    let si = s.skeletons.iter().position(|k| k.id == key.skeleton).unwrap();
    let sk = &s.skeletons[si];
    pose.skeletons[si].world(sk)[sk.index_of(key.bone).unwrap()]
}

fn node_world(s: &IrScene, name: &str) -> Mat4 {
    node_world_matrices(s)[s.nodes.iter().position(|n| n.id == node_id(s, name)).unwrap()]
}

/// `s` with only the constraint `name`, solved on the rest pose.
fn solo(s: &IrScene, name: &str) -> (IrScene, ScenePose) {
    let mut one = s.clone();
    one.rig.constraints.retain(|c| c.name == name);
    assert_eq!(one.rig.constraints.len(), 1, "{name}");
    let mut pose = ScenePose::rest(&one);
    let st = apply_constraints(&one, &mut pose);
    assert!(st.problems.is_empty() && st.applied == 1, "{name}: {st:?}");
    (one, pose)
}

fn col(m: &Mat4, c: usize) -> [f64; 3] {
    [m[c * 4], m[c * 4 + 1], m[c * 4 + 2]]
}
fn len(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}
fn unit(v: [f64; 3]) -> [f64; 3] {
    let l = len(v);
    v.map(|x| x / l)
}
fn near(a: [f64; 3], b: [f64; 3], tol: f64, what: &str) {
    assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= tol), "{what}: {a:?} vs {b:?} (tol {tol})");
}
fn max_diff(a: &Mat4, b: &Mat4) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
}
fn angle(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (a, b) = (unit(a), unit(b));
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0).acos()
}

fn props(c: &IrConstraint) -> Value {
    serde_json::to_value(&c.properties).unwrap()
}

#[test]
fn zoo_constraints_import_with_kinds_flags_offsets_and_reports() {
    let out = import(&fixtures().join("fbxcon").join(ZOO));
    let (s, text, c) = (&out.scene, out.report.to_text(), codes(&out.report));
    assert_eq!(s.rig.constraints.len(), 7, "{text}");
    assert!(c.contains(&"FBX_CONSTRAINTS_IMPORTED") && !c.contains(&"FBX_CONSTRAINT_UNSUPPORTED"), "{text}");
    let ap = &out.report.entries.iter().find(|e| e.code == "FBX_CONSTRAINT_APPROXIMATED").unwrap().message;
    // Every approximation names its constraint.
    for n in ["IKHandle", "joint10_aimConstraint1", "joint2_aimConstraint1", "joint1_parentConstraint1"] {
        assert!(ap.contains(n), "{n}: {ap}");
    }

    let copy = |n: &str, src: Target, l, r, sc| {
        let k = &by(s, n).kind;
        assert_eq!(*k, K::CopyTransform { source: src, location: l, rotation: r, scale: sc }, "{n}");
    };
    copy("joint5_pointConstraint1", Target::Node { node: node_id(s, "Position") }, true, false, false);
    copy("joint4_scaleConstraint1", Target::Node { node: node_id(s, "Scale") }, false, false, true);
    let j1 = bone_key(s, "joint1");
    copy("joint3_orientConstraint1", Target::Bone { skeleton: j1.skeleton, bone: j1.bone }, false, true, false);
    for n in ["joint5_pointConstraint1", "joint3_orientConstraint1", "joint4_scaleConstraint1"] {
        let c = by(s, n);
        assert!(c.enabled && (c.influence - 1.0).abs() < 1e-12 && props(c) == Value::Object(Default::default()), "{n}: {:?}", c.properties);
    }
    assert_eq!(by(s, "joint5_pointConstraint1").owner, bone_key(s, "joint5"));

    // Parent-Child with `Parent.Offset R` = 0,0,90: the offset is a 90° turn about Z.
    match &by(s, "joint1_parentConstraint1").kind {
        K::ChildOf { spaces, offsets, active } => {
            assert_eq!((spaces.as_slice(), *active), (&[Target::Node { node: node_id(s, "Parent") }][..], 0));
            let (q, t) = (offsets[0].r, offsets[0].t);
            let h = std::f64::consts::FRAC_1_SQRT_2;
            assert!(q[0].abs() < 1e-9 && q[1].abs() < 1e-9 && (q[2] - h).abs() < 1e-9 && (q[3] - h).abs() < 1e-9, "{q:?}");
            near(t, [0.0; 3], 1e-12, "offset t");
        }
        k => panic!("{k:?}"),
    }
    // Aim at `Aim`, world up towards `Up` (WorldUpType 1); RotationOffset 0,0,3° is kept, not solved.
    let a = by(s, "joint2_aimConstraint1");
    assert_eq!(
        a.kind,
        K::Aim {
            target: Target::Node { node: node_id(s, "Aim") },
            aim_axis: [1.0, 0.0, 0.0],
            up_axis: [0.0, 1.0, 0.0],
            up_target: Some(Target::Node { node: node_id(s, "Up") })
        }
    );
    let r = props(a)["fbx:constraint"]["offset"]["r"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(r[0] == 0.0 && r[1] == 0.0 && (r[2] - 3f64.to_radians()).abs() < 1e-12, "{r:?}");
    // AffectY 0: the per-axis flags are kept for export.
    let a = by(s, "joint10_aimConstraint1");
    assert!(matches!(&a.kind, K::Aim { up_target: None, .. }), "{:?}", a.kind);
    assert_eq!(props(a)["fbx:constraint"]["affect"]["rotation"], serde_json::json!([true, false, true]));
    // IK chain of three bones: a FABRIK over the same bones, still reported.
    match &by(s, "IKHandle").kind {
        K::Fabrik { target, chain_len, .. } => assert_eq!((*target, *chain_len), (Target::Node { node: node_id(s, "IKHandle") }, 3)),
        k => panic!("{k:?}"),
    }
}

#[test]
fn zoo_constraints_solve_to_the_hand_computed_pose() {
    let s = load(ZOO);
    // Point: the owner's world position is the source's (offset 0), 1e-9 m.
    let (o, p) = solo(&s, "joint5_pointConstraint1");
    let w = bone_world(&o, &p, bone_key(&o, "joint5"));
    near(
        [w[12], w[13], w[14]],
        [0.003941925469429782 * 0.0 + node_world(&o, "Position")[12], node_world(&o, "Position")[13], node_world(&o, "Position")[14]],
        1e-9,
        "point",
    );

    // Orient: the owner's world rotation is the source bone's (both unit-scale), 1e-9.
    let (o, p) = solo(&s, "joint3_orientConstraint1");
    let (w, src) = (bone_world(&o, &p, bone_key(&o, "joint3")), bone_world(&o, &p, bone_key(&o, "joint1")));
    for c in 0..3 {
        near(unit(col(&w, c)), unit(col(&src, c)), 1e-9, "orient axis");
    }

    // Scale: the owner's world scale is the source's, (2, 2, 2).
    let (o, p) = solo(&s, "joint4_scaleConstraint1");
    let w = bone_world(&o, &p, bone_key(&o, "joint4"));
    let sc = [len(col(&w, 0)), len(col(&w, 1)), len(col(&w, 2))];
    near(sc, [2.0; 3], 1e-9, "scale");

    // Parent-Child: world = Parent world · 90° about Z, so X → Y and Y → -X.
    let (o, p) = solo(&s, "joint1_parentConstraint1");
    let w = bone_world(&o, &p, bone_key(&o, "joint1"));
    let pw = node_world(&o, "Parent");
    near([w[12], w[13], w[14]], [pw[12], pw[13], pw[14]], 1e-9, "parent t");
    near(unit(col(&w, 0)), unit(col(&pw, 1)), 1e-9, "parent x");
    near(unit(col(&w, 1)), unit([-pw[0], -pw[1], -pw[2]]), 1e-9, "parent y");
    // joint1 is the file's own baked pose too: the constraint is already satisfied there.
    let rest = bone_world(&o, &ScenePose::rest(&o), bone_key(&o, "joint1"));
    assert!(max_diff(&rest, &w) < 1e-9, "baked pose {}", max_diff(&rest, &w));

    // Aim: the aim axis (X) looks at the target from the bone's head, 1e-9 rad.
    let (o, p) = solo(&s, "joint2_aimConstraint1");
    let w = bone_world(&o, &p, bone_key(&o, "joint2"));
    let to_target = {
        let t = node_world(&o, "Aim");
        [t[12] - w[12], t[13] - w[13], t[14] - w[14]]
    };
    assert!(angle(col(&w, 0), to_target) < 1e-9, "aim {}", angle(col(&w, 0), to_target));
    // Maya's baked pose differs from the IR aim by the RotationOffset (3°): the engine has no offset.
    let baked = bone_world(&o, &ScenePose::rest(&o), bone_key(&o, "joint2"));
    let off = angle(col(&baked, 0), to_target).to_degrees();
    assert!((off - 3.0).abs() < 0.05, "baked aim is {off}° off the target");
}

#[test]
fn zoo_round_trip_through_fbx_is_identical_and_keeps_the_fbx_details() {
    let tmp = Tmp::new("maya_rt");
    let a = load(ZOO);
    let o1 = tmp.path("a.fbx");
    let r1 = export_fbx(&a, &o1);
    let text = r1.to_text();
    assert!(codes(&r1).contains(&"FBX_CONSTRAINTS_WRITTEN"), "{text}");
    assert!(!codes(&r1).contains(&"FBX_CONSTRAINT_DROPPED"), "{text}");
    // `BW_KEEP_FBX=<dir>` keeps the written file, for a check in another importer (Blender -b).
    if let Some(dir) = std::env::var_os("BW_KEEP_FBX") {
        std::fs::copy(&o1, std::path::Path::new(&dir).join("zoo_written.fbx")).unwrap();
    }
    let b = import(&o1).scene;
    let o2 = tmp.path("b.fbx");
    export_fbx(&b, &o2);
    let c = import(&o2).scene;
    let view = |s: &IrScene| s.rig.constraints.iter().map(|c| serde_json::to_value(c).unwrap()).collect::<Vec<_>>();
    // FBX → Bonewrite → FBX → Bonewrite: the same constraints, ids, order, properties.
    assert_eq!(view(&a).len(), 7);
    assert_eq!(view(&b), view(&c));
    // The written file holds what the source file had: names, kinds, flags, offsets.
    for (x, y) in view(&a).iter().zip(view(&b)) {
        assert_eq!(x["name"], y["name"]);
        assert_eq!(x["kind"]["type"], y["kind"]["type"], "{}", x["name"]);
        assert_eq!(x["properties"], y["properties"], "{}", x["name"]);
    }
    // Written twice, the bytes agree.
    let o3 = tmp.path("c.fbx");
    export_fbx(&a, &o3);
    assert_eq!(std::fs::read(&o1).unwrap(), std::fs::read(&o3).unwrap());
}

#[test]
fn exported_file_holds_axes_offsets_lock_and_blend_weights() {
    let tmp = Tmp::new("maya_fx");
    let mut a = load(ZOO);
    let parent = Target::Node { node: node_id(&a, "Parent") };
    let up = Target::Node { node: node_id(&a, "Up") };
    // A Parent-Child over two sources with FBX weights 30 / 70, locked.
    let c = a.rig.constraints.iter_mut().find(|c| c.name == "joint1_parentConstraint1").unwrap();
    c.kind = K::ChildOf { spaces: vec![parent, up], offsets: vec![bw_math::Trs::IDENTITY, bw_math::Trs::IDENTITY], active: 1 };
    c.properties.insert("fbx:constraint".into(), serde_json::json!({ "lock": true, "weights": [30.0, 70.0] }));
    let o = tmp.path("a.fbx");
    let r = export_fbx(&a, &o);
    assert!(!codes(&r).contains(&"FBX_CONSTRAINT_DROPPED"), "{}", r.to_text());
    let u = ufbx::load_memory(&std::fs::read(&o).unwrap(), ufbx::LoadOpts::default()).unwrap();
    assert_eq!(u.constraints.len(), 7);
    let find = |n: &str| u.constraints.iter().find(|c| c.element.name == n).unwrap_or_else(|| panic!("{n}"));
    let pc = find("joint1_parentConstraint1");
    assert_eq!(pc.type_, ufbx::ConstraintType::Parent);
    let w: Vec<(String, f64)> = pc.targets.iter().map(|t| (t.node.element.name.to_string(), t.weight)).collect();
    assert_eq!(w, [("Parent".to_string(), 0.3), ("Up".to_string(), 0.7)]);
    let lock = ufbx::find_prop(&pc.element.props, "Lock").unwrap();
    assert_eq!(lock.value_int, 1);
    // Per-axis flags and the aim offset of the Maya file survive.
    assert_eq!(find("joint10_aimConstraint1").constrain_rotation, [true, false, true]);
    let off = ufbx::find_prop(&find("joint2_aimConstraint1").element.props, "RotationOffset").unwrap();
    assert!((off.value_vec4.z - 3.0).abs() < 1e-9, "{:?}", off.value_vec4);
    // And they re-import into the same IR.
    let b = import(&o).scene;
    for n in ["joint2_aimConstraint1", "joint10_aimConstraint1", "joint1_parentConstraint1"] {
        assert_eq!(by(&a, n).properties, by(&b, n).properties, "{n}");
        assert_eq!(by(&a, n).kind, by(&b, n).kind, "{n}");
    }
    // The IK chain of three bones is written back as a Single Chain IK.
    let ik = find("IKHandle");
    assert_eq!(ik.type_, ufbx::ConstraintType::SingleChainIk);
    assert_eq!(by(&b, "IKHandle").kind, by(&a, "IKHandle").kind);
}

#[test]
fn multi_source_weighted_constraint_on_a_node_is_reported_by_name() {
    let out = import(&fixtures().join("fbxcon").join(MULTI));
    let s = &out.scene;
    assert!(s.rig.constraints.is_empty());
    let c = codes(&out.report);
    assert!(c.contains(&"FBX_CONSTRAINT_UNSUPPORTED") && c.contains(&"FBX_CONSTRAINT_APPROXIMATED"), "{}", out.report.to_text());
    let ap = &out.report.entries.iter().find(|e| e.code == "FBX_CONSTRAINT_APPROXIMATED").unwrap().message;
    assert!(ap.contains("Node_pointConstraint1") && ap.contains("blending several weighted sources"), "{ap}");
    // The file's own baked answer for weights 100 and 200 on x = +2 and -2 (cm): (2·1 − 2·2)/3 = −0.667 cm.
    let (a, b, n) = (node_world(s, "TargetA"), node_world(s, "TargetB"), node_world(s, "Node"));
    let expect = (a[12] * 1.0 + b[12] * 2.0) / 3.0;
    assert!((expect - n[12]).abs() < 1e-9, "weighted average {expect} vs baked {}", n[12]);
    assert!((n[12] - (-2.0 / 3.0) * 0.01).abs() < 1e-9);
}
