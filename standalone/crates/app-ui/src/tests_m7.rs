//! M7: the dockable Studio layout (ADR-0033): default layout, closing and
//! reopening panels (API and View menu), reset, serialisation and the
//! persisted layout file, and that the viewport tab keeps its input.

use crate::document::Selection;
use crate::studio::dock::{self, TABS, Tab, default_layout, layout_from_json, layout_is_valid, layout_to_json};
use crate::studio::Studio;
use crate::tests::{registry, run_ui};
use eframe::egui;
use std::collections::HashSet;
use std::path::PathBuf;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_m7_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fixture_with_skeleton(s: &mut Studio) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fixtures");
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "glb")).collect();
    found.sort();
    let ok = found.iter().any(|p| {
        let mut probe = Studio::new(registry());
        probe.open_path(p) && probe.doc.scene.skeletons.iter().any(|k| k.bones.len() > 1)
    });
    assert!(ok, "a rigged fixture");
    for p in found {
        if s.open_path(&p) && s.doc.scene.skeletons.iter().any(|k| k.bones.len() > 1) {
            return;
        }
    }
    unreachable!();
}

fn labels_of(out: &egui::FullOutput) -> Vec<String> {
    let update = out.platform_output.accesskit_update.as_ref().expect("accesskit update");
    update.nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

/// Screen rect of the first accessibility node whose label matches.
fn node_rect(out: &egui::FullOutput, pred: impl Fn(&str) -> bool) -> Option<egui::Rect> {
    let update = out.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find(|(_, n)| n.label().is_some_and(&pred)).and_then(|(_, n)| n.bounds()).map(|b| egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
}

fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
}

/// Move, press, release over three frames; returns the last frame's output.
fn click_at(s: &mut Studio, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    run_ui(s, ctx, vec![egui::Event::PointerMoved(pos)]);
    run_ui(s, ctx, vec![press(pos, true)]);
    run_ui(s, ctx, vec![press(pos, false)])
}

fn accesskit_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

fn tab_set(s: &Studio) -> HashSet<Tab> {
    s.open_tabs().into_iter().collect()
}

// ------------------------------------------------------------------ layout

#[test]
fn default_layout_has_every_registered_tab_once() {
    let s = Studio::new(registry());
    let tabs = s.open_tabs();
    assert_eq!(tabs.len(), TABS.len(), "{tabs:?}");
    for spec in TABS {
        assert_eq!(tabs.iter().filter(|t| **t == spec.tab).count(), 1, "{:?} appears exactly once", spec.tab);
    }
    assert!(layout_is_valid(&s.dock));
    let vp = s.dock.find_tab(&Tab::Viewport).expect("viewport");
    assert!(vp.surface.is_main(), "the viewport is docked in the main window");
    // Side panels share one leaf; the outliner has its own.
    let leaf_of = |t: Tab| s.dock.find_tab(&t).unwrap().node;
    assert_eq!(leaf_of(Tab::Inspector), leaf_of(Tab::Rig));
    assert_eq!(leaf_of(Tab::Inspector), leaf_of(Tab::Workflows));
    assert_eq!(leaf_of(Tab::Inspector), leaf_of(Tab::Skin));
    assert_ne!(leaf_of(Tab::Outliner), leaf_of(Tab::Viewport));
    assert_ne!(leaf_of(Tab::Inspector), leaf_of(Tab::Viewport));
}

#[test]
fn tab_table_is_consistent() {
    let mut seen = HashSet::new();
    for spec in TABS {
        assert!(seen.insert(spec.tab), "{:?} registered twice", spec.tab);
        assert!(!spec.title.is_empty());
        assert_eq!(spec.tab.title(), spec.title);
        assert_eq!(spec.tab.closeable(), spec.closeable);
    }
    assert!(!Tab::Viewport.closeable(), "the viewport cannot be closed");
    assert!(Tab::Skin.closeable());
}

#[test]
fn default_layout_places_panels_like_the_old_fixed_layout() {
    let mut s = Studio::new(registry());
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, Vec::new());
    run_ui(&mut s, &ctx, Vec::new());
    let rect_of = |t: Tab| {
        let path = s.dock.find_tab(&t).unwrap();
        s.dock.leaf(path.node_path()).unwrap().rect()
    };
    let (outliner, viewport, inspector) = (rect_of(Tab::Outliner), rect_of(Tab::Viewport), rect_of(Tab::Inspector));
    assert!(outliner.max.x <= viewport.min.x + 1.0, "outliner left of the viewport: {outliner:?} {viewport:?}");
    assert!(viewport.max.x <= inspector.min.x + 1.0, "inspector right of the viewport: {viewport:?} {inspector:?}");
    assert!(viewport.width() > outliner.width() * 2.0 && viewport.width() > inspector.width() * 2.0, "the viewport is the main area");
    assert!(outliner.width() > 100.0 && inspector.width() > 100.0, "{outliner:?} {inspector:?}");
}

#[test]
fn close_and_reopen_panels() {
    let mut s = Studio::new(registry());
    assert!(s.tab_open(Tab::Skin));
    assert!(s.close_tab(Tab::Skin));
    assert!(!s.tab_open(Tab::Skin));
    assert!(!s.close_tab(Tab::Skin), "already closed");
    assert_eq!(s.open_tabs().len(), TABS.len() - 1);

    s.open_tab(Tab::Skin);
    assert!(s.tab_open(Tab::Skin));
    let (skin, inspector, viewport) = (s.dock.find_tab(&Tab::Skin).unwrap(), s.dock.find_tab(&Tab::Inspector).unwrap(), s.dock.find_tab(&Tab::Viewport).unwrap());
    assert_eq!(skin.node, inspector.node, "reopened next to the other side panels, not inside the viewport");
    assert_ne!(skin.node, viewport.node);
    let leaf = s.dock.leaf(skin.node_path()).unwrap();
    assert_eq!(leaf.tabs()[leaf.active.0], Tab::Skin, "reopened panel is the active tab");
    assert!(layout_is_valid(&s.dock));

    // Opening an open panel focuses it instead of duplicating it.
    s.open_tab(Tab::Rig);
    assert_eq!(s.open_tabs().iter().filter(|t| **t == Tab::Rig).count(), 1);
    let rig = s.dock.find_tab(&Tab::Rig).unwrap();
    let leaf = s.dock.leaf(rig.node_path()).unwrap();
    assert_eq!(leaf.tabs()[leaf.active.0], Tab::Rig);

    // The viewport can never be closed.
    assert!(!s.close_tab(Tab::Viewport));
    assert!(s.tab_open(Tab::Viewport));
}

#[test]
fn closing_every_side_panel_then_reopening_splits_the_viewport() {
    let mut s = Studio::new(registry());
    for t in TABS.iter().map(|spec| spec.tab).filter(|t| *t != Tab::Viewport) {
        assert!(s.close_tab(t), "{t:?}");
    }
    assert_eq!(s.open_tabs(), vec![Tab::Viewport]);
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, Vec::new()); // a viewport-only dock still draws
    s.open_tab(Tab::Inspector);
    assert_eq!(tab_set(&s), HashSet::from([Tab::Viewport, Tab::Inspector]));
    assert_ne!(s.dock.find_tab(&Tab::Viewport).unwrap().node, s.dock.find_tab(&Tab::Inspector).unwrap().node);
    assert!(layout_is_valid(&s.dock));
    run_ui(&mut s, &ctx, Vec::new());
    run_ui(&mut s, &ctx, Vec::new());
}

#[test]
fn reset_layout_restores_the_default() {
    let mut s = Studio::new(registry());
    let default_json = layout_to_json(&s.dock);
    s.close_tab(Tab::Skin);
    s.close_tab(Tab::Outliner);
    let (rig, viewport) = (s.dock.find_tab(&Tab::Rig).unwrap(), s.dock.find_tab(&Tab::Viewport).unwrap());
    s.dock.move_tab(rig, (viewport.node_path(), egui_dock::TabInsert::Append));
    assert_ne!(layout_to_json(&s.dock), default_json);
    s.reset_layout();
    assert_eq!(layout_to_json(&s.dock), default_json);
    assert!(s.status.contains("reset"), "{}", s.status);
    assert_eq!(s.open_tabs().len(), TABS.len());
}

// ------------------------------------------------------------------ serialisation

#[test]
fn layout_serialization_round_trips() {
    let mut s = Studio::new(registry());
    s.close_tab(Tab::Workflows);
    s.open_tab(Tab::Rig);
    let json = layout_to_json(&s.dock);
    let back = layout_from_json(&json).expect("round trip");
    assert_eq!(layout_to_json(&back), json);
    let tabs = |d: &egui_dock::DockState<Tab>| d.iter_all_tabs().map(|(p, t)| (p, *t)).collect::<Vec<_>>();
    assert_eq!(tabs(&back), tabs(&s.dock));
    assert!(!tabs(&back).iter().any(|(_, t)| *t == Tab::Workflows));
    // The default layout too.
    let d = default_layout();
    assert_eq!(layout_to_json(&layout_from_json(&layout_to_json(&d)).unwrap()), layout_to_json(&d));
}

#[test]
fn bad_layouts_are_rejected_with_a_reason() {
    assert!(layout_from_json("not json").unwrap_err().contains("unreadable"));
    assert!(layout_from_json("{}").is_err());
    // Wrong version.
    let json = layout_to_json(&default_layout()).replacen("\"version\":1", "\"version\":99", 1);
    assert!(layout_from_json(&json).unwrap_err().contains("version"));
    // A tab name this build does not know.
    let json = layout_to_json(&default_layout()).replacen("\"Skin\"", "\"Holodeck\"", 1);
    assert!(layout_from_json(&json).is_err());
    // No viewport.
    let mut no_vp = default_layout();
    let p = no_vp.find_tab(&Tab::Viewport).unwrap();
    no_vp.remove_tab(p);
    assert!(!layout_is_valid(&no_vp));
    assert!(layout_from_json(&layout_to_json(&no_vp)).unwrap_err().contains("viewport"));
    // A repeated panel.
    let mut dup = default_layout();
    dup.push_to_first_leaf(Tab::Skin);
    assert!(!layout_is_valid(&dup));
    assert!(layout_from_json(&layout_to_json(&dup)).is_err());
    // Viewport only in a floating window.
    let mut floating = default_layout();
    let p = floating.find_tab(&Tab::Viewport).unwrap();
    floating.detach_tab(p, egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(100.0, 100.0)));
    assert!(!layout_is_valid(&floating));
}

#[test]
fn layout_file_persists_and_restores_across_sessions() {
    let dir = tmp("persist");
    let path = dir.join("sub").join("layout.json");

    let mut a = Studio::new(registry());
    a.enable_layout_file(&path);
    assert!(!path.exists(), "nothing written before the layout changes or a frame runs");
    assert_eq!(layout_to_json(&a.dock), layout_to_json(&default_layout()), "no file: default layout");
    a.close_tab(Tab::Skin);
    a.close_tab(Tab::Outliner);
    a.flush_layout();
    assert!(path.exists(), "{}", a.status);
    assert!(!path.with_extension("json.tmp").exists(), "the temporary file is renamed away");

    let mut b = Studio::new(registry());
    b.enable_layout_file(&path);
    assert_eq!(layout_to_json(&b.dock), layout_to_json(&a.dock));
    assert!(!b.tab_open(Tab::Skin) && !b.tab_open(Tab::Outliner) && b.tab_open(Tab::Viewport));
    // Flushing an unchanged layout leaves the file alone.
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    b.flush_layout();
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
}

#[test]
fn a_corrupt_layout_file_is_kept_and_reported_not_overwritten_silently() {
    let dir = tmp("corrupt");
    let path = dir.join("layout.json");
    std::fs::write(&path, "{ this is not a layout").unwrap();
    let mut s = Studio::new(registry());
    s.enable_layout_file(&path);
    assert_eq!(layout_to_json(&s.dock), layout_to_json(&default_layout()));
    assert!(s.status.contains("ignored") && s.status.contains("layout.json.invalid"), "{}", s.status);
    let kept = dir.join("layout.json.invalid");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{ this is not a layout", "the bad file is preserved");
    assert!(!path.exists());

    // A well-formed layout without a viewport is refused the same way.
    let mut no_vp = default_layout();
    let p = no_vp.find_tab(&Tab::Viewport).unwrap();
    no_vp.remove_tab(p);
    std::fs::write(&path, layout_to_json(&no_vp)).unwrap();
    let mut s = Studio::new(registry());
    s.enable_layout_file(&path);
    assert!(s.tab_open(Tab::Viewport), "{}", s.status);
    assert!(s.status.contains("viewport"), "{}", s.status);
}

#[test]
fn the_ui_writes_the_layout_file() {
    let dir = tmp("ui_write");
    let path = dir.join("layout.json");
    let mut s = Studio::new(registry());
    s.enable_layout_file(&path);
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, Vec::new());
    assert!(path.exists(), "the first frame saves the layout: {}", s.status);
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(layout_from_json(&on_disk).map(|d| d.iter_all_tabs().count()).unwrap(), TABS.len());
    assert!(dock::layout_from_json(&on_disk).is_ok());
}

#[test]
fn an_unwritable_layout_location_reports_instead_of_failing_silently() {
    let dir = tmp("unwritable");
    // The "file" path is an existing directory: the rename must fail.
    let path = dir.join("layout.json");
    std::fs::create_dir_all(&path).unwrap();
    let mut s = Studio::new(registry());
    s.enable_layout_file(&path);
    s.flush_layout();
    assert!(s.status.contains("Layout not saved") || s.status.contains("could not be read"), "{}", s.status);
}

// ------------------------------------------------------------------ UI

#[test]
fn every_panel_tab_draws_headless() {
    let ctx = egui::Context::default();
    let mut s = Studio::new(registry());
    fixture_with_skeleton(&mut s);
    for spec in TABS {
        s.open_tab(spec.tab);
        run_ui(&mut s, &ctx, Vec::new());
        run_ui(&mut s, &ctx, Vec::new());
    }
}

#[test]
fn panels_menu_closes_reopens_and_resets_through_the_view_menu() {
    let ctx = accesskit_ctx();
    let mut s = Studio::new(registry());
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let view = node_rect(&out, |l| l == "View").expect("View menu button");
    // Open View.
    click_at(&mut s, &ctx, view.center());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let labels = labels_of(&out);
    assert!(labels.iter().any(|l| l == "Panels"), "View menu lists Panels: {labels:?}");
    assert!(labels.iter().any(|l| l == "Reset layout"), "View menu has Reset layout: {labels:?}");
    // Reset layout: first break the layout, then click the item.
    s.close_tab(Tab::Skin);
    s.close_tab(Tab::Outliner);
    let out = run_ui(&mut s, &ctx, Vec::new());
    let reset = node_rect(&out, |l| l == "Reset layout").expect("Reset layout item");
    click_at(&mut s, &ctx, reset.center());
    run_ui(&mut s, &ctx, Vec::new());
    assert_eq!(layout_to_json(&s.dock), layout_to_json(&default_layout()), "{}", s.status);
    assert!(s.tab_open(Tab::Skin) && s.tab_open(Tab::Outliner));
}

/// Centre of the first accessibility node with this role and label.
fn node_center(out: &egui::FullOutput, role: egui::accesskit::Role, label: &str) -> Option<egui::Pos2> {
    let update = out.platform_output.accesskit_update.as_ref()?;
    let b = update.nodes.iter().find(|(_, n)| n.role() == role && n.label() == Some(label))?.1.bounds()?;
    Some(egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
}

/// Open View > Panels (the menu may or may not still be open) and return
/// the frame that shows the panel check items.
fn open_panels_menu(s: &mut Studio, ctx: &egui::Context) -> egui::FullOutput {
    use egui::accesskit::Role;
    let out = run_ui(s, ctx, Vec::new());
    if node_center(&out, Role::CheckBox, "Skin").is_some() {
        return out;
    }
    let view = node_rect(&out, |l| l == "View").expect("View menu button");
    click_at(s, ctx, view.center());
    let out = run_ui(s, ctx, Vec::new());
    let panels = node_rect(&out, |l| l == "Panels").expect("Panels submenu");
    click_at(s, ctx, panels.center());
    let out = run_ui(s, ctx, Vec::new());
    assert!(node_center(&out, Role::CheckBox, "Skin").is_some(), "Panels lists a Skin check item: {:?}", labels_of(&out));
    out
}

#[test]
fn panels_submenu_toggles_a_panel() {
    use egui::accesskit::Role;
    let ctx = accesskit_ctx();
    let mut s = Studio::new(registry());
    run_ui(&mut s, &ctx, Vec::new());
    let out = open_panels_menu(&mut s, &ctx);
    // One check item per registered panel.
    for spec in TABS {
        assert!(node_center(&out, Role::CheckBox, spec.title).is_some(), "{} in {:?}", spec.title, labels_of(&out));
    }
    // The viewport item is disabled: it cannot be closed from the menu.
    let update = out.platform_output.accesskit_update.as_ref().unwrap();
    let viewport_item = update.nodes.iter().find(|(_, n)| n.role() == Role::CheckBox && n.label() == Some("Viewport")).expect("viewport item");
    assert!(viewport_item.1.is_disabled(), "the viewport item is disabled");

    assert!(s.tab_open(Tab::Skin));
    click_at(&mut s, &ctx, node_center(&out, Role::CheckBox, "Skin").unwrap());
    assert!(!s.tab_open(Tab::Skin), "unchecking closes the panel: {}", s.status);
    assert!(s.tab_open(Tab::Viewport));

    let out = open_panels_menu(&mut s, &ctx);
    click_at(&mut s, &ctx, node_center(&out, Role::CheckBox, "Skin").unwrap());
    assert!(s.tab_open(Tab::Skin), "checking reopens it: {}", s.status);
    assert!(layout_is_valid(&s.dock));
}

#[test]
fn accessible_names_survive_docking() {
    let ctx = accesskit_ctx();
    let mut s = Studio::new(registry());
    fixture_with_skeleton(&mut s);
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let labels = labels_of(&out);
    for want in ["File", "Edit", "View", "Scene", "Inspector"] {
        assert!(labels.iter().any(|l| l == want), "missing {want:?} in {labels:?}");
    }
    assert!(labels.iter().any(|l| l.starts_with("3D viewport:")));
}

// ------------------------------------------------------------------ viewport input

#[test]
fn viewport_tab_keeps_click_picking_and_orbit() {
    let ctx = accesskit_ctx();
    let mut s = Studio::new(registry());
    fixture_with_skeleton(&mut s);
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let vp = node_rect(&out, |l| l.starts_with("3D viewport:")).expect("viewport node");
    assert!(vp.width() > 300.0 && vp.height() > 300.0, "{vp:?}");

    // Click on a bone (projected with the viewport's own size): it is picked.
    let size = glam::Vec2::new(vp.width(), vp.height());
    let seg = s.view.bones.iter().find(|b| b.head.distance(b.tail) > 1e-4).copied().expect("a bone segment");
    let mid = s.camera.project((seg.head + seg.tail) * 0.5, size).expect("on screen").0;
    assert!(s.doc.selection.is_none());
    click_at(&mut s, &ctx, vp.min + egui::vec2(mid.x, mid.y));
    assert!(matches!(s.doc.selection, Some(Selection::Bone(_))), "a click in the viewport tab selects a bone: {:?}", s.doc.selection);

    // Clicking empty space in the viewport clears the selection.
    click_at(&mut s, &ctx, vp.min + egui::vec2(3.0, 3.0));
    assert_eq!(s.doc.selection, None);

    // Dragging with the primary button orbits.
    let yaw = s.camera.yaw;
    let start = vp.center();
    run_ui(&mut s, &ctx, vec![egui::Event::PointerMoved(start)]);
    run_ui(&mut s, &ctx, vec![press(start, true)]);
    for k in 1..=4 {
        run_ui(&mut s, &ctx, vec![egui::Event::PointerMoved(start + egui::vec2(20.0 * k as f32, 0.0))]);
    }
    run_ui(&mut s, &ctx, vec![press(start + egui::vec2(80.0, 0.0), false)]);
    assert_ne!(s.camera.yaw, yaw, "dragging in the viewport tab orbits the camera");

    // Scrolling over it zooms.
    let distance = s.camera.distance;
    run_ui(&mut s, &ctx, vec![egui::Event::PointerMoved(start)]);
    run_ui(&mut s, &ctx, vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 80.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE }]);
    run_ui(&mut s, &ctx, Vec::new());
    assert_ne!(s.camera.distance, distance, "scrolling zooms");
}

#[test]
fn clicks_outside_the_viewport_tab_do_not_pick() {
    let ctx = accesskit_ctx();
    let mut s = Studio::new(registry());
    fixture_with_skeleton(&mut s);
    run_ui(&mut s, &ctx, Vec::new());
    let out = run_ui(&mut s, &ctx, Vec::new());
    let vp = node_rect(&out, |l| l.starts_with("3D viewport:")).expect("viewport node");
    // Over the inspector (right of the viewport) nothing is picked.
    let before = s.doc.selection;
    click_at(&mut s, &ctx, egui::pos2(vp.max.x + 20.0, vp.max.y - 20.0));
    assert_eq!(s.doc.selection, before);
}

/// A layout saved before a panel existed gets that panel; a panel the user
/// closed stays closed.
#[test]
fn panels_new_since_the_saved_layout_are_opened_once() {
    let dir = tmp("new_panels");
    let path = dir.join("layout.json");
    // A 1.0.0 layout: no `known`, no Timeline, and the user closed Assist.
    let mut old = default_layout();
    for t in [Tab::Timeline, Tab::Assist] {
        let p = old.find_tab(&t).unwrap();
        old.remove_tab(p);
    }
    let mut v: serde_json::Value = serde_json::from_str(&layout_to_json(&old)).unwrap();
    v.as_object_mut().unwrap().remove("known");
    std::fs::write(&path, v.to_string()).unwrap();
    let mut s = Studio::new(registry());
    s.enable_layout_file(&path);
    assert!(s.tab_open(Tab::Timeline), "new panel opened: {}", s.status);
    assert!(!s.tab_open(Tab::Assist), "closed panel stays closed");
    assert!(s.status.contains("Timeline"), "{}", s.status);
    s.flush_layout();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\"known\""), "{saved}");

    // Closed after that: it stays closed on the next start.
    assert!(s.close_tab(Tab::Timeline));
    s.flush_layout();
    let mut s2 = Studio::new(registry());
    s2.enable_layout_file(&path);
    assert!(!s2.tab_open(Tab::Timeline) && !s2.tab_open(Tab::Assist), "{}", s2.status);
    // Unknown names in `known` (from a newer build) are ignored.
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["known"].as_array_mut().unwrap().push("FuturePanel".into());
    assert!(dock::layout_from_json_with_new(&v.to_string()).unwrap().1.is_empty());
}