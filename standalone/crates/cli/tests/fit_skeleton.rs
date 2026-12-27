//! `--fit-skeleton` and `--save-template` end to end through the real
//! binary (ADR-0073): a biped bound to the test humanoid is saved as
//! `.bwskel` and fitted to scaled copies, alone and in a batch; the fitted
//! rig is saved as a template that loads and regenerates; `--save-skeleton`
//! writes the same `.bwskel` as Studio, before or after a fit.

use bw_autorig::Limits;
use bw_autorig::testmesh::{TriMesh, humanoid, scene_of};
use bw_autorig::weights::{WeightSettings, propose_weights};
use bw_ir::IrScene;
use bw_math::Trs;
use bw_templates::{LandmarkPositions, ParamValues, Target, builtin, generate};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bonewrite")).args(args).output().expect("run bonewrite")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_fit_{tag}_{}", std::process::id()));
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

/// `rig.bwskel`: the built-in biped fitted and bound to the humanoid.
fn write_bwskel(path: &str) -> IrScene {
    let mut scene = scene_of(vec![humanoid(3)]);
    let biped = builtin().find("biped").unwrap().clone();
    let g = generate(&scene, &biped, &ParamValues::default(), &landmarks(), Target::NewSkeleton { name: "biped".into() }).unwrap();
    g.cmd.apply(&mut scene).unwrap();
    let w = propose_weights(&scene, &WeightSettings { mesh: Some(1), skeleton: Some(g.skeleton), ..WeightSettings::default() }, &Limits::default()).unwrap();
    w.cmd.apply(&mut scene).unwrap();
    std::fs::write(path, bw_project::save_skeleton(&scene, g.skeleton).unwrap().0).unwrap();
    scene
}

/// A project holding the humanoid scaled by `s` (uniform), unrigged.
fn write_model(path: &str, s: f64) {
    let m = Trs { t: [0.0; 3], r: bw_math::QUAT_IDENTITY, s: [s; 3] }.to_mat4();
    bw_project::save(&scene_of(vec![TriMesh::transformed(&humanoid(3), &m)]), Path::new(path)).unwrap();
}

fn report(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}\n{}", text(&o.stdout), text(&o.stderr)))
}

#[test]
fn fit_skeleton_scales_binds_and_saves_a_template() {
    let t = Tmp::new("one");
    let (rig, model, out, tpl) = (t.p("rig.bwskel"), t.p("model.bonewrite"), t.p("out.bonewrite"), t.p("my_rig.toml"));
    let src = write_bwskel(&rig);
    write_model(&model, 1.25);
    let o = bw(&[
        "--import",
        &model,
        "--fit-skeleton",
        &rig,
        "--fit-options",
        r#"{"bind": true, "meshes": ["mesh1"]}"#,
        "--save-template",
        &tpl,
        "--export",
        &out,
        "--report",
        "json",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let r = report(&o);
    let f = &r["fit_skeleton"];
    assert_eq!(f["ok"], true, "{f}");
    assert!((f["scale"][1].as_f64().unwrap() - 1.25).abs() < 1e-6, "{f}");
    assert_eq!(f["source_bounds_from"], "file");
    assert_eq!(f["bound"][0], "mesh1");
    let (scene, _) = bw_project::load(Path::new(&out)).unwrap();
    assert_eq!(scene.skeletons.len(), 1);
    assert_eq!(scene.skeletons[0].bones.len(), src.skeletons[0].bones.len());
    assert!(scene.meshes[0].skin.is_some(), "bound");
    let s = &r["save_template"];
    assert_eq!(s["ok"], true, "{s}");
    assert_eq!(s["id"], "my_rig");
    assert!(s["max_joint_error"].as_f64().unwrap() < 1e-5, "{s}");
    let tt = bw_templates::Template::parse(&std::fs::read_to_string(&tpl).unwrap(), "my_rig.toml").expect("valid template");
    assert!(!tt.landmarks.is_empty());
}

#[test]
fn fit_skeleton_runs_per_input_in_a_batch() {
    let t = Tmp::new("batch");
    let rig = t.p("rig.bwskel");
    write_bwskel(&rig);
    std::fs::create_dir_all(t.0.join("in")).unwrap();
    write_model(&t.p("in/small.bonewrite"), 0.5);
    write_model(&t.p("in/large.bonewrite"), 2.0);
    let o = bw(&["--import", &t.p("in"), "--target", "bonewrite", "--out-dir", &t.p("out"), "--fit-skeleton", &rig, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    for (name, s) in [("small", 0.5), ("large", 2.0)] {
        let (scene, _) = bw_project::load(&t.0.join(format!("out/{name}_none.bonewrite"))).unwrap();
        let sk = &scene.skeletons[0];
        let top = sk.world_rest_matrices().iter().map(|m| m[13]).fold(f64::MIN, f64::max);
        assert!(top > 1.3 * s && top < 1.8 * s, "{name}: highest joint {top}");
        assert!(scene.meshes[0].skin.is_none(), "not bound without the bind option");
    }
}

#[test]
fn fit_skeleton_failures_exit_10_and_bad_options_are_usage_errors() {
    let t = Tmp::new("bad");
    let (rig, model) = (t.p("rig.bwskel"), t.p("model.bonewrite"));
    write_bwskel(&rig);
    write_model(&model, 1.0);
    let o = bw(&["--import", &model, "--fit-skeleton", &rig, "--fit-options", r#"{"landmarks": {"nope": [0, 1, 0]}}"#, "--report", "json"]);
    assert_eq!(o.status.code(), Some(10), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("nope"), "{}", text(&o.stderr));
    assert_eq!(report(&o)["fit_skeleton"]["ok"], false);
    let o = bw(&["--import", &model, "--fit-skeleton", &t.p("missing.bwskel")]);
    assert_eq!(o.status.code(), Some(10));
    for opts in [r#"{"scale": "huge"}"#, r#"{"bogus": 1}"#, "not json"] {
        let o = bw(&["--import", &model, "--fit-skeleton", &rig, "--fit-options", opts]);
        assert_eq!(o.status.code(), Some(2), "{opts}: {}", text(&o.stderr));
    }
    let o = bw(&["--import", &model, "--fit-options", "{}"]);
    assert_eq!(o.status.code(), Some(2));
    let o = bw(&["--import", &t.p("*.bonewrite"), "--target", "glb", "--out-dir", &t.p("o"), "--save-template", "x"]);
    assert_eq!(o.status.code(), Some(2), "save-template is refused in a batch");
}

/// Rest-pose world joint heads of the first skeleton, by bone name.
fn heads(scene: &IrScene) -> Vec<(String, [f64; 3])> {
    let sk = &scene.skeletons[0];
    sk.world_rest_matrices().iter().zip(&sk.bones).map(|(m, b)| (b.name.clone(), [m[12], m[13], m[14]])).collect()
}

#[test]
fn save_skeleton_writes_a_bwskel_that_fits_like_studios() {
    let t = Tmp::new("save");
    let (rigged, saved, model) = (t.p("rigged.bonewrite"), t.p("sub/saved.bwskel"), t.p("model.bonewrite"));
    let src = write_bwskel(&t.p("unused.bwskel"));
    bw_project::save(&src, Path::new(&rigged)).unwrap();
    // A rigged model in, its skeleton out: same bytes as Studio's Save skeleton.
    let o = bw(&["--import", &rigged, "--save-skeleton", &saved, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let r = report(&o)["save_skeleton"].clone();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["bones"].as_u64().unwrap() as usize, src.skeletons[0].bones.len());
    assert_eq!(r["source_bounds"], true, "bound to the humanoid, so the mesh box is stored: {r}");
    assert_eq!(r["facing"]["from"], "bones", "{r}");
    assert!((r["facing"]["forward"][2].as_f64().unwrap() - 1.0).abs() < 1e-6, "the biped's toes point +Z: {r}");
    let (imported, _) = bw_project::load(Path::new(&rigged)).unwrap();
    let studio = bw_autorig::fit_skeleton::save_skeleton_bytes(&imported, imported.skeletons[0].id).unwrap().0;
    assert_eq!(std::fs::read(&saved).unwrap(), studio, "the CLI and Studio write the same file");
    // ... and that file fits a scaled copy like any saved skeleton.
    write_model(&model, 1.25);
    let o = bw(&["--import", &model, "--fit-skeleton", &saved, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    let f = report(&o)["fit_skeleton"].clone();
    assert_eq!(f["source_bounds_from"], "file", "{f}");
    assert!((f["scale"][1].as_f64().unwrap() - 1.25).abs() < 1e-6, "{f}");
}

#[test]
fn save_skeleton_after_a_fit_saves_the_fitted_skeleton() {
    let t = Tmp::new("savefit");
    let (rig, model, out, saved) = (t.p("rig.bwskel"), t.p("model.bonewrite"), t.p("out.bonewrite"), t.p("fitted.bwskel"));
    write_bwskel(&rig);
    write_model(&model, 2.0);
    let o = bw(&["--import", &model, "--fit-skeleton", &rig, "--save-skeleton", &saved, "--export", &out, "--report", "json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert_eq!(report(&o)["save_skeleton"]["ok"], true);
    let (fitted, _) = bw_project::load(Path::new(&out)).unwrap();
    let mut empty = scene_of(Vec::new());
    let (load, _) = bw_project::load_skeleton(&empty, &std::fs::read(&saved).unwrap()).unwrap();
    load.apply(&mut empty).unwrap();
    let (a, b) = (heads(&fitted), heads(&empty));
    assert_eq!(a.len(), b.len());
    for ((na, pa), (nb, pb)) in a.iter().zip(&b) {
        assert_eq!(na, nb);
        let d = (0..3).map(|k| (pa[k] - pb[k]).abs()).fold(0.0, f64::max);
        assert!(d < 1e-9, "{na}: saved {pb:?}, fitted {pa:?}");
    }
}

#[test]
fn save_skeleton_failures() {
    let t = Tmp::new("savebad");
    let model = t.p("model.bonewrite");
    write_model(&model, 1.0);
    let o = bw(&["--import", &model, "--save-skeleton", &t.p("x.bwskel"), "--report", "json"]);
    assert_eq!(o.status.code(), Some(10), "no skeleton to save: {}", text(&o.stderr));
    assert_eq!(report(&o)["save_skeleton"]["ok"], false);
    assert!(!t.0.join("x.bwskel").exists());
    let o = bw(&["--import", &model, "--save-skeleton", &t.p("x.glb")]);
    assert_eq!(o.status.code(), Some(2), "not a .bwskel");
    let o = bw(&["--save-skeleton", &t.p("x.bwskel")]);
    assert_eq!(o.status.code(), Some(2), "needs an --import");
    let o = bw(&["--import", &t.p("*.bonewrite"), "--target", "glb", "--out-dir", &t.p("o"), "--save-skeleton", &t.p("x.bwskel")]);
    assert_eq!(o.status.code(), Some(2), "refused in a batch");
    let o = bw(&["--import", &model, "--fit-skeleton", &t.p("missing.bwskel"), "--save-skeleton", &t.p("y.bwskel"), "--report", "json"]);
    assert_eq!(o.status.code(), Some(10));
    assert_eq!(report(&o)["save_skeleton"]["error"], "skipped because --fit-skeleton failed");
}
