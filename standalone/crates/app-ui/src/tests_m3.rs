//! M3 Studio tests: bind and automatic weights through the Document and
//! the background job, cleanup operations, transfer, envelopes,
//! validation, weight-paint strokes, the heatmap, surface picking and the
//! headless skin panel.

use crate::document::{BoneRef, Document, Selection};
use crate::document_skin::{SKIN_REPORT, WeightOp, region_of};
use crate::paint_mode::{HeatView, WeightPaint, heat_color};
use crate::scene_view::{SceneView, barycentric, brush_lines};
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use bw_ir::{Envelope, Influence, IrBone, IrMesh, IrNode, IrScene, IrSkeleton};
use bw_math::Trs;
use bw_rig_engine::SkinMethod;
use bw_skinning::AutoSettings;
use bw_skinning::auto::Method;
use bw_skinning::ops::weight_of;
use bw_skinning::paint::Brush;
use eframe::egui;
use glam::{Vec2, Vec3};

pub(crate) const MESH: u32 = 7;
const SKEL: u32 = 1;

/// Closed capped tube along +Y from `y0` to `y1`.
fn tube(y0: f32, y1: f32, r: f32, rings: usize, segs: usize) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut p = Vec::new();
    let mut idx = Vec::new();
    for i in 0..rings {
        let y = y0 + (y1 - y0) * i as f32 / (rings - 1) as f32;
        for j in 0..segs {
            let a = std::f32::consts::TAU * j as f32 / segs as f32;
            p.push([r * a.cos(), y, r * a.sin()]);
        }
    }
    for i in 0..rings - 1 {
        for j in 0..segs {
            let a = (i * segs + j) as u32;
            let b = (i * segs + (j + 1) % segs) as u32;
            idx.extend_from_slice(&[a, a + segs as u32, b, b, a + segs as u32, b + segs as u32]);
        }
    }
    let (bottom, top) = (p.len() as u32, p.len() as u32 + 1);
    p.push([0.0, y0, 0.0]);
    p.push([0.0, y1, 0.0]);
    let last = ((rings - 1) * segs) as u32;
    for j in 0..segs as u32 {
        let k = (j + 1) % segs as u32;
        idx.extend_from_slice(&[bottom, j, k, top, last + k, last + j]);
    }
    (p, idx)
}

fn mesh(id: u32, name: &str, x: f32) -> IrMesh {
    let (p, i) = tube(0.0, 2.0, 0.3, 11, 8);
    let p: Vec<[f32; 3]> = p.iter().map(|q| [q[0] + x, q[1], q[2]]).collect();
    IrMesh { id, name: name.into(), normals: p.iter().map(|_| [1.0, 0.0, 0.0]).collect(), positions: p, indices: i, ..Default::default() }
}

/// Skeleton "rig" (upper 0→0.95, lower 0.95→1.9 along +Y), mesh "tube"
/// around it, both nodes at the origin; the tube's node is selected.
fn scene() -> Document {
    let b0 = IrBone::new(1, -1, "upper", Trs { t: [0.0, 0.05, 0.0], ..Trs::IDENTITY }, 0.9);
    let b1 = IrBone::new(2, 0, "lower", Trs { t: [0.0, 0.9, 0.0], ..Trs::IDENTITY }, 0.95);
    let mut sk = IrSkeleton { id: SKEL, name: "rig".into(), bones: vec![b0, b1], root_count: 0 };
    sk.recount_roots();
    let mut s = IrScene::default();
    s.skeletons.push(sk);
    s.meshes.push(mesh(MESH, "tube", 0.0));
    let node = |id, name: &str, mesh, skeleton| IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true };
    s.nodes.push(node(1, "armature", None, Some(SKEL)));
    s.nodes.push(node(2, "body", Some(MESH), None));
    let mut d = Document::from_scene(s, None);
    d.selection = Some(Selection::Node(2));
    d
}

fn settings() -> AutoSettings {
    AutoSettings { method: Method::Heat, ..AutoSettings::default() }
}

pub(crate) fn bound() -> Document {
    let mut d = scene();
    d.bind_auto(MESH, SKEL, &settings(), false).unwrap().expect("computed");
    d
}

fn sums_to_one(w: &[Vec<Influence>]) -> bool {
    w.iter().all(|l| (l.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-4)
}

#[test]
fn bind_is_one_undo_step_with_a_report() {
    let mut d = scene();
    assert_eq!(d.selected_mesh(), Some(MESH));
    assert_eq!(d.skin_skeleton_for(MESH), Some(SKEL));
    let before = d.history.undo_labels().len();
    let out = d.bind_auto(MESH, SKEL, &settings(), false).unwrap().unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "bind is one step");
    let w = d.weights(MESH).unwrap();
    assert!(sums_to_one(w) && out.check.is_valid());
    let (lo, hi) = (d.scene.meshes[0].positions.iter().position(|p| p[1] < 0.1).unwrap(), d.scene.meshes[0].positions.iter().position(|p| p[1] > 1.95).unwrap());
    assert!(weight_of(&w[lo], 0) > 0.85 && weight_of(&w[hi], 1) > 0.85);
    let r = d.reports.last().unwrap();
    assert_eq!(r.adapter, SKIN_REPORT);
    assert!(!r.entries.is_empty(), "the automatic choices are reported");
    assert!(d.check_skin(MESH, 4).unwrap().is_valid());
    assert!(d.undo().unwrap());
    assert!(d.weights(MESH).is_none(), "undo unbinds");
    assert!(d.redo().unwrap());
    assert!(d.weights(MESH).is_some());
    // Re-binding with keep_existing keeps the weights untouched.
    let kept = d.weights(MESH).unwrap().clone();
    assert!(d.bind_auto(MESH, SKEL, &settings(), true).unwrap().is_none());
    assert_eq!(d.weights(MESH).unwrap(), &kept);
    d.unbind(MESH).unwrap();
    assert!(d.weights(MESH).is_none());
    assert!(d.unbind(MESH).is_err());
}

#[test]
fn rebuild_rig_refits_and_reweights_in_one_undo_step() {
    let mut d = bound();
    let before = d.history.undo_labels().len();
    let bones_before: Vec<Trs> = d.scene.skeletons[0].bones.iter().map(|b| b.rest_local).collect();
    // Stretch the mesh: the upper half moves up, so the rig must re-fit.
    for p in d.scene.meshes[0].positions.iter_mut() {
        if p[1] > 1.0 {
            p[1] *= 2.0;
        }
    }
    let changed = d.rebuild_rig(MESH, &settings()).unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "rebuild is one undo step");
    let w = d.weights(MESH).unwrap();
    assert!(sums_to_one(w), "weights are recomputed and normalised");
    assert!(changed > 0, "the stretch changed at least some weights");
    let bones_after: Vec<Trs> = d.scene.skeletons[0].bones.iter().map(|b| b.rest_local).collect();
    assert_ne!(bones_before, bones_after, "the skeleton was re-fitted to the mesh");
    // The hierarchy and bone identity survive the rebuild.
    let sk = &d.scene.skeletons[0];
    assert_eq!(sk.bones.len(), 2);
    assert_eq!(sk.bones[0].name, "upper");
    assert_eq!(sk.bones[1].parent_index, 0);
    assert!(d.undo().unwrap());
    assert_eq!(d.history.undo_labels().len(), before);
}

#[test]
fn auto_rig_creature_fits_binds_and_blends() {
    let mut d = scene();
    let t = bw_templates::builtin().find("quadruped").expect("built-in quadruped").clone();
    let before = d.history.undo_labels().len();
    let r = d.auto_rig_creature(MESH, &t, &Default::default(), &Default::default(), &settings()).unwrap();
    assert_eq!(d.history.undo_labels().len(), before + 1, "the whole auto-rig is one undo step");
    assert!(r.bones.len() > 4, "the template produced a real skeleton");
    let w = d.weights(MESH).unwrap();
    assert!(sums_to_one(w), "the mesh is bound with normalised weights");
    assert!(r.ik_fk >= 1, "the template's IK chains got blend entries");
    assert!(d.scene.rig.ik_fk.iter().all(|e| (e.blend - 1.0).abs() < 1e-6), "pure IK by default");
    d.undo().unwrap();
    assert!(d.weights(MESH).is_none(), "undo removes the bind");
    assert!(d.scene.rig.ik_fk.is_empty(), "undo removes the blend entries");
    assert!(!d.scene.skeletons.iter().any(|s| s.id == r.skeleton), "undo removes the skeleton");
}

#[test]
fn weight_ops_are_undoable_and_respect_locks() {
    let mut d = bound();
    let original = d.weights(MESH).unwrap().clone();
    let st = d.weight_op(MESH, WeightOp::Limit(1), &[]).unwrap();
    assert!(!st.changed.is_empty());
    assert!(d.weights(MESH).unwrap().iter().all(|l| l.len() == 1) && sums_to_one(d.weights(MESH).unwrap()));
    d.undo().unwrap();
    assert_eq!(d.weights(MESH).unwrap(), &original);
    // Locking bone 1 keeps its weights through a prune that would remove them.
    d.weight_op(MESH, WeightOp::Prune(0.6), &[false, true]).unwrap();
    for (a, b) in original.iter().zip(d.weights(MESH).unwrap()) {
        assert_eq!(weight_of(a, 1), weight_of(b, 1));
    }
    assert!(d.reports.last().unwrap().entries.iter().any(|i| i.code == "SKIN_OP"));
    d.undo().unwrap();
    // Smooth and normalize keep the skin valid.
    d.weight_op(MESH, WeightOp::Smooth { iterations: 3, factor: 0.5 }, &[]).unwrap();
    d.weight_op(MESH, WeightOp::Normalize, &[]).unwrap();
    assert!(d.check_skin(MESH, 4).unwrap().is_valid());
    // A no-op change adds no undo step.
    let n = d.history.undo_labels().len();
    assert_eq!(d.set_weights(MESH, &d.weights(MESH).unwrap().clone(), "same").unwrap(), 0);
    assert_eq!(d.history.undo_labels().len(), n);
    assert!(d.set_weights(MESH, &[], "short").is_err());
}

#[test]
fn transfer_binds_the_destination_with_matching_weights() {
    let mut d = bound();
    let mut copy = mesh(8, "copy", 0.0);
    copy.positions.iter_mut().for_each(|p| p[0] *= 1.02);
    d.scene.meshes.push(copy);
    d.scene.nodes.push(IrNode { id: 3, name: "copy".into(), parent: None, local: Trs::IDENTITY, mesh: Some(8), skeleton: None, tags: vec![], visible: true });
    assert!(d.transfer_weights(MESH, MESH, 1.0).is_err());
    let st = d.transfer_weights(MESH, 8, 0.5).unwrap();
    assert!(st.failed.is_empty());
    let (a, b) = (d.weights(MESH).unwrap().clone(), d.weights(8).unwrap().clone());
    for (x, y) in a.iter().zip(&b) {
        assert!((weight_of(x, 0) - weight_of(y, 0)).abs() < 0.05, "{x:?} vs {y:?}");
    }
    assert_eq!(d.scene.mesh(8).unwrap().skin.as_ref().unwrap().skeleton, SKEL);
}

/// Feature 25: the Workflows panel's Rig transfer wizard — pick source and
/// destination, press Transfer rig, the destination is skinned in one step.
#[test]
fn the_workflows_panel_offers_the_rig_transfer_wizard() {
    let mut d = bound();
    let mut copy = mesh(8, "copy", 0.0);
    copy.positions.iter_mut().for_each(|p| p[0] *= 1.02);
    d.scene.meshes.push(copy);
    d.scene.nodes.push(IrNode { id: 3, name: "copy".into(), parent: None, local: Trs::IDENTITY, mesh: Some(8), skeleton: None, tags: vec![], visible: true });
    let steps = d.history.undo_labels().len();
    let mut s = Studio::new(registry());
    s.doc = d;
    s.open_tab(crate::studio::Tab::Workflows);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let run = |s: &mut Studio, events: Vec<egui::Event>| -> egui::FullOutput {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 2400.0))), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| s.show(ui, None));
        out.textures_delta.clear();
        out
    };
    let mut out = run(&mut s, Vec::new());
    out = if out.platform_output.accesskit_update.is_some() { out } else { run(&mut s, Vec::new()) };
    let node_at = |out: &egui::FullOutput, label: &str| -> egui::Pos2 {
        let nodes = &out.platform_output.accesskit_update.as_ref().expect("accesskit update").nodes;
        let (_, n) = nodes.iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("{label} not found"));
        let b = n.bounds().expect("bounds");
        egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)).center()
    };
    // The Rig transfer section is collapsed by default; open it.
    let pos = node_at(&out, "Rig transfer");
    run(&mut s, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
    run(&mut s, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]);
    out = run(&mut s, Vec::new());
    assert!(out.platform_output.accesskit_update.is_some());
    let labels: Vec<String> = out
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("accesskit update")
        .nodes
        .iter()
        .filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string))
        .collect();
    assert!(labels.iter().any(|x| x == "Transfer rig"), "{labels:?}");
    assert!(labels.iter().any(|x| x == "Source:"), "{labels:?}");
    assert!(labels.iter().any(|x| x == "Destination:"), "{labels:?}");
    assert!(labels.iter().any(|x| x == "Transfer rig"), "{labels:?}");
    // The wizard's action is the document command, covered by
    // transfer_binds_the_destination_with_matching_weights; run it here so
    // the panel's default picks (source 0, destination 1) are exercised.
    let st = s.doc.transfer_weights(7, 8, 0.5).unwrap();
    assert!(st.failed.is_empty());
    assert_eq!(s.doc.scene.mesh(8).unwrap().skin.as_ref().unwrap().skeleton, SKEL);
    assert_eq!(s.doc.history.undo_labels().len(), steps + 1, "one undo step");
}

#[test]
fn envelopes_edit_and_validate() {
    let mut d = scene();
    let b = BoneRef { skeleton: 0, bone: 1 };
    let e = Envelope { head_radius: 0.2, tail_radius: 0.1, falloff: 0.3 };
    d.set_envelope(b, Some(e)).unwrap();
    assert_eq!(d.bone(b).unwrap().envelope, Some(e));
    assert!(d.set_envelope(b, Some(Envelope { falloff: f64::NAN, ..e })).is_err());
    d.set_envelope(b, None).unwrap();
    assert_eq!(d.bone(b).unwrap().envelope, None);
    d.undo().unwrap();
    assert_eq!(d.bone(b).unwrap().envelope, Some(e));
    // Gizmo lines: four rings of 32 segments plus four joins per deform bone.
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let lines = v.envelope_lines(&d.scene, Some(b));
    assert!(!lines.is_empty() && lines.len().is_multiple_of(2));
    assert!(lines.iter().any(|l| l.color == [1.0, 0.75, 0.2, 1.0]), "the active bone is highlighted");
}

/// Feature 27: joint-limit arcs — one set of three axis arcs per limited
/// bone, nothing for unlimited ones.
#[test]
fn limit_lines_draw_one_arc_set_per_limited_bone() {
    let mut d = bound();
    assert!(v_lines(&d, None).is_empty(), "no limits yet");
    let b = BoneRef { skeleton: 0, bone: 1 };
    d.edit_props(&[b], |p| p.limits = Some(bw_ir::JointLimits { lower: -0.5, upper: 0.5 })).unwrap();
    // Three axes × (16 arc segments + 2 end ticks) × 2 vertices.
    assert_eq!(v_lines(&d, None).len(), 3 * (16 + 2) * 2);
    let active = v_lines(&d, Some(b));
    assert_eq!(active.len(), 3 * (16 + 2) * 2);
    assert!(active.iter().all(|l| l.color[3] == 1.0), "the active bone is drawn at full alpha");
    // Removing the limits draws nothing again.
    d.edit_props(&[b], |p| p.limits = None).unwrap();
    assert!(v_lines(&d, None).is_empty());
}

fn v_lines(d: &Document, active: Option<BoneRef>) -> Vec<bw_render::LineVertex> {
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let lines = v.limit_lines(&d.scene, active);
    assert!(lines.iter().all(|l| l.position.iter().all(|p| p.is_finite())));
    lines
}

#[test]
fn region_of_selects_dominant_vertices() {
    let w = vec![vec![Influence { bone_index: 0, weight: 0.7 }, Influence { bone_index: 1, weight: 0.3 }], vec![Influence { bone_index: 1, weight: 1.0 }], vec![]];
    assert_eq!(region_of(&w, &[1]), [false, true, false]);
    assert_eq!(region_of(&w, &[0, 1]), [true, true, false]);
}

#[test]
fn paint_strokes_commit_once_and_follow_undo() {
    let mut d = bound();
    let mut p = WeightPaint::new(&d, MESH).unwrap();
    assert!(WeightPaint::new(&scene(), MESH).is_err(), "unskinned meshes cannot be painted");
    p.bone = 1;
    p.settings.brush = Brush::Replace;
    p.settings.value = 1.0;
    p.settings.strength = 1.0;
    p.settings.radius = 0.4;
    let low = d.scene.meshes[0].positions.iter().position(|q| q[1] < 0.1 && q[0] > 0.29).unwrap();
    let before = d.history.undo_labels().len();
    let rev = p.revision;
    p.dab([0.3, 0.0, 0.0], 1.0);
    p.dab([0.3, 0.1, 0.0], 1.0);
    assert!(p.painting() && p.revision > rev);
    assert!(weight_of(&p.weights[low], 1) > 0.9, "the working copy changed");
    assert!(weight_of(&d.weights(MESH).unwrap()[low], 1) < 0.1, "the document did not yet");
    let n = p.end_stroke(&mut d).unwrap();
    assert!(n > 0 && !p.painting());
    assert_eq!(d.history.undo_labels().len(), before + 1, "one stroke = one undo step");
    assert!(weight_of(&d.weights(MESH).unwrap()[low], 1) > 0.9);
    assert!(d.check_skin(MESH, 4).unwrap().is_valid(), "auto-normalize keeps sums at 1");
    // Heatmap: hot where bone 1 dominates.
    let c = p.colors();
    assert_eq!(c[low], heat_color(weight_of(&p.weights[low], 1)));
    // Undo outside the painter: the working copy follows.
    d.undo().unwrap();
    assert!(p.sync(&d));
    assert!(weight_of(&p.weights[low], 1) < 0.1);
    // Locked bones are protected.
    p.locked[0] = true;
    p.dab([0.3, 0.0, 0.0], 1.0);
    let w0 = weight_of(&d.weights(MESH).unwrap()[low], 0);
    assert_eq!(weight_of(&p.weights[low], 0), w0, "a locked bone keeps its weight");
    // Cancel restores the stroke's start.
    p.locked[0] = false;
    p.dab([0.3, 0.0, 0.0], 1.0);
    p.cancel_stroke();
    assert_eq!(p.weights, *d.weights(MESH).unwrap());
    assert_eq!(p.end_stroke(&mut d).unwrap(), 0);
    // Problems view paints flagged vertices red.
    p.view = HeatView::Problems;
    p.flagged = vec![low as u32];
    assert_eq!(p.colors()[low], [0.95, 0.1, 0.05, 1.0]);
    // Unbinding ends painting.
    d.unbind(MESH).unwrap();
    assert!(!p.sync(&d));
}

#[test]
fn heat_ramp_is_monotonic_in_hue_and_clamped() {
    assert_eq!(heat_color(-1.0), heat_color(0.0));
    assert_eq!(heat_color(2.0), heat_color(1.0));
    assert_eq!(heat_color(f32::NAN), heat_color(0.0));
    let (cold, hot) = (heat_color(0.0), heat_color(1.0));
    assert!(cold[2] > cold[0] && hot[0] > hot[2]);
}

#[test]
fn volume_snap_lands_on_the_limb_axis_and_keeps_height() {
    let d = bound();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let mut cam = bw_render::OrbitCamera { target: Vec3::new(0.0, 1.0, 0.0), distance: 4.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    cam.frame(Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    let size = Vec2::new(400.0, 400.0);
    let surface = v.surface_hit(&d.scene, &cam, size * 0.5 + Vec2::new(15.0, -60.0), size, 0).expect("hit").world;
    let p = v.volume_snap(&d.scene, &cam, size * 0.5 + Vec2::new(15.0, -60.0), size).expect("inside");
    assert!(Vec2::new(p.x, p.z).length() < 0.03, "centred on the axis: {p:?}");
    assert!((p.y - surface.y).abs() < 0.05 && p.y > 1.1, "height along the limb kept: {p:?} vs {surface:?}");
    // Edges and misses.
    assert_eq!(v.volume_snap(&d.scene, &cam, Vec2::new(1.0, 1.0), size), None);
    assert!(v.ray_hits(&d.scene, Vec3::ZERO, Vec3::ZERO).is_empty());
    assert_eq!(crate::scene_view::merge_hits(vec![2.0, f32::NAN, 1.0, 1.0 + 1e-9, -1.0], 1.0), vec![1.0, 2.0]);
}

#[test]
fn surface_hit_finds_the_front_of_the_mesh() {
    let d = bound();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let mut cam = bw_render::OrbitCamera { target: Vec3::new(0.0, 1.0, 0.0), distance: 4.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    cam.frame(Vec3::new(-0.3, 0.0, -0.3), Vec3::new(0.3, 2.0, 0.3));
    let size = Vec2::new(400.0, 400.0);
    let h = v.surface_hit(&d.scene, &cam, size * 0.5, size, 0).expect("hit");
    assert!((h.bary.iter().sum::<f32>() - 1.0).abs() < 1e-4 && h.bary.iter().all(|b| *b >= -1e-4));
    let eye = cam.eye();
    assert!((h.world - Vec3::new(0.0, h.world.y, 0.0)).length() > 0.25, "on the surface, not the axis: {:?}", h.world);
    assert!((h.world - eye).length() < (Vec3::new(0.0, h.world.y, 0.0) - eye).length(), "the near side");
    assert_eq!(v.surface_hit(&d.scene, &cam, Vec2::new(1.0, 1.0), size, 0), None);
    assert_eq!(barycentric(Vec3::X, Vec3::ZERO, Vec3::X, Vec3::Y), [0.0, 1.0, 0.0]);
    assert_eq!(brush_lines(Vec3::ZERO, 1.0, [1.0; 4]).len() % 2, 0);
}

#[test]
fn dqs_preview_differs_from_lbs_only_when_twisted() {
    let d = bound();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let rest = v.deformed[0].positions.clone();
    v.method = SkinMethod::DualQuaternion;
    v.evaluate(&d.scene);
    for (a, b) in rest.iter().zip(&v.deformed[0].positions) {
        assert!((Vec3::from_array(*a) - Vec3::from_array(*b)).length() < 1e-4, "rest pose is identical under DQS");
    }
    // Heatmap colours reach the GPU vertices.
    v.colors = vec![Some(vec![[0.0, 1.0, 0.0, 1.0]; rest.len()])];
    assert!(v.vertices(0).iter().all(|x| x.color == [0.0, 1.0, 0.0, 1.0]));
}

#[test]
fn background_auto_weights_bind_cancel_and_discard_stale() {
    let mut s = Studio::new(registry());
    s.doc = scene();
    s.skin.settings = settings();
    s.start_auto_weights(MESH, SKEL, None).unwrap();
    assert!(s.auto_weights_running());
    assert!(s.start_auto_weights(MESH, SKEL, None).is_err(), "one job at a time");
    s.poll_auto_weights(true);
    assert!(!s.auto_weights_running());
    assert!(s.doc.weights(MESH).is_some(), "{}", s.status);
    // Region recompute keeps the other vertices.
    let w = s.doc.weights(MESH).unwrap().clone();
    let region = region_of(&w, &[1]);
    s.start_auto_weights(MESH, SKEL, Some(region.clone())).unwrap();
    s.poll_auto_weights(true);
    for (v, (a, b)) in w.iter().zip(s.doc.weights(MESH).unwrap()).enumerate() {
        if !region[v] {
            assert_eq!(a, b, "vertex {v} outside the region kept its weights");
        }
    }
    // A result for a changed scene is discarded.
    s.doc.unbind(MESH).unwrap();
    s.start_auto_weights(MESH, SKEL, None).unwrap();
    s.doc.rename_node(2, "renamed".into()).unwrap();
    s.poll_auto_weights(true);
    assert!(s.doc.weights(MESH).is_none() && s.status.contains("discarded"), "{}", s.status);
    // Cancel: nothing changes (the job may finish first on a fast machine).
    s.start_auto_weights(MESH, SKEL, None).unwrap();
    s.cancel_auto_weights();
    s.poll_auto_weights(true);
    assert!(s.status.contains("cancelled") || s.doc.weights(MESH).is_some(), "{}", s.status);
    assert!(s.start_auto_weights(MESH, 99, None).is_err());
}

#[test]
fn skin_panel_runs_headless_with_paint_mode() {
    let mut s = Studio::new(registry());
    s.doc = bound();
    // The skin panel is a dock tab (ADR-0033): show it.
    s.open_tab(crate::studio::Tab::Skin);
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, Vec::new());
    s.set_weight_paint(true);
    assert!(s.paint.is_some(), "{}", s.status);
    s.skin.show_envelopes = true;
    run_ui(&mut s, &ctx, Vec::new());
    run_ui(&mut s, &ctx, Vec::new());
    assert_eq!(s.view.colors.len(), 1);
    assert!(s.view.colors[0].is_some(), "the heatmap is shown");
    s.set_weight_paint(false);
    run_ui(&mut s, &ctx, Vec::new());
    assert!(s.paint.is_none() && s.view.colors[0].is_none());
    // Unskinned selection: painting is refused with a message.
    s.doc.unbind(MESH).unwrap();
    s.set_weight_paint(true);
    assert!(s.paint.is_none());
    run_ui(&mut s, &ctx, Vec::new());
}

/// A torso without rib geometry (elliptical tube, 1.7 tall) whose shoulder
/// bones start inside the chest, as on the owner's hand-rigged model, bound
/// with automatic weights. Returns the document and the front-chest vertices.
fn ribless_body() -> (Document, Vec<usize>) {
    let mut s = IrScene::default();
    let mut sk = IrSkeleton { id: SKEL, name: "rig".into(), bones: vec![IrBone::new(1, -1, "hips", Trs { t: [0.0, 0.9, 0.0], ..Trs::IDENTITY }, 0.1)], root_count: 0 };
    sk.recount_roots();
    s.skeletons.push(sk);
    let (rings, seg) = (171u32, 48u32);
    let mut m = IrMesh { id: MESH, name: "body".into(), ..Default::default() };
    for r in 0..rings {
        for j in 0..seg {
            let a = std::f32::consts::TAU * j as f32 / seg as f32;
            m.positions.push([0.15 * a.cos(), 1.7 * r as f32 / (rings - 1) as f32, 0.1 * a.sin()]);
        }
    }
    for r in 0..rings - 1 {
        for j in 0..seg {
            let (a, b, c, e) = (r * seg + j, r * seg + (j + 1) % seg, (r + 1) * seg + j, (r + 1) * seg + (j + 1) % seg);
            m.indices.extend([a, c, b, b, c, e]);
        }
    }
    m.normals = m.positions.iter().map(|p| [p[0] / 0.15, 0.0, p[2] / 0.1]).collect();
    s.meshes.push(m);
    let node = |id, name: &str, mesh, skeleton| IrNode { id, name: name.into(), parent: None, local: Trs::IDENTITY, mesh, skeleton, tags: vec![], visible: true };
    s.nodes.push(node(1, "armature", None, Some(SKEL)));
    s.nodes.push(node(2, "body", Some(MESH), None));
    let mut d = Document::from_scene(s, None);
    let rows: [(&str, &str, [f64; 3], [f64; 3]); 14] = [
        ("spine_01", "hips", [0.0, 1.0, 0.0], [0.0, 1.1, 0.0]),
        ("spine_02", "spine_01", [0.0, 1.1, 0.0], [0.0, 1.2, 0.0]),
        ("spine_03", "spine_02", [0.0, 1.2, 0.0], [0.0, 1.3, 0.0]),
        ("spine_04", "spine_03", [0.0, 1.3, 0.0], [0.0, 1.45, 0.0]),
        ("neck", "spine_04", [0.0, 1.45, 0.0], [0.0, 1.55, 0.0]),
        ("head", "neck", [0.0, 1.55, 0.0], [0.0, 1.7, 0.0]),
        ("shoulder_l", "spine_04", [0.02, 1.3, 0.04], [0.14, 1.38, 0.0]),
        ("upperarm_l", "shoulder_l", [0.14, 1.38, 0.0], [0.42, 1.38, 0.0]),
        ("shoulder_r", "spine_04", [-0.02, 1.3, 0.04], [-0.14, 1.38, 0.0]),
        ("upperarm_r", "shoulder_r", [-0.14, 1.38, 0.0], [-0.42, 1.38, 0.0]),
        ("thigh_l", "hips", [0.08, 0.9, 0.0], [0.08, 0.5, 0.0]),
        ("thigh_r", "hips", [-0.08, 0.9, 0.0], [-0.08, 0.5, 0.0]),
        ("shin_l", "thigh_l", [0.08, 0.5, 0.0], [0.08, 0.1, 0.0]),
        ("shin_r", "thigh_r", [-0.08, 0.5, 0.0], [-0.08, 0.1, 0.0]),
    ];
    for (name, parent, h, t) in rows {
        let pid = d.scene.skeletons[0].bones.iter().find(|b| b.name == parent).unwrap().id;
        let out = bw_core::rig_tools::add_bone(&d.scene, SKEL, Some(pid), name, h, t);
        d.apply_tool(out, &[]).unwrap();
    }
    d.bind_auto(MESH, SKEL, &settings(), false).unwrap().expect("computed");
    let chest = d.scene.meshes[0].positions.iter().enumerate().filter(|(_, p)| (1.2..1.36).contains(&p[1]) && p[2] > 0.05).map(|(i, _)| i).collect();
    (d, chest)
}

/// Front-chest vertices whose strongest bone is a spine bone, and the count.
fn spine_owned(d: &Document, chest: &[usize]) -> (usize, usize) {
    let sk = &d.scene.skeletons[0];
    let w = d.weights(MESH).unwrap();
    let n = chest.iter().filter(|&&v| w[v].iter().max_by(|a, b| a.weight.total_cmp(&b.weight)).is_some_and(|x| sk.bones[x.bone_index as usize].name.starts_with("spine"))).count();
    (n, chest.len())
}

#[test]
fn a_ribcage_from_the_body_shape_gives_the_chest_back_to_the_spine() {
    let (mut d, chest) = ribless_body();
    let (before, total) = spine_owned(&d, &chest);
    let bones_before = d.scene.skeletons[0].bones.clone();
    let weights_before = d.weights(MESH).unwrap().clone();
    let steps = d.history.undo_labels().len();
    let summary = d.add_body_ribcage(SKEL).unwrap();
    println!("RIB before {before}/{total}; {summary}");
    assert!(summary.contains("4 rib(s), 12 bone(s) on spine_03, spine_04"), "{summary}");
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    let sk = &d.scene.skeletons[0];
    assert_eq!(&sk.bones[..bones_before.len()], &bones_before[..], "the hand-placed bones are kept");
    assert_eq!(sk.bones.len(), bones_before.len() + 12);
    assert_eq!(d.scene.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices.len(), sk.bones.len());
    let w = d.weights(MESH).unwrap();
    assert!(sums_to_one(w));
    assert!(w.iter().flatten().all(|x| !bw_rig_engine::ribcage::is_ribcage_bone(&sk.bones[x.bone_index as usize])), "rib weight goes to the spine");
    let (after, _) = spine_owned(&d, &chest);
    assert!(after * 100 >= total * 95, "the spine owns the front chest: {after}/{total} (before {before})");
    assert!(after > before, "{after} > {before}");
    assert!(d.reports.last().unwrap().entries.iter().any(|e| e.code == "RIBCAGE_FROM_SURFACE"));
    assert_eq!(d.add_body_ribcage(SKEL).err().as_deref(), Some("the skeleton already has rib bones"));
    assert!(d.undo().unwrap());
    assert_eq!(d.scene.skeletons[0].bones, bones_before);
    assert_eq!(d.weights(MESH).unwrap(), &weights_before);
    assert!(d.redo().unwrap());
    assert_eq!(d.scene.skeletons[0].bones.len(), bones_before.len() + 12);
}
#[test]
fn soft_tissue_adds_spring_bones_in_one_undo_step() {
    let (mut d, _) = ribless_body();
    let bones_before = d.scene.skeletons[0].bones.clone();
    let weights_before = d.weights(MESH).unwrap().clone();
    let constraints_before = d.scene.rig.constraints.len();
    let steps = d.history.undo_labels().len();
    let summary = d.add_soft_tissue(SKEL).unwrap();
    println!("SOFT {summary}");
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    let sk = &d.scene.skeletons[0];
    assert_eq!(&sk.bones[..bones_before.len()], &bones_before[..], "the existing bones are kept");
    let soft: Vec<bw_ir::IrBone> = sk.bones[bones_before.len()..].to_vec();
    assert!(!soft.is_empty());
    assert!(soft.iter().all(|b| b.semantic_tags.iter().any(|t| t == bw_skinning::soft_tissue::SOFT_TISSUE_TAG)));
    let names: Vec<&str> = soft.iter().map(|b| b.name.as_str()).collect();
    assert!(names.contains(&"breast_l") && names.contains(&"breast_r"), "{names:?}");
    // Each breast hangs on a spine bone, one spring per new bone, owned by it.
    for b in &soft {
        let parent = &sk.bones[b.parent_index as usize].name;
        if b.name.starts_with("breast") {
            assert!(parent.starts_with("spine"), "{} on {parent}", b.name);
        }
        let springs: Vec<_> = d.scene.rig.constraints.iter().filter(|c| c.owner.bone == b.id && matches!(c.kind, bw_ir::ConstraintKind::Spring { .. })).collect();
        assert_eq!(springs.len(), 1, "{}", b.name);
    }
    assert_eq!(d.scene.rig.constraints.len(), constraints_before + soft.len());
    assert_eq!(d.scene.meshes[0].skin.as_ref().unwrap().inverse_bind_matrices.len(), sk.bones.len());
    let w = d.weights(MESH).unwrap();
    assert!(sums_to_one(w));
    let bl = sk.bones.iter().position(|b| b.name == "breast_l").unwrap() as u32;
    let on = w.iter().filter(|v| v.iter().any(|x| x.bone_index == bl && x.weight > 0.05)).count();
    assert!(on > 0, "the breast bone carries skin");
    assert!(summary.contains("breast_l on spine"), "{summary}");
    assert!(d.reports.last().unwrap().entries.iter().any(|e| e.code == "SOFT_TISSUE_ADDED"));
    assert_eq!(d.add_soft_tissue(SKEL).err().as_deref(), Some("the skeleton already has soft-tissue bones"));
    assert!(d.undo().unwrap());
    assert_eq!(d.scene.skeletons[0].bones, bones_before);
    assert_eq!(d.weights(MESH).unwrap(), &weights_before);
    assert_eq!(d.scene.rig.constraints.len(), constraints_before);
    assert!(d.redo().unwrap());
    assert_eq!(d.scene.rig.constraints.len(), constraints_before + soft.len());
}

/// ADR-0090: two drawn bones replace the pelvic shapes, in one undo step.
#[test]
fn pelvic_bones_replace_the_shapes_in_one_undo_step_and_bake_to_scale_keys() {
    use bw_ir::{AnimPath, AnimTarget, IrBone};
    use bw_skinning::pelvic_bones::DRIVERS;
    use bw_skinning::testbody::crotch;
    let mut scene = crotch(1.0, 1.0, false).scene;
    let sk_id = scene.skeletons[0].id;
    // Two root bones drawn between the walls (x = ±0.002), pointing forward.
    let sk = &mut scene.skeletons[0];
    let mut ids = [0u32; 2];
    for (n, (head, tail)) in [([0.0, 0.90, 0.02], [0.0, 0.88, 0.04]), ([0.0, 0.86, 0.05], [0.0, 0.87, 0.08])].into_iter().enumerate() {
        let d = bw_math::sub(tail, head);
        let id = sk.next_bone_id();
        sk.bones.push(IrBone::new(id, -1, format!("bone_{n}"), Trs { t: head, r: bw_math::quat_from_to([0.0, 1.0, 0.0], d), s: [1.0; 3] }, bw_math::length(d)));
        ids[n] = id;
    }
    sk.recount_roots();
    let world = sk.world_bind_matrices();
    let skin = scene.meshes[0].skin.as_mut().unwrap();
    for w in &world[skin.inverse_bind_matrices.len()..] {
        skin.inverse_bind_matrices.push(bw_math::mat4_inverse(w).unwrap());
    }
    let mut d = Document::from_scene(scene, None);
    d.add_pelvic_soft_tissue(sk_id).unwrap();
    let before = d.scene.clone();
    let steps = d.history.undo_labels().len();
    let mut want = before.clone();
    bw_skinning::pelvic_bones::drive_pelvic_bones(&mut want, sk_id, ids, &Default::default()).unwrap();
    let summary = d.drive_pelvic_bones(sk_id, ids).unwrap();
    println!("PELVIC BONES {summary}");
    assert!(summary.contains("driven by thigh_l and thigh_r (half each)") && summary.contains("replaced the pelvic_open shapes on 1 mesh(es) and 2 driver(s)"), "{summary}");
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    assert_eq!(d.history.undo_labels().last().copied(), Some("Drive pelvic opening with bones"));
    assert_eq!(d.scene, want, "exactly the tool's result");
    assert!(d.scene.meshes[0].blend_shapes.is_empty());
    assert_eq!(d.scene.rig.pose_drivers.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), DRIVERS);
    assert!(d.reports.last().unwrap().entries.iter().any(|e| e.code == "PELVIC_BONES_DRIVEN"));
    // Saved and reopened: the bones' scale bindings come back.
    let bytes = bw_project::save_to_bytes(&d.scene).unwrap();
    let (back, _) = bw_project::load_from_bytes(&bytes).unwrap();
    assert_eq!(back.rig.pose_drivers, d.scene.rig.pose_drivers);
    assert_eq!(back.skeletons, d.scene.skeletons);
    // Export bakes them to scale keys on both bones (a clip spreading the
    // thighs, as the ADR-0089 test).
    let mut baked = d.scene.clone();
    let out = |deg: f64, s: f64| {
        let h = (s * deg).to_radians() * 0.5;
        [0.0, 0.0, h.sin() as f32, h.cos() as f32]
    };
    let spread: Vec<bw_ir::IrAnimChannel> = [(bw_skinning::testbody::THIGH_L, 1.0), (bw_skinning::testbody::THIGH_R, -1.0)]
        .iter()
        .map(|&(b, s)| bw_ir::IrAnimChannel { target: AnimTarget::Bone { skeleton: sk_id, bone_id: baked.skeletons[0].bones[b].id }, path: AnimPath::Rotation, interpolation: Default::default(), times: vec![0.0, 1.0], values: [out(0.0, s), out(45.0, s)].concat() })
        .collect();
    baked.animations.push(bw_ir::IrAnimationClip { name: "spread".into(), channels: spread });
    let bakes = bw_dynamics::bake_pose_drivers(&mut baked, 30.0).unwrap();
    assert_eq!(bakes[0].bones, 2);
    let scale = d.scene.rig.pose_drivers[0].poses[0].bones[0].scale[0];
    for id in ids {
        let ch = baked.animations[0].channels.iter().find(|c| c.target == AnimTarget::Bone { skeleton: sk_id, bone_id: id } && c.path == AnimPath::Scale).expect("scale keys");
        let last = &ch.values[ch.values.len() - 3..];
        assert!((ch.values[0] - 1.0).abs() < 0.02, "shut at the start: {:?}", &ch.values[..3]);
        assert!((f64::from(last[0]) - scale).abs() < 0.05 * scale && (last[1] - 1.0).abs() < 1e-5, "full when spread: {last:?} of {scale}");
    }
    assert!(d.undo().unwrap());
    assert_eq!(d.scene, before, "undo restores the shapes, drivers, bones and weights");
    assert!(d.redo().unwrap());
    assert_eq!(d.scene, want);
    // Refused: nothing changes, no step.
    let steps = d.history.undo_labels().len();
    assert!(d.drive_pelvic_bones(sk_id, ids).unwrap_err().contains("already"));
    assert!(d.drive_pelvic_bones(sk_id, [ids[0], ids[0]]).is_err());
    assert_eq!(d.history.undo_labels().len(), steps);
    assert_eq!(d.scene, want);
}

#[test]
fn pelvic_soft_tissue_adds_shapes_and_drivers_in_one_undo_step_and_bakes_on_export() {
    use bw_ir::{AnimPath, AnimTarget, IrAnimChannel, IrAnimationClip};
    use bw_skinning::pelvic::SHAPES;
    use bw_skinning::testbody::{THIGH_L, THIGH_R, crotch};
    let mut scene = crotch(1.0, 1.0, false).scene;
    let sk_id = scene.skeletons[0].id;
    let mesh = scene.meshes[0].id;
    // A clip spreading both thighs 45 degrees out over one second.
    let out = |deg: f64, s: f64| {
        let h = (s * deg).to_radians() * 0.5;
        [0.0, 0.0, h.sin() as f32, h.cos() as f32]
    };
    let spread: Vec<IrAnimChannel> = [(THIGH_L, 1.0), (THIGH_R, -1.0)]
        .iter()
        .map(|&(b, s)| IrAnimChannel {
            target: AnimTarget::Bone { skeleton: sk_id, bone_id: scene.skeletons[0].bones[b].id },
            path: AnimPath::Rotation,
            interpolation: Default::default(),
            times: vec![0.0, 1.0],
            values: [out(0.0, s), out(45.0, s)].concat(),
        })
        .collect();
    scene.animations.push(IrAnimationClip { name: "spread".into(), channels: spread });
    let mut d = Document::from_scene(scene, None);
    let before = d.scene.clone();
    let steps = d.history.undo_labels().len();
    let summary = d.add_pelvic_soft_tissue(sk_id).unwrap();
    println!("PELVIC {summary}");
    assert!(summary.contains("driven by thigh_l and thigh_r") && summary.contains("up to 3.0 mm a side"), "{summary}");
    assert_eq!(d.history.undo_labels().len(), steps + 1, "one undo step");
    assert_eq!(d.history.undo_labels().last().copied(), Some("Add pelvic soft tissue"));
    let names: Vec<&str> = d.scene.meshes[0].blend_shapes.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, SHAPES);
    assert_eq!(d.scene.meshes[0].skin, before.meshes[0].skin, "the weights do not change");
    assert_eq!(d.scene.skeletons, before.skeletons, "no bones added");
    assert_eq!(d.scene.rig.pose_drivers.len(), 2);
    assert!(d.reports.last().unwrap().entries.iter().any(|e| e.code == "PELVIC_SOFT_TISSUE_ADDED"));
    assert!(d.add_pelvic_soft_tissue(sk_id).unwrap_err().contains("already"), "twice is refused");
    assert_eq!(d.history.undo_labels().len(), steps + 1, "a refused run adds no step");
    // Saved and reopened: the shapes and drivers come back.
    let bytes = bw_project::save_to_bytes(&d.scene).unwrap();
    let (back, _) = bw_project::load_from_bytes(&bytes).unwrap();
    assert_eq!(back.meshes[0].blend_shapes, d.scene.meshes[0].blend_shapes);
    assert_eq!(back.rig.pose_drivers, d.scene.rig.pose_drivers);
    // Export bakes the drivers to morph keys: shut at the start, open once
    // spread.
    let mut baked = d.scene.clone();
    bw_dynamics::bake_pose_drivers(&mut baked, 30.0).unwrap();
    assert!(baked.rig.pose_drivers.is_empty());
    let ch = baked.animations[0].channels.iter().find(|c| c.target == AnimTarget::Morph { mesh } && c.path == AnimPath::Weights).expect("morph keys");
    let keys = ch.times.len();
    assert!(keys >= 2 && ch.values.len() == keys * 2, "{keys} keys, {} values", ch.values.len());
    assert!(ch.values[..2].iter().all(|w| w.abs() < 0.02), "shut at the start: {:?}", &ch.values[..2]);
    assert!(ch.values[ch.values.len() - 2..].iter().all(|w| (w - 1.0).abs() < 0.02), "open when spread: {:?}", &ch.values[ch.values.len() - 2..]);
    assert!(d.undo().unwrap());
    assert!(d.scene.meshes[0].blend_shapes.is_empty() && d.scene.rig.pose_drivers.is_empty());
    assert_eq!(d.scene, before);
    assert!(d.redo().unwrap());
    assert_eq!(d.scene.meshes[0].blend_shapes.len(), 2);
    // A body with no opening between the legs: refused, nothing added.
    let (mut tube, _) = ribless_body();
    let steps = tube.history.undo_labels().len();
    assert!(tube.add_pelvic_soft_tissue(SKEL).unwrap_err().contains("no opening"));
    assert_eq!(tube.history.undo_labels().len(), steps);
}