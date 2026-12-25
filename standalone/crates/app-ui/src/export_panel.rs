//! Export panel (ADR-0057): pick an export profile (generic, Unity, Unreal,
//! Godot, web or a saved preset), preview what it changes in a copy of the
//! scene (removed bones, renames, trimmed vertices, findings), validate,
//! then write the file. "Save as preset" stores the chosen profile's rules
//! under a new name. The document itself is never changed by a profile.

use super::Studio;
use crate::document::{Document, is_project};
use bw_core::export_profile::{self as xp, ExportProfile, Prepared};
use bw_core::report::Category;
use bw_plugin_host::{OpOptions, Registry};
use eframe::egui;
use std::path::{Path, PathBuf};

/// Entries shown per preview list before "and N more".
const PREVIEW_LIMIT: usize = 24;

/// The panel's state.
pub struct ExportUi {
    /// Name of the selected profile.
    pub profile: String,
    /// Built-ins, then saved presets (with their source label).
    pub profiles: Vec<(ExportProfile, &'static str)>,
    /// Preset files that failed to load, with the reason.
    pub preset_failures: Vec<(PathBuf, String)>,
    /// `<user data>/export-profiles`; injected by tests.
    pub preset_dir: Option<PathBuf>,
    loaded: bool,
    pub path_text: String,
    pub preset_name: String,
    /// Write even when the profile reports errors.
    pub force: bool,
    pub message: Option<(bool, String)>,
    /// (epoch, history revision, profile) of [`Self::preview`].
    preview_key: Option<(u64, u64, ExportProfile)>,
    pub preview: Option<Prepared>,
}

impl Default for ExportUi {
    fn default() -> Self {
        Self {
            profile: "generic".into(),
            profiles: Vec::new(),
            preset_failures: Vec::new(),
            preset_dir: bw_platform::user_data_dir().map(|d| d.join(xp::PROFILE_DIR)),
            loaded: false,
            path_text: String::new(),
            preset_name: String::new(),
            force: false,
            message: None,
            preview_key: None,
            preview: None,
        }
    }
}

impl ExportUi {
    /// Read the built-ins and the presets in [`Self::preset_dir`] again.
    pub fn reload(&mut self) {
        self.profiles = xp::builtins().into_iter().map(|p| (p, "built-in")).collect();
        let (user, failed) = self.preset_dir.as_deref().map(xp::list_user).unwrap_or_default();
        self.profiles.extend(user.into_iter().map(|p| (p, "preset")));
        self.preset_failures = failed.into_iter().map(|(p, e)| (p, e.to_string())).collect();
        if !self.profiles.iter().any(|(p, _)| p.name == self.profile) {
            self.profile = "generic".into();
        }
        self.loaded = true;
        self.preview_key = None;
    }

    fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.reload();
        }
    }

    /// The selected profile.
    pub fn selected(&mut self) -> ExportProfile {
        self.ensure_loaded();
        self.profiles.iter().find(|(p, _)| p.name == self.profile).map(|(p, _)| p.clone()).unwrap_or_else(|| xp::builtin("generic").expect("built-in generic"))
    }

    /// Select `name` (a built-in or a loaded preset).
    pub fn select(&mut self, name: &str) -> bool {
        self.ensure_loaded();
        let ok = self.profiles.iter().any(|(p, _)| p.name == name);
        if ok {
            self.profile = name.to_string();
            // The output file follows the profile's format.
            if let Some(out) = self.output_path()
                && !is_project(&out)
            {
                let p = self.selected();
                self.path_text = xp::with_extension(&p, &out).display().to_string();
            }
            self.preview_key = None;
        }
        ok
    }

    pub fn output_path(&self) -> Option<PathBuf> {
        let t = self.path_text.trim();
        (!t.is_empty()).then(|| PathBuf::from(t))
    }

    /// Recompute the preview when the scene or the profile changed.
    pub fn refresh(&mut self, doc: &Document, epoch: u64) {
        let profile = self.selected();
        let key = (epoch, doc.history.revision(), profile.clone());
        if self.preview_key.as_ref() == Some(&key) && self.preview.is_some() {
            return;
        }
        let path = self.output_path();
        self.preview = Some(xp::prepare(&doc.scene, &profile, path.as_deref()));
        self.preview_key = Some(key);
    }

    /// Save the selected profile's rules as the preset `name`.
    pub fn save_preset(&mut self, name: &str) -> Result<PathBuf, String> {
        let dir = self.preset_dir.clone().ok_or("no user data directory to save presets in")?;
        let mut p = self.selected();
        p.name = name.trim().to_string();
        let path = xp::save_user(&dir, &p).map_err(|e| e.to_string())?;
        self.reload();
        self.profile = p.name;
        Ok(path)
    }
}

/// What an export through a profile changed, for the status line.
pub fn change_summary(p: &Prepared) -> String {
    let c = &p.changes;
    let mut parts = Vec::new();
    if !c.removed_bones.is_empty() {
        parts.push(format!("{} bone(s) removed", c.removed_bones.len()));
    }
    if !c.renamed.is_empty() {
        parts.push(format!("{} bone(s) renamed", c.renamed.len()));
    }
    if c.trimmed_vertices > 0 {
        parts.push(format!("{} vertex(es) trimmed", c.trimmed_vertices));
    }
    if c.normalized_vertices > 0 {
        parts.push(format!("{} weight set(s) normalised", c.normalized_vertices));
    }
    if !c.added_roots.is_empty() {
        parts.push(format!("root bone added to {}", c.added_roots.join(", ")));
    }
    if parts.is_empty() { "no changes".into() } else { parts.join(", ") }
}

impl Document {
    /// Write a copy of the scene prepared by `profile` (the document is not
    /// changed). The profile report and then the export report are kept in
    /// [`Document::reports`]. Profile errors block the write unless `force`.
    pub fn export_with_profile(&mut self, reg: &Registry, path: &Path, profile: &ExportProfile, force: bool) -> Result<Prepared, String> {
        if is_project(path) {
            return Err("export profiles prepare files for other programs; save the project itself without a profile".into());
        }
        let prepared = xp::prepare(&self.scene, profile, Some(path));
        self.reports.push(prepared.report.clone());
        if prepared.report.has_errors() && !force {
            return Err(format!("export profile '{}' reported errors; nothing was written", profile.name));
        }
        let op = OpOptions { plugin_id: profile.exporter.clone(), options_json: profile.export_options.as_ref().map(|v| v.to_string()), force, ..Default::default() };
        match reg.export(&prepared.scene, path, op) {
            Ok(o) => {
                self.reports.push(o.report);
                Ok(prepared)
            }
            Err(e) => {
                if let bw_plugin_host::HostError::Plugin { report, .. } | bw_plugin_host::HostError::ExportBlocked { report } = &e {
                    self.reports.push(report.clone());
                }
                Err(e.to_string())
            }
        }
    }
}

fn limited(ui: &mut egui::Ui, items: &[String]) {
    for s in items.iter().take(PREVIEW_LIMIT) {
        ui.label(s);
    }
    if items.len() > PREVIEW_LIMIT {
        ui.label(format!("… and {} more", items.len() - PREVIEW_LIMIT));
    }
}

impl Studio {
    /// File → Export…: show the Export panel.
    pub(crate) fn open_export(&mut self) {
        self.export.ensure_loaded();
        if self.export.path_text.trim().is_empty() {
            let stem = self.doc.source.as_ref().and_then(|p| p.file_stem()).map_or_else(|| "untitled".into(), |s| s.to_string_lossy().into_owned());
            let ext = self.export.selected().extension.unwrap_or_else(|| "glb".into());
            let dir = self.doc.source.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_default();
            self.export.path_text = dir.join(format!("{stem}.{ext}")).display().to_string();
        }
        self.open_tab(super::Tab::Export);
    }

    /// Export through the selected profile to the panel's output file.
    pub fn export_with_selected_profile(&mut self) -> bool {
        let Some(path) = self.export.output_path() else {
            self.export.message = Some((false, "Choose an output file first.".into()));
            return false;
        };
        let profile = self.export.selected();
        match self.doc.export_with_profile(&self.registry, &path, &profile, self.export.force) {
            Ok(p) => {
                let line = format!("Wrote {} with profile '{}': {}", path.display(), profile.name, change_summary(&p));
                self.export.message = Some((true, line.clone()));
                self.status = line;
                true
            }
            Err(m) => {
                self.export.message = Some((false, m.clone()));
                self.status = format!("Export failed: {m}");
                self.show_report = true;
                false
            }
        }
    }

    pub(crate) fn export_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Export");
        ui.small("Write the scene for a game engine or the web. A profile changes a copy of the scene only (bones, weights, names) and reports every change; the document stays as it is.");
        self.export.ensure_loaded();

        let current = self.export.selected();
        let mut pick = self.export.profile.clone();
        let shown = format!("{} ({})", current.name, current.engine.label());
        egui::ComboBox::from_label("Export profile").selected_text(shown).show_ui(ui, |ui| {
            for (p, source) in &self.export.profiles {
                ui.selectable_value(&mut pick, p.name.clone(), format!("{} ({}, {source})", p.name, p.engine.label()));
            }
        });
        if pick != self.export.profile {
            self.export.select(&pick);
        }
        let current = self.export.selected();
        ui.label(&current.description);
        egui::CollapsingHeader::new("Profile rules").default_open(false).show(ui, |ui| {
            for r in current.rules() {
                ui.label(format!("• {r}"));
            }
        });
        for (f, e) in &self.export.preset_failures {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Preset {} not loaded: {e}", f.display()));
        }

        ui.label("Output file");
        let r = ui.add(egui::TextEdit::singleline(&mut self.export.path_text).desired_width(f32::INFINITY));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Output file"));
        if r.changed() {
            self.export.preview_key = None;
        }
        ui.horizontal(|ui| {
            if ui.button("Browse…").clicked() {
                let mut d = rfd::FileDialog::new();
                if let Some(e) = &current.extension {
                    d = d.add_filter(e.to_uppercase(), std::slice::from_ref(e));
                }
                for e in self.export_filter() {
                    d = d.add_filter(e.to_uppercase(), std::slice::from_ref(&e));
                }
                if let Some(p) = d.save_file() {
                    let p = if p.extension().is_none() { p.with_extension(current.extension.as_deref().unwrap_or("glb")) } else { p };
                    self.export.path_text = p.display().to_string();
                    self.export.preview_key = None;
                }
            }
            if ui.button("Reload presets").clicked() {
                self.export.reload();
            }
        });

        self.export.refresh(&self.doc, self.epoch);
        let Some(prep) = &self.export.preview else { return };
        let c = &prep.changes;
        let errors: Vec<String> = prep.report.entries.iter().filter(|e| e.category == Category::Error).map(|e| format!("{}: {}", e.code, e.message)).collect();
        let findings: Vec<String> = prep.report.entries.iter().filter(|e| e.category == Category::Warning).map(|e| format!("{}: {}", e.code, e.message)).collect();
        let summary = format!("Preview: {}", change_summary(prep));
        egui::CollapsingHeader::new("Preview").default_open(true).show(ui, |ui| {
            ui.label(&summary);
            if !c.removed_bones.is_empty() {
                ui.label(format!("Removed bones ({})", c.removed_bones.len()));
                let items: Vec<String> = c.removed_bones.iter().map(|b| format!("  {} / {}: {}", b.skeleton, b.bone, b.reason)).collect();
                limited(ui, &items);
            }
            if !c.renamed.is_empty() {
                ui.label(format!("Renamed bones ({})", c.renamed.len()));
                let items: Vec<String> = c.renamed.iter().map(|r| format!("  {} → {}", r.from, r.to)).collect();
                limited(ui, &items);
            }
            if c.trimmed_vertices > 0 {
                ui.label(format!("Trimmed vertices: {} (more than {} influences)", c.trimmed_vertices, current.max_influences.unwrap_or_default()));
            }
            if c.normalized_vertices > 0 {
                ui.label(format!("Normalised weight sets: {}", c.normalized_vertices));
            }
            if !c.added_roots.is_empty() {
                ui.label(format!("Root bone added to: {}", c.added_roots.join(", ")));
            }
            if !c.removed_constraints.is_empty() {
                ui.label(format!("Removed constraints: {}", c.removed_constraints.join(", ")));
            }
            if !findings.is_empty() {
                ui.label(format!("Findings ({})", findings.len()));
                for f in findings.iter().take(PREVIEW_LIMIT) {
                    ui.colored_label(ui.visuals().warn_fg_color, f);
                }
            }
        });

        let blocked = !errors.is_empty();
        if blocked {
            for e in &errors {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.checkbox(&mut self.export.force, "Write despite errors");
        }
        let path = self.export.output_path();
        let project = path.as_deref().is_some_and(is_project);
        if project {
            ui.colored_label(ui.visuals().warn_fg_color, "A .bonewrite project is saved without a profile (File → Save project).");
        }
        let can = path.is_some() && !project && (!blocked || self.export.force);
        if ui.add_enabled(can, egui::Button::new("Export")).clicked() {
            self.export_with_selected_profile();
        }
        if let Some((ok, m)) = &self.export.message {
            let color = if *ok { ui.visuals().text_color() } else { ui.visuals().error_fg_color };
            ui.colored_label(color, m);
        }

        egui::CollapsingHeader::new("Save as preset").default_open(true).show(ui, |ui| {
            ui.small("Saves the selected profile's rules under a new name in your user data folder (built-in profiles are read-only). Edit the JSON file to change the rules.");
            ui.label("Preset name");
            let r = ui.add(egui::TextEdit::singleline(&mut self.export.preset_name).desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Preset name"));
            let name = self.export.preset_name.trim().to_string();
            if ui.add_enabled(!name.is_empty(), egui::Button::new("Save preset")).clicked() {
                match self.export.save_preset(&name) {
                    Ok(p) => {
                        self.export.message = Some((true, format!("Preset '{name}' saved to {}", p.display())));
                        self.status = format!("Saved export preset '{name}'");
                    }
                    Err(e) => self.export.message = Some((false, e)),
                }
            }
        });
    }
}
