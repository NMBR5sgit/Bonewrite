# Bonewrite standalone: progress log

Append-only. One entry per milestone status change. Gate = `scripts/gate.ps1`
(cargo check, test and clippy `-D warnings` over the workspace).

## 2026-12-22: M0 (discovery and technical spike): IN PROGRESS

Exit criterion (spec §5.2): prove an import → render → edit → export round trip for one rigged asset.

### Done
- Phase-0 documents, risk register, fixture set (`assets/fixtures`, including `malformed/`), dependency and licence audit (`THIRD_PARTY.md`).
- ADR-0001 to ADR-0014; ISSUE-001 to ISSUE-004.
- Crates: `bw_math`, `bw_ir`, `bw_core` (naming, fidelity report, IR validation), `bw_project` (`.bonewrite` ZIP), `bw_plugin_abi` (ABI v1 plus a C header checked for layout under MSVC), `bw_plugin_host` (registry, manifest, capability gate, options schema, host scene API).
- `fmt_gltf`: GLB/glTF importer and exporter following ADR-0012. It handles more than 4 influences, morph targets, shear (reported, with the matrix preserved), extras/extensions through the extension bag, external buffers gated by the import directory, and malformed or fuzzed input, which fails as FORMAT and never as INTERNAL. Export is deterministic and idempotent.
- `fmt_gltf_plugin`: a cdylib twin, loaded from a §9.5 package directory. It produces byte-identical results to the built-in (P0-3).
- Gate: check exit=0, test exit=0 (90 passed), clippy exit=0.

### Remaining for M0
- ~~`bw_cli` headless import/validate/export~~ (done, see update below).
- P0-5 render spike (wgpu viewport, CPU LBS, 100k vertices at ≥ 30 fps) and a minimal edit operation.
- P0-6 FBX through ufbx (read) plus the FBX 7.4 writer spike.
- P0-7 AccessKit probe (ISSUE-003).

### Update: `bw_cli` done
- `bonewrite` binary: `--import`, repeatable `--export` with per-target `--exporter`/`--export-options`, `--force`, `--plugin-dir`, `--allow id:cap`, `--report text|json`, `--report-file`, `--list-plugins`. `.bonewrite` projects are read and written natively.
- Exit codes: 0 ok, 2 usage, 3 import, 4 export, 5 plugin load, 6 report file. The spec's `--template`, `--auto-weight` and `--preset` are rejected as unknown until M5/M7 provide them.
- 16 tests (7 unit, 9 against the real binary), including a byte-identical GLB → `.bonewrite` → GLB round trip.
- Gate: check exit=0, test exit=0 (106 passed), clippy exit=0.

### Update: P0-5 render spike, P0-7 AccessKit probe, Studio shell, M0 round trip
- `bw_render`:
  - orbit camera with wgpu clip space (glam `rh::proj::directx`), plus projection and picking helpers;
  - offscreen viewport: lit two-sided meshes with a flat fallback when normals are missing, a depth-tested grid, and an always-on-top bone overlay;
  - in-place vertex updates for skinning, and RGBA readback;
  - wgpu comes only through `egui_wgpu::wgpu` (30.0.2), so there is one wgpu in the graph.
- Headless GPU pixel tests use WARP/lavapipe fallback; they report "skipped" rather than fail when no adapter exists.
- P0-5 frame budget at 100k vertices:
  - CPU LBS: 0.89 ms (release);
  - GPU re-upload and draw at 1280×720 on the RTX 3090 (Vulkan): 0.28 ms/frame;
  - the test enforces < 33 ms on hardware adapters in optimised builds.
- `bw_builtins`: the composition root listing compiled-in format plugins (ADR-0013). The CLI and Studio share it, so `bw_cli` no longer names `fmt_gltf`.
- `bw_app_ui` / `bonewrite-studio`:
  - menu (open/save/save as/export via rfd and the plugin registry), outliner (nodes, bone hierarchy), inspector (bone data; ±15° local-axis rotation; reset to bind), fidelity report window, status bar;
  - viewport with orbit/pan/zoom, frame-all (F) and bone picking;
  - CPU LBS re-evaluated per document revision;
  - Ctrl+Z/Ctrl+Y/Ctrl+S.
  - Smoke-tested: the window starts with `chain_3bone.glb` and no stderr output.
- `bw_core::History::state_id()`: dirty tracking now survives undo back to the saved state. `revision` stays the monotonic change counter.
- **M0 exit criterion met:** `m0_round_trip_import_edit_export_reimport` imports a skinned GLB, rotates a bone through the undoable command path, exports GLB (the rotation survives within 1e-6) and `.bonewrite` (exact). The viewport deformation test proves that the edit drives skinning.
- **P0-7 done (automated part):**
  - headless egui with AccessKit enabled exposes menus, panels and outliner entries as labelled nodes;
  - the viewport is a `Canvas` node with a live scene and selection summary (`headless_ui_and_accesskit_probe`).
  - A live Narrator listen-through remains an owner check (ISSUE-003).
- ADR-0015: licence allow-list additions (BSL-1.0; OFL-1.1/Ubuntu-font-1.0 for embedded egui fonts, with notices required at packaging). THIRD_PARTY.md updated after a full audit of 235 packages.
- Gate: check exit=0, test exit=0 (139 passed), clippy exit=0.

### Remaining for M0
- P0-6: FBX through ufbx (read) plus the FBX 7.4 writer spike. (Done, see below.)

### Blocked (external)
- P0-8 CI on Windows and Linux needs a repository and CI service created by the owner.

### Update: P0-6 FBX done. M0 DONE (except externally blocked P0-8)
- `fmt_fbx` (`bonewrite.fbx`):
  - import through ufbx 0.11.8 from memory only;
  - an in-house FBX 7.4 binary writer, plus a strict decoder used by the tests;
  - mapping in ADR-0016, now updated with ordering, welding, provenance (`fbx:source`) and the default-material rules.
- `fmt_fbx_plugin` cdylib twin: the dynamically loaded plugin produces byte-identical output to the built-in, and its import results are equal.
- Registered in `bw_builtins`. The CLI converts glb→fbx and fbx→fbx+glb.
- Tests:
  - every glTF fixture round trips glTF→FBX→IR and is compared field by field where FBX can represent the layout (≥ 8 fixtures);
  - a second trip keeps the same structure;
  - output is byte-deterministic and structurally checked (GlobalSettings axes and units, object counts, connection integrity);
  - a hand-written Z-up centimetre ASCII file converts to canonical Y-up metres, with triangulation, the UV flip and skin reproduction at rest;
  - a static hierarchy with a node under a bone is re-rooted;
  - truncated, corrupted and junk input returns an error and never panics;
  - Euler XYZ round trip, including the gimbal case;
  - `-0.0` is canonical in the encoder.
- Optional external check: `scripts/verify_fbx_blender.py`. Blender 5.3 imported 10 exported fixtures, all FINISHED, with the expected armatures, vertex groups, shape keys and modifiers.
- THIRD_PARTY.md: ufbx (MIT elected, notice to be reproduced) and the build-time cc / find-msvc-tools / shlex.
- Gate: check exit=0, test exit=0 (154 passed), clippy exit=0.

## M1 — Core scene and viewport: DONE

Exit criterion (spec §14): stable editing of large meshes and scene hierarchies.

- `bw_core` node commands: `SetNodeTransform`, `RenameNode`, `SetNodeVisible`, `ReparentNode{keep_world}`.
  - Errors: NODE_MISSING, NODE_PARENT_MISSING, NODE_CYCLE, NODE_PARENT_SINGULAR.
  - `ops::node_world` / `ops::node_ancestors`, bounded on cycles. Tests include a 10k-deep chain.
- Undo journal: `History::with_journal`, with a 512 MB RAM budget. The oldest steps spill to disk as JSON lines; a failed spill keeps the step in RAM. Error code `HISTORY_JOURNAL`. `History::transaction_open`.
- New `bw_platform` crate (`platform/{windows,linux,macos}`): per-user data dir with the `BONEWRITE_DATA_DIR` override.
- Autosave and crash recovery (`bw_app_ui::recovery`, ADR-0017):
  - a locked session dir, background atomic autosave every 120 s when dirty, a recovery prompt at startup (Recover / Discard / Decide later);
  - a recovered document opens as unsaved with its original path;
  - Save clears the autosave.
- Studio:
  - `Selection::{Bone, Node}`;
  - hierarchical outliner (flattened virtual rows) with expand/collapse, visibility toggles, drag-to-reparent with a root drop zone, and a context menu (rename, make root, delete with children);
  - inspector with editable name and TRS for nodes and bone rests (Euler XYZ degrees via the new `bw_math::quat_{to,from}_euler_xyz`, which fmt_fbx now uses too), with one undo step per drag;
  - Delete key; subtree delete as one Batch that also removes meshes no other node uses;
  - viewport mesh picking: ray vs AABB, then Möller–Trumbore against the deformed triangles. Bones within 8 px win. A hidden parent hides its subtree. The selected mesh is tinted;
  - Save/Discard/Cancel confirmation before open or quit over unsaved changes;
  - read-only Plugins window (adapter, import/export, origin, granted capabilities, notes, load failures). Studio now scans `<user data>/plugins`.
- Tests: `crates/app-ui/src/tests_m1.rs`, 15 tests, all passing. They cover:
  - node edits, undo and keep-world;
  - subtree delete with shared-mesh handling;
  - drag coalescing; the journal-backed document;
  - outliner rows, including cyclic and missing-parent input;
  - hidden subtrees; ray primitives; mesh picking under transforms;
  - UTC formatting; live vs crashed vs empty sessions; Studio autosave → crash → recover → save;
  - the unsaved-changes confirmation;
  - AccessKit labels, Delete key and Ctrl+Z;
  - the Plugins window;
  - a large scene: 1,002,528 triangles and 10,001 nodes. In a debug build: evaluate 22 ms, pick 44 ms, outliner rows 4 ms, reparent + 9,801-node delete + undo 0.79 s, restored exactly.
- Decision: single selection for M1. Multi-select is deferred to M2, where joint editing needs it.

## M2 — Manual rigging (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (220 passed, 0 failed suites), clippy `-D warnings` exit 0.

- ADR-0018 covers the rig IR additions, tools, skeleton files and the UI decisions.
- IR schema 1.1:
  - `BoneDisplay` (9 shapes, colour, size, hidden, collections, custom lines);
  - `IrRig` holding typed `IrConstraint`s (14 kinds), attributes, selection sets, symmetry settings and opaque legacy constraints;
  - migration 1.0→1.1 (`PROJECT_CONSTRAINTS_OPAQUE`) and `validate_rig`;
  - plugin export reports every unexposed rig item as Dropped (`report_unexposed`).
- `bw_rig_engine::apply_constraints`: two-bone IK with pole, FABRIK, CCD, aim, copy transform, rotation limits, distance, path, hinge, ball, slider, fixed, linear drivers and child-of.
  - Blending is by influence. A failure reverts the owner into `ConstraintStats.problems`; unreachable targets are listed.
- `bw_core::rig_tools`:
  - add, extrude, split, merge, chain through points, move head/tail, roll, mirror (names, sides, partners, constraint remap), radial array, and delete with cleanup;
  - `new_constraint` with usable defaults;
  - all pure, returning one Batch. `BONE_BIND_LOCKED` protects bound skeletons.
- Skeleton files: `.bwskel` via `bw_project::{save_skeleton, load_skeleton}`, renumbered on load, with every conflict reported.
- Studio:
  - Ctrl+click multi-selection (outliner and viewport), with the active bone tracked by key through undo;
  - Rig panel with tools, batch bone properties, symmetry (linked edits follow in the same undo step), constraints (add, reorder, enable, influence, target from selection, JSON settings), attributes and selection sets;
  - transient pose mode evaluating constraints without touching the scene;
  - control shapes drawn; hidden bones skipped;
  - File ▸ Save/Load skeleton; Delete removes the selected bones and their constraints.
- Tests:
  - rig-engine 21;
  - rig_tools 13;
  - skeleton file round trip;
  - `tests_m2.rs`: 8 Studio tests, including the headless rig panel with AccessKit labels;
  - `tests_m2_exit.rs`: the spec §14 exit criterion, where a **humanoid** (mirrored two-bone IK arms/legs with poles, head aim, spine limits), **spider** (8-fold radial legs with CCD, mirrored hinged fangs, linked radial edit), **snake** (10-bone chain, split/merge, FABRIK to a path-riding control) and **vehicle** (wheel/door/piston drivers from attributes, hinge and slider limits, mirrored wheels and doors) are each built only through Document commands. Each one validates, solves its test pose, undoes to empty and redoes exactly, round-trips the project and skeleton file losslessly, and exports to glTF and FBX with the rig losses reported and the bones re-imported intact.

## M3 - Skinning and weights (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (262 passed, 0 failed suites), clippy `-D warnings` exit 0.

- ADR-0019 covers the skinning crate, schema 1.2, bind, solvers, operations, painting, DQS preview and the Studio UI.
- THIRD_PARTY.md: faer 0.24.4 adopted (`std` + `sparse-linalg`, no rayon), plus 33 transitive packages, all MIT or MIT OR Apache-2.0.
- IR schema 1.2: `Envelope` and `IrBone.envelope` (additive migration); `Cmd::ReplaceMesh` with `check_mesh_shape`.
- New crate `bw_skinning`:
  - bind with transform baking, one undo step;
  - automatic weights with heat diffusion (faer sparse Cholesky), geodesic voxel, BBW, envelope and rigid binding;
  - `Auto` method choice and the BBW → Heat → Voxel → Envelope fallback chain, every decision reported;
  - region and bone masks, symmetry, progress and cancel;
  - normalize, limit (tie groups dropped whole), prune, smooth, mirror, paste, radial and transfer, all lock-aware;
  - painter with 9 brushes and 5 falloffs, X-mirror and auto-normalize; one stroke = one undo step;
  - validation (`check_skin`) and the ±90° stress test (`collapse_hotspots`).
- Fixed a NaN in the BVH slab test for rays parallel to an axis (`Aabb::hits`).
- rig-engine: dual-quaternion skinning preview (`SkinMethod`, `deform_mesh_with`). Exports stay LBS.
- Renderer: per-vertex colour in `MeshVertex` and the shader, multiplied with the instance colour (heatmap).
- Studio Skin panel:
  - bind with a method picker on a worker thread (progress, cancel, stale results discarded); recompute selected bones; unbind; re-capture bind matrices; transfer;
  - cleanup operations; validation panel with stress test;
  - weight-paint mode: surface ray-pick, brush cursor, heatmap for the active bone or problems, bone locks;
  - paged weight table; envelope gizmos and editing; LBS/DQS toggle.
- Tests:
  - bw_skinning 25 (every method, determinism, fallbacks, cancel, rigid, masks, symmetry, operations, transfer, validation, bind baking and undo, painting);
  - rig-engine 3 DQS tests; render vertex-colour read-back;
  - `tests_m3.rs`: 11 Studio tests (Document skin operations, paint strokes and undo sync, heat ramp, surface hit, DQS, the background job, the headless panel);
  - `tests_m3_exit.rs`, the spec §14 exit criterion. Every method is bit-identical run to run, valid and binds the hands to the forearms. A symmetric bind → paint stroke → mirror → limit → normalize stays valid and left/right symmetric, with deterministic validation and stress test. All steps undo and redo exactly, the project round trip is lossless, and glTF and FBX re-import every vertex weight by bone name (within 2e-3) with nothing dropped.

## M4 - First interchange pipeline (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (327 passed, 0 failed suites), clippy `-D warnings` exit 0.

- ADR-0020 covers the round-trip harness, the glTF/FBX gaps that were closed, and the OBJ/STL importers. No new third-party crates.
- No silent drops:
  - the host `report_unexposed` reports animations, node tags/visibility, bone envelopes, rigid attachments, non-default symmetry and diagnostics that an exporter cannot see;
  - glTF primitive/skin extras and extensions and `skin.skeleton` go to the bag;
  - FBX user properties and unmapped material channels are kept as `fbx:*:props` and written back; only real leftovers are `FBX_EXTENSIONS_DROPPED`;
  - `FBX_SOURCE_REGENERATED` and `FBX_PROPERTIES_INVALID` are new report codes.
- New crate `bw_roundtrip`:
  - tolerance-aware diff of canonical IR JSON with structured, grouped differences;
  - `round_trip` through the registry for any format; silent-loss detection;
  - CLI `--round-trip <file>` (exit code 7 on silent loss).
- `docs/ROUNDTRIP_RESULTS.md`: golden matrix of 34 fixtures (glTF, Blender FBX, OBJ, STL) x {fbx, glb, gltf}.
  - glb/gltf: lossless for every source.
  - fbx: only reported extension-bag/provenance changes.
  - No silent loss.
- New `fmt_obj` and `fmt_stl` importers (in-house, geometry only) with plugin twins, fixtures and CLI conversion tests.
- The Blender `.fbx` / `_demo.fbx` fixtures are now tested against the `.expected.json` goldens and the header survey. The glTF comparator now checks rotation.
- FORMAT_CAPABILITY_MATRIX: the glTF, FBX, OBJ and STL rows are marked verified.
- Spec exit criterion "Documented round-trip tests and loss reports": met by the matrix golden plus the per-adapter fidelity reports.

## M5 - Specialized rigging workflows (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (462 passed), clippy `-D warnings` exit 0.

- ADRs 0021 (templates), 0022 (mechanical tools and rigid binding), 0023 (expressions and IR 1.3) and 0024 (test motion, preview pipeline and volume snap). No new third-party crates; `toml` is now also used by `bw_templates`.
- New crate `bw_templates`:
  - the `bonewrite.template/1` TOML format;
  - 13 built-in templates (arachnid, biped, bird, dragon, face, fish, generic_limbs, mech_arm, quadruped, robot, snake, tentacle, vehicle);
  - landmark fitting, a generator that emits one undo step through `rig_tools`, and the modular creature builder (`attach_group`).
- `bw_core::mech_tools`: wheel-from-travel, gear, coupled gears, belt, piston, suspension, hinge, repeat-along.
- `bw_skinning::rigid`: flood-fill rigid parts, one bone per island, also available as `Method::Rigid`.
- IR 1.3: `IrRig.expressions` and `Cmd::SetExpression`; `.bwskel` 1.1.
  - Expression evaluation (morph weights and bone offsets).
  - ARKit-52 preset list (verified against Apple's identifier list) and VRM 1.0 preset list.
  - A conservative preset mapper with a report.
  - glTF/FBX exports report `EXPORT_EXPRESSIONS_DROPPED`.
- `bw_rig_engine::motion`: 11 deterministic test motions, gait grouping (leg slope threshold 10 degrees so sprawling legs count), rest-pose check and T/A normaliser.
- Studio Workflows panel:
  - **Templates:** parameters, landmark placement by volume-snapped viewport click, viewport markers, generate, and attach module.
  - **Test motion:** playback, T/A buttons and the rest-pose check.
  - **Mechanical**, **Rigid parts** and **Expressions** sections.
  - The pose preview pipeline covers FK or motion, expressions, constraints and morphs, and never touches the document.
- Exit criterion "Demonstrate quadruped, bird, dragon, spider, robot, and vehicle workflows": met by `crates/app-ui/src/tests_m5_exit.rs`. Each workflow runs:
  template + placed landmark (mirror partner followed) -> bind (envelope, or rigid for robot/vehicle) -> family extras (dragon second head + jaw expression, vehicle wheel drivers, six-legged spider variant, plantigrade quadruped) -> test motions -> validate -> undo to empty / redo -> project, skeleton-file, glb and fbx round trips with reported drops.
- Not done in M5: egui_dock (deferred to M7 per the plan; done in M7, ADR-0033); baking constraints into exports (later).

## M6 - Plugin SDK and community formats (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (582 passed), clippy `-D warnings` exit 0.

- ADRs 0025 (one backend seam: `Adapter` / `PackageLoader`, data-only packages, unload/reload), 0026 (plugin store and `.rigplugin` packaging), 0027 (WASM tier, guest ABI `bonewrite-wasm/1`), 0028 (SDK and conformance suite), 0029 (worker-process isolation). New third-party crate: wasmtime 52.0.0 (`cranelift`, `runtime`, `std`; Apache-2.0 WITH LLVM-exception), recorded in THIRD_PARTY.md with its dependency tree.
- `bw_plugin_host`: every runtime goes through `Adapter`; added loaders are tried before the native one; packages whose kinds are all `rig_template`/`template_pack`/`export_preset` load without code.
- `bw_plugin_host::store`: install from a folder or `.rigplugin` zip (zip-slip, size and entry-count checks, staging), updates archive the old version, a failed update rolls back by itself, uninstall/enable/disable/rollback/approve/revoke without a restart, deterministic `pack`. Built-in ids are refused.
- `bw_plugin_wasm` + guest SDK `bonewrite_wasm_guest`: sandboxed importers, exporters and `script` plugins; the host reads and writes the files; fuel, memory, timeout and cancel limits; fresh instance per operation. Examples: ASCII PLY importer/exporter, mirror-bone-names script.
- `bw_worker` + `bonewrite-worker`: native packages run in a worker process when the executable sits next to the app (`bw_builtins::Isolation`); crash, hang, garbage output and timeout fail only that operation (`WORKER_CRASHED`, `WORKER_TIMEOUT`, `WORKER_PROTOCOL`) and the next operation restarts the worker.
- SDK: Rust and C format-plugin templates (the C one compiled with MSVC in the tests), the third-party BVH skeleton importer/exporter in its own Cargo workspace (only `bw_plugin_abi`), the data-only creature pack (centipede, bat), `bw_conformance` and `PLUGIN_GUIDE.md`.
- CLI: `bonewrite plugin list|inspect|install|uninstall|enable|disable|rollback|approve|revoke|pack|test`; conversions load enabled store plugins with their approvals; `--list-plugins` shows backend and isolation. New exit codes 8 (store) and 9 (conformance failed).
- Studio: store-backed plugin manager (install review with per-capability approval, enable/disable, approve/revoke, uninstall, roll back, isolation line), template packs join the Templates panel, Scripts menu (WASM scripts apply as one undo step).
- Exit criterion "A third-party developer can build and install an importer and exporter without changing core source code": met by `crates/cli/tests/m6_exit.rs`. The BVH (native) and PLY (WASM) examples are built outside the workspace, pass `bonewrite plugin test`, are packed and installed, and the unchanged `bonewrite` binary converts BVH -> glTF/BVH and PLY -> glTF; the creature pack installs and generates in the Studio (`tests_m6.rs`).
- Found by the conformance suite and fixed: the WASM PLY exporter did not report that mesh/node names are lost (`PLY_NAMES_DROPPED`).
- Not done in M6: package signatures and cross-process store locking (ADR-0026); live streaming of plugin log lines from the worker (they arrive with the result, and a crashing call loses them; ADR-0029); shipping `bonewrite-worker.exe` beside the app is a packaging task (M8). Lua stays behind the `lua` feature (ADR-0014).

## M7 - Automation and assistance (complete, 2026-12-22)

Gate: `scripts\gate.ps1`: check exit 0, test exit 0 (689 passed), clippy `-D warnings` exit 0.

- ADRs 0030 (proposal model, Stage A mesh analysis), 0031 (curve skeleton, chain classification, humanoid and region fits, ranking), 0032 (rigid and weight proposals, evaluation corpus, dev opt-level profile), 0033 (docking, egui_dock 0.23.0, the only new third-party crate).
- New crate `bw_autorig` (headless, deterministic, never edits a scene). Every analyser returns a `Proposal`: confidence (Low/Medium/High), metrics, evidence, warnings, a preview, and one `Cmd` that applies it as one undo step. Bad input returns an `AutoError` with a reason (`NoMesh`, `Unsuitable`, `TooLarge`, `Cancelled`).
- Stage A: mesh analysis (counts, welded islands, quality issues), symmetry plane, cross-section profile, ray casting and volume snapping (now shared with the viewport).
- Stage B:
  - curve skeleton from a geodesic level-set Reeb graph (loops capped by the island genus, elongation check);
  - chain classification (side, pairs, legs, arms/wings, head/tail/jaw, repeated chains);
  - humanoid landmark fit with the built-in biped template;
  - template fit to a selected region;
  - rigid mechanical parts (hierarchy, pivots, wheel/slider/hinge/ball joints);
  - weight proposals with influence regions.
- Evaluation: skeleton, rigid and weight scorers (deformation through the rig engine's own LBS path). A 9-item synthetic corpus with known answers: humanoid T/A, quadruped, snake, spider, bird, robot arm, vehicle, and a blob as the negative case.
  - `tests/corpus_m7.rs` runs in the gate: every item ranks its expected kind first and the blob stays Low; organic skeleton overall ≥ 0.967; rigid parts 5/5 with axis error 0°; weight coverage 1 with ≤ 0.24 % inverted triangles. For each winner it checks apply, validate, a manual rename and exact undo.
- `bw_autorig::suite::propose` runs several analysers at once (ranked proposals plus a reason for each analyser that produced nothing). It is shared by:
  - the Studio's Assist panel: Analyse button, mesh stats and quality issues, preview, Accept as one undo step, Dismiss, stale marking after edits;
  - the CLI: `--propose <all|list>` and `--apply <id>` (repeatable; the analysers run again after each apply, so `--apply rigid.parts --apply weights.auto` works), with JSON output and new exit code 10.
- Fails gracefully (exit criterion), tested at the top level: empty scene, point cloud, only degenerate triangles, non-manifold fan, out-of-range indices, size limits, cancellation. None panics or produces a High proposal.
- Found and fixed along the way:
  - the weight scorer inverted the inverse-bind matrices;
  - corpus parts broke into many islands below the grid cell size;
  - welded cap centres merged the robot arm's parts;
  - additive humanoid confidence let a quadruped outrank its own skeleton;
  - the blob scored High;
  - rigid binding of a true assembly was scored as a fallback;
  - the corpus runner took 416 s in debug; it now takes 27 s with `opt-level = 2` for the three numeric crates.
- Not done in M7:
  - Stage C learned models (out of scope);
  - the corpus has 9 synthetic items, not the spec's 30+ real assets (real assets arrive with import golden files);
  - Analyse runs on the UI thread with default limits (cancel is supported by the API, but the UI has no background job yet).

## M8 - Linux release and hardening (complete, 2026-12-23, v1.0.0)

Gates at 1.0.0: Windows `scripts\gate.ps1` and Linux `scripts/gate.sh` (container, Ubuntu 20.04) both check exit 0, test exit 0 (702 passed), clippy `-D warnings` exit 0.

- ADRs 0034 (local crash reporting), 0035 (performance at 1M triangles), 0036 (Linux packaging and CI). No new third-party crates; the AppImage tools are recorded under "Packaging components" in THIRD_PARTY.md.
- Workspace version bumped `0.0.1` -> `1.0.0`; the round-trip golden changed only in the exporter version string.
- Linux builds run in throwaway Docker containers (`packaging/linux/Dockerfile`, glibc 2.31) via `scripts/linux_docker.ps1`; the owner's WSL distributions are never touched. The first Linux run found one Windows assumption in a worker test (temp dir as a file's canonical parent), fixed in the test.
- Packages (`scripts/package_linux.sh`): `bonewrite_1.0.0_amd64.deb` (Depends `libc6 (>= 2.30)`, dlopened X11/Wayland/Vulkan libraries as Depends/Recommends) and `Bonewrite-1.0.0-x86_64.AppImage` (pinned, checksummed appimagetool 1.9.1 and type2-runtime 20251108), plus `SHA256SUMS`. Desktop entry, AppStream metainfo and `.bonewrite` MIME type validate.
- Install test (`scripts/linux_install_test.ps1`): fresh Ubuntu 20.04, 22.04, 24.04 and Debian 12 containers install, run, convert and remove the `.deb`, and run and convert with the AppImage. All four pass.
- Windows: `scripts/package_windows.ps1` writes `Bonewrite-1.0.0-windows-x86_64.zip` with its sha256.
- CI: `.github/workflows/ci.yml` (Windows gate and package, Linux container gate and package, four-distro install matrix). Written but not run on a hosted service (P0-8, owner).
- Application icon: the owner's artwork `assets/branding/bonewrite_icon.png`; `scripts/make_icons.ps1` generates 16-512 px PNGs and a `.ico`. Used by the Linux hicolor theme, the AppImage, the Windows zip and the Studio window (`bw_app_ui::window_icon`, tested).
- Crash reporting (`bw_crash`, ADR-0034): all three binaries write anonymous local JSON reports on panic, chaining the previous hook. The Studio shows a notice for pending reports or an unclean previous exit (Open crash folder, Copy report, Dismiss). There is no upload, because no endpoint exists. The lead replaced the subagent's `unsafe` hook restore with an `Arc`.
- Performance (`bw_bench`, ADR-0035) at 1,003,304 triangles, release, CPU skinning:
  - auto-weights 3.1 s (target < 60 s at 500k);
  - LBS 434-446 fps and DQS 89 fps (target 60 fps);
  - brush dab plus recolour: mean 10 ms, worst 22 ms (target < 50 ms);
  - open about 1.05 s (target < 10 s).
  - Fixes in `bw_skinning`: a reused BVH traversal stack and CSR sparse rows, which halved heat solving.
- Script fixes: gates exit with the number of failed steps and run tests with `--no-fail-fast`; desktop entry `Version=1.2` (Ubuntu 20.04's validator rejects newer versions); licence texts are also in `/usr/share/bonewrite/`, because minimal images drop `/usr/share/doc`; the package output folder only keeps the current run's packages, and the install test takes its files from `SHA256SUMS`.
- Not done in M8 (needs the owner or hardware):
  - hosted CI run (P0-8);
  - the GPU Studio on real Linux hardware (X11/Wayland);
  - package signing;
  - `.ico` embedded in the `.exe` files (M10 installers);
  - parallel heat stages and a 500-bone bench (ADR-0035).
- Placeholders to set before publishing: app id `org.bonewrite.Studio`, maintainer `maintainers@bonewrite.invalid`, homepage `https://bonewrite.invalid/`.

## M10 - Production hardening (complete, 2026-12-23, 1.0.0 release candidate)

Exit criterion met: the release candidate passes the platform and format test matrix (ADR-0042). Gates: Windows `scripts\gate.ps1` and Linux `scripts/gate.sh` (container, Ubuntu 20.04) both check exit 0, test exit 0 (762 passed), clippy `-D warnings` exit 0. `scripts\rc_run.ps1`: verdict PASS, 207/207 cases on all 9 columns (Windows zip; `.deb` and AppImage on Ubuntu 20.04, 22.04 and 24.04, and Debian 12).

- ADRs 0037 to 0042. No new crates. The Windows packaging tools (WiX 5.0.2, MS-RL; Windows SDK makeappx/signtool/rc) are listed under "Packaging components" in THIRD_PARTY.md.
- Accessibility (ADR-0037):
  - Dark, Light and High-contrast themes, a colour-blind-safe (viridis) heatmap palette, UI scale 0.75-2.0 and reduce motion, stored in `<data>/settings.json`. The file loads leniently and every bad value is reported.
  - Ctrl+O, Ctrl+Shift+S, Ctrl+, and arrow keys in the viewport.
  - AccessKit label tests. A screen-reader check by a person is still open (ISSUE-003).
- Windows installers (ADR-0038):
  - icon and version resources are embedded in all three `.exe` files (`build.rs`; a no-op on Linux);
  - an unsigned MSIX (`package_windows_msix.ps1`, optional `-CertPath`) and an MSI built with WiX 5 (`package_windows_msi.ps1`), with a Start-menu shortcut and the `.bonewrite` association.
  - WiX 6+ is not used, because its binaries require the OSMF EULA.
- Recovery (ADR-0039): 14 loader and recovery bugs fixed, among them:
  - unchecked sizes and counts;
  - missing buffers silently becoming empty meshes;
  - unknown entries ignored;
  - duplicate zip entries;
  - id overflow in `.bwskel`;
  - a damaged `session.json` dropped silently;
  - unreadable autosaves offered for recovery.
  
  A damaged optional section now loads without that section and with a report. A damaged required part fails with a reason. The suite `crates/project/tests/corrupt.rs` covers truncation at every offset, bit flips, structural, JSON and version damage, and zip bombs. The recovery window lists damaged sessions with their reason, **Open folder** and **Delete** (deleted only on click), and shows the warnings next to each recoverable session.
- Performance (ADR-0040): auto weights and LBS/DQS run in parallel with `std::thread::scope`. Ranges are fixed and joined in order, so results are bit-identical for any thread count (hash-checked at 9 and 500 bones). `BONEWRITE_THREADS` or `AutoSettings::threads` sets the thread count. Results at 1M triangles, 8 threads:
  - 9 bones: auto weights 3.1 s -> 1.85 s;
  - 500 bones (new bench scenario `--bones`): auto weights 13.5 s -> about 4 s, LBS about 770 fps, DQS about 300 fps.
  - Peak memory at 500 bones with 8 threads is 2.3 GB (1.3 GB with 1 thread).
- Background Analyse (ADR-0041): Analyse runs on a worker thread with a copy of the scene. The panel shows a spinner, the elapsed time and Cancel. An edit made meanwhile marks the result stale; a result for a replaced document is discarded; a worker failure is reported.
- Related fixes:
  - Esc during a weight-paint drag cancels the stroke, with no commit and no undo step. `cancel_stroke` had existed but was never called.
  - Studio crash reports are named `bonewrite-studio`, as ADR-0034 says.
- Docs:
  - `docs/USER_GUIDE.md`, `docs/CLI_REFERENCE.md` and a new `README.md`;
  - `crates/cli/tests/docs.rs` checks every flag, subcommand and exit code against `--help` and `lib.rs`;
  - `docs/RC_TEST_MATRIX.md`.
  - The docs ship in the zip, MSI, MSIX, `.deb` and AppImage, under `docs/`. Each package's contents were checked; the MSI was inspected with `msiexec /a`, which installs nothing.
- CI: the `linux-install` job runs the RC matrix and uploads the results as `rc-<distro>` artefacts.
- Not done in M10 (needs the owner or hardware):
  - a hosted CI run (P0-8);
  - macOS (M9);
  - the Studio on a real Linux GPU, and A750 render validation;
  - installing the MSI or MSIX;
  - a code-signing certificate and publisher name (`CN=Bonewrite Placeholder`; the MSI manufacturer) and confirming the identity `Bonewrite.Studio`;
  - a WiX v6+ decision;
  - a Narrator check (ISSUE-003);
  - package signatures.
- Known limits carried forward:
  - Cholesky factorisation is single-threaded;
  - deforming spawns threads on every call (no pool);
  - there is no cross-process store locking;
  - worker logs are not streamed live.
- Post-M10: the homepage is now https://bonewrite.com/ (owner, 2026-12-23) in the `.deb` control file and the AppStream `<url type="homepage">`. The maintainer address and the app id `org.bonewrite.Studio` are still placeholders.
- Post-M10 MSI test on the owner's Windows 11 Pro (2026-12-23, owner go-ahead): install exit 0; files, docs, Start-menu shortcut, `.bonewrite` association and the Installed-apps entry are present. The installed CLI converts a fixture, and opening the resulting `.bonewrite` through the association starts the installed Studio with the document. Uninstall exit 0 removes the program folder, association, shortcut and entry; user data in `%LOCALAPPDATA%\Bonewrite` is kept by design. Not tested: upgrade over an older version, and the MSIX (unsigned; needs a test certificate).
- Post-M10, P0-8 done (2026-12-23): the code is on GitHub (NMBR5sgit/Bonewrite, app in `standalone/`, workflow `.github/workflows/standalone-ci.yml`, copied there by `scripts/sync_repo.ps1`). The first hosted run, 51250448600, is green: Windows gate and packages 38 min, Linux container gate and packages 30 min, and install tests on Ubuntu 20.04, 22.04 and 24.04 and Debian 12, with the RC matrix artefacts at 207/207 PASS for every `.deb` and AppImage. The repository uses SHA-256 object IDs, so `actions/checkout` must be v6.0.3 or later (v7 is used); v4 fails with `couldn't find remote ref <64-hex>`.
- Post-M10 publisher (owner, 2026-12-23): Lee Weaver is the MSI Manufacturer, the MSIX `Publisher="CN=Lee Weaver"` and `PublisherDisplayName`, and the `CompanyName` in all three `.exe` version resources. The `.deb` Maintainer is `Lee Weaver <98245427+NMBR5sgit@users.noreply.github.com>` (GitHub no-reply). A code-signing certificate for the MSIX must have the subject `CN=Lee Weaver`. The app id `org.bonewrite.Studio` is unchanged.
- Post-M10 app id (owner, 2026-12-23): `org.bonewrite.Studio` -> `com.bonewrite.Studio` (reverse-DNS of bonewrite.com, which the owner holds). Changed in the desktop entry, AppStream metainfo, MIME package and hicolor icon names (`package_linux.sh` APP_ID) and the install-test paths. The Windows MSIX identity `Bonewrite.Studio` is separate and unchanged. No publishing placeholders remain.

## 2026-12-23: 1.1 formats and MCP server: DONE

Owner request: an MCP server, and every 3D format that can be used without onerous licensing.

### Done
- MCP server `bonewrite-mcp` (`crates/mcp`, ADR-0044): stdio JSON-RPC, protocol `2026-07-28` plus `2025-11-25`, `2025-06-18`, `2025-03-26` and `2024-11-05`. Tools `list_formats`, `inspect_model`, `analyse_model`, `rig_model`, `convert_model`, `check_round_trip`. `--allow-dir` confines paths; `overwrite`/`force` guard writes; `detail` (`summary` default or `full`) bounds response size. `docs/MCP.md`.
- Core `merge_meshes` (`Cmd::SetNodeMesh`, part ranges under `bonewrite:merged_parts`), so a multi-part model rigs as rigid parts.
- New formats, all in-house and MIT/Apache-compatible:
  - 3MF importer (ADR-0043, `quick-xml`);
  - PLY importer and exporter (ADR-0045);
  - OBJ and STL exporters (ADR-0046; supersedes the import-only notes in earlier ADRs);
  - BVH importer and exporter, motion kept in `bvh:animation` (ADR-0047);
  - COLLADA DAE importer with skins and morphs (ADR-0048; closes ISSUE-004 and R-13).
- glTF exporter: a mesh on no node is written on a new root node (`GLTF_MESH_PLACED`) instead of being lost silently.
- MSIX: the MCP alias is a second, hidden application `Bonewrite.Mcp` (one execution alias per application). The MSI, zip, `.deb` and AppImage (`mcp`) ship `bonewrite-mcp`; the Linux install test makes a real `tools/call`.
- 3MF fixture test compares ZIP entries, not bytes: the zip crate writes the host OS into the central directory, so the bytes differ between Windows and Linux.
- Gate: Windows check/test/clippy exit=0, 944 tests passed; Linux container gate 944 passed. RC matrix 336/336 on the Windows zip and on the `.deb` and AppImage on Ubuntu 20.04, 22.04, 24.04 and Debian 12. MSI and MSIX build.
- johnny5.3mf (owner's model, a 58-part print plate) through the release MCP server: import 0.3 s; 57 meshes merged; `rigid.parts` (medium, 58%) gives 113 bones and 1 skinned mesh; exported to `.bonewrite`, GLB and FBX, each re-imported clean.

### Not done
- DAE and 3MF exporters. COLLADA animations and textures, and 3MF materials, are reported Dropped (ABI v1).
- glTF/FBX export drops constraints and bone properties (reported; ABI v1).
## 2026-12-23: Textures and animation clips: DONE

Owner request: texture support end to end, then animation authoring in the Studio, then ship.

### Done
- **IR schema 1.4 and plugin ABI v2** (ADR-0049).
  - The IR gains images, texture references with sampler, UV set and transform, material extras, and typed `IrAnimationClip`s. Projects from 1.3 migrate on load.
  - `RIG_API_VERSION 2` appends 12 host functions and still loads v1 plugins. A v2 exporter reports its own losses.
  - Spec section 9.7 still says version 1. The spec is not edited, so the plugin-abi and canonical-scene skills record the change instead.
- **Formats:**
  - glTF reads and writes all PBR texture slots and animation: TRS and morph weights, step, linear and cubic spline. Reparented targets are baked.
  - FBX reads and writes textures and animation stacks. Channel order is recorded in `bonewrite_channel_order`, so a round trip compares by position.
  - OBJ/MTL and PLY read and write textures; DAE and 3MF import them. DAE maps bound UV sets to IR set indices.
  - BVH motion is a typed clip, and old `bvh:animation` projects still export.
  - STL stays on v1.
- **Viewport:** textured shading (ADR-0050, `image` 0.25 with PNG and JPEG only; it was already a dependency through eframe). Decoding runs on a worker thread with a per-image cache, samplers, alpha modes and emissive, plus a **Textures** toggle.
- **Automatic weights:** a continuous influence limit (`ops::limit_continuous`). On Nora, edges with a weight jump above 0.2 fell from 3,505 to 23.
- **Rig engine:** `sample_clip` evaluates clips, and `bake_motion` / `animate_scene` turn the procedural test motions into seamlessly looping clips. The automatic choice order is walk, tail_sway, wing_flap, wheel_spin, hinge_sweep, idle.
- **CLI and MCP:** the CLI gains `--animate auto|<list>`, `--fps` and `--loops` (exit 10 on failure), and the MCP server gains `animate_model`.
- **Studio:**
  - **Timeline panel:** clip picker, play, pause, stop and step, loop, speed and scrubbing, with node-local overrides in the viewport.
  - **Clip commands:** bake, rename and delete are undoable through the new `Cmd::SetClip`, and they survive the undo journal. `Space` plays and pauses.
  - **Saved layouts:** a layout now records the panels it knew about (`known`). A panel added in a later version, such as Timeline, opens once in an existing layout. A panel the user closed stays closed.
- **Docs:** USER_GUIDE, CLI_REFERENCE, MCP.md, FORMAT_CAPABILITY_MATRIX, PLUGIN_GUIDE and ARCHITECTURE are updated, and `CHANGELOG.md` is new. ROUNDTRIP_RESULTS is re-blessed: every change is reported, and FBX step channels come back as held linear keys (Approximated).
- **Gate:** Windows check/test/clippy exit=0 with 1,090 tests; the Linux container gate passed 1,089 tests before the final layout fix and test. The MSI builds, and an administrative extract runs `bonewrite --animate`.
- **Real models**, rigged and animated by the release MCP server, then played back in Blender 5.3 from the GLB's own actions:
  - **Nora** (985,953 vertices): Walk (1.2 s, 15 channels) and Idle (4 s, 7 channels).
  - **The cowgirl model:** Walk.
  - **Johnny5:** a print plate of rigid parts, so the automatic choice is Hinge sweep (3 s, 31 channels).
  - **Textures** render in Blender and in the Studio.
  - **Studio playback** was checked live: Nora walks after Play, at 30 ms a frame.

### Not done
- Keys cannot be edited by hand (no key insert or move, no auto-key). Clips come from baking or import.
- The viewport does not draw normal, occlusion or metallic-roughness maps, and blended parts are not depth-sorted.
- BVH writes every joint in ZXY order (reported); the source rotation order is not kept.
- The MSI was not installed on this machine: a per-machine install needs a UAC prompt that the owner must accept.
## 2026-12-23: Release 1.1.0 and installer tests: DONE

Owner request: update the spec, set the version to 1.1.0, test the MSI and MSIX installs on this machine, and hand Linux desktop testing to an agent on another PC.

- **Spec:** at the owner's request, §9.6 now shows `api_version = "2"`, and §9.7 shows `RIG_API_VERSION 2` and `RIG_API_VERSION_MIN 1` and lists the 12 v2 functions. ADR-0049 notes the change.
- **Version 1.1.0:** set in the workspace version, the README, the USER_GUIDE and the CLI_REFERENCE. The CHANGELOG section is dated. ROUNDTRIP_RESULTS was re-blessed; the only change is the FBX exporter's creator string.
- **Gate:** Windows check/test/clippy exit=0, with 1,090 tests.
- **MSI:** per-machine install, with a UAC prompt approved by the owner.
  - The uninstall entry shows Bonewrite 1.1.0, publisher Lee Weaver.
  - The Start-menu shortcut and `.bonewrite` association were added.
  - The installed CLI bakes Walk.
  - Double-clicking a project opens the installed Studio, textured with its skeleton, and the Studio exits cleanly.
- **MSIX:**
  - Signed with a 30-day self-signed `CN=Lee Weaver` test certificate, which was trusted in LocalMachine\TrustedPeople with the owner's approval.
  - `Add-AppxPackage` succeeded (Status Ok, 1.1.0.0). The Studio launched through its app identity, and the `bonewrite`/`bonewrite-mcp` aliases report 1.1.0.
  - Removed afterwards, so the MSI is the one installed copy.
  - A real release still needs a CA-issued `CN=Lee Weaver` code-signing certificate.
- **Linux:** the `.deb` and AppImage install-test passes on Ubuntu 20.04, 22.04 and 24.04 and Debian 12.
- **Not done here:** Linux desktop GPU, Orca screen reader, Linux benchmarks and the Intel Arc A750. These are handed off to an agent on a Linux PC (handoff bundle outside the repo).- **Arch Linux** (owner request, ADR-0051): `bonewrite-1.1.0-1-x86_64.pkg.tar.zst` repackages the `.deb`'s binaries with `makepkg` in a clean `archlinux:latest` container (`scripts/package_arch.ps1`, CI job `arch`). The install test passes: `pacman -U` resolves the dependencies, the CLI/MCP/convert/animate checks pass, the desktop and licence files are present, and `pacman -R` leaves nothing. namcap's "may not be needed" warnings cover libraries loaded at run time (dlopen) and are expected.

## 2026-12-24: Help system and tutorials: DONE

Owner request: a help system in the Studio and documentation that teaches users how to use Bonewrite.

- **Tutorials:** `docs/GETTING_STARTED.md` explains rigging in plain words, has a glossary and nine tutorials (open a model, automatic character rig, animate and export, templates, rigid machines, weight painting, saving and recovery, command line, MCP). Every package now ships it, and the README and user guide link to it.
- **In-app help (ADR-0052):** a Help menu, F1 context help (panel under the pointer, then the focused panel), a ? button per panel (`TabSpec.help`), and a searchable help window rendering the bundled guides with an in-house Markdown subset (no new crates). Also a Keyboard shortcuts window driven by the single `SHORTCUTS` table used for dispatch, an About window with the third-party licences, and Getting started at first start with "Show at startup".
- **Fixed:** Ctrl+Shift+Z could undo instead of redo (egui ignores an extra Shift; redo is now checked first).
- **Docs folder:** on Linux the help looks in `/usr/share/doc/bonewrite/docs`, where the packages put the guides.
- **Gate:** check/test/clippy exit=0, 1,128 tests (37 new help tests).
- **Not yet checked on screen:** the help windows were tested headlessly through egui and AccessKit.
## 2026-12-24: Version 1.2.0 (help release) and test hang fix: DONE

Owner request: rebuild the Linux handoff bundle and upgrade the install on this PC.

- **Version 1.2.0:** set in the workspace, README, USER_GUIDE, CLI_REFERENCE and the example plugin lockfiles. CHANGELOG `## 1.2.0 (2026-12-24)`. ROUNDTRIP_RESULTS re-blessed; only the FBX exporter's creator string changed.
- **Fixed, intermittent test hang:** the bw_render GPU tests each create a wgpu instance and device. Run in parallel, about one run in six never finished, spinning one core; this stalled one gate for 90 minutes. The six stuck tests were all texture renders. Every GPU test now holds a shared lock (`tests::gpu_lock`). Before the fix: 1 hang in 6 parallel runs. After: 0 in 20.
- **Gate:** check/test/clippy exit=0, 1,128 tests.
- **Packages:** MSI, portable zip, `.deb`, AppImage and Arch package 1.2.0. The install tests pass on Ubuntu 20.04, 22.04 and 24.04 and Debian 12 (rc matrix 336/336 for the `.deb` and the AppImage), and on Arch (pacman -U, checks, pacman -R).
- **This PC:** the MSI upgraded 1.1.0 to 1.2.0, with a UAC prompt the owner approved. There is one uninstall entry (1.2.0, Lee Weaver), the guides including GETTING_STARTED.md are in `docs\`, the `.bonewrite` association is kept, and the installed CLI bakes Hinge sweep.
- **Not published:** no v1.2.0 GitHub release yet, so the AUR recipe still installs 1.1.0.
## 2026-12-25: M11a VRM 1.0 / 0.x and plugin ABI v3: DONE

- Plugin ABI v3 (ADR-0053): `scene_get_rig_json` / `scene_set_rig_json`, a versioned rig-data JSON channel (`bonewrite.rig/1`, docs/RIG_DATA_JSON.md). v1/v2 plugins unchanged.
- VRM (ADR-0054) in the glTF plugin (now ABI v3): import of VRM 1.0 and 0.x (humanoid -> bone `standard_map`, expressions -> IrExpression, 0.x thumb/preset/weight migration following UniVRM), spring bones / constraints / look-at / first person / MToon kept with symbolic node references; `.vrm` export with meta from the user (never guessed) and a validator (required bones, hierarchy, scale, +Z facing, T-pose, ground).
- Fixed: root-extension node indices went stale on glTF round trips; shared skin joints resolve to the largest skin (VRM_SHARED_JOINTS).
- Studio VRM panel: undoable VRM 1.0 meta editor plus readiness list; Getting started tutorial 10.
- Validated locally on the official samples Seed-san and VRM1_Constraint_Twist_Sample (VRM Public License 1.0, not committed).
- Fixed two flaky tests: `bw_mcp` (parallel tests shared a temp directory) and the app-ui crash-marker test (a reused process id found an earlier run's report).
- Gate: check/test/clippy exit 0, 1,163 tests passed.
- Known gap: meshes bound to duplicated shared-joint copies do not follow spring/constraint bones (needs skin merging).
## 2026-12-25: M11b Retargeting and resampling: DONE

- ADR-0055. `bw_rig_engine::retarget`: bone map (overrides, humanoid `standard_map`, names, structure, trailing digits), rest-relative world rotation transfer with a matched left/up/forward frame per rig (mirrored rigs handled), root motion scaled by hip height, unit conversion, BVH End Sites for end bones, IK targets keyed onto their chain ends; `resample_clip` at a fixed rate.
- Surfaces: CLI `--retarget`, `--retarget-options`, `--resample`; MCP tool `retarget`; Studio Retarget panel (one undo step); Getting started tutorial 11.
- Verified visually: walk_cycle.bvh onto a real A-pose character rendered in Blender (upright head, arms hanging and counter-swinging). The first attempt failed this check (mirrored rig frames); the regression test is `bvh_walk_onto_a_mirrored_a_pose_rig_keeps_world_directions`.
- Fixed the `walk_cycle.bvh` fixture: its knees bent backwards.
- Gate: check/test/clippy exit 0, 1,193 tests passed.
- Limits (reported): no foot locking or contact solve, no twist distribution, fingers by name only, scale/node/morph channels not retargeted.
## 2026-12-25: M11c Constraint/IK export and engine export profiles: DONE

- ADR-0056: glTF keeps every IR constraint losslessly (Bonewrite extras with symbolic refs) and maps aim/rotation/roll to VRMC_node_constraint; FBX plugin moved to ABI v3 and writes/reads Aim, Position/Rotation/Scale From, Parent-Child and Single Chain IK constraints plus RotationMin/Max limits (layouts verified against ufbx 0.11.8); everything else reported.
- ADR-0057: export profiles `unity`, `unreal`, `godot`, `web`, `generic` applied to a copy (deform-only, influence limits, single root, Godot humanoid names, name sanitising, humanoid checks, import-settings advice; facts cited from the engines' docs). User presets in `<user data>/export-profiles`. CLI `--profile` / `--export-profile` / `--list-profiles`, MCP `list_profiles` + `profile` argument, Studio Export tab with preview; Getting started tutorial 12.
- Checked in Blender 5.3: girl model through the unreal (FBX) and godot (GLB) profiles: single root, IK bones removed, <= 4 influences, upright in world space.
- Fixed the flaky `bw_crash` test (PID-reused temp dir).
- Gate: check/test/clippy exit 0, 1,239 tests passed.
- Investigated a reported extra mesh: the Icosphere is Blender's glTF bone display shape, not scene data. Real bug found and fixed: FBX re-import split unweighted root bones (IK targets) into separate skeletons; roots now carry `bonewrite_skeleton_index` and are merged on import (gate 1,240 tests).
## 2026-12-25: M11d USD (UsdSkel): DONE

- ADR-0058: new in-house USDA reader/writer and USDZ packager (formats/usd, ABI v3); no OpenUSD crate (openusd 0.9 needs Rust 1.96, pre-1.0, TOST-1.0 files). Binary USDC rejected with USD_USDC_UNSUPPORTED.
- Export: SkelRoot per skeleton, UsdSkel binding, weights, blend shapes, SkelAnimation clips, UsdPreviewSurface materials, GeomSubsets; rig data in customLayerData 'bonewrite' and restored on import. Import: Xform/Mesh/UsdSkel/materials, upAxis/metersPerUnit conversion, local sublayers/references flattened, other arcs reported.
- glTF exporter now reports GLTF_SKIN_REROOTED (was silent when a skinned mesh sat under a scaled parent).
- Validated: usdchecker (usd-core 0.26.11) 0 errors on all sample exports and on the girl model; Blender 5.3 USD import of girl.usdz renders the walk clip correctly.
- Gate: check/test/clippy exit 0, 1,257 tests passed.
## 2026-12-25: M11e URDF/SDF: DONE (M11 planned items complete)

- ADR-0059: new fmt_urdf plugin (ABI v3) on the existing quick-xml dependency. Import URDF and SDF 1.6-1.9 models: links -> bones (Z-up -> Y-up), revolute/continuous -> hinge, prismatic -> slider, fixed, ball, mimic -> driver; other joint kinds, collisions, inertials and extra XML kept in extensions and written back; visuals rigidly bound; primitives tessellated deterministically; STL/OBJ/DAE meshes via the host, package:// and model:// resolution; xacro rejected. Export .urdf and .sdf (1.9) with sibling OBJ meshes; skinning/animation/morphs reported.
- Validated with yourdfpy 0.0.60: link/joint counts, types, limits, mimics equal; FK of every link agrees to 1.1e-16; exports pass URDF.validate(). Rover fixture checked in Blender via GLB. SDF had no external validator (sdformat bindings not on pip).
- Gate: check/test/clippy exit 0, 1,279 tests passed.- CI (Linux) failed on the round-trip golden: a max-delta printed at full precision differed by one ulp between Windows and glibc libm. Golden now prints deltas with 6 significant digits (.6e); re-blessed, verified identical on Windows and WSL Ubuntu 24.04.
- Still failing in the CI glibc 2.31 container: example values in the golden had the same last-bit noise. Example floats are now rounded to 9 significant digits; verified by running the matrix in the CI container image locally (WSL Docker).

## 2026-12-25: M11f COLLADA and 3MF export: DONE

- ADR-0060: COLLADA 1.4.1 writer (geometry, common-profile materials and textures, skin and morph controllers, JOINT hierarchy, animations and clips) and COLLADA animation import, so clips round-trip; 3MF Core 1.3 writer (mm, Z-up, objects/components/build items, base materials, PNG/JPEG base-colour textures via the materials extension; rig data reported dropped).
- Fixed during testing: 3MF writer reordered vertices silently; original order kept, parts_plate.3mf round trip now lossless.
- Validated: lib3mf 2.5.0 strict reader on 41 exports, no warnings; COLLADA exports pass the 1.4.1 XSD and load in pycollada strict mode. Blender 5.3 has no COLLADA importer.
- Gate: check/test/clippy exit 0, 1,300 tests passed; golden matrix verified in the CI Linux container.
## 2026-12-25: M11g Tier 3 imports (PMX/PMD + VMD, X3D/VRML, Alembic): DONE

- ADR-0061 PMX 2.0/2.1, PMD, VMD import (fmt_pmx; encoding_rs added): bones, CCD IK with limits, hinges, append drivers, BDEF weights (SDEF/QDEF linear, reported), vertex morphs, group/bone morphs as expressions, materials; physics/display frames/camera kept in extensions. Facts cross-checked between the PMX 2.1 spec text, saba and three.js; three.js cross-check matches.
- ADR-0062 X3D (XML, ClassicVRML, JSON, gzip) and VRML97 import (fmt_x3d): geometry nodes, primitives, DEF/USE, materials, textures, Inline, UNIT, HAnim skins and VRM humanoid mapping, interpolator clips. Validated with x3d.py and Blender's Web3D extension.
- ADR-0063 Alembic (Ogawa) import (fmt_abc, in-house reader): xforms and animation, PolyMesh/SubD cage, normals/UVs/colours, face sets, point caches as one frame or exact blend-shape playback; HDF5 rejected. Compared against Blender 5.3's Alembic importer on five generated fixtures; fuzzed truncation/corruption.
- Spec rows also list PMX and Alembic writers: not done (follow-up gaps).
- Gate: check/test/clippy exit 0, 1,371 tests passed; conformance and new crates verified in the CI Linux container.
## 2026-12-25: Release v1.2.0 published

- GitHub release v1.2.0 (owner approved), tag on 39bb57a, assets: MSI + .sha256, .deb, AppImage, Arch package, SHA256SUMS, SHA256SUMS.arch (checksums verified before upload). Later work stays under Unreleased.
- AUR recipe regenerated for 1.2.0 from the published SHA256SUMS; built and install-tested in archlinux:latest (via WSL Docker). Not pushed to the AUR: registration still paused.

## 2026-12-25: M11 gaps: PMX/VMD export, Alembic export, learned auto-rig slice 1, FBX ancestor fix, Studio viewport fix

- ADR-0064 MMD export (fmt_pmx): .pmx writes a PMX 2.0 model, .vmd a motion (one clip); PMD stays read-only; smallest index sizes the spec allows.
- ADR-0065 Alembic (Ogawa) export (fmt_abc, in-house writer): mesh cache baked with the rig engine (clip sampling, constraints, morphs, skinning); skeletons and skins are baked into vertex samples, not written (ABC_SKELETON_BAKED); Blender 5.3 import matches within 2.8e-6 m.
- ADR-0066 accepted with option B' (bring your own model): bonewrite.suggestion/1 JSON intake (crates/autorig/src/learned.rs), CLI --suggest/--use-suggested-weights, MCP suggestion_json, Studio Assist panel; no model or ML runtime shipped. Slice 2 needs an owner decision.
- FBX: constant baked armature ancestors are composed as static, so Blender demo FBX root-bone animation is no longer dropped (0.78 m error -> < 1e-5 m).
- Studio viewport (owner report: johnny5.3mf showed only template landmark spheres): File > Open / Ctrl+O uploaded meshes from the previous document's view (0 vertices, never drawn), and dropped files were ignored. render_viewport now evaluates first; drops open the file. New headless GPU test tests_viewport_gpu.rs fails without the fix (15,461 px differ) and passes with it.
- GPU tests had been skipping silently in the CI container (default limits above llvmpipe's, and a wgpu-hal debug-label panic on old lavapipe); they now use the adapter's limits and no DEBUG flag, and run on llvmpipe.
- Round-trip golden gained abc/pmx/vmd columns; all 588 existing cells unchanged.
- Gate v54: check/test/clippy exit 0, 1,421 tests passed (v52's one m6_exit failure did not recur alone, in v53 or v54).
## 2026-12-26: Place on grid (ADR-0067); Open dialog filter test

- Owner report: downloaded models sit under the grid. Measured: Johnny 5 (glb and wrl) lies at y -175.2..-50.9 in the source file; Blender places it identically, so the data is the file's.
- ADR-0067: core placement (crates/core/src/placement.rs) as one undoable Cmd "Place on grid" / "Place on ground": drawn rest-pose bounds; offsets root nodes, node-less skeleton roots (rest/bind, pivots), root translation keys, world-space constraint targets and path points, world-space symmetry plane; unreadable data named in notes; refusals PLACE_EMPTY, PLACE_NODE_CYCLE, PLACE_UNSHOWN_SKIN, PLACE_CLIP_NAME_DUPLICATE, PLACE_OFFSET_INVALID.
- Studio: Edit > Place on grid / Place on ground; non-modal "Off the grid" notice after opening an imported file (never automatic; setting, default on). CLI --place-on-grid with a run-report entry. MCP unchanged (no scene-edit tools there).
- Johnny 5 after placing: y 0..124.259, centred; confirmed in Blender 5.3.
- Test: the Open dialog filter lists every built-in import extension (glb, wrl, ...); the owner's missing-files report is still open.
- Gate v55: check/test/clippy exit 0, 1,447 tests passed; core/app-ui/cli also pass in the CI Linux container.
## 2026-12-26: Learned auto-rig slice 2: suggester plugins (ABI v4)

- Owner approved slice 2. ADR-0066 gained "Implementation (slice 2)": RIG_API_VERSION 4 appends RigSuggesterV1 { suggest(RigHost*, const RigScene*, mesh, options_json, out_suggestion_json), options_schema_json } and rig_get_suggester, kind bit RIG_KIND_SUGGESTER (1 << 11). RigHost unchanged. The output goes through slice 1's bonewrite.suggestion/1 intake only.
- Suggesters run only in bonewrite-worker (new Suggest request / Suggested event; protocol version unchanged, additive); the in-process loader and the wasm tier refuse them. Crash, panic and hang become WORKER_CRASHED / WORKER_TIMEOUT report entries. Manifest [suggester] model_licence / model_sha256 shown by plugin inspect and the Studio install review.
- v3 plugins load unchanged; v4 plugins are refused by a v3 host before any call. No model shipped; reference echo suggester (plugins/examples/echo-suggester) is the SDK example and the conformance test. MCP unchanged (running plugins from MCP would be a new trust decision).
- Surfaces: CLI suggester flags, Studio Assist "Run suggester", conformance checks for the kind.
- Fixed before commit: the Studio and CLI suggester tests built the worker binary and the echo cdylib in one cargo command with --bin, which skips the cdylib; they passed only when another test had built it. Split into two builds; verified from a clean target in the CI container.
- Spec section 9.7 still describes ABI v3 (not edited; needs the owner's go-ahead).
- Gate v57: check/test/clippy exit 0, 1,474 tests passed; C header check OK (api 4); changed crates pass in the CI Linux container.
## 2026-12-26: In-house .blend import (ADR-0068)

- Owner decision: in-house reader only, no Blender at runtime (optional Blender mode rejected). No Blender code used; parsing goes through the file's own SDNA.
- fmt_blend: old 12-byte and new 17-byte headers, new BHead layout, gzip (flate2, existing) and zstd (ruzstd =0.9.1, MIT, new THIRD_PARTY row). Reads objects, all three mesh layouts, UVs, colours, custom normals when stored plainly, armatures, vertex groups, rigid bone parents, shape keys, actions incl. 4.4+ layered actions, Principled materials with packed or // textures, and IK / copy transforms / damped track bone constraints (IK approximate). Modifiers, drivers, NLA, other constraints, linked libraries, particles, curves etc. reported by name.
- Verified on Blender 2.78-4.4 Khronos scenes (tests skip when the downloaded files are absent; not committed) and 10 committed CC0 fixtures from Blender 5.3 with Blender's own .glb next to each: max error <= 7.2e-6 (RobotExpressive 2.4e-4). Owner's GirlsInAction.blend (read-only): 15 meshes, 15 skeletons, 15 clips, 280,770 vertices; error vs Blender's glTF 1.1e-5 (1.1e-3 only on 4,755 vertices with up to 7 influences, which glTF caps at 4).
- Gaps: encoded custom normals, IK bend/pole matching, modifier/driver evaluation, easing modes read as linear, no export.
- Gate v58: check/test/clippy exit 0, 1,498 tests passed; round-trip table unchanged (714 cells); changed crates pass in the CI Linux container.
## 2026-12-26: Batch export (ADR-0069)

- Spec Export & Validate: batch export of several characters/variants and one rig to N formats. Before: one input per run; CLI, Studio and MCP each had their own profile+export+report code.
- crates/builtins/src/batch.rs: export_one is now the single export path (Studio Document::export, CLI, MCP); target lists, presets, name patterns ({name}_{profile}.{ext}), input collection, stepped BatchRun with a combined BatchReport; one failing input or target does not stop the rest.
- CLI: repeatable --import (files, folders, wildcards in the file name), --target with --export-profile/--exporter/--export-options, --targets, --out-dir, --name-pattern, --overwrite (--force keeps its meaning). Studio: Export targets section and Export all; File > Batch export... with progress and cancel (one step per frame). Target list saved in the project under bonewrite:export_targets (schema bonewrite.export-targets/1), not written to other outputs. MCP batch_export under the server's path rules (no wildcards).
- No scene variants exist in the IR; none invented (several inputs x targets cover it).
- Gaps: no recursive folder scan, sequential outputs, Studio file pickers untested by the harness.
- Gate v59: check/test/clippy exit 0, 1,524 tests passed; round-trip table unchanged; changed crates pass in the CI Linux container.
## 2026-12-26: ZIP model archives (ADR-0070)

- Spec: open ZIP (mesh + textures) like Mixamo accepts; batch import of a folder for inspection.
- crates/builtins/src/archive.rs: .zip is importable everywhere batch::import_one is used (CLI, MCP, Studio, Batch export, retarget motion reader). The chosen model's archive level is extracted to a private temp folder (removed by a guard, also on panics) and imported through the normal registry, so sidecars resolve like files on disk; unresolved images are filled from elsewhere in the archive by file name (ZIP_IMAGES_FROM_ARCHIVE). Deterministic model choice (rig formats first, shallow, scene.*, format order, path); Studio picker when several; CLI --zip-entry.
- Untrusted-archive rules: traversal/absolute/drive/NUL paths refuse the archive; symlinks, hidden, executables, encrypted, other compression, Windows-invalid names, duplicates, RAR/7z/tar and zips nested deeper than one level are skipped and reported; limits 20,000 entries, 2 GiB total, 1 GiB per entry, 512 MiB nested, 200:1 ratio; sizes checked against headers.
- CLI: a folder, a wildcard or several --import without --target is a batch inspection (reports, writes nothing).
- Owner's 43 archives (read-only): 39 import. Failures: woman-pose-art.zip (glTF requiring KHR_texture_transform rejected by the gltf crate's validation: our bug, fix next), bom39-vivi.zip (model two zips deep), two archives holding only RAR5 files.
- Gate v60: check/test/clippy exit 0, 1,540 tests passed; changed crates pass in the CI Linux container (347 tests).
## 2026-12-26: glTF extensionsRequired fix; two-level nested zips

- Fixed: glTF files listing KHR_texture_transform in extensionsRequired (valid, e.g. Blender 5.1 exports) were rejected by the gltf crate's validation before the reader, which handles the extension. The reader now loads without validation, runs the crate's own validation and ignores only extensionsRequired errors for extensions it reads (allow-list: KHR_texture_transform); other required extensions still fail with GLTF_PARSE. Enabling the crate feature was rejected: it moves the transform out of the raw map the reader uses and would silently drop it.
- ZIP: two nesting levels (ADR-0070 amendment), all nested archives held in memory capped at 1 GiB (ZIP_LIMIT_NESTED_MEMORY); a third level is still skipped.
- Owner's archives: 41 of 43 import; the other two contain only RAR5 files (not supported).
- Gate v61: check/test/clippy exit 0, 1,544 tests passed; round-trip table unchanged; changed crates pass in the CI Linux container.
## 2026-12-26: Foot locking in retargeting (ADR-0071)

- Gap from ADR-0055. bw_rig_engine::foot_lock::lock_contacts runs last in retarget_clip at the clip's key times. Contact: height <= 0.05 leg lengths above ground + ankle rest height and speed <= 0.5 leg lengths/s, release at 2x, minimum 0.1 s; ground defaults to the lowest rest joint (y = 0 after Place on grid). Pin at the contact's mean position; existing two-bone IK (now public solve_two_bone, constraint unchanged) with the pole from the animated knee; 3-key smoothstep blends; baked as ordinary keys, IK follower controls re-keyed.
- Off by default; off output bit-identical (golden hashes, engine and CLI, checked on x86_64 Windows). Options via Studio Retarget > Foot locking, CLI --retarget-options foot_lock, MCP retarget options.foot_lock. Report: per-effector contacts, locked/blended frames, max correction, clamped frames, sliding before/after.
- Measured: synthetic walk 6.8 cm -> 5e-8 m; BVH fixture right foot 10.6 cm -> 0.55 cm (90% humanoid), 12.4 cm -> 1.96 cm (A-pose), remainder from clamped near-straight stance keys.
- Gaps: no pelvis drop, no contacts across loop points, flat ground only, Studio locks only during retarget.
- Gate v62: check/test/clippy exit 0, 1,554 tests passed; changed crates pass in the CI Linux container (536 tests).
## 2026-12-26: Merge skeletons that share joints (ADR-0072)

- Gap recorded in ADR-0054 (VRM, joints shared by several skins): the glTF reader built one skeleton per skin, duplicating shared joints and their channels.
- glTF/VRM import (default on, importer option merge_skeletons=false to turn off): skins sharing a joint node become one skeleton (union of joints, stable order; single-skin groups keep the old order); each skin keeps its own IBMs (GLTF_SKIN_IBM_DIFFERS when they differ); GLTF_SKINS_MERGED reported.
- bw_core::skeleton_merge: name-path based merge with rest/bind/property checks (1e-5) and refusal reasons (transform, properties, animation conflicts, constraints, extensions); every bone reference remapped; undoable Cmd::ReplaceSkeletonSet. Studio Edit > Merge skeletons, CLI --merge-skeletons (before --place-on-grid). No MCP tool (ADR-0067 rule).
- Tests: deformation within 1e-6 of the unmerged import at several times; glb/fbx/usda re-import. Round-trip table unchanged.
- Owner files: johnny-5.glb has no skeleton; GirlsInAction.blend keeps 15 skeletons (each armature's rest pose differs: 15 bodies, not copies).
- Gaps: the USD writer still writes one skeleton copy per SkelRoot, and re-import does not re-join them; USD has one bind pose per skeleton, so differing IBMs are approximated.
- Gate v63: check/test/clippy exit 0, 1,572 tests passed; changed crates pass in the CI Linux container (508 tests).
## 2026-12-27: Fit skeleton to model and Save as template (ADR-0073); version 1.3.0

- Owner request: reuse a finished rig on other models of the same type. bw_autorig::fit_skeleton (pure, one undo step incl. optional load and bind): align/scale to the target meshes (source box stored in .bwskel 1.2, else bound meshes, else bone extent; uniform by default, per-axis option; grounded like Place on grid), optional landmarks placed exactly (mirrored on symmetric targets) with the template IDW fitter for the rest, chain straightness / mirror pairs / coincident joints restored, volume snap, orientations recomputed, constraint distances scaled, names/hierarchy/constraints/roles kept. Bound skeletons are refused by the core (Studio fits a copy).
- bw_templates::save_template: a finished skeleton becomes an ADR-0021 user template (modules from chains, landmarks from chosen joints), validated by the loader and regenerated before acceptance; what the format can't carry is listed.
- Studio: File > Load skeleton and fit to model..., Edit > Fit skeleton to model..., Rig > Save as template.... CLI: --fit-skeleton <file.bwskel> [--fit-options JSON], works per input in batch mode; --save-template.
- Tests: scaled copy recovered to 5.2e-8 m without landmarks, landmarks exact, per-axis 7e-9 m, template round trip 6.8e-16 m, retargeted clip plays on the fitted rig. Owner smoke (read-only): Mixamo skeleton fitted onto four owner models, all ok. Gaps: no viewport markers for fit landmarks; facing not detected (needs forward or landmarks).
- Version 1.3.0 (owner: bump as needed without asking): Cargo workspace, README, CLI_REFERENCE, USER_GUIDE, CHANGELOG section 1.3.0 (2026-12-27), plugin example lockfiles; round-trip table re-blessed (only the FBX creator version string changed). AUR recipe stays at the published 1.2.0 until a 1.3.0 release exists.
- Gate v64: check/test/clippy exit 0, 1,590 tests passed; changed crates pass in the CI Linux container (496 tests).
## 2026-12-27: Viewport bone gizmo (ADR-0074); version 1.4.0

- Gap: no way to drag bones in the viewport. New gizmo_math.rs (pure f64 maths) and gizmo_mode.rs: move (axes, planes, view-plane centre, rest-mode tail handle via rig_tools::move_tail), rotate (axis rings, view ring), scale (axes, uniform); constant screen size; Local/Parent/World and head/selection-centre pivot; Ctrl snapping (Settings > Gizmo snap: 0.1, 15 degrees, 0.1). Rest edits go through Document::set_rest like the Inspector; one drag = one undo step; Esc/right-click restores exactly; gizmo picked before bones/meshes; stands down while painting, placing landmarks or playing.
- Shortcuts Q/W/E/R; keyboard alternative Alt+arrows / Alt+PageUp/PageDown nudges (Shift = tenth), one undo step each. Axis letters and distinct shapes so colour is never the only cue; Okabe-Ito colour-blind palette; heavier lines in High contrast.
- Gaps: no typed values during a drag, no trackball ring, no grid snap or auto-key (neither exists); real-window feel untested (ISSUE-003).
- Version 1.4.0 (new feature after 1.3.0); round-trip table re-blessed (FBX creator version string only).
- Gate v65: check/test/clippy exit 0, 1,630 tests passed; bw_app_ui passes in the CI Linux container (273 tests) with the gizmo GPU tests running on llvmpipe.
## 2026-12-27: Binary USD (.usdc, ADR-0075); version 1.5.0

- Gap: .usdc and .usdz with a binary root layer were refused (USD_USDC_UNSUPPORTED). formats/usd/src/usdc: Crate reader for versions 0.4.0-0.13.0 (each checked against a pxr-written file) producing the same layer model as the .usda parser, so composition and scene building are shared; binary sublayers, references and payloads too. Writer encodes the existing USDA writer's layer as Crate 0.8.0 (0.9.0 with time codes), deterministic. Reports USD_USDC_LAYER, USD_USDC_UNREAD, USD_USDC_VERSION_UNSUPPORTED, USD_USDC_NOT_WRITTEN.
- Oracle: Blender 5.3's bundled pxr (OpenUSD 26.08), dev-time only. Reader output equals pxr's .usda for all fixtures; scene import of .usdc equals .usda import; pxr dumps of Bonewrite's .usdc and .usda exports identical for 15/15 fixtures. Round-trip matrix gains a usdc column (42 cells, equal to usda); 0 existing cells changed. Fuzzed (~820k mutations), no panics.
- New dependency lz4_flex =1.0.0 (MIT, std only, no dependencies; THIRD_PARTY row). 31 CC0 fixtures under assets/fixtures/usdc.
- Owner .usdz smoke (read-only): imports in 398 ms with no warnings; .usdc round trip lossless.
- Gaps: relationship/connection list-ops kept flat (prepend re-encodes as explicit); reference/payload layer offsets and customData reported, not read; .usdz export keeps a text root layer.
- Version 1.5.0; round-trip table re-blessed (version string only besides the new column).
- Gate v66: check/test/clippy exit 0, 1,642 tests passed; changed crates pass in the CI Linux container.
## 2026-12-27: FBX constraint fidelity (ADR-0056 amendment); version 1.6.0

- Gap: FBX constraints lost Lock, per-axis flags, offsets and extra sources; 3+-bone Single Chain IK was not written back. Now Position/Rotation/Scale From import as copy_transform and aim as aim with axes, offsets and Lock carried in fbx:constraint and written back; multi-source Parent-Child becomes child_of over all sources with per-source weights; 3+-bone Single Chain IK exports as Single Chain IK. FBX -> Bonewrite -> FBX gives identical constraints and byte-identical re-export.
- Property names only from real files (two Maya 2020 FBX 7.5 ASCII files from the ufbx repository, used under its Unlicense alternative, committed under assets/fixtures/fbxcon with a LICENSES.md row) or ufbx's source; unconfirmed names (WorldUpVector, IK Twist, vector pole meaning) not used.
- Still reported: constraints owned by nodes (IR owners are bones), weighted multi-source copy constraints (strongest source imported), offsets/partial axes/aim RotationOffset/world-up types 2-4/vector pole not solved (would need new solver semantics), HumanIK, constraint-weight animation; evaluation order may differ from Maya's dependency graph.
- Version 1.6.0; round-trip table re-blessed (version string only).
- Gate v67: check/test/clippy exit 0, 1,648 tests passed; changed crates pass in the CI Linux container (179 tests).
## 2026-12-27: Fit skeleton: facing detection and viewport landmarks (ADR-0073 amendment); version 1.7.0

- autorig/src/facing.rs: lateral axis from the mirror plane (or widest horizontal span), front from foot/toe offsets vs the shins; confidence threshold 0.5 (arm span alone never turns); turns rounded to quarter turns within 20 degrees, other angles only with a strong mirror plane. Order: forward option, then two or more landmarks, then detection. FitReport.facing and a one-line summary.
- .bwskel 1.3: optional source_facing (from toes, else the bound mesh); older files get it from the bones.
- Studio Fit window: Model faces (Detect, +X, -X, +Z, -Z); fit landmarks drawn with the shared template landmark code (placed green, auto grey, armed orange; auto positions from a dry run), show toggle, screen-reader rows.
- Tests: turned copies at 90/180/270 degrees fit to 1.1e-15 m without forward; ambiguous meshes not turned; GPU marker probe. Owner smoke: Wonder Woman T-pose detected +X (confidence 1.00), joints outside 6 -> 0; others correct or reported unclear.
- Known issue (next): an A-pose source on a T-pose target leaves the arms far from the model and the volume snap pulls hands to the torso.
- Version 1.7.0.
- Gate v68: check/test/clippy exit 0, 1,657 tests passed; changed crates pass in the CI Linux container (492 tests).
## 2026-12-27: Fit skeleton: arm pose matching and the snap limit (ADR-0073 amendment); version 1.8.0

- Cause of the 1.7.0 known issue: an A-pose source (Angry.fbx, arms -45.6 degrees) on a T-pose target left the hands 0.33 m below the arms; only the +-X ray hit, so project_inside carried hands and fingers across the torso.
- autorig/src/arm_pose.rs: the model's arm direction from mesh vertices outward of the shoulder (elevation histogram, principal axis, confidence >= 0.5 and 30 vertices). Each humanoid arm chain is turned about the shoulder through bw_rig_engine::motion::aim_bones (now also the T/A-pose normaliser's core) when the turn is 5-110 degrees; landmarks still win. FitReport.arms.
- The volume snap never moves a joint more than 15 % of the target's height; such joints stay, count as outside, and one warning names them.
- Tests: A-pose <-> T-pose fits recover arm joints to 0.000 m without landmarks; landmarks win exactly; armless model leaves arms alone. Owner smoke (read-only): hands now 81-90 % of the way to the arm tip on three models (were 0-70 %); remaining outside joints are fingers and forearms 1-4 cm off thin arms.
- Known issue: the rig's own shoulder pivot can sit a few cm off the model's arm axis (female: 6 cm, right shoulder lands high); arms-down models are left alone.
- Version 1.8.0; round-trip table re-blessed (version string only).
- Gate v69: check/test/clippy exit 0, 1,663 tests passed on Windows and in the CI Linux container.
## 2026-12-27: Spec 9.6/9.7 brought up to ABI v4

- At the owner's request: spec 9.6 manifest example shows api_version = "4" ("1" to "3" still load); 9.7 shows RIG_API_VERSION 4 / MIN 1 and gains a v3 subsection (scene_get_rig_json / scene_set_rig_json, bonewrite.rig/1, RIG_HOST_V2_SIZE) and a v4 subsection (RigSuggesterV1, rig_get_suggester, RIG_KIND_SUGGESTER, worker-only, model_licence / model_sha256, compatibility). Wording taken from ADR-0053, ADR-0066 and bonewrite_plugin.h; no behaviour change. ADR-0053 and ADR-0066 note it.
## 2026-12-27: Skeleton reuse gaps (ADR-0073 amendments), Studio delete-mesh crash; unreleased

- --save-skeleton: save_skeleton_bytes moved into bw_autorig::fit_skeleton; a fitted skeleton is saved for reuse.
- Shoulder offset (closes the 1.8.0 known issue): the arm is moved across onto the model's arm axis when 2-20 % of reach off; ArmPoseMatch.shoulder_offset. Owner smoke: outside joints 19/31/22 -> 0/12/6.
- Arms hanging at the sides: hanging_arm_direction reads horizontal cuts as outlines (cut segments chained by crossed mesh edge, even-odd inside test), runs down from the shoulder; ArmPoseMatch.reader outward/hanging. Lateral-interval design rejected on two owner models (arm overlaps hip in projection). Owner models with arms down were really facing-unclear cases; with forward set, outward reader matches them (outside 40 -> 1-2, 39 -> 18). Hanging reader verified on synthetic meshes only.
- Studio crash (owner report): deleting a mesh node / Merge meshes / undo indexed past scene.meshes; Gpu now re-uploads when the mesh layout changes, not only the epoch. Test tests_viewport_gpu::deleting_a_mesh_node_and_undoing_it_redraws_without_panicking.
- Gate: check/test/clippy exit 0, 1,672 tests passed on Windows and in the CI Linux container.
## 2026-12-27: Folders and textures in nearby folders (ADR-0076); unreleased

- Owner report: textures in a separate folder were not loaded and a dropped folder failed ("No importer for ...").
- builtins/src/folder.rs: import_folder (archive rule over a sorted walk, 8 deep, 20,000 entries; links and hidden entries skipped; images filled by file name, model's own folder first) and fill_nearby (model's tree + texture-named sibling folders, 3 deep, 5,000 entries, 256 MiB/1 GiB). batch::import_one runs fill_nearby after every model-file import; import_zip uses the new import_plain (no search). Studio: folder drop, File > Open folder..., the archive picker for folders. The CLI keeps `--import <folder>` as a batch.
- Fixed: zip found-image list was quoted twice.
- Smoke: Ducati 1/1, Luna Moth 5/6 (sixth absent from the download).
- Manual textures (ADR-0076 amendment): Cmd::SetImage / Cmd::SetMaterial (undoable, validated); Document::mesh_materials / set_base_color_texture / fill_missing_textures (document_textures.rs); Inspector Materials rows; File > Find missing textures in folder...; folder::find_missing_in.
- Fit, limbs beyond humanoid arms (ADR-0073 amendment): autorig/src/limb_pose.rs (direction-cluster reader with neighbour-root exclusion, ambiguity and elongation checks); fit_skeleton limb_chains (branch children, off centre by name or plane, 15 % of the rig, humanoid exclusions only in humanoid skeletons, mirror partner by name or place required) and match_limbs (both sides read, agree within 20 deg on a symmetric target, 5-110 deg, aim_bones with the arms); FitReport.limbs. Tests: limb_pose unit tests, tests/fit_limbs.rs (quadruped, spider, already posed, missing leg, unsided names). Smoke: no limb turned on the owner's non-humanoid rigs (pterodactyl rig/mesh space mismatch; mantis names and plane; moth legs short).

## 2026-12-27: Version 1.9.0

- Skeleton reuse gaps closed (--save-skeleton, shoulder offset, hanging arms, generic limbs), folders and nearby textures, manual textures, the delete-mesh crash fix. Version 1.9.0; round-trip table re-blessed (version string only).

## 2026-12-28: RAR archives and drop routing (ADR-0077); unreleased

- Owner request: .rar for Open and drop; every file type Studio reads must work by drag and drop; CI artefact actions off Node 20.
- builtins/src/archive.rs: Source (Zip | Rar) behind the scan, nested opening, extraction and image filling; rar-reader 0.1.0 (BSD-2-Clause) with limits derived from ours, multi-volume via volume_path; RAR by extension or magic at the top, magic when nested. Partial files deleted on a failed extraction. batch/folder/CLI/Studio take .rar where they took .zip (folders still skip archives).
- app-ui/src/drop_files.rs: drop_kind + drop_files (Open, .bwskel load or fit, .rigplugin review, image to the unambiguous material, .json suggestion, else a status listing). load_skeleton_path split out of the dialog.
- Tests: archive_rar_tests.rs (stored RAR 5 writer, checked with 7-Zip and bsdtar; import, nesting both ways, unsafe paths, skips, encryption, bad CRC, limits, batch); tests_zip_import.rs (RAR drop, every drop kind). Smoke: all 11 owner archives under assets/ import, both RARs included; no temp folders left.
- CI: upload-artifact v7, download-artifact v8 (downloads are by name, so the v5 path change does not apply).
## 2026-12-28: Spring bones, secondary motion slice 1 (ADR-0078); unreleased

- Owner request: secondary motion in three slices (spring bones, pose-space correctives, soft bodies); non-goal exception recorded in PRODUCT_REQUIREMENTS and RISK_REGISTER R-01.
- IR: ConstraintKind::Spring (stiffness, damping, mass, gravity, rotation/translation limits), is_dynamic; the static solver skips it (ConstraintStats.dynamic); validation CONSTRAINT_SPRING_INVALID / _DUPLICATE; schema 1.5 (29 goldens re-blessed, version line only).
- New crate bw_dynamics: SpringSim (fixed 1/240 s semi-implicit step, implicit damping, length and swing projection, critically damped pre-roll of max(1 s, 8/omega) up to 10 s), bake_springs (loops simulated twice), strip_springs.
- Export: profiles bake by default (bake_dynamics, PROFILE_SPRINGS_BAKED / _NO_CLIP / _DROPPED); export_one without a profile bakes too; the project keeps the settings. glTF and FBX re-imports match the simulation within 2e-3 rad.
- Studio: live springs in Pose mode (settle after FK edits, follow clips and test motions as baked, restart on seek, step back, loop wrap and edits); Rig panel spring fields and Add jiggle bone (rig_tools::add_jiggle_bone, one undo step).
- Plugin rig JSON carries spring kinds (test). The rar-reader notices test reads Cargo.lock and the registry instead of `cargo metadata --offline`, which failed in the Linux container on an uncached iOS-only crate.
- Gate: check/test/clippy exit 0, 1,735 tests passed on Windows and in the CI Linux container.

## 2026-12-28: Pose drivers and corrective shapes, secondary motion slice 2 (ADR-0078); unreleased

- IR: rig.pose_drivers (IrPoseDriver: bone, mode rotation/swing, radius, poses of rest-relative rotation + morph bindings; at most 64), next_pose_driver_id; validation POSE_DRIVER_ID_DUPLICATE / _INVALID / _STALE / _POSE_DUPLICATE. Cmd::SetPoseDriver (one undo step, checked).
- bw_rig_engine::pose_driver: Gaussian RBF on the geodesic angle, rest pose as an implicit centre, LU with partial pivoting (regularised 1e-6), outputs clamped and added to clip + expression weights. Fix: expressions add onto a playing clip's morph weights (evaluate_expressions_on) instead of replacing them.
- bw_rig_engine::corrective: bind_deltas (posed target -> bind-space deltas through the inverse blended LBS matrix, exact under LBS), automatic_corrective (DQS - LBS, Taubin-smoothed), posed_to_bind. bw_skinning::sculpt: Grab / Smooth / Inflate / Relax on welded bind-space deltas, per-stroke undo and cancel.
- Export: bake_dynamics bakes springs, then pose drivers into the driven meshes' morph weight channels (PROFILE_POSE_DRIVERS_BAKED; _NO_CLIP / _DROPPED as springs); export_one bakes when has_dynamics. glTF and FBX re-imports match within 2e-3; the project round-trips the drivers. Plugin rig JSON carries pose_drivers in ABI indices both ways (written only when present).
- Studio: Pose mode preview applies drivers (live and static); Rig panel Pose drivers section (add driver, add pose from current, go to pose, shapes and weights, mode, radius), Automatic corrective per skinned mesh (Document::add_corrective: shape + driver pose + deltas in one undo step), corrective sculpt mode (CorrectiveSculpt; corrective shapes only, Pose mode only, excludes weight paint).
- ADR-0078 amendment 1 records the as-built choices (solver in rig-engine with LU, Taubin, no brush symmetry yet, capture UI with slice 3, re-generating adds a new shape).
- Gate: check/test/clippy exit 0, 1,761 tests passed on Windows and in the CI Linux container.

## 2026-12-28: Version 1.10.0

- Roadmap complete: all 28 features built (rig checker through animation smoothing and retiming; see CHANGELOG). Version 1.10.0; round-trip table re-blessed (version string only).
- GitHub release v1.10.0 (owner approved), tag on 0d0d632, assets: MSI + .sha256, .deb, AppImage, Arch package, SHA256SUMS, SHA256SUMS.arch (checksums verified before upload). Arch package install-tested in archlinux:latest: PASS.
- AUR recipe regenerated for 1.10.0 from the published SHA256SUMS; built from the release download and install-tested in archlinux:latest: PASS. Not pushed to the AUR: registration paused (checked 2026-12-29, HTTP 503 "New account registration is temporarily closed").
