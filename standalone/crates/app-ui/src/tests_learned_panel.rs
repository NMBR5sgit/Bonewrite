//! "Load skeleton suggestion…" in the Assist panel (ADR-0066 slice 1): a
//! `bonewrite.suggestion/1` document becomes the `skeleton.learned`
//! proposal next to the classic ones, accepting it is one undo step, a bad
//! document is listed under Not proposed, and the controls are reachable
//! through AccessKit and pointer input.

use crate::studio::{Studio, Tab};
use crate::tests::registry;
use bw_autorig::learned::{DISCLAIMER, PROPOSAL_ID, PROVENANCE_KEY};
use bw_autorig::testmesh::{TriMesh, scene_of};
use eframe::egui;
use serde_json::json;

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn nodes(out: &egui::FullOutput) -> &[(egui::accesskit::NodeId, egui::accesskit::Node)] {
    &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    nodes(out).iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn rect_of(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> egui::Rect {
    let (_, n) =
        nodes(out).iter().find(|(_, n)| n.role() == role && n.label() == Some(label)).unwrap_or_else(|| panic!("no {role:?} {label:?} in {:?}", labels(out)));
    let b = n.bounds().expect("bounds");
    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

fn run_tall(s: &mut Studio, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
    out.textures_delta.clear();
    out
}

fn click_tall(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    run_tall(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_tall(s, ctx, vec![press(pos, true)]);
    run_tall(s, ctx, vec![press(pos, false)])
}

fn settle(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    run_tall(s, ctx, Vec::new());
    run_tall(s, ctx, Vec::new())
}

/// A vertical tube (mesh 1) and a three-joint chain through it.
fn tube_studio() -> (Studio, egui::Context) {
    let mut s = Studio::new(registry());
    s.doc = crate::document::Document::from_scene(scene_of(vec![TriMesh::tube([0.0, 0.0, 0.0], [0.0, 2.0, 0.0], 0.2, 9, 12)]), None);
    s.open_tab(Tab::Assist);
    (s, accesskit_ctx())
}

fn chain() -> String {
    json!({
        "schema": "bonewrite.suggestion/1",
        "mesh": 1,
        "space": "world",
        "joints": [
            { "name": "base", "position": [0.0, 0.1, 0.0], "parent": null, "confidence": 0.9 },
            { "name": "mid", "position": [0.0, 1.0, 0.0], "parent": 0 },
            { "name": "tip", "position": [0.0, 1.9, 0.0], "parent": 1 }
        ],
        "provenance": { "tool": "echo-rigger", "model": "test-model", "model_sha256": "00ff", "model_licence": "CC0-1.0" }
    })
    .to_string()
}

#[test]
fn a_loaded_suggestion_is_proposed_and_accepting_it_is_one_undo_step() {
    let (mut s, _) = tube_studio();
    assert!(s.load_suggestion("chain.json", chain()));
    assert_eq!(s.poll_analysis(true), Some(true));
    let i = s.assist.proposals.iter().position(|p| p.id == PROPOSAL_ID).unwrap_or_else(|| panic!("{:?}", s.assist.failures));
    let p = &s.assist.proposals[i];
    assert_eq!(p.warnings[0], DISCLAIMER);
    assert!(p.evidence.iter().any(|e| e == "tool: echo-rigger"));
    assert!(s.assist.proposals.iter().any(|p| p.id != PROPOSAL_ID), "the classic analysers still propose");
    let before = s.doc.scene.clone();
    let steps = s.doc.history.undo_labels().len();
    assert!(s.accept_proposal(i));
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1);
    let sk = &s.doc.scene.skeletons[0];
    assert_eq!(sk.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["base", "mid", "tip"]);
    assert!(sk.bones[0].extensions.contains_key(PROVENANCE_KEY));
    // Analyse again with the suggestion applied: not proposed twice.
    assert!(s.analyse());
    assert!(s.assist.proposals.iter().all(|p| p.id != PROPOSAL_ID));
    assert!(s.assist.failures.iter().any(|(k, why)| k == "learned" && why.contains("already applied")), "{:?}", s.assist.failures);
    s.doc.undo().unwrap();
    assert_eq!(s.doc.scene, before, "undo restores the scene");
}

#[test]
fn a_bad_suggestion_is_listed_under_not_proposed_and_can_be_forgotten() {
    let (mut s, ctx) = tube_studio();
    assert!(s.load_suggestion("bad.json", json!({ "schema": "other/1" }).to_string()));
    assert_eq!(s.poll_analysis(true), Some(true));
    assert!(s.assist.proposals.iter().all(|p| p.id != PROPOSAL_ID));
    assert!(!s.assist.proposals.is_empty(), "the other analysers still run");
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x.starts_with("learned: $.schema: unknown schema")), "{l:?}");
    s.forget_suggestion();
    assert!(s.assist.suggestion.is_none());
    assert!(s.analyse());
    assert!(s.assist.failures.iter().all(|(k, _)| k != "learned"));
    // A file that cannot be read changes nothing.
    assert!(!s.load_suggestion_file(std::path::Path::new("Z:/no/such/suggestion.json")));
    assert!(s.assist.suggestion.is_none());
    assert!(s.status.starts_with("Cannot load the skeleton suggestion"), "{}", s.status);
}

#[test]
fn the_controls_are_accessible_and_clickable() {
    let (mut s, ctx) = tube_studio();
    let l = labels(&settle(&mut s, &ctx));
    assert!(l.iter().any(|x| x == "Load skeleton suggestion…"), "{l:?}");
    assert!(!l.iter().any(|x| x == "Use suggested weights"), "no suggestion yet: {l:?}");
    assert!(s.load_suggestion("chain.json", chain()));
    s.poll_analysis(true);
    let out = settle(&mut s, &ctx);
    let l = labels(&out);
    for want in ["Suggestion: chain.json", "Use suggested weights", "Forget suggestion"] {
        assert!(l.iter().any(|x| x == want), "missing accessible label {want:?} in {l:?}");
    }
    let r = rect_of(&out, egui::accesskit::Role::CheckBox, "Use suggested weights");
    click_tall(&mut s, &ctx, r.center());
    assert!(s.assist.suggestion.as_ref().unwrap().input.settings.use_suggested_weights);
    // Loading another document keeps the weights choice.
    assert!(s.load_suggestion("again.json", chain()));
    s.poll_analysis(true);
    assert!(s.assist.suggestion.as_ref().unwrap().input.settings.use_suggested_weights);
    let out = settle(&mut s, &ctx);
    let r = rect_of(&out, egui::accesskit::Role::Button, "Forget suggestion");
    click_tall(&mut s, &ctx, r.center());
    assert!(s.assist.suggestion.is_none());
}
