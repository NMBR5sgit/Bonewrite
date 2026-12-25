# ADR-0061: MMD import (PMX / PMD models, VMD motion)

Status: ACCEPTED (2026-12-25). The owner asked for the spec Tier 3 format "PMX/PMD + VMD" (MikuMikuDance). The spec's format table lists writing too; only import is built, see Consequences.

## Context

- MikuMikuDance (MMD) models are **PMX** (2.0, 2.1) or the older **PMD**; motions are **VMD**, keyed by bone and morph *name*, so a VMD is useful only together with a model.
- MMD space is left-handed, +Y up, the camera looking along +Z, with about 0.08 m per unit (a 20-unit character is 1.6 m). Bones carry no orientation, only a head position and a tail (a bone or an offset); rotations in VMD are deltas from rest in world-aligned axes.
- MMD rigs rely on CCD IK with per-link angle limits, "append" (付与) bones that copy a share of another bone's rotation or translation, fixed-axis bones, morphs of seven kinds, rigid-body physics and display frames. The IR has CCD, limits, hinges, drivers, blend shapes and expressions, but no physics.
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). Like USD (ADR-0058), URDF (ADR-0059) and Alembic (ADR-0063), the plugin is built in and also ships as a cdylib package.

## Sources

Read 2026-12-25. The formats have no official English specification. Each structure below was read in at least two independent sources and the reader follows the fields they agree on. Where they disagree, the choice is recorded under "Disagreements". No code was copied.

- **[felix]** felixjones, "PMX (Polygon Model eXtended) 2.1" (GitHub gist `f8a06bd48f9da9a4539f`): the English PMX 2.1 field tables.
- **[saba]** benikabocha/saba (MIT), `src/Saba/Model/MMD/`: `PMXFile.cpp` (`ReadHeader`, `ReadVertex`, `ReadFace`, `ReadTexture`, `ReadMaterial`, `ReadBone`, `ReadMorph`, `ReadDisplayFrame`, `ReadRigidbody`, `ReadJoint`, `ReadSoftbody`, `ReadIndex`), `PMDFile.cpp` (`ReadHeader` … `ReadJointExt`, `ReadPMDFile`), `VMDFile.cpp`, `VMDAnimation.cpp` (`SetVMDBezier`, `VMDBezier::FindBezierX`, key evaluation).
- **[three]** three.js r170 (npm `three@0.170.0`, MIT): `examples/jsm/libs/mmdparser.module.js` (`Parser.prototype.parsePmd`, `parsePmx`, `parseVmd`, `DataView.getIndex`, `DataCreationHelper.leftToRight*`), `examples/jsm/loaders/MMDLoader.js` (`GeometryBuilder` IK limits and grants, `MaterialBuilder` side, `AnimationBuilder` `pushInterpolation`, `CubicBezierInterpolation`).
- **[mmd_tools]** UuuNyaa/blender_mmd_tools (GPL-3.0): consulted **for facts only** (its 0.08 m-per-unit import scale, the default adopted here). No code or structure was taken.

Per structure:

| Structure | Sources |
| --- | --- |
| PMX header, globals, text encoding, index sizes | [felix] Header, Globals, Index Types; [saba] `ReadHeader`, `ReadIndex`; [three] `parsePmx` header, `getIndex` |
| PMX vertex (additional UV, BDEF1/2/4, SDEF, QDEF, edge scale) | [felix] Vertex, Deform Types; [saba] `ReadVertex`; [three] `parsePmx` vertices |
| PMX faces, textures | [felix] Surface, Texture; [saba] `ReadFace`, `ReadTexture`; [three] |
| PMX material (flags, sphere mode, toon, index count) | [felix] Material; [saba] `ReadMaterial`; [three] |
| PMX bone (flags, tail, append, fixed axis, local axis, external parent, IK) | [felix] Bone; [saba] `ReadBone`; [three] `parsePmx` bones |
| PMX morph (group, vertex, bone, UV ×5, material, flip, impulse) | [felix] Morph; [saba] `ReadMorph`; [three] (flip and impulse in [felix], [saba]) |
| PMX display frames, rigid bodies, joints | [felix]; [saba] `ReadDisplayFrame`, `ReadRigidbody`, `ReadJoint`; [three] |
| PMX 2.1 soft bodies | [felix] Soft Body; [saba] `ReadSoftbody` (not in [three]) |
| PMD (header, vertices, faces, materials, bones, IK, morphs with base, display lists, English block, toon names, rigid bodies, joints) | [saba] `PMDFile.cpp`; [three] `parsePmd` |
| VMD (header, bone, morph, camera, light, self-shadow, IK keys) | [saba] `VMDFile.cpp`; [three] `parseVmd` |
| VMD interpolation (byte layout, /127, Bezier evaluation) | [saba] `SetVMDBezier`, `VMDBezier`; [three] `pushInterpolation`, `CubicBezierInterpolation` |
| Handedness conversion | [three] `leftToRightVector3` (negate z), `leftToRightQuaternion` (negate x, y), `leftToRightIndexOrder` (swap 0 and 2), `leftToRightEulerRange` |
| IK limit range mirroring | [three] `MMDLoader` IK links (X and Y ranges negated and swapped) |

### Disagreements

1. **Index signedness.** [felix] and [three] read 1- and 2-byte *vertex* indices as unsigned and every other index as signed (nil −1). [saba] `ReadIndex` reads every index as unsigned and treats only 0xFF / 0xFFFF as nil. We follow [felix]/[three]. A 1-byte bone index 0x80 reads as −128 (invalid, reported) and not as 128.
2. **Soft-body LST / AST / VST.** [saba] reads them as `float`; [felix] lists them as `int`. Both are 4 bytes. The bag keeps both readings (`{"f32": …, "i32": …}`).
3. **Soft-body aero model numbering.** The sources name the enum values differently, so the raw integer is stored.
4. **QDEF.** [saba] `ReadVertex` stores QDEF weights in a way that differs from [felix] (4 bones, 4 weights). We follow [felix]. QDEF is imported as BDEF4 linear blend (`PMX_QDEF_APPROXIMATED`).
5. **PMD optional sections.** [three] reads the English block, toon names, rigid bodies and joints unconditionally. [saba] checks for the end of the file before each. We follow [saba]: each section is read only when bytes remain, and a section that is cut off is an error.
6. **VMD magic.** [saba] also accepts the older "Vocaloid Motion Data" header. [three] requires "Vocaloid Motion Data 0002". We require 0002 (the older layout has 10-byte model names) and reject the rest with `VMD_INVALID`.
7. **Which key's curve governs a segment.** [three] `CubicBezierInterpolation` uses the curve stored on the *later* key (`params[i1 …]`). [saba] evaluates `key0`'s Bezier. We follow [three], which matches how MMD stores a key's curve: the curve leading *into* it.
8. **One-frame gaps.** [three] does not interpolate between keys one frame apart (a step). We resample at whole frames, which gives the same values there, but channels are linear between those samples.

## Decision

### Scope

- Import only: `kinds = ["importer"]`, `ENTRY.get_exporter = None`, capability `read_files`. One plugin reads `.pmx`, `.pmd` and `.vmd`.
- Crate `formats/pmx` (`fmt_pmx`) plus the cdylib twin `formats/pmx/plugin` (`fmt_pmx_plugin`). It is registered in `bw_builtins`.
- Text: PMX UTF-16LE or UTF-8. PMD and VMD use Shift-JIS through `encoding_rs = "=0.8.35"` (Apache-2.0 OR MIT, plus BSD-3-Clause data; its only dependency is `cfg-if`). A name that MMD cut inside a double-byte character is not lossy. Any other decode error is reported as `PMX_TEXT_LOSSY`.

### Space and units

- Position and direction: `(x, y, −z) · scale`. Quaternion `(−x, −y, z, w)`. Triangle winding is reversed by swapping indices 0 and 2. UVs are unchanged (MMD and the IR both have a top-left origin).
- Option `scale` (metres per unit, default 0.08). Metadata: `format`, `source_up_axis "y"`, `source_unit_scale_meters`, `source_right_handed false`, `import_option.scale`, `import_option.model`. Codes `PMX_AXES_CONVERTED`, `PMX_UNITS_SCALED`.

### Skeleton

- Each bone gets the orientation `A = quat_from_to(+Y, tail direction)`, so the IR bone points along its tail like MMD's display. A zero-length tail takes the parent's A and length = one unit, reported as `PMX_BONE_LENGTH_DEFAULTED`.
- `rest_local = (A_p⁻¹ (p − p_p), A_p⁻¹ A)`; inverse bind = `inv(T(p) · R(A))`.
- Bones are sorted parents-first (`PMX_BONES_REORDERED`). Out-of-range or cyclic parents become roots (`PMX_BONE_PARENT_INVALID`).
- Every bone is `deform = true`. The original index, flags and raw fields are kept in the bone extension `pmx:bone`, and the English name in `pmx:name_en`.
- External parent and "after physics" have no IR meaning: `PMX_EXTERNAL_PARENT_DROPPED`, `PMX_AFTER_PHYSICS_IGNORED`.

### Constraints

Constraints are ordered by (deform layer, source index); per bone: fixed-axis hinge, append drivers, then IK and its limits.

- **IK → `Ccd`.** Owner = link 0, chain length = number of links, target = the IK bone, iterations = loops clamped to 1–1000 (`PMX_IK_CCD`). The unit angle limit is stored as the property `pmx:limit_angle` (`PMX_IK_ANGLE_LIMIT_DROPPED`).
  - A link list that is not a parent chain is `PMX_IK_CHAIN_UNSUPPORTED`.
  - If the effector bone is not at link 0's tail, the effector is approximated as that tail (`PMX_IK_EFFECTOR_APPROXIMATED`).
- **Link angle limits.** Mirrored like [three] (X and Y → `[−hi, −lo]`, Z unchanged), then expressed in the bone frame A.
  - If A maps the world axes to signed local axes, they become `LimitRotation` (`PMX_IK_LIMIT_APPROXIMATED`: MMD clamps inside the solver, the IR clamps after it).
  - Else if exactly one axis is free, a hinge.
  - Else `PMX_IK_LIMIT_DROPPED`.
  - PMD has no limit records; MMD's implicit knee rule is not applied (`PMD_KNEE_LIMIT_NOT_APPLIED`).
- **Fixed axis → `Hinge`** about `A⁻¹ · axis` (`PMX_FIXED_AXIS_HINGE`).
- **Append rotate → one `Driver` per Euler channel** (ratio = append ratio), only when the source's frame equals the bone's (`A_i ≈ A_s`). **Append translate → drivers**, only when the parents' frames match.
  - Drivers *replace* the channel where MMD *adds* to it (`PMX_APPEND_APPROXIMATED`).
  - Append-local, an invalid source or mismatched frames go to the bag (`PMX_APPEND_LOCAL_UNSUPPORTED`, `PMX_APPEND_UNSUPPORTED`).

### Mesh, skin, materials

- One mesh, with one submesh per material (index ranges from the per-material counts; counts that do not cover the faces in whole triangles are clamped, uncovered faces get no material, `PMX_MATERIAL_RANGE_MISMATCH`). Empty or repeated bone and morph names are made unique (`PMX_NAME_UNIQUIFIED`); VMD keys still match the source names.
- Skin weights:
  - BDEF1/2/4 → influences: invalid bones are dropped (`PMX_WEIGHT_BONE_INVALID`), duplicates are merged and the result is normalised (`PMX_WEIGHTS_NORMALIZED`).
  - SDEF is imported as BDEF2 (`PMX_SDEF_APPROXIMATED`; C/R0/R1 in `pmx:sdef`). QDEF is imported as BDEF4 (`PMX_QDEF_APPROXIMATED`; vertex list in `pmx:qdef`).
  - Unweighted vertices are reported as `PMX_VERTEX_UNWEIGHTED`.
- Bad faces are dropped (`PMX_FACE_INVALID`). Edge scale and the PMD edge flag go to `pmx:edge_scale` / `pmx:pmd_edge_flag` (`PMX_EDGE_KEPT`). Additional UVs go to `pmx:additional_uv` (`PMX_ADDITIONAL_UV_KEPT`).
- Materials:
  - Diffuse sRGB → linear base colour, metallic 0, roughness 1. Blend mode when alpha < 1.
  - Double-sided from PMX flag bit 0 ([felix] "No-cull"). For PMD, alpha < 1, following [three] `MaterialBuilder`.
  - The main texture is read through the host below the model's folder; a missing one is `PMX_TEXTURE_UNRESOLVED`.
  - Specular, ambient, edge, sphere and toon go to `pmx:materials` (`PMX_MATERIAL_APPROXIMATED`).

### Morphs

- Vertex morphs → blend shapes. Invalid vertices: `PMX_MORPH_VERTEX_INVALID`.
- Group morphs → expressions; nested groups are flattened, and members that cannot be mapped are `PMX_GROUP_MORPH_MEMBER_DROPPED`.
- Bone morphs → expressions with bone offsets `r = A⁻¹ q A`, `t = A_p⁻¹ d` (`PMX_MORPH_EXPRESSION`).
- UV, material, flip and impulse morphs → `pmx:morphs` only (`PMX_MORPH_KEPT`). `pmx:morphs` keeps every morph raw.
- PMD morphs index the "base" morph; an invalid base is `PMD_MORPH_BASE_INVALID`.

### Physics, display frames, everything else

- Rigid bodies, joints and soft bodies go to `pmx:rigid_bodies`, `pmx:joints`, `pmx:soft_bodies` (`PMX_PHYSICS_KEPT`).
- Display frames go to `pmx:display_frames` (`PMX_DISPLAY_FRAMES_KEPT`).
- Header and comments go to `pmx:model`, which for PMD also holds the toon names and display lists.
- All bag data is in raw MMD space and units.

### VMD

- Option `model`: a `.pmx`/`.pmd` path relative to the VMD's folder that must stay inside it; anything else is `PMX_MODEL_OPTION_INVALID`.
  - With a model, the scene is that model plus one clip. A different model name in the VMD header is `VMD_MODEL_NAME_MISMATCH`.
  - Without one, the skeleton has one root bone per bone track with identity rest (`VMD_NO_MODEL`).
- Names match on the 15-byte Shift-JIS field. A source name is indexed both cut at the byte (as MMD writes it) and cut at the last whole character. Unmatched names are reported as `VMD_BONE_UNMATCHED` / `VMD_MORPH_UNMATCHED`; unmatched keys go to `vmd:unmatched_bone_keys` / `vmd:unmatched_morph_keys`.
- Bone keys:
  - Local rotation is `A_p⁻¹ · q · A_i`, translation `rest.t + A_p⁻¹ · d`.
  - A translation channel is written only if some offset is non-zero. Time = frame / 30.
  - A duplicate frame keeps the last key (`VMD_DUPLICATE_KEY`).
  - The Bezier for channel c is `x1 = b[c], y1 = b[c+4], x2 = b[c+8], y2 = b[c+12]`, each / 127.
  - A non-linear segment is resampled at every whole frame (`VMD_BEZIER_RESAMPLED`), keeping the quaternion sign continuous.
- Morph keys: one linear weights channel over the union of key frames; group morphs are expanded into their vertex-morph members. Keys of other morph kinds (bone, UV, material, …) are not animated and go to `vmd:unmatched_morph_keys` (`VMD_MORPH_UNSUPPORTED`).
- Several source bones with the same 15-byte name: the first one takes the keys (`VMD_NAME_AMBIGUOUS`).
- Camera, light, self-shadow and IK-toggle keys go to `vmd:camera`, `vmd:light`, `vmd:self_shadow`, `vmd:ik` (`VMD_KEYS_KEPT`). `vmd:motion` keeps the header.
- A VMD with nothing to animate is `VMD_EMPTY`.

### Errors and sniffing

- Bad options: `PMX_OPTIONS_INVALID`; `model` given for a PMX/PMD import: `PMX_OPTION_IGNORED`.
- Parse failures: `PMX_INVALID` / `PMD_INVALID` / `VMD_INVALID`. Counts are bounded by the bytes left before anything is allocated. Bytes after the last section: `PMX_TRAILING_BYTES`.
- No mesh or no bones: `PMX_NO_MESH`, `PMX_NO_BONES`. Duplicate IR names: `PMX_NAME_UNIQUIFIED`. PMD bone types without an IR meaning: `PMD_BONE_TYPE_UNSUPPORTED`; duplicate PMD IK records: `PMD_IK_DUPLICATE`.
- Sniffing:
  - `PMX ` plus version 2.0 or 2.1;
  - `Pmd` plus version 1.0;
  - the exact VMD 0002 magic followed by NULs.

## Validation (2026-12-25)

- `fmt_pmx`: 17 unit tests.
  - Writer/reader round trips for PMX (UTF-16, UTF-8, all index sizes), PMD and VMD.
  - Truncation and bad headers.
  - Bezier evaluation and options.
  - The committed samples equal the test writer's output.
  - The full import mapping through the plugin host: space, bone frames, inverse binds, weights, blend shapes, constraints, expressions, extensions and report codes.
  - CCD solved by the rig engine reaches the IK goal.
  - VMD sampling against the analytic curve, the track skeleton, determinism and error codes.
- `fmt_pmx_plugin` `dynamic_load`: the cdylib loaded from a package directory gives the same scenes and reports as the built-in.
- `bw_conformance` `tests/pmx.rs`: the full suite passes on the three samples. Round trips and export checks are skipped as for an import-only plugin.
- The samples (`crates/conformance/tests/samples/pmx/`: `rig.pmx`, `legacy.pmd`, `walk.vmd`, `tex/skin.png`) are synthetic CC0 files made by the test writer, not taken from any model.
- Independent read of the committed samples with three.js r170 `MMDParser` (Node 26, a script outside the repository). Its values match the samples:
  - every count; vertex types, bone indices and raw weights (SDEF as BDEF2 there too); face order;
  - texture paths; material diffuse, flags, toon and face counts;
  - bone parents, flags, append (grant) sources and ratios, fixed axis;
  - the IK effector, loops, angle and link limits; morph types and element counts; display frames; rigid body;
  - all of the PMD (weights /100, `*`-joined texture field, IK, base-indexed morph, toon names, English name);
  - all VMD keys, interpolation bytes and the camera.

  For the PMX file only, three.js needed four in-memory accommodations:
  - its version check was patched to 2.0 (r170 accepts only 2.0);
  - QDEF was relabelled BDEF4 (same layout; r170 has no QDEF);
  - the flip, impulse and additional-UV morph records were spliced out (r170 has no flip or impulse morphs and reads no elements for additional-UV morphs).

  Its Shift-JIS decoder warns on the lead byte that the 15-byte VMD name field cuts off, which this reader drops on purpose.

## Consequences

- MMD models and motions open with their skeleton, skin, morphs, IK and most append bones. Physics, display frames, material extras, SDEF/QDEF data and camera/light motion are kept in the extension bag and reported, but nothing acts on them.
- Known approximations, all reported:
  - SDEF/QDEF are skinned as linear blend.
  - Append drivers replace the channel instead of adding to it.
  - IK limits apply after the solve, not inside it.
  - Bezier curves become per-frame linear samples.
- No exporter. Writing PMX needs MMD-specific data the IR does not hold (display frames, physics, toon/sphere materials, Shift-JIS name limits), and PMD/VMD writing needs the 15/20-byte name rules. The spec's `W` column for this row is deferred to its own ADR.
