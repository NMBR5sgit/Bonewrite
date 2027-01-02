//! Skeleton Edit tools for beginners (ADR-0083): draw bones with two
//! clicks, draw a spine with two clicks (straight from the front, following
//! the body's curve from the side, split into equal bones), and Alt+drag any
//! joint so every bone end attached to it follows. Set parent connects
//! bones with two clicks: the bone, then the bone it hangs from (ADR-0085).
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
/// Pointer distance (points) within which a bone is under the cursor.
pub const BONE_PICK_PX: f32 = 8.0;
/// A press that moves less than this is a click, not a drag.
const DRAG_PX: f32 = 3.0;
/// A drawn spine within this angle of vertical is made exactly vertical.
pub const SPINE_VERTICAL_SNAP_DEG: f32 = 20.0;
/// A spine along the back sits this fraction of the body's typical depth
/// (front to back, the median over its joints) in from the back skin.
pub const SPINE_BACK_FRACTION: f32 = 0.3;

/// Where a drawn spine sits between the front and the back of the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpineDepth {
    /// Along the back, the back being the side away from the viewer.
    BackAway,
    /// Along the back, the back being the side facing the viewer.
    BackFacing,
    /// Half-way between front and back.
    Centre,
}

impl SpineDepth {
    pub const ALL: [SpineDepth; 3] = [SpineDepth::BackAway, SpineDepth::BackFacing, SpineDepth::Centre];

    pub fn label(self) -> &'static str {
        match self {
            SpineDepth::BackAway => "Along the back (I'm looking at the front)",
            SpineDepth::BackFacing => "Along the back (I'm looking at the back)",
            SpineDepth::Centre => "Centre of the body",
        }
    }
}

/// The Skeleton Edit tool in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawTool {
    /// Click to place a joint, click again to finish the bone.
    Bones,
    /// Click the bottom, click the top: a straight chain of equal bones
    /// that follows the body's curve in depth.
    Spine,
    /// Click a bone, then the bone it should hang from.
    Parent,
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
                "Draw spine: click where the spine starts (hips), then click where it ends (neck).",
                "From the front it is one straight line (vertical when you click near vertical); from the side it follows the body's curve. Set the number of bones in the toolbar.",
                "Click a joint first to hang the spine from it. Esc or right-click: stop. Esc again: leave the tool.",
                "Alt+drag a joint: move it with every bone attached. Drag: orbit. Right-drag: pan. Wheel: zoom.",
            ],
            DrawTool::Parent => &[
                "Set parent: click a bone (it turns yellow), then click the bone it should hang from (for example an upper arm, then the chest).",
                "Nothing moves: the bone only follows its new parent from now on. Each connection is one undo step.",
                "Click the chosen bone again, Esc or right-click: choose another. Esc again: leave the tool. To make a bone a root, use Parent in the Inspector.",
                "Drag: orbit. Right-drag: pan. Wheel: zoom.",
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
    /// Joints of the spine that the next click would make (preview).
    pub spine_preview: Vec<Vec3>,
    /// Triangles binned across the spine's depth axis (built per spine).
    depth_grid: Option<DepthGrid>,
    /// Bones a drawn spine is split into.
    pub spine_bones: u32,
    /// Where a drawn spine sits in depth.
    pub spine_depth: SpineDepth,
    /// Set parent: the bone chosen first (kept by key: connecting reorders
    /// the bones).
    pub parent_child: Option<bw_ir::BoneKey>,
    /// Set parent: the bone under the cursor.
    pub hover_bone: Option<BoneRef>,
    pub(crate) drag: Option<JointDrag>,
    /// A joint drag was cancelled: ignore the pointer until the button is up.
    cancelled: bool,
    last_cursor: Option<Vec2>,
}

impl Default for DrawUi {
    fn default() -> Self {
        Self { tool: None, pending: None, hover_point: None, hover_joint: None, spine_preview: Vec::new(), depth_grid: None, spine_bones: 5, spine_depth: SpineDepth::BackAway, parent_child: None, hover_bone: None, drag: None, cancelled: false, last_cursor: None }
    }
}

/// The visible deformed triangles in world space, binned on a square grid in
/// the plane across one ray direction (`axis`), so the many parallel depth
/// rays of a spine preview test only the triangles in their own cell
/// instead of the whole mesh (1.3 M triangles on a scanned body).
pub(crate) struct DepthGrid {
    axis: Vec3,
    u: Vec3,
    v: Vec3,
    lo: Vec2,
    cell: f32,
    n: usize,
    tris: Vec<[Vec3; 3]>,
    cells: Vec<Vec<u32>>,
}

impl DepthGrid {
    const N: usize = 256;

    fn build(view: &crate::scene_view::SceneView, scene: &bw_ir::IrScene, axis: Vec3) -> Self {
        let (u, v) = axis.any_orthonormal_pair();
        let mut tris = Vec::new();
        for it in &view.items {
            let (Some(d), Some(m)) = (view.deformed.get(it.mesh_index), scene.meshes.get(it.mesh_index)) else { continue };
            for t in m.indices.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (d.positions.get(t[0] as usize), d.positions.get(t[1] as usize), d.positions.get(t[2] as usize)) else { continue };
                tris.push([a, b, c].map(|p| it.model.transform_point3(Vec3::from_array(*p))));
            }
        }
        let uv = |p: Vec3| Vec2::new(p.dot(u), p.dot(v));
        let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
        for t in &tris {
            for p in t {
                lo = lo.min(uv(*p));
                hi = hi.max(uv(*p));
            }
        }
        let n = Self::N;
        let cell = ((hi - lo).max_element() / n as f32).max(1e-6);
        let mut cells = vec![Vec::new(); n * n];
        if lo.is_finite() {
            let at = |x: f32| ((x / cell) as usize).min(n - 1);
            for (i, t) in tris.iter().enumerate() {
                let (a, b, c) = (uv(t[0]) - lo, uv(t[1]) - lo, uv(t[2]) - lo);
                let (mn, mx) = (a.min(b).min(c), a.max(b).max(c));
                for y in at(mn.y)..=at(mx.y) {
                    for x in at(mn.x)..=at(mx.x) {
                        cells[y * n + x].push(i as u32);
                    }
                }
            }
        }
        Self { axis, u, v, lo, cell, n, tris, cells }
    }

    /// Sorted, merged ray parameters of `o + t·axis` crossing a triangle.
    fn hits(&self, o: Vec3) -> Vec<f32> {
        let q = (Vec2::new(o.dot(self.u), o.dot(self.v)) - self.lo) / self.cell;
        if !(q.x >= 0.0 && q.y >= 0.0 && q.x < self.n as f32 && q.y < self.n as f32) {
            return Vec::new();
        }
        let cell = &self.cells[q.y as usize * self.n + q.x as usize];
        let ts: Vec<f32> = cell.iter().filter_map(|&i| {
            let [a, b, c] = self.tris[i as usize];
            crate::scene_view::ray_triangle(o, self.axis, a, b, c)
        }).collect();
        crate::scene_view::merge_hits(ts, 1.0)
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
        let through = self.draw.pending.map(|p| p.world)?;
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
        self.draw.spine_preview.clear();
        self.draw.depth_grid = None;
        self.draw.parent_child = None;
        self.draw.hover_bone = None;
        // The tools edit the rest skeleton: leave the modes that take the
        // viewport's clicks (owner, 1.12.11: Draw bones stayed on in Pose
        // mode or Weight paint and silently placed nothing).
        let mut left = Vec::new();
        if tool.is_some() {
            if self.paint.is_some() {
                self.set_weight_paint(false);
                left.push("Weight paint");
            }
            if self.sculpt.take().is_some() {
                self.sculpt_drag = None;
                left.push("corrective sculpt");
            }
            if self.pose.is_some() {
                self.set_pose_mode(false);
                left.push("Pose mode");
            }
        }
        self.draw.tool = tool;
        if tool.is_some() {
            self.gizmo_cancel();
            self.workflow.placing = None;
        }
        self.status = match tool {
            Some(t) if left.is_empty() => t.help()[0].to_string(),
            Some(t) => format!("Left {} (bones are drawn on the rest skeleton). {}", left.join(" and "), t.help()[0]),
            None => "Skeleton Edit off".into(),
        };
    }

    /// Turn the Skeleton Edit tool off, quietly (a mode that takes the
    /// viewport's clicks is starting).
    pub(crate) fn draw_off(&mut self) {
        if self.draw.tool.is_some() || self.draw.drag.is_some() {
            self.joint_drag_cancel();
            self.draw.cancelled = false;
            self.draw.pending = None;
            self.draw.spine_preview.clear();
            self.draw.parent_child = None;
            self.draw.hover_bone = None;
            self.draw.hover_joint = None;
            self.draw.tool = None;
        }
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

    /// The joints of a spine from `a` to `b` (world), `n` bones.
    ///
    /// Seen along the view it is one straight line: the line from `a` to
    /// `b`, made exactly vertical when it is within
    /// [`SPINE_VERTICAL_SNAP_DEG`] of vertical (the sideways offset is
    /// dropped, the height kept). In depth, a ray along the view direction
    /// through each joint finds the nearest skin in front of and behind it.
    /// With [`SpineDepth::Centre`] the joint goes half-way between. Along the
    /// back, it goes [`SPINE_BACK_FRACTION`] of the median depth over all
    /// the joints in from the back skin (at most half-way), so the chain
    /// runs parallel to the back and a bulge at the front (breasts, belly)
    /// does not pull it forward. Either way it follows the body's curve
    /// from the side. A joint where the ray finds no skin keeps the straight
    /// line's depth. `keep_start` leaves the first joint exactly at `a` (it
    /// is an existing joint).
    pub(crate) fn spine_points(&mut self, a: Vec3, b: Vec3, n: usize, keep_start: bool) -> Vec<Vec3> {
        let n = n.max(1);
        let up = Vec3::Y;
        let view = (self.camera.target - self.camera.eye()).normalize_or(Vec3::NEG_Z);
        // The sideways axis on screen, level.
        let side = view.cross(up).normalize_or(Vec3::X);
        let mut b = b;
        let d = b - a;
        let rise = d.dot(up).abs();
        let sideways = d.dot(side);
        if rise > 1e-9 && sideways.abs() <= rise * SPINE_VERTICAL_SNAP_DEG.to_radians().tan() {
            b -= side * sideways;
        }
        let line = (b - a).normalize_or(up);
        // Depth: the view direction without its part along the spine.
        let depth = (view - line * view.dot(line)).normalize_or(view);
        let far = self.view.bounds().map_or(10.0, |(lo, hi)| (hi - lo).length().max(1e-3) * 2.0);
        if self.draw.depth_grid.as_ref().is_none_or(|g| g.axis.dot(depth) < 1.0 - 1e-6) {
            self.draw.depth_grid = Some(DepthGrid::build(&self.view, &self.doc.scene, depth));
        }
        let grid = self.draw.depth_grid.as_ref().expect("built above");
        let line: Vec<Vec3> = (0..=n).map(|i| a + (b - a) * (i as f32 / n as f32)).collect();
        // Ray parameters of the nearest skin before and after each joint.
        let spans: Vec<Option<(f32, f32)>> = line
            .iter()
            .map(|q| {
                let hits = grid.hits(*q - depth * far);
                let (before, after): (Vec<f32>, Vec<f32>) = hits.iter().partition(|t| **t < far);
                match (before.last(), after.first()) {
                    (Some(f), Some(k)) => Some((*f, *k)),
                    (None, Some(_)) if after.len() >= 2 => Some((after[0], after[1])),
                    (Some(_), None) if before.len() >= 2 => Some((before[before.len() - 2], before[before.len() - 1])),
                    _ => None,
                }
            })
            .collect();
        let mut thick: Vec<f32> = spans.iter().flatten().map(|(f, k)| k - f).collect();
        thick.sort_by(f32::total_cmp);
        let inset = thick.get(thick.len() / 2).map_or(0.0, |m| m * SPINE_BACK_FRACTION);
        let mode = self.draw.spine_depth;
        line.iter()
            .zip(&spans)
            .enumerate()
            .map(|(i, (q, span))| {
                if i == 0 && keep_start {
                    return *q;
                }
                let Some((f, k)) = *span else { return *q };
                let half = (k - f) * 0.5;
                let t = match mode {
                    SpineDepth::Centre => f + half,
                    SpineDepth::BackAway => k - inset.min(half),
                    SpineDepth::BackFacing => f + inset.min(half),
                };
                *q + depth * (t - far)
            })
            .collect()
    }
    /// Make the spine from `pending` to `end` (world); `on` is the joint
    /// clicked at the end, if any (that joint is kept exactly).
    fn draw_finish_spine(&mut self, pending: Pending, end: Vec3, on: Option<JointPick>) {
        let n = self.draw.spine_bones.clamp(1, 256) as usize;
        if (end - pending.world).length() < 1e-6 {
            self.status = "The spine needs two different points: click somewhere else".into();
            self.draw.pending = Some(pending);
            return;
        }
        let mut world = self.spine_points(pending.world, end, n, pending.from.is_some());
        if let (Some(j), Some(last)) = (on, world.last_mut()) {
            *last = j.world;
        }
        let from = pending.from;
        let target = self.draw_target_skeleton(from.as_ref());
        let parent = target.and_then(|index| from.as_ref().filter(|j| j.bone.skeleton == index).and_then(|j| self.draw_parent(j)));
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let mut made = 0;
        let r = self.doc.group("draw spine", |d| {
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
            let pts: Vec<V3> = world.iter().map(|p| mat4_transform_point(&to_skel, d3(*p))).collect();
            let mut base = "spine".to_string();
            while d.scene.skeletons[index].bones.iter().any(|b| b.name == format!("{base}_01")) {
                base = rig_tools::next_in_sequence(&base);
            }
            let out = rig_tools::chain_through_points(&d.scene, sk_id, parent, &base, &pts);
            made = out.as_ref().map(|o| o.created.len()).unwrap_or(0);
            d.apply_tool(out, &[])
        });
        self.draw.spine_preview.clear();
        self.draw.depth_grid = None;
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
            let parenting = self.draw.tool == Some(DrawTool::Parent);
            self.draw.hover_joint = (rest_mode && ((self.draw.tool.is_some() && !parenting) || alt)).then(|| self.joint_at(c, size)).flatten();
            self.draw.hover_bone = (rest_mode && parenting && !alt).then(|| self.view.pick_bone(&self.camera, c, size, BONE_PICK_PX)).flatten();
            self.draw.hover_point = if self.draw.pending.is_some() { self.place_point(c, size).map(|(p, _)| p) } else { None };
            self.draw.spine_preview = match (self.draw.tool, self.draw.pending, self.draw.hover_point) {
                (Some(DrawTool::Spine), Some(p), Some(h)) => self.spine_points(p.world, h, self.draw.spine_bones.clamp(1, 256) as usize, p.from.is_some()),
                _ => Vec::new(),
            };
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
            if self.draw.parent_child.take().is_some() {
                self.status = "Nothing chosen: click a bone to connect it".into();
            } else if self.draw.pending.take().is_some() {
                self.draw.spine_preview.clear();
                self.status = "Stopped: click the model or a joint to start a new bone".into();
            } else {
                self.draw_set_tool(None);
            }
            return true;
        }
        if !rest_mode {
            if resp.clicked() {
                let mode = if self.pose.is_some() { "Pose mode" } else if self.paint.is_some() { "Weight paint" } else { "corrective sculpt" };
                self.status = format!("{} edits the rest skeleton: leave {mode} first", tool.help()[0].split(':').next().unwrap_or("Skeleton Edit"));
            }
            return false;
        }
        if resp.clicked_by(egui::PointerButton::Secondary) && self.draw.parent_child.take().is_some() {
            self.status = "Nothing chosen: click a bone to connect it".into();
            return true;
        }
        if resp.clicked_by(egui::PointerButton::Secondary) && self.draw.pending.is_some() {
            self.draw.pending = None;
            self.draw.spine_preview.clear();
            self.status = "Stopped: click the model or a joint to start a new bone".into();
            return true;
        }
        if resp.clicked() && !alt {
            let Some(c) = resp.interact_pointer_pos().map(|p| p - resp.rect.min).map(|p| Vec2::new(p.x, p.y)) else { return true };
            if tool == DrawTool::Parent {
                self.parent_click(c, size);
                self.draw.last_cursor = None;
                return true;
            }
            match (self.draw.pending, self.place_point(c, size)) {
                (_, None) => self.status = "Click on the model (or on a joint) to place a joint".into(),
                (None, Some((p, on))) => {
                    self.draw.pending = Some(Pending { world: p, from: on });
                    self.draw.depth_grid = None; // the mesh may have changed since the last spine
                    self.status = match tool {
                        DrawTool::Bones => "Now click where the bone should end".into(),
                        DrawTool::Spine => "Now click where the spine should end (the neck)".into(),
                        DrawTool::Parent => unreachable!("handled above"),
                    };
                }
                (Some(pend), Some((p, on))) => {
                    self.draw.pending = None;
                    match tool {
                        DrawTool::Bones => {
                            self.draw_finish_bone(pend, p, on);
                        }
                        DrawTool::Spine => self.draw_finish_spine(pend, p, on),
                        DrawTool::Parent => unreachable!("handled above"),
                    }
                }
            }
            self.draw.hover_point = None;
            self.draw.spine_preview.clear();
            self.draw.last_cursor = None;
            return true;
        }
        false
    }
    /// A click with Set parent: the first bone chosen, or (second click)
    /// hang the chosen bone from the one clicked.
    fn parent_click(&mut self, c: Vec2, size: Vec2) {
        let child = self.draw.parent_child.and_then(|k| self.doc.bone_ref(k));
        let Some(b) = self.view.pick_bone(&self.camera, c, size, BONE_PICK_PX) else {
            self.status = if child.is_some() { "Click the bone it should hang from (Esc: choose another bone)" } else { "Click a bone to connect it" }.into();
            return;
        };
        let name = |s: &Self, b: BoneRef| s.doc.bone(b).map_or_else(String::new, |b| b.name.clone());
        match child {
            None => {
                self.draw.parent_child = self.doc.bone_key(b);
                self.doc.click_bone(b, false);
                self.status = format!("'{}' chosen. Now click the bone it should hang from", name(self, b));
            }
            Some(ch) if ch == b => {
                self.draw.parent_child = None;
                self.status = "Nothing chosen: click a bone to connect it".into();
            }
            Some(ch) => {
                let (cn, pn) = (name(self, ch), name(self, b));
                self.doc.end_edit();
                self.buffers.tx_widget = None;
                match self.doc.set_bone_parent(ch, Some(b)) {
                    Ok(()) => {
                        self.draw.parent_child = None;
                        self.status = format!("'{cn}' now hangs from '{pn}'. Ctrl+Z to undo. Click the next bone to connect");
                    }
                    Err(e) => self.status = format!("Not connected: {e}"),
                }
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
        let spine = ui.selectable_label(tool == Some(DrawTool::Spine), "Draw spine").on_hover_text("Click the hips, then the neck: a straight spine that follows the body's curve, split into equal bones");
        if spine.clicked() {
            tool = if tool == Some(DrawTool::Spine) { None } else { Some(DrawTool::Spine) };
        }
        let parent = ui.selectable_label(tool == Some(DrawTool::Parent), "Set parent").on_hover_text("Click a bone, then the bone it should hang from. Nothing moves");
        if parent.clicked() {
            tool = if tool == Some(DrawTool::Parent) { None } else { Some(DrawTool::Parent) };
        }
        if tool == Some(DrawTool::Spine) {
            ui.add(egui::DragValue::new(&mut self.draw.spine_bones).range(1..=64).suffix(" bones")).on_hover_text("How many bones the drawn spine is split into");
            let before_depth = self.draw.spine_depth;
            egui::ComboBox::from_id_salt("spine_depth")
                .selected_text(self.draw.spine_depth.label())
                .show_ui(ui, |ui| {
                    for d in SpineDepth::ALL {
                        ui.selectable_value(&mut self.draw.spine_depth, d, d.label());
                    }
                })
                .response
                .on_hover_text("Where the spine sits between the front and the back of the body. Along the back, it follows the curve of the back and keeps clear of the chest and belly");
            if self.draw.spine_depth != before_depth {
                self.draw.last_cursor = None; // refresh the preview
            }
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

    /// Overlay lines: joint markers, the bone or spine being drawn and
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
        if self.draw.tool == Some(DrawTool::Parent) {
            let child = self.draw.parent_child.and_then(|k| self.doc.bone_ref(k)).and_then(|b| self.view.bones.iter().find(|s| s.bone == b));
            let hover = self.draw.hover_bone.and_then(|b| self.view.bones.iter().find(|s| s.bone == b));
            if let Some(h) = hover {
                seg(h.head, h.tail, PREVIEW);
            }
            if let Some(c) = child {
                seg(c.head, c.tail, HOT);
                cross(&mut seg, c.head, r * 1.3, HOT);
                // Where the connection would go: the new parent's tail.
                if let Some(h) = hover.filter(|h| h.bone != c.bone) {
                    seg(c.head, h.tail, PREVIEW);
                }
            }
        }
        if matches!(self.draw.tool, Some(DrawTool::Bones | DrawTool::Spine)) && self.pose.is_none() {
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
            if self.draw.spine_preview.len() >= 2 {
                for w in self.draw.spine_preview.windows(2) {
                    seg(w[0], w[1], PREVIEW);
                }
                for q in &self.draw.spine_preview[1..] {
                    cross(&mut seg, *q, r, PREVIEW);
                }
            } else if let Some(h) = self.draw.hover_point {
                seg(p.world, h, PREVIEW);
                cross(&mut seg, h, r, PREVIEW);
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

