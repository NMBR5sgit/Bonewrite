# ADR-0027: WASM plugin tier and guest ABI `bonewrite-wasm/1`

Status: ACCEPTED (2026-12-22). M6 (spec §9.5 "or: module.wasm (portable, sandboxed)", §9.9 WASM tier, §9.11 scripting). Implements ADR-0014 tier 2 behind the ADR-0025 backend seam; capability rules are ADR-0011's.

## Decision
- **Crates**:
  - `bw_plugin_wasm` (`crates/plugin-wasm`) provides `WasmLoader: PackageLoader`, `WasmAdapter: Adapter` and `WasmScript`.
  - `bonewrite_wasm_guest` (`sdk/wasm-guest`, MIT like the plugin ABI) is the guest SDK. It owns the wire types, so host and guest cannot drift.
  - Examples: `plugins/examples/wasm-ply` (ASCII PLY importer and exporter) and `plugins/examples/wasm-mirror-names` (a script). All of them are workspace members, so they are linted and unit-tested natively, and they also build for `wasm32-unknown-unknown`.
- **Package**: `plugin.toml` (spec §9.6, unchanged) plus `module.wasm`. No manifest key is added. `WasmLoader::accepts` checks for `module.wasm`, and loaders are tried before the native loader. Supported code kinds are `importer`, `exporter` and `script`; data kinds may accompany them. Any other code kind is refused at load.
- **Engine**: wasmtime 52.0.0 with `default-features = false` and only `cranelift`, `runtime` and `std`. That means no WASI, cache, component model, threads, async, GC or parallel compilation. Fuel and epoch interruption are on, NaN canonicalization is on, and relaxed SIMD, memory64 and multi-memory are off.

## Guest ABI `bonewrite-wasm/1`
Pointers and lengths are wasm32 `i32` values, read as unsigned. A *packed* `i64` result is `(ptr << 32) | len`, a buffer that the guest allocated with `bw_alloc`. The host copies it and then calls `bw_free`. The values `-255..=-1` are `RIG_ERR_*` codes, and `0` is an empty buffer. Input buffers are allocated by the host through `bw_alloc` and freed by it after the call.

| Export | Signature | Result |
|---|---|---|
| `memory` | 32-bit, non-shared | |
| `bw_alloc` / `bw_free` | `(len) -> ptr` / `(ptr, len)` | 8-aligned; 0 = failure |
| `bw_info` | `() -> packed` | JSON `{abi:"bonewrite-wasm/1", plugin_id, kinds, import_schema?, export_schema?}` |
| `bw_can_read` | `(head, head_len, ext, ext_len) -> i32` | > 0 = can read |
| `bw_probe` | `(name, name_len, head, head_len) -> i32` | 0–100; `name` is the file name only |
| `bw_import` | `(input, input_len, opts, opts_len) -> packed` | `{ok, scene?, entries, code?, error?}` |
| `bw_validate` | `(scene, scene_len) -> packed` | `{ok, entries, code?, error?}` |
| `bw_export` | `(scene, scene_len, opts, opts_len) -> packed` | `u32 LE N`, N bytes of status JSON, then the raw file bytes |
| `bw_run_script` | `(scene, scene_len, args, args_len) -> packed` | `{ok, cmds: [bw_core::Cmd], entries, code?, error?}` |

- Scenes are the serde JSON of `bw_ir::IrScene`, the same form the native project uses.
- A report entry is `{category: read|converted|approximated|dropped|warning|error, severity?, code, message}`. A missing severity defaults by category, as in the `FidelityReport` helpers.
- Options and arguments are JSON objects. The host validates options against the module's schema (ADR-0011) before the call.
- **Host imports** come from module `bw_host` only: `log(level, ptr, len)`, `progress(f32, ptr, len)`, `is_cancelled() -> i32`, `file_name() -> packed`, `read_file(path, len) -> packed|code` and `write_file(path, len, data, len) -> i32`. Imports are checked by name and signature before instantiation. A module that imports anything else (WASI, `env`, a memory) fails to load, and the error lists every unknown import.
- **Load checks**: the required exports per manifest kind must be present. `bw_info` must match the manifest: the ABI string, the id, and the set of code kinds. Option schemas must be JSON.

## Why the host does the file I/O
- The host reads the import file and writes the export target, because the user chose those paths. A plain format plugin therefore needs no capability, and the module never sees an absolute host path (`file_name` gives the name only). The registry's normal post-processing (provenance, `bw_ir::validate`) applies unchanged.
- `read_file` and `write_file` exist for sidecar files and multi-file exporters. They are gated exactly like the native services:
  - the capability must be declared **and** approved;
  - the canonical path must lie inside the operation's read roots (the import directory) or write roots (the export directory);
  - relative paths resolve against that directory.
- A denial returns `RIG_ERR_PERMISSION` and is recorded as a `CAPABILITY_DENIED` error.

## Limits and failures (`WasmLimits`)
- **Fuel**: the default is 5·10¹⁰ per operation. It is deterministic. When it runs out, the result is `WASM_FUEL_EXHAUSTED`.
- **Memory**: linear memory is capped at 1 GiB by default and tables at 2²⁰ elements. Exceeding either gives `WASM_MEMORY_LIMIT`, including when the module's initial memory is already too large at load.
- **Timeout**: an optional wall-clock limit (`WASM_TIMEOUT`). It is off by default because it is not deterministic.
- **Cancellation**: a ticker thread advances the engine epoch every 1 ms while an operation runs. The deadline callback checks the cancel flag and the timeout, so even a module that never calls the host stops, with `Failure::Cancelled`.
- **Failure codes**: traps become `WASM_TRAP` with the trap message. Out-of-range pointers or lengths, in results or in host calls, become `WASM_ABI_VIOLATION`. Unparsable results become `WASM_ENVELOPE_INVALID`. All three are `Failure::Plugin` with `RIG_ERR_INTERNAL`.
- **Plugin failures**: a guest `ok:false` keeps the guest's own code and entries. A bare negative return keeps its code and adds `WASM_PLUGIN_FAILED`.
- **Nothing is discarded**: logs (capped at 16 MiB per operation, with any further drops counted in a warning) and denials are folded into every report, including on failure.
- **Guest panics**: the SDK routes the panic message to `log` before the module traps.

## State and determinism
- The module is compiled once, at load. Every operation gets a fresh `Store` and instance, and that includes each `can_read` and `probe` call. No state survives between operations.
- Nothing nondeterministic is linked: no clock, no randomness, no environment. NaN canonicalization and fuel make results independent of the CPU. A test asserts that repeated imports give identical scenes and reports.

## Script semantics
- `WasmScript::load(pkg)` and `run(scene, args_json, ScriptRun { cancel, progress })` return `ScriptOutput { cmds, report, logs }`.
- The host applies nothing. The application applies the commands as one undo step; `ScriptOutput::into_batch` produces a single `Cmd::Batch` for that.
- Scripts run with no file capabilities: no grant, no roots, and an empty `file_name`. They are subject to the same limits as other modules.
- Script packages also register in the `Registry` (backend `wasm`, with no importer or exporter role), so the plugin manager lists them.

## Consequences
- Untrusted community formats and project automation default to this tier (ADR-0014). Native plugins stay the trusted, full-speed tier.
- The cost is build size. wasmtime and Cranelift add about 60 crates, and a clean build of the tier takes about one minute. Release guests are about 0.8 MB each, mostly serde for `IrScene`/`Cmd`.
- A future `bonewrite-wasm/2` would be a new ABI string. The host refuses an unknown ABI at load, and a test covers this.
