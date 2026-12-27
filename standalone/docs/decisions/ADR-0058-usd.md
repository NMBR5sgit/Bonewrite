# ADR-0058: USD (UsdSkel) import and export

Status: ACCEPTED (2026-12-25). The owner asked for M11 "USD (UsdSkel)": a format plugin that imports USD and exports `.usda` and `.usdz` with UsdSkel skeletons, skin weights, blend shapes, animation and materials, checked against Blender and `usdchecker`.

Amended 2026-12-27 by ADR-0075: binary USDC (`.usdc`, and `.usdz` with a `.usdc` root layer) is now read and `.usdc` is written. The statements below that USDC is rejected (`USD_USDC_UNSUPPORTED`) are superseded. That code no longer exists.

## Context

- The capability matrix listed USD as Tier 2 ("OpenUSD plugin", not built), and THIRD_PARTY.md listed OpenUSD as "Evaluated, not adopted" with an unverified licence.
- Bonewrite plugins are Rust cdylibs behind the stable C ABI (ABI v3, ADR-0053). The C++ OpenUSD library cannot be linked into a plugin without a C++ toolchain, Python, TBB and Boost in the build, so the only practical library option is a Rust crate.

Sources (fetched 2026-12-25):

- UsdSkel introduction: https://openusd.org/release/api/_usd_skel__intro.html
- UsdSkel schemas, binding and joint order: https://openusd.org/release/api/_usd_skel__schemas.html
- `UsdSkelSkeleton`: https://openusd.org/release/api/class_usd_skel_skeleton.html
- `UsdSkelBindingAPI`: https://openusd.org/release/api/class_usd_skel_binding_a_p_i.html
- `UsdSkelAnimation`: https://openusd.org/release/api/class_usd_skel_animation.html
- `UsdSkelBlendShape`: https://openusd.org/release/api/class_usd_skel_blend_shape.html
- USDZ file format specification: https://openusd.org/release/spec_usdz.html
- USDA syntax: openusd.org has no standalone USDA grammar page (`spec_usda.html` does not exist), so the reference is the parser, the PEGTL grammar in `pxr/usd/sdf/textFileFormatParser.h` (https://github.com/PixarAnimationStudios/OpenUSD/blob/release/pxr/usd/sdf/textFileFormatParser.h), plus the file-format overview at https://openusd.org/release/usdfaq.html. The reader accepts that grammar for the constructs listed below.
- UsdPreviewSurface: https://openusd.org/release/spec_usdpreviewsurface.html
- Stage metrics (`upAxis`, `metersPerUnit`): https://openusd.org/release/api/group___usd_geom_up_axis__group.html, https://openusd.org/release/api/group___usd_geom_linear_units__group.html

## Decision

### Library: in-house reader and writer, no OpenUSD crate

Evidence for the one Rust candidate, `openusd` (https://crates.io/crates/openusd, https://github.com/mxpv/openusd), checked 2026-12-25:

| Question | Finding |
|---|---|
| Version | 0.9.0, released 2026-11-20. Pre-1.0, so the API is not stable. |
| Licence | The crate declares `MIT` (repository `LICENSE`, MIT, Maksym Pavlenko). Its published source also has `crates/openusd/third-party/LICENSE` and `NOTICE.txt`, which are OpenUSD's **Tomorrow Open Source Technology License 1.0** (Apache-2.0 with a different section 6, "Trademarks"). This is the same licence as OpenUSD's own `LICENSE.txt` on the `release` branch, so the old "Modified Apache-2.0 (UNVERIFIED)" row in THIRD_PARTY.md is now verified as TOST-1.0. |
| Dependencies | 14 non-optional crates (`bitflags`, `bytemuck`, `derive_more`, `half`, `logos`, `lz4_flex`, `num-traits`, `regex-lite`, `rustc-hash`, `strum`, `thiserror`, `windows-sys`, `zip`, `zmij`). |
| MSRV | `rust-version = 1.96`. The workspace is on 1.95. |

**Not adopted.** It would raise the MSRV, add a second licence text to review and ship (TOST-1.0), add 14 crates and tie the plugin to an unstable API. What M11 needs, the text layer plus a stored-zip package, is small and well specified. So the plugin (`formats/usd`, crate `fmt_usd`, MIT OR Apache-2.0) has:

- its own USDA tokenizer, parser and writer (`usda.rs`);
- composition of local arcs (`compose.rs`);
- the USDZ package (`usdz.rs`), using the workspace's existing `zip` 9.10.0 (already used by 3MF, ADR-0043);
- the scene mapping (`read.rs`, `write.rs`).

No new dependency and no Cargo.lock change beyond the new workspace members.

**USDC (binary crate files) is not read and not written.** The importer recognises the `PXR-USDC` magic in the first 8 bytes, whether in a `.usd`/`.usdc` file or as the first layer of a `.usdz`. It fails with `USD_USDC_UNSUPPORTED`, naming the file and telling the user how to convert it (`usdcat in.usdc -o out.usda`, or Blender's USD export to `.usda`). A `.usd` file with USDA text is read normally.

### Space and units

- **Export:** stage metadata `upAxis = "Y"`, `metersPerUnit = 1`, `defaultPrim` (the first root prim), `timeCodesPerSecond` from the clips' frame rate (24 if there is none), and `startTimeCode`/`endTimeCode` over all clips.
- **Import:** conversion to Y-up metres with the basis C = rot(-90° about X when `upAxis` is Z) × `metersPerUnit`, applied to every transform as C·M·C⁻¹ and to points, normals and blend-shape offsets as C. The Z-up turn is written as an exact signed permutation, so no `cos`/`sin` rounding enters the scene.
  - Reported as `USD_SPACE_CONVERTED`.
  - An unauthored `metersPerUnit` uses the USD fallback of 0.01 (centimetres) with `USD_UNITS_FALLBACK`.
  - Invalid values give `USD_UNITS_INVALID` or `USD_UP_AXIS_INVALID` warnings.
  - `orientation = "leftHanded"` meshes have their winding reversed (`USD_ORIENTATION_FLIPPED`).
- UV origin: USD `st` is bottom-left and the IR is top-left, so v = 1 - v on both sides (`USD_UV_FLIPPED`).

### Mapping

| Bonewrite IR | USD (export) | Import |
|---|---|---|
| Node | One prim per node: `Xform`, or `Mesh` when the node only places a mesh. `xformOp:translate`, `xformOp:orient` (quatf) and `xformOp:scale` with `xformOpOrder`. The first clip's node animation is written as `xformOp` `timeSamples`; node animation of later clips goes in customLayerData (`USD_NODE_ANIM_CUSTOMDATA`). Each skeleton's users (owner node and skinned meshes) are inside one `SkelRoot`: a root node when it holds them all, otherwise a wrapper prim with `customData = { bonewrite = { synthetic = true } }`. | `Xform`, `Scope`, `SkelRoot`, `Mesh`, `Skeleton` and any other typed prim become nodes. Every xformOp is read (translate, scale, rotate{X,Y,Z,XYZ,...}, orient, transform, `!invert!`, suffixes); `!resetXformStack!` re-roots (`USD_XFORM_RESET`). Lights, cameras and other types become plain nodes (`USD_PRIM_UNSUPPORTED`). |
| Skeleton | One `Skeleton` per IR skeleton, a child of its owner node, inside its own `SkelRoot`. Several skeletons give several SkelRoots; meshes and nodes not bound to a skeleton stay outside them as plain `Xform`/`Mesh` prims. `joints` are sanitised paths (below); the original names go in `jointNames`. `bindTransforms` (skeleton-space bind, `matrix4d[]`) and `restTransforms` (joint-local rest, `matrix4d[]`). Bone length, roll, role, deform and the other rig fields go in customData `bonewrite`. | `joints` order and paths give the bone hierarchy. Rest from `restTransforms`, otherwise from bind (`USD_REST_FROM_BIND`). Bind from `bindTransforms`, otherwise from rest (`USD_BIND_FROM_REST`). Bone lengths are derived from child distances (`USD_BONE_LENGTH_DERIVED`) unless customData has them. |
| Skin | `SkelBindingAPI` on the `Mesh`: `primvars:skel:jointIndices` and `primvars:skel:jointWeights` with `elementSize` = the mesh's maximum influence count, `interpolation = "vertex"`, sorted by weight (descending) and normalised; `primvars:skel:geomBindTransform`; `rel skel:skeleton`. | Joint influences per vertex, a per-mesh `skel:joints` subset order, and `geomBindTransform`. IBM = conj(inv(bind) · geomBind). `constant` interpolation becomes a rigid binding (`USD_SKIN_RIGID`). Weights not summing to 1 are kept and reported (`USD_WEIGHTS_UNNORMALIZED`). |
| Mesh | `Mesh` with `points`, `faceVertexCounts` (all 3), `faceVertexIndices`, `normals` (vertex), `primvars:st` (`texCoord2f[]`, vertex; extra UV sets `primvars:st1`...), `primvars:displayColor`/`displayOpacity` for vertex colour, `subdivisionScheme = "none"`. | Polygons are ear-clipped (`fmt_obj::tri::triangulate`, `USD_MESH_TRIANGULATED`). `faceVarying`/`uniform` primvars split vertices per distinct value (`USD_VERTICES_SPLIT`). Subdivision is not applied (`USD_SUBDIVISION_IGNORED`). |
| Submeshes and materials | One `GeomSubset` per material (`elementType = "face"`, `familyName = "materialBind"`) with `MaterialBindingAPI`. A mesh with one material binds it to the whole mesh without subsets. | GeomSubsets of family `materialBind` and direct `material:binding`. |
| Material | `Material` + `UsdPreviewSurface` (`diffuseColor`, `emissiveColor`, `metallic`, `roughness`, `opacity`, `opacityThreshold`, `normal`, `occlusion`), `UsdUVTexture` (`file`, `wrapS`/`wrapT`, `sourceColorSpace`, `scale`/`bias` for normal maps), `UsdPrimvarReader_float2` and `UsdTransform2d` for texture transforms. | The same shaders. The specular workflow becomes metallic/roughness (`USD_SPECULAR_WORKFLOW`). Other shaders are reported (`USD_SHADER_UNSUPPORTED`, `USD_MATERIAL_UNSUPPORTED`). |
| Textures | `.usda`: sibling files `<stem>_<texture name>.<ext>`, lower-cased. `.usdz`: embedded as `textures/tex_<name>.<ext>`. PNG and JPEG only; others are `USD_IMAGE_TYPE`, and images without data are `USD_IMAGE_EMPTY` / `USD_TEXTURES_DROPPED`. | Files resolved through the host (`read_file`) or from the package. Missing files give `USD_TEXTURE_MISSING`; UDIM tiles give `USD_TEXTURE_UDIM`. |
| Morph targets | `BlendShape` prims under the mesh (`offsets`, `normalOffsets`, sparse `pointIndices`), `skel:blendShapes` and `skel:blendShapeTargets`. A mesh with morphs but no skeleton gets a joint-less `Skeleton` and a `SkelRoot`, because `SkelBindingAPI` must be inside a SkelRoot (usdchecker `InvalidSkelBindingAPIApply` otherwise). | BlendShapes, dense or sparse. In-betweens (`inbetweens:*`) are dropped and reported (`USD_BLENDSHAPE_INBETWEEN`). |
| Clips | One `SkelAnimation` per clip under the skeleton: `joints`, `translations` (float3), `rotations` (quatf), `scales` (half3), `blendShapes` and `blendShapeWeights`, each as `timeSamples`. The first clip is the skeleton's `skel:animationSource`; the clip layout (name, duration, channel order) is in customLayerData `bonewrite`. Cubic or stepped keys are sampled per frame (`USD_ANIM_CUBIC_SAMPLED`, `USD_ANIM_RESAMPLED`). Time codes snap to whole frames when that reads back as the same `f32` time. Scale values a `half` cannot hold exactly give `USD_SCALE_HALF`, and the exact values are kept in customData. | Every `SkelAnimation` in the stage becomes a clip, bound or not (`USD_ANIMATION_UNBOUND` for unbound ones). `xformOp` time samples on nodes become node channels. `interpolationType = "held"` gives stepped keys. |
| Rig data USD cannot hold (constraints, attributes, selection sets, symmetry, expressions, rigid attachments, bone metadata) | Layer `customLayerData = { dictionary bonewrite = { version, rig, extensions, images, clips } }` with the ABI v3 rig JSON (`USD_RIG_IN_CUSTOMDATA`, `USD_BAG_IN_CUSTOMDATA`). | Restored when present and valid (`USD_RIG_DATA_RESTORED`), otherwise reported (`USD_RIG_DATA_DROPPED`, `USD_EXTENSION_REJECTED`). Other tools ignore it, which is allowed for customData. |

### Prim and joint names

USD prim names and joint path elements must be identifiers. Each name is sanitised the same way:

- every character outside `[A-Za-z0-9_]` becomes `_`;
- an empty name or a name starting with a digit gets a leading `_`;
- duplicates among siblings get `_1`, `_2`, ... in input order.

Prim renames are reported as `USD_NAMES_SANITIZED` and joint renames as `USD_JOINTS_SANITIZED` (Converted, Info). The original joint names are kept in the standard `jointNames` attribute and the original node names in customData, so a Bonewrite round trip restores both.

### Composition

The importer flattens the stage before mapping it. Supported:

- `subLayers`, `references` and `payload` to local USDA layers, read through the host's `read_file`, so the `read_files` capability gate applies;
- references and payloads to prims of the same layer;
- the selected variant of every `variantSet`;
- `inherits` and `specializes` naming prims of the same stage.

Opinions merge strongest first in LIVRPS order. Paths inside a referenced prim are remapped onto the referencing prim. Applied arcs are reported as `USD_COMPOSITION_FLATTENED` with their counts.

Not supported: USDC layers, remote or search-path assets, value clips (`clips`, `clipSets`), relocates and layer offsets. These are reported as `USD_COMPOSITION_UNSUPPORTED`, which names each arc and its target. A local layer that cannot be read gives `USD_COMPOSITION_UNRESOLVED`. Nothing is skipped silently.

### USDZ

Following the USDZ specification:

- the package is an uncompressed (stored) zip;
- the first entry is the root layer (`<stem>.usda`);
- every entry's data starts on a 64-byte boundary, padded through the local header's extra field;
- entry names are relative paths without `..`.

The reader checks these rules. It rejects non-zip or empty packages (`USD_USDZ_INVALID`), reads compressed entries anyway with a warning (`USD_USDZ_COMPRESSED`), and rejects a USDC first layer (`USD_USDC_UNSUPPORTED`). The writer uses fixed timestamps, so output is byte-identical for the same scene.

### glTF follow-up

The new Blender fixture `morph_cube_blender_cm.usda` puts a skinned mesh and its Skeleton below a scaled `root` Xform. glTF skins are world-space, so a glTF re-import moves that mesh to the root, bakes the placement into the root joints and turns the mesh-less Skeleton prim into a plain node. The glTF exporter did not report this, and the round-trip matrix flagged it as silent loss. The glTF writer now reports it as `GLTF_SKIN_REROOTED` (Converted, Low). No existing fixture changes.

## Validation (2026-12-25)

- **usdchecker** (usd-core 0.26.11 in a local venv, `UsdValidation` framework with 30 validators plus UsdSkel cache queries; this usd-core no longer ships `UsdUtils.ComplianceChecker`): 0 errors on all 12 sample exports (`.usda` and `.usdz` of extras_cube, morph_cube, quadruped_skeleton, rigid_parts_piston, skinned_blend4 and snake_16bone).
- **Blender 5.3 import** of our files: `skinned_blend4` gives an armature with 5 bones, a mesh with 5 vertex groups and an Armature modifier, an action over frames 1-49, and material `test_mat`. `.usdz` imports the same.
- **Blender 5.3 export, our import:** `assets/fixtures/morph_cube_blender_cm.usda` is Blender's unedited export (centimetres, Z-up) of our CC0 `morph_cube.glb`, so it may be committed. The test `blender_usd_export_imports_like_the_original` checks it against the glTF original. Blender exports of skinned_blend4 and quadruped_skeleton were also read without errors; they were used for checking only and are not committed.
- **Render:** the clips were played in Blender from our `.usda` and rendered in a local validation workspace (images not committed). The skin deforms as the glTF original does.

## Consequences

- USD is a built-in format: import `.usd`, `.usda`, `.usdz` (and `.usdc` for the clear error); export `.usda`, `.usdz`.
- No USDC, so files from tools that only write binary need a conversion step. The error message says how.
- Limits:
  - no USDC read or write;
  - blend-shape in-betweens are dropped;
  - subdivision surfaces import as the control cage;
  - point (vertex-cache) animation imports only the first sample;
  - lights, cameras and other non-geometry prims are plain nodes;
  - UDIM textures are not resolved;
  - value clips, relocates, layer offsets and non-local assets are not composed.

  All are reported.
- Round trips Bonewrite → USD → Bonewrite are lossless for every fixture in the matrix except where the source has no USD place (for example an external image without data in a `.usdz`), and those are reported.
