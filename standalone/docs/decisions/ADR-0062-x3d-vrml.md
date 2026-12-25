# ADR-0062: X3D and VRML97 import

Status: ACCEPTED (2026-12-25). The owner asked for the spec Tier 3 format "X3D/VRML import": a format plugin that reads X3D scenes in every text encoding and VRML97, with HAnim humanoids as skeletons and skins. Only import is built; see Consequences.

## Context

- X3D (ISO/IEC 19775-1) is the successor of VRML97 (ISO/IEC 14772-1). Both are scene graphs: grouping and Transform nodes, Shapes with geometry and appearance, DEF/USE instancing, ROUTEs between nodes. X3D has an XML, a ClassicVRML, a JSON and a binary encoding. VRML97 is the ClassicVRML syntax without the X3D header statements.
- HAnim (ISO/IEC 19774) is the humanoid component of X3D: a joint tree with skin weights on the joints. That is the rig content Bonewrite cares about. The rest of a scene (meshes, materials, a transform hierarchy, simple keyframe animation) maps onto the IR like COLLADA (ADR-0048).
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). Like URDF (ADR-0059), the plugin is built in and also ships as a cdylib package.

Sources (fetched 2026-12-24/25; node and field names come only from these):

- X3D 4.0 architecture, ISO/IEC 19775-1:2023: https://www.web3d.org/documents/specifications/19775-1/V4.0/Part01/components/core.html (7.2.5.5 UNIT statement), `grouping.html` (10.4.4 Transform, Switch, Group), `shape.html` (Shape, Appearance, Material, PhysicalMaterial, UnlitMaterial, TwoSidedMaterial), `rendering.html` (Coordinate, Normal, Color, ColorRGBA, IndexedTriangleSet and the other triangle sets), `geometry3D.html` (IndexedFaceSet, ElevationGrid, Box, Sphere, Cylinder, Cone, Extrusion), `texturing.html` (ImageTexture, TextureCoordinate, 18.4.10 TextureTransform `Tc' = −C × S × R × C × T × Tc`, the default texture mapping), `lighting.html`, `networking.html` (Inline), `interpolators.html` and `time.html` (PositionInterpolator, OrientationInterpolator, TimeSensor), `hanim.html` (HAnimHumanoid, HAnimJoint, HAnimSegment, HAnimSite, HAnimDisplacer, HAnimMotion; all under …/V4.0/Part01/components/).
- HAnim 2.0, ISO/IEC 19774-1:2019: https://www.web3d.org/documents/specifications/19774/V2.0/Architecture/concepts.html (default pose, joint centres, skinning) and https://www.web3d.org/documents/specifications/19774/V2.0/Architecture/ObjectInterfaces.html (4.8 joint object names, skinCoordIndex / skinCoordWeight).
- HAnim 1.0, ISO/IEC 19774:2006: https://www.web3d.org/documents/specifications/19774/V1.0/HAnim/concepts.html (joint names such as `HumanoidRoot`, `l_wrist`, `l_thumb1`, Annex A).
- XML encoding, ISO/IEC 19776-1: https://www.web3d.org/documents/specifications/19776-1/V3.3/Part01/concepts.html (4.3.5 containerField) and https://www.web3d.org/documents/specifications/19776-1/V3.3/Part01/EncodingOfNodes.html.
- ClassicVRML encoding, ISO/IEC 19776-2: https://www.web3d.org/documents/specifications/19776-2/V3.3/Part02/grammar.html.
- VRML97 grammar, ISO/IEC 14772-1 Annex A: https://www.web3d.org/documents/specifications/14772/V2.0/part1/grammar.html (whitespace incl. comma, `#` comments, hexadecimal int32).
- JSON encoding: https://www.web3d.org/x3d/stylesheets/X3dToJson.html (`@field`, `-containerField`, `#comment`).
- X3D Tooltips: https://www.web3d.org/x3d/content/X3dTooltips.html (Inline content keeps its own UNIT statements; HAnim DEF naming).
- VRM 1.0 humanoid bones (target of `standard_map["humanoid"]`): https://github.com/vrm-c/vrm-specification/blob/master/specification/VRMC_vrm-1.0/humanoid.md.

## Decision

### Library: in-house tree on `quick-xml`, own ClassicVRML tokenizer

No X3D crate was adopted. The plugin (`formats/x3d`, crate `fmt_x3d`, plugin id `bonewrite.x3d`, MIT OR Apache-2.0) reads:

| Encoding | Extensions | Reader |
|---|---|---|
| XML, X3D 3.0-4.0 | `.x3d` | `quick-xml` 0.41.0 (`default-features = false`, already used by COLLADA and URDF), events into a bounded tree (`tree.rs`). Only the predefined entities and character references; a DOCTYPE never expands anything |
| ClassicVRML, X3D 3.x/4.0 | `.x3dv` | own tokenizer and parser (`classic.rs`) |
| VRML97 (VRML 2.0) | `.wrl` | the same parser; field types are inferred from the value tokens, so the parser needs no node tables |
| JSON | `.x3dj` | `serde_json` through a visitor that keeps object members in document order (`serde_json::Map` sorts keys, which would put a `USE` before its `DEF`) |
| gzip of the above | `.x3dz`, `.x3dvz`, `.wrz` (or any gzip head) | `flate2` 1.1.11 (`default-features = false`, `rust_backend`; already locked through zip and png). Inflated size capped at 1 GiB |
| Binary (Fast Infoset) | `.x3db` | recognised by its magic, rejected with `X3D_BINARY_UNSUPPORTED` |
| VRML 1.0 | `.wrl` | recognised by `#VRML V1.0`, rejected with `X3D_VRML1_UNSUPPORTED` |

All encodings produce one arena of elements in document order (`tree.rs`): node type, raw field values (parsed by type when read), and node children with the field they fill (`containerField` in XML, the field name in the text encodings and JSON). `USE` resolves to the latest `DEF` seen so far, so instances share one element. Caps: 2 000 000 elements, depth 256, 256 fields per element. PROTO / EXTERNPROTO bodies and Script bodies are skipped, so their DEF names never leak into the scene. The modules are `tree.rs`, `classic.rs`, `geom.rs` (polygon sets, triangulation, normals, UVs), `prim.rs` (primitives), `hanim.rs` (names) and `read.rs` (scene → IR).

### Space and units

- X3D and VRML are Y-up, right-handed, metres, which is the IR's space: no axis conversion. Metadata: `format` = `x3d` or `vrml`, `source_up_axis` `y`, `source_right_handed` true, `source_unit_scale_meters` = the UNIT length factor.
- `UNIT length` other than 1: a root node "X3D" scales the scene by the factor, so the IR is in metres, as with COLLADA's `<unit>` (`X3D_UNIT_CONVERTED`). An Inline keeps its own UNIT statements (Tooltips); its wrapper node scales by child factor / parent factor.
- `UNIT angle` scales every angle that is read: rotations, creaseAngle, TextureTransform rotation, interpolator rotations (`X3D_UNIT_ANGLE`). `mass` and `force` units are reported (`X3D_UNIT_IGNORED`): nothing physical is imported.

### Import options

The importer has no options; its schema is an empty object, and unknown keys are rejected (`X3D_OPTIONS_INVALID`).

### Scene mapping

| X3D / VRML | IR |
|---|---|
| Transform, CADPart (translation, rotation, scale, scaleOrientation, center) | node with the TRS of `T·C·R·SR·S·−SR·−C`. A non-uniform scale with scaleOrientation is a shear: the nearest TRS is used (`X3D_SHEAR_APPROXIMATED`) |
| Group, StaticGroup, CADAssembly, CADLayer, Anchor, Billboard, Collision, Layer, LayerSet | identity node; lost behaviour is reported (`X3D_GROUP_BEHAVIOUR`) |
| Switch | only the active `whichChoice` (`X3D_SWITCH_CHOICE`) |
| LOD | only the first (most detailed) level (`X3D_LOD_FIRST_LEVEL`) |
| Shape | a node with the mesh. Meshes are cached per (document, geometry, appearance), so DEF/USE of a Shape or geometry shares one IR mesh between nodes |
| Inline | the file is read through the host's `read_file` (sibling files only: the host grants reads below the imported file's folder), recursion-limited to 8 levels, cycles stopped (`X3D_INLINE_READ`, `X3D_INLINE_UNRESOLVED`, `X3D_INLINE_CYCLE`, `X3D_INLINE_DEPTH`, `X3D_INLINE_DISABLED` for `load FALSE`) |
| Viewpoint, NavigationInfo, Background, Fog, lights, sounds, sensors, WorldInfo, Metadata | not converted, reported by kind (`X3D_NODE_IGNORED`) |
| PROTO / EXTERNPROTO and their instances, Script | not run (`X3D_PROTO_UNSUPPORTED`, `X3D_SCRIPT_UNSUPPORTED`) |
| HAnimJoint / HAnimSegment outside a humanoid | Transform / Group (`X3D_HANIM_OUTSIDE_HUMANOID`) |

### Geometry

| Node | Handling |
|---|---|
| IndexedFaceSet | all fields: coordIndex, normal/texCoord/color with their own index lists or the coordIndex, normalPerVertex, colorPerVertex, ccw, convex (non-convex polygons are ear-clipped; failures fan, `X3D_POLYGON_FANNED`), solid, creaseAngle |
| IndexedTriangleSet, TriangleSet, IndexedTriangleStripSet, TriangleStripSet, IndexedTriangleFanSet, TriangleFanSet, IndexedQuadSet, QuadSet | per the rendering / CAD geometry components (odd strip triangles swap their winding) |
| ElevationGrid | grid points `(i·xSpacing, height, j·zSpacing)`, per-vertex or per-cell colours and normals, default grid UVs |
| Box, Sphere, Cylinder, Cone | tessellated deterministically about +Y, 32 segments around and 16 sphere bands, with the specification's texture mapping (sides start at −Z, counter-clockwise from above). `top`, `bottom`, `side` are honoured (`X3D_PRIMITIVE_TESSELLATED`) |
| Extrusion, Text, point and line sets, 2D geometry, NURBS, GeoElevationGrid | not converted (`X3D_GEOMETRY_UNSUPPORTED`) |

Normals are taken from the file or generated by the creaseAngle rule (`X3D_NORMALS_GENERATED`). A textured shape without texture coordinates gets the default bounding-box mapping (`X3D_TEXCOORD_GENERATED`). Bad indices and degenerate faces are dropped and counted (`X3D_GEOMETRY_INVALID`, `X3D_GEOMETRY_DEGENERATE`). IR V = 1 − T.

### Materials and textures

- Material (Phong) → base colour = diffuseColor, alpha = 1 − transparency, roughness = 1 − shininess, metallic 0 (`X3D_MATERIAL_PHONG`). PhysicalMaterial (X3D 4) maps directly. UnlitMaterial: emissiveColor → base colour (`X3D_MATERIAL_UNLIT`). TwoSidedMaterial: the front side only (`X3D_MATERIAL_TWO_SIDED`). A Shape without a material is white (`X3D_MATERIAL_DEFAULT`).
- `double_sided` = not `solid`. Alpha mode follows `alphaMode` (X3D 4), else BLEND when alpha < 1 or the texture has alpha (PNG colour type / tRNS, JPEG component count).
- ImageTexture: the first `url` that the host can read, as an embedded image (PNG, JPEG, GIF, BMP, WebP, KTX2 by extension). Missing files are reported (`X3D_TEXTURE_UNRESOLVED`), never replaced by a placeholder. Other textures (PixelTexture, MovieTexture, MultiTexture, 3D textures) are reported (`X3D_TEXTURE_UNSUPPORTED`, `X3D_MULTITEXTURE`). TextureProperties is dropped (`X3D_TEXTURE_PROPERTIES_DROPPED`).
- Before X3D 4 an RGB(A) texture replaces the diffuse colour, so the base colour factor becomes white (`X3D_TEXTURE_REPLACES_DIFFUSE`); in X3D 4 the texture modulates it. Color / ColorRGBA become vertex colours over a white base (`X3D_COLOR_REPLACES_DIFFUSE`).
- TextureTransform is baked into the UVs with the formula of 18.4.10 (`X3D_TEXTURE_TRANSFORM_BAKED`).

### HAnim

- HAnimHumanoid → one skeleton, plus a node with the humanoid's own transform that carries it. The skeleton roots are its `skeleton` joints (X3D 3.0 files: joints among `children`; otherwise the `joints` list members no other listed joint contains). Joints are read depth-first; a reused joint is skipped (`X3D_HANIM_JOINT_REUSED`).
- Bind pose = the HAnim default pose, where every joint transform is identity: bone frame = T(center), `bind_local` = T(c − c_parent), inverse bind matrix = T(−c). Rest pose = the file's joint transforms: `rest_local` = inv(JW_parent · T(c_parent)) · JW · T(c). So the imported rig shows the file's pose, and resetting to bind gives the default pose.
- Bone name = the joint's `name` (the DEF if empty; duplicates renamed, `X3D_HANIM_NAME_DUPLICATE`). Side from the `l_` / `r_` prefix. Length = distance to the first child joint centre, else half the parent's (or 0.1 m). `llimit`, `ulimit`, `limitOrientation`, `stiffness`, the joint's DEF and centre, and its sites go into the bone extension `x3d:hanim` (`X3D_HANIM_LIMITS_KEPT`).
- `skinCoordIndex` / `skinCoordWeight` of every joint → influences on the humanoid's skin shapes that use its `skinCoord` (`X3D_HANIM_WEIGHTS_INVALID` for length mismatches). Unweighted skin points keep 0 influences and stay in humanoid space (`X3D_HANIM_UNWEIGHTED`); sums ≠ 1 are reported and normalised by the skinning (`X3D_HANIM_WEIGHTS_RENORMALIZED`). A skin shape with other coordinates is not skinned (`X3D_HANIM_SKIN_UNBOUND`).
- HAnimSegment and HAnimSite geometry: a mesh at the default pose bound 100 % to its joint plus a `rig.rigid` attachment (`X3D_HANIM_SEGMENT_RIGID`).
- Not converted: `skinBindingCoords` / `skinBindingNormals`, `jointBinding*`, HAnimMotion (`X3D_HANIM_BINDING_IGNORED`), HAnimDisplacer morphs (`X3D_HANIM_DISPLACER_DROPPED`), humanoid viewpoints.

`standard_map["humanoid"]` is set only where an HAnim joint is the same anatomical joint as a VRM 1.0 humanoid bone (`hanim.rs`; `l_`/`r_` give the `left`/`right` prefix):

| HAnim 2.0 (19774-1 4.8) | HAnim 1.0 (19774 Annex A) | VRM 1.0 |
|---|---|---|
| `humanoid_root` | `HumanoidRoot` | `hips` |
| `vl5` | `vl5` | `spine` |
| `vc7` | `vc7` | `neck` |
| `skullbase` | `skullbase` | `head` |
| `temporomandibular` | - | `jaw` |
| `*_eyeball_joint` | - | `*Eye` |
| `*_sternoclavicular` | `*_sternoclavicular` | `*Shoulder` |
| `*_shoulder`, `*_elbow` | same | `*UpperArm`, `*LowerArm` |
| `*_radiocarpal` | `*_wrist` | `*Hand` |
| `*_hip`, `*_knee` | same | `*UpperLeg`, `*LowerLeg` |
| `*_talocrural` | `*_ankle` | `*Foot` |
| `*_metatarsophalangeal_2` | `*_metatarsal` | `*Toes` |
| `*_carpometacarpal_1`, `*_metacarpophalangeal_1`, `*_carpal_interphalangeal_1` | `*_thumb1..3` | `*ThumbMetacarpal`, `*ThumbProximal`, `*ThumbDistal` |
| `*_metacarpophalangeal_N`, `*_carpal_proximal_interphalangeal_N`, `*_carpal_distal_interphalangeal_N` (N = 2..5) | `*_index1..3`, `*_middle1..3`, `*_ring1..3`, `*_pinky1..3` | `*Index…`, `*Middle…`, `*Ring…`, `*Little…` Proximal / Intermediate / Distal |

Unmapped on purpose: VRM `chest` / `upperChest` (no single HAnim vertebra is that bone), the other vertebrae, `sacroiliac`, `carpometacarpal_2..5` (no VRM bone) and every joint without a VRM counterpart.

### Animation

- A ROUTE chain TimeSensor.fraction_changed → PositionInterpolator / OrientationInterpolator.set_fraction, then value_changed → a Transform's or HAnimJoint's translation / rotation / scale becomes a channel. One clip per TimeSensor, named after its DEF; key times = key × cycleInterval, linear (`X3D_ANIMATION_CONVERTED`). Loop and start/stop times are not kept. Repeated keys (a jump) are spaced 0.1 ms apart, because IR key times increase strictly (`X3D_INTERPOLATOR_KEYS_NUDGED`).
- Joint channels: translation = t + (c − c_parent), rotation = R (with an identity scaleOrientation or a uniform scale), scale with an identity scaleOrientation. Transform channels: translation includes the centre offset; rotation or scale of a Transform with a non-zero centre moves its origin, so it is not converted (`X3D_ROUTE_UNSUPPORTED`).
- Every other ROUTE (sensors, scripts, events) is listed in `X3D_ROUTE_IGNORED`; broken interpolators in `X3D_INTERPOLATOR_INVALID`.

### Sniffing

`sniff_bytes` is 512. A gzip head is inflated as far as it goes. Confidence 100 for an `<X3D` root (after the XML declaration, comments and DOCTYPE), `#X3D V`, `#VRML V2.0` and `{"X3D"`; 90 for the binary magic and 60 for `#VRML V1.0`, so those are claimed and the import says why they fail.

### Report codes

`X3D_ANIMATION_CONVERTED`, `X3D_ATTRIB_DROPPED`, `X3D_BINARY_UNSUPPORTED`, `X3D_COLOR_REPLACES_DIFFUSE`, `X3D_ENCODING`, `X3D_FIELD_INVALID`, `X3D_GEOMETRY_DEGENERATE`, `X3D_GEOMETRY_EMPTY`, `X3D_GEOMETRY_INVALID`, `X3D_GEOMETRY_UNSUPPORTED`, `X3D_GROUP_BEHAVIOUR`, `X3D_GZIP_INVALID`, `X3D_HANIM_BINDING_IGNORED`, `X3D_HANIM_DISPLACER_DROPPED`, `X3D_HANIM_JOINT_REUSED`, `X3D_HANIM_LIMITS_KEPT`, `X3D_HANIM_NAME_DUPLICATE`, `X3D_HANIM_OUTSIDE_HUMANOID`, `X3D_HANIM_SEGMENT_RIGID`, `X3D_HANIM_SITE`, `X3D_HANIM_SKELETON`, `X3D_HANIM_SKIN_UNBOUND`, `X3D_HANIM_TOO_MANY_JOINTS`, `X3D_HANIM_UNWEIGHTED`, `X3D_HANIM_WEIGHTS_INVALID`, `X3D_HANIM_WEIGHTS_RENORMALIZED`, `X3D_INLINE_CYCLE`, `X3D_INLINE_DEPTH`, `X3D_INLINE_DISABLED`, `X3D_INLINE_INVALID`, `X3D_INLINE_READ`, `X3D_INLINE_UNRESOLVED`, `X3D_INTERPOLATOR_INVALID`, `X3D_INTERPOLATOR_KEYS_NUDGED`, `X3D_LOD_FIRST_LEVEL`, `X3D_MATERIAL_DEFAULT`, `X3D_MATERIAL_PHONG`, `X3D_MATERIAL_TWO_SIDED`, `X3D_MATERIAL_UNLIT`, `X3D_MATERIAL_UNSUPPORTED`, `X3D_MULTITEXTURE`, `X3D_NODE_IGNORED`, `X3D_NODE_MISPLACED`, `X3D_NODE_UNKNOWN`, `X3D_NORMALS_GENERATED`, `X3D_NOT_UTF8`, `X3D_OPTIONS_INVALID`, `X3D_PARSE_ERROR`, `X3D_POLYGON_FANNED`, `X3D_PRIMITIVE_TESSELLATED`, `X3D_PROTO_UNSUPPORTED`, `X3D_ROUTE_IGNORED`, `X3D_ROUTE_UNSUPPORTED`, `X3D_SCRIPT_UNSUPPORTED`, `X3D_SHADER_DROPPED`, `X3D_SHEAR_APPROXIMATED`, `X3D_STATEMENT_SKIPPED`, `X3D_SWITCH_CHOICE`, `X3D_TEXCOORD_GENERATED`, `X3D_TEXCOORD_UNSUPPORTED`, `X3D_TEXTURE_MAPPING`, `X3D_TEXTURE_PROPERTIES_DROPPED`, `X3D_TEXTURE_REPLACES_DIFFUSE`, `X3D_TEXTURE_TRANSFORM_BAKED`, `X3D_TEXTURE_UNRESOLVED`, `X3D_TEXTURE_UNSUPPORTED`, `X3D_UNIT_ANGLE`, `X3D_UNIT_CONVERTED`, `X3D_UNIT_IGNORED`, `X3D_UNIT_INVALID`, `X3D_USE_UNRESOLVED`, `X3D_VRML1_UNSUPPORTED`. Identical messages are merged with a count.

### Fixtures

`crates/conformance/tests/samples/x3d/`, hand-written, CC0:

- `textured_instances.x3d` (X3D 3.3 XML): an IndexedFaceSet cube with per-face UVs, `checker.png` and a TextureTransform, instanced with DEF/USE under two Transforms; a non-convex transparent polygon; an Inline of `tetra.x3dv`; a TimeSensor → OrientationInterpolator ROUTE; a viewpoint and a light.
- `hanim_figure.x3d` (X3D 4.0 XML, HAnim 2.0): 7 joints, skin weights on a 12-point skin, two segments (Box, Sphere), a site, limits, joint animation.
- `primitives.wrl` (VRML97): Box, Sphere, open Cylinder, Cone, ElevationGrid with per-cell colours, Switch, USE, a PROTO, a PositionInterpolator ROUTE and an unconvertible ROUTE.
- `tetra.x3dv` (ClassicVRML 3.3): `UNIT length centimetre 0.01`, IndexedTriangleSet with flat normals, IndexedTriangleFanSet.
- `checker.png`: an 8×8 RGB checker.

## Validation (2026-12-25)

- **x3d.py** (Web3D's X3D Python package 4.0.65.8, from PyPI): `validate_x3d.py` rebuilds every element of the two XML fixtures as x3d.py node objects, so x3d.py checks node types, field names, field types, value ranges and containerField placement, and the script checks ROUTE endpoints. Both pass (24 and 41 nodes). Negative controls (transparency 2, a misspelt field, a Material in the wrong field) are rejected. x3d.py flagged the first HAnim fixture's DEF names (they must start with the humanoid's name); the fixture was fixed. x3d.py's own ClassicVRML and JSON writers were not usable as a cross-check: its JSON output is not valid JSON, and its ClassicVRML output writes a `#VRML V4.0` header and puts HAnim `skin` / `skeleton` nodes into `children`.
- **Blender 5.3** has no `bpy.ops.import_scene.x3d` any more (X3D left the bundled add-ons in 4.2). The official "Web3D X3D/VRML2 format" extension 2.5.2 (`web3d_x3d_vrml2_format`, GPL-3.0-or-later, from extensions.blender.org) was installed into a throwaway profile (`BLENDER_USER_RESOURCES`), and `blender_x3d_dump.py` / `collect_blender.py` wrote `blender_reference.json`. The unit test `matches_blender_reference` compares every mesh with exact geometry: distinct points, triangles, number of instances and world positions (Blender Z-up = (x, −z, y)) agree for the cube and its two instances, the non-convex polygon, the HAnim skin, both tetra meshes, the shared VRML Box, the ElevationGrid and the IndexedFaceSet. Where they differ, Blender is the limited side: it fails on `primitives.wrl`'s per-cell ElevationGrid colours (it writes RGB into an RGBA array; the comparison used a copy without that `color` field), ignores UNIT statements, imports both Switch choices, does not read the Inline `.x3dv`, has no HAnim (segments are duplicated through the `joints` / `segments` USE lists), and tessellates primitives with 16 segments instead of 32.
- **Bonewrite's own checks**: 27 unit tests: tokenizer, XML / JSON trees, polygon sets and winding, TextureTransform order, primitives, the HAnim name map, then host-level imports of every fixture: DEF/USE sharing, texture bytes, UNIT and angle units, Inline, gzip equal to the plain file for `.x3dz`, `.wrz` and `.x3dvz`, JSON with PhysicalMaterial, rejections of binary / VRML 1.0 / malformed XML / options, an Inline cycle and missing files. The HAnim skin is deformed with `bw_rig_engine` at the rest pose (the shin follows the knee rotation, c + Rx(0.3)(v − c)) and at the bind pose (the file's points). Truncated prefixes and 60 random corruptions per fixture and per gzip form never panic. Imports are deterministic, and the dynamically loaded cdylib gives the same scene and report as the built-in.
- **Conformance:** the suite passes on the cdylib package, with goldens for the four fixtures. Round-trip checks are skipped because there is no exporter.

## Consequences

- X3D (XML, ClassicVRML, JSON, gzip) and VRML97 are a built-in, import-only format.
- Not done, and why:
  - **No export.** The owner's request is import; an X3D writer (with HAnim output) would be a separate decision.
  - **No binary encoding** (`.x3db`, Fast Infoset with X3D-specific algorithms) and no VRML 1.0. Both are reported with the conversion route.
  - **No PROTO expansion and no Script execution**: that is a run-time, not a file format. Instances are reported.
  - No Extrusion, Text, NURBS, point / line sets or 2D geometry; no PixelTexture / MovieTexture / MultiTexture; no lights, cameras, sensors or sound. All are reported.
  - HAnim: no skinBindingCoords / jointBinding* (the default pose is the bind pose), no HAnimMotion, no displacers. Reported.
  - Only TimeSensor-driven Position / Orientation interpolators on Transforms and joints become clips; loop and start/stop times are lost.
  - Inline and texture files must be at or below the imported file's folder (host read rule), and network URLs are never fetched.
