//! The Rig panel (spec §6.2.2–§6.2.4): bone tools, batch bone properties,
//! symmetry, constraints, attributes, selection sets and pose mode. Every
//! button goes through [`Document`](crate::document::Document) commands,
//! so each action is one undo step and works the same headless.

use super::Studio;
use crate::document::BoneRef;
use crate::pose_mode::PoseMode;
use bw_core::rig_tools::{self, COMPONENT_TYPES, CONSTRAINT_TYPES, RIG_COMPONENTS, RenameRule, head_of, next_in_sequence, tail_of};
use bw_ir::{BoneKey, BoneRole, BoneShape, BoneSide, IrAttribute, IrConstraint, IrScene, Range, SkeletonId, Target};
use bw_math::{Vec3, add, normalize, scale, sub};
use eframe::egui;

const AXES: [(&str, Vec3); 3] = [("X", [1.0, 0.0, 0.0]), ("Y", [0.0, 1.0, 0.0]), ("Z", [0.0, 0.0, 1.0])];
const SIDES: [BoneSide; 4] = [BoneSide::None, BoneSide::Left, BoneSide::Right, BoneSide::Center];
const ROLES: [BoneRole; 12] = [
    BoneRole::Free,
    BoneRole::Root,
    BoneRole::Spine,
    BoneRole::Limb,
    BoneRole::Digit,
    BoneRole::Tail,
    BoneRole::Wing,
    BoneRole::Jaw,
    BoneRole::Eye,
    BoneRole::Wheel,
    BoneRole::Piston,
    BoneRole::Hinge,
];
const SHAPES: [BoneShape; 9] =
    [BoneShape::Octahedral, BoneShape::Stick, BoneShape::Sphere, BoneShape::Box, BoneShape::Circle, BoneShape::Square, BoneShape::Diamond, BoneShape::Arrow, BoneShape::Custom];

/// Parse custom bone-shape points: a flat list of `x,y,z` floats separated
/// by commas, spaces or `;`, chunked into triples (leftovers dropped).
fn parse_custom_points(text: &str) -> Vec<[f32; 3]> {
    text.split([';', ' ', '\n', '\t', ','])
        .filter(|s| !s.trim().is_empty())
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect::<Vec<f32>>()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| [c[0], c[1], c[2]])
        .collect()
}

/// Rig panel inputs that are not scene data.
pub(crate) struct RigUi {
    pub new_length: f64,
    pub split_parts: u32,
    pub roll_deg: f64,
    pub align_axis: usize,
    /// Joint-limit arcs in the viewport (roadmap feature 27).
    pub show_limits: bool,
    pub chain_count: u32,
    pub radial_count: u32,
    pub radial_axis: usize,
    pub radial_center: Vec3,
    pub rename: RenameRule,
    pub set_name: String,
    /// Bone collection (roadmap feature 15): which collection to rename and
    /// the new name.
    pub rename_index: usize,
    pub rename_to: String,
    pub attr_name: String,
    pub constraint_type: usize,
    /// Selected rig component (roadmap feature 10).
    pub component_type: usize,
    /// Selected bone-chain component (roadmap feature 11) and its segment
    /// count (0: the preset default).
    pub rig_component_type: usize,
    pub rig_component_count: u32,
    /// JSON being edited for one constraint's settings.
    pub json: Option<(u32, String)>,
    /// Pose library (roadmap feature 4): the name for the next saved pose
    /// and the blend weight applied poses.
    pub pose_name: String,
    pub pose_blend: f32,
}

impl Default for RigUi {
    fn default() -> Self {
        Self {
            new_length: 0.25,
            split_parts: 2,
            roll_deg: 15.0,
            align_axis: 2,
            show_limits: false,
            chain_count: 3,
            radial_count: 4,
            radial_axis: 1,
            radial_center: [0.0; 3],
            rename: RenameRule { find: String::new(), replace: String::new(), template: "{name}".into() },
            set_name: String::new(),
            rename_index: 0,
            rename_to: String::new(),
            attr_name: String::new(),
            constraint_type: 0,
            component_type: 0,
            rig_component_type: 0,
            rig_component_count: 0,
            json: None,
            pose_name: String::new(),
            pose_blend: 1.0,
        }
    }
}

/// Head and tail of a bone in skeleton space (rest pose).
pub fn bone_ends(scene: &IrScene, b: BoneRef) -> Option<(Vec3, Vec3)> {
    let sk = scene.skeletons.get(b.skeleton)?;
    let w = *sk.world_rest_matrices().get(b.bone)?;
    Some((head_of(&w), tail_of(&w, sk.bones[b.bone].length)))
}

/// A bone name not used in skeleton `index`, derived from `base`.
pub fn unique_bone_name(scene: &IrScene, index: usize, base: &str) -> String {
    let taken = |n: &str| scene.skeletons.get(index).is_some_and(|s| s.bones.iter().any(|b| b.name == n));
    let mut name = base.to_string();
    while taken(&name) {
        name = next_in_sequence(&name);
    }
    name
}

impl Studio {
    /// Enter or leave pose mode. Leaving discards the pose (it is not
    /// scene data).
    pub fn set_pose_mode(&mut self, on: bool) {
        if on == self.pose.is_some() {
            return;
        }
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        if on {
            self.draw_off();
        }
        self.pose = on.then(|| PoseMode::new(&self.doc.scene));
        self.status = if on { "Pose mode: transforms move the pose; constraints are evaluated".into() } else { "Rig mode: transforms edit the rest pose".into() };
    }

    pub(crate) fn drag_tx(&mut self, label: &str, widget: egui::Id) {
        self.doc.begin_edit(label);
        self.buffers.tx_widget = Some(widget);
    }

    fn tool(&mut self, r: Result<rig_tools::ToolOutput, bw_core::CmdError>, moved: &[BoneKey]) {
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let r = self.doc.apply_tool(r, moved);
        if r.is_ok() && !self.doc.notes.is_empty() {
            self.status = format!("Done with {} note(s), see the Rig panel", self.doc.notes.len());
        }
        self.edit(r);
    }

    pub(crate) fn rig_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Rig");
        ui.horizontal(|ui| {
            let mut pose = self.pose.is_some();
            if ui.checkbox(&mut pose, "Pose mode").on_hover_text("Move bones in a test pose with constraints evaluated (not saved)").changed() {
                self.set_pose_mode(pose);
            }
            if ui.checkbox(&mut self.bone_heat, "Bone heat").on_hover_text("Colour skinned meshes by the selected bone's weight (viewport heatmap, no paint mode)").changed() {
                self.bone_heat_cache = None;
                self.update_heatmap();
            }
            ui.checkbox(&mut self.rig.show_limits, "Show limits").on_hover_text("Draw the joint-limit range of every limited bone as arcs about its local axes (viewport overlay)");
            if self.bone_heat {
                let mut mode = self.bone_heat_mode;
                egui::ComboBox::from_id_salt("bone_heat_mode").selected_text(mode.label()).show_ui(ui, |ui| {
                    for m in crate::bone_heat::BoneHeatMode::ALL {
                        ui.selectable_value(&mut mode, m, m.label());
                    }
                });
                if mode != self.bone_heat_mode {
                    self.bone_heat_mode = mode;
                    self.bone_heat_cache = None;
                    self.update_heatmap();
                }
            }
            if ui.button("New skeleton").clicked() {
                let name = format!("skeleton_{}", self.doc.scene.skeletons.len() + 1);
                let r = self.doc.new_skeleton(&name, self.rig.new_length).map(|_| ());
                self.edit(r);
                if let Some(b) = self.doc.selected_bone() {
                    self.expanded_skeletons.insert(b.skeleton);
                }
            }
            let skeleton = self.doc.selected_bone().map(|b| b.skeleton).or((!self.doc.scene.skeletons.is_empty()).then_some(0));
            if ui
                .add_enabled(skeleton.is_some(), egui::Button::new("Save as template…"))
                .on_hover_text("Save the selected bone's skeleton as a user template (Workflows > Templates), with chosen joints as landmarks")
                .clicked()
                && let Some(s) = skeleton
            {
                self.open_save_template(s);
            }
        });
        if let Some(p) = &mut self.pose {
            if ui.button("Reset pose").on_hover_text("Every bone back to its rest transform").clicked() {
                p.reset(&self.doc.scene);
            }
            if ui
                .button("Settle physics")
                .on_hover_text("Physics-assisted posing: settle the spring bones onto the current pose (gravity droop and spring relaxation applied once) and keep the result as the working pose")
                .clicked()
            {
                if p.settle_physics(&self.doc.scene) {
                    self.status = "Springs settled onto the pose (physics-assisted posing)".to_string();
                } else {
                    self.status = "No spring bones in the scene".to_string();
                }
            }
            ui.horizontal(|ui| {
                ui.label("Test pose:");
                for preset in [crate::test_pose::TestPosePreset::Action, crate::test_pose::TestPosePreset::TPose, crate::test_pose::TestPosePreset::Relaxed] {
                    if ui.button(preset.label()).on_hover_text("Flex the mapped bones (Pose mode)").clicked() {
                        let n = crate::test_pose::apply(p, &self.doc.scene, preset);
                        self.status = format!("{} bone(s) flexed into {}", n, preset.label());
                    }
                }
            });
            if let Some(s) = &self.constraint_stats {
                ui.label(format!("Constraints: {} applied, {} skipped, {} out of reach", s.applied, s.skipped, s.unreached.len()));
                for (id, prob) in &s.problems {
                    let name = self.doc.scene.rig.constraint(*id).map_or("?", |c| c.name.as_str());
                    ui.colored_label(ui.visuals().warn_fg_color, format!("'{name}': {prob:?}"));
                }
            }
        }
        egui::CollapsingHeader::new("Pose library").default_open(false).show(ui, |ui| self.pose_library_section(ui));
        let selected = self.doc.selected_bones();
        if !selected.is_empty() {
            ui.label(format!("{} bone(s) selected (Ctrl+click to add)", selected.len()));
        }
        egui::CollapsingHeader::new("Bone tools").default_open(true).show(ui, |ui| self.tools_section(ui));
        if !selected.is_empty() {
            egui::CollapsingHeader::new("Bone properties").default_open(true).show(ui, |ui| self.props_section(ui, &selected));
        }
        egui::CollapsingHeader::new("Symmetry").default_open(true).show(ui, |ui| self.symmetry_section(ui));
        if let Some(&active) = selected.first() {
            egui::CollapsingHeader::new("Constraints").default_open(true).show(ui, |ui| self.constraints_section(ui, active));
            egui::CollapsingHeader::new("Pose drivers").default_open(true).show(ui, |ui| self.pose_drivers_section(ui, active));
        }
        egui::CollapsingHeader::new("Attributes").default_open(true).show(ui, |ui| self.attributes_section(ui));
        egui::CollapsingHeader::new("Selection sets").default_open(true).show(ui, |ui| self.sets_section(ui));
    }

    fn pose_library_section(&mut self, ui: &mut egui::Ui) {
        let in_pose = self.pose.is_some();
        let tip = if in_pose { "Capture the pose mode FK pose" } else { "Enter Pose mode first" };
        ui.horizontal(|ui| {
            let mut name = std::mem::take(&mut self.rig.pose_name);
            ui.add(egui::TextEdit::singleline(&mut name).hint_text("pose name").desired_width(120.0));
            self.rig.pose_name = name;
            let name = self.rig.pose_name.trim().to_string();
            if ui.add_enabled(in_pose && !name.is_empty(), egui::Button::new("Save pose")).on_hover_text(tip).clicked() {
                let fk = self.pose.as_ref().map(|p| p.fk.clone());
                if let Some(fk) = fk {
                    let r = self.doc.save_pose(&name, &fk).map(|_| ());
                    self.edit(r);
                    self.rig.pose_name.clear();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Apply blend");
            ui.add_enabled(in_pose, egui::Slider::new(&mut self.rig.pose_blend, 0.0..=1.0));
        });
        let ids: Vec<u32> = self.doc.scene.rig.pose_library.iter().map(|p| p.id).collect();
        if ids.is_empty() {
            ui.weak("No saved poses.");
        }
        for id in ids {
            let name = self.doc.library_pose(id).map(|p| p.name.clone()).unwrap_or_default();
            let n = self.doc.scene.rig.pose_library.iter().find(|p| p.id == id).map(|p| p.bones.len()).unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label(format!("{name} ({n} bones)"));
                if ui.add_enabled(in_pose, egui::Button::new("Apply")).on_hover_text("Blend the pose mode toward this pose").clicked()
                    && let Some(p) = self.doc.library_pose(id).cloned()
                    && let Some(pose) = &mut self.pose
                {
                    pose.apply_library(&self.doc.scene, &p, self.rig.pose_blend);
                }
                if ui.small_button("Delete").on_hover_text("Remove this saved pose").clicked() {
                    let r = self.doc.remove_library_pose(id);
                    self.edit(r);
                }
            });
        }
    }

    fn tools_section(&mut self, ui: &mut egui::Ui) {
        let Some(active) = self.doc.selected_bone() else {
            ui.label("Select a bone, or create a skeleton, to use the bone tools.");
            return;
        };
        let (Some(key), Some(bone), Some((head, tail))) = (self.doc.bone_key(active), self.doc.bone(active).cloned(), bone_ends(&self.doc.scene, active)) else { return };
        let sk: SkeletonId = key.skeleton;
        let dir = normalize(sub(tail, head)).unwrap_or([0.0, 1.0, 0.0]);
        let len = self.rig.new_length;
        let parent_id = usize::try_from(bone.parent_index).ok().and_then(|p| self.doc.scene.skeletons[active.skeleton].bones.get(p)).map(|p| p.id);
        let (_, ids) = self.doc.selected_in_active_skeleton().unwrap_or((sk, vec![key.bone]));

        ui.horizontal(|ui| {
            ui.label("New bone length");
            ui.add(egui::DragValue::new(&mut self.rig.new_length).speed(0.01).range(0.001..=1000.0));
        });
        ui.horizontal_wrapped(|ui| {
            let name = unique_bone_name(&self.doc.scene, active.skeleton, &next_in_sequence(&bone.name));
            if ui.button("Add child").on_hover_text("New bone from this bone's tail").clicked() {
                let r = rig_tools::add_bone(&self.doc.scene, sk, Some(key.bone), &name, tail, add(tail, scale(dir, len)));
                self.tool(r, &[]);
            }
            if ui.button("Add sibling").on_hover_text("New bone under the same parent, beside this one").clicked() {
                let h = add(head, [len * 0.5, 0.0, 0.0]);
                let r = rig_tools::add_bone(&self.doc.scene, sk, parent_id, &name, h, add(h, scale(dir, len)));
                self.tool(r, &[]);
            }
            if ui.button("Add root").on_hover_text("New root bone in this skeleton").clicked() {
                let h = add(head, [len, 0.0, 0.0]);
                let r = rig_tools::add_bone(&self.doc.scene, sk, None, &name, h, add(h, [0.0, len, 0.0]));
                self.tool(r, &[]);
            }
            if ui.button("Extrude").on_hover_text("Continue this bone with a child of the same length").clicked() {
                let r = rig_tools::extrude(&self.doc.scene, sk, key.bone, None);
                self.tool(r, &[]);
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut self.rig.chain_count).range(1..=256).prefix("× "));
            if ui.button("Chain").on_hover_text("Connected chain continuing from the tail").clicked() {
                let pts: Vec<Vec3> = (0..=self.rig.chain_count).map(|k| add(tail, scale(dir, len * k as f64))).collect();
                let base = unique_bone_name(&self.doc.scene, active.skeleton, &format!("{}_chain", bone.name));
                let r = rig_tools::chain_through_points(&self.doc.scene, sk, Some(key.bone), &base, &pts);
                self.tool(r, &[]);
            }
            ui.add(egui::DragValue::new(&mut self.rig.split_parts).range(2..=256).prefix("÷ "));
            if ui.button("Split").clicked() {
                let r = rig_tools::split_bone(&self.doc.scene, sk, key.bone, self.rig.split_parts);
                self.tool(r, &[]);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(parent_id.is_some(), egui::Button::new("Merge into parent")).clicked() {
                let r = rig_tools::merge_into_parent(&self.doc.scene, sk, key.bone);
                self.tool(r, &[]);
            }
            if ui.button("Align to children").clicked() {
                let r = rig_tools::align_to_children(&self.doc.scene, sk, key.bone);
                self.tool(r, &[key]);
            }
            let two = ids.len() == 2;
            if ui.add_enabled(two, egui::Button::new("Reverse chain")).on_hover_text("Select the chain root, then Ctrl+click its tip").clicked() {
                let r = rig_tools::reverse_chain(&self.doc.scene, sk, ids[0], ids[1]);
                self.tool(r, &[]);
            }
            if ui.button("Delete (Del)").clicked() {
                self.delete_selected();
            }
        });
        ui.horizontal(|ui| {
            ui.label("Roll");
            ui.add(egui::DragValue::new(&mut self.rig.roll_deg).speed(1.0).suffix("°"));
            for (t, sign) in [("−", -1.0), ("+", 1.0)] {
                if ui.button(t).on_hover_text("Roll about the bone axis").clicked() {
                    let r = rig_tools::roll_bone(&self.doc.scene, sk, key.bone, sign * self.rig.roll_deg.to_radians());
                    self.tool(r, &[key]);
                }
            }
            egui::ComboBox::from_id_salt("align_axis").width(40.0).selected_text(AXES[self.rig.align_axis].0).show_ui(ui, |ui| {
                for (i, (n, _)) in AXES.iter().enumerate() {
                    ui.selectable_value(&mut self.rig.align_axis, i, *n);
                }
            });
            if ui.button("Align roll").on_hover_text("Roll so local +Z points along the axis").clicked() {
                let r = rig_tools::align_roll(&self.doc.scene, sk, key.bone, AXES[self.rig.align_axis].1);
                self.tool(r, &[key]);
            }
        });
        // Pivot editing in skeleton space.
        egui::Grid::new("bone_ends").num_columns(4).show(ui, |ui| {
            for (label, p, is_head) in [("Head", head, true), ("Tail", tail, false)] {
                ui.label(label);
                let mut v = p;
                let mut changed = None;
                for (axis, x) in ["X", "Y", "Z"].iter().zip(v.iter_mut()) {
                    let r = ui.add(egui::DragValue::new(x).speed(0.005).max_decimals(5)).on_hover_text(format!("{label} {axis} (skeleton space)"));
                    if r.changed() {
                        changed = Some(r.id);
                    }
                }
                ui.end_row();
                if let Some(id) = changed
                    && self.pose.is_none()
                {
                    self.drag_tx(if is_head { "move head" } else { "move tail" }, id);
                    let out = if is_head { rig_tools::move_head(&self.doc.scene, sk, key.bone, v) } else { rig_tools::move_tail(&self.doc.scene, sk, key.bone, v) };
                    let r = self.doc.apply_tool(out, &[key]);
                    self.edit(r);
                }
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Mirror selected").on_hover_text("Copy the selected subtrees across the symmetry plane").clicked() {
                let r = rig_tools::mirror_bones(&self.doc.scene, sk, &ids);
                self.tool(r, &[]);
            }
            if ui.button("Auto-pair").on_hover_text("Pair bones that mirror each other within the tolerance").clicked() {
                let r = rig_tools::auto_pair_symmetry(&self.doc.scene, sk);
                self.tool(r, &[]);
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut self.rig.radial_count).range(2..=360).prefix("× "));
            egui::ComboBox::from_id_salt("radial_axis").width(40.0).selected_text(AXES[self.rig.radial_axis].0).show_ui(ui, |ui| {
                for (i, (n, _)) in AXES.iter().enumerate() {
                    ui.selectable_value(&mut self.rig.radial_axis, i, *n);
                }
            });
            for x in &mut self.rig.radial_center {
                ui.add(egui::DragValue::new(x).speed(0.01)).on_hover_text("Radial centre (skeleton space)");
            }
            if ui.button("Radial array").on_hover_text("Copies of the subtree rotated about the axis through the centre").clicked() {
                let r = rig_tools::radial_array(&self.doc.scene, sk, key.bone, self.rig.radial_count, AXES[self.rig.radial_axis].1, self.rig.radial_center);
                self.tool(r, &[]);
            }
        });
        ui.separator();
        egui::Grid::new("rename").num_columns(2).show(ui, |ui| {
            ui.label("Find");
            ui.text_edit_singleline(&mut self.rig.rename.find);
            ui.end_row();
            ui.label("Replace");
            ui.text_edit_singleline(&mut self.rig.rename.replace);
            ui.end_row();
            ui.label("Template").on_hover_text("{name}, {n}, {n2}, {n3}, {side}");
            ui.text_edit_singleline(&mut self.rig.rename.template);
            ui.end_row();
        });
        if ui.button(format!("Rename {} bone(s)", ids.len())).clicked() {
            let r = rig_tools::batch_rename(&self.doc.scene, sk, &ids, &self.rig.rename);
            self.tool(r, &[]);
        }
        for n in &self.doc.notes {
            ui.colored_label(ui.visuals().warn_fg_color, format!("note: {n}"));
        }
    }

    fn props_section(&mut self, ui: &mut egui::Ui, selected: &[BoneRef]) {
        let Some(bone) = self.doc.bone(selected[0]).cloned() else { return };
        let many = selected.len() > 1;
        if many {
            ui.label(format!("Changes apply to all {} selected bones", selected.len()));
        }
        let partner = bone.symmetry_partner.and_then(|p| self.doc.scene.skeletons[selected[0].skeleton].bones.iter().find(|b| b.id == p)).map_or("none".to_string(), |b| b.name.clone());
        let mut r: Option<Result<(), String>> = None;
        egui::Grid::new("bone_props").num_columns(2).show(ui, |ui| {
            ui.label("Deform");
            let mut deform = bone.deform;
            if ui.checkbox(&mut deform, "").on_hover_text("Off for animator controls").changed() {
                r = Some(self.doc.edit_props(selected, |p| p.deform = deform));
            }
            ui.end_row();
            ui.label("Side");
            let mut side = bone.side;
            egui::ComboBox::from_id_salt("side").selected_text(format!("{side:?}")).show_ui(ui, |ui| {
                for s in SIDES {
                    ui.selectable_value(&mut side, s, format!("{s:?}"));
                }
            });
            if side != bone.side {
                r = Some(self.doc.edit_props(selected, |p| p.side = side));
            }
            ui.end_row();
            ui.label("Role");
            let mut role = bone.role;
            egui::ComboBox::from_id_salt("role").selected_text(format!("{role:?}")).show_ui(ui, |ui| {
                for s in &ROLES {
                    ui.selectable_value(&mut role, *s, format!("{s:?}"));
                }
            });
            if role != bone.role {
                r = Some(self.doc.edit_props(selected, |p| p.role = role));
            }
            ui.end_row();
            ui.label("Length");
            let mut len = bone.length;
            let resp = ui.add(egui::DragValue::new(&mut len).speed(0.005).range(0.0..=1.0e6));
            if resp.changed() {
                self.drag_tx("bone length", resp.id);
                r = Some(self.doc.edit_props(selected, |p| p.length = len));
            }
            ui.end_row();
            ui.label("Shape");
            let mut shape = bone.display.shape;
            egui::ComboBox::from_id_salt("shape").selected_text(format!("{shape:?}")).show_ui(ui, |ui| {
                for s in SHAPES {
                    ui.selectable_value(&mut shape, s, format!("{s:?}"));
                }
            });
            if shape != bone.display.shape {
                r = Some(self.doc.edit_props(selected, |p| p.display.shape = shape));
            }
            ui.end_row();
            if bone.display.shape == BoneShape::Custom {
                ui.label("Shape points");
                let mut text = bone.display.custom.iter().map(|p| format!("{},{},{}", p[0], p[1], p[2])).collect::<Vec<_>>().join("; ");
                let resp = ui.text_edit_multiline(&mut text).on_hover_text("Bone-local points (1 = bone length), consecutive pairs are line segments: 'x,y,z; x,y;z; ...' (Enter to apply)");
                if resp.lost_focus() {
                    let pts = parse_custom_points(&text);
                    r = Some(self.doc.edit_props(selected, |p| p.display.custom.clone_from(&pts)));
                }
                ui.end_row();
            }
            ui.label("Shape size");
            let mut size = bone.display.size;
            let resp = ui.add(egui::DragValue::new(&mut size).speed(0.01).range(0.01..=100.0));
            if resp.changed() {
                self.drag_tx("shape size", resp.id);
                r = Some(self.doc.edit_props(selected, |p| p.display.size = size));
            }
            ui.end_row();
            ui.label("Colour");
            ui.horizontal(|ui| {
                let mut custom = bone.display.color.is_some();
                if ui.checkbox(&mut custom, "custom").changed() {
                    let c = custom.then_some([0.9, 0.3, 0.3, 1.0]);
                    r = Some(self.doc.edit_props(selected, |p| p.display.color = c));
                }
                if let Some(mut c) = bone.display.color
                    && ui.color_edit_button_rgba_unmultiplied(&mut c).changed()
                {
                    r = Some(self.doc.edit_props(selected, |p| p.display.color = Some(c)));
                }
            });
            ui.end_row();
            ui.label("Hidden");
            let mut hidden = bone.display.hidden;
            if ui.checkbox(&mut hidden, "").on_hover_text("Hidden bones are neither drawn nor pickable").changed() {
                r = Some(self.doc.edit_props(selected, |p| p.display.hidden = hidden));
            }
            ui.end_row();
            ui.label("Collections");
            let mut text = bone.display.collections.join(", ");
            let resp = ui.text_edit_singleline(&mut text).on_hover_text("Comma-separated (Enter to apply)");
            if resp.lost_focus() {
                let list: Vec<String> = text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                r = Some(self.doc.edit_props(selected, |p| p.display.collections.clone_from(&list)));
            }
            ui.end_row();
            ui.label("Tags");
            let mut text = bone.semantic_tags.join(", ");
            if ui.text_edit_singleline(&mut text).on_hover_text("Semantic tags, comma-separated").lost_focus() {
                let list: Vec<String> = text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
                r = Some(self.doc.edit_props(selected, |p| p.semantic_tags.clone_from(&list)));
            }
            ui.end_row();
            ui.label("Roll");
            ui.label(format!("{:.2}°", bone.roll.to_degrees()));
            ui.end_row();
            ui.label("Partner");
            ui.label(partner);
            ui.end_row();
        });
        if let Some(r) = r {
            self.edit(r);
        }
    }

    fn symmetry_section(&mut self, ui: &mut egui::Ui) {
        let mut s = self.doc.scene.rig.symmetry.clone();
        let axis = AXES.iter().position(|(_, a)| *a == s.normal);
        let mut widget = None;
        egui::Grid::new("symmetry").num_columns(2).show(ui, |ui| {
            ui.label("Plane normal");
            egui::ComboBox::from_id_salt("sym_axis").selected_text(axis.map_or("custom", |i| AXES[i].0)).show_ui(ui, |ui| {
                for (n, a) in AXES {
                    ui.selectable_value(&mut s.normal, a, n);
                }
            });
            ui.end_row();
            ui.label("Offset");
            let r = ui.add(egui::DragValue::new(&mut s.offset).speed(0.005));
            if r.changed() {
                widget = Some(r.id);
            }
            ui.end_row();
            ui.label("Tolerance");
            let r = ui.add(egui::DragValue::new(&mut s.tolerance).speed(0.0005).range(0.0..=10.0).max_decimals(5));
            if r.changed() {
                widget = Some(r.id);
            }
            ui.end_row();
            ui.label("Linked edits");
            ui.checkbox(&mut s.linked, "").on_hover_text("Editing a bone moves its mirror partner too");
            ui.end_row();
        });
        if let Some(id) = widget {
            self.drag_tx("symmetry", id);
        }
        if s != self.doc.scene.rig.symmetry {
            let r = self.doc.set_symmetry(s);
            self.edit(r);
        }
    }

    fn constraints_section(&mut self, ui: &mut egui::Ui, active: BoneRef) {
        let Some(key) = self.doc.bone_key(active) else { return };
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("constraint_type").selected_text(CONSTRAINT_TYPES[self.rig.constraint_type]).show_ui(ui, |ui| {
                for (i, t) in CONSTRAINT_TYPES.iter().enumerate() {
                    ui.selectable_value(&mut self.rig.constraint_type, i, *t);
                }
            });
            if ui.button("Add").on_hover_text("Target: the second selected bone, else a point at the tail").clicked() {
                let r = self.doc.add_constraint(CONSTRAINT_TYPES[self.rig.constraint_type]).map(|_| ());
                self.edit(r);
            }
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("component_type").selected_text(COMPONENT_TYPES[self.rig.component_type]).show_ui(ui, |ui| {
                for (i, t) in COMPONENT_TYPES.iter().enumerate() {
                    ui.selectable_value(&mut self.rig.component_type, i, *t);
                }
            });
            if ui.button("Add component").on_hover_text("One-click mechanical component: wheel (rotation about the axle, driven by the second selected bone), piston (translation along the bone, driven by the second selected bone), hinge (rotation about a pin, ±90°) or look_at (aims at the second selected bone)").clicked() {
                let r = self.doc.add_component(COMPONENT_TYPES[self.rig.component_type]).map(|_| ());
                self.edit(r);
            }
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("rig_component_type").selected_text(RIG_COMPONENTS[self.rig.rig_component_type]).show_ui(ui, |ui| {
                for (i, t) in RIG_COMPONENTS.iter().enumerate() {
                    ui.selectable_value(&mut self.rig.rig_component_type, i, *t);
                }
            });
            ui.label("Bones");
            ui.add(egui::DragValue::new(&mut self.rig.rig_component_count).range(0..=20).speed(0.1).prefix(""));
            if ui.button("Add chain").on_hover_text("A bone-chain component continuing the selected bone: leg, arm, spine, tail, wing, tentacle, finger, jaw, neck or ear, with its hinges and springs. 0 bones uses the preset default").clicked() {
                let count = (self.rig.rig_component_count > 0).then_some(self.rig.rig_component_count);
                let r = self.doc.add_rig_component(RIG_COMPONENTS[self.rig.rig_component_type], count).map(|_| ());
                self.edit(r);
            }
        });
        if ui
            .button("Add jiggle bone")
            .on_hover_text("A child bone from the middle of this one with a spring (secondary motion: it lags, bounces and droops, baked into keys on export). Weight it to the soft part it should move.")
            .clicked()
        {
            let r = rig_tools::add_jiggle_bone(&self.doc.scene, key.skeleton, key.bone);
            self.tool(r, &[]);
        }
        let owned: Vec<IrConstraint> = self.doc.scene.rig.constraints.iter().filter(|c| c.owner == key).cloned().collect();
        if owned.is_empty() {
            ui.label("No constraints on this bone.");
        }
        let second = self.doc.selected_bones().get(1).and_then(|b| self.doc.bone_key(*b));
        for c in owned {
            ui.push_id(("constraint", c.id), |ui| self.constraint_row(ui, c, second));
        }
    }

    /// IK/FK blend slider and snap buttons for a two-bone IK constraint
    /// (roadmap feature 2). The chain root is the owner's parent.
    fn ik_fk_row(&mut self, ui: &mut egui::Ui, c: &IrConstraint) {
        let Some(sk) = self.doc.scene.skeletons.iter().find(|k| k.id == c.owner.skeleton).cloned() else { return };
        let Some(owner) = sk.bones.get(c.owner.bone as usize) else { return };
        let Some(parent) = (owner.parent_index >= 0).then_some(owner.parent_index as u32) else { return };
        let upper = BoneKey { skeleton: c.owner.skeleton, bone: sk.bones[parent as usize].id };
        let blend = self.doc.scene.rig.ik_fk.iter().find(|e| e.upper == upper && e.lower == c.owner).map_or(1.0, |e| e.blend);
        let mut b = blend;
        let r = ui.add(egui::Slider::new(&mut b, 0.0..=1.0).text("IK/FK"));
        if r.changed() {
            let res = self.doc.set_ik_fk(upper, c.owner, Some(b));
            self.edit(res);
            self.drag_tx("ik/fk blend", r.id);
        }
        ui.horizontal(|ui| {
            if ui.button("Snap to FK").on_hover_text("Blend fully to the animated (FK) pose").clicked() {
                let res = self.doc.set_ik_fk(upper, c.owner, Some(0.0));
                self.edit(res);
            }
            if ui.button("Snap to IK").on_hover_text("Blend fully to the IK constraint").clicked() {
                let res = self.doc.set_ik_fk(upper, c.owner, Some(1.0));
                self.edit(res);
            }
            if ui
                .button("Snap target to FK tail")
                .on_hover_text("Move the IK target to the chain tip's bind-pose tail (skeleton space)")
                .clicked()
            {
                let mut c2 = c.clone();
                if let bw_ir::ConstraintKind::TwoBoneIk { target, .. } = &mut c2.kind {
                    let m = sk.world_bind_matrices()[c.owner.bone as usize];
                    *target = Target::Point { position: tail_of(&m, sk.bones[c.owner.bone as usize].length) };
                }
                let res = self.doc.set_constraint(c2);
                self.edit(res);
            }
        });
    }

    /// Stretch-to-length toggle, max-stretch slider and squash checkbox for
    /// a two-bone IK constraint (roadmap feature 14). The chain root is the
    /// owner's parent.
    fn stretch_row(&mut self, ui: &mut egui::Ui, c: &IrConstraint) {
        let Some(sk) = self.doc.scene.skeletons.iter().find(|k| k.id == c.owner.skeleton).cloned() else { return };
        let Some(owner) = sk.bones.get(c.owner.bone as usize) else { return };
        let Some(parent) = (owner.parent_index >= 0).then_some(owner.parent_index as u32) else { return };
        let upper = BoneKey { skeleton: c.owner.skeleton, bone: sk.bones[parent as usize].id };
        let entry = self.doc.scene.rig.stretch.iter().find(|e| e.upper == upper && e.lower == c.owner).cloned();
        let mut on = entry.is_some();
        let mut max = entry.as_ref().map_or(1.5, |e| e.max);
        let mut squash = entry.as_ref().is_some_and(|e| e.squash);
        let set = |this: &mut Self, on: bool, max: f32, squash: bool| {
            let res = this.doc.set_stretch(upper, c.owner, on.then_some(bw_ir::IrStretch { upper, lower: c.owner, max, squash }));
            this.edit(res);
        };
        ui.horizontal(|ui| {
            if ui.checkbox(&mut on, "Stretch").on_hover_text("When the IK target is out of reach, the chain stretches along its bones instead of the target clamping").changed() {
                set(self, on, max, squash);
            }
            if on {
                let r = ui.add(egui::Slider::new(&mut max, 1.0..=3.0).text("max"));
                let (changed, id) = (r.changed(), r.id);
                r.on_hover_text("Maximum total stretch factor (1 = rest length)");
                if changed {
                    set(self, true, max, squash);
                    self.drag_tx("stretch max", id);
                }
                if ui.checkbox(&mut squash, "Squash").on_hover_text("Preserve volume: the bones thin as they stretch").changed() {
                    set(self, true, max, squash);
                }
            }
        });
    }

    /// Space switching for a `child_of` constraint (roadmap feature 3): pick
    /// the active space, add or remove spaces. Switching snaps the bone to
    /// the chosen space on the next evaluation.
    fn child_of_row(&mut self, ui: &mut egui::Ui, spaces: &mut Vec<Target>, offsets: &mut Vec<bw_math::Trs>, active: &mut u32) {
        let n = spaces.len();
        if n == 0 {
            ui.weak("No spaces.");
            return;
        }
        let idx = (*active as usize).min(n - 1);
        let name_of = |t: &Target| -> String {
            match t {
                Target::Bone { skeleton, bone } => self
                    .doc
                    .scene
                    .skeletons
                    .iter()
                    .find(|k| k.id == *skeleton)
                    .and_then(|k| k.bones.iter().find(|b| b.id == *bone))
                    .map_or_else(|| format!("bone #{bone}"), |b| b.name.clone()),
                Target::Node { node } => format!("node #{node}"),
                Target::Point { .. } => "point".to_string(),
            }
        };
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("childof_space").selected_text(name_of(&spaces[idx])).show_ui(ui, |ui| {
                for (i, s) in spaces.iter().enumerate() {
                    ui.selectable_value(active, i as u32, name_of(s));
                }
            });
            if ui.small_button("+").on_hover_text("Add a space (a copy of the current one)").clicked() && n < 8 {
                spaces.push(spaces[idx]);
                offsets.push(offsets[idx]);
            }
            if ui.small_button("−").on_hover_text("Remove the active space").clicked() && n > 1 {
                spaces.remove(idx);
                offsets.remove(idx);
                *active = (*active).min(spaces.len() as u32 - 1);
            }
        });
    }

    fn constraint_row(&mut self, ui: &mut egui::Ui, c: IrConstraint, second: Option<BoneKey>) {
        let mut edited = c.clone();
        let mut act: Option<Result<(), String>> = None;
        ui.separator();
        ui.horizontal(|ui| {
            ui.checkbox(&mut edited.enabled, "").on_hover_text("Enabled");
            ui.strong(&c.name);
            ui.label(format!("({})", c.kind.type_name()));
        });
        let r = ui.add(egui::Slider::new(&mut edited.influence, 0.0..=1.0).text("influence"));
        if r.changed() {
            self.drag_tx("constraint influence", r.id);
        }
        if matches!(edited.kind, bw_ir::ConstraintKind::TwoBoneIk { .. }) {
            self.ik_fk_row(ui, &c);
            self.stretch_row(ui, &c);
        }
        if let bw_ir::ConstraintKind::Spring { stiffness, damping, mass, gravity, rotation_limit, translation_limit } = &mut edited.kind {
            let mut drags: Vec<egui::Response> = vec![
                ui.add(egui::Slider::new(stiffness, 1.0..=10_000.0).logarithmic(true).text("stiffness (N/m)")).on_hover_text("How hard the bone is pulled back to its animated pose"),
                ui.add(egui::Slider::new(damping, 0.0..=2.0).text("damping")).on_hover_text("0 bounces on; 1 swings past once and returns without bouncing"),
                ui.add(egui::Slider::new(mass, 0.01..=100.0).logarithmic(true).text("mass (kg)")).on_hover_text("Heavier lags and droops more (droop = mass x gravity / stiffness)"),
                ui.add(egui::Slider::new(&mut gravity[1], -30.0..=30.0).text("gravity Y (m/s²)")).on_hover_text("Scene Y is up; -9.81 is Earth. Edit X and Z in Settings"),
            ];
            ui.horizontal(|ui| {
                let mut on = rotation_limit.is_some();
                if ui.checkbox(&mut on, "swing limit").changed() {
                    *rotation_limit = on.then_some(60f64.to_radians());
                }
                if let Some(l) = rotation_limit {
                    drags.push(ui.add(egui::Slider::new(l, 0.0..=std::f64::consts::PI).custom_formatter(|v, _| format!("{:.0}°", v.to_degrees())).text("")));
                }
            });
            ui.horizontal(|ui| {
                let mut on = translation_limit.is_some();
                if ui.checkbox(&mut on, "move limit").on_hover_text("Let the bone's head move too (bounce), up to this many metres").changed() {
                    *translation_limit = on.then_some(0.02);
                }
                if let Some(l) = translation_limit {
                    drags.push(ui.add(egui::Slider::new(l, 0.0..=0.5).text("m")));
                }
            });
            if let Some(r) = drags.iter().find(|r| r.changed()) {
                self.drag_tx("spring settings", r.id);
            }
        }
        if let bw_ir::ConstraintKind::ChildOf { spaces, offsets, active } = &mut edited.kind {
            self.child_of_row(ui, spaces, offsets, active);
        }
        if let bw_ir::ConstraintKind::EyeLookAt { cone, .. } = &mut edited.kind {
            let r = ui.add(egui::Slider::new(cone, 0.05..=1.5).custom_formatter(|v, _| format!("{:.0}°", v.to_degrees())).text("socket cone"));
            let (changed, id) = (r.changed(), r.id);
            r.on_hover_text("How far the eye may rotate from rest (a human eye is about 29°)");
            if changed {
                self.drag_tx("eye cone", id);
            }
        }
        ui.horizontal(|ui| {
            if ui.small_button("▲").on_hover_text("Evaluate earlier").clicked() {
                act = Some(self.doc.move_constraint(c.id, -1));
            }
            if ui.small_button("▼").on_hover_text("Evaluate later").clicked() {
                act = Some(self.doc.move_constraint(c.id, 1));
            }
            let has_target = !c.kind.targets().is_empty() && !matches!(c.kind, bw_ir::ConstraintKind::ChildOf { .. });
            if ui.add_enabled(has_target && second.is_some(), egui::Button::new("Target ← selected")).on_hover_text("Use the second selected bone as the main target").clicked()
                && let Some(k) = second
            {
                set_main_target(&mut edited.kind, Target::bone(k));
            }
            if ui.small_button("Settings…").clicked() {
                self.rig.json = match &self.rig.json {
                    Some((id, _)) if *id == c.id => None,
                    _ => Some((c.id, serde_json::to_string_pretty(&c.kind).unwrap_or_default())),
                };
            }
            if ui.small_button("Remove").clicked() {
                act = Some(self.doc.remove_constraint(c.id));
            }
        });
        if let Some((id, text)) = &mut self.rig.json
            && *id == c.id
        {
            ui.add(egui::TextEdit::multiline(text).code_editor().desired_rows(6).desired_width(f32::INFINITY));
            if ui.button("Apply settings").clicked() {
                match serde_json::from_str(text) {
                    Ok(kind) => edited.kind = kind,
                    Err(e) => self.status = format!("Constraint settings: {e}"),
                }
            }
        }
        if act.is_none() && edited != c {
            act = Some(self.doc.set_constraint(edited));
        }
        if let Some(r) = act {
            if r.is_ok() && self.rig.json.as_ref().is_some_and(|(id, _)| *id == c.id) {
                self.rig.json = self.doc.scene.rig.constraint(c.id).map(|n| (c.id, serde_json::to_string_pretty(&n.kind).unwrap_or_default()));
            }
            self.edit(r);
        }
    }

    fn attributes_section(&mut self, ui: &mut egui::Ui) {
        let attrs = self.doc.scene.rig.attributes.clone();
        let mut act: Option<Result<(), String>> = None;
        for a in attrs {
            ui.horizontal(|ui| {
                let mut v = a.value;
                let range = a.range.unwrap_or(Range { min: -1.0, max: 1.0 });
                let r = ui.add(egui::Slider::new(&mut v, range.min..=range.max).text(&a.name));
                if r.changed() {
                    self.drag_tx("attribute", r.id);
                    act = Some(self.doc.set_attribute(IrAttribute { value: v, ..a.clone() }));
                }
                if ui.small_button("Reset").clicked() {
                    act = Some(self.doc.set_attribute(IrAttribute { value: a.default, ..a.clone() }));
                }
                if ui.small_button("Remove").clicked() {
                    act = Some(self.doc.remove_attribute(&a.name));
                }
            });
        }
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.rig.attr_name).on_hover_text("New attribute name");
            if ui.button("Add attribute").clicked() {
                act = Some(self.doc.add_attribute(&self.rig.attr_name));
                self.rig.attr_name.clear();
            }
        });
        if let Some(r) = act {
            self.edit(r);
        }
    }

    fn sets_section(&mut self, ui: &mut egui::Ui) {
        let sets: Vec<(String, usize)> = self.doc.scene.rig.selection_sets.iter().map(|s| (s.name.clone(), s.bones.len())).collect();
        let mut act: Option<Result<(), String>> = None;
        for (name, n) in &sets {
            ui.horizontal(|ui| {
                if ui.button(format!("{name} ({n})")).on_hover_text("Select these bones").clicked() {
                    self.doc.end_edit();
                    self.doc.select_set(name);
                }
                if ui.small_button("+sel").on_hover_text("Add the selected bones to this collection").clicked() {
                    act = Some(self.doc.add_selection_to_set(name));
                }
                if ui.small_button("Remove").clicked() {
                    act = Some(self.doc.remove_selection_set(name));
                }
            });
        }
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.rig.set_name).on_hover_text("Set name");
            if ui.button("Save selection").clicked() {
                act = Some(self.doc.save_selection_set(&self.rig.set_name));
            }
        });
        if !sets.is_empty() {
            ui.horizontal(|ui| {
                ui.label("Rename");
                egui::ComboBox::from_id_salt("rename_set").selected_text(sets[self.rig.rename_index.min(sets.len() - 1)].0.clone()).show_ui(ui, |ui| {
                    for (i, (name, _)) in sets.iter().enumerate() {
                        ui.selectable_value(&mut self.rig.rename_index, i, name);
                    }
                });
                ui.text_edit_singleline(&mut self.rig.rename_to).on_hover_text("New collection name");
                if ui.button("Rename").clicked() {
                    let old = sets[self.rig.rename_index.min(sets.len() - 1)].0.clone();
                    act = Some(self.doc.rename_selection_set(&old, &self.rig.rename_to));
                }
            });
        }
        if let Some(r) = act {
            self.edit(r);
        }
    }
}

/// Replace the primary target of a constraint (the first one
/// [`bw_ir::ConstraintKind::targets`] lists).
pub fn set_main_target(kind: &mut bw_ir::ConstraintKind, t: Target) {
    use bw_ir::{ConstraintKind as K, DriverSource};
    match kind {
        K::TwoBoneIk { target, .. } | K::Fabrik { target, .. } | K::Ccd { target, .. } | K::Aim { target, .. } | K::EyeLookAt { target, .. } | K::Distance { target, .. } => *target = t,
        K::CopyTransform { source, .. } => *source = t,

        K::Driver { source: DriverSource::Bone { skeleton, bone, .. }, .. } => {
            if let Some(k) = t.bone_key() {
                *skeleton = k.skeleton;
                *bone = k.bone;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::parse_custom_points;

    #[test]
    fn parse_custom_points_chunks_triples() {
        assert_eq!(parse_custom_points("0,0,0; 1,0,0; 0,1,0"), vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
        assert_eq!(parse_custom_points("0 0 0 1 0 0"), vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]]);
        // Leftover floats are dropped, blanks ignored.
        assert_eq!(parse_custom_points("0,0,0 1,0"), vec![[0.0, 0.0, 0.0]]);
        assert!(parse_custom_points("").is_empty());
        assert!(parse_custom_points("junk").is_empty());
    }
}


