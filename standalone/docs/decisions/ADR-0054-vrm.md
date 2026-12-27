# ADR-0054: VRM 1.0 / 0.x import and export

Status: ACCEPTED (2026-12-25). The owner asked for VRM import and export in the glTF plugin, carried by the plugin ABI v3 rig data (ADR-0053), and for the stale-node-index bug in kept root extensions to be fixed. No new crates.

## Context

- VRM is glTF 2.0 (GLB) plus root extensions: VRM 1.0 uses `VRMC_vrm`, `VRMC_springBone`, plus `VRMC_node_constraint` on nodes and `VRMC_materials_mtoon` on materials. VRM 0.x uses one `VRM` root extension.
- Before this change the glTF reader kept unknown root extensions verbatim in the bag (`gltf:root:extensions`). The writer orders nodes its own way (IR nodes, then bones per skeleton, then placed-mesh nodes), so every node index inside a kept extension could point at a different node after a round trip. A VRM `humanBones.hips.node` could name the wrong node with no report.
- The humanoid map and the expressions have IR homes (`IrBone::standard_map`, `IrRig::expressions`), but a v2 plugin cannot read or write them. ABI v3 can (ADR-0053).
- VRM 0.x differs from 1.0: the thumb bones are named one joint off, the preset names differ, bind weights are 0-100, binds name a mesh rather than a node, and the model faces -Z rather than +Z.

## Decision

- **The glTF plugin moves to ABI v3** (`RIG_API_V3`, `api_version = "3"`). It registers the `vrm` extension for import and export (`model/gltf-binary`). ADR-0053's "built-ins stay v2" is superseded for glTF only.
- **Import, VRM 1.0** (`formats/gltf/src/vrm.rs`):
  - `humanoid.humanBones` become `standard_map["humanoid"]` on the joint's bone. A human bone on a node that is not a joint is reported (`VRM_HUMANOID_NOT_JOINT`) and kept in the bag.
  - `expressions.preset` / `custom` become `IrExpression`s: preset `vrm:<name>`, category from the preset, `isBinary`, the three overrides, and `morphTargetBinds` (`node` index → that node's mesh, morph by index).
  - `materialColorBinds` and `textureTransformBinds` have no IR home. They stay under `vrm:expressions` in the bag, keyed by expression name (`VRM_EXPRESSION_MATERIAL_BINDS_KEPT`).
  - Everything else (meta, lookAt, firstPerson, `VRMC_springBone`, `VRMC_node_constraint`, MToon) stays in the bag, but every glTF index in it is rewritten as a **symbolic reference**: `{"$bw":"node"|"bone"|"mesh"|"material"|"image"|"texture", ...}`. Bones are named by skeleton, bone id and name; textures by image plus the sampler's values, since the writer rebuilds the texture table.
- **Import, VRM 0.x** (report `VRM_LEGACY_0X`), following UniVRM's migration code (`Packages/VRM10/Runtime/Migration/`):
  - `MigrationVrmHumanoid.cs`: 0.x `thumbProximal` / `thumbIntermediate` / `thumbDistal` are 1.0 `thumbMetacarpal` / `thumbProximal` / `thumbDistal`.
  - `MigrationVrmExpression.cs`: presets are renamed (`a`→`aa`, `i`→`ih`, `u`→`ou`, `e`→`ee`, `o`→`oh`, `blink_l`→`blinkLeft`, `joy`→`happy`, `sorrow`→`sad`, `fun`→`relaxed`, `lookup`→`lookUp`, ...); `unknown` is a custom expression; weights are divided by 100; a `mesh` bind is moved to the node that holds the mesh.
  - `MigrationVrm.cs`, `MigrationVrmSpringBone.cs`, `MigrationVrmFirstPersonAndLookAt.cs`: the rest (meta, secondaryAnimation, firstPerson, materialProperties, materialValues) is kept in `vrm:VRM0` with symbolic references. `-1` ("none") stays `-1`.
  - **Facing is not changed.** UniVRM (`RotateY180.cs`) and three-vrm (`VRMUtils.rotateVRM0`) turn the model 180° about Y. Bonewrite keeps the file's geometry as read, so a .glb round trip is lossless. `VRM_LEGACY_0X` says a `.vrm` export needs the turn and VRM 1.0 meta.
- **Joints shared by several skins.** The glTF reader makes one IR skeleton per skin, so a joint listed by several skins becomes one bone per skin, and the writer writes one node per bone. Real VRM files share joints (Seed-san: 2; VRM1_Constraint_Twist_Sample: 137). A reference to such a joint uses its copy in the **largest** skin that lists it (ties: the first), which is where the humanoid lives. Otherwise `head` could resolve to a face skin's copy that is not below `neck`. The import warns `VRM_SHARED_JOINTS`: meshes bound to the other copies do not follow spring bones or constraints. Merging skins into one skeleton is an IR change and is not part of this decision. (Done later by ADR-0072: skins that list the same joints are now one skeleton by default; the rule above applies with `merge_skeletons=false`.)
- **v2 host.** When the host table is older than v3 the plugin reports `VRM_RIG_API_UNAVAILABLE` and keeps the humanoid and expressions in the bag, still symbolic. The writer resolves them, so the data survives.
- **Writer** (`write.rs`, `vrm_export.rs`):
  - One resolver turns every symbolic reference into this output's index. What cannot be resolved removes the smallest containing entry (an optional field, a map entry or an array element) and is reported (`GLTF_EXTENSION_REF_UNRESOLVED`; an index that is out of range already on import is `VRM_REF_UNRESOLVED` for VRM data and `GLTF_EXTENSION_REF_UNRESOLVED` for node, bone and material extensions). Nothing points at the wrong node.
  - `VRMC_vrm` humanoid and expressions are generated from the rig JSON, merged with the kept parts. A 0.x scene exported as glTF regenerates `VRM` (reverse thumb and preset maps, weights ×100).
  - The plugin reports the rig data VRM cannot hold as `EXPORT_*_DROPPED` (Dropped/High), the same codes the host reports for v2 exporters.
- **`.vrm` export** writes GLB with `VRMC_vrm` `specVersion "1.0"` and `extensionsUsed`, after checks that fail the export (Error, even with force):
  - Meta: export options `{"meta":{...}}` are merged over the imported 1.0 meta (`null` removes a field). `name`, a non-empty `authors` and `licenseUrl` are required (`VRM_META_REQUIRED`); enums and the `allow*` booleans are validated (`VRM_META_INVALID`). Meta is never guessed, and 0.x meta is never converted, because its licence terms do not map onto 1.0's.
  - Humanoid: the 15 required bones (`VRM_HUMANOID_REQUIRED`), no bone mapped twice (`VRM_HUMANOID_DUPLICATE`), known names (`VRM_HUMANOID_UNKNOWN_BONE`), the VRM parent order (`VRM_HUMANOID_HIERARCHY`) and parent dependencies such as `upperChest` and finger chains (`VRM_HUMANOID_DEPENDENCY`).
  - Positive uniform scale on every node (`VRM_NODE_SCALE`). The spec (`VRMC_vrm-1.0/humanoid.md`) only requires positive scale on humanoid bones; uniformity is the owner's stricter rule. It allows a 1% spread, because the official Seed-san sample has 0.1% float noise on its hair nodes, and facing +Z with the left arm on +X (`VRM_NOT_FACING_PLUS_Z`, with the 180° hint).
  - Warnings only: `VRM_NOT_T_POSE`, `VRM_FEET_NOT_ON_GROUND`.
  - A 0.x scene gets 1.0 humanoid and expressions; the 0.x-only parts are listed in `VRM_LEGACY_0X_NOT_CONVERTED`.
- **Other unknown root extensions** are still written verbatim. The reader stores the source node order (`gltf:root:node_order`) only when such an extension is present and is not known to be node-free (`KHR_lights_punctual`, `KHR_materials_variants`, `KHR_xmp_json_ld`, `EXT_lights_image_based`). When the written order differs, the writer warns `GLTF_EXTENSION_NODE_INDICES` and names the extensions. The order itself is never written.

## Consequences

- A VRM round trip through `.glb`, `.gltf` or `.vrm` keeps every human bone, spring bone, constraint source, first-person annotation, MToon texture and thumbnail on the same-named object (regression tests in `formats/gltf/src/tests_vrm.rs`, CLI test in `crates/cli/tests/cli.rs`).
- Scenes without a humanoid map cannot be exported as `.vrm`. The round-trip matrix gains a `vrm` column that fails, with the reason, for every fixture: none of them is a humanoid.
- A VRM 0.x avatar exported as `.vrm` still faces -Z and fails `VRM_NOT_FACING_PLUS_Z` until the user rotates it. Bonewrite does not rotate silently.
- Checked against the official samples Seed-san and VRM1_Constraint_Twist_Sample (vrm-c/vrm-specification `samples/`, not in the repository). Both export to `.vrm` and `.glb`, and every human bone, spring joint, collider, node-constraint source, first-person annotation and expression bind sits on the same-named node as in the source.
- Spring bones, constraints and MToon are kept, not edited. Their IR mapping is future work.
- The tests use synthetic VRM documents built in code; no third-party VRM file is in the repository.
