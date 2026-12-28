//! Rig panel: Pose drivers (ADR-0078 slice 2). A driver reads the selected
//! bone's rotation and sets corrective blend shape weights; each pose is a
//! rotation of the bone and the weights wanted there.

use super::Studio;
use crate::document::BoneRef;
use bw_ir::{IrPoseDriver, PoseDriverMode};
use bw_math::Quat;
use bw_rig_engine::pose_driver::{driver_space, relative_rotation, rotation_distance};
use eframe::egui;

impl Studio {
    /// The bone's rotation relative to its rest in the pose shown (Pose
    /// mode: FK or the clip frame, with constraints), `None` outside Pose
    /// mode.
    pub(crate) fn current_relative_rotation(&self, b: BoneRef) -> Option<Quat> {
        let p = self.pose.as_ref()?;
        let rest = self.doc.scene.skeletons.get(b.skeleton)?.bones.get(b.bone)?.rest_local.r;
        let local = p.preview(&self.doc.scene).pose.skeletons.get(b.skeleton)?.locals.get(b.bone)?.r;
        Some(relative_rotation(rest, local))
    }

    /// Automatic corrective for the pose shown (Pose mode), on `mesh`.
    pub(crate) fn add_corrective_now(&mut self, driver: u32, mesh: u32) -> Result<(), String> {
        let p = self.pose.as_ref().ok_or("turn on Pose mode and pose the bone first")?;
        let pv = p.preview_without_drivers(&self.doc.scene);
        let source = crate::document_pose_drivers::CorrectiveSource::Automatic { smoothing: bw_rig_engine::corrective::DEFAULT_SMOOTHING };
        let made = self.doc.add_corrective(driver, mesh, &pv.pose, pv.morph_weights.as_deref(), source)?;
        self.doc.notes.push(format!("Corrective '{}' moves {} vertices; it is driven by pose {}", made.shape, made.moved, made.pose + 1));
        Ok(())
    }

    pub(crate) fn pose_drivers_section(&mut self, ui: &mut egui::Ui, active: BoneRef) {
        let Some(key) = self.doc.bone_key(active) else { return };
        let current = self.current_relative_rotation(active);
        self.sculpt_settings(ui);
        if ui.button("Add pose driver").on_hover_text("Drive corrective blend shapes from this bone's rotation (pose-space correctives)").clicked() {
            let r = self.doc.add_pose_driver(key).map(|_| ());
            self.edit(r);
        }
        let owned: Vec<IrPoseDriver> = self.doc.scene.rig.pose_drivers.iter().filter(|d| d.bone == key).cloned().collect();
        if owned.is_empty() {
            ui.label("No pose drivers on this bone.");
        }
        if current.is_none() && !owned.is_empty() {
            ui.label("Turn on Pose mode to add poses from the current pose.");
        }
        for d in owned {
            self.pose_driver_row(ui, d, active, current);
        }
    }

    fn pose_driver_row(&mut self, ui: &mut egui::Ui, d: IrPoseDriver, active: BoneRef, current: Option<Quat>) {
        let mut edited = d.clone();
        let mut act: Option<Result<(), String>> = None;
        ui.separator();
        ui.horizontal(|ui| {
            ui.checkbox(&mut edited.enabled, "").on_hover_text("Enabled");
            ui.strong(&d.name);
            egui::ComboBox::from_id_salt(("driver_mode", d.id)).selected_text(mode_label(edited.mode)).show_ui(ui, |ui| {
                for m in [PoseDriverMode::Rotation, PoseDriverMode::Swing] {
                    ui.selectable_value(&mut edited.mode, m, mode_label(m));
                }
            });
        });
        ui.horizontal(|ui| {
            let mut auto = edited.radius.is_none();
            if ui.checkbox(&mut auto, "automatic radius").on_hover_text("How far from a pose its shapes fade out: by default the mean angle between the poses").changed() {
                edited.radius = if auto { None } else { Some(bw_rig_engine::pose_driver::solve_driver(&self.doc.scene, &d).map_or(1.0, |s| s.radius)) };
            }
            if let Some(r) = &mut edited.radius {
                let resp = ui.add(egui::Slider::new(r, 0.05..=std::f64::consts::PI).custom_formatter(|v, _| format!("{:.0}°", v.to_degrees())).text("radius"));
                if resp.changed() {
                    self.drag_tx("pose driver radius", resp.id);
                }
            }
        });
        let add = ui.add_enabled(current.is_some(), egui::Button::new("Add pose from current")).on_hover_text("Store the bone's rotation in the current pose; then choose the shapes it sets");
        if add.clicked()
            && let Some(q) = current
        {
            act = Some(self.doc.add_driver_pose(d.id, q).map(|_| ()));
        }
        if let Some(q) = current
            && let Some(p) = &self.pose
            && let Some(s) = bw_rig_engine::pose_driver::solve_driver(&self.doc.scene, &d)
        {
            let now = s.evaluate(&self.doc.scene, &p.preview(&self.doc.scene).pose);
            let text: Vec<String> = s.outputs.iter().zip(&now).map(|(&(mi, si), w)| format!("{} {w:.2}", self.doc.scene.meshes[mi].blend_shapes[si].name)).collect();
            ui.label(format!("Now ({:.0}° from rest): {}", rotation_distance(driver_space(d.mode, q), bw_math::QUAT_IDENTITY).to_degrees(), text.join(", ")));
        }
        let skinned: Vec<(u32, String)> = self.doc.scene.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == d.bone.skeleton)).map(|m| (m.id, m.name.clone())).collect();
        if current.is_some() && !skinned.is_empty() {
            ui.horizontal(|ui| {
                for (mesh, name) in &skinned {
                    let b = ui.button(format!("Automatic corrective: {name}")).on_hover_text("Make a blend shape that gives this pose the volume dual-quaternion skinning keeps (LBS collapses bent and twisted joints), driven by this pose. Exports carry it as a blend shape with baked weights");
                    if b.clicked() {
                        act = Some(self.add_corrective_now(d.id, *mesh));
                    }
                }
            });
        }
        let shapes: Vec<(u32, String, String)> = self.doc.scene.meshes.iter().flat_map(|m| m.blend_shapes.iter().map(move |b| (m.id, m.name.clone(), b.name.clone()))).collect();
        let mut remove_pose = None;
        let mut go_to = None;
        let mut sculpt = None;
        let sculpting = self.sculpt.as_ref().map(|s| (s.mesh, s.shape.clone()));
        for (i, p) in edited.poses.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.label(format!("Pose {}: {:.0}° from rest", i + 1, rotation_distance(driver_space(d.mode, p.rotation), bw_math::QUAT_IDENTITY).to_degrees()));
                if ui.add_enabled(current.is_some(), egui::Button::new("Go to")).on_hover_text("Put the bone in this pose (Pose mode)").clicked() {
                    go_to = Some(p.rotation);
                }
                if ui.button("Remove").clicked() {
                    remove_pose = Some(i);
                }
            });
            ui.indent(("driver_pose", d.id, i), |ui| {
                let mut drop = None;
                for (k, m) in p.morphs.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        let resp = ui.add(egui::Slider::new(&mut m.weight, 0.0..=1.0).text(&m.shape));
                        if resp.changed() {
                            self.drag_tx("pose driver weight", resp.id);
                        }
                        if skinned.iter().any(|(id, _)| *id == m.mesh) {
                            let on = sculpting.as_ref().is_some_and(|(mesh, shape)| *mesh == m.mesh && *shape == m.shape);
                            if ui.selectable_label(on, "Sculpt").on_hover_text("Shape this corrective with brushes in the current pose (Grab, Smooth, Inflate, Relax)").clicked() {
                                sculpt = Some((m.mesh, m.shape.clone()));
                            }
                        }
                        if ui.small_button("x").on_hover_text("Stop setting this shape at this pose").clicked() {
                            drop = Some(k);
                        }
                    });
                }
                if let Some(k) = drop {
                    p.morphs.remove(k);
                }
                let free: Vec<&(u32, String, String)> = shapes.iter().filter(|(mesh, _, shape)| !p.morphs.iter().any(|m| m.mesh == *mesh && m.shape == *shape)).collect();
                egui::ComboBox::from_id_salt(("driver_add_shape", d.id, i)).selected_text("Add shape…").show_ui(ui, |ui| {
                    if free.is_empty() {
                        ui.label("No other blend shapes in the scene");
                    }
                    for (mesh, mesh_name, shape) in free {
                        if ui.selectable_label(false, format!("{mesh_name}: {shape}")).clicked() {
                            crate::document_pose_drivers::set_binding(&mut p.morphs, *mesh, shape, 1.0);
                        }
                    }
                });
            });
        }
        if let Some((mesh, shape)) = sculpt {
            self.toggle_sculpt(mesh, &shape);
        }
        if let Some(i) = remove_pose {
            edited.poses.remove(i);
        }
        if ui.button("Remove driver").clicked() {
            act = Some(self.doc.remove_pose_driver(d.id));
        } else if act.is_none() && edited != d {
            act = Some(self.doc.set_pose_driver(edited));
        }
        if let Some(q) = go_to
            && let Some(p) = &mut self.pose
            && let Some(rest) = self.doc.scene.skeletons.get(active.skeleton).and_then(|s| s.bones.get(active.bone)).map(|b| b.rest_local)
        {
            let mut local = p.local(active).unwrap_or(rest);
            local.r = bw_math::quat_mul(rest.r, q);
            p.set_local(active, local);
        }
        if let Some(r) = act {
            self.edit(r);
        }
    }
}

fn mode_label(m: PoseDriverMode) -> &'static str {
    match m {
        PoseDriverMode::Rotation => "full rotation",
        PoseDriverMode::Swing => "swing only (ignore twist)",
    }
}
