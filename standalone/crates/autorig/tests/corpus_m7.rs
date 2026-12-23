//! M7 corpus runner (spec 11, M7 exit "automation is editable, measurable,
//! and fails gracefully"; ADR-0032).
//!
//! For every corpus item: run every analyser, rank the proposals, and check
//! that the expected kind ranks first (the blob: nothing reaches Medium);
//! score symmetry, curve skeleton, humanoid landmarks and rigid plans
//! against the known answer; apply the winner, undo it, edit it; then
//! propose, apply and score weights for it. Thresholds are fixed here and
//! reported in ADR-0032.

use bw_autorig::corpus::{self, CORPUS_MESH, CorpusItem, CorpusSettings};
use bw_autorig::eval::{EvalSettings, score_rigid, score_skeleton, score_weights};
use bw_autorig::humanoid::{HumanoidSettings, propose_humanoid};
use bw_autorig::proposal::{Confidence, Limits, Proposal, ProposalKind, rank};
use bw_autorig::rigid::{RigidSettings, analyse_rigid, propose_rigid};
use bw_autorig::skeleton::{SkeletonSettings, propose_skeleton};
use bw_autorig::symmetry::symmetry_proposal;
use bw_autorig::weights::{WeightSettings, propose_weights};
use bw_core::Cmd;
use bw_ir::IssueLevel;
use bw_math::{dot, length, normalize, sub};

/// Organic items: curve skeleton vs. reference, overall score at least.
const SKELETON_OVERALL: f64 = 0.9;
/// ... and mean joint error at most this share of the item size.
const SKELETON_MEAN_ERROR: f64 = 0.05;
/// Humanoid landmarks: every one within this share of the height.
const LANDMARK_ERROR: f64 = 0.07;
/// Symmetry plane normal within this angle of the reference (degrees).
const SYMMETRY_ANGLE_DEG: f64 = 5.0;
/// Rigid pivots: mean error at most this share of the item size.
const PIVOT_ERROR: f64 = 0.02;
/// Weights: share of triangles flipping under a ±45° test pose, at most.
const INVERTED_RATIO: f64 = 0.02;

fn settings() -> CorpusSettings {
    CorpusSettings { resolution: 32.0 }
}

fn proposals(item: &CorpusItem) -> Vec<Proposal> {
    let l = Limits::default();
    let sc = &item.scene;
    let mut out = Vec::new();
    if let Ok(o) = propose_skeleton(sc, CORPUS_MESH, &SkeletonSettings::default(), &l) {
        out.push(o.proposal);
    }
    if let Ok(o) = propose_humanoid(sc, CORPUS_MESH, &HumanoidSettings::default(), &l) {
        out.push(o.proposal);
    }
    if let Ok(p) = propose_rigid(sc, &RigidSettings::default(), &l) {
        out.push(p);
    }
    rank(&mut out);
    out
}

fn summary(ps: &[Proposal]) -> String {
    ps.iter().map(|p| format!("{:?} {:.3}", p.kind, p.confidence)).collect::<Vec<_>>().join(", ")
}

/// Apply, check the result validates, edit a bone, undo: back to the start.
fn apply_edit_undo(item: &CorpusItem, p: &Proposal) -> bw_ir::IrScene {
    let mut s = item.scene.clone();
    let inverse = p.cmd.clone().apply(&mut s).unwrap_or_else(|e| panic!("{}: {:?} does not apply: {}", item.name, p.kind, e.message));
    let errors: Vec<_> = bw_ir::validate(&s).into_iter().filter(|i| i.level == IssueLevel::Error).collect();
    assert!(errors.is_empty(), "{}: {:?} leaves errors {errors:?}", item.name, p.kind);
    let sk = s.skeletons.last().unwrap_or_else(|| panic!("{}: no skeleton created", item.name));
    let (sk_id, bone) = (sk.id, sk.bones.last().unwrap().id);
    let mut edited = s.clone();
    Cmd::RenameBone { skeleton: sk_id, bone_id: bone, name: "edited_by_hand".into() }.apply(&mut edited).unwrap();
    assert!(edited.skeleton(sk_id).unwrap().bones.iter().any(|b| b.name == "edited_by_hand"));
    let mut undone = s.clone();
    inverse.apply(&mut undone).unwrap();
    assert_eq!(undone, item.scene, "{}: undo does not restore the scene", item.name);
    s
}

#[test]
fn corpus_proposals_rank_score_apply_and_weight() {
    let mut table = String::new();
    for item in corpus::corpus(&settings()) {
        let r = &item.reference;
        let ps = proposals(&item);
        table += &format!("{:<11} {}\n", item.name, summary(&ps));

        // Ranking.
        match r.expected_kind {
            Some(kind) => assert_eq!(ps.first().map(|p| p.kind), Some(kind), "{}: ranked {}", item.name, summary(&ps)),
            None => assert!(ps.iter().all(|p| p.level() == Confidence::Low), "{}: something is confident: {}", item.name, summary(&ps)),
        }

        // Symmetry.
        let sym = symmetry_proposal(&item.scene, None, &Limits::default()).unwrap();
        if let Some(plane) = r.symmetry {
            let got = sym.preview.plane.unwrap();
            let a = dot(normalize(got.normal).unwrap(), plane.normal).abs().min(1.0).acos().to_degrees();
            assert!(a <= SYMMETRY_ANGLE_DEG, "{}: symmetry normal {a:.1}° off", item.name);
            assert!(sym.level() >= Confidence::Medium, "{}: symmetry {}", item.name, sym.confidence);
        } else if r.expected_kind.is_none() {
            // The negative item; other items without a reference plane
            // (the coiled snake) are simply not checked.
            assert_eq!(sym.level(), Confidence::Low, "{}: symmetry {}", item.name, sym.confidence);
        }

        // Curve skeleton against the reference (organic items).
        if r.mechanical.is_empty() && !r.bones().is_empty() {
            let o = propose_skeleton(&item.scene, CORPUS_MESH, &SkeletonSettings::default(), &Limits::default()).unwrap();
            let m = &item.scene.meshes[0];
            let k = score_skeleton(&o.proposal.preview.bones, r, Some((&m.positions, &m.indices)), r.size);
            table += &format!("            skeleton overall {:.3} mean {:.3} max {:.3} matched {}/{}\n", k.overall(), k.mean_error, k.max_error, k.matched, k.ref_joints);
            assert!(k.overall() >= SKELETON_OVERALL && k.mean_error <= SKELETON_MEAN_ERROR, "{}: {k:?}", item.name);
            assert_eq!(k.matched, k.ref_joints, "{}", item.name);
        }

        // Humanoid landmarks.
        if r.expected_kind == Some(ProposalKind::Humanoid) {
            let o = propose_humanoid(&item.scene, CORPUS_MESH, &HumanoidSettings::default(), &Limits::default()).unwrap();
            for (name, p) in &r.landmarks {
                if let Some(q) = o.landmarks.world.get(name) {
                    let e = length(sub(*p, *q)) / r.size;
                    assert!(e <= LANDMARK_ERROR, "{}: landmark {name} off by {:.1}%", item.name, 100.0 * e);
                }
            }
            assert!(o.proposal.warnings.is_empty(), "{}: {:?}", item.name, o.proposal.warnings);
        }

        // Rigid plan against the mechanical reference.
        if !r.mechanical.is_empty() {
            let plan = analyse_rigid(&item.scene, &RigidSettings::default(), &Limits::default()).unwrap();
            let k = score_rigid(&plan, r).unwrap();
            table += &format!("            rigid found {}/{} parents {:.2} joints {:.2} axis {:.1}° pivot {:.4}\n", k.found, k.parts, k.parent_accuracy, k.joint_accuracy, k.max_axis_error_deg, k.mean_pivot_error);
            assert!(plan.mechanical, "{}", item.name);
            assert_eq!((k.found, k.parent_accuracy, k.joint_accuracy), (k.parts, 1.0, 1.0), "{}: {k:?}", item.name);
            assert!(k.max_axis_error_deg <= 2.0 && k.mean_pivot_error <= PIVOT_ERROR, "{}: {k:?}", item.name);
        }

        // Apply the winner, then weight it.
        let Some(best) = ps.first().filter(|_| r.expected_kind.is_some()) else { continue };
        let rigged = apply_edit_undo(&item, best);
        let w = propose_weights(&rigged, &WeightSettings::default(), &Limits::default()).unwrap_or_else(|e| panic!("{}: weights: {e}", item.name));
        let mut skinned = rigged.clone();
        let inverse = w.cmd.clone().apply(&mut skinned).unwrap();
        let sk = skinned.skeletons.last().unwrap().id;
        let k = score_weights(&skinned, CORPUS_MESH, sk, &EvalSettings::default()).unwrap();
        table += &format!(
            "            weights conf {:.3} coverage {:.3} errors {} max_inf {} hotspots {} area {:.3} edge {:.3} inverted {:.4}\n",
            w.confidence, k.coverage, k.check_errors, k.max_influences, k.hotspot_vertices, k.mean_area_ratio, k.mean_edge_distortion, k.inverted_ratio
        );
        assert_eq!((k.coverage, k.check_errors), (1.0, 0), "{}: {k:?}", item.name);
        assert!(k.max_influences <= 4, "{}: {k:?}", item.name);
        assert!(k.inverted_ratio <= INVERTED_RATIO, "{}: {k:?}", item.name);
        assert!(!w.preview.regions.is_empty(), "{}: no influence regions", item.name);
        let mut back = skinned.clone();
        inverse.apply(&mut back).unwrap();
        assert_eq!(back, rigged, "{}: weights undo", item.name);
    }
    println!("{table}");
}

#[test]
fn corpus_runs_are_deterministic() {
    let item = corpus::item("quadruped", &settings()).unwrap();
    let a = serde_json::to_string(&proposals(&item)).unwrap();
    let b = serde_json::to_string(&proposals(&item)).unwrap();
    assert_eq!(a, b);
}
