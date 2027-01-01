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
use bw_math::{Mat4, Quat, Trs, Vec3, mat4_inverse, mat4_mul, mat4_transform_point};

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
    /// `None` = auto: flip when the source's toes and the target face
    /// opposite ways along Z ([`TransplantOptions::target_facing`]).
    pub flip_facing: Option<bool>,
    /// Which way the target faces along Z: `Some(1.0)` toes at +Z (the glTF
    /// convention most bodies use), `Some(-1.0)` toes at -Z. `None` assumes
    /// Bonewrite's canonical -Z. [`transplant_scene`] measures it from the
    /// rig it replaces, else from the mesh's feet ([`target_facing`]).
    pub target_facing: Option<f64>,
    /// Uniform scale; `None` = target height / source height.
    pub scale: Option<f64>,
    /// Put the skeleton's lowest point at the mesh's lowest point (default).
    pub ground: bool,
    /// Tag classified bones with `semantic_tags` `"muscle"` / `"ease"`.
    pub tag_muscles: bool,
    /// [`transplant_scene`] only: conform the fitted skeleton to the joints
    /// of the rig it replaces ([`conform_to_rig`]). On by default.
    pub conform: bool,
    /// [`transplant_scene`] only: turn the bones' frames so +Y runs along
    /// each bone ([`align_bone_axes`]); carry clips with
    /// [`Transplanted::carry_clip`]. On by default.
    pub align_axes: bool,
    /// [`transplant_scene`] only: give the new bones VRM humanoid names
    /// (`standard_map["humanoid"]`, [`crate::assign_vrm_humanoid`]) so the
    /// result exports as `.vrm` and retargets by role. On by default.
    pub humanoid_map: bool,
}

impl Default for TransplantOptions {
    fn default() -> Self {
        Self { mesh_bounds: ([0.0; 3], [0.0; 3]), flip_facing: None, target_facing: None, scale: None, ground: true, tag_muscles: true, conform: true, align_axes: true, humanoid_map: true }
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
    /// [`transplant_scene`] only: what the conform step pinned.
    pub conform: ConformReport,
    /// [`transplant_scene`] only: feet snapped onto the mesh (0..=2).
    pub feet_snapped: usize,
    /// [`transplant_scene`] only: the scene's own clips on the replaced
    /// skeleton and what happened to them.
    pub scene_clips: Vec<SceneClipFate>,
    /// [`transplant_scene`] only: per-bone frame turns of
    /// [`align_bone_axes`] (empty when not aligned).
    pub axis_fix: Vec<Quat>,
    /// [`transplant_scene`] only: muscle/ease leaves shortened to stay
    /// within their parent ([`cap_helper_lengths`]).
    pub helpers_capped: usize,
    /// [`transplant_scene`] only: the VRM humanoid names given to the new
    /// bones ([`TransplantOptions::humanoid_map`]).
    pub humanoid: crate::HumanoidAssignment,
    /// [`transplant_scene`] only: bones whose mirrored frames
    /// [`unmirror_frames`] made proper (empty or all false: none).
    pub unmirrored: Vec<bool>,
    /// [`transplant_scene`] only: rig data of the replaced skeleton that was
    /// moved or removed ([`prune_rig_refs`]), one line each.
    pub rig_notes: Vec<String>,
    /// [`transplant_scene`] only: the target's measured facing (None when
    /// the caller gave [`TransplantOptions::target_facing`]).
    pub facing: Option<Facing>,
    /// [`transplant_scene`] only: each forearm's roll into the mesh's hand.
    pub hand_twist: Vec<HandTwist>,
}

impl Transplanted {
    /// Carry a clip of the transplanted `source` skeleton onto the result:
    /// [`copy_clip`] (scale, facing flip, skeleton id) then
    /// [`reframe_clip`] with this transplant's axis turns.
    pub fn carry_clip(&self, source: &IrSkeleton, clip: &IrAnimationClip, target_skeleton: SkeletonId) -> IrAnimationClip {
        let mut c = copy_clip(source, clip, self.scale, self.flipped, target_skeleton);
        unmirror_clip(&mut c, &self.skeleton, &self.unmirrored);
        if !self.axis_fix.is_empty() {
            reframe_clip(&mut c, &self.skeleton, &self.axis_fix);
        }
        c
    }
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
    toe_direction_in(s, &bw_math::IDENTITY)
}

/// Z of (toe tail - root head) in world rest, the skeleton placed by `node`
/// (its carrier node's world).
fn toe_direction_in(s: &IrSkeleton, node: &Mat4) -> Option<f64> {
    let worlds: Vec<Mat4> = s.world_rest_matrices().iter().map(|w| mat4_mul(node, w)).collect();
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

/// Which way a body faces along Z, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Facing {
    /// 1.0: toes at +Z; -1.0: toes at -Z.
    pub sign: f64,
    /// "mesh feet", "replaced rig" or "assumed -Z".
    pub evidence: &'static str,
    /// Per-side (+Z, -Z) foot reach from the leg axis, in mesh units (empty
    /// when the feet were not readable).
    pub foot_reach: Vec<(f64, f64)>,
    /// The replaced rig's toe direction (sign), when it has toe bones.
    pub rig_sign: Option<f64>,
}

/// Which way the body in `positions` faces: from its feet, where the toes
/// reach much further ahead of the leg axis than the heels reach behind it
/// (all in mesh space, so no node transform can confuse it). Each side
/// compares the 1st/99th percentile of the low vertices' Z against the
/// shin's centroid; both sides must agree and the difference must exceed 2 %
/// of the body height. Falls back to the replaced rig's toe bones (`rig`:
/// toe-tail Z minus root-head Z in the mesh's space), then to -Z.
pub fn target_facing(positions: &[[f32; 3]], bounds: Aabb, rig: Option<f64>) -> Facing {
    let h = (bounds.1[1] - bounds.0[1]).max(1e-9);
    let (lo, cx) = (bounds.0[1], (bounds.0[0] + bounds.1[0]) * 0.5);
    let pct = |v: &mut Vec<f64>, q: f64| {
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * q).round() as usize]
    };
    let mut reach = Vec::new();
    let mut votes = Vec::new();
    for side in [1.0f64, -1.0] {
        let near = |p: &[f32; 3]| ((p[0] as f64 - cx) * side) > 0.02 * h && ((p[0] as f64 - cx) * side) < 0.25 * h;
        let shin: Vec<f64> = positions.iter().filter(|p| near(p) && (p[1] as f64) > lo + 0.08 * h && (p[1] as f64) < lo + 0.16 * h).map(|p| p[2] as f64).collect();
        let mut foot: Vec<f64> = positions.iter().filter(|p| near(p) && (p[1] as f64) < lo + 0.03 * h).map(|p| p[2] as f64).collect();
        if shin.len() < 8 || foot.len() < 8 {
            continue;
        }
        let axis = shin.iter().sum::<f64>() / shin.len() as f64;
        let (back, fwd) = (axis - pct(&mut foot, 0.01), pct(&mut foot, 0.99) - axis);
        reach.push((fwd, back));
        if (fwd - back).abs() > 0.02 * h {
            votes.push((fwd - back).signum());
        }
    }
    let rig_sign = rig.filter(|z| z.abs() > 1e-9).map(f64::signum);
    if votes.len() == 2 && votes[0] == votes[1] {
        return Facing { sign: votes[0], evidence: "mesh feet", foot_reach: reach, rig_sign };
    }
    match rig_sign {
        Some(s) => Facing { sign: s, evidence: "replaced rig", foot_reach: reach, rig_sign },
        None => Facing { sign: -1.0, evidence: "assumed -Z", foot_reach: reach, rig_sign },
    }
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

    // Facing: mirror only when the source's toes and the target face opposite
    // ways. (Assuming every target faces -Z put the +Z muscle rig backwards
    // in a +Z body: toes at her heels, pectorals on her back.)
    let target = opts.target_facing.unwrap_or(-1.0);
    let flipped = opts.flip_facing.unwrap_or_else(|| toe_direction(source).is_some_and(|z| z.abs() > 1e-9 && z.signum() != target.signum()));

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
        let (mut lr, _) = Trs::from_mat4(&mat4_mul(&ir, &wr));
        let (mut lb, _) = Trs::from_mat4(&mat4_mul(&ib, &wb));
        // The bind worlds come from f32 inverse bind matrices: a rotated
        // bone decomposes to a scale of 1 ± 1e-8. The fit is rigid, so that
        // is noise (a real bone scale is far larger).
        for s in lr.s.iter_mut().chain(lb.s.iter_mut()) {
            if (s.abs() - 1.0).abs() < 1e-6 {
                *s = s.signum();
            }
        }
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
    Ok(Transplanted {
        skeleton: sk,
        scale,
        flipped,
        muscle_bones: muscle,
        ease_bones: ease,
        source_bounds: (slo, shi),
        conform: ConformReport::default(),
        feet_snapped: 0,
        scene_clips: Vec::new(),
        axis_fix: Vec::new(),
        helpers_capped: 0,
        humanoid: Default::default(),
        unmirrored: Vec::new(),
        rig_notes: Vec::new(),
        facing: None,
        hand_twist: Vec::new(),
    })
}

/// Turn every non-root bone's local frame so its +Y (the axis Bonewrite's
/// skinner, display and rig checks read as head -> tail) runs along the
/// bone. Returns the local turn `X[i]` of each bone (identity where nothing
/// changed); [`reframe_clip`] applies the same turns to clips.
///
/// glTF has no bone tails, and rigs exported with unrotated joints (the human
/// muscle rigs: every joint's +Y is world up whether the arm hangs down or
/// not) import with tails pointing anywhere; the auto weights then measure
/// distances to segments that cross other limbs (run 18: elbow vertices
/// weighted to a hand segment pointing back up the forearm).
///
/// The direction: the child that continues the chain (best aligned with the
/// parent -> bone direction; muscle and ease children only when there is no
/// other), and the length reaches that child. A leaf takes the twin's
/// direction when it shares a sibling's head (ease bones), else the parent ->
/// bone direction, else the parent's; muscle and ease leaves are capped to
/// what is left of their parent's span so they do not reach across a joint.
///
/// World positions do not move: `r_i' = X_parent^-1 r_i X_i`, `t_i' =
/// X_parent^-1 t_i` for rest and bind alike. Bones with a non-unit scale
/// (the root's facing mirror) and their parents keep their frames.
pub fn align_bone_axes(sk: &mut IrSkeleton) -> Vec<Quat> {
    let n = sk.bones.len();
    let id = bw_math::QUAT_IDENTITY;
    let mut fix = vec![id; n];
    if n == 0 {
        return fix;
    }
    let parents: Vec<Option<usize>> = sk.bones.iter().map(|b| usize::try_from(b.parent_index).ok().filter(|&p| p < n)).collect();
    let w = sk.world_rest_matrices();
    let head = |i: usize| head_of(&w[i]);
    // A turn commutes with a uniform positive scale only.
    let uniform = |s: Vec3| s[0] > 0.0 && (s[0] - s[1]).abs() < 1e-9 && (s[0] - s[2]).abs() < 1e-9;
    let helper = |i: usize| classify_bone(&sk.bones[i].name).is_some();
    let children: Vec<Vec<usize>> = (0..n).map(|i| (0..n).filter(|&c| parents[c] == Some(i)).collect()).collect();
    let dir = |a: Vec3, b: Vec3| bw_math::normalize(bw_math::sub(b, a));
    // World direction + length wanted for each bone (None: keep).
    let mut want: Vec<Option<(Vec3, f64)>> = vec![None; n];
    // Main bones first (twins and muscle leaves read their results).
    let order: Vec<usize> = depth_order(sk, &vec![true; n]);
    for &i in &order {
        let Some(p) = parents[i] else { continue };
        let b = &sk.bones[i];
        if !uniform(b.rest_local.s) || !uniform(b.bind_local.s) {
            continue;
        }
        // Ribs and the sternum come with their own frames along the bone
        // (crate::ribcage). Re-aimed they pointed up the spine (a rib is a
        // leaf: "parent -> bone") and the sternum at a girdle, and the heat
        // weights then read segments that are not where the ribs are.
        if crate::ribcage::is_ribcage_bone(b) {
            continue;
        }
        let hi = head(i);
        let incoming = dir(head(p), hi).or_else(|| want[p].map(|w| w.0));
        let kids: Vec<usize> = children[i].iter().copied().filter(|&c| bw_math::length(bw_math::sub(head(c), hi)) > 1e-4).collect();
        let main: Vec<usize> = kids.iter().copied().filter(|&c| !helper(c)).collect();
        let pool = if main.is_empty() { &kids } else { &main };
        if !helper(i) && !pool.is_empty() {
            let reference = incoming.unwrap_or_else(|| dir(hi, mat4_transform_point(&w[i], [0.0, 1.0, 0.0])).unwrap_or([0.0, 1.0, 0.0]));
            let c = *pool
                .iter()
                .max_by(|&&a, &&c| {
                    let da = dir(hi, head(a)).map_or(-2.0, |d| bw_math::dot(d, reference));
                    let dc = dir(hi, head(c)).map_or(-2.0, |d| bw_math::dot(d, reference));
                    da.total_cmp(&dc)
                })
                .expect("non-empty");
            let d = bw_math::sub(head(c), hi);
            want[i] = Some((bw_math::normalize(d).expect("kept > 1e-4"), bw_math::length(d)));
            continue;
        }
        // Leaf (or a helper bone): a twin's direction, else the incoming one.
        let twin = (0..n).find(|&j| j != i && parents[j] == Some(p) && !helper(j) && want[j].is_some() && bw_math::length(bw_math::sub(head(j), hi)) < 1e-3);
        let (d, mut len) = match twin {
            Some(j) => (want[j].unwrap().0, b.length.min(want[j].unwrap().1)),
            None => match incoming {
                Some(d) => (d, b.length),
                None => continue,
            },
        };
        if twin.is_some() {
            len = len.max(1e-3);
        }
        want[i] = Some((d, len));
    }
    // Local turns: X_i maps local +Y onto the wanted direction in i's frame.
    for i in 0..n {
        let Some((d, len)) = want[i] else { continue };
        let inv = mat4_inverse(&w[i]).unwrap_or(bw_math::IDENTITY);
        let o = mat4_transform_point(&inv, [0.0; 3]);
        let e = bw_math::sub(mat4_transform_point(&inv, d), o);
        let Some(e) = bw_math::normalize(e) else { continue };
        let x = bw_math::quat_from_to([0.0, 1.0, 0.0], e);
        if bw_math::quat_angle(x) > 1e-9 {
            fix[i] = x;
        }
        sk.bones[i].length = len;
    }
    for i in 0..n {
        let xp = parents[i].map_or(id, |p| fix[p]);
        let xpi = bw_math::quat_conj(xp);
        let b = &mut sk.bones[i];
        for t in [&mut b.rest_local, &mut b.bind_local] {
            t.t = bw_math::quat_rotate(xpi, t.t);
            t.r = bw_math::quat_normalize(bw_math::quat_mul(bw_math::quat_mul(xpi, t.r), fix[i])).unwrap_or(t.r);
        }
    }
    fix
}

/// Keep muscle and ease leaves inside their parent's span: each one's tail
/// stops `margin` (a fraction of the parent's length) short of the parent's
/// tail, so a muscle riding the upper arm does not reach past the elbow and
/// claim the forearm's vertices in the auto weights (run 18: pectoral and
/// biceps segments 3.5 cm past her elbow led 7 % of her forearm). Run after
/// every step that moves joints or stretches bones (conform, feet snap).
/// Returns the number of bones shortened.
pub fn cap_helper_lengths(sk: &mut IrSkeleton, margin: f64) -> usize {
    let n = sk.bones.len();
    let w = sk.world_rest_matrices();
    let mut capped = 0;
    for i in 0..n {
        let Some(p) = usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < n) else { continue };
        if classify_bone(&sk.bones[i].name).is_none() || (0..n).any(|c| sk.bones[c].parent_index == i as i32) {
            continue;
        }
        let (ph, pl) = (head_of(&w[p]), sk.bones[p].length);
        let Some(pd) = bw_math::normalize(bw_math::sub(mat4_transform_point(&w[p], [0.0, 1.0, 0.0]), ph)) else { continue };
        let (h, d) = (head_of(&w[i]), bw_math::normalize(bw_math::sub(mat4_transform_point(&w[i], [0.0, 1.0, 0.0]), head_of(&w[i]))));
        let Some(d) = d else { continue };
        // How far along its own axis the bone may go before it passes the
        // plane at the parent's (margin-shortened) end.
        let along = bw_math::dot(d, pd);
        if along < 0.1 {
            continue; // not running along the parent; leave it
        }
        let room = (pl * (1.0 - margin) - bw_math::dot(bw_math::sub(h, ph), pd)) / along;
        if room > 0.01 && sk.bones[i].length > room {
            sk.bones[i].length = room;
            capped += 1;
        }
    }
    capped
}

/// Clear the rig data that addressed the replaced skeleton's bones. The
/// transplant keeps that skeleton's id, so a `BoneKey` of an old bone now
/// names whichever new bone has the same id: her auto-rig's two-bone IK on
/// `forearm.L` would drive an unrelated muscle bone after FK. Rigid
/// attachments carry no offset and move to the new bone of the same role
/// (`remap`: old bone id -> new bone id); everything else was authored in
/// the old bones' frames or around control bones the new rig lacks, so it
/// is removed: constraints reading or owning an old bone, IK/FK blends,
/// stretch settings, pose drivers, library-pose bones, expression bone
/// offsets (their morphs stay) and selection-set entries. Returns one line
/// per change.
pub fn prune_rig_refs(rig: &mut bw_ir::IrRig, old: SkeletonId, remap: &dyn Fn(u32) -> Option<u32>) -> Vec<String> {
    use bw_ir::Target;
    let mut notes = Vec::new();
    let on_old = |k: &bw_ir::BoneKey| k.skeleton == old;
    let mut kept = Vec::new();
    for mut r in std::mem::take(&mut rig.rigid) {
        if r.skeleton != old {
            kept.push(r);
            continue;
        }
        match remap(r.bone_id) {
            Some(b) => {
                notes.push(format!("rigid attachment of mesh {} moved from bone id {} to bone id {b} (same humanoid role)", r.mesh, r.bone_id));
                r.bone_id = b;
                kept.push(r);
            }
            None => notes.push(format!("rigid attachment of mesh {} on replaced bone id {} removed (no bone of the same role)", r.mesh, r.bone_id)),
        }
    }
    rig.rigid = kept;
    let reads_old = |c: &bw_ir::IrConstraint| on_old(&c.owner) || c.kind.targets().iter().any(|t| matches!(t, Target::Bone { skeleton, .. } if *skeleton == old));
    let gone: Vec<String> = rig.constraints.iter().filter(|c| reads_old(c)).map(|c| format!("'{}'", c.name)).collect();
    if !gone.is_empty() {
        notes.push(format!("{} constraint(s) of the replaced rig removed: {}", gone.len(), gone.join(", ")));
    }
    rig.constraints.retain(|c| !reads_old(c));
    let n = rig.ik_fk.len();
    rig.ik_fk.retain(|x| !on_old(&x.upper) && !on_old(&x.lower));
    if n != rig.ik_fk.len() {
        notes.push(format!("{} IK/FK blend(s) of the replaced rig removed", n - rig.ik_fk.len()));
    }
    let n = rig.stretch.len();
    rig.stretch.retain(|x| !on_old(&x.upper) && !on_old(&x.lower));
    if n != rig.stretch.len() {
        notes.push(format!("{} stretch setting(s) of the replaced rig removed", n - rig.stretch.len()));
    }
    let gone: Vec<String> = rig.pose_drivers.iter().filter(|d| on_old(&d.bone)).map(|d| format!("'{}'", d.name)).collect();
    if !gone.is_empty() {
        notes.push(format!("{} pose driver(s) of the replaced rig removed: {}", gone.len(), gone.join(", ")));
    }
    rig.pose_drivers.retain(|d| !on_old(&d.bone));
    for p in &mut rig.pose_library {
        let n = p.bones.len();
        p.bones.retain(|b| b.skeleton != old);
        if n != p.bones.len() {
            notes.push(format!("pose '{}': {} bone(s) of the replaced rig removed", p.name, n - p.bones.len()));
        }
    }
    let n = rig.pose_library.len();
    rig.pose_library.retain(|p| !p.bones.is_empty());
    if n != rig.pose_library.len() {
        notes.push(format!("{} pose(s) left empty removed", n - rig.pose_library.len()));
    }
    for x in &mut rig.expressions {
        let n = x.bones.len();
        x.bones.retain(|b| b.skeleton != old);
        if n != x.bones.len() {
            notes.push(format!("expression '{}': {} bone offset(s) of the replaced rig removed (morphs kept)", x.name, n - x.bones.len()));
        }
    }
    for s in &mut rig.selection_sets {
        let n = s.bones.len();
        s.bones.retain(|b| !on_old(b));
        if n != s.bones.len() {
            notes.push(format!("selection set '{}': {} bone(s) of the replaced rig removed", s.name, n - s.bones.len()));
        }
    }
    notes
}

/// X-mirror conjugation `Mx R Mx` of a rotation, `Mx = diag(-1,1,1)`.
fn mirror_x_quat(q: [f64; 4]) -> [f64; 4] {
    [q[0], -q[1], -q[2], q[3]]
}

/// One local TRS (or key) re-expressed for [`unmirror_frames`]:
/// `L' = Mp · L · Mi`, with `Mp`/`Mi` the parent's / bone's `Mx` (or I).
fn unmirror_parts(t: Option<&mut [f64; 3]>, r: Option<&mut [f64; 4]>, s: Option<&mut [f64; 3]>, mp: bool, mi: bool) {
    if mp {
        if let Some(t) = t {
            t[0] = -t[0];
        }
        if let Some(r) = r {
            *r = mirror_x_quat(*r);
        }
    }
    if mp != mi
        && let Some(s) = s
    {
        s[0] = -s[0];
    }
}

/// Take the reflection out of the bone frames. The Z-mirror fit leaves every
/// world frame with determinant -1 (the root carries it as Ry180 and a
/// negative X scale); `.vrm` rejects negative node scales (`VRM_NODE_SCALE`)
/// and Blender's importer folds the flip into bone roll. Each mirrored bone's
/// frame becomes `W' = W · Mx` (`Mx = diag(-1,1,1)`): heads, +Y axes and
/// lengths stay where they are, every frame is a proper rotation with a
/// positive scale. Rest and bind change alike. Returns which bones were
/// re-framed (all `false`: nothing to do); carry clips with [`unmirror_clip`].
pub fn unmirror_frames(sk: &mut IrSkeleton) -> Vec<bool> {
    let n = sk.bones.len();
    let det = |m: &Mat4| m[0] * (m[5] * m[10] - m[6] * m[9]) - m[4] * (m[1] * m[10] - m[2] * m[9]) + m[8] * (m[1] * m[6] - m[2] * m[5]);
    let (w, b) = (sk.world_rest_matrices(), sk.world_bind_matrices());
    let mask: Vec<bool> = (0..n).map(|i| det(&w[i]) < 0.0).collect();
    if !mask.iter().any(|&m| m) || (0..n).any(|i| (det(&b[i]) < 0.0) != mask[i]) {
        return vec![false; n];
    }
    for i in 0..n {
        let mp = usize::try_from(sk.bones[i].parent_index).ok().and_then(|p| mask.get(p).copied()).unwrap_or(false);
        let bone = &mut sk.bones[i];
        for trs in [&mut bone.rest_local, &mut bone.bind_local] {
            unmirror_parts(Some(&mut trs.t), Some(&mut trs.r), Some(&mut trs.s), mp, mask[i]);
        }
    }
    mask
}

/// Carry a clip across [`unmirror_frames`]: keys go through the same
/// `L' = Mp · L · Mi` as the rest pose, so the played world poses are the
/// same (each mirrored bone's world frame is turned by `Mx` on its right).
pub fn unmirror_clip(clip: &mut IrAnimationClip, sk: &IrSkeleton, mask: &[bool]) {
    if !mask.iter().any(|&m| m) {
        return;
    }
    for c in &mut clip.channels {
        let AnimTarget::Bone { bone_id, .. } = c.target else { continue };
        let Some(i) = sk.index_of(bone_id) else { continue };
        let mi = mask.get(i).copied().unwrap_or(false);
        let mp = usize::try_from(sk.bones[i].parent_index).ok().and_then(|p| mask.get(p).copied()).unwrap_or(false);
        match c.path {
            AnimPath::Rotation => {
                for q in c.values.as_chunks_mut::<4>().0.iter_mut() {
                    let mut r = [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64];
                    unmirror_parts(None, Some(&mut r), None, mp, mi);
                    for j in 0..4 {
                        q[j] = r[j] as f32;
                    }
                }
            }
            AnimPath::Translation | AnimPath::Scale => {
                let scale = c.path == AnimPath::Scale;
                for v in c.values.as_chunks_mut::<3>().0.iter_mut() {
                    let mut x = [v[0] as f64, v[1] as f64, v[2] as f64];
                    if scale {
                        unmirror_parts(None, None, Some(&mut x), mp, mi);
                    } else {
                        unmirror_parts(Some(&mut x), None, None, mp, mi);
                    }
                    for j in 0..3 {
                        v[j] = x[j] as f32;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Apply [`align_bone_axes`]'s turns to a clip on that skeleton: rotation
/// keys become `X_parent^-1 q X_i`, translation keys `X_parent^-1 t`, so the
/// played world poses are exactly the ones before the turn. Scale keys are
/// kept (a non-uniform scale does not survive a frame turn; the transplant's
/// sources carry none). `sk` gives the hierarchy (bone ids -> parents).
pub fn reframe_clip(clip: &mut IrAnimationClip, sk: &IrSkeleton, fix: &[Quat]) {
    let id = bw_math::QUAT_IDENTITY;
    for c in &mut clip.channels {
        let AnimTarget::Bone { bone_id, .. } = c.target else { continue };
        let Some(i) = sk.index_of(bone_id) else { continue };
        let xi = fix.get(i).copied().unwrap_or(id);
        let xp = usize::try_from(sk.bones[i].parent_index).ok().and_then(|p| fix.get(p).copied()).unwrap_or(id);
        let xpi = bw_math::quat_conj(xp);
        let groups = c.interpolation.groups();
        match c.path {
            bw_ir::AnimPath::Rotation if xi != id || xp != id => {
                for (k, q) in c.values.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let v = [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64];
                    // Cubic-spline tangents transform linearly like the value
                    // (no renormalisation); values are renormalised.
                    let is_value = groups == 1 || k % 3 == 1;
                    let m = bw_math::quat_mul(bw_math::quat_mul(xpi, v), xi);
                    let m = if is_value { bw_math::quat_normalize(m).unwrap_or(m) } else { m };
                    for j in 0..4 {
                        q[j] = m[j] as f32;
                    }
                }
            }
            bw_ir::AnimPath::Translation if xp != id => {
                for t in c.values.as_chunks_mut::<3>().0.iter_mut() {
                    let r = bw_math::quat_rotate(xpi, [t[0] as f64, t[1] as f64, t[2] as f64]);
                    for j in 0..3 {
                        t[j] = r[j] as f32;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Humanoid joints [`conform_to_rig`] pins to the replaced rig, in priority
/// order: the hips and head first (the spine chain between them is filled
/// from those two), then the limbs (their girdles fill from the spine).
/// Feet and toes are left to [`snap_feet_to_mesh`], which reads the mesh
/// itself: an earlier auto-rig's ankles are not trustworthy enough to pin to.
pub const CONFORM_JOINTS: [&str; 12] = [
    "hips",
    "head",
    "leftUpperArm",
    "rightUpperArm",
    "leftLowerArm",
    "rightLowerArm",
    "leftHand",
    "rightHand",
    "leftUpperLeg",
    "rightUpperLeg",
    "leftLowerLeg",
    "rightLowerLeg",
];

/// What [`conform_to_rig`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConformReport {
    /// (humanoid name, source bone, guide bone) of every pinned joint.
    /// `guide bone` is `"(derived)"` for a hips position derived from the
    /// guide's upper legs.
    pub pinned: Vec<(String, String, String)>,
    /// Bones placed between two pinned joints (spine, shoulder girdle, ...).
    pub filled: usize,
    /// Bones turned to point at their next pinned joint.
    pub aimed: usize,
    /// Largest joint move, in skeleton units.
    pub max_move: f64,
    /// [`transplant_scene`] only: guide joints moved into the mesh's limbs
    /// by [`centre_limb_joints`] before pinning, and how far.
    pub centred: Vec<(String, f64)>,
}

/// The humanoid name of a bone: explicit, else the naming-convention alias,
/// else the alias of the name without trailing numbering (`head_01` ->
/// `head`, `neck_01` -> `neck`).
pub fn humanoid_of(b: &IrBone) -> Option<String> {
    if let Some(h) = crate::retarget::humanoid_explicit(b).map(str::to_string).or_else(|| crate::retarget::humanoid_alias(b)) {
        return Some(h);
    }
    let trimmed = b.name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches(['_', '.', '-', ' ']);
    if trimmed.is_empty() || trimmed.len() == b.name.len() {
        return None;
    }
    let mut t = b.clone();
    t.name = trimmed.to_string();
    crate::retarget::humanoid_alias(&t)
}

/// Humanoid name -> bone index, only for names exactly one bone claims
/// (`spine_01..05` all alias to `spine`, so none of them is used).
fn unique_humanoids(sk: &IrSkeleton) -> std::collections::BTreeMap<String, usize> {
    let mut all: std::collections::BTreeMap<String, Vec<usize>> = std::collections::BTreeMap::new();
    for (i, b) in sk.bones.iter().enumerate() {
        if let Some(h) = humanoid_of(b) {
            all.entry(h).or_default().push(i);
        }
    }
    all.into_iter().filter(|(_, v)| v.len() == 1).map(|(k, v)| (k, v[0])).collect()
}

fn head_of(m: &Mat4) -> Vec3 {
    [m[12], m[13], m[14]]
}

fn translation(t: Vec3) -> Mat4 {
    Trs { t, r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }.to_mat4()
}

/// Bone indices ordered parents first (by depth); within one depth the bones
/// in `first` come before the rest, so a twin's main bone precedes it.
fn depth_order(sk: &IrSkeleton, first: &[bool]) -> Vec<usize> {
    let n = sk.bones.len();
    let mut depth = vec![usize::MAX; n];
    fn depth_of(sk: &IrSkeleton, i: usize, depth: &mut [usize], guard: usize) -> usize {
        if depth[i] != usize::MAX {
            return depth[i];
        }
        let p = sk.bones[i].parent_index;
        let d = if p < 0 || p as usize >= sk.bones.len() || guard > sk.bones.len() { 0 } else { depth_of(sk, p as usize, depth, guard + 1) + 1 };
        depth[i] = d;
        d
    }
    for i in 0..n {
        depth_of(sk, i, &mut depth, 0);
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (depth[i], !first[i], i));
    order
}

/// Conform a fitted skeleton to the rig it replaces: the body's real joint
/// centres (shoulders, elbows, wrists, hips, knees, head) come from the
/// guide, so a source authored in another pose (the muscle rigs hang their
/// arms down) is re-posed into the guide's (a T-pose character keeps its
/// T-pose) before the mesh is weighted. Without this the transplanted arm
/// bones sit beside the hips while the mesh's arms stretch out, the auto
/// weights tie the arms to the wrong bones, and any motion tears the mesh
/// (run-17 Studio playback).
///
/// Every pinned bone gets one rigid world correction `C = T(g) · R · T(-h)
/// · C_parent`: its head moves to the guide joint `g` and it turns (shortest
/// arc `R`) so its next pinned joint lies in the guide's direction. Bones
/// between two pinned joints (the spine between hips and head, the shoulder
/// girdle between the spine and the upper arm, the radius between forearm
/// and hand) are placed by the similarity map of their chain; ease bones
/// sharing a pinned bone's head (`upper_arm_ease1_l`) take that bone's
/// correction; everything else (muscles, fingers) rides with its parent.
/// The correction is applied to rest and bind alike.
///
/// Clips stay valid verbatim: every source bone is keyed (local rotations
/// replace the rest rotation), so the played world rotations equal the
/// source's and only the joint offsets change — the authored motion plays
/// on the guide's proportions, starting from the guide's rest pose.
///
/// Both skeletons are compared in skeleton space. Returns an empty report
/// (skeleton untouched) when no joint can be pinned.
pub fn conform_to_rig(sk: &mut IrSkeleton, guide: &IrSkeleton) -> ConformReport {
    conform_to_points(sk, &guide_joints(guide))
}

/// Humanoid joint name -> (world head, bone name) of a guide rig, for the
/// [`CONFORM_JOINTS`] it has (each claimed by exactly one bone).
pub fn guide_joints(guide: &IrSkeleton) -> std::collections::BTreeMap<String, (Vec3, String)> {
    let gw = guide.world_rest_matrices();
    unique_humanoids(guide)
        .into_iter()
        .filter(|(h, _)| CONFORM_JOINTS.contains(&h.as_str()))
        .map(|(h, i)| (h, (head_of(&gw[i]), guide.bones[i].name.clone())))
        .collect()
}

/// Move the limb joints of `joints` (shoulders, elbows, wrists, hips, knees)
/// into the middle of the mesh's limbs. An auto-rig's joints can sit outside
/// the body (run 14: her elbows 13 cm behind and 5 cm above the arm, knees
/// 6 cm medial); pinning a transplant to them puts the bones outside the
/// skin and the auto weights cannot recover.
///
/// Each joint moves perpendicular to its limb to the centroid of the mesh's
/// cross-section there: the vertices in a thin slab across the limb, on the
/// joint's side of the body, near the joint, trimmed twice to the tube. The
/// shoulder and hip slabs would cut the torso, so those take the tube's
/// offset measured 30% down the upper limb instead. Two passes (the limb
/// directions change as the joints move). Returns (joint, distance moved).
pub fn centre_limb_joints(joints: &mut std::collections::BTreeMap<String, (Vec3, String)>, positions: &[[f32; 3]]) -> Vec<(String, f64)> {
    let before: std::collections::BTreeMap<String, Vec3> = joints.iter().map(|(k, v)| (k.clone(), v.0)).collect();
    let mid_x = {
        let (l, r) = (joints.get("leftUpperLeg").map(|j| j.0[0]), joints.get("rightUpperLeg").map(|j| j.0[0]));
        match (l, r) {
            (Some(l), Some(r)) => (l + r) * 0.5,
            _ => 0.0,
        }
    };
    // Perpendicular centroid of the limb cross-section through `p` across `dir`.
    let section = |p: Vec3, dir: Vec3, side: f64, r0: f64| -> Option<Vec3> {
        for half in [0.004, 0.008, 0.016] {
            let mut pts: Vec<Vec3> = Vec::new();
            for q in positions {
                let q = [q[0] as f64, q[1] as f64, q[2] as f64];
                if (q[0] - mid_x) * side < 0.01 {
                    continue;
                }
                let v = bw_math::sub(q, p);
                let along = bw_math::dot(v, dir);
                if along.abs() > half {
                    continue;
                }
                let perp = bw_math::sub(v, bw_math::scale(dir, along));
                if bw_math::length(perp) < r0 {
                    pts.push(bw_math::add(p, perp));
                }
            }
            if pts.len() < 12 {
                continue;
            }
            let mut c = p;
            let mut keep: Vec<Vec3> = pts;
            for _ in 0..3 {
                let n = keep.len() as f64;
                c = keep.iter().fold([0.0; 3], |a, q| bw_math::add(a, *q));
                c = bw_math::scale(c, 1.0 / n);
                let rms = (keep.iter().map(|q| bw_math::dot(bw_math::sub(*q, c), bw_math::sub(*q, c))).sum::<f64>() / n).sqrt();
                let next: Vec<Vec3> = keep.iter().copied().filter(|q| bw_math::length(bw_math::sub(*q, c)) < 2.0 * rms).collect();
                if next.len() < 8 {
                    break;
                }
                keep = next;
            }
            return Some(c);
        }
        None
    };
    let chains: [(&str, [&str; 3], f64); 4] = [
        ("l", ["leftUpperArm", "leftLowerArm", "leftHand"], 1.0),
        ("r", ["rightUpperArm", "rightLowerArm", "rightHand"], -1.0),
        ("l", ["leftUpperLeg", "leftLowerLeg", ""], 1.0),
        ("r", ["rightUpperLeg", "rightLowerLeg", ""], -1.0),
    ];
    for _pass in 0..3 {
        for (_, [a, b, c], side) in chains {
            let (Some(pa), Some(pb)) = (joints.get(a).map(|j| j.0), joints.get(b).map(|j| j.0)) else { continue };
            let pc = joints.get(c).map(|j| j.0);
            let Some(d_ab) = bw_math::normalize(bw_math::sub(pb, pa)) else { continue };
            let len_ab = bw_math::length(bw_math::sub(pb, pa));
            // Radius: the limb's own girth, bounded by its length.
            let r0 = (len_ab * 0.45).clamp(0.06, 0.16);
            // Root joint (shoulder / hip): its own slab would cut the torso.
            // With the middle joint centred by its own section, moving the
            // root by twice the bone's mid-length offset puts the bone's
            // middle on the tube's centre (move capped per pass).
            let mid = bw_math::scale(bw_math::add(pa, pb), 0.5);
            let new_a = section(mid, d_ab, side, r0).map(|cen| {
                let off = bw_math::scale(bw_math::sub(cen, mid), 2.0);
                let l = bw_math::length(off);
                bw_math::add(pa, if l > 0.1 { bw_math::scale(off, 0.1 / l) } else { off })
            });
            // Middle joint (elbow / knee): across the bisector of both limbs.
            let d_mid = match pc.and_then(|pc| bw_math::normalize(bw_math::sub(pc, pb))) {
                Some(d_bc) => bw_math::normalize(bw_math::add(d_ab, d_bc)).unwrap_or(d_ab),
                None => d_ab,
            };
            let new_b = section(pb, d_mid, side, r0);
            // End joint (wrist): across the lower limb.
            let new_c = pc.and_then(|pc| bw_math::normalize(bw_math::sub(pc, pb)).and_then(|d| section(pc, d, side, r0 * 0.8)));
            for (name, p) in [(a, new_a), (b, new_b), (c, new_c)] {
                if let (Some(p), Some(j)) = (p, joints.get_mut(name)) {
                    j.0 = p;
                }
            }
        }
    }
    mirror_limb_roots(joints);
    joints
        .iter()
        .filter_map(|(k, v)| before.get(k).map(|b| (k.clone(), bw_math::length(bw_math::sub(v.0, *b)))))
        .filter(|(_, d)| *d > 0.0)
        .collect()
}

/// Largest difference (fraction of the upper limb's length) between the
/// mirrored middle joints (knees, elbows) for [`mirror_limb_roots`] to treat
/// a pair of limbs as resting in a mirrored pose.
pub const MIRROR_POSE_TOLERANCE: f64 = 0.15;

/// Make the limb roots (hips, shoulders) mirror images across the pair's
/// midline when the limbs rest in a mirrored pose (their middle joints
/// mirror within [`MIRROR_POSE_TOLERANCE`] of the limb length): same height,
/// same depth, same distance out. The root is the one joint
/// [`centre_limb_joints`] places indirectly (from the tube's offset down the
/// limb), and that offset is noisy where the thighs touch: run 18 moved her
/// left hip 4.7 cm and her right 1.0 cm, her left hip joint ended up 3.8 cm
/// forward of her right, and the left thigh took her lower belly. Returns
/// the pairs mirrored.
pub fn mirror_limb_roots(joints: &mut std::collections::BTreeMap<String, (Vec3, String)>) -> usize {
    let mut done = 0;
    for (root, mid) in [("UpperLeg", "LowerLeg"), ("UpperArm", "LowerArm")] {
        let get = |j: &std::collections::BTreeMap<String, (Vec3, String)>, n: String| j.get(&n).map(|x| x.0);
        let (Some(rl), Some(rr), Some(ml), Some(mr)) = (
            get(joints, format!("left{root}")),
            get(joints, format!("right{root}")),
            get(joints, format!("left{mid}")),
            get(joints, format!("right{mid}")),
        ) else {
            continue;
        };
        let cx = (rl[0] + rr[0]) * 0.5;
        let len = (bw_math::length(bw_math::sub(ml, rl)) + bw_math::length(bw_math::sub(mr, rr))) * 0.5;
        // The middle joints, the right one mirrored across x = cx.
        let mr_m = [2.0 * cx - mr[0], mr[1], mr[2]];
        if !(len > 1e-9) || bw_math::length(bw_math::sub(ml, mr_m)) > MIRROR_POSE_TOLERANCE * len {
            continue;
        }
        let out = ((rl[0] - cx).abs() + (rr[0] - cx).abs()) * 0.5;
        let sl = if rl[0] >= cx { 1.0 } else { -1.0 };
        let (y, z) = ((rl[1] + rr[1]) * 0.5, (rl[2] + rr[2]) * 0.5);
        joints.get_mut(&format!("left{root}")).unwrap().0 = [cx + sl * out, y, z];
        joints.get_mut(&format!("right{root}")).unwrap().0 = [cx - sl * out, y, z];
        done += 1;
    }
    done
}

/// [`conform_to_rig`] onto explicit joint targets (humanoid name -> world
/// head, guide bone name), e.g. [`guide_joints`] refined by
/// [`centre_limb_joints`].
pub fn conform_to_points(sk: &mut IrSkeleton, joints: &std::collections::BTreeMap<String, (Vec3, String)>) -> ConformReport {
    let mut report = ConformReport::default();
    let n = sk.bones.len();
    if n == 0 || joints.is_empty() {
        return report;
    }
    let w0 = sk.world_rest_matrices();
    let b0 = sk.world_bind_matrices();
    let src_h = unique_humanoids(sk);
    let mut target: Vec<Option<Vec3>> = vec![None; n];
    let mut pinned_order: Vec<usize> = Vec::new();
    for name in CONFORM_JOINTS {
        let Some(&si) = src_h.get(name) else { continue };
        let g = if let Some((p, gname)) = joints.get(name) {
            report.pinned.push((name.to_string(), sk.bones[si].name.clone(), gname.clone()));
            *p
        } else if name == "hips" {
            // No hips bone in the guide (an anatomical spine joins the legs at
            // L5): keep the source's hips-above-hip-joints offset.
            let (Some(&sl), Some(&sr), Some(gl), Some(gr)) =
                (src_h.get("leftUpperLeg"), src_h.get("rightUpperLeg"), joints.get("leftUpperLeg"), joints.get("rightUpperLeg"))
            else {
                continue;
            };
            let mid = |a: Vec3, b: Vec3| [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5];
            let sm = mid(head_of(&w0[sl]), head_of(&w0[sr]));
            let gm = mid(gl.0, gr.0);
            let off = bw_math::sub(head_of(&w0[si]), sm);
            report.pinned.push((name.to_string(), sk.bones[si].name.clone(), "(derived)".into()));
            bw_math::add(gm, off)
        } else {
            continue;
        };
        target[si] = Some(g);
        pinned_order.push(si);
    }
    if pinned_order.is_empty() {
        return report;
    }
    let parents: Vec<Option<usize>> = sk.bones.iter().map(|b| usize::try_from(b.parent_index).ok().filter(|&p| p < n)).collect();
    let parent = |i: usize| -> Option<usize> { parents[i] };

    // A bone both arms (or both legs) hang from, with no centre joint below
    // it (a sternum carrying the collarbones), is not on either limb's line:
    // filling it from one side would swing it, and the other side with it,
    // toward that side. It rides its parent rigidly instead.
    let mut below = vec![(false, false, false); n]; // (left, right, centre) pinned below
    for &b in &pinned_order {
        let name = CONFORM_JOINTS.iter().find(|&&j| src_h.get(j) == Some(&b)).copied().unwrap_or("");
        let mut up = parent(b);
        while let Some(p) = up {
            let e = &mut below[p];
            if name.starts_with("left") {
                e.0 = true;
            } else if name.starts_with("right") {
                e.1 = true;
            } else {
                e.2 = true;
            }
            up = parent(p);
        }
    }
    let fork = |p: usize| below[p].0 && below[p].1 && !below[p].2;

    // Fill the chains between pinned joints, in priority order, so the spine
    // (hips -> head) is placed before the girdles hang off it. `fill_map[p]`:
    // the similarity map (source anchor, guide anchor, turn, scale) that
    // placed a filled bone.
    let mut fill_map: Vec<Option<(Vec3, Vec3, bw_math::Quat, f64)>> = vec![None; n];
    // Bones placed without a turn (a limb root's chain): they keep the source's frame.
    let mut keep_turn = vec![false; n];
    for &b in &pinned_order {
        let mut path = Vec::new();
        let mut up = parent(b);
        let mut anchor = None;
        while let Some(p) = up {
            if target[p].is_some() {
                anchor = Some(p);
                break;
            }
            if fork(p) {
                // The limb chain hangs from the fork (the collarbones from the
                // sternum): the fork is placed where its parent's map carries
                // it and anchors the chain. Anchored further up the spine,
                // the chain's map swung and stretched the collarbones' inner
                // end 9 cm off her sternum (run 18): the girdle came out 20 %
                // long, and a clip straightening it pushed her shoulders out
                // and up (shoulders wider with the arms down).
                let hp = head_of(&w0[p]);
                let at = parent(p).and_then(|pp| match (fill_map[pp], target[pp]) {
                    (Some((sa, ga, q, k)), _) => Some(bw_math::add(ga, bw_math::scale(bw_math::quat_rotate(q, bw_math::sub(hp, sa)), k))),
                    (None, Some(g)) => Some(bw_math::add(g, bw_math::sub(hp, head_of(&w0[pp])))),
                    _ => None,
                });
                if let Some(g) = at {
                    target[p] = Some(g);
                    anchor = Some(p);
                    break;
                }
            } else {
                path.push(p);
            }
            up = parent(p);
        }
        let Some(a) = anchor else { continue };
        if path.is_empty() {
            continue;
        }
        let (sa, sb) = (head_of(&w0[a]), head_of(&w0[b]));
        let (ga, gb) = (target[a].unwrap(), target[b].unwrap());
        let vs = bw_math::sub(sb, sa);
        let vg = bw_math::sub(gb, ga);
        let ls = bw_math::length(vs);
        if ls < 1e-9 {
            continue;
        }
        let k = bw_math::length(vg) / ls;
        // A limb root's chain (the shoulder girdle above the upper arm) is
        // moved, not turned: clips key its rotations absolutely, so a turned
        // girdle was turned back by every frame in the source's rest pose,
        // and with her longer girdle that swung her shoulder joints out and
        // up whenever the arms came down (run 18: 3-7 cm, "the shoulders get
        // wider when the arms are at her sides"). Unturned, such a frame
        // leaves the joint where her rest put it; the limb root's offset
        // takes up the difference.
        let limb_root = CONFORM_JOINTS.iter().any(|&j| src_h.get(j) == Some(&b) && (j.ends_with("UpperArm") || j.ends_with("UpperLeg")));
        let q = if limb_root { bw_math::QUAT_IDENTITY } else { bw_math::quat_from_to(vs, vg) };
        for &p in &path {
            keep_turn[p] |= limb_root;
            let d = bw_math::quat_rotate(q, bw_math::sub(head_of(&w0[p]), sa));
            target[p] = Some(bw_math::add(ga, bw_math::scale(d, k)));
            fill_map[p] = Some((sa, ga, q, k));
            report.filled += 1;
        }
    }

    // Ease twins: an unplaced bone sharing a placed sibling's head.
    let placed: Vec<bool> = target.iter().map(Option::is_some).collect();
    let mut twin_of: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        if placed[i] {
            continue;
        }
        let hi = head_of(&w0[i]);
        twin_of[i] = (0..n).find(|&j| placed[j] && parent(j) == parent(i) && bw_math::length(bw_math::sub(head_of(&w0[j]), hi)) < 1e-4);
    }

    let order = depth_order(sk, &placed);
    let mut corr: Vec<Mat4> = vec![bw_math::IDENTITY; n];
    let mut stretch = vec![1.0f64; n];
    for &i in &order {
        let cp = parent(i).map_or(bw_math::IDENTITY, |p| corr[p]);
        if let Some(j) = twin_of[i] {
            corr[i] = corr[j];
            stretch[i] = stretch[j];
            continue;
        }
        let Some(g) = target[i] else {
            corr[i] = cp;
            continue;
        };
        let si = head_of(&w0[i]);
        let h1 = mat4_transform_point(&cp, si);
        // Aim at the next placed joint: the only placed child, else the one
        // closest to the bone's own +Y axis.
        let y = bw_math::normalize(bw_math::sub(mat4_transform_point(&w0[i], [0.0, 1.0, 0.0]), si)).unwrap_or([0.0, 1.0, 0.0]);
        let child = (0..n)
            .filter(|&c| parent(c) == Some(i) && placed[c])
            .filter_map(|c| bw_math::normalize(bw_math::sub(head_of(&w0[c]), si)).map(|d| (c, bw_math::dot(d, y))))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c);
        let mut r = bw_math::QUAT_IDENTITY;
        // A fork keeps its parent's turn: aimed at one limb's chain it would
        // swing the other with it.
        if let Some(c) = child.filter(|_| !fork(i) && !keep_turn[i]) {
            let d1 = bw_math::sub(mat4_transform_point(&cp, head_of(&w0[c])), h1);
            let d2 = bw_math::sub(target[c].unwrap(), g);
            let (l1, l2) = (bw_math::length(d1), bw_math::length(d2));
            if l1 > 1e-9 && l2 > 1e-9 {
                r = bw_math::quat_from_to(d1, d2);
                stretch[i] = l2 / l1;
                report.aimed += 1;
            }
        }
        let rm = Trs { t: [0.0; 3], r, s: [1.0; 3] }.to_mat4();
        corr[i] = mat4_mul(&translation(g), &mat4_mul(&rm, &mat4_mul(&translation(bw_math::scale(h1, -1.0)), &cp)));
    }

    let new_rest: Vec<Mat4> = (0..n).map(|i| mat4_mul(&corr[i], &w0[i])).collect();
    let new_bind: Vec<Mat4> = (0..n).map(|i| mat4_mul(&corr[i], &b0[i])).collect();
    for i in 0..n {
        let local = |w: &[Mat4]| {
            let pw = parent(i).map_or(bw_math::IDENTITY, |p| w[p]);
            Trs::from_mat4(&mat4_mul(&mat4_inverse(&pw).unwrap_or(bw_math::IDENTITY), &w[i])).0
        };
        // The root keeps its exact TRS (it carries the facing mirror).
        if parent(i).is_some() || corr[i] != bw_math::IDENTITY {
            sk.bones[i].rest_local = local(&new_rest);
            sk.bones[i].bind_local = local(&new_bind);
        }
        sk.bones[i].length *= stretch[i];
        report.max_move = report.max_move.max(bw_math::length(bw_math::sub(head_of(&new_rest[i]), head_of(&w0[i]))));
    }
    report
}

/// What [`orient_hands_to_mesh`] did to one hand.
#[derive(Debug, Clone, PartialEq)]
pub struct HandTwist {
    /// The rolled bone (the hand's parent, e.g. `radius_l`).
    pub bone: String,
    /// Roll about that bone's axis, degrees (0 when not applied).
    pub degrees: f64,
    /// Mean distance of the finger joints to the mesh before / after, in
    /// mesh units.
    pub before: f64,
    pub after: f64,
    /// Finger bones (not the thumb) laid into the mesh's palm plane after
    /// the roll: the muscle rigs' relaxed curl would hang outside a flat
    /// T-pose hand.
    pub fingers_flattened: usize,
}

/// Roll each forearm about its own axis so the fitted fingers lie in the
/// mesh's fingers. The conform aims the arm bones by the shortest arc, which
/// leaves the roll about the arm as it was in the source: the muscle rigs
/// are authored in the anatomical pose (arms hanging, palms forward, thumbs
/// out), so a T-pose body (palms down, thumbs forward) got hands a quarter
/// turn off: thumbs up and outside the skin, the skin bound to the wrong
/// side of every finger, and every pose then showed the palms out and the
/// thumbs down (owner report: push-ups on the backs of her hands).
///
/// The rolled bone is the hand's parent (the radius in the muscle rigs, the
/// forearm elsewhere): forearm pronation, so the elbow hinge keeps its axis.
/// The hand and fingers ride along; the hand's head is on the roll axis and
/// stays put. The angle minimises the mean distance of the finger joint
/// heads to the mesh vertices near the hand (5° sweep, 0.5° refine); it is
/// applied only if it clearly helps (< 0.8 of the unrolled distance). All
/// distances come from the hand's own finger span, so any model size works.
pub fn orient_hands_to_mesh(sk: &mut IrSkeleton, positions: &[[f32; 3]]) -> Vec<HandTwist> {
    let mut out = Vec::new();
    let n = sk.bones.len();
    let parent = |sk: &IrSkeleton, i: usize| usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < n);
    let hums = unique_humanoids(sk);
    for name in ["leftHand", "rightHand"] {
        let Some(&h) = hums.get(name) else { continue };
        let Some(c) = parent(sk, h) else { continue };
        let w = sk.world_rest_matrices();
        let (pivot, hand) = (head_of(&w[c]), head_of(&w[h]));
        let Some(axis) = bw_math::normalize(bw_math::sub(hand, pivot)) else { continue };
        // The hand's descendants (fingers), by walking parents.
        let under = |sk: &IrSkeleton, mut i: usize, top: usize| loop {
            match parent(sk, i) {
                Some(p) if p == top => return true,
                Some(p) => i = p,
                None => return false,
            }
        };
        let fingers: Vec<Vec3> = (0..n).filter(|&i| under(sk, i, h)).map(|i| head_of(&w[i])).collect();
        if fingers.len() < 3 {
            continue;
        }
        let span = fingers.iter().map(|p| bw_math::length(bw_math::sub(*p, hand))).fold(0.0f64, f64::max);
        let near: Vec<Vec3> = positions
            .iter()
            .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            .filter(|p| bw_math::length(bw_math::sub(*p, hand)) < 1.5 * span)
            .collect();
        if near.len() < 50 {
            continue;
        }
        let rot = |deg: f64| bw_math::quat_from_axis_angle(axis, deg.to_radians());
        let about = |q: Quat, p: Vec3| bw_math::add(pivot, bw_math::quat_rotate(q, bw_math::sub(p, pivot)));
        let score = |deg: f64| {
            let q = rot(deg);
            fingers
                .iter()
                .map(|p| {
                    let p = about(q, *p);
                    near.iter().map(|m| bw_math::length(bw_math::sub(*m, p))).fold(f64::MAX, f64::min)
                })
                .sum::<f64>()
                / fingers.len() as f64
        };
        // The palm is flat: in the cross-section about the arm axis its
        // width is the major direction of the mesh hand's vertices, and the
        // rig's is across the knuckles (index to little). Rolling the rig's
        // width onto the mesh's fixes the angle up to a half turn; the finger
        // distance picks the half (the wrong one puts the thumb outside).
        let (u, v) = perp_basis(axis);
        let to2 = |d: Vec3| (bw_math::dot(d, u), bw_math::dot(d, v));
        let (mut sxx, mut sxy, mut syy, mut cnt) = (0.0, 0.0, 0.0, 0.0);
        for m in &near {
            let d = bw_math::sub(*m, hand);
            let along = bw_math::dot(d, axis);
            // The finger part only: the thumb hangs off the palm's front and
            // would tilt the width.
            if along < 0.6 * span || along > span {
                continue;
            }
            let (x, y) = to2(d);
            if x.hypot(y) > 0.6 * span {
                continue;
            }
            sxx += x * x;
            sxy += x * y;
            syy += y * y;
            cnt += 1.0;
        }
        let knuckles = |a: &str, b: &str| {
            let find = |stem: &str| (0..n).filter(|&i| under(sk, i, h)).find(|&i| sk.bones[i].name.starts_with(stem)).map(|i| head_of(&w[i]));
            Some(bw_math::sub(find(a)?, find(b)?))
        };
        let width = knuckles("index_01", "little_01").or_else(|| knuckles("index", "pinky")).or_else(|| knuckles("index", "little"));
        let (Some(width), true) = (width, cnt >= 20.0) else { continue };
        let (wx, wy) = to2(width);
        let rig_angle = wy.atan2(wx);
        // Major axis of the 2x2 covariance.
        let mesh_angle = 0.5 * (2.0 * sxy).atan2(sxx - syy);
        let mut d = (mesh_angle - rig_angle).to_degrees();
        d = (d + 90.0).rem_euclid(180.0) - 90.0; // to (-90, 90]
        let before = score(0.0);
        let other = d + if d > 0.0 { -180.0 } else { 180.0 };
        // The half: in the slab of the hand the thumb spans, the mesh sticks
        // out further on the thumb's side of the palm (the finger distance
        // cannot tell: a flipped hand puts the fingers in the fingers too).
        let thumb: Vec<Vec3> = (0..n).filter(|&i| under(sk, i, h) && sk.bones[i].name.to_ascii_lowercase().contains("thumb")).map(|i| head_of(&w[i])).collect();
        let half = (|| {
            let along = |p: Vec3| bw_math::dot(bw_math::sub(p, hand), axis);
            let tip = *thumb.iter().max_by(|a, b| bw_math::length(bw_math::sub(**a, hand)).total_cmp(&bw_math::length(bw_math::sub(**b, hand))))?;
            let (a0, a1) = thumb.iter().map(|p| along(*p)).fold((f64::MAX, f64::MIN), |(lo, hi), a| (lo.min(a), hi.max(a)));
            let wdir = (mesh_angle.cos(), mesh_angle.sin());
            let mut side: Vec<f64> = near
                .iter()
                .map(|m| bw_math::sub(*m, hand))
                .filter(|q| (a0..=a1).contains(&bw_math::dot(*q, axis)))
                .map(|q| {
                    let (x, y) = to2(q);
                    x * wdir.0 + y * wdir.1
                })
                .filter(|s| s.abs() < span)
                .collect();
            if side.len() < 20 {
                return None;
            }
            side.sort_by(f64::total_cmp);
            let (lo, hi) = (side[side.len() / 50], side[side.len() * 49 / 50]);
            let mesh_side = hi + lo; // > 0: the + width side reaches further
            if mesh_side.abs() < 0.05 * (hi - lo) {
                return None;
            }
            let rig_side = |deg: f64| {
                let (x, y) = to2(bw_math::quat_rotate(rot(deg), bw_math::sub(tip, pivot)));
                x * wdir.0 + y * wdir.1
            };
            Some(if (rig_side(d) > 0.0) == (mesh_side > 0.0) { d } else { other })
        })();
        let pick = half.unwrap_or(if score(d) <= score(other) { d } else { other });
        let mut best = (pick, score(pick));
        // Fine trim around it (the knuckle line is not exactly the palm's).
        let mid = best.0;
        for k in -10..=10 {
            let dd = mid + k as f64 * 1.0;
            let s = score(dd);
            if s < best.1 {
                best = (dd, s);
            }
        }
        // Shape-decided (palm width + thumb side); without a thumb-side
        // reading only a clearly better finger fit may roll the hand.
        // Whether to roll is the shape's call (the trim only refines it: a
        // curled finger pulls the distance score off a hand already right).
        let apply = pick.abs() > 5.0 && (half.is_some() || best.1 < 0.8 * before);
        // The palm plane of the mesh hand: through the hand slab's centroid,
        // spanned by the arm axis and the palm width.
        let wdir3 = bw_math::add(bw_math::scale(u, mesh_angle.cos()), bw_math::scale(v, mesh_angle.sin()));
        let palm_normal = bw_math::normalize(bw_math::cross(axis, wdir3));
        let slab: Vec<Vec3> = near
            .iter()
            .copied()
            .filter(|m| {
                let d = bw_math::sub(*m, hand);
                let a = bw_math::dot(d, axis);
                let (x, y) = to2(d);
                (0.6 * span..=span).contains(&a) && x.hypot(y) <= 0.6 * span
            })
            .collect();
        let centroid = bw_math::scale(slab.iter().fold([0.0; 3], |s, p| bw_math::add(s, *p)), 1.0 / slab.len().max(1) as f64);
        // Finger chains (not the thumb), parents first.
        let is_finger = |s: &IrSkeleton, i: usize| {
            let l = s.bones[i].name.to_ascii_lowercase();
            ["index", "middle", "ring", "little", "pinky"].iter().any(|f| l.starts_with(f))
        };
        let mut chain: Vec<usize> = (0..n).filter(|&i| under(sk, i, h) && is_finger(sk, i)).collect();
        let depth = |mut i: usize| {
            let mut d = 0;
            while let Some(p) = parent(sk, i) {
                d += 1;
                i = p;
            }
            d
        };
        chain.sort_by_key(|&i| depth(i));
        let mut tw = HandTwist { bone: sk.bones[c].name.clone(), degrees: if apply { best.0 } else { 0.0 }, before, after: if apply { best.1 } else { before }, fingers_flattened: 0 };
        if apply {
            let r = rot(best.0);
            turn_bone(sk, c, pivot, r);
        }
        if let (true, Some(nrm)) = (apply, palm_normal) {
            for &i in &chain {
                let w = sk.world_rest_matrices();
                let hd = head_of(&w[i]);
                let base = parent(sk, i).is_some_and(|p| !is_finger(sk, p));
                if base {
                    // Knuckle onto the palm plane.
                    let off = bw_math::dot(bw_math::sub(hd, centroid), nrm);
                    move_bone(sk, i, bw_math::scale(nrm, -off));
                }
                let w = sk.world_rest_matrices();
                let hd = head_of(&w[i]);
                // Aim: the finger child's head, else the bone's own tail.
                let tip = (0..n)
                    .find(|&k| parent(sk, k) == Some(i) && is_finger(sk, k))
                    .map_or_else(|| mat4_transform_point(&w[i], [0.0, sk.bones[i].length.max(1e-6), 0.0]), |k| head_of(&w[k]));
                let d = bw_math::sub(tip, hd);
                let flat = bw_math::sub(d, bw_math::scale(nrm, bw_math::dot(d, nrm)));
                if bw_math::length(flat) < 1e-9 {
                    continue;
                }
                turn_bone(sk, i, hd, bw_math::quat_from_to(d, flat));
                tw.fingers_flattened += 1;
            }
            let w = sk.world_rest_matrices();
            let heads: Vec<Vec3> = (0..n).filter(|&i| under(sk, i, h)).map(|i| head_of(&w[i])).collect();
            tw.after = heads.iter().map(|p| near.iter().map(|m| bw_math::length(bw_math::sub(*m, *p))).fold(f64::MAX, f64::min)).sum::<f64>() / heads.len() as f64;
        }
        out.push(tw);
    }
    out
}

/// Turn bone `i` (and so its subtree) by `q` about the world point `pivot`,
/// in both the rest and the bind pose.
fn turn_bone(sk: &mut IrSkeleton, i: usize, pivot: Vec3, q: Quat) {
    let r = Trs { t: [0.0; 3], r: q, s: [1.0; 3] }.to_mat4();
    let m = mat4_mul(&translation(pivot), &mat4_mul(&r, &translation(bw_math::scale(pivot, -1.0))));
    reparent_world(sk, i, &m);
}

/// Move bone `i` (and so its subtree) by the world offset `d`.
fn move_bone(sk: &mut IrSkeleton, i: usize, d: Vec3) {
    reparent_world(sk, i, &translation(d));
}

/// Left-apply the world transform `m` to bone `i`'s rest and bind frames,
/// rewriting only its own locals (children ride along).
fn reparent_world(sk: &mut IrSkeleton, i: usize, m: &Mat4) {
    let (w, b) = (sk.world_rest_matrices(), sk.world_bind_matrices());
    let p = usize::try_from(sk.bones[i].parent_index).ok().filter(|&p| p < sk.bones.len());
    let inv = |x: &Mat4| mat4_inverse(x).unwrap_or(bw_math::IDENTITY);
    let (pw, pb) = (p.map_or(bw_math::IDENTITY, |p| w[p]), p.map_or(bw_math::IDENTITY, |p| b[p]));
    sk.bones[i].rest_local = Trs::from_mat4(&mat4_mul(&inv(&pw), &mat4_mul(m, &w[i]))).0;
    sk.bones[i].bind_local = Trs::from_mat4(&mat4_mul(&inv(&pb), &mat4_mul(m, &b[i]))).0;
}

/// Two unit vectors with `u x v = axis` (right-handed), so a roll of +θ
/// about `axis` turns `u` toward `v`.
fn perp_basis(axis: Vec3) -> (Vec3, Vec3) {
    let pick = if axis[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let u = bw_math::normalize(bw_math::sub(pick, bw_math::scale(axis, bw_math::dot(pick, axis)))).unwrap_or([0.0, 0.0, 1.0]);
    let v = bw_math::cross(axis, u);
    (u, v)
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
    snap_feet_facing(sk, positions, bounds, None)
}

/// [snap_feet_to_mesh] with the body's facing (`Some(sign)`, toes at
/// sign·Z) deciding where the toe tips are; `None` takes the skeleton's own
/// toe direction.
pub fn snap_feet_facing(sk: &mut IrSkeleton, positions: &[[f32; 3]], bounds: Aabb, body_facing: Option<f64>) -> usize {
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
        let facing = body_facing.unwrap_or(if fs == 0.0 { -1.0 } else { fs });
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

/// What happened to one clip the scene already had when its skeleton was
/// replaced.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneClipFate {
    pub name: String,
    /// Bone channels retargeted onto the new skeleton.
    pub retargeted_channels: usize,
    /// Non-bone channels (morph weights, nodes) kept verbatim.
    pub kept_channels: usize,
    /// Why the bone channels could not be retargeted, if they could not.
    pub error: Option<String>,
    /// The clip had nothing left and was removed.
    pub dropped: bool,
}

/// Inverse bind matrices for rebinding a mesh to skeleton `sk_id` after
/// [`transplant_scene`]: the inverse of each joint's world in the exported
/// node graph (skeleton node world · rest chain), so at rest the palette is
/// the identity. Used by the CLI and the harness alike.
pub fn rebind_ibms(scene: &IrScene, sk_id: u32) -> Vec<Mat4> {
    let Some(sk) = scene.skeleton(sk_id) else { return Vec::new() };
    let node_worlds = crate::node_world_matrices(scene);
    let tnode = scene.nodes.iter().position(|n| n.skeleton == Some(sk_id)).map_or(bw_math::IDENTITY, |i| node_worlds[i]);
    sk.world_rest_matrices().iter().map(|m| mat4_inverse(&mat4_mul(&tnode, m)).unwrap_or([0.0; 16])).collect()
}

/// Union bounds of every mesh's positions (mesh-local; the transplant's
/// convention is meshes placed at identity).
pub fn scene_mesh_bounds(scene: &IrScene) -> Option<Aabb> {
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for p in scene.meshes.iter().flat_map(|m| m.positions.iter()) {
        for i in 0..3 {
            lo[i] = lo[i].min(p[i] as f64);
            hi[i] = hi[i].max(p[i] as f64);
        }
    }
    (lo[1] <= hi[1]).then_some((lo, hi))
}

/// The transplant source's skeleton `sk_index` with the bones its own skin
/// never weights marked non-deforming, plus their names. A rig's author
/// decides which bones are skin: the human muscle rig leaves `root` (a
/// ground-to-pelvis motion bone), `girdle_*` and `acromion_*` unweighted,
/// but `auto_weights` sees every bone as deforming and hands `root` the
/// buttocks (run 18: their edges tripled in a squat, since `root` does not
/// follow the pelvis) and the girdles the upper chest. A source with no skin
/// on that skeleton says nothing, so every bone keeps its flag. Bones
/// already non-deforming stay so.
pub fn source_deform_skeleton(src: &IrScene, sk_index: usize) -> (IrSkeleton, Vec<String>) {
    let mut sk = src.skeletons[sk_index].clone();
    let mut weighted = vec![false; sk.bones.len()];
    let mut any = false;
    for skin in src.meshes.iter().filter_map(|m| m.skin.as_ref()).filter(|s| s.skeleton == sk.id) {
        for w in skin.influences_per_vertex.iter().flatten().filter(|w| w.weight > 0.0) {
            if let Some(f) = weighted.get_mut(w.bone_index as usize) {
                *f = true;
                any = true;
            }
        }
    }
    let mut marked = Vec::new();
    if any {
        for (b, &w) in sk.bones.iter_mut().zip(&weighted) {
            if !w && b.deform {
                b.deform = false;
                marked.push(b.name.clone());
            }
        }
    }
    (sk, marked)
}

/// The transplant source's skinned surface laid onto the fitted skeleton, to
/// transfer the author's weights from (`bw_skinning::ops::transfer`).
#[derive(Debug, Clone, Default)]
pub struct SkinSurface {
    /// Source vertices moved into the fitted rig's rest (skeleton space).
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// The author's weights, by source bone index.
    pub weights: Vec<Vec<bw_ir::Influence>>,
    /// Source bone index -> fitted bone index (by name).
    pub bone_map: Vec<Option<u32>>,
}

/// Lay the source's own skinned meshes onto `fitted` (the transplanted
/// skeleton, rest worlds `fitted_world`) so its author's weights can be
/// transferred to the target mesh instead of re-deriving them: geometric
/// auto-weights cannot know that a muscle helper such as `pectoral_middle_l`
/// (a child of the upper arm whose segment runs to the elbow) only owns the
/// skin by the armpit; heat diffusion gave it the elbow and its swing tore
/// the arm in the squat (run 18).
///
/// Each source bone gets the similarity that takes its bind segment (head
/// to the head of its main child, after the fit's `scale` and Z-mirror) onto
/// the fitted bone's rest segment by the smallest rotation; leaves and
/// zero-length bones reuse their parent's rotation. The bones' frames are
/// never read (unmirror and axis alignment change them), only joint
/// positions. The source vertices are blended through those transforms with
/// the author's weights (linear blend skinning), so the source body takes the
/// fitted rig's pose and proportions. `None` when the source skeleton has no
/// skinned mesh.
pub fn source_skin_surface(src: &IrScene, sk_index: usize, fitted: &IrSkeleton, fitted_world: &[Mat4], scale: f64, mirror_z: bool) -> Option<SkinSurface> {
    use bw_math::{add, cross, dot, normalize, sub};
    let ssk = &src.skeletons[sk_index];
    let n = ssk.bones.len();
    let meshes: Vec<&bw_ir::IrMesh> = src.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == ssk.id && s.inverse_bind_matrices.len() == n)).collect();
    if meshes.is_empty() || fitted_world.len() != fitted.bones.len() {
        return None;
    }
    let map: Vec<Option<u32>> = ssk.bones.iter().map(|b| fitted.bones.iter().position(|d| d.name == b.name).map(|i| i as u32)).collect();
    let fitted_head = |i: usize| map[i].map(|j| mat4_transform_point(&fitted_world[j as usize], [0.0; 3]));
    let g = |v: [f64; 3]| [v[0] * scale, v[1] * scale, if mirror_z { -v[2] } else { v[2] } * scale];
    // Main child: the one with the most descendants (the chain, not a helper).
    let mut desc = vec![0usize; n];
    for i in (0..n).rev() {
        let p = ssk.bones[i].parent_index;
        if p >= 0 && (p as usize) < i {
            desc[p as usize] += desc[i] + 1;
        }
    }
    let main_child: Vec<Option<usize>> = (0..n).map(|i| (0..n).filter(|&c| ssk.bones[c].parent_index == i as i32).max_by_key(|&c| (desc[c], std::cmp::Reverse(c)))).collect();
    // Rotation taking unit `a` to unit `b` (Rodrigues), as rows.
    let rot = |a: [f64; 3], b: [f64; 3]| -> [[f64; 3]; 3] {
        let (k, c) = (cross(a, b), dot(a, b));
        if c < -1.0 + 1e-9 {
            // Half turn about any axis perpendicular to `a`.
            let p = normalize(cross(a, if a[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] })).unwrap_or([0.0, 0.0, 1.0]);
            return std::array::from_fn(|r| std::array::from_fn(|q| 2.0 * p[r] * p[q] - if r == q { 1.0 } else { 0.0 }));
        }
        let kx = [[0.0, -k[2], k[1]], [k[2], 0.0, -k[0]], [-k[1], k[0], 0.0]];
        let f = 1.0 / (1.0 + c);
        std::array::from_fn(|r| std::array::from_fn(|q| (r == q) as u8 as f64 + kx[r][q] + f * (0..3).map(|m| kx[r][m] * kx[m][q]).sum::<f64>()))
    };
    let mut out = SkinSurface { bone_map: map.clone(), ..Default::default() };
    for m in meshes {
        let skin = m.skin.as_ref().expect("filtered");
        // Source bind heads in this mesh's space.
        let head: Vec<[f64; 3]> = skin.inverse_bind_matrices.iter().map(|ibm| mat4_inverse(ibm).map_or([0.0; 3], |w| mat4_transform_point(&w, [0.0; 3]))).collect();
        // Per bone: x -> h_new + R (G (x - h_src)); parents first.
        let mut rots = vec![[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]; n];
        let mut xf: Vec<Option<([f64; 3], [f64; 3])>> = vec![None; n];
        for i in 0..n {
            let p = ssk.bones[i].parent_index;
            let inherited = if p >= 0 && (p as usize) < i { rots[p as usize] } else { rots[i] };
            let Some(hn) = fitted_head(i) else { continue };
            let r = match main_child[i].and_then(|c| Some((c, fitted_head(c)?))) {
                Some((c, cn)) => match (normalize(g(sub(head[c], head[i]))), normalize(sub(cn, hn))) {
                    (Some(a), Some(b)) => rot(a, b),
                    _ => inherited,
                },
                None => inherited,
            };
            rots[i] = r;
            xf[i] = Some((head[i], hn));
        }
        let base = out.positions.len() as u32;
        for (v, p) in m.positions.iter().enumerate() {
            let x = [p[0] as f64, p[1] as f64, p[2] as f64];
            let (mut acc, mut wsum) = ([0.0; 3], 0.0);
            for w in skin.influences_per_vertex.get(v).map_or(&[][..], Vec::as_slice) {
                let i = w.bone_index as usize;
                let Some((hs, hn)) = xf.get(i).copied().flatten() else { continue };
                let d = g(sub(x, hs));
                let r = &rots[i];
                let y = add(hn, std::array::from_fn(|k| dot(r[k], d)));
                acc = add(acc, bw_math::scale(y, w.weight as f64));
                wsum += w.weight as f64;
            }
            let y = if wsum > 0.0 { bw_math::scale(acc, 1.0 / wsum) } else { g(x) };
            out.positions.push([y[0] as f32, y[1] as f32, y[2] as f32]);
        }
        out.indices.extend(m.indices.iter().map(|&i| i + base));
        out.weights.extend(skin.influences_per_vertex.iter().cloned());
    }
    Some(out)
}

/// Replace the skeleton bound to `mesh` in `scene` with `source`: fit it
/// onto the meshes' bounds ([`fit_skeleton`]), conform it to the replaced
/// rig's joints ([`conform_to_rig`], `opts.conform`), snap the feet onto the
/// mesh ([`snap_feet_to_mesh`]) and swap it in under the old skeleton id.
///
/// `opts.mesh_bounds` with zero height means "the union of every mesh". The
/// feet snap reads every mesh's vertices, not only the anchor's.
///
/// Every mesh skinned to the replaced skeleton has its binding cleared (its
/// bone indices and IBMs describe the old bones); rebind with
/// `bw_skinning::plan_bind` + `auto_weights`. Clips the scene already had on
/// the replaced skeleton are retargeted onto the new one (their bone ids
/// named the old bones and would otherwise animate unrelated new bones);
/// their morph and node channels are kept. Clips of `source` are carried
/// separately with [`copy_clip`].
pub fn transplant_scene(
    scene: &mut IrScene,
    mesh: MeshId,
    source: &IrSkeleton,
    opts: &TransplantOptions,
) -> Result<Transplanted, TransplantError> {
    let m = scene.meshes.get(mesh as usize).ok_or(TransplantError::NoMesh)?;
    let sk_id = m.skin.as_ref().map(|s| s.skeleton).unwrap_or(u32::MAX);
    let mut o = opts.clone();
    if (o.mesh_bounds.1[1] - o.mesh_bounds.0[1]).partial_cmp(&1e-9) != Some(std::cmp::Ordering::Greater) {
        o.mesh_bounds = scene_mesh_bounds(scene).ok_or(TransplantError::NoMesh)?;
    }
    let idx = if sk_id != u32::MAX {
        scene.skeletons.iter().position(|s| s.id == sk_id).ok_or(TransplantError::NoSkeleton)?
    } else if scene.skeletons.is_empty() {
        return Err(TransplantError::NoSkeleton);
    } else {
        0
    };
    let old = scene.skeletons[idx].clone();
    let all: Vec<[f32; 3]> = scene.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
    // Which way she faces decides the mirror, measured, never assumed.
    let facing = if o.target_facing.is_none() {
        let tnode = scene.nodes.iter().position(|n| n.skeleton == Some(old.id)).map_or(bw_math::IDENTITY, |i| crate::node_world_matrices(scene)[i]);
        let rig = toe_direction_in(&old, &tnode);
        let f = target_facing(&all, o.mesh_bounds, rig);
        o.target_facing = Some(f.sign);
        Some(f)
    } else {
        None
    };
    let mut fitted = fit_skeleton(source, &o)?;
    fitted.facing = facing;
    let mut sk = fitted.skeleton.clone();
    sk.id = old.id; // keep the id the skin/clips reference
    // Proper frames (no negative scale) for .vrm and Blender.
    fitted.unmirrored = unmirror_frames(&mut sk);
    if o.conform {
        // The replaced rig says which joint is which; the mesh says where.
        let mut joints = guide_joints(&old);
        let centred = centre_limb_joints(&mut joints, &all);
        fitted.conform = conform_to_points(&mut sk, &joints);
        fitted.conform.centred = centred;
    }
    // Feet on the mesh's actual feet: ankle on the leg axis, toes at the tips.
    fitted.feet_snapped = snap_feet_facing(&mut sk, &all, o.mesh_bounds, o.target_facing);
    // Hands rolled into the mesh's hands (the conform's shortest arc keeps
    // the source's palm orientation).
    fitted.hand_twist = orient_hands_to_mesh(&mut sk, &all);
    // Frames last, from the final joints (the snap moves the ankles).
    if o.align_axes {
        fitted.axis_fix = align_bone_axes(&mut sk);
        fitted.helpers_capped = cap_helper_lengths(&mut sk, 0.1);
    }
    if o.humanoid_map {
        fitted.humanoid = crate::assign_vrm_humanoid(&mut sk);
    }
    let old_scene = IrScene { skeletons: vec![old.clone()], nodes: scene.nodes.clone(), unit_scale_meters: scene.unit_scale_meters, ..IrScene::default() };
    // Rig data on the old bones: same role or removed.
    let new_roles = unique_humanoids(&sk);
    let remap = |old_bone: u32| -> Option<u32> {
        let b = old.bones.iter().find(|b| b.id == old_bone)?;
        new_roles.get(&humanoid_of(b)?).map(|&i| sk.bones[i].id)
    };
    fitted.rig_notes = prune_rig_refs(&mut scene.rig, old.id, &remap);
    if let Some(f) = &fitted.facing
        && f.rig_sign.is_some_and(|s| s != f.sign)
    {
        let z = |s: f64| if s > 0.0 { "+Z" } else { "-Z" };
        fitted.rig_notes.push(format!("the replaced rig's toes pointed {} but the body's feet face {}: the new rig follows the feet", z(-f.sign), z(f.sign)));
    }
    scene.skeletons[idx] = sk.clone();
    fitted.skeleton = sk;
    for m in &mut scene.meshes {
        if let Some(skin) = m.skin.as_mut().filter(|s| s.skeleton == old.id) {
            skin.influences_per_vertex.clear();
            skin.inverse_bind_matrices.clear();
        }
    }

    // Re-aim the scene's own clips at the new bones.
    let on_old = |c: &bw_ir::IrAnimChannel| matches!(c.target, AnimTarget::Bone { skeleton, .. } if skeleton == old.id);
    let mut fates = Vec::new();
    let mut new_clips: Vec<Option<IrAnimationClip>> = Vec::new();
    for clip in &scene.animations {
        let (bones, rest): (Vec<_>, Vec<_>) = clip.channels.iter().cloned().partition(|c| on_old(c));
        if bones.is_empty() {
            new_clips.push(None);
            continue;
        }
        let mut fate = SceneClipFate { name: clip.name.clone(), retargeted_channels: 0, kept_channels: rest.len(), error: None, dropped: false };
        let mut channels = rest;
        let bone_clip = IrAnimationClip { name: clip.name.clone(), channels: bones };
        let ro = crate::retarget::RetargetOptions { source_skeleton: Some(0), target_skeleton: idx, ..Default::default() };
        match crate::retarget::retarget_clip(&old_scene, &bone_clip, scene, &ro) {
            Ok(r) => {
                fate.retargeted_channels = r.clip.channels.len();
                channels.extend(r.clip.channels);
            }
            Err(e) => fate.error = Some(e.to_string()),
        }
        fate.dropped = channels.is_empty();
        new_clips.push((!fate.dropped).then(|| IrAnimationClip { name: clip.name.clone(), channels }));
        fates.push(fate);
    }
    let mut i = 0;
    scene.animations.retain_mut(|clip| {
        let keep = match new_clips[i].take() {
            None if clip.channels.iter().any(&on_old) => false, // dropped
            None => true,
            Some(c) => {
                *clip = c;
                true
            }
        };
        i += 1;
        keep
    });
    fitted.scene_clips = fates;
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
                for v in c.values.as_chunks_mut::<4>().0.iter_mut() {
                    let q = bw_math::quat_mul(FLIP, [v[0] as f64, v[1] as f64, v[2] as f64, v[3] as f64]);
                    v.copy_from_slice(&[q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
                }
            }
            AnimPath::Translation => {
                // Z-mirror: only the facing axis (Z) flips; X keeps left/right.
                let sz = if is_root && flipped { -1.0 } else { 1.0 };
                for v in c.values.as_chunks_mut::<3>().0.iter_mut() {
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
            bone(6, 1, "pectoral_inner_r", [0.05, 0.5, 0.1], 0.12), // chest: +Z, with the toes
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
        // Two vertices carry no feet: the replaced rig (toes +Z, like the
        // source) decides, so nothing is mirrored and no frame needs fixing.
        assert_eq!(t.facing.as_ref().map(|f| (f.sign, f.evidence)), Some((1.0, "replaced rig")), "{:?}", t.facing);
        assert!(!t.flipped && t.unmirrored.iter().all(|&m| !m), "{:?}", t.unmirrored);
        for b in &scene.skeletons[0].bones {
            assert!(b.rest_local.s.iter().chain(&b.bind_local.s).all(|&v| v > 0.0), "{}: {:?}", b.name, b.rest_local.s);
        }
        let skin = scene.meshes[0].skin.as_ref().unwrap();
        assert!(skin.influences_per_vertex.is_empty(), "old influences must be cleared for rebind");
        assert_eq!(t.muscle_bones, 1);
    }

    /// A standing body `1.8·k` tall whose feet point `sign`·Z: two shin
    /// rings at x = ±0.15·k around z = 0, feet reaching 0.2·k ahead of the
    /// leg axis and 0.06·k behind it, a head vertex on top.
    fn feet_body(sign: f32, k: f32) -> Vec<[f32; 3]> {
        let mut p = Vec::new();
        for sx in [1.0f32, -1.0] {
            for i in 0..24 {
                let a = i as f32 / 24.0 * std::f32::consts::TAU;
                for y in [0.16f32, 0.2, 0.25] {
                    p.push([(sx * 0.15 + 0.05 * a.cos()) * k, y * k, 0.05 * a.sin() * k]);
                }
            }
            for i in 0..=26 {
                let z = -0.06 + i as f32 * 0.01;
                for dx in [-0.03f32, 0.0, 0.03] {
                    p.push([(sx * 0.15 + dx) * k, 0.01 * k, sign * z * k]);
                }
            }
        }
        p.push([0.0, 1.8 * k, 0.0]);
        p
    }

    fn bounds_of(p: &[[f32; 3]]) -> Aabb {
        let mut b = ([f64::MAX; 3], [f64::MIN; 3]);
        for v in p {
            for k in 0..3 {
                b.0[k] = b.0[k].min(v[k] as f64);
                b.1[k] = b.1[k].max(v[k] as f64);
            }
        }
        b
    }

    #[test]
    fn target_facing_reads_the_feet_at_any_size_and_falls_back_in_order() {
        for k in [1.0f32, 10.0, 0.01] {
            for sign in [1.0f32, -1.0] {
                let p = feet_body(sign, k);
                // The feet beat a disagreeing rig.
                let f = target_facing(&p, bounds_of(&p), Some(-sign as f64));
                assert_eq!((f.sign, f.evidence), (sign as f64, "mesh feet"), "x{k} sign {sign}: {f:?}");
                assert_eq!(f.foot_reach.len(), 2);
                for &(pz, nz) in &f.foot_reach {
                    let (fwd, back) = if sign > 0.0 { (pz, nz) } else { (nz, pz) };
                    assert!((fwd - 0.2 * k as f64).abs() < 0.01 * k as f64 && (back - 0.06 * k as f64).abs() < 0.01 * k as f64, "x{k} sign {sign}: reach {fwd} / {back}");
                }
                assert_eq!(f.rig_sign, Some(-sign as f64));
            }
        }
        // Symmetric feet (no toes to read): the replaced rig decides, else -Z.
        let mut p = feet_body(1.0, 1.0);
        let n = p.len();
        p.extend(feet_body(-1.0, 1.0)[..n - 1].iter().copied());
        let f = target_facing(&p, bounds_of(&p), Some(0.4));
        assert_eq!((f.sign, f.evidence), (1.0, "replaced rig"), "{f:?}");
        let f = target_facing(&p, bounds_of(&p), None);
        assert_eq!((f.sign, f.evidence), (-1.0, "assumed -Z"), "{f:?}");
        // No feet at all.
        let f = target_facing(&[[0.0, 0.0, 0.0], [0.0, 1.8, 0.0]], ([0.0, 0.0, 0.0], [0.0, 1.8, 0.0]), None);
        assert_eq!((f.sign, f.evidence, f.foot_reach.len()), (-1.0, "assumed -Z", 0));
    }

    #[test]
    fn transplant_scene_faces_the_rig_the_way_the_body_faces() {
        use bw_ir::{IrMesh, IrSkinBinding};
        // The +Z muscle rig into a +Z body stays unmirrored (v1.11.x mirrored
        // it, putting it in backwards); into a -Z body it is mirrored. The
        // replaced rig always points -Z here: the feet must win.
        for sign in [1.0f32, -1.0] {
            let mut scene = IrScene::default();
            let mut old = muscle_rig();
            for b in &mut old.bones {
                b.rest_local.t[2] = -b.rest_local.t[2].abs();
                b.bind_local.t[2] = -b.bind_local.t[2].abs();
            }
            scene.skeletons.push(IrSkeleton { id: 7, ..old });
            let positions = feet_body(sign, 1.0);
            let n = positions.len();
            scene.meshes.push(IrMesh {
                id: 0,
                name: "body".into(),
                positions,
                normals: Vec::new(),
                tangents: Vec::new(),
                uvs: Vec::new(),
                colors: Vec::new(),
                indices: Vec::new(),
                submeshes: Vec::new(),
                blend_shapes: Vec::new(),
                skin: Some(IrSkinBinding { skeleton: 7, influences_per_vertex: vec![vec![]; n], inverse_bind_matrices: vec![[0.0; 16]; 8] }),
            });
            let t = transplant_scene(&mut scene, 0, &muscle_rig(), &TransplantOptions::default()).unwrap();
            let f = t.facing.clone().expect("measured");
            assert_eq!((f.sign, f.evidence), (sign as f64, "mesh feet"), "{f:?}");
            assert_eq!(t.flipped, sign < 0.0, "sign {sign}: mirror iff the body faces away from the source");
            let sk = &scene.skeletons[0];
            let w = sk.world_rest_matrices();
            let i = |n: &str| sk.bones.iter().position(|b| b.name == n).unwrap();
            let (ankle, toe) = (mat4_transform_point(&w[i("foot_r")], [0.0; 3]), mat4_transform_point(&w[i("toes_r")], [0.0; 3]));
            assert!((toe[2] - ankle[2]) * sign as f64 > 0.01, "sign {sign}: toes ({:.3}) ahead of the ankle ({:.3})", toe[2], ankle[2]);
            // The chest muscle faces the same way as the toes.
            let pec = mat4_transform_point(&w[i("pectoral_inner_r")], [0.0; 3]);
            let pelvis = mat4_transform_point(&w[i("pelvis")], [0.0; 3]);
            assert!((pec[2] - pelvis[2]) * sign as f64 > 0.0, "sign {sign}: pectoral ({:.3}) in front of the pelvis ({:.3})", pec[2], pelvis[2]);
            assert_eq!(sign > 0.0, t.rig_notes.iter().any(|n| n.contains("follows the feet")), "{:?}", t.rig_notes);
            assert!(t.unmirrored.iter().all(|&m| m == t.flipped));
        }
    }

    /// A skeleton from world heads (identity rest rotations): `(name, parent
    /// index, world head, length)`.
    /// A left arm along +X at height 1 (all ×k), its hand at x = 0.55·k.
    /// `palm_forward`: the muscle rigs' authored hand after the conform's
    /// shortest arc (fingers spread along Y, thumb up, curled toward +Z).
    /// Otherwise the same hand already rolled palm down (spread along Z,
    /// thumb forward, still curled).
    fn arm_rig(k: f64, palm_forward: bool) -> IrSkeleton {
        // (name, parent, x, spread, curl): spread across the palm, curl
        // toward the palm normal.
        let j: &[(&str, i32, f64, f64, f64)] = &[
            ("root", -1, 0.0, 0.0, 0.0),
            ("radius_l", 0, 0.3, 0.0, 0.0),
            ("hand_l", 1, 0.55, 0.0, 0.0),
            ("index_01_l", 2, 0.63, 0.02, 0.0),
            ("index_02_l", 3, 0.66, 0.02, 0.01),
            ("index_03_l", 4, 0.69, 0.02, 0.025),
            ("middle_01_l", 2, 0.635, 0.0, 0.0),
            ("middle_02_l", 6, 0.665, 0.0, 0.01),
            ("middle_03_l", 7, 0.695, 0.0, 0.025),
            ("little_01_l", 2, 0.625, -0.02, 0.0),
            ("little_02_l", 9, 0.65, -0.02, 0.01),
            ("little_03_l", 10, 0.675, -0.02, 0.02),
            ("thumb_01_l", 2, 0.57, 0.03, 0.0),
            ("thumb_02_l", 12, 0.585, 0.05, 0.0),
            ("thumb_03_l", 13, 0.6, 0.075, 0.0),
        ];
        let spec: Vec<(&str, i32, Vec3, f64)> = j
            .iter()
            .map(|&(n, p, x, s, c)| {
                let h = if palm_forward { [x, 1.0 + s, c] } else { [x, 1.0 - c, s] };
                (n, p, bw_math::scale(h, k), 0.02 * k)
            })
            .collect();
        rig(0, "arm", &spec)
    }

    /// The mesh of a T-pose left hand (×k): palm down, flat fingers spread
    /// along Z at y = 1, the thumb reaching forward (+Z).
    fn flat_hand(k: f64) -> Vec<[f32; 3]> {
        let mut p = Vec::new();
        let mut tube = |a: Vec3, b: Vec3, r: f64| {
            for i in 0..=20 {
                let c = bw_math::add(a, bw_math::scale(bw_math::sub(b, a), i as f64 / 20.0));
                let (u, v) = perp_basis(bw_math::normalize(bw_math::sub(b, a)).unwrap());
                for s in 0..12 {
                    let t = s as f64 / 12.0 * std::f64::consts::TAU;
                    let q = bw_math::add(c, bw_math::add(bw_math::scale(u, r * t.cos()), bw_math::scale(v, r * t.sin())));
                    p.push([(q[0] * k) as f32, (q[1] * k) as f32, (q[2] * k) as f32]);
                }
            }
        };
        for z in [0.02, 0.0, -0.02] {
            tube([0.625, 1.0, z], [0.72, 1.0, z], 0.007);
        }
        tube([0.57, 1.0, 0.03], [0.6, 1.0, 0.085], 0.007);
        for xi in 0..=8 {
            for zi in 0..=6 {
                for y in [0.992, 1.008] {
                    let (x, z) = (0.55 + xi as f64 * 0.01, -0.03 + zi as f64 * 0.01);
                    p.push([(x * k) as f32, (y * k) as f32, (z * k) as f32]);
                }
            }
        }
        p
    }

    #[test]
    fn hands_roll_palm_down_and_flatten_into_a_t_pose_mesh_at_any_size() {
        for k in [0.01, 1.0, 100.0] {
            let mut sk = arm_rig(k, true);
            let tw = orient_hands_to_mesh(&mut sk, &flat_hand(k));
            assert_eq!(tw.len(), 1, "one hand (no right hand in the fixture): {tw:?}");
            let t = &tw[0];
            assert_eq!(t.bone, "radius_l", "the hand's parent is rolled");
            // +Y (thumb up) onto +Z (thumb forward) about +X: +90°.
            assert!((t.degrees - 90.0).abs() < 8.0, "k={k}: roll {t:?}");
            assert_eq!(t.fingers_flattened, 9, "k={k}: index/middle/little ×3, not the thumb: {t:?}");
            assert!(t.after < 0.5 * t.before, "k={k}: fingers into the mesh {t:?}");
            let w = sk.world_rest_matrices();
            let head = |n: &str| bw_math::scale(head_of(&w[sk.bones.iter().position(|b| b.name == n).unwrap()]), 1.0 / k);
            let hand = head("hand_l");
            assert!(bw_math::length(bw_math::sub(hand, [0.55, 1.0, 0.0])) < 1e-9, "k={k}: the hand's head is on the roll axis: {hand:?}");
            let thumb = head("thumb_03_l");
            assert!(thumb[2] > 0.06 && (thumb[1] - 1.0).abs() < 0.01, "k={k}: thumb forward, not up: {thumb:?}");
            for f in ["index", "middle", "little"] {
                let (base, tip) = (head(&format!("{f}_01_l")), head(&format!("{f}_03_l")));
                assert!((tip[1] - 1.0).abs() < 0.004 && (base[1] - 1.0).abs() < 0.004, "k={k}: {f} lies flat in the palm plane: {base:?} {tip:?}");
            }
            let (ix, li) = (head("index_02_l"), head("little_02_l"));
            assert!(ix[2] > 0.01 && li[2] < -0.01, "k={k}: index on the thumb side (+Z), little behind: {ix:?} {li:?}");
            // Rest and bind are turned alike.
            let b = sk.world_bind_matrices();
            for i in 0..sk.bones.len() {
                assert!(bw_math::length(bw_math::sub(head_of(&w[i]), head_of(&b[i]))) < 1e-9 * k.max(1.0), "k={k}: {} rest/bind split", sk.bones[i].name);
            }
        }
    }

    #[test]
    fn hands_already_in_the_mesh_are_left_alone() {
        // The palm-down rig (same curl) over the flat palm-down mesh: the
        // palm width already agrees, so no roll and no finger changes.
        let mut sk = arm_rig(1.0, false);
        let before = sk.clone();
        let tw = orient_hands_to_mesh(&mut sk, &flat_hand(1.0));
        assert_eq!(tw.len(), 1);
        assert_eq!(tw[0].degrees, 0.0, "{tw:?}");
        assert_eq!(tw[0].fingers_flattened, 0, "{tw:?}");
        assert_eq!(sk, before, "unchanged skeleton");
        // No mesh near the hand (or no hand): nothing happens.
        let mut sk2 = arm_rig(1.0, true);
        assert!(orient_hands_to_mesh(&mut sk2, &[[0.0, 0.0, 0.0]; 10]).is_empty());
        assert_eq!(sk2, arm_rig(1.0, true));
    }

    fn rig(id: u32, name: &str, spec: &[(&str, i32, Vec3, f64)]) -> IrSkeleton {
        let bones = spec
            .iter()
            .enumerate()
            .map(|(i, &(n, p, h, len))| {
                let local = if p < 0 { h } else { bw_math::sub(h, spec[p as usize].2) };
                bone(i as u32, p, n, local, len)
            })
            .collect();
        let mut sk = IrSkeleton { id, name: name.into(), bones, root_count: 0 };
        sk.recount_roots();
        sk
    }

    /// Muscle-rig-like source with the arms hanging down (the human muscle
    /// rigs' authored pose): pelvis, a 3-bone spine, neck, head, girdles,
    /// upper arm + twin ease bone + a muscle, forearm, radius, hand, finger.
    fn hanging_arms_source() -> IrSkeleton {
        let mut s: Vec<(&str, i32, Vec3, f64)> = vec![
            ("root", -1, [0.0, 0.0, 0.0], 0.1),      // 0
            ("pelvis", 0, [0.0, 1.0, 0.0], 0.1),     // 1
            ("spine_01", 1, [0.0, 1.1, 0.0], 0.15),  // 2
            ("spine_02", 2, [0.0, 1.25, 0.0], 0.15), // 3
            ("spine_03", 3, [0.0, 1.4, 0.0], 0.12),  // 4
            ("neck_01", 4, [0.0, 1.52, 0.0], 0.13),  // 5
            ("head", 5, [0.0, 1.65, 0.0], 0.2),      // 6
        ];
        for (sx, side) in [(1.0, "l"), (-1.0, "r")] {
            let leak = |n: &str| -> &'static str { Box::leak(format!("{n}_{side}").into_boxed_str()) };
            let b = s.len() as i32;
            s.extend([
                (leak("thigh"), 1, [0.1 * sx, 0.95, 0.0], 0.45),          // b
                (leak("shin"), b, [0.1 * sx, 0.5, 0.0], 0.42),            // b+1
                (leak("foot"), b + 1, [0.1 * sx, 0.08, 0.0], 0.05),       // b+2
                (leak("girdle"), 4, [0.03 * sx, 1.42, 0.0], 0.15),        // b+3
                (leak("upper_arm"), b + 3, [0.18 * sx, 1.42, 0.0], 0.3),  // b+4
                (leak("upper_arm_ease1"), b + 3, [0.18 * sx, 1.42, 0.0], 0.1), // b+5 twin
                (leak("biceps"), b + 4, [0.19 * sx, 1.27, 0.0], 0.1),     // b+6 muscle
                (leak("forearm"), b + 4, [0.2 * sx, 1.12, 0.0], 0.12),    // b+7
                (leak("radius"), b + 7, [0.205 * sx, 1.0, 0.0], 0.12),    // b+8
                (leak("hand"), b + 8, [0.21 * sx, 0.88, 0.0], 0.08),      // b+9
                (leak("middle_01"), b + 9, [0.21 * sx, 0.8, 0.0], 0.04),  // b+10
            ]);
        }
        rig(0, "muscle", &s)
    }

    /// Her kind of rig: a T-pose, an anatomical spine (no hips bone; the legs
    /// hang off L5), Blender `.L/.R` names, `head_01`.
    fn tpose_guide() -> IrSkeleton {
        let mut s: Vec<(&str, i32, Vec3, f64)> = vec![
            ("L5", -1, [0.0, 1.0, 0.0], 0.45), // 0
            ("T1", 0, [0.0, 1.45, 0.0], 0.15), // 1
            ("head_01", 1, [0.0, 1.6, 0.0], 0.2), // 2
        ];
        for (sx, side) in [(1.0, "L"), (-1.0, "R")] {
            let leak = |n: &str| -> &'static str { Box::leak(format!("{n}.{side}").into_boxed_str()) };
            let b = s.len() as i32;
            s.extend([
                (leak("thigh"), 0, [0.1 * sx, 0.95, 0.0], 0.45),
                (leak("shin"), b, [0.1 * sx, 0.5, 0.0], 0.42),
                (leak("clavicle"), 1, [0.02 * sx, 1.45, 0.0], 0.18),
                (leak("upperarm"), b + 2, [0.2 * sx, 1.45, 0.0], 0.25),
                (leak("forearm"), b + 3, [0.45 * sx, 1.45, 0.0], 0.25),
                (leak("hand"), b + 4, [0.7 * sx, 1.45, 0.0], 0.1),
            ]);
        }
        rig(9, "her", &s)
    }

    fn world_heads(sk: &IrSkeleton) -> Vec<Vec3> {
        sk.world_rest_matrices().iter().map(|m| mat4_transform_point(m, [0.0; 3])).collect()
    }

    fn idx(sk: &IrSkeleton, n: &str) -> usize {
        sk.bones.iter().position(|b| b.name == n).unwrap_or_else(|| panic!("no bone {n}"))
    }

    fn near(a: Vec3, b: Vec3, tol: f64) -> bool {
        bw_math::length(bw_math::sub(a, b)) < tol
    }

    #[test]
    fn conform_poses_hanging_arms_into_the_guides_t_pose() {
        let mut sk = hanging_arms_source();
        let guide = tpose_guide();
        let before = sk.clone();
        let r = conform_to_rig(&mut sk, &guide);
        let pinned: Vec<&str> = r.pinned.iter().map(|p| p.0.as_str()).collect();
        assert_eq!(pinned, CONFORM_JOINTS.to_vec(), "every body joint pins: {:?}", r.pinned);
        assert!(r.pinned.iter().any(|p| p.0 == "hips" && p.2 == "(derived)"), "the guide has no hips bone: derived");
        let (h, g) = (world_heads(&sk), world_heads(&guide));
        // Every guided joint sits exactly on the guide's.
        for (_, sb, gb) in r.pinned.iter().filter(|p| p.2 != "(derived)") {
            assert!(near(h[idx(&sk, sb)], g[idx(&guide, gb)], 1e-9), "{sb} {:?} vs {gb} {:?}", h[idx(&sk, sb)], g[idx(&guide, gb)]);
        }
        // Derived hips: the source's 5 cm above the hip-joint midpoint.
        assert!(near(h[idx(&sk, "pelvis")], [0.0, 1.0, 0.0], 1e-9), "pelvis {:?}", h[idx(&sk, "pelvis")]);
        // The spine is filled on the hips -> head line, in order, scaled.
        let ys: Vec<f64> = ["pelvis", "spine_01", "spine_02", "spine_03", "neck_01", "head"].iter().map(|n| h[idx(&sk, n)][1]).collect();
        assert!(ys.windows(2).all(|w| w[1] > w[0]), "spine must stay ordered: {ys:?}");
        let k = 0.6 / 0.65;
        assert!((ys[1] - (1.0 + 0.1 * k)).abs() < 1e-9, "spine_01 at the scaled offset, y {}", ys[1]);
        for n in ["spine_01", "spine_02", "spine_03", "neck_01"] {
            assert!(h[idx(&sk, n)][0].abs() < 1e-9 && h[idx(&sk, n)][2].abs() < 1e-9, "{n} stays on the midline");
        }
        assert!(r.filled >= 4 + 2 * 2, "spine (4) + girdle and radius per side, got {}", r.filled);
        for (sx, s) in [(1.0, "l"), (-1.0, "r")] {
            let at = |n: &str| h[idx(&sk, &format!("{n}_{s}"))];
            // Arms out level: the hanging arm is now a T.
            for n in ["upper_arm", "forearm", "radius", "hand"] {
                assert!((at(n)[1] - 1.45).abs() < 1e-9, "{n}_{s} y {} must be at shoulder height", at(n)[1]);
            }
            let rx = at("radius")[0] * sx;
            assert!(rx > 0.45 && rx < 0.7, "radius_{s} must be filled between elbow and wrist, x {rx}");
            // The finger rides with the hand (which inherits the radius's
            // turn, ~2 deg off the finger's own line): it points on outward.
            assert!(near(at("middle_01"), [0.78 * sx, 1.45, 0.0], 0.005), "middle_01_{s} {:?}", at("middle_01"));
            // The muscle rides with the upper arm: on the shoulder-elbow line.
            let bi = at("biceps");
            assert!((bi[1] - 1.45).abs() < 0.02 && bi[0] * sx > 0.2 && bi[0] * sx < 0.45, "biceps_{s} {bi:?} must stay on the upper arm");
            // The ease twin keeps its main bone's head and orientation.
            let (e, u) = (idx(&sk, &format!("upper_arm_ease1_{s}")), idx(&sk, &format!("upper_arm_{s}")));
            let w = sk.world_rest_matrices();
            assert!(w[e].iter().zip(&w[u]).all(|(a, b)| (a - b).abs() < 1e-9), "upper_arm_ease1_{s} must move with upper_arm_{s}");
            // Length follows the guide's segment.
            assert!((sk.bones[u].length - 0.3 * 0.25 / bw_math::length([0.02, -0.3, 0.0])).abs() < 1e-9, "upper_arm_{s} length");
            // Legs: already matching, untouched in place.
            assert!(near(at("thigh"), [0.1 * sx, 0.95, 0.0], 1e-9) && near(at("shin"), [0.1 * sx, 0.5, 0.0], 1e-9));
        }
        // Rigid: no scale or shear in any world, and rest == bind.
        let (rw, bw) = (sk.world_rest_matrices(), sk.world_bind_matrices());
        for (i, m) in rw.iter().enumerate() {
            for c in 0..3 {
                let l = bw_math::length([m[c * 4], m[c * 4 + 1], m[c * 4 + 2]]);
                assert!((l - 1.0).abs() < 1e-9, "{} column {c} length {l}", sk.bones[i].name);
            }
            assert!(m.iter().zip(&bw[i]).all(|(a, b)| (a - b).abs() < 1e-12), "{}: rest and bind must move together", sk.bones[i].name);
        }
        // Ids, names and hierarchy are untouched: the clips stay valid.
        for (a, b) in sk.bones.iter().zip(&before.bones) {
            assert_eq!((a.id, &a.name, a.parent_index), (b.id, &b.name, b.parent_index));
        }
        assert_eq!(sk.bones[0].rest_local, before.bones[0].rest_local, "the root keeps its exact TRS");
        assert!(r.max_move > 0.5, "the hands moved from the hips out to the T: {}", r.max_move);
    }

    /// Like [`hanging_arms_source`], but the girdles hang from a sternum
    /// (a fork: both arms below it, no centre joint), as in the muscle rigs.
    fn sternum_source() -> IrSkeleton {
        let mut s: Vec<(&str, i32, Vec3, f64)> = vec![
            ("root", -1, [0.0, 0.0, 0.0], 0.1),        // 0
            ("pelvis", 0, [0.0, 1.0, 0.0], 0.1),       // 1
            ("spine_01", 1, [0.0, 1.1, 0.0], 0.15),    // 2
            ("spine_02", 2, [0.0, 1.25, 0.0], 0.15),   // 3
            ("spine_03", 3, [0.0, 1.4, 0.0], 0.12),    // 4
            ("neck_01", 4, [0.0, 1.52, 0.0], 0.13),    // 5
            ("head", 5, [0.0, 1.65, 0.0], 0.2),        // 6
            ("sternum", 4, [0.0, 1.38, 0.06], 0.08),   // 7
        ];
        for (sx, side) in [(1.0, "l"), (-1.0, "r")] {
            let leak = |n: &str| -> &'static str { Box::leak(format!("{n}_{side}").into_boxed_str()) };
            let b = s.len() as i32;
            s.extend([
                (leak("thigh"), 1, [0.1 * sx, 0.95, 0.0], 0.45),
                (leak("shin"), b, [0.1 * sx, 0.5, 0.0], 0.42),
                (leak("girdle"), 7, [0.02 * sx, 1.4, 0.05], 0.15),
                (leak("upper_arm"), b + 2, [0.18 * sx, 1.42, 0.0], 0.3),
                (leak("forearm"), b + 3, [0.2 * sx, 1.12, 0.0], 0.12),
                (leak("hand"), b + 4, [0.21 * sx, 0.88, 0.0], 0.08),
            ]);
        }
        rig(0, "muscle", &s)
    }

    fn scaled(sk: &IrSkeleton, k: f64) -> IrSkeleton {
        let mut g = sk.clone();
        for b in &mut g.bones {
            b.rest_local.t = bw_math::scale(b.rest_local.t, k);
            b.bind_local.t = bw_math::scale(b.bind_local.t, k);
            b.length *= k;
        }
        g
    }

    #[test]
    fn conform_hangs_the_girdles_from_the_sternum_unturned_at_any_size() {
        let rot = |m: &Mat4| -> [f64; 9] { [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]] };
        let mut rel = Vec::new();
        for size in [0.5, 1.0, 2.0] {
            // Both rigs at the size: a smaller or bigger person and rig.
            let src = scaled(&sternum_source(), size);
            let mut sk = src.clone();
            let guide = scaled(&tpose_guide(), size);
            let r = conform_to_rig(&mut sk, &guide);
            assert!(r.pinned.iter().any(|p| p.0 == "leftUpperArm"), "size {size}: {r:?}");
            let (h0, h, g) = (world_heads(&src), world_heads(&sk), world_heads(&guide));
            let (w0, w) = (src.world_rest_matrices(), sk.world_rest_matrices());
            let st = idx(&sk, "sternum");
            // The sternum rides spine_03 rigidly: same local offset and turn.
            let sp = idx(&sk, "spine_03");
            assert_eq!(sk.bones[st].rest_local.r, src.bones[st].rest_local.r, "size {size}: the sternum keeps its turn");
            assert!(rot(&w[st]).iter().zip(rot(&w[sp])).all(|(a, b)| (a - b).abs() < 1e-9), "size {size}: sternum turns with spine_03");
            assert!(h[st][0].abs() < 1e-9, "size {size}: sternum on the midline, x {}", h[st][0]);
            assert!(h[st][1] > h[sp][1] - 0.2 * size && h[st][1] < h[idx(&sk, "neck_01")][1], "size {size}: sternum between spine_03 and the neck");
            let mut widths = Vec::new();
            for (sx, s) in [(1.0, "l"), (-1.0, "r")] {
                let (gi, ui) = (idx(&sk, &format!("girdle_{s}")), idx(&sk, &format!("upper_arm_{s}")));
                let gu = idx(&guide, &format!("upperarm.{}", if s == "l" { "L" } else { "R" }));
                // The shoulder joint lands on her shoulder.
                assert!(near(h[ui], g[gu], 1e-9), "size {size}: upper_arm_{s} {:?} vs {:?}", h[ui], g[gu]);
                // The girdle is moved, not turned: a clip keying the source's
                // absolute rotations leaves her shoulder where her rest put it.
                assert!(rot(&w[gi]).iter().zip(rot(&w0[gi])).all(|(a, b)| (a - b).abs() < 1e-9), "size {size}: girdle_{s} must keep the source's frame");
                // Its inner end hangs off the sternum at the chain's scale
                // along the source's own offset (not 9 cm off it).
                let k = bw_math::length(bw_math::sub(h[ui], h[st])) / bw_math::length(bw_math::sub(h0[ui], h0[st]));
                let want = bw_math::add(h[st], bw_math::scale(bw_math::sub(h0[gi], h0[st]), k));
                assert!(near(h[gi], want, 1e-9), "size {size}: girdle_{s} {:?} vs {want:?}", h[gi]);
                assert!(h[gi][0] * sx > 0.0, "size {size}: girdle_{s} on its own side");
                widths.push(bw_math::length(bw_math::sub(h[gi], h[st])) / size);
            }
            assert!((widths[0] - widths[1]).abs() < 1e-9, "size {size}: both girdles alike {widths:?}");
            rel.push(widths[0]);
        }
        // Size-relative: the same shape at half, one and twice her size.
        assert!(rel.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-6), "girdle offset / size must not depend on size: {rel:?}");
    }

    fn joints_of(list: &[(&str, Vec3)]) -> std::collections::BTreeMap<String, (Vec3, String)> {
        list.iter().map(|(n, p)| (n.to_string(), (*p, n.to_string()))).collect()
    }

    #[test]
    fn mirror_limb_roots_evens_out_the_hips_at_any_size() {
        for k in [0.5, 1.0, 2.0] {
            let s = |v: Vec3| bw_math::scale(v, k);
            // Her run-18 hips: the left 3.8 cm forward and 1.3 cm lower,
            // off-centre; the knees mirror each other.
            let mut j = joints_of(&[
                ("leftUpperLeg", s([0.084, 0.965, 0.042])),
                ("rightUpperLeg", s([-0.110, 0.978, 0.004])),
                ("leftLowerLeg", s([0.10, 0.53, 0.01])),
                ("rightLowerLeg", s([-0.126, 0.53, 0.01])),
                ("leftUpperArm", s([0.2, 1.45, 0.0])),
                ("rightUpperArm", s([-0.2, 1.45, 0.0])),
                ("leftLowerArm", s([0.45, 1.45, 0.0])),
                ("rightLowerArm", s([-0.45, 1.45, 0.0])),
            ]);
            let knees = (j["leftLowerLeg"].0, j["rightLowerLeg"].0);
            assert_eq!(mirror_limb_roots(&mut j), 2, "size {k}");
            let (l, r) = (j["leftUpperLeg"].0, j["rightUpperLeg"].0);
            let cx = (0.084 - 0.110) * 0.5 * k;
            assert!((l[0] - cx - 0.097 * k).abs() < 1e-12 && (cx - r[0] - 0.097 * k).abs() < 1e-12, "size {k}: same distance out {l:?} {r:?}");
            assert!((l[1] - 0.9715 * k).abs() < 1e-12 && (l[1] - r[1]).abs() < 1e-12, "size {k}: same height {l:?} {r:?}");
            assert!((l[2] - 0.023 * k).abs() < 1e-12 && (l[2] - r[2]).abs() < 1e-12, "size {k}: same depth {l:?} {r:?}");
            assert_eq!((j["leftLowerLeg"].0, j["rightLowerLeg"].0), knees, "size {k}: the knees are left alone");
            // Already mirrored shoulders stay exactly where they were.
            assert_eq!(j["leftUpperArm"].0, s([0.2, 1.45, 0.0]));
            assert_eq!(j["rightUpperArm"].0, s([-0.2, 1.45, 0.0]));
        }
    }

    #[test]
    fn mirror_limb_roots_leaves_an_unmirrored_pose_alone() {
        // One knee raised (a stride): the hips differ for a reason.
        let hips = [("leftUpperLeg", [0.09, 0.96, 0.04]), ("rightUpperLeg", [-0.1, 0.98, 0.0])];
        let mut j = joints_of(&[hips[0], hips[1], ("leftLowerLeg", [0.1, 0.75, 0.35]), ("rightLowerLeg", [-0.1, 0.53, 0.0])]);
        let before = j.clone();
        assert_eq!(mirror_limb_roots(&mut j), 0);
        assert_eq!(j, before);
        // A missing knee: nothing to judge the pose by.
        let mut j = joints_of(&hips);
        assert_eq!(mirror_limb_roots(&mut j), 0);
        assert_eq!(j, joints_of(&hips));
    }

    #[test]
    fn conform_without_matching_joints_is_a_no_op() {
        let mut sk = hanging_arms_source();
        let before = sk.clone();
        let guide = rig(3, "props", &[("prop_root", -1, [0.0, 0.0, 0.0], 1.0), ("lid", 0, [0.0, 1.0, 0.0], 0.2)]);
        let r = conform_to_rig(&mut sk, &guide);
        assert!(r.pinned.is_empty() && r.filled == 0 && r.max_move == 0.0, "{r:?}");
        assert_eq!(sk, before);
        // An empty guide too.
        let r = conform_to_rig(&mut sk, &IrSkeleton { id: 1, name: "e".into(), bones: vec![], root_count: 0 });
        assert!(r.pinned.is_empty());
        assert_eq!(sk, before);
    }

    #[test]
    fn conform_is_idempotent() {
        let mut sk = hanging_arms_source();
        let guide = tpose_guide();
        conform_to_rig(&mut sk, &guide);
        let once = world_heads(&sk);
        let r = conform_to_rig(&mut sk, &guide);
        let twice = world_heads(&sk);
        for (a, b) in once.iter().zip(&twice) {
            assert!(near(*a, *b, 1e-9), "a second conform must not move anything: {a:?} -> {b:?}");
        }
        assert!(r.max_move < 1e-9, "max_move {}", r.max_move);
    }

    fn mesh(id: u32, positions: Vec<[f32; 3]>, skin_skeleton: Option<u32>) -> bw_ir::IrMesh {
        let n = positions.len();
        bw_ir::IrMesh {
            id,
            name: format!("m{id}"),
            positions,
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            submeshes: Vec::new(),
            blend_shapes: Vec::new(),
            skin: skin_skeleton.map(|s| bw_ir::IrSkinBinding { skeleton: s, influences_per_vertex: vec![vec![bw_ir::Influence { bone_index: 0, weight: 1.0 }]; n], inverse_bind_matrices: vec![bw_math::IDENTITY] }),
        }
    }

    fn rot_channel(skeleton: u32, bone_id: u32) -> bw_ir::IrAnimChannel {
        bw_ir::IrAnimChannel {
            target: AnimTarget::Bone { skeleton, bone_id },
            path: bw_ir::AnimPath::Rotation,
            interpolation: Default::default(),
            times: vec![0.0, 1.0],
            values: vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.3826834, 0.9238795],
        }
    }

    #[test]
    fn transplant_scene_uses_every_mesh_and_retargets_the_scenes_clips() {
        let mut guide = tpose_guide();
        // An accessory joint no humanoid map can place.
        let hi = idx(&guide, "head_01");
        let mut acc = bone(guide.bones.len() as u32, hi as i32, "hat_prop", [0.0, 0.25, 0.0], 0.1);
        acc.deform = false;
        guide.bones.push(acc);
        let mut scene = IrScene::default();
        scene.skeletons.push(guide.clone());
        // The anchor is only a head (1.5..1.8 m); the body is another mesh.
        // Bounds and feet must come from both, not the anchor alone.
        scene.meshes.push(mesh(0, vec![[0.0, 1.5, 0.0], [0.05, 1.8, 0.0]], Some(9)));
        scene.meshes.push(mesh(1, vec![[-0.75, 0.0, -0.1], [0.75, 1.5, 0.1]], Some(9)));
        let ua = guide.bones[idx(&guide, "upperarm.L")].id;
        let l5 = guide.bones[idx(&guide, "hat_prop")].id;
        scene.animations.push(IrAnimationClip { name: "wave".into(), channels: vec![rot_channel(9, ua)] });
        // A clip on a bone with no humanoid counterpart plus a morph channel:
        // the bone part cannot transfer (reported), the morph part is kept.
        let morph = bw_ir::IrAnimChannel {
            target: AnimTarget::Morph { mesh: 0 },
            path: bw_ir::AnimPath::Weights,
            interpolation: Default::default(),
            times: vec![0.0, 1.0],
            values: vec![0.0, 1.0],
        };
        scene.animations.push(IrAnimationClip { name: "face".into(), channels: vec![rot_channel(9, l5), morph.clone()] });
        // Only an unmappable bone channel: nothing survives, the clip goes.
        scene.animations.push(IrAnimationClip { name: "lumbar".into(), channels: vec![rot_channel(9, l5)] });
        // A clip that never touched the replaced skeleton stays verbatim.
        scene.animations.push(IrAnimationClip { name: "blink".into(), channels: vec![morph.clone()] });

        let t = transplant_scene(&mut scene, 0, &hanging_arms_source(), &TransplantOptions::default()).unwrap();
        // Fitted onto the union (0..1.8), not the anchor's 1.5..1.8.
        let h = world_heads(&scene.skeletons[0]);
        assert!(t.scale > 0.5, "scale {} must come from the whole body", t.scale);
        assert!(h.iter().map(|p| p[1]).fold(f64::MAX, f64::min) < 0.2, "the skeleton reaches the floor");
        assert_eq!(scene.skeletons[0].id, 9);
        assert_eq!(t.conform.pinned.len(), CONFORM_JOINTS.len(), "{:?}", t.conform.pinned);
        assert!(near(h[idx(&scene.skeletons[0], "hand_l")], [0.7, 1.45, 0.0], 1e-9), "conformed onto her T-pose");
        // Both meshes were skinned to the replaced skeleton: both cleared.
        for m in &scene.meshes {
            let s = m.skin.as_ref().unwrap();
            assert!(s.influences_per_vertex.is_empty() && s.inverse_bind_matrices.is_empty(), "mesh {} keeps stale weights", m.name);
        }
        // Clips.
        let names: Vec<&str> = scene.animations.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["wave", "face", "blink"], "lumbar has nothing left and is dropped; order kept; fates {:?}", t.scene_clips);
        let new_sk = &scene.skeletons[0];
        let wave = &scene.animations[0];
        let ua_new = new_sk.bones[idx(new_sk, "upper_arm_l")].id;
        assert!(
            wave.channels.iter().any(|c| c.target == AnimTarget::Bone { skeleton: 9, bone_id: ua_new } && c.path == bw_ir::AnimPath::Rotation),
            "wave must now animate upper_arm_l: {:?}",
            wave.channels.iter().map(|c| c.target).collect::<Vec<_>>()
        );
        for a in &scene.animations {
            for c in &a.channels {
                if let AnimTarget::Bone { skeleton, bone_id } = c.target {
                    assert_eq!(skeleton, 9);
                    assert!(new_sk.index_of(bone_id).is_some(), "clip {} targets a bone the new skeleton lacks", a.name);
                }
            }
        }
        assert_eq!(scene.animations[1].channels, vec![morph.clone()], "face keeps its morph channel only");
        assert_eq!(scene.animations[2].channels, vec![morph], "blink untouched");
        let fate = |n: &str| t.scene_clips.iter().find(|f| f.name == n).unwrap_or_else(|| panic!("no fate for {n}"));
        assert!(fate("wave").error.is_none() && fate("wave").retargeted_channels >= 1 && !fate("wave").dropped);
        assert!(fate("face").error.is_some() && fate("face").kept_channels == 1 && !fate("face").dropped);
        assert!(fate("lumbar").dropped && fate("lumbar").error.is_some());
        assert!(t.scene_clips.iter().all(|f| f.name != "blink"), "blink never involved the replaced skeleton");
    }

    #[test]
    fn transplant_scene_without_conform_keeps_the_source_pose() {
        let mut scene = IrScene::default();
        scene.skeletons.push(tpose_guide());
        scene.meshes.push(mesh(0, vec![[-0.75, 0.0, -0.1], [0.75, 1.8, 0.1]], Some(9)));
        let opts = TransplantOptions { conform: false, ..Default::default() };
        let t = transplant_scene(&mut scene, 0, &hanging_arms_source(), &opts).unwrap();
        assert!(t.conform.pinned.is_empty());
        let sk = &scene.skeletons[0];
        let h = world_heads(sk);
        assert!(h[idx(sk, "hand_l")][1] < 1.2, "unconformed hands stay down: {:?}", h[idx(sk, "hand_l")]);
    }

    #[test]
    fn transplant_scene_errors_without_skeleton_or_vertices() {
        let mut scene = IrScene::default();
        scene.meshes.push(mesh(0, vec![[0.0, 0.0, 0.0], [0.0, 1.0, 0.0]], None));
        assert!(matches!(transplant_scene(&mut scene, 0, &hanging_arms_source(), &TransplantOptions::default()), Err(TransplantError::NoSkeleton)));
        assert!(matches!(transplant_scene(&mut scene, 5, &hanging_arms_source(), &TransplantOptions::default()), Err(TransplantError::NoMesh)));
        let mut empty = IrScene::default();
        empty.skeletons.push(tpose_guide());
        empty.meshes.push(mesh(0, vec![], Some(9)));
        assert!(transplant_scene(&mut empty, 0, &hanging_arms_source(), &TransplantOptions::default()).is_err(), "no vertices, no bounds");
    }

    fn quat_key(axis: Vec3, deg: f64) -> [f32; 4] {
        let q = bw_math::quat_from_axis_angle(axis, deg.to_radians());
        [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]
    }

    #[test]
    fn align_bone_axes_points_bones_along_their_chain_and_keeps_poses() {
        let src = hanging_arms_source();
        let mut sk = src.clone();
        let fix = align_bone_axes(&mut sk);
        assert_eq!(fix.len(), sk.bones.len());
        assert_eq!(fix[0], bw_math::QUAT_IDENTITY, "the root keeps its frame");
        let (h0, h1) = (world_heads(&src), world_heads(&sk));
        for (i, (a, b)) in h0.iter().zip(&h1).enumerate() {
            assert!(near(*a, *b, 1e-12), "{} head moved {a:?} -> {b:?}", sk.bones[i].name);
        }
        let w = sk.world_rest_matrices();
        let tail = |n: &str| {
            let i = idx(&sk, n);
            mat4_transform_point(&w[i], [0.0, sk.bones[i].length, 0.0])
        };
        // Main bones: the tail reaches the child the chain continues into.
        for (b, c) in [("upper_arm_l", "forearm_l"), ("forearm_r", "radius_r"), ("radius_l", "hand_l"), ("thigh_r", "shin_r"), ("pelvis", "spine_01"), ("spine_03", "neck_01")] {
            assert!(near(tail(b), h1[idx(&sk, c)], 1e-9), "{b} tail {:?} must reach {c} {:?}", tail(b), h1[idx(&sk, c)]);
        }
        // The hand continues into its finger; the upper arm chose the forearm
        // over its muscle (biceps) and its girdle chose the upper arm.
        assert!(near(tail("hand_l"), h1[idx(&sk, "middle_01_l")], 1e-9));
        assert!(near(tail("girdle_l"), h1[idx(&sk, "upper_arm_l")], 1e-9));
        // A leaf points on along its chain (finger: from the hand outward).
        let fi = idx(&sk, "middle_01_l");
        let fd = bw_math::normalize(bw_math::sub(tail("middle_01_l"), h1[fi])).unwrap();
        let inc = bw_math::normalize(bw_math::sub(h1[fi], h1[idx(&sk, "hand_l")])).unwrap();
        assert!(near(fd, inc, 1e-9), "finger leaf dir {fd:?} vs incoming {inc:?}");
        // A twin ease bone takes its main bone's direction, no longer than it.
        let ei = idx(&sk, "upper_arm_ease1_l");
        let ed = bw_math::normalize(bw_math::sub(tail("upper_arm_ease1_l"), h1[ei])).unwrap();
        let ud = bw_math::normalize(bw_math::sub(tail("upper_arm_l"), h1[idx(&sk, "upper_arm_l")])).unwrap();
        assert!(near(ed, ud, 1e-9), "ease twin dir {ed:?} vs upper arm {ud:?}");
        assert!(sk.bones[ei].length <= sk.bones[idx(&sk, "upper_arm_l")].length + 1e-12);
        // Rest == bind still, rigid frames.
        let bw = sk.world_bind_matrices();
        for (a, b) in w.iter().zip(&bw) {
            assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-12));
        }

        // Clips: the reframed keys play the same world positions, and every
        // world frame is the old one turned by its X: W' = W . X.
        let mut keyed = Vec::new();
        for (n, axis, deg) in [("upper_arm_l", [1.0, 0.0, 0.0], 40.0), ("forearm_l", [0.0, 0.0, 1.0], 70.0), ("hand_l", [0.0, 1.0, 1.0], 25.0), ("spine_02", [1.0, 0.0, 0.0], 15.0), ("thigh_r", [1.0, 0.2, 0.0], -60.0)] {
            let i = idx(&src, n);
            let r0 = src.bones[i].rest_local.r;
            let k = quat_key(axis, deg);
            let r0f = [r0[0] as f32, r0[1] as f32, r0[2] as f32, r0[3] as f32];
            keyed.push(bw_ir::IrAnimChannel {
                target: AnimTarget::Bone { skeleton: 0, bone_id: src.bones[i].id },
                path: bw_ir::AnimPath::Rotation,
                interpolation: Default::default(),
                times: vec![0.0, 1.0],
                values: [r0f, k].concat(),
            });
        }
        // A non-root translation key too (the parent's turn must rotate it).
        let hi = idx(&src, "hand_l");
        let ht = src.bones[hi].rest_local.t;
        keyed.push(bw_ir::IrAnimChannel {
            target: AnimTarget::Bone { skeleton: 0, bone_id: src.bones[hi].id },
            path: bw_ir::AnimPath::Translation,
            interpolation: Default::default(),
            times: vec![0.0, 1.0],
            values: vec![ht[0] as f32, ht[1] as f32, ht[2] as f32, ht[0] as f32 + 0.03, ht[1] as f32, ht[2] as f32 - 0.02],
        });
        let clip = IrAnimationClip { name: "c".into(), channels: keyed };
        let mut turned = clip.clone();
        reframe_clip(&mut turned, &sk, &fix);
        let scene_of = |s: &IrSkeleton| IrScene { skeletons: vec![s.clone()], ..IrScene::default() };
        let (s0, s1) = (scene_of(&src), scene_of(&sk));
        for t in [0.0f32, 0.4, 1.0] {
            let a = crate::sample_clip(&s0, &clip, t).pose.skeletons[0].world(&src);
            let b = crate::sample_clip(&s1, &turned, t).pose.skeletons[0].world(&sk);
            for i in 0..sk.bones.len() {
                let xm = Trs { t: [0.0; 3], r: fix[i], s: [1.0; 3] }.to_mat4();
                let want = mat4_mul(&a[i], &xm);
                let d = want.iter().zip(&b[i]).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
                assert!(d < 1e-5, "t={t}: {} world differs by {d:.2e} after the reframe", sk.bones[i].name);
            }
        }
        // Idempotent: a second alignment turns nothing.
        let again = align_bone_axes(&mut sk);
        assert!(again.iter().all(|q| bw_math::quat_angle(*q) < 1e-6), "second alignment must be a no-op");
    }

    #[test]
    fn unmirror_frames_keeps_the_pose_and_makes_every_frame_proper() {
        let opts = TransplantOptions { mesh_bounds: ([-0.3, 0.0, -0.2], [0.3, 1.8, 0.25]), ..Default::default() };
        let src = muscle_rig();
        let t = fit_skeleton(&src, &opts).unwrap();
        assert!(t.flipped, "the fixture faces +Z: the fit mirrors it");
        let before = t.skeleton.clone();
        let mut sk = before.clone();
        let mask = unmirror_frames(&mut sk);
        assert!(mask.iter().all(|&m| m), "every frame of a mirrored fit is mirrored: {mask:?}");
        let det = |m: &Mat4| m[0] * (m[5] * m[10] - m[6] * m[9]) - m[4] * (m[1] * m[10] - m[2] * m[9]) + m[8] * (m[1] * m[6] - m[2] * m[5]);
        let (w0, w1, b1) = (before.world_rest_matrices(), sk.world_rest_matrices(), sk.world_bind_matrices());
        for i in 0..sk.bones.len() {
            let n = &sk.bones[i].name;
            assert!(det(&w0[i]) < 0.0 && det(&w1[i]) > 0.0 && det(&b1[i]) > 0.0, "{n}: frame must become proper");
            // W' = W . Mx: heads, +Y axes (bone directions) unchanged.
            let y = |w: &Mat4| mat4_transform_point(w, [0.0, sk.bones[i].length, 0.0]);
            assert!(near(head_of(&w0[i]), head_of(&w1[i]), 1e-12), "{n} head moved");
            assert!(near(y(&w0[i]), y(&w1[i]), 1e-12), "{n} tail moved");
            let x0 = bw_math::sub(mat4_transform_point(&w0[i], [1.0, 0.0, 0.0]), head_of(&w0[i]));
            let x1 = bw_math::sub(mat4_transform_point(&w1[i], [1.0, 0.0, 0.0]), head_of(&w1[i]));
            assert!(near(x1, bw_math::scale(x0, -1.0), 1e-12), "{n}: only the X axis flips");
            for s in [sk.bones[i].rest_local.s, sk.bones[i].bind_local.s] {
                assert!(s.iter().all(|&v| v > 0.0), "{n}: scale {s:?} must be positive");
            }
        }
        // The root: a proper Ry180, its scale the old one's magnitude (the
        // fit bakes the size into translations, so 1).
        let r = &sk.bones[0].rest_local;
        let s0 = before.bones[0].rest_local.s;
        assert!(s0[0] < 0.0, "the fit carried the mirror as a negative X scale: {s0:?}");
        assert_eq!(r.s, [-s0[0], s0[1], s0[2]], "root scale");
        assert!(bw_math::quat_angle(bw_math::quat_mul(bw_math::quat_conj([0.0, 1.0, 0.0, 0.0]), r.r)) < 1e-9, "root rest {:?} must be Ry180", r.r);

        // Clips: every world frame plays as before, turned by Mx on its right.
        let key = |n: &str, path: AnimPath, values: Vec<f32>| bw_ir::IrAnimChannel {
            target: AnimTarget::Bone { skeleton: before.id, bone_id: before.bones[idx(&before, n)].id },
            path,
            interpolation: Default::default(),
            times: vec![0.0, 1.0],
            values,
        };
        let r0 = |n: &str| {
            let q = before.bones[idx(&before, n)].rest_local.r;
            [q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]
        };
        let t0 = |n: &str| {
            let v = before.bones[idx(&before, n)].rest_local.t;
            [v[0] as f32, v[1] as f32, v[2] as f32]
        };
        let rk = |n: &str, axis: Vec3, deg: f64| key(n, AnimPath::Rotation, [r0(n), quat_key(axis, deg)].concat());
        let tk = |n: &str, d: [f32; 3]| {
            let a = t0(n);
            key(n, AnimPath::Translation, vec![a[0], a[1], a[2], a[0] + d[0], a[1] + d[1], a[2] + d[2]])
        };
        let rq = bw_math::quat_mul([0.0, 1.0, 0.0, 0.0], bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 0.4));
        let clip = IrAnimationClip {
            name: "c".into(),
            channels: vec![
                key("root", AnimPath::Rotation, [r0("root"), [rq[0] as f32, rq[1] as f32, rq[2] as f32, rq[3] as f32]].concat()),
                tk("root", [0.1, 0.05, -0.2]),
                rk("thigh_r", [1.0, 0.3, 0.0], -50.0),
                rk("shin_r", [1.0, 0.0, 0.0], 70.0),
                rk("foot_r", [0.2, 1.0, 0.4], 25.0),
                tk("toes_r", [0.02, -0.01, 0.03]),
            ],
        };
        let mut moved = clip.clone();
        unmirror_clip(&mut moved, &sk, &mask);
        let scene_of = |s: &IrSkeleton| IrScene { skeletons: vec![s.clone()], ..IrScene::default() };
        let (s0, s1) = (scene_of(&before), scene_of(&sk));
        let mx = [-1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        for tt in [0.0f32, 0.3, 1.0] {
            let a = crate::sample_clip(&s0, &clip, tt).pose.skeletons[0].world(&before);
            let b = crate::sample_clip(&s1, &moved, tt).pose.skeletons[0].world(&sk);
            for i in 0..sk.bones.len() {
                let want = mat4_mul(&a[i], &mx);
                let d = want.iter().zip(&b[i]).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
                assert!(d < 1e-5, "t={tt}: {} world differs by {d:.2e}", sk.bones[i].name);
            }
        }
        // Idempotent; a proper skeleton is left alone.
        let mut again = sk.clone();
        assert!(unmirror_frames(&mut again).iter().all(|&m| !m));
        assert_eq!(again.bones.iter().map(|b| b.rest_local).collect::<Vec<_>>(), sk.bones.iter().map(|b| b.rest_local).collect::<Vec<_>>());
        let mut plain = muscle_rig();
        assert!(unmirror_frames(&mut plain).iter().all(|&m| !m));
    }

    #[test]
    fn source_skin_surface_lays_the_source_body_onto_the_fitted_joints() {
        use bw_ir::Influence;
        // Source: root at 0, arm at y=1 (main child hand at y=2), a helper
        // leaf beside the chain at (0.1, 1).
        let src_sk = IrSkeleton {
            id: 4,
            name: "src".into(),
            bones: vec![
                bone(0, -1, "root", [0.0, 0.0, 0.0], 1.0),
                bone(1, 0, "arm", [0.0, 1.0, 0.0], 1.0),
                bone(2, 1, "helper", [0.1, 0.0, 0.0], 0.2),
                bone(3, 1, "hand", [0.0, 1.0, 0.0], 0.5),
                bone(4, 3, "finger", [0.0, 0.5, 0.0], 0.1),
            ],
            root_count: 1,
        };
        let heads = [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.1, 1.0, 0.0], [0.0, 2.0, 0.0], [0.0, 2.5, 0.0]];
        let ibm = |h: [f64; 3]| Trs { t: [-h[0], -h[1], -h[2]], r: bw_math::QUAT_IDENTITY, s: [1.0; 3] }.to_mat4();
        let one = |b: u32| vec![Influence { bone_index: b, weight: 1.0 }];
        let mut m = mesh(0, vec![[0.0, 0.5, 0.0], [0.0, 1.5, 0.0], [0.1, 1.5, 0.0], [0.0, 2.25, 0.0], [0.0, 1.5, 0.0], [0.0, 1.5, 0.1]], Some(4));
        let skin = m.skin.as_mut().unwrap();
        skin.inverse_bind_matrices = heads.iter().map(|&h| ibm(h)).collect();
        skin.influences_per_vertex = vec![one(0), one(1), one(2), one(3), vec![Influence { bone_index: 0, weight: 0.5 }, Influence { bone_index: 1, weight: 0.5 }], one(1)];
        m.indices = vec![0, 1, 2, 3, 4, 5];
        let mut src = IrScene::default();
        src.skeletons.push(src_sk.clone());
        src.meshes.push(m);
        // Fitted, scale 2: the arm turned to +X (T-pose), bones listed in
        // another order, and every world carrying an arbitrary rotation (the
        // frames must not matter, only the joints).
        let fitted = IrSkeleton {
            id: 4,
            name: "fit".into(),
            bones: vec![bone(0, -1, "root", [0.0; 3], 1.0), bone(3, 0, "hand", [0.0; 3], 1.0), bone(1, 0, "arm", [0.0; 3], 1.0), bone(2, 2, "helper", [0.0; 3], 1.0), bone(4, 1, "finger", [0.0; 3], 1.0)],
            root_count: 1,
        };
        let q = bw_math::quat_from_axis_angle([1.0, 0.0, 0.0], 0.65);
        let fw = |h: [f64; 3]| Trs { t: h, r: q, s: [1.0; 3] }.to_mat4();
        // root, hand, arm, helper, finger
        let world = vec![fw([5.0, 0.0, 0.0]), fw([7.0, 2.0, 0.0]), fw([5.0, 2.0, 0.0]), fw([5.0, 2.2, 0.0]), fw([8.0, 2.0, 0.0])];
        let s = source_skin_surface(&src, 0, &fitted, &world, 2.0, false).expect("skinned source");
        assert_eq!(s.bone_map, vec![Some(0), Some(2), Some(3), Some(1), Some(4)]);
        assert_eq!(s.indices, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(s.weights[4].len(), 2, "the author's weights ride along");
        let near = |a: [f32; 3], b: [f64; 3], what: &str| assert!((0..3).all(|k| (a[k] as f64 - b[k]).abs() < 1e-5), "{what}: {a:?} != {b:?}");
        near(s.positions[0], [5.0, 1.0, 0.0], "root keeps its direction, offsets scale x2");
        near(s.positions[1], [6.0, 2.0, 0.0], "arm turned from +Y to +X");
        near(s.positions[2], [6.0, 2.2, 0.0], "a leaf helper rides on its parent's turn");
        near(s.positions[3], [7.5, 2.0, 0.0], "hand: main child finger, turned to +X");
        near(s.positions[4], [5.5, 2.5, 0.0], "a shared vertex blends the bones' placements");
        near(s.positions[5], [6.0, 2.0, 0.2], "depth offsets turn with the arm");
        // Z-mirror: the same offsets with z negated.
        let s = source_skin_surface(&src, 0, &fitted, &world, 2.0, true).unwrap();
        near(s.positions[5], [6.0, 2.0, -0.2], "mirrored depth");
        near(s.positions[1], [6.0, 2.0, 0.0], "on-axis points unchanged by the mirror");
        // No skinned source mesh: nothing to transfer.
        src.meshes[0].skin = None;
        assert!(source_skin_surface(&src, 0, &fitted, &world, 2.0, false).is_none());
    }

    #[test]
    fn source_deform_skeleton_follows_the_source_skin() {
        use bw_ir::Influence;
        let rig = muscle_rig();
        let n = rig.bones.len();
        let mut src = IrScene::default();
        src.skeletons.push(rig.clone());
        // No skin: nothing is known, every flag stays.
        let (sk, marked) = source_deform_skeleton(&src, 0);
        assert!(marked.is_empty() && sk.bones.iter().all(|b| b.deform));
        // Skin on every bone but 0 (root) and 2; bone 3 only at weight 0
        // (does not count); bone 4 already non-deforming stays so, unreported.
        src.skeletons[0].bones[4].deform = false;
        let mut m = mesh(0, vec![[0.0; 3]; n], Some(rig.id));
        let w = &mut m.skin.as_mut().unwrap().influences_per_vertex;
        for (v, iv) in w.iter_mut().enumerate() {
            *iv = if v == 0 || v == 2 { vec![Influence { bone_index: 1, weight: 1.0 }] } else { vec![Influence { bone_index: v as u32, weight: 1.0 }] };
        }
        w[3] = vec![Influence { bone_index: 3, weight: 0.0 }, Influence { bone_index: 1, weight: 1.0 }];
        // A skin of another skeleton names bone 2: it must not count.
        let mut other = mesh(1, vec![[0.0; 3]], Some(rig.id + 1));
        other.skin.as_mut().unwrap().influences_per_vertex = vec![vec![Influence { bone_index: 2, weight: 1.0 }]];
        src.meshes = vec![m, other];
        let (sk, marked) = source_deform_skeleton(&src, 0);
        let names = |is: &[usize]| is.iter().map(|&i| rig.bones[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(marked, names(&[0, 2, 3]), "unweighted bones, in bone order");
        let off: Vec<usize> = (0..n).filter(|&i| !sk.bones[i].deform).collect();
        assert_eq!(off, vec![0, 2, 3, 4]);
        assert!(src.skeletons[0].bones[0].deform, "the source scene is not modified");
        // The fit keeps the flag (auto_weights reads it).
        let t = fit_skeleton(&sk, &TransplantOptions { mesh_bounds: ([-0.5, 0.0, -0.2], [0.5, 1.8, 0.2]), ..Default::default() }).unwrap();
        assert_eq!((0..n).filter(|&i| !t.skeleton.bones[i].deform).collect::<Vec<_>>(), off);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)] // one rig section per line reads best
    fn prune_rig_refs_clears_everything_that_named_the_old_bones() {
        use bw_ir::{BoneKey, ConstraintKind, IrConstraint, IrRig, Target};
        let (old, other) = (7u32, 9u32);
        let k = |s, b| BoneKey { skeleton: s, bone: b };
        let tb = |s, b| Target::Bone { skeleton: s, bone: b };
        let con = |id, name: &str, owner, kind| IrConstraint { id, name: name.into(), owner, enabled: true, influence: 1.0, kind, properties: Default::default() };
        let mut rig = IrRig::default();
        rig.rigid = vec![
            bw_ir::IrRigidAttachment { mesh: 1, island: None, skeleton: old, bone_id: 3 },
            bw_ir::IrRigidAttachment { mesh: 2, island: Some(0), skeleton: old, bone_id: 4 },
            bw_ir::IrRigidAttachment { mesh: 3, island: None, skeleton: other, bone_id: 3 },
        ];
        rig.constraints = vec![
            con(1, "forearm.L_two_bone_ik", k(old, 5), ConstraintKind::TwoBoneIk { target: tb(old, 6), pole: None }),
            con(2, "prop_follow", k(other, 1), ConstraintKind::CopyTransform { source: tb(old, 2), location: true, rotation: true, scale: false }),
            con(3, "prop_aim", k(other, 1), ConstraintKind::CopyTransform { source: tb(other, 2), location: true, rotation: true, scale: false }),
        ];
        rig.ik_fk = vec![bw_ir::IrIkFk { upper: k(old, 4), lower: k(old, 5), blend: 1.0 }, bw_ir::IrIkFk { upper: k(other, 4), lower: k(other, 5), blend: 0.5 }];
        rig.stretch = vec![bw_ir::IrStretch { upper: k(old, 4), lower: k(old, 5), max: 2.0, squash: true }];
        rig.pose_drivers = vec![bw_ir::IrPoseDriver { id: 1, name: "shoulder_fix".into(), bone: k(old, 4), enabled: true, mode: Default::default(), radius: None, poses: Vec::new() }];
        let lp = |s, b| bw_ir::LibraryBonePose { skeleton: s, bone: b, pose: Trs::IDENTITY };
        rig.pose_library = vec![
            bw_ir::IrLibraryPose { id: 1, name: "mixed".into(), bones: vec![lp(old, 1), lp(other, 1)] },
            bw_ir::IrLibraryPose { id: 2, name: "old_only".into(), bones: vec![lp(old, 1)] },
        ];
        let mut x = bw_ir::IrExpression::new(1, "jaw_open");
        x.morphs.push(bw_ir::MorphBinding { mesh: 0, shape: "jawOpen".into(), weight: 1.0 });
        x.bones.push(bw_ir::BonePoseOffset { skeleton: old, bone: 8, offset: Trs::IDENTITY });
        rig.expressions = vec![x];
        rig.selection_sets = vec![bw_ir::SelectionSet { name: "arms".into(), bones: vec![k(old, 4), k(other, 4)] }];

        // Bone 3 of the old rig has a counterpart (id 30) in the new one.
        let notes = prune_rig_refs(&mut rig, old, &|b| (b == 3).then_some(30));
        assert_eq!(rig.rigid.len(), 2);
        assert_eq!((rig.rigid[0].mesh, rig.rigid[0].skeleton, rig.rigid[0].bone_id), (1, old, 30), "moved to the same role");
        assert_eq!((rig.rigid[1].mesh, rig.rigid[1].bone_id), (3, 3), "another skeleton's attachment is untouched");
        assert_eq!(rig.constraints.iter().map(|c| c.id).collect::<Vec<_>>(), vec![3], "owner or target on an old bone: removed");
        assert_eq!(rig.ik_fk.len(), 1);
        assert_eq!(rig.ik_fk[0].upper.skeleton, other);
        assert!(rig.stretch.is_empty() && rig.pose_drivers.is_empty());
        assert_eq!(rig.pose_library.len(), 1);
        assert_eq!(rig.pose_library[0].bones, vec![lp(other, 1)]);
        assert!(rig.expressions[0].bones.is_empty());
        assert_eq!(rig.expressions[0].morphs.len(), 1, "morphs of an expression stay");
        assert_eq!(rig.selection_sets[0].bones, vec![k(other, 4)]);
        let text = notes.join("\n");
        for want in ["forearm.L_two_bone_ik", "prop_follow", "mesh 2", "IK/FK", "stretch", "shoulder_fix", "old_only", "jaw_open", "arms", "moved"] {
            assert!(text.contains(want), "{want} missing from {text}");
        }
        assert!(!text.contains("prop_aim"));
        // A second pass (the moved attachment maps to itself) removes nothing.
        let again = prune_rig_refs(&mut rig, old, &|b| Some(b));
        assert!(again.iter().all(|n| !n.contains("removed")), "{again:?}");
        assert_eq!(rig.rigid.len(), 2);
    }

    #[test]
    fn align_bone_axes_skips_non_uniformly_scaled_bones() {
        let mut sk = hanging_arms_source();
        let i = idx(&sk, "forearm_l");
        sk.bones[i].rest_local.s = [-1.0, 1.0, 1.0];
        sk.bones[i].bind_local.s = [-1.0, 1.0, 1.0];
        let before = world_heads(&sk);
        let fix = align_bone_axes(&mut sk);
        assert_eq!(fix[i], bw_math::QUAT_IDENTITY, "a mirrored bone keeps its frame");
        for (a, b) in before.iter().zip(&world_heads(&sk)) {
            assert!(near(*a, *b, 1e-12));
        }
    }

    /// Ribs and the sternum keep the frames `add_ribcage` gave them: a rib
    /// chain pointing out and forward and a sternum pointing down must not be
    /// re-aimed up the spine / at a child, nor change length. A plain leaf
    /// added the same way is still aimed (the rule is by ribcage bone only).
    #[test]
    fn align_bone_axes_keeps_ribcage_frames() {
        let mut sk = hanging_arms_source();
        let sp = idx(&sk, "spine_03") as i32;
        let mut id = sk.bones.iter().map(|b| b.id).max().unwrap() + 1;
        let mut add = |sk: &mut IrSkeleton, parent: i32, name: &str, t: Vec3, axis: Vec3, ang: f64, len: f64| {
            let r = bw_math::quat_from_axis_angle(axis, ang);
            sk.bones.push(IrBone::new(id, parent, name, Trs { t, r, s: [1.0; 3] }, len));
            id += 1;
            sk.bones.len() - 1
        };
        // Sternum: +Y turned to point down and a little forward.
        let st = add(&mut sk, sp, "sternum", [0.0, 0.05, 0.1], [1.0, 0.0, 0.0], 2.8, 0.15);
        // A two-segment rib: out to the side, then forward.
        let r1 = add(&mut sk, sp, "rib_01_l", [0.02, 0.0, -0.02], [0.0, 0.0, 1.0], -1.4, 0.1);
        let r2 = add(&mut sk, r1 as i32, "rib_01_mid_l", [0.0, 0.1, 0.0], [1.0, 0.0, 0.0], 1.2, 0.08);
        let plain = add(&mut sk, sp, "ornament_l", [0.03, 0.0, 0.05], [0.0, 0.0, 1.0], -1.4, 0.1);
        sk.recount_roots();
        let before = sk.world_rest_matrices();
        let lens: Vec<f64> = sk.bones.iter().map(|b| b.length).collect();
        let fix = align_bone_axes(&mut sk);
        let after = sk.world_rest_matrices();
        for (i, name) in [(st, "sternum"), (r1, "rib_01_l"), (r2, "rib_01_mid_l")] {
            assert_eq!(fix[i], bw_math::QUAT_IDENTITY, "{name} keeps its frame");
            assert!(bw_math::mat4_max_abs_diff(&before[i], &after[i]) < 1e-12, "{name} world frame changed");
            assert_eq!(sk.bones[i].length, lens[i], "{name} keeps its length");
        }
        // The sternum still points down, the rib out to +x.
        let y = |m: &Mat4| bw_math::normalize([m[4], m[5], m[6]]).unwrap();
        assert!(y(&after[st])[1] < -0.9, "sternum +Y {:?}", y(&after[st]));
        assert!(y(&after[r1])[0] > 0.9, "rib +Y {:?}", y(&after[r1]));
        assert_ne!(fix[plain], bw_math::QUAT_IDENTITY, "a plain leaf is still aimed along its chain");
        for (i, (a, b)) in before.iter().zip(&after).enumerate() {
            assert!(near(head_of(a), head_of(b), 1e-12), "{} moved", sk.bones[i].name);
        }
    }

    #[test]
    fn cap_helper_lengths_stops_muscles_short_of_the_joint() {
        let mut sk = hanging_arms_source();
        align_bone_axes(&mut sk);
        let (bi, ui) = (idx(&sk, "biceps_l"), idx(&sk, "upper_arm_l"));
        sk.bones[bi].length = 0.5; // reaches far past the elbow
        let fi = idx(&sk, "middle_01_l");
        let finger_len = sk.bones[fi].length;
        let n = cap_helper_lengths(&mut sk, 0.1);
        assert!(n >= 1, "the biceps must be capped");
        let w = sk.world_rest_matrices();
        let elbow = head_of(&w[idx(&sk, "forearm_l")]);
        let shoulder = head_of(&w[ui]);
        let tail = mat4_transform_point(&w[bi], [0.0, sk.bones[bi].length, 0.0]);
        let d = bw_math::normalize(bw_math::sub(elbow, shoulder)).unwrap();
        let reach = bw_math::dot(bw_math::sub(tail, shoulder), d);
        let span = sk.bones[ui].length;
        assert!((reach - 0.9 * span).abs() < 1e-6, "biceps tail reaches {reach:.4} along the arm, want 90% of {span:.4}");
        assert_eq!(sk.bones[fi].length, finger_len, "non-helper bones are untouched");
        // Already short: nothing to do.
        assert_eq!(cap_helper_lengths(&mut sk, 0.1), 0);
    }

    #[test]
    fn centre_limb_joints_moves_joints_into_an_offset_arm() {
        // Her kind of mesh: the arm tube runs 5 cm below and 8 cm in front of
        // where the auto-rig put the joints, next to a torso block.
        let (ay, az, r) = (1.40f64, -0.08f64, 0.04f64);
        let mut pos: Vec<[f32; 3]> = Vec::new();
        let mut x = 0.15;
        while x <= 0.76 {
            for k in 0..24 {
                let a = k as f64 / 24.0 * std::f64::consts::TAU;
                pos.push([x as f32, (ay + r * a.cos()) as f32, (az + r * a.sin()) as f32]);
            }
            x += 0.002;
        }
        for y in (100..160).map(|v| v as f64 / 100.0) {
            for z in (-15..10).map(|v| v as f64 / 100.0) {
                for x in [0.02, 0.08, 0.14] {
                    pos.push([x as f32, y as f32, z as f32]);
                }
            }
        }
        let mut joints: std::collections::BTreeMap<String, (Vec3, String)> = Default::default();
        joints.insert("leftUpperArm".into(), ([0.2, 1.45, 0.0], "upperarm.L".into()));
        joints.insert("leftLowerArm".into(), ([0.45, 1.45, 0.0], "forearm.L".into()));
        joints.insert("leftHand".into(), ([0.7, 1.45, 0.0], "hand.L".into()));
        joints.insert("head".into(), ([0.0, 1.7, 0.0], "head_01".into()));
        let moved = centre_limb_joints(&mut joints, &pos);
        for (n, x) in [("leftUpperArm", 0.2), ("leftLowerArm", 0.45), ("leftHand", 0.7)] {
            let p = joints[n].0;
            assert!((p[1] - ay).abs() < 0.004 && (p[2] - az).abs() < 0.004, "{n} at {p:?} must sit on the tube axis (y {ay}, z {az})");
            assert!((p[0] - x).abs() < 0.01, "{n} keeps its place along the arm: x {}", p[0]);
        }
        assert_eq!(joints["head"].0, [0.0, 1.7, 0.0], "non-limb joints are not touched");
        assert_eq!(joints["leftLowerArm"].1, "forearm.L", "the guide bone name is kept");
        assert_eq!(moved.len(), 3, "{moved:?}");
        assert!(moved.iter().all(|(_, d)| (0.05..0.15).contains(d)), "{moved:?}");
        // No mesh, no move.
        let mut j2 = joints.clone();
        assert!(centre_limb_joints(&mut j2, &[]).is_empty());
        assert_eq!(j2, joints);
    }

    #[test]
    fn fit_keeps_every_sided_bone_on_its_side() {
        // +Z source flipped onto -Z: the mirror must not swap any side.
        let t = fit_skeleton(&hanging_arms_source(), &TransplantOptions { mesh_bounds: ([-0.75, 0.0, -0.2], [0.75, 1.8, 0.1]), ..Default::default() }).unwrap();
        let h = world_heads(&t.skeleton);
        let mut checked = 0;
        for (b, p) in t.skeleton.bones.iter().zip(&h) {
            if let Some(s) = side_of(&b.name) {
                assert!(p[0] * s > 0.0, "{} at x {:.3} is on the wrong side", b.name, p[0]);
                checked += 1;
            }
        }
        assert!(checked >= 20, "checked {checked}");
    }
}