//! Retarget quality checking (roadmap feature 18): score a retargeted clip
//! against the target rig *before* the retarget is committed.
//!
//! [`check_retarget_quality`] samples the retargeted clip at its key times
//! and reports, per target bone:
//!
//! * **BoneCountMismatch** — target bones with no source (and animated
//!   source bones whose motion reaches nothing), from the retarget report.
//! * **ChainLengthMismatch** — mapped bone pairs whose length ratio strays
//!   far from the median ratio of all mapped pairs, so the transferred
//!   motion amplitude is wrong.
//! * **JointLimitViolation** — the retargeted local rotation exceeds a
//!   target bone's joint limits (XYZ Euler relative to rest, like the
//!   `LimitRotation` constraint).
//! * **Clipping** — hand or foot bones whose tail passes through the
//!   torso volume (the sphere around the torso bones' heads).
//! * **FootSliding** — feet that move horizontally while in contact with
//!   the ground (the retarget report's target ground height).
//!
//! Everything is deterministic: fixed order, no hashing, no threads.

use crate::clip::sample_clip;
use crate::pose::Pose;
use crate::retarget::RetargetReport;
use bw_ir::{IrAnimationClip, IrScene, IrSkeleton};
use bw_math::{Mat4, Trs, Vec3, length, mat4_transform_point, quat_conj, quat_mul, quat_to_euler_xyz, sub};

/// At most this many sampled times per check (evenly spread when the clip
/// has more keys).
const MAX_SAMPLES: usize = 256;

/// The kind of a quality issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityCode {
    /// Target bones have no source, or animated source bones reach none.
    BoneCountMismatch,
    /// A mapped bone's length ratio strays from the median.
    ChainLengthMismatch,
    /// The retargeted rotation exceeds the bone's joint limits.
    JointLimitViolation,
    /// A hand or foot passes through the torso.
    Clipping,
    /// A foot slides while in contact with the ground.
    FootSliding,
}

impl QualityCode {
    pub fn id(self) -> &'static str {
        match self {
            Self::BoneCountMismatch => "bone_count",
            Self::ChainLengthMismatch => "chain_length",
            Self::JointLimitViolation => "joint_limit",
            Self::Clipping => "clipping",
            Self::FootSliding => "foot_sliding",
        }
    }
}

/// One quality issue with a plain-language fix suggestion.
#[derive(Debug, Clone, PartialEq)]
pub struct QualityIssue {
    pub code: QualityCode,
    /// The target bone's name; `""` for clip-wide issues.
    pub bone: String,
    pub message: String,
    pub suggestion: String,
}

/// The result of [`check_retarget_quality`].
#[derive(Debug, Clone, PartialEq)]
pub struct QualityReport {
    /// In check order: bone count, chain length, joint limits (bone
    /// order), clipping (bone order), foot sliding (bone order).
    pub issues: Vec<QualityIssue>,
    /// 1.0 = clean; each issue subtracts 0.15, floored at 0.0.
    pub score: f64,
}

fn has(name: &str, words: &[&str]) -> bool {
    let n = name.to_lowercase();
    words.iter().any(|w| n.contains(w))
}

const TORSO_WORDS: [&str; 8] = ["spine", "chest", "hips", "pelvis", "head", "neck", "torso", "waist"];
const HAND_WORDS: [&str; 3] = ["hand", "wrist", "finger"];
const FOOT_WORDS: [&str; 3] = ["foot", "toe", "ankle"];

/// A frame of the target skeleton: the sampled locals and their worlds.
struct Frame {
    locals: Vec<Trs>,
    worlds: Vec<Mat4>,
}

/// The sampled frames of the target skeleton at up to [`MAX_SAMPLES`] of
/// the clip's key times (evenly spread when there are more).
fn samples(target: &IrScene, clip: &IrAnimationClip, ti: usize) -> Vec<Frame> {
    let tsk = &target.skeletons[ti];
    let mut times: Vec<f32> = clip.channels.iter().flat_map(|c| c.times.iter().copied()).collect();
    times.sort_by(|a, b| a.total_cmp(b));
    times.dedup();
    if times.len() > MAX_SAMPLES {
        let step = times.len() as f64 / MAX_SAMPLES as f64;
        times = (0..MAX_SAMPLES).map(|i| times[(i as f64 * step) as usize]).collect();
    }
    if times.is_empty() {
        times = vec![0.0, clip.end_time()];
    }
    times
        .iter()
        .map(|&t| {
            let s = sample_clip(target, clip, t);
            let locals = s.pose.skeletons[ti].locals.clone();
            Frame { worlds: Pose { locals: locals.clone() }.world(tsk), locals }
        })
        .collect()
}

/// A bone's tail in world space (along the bone's local +Y).
fn tail(w: &Mat4, sk: &IrSkeleton, i: usize) -> Vec3 {
    mat4_transform_point(w, [0.0, sk.bones[i].length, 0.0])
}

fn head(w: &Mat4) -> Vec3 {
    [w[12], w[13], w[14]]
}

/// Score the retargeted clip `out` (on `target`'s skeleton
/// `report.target_skeleton`) against the source scene and the retarget
/// report. Neither scene is changed.
pub fn check_retarget_quality(source: &IrScene, target: &IrScene, out: &IrAnimationClip, report: &RetargetReport) -> QualityReport {
    let ti = report.target_skeleton.min(target.skeletons.len().saturating_sub(1));
    let tsk = &target.skeletons[ti];
    let ssk = &source.skeletons[report.source_skeleton.min(source.skeletons.len().saturating_sub(1))];
    let frames = samples(target, out, ti);
    let n = frames.len();
    let mut issues: Vec<QualityIssue> = Vec::new();

    // 1. Bone count mismatches, from the retarget report.
    if !report.unmapped_targets.is_empty() {
        issues.push(QualityIssue {
            code: QualityCode::BoneCountMismatch,
            bone: String::new(),
            message: format!("{} target bone(s) have no source and keep their rest pose: {}", report.unmapped_targets.len(), report.unmapped_targets.join(", ")),
            suggestion: "map them in the Bone map table, or accept that they stay still".into(),
        });
    }
    if !report.unmapped_animated_sources.is_empty() {
        issues.push(QualityIssue {
            code: QualityCode::BoneCountMismatch,
            bone: String::new(),
            message: format!(
                "the motion of {} animated source bone(s) reaches no target bone: {}",
                report.unmapped_animated_sources.len(),
                report.unmapped_animated_sources.join(", ")
            ),
            suggestion: "map those source bones to target bones in the Bone map table".into(),
        });
    }

    // 2. Chain length mismatches: the mapped pairs' length ratios vs their
    //    median (both lengths positive).
    let mut ratios: Vec<(usize, f64)> = Vec::new();
    for (ei, e) in report.map.entries.iter().enumerate() {
        let (Some(sb), tb) = (e.source_bone, e.target_bone) else { continue };
        let (Some(si), Some(ti)) = (ssk.index_of(sb), tsk.index_of(tb)) else { continue };
        let (sl, tl) = (ssk.bones[si].length, tsk.bones[ti].length);
        if sl > 1e-9 && tl > 1e-9 {
            ratios.push((ei, tl / sl));
        }
    }
    if ratios.len() >= 3 {
        let mut sorted: Vec<f64> = ratios.iter().map(|&(_, r)| r).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let mid = sorted.len() / 2;
        let median = if sorted.len() % 2 == 1 { sorted[mid] } else { (sorted[mid - 1] + sorted[mid]) / 2.0 };
        if median > 0.0 {
            for (ei, r) in &ratios {
                // Straying beyond a factor of 1/0.6 (~67%) either way.
                if *r < 0.6 * median || *r > median / 0.6 {
                    let e = &report.map.entries[*ei];
                    let pct = (r / median - 1.0).abs() * 100.0;
                    let dir = if *r < median { "shorter" } else { "longer" };
                    issues.push(QualityIssue {
                        code: QualityCode::ChainLengthMismatch,
                        bone: e.target_name.clone(),
                        message: format!(
                            "'{}' is {pct:.0}% {dir} than its source '{}' (length ratio {r:.2}, median {median:.2})",
                            e.target_name,
                            e.source_name.as_deref().unwrap_or("?")
                        ),
                        suggestion: "the transferred motion amplitude will be off; remap the bone, adjust its length or scale the clip".into(),
                    });
                }
            }
        }
    }

    // 3. Joint limit violations: the worst per-axis overshoot of the local
    //    rotation relative to rest, in XYZ Euler like LimitRotation.
    let axes = ["X", "Y", "Z"];
    for (i, b) in tsk.bones.iter().enumerate() {
        let Some(lim) = b.limits else { continue };
        let mut worst: Option<(usize, f64, f64)> = None; // (axis, overshoot, euler)
        for f in &frames {
            let e = quat_to_euler_xyz(quat_mul(quat_conj(b.rest_local.r), f.locals[i].r));
            for (a, &e) in e.iter().enumerate() {
                let over = (lim.lower - e).max(e - lim.upper).max(0.0);
                if over > 1e-4 && worst.is_none_or(|(_, w, _)| over > w) {
                    worst = Some((a, over, e));
                }
            }
        }
        if let Some((a, over, e)) = worst {
            issues.push(QualityIssue {
                code: QualityCode::JointLimitViolation,
                bone: b.name.clone(),
                message: format!(
                    "'{}' exceeds its {} joint limit by {:.0} degrees (rotation {:.0} degrees)",
                    b.name,
                    axes[a],
                    over.to_degrees(),
                    e.to_degrees()
                ),
                suggestion: "the transferred rotation overshoots the joint; check the pole vector or the map, or clamp with a LimitRotation constraint".into(),
            });
        }
    }

    // 4. Clipping: hand/foot tails inside the torso sphere.
    let torso: Vec<usize> = tsk.bones.iter().enumerate().filter(|(_, b)| has(&b.name, &TORSO_WORDS)).map(|(i, _)| i).collect();
    let torso: Vec<usize> = if torso.is_empty() { (0..tsk.bones.len()).collect() } else { torso };
    let center: Vec3 = {
        let pts: Vec<Vec3> = frames.iter().flat_map(|f| torso.iter().map(|&i| head(&f.worlds[i]))).collect();
        let sum: Vec3 = pts.iter().fold([0.0; 3], |acc, p| [acc[0] + p[0], acc[1] + p[1], acc[2] + p[2]]);
        let n = pts.len().max(1) as f64;
        [sum[0] / n, sum[1] / n, sum[2] / n]
    };
    let radius = frames
        .iter()
        .flat_map(|f| torso.iter().map(move |&i| length(sub(tail(&f.worlds[i], tsk, i), center)).max(length(sub(head(&f.worlds[i]), center)))))
        .fold(0.0f64, f64::max)
        + 0.05;
    for (i, b) in tsk.bones.iter().enumerate() {
        if !has(&b.name, &HAND_WORDS) && !has(&b.name, &FOOT_WORDS) {
            continue;
        }
        let inside = frames.iter().filter(|f| length(sub(tail(&f.worlds[i], tsk, i), center)) < radius * 0.75).count();
        if inside > 0 {
            issues.push(QualityIssue {
                code: QualityCode::Clipping,
                bone: b.name.clone(),
                message: format!("'{}' passes through the torso volume in {inside} of {n} frame(s)", b.name),
                suggestion: "the limb clips through the body; check the map, the pole vectors or the rest alignment".into(),
            });
        }
    }

    // 5. Foot sliding: horizontal travel while in contact with the ground.
    let ground = report.target_ground;
    for (i, b) in tsk.bones.iter().enumerate() {
        if !has(&b.name, &FOOT_WORDS) {
            continue;
        }
        let parent_len = usize::try_from(b.parent_index).ok().and_then(|p| tsk.bones.get(p)).map_or(b.length, |p| p.length);
        let reach = b.length + parent_len;
        let contact = ground + 0.3 * reach;
        let mut slide = 0.0;
        let mut contact_frames = 0;
        let mut prev: Option<Vec3> = None;
        for f in &frames {
            let t = tail(&f.worlds[i], tsk, i);
            if t[1] <= contact {
                contact_frames += 1;
                if let Some(p) = prev {
                    slide += ((t[0] - p[0]).powi(2) + (t[2] - p[2]).powi(2)).sqrt();
                }
                prev = Some(t);
            } else {
                prev = None;
            }
        }
        if contact_frames >= 2 && slide > 0.1 * reach {
            issues.push(QualityIssue {
                code: QualityCode::FootSliding,
                bone: b.name.clone(),
                message: format!("'{}' slides {:.3} scene units while in contact with the ground ({contact_frames} contact frame(s))", b.name, slide),
                suggestion: "enable foot locking to pin grounded feet".into(),
            });
        }
    }

    let score = (1.0 - 0.15 * issues.len() as f64).max(0.0);
    QualityReport { issues, score }
}