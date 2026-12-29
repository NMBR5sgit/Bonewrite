//! Save a skeleton as a user template (ADR-0073).
//!
//! The skeleton becomes an ADR-0021 template that generates the same
//! skeleton at the same size: one module per connected chain (a chain
//! breaks at branches, gaps and changes of side, role, deform, tags or
//! display), attached to its parent module with `module@N`. Joints chosen
//! as landmarks become landmark path points (so placing them fits the
//! template to a new model); the others are free points, which follow the
//! landmarks by inverse-distance weighting. A connected child chain starts
//! at an offset of zero from its parent's tail so it stays connected.
//! `reference_size` is the skeleton's height, so the default `size`
//! reproduces it.
//!
//! Two-bone, FABRIK and CCD IK whose target is a control bone at the chain
//! tip (or a point) become `ik` specs; limit-rotation, hinge, ball, slider,
//! fixed and point-aim constraints become module constraints. Everything a
//! template cannot carry (other constraints, custom shapes, joint limits,
//! envelopes, partner links, extensions, the exact roll) is listed in the
//! notes, never dropped silently. [`save_template`] validates the text with
//! the template parser and regenerates it to measure how far the result
//! is from the skeleton.

use std::collections::{BTreeMap, BTreeSet};

use bw_core::ops;
use bw_ir::{BoneDisplay, BoneSide, ConstraintKind, IrScene, IrSkeleton, Range, SkeletonId, Target as IrTarget};
use bw_math::{Vec3, length, mat4_inverse, mat4_transform_point, sub};

use crate::error::TemplateError;
use crate::fit::LandmarkPositions;
use crate::generate::{Target, generate};
use crate::model::{
    ConstraintSpec, DisplaySpec, ExportHints, FORMAT, FreePoint, IkKind, IkSpec, IkTarget, LandmarkDecl, Module, ModuleKind, NamingConvention, PathPoint,
    SegSel, SideSpec, Template, Weighting,
};
use crate::params::ParamValues;

/// Suffix of a tail joint in landmark lists (matches the fit tool).
pub const TAIL_SUFFIX: &str = "#tail";

/// Extension the generator writes on every bone.
const TEMPLATE_KEY: &str = "bonewrite:template";

/// Folder of user templates under the user data folder
/// (`<user data>/templates`); Studio lists them in Workflows > Templates.
pub const USER_TEMPLATE_DIR: &str = "templates";

/// A template id from any text: lowercase letters, digits, `_` and `-`
/// (other characters become `_`); `template` when nothing is left.
pub fn template_id(s: &str) -> String {
    let id: String = s.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '_' }).collect();
    if id.trim_matches('_').is_empty() { "template".to_string() } else { id }
}

/// Write `saved` as `<dir>/<id>.toml` (creating `dir`); refuses to replace
/// an existing file unless `overwrite`. Returns the path.
pub fn write_template(dir: &std::path::Path, saved: &SavedTemplate, overwrite: bool) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.toml", saved.template.id));
    if path.exists() && !overwrite {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} already exists", path.display())));
    }
    std::fs::write(&path, saved.text.as_bytes())?;
    Ok(path)
}

/// A saved template and what it could not carry.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedTemplate {
    pub template: Template,
    /// TOML text, already validated by [`Template::parse`].
    pub text: String,
    /// Largest distance between a joint of the skeleton and the same joint
    /// of the regenerated one (default size, no landmarks placed).
    pub max_joint_error: f64,
    /// What the template cannot reproduce exactly.
    pub notes: Vec<String>,
}

fn target_err(m: impl Into<String>) -> TemplateError {
    TemplateError::Target { message: m.into() }
}

/// `[A-Za-z0-9_]` only (module ids); never empty.
fn ident(s: &str) -> String {
    let mut out: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if out.is_empty() {
        out.push('m');
    }
    out
}

/// A landmark name: letters, digits, `_`, `.`, `-`.
fn landmark_ident(s: &str) -> String {
    let out: String =
        s.replace(TAIL_SUFFIX, "_tail").chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' }).collect();
    if out.is_empty() { "landmark".to_string() } else { out }
}

fn unique(base: String, taken: &mut BTreeSet<String>) -> String {
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    taken.insert(name.clone());
    name
}

fn side_spec(s: BoneSide) -> SideSpec {
    match s {
        BoneSide::None => SideSpec::None,
        BoneSide::Center => SideSpec::Center,
        BoneSide::Left => SideSpec::Left,
        BoneSide::Right => SideSpec::Right,
    }
}

fn kind_of(name: &str) -> Option<ModuleKind> {
    use ModuleKind::*;
    [Root, Body, Spine, Neck, Head, Jaw, Tail, Leg, Arm, Wing, Digit, Tentacle, Antenna, Mandible, Fin, Eye, Face, Wheel, Piston, HingeLink, Control, Generic]
        .into_iter()
        .find(|k| k.name() == name)
}

fn kind_for(b: &bw_ir::IrBone) -> ModuleKind {
    if let Some(k) = b.extensions.get(TEMPLATE_KEY).and_then(|e| e.get("kind")).and_then(|v| v.as_str()).and_then(kind_of) {
        return k;
    }
    if let Some(k) = b.semantic_tags.first().and_then(|t| kind_of(t)) {
        return k;
    }
    use bw_ir::BoneRole as R;
    match b.role {
        R::Root => ModuleKind::Root,
        R::Spine => ModuleKind::Spine,
        R::Tail => ModuleKind::Tail,
        R::Wing => ModuleKind::Wing,
        R::Digit => ModuleKind::Digit,
        R::Jaw => ModuleKind::Jaw,
        R::Eye => ModuleKind::Eye,
        R::Wheel => ModuleKind::Wheel,
        R::Piston => ModuleKind::Piston,
        R::Hinge => ModuleKind::HingeLink,
        _ if !b.deform => ModuleKind::Control,
        _ => ModuleKind::Generic,
    }
}

/// The naming convention most sided bone names follow.
fn detect_naming(sk: &IrSkeleton) -> NamingConvention {
    let score =
        |c: NamingConvention| sk.bones.iter().filter(|b| matches!(b.side, BoneSide::Left | BoneSide::Right) && b.name.ends_with(c.suffix(b.side))).count();
    NamingConvention::ALL.iter().map(|(_, c)| *c).fold(NamingConvention::DotUpper, |best, c| if score(c) > score(best) { c } else { best })
}

/// Bones `a` (parent) and `b` (child) can share a module.
fn compatible(sk: &IrSkeleton, a: usize, b: usize, naming: NamingConvention) -> bool {
    let (x, y) = (&sk.bones[a], &sk.bones[b]);
    let suffixed = |bone: &bw_ir::IrBone| matches!(bone.side, BoneSide::Left | BoneSide::Right) && bone.name.ends_with(naming.suffix(bone.side));
    let ext = |bone: &bw_ir::IrBone| bone.extensions.get(TEMPLATE_KEY).and_then(|e| e.get("module")).cloned();
    x.side == y.side
        && x.role == y.role
        && x.deform == y.deform
        && x.semantic_tags == y.semantic_tags
        && x.display.shape == y.display.shape
        && x.display.size == y.display.size
        && x.display.color == y.display.color
        && suffixed(x) == suffixed(y)
        && ext(x) == ext(y)
}

struct Chain {
    bones: Vec<usize>,
    /// Module index and 1-based segment the chain hangs from.
    parent: Option<(usize, usize)>,
    connected: bool,
}

/// Save skeleton `skeleton` of `scene` as template `id` (lowercase id) with
/// display name `name`. `landmarks` are joint names (`bone` = head,
/// `bone#tail` = tail) to expose as landmarks.
pub fn save_template(scene: &IrScene, skeleton: SkeletonId, id: &str, name: &str, landmarks: &[String]) -> Result<SavedTemplate, TemplateError> {
    let sk = scene.skeleton(skeleton).ok_or_else(|| target_err(format!("skeleton {skeleton} does not exist")))?;
    if sk.bones.is_empty() {
        return Err(target_err(format!("skeleton '{}' has no bones", sk.name)));
    }
    let parents: Vec<i32> = sk.bones.iter().map(|b| b.parent_index).collect();
    let order = ops::topo_order(&parents).ok_or_else(|| target_err(format!("skeleton '{}' has a parent cycle", sk.name)))?;
    let skel_inv = mat4_inverse(&ops::skeleton_world(scene, skeleton)).ok_or_else(|| target_err("the skeleton's node transform is not invertible"))?;
    let world = sk.world_rest_matrices();
    let heads: Vec<Vec3> = world.iter().map(|w| [w[12], w[13], w[14]]).collect();
    let tails: Vec<Vec3> = world.iter().zip(&sk.bones).map(|(w, b)| mat4_transform_point(w, [0.0, b.length, 0.0])).collect();
    let all: Vec<Vec3> = heads.iter().chain(&tails).copied().collect();
    let lo = all.iter().fold([f64::INFINITY; 3], |a, p| [a[0].min(p[0]), a[1].min(p[1]), a[2].min(p[2])]);
    let hi = all.iter().fold([f64::NEG_INFINITY; 3], |a, p| [a[0].max(p[0]), a[1].max(p[1]), a[2].max(p[2])]);
    let ext = sub(hi, lo);
    let height = if ext[1] > 1e-6 { ext[1] } else { ext.iter().copied().fold(0.0, f64::max) };
    let reference_size = if height > 1e-6 { height } else { 1.0 };
    let eps = 1e-6 * reference_size.max(1.0);
    let naming = detect_naming(sk);
    let mut notes = Vec::new();
    let parent = |i: usize| usize::try_from(sk.bones[i].parent_index).ok();
    let children = |i: usize| -> Vec<usize> { sk.bones.iter().enumerate().filter(|(_, b)| b.parent_index == i as i32).map(|(c, _)| c).collect() };

    // Control bones an IK spec recreates.
    let owned: Vec<&bw_ir::IrConstraint> = scene.rig.constraints.iter().filter(|c| c.owner.skeleton == skeleton).collect();
    let targeted: BTreeMap<u32, usize> = owned.iter().flat_map(|c| c.kind.targets()).fold(BTreeMap::new(), |mut m, t| {
        if let IrTarget::Bone { skeleton: s, bone } = t
            && s == skeleton
        {
            *m.entry(bone).or_insert(0) += 1;
        }
        m
    });
    let mut ik_control: BTreeMap<u32, usize> = BTreeMap::new(); // constraint id -> control bone index
    for c in &owned {
        let target = match &c.kind {
            ConstraintKind::TwoBoneIk { target, .. } | ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } => *target,
            _ => continue,
        };
        let (IrTarget::Bone { skeleton: s, bone }, Some(o)) = (target, sk.index_of(c.owner.bone)) else { continue };
        let Some(ci) = sk.index_of(bone).filter(|_| s == skeleton) else { continue };
        let b = &sk.bones[ci];
        if !b.deform && children(ci).is_empty() && targeted.get(&bone) == Some(&1) && length(sub(heads[ci], tails[o])) <= eps {
            ik_control.insert(c.id, ci);
        }
    }
    let skipped: BTreeSet<usize> = ik_control.values().copied().collect();

    // Chains.
    let mut chains: Vec<Chain> = Vec::new();
    let mut chain_of: Vec<Option<(usize, usize)>> = vec![None; sk.bones.len()];
    let mut continued = vec![false; sk.bones.len()];
    for &i in &order {
        if skipped.contains(&i) {
            continue;
        }
        let p = parent(i).filter(|p| !skipped.contains(p));
        if let Some(p) = p
            && let Some((ci, k)) = chain_of[p]
            && k + 1 == chains[ci].bones.len()
            && !continued[p]
            && length(sub(tails[p], heads[i])) <= eps
            && compatible(sk, p, i, naming)
        {
            continued[p] = true;
            chains[ci].bones.push(i);
            chain_of[i] = Some((ci, k + 1));
            continue;
        }
        if parent(i).is_some() && p.is_none() {
            notes.push(format!("bone '{}' hangs from a control bone; it is attached to the template origin", sk.bones[i].name));
        }
        let parent_ref = p.and_then(|p| chain_of[p].map(|(ci, k)| (ci, k + 1)));
        let connected = p.is_some_and(|p| length(sub(tails[p], heads[i])) <= eps);
        chain_of[i] = Some((chains.len(), 0));
        chains.push(Chain { bones: vec![i], parent: parent_ref, connected });
    }

    // Landmarks.
    let mut lm_names: BTreeMap<String, String> = BTreeMap::new(); // joint key -> landmark name
    let mut lm_taken = BTreeSet::new();
    let mut lm_pos: BTreeMap<String, Vec3> = BTreeMap::new();
    let joint_key_head = |i: usize| format!("h{i}");
    let joint_key_tail = |i: usize| match children(i).into_iter().find(|&c| length(sub(heads[c], tails[i])) <= eps) {
        Some(c) => format!("h{c}"),
        None => format!("t{i}"),
    };
    for l in landmarks {
        let (key, pos) = if let Some(i) = sk.bones.iter().position(|b| b.name == *l) {
            (joint_key_head(i), heads[i])
        } else if let Some(i) = l.strip_suffix(TAIL_SUFFIX).and_then(|s| sk.bones.iter().position(|b| b.name == s)) {
            (joint_key_tail(i), tails[i])
        } else {
            return Err(TemplateError::Landmark {
                name: l.clone(),
                message: format!("not a joint of skeleton '{}' (use a bone name, or 'bone{TAIL_SUFFIX}')", sk.name),
            });
        };
        if lm_names.contains_key(&key) {
            continue;
        }
        let n = unique(landmark_ident(l), &mut lm_taken);
        lm_pos.insert(n.clone(), pos);
        lm_names.insert(key, n);
    }
    let point = |key: String, p: Vec3| -> PathPoint {
        match lm_names.get(&key) {
            Some(n) => PathPoint::Landmark(n.clone()),
            None => PathPoint::Free(FreePoint { at: p, fit: Vec::new() }),
        }
    };

    // Modules.
    let mut module_ids: Vec<String> = Vec::new();
    let mut id_taken = BTreeSet::new();
    let mut modules: Vec<Module> = Vec::new();
    let mut standards: BTreeSet<String> = BTreeSet::new();
    let mut max_influences = None;
    let mut extra_landmarks: Vec<(String, Vec3)> = Vec::new();
    for ch in &chains {
        let first = &sk.bones[ch.bones[0]];
        let tpl = first.extensions.get(TEMPLATE_KEY);
        let base = tpl.and_then(|e| e.get("module")).and_then(|v| v.as_str()).map(ident).unwrap_or_else(|| ident(naming_stem(&first.name, first.side, naming)));
        let mid = unique(base, &mut id_taken);
        module_ids.push(mid.clone());
        if max_influences.is_none() {
            max_influences = tpl.and_then(|e| e.get("max_influences")).and_then(serde_json::Value::as_u64).and_then(|n| u32::try_from(n).ok());
        }
        let kind = kind_for(first);
        let mut path = Vec::with_capacity(ch.bones.len() + 1);
        let head_key = joint_key_head(ch.bones[0]);
        path.push(match (lm_names.contains_key(&head_key), ch.connected && ch.parent.is_some()) {
            (false, true) => PathPoint::Offset([0.0; 3]),
            _ => point(head_key, heads[ch.bones[0]]),
        });
        for &b in &ch.bones {
            path.push(point(joint_key_tail(b), tails[b]));
        }
        let suffixed = matches!(first.side, BoneSide::Left | BoneSide::Right) && first.name.ends_with(naming.suffix(first.side));
        let side = if matches!(first.side, BoneSide::Left | BoneSide::Right) && !suffixed {
            notes.push(format!(
                "bone '{}' is {:?} but its name has no '{}' suffix; its chain is saved without a side",
                first.name,
                first.side,
                naming.suffix(first.side)
            ));
            SideSpec::None
        } else {
            side_spec(first.side)
        };
        let segment_names: Vec<String> = ch
            .bones
            .iter()
            .map(|&b| naming_stem(&sk.bones[b].name, if side == SideSpec::None { BoneSide::None } else { sk.bones[b].side }, naming).to_string())
            .collect();
        let mut tags: Vec<String> = first.semantic_tags.clone();
        tags.retain(|t| *t != kind.name() && *t != mid && *t != "control" && !t.trim().is_empty());
        let d = &first.display;
        let dd = BoneDisplay::default();
        let display = (d.shape != dd.shape || d.size != dd.size || d.color.is_some()).then_some(DisplaySpec {
            shape: (d.shape != dd.shape).then_some(d.shape),
            size: (d.size != dd.size && d.size.is_finite() && d.size > 0.0).then_some(d.size),
            color: d.color,
        });
        let mut standard_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, &b) in ch.bones.iter().enumerate() {
            for (std, n) in &sk.bones[b].standard_map {
                let v = standard_map.entry(std.clone()).or_insert_with(|| vec![String::new(); ch.bones.len()]);
                v[k] = n.clone();
                standards.insert(std.clone());
            }
        }
        let weighting = tpl.and_then(|e| e.get("weighting")).and_then(|v| v.as_str()).and_then(|w| match w {
            "rigid" => Some(Weighting::Rigid),
            "smooth" => Some(Weighting::Smooth),
            "envelope" => Some(Weighting::Envelope),
            _ => None,
        });
        modules.push(Module {
            id: mid,
            kind,
            name: None,
            when: None,
            attach: ch.parent.map(|(ci, seg)| format!("{}@{seg}", module_ids[ci])),
            path,
            segments: None,
            length_scale: None,
            segment_names,
            pattern: Some("{seg}".to_string()),
            side: Some(side),
            role: (first.role != kind.default_role()).then_some(first.role),
            tags,
            deform: (first.deform != kind.default_deform()).then_some(first.deform),
            display,
            repeat: None,
            ik: None,
            constraints: Vec::new(),
            weighting,
            standard_map,
        });
    }

    // Constraints.
    for c in &owned {
        let Some(o) = sk.index_of(c.owner.bone) else { continue };
        let Some((mi, k)) = chain_of[o] else {
            notes.push(format!("constraint '{}' is owned by a control bone the template recreates; not saved", c.name));
            continue;
        };
        let seg = k + 1;
        if !c.enabled {
            notes.push(format!("constraint '{}' is disabled; saved enabled", c.name));
        }
        let influence = ((c.influence - 1.0).abs() > 1e-12).then_some(c.influence);
        let deg = |r: Range| [r.min.to_degrees(), r.max.to_degrees()];
        let local_point = |t: &IrTarget| match t {
            IrTarget::Point { position } => Some(mat4_transform_point(&skel_inv, *position)),
            _ => None,
        };
        let m = &mut modules[mi];
        let spec = |kind: &str| ConstraintSpec {
            kind: kind.to_string(),
            on: SegSel::One(seg as u32),
            axis: None,
            axis_local: None,
            limits: None,
            x: None,
            y: None,
            z: None,
            swing: None,
            twist: None,
            target_landmark: None,
            source_attach: None,
            channel: None,
            ratio: None,
            offset: None,
            spring: None,
            damping: None,
            influence,
        };
        match &c.kind {
            ConstraintKind::TwoBoneIk { target, .. } | ConstraintKind::Fabrik { target, .. } | ConstraintKind::Ccd { target, .. } => {
                let pole = match &c.kind {
                    ConstraintKind::TwoBoneIk { pole, .. } => pole.as_ref(),
                    _ => None,
                };
                let control = ik_control.get(&c.id).copied();
                if m.ik.is_some() || (control.is_none() && !matches!(target, IrTarget::Point { .. })) {
                    notes.push(format!("constraint '{}': a template module carries one IK aimed at a control bone at its tip or a point; not saved", c.name));
                    continue;
                }
                let (kind, chain) = match &c.kind {
                    ConstraintKind::TwoBoneIk { .. } => (IkKind::TwoBone, None),
                    ConstraintKind::Fabrik { chain_len, .. } => (IkKind::Fabrik, Some(*chain_len)),
                    _ => (IkKind::Ccd, Some(c.kind.chain_len())),
                };
                if kind == IkKind::TwoBone && seg < 2 {
                    notes.push(format!("constraint '{}': a two-bone IK needs its owner to be the second bone of a chain; not saved", c.name));
                    continue;
                }
                let pole = match pole {
                    Some(p) => match local_point(p) {
                        Some(q) => Some(sub(q, heads[o])),
                        None => {
                            notes.push(format!("constraint '{}': the pole is not a point; saved without a pole", c.name));
                            None
                        }
                    },
                    None => None,
                };
                let (control_shape, pattern) = match control {
                    Some(ci) => {
                        let cb = &sk.bones[ci];
                        notes.push(format!("control bone '{}' is recreated by the template IK (half the owner's length)", cb.name));
                        (Some(cb.display.shape), Some(naming_stem(&cb.name, cb.side, naming).replace(['{', '}'], "_")))
                    }
                    None => (None, None),
                };
                if influence.is_some() {
                    notes.push(format!("constraint '{}': the IK influence is not kept by templates", c.name));
                }
                m.ik = Some(IkSpec {
                    kind,
                    at: Some(seg as u32),
                    chain,
                    target: if control.is_some() { IkTarget::Control } else { IkTarget::Point },
                    pole,
                    control_shape,
                    pattern,
                });
            }
            ConstraintKind::LimitRotation { axes } => {
                let mut s = spec("limit_rotation");
                (s.x, s.y, s.z) = (axes[0].map(deg), axes[1].map(deg), axes[2].map(deg));
                m.constraints.push(s);
            }
            ConstraintKind::Hinge { axis, limits, spring, damping } => {
                let mut s = spec("hinge");
                (s.axis_local, s.limits, s.spring, s.damping) = (Some(*axis), limits.map(deg), *spring, *damping);
                m.constraints.push(s);
            }
            ConstraintKind::Ball { swing_limit, twist, spring, damping } => {
                let mut s = spec("ball");
                (s.swing, s.twist, s.spring, s.damping) = (swing_limit.map(f64::to_degrees), twist.map(deg), *spring, *damping);
                m.constraints.push(s);
            }
            ConstraintKind::Slider { axis, limits, spring, damping } => {
                let pw = parent(o).map_or(bw_math::IDENTITY, |p| world[p]);
                let a = sub(mat4_transform_point(&pw, *axis), mat4_transform_point(&pw, [0.0; 3]));
                let mut s = spec("slider");
                (s.axis, s.limits, s.spring, s.damping) = (Some(a), limits.map(|r| [r.min, r.max]), *spring, *damping);
                m.constraints.push(s);
            }
            ConstraintKind::Fixed => m.constraints.push(spec("fixed")),
            ConstraintKind::Aim { target, .. } if local_point(target).is_some() => {
                let lname = unique(landmark_ident(&format!("{}_aim", c.name)), &mut lm_taken);
                extra_landmarks.push((lname.clone(), local_point(target).expect("checked")));
                let mut s = spec("aim");
                s.target_landmark = Some(lname);
                m.constraints.push(s);
                notes.push(format!(
                    "constraint '{}': its aim point became landmark '{}' (axes reset to the defaults)",
                    c.name,
                    extra_landmarks.last().expect("pushed").0
                ));
            }
            _ => notes.push(format!("constraint '{}' ({}) cannot be expressed in a template; not saved", c.name, constraint_type(&c.kind))),
        }
    }
    let skipped_constraints = scene
        .rig
        .constraints
        .iter()
        .filter(|c| c.owner.skeleton != skeleton && c.kind.targets().iter().any(|t| matches!(t, IrTarget::Bone { skeleton: s, .. } if *s == skeleton)))
        .count();
    if skipped_constraints > 0 {
        notes.push(format!("{skipped_constraints} constraint(s) of other skeletons aim at this one; not saved"));
    }

    // Landmark declarations; exact mirror pairs (about X = 0) share one.
    let mut decls: Vec<LandmarkDecl> = Vec::new();
    let mut used = BTreeSet::new();
    let entries: Vec<(String, Vec3)> = lm_pos.into_iter().chain(extra_landmarks).collect();
    for (n, p) in &entries {
        if used.contains(n) {
            continue;
        }
        used.insert(n.clone());
        let mirrored = [-p[0], p[1], p[2]];
        let partner =
            (p[0] > 1e-9).then(|| entries.iter().find(|(m, q)| !used.contains(m) && length(sub(*q, mirrored)) <= 1e-6)).flatten().map(|(m, _)| m.clone());
        if let Some(m) = &partner {
            used.insert(m.clone());
        }
        decls.push(LandmarkDecl { name: n.clone(), pos: *p, mirror: partner, label: String::new() });
    }

    // What the template cannot carry.
    let count = |f: &dyn Fn(&bw_ir::IrBone) -> bool| sk.bones.iter().filter(|b| f(b)).count();
    let lost = [
        (count(&|b| b.limits.is_some()), "joint limit(s)"),
        (count(&|b| b.envelope.is_some()), "envelope(s)"),
        (count(&|b| b.display.shape == bw_ir::BoneShape::Custom), "custom display shape(s)"),
        (count(&|b| b.display.hidden), "hidden flag(s)"),
        (count(&|b| b.extensions.keys().any(|k| k != TEMPLATE_KEY)), "bone(s) with extension data"),
    ];
    for (n, what) in lost {
        if n > 0 {
            notes.push(format!("{n} {what} not kept by templates"));
        }
    }
    let sets = scene.rig.selection_sets.iter().filter(|s| s.bones.iter().any(|k| k.skeleton == skeleton)).count();
    if sets > 0 {
        notes.push(format!("{sets} selection set(s) are not saved; the template makes one set per module"));
    }
    notes.push("bone rolls are recomputed by the generator (minimal twist along each chain); display collections become one per module".to_string());

    let template = Template {
        format: FORMAT.to_string(),
        id: id.to_string(),
        name: name.to_string(),
        family: "user".to_string(),
        description: format!("Saved from skeleton '{}' ({} bones).", sk.name, sk.bones.len()),
        reference_size,
        naming,
        selection_sets: true,
        parameters: Vec::new(),
        landmarks: decls,
        modules,
        export: ExportHints { standards: standards.into_iter().collect(), max_influences, notes: Vec::new() },
    };
    let text = template.to_toml()?;
    let parsed = Template::parse(&text, &format!("{id}.toml"))?;

    // Regenerate and measure.
    let g = generate(&IrScene::default(), &parsed, &ParamValues::default(), &LandmarkPositions::new(), Target::NewSkeleton { name: sk.name.clone() })?;
    let mut work = IrScene::default();
    g.cmd.apply(&mut work).map_err(|e| target_err(e.to_string()))?;
    let out = work.skeleton(g.skeleton).ok_or_else(|| target_err("the regenerated skeleton is missing"))?;
    let ow = out.world_rest_matrices();
    let mut max_joint_error: f64 = 0.0;
    let mut missing = 0;
    let mut unpaired = 0;
    for (i, b) in sk.bones.iter().enumerate() {
        match out.bones.iter().position(|x| x.name == b.name) {
            Some(j) => {
                if b.symmetry_partner.is_some() && out.bones[j].symmetry_partner.is_none() {
                    unpaired += 1;
                }
                let (h, t) = ([ow[j][12], ow[j][13], ow[j][14]], mat4_transform_point(&ow[j], [0.0, out.bones[j].length, 0.0]));
                max_joint_error = max_joint_error.max(length(sub(h, heads[i])));
                if !skipped.contains(&i) {
                    max_joint_error = max_joint_error.max(length(sub(t, tails[i])));
                }
            }
            None => missing += 1,
        }
    }
    if unpaired > 0 {
        notes.push(format!("{unpaired} symmetry partner link(s) are not kept by the template (use Auto-pair symmetry after generating)"));
    }
    if missing > 0 {
        notes.push(format!("{missing} bone(s) come back under a different name"));
    }
    Ok(SavedTemplate { template: parsed, text, max_joint_error, notes })
}

/// `name` without the naming convention's side suffix.
fn naming_stem(name: &str, side: BoneSide, naming: NamingConvention) -> &str {
    let suffix = naming.suffix(side);
    if suffix.is_empty() { name } else { name.strip_suffix(suffix).filter(|s| !s.is_empty()).unwrap_or(name) }
}

fn constraint_type(k: &ConstraintKind) -> &'static str {
    match k {
        ConstraintKind::TwoBoneIk { .. } => "two_bone_ik",
        ConstraintKind::Fabrik { .. } => "fabrik",
        ConstraintKind::Ccd { .. } => "ccd",
        ConstraintKind::Aim { .. } => "aim",
        ConstraintKind::CopyTransform { .. } => "copy_transform",
        ConstraintKind::LimitRotation { .. } => "limit_rotation",
        ConstraintKind::Distance { .. } => "distance",
        ConstraintKind::Path { .. } => "path",
        ConstraintKind::Hinge { .. } => "hinge",
        ConstraintKind::Ball { .. } => "ball",
        ConstraintKind::Slider { .. } => "slider",
        ConstraintKind::Fixed => "fixed",
        ConstraintKind::Driver { .. } => "driver",
        ConstraintKind::ChildOf { .. } => "child_of",
        #[allow(unreachable_patterns)]
        _ => "other",
    }
}
