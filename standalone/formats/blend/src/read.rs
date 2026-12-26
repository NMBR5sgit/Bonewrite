//! `.blend` -> IR (ADR-0068).
//!
//! * Objects become nodes. Blender is Z-up and right-handed with
//!   `Scene.unit.scale_length` metres per unit; transforms are conjugated
//!   by the Z-up to Y-up rotation and translations scaled to metres.
//!   `Object` local = `T(loc + dloc) R(drot) R(rot) S(size * dscale)`
//!   (rotation by `rotmode`: 0 quaternion `quat` = w x y z, 1..6 Euler
//!   orders XYZ XZY YXZ YZX ZXY ZYX, -1 axis-angle `rotAxis` / `rotAngle`),
//!   world = parent world * `parentinv` * local. Parent types seen in
//!   files: 0 object, 4 armature, 5 vertex, 6 three vertices, 7 bone.
//! * Meshes ([`crate::mesh`]) are split into one IR vertex per distinct
//!   corner (UVs, colours, custom normals, flat faces), n-gons ear clipped
//!   by `fmt_obj::tri`, one submesh per material slot used.
//! * Armatures become skeletons: the bind pose is each bone's stored
//!   armature-space matrix (`Bone.arm_mat`, bone Y axis along the bone),
//!   the rest pose adds the saved pose-channel transforms. A mesh deformed
//!   by an Armature modifier (or parented to an armature with the armature
//!   parent type) is skinned from its vertex groups and placed, like the
//!   other importers do, as an identity root node with world-space
//!   vertices; the bones are world-space too.
//! * Shape keys (relative) become morph targets, actions become clips
//!   sampled per frame ([`crate::anim`]).
//! * Pose-bone constraints (`bPoseChannel.constraints`, `bConstraint`) are
//!   identified by the SDNA struct name of their `data` block (verified on
//!   Blender 5.3 and 2.79 files): `bKinematicConstraint` (IK; `rootbone`
//!   chain length, 0 = whole chain; `poletar` / `polesubtarget`; default
//!   `flag` 49), `bRotateLikeConstraint` / `bLocateLikeConstraint` (all
//!   axes, no invert: `flag` 7), `bTransLikeConstraint`,
//!   `bDampTrackConstraint` (`trackflag` 0..5 = X Y Z -X -Y -Z).
//!   `bConstraint.enforce` is the influence, `flag` bit 0x200 mutes it,
//!   `ownspace` / `tarspace` 0 is world space. These become rig
//!   constraints; object constraints and other kinds are reported.
//! * Everything without an IR equivalent is reported by name.

use crate::anim::{self, Curve};
use crate::file::{self, Compression, Error};
use crate::material;
use crate::mesh::{self, MeshData};
use crate::view::{Blend, S};
use bw_math::{IDENTITY, Mat4, Quat, Trs, mat4_inverse, mat4_mul, mat4_transform_point, quat_from_axis_angle, quat_mul, quat_normalize, zup_to_yup};
use bw_plugin_abi::sdk::*;
use bw_plugin_abi::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_LISTED: usize = 12;
/// Most frames sampled per clip channel.
pub const MAX_FRAMES: usize = 100_000;

// ------------------------------------------------------------------ report

#[derive(Default)]
struct Tally {
    entries: BTreeMap<(&'static str, String), (u32, u32, usize)>,
    /// Names of the packed images extracted (one report entry for all).
    packed_images: Vec<String>,
}

impl Tally {
    fn add(&mut self, cat: u32, sev: u32, code: &'static str, msg: impl Into<String>) {
        self.entries.entry((code, msg.into())).or_insert((cat, sev, 0)).2 += 1;
    }
    fn flush(&mut self, w: &mut SceneWriter) {
        if !self.packed_images.is_empty() {
            let names = std::mem::take(&mut self.packed_images);
            self.add(RIG_CAT_READ, RIG_SEV_INFO, "BLEND_IMAGE_PACKED", format!("{} packed image(s) extracted: {}", names.len(), listed(&names)));
        }
        for ((code, msg), (cat, sev, n)) in &self.entries {
            let m = if *n > 1 { format!("{msg} ({n}x)") } else { msg.clone() };
            w.report(*cat, *sev, code, &m);
        }
    }
}

fn listed(names: &[String]) -> String {
    let mut s = names.iter().take(MAX_LISTED).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > MAX_LISTED {
        s.push_str(&format!(" and {} more", names.len() - MAX_LISTED));
    }
    s
}

// ------------------------------------------------------------------ options

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Apply `Scene.unit.scale_length` (else 1 unit = 1 m).
    pub unit_scale: bool,
    /// Import actions as clips.
    pub animations: bool,
}

impl Options {
    pub fn parse(json: &str) -> Self {
        let v: serde_json::Value = serde_json::from_str(json).unwrap_or(serde_json::Value::Null);
        Options {
            unit_scale: v.get("apply_unit_scale").and_then(|x| x.as_bool()).unwrap_or(true),
            animations: v.get("animations").and_then(|x| x.as_bool()).unwrap_or(true),
        }
    }
}

// ------------------------------------------------------------------ math

fn scale_m(s: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[0] = s[0];
    m[5] = s[1];
    m[10] = s[2];
    m
}
fn trans_m(t: [f64; 3]) -> Mat4 {
    let mut m = IDENTITY;
    m[12] = t[0];
    m[13] = t[1];
    m[14] = t[2];
    m
}
fn quat_m(q: Quat) -> Mat4 {
    Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4()
}
fn inv(m: &Mat4) -> Mat4 {
    mat4_inverse(m).unwrap_or(IDENTITY)
}
fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    mat4_mul(a, b)
}
fn linear(m: &Mat4, v: [f64; 3]) -> [f64; 3] {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}
fn transpose3(m: &Mat4) -> Mat4 {
    let mut o = IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            o[c * 4 + r] = m[r * 4 + c];
        }
    }
    o
}
fn all_finite(v: &[&Vec<f32>]) -> bool {
    v.iter().all(|x| x.iter().all(|y| y.is_finite()))
}
fn finite(m: &Mat4) -> bool {
    m.iter().all(|x| x.is_finite())
}

/// Blender's (w, x, y, z) to IR (x, y, z, w), normalised.
fn bq(q: [f64; 4]) -> Quat {
    quat_normalize([q[1], q[2], q[3], q[0]]).unwrap_or([0.0, 0.0, 0.0, 1.0])
}

/// Euler rotation for `rotmode` 1..6: the first axis named is applied first.
fn euler_q(e: [f64; 3], mode: i64) -> Quat {
    let order: [usize; 3] = match mode {
        2 => [0, 2, 1],
        3 => [1, 0, 2],
        4 => [1, 2, 0],
        5 => [2, 0, 1],
        6 => [2, 1, 0],
        _ => [0, 1, 2],
    };
    let axis = |i: usize| {
        let mut a = [0.0; 3];
        a[i] = 1.0;
        quat_from_axis_angle(a, e[i])
    };
    let (a, b, c) = (axis(order[0]), axis(order[1]), axis(order[2]));
    quat_mul(c, quat_mul(b, a))
}

fn axis_angle_q(angle: f64, axis: [f64; 3]) -> Quat {
    match bw_math::normalize(axis) {
        Some(a) => quat_from_axis_angle(a, angle),
        None => [0.0, 0.0, 0.0, 1.0],
    }
}

/// Space conversion: Z-up Blender units to Y-up metres.
#[derive(Clone, Copy)]
struct Space {
    c: Mat4,
    ci: Mat4,
    u: f64,
}

impl Space {
    /// Scale the translation of `m` to metres.
    fn fix(&self, m: &Mat4) -> Mat4 {
        let mut o = *m;
        o[12] *= self.u;
        o[13] *= self.u;
        o[14] *= self.u;
        o
    }
    /// Node transforms: conjugated.
    fn conj(&self, m: &Mat4) -> Mat4 {
        mul(&mul(&self.c, &self.fix(m)), &self.ci)
    }
    /// Bone world transforms: rotated, bone axes kept.
    fn bone(&self, m: &Mat4) -> Mat4 {
        mul(&self.c, &self.fix(m))
    }
    fn point(&self, p: [f64; 3]) -> [f64; 3] {
        linear(&self.c, [p[0] * self.u, p[1] * self.u, p[2] * self.u])
    }
    fn dir(&self, d: [f64; 3]) -> [f64; 3] {
        linear(&self.c, d)
    }
}

fn rig(t: &Trs) -> RigTrs {
    RigTrs { t: t.t, r: t.r, s: t.s }
}

fn decompose(m: &Mat4, t: &mut Tally, what: &str) -> Trs {
    let (trs, err) = Trs::from_mat4(m);
    if err > 1e-5 {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "BLEND_SHEAR",
            format!("{what}: a sheared transform (non-uniform scale under rotation) was decomposed to translation, rotation and scale"),
        );
    }
    trs
}

// ------------------------------------------------------------------ transforms

/// Loc / rot / scale channels of an object or pose bone (Blender values).
#[derive(Debug, Clone, Copy)]
struct Basis {
    loc: [f64; 3],
    eul: [f64; 3],
    quat: [f64; 4],
    aa: [f64; 4],
    scale: [f64; 3],
    mode: i64,
    dloc: [f64; 3],
    deul: [f64; 3],
    dquat: [f64; 4],
    daa: [f64; 4],
    dscale: [f64; 3],
}

impl Basis {
    fn object(o: &S) -> Basis {
        let f3 = |n: &str, d: [f64; 3]| o.fs::<3>(n).filter(|v| v.iter().all(|x| x.is_finite())).unwrap_or(d);
        let f4 = |n: &str, d: [f64; 4]| o.fs::<4>(n).filter(|v| v.iter().all(|x| x.is_finite())).unwrap_or(d);
        let ra = f3("rotAxis", [0.0, 1.0, 0.0]);
        let dra = f3("drotAxis", [0.0, 1.0, 0.0]);
        Basis {
            loc: f3("loc", [0.0; 3]),
            eul: f3("rot", [0.0; 3]),
            quat: f4("quat", [1.0, 0.0, 0.0, 0.0]),
            aa: [o.f("rotAngle"), ra[0], ra[1], ra[2]],
            scale: f3("size", [1.0; 3]),
            mode: o.i("rotmode"),
            dloc: f3("dloc", [0.0; 3]),
            deul: f3("drot", [0.0; 3]),
            dquat: f4("dquat", [1.0, 0.0, 0.0, 0.0]),
            daa: [o.f("drotAngle"), dra[0], dra[1], dra[2]],
            dscale: if o.has("dscale") { f3("dscale", [1.0; 3]) } else { [1.0; 3] },
        }
    }
    fn pose(p: &S) -> Basis {
        let f3 = |n: &str, d: [f64; 3]| p.fs::<3>(n).filter(|v| v.iter().all(|x| x.is_finite())).unwrap_or(d);
        let ra = f3("rotAxis", [0.0, 1.0, 0.0]);
        Basis {
            loc: f3("loc", [0.0; 3]),
            eul: f3("eul", [0.0; 3]),
            quat: p.fs::<4>("quat").filter(|v| v.iter().all(|x| x.is_finite())).unwrap_or([1.0, 0.0, 0.0, 0.0]),
            aa: [p.f("rotAngle"), ra[0], ra[1], ra[2]],
            scale: f3("size", [1.0; 3]),
            mode: p.i("rotmode"),
            dloc: [0.0; 3],
            deul: [0.0; 3],
            dquat: [1.0, 0.0, 0.0, 0.0],
            daa: [0.0, 0.0, 1.0, 0.0],
            dscale: [1.0; 3],
        }
    }
    /// Apply one F-curve value; false when the property is not a transform.
    fn set(&mut self, prop: &str, i: usize, v: f64) -> bool {
        let slot = match prop {
            "location" => self.loc.get_mut(i),
            "rotation_euler" => self.eul.get_mut(i),
            "rotation_quaternion" => self.quat.get_mut(i),
            "rotation_axis_angle" => self.aa.get_mut(i),
            "scale" => self.scale.get_mut(i),
            "delta_location" => self.dloc.get_mut(i),
            "delta_rotation_euler" => self.deul.get_mut(i),
            "delta_rotation_quaternion" => self.dquat.get_mut(i),
            "delta_scale" => self.dscale.get_mut(i),
            _ => None,
        };
        match slot {
            Some(s) => {
                *s = v;
                true
            }
            None => false,
        }
    }
    fn rotation(&self) -> Quat {
        let (r, d) = match self.mode {
            0 => (bq(self.quat), bq(self.dquat)),
            -1 => (axis_angle_q(self.aa[0], [self.aa[1], self.aa[2], self.aa[3]]), axis_angle_q(self.daa[0], [self.daa[1], self.daa[2], self.daa[3]])),
            m => (euler_q(self.eul, m), euler_q(self.deul, m)),
        };
        quat_normalize(quat_mul(d, r)).unwrap_or([0.0, 0.0, 0.0, 1.0])
    }
    fn matrix(&self) -> Mat4 {
        let t = [self.loc[0] + self.dloc[0], self.loc[1] + self.dloc[1], self.loc[2] + self.dloc[2]];
        let s = [self.scale[0] * self.dscale[0], self.scale[1] * self.dscale[1], self.scale[2] * self.dscale[2]];
        mul(&mul(&trans_m(t), &quat_m(self.rotation())), &scale_m(s))
    }
}

fn is_rotation(prop: &str) -> bool {
    prop.starts_with("rotation_") || prop.starts_with("delta_rotation_")
}

/// Frames to sample a set of curves at: every key, plus every whole frame
/// between the first and last key when the result is not exactly
/// piecewise linear in the keys (Bezier keys, rotations).
fn sample_frames(curves: &[&Curve], dense: bool, fps: f64) -> Vec<f64> {
    let mut f: Vec<f64> = curves.iter().flat_map(|c| c.frames()).filter(|x| x.is_finite()).collect();
    f.sort_by(f64::total_cmp);
    let (Some(&lo), Some(&hi)) = (f.first(), f.last()) else { return f };
    let dense = dense || curves.iter().any(|c| !c.piecewise_linear());
    if dense && hi - lo < MAX_FRAMES as f64 {
        let mut k = lo.ceil();
        while k <= hi {
            f.push(k);
            k += 1.0;
        }
        f.sort_by(f64::total_cmp);
    }
    // Clip times are f32 seconds: keep frames whose times stay strictly increasing.
    let mut last = f32::NEG_INFINITY;
    f.retain(|&x| {
        let t = (x / fps) as f32;
        let keep = t > last;
        if keep {
            last = t;
        }
        keep
    });
    f.truncate(MAX_FRAMES);
    f
}

// ------------------------------------------------------------------ objects

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObKind {
    Empty,
    Mesh,
    Armature,
    /// Not imported as geometry (label for the report).
    Other(&'static str),
}

/// What the object's `data` ID code says it is.
fn kind_of(b: &Blend, o: &S) -> ObKind {
    let d = o.ptr("data");
    if d == 0 {
        return ObKind::Empty;
    }
    let code = b.block_of(d).and_then(|(bl, _)| bl.id_code());
    match code.as_ref().map(|c| &c[..]) {
        Some(b"ME") => ObKind::Mesh,
        Some(b"AR") => ObKind::Armature,
        Some(b"CU") => ObKind::Other(if o.i("type") == 4 { "text" } else { "curve or surface" }),
        Some(b"CV") => ObKind::Other("hair curves"),
        Some(b"MB") => ObKind::Other("metaball"),
        Some(b"GD") | Some(b"GP") => ObKind::Other("grease pencil"),
        Some(b"LA") => ObKind::Other("light"),
        Some(b"CA") => ObKind::Other("camera"),
        Some(b"LT") => ObKind::Other("lattice"),
        Some(b"PT") => ObKind::Other("point cloud"),
        Some(b"VO") => ObKind::Other("volume"),
        Some(b"SK") => ObKind::Other("speaker"),
        Some(b"LP") => ObKind::Other("light probe"),
        _ => ObKind::Other("object data of an unknown type"),
    }
}

struct Obj<'b, 'd> {
    s: S<'b, 'd>,
    name: String,
    kind: ObKind,
    parent: Option<usize>,
    partype: i64,
    parsubstr: String,
    basis: Basis,
    parentinv: Mat4,
    /// Transform F-curves of the object's own action.
    curves: Vec<Curve>,
    /// Action (struct offset key) driving this object.
    action: Option<usize>,
    /// Skinning armature (object index).
    skin_arm: Option<usize>,
    /// IR node handle.
    node: i32,
    /// Placed as an identity root (skinned) or with its world baked.
    rerooted: bool,
}

struct Ctx<'b, 'd> {
    b: &'b Blend<'d>,
    sp: Space,
    fps: f64,
    t: Tally,
    objs: Vec<Obj<'b, 'd>>,
    by_at: HashMap<usize, usize>,
}

impl<'b, 'd> Ctx<'b, 'd> {
    fn obj_at(&self, ptr: u64) -> Option<usize> {
        let (bl, off) = self.b.block_of(ptr)?;
        self.by_at.get(&(bl.at + off)).copied()
    }

    /// Object local matrix at frame `f` (`None` = saved values).
    fn local(&self, i: usize, f: Option<f64>) -> Mat4 {
        let o = &self.objs[i];
        let mut basis = o.basis;
        if let Some(f) = f {
            for c in &o.curves {
                basis.set(&c.path, c.index, c.eval(f));
            }
        }
        basis.matrix()
    }

    /// The parent matrix an object's `parentinv * local` is applied to.
    fn parent_matrix(&self, i: usize, f: Option<f64>) -> Mat4 {
        let o = &self.objs[i];
        let Some(p) = o.parent else { return IDENTITY };
        let pw = self.world(p, f);
        if o.partype == 7
            && let Some(pose) = self.objs[p].s.to("pose", "bPose")
            && let Some(ch) = pose.list("chanbase", "bPoseChannel").into_iter().find(|c| c.str("name") == o.parsubstr)
        {
            let pm = ch.fs::<16>("pose_mat").unwrap_or(IDENTITY);
            let len = ch.to("bone", "Bone").map_or(0.0, |bn| bn.f("length"));
            return mul(&mul(&pw, &pm), &trans_m([0.0, len, 0.0]));
        }
        pw
    }

    /// Blender world matrix at frame `f`.
    fn world(&self, i: usize, f: Option<f64>) -> Mat4 {
        let mut chain = vec![i];
        let mut cur = self.objs[i].parent;
        while let Some(p) = cur {
            if chain.contains(&p) || chain.len() > self.objs.len() {
                break;
            }
            chain.push(p);
            cur = self.objs[p].parent;
        }
        // Recursion only through parent_matrix for bone parents; cycles are cut above.
        let o = &self.objs[i];
        let l = mul(&o.parentinv, &self.local(i, f));
        match o.parent {
            Some(p) if chain.len() > 1 && p != i => mul(&self.parent_matrix(i, f), &l),
            _ => self.local(i, f),
        }
    }

    /// Whether the object or an ancestor has transform animation.
    fn animated_chain(&self, i: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = Some(i);
        let mut n = 0;
        while let Some(j) = cur {
            if n > self.objs.len() {
                break;
            }
            if !self.objs[j].curves.is_empty() {
                out.push(j);
            }
            cur = self.objs[j].parent;
            n += 1;
        }
        out
    }
}

/// An object using an action: (object index, F-curves recorded with it).
type ActionUser = (usize, Vec<Curve>);

// ------------------------------------------------------------------ constraints

/// `bConstraint.flag` bit of a muted (disabled) constraint (verified on
/// Blender 5.3 files: 2064 enabled, 2576 muted).
const CONSTRAINT_MUTED: i64 = 0x200;

/// Bone constraints mapped to rig constraints, and what was not.
#[derive(Default)]
struct BoneConstraints {
    /// Rig JSON constraint records (`docs/RIG_DATA_JSON.md`).
    records: Vec<serde_json::Value>,
    mapped: Vec<String>,
    /// (label, reason).
    ignored: Vec<String>,
    /// Mapped with a different solver or without a setting.
    approximated: Vec<String>,
}

/// A constraint target as a rig JSON target: a bone of an imported
/// skeleton, or an object's node (not a skinned mesh, whose node is an
/// identity root).
fn constraint_target(ctx: &Ctx, skels: &[Skel], skel_of: &HashMap<usize, usize>, tar: u64, sub: &str) -> Result<serde_json::Value, String> {
    let j = ctx.obj_at(tar).ok_or("no target object")?;
    if !sub.is_empty() {
        let si = *skel_of.get(&j).ok_or_else(|| format!("target '{}' has no imported skeleton", ctx.objs[j].name))?;
        let k = *skels[si].by_name.get(sub).ok_or_else(|| format!("target bone '{sub}' not found"))?;
        return Ok(serde_json::json!({ "kind": "bone", "skeleton": skels[si].handle, "bone": k }));
    }
    let o = &ctx.objs[j];
    if o.node < 0 || o.skin_arm.is_some() {
        return Err(format!("target object '{}' is not placed as a plain node", o.name));
    }
    Ok(serde_json::json!({ "kind": "node", "node": o.node }))
}

/// Map the pose-bone constraints of every imported armature (ADR-0068).
/// The data struct is identified by its SDNA name; only settings verified
/// on files are mapped, everything else is listed with the reason.
fn bone_constraints(ctx: &Ctx, skels: &[Skel], skel_of: &HashMap<usize, usize>) -> BoneConstraints {
    let b = ctx.b;
    let mut out = BoneConstraints::default();
    for sk in skels {
        let arm = &ctx.objs[sk.obj].name;
        let Some(pose) = ctx.objs[sk.obj].s.to("pose", "bPose") else { continue };
        let mut chans: Vec<(usize, S)> =
            pose.list("chanbase", "bPoseChannel").into_iter().filter_map(|ch| sk.by_name.get(&ch.str("name")).map(|&k| (k, ch))).collect();
        chans.sort_by_key(|c| c.0);
        for (k, ch) in chans {
            let bone = &sk.bones[k].name;
            for c in ch.list("constraints", "bConstraint") {
                let label = format!("{} on bone {bone} ({arm})", c.str("name"));
                let dp = c.ptr("data");
                let kind = b.struct_name_at(dp).unwrap_or("").to_string();
                let Some(d) = b.deref(dp, &kind) else {
                    out.ignored.push(format!("{label}: no data"));
                    continue;
                };
                let world = c.num("ownspace").unwrap_or(0.0) == 0.0 && c.num("tarspace").unwrap_or(0.0) == 0.0;
                let head = d.num("headtail").or(c.num("headtail")).unwrap_or(0.0) == 0.0;
                let flag = d.num("flag").unwrap_or(-1.0) as i64;
                let mix = d.num("mix_mode").unwrap_or(0.0) == 0.0;
                let tgt = || constraint_target(ctx, skels, skel_of, d.ptr("tar"), &d.str("subtarget"));
                let mut note = None;
                let mapped: Result<serde_json::Value, String> = match kind.as_str() {
                    // IK: default flags (49: tip of the bone, stretch), copy-pose type.
                    "bKinematicConstraint" if flag == 49 && d.num("type").unwrap_or(0.0) == 0.0 => tgt().and_then(|t| {
                        let n = d.num("rootbone").unwrap_or(0.0) as i64;
                        let pole = if d.ptr("poletar") != 0 { Some(constraint_target(ctx, skels, skel_of, d.ptr("poletar"), &d.str("polesubtarget"))?) } else { None };
                        // Blender's iterative solver and its pole angle have no IR
                        // equivalent: the tip reaches the same target, the bend
                        // (elbow) can differ (ADR-0068, measured on the fixture).
                        let pole_note = if pole.is_some() { format!("; bends towards the pole target, pole angle {:.1} degrees not kept", d.f("poleangle").to_degrees()) } else { String::new() };
                        if n == 2 {
                            note = Some(format!("{label}: two-bone IK; the tip reaches the target, but the bend direction comes from Bonewrite's solver, not Blender's{pole_note}"));
                            Ok(serde_json::json!({ "type": "two_bone_ik", "target": t, "pole": pole }))
                        } else {
                            let depth = {
                                let (mut n, mut p) = (1, sk.bones[k].parent);
                                while p >= 0 && n <= sk.bones.len() {
                                    n += 1;
                                    p = sk.bones[p as usize].parent;
                                }
                                n as i64
                            };
                            let len = if n <= 0 { depth } else { n.min(depth) };
                            note = Some(format!("{label}: {len}-bone chain solved by CCD; the tip reaches the target, but the bone rotations come from Bonewrite's solver, not Blender's{}", if pole.is_some() { "; pole target not kept" } else { "" }));
                            Ok(serde_json::json!({ "type": "ccd", "target": t, "chain_len": len, "iterations": d.num("iterations").unwrap_or(64.0).clamp(1.0, 500.0) as u32 }))
                        }
                    }),
                    "bRotateLikeConstraint" if flag == 7 && mix && world => tgt().map(|t| serde_json::json!({ "type": "copy_transform", "source": t, "location": false, "rotation": true, "scale": false })),
                    "bLocateLikeConstraint" if flag == 7 && world && head => tgt().map(|t| serde_json::json!({ "type": "copy_transform", "source": t, "location": true, "rotation": false, "scale": false })),
                    "bTransLikeConstraint" if flag == 0 && mix && world && head => tgt().map(|t| serde_json::json!({ "type": "copy_transform", "source": t, "location": true, "rotation": true, "scale": true })),
                    // Damped Track: the minimal rotation (aim with no up correction).
                    "bDampTrackConstraint" if head => match d.num("trackflag").map(|x| x as i64) {
                        Some(a @ 0..=5) => tgt().map(|t| {
                            let mut axis = [0.0; 3];
                            axis[(a % 3) as usize] = if a < 3 { 1.0 } else { -1.0 };
                            serde_json::json!({ "type": "aim", "target": t, "aim_axis": axis, "up_axis": axis, "up_target": null })
                        }),
                        _ => Err("unknown track axis".into()),
                    },
                    "bKinematicConstraint" | "bRotateLikeConstraint" | "bLocateLikeConstraint" | "bTransLikeConstraint" | "bDampTrackConstraint" => {
                        Err("settings without an equivalent (axes, mix mode, local spaces or offsets)".into())
                    }
                    "" => Err("unknown type".into()),
                    other => Err(format!("{} has no equivalent", other.trim_start_matches('b'))),
                };
                match mapped {
                    Ok(kind) => {
                        let enabled = (c.num("flag").unwrap_or(0.0) as i64) & CONSTRAINT_MUTED == 0;
                        let influence = c.num("enforce").unwrap_or(1.0).clamp(0.0, 1.0);
                        out.records.push(serde_json::json!({
                            "id": out.records.len(),
                            "name": format!("{bone}: {}", c.str("name")),
                            "owner": { "skeleton": sk.handle, "bone": k },
                            "enabled": enabled,
                            "influence": influence,
                            "kind": kind,
                        }));
                        out.mapped.push(label);
                        out.approximated.extend(note);
                    }
                    Err(why) => out.ignored.push(format!("{label}: {why}")),
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------ armatures

struct BoneRec {
    name: String,
    parent: i32,
    arm_mat: Mat4,
    length: f64,
    roll: f64,
    deform: bool,
    basis: Basis,
    curves: Vec<Curve>,
}

struct Skel {
    handle: i32,
    bones: Vec<BoneRec>,
    by_name: HashMap<String, usize>,
    /// Armature object.
    obj: usize,
    referenced: bool,
}

fn read_bones(b: &Blend, arm: &S, t: &mut Tally, owner: &str) -> Vec<BoneRec> {
    let mut out = Vec::new();
    let mut stack: Vec<(u64, i32)> =
        arm.list("bonebase", "Bone").iter().rev().map(|bn| (b.block_of(0).map_or(0, |_| 0), bn.at as i32)).map(|_| (0, -1)).collect();
    stack.clear();
    let roots = arm.list("bonebase", "Bone");
    let mut work: Vec<(S, i32)> = roots.into_iter().rev().map(|bn| (bn, -1)).collect();
    let mut seen = BTreeSet::new();
    let mut degenerate = 0usize;
    while let Some((bn, parent)) = work.pop() {
        if !seen.insert(bn.at) || out.len() > b.blocks.len() {
            continue;
        }
        let idx = out.len() as i32;
        let mut m = bn.fs::<16>("arm_mat").unwrap_or([0.0; 16]);
        if !finite(&m) || mat4_inverse(&m).is_none() {
            // Rebuild from head / tail / roll when the stored matrix is unusable.
            degenerate += 1;
            let h = bn.fs::<3>("arm_head").unwrap_or([0.0; 3]);
            let tl = bn.fs::<3>("arm_tail").unwrap_or([0.0, 1.0, 0.0]);
            let dir = bw_math::normalize(bw_math::sub(tl, h)).unwrap_or([0.0, 1.0, 0.0]);
            let q = quat_mul(bw_math::quat_from_to([0.0, 1.0, 0.0], dir), quat_from_axis_angle([0.0, 1.0, 0.0], bn.f("arm_roll")));
            m = mul(&trans_m(h), &quat_m(q));
        }
        let flag = bn.i("flag");
        out.push(BoneRec {
            name: bn.str("name"),
            parent,
            arm_mat: m,
            length: bn.num("length").filter(|l| l.is_finite() && *l > 0.0).unwrap_or(0.1),
            roll: bn.f("arm_roll"),
            // Bone.flag 0x1000: deform off (bone.use_deform).
            deform: flag & 0x1000 == 0,
            basis: Basis::pose(&bn),
            curves: Vec::new(),
        });
        // Inheritance flags: 0x200 = no rotation inheritance, 0x400000 = no
        // local location; inherit_scale_mode != 0 = not full.
        if flag & 0x200 != 0 || flag & 0x40_0000 != 0 || bn.i("inherit_scale_mode") != 0 {
            t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_LOW,
                "BLEND_BONE_INHERIT",
                format!(
                    "{owner}: bone '{}' does not fully inherit its parent's rotation, scale or location space; animation is evaluated with full inheritance",
                    bn.str("name")
                ),
            );
        }
        for c in bn.list("childbase", "Bone").into_iter().rev() {
            work.push((c, idx));
        }
    }
    if degenerate > 0 {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "BLEND_BONE_MATRIX_REBUILT",
            format!("{owner}: {degenerate} bone(s) had no usable stored matrix; rebuilt from head, tail and roll"),
        );
    }
    out
}

// ------------------------------------------------------------------ mesh building

struct MeshOut {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    normals: Option<Vec<f32>>,
    uvs: Vec<Vec<f32>>,
    colors: Vec<Vec<f32>>,
    /// (start, count, material slot).
    submeshes: Vec<(u32, u32, usize)>,
    /// Blender vertex of each IR vertex.
    vert_of: Vec<u32>,
}

fn build_mesh(md: &MeshData, xf: &Mat4, sp: &Space) -> Option<MeshOut> {
    let nf = md.face_offsets.len().saturating_sub(1);
    let nc = md.corner_verts.len();
    if nf == 0 || nc == 0 {
        return None;
    }
    let nrm_m = transpose3(&inv(xf));
    let pos: Vec<[f64; 3]> = md.positions.iter().map(|p| sp.point(mat4_transform_point(xf, *p))).collect();
    // One IR vertex per distinct corner.
    let mut key_of: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut corner_ir: Vec<u32> = vec![0; nc];
    let mut vert_of: Vec<u32> = Vec::new();
    let mut first_corner: Vec<usize> = Vec::new();
    let mut key: Vec<u32> = Vec::new();
    for f in 0..nf {
        let flat = md.sharp_face.get(f).copied().unwrap_or(false);
        for c in md.face_offsets[f]..md.face_offsets[f + 1] {
            key.clear();
            key.push(md.corner_verts[c]);
            key.push(if flat && md.normals.is_none() { f as u32 } else { u32::MAX });
            for (_, uv) in &md.uvs {
                key.extend(uv[c].iter().map(|x| x.to_bits()));
            }
            for (_, col) in &md.colors {
                key.extend(col[c].iter().map(|x| x.to_bits()));
            }
            if let Some(n) = &md.normals {
                key.extend(n[c].iter().map(|x| x.to_bits()));
            }
            let next = vert_of.len() as u32;
            let id = *key_of.entry(key.clone()).or_insert(next);
            if id == next {
                vert_of.push(md.corner_verts[c]);
                first_corner.push(c);
            }
            corner_ir[c] = id;
        }
    }
    let positions: Vec<[f32; 3]> = vert_of.iter().map(|&v| pos[v as usize].map(|x| x as f32)).collect();
    // Triangles grouped by material slot.
    let mut by_slot: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
    let mut tri = Vec::new();
    let mut poly: Vec<[f64; 3]> = Vec::new();
    for f in 0..nf {
        let (s, e) = (md.face_offsets[f], md.face_offsets[f + 1]);
        if e - s < 3 {
            continue;
        }
        poly.clear();
        poly.extend((s..e).map(|c| md.positions[md.corner_verts[c] as usize]));
        tri.clear();
        fmt_obj::tri::triangulate(&poly, &mut tri);
        let slot = md.mat_index.get(f).copied().unwrap_or(0).max(0) as usize;
        let list = by_slot.entry(slot).or_default();
        for t in &tri {
            list.extend(t.iter().map(|&i| corner_ir[s + i]));
        }
    }
    let mut indices = Vec::new();
    let mut submeshes = Vec::new();
    for (slot, list) in by_slot {
        submeshes.push((indices.len() as u32, list.len() as u32, slot));
        indices.extend(list);
    }
    if indices.is_empty() {
        return None;
    }
    let uvs = md.uvs.iter().map(|(_, uv)| first_corner.iter().flat_map(|&c| [uv[c][0], 1.0 - uv[c][1]]).collect()).collect();
    let colors = md.colors.iter().map(|(_, col)| first_corner.iter().flat_map(|&c| col[c]).collect()).collect();
    let normals = md.normals.as_ref().map(|n| {
        first_corner
            .iter()
            .flat_map(|&c| {
                let v = sp.dir(linear(&nrm_m, n[c].map(f64::from)));
                bw_math::normalize(v).unwrap_or([0.0, 1.0, 0.0]).map(|x| x as f32)
            })
            .collect()
    });
    Some(MeshOut { positions, indices, normals, uvs, colors, submeshes, vert_of })
}

// ------------------------------------------------------------------ import

fn map_error(w: &mut SceneWriter, e: &Error) -> i32 {
    let (code, rc) = match e {
        Error::NotBlend => ("BLEND_NOT_BLEND", RIG_ERR_FORMAT),
        Error::Compression(_) => ("BLEND_DECOMPRESS_ERROR", RIG_ERR_FORMAT),
        Error::Unsupported(_) => ("BLEND_LAYOUT_UNSUPPORTED", RIG_ERR_UNSUPPORTED),
        Error::Corrupt(_) => ("BLEND_PARSE_ERROR", RIG_ERR_FORMAT),
    };
    w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, code, &e.to_string());
    rc
}

/// Material slot `i` of an object: object-linked when `matbits[i]` is set.
fn slot_material(b: &Blend, o: &S, me: &S, i: usize) -> u64 {
    let ob_n = o.i("totcol").max(0) as usize;
    let me_n = me.i("totcol").max(0) as usize;
    let ob_bit = (i < ob_n).then(|| b.bytes_at(o.ptr("matbits")).and_then(|d| d.get(i).copied())).flatten().unwrap_or(0);
    let (arr, n) = if ob_bit != 0 { (o.ptr("mat"), ob_n) } else { (me.ptr("mat"), me_n) };
    if i >= n {
        return 0;
    }
    b.ptr_array(arr, n).get(i).copied().unwrap_or(0)
}

fn path_relative_safe(p: &str) -> Option<String> {
    let p = p.replace('\\', "/");
    let p = p.trim_start_matches("./");
    if p.is_empty() || p.starts_with('/') || p.contains(':') || p.split('/').any(|c| c == "..") {
        return None;
    }
    Some(p.to_string())
}

pub fn import(host: Host<'_>, path: &str, options: &str, scene: *mut RigScene) -> Result<(), i32> {
    let mut w = SceneWriter::new(host, scene);
    let opt = Options::parse(options);
    let bytes = host.read_file(path)?;
    host.checkpoint(0.02, "reading .blend")?;
    let comp = Compression::of(&bytes);
    // Decompressed streams replace the file bytes (no second copy kept).
    let data =
        if comp == Compression::None { bytes } else { file::decompress(&bytes, file::MAX_DECOMPRESSED).map_err(|e| map_error(&mut w, &e))?.0.into_owned() };
    let b = Blend::parse(&data, comp).map_err(|e| map_error(&mut w, &e))?;
    host.checkpoint(0.15, "mapping .blend")?;
    let base_dir = std::path::Path::new(path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
    run(&mut w, &b, opt, &base_dir)
}

fn run(w: &mut SceneWriter, b: &Blend, opt: Options, base_dir: &std::path::Path) -> Result<(), i32> {
    let host = w.host();
    let mut t = Tally::default();
    let h = b.header;
    if !(280..=599).contains(&h.version) {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_MEDIUM,
            "BLEND_VERSION_UNTESTED",
            format!("saved by Blender {}; this reader is verified on Blender 2.80 to 5.3 files and read the file through its SDNA anyway", h.version_string()),
        );
    }
    t.add(
        RIG_CAT_READ,
        RIG_SEV_INFO,
        "BLEND_FILE_INFO",
        format!(
            "Blender {} file ({} header, {}-byte pointers, {} endian, {}), {} blocks; read with the in-house SDNA reader",
            h.version_string(),
            if h.format == 0 { "legacy 12-byte" } else { "17-byte" },
            h.ptr_size,
            if h.little_endian { "little" } else { "big" },
            b.compression.label(),
            b.blocks.len()
        ),
    );
    if b.compression != Compression::None {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BLEND_COMPRESSED", format!("{} compressed file decompressed in memory", b.compression.label()));
    }

    // Scene settings.
    let scenes = b.ids(b"SC");
    let sc = scenes.first().copied();
    if scenes.len() > 1 {
        t.add(
            RIG_CAT_WARNING,
            RIG_SEV_LOW,
            "BLEND_MULTIPLE_SCENES",
            format!(
                "{} scenes ({}); every object in the file is imported, units and frame rate come from '{}'",
                scenes.len(),
                listed(&scenes.iter().map(|s| s.id_name()).collect::<Vec<_>>()),
                sc.map(|s| s.id_name()).unwrap_or_default()
            ),
        );
    }
    let unit = sc.and_then(|s| s.sub("unit")).and_then(|u| u.num("scale_length")).filter(|u| u.is_finite() && *u > 0.0).unwrap_or(1.0);
    let rd = sc.and_then(|s| s.sub("r"));
    let fps = rd.map_or(24.0, |r| r.f("frs_sec") / r.num("frs_sec_base").filter(|x| *x > 0.0).unwrap_or(1.0));
    let fps = if fps.is_finite() && fps > 0.0 { fps } else { 24.0 };
    let u = if opt.unit_scale { unit } else { 1.0 };
    // The Z-up to Y-up change is an axis permutation: snap the trig-built
    // entries to exact 0 / ±1 so no 1e-16 noise appears in the output.
    let c = zup_to_yup().map(f64::round);
    let sp = Space { c, ci: inv(&c), u };
    w.set_metadata("format", "\"blend\"")?;
    w.set_metadata("source_up_axis", "\"z\"")?;
    w.set_metadata("source_unit_scale_meters", &format!("{}", unit as f32))?;
    w.set_metadata("source_right_handed", "true")?;
    t.add(
        RIG_CAT_CONVERTED,
        RIG_SEV_INFO,
        "BLEND_SPACE_CONVERTED",
        if opt.unit_scale {
            format!("converted from Blender's Z-up to Y-up; 1 unit = {} m", unit as f32)
        } else {
            format!("converted from Blender's Z-up to Y-up; unit scale {} not applied (import option)", unit as f32)
        },
    );

    // Libraries and linked data.
    let libs: Vec<String> = b.ids(b"LI").iter().map(|l| if l.has("filepath") { l.str("filepath") } else { l.str("name") }).collect();
    if !libs.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "BLEND_LIBRARY_LINKED",
            format!(
                "data linked from {} other file(s) is not read: {}; open the file in Blender and use File > External Data or make the data local first",
                libs.len(),
                listed(&libs)
            ),
        );
    }

    // Objects.
    let all = b.ids(b"OB");
    let mut ctx = Ctx { b, sp, fps, t, objs: Vec::new(), by_at: HashMap::new() };
    let mut linked = Vec::new();
    for o in &all {
        if o.sub("id").is_some_and(|id| id.ptr("lib") != 0) {
            linked.push(o.id_name());
            continue;
        }
        ctx.by_at.insert(o.at, ctx.objs.len());
        let parentinv = o.fs::<16>("parentinv").filter(finite).unwrap_or(IDENTITY);
        ctx.objs.push(Obj {
            s: *o,
            name: o.id_name(),
            kind: kind_of(b, o),
            parent: None,
            partype: o.i("partype"),
            parsubstr: o.str("parsubstr"),
            basis: Basis::object(o),
            parentinv,
            curves: Vec::new(),
            action: None,
            skin_arm: None,
            node: -1,
            rerooted: false,
        });
    }
    if !linked.is_empty() {
        ctx.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_HIGH,
            "BLEND_LINKED_OBJECTS",
            format!("{} linked object(s) not imported (their data is in another file): {}", linked.len(), listed(&linked)),
        );
    }
    for i in 0..ctx.objs.len() {
        let p = ctx.objs[i].s.ptr("parent");
        ctx.objs[i].parent = ctx.obj_at(p).filter(|&j| j != i);
    }
    // Break parent cycles (corrupt files).
    for i in 0..ctx.objs.len() {
        let mut seen = BTreeSet::new();
        let mut cur = Some(i);
        while let Some(j) = cur {
            if !seen.insert(j) {
                ctx.objs[i].parent = None;
                break;
            }
            cur = ctx.objs[j].parent;
        }
    }

    // Per-object reports and the skinning armature.
    for i in 0..ctx.objs.len() {
        let o = ctx.objs[i].s;
        let name = ctx.objs[i].name.clone();
        if let ObKind::Other(label) = ctx.objs[i].kind {
            ctx.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "BLEND_OBJECT_TYPE_UNSUPPORTED",
                format!("{name}: {label} object imported as an empty node (no geometry)"),
            );
        }
        let mut ignored = Vec::new();
        let mut armature_mods = Vec::new();
        let mut before_armature = Vec::new();
        for m in o.list("modifiers", "ModifierData") {
            let sname = b.struct_name_at(b.addr_of(m.at)).unwrap_or("ModifierData").to_string();
            let label = format!("{} ({})", m.str("name"), sname.trim_end_matches("ModifierData"));
            if sname == "ArmatureModifierData" {
                if let Some(am) = b.deref(b.addr_of(m.at), "ArmatureModifierData") {
                    armature_mods.push((ctx.obj_at(am.ptr("object")), m.str("name")));
                }
                if !ignored.is_empty() {
                    before_armature.extend(ignored.iter().cloned());
                }
            } else {
                ignored.push(label);
            }
        }
        if !ignored.is_empty() {
            ctx.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_HIGH,
                "BLEND_MODIFIERS_NOT_APPLIED",
                format!(
                    "{name}: modifier(s) not applied: {}; the base mesh is imported, so the model looks different from Blender's viewport. To keep the modified shape, export FBX or glTF from Blender with modifiers applied",
                    listed(&ignored)
                ),
            );
        }
        if !before_armature.is_empty() {
            ctx.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "BLEND_MODIFIER_ORDER",
                format!("{name}: modifier(s) {} come before the Armature modifier; skinning is applied to the base mesh", listed(&before_armature)),
            );
        }
        let parent_arm = ctx.objs[i].parent.filter(|&p| ctx.objs[i].partype == 4 && ctx.objs[p].kind == ObKind::Armature);
        let from_mod = armature_mods.iter().find_map(|(a, _)| a.filter(|&a| ctx.objs[a].kind == ObKind::Armature));
        if armature_mods.len() > 1 {
            ctx.t.add(
                RIG_CAT_APPROXIMATED,
                RIG_SEV_MEDIUM,
                "BLEND_MULTIPLE_ARMATURE_MODIFIERS",
                format!("{name}: {} Armature modifiers; only the first one with an armature is used", armature_mods.len()),
            );
        }
        if armature_mods.iter().any(|(a, _)| a.is_none()) && from_mod.is_none() {
            ctx.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "BLEND_ARMATURE_MODIFIER_EMPTY",
                format!("{name}: an Armature modifier has no armature object; the mesh is not skinned"),
            );
        }
        if ctx.objs[i].kind == ObKind::Mesh {
            ctx.objs[i].skin_arm = from_mod.or(parent_arm);
        }
        // Object constraints (bone constraints: `bone_constraints`). The
        // rig's constraints are owned by bones, so these have no equivalent.
        let cons: Vec<String> = o.list("constraints", "bConstraint").iter().map(|c| c.str("name")).collect();
        if !cons.is_empty() {
            ctx.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "BLEND_CONSTRAINTS_IGNORED",
                format!("{name}: object constraint(s) not imported: {}; their effect is not in the rest pose or the clips", listed(&cons)),
            );
        }
        if !o.list("particlesystem", "ParticleSystem").is_empty() {
            ctx.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BLEND_PARTICLES_IGNORED", format!("{name}: particle systems (hair, emitters) are not imported"));
        }
        if o.ptr("dup_group") != 0 || o.ptr("instance_collection") != 0 {
            ctx.t.add(
                RIG_CAT_DROPPED,
                RIG_SEV_MEDIUM,
                "BLEND_INSTANCING_IGNORED",
                format!("{name}: collection instance not expanded; the instanced objects are not imported"),
            );
        }
        let pt = ctx.objs[i].partype;
        if ctx.objs[i].parent.is_some() && matches!(pt, 5 | 6) {
            ctx.t.add(RIG_CAT_APPROXIMATED, RIG_SEV_MEDIUM, "BLEND_VERTEX_PARENT", format!("{name}: vertex parenting imported as plain object parenting"));
        }
    }

    // Actions: object transform curves.
    let mut actions: BTreeMap<usize, (String, Vec<ActionUser>)> = BTreeMap::new();
    let mut drivers: Vec<String> = Vec::new();
    let mut nla: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut assigned: BTreeSet<usize> = BTreeSet::new();
    let adt_curves = |adt: &S, owner: &str, drivers: &mut Vec<String>, nla: &mut Vec<String>, notes: &mut Vec<String>| -> Option<(usize, String, Vec<Curve>)> {
        for d in adt.list("drivers", "FCurve") {
            drivers.push(format!("{owner}: {}", b.cstr(d.ptr("rna_path")).unwrap_or_default()));
        }
        if !adt.list("nla_tracks", "NlaTrack").is_empty() {
            nla.push(owner.to_string());
        }
        let act = adt.to("action", "bAction")?;
        let slot = adt.i("slot_handle");
        let curves = anim::action_curves(b, &act, slot, notes);
        Some((act.at, act.id_name(), curves))
    };
    let mut pose_curves: HashMap<usize, Vec<Curve>> = HashMap::new();
    let mut unmapped_paths: BTreeSet<String> = BTreeSet::new();
    for i in 0..ctx.objs.len() {
        let o = ctx.objs[i].s;
        let name = ctx.objs[i].name.clone();
        let Some(adt) = o.to("adt", "AnimData") else { continue };
        let Some((key, aname, curves)) = adt_curves(&adt, &name, &mut drivers, &mut nla, &mut notes) else { continue };
        assigned.insert(key);
        let mut own = Vec::new();
        let mut bones = Vec::new();
        for c in curves {
            if c.is_empty() {
                continue;
            }
            if let Some((_, prop)) = anim::bone_path(&c.path) {
                if ctx.objs[i].kind == ObKind::Armature
                    && matches!(prop, "location" | "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "scale")
                {
                    bones.push(c);
                } else {
                    unmapped_paths.insert(c.path.clone());
                }
            } else if Basis::object(&o).set(&c.path, c.index, 0.0) {
                own.push(c);
            } else {
                unmapped_paths.insert(c.path.clone());
            }
        }
        if opt.animations {
            ctx.objs[i].curves = own;
            ctx.objs[i].action = Some(key);
            if !bones.is_empty() {
                pose_curves.insert(i, bones);
            }
            actions.entry(key).or_insert_with(|| (aname, Vec::new())).1.push((i, Vec::new()));
        }
    }

    // Skeletons.
    let mut skels: Vec<Skel> = Vec::new();
    let mut skel_of: HashMap<usize, usize> = HashMap::new();
    for i in 0..ctx.objs.len() {
        if ctx.objs[i].kind != ObKind::Armature {
            continue;
        }
        let Some(arm) = ctx.objs[i].s.to("data", "bArmature") else { continue };
        let name = ctx.objs[i].name.clone();
        let mut bones = read_bones(b, &arm, &mut ctx.t, &name);
        if bones.is_empty() {
            continue;
        }
        let by_name: HashMap<String, usize> = bones.iter().enumerate().map(|(k, bn)| (bn.name.clone(), k)).collect();
        if let Some(pose) = ctx.objs[i].s.to("pose", "bPose") {
            for ch in pose.list("chanbase", "bPoseChannel") {
                if let Some(&k) = by_name.get(&ch.str("name")) {
                    bones[k].basis = Basis::pose(&ch);
                }
            }
        }
        if let Some(cs) = pose_curves.remove(&i) {
            for c in cs {
                if let Some((bn, _)) = anim::bone_path(&c.path) {
                    match by_name.get(&bn) {
                        Some(&k) => bones[k].curves.push(c),
                        None => {
                            unmapped_paths.insert(c.path.clone());
                        }
                    }
                }
            }
        }
        if let Some(adt) = arm.to("adt", "AnimData") {
            for d in adt.list("drivers", "FCurve") {
                drivers.push(format!("{name} (armature): {}", b.cstr(d.ptr("rna_path")).unwrap_or_default()));
            }
        }
        let handle = w.add_skeleton(&name)?;
        skel_of.insert(i, skels.len());
        skels.push(Skel { handle, bones, by_name, obj: i, referenced: false });
    }
    host.checkpoint(0.3, "reading meshes")?;

    // Bone matrices (IR), at the saved pose and at frame f.
    let bone_world_blender = |ctx: &Ctx, sk: &Skel, k: usize, f: Option<f64>, posed: bool| -> Mat4 {
        let bn = &sk.bones[k];
        let basis = |bn: &BoneRec| {
            let mut bs = bn.basis;
            if let Some(f) = f {
                for c in &bn.curves {
                    if let Some((_, prop)) = anim::bone_path(&c.path) {
                        bs.set(prop, c.index, c.eval(f));
                    }
                }
            }
            if posed { bs.matrix() } else { IDENTITY }
        };
        let _ = bn;
        // Chain from the root.
        let mut chain = vec![k];
        let mut p = sk.bones[k].parent;
        while p >= 0 && chain.len() <= sk.bones.len() {
            chain.push(p as usize);
            p = sk.bones[p as usize].parent;
        }
        let mut m = ctx.world(sk.obj, f);
        let mut parent_arm: Option<Mat4> = None;
        for &j in chain.iter().rev() {
            let b = &sk.bones[j];
            let rel = match parent_arm {
                Some(pa) => mul(&inv(&pa), &b.arm_mat),
                None => b.arm_mat,
            };
            m = mul(&mul(&m, &rel), &basis(b));
            parent_arm = Some(b.arm_mat);
        }
        m
    };
    let bone_local_ir = |ctx: &Ctx, sk: &Skel, k: usize, f: Option<f64>, posed: bool| -> Mat4 {
        let bn = &sk.bones[k];
        let mut bs = bn.basis;
        if let Some(f) = f {
            for c in &bn.curves {
                if let Some((_, prop)) = anim::bone_path(&c.path) {
                    bs.set(prop, c.index, c.eval(f));
                }
            }
        }
        let basis = if posed { bs.matrix() } else { IDENTITY };
        if bn.parent < 0 {
            ctx.sp.bone(&mul(&mul(&ctx.world(sk.obj, f), &bn.arm_mat), &basis))
        } else {
            ctx.sp.fix(&mul(&mul(&inv(&sk.bones[bn.parent as usize].arm_mat), &bn.arm_mat), &basis))
        }
    };
    for sk in &skels {
        let oname = ctx.objs[sk.obj].name.clone();
        for (k, bn) in sk.bones.iter().enumerate() {
            let bind = decompose(&bone_local_ir(&ctx, sk, k, None, false), &mut ctx.t, &format!("{oname}: bone {}", bn.name));
            let rest = decompose(&bone_local_ir(&ctx, sk, k, None, true), &mut ctx.t, &format!("{oname}: bone {}", bn.name));
            w.add_bone(
                sk.handle,
                &BoneArgs {
                    id: k as u32,
                    parent_index: bn.parent,
                    name: &bn.name,
                    rest_local: rig(&rest),
                    bind_local: rig(&bind),
                    length: bn.length * ctx.sp.u,
                    roll: bn.roll,
                    deform: bn.deform,
                    role: 0,
                },
            )?;
        }
    }

    // Meshes and nodes, parents first.
    let mut order: Vec<usize> = Vec::new();
    let mut placed = vec![false; ctx.objs.len()];
    while order.len() < ctx.objs.len() {
        let before = order.len();
        for i in 0..ctx.objs.len() {
            if !placed[i] && ctx.objs[i].parent.is_none_or(|p| placed[p]) {
                placed[i] = true;
                order.push(i);
            }
        }
        if order.len() == before {
            break;
        }
    }
    let mut materials: HashMap<u64, i32> = HashMap::new();
    let mut images: HashMap<u64, i32> = HashMap::new();
    let mut plain_meshes: HashMap<usize, (i32, Vec<Option<usize>>)> = HashMap::new();
    let mut morph_users: Vec<(i32, usize, Vec<String>, Vec<f32>)> = Vec::new(); // (mesh handle, Key at, morph names, defaults)
    let mut key_curves: HashMap<usize, (usize, String, Vec<Curve>)> = HashMap::new();
    let mut skinned_meshes: Vec<(usize, i32)> = Vec::new();
    let mut attr_skipped: BTreeSet<String> = BTreeSet::new();
    let mut encoded_normals: Vec<String> = Vec::new();
    let mut sharp_edges: Vec<String> = Vec::new();
    let mut nodes_extra: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut mat_notes: Vec<String> = Vec::new();
    let mut weight_drop: BTreeSet<String> = BTreeSet::new();
    let mut vg_masks: Vec<String> = Vec::new();
    for (n_done, &i) in order.iter().enumerate() {
        if n_done % 64 == 0 {
            host.checkpoint(0.3 + 0.5 * n_done as f32 / order.len().max(1) as f32, "building objects")?;
        }
        let o = ctx.objs[i].s;
        let name = ctx.objs[i].name.clone();
        let skin = ctx.objs[i].skin_arm.and_then(|a| skel_of.get(&a).copied());
        // A mesh object parented to a bone is bound rigidly to that bone
        // (every vertex weight 1, bound at the rest pose), so it follows the
        // bone as in Blender. Not when the object has its own transform
        // animation, which a skinned (scene-space) mesh cannot carry.
        let rigid: Option<(usize, usize)> = match (skin, ctx.objs[i].partype, ctx.objs[i].parent, ctx.objs[i].kind) {
            (None, 7, Some(p), ObKind::Mesh) if ctx.objs[i].curves.is_empty() => {
                skel_of.get(&p).and_then(|&si| skels[si].by_name.get(&ctx.objs[i].parsubstr).map(|&k| (si, k)))
            }
            _ => None,
        };
        let mut mesh_h = -1;
        let mut skel_h = -1;
        if ctx.objs[i].kind == ObKind::Mesh
            && let Some(me) = o.to("data", "Mesh")
        {
            let me_key = me.at;
            let reuse = if skin.is_none() && rigid.is_none() { plain_meshes.get(&me_key).cloned() } else { None };
            if let Some((hdl, _)) = reuse {
                mesh_h = hdl;
            } else {
                let md = mesh::read(b, &me);
                for p in &md.problems {
                    ctx.t.add(RIG_CAT_WARNING, RIG_SEV_MEDIUM, "BLEND_MESH_DATA", format!("{name}: {p}"));
                }
                for s in &md.skipped {
                    attr_skipped.insert(format!("{name}: {s}"));
                }
                if md.encoded_normals {
                    encoded_normals.push(name.clone());
                }
                if md.sharp_edges && md.normals.is_none() {
                    sharp_edges.push(name.clone());
                }
                let xf = match (skin, rigid) {
                    (Some(_), _) => ctx.world(i, None),
                    (None, Some((si, k))) => {
                        // Blender's bone parent: armature world * bone matrix * tail offset.
                        let bn = &skels[si].bones[k];
                        let at_rest = mul(&mul(&ctx.world(skels[si].obj, None), &bn.arm_mat), &trans_m([0.0, bn.length, 0.0]));
                        mul(&at_rest, &mul(&ctx.objs[i].parentinv, &ctx.local(i, None)))
                    }
                    (None, None) => IDENTITY,
                };
                match build_mesh(&md, &xf, &ctx.sp) {
                    None => ctx.t.add(RIG_CAT_DROPPED, RIG_SEV_MEDIUM, "BLEND_MESH_EMPTY", format!("{name}: the mesh has no faces; imported as an empty node")),
                    Some(out) => {
                        let hdl = w.add_mesh(&me.id_name(), &out.positions, &out.indices)?;
                        if let Some(n) = &out.normals {
                            w.set_vertex_attr(hdl, RIG_ATTR_NORMAL, 0, n)?;
                        }
                        for (k, uv) in out.uvs.iter().enumerate() {
                            w.set_vertex_attr(hdl, RIG_ATTR_UV, k as u32, uv)?;
                        }
                        for (k, col) in out.colors.iter().enumerate() {
                            w.set_vertex_attr(hdl, RIG_ATTR_COLOR, k as u32, col)?;
                        }
                        // Materials.
                        let mut slots = Vec::new();
                        for &(start, count, slot) in &out.submeshes {
                            let mp = slot_material(b, &o, &me, slot);
                            let mh = if mp == 0 {
                                -1
                            } else if let Some(&m) = materials.get(&mp) {
                                m
                            } else if let Some(ms) = b.deref(mp, "Material") {
                                let mat = material::read(b, &ms);
                                let mh = add_material(w, b, &mat, &mut images, base_dir, &mut ctx.t)?;
                                if !mat.extra_nodes.is_empty() {
                                    nodes_extra.insert(mat.name.clone(), mat.extra_nodes.clone());
                                }
                                if !mat.unmapped_links.is_empty() {
                                    mat_notes.push(format!("{} ({})", mat.name, mat.unmapped_links.join(", ")));
                                }
                                if mat.no_principled {
                                    mat_notes.push(format!("{} (no Principled BSDF node)", mat.name));
                                }
                                materials.insert(mp, mh);
                                mh
                            } else {
                                -1
                            };
                            w.add_submesh(hdl, start, count, mh)?;
                            slots.push(Some(slot));
                        }
                        // Shape keys.
                        if let Some(key) = me.to("key", "Key") {
                            let ks = mesh::keys(b, &key, md.positions.len());
                            if !ks.relative {
                                ctx.t.add(
                                    RIG_CAT_DROPPED,
                                    RIG_SEV_MEDIUM,
                                    "BLEND_SHAPE_KEYS_ABSOLUTE",
                                    format!("{name}: absolute shape keys (evaluated by time) are not imported"),
                                );
                            } else {
                                let lin = mul(&ctx.sp.c, &scale_m([ctx.sp.u; 3]));
                                let lin = mul(&lin, &xf);
                                let mut names = Vec::new();
                                let mut defaults = Vec::new();
                                for (k, kb) in ks.blocks.iter().enumerate() {
                                    if k == ks.reference {
                                        continue;
                                    }
                                    let Some(rel) = ks.blocks.get(kb.relative_to).filter(|r| r.positions.len() == md.positions.len()) else { continue };
                                    if kb.positions.len() != md.positions.len() {
                                        ctx.t.add(
                                            RIG_CAT_DROPPED,
                                            RIG_SEV_MEDIUM,
                                            "BLEND_SHAPE_KEY_BAD",
                                            format!("{name}: shape key '{}' has the wrong point count; dropped", kb.name),
                                        );
                                        continue;
                                    }
                                    let d: Vec<[f32; 3]> = out
                                        .vert_of
                                        .iter()
                                        .map(|&v| {
                                            let (a, r) = (kb.positions[v as usize], rel.positions[v as usize]);
                                            linear(&lin, [a[0] - r[0], a[1] - r[1], a[2] - r[2]]).map(|x| x as f32)
                                        })
                                        .collect();
                                    if !kb.vgroup.is_empty() {
                                        vg_masks.push(format!("{name}: {} ({})", kb.name, kb.vgroup));
                                    }
                                    let value = if kb.muted { 0.0 } else { kb.value };
                                    w.add_morph(hdl, &kb.name, &d, None, value)?;
                                    names.push(kb.name.clone());
                                    defaults.push(value);
                                }
                                if !names.is_empty() {
                                    morph_users.push((hdl, key.at, names, defaults));
                                    if let Some(adt) = key.to("adt", "AnimData")
                                        && let Some((ak, aname, curves)) = adt_curves(&adt, &format!("{name} (shape keys)"), &mut drivers, &mut nla, &mut notes)
                                    {
                                        assigned.insert(ak);
                                        key_curves.entry(key.at).or_insert((ak, aname, curves));
                                    }
                                }
                            }
                        }
                        // Skin.
                        if let Some(si) = skin {
                            let sk = &mut skels[si];
                            sk.referenced = true;
                            let groups: Vec<String> = {
                                let l = me.list("vertex_group_names", "bDeformGroup");
                                let l = if l.is_empty() { o.list("defbase", "bDeformGroup") } else { l };
                                l.iter().map(|g| g.str("name")).collect()
                            };
                            let mut counts = Vec::with_capacity(out.vert_of.len());
                            let mut bones = Vec::new();
                            let mut wts = Vec::new();
                            let mut renormalised = 0usize;
                            for &v in &out.vert_of {
                                let mut n = 0u32;
                                let first = wts.len();
                                for &(g, wt) in md.dverts.get(v as usize).map_or(&[][..], |d| &d[..]) {
                                    let Some(gname) = usize::try_from(g).ok().and_then(|g| groups.get(g)) else { continue };
                                    match sk.by_name.get(gname) {
                                        Some(&k) if sk.bones[k].deform => {
                                            if wt > 0.0 && wt.is_finite() {
                                                bones.push(k as u32);
                                                wts.push(wt);
                                                n += 1;
                                            }
                                        }
                                        Some(_) => {}
                                        None => {
                                            weight_drop.insert(format!("{name}: {gname}"));
                                        }
                                    }
                                }
                                // The Armature modifier divides by the total
                                // weight of the vertex's deforming groups.
                                let sum: f32 = wts[first..].iter().sum();
                                if n > 0 && (sum - 1.0).abs() > 1e-4 {
                                    renormalised += 1;
                                    for x in &mut wts[first..] {
                                        *x /= sum;
                                    }
                                }
                                counts.push(n);
                            }
                            if renormalised > 0 {
                                ctx.t.add(
                                    RIG_CAT_CONVERTED,
                                    RIG_SEV_INFO,
                                    "BLEND_WEIGHTS_NORMALIZED",
                                    format!("{name}: {renormalised} vertex weight set(s) scaled to sum to 1 (Blender's Armature modifier divides by the weight total)"),
                                );
                            }
                            let ibms: Vec<[f64; 16]> = (0..sk.bones.len()).map(|k| inv(&ctx.sp.bone(&bone_world_blender(&ctx, sk, k, None, false)))).collect();
                            w.set_skin(hdl, sk.handle, &counts, &bones, &wts, &ibms)?;
                            skel_h = sk.handle;
                            skinned_meshes.push((i, hdl));
                        } else if let Some((si, k)) = rigid {
                            let sk = &mut skels[si];
                            sk.referenced = true;
                            let n = out.vert_of.len();
                            let ibms: Vec<[f64; 16]> = (0..sk.bones.len()).map(|j| inv(&ctx.sp.bone(&bone_world_blender(&ctx, sk, j, None, false)))).collect();
                            w.set_skin(hdl, sk.handle, &vec![1u32; n], &vec![k as u32; n], &vec![1.0f32; n], &ibms)?;
                            skel_h = sk.handle;
                            skinned_meshes.push((i, hdl));
                            ctx.t.add(
                                RIG_CAT_CONVERTED,
                                RIG_SEV_INFO,
                                "BLEND_BONE_PARENT_RIGID",
                                format!("{name}: parented to bone '{}'; bound rigidly to it (weight 1) so it follows the bone", ctx.objs[i].parsubstr),
                            );
                            // Treated as skinned from here on (scene-space vertices).
                            ctx.objs[i].skin_arm = Some(sk.obj);
                        } else {
                            plain_meshes.insert(me_key, (hdl, slots));
                        }
                        mesh_h = hdl;
                    }
                }
            }
        }

        // Node placement.
        let parent = ctx.objs[i].parent;
        let skinned = skel_h >= 0;
        let bone_parent = ctx.objs[i].partype == 7 && parent.is_some() && !skinned;
        let parent_rerooted_skinned = parent.is_some_and(|p| {
            ctx.objs[p].rerooted && ctx.objs[p].skin_arm.is_some() && ctx.objs[p].node >= 0 && skel_of.contains_key(&ctx.objs[p].skin_arm.unwrap_or(usize::MAX))
        });
        let (ir_parent, local) = if skinned {
            if parent.is_some() {
                ctx.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_INFO,
                    "BLEND_SKINNED_MESH_REROOTED",
                    "skinned mesh objects become identity root nodes with world-space vertices (skinning is in scene space)",
                );
            }
            ctx.objs[i].rerooted = true;
            (-1, IDENTITY)
        } else if bone_parent || parent_rerooted_skinned || parent.is_some_and(|p| ctx.objs[p].node < 0) {
            if bone_parent {
                ctx.t.add(
                    RIG_CAT_CONVERTED,
                    RIG_SEV_LOW,
                    "BLEND_BONE_PARENT",
                    format!(
                        "{name}: parented to bone '{}'; imported as a root node at its saved world transform with its own animation (it does not follow the bone's animation)",
                        ctx.objs[i].parsubstr
                    ),
                );
            }
            ctx.objs[i].rerooted = true;
            (-1, ctx.sp.conj(&ctx.world(i, None)))
        } else {
            let pn = parent.map_or(-1, |p| ctx.objs[p].node);
            let l = mul(&ctx.objs[i].parentinv, &ctx.local(i, None));
            (pn, if parent.is_some() { ctx.sp.conj(&l) } else { ctx.sp.conj(&ctx.local(i, None)) })
        };
        let trs = decompose(&local, &mut ctx.t, &name);
        ctx.objs[i].node = w.add_node(&name, ir_parent, rig(&trs), mesh_h, skel_h)?;
    }
    // Skeletons with no skinned mesh get their own identity root node.
    for sk in &skels {
        if !sk.referenced {
            w.add_node(&format!("{}.skeleton", ctx.objs[sk.obj].name), -1, RigTrs::IDENTITY, -1, sk.handle)?;
        }
    }
    // Bone constraints as rig constraints.
    let bc = bone_constraints(&ctx, &skels, &skel_of);
    if !bc.records.is_empty() {
        let rig = serde_json::json!({ "schema": RIG_DATA_SCHEMA, "rig": { "constraints": bc.records } });
        match w.set_rig_json(&rig.to_string()) {
            // Rejected parts are reported by the host.
            Ok(()) | Err(RIG_ERR_INVALID) | Err(RIG_ERR_UNSUPPORTED) => {}
            Err(e) => return Err(e),
        }
        ctx.t.add(
            RIG_CAT_CONVERTED,
            RIG_SEV_INFO,
            "BLEND_CONSTRAINTS_MAPPED",
            format!("{} bone constraint(s) imported as rig constraints, evaluated by Bonewrite on top of the pose: {}", bc.mapped.len(), listed(&bc.mapped)),
        );
    }
    for a in &bc.approximated {
        ctx.t.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "BLEND_CONSTRAINT_APPROXIMATED", a.clone());
    }
    if !bc.ignored.is_empty() {
        ctx.t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "BLEND_CONSTRAINTS_IGNORED",
            format!("{} bone constraint(s) not imported; their effect is not in the rest pose or the clips: {}", bc.ignored.len(), listed(&bc.ignored)),
        );
    }
    host.checkpoint(0.85, "reading animation")?;

    // Clips.
    let mut clip_of: BTreeMap<usize, i32> = BTreeMap::new();
    let mut get_clip = |w: &mut SceneWriter, key: usize, name: &str| -> Result<i32, i32> {
        if let Some(&c) = clip_of.get(&key) {
            return Ok(c);
        }
        let c = w.add_animation(name)?;
        clip_of.insert(key, c);
        Ok(c)
    };
    let mut negative = false;
    let mut times_of = |frames: &[f64]| -> Vec<f32> {
        if frames.first().is_some_and(|&f| f < 0.0) {
            negative = true;
        }
        frames.iter().map(|&f| (f / ctx.fps) as f32).collect()
    };
    let mut easing = false;
    let mut fmods = false;
    if opt.animations {
        // Object transforms.
        for i in 0..ctx.objs.len() {
            let (Some(key), node) = (ctx.objs[i].action, ctx.objs[i].node) else { continue };
            if node < 0 || ctx.objs[i].curves.is_empty() {
                continue;
            }
            let name = ctx.objs[i].name.clone();
            if ctx.objs[i].rerooted && ctx.objs[i].skin_arm.is_some() {
                ctx.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "BLEND_SKINNED_OBJECT_ANIMATION",
                    format!("{name}: transform animation of a skinned mesh object is not imported (the mesh is skinned in scene space)"),
                );
                continue;
            }
            let curves: Vec<&Curve> = ctx.objs[i].curves.iter().collect();
            easing |= curves.iter().any(|c| c.has_easing());
            fmods |= curves.iter().any(|c| c.modifiers > 0);
            let rot = curves.iter().any(|c| is_rotation(&c.path));
            let step = curves.iter().all(|c| c.all_constant());
            let frames = sample_frames(&curves, rot && !step, ctx.fps);
            let rerooted = ctx.objs[i].rerooted;
            let mut tr = Vec::new();
            let mut ro = Vec::new();
            let mut sc = Vec::new();
            for &f in &frames {
                let m = if rerooted || ctx.objs[i].parent.is_none() {
                    if rerooted { ctx.sp.conj(&ctx.world(i, Some(f))) } else { ctx.sp.conj(&ctx.local(i, Some(f))) }
                } else {
                    ctx.sp.conj(&mul(&ctx.objs[i].parentinv, &ctx.local(i, Some(f))))
                };
                let x = decompose(&m, &mut ctx.t, &name);
                tr.extend(x.t.map(|v| v as f32));
                ro.extend(x.r.map(|v| v as f32));
                sc.extend(x.s.map(|v| v as f32));
            }
            if !all_finite(&[&tr, &ro, &sc]) {
                ctx.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "BLEND_ANIMATION_INVALID",
                    format!("{name}: the animation evaluates to non-finite values; not imported"),
                );
                continue;
            }
            let clip = get_clip(w, key, &actions.get(&key).map_or_else(|| "Action".to_string(), |a| a.0.clone()))?;
            let times = times_of(&frames);
            let interp = if step { RIG_INTERP_STEP } else { RIG_INTERP_LINEAR };
            for (path, vals) in [(RIG_ANIM_PATH_TRANSLATION, &tr), (RIG_ANIM_PATH_ROTATION, &ro), (RIG_ANIM_PATH_SCALE, &sc)] {
                w.add_anim_channel(
                    clip,
                    &ChannelInfo { target_kind: RIG_ANIM_TARGET_NODE, target: node, bone: -1, path, interpolation: interp, times: &times, values: vals },
                )?;
            }
        }
        // Bones (root bones also follow the armature object's animation).
        for sk in &skels {
            let arm_chain = ctx.animated_chain(sk.obj);
            let arm_key = ctx.objs[sk.obj].action.or_else(|| arm_chain.iter().find_map(|&j| ctx.objs[j].action));
            let Some(key) = arm_key else { continue };
            let arm_curves: Vec<&Curve> = arm_chain.iter().flat_map(|&j| ctx.objs[j].curves.iter()).collect();
            for (k, bn) in sk.bones.iter().enumerate() {
                let mut curves: Vec<&Curve> = bn.curves.iter().collect();
                if bn.parent < 0 {
                    curves.extend(arm_curves.iter().copied());
                }
                if curves.is_empty() {
                    continue;
                }
                easing |= curves.iter().any(|c| c.has_easing());
                fmods |= curves.iter().any(|c| c.modifiers > 0);
                let step = curves.iter().all(|c| c.all_constant());
                let rot = curves.iter().any(|c| is_rotation(&c.path) || anim::bone_path(&c.path).is_some_and(|(_, p)| is_rotation(p)));
                let frames = sample_frames(&curves, (rot || bn.parent < 0 && !arm_curves.is_empty()) && !step, ctx.fps);
                let mut tr = Vec::new();
                let mut ro = Vec::new();
                let mut sc = Vec::new();
                let what = format!("{}: bone {}", ctx.objs[sk.obj].name, bn.name);
                for &f in &frames {
                    let x = decompose(&bone_local_ir(&ctx, sk, k, Some(f), true), &mut ctx.t, &what);
                    tr.extend(x.t.map(|v| v as f32));
                    ro.extend(x.r.map(|v| v as f32));
                    sc.extend(x.s.map(|v| v as f32));
                }
                if !all_finite(&[&tr, &ro, &sc]) {
                    ctx.t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "BLEND_ANIMATION_INVALID",
                        format!("{what}: the animation evaluates to non-finite values; not imported"),
                    );
                    continue;
                }
                let clip = get_clip(w, key, &actions.get(&key).map_or_else(|| "Action".to_string(), |a| a.0.clone()))?;
                let times = times_of(&frames);
                let interp = if step { RIG_INTERP_STEP } else { RIG_INTERP_LINEAR };
                for (path, vals) in [(RIG_ANIM_PATH_TRANSLATION, &tr), (RIG_ANIM_PATH_ROTATION, &ro), (RIG_ANIM_PATH_SCALE, &sc)] {
                    w.add_anim_channel(
                        clip,
                        &ChannelInfo {
                            target_kind: RIG_ANIM_TARGET_BONE,
                            target: sk.handle,
                            bone: k as i32,
                            path,
                            interpolation: interp,
                            times: &times,
                            values: vals,
                        },
                    )?;
                }
            }
        }
        // Shape-key values.
        for (hdl, kat, names, defaults) in &morph_users {
            let Some((ak, aname, curves)) = key_curves.get(kat) else { continue };
            let mut by_morph: Vec<Option<&Curve>> = vec![None; names.len()];
            for c in curves {
                match anim::key_block_path(&c.path) {
                    Some((kb, "value")) => {
                        if let Some(m) = names.iter().position(|n| *n == kb) {
                            by_morph[m] = Some(c);
                        }
                    }
                    _ => {
                        unmapped_paths.insert(c.path.clone());
                    }
                }
            }
            let used: Vec<&Curve> = by_morph.iter().flatten().copied().collect();
            if used.is_empty() {
                continue;
            }
            easing |= used.iter().any(|c| c.has_easing());
            fmods |= used.iter().any(|c| c.modifiers > 0);
            let step = used.iter().all(|c| c.all_constant());
            let frames = sample_frames(&used, false, ctx.fps);
            let mut vals = Vec::with_capacity(frames.len() * names.len());
            for &f in &frames {
                for (m, c) in by_morph.iter().enumerate() {
                    vals.push(c.map_or(defaults[m], |c| c.eval(f) as f32));
                }
            }
            if !all_finite(&[&vals]) {
                ctx.t.add(
                    RIG_CAT_DROPPED,
                    RIG_SEV_MEDIUM,
                    "BLEND_ANIMATION_INVALID",
                    format!("shape-key action '{aname}' evaluates to non-finite values; not imported"),
                );
                continue;
            }
            let clip = get_clip(w, *ak, aname)?;
            let times = times_of(&frames);
            w.add_anim_channel(
                clip,
                &ChannelInfo {
                    target_kind: RIG_ANIM_TARGET_MORPH,
                    target: *hdl,
                    bone: -1,
                    path: RIG_ANIM_PATH_WEIGHTS,
                    interpolation: if step { RIG_INTERP_STEP } else { RIG_INTERP_LINEAR },
                    times: &times,
                    values: &vals,
                },
            )?;
        }
    }
    let n_clips = clip_of.len();
    let mut t = std::mem::take(&mut ctx.t);
    if n_clips > 0 {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BLEND_ACTIONS_SAMPLED", format!("{n_clips} action(s) imported as clips: F-curves sampled at every key and at every frame where the result is not linear between keys ({fps} fps; time = frame / fps)"));
    }
    if negative {
        t.add(RIG_CAT_WARNING, RIG_SEV_LOW, "BLEND_NEGATIVE_FRAMES", "some keys are at negative frames; their times are negative");
    }
    if easing {
        t.add(RIG_CAT_APPROXIMATED, RIG_SEV_LOW, "BLEND_FCURVE_EASING", "keys with easing interpolation (sine, bounce, elastic, ...) are evaluated as linear");
    }
    if fmods {
        t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "BLEND_FCURVE_MODIFIERS", "F-curve modifiers (noise, cycles, ...) are not applied");
    }
    let unassigned: Vec<String> = b.ids(b"AC").iter().filter(|a| !assigned.contains(&a.at)).map(|a| a.id_name()).collect();
    if !unassigned.is_empty() && opt.animations {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "BLEND_ACTIONS_UNASSIGNED",
            format!("{} action(s) not assigned to any object are not imported: {}", unassigned.len(), listed(&unassigned)),
        );
    }
    if !opt.animations && !b.ids(b"AC").is_empty() {
        t.add(RIG_CAT_DROPPED, RIG_SEV_INFO, "BLEND_ANIMATION_SKIPPED", "actions not imported (import option animations = false)");
    }
    if !unmapped_paths.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "BLEND_FCURVES_UNMAPPED",
            format!("F-curves of properties with no IR equivalent not imported: {}", listed(&unmapped_paths.into_iter().collect::<Vec<_>>())),
        );
    }
    if !drivers.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_MEDIUM,
            "BLEND_DRIVERS_IGNORED",
            format!("{} driver(s) not imported (their saved values are kept): {}", drivers.len(), listed(&drivers)),
        );
    }
    if !nla.is_empty() {
        t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "BLEND_NLA_IGNORED", format!("NLA tracks not imported (only the active action is): {}", listed(&nla)));
    }
    for n in notes {
        t.add(RIG_CAT_DROPPED, RIG_SEV_LOW, "BLEND_ACTION_LAYERS", n);
    }
    if !attr_skipped.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "BLEND_ATTRIBUTES_IGNORED",
            format!("mesh attributes with no IR equivalent: {}", listed(&attr_skipped.into_iter().collect::<Vec<_>>())),
        );
    }
    if !encoded_normals.is_empty() {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "BLEND_CUSTOM_NORMALS_ENCODED",
            format!("custom split normals stored in Blender's encoded corner-space form are not decoded; normals are recomputed: {}", listed(&encoded_normals)),
        );
    }
    if !sharp_edges.is_empty() {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "BLEND_SHARP_EDGES",
            format!("sharp edges do not split the shading (flat faces do): {}", listed(&sharp_edges)),
        );
    }
    if !nodes_extra.is_empty() {
        let l: Vec<String> = nodes_extra.iter().map(|(m, n)| format!("{m} ({})", n.join(", "))).collect();
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "BLEND_MATERIAL_NODES",
            format!("material node trees reduced to their Principled BSDF inputs and image textures; other nodes not evaluated: {}", listed(&l)),
        );
    }
    if !mat_notes.is_empty() {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_LOW,
            "BLEND_MATERIAL_INPUTS",
            format!("material inputs driven by unsupported links use their default values: {}", listed(&mat_notes)),
        );
    }
    if !weight_drop.is_empty() {
        t.add(
            RIG_CAT_DROPPED,
            RIG_SEV_LOW,
            "BLEND_VERTEX_GROUPS_UNUSED",
            format!("vertex groups with no matching bone (not skin weights): {}", listed(&weight_drop.into_iter().collect::<Vec<_>>())),
        );
    }
    if !vg_masks.is_empty() {
        t.add(
            RIG_CAT_APPROXIMATED,
            RIG_SEV_MEDIUM,
            "BLEND_SHAPE_KEY_VERTEX_GROUP",
            format!("shape keys limited by a vertex group are imported unmasked: {}", listed(&vg_masks)),
        );
    }
    if !skinned_meshes.is_empty() {
        t.add(RIG_CAT_CONVERTED, RIG_SEV_INFO, "BLEND_SKINNED", format!("{} mesh object(s) skinned from vertex groups", skinned_meshes.len()));
    }
    t.flush(w);
    Ok(())
}

fn add_material(
    w: &mut SceneWriter,
    b: &Blend,
    m: &material::Mat,
    images: &mut HashMap<u64, i32>,
    base_dir: &std::path::Path,
    t: &mut Tally,
) -> Result<i32, i32> {
    let mut base = m.base_color;
    if m.base_image.is_some() {
        base = [1.0, 1.0, 1.0, base[3]];
    }
    let h = w.add_material(&m.name, base, m.metallic.clamp(0.0, 1.0), m.roughness.clamp(0.0, 1.0))?;
    let mut ext = RigMaterialExt { emissive_factor: m.emissive, ..RigMaterialExt::default() };
    if base[3] < 1.0 || m.alpha_linked {
        ext.alpha_mode = RIG_ALPHA_BLEND;
    }
    if let Some((_, s)) = m.normal_image {
        ext.normal_scale = s;
    }
    w.set_material_ext(h, &ext)?;
    for (slot, img) in [(RIG_TEX_BASE_COLOR, m.base_image), (RIG_TEX_NORMAL, m.normal_image.map(|x| x.0))] {
        let Some(ip) = img else { continue };
        let ih = match images.get(&ip) {
            Some(&ih) => ih,
            None => {
                let Some(im) = b.deref(ip, "Image") else { continue };
                let info = material::image(b, &im);
                let rel = info.path.strip_prefix("//").and_then(path_relative_safe);
                let base_name = info.path.replace('\\', "/").rsplit('/').next().unwrap_or("").to_string();
                let mut data = info.packed.clone();
                if data.is_none() {
                    for cand in [rel.clone(), path_relative_safe(&base_name)].into_iter().flatten() {
                        if let Some(p) = base_dir.join(&cand).to_str()
                            && let Ok(bytes) = w.host().read_file(p)
                            && !bytes.is_empty()
                        {
                            data = Some(bytes);
                            break;
                        }
                    }
                }
                let missing = data.is_none();
                let bytes = data.unwrap_or_default();
                let uri = if info.packed.is_some() { None } else { rel.clone().or_else(|| (!base_name.is_empty()).then(|| base_name.clone())) };
                let ih = w.add_image(&ImageInfo { name: info.name.clone(), mime_type: String::new(), data: &bytes, uri })?;
                if info.packed.is_some() {
                    t.packed_images.push(info.name.clone());
                } else if missing {
                    t.add(
                        RIG_CAT_DROPPED,
                        RIG_SEV_MEDIUM,
                        "BLEND_IMAGE_MISSING",
                        format!("image '{}' ({}) is neither packed nor found next to the .blend file; kept without pixels (uri only)", info.name, info.path),
                    );
                }
                images.insert(ip, ih);
                ih
            }
        };
        w.set_material_texture(h, slot, &RigTextureDesc::new(ih))?;
    }
    Ok(h)
}
