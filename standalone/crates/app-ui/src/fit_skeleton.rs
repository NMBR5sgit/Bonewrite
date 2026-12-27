//! Fit skeleton to model and Save as template (ADR-0073).
//!
//! File > Load skeleton and fit to model… and Edit > Fit skeleton to
//! model… open one dialog: target meshes, uniform or per-axis scale,
//! landmark joints placed on the model by clicking (volume-snapped like the
//! template landmarks) or left to the automatic fit, and an optional bind
//! with automatic weights. Apply is one undo step (`bw_autorig::fit_skeleton`).
//! A bound in-scene skeleton is never refitted under its skin: a copy is
//! added and fitted instead.
//!
//! Rig > Save as template… writes the skeleton as a user template
//! (`<user data>/templates/<id>.toml`), which then appears in Workflows >
//! Templates.

use std::path::{Path, PathBuf};

use bw_autorig::Limits;
use bw_autorig::fit_skeleton::{FitOptions, FitReport, ScaleMode, default_landmarks, fit_after, fit_skeleton};
use bw_ir::{IrScene, SkeletonId};
use bw_math::Vec3;
use eframe::egui;
use glam::Vec2;

use crate::studio::Studio;

/// Where the skeleton to fit comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum FitSource {
    /// A `.bwskel` file, added by Apply.
    File { path: PathBuf, bytes: Vec<u8> },
    /// A skeleton already in the scene (by id).
    Scene { skeleton: SkeletonId },
}

/// One landmark row: a joint (`bone` = head, `bone#tail` = tail) and where
/// the user put it (`None` = automatic).
#[derive(Debug, Clone, PartialEq)]
pub struct FitLandmark {
    pub joint: String,
    pub at: Option<Vec3>,
}

/// The Fit skeleton to model dialog, while it is open.
#[derive(Debug, Clone, PartialEq)]
pub struct FitDialog {
    pub source: FitSource,
    pub skeleton_name: String,
    /// Candidate target meshes: id, name, chosen.
    pub meshes: Vec<(u32, String, bool)>,
    pub per_axis: bool,
    pub landmarks: Vec<FitLandmark>,
    /// Landmark waiting for a viewport click.
    pub placing: Option<String>,
    pub snap_to_volume: bool,
    pub mirror: bool,
    pub bind: bool,
}

impl FitDialog {
    fn new(scene: &IrScene, source: FitSource, sk: &bw_ir::IrSkeleton) -> Self {
        let skinned_here = |m: &bw_ir::IrMesh| matches!(source, FitSource::Scene { skeleton } if m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton));
        let visible = |id: u32| scene.nodes.iter().any(|n| n.mesh == Some(id) && n.visible);
        let meshes = scene
            .meshes
            .iter()
            .filter(|m| !m.indices.is_empty() && !skinned_here(m))
            .map(|m| (m.id, m.name.clone(), visible(m.id) && m.skin.is_none()))
            .collect();
        let d = FitOptions::default();
        Self {
            source,
            skeleton_name: sk.name.clone(),
            meshes,
            per_axis: d.scale == ScaleMode::PerAxis,
            landmarks: default_landmarks(sk).into_iter().map(|joint| FitLandmark { joint, at: None }).collect(),
            placing: None,
            snap_to_volume: d.snap_to_volume,
            mirror: d.mirror,
            bind: d.bind,
        }
    }

    /// The fit options this dialog stands for.
    pub fn options(&self) -> FitOptions {
        FitOptions {
            meshes: self.meshes.iter().filter(|m| m.2).map(|m| m.0).collect(),
            scale: if self.per_axis { ScaleMode::PerAxis } else { ScaleMode::Uniform },
            landmarks: self.landmarks.iter().filter_map(|l| l.at.map(|p| (l.joint.clone(), p))).collect(),
            forward: None,
            snap_to_volume: self.snap_to_volume,
            mirror: self.mirror,
            bind: self.bind,
        }
    }
}

/// The Save as template dialog, while it is open.
#[derive(Debug, Clone, PartialEq)]
pub struct SaveTemplateDialog {
    pub skeleton: SkeletonId,
    pub id: String,
    pub name: String,
    /// Joints offered as landmarks, and whether each is kept.
    pub landmarks: Vec<(String, bool)>,
    pub overwrite: bool,
}

/// Status and notes lines of a fit.
pub fn fit_lines(r: &FitReport) -> Vec<String> {
    let s = r.scale;
    let mut v = vec![format!("Fitted '{}' to {}: scale ({:.3}, {:.3}, {:.3}) {}", r.skeleton_name, r.targets.join(", "), s[0], s[1], s[2], r.scale_mode.id())];
    if !r.landmarks.is_empty() {
        v.push(format!("{} landmark(s) placed, {} mirrored, largest landmark error {:.2e} m", r.landmarks.len(), r.mirrored_landmarks.len(), r.landmark_error));
    }
    if !r.projected.is_empty() {
        v.push(format!("{} joint(s) moved into the mesh: {}", r.projected.len(), r.projected.join(", ")));
    }
    if !r.outside.is_empty() {
        v.push(format!("{} joint(s) still outside the mesh: {}", r.outside.len(), r.outside.join(", ")));
    }
    if !r.symmetry_violations.is_empty() {
        v.push(format!("{} mirror pair(s) not symmetric: {}", r.symmetry_violations.len(), r.symmetry_violations.join(", ")));
    }
    if !r.bound.is_empty() {
        v.push(format!("Bound with automatic weights: {}", r.bound.join(", ")));
    }
    v.extend(r.assumptions.iter().map(|a| format!("Assumed: {a}")));
    v.extend(r.warnings.iter().map(|w| format!("Warning: {w}")));
    v
}

impl Studio {
    /// Open the fit dialog for a `.bwskel` file (File > Load skeleton and
    /// fit to model…). False (status says why) when the file is unusable.
    pub fn open_fit_file(&mut self, path: &Path) -> bool {
        let read = std::fs::read(path).map_err(|e| e.to_string()).and_then(|bytes| {
            let empty = IrScene::default();
            let (cmd, _) = bw_project::load_skeleton(&empty, &bytes).map_err(|e| e.to_string())?;
            let mut s = empty;
            cmd.apply(&mut s).map_err(|e| e.to_string())?;
            Ok((bytes, s))
        });
        match read {
            Ok((bytes, s)) => {
                let Some(sk) = s.skeletons.first() else {
                    self.status = format!("{}: the file holds no skeleton", path.display());
                    return false;
                };
                self.fit = Some(FitDialog::new(&self.doc.scene, FitSource::File { path: path.to_path_buf(), bytes }, sk));
                self.status = format!("Fit '{}' to the model: choose the meshes, place landmarks if needed, then Apply", sk.name);
                true
            }
            Err(e) => {
                self.status = format!("Load skeleton failed: {}: {e}", path.display());
                false
            }
        }
    }

    /// Open the fit dialog for skeleton `index` of the scene (Edit > Fit
    /// skeleton to model…).
    pub fn open_fit_in_scene(&mut self, index: usize) -> bool {
        let Some(sk) = self.doc.scene.skeletons.get(index) else {
            self.status = "Fit skeleton: no such skeleton".into();
            return false;
        };
        let d = FitDialog::new(&self.doc.scene, FitSource::Scene { skeleton: sk.id }, sk);
        self.status = format!("Fit '{}' to the model: choose the meshes, place landmarks if needed, then Apply", sk.name);
        self.fit = Some(d);
        true
    }

    /// Viewport click while a fit landmark waits: the volume-snapped point
    /// under the cursor. True when the click was used.
    pub fn place_fit_landmark_at(&mut self, cursor: Vec2, size: Vec2) -> bool {
        let Some(name) = self.fit.as_mut().and_then(|d| d.placing.take()) else { return false };
        let hit = self.view.volume_snap(&self.doc.scene, &self.camera, cursor, size);
        let Some(d) = self.fit.as_mut() else { return false };
        match hit {
            Some(p) => {
                let p = [f64::from(p.x), f64::from(p.y), f64::from(p.z)];
                if let Some(l) = d.landmarks.iter_mut().find(|l| l.joint == name) {
                    l.at = Some(p);
                }
                self.status = format!("Placed '{name}' at ({:.3}, {:.3}, {:.3})", p[0], p[1], p[2]);
            }
            None => {
                self.status = format!("No mesh under the cursor: click on the model to place '{name}'");
                d.placing = Some(name);
            }
        }
        true
    }

    /// Apply the open fit dialog: one undo step. True when the scene changed.
    pub fn apply_fit(&mut self) -> bool {
        let Some(d) = self.fit.clone() else { return false };
        // An empty list would mean "every eligible mesh" to the core fit.
        if !d.meshes.iter().any(|m| m.2) {
            self.status = "Fit skeleton: tick at least one target mesh".into();
            return false;
        }
        self.doc.end_edit();
        let opts = d.options();
        let limits = Limits::default();
        let scene = &self.doc.scene;
        let result = match &d.source {
            FitSource::File { bytes, .. } => bw_project::load_skeleton(scene, bytes).map_err(|e| e.to_string()).and_then(|(cmd, report)| {
                let source = bw_project::skeleton_source_bounds(bytes).map_err(|e| e.to_string())?.map(|b| (b.min, b.max));
                fit_after(scene, cmd, source, &opts, &limits).map(|f| (f, Some(report))).map_err(|e| e.to_string())
            }),
            FitSource::Scene { skeleton } => {
                let bound = scene.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == *skeleton));
                if bound {
                    // Fit a copy: the bound one keeps its skin.
                    bw_project::save_skeleton(scene, *skeleton)
                        .and_then(|(bytes, _)| bw_project::load_skeleton(scene, &bytes).map(|(cmd, _)| (cmd, bytes)))
                        .map_err(|e| e.to_string())
                        .and_then(|(cmd, bytes)| {
                            let source = bw_project::skeleton_source_bounds(&bytes).map_err(|e| e.to_string())?.map(|b| (b.min, b.max));
                            fit_after(scene, cmd, source, &opts, &limits).map(|f| (f, None)).map_err(|e| e.to_string())
                        })
                } else {
                    fit_skeleton(scene, *skeleton, None, &opts, &limits).map(|f| (f, None)).map_err(|e| e.to_string())
                }
            }
        };
        let (fitted, load_report) = match result {
            Ok(x) => x,
            Err(e) => {
                self.status = format!("Fit skeleton failed: {e}");
                return false;
            }
        };
        let copied = matches!(d.source, FitSource::Scene { .. }) && self.doc.scene.skeletons.iter().all(|s| s.id != fitted.report.skeleton);
        match self.doc.run(fitted.cmd) {
            Ok(()) => {
                let mut lines = fit_lines(&fitted.report);
                if copied {
                    lines.insert(1, format!("'{}' is bound, so a copy was added and fitted", d.skeleton_name));
                }
                if let Some(r) = load_report {
                    self.doc.reports.push(r);
                }
                self.status = format!("{} (Ctrl+Z to undo; details in the notes)", lines[0]);
                self.doc.notes = lines;
                if let Some(i) = self.doc.scene.skeletons.iter().position(|s| s.id == fitted.report.skeleton) {
                    self.expanded_skeletons.insert(i);
                }
                self.fit = None;
                true
            }
            Err(e) => {
                self.status = format!("Fit skeleton failed: {e}");
                false
            }
        }
    }

    /// Open Save as template for skeleton `index`.
    pub fn open_save_template(&mut self, index: usize) -> bool {
        let Some(sk) = self.doc.scene.skeletons.get(index) else {
            self.status = "Save as template: no such skeleton".into();
            return false;
        };
        let landmarks = default_landmarks(sk).into_iter().map(|j| (j, true)).collect();
        self.save_template =
            Some(SaveTemplateDialog { skeleton: sk.id, id: bw_templates::template_id(&sk.name), name: sk.name.clone(), landmarks, overwrite: false });
        true
    }

    /// Write the open Save as template dialog's template into the user
    /// templates folder and reload the library. Returns the file written.
    pub fn save_template_now(&mut self) -> Option<PathBuf> {
        let d = self.save_template.clone()?;
        let Some(dir) = self.workflow.user_dir.clone() else {
            self.status = "Save as template failed: no user data folder for templates".into();
            return None;
        };
        let id = bw_templates::template_id(&d.id);
        let name = if d.name.trim().is_empty() { id.clone() } else { d.name.trim().to_string() };
        let landmarks: Vec<String> = d.landmarks.iter().filter(|l| l.1).map(|l| l.0.clone()).collect();
        if bw_templates::builtin().find(&id).is_some() {
            self.status = format!("Save as template failed: '{id}' is a built-in template id; choose another");
            return None;
        }
        let saved = match bw_templates::save_template(&self.doc.scene, d.skeleton, &id, &name, &landmarks) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("Save as template failed: {e}");
                return None;
            }
        };
        match bw_templates::write_template(&dir, &saved, d.overwrite) {
            Ok(path) => {
                self.workflow.load_library(&self.registry);
                let mut notes = vec![format!(
                    "Saved template '{name}' ({id}): {} module(s), {} landmark(s), round-trip error {:.2e} m",
                    saved.template.modules.len(),
                    saved.template.landmarks.len(),
                    saved.max_joint_error
                )];
                notes.extend(saved.notes);
                self.status = format!("Wrote {}; it is in Workflows > Templates (see the notes for what a template cannot keep)", path.display());
                self.doc.notes = notes;
                self.save_template = None;
                Some(path)
            }
            Err(e) => {
                self.status = format!("Save as template failed: {e}{}", if e.kind() == std::io::ErrorKind::AlreadyExists { " (tick Replace)" } else { "" });
                None
            }
        }
    }

    /// The Fit skeleton to model window.
    pub(crate) fn fit_window(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.fit.take() else { return };
        let mut open = true;
        let (mut apply, mut cancel) = (false, false);
        egui::Window::new("Fit skeleton to model").open(&mut open).collapsible(false).resizable(true).default_width(380.0).show(ctx, |ui| {
            let from = match &d.source {
                FitSource::File { path, .. } => format!("from {}", path.display()),
                FitSource::Scene { .. } => "in the scene".to_string(),
            };
            ui.label(format!("Skeleton '{}' {from}", d.skeleton_name));
            ui.separator();
            ui.label("Target meshes");
            if d.meshes.is_empty() {
                ui.colored_label(ui.visuals().warn_fg_color, "The scene has no mesh to fit to");
            }
            for m in &mut d.meshes {
                ui.checkbox(&mut m.2, &m.1);
            }
            ui.horizontal(|ui| {
                ui.label("Scale");
                ui.radio_value(&mut d.per_axis, false, "Uniform").on_hover_text("One factor from the tallest dimension: proportions are kept");
                ui.radio_value(&mut d.per_axis, true, "Per axis").on_hover_text("Width, height and depth each match the model");
            });
            ui.checkbox(&mut d.snap_to_volume, "Keep joints inside the mesh");
            ui.checkbox(&mut d.mirror, "Mirror landmarks on a symmetric model");
            ui.checkbox(&mut d.bind, "Bind with automatic weights").on_hover_text("Same undo step as the fit");
            ui.separator();
            ui.label("Landmarks: Place, then click the model; the others follow");
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for l in &mut d.landmarks {
                    ui.horizontal(|ui| {
                        let waiting = d.placing.as_deref() == Some(l.joint.as_str());
                        if ui.selectable_label(waiting, "Place").clicked() {
                            d.placing = if waiting { None } else { Some(l.joint.clone()) };
                        }
                        if ui.add_enabled(l.at.is_some(), egui::Button::new("Auto")).clicked() {
                            l.at = None;
                        }
                        let at = l.at.map_or_else(|| "auto".to_string(), |p| format!("({:.3}, {:.3}, {:.3})", p[0], p[1], p[2]));
                        ui.label(format!("{}  {at}", l.joint));
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                apply = ui.add_enabled(d.meshes.iter().any(|m| m.2), egui::Button::new("Apply")).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if open && !cancel {
            self.fit = Some(d);
        }
        if apply {
            self.apply_fit();
        }
    }

    /// The Save as template window.
    pub(crate) fn save_template_window(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.save_template.take() else { return };
        let mut open = true;
        let (mut save, mut cancel) = (false, false);
        egui::Window::new("Save as template").open(&mut open).collapsible(false).default_width(340.0).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Id");
                ui.text_edit_singleline(&mut d.id).on_hover_text("Lowercase letters, digits, '_' or '-'; the file name");
            });
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut d.name);
            });
            ui.label("Landmarks (joints you place when generating it on a new model)");
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for l in &mut d.landmarks {
                    ui.checkbox(&mut l.1, &l.0);
                }
            });
            ui.checkbox(&mut d.overwrite, "Replace a user template with the same id");
            ui.horizontal(|ui| {
                save = ui.button("Save").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if open && !cancel {
            self.save_template = Some(d);
        }
        if save {
            self.save_template_now();
        }
    }
}
