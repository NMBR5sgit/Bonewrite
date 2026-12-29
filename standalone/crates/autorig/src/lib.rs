//! Automation and assistance (spec §11.1 Stage A, §11.2 Stage B; M7).
//!
//! Everything here is a *proposal*: analysis of the scene produces
//! [`Proposal`]s, each with a confidence, the measurements behind it, a
//! preview that can be drawn without touching the document, and one
//! [`bw_core::Cmd`] that applies the proposal as a single undo step. Nothing
//! in this crate edits a scene. Manual tools remain the repair path
//! (spec §11: "always remain editable").
//!
//! Rules every analyser follows:
//! - **Deterministic.** Same scene and settings give byte-identical
//!   proposals (no clocks, no unseeded randomness, stable ordering).
//! - **Fails gracefully.** Bad input (no mesh, degenerate or non-manifold
//!   geometry, point clouds) returns an [`AutoError`] that says why, or a
//!   low-confidence proposal with warnings; it never panics.
//! - **Measured.** Each proposal lists [`Metric`]s that justify its
//!   confidence, so results can be compared and regression-tested.
//! - **Bounded.** Work is limited by [`Limits`] and can be cancelled.

pub mod proposal;
pub mod analysis;
pub mod profile;
pub mod raycast;
pub mod symmetry;
pub mod testmesh;
pub mod corpus;
pub mod eval;
pub mod rigid;
pub mod weights;
pub mod skeleton;
pub mod classify;
pub mod humanoid;
pub mod fit_region;
pub mod facing;
pub mod arm_pose;
pub mod limb_pose;
pub mod face;
pub mod fit_skeleton;
pub mod learned;
pub mod suite;

pub use proposal::{AutoError, Confidence, Limits, Metric, Preview, PreviewBone, PreviewPlane, PreviewRegion, Proposal, ProposalKind, rank};
