# ADR-0011: Plugin host policies (manifest additions, selection, options, capabilities)

Status: ACCEPTED (2026-12-22). Implements spec §9.5, §9.6, §9.8 and §9.9 without changing them.

## Manifest
- Spec §9.6 fields are parsed verbatim (top-level `id`, `name`, `version`, `api_version`, `kinds`, `license`, `capabilities`; `[importer]` `extensions`/`mime`/`sniff_bytes`/`options_schema`; `[exporter]` `extensions`/`requires`/`options_schema`).
- Additions: `library` (optional binary stem inside `bin/<platform>/`; without it the single native library there is used), `description`, and `[features]` (the §9.10 capability matrix as string values).
- `api_version` accepts `"1"`, `"1.x"` or `1`; the major must equal `RIG_API_VERSION`.
- Unknown keys never fail parsing. They show up as plugin-manager notes (forward compatibility). Unknown **kinds, capabilities and requirements are rejected**, because a user cannot approve a power the host does not understand.
- At registration the binary's `rig_plugin_info` must match the manifest (id, API version, kind mask). An importer/exporter kind requires a non-null vtable.

## Selection (spec §9.8 step 5: "magic bytes first, then extension")
rank = 1000·`can_read(head)` + 200·extension match + `probe` (0–100); ties go to the earlier registration (built-ins first). A file whose extension matches but whose magic does not still reaches that plugin, so the user gets the format's own error instead of "no importer". `sniff_bytes` is capped at 4096 (default 64).

## Options
The host validates the options JSON against the plugin's `options_schema_json()` before calling it. It checks a subset: a root object with `properties`, `required`, `additionalProperties: false`, and per-property `type`/`enum`/`minimum`/`maximum`/`default`. Defaults are filled in, and the normalized options are recorded as `source_metadata.import_options` (spec §9.8 step 9). Other JSON Schema keywords pass through for the UI.

## Capabilities and isolation
- A plugin is granted a capability when it **declares** it and the **user approved** it (`Trust`, persisted by the app; built-ins are approved with what they declare).
- `read_file` is limited to the import file's directory tree, and `write_file` to the export target's directory. Denials return `RIG_ERR_PERMISSION` and appear as `CAPABILITY_DENIED` errors in the report.
- `network` and `spawn_processes` are recognised but not provided by this host version (noted in the plugin manager).
- Honest limit: a native in-process library can bypass host-mediated I/O. Hard isolation is the worker process plus the WASM tier (spec §9.9; milestones M4/M6). Until then native plugins are trusted code, and the plugin manager says so.

## Operation semantics
- One plugin operation at a time per process (service functions carry no context argument in the contract).
- Export scenes are read-only: write functions return `RIG_ERR_PERMISSION`. The exception is `scene_report`, which only appends to the operation's report.
- Every failure path returns the full report collected so far (`HostError::Plugin { report }`); nothing is discarded.
- The host normalizes slightly non-unit quaternions (reported once as `QUAT_NORMALIZED`), derives missing inverse bind matrices from the bind pose (`IBM_FROM_BIND`), and maps unknown bone-role codes to `free` (`BONE_ROLE_UNKNOWN`). After import it always runs `bw_ir::validate`.
- Exporter `requires` is checked by the host before the plugin's own `validate`. Errors block the export unless `force` is set.
