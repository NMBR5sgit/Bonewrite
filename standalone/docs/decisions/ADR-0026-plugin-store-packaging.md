# ADR-0026: Plugin store, `.rigplugin` bundles and the `bonewrite plugin` CLI

Status: ACCEPTED (2026-12-22). M6 (spec §9.5 package layout, §9.8 lifecycle, §9.9 "user approves at install", "disabling, uninstalling, and rolling back a plugin without restarting", plugin manager, `rigplugin pack`).

## Decision
- **Module.** The store is `bw_plugin_host::store` (`PluginStore`, `pack`). It works on a registry it is handed (`&mut Registry`), so the studio and the CLI share one implementation. It does not name any concrete format.
- **Layout.** The store root is the plugins directory the studio already scans (`<user data>/plugins`):
  - `<root>/<id>/` holds the active package in the spec §9.5 layout. The directory name must equal the manifest id; `load_into` reports a mismatch and does not load that package.
  - `<root>/.store/state.json` holds the store state.
  - `<root>/.store/versions/<id>/<version>/` holds archived versions.
  - `<root>/.store/staging/` holds transient copies.
  - `.store` has no `plugin.toml`, so `Registry::load_dir` skips it. This is tested.
- **State.** `state.json` has `format = "bonewrite.plugin-store"` and `format_version = 1`. It holds:
  - the disabled ids;
  - the `Trust` approvals of store plugins;
  - a history of entries (`seq`, `action`, `id`, `version`, `previous_version`, `detail`) with increasing sequence numbers and no clock times, so the state is deterministic.

  Unknown top-level keys are kept when the file is written back. A newer `format_version` or an unreadable file is refused and never overwritten. Writes go to a temp file and then a rename.
- **Validation before any change.** A source is either a package directory or a `.rigplugin` zip; any file is read as a zip, with a note if it lacks the extension. Validation covers:
  - **Entry names.** Rejected: absolute paths, `..` or `.` components, backslashes, `:` (drive prefixes and streams), NUL, Windows device names, trailing dots or spaces, symlinks, duplicates, names that differ only in letter case, and a file that is also a directory.
  - **Hidden entries** (`.git`, `.store`, …) are skipped and listed in the notes.
  - **Limits:** 1 GiB total and 10 000 entries, configurable through `Limits`. Declared zip sizes are checked first. The actual bytes are checked again during extraction.
  - **Manifest:** it must parse, its API major must match, and its version must be usable as a directory name.
  - **Code:** the package must have a library in `bin/<platform_dir()>/` (same rule as `locate_library`), or a `module.wasm`, or only data kinds.
- **Inspect and install.**
  - `inspect` returns an `InstallPreview` (manifest, capabilities, kinds, backend here, per-platform contents, installed and archived versions, files, notes) and writes nothing.
  - `install` stages the package (copy or extraction) in `staging/`, validates the staged copy again, and refuses:
    - approvals of capabilities the manifest does not declare;
    - ids owned by a built-in;
    - ids loaded from another directory;
    - sources inside the store.
  - An update keeps earlier approvals that the new manifest still declares; dropped ones are noted. It then unloads the plugin first (Windows cannot replace a loaded DLL), archives the active version (replacing an older archive of the same version only after success), moves the staged copy into place and loads it.
  - **If loading fails, everything is put back:** the archive becomes active again, approvals are restored, and the old version is reloaded. The `StoreError::LoadFailed` message says so ("rolled back to version X, which is loaded again" or "nothing was installed"). Staging is removed on every path.
- **Other operations.** None of them needs a restart.
  - `uninstall` archives the active version, then clears its approvals and disabled flag.
  - `disable` unloads immediately. `enable` loads immediately; if loading fails, the plugin stays disabled.
  - `rollback` makes the newest archived version older than the active one active; when there is none, it takes the newest archive. For an uninstalled id it reinstalls the newest archive. `rollback_to` picks an explicit version. Versions are ordered per dot-separated part, numerically where both parts are numbers and as strings otherwise.
  - `set_approval` persists the change and reloads the plugin.
  - `load_into` adds the store approvals to the registry's existing trust (built-ins, `--allow`) and loads every enabled package.
- **Bundles.** `pack` validates the manifest. It requires code for at least one platform, or a `module.wasm`, or data kinds only. The output must not be inside the package.

  It writes a deterministic zip: entries sorted, `/` separators, files only, fixed 1980-01-01 timestamps, mode 0644, deflate, temp file then rename. Hidden entries are left out. The report lists the files, the platforms that have binaries, wasm/data, and what was skipped. Two runs give identical bytes (tested). The extension constant is `bw_core::naming::PLUGIN_BUNDLE_EXTENSION`.
- **CLI.** `bonewrite plugin list|inspect|install|uninstall|enable|disable|rollback|approve|revoke|pack` (in `crates/cli/src/plugin_cmd.rs`):
  - Options: `--approve <cap>`, `--approve-all`, `--to <version>` and `--report text|json`.
  - `--plugins-root <dir>` overrides the default `<user data>/plugins`.
  - Exit codes: 0 ok, 2 usage, 5 load failure (the store rolled back), 8 for any other store refusal or failure.
  - The conversion mode now loads enabled store packages through `PluginStore::load_into`, after the built-ins and the `--plugin-dir` packages. `--plugins-root` works there too, and `--plugin-dir` is unchanged.
- **Error type.** `StoreError` separates `Invalid`, `Io`, `Conflict`, `NotInstalled`, `NoArchive`, `LoadFailed { recovery }` and `State`. Each message says what happened and what was or was not changed.

## Consequences
- The studio still calls `bw_builtins::registry` with `<user data>/plugins` as a plain plugin directory. That already loads store packages, but ignores the disabled flags and the store approvals. The plugin-manager UI (enable/disable/update/uninstall buttons) and the move of the studio to `PluginStore::load_into` are left to the app-ui work package; the store API is ready for it.
- The format cdylibs in this workspace share their ids with the built-ins, so the store refuses them in the CLI and the studio. The CLI end-to-end test builds a throwaway cdylib that re-exports the STL importer under its own id.
- A WASM package passes validation. It only loads in a registry that has a WASM `PackageLoader`; without one, install fails and rolls back with that message.
- There are no signatures yet (spec §9.9 "where applicable"). Bundles are verified structurally only. Native code still runs in-process as trusted code, and the preview says so.
- Concurrent store changes from two processes are not locked against each other. Each operation writes state only after its file moves have succeeded.
