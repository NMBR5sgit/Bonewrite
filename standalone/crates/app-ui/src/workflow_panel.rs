//! The Workflows panel (spec §6.2.1, §6.3.4, §6.4.2, §6.4.3): test
//! motion and rest-pose checks, mechanical helpers, rigid flood-fill
//! rigging and expressions. Every edit goes through
//! [`Document`](crate::document::Document) commands, one undo step each.

use super::Studio;
use bw_core::mech_tools::{self, TravelSource};
use bw_ir::{Channel, ExpressionCategory, Range};
use bw_math::Vec3;
use bw_rig_engine::expression::PresetSet;
use bw_rig_engine::motion::{self, ReferencePose, RestKind, TestMotion};
use bw_skinning::rigid::{JointKind, RigidOptions, RigidPivot, RigidTarget};
use bw_templates::{AttachOptions, LandmarkPositions, LoadReport, ParamKind, ParamValue, ParamValues, Target, Template, builtin};
use eframe::egui;
use glam::Vec2;

const AXES: [(&str, Vec3); 3] = [("X", [1.0, 0.0, 0.0]), ("Y", [0.0, 1.0, 0.0]), ("Z", [0.0, 0.0, 1.0])];
const SPIN: [Channel; 3] = [Channel::RotateX, Channel::RotateY, Channel::RotateZ];
const PIVOTS: [(&str, RigidPivot); 3] = [("Bounding-box centre", RigidPivot::BBoxCenter), ("Centroid", RigidPivot::Centroid), ("Axis end (hinge)", RigidPivot::CylinderAxisEnd)];
const JOINTS: [&str; 4] = ["Free", "Fixed", "Hinge (part axis)", "Slider (part axis)"];
const CATEGORIES: [(&str, ExpressionCategory); 5] = [
    ("Emotion", ExpressionCategory::Emotion),
    ("Lip sync", ExpressionCategory::LipSync),
    ("Blink", ExpressionCategory::Blink),
    ("Look at", ExpressionCategory::LookAt),
    ("Custom", ExpressionCategory::Custom),
];

/// Workflows panel inputs that are not scene data.
pub(crate) struct WorkflowUi {
    pub motion: usize,
    pub axis: usize,
    pub limit_deg: f64,
    pub travel: f64,
    pub attribute: String,
    pub radius: f64,
    pub teeth: (u32, u32),
    pub belt: bool,
    pub repeat_count: u32,
    pub repeat_offset: Vec3,
    pub pivot: usize,
    pub joint: usize,
    pub expression_name: String,
    pub category: usize,
    /// Built-in templates (loaded once; load errors are shown).
    pub library: LoadReport,
    pub template: usize,
    pub params: ParamValues,
    /// Landmarks the user placed (skeleton space of the new skeleton).
    pub landmarks: LandmarkPositions,
    /// Landmark waiting for a viewport click.
    pub placing: Option<String>,
    pub show_landmarks: bool,
    /// Module of the template to drop on the selected bone.
    pub module: usize,
    /// Rig transfer wizard (roadmap feature 25): source and destination
    /// mesh indices, and the transfer radius in metres.
    pub transfer_src: usize,
    pub transfer_dst: usize,
    pub transfer_dist: f64,
    /// User templates folder (`<user data>/templates`, ADR-0073); `None` =
    /// none (tests inject one). Save as template writes here.
    pub user_dir: Option<std::path::PathBuf>,
}

impl WorkflowUi {
    /// The built-in templates plus those of every loaded `template_pack` /
    /// `rig_template` plugin (spec §9.4), read from the package's
    /// `templates/` folder. A pack template whose id is already taken is
    /// reported, not loaded. The current choice is kept when it still
    /// exists.
    pub fn load_library(&mut self, registry: &bw_plugin_host::Registry) {
        let current = self.current_template().map(|t| t.id.clone());
        let mut lib = builtin();
        // User templates (Save as template, ADR-0073); a missing folder is
        // simply empty.
        if let Some(dir) = self.user_dir.as_ref().filter(|d| d.is_dir()) {
            match bw_templates::load_dir(dir) {
                Err(error) => lib.errors.push(bw_templates::LoadError { file: dir.display().to_string(), error }),
                Ok(user) => {
                    lib.errors.extend(user.errors);
                    for t in user.templates {
                        if lib.find(&t.id).is_some() {
                            let issue = bw_templates::TemplateIssue::new("id", format!("template id '{}' is already a built-in template; rename the user template", t.id));
                            lib.errors.push(bw_templates::LoadError { file: dir.display().to_string(), error: bw_templates::TemplateError::Invalid { source: t.id.clone(), issues: vec![issue] } });
                        } else {
                            lib.templates.push(t);
                        }
                    }
                }
            }
        }
        for p in registry.plugins().iter().filter(|p| p.has_kind("template_pack") || p.has_kind("rig_template")) {
            let Some(dir) = p.package.as_ref().map(|d| d.join("templates")) else { continue };
            match bw_templates::load_dir(&dir) {
                Err(error) => lib.errors.push(bw_templates::LoadError { file: format!("{} ({})", dir.display(), p.id()), error }),
                Ok(pack) => {
                    lib.errors.extend(pack.errors);
                    for t in pack.templates {
                        if lib.find(&t.id).is_some() {
                            let issue = bw_templates::TemplateIssue::new("id", format!("template id '{}' is already defined; plugin {} cannot replace it", t.id, p.id()));
                            lib.errors.push(bw_templates::LoadError { file: p.id().to_string(), error: bw_templates::TemplateError::Invalid { source: p.id().to_string(), issues: vec![issue] } });
                        } else {
                            lib.templates.push(t);
                        }
                    }
                }
            }
        }
        self.library = lib;
        match current.and_then(|id| self.library.templates.iter().position(|t| t.id == id)) {
            Some(i) => self.template = i,
            None => self.choose_template(0),
        }
    }

    pub fn current_template(&self) -> Option<&Template> {
        self.library.templates.get(self.template)
    }

    /// Overall size the template is generated at (metres).
    pub fn template_size(&self) -> f64 {
        let reference = self.current_template().map_or(1.0, |t| t.reference_size);
        self.params.get("size").and_then(ParamValue::as_f64).unwrap_or(reference)
    }

    /// Every declared landmark with its position (placed, or the default
    /// scaled by size) and whether the user placed it.
    pub fn landmark_markers(&self) -> Vec<(String, Vec3, bool)> {
        let Some(t) = self.current_template() else { return Vec::new() };
        let k = self.template_size() / t.reference_size.max(1e-9);
        t.landmarks
            .iter()
            .map(|l| match self.landmarks.get(&l.name) {
                Some(p) => (l.name.clone(), *p, true),
                None => (l.name.clone(), [l.pos[0] * k, l.pos[1] * k, l.pos[2] * k], false),
            })
            .collect()
    }

    fn choose_template(&mut self, i: usize) {
        if i != self.template {
            self.template = i;
            self.params = ParamValues::new();
            self.landmarks.clear();
            self.placing = None;
            self.module = 0;
        }
    }
}

impl Default for WorkflowUi {
    fn default() -> Self {
        Self {
            motion: 0,
            axis: 0,
            limit_deg: 90.0,
            travel: 0.1,
            attribute: "drive".into(),
            radius: 0.35,
            teeth: (12, 24),
            belt: false,
            repeat_count: 2,
            repeat_offset: [0.0, 0.0, 1.0],
            pivot: 0,
            joint: 0,
            expression_name: "expression".into(),
            category: 4,
            library: builtin(),
            template: 0,
            params: ParamValues::new(),
            landmarks: LandmarkPositions::new(),
            placing: None,
            show_landmarks: true,
            module: 0,
            transfer_src: 0,
            transfer_dst: 1,
            transfer_dist: 0.5,
            user_dir: None,
        }
    }
}

impl Studio {
    fn mech(&mut self, r: Result<bw_core::rig_tools::ToolOutput, bw_core::CmdError>) {
        self.doc.end_edit();
        self.buffers.tx_widget = None;
        let r = self.doc.apply_tool(r, &[]);
        if r.is_ok() && !self.doc.notes.is_empty() {
            self.status = format!("Done with {} note(s), see the Workflows panel", self.doc.notes.len());
        }
        self.edit(r);
    }

    pub(crate) fn workflow_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Workflows");
        egui::CollapsingHeader::new("Templates").default_open(true).show(ui, |ui| self.templates_section(ui));
        egui::CollapsingHeader::new("Test motion").default_open(true).show(ui, |ui| self.motion_section(ui));
        egui::CollapsingHeader::new("Mechanical").default_open(false).show(ui, |ui| self.mechanical_section(ui));
        egui::CollapsingHeader::new("Rigid parts").default_open(false).show(ui, |ui| self.rigid_section(ui));
        egui::CollapsingHeader::new("Rig transfer").default_open(false).show(ui, |ui| self.transfer_section(ui));
        egui::CollapsingHeader::new("Expressions").default_open(false).show(ui, |ui| self.expressions_section(ui));
        if !self.doc.notes.is_empty() {
            for n in &self.doc.notes {
                ui.small(n);
            }
        }
    }

    /// Viewport click while a landmark waits to be placed: the volume-
    /// snapped point under the cursor. True when the click was used.
    pub fn place_landmark_at(&mut self, cursor: Vec2, size: Vec2) -> bool {
        let Some(name) = self.workflow.placing.take() else { return false };
        match self.view.volume_snap(&self.doc.scene, &self.camera, cursor, size) {
            Some(p) => {
                self.status = format!("Placed landmark '{name}' at ({:.3}, {:.3}, {:.3})", p.x, p.y, p.z);
                self.workflow.landmarks.insert(name, [f64::from(p.x), f64::from(p.y), f64::from(p.z)]);
            }
            None => {
                self.status = format!("No mesh under the cursor: click on the model to place '{name}'");
                self.workflow.placing = Some(name);
            }
        }
        true
    }

    fn templates_section(&mut self, ui: &mut egui::Ui) {
        for e in &self.workflow.library.errors {
            ui.colored_label(ui.visuals().error_fg_color, format!("{}: {}", e.file, e.error));
        }
        let w = &mut self.workflow;
        let Some(t) = w.current_template().cloned() else {
            ui.label("No templates available.");
            return;
        };
        let mut pick = w.template;
        egui::ComboBox::from_label("Template").selected_text(&t.name).show_ui(ui, |ui| {
            for (i, x) in w.library.templates.iter().enumerate() {
                ui.selectable_value(&mut pick, i, format!("{} ({})", x.name, x.family)).on_hover_text(&x.description);
            }
        });
        w.choose_template(pick);
        if !t.description.is_empty() {
            ui.small(&t.description);
        }
        let mut size = w.template_size();
        if ui.add(egui::DragValue::new(&mut size).range(0.01..=1000.0).speed(0.01).prefix("size ").suffix(" m")).changed() {
            w.params.set("size", size);
        }
        for p in &t.parameters {
            let label = if p.label.is_empty() { p.name.as_str() } else { p.label.as_str() };
            let cur = w.params.get(&p.name).cloned().unwrap_or_else(|| p.default.clone());
            ui.horizontal(|ui| {
                let new = match (p.kind, &cur) {
                    (ParamKind::Bool, ParamValue::Bool(b)) => {
                        let mut b = *b;
                        ui.checkbox(&mut b, label).changed().then_some(ParamValue::Bool(b))
                    }
                    (ParamKind::Int, v) => {
                        let mut i = v.as_f64().unwrap_or(0.0) as i64;
                        let (lo, hi) = (p.min.unwrap_or(i64::MIN as f64) as i64, p.max.unwrap_or(i64::MAX as f64) as i64);
                        let r = ui.add(egui::DragValue::new(&mut i).range(lo..=hi).speed(p.step.unwrap_or(1) as f64 * 0.1));
                        ui.label(label);
                        r.changed().then_some(ParamValue::Int(i))
                    }
                    (ParamKind::Float, v) => {
                        let mut f = v.as_f64().unwrap_or(0.0);
                        let r = ui.add(egui::DragValue::new(&mut f).range(p.min.unwrap_or(f64::MIN)..=p.max.unwrap_or(f64::MAX)).speed(0.01));
                        ui.label(label);
                        r.changed().then_some(ParamValue::Float(f))
                    }
                    (ParamKind::Enum, ParamValue::Str(s)) => {
                        let mut chosen = s.clone();
                        egui::ComboBox::from_label(label).selected_text(&chosen).show_ui(ui, |ui| {
                            for o in &p.options {
                                ui.selectable_value(&mut chosen, o.clone(), o);
                            }
                        });
                        (chosen != *s).then_some(ParamValue::Str(chosen))
                    }
                    _ => {
                        ui.label(format!("{label}: {cur:?}"));
                        None
                    }
                };
                if let Some(v) = new {
                    w.params.set(p.name.clone(), v);
                }
            })
            .response
            .on_hover_text(&p.description);
        }
        if !t.landmarks.is_empty() {
            ui.horizontal(|ui| {
                ui.label(format!("Landmarks ({} placed)", w.landmarks.len()));
                ui.checkbox(&mut w.show_landmarks, "show");
                if ui.small_button("Clear all").clicked() {
                    w.landmarks.clear();
                    w.placing = None;
                }
            });
            egui::ScrollArea::vertical().id_salt("landmarks").max_height(160.0).show(ui, |ui| {
                for l in &t.landmarks {
                    ui.horizontal(|ui| {
                        let placed = w.landmarks.contains_key(&l.name);
                        let waiting = w.placing.as_deref() == Some(l.name.as_str());
                        let text = if waiting { "click the model…" } else { "Place" };
                        if ui.selectable_label(waiting, text).on_hover_text("Then click on the model: the point snaps inside its volume").clicked() {
                            w.placing = if waiting { None } else { Some(l.name.clone()) };
                        }
                        if placed && ui.small_button("✕").on_hover_text("Back to the default position").clicked() {
                            w.landmarks.remove(&l.name);
                        }
                        let name = if l.label.is_empty() { &l.name } else { &l.label };
                        let mirror = l.mirror.as_ref().map(|m| format!(" (mirrors to {m})")).unwrap_or_default();
                        if placed { ui.strong(format!("{name}{mirror}")) } else { ui.label(format!("{name}{mirror}")) };
                    });
                }
            });
        }
        let attach = self.doc.selected_in_active_skeleton().and_then(|(sk, ids)| ids.first().map(|b| (sk, *b)));
        let mut generated = None;
        if ui.button("Generate new skeleton").on_hover_text("Build the whole template (one undo step)").clicked() {
            generated = Some(self.doc.generate_template(&t, &w.params, &w.landmarks, Target::NewSkeleton { name: t.id.clone() }));
        }
        if ui.button("Auto-rig creature").on_hover_text("One click: generate the template on the selected mesh, fit it to the mesh, bind with automatic weights and add IK/FK (one undo step)").clicked() {
            self.doc.end_edit();
            match self.doc.selected_mesh() {
                Some(mesh) => match self.doc.auto_rig_creature(mesh, &t, &w.params, &w.landmarks, &self.skin.settings) {
                    Ok(r) => self.status = format!("Auto-rigged with '{}': {} bones, {} IK/FK chain(s)", t.id, r.bones.len(), r.ik_fk),
                    Err(e) => self.status = format!("Auto-rig failed: {e}"),
                },
                None => self.status = "Auto-rig: select a mesh first".into(),
            }
        }
        if let Some((sk, bone)) = attach {
            if ui.button("Generate under selected bone").clicked() {
                generated = Some(self.doc.generate_template(&t, &w.params, &w.landmarks, Target::Attach { skeleton: sk, bone }));
            }
            ui.horizontal(|ui| {
                w.module = w.module.min(t.modules.len().saturating_sub(1));
                let label = |m: &bw_templates::Module| match &m.name {
                    Some(n) if *n != m.id => format!("{} ({n})", m.id),
                    _ => m.id.clone(),
                };
                if let Some(m) = t.modules.get(w.module) {
                    egui::ComboBox::from_id_salt("tpl_module").selected_text(label(m)).show_ui(ui, |ui| {
                        for (i, m) in t.modules.iter().enumerate() {
                            ui.selectable_value(&mut w.module, i, label(m));
                        }
                    });
                    if ui.button("Attach module").on_hover_text("Creature builder: drop this module (and what hangs from it) on the selected bone").clicked() {
                        let n = self.doc.scene.skeletons.iter().find(|s| s.id == sk).map_or(0, |s| s.bones.len());
                        let opts = AttachOptions { label: Some(format!("{}{n}", m.id)), ..AttachOptions::default() };
                        generated = Some(self.doc.attach_template_modules(sk, bone, &t, &[m.id.as_str()], &w.params, &opts));
                    }
                }
            });
        }
        if let Some(r) = generated {
            let r = r.map(|n| self.status = format!("{n} bone(s) generated from {}", t.name));
            self.edit(r);
            if let Some(b) = self.doc.selected_bone() {
                self.expanded_skeletons.insert(b.skeleton);
            }
        }
    }

    fn motion_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("T-pose").on_hover_text("Straighten arm chains horizontally (rest pose, one undo step)").clicked() {
                let r = self.doc.normalize_rest_pose(ReferencePose::T).map(|n| self.status = format!("{n} bone(s) straightened"));
                self.edit(r);
            }
            if ui.button("A-pose").on_hover_text("Arm chains 45° below horizontal").clicked() {
                let r = self.doc.normalize_rest_pose(ReferencePose::A).map(|n| self.status = format!("{n} bone(s) straightened"));
                self.edit(r);
            }
        });
        for c in motion::rest_pose_check(&self.doc.scene) {
            let name = self.doc.scene.skeletons.get(c.skeleton).and_then(|s| s.bones.get(c.bone)).map_or("?", |b| b.name.as_str());
            let kind = match c.kind {
                RestKind::TPose => "T-pose",
                RestKind::APose => "A-pose",
                RestKind::Other => "neither T nor A",
            };
            ui.small(format!("{name}: {:.0}° below horizontal ({kind})", c.degrees_below_horizontal));
        }
        let Some(p) = &mut self.pose else {
            ui.label("Turn on Pose mode to preview test motions and expressions.");
            return;
        };
        let scene = &self.doc.scene;
        let usable: Vec<TestMotion> = TestMotion::ALL.into_iter().filter(|m| motion::applicable(scene, *m)).collect();
        if usable.is_empty() {
            ui.label("No test motion applies: give bones roles (Limb, Spine, Tail, Wing, Jaw, Wheel, Hinge…).");
            return;
        }
        self.workflow.motion = self.workflow.motion.min(usable.len() - 1);
        egui::ComboBox::from_label("Motion").selected_text(usable[self.workflow.motion].name()).show_ui(ui, |ui| {
            for (i, m) in usable.iter().enumerate() {
                ui.selectable_value(&mut self.workflow.motion, i, m.name()).on_hover_text(m.description());
            }
        });
        let chosen = usable[self.workflow.motion];
        ui.horizontal(|ui| {
            let playing = p.motion.as_ref().is_some_and(|m| m.playing && m.motion == chosen);
            if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
                match &mut p.motion {
                    Some(m) if m.motion == chosen => {
                        m.playing = !m.playing;
                        p.revision += 1;
                    }
                    _ => p.set_motion(Some(chosen)),
                }
            }
            if p.motion.is_some() && ui.button("Stop").on_hover_text("Back to the hand-made pose").clicked() {
                p.set_motion(None);
            }
        });
        if let Some((mut t, period, mut amp)) = p.motion.as_ref().map(|m| (m.time, motion::MotionPlan::new(scene, m.motion, &m.settings).loop_period().max(1e-3), m.settings.amplitude)) {
            if ui.add(egui::Slider::new(&mut t, 0.0..=period).text("time (s)")).changed() {
                p.set_motion_time(t);
            }
            if ui.add(egui::Slider::new(&mut amp, 0.0..=2.0).text("amplitude")).changed()
                && let Some(m) = &mut p.motion
            {
                m.settings.amplitude = amp;
                p.revision += 1;
            }
        }
        for n in &self.motion_notes {
            ui.small(n);
        }
    }

    fn mechanical_section(&mut self, ui: &mut egui::Ui) {
        let Some((sk, ids)) = self.doc.selected_in_active_skeleton() else {
            ui.label("Select a bone (Ctrl+click a second one for gears and pistons).");
            return;
        };
        let Some(&bone) = ids.first() else { return };
        let other = ids.get(1).copied();
        let w = &mut self.workflow;
        ui.horizontal(|ui| {
            ui.label("Axis");
            for (i, (n, _)) in AXES.iter().enumerate() {
                ui.selectable_value(&mut w.axis, i, *n);
            }
        });
        let (axis, spin) = (AXES[w.axis].1, SPIN[w.axis]);
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.limit_deg).range(0.0..=360.0).suffix("°"));
            ui.label("limit ±");
        });
        let limit = w.limit_deg.to_radians();
        let mut action = None;
        if ui.button("Hinge").on_hover_text("Rotation about the axis only, within ± the limit").clicked() {
            action = Some(mech_tools::hinge(&self.doc.scene, sk, bone, axis, (limit > 0.0).then_some(Range { min: -limit, max: limit })));
        }
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.travel).range(0.0..=100.0).speed(0.01).suffix(" m"));
            ui.add(egui::TextEdit::singleline(&mut w.attribute).desired_width(80.0)).on_hover_text("Attribute driving it (empty: none)");
        });
        if ui.button("Suspension").on_hover_text("Slider along the axis within ± travel, driven by the attribute").clicked() {
            let attr = w.attribute.trim();
            action = Some(mech_tools::suspension(&self.doc.scene, sk, bone, axis, Range { min: -w.travel, max: w.travel }, (!attr.is_empty()).then_some(attr)));
        }
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.radius).range(0.001..=100.0).speed(0.01).suffix(" m radius"));
            if ui.button("Wheel").on_hover_text("Spin about the axis from the attribute's travel (metres)").clicked() {
                let travel = TravelSource::Attribute { name: if w.attribute.trim().is_empty() { "drive".into() } else { w.attribute.trim().to_string() } };
                action = Some(mech_tools::wheel_from_travel(&self.doc.scene, sk, bone, &travel, w.radius, spin, [0.0, 1.0, 0.0]));
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.teeth.0).range(1..=10000)).on_hover_text("Teeth of the active bone");
            ui.label(":");
            ui.add(egui::DragValue::new(&mut w.teeth.1).range(1..=10000)).on_hover_text("Teeth of the second bone");
            ui.checkbox(&mut w.belt, "belt");
        });
        ui.add_enabled_ui(other.is_some(), |ui| {
            ui.horizontal(|ui| {
                if ui.button("Gear").on_hover_text("The second selected bone turns with the active one").clicked()
                    && let Some(o) = other
                {
                    let f = if w.belt { mech_tools::belt } else { mech_tools::gear };
                    action = Some(f(&self.doc.scene, sk, bone, o, w.teeth.0, w.teeth.1, spin));
                }
                if ui.button("Piston").on_hover_text("Active bone = cylinder, second = rod; each aims at the other").clicked()
                    && let Some(o) = other
                {
                    action = Some(mech_tools::piston(&self.doc.scene, sk, bone, o));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.repeat_count).range(2..=256)).on_hover_text("Copies including the original");
            for v in &mut w.repeat_offset {
                ui.add(egui::DragValue::new(v).speed(0.01));
            }
        });
        if ui.button("Repeat along").on_hover_text("Copy the bone and its children along the offset (wheels, track links)").clicked() {
            action = Some(mech_tools::repeat_along(&self.doc.scene, sk, bone, w.repeat_count, w.repeat_offset));
        }
        if let Some(r) = action {
            self.mech(r);
        }
    }

    fn rigid_section(&mut self, ui: &mut egui::Ui) {
        let Some(mesh) = self.doc.selected_mesh() else {
            ui.label("Select a mesh to rig each connected part with its own bone.");
            return;
        };
        let w = &mut self.workflow;
        egui::ComboBox::from_label("Pivot").selected_text(PIVOTS[w.pivot].0).show_ui(ui, |ui| {
            for (i, (n, _)) in PIVOTS.iter().enumerate() {
                ui.selectable_value(&mut w.pivot, i, *n);
            }
        });
        egui::ComboBox::from_label("Joint").selected_text(JOINTS[w.joint]).show_ui(ui, |ui| {
            for (i, n) in JOINTS.iter().enumerate() {
                ui.selectable_value(&mut w.joint, i, *n);
            }
        });
        let existing = self.doc.selected_in_active_skeleton().map(|(sk, ids)| (sk, ids.first().copied()));
        let label = if existing.is_some() { "Rig parts under the selected bone" } else { "Rig parts (new skeleton)" };
        if ui.button(label).on_hover_text("One bone per connected element at its pivot, 100 % weights (one undo step)").clicked() {
            let joint = match w.joint {
                1 => JointKind::Fixed,
                2 => JointKind::Hinge { axis: None, limits: None },
                3 => JointKind::Slider { axis: None, limits: None },
                _ => JointKind::Free,
            };
            let mut options = RigidOptions { pivot: PIVOTS[w.pivot].1, joint, ..RigidOptions::default() };
            let target = match existing {
                Some((sk, parent)) => {
                    options.parent = parent;
                    RigidTarget::Existing(sk)
                }
                None => RigidTarget::New { name: format!("rig_{mesh}") },
            };
            let r = self.doc.rigid_bind(mesh, &target, &options).map(|s| self.status = format!("{} part bone(s) from {} part(s)", s.bones.len(), s.parts));
            self.edit(r);
        }
    }

    /// Rig transfer wizard (roadmap feature 25): pick a skinned source mesh
    /// and a destination mesh, then bind the destination to the source's
    /// skeleton with the source's weights transferred (closest surface
    /// point, barycentric). One undo step.
    fn transfer_section(&mut self, ui: &mut egui::Ui) {
        let meshes: Vec<(u32, String)> = self.doc.scene.meshes.iter().map(|m| (m.id, m.name.clone())).collect();
        if meshes.is_empty() {
            ui.weak("No meshes in the scene.");
            return;
        }
        let src = self.workflow.transfer_src.min(meshes.len() - 1);
        let dst = self.workflow.transfer_dst.min(meshes.len() - 1);
        let name = |i: usize| meshes[i].1.clone();
        ui.horizontal(|ui| {
            ui.label("Source:");
            egui::ComboBox::from_id_salt("transfer_src").selected_text(name(src)).show_ui(ui, |ui| {
                for (i, (_, n)) in meshes.iter().enumerate() {
                    ui.selectable_value(&mut self.workflow.transfer_src, i, n);
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("Destination:");
            egui::ComboBox::from_id_salt("transfer_dst").selected_text(name(dst)).show_ui(ui, |ui| {
                for (i, (_, n)) in meshes.iter().enumerate() {
                    ui.selectable_value(&mut self.workflow.transfer_dst, i, n);
                }
            });
        });
        let r = ui.add(egui::Slider::new(&mut self.workflow.transfer_dist, 0.05..=5.0).text("max distance (m)"));
        let (changed, id) = (r.changed(), r.id);
        r.on_hover_text("Vertices farther than this from the source surface take their nearest bone");
        if changed {
            self.drag_tx("transfer distance", id);
        }
        if ui
            .button("Transfer rig")
            .on_hover_text("Bind the destination mesh to the source's skeleton with the source's weights transferred (closest surface point, barycentric), in one undo step")
            .clicked()
        {
            let r = match (meshes.get(src), meshes.get(dst)) {
                (Some((s, _)), Some((d, _))) if s != d => self
                    .doc
                    .transfer_weights(*s, *d, self.workflow.transfer_dist)
                    .map(|st| self.status = format!("Rig transferred: {} vertex weight(s) changed", st.changed.len())),
                (Some(_), Some(_)) => Err("Source and destination are the same mesh".into()),
                _ => Err("Pick a source and a destination mesh".into()),
            };
            self.edit(r);
        }
        ui.weak("The source must be skinned; the destination keeps its own mesh data and takes the source's skeleton and weights.");
    }

    fn expressions_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (label, set) in [("ARKit 52", PresetSet::Arkit), ("VRM", PresetSet::Vrm)] {
                if ui.button(label).on_hover_text("Create preset expressions from blend shapes with matching names").clicked() {
                    let r = self.doc.apply_expression_presets(set).map(|rep| self.status = rep.summary());
                    self.edit(r);
                }
            }
            if ui.button("Generate face blendshapes").on_hover_text("Pick a face video (MP4): reads its frames and creates the 52 ARKit blend shapes on the selected mesh (the missing ones with zero deltas to sculpt) plus a clip driving their weights, one key per frame, one undo step. Then press ARKit 52 or VRM to map the expressions").clicked() {
                let mesh = self.doc.selected_mesh();
                let r = match (mesh, rfd::FileDialog::new().add_filter("Face video", &["mp4", "mov"]).pick_file()) {
                    (Some(mesh), Some(p)) => match std::fs::read(&p) {
                        Ok(video) => self.doc.generate_face_blendshapes(mesh, &video).map(|s| self.status = s),
                        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
                    },
                    (None, _) => Err("Select the face mesh first".into()),
                    (_, None) => Err("No video file chosen".into()),
                };
                self.edit(r);
            }
            if ui.button("Lip sync from audio").on_hover_text("Pick an audio file (WAV/MP3): reads the dialogue's energy and drives the mouth ARKit shapes on the selected mesh with a clip, one key per frame at 30 fps (the missing mouth and jaw shapes get zero deltas to sculpt), one undo step. Then press ARKit 52 or VRM to map the expressions").clicked() {
                let mesh = self.doc.selected_mesh();
                let r = match (mesh, rfd::FileDialog::new().add_filter("Audio", &["wav", "mp3"]).pick_file()) {
                    (Some(mesh), Some(p)) => match std::fs::read(&p) {
                        Ok(audio) => self.doc.lip_sync_from_audio(mesh, &audio).map(|s| self.status = s),
                        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
                    },
                    (None, _) => Err("Select the face mesh first".into()),
                    (_, None) => Err("No audio file chosen".into()),
                };
                self.edit(r);
            }
            if ui.button("Lip sync (15 visemes)").on_hover_text("The same audio, but the clip drives the classic 15 viseme shapes (sil, PP, FF, TH, DD, kk, CH, SS, zz, nn, RR, aa, E, I, O) instead of the ARKit-52 mouth set; the missing visemes get zero deltas to sculpt. One undo step").clicked() {
                let mesh = self.doc.selected_mesh();
                let r = match (mesh, rfd::FileDialog::new().add_filter("Audio", &["wav", "mp3"]).pick_file()) {
                    (Some(mesh), Some(p)) => match std::fs::read(&p) {
                        Ok(audio) => self.doc.lip_sync_visemes(mesh, &audio).map(|s| self.status = s),
                        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
                    },
                    (None, _) => Err("Select the face mesh first".into()),
                    (_, None) => Err("No audio file chosen".into()),
                };
                self.edit(r);
            }
            if ui.button("Face rig (bones)").on_hover_text("Put five face bones on the selected mesh from its shape: head, jaw, both eyes and mouth, each vertex bound to its nearest face bone, in one undo step. An ordinary skeleton you edit with the rig tools; the jaw and mouth bones drive the face without blendshapes").clicked() {
                let mesh = self.doc.selected_mesh();
                let r = match mesh {
                    Some(mesh) => self.doc.auto_rig_face(mesh).map(|n| self.status = format!("Face rig: {n} face bones created and the mesh bound to them (one undo step)")),
                    None => Err("Select the face mesh first".into()),
                };
                self.edit(r);
            }
        });
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.workflow.expression_name).desired_width(110.0));
            egui::ComboBox::from_id_salt("expr_cat").selected_text(CATEGORIES[self.workflow.category].0).show_ui(ui, |ui| {
                for (i, (n, _)) in CATEGORIES.iter().enumerate() {
                    ui.selectable_value(&mut self.workflow.category, i, *n);
                }
            });
            if ui.button("Add").clicked() {
                let r = self.doc.add_expression(&self.workflow.expression_name, CATEGORIES[self.workflow.category].1).map(|_| ());
                self.edit(r);
            }
        });
        let list: Vec<(u32, String, &'static str)> = self
            .doc
            .scene
            .rig
            .expressions
            .iter()
            .map(|x| (x.id, x.name.clone(), CATEGORIES.iter().find(|(_, c)| *c == x.category).map_or("?", |(n, _)| *n)))
            .collect();
        if list.is_empty() {
            ui.label("No expressions yet.");
        }
        let mut remove = None;
        for (id, name, cat) in list {
            ui.horizontal(|ui| {
                match &mut self.pose {
                    Some(p) => {
                        let mut w = p.expression_weight(id);
                        if ui.add(egui::Slider::new(&mut w, 0.0..=1.0).text(&name)).changed() {
                            p.set_expression_weight(id, w);
                        }
                    }
                    None => {
                        ui.label(&name);
                    }
                }
                ui.small(cat);
                if ui.small_button("✕").on_hover_text("Delete this expression").clicked() {
                    remove = Some(id);
                }
            });
        }
        if let Some(id) = remove {
            let r = self.doc.remove_expression(id);
            self.edit(r);
        }
        if self.pose.is_none() && !self.doc.scene.rig.expressions.is_empty() {
            ui.small("Turn on Pose mode for preview sliders.");
        }
    }
}
