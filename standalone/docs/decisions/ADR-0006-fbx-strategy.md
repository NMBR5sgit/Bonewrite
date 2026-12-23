# ADR-0006: FBX strategy

Status: PROPOSED (owner/legal confirm R-03 position)

Context: FBX is Tier 1 and the dominant cost (§5.1). The Autodesk FBX SDK "cannot be redistributed or repackaged without written permission from Autodesk" (Autodesk FBX developer documentation, retrieved 2026-12-22).

Options: (1) Autodesk SDK; (2) ufbx read + in-house binary 7.4 writer; (3) Assimp FBX.

Decision: (2). ufbx 0.11.8 (MIT OR Unlicense) for import; an in-house FBX 7.4 binary writer as the `fmt_fbx` exporter. Axis/unit conversion is detected from the file's GlobalSettings (never assumed) and reported as `Converted`. Compatibility is proven by a downstream fixture suite (Blender, Unity, Unreal, Godot) — those apps are test tools only.

Consequences: Writer quality depends on our fixture coverage; glTF remains the recommended primary interchange (§15).
