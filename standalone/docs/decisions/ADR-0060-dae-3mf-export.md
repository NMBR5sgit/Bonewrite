# ADR-0060: COLLADA and 3MF export

Status: ACCEPTED (2026-12-25). Adds the two writers that spec §8.1 lists and Bonewrite lacked: a COLLADA 1.4.1 exporter in `formats/dae` (`bonewrite.dae`) and a mesh exporter in `formats/3mf` (`bonewrite.3mf`). It also extends the COLLADA importer with animation import, so exported clips read back. Supersedes the "no exporter" scope of ADR-0043 (3MF) and ADR-0048 (COLLADA), and the import-only targets of the RC matrix (ADR-0042, ADR-0046). No new crates and no new third-party code.

## Context

- Spec §8.1 lists COLLADA (Tier 1) and 3MF (Tier 3) as formats to read and write. Both plugins could only read (ADR-0043, ADR-0048), so `--export x.dae` / `x.3mf` failed with "no exporter".
- COLLADA is still the exchange format of older DCC tools, game engines and asset stores for skinned characters. 3MF is what slicers and CAD tools use in place of STL, so a rigged part has to go back out to them as a mesh.
- Both plugins are Rust crates behind the C plugin ABI v2 (ADR-0049) and also ship as cdylib twins. Neither writer needs rig data (constraints, bone roles, …): the host reports what a v2 exporter cannot see (ADR-0053), so both stay on ABI v2.

Sources (official only; element and attribute names were taken from these documents and never invented):

- COLLADA 1.4.1: Khronos, *COLLADA – Digital Asset Schema Release 1.4.1, 2nd Edition* (`collada_spec_1_4.pdf`, https://www.khronos.org/files/collada_spec_1_4.pdf) and the schema `collada_schema_1_4_1.xsd` (namespace `http://www.collada.org/2005/11/COLLADASchema`, https://www.khronos.org/files/collada_schema_1_4_1.xsd).
- 3MF: 3MF Consortium, *3MF Core Specification* (https://github.com/3MFConsortium/spec_core, document revision 1.4.0, whose history includes 1.3.0; nothing the writer uses changed after 1.3: the removed `mirror` was never written) and *Materials and Properties Extension* 1.2.1 (https://github.com/3MFConsortium/spec_materials). Only base materials (Core ch. 5), `texture2d` (Materials ch. 6) and `texture2dgroup` / `tex2coord` (Materials ch. 3) are used. Part names, relationship types and content types follow Core ch. 2 and Appendix C.

## Decision

### Common writer pattern

- Each plugin has `write.rs` with one `build(reader)` returning the output and an `Issue` list. `validate` runs `build` and reports every issue through `report_add`. `export` runs it again and reports only the issues the plan did not already list, so each code appears once.
- Output is byte-identical for equal scenes: fixed element and part order, scene order everywhere, numbers in Rust's shortest round-trip form with `-0` printed as `0`, fixed time stamps. Non-finite values are written as 0 and reported (`*_NON_FINITE_VALUES`).
- Messages carry counts and names, never computed floats, so reports are the same on every platform (the round-trip golden is shared).
- Every difference the Bonewrite importer will show on re-import is predicted and reported, so `crates/roundtrip` finds no silent loss.

### COLLADA 1.4.1 writer (`formats/dae/src/write.rs`)

| IR | COLLADA |
|---|---|
| space | `<unit meter="1">`, `<up_axis>Y_UP</up_axis>`: the canonical space, no conversion |
| `dae:asset` bag entry | `<asset>` contributor, created/modified kept; `<authoring_tool>` is `Bonewrite COLLADA exporter <version>` (`DAE_ASSET_REGENERATED`); without the entry the time stamps are `1970-01-01T00:00:00Z` |
| names | `xs:NCName` ids made unique, names kept where legal (`DAE_NAMES_SANITIZED`) |
| mesh | `<geometry><mesh>`: positions, normals, UV sets (v flipped) and colour sets as `<source>`s, one `<triangles>` per submesh material. Vertices are written in first-use order, because importers number them that way (`DAE_VERTICES_REORDERED`). Tangents are dropped |
| material | `<effect>` with the profile_COMMON shading model read from the source (`constant`, `lambert`, `phong`, `blinn`) or `lambert`; base colour and alpha (`transparency`); base-colour texture in `diffuse` (emission for `constant`), emissive texture in `emission`, normal map in an FCOLLADA `<bump>` extra. Sampler wrap/filter, `bind_vertex_input` for the UV set. Metallic/roughness have no slot (`DAE_PBR_APPROXIMATED`); metallic-roughness and occlusion textures are dropped (`DAE_TEXTURES_DROPPED`) |
| image | written next to the document as `<stem>_<index>_<image>.<ext>` (`DAE_IMAGES_WRITTEN`); an image without pixels keeps its relative reference (`DAE_IMAGE_REFERENCE_KEPT`) |
| node | `<node>` with one `<matrix>`; mesh instances as `<instance_geometry>` / `<instance_controller>` with `<bind_material>` |
| skeleton | `JOINT` node trees. The skeleton holder is the node that names it, or a mesh-less identity node whose name is the skeleton's. The importer's grouping, names, bone order, ids and derived lengths are predicted and reported (`DAE_SKELETON_SPLIT`, `DAE_SKELETON_NAMES_DROPPED`, `DAE_BONES_REORDERED`, `DAE_BONE_IDS_RENUMBERED`, `DAE_BONE_LENGTH_DERIVED`, `DAE_BONE_ATTRIBUTES_DROPPED`) |
| skin | `<controller><skin>` with identity `bind_shape_matrix`, the exact inverse bind matrices, joints and weights. A skin without one inverse bind matrix per bone gets them from the bind pose (`DAE_IBM_DERIVED`); bind poses that differ from what the importer rebuilds from the IBMs are reported (`DAE_BIND_POSE_FROM_IBM`) |
| morphs | `<controller><morph method="NORMALIZED">` with one absolute target geometry per blend shape and the default weights; normal deltas are dropped when the base has no normals (`DAE_MORPH_NORMALS_DROPPED`) |
| animation | one `<matrix>` channel per animated node or joint, translation/rotation/scale composed at the union of their key times (`DAE_ANIMATION_AS_MATRIX`, `DAE_ANIMATION_RESAMPLED`); cubic keys written as linear (`DAE_ANIMATION_CUBIC_SAMPLED`); morph weights as channels targeting `<controller>-weights-array(i)`; one `<animation_clip>` per clip (`DAE_EMPTY_CLIPS_DROPPED`) |
| extension bag | other entries dropped (`DAE_EXTENSIONS_DROPPED`) |

Other codes: `DAE_EMPTY_MESH`, `DAE_NO_FACES`, `DAE_TRAILING_INDICES`, `DAE_BAD_TRIANGLES`, `DAE_LOOSE_VERTICES_DROPPED`, `DAE_SUBMESHES_REBUILT`, `DAE_MATERIAL_INDEX_INVALID`, `DAE_MATERIAL_EXTRAS_APPROXIMATED`, `DAE_IMAGE_DATA_MISSING`, `DAE_IMAGES_DROPPED`, `DAE_UV_TRANSFORM_DROPPED`, `DAE_SKIN_INVALID`, `DAE_MORPH_INVALID`, `DAE_SKINNED_NODE_REROOTED`, `DAE_NODE_SKELETON_LINKS_DROPPED`, `DAE_SKELETONS_REORDERED`, `DAE_UNPLACED_CONTROLLERS`, `DAE_ANIMATION_CHANNELS_DROPPED`, `DAE_NON_FINITE_VALUES`.

### COLLADA animation import (`formats/dae/src/anim.rs`)

ADR-0048 dropped `<library_animations>`. The importer now reads the two target forms the writer produces, so its clips survive a round trip: channels that target a node's whole `<matrix>` (its only transform element) are retargeted to the IR local pose and decomposed to TRS keys; `id(i)` targets of a morph's `MORPH_WEIGHT` array become morph-weight channels. `<animation_clip>`s become clips; channels in no clip form one clip `animation`. Other targets (`translate`, `rotate`, element members) are still reported Dropped.

### 3MF writer (`formats/3mf/src/write.rs`)

Package (Core ch. 2, Appendix C): `[Content_Types].xml` (Defaults for `rels`, `model`, and `png` / `jpg` when used), `_rels/.rels` (StartPart relationship to `/3D/3dmodel.model`), `3D/3dmodel.model`, `3D/_rels/3dmodel.model.rels` (one 3D Texture relationship per image) and `3D/Textures/<index>_<stem>.png|jpg`, in that order. XML parts are deflated, images stored. Every entry has the ZIP epoch time stamp and mode 0644 (the existing `zip` dependency). There are no export options.

| IR | 3MF |
|---|---|
| units, axes | `unit="millimeter"`, the Core default and what slicers expect: metres × 1000. Y-up becomes Z-up, (x, y, z) → (x, −z, y), the inverse of the importer (`3MF_UNITS_WRITTEN`, `3MF_AXES_CONVERTED`) |
| transforms | Core §3.3 row-vector 3×4 matrices: `M = Pᵀ·L·P` with `P: (x, y, z) → (x, z, −y)`, translation in millimetres; identity transforms are omitted. A unit test checks the importer's `canonical_matrix` inverts it |
| mesh | one `<object type="model">` per IR mesh with triangles, shared by every node that uses it. Vertices with the same written position are welded (`3MF_VERTICES_WELDED`), numbered in IR vertex order, so a mesh without duplicates keeps its indices; unused vertices are not written (`3MF_LOOSE_VERTICES_DROPPED`). Triangles that repeat a vertex after welding are dropped, because Core §4.1.4 requires distinct vertices (`3MF_DEGENERATE_TRIANGLES`). A mesh in which some directed edge is not matched by exactly one reverse edge is written as `type="surface"` (`3MF_NOT_MANIFOLD`, Core §4.1). Skinned meshes are written in their stored (bind) pose, like STL and OBJ |
| nodes | a node with a mesh and no kept child references the mesh object; its name is lost when it differs from the mesh's (`3MF_NODE_NAMES_DROPPED`). Any other node with geometry below it is a components object named after the node: its own mesh first (identity), then its children with their local transforms (`3MF_MESH_NODES_SPLIT`). Roots become build items. Nodes without geometry below them are not written (`3MF_EMPTY_NODES_DROPPED`); meshes no node uses become identity build items (`3MF_MESH_WITHOUT_NODE`); nodes in a parent cycle are reported (`3MF_NODES_UNREACHABLE`). The traversal is iterative |
| materials | one `<basematerials>` (resource id 1) with one `<base>` per IR material: name and `displaycolor` `#RRGGBBAA`, RGB sRGB-encoded from the linear base colour (Materials §1.2), alpha linear (`3MF_MATERIALS_AS_BASE`, which names the PBR values not written). If every triangle of an object has the same base, the object carries `pid`/`pindex` and the triangles nothing; otherwise each triangle is explicit, and a base `default` is added for triangles without a material (`3MF_DEFAULT_MATERIAL_ADDED`) |
| textures | a base-colour texture with PNG or JPEG pixels becomes `m:texture2d` (wrap → `tilestyleu/v` wrap/clamp/mirror, magnification filter → `filter` linear/nearest/auto; `3MF_SAMPLER_APPROXIMATED` for mipmap or differing minification filters). Each (mesh, material) gets one `m:texture2dgroup` whose `tex2coord`s come from the texture's UV set, v flipped to 3MF's bottom-left origin, with a UV transform baked in (`3MF_UV_TRANSFORM_BAKED`). Textured triangles carry `pid` and `p1/p2/p3` |
| metadata | the Core §3.4.1 well-known names (Title, Designer, Description, Copyright, LicenseTerms, Rating, CreationDate, ModificationDate, Application) from the bag key `3mf:metadata`; other names would need a vendor namespace and are reported (`3MF_METADATA_DROPPED`) |
| everything else | skeletons (`3MF_SKELETONS_DROPPED`, with bone counts), skins, morph targets, animations (with clip and channel counts), normals, tangents, vertex colours, unused UV sets, other texture slots and other extension-bag entries are reported Dropped with counts |

Resources are written in the order base materials, textures, texture groups, mesh objects, components objects, with sequential ids, so every resource is defined before it is referenced (Core §3.4.2). The model has no `xml:lang` and no required extensions; the materials namespace is declared only when a texture group is written. A scene with no valid triangle is refused with `3MF_NO_GEOMETRY` (Error), because a 3MF build needs an item.

Other codes: `3MF_EMPTY_MESH`, `3MF_NO_FACES`, `3MF_TRAILING_INDICES`, `3MF_BAD_TRIANGLES`, `3MF_SUBMESH_INVALID`, `3MF_SUBMESH_OVERLAP`, `3MF_MATERIAL_INDEX_INVALID`, `3MF_TEXTURES_WRITTEN`, `3MF_TEXTURES_DROPPED`, `3MF_IMAGE_DATA_MISSING`, `3MF_TEXTURE_FORMAT_UNSUPPORTED`, `3MF_TEXTURE_FACTOR_DROPPED`, `3MF_TEXTURE_UVS_MISSING`, `3MF_IMAGES_DROPPED`, `3MF_METADATA_WRITTEN`, `3MF_EXTENSIONS_DROPPED`, `3MF_NAMES_SANITIZED`, `3MF_NON_FINITE_VALUES`.

**Texture content type.** Materials Appendix lists the 3D Texture part content type `application/vnd.ms-package.3dmanufacturing-3dmodeltexture`, but `texture2d@contenttype` must be `image/png` or `image/jpeg` (Materials ch. 6). The writer declares the parts as `image/png` / `image/jpeg` by extension, which agrees with `texture2d@contenttype` and is what lib3mf writes and reads; the 3D Texture relationship type marks them as textures.

## Verification

- Unit and plugin tests: `formats/dae/src/write_tests.rs` (round trips of meshes, materials, textures, skins, morphs, animations; byte-identical output; each code reported once) and `formats/3mf/src/write_tests.rs` (units, axes and transforms through a two-level hierarchy compared as world-space triangles; shared meshes, split and unplaced nodes; package parts, texture2d / group / base materials and the read-back UVs; metadata; every loss with its count; determinism; refusal of a scene without triangles; non-finite values), plus a transform-inverse unit test.
- Conformance: `crates/conformance/tests/dae.rs` (`skinned_2bone.dae`, one reported difference: the regenerated authoring tool) and `three_mf.rs` (`parts_plate.3mf`, lossless).
- Round-trip matrix (`docs/ROUNDTRIP_RESULTS.md`): a `3mf` column was added and the `dae` column filled; no silent loss. `parts_plate.3mf` → 3MF is lossless.
- RC matrix: `dae` and `3mf` are now export targets (still 336 cases, all passing locally on Windows).
- External validators: every COLLADA file exported from the fixtures validates against `collada_schema_1_4_1.xsd` (lxml) and loads in pycollada's strict mode with consistent skins, morphs and animations. All 41 3MF files exported from the fixtures, plus a textured glTF quad, read in lib3mf 2.5.0's strict mode without a warning, and lib3mf's `IsManifoldAndOriented` agrees with the written object type on every mesh. Blender 5.3 no longer ships COLLADA import, so it was not used.

## Consequences

- `--export x.dae` and `--export x.3mf` work in the CLI, the Studio export list and the MCP server; the plugins' manifests declare the exporter and `write_files`.
- A COLLADA round trip keeps skeletons, skins, morphs and clips, but animation comes back as per-node matrix keys decomposed to TRS (not the original channels) and node TRS animation on a node with other transform elements is not readable by the importer.
- 3MF stays mesh-only by design. Base materials written by Bonewrite are dropped by the Bonewrite 3MF importer (ADR-0043), which reports it; other 3MF consumers show them.
- Not done: COLLADA 1.5 output, `<library_physics_*>` / kinematics, cameras and lights; 3MF colour groups, composite materials, multiproperties, beam lattices, slices, production-extension parts, thumbnails, and per-vertex colours as colour groups.
