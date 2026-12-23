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

Small text fixtures for the in-house OBJ and STL importers (`formats/obj`,
`formats/stl`), written by hand for Bonewrite's tests (not part of the pack
above) and dedicated to the public domain under CC0 1.0. Y-up, unitless
(the importers assume metres).

| File | What it is |
|---|---|
| `quad_ngon.obj` | One object `quad_ngon`: a concave pentagon (area 10, defeats a naive fan) and a 2 × 2 quad in the z = 0 plane, with UVs, one shared normal, `s off`, and two materials via `usemtl`. 9 welded vertices, 5 triangles after triangulation. |
| `quad_ngon.mtl` | Its material library: `red` (`Kd 1 0 0`, `d 1`) and `blue` (`Kd 0 0 1`, `Tr 0.25`, plus `Ns` and `map_Kd`, which the importer reports as Dropped). |
| `cube_ascii.stl` | ASCII STL unit cube, solid `cube`: 12 outward facets with normals; welds to 8 vertices. The binary twin is generated from it inside the `fmt_stl` tests rather than committed. |
