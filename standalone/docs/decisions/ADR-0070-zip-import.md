# ADR-0070: Importing `.zip` model archives

Status: ACCEPTED (2026-12-26); amended 2026-12-26 (two nesting levels, see the end); extended to `.rar` archives by ADR-0077 (2026-12-28). The owner asked for downloads such as Sketchfab or CGTrader archives (a model, its textures and sidecars, sometimes a second archive inside) to open directly from the Studio (Open, drop, command line), the CLI and MCP, and for a folder of them to be importable for inspection.

## Context

- An archive download is a ZIP holding a model file plus what it references. Typical layouts:
  - `scene.gltf` + `scene.bin` + `textures/` + `license.txt`;
  - `source/<name>.fbx|glb|blend` + a root `textures/`;
  - `source/<name>.zip` (a second archive), sometimes `.rar`;
  - many STL/OBJ parts under `files/`.
- Importers read sidecars through the plugin host: `Registry::import` grants read access to the model file's folder (`read_roots`), and plugins call `RigHost.read_file`. There is no virtual file system in the host or the plugin ABI.
- Importers differ in where they look: glTF and OBJ resolve relative URIs next to the model, the FBX reader looks only next to the FBX (`formats/fbx/src/read.rs` `add_image`), so a root `textures/` folder is not seen.
- The archives are untrusted downloads: traversal entries, zip bombs, symbolic links, executables and encrypted entries all occur.
- The `zip` crate (9.10.0, stored + deflate only) is already a workspace dependency (`bw_project`, `fmt_3mf`). No new crate is added.

## Decision

### One shared module: `bw_builtins::archive`

`crates/builtins/src/archive.rs` holds everything:

- `list(reg, path, &Limits) -> Listing`: the ranked model `candidates` (entry, format, size), the `skipped` entries with a reason, the nested archives opened, non-UTF-8 names, file and byte counts.
- `import_zip(reg, path, &ZipOptions { entry, limits, temp_parent }, importer, options_json)`: same result type as `batch::import_one`.
- `batch::import_one` sends every `.zip` to `import_zip` with the rule's choice, and `batch::importable_extensions` includes `zip`. So the CLI (single run, batch export, inspection), MCP (`tools.rs` imports through `import_one`), Studio's Batch exportâ€¦ and the retarget panel's motion reader all read archives with no code of their own.
- The CLI adds `--zip-entry`; Studio's `Document::open_entry` takes the picked entry.

### Temporary folder, not a virtual file system

The chosen model's archive level is extracted into a fresh private folder (`<temp>/bonewrite-zip-<pid>-<n>`, created with `create_dir`, mode 0700 on Unix) and imported from there through the ordinary `Registry::import`.

- Every importer, built-in or plugin, in-process, WASM or worker, resolves `.bin`, `.mtl` and textures exactly as next to a file on disk. A VFS would need a new host read hook, a plugin ABI change and support in every loader (native, WASM, worker process) for a feature that only concerns import.
- The folder is removed when the import ends. A guard deletes it on drop, so errors and unwinding panics clean up too. If deletion fails the report says so (`ZIP_TEMP_NOT_REMOVED`, Warning).
- Nothing in a scene points into the folder after the import:
  - image bytes are in `IrImage.data`, and the project stores them as buffers, so a project saved from a zip import works after the folder and the archive are gone;
  - importer messages that name the folder are rewritten to `<archive>!`;
  - `source_metadata.source_path` is `<archive>!/<entry>`.
- Images the importer still could not find (empty `data`) are filled from the archive by file name, ignoring case: one in the model's own archive level first, then the shallowest, then by path. The import reports this as `ZIP_IMAGES_FROM_ARCHIVE` (Converted/Low), next to the importer's own missing-image entries, which stay. This covers the FBX + root `textures/` layout.

### Which model: a deterministic rule

Candidates are files whose extension an importer reads (or `.bonewrite`), sorted by:

1. Tier:
   - rig formats: bonewrite, glb, gltf, vrm, fbx, blend, dae, pmx, pmd, usdz, usdc, usda, usd;
   - other scene formats and formats of installed plugins: abc, x3d, x3dz, x3db, x3dj, x3dv, x3dvz, wrl, wrz, urdf, sdf, world, then unknown ones;
   - geometry or motion only: obj, ply, stl, 3mf, bvh, vmd.
2. Folder depth (a nested archive counts as one folder).
3. A file named `scene.*` first.
4. The format's place in its tier list (unknown formats alphabetical).
5. The path, ignoring case, then exactly.

The rule's choice is imported unless the caller names an entry:

- CLI `--zip-entry`, with an exact match, or a case-insensitive one when it is unique.
- Studio's "Open from archive" picker, shown whenever an archive has more than one model file, with the rule's choice preselected and marked "suggested". One model opens directly.

The report always starts with `ZIP_ENTRY_IMPORTED` (entry, format, size, and who chose it). `ZIP_OTHER_MODELS` lists the models that were not imported, with how to open them.

### Nested archives

One level of `.zip` inside the archive is opened in memory (two since the amendment below) (at most 512 MiB) inside the same limits. Its entries are shown as `outer/inner.zip!/path`, and only the chosen model's level is extracted. Deeper `.zip` files are skipped (`ZIP_SKIPPED_NESTED_DEPTH`). RAR, 7z, tar, gzip and similar archives are skipped with a hint to extract them first (`ZIP_SKIPPED_ARCHIVE_FORMAT`).

### Safety and limits

- **Refused archives.** An entry whose name contains `..`, starts with `/` or a drive letter, or contains NUL refuses the whole archive before anything is written (`ZIP_UNSAFE_PATH`, Error). Backslashes count as separators.
- **Skipped entries.** These are skipped, never written, and reported once per reason (`ZIP_SKIPPED_*`, with up to 20 names):
  - symbolic links;
  - hidden components (`.x`, `__MACOSX`, `Thumbs.db`, `desktop.ini`);
  - programs and scripts (exe, dll, com, bat, cmd, ps1, vbs, js, msi, scr, lnk, reg, sh, py, jar, so, dylib, ...);
  - encrypted entries;
  - compression other than stored or deflate;
  - names Windows cannot store (reserved characters, device names, trailing dot or space, over 255 characters per component or 1024 per path);
  - duplicates ignoring case (the first entry wins).
- Nothing from an archive is ever executed.
- **Limits** (`Limits`; the defaults):

  | Limit | Default | When it is hit |
  |---|---|---|
  | Entries | 20,000 (nested included) | the archive is refused (`ZIP_LIMIT_ENTRIES`) |
  | Total uncompressed size | 2 GiB | the archive is refused (`ZIP_LIMIT_TOTAL_SIZE`) |
  | Size of one entry | 1 GiB | the entry is skipped (`ZIP_LIMIT_ENTRY_SIZE`) |
  | Size of a nested archive | 512 MiB | the entry is skipped (`ZIP_LIMIT_ENTRY_SIZE`) |
  | Compression ratio | 200:1, for entries over 1 MiB | the entry is skipped (`ZIP_LIMIT_RATIO`) |

  Inflation is capped at the declared size plus one byte, and any difference from the header is an error for that entry, so a lying header does not get past the limits.
- **Writing.** Files are only created (`create_new`), never replaced, and only under the fresh folder. Every target path is built from the normalised components and checked to stay inside it.
- **Errors.**
  - An encrypted model gives a clear error (`ZIP_ENTRY_ENCRYPTED`: "extract the archive with its password first").
  - An archive without a model gives `ZIP_NO_MODEL`, naming any RAR/7z it holds.
  - An unknown `--zip-entry` gives `ZIP_ENTRY_NOT_FOUND`, listing the models.
  - A file that is not a ZIP gives `ZIP_UNREADABLE`.
  - Every error carries a report (`bonewrite.zip-archive`).
- Non-UTF-8 names are decoded as code page 437, the ZIP default, and reported (`ZIP_NAMES_NOT_UTF8`).

### Batch inspection

ADR-0069's batch run already supports a run with no target ("the input was only read"), but the CLI refused a folder, pattern or several inputs without `--target`. Now such a run is a batch inspection: inputs are collected as for a batch export (`.zip` archives included in folders and patterns), each is imported in a fresh scene, the per-input steps run, and the normal `batch` report is produced with no outputs. Nothing is written. `--out-dir`, `--name-pattern`, `--overwrite`, `--profile` and `--zip-entry` are usage errors there.

## Consequences

- Archives open everywhere a model file does, through one module, and every choice, skipped entry and limit is in the fidelity report.
- An import can need disk space for the extracted level (up to the 2 GiB limit) for the duration of the import.
- Archive members are not tracked as provenance beyond `source_path`. Re-opening the archive re-runs the rule or needs the same entry.

## Known gaps

- Only the chosen model's archive level is extracted. Sidecars other than images, such as a `.bin` or `.mtl`, that live in the other level (outer vs nested) are not found. Images are, by name.
- The image fallback matches by file name only. Two different textures with the same name in different folders resolve to the first by the rule above. The report says when more than one file had that name.
- MCP tools import the rule's choice. There is no `zip_entry` argument yet.
- Studio has no recent-files list, so "recent files" for archives does not apply.
- A nested archive is read into memory (at most 512 MiB each, 1 GiB together; see the amendment).
- Encrypted (ZipCrypto/AES) entries are never decrypted, by design.

## Amendment: two levels of nested archives

The first version opened one level of `.zip` inside the archive. An owner archive (`bom39-vivi.zip`) holds `source/bom39-vivi.zip`, which holds `source/bom39_vivi.zip`, which holds the glTF, so it had no model (`ZIP_NO_MODEL`, `ZIP_SKIPPED_NESTED_DEPTH`).

- `archive::MAX_NESTING` is now 2. Nested archives are opened breadth-first, and entries are named `a.zip!/b.zip!/path`. A `.zip` at the third level is skipped and reported as before (`ZIP_SKIPPED_NESTED_DEPTH`).
- Each nested archive is still capped at 512 MiB (`Limits::max_nested_bytes`). New: `Limits::max_nested_total_bytes` (1 GiB by default) caps the nested archives held in memory at once. Every opened nested archive stays in memory until the import ends, so the cap is the sum of their sizes over all levels. A nested archive that would pass it is skipped and reported (`ZIP_LIMIT_NESTED_MEMORY`, Warning), and the others are still read.
- Nested archives still count in the entry, total-size and ratio limits. Only the chosen model's level is extracted, and its sidecars are read from that level.
- The same gap as before applies: a `.bin` or `.mtl` kept in another level is not found; images are, by name.