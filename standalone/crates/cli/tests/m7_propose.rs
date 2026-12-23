//! M7: `bonewrite --propose/--apply` runs the automation analysers headless,
//! prints the proposals and applies chosen ones before exporting.

use bw_autorig::corpus::{CorpusSettings, item};
use bw_cli::{EXIT_AUTOMATION, EXIT_OK, EXIT_USAGE, run};
use serde_json::Value;
use std::path::PathBuf;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bw_cli_m7_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(p.join("store")).unwrap();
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

fn bw(tmp: &Tmp, args: &[&str]) -> (i32, String, String) {
    let mut all: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    all.extend(["--plugins-root".to_string(), tmp.p("store")]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(all, &mut out, &mut err);
    (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

fn vehicle(tmp: &Tmp) -> String {
    let path = tmp.p("vehicle.bonewrite");
    bw_project::save(&item("vehicle", &CorpusSettings::default()).unwrap().scene, std::path::Path::new(&path)).unwrap();
    path
}

#[test]
fn propose_prints_ranked_proposals_and_reasons() {
    let tmp = Tmp::new("text");
    let input = vehicle(&tmp);
    let (code, out, err) = bw(&tmp, &["--import", &input, "--propose", "all"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("5 island(s)"), "{out}");
    assert!(out.contains("proposal rigid.parts  high"), "{out}");
    assert!(out.contains("not proposed: weights: "), "{out}");
    let (code, out, _) = bw(&tmp, &["--import", &input, "--propose", "symmetry", "--report", "json"]);
    assert_eq!(code, EXIT_OK);
    let v: Value = serde_json::from_str(&out).unwrap();
    let props = v["automation"]["runs"][0]["proposals"].as_array().unwrap();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0]["id"], "symmetry.plane");
    assert!(props[0].get("cmd").is_none(), "the edit script is not printed");
    assert!(props[0]["metrics"].as_array().is_some_and(|m| !m.is_empty()));
}

#[test]
fn apply_chains_rig_then_weights_and_exports_the_result() {
    let tmp = Tmp::new("apply");
    let input = vehicle(&tmp);
    let output = tmp.p("rigged.bonewrite");
    let (code, out, err) = bw(&tmp, &["--import", &input, "--apply", "rigid.parts", "--apply", "weights.auto", "--export", &output, "--report", "json"]);
    assert_eq!(code, EXIT_OK, "{err}\n{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["automation"]["applied"].as_array().unwrap().len(), 2);
    assert_eq!(v["automation"]["runs"].as_array().unwrap().len(), 2, "analysed again after the rig");
    let (scene, _) = bw_project::load(std::path::Path::new(&output)).unwrap();
    assert_eq!(scene.skeletons.len(), 1);
    let skin = scene.meshes[0].skin.as_ref().expect("weights applied");
    assert_eq!(skin.influences_per_vertex.len(), scene.meshes[0].positions.len());
    assert!(bw_ir::validate(&scene).iter().all(|i| i.level != bw_ir::IssueLevel::Error));
}

#[test]
fn automation_failures_have_their_own_exit_code() {
    let tmp = Tmp::new("fail");
    let input = vehicle(&tmp);
    let (code, _, err) = bw(&tmp, &["--import", &input, "--apply", "weights.auto"]);
    assert_eq!(code, EXIT_AUTOMATION);
    assert!(err.contains("no proposal 'weights.auto'") && err.contains("rigid.parts"), "{err}");
    let (code, _, err) = bw(&tmp, &["--import", &input, "--propose", "bones"]);
    assert_eq!(code, EXIT_USAGE);
    assert!(err.contains("unknown analyser 'bones'"), "{err}");
    let (code, _, err) = bw(&tmp, &["--propose", "all"]);
    assert_eq!(code, EXIT_USAGE, "{err}");
    // A scene without meshes: nothing to analyse.
    let empty = tmp.p("empty.bonewrite");
    bw_project::save(&bw_ir::IrScene::default(), std::path::Path::new(&empty)).unwrap();
    let (code, _, err) = bw(&tmp, &["--import", &empty, "--propose", "all"]);
    assert_eq!(code, EXIT_AUTOMATION);
    assert!(err.contains("automation"), "{err}");
}
