# Milestone Plan (spec §5.2, executed strictly in order — §19)

Each milestone ends with: build + run the app, demonstrate the acceptance test, honest limitations report, design note + risk update for the next milestone (§18). Nothing is "done" from compiling alone.

| M | Scope (Bonewrite) | Acceptance test (exit) | Depends on |
|---|---|---|---|
| **M0** Spike | P0-1…P0-9 in DESIGN_PHASE0 §12 | One rigged CC0 GLB: import → edit → save/open → export; glTF-Validator 0 errors; re-import identical hierarchy/weights; FBX read parity; perf + a11y probes logged | **Owner approval of ADR-0002** |
| **M1** Core scene + viewport | IR, project format, selection, transforms, undo/redo, autosave, plugin loader skeleton, hierarchy/outliner | Edit a 1M-tri scene with stable undo; save/reopen byte-identical | M0 |
| **M2** Manual universal rigging | Bone create/extrude/delete/parent, roll/orient, multiple roots, symmetry/mirror, pivots, constraints, IK/FK basics, volume snap, templates as data | Manually rig humanoid, spider, snake, vehicle fixtures; validator clean | M1 |
| **M3** Skinning + weights | Bind; heat→voxel→envelope chain; rigid binding; paint/normalize/mirror/transfer/smooth; weight table; LBS/DQS preview; deformation test poses | Deterministic weight goldens on corpus; validation passes; brush < 50 ms | M2 |
| **M4** Interchange | GLB/glTF + FBX import/export, OBJ/STL geometry, round-trip harness, loss reports, worker-process isolation, fuzzing | Documented round-trip tests + loss reports; downstream re-import checks | M3 |
| **= MVP** | §5.3 complete | §5.5 metrics measured | M0–M4 |
| M5 | Creature/mechanical/face specialized workflows, Creature Builder modules, Guided Preset markers | Quadruped, bird, dragon, spider, robot, vehicle demos | MVP |
| M6 | Plugin SDK (C header, Rust/C templates, conformance suite, `rigplugin pack`), WASM tier, plugin manager UI, PLUGIN_GUIDE (<100-line format) | Third-party plugin installed and used without core rebuild | M5 |
| M7 | Automation stage A/B (symmetry, islands, landmarks, proposals) | Proposals editable, measured, fail gracefully | M6 |
| M8 | Linux release (AppImage, .deb), CI matrix, crash reporting, 1M-tri perf | **v1.0** | M7 |
| M9 | macOS universal, signed + notarized | macOS ships | M8 + Apple CI |
| M10 | Production hardening | RC passes platform/format matrix | M9 |
| M11 | VRM, USD, URDF, BVH, presets, retargeting | v1.x | M10 |

Realism note (§5.1, R-16): the spec estimates 40–70 person-months to v1.0. The agent will deliver milestone by milestone with real tests, and reports progress honestly rather than compressing scope silently.
