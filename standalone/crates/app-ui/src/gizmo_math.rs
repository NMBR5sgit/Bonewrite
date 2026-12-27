//! Pure maths of the viewport transform gizmo (ADR-0074): handle geometry,
//! picking in screen space, drag → operation, operation → bone transform,
//! snapping and keyboard nudges. No egui, no GPU, no document: everything
//! here is a function of its arguments, in `f64`, so the tests can check
//! exact results.
//!
//! Spaces: a gizmo [`Frame`] is a point and three orthonormal axes in world
//! space. `World` uses the world axes, `Local` the bone's own axes and
//! `Parent` the parent's, each with its scale and shear removed. An
//! operation is always expressed in world space ([`Op`]); [`apply_to_local`]
//! converts it into the bone's local transform through the parent's full
//! world matrix, so non-uniformly scaled parents are handled exactly for
//! moves (a move along a parent axis stays on that axis) and to the nearest
//! translate-rotate-scale otherwise (the returned error says how far).

use crate::settings::HeatPalette;
use bw_math::Trs;
use glam::{DMat3, DMat4, DQuat, DVec2, DVec3};

/// Length of an axis on screen, in points (constant whatever the zoom).
pub const GIZMO_POINTS: f64 = 100.0;
/// How close, in points, the pointer must be to a line or ring to pick it.
pub const PICK_TOLERANCE: f64 = 7.0;
/// Radius, in points, of the centre handle (screen-space move, uniform scale).
pub const CENTRE_RADIUS: f64 = 9.0;
/// Scale factors never go below this: scaling through zero would mirror or
/// flatten the bone.
pub const MIN_SCALE_FACTOR: f64 = 1e-3;
/// Segments of a ring.
const RING_SEGMENTS: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Translate,
    Rotate,
    Scale,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Translate, Mode::Rotate, Mode::Scale];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Translate => "Move",
            Mode::Rotate => "Rotate",
            Mode::Scale => "Scale",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Space {
    Local,
    Parent,
    #[default]
    World,
}

impl Space {
    pub const ALL: [Space; 3] = [Space::Local, Space::Parent, Space::World];

    pub fn label(self) -> &'static str {
        match self {
            Space::Local => "Local",
            Space::Parent => "Parent",
            Space::World => "World",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pivot {
    /// The active bone's head.
    #[default]
    Head,
    /// The mean of the selected bones' heads.
    Centre,
}

impl Pivot {
    pub const ALL: [Pivot; 2] = [Pivot::Head, Pivot::Centre];

    pub fn label(self) -> &'static str {
        match self {
            Pivot::Head => "Bone head",
            Pivot::Centre => "Selection centre",
        }
    }
}

/// A part of the gizmo the pointer can grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    /// Move or scale along frame axis 0, 1 or 2.
    Axis(usize),
    /// Move in the plane whose normal is that frame axis.
    Plane(usize),
    /// The centre: move in the view plane, or scale uniformly.
    Screen,
    /// Rotate about that frame axis.
    Ring(usize),
    /// Rotate about the view direction.
    ViewRing,
    /// The active bone's tail (rest mode): move it in the view plane.
    Tail,
}

pub const AXIS_NAMES: [&str; 3] = ["X", "Y", "Z"];

impl Handle {
    pub fn label(self) -> String {
        match self {
            Handle::Axis(i) => format!("{} axis", AXIS_NAMES[i % 3]),
            Handle::Plane(i) => format!("{}{} plane", AXIS_NAMES[(i + 1) % 3], AXIS_NAMES[(i + 2) % 3]),
            Handle::Screen => "centre".into(),
            Handle::Ring(i) => format!("{} ring", AXIS_NAMES[i % 3]),
            Handle::ViewRing => "view ring".into(),
            Handle::Tail => "tail".into(),
        }
    }
}

// ---------------------------------------------------------------- rays

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub o: DVec3,
    /// Unit direction (zero for a degenerate ray).
    pub d: DVec3,
}

impl Ray {
    pub fn new(o: DVec3, d: DVec3) -> Self {
        Self { o, d: d.try_normalize().unwrap_or(DVec3::ZERO) }
    }

    pub fn at(&self, t: f64) -> DVec3 {
        self.o + self.d * t
    }
}

/// The parameter `s` of the point `p + s·a` (`a` unit) on the line that is
/// closest to the ray. `None` when the ray is (nearly) parallel to the line.
pub fn line_param(ray: &Ray, p: DVec3, a: DVec3) -> Option<f64> {
    let w0 = p - ray.o;
    let b = a.dot(ray.d);
    let (c, e) = (a.dot(w0), ray.d.dot(w0));
    let den = 1.0 - b * b;
    if den < 1e-9 || !den.is_finite() {
        return None;
    }
    Some((b * e - c) / den)
}

/// Where the ray meets the plane through `p` with normal `n`; `None` when it
/// is parallel to it or the plane is behind the ray.
pub fn ray_plane(ray: &Ray, p: DVec3, n: DVec3) -> Option<DVec3> {
    let den = n.dot(ray.d);
    if den.abs() < 1e-9 {
        return None;
    }
    let t = n.dot(p - ray.o) / den;
    (t > 0.0 && t.is_finite()).then(|| ray.at(t))
}

// ---------------------------------------------------------------- frame

/// A gizmo's position and three orthonormal axes (right-handed).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub origin: DVec3,
    pub axes: [DVec3; 3],
}

/// The columns of `m` as orthonormal axes: scale and shear removed.
pub fn orthonormal_axes(m: &DMat4) -> [DVec3; 3] {
    let x = m.x_axis.truncate().try_normalize().unwrap_or(DVec3::X);
    let y0 = m.y_axis.truncate();
    let y = (y0 - x * x.dot(y0)).try_normalize().unwrap_or_else(|| x.any_orthonormal_vector());
    [x, y, x.cross(y)]
}

impl Frame {
    pub fn world(origin: DVec3) -> Self {
        Self { origin, axes: [DVec3::X, DVec3::Y, DVec3::Z] }
    }

    /// The frame of `space` at `origin`: `bone_world` and `parent_world` are
    /// the bone's and its parent's world matrices.
    pub fn for_space(space: Space, origin: DVec3, bone_world: &DMat4, parent_world: &DMat4) -> Self {
        match space {
            Space::World => Self::world(origin),
            Space::Local => Self { origin, axes: orthonormal_axes(bone_world) },
            Space::Parent => Self { origin, axes: orthonormal_axes(parent_world) },
        }
    }
}

/// World length of the gizmo's axes: [`GIZMO_POINTS`] on screen, for a pivot
/// `depth` in front of the camera (`fov_y` radians, view `height` points).
pub fn gizmo_length(depth: f64, fov_y: f64, height: f64) -> f64 {
    2.0 * depth.max(1e-9) * (fov_y * 0.5).tan() / height.max(1.0) * GIZMO_POINTS
}

// ---------------------------------------------------------------- snapping

/// Snap increments: world distance, degrees and scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Steps {
    pub distance: f64,
    pub degrees: f64,
    pub scale: f64,
}

impl Default for Steps {
    fn default() -> Self {
        Self { distance: 0.1, degrees: 15.0, scale: 0.1 }
    }
}

/// `x` rounded to a multiple of `step` (unchanged for a non-positive step).
pub fn snap(x: f64, step: f64) -> f64 {
    if step > 0.0 && step.is_finite() { (x / step).round() * step } else { x }
}

// ---------------------------------------------------------------- operations

/// What a drag or a nudge does, in world space and about the gizmo origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    Translate(DVec3),
    /// Rotation about the unit `axis` (right-handed), radians.
    Rotate {
        axis: DVec3,
        angle: f64,
    },
    /// Scale factors along the frame's three axes.
    Scale(DVec3),
}

impl Op {
    pub fn is_identity(&self) -> bool {
        match self {
            Op::Translate(d) => *d == DVec3::ZERO,
            Op::Rotate { angle, .. } => *angle == 0.0,
            Op::Scale(f) => *f == DVec3::ONE,
        }
    }
}

/// The world matrix of `op` about the frame's origin.
pub fn delta_matrix(op: &Op, frame: &Frame) -> DMat4 {
    let about = |m: DMat4| DMat4::from_translation(frame.origin) * m * DMat4::from_translation(-frame.origin);
    match op {
        Op::Translate(d) => DMat4::from_translation(*d),
        Op::Rotate { axis, angle } => about(DMat4::from_quat(DQuat::from_axis_angle(axis.try_normalize().unwrap_or(DVec3::Y), *angle))),
        Op::Scale(f) => {
            let a = DMat3::from_cols(frame.axes[0], frame.axes[1], frame.axes[2]);
            about(DMat4::from_mat3(a * DMat3::from_diagonal(*f) * a.transpose()))
        }
    }
}

/// The new local transform of a bone that starts at `start` under a parent
/// with world matrix `parent`, after `op`. Also the largest error of the
/// translate-rotate-scale fit (nonzero only when a non-uniformly scaled,
/// rotated parent turns the operation into a shear). `None` when the parent
/// is singular or the result is not finite.
pub fn apply_to_local(op: &Op, frame: &Frame, start: &Trs, parent: &DMat4) -> Option<(Trs, f64)> {
    if op.is_identity() {
        return Some((*start, 0.0));
    }
    let inv = parent.inverse();
    let m = inv * delta_matrix(op, frame) * *parent * DMat4::from_cols_array(&start.to_mat4());
    let cols = m.to_cols_array();
    if !cols.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (t, err) = Trs::from_mat4(&cols);
    (t.t.iter().chain(&t.r).chain(&t.s).all(|v| v.is_finite())).then_some((t, err))
}

/// The operation of one keyboard nudge along frame axis `axis`, `sign` ±1:
/// one snap step (a tenth of it when `fine`).
pub fn nudge(mode: Mode, frame: &Frame, axis: usize, sign: f64, steps: &Steps, fine: bool) -> Op {
    let k = if fine { 0.1 } else { 1.0 };
    let axis = axis % 3;
    match mode {
        Mode::Translate => Op::Translate(frame.axes[axis] * (sign * steps.distance * k)),
        Mode::Rotate => Op::Rotate { axis: frame.axes[axis], angle: sign * (steps.degrees * k).to_radians() },
        Mode::Scale => {
            let mut f = DVec3::ONE;
            f[axis] = (1.0 + sign * steps.scale * k).max(MIN_SCALE_FACTOR);
            Op::Scale(f)
        }
    }
}

// ---------------------------------------------------------------- drags

#[derive(Debug, Clone, Copy, PartialEq)]
enum Anchor {
    /// Parameter along an axis.
    Param(f64),
    /// A point on the drag plane.
    Point(DVec3),
    /// Start vector of a rotation, from the origin.
    Vector(DVec3),
    /// Start distance from the origin on the view plane.
    Radius(f64),
}

/// A drag in progress: what was grabbed and where.
#[derive(Debug, Clone, PartialEq)]
pub struct Drag {
    pub mode: Mode,
    pub handle: Handle,
    pub frame: Frame,
    pub view_dir: DVec3,
    anchor: Anchor,
    prev_angle: f64,
    total_angle: f64,
}

impl Drag {
    /// Start a drag of `handle` with the pointer ray `ray`. `None` when the
    /// ray cannot be projected onto the handle (parallel to its plane or
    /// axis) or the handle does not belong to `mode`.
    pub fn begin(mode: Mode, handle: Handle, frame: Frame, view_dir: DVec3, ray: &Ray) -> Option<Drag> {
        let o = frame.origin;
        let anchor = match (mode, handle) {
            (Mode::Translate, Handle::Axis(i)) => Anchor::Param(line_param(ray, o, frame.axes[i % 3])?),
            (Mode::Scale, Handle::Axis(i)) => {
                let t = line_param(ray, o, frame.axes[i % 3])?;
                (t.abs() > 1e-9).then_some(Anchor::Param(t))?
            }
            (Mode::Translate, Handle::Plane(i)) => Anchor::Point(ray_plane(ray, o, frame.axes[i % 3])?),
            (Mode::Translate, Handle::Screen | Handle::Tail) => Anchor::Point(ray_plane(ray, o, view_dir)?),
            (Mode::Scale, Handle::Screen) => {
                let r = (ray_plane(ray, o, view_dir)? - o).length();
                (r > 1e-9).then_some(Anchor::Radius(r))?
            }
            (Mode::Rotate, Handle::Ring(i)) => Anchor::Vector(ring_vector(ray, &frame, frame.axes[i % 3])?),
            (Mode::Rotate, Handle::ViewRing) => Anchor::Vector(ring_vector(ray, &frame, view_dir)?),
            _ => return None,
        };
        Some(Drag { mode, handle, frame, view_dir, anchor, prev_angle: 0.0, total_angle: 0.0 })
    }

    /// The operation for the pointer ray `ray`, snapped to `steps` when
    /// given. `None` when the ray cannot be projected (the caller keeps the
    /// previous operation).
    pub fn update(&mut self, ray: &Ray, steps: Option<&Steps>) -> Option<Op> {
        let f = self.frame;
        let o = f.origin;
        match (self.mode, self.handle, self.anchor) {
            (Mode::Translate, Handle::Axis(i), Anchor::Param(t0)) => {
                let a = f.axes[i % 3];
                let mut s = line_param(ray, o, a)? - t0;
                if let Some(st) = steps {
                    s = snap(s, st.distance);
                }
                Some(Op::Translate(a * s))
            }
            (Mode::Translate, Handle::Plane(i), Anchor::Point(p0)) => {
                let n = f.axes[i % 3];
                let d = ray_plane(ray, o, n)? - p0;
                let (u, v) = (f.axes[(i + 1) % 3], f.axes[(i + 2) % 3]);
                Some(Op::Translate(snap_in_basis(d, u, v, steps.map(|s| s.distance))))
            }
            (Mode::Translate, Handle::Screen | Handle::Tail, Anchor::Point(p0)) => {
                let d = ray_plane(ray, o, self.view_dir)? - p0;
                let (u, v) = view_basis(self.view_dir, &f);
                Some(Op::Translate(snap_in_basis(d, u, v, steps.map(|s| s.distance))))
            }
            (Mode::Scale, Handle::Axis(i), Anchor::Param(t0)) => {
                let t1 = line_param(ray, o, f.axes[i % 3])?;
                let mut k = scale_factor(t1 / t0, steps.map(|s| s.scale));
                k = k.max(MIN_SCALE_FACTOR);
                let mut v = DVec3::ONE;
                v[i % 3] = k;
                Some(Op::Scale(v))
            }
            (Mode::Scale, Handle::Screen, Anchor::Radius(r0)) => {
                let r1 = (ray_plane(ray, o, self.view_dir)? - o).length();
                let k = scale_factor(r1 / r0, steps.map(|s| s.scale)).max(MIN_SCALE_FACTOR);
                Some(Op::Scale(DVec3::splat(k)))
            }
            (Mode::Rotate, Handle::Ring(_) | Handle::ViewRing, Anchor::Vector(v0)) => {
                let n = match self.handle {
                    Handle::Ring(i) => f.axes[i % 3],
                    _ => self.view_dir,
                };
                let v1 = ring_vector(ray, &f, n)?;
                let raw = n.dot(v0.cross(v1)).atan2(v0.dot(v1));
                let mut d = raw - self.prev_angle;
                if d > std::f64::consts::PI {
                    d -= std::f64::consts::TAU;
                } else if d < -std::f64::consts::PI {
                    d += std::f64::consts::TAU;
                }
                self.total_angle += d;
                self.prev_angle = raw;
                let angle = steps.map_or(self.total_angle, |s| snap(self.total_angle, s.degrees.to_radians()));
                Some(Op::Rotate { axis: n, angle })
            }
            _ => None,
        }
    }

    /// Text for the status bar: "Move X +0.250 Y +0.000 Z +0.000 (World)".
    pub fn readout(&self, op: &Op, space: Space) -> String {
        readout(op, &self.frame, space, &self.handle.label())
    }
}

/// Status-bar text of `op` in `frame`'s axes; `about` names the rotation
/// handle ("X ring", "view ring", "X axis" for a nudge).
pub fn readout(op: &Op, frame: &Frame, space: Space, about: &str) -> String {
    let f = frame;
    match op {
        Op::Translate(d) => {
            format!("Move X {:+.4}  Y {:+.4}  Z {:+.4}  ({}, length {:.4})", d.dot(f.axes[0]), d.dot(f.axes[1]), d.dot(f.axes[2]), space.label(), d.length())
        }
        Op::Rotate { angle, .. } => format!("Rotate {:+.2}° about {about} ({})", angle.to_degrees(), space.label()),
        Op::Scale(k) => format!("Scale X ×{:.3}  Y ×{:.3}  Z ×{:.3}  ({})", k.x, k.y, k.z, space.label()),
    }
}

fn ring_vector(ray: &Ray, frame: &Frame, normal: DVec3) -> Option<DVec3> {
    let v = ray_plane(ray, frame.origin, normal)? - frame.origin;
    (v.length() > 1e-9).then_some(v)
}

fn scale_factor(k: f64, step: Option<f64>) -> f64 {
    match step {
        Some(s) if s > 0.0 => snap(k, s).max(s),
        _ => k,
    }
}

/// Two perpendicular unit vectors in the view plane, the first as close to
/// the frame's X axis as the plane allows (stable between frames).
fn view_basis(view_dir: DVec3, frame: &Frame) -> (DVec3, DVec3) {
    let u = (frame.axes[0] - view_dir * view_dir.dot(frame.axes[0])).try_normalize().unwrap_or_else(|| view_dir.any_orthonormal_vector());
    (u, view_dir.cross(u).normalize_or_zero())
}

fn snap_in_basis(d: DVec3, u: DVec3, v: DVec3, step: Option<f64>) -> DVec3 {
    match step {
        Some(s) => u * snap(d.dot(u), s) + v * snap(d.dot(v), s),
        None => d,
    }
}

// ---------------------------------------------------------------- geometry

/// The camera as the gizmo needs it, in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub right: DVec3,
    pub up: DVec3,
    /// Unit vector the camera looks along.
    pub dir: DVec3,
}

const TRANSLATE_PLANE: (f64, f64) = (0.3, 0.6);
const ROTATE_RADIUS: f64 = 0.8;
const VIEW_RING_RADIUS: f64 = 1.0;

fn plane_corners(f: &Frame, len: f64, i: usize) -> [DVec3; 4] {
    let (u, v) = (f.axes[(i + 1) % 3], f.axes[(i + 2) % 3]);
    let (a, b) = (TRANSLATE_PLANE.0 * len, TRANSLATE_PLANE.1 * len);
    [f.origin + u * a + v * a, f.origin + u * b + v * a, f.origin + u * b + v * b, f.origin + u * a + v * b]
}

/// Two perpendicular unit vectors spanning the plane of a ring about `axis`:
/// frame axes when it is one of them, so rings are the same shape in every
/// space.
fn ring_basis(f: &Frame, ring: Handle, view: &View) -> (DVec3, DVec3, DVec3) {
    match ring {
        Handle::Ring(i) => (f.axes[(i + 1) % 3], f.axes[(i + 2) % 3], f.axes[i % 3]),
        _ => (view.right, view.up, view.dir),
    }
}

fn ring_point(f: &Frame, r: f64, basis: (DVec3, DVec3, DVec3), k: usize) -> DVec3 {
    let a = std::f64::consts::TAU * k as f64 / RING_SEGMENTS as f64;
    f.origin + (basis.0 * a.cos() + basis.1 * a.sin()) * r
}

type Project<'a> = &'a dyn Fn(DVec3) -> Option<DVec2>;

fn segment_distance(project: Project<'_>, a: DVec3, b: DVec3, p: DVec2) -> Option<f64> {
    let (a, b) = (project(a)?, project(b)?);
    let ab = b - a;
    let t = if ab.length_squared() > 0.0 { ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0) } else { 0.0 };
    Some((a + ab * t).distance(p))
}

fn inside_quad(project: Project<'_>, q: &[DVec3; 4], p: DVec2) -> bool {
    let Some(c) = q.iter().map(|v| project(*v)).collect::<Option<Vec<_>>>() else { return false };
    let side = |a: DVec2, b: DVec2| (b - a).perp_dot(p - a);
    let s: Vec<f64> = (0..4).map(|k| side(c[k], c[(k + 1) % 4])).collect();
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

/// The handle under `cursor` (points, same space as `project`'s output), or
/// `None`. Priority: the centre, then the nearest axis or ring within
/// [`PICK_TOLERANCE`], then a plane square.
pub fn pick(mode: Mode, frame: &Frame, len: f64, view: &View, project: Project<'_>, cursor: DVec2) -> Option<Handle> {
    let o = frame.origin;
    match mode {
        Mode::Translate | Mode::Scale => {
            if project(o).is_some_and(|c| c.distance(cursor) <= CENTRE_RADIUS) {
                return Some(Handle::Screen);
            }
            let best = (0..3)
                .filter_map(|i| segment_distance(project, o, o + frame.axes[i] * len, cursor).map(|d| (d, i)))
                .filter(|(d, _)| *d <= PICK_TOLERANCE)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, i)) = best {
                return Some(Handle::Axis(i));
            }
            if mode == Mode::Translate {
                return (0..3).find(|&i| inside_quad(project, &plane_corners(frame, len, i), cursor)).map(Handle::Plane);
            }
            None
        }
        Mode::Rotate => {
            let rings = [(Handle::Ring(0), 0.0), (Handle::Ring(1), 0.0), (Handle::Ring(2), 0.0), (Handle::ViewRing, 1.0)];
            rings
                .iter()
                .filter_map(|&(h, bias)| {
                    let r = if h == Handle::ViewRing { VIEW_RING_RADIUS } else { ROTATE_RADIUS } * len;
                    let basis = ring_basis(frame, h, view);
                    let d = (0..RING_SEGMENTS)
                        .filter_map(|k| segment_distance(project, ring_point(frame, r, basis, k), ring_point(frame, r, basis, k + 1), cursor))
                        .min_by(f64::total_cmp)?;
                    Some((d + bias, h))
                })
                .filter(|(d, _)| *d <= PICK_TOLERANCE)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, h)| h)
        }
    }
}

/// True when `cursor` is within [`PICK_TOLERANCE`] + the handle's size of the
/// projected `point` (the tail handle).
pub fn near_point(project: Project<'_>, point: DVec3, cursor: DVec2) -> bool {
    project(point).is_some_and(|p| p.distance(cursor) <= CENTRE_RADIUS)
}

// ---------------------------------------------------------------- drawing

/// How the gizmo is coloured and weighted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    /// The colour palette setting: the colour-blind-safe one uses the
    /// Okabe-Ito vermillion / yellow / blue.
    pub palette: HeatPalette,
    /// Thicker lines (high-contrast theme).
    pub bold: bool,
}

/// Axis colours (X, Y, Z); letters on the axes carry the same information.
pub fn axis_color(palette: HeatPalette, i: usize) -> [f32; 4] {
    match (palette, i % 3) {
        (HeatPalette::Classic, 0) => [0.95, 0.25, 0.25, 1.0],
        (HeatPalette::Classic, 1) => [0.35, 0.85, 0.3, 1.0],
        (HeatPalette::Classic, _) => [0.3, 0.5, 1.0, 1.0],
        (HeatPalette::ColorblindSafe, 0) => [0.835, 0.369, 0.0, 1.0],
        (HeatPalette::ColorblindSafe, 1) => [0.94, 0.894, 0.259, 1.0],
        (HeatPalette::ColorblindSafe, _) => [0.0, 0.447, 0.698, 1.0],
    }
}

/// Colour of the hovered or dragged handle.
pub fn hover_color(palette: HeatPalette) -> [f32; 4] {
    match palette {
        HeatPalette::Classic => [1.0, 0.92, 0.2, 1.0],
        HeatPalette::ColorblindSafe => [1.0, 1.0, 1.0, 1.0],
    }
}

const NEUTRAL: [f32; 4] = [0.9, 0.9, 0.9, 1.0];

/// One line of the gizmo, in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seg {
    pub a: DVec3,
    pub b: DVec3,
    pub color: [f32; 4],
}

/// The strokes of the letters X, Y and Z, in a [-1, 1] square (x right, y up).
pub fn glyph(i: usize) -> &'static [([f64; 2], [f64; 2])] {
    match i % 3 {
        0 => &[([-1.0, -1.0], [1.0, 1.0]), ([-1.0, 1.0], [1.0, -1.0])],
        1 => &[([-1.0, 1.0], [0.0, 0.0]), ([1.0, 1.0], [0.0, 0.0]), ([0.0, 0.0], [0.0, -1.0])],
        _ => &[([-1.0, 1.0], [1.0, 1.0]), ([1.0, 1.0], [-1.0, -1.0]), ([-1.0, -1.0], [1.0, -1.0])],
    }
}

struct Painter<'a> {
    out: Vec<Seg>,
    view: &'a View,
    /// World size of one point.
    px: f64,
    bold: bool,
}

impl Painter<'_> {
    /// A line, repeated at sub-point offsets when `heavy` so it reads thicker
    /// (overlay lines are one pixel wide).
    fn line(&mut self, a: DVec3, b: DVec3, color: [f32; 4], heavy: bool) {
        let offsets: &[(f64, f64)] = if heavy || self.bold { &[(0.0, 0.0), (0.6, 0.0), (-0.6, 0.0), (0.0, 0.6), (0.0, -0.6)] } else { &[(0.0, 0.0)] };
        for (x, y) in offsets {
            let d = (self.view.right * *x + self.view.up * *y) * self.px;
            self.out.push(Seg { a: a + d, b: b + d, color });
        }
    }

    fn polygon(&mut self, pts: &[DVec3], color: [f32; 4], heavy: bool) {
        for k in 0..pts.len() {
            self.line(pts[k], pts[(k + 1) % pts.len()], color, heavy);
        }
    }

    fn letter(&mut self, i: usize, at: DVec3, size: f64, color: [f32; 4], heavy: bool) {
        let p = |g: [f64; 2]| at + (self.view.right * g[0] + self.view.up * g[1]) * size;
        for (a, b) in glyph(i) {
            self.line(p(*a), p(*b), color, heavy);
        }
    }

    fn cube(&mut self, c: DVec3, axes: &[DVec3; 3], h: f64, color: [f32; 4], heavy: bool) {
        let v = |i: usize| {
            c + axes[0] * (if i & 1 == 0 { -h } else { h }) + axes[1] * (if i & 2 == 0 { -h } else { h }) + axes[2] * (if i & 4 == 0 { -h } else { h })
        };
        for i in 0..8 {
            for bit in [1, 2, 4] {
                if i & bit == 0 {
                    self.line(v(i), v(i | bit), color, heavy);
                }
            }
        }
    }
}

/// Every line of the gizmo for `mode`. `hover` is drawn in the highlight
/// colour and heavier; while a handle is `active` only that handle is drawn.
pub fn lines(mode: Mode, frame: &Frame, len: f64, view: &View, style: Style, hover: Option<Handle>, active: Option<Handle>) -> Vec<Seg> {
    let mut p = Painter { out: Vec::new(), view, px: len / GIZMO_POINTS, bold: style.bold };
    let o = frame.origin;
    let shown = |h: Handle| active.is_none_or(|a| a == h);
    let lit = |h: Handle| hover == Some(h) || active == Some(h);
    let color = |h: Handle, base: [f32; 4]| if lit(h) { hover_color(style.palette) } else { base };
    match mode {
        Mode::Translate | Mode::Scale => {
            for i in 0..3 {
                let h = Handle::Axis(i);
                if !shown(h) {
                    continue;
                }
                let c = color(h, axis_color(style.palette, i));
                let a = frame.axes[i];
                let heavy = lit(h);
                let (u, v) = (frame.axes[(i + 1) % 3], frame.axes[(i + 2) % 3]);
                if mode == Mode::Translate {
                    let tip = o + a * len;
                    p.line(o, tip, c, heavy);
                    let base = o + a * (0.82 * len);
                    let r = 0.06 * len;
                    let ring = [base + u * r, base + v * r, base - u * r, base - v * r];
                    for q in ring {
                        p.line(tip, q, c, heavy);
                    }
                    p.polygon(&ring, c, heavy);
                } else {
                    p.line(o, o + a * (0.9 * len), c, heavy);
                    p.cube(o + a * (0.95 * len), &frame.axes, 0.05 * len, c, heavy);
                }
                p.letter(i, o + a * (1.22 * len), 0.07 * len, c, heavy);
            }
            let h = Handle::Screen;
            if shown(h) {
                let c = color(h, NEUTRAL);
                if mode == Mode::Translate {
                    let r = 0.06 * len;
                    p.polygon(&[o + view.right * r, o + view.up * r, o - view.right * r, o - view.up * r], c, lit(h));
                } else {
                    p.cube(o, &frame.axes, 0.07 * len, c, lit(h));
                }
            }
            if mode == Mode::Translate {
                for i in 0..3 {
                    let h = Handle::Plane(i);
                    if shown(h) {
                        p.polygon(&plane_corners(frame, len, i), color(h, axis_color(style.palette, i)), lit(h));
                    }
                }
            }
        }
        Mode::Rotate => {
            let rings = [Handle::Ring(0), Handle::Ring(1), Handle::Ring(2), Handle::ViewRing];
            for h in rings.into_iter().filter(|h| shown(*h)) {
                let (r, base) = match h {
                    Handle::Ring(i) => (ROTATE_RADIUS * len, axis_color(style.palette, i)),
                    _ => (VIEW_RING_RADIUS * len, NEUTRAL),
                };
                let basis = ring_basis(frame, h, view);
                let c = color(h, base);
                for k in 0..RING_SEGMENTS {
                    p.line(ring_point(frame, r, basis, k), ring_point(frame, r, basis, k + 1), c, lit(h));
                }
                if let Handle::Ring(i) = h {
                    p.letter(i, o + frame.axes[(i + 1) % 3] * (1.12 * r), 0.07 * len, c, lit(h));
                }
            }
        }
    }
    p.out
}

/// A small diamond marking the tail handle (rest mode).
pub fn tail_marker(tail: DVec3, len: f64, view: &View, style: Style, lit: bool) -> Vec<Seg> {
    let mut p = Painter { out: Vec::new(), view, px: len / GIZMO_POINTS, bold: style.bold };
    let r = 0.05 * len;
    let c = if lit { hover_color(style.palette) } else { NEUTRAL };
    p.polygon(&[tail + view.right * r, tail + view.up * r, tail - view.right * r, tail - view.up * r], c, lit);
    p.out
}
