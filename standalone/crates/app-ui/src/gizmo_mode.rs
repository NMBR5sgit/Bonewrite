//! The viewport transform gizmo inside Studio (ADR-0074): state, toolbar,
//! pointer drags, keyboard nudges and the overlay lines. The maths is in
//! [`crate::gizmo_math`]; edits go through the same document commands as the
//! Inspector fields (`Document::set_rest`) and the Rig panel (`move_tail`),
//! so a gizmo edit and a typed edit are the same edit.

use super::Studio;
use crate::document::BoneRef;
use crate::gizmo_math::{self as gm, Drag, Frame, Handle, Mode, Op, Pivot, Space, Steps, View};
use crate::settings::Theme;
use bw_core::rig_tools;
use bw_math::Trs;
use bw_render::LineVertex;
use eframe::egui;
use glam::{DMat3, DMat4, DVec2, DVec3, Mat4, Vec2, Vec3};

/// Gizmo state of the Studio.
pub(crate) struct GizmoUi {
    /// `None`: the gizmo is off and the viewport only selects.
    pub mode: Option<Mode>,
    pub space: Space,
    pub pivot: Pivot,
    /// Handle under the pointer.
    pub hover: Option<Handle>,
    pub(super) drag: Option<Active>,
    /// A drag was cancelled: ignore the pointer until the button is up.
    cancelled: bool,
    /// Size of the viewport image in points, set while it is laid out.
    pub view_pts: Option<Vec2>,
}

impl Default for GizmoUi {
    fn default() -> Self {
        Self { mode: Some(Mode::Translate), space: Space::World, pivot: Pivot::Head, hover: None, drag: None, cancelled: false, view_pts: None }
    }
}

struct Target {
    bone: BoneRef,
    start: Trs,
    parent: DMat4,
}

struct TailInfo {
    skeleton: usize,
    tail_sk: DVec3,
    inv_linear: DMat3,
}

pub(super) struct Active {
    drag: Drag,
    targets: Vec<Target>,
    tail: Option<TailInfo>,
    /// World length of the gizmo, fixed for the drag.
    len: f64,
    pose: bool,
    last: Option<Op>,
    /// Where the button went down, and whether the pointer has moved far
    /// enough since for this to be a drag and not a click.
    press: Vec2,
    engaged: bool,
}

/// Everything the gizmo needs about the current selection and camera.
struct Ctx {
    frame: Frame,
    len: f64,
    view: View,
    targets: Vec<Target>,
    tail: Option<(DVec3, TailInfo)>,
    size: Vec2,
}

/// A press that moves less than this is a click, not a drag.
const DRAG_THRESHOLD_PTS: f32 = 3.0;

fn d3(v: Vec3) -> DVec3 {
    DVec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

fn d4(m: &Mat4) -> DMat4 {
    DMat4::from_cols_array(&m.to_cols_array().map(f64::from))
}

fn to_f32(v: DVec3) -> [f32; 3] {
    [v.x as f32, v.y as f32, v.z as f32]
}

impl Studio {
    pub(crate) fn gizmo_steps(&self) -> Steps {
        Steps {
            distance: f64::from(self.settings.gizmo_snap_distance),
            degrees: f64::from(self.settings.gizmo_snap_degrees),
            scale: f64::from(self.settings.gizmo_snap_scale),
        }
    }

    /// The gizmo is usable: a bone is selected and nothing else owns the
    /// viewport clicks (weight paint, landmark placing, a playing preview).
    fn gizmo_available(&self) -> bool {
        self.doc.selected_bone().is_some()
            && self.paint.is_none()
            && self.workflow.placing.is_none()
            && self.draw.tool.is_none()
            && self.draw.drag.is_none()
            && self.fit.as_ref().is_none_or(|d| d.placing.is_none())
            && self.pose.as_ref().is_none_or(|p| p.motion.is_none() && p.clip.is_none())
    }

    fn gizmo_ctx(&self, size: Vec2) -> Option<Ctx> {
        if !self.gizmo_available() || size.x < 1.0 || size.y < 1.0 {
            return None;
        }
        let active = self.doc.selected_bone()?;
        let seg_of = |b: BoneRef| self.view.bones.iter().find(|s| s.bone == b);
        let aseg = seg_of(active)?;
        let selected = self.doc.selected_bones();
        // A selected bone under a selected ancestor already follows it.
        let has_selected_ancestor = |b: BoneRef| {
            let mut p = self.doc.bone(b).map(|x| x.parent_index);
            let mut guard = 0;
            while let Some(i) = p.and_then(|i| usize::try_from(i).ok()) {
                if selected.contains(&BoneRef { skeleton: b.skeleton, bone: i }) {
                    return true;
                }
                p = self.doc.bone(BoneRef { skeleton: b.skeleton, bone: i }).map(|x| x.parent_index);
                guard += 1;
                if guard > 10_000 {
                    break;
                }
            }
            false
        };
        let targets: Vec<Target> = selected
            .iter()
            .filter(|b| !has_selected_ancestor(**b))
            .filter_map(|&b| {
                let seg = seg_of(b)?;
                let start = match &self.pose {
                    Some(p) => p.local(b)?,
                    None => self.doc.bone(b)?.rest_local,
                };
                Some(Target { bone: b, start, parent: d4(&seg.parent_world) })
            })
            .collect();
        if targets.is_empty() {
            return None;
        }
        let origin = match self.gizmo.pivot {
            Pivot::Head => d3(aseg.head),
            Pivot::Centre => {
                let heads: Vec<DVec3> = targets.iter().filter_map(|t| seg_of(t.bone)).map(|s| d3(s.head)).collect();
                heads.iter().sum::<DVec3>() / heads.len() as f64
            }
        };
        let frame = Frame::for_space(self.gizmo.space, origin, &d4(&aseg.world), &d4(&aseg.parent_world));
        let cam = &self.camera;
        let v = cam.view();
        let view = View { right: d3(v.row(0).truncate()), up: d3(v.row(1).truncate()), dir: -d3(v.row(2).truncate()) };
        let depth = (origin - d3(cam.eye())).dot(view.dir);
        let len = gm::gizmo_length(depth, f64::from(cam.fov_y), f64::from(size.y));
        // The tail handle: rest mode, one bone selected, move mode.
        let tail = (self.pose.is_none() && selected.len() == 1 && targets.len() == 1)
            .then(|| {
                let sk = self.doc.scene.skeletons.get(active.skeleton)?;
                let (_, tail_sk) = super::bone_ends(&self.doc.scene, active)?;
                let rest = d4(&Mat4::from_cols_array(&sk.world_rest_matrices().get(active.bone)?.map(|x| x as f32)));
                let node = d4(&aseg.world) * rest.inverse();
                let lin = DMat3::from_cols(node.x_axis.truncate(), node.y_axis.truncate(), node.z_axis.truncate());
                (lin.determinant().abs() > 1e-12)
                    .then(|| (d3(aseg.tail), TailInfo { skeleton: active.skeleton, tail_sk: DVec3::from_array(tail_sk), inv_linear: lin.inverse() }))
            })
            .flatten();
        Some(Ctx { frame, len, view, targets, tail, size })
    }

    fn gizmo_project(&self, size: Vec2) -> impl Fn(DVec3) -> Option<DVec2> + '_ {
        move |p: DVec3| self.camera.project(p.as_vec3(), size).map(|(q, _)| DVec2::new(f64::from(q.x), f64::from(q.y)))
    }

    fn gizmo_ray(&self, cursor: Vec2, size: Vec2) -> gm::Ray {
        let (o, d) = self.camera.ray(cursor, size);
        gm::Ray::new(d3(o), d3(d))
    }

    fn gizmo_pick(&self, ctx: &Ctx, mode: Mode, cursor: Vec2) -> Option<Handle> {
        let project = self.gizmo_project(ctx.size);
        let c = DVec2::new(f64::from(cursor.x), f64::from(cursor.y));
        if mode == Mode::Translate
            && let Some((tail, _)) = &ctx.tail
            && project(ctx.frame.origin).is_none_or(|o| o.distance(c) > gm::CENTRE_RADIUS * 1.5)
            && gm::near_point(&project, *tail, c)
        {
            return Some(Handle::Tail);
        }
        gm::pick(mode, &ctx.frame, ctx.len, &ctx.view, &project, c)
    }

    // ------------------------------------------------------------ input

    /// Pointer handling for the viewport. True when the gizmo used the
    /// input (the caller then neither orbits nor selects).
    pub(crate) fn gizmo_input(&mut self, ui: &egui::Ui, resp: &egui::Response, size: Vec2) -> bool {
        let down = ui.input(|i| i.pointer.primary_down());
        if self.gizmo.cancelled {
            // Until the button is up the pointer belongs to the cancelled
            // drag; the release itself is not a click either.
            if !down {
                self.gizmo.cancelled = false;
            }
            return true;
        }
        let pos = ui.input(|i| i.pointer.latest_pos()).map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y));
        if self.gizmo.drag.is_some() {
            let (esc, right) = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.pointer.button_pressed(egui::PointerButton::Secondary)));
            if esc || right {
                self.gizmo_cancel();
                return true;
            }
            if !self.gizmo.drag.as_ref().is_some_and(|a| a.pose) && !self.doc.history.transaction_open() {
                // Something closed the transaction (undo): the drag is over.
                self.gizmo.drag = None;
                return true;
            }
            if let Some(p) = pos {
                let snap = ui.input(|i| i.modifiers.command);
                self.gizmo_drag_to(p, size, snap);
            }
            if !down {
                self.gizmo_finish();
            }
            return true;
        }
        self.gizmo.hover = None;
        let Some(mode) = self.gizmo.mode else { return false };
        let Some(ctx) = self.gizmo_ctx(size) else { return false };
        let Some(cursor) = pos else { return false };
        if !resp.hovered() && !resp.dragged() {
            return false;
        }
        let pressed = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
        let at = if pressed { ui.input(|i| i.pointer.press_origin()).map(|p| p - resp.rect.min).map_or(cursor, |p| Vec2::new(p.x, p.y)) } else { cursor };
        let handle = self.gizmo_pick(&ctx, mode, at);
        self.gizmo.hover = handle;
        if pressed && let Some(h) = handle {
            return self.gizmo_begin(ctx, mode, h, at);
        }
        false
    }

    fn gizmo_begin(&mut self, ctx: Ctx, mode: Mode, handle: Handle, at: Vec2) -> bool {
        let ray = self.gizmo_ray(at, ctx.size);
        let mut frame = ctx.frame;
        if handle == Handle::Tail
            && let Some((tail, _)) = &ctx.tail
        {
            // The tail moves in the view plane through the tail itself.
            frame.origin = *tail;
        }
        let Some(drag) = Drag::begin(mode, handle, frame, ctx.view.dir, &ray) else { return false };
        let pose = self.pose.is_some();
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        if !pose {
            self.doc.begin_edit(match mode {
                Mode::Translate => "gizmo move",
                Mode::Rotate => "gizmo rotate",
                Mode::Scale => "gizmo scale",
            });
        }
        let tail = if handle == Handle::Tail { ctx.tail.map(|(_, t)| t) } else { None };
        self.gizmo.drag = Some(Active { drag, targets: ctx.targets, tail, len: ctx.len, pose, last: None, press: at, engaged: false });
        true
    }

    fn gizmo_drag_to(&mut self, cursor: Vec2, size: Vec2, snap: bool) {
        let ray = self.gizmo_ray(cursor, size);
        let steps = snap.then(|| self.gizmo_steps());
        let Some(a) = &mut self.gizmo.drag else { return };
        if !a.engaged {
            if cursor.distance(a.press) < DRAG_THRESHOLD_PTS {
                return;
            }
            a.engaged = true;
        }
        let Some(op) = a.drag.update(&ray, steps.as_ref()) else { return };
        if a.last == Some(op) {
            return;
        }
        a.last = Some(op);
        self.status = a.drag.readout(&op, self.gizmo.space);
        self.gizmo_apply(&op);
    }

    /// Apply `op` to the drag's targets from their starting transforms.
    fn gizmo_apply(&mut self, op: &Op) {
        let Some(a) = self.gizmo.drag.take() else { return };
        let mut note = None;
        if let (Some(t), Op::Translate(d)) = (&a.tail, op) {
            let new = t.tail_sk + t.inv_linear * *d;
            if let Some(sk) = self.doc.scene.skeletons.get(t.skeleton) {
                let bone = &sk.bones[a.targets[0].bone.bone];
                let key = self.doc.bone_key(a.targets[0].bone);
                let out = rig_tools::move_tail(&self.doc.scene, sk.id, bone.id, new.to_array());
                let r = self.doc.apply_tool(out, &key.into_iter().collect::<Vec<_>>());
                self.edit(r);
            }
        } else {
            for t in &a.targets {
                match gm::apply_to_local(op, &a.drag.frame, &t.start, &t.parent) {
                    Some((trs, err)) => {
                        if err > 1e-3 {
                            note = Some(format!("Approximate: a skewed parent turned this {} into a shear ({err:.3})", a.drag.mode.label().to_lowercase()));
                        }
                        match &mut self.pose {
                            Some(p) => {
                                p.set_local(t.bone, trs);
                            }
                            None => {
                                let r = self.doc.set_rest(t.bone, trs);
                                self.edit(r);
                            }
                        }
                    }
                    None => note = Some("This transform is not representable".into()),
                }
            }
        }
        if let Some(n) = note {
            self.status = format!("{} | {n}", self.status);
        }
        self.gizmo.drag = Some(a);
    }

    fn gizmo_finish(&mut self) {
        let Some(a) = self.gizmo.drag.take() else { return };
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let n = a.targets.len();
        if a.last.is_some() {
            self.status = format!("{} ({n} bone(s); Ctrl+Z to undo)", self.status);
        }
    }

    /// Esc or right-click: put everything back exactly as it was.
    pub(crate) fn gizmo_cancel(&mut self) {
        let Some(a) = self.gizmo.drag.take() else { return };
        if a.pose {
            if let Some(p) = &mut self.pose {
                for t in &a.targets {
                    p.set_local(t.bone, t.start);
                }
            }
        } else if self.doc.history.transaction_open() {
            let active = self.doc.active_key();
            let _ = self.doc.history.rollback(&mut self.doc.scene);
            self.doc.fix_selection(active);
        }
        self.buffers.tx_widget = None;
        self.gizmo.cancelled = true;
        self.status = "Transform cancelled".into();
    }

    /// A gizmo drag is in progress.
    pub fn gizmo_dragging(&self) -> bool {
        self.gizmo.drag.is_some()
    }

    // ------------------------------------------------------------ keyboard

    pub(crate) fn gizmo_set_mode(&mut self, mode: Option<Mode>) {
        self.gizmo_cancel();
        self.gizmo.mode = mode;
        self.gizmo.hover = None;
        self.status = match mode {
            Some(m) => format!("Gizmo: {} ({} space). Alt+arrows nudge by one step", m.label(), self.gizmo.space.label()),
            None => "Gizmo off: clicks only select".into(),
        };
    }

    /// Keyboard nudge of the selected bones along gizmo axis `axis` (0..3),
    /// `sign` Â±1, as one undo step. `fine`: a tenth of the step.
    pub fn gizmo_nudge(&mut self, axis: usize, sign: f64, fine: bool) {
        let Some(size) = self.gizmo.view_pts.or(Some(Vec2::new(800.0, 600.0))) else { return };
        let Some(ctx) = self.gizmo_ctx(size) else {
            self.status = "Select a bone to nudge it".into();
            return;
        };
        let mode = self.gizmo.mode.unwrap_or(Mode::Translate);
        let op = gm::nudge(mode, &ctx.frame, axis, sign, &self.gizmo_steps(), fine);
        let about = format!("{} axis", gm::AXIS_NAMES[axis % 3]);
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let targets = ctx.targets;
        let frame = ctx.frame;
        let pose = self.pose.is_some();
        let mut failed = None;
        let r = self.doc.group("gizmo nudge", |d| {
            for t in &targets {
                if let Some((trs, _)) = gm::apply_to_local(&op, &frame, &t.start, &t.parent) {
                    if !pose {
                        d.set_rest(t.bone, trs)?;
                    }
                } else {
                    failed = Some(t.bone);
                }
            }
            Ok(())
        });
        if pose && let Some(p) = &mut self.pose {
            for t in &targets {
                if let Some((trs, _)) = gm::apply_to_local(&op, &frame, &t.start, &t.parent) {
                    p.set_local(t.bone, trs);
                }
            }
        }
        self.edit(r);
        if failed.is_none() {
            self.status = format!("Nudge: {}", gm::readout(&op, &frame, self.gizmo.space, &about));
        }
    }

    // ------------------------------------------------------------ toolbar

    /// The row above the viewport: gizmo mode, space and pivot.
    pub(crate) fn gizmo_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let before = self.gizmo.mode;
            let mut mode = before;
            ui.selectable_value(&mut mode, None, "Select (Q)").on_hover_text("Gizmo off: clicks only select");
            ui.selectable_value(&mut mode, Some(Mode::Translate), "Move (W)")
                .on_hover_text("Move the selected bones: drag an arrow, a plane square or the centre");
            ui.selectable_value(&mut mode, Some(Mode::Rotate), "Rotate (E)").on_hover_text("Rotate the selected bones: drag a ring");
            ui.selectable_value(&mut mode, Some(Mode::Scale), "Scale (R)").on_hover_text("Scale the selected bones: drag an axis or the centre cube");
            if mode != before {
                self.gizmo_set_mode(mode);
                if mode.is_some() {
                    self.draw_set_tool(None);
                }
            }
            egui::ComboBox::from_id_salt("gizmo_space").width(70.0).selected_text(self.gizmo.space.label()).show_ui(ui, |ui| {
                for s in Space::ALL {
                    ui.selectable_value(&mut self.gizmo.space, s, s.label());
                }
            });
            egui::ComboBox::from_id_salt("gizmo_pivot").width(120.0).selected_text(self.gizmo.pivot.label()).show_ui(ui, |ui| {
                for p in Pivot::ALL {
                    ui.selectable_value(&mut self.gizmo.pivot, p, p.label());
                }
            });
            self.draw_toolbar(ui);
        });
    }

    // ------------------------------------------------------------ drawing

    /// Overlay lines of the gizmo (empty when it is off or nothing is
    /// selected). `px` is the render size, used when the layout size in
    /// points is unknown (tests that render directly).
    pub(crate) fn gizmo_lines(&self, px: [u32; 2]) -> Vec<LineVertex> {
        let Some(mode) = self.gizmo.mode else { return Vec::new() };
        let size = self.gizmo.view_pts.unwrap_or(Vec2::new(px[0] as f32, px[1] as f32));
        let Some(ctx) = self.gizmo_ctx(size) else { return Vec::new() };
        let style = gm::Style { palette: self.settings.palette, bold: self.settings.theme == Theme::HighContrast };
        let (mut frame, mut len, mut active) = (ctx.frame, ctx.len, None);
        if let Some(a) = &self.gizmo.drag {
            frame = a.drag.frame;
            len = a.len;
            active = Some(a.drag.handle);
            if let Some(Op::Translate(d)) = a.last {
                frame.origin += d;
            }
        }
        let mut segs = gm::lines(mode, &frame, len, &ctx.view, style, self.gizmo.hover, active);
        if mode == Mode::Translate
            && let Some((tail, _)) = &ctx.tail
            && active.is_none_or(|h| h == Handle::Tail)
        {
            segs.extend(gm::tail_marker(*tail, len, &ctx.view, style, self.gizmo.hover == Some(Handle::Tail) || active == Some(Handle::Tail)));
        }
        segs.into_iter().flat_map(|s| [LineVertex { position: to_f32(s.a), color: s.color }, LineVertex { position: to_f32(s.b), color: s.color }]).collect()
    }
}

/// Hooks for the tests: where the gizmo is on the screen.
#[cfg(test)]
impl Studio {
    /// (frame, world length, viewport size in points) of the gizmo now.
    pub(crate) fn gizmo_probe(&self) -> Option<(Frame, f64, Vec2)> {
        let size = self.gizmo.view_pts?;
        let c = self.gizmo_ctx(size)?;
        Some((c.frame, c.len, size))
    }

    /// Viewport-local pixel of a world point.
    pub(crate) fn gizmo_screen(&self, p: DVec3) -> Option<Vec2> {
        let size = self.gizmo.view_pts?;
        self.camera.project(p.as_vec3(), size).map(|(q, _)| q)
    }

    pub(crate) fn gizmo_hover(&self) -> Option<Handle> {
        self.gizmo.hover
    }
}
