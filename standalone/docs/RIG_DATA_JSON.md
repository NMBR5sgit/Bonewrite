# Rig data JSON (`bonewrite.rig/1`)

Plugin ABI v3 (ADR-0053) carries a scene's rig data between the host and a
native plugin as one UTF-8 JSON document:

```c
int32_t (*scene_get_rig_json)(const RigScene *s, const char **out_json);
int32_t (*scene_set_rig_json)(RigScene *s, const char *json);
```

Both are `RigHost` fields that a plugin may read only when
`host->api_version >= 3`. The Rust SDK wraps them as
`SceneReader::rig_json() -> Option<String>` and
`SceneWriter::set_rig_json(&str) -> Result<(), i32>`. Both return
`None` / `Err(RIG_ERR_UNSUPPORTED)` on a v1 or v2 host table.

This document is the contract. The host implementation is
`crates/plugin-host/src/rig_json.rs`.

## 1. References are ABI identifiers

Inside the host, the IR addresses skeletons, meshes and nodes by stable
ids, bones by (skeleton id, bone id), and morph targets by shape name. A
plugin never sees those ids. Every reference in this document uses the
same identifiers as the rest of the C ABI, and the host converts them in
both directions:

| Reference | JSON | Meaning |
|---|---|---|
| skeleton | `"skeleton": 0` | skeleton handle: index in the scene's skeleton list, as returned by `scene_add_skeleton` and used by `scene_get_skeleton` |
| bone | `"skeleton": 0, "bone": 2` | skeleton handle plus the bone's **index** in that skeleton (the order of `scene_add_bone`, the same index as `parent_index`, skin joints and animation channels). It is not the bone's `id`. |
| mesh | `"mesh": 1` | mesh handle: index in the scene's mesh list |
| node | `"node": 0` | node handle: index in the scene's node list |
| morph target | `"mesh": 1, "morph": 0` | mesh handle plus the morph's index in that mesh (the order of `scene_add_morph`) |
| symmetry partner | `"symmetry_partner": 2` | bone index in the **same** skeleton |

A handle or index that does not exist is a dangling reference (section 5).

## 2. Top level

```json
{
  "schema": "bonewrite.rig/1",
  "bones": [ ... ],
  "rig": { ... },
  "unresolved": [ ... ]
}
```

| Field | Type | Get | Set |
|---|---|---|---|
| `schema` | string | always `"bonewrite.rig/1"` | required, and must be exactly this value |
| `bones` | array of bone records (section 3) | one record for every bone of every skeleton, in skeleton order and then bone order | optional; only the listed bones change |
| `rig` | object (section 4) | every field present | optional; only the listed fields change |
| `unresolved` | array of strings | references in the scene that have no ABI equivalent (section 6); `[]` when none | ignored |

## 3. Bone records (`bones[]`)

| Field | Type | Notes |
|---|---|---|
| `skeleton` | integer | skeleton handle (required) |
| `bone` | integer | bone index (required) |
| `side` | `"none"` \| `"left"` \| `"right"` \| `"center"` | |
| `semantic_tags` | array of strings | free tags such as `"arm"` |
| `standard_map` | object, string → string | standard name per mapping, for example `{"humanoid": "leftUpperArm"}`; keys sorted |
| `limits` | `null` or `{"lower": f64, "upper": f64}` | joint limit in radians; `lower <= upper` |
| `symmetry_partner` | `null` or integer | bone index in the same skeleton, not the bone itself |
| `display` | object | `shape` (`"octahedral"`, `"stick"`, `"sphere"`, `"box"`, `"circle"`, `"square"`, `"diamond"`, `"arrow"`, `"custom"`), `color` (`null` or `[r, g, b, a]`), `size` (f32, default 1), `hidden` (bool), `collections` (array of strings), `custom` (array of `[x, y, z]`, written only when not empty). A missing field takes its default. |
| `envelope` | `null` or `{"head_radius": f64, "tail_radius": f64, "falloff": f64}` | all finite and `>= 0` |
| `extensions` | object, `"namespace:key"` → any JSON | the bone's plugin properties; keys sorted |

The bone's name, parent, rest/bind transforms, length, roll, deform flag and
role are not part of this document. They travel through `scene_add_bone` /
`scene_get_bone` as before.

## 4. Rig (`rig`)

The representations are the IR's own serde forms (`crates/ir/src/rig.rs`),
except that references are in ABI terms.

| Field | Type | Notes |
|---|---|---|
| `constraints` | array of constraint | see below |
| `opaque_constraints` | array of any JSON | constraint records the IR does not model, kept verbatim |
| `attributes` | array of `{"name", "value": f64, "default": f64, "range": null \| {"min", "max"}}` | animatable rig attributes (driver sources) |
| `selection_sets` | array of `{"name": string, "bones": [{"skeleton", "bone"}, ...]}` | |
| `symmetry` | `{"normal": [x, y, z], "offset": f64, "tolerance": f64, "linked": bool}` | the mirror plane; defaults `[1,0,0]`, `0`, `0.001`, `false` |
| `expressions` | array of expression | see below |
| `rigid` | array of `{"mesh", "island": null \| integer, "skeleton", "bone"}` | rigid binding of a whole mesh, or one connected island of it, to a bone |
| `ik_fk` | array of `{"upper": {"skeleton", "bone"}, "lower": {"skeleton", "bone"}, "blend": f32}` | per-chain IK/FK blend (roadmap feature 2); written only when the scene has one. `upper` is the two-bone chain root, `lower` its tip and the owner of the `two_bone_ik` constraint; `blend` 0 = FK, 1 = IK (clamped). Keyed by the `(upper, lower)` pair: one entry per chain. |
| `pose_library` | array of `{"id": integer, "name": string, "bones": [{"skeleton", "bone", "pose": trs}]}` | saved poses (roadmap feature 4); written only when the scene has one. Keyed by `id`: one entry per pose; `bones` lists the absolute local transform of each bone the pose covers. |

**Constraint**:

```json
{ "id": 0, "name": "arm_ik", "owner": { "skeleton": 0, "bone": 2 },
  "enabled": true, "influence": 1.0,
  "kind": { "type": "two_bone_ik", "target": { "kind": "bone", "skeleton": 1, "bone": 0 }, "pole": null },
  "properties": { "urdf:effort": 3.0 } }
```

- `enabled` defaults to true, and `influence` (0..1) to 1.
- `properties` is an object of `"namespace:key"` entries. It is written only when not empty.
- `kind.type` is one of:
  - `two_bone_ik` (`target`, `pole`);
  - `fabrik` and `ccd` (`target`, `chain_len`, `iterations`, `tolerance`);
  - `aim` (`target`, `aim_axis`, `up_axis`, `up_target`);
  - `copy_transform` (`source`, `location`, `rotation`, `scale`);
  - `limit_rotation` (`axes`: three `null`-or-range entries);
  - `distance` (`target`, `range`);
  - `path` (`points`, `closed`, `offset`, `follow`);
  - `hinge` and `slider` (`axis`, `limits`, `spring`, `damping`);
  - `ball` (`swing_limit`, `twist`, `spring`, `damping`);
  - `fixed`;
  - `driver` (`source`, `channel`, `ratio`, `offset`, `clamp`);
  - `child_of` (`spaces`, `offsets`, `active`);
  - `spring` (`stiffness` N/m, `damping` ratio, `mass` kg, `gravity` [x, y, z] m/s²,
    optional `rotation_limit` radians and `translation_limit` metres). This is secondary
    motion (ADR-0078). Importers may create springs. Exporters never see them: the
    host bakes springs into keys before an export, or removes them when the profile sets
    `bake_dynamics` to false.
- A **target** is one of:
  - `{"kind": "bone", "skeleton", "bone"}`;
  - `{"kind": "node", "node"}`;
  - `{"kind": "point", "position": [x, y, z]}`.
- A driver **source** is one of:
  - `{"kind": "bone", "skeleton", "bone", "channel"}`;
  - `{"kind": "attribute", "name"}`.
- A **channel** is one of `translate_x|y|z`, `rotate_x|y|z` or `scale_x|y|z`.
- A **transform** (`offsets`, expression bone offsets) is `{"t": [x, y, z], "r": [x, y, z, w], "s": [x, y, z]}`.

**Expression**:

```json
{ "id": 0, "name": "happy", "category": "emotion", "is_binary": false,
  "override_blink": "blend", "override_look_at": "none", "override_mouth": "none",
  "morphs": [ { "mesh": 0, "morph": 3, "weight": 1.0 } ],
  "bones": [ { "skeleton": 0, "bone": 5, "offset": { "t": [0,0,0], "r": [0,0,0,1], "s": [1,1,1] } } ],
  "preset": "vrm:happy" }
```

- `category` is one of `emotion`, `lip_sync`, `blink`, `look_at` or `custom`.
- The overrides are `none`, `block` or `blend`.
- In a morph, `weight` defaults to 1.
- `preset` is `null` or a string.

**Pose driver** (ADR-0078; the `pose_drivers` key is written only when the scene has one):

```json
{ "id": 0, "name": "elbow_driver", "bone": { "skeleton": 0, "bone": 3 },
  "enabled": true, "mode": "rotation", "radius": null,
  "poses": [ { "rotation": [0.479, 0, 0, 0.878],
               "morphs": [ { "mesh": 0, "morph": 7, "weight": 1.0 } ],
               "bones": [ { "bone": { "skeleton": 0, "bone": 12 }, "scale": [1.8, 1, 1], "weight": 1.0 } ] } ] }
```

- A pose driver sets corrective blend shape weights from one bone's rotation. Each pose
  is the bone's local rotation relative to its rest (`rest⁻¹ × local`, `[x, y, z, w]`)
  and the weights wanted there. Between poses the host interpolates with a Gaussian RBF.
- `mode` is `rotation` or `swing` (twist about the bone ignored). `radius` is radians, or
  `null` for the mean distance between the poses.
- At most 64 poses. Exporters never see drivers: the host bakes them into morph weight
  keys before an export (or removes them when `bake_dynamics` is false). The corrective
  shapes stay as ordinary morph targets.
- `bones` (optional, ADR-0090): bones the driver scales. `weight` is interpolated like a
  shape weight; at the result `w` the bone's posed local scale is multiplied by
  `1 + w × (scale − 1)` per axis. One bone has one `scale` per driver; scales are positive.
  Before an export the host bakes them into scale keys on the bone.

## 5. Set: merge semantics and validation

`scene_set_rig_json` is allowed only on an import scene. On an export
scene it returns `RIG_ERR_PERMISSION` and changes nothing.

**Merging:**

- **Bones.** For each listed bone, every field present in its record
  replaces that field. Fields left out keep their value. Bones not listed
  are unchanged. Records are applied in order, so a bone listed twice gets
  the later values.
- **Rig.** Each present field of `rig` replaces that field of the scene's
  rig. For a list, the whole list is replaced: `constraints`,
  `opaque_constraints`, `attributes`, `selection_sets`, `expressions`,
  `pose_drivers`, `ik_fk`, `pose_library` and `rigid`. `[]` clears it. `symmetry` is replaced as a whole. Fields left
  out are unchanged.
- To send exactly what `scene_get_rig_json` returned is a no-op. To modify
  it and send it back is the intended way to edit.

**Validation.** Nothing is dropped silently. Every problem gets a report
entry in the operation's report, and the message starts with the JSON path
of the problem, for example `rig.constraints[2]: ...`.

| Problem | Effect | Report | Return |
|---|---|---|---|
| null pointer, not UTF-8, not JSON, or not an object | nothing applied | Error `RIG_JSON_INVALID` | `RIG_ERR_INVALID` |
| `schema` missing | nothing applied | Error `RIG_JSON_INVALID` | `RIG_ERR_INVALID` |
| `schema` is another value | nothing applied | Error `RIG_JSON_SCHEMA_UNSUPPORTED` | `RIG_ERR_UNSUPPORTED` |
| a bone record without valid `skeleton`/`bone`, or naming a bone that does not exist | that record skipped | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| a bone field of the wrong type or out of range (`lower > upper`, negative envelope, bad partner, non-finite number) | that field keeps its old value | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| an extension key that is not `namespace:key` | that key left out | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| a list element of the wrong shape, or a constraint / rigid attachment / expression morph whose reference dangles | that element left out; the rest of the list still replaces the scene's list | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| a dangling bone in a selection set or an expression's bone offsets | that one entry left out; the set or expression is kept | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| a `rig` field that is not a list, or `symmetry` of the wrong shape | that field unchanged | Dropped `RIG_JSON_REJECTED` | `RIG_ERR_INVALID` |
| an unknown field at any level | ignored | Warning `RIG_JSON_UNKNOWN_FIELD` | `RIG_OK` if nothing else is wrong |

- An unknown field whose value is `null`, `[]` or `{}` carries no data and is
  not reported.
- A number too large for its field (for example `1e300` for an `f32`) counts
  as out of range.
- Values that are well formed but questionable for the rig are applied and
  then reported by the scene validator that runs after every import
  (`bw_ir::validate`). Examples are an IK chain longer than the hierarchy
  and constraint cycles.
- `RIG_ERR_INVALID` therefore means "some parts were rejected; the valid
  parts are in the scene and the report says what was not". An importer that
  wants to keep the valid parts should continue after that code.

## 6. Get: unresolved references

`scene_get_rig_json` always returns the full rig data. A reference in the
scene that points at a bone, node, mesh or morph target that does not exist
cannot be written in ABI terms. Such a record is left out of `bones`/`rig`
and described in `unresolved`:

- a constraint whose owner or any target is missing is left out;
- a missing selection-set bone, expression morph or expression bone is left out of its set or expression;
- a rigid attachment with a missing mesh or bone is left out;
- a missing symmetry partner becomes `null`.

When it exports through a v3 exporter, the host reports these as Dropped
`EXPORT_RIG_REFERENCES_UNRESOLVED`, because the exporter never receives them.

The output is deterministic: maps are sorted, lists keep the scene's order,
and the same scene always gives the same text.

## 7. Evolution

`bonewrite.rig/1` only grows additively: new optional fields, new
constraint kinds and new enum values. Readers must ignore fields they do
not know, as this host does (it warns). A change that alters the meaning
or type of an existing field needs a new schema id (`bonewrite.rig/2`), and
the host reports schemas it does not know as `RIG_JSON_SCHEMA_UNSUPPORTED`.
