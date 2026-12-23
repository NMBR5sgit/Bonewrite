//! M10 (ADR-0041): Analyse runs on a worker thread. The document stays
//! editable, the panel shows progress with Cancel, edits made meanwhile mark
//! the result stale, and a result for a replaced document is discarded.

use crate::studio::Studio;
use crate::studio::dock::Tab;
use crate::tests::{registry, rigged_fixture, run_ui};
use bw_autorig::corpus::{CorpusSettings, item};
use bw_autorig::suite::{KINDS, propose};
use bw_autorig::Limits;
use eframe::egui;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn vehicle_studio() -> (Studio, bw_ir::IrScene) {
    let scene = item("vehicle", &CorpusSettings::default()).unwrap().scene;
    let mut s = Studio::new(registry());
    s.doc = crate::document::Document::from_scene(scene.clone(), None);
    (s, scene)
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    let update = out.platform_output.accesskit_update.as_ref().expect("accesskit");
    update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

#[test]
fn a_real_background_run_finishes_with_proposals() {
    let (mut s, scene) = vehicle_studio();
    assert!(s.start_analysis());
    assert!(s.analysis_running());
    assert_eq!(s.poll_analysis(true), Some(true), "{}", s.status);
    assert!(!s.analysis_running());
    assert!(!s.assist.proposals.is_empty());
    assert!(!s.proposals_stale());
    assert_eq!(s.doc.scene, scene, "analysing never edits the document");
}

#[test]
fn while_running_the_panel_shows_progress_and_cancel_and_refuses_a_second_run() {
    let (mut s, scene) = vehicle_studio();
    let (tx, cancel) = s.test_analysis_job();
    assert!(!s.start_analysis(), "one run at a time");
    assert!(s.status.contains("already running"), "{}", s.status);
    s.open_tab(Tab::Assist);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let l = labels(&run_ui(&mut s, &ctx, vec![]));
    assert!(l.iter().any(|x| x.starts_with("Analysing")), "{l:?}");
    assert!(l.iter().any(|x| x == "Cancel"), "{l:?}");
    assert!(s.poll_analysis(false).is_none(), "still running");
    s.cancel_analysis();
    assert!(cancel.load(Ordering::Relaxed), "Cancel sets the run's flag");
    // The worker answers; the next frame shows the proposals.
    tx.send(propose(&scene, None, &KINDS, &Limits::default())).unwrap();
    run_ui(&mut s, &ctx, vec![]);
    assert!(!s.analysis_running());
    assert!(!s.assist.proposals.is_empty(), "{}", s.status);
}

#[test]
fn an_edit_made_while_analysing_marks_the_result_stale() {
    let (mut s, scene) = vehicle_studio();
    let (tx, _) = s.test_analysis_job();
    let snake = bw_templates::builtin().find("snake").unwrap().clone();
    s.doc.generate_template(&snake, &Default::default(), &Default::default(), bw_templates::Target::NewSkeleton { name: "meanwhile".into() }).unwrap();
    tx.send(propose(&scene, None, &KINDS, &Limits::default())).unwrap();
    assert_eq!(s.poll_analysis(false), Some(true));
    assert!(!s.assist.proposals.is_empty());
    assert!(s.proposals_stale(), "computed for the revision before the edit");
    assert_eq!(s.doc.scene.skeletons.len(), 1, "the edit is kept");
}

#[test]
fn a_result_for_a_replaced_document_is_discarded() {
    let (mut s, scene) = vehicle_studio();
    let (tx, _) = s.test_analysis_job();
    assert!(s.open_path(&rigged_fixture()), "{}", s.status);
    tx.send(propose(&scene, None, &KINDS, &Limits::default())).unwrap();
    assert_eq!(s.poll_analysis(false), Some(false));
    assert!(s.status.contains("discarded"), "{}", s.status);
    assert!(s.assist.proposals.is_empty());
}

#[test]
fn cancel_reaches_the_analysers_and_changes_nothing() {
    let (mut s, scene) = vehicle_studio();
    assert!(s.start_analysis_with(Arc::new(AtomicBool::new(true))));
    assert_eq!(s.poll_analysis(true), Some(false));
    assert!(s.status.contains("cancelled"), "{}", s.status);
    assert!(s.assist.proposals.is_empty());
    assert_eq!(s.doc.scene, scene);
}

#[test]
fn a_worker_that_stops_without_answering_is_reported() {
    let (mut s, _) = vehicle_studio();
    let (tx, _) = s.test_analysis_job();
    drop(tx);
    assert_eq!(s.poll_analysis(false), Some(false));
    assert!(s.status.contains("stopped unexpectedly"), "{}", s.status);
    assert!(!s.analysis_running(), "a new run can start");
}
