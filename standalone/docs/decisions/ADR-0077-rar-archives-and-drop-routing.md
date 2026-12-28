# ADR-0077: `.rar` model archives, and every Studio file by drag and drop

Status: ACCEPTED (2026-12-28). Asked for by the owner ("add in rar support for both open and drag and drop, ensure every file ext we can use can be done via drag and drop"). It extends ADR-0070 (`.zip` model archives) to RAR, and makes a drop on the Studio window do what each file's own button does.

## Context

- Model downloads also come as `.rar` (two of the owner's: `Triceratops.rar`, RAR 5 with compression `v6:32M:m3`, and `nude female with hair textured.rar`). ADR-0070 skipped `.rar` with `ZIP_SKIPPED_UNSUPPORTED_ARCHIVE`.
- A drop on the Studio window always went to File → Open, so a dropped `.bwskel`, `.rigplugin`, texture image or suggestion `.json` failed with "No importer for ...", although Studio reads each of them from a button.

## Decision

### RAR

- Reader: the crate `rar-reader` 0.1.0 (BSD-2-Clause, on the ADR-0015 allow-list; safe Rust, no dependencies, a port of libarchive's reader, no UnRAR code; read only). Rejected: `unrar` (UnRAR licence, C++ code), `rarchive` and `rar-rs` (many dependencies), AGPL crates.
- `archive.rs` reads through one `Source` (`Zip` or `Rar`), so a RAR gets everything a ZIP has: the scan, the limits, the safety rules, the model rule and picker, extraction to the private temporary folder, images by file name from anywhere in the archive, and nesting (a RAR inside a ZIP, a ZIP inside a RAR, up to two levels). Report codes keep their `ZIP_` prefix, and the adapter, `import_zip` and `ZipOptions` keep their names, so existing callers and reports do not change.
- A top-level archive is a RAR by its `.rar` extension or its first bytes (`Rar!\x1a\x07`), so a RAR named `.zip` still opens. A multi-volume set is opened from its first volume; the others are looked for beside it (`name.partN.rar`, `name.rNN`). A nested archive is told apart by its first bytes, and is opened as one volume only.
- rar-reader checks every entry's checksum and never writes past an entry's declared size. Our limits are checked on the listed sizes first; rar-reader gets limits derived from ours as a second bound. An entry that fails to extract (bad checksum, damaged data) is reported and its partial file is deleted, for ZIP too.
- Unsupported: encrypted file lists (refused, `ZIP_ENTRY_ENCRYPTED`), encrypted entries (skipped, as in a ZIP), an unknown compression method (`ZIP_SKIPPED_UNSUPPORTED_COMPRESSION`), and what rar-reader does not decode (RAR 1.5–2.x compression, RAR 4 solid continuation): the entry's extraction error is reported. Writing RAR is out of scope.
- `.rar` is now an import extension everywhere `.zip` is: File → Open's filter, Batch export inputs, batch folders and patterns, the retarget panel, MCP and `--import` (`--zip-entry` works for a `.rar`). Opening a folder still does not open archives inside it (ADR-0076).

### Drag and drop

`studio/drop_files.rs` routes the first dropped file by kind (`Studio::drop_kind`):

| Dropped | Goes to |
|---|---|
| a format an importer reads, `.bonewrite`, `.zip`, `.rar`, a folder | File → Open (unsaved changes ask first) |
| `.bwskel` | Load skeleton on a scene without meshes; Load skeleton and fit to model otherwise |
| `.rigplugin` | the plugin install review (nothing is installed until confirmed) |
| `.png` `.jpg` `.jpeg` `.webp` `.gif` `.bmp` | Set base colour texture, on the selected mesh's only material or the scene's only material; when that is ambiguous the status bar says how to choose |
| `.json` | Load skeleton suggestion (not while Analyse runs) |
| anything else | the status bar lists what Studio reads |

An importer's own extension wins over the `.json` rule. More than one dropped file: the first is used and the status says so (as before).

## Consequences

- Tests: a stored RAR 5 writer in the tests (checked against 7-Zip and bsdtar with `write_test_archives_for_other_readers`) covers import against a direct import, textures elsewhere in the archive, nesting both ways, unsafe paths, links, hidden, program and duplicate entries, encryption, a bad checksum (no partial file left), a non-RAR, a RAR named `.zip`, limits and batch folders; Studio tests cover a dropped RAR and each drop kind. Compressed RAR data and multi-volume sets are not produced by the tests: decompression is rar-reader's (tested upstream), and the owner's two compressed RAR downloads import in the smoke run. Multi-volume opening is untested here.
- Licence: `rar-reader` is listed in `THIRD_PARTY.md`. BSD-2-Clause requires binary distributions to reproduce its copyright notices, conditions and disclaimer, so `THIRD_PARTY_NOTICES.txt` (new, at the root) holds its LICENSE and NOTICE verbatim, with a RAR trademark note, and ships in every package next to `THIRD_PARTY.md` (`/usr/share/bonewrite`, `/usr/share/licenses/bonewrite`, the Windows install folder). The test `third_party_notices_reproduce_rar_readers_license_and_notice` reads the locked crate through `cargo metadata` and fails when the file no longer matches, or the crate's licence changes.
