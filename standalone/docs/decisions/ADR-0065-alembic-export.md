# ADR-0065: Alembic (Ogawa) mesh-cache export

Status: ACCEPTED (2026-12-25). The owner asked for the writer half of the spec Tier 3 row "Alembic (.abc)": `W (mesh cache)`, which ADR-0063 deferred. The plugin `bonewrite.abc` now writes Ogawa `.abc` archives. A skinned or morphed scene is baked into point-cache samples; the skeleton and rig are not written.

## Context

- Alembic stores baked geometry, not rigs (spec: "Not a rig format"). A mesh cache is what a renderer, compositor or simulation tool needs from a rigged character: the deformed points per frame.
- ADR-0063 reads Ogawa archives. Its tests built synthetic archives with a test-only Ogawa writer (`ogawa_write.rs`). That writer is now production code; the tests use the same one, so there is one encoder.
- The IR already has a deterministic CPU evaluator (`bw_rig_engine`, ADR-0040): `sample_clip`, `apply_constraints` and `deform_mesh` (morph targets, then linear-blend skinning). The Studio preview (`app-ui/src/pose_mode.rs`, `PoseMode::preview`) uses exactly this order.
- Plugins are ABI v3 (ADR-0053). A v3 exporter gets the scene through the host's scene API and the rig data as JSON, and must report its own rig losses (the host does not report them for v3, `crates/plugin-host/src/lib.rs`, `report_unexposed_for`).

## Sources

The layout is that of the BSD-3 Alembic reference implementation (https://github.com/alembic/alembic, `master`, read 2026-12-25). No code was copied; the writer follows the behaviour of these files and functions, which are cited per item in `formats/abc/src/ogawa_write.rs`:

- Ogawa container: `lib/Alembic/Ogawa/OArchive.cpp`, `OGroup.cpp`, `OData.cpp` (magic, frozen byte, version, root offset; groups and size-prefixed data; the data bit and the empty group / empty data offsets; children written before parents).
- Archive root: `lib/Alembic/AbcCoreOgawa/AwImpl.cpp` (`AwImpl::init`, `AwImpl::~AwImpl`: file version, library version, top object, archive metadata, time samplings, indexed metadata), `Foundation.h` (`ALEMBIC_OGAWA_FILE_VERSION`), `MetaDataMap.cpp` (`getIndex`, `write`).
- Objects and properties: `OwData.cpp` (`OwData::writeHeaders`), `OwImpl.cpp`, `CpwData.cpp`, `CpwImpl.cpp`, `SpwImpl.cpp`, `ApwImpl.cpp`, `WriteUtil.cpp` (`WritePropertyInfo`, `WriteDimensions`, `WriteData`, `WriteTimeSampling`, `HashPropertyHeader`, `HashDimensions`): property header bit fields, first / last changed sample indices, the 16-byte key in front of each sample, shared identical data blocks.
- Hashes: `lib/Alembic/Util/Murmur3.cpp` and `AbcCoreAbstract/ArraySample.cpp` (`ArraySample::getKey`: sample keys), `Util/SpookyV2.cpp` (property and object digests).
- Metadata text: `AbcCoreAbstract/MetaData.h` (`serialize`), `Util/TokenMap.cpp`.
- Schemas: `lib/Alembic/AbcGeom/OXform.cpp` and `XformOp.cpp` (`getOpEncoding`: `.ops`, `.vals`, `.inherits`, the matrix op), `OPolyMesh.cpp` (`P`, `.faceIndices`, `.faceCounts`, `N`, `uv`, `.selfBnds`), `OFaceSet.cpp` (`.faces`), `OGeomParam.h` (indexed `.vals` / `.indices`), `GeometryScope.cpp` (`vtx`, `fvr`), `AbcGeom/ArchiveBounds.cpp` (`.childBnds` on the top object).
- The object and property metadata strings (`schema`, `schemaBaseType`, `schemaObjTitle`, `geoScope`, `interpretation`, `isGeomParam`, `podName`, `podExtent`, `arrayExtent`, `sourceName`) match what Blender 5.3's built-in exporter (Alembic 1.8.3) writes into the ADR-0063 fixtures.

## Decision

### Writer

- `formats/abc/src/ogawa_write.rs`: Ogawa file version 0, library version 10803 (the 1.8.3 layout). Samples are streamed per property. A sample equal to the previous one is not stored (the property records its first and last changed index), and identical data blocks anywhere in the archive are written once (keyed by hash, compared by bytes). A constant property therefore costs one block.
- Archive metadata: `_ai_Application = Bonewrite`, `_ai_AlembicVersion = "Bonewrite Alembic writer <version> (Ogawa, Alembic 1.8 layout)"` (who wrote it, not a claim to be the Alembic library), and `FramesPerTimeUnit` (fps, 6 decimals) when a clip is baked. **No `_ai_DateWritten`**: the output depends only on the input, so equal scenes give byte-identical files. The reader treats the key as optional.
- Every count and offset is checked; problems are `Err(String)` and become `ABC_WRITE_FAILED`, never a panic.

### Dependencies

`fmt_abc` now depends on `bw_ir`, `bw_rig_engine`, `bw_core` and `bw_plugin_host`. It is the first production plugin to use the rig engine and the plugin host (other plugins use them only in tests):

- Baking needs the evaluator. Re-implementing clip sampling, constraints and skinning in the plugin would give a second, diverging copy; the point of the export is that the cache shows what the Studio shows.
- The rig data crosses the ABI as JSON. `bw_plugin_host::rig_json::apply` is the host's own parser for it, so the constraints the bake evaluates are exactly the host's.
- `formats/abc/src/scene.rs` rebuilds an `IrScene` from the v3 `SceneReader` (handle indices as ids, bone ids from `BoneInfo`, channel targets by kind, extensions, rig JSON). The cdylib still loads like any third-party plugin; the dependency is static code, not a host back door.

### Validate and export

- `validate` reports what holds for any options: the scene-reading issues and the plan issues (losses, renames, face sets, skin statistics).
- `export` bakes, reports only the issues `validate` has not already reported (the host merges both), and writes through `RigHost.write_file`. An error issue (`ABC_CLIP_MISSING`, `ABC_TOO_MANY_SAMPLES`, `ABC_WRITE_FAILED`) writes nothing and returns `RIG_ERR_INVALID`. Cancelling stops at the next sample.

### Options

Schema with `additionalProperties: false`; every property has a default.

| Option | Default | Meaning |
| --- | --- | --- |
| `clip` | 0 | the clip to bake (index); -1 writes the rest pose as one sample. A scene without clips always writes one sample. |
| `fps` | 0 | samples per second, 0 to 1000; 0 uses the clip's rate when every key sits on a whole frame of it (smallest key gap, rounded, keys within 1e-3 frame), else 30 |

### Timing

- Baked clip: from the earliest first key to the latest last key, `n = ceil((hi - lo) * fps) + 1` samples at `t_i = lo + i / fps` (the last sample may lie up to one frame past the last key, where the clip holds). One uniform time sampling (`1 / fps`, start `lo`) for every animated property. More than 100 000 samples is an error (`ABC_TOO_MANY_SAMPLES`).
- Rest pose: one sample on the identity time sampling.

### Bake (per sample, as the Studio preview)

`sample_clip` (bone pose, node locals, morph weights) or the rest pose, then `apply_constraints` (with rest node worlds, as the preview), then `deform_mesh` per mesh with a `SkinCache` built once per mesh. Points are the skinned positions, or the morphed positions for an unskinned mesh. Normals are the skinned normals, else the mesh normals. Morph normal deltas are not applied, as in the preview (`ABC_MORPH_NORMALS_IGNORED`).

### Mapping

| IR | Alembic |
| --- | --- |
| node | `AbcGeom_Xform_v3` object, one matrix op; `.vals` = the sampled local transform per sample, `.inherits` true. Parent cycles are cut and reported. |
| mesh carried by a node | `AbcGeom_PolyMesh_v1` child of the node's Xform; points in the node's space (the space the renderer draws them in, ADR-0012). A mesh carried by several nodes is written under each (identical samples stored once); a mesh on no node is written at the root. |
| vertices, triangles | one point per IR vertex (no welding), so the vertex order round-trips; `.faceCounts` all 3; corners reversed (Alembic winds clockwise). Triangles with out-of-range indices are dropped and counted. |
| normals | `N`: face-varying, indexed (`.vals` one per vertex and sample, `.indices` per corner, stored once) |
| UV set 0 | `uv`: face-varying, indexed, `sourceName = UVMap`, V flipped back to Alembic's bottom-left origin (1 - v) |
| more UV sets, colour sets | `.arbGeomParams`: `UVMap_<n>` (vector, extent 2) and `Col`, `Col_<n>` (vertex scope, `rgba`, extent 4) |
| submeshes | `AbcGeom_FaceSet_v1` children, one per material named after it (`submesh_<index>` without one); `.faces` sorted |
| bounds | `.selfBnds` per mesh, per face set and per sample; `.childBnds` on the top object (world bounds of every instance) |
| names | `/` and NUL replaced by `_`, empty names get `node_<i>` / `mesh_<i>`, sibling duplicates `_1`, `_2`, ...; reported with examples |
| skeleton, skin, morph targets, constraints | baked into the samples, not written |
| materials, images, tangents, rig data, extensions | not written, reported with counts |

The importer (ADR-0063) now keeps the file's point order when every point becomes exactly one vertex (face-varying values agree at each point, as in Bonewrite's archives); it splits, and reports `ABC_VERTICES_SPLIT`, only when values differ at a point. So IR → ABC → IR keeps the vertex and index order.

### Report codes

| Code | Category | When |
| --- | --- | --- |
| `ABC_AXES` | Converted | always: Y-up metres, Alembic stores no units |
| `ABC_SKELETON_BAKED` | Converted | skeletons or skins: "the deformation is baked into vertex samples; the skeleton is not written", with counts |
| `ABC_MORPHS_BAKED` | Converted | morph targets baked at their animated or default weights |
| `ABC_MORPH_NORMALS_IGNORED` | Approximated | morph targets with normal deltas |
| `ABC_ANIMATION_BAKED` / `ABC_REST_POSE` | Converted | the clip, sample count, rate and its source, time range; or one rest sample and why |
| `ABC_CLIPS_NOT_EXPORTED` | Dropped | the other clips (one clip per archive) |
| `ABC_FACESETS` | Converted | face sets written from submeshes |
| `ABC_MATERIALS_DROPPED`, `ABC_TANGENTS_DROPPED`, `ABC_EXTENSIONS_DROPPED` | Dropped | with counts (extensions by key) |
| `ABC_RIG_DATA_DROPPED` | Dropped | constraints (evaluated in the samples), opaque constraints, expressions, attributes, selection sets, rigid attachment records, custom symmetry, with counts |
| `ABC_RIG_DATA_PARTIAL` | Warning | rig data the host parser could not apply, so the bake runs without it |
| `ABC_CHANNELS_INVALID` / `ABC_CHANNELS_SKIPPED` | Dropped / Warning | channels with unknown codes; channels `sample_clip` could not evaluate |
| `ABC_CONSTRAINTS_UNSOLVED` / `ABC_CONSTRAINTS_UNREACHED` | Warning / Approximated | constraints with missing targets or bad settings; IK / distance targets out of reach in some sample |
| `ABC_SKIN_UNWEIGHTED`, `ABC_SKIN_INFLUENCES_IGNORED`, `ABC_SKIN_RENORMALIZED`, `ABC_SKIN_UNRESOLVED` | Approximated / Converted / Warning | skin statistics of the bake |
| `ABC_FACES_DROPPED`, `ABC_MESH_EMPTY`, `ABC_ATTRIBUTE_DROPPED` | Dropped | invalid triangles; meshes without valid triangles; attributes whose length is not the vertex count |
| `ABC_MESH_UNPLACED`, `ABC_MESH_INSTANCES`, `ABC_NAMES_CHANGED`, `ABC_NODE_CYCLE` | Converted / Warning | placement and naming |
| `ABC_CLIP_MISSING`, `ABC_TOO_MANY_SAMPLES`, `ABC_WRITE_FAILED`, `ABC_SCENE_UNREADABLE` | Error | nothing written |

Messages carry counts, names and times rounded to 3 decimals, never full-precision floats, so report text is the same on every platform.

## Validation (2026-12-25)

- **Unit tests** (`formats/abc/src/write_tests.rs`, through the real plugin host): a static scene round-trips hierarchy, transforms, positions, index order, normals, two UV sets, a colour set and two face sets (materials by name). The archive layout is checked object by object (schemas, `N` and `uv` indexed face-varying, clockwise corners, no `_ai_DateWritten`). An animated scene (a two-bone skinned strip on an animated node and a morphed quad) exported at 24 fps and imported with `point_cache = "morphs"` matches `sample_clip` → `apply_constraints` → `deform_mesh` at all 25 samples within 1e-6 relative, and the node's translation comes back as 25 xform samples. Two exports give identical bytes and reports, with no code reported twice. Options cover rest pose, a missing clip (nothing written) and fps detection; names, rig data and other losses are reported. `cargo test -p fmt_abc`: 32 passed.
- **Dynamic load** (`formats/abc/plugin/tests/dynamic_load.rs`): the cdylib package exports the same bytes and reports as the built-in, for three samples and three option sets.
- **Conformance** (`crates/conformance/tests/abc.rs`): the suite passes on the cdylib package with no skipped checks, including round trips of all five samples, `options.export`, `robust.export_empty` and `cancel.export`. The ADR-0063 goldens are unchanged.
- **CLI over the fixtures**: all 37 mesh fixtures in `assets/fixtures` (glb, fbx, obj, stl, ply, dae, 3mf) export to `.abc` with exit 0 and import again with exit 0. `abc` is now an export target of `scripts/rc_matrix.ps1` / `.sh`.
- **Blender 5.3** (`bpy.ops.wm.alembic_import`, independent reader; scripts kept outside the repository): world-space evaluated vertices of our cache against Blender's own playback of the source glTF (Blender's skinning), every sample:

| Source | Samples | Max difference (m) |
| --- | --- | --- |
| `skinned_blend4.glb` | 50 at 24 fps | 8.9e-7 (by vertex index) |
| `chain_3bone.glb` | 56 at 24 fps | 9.5e-7 (by vertex index) |
| `robot_arm_hinges.glb` | 48 at 24 fps | 8.3e-7 (by vertex index) |
| `snake_16bone.glb` | 62 at 24 fps | 2.4e-6 (by vertex index) |
| `cylinder_2bone_demo.fbx` via Bonewrite GLB | 61 at 24 fps | 4.8e-7 (nearest point) |
| `quadruped_skeleton_demo.fbx` via Bonewrite GLB | 201 at 120 fps | 2.3e-6 (nearest point) |
| a 116 k-vertex skinned character (local file, not committed) | 38 at 30 fps | 2.8e-6 (nearest point) |

  Blender reads our normals exactly on the rigid robot arm (smallest dot product 1.000000). On skinned meshes the smallest dot product against Blender's own playback is 0.985 to 0.996, because Blender carries imported custom normals along the deformed surface while the rig engine skins them linearly (the Studio preview shows the latter). Rendered frames of the cache and of the source, from the same camera, show the same deformation.

## Consequences

- `bonewrite.abc` is an importer and exporter (`kinds = ["importer", "exporter"]`, capabilities `read_files`, `write_files`); `.abc` is a CLI and Studio export target.
- Not done, and why:
  - **No skeleton, skin weights or morph targets in the file.** Alembic has no place for them; the cache is the baked result. Use glTF, FBX or USD to keep the rig.
  - **One clip per archive**, at a uniform rate. Export once per clip.
  - **No materials.** Face sets keep the material names, and our importer turns them back into placeholder materials.
  - **No HDF5 output**, no SubD schema (the IR holds triangles), no velocities, no visibility, no curves or points.
  - **No welding.** One point per IR vertex keeps the order exact, but a mesh split at UV seams stays split.
  - **Size.** Points and normals are written per sample (24 bytes per vertex and sample with normals); the 116 k-vertex character at 38 samples is 105 MB. Static meshes and constant data cost one sample.
  - **Rigid attachment records** are not applied by the rig engine. Meshes that importers bind with 100 % skin weights (X3D, URDF) still move, by their skin weights.
- Observed while validating, outside this decision: Blender's own FBX import of the `*_demo.fbx` fixtures plays some animation curves differently from Bonewrite's FBX import (up to 0.8 m between keys, identical at the keys). The Alembic cache follows the IR, which matches Blender's playback of the same scene as GLB.
