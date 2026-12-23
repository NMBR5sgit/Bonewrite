//! M7 Assist panel: proposals are reviewed, previewed without touching the
//! document, accepted as one undo step or dismissed.

use crate::studio::dock::Tab;
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use bw_autorig::{Metric, Preview, PreviewBone, PreviewPlane, Proposal, ProposalKind};
use bw_core::Cmd;
use eframe::egui;

fn studio_with_skeleton() -> Studio {
    let mut s = Studio::new(registry());
    let lib = bw_templates::builtin();
    let t = lib.find("snake").unwrap().clone();
    s.doc.generate_template(&t, &Default::default(), &Default::default(), bw_templates::Target::NewSkeleton { name: "snake".into() }).unwrap();
    s
}

fn rename(s: &Studio, id: &str, confidence: f64, name: &str) -> Proposal {
    let k = &s.doc.scene.skeletons[0];
    let b = &k.bones[0];
    Proposal {
        id: id.into(),
        kind: ProposalKind::Chain,
        label: format!("Rename to {name}"),
        confidence,
        metrics: vec![Metric::new("test.score", confidence, "", "a test metric")],
        evidence: vec!["because a test says so".into()],
        warnings: if confidence < 0.4 { vec!["check carefully".into()] } else { vec![] },
        preview: Preview {
            bones: vec![PreviewBone { name: name.into(), head: [0.0; 3], tail: [0.0, 1.0, 0.0], parent: None }],
            points: vec![("p".into(), [0.5, 0.5, 0.5])],
            plane: Some(PreviewPlane { normal: [1.0, 0.0, 0.0], offset: 0.0 }),
            regions: vec![],
        },
        cmd: Cmd::RenameBone { skeleton: k.id, bone_id: b.id, name: name.into() },
    }
}

#[test]
fn proposals_rank_preview_accept_as_one_undo_step_and_dismiss() {
    let mut s = studio_with_skeleton();
    let before = s.doc.scene.clone();
    let low = rename(&s, "a.low", 0.2, "low_root");
    let high = rename(&s, "b.high", 0.9, "high_root");
    s.set_proposals(vec![low, high], vec![("humanoid".into(), "not humanoid: one chain".into())]);
    assert_eq!(s.assist.proposals[0].id, "b.high", "best first");
    assert_eq!(s.assist.selected, Some(0));
    assert!(!s.proposals_stale());

    // The preview draws bones, points and the plane, and is not the document.
    let lines = s.assist.preview_lines(1.0);
    assert!(lines.len() >= 2 + 8, "{} preview vertices", lines.len());
    assert_eq!(s.doc.scene, before, "previewing changes nothing");
    s.assist.show_preview = false;
    assert!(s.assist.preview_lines(1.0).is_empty());

    // Accept: one undo step, then editable like anything else.
    assert!(s.accept_proposal(0), "{}", s.status);
    assert_eq!(s.doc.scene.skeletons[0].bones[0].name, "high_root");
    assert_eq!(s.assist.proposals.len(), 1);
    assert!(s.proposals_stale(), "the rest is marked stale after the scene changed");
    assert!(s.doc.undo().unwrap());
    assert_eq!(s.doc.scene, before, "one undo step restores the scene");
    assert!(s.doc.redo().unwrap());
    let (k, id) = (s.doc.scene.skeletons[0].id, s.doc.scene.skeletons[0].bones[0].id);
    s.doc.run(Cmd::RenameBone { skeleton: k, bone_id: id, name: "edited".into() }).unwrap();
    assert_eq!(s.doc.scene.skeletons[0].bones[0].name, "edited");

    // Dismiss removes without changing the scene.
    let scene = s.doc.scene.clone();
    s.reject_proposal(0);
    assert!(s.assist.proposals.is_empty() && s.assist.selected.is_none());
    assert_eq!(s.doc.scene, scene);
}

#[test]
fn a_proposal_that_no_longer_applies_fails_with_a_message_and_changes_nothing() {
    let mut s = studio_with_skeleton();
    let mut p = rename(&s, "x", 0.8, "n");
    p.cmd = Cmd::RenameBone { skeleton: s.doc.scene.skeletons[0].id, bone_id: 9999, name: "n".into() };
    s.set_proposals(vec![p], vec![]);
    let before = s.doc.scene.clone();
    assert!(!s.accept_proposal(0));
    assert!(s.status.starts_with("Could not apply"), "{}", s.status);
    assert_eq!(s.doc.scene, before);
    assert_eq!(s.assist.proposals.len(), 1, "kept so the user can see it");
}

#[test]
fn assist_tab_draws_and_accepts_through_the_ui() {
    let mut s = studio_with_skeleton();
    let p = rename(&s, "ui", 0.6, "clicked");
    s.set_proposals(vec![p], vec![("rigid".into(), "one island".into())]);
    s.open_tab(Tab::Assist);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    assert!(labels.iter().any(|l| l == "Rename to clicked"), "{labels:?}");
    assert!(labels.iter().any(|l| l.contains("medium")), "confidence shown: {labels:?}");
    assert!(labels.iter().any(|l| l.contains("one island")), "failures shown");
    assert!(labels.iter().any(|l| l == "Accept"));
}

#[test]
fn analyse_runs_every_analyser_and_accepts_the_best_as_one_undo_step() {
    let item = bw_autorig::corpus::item("vehicle", &bw_autorig::corpus::CorpusSettings::default()).unwrap();
    let mut s = Studio::new(registry());
    s.doc = crate::document::Document::from_scene(item.scene.clone(), None);
    assert!(s.analyse());
    assert_eq!(s.assist.analysis.as_ref().unwrap().islands, 5);
    let best = s.assist.proposals.iter().position(|p| p.kind != ProposalKind::Symmetry).unwrap();
    assert_eq!(s.assist.proposals[best].kind, ProposalKind::Rigid);
    assert!(s.assist.failures.iter().any(|(k, why)| k == "weights" && why.contains("skeleton first")), "{:?}", s.assist.failures);
    assert!(!s.proposals_stale());
    assert!(s.accept_proposal(best));
    assert_eq!(s.doc.scene.skeletons.len(), 1);
    assert!(s.proposals_stale(), "remaining proposals marked stale");
    assert!(s.doc.undo().unwrap());
    assert_eq!(s.doc.scene, item.scene);
    // Analysing again after rigging now proposes weights.
    s.doc.redo().unwrap();
    assert!(s.analyse());
    assert!(s.assist.proposals.iter().any(|p| p.kind == ProposalKind::Weights), "{:?}", s.assist.failures);
}

#[test]
fn analyse_on_an_empty_scene_explains_why() {
    let mut s = Studio::new(registry());
    assert!(!s.analyse());
    assert!(s.assist.proposals.is_empty());
    assert_eq!(s.assist.failures.len(), 1);
    assert!(s.status.starts_with("Nothing to analyse"), "{}", s.status);
}