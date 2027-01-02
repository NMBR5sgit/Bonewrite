//! Skinning on the document (spec §6.3): bind, automatic weights, cleanup
//! operations, transfer, envelopes and validation. Every edit is one undo
//! step and every automatic decision lands in a fidelity report. No UI.

use crate::document::{BoneRef, Document};
use bw_core::{Cmd, FidelityReport};
use bw_ir::{Envelope, Influence, MeshId, SkeletonId};
use bw_skinning::auto::AutoInput;
use bw_skinning::ops::{self, MirrorDirection, OpStats, TransferSource, Weights};
use bw_skinning::{AutoOutput, AutoSettings, BindPlan, Note, SkinCheck, Topology};

/// Name of the skinning reports in the report window.
pub const SKIN_REPORT: &str = "bonewrite-skinning";

/// A cleanup operation over a skinned mesh's weights.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WeightOp {
    Normalize,
    /// Keep the N strongest influences.
    Limit(usize),
    /// Remove influences below the threshold.
    Prune(f32),
    Smooth { iterations: usize, factor: f32 },
    /// Copy one side onto the other across the rig's symmetry plane.
    Mirror(MirrorDirection),
}

impl WeightOp {
    pub fn label(&self) -> &'static str {
        match self {
            WeightOp::Normalize => "normalize weights",
            WeightOp::Limit(_) => "limit influences",
            WeightOp::Prune(_) => "prune weights",
            WeightOp::Smooth { .. } => "smooth weights",
            WeightOp::Mirror(_) => "mirror weights",
        }
    }
}

/// Region recompute: vertices whose strongest influence is one of
/// `bones` (bone indices).
pub fn region_of(weights: &[Vec<Influence>], bones: &[u32]) -> Vec<bool> {
    weights.iter().map(|l| l.iter().max_by(|a, b| a.weight.total_cmp(&b.weight).then(b.bone_index.cmp(&a.bone_index))).is_some_and(|i| bones.contains(&i.bone_index))).collect()
}

impl Document {
    pub fn mesh_index(&self, id: MeshId) -> Option<usize> {
        self.scene.meshes.iter().position(|m| m.id == id)
    }

    /// The mesh of the selected node.
    pub fn selected_mesh(&self) -> Option<MeshId> {
        self.node(self.selected_node()?)?.mesh
    }

    /// The skeleton a mesh is (or would be) bound to: its skin's skeleton,
    /// else the skeleton of the selected bone, else the first skeleton.
    pub fn skin_skeleton_for(&self, mesh: MeshId) -> Option<SkeletonId> {
        if let Some(s) = self.scene.mesh(mesh).and_then(|m| m.skin.as_ref()) {
            return Some(s.skeleton);
        }
        if let Some(b) = self.selected_bone() {
            return self.scene.skeletons.get(b.skeleton).map(|s| s.id);
        }
        self.scene.skeletons.first().map(|s| s.id)
    }

    /// Current weights of a skinned mesh.
    pub fn weights(&self, mesh: MeshId) -> Option<&Weights> {
        self.scene.mesh(mesh)?.skin.as_ref().map(|s| &s.influences_per_vertex)
    }

    /// Record skinning notes as a fidelity report.
    pub fn push_skin_report(&mut self, operation: &str, notes: &[Note]) {
        let mut r = FidelityReport::new(operation, SKIN_REPORT);
        for n in notes {
            n.add_to(&mut r);
        }
        self.reports.push(r);
    }

    /// Finish a bind plan with `weights` as one undo step and report.
    pub fn finish_bind(&mut self, plan: BindPlan, weights: Weights, mut notes: Vec<Note>) -> Result<(), String> {
        let mut all = plan.notes.clone();
        all.append(&mut notes);
        let cmd = plan.finish(weights).map_err(|e| format!("{}: {}", e.code, e.message))?;
        self.run(cmd)?;
        self.push_skin_report("bind", &all);
        Ok(())
    }

    /// Bind `mesh` to `skeleton` with automatic weights, synchronously (the
    /// Studio runs the same steps on a worker thread). With
    /// `keep_existing`, usable imported weights are kept instead.
    pub fn bind_auto(&mut self, mesh: MeshId, skeleton: SkeletonId, settings: &AutoSettings, keep_existing: bool) -> Result<Option<AutoOutput>, String> {
        let plan = bw_skinning::plan_bind(&self.scene, mesh, skeleton).map_err(|e| format!("{}: {}", e.code, e.message))?;
        if keep_existing && let Some(w) = plan.existing.clone() {
            let note = Note::new(bw_core::Category::Read, "BIND_KEPT_WEIGHTS", "existing skin weights kept");
            self.finish_bind(plan, w, vec![note])?;
            return Ok(None);
        }
        let sk = self.scene.skeleton(skeleton).ok_or("no such skeleton")?.clone();
        let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: plan.existing.as_deref() };
        let out = bw_skinning::auto_weights(&input, settings, &mut |_, _| true).map_err(|e| e.to_string())?;
        self.finish_bind(plan, out.weights.clone(), out.notes.clone())?;
        Ok(Some(out))
    }

    pub fn unbind(&mut self, mesh: MeshId) -> Result<(), String> {
        if self.weights(mesh).is_none() {
            return Err("the mesh is not skinned".into());
        }
        self.run(bw_skinning::unbind(mesh))
    }

    /// Rebuild the rig of skinned mesh `mesh` after a mesh change (roadmap
    /// feature 9): re-fit the bound skeleton to the mesh's current geometry
    /// (bones keep their identity, hierarchy and constraints), re-capture the
    /// inverse bind matrices and recompute automatic weights. One undo step.
    /// Returns how many vertices changed weights.
    pub fn rebuild_rig(&mut self, mesh: MeshId, settings: &AutoSettings) -> Result<usize, String> {
        let m = self.scene.mesh(mesh).ok_or("no such mesh")?;
        let skid = m.skin.as_ref().ok_or("the mesh is not skinned")?.skeleton;
        let old: Vec<Vec<Influence>> = self.weights(mesh).map(|w| w.to_vec()).unwrap_or_default();
        // The fit refuses bound skeletons: fit an unbound copy of the scene.
        let mut work = self.scene.clone();
        work.meshes.iter_mut().find(|x| x.id == mesh).expect("checked above").skin = None;
        let fitted = bw_autorig::fit_skeleton::fit_skeleton(&work, skid, None, &bw_autorig::fit_skeleton::FitOptions::default(), &bw_autorig::Limits::default()).map_err(|e| e.to_string())?;
        fitted.cmd.clone().apply(&mut work).map_err(|e| e.to_string())?;
        // Re-bind on the fitted skeleton with fresh automatic weights.
        let plan = bw_skinning::plan_bind(&work, mesh, skid).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let sk = work.skeleton(skid).ok_or("the skeleton is gone")?.clone();
        let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: None };
        let out = bw_skinning::auto_weights(&input, settings, &mut |_, _| true).map_err(|e| e.to_string())?;
        let cmd = plan.finish(out.weights.clone()).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let changed = bw_skinning::ops::diff(&old, &out.weights).len();
        self.group("Rebuild rig on mesh", |doc| {
            doc.run(bw_skinning::unbind(mesh))?;
            doc.run(fitted.cmd.clone())?;
            doc.run(cmd.clone())?;
            Ok(())
        })?;
        self.push_skin_report("rebuild rig", &[]);
        Ok(changed)
    }

    /// Rib bones from the body's shape (ADR-0086), then automatic weights
    /// again on every mesh bound to `skeleton`, the ribs' share going to the
    /// spine bone each rib hangs on. For a body with no rib geometry, whose
    /// chest the automatic weights gave to the shoulders (owner report,
    /// 1.12.7: it bulged whenever the arms rose). One undo step. Returns the
    /// summary.
    pub fn add_body_ribcage(&mut self, skeleton: SkeletonId) -> Result<String, String> {
        let index = self.scene.skeletons.iter().position(|s| s.id == skeleton).ok_or("no such skeleton")?;
        // Only the meshes bound to the skeleton, solved as one surface.
        let bound: Vec<MeshId> = self.scene.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton)).map(|m| m.id).collect();
        if bound.is_empty() {
            return Err("no mesh is bound to the skeleton".into());
        }
        let mut work = self.scene.clone();
        work.meshes.retain(|m| bound.contains(&m.id));
        let rep = bw_rig_engine::ribcage::add_surface_ribcage(&mut work, skeleton).map_err(|e| e.to_string())?;
        let rb = bw_skinning::transplant_bind::rebind_transplanted(&mut work, skeleton, None)?;
        let skins: Vec<(MeshId, Option<bw_ir::IrSkinBinding>)> = work.meshes.iter().map(|m| (m.id, m.skin.clone())).collect();
        let bones: usize = rep.ribs.iter().map(|r| r.segments.len()).sum();
        let label = "Add ribcage from body shape".to_string();
        self.run(Cmd::Batch { label, cmds: vec![Cmd::RestoreSkeleton { id: skeleton, index, skeleton: Some(work.skeletons[index].clone()), skins: skins.clone() }] })?;
        let summary = format!(
            "Ribcage from the body shape: {} rib(s), {bones} bone(s) on {}; {} vertices on {} mesh(es) re-weighted",
            rep.ribs.len(),
            rep.ribs.iter().map(|r| r.parent.as_str()).collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", "),
            rb.vertices,
            skins.len()
        );
        self.push_skin_report("add ribcage", &[Note::new(bw_core::Category::Read, "RIBCAGE_FROM_SURFACE", summary.clone())]);
        Ok(summary)
    }

    /// Breast, glute and belly jiggle bones with springs (ADR-0082) on the
    /// meshes bound to `skeleton`, each taking a smooth share of the trunk
    /// weight over its soft mass. One undo step; `Err` when the skeleton
    /// already has them or lacks the humanoid bones. Returns the summary.
    pub fn add_soft_tissue(&mut self, skeleton: SkeletonId) -> Result<String, String> {
        let index = self.scene.skeletons.iter().position(|s| s.id == skeleton).ok_or("no such skeleton")?;
        let bound: Vec<MeshId> = self.scene.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton)).map(|m| m.id).collect();
        if bound.is_empty() {
            return Err("no mesh is bound to the skeleton".into());
        }
        let mut work = self.scene.clone();
        work.meshes.retain(|m| bound.contains(&m.id));
        let before = work.rig.constraints.len();
        let rep = bw_skinning::soft_tissue::add_soft_tissue(&mut work, skeleton, &bw_skinning::soft_tissue::SoftTissueOptions::default())?;
        if rep.bones.is_empty() {
            return Err("no soft mass found on the body".into());
        }
        let skins: Vec<(MeshId, Option<bw_ir::IrSkinBinding>)> = work.meshes.iter().map(|m| (m.id, m.skin.clone())).collect();
        let mut cmds = vec![Cmd::RestoreSkeleton { id: skeleton, index, skeleton: Some(work.skeletons[index].clone()), skins }];
        cmds.extend(work.rig.constraints[before..].iter().map(|c| Cmd::AddConstraint { constraint: c.clone(), index: None }));
        self.run(Cmd::Batch { label: "Add soft tissue".into(), cmds })?;
        let summary = format!(
            "Soft tissue: {} spring bone(s) ({}); {} vertices weighted",
            rep.bones.len(),
            rep.bones.iter().map(|b| format!("{} on {}", b.name, b.parent)).collect::<Vec<_>>().join(", "),
            rep.bones.iter().map(|b| b.vertices).sum::<usize>()
        );
        self.push_skin_report("add soft tissue", &[Note::new(bw_core::Category::Read, "SOFT_TISSUE_ADDED", summary.clone())]);
        Ok(summary)
    }

    /// The pelvic opening (ADR-0089) on the meshes bound to `skeleton`: a
    /// blend shape per side that parts the walls between the legs, set by a
    /// pose driver on each thigh. The weights do not change. One undo step;
    /// `Err` when the body already has it, lacks the humanoid bones or no
    /// opening is found. Returns the summary.
    pub fn add_pelvic_soft_tissue(&mut self, skeleton: SkeletonId) -> Result<String, String> {
        self.scene.skeletons.iter().position(|s| s.id == skeleton).ok_or("no such skeleton")?;
        let mut work = self.scene.clone();
        let rep = bw_skinning::pelvic::add_pelvic_soft_tissue(&mut work, skeleton, &bw_skinning::pelvic::PelvicOptions::default())?;
        let mut cmds: Vec<Cmd> = work
            .meshes
            .iter()
            .filter(|m| m.blend_shapes.iter().any(|b| bw_skinning::pelvic::SHAPES.contains(&b.name.as_str())))
            .map(|m| Cmd::ReplaceMesh { mesh: m.clone() })
            .collect();
        let old = self.scene.rig.pose_drivers.len();
        cmds.extend(work.rig.pose_drivers[old..].iter().map(|d| Cmd::SetPoseDriver { id: d.id, driver: Some(d.clone()), index: None }));
        cmds.extend(work.animations.iter().filter(|c| rep.widened_clips.contains(&c.name)).map(|c| Cmd::SetClip { name: c.name.clone(), clip: Some(c.clone()), index: None }));
        self.run(Cmd::Batch { label: "Add pelvic soft tissue".into(), cmds })?;
        let summary = format!(
            "Pelvic soft tissue: {} wall vertices; shapes {} ({} vertices) and {} ({} vertices), driven by {} and {}, up to {:.1} mm a side",
            rep.walls,
            rep.sides[0].shape,
            rep.sides[0].vertices,
            rep.sides[1].shape,
            rep.sides[1].vertices,
            rep.sides[0].thigh,
            rep.sides[1].thigh,
            rep.sides[0].max_delta.max(rep.sides[1].max_delta) * 1000.0
        );
        self.push_skin_report("add pelvic soft tissue", &[Note::new(bw_core::Category::Read, "PELVIC_SOFT_TISSUE_ADDED", summary.clone())]);
        Ok(summary)
    }

    /// The pelvic opening driven by two bones the rigger drew at it
    /// (ADR-0090): they hang from the hips, widen along her left-right axis
    /// as the thighs spread, and take weight only from bones moving as the
    /// hips. Replaces the ADR-0089 shapes and drivers when the body has
    /// them. One undo step; `Err` (nothing changed) when the bones are
    /// unusable or no opening is found. Returns the summary.
    pub fn drive_pelvic_bones(&mut self, skeleton: SkeletonId, bones: [u32; 2]) -> Result<String, String> {
        let index = self.scene.skeletons.iter().position(|s| s.id == skeleton).ok_or("no such skeleton")?;
        let mut work = self.scene.clone();
        let rep = bw_skinning::pelvic_bones::drive_pelvic_bones(&mut work, skeleton, bones, &bw_skinning::pelvic_bones::PelvicBonesOptions::default())?;
        let mut cmds: Vec<Cmd> = self.scene.rig.pose_drivers.iter().filter(|d| rep.removed_drivers.contains(&d.name)).map(|d| Cmd::SetPoseDriver { id: d.id, driver: None, index: None }).collect();
        let skins: Vec<(MeshId, Option<bw_ir::IrSkinBinding>)> = work.meshes.iter().filter(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == skeleton)).map(|m| (m.id, m.skin.clone())).collect();
        cmds.push(Cmd::RestoreSkeleton { id: skeleton, index, skeleton: Some(work.skeletons[index].clone()), skins });
        for (old, new) in self.scene.meshes.iter().zip(&work.meshes) {
            if old.blend_shapes != new.blend_shapes {
                cmds.push(Cmd::ReplaceMesh { mesh: new.clone() });
            }
        }
        cmds.extend(work.animations.iter().filter(|c| rep.narrowed_clips.contains(&c.name)).map(|c| Cmd::SetClip { name: c.name.clone(), clip: Some(c.clone()), index: None }));
        cmds.extend(work.rig.pose_drivers.iter().filter(|d| bw_skinning::pelvic_bones::DRIVERS.contains(&d.name.as_str())).map(|d| Cmd::SetPoseDriver { id: d.id, driver: Some(d.clone()), index: None }));
        self.run(Cmd::Batch { label: "Drive pelvic opening with bones".into(), cmds })?;
        let cm = |m: f64| m * 100.0;
        let mut summary = format!(
            "Pelvic bones: {} and {} widen up to {:.1}x sideways, driven by {} and {} (half each); {} + {} vertices take weight from {}",
            rep.bones[0].name,
            rep.bones[1].name,
            rep.scale,
            rep.thighs[0],
            rep.thighs[1],
            rep.bones[0].vertices,
            rep.bones[1].vertices,
            std::iter::once("hips".to_string()).chain(rep.donors.iter().cloned()).collect::<Vec<_>>().join(", ")
        );
        for b in rep.bones.iter().filter(|b| b.head_moved > 0.0) {
            summary += &format!("; {} was outside the skin: its head slid {:.1} cm back along it to just inside", b.name, cm(b.head_moved));
        }
        for b in rep.bones.iter().filter(|b| b.length_after < b.length_before - 1e-9) {
            summary += &format!("; {} shortened from {:.1} to {:.1} cm to end inside the body", b.name, cm(b.length_before), cm(b.length_after));
        }
        if rep.removed_shapes > 0 || !rep.removed_drivers.is_empty() {
            summary += &format!("; replaced the pelvic_open shapes on {} mesh(es) and {} driver(s)", rep.removed_shapes, rep.removed_drivers.len());
        }
        if rep.limited > 0 {
            summary += &format!("; {} vertices already on 4 bones left as they were", rep.limited);
        }
        self.push_skin_report("drive pelvic opening with bones", &[Note::new(bw_core::Category::Read, "PELVIC_BONES_DRIVEN", summary.clone())]);
        Ok(summary)
    }

    /// Re-capture inverse bind matrices from the current bind pose.
    pub fn rebind_matrices(&mut self, mesh: MeshId) -> Result<(), String> {
        let cmd = bw_skinning::bind::rebind_matrices(&self.scene, mesh).map_err(|e| format!("{}: {}", e.code, e.message))?;
        self.run(cmd)
    }

    /// Replace a skinned mesh's weights with `new` (only changed vertices
    /// are stored), as one undo step. Returns how many vertices changed.
    pub fn set_weights(&mut self, mesh: MeshId, new: &[Vec<Influence>], label: &str) -> Result<usize, String> {
        let old = self.weights(mesh).ok_or("the mesh is not skinned")?;
        if old.len() != new.len() {
            return Err(format!("{} weight lists for {} vertices", new.len(), old.len()));
        }
        let vertices = ops::diff(old, new);
        let n = vertices.len();
        if n > 0 {
            self.run(Cmd::Batch { label: label.into(), cmds: vec![Cmd::SetInfluences { mesh, vertices }] })?;
        }
        Ok(n)
    }

    /// Run a cleanup operation (`locked`: per bone index).
    pub fn weight_op(&mut self, mesh: MeshId, op: WeightOp, locked: &[bool]) -> Result<OpStats, String> {
        let m = self.scene.mesh(mesh).ok_or("no such mesh")?;
        let skin = m.skin.as_ref().ok_or("the mesh is not skinned")?;
        let sk = self.scene.skeleton(skin.skeleton).ok_or("the skin's skeleton is missing")?;
        let nb = sk.bones.len();
        let mut w = skin.influences_per_vertex.clone();
        let st = match op {
            WeightOp::Normalize => ops::normalize(&mut w, None, locked, nb),
            WeightOp::Limit(n) => ops::limit(&mut w, n.max(1), None, locked, nb),
            WeightOp::Prune(t) => ops::prune(&mut w, t, None, locked, nb),
            WeightOp::Smooth { iterations, factor } => {
                let topo = Topology::new(&m.positions, &m.indices, bw_skinning::topology::default_weld_eps(&m.positions));
                ops::smooth(&mut w, &topo, None, iterations, factor, locked, nb)
            }
            WeightOp::Mirror(dir) => {
                let sym = self.scene.rig.symmetry.clone();
                let map = bw_skinning::bones::mirror_bone_map(sk, &sym, &bw_skinning::bones::default_name_rules());
                let (lo, hi) = bw_skinning::topology::bounds(m.positions.iter().map(|p| bw_skinning::topology::to_f64(*p)));
                let tol = (bw_math::length(bw_math::sub(hi, lo)) * 0.01).max(sym.tolerance);
                ops::mirror(&mut w, &m.positions, &sym, dir, &map, tol, locked)
            }
        };
        self.set_weights(mesh, &w, op.label())?;
        let mut notes = vec![Note::new(bw_core::Category::Read, "SKIN_OP", format!("{}: {} vertex(es) changed, {} influence(s) removed", op.label(), st.changed.len(), st.removed))];
        if !st.failed.is_empty() {
            notes.push(Note::new(bw_core::Category::Warning, "SKIN_OP_INCOMPLETE", format!("{} vertex(es) could not be fixed (locked weights or no mirror match)", st.failed.len())));
        }
        self.push_skin_report(op.label(), &notes);
        Ok(st)
    }

    /// Bind `dst` to `src`'s skeleton with weights transferred from `src`
    /// (closest surface point, barycentric). Both live in that skeleton's
    /// space after binding, so no extra alignment is needed.
    pub fn transfer_weights(&mut self, src: MeshId, dst: MeshId, max_distance: f64) -> Result<OpStats, String> {
        if src == dst {
            return Err("source and destination are the same mesh".into());
        }
        let s = self.scene.mesh(src).ok_or("no source mesh")?;
        let skin = s.skin.as_ref().ok_or("the source mesh is not skinned")?;
        let skeleton = skin.skeleton;
        let nb = self.scene.skeleton(skeleton).ok_or("the source skeleton is missing")?.bones.len();
        let plan = bw_skinning::plan_bind(&self.scene, dst, skeleton).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let map: Vec<Option<u32>> = (0..nb as u32).map(Some).collect();
        let mut w: Weights = plan.existing.clone().unwrap_or_else(|| vec![Vec::new(); plan.positions.len()]);
        let st = ops::transfer(&TransferSource { positions: &s.positions, indices: &s.indices, weights: &skin.influences_per_vertex }, &map, &plan.positions, &mut w, None, max_distance, nb);
        let mut notes = vec![Note::new(bw_core::Category::Read, "SKIN_TRANSFER", format!("weights transferred from '{}' to {} vertex(es)", s.name, st.changed.len()))];
        if !st.failed.is_empty() {
            // Vertices out of reach take their nearest bone so the skin is valid.
            let sk = self.scene.skeleton(skeleton).ok_or("the source skeleton is missing")?;
            let segs: Vec<_> = bw_skinning::bones::bind_segments(sk).into_iter().filter(|b| b.deform).collect();
            for &v in &st.failed {
                let p = bw_skinning::topology::to_f64(plan.positions[v as usize]);
                if w[v as usize].is_empty()
                    && let Some(b) = segs.iter().min_by(|a, b| bw_skinning::bones::seg_distance(p, a).total_cmp(&bw_skinning::bones::seg_distance(p, b)))
                {
                    w[v as usize] = vec![Influence { bone_index: b.index, weight: 1.0 }];
                }
            }
            notes.push(Note::new(bw_core::Category::Approximated, "SKIN_TRANSFER_UNREACHED", format!("{} vertex(es) farther than {max_distance} from the source took their nearest bone", st.failed.len())));
        }
        self.finish_bind(plan, w, notes)?;
        Ok(st)
    }

    /// Set (or clear, `None` = derived from the length) a bone's envelope.
    pub fn set_envelope(&mut self, b: BoneRef, env: Option<Envelope>) -> Result<(), String> {
        if env.is_some_and(|e| !e.is_valid()) {
            return Err("envelope radii and falloff must be finite and ≥ 0".into());
        }
        self.edit_props(&[b], |p| p.envelope = env)
    }

    /// Validation panel data for a skinned mesh.
    pub fn check_skin(&self, mesh: MeshId, limit: usize) -> Option<SkinCheck> {
        let m = self.scene.mesh(mesh)?;
        let skin = m.skin.as_ref()?;
        let sk = self.scene.skeleton(skin.skeleton)?;
        Some(bw_skinning::check_skin(&skin.influences_per_vertex, m.positions.len(), sk, limit))
    }

    /// Collapse hot spots under the ±90° stress poses: `(vertex, bone)`.
    pub fn stress_test(&self, mesh: MeshId) -> Option<Vec<(u32, u32)>> {
        let m = self.scene.mesh(mesh)?;
        let skin = m.skin.as_ref()?;
        let sk = self.scene.skeleton(skin.skeleton)?;
        Some(bw_skinning::validate::collapse_hotspots(sk, &m.positions, &m.indices, &skin.influences_per_vertex, Default::default()))
    }
}
