# ISSUE-003: Screen-reader requirement vs immediate-mode UI

Spec §13 requires screen-reader labels on all controls. egui exposes AccessKit, but how well it handles complex custom widgets (viewport, weight table, outliner tree) is UNVERIFIED.
Plan: Phase 0 probe P0-7 (Windows Narrator reads labels of buttons, sliders, tree items, and the viewport's focus summary). If it fails, re-open ADR-0002 and weigh Option B (Qt 6) before M1.
Status: open — resolved by spike.

Update 2026-12-22 (P0-7 probe): **largely resolved; kept open for one manual check.**
- Verified automatically (`bw_app_ui` test `headless_ui_and_accesskit_probe`): with AccessKit enabled, egui's tree exposes labelled nodes for:
  - menu buttons, panel headings, outliner skeleton and bone entries;
  - the viewport, as a `Canvas` with a live text summary: mesh, skeleton and bone counts, and the selected bone name.
- Changing the selection updates that summary.
- Not yet verified: Windows Narrator actually speaking these nodes in the running window. That needs a person listening, so it is an owner check, not an automated test. The weight table does not exist yet (M4), so it gets its own probe then.
- No evidence so far for reopening ADR-0002.

Update 2026-12-22 (M10, ADR-0037): **still open for the same manual check; keyboard reach now verified automatically.**
- `bw_app_ui` test `settings_are_reachable_and_operable_with_tab_and_space` sends real Tab key events through the whole Studio UI. The AccessKit `focus` moves from widget to widget until it reaches the "Theme: High contrast" radio button in the Settings window; a Space key event then selects it and the theme is applied. So egui's focus order and keyboard activation reach controls inside windows, and AccessKit reports the focused node's label.
- `settings_window_controls_are_labelled_and_changes_take_effect` checks that every Settings control has an AccessKit label, with the group in the name ("Theme: Light", "Heatmap palette: …"). The ramp preview gets an `Image` node described in words.
- Viewport keyboard alternatives (arrows, Shift+arrows, +/-) are tested in `the_viewport_orbits_pans_and_zooms_from_the_keyboard`.
- Still not verified: Narrator actually speaking these nodes in the running window (owner check). The weight table's probe from M4 is unchanged.
