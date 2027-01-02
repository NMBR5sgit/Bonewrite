//! The Studio window: menu, status bar and the dock (viewport, outliner,
//! inspector, rig, workflow and skin panels; see [`dock`]) plus the report. [`Studio::show`] takes an optional render state so the
//! whole UI also runs headless (tests, accessibility probe).

use crate::document::{BoneRef, Document, Selection};
use crate::pose_mode::PoseMode;
use crate::recovery::{self, Recoverable, Session, SessionMeta};
use crate::scene_view::SceneView;
use bw_core::naming::{PRODUCT, PROJECT_EXTENSION, SKELETON_EXTENSION};
use bw_ir::{IrScene, NodeId};
use bw_math::Trs;
use bw_plugin_host::Registry;
use bw_render::{Frame, MeshHandle, MeshInstance, OrbitCamera, Viewport, ground_grid, wgpu};
use eframe::egui;
use eframe::egui_wgpu::RenderState;
use glam::{Vec2, Vec3};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ROTATE_STEP_DEG: f64 = 15.0;
const PICK_RADIUS_PX: f32 = 8.0;
const ROW_HEIGHT: f32 = 20.0;

/// One line of the outliner (flattened tree, so huge scenes scroll fast).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Node { depth: usize, index: usize, has_children: bool, expanded: bool },
    Skeleton { index: usize, expanded: bool },
    Bone { depth: usize, bone: BoneRef },
}

/// Visible outliner rows: the node forest (children under expanded nodes,
/// in scene order), then each skeleton with its bones when expanded.
pub fn outliner_rows(scene: &IrScene, expanded_nodes: &HashSet<NodeId>, expanded_skeletons: &HashSet<usize>) -> Vec<Row> {
    let index: std::collections::HashMap<NodeId, usize> = scene.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); scene.nodes.len()];
    let mut roots = Vec::new();
    for (i, n) in scene.nodes.iter().enumerate() {
        match n.parent.and_then(|p| index.get(&p)) {
            Some(&p) if p != i => children[p].push(i),
            _ => roots.push(i),
        }
    }
    let mut rows = Vec::new();
    let mut seen = vec![false; scene.nodes.len()];
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&r| (r, 0)).collect();
    while let Some((i, depth)) = stack.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        let expanded = expanded_nodes.contains(&scene.nodes[i].id);
        rows.push(Row::Node { depth, index: i, has_children: !children[i].is_empty(), expanded });
        if expanded {
            stack.extend(children[i].iter().rev().map(|&c| (c, depth + 1)));
        }
    }
    for (s, sk) in scene.skeletons.iter().enumerate() {
        let expanded = expanded_skeletons.contains(&s);
        rows.push(Row::Skeleton { index: s, expanded });
        if expanded {
            let mut depth = vec![0usize; sk.bones.len()];
            for (b, bone) in sk.bones.iter().enumerate() {
                depth[b] = usize::try_from(bone.parent_index).ok().filter(|&p| p < b).map_or(0, |p| depth[p] + 1);
                rows.push(Row::Bone { depth: depth[b] + 1, bone: BoneRef { skeleton: s, bone: b } });
            }
        }
    }
    rows
}

/// Actions that throw work away ask first (spec §6.6.4).
#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    /// Open this file (None: show the open dialog) over unsaved changes.
    Open(Option<PathBuf>),
    Quit,
}

/// Inspector text and angle buffers, so typing and Euler angles stay
/// stable while the underlying quaternion changes.
#[derive(Default)]
struct EditBuffers {
    rename: Option<(Selection, String)>,
    euler: Option<(Selection, [f64; 4], [f64; 3])>,
    /// Widget whose change opened the current undo transaction.
    tx_widget: Option<egui::Id>,
}

struct Gpu {
    viewport: Viewport,
    handles: Vec<Option<MeshHandle>>,
    texture: Option<egui::TextureId>,
    generation: u64,
    uploaded: Option<u64>,
    /// (mesh id, vertex count, index count) of each scene mesh the handles
    /// were made for: an edit inside the document that adds, removes,
    /// reorders or reshapes a mesh (Delete, Merge meshes, their undo)
    /// re-uploads instead of updating handles that no longer match.
    layout: Vec<(bw_ir::MeshId, usize, usize)>,
    vertices_revision: Option<u64>,
    /// (epoch, history revision) the images, materials and mesh parts were
    /// last synced for.
    content_key: Option<(u64, u64)>,
}

pub struct Studio {
    pub doc: Document,
    pub registry: Registry,
    pub view: SceneView,
    pub camera: OrbitCamera,
    /// Incremented whenever a different document is loaded.
    epoch: u64,
    /// (epoch, history revision, pose revision) last evaluated.
    evaluated: Option<(u64, u64, Option<u64>, Option<u64>)>,
    /// Bumped on every evaluation (GPU vertex upload key).
    view_revision: u64,
    /// Pose mode, when on (spec §6.2.4).
    pub pose: Option<PoseMode>,
    /// Constraint results of the last pose-mode evaluation.
    pub constraint_stats: Option<bw_rig_engine::ConstraintStats>,
    pub(crate) rig: rig_panel::RigUi,
    pub(crate) skin: skin_panel::SkinUi,
    pub(crate) workflow: workflow_panel::WorkflowUi,
    /// Timeline panel state (clip selection, bake settings).
    pub timeline: crate::timeline::TimelineUi,
    /// Notes from the last test-motion evaluation.
    pub motion_notes: Vec<String>,
    /// Weight-paint mode, when on (spec §6.3.3).
    pub paint: Option<crate::paint_mode::WeightPaint>,
    /// Corrective sculpt (ADR-0078 slice 2), only with Pose mode on.
    pub sculpt: Option<crate::sculpt_mode::CorrectiveSculpt>,
    /// Sculpt input state: the last dab, and for Grab the caught vertex
    /// and the last world point on the drag plane.
    pub(crate) sculpt_drag: Option<SculptDrag>,
    /// (mesh, paint revision) the heatmap colours were built for.
    heat_key: Option<(bw_ir::MeshId, u64, crate::settings::HeatPalette)>,
    /// Bone heat visualization (roadmap feature 7): colour skinned meshes
    /// by the selected bone's weight without weight-paint mode.
    pub bone_heat: bool,
    /// What the bone heat shows (roadmap feature 8).
    pub bone_heat_mode: crate::bone_heat::BoneHeatMode,
    /// (bone, mode, palette) the bone-heat colours were built for.
    bone_heat_cache: Option<(Option<bw_ir::BoneKey>, crate::bone_heat::BoneHeatMode, crate::settings::HeatPalette)>,
    gpu: Option<Gpu>,
    pub status: String,
    /// Texture problems of the current scene (undecodable or oversize
    /// images, unsupported UV sets); the viewport lists them.
    pub texture_warnings: Vec<String>,
    pub show_report: bool,
    frame_ms: f32,
    pending_frame_all: bool,
    pub expanded_nodes: HashSet<NodeId>,
    pub expanded_skeletons: HashSet<usize>,
    buffers: EditBuffers,
    pub confirm: Option<Confirm>,
    allow_close: bool,
    /// Live recovery session (autosave, journal), when a data dir exists.
    pub session: Option<Session>,
    /// Autosaves of crashed sessions found at start-up.
    pub recoverable: Vec<Recoverable>,
    /// Leftover sessions whose autosave cannot be opened (ADR-0039); shown
    /// with their reason, deleted only on request.
    pub recovery_broken: Vec<recovery::Broken>,
    pub autosave_interval: Duration,
    journal_seq: u64,
    pub show_plugins: bool,
    /// Folders scanned for dynamic plugins, and what failed to load there.
    pub plugin_dirs: Vec<PathBuf>,
    pub plugin_failures: Vec<(PathBuf, String)>,
    /// The per-user plugin store (install, update, enable/disable,
    /// uninstall, rollback; spec §9.9). None: plugins are not manageable.
    pub plugin_store: Option<bw_plugin_host::store::PluginStore>,
    /// An install being reviewed in the plugin manager.
    pub pending_install: Option<PendingInstall>,
    /// Where native plugin packages run (worker process or in-process).
    pub plugin_isolation: String,
    /// Automation proposals under review (Assist tab).
    pub assist: AssistUi,
    /// VRM panel: text being typed into the meta fields.
    pub(crate) vrm: vrm_panel::VrmUi,
    /// Retarget panel state (motion file, options, map overrides).
    pub retarget: retarget_panel::RetargetUi,
    /// Export panel state (profile, output file, preview; ADR-0057).
    pub export: export_panel::ExportUi,
    /// Export targets of the project, Export all and Batch export… (ADR-0069).
    pub batch: batch_export_panel::BatchUi,
    /// The dockable panel layout (ADR-0033).
    pub dock: egui_dock::DockState<Tab>,
    layout_file: Option<dock::LayoutFile>,
    /// Crash reports (ADR-0034): `<user data>/crashes`, injected for tests.
    pub crash_dir: Option<PathBuf>,
    pub crash_reports: Vec<bw_crash::CrashReport>,
    /// The previous session left its marker behind (killed or aborted).
    pub crash_unclean: bool,
    pub crash_dismissed: bool,
    /// The live unclean-exit marker; removed on clean exit.
    pub crash_session: Option<bw_crash::Session>,
    /// Accessibility and appearance settings (spec §6.6.6, ADR-0037).
    pub settings: crate::settings::Settings,
    /// Where settings.json lives (None: settings are not persisted).
    settings_path: Option<PathBuf>,
    /// The Settings window is open (View → Settings, Ctrl+,).
    pub show_settings: bool,
    /// The off-grid notice's text, while it is shown (ADR-0067).
    pub grid_notice: Option<String>,
    /// The "Open from archive" picker, while a `.zip` with several model
    /// files waits for a choice (ADR-0070).
    pub zip_pick: Option<zip_picker::ZipPick>,
    /// The help, Keyboard shortcuts and About windows (ADR-0052).
    pub help: crate::help::HelpUi,
    /// Fit skeleton to model, while its dialog is open (ADR-0073).
    pub fit: Option<crate::fit_skeleton::FitDialog>,
    /// Save as template, while its dialog is open (ADR-0073).
    pub save_template: Option<crate::fit_skeleton::SaveTemplateDialog>,
    /// The viewport transform gizmo (ADR-0074).
    pub(crate) gizmo: gizmo_mode::GizmoUi,
    /// Skeleton Edit tools: draw bones, draw spine, Alt+drag joints (ADR-0083).
    pub(crate) draw: bone_draw::DrawUi,
    /// UI scale draft while the slider is being dragged.
    scale_draft: Option<f32>,
    /// The look last applied to the egui context.
    applied_look: Option<crate::settings::Settings>,
}

impl Studio {
    pub fn new(registry: Registry) -> Self {
        let mut workflow = workflow_panel::WorkflowUi::default();
        workflow.load_library(&registry);
        Self {
            doc: Document::default(),
            registry,
            view: SceneView::default(),
            camera: OrbitCamera::default(),
            epoch: 0,
            evaluated: None,
            view_revision: 0,
            pose: None,
            constraint_stats: None,
            rig: rig_panel::RigUi::default(),
            skin: skin_panel::SkinUi::default(),
            workflow,
            timeline: crate::timeline::TimelineUi::default(),
            motion_notes: Vec::new(),
            paint: None,
            sculpt: None,
            sculpt_drag: None,
            heat_key: None,
            bone_heat: false,
            bone_heat_mode: crate::bone_heat::BoneHeatMode::default(),
            bone_heat_cache: None,
            gpu: None,
            status: "Ready".into(),
            texture_warnings: Vec::new(),
            show_report: false,
            frame_ms: 0.0,
            pending_frame_all: false,
            expanded_nodes: HashSet::new(),
            expanded_skeletons: HashSet::new(),
            buffers: EditBuffers::default(),
            confirm: None,
            allow_close: false,
            session: None,
            recoverable: Vec::new(),
            recovery_broken: Vec::new(),
            autosave_interval: recovery::AUTOSAVE_INTERVAL,
            journal_seq: 0,
            show_plugins: false,
            plugin_dirs: Vec::new(),
            plugin_failures: Vec::new(),
            plugin_store: None,
            pending_install: None,
            plugin_isolation: bw_builtins::Isolation::detect().describe(),
            assist: AssistUi::default(),
            vrm: vrm_panel::VrmUi::default(),
            retarget: retarget_panel::RetargetUi::default(),
            export: export_panel::ExportUi::default(),
            batch: batch_export_panel::BatchUi::default(),
            dock: dock::default_layout(),
            layout_file: None,
            crash_dir: None,
            crash_reports: Vec::new(),
            crash_unclean: false,
            crash_dismissed: false,
            crash_session: None,
            settings: crate::settings::Settings::default(),
            settings_path: None,
            show_settings: false,
            grid_notice: None,
            zip_pick: None,
            help: crate::help::HelpUi::default(),
            fit: None,
            save_template: None,
            gizmo: gizmo_mode::GizmoUi::default(),
            draw: bone_draw::DrawUi::default(),
            scale_draft: None,
            applied_look: None,
        }
    }

    /// Load settings from `path` (normally `<user data>/settings.json`,
    /// ADR-0037). A missing file is silent; a corrupt one falls back to the
    /// defaults and says so in the status bar.
    pub fn enable_settings_file(&mut self, path: &Path) {
        let l = crate::settings::Settings::load(path);
        self.settings = l.settings;
        self.settings_path = Some(path.to_path_buf());
        if !l.notes.is_empty() {
            self.status = l.notes.join("; ");
        }
        // First start (no settings file yet), or the user left "Show at
        // startup" ticked: open Getting started. Only here, so tests that
        // build a `Studio` without a settings file never see the window.
        if self.settings.show_getting_started {
            self.open_getting_started();
        }
    }

    /// Change the settings: they apply from the next frame and are saved.
    pub fn set_settings(&mut self, s: crate::settings::Settings) {
        if let Some(p) = &self.settings_path
            && let Err(e) = s.save(p)
        {
            self.status = e;
        }
        self.settings = s;
    }

    /// Enable crash reports under `dir` (normally `<user data>/crashes`,
    /// ADR-0034): load the pending reports and start the unclean-exit
    /// session marker. The panic hook itself is installed by the binary.
    /// Use `dir` (normally `<user data>/templates`, ADR-0073) for user
    /// templates: they join Workflows > Templates, and Save as template
    /// writes there.
    pub fn enable_user_templates(&mut self, dir: &Path) {
        self.workflow.user_dir = Some(dir.to_path_buf());
        self.workflow.load_library(&self.registry);
    }

    /// Keep loaded motion files in the folder the user chose in the
    /// settings, else in `default` (normally `<user data>/motions`, ADR-0084
    /// and its amendment 1); the Retarget panel's Browse… opens there. Call
    /// after [`Studio::enable_settings_file`].
    pub fn enable_motion_library(&mut self, default: &Path) {
        let dir = self.settings.motion_library.clone().unwrap_or_else(|| default.to_path_buf());
        self.retarget.library = Some(dir);
        self.retarget.library_files = None;
    }

    /// The user chose `dir` as the motion library: it is used from now on
    /// and kept in the settings. The folder must exist.
    pub fn set_motion_library(&mut self, dir: &Path) -> Result<(), String> {
        if !dir.is_dir() {
            return Err(format!("{} is not a folder", dir.display()));
        }
        self.retarget.library = Some(dir.to_path_buf());
        self.retarget.library_files = None;
        let s = crate::settings::Settings { motion_library: Some(dir.to_path_buf()), ..self.settings.clone() };
        self.set_settings(s);
        self.status = format!("Motion library: {}", dir.display());
        Ok(())
    }

    pub fn enable_crash(&mut self, dir: &Path) {
        self.crash_dir = Some(dir.to_path_buf());
        match bw_crash::Session::start(dir) {
            Ok((s, unclean)) => {
                self.crash_session = Some(s);
                self.crash_unclean = unclean;
            }
            Err(e) => self.status = format!("Crash reports disabled: {e}"),
        }
        self.crash_reports = bw_crash::pending(dir);
    }

    /// Enable autosave, crash recovery and the undo journal under
    /// `root` (normally `<user data>/recovery`). Crashed sessions found
    /// there are offered for recovery.
    pub fn enable_recovery(&mut self, root: &Path) {
        let scan = recovery::scan(root);
        self.recoverable = scan.recoverable;
        self.recovery_broken = scan.broken;
        match Session::start(root) {
            Ok(s) => {
                self.session = Some(s);
                self.attach_journal();
            }
            Err(e) => self.status = format!("Autosave disabled: {e}"),
        }
    }

    fn attach_journal(&mut self) {
        let Some(s) = &self.session else { return };
        self.journal_seq += 1;
        let path = s.dir().join(format!("undo-{}.journal", self.journal_seq));
        if let Err(m) = self.doc.attach_journal(&path, bw_core::DEFAULT_UNDO_BUDGET_BYTES) {
            self.status = m;
        }
    }

    pub(crate) fn adopt(&mut self, d: Document) {
        self.doc = d;
        self.epoch += 1;
        self.pose = None;
        self.timeline.selected = None;
        self.timeline.error = None;
        self.rig.json = None;
        self.paint = None;
        self.sculpt = None;
        self.sculpt_drag = None;
        self.skin.check = None;
        self.skin.hotspots = None;
        self.pending_frame_all = true;
        self.grid_notice = None;
        self.buffers = EditBuffers::default();
        self.expanded_nodes.clear();
        self.expanded_skeletons.clear();
        // Expand the top level so a fresh scene shows something useful.
        let roots: Vec<NodeId> = self.doc.scene.nodes.iter().filter(|n| n.parent.is_none()).map(|n| n.id).collect();
        if roots.len() <= 32 {
            self.expanded_nodes.extend(roots);
        }
        if self.doc.scene.skeletons.len() == 1 {
            self.expanded_skeletons.insert(0);
        }
        self.attach_journal();
        if let Some(s) = &mut self.session {
            s.clear_autosave();
        }
    }

    /// Open a file now, discarding unsaved changes (callers that come from
    /// the UI go through [`Self::request_open`]).
    /// A `.zip`, a `.rar` or a folder with several model files opens the
    /// picker instead (and returns false: nothing is open yet).
    pub fn open_path(&mut self, path: &Path) -> bool {
        if (bw_builtins::archive::is_archive(path) || path.is_dir()) && self.pick_from_archive(path) {
            return false;
        }
        self.open_entry(path, None)
    }

    /// Open `path`; for a `.zip`, `entry` picks the model (`None`: the
    /// archive rule's choice).
    pub fn open_entry(&mut self, path: &Path, entry: Option<&str>) -> bool {
        self.zip_pick = None;
        match Document::open_entry(&self.registry, path, entry) {
            Ok(d) => {
                let errors = d.reports.last().is_some_and(|r| r.has_errors());
                self.adopt(d);
                self.status = format!("Opened {}", path.display());
                self.show_report = errors;
                self.offer_place_on_grid(path);
                true
            }
            Err((msg, report)) => {
                if let Some(r) = report {
                    self.doc.reports.push(r);
                    self.show_report = true;
                }
                self.status = format!("Open failed: {msg}");
                false
            }
        }
    }

    pub fn export_path(&mut self, path: &Path) -> bool {
        match self.doc.export(&self.registry, path, false) {
            Ok(()) => {
                self.status = format!("Wrote {}", path.display());
                if !self.doc.is_dirty()
                    && let Some(s) = &mut self.session
                {
                    s.clear_autosave();
                }
                true
            }
            Err(m) => {
                self.status = format!("Export failed: {m}");
                self.show_report = true;
                false
            }
        }
    }

    pub(crate) fn edit(&mut self, r: Result<(), String>) {
        if let Err(m) = r {
            self.status = format!("Edit failed: {m}");
        }
    }

    /// Re-evaluate deformation when the document or its revision changed.
    pub fn evaluate(&mut self) {
        if let Some(p) = &mut self.pose {
            p.sync(&self.doc.scene);
        }
        if let Some(s) = &mut self.sculpt
            && !s.sync(&self.doc)
        {
            self.sculpt = None;
            self.status = "Corrective sculpt ended: the shape is gone or no pose driver sets it".into();
        }
        if self.pose.is_none() {
            self.sculpt = None;
        }
        let key = (self.epoch, self.doc.history.revision(), self.pose.as_ref().map(|p| p.revision), self.sculpt.as_ref().map(|s| s.revision));
        if self.evaluated == Some(key) {
            return;
        }
        if self.evaluated.is_none_or(|(e, ..)| e != self.epoch) {
            self.view.rebuild(&self.doc.scene);
        } else if self.evaluated.is_some_and(|(_, r, ..)| r != self.doc.history.revision()) {
            // The document changed: bones may be renumbered or reweighted.
            self.view.refresh_skins(&self.doc.scene);
        }
        match &mut self.pose {
            Some(p) => {
                // While a sculpt stroke is open the working deltas are drawn.
                let working = self.sculpt.as_ref().and_then(|s| s.view_scene(&self.doc.scene));
                let scene = working.as_ref().unwrap_or(&self.doc.scene);
                let pv = p.preview_live(scene);
                self.view.evaluate_pose_nodes(scene, &pv.pose, pv.morph_weights.as_deref(), pv.node_locals.as_deref());
                self.constraint_stats = Some(pv.stats);
                self.motion_notes = pv.notes;
            }
            None => {
                self.view.evaluate(&self.doc.scene);
                self.constraint_stats = None;
            }
        }
        self.evaluated = Some(key);
        self.view_revision += 1;
        self.heat_key = None;
        self.bone_heat_cache = None;
        if self.pending_frame_all {
            self.frame_all();
            self.pending_frame_all = false;
        }
    }

    /// Weight-paint heatmap colours on the painted mesh, plain elsewhere.
    /// With `bone_heat` on and no paint mode, every skinned mesh is instead
    /// coloured by the selected bone's weight (roadmap feature 7).
    pub fn update_heatmap(&mut self) {
        if let Some(p) = &mut self.paint
            && !p.sync(&self.doc)
        {
            self.paint = None;
            self.status = "Weight paint ended: the mesh is no longer skinned".into();
        }
        let palette = self.settings.palette;
        let key = self.paint.as_ref().map(|p| (p.mesh, p.revision, palette));
        let bone_key = (!self.paint.is_some() && self.bone_heat).then(|| self.doc.selected_bone()).flatten().and_then(|b| self.doc.bone_key(b));
        let bone_cache = self.bone_heat.then_some((bone_key, self.bone_heat_mode, palette));
        if key == self.heat_key && bone_cache == self.bone_heat_cache && self.view.colors.len() == self.doc.scene.meshes.len() {
            return;
        }
        self.view.colors = vec![None; self.doc.scene.meshes.len()];
        if let Some(p) = &self.paint
            && let Some(i) = self.doc.mesh_index(p.mesh)
        {
            self.view.colors[i] = Some(p.colors_with(palette));
        } else if self.bone_heat {
            for (i, m) in self.doc.scene.meshes.iter().enumerate() {
                if m.skin.is_some() {
                    let c = crate::bone_heat::colors(&self.doc.scene, i, self.bone_heat_mode, bone_key, palette);
                    if !c.is_empty() {
                        self.view.colors[i] = Some(c);
                    }
                }
            }
        }
        self.heat_key = key;
        self.bone_heat_cache = bone_cache;
        self.view_revision += 1;
    }

    pub fn frame_all(&mut self) {
        if let Some((lo, hi)) = self.view.bounds() {
            self.camera.frame(lo, hi);
        }
    }

    // ------------------------------------------------------------------ UI

    /// Autosave when due (background thread; see [`recovery`]).
    pub fn tick_autosave(&mut self) {
        let (revision, dirty) = (self.doc.history.revision(), self.doc.is_dirty());
        let Some(s) = &mut self.session else { return };
        s.poll();
        if self.doc.history.transaction_open() || !s.due(revision, dirty, self.autosave_interval) {
            return;
        }
        let meta = SessionMeta { title: self.doc.title(), source: self.doc.source.clone(), project_path: self.doc.project_path.clone(), saved_at: recovery::now_secs() };
        s.autosave(&self.doc.scene, meta, revision);
    }

    /// Open the autosave of a crashed session as an unsaved document.
    pub fn recover(&mut self, r: &Recoverable) -> bool {
        match Document::open(&self.registry, &r.autosave) {
            Ok(d) => {
                self.adopt(d);
                // After `adopt`: attaching the journal resets the saved state.
                self.doc.mark_recovered(r.meta.source.clone(), r.meta.project_path.clone());
                // `adopt` cleared our own autosave; the recovered state needs one.
                if let Some(s) = &mut self.session {
                    s.last_revision = None;
                    s.last_time = None;
                }
                let _ = r.discard();
                self.recoverable.retain(|x| x.dir != r.dir);
                self.status = format!("Recovered '{}' (autosaved {}); save it to keep the changes", r.meta.title, recovery::format_utc(r.meta.saved_at));
                true
            }
            Err((m, _)) => {
                self.status = format!("Recovery failed: {m}");
                false
            }
        }
    }

    /// Open from the UI: asks first when there are unsaved changes.
    pub fn request_open(&mut self, path: Option<PathBuf>) {
        if self.doc.is_dirty() {
            self.confirm = Some(Confirm::Open(path));
            return;
        }
        match path {
            Some(p) => {
                self.open_path(&p);
            }
            None => self.open_dialog(),
        }
    }

    /// Commit the inspector's open transaction once its widget is released.
    fn settle_edit(&mut self, ctx: &egui::Context) {
        if self.gizmo.drag.is_some() || self.draw.drag.is_some() {
            return; // a gizmo or joint drag owns its transaction until the release
        }
        let Some(id) = self.buffers.tx_widget else {
            self.doc.end_edit();
            return;
        };
        let busy = ctx.dragged_id() == Some(id) || ctx.memory(|m| m.has_focus(id));
        if !busy {
            self.doc.end_edit();
            self.buffers.tx_widget = None;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, render: Option<&RenderState>) {
        // Theme, zoom and reduced motion: applied only when they changed.
        if self.applied_look.as_ref() != Some(&self.settings) {
            crate::theme::apply(ui.ctx(), &self.settings);
            self.applied_look = Some(self.settings.clone());
        }
        self.poll_auto_weights(false);
        self.poll_analysis(false);
        let step = ui.input(|i| i.stable_dt);
        if let Some(p) = &mut self.pose
            && p.advance(f64::from(step))
        {
            ui.ctx().request_repaint();
        }
        if let Some(p) = &mut self.pose {
            let moved = p.advance_clip(f64::from(step), &self.doc.scene) | p.advance_nla(f64::from(step), &self.doc.scene);
            if moved || p.clip.as_ref().is_some_and(|c| c.clock.playing) || p.nla.as_ref().is_some_and(|c| c.playing) {
                ui.ctx().request_repaint();
            }
            // Spring bones follow the clock, or settle after FK posing.
            if p.tick_springs(f64::from(step), &self.doc.scene, (self.epoch, self.doc.history.revision())) {
                ui.ctx().request_repaint();
            }
        }
        // A file dropped on the window goes where its file button takes it
        // (`drop_files`; before the scene is evaluated, so this frame
        // already shows it).
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.drop_files(&dropped);
        self.evaluate();
        self.update_heatmap();
        self.shortcuts(ui);
        self.tick_autosave();
        if ui.input(|i| i.viewport().close_requested()) && self.doc.is_dirty() && !self.allow_close {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm = Some(Confirm::Quit);
        }
        let dt = ui.input(|i| i.unstable_dt);
        self.frame_ms = if self.frame_ms == 0.0 { dt * 1e3 } else { self.frame_ms * 0.9 + dt * 1e2 };

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::no_frame().show(ui, |ui| self.dock_ui(ui, render));
        self.persist_layout(ui.ctx());

        let mut open = self.show_report;
        egui::Window::new("Fidelity report").open(&mut open).default_width(560.0).show(ui.ctx(), |ui| self.report(ui));
        self.show_report = open;
        self.plugins_window(ui.ctx());
        self.confirm_window(ui.ctx());
        self.recovery_window(ui.ctx());
        self.crash_window(ui.ctx());
        self.grid_window(ui.ctx());
        self.zip_window(ui.ctx());
        // Before Settings, so that Esc closes one window at a time.
        self.help_windows(ui.ctx());
        self.settings_window(ui.ctx());
        self.batch_window(ui.ctx());
        self.fit_window(ui.ctx());
        self.save_template_window(ui.ctx());
        // One batch-export step per frame, so progress shows and Cancel works.
        if self.tick_batch() {
            ui.ctx().request_repaint();
        }
        self.settle_edit(ui.ctx());
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("{} - {PRODUCT} Studio", self.doc.title())));
    }

    /// Keyboard shortcuts. What each key does is decided by the
    /// [`crate::shortcuts::SHORTCUTS`] table, which the Keyboard shortcuts
    /// window also prints.
    fn shortcuts(&mut self, ui: &mut egui::Ui) {
        use crate::shortcuts::{Action, Gate, poll};
        let gate = Gate {
            typing: ui.ctx().egui_wants_keyboard_input(),
            nothing_focused: ui.ctx().memory(|m| m.focused().is_none()),
            timeline_clips: self.tab_open(Tab::Timeline) && !self.doc.scene.animations.is_empty(),
        };
        for action in ui.input_mut(|i| poll(i, gate)) {
            match action {
                Action::Open => self.request_open(None),
                Action::SaveAs => self.save_as(),
                Action::Settings => self.show_settings = true,
                Action::DeleteSelection => self.delete_selected(),
                Action::Undo => self.undo(),
                Action::Redo => self.redo(),
                Action::Save => self.save(),
                Action::FrameAll => self.frame_all(),
                Action::PlayPause => self.timeline_action(crate::timeline::TimelineAction::PlayPause),
                Action::Help => self.help_for_context(ui.ctx()),
                Action::GizmoSelect => self.gizmo_set_mode(None),
                Action::GizmoMove => self.gizmo_set_mode(Some(crate::gizmo_math::Mode::Translate)),
                Action::GizmoRotate => self.gizmo_set_mode(Some(crate::gizmo_math::Mode::Rotate)),
                Action::GizmoScale => self.gizmo_set_mode(Some(crate::gizmo_math::Mode::Scale)),
                Action::DrawBones => {
                    let on = self.draw.tool != Some(bone_draw::DrawTool::Bones);
                    self.draw_set_tool(on.then_some(bone_draw::DrawTool::Bones));
                }
                Action::NudgeXNeg | Action::NudgeXPos | Action::NudgeYNeg | Action::NudgeYPos | Action::NudgeZNeg | Action::NudgeZPos => {
                    let (axis, sign) = match action {
                        Action::NudgeXNeg => (0, -1.0),
                        Action::NudgeXPos => (0, 1.0),
                        Action::NudgeYNeg => (1, -1.0),
                        Action::NudgeYPos => (1, 1.0),
                        Action::NudgeZNeg => (2, -1.0),
                        _ => (2, 1.0),
                    };
                    let fine = ui.input(|i| i.modifiers.shift);
                    self.gizmo_nudge(axis, sign, fine);
                }
                // Viewport keys are read below; `Info` rows have no key.
                _ => {}
            }
        }
        // Keyboard alternatives for the viewport's mouse operations (spec
        // §6.6.6). Only while no widget holds keyboard focus, so arrows
        // still drive focused sliders and Tab navigation is untouched.
        if !gate.typing && gate.nothing_focused {
            let (orbit, pan, zoom) = ui.input(viewport_keys);
            if orbit != Vec2::ZERO {
                self.camera.orbit(orbit);
            }
            if pan != Vec2::ZERO {
                self.camera.pan(pan, VIEW_KEY_PAN_HEIGHT);
            }
            if zoom != 0.0 {
                self.camera.zoom(zoom);
            }
        }
    }
    /// Delete the selected bones (cleaning constraints, partners and
    /// selection sets), or the selected node and its subtree. One undo step.
    pub fn delete_selected(&mut self) {
        if self.doc.selected_bone().is_some() {
            self.doc.end_edit();
            self.buffers.tx_widget = None;
            match self.doc.delete_selected_bones() {
                Ok(n) => self.status = format!("Deleted {n} bone(s) (Ctrl+Z to undo)"),
                Err(m) => self.status = format!("Edit failed: {m}"),
            }
            return;
        }
        if let Some(id) = self.doc.selected_node() {
            self.doc.end_edit();
            let r = self.doc.delete_node(id);
            self.edit(r);
            if self.doc.node(id).is_none() {
                self.status = "Deleted (Ctrl+Z to undo)".into();
            }
        }
    }

    fn undo(&mut self) {
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        match self.doc.undo() {
            Ok(true) => self.status = "Undone".into(),
            Ok(false) => self.status = "Nothing to undo".into(),
            Err(m) => self.status = format!("Undo failed: {m}"),
        }
    }

    fn redo(&mut self) {
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        match self.doc.redo() {
            Ok(true) => self.status = "Redone".into(),
            Ok(false) => self.status = "Nothing to redo".into(),
            Err(m) => self.status = format!("Redo failed: {m}"),
        }
    }

    pub(crate) fn import_filter(&self) -> Vec<String> {
        let mut exts: Vec<String> = self.registry.plugins().iter().filter(|p| p.has_importer()).flat_map(|p| p.manifest.importer.iter().flat_map(|s| s.extensions.iter().map(|e| e.trim_start_matches('.').to_ascii_lowercase()))).collect();
        exts.push(PROJECT_EXTENSION.into());
        // Model archives (ADR-0070, ADR-0077); every caller reads through
        // `bw_builtins::batch::import_one` or `Document::open`.
        exts.extend(bw_builtins::archive::ARCHIVE_EXTENSIONS.map(String::from));
        exts.sort();
        exts.dedup();
        exts
    }

    fn export_filter(&self) -> Vec<String> {
        let mut exts: Vec<String> = self.registry.plugins().iter().filter(|p| p.has_exporter()).flat_map(|p| p.manifest.exporter.iter().flat_map(|s| s.extensions.iter().map(|e| e.trim_start_matches('.').to_ascii_lowercase()))).collect();
        exts.sort();
        exts.dedup();
        exts
    }

    fn open_dialog(&mut self) {
        let exts = self.import_filter();
        if let Some(p) = rfd::FileDialog::new().add_filter("Supported files", &exts).pick_file() {
            self.open_path(&p);
        }
    }

    fn save(&mut self) {
        match self.doc.project_path.clone() {
            Some(p) => {
                self.export_path(&p);
            }
            None => self.save_as(),
        }
    }

    fn save_as(&mut self) {
        let stem = self.doc.source.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned());
        if let Some(p) = rfd::FileDialog::new()
            .add_filter(format!("{PRODUCT} project"), &[PROJECT_EXTENSION])
            .set_file_name(format!("{stem}.{PROJECT_EXTENSION}"))
            .save_file()
        {
            self.export_path(&with_extension(p, PROJECT_EXTENSION));
        }
    }

    /// File → Export… opens the Export panel (profile, preview, output file).
    fn export_dialog(&mut self) {
        self.open_export();
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        use crate::shortcuts::{Action, hint};
        let mac = ui.ctx().os().is_mac();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.add(egui::Button::new("Open…").shortcut_text(hint(Action::Open, mac))).clicked() {
                    ui.close();
                    self.request_open(None);
                }
                if ui.button("Open folder…").on_hover_text("Open a downloaded model's folder: the model is picked like from a .zip, and its textures are found anywhere in the folder").clicked() {
                    ui.close();
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.request_open(Some(d));
                    }
                }
                let missing = self.doc.missing_images();
                if ui
                    .add_enabled(missing > 0, egui::Button::new("Find missing textures in folder…"))
                    .on_hover_text(format!("{missing} texture(s) have no pixels; fill them by file name from a folder you choose (one undo step)"))
                    .on_disabled_hover_text("Every texture of the scene has its pixels")
                    .clicked()
                {
                    ui.close();
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.find_textures_in(&d);
                    }
                }
                if ui.add(egui::Button::new("Save project").shortcut_text(hint(Action::Save, mac))).clicked() {
                    ui.close();
                    self.save();
                }
                if ui.add(egui::Button::new("Save project as…").shortcut_text(hint(Action::SaveAs, mac))).clicked() {
                    ui.close();
                    self.save_as();
                }
                if ui.button("Export…").clicked() {
                    ui.close();
                    self.export_dialog();
                }
                if ui.button("Batch export…").clicked() {
                    ui.close();
                    self.open_batch_dialog();
                }
                ui.separator();
                let skeleton = self.doc.selected_bone().map(|b| b.skeleton).or((!self.doc.scene.skeletons.is_empty()).then_some(0));
                if ui.add_enabled(skeleton.is_some(), egui::Button::new("Save skeleton…")).on_hover_text("The selected bone's skeleton with its rig data").clicked()
                    && let Some(s) = skeleton
                {
                    ui.close();
                    self.save_skeleton_dialog(s);
                }
                if ui.button("Load skeleton…").clicked() {
                    ui.close();
                    self.load_skeleton_dialog();
                }
                if ui
                    .add_enabled(!self.doc.scene.meshes.is_empty(), egui::Button::new("Load skeleton and fit to model…"))
                    .on_hover_text("Add a saved skeleton scaled and placed onto the model, landmarks optional (one undo step)")
                    .clicked()
                {
                    ui.close();
                    if let Some(p) = rfd::FileDialog::new().add_filter(format!("{PRODUCT} skeleton"), &[SKELETON_EXTENSION]).pick_file() {
                        self.open_fit_file(&p);
                    }
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui.add_enabled(self.doc.history.can_undo(), egui::Button::new("Undo").shortcut_text(hint(Action::Undo, mac))).clicked() {
                    ui.close();
                    self.undo();
                }
                if ui.add_enabled(self.doc.history.can_redo(), egui::Button::new("Redo").shortcut_text(hint(Action::Redo, mac))).clicked() {
                    ui.close();
                    self.redo();
                }
                ui.separator();
                let what = if self.doc.selected_bone().is_some() { "Delete bones (Del)" } else { "Delete node (Del)" };
                if ui.add_enabled(self.doc.selection.is_some(), egui::Button::new(what)).clicked() {
                    ui.close();
                    self.delete_selected();
                }
                ui.separator();
                if ui.button("Place on grid").on_hover_text("Move the whole scene so it stands on the grid, centred (one undo step)").clicked() {
                    ui.close();
                    self.place_on_grid(bw_core::placement::PlaceOptions::GROUND_AND_CENTER);
                }
                if ui.button("Place on ground").on_hover_text("Move the whole scene up or down so it stands on the grid; x and z stay").clicked() {
                    ui.close();
                    self.place_on_grid(bw_core::placement::PlaceOptions::GROUND);
                }
                ui.separator();
                if ui
                    .add_enabled(self.doc.scene.skeletons.len() > 1, egui::Button::new("Merge skeletons"))
                    .on_hover_text("Make skeletons that are the same rig (same bone names, transforms and properties) one skeleton; each mesh keeps its own inverse bind matrices (one undo step)")
                    .clicked()
                {
                    ui.close();
                    self.merge_skeletons();
                }
                let skeleton = self.doc.selected_bone().map(|b| b.skeleton).or((!self.doc.scene.skeletons.is_empty()).then_some(0));
                if ui
                    .add_enabled(skeleton.is_some() && !self.doc.scene.meshes.is_empty(), egui::Button::new("Fit skeleton to model…"))
                    .on_hover_text("Scale and place the selected bone's skeleton onto a model, landmarks optional; a bound skeleton is fitted as a copy (one undo step)")
                    .clicked()
                    && let Some(s) = skeleton
                {
                    ui.close();
                    self.open_fit_in_scene(s);
                }
            });
            ui.menu_button("View", |ui| {
                if ui.button("Frame all (F)").clicked() {
                    ui.close();
                    self.frame_all();
                }
                let mut textures = self.settings.show_textures;
                if ui.checkbox(&mut textures, "Textures").on_hover_text("Show material textures in the viewport (off: material colours only)").changed() {
                    self.set_settings(crate::settings::Settings { show_textures: textures, ..self.settings.clone() });
                }
                self.panels_menu(ui);
                ui.separator();
                if ui.button("Fidelity report").clicked() {
                    ui.close();
                    self.show_report = true;
                }
                if ui.button("Plugins").clicked() {
                    ui.close();
                    self.show_plugins = true;
                }
                if ui.add(egui::Button::new("Settings…").shortcut_text(hint(Action::Settings, mac))).on_hover_text("Theme, heatmap palette, UI scale and motion").clicked() {
                    ui.close();
                    self.show_settings = true;
                }
            });
            self.help_menu(ui);
            self.scripts_menu(ui);
        });
    }

    fn save_skeleton_dialog(&mut self, index: usize) {
        let name = self.doc.scene.skeletons.get(index).map_or_else(|| "skeleton".into(), |s| s.name.clone());
        if let Some(p) = rfd::FileDialog::new().add_filter(format!("{PRODUCT} skeleton"), &[SKELETON_EXTENSION]).set_file_name(format!("{name}.{SKELETON_EXTENSION}")).save_file() {
            let p = with_extension(p, SKELETON_EXTENSION);
            match self.doc.save_skeleton_file(index, &p) {
                Ok(()) => self.status = format!("Wrote {}", p.display()),
                Err(m) => self.status = format!("Save skeleton failed: {m}"),
            }
        }
    }

    fn load_skeleton_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new().add_filter(format!("{PRODUCT} skeleton"), &[SKELETON_EXTENSION]).pick_file() {
            self.load_skeleton_path(&p);
        }
    }

    /// File → Load skeleton for a chosen (or dropped) `.bwskel`.
    pub fn load_skeleton_path(&mut self, p: &Path) {
        match self.doc.load_skeleton_file(p) {
            Ok(r) => {
                self.status = format!("Loaded skeleton from {}", p.display());
                self.show_report = r.entries.iter().any(|e| e.category != bw_core::Category::Read);
                self.expanded_skeletons.insert(self.doc.scene.skeletons.len() - 1);
            }
            Err(m) => self.status = format!("Load skeleton failed: {m}"),
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(&self.status);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(format!("{:.1} ms", self.frame_ms));
                let verts: usize = self.doc.scene.meshes.iter().map(|m| m.positions.len()).sum();
                let bones: usize = self.doc.scene.skeletons.iter().map(|s| s.bones.len()).sum();
                ui.label(format!("{verts} vertices · {bones} bones"));
            });
        });
    }

    fn outliner(&mut self, ui: &mut egui::Ui) {
        ui.heading("Scene");
        ui.label(format!("{} nodes · {} skeletons", self.doc.scene.nodes.len(), self.doc.scene.skeletons.len()));
        let rows = outliner_rows(&self.doc.scene, &self.expanded_nodes, &self.expanded_skeletons);
        enum Act {
            Select(Selection),
            Bone(BoneRef, bool),
            Toggle(Row),
            Visible(NodeId, bool),
            Reparent(NodeId, Option<NodeId>),
            Delete(NodeId),
            Rename(Selection),
        }
        let mut acts = Vec::new();
        let sel = self.doc.selection;
        let picked_bones = self.doc.selected_bones();
        let toggle = ui.input(|i| i.modifiers.command);
        // Root drop zone: dragging a node here un-parents it.
        let root_zone = ui.add(egui::Label::new("⤒ drop here to make a root node").sense(egui::Sense::hover()));
        if let Some(p) = root_zone.dnd_release_payload::<NodeId>() {
            acts.push(Act::Reparent(*p, None));
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            let scene = &self.doc.scene;
            for row in &rows[range] {
                ui.horizontal(|ui| {
                    ui.set_height(ROW_HEIGHT);
                    match *row {
                        Row::Node { depth, index, has_children, expanded } => {
                            let n = &scene.nodes[index];
                            ui.add_space(depth as f32 * 12.0);
                            if has_children {
                                let t = if expanded { "▾" } else { "▸" };
                                if ui.small_button(t).on_hover_text(if expanded { "Collapse" } else { "Expand" }).clicked() {
                                    acts.push(Act::Toggle(*row));
                                }
                            } else {
                                ui.add_space(18.0);
                            }
                            let mut vis = n.visible;
                            let cb = ui.add(egui::Checkbox::without_text(&mut vis)).on_hover_text("Visible");
                            cb.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, n.visible, format!("Visible: {}", n.name)));
                            if cb.changed() {
                                acts.push(Act::Visible(n.id, vis));
                            }
                            let kind = match (n.mesh.is_some(), n.skeleton.is_some()) {
                                (true, true) => "skinned mesh",
                                (true, false) => "mesh",
                                (false, true) => "rig",
                                _ => "empty",
                            };
                            let me = Selection::Node(n.id);
                            let r = ui.selectable_label(sel == Some(me), format!("{} ({kind})", n.name)).interact(egui::Sense::click_and_drag());
                            if r.clicked() {
                                acts.push(Act::Select(me));
                            }
                            if r.drag_started() {
                                r.dnd_set_drag_payload(n.id);
                            }
                            if let Some(p) = r.dnd_release_payload::<NodeId>()
                                && *p != n.id
                            {
                                acts.push(Act::Reparent(*p, Some(n.id)));
                            }
                            r.context_menu(|ui| {
                                if ui.button("Rename").clicked() {
                                    acts.push(Act::Rename(me));
                                    ui.close();
                                }
                                if ui.add_enabled(n.parent.is_some(), egui::Button::new("Make root")).clicked() {
                                    acts.push(Act::Reparent(n.id, None));
                                    ui.close();
                                }
                                if ui.button("Delete with children").clicked() {
                                    acts.push(Act::Delete(n.id));
                                    ui.close();
                                }
                            });
                        }
                        Row::Skeleton { index, expanded } => {
                            let sk = &scene.skeletons[index];
                            let t = if expanded { "▾" } else { "▸" };
                            if ui.small_button(t).on_hover_text(if expanded { "Collapse" } else { "Expand" }).clicked() {
                                acts.push(Act::Toggle(*row));
                            }
                            ui.label(format!("Skeleton {} ({} bones)", sk.name, sk.bones.len()));
                        }
                        Row::Bone { depth, bone } => {
                            ui.add_space(depth as f32 * 12.0 + 18.0);
                            let name = scene.skeletons[bone.skeleton].bones[bone.bone].name.as_str();
                            let me = Selection::Bone(bone);
                            let r = ui.selectable_label(picked_bones.contains(&bone), name).on_hover_text("Ctrl+click to add to the selection");
                            if r.clicked() {
                                acts.push(Act::Bone(bone, toggle));
                            }
                            r.context_menu(|ui| {
                                if ui.button("Rename").clicked() {
                                    acts.push(Act::Rename(me));
                                    ui.close();
                                }
                            });
                        }
                    }
                });
            }
        });
        for a in acts {
            match a {
                Act::Select(s) => {
                    self.doc.selection = Some(s);
                    self.doc.multi.clear();
                }
                Act::Bone(b, toggle) => self.doc.click_bone(b, toggle),
                Act::Toggle(Row::Node { index, .. }) => {
                    let id = self.doc.scene.nodes[index].id;
                    if !self.expanded_nodes.remove(&id) {
                        self.expanded_nodes.insert(id);
                    }
                }
                Act::Toggle(Row::Skeleton { index, .. }) => {
                    if !self.expanded_skeletons.remove(&index) {
                        self.expanded_skeletons.insert(index);
                    }
                }
                Act::Toggle(Row::Bone { .. }) => {}
                Act::Visible(id, v) => {
                    let r = self.doc.set_node_visible(id, v);
                    self.edit(r);
                }
                Act::Reparent(id, p) => {
                    let r = self.doc.reparent_node(id, p);
                    self.edit(r);
                    if let Some(p) = p {
                        self.expanded_nodes.insert(p);
                    }
                }
                Act::Delete(id) => {
                    self.doc.selection = Some(Selection::Node(id));
                    self.delete_selected();
                }
                Act::Rename(s) => {
                    self.doc.selection = Some(s);
                    self.buffers.rename = None; // inspector re-reads the name and focuses it
                    self.status = "Rename in the inspector (Enter to apply)".into();
                }
            }
        }
    }

    // ------------------------------------------------------------------ inspector

    /// Name field that applies on Enter / focus loss.
    fn name_field(&mut self, ui: &mut egui::Ui, sel: Selection, current: &str) {
        let buf = match &mut self.buffers.rename {
            Some((s, b)) if *s == sel => b,
            slot => {
                *slot = Some((sel, current.to_string()));
                &mut slot.as_mut().expect("just set").1
            }
        };
        let r = ui.add(egui::TextEdit::singleline(buf).desired_width(160.0));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name"));
        if r.lost_focus() {
            let name = buf.trim().to_string();
            if name.is_empty() || name == current {
                self.buffers.rename = None;
                return;
            }
            let res = match sel {
                Selection::Node(id) => self.doc.rename_node(id, name),
                Selection::Bone(b) => self.doc.rename_bone(b, name),
            };
            self.edit(res);
            self.buffers.rename = None;
        }
    }

    /// Translation / Euler XYZ degrees / scale editor. Returns the edited
    /// transform and the widget that changed it.
    fn trs_editor(&mut self, ui: &mut egui::Ui, sel: Selection, t: &Trs) -> Option<(Trs, egui::Id)> {
        let euler = match self.buffers.euler {
            Some((s, q, e)) if s == sel && q == t.r => e,
            _ => bw_math::quat_to_euler_xyz(t.r).map(f64::to_degrees),
        };
        let mut out = *t;
        let mut e = euler;
        let mut changed: Option<egui::Id> = None;
        egui::Grid::new(("trs", format!("{sel:?}"))).num_columns(4).show(ui, |ui| {
            let mut row = |ui: &mut egui::Ui, label: &str, v: &mut [f64; 3], speed: f64, suffix: &str| {
                ui.label(label);
                for (axis, x) in ["X", "Y", "Z"].iter().zip(v.iter_mut()) {
                    let r = ui.add(egui::DragValue::new(x).speed(speed).suffix(suffix).max_decimals(5)).on_hover_text(format!("{label} {axis}"));
                    if r.changed() {
                        changed = Some(r.id);
                    }
                }
                ui.end_row();
            };
            row(ui, "Translation", &mut out.t, 0.01, "");
            row(ui, "Rotation", &mut e, 0.5, "°");
            row(ui, "Scale", &mut out.s, 0.01, "");
        });
        let id = changed?;
        if e != euler {
            out.r = bw_math::quat_from_euler_xyz(e.map(f64::to_radians));
        }
        if out.s.iter().any(|s| s.abs() < 1e-9) {
            self.status = "Scale 0 is not allowed (the transform must stay invertible)".into();
            return None;
        }
        self.buffers.euler = Some((sel, out.r, e));
        Some((out, id))
    }

    fn apply_trs(&mut self, sel: Selection, t: Trs, widget: egui::Id) {
        self.doc.begin_edit("transform");
        self.buffers.tx_widget = Some(widget);
        let r = match sel {
            Selection::Node(id) => self.doc.set_node_transform(id, t),
            Selection::Bone(b) => self.doc.set_rest(b, t),
        };
        self.edit(r);
    }

    fn inspector(&mut self, ui: &mut egui::Ui) {
        ui.heading("Inspector");
        match self.doc.selection {
            None => {
                ui.label("Select a node or bone in the outliner or the viewport.");
            }
            Some(Selection::Node(id)) => self.node_inspector(ui, id),
            Some(Selection::Bone(b)) => self.bone_inspector(ui, b),
        }
    }

    fn node_inspector(&mut self, ui: &mut egui::Ui, id: NodeId) {
        let Some(node) = self.doc.node(id).cloned() else {
            self.doc.selection = None;
            return;
        };
        let sel = Selection::Node(id);
        let scene = &self.doc.scene;
        let parent = node.parent.and_then(|p| scene.nodes.iter().find(|n| n.id == p)).map_or("(scene root)".to_string(), |p| p.name.clone());
        let mesh = node.mesh.and_then(|m| scene.mesh(m)).map(|m| format!("{} ({} vertices, {} triangles)", m.name, m.positions.len(), m.indices.len() / 3));
        let skel = node.skeleton.and_then(|k| scene.skeleton(k)).map(|k| k.name.clone());
        egui::Grid::new("node").num_columns(2).show(ui, |ui| {
            ui.label("Node");
            self.name_field(ui, sel, &node.name);
            ui.end_row();
            ui.label("Id");
            ui.label(node.id.to_string());
            ui.end_row();
            ui.label("Parent");
            ui.label(parent);
            ui.end_row();
            if let Some(m) = &mesh {
                ui.label("Mesh");
                ui.label(m);
                ui.end_row();
            }
            if let Some(k) = &skel {
                ui.label("Skeleton");
                ui.label(k);
                ui.end_row();
            }
            ui.label("Visible");
            let mut v = node.visible;
            if ui.checkbox(&mut v, "").changed() {
                let r = self.doc.set_node_visible(id, v);
                self.edit(r);
            }
            ui.end_row();
        });
        if let Some(mid) = node.mesh {
            self.material_rows(ui, mid);
        }
        ui.separator();
        ui.label("Local transform");
        if let Some((t, w)) = self.trs_editor(ui, sel, &node.local) {
            self.apply_trs(sel, t, w);
        }
        ui.horizontal(|ui| {
            if ui.button("Reset transform").clicked() {
                let r = self.doc.set_node_transform(id, Trs::IDENTITY);
                self.edit(r);
            }
            if ui.add_enabled(node.parent.is_some(), egui::Button::new("Make root")).on_hover_text("Un-parent, keeping the world transform").clicked() {
                let r = self.doc.reparent_node(id, None);
                self.edit(r);
            }
            if ui.button("Delete").on_hover_text("Delete with children (Del)").clicked() {
                self.delete_selected();
            }
        });
    }

    /// The mesh's materials with their base colour texture and a button to
    /// set it from an image file (ADR-0076 amendment).
    fn material_rows(&mut self, ui: &mut egui::Ui, mesh: bw_ir::MeshId) {
        let mats = self.doc.mesh_materials(mesh);
        if mats.is_empty() {
            return;
        }
        ui.separator();
        ui.label("Materials");
        for m in mats {
            ui.horizontal(|ui| {
                let shown = if m.name.is_empty() { format!("#{}", m.index) } else { m.name.clone() };
                ui.label(shown);
                let tex = match &m.base_color {
                    Some((_, n, true)) => format!("base colour: {n}"),
                    Some((_, n, false)) => format!("base colour: {n} (missing)"),
                    None => "no base colour texture".into(),
                };
                ui.weak(tex);
                if ui.button("Set base colour texture…").on_hover_text("Load a PNG or JPEG as this material's colour texture (one undo step)").clicked()
                    && let Some(p) = rfd::FileDialog::new().add_filter("Images", &drop_files::IMAGE_EXTENSIONS).pick_file()
                {
                    self.set_texture_from(m.index, &p);
                }
            });
        }
    }

    pub fn set_texture_from(&mut self, material: usize, path: &Path) {
        match self.doc.set_base_color_texture(material, path) {
            Ok(()) => self.status = format!("Texture set from {}", path.display()),
            Err(m) => self.status = format!("Texture not set: {m}"),
        }
    }

    pub fn find_textures_in(&mut self, dir: &Path) {
        let missing = self.doc.missing_images();
        match self.doc.fill_missing_textures(dir) {
            Ok(n) => {
                self.status = format!("Found {n} of {missing} missing textures in {}", dir.display());
                self.show_report = n > 0 || missing > 0;
            }
            Err(m) => self.status = format!("Find textures failed: {m}"),
        }
    }

    fn bone_inspector(&mut self, ui: &mut egui::Ui, sel: BoneRef) {
        let Some(bone) = self.doc.bone(sel).cloned() else {
            self.doc.selection = None;
            return;
        };
        let parent = {
            let sk = &self.doc.scene.skeletons[sel.skeleton];
            usize::try_from(bone.parent_index).ok().and_then(|p| sk.bones.get(p)).map_or("(root)".to_string(), |p| p.name.clone())
        };
        // Bones `sel` may hang from: not itself and nothing below it.
        let candidates: Vec<(usize, String)> = {
            let sk = &self.doc.scene.skeletons[sel.skeleton];
            sk.bones.iter().enumerate().filter(|(i, _)| !bw_core::ops::is_descendant(sk, sel.bone, *i)).map(|(i, b)| (i, b.name.clone())).collect()
        };
        let humanoid = bone.standard_map.get("humanoid").cloned();
        let mut new_parent: Option<Option<BoneRef>> = None;
        let mut new_humanoid: Option<Option<&'static str>> = None;
        egui::Grid::new("bone").num_columns(2).show(ui, |ui| {
            ui.label("Bone");
            self.name_field(ui, Selection::Bone(sel), &bone.name);
            ui.end_row();
            ui.label("Id");
            ui.label(bone.id.to_string());
            ui.end_row();
            ui.label("Parent");
            egui::ComboBox::from_id_salt("bone_parent")
                .selected_text(&parent)
                .height(320.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(bone.parent_index < 0, "(root)").clicked() {
                        new_parent = Some(None);
                    }
                    for (i, n) in &candidates {
                        if ui.selectable_label(usize::try_from(bone.parent_index).ok() == Some(*i), n).clicked() {
                            new_parent = Some(Some(BoneRef { skeleton: sel.skeleton, bone: *i }));
                        }
                    }
                })
                .response
                .on_hover_text("The bone this one hangs from. Changing it does not move the bone. Or use Set parent in the toolbar: click the bone, then its new parent");
            ui.end_row();
            ui.label("Humanoid");
            egui::ComboBox::from_id_salt("bone_humanoid")
                .selected_text(humanoid.as_deref().unwrap_or("(none)"))
                .height(320.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(humanoid.is_none(), "(none)").clicked() {
                        new_humanoid = Some(None);
                    }
                    for h in bw_rig_engine::humanoid_map::VRM_HUMANOID_BONES {
                        let text = match self.doc.humanoid_bone(sel.skeleton, h).filter(|o| *o != sel).and_then(|o| self.doc.bone(o)) {
                            Some(o) => format!("{h} (now on {})", o.name),
                            None => h.to_string(),
                        };
                        if ui.selectable_label(humanoid.as_deref() == Some(h), text).clicked() {
                            new_humanoid = Some(Some(h));
                        }
                    }
                })
                .response
                .on_hover_text("Which body part this bone is (VRM humanoid name). Retarget matches motions by it and VRM export needs it. A name is on one bone only: picking it here takes it off the other bone");
            ui.end_row();
            ui.label("Length");
            ui.label(format!("{:.4}", bone.length));
            ui.end_row();
        });
        if let Some(p) = new_parent {
            // Named before the edit: reparenting reorders the bones.
            let to = p.and_then(|p| self.doc.bone(p)).map_or("nothing (a root)".to_string(), |b| format!("'{}'", b.name));
            let r = self.doc.set_bone_parent(sel, p);
            if r.is_ok() {
                self.status = format!("'{}' now hangs from {to}", bone.name);
            }
            self.edit(r);
        }
        if let Some(h) = new_humanoid {
            let r = self.doc.set_humanoid(sel, h);
            self.edit(r);
        }
        ui.separator();
        let posed = self.pose.as_ref().and_then(|p| p.local(sel));
        ui.label(if posed.is_some() { "Pose (local, not saved)" } else { "Rest transform (local)" });
        if let Some((t, w)) = self.trs_editor(ui, Selection::Bone(sel), &posed.unwrap_or(bone.rest_local)) {
            if let Some(p) = &mut self.pose {
                p.set_local(sel, t);
            } else {
                self.apply_trs(Selection::Bone(sel), t, w);
            }
        }
        ui.separator();
        ui.label(format!("Rotate in the bone's local frame ({ROTATE_STEP_DEG}°)"));
        let step = ROTATE_STEP_DEG.to_radians();
        for (name, axis) in [("X", [1.0, 0.0, 0.0]), ("Y", [0.0, 1.0, 0.0]), ("Z", [0.0, 0.0, 1.0])] {
            ui.horizontal(|ui| {
                for (sign, text) in [(-1.0, "−"), (1.0, "+")] {
                    if ui.button(format!("{text}{name}")).on_hover_text(format!("Rotate {text}{ROTATE_STEP_DEG}° about {name}")).clicked() {
                        self.rotate_selected(sel, axis, sign * step);
                    }
                }
            });
        }
        if posed.is_some() {
            if ui.button("Reset bone pose").on_hover_text("Back to the rest transform").clicked()
                && let Some(p) = &mut self.pose
            {
                p.set_local(sel, bone.rest_local);
            }
        } else if ui.button("Reset to bind pose").clicked() {
            let r = self.doc.reset_to_bind(sel);
            self.edit(r);
        }
        if let Some(stats) = self.doc.scene.meshes.iter().enumerate().find_map(|(i, m)| {
            m.skin.as_ref().filter(|k| self.doc.scene.skeletons.get(sel.skeleton).is_some_and(|s| s.id == k.skeleton)).and(self.view.stats.get(i).copied().flatten())
        }) && (stats.unweighted + stats.renormalized + stats.invalid_influences) > 0
        {
            ui.separator();
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Skin: {} unweighted, {} renormalised for display, {} invalid influences",
                    stats.unweighted, stats.renormalized, stats.invalid_influences
                ),
            );
        }
    }

    /// Rotate a bone about a local axis: the pose in pose mode, else the
    /// rest transform (one undo step, linked bones follow).
    pub fn rotate_selected(&mut self, b: BoneRef, axis: [f64; 3], radians: f64) {
        let Some(p) = &mut self.pose else {
            let r = self.doc.rotate_bone(b, axis, radians);
            self.edit(r);
            return;
        };
        let Some(mut t) = p.local(b) else { return };
        if let Some(q) = bw_math::quat_normalize(bw_math::quat_mul(t.r, bw_math::quat_from_axis_angle(axis, radians))) {
            t.r = q;
            p.set_local(b, t);
        }
    }

    fn report(&mut self, ui: &mut egui::Ui) {
        let Some(r) = self.doc.reports.last() else {
            ui.label("No report yet.");
            return;
        };
        ui.label(format!("{} · {}", r.operation, r.adapter));
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            egui::Grid::new("report").striped(true).num_columns(3).show(ui, |ui| {
                for e in &r.entries {
                    ui.label(format!("{:?}/{:?}", e.category, e.severity));
                    ui.label(&e.code);
                    ui.label(&e.message);
                    ui.end_row();
                }
            });
        });
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(c) = self.confirm.clone() else { return };
        let what = match &c {
            Confirm::Open(_) => "opening another file",
            Confirm::Quit => "quitting",
        };
        let mut choice = None;
        egui::Window::new("Unsaved changes").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(format!("'{}' has unsaved changes. Save them before {what}?", self.doc.title().trim_end_matches(" *")));
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    choice = Some(0);
                }
                if ui.button("Discard changes").clicked() {
                    choice = Some(1);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(2);
                }
            });
        });
        let Some(choice) = choice else { return };
        self.confirm = None;
        if choice == 0 {
            self.save();
            if self.doc.is_dirty() {
                return; // save cancelled or failed: stay
            }
        }
        if choice == 2 {
            return;
        }
        match c {
            Confirm::Open(Some(p)) => {
                self.open_path(&p);
            }
            Confirm::Open(None) => self.open_dialog(),
            Confirm::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn recovery_window(&mut self, ctx: &egui::Context) {
        if self.recoverable.is_empty() && self.recovery_broken.is_empty() {
            return;
        }
        let mut act: Option<(usize, bool)> = None;
        let mut broken_act: Option<(usize, bool)> = None;
        let mut later = false;
        egui::Window::new("Recover unsaved work").collapsible(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.label(format!("{PRODUCT} did not close properly. These autosaves can be recovered:"));
            egui::Grid::new("recover").num_columns(3).striped(true).show(ui, |ui| {
                for (i, r) in self.recoverable.iter().enumerate() {
                    let title = if r.meta.title.is_empty() { "untitled".to_string() } else { r.meta.title.clone() };
                    ui.label(format!("{title} — autosaved {}", recovery::format_utc(r.meta.saved_at)));
                    if ui.button("Recover").clicked() {
                        act = Some((i, true));
                    }
                    if ui.button("Discard").clicked() {
                        act = Some((i, false));
                    }
                    ui.end_row();
                    for w in &r.warnings {
                        ui.colored_label(ui.visuals().warn_fg_color, format!("  {w}"));
                        ui.end_row();
                    }
                }
            });
            if !self.recovery_broken.is_empty() {
                ui.separator();
                ui.label("These leftover sessions cannot be recovered (their autosave is damaged). They stay on disk until you delete them:");
                egui::Grid::new("recover_broken").num_columns(3).striped(true).show(ui, |ui| {
                    for (i, b) in self.recovery_broken.iter().enumerate() {
                        ui.label(&b.reason);
                        if ui.button("Open folder").on_hover_text(b.dir.display().to_string()).clicked() {
                            broken_act = Some((i, false));
                        }
                        if ui.button("Delete").clicked() {
                            broken_act = Some((i, true));
                        }
                        ui.end_row();
                    }
                });
            }
            if ui.button("Decide later").on_hover_text("Keep the autosaves for the next start").clicked() {
                later = true;
            }
        });
        if later {
            self.recoverable.clear();
            self.recovery_broken.clear();
        }
        if let Some((i, delete)) = broken_act {
            let b = self.recovery_broken[i].clone();
            if delete {
                match b.discard() {
                    Ok(()) => {
                        self.status = "Deleted the damaged session".into();
                        self.recovery_broken.remove(i);
                    }
                    Err(e) => self.status = format!("Delete failed: {e}"),
                }
            } else if let Err(e) = bw_platform::open_folder(&b.dir) {
                self.status = format!("Could not open {}: {e}", b.dir.display());
            }
        }
        if let Some((i, recover)) = act {
            let r = self.recoverable[i].clone();
            if recover {
                if self.doc.is_dirty() {
                    self.status = "Save or discard the current document first".into();
                    return;
                }
                self.recover(&r);
            } else {
                match r.discard() {
                    Ok(()) => self.status = format!("Discarded the autosave of '{}'", r.meta.title),
                    Err(e) => self.status = format!("Discard failed: {e}"),
                }
                self.recoverable.remove(i);
            }
        }
    }

    // ------------------------------------------------------------------ viewport

    fn viewport(&mut self, ui: &mut egui::Ui, render: Option<&RenderState>) {
        self.gizmo_toolbar(ui);
        let size = ui.available_size();
        self.gizmo.view_pts = Some(Vec2::new(size.x, size.y));
        let tex = render.and_then(|rs| {
            let ppp = ui.ctx().pixels_per_point();
            let px = [((size.x * ppp).round() as u32).max(1), ((size.y * ppp).round() as u32).max(1)];
            self.render_viewport(rs, px)
        });
        // Images decode on a worker thread: keep painting until they are in.
        if self.gpu.as_ref().is_some_and(|g| g.viewport.textures_pending() > 0) {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        let resp = match tex {
            Some(tex) => {
                let resp = ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(tex, size)).sense(egui::Sense::click_and_drag()));
                if let Some(first) = self.texture_warnings.first() {
                    let more = if self.texture_warnings.len() > 1 { format!(" (+{} more)", self.texture_warnings.len() - 1) } else { String::new() };
                    ui.painter().text(
                        resp.rect.left_bottom() + egui::vec2(8.0, -8.0),
                        egui::Align2::LEFT_BOTTOM,
                        format!("Texture warning: {first}{more}"),
                        egui::FontId::proportional(12.0),
                        ui.visuals().warn_fg_color,
                    );
                }
                resp
            }
            None => {
                let resp = ui.allocate_response(size, egui::Sense::click_and_drag());
                ui.painter().text(
                    resp.rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "No GPU renderer available: the viewport is disabled.",
                    egui::FontId::proportional(14.0),
                    ui.visuals().weak_text_color(),
                );
                resp
            }
        };
        // Screen readers get a text summary of what the viewport shows (§13).
        let summary = self.viewport_summary(tex.is_some());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, &summary));
        self.viewport_input(ui, &resp, Vec2::new(size.x, size.y));
        self.draw_instructions(ui, resp.rect);
    }

    /// Accessible description of the viewport contents and selection.
    pub fn viewport_summary(&self, rendering: bool) -> String {
        let s = &self.doc.scene;
        let bones: usize = s.skeletons.iter().map(|k| k.bones.len()).sum();
        let mut t = format!("3D viewport: {} meshes, {} skeletons, {bones} bones", self.view.items.len(), s.skeletons.len());
        let selected = match self.doc.selection {
            Some(Selection::Bone(b)) => self.doc.bone(b).map(|b| format!(". Selected bone: {}", b.name)),
            Some(Selection::Node(n)) => self.doc.node(n).map(|n| format!(". Selected node: {}", n.name)),
            None => None,
        };
        t.push_str(selected.as_deref().unwrap_or(". Nothing selected"));
        if !rendering {
            t.push_str(". Rendering unavailable");
        }
        t
    }

    fn viewport_input(&mut self, ui: &egui::Ui, resp: &egui::Response, size: Vec2) {
        let d = resp.drag_delta();
        let d = Vec2::new(d.x, d.y);
        let shift = ui.input(|i| i.modifiers.shift);
        let mut painted = self.paint_input(ui, resp, size) || self.sculpt_input(ui, resp, size);
        // The gizmo comes before camera and picking; a click on a handle
        // must not select what is behind it.
        // Skeleton Edit (click to place, Alt+drag a joint) before the gizmo.
        painted = painted || self.draw_input(ui, resp, size);
        let gizmo = !painted && self.gizmo_input(ui, resp, size);
        painted |= gizmo;
        if painted {
        } else if resp.dragged_by(egui::PointerButton::Primary) && !shift {
            self.camera.orbit(d);
        } else if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) || (resp.dragged_by(egui::PointerButton::Primary) && shift) {
            self.camera.pan(d, size.y);
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.camera.zoom(scroll / 50.0);
            }
        }
        if resp.clicked()
            && !painted
            && let Some(p) = resp.interact_pointer_pos()
        {
            let local = p - resp.rect.min;
            let local = Vec2::new(local.x, local.y);
            if !self.place_fit_landmark_at(local, size) && !self.place_landmark_at(local, size) {
                let toggle = ui.input(|i| i.modifiers.command);
                self.select_at_toggle(local, size, toggle);
            }
        }
    }

    /// Viewport click: a bone within the pick radius wins, else the nearest
    /// mesh under the cursor, else nothing.
    pub fn select_at(&mut self, cursor: Vec2, size: Vec2) {
        self.select_at_toggle(cursor, size, false);
    }

    /// Viewport click; `toggle` (Ctrl) adds or removes a bone from the
    /// selection instead of replacing it.
    pub fn select_at_toggle(&mut self, cursor: Vec2, size: Vec2, toggle: bool) {
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        match self.view.pick_bone(&self.camera, cursor, size, PICK_RADIUS_PX) {
            Some(b) => self.doc.click_bone(b, toggle),
            None if toggle => {}
            None => {
                self.doc.multi.clear();
                self.doc.selection = self.view.pick_mesh(&self.doc.scene, &self.camera, cursor, size).map(Selection::Node);
            }
        }
    }

    /// Tests: render the viewport now (as the dock does later in a frame)
    /// and read its colour target back as tightly packed RGBA8.
    #[cfg(test)]
    pub(crate) fn render_viewport_pixels(&mut self, rs: &RenderState, px: [u32; 2]) -> Option<Vec<u8>> {
        self.render_viewport(rs, px)?;
        let t = self.gpu.as_ref()?.viewport.color_texture()?;
        bw_render::read_rgba8(&rs.device, &rs.queue, t).ok()
    }

    /// Tests: the last rendered viewport image (RGBA8), if any.
    #[cfg(test)]
    pub(crate) fn viewport_pixels(&self, rs: &RenderState) -> Option<Vec<u8>> {
        let t = self.gpu.as_ref()?.viewport.color_texture()?;
        bw_render::read_rgba8(&rs.device, &rs.queue, t).ok()
    }

    fn render_viewport(&mut self, rs: &RenderState, px: [u32; 2]) -> Option<egui::TextureId> {
        // The menu and shortcuts run after `show` evaluated the scene: a
        // document opened there (File > Open, Ctrl+O) must be evaluated
        // before its meshes are uploaded, or they are uploaded from the
        // previous document's view (empty) and never drawn. No-op when
        // nothing changed.
        self.evaluate();
        self.update_heatmap();
        let gizmo_lines = self.gizmo_lines(px);
        let fit_markers = self.fit_marker_lines();
        let draw_lines = self.draw_lines(self.view.bounds().map_or(1.0, |(lo, hi)| (hi - lo).max_element().max(1e-3)));
        let (device, queue) = (&rs.device, &rs.queue);
        let gpu = self.gpu.get_or_insert_with(|| Gpu {
            viewport: Viewport::new(device),
            handles: Vec::new(),
            texture: None,
            generation: 0,
            uploaded: None,
            layout: Vec::new(),
            vertices_revision: None,
            content_key: None,
        });
        let revision = self.view_revision;
        let scene = &self.doc.scene;
        let textured_vertices = |view: &SceneView, i: usize| {
            let mut v = view.vertices(i);
            crate::scene_materials::fill_uvs(&mut v, &scene.meshes[i]);
            v
        };
        let layout: Vec<(bw_ir::MeshId, usize, usize)> = scene.meshes.iter().map(|m| (m.id, m.positions.len(), m.indices.len())).collect();
        if gpu.uploaded != Some(self.epoch) || gpu.layout != layout {
            gpu.layout = layout;
            gpu.viewport.clear_meshes();
            gpu.handles = (0..scene.meshes.len())
                .map(|i| {
                    let m = &scene.meshes[i];
                    (!m.positions.is_empty()).then(|| gpu.viewport.upload_mesh(device, &textured_vertices(&self.view, i), &m.indices))
                })
                .collect();
            gpu.uploaded = Some(self.epoch);
            gpu.vertices_revision = Some(revision);
            gpu.content_key = None; // the parts belong to the handles just made
        } else if gpu.vertices_revision != Some(revision) {
            for (i, h) in gpu.handles.iter().enumerate() {
                if let Some(h) = h {
                    gpu.viewport.update_vertices(queue, *h, &textured_vertices(&self.view, i));
                }
            }
            gpu.vertices_revision = Some(revision);
        }
        // Images, materials and the per-material runs of each mesh follow
        // the document; unchanged images are neither re-hashed into new
        // textures nor decoded again (the renderer keys them by content).
        let content_key = (self.epoch, self.doc.history.revision());
        if gpu.content_key != Some(content_key) {
            gpu.viewport.set_images(device, &crate::scene_materials::image_inputs(scene));
            gpu.viewport.set_materials(&crate::scene_materials::material_descs(scene));
            for (m, h) in scene.meshes.iter().zip(&gpu.handles) {
                if let Some(h) = h {
                    gpu.viewport.set_mesh_parts(*h, &crate::scene_materials::mesh_parts(m, scene.materials.len()));
                }
            }
            gpu.content_key = Some(content_key);
        }
        gpu.viewport.set_textures_enabled(self.settings.show_textures);

        let selected = self.doc.selected_node();
        let paint_mi = self.paint.as_ref().and_then(|p| self.doc.mesh_index(p.mesh));
        let instances: Vec<MeshInstance> = self
            .view
            .items
            .iter()
            .filter_map(|it| {
                let h = (*gpu.handles.get(it.mesh_index)?)?;
                let mut inst = MeshInstance::new(h, it.model, crate::scene_materials::NO_MATERIAL_COLOR);
                if paint_mi == Some(it.mesh_index) {
                    // The heatmap carries the colour: one plain white draw.
                    inst.color = [1.0; 4];
                } else {
                    inst.materials = true;
                    if selected == Some(it.node) {
                        // Selection tint: halfway to the bone highlight orange.
                        inst.highlight = [1.0, 0.6, 0.0, 0.5];
                    }
                }
                Some(inst)
            })
            .collect();
        let extent = self.view.bounds().map_or(1.0, |(lo, hi)| (hi - lo).max_element().max(1e-3));
        let step = 10f32.powf((extent / 10.0).log10().round());
        let grid = ground_grid(20, step);
        let mut overlay = self.view.bone_lines(scene, &self.doc.selected_bones());
        if self.skin.show_envelopes {
            overlay.extend(self.view.envelope_lines(scene, self.doc.selected_bone()));
        }
        if self.rig.show_limits {
            overlay.extend(self.view.limit_lines(scene, self.doc.selected_bone()));
        }
        if let Some((c, r)) = self.skin.brush_cursor {
            overlay.extend(crate::scene_view::brush_lines(c, r, [1.0, 1.0, 1.0, 0.8]));
        }
        if self.workflow.show_landmarks {
            // Template landmarks (spec §6.2.1 Guided Preset markers): placed
            // ones green, defaults grey, the one being placed orange.
            let r = 0.015 * self.workflow.template_size() as f32;
            overlay.extend(crate::scene_view::landmark_lines(&self.workflow.landmark_markers(), self.workflow.placing.as_deref(), r));
        }
        // Fit skeleton to model landmarks, the same way (ADR-0073).
        overlay.extend(fit_markers);
        overlay.extend(self.assist.preview_lines(extent));
        overlay.extend(gizmo_lines);
        overlay.extend(draw_lines);
        let aspect = px[0] as f32 / px[1] as f32;
        let frame = Frame {
            view_proj: self.camera.view_proj(aspect),
            light_dir: (self.camera.target - self.camera.eye()).normalize_or(Vec3::NEG_Z),
            clear: [0.06, 0.065, 0.075, 1.0],
            meshes: &instances,
            lines: &grid,
            overlay: &overlay,
        };
        gpu.viewport.render(device, queue, px, &frame);

        let warnings = gpu.viewport.texture_warnings();
        if warnings != self.texture_warnings {
            if let Some(first) = warnings.first() {
                let more = if warnings.len() > 1 { format!(" (+{} more)", warnings.len() - 1) } else { String::new() };
                self.status = format!("Textures: {first}{more}");
            }
            self.texture_warnings = warnings;
        }

        let view = gpu.viewport.color_view()?;
        if gpu.texture.is_none() || gpu.generation != gpu.viewport.generation() {
            let mut r = rs.renderer.write();
            match gpu.texture {
                Some(id) => r.update_egui_texture_from_wgpu_texture(device, view, wgpu::FilterMode::Linear, id),
                None => gpu.texture = Some(r.register_native_texture(device, view, wgpu::FilterMode::Linear)),
            }
            gpu.generation = gpu.viewport.generation();
        }
        gpu.texture
    }
}

#[path = "dock.rs"]
pub mod dock;
pub use dock::Tab;
#[path = "rig_panel.rs"]
mod rig_panel;
#[path = "rig_panel_drivers.rs"]
mod rig_panel_drivers;
#[path = "rig_panel_sculpt.rs"]
mod rig_panel_sculpt;
use rig_panel_sculpt::SculptDrag;
#[path = "skin_panel.rs"]
mod skin_panel;
#[path = "workflow_panel.rs"]
mod workflow_panel;
#[path = "plugin_manager.rs"]
mod plugin_manager;
pub use plugin_manager::suggester_lines;
#[path = "assist_panel.rs"]
mod assist_panel;
#[path = "vrm_panel.rs"]
mod vrm_panel;
#[path = "retarget_panel.rs"]
pub mod retarget_panel;
#[path = "export_panel.rs"]
pub mod export_panel;
#[path = "batch_export_panel.rs"]
pub mod batch_export_panel;
#[path = "crash_notice.rs"]
mod crash_notice;
#[path = "grid_notice.rs"]
mod grid_notice;
#[path = "zip_picker.rs"]
pub mod zip_picker;
#[path = "drop_files.rs"]
pub mod drop_files;
#[path = "settings_window.rs"]
mod settings_window;
#[path = "gizmo_mode.rs"]
mod gizmo_mode;
#[path = "bone_draw.rs"]
pub(crate) mod bone_draw;
pub use assist_panel::AssistUi;
pub use plugin_manager::PendingInstall;
pub use skin_panel::{TABLE_PAGE, TableFilter};
pub use rig_panel::{bone_ends, set_main_target, unique_bone_name};

/// Keyboard viewport step: arrows orbit by this many "pixels" of mouse
/// drag (≈ 8.6°), Shift+arrows pan by 1/20 of the view height.
const VIEW_KEY_ORBIT_PX: f32 = 15.0;
const VIEW_KEY_PAN_PX: f32 = 20.0;
const VIEW_KEY_PAN_HEIGHT: f32 = 400.0;

/// (orbit delta, pan delta, zoom steps) from the arrow and +/- keys
/// pressed this frame: arrows orbit, Shift+arrows pan, +/= and - zoom.
pub fn viewport_keys(i: &egui::InputState) -> (Vec2, Vec2, f32) {
    use crate::shortcuts::{Action, viewport_action};
    let (mut orbit, mut pan, mut zoom) = (Vec2::ZERO, Vec2::ZERO, 0.0);
    // Modifiers are read from each key event (like `consume_shortcut`).
    for e in &i.events {
        let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { continue };
        if modifiers.command || modifiers.alt || modifiers.ctrl {
            continue;
        }
        let step = match viewport_action(*key, *modifiers) {
            Some(Action::OrbitLeft) => (Vec2::new(-1.0, 0.0), false),
            Some(Action::OrbitRight) => (Vec2::new(1.0, 0.0), false),
            Some(Action::OrbitUp) => (Vec2::new(0.0, -1.0), false),
            Some(Action::OrbitDown) => (Vec2::new(0.0, 1.0), false),
            Some(Action::PanLeft) => (Vec2::new(-1.0, 0.0), true),
            Some(Action::PanRight) => (Vec2::new(1.0, 0.0), true),
            Some(Action::PanUp) => (Vec2::new(0.0, -1.0), true),
            Some(Action::PanDown) => (Vec2::new(0.0, 1.0), true),
            Some(Action::ZoomIn) => {
                zoom += 1.0;
                continue;
            }
            Some(Action::ZoomOut) => {
                zoom -= 1.0;
                continue;
            }
            _ => continue,
        };
        if step.1 {
            pan += step.0 * VIEW_KEY_PAN_PX;
        } else {
            orbit += step.0 * VIEW_KEY_ORBIT_PX;
        }
    }    (orbit, pan, zoom)
}

fn with_extension(p: PathBuf, ext: &str) -> PathBuf {
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) { p } else { p.with_extension(ext) }
}

/// The eframe application wrapper.
pub struct StudioApp {
    pub studio: Studio,
}

impl eframe::App for StudioApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.studio.show(ui, frame.wgpu_render_state());
    }

    fn on_exit(&mut self) {
        self.studio.flush_layout();
        // Clean exit: remove the unclean-exit marker (ADR-0034).
        if let Some(s) = self.studio.crash_session.take() {
            s.end();
        }
    }
}
