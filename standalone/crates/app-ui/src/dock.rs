//! The dockable Studio layout (ADR-0033): the viewport and every side panel
//! are tabs of one [`egui_dock::DockState`]. Menu bar, status bar and the
//! modal windows (fidelity report, plugins, confirmations) stay outside it.
//!
//! # Adding a panel (one variant, one table row)
//!
//! 1. Add a variant to [`Tab`].
//! 2. Add one [`TabSpec`] row to [`TABS`]: the title, whether it can be
//!    closed, the user-guide heading that explains it (`help`; F1 and the
//!    panel's `?` button open it, and a test checks the heading exists) and
//!    the function that draws it (any `Studio` method taking
//!    `&mut egui::Ui`, e.g. `|s, ui, _| s.assist_panel(ui)`).
//!
//! The panel then appears in View â†’ Panels and in the dock's "+" menu, can
//! be dragged anywhere, and is saved with the layout. To open it by default
//! also list it in [`default_layout`]. A layout saved by an older version
//! that lacks the new tab simply shows it closed (View â†’ Panels opens it).

use super::Studio;
use eframe::egui;
use eframe::egui_wgpu::RenderState;
use egui_dock::{DockArea, DockState, NodeIndex, NodePath, Style, TabViewer};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// A dockable panel. Serialised by name, so saved layouts survive new
/// variants being added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tab {
    Viewport,
    Outliner,
    Inspector,
    Rig,
    Workflows,
    Skin,
    Assist,
    Timeline,
    Vrm,
    Retarget,
    Export,
}

/// Draws one tab; the render state is only used by the viewport.
pub type TabUi = fn(&mut Studio, &mut egui::Ui, Option<&RenderState>);

/// How a [`Tab`] is presented.
pub struct TabSpec {
    pub tab: Tab,
    pub title: &'static str,
    /// False for the viewport: the Studio is useless without it.
    pub closeable: bool,
    /// Heading of the user guide that explains this panel. F1 and the panel's
    /// ? button open it; a test checks that the heading exists.
    pub help: &'static str,
    pub ui: TabUi,
}

/// Every panel of the Studio. **Add new panels here.**
pub const TABS: &[TabSpec] = &[
    TabSpec { tab: Tab::Viewport, title: "Viewport", closeable: false, help: "Viewport navigation", ui: |s, ui, render| s.viewport(ui, render) },
    TabSpec { tab: Tab::Outliner, title: "Outliner", closeable: true, help: "Panels", ui: |s, ui, _| s.outliner(ui) },
    TabSpec { tab: Tab::Inspector, title: "Inspector", closeable: true, help: "Panels", ui: |s, ui, _| s.inspector(ui) },
    TabSpec { tab: Tab::Rig, title: "Rig", closeable: true, help: "Rig by hand", ui: |s, ui, _| s.rig_panel(ui) },
    TabSpec { tab: Tab::Workflows, title: "Workflows", closeable: true, help: "Templates", ui: |s, ui, _| s.workflow_panel(ui) },
    TabSpec { tab: Tab::Skin, title: "Skin", closeable: true, help: "Bind and automatic weights", ui: |s, ui, _| s.skin_panel(ui) },
    TabSpec { tab: Tab::Assist, title: "Assist", closeable: true, help: "Automatic assistance (Assist panel)", ui: |s, ui, _| s.assist_panel(ui) },
    TabSpec { tab: Tab::Timeline, title: "Timeline", closeable: true, help: "Animation clips (Timeline panel)", ui: |s, ui, _| s.timeline_panel(ui) },
    TabSpec { tab: Tab::Vrm, title: "VRM", closeable: true, help: "VRM avatars", ui: |s, ui, _| s.vrm_panel(ui) },
    TabSpec { tab: Tab::Retarget, title: "Retarget", closeable: true, help: "Retargeting", ui: |s, ui, _| s.retarget_panel(ui) },
    TabSpec { tab: Tab::Export, title: "Export", closeable: true, help: "Export profiles", ui: |s, ui, _| s.export_panel(ui) },
];

impl Tab {
    pub fn spec(self) -> Option<&'static TabSpec> {
        TABS.iter().find(|s| s.tab == self)
    }

    pub fn title(self) -> &'static str {
        self.spec().map_or("(unregistered panel)", |s| s.title)
    }

    pub fn closeable(self) -> bool {
        self.spec().is_some_and(|s| s.closeable)
    }
}

/// Outliner left, viewport centre, inspector / rig / workflows / skin tabs
/// right (the layout the fixed panels had before docking).
pub fn default_layout() -> DockState<Tab> {
    let mut dock = DockState::new(vec![Tab::Viewport]);
    let tree = dock.main_surface_mut();
    let [viewport, _right] = tree.split_right(NodeIndex::root(), 0.78, vec![Tab::Inspector, Tab::Rig, Tab::Workflows, Tab::Skin, Tab::Assist, Tab::Timeline, Tab::Vrm, Tab::Retarget, Tab::Export]);
    tree.split_left(viewport, 0.2, vec![Tab::Outliner]);
    dock
}

/// A usable layout has the viewport on the main surface and no tab twice.
pub fn layout_is_valid(dock: &DockState<Tab>) -> bool {
    let mut seen = HashSet::new();
    let mut viewport_on_main = false;
    for (path, tab) in dock.iter_all_tabs() {
        if !seen.insert(*tab) || tab.spec().is_none() {
            return false;
        }
        viewport_on_main |= *tab == Tab::Viewport && path.surface.is_main();
    }
    viewport_on_main
}

const LAYOUT_VERSION: u32 = 1;

/// Panels that existed before layouts recorded `known` (Bonewrite 1.0.0).
/// A layout without `known` was saved by that version, so every panel
/// outside this list is new to it.
const LEGACY_KNOWN: [Tab; 7] = [Tab::Viewport, Tab::Outliner, Tab::Inspector, Tab::Rig, Tab::Workflows, Tab::Skin, Tab::Assist];

#[derive(Serialize)]
struct LayoutOut<'a> {
    version: u32,
    dock: &'a DockState<Tab>,
    /// Every panel this build has, so a later build can tell a panel the
    /// user closed from one that did not exist yet.
    known: Vec<Tab>,
}

#[derive(Deserialize)]
struct LayoutIn {
    version: u32,
    dock: DockState<Tab>,
    #[serde(default)]
    known: Option<Vec<serde_json::Value>>,
}

/// The layout as JSON. Screen rectangles are dropped (set to zero): they
/// are recomputed every frame, a never-drawn node holds NaN (which JSON
/// cannot carry and would make the file unreadable), and keeping them
/// would rewrite the file whenever the window is resized.
pub fn layout_to_json(dock: &DockState<Tab>) -> String {
    let mut dock = dock.clone();
    for (_, node) in dock.iter_all_nodes_mut() {
        node.set_rect(egui::Rect::ZERO);
        if let egui_dock::Node::Leaf(leaf) = node {
            leaf.viewport = egui::Rect::ZERO;
        }
    }
    let known = TABS.iter().map(|s| s.tab).collect();
    serde_json::to_string(&LayoutOut { version: LAYOUT_VERSION, dock: &dock, known }).expect("a dock layout always serialises")
}

pub fn layout_from_json(json: &str) -> Result<DockState<Tab>, String> {
    layout_from_json_with_new(json).map(|(dock, _)| dock)
}

/// [`layout_from_json`], plus the panels the layout's build did not have
/// (in [`TABS`] order). Those should be opened: the user never closed them.
/// Names in `known` that this build does not have are ignored.
pub fn layout_from_json_with_new(json: &str) -> Result<(DockState<Tab>, Vec<Tab>), String> {
    let l: LayoutIn = serde_json::from_str(json).map_err(|e| format!("unreadable layout: {e}"))?;
    if l.version != LAYOUT_VERSION {
        return Err(format!("layout version {} is not supported (expected {LAYOUT_VERSION})", l.version));
    }
    if !layout_is_valid(&l.dock) {
        return Err("layout is missing the viewport or repeats a panel".into());
    }
    let known: HashSet<Tab> = match l.known {
        Some(v) => v.into_iter().filter_map(|t| serde_json::from_value(t).ok()).collect(),
        None => LEGACY_KNOWN.into_iter().collect(),
    };
    let fresh = TABS.iter().map(|s| s.tab).filter(|t| !known.contains(t) && l.dock.find_tab(t).is_none()).collect();
    Ok((l.dock, fresh))
}

/// Minimum time between automatic layout writes (window resizing changes
/// the stored split rectangles every frame).
const SAVE_INTERVAL: Duration = Duration::from_secs(2);

/// Where the layout lives on disk and what was last written there.
pub struct LayoutFile {
    pub path: std::path::PathBuf,
    saved: Option<String>,
    last_write: Option<Instant>,
}

impl LayoutFile {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf(), saved: None, last_write: None }
    }
}

struct Viewer<'a> {
    studio: &'a mut Studio,
    render: Option<&'a RenderState>,
    /// Tabs currently in the dock (for the "+" menu).
    open: HashSet<Tab>,
    /// Chosen in the "+" menu: (tab, leaf it was added to).
    add: Option<(Tab, NodePath)>,
}

impl TabViewer for Viewer<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> egui::Id {
        egui::Id::unique(("bonewrite-tab", *tab))
    }

    fn title(&mut self, tab: &mut Tab) -> egui::WidgetText {
        tab.title().into()
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Tab) {
        let Some(spec) = tab.spec() else {
            ui.label(format!("Unknown panel {tab:?}"));
            return;
        };
        if *tab == Tab::Viewport {
            // No margin: the viewport fills the tab and owns its input.
            (spec.ui)(self.studio, ui, self.render);
            // The help button floats over the top right corner.
            let corner = egui::Rect::from_min_size(ui.max_rect().right_top() + egui::vec2(-30.0, 6.0), egui::vec2(24.0, 22.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(corner), |ui| self.studio.help_button(ui, *tab));
        } else {
            egui::Frame::NONE.inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.studio.help_button(ui, *tab)));
                (spec.ui)(self.studio, ui, self.render);
            });
        }
    }

    fn is_closeable(&self, tab: &Tab) -> bool {
        tab.closeable()
    }

    fn allowed_in_windows(&self, tab: &mut Tab) -> bool {
        tab.closeable()
    }

    fn clear_background(&self, tab: &Tab) -> bool {
        *tab != Tab::Viewport
    }

    fn scroll_bars(&self, tab: &Tab) -> [bool; 2] {
        // The viewport sizes itself to the tab; everything else scrolls.
        if *tab == Tab::Viewport { [false, false] } else { [false, true] }
    }

    fn add_popup(&mut self, ui: &mut egui::Ui, path: NodePath) {
        ui.set_min_width(120.0);
        let mut any = false;
        for spec in TABS.iter().filter(|s| !self.open.contains(&s.tab)) {
            any = true;
            if ui.button(spec.title).clicked() {
                self.add = Some((spec.tab, path));
                ui.close();
            }
        }
        if !any {
            ui.label("All panels are open");
        }
    }
}

impl Studio {
    /// Draw the dock in the remaining space (viewport = main tab).
    pub(super) fn dock_ui(&mut self, ui: &mut egui::Ui, render: Option<&RenderState>) {
        // The tabs borrow the whole Studio, so the dock is moved out for the
        // duration of the call (tabs never touch `self.dock`).
        let mut dock = std::mem::replace(&mut self.dock, DockState::new(Vec::new()));
        let open: HashSet<Tab> = dock.iter_all_tabs().map(|(_, t)| *t).collect();
        let mut viewer = Viewer { studio: self, render, open, add: None };
        DockArea::new(&mut dock)
            .id(egui::Id::unique("bonewrite-dock"))
            .style(Style::from_egui(ui.style().as_ref()))
            .show_add_buttons(true)
            .show_add_popup(true)
            .show_inside(ui, &mut viewer);
        let add = viewer.add.take();
        self.dock = dock;
        if let Some((tab, path)) = add {
            self.dock.set_focused_node_and_surface(path);
            self.open_tab(tab);
        }
    }

    pub fn tab_open(&self, tab: Tab) -> bool {
        self.dock.find_tab(&tab).is_some()
    }

    /// Tabs in the dock (all surfaces), in layout order.
    pub fn open_tabs(&self) -> Vec<Tab> {
        self.dock.iter_all_tabs().map(|(_, t)| *t).collect()
    }

    /// Show a panel: focus it when it is already docked, otherwise dock it
    /// next to the other side panels (or split the viewport when there are
    /// none).
    pub fn open_tab(&mut self, tab: Tab) {
        if let Some(path) = self.dock.find_tab(&tab) {
            let _ = self.dock.set_active_tab(path);
            self.dock.set_focused_node_and_surface(path.node_path());
            return;
        }
        let target = self.dock.iter_leaves().find(|(p, leaf)| p.surface.is_main() && !leaf.tabs().contains(&Tab::Viewport)).map(|(p, _)| p);
        match target {
            Some(path) => {
                if let Ok(leaf) = self.dock.leaf_mut(path) {
                    leaf.append_tab(tab);
                    let _ = leaf.set_active_tab(leaf.len() - 1);
                }
                self.dock.set_focused_node_and_surface(path);
            }
            None => match self.dock.find_main_surface_tab(&Tab::Viewport) {
                Some((node, _)) => {
                    self.dock.main_surface_mut().split_right(node, 0.78, vec![tab]);
                }
                None => self.dock.push_to_first_leaf(tab),
            },
        }
    }

    /// Close a panel. The viewport cannot be closed (returns false).
    pub fn close_tab(&mut self, tab: Tab) -> bool {
        if !tab.closeable() {
            return false;
        }
        match self.dock.find_tab(&tab) {
            Some(path) => self.dock.remove_tab(path).is_some(),
            None => false,
        }
    }

    /// Back to [`default_layout`] (floating panels are re-docked).
    pub fn reset_layout(&mut self) {
        self.dock = default_layout();
        self.status = "Layout reset to the default".into();
    }

    /// Persist the layout in `path` and restore it from there when it
    /// exists. An unreadable file is kept as `<name>.invalid` and reported;
    /// the default layout is used.
    pub fn enable_layout_file(&mut self, path: &Path) {
        let mut file = LayoutFile::new(path);
        match std::fs::read_to_string(path) {
            Ok(text) => match layout_from_json_with_new(&text) {
                Ok((dock, fresh)) => {
                    self.dock = dock;
                    // Recorded before the new panels open, so the layout
                    // with them is written back on the next save.
                    file.saved = Some(layout_to_json(&self.dock));
                    if !fresh.is_empty() {
                        for t in &fresh {
                            self.open_tab(*t);
                        }
                        let names: Vec<&str> = fresh.iter().map(|t| t.title()).collect();
                        self.status = format!("New panel(s) added to your layout: {}", names.join(", "));
                    }
                }
                Err(e) => {
                    let kept = path.with_extension("json.invalid");
                    let moved = std::fs::rename(path, &kept).map(|()| format!("kept as {}", kept.display())).unwrap_or_else(|e| format!("could not be kept: {e}"));
                    self.status = format!("Saved layout ignored ({e}; file {moved}); using the default layout");
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.status = format!("Saved layout could not be read ({e}); using the default layout"),
        }
        self.layout_file = Some(file);
    }

    /// Write the layout now when it changed. Failures go to the status bar.
    pub fn flush_layout(&mut self) {
        self.write_layout(true);
    }

    pub(super) fn persist_layout(&mut self, ctx: &egui::Context) {
        // Not while a tab or separator is being dragged.
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        self.write_layout(false);
    }

    fn write_layout(&mut self, force: bool) {
        let Some(file) = &mut self.layout_file else { return };
        if !force && file.last_write.is_some_and(|t| t.elapsed() < SAVE_INTERVAL) {
            return;
        }
        let json = layout_to_json(&self.dock);
        if file.saved.as_deref() == Some(json.as_str()) {
            return;
        }
        file.last_write = Some(Instant::now());
        let tmp = file.path.with_extension("json.tmp");
        let result = file
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&tmp, &json))
            .and_then(|()| std::fs::rename(&tmp, &file.path));
        // Remember the attempt either way so a read-only folder does not
        // repeat the error every two seconds.
        file.saved = Some(json);
        if let Err(e) = result {
            self.status = format!("Layout not saved: {e}");
        }
    }

    /// View â†’ Panels: one check item per registered panel, plus the reset.
    pub(super) fn panels_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Panels", |ui| {
            for spec in TABS {
                let mut open = self.tab_open(spec.tab);
                let r = ui.add_enabled(spec.closeable, egui::Checkbox::new(&mut open, spec.title));
                if r.changed() {
                    if open {
                        self.open_tab(spec.tab);
                    } else {
                        self.close_tab(spec.tab);
                    }
                }
            }
        });
        if ui.button("Reset layout").on_hover_text("Restore the default panel arrangement").clicked() {
            ui.close();
            self.reset_layout();
        }
    }
}
