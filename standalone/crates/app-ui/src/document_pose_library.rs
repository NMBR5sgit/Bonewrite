//! Pose library (roadmap feature 4): named poses of the whole skeleton,
//! stored in the project (`rig.pose_library`), captured from the pose mode's
//! FK pose and reapplied with a blend. Every action is one undo step.

use crate::document::Document;
use bw_core::Cmd;
use bw_ir::IrLibraryPose;
use bw_rig_engine::ScenePose;

impl Document {
    pub fn library_pose(&self, id: u32) -> Option<&IrLibraryPose> {
        self.scene.rig.pose_library.iter().find(|p| p.id == id)
    }

    /// Add or replace a library pose (matched by id).
    pub fn set_library_pose(&mut self, p: IrLibraryPose) -> Result<(), String> {
        self.run(Cmd::SetLibraryPose { id: p.id, pose: Some(p), index: None })
    }

    pub fn remove_library_pose(&mut self, id: u32) -> Result<(), String> {
        self.run(Cmd::SetLibraryPose { id, pose: None, index: None })
    }

    /// Save the FK pose `fk` as a new library pose named `name`: every bone
    /// of every skeleton is stored at its current local transform. Returns
    /// the new pose's id.
    pub fn save_pose(&mut self, name: &str, fk: &ScenePose) -> Result<u32, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("pose name is empty".into());
        }
        if self.scene.rig.pose_library.iter().any(|p| p.name == name) {
            return Err(format!("a pose is already named '{name}'"));
        }
        let mut bones = Vec::new();
        for (si, sk) in self.scene.skeletons.iter().enumerate() {
            let Some(pose) = fk.skeletons.get(si) else { continue };
            for (bi, b) in sk.bones.iter().enumerate() {
                let Some(local) = pose.locals.get(bi) else { continue };
                bones.push(bw_ir::LibraryBonePose { skeleton: sk.id, bone: b.id, pose: *local });
            }
        }
        let id = self.scene.rig.next_library_pose_id();
        self.set_library_pose(IrLibraryPose { id, name: name.into(), bones })?;
        Ok(id)
    }
}