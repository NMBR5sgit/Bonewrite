# ADR-0069: Batch export

Status: ACCEPTED (2026-12-26). The owner asked for one scene to be written to several targets, and many files to the same targets, from the CLI, the Studio and MCP, through the existing export path and export profiles (ADR-0057).

## Context

- Before this ADR there was one export per run:
  - The CLI's `--export` was repeatable but took one input, and one `--profile` applied to every output.
  - The Studio exported one file from File → Export… or the Export panel.
  - MCP `convert_model` wrote one output.
- Each surface had its own copy of "prepare with a profile, then `Registry::export`, then collect the reports". The copies differed in small ways, such as which report was pushed first and how a profile block was reported.
- Scene variants (LODs, alternate meshes, skins) do not exist in the IR or the project format. No variant concept is introduced here. "Variants" are covered by several inputs and several targets or profiles per input.

## Decision

### One shared core: `bw_builtins::batch`

`crates/builtins/src/batch.rs` (no new crate) holds everything the three surfaces share:

- `export_one(reg, scene, ExportRequest { path, exporter, options_json, profile, force }) -> Exported`. This is the only export path, and the Studio's Export/Export panel, the CLI's `--export` and MCP's single exports now call it too.
  - It runs `export_profile::prepare` when a profile is given. A report with errors blocks the write unless `force` (`blocked`).
  - It then writes with `Registry::export`, or `bw_project::save` for `.bonewrite` without an exporter.
  - It returns the profile step (name, engine, report, changes), the export report and the error.
- The `bonewrite:export_targets` extension key is project-only. It is removed from the copy written to any other format, with report entry `EXPORT_TARGETS_NOT_WRITTEN` (Dropped/Info), so a target list never leaks into an engine file.
- `import_one` reads a project or a registry import into a fresh scene.

### Target list (saved with the project)

- `TargetList { schema: "bonewrite.export-targets/1", output_dir?, pattern, targets: [Target { format, profile?, exporter?, export_options? }] }`.
- Storage:
  - The list is stored in the scene's extension bag under `bonewrite:export_targets`, so the existing project format carries it with no format version change.
  - `store_cmd()` gives a `Cmd::SetExtension`, so every Studio edit is one undo step.
- Forward compatibility:
  - Unknown fields of the list and of each target are kept (`extra`, flattened) and written back. They are reported as notes.
  - A newer **major** schema (`/2`) is refused for use, and the Studio shows that list read-only and never rewrites it.
- Presets are `<user data>/export-targets/<name>.json` (`save_preset`, `list_presets`, `load_preset_file`), the same mechanism and validation of names as export-profile presets.
  - `resolve_list(spec)` accepts a preset name, a `.json` file or a `.bonewrite` project (its stored list).

### Output names

- `{name}` is the input file stem, or `untitled` for an unsaved scene.
- `{profile}` is the profile name, or `none`.
- `{ext}` is the target format.
- The pattern defaults to `{name}_{profile}.{ext}` and must end in `.{ext}` and stay relative: no root and no `..`. Sub-folders are allowed and created.
- Two outputs that plan the same path: the later one fails instead of overwriting the first.

### Inputs

- `collect_inputs` expands folders (every importable extension plus `.bonewrite`, not recursive) and `*`/`?` in the file name only.
- The result is sorted and deduplicated, so runs are reproducible. A spec that matches nothing is an error.

### Running: `BatchRun`, stepped

- `BatchRun::new(sources, targets, out_dir, pattern, options)` is stepped:
  - Each `step(&reg)` imports one input or writes one output, and returns `Imported`, `Exported` or `Done`.
  - It has `progress`, `cancel` (stop between steps; the rest is `cancelled`), `scene_mut` / `set_steps` (the CLI applies its per-input steps to each fresh scene) and `finish -> BatchReport`.
- Output statuses: `written`, `failed`, `blocked` (profile errors), `exists` (not replaced without `overwrite`), `skipped` (input not read), `cancelled`.
- The report has schema `bonewrite.batch-report/1`, with per-input and per-output entries (path, profile step, fidelity report, counts, error) and a summary.
- The Studio steps once per frame instead of using a worker thread. The `Registry` is owned by the UI thread (`Studio::registry`) and changed by the plugin manager, so it cannot be lent to a thread for the length of a run. One step per frame keeps the window responsive and gives progress and Cancel without changing the registry's ownership.

### Surfaces

- **CLI**:
  - Flags: repeatable `--import` (files, folders, patterns), repeatable `--target <format>` (followed by `--exporter`, `--export-options`, `--export-profile`), `--targets`, `--out-dir`, `--name-pattern` and `--overwrite`.
  - `--profile` is the default profile of targets without one. Per-input flags (rig, weights, animation steps) apply the same way to every fresh scene.
  - `--overwrite` is used rather than `--force`, because `--force` already means "write despite errors".
  - Mixing batch mode with `--export`/`--round-trip`, or batch-only flags outside it, is a usage error.
  - Exit codes go input by input, and the first failure decides: 3 (import), 10 (steps), 4 (an output not written); then 5 and 6 as before.
  - JSON goes in `batch`. See `docs/CLI_REFERENCE.md`.
- **Studio**:
  - The Export panel's **Export targets** section edits the list. It has **Export all** (the open scene), per-target results and target-list presets.
  - **File → Batch export…** takes many inputs with progress and Cancel. All reports also go to the Fidelity report window.
- **MCP**: `batch_export` takes inputs, targets, output_dir and pattern.
  - Inputs must be absolute; wildcards are refused because a pattern cannot be checked against `allow_dirs` before it is expanded. Every input, every file found in a folder, the output folder and every planned output pass `resolve_path`.
  - The pattern must be a file name (no sub-folders) and the output folder must exist.
  - Profile files pass the same checks as `profile` elsewhere.
  - Any output not written makes the result `isError`, with the report in `detail`.

## Consequences

- There is one export code path. The Studio's `Document::export` and `export_with_profile`, the CLI and MCP all call `export_one`, so a fix there reaches every surface.
- Projects gain an optional extension key. Older builds keep it as an unknown extension and write it back unchanged.
- A long Studio batch takes one frame per step; a batch that is very large or very slow to export would be better run from the CLI.
- Not done: variants (none exist), recursive folder scans, glob patterns in directory components, parallel exports.

## Tests

- `crates/builtins/src/batch_tests.rs`: patterns, list round trip and newer schemas, presets, inputs, failure isolation, overwrite, duplicate paths, cancel.
- `crates/cli/tests/batch.rs`: three fixtures to glb/godot, fbx/unity and usda with re-import, golden JSON `golden/batch_three_fixtures.txt`, failure isolation and exit codes, no overwrite, usage errors.
- `crates/mcp/src/tests.rs`: `batch_export` writes every input to every target and obeys `allow_dirs`.
- `crates/app-ui/src/tests_batch_export_panel.rs`: target list editing with undo, Export all with per-target results and a failing target, the overwrite rule, the project round trip and read-only newer lists, presets, and Batch export over fixtures with cancel.
