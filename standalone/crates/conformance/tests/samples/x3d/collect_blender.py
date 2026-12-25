"""Turn blender_x3d_dump.py output lines into one reference JSON (file names only).

usage: python -I collect_blender.py DUMP.txt OUT.json
"""
import json
import os
import sys


def main(src, out):
    files = {}
    addon = None
    with open(src, encoding="utf-8-sig") as f:
        for line in f:
            # Blender's own error text can precede the marker on the same line.
            at = line.find("X3DDUMP")
            if at < 0:
                continue
            line = line[at:].strip()
            if line.startswith("X3DDUMP-OP "):
                addon = json.loads(line[len("X3DDUMP-OP "):])
            elif line.startswith("X3DDUMP "):
                rec = json.loads(line[len("X3DDUMP "):])
                name = os.path.basename(rec.pop("file"))
                if "error" in rec:
                    rec = {"error": rec["error"].strip().splitlines()[-2].strip()}
                files[name] = rec
    doc = {
        "generator": "blender_x3d_dump.py, Blender 5.3 with the Web3D X3D/VRML2 extension",
        "addon": addon,
        "files": dict(sorted(files.items())),
    }
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        json.dump(doc, f, indent=1, sort_keys=False)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
