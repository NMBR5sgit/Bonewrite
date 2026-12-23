# Format Capability Matrix (spec §8, §9.10; format-adapter contract)

Status: glTF/GLB, FBX, OBJ and STL rows are VERIFIED (M4): each cell is backed by adapter tests and by the round-trip matrix in `docs/ROUNDTRIP_RESULTS.md` (`crates/roundtrip/tests/matrix.rs`, ADR-0020). Other rows are PLANNED targets: per the format-adapter rules a cell becomes a claim only once an adapter test proves it. Column values follow spec §9.10.

| Format | Tier | Milestone | Implementation | Mesh | Multi-mesh | Materials | Skeleton | Skin | Multi-root | Morphs | Constraints | Animation | Custom metadata |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| glTF 2.0 / GLB | 1 | M4 (verified) | `gltf` read, in-house write (ADR-0012) | yes | yes | partial (PBR base colour, metallic, roughness; textures Dropped) | full | full (4/set; extra sets, unlimited) | yes | full | none (rig data travels in the bag) | none in ABI v1 (reported Dropped) | preserved (node/mesh/primitive/skin/material/scene extras + unknown extensions → bag); lossless round trip for every fixture |
| FBX binary 7.x / ASCII read | 1 | M4 (verified) | `ufbx` read, in-house 7.4 binary write (ADR-0016) | yes | yes | partial (diffuse/opacity + `bonewrite_*` metallic/roughness; other channels kept as properties) | full | full (unlimited) | yes | full | none (Dropped) | none in ABI v1 (reported Dropped) | user + unmapped material properties kept (`fbx:*:props`, written back); other bag entries Dropped (ADR-0020) |
| OBJ (+MTL) | 1 | M4 | in-house read (`fmt_obj`, verified); no writer yet | yes (ngons ear-clipped, UV v flipped, corners welded) | yes (one mesh + root node per `o`/`g` name; `usemtl` → submeshes) | partial (sibling MTL `Kd`, `d`/`Tr`, `Pm`, `Pr`; textures/other props Dropped) | none | none | — | none | none | none | dropped |
| STL | 1 | M4 | in-house read (`fmt_stl`, ASCII + binary, verified); no writer yet | yes (exact-position weld; facet normals Dropped) | yes (one mesh + root node per ASCII solid; binary = one) | none (attribute colours Dropped) | none | none | — | none | none | none | dropped |
| Collada (DAE) | 1 (spec) | **deferred — ISSUE-004** | TBD (no maintained Rust lib verified) | — | — | — | — | — | — | — | — | — | — |
| PLY | 2 | v1.0 | in-house | yes | no | none | none | none | — | none | none | none | dropped |
| USD / USDA / USDC / USDZ | 2 | v1.0 | OpenUSD plugin | yes | yes | partial | full (UsdSkel) | full | yes | full | none | full | preserved (customData) |
| VRM 1.0 / 0.x | 2 | v1.0 | glTF-based exporter + humanoid validator | yes | yes | partial (MToon via bag) | full (humanoid map required) | full | no | full (expressions) | spring bones via bag | — | preserved |
| BVH | 3 | later | in-house | none | — | — | full (motion) | none | no | none | none | full | dropped |
| URDF / SDF | 3 | later | in-house | refs | yes | none | kinematic tree | none | no | none | joint limits | none | sidecar |
| Alembic, 3MF, PMX/VMD, X3D, .blend bridge | 3 | plugin/later | plugins | — | — | — | — | — | — | — | — | — | — |

Rules applied everywhere:
- OBJ/STL imports never claim a skeleton; rigged export to them is mesh-only with a `Dropped` entry for skeleton/skin/morphs (spec §8.2). The OBJ and STL rows describe the importers as implemented and tested (`formats/obj`, `formats/stl`); neither has an exporter yet, so the registry answers "no exporter" for `.obj`/`.stl` targets. Both assume metres (`OBJ_UNITS_ASSUMED` / `STL_UNITS_ASSUMED` warnings).
- Influence clamping (e.g., glTF 4 per set when a single set is required by a preset) is an `Approximated` entry with counts.
- Every import and export produces a fidelity report with categories Read / Converted / Approximated / Dropped / Warning / Error and a severity on every entry.
