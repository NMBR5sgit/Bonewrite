# ADR-0075: Binary USD (`.usdc`, "Crate") import and export

Status: ACCEPTED (2026-12-27). The owner asked for binary USD: import and export of `.usdc` files, and `.usdz` packages whose root layer is `.usdc`. It extends ADR-0058, which rejected USDC with `USD_USDC_UNSUPPORTED`. Those statements in ADR-0058 are superseded by this ADR.

## Context

- Most USD tools (Blender's default, Omniverse, Houdini, Apple's converters) write `.usdc`. A `.usdz` almost always has a `.usdc` root layer. Under ADR-0058 every such file needed a manual `usdcat` step.
- There is no written specification of the Crate format. The only references are OpenUSD's implementation (`pxr/usd/sdf/crateFile.cpp`, `crateDataTypes.h`, `integerCoding.cpp`, `pxr/base/tf/fastCompression.cpp`) and second implementations.
- OpenUSD is under the Tomorrow Open Source Technology License 1.0 (ADR-0058). Bonewrite is MIT OR Apache-2.0. No OpenUSD code is copied or translated. The OpenUSD sources were **read** to find out what to look for: section names, the type-id table order, what the integer coding does. Every fact the code relies on was then **verified in bytes** of files written by pxr itself.
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). USD is already built in (`fmt_usd`) and ships as the `fmt_usd_plugin` package. Binary support goes into the same crate and the same plugin id.

Sources, and what was learned from each:

| Source | Used for |
|---|---|
| OpenUSD `release` branch (TOST-1.0), read only | Names and order of the sections (`TOKENS`, `STRINGS`, `FIELDS`, `FIELDSETS`, `PATHS`, `SPECS`); the order of the value type ids; the version history (which version added compressed arrays, payload list ops, time codes); that `TfFastCompression` splits input into LZ4 chunks. |
| Files written by the `pxr` module of Blender 5.3 (OpenUSD 26.08, reported as pxr 0.26.8), created with Bonewrite's fixture scripts | The ground truth for every layout fact below. Each binary file has a `.usda` oracle that pxr saved from the same layer, so every value the reader decodes has a known correct answer. |

tinyusdz (Apache-2.0) and public write-ups of the layout were allowed as secondary references. No code from them, or from any other Crate implementation, is used, and no fact in this ADR rests on them alone: each one is backed by the bytes of a pxr-written file.

The work-area tools (not shipped, under `bw_work/usdc/scripts/`) are: `make_fixtures.py` and `make_values.py` (fixtures), `crate_dump.py` (a section and value dumper used to read the bytes), and `check_pxr.py` / `count_pxr.py` (opening Bonewrite's output with pxr). pxr is never used at run time and is not a build dependency.

## Decision

### Shared layer model, one importer

`formats/usd/src/usdc` (MIT OR Apache-2.0) turns a Crate file into the **same** `usda::Layer` model the USDA text parser produces, and writes Crate from that model. Composition (`compose.rs`), scene building (`read.rs`) and the IR mapping are therefore shared. There is no second importer. `lib.rs::parse_layer` picks the parser by magic (`PXR-USDC` in the first 8 bytes, whatever the extension), for the root layer, every sublayer, reference and payload, and the root layer of a `.usdz`.

The modules are:

- `codec.rs`: `TfFastCompression` framing (a chunk count byte; 0 means a single LZ4 block, otherwise that many `i32` size + block pairs, each at most `0x7E000000` input bytes), and the compressed integer coding used for index tables and int arrays.
- `reader.rs`: Crate → `Layer`.
- `writer.rs`: `Layer` → Crate.
- `mod.rs`: value type ids and half-float conversion.

### Format facts (verified in pxr 26.08 files)

- **Bootstrap** (88 bytes): `PXR-USDC`, version major/minor/patch in bytes 8–10, `u64` TOC offset at 16.
- **TOC**: `u64` count, then per section `name[16]` (NUL padded), `u64` start, `u64` size.
- **TOKENS**: `u64` count, `u64` uncompressed size, `u64` compressed size, then an LZ4 block of NUL-terminated strings. **STRINGS**: `u64` count + `u32` token indices.
- **FIELDS**: `u64` n, compressed token-index ints, then `u64` size + LZ4 of the `n` 8-byte value reps.
- **FIELDSETS**: compressed ints; each set ends with `u32::MAX`. A spec's fieldset index is the **position** of the set's first entry, not an ordinal.
- **PATHS**: `u64` path count, `u64` encoded count, then three compressed int arrays: path index; element token (negative = property name); jump (−2 leaf, −1 child only, 0 sibling only, > 0 both; a positive jump is the distance to the sibling entry). The empty path is a path index that is not part of the tree.
- **SPECS**: `u64` n, then three compressed int arrays (path index, fieldset index, spec type). Spec types: Attribute 1, Prim 6, PseudoRoot 7, Relationship 8, Variant 10, VariantSet 11.
- **Compressed ints**: `u64` compressed size, then a `TfFastCompression` block of: the most common delta (4 or 8 bytes), 2-bit codes (four per byte, lowest bits first: 0 = the common delta), then the non-common deltas: 1 and 2 are `i8`/`i16` for 32-bit lists, or `i16`/`i32` for 64-bit lists, and 3 is full width.
- **Value rep** (`u64`): bit 63 array, bit 62 inlined, bit 61 compressed, bits 48–55 type id, low 48 bits payload (an inline value or a file offset).
- **Arrays**: a `u32` rank before 0.5.0; a `u32` count before 0.7.0; a `u64` count from 0.7.0. Int arrays may be compressed from 0.5.0. Float and double arrays have codings `'i'` (stored as compressed ints) and `'t'` (lookup table + compressed indices) from 0.6.0.
- **Strings vs tokens**: `asset[]` array elements are STRING indices, but an inlined scalar asset is a TOKEN index.
- **Quaternions** are stored i, j, k, real. **Specifier**: 0 def, 1 over, 2 class. **Variability**: uniform = 1.
- **Inlining**: values of 4 bytes or less are inlined (`half2` as two halves). A double that a float holds exactly is inlined as an `f32`; time codes are always out of line.
- **List ops**: one header byte (explicit, has-explicit/added/deleted/ordered/prepended/appended bits), then the item vectors in that order.
- **Dictionaries and time samples**: their element offsets are relative (`i64`, from the position after the offset field). pxr writes 8, meaning "immediately after".
- pxr stores `variability = uniform` on every relationship. pxr 26.08 writes no connection or target child specs. pxr raises the written version to 0.8.0 when a payload list op is present and to 0.9.0 when time-code values are present. Crate keeps variants in authored order; pxr's text output sorts them by name.

### Versions

- **Read**: Crate 0.4.0 through 0.13.0 (`MIN_VERSION`, `MAX_VERSION`). Every version in that range was verified with a pxr-written file (`values_0.4.0.usdc` … `values_0.13.0.usdc`). 0.4.0 introduced the compressed structural sections; older layouts are not decoded. `values_0.3.0.usdc` (written by pxr at 0.3.0) is kept as a negative fixture.
- Anything outside the range is **detected and reported, never guessed**: `USD_USDC_VERSION_UNSUPPORTED` (Error, `RIG_ERR_UNSUPPORTED`) on the root layer. For a sublayer, reference or payload it is a Dropped entry naming the arc, and the rest of the stage is still read.
- **Write**: Crate 0.8.0 (`WRITE_VERSION`, the version pxr 26.08 writes by default for layers like ours), or 0.9.0 when time-code values are present, as pxr does.

### Import report

| Code | Category | When |
|---|---|---|
| `USD_USDC_LAYER` | Read / Info | The root layer is binary; names the Crate version. |
| `USD_USDC_UNREAD` | Dropped / Medium | A field, spec or value the reader does not decode (for example layer offsets on arcs, unknown value types, value clips). Each is named; nothing is skipped silently. |
| `USD_USDC_VERSION_UNSUPPORTED` | Error (root) / Dropped (inside composition) | The Crate version is outside 0.4.0–0.13.0. |
| `USD_PARSE_ERROR` | Error | A corrupt or truncated file (bad offset, count, compression or path tree). |

`USD_USDC_UNSUPPORTED` no longer exists.

### Export

Choosing `.usdc` as the export extension runs the existing USDA writer (ADR-0058) to build the layer and encodes it as Crate. The sibling texture files are written exactly as for `.usda`. `.usdz` export keeps its USDA root layer (ADR-0058, unchanged). The writer:

- writes token 0 as `""`, so a property's element token is never −0;
- deduplicates out-of-line values, and writes dictionary entries and time samples with relative offset 8;
- writes relationship targets and attribute connections as explicit path list ops, and marks every relationship `uniform`, as pxr does;
- gives reference items an identity layer offset and an empty `customData`, and payload items a layer offset;
- does not write metadata keys it has no field mapping for. Each one becomes `USD_USDC_NOT_WRITTEN` (Dropped / Medium). A layer that cannot be encoded at all fails with `USD_USDC_WRITE_FAILED` (Error).

Output is deterministic: the same scene gives byte-identical files.

### Robustness

The file is untrusted. Every offset and count is checked against the file before use. Every count is bounded by the bytes left. Decompressed sizes are bounded by the declared sizes and by an LZ4 ratio of 255. Total decoded data has a budget (4 M + 8 × file length scalars). Nesting depth is limited to the text parser's `MAX_DEPTH`. Arithmetic is checked. A fuzz-style test (`corrupt_and_truncated_files_never_panic`; `BW_USDC_FUZZ=<n>` sets the count) mutates and truncates every fixture. It ran 600,000 mutations in release and 120,000 in debug without a panic, and found one integer overflow in the int decoder, now fixed.

### Dependency

`lz4_flex` 1.0.0 (MIT, pure Rust), pinned `=1.0.0`, `default-features = false`, `features = ["std"]`: the raw block API only. Without the `frame` feature it has no dependencies of its own in the lock file. It was pre-approved by the owner. It is listed in `THIRD_PARTY.md`. No other crate was added.

## Verification

- **Layer oracle** (`usdc::tests`): for every fixture, `usdc::parse(x.usdc)` equals `usda::parse(x.usda)`, where the `.usda` was saved by pxr from the same layer. This holds for all versions 0.4.0–0.13.0 and both Blender scenes, with no reader notes.
- **Scene oracle** (`usdc_imports_like_the_usda_pxr_saved`): importing `skinned_anim`, `hierarchy`, `textured.usdz` and `values_default` gives zero IR differences from importing the pxr `.usda`, and the same report codes apart from `USD_USDC_LAYER`.
- **Writer**: `written_layers_read_back_identically` writes every fixture layer and reads it back. It checks equality, no notes, byte determinism, that a second write is a fixed point, and the version bytes. `usdc_export_matches_usda_export` checks that a scene exported as `.usdc` imports the same as the same scene exported as `.usda`.
- **pxr opens Bonewrite's `.usdc`** (`check_pxr.py`, Blender 5.3 `-b`): for each of the 15 non-malformed `assets/fixtures/*.glb` exported by the CLI to `.usdc` and `.usda`, pxr opened both with no errors or warnings, and `ExportToString()` of the `.usdc` layer equals that of the `.usda` layer (15/15). `Usd.Stage.Open` and `UsdSkel` skeleton queries succeed. The re-encoded fixture layers `hierarchy` and `skinned_anim` are also identical. `values_0.8.0` and `values_default` differ only in the known gap below.
- **Conformance** (`crates/conformance/tests/usdc.rs`): the `bonewrite.usd` cdylib package passes the suite on `hierarchy.usdc` and `skinned_anim.usdc` (import, golden, determinism, lossless round trip, truncation).
- **Round-trip matrix**: the matrix gained a `usdc` column (42 cells). No existing cell changed, and every `usdc` cell equals its `usda` cell.

## Consequences

- USD import reads `.usd`, `.usda`, `.usdc` and `.usdz` (USDA or USDC root). Export writes `.usda`, `.usdc` and `.usdz`. The Studio open and export dialogs and the CLI `--target` list come from the plugin registry, so they pick up `.usdc` with no UI change.
- Known gaps:
  - The shared layer model (ADR-0058) keeps relationship targets and connections as a flat path list. A `prepend`/`append`/`add` on them is merged and a `delete` is dropped, in the text and binary readers alike. So a layer with `prepend rel x` that is re-encoded is written as an explicit `rel x`. This does not affect what a single-layer import builds.
  - Layer offsets and `customData` on reference and payload items are not read (`USD_USDC_UNREAD`).
  - Value clips, relocates and other composition arcs remain unsupported, as in ADR-0058.
  - Crate versions before 0.4.0 or after 0.13.0 are rejected.
  - `.usdz` export still uses a USDA root layer.
