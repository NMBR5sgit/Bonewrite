"""Import an .abc with Blender's own Alembic reader and dump what it sees as JSON.

Usage: blender -b --factory-startup --python dump.py -- <in.abc> <out.json> <frames>
Coordinates are Blender's (Z-up); the Bonewrite tests convert them.
"""
import bpy
import json
import sys

a = sys.argv[sys.argv.index("--") + 1:]
src, dst, nframes = a[0], a[1], int(a[2])
bpy.ops.wm.read_factory_settings(use_empty=True)
s = bpy.context.scene
s.render.fps = 24
bpy.ops.wm.alembic_import(filepath=src, as_background_job=False, set_frame_range=False)
r6 = lambda v: round(float(v), 6)
objs = sorted(bpy.data.objects, key=lambda o: o.name)
doc = {"objects": []}
for o in objs:
    e = {"name": o.name, "type": o.type, "parent": o.parent.name if o.parent else None, "frames": []}
    for f in range(1, nframes + 1):
        s.frame_set(f)
        dg = bpy.context.evaluated_depsgraph_get()
        oe = o.evaluated_get(dg)
        fr = {"frame": f, "matrix_world": [[r6(x) for x in row] for row in oe.matrix_world]}
        if o.type == "MESH":
            me = oe.to_mesh()
            fr["verts"] = [[r6(x) for x in v.co] for v in me.vertices]
            if f == 1:
                e["polys"] = [[me.loops[li].vertex_index for li in range(p.loop_start, p.loop_start + p.loop_total)] for p in me.polygons]
                e["uv_layers"] = {uv.name: [[r6(x) for x in d.uv] for d in uv.data] for uv in me.uv_layers}
                e["corner_normals"] = [[r6(x) for x in n.vector] for n in me.corner_normals]
                e["materials"] = [m.name if m else None for m in o.data.materials]
                e["face_material"] = [p.material_index for p in me.polygons]
            oe.to_mesh_clear()
        e["frames"].append(fr)
    if o.type == "MESH":
        e["modifiers"] = [m.type for m in o.modifiers]
    doc["objects"].append(e)
with open(dst, "w", newline="\n") as fh:
    json.dump(doc, fh, indent=1, sort_keys=True)
    fh.write("\n")
print("DUMP_DONE", len(objs))
