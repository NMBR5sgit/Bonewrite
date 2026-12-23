//! Morph targets and CPU linear-blend skinning.

use bw_ir::{IrBlendShape, IrSkeleton, IrSkinBinding};
use bw_math::{IDENTITY, Mat4, mat4_inverse, mat4_mul};

/// Skinning matrices `PoseWorld_b · IBM_b`, column-major f32.
pub type Palette = Vec<[f32; 16]>;

/// Build the palette for `sk` posed at `world`. When `ibms` does not have
/// one matrix per bone, they are derived from the bind pose, the same
/// fallback the exporters use.
pub fn palette(sk: &IrSkeleton, world: &[Mat4], ibms: &[Mat4]) -> Palette {
    let derived;
    let ibms = if ibms.len() == sk.bones.len() {
        ibms
    } else {
        derived = sk.world_bind_matrices().iter().map(|m| mat4_inverse(m).unwrap_or(IDENTITY)).collect::<Vec<_>>();
        &derived
    };
    world.iter().zip(ibms).map(|(w, ibm)| mat4_mul(w, ibm).map(|v| v as f32)).collect()
}

/// What the cache had to adjust while flattening the influences.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkinStats {
    pub vertices: usize,
    /// Vertices with no usable influence; they keep their bind position.
    pub unweighted: usize,
    /// Vertices whose weights did not sum to 1 (normalised for evaluation).
    pub renormalized: usize,
    /// Influences dropped: bone index out of range, or weight not finite or ≤ 0.
    pub invalid_influences: usize,
    pub max_influences: usize,
}

/// Influences flattened into CSR arrays with weights normalised, built once
/// per binding and reused for every frame.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SkinCache {
    offsets: Vec<u32>,
    bones: Vec<u32>,
    weights: Vec<f32>,
    pub stats: SkinStats,
}

const SUM_TOL: f32 = 1e-4;

impl SkinCache {
    pub fn new(skin: &IrSkinBinding, vertex_count: usize, bone_count: usize) -> Self {
        let mut c = Self { offsets: Vec::with_capacity(vertex_count + 1), ..Default::default() };
        c.stats.vertices = vertex_count;
        c.offsets.push(0);
        for v in 0..vertex_count {
            let start = c.bones.len();
            for i in skin.influences_per_vertex.get(v).map_or(&[][..], Vec::as_slice) {
                if (i.bone_index as usize) < bone_count && i.weight.is_finite() && i.weight > 0.0 {
                    c.bones.push(i.bone_index);
                    c.weights.push(i.weight);
                } else {
                    c.stats.invalid_influences += 1;
                }
            }
            let n = c.bones.len() - start;
            let sum: f32 = c.weights[start..].iter().sum();
            if n == 0 {
                c.stats.unweighted += 1;
            } else if (sum - 1.0).abs() > SUM_TOL {
                c.stats.renormalized += 1;
                c.weights[start..].iter_mut().for_each(|w| *w /= sum);
            }
            c.stats.max_influences = c.stats.max_influences.max(n);
            c.offsets.push(c.bones.len() as u32);
        }
        c
    }

    /// Skin `positions` and `normals` (normals may be empty) with `pal`.
    /// The normal is transformed by the blended matrix's linear part and
    /// renormalised: exact for rigid and uniformly scaled bones, an
    /// approximation under non-uniform scale.
    ///
    /// Large meshes are split over [`crate::par::default_threads`] workers in
    /// fixed contiguous vertex chunks; the output is bit-identical for any
    /// thread count (ADR-0040).
    pub fn deform(&self, pal: &[[f32; 16]], positions: &[[f32; 3]], normals: &[[f32; 3]], out_pos: &mut Vec<[f32; 3]>, out_nrm: &mut Vec<[f32; 3]>) {
        self.deform_threads(pal, positions, normals, out_pos, out_nrm, crate::par::default_threads());
    }

    /// [`SkinCache::deform`] on an explicit number of worker threads
    /// (1 = sequential on the calling thread).
    pub fn deform_threads(&self, pal: &[[f32; 16]], positions: &[[f32; 3]], normals: &[[f32; 3]], out_pos: &mut Vec<[f32; 3]>, out_nrm: &mut Vec<[f32; 3]>, threads: usize) {
        let n = positions.len().min(self.offsets.len().saturating_sub(1));
        out_pos.clear();
        out_pos.extend_from_slice(positions);
        out_nrm.clear();
        out_nrm.extend_from_slice(normals);
        let with_normals = normals.len() == positions.len();
        let nrm_out: &mut [[f32; 3]] = if with_normals { &mut out_nrm[..n] } else { &mut [] };
        crate::par::for_chunks(&mut out_pos[..n], nrm_out, threads, |start, op, on| {
            let end = start + op.len();
            let nrm_in: &[[f32; 3]] = if with_normals { &normals[start..end] } else { &[] };
            self.lbs_range(pal, &positions[start..end], nrm_in, start, op, on);
        });
    }

    /// LBS for vertices `start..start + out_pos.len()`; `positions` and
    /// `normals` are the matching slices (`normals` empty = no normals).
    fn lbs_range(&self, pal: &[[f32; 16]], positions: &[[f32; 3]], normals: &[[f32; 3]], start: usize, out_pos: &mut [[f32; 3]], out_nrm: &mut [[f32; 3]]) {
        for (i, (op, &[x, y, z])) in out_pos.iter_mut().zip(positions).enumerate() {
            let v = start + i;
            let (a, b) = (self.offsets[v] as usize, self.offsets[v + 1] as usize);
            if a == b {
                continue;
            }
            // Blend the 3×4 affine part: columns 0..3 linear, column 3 translation.
            let mut m = [0.0f32; 12];
            for k in a..b {
                let Some(p) = pal.get(self.bones[k] as usize) else { continue };
                let w = self.weights[k];
                for c in 0..4 {
                    m[c * 3] += w * p[c * 4];
                    m[c * 3 + 1] += w * p[c * 4 + 1];
                    m[c * 3 + 2] += w * p[c * 4 + 2];
                }
            }
            *op = [
                m[0] * x + m[3] * y + m[6] * z + m[9],
                m[1] * x + m[4] * y + m[7] * z + m[10],
                m[2] * x + m[5] * y + m[8] * z + m[11],
            ];
            if let (Some(&[x, y, z]), Some(on)) = (normals.get(i), out_nrm.get_mut(i)) {
                let t = [m[0] * x + m[3] * y + m[6] * z, m[1] * x + m[4] * y + m[7] * z, m[2] * x + m[5] * y + m[8] * z];
                let l = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
                if l > 1e-20 {
                    *on = [t[0] / l, t[1] / l, t[2] / l];
                }
            }
        }
    }

    /// Dual-quaternion skinning (Kavan et al. 2008) with the scale/shear
    /// extension: each palette matrix is split into a rigid part `R, t` and
    /// a stretch `P = R⁻¹·L` (`L` its linear part). The stretches are
    /// blended linearly and applied first, then the rigid parts are blended
    /// as dual quaternions, each aligned to the hemisphere of the vertex's
    /// strongest bone so antipodal rotations do not cancel. Preserves
    /// volume at twisting joints where LBS collapses (candy wrapper).
    /// Vertices with one influence give exactly the LBS result up to
    /// rounding. Deterministic: fixed order, f64 accumulation.
    /// Threaded like [`SkinCache::deform`]; bit-identical for any thread count.
    pub fn deform_dqs(&self, pal: &[[f32; 16]], positions: &[[f32; 3]], normals: &[[f32; 3]], out_pos: &mut Vec<[f32; 3]>, out_nrm: &mut Vec<[f32; 3]>) {
        self.deform_dqs_threads(pal, positions, normals, out_pos, out_nrm, crate::par::default_threads());
    }

    /// [`SkinCache::deform_dqs`] on an explicit number of worker threads
    /// (1 = sequential on the calling thread).
    pub fn deform_dqs_threads(&self, pal: &[[f32; 16]], positions: &[[f32; 3]], normals: &[[f32; 3]], out_pos: &mut Vec<[f32; 3]>, out_nrm: &mut Vec<[f32; 3]>, threads: usize) {
        let parts: Vec<DqBone> = pal.iter().map(DqBone::new).collect();
        let n = positions.len().min(self.offsets.len().saturating_sub(1));
        out_pos.clear();
        out_pos.extend_from_slice(positions);
        out_nrm.clear();
        out_nrm.extend_from_slice(normals);
        let with_normals = normals.len() == positions.len();
        let nrm_out: &mut [[f32; 3]] = if with_normals { &mut out_nrm[..n] } else { &mut [] };
        crate::par::for_chunks(&mut out_pos[..n], nrm_out, threads, |start, op, on| {
            let end = start + op.len();
            let nrm_in: &[[f32; 3]] = if with_normals { &normals[start..end] } else { &[] };
            self.dqs_range(&parts, &positions[start..end], nrm_in, start, op, on);
        });
    }

    /// DQS for vertices `start..start + out_pos.len()` (see `lbs_range`).
    fn dqs_range(&self, parts: &[DqBone], positions: &[[f32; 3]], normals: &[[f32; 3]], start: usize, out_pos: &mut [[f32; 3]], out_nrm: &mut [[f32; 3]]) {
        for (i, (op, pos)) in out_pos.iter_mut().zip(positions).enumerate() {
            let v = start + i;
            let (a, b) = (self.offsets[v] as usize, self.offsets[v + 1] as usize);
            if a == b {
                continue;
            }
            // Hemisphere of the strongest influence (ties: first listed).
            let mut pivot: Option<usize> = None;
            for k in a..b {
                if (self.bones[k] as usize) < parts.len() && pivot.is_none_or(|p| self.weights[k] > self.weights[p]) {
                    pivot = Some(k);
                }
            }
            let Some(pivot) = pivot else { continue };
            let pr = parts[self.bones[pivot] as usize].real;
            let (mut real, mut dual, mut stretch) = ([0.0f64; 4], [0.0f64; 4], [0.0f64; 9]);
            for k in a..b {
                let Some(p) = parts.get(self.bones[k] as usize) else { continue };
                let w = self.weights[k] as f64;
                let s = if p.real.iter().zip(&pr).map(|(x, y)| x * y).sum::<f64>() < 0.0 { -w } else { w };
                for i in 0..4 {
                    real[i] += s * p.real[i];
                    dual[i] += s * p.dual[i];
                }
                for (o, x) in stretch.iter_mut().zip(&p.stretch) {
                    *o += w * x;
                }
            }
            let len = real.iter().map(|x| x * x).sum::<f64>().sqrt();
            if len < 1e-20 {
                continue;
            }
            let r = real.map(|x| x / len);
            let d = dual.map(|x| x / len);
            // t = 2·(dual · conj(real)).xyz
            let t = {
                let q = bw_math::quat_mul(d, bw_math::quat_conj(r));
                [2.0 * q[0], 2.0 * q[1], 2.0 * q[2]]
            };
            let [x, y, z] = pos.map(|c| c as f64);
            let sp = mat3_mul_vec(&stretch, [x, y, z]);
            let rp = bw_math::quat_rotate(r, sp);
            *op = [(rp[0] + t[0]) as f32, (rp[1] + t[1]) as f32, (rp[2] + t[2]) as f32];
            if let (Some(nrm), Some(on)) = (normals.get(i), out_nrm.get_mut(i)) {
                let nv = nrm.map(|c| c as f64);
                let sn = match mat3_inverse(&stretch) {
                    Some(inv) => mat3_mul_vec(&mat3_transpose(&inv), nv),
                    None => nv,
                };
                let rn = bw_math::quat_rotate(r, sn);
                let l = (rn[0] * rn[0] + rn[1] * rn[1] + rn[2] * rn[2]).sqrt();
                if l > 1e-20 {
                    *on = [(rn[0] / l) as f32, (rn[1] / l) as f32, (rn[2] / l) as f32];
                }
            }
        }
    }

    pub fn influences(&self, v: usize) -> impl Iterator<Item = (u32, f32)> + '_ {
        let (a, b) = match (self.offsets.get(v), self.offsets.get(v + 1)) {
            (Some(&a), Some(&b)) => (a as usize, b as usize),
            _ => (0, 0),
        };
        self.bones[a..b].iter().copied().zip(self.weights[a..b].iter().copied())
    }
}

/// How skinned vertices are blended. Exports always carry LBS data (the
/// formats have no DQS flag); DQS is a viewport preview (ADR-0019).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SkinMethod {
    #[default]
    Linear,
    DualQuaternion,
}

/// One palette matrix split for DQS: unit rotation (real part), dual part
/// encoding the translation, and the column-major 3×3 stretch `R⁻¹·L`.
struct DqBone {
    real: bw_math::Quat,
    dual: bw_math::Quat,
    stretch: [f64; 9],
}

impl DqBone {
    fn new(m: &[f32; 16]) -> Self {
        let m64: Mat4 = m.map(|v| v as f64);
        let (trs, _) = bw_math::Trs::from_mat4(&m64);
        let r = bw_math::quat_normalize(trs.r).unwrap_or(bw_math::QUAT_IDENTITY);
        let t = trs.t;
        let dual = bw_math::quat_mul([0.5 * t[0], 0.5 * t[1], 0.5 * t[2], 0.0], r);
        // stretch = R⁻¹ · L, column by column.
        let inv = bw_math::quat_conj(r);
        let mut stretch = [0.0; 9];
        for c in 0..3 {
            let col = bw_math::quat_rotate(inv, [m64[c * 4], m64[c * 4 + 1], m64[c * 4 + 2]]);
            stretch[c * 3..c * 3 + 3].copy_from_slice(&col);
        }
        Self { real: r, dual, stretch }
    }
}

fn mat3_mul_vec(m: &[f64; 9], v: [f64; 3]) -> [f64; 3] {
    [m[0] * v[0] + m[3] * v[1] + m[6] * v[2], m[1] * v[0] + m[4] * v[1] + m[7] * v[2], m[2] * v[0] + m[5] * v[1] + m[8] * v[2]]
}

fn mat3_transpose(m: &[f64; 9]) -> [f64; 9] {
    [m[0], m[3], m[6], m[1], m[4], m[7], m[2], m[5], m[8]]
}

fn mat3_inverse(m: &[f64; 9]) -> Option<[f64; 9]> {
    let (a, b, c, d, e, f, g, h, i) = (m[0], m[3], m[6], m[1], m[4], m[7], m[2], m[5], m[8]);
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-30 || !det.is_finite() {
        return None;
    }
    let k = 1.0 / det;
    // Row-major inverse, then stored column-major.
    let r = [(e * i - f * h) * k, (c * h - b * i) * k, (b * f - c * e) * k, (f * g - d * i) * k, (a * i - c * g) * k, (c * d - a * f) * k, (d * h - e * g) * k, (b * g - a * h) * k, (a * e - b * d) * k];
    Some([r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]])
}

/// `out = base + Σ weight_k · delta_k`. Missing weights use the shape's
/// default weight. Shapes whose delta count differs from `base` are skipped,
/// since IR validation reports them. Returns how many shapes were applied.
pub fn apply_morphs(base: &[[f32; 3]], shapes: &[IrBlendShape], weights: Option<&[f32]>, out: &mut Vec<[f32; 3]>) -> usize {
    out.clear();
    out.extend_from_slice(base);
    let mut applied = 0;
    for (k, s) in shapes.iter().enumerate() {
        let w = weights.and_then(|w| w.get(k)).copied().unwrap_or(s.default_weight);
        if s.position_deltas.len() != base.len() || !w.is_finite() {
            continue;
        }
        applied += 1;
        if w == 0.0 {
            continue;
        }
        for (o, d) in out.iter_mut().zip(&s.position_deltas) {
            o[0] += w * d[0];
            o[1] += w * d[1];
            o[2] += w * d[2];
        }
    }
    applied
}
