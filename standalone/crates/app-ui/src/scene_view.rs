//! IR → viewport data: deformed mesh vertices, model matrices, bone
//! segments, bounds and bone picking. Contains no GPU or UI code.

use crate::document::BoneRef;
use bw_ir::{BoneDisplay, BoneShape, IrScene, NodeId};
use bw_math::{Mat4 as DMat4, Trs, mat4_mul, mat4_transform_point};
use bw_render::{LineVertex, MeshVertex, OrbitCamera, point_segment_distance};
use bw_rig_engine::{Deformed, ScenePose, SkinCache, SkinMethod, SkinStats, deform_mesh_with, node_world_matrices, skeleton_node_world};
use glam::{Mat4, Vec2, Vec3};

fn to_glam(m: &DMat4) -> Mat4 {
    Mat4::from_cols_array(&m.map(|v| v as f32))
}

/// A mesh to draw: which IR mesh, under which node transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrawItem {
    pub node: NodeId,
    pub mesh_index: usize,
    pub model: Mat4,
}

// Ray casting lives in `bw_autorig::raycast` (ADR-0030); these are glam
// adapters for the viewport, which works in f32.
fn d3(v: Vec3) -> [f64; 3] {
    [f64::from(v.x), f64::from(v.y), f64::from(v.z)]
}

fn g3(v: [f64; 3]) -> Vec3 {
    Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32)
}

/// Ray / triangle intersection (Möller–Trumbore, both faces). Returns the
/// ray parameter of the hit.
pub fn ray_triangle(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    bw_autorig::raycast::ray_triangle(d3(o), d3(d), d3(a), d3(b), d3(c)).map(|t| t as f32)
}

/// Ray parameter range inside an axis-aligned box (slab test).
pub fn ray_aabb(o: Vec3, d: Vec3, lo: Vec3, hi: Vec3) -> Option<(f32, f32)> {
    bw_autorig::raycast::ray_aabb(d3(o), d3(d), d3(lo), d3(hi)).map(|(a, b)| (a as f32, b as f32))
}

/// Sorts ray parameters and merges hits on shared edges or vertices;
/// non-finite and negative values go.
pub fn merge_hits(ts: Vec<f32>, d_len: f32) -> Vec<f32> {
    bw_autorig::raycast::merge_hits(ts.into_iter().map(f64::from).collect(), f64::from(d_len)).into_iter().map(|t| t as f32).collect()
}

/// A bone drawn as a line from its head to its tail, in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneSegment {
    pub bone: BoneRef,
    pub head: Vec3,
    pub tail: Vec3,
    /// World matrix of the bone (node × posed skeleton space).
    pub world: Mat4,
    /// World matrix of the bone's parent (the skeleton's node for a root):
    /// what the bone's local transform is relative to (ADR-0074).
    pub parent_world: Mat4,
    /// Drawn length (zero-length bones get a stub).
    pub length: f32,
}

/// Overlay colours.
pub const BONE_COLOR: [f32; 4] = [0.2, 0.8, 1.0, 1.0];
pub const ACTIVE_COLOR: [f32; 4] = [1.0, 0.6, 0.0, 1.0];
pub const SELECTED_COLOR: [f32; 4] = [1.0, 0.9, 0.3, 1.0];
const CIRCLE_SEGMENTS: usize = 24;

fn circle(out: &mut Vec<[Vec3; 2]>, r: f32, plane: usize) {
    let p = |k: usize| {
        let a = std::f32::consts::TAU * k as f32 / CIRCLE_SEGMENTS as f32;
        let (s, c) = a.sin_cos();
        match plane {
            0 => Vec3::new(0.0, c * r, s * r),
            1 => Vec3::new(c * r, 0.0, s * r),
            _ => Vec3::new(c * r, s * r, 0.0),
        }
    };
    out.extend((0..CIRCLE_SEGMENTS).map(|k| [p(k), p(k + 1)]));
}

/// Bone-local line segments of a display shape (spec §6.2.4 control
/// shapes). `len` is the drawn bone length; shapes are sized `size × len`
/// around the head. The default octahedral and stick shapes add nothing:
/// the bone line itself is drawn for every bone.
pub fn shape_lines(display: &BoneDisplay, len: f32) -> Vec<[Vec3; 2]> {
    let r = (display.size.abs() * len).max(1e-4);
    let mut out = Vec::new();
    match display.shape {
        BoneShape::Octahedral | BoneShape::Stick => {}
        BoneShape::Circle => circle(&mut out, r, 1),
        BoneShape::Sphere => (0..3).for_each(|p| circle(&mut out, r, p)),
        BoneShape::Square => {
            let c = [Vec3::new(-r, 0.0, -r), Vec3::new(r, 0.0, -r), Vec3::new(r, 0.0, r), Vec3::new(-r, 0.0, r)];
            out.extend((0..4).map(|k| [c[k], c[(k + 1) % 4]]));
        }
        BoneShape::Box => {
            let v = |i: usize| Vec3::new(if i & 1 == 0 { -r } else { r }, if i & 2 == 0 { -r } else { r }, if i & 4 == 0 { -r } else { r });
            for i in 0..8 {
                for bit in [1, 2, 4] {
                    if i & bit == 0 {
                        out.push([v(i), v(i | bit)]);
                    }
                }
            }
        }
        BoneShape::Diamond => {
            let tips = [Vec3::new(0.0, r, 0.0), Vec3::new(0.0, -r, 0.0)];
            let ring = [Vec3::new(r, 0.0, 0.0), Vec3::new(0.0, 0.0, r), Vec3::new(-r, 0.0, 0.0), Vec3::new(0.0, 0.0, -r)];
            for k in 0..4 {
                out.push([ring[k], ring[(k + 1) % 4]]);
                out.extend(tips.iter().map(|t| [*t, ring[k]]));
            }
        }
        BoneShape::Arrow => {
            let tip = Vec3::new(0.0, 2.0 * r, 0.0);
            out.push([Vec3::ZERO, tip]);
            out.push([tip, Vec3::new(0.4 * r, 1.5 * r, 0.0)]);
            out.push([tip, Vec3::new(-0.4 * r, 1.5 * r, 0.0)]);
        }
        BoneShape::Custom => {
            let s = display.size * len;
            out.extend(display.custom.as_chunks::<2>().0.iter().map(|[a, b]| [Vec3::from_array(*a) * s, Vec3::from_array(*b) * s]));
        }
    }
    out
}

/// Per-scene evaluation state, kept across frames.
#[derive(Default)]
pub struct SceneView {
    caches: Vec<Option<SkinCache>>,
    pub deformed: Vec<Deformed>,
    pub stats: Vec<Option<SkinStats>>,
    pub items: Vec<DrawItem>,
    pub bones: Vec<BoneSegment>,
    /// Local-space bounds of each deformed mesh (None when empty).
    pub mesh_bounds: Vec<Option<(Vec3, Vec3)>>,
    /// LBS or DQS preview (exports always use LBS).
    pub method: SkinMethod,
    /// Per-mesh vertex colour overrides (weight-paint heatmap).
    pub colors: Vec<Option<Vec<[f32; 4]>>>,
}

/// A point on a deformed mesh: triangle corners and barycentric weights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceHit {
    pub tri: [u32; 3],
    pub bary: [f32; 3],
    /// World-space hit point.
    pub world: Vec3,
    /// Ray parameter.
    pub t: f32,
}

impl SceneView {
    /// Rebuild skin caches (call when meshes or skins change).
    pub fn rebuild(&mut self, scene: &IrScene) {
        self.caches = scene
            .meshes
            .iter()
            .map(|m| {
                let skin = m.skin.as_ref()?;
                let bones = scene.skeleton(skin.skeleton)?.bones.len();
                Some(SkinCache::new(skin, m.positions.len(), bones))
            })
            .collect();
        self.deformed = vec![Deformed::default(); scene.meshes.len()];
        self.stats = vec![None; scene.meshes.len()];
    }

    /// Rebuild only the skin caches, keeping the output buffers. The caches
    /// hold bone indices and weights: after any edit that renumbers bones
    /// (delete, merge) or changes weights (bind, normalise) they are stale,
    /// and a stale cache skins vertices to the wrong bones (owner, 1.12.11:
    /// deleting the glute bones tore the model apart in the viewport only).
    pub fn refresh_skins(&mut self, scene: &IrScene) {
        if self.caches.len() != scene.meshes.len() {
            self.rebuild(scene);
            return;
        }
        for (c, m) in self.caches.iter_mut().zip(&scene.meshes) {
            *c = m.skin.as_ref().and_then(|skin| Some(SkinCache::new(skin, m.positions.len(), scene.skeleton(skin.skeleton)?.bones.len())));
        }
    }

    /// Evaluate the scene at its rest pose. Bone edits change rest
    /// transforms, so this is what the viewport shows in rig mode.
    pub fn evaluate(&mut self, scene: &IrScene) {
        self.evaluate_pose(scene, &ScenePose::rest(scene));
    }

    /// Evaluate the scene at `pose` (pose mode: FK plus constraints).
    pub fn evaluate_pose(&mut self, scene: &IrScene, pose: &ScenePose) {
        self.evaluate_pose_with(scene, pose, None);
    }

    /// [`Self::evaluate_pose`] with per-mesh morph weights (expression
    /// preview); `None`, or a missing entry, uses the default weights.
    pub fn evaluate_pose_with(&mut self, scene: &IrScene, pose: &ScenePose, morph_weights: Option<&[Vec<f32>]>) {
        self.evaluate_pose_nodes(scene, pose, morph_weights, None);
    }

    /// [`Self::evaluate_pose_with`] with node local transforms replacing the
    /// scene's own (clip preview: animated nodes move their meshes and
    /// skeleton roots). `None`, or a slice of the wrong length, uses the
    /// scene's locals.
    pub fn evaluate_pose_nodes(&mut self, scene: &IrScene, pose: &ScenePose, morph_weights: Option<&[Vec<f32>]>, node_locals: Option<&[Trs]>) {
        if self.caches.len() != scene.meshes.len() {
            self.rebuild(scene);
        }
        for i in 0..scene.meshes.len() {
            let w = morph_weights.and_then(|m| m.get(i)).map(Vec::as_slice);
            self.stats[i] = deform_mesh_with(scene, i, pose, w, self.caches[i].as_ref(), self.method, &mut self.deformed[i]);
            // Not skinned (or its skeleton is missing): draw the morphed mesh as is.
            if self.stats[i].is_none() {
                let d = &mut self.deformed[i];
                d.positions.clone_from(&d.morphed);
                d.normals.clone_from(&scene.meshes[i].normals);
            }
        }
        self.mesh_bounds = self
            .deformed
            .iter()
            .map(|d| {
                let (lo, hi) = d.positions.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(lo, hi), p| {
                    let p = Vec3::from_array(*p);
                    (lo.min(p), hi.max(p))
                });
                (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
            })
            .collect();
        let worlds = match node_locals.filter(|l| l.len() == scene.nodes.len()) {
            // Only the node forest matters for world matrices: a node-only
            // copy avoids cloning meshes.
            Some(locals) => {
                let nodes = IrScene { nodes: scene.nodes.iter().zip(locals).map(|(n, l)| bw_ir::IrNode { local: *l, ..n.clone() }).collect(), ..IrScene::default() };
                node_world_matrices(&nodes)
            }
            None => node_world_matrices(scene),
        };
        let mesh_index: std::collections::HashMap<bw_ir::MeshId, usize> = scene.meshes.iter().enumerate().map(|(i, m)| (m.id, i)).collect();
        // Hidden nodes hide their whole subtree.
        let hidden = hidden_nodes(scene);
        self.items = scene
            .nodes
            .iter()
            .zip(&worlds)
            .enumerate()
            .filter(|(i, _)| !hidden[*i])
            .filter_map(|(_, (n, w))| Some(DrawItem { node: n.id, mesh_index: *mesh_index.get(&n.mesh?)?, model: to_glam(w) }))
            .collect();
        self.bones = bone_segments(scene, pose, &worlds);
    }

    /// Nearest visible mesh node under `cursor`, by ray cast against the
    /// deformed triangles.
    pub fn pick_mesh(&self, scene: &IrScene, cam: &OrbitCamera, cursor: Vec2, size: Vec2) -> Option<NodeId> {
        let (o, d) = cam.ray(cursor, size);
        let mut best: Option<(f32, NodeId)> = None;
        for it in &self.items {
            let Some((lo, hi)) = self.mesh_bounds.get(it.mesh_index).copied().flatten() else { continue };
            let inv = it.model.inverse();
            if !inv.is_finite() {
                continue;
            }
            // The model matrix is affine, so t is the same parameter in both spaces.
            let (lo_o, lo_d) = (inv.transform_point3(o), inv.transform_vector3(d));
            let Some((near, _)) = ray_aabb(lo_o, lo_d, lo, hi) else { continue };
            if best.is_some_and(|(bt, _)| near > bt) {
                continue;
            }
            let pos = &self.deformed[it.mesh_index].positions;
            let idx = &scene.meshes[it.mesh_index].indices;
            for [a, b, c] in idx.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (pos.get(*a as usize), pos.get(*b as usize), pos.get(*c as usize)) else { continue };
                if let Some(t) = ray_triangle(lo_o, lo_d, Vec3::from_array(*a), Vec3::from_array(*b), Vec3::from_array(*c))
                    && best.is_none_or(|(bt, _)| t < bt)
                {
                    best = Some((t, it.node));
                }
            }
        }
        best.map(|(_, n)| n)
    }

    /// Where the ray under `cursor` first hits the deformed mesh
    /// `mesh_index` (any visible instance of it).
    pub fn surface_hit(&self, scene: &IrScene, cam: &OrbitCamera, cursor: Vec2, size: Vec2, mesh_index: usize) -> Option<SurfaceHit> {
        let (o, d) = cam.ray(cursor, size);
        let mut best: Option<SurfaceHit> = None;
        let pos = &self.deformed.get(mesh_index)?.positions;
        let idx = &scene.meshes.get(mesh_index)?.indices;
        for it in self.items.iter().filter(|it| it.mesh_index == mesh_index) {
            let inv = it.model.inverse();
            if !inv.is_finite() {
                continue;
            }
            let (lo_o, lo_d) = (inv.transform_point3(o), inv.transform_vector3(d));
            for t3 in idx.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (pos.get(t3[0] as usize), pos.get(t3[1] as usize), pos.get(t3[2] as usize)) else { continue };
                let (a, b, c) = (Vec3::from_array(*a), Vec3::from_array(*b), Vec3::from_array(*c));
                let Some(t) = ray_triangle(lo_o, lo_d, a, b, c) else { continue };
                if best.is_some_and(|h| t >= h.t) {
                    continue;
                }
                let p = lo_o + lo_d * t;
                let bary = barycentric(p, a, b, c);
                best = Some(SurfaceHit { tri: *t3, bary, world: it.model.transform_point3(p), t });
            }
        }
        best
    }

    /// The visible instances with their *deformed* vertices, for casting.
    fn ray_meshes<'a>(&'a self, scene: &'a IrScene) -> Vec<bw_autorig::raycast::RayMesh<'a>> {
        self.items
            .iter()
            .filter_map(|it| {
                Some(bw_autorig::raycast::RayMesh {
                    model: it.model.to_cols_array().map(f64::from),
                    positions: &self.deformed.get(it.mesh_index)?.positions,
                    indices: &scene.meshes.get(it.mesh_index)?.indices,
                })
            })
            .collect()
    }

    /// Every ray parameter (world units along `d`) where the ray crosses a
    /// visible deformed triangle, sorted, with hits on shared edges merged.
    pub fn ray_hits(&self, scene: &IrScene, o: Vec3, d: Vec3) -> Vec<f32> {
        let meshes = self.ray_meshes(scene);
        bw_autorig::raycast::ray_hits(&meshes[..], d3(o), d3(d)).into_iter().map(|t| t as f32).collect()
    }

    /// Volume snapping (spec §6.2.1, §6.2.3; `bw_autorig::raycast::volume_snap`)
    /// against the deformed meshes: the point inside the mesh under
    /// `cursor`, centred in its cross-section, so a click on a limb lands on
    /// the limb's axis while the position along the limb is kept. A ray that
    /// enters but never exits (open mesh) gives the surface point.
    pub fn volume_snap(&self, scene: &IrScene, cam: &OrbitCamera, cursor: Vec2, size: Vec2) -> Option<Vec3> {
        let (o, d) = cam.ray(cursor, size);
        let meshes = self.ray_meshes(scene);
        bw_autorig::raycast::volume_snap(&meshes[..], d3(o), d3(d)).map(g3)
    }

    /// Envelope capsules of deform bones (spec §6.3.3 envelope editing):
    /// inner radius rings at head and tail joined by four lines, and the
    /// outer falloff rings dimmer. `active` is drawn highlighted.
    pub fn envelope_lines(&self, scene: &IrScene, active: Option<BoneRef>) -> Vec<LineVertex> {
        let mut v = Vec::new();
        for s in &self.bones {
            let Some(bone) = scene.skeletons.get(s.bone.skeleton).and_then(|k| k.bones.get(s.bone.bone)) else { continue };
            if !bone.deform {
                continue;
            }
            let env = bone.envelope.unwrap_or_else(|| bw_ir::Envelope::for_length(bone.length));
            let on = active == Some(s.bone);
            let inner = if on { [1.0, 0.75, 0.2, 1.0] } else { [0.85, 0.85, 0.9, 0.55] };
            let outer = if on { [1.0, 0.75, 0.2, 0.45] } else { [0.85, 0.85, 0.9, 0.2] };
            let len = s.length;
            let mut ring = |r: f32, y: f32, color: [f32; 4]| {
                let mut seg = Vec::new();
                circle(&mut seg, r.max(1e-5), 1);
                for [a, b] in seg {
                    v.push(LineVertex { position: s.world.transform_point3(a + Vec3::Y * y).to_array(), color });
                    v.push(LineVertex { position: s.world.transform_point3(b + Vec3::Y * y).to_array(), color });
                }
            };
            let (hr, tr, f) = (env.head_radius as f32, env.tail_radius as f32, env.falloff as f32);
            ring(hr, 0.0, inner);
            ring(tr, len, inner);
            ring(hr + f, 0.0, outer);
            ring(tr + f, len, outer);
            for dir in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
                v.push(LineVertex { position: s.world.transform_point3(dir * hr).to_array(), color: inner });
                v.push(LineVertex { position: s.world.transform_point3(dir * tr + Vec3::Y * len).to_array(), color: inner });
            }
        }
        v
    }

    /// Joint-limit arcs (roadmap feature 27): for every bone with limits, an
    /// arc at the bone's head spanning `[lower, upper]` radians about each of
    /// the bone's local axes (X red, Y green, Z blue), plus a radial tick at
    /// each end. The active bone is drawn brighter. Bones without limits
    /// contribute nothing.
    pub fn limit_lines(&self, scene: &IrScene, active: Option<BoneRef>) -> Vec<LineVertex> {
        const AXIS_COLOR: [[f32; 4]; 3] = [[1.0, 0.35, 0.35, 1.0], [0.35, 1.0, 0.35, 1.0], [0.4, 0.6, 1.0, 1.0]];
        let mut v = Vec::new();
        for s in &self.bones {
            let Some(bone) = scene.skeletons.get(s.bone.skeleton).and_then(|k| k.bones.get(s.bone.bone)) else { continue };
            let Some(lim) = bone.limits else { continue };
            if !(lim.lower.is_finite() && lim.upper.is_finite() && lim.lower < lim.upper) {
                continue;
            }
            let on = active == Some(s.bone);
            let r = (0.3 * s.length).max(0.05);
            let w = s.world;
            // The bone's local axes in world space.
            let ax = [w.col(0).truncate().normalize_or_zero(), w.col(1).truncate().normalize_or_zero(), w.col(2).truncate().normalize_or_zero()];
            for a in 0..3 {
                let (u, v2) = (ax[(a + 1) % 3], ax[(a + 2) % 3]);
                if u.length_squared() < 1e-8 || v2.length_squared() < 1e-8 {
                    continue;
                }
                let c = AXIS_COLOR[a];
                let col = [c[0], c[1], c[2], if on { 1.0 } else { 0.5 }];
                let pt = |t: f32| s.head + r * (u * t.cos() + v2 * t.sin());
                let steps = 16;
                for k in 0..steps {
                    let t0 = lim.lower as f32 + (lim.upper - lim.lower) as f32 * k as f32 / steps as f32;
                    let t1 = lim.lower as f32 + (lim.upper - lim.lower) as f32 * (k + 1) as f32 / steps as f32;
                    v.push(LineVertex { position: pt(t0).to_array(), color: col });
                    v.push(LineVertex { position: pt(t1).to_array(), color: col });
                }
                // Ticks at the range ends.
                for t in [lim.lower as f32, lim.upper as f32] {
                    v.push(LineVertex { position: s.head.to_array(), color: col });
                    v.push(LineVertex { position: pt(t).to_array(), color: col });
                }
            }
        }
        v
    }

    /// Interleaved vertices of a mesh for the GPU. Missing normals are sent
    /// as zero; the shader then shades the face flat.
    pub fn vertices(&self, mesh_index: usize) -> Vec<MeshVertex> {
        let Some(d) = self.deformed.get(mesh_index) else { return Vec::new() };
        let with_n = d.normals.len() == d.positions.len();
        d.positions
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut v = MeshVertex::new(*p, if with_n { d.normals[i] } else { [0.0; 3] });
                if let Some(c) = self.colors.get(mesh_index).and_then(|c| c.as_ref()).and_then(|c| c.get(i)) {
                    v.color = *c;
                }
                v
            })
            .collect()
    }

    /// World-space bounds of everything drawn (meshes and bones).
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for it in &self.items {
            for p in &self.deformed[it.mesh_index].positions {
                let w = it.model.transform_point3(Vec3::from_array(*p));
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        for b in &self.bones {
            lo = lo.min(b.head).min(b.tail);
            hi = hi.max(b.head).max(b.tail);
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// Closest bone to `cursor` within `max_px` pixels. Ties go to the
    /// segment whose nearest point is closer to the camera.
    pub fn pick_bone(&self, cam: &OrbitCamera, cursor: Vec2, size: Vec2, max_px: f32) -> Option<BoneRef> {
        let mut best: Option<(f32, f32, BoneRef)> = None;
        for s in &self.bones {
            let (Some((a, da)), Some((b, db))) = (cam.project(s.head, size), cam.project(s.tail, size)) else { continue };
            let d = point_segment_distance(cursor, a, b);
            if d > max_px {
                continue;
            }
            let depth = da.min(db);
            if best.is_none_or(|(bd, bz, _)| d < bd - 0.5 || (d <= bd + 0.5 && depth < bz)) {
                best = Some((d, depth, s.bone));
            }
        }
        best.map(|(_, _, b)| b)
    }

    /// Overlay lines for every visible bone and its control shape. The
    /// first of `selected` is the active bone; the others are highlighted
    /// as selected.
    pub fn bone_lines(&self, scene: &IrScene, selected: &[BoneRef]) -> Vec<LineVertex> {
        let mut v = Vec::with_capacity(self.bones.len() * 2);
        for s in &self.bones {
            let Some(bone) = scene.skeletons.get(s.bone.skeleton).and_then(|k| k.bones.get(s.bone.bone)) else { continue };
            let color = match selected.iter().position(|b| *b == s.bone) {
                Some(0) => ACTIVE_COLOR,
                Some(_) => SELECTED_COLOR,
                None => bone.display.color.unwrap_or(BONE_COLOR),
            };
            v.push(LineVertex { position: s.head.to_array(), color });
            v.push(LineVertex { position: s.tail.to_array(), color });
            for [a, b] in shape_lines(&bone.display, s.length) {
                v.push(LineVertex { position: s.world.transform_point3(a).to_array(), color });
                v.push(LineVertex { position: s.world.transform_point3(b).to_array(), color });
            }
        }
        v
    }
}

/// Barycentric coordinates of `p` (on the triangle's plane).
pub fn barycentric(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> [f32; 3] {
    let (v0, v1, v2) = (b - a, c - a, p - a);
    let (d00, d01, d11, d20, d21) = (v0.dot(v0), v0.dot(v1), v1.dot(v1), v2.dot(v0), v2.dot(v1));
    let den = d00 * d11 - d01 * d01;
    if den.abs() < 1e-20 {
        return [1.0, 0.0, 0.0];
    }
    let v = (d11 * d20 - d01 * d21) / den;
    let w = (d00 * d21 - d01 * d20) / den;
    [1.0 - v - w, v, w]
}

/// Brush cursor: three great circles of `radius` around `center` (world).
pub fn brush_lines(center: Vec3, radius: f32, color: [f32; 4]) -> Vec<LineVertex> {
    let mut seg = Vec::new();
    for plane in 0..3 {
        circle(&mut seg, radius.max(1e-5), plane);
    }
    seg.into_iter().flat_map(|[a, b]| [LineVertex { position: (center + a).to_array(), color }, LineVertex { position: (center + b).to_array(), color }]).collect()
}

/// Colour of a placed landmark marker (ADR-0021).
pub const LANDMARK_PLACED_COLOR: [f32; 4] = [0.3, 1.0, 0.4, 1.0];
/// Colour of a landmark still at its default or automatic position.
pub const LANDMARK_DEFAULT_COLOR: [f32; 4] = [0.6, 0.6, 0.6, 0.6];

/// Landmark markers (spec §6.2.1 Guided Preset markers, ADR-0021): one
/// sphere outline per `(name, world position, placed)`, placed ones green,
/// the others grey, the one named `armed` (waiting for a click) orange.
/// Shared by template landmarks and Fit skeleton to model landmarks.
pub fn landmark_lines(markers: &[(String, [f64; 3], bool)], armed: Option<&str>, radius: f32) -> Vec<LineVertex> {
    let mut out = Vec::new();
    for (name, p, placed) in markers {
        let color = if armed == Some(name.as_str()) {
            ACTIVE_COLOR
        } else if *placed {
            LANDMARK_PLACED_COLOR
        } else {
            LANDMARK_DEFAULT_COLOR
        };
        out.extend(brush_lines(Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32), radius, color));
    }
    out
}

/// `hidden[i]`: node i or one of its ancestors is not visible. Shared with
/// the drawn bounds of place on grid, so both agree on what is drawn.
pub use bw_core::placement::hidden_nodes;

/// Bones point along their local +Y axis (glTF / Blender convention); the
/// tail is `length` along it. Zero-length bones get a short stub so they
/// stay visible and pickable. Bones with `display.hidden` are left out
/// (neither drawn nor pickable).
pub fn bone_segments(scene: &IrScene, pose: &ScenePose, worlds: &[DMat4]) -> Vec<BoneSegment> {
    let mut out = Vec::new();
    for (s, sk) in scene.skeletons.iter().enumerate() {
        let parent = skeleton_node_world(scene, s, worlds);
        let bw = match pose.skeletons.get(s) {
            Some(p) => p.world(sk),
            None => sk.world_rest_matrices(),
        };
        for (b, (bone, m)) in sk.bones.iter().zip(&bw).enumerate() {
            if bone.display.hidden {
                continue;
            }
            let w = mat4_mul(&parent, m);
            let parent_world = match usize::try_from(bone.parent_index).ok().and_then(|p| bw.get(p)) {
                Some(pm) => mat4_mul(&parent, pm),
                None => parent,
            };
            let len = if bone.length > 1e-9 { bone.length } else { bw_core::placement::BONE_STUB_LENGTH };
            let head = mat4_transform_point(&w, [0.0; 3]);
            let tail = mat4_transform_point(&w, [0.0, len, 0.0]);
            let f = |p: [f64; 3]| Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32);
            out.push(BoneSegment { bone: BoneRef { skeleton: s, bone: b }, head: f(head), tail: f(tail), world: to_glam(&w), parent_world: to_glam(&parent_world), length: len as f32 });
        }
    }
    out
}
