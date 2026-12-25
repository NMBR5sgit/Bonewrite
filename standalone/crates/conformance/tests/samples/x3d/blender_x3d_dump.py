"""Import X3D / VRML files with Blender's X3D importer and print what it built.

usage (BLENDER_USER_RESOURCES = a profile with the Web3D X3D/VRML2 extension):
  blender -b --python-exit-code 1 -P blender_x3d_dump.py -- FILE [FILE ...]
Prints one JSON line per file: mesh objects with vertex / polygon /
triangle counts, world translation, and the total triangle count.
"""
import json
import sys

import bpy


def triangles(me):
    return sum(len(p.vertices) - 2 for p in me.polygons)


ADDON = "bl_ext.blender_org.web3d_x3d_vrml2_format"


def main(files):
    import addon_utils

    addon_utils.enable(ADDON, default_set=True)
    version = next((m.bl_info.get("version") for m in addon_utils.modules() if m.__name__ == ADDON), None)
    print("X3DDUMP-OP", json.dumps({"addon": ADDON, "version": version, "import_scene.x3d": hasattr(bpy.ops.import_scene, "x3d")}))
    for f in files:
        for coll in (bpy.data.objects, bpy.data.meshes, bpy.data.materials, bpy.data.images, bpy.data.actions):
            for item in list(coll):
                coll.remove(item)
        try:
            res = bpy.ops.import_scene.x3d(filepath=f)
        except Exception as e:  # report and continue with the next file
            print("X3DDUMP", json.dumps({"file": f, "error": str(e)}))
            continue
        objs = []
        for o in sorted(bpy.data.objects, key=lambda o: o.name):
            if o.type != "MESH":
                objs.append({"name": o.name, "type": o.type})
                continue
            me = o.data
            objs.append({
                "name": o.name,
                "mesh": me.name,
                "verts": len(me.vertices),
                "polys": len(me.polygons),
                "tris": triangles(me),
                "t": [round(x, 4) for x in o.matrix_world.translation],
                "materials": [m.name for m in me.materials if m],
            })
        meshes = {o.data.name for o in bpy.data.objects if o.type == "MESH"}
        print("X3DDUMP", json.dumps({
            "file": f,
            "result": sorted(res),
            "objects": objs,
            "mesh_datablocks": len(meshes),
            "tris_total": sum(o["tris"] for o in objs if "tris" in o),
            "images": sorted(i.name for i in bpy.data.images),
            "actions": sorted(a.name for a in bpy.data.actions),
        }))


if __name__ == "__main__":
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    main(argv)
