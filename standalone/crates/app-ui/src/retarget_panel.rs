//! Retarget panel (ADR-0055): load a motion file, pick its clip, check and
//! override the bone map, then retarget the clip onto the open scene's
//! skeleton (one undo step). The same panel resamples a clip of the scene.
//! Nothing changes the scene until a button is pressed.

use super::Studio;
use bw_core::FidelityReport;
use bw_core::retarget::{self as rt, RetargetRequest};
use bw_ir::IrScene;
use bw_plugin_host::Registry;
use bw_rig_engine::foot_lock::{Effector, FootLockOptions, MAX_BLEND_FRAMES};
use bw_rig_engine::retarget::{BoneMap, RetargetOptions, SourceRest, auto_map};
use bw_rig_engine::retarget_quality::QualityReport;
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A motion file read into memory.
pub struct LoadedMotion {
    pub path: PathBuf,
    pub scene: IrScene,
    pub report: FidelityReport,
}

/// The panel's settings; the motion file stays loaded until another one is.
pub struct RetargetUi {
    pub path_text: String,
    pub motion: Option<LoadedMotion>,
    /// Source clip; `None` = the first that animates bones.
    pub clip: Option<String>,
    pub target_skeleton: usize,
    pub use_fps: bool,
    pub fps: f64,
    pub in_place: bool,
    pub use_root_scale: bool,
    pub root_scale: f64,
    pub copy_translations: bool,
    pub align_rest: bool,
    pub first_frame_rest: bool,
    pub name: String,
    /// Foot locking (ADR-0071); `ground` is used only with `use_ground`.
    pub foot_lock: FootLockOptions,
    pub use_ground: bool,
    pub ground: f64,
    /// User choices by target bone name: `Some(name)` = that source bone,
    /// `None` = unmapped. Bones not listed use the automatic map.
    pub overrides: BTreeMap<String, Option<String>>,
    pub resample_fps: f64,
    /// The last "Check retarget" result (roadmap feature 18).
    pub quality: Option<QualityReport>,
    pub error: Option<String>,
    /// The motion library (ADR-0084): loaded motions are copied here and
    /// Browse… opens here. `None`: motions load in place.
    pub library: Option<PathBuf>,
    /// What happened to the last loaded file in the library.
    pub library_note: Option<String>,
    /// The motions found in the library (ADR-0084 amendment 2); `None`:
    /// look again on the next frame.
    pub library_files: Option<Vec<PathBuf>>,
}

impl Default for RetargetUi {
    fn default() -> Self {
        Self {
            path_text: String::new(),
            motion: None,
            clip: None,
            target_skeleton: 0,
            use_fps: false,
            fps: 30.0,
            in_place: false,
            use_root_scale: false,
            root_scale: 1.0,
            copy_translations: false,
            align_rest: true,
            first_frame_rest: false,
            name: String::new(),
            foot_lock: FootLockOptions::default(),
            use_ground: false,
            ground: 0.0,
            overrides: BTreeMap::new(),
            resample_fps: 30.0,
            quality: None,
            error: None,
            library: None,
            library_note: None,
            library_files: None,
        }
    }
}

/// Read a motion file: a native project, a `.zip` archive (its rule's
/// model, ADR-0070) or any registered importer.
pub fn read_motion(reg: &Registry, path: &Path) -> Result<LoadedMotion, String> {
    let (scene, report, _) = bw_builtins::batch::import_one(reg, path, None, None).map_err(|(e, _)| e)?;
    if report.has_errors() {
        return Err(format!("{} reported errors on import", path.display()));
    }
    Ok(LoadedMotion { path: path.to_path_buf(), scene, report })
}

impl RetargetUi {
    /// Load `path` as the motion; the clip choice and the overrides reset.
    /// With a library, a file that reads cleanly is then kept there
    /// ([`crate::motion_library::keep`]) and the motion points at the copy;
    /// a file that fails to read is not copied. If the copy fails, the
    /// motion stays loaded from `path` and `library_note` says why.
    pub fn load(&mut self, reg: &Registry, path: &Path) -> Result<(), String> {
        let mut m = read_motion(reg, path)?;
        self.library_note = None;
        if let Some(lib) = &self.library {
            match crate::motion_library::keep(lib, path) {
                Ok(kept) => {
                    self.library_note = Some(if kept == path { "Loaded from the motion library.".into() } else { format!("Kept in the motion library as {}", kept.display()) });
                    m.path = kept;
                }
                Err(e) => self.library_note = Some(format!("Not kept in the motion library: {e}")),
            }
        }
        self.path_text = m.path.display().to_string();
        self.motion = Some(m);
        // A copy may have joined the library.
        self.library_files = None;
        self.clip = None;
        self.overrides.clear();
        self.quality = None;
        self.error = None;
        Ok(())
    }

    /// Where Browse… opens: the library (created if missing), else the
    /// dialog's own default.
    pub fn browse_dir(&self) -> Option<PathBuf> {
        let lib = self.library.as_ref()?;
        std::fs::create_dir_all(lib).ok()?;
        Some(lib.clone())
    }

    /// The request the Retarget button sends.
    pub fn request(&self) -> RetargetRequest {
        RetargetRequest {
            clip: self.clip.clone(),
            map: self.overrides.iter().map(|(t, s)| (t.clone(), s.clone())).collect(),
            options: RetargetOptions {
                source_skeleton: None,
                target_skeleton: self.target_skeleton,
                overrides: BTreeMap::new(),
                fps: self.use_fps.then_some(self.fps),
                in_place: self.in_place,
                root_scale: self.use_root_scale.then_some(self.root_scale),
                copy_translations: self.copy_translations,
                align_rest: self.align_rest,
                source_rest: if self.first_frame_rest { SourceRest::FirstFrame } else { SourceRest::Rest },
                // Filled from the source scene by `plan_retarget`.
                source_ends: BTreeMap::new(),
                name: self.name.clone(),
                foot_lock: FootLockOptions { ground: self.use_ground.then_some(self.ground), ..self.foot_lock.clone() },
            },
        }
    }

    /// The bone map the current settings give, or why there is none.
    pub fn preview(&self, target: &IrScene) -> Result<(usize, BoneMap), String> {
        let m = self.motion.as_ref().ok_or("no motion file loaded")?;
        let req = self.request();
        let clip = rt::pick_clip(&m.scene, req.clip.as_deref()).map_err(|e| e.to_string())?;
        let si = rt::source_skeleton(&m.scene, clip, &req.options).ok_or_else(|| format!("clip '{}' animates no bone", clip.name))?;
        let ssk = m.scene.skeletons.get(si).ok_or("the motion's skeleton is missing")?;
        let tsk = target.skeletons.get(self.target_skeleton).ok_or("the scene has no skeleton to retarget onto")?;
        let ov = rt::resolve_map(ssk, tsk, &req.map).map_err(|e| e.to_string())?;
        auto_map(ssk, tsk, &ov).map(|m| (si, m)).map_err(|e| e.to_string())
    }
}

fn number(ui: &mut egui::Ui, label: &str, v: &mut f64, range: std::ops::RangeInclusive<f64>, speed: f64) {
    ui.horizontal(|ui| {
        ui.label(label);
        let r = ui.add(egui::DragValue::new(v).range(range).speed(speed));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, label));
    });
}

impl Studio {
    pub(crate) fn retarget_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Retarget");
        ui.small("Transfer a clip from a motion file (BVH, glTF, FBX, project) onto this scene's skeleton. Bones match by humanoid names, known naming conventions and names; override any row below.");

        ui.label("Motion file");
        let r = ui.add(egui::TextEdit::singleline(&mut self.retarget.path_text).desired_width(f32::INFINITY));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Motion file"));
        let mut load: Option<PathBuf> = None;
        // Wrapped: a narrow panel must still show (and click) every button.
        ui.horizontal_wrapped(|ui| {
            if ui.button("Load motion").clicked() && !self.retarget.path_text.trim().is_empty() {
                load = Some(PathBuf::from(self.retarget.path_text.trim()));
            }
            if ui.button("Browse…").on_hover_text("Opens in the motion library").clicked() {
                let mut dlg = rfd::FileDialog::new().add_filter("Motion files", &self.import_filter());
                if let Some(d) = self.retarget.browse_dir() {
                    dlg = dlg.set_directory(d);
                }
                if let Some(p) = dlg.pick_file() {
                    load = Some(p);
                }
            }
            if let Some(lib) = self.retarget.library.clone()
                && ui.button("Open motion library").on_hover_text(format!("Shows {} in your file manager, to add or remove files. To load a motion, click it in the list below", lib.display())).clicked()
            {
                let r = std::fs::create_dir_all(&lib).and_then(|()| bw_platform::open_folder(&lib));
                if let Err(e) = r {
                    self.status = format!("Cannot open {}: {e}", lib.display());
                }
            }
            if self.retarget.library.is_some() && ui.button("Refresh").on_hover_text("Look for motions added to the library folder").clicked() {
                self.retarget.library_files = None;
            }
            if ui.button("Choose library folder…").on_hover_text("Where your motion files are kept. Browse… opens there, and motions you load from elsewhere are copied there").clicked() {
                let mut dlg = rfd::FileDialog::new();
                if let Some(d) = self.retarget.library.as_ref().filter(|d| d.is_dir()) {
                    dlg = dlg.set_directory(d);
                }
                if let Some(d) = dlg.pick_folder()
                    && let Err(e) = self.set_motion_library(&d)
                {
                    self.status = format!("Motion library not changed: {e}");
                }
            }
        });
        if let Some(lib) = self.retarget.library.clone() {
            ui.small(format!("Motion library: {}", lib.display()));
            if self.retarget.library_files.is_none() {
                self.retarget.library_files = Some(crate::motion_library::list(&lib, &self.import_filter()));
            }
            let files = self.retarget.library_files.clone().unwrap_or_default();
            let current = self.retarget.motion.as_ref().map(|m| m.path.clone());
            egui::CollapsingHeader::new(format!("Motions in the library ({})", files.len())).id_salt("motion_library_list").default_open(true).show(ui, |ui| {
                if files.is_empty() {
                    ui.small("No motion files here yet. Load one with Browse…, or choose the folder your motions are in.");
                }
                egui::ScrollArea::vertical().id_salt("motion_library_scroll").max_height(240.0).show(ui, |ui| {
                    for f in &files {
                        let name = crate::motion_library::display_name(&lib, f);
                        if ui.selectable_label(current.as_deref() == Some(f.as_path()), &name).on_hover_text("Click to load this motion").clicked() {
                            load = Some(f.to_path_buf());
                        }
                    }
                });
            });
        }
        if let Some(p) = load {
            match self.retarget.load(&self.registry, &p) {
                Ok(()) => self.status = format!("Motion loaded: {}", self.retarget.path_text),
                Err(e) => self.retarget.error = Some(format!("Cannot load {}: {e}", p.display())),
            }
        }
        if let Some(e) = &self.retarget.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some(n) = &self.retarget.library_note {
            ui.small(n);
        }

        let Some(m) = &self.retarget.motion else {
            ui.label("No motion file loaded.");
            self.resample_section(ui);
            return;
        };
        let clips: Vec<String> = m.scene.animations.iter().map(|c| c.name.clone()).collect();
        let summary = format!("Motion: {} clip(s), {} skeleton(s)", clips.len(), m.scene.skeletons.len());
        ui.label(&summary);

        let auto = rt::pick_clip(&m.scene, None).map(|c| c.name.clone()).ok();
        let shown = self.retarget.clip.clone().or(auto.clone()).unwrap_or_else(|| "(none)".into());
        egui::ComboBox::from_label("Source clip").selected_text(shown).show_ui(ui, |ui| {
            for c in &clips {
                ui.selectable_value(&mut self.retarget.clip, Some(c.clone()), c);
            }
        });
        if self.doc.scene.skeletons.len() > 1 {
            let names: Vec<String> = self.doc.scene.skeletons.iter().map(|s| s.name.clone()).collect();
            let cur = names.get(self.retarget.target_skeleton).cloned().unwrap_or_default();
            egui::ComboBox::from_label("Target skeleton").selected_text(cur).show_ui(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    ui.selectable_value(&mut self.retarget.target_skeleton, i, n);
                }
            });
        }

        egui::CollapsingHeader::new("Options").default_open(true).show(ui, |ui| {
            let u = &mut self.retarget;
            ui.checkbox(&mut u.use_fps, "Resample at a fixed rate (otherwise at the source keys)");
            if u.use_fps {
                number(ui, "Keys per second", &mut u.fps, 1.0..=240.0, 1.0);
            }
            ui.checkbox(&mut u.in_place, "In place (remove horizontal root motion)");
            ui.checkbox(&mut u.use_root_scale, "Set the root motion scale (otherwise the hip-height ratio)");
            if u.use_root_scale {
                number(ui, "Root motion scale", &mut u.root_scale, 0.01..=100.0, 0.01);
            }
            ui.checkbox(&mut u.copy_translations, "Copy translations of non-root bones");
            ui.checkbox(&mut u.align_rest, "Align rest poses (T-pose onto A-pose)");
            ui.checkbox(&mut u.first_frame_rest, "The first frame is the source's reference pose");
            ui.label("New clip name (empty: the source clip's)");
            let r = ui.add(egui::TextEdit::singleline(&mut u.name).desired_width(f32::INFINITY));
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "New clip name"));
        });

        egui::CollapsingHeader::new("Foot locking").default_open(false).show(ui, |ui| {
            let u = &mut self.retarget;
            ui.checkbox(&mut u.foot_lock.enabled, "Lock feet in contact (pin them with two-bone IK)");
            if !u.foot_lock.enabled {
                ui.small("Off: feet keep the transferred motion and may slide when proportions differ.");
                return;
            }
            ui.label("Effectors");
            ui.horizontal_wrapped(|ui| {
                for (e, label) in
                    [(Effector::LeftFoot, "Left foot"), (Effector::RightFoot, "Right foot"), (Effector::LeftHand, "Left hand"), (Effector::RightHand, "Right hand")]
                {
                    let mut on = u.foot_lock.effectors.contains(&e);
                    if ui.checkbox(&mut on, label).changed() {
                        u.foot_lock.effectors.retain(|x| *x != e);
                        if on {
                            u.foot_lock.effectors.push(e);
                            u.foot_lock.effectors.sort();
                        }
                    }
                }
            });
            ui.small("Thresholds are in leg (or arm) lengths, so they suit any character size.");
            number(ui, "Contact height (leg lengths)", &mut u.foot_lock.height, 0.001..=1.0, 0.005);
            number(ui, "Contact speed (leg lengths per second)", &mut u.foot_lock.speed, 0.01..=10.0, 0.01);
            number(ui, "Release factor (hysteresis)", &mut u.foot_lock.release, 1.0..=10.0, 0.05);
            number(ui, "Shortest contact (seconds)", &mut u.foot_lock.min_contact, 0.0..=5.0, 0.01);
            ui.horizontal(|ui| {
                let label = "Blend keys";
                ui.label(label);
                let r = ui.add(egui::DragValue::new(&mut u.foot_lock.blend_frames).range(0..=MAX_BLEND_FRAMES));
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SpinButton, true, label));
            });
            ui.checkbox(&mut u.use_ground, "Set the ground height (otherwise the lowest rest joint)");
            if u.use_ground {
                number(ui, "Ground height", &mut u.ground, -1.0e6..=1.0e6, 0.01);
            }
            if u.foot_lock.effectors.is_empty() {
                ui.colored_label(ui.visuals().warn_fg_color, "Choose at least one effector.");
            }
        });

        let preview = self.retarget.preview(&self.doc.scene);
        egui::CollapsingHeader::new("Bone map").default_open(true).show(ui, |ui| match &preview {
            Err(e) => {
                ui.colored_label(ui.visuals().warn_fg_color, e);
            }
            Ok((si, map)) => {
                let sources: Vec<String> =
                    self.retarget.motion.as_ref().map(|m| m.scene.skeletons[*si].bones.iter().map(|b| b.name.clone()).collect()).unwrap_or_default();
                let line = format!("{} of {} target bones mapped", map.mapped(), map.entries.len());
                ui.label(&line);
                if ui.button("Reset map").clicked() {
                    self.retarget.overrides.clear();
                }
                egui::ScrollArea::vertical().max_height(320.0).id_salt("retarget_map").show(ui, |ui| {
                    egui::Grid::new("retarget_map_grid").striped(true).show(ui, |ui| {
                        for (i, e) in map.entries.iter().enumerate() {
                            ui.label(&e.target_name);
                            let text = match (&e.source_name, e.rule) {
                                (Some(s), Some(r)) => format!("{s} ({})", r.id()),
                                _ => "Unmapped".to_string(),
                            };
                            let mut pick: Option<Option<String>> = self.retarget.overrides.get(&e.target_name).cloned();
                            let before = pick.clone();
                            egui::ComboBox::from_id_salt(("retarget_map", i)).selected_text(text).show_ui(ui, |ui| {
                                ui.selectable_value(&mut pick, None, "Automatic");
                                ui.selectable_value(&mut pick, Some(None), "Unmapped");
                                for s in &sources {
                                    ui.selectable_value(&mut pick, Some(Some(s.clone())), s);
                                }
                            });
                            if pick != before {
                                match pick {
                                    None => self.retarget.overrides.remove(&e.target_name),
                                    Some(v) => self.retarget.overrides.insert(e.target_name.clone(), v),
                                };
                            }
                            ui.end_row();
                        }
                    });
                });
            }
        });

        let can = preview.is_ok();
        ui.horizontal(|ui| {
            if ui.add_enabled(can, egui::Button::new("Check retarget")).clicked()
                && let Some(m) = &self.retarget.motion
            {
                let req = self.retarget.request();
                match self.doc.check_retarget_quality(&m.scene, &req) {
                    Ok(q) => {
                        self.retarget.error = None;
                        self.status = format!("Retarget quality: {:.0}%, {} issue(s)", q.score * 100.0, q.issues.len());
                        self.retarget.quality = Some(q);
                    }
                    Err(e) => self.retarget.error = Some(e),
                }
            }
            if ui.add_enabled(can, egui::Button::new("Retarget clip")).clicked()
                && let Some(m) = &self.retarget.motion
            {
                let req = self.retarget.request();
                let import = m.report.clone();
                let scene = m.scene.clone();
                self.doc.reports.push(import);
                match self.doc.retarget_from(&scene, &req) {
                    Ok(plan) => {
                        self.retarget.error = None;
                        self.retarget.quality = None;
                        self.timeline.selected = Some(plan.clip_name.clone());
                        let r = &plan.result;
                        let locked = r.foot_lock.as_ref().map_or(String::new(), |f| {
                            format!(", {} contact(s) locked, {} clamped key(s)", f.contacts(), f.clamped_frames())
                        });
                        self.status = format!(
                            "Retargeted '{}': {} of {} bones mapped, {} keys{locked} (one undo step; see the report)",
                            plan.clip_name,
                            r.map.mapped(),
                            r.map.entries.len(),
                            r.keys
                        );
                    }
                    Err(e) => {
                        self.retarget.error = Some(e.clone());
                        self.edit(Err(e));
                    }
                }
            }
        });
        if let Some(q) = &self.retarget.quality {
            egui::CollapsingHeader::new(format!("Retarget quality ({:.0}%)", q.score * 100.0)).default_open(!q.issues.is_empty()).show(ui, |ui| {
                if q.issues.is_empty() {
                    ui.label("No quality issues found.");
                }
                for i in &q.issues {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("{}: {}", i.code.id(), i.message));
                    ui.small(format!("→ {}", i.suggestion));
                }
            });
        }
        self.resample_section(ui);
    }

    fn resample_section(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Resample a clip").default_open(false).show(ui, |ui| {
            let Some(clip) = self
                .timeline
                .selected
                .clone()
                .filter(|n| self.doc.scene.animations.iter().any(|c| &c.name == n))
                .or_else(|| self.doc.scene.animations.first().map(|c| c.name.clone()))
            else {
                ui.label("The scene has no clip.");
                return;
            };
            ui.label(format!("Clip: {clip} (choose another in the Timeline)"));
            number(ui, "Resample rate", &mut self.retarget.resample_fps, 1.0..=240.0, 1.0);
            if ui.button("Resample clip").clicked() {
                let fps = self.retarget.resample_fps;
                match self.doc.resample_clip(&clip, fps) {
                    Ok(keys) => self.status = format!("Resampled '{clip}' at {fps} fps: {keys} keys per channel (one undo step)"),
                    Err(e) => self.edit(Err(e)),
                }
            }
        });
    }
}
