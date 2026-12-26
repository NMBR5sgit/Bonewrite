//! Batch export in the Studio (ADR-0069).
//!
//! * The Export panel's "Export targets" section edits the project's
//!   target list (format + export profile per target, output folder, file
//!   name pattern). The list lives in the scene's extension bag
//!   ([`batch::TARGETS_KEY`]), so it is saved with the project, every edit
//!   is one undo step, and a list from a newer build is shown read-only.
//!   Lists can be saved and loaded as presets in `<user data>/export-targets`.
//! * "Export all" writes the open scene to every target; File → Batch
//!   export… writes many files (each imported into a fresh scene) to the
//!   same targets. Both run `bw_builtins::batch::BatchRun`, the code the CLI
//!   and the MCP server use, one input or output per frame so the window
//!   stays responsive, shows progress and can be cancelled between steps.
//!   (The registry is owned by the UI thread and changed by the plugin
//!   manager, so the run is stepped rather than moved to a thread.)
//! * One failing target never stops the others; each output shows its
//!   status, path and fidelity report entries.

use super::Studio;
use crate::document::Document;
use bw_builtins::batch::{self, BatchOptions, BatchReport, BatchRun, Event, Source, Status, Target, TargetList};
use bw_core::naming::PROJECT_EXTENSION;
use bw_core::report::Category;
use eframe::egui;
use std::path::{Path, PathBuf};

/// Report entries listed per output before "and N more".
const ENTRY_LIMIT: usize = 40;

/// A batch run in progress.
pub struct Job {
    pub run: BatchRun,
    /// "Export all" or "Batch export".
    pub label: &'static str,
}

/// State of the targets section and the Batch export window.
pub struct BatchUi {
    /// The project's target list as last read, with the edits made since.
    pub list: TargetList,
    /// Fields of the stored list this build does not know (kept on save).
    pub notes: Vec<String>,
    /// The stored list cannot be used by this build (newer schema): it is
    /// kept as it is and the section is read-only.
    pub read_only: Option<String>,
    /// (epoch, history revision) [`Self::list`] was read at.
    synced: Option<(u64, u64)>,
    pub out_dir_text: String,
    pub pattern_text: String,
    /// Replace outputs that already exist (otherwise they are refused).
    pub overwrite: bool,
    /// `<user data>/export-targets`; injected by tests.
    pub preset_dir: Option<PathBuf>,
    pub preset_name: String,
    pub presets: Vec<String>,
    pub preset_failures: Vec<(PathBuf, String)>,
    presets_loaded: bool,
    pub job: Option<Job>,
    /// The last finished run.
    pub last: Option<BatchReport>,
    pub message: Option<(bool, String)>,
    /// The Batch export window is open.
    pub dialog_open: bool,
    /// Batch export window: input files and folders, one per line.
    pub inputs_text: String,
}

impl Default for BatchUi {
    fn default() -> Self {
        Self {
            list: TargetList::default(),
            notes: Vec::new(),
            read_only: None,
            synced: None,
            out_dir_text: String::new(),
            pattern_text: batch::DEFAULT_PATTERN.into(),
            overwrite: false,
            preset_dir: bw_platform::user_data_dir().map(|d| d.join(batch::PRESET_DIR)),
            preset_name: String::new(),
            presets: Vec::new(),
            preset_failures: Vec::new(),
            presets_loaded: false,
            job: None,
            last: None,
            message: None,
            dialog_open: false,
            inputs_text: String::new(),
        }
    }
}

impl BatchUi {
    /// Read the project's list again when another document was opened or
    /// the history moved (an edit, undo or redo).
    pub fn sync(&mut self, doc: &Document, epoch: u64) {
        let key = (epoch, doc.history.revision());
        if self.synced == Some(key) {
            return;
        }
        self.synced = Some(key);
        (self.list, self.notes, self.read_only) = match TargetList::from_scene(&doc.scene) {
            Ok(Some((l, notes))) => (l, notes, None),
            Ok(None) => (TargetList::default(), Vec::new(), None),
            Err(e) => (TargetList::default(), Vec::new(), Some(e)),
        };
        self.out_dir_text = self.list.output_dir.clone().unwrap_or_default();
        self.pattern_text = self.list.pattern.clone();
    }

    /// Store [`Self::list`] in the project as one undoable step (nothing
    /// when it is unchanged).
    pub fn store(&mut self, doc: &mut Document) -> Result<(), String> {
        if let Some(e) = &self.read_only {
            return Err(format!("the project's export target list cannot be changed by this build: {e}"));
        }
        self.list.validate()?;
        let stored = TargetList::from_scene(&doc.scene).ok().flatten().map(|(l, _)| l);
        let unchanged = stored.as_ref() == Some(&self.list) || (stored.is_none() && self.list == TargetList::default());
        if unchanged {
            return Ok(());
        }
        doc.run(self.list.store_cmd())
    }

    /// Take the text fields into [`Self::list`] (an invalid pattern is refused).
    pub fn take_text(&mut self) -> Result<(), String> {
        let dir = self.out_dir_text.trim();
        self.list.output_dir = (!dir.is_empty()).then(|| dir.to_string());
        let pattern = self.pattern_text.trim();
        let pattern = if pattern.is_empty() { batch::DEFAULT_PATTERN } else { pattern };
        batch::check_pattern(pattern)?;
        self.list.pattern = pattern.to_string();
        Ok(())
    }

    pub fn reload_presets(&mut self) {
        let (ok, failed) = self.preset_dir.as_deref().map(batch::list_presets).unwrap_or_default();
        self.presets = ok.into_iter().map(|(n, _)| n).collect();
        self.preset_failures = failed;
        self.presets_loaded = true;
    }

    pub fn running(&self) -> bool {
        self.job.is_some()
    }
}

/// `{name}` of the open document: its source or project file stem.
fn doc_name(doc: &Document) -> String {
    doc.source.as_ref().or(doc.project_path.as_ref()).and_then(|p| p.file_stem()).map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned())
}

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Written => "written",
        Status::Failed => "failed",
        Status::Blocked => "blocked by profile errors",
        Status::Exists => "exists, not replaced",
        Status::Skipped => "skipped (input not read)",
        Status::Cancelled => "cancelled",
    }
}

impl Studio {
    /// Formats a target can have: every exporter's extensions and the project.
    fn target_formats(&self) -> Vec<String> {
        let mut v = self.export_filter();
        v.push(PROJECT_EXTENSION.into());
        v.sort();
        v.dedup();
        v
    }

    /// Where outputs go: the list's folder (relative to the document's
    /// folder when relative), else the document's folder.
    fn batch_out_dir(&self) -> Option<PathBuf> {
        let base = self.doc.source.as_ref().or(self.doc.project_path.as_ref()).and_then(|p| p.parent()).map(Path::to_path_buf);
        match self.batch.list.output_dir.as_deref().map(PathBuf::from) {
            Some(d) if d.is_absolute() => Some(d),
            Some(d) => base.map(|b| b.join(&d)).or(Some(d)),
            None => base.filter(|b| !b.as_os_str().is_empty()),
        }
    }

    /// Apply the text fields and store the list; false (with a message) on a problem.
    fn commit_batch(&mut self) -> bool {
        let r = self.batch.take_text().and_then(|()| self.batch.store(&mut self.doc));
        if let Err(e) = r {
            self.batch.message = Some((false, e));
            return false;
        }
        true
    }

    /// Start a run of `sources` to the project's targets.
    fn start_batch(&mut self, sources: Vec<Source>, label: &'static str) -> bool {
        if self.batch.running() {
            self.batch.message = Some((false, "A batch export is already running.".into()));
            return false;
        }
        if !self.commit_batch() {
            return false;
        }
        if self.batch.list.targets.is_empty() {
            self.batch.message = Some((false, "Add a target first.".into()));
            return false;
        }
        let Some(out_dir) = self.batch_out_dir() else {
            self.batch.message = Some((false, "Choose an output folder first.".into()));
            return false;
        };
        self.export.ensure_loaded();
        let targets = batch::resolve_targets(&self.batch.list.targets, self.export.preset_dir.as_deref());
        let opts = BatchOptions { overwrite: self.batch.overwrite, force: self.export.force, ..Default::default() };
        let run = BatchRun::new(sources, targets, &out_dir, &self.batch.list.pattern, opts);
        self.batch.job = Some(Job { run, label });
        self.batch.last = None;
        self.batch.message = None;
        self.status = format!("{label}: started");
        true
    }

    /// Export all: the open scene to every target of the project.
    pub fn export_all(&mut self) -> bool {
        let source = Source::Scene { name: doc_name(&self.doc), scene: Box::new(self.doc.scene.clone()) };
        self.start_batch(vec![source], "Export all")
    }

    /// Batch export…: every file (or file in a folder) listed in the window.
    pub fn start_batch_export(&mut self) -> bool {
        let specs: Vec<PathBuf> = self.batch.inputs_text.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect();
        if specs.is_empty() {
            self.batch.message = Some((false, "Add input files or folders first.".into()));
            return false;
        }
        match batch::collect_inputs(&self.registry, &specs) {
            Ok(files) => self.start_batch(files.into_iter().map(Source::File).collect(), "Batch export"),
            Err(e) => {
                self.batch.message = Some((false, e));
                false
            }
        }
    }

    pub fn cancel_batch(&mut self) {
        if let Some(j) = &mut self.batch.job {
            j.run.cancel();
        }
    }

    /// One step of the running batch; true while it is still running.
    pub fn tick_batch(&mut self) -> bool {
        let Some(job) = &mut self.batch.job else { return false };
        if job.run.step(&self.registry) != Event::Done {
            let (done, total) = job.run.progress();
            self.status = format!("{}: {done} of {total} step(s)", job.label);
            return true;
        }
        let Some(job) = self.batch.job.take() else { return false };
        let report = job.run.finish();
        for (_, o) in report.outputs() {
            self.doc.reports.extend(o.reports().cloned());
        }
        let s = report.summary;
        let not_written = s.outputs - s.written;
        let line = format!(
            "{}: {} written, {} not written{}{}",
            job.label,
            s.written,
            not_written,
            if s.inputs_failed > 0 { format!(", {} input(s) not read", s.inputs_failed) } else { String::new() },
            if report.cancelled { " (cancelled)" } else { "" }
        );
        self.batch.message = Some((not_written == 0, line.clone()));
        self.status = line;
        self.batch.last = Some(report);
        false
    }

    /// Run the current batch to its end (tests and scripted use).
    pub fn finish_batch(&mut self) {
        while self.tick_batch() {}
    }

    /// File → Batch export…
    pub(crate) fn open_batch_dialog(&mut self) {
        self.batch.dialog_open = true;
    }

    /// Save the list (with the current text fields) as the preset `name`.
    pub fn save_target_preset(&mut self, name: &str) -> Result<PathBuf, String> {
        self.batch.take_text()?;
        let dir = self.batch.preset_dir.clone().ok_or("no user data directory to save presets in")?;
        let p = batch::save_preset(&dir, name, &self.batch.list)?;
        self.batch.reload_presets();
        Ok(p)
    }

    /// Replace the project's list by the preset `name` (one undo step).
    pub fn load_target_preset(&mut self, name: &str) -> Result<(), String> {
        let (list, notes) = batch::resolve_list(name, self.batch.preset_dir.as_deref())?;
        if self.batch.read_only.is_some() {
            return Err("the project's export target list is from a newer build and is kept as it is".into());
        }
        self.batch.list = list;
        self.batch.notes = notes;
        self.batch.store(&mut self.doc)
    }

    /// The Export panel's "Export targets" section.
    pub(crate) fn batch_section(&mut self, ui: &mut egui::Ui) {
        self.batch.sync(&self.doc, self.epoch);
        if !self.batch.presets_loaded {
            self.batch.reload_presets();
        }
        ui.heading("Export targets");
        ui.small("Every target is written by Export all (this scene) and by File → Batch export… (many files), through the same export path and profiles as Export. The list is saved with the project.");
        if let Some(e) = self.batch.read_only.clone() {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Read-only: {e}"));
        }
        for n in &self.batch.notes {
            ui.colored_label(ui.visuals().warn_fg_color, n);
        }
        let editable = self.batch.read_only.is_none() && !self.batch.running();
        let mut changed = false;
        ui.add_enabled_ui(editable, |ui| {
            ui.label("Output folder");
            let r = ui.add(egui::TextEdit::singleline(&mut self.batch.out_dir_text).hint_text("next to the source file").desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Output folder"));
            changed |= r.lost_focus();
            ui.horizontal(|ui| {
                if ui.button("Choose folder…").clicked()
                    && let Some(d) = rfd::FileDialog::new().pick_folder()
                {
                    self.batch.out_dir_text = d.display().to_string();
                    changed = true;
                }
            });
            ui.label("File name pattern");
            let r = ui.add(egui::TextEdit::singleline(&mut self.batch.pattern_text).desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "File name pattern"));
            changed |= r.lost_focus();
            ui.small("{name} = file name, {profile} = profile (or none), {ext} = format; folders allowed, e.g. {profile}/{name}.{ext}");

            let formats = self.target_formats();
            let profiles: Vec<String> = self.export.profiles.iter().map(|(p, _)| p.name.clone()).collect();
            let mut remove = None;
            for (i, t) in self.batch.list.targets.iter_mut().enumerate() {
                // Wrapped: the Export panel is often a narrow dock column.
                ui.horizontal_wrapped(|ui| {
                    let n = i + 1;
                    egui::ComboBox::from_label(format!("Target {n} format")).selected_text(format!(".{}", t.format)).show_ui(ui, |ui| {
                        for f in &formats {
                            changed |= ui.selectable_value(&mut t.format, f.clone(), format!(".{f}")).changed();
                        }
                    });
                    let shown = t.profile.clone().unwrap_or_else(|| batch::NO_PROFILE.into());
                    egui::ComboBox::from_label(format!("Target {n} profile")).selected_text(shown).show_ui(ui, |ui| {
                        changed |= ui.selectable_value(&mut t.profile, None, batch::NO_PROFILE).changed();
                        for p in &profiles {
                            changed |= ui.selectable_value(&mut t.profile, Some(p.clone()), p).changed();
                        }
                    });
                    if ui.button(format!("Remove target {n}")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                self.batch.list.targets.remove(i);
                changed = true;
            }
            if ui.button("Add target").clicked() {
                let p = self.export.selected();
                let format = p.extension.clone().unwrap_or_else(|| "glb".into());
                let profile = (p.name != "generic").then_some(p.name);
                self.batch.list.targets.push(Target::new(&format, profile.as_deref()));
                changed = true;
            }
        });
        if changed && editable {
            self.commit_batch();
        }
        ui.checkbox(&mut self.batch.overwrite, "Replace existing files");
        ui.horizontal(|ui| {
            let can = editable && !self.batch.list.targets.is_empty();
            if ui.add_enabled(can, egui::Button::new("Export all")).clicked() {
                self.export_all();
            }
            if ui.add_enabled(!self.batch.running(), egui::Button::new("Batch export…")).clicked() {
                self.open_batch_dialog();
            }
        });
        self.batch_progress(ui);

        egui::CollapsingHeader::new("Target list presets").default_open(false).show(ui, |ui| {
            ui.label("Target list name");
            let r = ui.add(egui::TextEdit::singleline(&mut self.batch.preset_name).desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Target list name"));
            let name = self.batch.preset_name.trim().to_string();
            if ui.add_enabled(!name.is_empty(), egui::Button::new("Save target list")).clicked() {
                self.batch.message = Some(match self.save_target_preset(&name) {
                    Ok(p) => (true, format!("Target list '{name}' saved to {}", p.display())),
                    Err(e) => (false, e),
                });
            }
            let mut load = None;
            egui::ComboBox::from_label("Load target list").selected_text("Choose…").show_ui(ui, |ui| {
                for p in &self.batch.presets {
                    if ui.selectable_label(false, p).clicked() {
                        load = Some(p.clone());
                    }
                }
            });
            if let Some(p) = load {
                self.batch.message = Some(match self.load_target_preset(&p) {
                    Ok(()) => (true, format!("Loaded target list '{p}'")),
                    Err(e) => (false, e),
                });
            }
            for (f, e) in &self.batch.preset_failures {
                ui.colored_label(ui.visuals().warn_fg_color, format!("Target list {} not loaded: {e}", f.display()));
            }
        });
    }

    /// Progress (while running), the last message and the per-output results.
    fn batch_progress(&mut self, ui: &mut egui::Ui) {
        if let Some(job) = &self.batch.job {
            let (done, total) = job.run.progress();
            let label = format!("{}: {done} of {total}", job.label);
            ui.add(egui::ProgressBar::new(if total == 0 { 1.0 } else { done as f32 / total as f32 }).text(&label));
            if ui.button("Cancel").clicked() {
                self.cancel_batch();
            }
        }
        if let Some((ok, m)) = &self.batch.message {
            let color = if *ok { ui.visuals().text_color() } else { ui.visuals().error_fg_color };
            ui.colored_label(color, m);
        }
        let Some(report) = &self.batch.last else { return };
        for (i, (input, o)) in report.outputs().enumerate() {
            let title = format!("{} → .{} ({}): {}", input.name, o.format, o.profile, status_text(o.status));
            let color = if o.status == Status::Written { ui.visuals().text_color() } else { ui.visuals().error_fg_color };
            egui::CollapsingHeader::new(egui::RichText::new(title).color(color)).id_salt(("batch_output", i)).default_open(o.status != Status::Written).show(
                ui,
                |ui| {
                    if let Some(p) = &o.path {
                        ui.label(format!("File: {}", p.display()));
                    }
                    if let Some(e) = &o.error {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    let c = o.counts;
                    ui.label(format!(
                        "Report: {} converted, {} approximated, {} dropped, {} warning(s), {} error(s)",
                        c.converted, c.approximated, c.dropped, c.warning, c.error
                    ));
                    let entries: Vec<_> = o.reports().flat_map(|r| r.entries.iter()).collect();
                    for e in entries.iter().take(ENTRY_LIMIT) {
                        let line = format!("[{:?}] {}: {}", e.category, e.code, e.message);
                        match e.category {
                            Category::Error => ui.colored_label(ui.visuals().error_fg_color, line),
                            Category::Warning => ui.colored_label(ui.visuals().warn_fg_color, line),
                            _ => ui.label(line),
                        };
                    }
                    if entries.len() > ENTRY_LIMIT {
                        ui.label(format!("… and {} more (Fidelity report window)", entries.len() - ENTRY_LIMIT));
                    }
                },
            );
        }
    }

    /// The Batch export window (File → Batch export…).
    pub(crate) fn batch_window(&mut self, ctx: &egui::Context) {
        if !self.batch.dialog_open {
            return;
        }
        self.batch.sync(&self.doc, self.epoch);
        let mut open = true;
        egui::Window::new("Batch export").open(&mut open).default_width(560.0).show(ctx, |ui| {
            ui.small("Each input is read into a fresh scene and written to every export target of this project (Export panel → Export targets). The open document is not changed.");
            ui.label("Inputs (files or folders, one per line)");
            let r = ui.add(egui::TextEdit::multiline(&mut self.batch.inputs_text).desired_rows(4).desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::MultilineTextInput, true, "Inputs"));
            ui.horizontal(|ui| {
                if ui.button("Add files…").clicked()
                    && let Some(files) = rfd::FileDialog::new().add_filter("Supported files", &self.import_filter()).pick_files()
                {
                    for f in files {
                        self.batch.inputs_text.push_str(&format!("{}\n", f.display()));
                    }
                }
                if ui.button("Add folder…").clicked()
                    && let Some(d) = rfd::FileDialog::new().pick_folder()
                {
                    self.batch.inputs_text.push_str(&format!("{}\n", d.display()));
                }
            });
            let targets: Vec<String> = self.batch.list.targets.iter().map(|t| format!(".{} ({})", t.format, t.profile.as_deref().unwrap_or(batch::NO_PROFILE))).collect();
            ui.label(if targets.is_empty() { "No export targets yet: add them in the Export panel.".to_string() } else { format!("Targets: {}", targets.join(", ")) });
            let out = self.batch_out_dir().map_or_else(|| "(choose an output folder in the Export panel)".into(), |d| d.display().to_string());
            ui.label(format!("Output folder: {out}"));
            ui.label(format!("File names: {}", self.batch.list.pattern));
            ui.checkbox(&mut self.batch.overwrite, "Replace existing files");
            let can = !self.batch.running() && !self.batch.list.targets.is_empty();
            if ui.add_enabled(can, egui::Button::new("Start")).clicked() {
                self.start_batch_export();
            }
            self.batch_progress(ui);
        });
        if !open {
            // Closing the window does not stop a run; Cancel does.
            self.batch.dialog_open = false;
        }
    }
}
