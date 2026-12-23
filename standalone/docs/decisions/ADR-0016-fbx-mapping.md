# ADR-0016: FBX ↔ IR mapping (fmt_fbx)

Status: ACCEPTED (2026-12-22). Implements ADR-0006 option (2): ufbx reads, an in-house FBX 7.4 binary writer writes. The skinning-space rules of ADR-0012 apply unchanged.

## IR convention made explicit
- **UV origin is top-left (v down)**, which is the glTF convention that `fmt_gltf` already stores unchanged. FBX UVs have a bottom-left origin, so `fmt_fbx` maps `v_ir = 1 − v_fbx` in both directions (`FBX_UV_FLIPPED`, Converted, reported once per file).

## FBX → IR (importer, ufbx 0.11.8)
- The file is read through `RigHost.read_file` and parsed with `ufbx::load_memory`. External files are never opened (`load_external_files = false`), so the capability gate holds.
- **Space**: `target_axes` = right-handed Y-up (+X right, +Y up, +Z front), `target_unit_meters = 1`, `space_conversion = ModifyGeometry`. Geometric transforms are baked into vertices (`geometry_transform_handling = ModifyGeometry`). Non-standard inherit modes are compensated (`inherit_mode_handling = Compensate`). Metadata records the file's own `GlobalSettings`: `source_up_axis` from `UpAxis`/`UpAxisSign`, and `source_unit_scale_meters` = `UnitScaleFactor` × 0.01. When the file is not already canonical, `FBX_SPACE_CONVERTED` (Converted) is reported.
- **Bones** are nodes with a skeleton attribute (LimbNode/Root/Limb) plus every node used as a skin-cluster bone.
  - Skeletons are the connected groups formed by union-find over (bone, nearest bone ancestor) and over all bones of one skin deformer. A multi-root forest is allowed.
  - Bones (and nodes) keep file order, with a stable parents-first fix-up for children that appear before their parent. Files Bonewrite writes therefore come back in the order they were written.
  - Skeleton space is scene world, as in glTF: a root bone's `rest_local` is its full world transform.
  - Bone `id` is the ufbx `typed_id`, unless a valid `bonewrite_id` user property round-trips an earlier id.
  - `length`, `roll`, `role` and `deform` come from the `bonewrite_*` user properties when present. Otherwise length is derived as in ADR-0012, and `deform` is true exactly when the bone drives a cluster.
- **Skin**: for cluster b, ufbx gives `geometry_to_bone_b` and `bind_to_world_b`. The mesh's bind placement is `G = bind_to_world_0 · geometry_to_bone_0` (first cluster). Positions are stored as `G·v` and `IBM_b = geometry_to_bone_b · G⁻¹`, so every cluster stays exact even when clusters disagree about G. `bind_local` is derived from `world_bind = IBM⁻¹`, and bones without clusters bind at rest. Dual-quaternion skinning is `FBX_DQ_SKINNING` (Approximated, evaluated as LBS). A second skin deformer on the same mesh is dropped with a report.
- **Nodes**: every non-root, non-bone node becomes an IR node with `local = inverse(IR parent world) · world`.
  - Skinned-mesh nodes are IR roots with an identity transform (FBX ignores their transform for skinned vertices).
  - A node whose parent is a bone is re-rooted with its world transform baked in (`FBX_NODE_UNDER_BONE`, Converted).
  - A child of a skinned-mesh node keeps its world transform (`FBX_NODE_UNDER_SKINNED_MESH`, Converted).
  - Transforms that cannot be decomposed into TRS are `FBX_SHEAR` (Approximated).
- **Meshes**: one IR mesh per ufbx mesh.
  - Polygons are triangulated with `ufbx::triangulate_face` (`FBX_TRIANGULATED`, Converted, only for non-triangles).
  - Polygon-vertices are welded on (control point, normal, tangent, every UV set, every color set) bit patterns. Welded vertices are sorted by (control point, first appearance), so a file written by Bonewrite keeps its vertex order. Weights and morph deltas map through each welded vertex's control point.
  - Control points no polygon uses are dropped (`FBX_LOOSE_VERTICES_DROPPED`, Dropped).
  - Normals and tangents pass through bit-exact when the bind placement G is identity; otherwise they are transformed and renormalised. Tangent `w` is rebuilt from the sign of (N × T) · B.
  - Point and line faces are Dropped.
  - Per-face materials become one submesh per material, in material order.
- **Morphs**: one IR morph per blend channel, built from the channel's full-weight (last) keyframe shape; `default_weight` = channel weight ÷ 100. In-between shapes are `FBX_INBETWEEN_SHAPES` (Approximated).
- **Materials**: one IR material per ufbx material. `base_color` is PBR base colour when present, else FBX diffuse colour × factor. Alpha is 1 − transparency. `metallic`/`roughness` come from the `bonewrite_metallic/roughness` user properties, else the ufbx PBR values, else 0 / 1.
- **Provenance**: the host accepts only the ABI metadata keys (`format`, `source_up_axis` limited to y/z, `source_unit_scale_meters`, `source_right_handed`, `import_option.*`). FBX-specific provenance (file version, creator, ASCII flag, the original up axis including x and signs, unit) goes into the extension entry `fbx:source`. The writer regenerates that entry, so it is not counted as a dropped extension.
- Not representable in ABI v1 and reported per kind, never silently: animation stacks, cameras, lights, textures, constraints, NURBS/curves, cache deformers, and any ufbx warnings (forwarded as Warning).

## IR → FBX (in-house FBX 7.4 binary writer)
- **Container**:
  - header `Kaydara FBX Binary  \0\x1a\0`, then version 7400;
  - 32-bit node records; a 13-byte null record after child lists and after property-less nodes;
  - top level: FBXHeaderExtension, FileId, CreationTime, Creator, GlobalSettings, Documents, References, Definitions, Objects, Connections, Takes;
  - footer as observed in files the FBX SDK accepts: FOOT_ID, 4 zero bytes, 16-byte alignment padding (16 when already aligned), version, 120 zero bytes, magic.
  - FileId and CreationTime are the fixed pair those files use (`1970-01-01 10:00:00:000`), which keeps output deterministic.
  - Arrays are written uncompressed (encoding 0), which is valid and dependency-free.
- **Space**: `UpAxis 1, FrontAxis 2, CoordAxis 0` (all sign +1) and `UnitScaleFactor 100`, i.e. the file is canonical Y-up metres, so readers convert only if they need to.
- **Models**:
  - IR nodes become `Model` (`Null` or `Mesh`), parented as in the IR.
  - Each skeleton's bones become `LimbNode` Models with `NodeAttribute` `LimbNode`. Root bones sit at the scene root with `rest_local` pre-multiplied by the world of the first IR node that references the skeleton, which is identity for the common case. That gives FBX bone world = NodeWorld · rest, matching ADR-0012.
  - Rotation is written as XYZ Euler degrees with `InheritType 1` (RSrs = plain matrix composition).
  - Bonewrite-only bone data travels as `bonewrite_id/length/roll/role/deform` user properties.
- **Meshes**:
  - one `Geometry` per IR mesh, connected to every Model that uses it;
  - `Vertices` hold control points, which are the IR vertices, so welding is lossless;
  - `PolygonVertexIndex` holds triangles;
  - `LayerElementNormal` is ByPolygonVertex/Direct; each UV set is a `LayerElementUV` (IndexToDirect, v flipped); each color set is a `LayerElementColor`;
  - `LayerElementMaterial` is ByPolygon when submeshes carry materials. Triangles without a material get a `bonewrite_default` material (`FBX_DEFAULT_MATERIAL`), because FBX material layers cover every polygon. Submeshes without any material are merged (`FBX_SUBMESHES_MERGED`);
  - tangents are written as `LayerElementTangent` + `LayerElementBinormal` (B = w · N × T), and only when normals exist (`FBX_TANGENTS_DROPPED` otherwise);
  - a mesh that no node references gets its own root `Mesh` Model (`FBX_UNPLACED_MESH`).
- `-0.0` is written as `+0.0`, and output is byte-deterministic for a given scene. Re-exporting an imported file keeps the same record structure; floats may differ in the last bits (Euler decomposition).
- **Skin**: one `Skin` deformer per skinned mesh and one `Cluster` per bone that has influences. `TransformLink = NodeWorld · IBM_b⁻¹`, `Transform = IBM_b` (= inverse(TransformLink) · mesh world). A `BindPose` lists the mesh and the bones.
- **Morphs**: `BlendShape` + `BlendShapeChannel` (`DeformPercent` = weight × 100) + `Shape` geometry holding the non-zero position deltas (and normal deltas when present).
- **Materials**: `Material` with `DiffuseColor`/`Opacity`. Classic FBX materials have no metallic or roughness, so these travel as `bonewrite_metallic/roughness` user properties. Other readers ignore them.
- The IR extension bag has no FBX home, so non-empty bags are `FBX_EXTENSIONS_DROPPED` (Dropped). FBX remains a delivery format; `.bonewrite` and glTF are the lossless ones (§15).

## Verification
The exporter's output is re-imported through ufbx in tests: IR → FBX → IR keeps topology, weights, IBMs, rest/bind poses, morphs and materials within float tolerance. Downstream DCC checks (Blender headless import) run as an optional script, never as a gate dependency: `scripts/verify_fbx_blender.py`. On 2026-12-22, Blender 5.3 imported FBX files written from 10 fixtures. All 10 imports returned FINISHED. Every skinned mesh arrived with one vertex group per bone and an Armature modifier. `morph_cube` kept its 3 shape keys, and the rigid `rigid_parts_piston` came in as an armature with 4 unskinned meshes.
