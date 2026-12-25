# ADR-0059: URDF and SDFormat import and export

Status: ACCEPTED (2026-12-25). The owner asked for M11 "URDF/SDF": a format plugin that imports URDF and SDFormat robot descriptions and exports URDF and SDF, with links as bones, joints as constraints and visuals as rigidly bound meshes.

## Context

- The capability matrix listed URDF / SDF as Tier 3 ("later", "sidecar"). Robot descriptions are kinematic trees: links with rigid geometry, joints with an origin, an axis and limits. That fits the IR skeleton, the rig constraints (hinge, slider, fixed, ball, driver) and rigid skin bindings.
- Plugins are Rust cdylibs behind the C ABI v3 (ADR-0053). Like USD (ADR-0058) the plugin is built in and also ships as a cdylib package.

Sources (fetched 2026-12-25):

- URDF XML reference: http://wiki.ros.org/urdf/XML. The wiki was behind a bot challenge for automated fetches, so element and attribute names were checked against the schema and the reference parser of the same project:
  - XSD: https://raw.githubusercontent.com/ros/urdfdom/master/xsd/urdf.xsd
  - joint parser (defaults, `<limit>` rules, `<mimic>`, `<safety_controller>`, `<calibration>`): https://raw.githubusercontent.com/ros/urdfdom/master/urdf_parser/src/joint.cpp
- SDFormat specification: http://sdformat.org/spec. The element descriptions are the spec's source files:
  - 1.9: https://raw.githubusercontent.com/gazebosim/sdformat/sdf14/sdf/1.9/root.sdf, `world.sdf`, `model.sdf`, `link.sdf`, `joint.sdf`, `frame.sdf`, `pose.sdf`, `visual.sdf`, `geometry.sdf`, `material.sdf`, `mesh_shape.sdf`, `capsule_shape.sdf`, `cylinder_shape.sdf` (same folder)
  - 1.6: https://raw.githubusercontent.com/gazebosim/sdformat/sdf14/sdf/1.6/joint.sdf and `pose.sdf` (`<pose frame>`, `<use_parent_model_frame>`)

## Decision

### Library: in-house element tree on `quick-xml`

No URDF or SDF crate was adopted. The plugin (`formats/urdf`, crate `fmt_urdf`, plugin id `bonewrite.urdf`, MIT OR Apache-2.0) parses with `quick-xml` 0.41.0 (`default-features = false`), which the COLLADA adapter already uses, so there is no new dependency and no THIRD_PARTY change. `xml.rs` builds a bounded element tree (2 000 000 elements, depth 256, 64 attributes per element). Qualified names are kept, so a `xacro:` element is detected and other elements can be written back verbatim. Modules: `urdf.rs` and `sdf.rs` (parsers onto one model), `model.rs` (poses and the axis conversion), `prim.rs` (tessellation), `capture.rs` (mesh files), `read.rs` (model → IR), `write.rs` (IR → URDF/SDF).

### Space and frames

- Robot frames are Z-up (REP-103). The IR is Y-up. Every transform is conjugated with C: (x, y, z) → (x, z, −y), so `to_canon(M) = C·M·C⁻¹` (`bw_math::zup_to_yup()`).
- URDF `rpy` is fixed-axis X, then Y, then Z (R = Rz·Ry·Rx). A missing `<origin>`, `xyz` or `rpy` is zero. A missing `<axis>` is `1 0 0`. A non-unit axis is normalised (`URDF_AXIS_NORMALIZED`), and a zero axis is an error (`URDF_AXIS_INVALID`).
- URDF: a link's bone rest-local transform is its parent joint's `<origin>`. A root link sits at the identity.
- SDF: link `<pose>` and joint `<pose>` are resolved through `@relative_to` (1.7+), `<frame>` elements, `__model__`, and the 1.6 `<pose frame>` / `<use_parent_model_frame>` rules. A bone's frame is its parent joint's frame (the joint pose in the child link frame), so the axis and limits keep their meaning. An SDF root bone is placed at the link's model-frame pose.
- Units are metres, the IR unit, so nothing is scaled.

### Import mapping

| URDF / SDF | IR |
|---|---|
| `<robot>` / `<model>` | one skeleton plus a root node named after it. A `.world` imports every model; the rest of the world is reported (`SDF_WORLD_ELEMENTS_DROPPED`) |
| `<link>` | bone, in depth-first tree order. Role Root for the root, Hinge for revolute and continuous joints, Piston for prismatic joints. Length is the distance to the first child (minimum 1 mm), otherwise 0.05 |
| `revolute` / `continuous` | `hinge`, axis in bone space = C·axis. Revolute limits go to `limits`. Continuous is unlimited. A limit with `lower ≤ −1e16` and `upper ≥ 1e16` is unlimited |
| `prismatic` | `slider`, axis in the parent frame = C·R(origin)·axis, with limits |
| `fixed` | `fixed` |
| SDF `ball` | `ball` |
| `floating`, `planar`, SDF `universal`, `revolute2`, `screw`, `gearbox` | no constraint. The joint is kept in the bone extension `urdf:joint` and written back (`URDF_JOINT_UNMAPPED`) |
| `<mimic>` | `driver`, when both joints map to a principal-axis hinge or slider: ratio = s_o·s_s·multiplier, offset = s_o·offset. Otherwise kept in `urdf:joint` (`URDF_MIMIC_KEPT`) |
| `effort`, `velocity`, `damping`, `friction` | constraint properties `urdf:effort`, `urdf:velocity`, `urdf:damping`, `urdf:friction` |
| `<calibration>`, `<safety_controller>`, other SDF joint data | `urdf:joint` (`name`, `type`, `parent_world`, `calibration`, `safety_controller`, `sdf`) |
| `<visual>` | one mesh at the link's rest pose, 100 % weight to the link bone, plus a `rig.rigid` attachment. No weight painting |
| `box`, `cylinder`, `sphere`, SDF `capsule`, `ellipsoid`, `plane` | tessellated deterministically (32 slices, 16 stacks; normals, UVs). The visual record keeps the shape and an FNV-1a hash of the generated vertices |
| `<mesh filename>` | STL, OBJ or COLLADA read with the built-in importers through the host's `read_file` (`capture.rs`). `scale` applies. STL and OBJ are taken as link-frame Z-up metres (`URDF_MESH_FRAME`). COLLADA is already converted by its importer |
| `<material>` (colour, texture) | IR material: `base_color` = rgba / SDF `<diffuse>`, plus a base-colour texture when the image is found |
| `<collision>` | bone extension `urdf:collisions` (`URDF_COLLISIONS_KEPT`) |
| `<inertial>` | bone extension `urdf:inertial` (`URDF_INERTIALS_KEPT`) |
| other robot-level elements (`<transmission>`, `<gazebo>`, …) | scene extension `urdf:extra_xml`, verbatim (`URDF_ELEMENTS_KEPT`) |
| SDF world-attached joint | `urdf:joint.parent_world = true`. The constraint is kept on the root bone |

Mesh files: `package://NAME/rest` and `model://NAME/rest` are tried below each `package_paths` entry (import option, relative to the file), then below the file's folder and each of its ancestors (`<dir>/NAME/rest`). Relative paths resolve against the file, and `file://` is used as given. The host grants an importer reads only at or below the imported file's folder, so candidates outside it are not tried; the message lists them. A file that is not found gives `URDF_MESH_UNRESOLVED` (Dropped) and **no placeholder** mesh. `http(s)://` URIs are not fetched. Xacro (`xacro:` elements or namespace) is rejected with `URDF_XACRO_UNSUPPORTED` and `RIG_ERR_UNSUPPORTED`; run `xacro` first.

### Export mapping

- The format follows the output extension: `.urdf`, or `.sdf` written as **SDFormat 1.9**. Capsule and ellipsoid need 1.8 or later; 1.9 is the newest version listed for import. The conformance round trip uses `.urdf`.
- One `<link>` per bone, named after the bone (made unique, `URDF_NAME_UNIQUIFIED`). URDF needs exactly one root, so several roots or several skeletons get a synthetic `base_link` (`URDF_ROOTS_JOINED`). A single URDF root's placement is dropped (`URDF_ROOT_PLACEMENT_DROPPED`). SDF writes each link `<pose>` in the model frame and each joint with an identity pose. A root with a constraint becomes a joint to `world`.
- Joints come from the IR constraints:
  - `hinge` → `revolute` if it has limits or was revolute, else `continuous`;
  - `slider` → `prismatic`;
  - `fixed` → `fixed`;
  - `ball` → SDF `ball` or URDF `floating` (`URDF_BALL_AS_FLOATING`);
  - other kinds → `floating` (`URDF_JOINT_APPROXIMATED`);
  - an unmapped type kept in `urdf:joint` → the same type again;
  - a bone without a constraint → `fixed` (`URDF_JOINT_DEFAULTED_FIXED`).

  An unlimited revolute or prismatic joint gets limits of ±1e16 (`URDF_LIMIT_UNBOUNDED`), and missing effort or velocity is 0 (`URDF_LIMIT_DEFAULTED`). A `driver` becomes `<mimic>` in URDF; SDF has none (`URDF_DRIVER_DROPPED`).
- Visuals (decision: **primitives when untouched, otherwise sibling OBJ files**). Meshes are grouped by (instance, link, material). A group is written back as its primitive only if it is the whole mesh, its name and vertex hash match the visual record, and the bind pose is the rest pose. Anything else is written as `<robot>_<visual>.obj` next to the main file, in link-frame Z-up metres (`URDF_VISUALS_AS_OBJ`, `URDF_PRIMITIVE_AS_MESH`). Base-colour images are written as `<robot>_<image>.<ext>` (`URDF_IMAGES_WRITTEN`). The `mesh_uri_prefix` export option (for example `package://my_robot/meshes/`) is prepended to those file names. Sibling files are named after the robot, not the output file, so the main file's bytes do not depend on its own name. The host cannot create directories, so everything goes beside the main file.
- A non-rigid skin is written by giving each triangle to the bone with the most summed weight (`URDF_SKINNING_DROPPED`, Dropped/High). Animation clips (`URDF_ANIMATION_DROPPED`), morph targets (`URDF_MORPHS_DROPPED`) and PBR fields beyond colour and texture (`URDF_MATERIAL_PBR_DROPPED`) are dropped and reported.
- Collisions, inertials, joint extras and `urdf:extra_xml` are written back from the extensions. SDF cannot hold URDF robot-level XML (`URDF_EXTRA_XML_DROPPED`) or some URDF joint data (`URDF_JOINT_DATA_DROPPED`). SDF materials are inline, so the material names change (`URDF_SDF_MATERIALS_INLINE`). Elements need names in SDF (`URDF_SDF_NAMES_ADDED`).
- `validate` reports the plan for a default target. `export` reports only the entries the plan did not already give.

### Report codes

- Import, URDF parser: `URDF_XML_INVALID`, `URDF_NOT_ROBOT`, `URDF_XACRO_UNSUPPORTED`, `URDF_LINK_INVALID`, `URDF_JOINT_INVALID`, `URDF_JOINT_TYPE_UNKNOWN`, `URDF_AXIS_INVALID`, `URDF_AXIS_NORMALIZED`, `URDF_LIMIT_MISSING`, `URDF_MIMIC_INVALID`, `URDF_MATERIAL_INVALID`, `URDF_GEOMETRY_MISSING`, `URDF_GEOMETRY_UNSUPPORTED`, `URDF_VALUE_INVALID`, `URDF_ELEMENT_IGNORED`, `URDF_ELEMENTS_KEPT`.
- Import, SDF parser: `SDF_NOT_SDF`, `SDF_NO_MODEL`, `SDF_VERSION`, `SDF_INCLUDE_UNSUPPORTED`, `SDF_NESTED_MODEL_UNSUPPORTED`, `SDF_WORLD_ELEMENTS_DROPPED`, `SDF_FRAME_UNKNOWN`, `SDF_FRAME_CYCLE`, `SDF_POSE_FRAME_ATTRIBUTE`, `SDF_RELATIVE_TO_EARLY`, `SDF_JOINT_INVALID`, `SDF_NAME_INVALID`, `SDF_GEOMETRY_MISSING`, `SDF_GEOMETRY_UNSUPPORTED`, `SDF_SUBMESH_IGNORED`, `SDF_MATERIAL_SCRIPT_IGNORED`, `SDF_MATERIAL_PARTS_IGNORED`, `SDF_VALUE_INVALID`, `SDF_ELEMENT_IGNORED`.
- Import, mapping: `URDF_READ`, `URDF_AXES_CONVERTED`, `URDF_VISUALS_RIGID`, `URDF_COLLISIONS_KEPT`, `URDF_INERTIALS_KEPT`, `URDF_JOINT_UNMAPPED`, `URDF_MIMIC_KEPT`, `URDF_LIMIT_INVALID`, `URDF_MULTIPLE_ROOTS`, `URDF_KINEMATIC_LOOP`, `URDF_LINK_MULTIPLE_PARENTS`, `URDF_NAME_UNIQUIFIED`, `URDF_MATERIAL_UNKNOWN`, `URDF_MATERIAL_REDEFINED`, `URDF_VISUAL_EMPTY`, `URDF_OPTIONS_INVALID`.
- Import, mesh files: `URDF_MESH_UNRESOLVED`, `URDF_MESH_UNREADABLE`, `URDF_MESH_FORMAT_UNSUPPORTED`, `URDF_MESH_FRAME`, `URDF_MESH_MATERIALS_OVERRIDDEN`, `URDF_MESH_RIG_DROPPED`, `URDF_MESH_ATTRIBUTES_DROPPED`, `URDF_TEXTURE_UNRESOLVED`. The sub-importer's own entries are forwarded with a `file:` prefix, except its unit and axis assumptions, which `URDF_MESH_FRAME` replaces.
- Export: the codes above in "Export mapping", plus `URDF_NO_SKELETON`, `URDF_SCALE_DROPPED`, `URDF_BONES_REORDERED`, `URDF_BONE_FIELDS_DERIVED`, `URDF_BONE_DATA_DROPPED`, `URDF_BONE_EXTENSIONS_DROPPED`, `URDF_CONSTRAINT_DROPPED`, `URDF_CONSTRAINT_EXTRA`, `URDF_CONSTRAINT_STATE_DROPPED`, `URDF_CONSTRAINT_PROPERTIES_DROPPED`, `URDF_CONSTRAINTS_REBUILT`, `URDF_RIG_DATA_DROPPED`, `URDF_ROOT_JOINT_DROPPED`, `URDF_ROOT_JOINT_TO_WORLD`, `URDF_SPRING_DROPPED`, `URDF_SDF_JOINT_DATA_DROPPED`, `URDF_DRIVER_CLAMP_DROPPED`, `URDF_TEXTURES_DROPPED`, `URDF_TEXTURE_SAMPLER_DROPPED`, `URDF_IMAGES_DROPPED`, `URDF_BIND_POSE_DROPPED`, `URDF_MESH_UNBOUND`, `URDF_RIGID_ISLANDS_MERGED`, `URDF_MESH_SPLIT`, `URDF_MESH_EMPTY`, `URDF_VERTICES_REORDERED`, `URDF_BINDING_REBUILT`, `URDF_MESHES_REORDERED`, `URDF_ATTRIBUTES_DROPPED`, `URDF_NODES_FLATTENED`, `URDF_EXTENSIONS_DROPPED`, `URDF_COLLISION_DROPPED`, `URDF_COLLISION_MESH_URI_KEPT`, `URDF_OPTIONS_INVALID`.

### Fixtures

Hand-made, CC0 1.0, primitives only: `assets/fixtures/arm_2link.urdf` (base, two revolute links, a fixed tool; limits, dynamics, safety controller, inertial, collisions, a `<transmission>`), `rover_4wheel.urdf` (four continuous wheels, two of them mimics, a prismatic mast) and `pendulum.sdf` (SDF 1.7: a world-fixed post, two revolute arms, `relative_to`, a capsule and ±1e16 limits). Copies are the conformance samples in `crates/conformance/tests/samples/urdf/`. No downloaded robot description is committed.

## Validation (2026-12-25)

- **yourdfpy 0.0.60** (local venv outside the repository): for `arm_2link` and `rover_4wheel`, the original and our re-export have the same link and joint counts, joint types, limits and mimics. FK of every link agrees to 1.1e-16 with every actuated joint at 0, 0.3 and −0.7. Our URDF exports of `pendulum.sdf`, `robot_arm_hinges.glb`, `skinned_blend6.glb`, `multiroot_skeleton.fbx` and `rigid_parts_piston.glb` load, pass `URDF.validate()`, and load their OBJ visuals with `load_meshes=True`.
- The sdformat Python bindings are not on pip (they ship with Gazebo through apt or conda), so SDF output was not checked by an external tool. `check_urdf` was not run.
- Conformance (`crates/conformance/tests/urdf.rs`): every check passes. Both URDF samples round-trip losslessly. The SDF sample's `.urdf` round trip loses only reported data (the world joint, the capsule written as OBJ).
- Round-trip matrix: both URDF fixtures are lossless through `.urdf` and `pendulum.sdf` through `.sdf`. Every other cell has only reported loss. The new columns and rows left the existing cells unchanged.

## Consequences

- URDF and SDF are built-in formats. Import `.urdf`, `.sdf`, `.world`; export `.urdf`, `.sdf`.
- Limits, all reported:
  - no xacro;
  - no `<include>` or nested models;
  - no network URIs;
  - mesh files outside the imported file's folder cannot be read (host sandbox);
  - DAE/OBJ/STL only as mesh files;
  - collisions and inertials are carried, not shown or simulated;
  - SDF sensors, plugins, lights and world physics are not imported;
  - export is rigid: blended skins, morphs and animation are dropped.
- No sidecar file: everything the IR cannot hold goes into bone and scene extensions.
