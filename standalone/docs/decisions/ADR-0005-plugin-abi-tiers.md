# ADR-0005: Plugin ABI and tiers

Status: PROPOSED (technical; ABI shape is a spec contract §9.7 — not changed here)

Context: Spec §9 and the plugin-abi contract fix `RIG_API_VERSION 1`, entry points `rig_plugin_info/init/shutdown`, `RigImporterV1`, `RigExporterV1`, host-owned `RigScene`, host allocator, and capability-gated I/O. Closed-source plugins must be allowed (§13).

Decision:
- Header `bonewrite_plugin.h` (MIT) generated from `bw_plugin_api` via cbindgen and diff-checked in CI; any change without a version bump fails CI.
- Native tier: `cdylib` + `plugin.toml`, loaded with libloading; manifest validated (id, version, api_version, kinds, capabilities, per-kind tables) before the library is loaded.
- Built-in formats are in-tree plugins registered through the same registry (statically linked in release builds, identical vtables) — core has no format knowledge.
- Isolation: importers/exporters run in a `bonewrite-worker` process from M4 (serialized IR over stdin/stdout or shared memory); in-process during M0–M3.
- WASM tier (wasmtime) at M6, same serialized IR, capability sandbox.
- Host supports N and N−1; mismatch → rejected with a diagnostic, never a crash.
- Capabilities (`read_files`, `write_files`, `network`) are approved per plugin by the user; host file APIs enforce them.

Consequences: A conformance suite (golden files) ships in the SDK at M6; `PLUGIN_GUIDE.md` shows a < 100-line format plugin.
