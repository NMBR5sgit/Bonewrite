# ADR-0025: One backend seam for every plugin runtime

Status: ACCEPTED (2026-12-22). M6 (spec §9.4 plugin kinds, §9.5 "or: module.wasm", §9.9 crash isolation, WASM tier, "disabling, uninstalling ... without restarting"). Refines ADR-0005, ADR-0010 and ADR-0011; changes no ABI.

## Context
Until M5 the registry called the C ABI vtables directly. M6 adds three more ways to run a plugin:
- the WASM sandbox;
- a worker process around a native library;
- no code at all (data packages).

Copying the registry's selection, option validation, capability roots, provenance and validation into each of them would let them drift apart.

## Decision
- **`bw_plugin_host::Adapter`** is the only interface the registry calls:
  - `can_read`, `probe`, `import`, `export`, the options schemas and the importer/exporter flags;
  - `backend()`, the name shown in the plugin manager.
- **Import contract.** The registry first:
  1. canonicalises the path;
  2. validates the options against the schema (defaults filled in);
  3. builds an `OpContext` (grants, read/write roots, cancel, progress) and a fresh report.

  The adapter returns `Done { value, report, logs }` or a `Failure`:
  - `Cancelled`;
  - `Plugin { code, report }`, which keeps the report;
  - `Blocked { report }`.

  Afterwards the registry records provenance and runs `bw_ir::validate` on what any backend returned.
- **Export contract.** The report given to the adapter already holds the host pre-flight entries (`requires`, rig data ABI v1 cannot carry). The adapter adds its own validation. If the report then has errors and `force` is not set, the adapter returns `Blocked`; otherwise it writes.
- **Native.** The C ABI implementation is `native.rs` (`NativeAdapter`). Built-ins and `cdylib` packages share it.
  - The info, id and kind checks and the `rig_plugin_init` call happen when it is built.
  - Dropping it calls `rig_plugin_shutdown`, then unloads the library.
  - Each adapter owns its `RigHost` table.
- **`PackageLoader`.** Other package formats are recognised by loaders added with `Registry::add_loader`. Added loaders are tried in order, before the native loader. A worker loader can therefore take over native packages, and the WASM loader handles `module.wasm`.
  - `bw_plugin_host` has no wasmtime or process dependency.
  - The applications wire the loaders in (`bw_builtins`).
- **Data packages.** A package whose kinds are all in `DATA_KINDS` (`rig_template`, `template_pack`, `export_preset`) loads without code.
  - It is listed (`backend() == "data"`) and never takes part in import or export selection.
  - Its files are read from `LoadedPlugin.package`.
  - A code kind without code for this platform is refused with a message that says so.
- **Hot changes.** `Registry::unload(id)` and `reload(id)` let the plugin store disable, update, uninstall and roll back without a restart. `set_trust` replaces the approvals; they take effect on the next load. `load_dir_filtered` skips disabled packages.

## Consequences
- Every backend gets the same options handling, capability roots, provenance and validation. They are tested once, with a fake backend in `plugin-host/src/tests.rs`.
- The registry no longer holds raw vtables. `LoadedPlugin` exposes `has_importer`, `has_exporter`, `backend`, `has_kind` and `package`.
- Native plugins still run in-process when no worker loader is added. ADR-0011's honest limit still applies to them.
