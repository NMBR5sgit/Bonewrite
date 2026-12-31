//! Skeleton transplant: fit a foreign skeleton (e.g. a human-muscle-rig with
//! 118 joints incl. muscle and ease bones) onto a target mesh, optionally
//! replacing the mesh's current skeleton. Deterministic, no randomness.
//!
//! The fit bakes one transform `M = T · Zmirror(if flipped) · S` into the
//! skeleton's local TRS so the world rest/bind matrices become `M · W_src`.
//! Bone ids, names and hierarchy are preserved, which keeps existing clips'
//! channels valid verbatim: [`copy_clip`] copies them as-is (scaling
//! translations and fixing the root's keys for the facing mirror).
//!
//! Facing: Bonewrite's canonical convention is -Z forward (toes at the mesh's
//! lower-z end). The muscle rigs are +Z forward (toes at local +z), so a
//! naive transplant puts the toes on the heels — a 180° phase error. The fit
//! detects this from the source's toe-bone direction and mirrors Z.
//!
//! Why a Z-mirror and not a 180° Y rotation: `R_y(180°) = diag(-1,1,-1)` also
//! maps +X -> -X, which crosses left and right — every `_l` bone lands on the
//! target's right side and vice versa, so a squat plays its left-leg motion on
//! the right leg. A Z-mirror `diag(1,1,-1)` sends +Z -> -Z (facing correct)
//! while leaving Y (up) and X (left/right) untouched, so the source's left
//! stays on the target's left. The mirror is a reflection (det -1); `Trs::
//! from_mat4` carries it as a negative X scale, which the glTF/Blender paths
//! round-trip. `copy_clip` left-multiplies the root's rotation keys by Ry180
//! (cancelling the rest chain's Ry180 so only the Z-mirror remains in the
//! played world) and negates only the root's translation Z.

use bw_ir::{AnimPath, AnimTarget, IrAnimationClip, IrBone, IrScene, IrSkeleton, MeshId, SkeletonId};
use bw_math::{Mat4, Trs, Vec3, mat4_inverse, mat4_mul, mat4_transform_point};

/// Axis-aligned bounds as (min, max).
pub type Aabb = (Vec3, Vec3);

/// What a bone name says the bone is, for rigs that encode anatomy in names
/// (human-muscle-rig taxonomy: `pectoral_*`, `latissimus_*`, `*_ease*`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuscleKind {
    /// A muscle bellies bone (pectoralis, latissimus, biceps, ...).
    Muscle,
    /// An ease/falloff helper bone (`*_ease1`, `*_ease2`).
    Ease,
}

/// Classify a bone by name. `None` for structural bones.
pub fn classify_bone(name: &str) -> Option<MuscleKind> {
    let n = name.to_ascii_lowercase();
    if n.contains("_ease") || n.contains("ease1") || n.contains("ease2") {
        return Some(MuscleKind::Ease);
    }
    const MUSCLES: &[&str] = &[
        "pectoral",
        "latissimus",
        "teres_major",
        "coracoid",
        "coracobrachialis",
        "biceps",
        "triceps",
        "trapezius",
        "blade_",
    ];
    if MUSCLES.iter().any(|m| n.contains(m)) {
        Some(MuscleKind::Muscle)
    } else {
        None
    }
}

/// Settings for [`fit_skeleton`].
#[derive(Debug, Clone)]
pub struct TransplantOptions {
    /// Target mesh bounds in world space.
    pub mesh_bounds: Aabb,
    /// `None` = auto: flip when the source's toe bones point +Z while the
    /// target faces the canonical -Z.
    pub flip_facing: Option<bool>,
    /// Uniform scale; `None` = target height / source height.
    pub scale: Option<f64>,
    /// Put the skeleton's lowest point at the mesh's lowest point (default).
    pub ground: bool,
    /// Tag classified bones with `semantic_tags` `"muscle"` / `"ease"`.
    pub tag_muscles: bool,
}

impl Default for TransplantOptions {
    fn default() -> Self {
        Self { mesh_bounds: ([0.0; 3], [0.0; 3]), flip_facing: None, scale: None, ground: true, tag_muscles: true }
    }
}

/// A fitted skeleton ready to replace (or join) a scene's skeleton.
#[derive(Debug, Clone)]
pub struct Transplanted {
    pub skeleton: IrSkeleton,
    pub scale: f64,
    pub flipped: bool,
    pub muscle_bones: usize,
    pub ease_bones: usize,
    /// Source skeleton bounds before fitting (world rest, heads+tails).
    pub source_bounds: Aabb,
}

/// Why a transplant failed.
#[derive(Debug, Clone, PartialEq)]
pub enum TransplantError {
    /// The mesh handle is out of range.
    NoMesh,
    /// The mesh carries no skin binding and no skeleton was given.
    NoSkeleton,
    /// Source skeleton has no bones or zero height.
    DegenerateSource,
}

impl std::fmt::Display for TransplantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMesh => write!(f, "mesh not found"),
            Self::NoSkeleton => write!(f, "mesh has no skeleton binding"),
            Self::DegenerateSource => write!(f, "source skeleton is empty or flat"),
        }
    }
}
impl std::error::Error for TransplantError {}

fn bounds_of(s: &IrSkeleton) -> Aabb {
    let worlds = s.world_rest_matrices();
    let binds = s.world_bind_matrices();
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    let mut push = |p: Vec3| {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i]);
            hi[i] = hi[i].max(p[i]);
        }
    };
    for (b, (w, bw)) in s.bones.iter().zip(worlds.iter().zip(binds.iter())) {
        push(mat4_transform_point(w, [0.0; 3]));
        push(mat4_transform_point(w, [0.0, b.length, 0.0]));
        push(mat4_transform_point(bw, [0.0; 3]));
        push(mat4_transform_point(bw, [0.0, b.length, 0.0]));
    }
    (lo, hi)
}

fn toe_direction(s: &IrSkeleton) -> Option<f64> {
    // Sign of the Z component of (toe tail - root head) in world rest.
    let worlds = s.world_rest_matrices();
    let toe = s
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| b.name.to_ascii_lowercase().contains("toe"))
        .max_by_key(|(i, b)| (b.name.to_ascii_lowercase().contains(".l") || b.name.to_ascii_lowercase().ends_with("_l"), *i))?;
    let root = s.bones.iter().position(|b| b.parent_index < 0)?;
    let tail = mat4_transform_point(&worlds[toe.0], [0.0, toe.1.length, 0.0]);
    let head = mat4_transform_point(&worlds[root], [0.0; 3]);
    Some(tail[2] - head[2])
}

/// Fit `source` onto the mesh bounds. Returns a skeleton with the same ids,
/// names and hierarchy; world matrices are `M · W_src`.
pub fn fit_skeleton(source: &IrSkeleton, opts: &TransplantOptions) -> Result<Transplanted, TransplantError> {
    if source.bones.is_empty() {
        return Err(TransplantError::DegenerateSource);
    }
    let (slo, shi) = bounds_of(source);
    let src_h = shi[1] - slo[1];
    let (tlo, thi) = opts.mesh_bounds;
    let tgt_h = thi[1] - tlo[1];
    if !(src_h > 1e-9) || !(tgt_h > 1e-9) {
        return Err(TransplantError::DegenerateSource);
    }
    let scale = opts.scale.unwrap_or(tgt_h / src_h);
    if !(scale > 0.0) {
        return Err(TransplantError::DegenerateSource);
    }

    // Facing: source toes point +Z (muscle rigs) while the target faces -Z.
    let flipped = opts.flip_facing.unwrap_or_else(|| toe_direction(source).is_some_and(|z| z > 0.0));

    // M = T · Zmirror(if flipped) · S, mapping source world onto the mesh:
    // centre X/Z on the mesh, ground the lowest point. The scale is kept rigid
    // (baked into the source worlds' translations below) so every joint node —
    // including the root — is rigid; a scaled root node otherwise desyncs
    // Blender's per-bone rest (matrix_local, scale 1) from its pose
    // (inv(IBM) = node world, scale S) and deforms the mesh at rest.
    let mut m = Trs { t: [0.0; 3], r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }.to_mat4();
    if flipped {
        // Mirror Z: (x, y, z) -> (x, y, -z). Keeps Y up and X (left/right)
        // intact so the source's left stays on the target's left; only the
        // facing axis flips. A reflection (det -1), carried by Trs as a
        // negative X scale.
        let r: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        m = mat4_mul(&r, &m);
    }
    // Scaled+mirrored source bounds. Only Z is mirrored (the facing axis);
    // X and Y keep their sign.
    let sgn = if flipped { -1.0 } else { 1.0 };
    let mut nlo = [f64::MAX; 3];
    let mut nhi = [f64::MIN; 3];
    for i in 0..3 {
        let f = if i == 2 { sgn } else { 1.0 };
        let a = slo[i] * scale * f;
        let b = shi[i] * scale * f;
        nlo[i] = a.min(b);
        nhi[i] = a.max(b);
    }
    let tx = (tlo[0] + thi[0]) * 0.5 - (nlo[0] + nhi[0]) * 0.5;
    let tz = (tlo[2] + thi[2]) * 0.5 - (nlo[2] + nhi[2]) * 0.5;
    let ty = if opts.ground { tlo[1] - nlo[1] } else { 0.0 };
    m[12] += tx;
    m[13] += ty;
    m[14] += tz;

    // Bake the uniform scale into the source worlds' translations so the rigid
    // M below yields target-sized, rigid joint worlds (see the note on `m`).
    let scale_w = |w: &Mat4| -> Mat4 {
        let mut o = *w;
        o[12] *= scale;
        o[13] *= scale;
        o[14] *= scale;
        o
    };
    // Use the bind worlds for the rest chain too: the muscle rig's rest worlds
    // are translation-only (identity rotation) while its bind worlds carry each
    // bone's orientation (e.g. the 30° X on the blade/triceps bones). Keeping
    // rest == bind makes the node TRS (from rest_local), the skin IBM (from
    // bind_local) and the mesh binding share one orientation, so Blender's
    // per-bone rest frame matches inv(IBM) and the rest deform is the identity.
    let worlds: Vec<Mat4> = source.world_bind_matrices().iter().map(scale_w).collect();
    let binds: Vec<Mat4> = source.world_bind_matrices().iter().map(scale_w).collect();
    let mut new_rest: Vec<Mat4> = Vec::with_capacity(source.bones.len());
    let mut new_bind: Vec<Mat4> = Vec::with_capacity(source.bones.len());
    let mut bones: Vec<IrBone> = Vec::with_capacity(source.bones.len());
    let (mut muscle, mut ease) = (0usize, 0usize);
    for (i, b) in source.bones.iter().enumerate() {
        let wr = mat4_mul(&m, &worlds[i]);
        let wb = mat4_mul(&m, &binds[i]);
        let pr = if b.parent_index >= 0 { new_rest[b.parent_index as usize] } else { bw_math::IDENTITY };
        let pb = if b.parent_index >= 0 { new_bind[b.parent_index as usize] } else { bw_math::IDENTITY };
        let ir = mat4_inverse(&pr).unwrap_or(bw_math::IDENTITY);
        let ib = mat4_inverse(&pb).unwrap_or(bw_math::IDENTITY);
        let (lr, _) = Trs::from_mat4(&mat4_mul(&ir, &wr));
        let (lb, _) = Trs::from_mat4(&mat4_mul(&ib, &wb));
        let mut nb = b.clone();
        nb.rest_local = lr;
        nb.bind_local = lb;
        nb.length = b.length * scale;
        if opts.tag_muscles {
            match classify_bone(&b.name) {
                Some(MuscleKind::Muscle) => {
                    if !nb.semantic_tags.iter().any(|t| t == "muscle") {
                        nb.semantic_tags.push("muscle".into());
                    }
                    muscle += 1;
                }
                Some(MuscleKind::Ease) => {
                    if !nb.semantic_tags.iter().any(|t| t == "ease") {
                        nb.semantic_tags.push("ease".into());
                    }
                    ease += 1;
                }
                None => {}
            }
        }
        new_rest.push(wr);
        new_bind.push(wb);
        bones.push(nb);
    }

    let mut sk = IrSkeleton { id: source.id, name: source.name.clone(), bones, root_count: 0 };
    sk.recount_roots();
    Ok(Transplanted { skeleton: sk, scale, flipped, muscle_bones: muscle, ease_bones: ease, source_bounds: (slo, shi) })
}

fn side_of(name: &str) -> Option<f64> {
    let n = name.to_ascii_lowercase();
    if n.contains(".l") || n.contains("_l") || n.contains("left") {
        Some(1.0)
    } else if n.contains(".r") || n.contains("_r") || n.contains("right") {
        Some(-1.0)
    } else {
        None
    }
}

/// Snap each side's foot chain onto the mesh's actual foot: the ankle lands on
/// the leg axis at ankle height, the toe bone's head lands at the ball of the
/// foot (35% from the ankle towards the toe tip) and its length reaches the
/// toe tip, and the shin's length closes the gap to the moved ankle. Returns
/// the number of sides snapped.
pub fn snap_feet_to_mesh(sk: &mut IrSkeleton, positions: &[[f32; 3]], bounds: Aabb) -> usize {
    let h = (bounds.1[1] - bounds.0[1]).max(1e-9);
    let cx = (bounds.0[0] + bounds.1[0]) * 0.5;
    let mut worlds = sk.world_rest_matrices();
    let head = |worlds: &[Mat4], i: usize| mat4_transform_point(&worlds[i], [0.0; 3]);
    let mut snapped = 0usize;
    for side_sign in [1.0, -1.0] {
        let foot = sk
            .bones
            .iter()
            .position(|b| b.name.to_ascii_lowercase().contains("foot") && side_of(&b.name) == Some(side_sign));
        let Some(fi) = foot else { continue };
        let Some(ti) = sk
            .bones
            .iter()
            .position(|b| b.name.to_ascii_lowercase().contains("toe") && side_of(&b.name) == Some(side_sign))
        else {
            continue;
        };
        let ah = head(&worlds, fi);
        // Leg axis: centroid of mesh vertices in a band around the ankle, on
        // this side of the body and near this leg.
        let (mut sx, mut sz, mut n) = (0.0f64, 0.0f64, 0usize);
        for p in positions {
            let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
            // Shin band above the ankle, so foot/toe vertices do not bias it.
            if y < ah[1] + 0.05 * h || y > ah[1] + 0.25 * h {
                continue;
            }
            if (x - cx).signum() != side_sign || (x - ah[0]).abs() > 0.4 * h {
                continue;
            }
            sx += x;
            sz += z;
            n += 1;
        }
        if n == 0 {
            continue;
        }
        let ankle = [sx / n as f64, ah[1], sz / n as f64];
        // Move the ankle: rest_local.t is in parent space, and the current
        // local t equals inv(parent world) applied to the current head, so the
        // new local t is simply inv(parent world) applied to the target.
        let pw = if sk.bones[fi].parent_index >= 0 { worlds[sk.bones[fi].parent_index as usize] } else { bw_math::IDENTITY };
        let ip = mat4_inverse(&pw).unwrap_or(bw_math::IDENTITY);
        let old_t = sk.bones[fi].rest_local.t;
        sk.bones[fi].rest_local.t = mat4_transform_point(&ip, ankle);
        // The bind pose follows the snap (the mesh is bound after it), keeping
        // any pre-existing bind-vs-rest offset as a delta, so the skeleton's
        // bind chain and the rebound meshes share one post-snap pose.
        let d = [sk.bones[fi].rest_local.t[0] - old_t[0], sk.bones[fi].rest_local.t[1] - old_t[1], sk.bones[fi].rest_local.t[2] - old_t[2]];
        sk.bones[fi].bind_local.t = [sk.bones[fi].bind_local.t[0] + d[0], sk.bones[fi].bind_local.t[1] + d[1], sk.bones[fi].bind_local.t[2] + d[2]];
        worlds = sk.world_rest_matrices();
        let ah2 = head(&worlds, fi);
        // Toe tip: the low vertex furthest along the facing direction.
        let fs = (head(&worlds, ti)[2] - ah2[2]).signum();
        let facing = if fs == 0.0 { -1.0 } else { fs };
        let mut tip: Option<[f64; 3]> = None;
        let mut best = f64::NEG_INFINITY;
        for p in positions {
            let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
            if y > ah2[1] + 0.08 * h || (x - ah2[0]).abs() > 0.35 * h || (x - cx).signum() != side_sign {
                continue;
            }
            let d = facing * z;
            if d > best {
                best = d;
                tip = Some([x, y, z]);
            }
        }
        if let Some(tip) = tip {
            // Ball of the foot: 35% from the ankle towards the toe tip.
            let ball = [ah2[0] + 0.35 * (tip[0] - ah2[0]), ah2[1], ah2[2] + 0.35 * (tip[2] - ah2[2])];
            let ptw = if sk.bones[ti].parent_index >= 0 { worlds[sk.bones[ti].parent_index as usize] } else { bw_math::IDENTITY };
            let ipt = mat4_inverse(&ptw).unwrap_or(bw_math::IDENTITY);
            // Same trick as the ankle: the new local t is inv(parent world)
            // applied to the ball-of-the-foot point; the bind pose follows.
            let old_tt = sk.bones[ti].rest_local.t;
            sk.bones[ti].rest_local.t = mat4_transform_point(&ipt, ball);
            let dt = [sk.bones[ti].rest_local.t[0] - old_tt[0], sk.bones[ti].rest_local.t[1] - old_tt[1], sk.bones[ti].rest_local.t[2] - old_tt[2]];
            sk.bones[ti].bind_local.t = [sk.bones[ti].bind_local.t[0] + dt[0], sk.bones[ti].bind_local.t[1] + dt[1], sk.bones[ti].bind_local.t[2] + dt[2]];
            sk.bones[ti].length = bw_math::length([tip[0] - ball[0], tip[1] - ball[1], tip[2] - ball[2]]);
            worlds = sk.world_rest_matrices();
        }
        // Close the shin gap: its tail should reach the moved ankle.
        if sk.bones[fi].parent_index >= 0 {
            let shi = sk.bones[fi].parent_index as usize;
            let nm = sk.bones[shi].name.to_ascii_lowercase();
            if nm.contains("shin") || nm.contains("calf") {
                let sh = head(&worlds, shi);
                sk.bones[shi].length = bw_math::length([ah2[0] - sh[0], ah2[1] - sh[1], ah2[2] - sh[2]]);
            }
        }
        snapped += 1;
    }
    snapped
}

/// Replace the skeleton bound to `mesh` in `scene` with `source` fitted onto
/// the mesh's bounds. The mesh's skin binding is cleared (bone count changes);
/// rebind with `bw_skinning::plan_bind` + `auto_weights`. Clips keep their
/// bone ids because the hierarchy is preserved.
pub fn transplant_scene(
    scene: &mut IrScene,
    mesh: MeshId,
    source: &IrSkeleton,
    opts: &TransplantOptions,
) -> Result<Transplanted, TransplantError> {
    let m = scene.meshes.get(mesh as usize).ok_or(TransplantError::NoMesh)?;
    let sk_id = m.skin.as_ref().map(|s| s.skeleton).unwrap_or(u32::MAX);
    let mut o = opts.clone();
    if o.scale.is_none() {
        // Bounds in mesh-local space; the harness places the mesh at identity.
        let mut lo = [f64::MAX; 3];
        let mut hi = [f64::MIN; 3];
        for p in &m.positions {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i] as f64);
                hi[i] = hi[i].max(p[i] as f64);
            }
        }
        o.mesh_bounds = (lo, hi);
    }
    let fitted = fit_skeleton(source, &o)?;
    let idx = if sk_id != u32::MAX {
        scene.skeletons.iter().position(|s| s.id == sk_id).ok_or(TransplantError::NoSkeleton)?
    } else {
        0
    };
    let mut sk = fitted.skeleton.clone();
    sk.id = scene.skeletons[idx].id; // keep the id the skin/clips reference
    // Feet on the mesh's actual feet: ankle on the leg axis, toes at the tips.
    snap_feet_to_mesh(&mut sk, &m.positions, o.mesh_bounds);
    scene.skeletons[idx] = sk.clone();
    if let Some(skin) = scene.meshes[mesh as usize].skin.as_mut() {
        skin.influences_per_vertex.clear();
        skin.inverse_bind_matrices.clear();
    }
    Ok(fitted)
}

/// Copy a source clip onto a transplanted skeleton.
///
/// The transplant preserves the source's bone ids, names and hierarchy, so
/// the clip's channels stay valid verbatim: rotation keys are copied as-is
/// and translation keys are scaled. The rest chain is translation-only in
/// both skeletons (the fit bakes the scale into the translations), so every
/// non-root bone's local key frame is identical to the source's.
///
/// When the fit mirrored the source (Z-mirror `diag(1,1,-1)`, baked into the
/// root bone's local TRS as Ry180 rotation + negative X scale), the mirror
/// lives in the rest chain, so only the root's channels need fixing: its
/// rotation keys are left-multiplied by `F = Ry180` (the sampler applies the
/// root's rest Ry180 as an extra left factor once the negative X scale is
/// present, and `F·F = diag(1,1,-1)` is exactly the mirror), and its
/// translation keys get only their Z negated (the facing axis); X
/// (left/right) and Y (up) are left alone. The played world pose therefore
/// equals the Z-mirrored source's world pose with left/right preserved. The
/// generic humanoid retargeter must NOT be used here: with identical bone
/// names it applies a per-bone `align_rest` twist that is arbitrary for a
/// mirrored twin, scrambling the leg/foot/spine keys.
///
/// `dst_skeleton` is the skeleton id the channels are rewritten to: the
/// transplant keeps the target's skeleton id, not the source's, so the
/// source's channel ids would dangle and the writer would drop the clip.
pub fn copy_clip(src: &IrSkeleton, clip: &IrAnimationClip, scale: f64, flipped: bool, dst_skeleton: SkeletonId) -> IrAnimationClip {
    let root_id = src.bones.iter().find(|b| b.parent_index < 0).map(|b| b.id);
    // Ry180 as a quaternion (x, y, z, w).
    const FLIP: bw_math::Quat = [0.0, 1.0, 0.0, 0.0];
    let mut channels = Vec::with_capacity(clip.channels.len());
    for ch in &clip.channels {
        let mut c = ch.clone();
        if let AnimTarget::Bone { skeleton, .. } = &mut c.target {
            *skeleton = dst_skeleton;
        }
        let is_root = matches!(&ch.target, AnimTarget::Bone { bone_id, .. } if root_id == Some(*bone_id));
        match ch.path {
            AnimPath::Rotation if is_root && flipped => {
                for v in c.values.chunks_exact_mut(4) {
                    let q = bw_math::quat_mul(FLIP, [v[0] as f64, v[1] as f64, v[2] as f64, v[3] as f64]);
                    v.copy_from_slice(&[q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
                }
            }
            AnimPath::Translation => {
                // Z-mirror: only the facing axis (Z) flips; X keeps left/right.
                let sz = if is_root && flipped { -1.0 } else { 1.0 };
                for v in c.values.chunks_exact_mut(3) {
                    v[0] *= scale as f32;
                    v[1] *= scale as f32;
                    v[2] *= (scale * sz) as f32;
                }
            }
            _ => {}
        }
        channels.push(c);
    }
    IrAnimationClip { name: clip.name.clone(), channels }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bone(id: u32, parent: i32, name: &str, t: Vec3, len: f64) -> IrBone {
        IrBone {
            id,
            parent_index: parent,
            name: name.into(),
            rest_local: Trs { t, r: bw_math::QUAT_IDENTITY, s: [1.0; 3] },
            bind_local: Trs { t, r: bw_math::QUAT_IDENTITY, s: [1.0; 3] },
            length: len,
            roll: 0.0,
            role: Default::default(),
            side: Default::default(),
            deform: true,
            semantic_tags: Vec::new(),
            limits: None,
            symmetry_partner: None,
            standard_map: Default::default(),
            display: Default::default(),
            envelope: None,
            extensions: Default::default(),
        }
    }

    /// Muscle-rig-like: +Z forward, toes at +z, 1 m tall, muscle + ease bones.
    fn muscle_rig() -> IrSkeleton {
        let mut bones = vec![
            bone(0, -1, "root", [0.0, 0.0, 0.0], 0.1),
            bone(1, 0, "pelvis", [0.0, 1.0, 0.0], 0.1),
            bone(2, 1, "thigh_r", [0.1, -0.45, 0.0], 0.45),
            bone(3, 2, "shin_r", [0.0, -0.45, 0.0], 0.45),
            bone(4, 3, "foot_r", [0.0, -0.45, 0.0], 0.05),
            bone(5, 4, "toes_r", [0.0, 0.0, 0.09], 0.08),
            bone(6, 1, "pectoral_inner_r", [0.05, 0.5, -0.1], 0.12),
            bone(7, 2, "thigh_ease1_r", [0.0, -0.2, 0.0], 0.1),
        ];
        let mut sk = IrSkeleton { id: 0, name: "muscle".into(), bones: std::mem::take(&mut bones), root_count: 0 };
        sk.recount_roots();
        sk
    }

    #[test]
    fn classify_muscle_rig_names() {
        assert_eq!(classify_bone("pectoral_inner_r"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("latissimus_arm_l"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("triceps_blade_r"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("blade_top_l"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("trapezius_clavicle_r"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("coracobrachialis_arm_l"), Some(MuscleKind::Muscle));
        assert_eq!(classify_bone("upper_arm_ease1_r"), Some(MuscleKind::Ease));
        assert_eq!(classify_bone("thigh_ease2_l"), Some(MuscleKind::Ease));
        assert_eq!(classify_bone("shin_r"), None);
        assert_eq!(classify_bone("toes_l"), None);
        assert_eq!(classify_bone("head"), None);
    }

    #[test]
    fn fit_flips_plus_z_source_onto_minus_z_target() {
        let src = muscle_rig();
        // Target: 1.8 m tall mesh facing -Z (toes at lo.z), feet on the ground.
        let opts = TransplantOptions { mesh_bounds: ([-0.3, 0.0, -0.2], [0.3, 1.8, 0.25]), ..Default::default() };
        let t = fit_skeleton(&src, &opts).unwrap();
        assert!(t.flipped, "muscle rig (+Z toes) must flip onto a -Z target");
        // Source spans y -0.35..1.62 (pectoral tail; height 1.97); target 1.8.
        assert!((t.scale - 1.8 / 1.97).abs() < 1e-9, "scale = 1.8/1.97, got {}", t.scale);
        let w = t.skeleton.world_rest_matrices();
        let head = |i: usize| mat4_transform_point(&w[i], [0.0; 3]);
        let tail = |i: usize| mat4_transform_point(&w[i], [0.0, t.skeleton.bones[i].length, 0.0]);
        // toes_r is bone 5: after the flip its tail must be at -Z (toes side).
        let (th, tt) = (head(4), tail(5));
        assert!(tt[2] < th[2], "toe tail z {:.3} must be behind foot head z {:.3}", tt[2], th[2]);
        // Grounded: lowest skeleton point at mesh y=0.
        let lowest = w.iter().map(|m| mat4_transform_point(m, [0.0; 3])[1]).fold(f64::MAX, f64::min);
        assert!(lowest.abs() < 1e-9, "skeleton must be grounded, lowest y = {lowest}");
        // Height: root head at 0, pelvis top near 1.8*scale-ish; toes near ground.
        assert!(tt[1] < 0.2, "toes must sit near the floor, y = {}", tt[1]);
        assert_eq!(t.muscle_bones, 1);
        assert_eq!(t.ease_bones, 1);
        assert!(t.skeleton.bones[6].semantic_tags.contains(&"muscle".to_string()));
        assert!(t.skeleton.bones[7].semantic_tags.contains(&"ease".to_string()));
    }

    #[test]
    fn fit_keeps_minus_z_source_unflipped() {
        let mut src = muscle_rig();
        // Mirror the rig to -Z forward: toes at -z.
        for b in &mut src.bones {
            b.rest_local.t[2] = -b.rest_local.t[2];
            b.bind_local.t[2] = -b.bind_local.t[2];
        }
        let opts = TransplantOptions { mesh_bounds: ([-0.3, 0.0, -0.2], [0.3, 1.8, 0.25]), ..Default::default() };
        let t = fit_skeleton(&src, &opts).unwrap();
        assert!(!t.flipped);
        let w = t.skeleton.world_rest_matrices();
        let foot_head = mat4_transform_point(&w[4], [0.0; 3]);
        let toe_tail = mat4_transform_point(&w[5], [0.0, src.bones[5].length * t.scale, 0.0]);
        assert!(toe_tail[2] < foot_head[2], "toes stay at -Z");
    }

    #[test]
    fn fit_explicit_scale_and_no_ground() {
        let src = muscle_rig();
        let opts = TransplantOptions { mesh_bounds: ([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]), scale: Some(2.0), ground: false, ..Default::default() };
        let t = fit_skeleton(&src, &opts).unwrap();
        assert!((t.scale - 2.0).abs() < 1e-12);
        // Bone lengths doubled.
        assert!((t.skeleton.bones[1].length - 0.2).abs() < 1e-12);
    }

    #[test]
    fn snap_feet_puts_ankle_on_leg_axis_and_toes_at_the_tip() {
        let src = muscle_rig();
        // Mesh: right leg column at x=-0.15 (the fit mirrors +x source to -x),
        // shin band y 0..0.45 at z=-0.05, one toe-tip vertex forward at z=-0.24.
        let mut pos: Vec<[f32; 3]> = Vec::new();
        for y in [0.0f32, 0.15, 0.3, 0.45] {
            pos.push([-0.15, y, -0.05]);
        }
        pos.push([-0.15, 0.02, -0.24]); // toe tip
        pos.push([0.0, 1.2, 0.0]); // torso, ignored by the foot bands
        let opts = TransplantOptions { mesh_bounds: ([-0.3, 0.0, -0.25], [0.3, 1.8, 0.25]), ..Default::default() };
        let mut t = fit_skeleton(&src, &opts).unwrap();
        let n = snap_feet_to_mesh(&mut t.skeleton, &pos, opts.mesh_bounds);
        assert_eq!(n, 1, "only the right foot exists");
        let w = t.skeleton.world_rest_matrices();
        let head = |i: usize| mat4_transform_point(&w[i], [0.0; 3]);
        let fi = t.skeleton.bones.iter().position(|b| b.name == "foot_r").unwrap();
        let ti = t.skeleton.bones.iter().position(|b| b.name == "toes_r").unwrap();
        let ah = head(fi);
        // Ankle on the leg axis: the band centroid is exactly (-0.15, *, -0.05).
        assert!((ah[0] + 0.15).abs() < 1e-6, "ankle x {}", ah[0]);
        assert!((ah[2] + 0.05).abs() < 1e-6, "ankle z {}", ah[2]);
        // Toe head at the ball: 35% from the ankle towards the toe tip.
        let th = head(ti);
        assert!((th[0] - (ah[0] + 0.35 * (-0.15 - ah[0]))).abs() < 1e-6, "ball x {}", th[0]);
        assert!((th[2] - (ah[2] + 0.35 * (-0.24 - ah[2]))).abs() < 1e-6, "ball z {}", th[2]);
        // Toe length reaches the tip.
        let want_len = ((-0.15 - th[0]).powi(2) + (0.02 - th[1]).powi(2) + (-0.24 - th[2]).powi(2)).sqrt();
        assert!((t.skeleton.bones[ti].length - want_len).abs() < 1e-6, "toe length {}", t.skeleton.bones[ti].length);
        // Toes in front of the ankle (-Z facing).
        assert!(th[2] < ah[2], "toe z {} must be ahead of ankle z {}", th[2], ah[2]);
        // Shin length closes the gap to the moved ankle.
        let si = t.skeleton.bones.iter().position(|b| b.name == "shin_r").unwrap();
        let sh = head(si);
        let want_shin = ((ah[0] - sh[0]).powi(2) + (ah[1] - sh[1]).powi(2) + (ah[2] - sh[2]).powi(2)).sqrt();
        assert!((t.skeleton.bones[si].length - want_shin).abs() < 1e-6, "shin length {}", t.skeleton.bones[si].length);
    }

    #[test]
    fn transplant_scene_replaces_skeleton_and_clears_skin() {
        use bw_ir::{IrMesh, IrSkinBinding};
        let mut scene = IrScene::default();
        let sk = muscle_rig();
        scene.skeletons.push(IrSkeleton { id: 7, ..sk });
        scene.meshes.push(IrMesh {
            id: 0,
            name: "body".into(),
            positions: vec![[0.0f32, 0.0, 0.0], [0.1, 1.8, 0.0]],
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            indices: vec![0, 1],
            submeshes: Vec::new(),
            blend_shapes: Vec::new(),
            skin: Some(IrSkinBinding {
                skeleton: 7,
                influences_per_vertex: vec![vec![], vec![]],
                inverse_bind_matrices: vec![[0.0; 16]; 8],
            }),
        });
        let opts = TransplantOptions::default();
        let t = transplant_scene(&mut scene, 0, &muscle_rig(), &opts).unwrap();
        assert_eq!(scene.skeletons.len(), 1);
        assert_eq!(scene.skeletons[0].id, 7, "skeleton id must survive");
        assert_eq!(scene.skeletons[0].bones.len(), 8);
        let skin = scene.meshes[0].skin.as_ref().unwrap();
        assert!(skin.influences_per_vertex.is_empty(), "old influences must be cleared for rebind");
        assert_eq!(t.muscle_bones, 1);
    }
}