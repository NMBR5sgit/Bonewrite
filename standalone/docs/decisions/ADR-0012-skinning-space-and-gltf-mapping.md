# ADR-0012: Skinning space convention and the glTF 2.0 mapping

Status: ACCEPTED (2026-12-22). Fills a gap in DATA_MODEL.md / canonical-scene: the IR stores IBMs and bind/rest transforms, but neither says which space they live in.

## IR skinning space (normative for every adapter)
- **Skeleton space** is the local space of the node(s) that reference the skeleton (`IrNode.skeleton`). A root bone's `rest_local`/`bind_local` is relative to skeleton space; other bones are relative to their parent bone.
- A skinned mesh's positions are in skeleton space at bind time. `inverse_bind_matrices[b]` maps skeleton space into bone `b`'s bind space, so `IBM[b] = inverse(world_bind[b])` when the two agree.
- Deformed position in world space: `NodeWorld · Σ_b w_b · WorldPose_b · IBM_b · v`, where `NodeWorld` is the world matrix of the node that carries the mesh + skeleton.
- Bind pose (`bind_local`) and rest pose (`rest_local`) are independent (canonical-scene rule 5). The IBMs are what actually deform the mesh; `bind_local` is kept consistent with them by importers.

## glTF 2.0 → IR (fmt_gltf importer)
- glTF is canonical space already (Y-up, metres, right-handed): no axis/unit conversion. Metadata gets `format = "gltf"`, `source_up_axis = "y"`, `source_unit_scale_meters = 1`.
- The default scene is imported (option `scene` picks another). Nodes outside it are reported as `GLTF_SCENE_SKIPPED` (Dropped).
- **One IR skeleton per glTF skin.** Joints are sorted parents-first (depth, then joint order). A bone's parent is its nearest ancestor that is also a joint of that skin. Bone `id` = the glTF node index, unless a valid `extras.bonewrite.id` round-trips an earlier id.
- Skeleton space = glTF scene world. So a root bone's `rest_local` is the joint's full world transform, including non-joint ancestors such as an armature node. This follows glTF, where the skinned mesh node's own transform is ignored.
- `bind_local` is derived from the skin's IBMs (`world_bind = inverse(IBM)`). Missing IBMs mean identity, per the glTF spec, and are passed explicitly.
- Skinned mesh nodes become IR **root** nodes with an identity transform that carry both mesh and skeleton. Joint nodes become bones, not IR nodes. A non-joint node below a joint is re-rooted with its world transform baked in (`GLTF_NODE_UNDER_JOINT`, Converted), because IR nodes cannot have a bone as parent.
- All primitives of a glTF mesh merge into one IrMesh with one submesh per primitive. Attributes missing from some primitives are zero-filled (`GLTF_ATTR_ZERO_FILLED`, Warning). Strips and fans are triangulated (Converted). Point and line primitives are Dropped.
- All `JOINTS_n/WEIGHTS_n` sets are read, so more than 4 influences per vertex are kept. Zero weights are skipped, and duplicate joints within a vertex are summed (Converted).
- Matrices with shear are decomposed to TRS (`GLTF_SHEAR`, Approximated). The raw matrix is kept in the extension bag under `gltf:node:{i}:matrix` or `gltf:bone:{s}:{id}:matrix`.
- Not representable in IR/ABI v1, reported per kind and never silent: animations, cameras, textures/images/samplers, lights, node-level morph weight overrides, morph tangent deltas.
- Bone length is derived (first child distance, else parent's length, else 0.1; `BONE_LENGTH_DERIVED`, Info) unless `extras.bonewrite` provides it.

## Extension bag keys (namespace `gltf:`)
Indices are IR handles (node index, mesh index, material index, skeleton index + bone id), never names.
- `gltf:node:{n}:extras`, `gltf:node:{n}:extensions`, `gltf:node:{n}:matrix`
- `gltf:bone:{s}:{id}:extras`, `gltf:bone:{s}:{id}:extensions`, `gltf:bone:{s}:{id}:matrix`
- `gltf:mesh:{m}:extras` (minus `targetNames`), `gltf:mesh:{m}:extensions`
- `gltf:material:{k}`: `{alphaMode, alphaCutoff, doubleSided, emissiveFactor, extensions, extras}`
- `gltf:asset`: `{generator, copyright, extras}`; `gltf:scene`: `{name, extras}`

Bonewrite-only data travels inside glTF `extras.bonewrite`:
- per bone node: `{id, length, roll, role, deform}`;
- per scene: `{"extensions": {key: value}}` for every bag key the exporter cannot place natively (other namespaces, or `gltf:` keys whose index no longer exists).
The importer strips `extras.bonewrite` back out, so IR → GLB → IR is lossless for everything ABI v1 carries.

## IR → glTF (in-house GLB writer)
- glTF nodes = IR nodes (same order), then the bones of each skeleton. A skeleton's root joints become children of the first IR node that references it, or scene roots if no node does. That makes joint world = `NodeWorld · rest` and satisfies the IR deformation formula above.
- One glTF mesh per IR mesh with one primitive per submesh. Primitives share vertex accessors and each has its own `u32` index accessor; a mesh without submeshes is written as one primitive.
- Influences are written as `ceil(max/4)` `JOINTS_n` (u16) and `WEIGHTS_n` (f32) sets, so nothing is truncated.
- One glTF skin per distinct (skeleton, IBM set). POSITION accessors carry min/max (spec requirement).
- `.glb` is written as a binary container. `.gltf` is written as JSON with an embedded base64 `data:` buffer, so no extra files are needed and only the one granted write is used.
- Non-unit-sum weights produce `GLTF_WEIGHTS_NOT_NORMALIZED` (Warning), not a silent renormalization. More than 65535 bones, or an IBM count that differs from the bone count, is an Error.
