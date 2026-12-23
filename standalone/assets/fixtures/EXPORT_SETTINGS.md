# Export settings

Generated with **Blender 5.3.0** (build 02f0899d78e3, 2026-11-10), headless
`blender --background --python`, on Windows. Units: METRIC, `scale_length = 1.0`
(1 Blender unit = 1 metre). All GLBs are glTF 2.0, Y-up, single skin per mesh.

## glTF (.glb) export — `bpy.ops.export_scene.gltf`
```python
export_format='GLB'
use_selection=True
export_skins=True
export_yup=True
export_def_bones=False
export_animations=<true if the rig already had an action, else false>   # no baking added
export_materials='EXPORT'
export_apply=True
export_extras=False
export_cameras=False
export_lights=False
```
glTF only stores triangles, so exported `vertex_count` in each
`<name>.expected.json` is **post-triangulation/weld** and summed across all
material primitives; it will differ from Blender's pre-triangulation vertex
count. Skin invariants (max influences/vertex, weight sums) are compared to
Blender and all match (`blender_crosscheck.match = true`).

## FBX (.fbx) export — `bpy.ops.export_scene.fbx`
```python
use_selection=True
object_types={'ARMATURE','MESH'}
axis_forward='-Z'          # Blender 5.3 default, passed explicitly for new fixtures
axis_up='Y'                # Blender 5.3 default, passed explicitly for new fixtures
global_scale=1.0           # metres in == metres out (with apply_unit_scale)
apply_unit_scale=True      # Blender 5.3 default
apply_scale_options='FBX_SCALE_NONE'   # Blender 5.3 default (enum ids upper-case in 5.3)
add_leaf_bones=False
use_mesh_modifiers=True
mesh_smooth_type='FACE'
path_mode='STRIP'
embed_textures=False
bake_anim=<true for *_demo.fbx else false>
bake_anim_use_all_actions=<same as bake_anim>
bake_anim_step=1.0
```
The Blender→FBX→Blender and Blender→glTF→import round-trips use these exact
options. Bone-parenting was NOT used for the robot arm; it is a single skinned
mesh (see `robot_arm_hinges.expected.json` → `skinning_verdict`).

## glTF extras (extras_cube.glb)
`export_extras=True` was used for `extras_cube.glb`; the mesh node carries
`extras` = {fixture_kind, priority, confidence, tags, exported} set as custom
properties on the Blender object. All other GLBs used export_extras=False.

## FBX files: axis & unit as REPORTED BY THE FILES

Parsed from each binary FBX's `GlobalSettings > Properties70` records
(`fbx_axis_unit_report.json` holds the raw extraction). FBX axis enum: 0=X,1=Y,2=Z.

| file | fbx ver | UpAxis | sign | FrontAxis | sign | UnitScaleFactor | UnitName |
| :-- | :-- | :-- | :-- | :-- | :-- | :-- | :-- |
| chain_3bone.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| chain_3bone_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| cylinder_2bone.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| cylinder_2bone_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| malformed\corrupt_header.fbx | — | *no FBX magic (corrupted header)* | | | | | |
| multiroot_skeleton.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| multiroot_skeleton_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| nonuniform_scale.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| nonuniform_scale_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| quadruped_skeleton.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| quadruped_skeleton_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| rigid_parts_piston.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| robot_arm_hinges.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| robot_arm_hinges_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| skinned_blend4.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| skinned_blend6.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| snake_16bone.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |
| snake_16bone_demo.fbx | 7400 | Y (1) | 1 | Z (2) | 1 | 1.0 | None |

Reading: the files themselves declare **UpAxis=1 (Y), FrontAxis=2 (Z),
UnitScaleFactor=1.0**, and no UnitName property. Re-importing every .fbx into
Blender returns the original metric dimensions exactly (e.g. cylinder 0.5×0.5×2.0 m,
chain 0.44×0.44×3.0 m, snake 1.24×3.62×0.26 m) — see `roundtrip_verification.json`.

## glTF influence cap
glTF 2.0 fixes JOINTS_0/WEIGHTS_0 at VEC4, and Blender 5.3 exports with
`export_influence_nb=4` (default, spec max). Therefore `skinned_blend6.glb`
keeps only the 4 strongest influences per vertex; the .blend and .fbx retain
all 4–6. Each fixture's `expected.json` records the per-format histogram.

## Shear + malformed fixtures
- `shear_node.glb` — node `sheared_node` has a column-major matrix with
  upper-right off-diagonals (m01=0.7, m02=0.3): non-orthogonal columns
  (col0·col1 = 0.7) but det(3x3) = 1.0 → pure shear. A rigid `clean_child` is
  included for contrast.
- `malformed/truncated.glb` — valid GLB header (claims full length) but the file
  is cut to 40% of its bytes.
- `malformed/corrupt_header.fbx` — the 27-byte `Kaydara FBX Binary` magic is
  overwritten with `X`s; first 1024 bytes only.
- `malformed/huge_vertex_count.glb` — structurally valid GLB whose POSITION
  accessor reports `count = 10,000,000` while the actual buffer is a few KB.
