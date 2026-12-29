//! M2 Studio tests: multi-selection, bone tools through the Document,
//! linked symmetric edits, batch properties, constraints, attributes,
//! selection sets, skeleton files, control shapes and pose mode, plus the
//! headless rig panel.

use crate::document::{BoneRef, Document};
use crate::scene_view::{SceneView, shape_lines};
use crate::studio::{Studio, bone_ends, set_main_target, unique_bone_name};
use crate::tests::{registry, run_ui};
use bw_core::rig_tools;
use bw_ir::{BoneKey, BoneShape, Channel, ConstraintKind, DriverSource, IrScene, Target};
use bw_math::{Vec3, length, sub};
use eframe::egui;

const ROOT: BoneRef = BoneRef { skeleton: 0, bone: 0 };
const ARM: BoneRef = BoneRef { skeleton: 0, bone: 1 };

fn near(a: Vec3, b: Vec3) -> bool {
    length(sub(a, b)) < 1e-9
}

/// Skeleton "rig": root (0,0,0)→(0,1,0) and arm.L (0.2,1,0)→(0.6,1,0).
fn rig() -> Document {
    let mut d = Document::default();
    let sk = d.new_skeleton("rig", 1.0).unwrap();
    assert_eq!(d.selected_bones(), [ROOT], "the new root is selected");
    let out = rig_tools::add_bone(&d.scene, sk, Some(0), "arm.L", [0.2, 1.0, 0.0], [0.6, 1.0, 0.0]);
    d.apply_tool(out, &[]).unwrap();
    assert_eq!(d.selected_bones(), [ARM], "created bones are selected");
    d
}

fn key(d: &Document, b: BoneRef) -> BoneKey {
    d.bone_key(b).unwrap()
}

fn by_name(d: &Document, name: &str) -> BoneRef {
    let sk = &d.scene.skeletons[0];
    BoneRef { skeleton: 0, bone: sk.bones.iter().position(|b| b.name == name).unwrap_or_else(|| panic!("no bone {name}")) }
}

fn mirror(p: Vec3) -> Vec3 {
    [-p[0], p[1], p[2]]
}

#[test]
fn ctrl_click_builds_a_multi_selection() {
    let mut d = rig();
    d.click_bone(ROOT, false);
    assert_eq!(d.selected_bones(), [ROOT]);
    d.click_bone(ARM, true);
    assert_eq!(d.selected_bones(), [ROOT, ARM], "active first");
    assert_eq!(d.selected_in_active_skeleton(), Some((0, vec![0, 1])));
    d.click_bone(ARM, true);
    assert_eq!(d.selected_bones(), [ROOT], "toggled off");
    d.click_bone(ARM, true);
    d.click_bone(ROOT, true);
    assert_eq!(d.selected_bones(), [ARM], "removing the active bone promotes the next");
    d.click_bone(ARM, true);
    assert!(d.selected_bones().is_empty());
    d.click_bone(BoneRef { skeleton: 0, bone: 99 }, false);
    assert!(d.selected_bones().is_empty(), "a missing bone is ignored");

    // Selection sets.
    d.click_bone(ROOT, false);
    d.click_bone(ARM, true);
    d.save_selection_set("both").unwrap();
    assert!(d.save_selection_set("  ").is_err());
    d.click_bone(ROOT, false);
    assert!(d.select_set("both"));
    assert_eq!(d.selected_bones(), [ROOT, ARM]);
    assert!(!d.select_set("nope"));
    d.remove_selection_set("both").unwrap();
    assert!(d.scene.rig.selection_sets.is_empty());
    d.selection = None;
    d.multi.clear();
    assert!(d.save_selection_set("empty").is_err(), "nothing selected");
}

#[test]
fn bone_collections_add_rename_and_undo() {
    let mut d = rig();
    d.click_bone(ROOT, false);
    d.save_selection_set("spine").unwrap();
    // Adding the arm to the collection keeps both bones.
    d.click_bone(ARM, true);
    d.add_selection_to_set("spine").unwrap();
    assert_eq!(d.scene.rig.selection_sets[0].bones.len(), 2);
    // A selection with no new bones is refused.
    assert!(d.add_selection_to_set("spine").is_err());
    // Renaming is one undo step and keeps the bones.
    let before = d.history.undo_labels().len();
    d.rename_selection_set("spine", "upper").unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1);
    assert_eq!(d.scene.rig.selection_sets[0].name, "upper");
    assert_eq!(d.scene.rig.selection_sets[0].bones.len(), 2);
    // A duplicate name and a missing collection are refused.
    d.save_selection_set("legs").unwrap();
    assert!(d.rename_selection_set("upper", "legs").is_err());
    assert!(d.rename_selection_set("nope", "x").is_err());
    // Undo drops "legs" first, then the rename.
    d.undo().unwrap();
    assert_eq!(d.scene.rig.selection_sets.len(), 1);
    d.undo().unwrap();
    assert_eq!(d.scene.rig.selection_sets[0].name, "spine");
    assert_eq!(d.scene.rig.selection_sets[0].bones.len(), 2);
}

#[test]
fn the_active_bone_follows_its_key_through_undo() {
    let mut d = rig();
    d.click_bone(ROOT, false);
    assert_eq!(d.delete_selected_bones().unwrap(), 1);
    assert!(d.selected_bones().is_empty(), "deleted bones are deselected");
    assert_eq!(d.scene.skeletons[0].bones.len(), 1);
    d.click_bone(BoneRef { skeleton: 0, bone: 0 }, false); // arm.L, now first
    d.undo().unwrap();
    assert_eq!(d.selected_bones(), [ARM], "still arm.L after the root came back before it");
    assert_eq!(d.bone(ARM).unwrap().name, "arm.L");
}

#[test]
fn tools_are_single_undo_steps() {
    let mut d = rig();
    let steps = d.history.undo_labels().len();
    let k = key(&d, ARM);
    let out = rig_tools::extrude(&d.scene, k.skeleton, k.bone, None);
    d.apply_tool(out, &[]).unwrap();
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    let new = d.selected_bone().unwrap();
    assert_eq!(d.bone(new).unwrap().name, "arm.L_01");
    let (h, t) = bone_ends(&d.scene, new).unwrap();
    assert!(near(h, [0.6, 1.0, 0.0]) && near(t, [1.0, 1.0, 0.0]), "{h:?} {t:?}");
    assert_eq!(unique_bone_name(&d.scene, 0, "arm.L"), "arm.L_02");
    assert_eq!(unique_bone_name(&d.scene, 0, "free"), "free");

    // A failing tool records nothing.
    let bad = rig_tools::split_bone(&d.scene, k.skeleton, k.bone, 1);
    assert!(d.apply_tool(bad, &[]).unwrap_err().contains("TOOL_ARG_INVALID"));
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    d.undo().unwrap();
    assert_eq!(d.scene.skeletons[0].bones.len(), 2);
    assert!(d.selected_bone().is_none(), "the created bone is gone");
}

#[test]
fn linked_symmetry_moves_the_partner_in_the_same_step() {
    let mut d = rig();
    let k = key(&d, ARM);
    let out = rig_tools::mirror_bones(&d.scene, k.skeleton, &[k.bone]);
    d.apply_tool(out, &[]).unwrap();
    let right = by_name(&d, "arm.R");
    let (h, t) = bone_ends(&d.scene, right).unwrap();
    assert!(near(h, [-0.2, 1.0, 0.0]) && near(t, [-0.6, 1.0, 0.0]));

    let mut s = d.scene.rig.symmetry.clone();
    s.linked = true;
    d.set_symmetry(s.clone()).unwrap();
    d.set_symmetry(s).unwrap(); // unchanged: no step
    let steps = d.history.undo_labels().len();
    d.rotate_bone(ARM, [0.0, 0.0, 1.0], 0.4).unwrap();
    assert_eq!(d.history.undo_labels().len(), steps + 1, "edit and follow are one step");
    let (lh, lt) = bone_ends(&d.scene, ARM).unwrap();
    let (rh, rt) = bone_ends(&d.scene, right).unwrap();
    assert!(lt[1] > 1.0, "arm.L rotated up");
    assert!(near(rh, mirror(lh)) && near(rt, mirror(lt)), "arm.R mirrors arm.L");
    d.undo().unwrap();
    let (rh, rt) = bone_ends(&d.scene, right).unwrap();
    assert!(near(rh, [-0.2, 1.0, 0.0]) && near(rt, [-0.6, 1.0, 0.0]), "both undone");

    // Pivot tools follow too.
    let out = rig_tools::move_tail(&d.scene, k.skeleton, k.bone, [0.6, 1.2, 0.0]);
    d.apply_tool(out, &[k]).unwrap();
    let (_, rt) = bone_ends(&d.scene, right).unwrap();
    assert!(near(rt, [-0.6, 1.2, 0.0]), "{rt:?}");
}

#[test]
fn batch_properties_shapes_and_hidden_bones() {
    let mut d = rig();
    d.click_bone(ROOT, false);
    d.click_bone(ARM, true);
    let steps = d.history.undo_labels().len();
    let sel = d.selected_bones();
    d.edit_props(&sel, |p| {
        p.deform = false;
        p.display.shape = BoneShape::Circle;
    })
    .unwrap();
    assert_eq!(d.history.undo_labels().len(), steps + 1);
    assert!(d.scene.skeletons[0].bones.iter().all(|b| !b.deform && b.display.shape == BoneShape::Circle));
    d.edit_props(&sel, |p| p.deform = false).unwrap();
    assert_eq!(d.history.undo_labels().len(), steps + 1, "no-op edits record nothing");

    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let circle = shape_lines(&d.bone(ARM).unwrap().display, 1.0).len();
    assert_eq!(circle, 24);
    assert_eq!(v.bone_lines(&d.scene, &sel).len(), 2 * (2 + 2 * circle));
    // The circle is drawn around the head, size × length in radius.
    let seg = v.bones[1];
    let lines = v.bone_lines(&d.scene, &[]);
    let per_bone = 2 + 2 * circle; // bone line + circle segments
    let r = (glam::Vec3::from_array(lines[per_bone + 2].position) - seg.head).length();
    assert!((r - 0.4).abs() < 1e-4, "{r}");

    for (shape, n) in [(BoneShape::Octahedral, 0), (BoneShape::Stick, 0), (BoneShape::Sphere, 72), (BoneShape::Square, 4), (BoneShape::Box, 12), (BoneShape::Diamond, 12), (BoneShape::Arrow, 3)] {
        let disp = bw_ir::BoneDisplay { shape, ..Default::default() };
        assert_eq!(shape_lines(&disp, 1.0).len(), n, "{shape:?}");
    }
    let custom = bw_ir::BoneDisplay { shape: BoneShape::Custom, custom: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0; 3]], ..Default::default() };
    assert_eq!(shape_lines(&custom, 2.0), [[glam::Vec3::ZERO, glam::Vec3::new(2.0, 0.0, 0.0)]], "odd trailing point ignored");

    d.edit_props(&[ROOT], |p| p.display.hidden = true).unwrap();
    v.evaluate(&d.scene);
    assert_eq!(v.bones.len(), 1, "hidden bones are not drawn");
    assert_eq!(v.bones[0].bone, ARM);
}

#[test]
fn constraints_attributes_and_skeleton_files() {
    let mut d = rig();
    assert!(d.add_constraint("aim").is_ok());
    let ConstraintKind::Aim { target: Target::Point { .. }, .. } = d.scene.rig.constraints[0].kind else { panic!("point target by default") };
    d.click_bone(ROOT, true); // arm active, root second
    let fab = d.add_constraint("fabrik").unwrap();
    let ConstraintKind::Fabrik { target, .. } = &d.scene.rig.constraint(fab).unwrap().kind else { panic!() };
    assert_eq!(*target, Target::bone(key(&d, ROOT)), "second selected bone is the target");
    d.move_constraint(fab, -1).unwrap();
    assert_eq!(d.scene.rig.constraints[0].id, fab);
    d.move_constraint(fab, -1).unwrap(); // already first
    let mut c = d.scene.rig.constraint(fab).unwrap().clone();
    c.influence = 0.5;
    set_main_target(&mut c.kind, Target::Point { position: [1.0, 2.0, 3.0] });
    d.set_constraint(c.clone()).unwrap();
    assert_eq!(d.scene.rig.constraint(fab), Some(&c));
    c.influence = 2.0;
    assert!(d.set_constraint(c).unwrap_err().contains("CONSTRAINT_INFLUENCE"));
    assert!(d.add_constraint("bogus").is_err());
    d.remove_constraint(fab).unwrap();
    assert!(d.move_constraint(fab, 1).is_err());

    d.add_attribute("open").unwrap();
    assert!(d.add_attribute(" ").is_err());
    let mut a = d.scene.rig.attribute("open").unwrap().clone();
    a.value = 0.7;
    d.set_attribute(a).unwrap();
    assert_eq!(d.scene.rig.attribute("open").unwrap().value, 0.7);
    d.selection = Some(crate::document::Selection::Bone(ARM));
    d.multi.clear();
    let drv = d.add_constraint("driver").unwrap();
    assert!(matches!(&d.scene.rig.constraint(drv).unwrap().kind, ConstraintKind::Driver { .. }));

    // Skeleton files.
    let dir = std::env::temp_dir().join(format!("bw_m2_skel_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("rig.bwskel");
    d.save_skeleton_file(0, &path).unwrap();
    assert!(d.save_skeleton_file(5, &path).is_err());
    let n = d.scene.rig.constraints.len();
    let report = d.load_skeleton_file(&path).unwrap();
    assert!(report.entries.iter().any(|e| e.code == "SKELETON_ATTRIBUTE_SHARED"));
    assert_eq!(d.scene.skeletons.len(), 2);
    assert_eq!(d.scene.rig.constraints.len(), 2 * n);
    d.undo().unwrap();
    assert_eq!(d.scene.skeletons.len(), 1, "loading is one undo step");
    std::fs::write(dir.join("bad.bwskel"), b"{").unwrap();
    assert!(d.load_skeleton_file(&dir.join("bad.bwskel")).is_err());
    assert!(d.load_skeleton_file(&dir.join("missing.bwskel")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
    d.remove_attribute("open").unwrap();
    assert!(d.scene.rig.attributes.is_empty());
}

#[test]
fn rig_components_add_mechanisms_in_one_undo_step() {
    let mut d = rig();
    d.click_bone(ROOT, true); // arm active (owner), root second (drive source)
    let before = d.history.undo_labels().len();
    d.add_component("wheel").unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "one undo step");
    assert_eq!(d.scene.rig.constraints.len(), 2, "a wheel is a hinge plus its driver");
    assert!(matches!(d.scene.rig.constraints[0].kind, ConstraintKind::Hinge { limits: None, .. }));
    let ConstraintKind::Driver { source, channel, ratio, .. } = &d.scene.rig.constraints[1].kind else { panic!() };
    assert_eq!(*channel, Channel::RotateX);
    assert_eq!(*ratio, 1.0);
    assert!(matches!(source, DriverSource::Bone { bone, .. } if *bone == key(&d, ROOT).bone), "the second selected bone drives the wheel");
    d.undo().unwrap();
    assert_eq!(d.scene.rig.constraints.len(), 0, "one undo removes the whole wheel");
    d.redo().unwrap();
    assert_eq!(d.scene.rig.constraints.len(), 2);
    d.add_component("piston").unwrap();
    assert_eq!(d.scene.rig.constraints.len(), 4, "a piston is a slider plus its driver");
    d.add_component("hinge").unwrap();
    d.add_component("look_at").unwrap();
    assert_eq!(d.scene.rig.constraints.len(), 6);
    assert!(matches!(d.scene.rig.constraints[5].kind, ConstraintKind::Aim { .. }));
    d.add_component("eyes").unwrap();
    assert_eq!(d.scene.rig.constraints.len(), 7);
    assert!(matches!(d.scene.rig.constraints[6].kind, ConstraintKind::EyeLookAt { cone, .. } if (cone - 0.5).abs() < 1e-9), "{:?}", d.scene.rig.constraints[6].kind);
    assert!(d.add_component("bogus").is_err());
}

#[test]
fn rig_component_library_builds_chains_with_constraints() {
    let mut d = rig();
    d.click_bone(ROOT, true); // arm.L active: the component continues from it
    let before = d.history.undo_labels().len();
    let created = d.add_rig_component("leg", None).unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "one undo step");
    assert_eq!(created.len(), 5);
    let names: Vec<String> = created.iter().map(|b| d.scene.skeletons[0].bones.iter().find(|x| x.id == *b).unwrap().name.clone()).collect();
    assert_eq!(names, ["leg_hip", "leg_knee", "leg_ankle", "leg_foot", "leg_toe"]);
    // The knee and ankle carry hinges; every segment is a child of the one before.
    let sk = &d.scene.skeletons[0];
    let pos = |b: u32| sk.bones.iter().position(|x| x.id == b).unwrap();
    let hinges: Vec<usize> = d.scene.rig.constraints.iter().filter(|c| matches!(c.kind, ConstraintKind::Hinge { .. })).map(|c| pos(c.owner.bone)).collect();
    assert_eq!(hinges, [pos(created[1]), pos(created[2])]);
    // A count override works; a spline component springs every segment.
    let t = d.add_rig_component("tentacle", Some(3)).unwrap();
    assert_eq!(t.len(), 3);
    let springs = d.scene.rig.constraints.iter().filter(|c| matches!(c.kind, ConstraintKind::Spring { .. })).count();
    assert_eq!(springs, 3);
    assert!(d.add_rig_component("bogus", None).is_err());
    d.undo().unwrap();
    let springs = d.scene.rig.constraints.iter().filter(|c| matches!(c.kind, ConstraintKind::Spring { .. })).count();
    assert_eq!(springs, 0, "the tentacle was one undo step");
}

fn segment(s: &Studio, b: BoneRef) -> (glam::Vec3, glam::Vec3) {
    let seg = s.view.bones.iter().find(|x| x.bone == b).unwrap();
    (seg.head, seg.tail)
}

#[test]
fn pose_mode_evaluates_constraints_without_touching_the_scene() {
    let mut s = Studio::new(registry());
    s.doc = rig();
    let id = s.doc.add_constraint("aim").unwrap();
    let mut c = s.doc.scene.rig.constraint(id).unwrap().clone();
    set_main_target(&mut c.kind, Target::Point { position: [0.2, 1.0, 1.0] });
    s.doc.set_constraint(c).unwrap();
    s.evaluate();
    let (h, t) = segment(&s, ARM);
    assert!((t - h).normalize().abs_diff_eq(glam::Vec3::X, 1e-5), "rig mode shows rest");

    s.set_pose_mode(true);
    s.evaluate();
    let (h, t) = segment(&s, ARM);
    assert!((t - h).normalize().abs_diff_eq(glam::Vec3::Z, 1e-4), "aimed at +Z: {h} {t}");
    assert_eq!(s.constraint_stats.as_ref().unwrap().applied, 1);

    let scene: IrScene = s.doc.scene.clone();
    let steps = s.doc.history.undo_labels().len();
    s.rotate_selected(ROOT, [0.0, 0.0, 1.0], 0.5);
    s.evaluate();
    let (_, rt) = segment(&s, ROOT);
    assert!(rt.x < -0.3, "root posed: {rt}");
    assert_eq!(s.doc.scene, scene, "posing does not edit the scene");
    assert_eq!(s.doc.history.undo_labels().len(), steps);

    // Rig edits in pose mode keep the pose of existing bones.
    let k = s.doc.bone_key(ARM).unwrap();
    let out = rig_tools::extrude(&s.doc.scene, k.skeleton, k.bone, None);
    s.doc.apply_tool(out, &[]).unwrap();
    s.evaluate();
    assert!(segment(&s, ROOT).1.x < -0.3, "pose kept after adding a bone");
    assert_eq!(s.pose.as_ref().unwrap().fk.skeletons[0].locals.len(), 3);

    s.set_pose_mode(false);
    s.evaluate();
    assert!(segment(&s, ROOT).1.x.abs() < 1e-6, "leaving pose mode shows rest");
    assert!(s.constraint_stats.is_none());
}

#[test]
fn rig_panel_runs_headless_and_delete_key_removes_bones() {
    let mut s = Studio::new(registry());
    s.doc = rig();
    s.doc.add_attribute("open").unwrap();
    s.doc.add_constraint("hinge").unwrap();
    s.doc.click_bone(ROOT, true);
    s.doc.save_selection_set("both").unwrap();
    s.set_pose_mode(true);
    // The rig panel is a dock tab (ADR-0033): show it.
    s.open_tab(crate::studio::Tab::Rig);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for want in ["Pose mode", "Bone tools", "Bone properties", "Constraints", "Attributes", "Selection sets", "Symmetry", "Mirror selected", "Radial array"] {
        assert!(labels.iter().any(|l| l.contains(want)), "missing {want:?} in {labels:?}");
    }
    assert!(labels.iter().any(|l| l.contains("2 bone(s) selected")));

    s.set_pose_mode(false);
    let key = |k: egui::Key, modifiers: egui::Modifiers| egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers };
    run_ui(&mut s, &ctx, vec![key(egui::Key::Delete, egui::Modifiers::NONE)]);
    assert!(s.doc.scene.skeletons[0].bones.is_empty(), "{}", s.status);
    assert!(s.doc.scene.rig.constraints.is_empty(), "owned constraints go with their bones");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Z, egui::Modifiers::COMMAND)]);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), 2);
    assert_eq!(s.doc.scene.rig.constraints.len(), 1);
}
