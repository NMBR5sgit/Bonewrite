//! Weight-paint brushes (spec §6.3.3). A [`Painter`] is built once per mesh
//! (welded topology + k-d tree); a [`Stroke`] collects dabs and turns into
//! one `Cmd::SetInfluences`, so a whole stroke is one undo step.
//!
//! Painting works on welded vertices: every seam duplicate of a touched
//! vertex receives the same list, so painting never tears seams. Locked
//! bones are never changed; with auto-normalise the other unlocked bones
//! absorb the change of the active bone.

use crate::bones::mirror_point;
use crate::ops::{Weights, canonical, is_locked, normalize_one, set_weight, weight_of};
use crate::spatial::KdTree;
use crate::topology::Topology;
use bw_core::Cmd;
use bw_ir::{Influence, MeshId, SymmetrySettings};
use bw_math::{Vec3, dot, length, sub};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Brush {
    /// Raise the active bone towards `value`.
    Add,
    /// Lower the active bone.
    Subtract,
    /// Move the active bone towards `value`.
    Replace,
    /// Active bone towards the neighbour average.
    Smooth,
    /// Every unlocked bone towards the neighbour average.
    Blur,
    /// Active bone towards its average inside the brush.
    Average,
    /// Active bone along a line: `value` at the start, 0 at the end.
    Gradient,
    /// Drag the weights under the brush along the stroke.
    Smear,
    /// Remove the active bone.
    Erase,
}

impl Brush {
    pub const ALL: [Brush; 9] = [Brush::Add, Brush::Subtract, Brush::Replace, Brush::Smooth, Brush::Blur, Brush::Average, Brush::Gradient, Brush::Smear, Brush::Erase];

    pub fn label(self) -> &'static str {
        match self {
            Brush::Add => "Add",
            Brush::Subtract => "Subtract",
            Brush::Replace => "Replace",
            Brush::Smooth => "Smooth",
            Brush::Blur => "Blur",
            Brush::Average => "Average",
            Brush::Gradient => "Gradient",
            Brush::Smear => "Smear",
            Brush::Erase => "Erase",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Falloff {
    Constant,
    Linear,
    Smooth,
    Sphere,
    Sharp,
}

impl Falloff {
    pub const ALL: [Falloff; 5] = [Falloff::Constant, Falloff::Linear, Falloff::Smooth, Falloff::Sphere, Falloff::Sharp];

    /// Brush influence at normalised distance `x` in `[0, 1]`.
    pub fn eval(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Falloff::Constant => 1.0,
            Falloff::Linear => 1.0 - x,
            Falloff::Smooth => {
                let y = 1.0 - x;
                y * y * (3.0 - 2.0 * y)
            }
            Falloff::Sphere => (1.0 - x * x).max(0.0).sqrt(),
            Falloff::Sharp => (1.0 - x) * (1.0 - x),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrushSettings {
    pub brush: Brush,
    /// Radius in mesh (skeleton-space) units.
    pub radius: f64,
    /// 0..1 per dab.
    pub strength: f32,
    /// Target weight for Add / Replace / Gradient.
    pub value: f32,
    pub falloff: Falloff,
    /// Mirror every dab (and its bone) across this plane.
    pub symmetry: Option<SymmetrySettings>,
    pub auto_normalize: bool,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self { brush: Brush::Add, radius: 0.1, strength: 0.5, value: 1.0, falloff: Falloff::Smooth, symmetry: None, auto_normalize: true }
    }
}

/// Per-mesh paint acceleration (rebuild when the geometry changes).
pub struct Painter {
    pub topo: Topology,
    tree: KdTree,
    members: Vec<Vec<u32>>,
    pub bone_count: usize,
    /// Lock flags per bone index.
    pub locked: Vec<bool>,
    /// Mirror bone of every bone (for symmetric painting).
    pub mirror_map: Vec<Option<u32>>,
}

impl Painter {
    pub fn new(positions: &[[f32; 3]], indices: &[u32], bone_count: usize) -> Self {
        let topo = Topology::new(positions, indices, crate::topology::default_weld_eps(positions));
        let tree = KdTree::new(topo.positions.clone());
        let members = topo.members();
        Self { topo, tree, members, bone_count, locked: vec![false; bone_count], mirror_map: (0..bone_count as u32).map(Some).collect() }
    }

    /// Welded vertices inside the brush with their falloff factor.
    fn under(&self, center: Vec3, s: &BrushSettings, pressure: f32) -> Vec<(u32, f64)> {
        let r = s.radius.max(1e-12);
        let mut v: Vec<(u32, f64)> = self
            .tree
            .within(center, r)
            .into_iter()
            .map(|w| {
                let d = length(sub(self.topo.positions[w as usize], center));
                (w, s.falloff.eval(d / r) * s.strength.clamp(0.0, 1.0) as f64 * pressure.clamp(0.0, 1.0) as f64)
            })
            .filter(|(_, f)| *f > 0.0)
            .collect();
        v.sort_by_key(|x| x.0);
        v
    }

    fn rep_list(&self, w: &Weights, g: u32) -> Vec<Influence> {
        w.get(self.topo.representative[g as usize] as usize).map(|l| canonical(l, self.bone_count)).unwrap_or_default()
    }

    fn neighbour_average(&self, w: &Weights, g: u32) -> Option<BTreeMap<u32, f64>> {
        let nb = self.topo.neighbours(g);
        if nb.is_empty() {
            return None;
        }
        let mut acc = BTreeMap::new();
        for &o in nb {
            for i in self.rep_list(w, o) {
                *acc.entry(i.bone_index).or_insert(0.0) += i.weight as f64 / nb.len() as f64;
            }
        }
        Some(acc)
    }
}

/// Set the active bone of one list to `target`. With `auto_normalize` the
/// other unlocked bones are rescaled to fill `1 - locked - target`; with
/// no other unlocked bone the active bone takes the whole remainder.
pub fn set_active(list: &mut Vec<Influence>, bone: u32, target: f32, locked: &[bool], auto_normalize: bool) {
    if is_locked(locked, bone) {
        return;
    }
    let target = target.clamp(0.0, 1.0);
    if !auto_normalize {
        set_weight(list, bone, target);
        return;
    }
    let ls: f64 = list.iter().filter(|i| is_locked(locked, i.bone_index)).map(|i| i.weight as f64).sum();
    let room = (1.0 - ls).max(0.0);
    let t = (target as f64).min(room);
    let others: f64 = list.iter().filter(|i| i.bone_index != bone && !is_locked(locked, i.bone_index)).map(|i| i.weight as f64).sum();
    if others <= 0.0 {
        set_weight(list, bone, room as f32);
        return;
    }
    let f = (room - t) / others;
    for i in list.iter_mut().filter(|i| i.bone_index != bone && !is_locked(locked, i.bone_index)) {
        i.weight = (i.weight as f64 * f) as f32;
    }
    list.retain(|i| i.weight > 0.0);
    set_weight(list, bone, t as f32);
}

/// One stroke: the original lists of every vertex it touched.
#[derive(Debug, Clone, Default)]
pub struct Stroke {
    before: BTreeMap<u32, Vec<Influence>>,
    last: Option<Vec3>,
    pub dabs: usize,
}

impl Stroke {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.before.is_empty()
    }

    fn write(&mut self, p: &Painter, w: &mut Weights, g: u32, list: Vec<Influence>) {
        for &v in &p.members[g as usize] {
            let Some(slot) = w.get_mut(v as usize) else { continue };
            if *slot != list {
                self.before.entry(v).or_insert_with(|| slot.clone());
                *slot = list.clone();
            }
        }
    }

    /// Apply one dab at `center` for `bone` (plus its mirror dab).
    /// `pressure` scales the strength (1 for a mouse).
    pub fn dab(&mut self, p: &Painter, w: &mut Weights, s: &BrushSettings, bone: u32, center: Vec3, pressure: f32) {
        let prev = self.last.replace(center);
        self.dabs += 1;
        let delta = prev.map(|q| sub(center, q));
        self.dab_one(p, w, s, bone, center, delta, pressure);
        if let Some(sym) = &s.symmetry {
            let mc = mirror_point(sym, center);
            if length(sub(mc, center)) > s.radius * 1e-3 {
                let mb = p.mirror_map.get(bone as usize).copied().flatten().unwrap_or(bone);
                let md = delta.map(|d| sub(mirror_point(sym, d), mirror_point(sym, [0.0; 3])));
                self.dab_one(p, w, s, mb, mc, md, pressure);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dab_one(&mut self, p: &Painter, w: &mut Weights, s: &BrushSettings, bone: u32, center: Vec3, delta: Option<Vec3>, pressure: f32) {
        if bone as usize >= p.bone_count {
            return;
        }
        let under = p.under(center, s, pressure);
        if under.is_empty() {
            return;
        }
        let snapshot: Vec<(u32, Vec<Influence>)> = under.iter().map(|&(g, _)| (g, p.rep_list(w, g))).collect();
        let region_avg = match s.brush {
            Brush::Average => {
                let (mut sum, mut wt) = (0.0f64, 0.0f64);
                for ((_, f), (_, l)) in under.iter().zip(&snapshot) {
                    sum += weight_of(l, bone) as f64 * f;
                    wt += f;
                }
                if wt > 0.0 { sum / wt } else { 0.0 }
            }
            _ => 0.0,
        };
        let mut updates: Vec<(u32, Vec<Influence>)> = Vec::with_capacity(under.len());
        for (&(g, f), (_, list)) in under.iter().zip(&snapshot) {
            let mut l = list.clone();
            let cur = weight_of(&l, bone) as f64;
            let value = s.value.clamp(0.0, 1.0) as f64;
            let target = match s.brush {
                Brush::Add => Some((cur + f * value).min(1.0).max(cur)),
                Brush::Subtract => Some((cur - f * value).max(0.0)),
                Brush::Replace => Some(cur + f * (value - cur)),
                Brush::Erase => Some(cur * (1.0 - f)),
                Brush::Average => Some(cur + f * (region_avg - cur)),
                Brush::Smooth => p.neighbour_average(w, g).map(|a| cur + f * (a.get(&bone).copied().unwrap_or(0.0) - cur)),
                Brush::Blur => {
                    if let Some(a) = p.neighbour_average(w, g) {
                        l = blend(&l, &a, f, &p.locked, p.bone_count);
                    }
                    None
                }
                Brush::Smear => {
                    if let Some(d) = delta
                        && let Some((src, _)) = p.tree.nearest(sub(p.topo.positions[g as usize], d))
                    {
                        let a: BTreeMap<u32, f64> = p.rep_list(w, src).iter().map(|i| (i.bone_index, i.weight as f64)).collect();
                        l = blend(&l, &a, f, &p.locked, p.bone_count);
                    }
                    None
                }
                Brush::Gradient => None,
            };
            if let Some(t) = target {
                if l.is_empty() && t <= 0.0 {
                    continue;
                }
                set_active(&mut l, bone, t as f32, &p.locked, s.auto_normalize);
            }
            updates.push((g, l));
        }
        for (g, l) in updates {
            self.write(p, w, g, l);
        }
    }

    /// Gradient fill along `start → end` for `bone`: `value` at the start,
    /// 0 at the end, applied with `strength` to vertices within `radius`
    /// of the line's slab (all vertices between the two planes when
    /// `radius` is infinite).
    pub fn gradient(&mut self, p: &Painter, w: &mut Weights, s: &BrushSettings, bone: u32, start: Vec3, end: Vec3) {
        if bone as usize >= p.bone_count {
            return;
        }
        let d = sub(end, start);
        let len2 = dot(d, d);
        if len2 <= 0.0 {
            return;
        }
        self.dabs += 1;
        let value = s.value.clamp(0.0, 1.0) as f64;
        let st = s.strength.clamp(0.0, 1.0) as f64;
        let mut updates = Vec::new();
        for g in 0..p.topo.welded_len() as u32 {
            let q = p.topo.positions[g as usize];
            let t = dot(sub(q, start), d) / len2;
            if !(0.0..=1.0).contains(&t) {
                continue;
            }
            let foot = bw_math::add(start, bw_math::scale(d, t));
            if s.radius.is_finite() && length(sub(q, foot)) > s.radius {
                continue;
            }
            let mut l = p.rep_list(w, g);
            let cur = weight_of(&l, bone) as f64;
            let target = cur + st * (value * (1.0 - t) - cur);
            set_active(&mut l, bone, target as f32, &p.locked, s.auto_normalize);
            updates.push((g, l));
        }
        for (g, l) in updates {
            self.write(p, w, g, l);
        }
    }

    /// The undo step for the stroke: `None` when nothing changed.
    pub fn finish(self, mesh: MeshId, w: &Weights) -> Option<Cmd> {
        let vertices: Vec<(u32, Vec<Influence>)> = self.before.iter().filter(|(v, old)| w.get(**v as usize) != Some(*old)).map(|(v, _)| (*v, w[*v as usize].clone())).collect();
        (!vertices.is_empty()).then_some(Cmd::SetInfluences { mesh, vertices })
    }

    /// Undo the stroke in place (cancel while dragging).
    pub fn revert(self, w: &mut Weights) {
        for (v, old) in self.before {
            if let Some(slot) = w.get_mut(v as usize) {
                *slot = old;
            }
        }
    }
}

/// Move every unlocked bone of `l` a fraction `f` towards `target`,
/// keeping locked bones and renormalising.
fn blend(l: &[Influence], target: &BTreeMap<u32, f64>, f: f64, locked: &[bool], bone_count: usize) -> Vec<Influence> {
    let mut mine: BTreeMap<u32, f64> = l.iter().filter(|i| !is_locked(locked, i.bone_index)).map(|i| (i.bone_index, i.weight as f64)).collect();
    for (b, _) in target.iter().filter(|(b, _)| !is_locked(locked, **b)) {
        mine.entry(*b).or_insert(0.0);
    }
    let mut out: Vec<Influence> = l.iter().copied().filter(|i| is_locked(locked, i.bone_index)).collect();
    for (b, m) in mine {
        let a = target.get(&b).copied().unwrap_or(0.0);
        let v = m + f * (a - m);
        if v > 1e-7 {
            out.push(Influence { bone_index: b, weight: v as f32 });
        }
    }
    let mut out = canonical(&out, bone_count);
    normalize_one(&mut out, locked);
    out
}
