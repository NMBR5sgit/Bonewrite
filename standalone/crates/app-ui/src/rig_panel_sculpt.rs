//! Corrective sculpt in Studio (ADR-0078 slice 2): the brush settings in
//! the Pose drivers section and the viewport input. Brushes work on the
//! shape's bind-space deltas; the viewport shows the pose, so Grab drags
//! are carried back to bind space through the vertex's skinning.

use super::Studio;
use crate::sculpt_mode::CorrectiveSculpt;
use bw_ir::MeshId;
use bw_skinning::sculpt::CorrectiveBrush;
use eframe::egui;

/// Sculpt input between frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct SculptDrag {
    pub last_dab: Option<[f64; 3]>,
    /// Grab: the caught vertex, the bind-space centre and the last world
    /// point on the drag plane (through the first hit, facing the camera).
    pub grab: Option<(usize, [f64; 3], glam::Vec3)>,
    pub cancelled: bool,
}

impl Studio {
    /// Start (or with the same shape, stop) sculpting `shape` on `mesh`.
    pub(crate) fn toggle_sculpt(&mut self, mesh: MeshId, shape: &str) {
        if self.sculpt.as_ref().is_some_and(|s| s.mesh == mesh && s.shape == shape) {
            self.sculpt = None;
            self.status = "Corrective sculpt off".into();
            return;
        }
        match CorrectiveSculpt::new(&self.doc, mesh, shape) {
            Ok(s) => {
                self.draw_off();
                self.paint = None;
                self.sculpt = Some(s);
                self.sculpt_drag = None;
                self.status = format!("Sculpting corrective '{shape}': pose the bone where it applies, then drag on the mesh (Alt+drag orbits)");
            }
            Err(m) => self.status = m,
        }
    }

    /// Brush settings, shown while sculpting.
    pub(crate) fn sculpt_settings(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &mut self.sculpt else { return };
        let mut stop = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong(format!("Sculpting '{}'", s.shape));
                stop = ui.button("Done").clicked();
            });
            ui.horizontal(|ui| {
                for b in CorrectiveBrush::ALL {
                    ui.selectable_value(&mut s.settings.brush, b, b.label()).on_hover_text(brush_help(b));
                }
            });
            ui.add(egui::Slider::new(&mut s.settings.radius, 1e-4..=10.0).logarithmic(true).text("radius"));
            ui.add(egui::Slider::new(&mut s.settings.strength, 0.0..=1.0).text("strength"));
            if s.settings.brush == CorrectiveBrush::Inflate {
                ui.add(egui::Slider::new(&mut s.settings.inflate, -0.2..=0.2).text("inflate per dab (x radius)"));
            }
        });
        if stop {
            self.sculpt = None;
            self.status = "Corrective sculpt off".into();
        }
    }

    /// Sculpt at the cursor. Returns `true` when the input was consumed.
    pub(crate) fn sculpt_input(&mut self, ui: &egui::Ui, resp: &egui::Response, size: glam::Vec2) -> bool {
        let Some(sc) = &self.sculpt else { return false };
        let Some(mi) = self.doc.mesh_index(sc.mesh) else { return false };
        let Some(pose) = &self.pose else { return false };
        let pointer = resp.hover_pos().or_else(|| resp.interact_pointer_pos());
        let cursor = pointer.map(|p| {
            let l = p - resp.rect.min;
            glam::Vec2::new(l.x, l.y)
        });
        let hit = cursor.and_then(|c| self.view.surface_hit(&self.doc.scene, &self.camera, c, size, mi));
        let mesh = &self.doc.scene.meshes[mi];
        let bind = hit.map(|h| {
            let mut p = [0.0f64; 3];
            for (k, &v) in h.tri.iter().enumerate() {
                let q = mesh.positions.get(v as usize).copied().unwrap_or([0.0; 3]);
                for (a, b) in p.iter_mut().zip(q) {
                    *a += f64::from(h.bary[k]) * f64::from(b);
                }
            }
            p
        });
        let model = self.view.items.iter().find(|it| it.mesh_index == mi).map_or(glam::Mat4::IDENTITY, |it| it.model);
        self.skin.brush_cursor = hit.map(|h| (h.world, sc.settings.radius as f32 * model.x_axis.truncate().length()));
        let dragging = resp.dragged_by(egui::PointerButton::Primary);
        let drag = self.sculpt_drag.get_or_insert_with(SculptDrag::default);
        if drag.cancelled {
            if !dragging {
                drag.cancelled = false;
            }
            return dragging || resp.drag_stopped_by(egui::PointerButton::Primary);
        }
        if sc.sculpting() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            *drag = SculptDrag { cancelled: true, ..Default::default() };
            if let Some(s) = &mut self.sculpt {
                s.cancel_stroke();
            }
            self.status = "Stroke cancelled; nothing changed".into();
            return true;
        }
        if ui.input(|i| i.modifiers.alt) || !(dragging || resp.drag_stopped_by(egui::PointerButton::Primary) || resp.clicked()) {
            return false;
        }
        let pressure = ui.input(|i| i.multi_touch().map_or(1.0, |t| t.force.clamp(0.05, 1.0)));
        let brush = sc.settings.brush;
        let spacing = sc.settings.radius * 0.25;
        if brush == CorrectiveBrush::Grab {
            if drag.grab.is_none()
                && let (Some(h), Some(c)) = (hit, bind)
            {
                let v = (0..3).max_by(|&a, &b| h.bary[a].total_cmp(&h.bary[b])).map_or(h.tri[0], |k| h.tri[k]) as usize;
                drag.grab = Some((v, c, h.world));
            }
            if let (Some((v, c, last)), Some(cur)) = (drag.grab, cursor) {
                let (o, d) = self.camera.ray(cur, size);
                let n = (self.camera.target - self.camera.eye()).normalize_or_zero();
                let den = n.dot(d);
                if den.abs() > 1e-9 {
                    let w = o + d * (n.dot(last - o) / den);
                    let local = model.inverse().transform_vector3(w - last);
                    let posed = [local.x, local.y, local.z].map(f64::from);
                    let scene_pose = pose.preview(&self.doc.scene).pose;
                    if let Some(b) = bw_rig_engine::corrective::posed_to_bind(&self.doc.scene, mi, &scene_pose, v, posed)
                        && let Some(s) = &mut self.sculpt
                    {
                        s.grab(c, b);
                    }
                    if let Some(g) = &mut self.sculpt_drag.as_mut().expect("set above").grab {
                        g.2 = w;
                    }
                }
            }
        } else if let Some(p) = bind
            && (drag.last_dab.is_none_or(|q| bw_math::length(bw_math::sub(p, q)) >= spacing) || resp.clicked())
        {
            drag.last_dab = Some(p);
            if let Some(s) = &mut self.sculpt {
                s.dab(p, pressure);
            }
        }
        if resp.drag_stopped_by(egui::PointerButton::Primary) || resp.clicked() {
            self.sculpt_drag = None;
            if let Some(s) = &mut self.sculpt {
                match s.end_stroke(&mut self.doc) {
                    Ok(n) if n > 0 => self.status = format!("Sculpted {n} vertex(es) of '{}'", s.shape),
                    Ok(_) => {}
                    Err(m) => self.status = format!("Sculpt failed: {m}"),
                }
            }
        }
        true
    }
}

fn brush_help(b: CorrectiveBrush) -> &'static str {
    match b {
        CorrectiveBrush::Grab => "Drag the surface under the brush",
        CorrectiveBrush::Smooth => "Even out the correction",
        CorrectiveBrush::Inflate => "Push the surface out along its normal (negative pulls in)",
        CorrectiveBrush::Relax => "Even out the vertex spacing without changing the shape",
    }
}
