# ADR-0063: Alembic (Ogawa) import

Status: ACCEPTED (2026-12-25). The owner asked for the spec Tier 3 format "Alembic (.abc)": read baked mesh caches (spec format table: `R`, `W (mesh cache)`, no skeleton, skin or rig; "Not a rig format"). Only import is built; see Consequences.

## Context

- Alembic stores baked geometry: transform hierarchies, meshes and point caches sampled over time. It has no skeletons, skin weights or rigs, so it is a source of meshes and animated transforms, not of rigs.
- Current archives use the **Ogawa** container (Alembic 1.5 and later, the default of every current exporter). Older archives use **HDF5**, which needs the HDF5 C library.
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). Like USD (ADR-0058) and URDF (ADR-0059) the plugin is built in and also ships as a cdylib package.

Sources (read 2026-12-25; the format has no written specification, so the reference is the C++ library at https://github.com/alembic/alembic, `master`). The in-house reader follows the behaviour of these files and functions. No code was copied.

- Ogawa container: `lib/Alembic/Ogawa/IStreams.cpp` (`IStreams::IStreams`: magic, frozen byte, version, root offset), `IGroup.cpp` (`IGroup::IGroup`, `getChild`: child count, high-bit data flag, empty children), `IData.cpp` (`IData::IData`, `read`: size-prefixed data).
- Archive layout: `lib/Alembic/AbcCoreOgawa/ArImpl.cpp` (`ArImpl::init`: root children for file version, library version, top object, archive metadata, time samplings, indexed metadata), `OrData.cpp` (object group layout and header data with the 32 hash bytes), `CprData.cpp` (compound property layout), `ReadUtil.cpp` (`ReadPropertyHeaders`: info bit fields, size hints, first/last changed index; `ReadObjectHeaders`; `ReadTimeSamplesAndMax`; `ReadIndexedMetaData`), `AprImpl.cpp` and `SprImpl.cpp` (array data/dims pairs, scalar samples, the 16-byte key in front of each sample), `Foundation.h` (`verifyIndex`, sample index mapping).
- Time sampling: `lib/Alembic/AbcCoreAbstract/TimeSamplingType.cpp` (uniform, cyclic, acyclic; `ACYCLIC_TIME_PER_CYCLE`), `TimeSampling.cpp` (`getSampleTime`, `getFloorIndex`).
- Geometry: `lib/Alembic/AbcGeom/IXform.cpp` (`IXformSchema::init`, `getChannelValues`, `get`: `.ops`, `.vals`, `.inherits`, `.animChans`, `isNotConstantIdentity`), `XformOp.cpp` and `XformSample.cpp` (`getMatrix`: op types, channel counts, degrees, order), `IPolyMesh.cpp`, `ISubD.cpp`, `IFaceSet.cpp`, `IGeomParam.h` (indexed `.vals`/`.indices`), `GeometryScope.h` (`con`, `uni`, `var`, `vtx`, `fvr`), `lib/Alembic/Abc/IObject.cpp` (instances: `isInstance`, `.instanceSource`).

## Decision

### Library: in-house Ogawa reader

| Candidate | Finding |
|---|---|
| Alembic C++ library (BSD-3) | Needs a C++ toolchain, Imath and (for HDF5) the HDF5 library in the build. Not used, as for OpenUSD in ADR-0058. |
| `ogawa-rs` 0.4.0 (crates.io) | Work in progress: no PolyMesh schema, several extra dependencies, and it memory-maps the file itself, which bypasses the host's `read_file` capability gate. Not adopted. |
| `alembic` 0.1.0 (crates.io) | Name placeholder without a reader. |

So `formats/abc` (crate `fmt_abc`, MIT OR Apache-2.0) has its own reader in three layers, all over the bytes returned by `Host::read_file`:

- `ogawa.rs`: the container. Groups and data blocks, with every offset, count and size checked against the file length before use. Self-referencing groups are rejected.
- `archive.rs`: the Alembic layer. Metadata, time samplings, indexed metadata, the object tree and property headers, and samples as `f64`/`i64`/string values for every POD type (including `f16`). Depth is capped at 256 and objects plus properties at 1 000 000. An allocation is never larger than the bytes it is read from.
- `read.rs`: the schema mapping into the IR.

No new dependency (`serde_json` and `fmt_obj`'s ear clipper are already in the workspace).

**HDF5 archives are not read.** The HDF5 signature (at offset 0 or 512) in a `.abc` file fails the import with `ABC_HDF5_UNSUPPORTED`, which tells the user to re-export with Ogawa (the default of Blender, Maya and Houdini) or to convert with `abcconvert -toOgawa`. HDF5 under another extension is not claimed.

### Space and units

Alembic has no unit or up-axis metadata. By convention (and as Blender and Maya write it) archives are Y-up and right-handed, and Bonewrite takes 1 unit as 1 metre (`ABC_SPACE_ASSUMED`). With the import option `up_axis = "z"` the archive is converted from Z-up with the same exact signed-permutation basis C as USD: transforms as C·M·C⁻¹, points and normals as C (`ABC_SPACE_CONVERTED`). The source metadata records `format = "abc"`, the source up axis, unit scale 1 and right-handedness.

Alembic polygons are clockwise (Blender's cube polygon `[0,1,3,2]` is stored as `.faceIndices` `[2,3,1,0]`), so the corners are reversed to counter-clockwise (`ABC_WINDING_REVERSED`). UV v is flipped (1 − v), because the IR's UV origin is top-left.

### Import options

All options have defaults, so `{}` is valid.

| Option | Values | Effect |
|---|---|---|
| `frame` | integer ≥ 0, default 0 | Sample index read for animated geometry, clamped per property. Transforms always use sample 0 as the rest pose. |
| `up_axis` | `y` (default), `z` | Source up axis (see above). |
| `point_cache` | `first_sample` (default), `morphs` | How animated points are read (below). |

### Mapping

| Alembic | IR | Report |
|---|---|---|
| `AbcGeom_Xform` object | Node. The op stack of sample 0 is composed first-op-outermost (scale, translate, axis-angle rotate, rotate X/Y/Z in degrees, matrix) and decomposed into TRS. | Unknown op types: `ABC_XFORM_OP_UNSUPPORTED`. Shear lost by the decomposition: `ABC_XFORM_SHEAR`. |
| Animated Xform (`.vals` with more than one sample) | Translation, rotation and scale channels of one clip named after the file stem, keyed at the property's sample times in seconds, linear. Quaternions keep one hemisphere. | |
| `.inherits = false` | The world transform is kept: local = inv(parent world)·M, evaluated at the union of the ancestors' key times. | `ABC_XFORM_NO_INHERIT` |
| `AbcGeom_PolyMesh` | Mesh. N-gons are ear-clipped (`fmt_obj::tri`). Faces with fewer than 3 or out-of-range corners are dropped. | `ABC_FACES_DROPPED`, `ABC_MESH_EMPTY` |
| `AbcGeom_SubD` | The control cage as a polygon mesh, without subdivision. | `ABC_SUBD_CAGE` (names the scheme) |
| Geometry parameters `N`, `uv` (and extra UV sets, `rgb`/`rgba` colours in `.arbGeomParams`) | Normals, UV sets (in archive order) and colour sets. Every scope (constant, uniform, varying, vertex, face-varying), indexed or not. Points are split into one vertex per distinct corner value. | `ABC_VERTICES_SPLIT`, `ABC_UV_SETS`; wrong counts or types: `ABC_GEOM_PARAM_DROPPED`; an animated parameter that is not read at the chosen sample: `ABC_GEOM_PARAM_INCOMPLETE`; other parameters: `ABC_ARB_GEOM_PARAM_DROPPED`; `.velocities`: `ABC_VELOCITIES_DROPPED` |
| `AbcGeom_FaceSet` children | Submeshes, one per set, each with a material named after the set (base colour 0.8 grey, roughness 0.5; shared by name). Faces in no set form a last submesh without material. A face in two sets stays in the first. | `ABC_FACESETS_TO_SUBMESHES`, `ABC_FACESET_OVERLAP`; a face set outside a mesh: `ABC_FACESET_ORPHAN` |
| Point cache (animated `P`, constant topology) | `first_sample`: the sample chosen by `frame`. `morphs`: sample 0 is the base and every other sample is one morph target `sample_NNNN`, driven by a weight channel that is 1 at its own sample and 0 at the others. With linear interpolation this reproduces the cache exactly at the samples and as linear point interpolation in between. Above `MAX_MORPH_VERTICES` (8 000 000 vertices × samples) it falls back to one sample. | `ABC_POINT_CACHE_FIRST_SAMPLE` (with the sample count), `ABC_POINT_CACHE_MORPHS` |
| Animated topology (face counts or indices change) | The sample chosen by `frame`. | `ABC_TOPOLOGY_ANIMATED` |
| Geometry object that is an Xform's only geometry child (with only face-set children) | Attached to the Xform's node (`/Cube` + `/Cube/CubeMesh` give one node `Cube` with mesh `CubeMesh`). Other geometry objects get their own identity node. | |
| Instances (`isInstance` + `.instanceSource`) | The source object's subtree is expanded again in place; meshes are shared. | `ABC_INSTANCES_EXPANDED`, `ABC_INSTANCE_UNRESOLVED` |
| Curves, Points, Camera, Light, NuPatch, Material, other schemas | Not imported. The object stays a node when it has a transform. | `ABC_CURVES_DROPPED`, `ABC_POINTS_DROPPED`, `ABC_CAMERA_DROPPED`, `ABC_LIGHT_DROPPED`, `ABC_NUPATCH_DROPPED`, `ABC_MATERIAL_DROPPED`, `ABC_SCHEMA_UNKNOWN`. Each gives the count and the object paths (the first 12). |
| `visible`, `.userProperties` | Not imported. | `ABC_VISIBILITY_IGNORED`, `ABC_USER_PROPERTIES_DROPPED` |
| Archive metadata | Writer application and Alembic version. | `ABC_ARCHIVE_INFO`; nothing mappable: `ABC_EMPTY_ARCHIVE` |

Errors that fail the import:

| Code | Cause |
|---|---|
| `ABC_HDF5_UNSUPPORTED` | HDF5 archive. |
| `ABC_VERSION_UNSUPPORTED` | Ogawa version other than 1, file version above 1, or library version below 9999. |
| `ABC_NOT_FROZEN` | The writer did not finish the file (frozen byte not 0xff). |
| `ABC_PARSE_ERROR` | Truncated or corrupt structure, with the reason. |

A mesh whose samples cannot be read is skipped with `ABC_SAMPLE_ERROR` (Dropped, High), and the rest of the archive is imported.

### Sniffing

Files starting with the Ogawa magic score 100, so `.abc` files are recognised regardless of extension. The HDF5 signature scores 80 only for `.abc`, so the clear HDF5 error is shown instead of "no importer".

## Validation (2026-12-25)

- **Fixtures** (`crates/conformance/tests/samples/abc/`, CC0, made from primitives by `gen_fixtures.py` in Blender 5.3 with its built-in Alembic exporter, Ogawa, library version 1.8.3):
  - `static_cube`: one cube.
  - `hierarchy_anim`: Root → Arm → Hand, with Root and Arm animated over 5 frames.
  - `deform_cache`: a 4×4 grid with a wave deformation over 4 frames (a point cache).
  - `uv_normals_facesets`: a hexagonal prism with UVs, custom normals and two materials (written as face sets).
  - `misc_schemas`: a Subdivision-surface cube, an empty, a Bézier curve and a camera.
- **Reference reader:** Blender's own Alembic importer read every fixture back, and `dump_blender.py` wrote what it saw to `<name>.blender.json`. The unit tests compare against these files: vertex positions, triangle counts, world matrices at every frame, rest = first sample, corner normals and UVs, face-set face counts, point-cache samples (with `frame` and with `morphs`), and the empty's and the camera's placement. The camera is compared by position only, because Blender adds a −90° X turn to camera transforms on export and removes it on import. PyAlembic was not available (it is not on PyPI), so Blender is the only independent reader.
- **Synthetic archive:** the tests build a minimal Ogawa/Alembic archive with their own writer (a triangle with an animated translate/rotateY/scale stack, indexed face-varying UVs, vertex normals, a face set, a camera and an instance). This checks the parser apart from Blender's output, including size hints, indexed metadata and constant-sample mapping.
- **Robustness:** every prefix of every fixture and of the synthetic archive is an error (not a panic) at the archive layer, every 61st prefix also through the plugin host, and 150 rounds of random byte corruption per file never panic. Imports are deterministic, and the dynamically loaded cdylib gives the same scene and report as the built-in.
- **Conformance:** the suite passes on the cdylib package, with goldens for the five fixtures. Round-trip checks are skipped because there is no exporter.

## Consequences

- Alembic is a built-in, import-only format: `.abc` (Ogawa).
- Not done, and why:
  - **No export.** The spec lists "W (mesh cache)", but the capability matrix and the owner's request for this step are import-only. An Ogawa writer would be a separate decision. (Done since: ADR-0065 writes baked mesh caches.)
  - **No HDF5.** It needs the HDF5 C library. Reported, with the conversion route.
  - No curves, points, cameras, lights, NURBS or materials. Spec: "Not a rig format". All are reported.
  - No subdivision (control cage only), and no velocities, visibility or user properties.
  - A point cache is one sample, or morph targets (not a vertex-animation track, which the IR does not have).
  - Units and up axis are assumed, because Alembic does not record them.
