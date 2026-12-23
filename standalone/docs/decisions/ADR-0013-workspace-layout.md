# ADR-0013: Cargo workspace layout and built-in plugin packaging

Status: ACCEPTED (2026-12-22). Records the layout chosen under ADR-0002 (Option A, Rust).

## Decision
One Cargo workspace (`standalone/Cargo.toml`, edition 2024, shared `[workspace.lints]` with clippy `-D warnings` in the gate).

| Path | Package | Role |
|---|---|---|
| `crates/math` | `bw_math` | f64 TRS / Mat4 (column-major) / quaternion helpers; no dependencies |
| `crates/ir` | `bw_ir` | `IrScene` and friends (canonical-scene skill); serde only |
| `crates/core` | `bw_core` | naming constants, fidelity report, IR validation, deterministic services |
| `crates/rig-engine` | `bw_rig_engine` | skinning, weights, solvers (M1+) |
| `crates/project` | `bw_project` | `.bonewrite` ZIP project format (ADR-0004) |
| `crates/plugin-abi` | `bw_plugin_abi` | `#[repr(C)]` ABI v1, C header, safe SDK, `export_plugin!` (MIT only) |
| `crates/plugin-host` | `bw_plugin_host` | registry, manifest, capability gate, host scene API |
| `crates/cli` | `bw_cli` → binary `bonewrite` | headless import/validate/export |
| `crates/render`, `crates/app-ui` | `bw_render`, `bw_app_ui` → `bonewrite-studio` | wgpu viewport, egui shell |
| `formats/<fmt>` | `fmt_<fmt>` | format adapter as an rlib exposing `ENTRY: PluginEntry` and `MANIFEST` |
| `formats/<fmt>/plugin` | `fmt_<fmt>_plugin` | thin cdylib: `export_plugin!(fmt_<fmt>::ENTRY)` |
| `platform/{windows,linux,macos}` | — | the only place for OS-specific code |

## Rules
- Dependency direction: math ← ir ← core ← {rig-engine, project, plugin-host} ← {cli, app-ui}. Format crates depend only on `bw_plugin_abi` (+ `bw_math`); they never see `bw_ir`, so the ABI is the only contract they can use.
- Built-in formats are registered through `Registry::register_builtin(fmt_x::ENTRY)`, which runs the same manifest, capability, options and validation path as a dynamically loaded package. core, rig-engine and app-ui never name a format.
- Every format ships a cdylib twin, and an integration test loads it from a §9.5 package directory and checks that its results equal the built-in's byte for byte. This keeps the "third-party plugin without core rebuild" promise (M6) tested from M0 onward.
- `bw_` prefix for core packages, `fmt_` for formats; product names come from `bw_core::naming` (ADR-0003).

## Consequences
- Adding a format means adding a directory and a workspace member. No core edit is needed beyond the list of built-ins the application chooses to register.
- A cdylib-only crate's library is not built for its own integration tests by cargo, so the dynamic-load test invokes `$CARGO build -p fmt_<fmt>_plugin --lib` into the test's own target directory and profile.
