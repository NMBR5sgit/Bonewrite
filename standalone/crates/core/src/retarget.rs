//! Retargeting and resampling as undoable commands (ADR-0055).
//!
//! The math is in `bw_rig_engine::retarget`; this module picks the source
//! clip, resolves a user bone map given by names, turns the result into one
//! [`Cmd::SetClip`] (one undo step) and describes everything that was
//! converted, approximated or not carried in a [`FidelityReport`]. The CLI,
//! the MCP server and Studio all go through [`plan_retarget`] and
//! [`plan_resample`], so they report the same codes.

use crate::command::Cmd;
use crate::report::FidelityReport;
use bw_ir::{AnimTarget, IrAnimationClip, IrScene, IrSkeleton};
use bw_math::{Vec3, mat4_inverse, mat4_transform_point, sub};
use bw_rig_engine::foot_lock::{Effector, FootLockOptions, FootLockReport};
use bw_rig_engine::retarget::{
    BoneMap, ForwardCue, MapRule, RetargetError, RetargetOptions, RetargetReport, RootScaleRule, Sampling, SourceRest, resample_clip, retarget_clip,
    strip_namespace,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `FidelityReport::operation` of a retarget and of a resample.
pub const OPERATION: &str = "retarget";
pub const RESAMPLE_OPERATION: &str = "resample";
/// `FidelityReport::adapter` (the work is Bonewrite's own, not a format's).
pub const ADAPTER: &str = "bonewrite";

/// Names listed in one report line before "and N more".
const LIST_LIMIT: usize = 12;

fn err(code: &'static str, message: impl Into<String>) -> RetargetError {
    RetargetError { code, message: message.into() }
}

fn list(names: &[String]) -> String {
    let mut s = names.iter().take(LIST_LIMIT).map(String::as_str).collect::<Vec<_>>().join(", ");
    if names.len() > LIST_LIMIT {
        s.push_str(&format!(" and {} more", names.len() - LIST_LIMIT));
    }
    s
}

/// The clip to retarget: the one named `name`, else the first clip that
/// animates a bone, else the first clip.
pub fn pick_clip<'a>(scene: &'a IrScene, name: Option<&str>) -> Result<&'a IrAnimationClip, RetargetError> {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => scene.animations.iter().find(|c| c.name == n).ok_or_else(|| {
            let have: Vec<String> = scene.animations.iter().map(|c| format!("'{}'", c.name)).collect();
            err("RETARGET_CLIP_MISSING", format!("the motion has no clip '{n}' (clips: {})", if have.is_empty() { "none".to_string() } else { list(&have) }))
        }),
        None => scene
            .animations
            .iter()
            .find(|c| c.channels.iter().any(|ch| matches!(ch.target, AnimTarget::Bone { .. })))
            .or(scene.animations.first())
            .ok_or_else(|| err("RETARGET_CLIP_MISSING", "the motion has no animation clip")),
    }
}

/// The source skeleton [`plan_retarget`] will use for `clip` under `opts`.
pub fn source_skeleton(source: &IrScene, clip: &IrAnimationClip, opts: &RetargetOptions) -> Option<usize> {
    opts.source_skeleton.or_else(|| bw_rig_engine::retarget::animated_skeleton(source, clip))
}

/// The bone of `sk` called `name`: an exact match, else the one bone whose
/// name after its namespace (`mixamorig:`, `Armature|`) is `name`.
pub fn find_bone(sk: &IrSkeleton, name: &str, what: &str) -> Result<u32, RetargetError> {
    let exact: Vec<u32> = sk.bones.iter().filter(|b| b.name == name).map(|b| b.id).collect();
    let found = if exact.is_empty() { sk.bones.iter().filter(|b| strip_namespace(&b.name) == name).map(|b| b.id).collect() } else { exact };
    match found.as_slice() {
        [id] => Ok(*id),
        [] => Err(err("RETARGET_MAP_NAME_UNKNOWN", format!("the {what} skeleton '{}' has no bone '{name}'", sk.name))),
        _ => Err(err(
            "RETARGET_MAP_NAME_AMBIGUOUS",
            format!("{} bones of the {what} skeleton '{}' are called '{name}'; rename them first", found.len(), sk.name),
        )),
    }
}

/// Bone-map overrides given by name (target -> source, `None` = keep the
/// target bone unmapped) as the bone ids [`RetargetOptions::overrides`]
/// takes. Unknown, ambiguous or repeated names are errors.
pub fn resolve_map(source: &IrSkeleton, target: &IrSkeleton, names: &[(String, Option<String>)]) -> Result<BTreeMap<u32, Option<u32>>, RetargetError> {
    let mut out = BTreeMap::new();
    for (t, s) in names {
        let tid = find_bone(target, t, "target")?;
        let sid = s.as_deref().map(|s| find_bone(source, s, "source")).transpose()?;
        if out.insert(tid, sid).is_some() {
            return Err(err("RETARGET_MAP_DUPLICATE", format!("the bone map names target bone '{t}' twice")));
        }
    }
    Ok(out)
}

/// A retarget as the CLI, the MCP server and Studio describe it: the clip
/// by name, the bone map by names and the engine options.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RetargetRequest {
    /// Source clip name; `None` = [`pick_clip`]'s default.
    pub clip: Option<String>,
    /// Target bone name -> source bone name (`None` = keep unmapped).
    pub map: Vec<(String, Option<String>)>,
    pub options: RetargetOptions,
}

/// The keys [`request_from_json`] accepts.
pub const REQUEST_KEYS: [&str; 12] = [
    "clip",
    "map",
    "source_skeleton",
    "target_skeleton",
    "fps",
    "in_place",
    "root_scale",
    "copy_translations",
    "align_rest",
    "source_rest",
    "name",
    "foot_lock",
];

/// The keys of a `foot_lock` object (ADR-0071).
pub const FOOT_LOCK_KEYS: [&str; 8] = ["enabled", "effectors", "height", "speed", "release", "min_contact", "blend_frames", "ground"];

/// `foot_lock`: `true`/`false`, or an object of [`FOOT_LOCK_KEYS`] (all
/// optional; an object without `enabled` turns locking on).
fn foot_lock_from_json(v: &Value) -> Result<FootLockOptions, RetargetError> {
    let bad = |m: String| err("RETARGET_OPTION_INVALID", format!("foot_lock: {m}"));
    let mut o = FootLockOptions::default();
    let obj = match v {
        Value::Bool(b) => {
            o.enabled = *b;
            return Ok(o);
        }
        Value::Object(obj) => obj,
        _ => return Err(bad("must be true, false or an object".into())),
    };
    if let Some(k) = obj.keys().find(|k| !FOOT_LOCK_KEYS.contains(&k.as_str())) {
        return Err(bad(format!("unknown key '{k}' (known: {})", FOOT_LOCK_KEYS.join(", "))));
    }
    let number = |k: &str| obj.get(k).map(|x| x.as_f64().ok_or_else(|| bad(format!("'{k}' must be a number")))).transpose();
    o.enabled = match obj.get("enabled") {
        None => true,
        Some(x) => x.as_bool().ok_or_else(|| bad("'enabled' must be true or false".into()))?,
    };
    if let Some(e) = obj.get("effectors") {
        let ids: Vec<&str> = Effector::ALL.iter().map(|e| e.id()).collect();
        let list = e.as_array().ok_or_else(|| bad(format!("'effectors' must be a list of {}", ids.join(", "))))?;
        o.effectors = list
            .iter()
            .map(|x| x.as_str().and_then(Effector::from_id).ok_or_else(|| bad(format!("effector {x} is not one of {}", ids.join(", ")))))
            .collect::<Result<_, _>>()?;
    }
    o.height = number("height")?.unwrap_or(o.height);
    o.speed = number("speed")?.unwrap_or(o.speed);
    o.release = number("release")?.unwrap_or(o.release);
    o.min_contact = number("min_contact")?.unwrap_or(o.min_contact);
    if let Some(b) = obj.get("blend_frames") {
        o.blend_frames = b.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad("'blend_frames' must be a whole number".into()))?;
    }
    o.ground = match obj.get("ground") {
        None | Some(Value::Null) => None,
        Some(x) => Some(x.as_f64().ok_or_else(|| bad("'ground' must be a number or null".into()))?),
    };
    o.validate()?;
    Ok(o)
}

/// Parse a JSON object of retarget options (all keys optional):
///
/// `{"clip": "walk", "map": {"upperarm.L": "LeftArm", "tail": null},
///   "source_skeleton": 0, "target_skeleton": 0, "fps": 30, "in_place": false,
///   "root_scale": 1.0, "copy_translations": false, "align_rest": true,
///   "source_rest": "rest" | "first_frame", "name": "walk",
///   "foot_lock": true | {"effectors": ["left_foot", "right_foot"],
///     "height": 0.05, "speed": 0.5, "release": 2, "min_contact": 0.1,
///     "blend_frames": 3, "ground": null}}`
///
/// Unknown keys and wrong types are `RETARGET_OPTION_INVALID`.
pub fn request_from_json(v: &Value) -> Result<RetargetRequest, RetargetError> {
    let bad = |m: String| err("RETARGET_OPTION_INVALID", m);
    let obj = match v {
        Value::Null => return Ok(RetargetRequest::default()),
        Value::Object(o) => o,
        _ => return Err(bad("retarget options must be a JSON object".into())),
    };
    if let Some(k) = obj.keys().find(|k| !REQUEST_KEYS.contains(&k.as_str())) {
        return Err(bad(format!("unknown retarget option '{k}' (known: {})", REQUEST_KEYS.join(", "))));
    }
    let boolean = |k: &str| obj.get(k).map(|x| x.as_bool().ok_or_else(|| bad(format!("'{k}' must be true or false")))).transpose();
    let number = |k: &str| obj.get(k).map(|x| x.as_f64().ok_or_else(|| bad(format!("'{k}' must be a number")))).transpose();
    let index = |k: &str| {
        obj.get(k)
            .map(|x| x.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| bad(format!("'{k}' must be a skeleton index (0, 1, ...)"))))
            .transpose()
    };
    let string = |k: &str| obj.get(k).map(|x| x.as_str().map(str::to_string).ok_or_else(|| bad(format!("'{k}' must be a string")))).transpose();
    let mut r = RetargetRequest { clip: string("clip")?, ..RetargetRequest::default() };
    if let Some(m) = obj.get("map") {
        let m = m.as_object().ok_or_else(|| bad("'map' must be an object of target bone name -> source bone name or null".into()))?;
        for (t, s) in m {
            let s = match s {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                _ => return Err(bad(format!("map entry '{t}' must be a source bone name or null"))),
            };
            r.map.push((t.clone(), s));
        }
    }
    let o = &mut r.options;
    o.source_skeleton = index("source_skeleton")?;
    o.target_skeleton = index("target_skeleton")?.unwrap_or(0);
    o.fps = number("fps")?;
    o.root_scale = number("root_scale")?;
    o.in_place = boolean("in_place")?.unwrap_or(false);
    o.copy_translations = boolean("copy_translations")?.unwrap_or(false);
    o.align_rest = boolean("align_rest")?.unwrap_or(true);
    if let Some(s) = string("source_rest")? {
        o.source_rest = SourceRest::from_id(&s).ok_or_else(|| bad(format!("'source_rest' must be \"rest\" or \"first_frame\", got '{s}'")))?;
    }
    o.name = string("name")?.unwrap_or_default();
    if let Some(f) = obj.get("foot_lock") {
        o.foot_lock = foot_lock_from_json(f)?;
    }
    Ok(r)
}

/// Pick the clip, resolve the bone map by names and plan the retarget.
pub fn plan_request(source: &IrScene, target: &IrScene, req: &RetargetRequest) -> Result<RetargetPlan, RetargetError> {
    let clip = pick_clip(source, req.clip.as_deref())?;
    let mut opts = req.options.clone();
    if !req.map.is_empty() {
        let si = source_skeleton(source, clip, &opts)
            .ok_or_else(|| err("RETARGET_NO_SOURCE_SKELETON", format!("clip '{}' animates no bone of the motion's skeletons", clip.name)))?;
        let ssk = source.skeletons.get(si).ok_or_else(|| err("RETARGET_NO_SOURCE_SKELETON", format!("the motion has no skeleton {si}")))?;
        let tsk = target
            .skeletons
            .get(opts.target_skeleton)
            .ok_or_else(|| err("RETARGET_NO_TARGET_SKELETON", format!("the target scene has no skeleton {}", opts.target_skeleton)))?;
        opts.overrides.extend(resolve_map(ssk, tsk, &req.map)?);
    }
    plan_retarget(source, clip, target, &opts)
}

/// A retarget ready to apply to the target scene.
#[derive(Debug, Clone)]
pub struct RetargetPlan {
    /// Adds the clip, or replaces the target's clip of the same name.
    pub cmd: Cmd,
    pub clip_name: String,
    /// The target already has a clip of that name.
    pub replaces: bool,
    pub result: RetargetReport,
    pub report: FidelityReport,
}

/// Retarget `clip` of `source` onto `target` (unchanged; apply
/// [`RetargetPlan::cmd`]).
pub fn plan_retarget(source: &IrScene, clip: &IrAnimationClip, target: &IrScene, opts: &RetargetOptions) -> Result<RetargetPlan, RetargetError> {
    let mut with_ends;
    let opts = if opts.source_ends.is_empty() {
        with_ends = opts.clone();
        with_ends.source_ends = recorded_ends(source);
        &with_ends
    } else {
        opts
    };
    let out = retarget_clip(source, clip, target, opts)?;
    let replaces = target.animations.iter().any(|c| c.name == out.clip.name);
    let report = describe(source, clip, target, &out.report, &out.clip, replaces);
    let clip_name = out.clip.name.clone();
    Ok(RetargetPlan { cmd: Cmd::SetClip { name: clip_name.clone(), clip: Some(out.clip), index: None }, clip_name, replaces, result: out.report, report })
}

/// Ends of childless bones an importer recorded: the BVH importer keeps
/// each End Site under `bvh:joints` (`[{name, end_site: [x, y, z] | null}]`,
/// skeleton space in metres, ADR-0047). Only for a scene with one skeleton,
/// matched by bone name; offsets come back in each bone's rest frame.
fn recorded_ends(scene: &IrScene) -> BTreeMap<u32, Vec3> {
    let mut out = BTreeMap::new();
    let ([sk], Some(Value::Array(joints))) = (scene.skeletons.as_slice(), scene.extensions.data.get("bvh:joints")) else { return out };
    if scene.unit_scale_meters <= 0.0 {
        return out;
    }
    let rest = sk.world_rest_matrices();
    for j in joints {
        let (Some(name), Some(Value::Array(e))) = (j.get("name").and_then(Value::as_str), j.get("end_site")) else { continue };
        let Some(i) = sk.bones.iter().position(|b| b.name == name) else { continue };
        let [Some(x), Some(y), Some(z)] = [0, 1, 2].map(|k| e.get(k).and_then(Value::as_f64)) else { continue };
        let Some(inv) = mat4_inverse(&rest[i]) else { continue };
        let v = [x, y, z].map(|c| c / scene.unit_scale_meters);
        let local = sub(mat4_transform_point(&inv, v), mat4_transform_point(&inv, [0.0; 3]));
        out.insert(sk.bones[i].id, local);
    }
    out
}

fn rule_counts(map: &BoneMap) -> String {
    MapRule::ALL.iter().filter(|r| map.count(**r) > 0).map(|r| format!("{} {}", map.count(*r), r.id())).collect::<Vec<_>>().join(", ")
}

fn describe(source: &IrScene, clip: &IrAnimationClip, target: &IrScene, r: &RetargetReport, out: &IrAnimationClip, replaces: bool) -> FidelityReport {
    let mut rep = FidelityReport::new(OPERATION, ADAPTER);
    let (ssk, tsk) = (&source.skeletons[r.source_skeleton], &target.skeletons[r.target_skeleton]);
    rep.read(
        "RETARGET_MAPPED",
        format!(
            "clip '{}': {} of {} bones of '{}' mapped to bones of '{}' ({})",
            clip.name,
            r.map.mapped(),
            r.map.entries.len(),
            tsk.name,
            ssk.name,
            rule_counts(&r.map)
        ),
    );
    if !r.unmapped_targets.is_empty() {
        rep.warning(
            "RETARGET_TARGET_UNMAPPED",
            format!("{} target bone(s) have no source and keep their rest pose: {}", r.unmapped_targets.len(), list(&r.unmapped_targets)),
        );
    }
    if !r.unmapped_animated_sources.is_empty() {
        rep.dropped(
            "RETARGET_SOURCE_UNMAPPED",
            format!(
                "the motion of {} animated source bone(s) reaches no target bone: {}",
                r.unmapped_animated_sources.len(),
                list(&r.unmapped_animated_sources)
            ),
        );
    }
    for (reason, n) in &r.ignored {
        rep.dropped("RETARGET_CHANNELS_IGNORED", format!("{n} channel(s) {} not carried ({})", reason.describe(), reason.id()));
    }
    if let Some((t, s)) = &r.root {
        let why = match r.root_scale_rule {
            RootScaleRule::HipHeight => "target / source hip height above the lowest joint",
            RootScaleRule::Override => "given",
            RootScaleRule::Default => "a hip height is zero, so 1",
        };
        rep.converted(
            "RETARGET_ROOT_SCALE",
            format!(
                "root '{t}' follows '{s}' with its motion scaled by {:.4} ({why}); its height is kept above the ground: source ground y = {:.4} (lowest deforming joint or bone end at the first key), target ground y = {:.4} (lowest deforming joint or bone end at rest)",
                r.root_scale, r.source_ground, r.target_ground
            ),
        );
    }
    match &r.frame {
        Some(f) => {
            let mut msg = format!(
                "the source's character frame is mapped onto the target's: facing turned by {:.1} degrees about up (forward from: source {}, target {})",
                // No "-0.0" for a turn that rounds to zero.
                if f.turn_degrees.abs() < 0.05 { 0.0 } else { f.turn_degrees },
                f.source_forward.id(),
                f.target_forward.id()
            );
            if f.mirrored {
                msg.push_str("; mirrored: the target's left-labelled side is on the other side of its facing, so each left source bone drives the target's left-labelled bone through a mirror");
            }
            rep.converted("RETARGET_FRAME_MATCHED", msg);
            if f.source_forward == ForwardCue::Assumed || f.target_forward == ForwardCue::Assumed {
                rep.approximated(
                    "RETARGET_FACING_ASSUMED",
                    "a skeleton has no toe bones (and the clip no knee bend), so its forward is taken as left x up; if the result walks backwards, its left/right labels are mirrored",
                );
            }
        }
        None => {
            rep.approximated("RETARGET_FRAME_UNKNOWN", "no mapped left/right bone pair: source and target are taken to face the same way with the same sides")
        }
    }
    if !r.ik_followers.is_empty() {
        rep.converted(
            "RETARGET_IK_TARGETS_FOLLOW",
            format!(
                "{} IK target/pole bone(s) keyed to follow the retargeted chains, so IK reproduces the transferred pose: {}",
                r.ik_followers.len(),
                list(&r.ik_followers)
            ),
        );
    }
    if !r.constraints_active.is_empty() {
        rep.warning(
            "RETARGET_CONSTRAINTS_ACTIVE",
            format!(
                "{} enabled constraint(s) act on retargeted bones and still apply on top of the clip in Bonewrite: {}",
                r.constraints_active.len(),
                list(&r.constraints_active)
            ),
        );
    }
    if (r.unit_factor - 1.0).abs() > 1e-12 {
        rep.converted(
            "RETARGET_UNITS_CONVERTED",
            format!("source units ({} m) converted to target units ({} m): factor {}", source.unit_scale_meters, target.unit_scale_meters, r.unit_factor),
        );
    }
    if r.in_place {
        rep.converted("RETARGET_IN_PLACE", "horizontal root motion removed (in place)");
    }
    if r.aligned > 0 {
        rep.converted(
            "RETARGET_REST_ALIGNED",
            format!("{} target bone(s) turned so their rest direction matches the source's (different rest poses)", r.aligned),
        );
    }
    if !r.heeled_feet.is_empty() {
        rep.converted(
            "RETARGET_HEELED_FOOT",
            format!(
                "{}: rigged ankle to heel to shoe tip, so each keeps its shoe's pitch, follows the motion's foot heading and turn, and its sole bone rides with it (the motion's toe bend is not applied)",
                r.heeled_feet.join(", ")
            ),
        );
    }
    if !r.shoulders_kept.is_empty() {
        rep.converted(
            "RETARGET_SHOULDERS_KEPT",
            format!(
                "{}: each collarbone keeps its own rest direction and takes the motion's shoulder movement from there (rigs place collarbones differently; the upper arms are aligned)",
                r.shoulders_kept.join(", ")
            ),
        );
    }
    if !r.torso_upright.is_empty() {
        rep.converted(
            "RETARGET_TORSO_UPRIGHT",
            format!(
                "{} aligned to the character's up: the motion's joints there point more than {} degrees off it in its rest pose (a misplaced joint)",
                r.torso_upright.join(", "),
                bw_rig_engine::retarget::TORSO_REST_MAX_DEGREES
            ),
        );
    }
    if r.copied_translations > 0 {
        rep.converted("RETARGET_TRANSLATIONS_COPIED", format!("translation offsets of {} non-root bone(s) copied, scaled", r.copied_translations));
    }
    if r.source_rest == SourceRest::FirstFrame {
        rep.read("RETARGET_SOURCE_REST_FIRST_FRAME", "the clip's first frame is the source reference pose");
    }
    let sampling = match r.sampling {
        Sampling::SourceKeys => "at the source keys".to_string(),
        Sampling::Fixed(f) => format!("resampled at {f} fps"),
    };
    rep.converted(
        "RETARGET_SAMPLED",
        format!("{} key(s) per channel from {:.3} s to {:.3} s, {sampling}, linear; {} channel(s) written", r.keys, r.start, r.end, out.channels.len()),
    );
    match &r.foot_lock {
        None => rep.approximated(
            "RETARGET_NO_CONTACT_SOLVE",
            "rotations transfer by rest-relative world deltas; no foot locking (option foot_lock is off), ground contact or finger-curl solving, so feet may slide when proportions differ",
        ),
        Some(fl) => {
            describe_foot_lock(&mut rep, fl, target.unit_scale_meters);
            rep.approximated(
                "RETARGET_NO_CONTACT_SOLVE",
                "rotations transfer by rest-relative world deltas; contacts are locked by foot_lock, but there is no pelvis adjustment, ground-shape or finger-curl solving",
            );
        }
    }
    if replaces {
        rep.warning("RETARGET_CLIP_REPLACED", format!("the target's clip '{}' is replaced (undo restores it)", out.name));
    }
    rep
}

/// Report entries of foot locking (ADR-0071); `unit` = metres per scene unit.
fn describe_foot_lock(rep: &mut FidelityReport, fl: &FootLockReport, unit: f64) {
    let m = |v: f64| format!("{:.4} m", v * unit);
    let ground = if fl.ground_given { format!("given ground y = {}", m(fl.ground)) } else { format!("ground y = {} (lowest deforming rest joint)", m(fl.ground)) };
    let locked: Vec<String> = fl
        .effectors
        .iter()
        .filter(|e| e.skipped.is_none())
        .map(|e| {
            format!(
                "{} ({}): {} contact(s), {} key(s) locked, {} blended, max correction {}, sliding in contact {} -> {}",
                e.effector.id(),
                e.chain.last().map_or("", String::as_str),
                e.contacts.len(),
                e.frames_locked,
                e.frames_blended,
                m(e.max_correction),
                m(e.slide_before),
                m(e.slide_after)
            )
        })
        .collect();
    if !locked.is_empty() {
        rep.converted("RETARGET_FOOT_LOCKED", format!("contacts pinned by two-bone IK over {} key(s), {ground}: {}", fl.keys, locked.join("; ")));
    }
    for e in fl.effectors.iter().filter(|e| e.skipped.is_some()) {
        rep.warning("RETARGET_FOOT_LOCK_SKIPPED", format!("{} is not locked: {}", e.effector.id(), e.skipped.as_deref().unwrap_or("")));
    }
    let clamped: Vec<String> = fl.effectors.iter().filter(|e| e.clamped_frames > 0).map(|e| format!("{} {}", e.effector.id(), e.clamped_frames)).collect();
    if !clamped.is_empty() {
        rep.approximated(
            "RETARGET_FOOT_LOCK_CLAMPED",
            format!("key(s) whose lock is out of the leg's reach (the leg points at it, the pelvis is not lowered, the foot may still slide): {}", clamped.join(", ")),
        );
    }
    let failed: Vec<String> = fl.effectors.iter().filter(|e| e.failed_frames > 0).map(|e| format!("{} {}", e.effector.id(), e.failed_frames)).collect();
    if !failed.is_empty() {
        rep.warning("RETARGET_FOOT_LOCK_FAILED", format!("key(s) whose leg solve failed (degenerate chain) and were left unlocked: {}", failed.join(", ")));
    }
    if fl.rekeyed_channels > 0 {
        rep.converted("RETARGET_FOOT_LOCK_REKEYED", format!("{} chain channel(s) re-keyed linearly at the clip's key times", fl.rekeyed_channels));
    }
}

/// Foot locking as JSON (`null` when it was off).
pub fn foot_lock_json(fl: Option<&FootLockReport>) -> Value {
    let Some(fl) = fl else { return Value::Null };
    json!({
        "ground": fl.ground,
        "ground_given": fl.ground_given,
        "keys": fl.keys,
        "contacts": fl.contacts(),
        "clamped_frames": fl.clamped_frames(),
        "effectors": fl.effectors.iter().map(|e| json!({
            "effector": e.effector.id(),
            "chain": e.chain,
            "skipped": e.skipped,
            "contacts": e.contacts.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
            "frames_locked": e.frames_locked,
            "frames_blended": e.frames_blended,
            "clamped_frames": e.clamped_frames,
            "failed_frames": e.failed_frames,
            "max_correction": e.max_correction,
            "slide_before": e.slide_before,
            "slide_after": e.slide_after,
        })).collect::<Vec<_>>(),
    })
}

/// A resample ready to apply.
#[derive(Debug, Clone)]
pub struct ResamplePlan {
    pub cmd: Cmd,
    pub clip_name: String,
    pub keys: usize,
    pub report: FidelityReport,
}

/// Resample the clip `name` (default: the first clip) of `scene` at `fps`.
pub fn plan_resample(scene: &IrScene, name: Option<&str>, fps: f64) -> Result<ResamplePlan, RetargetError> {
    let clip = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => scene.animations.iter().find(|c| c.name == n).ok_or_else(|| err("RETARGET_CLIP_MISSING", format!("the scene has no clip '{n}'")))?,
        None => scene.animations.first().ok_or_else(|| err("RETARGET_CLIP_MISSING", "the scene has no animation clip"))?,
    };
    let r = resample_clip(clip, fps)?;
    let mut rep = FidelityReport::new(RESAMPLE_OPERATION, ADAPTER);
    rep.converted(
        "RESAMPLE_DONE",
        format!("clip '{}' resampled at {fps} fps: {} key(s) per channel ({} keys before, {} after)", clip.name, r.keys, r.keys_before, r.keys_after),
    );
    if r.step_channels > 0 {
        rep.approximated(
            "RESAMPLE_STEP_SNAPPED",
            format!("{} step channel(s) stay step; a change between grid times moves to the next grid time", r.step_channels),
        );
    }
    if r.cubic_channels > 0 {
        rep.approximated("RESAMPLE_CUBIC_BAKED", format!("{} cubic-spline channel(s) baked to linear keys", r.cubic_channels));
    }
    if r.kept_invalid > 0 {
        rep.warning("RESAMPLE_INVALID_KEPT", format!("{} inconsistent channel(s) kept unchanged", r.kept_invalid));
    }
    let clip_name = clip.name.clone();
    Ok(ResamplePlan { cmd: Cmd::SetClip { name: clip_name.clone(), clip: Some(r.clip), index: None }, clip_name, keys: r.keys, report: rep })
}

/// A report holding just the error `e`.
pub fn error_report(operation: &str, e: &RetargetError) -> FidelityReport {
    let mut rep = FidelityReport::new(operation, ADAPTER);
    rep.error(e.code, e.message.clone());
    rep
}

/// The bone map as JSON: `[{"target", "source", "rule"}]` in target bone
/// order (`source`/`rule` null when unmapped).
pub fn map_json(map: &BoneMap) -> Value {
    Value::Array(map.entries.iter().map(|e| json!({ "target": e.target_name, "source": e.source_name, "rule": e.rule.map(MapRule::id) })).collect())
}

/// A machine-readable summary of a retarget.
pub fn result_json(plan: &RetargetPlan) -> Value {
    let r = &plan.result;
    json!({
        "clip": plan.clip_name,
        "replaced": plan.replaces,
        "mapped": r.map.mapped(),
        "target_bones": r.map.entries.len(),
        "unmapped_targets": r.unmapped_targets,
        "unmapped_animated_sources": r.unmapped_animated_sources,
        "root": r.root.as_ref().map(|(t, s)| json!({ "target": t, "source": s })),
        "root_scale": r.root_scale,
        "unit_factor": r.unit_factor,
        "keys": r.keys,
        "start": r.start,
        "end": r.end,
        "map": map_json(&r.map),
        "foot_lock": foot_lock_json(r.foot_lock.as_ref()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig_tools::mirror_name;
    use bw_ir::{AnimPath, BoneSide, Interpolation, IrAnimChannel, IrBone};
    use bw_math::{QUAT_IDENTITY, Trs, quat_from_axis_angle};
    use bw_rig_engine::retarget::split_side;

    #[test]
    fn side_detection_agrees_with_mirror_name() {
        let names = [
            "upperarm.L",
            "upperarm.R",
            "hand_l",
            "hand_r",
            "Foot-L",
            "foot-r",
            "toe L",
            "L_Thigh",
            "R_Thigh",
            "l.knee",
            "LeftArm",
            "RightArm",
            "LEFT_EYE",
            "right_ear",
            "left_toe",
            "mixamorig:LeftForeArm",
            "cleft",
            "Bright",
            "Spine",
            "Hips",
            "L",
            "_L",
            "Lx",
            "neckR",
            "arm.X",
            "Leftovers",
            "brightRight",
        ];
        for n in names {
            let (side, _) = split_side(n);
            assert_eq!(side != BoneSide::None, mirror_name(n).is_some(), "{n}: {side:?} vs {:?}", mirror_name(n));
        }
    }

    fn sk(names: &[&str]) -> IrSkeleton {
        let mut s = IrSkeleton { id: 0, name: "s".into(), bones: Vec::new(), root_count: 0 };
        for (i, n) in names.iter().enumerate() {
            s.bones.push(IrBone::new(i as u32, i as i32 - 1, *n, Trs { t: [0.0, if i == 0 { 1.0 } else { -0.3 }, 0.0], ..Trs::IDENTITY }, 0.3));
        }
        s.recount_roots();
        s
    }

    fn scene(s: IrSkeleton) -> IrScene {
        IrScene { skeletons: vec![s], ..IrScene::default() }
    }

    fn rot(bone: u32, deg: f64) -> IrAnimChannel {
        let q = quat_from_axis_angle([1.0, 0.0, 0.0], deg.to_radians());
        let values = [QUAT_IDENTITY, q].iter().flat_map(|q| q.map(|x| x as f32)).collect();
        IrAnimChannel {
            target: AnimTarget::Bone { skeleton: 0, bone_id: bone },
            path: AnimPath::Rotation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0],
            values,
        }
    }

    #[test]
    fn names_resolve_with_and_without_namespace() {
        let src = sk(&["mixamorig:Hips", "mixamorig:LeftUpLeg", "a:Knee", "b:Knee"]);
        let tgt = sk(&["hips", "thigh.L", "shin.L"]);
        let m = resolve_map(&src, &tgt, &[("thigh.L".into(), Some("LeftUpLeg".into())), ("shin.L".into(), None)]).unwrap();
        assert_eq!(m, BTreeMap::from([(1, Some(1)), (2, None)]));
        assert_eq!(resolve_map(&src, &tgt, &[("shin.L".into(), Some("Knee".into()))]).unwrap_err().code, "RETARGET_MAP_NAME_AMBIGUOUS");
        assert_eq!(resolve_map(&src, &tgt, &[("nope".into(), None)]).unwrap_err().code, "RETARGET_MAP_NAME_UNKNOWN");
        assert_eq!(resolve_map(&src, &tgt, &[("shin.L".into(), None), ("shin.L".into(), None)]).unwrap_err().code, "RETARGET_MAP_DUPLICATE");
    }

    #[test]
    fn plan_is_one_undoable_clip_and_reports_what_is_not_carried() {
        let mut motion = scene(sk(&["Hips", "LeftUpLeg", "LeftLeg", "Tail"]));
        motion.unit_scale_meters = 0.01;
        motion.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![rot(0, 10.0), rot(1, 30.0), rot(3, 45.0)] });
        let mut target = scene(sk(&["hips", "thigh.L", "shin.L", "ear.L"]));
        target.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![rot(0, 5.0)] });
        let before = target.clone();
        let clip = pick_clip(&motion, None).unwrap();
        let plan = plan_retarget(&motion, clip, &target, &RetargetOptions::default()).unwrap();
        assert!(plan.replaces);
        let codes: Vec<&str> = plan.report.entries.iter().map(|e| e.code.as_str()).collect();
        for c in [
            "RETARGET_MAPPED",
            "RETARGET_TARGET_UNMAPPED",
            "RETARGET_SOURCE_UNMAPPED",
            "RETARGET_CHANNELS_IGNORED",
            "RETARGET_ROOT_SCALE",
            "RETARGET_UNITS_CONVERTED",
            "RETARGET_SAMPLED",
            "RETARGET_NO_CONTACT_SOLVE",
            "RETARGET_CLIP_REPLACED",
        ] {
            assert!(codes.contains(&c), "{c} missing from {codes:?}");
        }
        let inverse = plan.cmd.clone().apply(&mut target).unwrap();
        assert_eq!(target.animations.len(), 1);
        assert_ne!(target.animations[0], before.animations[0]);
        inverse.apply(&mut target).unwrap();
        assert_eq!(target, before);
        let j = result_json(&plan);
        assert_eq!(j["mapped"], 3);
        assert_eq!(j["map"][3]["source"], Value::Null);

        assert!(!codes.contains(&"RETARGET_SHOULDERS_KEPT"), "no collarbones, no note");
        // A collarbone in the chain keeps its rest direction, and says so.
        let mut motion = scene(sk(&["Hips", "Spine", "LeftShoulder", "LeftArm"]));
        motion.animations.push(IrAnimationClip { name: "shrug".into(), channels: vec![rot(2, 20.0)] });
        let target = scene(sk(&["hips", "spine", "shoulder.L", "upperarm.L"]));
        let plan = plan_retarget(&motion, pick_clip(&motion, None).unwrap(), &target, &RetargetOptions::default()).unwrap();
        let note = plan.report.entries.iter().find(|e| e.code == "RETARGET_SHOULDERS_KEPT").expect("collarbone note");
        assert!(note.message.starts_with("shoulder.L:"), "{}", note.message);
        assert_eq!(plan.result.shoulders_kept, ["shoulder.L"]);

        assert_eq!(pick_clip(&motion, Some("run")).unwrap_err().code, "RETARGET_CLIP_MISSING");
        assert_eq!(error_report(OPERATION, &pick_clip(&IrScene::default(), None).unwrap_err()).entries[0].code, "RETARGET_CLIP_MISSING");
    }

    #[test]
    fn json_options_parse_and_reject_mistakes() {
        let r = request_from_json(&json!({ "clip": "walk", "map": { "thigh.L": "LeftUpLeg", "ear.L": null }, "fps": 24, "in_place": true, "source_rest": "first_frame", "name": "w2" })).unwrap();
        assert_eq!(r.clip.as_deref(), Some("walk"));
        assert_eq!(r.map, vec![("ear.L".to_string(), None), ("thigh.L".to_string(), Some("LeftUpLeg".to_string()))]);
        assert_eq!(
            (r.options.fps, r.options.in_place, r.options.source_rest, r.options.name.as_str(), r.options.align_rest),
            (Some(24.0), true, SourceRest::FirstFrame, "w2", true)
        );
        assert_eq!(request_from_json(&Value::Null).unwrap(), RetargetRequest::default());
        for bad in [
            json!({ "fsp": 3 }),
            json!({ "fps": "x" }),
            json!({ "map": { "a": 1 } }),
            json!({ "source_rest": "t-pose" }),
            json!({ "target_skeleton": -1 }),
            json!([1]),
        ] {
            assert_eq!(request_from_json(&bad).unwrap_err().code, "RETARGET_OPTION_INVALID", "{bad}");
        }
        let mut motion = scene(sk(&["Hips", "LeftUpLeg", "Knee"]));
        motion.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![rot(1, 30.0)] });
        let target = scene(sk(&["hips", "thigh.L", "shin.L"]));
        let req = request_from_json(&json!({ "map": { "shin.L": "Knee" } })).unwrap();
        let plan = plan_request(&motion, &target, &req).unwrap();
        assert_eq!(plan.result.map.entries[2].rule, Some(MapRule::Override));
        assert!(plan.result.unmapped_targets.is_empty());
    }

    #[test]
    fn foot_lock_options_parse_and_report() {
        let r = request_from_json(&json!({ "foot_lock": true })).unwrap();
        assert_eq!(r.options.foot_lock, FootLockOptions { enabled: true, ..FootLockOptions::default() });
        assert!(!request_from_json(&json!({ "foot_lock": false })).unwrap().options.foot_lock.enabled);
        assert!(!request_from_json(&json!({})).unwrap().options.foot_lock.enabled, "off by default");
        let r = request_from_json(&json!({ "foot_lock": { "effectors": ["left_foot", "right_hand"], "height": 0.1, "speed": 0.8, "release": 1.5, "min_contact": 0.2, "blend_frames": 5, "ground": -0.5 } })).unwrap();
        let f = &r.options.foot_lock;
        assert!(f.enabled, "an object turns it on");
        assert_eq!(f.effectors, [Effector::LeftFoot, Effector::RightHand]);
        assert_eq!((f.height, f.speed, f.release, f.min_contact, f.blend_frames, f.ground), (0.1, 0.8, 1.5, 0.2, 5, Some(-0.5)));
        assert!(!request_from_json(&json!({ "foot_lock": { "enabled": false, "height": 0.2 } })).unwrap().options.foot_lock.enabled);
        for bad in [
            json!({ "foot_lock": 1 }),
            json!({ "foot_lock": { "hight": 0.1 } }),
            json!({ "foot_lock": { "effectors": ["left_toe"] } }),
            json!({ "foot_lock": { "effectors": "left_foot" } }),
            json!({ "foot_lock": { "height": -1 } }),
            json!({ "foot_lock": { "blend_frames": 1.5 } }),
            json!({ "foot_lock": { "blend_frames": 61 } }),
            json!({ "foot_lock": { "release": 0.5 } }),
            json!({ "foot_lock": { "ground": "floor" } }),
            json!({ "foot_lock": { "effectors": [] } }),
        ] {
            assert_eq!(request_from_json(&bad).unwrap_err().code, "RETARGET_OPTION_INVALID", "{bad}");
        }

        // A rig without feet: the effectors are reported as skipped and the
        // result says so; off, there is no foot-lock data at all.
        let mut motion = scene(sk(&["Hips", "LeftUpLeg", "LeftLeg"]));
        motion.animations.push(IrAnimationClip { name: "walk".into(), channels: vec![rot(1, 30.0)] });
        let target = scene(sk(&["hips", "thigh.L", "shin.L"]));
        let on = request_from_json(&json!({ "foot_lock": true })).unwrap();
        let plan = plan_request(&motion, &target, &on).unwrap();
        let codes: Vec<&str> = plan.report.entries.iter().map(|e| e.code.as_str()).collect();
        assert_eq!(codes.iter().filter(|c| **c == "RETARGET_FOOT_LOCK_SKIPPED").count(), 2, "{codes:?}");
        assert!(codes.contains(&"RETARGET_NO_CONTACT_SOLVE") && !codes.contains(&"RETARGET_FOOT_LOCKED"), "{codes:?}");
        let j = result_json(&plan);
        assert_eq!(j["foot_lock"]["effectors"][0]["effector"], "left_foot");
        assert!(j["foot_lock"]["effectors"][1]["skipped"].as_str().unwrap().contains("rightFoot"));
        let off = plan_request(&motion, &target, &request_from_json(&Value::Null).unwrap()).unwrap();
        assert_eq!(result_json(&off)["foot_lock"], Value::Null);
        assert!(off.report.entries.iter().all(|e| !e.code.starts_with("RETARGET_FOOT_LOCK")));
    }

    #[test]
    fn resample_plan_replaces_the_clip_in_place() {
        let mut s = scene(sk(&["hips", "spine"]));
        s.animations.push(IrAnimationClip { name: "a".into(), channels: vec![rot(1, 90.0)] });
        let plan = plan_resample(&s, None, 10.0).unwrap();
        assert_eq!((plan.clip_name.as_str(), plan.keys), ("a", 11));
        plan.cmd.apply(&mut s).unwrap();
        assert_eq!(s.animations[0].channels[0].times.len(), 11);
        assert_eq!(plan_resample(&s, Some("b"), 10.0).unwrap_err().code, "RETARGET_CLIP_MISSING");
    }
}
