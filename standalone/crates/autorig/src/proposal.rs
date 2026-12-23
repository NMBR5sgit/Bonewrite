//! The proposal model shared by every analyser (ADR-0030).

use bw_core::Cmd;
use bw_math::Vec3;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What a proposal would change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// Set the rig's symmetry plane.
    Symmetry,
    /// A new skeleton (curve skeleton, generic creature).
    Skeleton,
    /// A humanoid rig fitted from estimated landmarks.
    Humanoid,
    /// A template fitted to a selected region or island.
    Template,
    /// One chain added to an existing skeleton (limb, tail, wing, jaw...).
    Chain,
    /// Rigid mechanical parts with pivots.
    Rigid,
    /// Initial weights / influence regions.
    Weights,
}

/// How much to trust a proposal, from its [`Proposal::confidence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Below 0.4: shown, but flagged "check carefully".
    Low,
    /// 0.4 up to 0.75.
    Medium,
    /// 0.75 and above.
    High,
}

impl Confidence {
    pub const MEDIUM: f64 = 0.4;
    pub const HIGH: f64 = 0.75;

    pub fn of(score: f64) -> Self {
        if score >= Self::HIGH {
            Self::High
        } else if score >= Self::MEDIUM {
            Self::Medium
        } else {
            Self::Low
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// One measurement behind a proposal (e.g. `symmetry.residual` 0.004 m).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    /// Stable dotted id, e.g. `symmetry.residual`.
    pub id: String,
    pub value: f64,
    /// Unit or "" (ratios, counts).
    pub unit: String,
    /// What it means, for the UI tooltip.
    pub note: String,
}

impl Metric {
    pub fn new(id: impl Into<String>, value: f64, unit: impl Into<String>, note: impl Into<String>) -> Self {
        Self { id: id.into(), value, unit: unit.into(), note: note.into() }
    }
}

/// A bone of the preview, in scene (world) space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewBone {
    pub name: String,
    pub head: Vec3,
    pub tail: Vec3,
    /// Index into [`Preview::bones`].
    pub parent: Option<usize>,
}

/// A plane `normal · p = offset`, world space, unit normal.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PreviewPlane {
    pub normal: Vec3,
    pub offset: f64,
}

/// A labelled set of vertices of one mesh (segmentation, influence).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewRegion {
    pub label: String,
    /// `IrMesh::id`.
    pub mesh: u32,
    /// Sorted, unique vertex indices.
    pub vertices: Vec<u32>,
}

/// What to draw while the user reviews a proposal. Never part of the
/// document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    pub bones: Vec<PreviewBone>,
    /// Named points (landmarks, pivots), world space.
    pub points: Vec<(String, Vec3)>,
    pub plane: Option<PreviewPlane>,
    pub regions: Vec<PreviewRegion>,
}

/// An editable, measured suggestion. Apply `cmd` as one undo step; reject
/// by dropping it. Re-run the analyser with other settings to edit it, or
/// apply and then edit with the manual tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// Stable id within one analysis run, e.g. `skeleton.curve`.
    pub id: String,
    pub kind: ProposalKind,
    /// One line for the UI, e.g. "Humanoid rig (22 bones)".
    pub label: String,
    /// 0..=1, derived from the metrics (each analyser documents how).
    pub confidence: f64,
    pub metrics: Vec<Metric>,
    /// Why it was proposed, in plain words.
    pub evidence: Vec<String>,
    /// What may be wrong with it; shown before applying.
    pub warnings: Vec<String>,
    pub preview: Preview,
    /// The whole change; `Cmd::Batch` when it is more than one edit.
    pub cmd: Cmd,
}

impl Proposal {
    pub fn level(&self) -> Confidence {
        Confidence::of(self.confidence)
    }

    pub fn metric(&self, id: &str) -> Option<f64> {
        self.metrics.iter().find(|m| m.id == id).map(|m| m.value)
    }
}

impl ProposalKind {
    /// Ranking bonus for kinds that carry more meaning than a generic
    /// curve skeleton (named bones, roles, IK, joint types): a fitted
    /// humanoid or template, or a rigid mechanical rig, goes first when
    /// it is about as confident. Never shown; [`Proposal::confidence`]
    /// stays the measured value.
    pub fn specificity(self) -> f64 {
        match self {
            Self::Humanoid | Self::Template | Self::Rigid => SPECIFICITY_BONUS,
            _ => 0.0,
        }
    }
}

/// See [`ProposalKind::specificity`].
pub const SPECIFICITY_BONUS: f64 = 0.03;

/// Order proposals best first: confidence plus the kind's
/// [`ProposalKind::specificity`] descending, then id (stable).
pub fn rank(proposals: &mut [Proposal]) {
    let key = |p: &Proposal| p.confidence + p.kind.specificity();
    proposals.sort_by(|a, b| key(b).total_cmp(&key(a)).then_with(|| a.id.cmp(&b.id)));
}

/// Why an analysis produced nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum AutoError {
    /// The scene (or selection) has no mesh with triangles.
    NoMesh,
    /// The input cannot be analysed this way; the message says why and
    /// what to try instead.
    Unsuitable(String),
    /// A limit in [`Limits`] was reached.
    TooLarge(String),
    Cancelled,
}

impl std::fmt::Display for AutoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMesh => write!(f, "no mesh with triangles to analyse"),
            Self::Unsuitable(m) => write!(f, "{m}"),
            Self::TooLarge(m) => write!(f, "too large: {m}"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for AutoError {}

/// Work bounds and cancellation. Bounds are counts, not times, so results
/// do not depend on machine speed.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Most vertices analysed (all meshes together).
    pub max_vertices: usize,
    /// Most voxels per grid.
    pub max_voxels: usize,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_vertices: 2_000_000, max_voxels: 8_000_000, cancel: None }
    }
}

impl Limits {
    /// `Err(Cancelled)` once the cancel flag is set; call between steps.
    pub fn check(&self) -> Result<(), AutoError> {
        match &self.cancel {
            Some(c) if c.load(Ordering::Relaxed) => Err(AutoError::Cancelled),
            _ => Ok(()),
        }
    }

    pub fn vertices(&self, n: usize) -> Result<(), AutoError> {
        if n > self.max_vertices {
            return Err(AutoError::TooLarge(format!("{n} vertices (limit {})", self.max_vertices)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, c: f64) -> Proposal {
        Proposal {
            id: id.into(),
            kind: ProposalKind::Skeleton,
            label: id.into(),
            confidence: c,
            metrics: vec![Metric::new("m", 1.5, "m", "")],
            evidence: vec![],
            warnings: vec![],
            preview: Preview::default(),
            cmd: Cmd::Batch { label: id.into(), cmds: vec![] },
        }
    }

    #[test]
    fn confidence_levels_and_ranking_are_stable() {
        assert_eq!(Confidence::of(0.0), Confidence::Low);
        assert_eq!(Confidence::of(0.4), Confidence::Medium);
        assert_eq!(Confidence::of(0.75), Confidence::High);
        let mut v = vec![p("b", 0.5), p("a", 0.5), p("c", 0.9)];
        rank(&mut v);
        let ids: Vec<&str> = v.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"]);
        assert_eq!(v[0].metric("m"), Some(1.5));
        assert_eq!(v[0].level(), Confidence::High);
        // A fitted humanoid about as confident as a curve skeleton goes first;
        // a clearly better skeleton still wins.
        let mut h = p("h", 0.88);
        h.kind = ProposalKind::Humanoid;
        let mut v = vec![p("s", 0.9), h.clone()];
        rank(&mut v);
        assert_eq!(v[0].id, "h");
        assert_eq!(v[0].confidence, 0.88);
        let mut v = vec![p("s", 0.95), h];
        rank(&mut v);
        assert_eq!(v[0].id, "s");
    }

    #[test]
    fn proposals_serialize_round_trip() {
        let a = p("x", 0.3);
        let s = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<Proposal>(&s).unwrap(), a);
    }

    #[test]
    fn limits_cancel_and_bound() {
        let flag = Arc::new(AtomicBool::new(false));
        let l = Limits { max_vertices: 10, cancel: Some(flag.clone()), ..Default::default() };
        assert!(l.check().is_ok() && l.vertices(10).is_ok());
        assert!(matches!(l.vertices(11), Err(AutoError::TooLarge(_))));
        flag.store(true, Ordering::Relaxed);
        assert_eq!(l.check(), Err(AutoError::Cancelled));
    }
}
