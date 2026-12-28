//! Expression evaluation (spec §6.4.3, schema 1.3).
//!
//! `evaluate_expressions` turns slider weights (expression id → 0..1) into
//! per-mesh morph weights and per-bone offsets; `apply_to_pose` composes
//! the offsets onto a [`ScenePose`]. The scene is never edited and the
//! result is deterministic: expressions are visited in list order.
//!
//! Semantics:
//! * Input weights are clamped to 0..1 (non-finite counts as 0). A binary
//!   expression snaps: above 0.5 it is 1, otherwise 0.
//! * Overrides (documented VRM 1.0 subset): while an expression with
//!   `override_blink` / `override_look_at` / `override_mouth` is active
//!   (effective weight > 0), expressions of the category [`Blink`] /
//!   [`LookAt`] / [`LipSync`] are scaled by `0` (`Block`) or `1 - weight`
//!   (`Blend`). Several overriders multiply. An expression never overrides
//!   itself. Other categories are never muted. Overridden expressions
//!   scale their bone offsets exactly like their morphs.
//! * Morph weights start at each shape's `default_weight`, add
//!   `weight * binding.weight` per active expression and are clamped to
//!   0..1 per shape. Bindings to missing meshes or shapes are skipped (the
//!   validator reports them).
//! * Bone offsets are scaled by the effective weight (rotation by slerp
//!   from identity, scale linearly from 1), then combined across
//!   expressions in list order: translations add, rotations multiply in
//!   order, scales multiply. [`apply_to_pose`] composes them onto a local
//!   transform `L` as `t = L.t + o.t`, `r = L.r * o.r`, `s = L.s * o.s`
//!   (the frames of `Channel`: relative to rest, parent-frame translation).
//!
//! [`Blink`]: bw_ir::ExpressionCategory::Blink
//! [`LookAt`]: bw_ir::ExpressionCategory::LookAt
//! [`LipSync`]: bw_ir::ExpressionCategory::LipSync

use std::collections::BTreeMap;

use bw_ir::{BoneKey, ExpressionCategory, ExpressionOverride, IrExpression, IrScene};
use bw_math::{Trs, quat_mul, quat_normalize, quat_slerp};

use crate::pose::ScenePose;

mod presets;
pub use presets::{
    ARKIT_BLENDSHAPES, AmbiguousPreset, PresetKind, PresetMatch, PresetReport, PresetSet, VRM_PRESETS, propose_expressions, vrm_category,
};

#[cfg(test)]
mod tests;

/// One bone offset, resolved against the scene's skeleton/bone order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoneOffset {
    pub key: BoneKey,
    /// Index into `IrScene::skeletons` / `ScenePose::skeletons`.
    pub skeleton_index: usize,
    /// Index into that skeleton's bones / `Pose::locals`.
    pub bone_index: usize,
    pub offset: Trs,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExpressionResult {
    /// One vector per entry of `IrScene::meshes`, aligned with that mesh's
    /// `blend_shapes` (ready for `deform_mesh_with`'s `morph_weights`).
    pub morph_weights: Vec<Vec<f32>>,
    /// Sorted by (skeleton index, bone index); one entry per bone.
    pub bone_offsets: Vec<BoneOffset>,
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn mul3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

/// Effective (clamped, snapped) weight of `x`.
fn effective(x: &IrExpression, weights: &BTreeMap<u32, f32>) -> f32 {
    let w = weights.get(&x.id).copied().filter(|w| w.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0);
    if x.is_binary { if w > 0.5 { 1.0 } else { 0.0 } } else { w }
}

/// Multiplier applied to `x` by the other active expressions' overrides.
fn override_factor(x: &IrExpression, all: &[(&IrExpression, f32)]) -> f32 {
    let pick: fn(&IrExpression) -> ExpressionOverride = match x.category {
        ExpressionCategory::Blink => |o| o.override_blink,
        ExpressionCategory::LookAt => |o| o.override_look_at,
        ExpressionCategory::LipSync => |o| o.override_mouth,
        ExpressionCategory::Emotion | ExpressionCategory::Custom => return 1.0,
    };
    let mut f = 1.0f32;
    for (o, w) in all {
        if o.id == x.id || *w <= 0.0 {
            continue;
        }
        match pick(o) {
            ExpressionOverride::None => {}
            ExpressionOverride::Block => f = 0.0,
            ExpressionOverride::Blend => f *= 1.0 - *w,
        }
    }
    f.max(0.0)
}

/// Scale a bone offset by weight `w` in 0..1. `None` for invalid offsets.
fn scaled_offset(o: &Trs, w: f64) -> Option<Trs> {
    if o.t.iter().chain(o.r.iter()).chain(o.s.iter()).any(|v| !v.is_finite()) {
        return None;
    }
    let r = quat_normalize(o.r)?;
    Some(Trs {
        t: [o.t[0] * w, o.t[1] * w, o.t[2] * w],
        r: quat_slerp(bw_math::QUAT_IDENTITY, r, w),
        s: [1.0 + (o.s[0] - 1.0) * w, 1.0 + (o.s[1] - 1.0) * w, 1.0 + (o.s[2] - 1.0) * w],
    })
}

/// Evaluate every expression of `scene.rig` with the given slider weights
/// (ids not present count as 0).
pub fn evaluate_expressions(scene: &IrScene, weights: &BTreeMap<u32, f32>) -> ExpressionResult {
    evaluate_expressions_on(scene, weights, None)
}

/// [`evaluate_expressions`] adding onto `base` morph weights (a playing
/// clip's, per mesh; missing entries use the default weight) instead of the
/// default weights.
pub fn evaluate_expressions_on(scene: &IrScene, weights: &BTreeMap<u32, f32>, base: Option<&[Vec<f32>]>) -> ExpressionResult {
    let active: Vec<(&IrExpression, f32)> = scene.rig.expressions.iter().map(|x| (x, effective(x, weights))).collect();

    let mut morph_weights: Vec<Vec<f32>> = crate::pose_driver::full_weights(scene, base);
    let mut bones: BTreeMap<(usize, usize), (BoneKey, Trs)> = BTreeMap::new();

    for &(x, w) in &active {
        if w <= 0.0 {
            continue;
        }
        let w = w * override_factor(x, &active);
        if w <= 0.0 {
            continue;
        }
        for b in &x.morphs {
            let Some(mi) = scene.meshes.iter().position(|m| m.id == b.mesh) else { continue };
            let Some(si) = scene.meshes[mi].blend_shapes.iter().position(|s| s.name == b.shape) else { continue };
            if b.weight.is_finite() {
                morph_weights[mi][si] += w * b.weight;
            }
        }
        for b in &x.bones {
            let Some(ski) = scene.skeletons.iter().position(|s| s.id == b.skeleton) else { continue };
            let Some(bi) = scene.skeletons[ski].index_of(b.bone) else { continue };
            let Some(part) = scaled_offset(&b.offset, f64::from(w)) else { continue };
            let entry = bones.entry((ski, bi)).or_insert((b.key(), Trs::IDENTITY));
            let acc = &mut entry.1;
            acc.t = add3(acc.t, part.t);
            acc.s = mul3(acc.s, part.s);
            acc.r = quat_normalize(quat_mul(acc.r, part.r)).unwrap_or(acc.r);
        }
    }

    for per_mesh in &mut morph_weights {
        for w in per_mesh.iter_mut() {
            *w = if w.is_finite() { w.clamp(0.0, 1.0) } else { 0.0 };
        }
    }
    let bone_offsets = bones.into_iter().map(|((skeleton_index, bone_index), (key, offset))| BoneOffset { key, skeleton_index, bone_index, offset }).collect();
    ExpressionResult { morph_weights, bone_offsets }
}

/// Compose the bone offsets onto `pose` (see the module docs). Offsets that
/// point outside the pose are skipped.
pub fn apply_to_pose(pose: &mut ScenePose, result: &ExpressionResult) {
    for o in &result.bone_offsets {
        let Some(local) = pose.skeletons.get_mut(o.skeleton_index).and_then(|p| p.locals.get_mut(o.bone_index)) else { continue };
        local.t = add3(local.t, o.offset.t);
        local.s = mul3(local.s, o.offset.s);
        local.r = quat_normalize(quat_mul(local.r, o.offset.r)).unwrap_or(local.r);
    }
}
