# ADR-0064: MMD export (PMX 2.0 models, VMD motion)

Status: ACCEPTED (2026-12-25). The owner asked for the writer half of the spec Tier 3 row "PMX/PMD + VMD" that ADR-0061 deferred. The plugin `bonewrite.pmx` now writes `.pmx` models and `.vmd` motions. PMD is read only.

## Context

- ADR-0061 imports PMX 2.0/2.1, PMD and VMD. It keeps what the IR cannot hold in the extension bag: `pmx:model`, `pmx:materials`, `pmx:morphs`, `pmx:display_frames`, `pmx:rigid_bodies`, `pmx:joints`, `pmx:soft_bodies`, per-vertex `pmx:sdef`, `pmx:qdef`, `pmx:edge_scale`, `pmx:pmd_edge_flag` and `pmx:additional_uv`, the bone extension `pmx:bone`, and `vmd:*` for VMD keys with no bone.
- Exporting has to invert that mapping. It must give an MMD reader the same deformation as the IR, and an import of the written file must give the scene back.
- The test writer (`writer.rs`, used to make the committed samples) already encoded both formats. It is now the production encoder `encode.rs`; the tests use it through `writer.rs`, so there is one encoder.
- Readers differ: MMD and PMX Editor read PMX 2.0 and 2.1; three.js r170 and many tools read only 2.0 and no QDEF, flip or impulse morphs.

## Sources

The file layouts are those of ADR-0061's sources ([felix] PMX 2.1 tables, [saba] `PMXFile.cpp` / `VMDFile.cpp`, [three] `mmdparser.module.js`); the encoder writes exactly the fields the importer reads. No new source was needed. The writer was checked against an independent reader, three.js r170 `MMDParser` (see Validation).

## Decision

### Scope and target

- The output extension chooses the target: `.pmx` writes a model and `.vmd` a motion. `.pmd` is not written: PMX holds everything PMD does, and MMD reads both.
- `validate` is a no-op that returns `RIG_OK`. Every issue depends on the full build, so `export` builds the file, reports through `scene_report` and only then writes. Issues are aggregated by (code, message) with counts, in a sorted map, so a report is deterministic. Report text has no full-precision floats.
- Export options (JSON schema, `additionalProperties: false`; an unknown key or bad value fails with `PMX_OPTIONS_INVALID` and `RIG_ERR_INVALID`):

| Option | Default | Meaning |
| --- | --- | --- |
| `scale` | 0.08 | metres per MMD unit (> 0); the import default, so a model comes back at its size |
| `encoding` | `utf-16le` | PMX text encoding, `utf-16le` or `utf-8` |
| `allow_pmx21` | false | write PMX 2.1 when the scene has 2.1 data |
| `skeleton` | -1 | the skeleton to write; -1 = the first skeleton that skins a mesh (else the first) |
| `clip` | 0 | VMD only: the clip to write |

### Version, text and indices

- PMX **2.0 by default**. 2.1 is written only when `allow_pmx21` is set **and** the scene has 2.1 data: QDEF vertices (`pmx:qdef`), flip or impulse morphs, or soft bodies. Otherwise these are written as 2.0 (QDEF as BDEF4) or dropped (flip, impulse, soft bodies), reported as `PMX_PMX21_FEATURE_DROPPED`. Most readers load 2.0 only, so the default is the widely readable file.
- UTF-16LE text by default (what PMX Editor writes), UTF-8 by option.
- Every index size is the smallest the spec allows for its count. Vertex indices are 1, 2 or 4 bytes (unsigned for 1 and 2). Texture, material, bone, morph and rigid-body indices are 1, 2 or 4 bytes signed, with -1 meaning none.

### Space and units

- Canonical (right-handed, +Y up, metres) to MMD (left-handed): positions `(x, y, -z) / scale`, quaternions `(-x, -y, z, w)`, triangle winding reversed (`PMX_AXES_CONVERTED`, `PMX_UNITS_SCALED`). This is the exact inverse of the importer.
- Vertices and bones are written in world space at the rest pose. Node transforms above a mesh or skeleton are baked. Node scale or shear the importer cannot give back is reported `PMX_NODE_TRANSFORM_APPROXIMATED`.
- If a skin's bind pose differs from the rest pose, the mesh is baked to the rest pose, because PMX has no inverse bind matrices (`PMX_BIND_POSE_BAKED`).

### Skeleton

- A PMX model has one skeleton. Other skeletons are dropped (`PMX_SKELETON_DROPPED`); an out-of-range `skeleton` option falls back to the default (`PMX_SKELETON_OPTION`).
- With no skeleton, a bone "Root" is added (`PMX_ROOT_BONE_ADDED`). Static meshes are bound rigidly (BDEF1) to the rig's rigid attachment, else to the first root (`PMX_STATIC_MESH_BOUND`).
- Bone order is the source order when the `pmx:bone.index` values form an exact permutation, else IR order. Bones added by the exporter come last.
- Names: the importer's uniquification is undone (`bone_{i}` back to an empty name, `name_N` back to `name`). English names come from `pmx:name_en`.
- Heads come from the IR world rest pose. Tails are the bag's tail bone or offset while it still matches the IR. Otherwise the tail is the only child along the bone, else an offset along the bone's +Y of its length.
- Flags are rebuilt from the IR, with the bag's display-only bits kept (masked), and `display.hidden` clears VISIBLE.
- A PMX bone has no orientation; readers derive +Y along the tail. A bone whose IR rest orientation differs from that is reported `PMX_BONE_ORIENTATION_DROPPED`. Skin, morphs and VMD keys are written relative to the IR orientation, so deformation is unchanged.
- Bone scale has no place (`PMX_BONE_SCALE_DROPPED`).

### Constraints

- CCD IK becomes PMX IK on the goal bone: target, loop count, angle and links. Link angle limits come from Limit-rotation and hinge constraints on chain bones, mirrored back from the importer's X/Y range swap (`PMX_IK_WRITTEN`, `PMX_IK_LIMIT_WRITTEN`). An IK goal without a bone of its own gets an effector bone (`PMX_IK_EFFECTOR_ADDED`). Poles, influence and other solvers are reported (`PMX_IK_POLE_DROPPED`, `PMX_IK_INFLUENCE_DROPPED`, `PMX_IK_APPROXIMATED`).
- Hinges off IK chains become fixed-axis bones (`PMX_FIXED_AXIS_WRITTEN`; their limits `PMX_FIXED_AXIS_LIMITS_DROPPED`).
- Copy-rotation and copy-location drivers become append (付与) bones with their ratio (`PMX_APPEND_WRITTEN`, `PMX_APPEND_APPROXIMATED`). `pmx:bone` records the importer kept (local append, unmappable IK) are written back (`PMX_BONE_RECORD_RESTORED`), or `PMX_BONE_RECORD_DROPPED` when they no longer fit.
- Other constraints and rig data PMX cannot hold give the host's `EXPORT_*_DROPPED` codes (ABI v3 exporters report these themselves).

### Mesh, skin, materials

- All meshes merge into one vertex list, with one PMX material per IR material and the faces grouped by material (`PMX_MESHES_MERGED`). Faces with no material get an added white material `default` (`PMX_DEFAULT_MATERIAL`).
- Skin: BDEF1, BDEF2 or BDEF4 by influence count. More than 4 influences are cut to the 4 largest and renormalised (`PMX_INFLUENCES_TRIMMED`, with the vertex count).
- Weights are written as a fixed point of the importer's division by their f32 sum, so a re-export is byte-identical.
- SDEF parameters in `pmx:sdef` are written back while the vertex is still that BDEF2 (`PMX_SDEF_RESTORED`). Edge scale, PMD edge flags and additional UVs come from the bag when the vertex count still matches. A second IR UV set becomes additional UV 1 (`PMX_UV_SET_AS_ADDITIONAL_UV`). Vertex colours and tangents are dropped (reported).
- Materials:
  - The diffuse is the base colour converted linear → sRGB, plus alpha. The double-sided flag comes from the material.
  - The base texture's image is written next to the file as a sibling, before the main file. Its name comes from the image, made unique (`PMX_TEXTURES_WRITTEN`). A source sub-folder is flattened (`PMX_TEXTURE_PATH_FLATTENED`).
  - With no `pmx:materials` record, the documented defaults are: specular black, power 5, ambient 0.4 × diffuse, edge off with a black edge of size 1, ground shadow and self shadow on, no sphere and no toon (`PMX_MATERIAL_APPROXIMATED`).
  - A `pmx:materials` record whose diffuse still matches the IR gives back specular, ambient, edge, sphere and toon references (`PMX_TEXTURE_REFERENCE_KEPT`, written as paths only) and the memo.
  - Emissive, alpha mask, normal and occlusion maps and metallic-roughness are reported (`PMX_MATERIAL_EXTRAS_DROPPED`).

### Morphs

- Blend shapes become vertex morphs (`PMX_MORPHS_WRITTEN`). Shapes of the same name in merged meshes merge into one morph (`PMX_MORPHS_MERGED`). Normal deltas and default weights are reported dropped.
- Expressions become group morphs (members are vertex morphs, weights kept), bone morphs (bone poses written with the VMD math below), or a group plus a `<name>_bones` bone morph when they have both (`PMX_EXPRESSION_SPLIT`).
- `pmx:morphs` records are written back in source order: group, bone, UV, material, flip and impulse morphs.
  - A record whose written morphs still give the IR expression (checked by repeating the importer's flattening to a fixed point) is kept as it is (`PMX_MORPH_RECORD_RESTORED`).
  - Otherwise the morph is rebuilt from the IR (`PMX_EXPRESSION_REBUILT`).
  - Morph records the IR cannot express are kept when their targets still exist (`PMX_MORPH_RECORD_DROPPED` otherwise).

### Display frames, physics, everything else

- `pmx:display_frames` is written back with references remapped. Missing items are reported `PMX_DISPLAY_ITEM_DROPPED`. Without the bag, frames are generated (`PMX_DISPLAY_FRAMES_GENERATED`): Root (the first root bone), 表情 (every morph on a panel), one frame per bone collection, and "Other" for the remaining bones.
- Rigid bodies and joints from the bag are written with bone references remapped and lengths rescaled by bag scale / export scale (`PMX_PHYSICS_RESTORED`). A body whose bone is gone is detached (`PMX_RIGID_BODY_BONE_DROPPED`). Soft bodies need 2.1 (see above).
- Model name and comments come from `pmx:model`, else the scene's model name. PMD-only data (base morph, toon list, extra IK, bone types) has no PMX field (`PMX_PMD_EXTRA_DROPPED`). Animation is dropped from a `.pmx` (`PMX_ANIMATION_DROPPED`: export a `.vmd`).

### VMD

- One clip, chosen by `clip`. Other clips are reported `VMD_CLIP_DROPPED`. With no clip, a header-only file is written (`VMD_EMPTY`); an out-of-range `clip` is an error (`VMD_CLIP_OPTION`). The model a VMD animates is not written (`VMD_MODEL_DROPPED`).
- The bones and morphs are those of the PMX the same scene exports to (the same options), so names match the exported model.
- Bone key, inverting the importer's `l = A_p⁻¹ q A_i`, `t = rest_t + A_p⁻¹ d`: `q = W_p · L · W_i⁻¹` and `d = W_p (t − rest_t) / scale`, where `W` is the bone's IR world rest rotation and the parent's, in MMD axes (`VMD_AXES_CONVERTED`, `VMD_UNITS_SCALED`).
- Frames are at 30 fps.
  - Linear keys that lie on whole frames (tolerance 1e-4 frame) are written as they are.
  - Step keys get a hold key one frame before each change (`VMD_STEP_CONVERTED`).
  - Cubic-spline or off-frame keys are resampled every frame (`VMD_RESAMPLED`), up to 1e6 frames (`VMD_CHANNEL_TOO_LONG`).
  - Keys before time 0 are cut (`VMD_NEGATIVE_TIME`).
  - Rotation and translation are unioned per bone.
  - Every key has linear Bezier handles (20, 20, 107, 107).
- Scale channels (`VMD_SCALE_DROPPED`) and node channels (`VMD_CHANNEL_DROPPED`) have no place. Morph weight channels become morph keys; all-zero tracks are skipped. Merged-mesh morphs with differing keys are reported `VMD_MORPH_MERGED`.
- Rows are sorted by (bone index, frame), so output is deterministic.
- Names are Shift-JIS (`encoding_rs`), at most 15 bytes for bones and morphs and 20 for the model.
  - Longer names are **cut at the byte limit, even mid-character, as MMD does** (`VMD_NAME_TRUNCATED`). The importer matches both the raw cut and the whole-character prefix, and MMD matches by bytes, so the keys still find their bones.
  - Two names that become equal are reported `VMD_NAME_COLLISION` (high).
  - Characters with no Shift-JIS form are reported `VMD_NAME_NOT_SHIFT_JIS`; empty names are not written (`VMD_NAME_EMPTY`).
- When the scene's `vmd:motion.clip` is the written clip, the kept `vmd:*` keys are written back, rescaled: unmatched bone and morph keys, camera, light, self-shadow and IK (`VMD_KEYS_RESTORED`). The model name comes from `vmd:motion.model_name`, else the model's name.

### Determinism

The target is `export(import(X)) == export(import(export(import(X))))` byte for byte, for every sample and fixture tested. Everything that could vary is ordered: bone order, names, texture file names, morph order, report aggregation and VMD rows. Weights are written as a fixed point of the importer's normalisation, and bag records are kept only while they still describe the IR.

## Validation (2026-12-25)

- `fmt_pmx` unit tests (`src/tests_export.rs`):
  - `rig.pmx` IR → PMX → IR. Only the version, index sizes, texture paths and the reported 2.1 data differ; with `allow_pmx21` only the index sizes and texture paths do.
  - UTF-8 plus `scale`; `legacy.pmd` → PMX (edge flags, IK, bone heads, world vertices).
  - Seven GLB fixtures: bone names and world heads, world vertices, blend shapes, influence trimming, the orientation report, and the synthetic root for static meshes.
  - Byte-identical re-export of every input, with default and with 2.1 / UTF-8 options, and identical reports.
  - The empty scene; options; a bind pose baked to rest.
  - Four Blender FBX rigs (scaled, rotated armature node; bind pose other than rest): the mesh skinned at the rest pose is where it was, within 1e-4 m.
  - `walk.vmd` with and without its model: only the clip name and key counts differ, and the re-export is byte-identical.
  - glTF clips → VMD → re-import onto the exported model: posed bone heads agree within 1e-4 m on every frame.
- `fmt_pmx_plugin` `dynamic_load`: the cdylib's export bytes equal the built-in's for every sample.
- `bw_conformance` `tests/pmx.rs`: the full suite, now including `options.export`, `cancel.export`, `robust.export_empty` and `roundtrip:` for each sample, passes with no skips.
- `scripts/rc_matrix.ps1` with `.pmx` and `.vmd` targets: 410 / 410 cases pass.
- An independent read with three.js r170 `MMDParser` (Node, script outside the repository) of 12 exported files: rig.pmx, legacy.pmd and five GLB fixtures as PMX, four GLB clips and walk.vmd as VMD.
  - Its values match the fmt_pmx parser exactly: version, encoding, all counts, every vertex position, UV, skin index and weight, faces, textures, material names, diffuse, flags and face counts, bone names, parents, flags, positions, append and IK, morph names, types and element counts, VMD model name and every bone and morph key.
  - The only accommodation: the additional-UV morph record of rig.pmx is spliced out first (r170 reads no elements for them).
  - The default 2.0 output needed no version patch and no QDEF relabel, unlike the 2.1 import sample.

## Consequences

- MMD round trips: an imported model or motion exports back with its skeleton, IK, append bones, morphs, physics and display frames. Scenes from other formats become MMD models with an IK-aware skeleton, BDEF skin, morphs and generated display frames.
- Known limits, all reported:
  - One skeleton per model, one clip per VMD, at most four influences.
  - No bone orientation, roll or scale.
  - SDEF only from the bag (no SDEF centre is computed).
  - VMD curves are linear (cubic sources resampled per frame).
  - VMD names cut at 15 bytes.
  - No physics is generated for scenes without `pmx:rigid_bodies`.
  - Sphere and toon images the importer did not read are written as paths only.
  - PMD is not written.
- The roundtrip matrix (`crates/roundtrip/tests/matrix.rs`) includes every exporter extension, so `docs/ROUNDTRIP_RESULTS.md` needs regenerating with `BW_BLESS` by the owner.
