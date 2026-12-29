//! Mechanical and vehicle rigging helpers (spec A6.2.1 pillar 3, A6.4.2).
//!
//! Wheels that roll from travel, meshing gears, piston look-at pairs,
//! suspension sliders, hinge axis locks and procedural repetition. Every
//! tool reads the scene and returns a [`ToolOutput`] with one `Batch`
//! built only from existing commands, so each is one undo step. Nothing
//! mutates the caller's scene.
//!
//! Directions are skeleton space (canonical +Y up). Channel values follow
//! the IR: rotations are XYZ Euler radians relative to rest, translations
//! are metres in the parent frame.
//!
//! # Sign conventions
//!
//! * **Wheel.** A wheel of radius `r` whose axle is the world direction
//!   `a`, rolling on a ground with up direction `u`, moving in direction
//!   `f`, turns with angular velocity `ω = (|v| / r) · a·sgn` such that its
//!   contact point stays at rest: `v = r · (ω × u)`, so the wheel rolls
//!   forward when `f ∥ a × u`. The driver ratio is `sgn / r` with
//!   `sgn = sign(f · (a × u))`: positive when `a × u` points along the
//!   travel channel's direction. Example: axle +X, up +Y, travel +Z gives
//!   `+1/r` (`X × Y = Z`); axle −X gives `−1/r`.
//! * **Gear.** `θ_driven · a_driven = −(Z_driver / Z_driven) · θ_driver · a_driver`
//!   for meshing (external) gears, `+` for a belt or chain. The ratio's sign
//!   also accounts for the two bones' local axes pointing opposite ways.

use std::collections::BTreeMap;

use bw_ir::{BoneKey, BoneRole, Channel, ConstraintKind, DriverSource, IrAttribute, IrBone, IrConstraint, IrScene, IrSkeleton, JointLimits, Range, SkeletonId, Target};
use bw_math::{IDENTITY, Mat4, Trs, Vec3, add, cross, dot, length, mat4_inverse, mat4_mul, normalize, scale, sub};

use crate::command::{BoneProps, Cmd, CmdError};
use crate::ops;
use crate::rig_tools::ToolOutput;

/// Extension key marking a repeated copy (see [`repeat_along`]).
pub const REPEAT_KEY: &str = "bonewrite:repeat";

fn e(code: &'static str, message: impl Into<String>) -> CmdError {
    CmdError { code, message: message.into() }
}

fn unit_axis(i: usize) -> Vec3 {
    let mut v = [0.0; 3];
    v[i] = 1.0;
    v
}

/// Unit direction of `v` carried through the linear part of `m`.
fn dir_through(m: &Mat4, v: Vec3) -> Result<Vec3, CmdError> {
    let w = [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]];
    normalize(w).ok_or_else(|| e("TOOL_ARG_INVALID", "degenerate axis or bone frame"))
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn translation(p: Vec3) -> Mat4 {
    Trs { t: p, ..Trs::IDENTITY }.to_mat4()
}

fn finite3(v: Vec3) -> bool {
    v.iter().all(|c| c.is_finite())
}

fn rotate_index(ch: Channel) -> Option<usize> {
    (3..6).contains(&(ch as usize)).then(|| ch as usize - 3)
}

fn translate_index(ch: Channel) -> Option<usize> {
    ((ch as usize) < 3).then_some(ch as usize)
}

fn check_range(r: &Range) -> Result<(), CmdError> {
    if r.min.is_finite() && r.max.is_finite() && r.min <= r.max { Ok(()) } else { Err(e("TOOL_ARG_INVALID", format!("range [{}, {}] is not a finite min <= max", r.min, r.max))) }
}

/// Skeleton-only working copy; the recorded commands are exactly the ones
/// applied to it, in order.
struct Work {
    scene: IrScene,
    id: SkeletonId,
    cmds: Vec<Cmd>,
    created: Vec<u32>,
    notes: Vec<String>,
}

impl Work {
    fn new(orig: &IrScene, id: SkeletonId) -> Result<Self, CmdError> {
        let sk = orig.skeleton(id).ok_or_else(|| e("SKELETON_MISSING", format!("skeleton {id}")))?.clone();
        let scene = IrScene { skeletons: vec![sk], rig: orig.rig.clone(), ..Default::default() };
        Ok(Self { scene, id, cmds: Vec::new(), created: Vec::new(), notes: Vec::new() })
    }

    fn sk(&self) -> &IrSkeleton {
        &self.scene.skeletons[0]
    }

    fn index(&self, bone: u32) -> Result<usize, CmdError> {
        self.sk().index_of(bone).ok_or_else(|| e("BONE_MISSING", format!("bone {bone}")))
    }

    fn bone(&self, bone: u32) -> Result<&IrBone, CmdError> {
        Ok(&self.sk().bones[self.index(bone)?])
    }

    fn rest_world(&self, bone: u32) -> Result<Mat4, CmdError> {
        let i = self.index(bone)?;
        Ok(self.sk().world_rest_matrices()[i])
    }

    fn parent_rest_world(&self, bone: u32) -> Result<Mat4, CmdError> {
        let i = self.index(bone)?;
        Ok(usize::try_from(self.sk().bones[i].parent_index).map_or(IDENTITY, |p| self.sk().world_rest_matrices()[p]))
    }

    fn key(&self, bone: u32) -> BoneKey {
        BoneKey { skeleton: self.id, bone }
    }

    fn push(&mut self, c: Cmd) -> Result<(), CmdError> {
        c.clone().apply(&mut self.scene)?;
        self.cmds.push(c);
        Ok(())
    }

    fn note(&mut self, n: impl Into<String>) {
        let n = n.into();
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    fn set_props(&mut self, bone: u32, f: impl FnOnce(&mut BoneProps)) -> Result<(), CmdError> {
        let old = BoneProps::of(self.bone(bone)?);
        let mut p = old.clone();
        f(&mut p);
        if p == old {
            return Ok(());
        }
        self.push(Cmd::SetBoneProps { skeleton: self.id, bone_id: bone, props: p })
    }

    /// Tag a bone with `role` unless the user already gave it one.
    fn tag_role(&mut self, bone: u32, role: BoneRole) -> Result<(), CmdError> {
        if self.bone(bone)?.role == BoneRole::Free {
            self.set_props(bone, |p| p.role = role)?;
        }
        Ok(())
    }

    fn unique_constraint_name(&self, base: &str) -> String {
        let taken = |n: &str| self.scene.rig.constraints.iter().any(|c| c.name == n);
        if !taken(base) {
            return base.to_string();
        }
        (2u32..).map(|n| format!("{base}_{n}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_string())
    }

    fn add_constraint(&mut self, owner: u32, suffix: &str, kind: ConstraintKind) -> Result<u32, CmdError> {
        let id = self.scene.rig.next_constraint_id();
        let name = self.unique_constraint_name(&format!("{}_{suffix}", self.bone(owner)?.name));
        let c = IrConstraint { id, name, owner: self.key(owner), enabled: true, influence: 1.0, kind, properties: BTreeMap::new() };
        self.push(Cmd::AddConstraint { constraint: c, index: None })?;
        Ok(id)
    }

    fn finish(self, label: &str) -> ToolOutput {
        ToolOutput { cmd: Cmd::Batch { label: label.into(), cmds: self.cmds }, created: self.created, notes: self.notes }
    }
}

/// Where a wheel reads how far the vehicle has travelled.
#[derive(Debug, Clone, PartialEq)]
pub enum TravelSource {
    /// A translation channel of a bone of the same skeleton (the vehicle
    /// body or a root/control bone). The channel's direction is the parent
    /// frame axis of that bone, carried to skeleton space at rest.
    Bone { bone: u32, channel: Channel },
    /// A rig attribute holding the travelled distance in metres along the
    /// wheel's rolling direction (`axle × up`). Created when missing.
    Attribute { name: String },
}

/// Make `wheel` roll without slipping as the vehicle travels.
///
/// Adds a `Driver` on the wheel: `spin_axis` (a rotate channel of the wheel,
/// about its local axle) `= distance · sgn / radius`. One radius of travel
/// is one radian; see the module docs for the sign. `up` is the ground
/// normal in skeleton space (usually `[0, 1, 0]`).
///
/// Errors when the axle is not perpendicular enough to the travel
/// direction (`WHEEL_AXES_INCOMPATIBLE`); a mild skew is applied as-is and
/// reported in the notes.
pub fn wheel_from_travel(scene: &IrScene, skeleton: SkeletonId, wheel: u32, travel: &TravelSource, radius: f64, spin_axis: Channel, up: Vec3) -> Result<ToolOutput, CmdError> {
    if !(radius.is_finite() && radius > 0.0) {
        return Err(e("TOOL_ARG_INVALID", format!("wheel radius {radius} must be positive")));
    }
    let axis_i = rotate_index(spin_axis).ok_or_else(|| e("TOOL_ARG_INVALID", format!("{spin_axis:?} is not a rotation channel")))?;
    let up = normalize(up).filter(|u| finite3(*u)).ok_or_else(|| e("TOOL_ARG_INVALID", "up must be a non-zero finite vector"))?;
    let mut w = Work::new(scene, skeleton)?;
    let axle = dir_through(&w.rest_world(wheel)?, unit_axis(axis_i))?;
    let rolling = normalize(cross(axle, up)).ok_or_else(|| e("WHEEL_AXES_INCOMPATIBLE", "the axle is parallel to up"))?;
    let (source, forward) = match travel {
        TravelSource::Bone { bone, channel } => {
            if *bone == wheel {
                return Err(e("TOOL_ARG_INVALID", "a wheel cannot be driven by its own travel"));
            }
            let ti = translate_index(*channel).ok_or_else(|| e("TOOL_ARG_INVALID", format!("{channel:?} is not a translation channel")))?;
            w.index(*bone)?;
            let f = dir_through(&w.parent_rest_world(*bone)?, unit_axis(ti))?;
            (DriverSource::Bone { skeleton, bone: *bone, channel: *channel }, f)
        }
        TravelSource::Attribute { name } => {
            if scene.rig.attribute(name).is_none() {
                w.push(Cmd::SetAttribute { name: name.clone(), attribute: Some(IrAttribute { name: name.clone(), value: 0.0, default: 0.0, range: None }), index: None })?;
                w.note(format!("created attribute '{name}' (metres travelled along the rolling direction)"));
            }
            (DriverSource::Attribute { name: name.clone() }, rolling)
        }
    };
    let s = dot(forward, rolling);
    if s.abs() < 0.5 {
        return Err(e("WHEEL_AXES_INCOMPATIBLE", format!("travel direction is not perpendicular to the axle of bone {wheel} (alignment {s:.3})")));
    }
    if s.abs() < 1.0 - 1e-3 {
        w.note(format!("travel direction is {:.1}° off the wheel's rolling direction; rolling uses the sign only", s.abs().acos().to_degrees()));
    }
    let ratio = s.signum() / radius;
    w.add_constraint(wheel, "roll", ConstraintKind::Driver { source, channel: spin_axis, ratio, offset: 0.0, clamp: None })?;
    w.tag_role(wheel, BoneRole::Wheel)?;
    Ok(w.finish("wheel_from_travel"))
}

/// How two gears are coupled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GearMesh {
    /// Teeth mesh: the gears counter-rotate.
    Meshing,
    /// Belt or chain: both turn the same way.
    SameDirection,
}

/// Teeth, shaft and coupling of a gear pair for [`gear_coupled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GearSpec {
    pub teeth_driver: u32,
    pub teeth_driven: u32,
    /// Rotate channel of both shafts.
    pub axis: Channel,
    pub mesh: GearMesh,
}

/// Meshing gears: [`gear_coupled`] with [`GearMesh::Meshing`].
pub fn gear(scene: &IrScene, skeleton: SkeletonId, driver_bone: u32, driven_bone: u32, teeth_driver: u32, teeth_driven: u32, axis: Channel) -> Result<ToolOutput, CmdError> {
    gear_coupled(scene, skeleton, driver_bone, driven_bone, GearSpec { teeth_driver, teeth_driven, axis, mesh: GearMesh::Meshing })
}

/// Belt or chain drive: [`gear_coupled`] with [`GearMesh::SameDirection`].
pub fn belt(scene: &IrScene, skeleton: SkeletonId, driver_bone: u32, driven_bone: u32, teeth_driver: u32, teeth_driven: u32, axis: Channel) -> Result<ToolOutput, CmdError> {
    gear_coupled(scene, skeleton, driver_bone, driven_bone, GearSpec { teeth_driver, teeth_driven, axis, mesh: GearMesh::SameDirection })
}

/// Couple `driven_bone` to `driver_bone` with a gear ratio. `axis` is the
/// rotate channel of both bones about their shafts; the shafts must be
/// parallel in the rest pose (either way round: the sign is corrected from
/// the actual axes). Driven turns `∓ teeth_driver / teeth_driven` times the
/// driver's angle.
pub fn gear_coupled(scene: &IrScene, skeleton: SkeletonId, driver_bone: u32, driven_bone: u32, spec: GearSpec) -> Result<ToolOutput, CmdError> {
    let GearSpec { teeth_driver, teeth_driven, axis, mesh } = spec;
    if teeth_driver == 0 || teeth_driven == 0 {
        return Err(e("TOOL_ARG_INVALID", "tooth counts must be at least 1"));
    }
    if driver_bone == driven_bone {
        return Err(e("TOOL_ARG_INVALID", "a gear cannot drive itself"));
    }
    let i = rotate_index(axis).ok_or_else(|| e("TOOL_ARG_INVALID", format!("{axis:?} is not a rotation channel")))?;
    let mut w = Work::new(scene, skeleton)?;
    let a1 = dir_through(&w.rest_world(driver_bone)?, unit_axis(i))?;
    let a2 = dir_through(&w.rest_world(driven_bone)?, unit_axis(i))?;
    let d = dot(a1, a2);
    if d.abs() < 0.99 {
        return Err(e("GEAR_AXES_NOT_PARALLEL", format!("the shafts of bones {driver_bone} and {driven_bone} are not parallel (|cos| = {:.3})", d.abs())));
    }
    let mesh_sign = match mesh {
        GearMesh::Meshing => -1.0,
        GearMesh::SameDirection => 1.0,
    };
    let ratio = mesh_sign * d.signum() * f64::from(teeth_driver) / f64::from(teeth_driven);
    if d.abs() < 1.0 - 1e-3 {
        w.note("the shafts are slightly skewed; the ratio uses the sign of their alignment only");
    }
    let source = DriverSource::Bone { skeleton, bone: driver_bone, channel: axis };
    w.add_constraint(driven_bone, "gear", ConstraintKind::Driver { source, channel: axis, ratio, offset: 0.0, clamp: None })?;
    Ok(w.finish("gear"))
}

/// Classic piston look-at: `cylinder_bone` aims its +Y at the head of
/// `rod_bone` and `rod_bone` aims its +Y back at the head of
/// `cylinder_bone`, so both stay on the line between the two anchors
/// whatever their parents do. Both share the world-up reference so their
/// roll stays consistent. Bone lengths are not changed.
///
/// Each bone should be parented to the part it is attached to (cylinder to
/// the lower body, rod to the upper body) and its head be the anchor pivot.
pub fn piston(scene: &IrScene, skeleton: SkeletonId, cylinder_bone: u32, rod_bone: u32) -> Result<ToolOutput, CmdError> {
    if cylinder_bone == rod_bone {
        return Err(e("TOOL_ARG_INVALID", "cylinder and rod must be different bones"));
    }
    let mut w = Work::new(scene, skeleton)?;
    let (wc, wr) = (w.rest_world(cylinder_bone)?, w.rest_world(rod_bone)?);
    let span = sub(head_of(&wr), head_of(&wc));
    if length(span) < 1e-9 {
        return Err(e("PISTON_ANCHORS_COINCIDE", "the cylinder and rod anchors are at the same point"));
    }
    let skel_inv = mat4_inverse(&ops::skeleton_world(scene, skeleton)).unwrap_or(IDENTITY);
    let world_up = dir_through(&skel_inv, [0.0, 1.0, 0.0])?;
    let pairs = [(cylinder_bone, wc, rod_bone, span), (rod_bone, wr, cylinder_bone, scale(span, -1.0))];
    for (owner, ow, target, want) in pairs {
        let aim_now = dir_through(&ow, [0.0, 1.0, 0.0])?;
        let off = dot(aim_now, normalize(want).unwrap_or(aim_now)).clamp(-1.0, 1.0).acos();
        if off > 1e-3 {
            let name = w.bone(owner)?.name.clone();
            w.note(format!("bone '{name}' points {:.1}° away from its anchor at rest; the constraint re-aims it", off.to_degrees()));
        }
        // Up axis: the bone-local direction of world up, so the roll does
        // not jump at rest. Vertical pistons fall back to local +Z (the
        // solver then aims without a roll reference).
        let inv_rot = dir_through(&mat4_inverse(&ow).unwrap_or(IDENTITY), world_up)?;
        let flat = [inv_rot[0], 0.0, inv_rot[2]];
        let up_axis = normalize(flat).filter(|_| length(flat) > 1e-6).unwrap_or([0.0, 0.0, 1.0]);
        w.add_constraint(owner, "aim", ConstraintKind::Aim { target: Target::Bone { skeleton, bone: target }, aim_axis: [0.0, 1.0, 0.0], up_axis, up_target: None })?;
        w.tag_role(owner, BoneRole::Piston)?;
    }
    Ok(w.finish("piston"))
}

/// A bone that slides along `axis` (parent-frame direction) within
/// `travel` metres of its rest position, other motion locked.
///
/// With `attribute`, the displacement along the axis is also driven by that
/// rig attribute (created with `travel` as its range when missing), clamped
/// to `travel`: one driver per axis component, then the slider constraint.
pub fn suspension(scene: &IrScene, skeleton: SkeletonId, bone: u32, axis: Vec3, travel: Range, attribute: Option<&str>) -> Result<ToolOutput, CmdError> {
    check_range(&travel)?;
    let axis = normalize(axis).filter(|a| finite3(*a)).ok_or_else(|| e("TOOL_ARG_INVALID", "suspension axis must be a non-zero finite vector"))?;
    let mut w = Work::new(scene, skeleton)?;
    w.index(bone)?;
    if let Some(name) = attribute {
        match scene.rig.attribute(name) {
            None => {
                let value = travel.clamp(0.0);
                w.push(Cmd::SetAttribute { name: name.into(), attribute: Some(IrAttribute { name: name.into(), value, default: value, range: Some(travel) }), index: None })?;
                w.note(format!("created attribute '{name}' (displacement in metres along the axis, range {}..{})", travel.min, travel.max));
            }
            Some(a) if a.range != Some(travel) => w.note(format!("attribute '{name}' already exists with its own range; the driver clamps to {}..{}", travel.min, travel.max)),
            Some(_) => {}
        }
        for (i, ch) in [Channel::TranslateX, Channel::TranslateY, Channel::TranslateZ].into_iter().enumerate() {
            if axis[i].abs() < 1e-9 {
                continue;
            }
            let (lo, hi) = (travel.min * axis[i], travel.max * axis[i]);
            let clamp = Some(Range { min: lo.min(hi), max: lo.max(hi) });
            w.add_constraint(bone, "suspension_drive", ConstraintKind::Driver { source: DriverSource::Attribute { name: name.into() }, channel: ch, ratio: axis[i], offset: 0.0, clamp })?;
        }
    }
    if travel.min > 0.0 || travel.max < 0.0 {
        w.note("the rest position lies outside the travel range; the bone will be pushed to the nearest limit");
    }
    w.add_constraint(bone, "suspension", ConstraintKind::Slider { axis, limits: Some(travel), spring: None, damping: None })?;
    Ok(w.finish("suspension"))
}

/// Hinge / revolute joint: only rotation about bone-local `axis`, within
/// `limits` radians of rest. Also mirrors the limits into the bone's
/// `limits` property and tags a free bone with the hinge role.
pub fn hinge(scene: &IrScene, skeleton: SkeletonId, bone: u32, axis: Vec3, limits: Option<Range>) -> Result<ToolOutput, CmdError> {
    if let Some(r) = &limits {
        check_range(r)?;
    }
    let axis = normalize(axis).filter(|a| finite3(*a)).ok_or_else(|| e("TOOL_ARG_INVALID", "hinge axis must be a non-zero finite vector"))?;
    let mut w = Work::new(scene, skeleton)?;
    w.index(bone)?;
    w.add_constraint(bone, "hinge", ConstraintKind::Hinge { axis, limits, spring: None, damping: None })?;
    if let Some(r) = limits {
        w.set_props(bone, |p| p.limits = Some(JointLimits { lower: r.min, upper: r.max }))?;
    }
    w.tag_role(bone, BoneRole::Hinge)?;
    Ok(w.finish("hinge"))
}

/// Constraint targets inside a repeated subtree map to the copy; points and
/// paths shift with the copy.
struct Remap<'a> {
    skeleton: SkeletonId,
    map: &'a BTreeMap<u32, u32>,
    shift: Vec3,
}

impl Remap<'_> {
    fn target(&self, t: Target, outside: &mut bool) -> Target {
        match t {
            Target::Bone { skeleton, bone } if skeleton == self.skeleton => match self.map.get(&bone) {
                Some(&b) => Target::Bone { skeleton, bone: b },
                None => t,
            },
            Target::Point { position } => Target::Point { position: add(position, self.shift) },
            Target::Node { .. } => {
                *outside = true;
                t
            }
            Target::Bone { .. } => t,
        }
    }

    fn kind(&self, kind: &mut ConstraintKind, outside: &mut bool) {
        match kind {
            ConstraintKind::TwoBoneIk { target, pole } => {
                *target = self.target(*target, outside);
                *pole = pole.map(|p| self.target(p, outside));
            }
            ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } | ConstraintKind::Distance { target, .. } => *target = self.target(*target, outside),
            ConstraintKind::EyeLookAt { target, .. } => *target = self.target(*target, outside),
            ConstraintKind::Aim { target, up_target, .. } => {
                *target = self.target(*target, outside);
                *up_target = up_target.map(|u| self.target(u, outside));
            }
            ConstraintKind::CopyTransform { source, .. } => *source = self.target(*source, outside),
            ConstraintKind::Path { points, .. } => {
                for p in points.iter_mut() {
                    *p = add(*p, self.shift);
                }
            }
            ConstraintKind::Driver { source: DriverSource::Bone { skeleton, bone, .. }, .. } => {
                if *skeleton == self.skeleton
                    && let Some(&b) = self.map.get(bone)
                {
                    *bone = b;
                }
            }
            ConstraintKind::ChildOf { spaces, .. } => {
                for s in spaces.iter_mut() {
                    let inside = matches!(*s, Target::Bone { skeleton, bone } if skeleton == self.skeleton && self.map.contains_key(&bone));
                    *s = self.target(*s, outside);
                    // A space outside the subtree keeps its captured offset
                    // while the owner moved: the copy would jump when enabled.
                    *outside |= !inside && matches!(s, Target::Bone { .. });
                }
            }
            ConstraintKind::LimitRotation { .. }
            | ConstraintKind::Hinge { .. }
            | ConstraintKind::Ball { .. }
            | ConstraintKind::Slider { .. }
            | ConstraintKind::Fixed
            | ConstraintKind::Spring { .. }
            | ConstraintKind::Driver { .. } => {}
        }
    }
}

/// `count - 1` copies of the subtree under `root`, the `k`-th translated by
/// `k * offset` (skeleton space): wheels along an axle line, track links,
/// rivets. `count` is the total number of instances including the
/// original. Copies attach to `root`'s parent and are named `{name}_2` …
/// `{name}_N`. Their constraints are copied too: targets inside the subtree
/// follow the copy, outside ones are kept (so every wheel can share the body
/// that drives it). Each copy root records a [`REPEAT_KEY`] extension.
pub fn repeat_along(scene: &IrScene, skeleton: SkeletonId, root: u32, count: u32, offset: Vec3) -> Result<ToolOutput, CmdError> {
    if !(2..=1024).contains(&count) {
        return Err(e("TOOL_ARG_INVALID", format!("count {count} (2..=1024)")));
    }
    if !finite3(offset) || length(offset) < 1e-9 {
        return Err(e("TOOL_ARG_INVALID", "offset must be a non-zero finite vector"));
    }
    let mut w = Work::new(scene, skeleton)?;
    let root_idx = w.index(root)?;
    let sk = w.sk().clone();
    let mut inside = vec![false; sk.bones.len()];
    inside[root_idx] = true;
    let mut bones = vec![root_idx];
    for (i, b) in sk.bones.iter().enumerate().skip(root_idx + 1) {
        if usize::try_from(b.parent_index).is_ok_and(|p| inside[p]) {
            inside[i] = true;
            bones.push(i);
        }
    }
    let rest_w = sk.world_rest_matrices();
    let bind_w = sk.world_bind_matrices();
    let parent = usize::try_from(sk.bones[root_idx].parent_index).ok();
    let inv_of = |m: Mat4| mat4_inverse(&m).ok_or_else(|| e("BONE_PARENT_SINGULAR", "parent transform is singular"));
    let parent_rest_inv = inv_of(parent.map_or(IDENTITY, |p| rest_w[p]))?;
    let parent_bind_inv = inv_of(parent.map_or(IDENTITY, |p| bind_w[p]))?;
    let skel_world = ops::skeleton_world(scene, skeleton);
    let sources: Vec<IrConstraint> = scene.rig.constraints.iter().filter(|c| c.owner.skeleton == skeleton && bones.iter().any(|&i| sk.bones[i].id == c.owner.bone)).cloned().collect();
    for k in 1..count {
        let shift = scale(offset, f64::from(k));
        let t = translation(shift);
        let mut map: BTreeMap<u32, u32> = BTreeMap::new();
        for &i in &bones {
            let orig = &sk.bones[i];
            let id = w.sk().next_bone_id();
            let mut b = orig.clone();
            b.id = id;
            b.name = format!("{}_{}", orig.name, k + 1);
            b.standard_map.clear();
            b.symmetry_partner = None;
            if i == root_idx {
                let local = |pinv: &Mat4, world: &Mat4| -> Result<Trs, CmdError> {
                    let l = Trs::from_mat4(&mat4_mul(pinv, &mat4_mul(&t, world))).0;
                    if l.t.iter().chain(&l.r).chain(&l.s).all(|v| v.is_finite()) { Ok(l) } else { Err(e("TRANSFORM_NON_FINITE", "tool produced a non-finite transform")) }
                };
                b.rest_local = local(&parent_rest_inv, &rest_w[i])?;
                b.bind_local = local(&parent_bind_inv, &bind_w[i])?;
                b.parent_index = orig.parent_index;
                b.extensions.insert(REPEAT_KEY.into(), serde_json::json!({ "source": orig.id, "index": k, "count": count, "offset": offset }));
            } else {
                let p = usize::try_from(orig.parent_index).ok().and_then(|p| map.get(&sk.bones[p].id)).copied().ok_or_else(|| e("BONE_PARENT_MISSING", format!("parent of bone {} not copied", orig.id)))?;
                b.parent_index = w.index(p)? as i32;
            }
            w.push(Cmd::AddBone { skeleton, bone: b })?;
            w.created.push(id);
            map.insert(orig.id, id);
        }
        let world_shift = [0, 1, 2].map(|r| skel_world[r] * shift[0] + skel_world[4 + r] * shift[1] + skel_world[8 + r] * shift[2]);
        let remap = Remap { skeleton, map: &map, shift: world_shift };
        for c in &sources {
            let mut n = c.clone();
            n.id = w.scene.rig.next_constraint_id();
            n.name = w.unique_constraint_name(&format!("{}_{}", c.name, k + 1));
            n.owner = w.key(map[&c.owner.bone]);
            let mut outside = false;
            remap.kind(&mut n.kind, &mut outside);
            if outside {
                w.note(format!("constraint '{}' keeps a target outside the repeated subtree (node or space offset); check the copies", c.name));
            }
            w.push(Cmd::AddConstraint { constraint: n, index: None })?;
        }
    }
    Ok(w.finish("repeat_along"))
}

#[cfg(test)]
#[path = "mech_tools_tests.rs"]
mod tests;
