# ADR-0018: Rig IR additions, bone tools, skeleton files and the M2 Studio UI

Status: ACCEPTED (technical, M2)

Context: M2 (spec §14) needs manual rigging of humanoids, spiders, snakes and vehicles (§6.2.2–§6.2.4): bone editing tools, symmetry, controls, constraints, drivers, mechanical joints, selection sets and reusable skeletons. Spec §9.3 lists the IR fields without these, and the spec is never edited, so the additions are recorded here.

Decision:

- **IR schema 1.1** (`bw_ir::SCHEMA_VERSION = "1.1"`). The additions are all `#[serde(default)]`, so 1.0 projects still load.
  - `IrBone.display: BoneDisplay {shape, color, size, hidden, collections, custom}`. `BoneShape` is one of Octahedral, Stick, Sphere, Box, Circle, Square, Diamond, Arrow or Custom (`custom` holds line-segment point pairs).
  - **Controls are ordinary non-deform bones with a display shape.** There is no separate control type, so controls get undo, symmetry, constraints and export with no special cases.
  - `IrScene.rig: IrRig {constraints, opaque_constraints, attributes, selection_sets, symmetry}`.
  - `IrConstraint {id, name, owner: BoneKey, enabled, influence, kind: ConstraintKind}` has 14 kinds:
    - IK solvers: TwoBoneIk, Fabrik, Ccd;
    - Aim, CopyTransform, LimitRotation, Distance, Path;
    - mechanical joints: Hinge, Ball, Slider, Fixed;
    - Driver, ChildOf.
  - Targets are `Target::{Bone, Node, Point}`.
  - **Drivers are linear only:** `value = source × ratio + offset`, optionally clamped. The source is a bone channel or a named `IrAttribute`. Expression drivers need a sandboxed evaluator and are deferred to the scripting tier (ADR-0014).
  - Migration 1.0→1.1 moves the old opaque `constraints` and the unused `mech_joints` records into `rig.opaque_constraints` verbatim, with a `PROJECT_CONSTRAINTS_OPAQUE` warning. They are kept, never reinterpreted, and flagged by validation as `CONSTRAINT_OPAQUE`.
  - `validate_rig` checks:
    - missing owners and targets, and self-targets;
    - influence in [0,1] and non-finite values;
    - duplicate ids;
    - invalid axes, ranges, paths, chain lengths and child-of spaces;
    - missing attributes and stale selection sets.
- **Constraint engine** (`bw_rig_engine::apply_constraints`):
  - runs after FK, in list order, in skeleton space;
  - blends each result with its owner by `influence`;
  - deterministic: fixed iteration counts and no randomness;
  - if a solver fails, the owner is reverted and the failure is recorded in `ConstraintStats.problems`; an unreachable IK target is listed in `unreached`. Evaluation never panics on rig data.
- **Bone tools** (`bw_core::rig_tools`):
  - add, extrude, split, merge-into-parent, chain-through-points, move head/tail, roll, mirror, radial array, delete, and `new_constraint` (14 type names in `CONSTRAINT_TYPES`);
  - **tools are pure**: they read the scene and return `ToolOutput {cmd: Batch, created, notes}`. The Document applies the result as one undo step, so a failing tool leaves no history entry;
  - bind follows rest only while a skeleton is unbound. Once bound, editing the bind fails with `BONE_BIND_LOCKED` instead of silently breaking skin weights;
  - mirror names `.L`↔`.R`, sets `side` and `symmetry_partner`, and copies owned constraints, remapping targets to partners and reflecting axes. Radial arrays copy constraints the same way;
  - with linked symmetry (`SymmetrySettings.linked`), `Document::set_rest` and `apply_tool` re-derive partner and radial copies in the same undo group.
- **Skeleton files** (`.bwskel`, JSON, `naming::SKELETON_FORMAT_ID = "bonewrite.skeleton"`, version 1.0) hold one skeleton, its owned constraints, the attributes they reference, and the selection sets filtered to its bones.
  - Loading adds a new skeleton with fresh skeleton and constraint ids, as one Batch.
  - Load report codes: SKELETON_EXTERNAL_TARGET, SKELETON_ATTRIBUTE_SHARED, SKELETON_SET_RENAMED, SKELETON_CONSTRAINT_ORPHAN, and SKELETON_UNKNOWN_FIELD (Dropped, never silent).
- **Plugin ABI v1 does not carry rig data.** `bw_plugin_host::report_unexposed` lists every constraint, attribute, selection set, display and symmetry item as Dropped on export. The native project keeps everything.
- **Studio M2 UI:**
  - The active selection stays `Selection::Bone(BoneRef)`. Extra bones go in `Document.multi` (Ctrl+click in the outliner and viewport).
  - The active bone is re-resolved by `BoneKey` after every run, undo and redo, so index shifts never select the wrong bone.
  - The second selected bone becomes the new constraint's target.
  - **Pose mode is transient** (`PoseMode`): it is not saved and not in undo. Edits there never touch the scene. When the rig changes, the pose re-syncs by bone id.
  - The Rig panel has six sections: tools, batch bone properties, symmetry, constraints, attributes and selection sets.
    - Constraint headers (enabled, influence, order, target from the selection) are typed widgets. Kind-specific settings are edited as validated JSON of `ConstraintKind`, which covers all 14 kinds with no per-kind form code. Typed per-kind forms can replace it later without IR changes.
    - Child-of constraints are not retargeted from the selection, because the captured offset would be wrong.

Consequences:

- Exporting a rig to glTF or FBX keeps the bones and reports every rig item it loses. A rig that must survive export has to be baked, which comes with animation in M5.
- Pose mode cannot be undone. This matches spec §6.2.4 "test pose" semantics; animation keys (M5) will carry posed values.
- The JSON constraint editor is functional but not friendly. Its accessibility relies on egui's text edit labels.
