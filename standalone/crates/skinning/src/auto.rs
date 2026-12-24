//! Automatic initial weights (spec §6.3.2) and the fallback chain
//! (skinning-solver rules, ADR-0019):
//!
//! ```text
//! Auto: clean closed manifold ≤ bbw_max_vertices → BBW
//!       > 10 % non-manifold triangles            → geodesic voxel
//!       otherwise                                → heat diffusion
//! BBW fails   → heat diffusion
//! heat fails  → geodesic voxel
//! voxel fails → envelope (always succeeds)
//! ```
//!
//! Islands flagged rigid (mechanical parts) never go through a smooth
//! solver: each gets 100 % weight on its nearest bone. Every result is
//! clamped, pruned, limited to `max_influences` (continuously, see
//! [`ops::limit_continuous`]), normalised, validated and reported; the method actually used is always named in the notes.
//! Weights are computed on welded vertices, so seams never tear.

use crate::Note;
use crate::bones::{BoneSeg, bind_segments, mirror_bone_map, seg_distance};
use crate::ops::{self, MirrorDirection, Weights, canonical, normalize_one};
use crate::topology::Topology;
use crate::validate::{SkinCheck, check_skin};
use bw_core::Category;
use bw_ir::{Envelope, Influence, IrSkeleton, SymmetrySettings};

/// Weighting strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// Choose by mesh quality.
    Auto,
    /// Heat diffusion (Baran & Popović 2007).
    Heat,
    /// Bounded biharmonic weights (Jacobson et al. 2011), surface variant.
    Bbw,
    /// Geodesic voxel binding (Dionne & de Lasa 2013).
    Voxel,
    /// Bone envelopes (capsules).
    Envelope,
    /// One bone per connected island (mechanical).
    Rigid,
}

impl Method {
    pub const ALL: [Method; 6] = [Method::Auto, Method::Heat, Method::Bbw, Method::Voxel, Method::Envelope, Method::Rigid];

    pub fn label(self) -> &'static str {
        match self {
            Method::Auto => "Auto (by mesh quality)",
            Method::Heat => "Heat diffusion",
            Method::Bbw => "Bounded biharmonic",
            Method::Voxel => "Geodesic voxel",
            Method::Envelope => "Envelope",
            Method::Rigid => "Rigid islands",
        }
    }

    fn next(self) -> Option<Method> {
        match self {
            Method::Bbw => Some(Method::Heat),
            Method::Heat => Some(Method::Voxel),
            Method::Voxel => Some(Method::Envelope),
            _ => None,
        }
    }
}

/// Tunables (logged per run in the notes; skinning-solver rule 4).
#[derive(Debug, Clone, PartialEq)]
pub struct AutoSettings {
    pub method: Method,
    /// Influence limit after generation (4 for engines, 8 for DCC tools).
    pub max_influences: usize,
    /// Influences below this are removed after generation.
    pub prune_below: f32,
    /// Heat-diffusion source strength `c` in `H = c / d²`.
    pub heat_strength: f64,
    /// Voxels along the longest axis (skill: ≤ 256 preview, ≤ 512 final).
    pub voxel_resolution: usize,
    /// Voxel weight falloff exponent: `w = d^-falloff`.
    pub voxel_falloff: f64,
    /// BBW active-set iterations per bone before reporting non-convergence.
    pub bbw_max_iterations: usize,
    /// Auto picks BBW only up to this many welded vertices.
    pub bbw_max_vertices: usize,
    /// Share of non-manifold triangles above which Auto uses voxels.
    pub non_manifold_limit: f64,
    /// Bones solved per Cholesky back-substitution batch.
    pub bones_per_batch: usize,
    /// Per-island rigid flags (island ids from [`Topology`]); missing = smooth.
    pub rigid_islands: Vec<bool>,
    /// Only these original vertices get new weights (influence region).
    pub vertex_mask: Option<Vec<bool>>,
    /// Only these bones may receive weight (by bone index).
    pub bone_mask: Option<Vec<bool>>,
    /// Mirror the result across the plane afterwards (symmetry-aware).
    pub symmetry: Option<(SymmetrySettings, MirrorDirection)>,
    /// Weld tolerance; `None` = 1e-6 of the bounding-box diagonal.
    pub weld_eps: Option<f64>,
    /// Worker threads for the parallel stages (Laplacian assembly, bone
    /// visibility, heat solves, cleanup). 0 = `BONEWRITE_THREADS` or every
    /// available core; 1 = sequential. The weights are bit-identical for
    /// every value (ADR-0040).
    pub threads: usize,
}

impl Default for AutoSettings {
    fn default() -> Self {
        Self {
            method: Method::Auto,
            max_influences: 4,
            prune_below: 0.01,
            heat_strength: 1.0,
            voxel_resolution: 96,
            voxel_falloff: 4.0,
            bbw_max_iterations: 12,
            bbw_max_vertices: 20_000,
            non_manifold_limit: 0.10,
            bones_per_batch: 32,
            rigid_islands: Vec::new(),
            vertex_mask: None,
            bone_mask: None,
            symmetry: None,
            weld_eps: None,
            threads: 0,
        }
    }
}

/// Geometry to weight: positions in skeleton space (see [`crate::bind`]).
pub struct AutoInput<'a> {
    pub positions: &'a [[f32; 3]],
    pub indices: &'a [u32],
    pub skeleton: &'a IrSkeleton,
    /// Current weights, kept outside the vertex mask.
    pub existing: Option<&'a [Vec<Influence>]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoOutput {
    pub weights: Weights,
    /// Method that produced the smooth part (`Rigid` when everything is rigid).
    pub method: Method,
    pub notes: Vec<Note>,
    pub check: SkinCheck,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoError {
    Cancelled,
    NoBones,
    NoVertices,
}

impl std::fmt::Display for AutoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AutoError::Cancelled => write!(f, "cancelled"),
            AutoError::NoBones => write!(f, "no deform bone can receive weight"),
            AutoError::NoVertices => write!(f, "the mesh has no vertices to weight"),
        }
    }
}

/// Why a method stopped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Fail {
    Cancelled,
    Failed(String),
}

/// Progress reporting with cancellation (spec §6.3.2 "show progress and
/// allow cancellation"). The callback returns `false` to cancel.
pub(crate) struct Progress<'a> {
    cb: &'a mut dyn FnMut(f32, &str) -> bool,
    lo: f32,
    hi: f32,
}

impl Progress<'_> {
    pub fn tick(&mut self, frac: f32, stage: &str) -> Result<(), Fail> {
        let f = self.lo + (self.hi - self.lo) * frac.clamp(0.0, 1.0);
        if (self.cb)(f, stage) { Ok(()) } else { Err(Fail::Cancelled) }
    }
}

/// Raw per-welded-vertex weights `(bone index, weight)`.
pub(crate) type Raw = Vec<Vec<(u32, f64)>>;

/// Shared input of every method.
pub(crate) struct Ctx<'a> {
    pub topo: &'a Topology,
    /// Bones that may receive weight.
    pub segs: Vec<BoneSeg>,
    /// Welded vertices to solve (whole smooth islands touching the mask).
    pub active: Vec<bool>,
    pub settings: &'a AutoSettings,
    pub skeleton: &'a IrSkeleton,
}

impl Ctx<'_> {
    /// Nearest candidate bone and its distance.
    pub fn nearest(&self, p: bw_math::Vec3) -> (u32, f64) {
        let mut best = (self.segs[0].index, f64::INFINITY);
        for s in &self.segs {
            let d = seg_distance(p, s);
            if d < best.1 {
                best = (s.index, d);
            }
        }
        best
    }

    pub fn envelope(&self, s: &BoneSeg) -> Envelope {
        let b = &self.skeleton.bones[s.index as usize];
        b.envelope.unwrap_or_else(|| Envelope::for_length(b.length))
    }
}

/// Envelope weights; always succeeds (a vertex outside every envelope
/// takes its nearest bone). Returns the number of such vertices.
pub(crate) fn envelope(ctx: &Ctx<'_>, out: &mut Raw) -> usize {
    let mut nearest_fallback = 0;
    for (w, p) in ctx.topo.positions.iter().enumerate() {
        if !ctx.active[w] {
            continue;
        }
        let mut list = Vec::new();
        for s in &ctx.segs {
            let env = ctx.envelope(s);
            let (q, t) = crate::spatial::closest_on_segment(*p, s.head, s.tail);
            let d = bw_math::length(bw_math::sub(*p, q));
            let r = env.head_radius + (env.tail_radius - env.head_radius) * t;
            let wt = if d <= r {
                1.0
            } else if env.falloff > 0.0 && d < r + env.falloff {
                let x = (d - r) / env.falloff;
                1.0 - x * x * (3.0 - 2.0 * x)
            } else {
                0.0
            };
            if wt > 0.0 {
                list.push((s.index, wt));
            }
        }
        if list.is_empty() {
            nearest_fallback += 1;
            list.push((ctx.nearest(*p).0, 1.0));
        }
        out[w] = list;
    }
    nearest_fallback
}

/// Rigid islands: every vertex of a flagged island gets 100 % on the bone
/// nearest the island's centroid (ties: lower bone index).
fn rigid(ctx: &Ctx<'_>, islands: &[bool], out: &mut Raw) -> usize {
    let mut n = 0;
    for info in ctx.topo.island_info() {
        let id = ctx.topo.island[info.vertices[0] as usize] as usize;
        if !islands.get(id).copied().unwrap_or(false) || !info.vertices.iter().any(|&w| ctx.active[w as usize]) {
            continue;
        }
        let (b, _) = ctx.nearest(info.centroid);
        for &w in &info.vertices {
            out[w as usize] = vec![(b, 1.0)];
        }
        n += 1;
    }
    n
}

/// Pick the method for `Auto` from the mesh statistics.
pub fn choose(topo: &Topology, settings: &AutoSettings) -> Method {
    let s = &topo.stats;
    if s.non_manifold_ratio() > settings.non_manifold_limit {
        Method::Voxel
    } else if s.is_clean() && topo.welded_len() <= settings.bbw_max_vertices {
        Method::Bbw
    } else {
        Method::Heat
    }
}

/// Generate weights. `progress(fraction, stage)` is called regularly and
/// cancels the run by returning `false`.
pub fn auto_weights(input: &AutoInput<'_>, settings: &AutoSettings, progress: &mut dyn FnMut(f32, &str) -> bool) -> Result<AutoOutput, AutoError> {
    let n = input.positions.len();
    if n == 0 {
        return Err(AutoError::NoVertices);
    }
    let sk = input.skeleton;
    let nb = sk.bones.len();
    let segs: Vec<BoneSeg> = bind_segments(sk).into_iter().filter(|s| s.deform && settings.bone_mask.as_ref().is_none_or(|m| m.get(s.index as usize).copied().unwrap_or(false))).collect();
    if segs.is_empty() {
        return Err(AutoError::NoBones);
    }
    let mut notes = Vec::new();
    let eps = settings.weld_eps.unwrap_or_else(|| crate::topology::default_weld_eps(input.positions));
    let topo = Topology::new(input.positions, input.indices, eps);
    let mut pr = Progress { cb: progress, lo: 0.0, hi: 0.05 };
    pr.tick(0.0, "analysing mesh").map_err(|_| AutoError::Cancelled)?;

    // Welded vertices selected by the mask, and the islands they touch.
    let wn = topo.welded_len();
    let mut masked = vec![settings.vertex_mask.is_none(); wn];
    if let Some(m) = &settings.vertex_mask {
        for (v, &on) in m.iter().enumerate().take(n) {
            if on {
                masked[topo.weld[v] as usize] = true;
            }
        }
    }
    let mut island_on = vec![false; topo.island_count];
    for w in 0..wn {
        if masked[w] {
            island_on[topo.island[w] as usize] = true;
        }
    }
    let rigid_flags: Vec<bool> = (0..topo.island_count).map(|i| settings.rigid_islands.get(i).copied().unwrap_or(false) || settings.method == Method::Rigid).collect();
    let smooth_active: Vec<bool> = (0..wn).map(|w| island_on[topo.island[w] as usize] && !rigid_flags[topo.island[w] as usize]).collect();
    let all_active: Vec<bool> = (0..wn).map(|w| island_on[topo.island[w] as usize]).collect();

    notes.push(Note::new(
        Category::Read,
        "SKIN_AUTO_SETTINGS",
        format!(
            "method {:?}, max influences {} (continuous limit), prune < {}, heat c {}, voxel resolution {} falloff {}, BBW iterations {}; mesh: {} vertices ({} welded), {} triangles, {} island(s), {} boundary / {} non-manifold edge(s), {} degenerate triangle(s)",
            settings.method,
            settings.max_influences,
            settings.prune_below,
            settings.heat_strength,
            settings.voxel_resolution,
            settings.voxel_falloff,
            settings.bbw_max_iterations,
            n,
            wn,
            topo.stats.triangles,
            topo.island_count,
            topo.stats.boundary_edges,
            topo.stats.non_manifold_edges,
            topo.stats.degenerate_triangles
        ),
    ));

    let mut raw: Raw = vec![Vec::new(); wn];
    let rigid_ctx = Ctx { topo: &topo, segs: segs.clone(), active: all_active.clone(), settings, skeleton: sk };
    let rigid_count = rigid(&rigid_ctx, &rigid_flags, &mut raw);
    if rigid_count > 0 {
        notes.push(Note::new(Category::Read, "SKIN_RIGID_ISLANDS", format!("{rigid_count} island(s) bound rigidly (100 % to the nearest bone)")));
    }

    let mut used = Method::Rigid;
    if smooth_active.iter().any(|x| *x) {
        let mut method = match settings.method {
            Method::Auto => choose(&topo, settings),
            Method::Rigid => unreachable!("rigid marks every island"),
            m => m,
        };
        if settings.method == Method::Auto {
            notes.push(Note::new(Category::Read, "SKIN_AUTO_CHOICE", format!("{} chosen from mesh quality (clean: {}, non-manifold {:.1} %)", method.label(), topo.stats.is_clean(), topo.stats.non_manifold_ratio() * 100.0)));
        }
        let ctx = Ctx { topo: &topo, segs: segs.clone(), active: smooth_active.clone(), settings, skeleton: sk };
        loop {
            let mut part: Raw = vec![Vec::new(); wn];
            let mut p = Progress { cb: pr.cb, lo: 0.05, hi: 0.9 };
            let r = match method {
                Method::Heat => crate::heat::solve(&ctx, &mut part, &mut notes, &mut p),
                Method::Bbw => crate::bbw::solve(&ctx, &mut part, &mut notes, &mut p),
                Method::Voxel => crate::voxel::solve(&ctx, &mut part, &mut notes, &mut p),
                Method::Envelope => {
                    let k = envelope(&ctx, &mut part);
                    if k > 0 {
                        notes.push(Note::new(Category::Approximated, "SKIN_ENVELOPE_NEAREST", format!("{k} vertex(es) outside every envelope took their nearest bone")));
                    }
                    Ok(())
                }
                Method::Auto | Method::Rigid => unreachable!(),
            };
            pr = Progress { cb: p.cb, lo: 0.9, hi: 1.0 };
            match r {
                Ok(()) => {
                    for w in 0..wn {
                        if smooth_active[w] {
                            raw[w] = std::mem::take(&mut part[w]);
                        }
                    }
                    used = method;
                    break;
                }
                Err(Fail::Cancelled) => return Err(AutoError::Cancelled),
                Err(Fail::Failed(why)) => {
                    let next = method.next().expect("envelope never fails");
                    notes.push(Note::new(Category::Approximated, "SKIN_METHOD_FALLBACK", format!("{} failed ({why}); falling back to {}", method.label(), next.label())));
                    method = next;
                }
            }
        }
        let code = if used == Method::Envelope { Category::Approximated } else { Category::Read };
        notes.push(Note::new(code, "SKIN_AUTO_METHOD", format!("weights generated with {}", used.label())));
        if used == Method::Envelope {
            notes.push(Note::new(Category::Warning, "SKIN_ROUGH_WEIGHTS", "envelope weights are rough; manual cleanup required"));
        }
    }
    pr.tick(0.0, "cleaning up").map_err(|_| AutoError::Cancelled)?;

    // Welded → original, cleanup, region merge.
    let mut weights: Weights = match input.existing {
        Some(e) if e.len() == n => e.iter().map(|v| canonical(v, nb)).collect(),
        _ => vec![Vec::new(); n],
    };
    let ctx_all = Ctx { topo: &topo, segs: segs.clone(), active: all_active, settings, skeleton: sk };
    // Welded vertices are independent here: contiguous ranges run on the
    // worker threads and join in vertex order (ADR-0040).
    let cleaned: Vec<Option<(Vec<Influence>, bool)>> = crate::parallel::map_ranges(wn, crate::parallel::resolve(settings.threads), 2048, |range| {
        range
            .map(|w| {
                if !masked[w] {
                    return None;
                }
                let mut list: Vec<Influence> = raw[w].iter().filter(|(_, x)| x.is_finite() && *x > 0.0).map(|&(b, x)| Influence { bone_index: b, weight: x.min(1.0) as f32 }).collect();
                list = canonical(&list, nb);
                // Prune relative to the strongest so tiny-but-only weights survive.
                let total: f32 = list.iter().map(|i| i.weight).sum();
                if total > 0.0 {
                    for i in list.iter_mut() {
                        i.weight /= total;
                    }
                }
                let mut one = vec![list];
                ops::prune(&mut one, settings.prune_below, None, &[], nb);
                ops::limit_continuous(&mut one, settings.max_influences.max(1), None, &[], nb);
                let mut list = one.pop().unwrap_or_default();
                let fixed = list.is_empty();
                if fixed {
                    list = vec![Influence { bone_index: ctx_all.nearest(topo.positions[w]).0, weight: 1.0 }];
                }
                normalize_one(&mut list, &[]);
                Some((list, fixed))
            })
            .collect()
    });
    let mut nearest_fixed = 0usize;
    let mut per_welded: Vec<Vec<Influence>> = Vec::with_capacity(wn);
    for item in cleaned {
        let (list, fixed) = item.unwrap_or_default();
        nearest_fixed += usize::from(fixed);
        per_welded.push(list);
    }
    if nearest_fixed > 0 {
        notes.push(Note::new(Category::Approximated, "SKIN_UNWEIGHTED_FIXED", format!("{nearest_fixed} vertex(es) got no weight from the solver and took their nearest bone")));
    }
    // A welded vertex is masked when any of its seam duplicates is, and all
    // duplicates take the same weights.
    for (slot, &g) in weights.iter_mut().zip(&topo.weld) {
        if masked[g as usize] {
            *slot = per_welded[g as usize].clone();
        }
    }

    if let Some((sym, dir)) = &settings.symmetry {
        let map = mirror_bone_map(sk, sym, &crate::bones::default_name_rules());
        let diag = {
            let (lo, hi) = crate::topology::bounds(topo.positions.iter().copied());
            bw_math::length(bw_math::sub(hi, lo))
        };
        let st = ops::mirror(&mut weights, input.positions, sym, *dir, &map, diag * 0.02, &[]);
        notes.push(Note::new(Category::Read, "SKIN_SYMMETRIZED", format!("{} vertex(es) mirrored across the symmetry plane", st.changed.len())));
        if !st.failed.is_empty() {
            notes.push(Note::new(Category::Warning, "SKIN_MIRROR_UNMATCHED", format!("{} vertex(es) had no mirror match and kept their own weights", st.failed.len())));
        }
    }
    pr.tick(1.0, "done").map_err(|_| AutoError::Cancelled)?;
    let check = check_skin(&weights, n, sk, settings.max_influences.max(1));
    Ok(AutoOutput { weights, method: used, notes, check })
}
