# ADR-0037: Accessibility settings (theme, palette, UI scale, motion)

Status: ACCEPTED (2026-12-22). M10 production hardening (spec §6.6.6 "Accessibility and usability"; spec §13 Accessibility: "Keyboard-navigable UI; screen-reader labels on all controls; high-contrast theme; colorblind-safe palette option; scalable UI; light/dark themes"). Adds one user file (`settings.json`). No project-format change, no plugin ABI change, no new third-party crate.

## Context
Before this, the Studio ran egui's default dark visuals at the OS scale. It had no light or high-contrast theme, no way to scale the UI, and only one heatmap ramp (blue → cyan → green → yellow → red), which relies on red/green hue differences. Keyboard coverage was undo/redo/save, `F` (frame all) and `Del`; orbit/pan/zoom were mouse-only. AccessKit labels were already exposed and probed (P0-7, ISSUE-003). The spec asks for all of these as non-functional requirements, and for preferences to be portable (§6.6.5).

## Decision
- **Model with no UI code** (`crates/app-ui/src/settings.rs`): `Settings { theme: Dark | Light | HighContrast, palette: Classic | ColorblindSafe, ui_scale: f32 (0.75–2.0), reduce_motion: bool }`.
- **File**: `<user data dir>/settings.json` (`bw_platform::user_data_dir`, so `BONEWRITE_DATA_DIR` applies to portable installs and tests). Pretty JSON: `{"version": 1, "theme": "Dark", "palette": "Classic", "ui_scale": 1.0, "reduce_motion": false}`. Written atomically (temp file + rename) on every change; a save failure goes to the status bar.
- **Lenient, never silent loading**: each field is parsed on its own, so one bad value never discards the others.
  - Missing file: defaults, no message.
  - Unknown or invalid values, an out-of-range scale (clamped) and unknown keys: each one produces a note in the status bar. Unknown keys are named, and the user is told they are dropped at the next save.
  - A newer `version`: noted, and the understood fields are read.
  - Not JSON, or not an object: defaults, a note, and the file is kept as `settings.json.invalid` (same convention as `layout.json`, ADR-0033).
  - Loading never panics.
- **Palettes**:
  - `Classic` is the previous ramp, unchanged (`paint_mode::heat_color` now delegates to it, so existing behaviour and tests stay put).
  - `ColorblindSafe` interpolates five stops of *viridis* (matplotlib colour map by van der Walt & Smith, released CC0). It rises monotonically in luminance, so the heatmap stays readable by brightness alone and under deuteranopia/protanopia/tritanopia.
  - The problems view switches from red-on-grey to orange-on-dark-grey, which differ by luminance.
  - The heatmap cache key includes the palette, so a switch recolours at once.
- **Theme application** (`crates/app-ui/src/theme.rs`, pure functions):
  - Dark and Light are egui's `Visuals::dark()/light()`.
  - HighContrast is built on dark: white text on pure black (21:1), `weak_text_alpha` 1, 2 px white widget outlines, 3 px yellow (#FFDD00) hover/active/focus strokes and selection stroke, lighter warn/error colours.
  - `apply()` sets the egui theme (Light, or Dark for Dark/HighContrast), installs the style with those visuals, sets `animation_time = 0` when reducing motion, and calls `Context::set_zoom_factor(ui_scale)` (egui multiplies it with the OS DPI, so high-DPI keeps working).
  - `Studio::show` re-applies only when the settings changed.
  - `contrast_ratio` (WCAG 2.x formula) is exposed so tests enforce ≥ 4.5:1 text/panel for Dark/Light and ≥ 7:1 for HighContrast.
- **Settings window** (`settings_window.rs`): View → Settings… or **Ctrl+,**; Esc or Close hides it.
  - Theme and palette are radio buttons whose accessible names carry the group ("Theme: High contrast", "Heatmap palette: Colour-blind safe (viridis)").
  - The UI scale slider is labelled "UI scale"; it is applied when the drag ends (rescaling under the pointer would pull the slider away), and keyboard changes apply at once.
  - Also: a labelled "Reduce motion" checkbox, a ramp preview whose accessible name describes it in words (no colour-only information, §6.6.6), and Reset to defaults.
- **Keyboard audit**:
  - New: Ctrl+O (open), Ctrl+Shift+S (save as) and Ctrl+, (settings). The File/Edit/View menus now show their shortcuts.
  - Viewport keyboard alternatives: arrows orbit, Shift+arrows pan, `+`/`=` and `-` zoom. They act only while no widget has keyboard focus, so Tab focus navigation and arrows on a focused slider are unaffected.
  - Focus is visible in every theme (egui's focus uses the `active` stroke, which HighContrast makes 3 px yellow).

## Consequences
- Tests (`tests_m10_a11y`) prove each point headless:
  - parsing and reporting, the corrupt file being kept, and persistence across Studio instances;
  - palette monotonicity and that the heatmap follows the palette;
  - contrast targets, and theme/zoom/motion actually landing in the egui context;
  - every Settings control's AccessKit label;
  - a real Tab walk reaching "Theme: High contrast" and Space selecting it;
  - the viewport keys, including that a focused widget keeps the arrows.
- `settings.json` sits next to `layout.json`. Copying the data directory carries preferences (portable preferences, §6.6.5).
- Unknown keys written by a newer build are dropped when an older build saves. This is announced in the status bar, not silent. Accepted, since the file holds four small preferences.
- Not done:
  - configurable shortcut map and searchable command list (§6.6.5; separate work);
  - "follow the system theme" (egui offers it, but HighContrast has no system equivalent here);
  - theming the 3D viewport background and bone colours per theme (the viewport keeps its dark clear colour in all themes; the heatmap follows the palette);
  - localisation of these strings;
  - the Windows Narrator listening check (ISSUE-003), which needs a person.
