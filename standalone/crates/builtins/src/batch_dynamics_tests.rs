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
