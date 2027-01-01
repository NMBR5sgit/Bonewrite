//! Skeleton Edit tools for beginners (ADR-0083): draw bones with two
//! clicks, draw a spine as one stroke, and Alt+drag any joint so every bone
//! end attached to it follows.
//!
//! Plain left-drag still orbits, right/middle/Shift+left-drag still pans and
//! the wheel still zooms, in every tool: a click places, a drag looks
//! around. Clicked points are centred inside the model with the same volume
//! snap the landmarks use. All edits go through `bw_core::rig_tools`
//! (`draw_bone`, `chain_through_points`, `move_ends`), one undo step each.

use super::Studio;
use crate::document::BoneRef;
use bw_core::rig_tools::{self, BoneEnd, End};
use bw_ir::{IrSkeleton, SkeletonId};
use bw_math::{Mat4, Vec3 as V3, mat4_inverse, mat4_transform_point};
use bw_render::LineVertex;
use eframe::egui;
use glam::{Vec2, Vec3};

/// Pointer distance (points) within which a joint is under the cursor.
pub const JOINT_PICK_PX: f32 = 9.0;
/// A press that moves less than this is a click, not a drag.
const DRAG_PX: f32 = 3.0;
/// Stroke samples are at least this far apart on screen.
const STROKE_STEP_PX: f32 = 4.0;

/// The Skeleton Edit tool in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawTool {
    /// Click to place a joint, click again to finish the bone.
    Bones,
    /// Drag along the model; the stroke becomes a chain of bones.
    Spine,
}

impl DrawTool {
    pub fn help(self) -> &'static [&'static str] {
        match self {
            DrawTool::Bones => &[
                "Draw bones: click the model to place a joint, click again to finish the bone.",
                "Click a joint to start from it or to connect to it. Drawing continues from each new bone's end.",
                "Esc or right-click: stop the current bone. Esc again: leave the tool.",
                "Alt+drag a joint: move it with every bone attached. Drag: orbit. Right-drag: pan. Wheel: zoom.",
            ],
            DrawTool::Spine => &[
                "Draw spine: press on the model and drag along it; on release the stroke becomes a chain of bones.",
                "Start the stroke on a joint to connect the chain to it. Set the number of bones in the toolbar.",
                "Esc: cancel the stroke, or leave the tool. Alt+drag a joint: move it with every bone attached.",
                "Drag off the model: orbit. Right-drag: pan. Wheel: zoom.",
            ],
        }
    }
}

/// A bone end in the viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointPick {
    pub bone: BoneRef,
    pub end: End,
    /// World position.
    pub world: Vec3,
}

/// The first joint of a bone being drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pending {
    pub world: Vec3,
    /// Started on this joint (connects to it).
    pub from: Option<JointPick>,
}

pub(crate) struct JointDrag {
    skeleton: SkeletonId,
    ends: Vec<BoneEnd>,
    /// Bones with an end in the joint, highlighted while dragging.
    pub bones: Vec<BoneRef>,
    origin: Vec3,
    normal: Vec3,
    to_skel: Mat4,
    press: Vec2,
    engaged: bool,
    pub at: Vec3,
}

/// Skeleton Edit state of the Studio.
pub(crate) struct DrawUi {
    pub tool: Option<DrawTool>,
    pub pending: Option<Pending>,
    /// Snapped point under the cursor (preview end).
    pub hover_point: Option<Vec3>,
    pub hover_joint: Option<JointPick>,
    /// Spine stroke in progress (world points) and the joint it began on.
    pub stroke: Option<(Vec<Vec3>, Option<JointPick>)>,
    last_sample: Option<Vec2>,
    /// Bones a drawn spine is split into.
    pub spine_bones: u32,
    pub(crate) drag: Option<JointDrag>,
    /// A joint drag was cancelled: ignore the pointer until the button is up.
    cancelled: bool,
    last_cursor: Option<Vec2>,
}

impl Default for DrawUi {
    fn default() -> Self {
        Self { tool: None, pending: None, hover_point: None, hover_joint: None, stroke: None, last_sample: None, spine_bones: 5, drag: None, cancelled: false, last_cursor: None }
    }
}

fn d3(p: Vec3) -> V3 {
    [f64::from(p.x), f64::from(p.y), f64::from(p.z)]
}

/// Bone ids of `ends` as viewport bone refs of skeleton `index`.
fn refs(sk: &IrSkeleton, index: usize, ends: &[BoneEnd]) -> Vec<BoneRef> {
    let mut out: Vec<BoneRef> = ends.iter().filter_map(|e| sk.index_of(e.bone)).map(|bone| BoneRef { skeleton: index, bone }).collect();
    out.dedup();
    out
}

impl Studio {
    /// Skeleton space ← world for skeleton `id`.
    fn world_to_skeleton(&self, id: SkeletonId) -> Mat4 {
        let w = bw_core::ops::skeleton_world(&self.doc.scene, id);
        mat4_inverse(&w).unwrap_or(bw_math::IDENTITY)
    }

    fn end_id(&self, p: &JointPick) -> Option<(SkeletonId, BoneEnd)> {
        let k = self.doc.bone_key(p.bone)?;
        Some((k.skeleton, BoneEnd { bone: k.bone, end: p.end }))
    }

    /// The joint nearest `cursor` within [`JOINT_PICK_PX`]; on a tie the
    /// one nearer the camera, then a tail over a head (same place).
    pub fn joint_at(&self, cursor: Vec2, size: Vec2) -> Option<JointPick> {
        let mut best: Option<(f32, f32, JointPick)> = None;
        for s in &self.view.bones {
            for (end, p) in [(End::Tail, s.tail), (End::Head, s.head)] {
                let Some((q, depth)) = self.camera.project(p, size) else { continue };
                let d = q.distance(cursor);
                if d > JOINT_PICK_PX {
                    continue;
                }
                if best.is_none_or(|(bd, bz, _)| d < bd - 0.5 || (d <= bd + 0.5 && depth < bz - 1e-4)) {
                    best = Some((d, depth, JointPick { bone: s.bone, end, world: p }));
                }
            }
        }
        best.map(|(_, _, j)| j)
    }

    /// Where a click at `cursor` puts a joint: the joint under it, else the
    /// point centred in the model, else (while a bone is pending) the point
    /// in the view plane through the pending joint.
    fn place_point(&self, cursor: Vec2, size: Vec2) -> Option<(Vec3, Option<JointPick>)> {
        if let Some(j) = self.joint_at(cursor, size) {
            return Some((j.world, Some(j)));
        }
        if let Some(p) = self.view.volume_snap(&self.doc.scene, &self.camera, cursor, size) {
            return Some((p, None));
        }
        let through = self.draw.pending.map(|p| p.world).or_else(|| self.draw.stroke.as_ref().and_then(|s| s.0.last().copied()))?;
        self.view_plane_point(cursor, size, through).map(|p| (p, None))
    }

    fn view_plane_point(&self, cursor: Vec2, size: Vec2, through: Vec3) -> Option<Vec3> {
        let (o, d) = self.camera.ray(cursor, size);
        let n = (self.camera.target - self.camera.eye()).normalize_or_zero();
        let den = d.dot(n);
        if den.abs() < 1e-8 {
            return None;
        }
        let t = (through - o).dot(n) / den;
        (t > 0.0).then(|| o + d * t)
    }

    pub(crate) fn draw_set_tool(&mut self, tool: Option<DrawTool>) {
        self.draw.pending = None;
        self.draw.stroke = None;
        self.draw.tool = tool;
        if tool.is_some() {
            self.gizmo_cancel();
            self.workflow.placing = None;
        }
        self.status = match tool {
            Some(t) => t.help()[0].to_string(),
            None => "Skeleton Edit off".into(),
        };
    }

    /// The skeleton a new bone goes into: the one it starts from, else the
    /// selected bone's, else the first. `None`: there is none yet.
    fn draw_target_skeleton(&self, from: Option<&JointPick>) -> Option<usize> {
        from.map(|j| j.bone.skeleton).or_else(|| self.doc.selected_bone().map(|b| b.skeleton)).or_else(|| (!self.doc.scene.skeletons.is_empty()).then_some(0))
    }

    /// The parent of a bone that starts on `from`: the joint's bone when it
    /// ends there (or is a root starting there), else that bone's parent.
    fn draw_parent(&self, from: &JointPick) -> Option<u32> {
        let key = self.doc.bone_key(from.bone)?;
        let b = self.doc.bone(from.bone)?;
        match (from.end, usize::try_from(b.parent_index).ok()) {
            (End::Tail, _) | (End::Head, None) => Some(key.bone),
            (End::Head, Some(p)) => self.doc.scene.skeletons.get(from.bone.skeleton)?.bones.get(p).map(|p| p.id),
        }
    }

    /// Finish the pending bone at `end` (world); `on` is the joint clicked.
    /// Returns true when drawing continues from the new bone's tail.
    fn draw_finish_bone(&mut self, pending: Pending, end: Vec3, on: Option<JointPick>) -> bool {
        if (end - pending.world).length() < 1e-6 {
            self.status = "The bone needs two different points: click somewhere else".into();
            self.draw.pending = Some(pending);
            return false;
        }
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let target = self.draw_target_skeleton(pending.from.as_ref());
        let parent = target.and_then(|index| pending.from.as_ref().filter(|j| j.bone.skeleton == index).and_then(|j| self.draw_parent(j)));
        // Ending on a joint: adopt its root bone, if it has one there.
        let adopt = target.and_then(|index| {
            let j = on.filter(|j| j.bone.skeleton == index)?;
            let (sk, at) = self.end_id(&j)?;
            let ends = rig_tools::joint_members(&self.doc.scene, sk, at).ok()?;
            let skel = &self.doc.scene.skeletons[index];
            ends.into_iter().filter(|e| e.end == End::Head).find(|e| skel.index_of(e.bone).is_some_and(|i| skel.bones[i].parent_index < 0)).map(|e| e.bone)
        });
        let mut name = String::new();
        // One undo step, also when it creates the skeleton.
        let r = self.doc.group("draw bone", |d| {
            let index = match target {
                Some(i) => i,
                None => {
                    let id = d.scene.skeletons.iter().map(|s| s.id + 1).max().unwrap_or(0);
                    d.run(bw_core::Cmd::AddSkeleton { skeleton: IrSkeleton { id, name: "Armature".into(), bones: Vec::new(), root_count: 0 } })?;
                    d.scene.skeletons.len() - 1
                }
            };
            let sk_id = d.scene.skeletons[index].id;
            let to_skel = mat4_inverse(&bw_core::ops::skeleton_world(&d.scene, sk_id)).unwrap_or(bw_math::IDENTITY);
            let (h, t) = (mat4_transform_point(&to_skel, d3(pending.world)), mat4_transform_point(&to_skel, d3(end)));
            name = crate::studio::unique_bone_name(&d.scene, index, "bone");
            let out = rig_tools::draw_bone(&d.scene, sk_id, parent, &name, h, t, adopt);
            d.apply_tool(out, &[])
        });
        match r {
            Ok(()) => {
                let notes = std::mem::take(&mut self.doc.notes);
                let created = self.doc.selected_bone();
                self.status = match (&on, notes.first()) {
                    (_, Some(n)) => format!("Added '{name}': {n}"),
                    (Some(_), None) => format!("Added '{name}', connected. Click a joint or the model to draw the next bone"),
                    (None, None) => format!("Added '{name}'. Click to add the next bone, Esc to stop"),
                };
                self.doc.notes = notes;
                if on.is_some() {
                    self.draw.pending = None;
                    false
                } else {
                    self.draw.pending = created.map(|b| Pending { world: end, from: Some(JointPick { bone: b, end: End::Tail, world: end }) });
                    true
                }
            }
            Err(e) => {
                self.status = format!("Could not draw the bone: {e}");
                false
            }
        }
    }

    /// Turn the finished stroke into a chain.
    fn draw_finish_stroke(&mut self, points: Vec<Vec3>, from: Option<JointPick>) {
        let n = self.draw.spine_bones.clamp(1, 256) as usize;
        let mut path: Vec<V3> = points.iter().map(|p| d3(*p)).collect();
        if let Some(j) = &from {
            path[0] = d3(j.world);
        }
        let target = self.draw_target_skeleton(from.as_ref());
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let label = "draw spine";
        let mut made = 0;
        let r = self.doc.group(label, |d| {
            let index = match target {
                Some(i) => i,
                None => {
                    let id = d.scene.skeletons.iter().map(|s| s.id + 1).max().unwrap_or(0);
                    d.run(bw_core::Cmd::AddSkeleton { skeleton: IrSkeleton { id, name: "Armature".into(), bones: Vec::new(), root_count: 0 } })?;
                    d.scene.skeletons.len() - 1
                }
            };
            let sk_id = d.scene.skeletons[index].id;
            let to_skel = mat4_inverse(&bw_core::ops::skeleton_world(&d.scene, sk_id)).unwrap_or(bw_math::IDENTITY);
            let local: Vec<V3> = path.iter().map(|p| mat4_transform_point(&to_skel, *p)).collect();
            let pts = rig_tools::resample_path(&local, n).map_err(|e| e.message)?;
            let parent = from.as_ref().filter(|j| j.bone.skeleton == index).and_then(|j| {
                let key = d.bone_key(j.bone)?;
                let b = d.bone(j.bone)?;
                match (j.end, usize::try_from(b.parent_index).ok()) {
                    (End::Tail, _) | (End::Head, None) => Some(key.bone),
                    (End::Head, Some(p)) => d.scene.skeletons[index].bones.get(p).map(|p| p.id),
                }
            });
            let mut base = "spine".to_string();
            while d.scene.skeletons[index].bones.iter().any(|b| b.name == format!("{base}_01")) {
                base = rig_tools::next_in_sequence(&base);
            }
            let out = rig_tools::chain_through_points(&d.scene, sk_id, parent, &base, &pts);
            made = out.as_ref().map(|o| o.created.len()).unwrap_or(0);
            d.apply_tool(out, &[])
        });
        self.status = match r {
            Ok(()) => format!("Drew a spine of {made} connected bones. Alt+drag a joint to correct it"),
            Err(e) => format!("Could not draw the spine: {e}"),
        };
    }

    // ------------------------------------------------------------ input

    /// Viewport pointer input of the Skeleton Edit tools and of Alt+drag
    /// on a joint. True when this frame's pointer input was used (the
    /// caller then neither orbits nor selects).
    pub(crate) fn draw_input(&mut self, ui: &egui::Ui, resp: &egui::Response, size: Vec2) -> bool {
        let down = ui.input(|i| i.pointer.primary_down());
        if self.draw.cancelled {
            if !down {
                self.draw.cancelled = false;
            }
            return true;
        }
        let cursor = ui.input(|i| i.pointer.latest_pos()).map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y));
        if self.draw.drag.is_some() {
            return self.joint_drag_update(ui, cursor, size, down);
        }
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let (alt, pressed) = ui.input(|i| (i.modifiers.alt, i.pointer.button_pressed(egui::PointerButton::Primary)));
        let hovered = resp.hovered() || resp.dragged();
        let rest_mode = self.pose.is_none() && self.paint.is_none() && self.sculpt.is_none();
        // Hover: joints while a tool is on or Alt is held.
        if let Some(c) = cursor
            && hovered
            && self.draw.last_cursor != Some(c)
        {
            self.draw.last_cursor = Some(c);
            self.draw.hover_joint = (rest_mode && (self.draw.tool.is_some() || alt)).then(|| self.joint_at(c, size)).flatten();
            self.draw.hover_point = if self.draw.pending.is_some() { self.place_point(c, size).map(|(p, _)| p) } else { None };
        }
        // Alt+press on a joint: move it.
        if rest_mode && alt && pressed && hovered {
            let at = ui.input(|i| i.pointer.press_origin()).map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y)).or(cursor);
            if let Some(c) = at
                && let Some(j) = self.joint_at(c, size)
            {
                return self.joint_drag_begin(j, c);
            }
        }
        let Some(tool) = self.draw.tool else { return false };
        if esc {
            if self.draw.pending.take().is_some() || self.draw.stroke.take().is_some() {
                self.status = "Stopped: click the model or a joint to start a new bone".into();
            } else {
                self.draw_set_tool(None);
            }
            return true;
        }
        if !rest_mode {
            return false;
        }
        if resp.clicked_by(egui::PointerButton::Secondary) && (self.draw.pending.is_some() || self.draw.stroke.is_some()) {
            self.draw.pending = None;
            self.draw.stroke = None;
            self.status = "Stopped: click the model or a joint to start a new bone".into();
            return true;
        }
        match tool {
            DrawTool::Bones => {
                if resp.clicked() && !alt {
                    let Some(c) = resp.interact_pointer_pos().map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y)) else { return true };
                    match (self.draw.pending, self.place_point(c, size)) {
                        (_, None) => self.status = "Click on the model (or on a joint) to place a joint".into(),
                        (None, Some((p, on))) => {
                            self.draw.pending = Some(Pending { world: p, from: on });
                            self.status = "Now click where the bone should end".into();
                        }
                        (Some(pend), Some((p, on))) => {
                            self.draw.pending = None;
                            self.draw_finish_bone(pend, p, on);
                        }
                    }
                    self.draw.hover_point = None;
                    self.draw.last_cursor = None;
                    return true;
                }
                false
            }
            DrawTool::Spine => {
                if let Some((_, _)) = &self.draw.stroke {
                    if let Some(c) = cursor
                        && self.draw.last_sample.is_none_or(|l| l.distance(c) >= STROKE_STEP_PX)
                        && let Some((p, _)) = self.view.volume_snap(&self.doc.scene, &self.camera, c, size).map(|p| (p, ())).or_else(|| {
                            let last = self.draw.stroke.as_ref().and_then(|s| s.0.last().copied())?;
                            self.view_plane_point(c, size, last).map(|p| (p, ()))
                        })
                    {
                        self.draw.last_sample = Some(c);
                        if let Some((pts, _)) = &mut self.draw.stroke {
                            pts.push(p);
                        }
                    }
                    if !down {
                        let (pts, from) = self.draw.stroke.take().unwrap_or_default();
                        self.draw.last_sample = None;
                        if pts.len() >= 2 {
                            self.draw_finish_stroke(pts, from);
                        } else {
                            self.status = "Drag along the model to draw the spine".into();
                        }
                    }
                    return true;
                }
                if pressed && !alt && hovered {
                    let at = ui.input(|i| i.pointer.press_origin()).map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y)).or(cursor);
                    let Some(c) = at else { return false };
                    let from = self.joint_at(c, size);
                    let start = from.map(|j| j.world).or_else(|| self.view.volume_snap(&self.doc.scene, &self.camera, c, size));
                    if let Some(p) = start {
                        self.draw.stroke = Some((vec![p], from));
                        self.draw.last_sample = Some(c);
                        self.status = "Drawing the spine: release to make the bones".into();
                        return true;
                    }
                }
                false
            }
        }
    }

    fn joint_drag_begin(&mut self, j: JointPick, press: Vec2) -> bool {
        let Some((sk, at)) = self.end_id(&j) else { return false };
        let ends = match rig_tools::joint_members(&self.doc.scene, sk, at) {
            Ok(e) => e,
            Err(e) => {
                self.status = format!("Cannot move this joint: {}", e.message);
                return true;
            }
        };
        let skel = &self.doc.scene.skeletons[j.bone.skeleton];
        let bones = refs(skel, j.bone.skeleton, &ends);
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        self.doc.begin_edit("move joint");
        let normal = (self.camera.target - self.camera.eye()).normalize_or(Vec3::NEG_Z);
        let to_skel = self.world_to_skeleton(sk);
        let n = ends.len();
        self.draw.drag = Some(JointDrag { skeleton: sk, ends, bones, origin: j.world, normal, to_skel, press, engaged: false, at: j.world });
        self.status = format!("Moving a joint of {n} bone end(s); Esc or right-click cancels");
        true
    }

    fn joint_drag_update(&mut self, ui: &egui::Ui, cursor: Option<Vec2>, size: Vec2, down: bool) -> bool {
        let (esc, right) = ui.input(|i| (i.key_pressed(egui::Key::Escape), i.pointer.button_pressed(egui::PointerButton::Secondary)));
        if esc || right {
            self.joint_drag_cancel();
            return true;
        }
        if !self.doc.history.transaction_open() {
            self.draw.drag = None; // something closed it (undo)
            return true;
        }
        if let Some(c) = cursor
            && let Some(a) = &mut self.draw.drag
        {
            if !a.engaged && c.distance(a.press) >= DRAG_PX {
                a.engaged = true;
            }
            if a.engaged {
                let (o, d) = self.camera.ray(c, size);
                let den = d.dot(a.normal);
                let t = if den.abs() > 1e-8 { (a.origin - o).dot(a.normal) / den } else { -1.0 };
                if t > 0.0 {
                    let p = o + d * t;
                    let to = mat4_transform_point(&a.to_skel, d3(p));
                    let (sk, ends) = (a.skeleton, a.ends.clone());
                    let out = rig_tools::move_ends(&self.doc.scene, sk, &ends, to);
                    match self.doc.apply_tool(out, &[]) {
                        Ok(()) => {
                            if let Some(a) = &mut self.draw.drag {
                                a.at = p;
                            }
                            self.status = format!("Joint at ({:.3}, {:.3}, {:.3})", p.x, p.y, p.z);
                        }
                        Err(e) => self.status = format!("Joint: {e}"),
                    }
                }
            }
        }
        if !down {
            let a = self.draw.drag.take();
            self.doc.end_edit();
            self.buffers.tx_widget = None;
            if let Some(a) = a
                && a.engaged
            {
                let bound = self.doc.scene.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == a.skeleton));
                self.status = format!(
                    "Moved the joint ({} bone end(s)); Ctrl+Z to undo{}",
                    a.ends.len(),
                    if bound { ". The mesh follows its old bind: bind again (Skin panel) when the skeleton fits" } else { "" }
                );
            }
        }
        true
    }

    pub(crate) fn joint_drag_cancel(&mut self) {
        if self.draw.drag.take().is_none() {
            return;
        }
        if self.doc.history.transaction_open() {
            let active = self.doc.active_key();
            let _ = self.doc.history.rollback(&mut self.doc.scene);
            self.doc.fix_selection(active);
        }
        self.buffers.tx_widget = None;
        self.draw.cancelled = true;
        self.status = "Joint move cancelled".into();
    }

    pub fn joint_dragging(&self) -> bool {
        self.draw.drag.is_some()
    }

    // ------------------------------------------------------------ toolbar

    pub(crate) fn draw_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        let before = self.draw.tool;
        let mut tool = before;
        let bones = ui.selectable_label(tool == Some(DrawTool::Bones), "Draw bones (B)").on_hover_text("Click the model to place joints; each second click finishes a bone");
        if bones.clicked() {
            tool = if tool == Some(DrawTool::Bones) { None } else { Some(DrawTool::Bones) };
        }
        let spine = ui.selectable_label(tool == Some(DrawTool::Spine), "Draw spine").on_hover_text("Drag along the model; the stroke becomes a chain of bones");
        if spine.clicked() {
            tool = if tool == Some(DrawTool::Spine) { None } else { Some(DrawTool::Spine) };
        }
        if tool == Some(DrawTool::Spine) {
            ui.add(egui::DragValue::new(&mut self.draw.spine_bones).range(1..=64).suffix(" bones")).on_hover_text("How many bones the drawn spine is split into");
        }
        if tool != before {
            self.draw_set_tool(tool);
        }
    }

    /// Instructions over the viewport while a tool is on.
    pub(crate) fn draw_instructions(&self, ui: &egui::Ui, rect: egui::Rect) {
        let Some(tool) = self.draw.tool else { return };
        let text = tool.help().join("\n");
        let font = egui::FontId::proportional(13.0);
        let galley = ui.painter().layout(text, font, ui.visuals().strong_text_color(), (rect.width() - 24.0).max(100.0));
        let at = rect.left_top() + egui::vec2(8.0, 8.0);
        let bg = egui::Rect::from_min_size(at, galley.size()).expand(6.0);
        ui.painter().rect_filled(bg, 4.0, ui.visuals().extreme_bg_color.gamma_multiply(0.85));
        ui.painter().galley(at, galley, ui.visuals().strong_text_color());
    }

    // ------------------------------------------------------------ drawing

    /// Overlay lines: joint markers, the bone being drawn, the stroke and
    /// the bones of a joint being moved.
    pub(crate) fn draw_lines(&self, extent: f32) -> Vec<LineVertex> {
        let mut v = Vec::new();
        let r = 0.008 * extent.max(1e-3);
        let mut seg = |a: Vec3, b: Vec3, color: [f32; 4]| {
            v.push(LineVertex { position: a.to_array(), color });
            v.push(LineVertex { position: b.to_array(), color });
        };
        let cross = |seg: &mut dyn FnMut(Vec3, Vec3, [f32; 4]), c: Vec3, r: f32, color: [f32; 4]| {
            for d in [Vec3::X, Vec3::Y, Vec3::Z] {
                seg(c - d * r, c + d * r, color);
            }
        };
        const JOINT: [f32; 4] = [0.55, 0.85, 1.0, 0.9];
        const HOT: [f32; 4] = [1.0, 0.85, 0.1, 1.0];
        const PREVIEW: [f32; 4] = [0.4, 1.0, 0.5, 1.0];
        if self.draw.tool.is_some() && self.pose.is_none() {
            for s in &self.view.bones {
                cross(&mut seg, s.head, r * 0.6, JOINT);
                cross(&mut seg, s.tail, r * 0.6, JOINT);
            }
        }
        if let Some(j) = &self.draw.hover_joint {
            cross(&mut seg, j.world, r * 1.6, HOT);
        }
        if let Some(p) = &self.draw.pending {
            cross(&mut seg, p.world, r * 1.3, PREVIEW);
            if let Some(h) = self.draw.hover_point {
                seg(p.world, h, PREVIEW);
                cross(&mut seg, h, r, PREVIEW);
            }
        }
        if let Some((pts, _)) = &self.draw.stroke {
            for w in pts.windows(2) {
                seg(w[0], w[1], PREVIEW);
            }
        }
        if let Some(a) = &self.draw.drag {
            cross(&mut seg, a.at, r * 1.8, HOT);
            for b in &a.bones {
                if let Some(s) = self.view.bones.iter().find(|s| s.bone == *b) {
                    seg(s.head, s.tail, HOT);
                }
            }
        }
        v
    }
}

/// Test hooks.
#[cfg(test)]
impl Studio {
    pub(crate) fn draw_ui(&self) -> &DrawUi {
        &self.draw
    }
}

