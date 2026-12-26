# ADR-0068: Blender `.blend` import (in-house reader)

Status: ACCEPTED (2026-12-26). The owner asked for Blender files to open directly, import only, and decided that Blender must never be a dependency. Running Blender headless as a converter ("Blender mode") was considered and rejected, even as an option. No Blender source code is used or translated.

## Context

- `.blend` is Blender's native file. It is a memory dump of Blender's data structures, written as a sequence of blocks with a description of every struct in the file itself (SDNA). There is no written specification. The structs change between versions, and the file describes how.
- Blender is GPL. Bonewrite is MIT OR Apache-2.0, so no Blender code can be copied or translated. Every fact below was found by reading real files with Bonewrite's own dev tools (a Python SDNA dumper in the work area, not shipped), and then checked against the result Blender itself gives for the same scene.
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). Like X3D (ADR-0062) and Alembic (ADR-0063), the format is built in (`fmt_blend`) and also ships as a cdylib package (`fmt_blend_plugin`).

Sources:

- Files written by Blender 5.3 headless (`--factory-startup`) with Bonewrite's fixture script. The CC0 results are in `assets/fixtures/blend/`.
- The public test scenes of KhronosGroup/glTF-Blender-IO (`tests/scenes`, Apache-2.0): Blender 2.78, 2.79, 2.80, 2.93, 3.3, 3.4, 3.5, 4.0, 4.2, 4.3 and 4.4 files. They are downloaded for the tests only, and the tests skip when they are missing.
- The compression containers are standard: RFC 1952 (gzip), and RFC 8878 (zstd frames and skippable frames). Both are decoded by the crates below.

## Decision

### Reader: in-house, SDNA-driven

The owner decided on an in-house reader, so no third-party `.blend` reader was evaluated or adopted. `formats/blend` (crate `fmt_blend`, MIT OR Apache-2.0) has its own layers, all over the bytes from `Host::read_file`. Each module's documentation records the facts it relies on:

- `file.rs`, the container:
  - Compression: raw, gzip (magic `1F 8B`, Blender before 3.0) or zstd (magic `28 B5 2F FD`, Blender 3.0+; several frames followed by a skippable seek-table frame). Decompressed size is capped at 2 GiB.
  - Header: the legacy 12-byte header (`BLENDER`, pointer size `_`/`-`, endianness `v`/`V`, three version digits) or the 17-byte header of Blender 5.0+ (`BLENDER17-01v0503`: header size, file-format version, endianness, four version digits).
  - Block headers: the legacy BHead (`code[4]`, `len: i32`, `old: ptr`, `sdna: i32`, `nr: i32`) or file-format 1 (`code[4]`, `sdna: i32`, `old: u64`, `len: i64`, `nr: i64`). Every length is checked against the file, and a missing `ENDB` is an error.
- `sdna.rs`: the `DNA1` block (`SDNA`, `NAME`, `TYPE`, `TLEN`, `STRC`, sections 4-byte aligned). Field offsets are the running sum of field sizes. Everything else looks fields up by name, so layout changes between versions need no code.
- `view.rs`: typed struct views, and pointers resolved through the old-address map (a pointer may point inside a block). List walks stop at a cycle.
  - Verified on 5.x files: old addresses of data blocks are unique only within the owning ID. Pointers are therefore resolved in the scope of the ID that owns them.
- `mesh.rs`: three mesh layouts.
  - 5.x `attribute_storage`.
  - 3.5 to 4.x generic `CustomData` layers (`position`, `.corner_vert`, `material_index`, `sharp_face`, ...).
  - 2.80 to 3.6 `MVert` / `MEdge` / `MPoly` / `MLoop` / `MLoopUV` / `MLoopCol`.
  - The type and domain numbers seen in files are listed in the module.
- `anim.rs`: actions, both the F-curve list (before 4.4) and layered actions (4.4+: layers, strips, channel bags selected by `AnimData.slot_handle`), Bezier keys, interpolation and extrapolation.
- `material.rs`: Principled BSDF node inputs and links, Image Texture and Normal Map nodes, and images (`//` paths, `PackedFile`).
- `read.rs`: the mapping into the IR, below.

The only new dependency is `ruzstd` 0.9.1 (MIT, pure Rust, `default-features = false`, `std`, pinned `=0.9.1`; no dependencies of its own in the lock file) for zstd. gzip uses `flate2` (already adopted, ADR-0062). Both are in `THIRD_PARTY.md`.

### Space and units

Blender is Z-up, right-handed, with `Scene.unit.scale_length` metres per unit.

- The exact basis C (Z-up to Y-up, entries rounded to 0/±1 so no 1e-16 noise is introduced) conjugates every transform: IR local = C·(parentinv·local)·C⁻¹.
- With `apply_unit_scale` (default on), translations and positions are multiplied by the unit scale (`BLEND_SPACE_CONVERTED`). Blender's own glTF exporter does not apply the unit scale, and the tests compare with this option both on and off.
- Object local transform:
  - local = `T(loc + dloc) R(drot) R(rot) S(size * dscale)`.
  - Rotation by `rotmode`: 0 quaternion, 1 to 6 Euler XYZ XZY YXZ YZX ZXY ZYX, -1 axis-angle.
  - World = parent world · `parentinv` · local.
- Shear that TRS cannot hold is reported (`BLEND_SHEAR`).
- UV v becomes 1 - v.

### Import options

All options have defaults, so `{}` is valid.

| Option | Default | Effect |
|---|---|---|
| `apply_unit_scale` | `true` | Scale by the scene's unit scale so the result is in metres. `false` reads one Blender unit as one metre. |
| `animations` | `true` | Import the actions assigned to objects, armatures and shape keys as clips. |

### Mapping

| Blender | IR | Report |
|---|---|---|
| Object | Node (TRS as above). Parent types seen: 0 object, 4 armature, 5 vertex, 6 three vertices, 7 bone. | Vertex parents: `BLEND_VERTEX_PARENT`. Linked objects: `BLEND_LINKED_OBJECTS`. Other object types (camera, light, curve, text, metaball, grease pencil, ...) become empty nodes and are reported by name: `BLEND_OBJECT_TYPE_UNSUPPORTED`. |
| Mesh | One IR vertex per distinct corner (position, UV maps, colour attributes, custom normal, flat face). N-gons are ear-clipped by `fmt_obj::tri`. One submesh per material slot used. | Encoded custom normals (`short2` corner-space form) are not decoded and normals are recomputed: `BLEND_CUSTOM_NORMALS_ENCODED`. Sharp edges do not split shading: `BLEND_SHARP_EDGES`. Other attributes: `BLEND_ATTRIBUTES_IGNORED`. Empty meshes: `BLEND_MESH_EMPTY`. |
| Colour attributes | Colour sets. The `default_color_attribute` (else `active_color_attribute`) comes first. This order is a Bonewrite design choice, not a verified exporter behaviour. | |
| Armature | Skeleton. Bind = each bone's stored armature-space matrix (`Bone.arm_mat`, bone Y along the bone, the edit rest); rest = bind plus the saved pose channels. Bone world = C·armature world·`arm_mat`. | Inherit modes without an equivalent: `BLEND_BONE_INHERIT`. Rebuilt matrices: `BLEND_BONE_MATRIX_REBUILT`. |
| Vertex groups through an Armature modifier or armature parent | Skin weights of deforming bones, normalised per vertex. The mesh becomes an identity root node with world-space vertices, as in the other importers. | `BLEND_SKINNED`, `BLEND_SKINNED_MESH_REROOTED`, `BLEND_WEIGHTS_NORMALIZED`, `BLEND_VERTEX_GROUPS_UNUSED`, `BLEND_MULTIPLE_ARMATURE_MODIFIERS`, `BLEND_ARMATURE_MODIFIER_EMPTY`. |
| Mesh parented to a bone (type 7) | Bound rigidly (weight 1) to the bone when the mesh has no animation of its own. Otherwise it becomes a root node at its saved world transform with its own animation, and it does not follow the bone's animation. | `BLEND_BONE_PARENT_RIGID`, `BLEND_BONE_PARENT` |
| Relative shape keys | Morph targets (position deltas) with their saved values. | Absolute keys: `BLEND_SHAPE_KEYS_ABSOLUTE`. Vertex-group masks: `BLEND_SHAPE_KEY_VERTEX_GROUP`. Bad keys: `BLEND_SHAPE_KEY_BAD`. |
| Action | One clip per action, time = frame / fps. Object and pose-bone location / rotation / scale curves and shape-key values. Keys are sampled at every key, and densely (every frame) where the result is not linear between keys (Bezier, rotations). Constant keys are held. | `BLEND_ACTIONS_SAMPLED`. Easing presets (`ipo` > 2) are evaluated as linear: `BLEND_FCURVE_EASING`. F-curve modifiers: `BLEND_FCURVE_MODIFIERS`. Other paths: `BLEND_FCURVES_UNMAPPED`. NLA: `BLEND_NLA_IGNORED`. Unassigned actions: `BLEND_ACTIONS_UNASSIGNED`. Layered-action content that is not read: `BLEND_ACTION_LAYERS`. Negative frames: `BLEND_NEGATIVE_FRAMES`. |
| Principled BSDF | Base colour, metallic, roughness, alpha, emission and their image textures (directly or through Normal Map). Without nodes: the viewport colour, metallic and roughness. | Inputs driven by other links use their defaults: `BLEND_MATERIAL_INPUTS`. Other node trees: `BLEND_MATERIAL_NODES`. |
| Image | Packed images extracted; external images resolved relative to the file (`//`). | `BLEND_IMAGE_PACKED` (one grouped entry), `BLEND_IMAGE_MISSING` |
| Pose-bone constraints | Rig constraints (`docs/RIG_DATA_JSON.md`), below. | `BLEND_CONSTRAINTS_MAPPED`, `BLEND_CONSTRAINT_APPROXIMATED`, `BLEND_CONSTRAINTS_IGNORED` |
| Object constraints | None (rig constraint owners are bones). | `BLEND_CONSTRAINTS_IGNORED` |
| Modifiers other than Armature | Not applied: the base mesh is imported. | `BLEND_MODIFIERS_NOT_APPLIED` (suggests exporting FBX or glTF with modifiers applied) |
| Drivers | None. | `BLEND_DRIVERS_IGNORED` |
| Linked libraries | Not opened. | `BLEND_LIBRARY_LINKED` with the library path; collection instances: `BLEND_INSTANCING_IGNORED` |
| Particles | None. | `BLEND_PARTICLES_IGNORED` |
| Several scenes | Every object in the file is imported. Units and frame rate come from the active scene. | `BLEND_MULTIPLE_SCENES` |

General entries: `BLEND_FILE_INFO` (version, layouts, block count), `BLEND_COMPRESSED`, `BLEND_VERSION_UNTESTED` (outside 2.80 to 5.3; the file is still read through its SDNA), `BLEND_MESH_DATA` (inconsistent mesh data, skipped), `BLEND_ANIMATION_INVALID` / `BLEND_ANIMATION_SKIPPED`, `BLEND_SKINNED_OBJECT_ANIMATION` (object animation of a skinned mesh, which is placed in scene space, is not imported), `BLEND_MODIFIER_ORDER` (modifiers before the Armature modifier; skinning is applied to the base mesh).

Errors (the import fails): `BLEND_NOT_BLEND`, `BLEND_DECOMPRESS_ERROR`, `BLEND_PARSE_ERROR` (truncated, inconsistent or unresolvable structure), `BLEND_LAYOUT_UNSUPPORTED` (an unknown header or block layout).

### Bone constraints

The constraint type is identified by the SDNA struct name of the `bConstraint.data` block, so no enum value is assumed. The fields were read from 5.3 and 2.79 files:

- `bConstraint`:
  - `enforce` is the influence.
  - `flag` bit `0x200` mutes the constraint (2064 enabled, 2576 muted on 5.3).
  - `ownspace` / `tarspace` 0 is world space.
- `bKinematicConstraint`:
  - `rootbone` is the chain length (0 = the whole chain).
  - `poletar` / `polesubtarget` / `poleangle` are the pole target and angle.
  - `flag` is 49 in the default setup on both versions.
  - `type` 0 is copy-pose IK.
- `bRotateLikeConstraint` / `bLocateLikeConstraint`: `flag` 7 means all axes, no invert. `mix_mode` 0 is replace.
- `bTransLikeConstraint`: `mix_mode` 0.
- `bDampTrackConstraint`: `trackflag` 0 to 5 = X, Y, Z, -X, -Y, -Z (each value checked by evaluation).

| Blender | Rig constraint | Condition |
|---|---|---|
| IK, chain 2 | `two_bone_ik` (target, pole) | default flags; reported as approximated |
| IK, other chain | `ccd` (`chain_len`, iterations) | default flags; pole not kept; reported as approximated |
| Copy Rotation | `copy_transform` rotation | world / world, all axes, replace |
| Copy Location | `copy_transform` location | world / world, all axes, head |
| Copy Transforms | `copy_transform` all | world / world, replace, head |
| Damped Track | `aim`, aim axis = up axis = the track axis, no up target | head |

The target is a bone of an imported skeleton or a plain object node. Influence and mute are kept. Anything else is reported with its reason: other kinds (Limit Rotation, Stretch To, ...), local spaces, partial axes, mix modes, offsets, and targets that are skinned meshes.

### Sniffing

The `BLENDER` magic scores 100, whatever the extension. A gzip or zstd stream scores 90 only with the `.blend` extension, because both are generic containers.

## Validation (2026-12-26)

Reference: Blender 5.3's own glTF export (`NAME.glb` next to each fixture) for geometry, skins, morphs, materials and clips. Blender's evaluated pose (`constraints.blender.json`) is the reference for constraints.

Method:

- Vertices are matched both ways by position and attributes, with tolerances `TOL_POS` = `TOL_ATTR` = `TOL_MAT` = 1e-5.
- Static checks use the bind pose. Frame-dependent nodes are checked only at the sampled frames.
- UV and colour sets are compared without regard to order.
- When a clip is evaluated, bones it does not animate stay in the bind pose.
- The position error counts only vertices with four or fewer influences on both sides, because glTF keeps four. "all" counts every vertex.

| Fixture (version) | Result (maximum error, metres or units) |
|---|---|
| `cube` (5.3, raw) | pos 8.5e-8, colour 7.6e-6, nodes 3.5e-8 |
| `ngons`, `custom_normals`, `compressed`, `packed_texture` (5.3, zstd) | 0 |
| `hierarchy` (5.3, unit scale 0.01) | anim pos 1.6e-8, nodes 1.0e-6 (without unit scale: pos 1.7e-6) |
| `shape_keys` (5.3) | anim pos 3.0e-8 |
| `skinned_chain` (5.3) | rest 6.0e-8, bones 1.2e-7, anim pos 9.6e-7, anim bones 4.6e-7 |
| `constraints` (5.3) | exactly mapped and unconstrained bones within 1.3e-6 of Blender's evaluated head and tail. IK tips reach the target (within 1e-3; Blender's own tips miss by up to 1e-4), but the bend differs (upper bone up to 0.23, pole chain 1.29, 3-bone chain 0.59), so it is reported as approximated. Limit Rotation, Stretch To and local Copy Rotation are reported. |
| `01_cube` (2.78) | 0 |
| `03_skinned_cylinder` (2.78) | rest 4.8e-7, anim 7.6e-7, bones 2.7e-7 |
| `RobotExpressive` (2.79) | pos 2.4e-4 (tolerance 3e-4, see Consequences), weights 5.2e-7, bones 4.2e-7 (43) |
| `A` (2.93) | pos 1.0e-7 |
| `00_parented_to_bone_and_animated` (3.3) | 6.3e-8 |
| `22_vertex_colors_and_attributes` (3.4) | colour 7.2e-6 |
| `28_shapekeys_anim` (3.5) | 0 (the driven cube is left out, because glTF bakes its driver) |
| `10_custom_normals` (4.0) | 2.7e-7 |
| `35_broadcast_slots` (4.4, layered actions) | anim 4.8e-7, bones 2.4e-7 |

- Every downloaded Khronos test scene (19 files, 2.78 to 4.4) imports without errors. Linked libraries, collection instances and drivers are reported where present.
- Owner files: smoke tests only. They are read in place, never copied, and nothing is rendered from them.
  - A Blender 3.5 zstd file with 15 skinned characters: 280 770 vertices, all matched against its glTF export. Rest error 1.7e-6, bones 5.5e-7, anim 1.1e-5. 1.1e-3 counting 4 755 vertices that have up to 7 influences; glTF keeps 4.
  - A Blender 2.93 gzip file: 211 333 vertices, error 0.
  - Both import in 0.26 to 1.5 s (release build).
- Robustness:
  - Prefixes of a raw and a zstd fixture, 80 rounds of deterministic byte corruption, and a corrupted SDNA never panic, and every truncation is an error.
  - Header and block parsers are also called directly on short input.
  - Imports are deterministic.
  - The cdylib loads dynamically and gives the same result as the built-in.
- Conformance: `crates/conformance/tests/blend.rs` with goldens for three samples. The round-trip matrix does not include `.blend` (import only).

## Consequences

- `.blend` (Blender 2.80 to 5.x; plain, gzip, zstd) is a built-in, import-only format. Older files are read too, and reported as untested.
- Not done, and why:
  - **No export.** Writing `.blend` would mean writing Blender's internal structures; out of scope.
  - **Encoded custom normals** (custom split normals stored as `short2` in corner-space form) are not decoded. Decoding needs Blender's corner-fan space construction, which is not documented outside its code. Normals are recomputed and reported.
  - **Modifiers** other than Armature are not evaluated. The suggested route is FBX or glTF exported from Blender with modifiers applied.
  - **Drivers**, NLA, F-curve modifiers and easing presets (evaluated as linear) are not imported.
  - **Constraints:**
    - IK bends come from Bonewrite's solvers, not Blender's, and pole angles are not kept.
    - Only world-space, full-axis copy constraints and Damped Track are mapped.
    - Object constraints have no IR owner.
  - **RobotExpressive:** 7 of 554 single-influence vertices per hand differ from the glTF export by up to 0.24 mm. The cause has not been found.
  - Skinned vertices with more than four influences keep all of them. glTF exports keep four, so comparisons of those vertices differ by design.
  - Colour-set order (default, then active, first) is a design choice.
  - Linked libraries, particles, curves, text, metaballs, grease pencil, cameras and lights are not imported.
