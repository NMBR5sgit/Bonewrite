# Bonewrite Standalone — Phase 0 Technical Design (spec §17)

Status: **PROPOSED — awaiting owner approval (spec §19: "Wait for approval before large scaffolding").**
Date: 2026-12-22. Source of truth: `../../bonewrite_standalone_specification.md` (owner contract; not edited).
Product name: **Bonewrite** (the spec's working title and `u3rs-*` identifiers are not used — see ADR-0003 and the extension's ADR-0002).
Blender: **not a base, not a dependency.** The optional Blender headless bridge (spec §16 Q10) is a later `integration` plugin and needs owner approval.

Facts about third-party libraries come from crates.io / GitHub API queries on 2026-12-22 (see `../THIRD_PARTY.md`). Where something is unverified, it is labeled **UNVERIFIED**.

---

## 1. Desktop UI framework candidates (§17.1)

| Candidate | Win | Linux | macOS | Fit for dense editor panels | License | Verdict |
|---|---|---|---|---|---|---|
| **egui 0.38.1 + eframe + egui_dock 0.23** (Rust) | yes | yes (X11/Wayland via winit) | yes | Excellent (immediate mode, docking, fast iteration) | MIT/Apache-2.0 | **Recommended** |
| Slint 1.19.1 (Rust) | yes | yes | yes | Good, more native look; weaker for custom viewport overlays | GPL-3.0 **or** Slint Royalty-free 2.0 **or** commercial | Licence adds a decision point; not recommended for v1 |
| Qt 6 (C++) | yes | yes | yes | Excellent; mature accessibility/localization | LGPL-3 (dynamic) or commercial | Strong, but needs CMake/Qt toolchain (not installed here) and LGPL compliance work |
| Dear ImGui docking (C++) | yes | yes | yes | Excellent for tools | MIT | Good; weak accessibility (screen readers) |

**Accessibility gap (honest):** spec §13 requires screen-reader labels. egui has AccessKit integration (UNVERIFIED depth for complex custom widgets — spike item P0-7). Qt is strongest here. This is the main argument for Option B.

## 2. Viewport / rendering architecture (§17.2)

- `wgpu` 31.0.1 (MIT/Apache) over D3D12/Vulkan (Win), Vulkan (Linux), Metal (macOS). Rendered into an egui panel via `egui-wgpu` paint callbacks.
- Passes: (1) mesh pass — skinned on CPU first (spec §16 Q2: CPU SIMD first, GPU compute later), uploads deformed positions; (2) weight-heatmap pass (per-vertex scalar → colorblind-safe ramp, §13); (3) bone/joint overlay pass (instanced octahedral bones, always-on-top option); (4) gizmo pass (translate/rotate/scale, axis locks for hinge joints); (5) picking pass (ID buffer readback, R32Uint) for vertex/bone/object selection.
- Large meshes: display-LOD proxy (§6.1.3) computed in a background job; LBS runs on `rayon` worker threads. GPU skinning compute is a M10 profiling-driven addition, behind the same `Deformer` trait.
- Offscreen render for thumbnails/visual regression (§14.3) reuses the same renderer headless.

## 3. Canonical scene + rig data model (§17.3)

Full proposal: `DATA_MODEL.md`. Summary — follows the `canonical-scene` contract and spec §9.3:

- `IrScene { up_axis, unit_scale_meters, source_right_handed, source_metadata, nodes, meshes, skeletons (multiple), materials, animations, rig (controls + constraints + mech joints), extensions: IrExtensionBag, diagnostics }`
- Canonical space **UISG**: right-handed, Y-up, 1 unit = 1 m, forward −Z. Convert at adapter boundaries only.
- `IrSkeleton`: flat `Vec<IrBone>`, `parent_index: i32` (−1 = root), multiple roots allowed. `IrBone.id: u32` stable (never the name). Rest ≠ bind transforms. Stored as TRS (quaternion) local bind per spec §9.3 storage note; Mat4 local/world are derived caches (spec-conflict note ISSUE-002).
- `IrSkinBinding`: sparse per-vertex `Vec<Influence{bone_index,weight}>` (unbounded internally; clamped only at export with an `Approximated` report entry) + inverse bind matrices.
- `IrExtensionBag`: namespaced `key → JSON value` (`vrm:springBone:0`, `usd:customData:foo`). Preserved across round trips; dropped keys are always reported.
- Precision: geometry buffers `f32` (matches every interchange format and GPU); rig/solver math `f64` internally; deterministic ordering everywhere (sort by stable ID), as in the extension core.

## 4. Import/export library evaluation (§17.4)

| Library | License | Lang | Import | Export | Rig fidelity | Build cost | Maintenance (2026-12) | Redistributable |
|---|---|---|---|---|---|---|---|---|
| `gltf` 1.4.1 (crate) | MIT/Apache | Rust | glTF/GLB | (JSON model only; we write GLB ourselves) | Full skins/morphs/anim | Trivial | Repo active (last push 2026-05-11); crates.io release dated 2024-05 — **flag: stale release** | yes |
| `ufbx` 0.11.8 (Rust binding; C lib vendored) | MIT OR Unlicense | C | FBX 6/7 ascii+binary, OBJ | **none** | Excellent read (skins, blend shapes, bind poses, axis/unit info) | Low (cc crate, needs MSVC — present) | C repo pushed 2026-12-21 | yes |
| In-house FBX 7.4 binary writer | ours | Rust | — | FBX | Whatever we implement + test | High (dominant cost, spec §5.1) | ours | yes |
| Autodesk FBX SDK | proprietary EULA | C++ | yes | yes | Reference quality | High | active | **No repackaging without Autodesk's written permission** (Autodesk FBX docs) → rejected for shipping |
| Assimp via `russimp` 3.2.1 | crate licence field "non-standard"; Assimp itself BSD-3 | C++ | 40+ formats | some | Mixed, weak on rigs | High (C++ build) | crate last updated 2025-04 — **flag: low maintenance + licence field needs review** | likely, after review |
| OpenUSD | Modified Apache-2.0 (TOST) — UNVERIFIED current text | C++ | USD | USD | UsdSkel full | Very high | active | yes w/ notices — Tier 2, plugin-isolated |
| `tobj` 4.0.5 | MIT | Rust | OBJ/MTL | — | none (geometry) | Trivial | active | yes |
| `stl_io` 0.11.1 | MIT | Rust | STL | STL | none | Trivial | active | yes |

Decisions: glTF/GLB = primary interchange (read via `gltf`, write in-house GLB writer — small, fully testable); FBX read via `ufbx`, FBX write in-house; OBJ/STL via `tobj`/`stl_io` + our own tiny writers; Assimp deferred to a Tier-3 "legacy formats" plugin after licence review; USD Tier 2 behind a plugin boundary.

## 5. FBX licensing / redistribution strategy (§17.5)

- Autodesk FBX SDK: not redistributable without written permission → **not used** in shipped builds (risk R-03).
- Read: `ufbx` (MIT/Unlicense). Write: in-house binary FBX 7.4 writer as a format plugin.
- Compatibility proven by a fixture suite re-imported in Blender/Unity/Unreal/Godot (manual downstream tests §14.4; Blender/Godot can be scripted headless for CI §14.5 — this is a **test tool**, not a runtime dependency).
- glTF/GLB is the primary exchange format (spec §15 mitigation).

## 6. Native project format + schema versioning (§17.6)

Details: ADR-0004. Container = ZIP (`zip` 9.10.0, MIT):

```
project.bonewrite/            (zip)
  manifest.json               { format:"bonewrite.project", schema_version:"1.0", app_version, created, plugins_used[] }
  scene.json                  IrScene minus large buffers (stable IDs, buffer refs)
  buffers/<blake3>.bin        little-endian typed arrays (positions, indices, weights...), content-addressed
  rig.json                    controls, constraints, mechanical joints
  extensions/<namespace>.json IrExtensionBag shards (preserved even if plugin missing)
  sources/<id>/...            optional embedded source assets + import settings + adapter provenance
  thumbnails/preview.png
  history/                    (optional) undo journal snapshot for crash recovery
```

- Deterministic writer (sorted keys, stable ordering, content-hashed buffers) → byte-identical saves → golden tests.
- `schema_version` semver; migrations are pure `fn(serde_json::Value) -> Result<Value>` steps, tested with fixtures; a backup copy is written before migrating (§10.2).
- Unknown namespaces/fields are preserved verbatim; missing plugins produce a diagnostic, never data loss.
- Extension: `.bonewrite` proposed (ADR-0003; the spec's `.urs` is a working name with a naming-conflict caveat).

## 7. Plugin ABI / API strategy (§17.7)

Details: ADR-0005, following the `plugin-abi` contract exactly (`RIG_API_VERSION 1`, `rig_plugin_info/init/shutdown`, `RigImporterV1`, `RigExporterV1`, host-owned `RigScene`, host allocator, capability-gated file I/O).

- Tier 1 **native**: `cdylib` + `plugin.toml`, loaded by `libloading` 0.9.1 (ISC). Header `bonewrite_plugin.h` generated/checked (cbindgen) and licensed MIT so closed-source plugins are allowed (§13).
- Tier 2 **WASM**: `wasmtime` 52.0.0 (Apache-2.0 WITH LLVM-exception), same scene model over a serialized buffer (IR JSON+bin), capability-sandboxed. M6.
- Built-in formats are **also plugins** (compiled in-tree, loaded through the same registry) so core stays format-agnostic (§9.1, §19).
- Crash isolation: importers/exporters run in a `bonewrite-worker` child process by default (§9.9), exchanging the serialized IR. In M0 they run in-process behind the same interface; process isolation lands in M4 before third-party plugins (M6).
- Versioning: host supports N and N−1; mismatches rejected with a diagnostic. Plugin API version is independent of the app version.

## 8. Skinning + weight generation (§17.8)

Follows the `skinning-solver` contract:
- Fallback chain: Heat diffusion (Baran–Popović 2007; sparse Laplacian solved with `faer` 0.24.4, MIT) → geodesic voxel (preview 256³ cap, final 512³) → nearest-bone envelope (always succeeds; reports `rough-weights-manual-cleanup-required`). Never leaves a mesh unweighted.
- Mechanical islands route to **rigid binding** (flood-fill islands → 100 % weight), never heat/voxel.
- Post-weight validation always runs (unweighted verts, influence limit prune+renormalize, sum-to-1, zero-influence bones, ±90° candy-wrapper probe), and the method used is recorded in the fidelity report.
- LBS baseline; DQS preview toggle; export LBS unless target supports DQS.
- BBW deferred (M7) — needs a QP solver; evaluate after heat/voxel are measured.
- Algorithm ports: the extension's Blender-free Python core (`bonewrite_core`: bone-heat, mirror, templates, validation) is a **reference** for behavior and its goldens become cross-check fixtures; no Blender code is used.

## 9. Mechanical joints + rigid parts (§17.9)

- `IrMechJoint { id, kind: Fixed|Revolute|Continuous|Prismatic|Ball, parent_bone, child_bone, origin (TRS in parent space), axis (unit vec), limits {lower, upper, velocity?, effort?}, spring?, damping? }` in `rig.json`.
- Rigid parts: `IrRigidAttachment { mesh_id | island_id, bone_id, offset }` — no per-vertex weights stored for rigid islands (exports expand to 100 % weights when the target needs skins, reported as `Converted`).
- Procedural helpers (piston look-at, wheel spin from translation, gear ratio) are constraint nodes in the constraint graph; exporters bake them (reported `Approximated`/`baked`).
- URDF/SDF exporter (Tier 3) maps this 1:1.

## 10. Undo/redo + autosave (§17.10)

- All mutations go through a **command/transaction layer** (same idea as the extension's `bonewrite.command/1` protocol, re-implemented in Rust): `Command::apply(&mut Scene) -> Result<Inverse>`. Each discrete action = one undo step; a weight-paint stroke is batched into one step (§13). Unlimited depth with a memory budget (oldest steps spill to a disk journal).
- Large-data commands store sparse deltas (changed vertex weights), not scene copies.
- Autosave every 2 min (configurable) to `<user_data>/recovery/<project-id>/` as a normal project write + journal; on next launch, offer recovery (§13). Autosave runs on a snapshot (`Arc` structural sharing) so the UI never blocks.
- Headless CLI and UI share the same command layer (§9.12), so scripted runs are reproducible and auditable.

## 11. Build system + CI (§17.11)

- Cargo workspace; `x86_64-pc-windows-msvc` primary (installed). Linux: `x86_64-unknown-linux-gnu` built in an older-glibc container in CI (and optionally `cargo-zigbuild`). macOS: universal via CI macOS runner only (§12.3 — no SDK-extraction toolchains).
- CI matrix (GitHub Actions or equivalent — **owner creates the repo**, no git work by the agent): fmt, clippy `-D warnings`, tests, golden diffs, `cargo deny` (licences + advisories), build artifacts.
- Packaging: `cargo-dist`/WiX → MSI (Windows), AppImage + `.deb` (Linux), signed+notarized `.dmg` (macOS, M9).
- Platform code isolated in `crates/bw_platform/src/{windows,linux,macos}` (§12.3, §19).

## 12. Phase 0 prototype plan + exit criteria (§17.12)

Spike tasks (each with a measurable exit):

| ID | Task | Exit criterion |
|---|---|---|
| P0-1 | Workspace + `bw_ir` (IR types, serde) + `bw_core` (commands, undo) | `cargo test` green; IR JSON schema golden |
| P0-2 | Native project save/open (ZIP+JSON+bin) | save→open→save byte-identical on 3 fixtures |
| P0-3 | Plugin host + built-in glTF importer and GLB exporter through `RigImporterV1`/`RigExporterV1` | sample `.rigplugin` loaded from `plugins/` without core rebuild |
| P0-4 | **Round trip** one rigged CC0 asset: import GLB → edit (add bone, reparent, re-weight 1 vertex) → save/open → export GLB | Exported GLB passes Khronos glTF-Validator with 0 errors and re-imports with identical joint count/hierarchy/weights (±1e-6) — the spec's M0 exit |
| P0-5 | Viewport: wgpu mesh + bones + orbit camera + pick | 100k-vertex mesh ≥ 30 fps with CPU LBS on this machine (RTX 3090) — measured, logged |
| P0-6 | FBX read via ufbx of the same asset | joint count/hierarchy match the GLB import; fidelity report lists conversions (Z-up/cm → UISG) |
| P0-7 | Accessibility probe: AccessKit labels visible to Windows Narrator in egui panels | Pass/fail documented; if fail, re-open ADR-0002 (Option B) |
| P0-8 | CI on Windows + Linux | both jobs green (needs owner-created repo/CI — blocked until then) |
| P0-9 | Dependency/licence audit automated (`cargo deny`) | no disallowed licences |

Test assets: CC0 only (spec §15 R; Quaternius/Kenney/Poly Haven-style sources) plus generated fixtures; per-asset licence recorded in `assets/LICENSES.md`.

## 13. Repository / module layout (§17.13)

```
standalone/
  Cargo.toml                    workspace
  crates/
    bw_ir/                      canonical IR types (IrScene...), serde, schema version — no deps on anything else
    bw_math/                    f64 transforms, quats, TRS<->Mat4, axis conversion (UISG)
    bw_core/                    commands/transactions, undo journal, validation, diagnostics, fidelity report
    bw_rig/                     skeleton ops, templates, mirror, IK (FABRIK/two-bone), constraints, mech joints
    bw_skin/                    LBS/DQS deform, heat diffusion, geodesic voxel, envelope, rigid binding, weight tools
    bw_project/                 native .bonewrite ZIP format + migrations
    bw_plugin_api/              C ABI header + Rust-safe wrappers (MIT licensed)
    bw_plugin_host/             discovery, manifest, capability gate, libloading, (later) wasmtime + worker process
    bw_platform/src/{windows,linux,macos}/   dialogs, paths, DPI, crash handler
    bw_render/                  wgpu renderer (viewport + offscreen)
    bw_app/                     egui UI (thin) — workspaces, panels, tools
    bw_cli/                     `bonewrite` headless CLI (§9.12)
  plugins/
    fmt_gltf/  fmt_fbx/  fmt_obj/  fmt_stl/     built-in format plugins (cdylib + in-tree static)
    templates_core/             rig templates (data)
  tests/golden/  assets/        corpus + goldens (CC0)
  docs/  docs/decisions/  docs/issues/
  THIRD_PARTY.md  PLUGIN_GUIDE.md  CHANGELOG.md
```

Rule (test-enforced, like the extension's `test_no_bpy`): `bw_ir`, `bw_core`, `bw_rig`, `bw_skin`, `bw_project` must not depend on `bw_render`/`bw_app`/egui/wgpu or on any format crate. Enforced by a workspace dependency check test.

## 14. ADR practice (§17.14)

`docs/decisions/ADR-NNNN-slug.md`, short (Context / Options / Decision / Consequences / Status). Status ∈ PROPOSED, ACCEPTED, SUPERSEDED. Owner decisions stay PROPOSED until approved. Spec conflicts go to `docs/issues/ISSUE-NNN-*.md` before any workaround (§19).

---

## Option comparison (spec §17 "compare at least two")

| Criterion | Option A: Rust + wgpu + egui | Option B: C++20 + Qt 6 + CMake + vcpkg |
|---|---|---|
| Toolchain on this machine | **Present** (rustc 1.99.1 MSVC, VS 2022) | VS 2022 present; CMake, Ninja, vcpkg, Qt **missing** |
| Hostile-file safety (§9.9) | Memory-safe parsers; C libs (ufbx) isolated | Needs fuzzing + sanitizers + process isolation |
| Cross-compile | cargo; Linux via container/zigbuild; macOS via CI runner | CMake toolchain per platform, Qt per platform |
| C ABI plugins | `extern "C"` + cbindgen | native |
| Accessibility | AccessKit — depth UNVERIFIED (P0-7) | **Strongest** |
| Library ecosystem | glTF/FBX-read/OBJ/STL good; USD/Assimp via FFI (heavy) | Native for ufbx, fastgltf, OpenUSD, Assimp, Eigen, libigl |
| Licensing | All MIT/Apache/ISC/Zlib | Qt LGPL compliance (dynamic linking) or commercial |
| Mesh-processing libs | `faer` (sparse); heat diffusion in-house | libigl (heat/BBW ready-made) + Eigen |

**Recommendation: Option A**, with P0-7 (accessibility) and P0-5 (viewport perf) as explicit kill-criteria that re-open the choice. Main trade-off: we write heat diffusion/BBW ourselves instead of using libigl (we already have a reference Python implementation and goldens from the extension).

## Known spec conflicts (logged, not worked around silently)
See `docs/issues/`: ISSUE-001 naming (`u3rs-studio`, `.urs`, `U3dProgressFn`), ISSUE-002 skeleton "DAG" vs single-parent flat array and quat vs Mat4 storage, ISSUE-003 accessibility vs egui maturity.
