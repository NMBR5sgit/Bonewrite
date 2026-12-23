//! M5 exit criterion (spec §14): "Demonstrate quadruped, bird, dragon,
//! spider, robot, and vehicle workflows." Each workflow uses only the
//! Document operations behind the Studio's Workflows panel:
//!
//! 1. a built-in template is generated with a landmark the user placed
//!    (the joint lands on it, and on its mirror partner when it has one);
//! 2. a mesh made of one closed part per deform bone is bound (smooth
//!    envelope weights for creatures, rigid flood-fill for machines);
//! 3. family-specific extras: the modular builder adds a second head to
//!    the dragon, expressions drive its jaw, mechanical helpers drive the
//!    vehicle's wheels, the spider is also generated with six legs;
//! 4. the family's test motions apply, play without constraint problems,
//!    move the rig and deform the mesh to finite positions;
//! 5. the result validates, undoes back to an empty scene and redoes
//!    exactly, round-trips the native project and a skeleton file, and
//!    exports to glTF and FBX with what they cannot carry reported and
//!    every bone surviving re-import.

use crate::document::{BoneRef, Document};
use crate::pose_mode::PoseMode;
use crate::scene_view::SceneView;
use crate::tests::registry;
use bw_core::mech_tools::{self, TravelSource};
use bw_core::{Category, Cmd};
use bw_ir::{BonePoseOffset, BoneRole, Channel, ExpressionCategory, IrMesh, IrNode, IrScene, SkeletonId};
use bw_math::{Trs, Vec3, length, quat_from_axis_angle, sub};
use bw_rig_engine::motion::{self, TestMotion};
use bw_rig_engine::{ScenePose, read_channel};
use bw_skinning::AutoSettings;
use bw_skinning::auto::Method;
use bw_templates::{AttachOptions, LandmarkPositions, ModuleKind, ParamValues, Target, Template, builtin};

const MESH: u32 = 900;

fn template(id: &str) -> Template {
    let lib = builtin();
    assert!(lib.is_clean(), "{:?}", lib.errors);
    lib.find(id).unwrap_or_else(|| panic!("no built-in template {id}")).clone()
}

/// Rest-pose heads and tails of every bone of skeleton index `s`.
fn joints(scene: &IrScene, s: usize) -> Vec<Vec3> {
    let sk = &scene.skeletons[s];
    sk.world_rest_matrices().iter().zip(&sk.bones).flat_map(|(w, b)| [bw_core::rig_tools::head_of(w), bw_core::rig_tools::tail_of(w, b.length)]).collect()
}

fn has_joint(scene: &IrScene, p: Vec3) -> bool {
    joints(scene, 0).iter().any(|j| length(sub(*j, p)) < 1e-6)
}

/// A closed six-sided tube around every deform bone (one island each).
fn body_mesh(scene: &IrScene) -> IrMesh {
    let (mut pos, mut idx) = (Vec::<[f32; 3]>::new(), Vec::<u32>::new());
    let sk = &scene.skeletons[0];
    for (w, b) in sk.world_rest_matrices().iter().zip(&sk.bones) {
        if !b.deform || b.length <= 1e-6 {
            continue;
        }
        let (h, t) = (bw_core::rig_tools::head_of(w), bw_core::rig_tools::tail_of(w, b.length));
        let a = glam::DVec3::from_array(sub(t, h)).normalize();
        let u = a.any_orthonormal_vector();
        let v = a.cross(u);
        let r = 0.2 * b.length;
        let base = pos.len() as u32;
        for end in [h, t] {
            for k in 0..6 {
                let ang = std::f64::consts::TAU * f64::from(k) / 6.0;
                let p = glam::DVec3::from_array(end) + (u * ang.cos() + v * ang.sin()) * r;
                pos.push(p.as_vec3().to_array());
            }
        }
        pos.push(glam::DVec3::from_array(h).as_vec3().to_array());
        pos.push(glam::DVec3::from_array(t).as_vec3().to_array());
        let (ch, ct) = (base + 12, base + 13);
        for k in 0..6u32 {
            let n = (k + 1) % 6;
            idx.extend([base + k, base + 6 + k, base + n, base + n, base + 6 + k, base + 6 + n]);
            idx.extend([ch, base + n, base + k, ct, base + 6 + k, base + 6 + n]);
        }
    }
    IrMesh { id: MESH, name: "body".into(), normals: vec![[0.0, 1.0, 0.0]; pos.len()], positions: pos, indices: idx, ..Default::default() }
}

struct Flow {
    tag: &'static str,
    d: Document,
    sk: SkeletonId,
}

impl Flow {
    /// Generate `id` with `params`, moving its first joint-carrying
    /// landmark (and checking the fit, mirror partner included).
    fn generate(tag: &'static str, id: &str, params: ParamValues) -> Self {
        let t = template(id);
        // Where the defaults put the joints: find a landmark a joint sits on.
        let mut probe = Document::default();
        probe.generate_template(&t, &params, &LandmarkPositions::new(), Target::NewSkeleton { name: t.id.clone() }).unwrap_or_else(|e| panic!("{tag}: {e}"));
        let size = params.get("size").and_then(bw_templates::ParamValue::as_f64).unwrap_or(t.reference_size);
        let k = size / t.reference_size;
        let scaled = |p: [f64; 3]| [p[0] * k, p[1] * k, p[2] * k];
        let lm = t.landmarks.iter().find(|l| has_joint(&probe.scene, scaled(l.pos))).unwrap_or_else(|| panic!("{tag}: no landmark carries a joint"));
        let d0 = scaled(lm.pos);
        let moved = [d0[0], d0[1] + 0.04 * size, d0[2] - 0.02 * size];
        let mut landmarks = LandmarkPositions::new();
        landmarks.insert(lm.name.clone(), moved);

        let mut d = Document::default();
        let n = d.generate_template(&t, &params, &landmarks, Target::NewSkeleton { name: t.id.clone() }).unwrap_or_else(|e| panic!("{tag}: {e}"));
        assert!(n > 3, "{tag}: {n} bones");
        assert_eq!(d.history.undo_labels().len(), 1, "{tag}: the template is one undo step");
        assert!(has_joint(&d.scene, moved), "{tag}: a joint follows landmark '{}'", lm.name);
        assert!(!has_joint(&d.scene, d0) || d0 == moved, "{tag}: nothing stays at the old landmark position");
        if lm.mirror.is_some() {
            assert!(has_joint(&d.scene, [-moved[0], moved[1], moved[2]]), "{tag}: the mirror partner of '{}' follows", lm.name);
        }
        let sk = d.scene.skeletons[0].id;
        Self { tag, d, sk }
    }

    fn bones_with(&self, role: BoneRole) -> Vec<BoneRef> {
        self.d.scene.skeletons[0].bones.iter().enumerate().filter(|(_, b)| b.role == role).map(|(i, _)| BoneRef { skeleton: 0, bone: i }).collect()
    }

    /// Add the body mesh and bind it with `method`.
    fn bind(&mut self, method: Method) {
        let mesh = body_mesh(&self.d.scene);
        assert!(!mesh.indices.is_empty(), "{}: deform bones", self.tag);
        let node = IrNode { id: 900, name: "body".into(), parent: None, local: Trs::IDENTITY, mesh: Some(MESH), skeleton: None, tags: vec![], visible: true };
        self.d.run(Cmd::Batch { label: "import body".into(), cmds: vec![Cmd::AddMesh { mesh }, Cmd::AddNode { node }] }).unwrap();
        let settings = AutoSettings { method, ..AutoSettings::default() };
        self.d.bind_auto(MESH, self.sk, &settings, false).unwrap_or_else(|e| panic!("{}: bind: {e}", self.tag)).expect("weights computed");
        let skin = self.d.scene.meshes[0].skin.as_ref().expect("bound");
        for (v, l) in skin.influences_per_vertex.iter().enumerate() {
            let sum: f32 = l.iter().map(|i| i.weight).sum();
            assert!((sum - 1.0).abs() < 1e-4, "{}: vertex {v} weights sum to {sum}", self.tag);
            if method == Method::Rigid {
                assert_eq!(l.len(), 1, "{}: rigid parts take one bone", self.tag);
            }
        }
    }

    /// Each motion applies, plays without constraint problems, moves the
    /// rig and deforms the mesh to finite positions.
    fn play(&self, motions: &[TestMotion]) {
        let scene = &self.d.scene;
        let rest = ScenePose::rest(scene);
        let mut view = SceneView::default();
        for &m in motions {
            assert!(motion::applicable(scene, m), "{}: {} applies", self.tag, m.name());
            let mut p = PoseMode::new(scene);
            p.set_motion(Some(m));
            let mut moved = false;
            for t in [0.15, 0.4, 0.8] {
                p.set_motion_time(t);
                let pv = p.preview(scene);
                assert!(pv.stats.problems.is_empty(), "{} {}: {:?}", self.tag, m.name(), pv.stats.problems);
                assert!(pv.pose.skeletons.iter().flat_map(|s| &s.locals).all(|l| l.t.iter().chain(&l.r).chain(&l.s).all(|v| v.is_finite())), "{} {}: finite pose", self.tag, m.name());
                moved |= pv.pose != rest;
                view.evaluate_pose_with(scene, &pv.pose, pv.morph_weights.as_deref());
                assert!(view.deformed.iter().flat_map(|d| &d.positions).all(|v| v.iter().all(|c| c.is_finite())), "{} {}: finite mesh", self.tag, m.name());
            }
            assert!(moved, "{}: {} moves the rig", self.tag, m.name());
        }
    }

    fn finish(mut self) {
        let tag = self.tag;
        let scene = self.d.scene.clone();
        let errors: Vec<_> = bw_ir::validate(&scene).into_iter().filter(|i| i.level == bw_ir::IssueLevel::Error).collect();
        assert!(errors.is_empty(), "{tag}: {errors:?}");

        let mut steps = 0;
        while self.d.undo().unwrap() {
            steps += 1;
        }
        assert_eq!(self.d.scene, IrScene::default(), "{tag}: undo to empty");
        while self.d.redo().unwrap() {}
        assert_eq!(self.d.scene, scene, "{tag}: redo all ({steps} steps)");

        let bytes = bw_project::save_to_bytes(&scene).unwrap();
        let (back, report) = bw_project::load_from_bytes(&bytes).unwrap();
        assert_eq!(back, scene, "{tag}: project round trip");
        assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());

        let (skel, _) = bw_project::save_skeleton(&scene, self.sk).unwrap();
        let (cmd, _) = bw_project::load_skeleton(&IrScene::default(), &skel).unwrap();
        let mut empty = IrScene::default();
        cmd.apply(&mut empty).unwrap();
        assert_eq!(empty.skeletons[0].bones, scene.skeletons[0].bones, "{tag}: skeleton file");
        assert_eq!(empty.rig.constraints.len(), scene.rig.constraints.len(), "{tag}: skeleton file constraints");

        let reg = registry();
        let dir = std::env::temp_dir().join(format!("bw_m5_exit_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names = |s: &IrScene| -> Vec<String> {
            let mut v: Vec<String> = s.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| b.name.clone())).collect();
            v.sort();
            v
        };
        for ext in ["glb", "fbx"] {
            let path = dir.join(format!("{tag}.{ext}"));
            self.d.export(&reg, &path, false).unwrap_or_else(|e| panic!("{tag}.{ext}: {e}"));
            let report = self.d.reports.last().unwrap();
            let codes: Vec<&str> = report.entries.iter().filter(|e| e.category == Category::Dropped).map(|e| e.code.as_str()).collect();
            if !scene.rig.constraints.is_empty() {
                assert!(codes.contains(&"EXPORT_CONSTRAINTS_DROPPED"), "{tag}.{ext}: {codes:?}");
            }
            if !scene.rig.expressions.is_empty() {
                assert!(codes.contains(&"EXPORT_EXPRESSIONS_DROPPED"), "{tag}.{ext}: {codes:?}");
            }
            let back = Document::open(&reg, &path).unwrap_or_else(|(e, _)| panic!("{tag}.{ext} re-import: {e}"));
            assert_eq!(names(&back.scene), names(&scene), "{tag}.{ext}: bones survive export");
            let skinned = |s: &IrScene| s.meshes.iter().filter(|m| m.skin.is_some()).count();
            assert_eq!(skinned(&back.scene), skinned(&scene), "{tag}.{ext}: the skin survives");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn quadruped_workflow() {
    // Plantigrade variant generates too (a parameter, not another file).
    let mut bear = Document::default();
    bear.generate_template(&template("quadruped"), &ParamValues::new().with("digitigrade", false), &LandmarkPositions::new(), Target::NewSkeleton { name: "bear".into() }).unwrap();
    assert!(bear.scene.skeletons[0].bones.iter().any(|b| b.name.contains("foot")), "plantigrade hind foot");

    let mut f = Flow::generate("quadruped", "quadruped", ParamValues::new().with("size", 1.7).with("leg_scale", 1.5));
    let legs = motion::limb_groups(&f.d.scene).into_iter().filter(|g| g.leg).count();
    assert_eq!(legs, 4, "four legs found by the gait grouping");
    f.bind(Method::Envelope);
    f.play(&[TestMotion::Walk, TestMotion::Run, TestMotion::TailSway, TestMotion::JawTest, TestMotion::Idle]);
    f.finish();
}

#[test]
fn bird_workflow() {
    let mut f = Flow::generate("bird", "bird", ParamValues::new());
    assert!(f.bones_with(BoneRole::Wing).len() >= 2, "wings");
    f.bind(Method::Envelope);
    f.play(&[TestMotion::WingFlap, TestMotion::Walk, TestMotion::TailSway]);
    f.finish();
}

#[test]
fn dragon_workflow() {
    let mut f = Flow::generate("dragon", "dragon", ParamValues::new());
    let t = template("dragon");
    // Modular builder: a second head (neck + head + jaw) on the neck's parent.
    let jaws = f.bones_with(BoneRole::Jaw).len();
    let group: Vec<&str> = t.modules.iter().filter(|m| matches!(m.kind, ModuleKind::Neck | ModuleKind::Head | ModuleKind::Jaw)).map(|m| m.id.as_str()).collect();
    assert!(!group.is_empty());
    let sk = &f.d.scene.skeletons[0];
    let neck = sk.bones.iter().position(|b| b.name.to_lowercase().contains("neck")).expect("a neck bone");
    let chest = sk.bones[usize::try_from(sk.bones[neck].parent_index).expect("neck has a parent")].id;
    let opts = AttachOptions { label: Some("second".into()), shift: [0.3, 0.0, 0.0], ..AttachOptions::default() };
    let added = f.d.attach_template_modules(f.sk, chest, &t, &group, &ParamValues::new(), &opts).unwrap();
    assert!(added >= group.len());
    assert!(f.bones_with(BoneRole::Jaw).len() > jaws, "the second head has its own jaw");
    f.bind(Method::Envelope);

    // Expression: "roar" opens every jaw through a bone pose.
    let id = f.d.add_expression("roar", ExpressionCategory::Emotion).unwrap();
    let mut x = f.d.scene.rig.expression(id).unwrap().clone();
    let open = Trs { r: quat_from_axis_angle([1.0, 0.0, 0.0], 0.5), ..Trs::IDENTITY };
    for b in f.bones_with(BoneRole::Jaw) {
        let k = f.d.bone_key(b).unwrap();
        x.bones.push(BonePoseOffset { skeleton: k.skeleton, bone: k.bone, offset: open });
    }
    f.d.set_expression(x).unwrap();
    let mut p = PoseMode::new(&f.d.scene);
    p.set_expression_weight(id, 1.0);
    let pv = p.preview(&f.d.scene);
    let jaw = f.bones_with(BoneRole::Jaw)[0];
    let rest = &f.d.scene.skeletons[0].bones[jaw.bone].rest_local;
    let opened = read_channel(&pv.pose.skeletons[0].locals[jaw.bone], rest, Channel::RotateX);
    assert!((opened - 0.5).abs() < 1e-9, "the jaw opens 0.5 rad: {opened}");

    f.play(&[TestMotion::WingFlap, TestMotion::TailSway, TestMotion::JawTest, TestMotion::Walk]);
    f.finish();
}

#[test]
fn spider_workflow() {
    let mut six = Document::default();
    six.generate_template(&template("arachnid"), &ParamValues::new().with("leg_count", 6).with("layout", "mirrored"), &LandmarkPositions::new(), Target::NewSkeleton { name: "ant".into() }).unwrap();
    assert_eq!(motion::limb_groups(&six.scene).iter().filter(|g| g.leg).count(), 6, "six legs, mirrored layout");

    let mut f = Flow::generate("spider", "arachnid", ParamValues::new());
    assert_eq!(motion::limb_groups(&f.d.scene).iter().filter(|g| g.leg).count(), 8, "eight radial legs");
    f.bind(Method::Envelope);
    f.play(&[TestMotion::Walk, TestMotion::Idle]);
    f.finish();
}

#[test]
fn robot_workflow() {
    let mut f = Flow::generate("robot", "robot", ParamValues::new());
    assert!(f.d.scene.rig.constraints.iter().any(|c| matches!(c.kind, bw_ir::ConstraintKind::Hinge { .. })), "hinge joints");
    // Hard-surface: every part follows exactly one bone.
    f.bind(Method::Rigid);
    f.play(&[TestMotion::HingeSweep, TestMotion::Walk, TestMotion::Twist]);
    f.finish();
}

#[test]
fn vehicle_workflow() {
    let mut f = Flow::generate("vehicle", "vehicle", ParamValues::new().with("doors", true));
    let wheels = f.bones_with(BoneRole::Wheel);
    assert_eq!(wheels.len(), 4, "four wheels");
    // Mechanical helper: every wheel rolls from the `drive` attribute. A wheel
    // bone points along its axle, so it spins about its own Y.
    let radius = 0.35;
    for w in &wheels {
        let k = f.d.bone_key(*w).unwrap();
        let out = mech_tools::wheel_from_travel(&f.d.scene, f.sk, k.bone, &TravelSource::Attribute { name: "drive".into() }, radius, Channel::RotateY, [0.0, 1.0, 0.0]);
        f.d.apply_tool(out, &[]).unwrap_or_else(|e| panic!("wheel: {e}"));
    }
    let mut drive = f.d.scene.rig.attribute("drive").expect("attribute created").clone();
    drive.value = radius; // one radius of travel → one radian
    f.d.set_attribute(drive.clone()).unwrap();
    let (pose, stats) = PoseMode::new(&f.d.scene).evaluate(&f.d.scene);
    assert!(stats.problems.is_empty(), "{:?}", stats.problems);
    for w in &wheels {
        let rest = &f.d.scene.skeletons[0].bones[w.bone].rest_local;
        let spin = read_channel(&pose.skeletons[0].locals[w.bone], rest, Channel::RotateY).abs();
        assert!((spin - 1.0).abs() < 1e-6, "wheel spins 1 rad per radius of travel: {spin}");
    }
    drive.value = 0.0;
    f.d.set_attribute(drive).unwrap();
    f.bind(Method::Rigid);
    f.play(&[TestMotion::WheelSpin, TestMotion::HingeSweep]);
    f.finish();
}
