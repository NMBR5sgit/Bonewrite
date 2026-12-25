//! `--profile` end to end (ADR-0057): the biped template with extra
//! non-deform bones, a second weighted root and six-influence vertices,
//! exported for Unity, Unreal, Godot and the web, then imported back.

use bw_ir::{Influence, IrBone, IrMesh, IrNode, IrScene, IrSkinBinding};
use bw_math::{Trs, mat4_inverse};
use bw_plugin_host::Trust;
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin, generate};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bw(args: &[&str], data: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).env("BONEWRITE_DATA_DIR", data).output().expect("run bonewrite")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_profile_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn p(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn import(path: &Path) -> IrScene {
    let none: [PathBuf; 0] = [];
    let (reg, failed) = bw_builtins::registry(Trust::default(), &none);
    assert!(failed.is_empty(), "{failed:?}");
    reg.import(path, Default::default()).unwrap_or_else(|e| panic!("import {}: {e}", path.display())).scene
}

/// Names of the template's non-deform bones and of the added helpers.
struct Fixture {
    scene: IrScene,
    non_deform: Vec<String>,
    /// (bone name, humanoid name) of the source skeleton.
    humanoid: Vec<(String, String)>,
}

/// The biped template, two extra non-deform bones (a control at the root
/// and a helper under the head), a weighted second root `prop`, and a mesh
/// with one vertex per deform bone plus two six-influence vertices.
fn fixture() -> Fixture {
    let lib = builtin();
    let t = lib.find("biped").expect("biped template");
    let g = generate(&IrScene::default(), t, &ParamValues::new(), &LandmarkPositions::new(), Target::NewSkeleton { name: "Rig".into() }).expect("generate");
    let mut s = IrScene::default();
    g.cmd.clone().apply(&mut s).expect("apply");
    let sk = s.skeletons.iter_mut().find(|k| k.id == g.skeleton).unwrap();
    let head = sk.bones.iter().position(|b| b.standard_map.get("humanoid").is_some_and(|h| h == "head")).expect("a head bone") as i32;
    let next = sk.next_bone_id();
    let mut ctrl = IrBone::new(next, -1, "ctrl_extra", Trs { t: [0.0, 0.0, 0.5], ..Trs::IDENTITY }, 0.2);
    ctrl.deform = false;
    let mut helper = IrBone::new(next + 1, head, "head_helper", Trs { t: [0.0, 0.1, 0.0], ..Trs::IDENTITY }, 0.05);
    helper.deform = false;
    let prop = IrBone::new(next + 2, -1, "prop", Trs { t: [0.4, 1.0, 0.0], ..Trs::IDENTITY }, 0.1);
    sk.bones.extend([ctrl, helper, prop]);
    sk.recount_roots();
    let non_deform: Vec<String> = sk.bones.iter().filter(|b| !b.deform).map(|b| b.name.clone()).collect();
    let humanoid = sk.bones.iter().filter_map(|b| Some((b.name.clone(), b.standard_map.get("humanoid")?.clone()))).collect();
    let world = sk.world_bind_matrices();
    let ibm: Vec<_> = world.iter().map(|m| mat4_inverse(m).unwrap()).collect();
    let deform: Vec<u32> = sk.bones.iter().enumerate().filter(|(_, b)| b.deform).map(|(i, _)| i as u32).collect();
    let mut positions = Vec::new();
    let mut infl = Vec::new();
    for &i in &deform {
        let m = world[i as usize];
        positions.push([(m[12] + 0.01) as f32, m[13] as f32, (m[14] + 0.02) as f32]);
        infl.push(vec![Influence { bone_index: i, weight: 1.0 }]);
    }
    for k in 0..2 {
        positions.push([0.05 * k as f32, 1.0, 0.1]);
        let w = [0.3, 0.2, 0.15, 0.15, 0.1, 0.1];
        infl.push(deform[k..k + 6].iter().zip(w).map(|(&b, w)| Influence { bone_index: b, weight: w }).collect());
    }
    while positions.len() % 3 != 0 {
        positions.push([0.0, 0.0, 0.3]);
        infl.push(vec![Influence { bone_index: deform[0], weight: 1.0 }]);
    }
    let indices = (0..positions.len() as u32).collect();
    let skin = IrSkinBinding { skeleton: g.skeleton, influences_per_vertex: infl, inverse_bind_matrices: ibm };
    let mid = s.meshes.iter().map(|m| m.id + 1).max().unwrap_or(0);
    s.meshes.push(IrMesh { id: mid, name: "body".into(), positions, indices, skin: Some(skin), ..IrMesh::default() });
    let nid = s.nodes.iter().map(|n| n.id + 1).max().unwrap_or(0);
    if !s.nodes.iter().any(|n| n.skeleton == Some(g.skeleton)) {
        s.nodes.push(IrNode { id: nid + 1, name: "Rig".into(), parent: None, local: Trs::IDENTITY, mesh: None, skeleton: Some(g.skeleton), tags: vec![], visible: true });
    }
    s.nodes.push(IrNode { id: nid, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(mid), skeleton: None, tags: vec![], visible: true });
    let issues: Vec<_> = bw_ir::validate(&s).into_iter().filter(|i| i.level == bw_ir::IssueLevel::Error).collect();
    assert!(issues.is_empty(), "{issues:?}");
    Fixture { scene: s, non_deform, humanoid }
}

fn bone_names(s: &IrScene) -> BTreeSet<String> {
    s.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| b.name.clone())).collect()
}

fn max_influences(s: &IrScene) -> usize {
    s.meshes.iter().filter_map(|m| m.skin.as_ref()).flat_map(|k| k.influences_per_vertex.iter().map(|v| v.iter().filter(|i| i.weight > 0.0).count())).max().unwrap_or(0)
}

/// World rest position of bone `name` (skeleton node included).
fn world_pos(s: &IrScene, name: &str) -> [f64; 3] {
    let nodes = bw_rig_engine::node_world_matrices(s);
    for (k, sk) in s.skeletons.iter().enumerate() {
        if let Some(i) = sk.bones.iter().position(|b| b.name == name) {
            let node = bw_rig_engine::skeleton_node_world(s, k, &nodes);
            let m = bw_math::mat4_mul(&node, &sk.world_rest_matrices()[i]);
            return [m[12], m[13], m[14]];
        }
    }
    panic!("no bone {name} in {:?}", bone_names(s));
}

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 1e-3)
}

fn codes(v: &Value) -> Vec<String> {
    v["profile"]["report"]["entries"].as_array().map(|a| a.iter().filter_map(|e| e["code"].as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Export the fixture with `profile` to `file`; returns the export record
/// and the re-imported scene.
fn run(t: &Tmp, f: &Fixture, profile: &str, file: &str) -> (Value, IrScene) {
    let src = t.p("char.bonewrite");
    bw_project::save(&f.scene, Path::new(&src)).unwrap();
    let out = t.p(file);
    let o = bw(&["--import", &src, "--profile", profile, "--export", &out, "--report", "json"], &t.0);
    assert_eq!(o.status.code(), Some(0), "stdout:\n{}\nstderr:\n{}", text(&o.stdout), text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let e = v["exports"][0].clone();
    assert_eq!(e["ok"], true, "{e}");
    assert_eq!(e["profile"]["name"], profile);
    (e, import(Path::new(&out)))
}

fn assert_filtered(f: &Fixture, back: &IrScene, e: &Value) {
    let names = bone_names(back);
    assert!(f.non_deform.iter().all(|n| !names.contains(n)), "non-deform bones left: {names:?}");
    let removed: BTreeSet<&str> = e["profile"]["changes"]["removed_bones"].as_array().unwrap().iter().filter_map(|b| b["bone"].as_str()).collect();
    assert!(removed.contains("ctrl_extra") && removed.contains("head_helper"), "{removed:?}");
    assert_eq!(removed.len(), f.non_deform.len());
    assert!(codes(e).iter().any(|c| c == "PROFILE_BONE_REMOVED"));
}

#[test]
fn unity_fbx_keeps_deform_bones_and_four_influences() {
    let t = Tmp::new("unity");
    let f = fixture();
    assert!(f.non_deform.len() > 2, "the template brings its own IK controls: {:?}", f.non_deform);
    let (e, back) = run(&t, &f, "unity", "unity.fbx");
    assert_eq!(e["plugin"], "bonewrite.fbx");
    assert_filtered(&f, &back, &e);
    assert_eq!(max_influences(&back), 4);
    assert_eq!(e["profile"]["changes"]["trimmed_vertices"], 2);
    let c = codes(&e);
    assert!(c.iter().any(|c| c == "PROFILE_INFLUENCES_TRIMMED") && c.iter().any(|c| c == "PROFILE_IMPORT_SETTINGS"), "{c:?}");
    assert!(!c.iter().any(|c| c == "PROFILE_UNITY_HUMANOID_MISSING"), "the biped maps all 15 required bones: {c:?}");
    let (hips, _) = f.humanoid.iter().find(|h| h.1 == "hips").unwrap();
    assert!(near(world_pos(&back, hips), world_pos(&f.scene, hips)), "1.0 scale: {:?} vs {:?}", world_pos(&back, hips), world_pos(&f.scene, hips));
}

#[test]
fn unreal_fbx_has_a_single_root() {
    let t = Tmp::new("unreal");
    let f = fixture();
    let (e, back) = run(&t, &f, "unreal", "unreal.fbx");
    assert_filtered(&f, &back, &e);
    assert_eq!(back.skeletons.len(), 1);
    let sk = &back.skeletons[0];
    let roots: Vec<&str> = sk.bones.iter().filter(|b| b.parent_index < 0).map(|b| b.name.as_str()).collect();
    assert_eq!(roots, ["root"], "a single added root");
    assert!(codes(&e).iter().any(|c| c == "PROFILE_ROOT_ADDED"));
    assert_eq!(max_influences(&back), 6, "eight are allowed");
    assert!(near(world_pos(&back, "prop"), world_pos(&f.scene, "prop")));
}

#[test]
fn godot_glb_uses_skeleton_profile_names() {
    let t = Tmp::new("godot");
    let f = fixture();
    let (e, back) = run(&t, &f, "godot", "godot.glb");
    assert_eq!(e["plugin"], "bonewrite.gltf");
    assert_filtered(&f, &back, &e);
    let names = bone_names(&back);
    for (_, h) in &f.humanoid {
        let g = bw_core::export_profile::godot_humanoid_name(h).unwrap_or_else(|| panic!("{h} is a SkeletonProfileHumanoid bone"));
        assert!(names.contains(g), "{g} missing: {names:?}");
    }
    assert!(!codes(&e).iter().any(|c| c == "PROFILE_GODOT_HUMANOID_MISSING"), "{:?}", codes(&e));
    assert_eq!(max_influences(&back), 6, "JOINTS_1 carries influences 5 to 8");
    assert!(near(world_pos(&back, "Hips"), world_pos(&f.scene, &f.humanoid.iter().find(|h| h.1 == "hips").unwrap().0)));
}

#[test]
fn web_glb_has_one_joint_set() {
    let t = Tmp::new("web");
    let f = fixture();
    let (e, back) = run(&t, &f, "web", "web.glb");
    assert_filtered(&f, &back, &e);
    assert_eq!(max_influences(&back), 4);
    let names = bone_names(&back);
    assert!(f.humanoid.iter().all(|(n, _)| names.contains(n)), "no renaming for the web");
}

#[test]
fn generic_and_per_export_profiles() {
    let t = Tmp::new("generic");
    let f = fixture();
    let src = t.p("char.bonewrite");
    bw_project::save(&f.scene, Path::new(&src)).unwrap();
    let (a, b) = (t.p("plain.glb"), t.p("web.glb"));
    let o = bw(&["--import", &src, "--profile", "generic", "--export", &a, "--export", &b, "--export-profile", "web", "--report", "json"], &t.0);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["exports"][0]["profile"]["name"], "generic");
    assert_eq!(v["exports"][1]["profile"]["name"], "web");
    let plain = import(Path::new(&a));
    assert!(f.non_deform.iter().all(|n| bone_names(&plain).contains(n)), "generic keeps every bone");
    assert_eq!(max_influences(&plain), 6);
    assert_eq!(max_influences(&import(Path::new(&b))), 4);
}

#[test]
fn presets_errors_and_listing() {
    let t = Tmp::new("presets");
    let dir = t.0.join("export-profiles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("mine.json"), r#"{"name":"mine","engine":"unity","extension":"fbx","max_influences":2}"#).unwrap();
    std::fs::write(dir.join("bad.json"), r#"{"name":"bad","max_influences":99}"#).unwrap();
    let o = bw(&["--list-profiles", "--report", "json"], &t.0);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let names: Vec<&str> = v["profiles"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(names, ["generic", "unity", "unreal", "godot", "web", "mine"]);
    assert!(text(&o.stderr).contains("max_influences"), "{}", text(&o.stderr));
    let o = bw(&["--list-profiles"], &t.0);
    assert!(text(&o.stdout).contains("unreal  [built-in]") && text(&o.stdout).contains("single root bone"), "{}", text(&o.stdout));

    let f = fixture();
    let src = t.p("char.bonewrite");
    bw_project::save(&f.scene, Path::new(&src)).unwrap();
    let out = t.p("mine.fbx");
    let o = bw(&["--import", &src, "--profile", "mine", "--export", &out, "--report", "json"], &t.0);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(max_influences(&import(Path::new(&out))), 2);

    let o = bw(&["--import", &src, "--profile", "nope", "--export", &out], &t.0);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("PROFILE_NOT_FOUND") && text(&o.stderr).contains("mine"), "{}", text(&o.stderr));
    let o = bw(&["--import", &src, "--profile", &dir.join("bad.json").to_string_lossy(), "--export", &out], &t.0);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("PROFILE_INVALID"), "{}", text(&o.stderr));
}

#[test]
fn profile_errors_block_the_export_unless_forced() {
    let t = Tmp::new("require");
    let dir = t.0.join("export-profiles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("strict.json"), r#"{"name":"strict","engine":"unreal","single_root":"require"}"#).unwrap();
    let f = fixture();
    let src = t.p("char.bonewrite");
    bw_project::save(&f.scene, Path::new(&src)).unwrap();
    let out = t.p("strict.fbx");
    let o = bw(&["--import", &src, "--profile", "strict", "--export", &out, "--report", "json"], &t.0);
    assert_eq!(o.status.code(), Some(4), "{}", text(&o.stderr));
    assert!(!Path::new(&out).exists(), "nothing is written");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(codes(&v["exports"][0]).iter().any(|c| c == "PROFILE_MULTIPLE_ROOTS"));
    let o = bw(&["--import", &src, "--profile", "strict", "--export", &out, "--force"], &t.0);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(Path::new(&out).exists());
}
