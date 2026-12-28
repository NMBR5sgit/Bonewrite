//! Corrective shape brushes (ADR-0078 slice 2): Grab, Smooth, Inflate and
//! Relax on one blend shape's bind-space deltas. A [`Sculptor`] is built
//! once per mesh (welded topology + k-d tree over the bind positions); a
//! [`SculptStroke`] collects dabs and remembers the original deltas, so a
//! stroke commits as one undo step or reverts.
//!
//! Brushes work on welded vertices and write every seam duplicate, so they
//! never tear seams. Deterministic: fixed vertex order, f64 maths.

use crate::paint::Falloff;
use crate::spatial::KdTree;
use crate::topology::Topology;
use bw_math::{Vec3, add, cross, dot, length, scale, sub};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CorrectiveBrush {
    /// Move the vertices under the brush with the cursor.
    #[default]
    Grab,
    /// Even out the correction (deltas towards their neighbours' mean).
    Smooth,
    /// Push the surface out along its normal (in with a negative amount).
    Inflate,
    /// Even out the vertex spacing along the surface without changing its
    /// shape (tangential smoothing).
    Relax,
}

impl CorrectiveBrush {
    pub const ALL: [CorrectiveBrush; 4] = [CorrectiveBrush::Grab, CorrectiveBrush::Smooth, CorrectiveBrush::Inflate, CorrectiveBrush::Relax];

    pub fn label(self) -> &'static str {
        match self {
            CorrectiveBrush::Grab => "Grab",
            CorrectiveBrush::Smooth => "Smooth",
            CorrectiveBrush::Inflate => "Inflate",
            CorrectiveBrush::Relax => "Relax",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SculptSettings {
    pub brush: CorrectiveBrush,
    /// Radius in bind-space mesh units.
    pub radius: f64,
    /// 0..1 per dab.
    pub strength: f32,
    /// Inflate distance per dab as a fraction of the radius (negative
    /// deflates).
    pub inflate: f32,
    pub falloff: Falloff,
}

impl Default for SculptSettings {
    fn default() -> Self {
        Self { brush: CorrectiveBrush::Grab, radius: 0.1, strength: 0.5, inflate: 0.05, falloff: Falloff::Smooth }
    }
}

/// Per-mesh brush acceleration over the bind positions.
pub struct Sculptor {
    pub topo: Topology,
    tree: KdTree,
    members: Vec<Vec<u32>>,
}

impl Sculptor {
    pub fn new(positions: &[[f32; 3]], indices: &[u32]) -> Self {
        let topo = Topology::new(positions, indices, crate::topology::default_weld_eps(positions));
        let tree = KdTree::new(topo.positions.clone());
        let members = topo.members();
        Self { topo, tree, members }
    }

    fn under(&self, center: Vec3, s: &SculptSettings, pressure: f32) -> Vec<(u32, f64)> {
        let r = s.radius.max(1e-12);
        let mut v: Vec<(u32, f64)> = self
            .tree
            .within(center, r)
            .into_iter()
            .map(|w| (w, s.falloff.eval(length(sub(self.topo.positions[w as usize], center)) / r) * f64::from(s.strength.clamp(0.0, 1.0)) * f64::from(pressure.clamp(0.0, 1.0))))
            .filter(|(_, f)| *f > 0.0)
            .collect();
        v.sort_by_key(|x| x.0);
        v
    }

    fn delta(&self, d: &[[f32; 3]], w: u32) -> Vec3 {
        d.get(self.topo.representative[w as usize] as usize).map_or([0.0; 3], |v| v.map(f64::from))
    }

    /// The sculpted (bind + delta) position of welded vertex `w`.
    fn point(&self, d: &[[f32; 3]], w: u32) -> Vec3 {
        add(self.topo.positions[w as usize], self.delta(d, w))
    }

    /// Area-weighted normals of the sculpted surface, per welded vertex.
    fn normals(&self, d: &[[f32; 3]]) -> Vec<Vec3> {
        let mut n = vec![[0.0f64; 3]; self.topo.welded_len()];
        for t in &self.topo.triangles {
            let [a, b, c] = t.map(|w| self.point(d, w));
            let f = cross(sub(b, a), sub(c, a));
            for &w in t {
                n[w as usize] = add(n[w as usize], f);
            }
        }
        n.into_iter().map(|v| bw_math::normalize(v).unwrap_or([0.0; 3])).collect()
    }

    fn mean<F: Fn(u32) -> Vec3>(&self, w: u32, f: F) -> Option<Vec3> {
        let nb = self.topo.neighbours(w);
        if nb.is_empty() {
            return None;
        }
        let sum = nb.iter().fold([0.0; 3], |acc, &o| add(acc, f(o)));
        Some(scale(sum, 1.0 / nb.len() as f64))
    }
}

/// One stroke: the original deltas of every vertex it touched.
#[derive(Debug, Clone, Default)]
pub struct SculptStroke {
    before: BTreeMap<u32, [f32; 3]>,
    /// Grab: the vertices caught at the first dab and their falloff.
    grabbed: Option<Vec<(u32, f64)>>,
    pub dabs: usize,
}

impl SculptStroke {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.before.is_empty()
    }

    fn write(&mut self, sc: &Sculptor, d: &mut [[f32; 3]], w: u32, v: Vec3) {
        let v = v.map(|x| x as f32);
        for &i in &sc.members[w as usize] {
            let Some(slot) = d.get_mut(i as usize) else { continue };
            if *slot != v {
                self.before.entry(i).or_insert(*slot);
                *slot = v;
            }
        }
    }

    /// One Smooth, Inflate or Relax dab at `center` (bind space) with
    /// `pressure` 0..1. Grab strokes use [`SculptStroke::grab`].
    pub fn dab(&mut self, sc: &Sculptor, d: &mut [[f32; 3]], s: &SculptSettings, center: Vec3, pressure: f32) {
        if s.brush == CorrectiveBrush::Grab {
            return;
        }
        let under = sc.under(center, s, pressure);
        if under.is_empty() {
            return;
        }
        self.dabs += 1;
        let normals = matches!(s.brush, CorrectiveBrush::Inflate | CorrectiveBrush::Relax).then(|| sc.normals(d));
        let updates: Vec<(u32, Vec3)> = under
            .iter()
            .filter_map(|&(w, f)| {
                let cur = sc.delta(d, w);
                let step = match s.brush {
                    CorrectiveBrush::Smooth => sub(sc.mean(w, |o| sc.delta(d, o))?, cur),
                    CorrectiveBrush::Inflate => scale(normals.as_ref()?[w as usize], s.radius * f64::from(s.inflate)),
                    CorrectiveBrush::Relax => {
                        let m = sub(sc.mean(w, |o| sc.point(d, o))?, sc.point(d, w));
                        let n = normals.as_ref()?[w as usize];
                        sub(m, scale(n, dot(m, n)))
                    }
                    CorrectiveBrush::Grab => return None,
                };
                Some((w, add(cur, scale(step, f))))
            })
            .collect();
        for (w, v) in updates {
            self.write(sc, d, w, v);
        }
    }

    /// Grab: the first call catches the vertices under the brush at
    /// `center`; every call moves them by `drag` (bind space, since the
    /// last call) scaled by their falloff.
    pub fn grab(&mut self, sc: &Sculptor, d: &mut [[f32; 3]], s: &SculptSettings, center: Vec3, drag: Vec3) {
        let caught = self.grabbed.get_or_insert_with(|| sc.under(center, s, 1.0)).clone();
        self.dabs += 1;
        for (w, f) in caught {
            let v = add(sc.delta(d, w), scale(drag, f));
            self.write(sc, d, w, v);
        }
    }

    /// Vertices whose delta the stroke changed (empty when nothing did).
    pub fn changed(&self, d: &[[f32; 3]]) -> Vec<u32> {
        self.before.iter().filter(|(v, old)| d.get(**v as usize) != Some(*old)).map(|(v, _)| *v).collect()
    }

    /// Undo the stroke in place (cancel while dragging).
    pub fn revert(self, d: &mut [[f32; 3]]) {
        for (v, old) in self.before {
            if let Some(slot) = d.get_mut(v as usize) {
                *slot = old;
            }
        }
    }
}
