//! M5 specialised workflows on the [`Document`] (spec §6.2.1, §6.3.4,
//! §6.4.2, §6.4.3): rigid flood-fill rigging of hard-surface meshes,
//! expressions and their presets, and the T/A rest-pose normaliser. Every
//! edit is one undo step built from existing commands; nothing here
//! depends on the UI.

use crate::document::Document;
use bw_core::Cmd;
use bw_ir::{BoneKey, ConstraintKind, ExpressionCategory, IrExpression, MeshId, SkeletonId};
use bw_rig_engine::expression::{PresetReport, PresetSet, propose_expressions};
use bw_rig_engine::motion::{ReferencePose, normalize_rest_pose};
use bw_skinning::auto::AutoInput;
use bw_skinning::{AutoSettings, rigid::{RigidOptions, RigidTarget, rigid_rig}};
use bw_templates::{AttachOptions, LandmarkPositions, ParamValues, Target, Template, attach_group, generate};

/// What [`Document::auto_rig_creature`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatureRig {
    /// The generated skeleton.
    pub skeleton: SkeletonId,
    /// Its bones, in creation order.
    pub bones: Vec<u32>,
    /// IK/FK blend entries added (one per two-bone IK chain).
    pub ik_fk: usize,
}

fn msg(e: bw_core::CmdError) -> String {
    format!("{}: {}", e.code, e.message)
}

/// What [`Document::rigid_bind`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct RigidSummary {
    pub skeleton: bw_ir::SkeletonId,
    /// Part bones created, in island order.
    pub bones: Vec<u32>,
    /// Islands found (including those that got no bone).
    pub parts: usize,
}

impl Document {
    /// Generate a rig template (spec §6.2.1 Guided Preset, §6.2.5) with
    /// these parameters and placed landmarks, as one undo step. The new
    /// bones become the selection; the generator's notes are kept in
    /// [`Document::notes`]. Returns the number of bones created.
    pub fn generate_template(&mut self, template: &Template, params: &ParamValues, landmarks: &LandmarkPositions, target: Target) -> Result<usize, String> {
        let g = generate(&self.scene, template, params, landmarks, target).map_err(|e| e.to_string())?;
        let n = g.created.len();
        self.apply_tool(Ok(g.into_tool_output()), &[])?;
        Ok(n)
    }

    /// One-click creature auto-rig (roadmap feature 12): generate
    /// `template` as a new skeleton, fit it to `mesh`, bind the mesh with
    /// automatic weights and give every two-bone IK chain of the template a
    /// pure-IK IK/FK blend entry. One undo step; the new bones become the
    /// selection.
    pub fn auto_rig_creature(&mut self, mesh: MeshId, template: &Template, params: &ParamValues, landmarks: &LandmarkPositions, settings: &AutoSettings) -> Result<CreatureRig, String> {
        let mut work = self.scene.clone();
        let g = generate(&work, template, params, landmarks, Target::NewSkeleton { name: template.id.clone() }).map_err(|e| e.to_string())?;
        let skid = g.skeleton;
        let bones = g.created.clone();
        let gen_cmd = g.cmd;
        gen_cmd.clone().apply(&mut work).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let fitted = bw_autorig::fit_skeleton::fit_skeleton(&work, skid, None, &bw_autorig::fit_skeleton::FitOptions::default(), &bw_autorig::Limits::default()).map_err(|e| e.to_string())?;
        let plan = bw_skinning::plan_bind(&work, mesh, skid).map_err(|e| format!("{}: {}", e.code, e.message))?;
        let sk = work.skeleton(skid).ok_or("the generated skeleton is gone")?.clone();
        let input = AutoInput { positions: &plan.positions, indices: &plan.indices, skeleton: &sk, existing: None };
        let out = bw_skinning::auto_weights(&input, settings, &mut |_, _| true).map_err(|e| e.to_string())?;
        let bind = plan.finish(out.weights).map_err(|e| format!("{}: {}", e.code, e.message))?;
        // Every two-bone IK chain gets a pure-IK blend entry, keyed by the
        // chain root (the owner's parent) and tip bone ids.
        let cmds: Vec<Cmd> = work
            .rig
            .constraints
            .iter()
            .filter(|c| c.owner.skeleton == skid && matches!(c.kind, ConstraintKind::TwoBoneIk { .. }))
            .filter_map(|c| {
                let sk = work.skeleton(skid)?;
                let lower = sk.index_of(c.owner.bone)?;
                let parent_index = sk.bones.get(lower)?.parent_index;
                let upper = sk.bones.get(parent_index.max(0) as usize)?;
                Some(Cmd::SetIkFk { upper: BoneKey { skeleton: skid, bone: upper.id }, lower: BoneKey { skeleton: skid, bone: sk.bones[lower].id }, blend: Some(1.0) })
            })
            .collect();
        let ik_fk = cmds.len();
        self.group("auto-rig creature", |doc| {
            doc.run(gen_cmd.clone())?;
            doc.run(fitted.cmd.clone())?;
            doc.run(bind)?;
            for c in &cmds {
                doc.run(c.clone())?;
            }
            Ok(())
        })?;
        let keys: Vec<BoneKey> = bones.iter().map(|&bone| BoneKey { skeleton: skid, bone }).collect();
        self.select_keys(&keys);
        Ok(CreatureRig { skeleton: skid, bones, ik_fk })
    }

    /// Modular creature builder (spec §6.2.1 pillar 2): drop modules of
    /// `template` (and what they carry) onto bone `bone`, as one undo step.
    pub fn attach_template_modules(&mut self, skeleton: bw_ir::SkeletonId, bone: u32, template: &Template, modules: &[&str], params: &ParamValues, options: &AttachOptions) -> Result<usize, String> {
        let g = attach_group(&self.scene, skeleton, bone, template, modules, params, options).map_err(|e| e.to_string())?;
        let n = g.created.len();
        self.apply_tool(Ok(g.into_tool_output()), &[])?;
        Ok(n)
    }

    /// Rigid flood-fill binding (spec §6.2.1 pillar 3): one bone per
    /// connected element of `mesh` at its pivot, 100 % weights, optional
    /// joints; one undo step. The new bones become the selection and the
    /// tool's notes are kept in [`Document::notes`].
    pub fn rigid_bind(&mut self, mesh: MeshId, target: &RigidTarget, options: &RigidOptions) -> Result<RigidSummary, String> {
        let out = rigid_rig(&self.scene, mesh, target, options).map_err(msg)?;
        let label = out.cmd.label();
        let cmd = out.cmd;
        self.group(&label, |d| d.run(cmd))?;
        self.notes = out.notes.iter().map(|n| format!("{}: {}", n.code, n.message)).collect();
        let keys: Vec<BoneKey> = out.created.iter().map(|&bone| BoneKey { skeleton: out.skeleton, bone }).collect();
        self.select_keys(&keys);
        Ok(RigidSummary { skeleton: out.skeleton, bones: out.created, parts: out.parts.len() })
    }

    /// Add or replace an expression (matched by id).
    pub fn set_expression(&mut self, x: IrExpression) -> Result<(), String> {
        self.run(Cmd::SetExpression { id: x.id, expression: Some(x), index: None })
    }

    pub fn remove_expression(&mut self, id: u32) -> Result<(), String> {
        self.run(Cmd::SetExpression { id, expression: None, index: None })
    }

    /// A new empty expression with a unique name derived from `base`.
    pub fn add_expression(&mut self, base: &str, category: ExpressionCategory) -> Result<u32, String> {
        let taken = |n: &str| self.scene.rig.expressions.iter().any(|x| x.name == n);
        let mut name = base.trim().to_string();
        if name.is_empty() {
            name = "expression".into();
        }
        while taken(&name) {
            name = bw_core::rig_tools::next_in_sequence(&name);
        }
        let id = self.scene.rig.next_expression_id();
        let mut x = IrExpression::new(id, name);
        x.category = category;
        self.set_expression(x)?;
        Ok(id)
    }

    /// Bind the ARKit-52 or VRM preset expressions to the meshes' blend
    /// shapes by name (spec §6.4.3) as one undo step. Nothing is guessed:
    /// unmatched and ambiguous presets are in the report (and in
    /// [`Document::notes`]).
    pub fn apply_expression_presets(&mut self, set: PresetSet) -> Result<PresetReport, String> {
        let (proposed, report) = propose_expressions(&self.scene, set);
        let mut notes = vec![report.summary()];
        if !report.unmatched.is_empty() {
            notes.push(format!("No matching blend shape: {}", report.unmatched.join(", ")));
        }
        for a in &report.ambiguous {
            notes.push(format!("'{}' is ambiguous on mesh {}: {} (not bound)", a.preset, a.mesh, a.candidates.join(" / ")));
        }
        if !proposed.is_empty() {
            let cmds = proposed.into_iter().map(|x| Cmd::SetExpression { id: x.id, expression: Some(x), index: None }).collect();
            self.run(Cmd::Batch { label: format!("{} expression presets", set.namespace()), cmds })?;
        }
        self.notes = notes;
        Ok(report)
    }

    /// Facial blendshapes from a face video (roadmap feature 19): analyse the
    /// MP4's frames and create the 52 ARKit blend shapes on `mesh` (the
    /// missing ones with zero deltas to sculpt), plus one clip driving their
    /// weights, one key per frame. One undo step. Returns the summary.
    pub fn generate_face_blendshapes(&mut self, mesh: MeshId, video: &[u8]) -> Result<String, String> {
        let cap = bw_rig_engine::face_capture::analyse_video(video)?;
        let mut name = "face_capture".to_string();
        while self.scene.animations.iter().any(|c| c.name == name) {
            name = bw_core::rig_tools::next_in_sequence(&name);
        }
        let mut added = 0usize;
        let clip_name = name.clone();
        self.group(&format!("Generate face blendshapes from {clip_name}"), |doc| {
            let mi = doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?;
            let mut m = doc.scene.meshes[mi].clone();
            added = 0;
            for n in bw_rig_engine::expression::ARKIT_BLENDSHAPES {
                if !m.blend_shapes.iter().any(|b| b.name == n) {
                    m.blend_shapes.push(bw_ir::IrBlendShape { name: (*n).into(), position_deltas: vec![[0.0; 3]; m.positions.len()], normal_deltas: None, default_weight: 0.0 });
                    added += 1;
                }
            }
            doc.run(Cmd::ReplaceMesh { mesh: m })?;
            let shape_count = doc.scene.meshes[doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?].blend_shapes.len();
            let mut clip = bw_rig_engine::face_capture::weights_to_clip(mesh, shape_count, &cap);
            clip.name = clip_name.clone();
            doc.run(Cmd::SetClip { name: clip_name.clone(), clip: Some(clip), index: None })?;
            Ok(())
        })?;
        Ok(format!(
            "Face capture: {} frames at {:.0} fps; {} ARKit blend shape(s) added, clip '{clip_name}' drives them (one undo step; sculpt the new shapes, then map the ARKit 52 / VRM presets)",
            cap.frames,
            cap.fps,
            added
        ))
    }

    /// Lip sync from audio (roadmap feature 20): analyse a WAV or MP3 and
    /// drive the mouth ARKit shapes on `mesh` with a clip, one key per frame
    /// at 30 fps. The missing mouth and jaw shapes are created (zero deltas
    /// to sculpt). One undo step. Returns the summary.
    pub fn lip_sync_from_audio(&mut self, mesh: MeshId, audio: &[u8]) -> Result<String, String> {
        let cap = bw_rig_engine::lip_sync::analyse_audio(audio)?;
        let mut name = "lip_sync".to_string();
        while self.scene.animations.iter().any(|c| c.name == name) {
            name = bw_core::rig_tools::next_in_sequence(&name);
        }
        let mut added = 0usize;
        let clip_name = name.clone();
        self.group(&format!("Lip sync from {clip_name}"), |doc| {
            let mi = doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?;
            let mut m = doc.scene.meshes[mi].clone();
            added = 0;
            for n in bw_rig_engine::expression::ARKIT_BLENDSHAPES {
                if !(n.starts_with("mouth") || n.starts_with("jaw")) || m.blend_shapes.iter().any(|b| b.name == n) {
                    continue;
                }
                m.blend_shapes.push(bw_ir::IrBlendShape { name: (*n).into(), position_deltas: vec![[0.0; 3]; m.positions.len()], normal_deltas: None, default_weight: 0.0 });
                added += 1;
            }
            doc.run(Cmd::ReplaceMesh { mesh: m })?;
            let shape_count = doc.scene.meshes[doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?].blend_shapes.len();
            let mut clip = bw_rig_engine::face_capture::weights_to_clip(mesh, shape_count, &cap);
            clip.name = clip_name.clone();
            doc.run(Cmd::SetClip { name: clip_name.clone(), clip: Some(clip), index: None })?;
            Ok(())
        })?;
        Ok(format!(
            "Lip sync: {} frames at 30 fps; {} mouth blend shape(s) added, clip '{clip_name}' drives them (one undo step; sculpt the new shapes, then map the ARKit 52 / VRM presets)",
            cap.frames,
            added
        ))
    }

    /// Bone-based facial auto-rig (roadmap feature 21): five face bones
    /// (head, jaw, both eyes, mouth) on `mesh`'s bounding box, every vertex
    /// bound to its nearest face bone, in one undo step. The new bones
    /// become the selection. Returns the number of bones created.
    pub fn auto_rig_face(&mut self, mesh: MeshId) -> Result<usize, String> {
        let rig = bw_autorig::face::face_rig(&self.scene, mesh, &bw_autorig::Limits::default()).map_err(|e| e.to_string())?;
        let n = rig.skeleton.preview.bones.len();
        self.group("auto-rig face", |doc| {
            doc.run(rig.skeleton.cmd.clone())?;
            doc.run(rig.weights.cmd.clone())?;
            Ok(())
        })?;
        let keys: Vec<BoneKey> = self
            .scene
            .skeletons
            .last()
            .map(|sk| sk.bones.iter().map(|b| BoneKey { skeleton: sk.id, bone: b.id }).collect())
            .unwrap_or_default();
        self.select_keys(&keys);
        Ok(n)
    }

    /// Lip sync in the classic 15 visemes (roadmap feature 20): the same
    /// audio, but the clip drives 15 viseme shapes (`sil`, `PP`, ... `O`)
    /// instead of the ARKit-52 mouth set. The missing visemes are created
    /// (zero deltas to sculpt). One undo step. Returns the summary.
    pub fn lip_sync_visemes(&mut self, mesh: MeshId, audio: &[u8]) -> Result<String, String> {
        let cap = bw_rig_engine::lip_sync::analyse_audio_visemes(audio)?;
        let mut name = "lip_sync_visemes".to_string();
        while self.scene.animations.iter().any(|c| c.name == name) {
            name = bw_core::rig_tools::next_in_sequence(&name);
        }
        let mut added = 0usize;
        let clip_name = name.clone();
        self.group(&format!("Lip sync visemes from {clip_name}"), |doc| {
            let mi = doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?;
            let mut m = doc.scene.meshes[mi].clone();
            added = 0;
            for n in bw_rig_engine::lip_sync::VISEMES {
                if m.blend_shapes.iter().any(|b| b.name == *n) {
                    continue;
                }
                m.blend_shapes.push(bw_ir::IrBlendShape { name: (*n).into(), position_deltas: vec![[0.0; 3]; m.positions.len()], normal_deltas: None, default_weight: 0.0 });
                added += 1;
            }
            doc.run(Cmd::ReplaceMesh { mesh: m })?;
            let shape_count = doc.scene.meshes[doc.mesh_index(mesh).ok_or_else(|| "the mesh is gone".to_string())?].blend_shapes.len();
            let mut clip = bw_rig_engine::lip_sync::visemes_to_clip(mesh, shape_count, &cap);
            clip.name = clip_name.clone();
            doc.run(Cmd::SetClip { name: clip_name.clone(), clip: Some(clip), index: None })?;
            Ok(())
        })?;
        Ok(format!(
            "Lip sync (15 visemes): {} frames at 30 fps; {} viseme shape(s) added, clip '{clip_name}' drives them (one undo step; sculpt the new shapes)",
            cap.frames,
            added
        ))
    }

    /// Straighten arm-like limb chains into a T or A rest pose (spec
    /// §6.3.4 A/T-pose normaliser) as one undo step. On a skeleton no
    /// mesh is bound to, the bind pose follows the rest pose; on a bound
    /// skeleton only the rest pose changes (rebind to make it the bind
    /// pose) and a note says so. Returns the number of bones changed.
    pub fn normalize_rest_pose(&mut self, pose: ReferencePose) -> Result<usize, String> {
        let r = normalize_rest_pose(&self.scene, pose);
        let mut notes = r.notes;
        let bound = |sk: bw_ir::SkeletonId| self.scene.meshes.iter().any(|m| m.skin.as_ref().is_some_and(|s| s.skeleton == sk));
        let mut cmds = Vec::with_capacity(r.adjustments.len());
        let mut kept_bind = false;
        for a in &r.adjustments {
            if bound(a.skeleton_id) {
                kept_bind = true;
                cmds.push(Cmd::SetRestTransform { skeleton: a.skeleton_id, bone_id: a.bone_id, rest_local: a.rest_local });
            } else {
                cmds.push(Cmd::SetBoneLocals { skeleton: a.skeleton_id, bone_id: a.bone_id, rest_local: a.rest_local, bind_local: a.rest_local });
            }
        }
        if kept_bind {
            notes.push("The skeleton is bound: only the rest pose changed; rebind to make it the bind pose".into());
        }
        let n = cmds.len();
        if n > 0 {
            let label = match pose {
                ReferencePose::T => "normalise to T-pose",
                ReferencePose::A => "normalise to A-pose",
            };
            self.run(Cmd::Batch { label: label.into(), cmds })?;
        } else {
            notes.push("No arm-like limb chain (Limb role, Left/Right side) needed changing".into());
        }
        self.notes = notes;
        Ok(n)
    }
}
