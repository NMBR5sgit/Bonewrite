# ADR-0033: Dockable Studio layout with egui_dock

Status: ACCEPTED (2026-12-22). M7 (spec §6.6.1 "Allow panels to be resized, collapsed, docked, and reset to a default layout"). Completes the egui_dock item deferred from M5 by ADR-0002's stack decision; changes no file format or plugin ABI.

## Context
Until M6 the Studio drew fixed egui side panels: the outliner on the left, and the inspector, rig, workflow and skin panels stacked in one scroll area on the right. The spec asks for panels that can be docked, collapsed and reset. The lead also needs to add further panels (for example Assist) cheaply.

## Decision
- **Library: `egui_dock` 0.23.0**, MIT, with the `serde` feature.
  - Evidence: the crates.io dependency list of 0.23.0 (published 2026-12-02) requires `egui ^0.38`, with `eframe ^0.38` only as a dev-dependency. The previous release 0.22.0 requires `egui ^0.37`, so 0.23.0 is the first release that fits egui/eframe 0.38.1 (ADR-0002). egui is not downgraded and there is no git dependency.
  - MSRV 1.95 equals the workspace's. It builds with `cargo clippy -D warnings` unchanged. New build-time transitive crates are listed in `THIRD_PARTY.md`.
- **One dock, many tabs.** `Tab` (`bw_app_ui::studio::dock`) is a serialisable enum: `Viewport`, `Outliner`, `Inspector`, `Rig`, `Workflows`, `Skin`. `Studio::dock` is a `DockState<Tab>`.
  - **Outside the dock:** the menu bar, the status bar, and the modal or floating windows (Fidelity report, Plugins, Unsaved changes, Recovery). The report stays a window: it is opened from the menu and from errors, and is not a long-lived workspace.
  - The dock fills the remaining central area.
  - The viewport is a tab like the others but **cannot be closed or floated**; the dock never lacks it.
  - **Default layout:** outliner left (20 %), viewport centre, Inspector / Rig / Workflows / Skin as tabs on the right. It resembles the old fixed layout.
- **Viewport behaviour is unchanged.** The tab has no margin and no scroll bars, and `Studio::viewport` is called as before: it sizes itself to the tab, then owns picking, orbit/pan/zoom, landmark placement and weight painting. The pointer position is relative to the image's own rectangle, so the move from `CentralPanel` into a tab changed nothing in that code. Tests click, drag and scroll in the dock-hosted viewport.
- **Adding a panel is one variant and one table row.** `Tab` gets a variant, and `TABS` (a `const` table of `TabSpec { tab, title, closeable, ui }`) gets a row. `ui` is any `fn(&mut Studio, &mut egui::Ui, Option<&RenderState>)`, usually `|s, ui, _| s.my_panel(ui)`. The panel then appears in View → Panels and in the dock's "+" menu, and is saved with the layout. Listing it in `default_layout()` makes it open by default.
- **Reopening.** A closed panel opens next to the other side panels (the first main-window leaf without the viewport), or splits the viewport on the right when there are none. An open panel is focused instead of duplicated. View → Panels has one check item per row (the viewport's is disabled), and View → Reset layout restores `default_layout()`, which re-docks floating panels.
- **Persistence.** The layout is saved as `layout.json` in the per-user data directory, with the `{version, dock}` wrapper. It is not written through eframe's `persistence` feature, which would add `ron` and a second store.
  - **When it is written:** after the dock changes, at most every 2 s and never while the pointer is down. It is also written on exit. The write goes to a temporary file that is then renamed.
  - **Geometry is not stored.** Screen rectangles are zeroed before saving. They are recomputed every frame, a never-drawn node holds NaN, which JSON would write as `null` and could not read back, and they would otherwise rewrite the file on every window resize.
  - **Loading validates.** The version must match, there must be no unknown tab name, no repeated tab, and the viewport must be on the main surface. A file that fails is **not deleted**: it is renamed `layout.json.invalid`, the status bar says why, and the default layout is used. A write failure is shown in the status bar.
  - A layout saved before a panel existed shows that panel closed. View → Panels opens it.

## Consequences
- Only the active tab of a group is drawn, so the Rig, Workflows and Skin panels draw only while selected. Headless tests that exercise one of them select it first with `Studio::open_tab`. Their assertions are unchanged.
- The panels' own scroll area moved into the dock (`TabViewer::scroll_bars`).
- Floating a panel out of the dock uses egui_dock's window surfaces, whose position is saved with the layout. Window geometry is the only geometry persisted.
- Not done: keyboard shortcuts for focusing a specific panel, named workspaces (spec §6.6.2 task presets), and a bottom timeline/diagnostics panel. Each is a table row plus a layout later.
