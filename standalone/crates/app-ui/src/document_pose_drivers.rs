//! Pose drivers (ADR-0078 slice 2): corrective blend shapes driven by a
//! bone's rotation. Every action is one undo step.

use crate::document::Document;
use bw_core::Cmd;
use bw_ir::{BoneKey, DriverPose, IrPoseDriver, MorphBinding, PoseDriverMode};
use bw_math::Quat;
use bw_rig_engine::ScenePose;
use bw_rig_engine::corrective::{automatic_corrective, bind_deltas};
use bw_rig_engine::pose_driver::{relative_rotation, rotation_distance};

/// Where a new corrective shape comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum CorrectiveSource {
    /// The volume-keeping DQS result minus LBS, smoothed with this many
    /// Taubin passes.
    Automatic { smoothing: usize },
    /// A wanted posed (skeleton-space) shape, one point per vertex: a
    /// captured deformation or a sculpt.
    Target(Vec<[f32; 3]>),
}

/// What [`Document::add_corrective`] made.
#[derive(Debug, Clone, PartialEq)]
pub struct CorrectiveAdded {
    pub shape: String,
    pub pose: usize,
    /// Vertices the shape moves.
    pub moved: usize,
}

/// Poses closer than this (radians) to the rest pose or to each other
/// cannot be told apart.
pub const MIN_POSE_DISTANCE: f64 = 1e-3;

impl Document {
    pub fn pose_driver(&self, id: u32) -> Option<&IrPoseDriver> {
        self.scene.rig.pose_drivers.iter().find(|d| d.id == id)
    }

    /// Add or replace a pose driver (matched by id).
    pub fn set_pose_driver(&mut self, d: IrPoseDriver) -> Result<(), String> {
        self.run(Cmd::SetPoseDriver { id: d.id, driver: Some(d), index: None })
    }

    pub fn remove_pose_driver(&mut self, id: u32) -> Result<(), String> {
        self.run(Cmd::SetPoseDriver { id, driver: None, index: None })
    }

    /// A new driver on `bone` without poses, named after the bone.
    pub fn add_pose_driver(&mut self, bone: BoneKey) -> Result<u32, String> {
        let bone_name = self.scene.skeleton(bone.skeleton).and_then(|s| s.index_of(bone.bone).map(|i| s.bones[i].name.clone())).ok_or("the bone does not exist")?;
        let taken = |n: &str| self.scene.rig.pose_drivers.iter().any(|d| d.name == n);
        let mut name = format!("{bone_name}_driver");
        while taken(&name) {
            name = bw_core::rig_tools::next_in_sequence(&name);
        }
        let id = self.scene.rig.next_pose_driver_id();
        self.set_pose_driver(IrPoseDriver { id, name, bone, enabled: true, mode: PoseDriverMode::Rotation, radius: None, poses: Vec::new() })?;
        Ok(id)
    }

    /// Add a pose at `rotation` (the bone's local rotation relative to its
    /// rest) to driver `id`, with no shapes yet. Returns the pose index.
    pub fn add_driver_pose(&mut self, id: u32, rotation: Quat) -> Result<usize, String> {
        let mut d = self.pose_driver(id).cloned().ok_or("the pose driver does not exist")?;
        check_new_pose(&d, rotation)?;
        d.poses.push(DriverPose { rotation, morphs: Vec::new(), bones: Vec::new() });
        let n = d.poses.len() - 1;
        self.set_pose_driver(d)?;
        Ok(n)
    }

    /// Make a corrective blend shape on mesh `mesh` for the current pose
    /// (`pose`, with the clip and expression weights `base` before drivers)
    /// and drive it from driver `id`: the bone's rotation becomes a driver
    /// pose (or reuses one already there) that sets the new shape to 1.
    /// One undo step. The deltas are measured against the weights the
    /// drivers give after the change, so the result in this pose is the
    /// wanted shape.
    pub fn add_corrective(&mut self, id: u32, mesh: u32, pose: &ScenePose, base: Option<&[Vec<f32>]>, source: CorrectiveSource) -> Result<CorrectiveAdded, String> {
        let d = self.pose_driver(id).cloned().ok_or("the pose driver does not exist")?;
        let mi = self.scene.meshes.iter().position(|m| m.id == mesh).ok_or("the mesh does not exist")?;
        if self.scene.meshes[mi].skin.as_ref().map(|s| s.skeleton) != Some(d.bone.skeleton) {
            return Err("the mesh is not skinned to the driver's skeleton".into());
        }
        let si = self.scene.skeletons.iter().position(|s| s.id == d.bone.skeleton).ok_or("the driver's skeleton does not exist")?;
        let bi = self.scene.skeletons[si].index_of(d.bone.bone).ok_or("the driver's bone does not exist")?;
        let rest = self.scene.skeletons[si].bones[bi].rest_local.r;
        let local = pose.skeletons.get(si).and_then(|p| p.locals.get(bi)).map_or(rest, |t| t.r);
        let rotation = relative_rotation(rest, local);
        let space = |q| bw_rig_engine::pose_driver::driver_space(d.mode, q);
        let existing = d.poses.iter().position(|p| rotation_distance(space(p.rotation), space(rotation)) < MIN_POSE_DISTANCE);
        if existing.is_none() {
            check_new_pose(&d, rotation)?;
        }
        let shapes = &self.scene.meshes[mi].blend_shapes;
        let pose_no = existing.unwrap_or(d.poses.len());
        let mut shape = format!("{}_pose{}_fix", d.name, pose_no + 1);
        while shapes.iter().any(|b| b.name == shape) {
            shape = bw_core::rig_tools::next_in_sequence(&shape);
        }
        let label = format!("Add corrective '{shape}'");
        let mut moved = 0;
        self.group(&label, |doc| {
            let n = doc.scene.meshes[mi].positions.len();
            let mut m = doc.scene.meshes[mi].clone();
            let k = m.blend_shapes.len();
            m.blend_shapes.push(bw_ir::IrBlendShape { name: shape.clone(), position_deltas: vec![[0.0; 3]; n], normal_deltas: None, default_weight: 0.0 });
            doc.run(Cmd::ReplaceMesh { mesh: m })?;
            let mut d = d.clone();
            if existing.is_none() {
                d.poses.push(DriverPose { rotation, morphs: Vec::new(), bones: Vec::new() });
            }
            set_binding(&mut d.poses[pose_no].morphs, mesh, &shape, 1.0);
            doc.set_pose_driver(d)?;
            // The weights after the change; the new shape's own weight is
            // what scales the deltas, the rest is the base deformation.
            let mut w = bw_rig_engine::full_weights(&doc.scene, base);
            bw_rig_engine::apply_pose_drivers(&doc.scene, pose, &mut w);
            let own = w[mi][k];
            if own < 1e-3 {
                return Err("the driver gives the new shape no weight in this pose".into());
            }
            w[mi][k] = 0.0;
            let deltas = match &source {
                CorrectiveSource::Automatic { smoothing } => automatic_corrective(&doc.scene, mi, pose, Some(&w[mi]), *smoothing),
                CorrectiveSource::Target(t) => bind_deltas(&doc.scene, mi, pose, Some(&w[mi]), t),
            }
            .map_err(|e| e.to_string())?;
            let deltas: Vec<[f32; 3]> = deltas.into_iter().map(|v| v.map(|x| x / own)).collect();
            moved = deltas.iter().filter(|v| **v != [0.0; 3]).count();
            if moved == 0 {
                return Err("nothing to correct in this pose: LBS already gives that shape".into());
            }
            let mut m = doc.scene.meshes[mi].clone();
            m.blend_shapes[k].position_deltas = deltas;
            doc.run(Cmd::ReplaceMesh { mesh: m })
        })?;
        Ok(CorrectiveAdded { shape, pose: pose_no, moved })
    }

    /// Set the weight of `shape` on `mesh` at pose `pose` of driver `id`
    /// (0 removes the binding).
    pub fn set_driver_pose_weight(&mut self, id: u32, pose: usize, mesh: u32, shape: &str, weight: f32) -> Result<(), String> {
        let mut d = self.pose_driver(id).cloned().ok_or("the pose driver does not exist")?;
        let p = d.poses.get_mut(pose).ok_or("the pose does not exist")?;
        set_binding(&mut p.morphs, mesh, shape, weight);
        self.set_pose_driver(d)
    }
}

/// Refuse a pose the driver could not tell from the rest pose or an
/// existing one.
pub(crate) fn check_new_pose(d: &IrPoseDriver, rotation: Quat) -> Result<(), String> {
    let q = bw_math::quat_normalize(rotation).ok_or("the rotation is not valid")?;
    let space = |q| bw_rig_engine::pose_driver::driver_space(d.mode, q);
    if rotation_distance(space(q), bw_math::QUAT_IDENTITY) < MIN_POSE_DISTANCE {
        return Err("the bone is at its rest pose: rotate it first (in Pose mode)".into());
    }
    if let Some(i) = d.poses.iter().position(|p| rotation_distance(space(p.rotation), space(q)) < MIN_POSE_DISTANCE) {
        return Err(format!("pose {} already holds this rotation", i + 1));
    }
    if d.poses.len() >= bw_ir::MAX_DRIVER_POSES {
        return Err(format!("a driver holds at most {} poses", bw_ir::MAX_DRIVER_POSES));
    }
    Ok(())
}

/// Set (or with weight 0 remove) the binding of `shape` on `mesh`.
pub(crate) fn set_binding(morphs: &mut Vec<MorphBinding>, mesh: u32, shape: &str, weight: f32) {
    morphs.retain(|m| !(m.mesh == mesh && m.shape == shape));
    if weight != 0.0 {
        morphs.push(MorphBinding { mesh, shape: shape.into(), weight });
    }
}
