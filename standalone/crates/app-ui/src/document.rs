//! The open document: scene, undo history, file identity and the last
//! fidelity reports. It doesn't depend on the UI, so it's testable without
//! a window.

use bw_core::naming::{PROJECT_EXTENSION, PROJECT_FORMAT_ID};
use bw_core::{Cmd, FidelityReport, History};
use bw_ir::{IrNode, IrScene, NodeId};
use bw_math::{Trs, quat_from_axis_angle, quat_mul, quat_normalize};
use bw_plugin_host::Registry;
use std::path::{Path, PathBuf};

/// A bone by position: skeleton index in `IrScene::skeletons`, bone index
/// in that skeleton's bone list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoneRef {
    pub skeleton: usize,
    pub bone: usize,
}

/// What the outliner, inspector and viewport act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Selection {
    Bone(BoneRef),
    Node(NodeId),
}

pub struct Document {
    pub scene: IrScene,
    pub history: History,
    /// Where the scene came from (project or imported asset).
    pub source: Option<PathBuf>,
    /// Native project path, once saved or opened as a project.
    pub project_path: Option<PathBuf>,
    /// `History::state_id` at the last save/open (dirty tracking).
    saved_state: u64,
    pub selection: Option<Selection>,
    /// Further selected bones besides the active one (Ctrl+click), by
    /// stable key so they survive bone insertions and deletions.
    pub multi: Vec<bw_ir::BoneKey>,
    /// Notes of the last bone tool (approximations, skipped items).
    pub notes: Vec<String>,
    /// Reports of the last open/save/export, newest last.
    pub reports: Vec<FidelityReport>,
}

impl Default for Document {
    fn default() -> Self {
        Self::from_scene(IrScene::default(), None)
    }
}

pub fn is_project(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

impl Document {
    pub fn from_scene(scene: IrScene, source: Option<PathBuf>) -> Self {
        let history = History::new();
        let saved_state = history.state_id();
        Self { scene, history, source, project_path: None, saved_state, selection: None, multi: Vec::new(), notes: Vec::new(), reports: Vec::new() }
    }

    /// Open a `.bonewrite` project, a `.zip` or `.rar` model archive (the
    /// archive rule's model, ADR-0070, ADR-0077), a folder (the same rule, ADR-0076) or any
    /// format the registry reads (missing textures are then looked for in
    /// folders near the model).
    pub fn open(reg: &Registry, path: &Path) -> Result<Self, (String, Option<FidelityReport>)> {
        Self::open_entry(reg, path, None)
    }

    /// [`Document::open`]; for a `.zip`, a `.rar` or a folder, `entry` picks the model (a
    /// [`bw_builtins::archive::Candidate::entry`]). The document's source
    /// is the archive; the scene keeps every image's bytes, so a project
    /// saved from it does not need the archive.
    pub fn open_entry(reg: &Registry, path: &Path, entry: Option<&str>) -> Result<Self, (String, Option<FidelityReport>)> {
        use bw_builtins::archive;
        if archive::is_archive(path) {
            let o = archive::ZipOptions { entry: entry.map(str::to_string), ..Default::default() };
            let (scene, report, _) = archive::import_zip(reg, path, &o, None, None)?;
            let mut d = Self::from_scene(scene, Some(path.to_path_buf()));
            d.reports.push(report);
            return Ok(d);
        }
        if is_project(path) {
            let (scene, report) = bw_project::load(path).map_err(|e| (e.to_string(), None))?;
            let mut d = Self::from_scene(scene, Some(path.to_path_buf()));
            d.project_path = Some(path.to_path_buf());
            d.reports.push(report);
            return Ok(d);
        }
        // A folder (ADR-0076), or a model file whose missing textures are
        // then looked for near it.
        let (scene, report, _) = if path.is_dir() {
            bw_builtins::folder::import_folder(reg, path, entry, None, None)?
        } else {
            bw_builtins::batch::import_one(reg, path, None, None)?
        };
        let mut d = Self::from_scene(scene, Some(path.to_path_buf()));
        d.reports.push(report);
        Ok(d)
    }

    pub fn is_dirty(&self) -> bool {
        self.history.state_id() != self.saved_state
    }

    pub fn save_project(&mut self, path: &Path) -> Result<(), String> {
        bw_project::save(&self.scene, path).map_err(|e| e.to_string())?;
        self.project_path = Some(path.to_path_buf());
        self.saved_state = self.history.state_id();
        self.reports.push(FidelityReport::new("save", PROJECT_FORMAT_ID));
        Ok(())
    }

    /// Export through the registry (format chosen by extension). A
    /// `.bonewrite` target saves the project instead.
    pub fn export(&mut self, reg: &Registry, path: &Path, force: bool) -> Result<(), String> {
        if is_project(path) {
            return self.save_project(path);
        }
        // The one export path shared with the CLI and the MCP server (ADR-0069).
        let req = bw_builtins::batch::ExportRequest { path, exporter: None, options_json: None, profile: None, force };
        let ex = bw_builtins::batch::export_one(reg, &self.scene, req);
        if let Some(r) = ex.report {
            self.reports.push(r);
        }
        match ex.error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub fn bone(&self, b: BoneRef) -> Option<&bw_ir::IrBone> {
        self.scene.skeletons.get(b.skeleton)?.bones.get(b.bone)
    }

    pub fn node(&self, id: NodeId) -> Option<&IrNode> {
        self.scene.nodes.iter().find(|n| n.id == id)
    }

    pub fn selected_bone(&self) -> Option<BoneRef> {
        match self.selection {
            Some(Selection::Bone(b)) => Some(b),
            _ => None,
        }
    }

    pub fn selected_node(&self) -> Option<NodeId> {
        match self.selection {
            Some(Selection::Node(n)) => Some(n),
            _ => None,
        }
    }

    /// Use a disk journal so undo history beyond the RAM budget spills to
    /// `path` (ADR-0008). Only on a fresh history; otherwise a no-op.
    pub fn attach_journal(&mut self, path: &Path, budget_bytes: usize) -> Result<(), String> {
        if self.history.can_undo() || self.history.can_redo() || self.history.transaction_open() {
            return Ok(());
        }
        self.history = History::with_journal(path, budget_bytes).map_err(|e| format!("undo journal {}: {e}", path.display()))?;
        self.saved_state = self.history.state_id();
        Ok(())
    }

    /// The scene came from crash recovery: restore its identity and mark it
    /// unsaved, since the user's own file doesn't have these changes.
    pub fn mark_recovered(&mut self, source: Option<PathBuf>, project_path: Option<PathBuf>) {
        self.source = source;
        self.project_path = project_path;
        self.saved_state = u64::MAX;
    }

    pub(crate) fn run(&mut self, cmd: Cmd) -> Result<(), String> {
        let active = self.active_key();
        let r = self.history.execute(&mut self.scene, cmd).map_err(|e| format!("{}: {}", e.code, e.message));
        self.fix_selection(active);
        r
    }

    /// Group the following edits into one undo step (a drag in the
    /// inspector). No-op when one is already open.
    pub fn begin_edit(&mut self, label: &str) {
        if !self.history.transaction_open() {
            let _ = self.history.begin(label);
        }
    }

    pub fn end_edit(&mut self) {
        if self.history.transaction_open() {
            let _ = self.history.commit();
        }
    }

    pub fn set_node_transform(&mut self, id: NodeId, local: Trs) -> Result<(), String> {
        self.run(Cmd::SetNodeTransform { id, local })
    }

    pub fn rename_node(&mut self, id: NodeId, name: String) -> Result<(), String> {
        self.run(Cmd::RenameNode { id, name })
    }

    pub fn set_node_visible(&mut self, id: NodeId, visible: bool) -> Result<(), String> {
        self.run(Cmd::SetNodeVisible { id, visible })
    }

    /// Move a node under `parent` (None = scene root) without moving it.
    pub fn reparent_node(&mut self, id: NodeId, parent: Option<NodeId>) -> Result<(), String> {
        self.run(Cmd::ReparentNode { id, new_parent: parent, keep_world: true })
    }

    /// The node and all its descendants, children before parents.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            if out.contains(&n) {
                continue; // invalid cyclic input: visit once
            }
            out.push(n);
            stack.extend(self.scene.nodes.iter().filter(|c| c.parent == Some(n)).map(|c| c.id));
        }
        out.reverse();
        out
    }

    /// Delete a node with its descendants as one undo step. Meshes only
    /// these nodes used are deleted with them; skeletons stay.
    pub fn delete_node(&mut self, id: NodeId) -> Result<(), String> {
        if self.node(id).is_none() {
            return Err(format!("no node {id}"));
        }
        let doomed = self.subtree(id);
        let mut cmds: Vec<Cmd> = doomed.iter().map(|&n| Cmd::RemoveNode { id: n }).collect();
        let mut meshes: Vec<bw_ir::MeshId> = doomed.iter().filter_map(|&n| self.node(n).and_then(|n| n.mesh)).collect();
        meshes.sort_unstable();
        meshes.dedup();
        for m in meshes {
            if !self.scene.nodes.iter().any(|n| n.mesh == Some(m) && !doomed.contains(&n.id)) {
                cmds.push(Cmd::RemoveMesh { id: m });
            }
        }
        let name = self.node(id).map(|n| n.name.clone()).unwrap_or_default();
        self.run(Cmd::Batch { label: format!("delete {name}"), cmds })
    }

    pub fn rename_bone(&mut self, b: BoneRef, name: String) -> Result<(), String> {
        let sk = self.scene.skeletons.get(b.skeleton).ok_or("no such skeleton")?;
        let bone = sk.bones.get(b.bone).ok_or("no such bone")?;
        let cmd = Cmd::RenameBone { skeleton: sk.id, bone_id: bone.id, name };
        self.run(cmd)
    }

    /// Set a bone's rest transform as one undoable step. Its mirror
    /// partner (linked symmetry) and radial copies follow in the same step.
    pub fn set_rest(&mut self, b: BoneRef, rest_local: Trs) -> Result<(), String> {
        let sk = self.scene.skeletons.get(b.skeleton).ok_or("no such skeleton")?;
        let bone = sk.bones.get(b.bone).ok_or("no such bone")?;
        let cmd = Cmd::SetRestTransform { skeleton: sk.id, bone_id: bone.id, rest_local };
        let (skeleton, bone) = (sk.id, bone.id);
        self.group("transform", |d| {
            d.run(cmd)?;
            d.follow_linked(skeleton, bone)
        })
    }

    /// Rotate a bone about an axis of its own local frame.
    pub fn rotate_bone(&mut self, b: BoneRef, axis: [f64; 3], radians: f64) -> Result<(), String> {
        if !radians.is_finite() || bw_math::normalize(axis).is_none() {
            return Err("rotation needs a finite angle and a non-zero axis".into());
        }
        let mut t = self.bone(b).ok_or("no such bone")?.rest_local;
        let r = quat_mul(t.r, quat_from_axis_angle(axis, radians));
        t.r = quat_normalize(r).ok_or("degenerate rotation")?;
        self.set_rest(b, t)
    }

    /// Restore the bone's rest transform to its bind transform.
    pub fn reset_to_bind(&mut self, b: BoneRef) -> Result<(), String> {
        let bind = self.bone(b).ok_or("no such bone")?.bind_local;
        self.set_rest(b, bind)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        let active = self.active_key();
        let r = self.history.undo(&mut self.scene).map_err(|e| e.message);
        self.fix_selection(active);
        r
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        let active = self.active_key();
        let r = self.history.redo(&mut self.scene).map_err(|e| e.message);
        self.fix_selection(active);
        r
    }

    /// Re-resolve the selection after an edit. Bones are selected by
    /// position, so the active bone is followed through its key `active`
    /// (taken before the edit) when insertions or deletions shift it.
    pub(crate) fn fix_selection(&mut self, active: Option<bw_ir::BoneKey>) {
        if let Some(k) = active {
            self.selection = self.bone_ref(k).map(Selection::Bone);
        }
        let gone = match self.selection {
            Some(Selection::Bone(b)) => self.bone(b).is_none(),
            Some(Selection::Node(n)) => self.node(n).is_none(),
            None => false,
        };
        if gone {
            self.selection = None;
        }
        let scene = &self.scene;
        self.multi.retain(|k| scene.skeleton(k.skeleton).is_some_and(|s| s.index_of(k.bone).is_some()));
        if self.selected_bone().is_none() {
            // Promote the next selected bone to active, or drop the set.
            match (self.selection, self.multi.first().copied()) {
                (None, Some(k)) => {
                    self.multi.remove(0);
                    self.selection = self.bone_ref(k).map(Selection::Bone);
                }
                (Some(_), _) => self.multi.clear(),
                _ => {}
            }
        }
    }

    /// Window title fragment: file name plus a dirty marker.
    pub fn title(&self) -> String {
        let name = self
            .project_path
            .as_ref()
            .or(self.source.as_ref())
            .and_then(|p| p.file_name())
            .map_or_else(|| "untitled".to_string(), |n| n.to_string_lossy().into_owned());
        if self.is_dirty() { format!("{name} *") } else { name }
    }
}
