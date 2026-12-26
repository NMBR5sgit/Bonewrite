//! Run several analysers at once (the Studio's Analyse button and
//! `bonewrite --propose`): every proposal that could be made, ranked, plus
//! a plain reason for every analyser that produced nothing.

use bw_ir::{IrScene, MeshId};
use serde::{Deserialize, Serialize};

use crate::analysis::{MeshAnalysis, analyze};
use crate::humanoid::{HumanoidSettings, propose_humanoid};
use crate::learned::{self, SuggestionInput};
use crate::proposal::{AutoError, Limits, Proposal, rank};
use crate::rigid::{RigidSettings, pick_mesh, propose_rigid};
use crate::skeleton::{SkeletonSettings, propose_skeleton};
use crate::symmetry::symmetry_proposal;
use crate::weights::{WeightSettings, propose_weights};

/// Analyser names, in the order they run.
pub const KINDS: [&str; 5] = ["symmetry", "skeleton", "humanoid", "rigid", "weights"];

/// What one run produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuiteOutput {
    /// The analysed mesh.
    pub mesh: MeshId,
    /// Mesh statistics (counts, islands, quality issues); `None` when the
    /// analysis itself failed (the reason is in `failures`).
    pub analysis: Option<MeshAnalysis>,
    /// Best first ([`rank`]).
    pub proposals: Vec<Proposal>,
    /// `(analyser, why it produced nothing)`, in [`KINDS`] order, then
    /// `learned` when a suggestion was given.
    pub failures: Vec<(String, String)>,
}

/// Parse a comma-separated analyser list (`"all"` or empty = every one).
pub fn parse_kinds(list: &str) -> Result<Vec<&'static str>, String> {
    let list = list.trim();
    if list.is_empty() || list == "all" {
        return Ok(KINDS.to_vec());
    }
    let mut out = Vec::new();
    for k in list.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        let known = KINDS.iter().find(|x| **x == k).ok_or_else(|| format!("unknown analyser '{k}' (known: {})", KINDS.join(", ")))?;
        if !out.contains(known) {
            out.push(*known);
        }
    }
    // Run in the canonical order whatever order was asked.
    out.sort_by_key(|k| KINDS.iter().position(|x| x == k));
    Ok(out)
}

/// The mesh [`propose`] analyses for `mesh`: that mesh if it has
/// triangles, else (for `None`) the first mesh with triangles. Callers that
/// must name the mesh before the run (a suggester plugin, ADR-0066 slice 2)
/// use this so they pick exactly what the analysers pick.
pub fn analysed_mesh(scene: &IrScene, mesh: Option<MeshId>) -> Result<MeshId, AutoError> {
    pick_mesh(scene, mesh)
}

/// Run the analysers in `kinds` (names from [`KINDS`]) on `mesh`, or on the
/// first mesh with triangles. Fails only when there is no such mesh, an
/// analyser name is unknown, or the run is cancelled; every other failure
/// is recorded in [`SuiteOutput::failures`].
pub fn propose(scene: &IrScene, mesh: Option<MeshId>, kinds: &[&str], limits: &Limits) -> Result<SuiteOutput, AutoError> {
    propose_with(scene, mesh, kinds, None, limits)
}

/// [`propose`], plus the `learned` analyser ([`crate::learned::run`]) when a
/// suggestion is given (ADR-0066). It runs after the others; an intake
/// failure is recorded in `failures` as `("learned", reason)` and never
/// stops the other analysers. With `None` the result is exactly
/// [`propose`]'s.
pub fn propose_with(scene: &IrScene, mesh: Option<MeshId>, kinds: &[&str], suggestion: Option<&SuggestionInput>, limits: &Limits) -> Result<SuiteOutput, AutoError> {
    if let Some(k) = kinds.iter().find(|k| !KINDS.contains(k)) {
        return Err(AutoError::Unsuitable(format!("unknown analyser '{k}' (known: {})", KINDS.join(", "))));
    }
    let wanted = mesh;
    let mesh = pick_mesh(scene, mesh)?;
    let only = [mesh];
    let mut proposals = Vec::new();
    let mut failures = Vec::new();
    let analysis = match analyze(scene, Some(&only), limits) {
        Ok(a) => Some(a),
        Err(AutoError::Cancelled) => return Err(AutoError::Cancelled),
        Err(e) => {
            failures.push(("analysis".to_string(), e.to_string()));
            None
        }
    };
    for &k in KINDS.iter().filter(|k| kinds.contains(k)) {
        let got = match k {
            "symmetry" => symmetry_proposal(scene, Some(&only), limits),
            "skeleton" => propose_skeleton(scene, mesh, &SkeletonSettings::default(), limits).map(|o| o.proposal),
            "humanoid" => propose_humanoid(scene, mesh, &HumanoidSettings::default(), limits).map(|o| o.proposal),
            "rigid" => propose_rigid(scene, &RigidSettings { mesh: Some(mesh), ..Default::default() }, limits),
            _ => propose_weights(scene, &WeightSettings { mesh: Some(mesh), ..Default::default() }, limits),
        };
        match got {
            Ok(p) => proposals.push(p),
            Err(AutoError::Cancelled) => return Err(AutoError::Cancelled),
            Err(e) => failures.push((k.to_string(), e.to_string())),
        }
    }
    if let Some(input) = suggestion {
        let out = learned::run(scene, wanted, input, limits)?;
        if let Some(w) = out.weights_rejected
            && let Some(classic) = proposals.iter_mut().find(|p| p.id == "weights.auto")
        {
            classic.warnings.push(w);
        }
        proposals.extend(out.proposals);
        if let Some(why) = out.failure {
            failures.push((learned::ANALYSER.to_string(), why));
        }
    }
    rank(&mut proposals);
    Ok(SuiteOutput { mesh, analysis, proposals, failures })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::corpus::{self, CorpusSettings};
    use crate::proposal::ProposalKind;

    #[test]
    fn kinds_parse_in_canonical_order() {
        assert_eq!(parse_kinds("").unwrap(), KINDS);
        assert_eq!(parse_kinds("all").unwrap(), KINDS);
        assert_eq!(parse_kinds("rigid, symmetry,rigid").unwrap(), ["symmetry", "rigid"]);
        assert!(parse_kinds("symmetry,bones").unwrap_err().contains("unknown analyser 'bones'"));
    }

    #[test]
    fn vehicle_ranks_rigid_first_and_explains_the_rest() {
        let item = corpus::item("vehicle", &CorpusSettings::default()).unwrap();
        let out = propose(&item.scene, None, &KINDS, &Limits::default()).unwrap();
        assert_eq!(out.mesh, corpus::CORPUS_MESH);
        assert_eq!(out.analysis.as_ref().unwrap().islands, 5);
        let kinds: Vec<ProposalKind> = out.proposals.iter().map(|p| p.kind).collect();
        assert!(kinds.contains(&ProposalKind::Symmetry));
        let best = out.proposals.iter().find(|p| p.kind != ProposalKind::Symmetry).unwrap();
        assert_eq!(best.kind, ProposalKind::Rigid);
        let failed: Vec<&str> = out.failures.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(failed, ["humanoid", "weights"], "{:?}", out.failures);
        assert!(out.failures[1].1.contains("skeleton first"));
        // Deterministic and serialisable.
        let again = propose(&item.scene, None, &KINDS, &Limits::default()).unwrap();
        assert_eq!(serde_json::to_string(&out).unwrap(), serde_json::to_string(&again).unwrap());
    }

    #[test]
    fn bad_input_fails_once_or_per_analyser() {
        assert_eq!(propose(&IrScene::default(), None, &KINDS, &Limits::default()).unwrap_err(), AutoError::NoMesh);
        let item = corpus::item("vehicle", &CorpusSettings::default()).unwrap();
        assert!(matches!(propose(&item.scene, None, &["bones"], &Limits::default()), Err(AutoError::Unsuitable(_))));
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let l = Limits { cancel: Some(flag), ..Default::default() };
        assert_eq!(propose(&item.scene, None, &KINDS, &l).unwrap_err(), AutoError::Cancelled);
        let only = propose(&item.scene, None, &["symmetry"], &Limits::default()).unwrap();
        assert_eq!(only.proposals.len(), 1);
        assert!(only.failures.is_empty());
    }

    /// Spec §11 "fails gracefully": every bad input either fails once with a
    /// reason or yields per-analyser reasons and nothing confident; never a
    /// panic, never a High proposal built from garbage.
    #[test]
    fn hostile_meshes_fail_gracefully() {
        use crate::testmesh::{TriMesh, scene_of};
        let tm = |positions: Vec<[f32; 3]>, indices: Vec<u32>| TriMesh { positions, indices };
        // Point cloud and empty mesh: nothing to analyse.
        let cloud = scene_of(vec![tm((0..50).map(|i| [i as f32 * 0.1, (i % 7) as f32, 0.0]).collect(), vec![])]);
        assert_eq!(propose(&cloud, None, &KINDS, &Limits::default()).unwrap_err(), AutoError::NoMesh);
        assert_eq!(propose(&scene_of(vec![tm(vec![], vec![])]), None, &KINDS, &Limits::default()).unwrap_err(), AutoError::NoMesh);
        // Only degenerate triangles (zero area, repeated vertex).
        let degenerate = scene_of(vec![tm(vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]], vec![0, 1, 2, 0, 0, 1, 1, 1, 1])]);
        // Non-manifold fan: three triangles on one edge, plus a stray one.
        let fan = scene_of(vec![tm(
            vec![[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.5, 0.0], [-1.0, 0.5, 0.0], [0.0, 0.5, 1.0], [5.0, 5.0, 5.0], [6.0, 5.0, 5.0], [5.0, 6.0, 5.0]],
            vec![0, 1, 2, 1, 0, 3, 0, 1, 4, 5, 6, 7],
        )]);
        // Index out of range alongside one good triangle.
        let broken = scene_of(vec![tm(vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], vec![0, 1, 2, 0, 1, 99])]);
        for (name, s) in [("degenerate", &degenerate), ("fan", &fan), ("broken", &broken)] {
            match propose(s, None, &KINDS, &Limits::default()) {
                Err(e) => assert!(!e.to_string().is_empty(), "{name}"),
                Ok(out) => {
                    assert!(!out.failures.is_empty(), "{name}: some analyser must refuse");
                    assert!(out.failures.iter().all(|(_, why)| !why.is_empty()), "{name}");
                    for p in out.proposals.iter().filter(|p| p.kind != ProposalKind::Symmetry) {
                        assert!(p.level() != crate::proposal::Confidence::High, "{name}: {} {}", p.id, p.confidence);
                    }
                }
            }
        }
        if let Ok(out) = propose(&fan, None, &KINDS, &Limits::default()) {
            let a = out.analysis.expect("fan is analysable");
            assert!(a.quality.iter().any(|q| q.contains("non-manifold")), "{:?}", a.quality);
        }
        // Size limits are honoured instead of running away.
        let item = corpus::item("snake", &CorpusSettings { resolution: 16.0 }).unwrap();
        let tiny = Limits { max_vertices: 10, ..Default::default() };
        match propose(&item.scene, None, &KINDS, &tiny) {
            Err(e) => assert!(matches!(e, AutoError::TooLarge(_)), "{e:?}"),
            Ok(out) => {
                assert!(out.proposals.is_empty() && out.analysis.is_none());
                assert!(out.failures.iter().filter(|(k, _)| k != "weights").all(|(_, why)| why.contains("too large") && why.contains("limit 10")), "{:?}", out.failures);
            }
        }
    }}
