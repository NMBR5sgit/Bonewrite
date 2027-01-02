//! Secondary motion through the shared export path (ADR-0078): every file
//! but the project gets the springs baked into keys.

use super::*;
use bw_ir::{AnimPath, AnimTarget, BoneKey, ConstraintKind, IrAnimChannel, IrAnimationClip, IrConstraint, Interpolation};
use bw_plugin_host::Trust;

fn reg() -> Registry {
    let (reg, failed) = crate::registry(Trust::default(), &[] as &[PathBuf]);
    assert!(failed.is_empty(), "{failed:?}");
    reg
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_dyn_{tag}_{}", std::process::id()));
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

/// The 3-bone chain fixture, a spring on its last bone and a clip that
/// moves the root 0.5 m sideways in 0.4 s, then holds.
fn spring_scene(reg: &Registry) -> (IrScene, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/chain_3bone.glb");
    let mut s = reg.import(&path, OpOptions::default()).unwrap().scene;
    let sk = &s.skeletons[0];
    let (sid, root, last) = (sk.id, sk.bones[0].clone(), sk.bones.last().unwrap().clone());
    let r = root.rest_local.t.map(|v| v as f32);
    let values = [r, [r[0] + 0.5, r[1], r[2]], [r[0] + 0.5, r[1], r[2]]].into_iter().flatten().collect();
    let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: sid, bone_id: root.id }, path: AnimPath::Translation, interpolation: Interpolation::Linear, times: vec![0.0, 0.4, 2.0], values };
    s.animations = vec![IrAnimationClip { name: "lunge".into(), channels: vec![ch] }];
    let kind = ConstraintKind::Spring { stiffness: 60.0, damping: 0.2, mass: 1.0, gravity: [0.0; 3], rotation_limit: None, translation_limit: None };
    let id = s.rig.next_constraint_id();
    s.rig.constraints.push(IrConstraint { id, name: "tip_spring".into(), owner: BoneKey { skeleton: sid, bone: last.id }, enabled: true, influence: 1.0, kind, properties: Default::default() });
    (s, last.name)
}

fn bone_rotation(s: &IrScene, name: &str, t: f32) -> [f64; 4] {
    let b = s.skeletons[0].bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("bone {name}"));
    bw_rig_engine::sample_clip(s, &s.animations[0], t).pose.skeletons[0].locals[b].r
}

fn angle(a: [f64; 4], b: [f64; 4]) -> f64 {
    2.0 * a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>().abs().min(1.0).acos()
}

#[test]
fn exports_bake_springs_and_the_project_keeps_them() {
    let reg = reg();
    let (scene, tip) = spring_scene(&reg);
    let mut expected = scene.clone();
    bw_dynamics::bake_springs(&mut expected, xp::DYNAMICS_BAKE_FPS).unwrap();
    let rest = expected.skeletons[0].bones.iter().find(|b| b.name == tip).unwrap().rest_local.r;
    assert!(angle(bone_rotation(&expected, &tip, 0.5), rest) > 0.05, "the spring swings the tip");
    let tmp = Tmp::new("export");
    for ext in ["glb", "fbx"] {
        let out = tmp.0.join(format!("lunge.{ext}"));
        let ex = export_one(&reg, &scene, ExportRequest { path: &out, exporter: None, options_json: None, profile: None, force: false });
        assert!(ex.ok, "{ext}: {:?} {:?}", ex.error, ex.report.map(|r| r.to_text()));
        let report = ex.report.unwrap();
        assert!(report.entries.iter().any(|e| e.code == "PROFILE_SPRINGS_BAKED"), "{ext}: {}", report.to_text());
        let back = reg.import(&out, OpOptions::default()).unwrap().scene;
        assert!(back.rig.constraints.iter().all(|c| !c.kind.is_dynamic()), "{ext}: no spring settings in the file");
        for t in [0.2f32, 0.5, 0.9, 1.5] {
            let (got, want) = (bone_rotation(&back, &tip, t), bone_rotation(&expected, &tip, t));
            assert!(angle(got, want) < 2e-3, "{ext} t {t}: {got:?} vs {want:?}");
        }
    }
    assert!(scene.rig.constraints.iter().any(|c| c.kind.is_dynamic()), "the document is never changed");
    let project = tmp.0.join("lunge.bonewrite");
    let ex = export_one(&reg, &scene, ExportRequest { path: &project, exporter: None, options_json: None, profile: None, force: false });
    assert!(ex.ok, "{:?}", ex.error);
    let (loaded, _) = bw_project::load(&project).unwrap();
    assert_eq!(loaded.rig.constraints, scene.rig.constraints, "the project keeps the springs as settings");
}

#[test]
fn profiles_bake_springs_or_drop_them_when_told() {
    let reg = reg();
    let (scene, _) = spring_scene(&reg);
    let p = xp::prepare(&scene, &xp::builtin("unity").unwrap(), None);
    assert!(p.report.entries.iter().any(|e| e.code == "PROFILE_SPRINGS_BAKED"), "{}", p.report.to_text());
    assert_eq!(p.changes.baked_dynamics, vec!["lunge".to_string()]);
    assert!(p.scene.rig.constraints.iter().all(|c| !c.kind.is_dynamic()));
    let mut off = xp::builtin("generic").unwrap();
    off.bake_dynamics = false;
    let p = xp::prepare(&scene, &off, None);
    assert!(p.report.entries.iter().any(|e| e.code == "PROFILE_DYNAMICS_DROPPED"));
    assert_eq!(p.scene.animations, scene.animations, "nothing baked");
    let mut no_clip = scene.clone();
    no_clip.animations.clear();
    let p = xp::prepare(&no_clip, &xp::builtin("generic").unwrap(), None);
    assert!(p.report.entries.iter().any(|e| e.code == "PROFILE_DYNAMICS_NO_CLIP"));
    assert!(p.scene.rig.constraints.is_empty());
    // A profile file without the field bakes; `false` round-trips.
    let json = serde_json::to_value(&off).unwrap();
    assert_eq!(json["bake_dynamics"], false);
    assert!(serde_json::to_value(xp::builtin("generic").unwrap()).unwrap().get("bake_dynamics").is_none());
}


/// The chain fixture with a corrective shape driven by bone 1 bending
/// 1 rad about X, and a clip that bends it there in 1 s.
fn driver_scene(reg: &Registry) -> IrScene {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures/chain_3bone.glb");
    let mut s = reg.import(&path, OpOptions::default()).unwrap().scene;
    let sk = &s.skeletons[0];
    let (sid, b1) = (sk.id, sk.bones[1].clone());
    let mi = s.meshes.iter().position(|m| m.skin.is_some()).expect("a skinned mesh");
    let n = s.meshes[mi].positions.len();
    s.meshes[mi].blend_shapes.push(bw_ir::IrBlendShape { name: "elbow_fix".into(), position_deltas: vec![[0.0, 0.0, 0.05]; n], normal_deltas: None, default_weight: 0.0 });
    let mesh = s.meshes[mi].id;
    let bent = bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 1.0);
    let r0 = b1.rest_local.r;
    let r1 = bw_math::quat_mul(r0, bent);
    let values = [r0, r1].into_iter().flatten().map(|v| v as f32).collect();
    let ch = IrAnimChannel { target: AnimTarget::Bone { skeleton: sid, bone_id: b1.id }, path: AnimPath::Rotation, interpolation: Interpolation::Linear, times: vec![0.0, 1.0], values };
    s.animations = vec![IrAnimationClip { name: "bend".into(), channels: vec![ch] }];
    s.rig.pose_drivers.push(bw_ir::IrPoseDriver {
        id: 0,
        name: "elbow".into(),
        bone: BoneKey { skeleton: sid, bone: b1.id },
        enabled: true,
        mode: bw_ir::PoseDriverMode::Rotation,
        radius: None,
        poses: vec![bw_ir::DriverPose { rotation: bent, morphs: vec![bw_ir::MorphBinding { mesh, shape: "elbow_fix".into(), weight: 1.0 }], bones: Vec::new() }],
    });
    s
}

fn shape_weight(s: &IrScene, t: f32) -> f32 {
    let mi = s.meshes.iter().position(|m| m.blend_shapes.iter().any(|b| b.name == "elbow_fix")).expect("the corrective shape");
    let si = s.meshes[mi].blend_shapes.iter().position(|b| b.name == "elbow_fix").unwrap();
    bw_rig_engine::sample_clip(s, &s.animations[0], t).morph_weights[mi].as_ref().expect("a weight channel")[si]
}

#[test]
fn exports_bake_pose_drivers_into_morph_weights_and_the_project_keeps_them() {
    let reg = reg();
    let scene = driver_scene(&reg);
    let mut expected = scene.clone();
    bw_dynamics::bake_pose_drivers(&mut expected, xp::DYNAMICS_BAKE_FPS).unwrap();
    assert!(shape_weight(&expected, 0.0).abs() < 1e-4 && (shape_weight(&expected, 1.0) - 1.0).abs() < 1e-3);
    let tmp = Tmp::new("drivers");
    for ext in ["glb", "fbx"] {
        let out = tmp.0.join(format!("bend.{ext}"));
        let ex = export_one(&reg, &scene, ExportRequest { path: &out, exporter: None, options_json: None, profile: None, force: false });
        assert!(ex.ok, "{ext}: {:?}", ex.error);
        let report = ex.report.unwrap();
        assert!(report.entries.iter().any(|e| e.code == "PROFILE_POSE_DRIVERS_BAKED"), "{ext}: {}", report.to_text());
        let back = reg.import(&out, OpOptions::default()).unwrap().scene;
        assert!(back.rig.pose_drivers.is_empty());
        for t in [0.0f32, 0.3, 0.6, 1.0] {
            let (got, want) = (shape_weight(&back, t), shape_weight(&expected, t));
            assert!((got - want).abs() < 2e-3, "{ext} t {t}: {got} vs {want}");
        }
    }
    let project = tmp.0.join("bend.bonewrite");
    let ex = export_one(&reg, &scene, ExportRequest { path: &project, exporter: None, options_json: None, profile: None, force: false });
    assert!(ex.ok, "{:?}", ex.error);
    let (loaded, _) = bw_project::load(&project).unwrap();
    assert_eq!(loaded.rig.pose_drivers, scene.rig.pose_drivers);
    // A profile that does not bake drops them and says so.
    let mut off = xp::builtin("generic").unwrap();
    off.bake_dynamics = false;
    let p = xp::prepare(&scene, &off, None);
    assert!(p.scene.rig.pose_drivers.is_empty());
    assert!(p.report.entries.iter().any(|e| e.code == "PROFILE_DYNAMICS_DROPPED" && e.message.contains("pose driver")), "{}", p.report.to_text());
}
/// ADR-0090: the elbow driver also widens bone 2 (3x on local X). Exports
/// carry it as scale keys; the project keeps the driver with its binding.
#[test]
fn exports_bake_bone_scaling_drivers_into_scale_keys_and_the_project_keeps_them() {
    let reg = reg();
    let mut scene = driver_scene(&reg);
    let sk = &scene.skeletons[0];
    let (sid, b2) = (sk.id, sk.bones[2].id);
    let rest_s = sk.bones[2].rest_local.s;
    scene.rig.pose_drivers[0].poses[0].bones.push(bw_ir::BoneScaleBinding { bone: BoneKey { skeleton: sid, bone: b2 }, scale: [3.0, 1.0, 1.0], weight: 1.0 });
    let scale_at = |s: &IrScene, t: f32| -> [f64; 3] {
        let mut p = bw_rig_engine::sample_clip(s, &s.animations[0], t).pose;
        bw_rig_engine::apply_constraints(s, &mut p);
        let i = s.skeletons[0].bones.iter().position(|b| b.name == scene.skeletons[0].bones[2].name).unwrap();
        p.skeletons[0].locals[i].s
    };
    // Live (Studio), before any bake.
    let live1 = scale_at(&scene, 1.0);
    assert!((live1[0] - 3.0 * rest_s[0]).abs() < 1e-2 && (live1[1] - rest_s[1]).abs() < 1e-6, "{live1:?}");
    assert!((scale_at(&scene, 0.0)[0] - rest_s[0]).abs() < 1e-4);
    let mut expected = scene.clone();
    let bakes = bw_dynamics::bake_pose_drivers(&mut expected, xp::DYNAMICS_BAKE_FPS).unwrap();
    assert_eq!(bakes[0].bones, 1);
    assert!(expected.animations[0].channels.iter().any(|c| c.path == AnimPath::Scale && c.target == AnimTarget::Bone { skeleton: sid, bone_id: b2 }));
    let tmp = Tmp::new("driver_scale");
    for ext in ["glb", "fbx"] {
        let out = tmp.0.join(format!("widen.{ext}"));
        let ex = export_one(&reg, &scene, ExportRequest { path: &out, exporter: None, options_json: None, profile: None, force: false });
        assert!(ex.ok, "{ext}: {:?}", ex.error);
        let report = ex.report.unwrap();
        assert!(report.entries.iter().any(|e| e.code == "PROFILE_POSE_DRIVERS_BAKED" && e.message.contains("scale keys on 1 bone")), "{ext}: {}", report.to_text());
        let back = reg.import(&out, OpOptions::default()).unwrap().scene;
        assert!(back.rig.pose_drivers.is_empty());
        for t in [0.0f32, 0.3, 0.6, 1.0] {
            let (got, want) = (scale_at(&back, t), scale_at(&expected, t));
            assert!(got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 2e-3), "{ext} t {t}: {got:?} vs {want:?}");
        }
    }
    let project = tmp.0.join("widen.bonewrite");
    let ex = export_one(&reg, &scene, ExportRequest { path: &project, exporter: None, options_json: None, profile: None, force: false });
    assert!(ex.ok, "{:?}", ex.error);
    let (loaded, _) = bw_project::load(&project).unwrap();
    assert_eq!(loaded.rig.pose_drivers, scene.rig.pose_drivers, "the binding survives save and load");
}
