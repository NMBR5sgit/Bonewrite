//! M1 tests: node hierarchy editing, outliner rows, visibility, mesh
//! picking, autosave and crash recovery, and large scenes.

use crate::document::{Document, Selection};
use crate::recovery::{self, Session, SessionMeta};
use crate::scene_view::{SceneView, hidden_nodes, ray_aabb, ray_triangle};
use crate::studio::{Confirm, Row, Studio, outliner_rows};
use crate::tests::{registry, run_ui};
use bw_ir::{IrMesh, IrNode, IrScene, MeshId, NodeId};
use bw_math::Trs;
use bw_render::OrbitCamera;
use eframe::egui;
use glam::{Vec2, Vec3};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("bw_m1_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quad(id: MeshId, z: f32) -> IrMesh {
    IrMesh {
        id,
        name: format!("quad{id}"),
        positions: vec![[-1.0, -1.0, z], [1.0, -1.0, z], [1.0, 1.0, z], [-1.0, 1.0, z]],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..Default::default()
    }
}

fn node(id: NodeId, parent: Option<NodeId>, mesh: Option<MeshId>, t: [f64; 3]) -> IrNode {
    IrNode { id, name: format!("n{id}"), parent, local: Trs { t, ..Trs::IDENTITY }, mesh, skeleton: None, tags: vec![], visible: true }
}

/// group(1) ┬ a(2, quad 10) ─ b(3, quad 11)
///          └ c(4)
/// lone(5, quad 12)
fn hierarchy() -> IrScene {
    IrScene {
        meshes: vec![quad(10, 0.0), quad(11, 0.0), quad(12, 0.0)],
        nodes: vec![
            node(1, None, None, [0.0, 0.0, 0.0]),
            node(2, Some(1), Some(10), [5.0, 0.0, 0.0]),
            node(3, Some(2), Some(11), [0.0, 5.0, 0.0]),
            node(4, Some(1), None, [0.0, 0.0, 5.0]),
            node(5, None, Some(12), [-5.0, 0.0, 0.0]),
        ],
        ..Default::default()
    }
}

fn world_t(s: &IrScene, id: NodeId) -> [f64; 3] {
    let w = bw_core::ops::node_world(s, id);
    [w[12], w[13], w[14]]
}

// ------------------------------------------------------------------ document

#[test]
fn node_edits_are_undoable_and_keep_world() {
    let mut d = Document::from_scene(hierarchy(), None);
    let s0 = d.scene.clone();
    d.rename_node(3, "tip".into()).unwrap();
    d.set_node_visible(4, false).unwrap();
    d.set_node_transform(5, Trs { t: [1.0, 2.0, 3.0], ..Trs::IDENTITY }).unwrap();
    let w3 = world_t(&d.scene, 3);
    d.reparent_node(3, None).unwrap();
    assert_eq!(d.node(3).unwrap().parent, None);
    let after = world_t(&d.scene, 3);
    assert!(w3.iter().zip(after).all(|(a, b)| (a - b).abs() < 1e-9), "{w3:?} vs {after:?}");
    assert!(d.reparent_node(1, Some(2)).is_err(), "cycle rejected");
    assert_eq!(d.history.undo_labels().len(), 4, "rejected edit records nothing");
    while d.undo().unwrap() {}
    assert_eq!(d.scene, s0);
    assert!(!d.is_dirty());
}

#[test]
fn delete_removes_the_subtree_and_its_meshes_in_one_step() {
    let mut d = Document::from_scene(hierarchy(), None);
    let s0 = d.scene.clone();
    assert_eq!(d.subtree(1), vec![3, 2, 4, 1], "children before parents");
    d.selection = Some(Selection::Node(2));
    d.delete_node(1).unwrap();
    let ids: Vec<NodeId> = d.scene.nodes.iter().map(|n| n.id).collect();
    assert_eq!(ids, [5]);
    let meshes: Vec<MeshId> = d.scene.meshes.iter().map(|m| m.id).collect();
    assert_eq!(meshes, [12], "meshes used only by deleted nodes go too");
    assert_eq!(d.selection, None, "selection of a deleted node is cleared");
    assert_eq!(d.history.undo_labels(), ["delete n1"]);
    assert!(d.undo().unwrap());
    assert_eq!(d.scene, s0);
    assert!(d.delete_node(99).is_err());

    // A mesh shared with a surviving node stays.
    let mut s = hierarchy();
    s.nodes[4].mesh = Some(10);
    let mut d = Document::from_scene(s, None);
    d.delete_node(2).unwrap();
    assert!(d.scene.mesh(10).is_some() && d.scene.mesh(11).is_none());
}

#[test]
fn drag_edits_coalesce_into_one_undo_step() {
    let mut d = Document::from_scene(hierarchy(), None);
    let s0 = d.scene.clone();
    d.begin_edit("transform");
    for i in 1..=30 {
        d.set_node_transform(2, Trs { t: [f64::from(i) * 0.1, 0.0, 0.0], ..Trs::IDENTITY }).unwrap();
    }
    d.begin_edit("ignored while open");
    d.end_edit();
    d.end_edit(); // harmless when nothing is open
    assert_eq!(d.history.undo_labels(), ["transform"]);
    assert!((d.node(2).unwrap().local.t[0] - 3.0).abs() < 1e-12);
    d.undo().unwrap();
    assert_eq!(d.scene, s0);
}

#[test]
fn journal_backed_document_history() {
    let t = Tmp::new("journal");
    let mut d = Document::from_scene(hierarchy(), None);
    d.attach_journal(&t.0.join("u.journal"), 1).unwrap();
    for i in 0..10 {
        d.set_node_transform(5, Trs { t: [f64::from(i), 0.0, 0.0], ..Trs::IDENTITY }).unwrap();
    }
    assert_eq!(d.history.journal_status().unwrap().0, 9);
    while d.undo().unwrap() {}
    assert_eq!(d.scene, hierarchy());
    // Not replaced once there is history.
    d.redo().unwrap();
    d.attach_journal(&t.0.join("other.journal"), 1).unwrap();
    assert!(!t.0.join("other.journal").exists());
}

// ------------------------------------------------------------------ outliner

#[test]
fn outliner_rows_follow_expansion() {
    let s = hierarchy();
    let none: HashSet<usize> = HashSet::new();
    let rows = outliner_rows(&s, &HashSet::new(), &none);
    let idx: Vec<usize> = rows.iter().filter_map(|r| if let Row::Node { index, .. } = r { Some(*index) } else { None }).collect();
    assert_eq!(idx, [0, 4], "collapsed: roots only");
    assert!(matches!(rows[0], Row::Node { has_children: true, expanded: false, depth: 0, .. }));

    let all: HashSet<NodeId> = [1, 2].into();
    let rows = outliner_rows(&s, &all, &none);
    let got: Vec<(usize, usize)> = rows.iter().filter_map(|r| if let Row::Node { index, depth, .. } = r { Some((*index, *depth)) } else { None }).collect();
    assert_eq!(got, [(0, 0), (1, 1), (2, 2), (3, 1), (4, 0)]);

    // Invalid cycles and missing parents never hang or drop nodes.
    let mut bad = hierarchy();
    bad.nodes[0].parent = Some(3);
    bad.nodes[4].parent = Some(999);
    let every: HashSet<NodeId> = (1..=5).collect();
    let rows = outliner_rows(&bad, &every, &none);
    let n = rows.iter().filter(|r| matches!(r, Row::Node { .. })).count();
    assert!(n <= 5, "each node at most once: {rows:?}");
    assert!(rows.iter().any(|r| matches!(r, Row::Node { index: 4, depth: 0, .. })), "missing parent → root");
}

#[test]
fn hidden_parent_hides_the_subtree() {
    let mut s = hierarchy();
    s.nodes[1].visible = false; // a(2) hides b(3)
    assert_eq!(hidden_nodes(&s), [false, true, true, false, false]);
    let mut v = SceneView::default();
    v.evaluate(&s);
    let drawn: Vec<NodeId> = v.items.iter().map(|i| i.node).collect();
    assert_eq!(drawn, [5]);
    let mut cyc = hierarchy();
    cyc.nodes[0].parent = Some(2);
    cyc.nodes[1].visible = false;
    let h = hidden_nodes(&cyc);
    assert!(h[1] && h[2], "cycle-safe: {h:?}");
}

// ------------------------------------------------------------------ picking

#[test]
fn ray_primitives() {
    let (a, b, c) = (Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
    let t = ray_triangle(Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z, a, b, c).unwrap();
    assert!((t - 5.0).abs() < 1e-6);
    assert!(ray_triangle(Vec3::new(0.0, 0.0, -5.0), Vec3::NEG_Z, a, b, c).is_none(), "behind");
    assert!(ray_triangle(Vec3::new(5.0, 0.0, 5.0), Vec3::NEG_Z, a, b, c).is_none(), "outside");
    assert!(ray_triangle(Vec3::new(0.0, 0.0, 5.0), Vec3::X, a, b, c).is_none(), "parallel");
    assert!(ray_triangle(Vec3::ZERO, Vec3::Z, a, a, a).is_none(), "degenerate");
    let (lo, hi) = (Vec3::splat(-1.0), Vec3::splat(1.0));
    assert_eq!(ray_aabb(Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z, lo, hi), Some((4.0, 6.0)));
    assert_eq!(ray_aabb(Vec3::ZERO, Vec3::X, lo, hi), Some((0.0, 1.0)), "inside");
    assert_eq!(ray_aabb(Vec3::new(5.0, 5.0, 5.0), Vec3::NEG_Z, lo, hi), None);
    // Flat box (a quad) along an axis-aligned ray still hits.
    assert!(ray_aabb(Vec3::new(0.0, 0.0, 5.0), Vec3::NEG_Z, Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, 1.0, 0.0)).is_some());
}

#[test]
fn mesh_picking_selects_the_nearest_visible_node() {
    // Two quads stacked along z; the camera looks from +z.
    let mut s = IrScene { meshes: vec![quad(1, 0.0), quad(2, 0.0)], nodes: vec![node(1, None, Some(1), [0.0, 0.0, 0.0]), node(2, None, Some(2), [0.0, 0.0, 1.0])], ..Default::default() };
    let mut v = SceneView::default();
    v.evaluate(&s);
    let cam = OrbitCamera { target: Vec3::ZERO, distance: 10.0, yaw: 0.0, pitch: 0.0, ..Default::default() };
    let size = Vec2::new(800.0, 600.0);
    let center = cam.project(Vec3::ZERO, size).unwrap().0;
    let eye = cam.eye();
    let nearer = if (eye - Vec3::new(0.0, 0.0, 1.0)).length() < (eye - Vec3::ZERO).length() { 2 } else { 1 };
    assert_eq!(v.pick_mesh(&s, &cam, center, size), Some(nearer));
    s.nodes[(nearer - 1) as usize].visible = false;
    v.evaluate(&s);
    assert_eq!(v.pick_mesh(&s, &cam, center, size), Some(3 - nearer), "hidden nodes are not pickable");
    assert_eq!(v.pick_mesh(&s, &cam, Vec2::new(1.0, 1.0), size), None, "empty space");
    // Scaled and moved under a parent: picking follows the world transform.
    s.nodes[0].visible = true;
    s.nodes[1].visible = true;
    s.nodes[0].local = Trs { t: [3.0, 0.0, 0.0], s: [0.5; 3], ..Trs::IDENTITY };
    v.evaluate(&s);
    let p = cam.project(Vec3::new(3.0, 0.0, 0.0), size).unwrap().0;
    assert_eq!(v.pick_mesh(&s, &cam, p, size), Some(1));
}

// ------------------------------------------------------------------ recovery

#[test]
fn utc_formatting() {
    assert_eq!(recovery::format_utc(0), "1970-01-01 00:00 UTC");
    assert_eq!(recovery::format_utc(951_782_400), "2000-02-29 00:00 UTC");
    assert_eq!(recovery::format_utc(1_798_000_000), "2026-12-23 04:26 UTC");
}

#[test]
fn crashed_sessions_are_found_live_ones_are_not() {
    let t = Tmp::new("rec");
    let root = t.0.join("recovery");
    let meta = SessionMeta { title: "robot.glb *".into(), source: Some("robot.glb".into()), project_path: None, saved_at: 1_798_000_000 };

    // A crashed session: autosaved, then gone without cleaning up.
    let mut crashed = Session::start(&root).unwrap();
    assert!(crashed.due(1, true, Duration::ZERO));
    assert!(!crashed.due(1, false, Duration::ZERO), "clean documents are not autosaved");
    assert!(crashed.autosave(&hierarchy(), meta.clone(), 1));
    crashed.wait();
    assert_eq!(crashed.last_error, None);
    assert!(!crashed.due(1, true, Duration::ZERO), "same revision: nothing new");
    let crashed_dir = crashed.dir().to_path_buf();
    crashed.keep_on_drop();
    drop(crashed);

    // A dead session that never autosaved, and a live one.
    let mut empty = Session::start(&root).unwrap();
    let empty_dir = empty.dir().to_path_buf();
    empty.keep_on_drop();
    drop(empty);
    let mut live = Session::start(&root).unwrap();
    live.autosave(&hierarchy(), meta.clone(), 7);
    live.wait();

    let found = recovery::find_recoverable(&root);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].dir, crashed_dir);
    assert_eq!(found[0].meta, meta);
    assert!(!empty_dir.exists(), "dead sessions without an autosave are cleaned up");
    let (scene, _) = bw_project::load(&found[0].autosave).unwrap();
    assert_eq!(scene, hierarchy());

    found[0].discard().unwrap();
    assert!(recovery::find_recoverable(&root).is_empty());
    let live_dir = live.dir().to_path_buf();
    drop(live);
    assert!(!live_dir.exists(), "a clean exit removes the session");
    assert!(recovery::find_recoverable(&t.0.join("missing")).is_empty());
}

#[test]
fn studio_autosaves_and_recovers() {
    let t = Tmp::new("studio_rec");
    let root = t.0.join("recovery");
    let src = t.0.join("scene.bonewrite");
    bw_project::save(&hierarchy(), &src).unwrap();

    // Session 1: open, edit, autosave, crash.
    let mut s = Studio::new(registry());
    s.enable_recovery(&root);
    assert!(s.recoverable.is_empty());
    assert!(s.doc.history.journal_status().is_some(), "undo journal attached");
    s.autosave_interval = Duration::ZERO;
    assert!(s.open_path(&src));
    assert!(s.doc.history.journal_status().is_some(), "journal re-attached for the new document");
    s.doc.rename_node(5, "renamed".into()).unwrap();
    s.tick_autosave();
    let session = s.session.as_mut().unwrap();
    session.wait();
    assert_eq!(session.last_error, None);
    session.keep_on_drop();
    let edited = s.doc.scene.clone();
    drop(s);

    // Session 2: the autosave is offered and recovered as an unsaved document.
    let mut s = Studio::new(registry());
    s.enable_recovery(&root);
    assert_eq!(s.recoverable.len(), 1);
    let r = s.recoverable[0].clone();
    assert_eq!(r.meta.project_path.as_deref(), Some(src.as_path()));
    assert!(s.recover(&r), "{}", s.status);
    assert!(s.recoverable.is_empty() && !r.dir.exists());
    assert_eq!(s.doc.scene, edited);
    assert!(s.doc.is_dirty(), "recovered work is unsaved");
    assert_eq!(s.doc.project_path.as_deref(), Some(src.as_path()), "identity restored");

    // Saving clears the autosave; nothing is offered next time.
    let out = t.0.join("saved.bonewrite");
    assert!(s.export_path(&out));
    assert!(!s.doc.is_dirty());
    drop(s);
    assert!(recovery::find_recoverable(&root).is_empty());
}

#[test]
fn opening_over_unsaved_changes_asks_first() {
    let t = Tmp::new("confirm");
    let a = t.0.join("a.bonewrite");
    bw_project::save(&hierarchy(), &a).unwrap();
    let mut s = Studio::new(registry());
    assert!(s.open_path(&a));
    s.doc.rename_node(1, "changed".into()).unwrap();
    s.request_open(Some(a.clone()));
    assert_eq!(s.confirm, Some(Confirm::Open(Some(a.clone()))));
    assert_eq!(s.doc.node(1).unwrap().name, "changed", "nothing discarded yet");
    // The dialog renders headless without acting on its own.
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, Vec::new());
    assert!(s.confirm.is_some());
    // Clean documents open directly.
    s.doc.undo().unwrap();
    s.confirm = None;
    s.request_open(Some(a));
    assert_eq!(s.confirm, None);
}

// ------------------------------------------------------------------ UI

fn key(k: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers }
}

#[test]
fn ui_node_selection_delete_key_and_undo() {
    let t = Tmp::new("ui");
    let a = t.0.join("h.bonewrite");
    bw_project::save(&hierarchy(), &a).unwrap();
    let mut s = Studio::new(registry());
    assert!(s.open_path(&a));
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    s.doc.selection = Some(Selection::Node(2));
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().map(str::to_string)).collect();
    assert!(labels.iter().any(|l| l == "Name"), "rename field labelled: {labels:?}");
    assert!(labels.iter().any(|l| l == "Visible: n1"), "visibility toggles labelled: {labels:?}");
    assert!(labels.iter().any(|l| l.ends_with("Selected node: n2. Rendering unavailable")));

    run_ui(&mut s, &ctx, vec![key(egui::Key::Delete, egui::Modifiers::NONE)]);
    assert!(s.doc.node(2).is_none() && s.doc.node(3).is_none(), "{}", s.status);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Z, egui::Modifiers::COMMAND)]);
    assert_eq!(s.doc.scene, hierarchy());
}

#[test]
fn plugins_window_lists_builtins_and_failures() {
    let mut s = Studio::new(registry());
    s.show_plugins = true;
    s.plugin_dirs = vec![PathBuf::from("C:/data/plugins")];
    s.plugin_failures = vec![(PathBuf::from("C:/data/plugins/broken"), "missing manifest".into())];
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let update = out.platform_output.accesskit_update.expect("accesskit");
    let labels: Vec<String> = update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect();
    for p in s.registry.plugins() {
        assert!(labels.iter().any(|l| *l == p.adapter()), "{} listed: {labels:?}", p.adapter());
    }
    assert!(labels.iter().any(|l| l == "built-in"));
    assert!(labels.iter().any(|l| l.contains("missing manifest")), "{labels:?}");
    assert!(labels.iter().any(|l| l.starts_with("Plugin folder:")));
}

// ------------------------------------------------------------------ large scenes

/// A `n × n` vertex grid: 2·(n−1)² triangles.
fn grid(id: MeshId, n: u32) -> IrMesh {
    let mut positions = Vec::with_capacity((n * n) as usize);
    for y in 0..n {
        for x in 0..n {
            positions.push([x as f32 / (n - 1) as f32 * 2.0 - 1.0, y as f32 / (n - 1) as f32 * 2.0 - 1.0, 0.0]);
        }
    }
    let mut indices = Vec::with_capacity(((n - 1) * (n - 1) * 6) as usize);
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let i = y * n + x;
            indices.extend_from_slice(&[i, i + 1, i + n + 1, i, i + n + 1, i + n]);
        }
    }
    IrMesh { id, name: "grid".into(), positions, indices, ..Default::default() }
}

/// M1 exit: stable editing of large meshes and scene hierarchies. Times
/// are printed (debug builds are slow); correctness is asserted.
#[test]
fn large_mesh_and_hierarchy_stay_editable() {
    let mut s = IrScene::default();
    let g = grid(0, 709); // 1,002,528 triangles
    let tris = g.indices.len() / 3;
    assert!(tris >= 1_000_000, "{tris}");
    s.meshes.push(g);
    // 10,000 nodes: a 100-deep chain of 100-wide fans, mesh at the bottom.
    let mut id = 0;
    let mut parent = None;
    for _depth in 0..100 {
        let spine = id;
        for k in 0..100 {
            s.nodes.push(node(id, parent, None, [f64::from(k) * 0.001, 0.0, 0.0]));
            id += 1;
        }
        parent = Some(spine);
    }
    s.nodes.push(node(id, parent, Some(0), [0.0; 3]));
    let mesh_node = id;
    let mut d = Document::from_scene(s, None);

    let t = Instant::now();
    let mut v = SceneView::default();
    v.evaluate(&d.scene);
    let eval = t.elapsed();
    assert_eq!(v.items.len(), 1);

    let mut cam = OrbitCamera::default();
    let (lo, hi) = v.bounds().unwrap();
    cam.frame(lo, hi);
    let size = Vec2::new(1280.0, 800.0);
    let world_center = v.items[0].model.transform_point3(Vec3::ZERO);
    let center = cam.project(world_center, size).unwrap().0;
    let t = Instant::now();
    assert_eq!(v.pick_mesh(&d.scene, &cam, center, size), Some(mesh_node));
    let pick = t.elapsed();

    let every: HashSet<NodeId> = d.scene.nodes.iter().map(|n| n.id).collect();
    let t = Instant::now();
    let rows = outliner_rows(&d.scene, &every, &HashSet::new());
    let outline = t.elapsed();
    assert_eq!(rows.len(), d.scene.nodes.len());

    // Re-parent the mesh node to the root (keeping world) and undo, then
    // delete a whole branch and undo: exact restores.
    let s0 = d.scene.clone();
    let t = Instant::now();
    d.reparent_node(mesh_node, None).unwrap();
    d.delete_node(100).unwrap();
    // Node 100 heads levels 2..99 (9,801 nodes); its 99 siblings, the 100
    // roots and the re-rooted mesh node remain.
    assert_eq!(d.scene.nodes.len(), 200, "branch deleted");
    d.undo().unwrap();
    d.undo().unwrap();
    let edit = t.elapsed();
    assert_eq!(d.scene, s0);
    eprintln!("large scene: {tris} triangles, {} nodes; evaluate {eval:?}, pick {pick:?}, outliner rows {outline:?}, edits+undo {edit:?}", d.scene.nodes.len());
}
