//! "Run suggester" in the Assist panel (ADR-0066 slice 2): an installed,
//! approved suggester plugin runs on the selected mesh in
//! `bonewrite-worker`, and its answer is proposed exactly like a loaded
//! `bonewrite.suggestion/1` file. A crashing suggester is a report; the
//! Studio carries on. Uses the reference echo suggester with a recorded
//! suggestion (no model).

use crate::studio::{Studio, Tab};
use bw_autorig::learned::PROPOSAL_ID;
use bw_autorig::testmesh::{TriMesh, scene_of};
use bw_plugin_host::manifest::platform_dir;
use eframe::egui;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const ECHO: &str = "bonewrite.example.echo-suggester";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Build `bonewrite-worker` and the echo library next to this test binary
/// (`target/<profile>/`), where the registry looks for the worker.
fn echo_lib() -> &'static PathBuf {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        let profile = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().to_path_buf();
        // Two builds: `--bin` in one command would also limit the echo
        // package to binary targets, and its cdylib would not be built.
        for args in [&["-p", "bw_worker", "--bin", "bonewrite-worker"][..], &["-p", "bw_example_echo_suggester", "--lib"][..]] {
            let mut cmd = std::process::Command::new(env!("CARGO"));
            cmd.args(["build", "--quiet"]).args(args).arg("--target-dir").arg(profile.parent().unwrap()).current_dir(workspace());
            if profile.file_name().is_some_and(|p| p == "release") {
                cmd.arg("--release");
            }
            let out = cmd.output().expect("run cargo");
            assert!(out.status.success(), "cargo build {args:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
        }
        profile.join(format!("{}bw_example_echo_suggester{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX))
    })
}

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Studio whose registry has the echo suggester (through the worker) and
/// a vertical tube (mesh id 1) in the Assist tab.
fn studio(tag: &str) -> (Studio, Tmp) {
    let lib = echo_lib();
    let t = Tmp(std::env::temp_dir().join(format!("bw_ui_suggester_{tag}_{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&t.0);
    let pkg = t.0.join(ECHO);
    let bin = pkg.join("bin").join(platform_dir());
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(workspace().join("plugins/examples/echo-suggester/plugin.toml"), pkg.join("plugin.toml")).unwrap();
    std::fs::copy(lib, bin.join(lib.file_name().unwrap())).unwrap();
    let mut reg = crate::tests::registry();
    let mut trust = reg.trust().clone();
    trust.approve(ECHO, "read_files");
    reg.set_trust(trust);
    assert_eq!(reg.load_package(&pkg).unwrap().backend(), "worker", "suggesters run only in the worker");
    let mut s = Studio::new(reg);
    s.doc = crate::document::Document::from_scene(scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.2, 9, 12)]), None);
    s.open_tab(Tab::Assist);
    (s, t)
}

/// A recorded suggestion in ABI terms: mesh handle 0 (the tube, IR id 1).
fn recorded(dir: &Path, name: &str, body: Option<&str>) -> PathBuf {
    let doc = json!({
        "schema": "bonewrite.suggestion/1",
        "mesh": 0,
        "space": "world",
        "joints": [
            { "name": "base", "position": [0.0, 0.1, 0.0], "parent": null },
            { "name": "mid", "position": [0.0, 1.0, 0.0], "parent": 0 },
            { "name": "tip", "position": [0.0, 1.9, 0.0], "parent": 1 }
        ],
        "provenance": { "tool": "recorded-fixture" }
    });
    let p = dir.join(name);
    std::fs::write(&p, body.map_or_else(|| doc.to_string(), str::to_string)).unwrap();
    p
}

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn run_tall(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_tall(s, ctx, Vec::new());
    run_tall(s, ctx, Vec::new())
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn button_rect(out: &egui::FullOutput, label: &str) -> egui::Rect {
    let (_, n) = nodes(out)
        .iter()
        .find(|(_, n)| n.role() == egui::accesskit::Role::Button && n.label() == Some(label))
        .unwrap_or_else(|| panic!("no button {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

#[test]
fn run_suggester_proposes_like_a_loaded_suggestion() {
    let (mut s, t) = studio("run");
    assert_eq!(s.suggesters(), [(ECHO.to_string(), "Echo suggester (example)".to_string())]);
    s.assist.suggester = Some(ECHO.into());
    s.assist.suggester_options = json!({ "file": recorded(&t.0, "rec.json", None) }).to_string();
    // Click "Run suggester" (pointer input through the AccessKit bounds).
    let ctx = accesskit_ctx();
    let out = settle(&mut s, &ctx);
    let r = button_rect(&out, "Run suggester");
    run_tall(&mut s, &ctx, vec![egui::Event::PointerMoved(r.center())]);
    run_tall(&mut s, &ctx, vec![press(r.center(), true)]);
    run_tall(&mut s, &ctx, vec![press(r.center(), false)]);
    // The frame may already have collected the finished Analyse run.
    if s.analysis_running() {
        assert_eq!(s.poll_analysis(true), Some(true), "{}", s.status);
    }
    assert!(s.status.starts_with("Analysed:"), "{}", s.status);
    let loaded = s.assist.suggestion.clone().expect("the suggestion is loaded");
    assert_eq!((loaded.name.as_str(), loaded.mesh), (ECHO, Some(1)));
    // The handle became the IR id; the rest is the recorded document.
    assert_eq!(serde_json::from_str::<serde_json::Value>(&loaded.input.json).unwrap()["mesh"], json!(1));
    let i = s.assist.proposals.iter().position(|p| p.id == PROPOSAL_ID).unwrap_or_else(|| panic!("{:?}", s.assist.failures));
    assert!(s.assist.proposals[i].evidence.iter().any(|e| e == "tool: recorded-fixture"), "{:?}", s.assist.proposals[i].evidence);
    let steps = s.doc.history.undo_labels().len();
    assert!(s.accept_proposal(i));
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1);
    assert_eq!(s.doc.scene.skeletons[0].bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["base", "mid", "tip"]);

    // The same document loaded as a file gives the same proposal.
    let (mut f, _t2) = studio("file");
    let mut by_id: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(recorded(&t.0, "rec2.json", None)).unwrap()).unwrap();
    by_id["mesh"] = json!(1);
    assert!(f.load_suggestion("rec.json", by_id.to_string()));
    f.poll_analysis(true);
    let a = s.assist.suggestion.as_ref().unwrap();
    assert_eq!(f.assist.suggestion.as_ref().unwrap().input.json, a.input.json);
}

#[test]
fn a_crashing_suggester_is_a_report_and_the_studio_carries_on() {
    let (mut s, t) = studio("crash");
    s.assist.suggester = Some(ECHO.into());
    s.assist.suggester_options = json!({ "file": recorded(&t.0, "crash.json", Some("!CRASH\n")) }).to_string();
    assert!(!s.run_suggester());
    assert!(s.status.starts_with(&format!("Suggester {ECHO} failed")), "{}", s.status);
    let r = s.assist.suggester_report.as_ref().expect("the failure report is kept");
    assert!(r.entries.iter().any(|e| e.code == "WORKER_CRASHED"), "{:?}", r.entries);
    assert!(s.assist.suggestion.is_none(), "nothing changed");
    // The report is shown in the panel.
    let ctx = accesskit_ctx();
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("WORKER_CRASHED: ")), "{l:?}");
    // Bad options are refused before anything runs.
    s.assist.suggester_options = "{\"model\": 1}".into();
    assert!(!s.run_suggester());
    assert!(s.status.contains("invalid options"), "{}", s.status);
    // The next run starts a new worker and works.
    s.assist.suggester_options = json!({ "file": recorded(&t.0, "ok.json", None) }).to_string();
    assert!(s.run_suggester(), "{}", s.status);
    assert_eq!(s.poll_analysis(true), Some(true));
    assert!(s.assist.proposals.iter().any(|p| p.id == PROPOSAL_ID));
}

#[test]
fn without_suggesters_the_row_is_hidden() {
    let mut s = Studio::new(crate::tests::registry());
    s.doc = crate::document::Document::from_scene(scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.2, 9, 12)]), None);
    s.open_tab(Tab::Assist);
    let ctx = accesskit_ctx();
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Analyse"), "{l:?}");
    assert!(!l.iter().any(|x| x == "Run suggester"), "{l:?}");
    assert!(!s.run_suggester());
    assert_eq!(s.status, "Choose a suggester first");
}

#[test]
fn the_install_review_names_the_model() {
    let m = bw_plugin_host::PluginManifest::parse(&std::fs::read_to_string(workspace().join("plugins/examples/echo-suggester/plugin.toml")).unwrap()).unwrap();
    let lines = crate::studio::suggester_lines(&m);
    assert_eq!(lines[0], "Suggester: runs only in bonewrite-worker, never in the Studio process");
    assert_eq!(lines[1], "model licence: none: no model (returns a recorded file)");
    assert_eq!(lines[2], "model sha256: not stated");
    let other =
        bw_plugin_host::PluginManifest::parse("id = \"a.b\"\nname = \"N\"\nversion = \"1\"\napi_version = \"1\"\nkinds = [\"template_pack\"]\n").unwrap();
    assert!(crate::studio::suggester_lines(&other).is_empty());
}
