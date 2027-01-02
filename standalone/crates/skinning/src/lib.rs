//! Bonewrite skinning (spec §6.3, milestone M3; ADR-0019).
//!
//! * [`topology`]: welded connectivity, islands, mesh quality, cotan Laplacian.
//! * [`spatial`]: triangle BVH and k-d tree.
//! * [`bones`]: bind-pose bone segments, mirror / radial bone maps.
//! * [`bind`]: bind a mesh to a skeleton as one undoable command.
//! * [`auto`]: automatic initial weights (heat diffusion, bounded biharmonic,
//!   geodesic voxel, envelope, rigid islands) with the fallback chain.
//! * [`ops`]: normalise, limit, prune, smooth, mirror, radial, transfer, paste.
//! * [`paint`]: weight-paint brushes and stroke-batched undo.
//! * [`validate`]: the validation panel checks and collapse hot spots.
//!
//! The crate is headless and deterministic: same input, same bits. It never
//! mutates a scene; it returns weights and `bw_core::Cmd`s.

pub mod auto;
pub mod bind;
pub mod bones;
mod bbw;
mod heat;
pub mod ops;
pub mod paint;
pub mod pelvic;
pub mod pelvic_bones;
pub mod parallel;
pub mod rigid;
pub mod rigcheck;
pub mod sculpt;
pub mod soft_tissue;
pub mod solve;
pub mod spatial;
#[doc(hidden)]
pub mod testbody;
pub mod topology;
pub mod transplant_bind;
pub mod validate;
mod voxel;

pub use auto::{AutoError, AutoOutput, AutoSettings, Method, auto_weights};
pub use bind::{BindPlan, plan_bind, unbind};
pub use ops::Weights;
pub use rigid::{Degenerate, JointKind, RigidOptions, RigidOutput, RigidPart, RigidPivot, RigidTarget, flood_fill, rigid_parts, rigid_rig};
pub use rigcheck::{BoneIssue, BoneIssueEntry, MeshIssue, RigReport, check_rig};
pub use topology::Topology;
pub use validate::{SkinCheck, check_skin};

use bw_core::{Category, FidelityReport};

/// One report line produced by a skinning operation.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub category: Category,
    pub code: &'static str,
    pub message: String,
}

impl Note {
    pub fn new(category: Category, code: &'static str, message: impl Into<String>) -> Self {
        Self { category, code, message: message.into() }
    }

    pub fn add_to(&self, r: &mut FidelityReport) {
        let m = self.message.clone();
        match self.category {
            Category::Read => r.read(self.code, m),
            Category::Converted => r.converted(self.code, m),
            Category::Approximated => r.approximated(self.code, m),
            Category::Dropped => r.dropped(self.code, m),
            Category::Warning => r.warning(self.code, m),
            Category::Error => r.error(self.code, m),
        }
    }
}

#[cfg(test)]
mod rigcheck_tests;
#[cfg(test)]
mod sculpt_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod soft_tissue_tests;
#[cfg(test)]
mod pelvic_tests;
#[cfg(test)]
mod pelvic_bones_tests;
