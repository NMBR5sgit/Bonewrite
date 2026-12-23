//! Weight-paint mode (spec §6.3.3): a working copy of one skinned mesh's
//! weights, the brush, bone locks and the stroke in progress. Dabs change
//! the working copy (shown as a heatmap); releasing the brush commits the
//! whole stroke as one undo step. No UI code.

use crate::document::Document;
use crate::settings::HeatPalette;
use bw_core::Cmd;
use bw_ir::MeshId;
use bw_skinning::Weights;
use bw_skinning::paint::{BrushSettings, Painter, Stroke};

/// What the heatmap shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeatView {
    /// Weight of the active bone.
    #[default]
    ActiveBone,
    /// Problem vertices (validation) and collapse hot spots in red.
    Problems,
}

pub struct WeightPaint {
    pub mesh: MeshId,
    /// Active bone index in the skin's skeleton.
    pub bone: u32,
    pub settings: BrushSettings,
    pub locked: Vec<bool>,
    pub weights: Weights,
    pub view: HeatView,
    /// Vertices drawn red in [`HeatView::Problems`].
    pub flagged: Vec<u32>,
    painter: Painter,
    stroke: Option<Stroke>,
    /// Document revision the working copy matches.
    synced: u64,
    /// Geometry the painter was built from (rebuilt when it changes).
    geometry: (usize, usize),
    /// Bumped whenever the working weights or the view change.
    pub revision: u64,
}

/// Heatmap ramp: 0 blue → cyan → green → yellow → 1 red (linear RGB).
pub fn heat_color(w: f32) -> [f32; 4] {
    crate::settings::heat_color(HeatPalette::Classic, w)
}

impl WeightPaint {
    pub fn new(doc: &Document, mesh: MeshId) -> Result<Self, String> {
        let m = doc.scene.mesh(mesh).ok_or("no such mesh")?;
        let skin = m.skin.as_ref().ok_or("bind the mesh before painting weights")?;
        let sk = doc.scene.skeleton(skin.skeleton).ok_or("the skin's skeleton is missing")?;
        let bone = sk.bones.iter().position(|b| b.deform).unwrap_or(0) as u32;
        let mut painter = Painter::new(&m.positions, &m.indices, sk.bones.len());
        painter.mirror_map = bw_skinning::bones::mirror_bone_map(sk, &doc.scene.rig.symmetry, &bw_skinning::bones::default_name_rules());
        let locked = vec![false; sk.bones.len()];
        painter.locked = locked.clone();
        let radius = {
            let (lo, hi) = bw_skinning::topology::bounds(m.positions.iter().map(|p| bw_skinning::topology::to_f64(*p)));
            (bw_math::length(bw_math::sub(hi, lo)) * 0.05).max(1e-4)
        };
        Ok(Self {
            mesh,
            bone,
            settings: BrushSettings { radius, ..Default::default() },
            locked,
            weights: skin.influences_per_vertex.clone(),
            view: HeatView::ActiveBone,
            flagged: Vec::new(),
            painter,
            stroke: None,
            synced: doc.history.revision(),
            geometry: (m.positions.len(), m.indices.len()),
            revision: 0,
        })
    }

    /// Follow document edits (undo, cleanup ops) between strokes. Returns
    /// `false` when the mesh is gone or no longer skinned.
    pub fn sync(&mut self, doc: &Document) -> bool {
        let Some(m) = doc.scene.mesh(self.mesh) else { return false };
        let Some(skin) = m.skin.as_ref() else { return false };
        let Some(sk) = doc.scene.skeleton(skin.skeleton) else { return false };
        if self.stroke.is_some() || doc.history.revision() == self.synced {
            return true;
        }
        let geometry = (m.positions.len(), m.indices.len());
        if geometry != self.geometry || self.painter.bone_count != sk.bones.len() {
            self.painter = Painter::new(&m.positions, &m.indices, sk.bones.len());
            self.geometry = geometry;
        }
        self.painter.mirror_map = bw_skinning::bones::mirror_bone_map(sk, &doc.scene.rig.symmetry, &bw_skinning::bones::default_name_rules());
        self.locked.resize(sk.bones.len(), false);
        self.bone = self.bone.min(sk.bones.len().saturating_sub(1) as u32);
        self.weights.clone_from(&skin.influences_per_vertex);
        self.synced = doc.history.revision();
        self.revision += 1;
        true
    }

    pub fn painting(&self) -> bool {
        self.stroke.is_some()
    }

    /// One dab at `center` (mesh/skeleton space) with `pressure` 0..1.
    pub fn dab(&mut self, center: [f64; 3], pressure: f32) {
        self.painter.locked.clone_from(&self.locked);
        let st = self.stroke.get_or_insert_with(Stroke::new);
        if self.settings.brush == bw_skinning::paint::Brush::Gradient {
            return; // gradients use `gradient`
        }
        st.dab(&self.painter, &mut self.weights, &self.settings, self.bone, center, pressure);
        self.revision += 1;
    }

    /// Gradient from `start` to `end` (one stroke on its own).
    pub fn gradient(&mut self, start: [f64; 3], end: [f64; 3]) {
        self.painter.locked.clone_from(&self.locked);
        let st = self.stroke.get_or_insert_with(Stroke::new);
        st.gradient(&self.painter, &mut self.weights, &self.settings, self.bone, start, end);
        self.revision += 1;
    }

    /// Commit the stroke as one undo step. Returns vertices changed.
    pub fn end_stroke(&mut self, doc: &mut Document) -> Result<usize, String> {
        let Some(st) = self.stroke.take() else { return Ok(0) };
        let label = format!("paint {}", self.settings.brush.label().to_lowercase());
        let r = match st.finish(self.mesh, &self.weights) {
            Some(Cmd::SetInfluences { mesh, vertices }) => {
                let n = vertices.len();
                doc.run(Cmd::Batch { label, cmds: vec![Cmd::SetInfluences { mesh, vertices }] }).map(|_| n)
            }
            _ => Ok(0),
        };
        self.synced = doc.history.revision();
        if r.is_err() {
            // Rejected: show what the document has.
            self.synced = u64::MAX;
            self.sync(doc);
        }
        r
    }

    /// Abandon the stroke (Esc while dragging; `skin_panel::paint_input`).
    pub fn cancel_stroke(&mut self) {
        if let Some(st) = self.stroke.take() {
            st.revert(&mut self.weights);
            self.revision += 1;
        }
    }

    /// Per-vertex heatmap colours.
    pub fn colors(&self) -> Vec<[f32; 4]> {
        self.colors_with(HeatPalette::Classic)
    }

    /// Per-vertex heatmap colours in the chosen palette.
    pub fn colors_with(&self, palette: HeatPalette) -> Vec<[f32; 4]> {
        match self.view {
            HeatView::ActiveBone => self.weights.iter().map(|l| crate::settings::heat_color(palette, bw_skinning::ops::weight_of(l, self.bone))).collect(),
            HeatView::Problems => {
                let (flag, rest) = crate::settings::problem_colors(palette);
                let mut c = vec![rest; self.weights.len()];
                for &v in &self.flagged {
                    if let Some(x) = c.get_mut(v as usize) {
                        *x = flag;
                    }
                }
                c
            }
        }
    }
}
