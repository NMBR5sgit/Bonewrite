# Rigged Fixtures, Vol. 1 — CC0

Four small, game-ready rigged fixtures, built in Blender 5.3 and released into
the public domain by **Lesley** under CC0 1.0 (see `LICENSE.txt`).

Free asset packs rarely include mechanical rigs — hinge-driven robot arms,
pistons, tentacles — or basic deform test fixtures. This pack starts filling
that gap. Use them however you like: games, tests, renders, remixes. No
attribution required (though it's appreciated).

## Contents

| File | What it is |
|---|---|
| `cylinder_2bone.fbx` | 2 m × 0.5 m cylinder, 240 tris-side quads, skinned to a **2-bone chain** (`bone_01`, `bone_02`) with a linear weight blend band at mid-height. The simplest deform/bend test fixture. |
| `cylinder_2bone.blend` | Blender source for the above. |
| `cylinder_2bone_demo.fbx` | Cylinder with a **60-frame whip-bend loop** baked (bone_02 lags bone_01 by half a phase). |
| `robot_arm_hinges.fbx` | Industrial robot arm: base plate, turret, upper arm, forearm, wrist, twin gripper fingers. 224 verts, **7-bone rig** (`root`, `base`, `upper_arm`, `forearm`, `hand`, `finger_L`, `finger_R`). Each joint carries a Limit Rotation constraint — one free axis per joint (base = yaw, the rest = pitch hinges), ±100°/±80°/±25° ranges. Rigid skin: each segment weights 100% to its own bone. |
| `robot_arm_hinges_demo.fbx` | Same arm **with a 48-frame looping pick-and-place demo animation** baked in. |
| `robot_arm_hinges.blend` | Blender source with the animation. |
| `snake_16bone.fbx` | 3.4 m snake/tentacle body following an S-curve, tapered r0.13→r0.03, 585 verts, skinned to a **16-bone connected chain** (`bone_01`…`bone_16`, ring-per-bone rigid skin) plus a skull on the head bone. The classic tentacle test fixture free packs never include. |
| `snake_16bone_demo.fbx` | Same snake with a **60-frame undulation loop** baked (phase-offset sine per bone). |
| `snake_16bone.blend` | Blender source with the animation. |
| `quadruped_skeleton.fbx` | Odd-scale creature skeleton: block-style quadruped at **0.45 m at the withers** (the scale between "humanoid" and "prop" that packs skip). 184 verts, **21 bones**: root, hips→spine→chest→neck→head (with snout+ears), 3-bone tail, and four 3-segment legs (`FL/FR/BL/BR_up/low/paw`). Hinge limits on every joint (legs ±90°/±130°/±60° pitch, tail ±35°, neck/head ±35–40°). |
| `quadruped_skeleton_demo.fbx` | Same skeleton with a **40-frame diagonal-couplet walk loop** baked (±32° leg swing, knee bend, body bob, tail sway). |
| `quadruped_skeleton.blend` | Blender source with the animation. |
| `preview_*.png` | Renders of each fixture. |
| `anim_*.mp4` | 960×720 H.264 clips of each demo loop (cylinder 60f, robot 48f, snake 60f, skeleton 40f @ 24 fps). |

## Import notes

- Units: 1 unit = 1 m, origin at the base of each fixture, Z-up authored.
- FBX exported from Blender with `add_leaf_bones=False`, modifiers applied,
  smooth-by-face shading. Imports cleanly into Unity, Unreal, Godot and Blender.
- Two materials per fixture: `steel` (metallic) and `safety_orange` on the
  robot's base and gripper fingers. No textures — plain Principled BSDF values.
- Bone names are plain and stable; rename to your engine's convention on import
  if needed.

## Verified

Every FBX was re-imported into a fresh Blender 5.3 and checked: bone lists,
vertex counts, vertex-group coverage (**every vertex weighted >0 in all four
fixtures**), and (for the demo files) the baked actions spanning frames 1–48
(robot), 1–61 (snake), 1–41 (skeleton).

## Dedication

> The person who associated a work with this deed has dedicated the work to the
> public domain by waiving all of his or her rights to the work worldwide under
> copyright law, including all related and neighboring rights, to the extent
> allowed by law.

— CC0 1.0 Universal, https://creativecommons.org/publicdomain/zero/1.0/

Released by **Lesley**, 2026.

---

# Hand-written geometry fixtures (OBJ / STL) — CC0

Small text fixtures for the in-house OBJ and STL plugins (`formats/obj`,
`formats/stl`), written by hand for Bonewrite's tests (not part of the pack
above) and dedicated to the public domain under CC0 1.0. Y-up, unitless
(the importers assume metres).

| File | What it is |
|---|---|
| `quad_ngon.obj` | One object `quad_ngon`: a concave pentagon (area 10, defeats a naive fan) and a 2 × 2 quad in the z = 0 plane, with UVs, one shared normal, `s off`, and two materials via `usemtl`. 9 welded vertices, 5 triangles after triangulation. |
| `quad_ngon.mtl` | Its material library: `red` (`Kd 1 0 0`, `d 1`) and `blue` (`Kd 0 0 1`, `Tr 0.25`, plus `Ns`, which is not imported and is reported Dropped, and `map_Kd blue.png`). `blue.png` is deliberately not committed: the importer keeps the `blue` base-colour texture reference with a pixel-less image (uri `blue.png`) and reports `OBJ_IMAGE_MISSING` (Dropped). Re-exporting writes `map_Kd blue.png` back and no image file. |
| *Textures (OBJ/MTL)* | Beyond these fixtures, the OBJ plugin reads `map_Kd`/`map_Ke`/`map_Pr`/`map_Pm`/`bump` etc. images next to the `.mtl` (paths that are absolute, URLs, drive paths or contain `..` are never read: `OBJ_IMAGE_PATH_REJECTED`) and writes `.mtl` texture maps plus image files on export. Texture tests build their files in temp directories (`formats/obj/src/tex_tests.rs`). |
| `cube_ascii.stl` | ASCII STL unit cube, solid `cube`: 12 outward facets with normals; welds to 8 vertices. The binary twin is generated from it inside the `fmt_stl` tests rather than committed. |

# Fixture for the 3MF plugin - MIT OR Apache-2.0

Bonewrite's own content, under the project licence (see `assets/LICENSES.md`).

| File | What it is |
|---|---|
| `parts_plate.3mf` | 3MF package (millimetres): a base plate, a peg, a wedge and a "peg pair" assembly that instances the peg twice through components; three build items with transforms (one a 90° turn) and model metadata. Generated by `parts_plate()` in `formats/3mf/src/tests.rs` with fixed ZIP timestamps (`BW_BLESS=1` regenerates it). Imports as 3 meshes and 5 nodes. It carries no textures; the 3MF plugin's materials-extension texture import (`m:texture2d` / `m:texture2dgroup`, image parts read from the package, UVs split per triangle corner) is tested with packages built in memory in `formats/3mf/src/tex_tests.rs`. |

# Fixtures for the PLY, BVH and COLLADA plugins - MIT OR Apache-2.0

Bonewrite's own content, under the project licence (see `assets/LICENSES.md`).

| File | What it is |
|---|---|
| `vertex_colors.ply` | ASCII PLY: 5 vertices with normals, `s`/`t` UVs and RGBA colours, one quad and one triangle. Written by hand; the licence is in its header comment. It names no texture file. The PLY plugin maps a `comment TextureFile <name>` header line to a base-colour texture on UV set 0 (image read next to the PLY) and writes one on export; those paths are tested with temp-directory files in `formats/ply/src/tex_tests.rs`. |
| `walk_cycle.bvh` | A 17-joint biped walking one cycle, 24 frames at 24 frames/s. Generated by `walk_cycle()` in `formats/bvh/src/tests.rs` (`BW_BLESS=1` regenerates it), not motion capture. Licence in `walk_cycle.bvh.license`, because BVH has no comment syntax. |
| `skinned_2bone.dae` | Hand-written COLLADA 1.4.1: a square column (12 vertices) skinned to a two-joint chain, with inverse bind matrices and a lambert material. It has no images. The COLLADA plugin imports effect textures (diffuse, emission, bump) through sampler/surface/image chains, with the image read next to the `.dae` or embedded as hex; a texture's UV set is the IR index of the COLLADA `set` its `texcoord` is bound to. Tested in `formats/dae/src/tex_tests.rs`. |

# Fixture for the USD plugin - CC0

| File | What it is |
|---|---|
| `morph_cube_blender_cm.usda` | Blender 5.3's own USD export of `morph_cube.glb` (above, CC0), unedited: imported with `bpy.ops.import_scene.gltf`, written with `bpy.ops.wm.usd_export(export_animation=True, export_armatures=True, export_shapekeys=True, export_materials=True, export_uvmaps=True, export_normals=True, convert_scene_units='CENTIMETERS')`. Z-up, `metersPerUnit = 0.01` with a x100 root scale, a joint-less `Skeleton` driving the two blend shapes, a `SkelAnimation`, a `UsdPreviewSurface` material and a `DomeLight` whose `.exr` texture is not committed (the importer does not read light prims). It carries no Bonewrite data, so it tests the USD importer on a foreign file (`formats/usd/src/tests.rs`). |

# Fixtures for the URDF / SDF plugin - CC0

| File | What it is |
|---|---|
| `arm_2link.urdf` | Hand-written URDF: a cylinder base, two revolute links (box visuals, limits, dynamics, a safety controller) and a fixed sphere tool; inertial and collision elements, named and inline materials and a `<transmission>` (kept as extra XML). Primitives only, no mesh files. Licence in its header comment. |
| `rover_4wheel.urdf` | Hand-written URDF: a box chassis, four continuous cylinder wheels (the rear ones `<mimic>` the front ones) and a prismatic mast. Primitives only. |
| `pendulum.sdf` | Hand-written SDFormat 1.7: a post fixed to `world`, two revolute arms with `relative_to` poses, a capsule, a box and ±1e16 (unlimited) limits. Primitives only. |

Copies are the conformance samples in `crates/conformance/tests/samples/urdf/` (ADR-0059). The `package://` mesh lookup is tested with temp-directory files in `formats/urdf/src/tests.rs`.
