//! M2 exit criterion (spec §14): "Rig a humanoid, spider, snake, and
//! vehicle manually." Each rig is built only through the Document commands
//! the Studio UI uses, then:
//!
//! * validates without errors,
//! * solves a test pose with its constraints (pose mode),
//! * undoes back to an empty scene and redoes exactly,
//! * round-trips through the native project and a skeleton file,
//! * exports to glTF and FBX with every rig item the formats cannot carry
//!   listed in the loss report, and re-imports with the same bones.

use crate::document::{BoneRef, Document, Selection};
use crate::pose_mode::PoseMode;
use crate::tests::registry;
use bw_core::rig_tools::{self, head_of, tail_of};
use bw_core::{BoneProps, Category};
use bw_ir::{BoneRole, BoneShape, BoneSide, Channel, ConstraintKind, DriverSource, IrScene, Range, SkeletonId, Target};
use bw_math::{Vec3, length, sub};
use bw_rig_engine::{ScenePose, read_channel};

fn near(a: Vec3, b: Vec3, eps: f64) -> bool {
    length(sub(a, b)) <= eps
}

struct Rig {
    d: Document,
    sk: SkeletonId,
}

impl Rig {
    fn new(name: &str, root_len: f64) -> Self {
        let mut d = Document::default();
        let sk = d.new_skeleton(name, root_len).unwrap();
        Self { d, sk }
    }

    fn r(&self, name: &str) -> BoneRef {
        let s = self.d.scene.skeletons.iter().position(|s| s.id == self.sk).unwrap();
        let b = self.d.scene.skeletons[s].bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}"));
        BoneRef { skeleton: s, bone: b }
    }

    fn id(&self, name: &str) -> u32 {
        self.d.bone(self.r(name)).unwrap().id
    }

    fn add(&mut self, parent: Option<&str>, name: &str, head: Vec3, tail: Vec3) -> u32 {
        let p = parent.map(|p| self.id(p));
        let out = rig_tools::add_bone(&self.d.scene, self.sk, p, name, head, tail);
        self.d.apply_tool(out, &[]).unwrap();
        self.id(name)
    }

    fn tool(&mut self, out: Result<rig_tools::ToolOutput, bw_core::CmdError>) -> Vec<String> {
        self.d.apply_tool(out, &[]).unwrap();
        self.d.notes.clone()
    }

    fn props(&mut self, names: &[&str], f: impl Fn(&mut BoneProps)) {
        let refs: Vec<BoneRef> = names.iter().map(|n| self.r(n)).collect();
        self.d.edit_props(&refs, f).unwrap();
    }

    /// Control: non-deform bone with a display shape (spec §6.2.4).
    fn control(&mut self, name: &str, at: Vec3, shape: BoneShape) {
        self.add(None, name, at, [at[0], at[1] + 0.1, at[2]]);
        self.props(&[name], |p| {
            p.deform = false;
            p.display.shape = shape;
        });
    }

    /// Add a constraint on `owner` the way the panel does (owner active,
    /// optional target bone Ctrl+clicked second), then adjust its settings.
    fn constrain(&mut self, owner: &str, target: Option<&str>, ty: &str, f: impl FnOnce(&mut ConstraintKind)) -> u32 {
        let o = self.r(owner);
        self.d.click_bone(o, false);
        if let Some(t) = target {
            let t = self.r(t);
            self.d.click_bone(t, true);
        }
        let id = self.d.add_constraint(ty).unwrap();
        let mut c = self.d.scene.rig.constraint(id).unwrap().clone();
        f(&mut c.kind);
        self.d.set_constraint(c).unwrap();
        id
    }

    fn rest_head(&self, name: &str) -> Vec3 {
        let r = self.r(name);
        head_of(&self.d.scene.skeletons[r.skeleton].world_rest_matrices()[r.bone])
    }

    fn pose(&self) -> PoseMode {
        PoseMode::new(&self.d.scene)
    }

    fn translate(&self, pm: &mut PoseMode, name: &str, by: Vec3) {
        let r = self.r(name);
        let mut t = pm.local(r).unwrap();
        t.t = [t.t[0] + by[0], t.t[1] + by[1], t.t[2] + by[2]];
        assert!(pm.set_local(r, t));
    }

    fn solve(&self, pm: &PoseMode) -> ScenePose {
        let (pose, stats) = pm.evaluate(&self.d.scene);
        assert!(stats.problems.is_empty(), "{:?}", stats.problems);
        assert!(pose.skeletons.iter().flat_map(|p| &p.locals).all(|t| t.t.iter().chain(&t.r).chain(&t.s).all(|v| v.is_finite())));
        pose
    }

    fn posed_ends(&self, pose: &ScenePose, name: &str) -> (Vec3, Vec3) {
        let r = self.r(name);
        let sk = &self.d.scene.skeletons[r.skeleton];
        let w = pose.skeletons[r.skeleton].world(sk)[r.bone];
        (head_of(&w), tail_of(&w, sk.bones[r.bone].length))
    }

    fn posed_channel(&self, pose: &ScenePose, name: &str, ch: Channel) -> f64 {
        let r = self.r(name);
        read_channel(&pose.skeletons[r.skeleton].locals[r.bone], &self.d.scene.skeletons[r.skeleton].bones[r.bone].rest_local, ch)
    }

    fn set_attr(&mut self, name: &str, v: f64) {
        let mut a = self.d.scene.rig.attribute(name).unwrap().clone();
        a.value = v;
        self.d.set_attribute(a).unwrap();
    }

    /// The checks every exit rig must pass.
    fn finish(mut self, tag: &str) {
        let scene = self.d.scene.clone();
        let errors: Vec<_> = bw_ir::validate(&scene).into_iter().filter(|i| i.level == bw_ir::IssueLevel::Error).collect();
        assert!(errors.is_empty(), "{tag}: {errors:?}");

        // Every step is undoable, back to an empty scene, and redo is exact.
        let mut steps = 0;
        while self.d.undo().unwrap() {
            steps += 1;
        }
        assert_eq!(self.d.scene, IrScene::default(), "{tag}: undo to empty");
        while self.d.redo().unwrap() {}
        assert_eq!(self.d.scene, scene, "{tag}: redo all ({steps} steps)");

        // Native project: lossless.
        let bytes = bw_project::save_to_bytes(&scene).unwrap();
        let (back, report) = bw_project::load_from_bytes(&bytes).unwrap();
        assert_eq!(back, scene, "{tag}: project round trip");
        assert_eq!(report.count(Category::Dropped), 0, "{}", report.to_text());

        // Skeleton file into an empty scene: same bones and constraints.
        let (skel, _) = bw_project::save_skeleton(&scene, self.sk).unwrap();
        let (cmd, _) = bw_project::load_skeleton(&IrScene::default(), &skel).unwrap();
        let mut empty = IrScene::default();
        cmd.apply(&mut empty).unwrap();
        assert_eq!(empty.skeletons[0].bones, scene.skeletons[0].bones, "{tag}: skeleton file");
        assert_eq!(empty.rig.constraints.len(), scene.rig.constraints.len());

        // Exports: rig data the formats cannot carry is reported, bones survive.
        let reg = registry();
        let dir = std::env::temp_dir().join(format!("bw_m2_exit_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["glb", "fbx"] {
            let path = dir.join(format!("{tag}.{ext}"));
            self.d.export(&reg, &path, false).unwrap_or_else(|e| panic!("{tag}.{ext}: {e}"));
            let report = self.d.reports.last().unwrap();
            let codes: Vec<&str> = report.entries.iter().filter(|e| e.category == Category::Dropped).map(|e| e.code.as_str()).collect();
            if scene.skeletons[0].bones.iter().any(|b| b.display != bw_ir::BoneDisplay::default()) {
                assert!(codes.contains(&"EXPORT_BONE_DISPLAY_DROPPED"), "{tag}.{ext}: {codes:?}");
            }
            let back = Document::open(&reg, &path).unwrap_or_else(|(e, _)| panic!("{tag}.{ext} re-import: {e}"));
            assert_constraints_after_export(&scene, &back.scene, ext, &codes, &format!("{tag}.{ext}"));
            let names = |s: &IrScene| -> Vec<String> {
                let mut v: Vec<String> = s.skeletons.iter().flat_map(|k| k.bones.iter().map(|b| b.name.clone())).collect();
                v.sort();
                v
            };
            assert_eq!(names(&back.scene), names(&scene), "{tag}.{ext}: bones survive export");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Constraints through a format (ADR-0056). glTF keeps every constraint in its extras. FBX re-imports
/// the kinds it has an object for and reports each one it cannot write; neither reports the host's
/// blanket `EXPORT_CONSTRAINTS_DROPPED` any more.
pub(crate) fn assert_constraints_after_export(before: &IrScene, after: &IrScene, ext: &str, codes: &[&str], what: &str) {
    assert!(!codes.contains(&"EXPORT_CONSTRAINTS_DROPPED"), "{what}: {codes:?}");
    let list = |s: &IrScene| -> Vec<(String, &'static str)> { s.rig.constraints.iter().map(|c| (c.name.clone(), c.kind.type_name())).collect() };
    let (want, got) = (list(before), list(after));
    if want.is_empty() {
        return;
    }
    if ext == "glb" {
        assert_eq!(got, want, "{what}: every constraint survives the glTF extras");
    } else {
        let dropped = codes.contains(&"FBX_CONSTRAINT_DROPPED");
        assert!(got.len() <= want.len() && got.iter().all(|g| want.contains(g)), "{what}: FBX adds no constraint: {got:?}");
        assert!(dropped || got.len() == want.len(), "{what}: a constraint lost without FBX_CONSTRAINT_DROPPED: {got:?} of {want:?}");
        assert!(!got.is_empty() || dropped, "{what}: {codes:?}");
    }
}
#[test]
fn humanoid() {
    let mut r = Rig::new("humanoid", 0.9);
    r.tool(rig_tools::chain_through_points(&r.d.scene, r.sk, Some(r.id("root")), "spine", &[[0.0, 0.9, 0.0], [0.0, 1.1, 0.0], [0.0, 1.3, 0.0], [0.0, 1.5, 0.0]]));
    r.add(Some("spine_03"), "neck", [0.0, 1.5, 0.0], [0.0, 1.6, 0.0]);
    r.add(Some("neck"), "head", [0.0, 1.6, 0.0], [0.0, 1.8, 0.0]);
    r.add(Some("spine_03"), "upperarm.L", [0.15, 1.45, 0.0], [0.45, 1.45, -0.02]);
    r.add(Some("upperarm.L"), "forearm.L", [0.45, 1.45, -0.02], [0.72, 1.45, 0.0]);
    r.add(Some("forearm.L"), "hand.L", [0.72, 1.45, 0.0], [0.82, 1.45, 0.0]);
    r.add(Some("root"), "thigh.L", [0.1, 0.9, 0.0], [0.1, 0.5, 0.02]);
    r.add(Some("thigh.L"), "shin.L", [0.1, 0.5, 0.02], [0.1, 0.1, 0.0]);
    r.add(Some("shin.L"), "foot.L", [0.1, 0.1, 0.0], [0.1, 0.0, 0.15]);
    r.props(&["upperarm.L", "forearm.L", "hand.L", "thigh.L", "shin.L", "foot.L"], |p| p.role = BoneRole::Limb);
    r.props(&["spine_01", "spine_02", "spine_03"], |p| p.role = BoneRole::Spine);

    // Controls first, mirrored, so the limb constraints mirror onto them.
    r.control("ik_hand.L", [0.72, 1.45, 0.0], BoneShape::Box);
    r.control("pole_arm.L", [0.45, 1.45, -0.4], BoneShape::Diamond);
    r.control("ik_foot.L", [0.1, 0.1, 0.0], BoneShape::Square);
    r.control("look", [0.0, 1.7, 1.0], BoneShape::Circle);
    let (ik_hand, pole, ik_foot) = (r.id("ik_hand.L"), r.id("pole_arm.L"), r.id("ik_foot.L"));
    r.tool(rig_tools::mirror_bones(&r.d.scene, r.sk, &[ik_hand, pole, ik_foot]));
    let pole_key = r.d.bone_key(r.r("pole_arm.L")).unwrap();
    r.constrain("forearm.L", Some("ik_hand.L"), "two_bone_ik", |k| {
        if let ConstraintKind::TwoBoneIk { pole: p, .. } = k {
            *p = Some(Target::bone(pole_key));
        }
    });
    r.constrain("shin.L", Some("ik_foot.L"), "two_bone_ik", |_| {});
    r.constrain("head", Some("look"), "aim", |_| {});
    r.constrain("spine_02", None, "limit_rotation", |_| {});
    // Mirror the limbs: copies get .R names, partners, sides and constraints.
    let limbs = [r.id("upperarm.L"), r.id("thigh.L")];
    r.tool(rig_tools::mirror_bones(&r.d.scene, r.sk, &limbs));
    for n in ["upperarm.R", "forearm.R", "hand.R", "thigh.R", "shin.R", "foot.R", "ik_hand.R", "pole_arm.R"] {
        let b = r.d.bone(r.r(n)).unwrap();
        assert_eq!(b.side, BoneSide::Right, "{n}");
        assert!(b.symmetry_partner.is_some(), "{n}");
    }
    let ik_r = r.d.scene.rig.constraints.iter().find(|c| c.owner.bone == r.id("forearm.R")).expect("mirrored IK");
    let ConstraintKind::TwoBoneIk { target, pole } = &ik_r.kind else { panic!() };
    assert_eq!(target.bone_key().unwrap().bone, r.id("ik_hand.R"), "target follows the partner");
    assert_eq!(pole.unwrap().bone_key().unwrap().bone, r.id("pole_arm.R"));
    assert!(near(r.rest_head("hand.R"), [-0.72, 1.45, 0.0], 1e-9));
    assert_eq!(r.d.scene.rig.constraints.len(), 6);

    r.d.click_bone(r.r("upperarm.L"), false);
    for n in ["forearm.L", "hand.L"] {
        r.d.click_bone(r.r(n), true);
    }
    r.d.save_selection_set("arm.L").unwrap();

    // Pose: pull both hands in; the hands reach their controls.
    let mut pm = r.pose();
    r.translate(&mut pm, "ik_hand.L", [-0.15, -0.1, 0.1]);
    r.translate(&mut pm, "ik_hand.R", [0.15, -0.1, 0.1]);
    r.translate(&mut pm, "look", [0.5, 0.0, 0.0]);
    let pose = r.solve(&pm);
    for side in ["L", "R"] {
        let (_, tip) = r.posed_ends(&pose, &format!("forearm.{side}"));
        let (goal, _) = r.posed_ends(&pose, &format!("ik_hand.{side}"));
        assert!(near(tip, goal, 1e-4), "{side}: {tip:?} vs {goal:?}");
    }
    let (lh, _) = r.posed_ends(&pose, "hand.L");
    let (rh, _) = r.posed_ends(&pose, "hand.R");
    assert!(near(lh, [-rh[0], rh[1], rh[2]], 1e-4), "symmetric pose gives symmetric hands");
    let (h, t) = r.posed_ends(&pose, "head");
    let (look, _) = r.posed_ends(&pose, "look");
    let aim = bw_math::normalize(sub(t, h)).unwrap();
    let want = bw_math::normalize(sub(look, h)).unwrap();
    assert!(bw_math::dot(aim, want) > 0.9999, "head aims at the look control");
    r.finish("humanoid");
}

#[test]
fn spider() {
    let mut r = Rig::new("spider", 0.3);
    r.tool(rig_tools::chain_through_points(&r.d.scene, r.sk, Some(r.id("root")), "leg", &[[0.2, 0.3, 0.0], [0.5, 0.5, 0.0], [0.9, 0.0, 0.0]]));
    r.props(&["leg_01", "leg_02"], |p| p.role = BoneRole::Limb);
    r.constrain("leg_02", None, "ccd", |k| {
        if let ConstraintKind::Ccd { target, .. } = k {
            *target = Target::Point { position: [0.8, 0.0, 0.1] };
        }
    });
    // Radial 8-fold legs (constraints are copied with them) …
    r.tool(rig_tools::radial_array(&r.d.scene, r.sk, r.id("leg_01"), 8, [0.0, 1.0, 0.0], [0.0; 3]));
    assert_eq!(r.d.scene.skeletons[0].bones.len(), 1 + 16);
    assert_eq!(r.d.scene.rig.constraints.len(), 8);
    let quarter = r.rest_head("leg_01_3"); // 2 × 45° = 90° about +Y
    assert!(near(quarter, [0.0, 0.3, -0.2], 1e-9), "{quarter:?}");
    // … and mirrored fangs.
    r.add(Some("root"), "fang.L", [0.05, 0.25, 0.15], [0.06, 0.15, 0.25]);
    r.constrain("fang.L", None, "hinge", |_| {});
    r.tool(rig_tools::mirror_bones(&r.d.scene, r.sk, &[r.id("fang.L")]));
    assert!(near(r.rest_head("fang.R"), [-0.05, 0.25, 0.15], 1e-9));
    let ConstraintKind::Hinge { axis, .. } = r.d.scene.rig.constraints.last().unwrap().kind else { panic!() };
    assert!(near(axis, [1.0, 0.0, 0.0], 1e-12), "hinge axis mapped axially: {axis:?}");

    // Linked edit: rotating the source leg moves every radial copy.
    r.d.rotate_bone(r.r("leg_01"), [0.0, 0.0, 1.0], 0.2).unwrap();
    let src = r.rest_head("leg_02");
    let copy = r.rest_head("leg_02_3");
    assert!(near(copy, [src[2], src[1], -src[0]], 1e-9), "copy follows: {src:?} {copy:?}");

    let pm = r.pose();
    let pose = r.solve(&pm);
    let (_, tip) = r.posed_ends(&pose, "leg_02");
    assert!(length(sub(tip, [0.8, 0.0, 0.1])) < 0.05, "leg reaches its foot point: {tip:?}");
    r.d.click_bone(r.r("leg_01"), false);
    for k in 2..=8 {
        r.d.click_bone(r.r(&format!("leg_01_{k}")), true);
    }
    r.d.save_selection_set("legs").unwrap();
    assert_eq!(r.d.scene.rig.selection_sets[0].bones.len(), 8);
    r.finish("spider");
}

#[test]
fn snake() {
    let mut r = Rig::new("snake", 0.1);
    let pts: Vec<Vec3> = (0..=10).map(|k| [0.0, 0.05, 0.2 * k as f64]).collect();
    r.tool(rig_tools::chain_through_points(&r.d.scene, r.sk, Some(r.id("root")), "spine", &pts));
    // Split the tail end for more resolution, then merge it back.
    r.tool(rig_tools::split_bone(&r.d.scene, r.sk, r.id("spine_10"), 2));
    assert!(r.d.scene.skeletons[0].bones.iter().any(|b| b.name == "spine_10_2"));
    r.tool(rig_tools::merge_into_parent(&r.d.scene, r.sk, r.id("spine_10_2")));
    assert!(near(tail_of(&r.d.scene.skeletons[0].world_rest_matrices()[r.r("spine_10").bone], r.d.bone(r.r("spine_10")).unwrap().length), [0.0, 0.05, 2.0], 1e-9));
    r.props(&["spine_01", "spine_02"], |p| p.role = BoneRole::Tail);

    r.control("head_ctrl", [0.0, 0.05, 2.0], BoneShape::Sphere);
    r.constrain("head_ctrl", None, "path", |k| {
        if let ConstraintKind::Path { points, offset, follow, .. } = k {
            *points = vec![[0.0, 0.05, 1.6], [0.6, 0.05, 1.4], [1.0, 0.05, 0.8]];
            *offset = 0.5;
            *follow = false;
        }
    });
    r.constrain("spine_10", Some("head_ctrl"), "fabrik", |k| {
        if let ConstraintKind::Fabrik { chain_len, iterations, .. } = k {
            *chain_len = 10;
            *iterations = 64;
        }
    });
    let pm = r.pose();
    let pose = r.solve(&pm);
    let (goal, _) = r.posed_ends(&pose, "head_ctrl");
    let on_path = bw_rig_engine::path_point(&[[0.0, 0.05, 1.6], [0.6, 0.05, 1.4], [1.0, 0.05, 0.8]], false, 0.5).unwrap().0;
    assert!(near(goal, on_path, 1e-9), "control rides the path");
    let (_, tip) = r.posed_ends(&pose, "spine_10");
    assert!(near(tip, goal, 1e-3), "the chain reaches the control: {tip:?} vs {goal:?}");
    assert!(pm.evaluate(&r.d.scene).1.unreached.is_empty(), "target within reach");
    let (base, _) = r.posed_ends(&pose, "spine_01");
    assert!(near(base, [0.0, 0.05, 0.0], 1e-9), "chain base stays put");
    r.finish("snake");
}

#[test]
fn vehicle() {
    let mut r = Rig::new("vehicle", 0.5);
    r.props(&["root"], |p| p.role = BoneRole::Root);
    for (name, z) in [("wheel_front.L", 1.2), ("wheel_rear.L", -1.2)] {
        r.add(Some("root"), name, [0.8, 0.3, z], [0.9, 0.3, z]);
    }
    r.props(&["wheel_front.L", "wheel_rear.L"], |p| p.role = BoneRole::Wheel);
    r.add(Some("root"), "door.L", [0.9, 0.6, 0.6], [0.9, 1.1, 0.6]);
    r.props(&["door.L"], |p| p.role = BoneRole::Hinge);
    r.add(Some("root"), "piston_base", [0.0, 0.5, -0.5], [0.0, 0.8, -0.5]);
    r.add(Some("piston_base"), "piston_rod", [0.0, 0.8, -0.5], [0.0, 1.1, -0.5]);
    r.props(&["piston_base", "piston_rod"], |p| p.role = BoneRole::Piston);
    for a in ["drive", "door", "lift"] {
        r.d.add_attribute(a).unwrap();
    }
    let attr = |n: &str| DriverSource::Attribute { name: n.into() };
    for w in ["wheel_front.L", "wheel_rear.L"] {
        r.constrain(w, None, "driver", |k| {
            *k = ConstraintKind::Driver { source: attr("drive"), channel: Channel::RotateY, ratio: std::f64::consts::TAU, offset: 0.0, clamp: None };
        });
    }
    r.constrain("door.L", None, "driver", |k| {
        *k = ConstraintKind::Driver { source: attr("door"), channel: Channel::RotateX, ratio: 2.0, offset: 0.0, clamp: None };
    });
    r.constrain("door.L", None, "hinge", |k| {
        if let ConstraintKind::Hinge { limits, .. } = k {
            *limits = Some(Range { min: 0.0, max: 90f64.to_radians() });
        }
    });
    r.constrain("piston_rod", None, "driver", |k| {
        *k = ConstraintKind::Driver { source: attr("lift"), channel: Channel::TranslateY, ratio: 1.0, offset: 0.0, clamp: None };
    });
    r.constrain("piston_rod", None, "slider", |k| {
        if let ConstraintKind::Slider { limits, .. } = k {
            *limits = Some(Range { min: 0.0, max: 0.25 });
        }
    });
    let notes = r.tool(rig_tools::mirror_bones(&r.d.scene, r.sk, &[r.id("wheel_front.L"), r.id("wheel_rear.L"), r.id("door.L")]));
    assert!(near(r.rest_head("door.R"), [-0.9, 0.6, 0.6], 1e-9), "{notes:?}");
    assert_eq!(r.d.scene.rig.constraints.len(), 6 + 4);

    // Attributes drive the mechanism; limits clamp it.
    r.set_attr("drive", 0.125);
    r.set_attr("door", 1.0); // 2 rad, past the 90 degree hinge limit
    r.set_attr("lift", 0.9);
    let pm = r.pose();
    let pose = r.solve(&pm);
    for w in ["wheel_front.L", "wheel_rear.L", "wheel_front.R", "wheel_rear.R"] {
        let spin = r.posed_channel(&pose, w, Channel::RotateY);
        assert!((spin.abs() - std::f64::consts::FRAC_PI_4).abs() < 1e-6, "{w} spins an eighth turn: {spin}");
    }
    let door = r.posed_channel(&pose, "door.L", Channel::RotateX);
    assert!((door - 90f64.to_radians()).abs() < 1e-6, "door opens to its limit: {}", door.to_degrees());
    let door_r = r.posed_channel(&pose, "door.R", Channel::RotateX);
    assert!((door_r.abs() - 90f64.to_radians()).abs() < 1e-6, "mirrored door too: {}", door_r.to_degrees());
    let (dl, _) = r.posed_ends(&pose, "door.L");
    let (_, dlt) = r.posed_ends(&pose, "door.L");
    let (_, drt) = r.posed_ends(&pose, "door.R");
    assert!(near(dlt, [-drt[0], drt[1], drt[2]], 1e-6), "doors open symmetrically: {dl:?} {dlt:?} {drt:?}");
    let lift = r.posed_channel(&pose, "piston_rod", Channel::TranslateY);
    assert!((lift - 0.25).abs() < 1e-9, "piston clamped at the slider limit: {lift}");
    r.d.selection = Some(Selection::Bone(r.r("root")));
    r.finish("vehicle");
}
