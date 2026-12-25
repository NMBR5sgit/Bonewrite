"""Generate Bonewrite Alembic fixtures from Blender primitives (CC0).

Usage: blender -b --factory-startup --python gen.py -- <out_dir>
Writes <name>.abc for every fixture into out_dir.
"""
import bpy
import math
import sys

out = sys.argv[sys.argv.index("--") + 1]


def reset():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    s = bpy.context.scene
    s.render.fps = 24
    s.frame_start = 1
    s.frame_end = 1
    return s


def export(name, **kw):
    args = dict(filepath=f"{out}/{name}.abc", start=bpy.context.scene.frame_start, end=bpy.context.scene.frame_end, export_custom_properties=False,
                orcos=False, init_scene_frame_range=False, evaluation_mode="RENDER")
    args.update(kw)
    bpy.ops.wm.alembic_export(**args)


# 1. static cube: positions and topology only.
s = reset()
bpy.ops.mesh.primitive_cube_add(size=2.0, location=(0.5, 1.0, 1.5))
bpy.context.object.name = "Cube"
bpy.context.object.data.name = "CubeMesh"
export("static_cube", uvs=False, normals=False)

# 2. hierarchy with animated transforms (location, rotation, scale) over 5 frames.
s = reset()
s.frame_end = 5
bpy.ops.object.empty_add(location=(0, 0, 0))
root = bpy.context.object
root.name = "Root"
bpy.ops.mesh.primitive_cube_add(size=1.0, location=(1.0, 0.0, 0.0))
arm = bpy.context.object
arm.name = "Arm"
arm.data.name = "ArmMesh"
arm.parent = root
bpy.ops.mesh.primitive_cube_add(size=0.5, location=(2.0, 0.0, 0.5))
hand = bpy.context.object
hand.name = "Hand"
hand.data.name = "HandMesh"
hand.parent = arm
hand.matrix_parent_inverse = arm.matrix_world.inverted()
for f, loc, rot, scl in [(1, (0, 0, 0), (0, 0, 0), (1, 1, 1)), (5, (0.0, 2.0, 1.0), (0, 0, math.radians(90)), (1.0, 1.0, 1.0))]:
    s.frame_set(f)
    root.location = loc
    root.rotation_euler = rot
    root.keyframe_insert("location")
    root.keyframe_insert("rotation_euler")
for f, rot, scl in [(1, (0, 0, 0), (1, 1, 1)), (5, (math.radians(45), 0, 0), (2.0, 1.0, 0.5))]:
    s.frame_set(f)
    arm.rotation_euler = rot
    arm.scale = scl
    arm.keyframe_insert("rotation_euler")
    arm.keyframe_insert("scale")
for c in (root, arm):
    for fc in c.animation_data.action.fcurves if hasattr(c.animation_data.action, "fcurves") else []:
        for k in fc.keyframe_points:
            k.interpolation = "LINEAR"
s.frame_set(1)
export("hierarchy_anim", uvs=False, normals=False)

# 3. deforming mesh (point cache): a 3x3-vertex grid with an animated wave modifier, 4 frames.
s = reset()
s.frame_end = 4
bpy.ops.mesh.primitive_grid_add(x_subdivisions=3, y_subdivisions=3, size=2.0)
g = bpy.context.object
g.name = "Wave"
g.data.name = "WaveMesh"
m = g.modifiers.new("wave", "WAVE")
m.height = 0.25
m.width = 1.0
m.speed = 0.25
m.time_offset = 0.0
m.start_position_x = 0.0
m.start_position_y = 0.0
s.frame_set(1)
export("deform_cache", uvs=False, normals=False)

# 4. UVs, normals and face sets: a 6-sided cylinder (n-gon caps), two materials.
s = reset()
bpy.ops.mesh.primitive_cylinder_add(vertices=6, radius=1.0, depth=2.0, end_fill_type="NGON")
c = bpy.context.object
c.name = "Can"
c.data.name = "CanMesh"
red = bpy.data.materials.new("Red")
blue = bpy.data.materials.new("Blue")
c.data.materials.append(red)
c.data.materials.append(blue)
for p in c.data.polygons:
    p.material_index = 1 if p.loop_total > 4 else 0
bpy.ops.object.shade_auto_smooth(angle=math.radians(30))
export("uv_normals_facesets", uvs=True, normals=True, face_sets=True)

# 5. other schemas: a SubD cage, a camera, a curve, an empty.
s = reset()
bpy.ops.mesh.primitive_cube_add(size=1.0, location=(0, 0, 0))
sd = bpy.context.object
sd.name = "Smooth"
sd.data.name = "SmoothMesh"
sd.modifiers.new("subsurf", "SUBSURF")
bpy.ops.object.camera_add(location=(0, -5, 1), rotation=(math.radians(80), 0, 0))
bpy.context.object.name = "Cam"
bpy.ops.curve.primitive_bezier_curve_add(location=(2, 0, 0))
bpy.context.object.name = "Path"
bpy.ops.object.empty_add(location=(-2, 0, 0))
bpy.context.object.name = "Locator"
export("misc_schemas", uvs=False, normals=False, subdiv_schema=True)
print("GEN_DONE")
