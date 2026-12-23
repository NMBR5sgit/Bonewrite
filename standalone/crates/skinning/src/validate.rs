//! Skin validation (spec §6.3.5): unweighted vertices, vertices over the
//! influence limit, bones with zero influence, negative / non-finite /
//! non-normalised weights, plus collapse hot spots found by posing every
//! deform bone through a test range of motion.

use crate::bones::{BoneSeg, bind_segments};
use bw_core::FidelityReport;
use bw_ir::{Influence, IrSkeleton};
use bw_math::{Mat4, Vec3, cross, length, mat4_inverse, mat4_mul, mat4_transform_point, quat_from_axis_angle, sub};

/// Weight-sum tolerance used by every check and by normalisation.
pub const SUM_TOL: f32 = 1e-4;
/// Weights below this count as "no influence" for the zero-influence check.
pub const TINY: f32 = 1e-6;

/// Result of [`check_skin`]. Vertex lists are ascending original indices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SkinCheck {
    pub vertices: usize,
    /// Influence list count differs from the vertex count.
    pub count_mismatch: bool,
    pub unweighted: Vec<u32>,
    pub over_limit: Vec<u32>,
    pub negative: Vec<u32>,
    pub non_finite: Vec<u32>,
    pub non_normalized: Vec<u32>,
    pub bad_bone_index: Vec<u32>,
    pub duplicate_bone: Vec<u32>,
    /// Deform bones that influence no vertex (non-deform bones are exempt).
    pub zero_influence_bones: Vec<u32>,
    /// Non-deform bones (controls) that carry weight.
    pub non_deform_weighted: Vec<u32>,
    pub max_influences: usize,
    pub limit: usize,
}

impl SkinCheck {
    /// No errors (warnings allowed: zero-influence bones, over limit).
    pub fn is_valid(&self) -> bool {
        !self.count_mismatch && self.unweighted.is_empty() && self.negative.is_empty() && self.non_finite.is_empty() && self.bad_bone_index.is_empty() && self.non_normalized.is_empty()
    }

    /// Nothing at all to report.
    pub fn is_clean(&self) -> bool {
        self.is_valid() && self.over_limit.is_empty() && self.duplicate_bone.is_empty() && self.zero_influence_bones.is_empty() && self.non_deform_weighted.is_empty()
    }

    /// Every vertex with a problem, ascending, deduplicated.
    pub fn problem_vertices(&self) -> Vec<u32> {
        let mut v: Vec<u32> = [&self.unweighted, &self.over_limit, &self.negative, &self.non_finite, &self.non_normalized, &self.bad_bone_index, &self.duplicate_bone].into_iter().flatten().copied().collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Add one entry per problem kind (codes are stable, spec §6.5.3).
    pub fn report(&self, sk: &IrSkeleton, r: &mut FidelityReport) {
        let ex = |v: &[u32]| -> String {
            let s: Vec<String> = v.iter().take(8).map(u32::to_string).collect();
            if v.len() > 8 { format!("{}, …", s.join(", ")) } else { s.join(", ") }
        };
        if self.count_mismatch {
            r.error("SKIN_COUNT_MISMATCH", format!("skin has a different influence count than the mesh's {} vertices", self.vertices));
        }
        let items: [(&str, &Vec<u32>, bool, &str); 7] = [
            ("SKIN_UNWEIGHTED", &self.unweighted, true, "vertex(es) have no weight"),
            ("SKIN_NEGATIVE_WEIGHT", &self.negative, true, "vertex(es) have negative weights"),
            ("SKIN_NON_FINITE_WEIGHT", &self.non_finite, true, "vertex(es) have NaN/infinite weights"),
            ("SKIN_BONE_INDEX_OOB", &self.bad_bone_index, true, "vertex(es) reference a missing bone"),
            ("SKIN_NOT_NORMALIZED", &self.non_normalized, true, "vertex(es) have weights that do not sum to 1"),
            ("SKIN_OVER_LIMIT", &self.over_limit, false, "vertex(es) exceed the influence limit"),
            ("SKIN_DUPLICATE_BONE", &self.duplicate_bone, false, "vertex(es) list the same bone twice"),
        ];
        for (code, v, err, what) in items {
            if v.is_empty() {
                continue;
            }
            let mut msg = format!("{} {what}: {}", v.len(), ex(v));
            if code == "SKIN_OVER_LIMIT" {
                msg = format!("{msg} (limit {}, max {})", self.limit, self.max_influences);
            }
            if err { r.error(code, msg) } else { r.warning(code, msg) }
        }
        let names = |v: &[u32]| -> String { v.iter().take(8).map(|&b| sk.bones.get(b as usize).map_or("?", |x| x.name.as_str())).collect::<Vec<_>>().join(", ") };
        if !self.zero_influence_bones.is_empty() {
            r.warning("SKIN_ZERO_INFLUENCE_BONE", format!("{} deform bone(s) influence nothing: {}", self.zero_influence_bones.len(), names(&self.zero_influence_bones)));
        }
        if !self.non_deform_weighted.is_empty() {
            r.warning("SKIN_NON_DEFORM_WEIGHTED", format!("{} non-deform bone(s) carry weight: {}", self.non_deform_weighted.len(), names(&self.non_deform_weighted)));
        }
    }
}

/// Check influences against a skeleton and an influence limit (4 for game
/// engines, 8 for DCC tools; spec §6.3.3).
pub fn check_skin(influences: &[Vec<Influence>], vertex_count: usize, sk: &IrSkeleton, limit: usize) -> SkinCheck {
    let nb = sk.bones.len();
    let mut c = SkinCheck { vertices: vertex_count, count_mismatch: influences.len() != vertex_count, limit, ..Default::default() };
    let mut used = vec![false; nb];
    for (v, infl) in influences.iter().enumerate().take(vertex_count) {
        let v32 = v as u32;
        let mut sum = 0.0f32;
        let mut live = 0usize;
        let (mut neg, mut nf, mut oob, mut dup) = (false, false, false, false);
        for (k, i) in infl.iter().enumerate() {
            if !i.weight.is_finite() {
                nf = true;
                continue;
            }
            if i.weight < 0.0 {
                neg = true;
            }
            if i.bone_index as usize >= nb {
                oob = true;
                continue;
            }
            if infl[..k].iter().any(|j| j.bone_index == i.bone_index) {
                dup = true;
            }
            if i.weight > TINY {
                used[i.bone_index as usize] = true;
                live += 1;
            }
            sum += i.weight;
        }
        c.max_influences = c.max_influences.max(live);
        if live == 0 && !nf {
            c.unweighted.push(v32);
        } else if !nf && (sum - 1.0).abs() > SUM_TOL {
            c.non_normalized.push(v32);
        }
        if live > limit {
            c.over_limit.push(v32);
        }
        if neg {
            c.negative.push(v32);
        }
        if nf {
            c.non_finite.push(v32);
        }
        if oob {
            c.bad_bone_index.push(v32);
        }
        if dup {
            c.duplicate_bone.push(v32);
        }
    }
    for v in influences.len()..vertex_count {
        c.unweighted.push(v as u32);
    }
    for (b, bone) in sk.bones.iter().enumerate() {
        match (bone.deform, used[b]) {
            (true, false) => c.zero_influence_bones.push(b as u32),
            (false, true) => c.non_deform_weighted.push(b as u32),
            _ => {}
        }
    }
    c
}

/// Settings for [`collapse_hotspots`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StressSettings {
    /// Test rotation, ± about each local axis (spec: ±90°).
    pub angle: f64,
    /// A triangle "collapses" below this area ratio (posed / bind).
    pub min_area_ratio: f64,
}

impl Default for StressSettings {
    fn default() -> Self {
        Self { angle: std::f64::consts::FRAC_PI_2, min_area_ratio: 0.2 }
    }
}

/// Collapse / candy-wrapper hot spots: every deform bone is rotated ±angle
/// about each of its local axes (descendants follow), the mesh is skinned
/// with LBS, and vertices of triangles whose area falls below the ratio are
/// flagged. Returns ascending original vertex indices and, per flagged
/// vertex, the bone whose test pose collapsed it first.
pub fn collapse_hotspots(sk: &IrSkeleton, positions: &[[f32; 3]], indices: &[u32], influences: &[Vec<Influence>], settings: StressSettings) -> Vec<(u32, u32)> {
    let bind = sk.world_bind_matrices();
    let segs: Vec<BoneSeg> = bind_segments(sk);
    let n = positions.len();
    let tri_area = |p: &[Vec3], t: &[u32]| -> f64 {
        let (a, b, c) = (p[t[0] as usize], p[t[1] as usize], p[t[2] as usize]);
        0.5 * length(cross(sub(b, a), sub(c, a)))
    };
    let rest: Vec<Vec3> = positions.iter().map(|p| crate::topology::to_f64(*p)).collect();
    let valid_tris: Vec<&[u32]> = indices.as_chunks::<3>().0.iter().map(|t| &t[..]).filter(|t| t.iter().all(|&i| (i as usize) < n)).collect();
    let rest_area: Vec<f64> = valid_tris.iter().map(|t| tri_area(&rest, t)).collect();
    let mut flagged: Vec<Option<u32>> = vec![None; n];
    let descendants = |b: usize| -> Vec<bool> {
        let mut d = vec![false; sk.bones.len()];
        d[b] = true;
        for (i, bone) in sk.bones.iter().enumerate() {
            if bone.parent_index >= 0 && d[bone.parent_index as usize] {
                d[i] = true;
            }
        }
        d
    };
    let ibm: Vec<Mat4> = bind.iter().map(|m| mat4_inverse(m).unwrap_or(bw_math::IDENTITY)).collect();
    let mut posed = vec![[0.0f64; 3]; n];
    for seg in segs.iter().filter(|s| s.deform) {
        let b = seg.index as usize;
        let moving = descendants(b);
        for axis in 0..3 {
            for sign in [-1.0, 1.0] {
                // Rotation about the bone's local axis, through its head.
                let m = bind[b];
                let local_axis = [m[axis * 4], m[axis * 4 + 1], m[axis * 4 + 2]];
                let Some(ax) = bw_math::normalize(local_axis) else { continue };
                let r = bw_math::Trs { t: [0.0; 3], r: quat_from_axis_angle(ax, sign * settings.angle), s: [1.0; 3] }.to_mat4();
                let to = bw_math::Trs { t: seg.head, ..Default::default() }.to_mat4();
                let from = bw_math::Trs { t: [-seg.head[0], -seg.head[1], -seg.head[2]], ..Default::default() }.to_mat4();
                let delta = mat4_mul(&to, &mat4_mul(&r, &from));
                let pal: Vec<Mat4> = (0..sk.bones.len()).map(|k| if moving[k] { mat4_mul(&delta, &mat4_mul(&bind[k], &ibm[k])) } else { mat4_mul(&bind[k], &ibm[k]) }).collect();
                for v in 0..n {
                    let mut acc = [0.0; 3];
                    let mut wsum = 0.0;
                    for i in influences.get(v).map_or(&[][..], Vec::as_slice) {
                        let w = i.weight as f64;
                        if !w.is_finite() || w <= 0.0 || i.bone_index as usize >= pal.len() {
                            continue;
                        }
                        let q = mat4_transform_point(&pal[i.bone_index as usize], rest[v]);
                        for k in 0..3 {
                            acc[k] += w * q[k];
                        }
                        wsum += w;
                    }
                    posed[v] = if wsum > 0.0 { [acc[0] / wsum, acc[1] / wsum, acc[2] / wsum] } else { rest[v] };
                }
                for (t, &ra) in valid_tris.iter().zip(&rest_area) {
                    if ra <= 1e-300 {
                        continue;
                    }
                    if tri_area(&posed, t) / ra < settings.min_area_ratio {
                        for &i in t.iter() {
                            flagged[i as usize].get_or_insert(seg.index);
                        }
                    }
                }
            }
        }
    }
    flagged.iter().enumerate().filter_map(|(v, f)| f.map(|b| (v as u32, b))).collect()
}
