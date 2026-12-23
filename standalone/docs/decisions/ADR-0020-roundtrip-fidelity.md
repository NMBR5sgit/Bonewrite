# ADR-0020: Round-trip fidelity harness and M4 adapter gaps

Status: ACCEPTED (2026-12-22). M4 (spec §16 milestone table: "format round-trip suite, fidelity reports, OBJ/STL"). Extends ADR-0012 (glTF mapping) and ADR-0016 (FBX mapping). Supersedes the last bullet of ADR-0016's writer section ("non-empty bags are `FBX_EXTENSIONS_DROPPED`").

## Harness (`crates/roundtrip`, `bw_roundtrip`)
- **What it compares.** `diff_scenes(a, b, &DiffOptions)` compares the *canonical JSON form* of two `IrScene`s, so every serialised IR field is covered without per-field code. A field added to the IR later is diffed automatically.
- **Canonical form.** It removes representation choices that do not change meaning:
  - quaternions get a non-negative w;
  - each vertex's influences are sorted by bone, and zero weights are removed;
  - nodes are keyed by their name path (`root/child`, with duplicates as `#2`, `#3`, …) instead of id or position, and `parent` becomes the parent's path.

  Node ids and node order are therefore free, but names count. Mesh, skeleton and bone references stay positional; adapters keep those orders, as ADR-0012 and ADR-0016 require.
- **Tolerance.** Numbers are equal within 1e-5 absolute or 1e-6 relative (the f32 storage precision of vertex data). `source_metadata` and `diagnostics` are ignored by default: they say where a scene came from, not what it contains. Both settings are configurable.
- **Output.** The diff returns a sorted list of `Difference { path, kind (Changed/Missing/Added/Length), left, right, delta }`, never a panic.
  - Arrays of different length are a single `Length` difference, so one missing vertex does not produce thousands of lines.
  - `summarize` groups the differences by path pattern (indices become `*`).
- **Round trip.** `round_trip(&Registry, &scene, out, &opt)` exports to `out`, imports the file back and diffs it against `scene`. The format is whatever the registry picks for the path, so a new adapter is covered as soon as it is registered.
  - The result `RoundTrip` holds both fidelity reports and the differences, and renders deterministic text (`to_text`) and JSON (`to_json`).
- **Silent loss.** A round trip that changed data while neither report has a single non-Read entry is "silent loss", which the spec forbids. The rule is deliberately coarse: any Converted, Approximated, Dropped, Warning or Error entry counts as declaring the change. It does not try to match codes to paths.
- **CLI.** `--round-trip <file>` (repeatable) runs the harness on the imported scene. Native `.bonewrite` targets go through `bw_project`.
  - The result goes into the text output and under `round_trips` in the JSON report.
  - A failure to export or re-import exits with code 4. New exit code 7 means silent loss.
- **Golden matrix.** `crates/roundtrip/tests/matrix.rs` runs every fixture that any registered importer reads against every extension that any registered exporter writes. It renders `docs/ROUNDTRIP_RESULTS.md`; regenerate that file with `BW_BLESS=1`.
  - Any fidelity change in any adapter therefore shows up as a reviewable diff of that file.
  - Silent loss fails the test whatever the golden says.

## Adapter gaps closed
- **glTF import.** Primitive extras and extensions go to `gltf:mesh:<m>:primitive:<p>:extras` / `:extensions`. Skin extras and extensions go to `gltf:skin:<s>:extras` / `:extensions`, and `skin.skeleton` to `gltf:skin:<s>:skeleton` (`{node, name}`).
  - Before this change they were dropped without a report. They now travel in the bag (scene extras on glTF export), like the other unmapped glTF data.
- **FBX properties.** The importer keeps the following in the bag:
  - user-defined properties of models and bones (except Bonewrite's own `bonewrite_*` properties, which are read into the IR);
  - every material property the IR does not map (emissive, specular, ambient, reflection, user properties…).

  Bag keys:
  - `fbx:node:<node index>:props`
  - `fbx:bone:<skeleton>:<bone id>:props`
  - `fbx:material:<material index>:props`

  Each value has the form `{name: {type, value, user}}`.
  - `type` is one of bool, int, number, vector, color, color_alpha, string.
  - Only the element's own properties are kept; template defaults and ufbx-synthesised properties are not.
  - Properties without a portable value (blobs, references, compounds, non-finite numbers) are reported as `FBX_PROPERTIES_DROPPED`.
- **FBX writer.** The writer puts these properties back on the same elements. A name the writer already emits wins. Malformed entries are reported as `FBX_PROPERTIES_INVALID`.
  - Only bag entries left over after that count towards `FBX_EXTENSIONS_DROPPED`.
  - The manifest's `extension_bag` feature is now `fbx-properties-only`.
- **FBX provenance.** `fbx:source` describes the file a scene was read from. The writer replaces it with the new file's header and now says so with `FBX_SOURCE_REGENERATED` (Converted, Info). The first matrix run showed every FBX→FBX round trip changing it without any report entry.
- **Tests.**
  - The Blender-authored `.fbx` / `_demo.fbx` fixtures had never been loaded. They are now checked against the shared `.expected.json` goldens and the recorded header survey `fbx_axis_unit_report.json`, and demo files must report `FBX_ANIMATION_DROPPED`.
  - The glTF round-trip comparator now checks node rotation.

## Consequences
- The format-specific test comparators (`assert_same`, `assert_equivalent`) stay. They assert adapter-specific expectations (byte-identical re-export, documented FBX conversions). The harness is the shared, format-agnostic one.
- Name-keyed node matching reports a renamed node as Missing + Added rather than as Changed. That is accurate, since names are user data.

## OBJ and STL importers (`formats/obj`, `formats/stl`)
- Built in-house, import only, geometry only. Neither ever claims a skeleton, and the registry answers "no exporter" for `.obj` and `.stl` targets. Both have dynamic-load plugin twins and are registered in `bw_builtins` after glTF and FBX. Units are assumed to be metres, with a warning.
- **OBJ**:
  - one mesh and one identity root node per `o`/`g` name;
  - ngons are ear-clipped in their dominant plane; degenerate, self-intersecting or over-128-corner polygons are fanned (Approximated);
  - `usemtl` becomes submeshes in first-use order; sibling MTL `Kd`, `d`/`Tr`, `Pm`, `Pr` are read;
  - UV v is flipped to the IR's top-left origin;
  - every ignored statement kind is reported once (Dropped or Warning).
- **STL**:
  - ASCII and binary; the file is binary when its size is exactly `84 + 50 * count`;
  - one mesh per ASCII solid;
  - bit-exact position welding (`-0.0 == 0.0`); welded meshes cannot keep per-facet normals, so stored normals are Dropped and winding mismatches are counted.
- With no materials, both importers emit one whole-mesh submesh with no material, which is what glTF re-import produces. The harness treats that the same as no submeshes (canonical form).
- `FBX_SOURCE_REGENERATED` is reported on every FBX export, including scenes that never came from FBX: re-import always records `fbx:source`. The OBJ/STL rows of the matrix found this.
