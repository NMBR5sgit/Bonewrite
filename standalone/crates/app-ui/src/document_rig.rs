//! Rig editing on the [`Document`] (spec §6.2.2–§6.2.4): multi-selection,
//! bone tools, bone properties, constraints, attributes, selection sets,
//! symmetry and skeleton files. Every edit is one undo step, and nothing
//! here depends on the UI.

use crate::document::{BoneRef, Document, Selection};
use bw_core::rig_tools::{self, ToolOutput};
use bw_core::{BoneProps, Cmd, CmdError, FidelityReport};
use bw_ir::{BoneKey, IrAttribute, IrConstraint, IrSkeleton, SelectionSet, SkeletonId, SymmetrySettings, Target};
use std::collections::BTreeMap;
use std::path::Path;

fn msg(e: CmdError) -> String {
    format!("{}: {}", e.code, e.message)
}

impl Document {
    pub fn bone_key(&self, b: BoneRef) -> Option<BoneKey> {
        let sk = self.scene.skeletons.get(b.skeleton)?;
        Some(BoneKey { skeleton: sk.id, bone: sk.bones.get(b.bone)?.id })
    }

    pub fn bone_ref(&self, k: BoneKey) -> Option<BoneRef> {
        let s = self.scene.skeletons.iter().position(|s| s.id == k.skeleton)?;
        Some(BoneRef { skeleton: s, bone: self.scene.skeletons[s].index_of(k.bone)? })
    }

    pub(crate) fn active_key(&self) -> Option<BoneKey> {
        self.selected_bone().and_then(|b| self.bone_key(b))
    }

    /// Every selected bone, the active one first.
    pub fn selected_bones(&self) -> Vec<BoneRef> {
        let mut out: Vec<BoneRef> = self.selected_bone().into_iter().collect();
        for b in self.multi.iter().filter_map(|k| self.bone_ref(*k)) {
            if !out.contains(&b) {
                out.push(b);
            }
        }
        out
    }

    /// Selected bones of the active bone's skeleton, as bone ids.
    pub fn selected_in_active_skeleton(&self) -> Option<(SkeletonId, Vec<u32>)> {
        let active = self.active_key()?;
        let ids = self.selected_bones().iter().filter_map(|b| self.bone_key(*b)).filter(|k| k.skeleton == active.skeleton).map(|k| k.bone).collect();
        Some((active.skeleton, ids))
    }

    /// Click on a bone. `toggle` (Ctrl+click) adds it to or removes it
    /// from the selection; otherwise it becomes the only selected bone.
    pub fn click_bone(&mut self, b: BoneRef, toggle: bool) {
        let Some(key) = self.bone_key(b) else { return };
        if !toggle || self.selected_bone().is_none() {
            self.multi.clear();
            self.selection = Some(Selection::Bone(b));
            return;
        }
        if self.selected_bone() == Some(b) {
            self.selection = None;
            self.fix_selection(None); // promotes the next selected bone
        } else if let Some(i) = self.multi.iter().position(|k| *k == key) {
            self.multi.remove(i);
        } else {
            self.multi.push(key);
        }
    }

    /// Select exactly these bones (first = active).
    pub fn select_keys(&mut self, keys: &[BoneKey]) {
        let mut refs = keys.iter().filter_map(|k| self.bone_ref(*k));
        self.selection = refs.next().map(Selection::Bone);
        let active = self.active_key();
        self.multi = keys.iter().copied().filter(|k| Some(*k) != active && self.bone_ref(*k).is_some()).collect();
    }

    /// Run `f` as one undo step. Inside an open transaction (an inspector
    /// drag) it simply joins it; otherwise a failure rolls back every
    /// command `f` applied.
    pub fn group(&mut self, label: &str, f: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        if self.history.transaction_open() {
            return f(self);
        }
        self.history.begin(label).map_err(msg)?;
        match f(self) {
            Ok(()) => self.history.commit().map_err(msg),
            Err(m) => {
                let active = self.active_key();
                let _ = self.history.rollback(&mut self.scene);
                self.fix_selection(active);
                Err(m)
            }
        }
    }

    /// Move the bones that follow `bone` (linked mirror partner, radial
    /// copies) to match it.
    pub(crate) fn follow_linked(&mut self, skeleton: SkeletonId, bone: u32) -> Result<(), String> {
        match rig_tools::linked_edits(&self.scene, skeleton, bone).map_err(msg)? {
            Some(out) => self.run(out.cmd),
            None => Ok(()),
        }
    }

    /// Apply a tool's output as one undo step, then let the bones linked
    /// to each of `moved` follow. Created bones become the selection; the
    /// tool's notes are kept in [`Document::notes`].
    pub fn apply_tool(&mut self, out: Result<ToolOutput, CmdError>, moved: &[BoneKey]) -> Result<(), String> {
        let out = out.map_err(msg)?;
        let label = out.cmd.label();
        let skeleton = match &out.cmd {
            Cmd::Batch { cmds, .. } => cmds.iter().find_map(|c| match c {
                Cmd::AddBone { skeleton, .. } => Some(*skeleton),
                _ => None,
            }),
            _ => None,
        };
        let ToolOutput { cmd, created, notes } = out;
        self.group(&label, |d| {
            d.run(cmd)?;
            for k in moved {
                if d.bone_ref(*k).is_some() {
                    d.follow_linked(k.skeleton, k.bone)?;
                }
            }
            Ok(())
        })?;
        self.notes = notes;
        if let Some(skeleton) = skeleton
            && !created.is_empty()
        {
            let keys: Vec<BoneKey> = created.iter().map(|&bone| BoneKey { skeleton, bone }).collect();
            self.select_keys(&keys);
        }
        Ok(())
    }

    /// Delete every selected bone (all skeletons) as one undo step.
    pub fn delete_selected_bones(&mut self) -> Result<usize, String> {
        let mut by_skeleton: BTreeMap<SkeletonId, Vec<u32>> = BTreeMap::new();
        for k in self.selected_bones().iter().filter_map(|b| self.bone_key(*b)) {
            by_skeleton.entry(k.skeleton).or_default().push(k.bone);
        }
        let n = by_skeleton.values().map(Vec::len).sum();
        if n == 0 {
            return Ok(0);
        }
        let mut notes = Vec::new();
        self.group("delete bones", |d| {
            for (sk, bones) in &by_skeleton {
                let out = rig_tools::delete_bones(&d.scene, *sk, bones).map_err(msg)?;
                notes.extend(out.notes);
                d.run(out.cmd)?;
            }
            Ok(())
        })?;
        self.selection = None;
        self.multi.clear();
        self.notes = notes;
        Ok(n)
    }

    /// Edit the properties of several bones at once (batch edit).
    pub fn edit_props(&mut self, bones: &[BoneRef], f: impl Fn(&mut BoneProps)) -> Result<(), String> {
        let mut cmds = Vec::new();
        for b in bones {
            let (Some(k), Some(bone)) = (self.bone_key(*b), self.bone(*b)) else { continue };
            let mut p = BoneProps::of(bone);
            let before = p.clone();
            f(&mut p);
            if p != before {
                cmds.push(Cmd::SetBoneProps { skeleton: k.skeleton, bone_id: k.bone, props: p });
            }
        }
        if cmds.is_empty() {
            return Ok(());
        }
        self.run(Cmd::Batch { label: "bone properties".into(), cmds })
    }

    /// A new skeleton with one root bone `root` (0 → +Y × `length`),
    /// selected.
    pub fn new_skeleton(&mut self, name: &str, length: f64) -> Result<SkeletonId, String> {
        let id = self.scene.skeletons.iter().map(|s| s.id + 1).max().unwrap_or(0);
        let skeleton = IrSkeleton { id, name: name.into(), bones: Vec::new(), root_count: 0 };
        let mut created = Vec::new();
        self.group("new skeleton", |d| {
            d.run(Cmd::AddSkeleton { skeleton })?;
            let out = rig_tools::add_bone(&d.scene, id, None, "root", [0.0; 3], [0.0, length, 0.0]).map_err(msg)?;
            created = out.created;
            d.run(out.cmd)
        })?;
        let keys: Vec<BoneKey> = created.iter().map(|&bone| BoneKey { skeleton: id, bone }).collect();
        self.select_keys(&keys);
        Ok(id)
    }

    // ------------------------------------------------------------ constraints

    /// Add a constraint of `type_name` to the active bone. The target is
    /// the second selected bone when there is one.
    pub fn add_constraint(&mut self, type_name: &str) -> Result<u32, String> {
        let owner = self.active_key().ok_or("select the bone that owns the constraint")?;
        let target = self.selected_bones().get(1).and_then(|b| self.bone_key(*b)).map(Target::bone);
        let out = rig_tools::new_constraint(&self.scene, owner, type_name, target).map_err(msg)?;
        let id = self.scene.rig.next_constraint_id();
        self.run(out.cmd)?;
        Ok(id)
    }

    /// Add a rig component (roadmap feature 10: wheel, piston, hinge,
    /// look_at) to the active bone; the drive/target source is the second
    /// selected bone when there is one. Returns the first constraint's id.
    pub fn add_component(&mut self, component: &str) -> Result<u32, String> {
        let owner = self.active_key().ok_or("select the bone that owns the component")?;
        let target = self.selected_bones().get(1).and_then(|b| self.bone_key(*b)).map(Target::bone);
        let out = rig_tools::new_component(&self.scene, owner, component, target).map_err(msg)?;
        let id = self.scene.rig.next_constraint_id();
        self.run(out.cmd)?;
        Ok(id)
    }

    /// Add a bone-chain rig component (roadmap feature 11: leg, arm, spine,
    /// tail, wing, tentacle, finger, jaw, neck, ear) continuing the active
    /// bone. `count` overrides the preset's segment count. One undo step;
    /// returns the created bone ids.
    pub fn add_rig_component(&mut self, component: &str, count: Option<u32>) -> Result<Vec<u32>, String> {
        let key = self.active_key().ok_or("select the bone the component continues")?;
        let out = rig_tools::add_rig_component(&self.scene, key.skeleton, key.bone, component, count).map_err(msg)?;
        let created = out.created.clone();
        self.apply_tool(Ok(out), &[])?;
        Ok(created)
    }

    pub fn set_constraint(&mut self, c: IrConstraint) -> Result<(), String> {
        if self.scene.rig.constraint(c.id) == Some(&c) {
            return Ok(());
        }
        self.run(Cmd::SetConstraint { constraint: c })
    }

    /// Set (`Some(blend)`) or clear (`None`) a two-bone chain's IK/FK blend
    /// (roadmap feature 2). `upper` is the chain root, `lower` the tip.
    pub fn set_ik_fk(&mut self, upper: BoneKey, lower: BoneKey, blend: Option<f32>) -> Result<(), String> {
        self.run(Cmd::SetIkFk { upper, lower, blend })
    }

    /// Set (`Some`) or clear (`None`) a two-bone chain's stretch-to-length
    /// (roadmap feature 14).
    pub fn set_stretch(&mut self, upper: BoneKey, lower: BoneKey, stretch: Option<bw_ir::IrStretch>) -> Result<(), String> {
        self.run(Cmd::SetStretch { upper, lower, stretch })
    }

    pub fn remove_constraint(&mut self, id: u32) -> Result<(), String> {
        self.run(Cmd::RemoveConstraint { id })
    }

    /// Move a constraint `delta` places in the evaluation order.
    pub fn move_constraint(&mut self, id: u32, delta: isize) -> Result<(), String> {
        let list = &self.scene.rig.constraints;
        let i = list.iter().position(|c| c.id == id).ok_or("no such constraint")?;
        let j = i.saturating_add_signed(delta).min(list.len() - 1);
        if i == j {
            return Ok(());
        }
        let c = list[i].clone();
        self.run(Cmd::Batch { label: "reorder constraint".into(), cmds: vec![Cmd::RemoveConstraint { id }, Cmd::AddConstraint { constraint: c, index: Some(j) }] })
    }

    // ------------------------------------------------------------ attributes

    pub fn add_attribute(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("attribute name is empty".into());
        }
        let a = IrAttribute { name: name.into(), value: 0.0, default: 0.0, range: Some(bw_ir::Range { min: 0.0, max: 1.0 }) };
        self.run(Cmd::SetAttribute { name: name.into(), attribute: Some(a), index: None })
    }

    pub fn set_attribute(&mut self, a: IrAttribute) -> Result<(), String> {
        if self.scene.rig.attribute(&a.name) == Some(&a) {
            return Ok(());
        }
        self.run(Cmd::SetAttribute { name: a.name.clone(), attribute: Some(a), index: None })
    }

    pub fn remove_attribute(&mut self, name: &str) -> Result<(), String> {
        self.run(Cmd::SetAttribute { name: name.into(), attribute: None, index: None })
    }

    // ------------------------------------------------------------ selection sets

    /// Store the current bone selection as a named set (replacing a set
    /// of the same name).
    pub fn save_selection_set(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("selection set name is empty".into());
        }
        let bones: Vec<BoneKey> = self.selected_bones().iter().filter_map(|b| self.bone_key(*b)).collect();
        if bones.is_empty() {
            return Err("select bones first".into());
        }
        self.run(Cmd::SetSelectionSet { name: name.into(), set: Some(SelectionSet { name: name.into(), bones }), index: None })
    }

    pub fn select_set(&mut self, name: &str) -> bool {
        let Some(set) = self.scene.rig.selection_sets.iter().find(|s| s.name == name) else { return false };
        let keys = set.bones.clone();
        self.select_keys(&keys);
        true
    }

    pub fn remove_selection_set(&mut self, name: &str) -> Result<(), String> {
        self.run(Cmd::SetSelectionSet { name: name.into(), set: None, index: None })
    }

    /// Add the selected bones to an existing collection (roadmap feature
    /// 15); bones already in the set are kept as they are.
    pub fn add_selection_to_set(&mut self, name: &str) -> Result<(), String> {
        let Some(set) = self.scene.rig.selection_sets.iter().find(|s| s.name == name).cloned() else {
            return Err(format!("no collection '{name}'"));
        };
        let mut bones = set.bones;
        let mut added = 0;
        for b in self.selected_bones() {
            if let Some(k) = self.bone_key(b)
                && !bones.contains(&k)
            {
                bones.push(k);
                added += 1;
            }
        }
        if added == 0 {
            return Err("the selection adds no new bones".into());
        }
        self.run(Cmd::SetSelectionSet { name: name.into(), set: Some(SelectionSet { name: name.into(), bones }), index: None })
    }

    /// Rename a collection (roadmap feature 15), keeping its bones; one
    /// undo step.
    pub fn rename_selection_set(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim();
        if new.is_empty() {
            return Err("collection name is empty".into());
        }
        let Some(set) = self.scene.rig.selection_sets.iter().find(|s| s.name == old).cloned() else {
            return Err(format!("no collection '{old}'"));
        };
        if self.scene.rig.selection_sets.iter().any(|s| s.name == new) {
            return Err(format!("a collection named '{new}' already exists"));
        }
        let renamed = SelectionSet { name: new.into(), bones: set.bones };
        let old = old.to_string();
        self.group("rename collection", |doc| {
            doc.run(Cmd::SetSelectionSet { name: old.clone(), set: None, index: None })?;
            doc.run(Cmd::SetSelectionSet { name: new.into(), set: Some(renamed), index: None })?;
            Ok(())
        })
    }

    pub fn set_symmetry(&mut self, settings: SymmetrySettings) -> Result<(), String> {
        if self.scene.rig.symmetry == settings {
            return Ok(());
        }
        self.run(Cmd::SetSymmetry { settings })
    }

    // ------------------------------------------------------------ skeleton files

    /// Write skeleton `index` and its rig data to a `.bwskel` file.
    pub fn save_skeleton_file(&mut self, index: usize, path: &Path) -> Result<(), String> {
        let id = self.scene.skeletons.get(index).ok_or("no such skeleton")?.id;
        let (bytes, report) = crate::fit_skeleton::save_skeleton_bytes(&self.scene, id)?;
        std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        self.reports.push(report);
        Ok(())
    }

    /// Add the skeleton in a `.bwskel` file to the scene (one undo step).
    pub fn load_skeleton_file(&mut self, path: &Path) -> Result<FidelityReport, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (cmd, report) = bw_project::load_skeleton(&self.scene, &bytes).map_err(|e| e.to_string())?;
        self.run(cmd)?;
        self.reports.push(report.clone());
        Ok(report)
    }
}

// Connecting and naming a hand-made rig (ADR-0085).
impl Document {
    /// Hang `child` from `parent` (`None`: make it a root) without moving
    /// it: its world rest and bind stay, the bones are reordered parents
    /// first and the skins follow. One undo step.
    pub fn set_bone_parent(&mut self, child: BoneRef, parent: Option<BoneRef>) -> Result<(), String> {
        let c = self.bone_key(child).ok_or("no such bone")?;
        let name = |d: &Self, b: BoneRef| d.bone(b).map_or_else(String::new, |b| b.name.clone());
        let cname = name(self, child);
        let p = match parent {
            None => None,
            Some(p) => {
                let k = self.bone_key(p).ok_or("no such parent bone")?;
                if k.skeleton != c.skeleton {
                    return Err(format!("'{}' is in another skeleton; a bone can only hang from a bone of its own skeleton", name(self, p)));
                }
                if k == c {
                    return Err(format!("'{cname}' cannot hang from itself"));
                }
                let sk = self.scene.skeleton(c.skeleton).ok_or("no such skeleton")?;
                if bw_core::ops::is_descendant(sk, child.bone, p.bone) {
                    return Err(format!("'{}' hangs below '{cname}', so '{cname}' cannot hang from it. Connect '{}' somewhere else first", name(self, p), name(self, p)));
                }
                Some(k.bone)
            }
        };
        let current = self.bone(child).and_then(|b| usize::try_from(b.parent_index).ok());
        if current.map(|i| BoneRef { skeleton: child.skeleton, bone: i }) == parent {
            return Ok(());
        }
        self.group(&format!("set parent of {cname}"), |d| d.run(Cmd::ReparentBone { skeleton: c.skeleton, bone_id: c.bone, new_parent: p, keep_world: true }))
    }

    /// The bone of skeleton `skeleton` (index) carrying humanoid name `h`.
    pub fn humanoid_bone(&self, skeleton: usize, h: &str) -> Option<BoneRef> {
        let sk = self.scene.skeletons.get(skeleton)?;
        sk.bones.iter().position(|b| b.standard_map.get("humanoid").is_some_and(|x| x == h)).map(|bone| BoneRef { skeleton, bone })
    }

    /// Give `b` the humanoid name `h` (`None`: remove it). A name is on at
    /// most one bone per skeleton: a bone that carried `h` loses it in the
    /// same undo step. `h` must be a VRM 1.0 humanoid bone name.
    pub fn set_humanoid(&mut self, b: BoneRef, h: Option<&str>) -> Result<(), String> {
        if let Some(h) = h
            && !bw_rig_engine::humanoid_map::VRM_HUMANOID_BONES.contains(&h)
        {
            return Err(format!("'{h}' is not a VRM humanoid bone name"));
        }
        let k = self.bone_key(b).ok_or("no such bone")?;
        let bone = self.bone(b).ok_or("no such bone")?;
        if bone.standard_map.get("humanoid").map(String::as_str) == h {
            return Ok(());
        }
        let mut cmds = Vec::new();
        if let Some(h) = h
            && let Some(other) = self.humanoid_bone(b.skeleton, h)
            && other != b
        {
            let o = self.bone(other).ok_or("no such bone")?;
            let mut p = BoneProps::of(o);
            p.standard_map.remove("humanoid");
            cmds.push(Cmd::SetBoneProps { skeleton: k.skeleton, bone_id: o.id, props: p });
        }
        let mut p = BoneProps::of(bone);
        match h {
            Some(h) => p.standard_map.insert("humanoid".into(), h.into()),
            None => p.standard_map.remove("humanoid"),
        };
        cmds.push(Cmd::SetBoneProps { skeleton: k.skeleton, bone_id: k.bone, props: p });
        let label = match h {
            Some(h) => format!("humanoid {h} on {}", bone.name),
            None => format!("clear humanoid of {}", bone.name),
        };
        self.group(&label, |d| cmds.into_iter().try_for_each(|c| d.run(c)))
    }
}