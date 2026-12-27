//! Fit skeleton to model and Save as template in the Studio (ADR-0073):
//! the dialog from a file and from the scene, landmark placement by
//! clicking the model, one undo step, a bound skeleton fitted as a copy,
//! and a saved template showing up in Workflows > Templates.

use std::path::PathBuf;

use bw_autorig::Limits;
use bw_autorig::fit_skeleton::joint_positions;
use bw_autorig::testmesh::{TriMesh, humanoid, scene_of};
use bw_autorig::weights::{WeightSettings, propose_weights};
use bw_ir::{IrNode, IrScene};
use bw_math::{Trs, length, sub};
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin, generate};

use crate::document::Document;
use crate::studio::Studio;
use crate::tests::registry;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_ui_fit_{tag}_{}", std::process::id()));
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

fn landmarks() -> LandmarkPositions {
    [
        ("pelvis", [0.0, 0.95, 0.0]),
        ("chest", [0.0, 1.40, 0.0]),
        ("head_base", [0.0, 1.58, 0.0]),
        ("head_top", [0.0, 1.78, 0.0]),
        ("shoulder", [0.22, 1.42, 0.0]),
        ("elbow", [0.5, 1.42, 0.0]),
        ("wrist", [0.74, 1.42, 0.0]),
        ("hand_tip", [0.79, 1.42, 0.0]),
        ("hip", [0.1, 0.9, 0.0]),
        ("knee", [0.1, 0.5, 0.0]),
        ("ankle", [0.1, 0.08, 0.0]),
        ("ball", [0.1, 0.05, 0.14]),
        ("toe", [0.1, 0.05, 0.24]),
    ]
    .into_iter()
    .map(|(n, p)| (n.to_string(), p))
    .collect()
}

/// The humanoid with a biped bound to it.
fn rigged() -> IrScene {
    let mut scene = scene_of(vec![humanoid(3)]);
    let biped = builtin().find("biped").unwrap().clone();
    let g = generate(&scene, &biped, &ParamValues::default(), &landmarks(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    g.cmd.apply(&mut scene).unwrap();
    let w = propose_weights(&scene, &WeightSettings { mesh: Some(1), skeleton: Some(g.skeleton), ..WeightSettings::default() }, &Limits::default()).unwrap();
    w.cmd.apply(&mut scene).unwrap();
    scene
}

fn model(s: f64) -> IrScene {
    scene_of(vec![TriMesh::transformed(&humanoid(3), &Trs { t: [0.0; 3], r: bw_math::QUAT_IDENTITY, s: [s; 3] }.to_mat4())])
}

fn studio(s: IrScene) -> Studio {
    let mut st = Studio::new(registry());
    st.doc = Document::from_scene(s, None);
    st
}

fn bwskel(dir: &std::path::Path) -> PathBuf {
    let src = rigged();
    let p = dir.join("rig.bwskel");
    std::fs::write(&p, bw_project::save_skeleton(&src, src.skeletons[0].id).unwrap().0).unwrap();
    p
}

#[test]
fn fit_from_a_file_is_one_undo_step() {
    let t = Tmp::new("file");
    let file = bwskel(&t.0);
    let target = model(1.2);
    let mut s = studio(target.clone());
    assert!(s.open_fit_file(&file), "{}", s.status);
    let d = s.fit.as_ref().unwrap();
    assert_eq!(d.meshes, vec![(1, "mesh1".to_string(), true)], "the visible unskinned mesh is chosen");
    assert!(d.landmarks.len() >= 10 && d.landmarks.iter().all(|l| l.at.is_none()), "default landmarks, automatic");
    s.fit.as_mut().unwrap().bind = true;
    assert!(s.apply_fit(), "{}", s.status);
    assert!(s.fit.is_none(), "closed");
    assert!(s.status.starts_with("Fitted 'biped' to mesh1: scale (1.200, 1.200, 1.200) uniform"), "{}", s.status);
    assert!(s.doc.notes.iter().any(|n| n.starts_with("Bound with automatic weights")), "{:?}", s.doc.notes);
    assert_eq!(s.doc.history.undo_labels(), vec!["Fit skeleton to model"]);
    let fitted = s.doc.scene.clone();
    assert!(fitted.meshes[0].skin.is_some());
    assert_eq!(s.doc.undo(), Ok(true));
    assert_eq!(s.doc.scene, target);
    assert_eq!(s.doc.redo(), Ok(true));
    assert_eq!(s.doc.scene, fitted);
    // An unreadable file opens nothing.
    assert!(!s.open_fit_file(&t.0.join("missing.bwskel")));
    assert!(s.status.starts_with("Load skeleton failed"), "{}", s.status);
}

#[test]
fn clicking_the_model_places_a_fit_landmark() {
    let t = Tmp::new("click");
    let file = bwskel(&t.0);
    let mut s = studio(model(1.0));
    s.evaluate();
    s.camera = bw_render::OrbitCamera { target: glam::Vec3::new(0.0, 1.0, 0.0), distance: 4.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    // Upper body: the torso at the centre, empty space above the head.
    s.camera.frame(glam::Vec3::new(-0.3, 0.9, -0.2), glam::Vec3::new(0.3, 1.9, 0.2));
    let size = glam::Vec2::new(400.0, 400.0);
    assert!(s.open_fit_file(&file));
    // Not placing: the click is not consumed.
    assert!(!s.place_fit_landmark_at(size * 0.5, size));
    let joint = s.fit.as_ref().unwrap().landmarks[0].joint.clone();
    s.fit.as_mut().unwrap().placing = Some(joint.clone());
    // A miss keeps waiting.
    assert!(s.place_fit_landmark_at(glam::Vec2::new(1.0, 1.0), size));
    assert_eq!(s.fit.as_ref().unwrap().placing.as_deref(), Some(joint.as_str()));
    // A hit lands inside the torso.
    assert!(s.place_fit_landmark_at(size * 0.5, size), "{}", s.status);
    let d = s.fit.as_ref().unwrap();
    assert!(d.placing.is_none());
    let at = d.landmarks[0].at.expect("placed");
    assert!(at[0].abs() < 0.1 && (0.9..=1.6).contains(&at[1]) && at[2].abs() < 0.15, "inside the torso: {at:?}");
    assert!(s.apply_fit(), "{}", s.status);
    let id = s.doc.scene.skeletons[0].id;
    let j = joint_positions(&s.doc.scene, id).into_iter().find(|(n, _)| *n == joint).unwrap().1;
    assert!(length(sub(j, at)) < 1e-9, "{joint} at {j:?}, placed {at:?}");
    assert!(s.doc.notes.iter().any(|n| n.contains("landmark(s) placed")), "{:?}", s.doc.notes);
}

#[test]
fn a_bound_scene_skeleton_is_fitted_as_a_copy() {
    let mut scene = rigged();
    let mut big = TriMesh::transformed(&humanoid(3), &Trs { t: [3.0, 0.0, 0.0], r: bw_math::QUAT_IDENTITY, s: [1.5; 3] }.to_mat4()).to_mesh(2, "big");
    big.name = "big".into();
    scene.meshes.push(big);
    scene.nodes.push(IrNode { id: 2, name: "big".into(), parent: None, local: Trs::IDENTITY, mesh: Some(2), skeleton: None, tags: vec![], visible: true });
    let before = scene.clone();
    let mut s = studio(scene);
    assert!(s.open_fit_in_scene(0));
    assert_eq!(s.fit.as_ref().unwrap().meshes, vec![(2, "big".to_string(), true)], "its own skin is not a target");
    assert!(s.apply_fit(), "{}", s.status);
    assert_eq!(s.doc.scene.skeletons.len(), 2, "a copy");
    assert_eq!(s.doc.scene.skeletons[0], before.skeletons[0], "the bound one is untouched");
    assert!(s.doc.notes.iter().any(|n| n.contains("a copy was added")), "{:?}", s.doc.notes);
    assert_eq!(s.doc.undo(), Ok(true));
    assert_eq!(s.doc.scene, before);
    // No mesh chosen: Apply refuses and changes nothing.
    assert!(s.open_fit_in_scene(0));
    s.fit.as_mut().unwrap().meshes[0].2 = false;
    assert!(!s.apply_fit());
    assert!(s.status.contains("at least one target mesh"), "{}", s.status);
    assert_eq!(s.doc.scene, before);
}

#[test]
fn save_as_template_appears_in_workflows_templates() {
    let t = Tmp::new("tpl");
    let mut s = studio(rigged());
    s.enable_user_templates(&t.0.join("templates"));
    assert!(s.open_save_template(0));
    let d = s.save_template.as_mut().unwrap();
    assert_eq!(d.id, "biped");
    // A built-in id is refused.
    assert!(s.save_template_now().is_none());
    assert!(s.status.contains("built-in"), "{}", s.status);
    let d = s.save_template.as_mut().unwrap();
    d.id = "My Rig".into();
    d.name = "My rig".into();
    let path = s.save_template_now().expect("saved");
    assert_eq!(path, t.0.join("templates").join("my_rig.toml"));
    assert!(s.save_template.is_none());
    let tpl = s.workflow.library.find("my_rig").expect("listed in Workflows > Templates").clone();
    assert_eq!(tpl.name, "My rig");
    assert!(!tpl.landmarks.is_empty());
    assert!(s.doc.notes[0].contains("round-trip error"), "{:?}", s.doc.notes);
    // A second save with the same id needs Replace.
    assert!(s.open_save_template(0));
    s.save_template.as_mut().unwrap().id = "my_rig".into();
    assert!(s.save_template_now().is_none());
    assert!(s.status.contains("Replace"), "{}", s.status);
    s.save_template.as_mut().unwrap().overwrite = true;
    assert!(s.save_template_now().is_some(), "{}", s.status);
    // A fresh Studio with the same folder lists it too.
    let mut fresh = Studio::new(registry());
    fresh.enable_user_templates(&t.0.join("templates"));
    assert!(fresh.workflow.library.find("my_rig").is_some());
    assert!(fresh.workflow.library.errors.is_empty(), "{:?}", fresh.workflow.library.errors);
}
