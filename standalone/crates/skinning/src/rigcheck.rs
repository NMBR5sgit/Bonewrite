//! Scene-wide rig checker (roadmap phase 1, feature 1). One pass over every
//! skeleton and skinned mesh aggregating [`check_skin`], collapse hot spots
//! and the structural problems a rigger fixes before export: deform leaf
//! bones, zero-length bones and collinear (IK-singular) joints.
//!
//! Deterministic and stateless. Bone and mesh lists are ascending.

use crate::bones::bind_segments;
use crate::validate::{SkinCheck, StressSettings, check_skin, collapse_hotspots};
use bw_ir::{IrScene, MeshId};
use bw_math::{cross, dot, length, normalize, sub};

/// A structural problem found on a bone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoneIssue {
    /// Deform bone with no children: engines drop or mis-parent these
    /// (the Blender-to-Unreal hand/foot breakage).
    LeafDeform,
    /// Bone shorter than 1e-6: degenerate for IK and skinning.
    ZeroLength,
    /// Joint where the child's direction is parallel to the parent's:
    /// the two-bone IK solver is singular there.
    CollinearJoint,
}

/// A [`BoneIssue`] with its location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoneIssueEntry {
    pub skeleton: u32,
    pub bone: u32,
    pub code: BoneIssue,
    pub detail: String,
}

/// Per-mesh problems: the weight check plus stress-pose collapse hot spots.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshIssue {
    pub mesh: MeshId,
    pub check: SkinCheck,
    /// `(vertex, bone)` pairs whose triangles collapse under the stress pose.
    pub flips: Vec<(u32, u32)>,
}

/// Full-scene rig report.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RigReport {
    pub skeletons: usize,
    pub bones: usize,
    pub meshes: usize,
    pub bone_issues: Vec<BoneIssueEntry>,
    pub mesh_issues: Vec<MeshIssue>,
}

impl RigReport {
    pub fn is_clean(&self) -> bool {
        self.bone_issues.is_empty()
            && self.mesh_issues.iter().all(|m| m.check.is_clean() && m.flips.is_empty())
    }

    /// One-line summary for the UI status bar.
    pub fn summary(&self) -> String {
        format!(
            "{} skeletons, {} bones, {} meshes, {} bone issues, {} mesh issues",
            self.skeletons,
            self.bones,
            self.meshes,
            self.bone_issues.len(),
            self.mesh_issues.len()
        )
    }
}

const ZERO_LEN: f64 = 1e-6;
const COLLINEAR_CROSS: f64 = 1e-4;

/// Check every skeleton and skinned mesh in `scene`. `limit` is the
/// per-vertex influence limit for [`check_skin`]; `stress` drives the
/// collapse test.
pub fn check_rig(scene: &IrScene, limit: usize, stress: StressSettings) -> RigReport {
    let mut r = RigReport { skeletons: scene.skeletons.len(), meshes: scene.meshes.len(), ..Default::default() };
    for sk in &scene.skeletons {
        r.bones += sk.bones.len();
        check_skeleton(sk, &mut r.bone_issues);
    }
    for m in &scene.meshes {
        let Some(skin) = m.skin.as_ref() else { continue };
        let Some(sk) = scene.skeleton(skin.skeleton) else { continue };
        let check = check_skin(&skin.influences_per_vertex, m.positions.len(), sk, limit);
        let flips = collapse_hotspots(sk, &m.positions, &m.indices, &skin.influences_per_vertex, stress);
        if !check.is_clean() || !flips.is_empty() {
            r.mesh_issues.push(MeshIssue { mesh: m.id, check, flips });
        }
    }
    r
}

fn check_skeleton(sk: &bw_ir::IrSkeleton, out: &mut Vec<BoneIssueEntry>) {
    let segs = bind_segments(sk);
    let mut children: Vec<Vec<u32>> = vec![Vec::new(); sk.bones.len()];
    for (i, b) in sk.bones.iter().enumerate() {
        if b.parent_index >= 0 && (b.parent_index as usize) < sk.bones.len() {
            children[b.parent_index as usize].push(i as u32);
        }
    }
    for (i, b) in sk.bones.iter().enumerate() {
        let i = i as u32;
        if b.deform && children[i as usize].is_empty() {
            out.push(entry(sk.id, i, BoneIssue::LeafDeform, format!("bone '{}' is a deform leaf (no children)", b.name)));
        }
        if b.length < ZERO_LEN {
            out.push(entry(sk.id, i, BoneIssue::ZeroLength, format!("bone '{}' has zero length", b.name)));
        }
        if b.parent_index < 0 {
            continue;
        }
        let p = b.parent_index as usize;
        let (dp, dc) = (dir(&segs[p]), dir(&segs[i as usize]));
        let (Some(u), Some(v)) = (normalize(dp), normalize(dc)) else { continue };
        let cr = cross(u, v);
        if length(cr) < COLLINEAR_CROSS && dot(u, v) > 0.0 {
            out.push(entry(sk.id, i, BoneIssue::CollinearJoint, format!("joint '{}' under '{}' is collinear (IK singular)", b.name, sk.bones[p].name)));
        }
    }
}

fn dir(s: &crate::bones::BoneSeg) -> bw_math::Vec3 {
    sub(s.tail, s.head)
}

fn entry(sk: u32, bone: u32, code: BoneIssue, detail: String) -> BoneIssueEntry {
    BoneIssueEntry { skeleton: sk, bone, code, detail }
}