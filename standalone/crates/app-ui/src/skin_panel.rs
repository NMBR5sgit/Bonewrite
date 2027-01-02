//! The Skin panel (spec §6.3): bind and automatic weights on a worker
//! thread with progress and cancel, cleanup operations, transfer, the
//! validation panel and stress test, weight-paint mode, the weight table,
//! envelope editing and the LBS/DQS preview toggle. Edits go through
//! [`Document`](crate::document::Document) commands.

use super::Studio;
use crate::document_skin::{WeightOp, region_of};
use crate::paint_mode::{HeatView, WeightPaint};
use bw_ir::{Envelope, Influence, MeshId, SkeletonId};
use bw_rig_engine::SkinMethod;
use bw_skinning::auto::{AutoInput, Method};
use bw_skinning::ops::{MirrorDirection, weight_of};
use bw_skinning::paint::{Brush, Falloff, set_active};
use bw_skinning::{AutoError, AutoOutput, AutoSettings, BindPlan, RigReport, SkinCheck};
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// Rows per weight-table page.
pub const TABLE_PAGE: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableFilter {
    #[default]
    All,
    /// Vertices the active paint bone influences.
    ActiveBone,
    /// Vertices the validation panel flags.
    Problems,
}

/// Stress-test result: (mesh, document revision, (vertex, bone) hot spots).
pub type Hotspots = (MeshId, u64, Vec<(u32, u32)>);

/// Automatic weights running on a worker thread.
pub(crate) struct SkinJob {
    pub mesh: MeshId,
    plan: BindPlan,
    epoch: u64,
    revision: u64,
    cancel: Arc<AtomicBool>,
    pub progress: Arc<Mutex<(f32, String)>>,
    rx: mpsc::Receiver<Result<AutoOutput, AutoError>>,
}

/// Skin panel inputs that are not scene data.
pub(crate) struct SkinUi {
    pub settings: AutoSettings,
    pub keep_existing: bool,
    pub skeleton: Option<SkeletonId>,
    pub limit: usize,
    pub prune: f32,
    pub smooth_iterations: usize,
    pub smooth_factor: f32,
    pub mirror_dir: MirrorDirection,
    pub transfer_from: Option<MeshId>,
    pub transfer_distance: f64,
    pub show_envelopes: bool,
    /// Validation of (mesh, document revision).
    pub check: Option<(MeshId, u64, SkinCheck)>,
    /// Scene-wide rig check (roadmap feature 1), keyed by document revision.
    pub rig_report: Option<(u64, RigReport)>,
    pub hotspots: Option<Hotspots>,
    pub table_filter: TableFilter,
    pub table_page: usize,
    pub job: Option<SkinJob>,
    /// Brush cursor (world centre, world radius) under the pointer.
    pub brush_cursor: Option<(glam::Vec3, f32)>,
    /// Last dab (mesh space) for spacing, gradient start.
    pub last_dab: Option<[f64; 3]>,
    pub gradient_start: Option<[f64; 3]>,
    /// Esc abandoned the stroke; the rest of this drag is ignored.
    pub stroke_cancelled: bool,
}

impl Default for SkinUi {
    fn default() -> Self {
        Self {
            settings: AutoSettings::default(),
            keep_existing: false,
            skeleton: None,
            limit: 4,
            prune: 0.01,
            smooth_iterations: 2,
            smooth_factor: 0.5,
            mirror_dir: MirrorDirection::PositiveToNegative,
            transfer_from: None,
            transfer_distance: 0.1,
            show_envelopes: false,
            check: None,
            rig_report: None,
            hotspots: None,
            table_filter: TableFilter::All,
            table_page: 0,
            job: None,
            brush_cursor: None,
            last_dab: None,
            gradient_start: None,
            stroke_cancelled: false,
        }
    }
}

fn method_label(m: Method) -> &'static str {
    m.label()
}

impl Studio {
    /// Start automatic weights for `mesh` on a worker thread. `region`
    /// limits the result to those vertices (others keep their weights).
    pub fn start_auto_weights(&mut self, mesh: MeshId, skeleton: SkeletonId, region: Option<Vec<bool>>) -> Result<(), String> {
        if self.skin.job.is_some() {
            return Err("automatic weights are already running".into());
        }
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let plan = bw_skinning::plan_bind(&self.doc.scene, mesh, skeleton).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let sk = self.doc.scene.skeleton(skeleton).ok_or("no such skeleton")?.clone();
        let mut settings = self.skin.settings.clone();
        if region.is_some() && plan.existing.is_none() {
            return Err("recomputing a region needs existing weights; bind the whole mesh first".into());
        }
        settings.vertex_mask = region;
        let (positions, indices, existing) = (plan.positions.clone(), plan.indices.clone(), plan.existing.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new((0.0f32, "starting".to_string())));
        let (tx, rx) = mpsc::channel();
        let (c, p) = (cancel.clone(), progress.clone());
        std::thread::Builder::new()
            .name("bonewrite-auto-weights".into())
            .spawn(move || {
                let input = AutoInput { positions: &positions, indices: &indices, skeleton: &sk, existing: existing.as_deref() };
                let r = bw_skinning::auto_weights(&input, &settings, &mut |f, stage| {
                    if let Ok(mut g) = p.lock() {
                        *g = (f, stage.to_string());
                    }
                    !c.load(Ordering::Relaxed)
                });
                let _ = tx.send(r);
            })
            .map_err(|e| format!("could not start the worker: {e}"))?;
        self.skin.job = Some(SkinJob { mesh, plan, epoch: self.epoch, revision: self.doc.history.revision(), cancel, progress, rx });
        self.status = "Computing automatic weights…".into();
        Ok(())
    }

    pub fn cancel_auto_weights(&mut self) {
        if let Some(j) = &self.skin.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn auto_weights_running(&self) -> bool {
        self.skin.job.is_some()
    }

    /// Apply a finished job. `block` waits for it (tests, headless).
    /// Results computed for a scene that changed meanwhile are discarded.
    pub fn poll_auto_weights(&mut self, block: bool) {
        let Some(job) = &self.skin.job else { return };
        let r = if block {
            job.rx.recv().map_err(|_| ())
        } else {
            match job.rx.try_recv() {
                Ok(r) => Ok(r),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err(()),
            }
        };
        let job = self.skin.job.take().expect("checked");
        match r {
            Err(()) => self.status = "Automatic weights failed: the worker stopped".into(),
            Ok(Err(AutoError::Cancelled)) => self.status = "Automatic weights cancelled; nothing changed".into(),
            Ok(Err(e)) => self.status = format!("Automatic weights failed: {e}"),
            Ok(Ok(out)) => {
                if job.epoch != self.epoch || job.revision != self.doc.history.revision() {
                    self.status = "The scene changed while weights were computed; result discarded, run it again".into();
                    return;
                }
                let (method, valid) = (out.method, out.check.is_valid());
                let r = self.doc.finish_bind(job.plan, out.weights, out.notes);
                match r {
                    Ok(()) => {
                        self.status = format!("Bound with {}{}", method.label(), if valid { "" } else { " — validation found problems" });
                        if !valid {
                            self.show_report = true;
                        }
                    }
                    Err(m) => self.status = format!("Bind failed: {m}"),
                }
            }
        }
    }

    /// Enter or leave weight-paint mode for the selected mesh.
    pub fn set_weight_paint(&mut self, on: bool) {
        if !on {
            if let Some(mut p) = self.paint.take() {
                let r = p.end_stroke(&mut self.doc).map(|_| ());
                self.edit(r);
            }
            self.skin.brush_cursor = None;
            return;
        }
        let Some(mesh) = self.doc.selected_mesh() else {
            self.status = "Select a skinned mesh to paint weights".into();
            return;
        };
        match WeightPaint::new(&self.doc, mesh) {
            Ok(p) => {
                self.draw_off();
                self.paint = Some(p);
                self.sculpt = None;
                self.status = "Weight paint: drag to paint, Alt+drag to orbit".into();
            }
            Err(m) => self.status = m,
        }
    }

    /// Paint at the cursor. Returns `true` when the input was consumed.
    pub(crate) fn paint_input(&mut self, ui: &egui::Ui, resp: &egui::Response, size: glam::Vec2) -> bool {
        let Some(paint) = &self.paint else { return false };
        let Some(mi) = self.doc.mesh_index(paint.mesh) else { return false };
        let alt = ui.input(|i| i.modifiers.alt);
        let pointer = resp.hover_pos().or_else(|| resp.interact_pointer_pos());
        let hit = pointer.and_then(|p| {
            let l = p - resp.rect.min;
            self.view.surface_hit(&self.doc.scene, &self.camera, glam::Vec2::new(l.x, l.y), size, mi)
        });
        let mesh = &self.doc.scene.meshes[mi];
        let local = hit.map(|h| {
            let mut p = [0.0f64; 3];
            for (k, &v) in h.tri.iter().enumerate() {
                let q = mesh.positions.get(v as usize).copied().unwrap_or([0.0; 3]);
                for (a, b) in p.iter_mut().zip(q) {
                    *a += h.bary[k] as f64 * b as f64;
                }
            }
            p
        });
        let scale = self.view.items.iter().find(|it| it.mesh_index == mi).map_or(1.0, |it| it.model.x_axis.truncate().length());
        self.skin.brush_cursor = hit.map(|h| (h.world, paint.settings.radius as f32 * scale));
        // Esc during a stroke abandons it (nothing is committed); the rest
        // of the drag is ignored until the button is released.
        let dragging = resp.dragged_by(egui::PointerButton::Primary);
        if self.skin.stroke_cancelled {
            if !dragging {
                self.skin.stroke_cancelled = false;
            }
            return dragging || resp.drag_stopped_by(egui::PointerButton::Primary);
        }
        // (egui itself ends the drag on Esc, so this checks the open stroke.)
        if (paint.painting() || self.skin.gradient_start.is_some()) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if let Some(p) = self.paint.as_mut() {
                p.cancel_stroke();
            }
            self.skin.stroke_cancelled = true;
            self.skin.last_dab = None;
            self.skin.gradient_start = None;
            self.status = "Stroke cancelled; nothing changed".into();
            return true;
        }
        if alt || !(resp.dragged_by(egui::PointerButton::Primary) || resp.drag_stopped_by(egui::PointerButton::Primary) || resp.clicked()) {
            return false;
        }
        let paint = self.paint.as_mut().expect("checked");
        let pressure = ui.input(|i| i.multi_touch().map_or(1.0, |t| t.force.clamp(0.05, 1.0)));
        if paint.settings.brush == Brush::Gradient {
            if resp.drag_started_by(egui::PointerButton::Primary) {
                self.skin.gradient_start = local;
            }
            if resp.drag_stopped_by(egui::PointerButton::Primary)
                && let (Some(a), Some(b)) = (self.skin.gradient_start.take(), local)
            {
                paint.gradient(a, b);
                let r = paint.end_stroke(&mut self.doc).map(|_| ());
                self.edit(r);
            }
            return true;
        }
        if let Some(p) = local {
            let spacing = paint.settings.radius * 0.25;
            if self.skin.last_dab.is_none_or(|q| bw_math::length(bw_math::sub(p, q)) >= spacing) || resp.clicked() {
                paint.dab(p, pressure);
                self.skin.last_dab = Some(p);
            }
        }
        if resp.drag_stopped_by(egui::PointerButton::Primary) || resp.clicked() {
            self.skin.last_dab = None;
            let r = paint.end_stroke(&mut self.doc);
            match r {
                Ok(n) if n > 0 => self.status = format!("Painted {n} vertex(es)"),
                Ok(_) => {}
                Err(m) => self.status = format!("Paint failed: {m}"),
            }
        }
        true
    }

    fn cached_check(&mut self, mesh: MeshId) -> Option<SkinCheck> {
        let rev = self.doc.history.revision();
        if !self.skin.check.as_ref().is_some_and(|(m, r, _)| *m == mesh && *r == rev) {
            let limit = self.skin.settings.max_influences.max(1);
            self.skin.check = self.doc.check_skin(mesh, limit).map(|c| (mesh, rev, c));
        }
        self.skin.check.as_ref().map(|(_, _, c)| c.clone())
    }

    pub(crate) fn skin_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Skin");
        ui.horizontal(|ui| {
            ui.label("Preview");
            let mut m = self.view.method;
            ui.selectable_value(&mut m, SkinMethod::Linear, "LBS").on_hover_text("Linear blend skinning (what exports carry)");
            ui.selectable_value(&mut m, SkinMethod::DualQuaternion, "DQS").on_hover_text("Dual-quaternion preview: keeps volume at twisting joints; exports still use LBS");
            if m != self.view.method {
                self.view.method = m;
                self.evaluated = None;
            }
            ui.checkbox(&mut self.skin.show_envelopes, "Envelopes");
        });
        if let Some(job) = &self.skin.job {
            let (f, stage) = job.progress.lock().map(|g| g.clone()).unwrap_or((0.0, String::new()));
            let name = self.doc.scene.mesh(job.mesh).map_or("?", |m| m.name.as_str());
            ui.label(format!("Automatic weights for '{name}'"));
            ui.add(egui::ProgressBar::new(f).text(format!("{stage} ({:.0} %)", f * 100.0)));
            if ui.button("Cancel").clicked() {
                self.cancel_auto_weights();
            }
            ui.ctx().request_repaint();
            return;
        }
        let Some(mesh) = self.doc.selected_mesh() else {
            ui.weak("Select a mesh to bind or edit its weights.");
            if self.skin.show_envelopes {
                self.envelope_section(ui);
            }
            return;
        };
        let skinned = self.doc.weights(mesh).is_some();
        egui::CollapsingHeader::new("Bind").default_open(true).show(ui, |ui| self.bind_section(ui, mesh, skinned));
        if skinned {
            egui::CollapsingHeader::new("Weight paint").default_open(true).show(ui, |ui| self.paint_section(ui, mesh));
            egui::CollapsingHeader::new("Cleanup").default_open(false).show(ui, |ui| self.cleanup_section(ui, mesh));
            egui::CollapsingHeader::new("Validation").default_open(true).show(ui, |ui| self.validation_section(ui, mesh));
            egui::CollapsingHeader::new("Weight table").default_open(false).show(ui, |ui| self.table_section(ui, mesh));
        }
        egui::CollapsingHeader::new("Envelopes").default_open(false).show(ui, |ui| self.envelope_section(ui));
    }

    fn bind_section(&mut self, ui: &mut egui::Ui, mesh: MeshId, skinned: bool) {
        let skeletons: Vec<(SkeletonId, String)> = self.doc.scene.skeletons.iter().map(|s| (s.id, s.name.clone())).collect();
        if skeletons.is_empty() {
            ui.weak("Create or load a skeleton first.");
            return;
        }
        let current = self.skin.skeleton.filter(|s| skeletons.iter().any(|(id, _)| id == s)).or_else(|| self.doc.skin_skeleton_for(mesh));
        let mut sel = current.unwrap_or(skeletons[0].0);
        let name = skeletons.iter().find(|(id, _)| *id == sel).map_or("?", |(_, n)| n.as_str()).to_string();
        egui::ComboBox::from_id_salt("bind skeleton").selected_text(name).show_ui(ui, |ui| {
            for (id, n) in &skeletons {
                ui.selectable_value(&mut sel, *id, n);
            }
        });
        self.skin.skeleton = Some(sel);
        let s = &mut self.skin.settings;
        egui::ComboBox::from_id_salt("auto method").selected_text(method_label(s.method)).show_ui(ui, |ui| {
            for m in Method::ALL {
                ui.selectable_value(&mut s.method, m, m.label());
            }
        });
        ui.horizontal(|ui| {
            ui.label("Max influences");
            ui.add(egui::DragValue::new(&mut s.max_influences).range(1..=16));
            ui.label("Prune <");
            ui.add(egui::DragValue::new(&mut s.prune_below).range(0.0..=0.5).speed(0.001));
        });
        if matches!(s.method, Method::Voxel | Method::Auto) {
            ui.horizontal(|ui| {
                ui.label("Voxels");
                ui.add(egui::DragValue::new(&mut s.voxel_resolution).range(16..=512));
                ui.label("Falloff");
                ui.add(egui::DragValue::new(&mut s.voxel_falloff).range(0.5..=16.0).speed(0.05));
            });
        }
        let mut symmetric = s.symmetry.is_some();
        if ui.checkbox(&mut symmetric, "Symmetric (compute +side, mirror)").on_hover_text("Uses the rig's symmetry plane").changed() {
            s.symmetry = symmetric.then(|| (self.doc.scene.rig.symmetry.clone(), MirrorDirection::PositiveToNegative));
        }
        if skinned {
            ui.checkbox(&mut self.skin.keep_existing, "Keep existing weights when re-binding");
        }
        ui.horizontal(|ui| {
            let label = if skinned { "Re-bind" } else { "Bind with automatic weights" };
            if ui.button(label).clicked() {
                if self.skin.keep_existing && skinned {
                    let settings = self.skin.settings.clone();
                    let r = self.doc.bind_auto(mesh, sel, &settings, true).map(|_| ());
                    self.edit(r);
                } else {
                    let r = self.start_auto_weights(mesh, sel, None);
                    self.edit(r);
                }
            }
            if skinned {
                let bones: Vec<u32> = self.doc.selected_bones().iter().filter(|b| self.doc.scene.skeletons.get(b.skeleton).is_some_and(|k| k.id == sel)).map(|b| b.bone as u32).collect();
                if ui.add_enabled(!bones.is_empty(), egui::Button::new("Recompute selected bones")).on_hover_text("Recompute the vertices the selected bones dominate; the rest keep their weights").clicked() {
                    let region = self.doc.weights(mesh).map(|w| region_of(w, &bones));
                    let r = self.start_auto_weights(mesh, sel, region);
                    self.edit(r);
                }
            }
        });
        if skinned {
            ui.horizontal(|ui| {
                if ui.button("Unbind").clicked() {
                    self.set_weight_paint(false);
                    let r = self.doc.unbind(mesh);
                    self.edit(r);
                }
                if ui.button("Rebuild rig on mesh").on_hover_text("Re-fit the bound skeleton to the mesh's current geometry and recompute automatic weights; one undo step").clicked() {
                    let settings = self.skin.settings.clone();
                    match self.doc.rebuild_rig(mesh, &settings) {
                        Ok(n) => self.status = format!("Rebuilt the rig; {n} vertices changed weights"),
                        Err(m) => self.status = format!("Edit failed: {m}"),
                    }
                }
                if ui.button("Re-capture bind matrices").on_hover_text("Inverse bind matrices from the current bind pose; weights kept").clicked() {
                    let r = self.doc.rebind_matrices(mesh);
                    self.edit(r);
                }
            });
            if ui
                .button("Add ribcage from body shape")
                .on_hover_text("For a body with no rib geometry whose chest moves with the arms: adds rib bones inside the chest at each upper spine bone and recomputes automatic weights on every mesh bound to this skeleton, so the chest follows the spine. One undo step")
                .clicked()
            {
                match self.doc.add_body_ribcage(sel) {
                    Ok(s) => self.status = s,
                    Err(m) => self.status = format!("Edit failed: {m}"),
                }
            }
            if ui
                .button("Add soft tissue (breasts, glutes, belly)")
                .on_hover_text("Adds jiggle bones with springs inside the breasts, buttocks and belly, each taking a smooth share of the trunk weight there, so they lag and settle when the body moves. Played back live and baked to keys on export. One undo step")
                .clicked()
            {
                match self.doc.add_soft_tissue(sel) {
                    Ok(s) => self.status = s,
                    Err(m) => self.status = format!("Edit failed: {m}"),
                }
            }
            if ui
                .button("Add pelvic soft tissue (opening)")
                .on_hover_text("Lets the opening between the legs part a little when the thighs spread (jumping jacks, squats, wide dance steps) and stay shut walking: a blend shape per side set by a pose driver on each thigh. The weights do not change. Baked to morph keys on export. One undo step")
                .clicked()
            {
                match self.doc.add_pelvic_soft_tissue(sel) {
                    Ok(s) => self.status = s,
                    Err(m) => self.status = format!("Edit failed: {m}"),
                }
            }
            let two = self.doc.selected_in_active_skeleton().filter(|(k, ids)| *k == sel && ids.len() == 2).map(|(_, ids)| [ids[0], ids[1]]);
            if ui
                .add_enabled(two.is_some(), egui::Button::new("Drive pelvic opening with 2 selected bones"))
                .on_hover_text("Select the two bones you placed at the opening between the legs. They are put under the hips, rolled to widen along her left-right axis and made to scale sideways when the thighs spread (half each thigh), taking skin weight only from bones that move as the hips. Replaces the pelvic soft tissue shapes. Baked to scale keys on export. One undo step")
                .on_disabled_hover_text("Select exactly two bones of this skeleton (Ctrl+click the second)")
                .clicked()
                && let Some(bones) = two
            {
                match self.doc.drive_pelvic_bones(sel, bones) {
                    Ok(s) => self.status = s,
                    Err(m) => self.status = format!("Edit failed: {m}"),
                }
            }
        }
        let others: Vec<(MeshId, String)> = self.doc.scene.meshes.iter().filter(|m| m.id != mesh && m.skin.is_some()).map(|m| (m.id, m.name.clone())).collect();
        if !others.is_empty() {
            ui.horizontal(|ui| {
                let mut from = self.skin.transfer_from.filter(|f| others.iter().any(|(id, _)| id == f)).unwrap_or(others[0].0);
                let name = others.iter().find(|(id, _)| *id == from).map_or("?", |(_, n)| n.as_str()).to_string();
                egui::ComboBox::from_id_salt("transfer from").selected_text(name).show_ui(ui, |ui| {
                    for (id, n) in &others {
                        ui.selectable_value(&mut from, *id, n);
                    }
                });
                self.skin.transfer_from = Some(from);
                ui.add(egui::DragValue::new(&mut self.skin.transfer_distance).range(0.0..=1e6).speed(0.01).prefix("≤ "));
                if ui.button("Transfer weights").on_hover_text("Bind this mesh to the source's skeleton with weights from its closest surface").clicked() {
                    let r = self.doc.transfer_weights(from, mesh, self.skin.transfer_distance).map(|st| {
                        self.status = format!("Transferred weights to {} vertex(es), {} out of reach", st.changed.len(), st.failed.len());
                    });
                    self.edit(r);
                }
            });
        }
    }

    fn locks(&self) -> Vec<bool> {
        self.paint.as_ref().map(|p| p.locked.clone()).unwrap_or_default()
    }

    fn cleanup_section(&mut self, ui: &mut egui::Ui, mesh: MeshId) {
        let locked = self.locks();
        let mut op = None;
        ui.horizontal(|ui| {
            if ui.button("Normalize").clicked() {
                op = Some(WeightOp::Normalize);
            }
            ui.add(egui::DragValue::new(&mut self.skin.limit).range(1..=16).prefix("max "));
            if ui.button("Limit").clicked() {
                op = Some(WeightOp::Limit(self.skin.limit));
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut self.skin.prune).range(0.0..=0.5).speed(0.001).prefix("< "));
            if ui.button("Prune").clicked() {
                op = Some(WeightOp::Prune(self.skin.prune));
            }
            ui.add(egui::DragValue::new(&mut self.skin.smooth_iterations).range(1..=50).prefix("× "));
            ui.add(egui::DragValue::new(&mut self.skin.smooth_factor).range(0.0..=1.0).speed(0.01));
            if ui.button("Smooth").clicked() {
                op = Some(WeightOp::Smooth { iterations: self.skin.smooth_iterations, factor: self.skin.smooth_factor });
            }
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.skin.mirror_dir, MirrorDirection::PositiveToNegative, "+ → −");
            ui.selectable_value(&mut self.skin.mirror_dir, MirrorDirection::NegativeToPositive, "− → +");
            if ui.button("Mirror").on_hover_text("Across the rig's symmetry plane, swapping left/right bones").clicked() {
                op = Some(WeightOp::Mirror(self.skin.mirror_dir));
            }
        });
        if !locked.iter().any(|x| *x) {
            ui.weak("Bone locks (weight paint) are respected by every operation.");
        }
        if let Some(op) = op {
            let r = self.doc.weight_op(mesh, op, &locked).map(|st| {
                self.status = format!("{}: {} vertex(es) changed{}", op.label(), st.changed.len(), if st.failed.is_empty() { String::new() } else { format!(", {} not fixable", st.failed.len()) });
            });
            self.edit(r);
        }
    }

    fn validation_section(&mut self, ui: &mut egui::Ui, mesh: MeshId) {
        ui.horizontal(|ui| {
            if ui.button("Check rig").on_hover_text("Check every skeleton and skinned mesh: leaf bones, zero-length bones, IK-singular joints, weights and collapse hot spots").clicked() {
                let rev = self.doc.history.revision();
                let limit = self.skin.limit;
                self.skin.rig_report = Some((rev, bw_skinning::check_rig(&self.doc.scene, limit, bw_skinning::validate::StressSettings::default())));
            }
            if let Some((rev, r)) = &self.skin.rig_report {
                let stale = *rev != self.doc.history.revision();
                let col = if r.is_clean() { egui::Color32::from_rgb(80, 200, 120) } else { ui.visuals().warn_fg_color };
                ui.colored_label(col, format!("{}{}", r.summary(), if stale { " (stale)" } else { "" }));
            }
        });
        if let Some((_, r)) = self.skin.rig_report.clone() {
            for e in &r.bone_issues {
                ui.colored_label(ui.visuals().warn_fg_color, format!("bone {}: {}", e.bone, e.detail));
            }
            for m in &r.mesh_issues {
                ui.colored_label(ui.visuals().warn_fg_color, format!("mesh {}: {} unweighted, {} over limit, {} hot spot vertex(es)", m.mesh, m.check.unweighted.len(), m.check.over_limit.len(), m.flips.len()));
            }
        }
        let Some(c) = self.cached_check(mesh) else { return };
        let row = |ui: &mut egui::Ui, n: usize, what: &str, error: bool| {
            if n == 0 {
                return;
            }
            let col = if error { ui.visuals().error_fg_color } else { ui.visuals().warn_fg_color };
            ui.colored_label(col, format!("{n} {what}"));
        };
        if c.is_valid() && c.is_clean() {
            ui.label(format!("✔ {} vertices, max {} influence(s): valid", c.vertices, c.max_influences));
        }
        if c.count_mismatch {
            ui.colored_label(ui.visuals().error_fg_color, "influence list count ≠ vertex count");
        }
        row(ui, c.unweighted.len(), "unweighted vertex(es)", true);
        row(ui, c.non_normalized.len(), "vertex(es) not normalized", true);
        row(ui, c.negative.len(), "vertex(es) with negative weights", true);
        row(ui, c.non_finite.len(), "vertex(es) with NaN/∞ weights", true);
        row(ui, c.bad_bone_index.len(), "vertex(es) naming missing bones", true);
        row(ui, c.over_limit.len(), &format!("vertex(es) over {} influences", c.limit), false);
        row(ui, c.duplicate_bone.len(), "vertex(es) listing a bone twice", false);
        row(ui, c.zero_influence_bones.len(), "deform bone(s) with no weight", false);
        row(ui, c.non_deform_weighted.len(), "non-deform bone(s) carrying weight", false);
        ui.horizontal(|ui| {
            if ui.button("Stress test").on_hover_text("Rotate every deform bone ±90° about each axis and flag collapsing triangles").clicked() {
                let rev = self.doc.history.revision();
                self.skin.hotspots = self.doc.stress_test(mesh).map(|h| (mesh, rev, h));
            }
            if let Some((m, rev, h)) = &self.skin.hotspots
                && *m == mesh
            {
                let stale = *rev != self.doc.history.revision();
                ui.label(format!("{} hot spot vertex(es){}", h.len(), if stale { " (stale)" } else { "" }));
            }
        });
        if let Some(p) = &mut self.paint
            && p.mesh == mesh
        {
            let mut flagged = c.problem_vertices();
            if let Some((m, _, h)) = &self.skin.hotspots
                && *m == mesh
            {
                flagged.extend(h.iter().map(|x| x.0));
                flagged.sort_unstable();
                flagged.dedup();
            }
            if flagged != p.flagged {
                p.flagged = flagged;
                if p.view == HeatView::Problems {
                    p.revision += 1;
                }
            }
        }
    }

    fn paint_section(&mut self, ui: &mut egui::Ui, mesh: MeshId) {
        let mut on = self.paint.as_ref().is_some_and(|p| p.mesh == mesh);
        if ui.checkbox(&mut on, "Weight paint mode").on_hover_text("Drag on the mesh to paint; Alt+drag orbits").changed() {
            self.set_weight_paint(false);
            if on {
                self.set_weight_paint(true);
            }
        }
        let Some(skel) = self.doc.scene.mesh(mesh).and_then(|m| m.skin.as_ref()).and_then(|s| self.doc.scene.skeleton(s.skeleton)) else { return };
        let bones: Vec<(String, bool)> = skel.bones.iter().map(|b| (b.name.clone(), b.deform)).collect();
        let Some(p) = &mut self.paint else { return };
        if p.mesh != mesh {
            return;
        }
        let s = &mut p.settings;
        egui::ComboBox::from_id_salt("brush").selected_text(s.brush.label()).show_ui(ui, |ui| {
            for b in Brush::ALL {
                ui.selectable_value(&mut s.brush, b, b.label());
            }
        });
        ui.horizontal(|ui| {
            ui.label("Radius");
            let speed = s.radius * 0.02;
            ui.add(egui::DragValue::new(&mut s.radius).range(1e-5..=1e6).speed(speed));
            ui.label("Strength");
            ui.add(egui::DragValue::new(&mut s.strength).range(0.0..=1.0).speed(0.01));
        });
        ui.horizontal(|ui| {
            if matches!(s.brush, Brush::Add | Brush::Subtract | Brush::Replace | Brush::Gradient) {
                ui.label("Value");
                ui.add(egui::DragValue::new(&mut s.value).range(0.0..=1.0).speed(0.01));
            }
            egui::ComboBox::from_id_salt("falloff").selected_text(format!("{:?}", s.falloff)).show_ui(ui, |ui| {
                for f in Falloff::ALL {
                    ui.selectable_value(&mut s.falloff, f, format!("{f:?}"));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.auto_normalize, "Auto-normalize");
            let mut sym = s.symmetry.is_some();
            if ui.checkbox(&mut sym, "X-mirror").on_hover_text("Paint the mirrored side and bone too (rig symmetry plane)").changed() {
                s.symmetry = sym.then(|| self.doc.scene.rig.symmetry.clone());
            }
        });
        let mut view = p.view;
        ui.horizontal(|ui| {
            ui.label("Show");
            ui.selectable_value(&mut view, HeatView::ActiveBone, "Active bone");
            ui.selectable_value(&mut view, HeatView::Problems, "Problems");
        });
        if view != p.view {
            p.view = view;
            p.revision += 1;
        }
        ui.label("Bones (click to paint, lock to protect):");
        egui::ScrollArea::vertical().id_salt("paint bones").max_height(180.0).show(ui, |ui| {
            for (i, (name, deform)) in bones.iter().enumerate() {
                ui.horizontal(|ui| {
                    if let Some(l) = p.locked.get_mut(i) {
                        ui.checkbox(l, "🔒").on_hover_text("Lock: painting and cleanup never change this bone");
                    }
                    let label = if *deform { name.clone() } else { format!("{name} (non-deform)") };
                    if ui.selectable_label(p.bone as usize == i, label).clicked() && p.bone as usize != i {
                        p.bone = i as u32;
                        p.revision += 1;
                    }
                });
            }
        });
    }

    fn table_section(&mut self, ui: &mut egui::Ui, mesh: MeshId) {
        let Some(weights) = self.doc.weights(mesh).cloned() else { return };
        let names: Vec<String> = self.doc.scene.mesh(mesh).and_then(|m| m.skin.as_ref()).and_then(|s| self.doc.scene.skeleton(s.skeleton)).map(|k| k.bones.iter().map(|b| b.name.clone()).collect()).unwrap_or_default();
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.skin.table_filter, TableFilter::All, "All");
            ui.selectable_value(&mut self.skin.table_filter, TableFilter::ActiveBone, "Paint bone");
            ui.selectable_value(&mut self.skin.table_filter, TableFilter::Problems, "Problems");
        });
        let rows: Vec<u32> = match self.skin.table_filter {
            TableFilter::All => (0..weights.len() as u32).collect(),
            TableFilter::ActiveBone => {
                let b = self.paint.as_ref().map(|p| p.bone);
                (0..weights.len() as u32).filter(|&v| b.is_some_and(|b| weight_of(&weights[v as usize], b) > 0.0)).collect()
            }
            TableFilter::Problems => self.cached_check(mesh).map(|c| c.problem_vertices()).unwrap_or_default(),
        };
        let pages = rows.len().div_ceil(TABLE_PAGE).max(1);
        self.skin.table_page = self.skin.table_page.min(pages - 1);
        ui.horizontal(|ui| {
            if ui.button("◀").clicked() {
                self.skin.table_page = self.skin.table_page.saturating_sub(1);
            }
            ui.label(format!("page {} / {pages} ({} vertices)", self.skin.table_page + 1, rows.len()));
            if ui.button("▶").clicked() {
                self.skin.table_page = (self.skin.table_page + 1).min(pages - 1);
            }
        });
        let locked = self.locks();
        let mut edit: Option<(u32, Vec<Influence>, egui::Id)> = None;
        egui::Grid::new("weight table").striped(true).num_columns(2).show(ui, |ui| {
            for &v in rows.iter().skip(self.skin.table_page * TABLE_PAGE).take(TABLE_PAGE) {
                ui.label(format!("#{v}"));
                ui.horizontal_wrapped(|ui| {
                    let list = &weights[v as usize];
                    for inf in list {
                        let name = names.get(inf.bone_index as usize).map_or("?", String::as_str);
                        let mut w = inf.weight;
                        let r = ui.add(egui::DragValue::new(&mut w).range(0.0..=1.0).speed(0.005).prefix(format!("{name}: ")));
                        if r.changed() {
                            let mut l = list.clone();
                            set_active(&mut l, inf.bone_index, w, &locked, true);
                            edit = Some((v, l, r.id));
                        }
                    }
                    if list.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, "unweighted");
                    }
                });
                ui.end_row();
            }
        });
        if let Some((v, l, id)) = edit {
            self.drag_tx("edit weight", id);
            let mut w = weights;
            w[v as usize] = l;
            let r = self.doc.set_weights(mesh, &w, "edit weight").map(|_| ());
            self.edit(r);
        }
    }

    fn envelope_section(&mut self, ui: &mut egui::Ui) {
        let Some(b) = self.doc.selected_bone() else {
            ui.weak("Select a bone to edit its envelope.");
            return;
        };
        let Some(bone) = self.doc.bone(b) else { return };
        let derived = bone.envelope.is_none();
        let mut env = bone.envelope.unwrap_or_else(|| Envelope::for_length(bone.length));
        ui.label(format!("'{}' envelope{}", bone.name, if derived { " (derived from length)" } else { "" }));
        let mut changed = None;
        ui.horizontal(|ui| {
            for (label, v) in [("head", &mut env.head_radius), ("tail", &mut env.tail_radius), ("falloff", &mut env.falloff)] {
                let r = ui.add(egui::DragValue::new(v).range(0.0..=1e6).speed(0.005).prefix(format!("{label} ")));
                if r.changed() {
                    changed = Some(r.id);
                }
            }
        });
        if let Some(id) = changed {
            self.drag_tx("envelope", id);
            let r = self.doc.set_envelope(b, Some(env));
            self.edit(r);
        }
        if !derived && ui.button("Use derived envelope").clicked() {
            let r = self.doc.set_envelope(b, None);
            self.edit(r);
        }
    }
}
