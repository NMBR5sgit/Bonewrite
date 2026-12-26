//! Assist panel (spec §11 Stage A/B, M7): review automation proposals.
//! Each proposal shows its confidence, metrics, evidence and warnings and a
//! viewport preview that never touches the document. Accept applies it as
//! one undo step; the result is then edited with the normal tools.

use super::Studio;
use bw_autorig::analysis::MeshAnalysis;
use bw_autorig::learned::{LearnedSettings, SuggestionInput};
use bw_autorig::suite::SuiteOutput;
use bw_autorig::{AutoError, Confidence, Limits, Proposal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;
use bw_render::LineVertex;

use eframe::egui;

/// Proposals under review and the analyses that produced nothing.
#[derive(Default)]
pub struct AssistUi {
    pub proposals: Vec<Proposal>,
    /// (analysis, why it produced nothing).
    pub failures: Vec<(String, String)>,
    /// Index into `proposals` previewed in the viewport.
    pub selected: Option<usize>,
    pub show_preview: bool,
    /// Document revision the proposals were computed for; they are marked
    /// stale when the document changes.
    pub computed_for: Option<u64>,
    /// Statistics of the analysed mesh from the last Analyse run.
    pub analysis: Option<MeshAnalysis>,
    /// The Analyse run in progress (ADR-0041).
    pub job: Option<AnalysisJob>,
    /// A skeleton suggestion from an external rigger (ADR-0066), given to
    /// every Analyse run until it is forgotten.
    pub suggestion: Option<LoadedSuggestion>,
    /// Suggester plugin chosen in the panel (ABI v4, ADR-0066 slice 2).
    pub suggester: Option<String>,
    /// Its options as JSON text (validated against its schema on Run).
    pub suggester_options: String,
    /// Report of the last suggester run (kept when it failed).
    pub suggester_report: Option<bw_core::FidelityReport>,
}

/// A `bonewrite.suggestion/1` document loaded into the Assist panel.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedSuggestion {
    /// File name (or suggester plugin) shown in the panel.
    pub name: String,
    pub input: SuggestionInput,
    /// The mesh a suggester ran on: Analyse uses it when no mesh is
    /// selected and the intake refuses the suggestion for any other mesh.
    /// `None` for a loaded file.
    pub mesh: Option<bw_ir::MeshId>,
}

/// An Analyse run on a worker thread: it analyses a copy of the scene, so
/// the document stays editable; Cancel stops it at the next check.
pub struct AnalysisJob {
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<SuiteOutput, AutoError>>,
    /// Document epoch and revision the copy was taken at.
    epoch: u64,
    revision: u64,
    pub started: Instant,
}

const PREVIEW_BONE: [f32; 4] = [0.2, 0.85, 1.0, 1.0];
const PREVIEW_POINT: [f32; 4] = [1.0, 0.35, 0.9, 1.0];
const PREVIEW_PLANE: [f32; 4] = [0.4, 0.6, 1.0, 0.7];

fn v3(p: [f64; 3]) -> glam::Vec3 {
    glam::Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32)
}

impl AssistUi {
    pub fn current(&self) -> Option<&Proposal> {
        self.selected.and_then(|i| self.proposals.get(i))
    }

    /// Viewport lines for the selected proposal: bones as segments,
    /// points as small markers, the plane as a square of size `extent`.
    pub fn preview_lines(&self, extent: f32) -> Vec<LineVertex> {
        let mut out = Vec::new();
        let Some(p) = self.current().filter(|_| self.show_preview) else { return out };
        let line = |out: &mut Vec<LineVertex>, a: glam::Vec3, b: glam::Vec3, color: [f32; 4]| {
            out.push(LineVertex { position: a.into(), color });
            out.push(LineVertex { position: b.into(), color });
        };
        for b in &p.preview.bones {
            line(&mut out, v3(b.head), v3(b.tail), PREVIEW_BONE);
        }
        for (_, pt) in &p.preview.points {
            out.extend(crate::scene_view::brush_lines(v3(*pt), 0.01 * extent, PREVIEW_POINT));
        }
        if let Some(plane) = &p.preview.plane {
            let n = v3(plane.normal).normalize_or(glam::Vec3::X);
            let c = n * plane.offset as f32;
            let u = n.any_orthonormal_vector() * 0.6 * extent;
            let w = n.cross(u);
            let q = [c + u + w, c - u + w, c - u - w, c + u - w];
            for i in 0..4 {
                line(&mut out, q[i], q[(i + 1) % 4], PREVIEW_PLANE);
            }
        }
        out
    }
}

impl Studio {
    /// Show these proposals (best first) and failures; the first one is
    /// selected for preview.
    pub fn set_proposals(&mut self, mut proposals: Vec<Proposal>, failures: Vec<(String, String)>) {
        bw_autorig::rank(&mut proposals);
        self.assist.selected = if proposals.is_empty() { None } else { Some(0) };
        self.assist.proposals = proposals;
        self.assist.failures = failures;
        self.assist.show_preview = true;
        self.assist.computed_for = Some(self.doc.history.revision());
    }

    /// Apply proposal `i` as one undo step. It leaves the list (the others
    /// may no longer fit the changed scene and are marked stale).
    pub fn accept_proposal(&mut self, i: usize) -> bool {
        let Some(p) = self.assist.proposals.get(i).cloned() else { return false };
        match self.doc.run(p.cmd) {
            Ok(()) => {
                self.assist.proposals.remove(i);
                self.assist.selected = None;
                self.status = format!("Applied: {} (one undo step; edit it with the rig tools)", p.label);
                true
            }
            Err(e) => {
                self.status = format!("Could not apply {}: {e}", p.label);
                false
            }
        }
    }

    pub fn reject_proposal(&mut self, i: usize) {
        if i < self.assist.proposals.len() {
            let p = self.assist.proposals.remove(i);
            self.status = format!("Dismissed: {}", p.label);
            self.assist.selected = match self.assist.selected {
                Some(s) if s == i => None,
                Some(s) if s > i => Some(s - 1),
                s => s,
            };
        }
    }

    /// The mesh of the selected node, if it has one.
    fn selected_mesh(&self) -> Option<bw_ir::MeshId> {
        match self.doc.selection {
            Some(crate::document::Selection::Node(n)) => self.doc.scene.nodes.iter().find(|x| x.id == n).and_then(|x| x.mesh),
            _ => None,
        }
    }

    /// Run every analyser (`bw_autorig::suite`) on the selected node's mesh,
    /// or on the first mesh with triangles, and wait for the results (tests,
    /// headless use; the Analyse button uses [`Studio::start_analysis`]).
    /// Returns false when nothing was proposed (the reason is in the status).
    pub fn analyse(&mut self) -> bool {
        self.start_analysis() && self.poll_analysis(true) == Some(true)
    }

    /// Start Analyse on a worker thread with a copy of the scene. Returns
    /// false when a run is already in progress or the thread cannot start.
    pub fn start_analysis(&mut self) -> bool {
        self.start_analysis_with(Arc::new(AtomicBool::new(false)))
    }

    /// [`Studio::start_analysis`] with the run's cancel flag (tests pass one
    /// that is already set, which makes cancellation deterministic).
    pub(crate) fn start_analysis_with(&mut self, cancel: Arc<AtomicBool>) -> bool {
        if self.assist.job.is_some() {
            self.status = "Analyse is already running".into();
            return false;
        }
        let scene = self.doc.scene.clone();
        let mesh = self.selected_mesh().or_else(|| self.assist.suggestion.as_ref().and_then(|s| s.mesh));
        let suggestion = self.assist.suggestion.as_ref().map(|s| s.input.clone());
        let limits = Limits { cancel: Some(cancel.clone()), ..Default::default() };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("bonewrite-analyse".into()).spawn(move || {
            let _ = tx.send(bw_autorig::suite::propose_with(&scene, mesh, &bw_autorig::suite::KINDS, suggestion.as_ref(), &limits));
        });
        if let Err(e) = spawned {
            self.status = format!("Could not start Analyse: {e}");
            return false;
        }
        self.assist.job = Some(AnalysisJob { cancel, rx, epoch: self.epoch, revision: self.doc.history.revision(), started: Instant::now() });
        self.status = "Analysing…".into();
        true
    }

    /// Install a run whose result the test sends (deterministic timing).
    #[cfg(test)]
    pub(crate) fn test_analysis_job(&mut self) -> (mpsc::Sender<Result<SuiteOutput, AutoError>>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.assist.job = Some(AnalysisJob { cancel: cancel.clone(), rx, epoch: self.epoch, revision: self.doc.history.revision(), started: Instant::now() });
        (tx, cancel)
    }
    pub fn cancel_analysis(&mut self) {
        if let Some(j) = &self.assist.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn analysis_running(&self) -> bool {
        self.assist.job.is_some()
    }

    /// Take the result of a finished run; `block` waits for it. `None` while
    /// it runs (or when none runs); `Some(true)` when proposals were shown.
    /// A result for a document that was replaced (New/Open) is discarded; a
    /// result for an edited document is shown and marked stale.
    pub fn poll_analysis(&mut self, block: bool) -> Option<bool> {
        let job = self.assist.job.as_ref()?;
        let r = if block {
            job.rx.recv().map_err(|_| ())
        } else {
            match job.rx.try_recv() {
                Ok(r) => Ok(r),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => Err(()),
            }
        };
        let job = self.assist.job.take()?;
        match r {
            Err(()) => {
                self.status = "Analyse failed: the worker stopped unexpectedly; nothing changed".into();
                Some(false)
            }
            Ok(Err(AutoError::Cancelled)) => {
                self.status = "Analyse cancelled; nothing changed".into();
                Some(false)
            }
            Ok(_) if job.epoch != self.epoch => {
                self.status = "A different document was opened while analysing; result discarded".into();
                Some(false)
            }
            Ok(Ok(out)) => {
                let n = out.proposals.len();
                self.set_proposals(out.proposals, out.failures);
                self.assist.computed_for = Some(job.revision);
                self.assist.analysis = out.analysis;
                self.status = format!("Analysed: {n} proposal(s); review them in the Assist panel");
                Some(true)
            }
            Ok(Err(e)) => {
                self.set_proposals(Vec::new(), vec![("analysis".into(), e.to_string())]);
                self.assist.computed_for = Some(job.revision);
                self.assist.analysis = None;
                self.status = format!("Nothing to analyse: {e}");
                Some(false)
            }
        }
    }

    /// Use `json` (a `bonewrite.suggestion/1` document named `name`) in
    /// every Analyse run from now on, and start one. A problem with the
    /// document is listed under Not proposed as `learned`, with its JSON
    /// path; the other analysers still run. Nothing is fetched.
    pub fn load_suggestion(&mut self, name: &str, json: String) -> bool {
        self.use_suggestion(name, json, None)
    }

    fn use_suggestion(&mut self, name: &str, json: String, mesh: Option<bw_ir::MeshId>) -> bool {
        let use_suggested_weights = self.assist.suggestion.as_ref().is_some_and(|s| s.input.settings.use_suggested_weights);
        let settings = LearnedSettings { use_suggested_weights, ..LearnedSettings::default() };
        self.assist.suggestion = Some(LoadedSuggestion { name: name.to_string(), input: SuggestionInput { json, settings }, mesh });
        self.start_analysis()
    }

    /// Installed suggester plugins the registry can run, as (id, name).
    pub fn suggesters(&self) -> Vec<(String, String)> {
        self.registry.plugins().iter().filter(|p| p.has_suggester()).map(|p| (p.id().to_string(), p.manifest.name.clone())).collect()
    }

    /// Run the chosen suggester (ADR-0066 slice 2) on the selected node's
    /// mesh, or the first mesh with triangles, and use its answer exactly
    /// like a loaded file. It runs in `bonewrite-worker` (the registry
    /// never loads a suggester in this process), so a crash or timeout is a
    /// report here and the Studio carries on.
    pub fn run_suggester(&mut self) -> bool {
        if self.analysis_running() {
            self.status = "Analyse is already running".into();
            return false;
        }
        let Some(id) = self.assist.suggester.clone() else {
            self.status = "Choose a suggester first".into();
            return false;
        };
        let mesh = match bw_autorig::suite::analysed_mesh(&self.doc.scene, self.selected_mesh()) {
            Ok(m) => m,
            Err(e) => {
                self.status = format!("Cannot run {id}: {e}");
                return false;
            }
        };
        let options = Some(self.assist.suggester_options.trim().to_string()).filter(|o| !o.is_empty());
        let op = bw_plugin_host::OpOptions { plugin_id: Some(id.clone()), options_json: options, ..Default::default() };
        match self.registry.suggest(&self.doc.scene, mesh, op) {
            Ok(o) => {
                self.assist.suggester_report = Some(o.report);
                self.use_suggestion(&id, o.json, Some(mesh))
            }
            Err(e) => {
                self.assist.suggester_report = match &e {
                    bw_plugin_host::HostError::Plugin { report, .. } => Some(report.clone()),
                    _ => None,
                };
                self.status = format!("Suggester {id} failed: {e}; nothing changed");
                false
            }
        }
    }

    fn suggester_row(&mut self, ui: &mut egui::Ui) {
        let list = self.suggesters();
        if list.is_empty() {
            return;
        }
        if self.assist.suggester.as_ref().is_none_or(|s| !list.iter().any(|(id, _)| id == s)) {
            self.assist.suggester = list.first().map(|(id, _)| id.clone());
        }
        let running = self.analysis_running();
        ui.horizontal(|ui| {
            ui.label("Suggester:");
            let shown = self.assist.suggester.as_ref().and_then(|s| list.iter().find(|(id, _)| id == s)).map(|(_, n)| n.clone()).unwrap_or_default();
            egui::ComboBox::from_id_salt("assist_suggester").width(200.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                for (id, name) in &list {
                    ui.selectable_value(&mut self.assist.suggester, Some(id.clone()), format!("{name} ({id})"));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Options (JSON):");
            ui.add(egui::TextEdit::singleline(&mut self.assist.suggester_options).hint_text("{}").desired_width(200.0));
        });
        let run = ui
            .add_enabled(!running, egui::Button::new("Run suggester"))
            .on_hover_text("Run the chosen suggester plugin on the selected (or first) mesh, in bonewrite-worker, and propose its skeleton like a loaded suggestion")
            .clicked();
        if let Some(r) = &self.assist.suggester_report {
            for e in r.entries.iter().filter(|e| matches!(e.category, bw_core::Category::Error | bw_core::Category::Warning)).take(6) {
                ui.small(format!("{}: {}", e.code, e.message));
            }
        }
        if run {
            self.run_suggester();
        }
    }

    /// [`Studio::load_suggestion`] from a local file.
    pub fn load_suggestion_file(&mut self, path: &std::path::Path) -> bool {
        match bw_autorig::learned::read_file(path, LearnedSettings::default().max_json_bytes) {
            Ok(json) => {
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                self.load_suggestion(&name, json)
            }
            Err(e) => {
                self.status = format!("Cannot load the skeleton suggestion: {e}");
                false
            }
        }
    }

    /// Stop giving the suggestion to Analyse (proposals already shown stay).
    pub fn forget_suggestion(&mut self) {
        if let Some(s) = self.assist.suggestion.take() {
            self.status = format!("Skeleton suggestion {} forgotten; Analyse runs without it", s.name);
        }
    }

    fn suggestion_row(&mut self, ui: &mut egui::Ui) {
        let running = self.analysis_running();
        let mut load = false;
        let mut forget = false;
        ui.horizontal(|ui| {
            load = ui
                .add_enabled(!running, egui::Button::new("Load skeleton suggestion…"))
                .on_hover_text("Read a bonewrite.suggestion/1 JSON file written by an external rigger you ran yourself, and propose it as an editable skeleton. Bonewrite measures it itself; nothing is downloaded")
                .clicked();
            if self.assist.suggestion.is_some() {
                forget = ui.button("Forget suggestion").on_hover_text("Analyse without the suggestion from now on").clicked();
            }
        });
        if let Some(s) = &mut self.assist.suggestion {
            ui.label(format!("Suggestion: {}", s.name));
            ui.checkbox(&mut s.input.settings.use_suggested_weights, "Use suggested weights")
                .on_hover_text("After the suggested skeleton is accepted, Analyse proposes the suggestion's own weights (checked; rejected ones fall back to automatic weights)");
            ui.small("Bonewrite did not produce or verify the model; its licence and training data are your responsibility.");
        }
        if forget {
            self.forget_suggestion();
        } else if load && let Some(p) = rfd::FileDialog::new().add_filter("Skeleton suggestion (JSON)", &["json"]).pick_file() {
            self.load_suggestion_file(&p);
        }
    }

    /// True when the document changed after the proposals were computed.
    pub fn proposals_stale(&self) -> bool {
        self.assist.computed_for.is_some_and(|r| r != self.doc.history.revision())
    }

    pub(crate) fn assist_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Assist");
        ui.label("Suggestions you review before anything changes. Accepting is one undo step.");
        ui.horizontal(|ui| {
            let running = self.analysis_running();
            if ui
                .add_enabled(!running, egui::Button::new("Analyse"))
                .on_hover_text("Suggest symmetry, a skeleton, a humanoid rig, rigid parts and weights for the selected (or first) mesh")
                .clicked()
            {
                self.start_analysis();
            }
            ui.checkbox(&mut self.assist.show_preview, "Preview in viewport");
        });
        self.suggestion_row(ui);
        self.suggester_row(ui);
        if let Some(job) = &self.assist.job {
            let secs = job.started.elapsed().as_secs();
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Analysing… {secs} s (you can keep working)"));
                cancel = ui.button("Cancel").on_hover_text("Stop the analysis; nothing changes").clicked();
            });
            if cancel {
                self.cancel_analysis();
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(a) = &self.assist.analysis {
            ui.label(format!("{} vertices ({} welded), {} triangles, {} island(s)", a.vertices, a.welded_vertices, a.triangles, a.islands));
            for q in &a.quality {
                ui.colored_label(ui.visuals().warn_fg_color, q);
            }
        }
        if self.proposals_stale() && !self.assist.proposals.is_empty() {
            ui.colored_label(ui.visuals().warn_fg_color, "The scene changed since these were computed; analyse again.");
        }
        ui.separator();
        let mut accept = None;
        let mut reject = None;
        egui::ScrollArea::vertical().id_salt("assist").show(ui, |ui| {
            if self.assist.proposals.is_empty() {
                ui.label("No proposals.");
            }
            for (i, p) in self.assist.proposals.iter().enumerate() {
                let level = p.level();
                let color = match level {
                    Confidence::High => egui::Color32::from_rgb(90, 200, 110),
                    Confidence::Medium => egui::Color32::from_rgb(220, 180, 60),
                    Confidence::Low => egui::Color32::from_rgb(230, 90, 80),
                };
                ui.horizontal(|ui| {
                    let sel = self.assist.selected == Some(i);
                    if ui.selectable_label(sel, &p.label).clicked() {
                        self.assist.selected = Some(i);
                    }
                    ui.colored_label(color, format!("{} ({:.0}%)", level.label(), p.confidence * 100.0));
                });
                if self.assist.selected == Some(i) {
                    ui.indent(("proposal", i), |ui| {
                        for e in &p.evidence {
                            ui.label(format!("• {e}"));
                        }
                        for w in &p.warnings {
                            ui.colored_label(ui.visuals().warn_fg_color, format!("⚠ {w}"));
                        }
                        egui::Grid::new(("metrics", i)).striped(true).show(ui, |ui| {
                            for m in &p.metrics {
                                ui.label(&m.id).on_hover_text(&m.note);
                                ui.label(if m.unit.is_empty() { format!("{:.4}", m.value) } else { format!("{:.4} {}", m.value, m.unit) });
                                ui.end_row();
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui.button("Accept").clicked() {
                                accept = Some(i);
                            }
                            if ui.button("Dismiss").clicked() {
                                reject = Some(i);
                            }
                        });
                    });
                }
            }
            if !self.assist.failures.is_empty() {
                ui.separator();
                ui.strong("Not proposed");
                for (what, why) in &self.assist.failures {
                    ui.label(format!("{what}: {why}"));
                }
            }
        });
        if let Some(i) = accept {
            self.accept_proposal(i);
        } else if let Some(i) = reject {
            self.reject_proposal(i);
        }
    }
}
