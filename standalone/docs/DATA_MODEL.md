# Canonical Data Model Proposal (spec §9.3, §6.2.2; canonical-scene contract)

Status: PROPOSED (part of the Phase 0 design). Rust notation; `serde` names are snake_case.
Canonical space **UISG**: right-handed, Y-up, 1 unit = 1 m, forward −Z. Adapters convert at the boundary and record the original in `source_metadata`.

```rust
pub struct IrScene {
    pub schema_version: String,          // "1.0"
    pub up_axis: UpAxis,                 // always Y in canonical data; source value kept in source_metadata
    pub unit_scale_meters: f64,          // 1.0 canonical
    pub source_right_handed: bool,
    pub source_metadata: SourceMetadata, // format, adapter id+version, original axes/units, import options
    pub nodes: Vec<IrNode>,              // scene graph (TRS), stable ids
    pub meshes: Vec<IrMesh>,
    pub skeletons: Vec<IrSkeleton>,      // multiple allowed
    pub materials: Vec<IrMaterial>,
    pub animations: Vec<IrAnimationClip>,
    pub rig: IrRig,                      // controls, constraint graph, mech joints, rigid attachments
    pub extensions: IrExtensionBag,
    pub diagnostics: Vec<IrDiagnostic>,  // warnings + unsupported-feature records (spec §9.3)
}

pub struct IrNode { pub id: NodeId, pub name: String, pub parent: Option<NodeId>,
                    pub local: Trs, pub mesh: Option<MeshId>, pub skeleton: Option<SkeletonId>,
                    pub tags: Vec<String>, pub visible: bool }

pub struct IrMesh {
    pub id: MeshId, pub name: String,
    pub positions: Vec<[f32; 3]>, pub normals: Vec<[f32; 3]>, pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<Vec<[f32; 2]>>,         // multiple UV sets (contract: up to 8)
    pub colors: Vec<Vec<[f32; 4]>>,
    pub indices: Vec<u32>,               // triangles; source polygons recorded in `faces` for n-gon round trip
    pub faces: Option<Vec<u32>>,         // optional polygon sizes (n-gon preservation)
    pub submeshes: Vec<Submesh { start: u32, count: u32, material: u32 }>,
    pub blend_shapes: Vec<IrBlendShape>,
    pub skin: Option<IrSkinBinding>,
}

pub struct IrBlendShape { pub name: String, pub position_deltas: Vec<[f32;3]>,
                          pub normal_deltas: Option<Vec<[f32;3]>>, pub default_weight: f32 }

pub struct IrSkeleton { pub id: SkeletonId, pub name: String,
                        pub bones: Vec<IrBone>,  // flat, parents before children (topological order)
                        pub root_count: u32 }

pub struct IrBone {
    pub id: u32,                          // stable, never the name
    pub parent_index: i32,                // -1 = root
    pub name: String,                     // display only
    pub rest_local: Trs,                  // rest pose (quaternion rotation) — stored
    pub bind_local: Trs,                  // bind pose — stored separately (contract rule 5)
    pub local_bind_transform: Mat4,       // derived cache (not serialized)
    pub world_bind_transform: Mat4,       // derived cache (not serialized)
    pub length: f64, pub roll: f64,
    pub role: BoneRole,                   // root|spine|limb|digit|tail|wing|jaw|eye|wheel|piston|hinge|free|...
    pub side: BoneSide,                   // left|right|center|none
    pub deform: bool,
    pub semantic_tags: Vec<String>,       // advisory only (left_hand, wheel_fl)
    pub preferred_axis: Option<Axis>, pub limits: Option<JointLimits>,
    pub symmetry_partner: Option<u32>,
    pub standard_map: BTreeMap<String, String>, // "humanoid"->"leftHand", "mixamo"->"mixamorig:LeftHand"
    pub display: BoneDisplay,             // shape, color, visible
}

pub struct IrSkinBinding {
    pub skeleton: SkeletonId,
    pub influences_per_vertex: Vec<Vec<Influence>>,  // unbounded internally
    pub inverse_bind_matrices: Vec<Mat4>,            // per bone, f64
    pub bind_shape_matrix: Mat4,
}
pub struct Influence { pub bone_index: u32, pub weight: f32 }

pub struct IrRig { pub controls: Vec<IrControl>, pub constraints: Vec<IrConstraint>,
                   pub mech_joints: Vec<IrMechJoint>, pub rigid: Vec<IrRigidAttachment>,
                   pub ik_chains: Vec<IrIkChain> }

pub struct IrMechJoint { pub id: u32, pub kind: MechKind, // Fixed|Revolute|Continuous|Prismatic|Ball
                         pub parent_bone: u32, pub child_bone: u32, pub origin: Trs,
                         pub axis: [f64;3], pub limits: Option<JointLimits>,
                         pub spring: Option<f64>, pub damping: Option<f64> }

pub struct IrExtensionBag { pub data: BTreeMap<String, serde_json::Value> } // "ns:key" -> JSON
```

## Invariants (validator-enforced, each with an error code)
1. Bone `id`s unique per skeleton; `parent_index` < own index (topological) or −1; no cycles.
2. `root_count` == number of bones with `parent_index == -1`; ≥ 1 when bones exist.
3. Every influence `bone_index` < bones.len(); weights finite and ≥ 0; per-vertex sum = 1 ± 1e-5 after normalize.
4. `influences_per_vertex.len() == positions.len()` when skin present.
5. Quaternions unit-length ± 1e-6; scales non-zero (zero scale = diagnostic, spec §6.1.1).
6. Extension keys match `^[a-z0-9_.-]+:[^\s]+$`.
7. Deterministic serialization: BTreeMap for all maps; vectors in stable-ID order.

## Secondary motion (schema 1.5, ADR-0078)
`ConstraintKind::Spring { stiffness, damping, mass, gravity, rotation_limit, translation_limit }`
is the first *dynamic* constraint (`ConstraintKind::is_dynamic`). It is a setting, not a solved
pose: the stateless constraint solver skips it, and the `bw_dynamics` crate simulates it
(fixed 1/240 s step, deterministic) for the Studio preview and for baking keys on export.
Schema 1.5 only adds this variant. Files at 1.0 to 1.4 load and are marked as migrated
(`PROJECT_MIGRATED`). Older builds warn `PROJECT_NEWER_MINOR` on a 1.5 file and do not know
the `spring` kind, so open projects with springs in 1.5-aware builds only.

`IrRig.pose_drivers: Vec<IrPoseDriver>` (schema 1.5, written only when not empty):
`IrPoseDriver { id, name, bone: BoneKey, enabled, mode: Rotation | Swing, radius: Option<f64>,
poses: Vec<DriverPose { rotation: Quat, morphs: Vec<MorphBinding>, bones: Vec<BoneScaleBinding> }> }`, at most
`MAX_DRIVER_POSES` (64) poses. A pose rotation is the bone's local rotation relative to its
rest. The corrective shapes themselves are ordinary `IrBlendShape`s. The RBF solver is
stateless and lives in `bw_rig_engine::pose_driver`; `bw_dynamics::bake_pose_drivers` turns
drivers into morph weight channels for export.

`DriverPose.bones` (ADR-0090, additive in schema 1.5, written only when not empty):
`BoneScaleBinding { bone: BoneKey, scale: [f64; 3], weight: f32 }`. The driver interpolates
`weight` like a shape weight; at the result `w` the bone's posed local scale is multiplied by
`1 + w × (scale − 1)` per axis (drivers on one bone add), at the end of `apply_constraints`.
`bake_pose_drivers` keys the driven bones' scale. A Bonewrite older than 1.12.13 ignores the field.

## Mapping to the extension IR
The Bonewrite Blender extension's IR (`data/schemas/ir_scene.json`) is a subset (one skeleton, string bone IDs). A one-way migration (`bw_project::migrate::from_extension_ir`) maps string IDs → u32 with an `extension:original_id` entry in the bag, so the extension's fixtures/goldens are reusable as test data. (Data only — no Blender dependency.)
