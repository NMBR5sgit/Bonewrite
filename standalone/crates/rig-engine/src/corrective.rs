//! Corrective blend shapes (ADR-0078 slice 2): turn a wanted posed-space
//! shape into bind-space blend shape deltas, so LBS plus the shape at
//! weight 1 reproduces it in that pose. Stateless and deterministic.
//!
//! LBS is affine in the (morphed) bind position: `posed = M_v (p + d)`,
//! with `M_v = Σ w_b · palette_b`. A posed-space error `e` is therefore
//! removed by the bind-space delta `d = L_v⁻¹ e`, `L_v` the linear part of
//! `M_v`. Vertices whose `L_v` is singular (all weights on zero-scale
//! bones) get no delta.

use crate::{Deformed, ScenePose, SkinCache, SkinMethod, deform_mesh_with};
use bw_ir::IrScene;
use std::collections::HashMap;

/// Deltas smaller than this (scene units) are written as zero.
pub const MIN_DELTA: f32 = 1e-6;
/// Taubin smoothing factors (shrink, then inflate): the pair removes
/// noise without shrinking the shape (Taubin 1995).
pub const TAUBIN_LAMBDA: f32 = 0.5;
pub const TAUBIN_MU: f32 = -0.53;
/// Default number of smoothing passes for the automatic corrective.
pub const DEFAULT_SMOOTHING: usize = 4;

/// Why a corrective could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorrectiveError {
    NoMesh,
    NotSkinned,
    /// The target has a different vertex count from the mesh.
    TargetSize { mesh: usize, target: usize },
}

impl std::fmt::Display for CorrectiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMesh => write!(f, "the mesh does not exist"),
            Self::NotSkinned => write!(f, "the mesh is not skinned: a corrective shape fixes skinning, so it needs a skinned mesh"),
            Self::TargetSize { mesh, target } => write!(f, "the target has {target} vertices, the mesh {mesh}"),
        }
    }
}

/// Bind-space deltas that turn the LBS deformation of mesh `mesh_index`
/// at `pose` (with morph weights `weights`) into `target` (skeleton space,
/// one point per vertex).
pub fn bind_deltas(scene: &IrScene, mesh_index: usize, pose: &ScenePose, weights: Option<&[f32]>, target: &[[f32; 3]]) -> Result<Vec<[f32; 3]>, CorrectiveError> {
    let mesh = scene.meshes.get(mesh_index).ok_or(CorrectiveError::NoMesh)?;
    if target.len() != mesh.positions.len() {
        return Err(CorrectiveError::TargetSize { mesh: mesh.positions.len(), target: target.len() });
    }
    let (cache, pal) = skin_of(scene, mesh_index, pose)?;
    let mut out = Deformed::default();
    deform_mesh_with(scene, mesh_index, pose, weights, Some(&cache), SkinMethod::Linear, &mut out);
    let deltas = (0..target.len())
        .map(|v| {
            let e = [0, 1, 2].map(|k| f64::from(target[v][k]) - f64::from(out.positions[v][k]));
            let d = linear_part(&cache, &pal, v).and_then(|l| solve3(l, e)).unwrap_or([0.0; 3]);
            let d = d.map(|x| x as f32);
            if d.iter().all(|x| x.abs() < MIN_DELTA) { [0.0; 3] } else { d }
        })
        .collect();
    Ok(deltas)
}

/// The automatic corrective: the volume-keeping dual-quaternion result
/// minus the LBS result (where LBS collapses at bent and twisted joints),
/// smoothed with `smoothing` Taubin passes over the mesh's welded
/// connectivity, as bind-space deltas.
pub fn automatic_corrective(scene: &IrScene, mesh_index: usize, pose: &ScenePose, weights: Option<&[f32]>, smoothing: usize) -> Result<Vec<[f32; 3]>, CorrectiveError> {
    let mesh = scene.meshes.get(mesh_index).ok_or(CorrectiveError::NoMesh)?;
    let (cache, _) = skin_of(scene, mesh_index, pose)?;
    let (mut lbs, mut dqs) = (Deformed::default(), Deformed::default());
    deform_mesh_with(scene, mesh_index, pose, weights, Some(&cache), SkinMethod::Linear, &mut lbs);
    deform_mesh_with(scene, mesh_index, pose, weights, Some(&cache), SkinMethod::DualQuaternion, &mut dqs);
    let mut diff: Vec<[f32; 3]> = lbs.positions.iter().zip(&dqs.positions).map(|(a, b)| [b[0] - a[0], b[1] - a[1], b[2] - a[2]]).collect();
    taubin(&mut diff, &mesh.positions, &mesh.indices, smoothing);
    let target: Vec<[f32; 3]> = lbs.positions.iter().zip(&diff).map(|(p, d)| [p[0] + d[0], p[1] + d[1], p[2] + d[2]]).collect();
    bind_deltas(scene, mesh_index, pose, weights, &target)
}

/// A posed (skeleton-space) displacement at vertex `v` as the bind-space
/// delta change that produces it under LBS (Grab drags in the posed view).
/// `None` when the mesh is not skinned or the vertex's blend is singular.
pub fn posed_to_bind(scene: &IrScene, mesh_index: usize, pose: &ScenePose, v: usize, vec: [f64; 3]) -> Option<[f64; 3]> {
    let (cache, pal) = skin_of(scene, mesh_index, pose).ok()?;
    if v >= scene.meshes[mesh_index].positions.len() {
        return None;
    }
    linear_part(&cache, &pal, v).and_then(|l| solve3(l, vec))
}

fn skin_of(scene: &IrScene, mesh_index: usize, pose: &ScenePose) -> Result<(SkinCache, crate::Palette), CorrectiveError> {
    let mesh = scene.meshes.get(mesh_index).ok_or(CorrectiveError::NoMesh)?;
    let skin = mesh.skin.as_ref().ok_or(CorrectiveError::NotSkinned)?;
    let s = scene.skeletons.iter().position(|k| k.id == skin.skeleton).ok_or(CorrectiveError::NotSkinned)?;
    let sk = &scene.skeletons[s];
    let world = pose.skeletons.get(s).map_or_else(|| crate::Pose::rest(sk).world(sk), |p| p.world(sk));
    Ok((SkinCache::new(skin, mesh.positions.len(), sk.bones.len()), crate::palette(sk, &world, &skin.inverse_bind_matrices)))
}

/// Row-major 3×3 linear part of vertex `v`'s blended skinning matrix.
fn linear_part(cache: &SkinCache, pal: &[[f32; 16]], v: usize) -> Option<[[f64; 3]; 3]> {
    let mut l = [[0.0f64; 3]; 3];
    let mut any = false;
    for (b, w) in cache.influences(v) {
        let p = pal.get(b as usize)?;
        any = true;
        for (r, row) in l.iter_mut().enumerate() {
            for (c, x) in row.iter_mut().enumerate() {
                *x += f64::from(w) * f64::from(p[c * 4 + r]);
            }
        }
    }
    // Unweighted vertices do not move with the skeleton: identity.
    Some(if any { l } else { [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] })
}

/// Solve `l x = e` by Cramer's rule; `None` when `l` is (near) singular.
fn solve3(l: [[f64; 3]; 3], e: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: [[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let d = det(l);
    let scale = l.iter().flatten().fold(0.0f64, |a, x| a.max(x.abs()));
    if !d.is_finite() || d.abs() <= 1e-12 * scale.powi(3).max(1e-300) {
        return None;
    }
    Some([0, 1, 2].map(|c| {
        let mut m = l;
        for r in 0..3 {
            m[r][c] = e[r];
        }
        det(m) / d
    }))
}

/// Taubin-smooth a per-vertex field over the mesh's triangles, welding
/// vertices with bit-identical positions so UV and normal seams stay
/// closed.
pub fn taubin(field: &mut [[f32; 3]], positions: &[[f32; 3]], indices: &[u32], passes: usize) {
    if passes == 0 || field.len() != positions.len() {
        return;
    }
    let mut ids: HashMap<[u32; 3], usize> = HashMap::new();
    let weld: Vec<usize> = positions.iter().map(|p| {
        let n = ids.len();
        *ids.entry(p.map(f32::to_bits)).or_insert(n)
    }).collect();
    let n = ids.len();
    let mut nb: Vec<Vec<usize>> = vec![Vec::new(); n];
    for t in indices.as_chunks::<3>().0 {
        let w = [0, 1, 2].map(|k| t[k] as usize).map(|v| weld.get(v).copied());
        let [Some(a), Some(b), Some(c)] = w else { continue };
        for (x, y) in [(a, b), (b, c), (c, a)] {
            if x != y {
                nb[x].push(y);
                nb[y].push(x);
            }
        }
    }
    for l in &mut nb {
        l.sort_unstable();
        l.dedup();
    }
    // Welded field: mean of the members (they normally agree).
    let mut f = vec![[0.0f64; 3]; n];
    let mut count = vec![0u32; n];
    for (v, &w) in weld.iter().enumerate() {
        for k in 0..3 {
            f[w][k] += f64::from(field[v][k]);
        }
        count[w] += 1;
    }
    for (x, &c) in f.iter_mut().zip(&count) {
        *x = x.map(|v| v / f64::from(c.max(1)));
    }
    for i in 0..passes * 2 {
        let factor = f64::from(if i % 2 == 0 { TAUBIN_LAMBDA } else { TAUBIN_MU });
        let prev = f.clone();
        for (w, l) in nb.iter().enumerate() {
            if l.is_empty() {
                continue;
            }
            let mut mean = [0.0f64; 3];
            for &o in l {
                for k in 0..3 {
                    mean[k] += prev[o][k];
                }
            }
            for k in 0..3 {
                f[w][k] = prev[w][k] + factor * (mean[k] / l.len() as f64 - prev[w][k]);
            }
        }
    }
    for (v, &w) in weld.iter().enumerate() {
        field[v] = f[w].map(|x| x as f32);
    }
}
