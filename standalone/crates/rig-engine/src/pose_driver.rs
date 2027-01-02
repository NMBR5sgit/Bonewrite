//! Pose-space correctives (ADR-0078): a pose driver reads one bone's local
//! rotation and sets blend shape weights, interpolating between its poses
//! with Gaussian radial basis functions on the rotation angle.
//!
//! Stateless, like the rest of this crate: each evaluation solves the
//! driver's small system again (at most [`MAX_DRIVER_POSES`] + 1 unknowns,
//! LU with partial pivoting, fixed order, so results are bit-identical).

use crate::ScenePose;
use bw_ir::{IrPoseDriver, IrScene, MAX_DRIVER_POSES, PoseDriverMode};
use bw_math::{QUAT_IDENTITY, Quat, quat_conj, quat_mul, quat_normalize, quat_swing_twist};

/// Added to the kernel matrix diagonal so coincident poses stay solvable.
pub const REGULARISATION: f64 = 1e-6;
/// Radius used when every pose is the rest pose.
pub const FALLBACK_RADIUS: f64 = 1.0;

/// Angle in radians between two unit rotations, in [0, π].
pub fn rotation_distance(a: Quat, b: Quat) -> f64 {
    let d: f64 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
    2.0 * d.abs().min(1.0).acos()
}

/// `rest⁻¹ × local`, normalised: the rotation a [`bw_ir::DriverPose`] stores.
pub fn relative_rotation(rest: Quat, local: Quat) -> Quat {
    quat_normalize(quat_mul(quat_conj(rest), local)).unwrap_or(QUAT_IDENTITY)
}

/// What `mode` compares of `q`: all of it, or its swing (twist about the
/// bone's local +Y removed).
pub fn driver_space(mode: PoseDriverMode, q: Quat) -> Quat {
    match mode {
        PoseDriverMode::Rotation => q,
        PoseDriverMode::Swing => quat_normalize(quat_swing_twist(q, [0.0, 1.0, 0.0]).0).unwrap_or(q),
    }
}

/// A driver ready to evaluate: resolved outputs and the RBF coefficients.
#[derive(Debug, Clone, PartialEq)]
pub struct SolvedDriver {
    /// (skeleton index, bone index) of the read bone.
    pub bone: (usize, usize),
    pub mode: PoseDriverMode,
    pub radius: f64,
    /// Kernel centres: the rest pose, then each pose, in driver space.
    pub centres: Vec<Quat>,
    /// (mesh index, shape index) of each output, sorted, no duplicates.
    pub outputs: Vec<(usize, usize)>,
    /// (skeleton index, bone index) and full scale of each scaled bone
    /// (ADR-0090), sorted, no duplicates; their columns follow `outputs`.
    pub bones: Vec<((usize, usize), [f64; 3])>,
    /// `coefficients[centre][output]`: shape outputs, then bones.
    pub coefficients: Vec<Vec<f64>>,
}

fn kernel(d: f64, r: f64) -> f64 {
    (-(d / r) * (d / r)).exp()
}

/// Solve `a x = b` for every column of `b` (rows of `b` are equations).
/// LU with partial pivoting; `None` when singular.
fn solve_dense(mut a: Vec<Vec<f64>>, mut b: Vec<Vec<f64>>) -> Option<Vec<Vec<f64>>> {
    let n = a.len();
    for k in 0..n {
        let p = (k..n).max_by(|&i, &j| a[i][k].abs().total_cmp(&a[j][k].abs()))?;
        if a[p][k].abs() < 1e-12 {
            return None;
        }
        a.swap(k, p);
        b.swap(k, p);
        let pivot = a[k].clone();
        for i in k + 1..n {
            let f = a[i][k] / pivot[k];
            if f == 0.0 {
                continue;
            }
            for (x, y) in a[i][k..n].iter_mut().zip(&pivot[k..n]) {
                *x -= f * y;
            }
            for j in 0..b[i].len() {
                b[i][j] -= f * b[k][j];
            }
        }
    }
    for k in (0..n).rev() {
        for j in 0..b[k].len() {
            let mut s = b[k][j];
            for i in k + 1..n {
                s -= a[k][i] * b[i][j];
            }
            b[k][j] = s / a[k][k];
        }
    }
    b.iter().flatten().all(|v| v.is_finite()).then_some(b)
}

/// Resolve and solve `d`. `None` when it is disabled, its bone is missing,
/// it has no poses or outputs, holds too many poses, or does not solve.
pub fn solve_driver(scene: &IrScene, d: &IrPoseDriver) -> Option<SolvedDriver> {
    if !d.enabled || d.poses.is_empty() || d.poses.len() > MAX_DRIVER_POSES {
        return None;
    }
    let s = scene.skeletons.iter().position(|k| k.id == d.bone.skeleton)?;
    let b = scene.skeletons[s].index_of(d.bone.bone)?;
    let mut centres = vec![QUAT_IDENTITY];
    for p in &d.poses {
        let q = quat_normalize(p.rotation).filter(|q| q.iter().all(|v| v.is_finite()))?;
        centres.push(driver_space(d.mode, q));
    }
    let mut outputs: Vec<(usize, usize)> = Vec::new();
    let resolve = |m: &bw_ir::MorphBinding| {
        let mi = scene.meshes.iter().position(|x| x.id == m.mesh)?;
        let si = scene.meshes[mi].blend_shapes.iter().position(|x| x.name == m.shape)?;
        m.weight.is_finite().then_some((mi, si))
    };
    for p in &d.poses {
        outputs.extend(p.morphs.iter().filter_map(resolve));
    }
    outputs.sort_unstable();
    outputs.dedup();
    let resolve_bone = |b: &bw_ir::BoneScaleBinding| {
        let s = scene.skeletons.iter().position(|k| k.id == b.bone.skeleton)?;
        let i = scene.skeletons[s].index_of(b.bone.bone)?;
        (b.weight.is_finite() && b.scale.iter().all(|v| v.is_finite() && *v > 0.0)).then_some((s, i))
    };
    let mut bones: Vec<((usize, usize), [f64; 3])> = Vec::new();
    for b in d.poses.iter().flat_map(|p| &p.bones) {
        if let Some(key) = resolve_bone(b)
            && !bones.iter().any(|(k, _)| *k == key)
        {
            bones.push((key, b.scale));
        }
    }
    bones.sort_by_key(|(k, _)| *k);
    if outputs.is_empty() && bones.is_empty() {
        return None;
    }
    let n = centres.len();
    let radius = match d.radius {
        Some(r) if r.is_finite() && r > 0.0 => r,
        Some(_) => return None,
        None => {
            let (mut sum, mut count) = (0.0, 0usize);
            for i in 0..n {
                for j in i + 1..n {
                    sum += rotation_distance(centres[i], centres[j]);
                    count += 1;
                }
            }
            let mean = if count > 0 { sum / count as f64 } else { 0.0 };
            if mean > 1e-9 { mean } else { FALLBACK_RADIUS }
        }
    };
    let a: Vec<Vec<f64>> = (0..n).map(|i| (0..n).map(|j| kernel(rotation_distance(centres[i], centres[j]), radius) + if i == j { REGULARISATION } else { 0.0 }).collect()).collect();
    let mut y = vec![vec![0.0; outputs.len() + bones.len()]; n];
    for (pi, p) in d.poses.iter().enumerate() {
        for m in &p.morphs {
            if let Some(o) = resolve(m).and_then(|key| outputs.binary_search(&key).ok()) {
                y[pi + 1][o] += f64::from(m.weight);
            }
        }
        for bb in &p.bones {
            if let Some(o) = resolve_bone(bb).and_then(|key| bones.iter().position(|(k, _)| *k == key)) {
                y[pi + 1][outputs.len() + o] += f64::from(bb.weight);
            }
        }
    }
    let coefficients = solve_dense(a, y)?;
    Some(SolvedDriver { bone: (s, b), mode: d.mode, radius, centres, outputs, bones, coefficients })
}

impl SolvedDriver {
    /// Output weights (`outputs`, then `bones`, each clamped to 0..1) for
    /// the bone's current local rotation in `pose`.
    pub fn evaluate(&self, scene: &IrScene, pose: &ScenePose) -> Vec<f32> {
        let (s, b) = self.bone;
        let rest = scene.skeletons[s].bones[b].rest_local.r;
        let local = pose.skeletons.get(s).and_then(|p| p.locals.get(b)).map_or(rest, |l| l.r);
        let x = driver_space(self.mode, relative_rotation(rest, local));
        let phi: Vec<f64> = self.centres.iter().map(|c| kernel(rotation_distance(x, *c), self.radius)).collect();
        (0..self.outputs.len() + self.bones.len())
            .map(|o| {
                let v: f64 = phi.iter().zip(&self.coefficients).map(|(p, c)| p * c[o]).sum();
                if v.is_finite() { v.clamp(0.0, 1.0) as f32 } else { 0.0 }
            })
            .collect()
    }
}

/// Every enabled driver of `scene.rig` that resolves, in driver order.
pub fn solve_drivers(scene: &IrScene) -> Vec<SolvedDriver> {
    scene.rig.pose_drivers.iter().filter_map(|d| solve_driver(scene, d)).collect()
}

/// Per-mesh weights aligned with `blend_shapes`: `base` where it has a
/// value, else the shape's default weight.
pub fn full_weights(scene: &IrScene, base: Option<&[Vec<f32>]>) -> Vec<Vec<f32>> {
    scene
        .meshes
        .iter()
        .enumerate()
        .map(|(mi, m)| {
            let given = base.and_then(|b| b.get(mi));
            m.blend_shapes.iter().enumerate().map(|(si, s)| given.and_then(|g| g.get(si)).copied().unwrap_or(s.default_weight)).collect()
        })
        .collect()
}

/// Add every pose driver's output to `weights` (from [`full_weights`]) and
/// clamp each touched weight to 0..1. Returns how many drivers ran.
pub fn apply_pose_drivers(scene: &IrScene, pose: &ScenePose, weights: &mut [Vec<f32>]) -> usize {
    let drivers = solve_drivers(scene);
    for d in &drivers {
        for (&(mi, si), v) in d.outputs.iter().zip(d.evaluate(scene, pose)) {
            if let Some(w) = weights.get_mut(mi).and_then(|m| m.get_mut(si)) {
                *w = (*w + v).clamp(0.0, 1.0);
            }
        }
    }
    drivers.len()
}

/// Set the posed local scale of every bone a pose driver scales (ADR-0090):
/// its rest scale times `1 + Σ w × (scale − 1)` over the drivers, each `w`
/// read from `pose` before any bone is changed. Setting (not multiplying)
/// keeps this idempotent, so evaluating a pose twice does not scale twice.
/// Returns how many bones were set.
pub fn apply_driver_bones(scene: &IrScene, pose: &mut ScenePose) -> usize {
    if !scene.rig.pose_drivers.iter().any(|d| d.enabled && d.poses.iter().any(|p| !p.bones.is_empty())) {
        return 0;
    }
    let mut factor: Vec<((usize, usize), [f64; 3])> = Vec::new();
    for d in solve_drivers(scene).iter().filter(|d| !d.bones.is_empty()) {
        let w = d.evaluate(scene, pose);
        for ((key, scale), v) in d.bones.iter().zip(&w[d.outputs.len()..]) {
            let add = scale.map(|s| f64::from(*v) * (s - 1.0));
            match factor.iter_mut().find(|(k, _)| k == key) {
                Some((_, f)) => (0..3).for_each(|i| f[i] += add[i]),
                None => factor.push((*key, add.map(|a| 1.0 + a))),
            }
        }
    }
    let mut n = 0;
    for ((s, b), f) in factor {
        let rest = scene.skeletons[s].bones[b].rest_local.s;
        if let Some(l) = pose.skeletons.get_mut(s).and_then(|p| p.locals.get_mut(b)) {
            l.s = [0, 1, 2].map(|i| rest[i] * f[i].max(1e-6));
            n += 1;
        }
    }
    n
}

/// Meshes (indices) whose weights some enabled driver sets.
pub fn driven_meshes(scene: &IrScene) -> Vec<usize> {
    let mut m: Vec<usize> = solve_drivers(scene).iter().flat_map(|d| d.outputs.iter().map(|o| o.0)).collect();
    m.sort_unstable();
    m.dedup();
    m
}

#[cfg(test)]
#[path = "pose_driver_tests.rs"]
mod tests;
