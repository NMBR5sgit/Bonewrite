# ADR-0056: Constraints and joint limits in glTF and FBX files

Status: ACCEPTED (2026-12-25). The owner asked for M11 IK/constraint metadata: glTF keeps every Bonewrite constraint losslessly in extras and interoperates with `VRMC_node_constraint`; the FBX plugin moves to ABI v3 and reads and writes FBX Constraint objects and rotation limits; whatever a format cannot express is reported. No new crates.

## Context

- Constraints, opaque constraint records, rig attributes and bone joint limits live in the IR rig layer (ADR-0018). Plugins see them only through the ABI v3 rig data JSON (ADR-0053, `docs/RIG_DATA_JSON.md`), whose references are ABI handles and bone indices.
- Before this decision the glTF exporter (ABI v3 since ADR-0054) reported constraints, opaque constraints and attributes as dropped. The FBX plugin was ABI v2, so the host reported them, and the FBX importer reported every FBX constraint as `FBX_CONSTRAINTS_DROPPED`.
- glTF has no constraint concept. VRM 1.0 has `VRMC_node_constraint` 1.0 with three kinds: aim (source, `aimAxis` as one of six axis names, weight), rotation (source, weight) and roll (source, `rollAxis`, weight). ADR-0054 kept it in the extension bag.
- FBX has `Constraint` objects. Bonewrite reads FBX with ufbx 0.11.8 and writes FBX with its own encoder, so a written constraint is only useful if ufbx reads it. Every type string, property name and connection property below was taken from `ufbx.c` (in the cargo registry, `ufbx-0.11.8/ufbx/ufbx.c`):
  - `ufbxi_read_constraint` / `ufbxi_constraint_types`: the object is `Constraint` (sub-type `Character` is HumanIK, read elsewhere). Its `Type` child string selects `Aim`, `Parent-Child`, `Position From Positions`, `Rotation From Rotations`, `Scale From Scales` or `Single Chain IK`. Anything else is `UFBX_CONSTRAINT_UNKNOWN`.
  - `ufbxi_constraint_props` / `ufbxi_add_constraint_prop`, called from the finalize loop over `scene.constraints`: OP connections between a node and the constraint, matched by property name.
    - The constrained node: `Constrained Object`, `Constrained object (Child)` or `First Joint`.
    - Targets: `Source`, `Source (Parent)`, `Aim At Object` or `Pole Vector Object`.
    - IK: `Effector` and `End Joint`. Aim up: `World Up Object`.
  - `ufbxi_update_constraint`:
    - Weights: `Weight` /100 (default 100) and per target `<target name>.Weight` /100 (/1 for Single Chain IK).
    - `Active` (default 1).
    - Parent-Child: `<target name>.Offset T/R/S` (R is XYZ Euler degrees) and `AffectTranslation`/`AffectRotation`/`AffectScale` + `X/Y/Z` (defaults 1, 1, 0).
    - Aim: `Affect` + `X/Y/Z`, `WorldUpType` (0 scene, 1 to node, 2 align to node, 3 vector, 4 none), `AimVector` (default 1,0,0) and `UpVector` (default 0,1,0).
    - Position, Rotation and Scale: `Affect` + `X/Y/Z`.
    - Single Chain IK: `PoleVectorType`, which ufbx reads as a vector.
    - `ufbxi_find_bool3` appends `X`/`Y`/`Z` to the base name.
  - `ufbxi_get_constraint_transform`: the constraint offset from `Translation`, `Rotation`, `RotationOffset` and `Scaling`.
  - Node properties: `ufbxi_node_prop_names` lists `RotationActive`, `RotationMin`, `RotationMax` and `RotationMinX/Y/Z`, `RotationMaxX/Y/Z`. `ufbxi_update_node` reads `RotationActive` (default 1), which with `RotationSpaceForLimitOnly` 0 also enables pre/post rotation. ufbx does not interpret the limit values; the importer reads them as properties.

## Decision

### Shared rules

- References survive renumbering: no exported constraint depends on the file's object order or on ABI handles.
- Numbers that pass through a lossy FBX encoding (weight ×100, Euler offsets, degrees around the rest rotation) are also stored exactly in a Bonewrite marker. On import a value within 1e-9 of the stored copy is taken from the copy (`snap`); a value another tool changed is kept as the file says.
- Output is deterministic: maps are sorted (`serde_json` without `preserve_order`, `BTreeMap` tallies), and constraints are written in IR list order.

### glTF (`formats/gltf/src/constraints.rs`)

- **Extras copy.** Every IR constraint, opaque constraint and attribute is written to scene `extras.bonewrite.rig` = `{"schema": "bonewrite.rig/1", "constraints", "opaque_constraints", "attributes"}`; each list is written only when it is non-empty. The extension bag stays at `extras.bonewrite.extensions`.
  - A bone reference (`skeleton` + `bone`) becomes `{"gltf_node": G, "name": N}`, keeping `kind`/`channel`.
  - A node target becomes `{"kind": "node", "gltf_node": G, "name": N}`.
  - `properties`, opaque records and attributes are written verbatim.
- **Extras import.** The index is used when the node at that index has the expected kind (bone or node) and name; otherwise the unique node with that name.
  - An unresolvable reference moves the whole encoded constraint to `opaque_constraints` and reports `GLTF_CONSTRAINT_REF_UNRESOLVED` (Dropped, medium), so nothing is lost.
  - The rig data is applied with `set_rig_json`. On a non-v3 host it is reported as `GLTF_CONSTRAINTS_DROPPED` (Dropped, high).
- **VRMC_node_constraint export.** It is controlled by the export option `vrm_node_constraints` (boolean, in the export schema):
  - Default for `.vrm`: every mappable constraint.
  - Default for `.glb`/`.gltf`: only constraints that came from VRM (they carry the property `vrm:node_constraint`).
  - `true`: every mappable constraint. `false`: none.
  - Mappable constraints:
    - An enabled `aim` whose `aim_axis` is a coordinate axis and which has no `up_target`, with a bone or node target.
    - A rotation-only `copy_transform`.
    - The source is never the owner; the weight is the influence clamped to 0..1.
  - One VRMC per node. A VRMC kept in the bag (for example roll) wins.
  - No VRMC field is invented. The written VRMC has an inner `extras.bonewrite.constraint` = constraint id, so a re-import that also has the extras copy drops those VRMC as duplicates.
  - Constraints that are only in extras are reported `GLTF_CONSTRAINT_EXTRAS_ONLY` (Converted, medium). Non-VRM constraints written as VRMC are reported `GLTF_VRM_CONSTRAINT_APPROXIMATED` (Approximated, low), because VRM aim has no up axis and VRM rotation is relative to the rest pose.
- **VRMC import** (v3 host only):
  - aim → `aim`; `up_axis` [0,0,1] when the aim axis is ±Y, else [0,1,0]; no `up_target`.
  - rotation → `copy_transform` {location: false, rotation: true, scale: false}.
  - The name is the inner `name`, else `vrm_<type>_<owner>`.
  - The property `vrm:node_constraint` keeps `{specVersion, constraint (minus source/weight/aimAxis), extensions?, extras?}`, so the export writes the original back.
  - Reported `GLTF_VRM_CONSTRAINT_MAPPED` (Approximated, low).
  - Roll, a destination that is not a bone, or a source that is not imported stays in the bag: `GLTF_VRM_CONSTRAINT_KEPT` (Converted, info).
- **Other codes:**
  - `GLTF_ATTRIBUTES_IN_EXTRAS` (Converted, info).
  - `GLTF_CONSTRAINT_REF_UNRESOLVED` on export (Dropped, high): a reference the writer cannot place.
  - `GLTF_RIG_EXTRAS_UNSUPPORTED` (a `bonewrite.rig` extras schema it does not know).
  - The host-equivalent `EXPORT_CONSTRAINTS_DROPPED`, `EXPORT_OPAQUE_CONSTRAINTS_DROPPED` and `EXPORT_ATTRIBUTES_DROPPED` are no longer produced by glTF.
  - glTF has no joint limits: `EXPORT_BONE_LIMITS_DROPPED` stays.
  - The export plan (`plan_issues`) leaves out `GLTF_CONSTRAINT_EXTRAS_ONLY` and `GLTF_VRM_CONSTRAINT_APPROXIMATED` (`RIG_TARGET_CODES`), because they depend on the output extension.

### FBX (`formats/fbx/src/constraints.rs`)

- **ABI v3**, as glTF did in ADR-0054: `RigPluginInfo.api_version` and `plugin.toml` say 3.
  - On a v1/v2 host table, `rig_json()` is `None`. The writer then writes no constraints or limits, and the host reports them (`EXPORT_CONSTRAINTS_DROPPED`, `EXPORT_BONE_LIMITS_DROPPED`, ...).
  - On such a host the importer reports `FBX_CONSTRAINTS_DROPPED` (Dropped, medium) with the counts, instead of calling `set_rig_json`.
  - As a v3 exporter it reports the rest of the rig data itself, with the host's codes: `EXPORT_OPAQUE_CONSTRAINTS_DROPPED`, `EXPORT_ATTRIBUTES_DROPPED`, `EXPORT_EXPRESSIONS_DROPPED`, envelopes, rigid attachments, symmetry, selection sets, side, tags, partners, display and bone properties.
- **Written and verified** (IR → FBX → IR equal, and the file checked through ufbx directly):

  | IR | FBX `Type` | connections | properties |
  |---|---|---|---|
  | `aim` (bone/node target) | `Aim` | Constrained Object, Aim At Object, World Up Object (when `up_target`) | `AffectX/Y/Z` 1, `AimVector` = `aim_axis`, `UpVector` = `up_axis`, `WorldUpType` 0 (no up target: scene +Y, the IR default) or 1 |
  | `copy_transform`, location only | `Position From Positions` | Constrained Object, Source | `AffectX/Y/Z` 1 |
  | `copy_transform`, rotation only | `Rotation From Rotations` | same | same |
  | `copy_transform`, scale only | `Scale From Scales` | same | same |
  | `copy_transform`, several or no channels | `Parent-Child` | Constrained object (Child), Source (Parent) | `AffectTranslationX/Y/Z`, `AffectRotationX/Y/Z`, `AffectScaleX/Y/Z` from the flags; zero offset |
  | `child_of` with one space | `Parent-Child` | same | all `Affect*` 1; `<source>.Offset T/R/S` from the offset (R as XYZ Euler degrees) |
  | `two_bone_ik` | `Single Chain IK` | First Joint = owner's parent, End Joint = the owner's child bone nearest its tail, Effector = target, Pole Vector Object = pole | — |

  - Every object has `Weight` = influence × 100 and `Active` = enabled.
  - Every object has a user property `bonewrite_constraint` = `{id, order, influence, kind, type?, properties?}`. `type: "child_of"` makes a zero-offset Parent-Child come back as `child_of`.
  - On import, ids and list order come from the markers when every constraint has a unique one; otherwise sequential ids in file order.
  - Without a marker, a Parent-Child with an offset becomes `child_of`, and one without an offset becomes `copy_transform`.
- **Joint limits:**
  - IR `limits` {lower, upper} becomes `RotationActive` 1, `RotationMin`/`RotationMax` = the written rest `Lcl Rotation` + the range in degrees on all three axes, the six axis flags on, and the user property `bonewrite_limits` = `{lower, upper}`. Reported `FBX_BONE_LIMITS_APPROXIMATED` (Approximated, low): the IR range is one angle, FBX tools clamp each Euler axis.
  - A `limit_rotation` constraint becomes the same properties per axis (unlimited axes have their flags off), plus `bonewrite_limit_constraint` = `{id, order, name, enabled, influence, axes, properties?}`. A disabled or partial-influence one is also reported Approximated.
  - One set of limits per bone: a second limit on the same bone is `FBX_CONSTRAINT_DROPPED`.
  - On import, a `bonewrite_limits` bone whose three axes agree becomes IR `limits` again. Limits with a `bonewrite_limit_constraint` marker become that constraint. Limits written by another tool become a `limit_rotation` constraint named `<bone>_rotation_limits`, relative to the rest rotation (`FBX_ROTATION_LIMITS_IMPORTED`, Converted, info).
  - A one-sided axis gets ±180° on the open side (Approximated). Limits with `RotationActive` 0 are not imported (`FBX_ROTATION_LIMITS_INACTIVE`, Dropped, low).
- **Import of other files** (Maya, MotionBuilder, 3ds Max):
  - Each mapped constraint is counted in `FBX_CONSTRAINTS_IMPORTED` (Converted, info).
  - Reported `FBX_CONSTRAINT_APPROXIMATED` (Approximated, low), one line per reason with counts:
    - a constraint with several targets takes its strongest one (influence = weight × target weight);
    - partial axes import as all three;
    - Position/Rotation/Scale offsets are dropped;
    - aim up modes 2 to 4 become scene up;
    - an unresolved world-up object or pole is dropped;
    - an IK chain longer than two bones becomes `fabrik` over the same bones.
  - Reported `FBX_CONSTRAINT_UNSUPPORTED` (Dropped, medium), with reasons: an unknown `Type`, a constrained object that is not a bone (IR owners are bones), or a target, effector or joint that is not imported.
  - This replaces `FBX_CONSTRAINTS_DROPPED` on v3 hosts.
- **Not expressible → `FBX_CONSTRAINT_DROPPED`** (Dropped, high; one line with a count per reason):
  - `fabrik`, `ccd`, `distance`, `path`, `hinge`, `ball`, `slider`, `fixed` and `driver`;
  - `child_of` with several spaces (FBX Parent-Child blends its sources instead of switching);
  - fixed world-point targets;
  - `two_bone_ik` on a root bone or on a bone without a child.
  - The FBX writer does write user properties. They were not used to smuggle these through, because a user-property copy would be invisible to every other FBX tool, and its bone and node references would need a second, name-based encoding that FBX does not guarantee to be unique. glTF already keeps every constraint exactly, and the report says so.
  - Markers only carry data for constraints that are also written as native FBX objects.
  - `Approximated` on export (`FBX_CONSTRAINT_APPROXIMATED`): an IK owner whose nearest child is not at its tail, a `child_of` whose `active` index is not 0, and disabled or partial-influence limits.
  - `FBX_CONSTRAINTS_WRITTEN` (Converted, info) counts what was written.

## Consequences

- A rig with IK, aims and copy constraints survives Bonewrite → glTF → Bonewrite exactly (any glTF tool that keeps scene extras keeps it), and Bonewrite → FBX → Bonewrite for the mapped kinds. VRM tools see the aim and rotation constraints VRM can express.
- ufbx-based tools read the written FBX constraints. Blender 5.3 imports the files (it ignores FBX constraints, so it neither breaks nor gains them).
- **Not done:**
  - FBX output was verified against ufbx only. No Maya, MotionBuilder or 3ds Max check was made, so their solver behaviour for these objects (for example the IK pole, the Parent-Child offset convention and the effector being a plain bone or null) is unverified.
  - FBX constraint types that ufbx does not read are not written: Maya `ikHandle`/`ikRPsolver` nodes, spline IK, MotionBuilder Chain IK, 3ds Max controllers, and HumanIK `Character` constraints. HumanIK characters are still `FBX_CHARACTERS_DROPPED`.
  - `PoleVectorType` is not written, because ufbx reads it as a vector, and the per-target `<name>.Weight` is not written (the IR has one target).
  - FBX animation of constraint weights is not imported or exported.
  - No VRMC roll mapping (the IR has no roll constraint); roll stays in the bag.
  - glTF and VRM have no joint limits: `EXPORT_BONE_LIMITS_DROPPED` is reported.
  - Opaque constraints and attributes are not written to FBX (`EXPORT_OPAQUE_CONSTRAINTS_DROPPED`, `EXPORT_ATTRIBUTES_DROPPED`).
- The FBX rotation-limit mapping is exact for Bonewrite's own files and approximate for others: FBX clamps absolute Euler angles, and the IR uses angles relative to rest.


## Amendment (1.5.0): real Maya files, kept FBX details, several spaces, IK chains

Checked against two real Maya 2020 files (FBX 7.5 ASCII) from the ufbx repository's `data/`, kept in `assets/fixtures/fbxcon` (`maya_constraint_zoo_7500_ascii.fbx`, `maya_constraint_multi_7500_ascii.fbx`; MIT or public domain, see the README there). This closes part of "Not done" above: FBX verification against a real Maya export now exists for import; Maya or MotionBuilder have still not opened a Bonewrite-written file.

**Property names, and where each was seen.** None is invented.

| Property | Used for | Seen in |
|---|---|---|
| `Active`, `Lock`, `Weight` (0-100) | enabled, locked (kept), influence | zoo file (every constraint) |
| `AffectX/Y/Z` | per-axis flags of Position/Rotation/Scale/Aim | zoo file (`AffectY` 0 on `joint10_aimConstraint1`) |
| `AffectTranslation/Rotation/ScaleX/Y/Z` | per-axis flags of Parent-Child | Bonewrite's existing writer; ufbx `ufbxi_constraint_props` (not in a Maya file) |
| `Translation`, `Rotation`, `Scaling` | offset of Position/Rotation/Scale From | zoo file (all identity there); ufbx `ufbxi_get_constraint_transform` |
| `RotationOffset` | aim offset (degrees) | zoo file (`0,0,3` on `joint2_aimConstraint1`) |
| `<Object>.Weight` | per-source weight | multi file (`TargetA.Weight` 100, `TargetB.Weight` 200) |
| `<Parent>.Offset T/R/S` | Parent-Child offset | zoo file (`Parent.Offset R` = `0,0,90`) |
| `WorldUpType` (0 scene, 1 object, ...) | aim up | zoo file (0 and 1); ufbx `ConstraintAimUpType` for the other values |
| `PoleVectorType`, `PoleVector`, `Pole.Weight` | IK pole | zoo file (type 1 with an object); the meaning of type 0 / `PoleVector` is **not** read |

Not used because no file or source here confirms them: `WorldUpVector`, an IK `Twist`. The Autodesk FBX SDK reference pages for `FbxConstraintAim` / `FbxConstraintSingleChainIK` could not be fetched; only the old `KFbx*` reference was reachable (enum names `ePOLE_VECTOR_TYPE_VECTOR` / `_OBJECT`, `EWorldUp`), so no value is claimed from the SDK.

**Done.**
- Import keeps what the IR kind cannot hold in the IR constraint property `fbx:constraint` (`lock`, `affect.<channel>`, `offset.t/r/s`, `weights`). rig-engine ignores it; the FBX exporter writes it back, so FBX -> Bonewrite -> FBX keeps it and the written file re-imports to the same constraints. Offsets are converted to metres/radians; they are not imported when the file's up axis is not +Y.
- `child_of` with several spaces is written as a Parent-Child with one `<Object>.Weight` and offset per source (the active space at 100 unless the FBX weights were kept). FBX blends by weight and Bonewrite switches, so this is reported as approximated.
- `fabrik` over n bones is written as a Single Chain IK from the bone n-1 above the owner (approximated: the solver is the reader's). A three-bone IK of a Maya file now survives a round trip.
- Every `FBX_CONSTRAINT_APPROXIMATED` entry names its constraints.
- Aim world-up types 2 (object rotation up), 3 (vector) and 4 (none) are imported as object-up / scene-up and reported.

**Evaluated.** Per-constraint pose checks against hand-computed values (1e-9 m / rad) in `formats/fbx/src/tests_maya.rs`. Maya's baked aim in the zoo file is 3.0 degrees off the engine's aim: that is its `RotationOffset`, kept but not solved.

**Still reported, and what each needs.**
- A constraint on a Null/node owner (the multi file's Position constraint): IR owners are bones. Needs node owners.
- A Position/Rotation/Scale constraint blending several weighted sources: no IR kind (needs a multi-source weighted copy). Imported with its strongest source. In the multi file Maya's baked node position is the weighted average (2*1 - 2*2)/3 cm.
- Aim `RotationOffset`, partial axes, copy offsets, IK pole given as a vector, and world-up types 2-4: no solver semantic in the IR. Kept for FBX export only (not solved), or reported.
- HumanIK (`FBX_CHARACTERS_DROPPED`), constraint-weight animation, Maya `ikHandle`/spline IK: unchanged.
- Order: Maya evaluates by dependency graph, rig-engine by list order; a scene with chained constraints can differ.

Blender 5.3 (`-b`) imports a written zoo file without errors (it ignores FBX constraints).
