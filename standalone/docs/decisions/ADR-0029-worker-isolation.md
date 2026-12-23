# ADR-0029: Crash isolation with a worker process

Status: ACCEPTED (2026-12-22). M6 (spec §9.9 "Crash isolation: run importers and exporters in a separate worker process by default ... the shared scene is passed through shared memory or a serialised buffer"). Implements the worker from ADR-0005 behind the ADR-0025 backend seam. Changes no plugin ABI.

## Context
A native plugin runs in the editor's address space (ADR-0010, ADR-0011). If it calls `abort()`, segfaults, overflows its stack or loops forever, the editor dies or hangs and unsaved work is lost. The C ABI cannot prevent this; only a process boundary can. ADR-0025 made room for a worker: a `PackageLoader` can take over native packages, and registry selection, options, roots, provenance and validation stay in one place.

## Decision
- **Crate `bw_worker`** (`crates/worker`) holds:
  - the binary `bonewrite-worker`;
  - the editor-side `WorkerLoader` / `WorkerAdapter`, using std only;
  - OS details in `bw_platform`: `background_child`, which sets `CREATE_NO_WINDOW` on Windows, and `describe_exit`, which names an NTSTATUS or a signal.
- **The worker.** `bonewrite-worker --package <dir> [--approve read_files] [--approve write_files]` loads exactly one package with an ordinary in-process `Registry::load_package`. The approvals passed on the command line build its `Trust`. The capability gate, option validation and the RigHost scene API inside the worker are therefore the editor's own code.
- **Protocol** (stdin/stdout, `bw_worker::protocol`, version 1). Every frame is:

  ```text
  "BWF1" | header_len u32 LE | body_len u32 LE | header JSON | body bytes
  ```

  - **Requests:** `info`, `can_read{ext}` and `probe{path}` (the sniffed head is the body), `import{path, options_json, granted, read_roots, write_roots}`, `export{..., force}` (the scene JSON is the body), `cancel{id}`, `shutdown`.
  - **Events:**
    - start-up: `ready{protocol, plugin_id, version}` or `load_failed{message}`;
    - while an operation runs: `progress` and `log`;
    - final: `info`, `can_read`, `probe`, `imported{report}` (the scene JSON is the body), `exported{report}`, or `failed{kind, code, message, report}`. `kind` is one of plugin, cancelled, blocked, host or request.
  - Every operation carries an id, and all events of that operation echo it.
  - Limits: the header is at most 64 MiB, the body at most 2 GiB.
  - The report travels in the header, separate from the scene. It therefore arrives even when the scene cannot be decoded.
- **Stdout hygiene.** A plugin may print to stdout.
  - The reader skips bytes up to the next magic and keeps them as noise: the first 4 KiB, with the total counted. They are reported as `WORKER_STDOUT_NOISE`.
  - A magic followed by impossible lengths, or a header that is not valid JSON, is fatal. The worker is killed and the operation fails with `WORKER_PROTOCOL`.
- **No double post-processing.**
  - The worker runs `Registry::import` and `Registry::export` with the plugin forced.
  - For an import, it removes the `bw_ir::validate` entries that its registry appended to the end of the report. The editor's registry validates the same scene again. If the tail does not match exactly, the entries are kept: duplicates are better than loss.
  - Provenance is written again by the editor with identical values.
  - For an export, both registries produce the same pre-flight entries (same manifest, same scene). `merge_reports` keeps the common prefix once and keeps every other entry.
  - Pre-flight errors other than the registry's `EXPORT_REQUIREMENT` cannot be reproduced in the worker. If one is present and `force` is not set, the editor blocks the export itself (`WORKER_VALIDATION_SKIPPED`) and does not let the worker write.
  - `can_read` and `probe` are pure vtable functions, and `bw_plugin_host` does not expose them on a registered plugin. The worker opens the library a second time, which returns the module the registry already loaded and initialised, and calls them directly, shielded with `catch_unwind` like `native.rs`.
- **Per-operation grants and roots.**
  - Each request carries the grants and roots of its `OpContext`.
  - The worker process runs with the approvals of the last operation. An operation with different grants restarts it with matching `--approve` flags. A quick request reuses the last grants.
  - The worker refuses roots its own registry would not use (`WORKER_REQUEST_REFUSED`), rather than widening or narrowing them silently. For registry calls they always match: the file's parent for an import, the target's parent for an export.
- **Lifecycle.**
  - `WorkerLoader::load` starts a worker with no approvals and asks `info`. Load failures become `HostError::Load` with the worker's message and its last stderr line.
  - The process is long-lived and serves one operation at a time (a mutex).
  - Dropping the adapter (unload, reload, registry drop) sends `shutdown`. If the worker has not exited after `shutdown_grace` (2 s), it is killed. A `Drop` on the process handle guarantees that no worker is left behind.
- **Failures.** A crash, timeout, protocol error or start failure fails only the operation in flight, with `Failure::Plugin { code: RIG_ERR_INTERNAL }`. The report holds:
  - the host's entries;
  - `WORKER_CRASHED`, `WORKER_TIMEOUT`, `WORKER_PROTOCOL` or `WORKER_START_FAILED`, with the exit status (`NTSTATUS 0xC0000409 ...` or `killed by signal 6 SIGABRT`);
  - the plugin logs received so far, as `PLUGIN_LOG`;
  - `WORKER_LAST_PROGRESS`;
  - `WORKER_STDERR`, the last 20 lines;
  - `WORKER_STDOUT_NOISE`.

  The next operation starts a new worker. Problems during `can_read`, `probe` or an idle exit cannot be reported from a `bool` or `u32`: they are kept and added to the next import or export report as `WORKER_INCIDENT`.
- **Timeouts and cancel** (`WorkerPolicy`):
  - imports and exports: `op_timeout`, 10 min by default;
  - `info`, `can_read` and `probe`: `quick_timeout`, 30 s;
  - start-up: `startup_timeout`, 30 s.

  When an operation times out, the worker is killed. When the cancel flag is set, the editor sends `cancel{id}`. A reader thread in the worker sets that operation's flag while the main thread is inside the plugin. If the final event does not arrive within `cancel_grace` (5 s), the worker is killed. Either way the result is `Failure::Cancelled`.
- **Discovery.** `WorkerLoader::find_exe()` looks for `bonewrite-worker(.exe)` next to the running executable, then one directory up (cargo's `target/<profile>/deps/`). `WorkerLoader::discover()` wraps it. When the worker is missing, the applications keep native plugins in-process: `bw_builtins::add_loaders` adds the worker loader only when `Isolation::detect()` finds the executable, and the plugin manager and `--list-plugins` show `Isolation::describe()`. Installers must ship `bonewrite-worker(.exe)` next to the applications. With `WorkerPolicy::enabled = false` the loader accepts nothing.

## What is and is not isolated
- **Isolated:** native `cdylib` packages loaded through the worker loader, for import, export, sniffing and probing.
- **Not isolated:**
  - Built-ins registered with `register_builtin` stay in-process. They are statically linked code that ships with and is tested with the editor.
  - Data packages have no code.
  - WASM modules have their own sandbox (ADR-0027): fuel, memory limits and traps are already contained.
- **Not a sandbox.** Inside the worker, a native plugin can still call the OS directly (ADR-0011's honest limit). The worker protects the editor's stability; it does not protect the user's files. The capability gate covers host-mediated I/O, as before.

## Performance
The scene crosses the process boundary as JSON (`serde_json`, `float_roundtrip`, so f32/f64 values round-trip bit for bit). Measured with a release build on the development machine: 100k vertices (positions, normals, one UV set) and about 100k triangles make 7 MB of JSON, which takes about 11 ms to encode and 13 ms to decode (`tests/isolation.rs`, `scene_json_round_trip_cost_for_100k_vertices`). An import pays one encode and one decode, plus the pipe copy. An export pays the same for the scene sent to the worker. This is small next to parsing the file itself, so shared memory is not needed at this size. It can replace the body later without changing the header protocol.

## Consequences
- Non-finite numbers. JSON cannot carry NaN or infinity.
  - Imports are unaffected: the RigHost scene API already refuses non-finite values.
  - An edited scene with NaN handed to an exporter is refused in the worker (`WORKER_REQUEST_REFUSED`, "could not be decoded"), never written partially. The in-process path would have passed the NaN to the plugin.
- Plugin logs reach the editor after the plugin call returns: the host's log service buffers them per operation. Progress streams live. After a crash, the progress, stderr and stdout noise received so far are kept; buffered log lines of the crashing call are lost with the process.
- A worker start costs one process spawn plus `rig_plugin_init` for each plugin at load time. It costs one more when an operation's grants differ from the load-time grants. That is normal: the first approved import restarts the info-only worker once.
- Selection with N worker plugins sends up to 2N quick round trips (`can_read`, `probe`) per import; each is a small pipe exchange (not measured separately; the whole 17-test isolation suite, with about 30 worker starts, runs in about 2.3 s in a debug build).
