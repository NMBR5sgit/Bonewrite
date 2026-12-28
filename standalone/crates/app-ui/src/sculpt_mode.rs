//! Corrective sculpt mode (ADR-0078 slice 2): a working copy of one
//! corrective blend shape's deltas, the brush and the stroke in progress.
//! Dabs change the working copy (the viewport shows it); releasing the
//! brush commits the whole stroke as one undo step. Only shapes a pose
//! driver sets can be sculpted. No UI code.

use crate::document::Document;
use bw_core::Cmd;
use bw_ir::{IrScene, MeshId};
use bw_skinning::sculpt::{SculptSettings, SculptStroke, Sculptor};

pub struct CorrectiveSculpt {
    pub mesh: MeshId,
    pub shape: String,
    pub settings: SculptSettings,
    /// Working bind-space deltas of the shape.
    pub deltas: Vec<[f32; 3]>,
    sculptor: Sculptor,
    stroke: Option<SculptStroke>,
    synced: u64,
    geometry: (usize, usize),
    /// Bumped whenever the working deltas change.
    pub revision: u64,
}

/// True when a pose driver sets `shape` on `mesh`.
pub fn is_corrective(scene: &IrScene, mesh: MeshId, shape: &str) -> bool {
    scene.rig.pose_drivers.iter().flat_map(|d| &d.poses).flat_map(|p| &p.morphs).any(|m| m.mesh == mesh && m.shape == shape)
}

impl CorrectiveSculpt {
    pub fn new(doc: &Document, mesh: MeshId, shape: &str) -> Result<Self, String> {
        let m = doc.scene.mesh(mesh).ok_or("no such mesh")?;
        if m.skin.is_none() {
            return Err("the mesh is not skinned".into());
        }
        let b = m.blend_shapes.iter().find(|b| b.name == shape).ok_or("no such blend shape")?;
        if !is_corrective(&doc.scene, mesh, shape) {
            return Err(format!("'{shape}' is not a corrective shape: only shapes a pose driver sets can be sculpted"));
        }
        let radius = {
            let (lo, hi) = bw_skinning::topology::bounds(m.positions.iter().map(|p| bw_skinning::topology::to_f64(*p)));
            (bw_math::length(bw_math::sub(hi, lo)) * 0.05).max(1e-4)
        };
        let mut deltas = b.position_deltas.clone();
        deltas.resize(m.positions.len(), [0.0; 3]);
        Ok(Self {
            mesh,
            shape: shape.into(),
            settings: SculptSettings { radius, ..Default::default() },
            deltas,
            sculptor: Sculptor::new(&m.positions, &m.indices),
            stroke: None,
            synced: doc.history.revision(),
            geometry: (m.positions.len(), m.indices.len()),
            revision: 0,
        })
    }

    /// Follow document edits (undo) between strokes. `false` when the
    /// shape is gone or no longer a corrective.
    pub fn sync(&mut self, doc: &Document) -> bool {
        let Some(m) = doc.scene.mesh(self.mesh) else { return false };
        let Some(b) = m.blend_shapes.iter().find(|b| b.name == self.shape) else { return false };
        if m.skin.is_none() || !is_corrective(&doc.scene, self.mesh, &self.shape) {
            return false;
        }
        if self.stroke.is_some() || doc.history.revision() == self.synced {
            return true;
        }
        let geometry = (m.positions.len(), m.indices.len());
        if geometry != self.geometry {
            self.sculptor = Sculptor::new(&m.positions, &m.indices);
            self.geometry = geometry;
        }
        self.deltas.clone_from(&b.position_deltas);
        self.deltas.resize(m.positions.len(), [0.0; 3]);
        self.synced = doc.history.revision();
        self.revision += 1;
        true
    }

    pub fn sculpting(&self) -> bool {
        self.stroke.is_some()
    }

    /// One Smooth/Inflate/Relax dab at `center` (bind space).
    pub fn dab(&mut self, center: [f64; 3], pressure: f32) {
        let st = self.stroke.get_or_insert_with(SculptStroke::new);
        st.dab(&self.sculptor, &mut self.deltas, &self.settings, center, pressure);
        self.revision += 1;
    }

    /// Grab: catch the vertices at `center` on the first call, move them
    /// by `drag` (bind space).
    pub fn grab(&mut self, center: [f64; 3], drag: [f64; 3]) {
        let st = self.stroke.get_or_insert_with(SculptStroke::new);
        st.grab(&self.sculptor, &mut self.deltas, &self.settings, center, drag);
        self.revision += 1;
    }

    /// The scene to draw while a stroke is open (the working deltas in
    /// place); `None` when the document already shows them.
    pub fn view_scene(&self, scene: &IrScene) -> Option<IrScene> {
        self.stroke.as_ref()?;
        let mut s = scene.clone();
        let m = s.meshes.iter_mut().find(|m| m.id == self.mesh)?;
        m.blend_shapes.iter_mut().find(|b| b.name == self.shape)?.position_deltas.clone_from(&self.deltas);
        Some(s)
    }

    /// Commit the stroke as one undo step. Returns vertices changed.
    pub fn end_stroke(&mut self, doc: &mut Document) -> Result<usize, String> {
        let Some(st) = self.stroke.take() else { return Ok(0) };
        let n = st.changed(&self.deltas).len();
        let r = if n == 0 {
            Ok(0)
        } else {
            let mut m = doc.scene.mesh(self.mesh).cloned().ok_or("the mesh is gone")?;
            match m.blend_shapes.iter_mut().find(|b| b.name == self.shape) {
                Some(b) => {
                    b.position_deltas.clone_from(&self.deltas);
                    let label = format!("sculpt corrective {}", self.settings.brush.label().to_lowercase());
                    doc.run(Cmd::Batch { label, cmds: vec![Cmd::ReplaceMesh { mesh: m }] }).map(|_| n)
                }
                None => Err("the shape is gone".into()),
            }
        };
        self.synced = doc.history.revision();
        if r.is_err() {
            self.synced = u64::MAX;
            self.sync(doc);
        }
        self.revision += 1;
        r
    }

    /// Abandon the stroke (Esc while dragging).
    pub fn cancel_stroke(&mut self) {
        if let Some(st) = self.stroke.take() {
            st.revert(&mut self.deltas);
            self.revision += 1;
        }
    }
}
