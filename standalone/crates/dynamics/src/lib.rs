//! Bonewrite secondary motion (ADR-0078): the only part of Bonewrite with
//! state over time. `bw_rig_engine` stays stateless; this crate runs on top
//! of the poses it evaluates.
//!
//! Every solver advances in fixed steps of [`STEP`] (1/240 s), whatever the
//! playback or bake rate: the state shown at time t is the state after
//! `floor(t·240)` steps, and the target pose is sampled at every step, so
//! 24, 30, 60 and 120 fps give the same motion. Single-threaded, fixed
//! order: the same scene, clip and settings give bit-identical results.

mod bake;
mod spring;

/// True when `scene` has secondary motion settings an export must bake:
/// spring constraints or pose drivers.
pub fn has_dynamics(scene: &bw_ir::IrScene) -> bool {
    scene.rig.constraints.iter().any(|c| c.kind.is_dynamic()) || !scene.rig.pose_drivers.is_empty()
}

pub use bake::{DriverBake, SpringBake, animated_pose, bake_pose_drivers, bake_pose_drivers_clip, bake_springs, bake_springs_clip, is_loop, key_times, strip_springs};
pub use spring::{MAX_CATCH_UP, MAX_OMEGA, MAX_PRE_ROLL, PRE_ROLL, STEP, STEPS_PER_SECOND, SpringParams, SpringSim};

#[cfg(test)]
mod tests;
