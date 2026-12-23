# ADR-0039: Corrupt project and recovery-data handling

Status: ACCEPTED (2026-12-22). M10 production hardening (spec §14.2 "Crash recovery and corrupted project handling", §6.6.5 autosave every 2 minutes). Changes no on-disk format: `.bonewrite` schema stays 1.3, `.bwskel` 1.1, `session.json` only gains tolerance for missing fields.

## Context
Project files and the autosave directory are read back after the worst moments of a session: a crash mid-write, a full disk, a bad copy, a hand edit, a file from a newer build, or a hostile download. The product rule is that data is never silently discarded, and the loaders must not take the Studio down with them. An audit of `bw_project` and `recovery.rs` found:

- `r.count * dtype.byte_size()` on a count read from the manifest overflowed (a debug-build panic, a wrong comparison in release).
- `load(path)` read the whole file before any size guard, and `read_entry` reserved up to 1 GiB from a size field in the archive.
- Missing manifest buffers (`positions`, `indices`, morph, skin) became **empty arrays without a word**; unreferenced archive entries (`../x`, stray files) and unused manifest buffers were ignored without a report.
- Duplicate entry names were silently resolved to one entry by the zip reader.
- One damaged optional section (`extensions`, `diagnostics`, `animations`, `source_metadata`) made the whole project unloadable.
- Index/skin/morph arrays whose lengths did not match the vertex count loaded and could fail later in the viewport.
- `load_skeleton` computed `id + 1` on ids read from the file (overflow panic at `u32::MAX`).
- Recovery: a damaged `session.json` silently turned into an empty `SessionMeta`; an unreadable autosave was offered as recoverable and only failed on click; an interrupted write left `*.tmp` fragments unreported; a failed project save left its temp file behind.

## Threat model
Inputs are untrusted bytes: any prefix of a valid file (crash, partial copy), random bit damage, structurally valid archives with lying fields (sizes, counts, hashes, versions), hand-edited JSON, archives crafted to exhaust memory or disk (zip bombs, absurd counts), archive entry names meant for path traversal, and files from a newer build. Out of scope: an attacker who can also rewrite valid hashes and CRCs to make a well-formed but malicious scene (that is a content question for the Studio, not a parser one), and the plugin/worker boundary (ADR-0029).

## Decision
**Rule:** loading never panics, never reads or reserves memory based on an unchecked size, and ends in exactly one of three outcomes: a typed `ProjectError`; a scene with an empty loss list; or a scene plus **`Dropped`/`Warning` entries in the `FidelityReport`** naming every part that was not loaded. `Document::open` already stores that report in `Document::reports`.

**Rejected (typed error):**
| Damage | Error |
|---|---|
| not a readable zip, truncated archive, CRC failure | `Zip` / `Io` |
| missing/oversized `manifest.json` or `scene.json`, wrong `format` id | `Format` |
| JSON syntax error or wrong type in manifest, or in a required scene section (nodes, meshes, skeletons, materials, rig) | `Json` |
| schema major != 1, unparsable version string | `UnsupportedVersion` |
| archive declares more than `MAX_TOTAL_UNCOMPRESSED` (8 GiB) in total, or the file itself is larger | `Format` |
| duplicate entry names (end-of-central-directory count != distinct entries) | `Format` |
| a *required* buffer missing, hash-mismatched, wrong dtype/size, or with an overflowing count: positions, indices, morph positions, skin counts/bones/weights | `Format` |
| index >= vertex count; skin or morph arrays that do not have one entry per vertex | `Format` |

**Recovered with a report (`Dropped`):**
| Damage | Code | Result |
|---|---|---|
| damaged `extensions`, `diagnostics`, `source_metadata`, `animations` section | `PROJECT_SECTION_DAMAGED` | section left at its default, rest loads |
| damaged, missing or wrong-length normals, tangents, colour sets, morph normal deltas | `PROJECT_BUFFER_DAMAGED` | that attribute is omitted |
| damaged UV/colour set *k* | `PROJECT_BUFFER_DAMAGED` | sets *k* and later are omitted (order must stay stable) |
| archive entries this format does not define (stray files, `../x`, absolute paths) | `PROJECT_UNKNOWN_ENTRY` | not loaded; nothing is ever extracted to disk |
| manifest buffers that no mesh feature consumed | `PROJECT_BUFFER_UNUSED` | not loaded |
| unknown JSON fields | `PROJECT_UNKNOWN_FIELD` (existing) | not loaded |
| newer minor schema | `PROJECT_NEWER_MINOR` (existing) | loads |

**Limits.** Total declared uncompressed size 8 GiB (existing; now also applied to the file size before it is read); `read_entry` reserves at most 16 MiB up front and reads at most the declared size + 1 byte, so a lying size field neither reserves nor reads more; JSON nesting stays at serde_json's recursion limit (128); `session.json` larger than 1 MiB is not read.

**New API.** `bw_project::verify_archive(path)`: cheap probe (archive opens, limits hold, manifest names this format and a readable major, `scene.json` exists) without decoding the scene.

**Atomic writes.** `bw_project::save` and the autosave metadata write: temp file in the target directory, `sync_all`, rename over the target; the temp file is removed on failure. A crash therefore leaves the old complete file or the new complete file, plus at most a `*.tmp` fragment.

**Recovery scan.** `recovery::scan(root)` returns `Scan { recoverable, broken }`; `find_recoverable` is `scan(..).recoverable`.
- A leftover session whose autosave fails `verify_archive` goes to `broken` with a reason and is **left on disk untouched**.
- A damaged/missing/oversized `session.json` keeps the autosave offered (title "Untitled (recovered)") with a warning in `Recoverable::warnings`; `SessionMeta` accepts partial files (`#[serde(default)]`).
- `autosave.bonewrite.tmp` / `session.json.tmp` fragments from a crash are removed and reported in `warnings`; the previous complete autosave is used.
- A corrupt `undo.journal` is irrelevant: the journal is never reused after a crash (ADR-0017). Sessions with no autosave file are still deleted, as before.
- Stale lock files are harmless: the OS lock, not the file's existence, decides liveness; live sessions are never touched.

## Consequences
- `crates/project/tests/corrupt.rs` is the regression suite: truncation at every byte offset, four deterministic bit flips at every offset plus 1,500 random smashes (must never change the scene without a report), every entry removed, every manifest key removed, extra/traversal-named entries, duplicates, malformed and wrongly typed JSON, absurd counts, zip-bomb over and within the limit, version matrix, damaged optional vs required parts, and the same for `.bwskel`. Every mutation runs under `catch_unwind`, and the failure lists the mutations that panicked. About 6 s in the debug profile. `recovery::tests` covers the recovery side (about 2 s).
- Loading a project that older builds loaded "successfully" can now fail or report: a project whose required buffer was missing used to open with an empty mesh. That is the intended change.
- Unknown archive entries and unused buffers now show as `Dropped` on files written by newer minor versions; the write side is unchanged.
- The Studio still shows only the load report and `Recoverable` entries it already knows. Showing `Scan::broken` and `Recoverable::warnings` in the recovery dialog is a small follow-up in `studio.rs` (the Studio calls `find_recoverable`; switching it to `scan` and listing the two new fields needs no other change).
- Not covered: `bw_ir::validate` semantics (bone indices inside a skeleton, submesh ranges), format importers (glTF/FBX/OBJ/STL have their own fuzz/conformance work), and deflate bombs that stay under the declared-size guard but exceed memory on a small machine (the declared total is the bound).
