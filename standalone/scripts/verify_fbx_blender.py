"""Optional external check (not part of the gate): import FBX files written by
Bonewrite into Blender's own FBX importer and print what it sees as JSON.

Usage:
  blender --background --factory-startup --python scripts/verify_fbx_blender.py -- out1.fbx [out2.fbx ...]

Exit code 0 when every file imports and contains at least one object.
"""

import json
import sys

import bpy


def summarize(path):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    result = bpy.ops.import_scene.fbx(filepath=path)
    info = {"file": path, "result": sorted(result), "objects": []}
    for ob in sorted(bpy.data.objects, key=lambda o: o.name):
        entry = {"name": ob.name, "type": ob.type, "parent": ob.parent.name if ob.parent else None}
        if ob.type == "ARMATURE":
            entry["bones"] = [b.name for b in ob.data.bones]
        if ob.type == "MESH":
            me = ob.data
            entry["vertices"] = len(me.vertices)
            entry["polygons"] = len(me.polygons)
            entry["uv_layers"] = len(me.uv_layers)
            entry["vertex_groups"] = [g.name for g in ob.vertex_groups]
            entry["shape_keys"] = [k.name for k in me.shape_keys.key_blocks] if me.shape_keys else []
            entry["materials"] = [m.name for m in me.materials if m]
            entry["armature_modifiers"] = [m.object.name for m in ob.modifiers if m.type == "ARMATURE" and m.object]
        info["objects"].append(entry)
    return info


def main():
    files = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    ok = bool(files)
    for f in files:
        try:
            info = summarize(f)
            ok = ok and "FINISHED" in info["result"] and bool(info["objects"])
        except Exception as e:  # report and continue with the next file
            info = {"file": f, "error": str(e)}
            ok = False
        print("BW_FBX_CHECK " + json.dumps(info))
    sys.exit(0 if ok else 1)


main()
