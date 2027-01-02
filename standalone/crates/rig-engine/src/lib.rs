//! Bonewrite rigging engine (spec §9.2 layer 3): pose evaluation, morph
//! targets and CPU linear-blend skinning (ADR-0007), in the skinning space of
//! ADR-0012:
//!
//! `v_world = NodeWorld · Σ_b w_b · PoseWorld_b · IBM_b · v`
//!
//! The renderer draws deformed vertices in skeleton space and uses the
//! carrying node's world matrix as the model matrix.
//!
//! Every function is deterministic: fixed iteration and summation order, no
//! time. Skinning of large meshes is split over threads in fixed contiguous
//! vertex chunks, each vertex computed by the same code and written by one
//! thread, so the output is bit-identical for any thread count (ADR-0040;
//! `BONEWRITE_THREADS=1` forces sequential). The engine never edits the scene. Weights are
//! normalised for evaluation only, and anything unusual (unweighted vertices,
//! renormalised sets, invalid influences) is counted in [`SkinStats`] so the
//! UI can report it.

pub mod clip;
pub mod nla;
mod constraints;
pub mod corrective;
pub mod expression;
pub mod face_capture;
pub mod foot_lock;
pub mod humanoid_map;
pub mod lip_sync;
pub mod motion;
pub mod pose_driver;
mod par;
mod pose;
pub mod retarget;
pub mod retarget_quality;
pub mod ribcage;
mod skin;
pub mod transplant;

pub use clip::{AUTO_MOTIONS, BakeSettings, BakedMotion, ClipSample, animate_scene, auto_motion, bake_motion, put_clip, retime_clip, sample_clip, slice_clip, smooth_clip};
pub use nla::{bake_nla, blend_clips, nla_end, sample_nla};
pub use constraints::{ConstraintStats, Problem, apply_constraints, path_point, read_channel, skeleton_node_world, solve_two_bone, write_channel};
pub use foot_lock::{Effector, FootLockOptions, FootLockReport, lock_contacts};
pub use humanoid_map::{HumanoidAssignment, VRM_REQUIRED_BONES, assign_vrm_humanoid, vrm_humanoid_map};
pub use pose::{Pose, ScenePose, node_world_matrices};
pub use pose_driver::{apply_driver_bones, apply_pose_drivers, full_weights};
pub use retarget::{
    BoneMap, IgnoreReason, MapRule, Resampled, RetargetError, RetargetOptions, RetargetReport, Retargeted, SourceRest, animated_skeleton, auto_map, resample_clip, retarget_clip,
};
pub use retarget_quality::{QualityCode, QualityIssue, QualityReport, check_retarget_quality};
pub use skin::{Palette, SkinCache, SkinMethod, SkinStats, apply_morphs, palette};
pub use transplant::{
    CONFORM_JOINTS, ConformReport, align_bone_axes, humanoid_of, mirror_limb_roots, cap_helper_lengths, centre_limb_joints, conform_to_points, guide_joints, reframe_clip, MuscleKind, SceneClipFate, TransplantError, TransplantOptions, Transplanted, classify_bone, conform_to_rig, copy_clip, fit_skeleton, prune_rig_refs, source_deform_skeleton, source_skin_surface, SkinSurface, unmirror_clip, unmirror_frames,
    rebind_ibms, scene_mesh_bounds, snap_feet_to_mesh, snap_feet_facing, target_facing, Facing, orient_hands_to_mesh, HandTwist, transplant_scene,
};

/// Deform one mesh of `scene` with `pose`: morph targets first, then skinning.
/// Writes skeleton-space positions and normals into `out`, resizing it.
/// Meshes without a skin come back morphed only. Returns the skin's
/// stats, if the mesh has a skin.
pub fn deform_mesh(
    scene: &bw_ir::IrScene,
    mesh_index: usize,
    pose: &ScenePose,
    morph_weights: Option<&[f32]>,
    cache: Option<&SkinCache>,
    out: &mut Deformed,
) -> Option<SkinStats> {
    deform_mesh_with(scene, mesh_index, pose, morph_weights, cache, SkinMethod::Linear, out)
}

/// [`deform_mesh`] with a choice of blending (LBS or DQS preview).
pub fn deform_mesh_with(
    scene: &bw_ir::IrScene,
    mesh_index: usize,
    pose: &ScenePose,
    morph_weights: Option<&[f32]>,
    cache: Option<&SkinCache>,
    method: SkinMethod,
    out: &mut Deformed,
) -> Option<SkinStats> {
    let mesh = scene.meshes.get(mesh_index)?;
    apply_morphs(&mesh.positions, &mesh.blend_shapes, morph_weights, &mut out.morphed);
    let normals: &[[f32; 3]] = &mesh.normals;
    let skin = mesh.skin.as_ref()?;
    let s = scene.skeletons.iter().position(|k| k.id == skin.skeleton)?;
    let sk = &scene.skeletons[s];
    let owned;
    let cache = match cache {
        Some(c) => c,
        None => {
            owned = SkinCache::new(skin, mesh.positions.len(), sk.bones.len());
            &owned
        }
    };
    let world = pose.skeletons.get(s).map_or_else(|| Pose::rest(sk).world(sk), |p| p.world(sk));
    let pal = palette(sk, &world, &skin.inverse_bind_matrices);
    let morphed = std::mem::take(&mut out.morphed);
    match method {
        SkinMethod::Linear => cache.deform(&pal, &morphed, normals, &mut out.positions, &mut out.normals),
        SkinMethod::DualQuaternion => cache.deform_dqs(&pal, &morphed, normals, &mut out.positions, &mut out.normals),
    }
    out.morphed = morphed;
    Some(cache.stats)
}

/// Reusable output buffers for [`deform_mesh`].
#[derive(Debug, Default, Clone)]
pub struct Deformed {
    pub morphed: Vec<[f32; 3]>,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
}

#[cfg(test)]
mod constraint_tests;
#[cfg(test)]
mod corrective_tests;
#[cfg(test)]
mod face_capture_tests;
#[cfg(test)]
mod foot_lock_tests;
#[cfg(test)]
mod lip_sync_tests;
#[cfg(test)]
mod nla_tests;
#[cfg(test)]
mod retarget_quality_tests;
#[cfg(test)]
mod retarget_tests;
#[cfg(test)]
mod ribcage_tests;
#[cfg(test)]
mod tests;
