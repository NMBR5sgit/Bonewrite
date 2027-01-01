# Bonewrite command line reference

`bonewrite` is the headless command line of Bonewrite 1.10.0. It never opens a window.
It imports one asset, can run the automation analysers on it, writes it to one or more
files and prints a fidelity report for every step.

The text of `bonewrite --help` is the source of truth for flags. A test
(`crates/cli/tests/docs.rs`) fails when this file and the help text disagree.

- [Synopsis](#synopsis)
- [Conversion options](#conversion-options)
- [Merging skeletons: `--merge-skeletons`](#merging-skeletons---merge-skeletons)
- [Placement: `--place-on-grid`](#placement---place-on-grid)
- [Reusing a rig: `--fit-skeleton`, `--save-skeleton` and `--save-template`](#reusing-a-rig---fit-skeleton---save-skeleton-and---save-template)
- [Automation: `--propose` and `--apply`](#automation---propose-and---apply)
- [Animation: `--animate`](#animation---animate)
- [Reports and JSON output](#reports-and-json-output)
- [`bonewrite plugin`](#bonewrite-plugin)
- [Exit codes](#exit-codes)
- [Environment](#environment)
- [Examples](#examples)

## Synopsis

```
bonewrite [--headless] --import <file> [--export <file> ...] [OPTIONS]
bonewrite [--headless] --import <file|dir|glob> ... --target <format> ... --out-dir <dir> [OPTIONS]
bonewrite --list-plugins [--plugin-dir <dir> ...]
bonewrite --list-profiles
bonewrite plugin <list|inspect|install|uninstall|enable|disable|rollback|approve|revoke|pack|test> ...
```

- `bonewrite plugin` must be the first argument. Its flags are listed
  [below](#bonewrite-plugin).
- A run reads one scene (`--import`), unless it is a [batch export](#batch-export---target): more than one
  `--import`, a folder or `*`/`?` pattern given to `--import`, or any `--target`/`--targets`.
  A batch without `--target`/`--targets` is a [batch inspection](#batch-inspection): every input is
  imported and reported, nothing is written.
- A `.zip` or `.rar` given to `--import` is a [model archive](#model-archives-zip) (ADR-0070).
- Every flag that takes a value needs a value that does not start with `--`.
  A value such as a JSON string is fine; a path that begins with `--` is not.
- Without `--import`, only `--help`, `--version`, `--list-plugins` and `--list-profiles` are accepted.
  `--export`, `--round-trip`, `--place-on-grid`, `--fit-skeleton`, `--save-template`, `--propose`, `--apply`, `--suggest`,
  `--suggester`, `--animate`, `--retarget` and `--resample` need an `--import`.

## Conversion options

| Flag | Argument | Meaning |
|---|---|---|
| `--import` | `<file>` | Asset to read. Any registered importer, a `.bonewrite` project, or a `.zip`/`.rar` [model archive](#model-archives-zip). Required for a conversion. Once per run, except in a [batch export](#batch-export---target) or [batch inspection](#batch-inspection), where it is repeatable and also takes a folder or a `*`/`?` file-name pattern. |
| `--zip-entry` | `<entry>` | The model to read from a `.zip` or `.rar` `--import`: its path inside the archive (`/`-separated; inside a nested archive `source/inner.zip!/model.fbx`; case is ignored when only one entry matches). Default: the archive rule's choice. Needs one `.zip` or `.rar` `--import`; a usage error in a batch. Once per run. |
| `--importer` | `<plugin-id>` | Use this plugin instead of probing the file. |
| `--import-options` | `<json>` | Importer options. Validated against the plugin's option schema. |
| `--export` | `<file>` | Write the scene here. Repeatable. The format follows the file extension. A `.bonewrite` target writes a native project. |
| `--exporter` | `<plugin-id>` | Plugin for the preceding `--export` (or `--target`). Must follow an `--export` or `--target`. Once per `--export`. |
| `--export-options` | `<json>` | Options for the preceding `--export`. Must follow an `--export`. Once per `--export`. The native project writer takes no options. The glTF/VRM exporter takes `{"meta":{...}}` (VRM 1.0 meta). The MMD exporter takes `scale`, `encoding`, `allow_pmx21`, `skeleton` and `clip` (ADR-0064). The Alembic exporter takes `clip` (index, `-1` = rest pose, default 0) and `fps` (default 0 = the clip's rate, else 30) (ADR-0065). |
| `--profile` | `<name\|file>` | Export profile for every `--export`: `generic`, `unity`, `unreal`, `godot`, `web`, a saved preset name, or a `.json` preset file. Once per run; needs an `--export`. See [Export profiles](#export-profiles---profile). |
| `--export-profile` | `<name\|file>` | Export profile for the preceding `--export` (or `--target`), instead of `--profile`. Must follow an `--export` or `--target`. Once per `--export`. |
| `--list-profiles` | none | List the built-in profiles and the saved presets with their rules, and exit. |
| `--round-trip` | `<file>` | Export to `<file>`, import it back and list what changed. Repeatable. |
| `--force` | none | Export even when the pre-flight report has errors. Without it, the host blocks such an export before anything is written. |
| `--plugin-dir` | `<dir>` | Load plugin packages from `<dir>`. Repeatable. |
| `--plugins-root` | `<dir>` | Plugin store whose enabled packages load. Default: `<user data>/plugins`. |
| `--allow` | `<plugin-id>:<cap>` | Approve a declared capability for a package plugin in this run. Repeatable. The capabilities are `read_files` and `write_files`. |
| `--report` | `text` or `json` | Report format on stdout. Default `text`. |
| `--report-file` | `<file>` | Also write the JSON report to `<file>`. |
| `--list-plugins` | none | List registered plugins and exit. |
| `--headless` | none | Accepted for pipeline compatibility. It changes nothing. |
| `-h`, `--help` | none | Show the help and exit with code 0. |
| `-V`, `--version` | none | Print `bonewrite <version>` and exit with code 0. |

Notes:

- Built-in formats: glTF 2.0 and GLB, FBX and BVH (import and export, with skeletons;
  BVH without meshes), OBJ, STL and PLY (import and export, mesh only), COLLADA DAE (import
  1.4.1 and 1.5, export 1.4.1; with skins, morphs, matrix and morph-weight animation clips, ADR-0060), 3MF (import and
  export; meshes in millimetres, components, build items, base materials and base-colour textures, ADR-0060) and USD (import `.usd`, `.usda`,
  `.usdc` and `.usdz`, export `.usda`, `.usdc` and `.usdz`, with UsdSkel skeletons, skins, blend shapes, clips and materials;
  binary USDC versions 0.4.0 to 0.13.0, others rejected with `USD_USDC_VERSION_UNSUPPORTED`, ADR-0058, ADR-0075) and URDF / SDF (import `.urdf`, `.sdf` and
  `.world`, export `.urdf` and `.sdf`; links as bones, joints as constraints, visuals bound rigidly;
  import option `package_paths`, export option `mesh_uri_prefix`, ADR-0059) and Alembic (import and export, Ogawa `.abc`:
  transforms, meshes, UVs, normals, face sets, point caches as one sample or as blend shapes; import options `frame`,
  `up_axis`, `point_cache`; HDF5 archives are rejected with `ABC_HDF5_UNSUPPORTED`, ADR-0063; export writes a mesh
  cache: one clip baked with skinning, blend shapes and constraints into per-frame points and normals under animated
  transforms, no skeleton (`ABC_SKELETON_BAKED`); export options `clip` and `fps`, ADR-0065) and MMD (import
  `.pmx` 2.0/2.1, `.pmd` and `.vmd`: skeleton, skin, morphs, IK as CCD, append bones as drivers, VMD motion as one clip;
  import options `scale` (metres per unit, default 0.08) and `model` (the model a `.vmd` animates, relative to it), ADR-0061;
  export `.pmx` (PMX 2.0) and `.vmd` (one clip, 30 fps, linear keys, Shift-JIS names cut at 15 bytes), chosen by the extension;
  export options `scale`, `encoding` (`utf-16le` or `utf-8`), `allow_pmx21` (write 2.1 when the scene has 2.1 data), `skeleton`
  and `clip`, ADR-0064) and
  X3D / VRML (import only, `.x3d`, `.x3dv`, `.x3dj`, `.wrl` and gzip `.x3dz`, `.x3dvz`, `.wrz`: meshes, materials, textures,
  DEF/USE instances, Inline, HAnim skeletons and skins, interpolator animation; no import options; binary `.x3db` and VRML 1.0
  are rejected with `X3D_BINARY_UNSUPPORTED` / `X3D_VRML1_UNSUPPORTED`, ADR-0062) and Blender (import only, `.blend` from
  Blender 2.80 to 5.x, plain, gzip or zstd, read by an in-house reader without running Blender: objects, meshes, UV maps,
  colour attributes, materials and images, armatures, skins, shape keys, actions as clips, bone constraints; import options
  `apply_unit_scale` and `animations`; modifiers, drivers and linked libraries are reported, ADR-0068).
  `bonewrite --list-plugins` shows what is registered on your machine, including installed plugins. See
  `docs/FORMAT_CAPABILITY_MATRIX.md` for what each format carries.
- A `.bonewrite` file as `--import` or `--export` is handled by the native project code,
  not by a plugin.
- Plugin packages load in this order: built-ins, then `--plugin-dir` packages, then the
  enabled packages of the plugin store.
- `--allow` approves a capability only for this run. To keep an approval, use
  `bonewrite plugin approve`.

## Merging skeletons: `--merge-skeletons`

| Flag | Argument | Meaning |
|---|---|---|
| `--merge-skeletons` | none | Right after import (before `--place-on-grid`), make skeletons that are the same rig one skeleton (ADR-0072). Bones are the same when their name paths, rest/bind transforms and properties match; each mesh keeps its own inverse bind matrices. |

- A merge that would change an animation or a bone (different keys on a shared bone,
  different transforms or properties, a different world transform, duplicate path
  names) is skipped and listed with its reason. Nothing is changed in that case.
- glTF and VRM skins that list the same joint nodes are merged by the importer already;
  `--import-options '{"merge_skeletons":false}'` keeps one skeleton per skin.
- The JSON report has a `merge_skeletons` section: `ok`, `applied`, `skeletons_before`,
  `skeletons_after`, `bones_unified`, `merged` and `skipped` (each with `code` and
  `reason`). A failure is exit code `10`.

## Reusing a rig: `--fit-skeleton`, `--save-skeleton` and `--save-template`

| Flag | Argument | Meaning |
|---|---|---|
| `--fit-skeleton` | `<file.bwskel>` | After `--merge-skeletons` and `--place-on-grid`, before automation: add the skeleton saved in the file and fit it to the imported model (ADR-0073). Once per run. Works per input in a batch. |
| `--fit-options` | `<json>` | Options for `--fit-skeleton`. Checked when the arguments are read (a bad value is exit code `2`). Needs `--fit-skeleton`. |
| `--transplant` | `<file>` | After `--merge-skeletons`, `--place-on-grid` and `--fit-skeleton`, before automation: replace the scene's skeleton with the first skeleton of this file (any registered importer: a human-muscle-rig GLB, a `.bonewrite` project, ...). Fitted onto the combined mesh bounds: a +Z-facing source is flipped to -Z, scaled to the mesh height and grounded (run-15). Every mesh is rebound with automatic weights, the source's clips are retargeted 1:1 (the fit preserves bone ids) and its glTF attribution is carried over. Once per run. Works per input in a batch. |
| `--add-ribcage` | | After `--merge-skeletons` and `--place-on-grid`, before `--fit-skeleton` and `--transplant`: add rib bones to the first skeleton, read from its skinned body's own rib pieces (the `bone*` material when there is one). Each lateral piece beside a spine bone becomes a chain of three bones along its curve, `rib_NN_l` -> `rib_NN_mid_l` -> `rib_NN_end_l` (and `_r`; numbered top down, the chain parented to that spine bone); the midline piece in front becomes `sternum`, and the collarbone roots (`girdle_l` / `girdle_r`) are hung on it with their clip keys converted, so posed bones do not move. The pieces and their cartilage are weighted rigidly to the new bones. A glTF attribution gets a change note in the asset's `extras.modifications`. Fails (exit code `10`, like the other automation steps) without a skinned spine, without rib pieces, or when the skeleton already has ribs. Once per run (ADR-0081). |
| `--add-soft-tissue` | | After `--transplant`: add soft-tissue jiggle bones to the skeleton of the first skinned mesh, a humanoid (hips, neck, upper and lower legs, upper arms, by their VRM humanoid names or naming conventions). `breast_l` / `breast_r` under the chest bone, `glute_l` / `glute_r` under the pelvis and `belly` under the lower spine: each sits inside its soft mass, halfway between the skin's apex and the trunk bone, and points out of it. The mass is found on the mesh and sized from the skin's outline, all relative to the body (no fixed distances), facing the way the feet point. Each bone takes a smooth share of the trunk weight over its mass, fading to nothing at the rim, at the bone's head and (for a pair) at the midline. Limb and muscle-helper weights are untouched. Each gets a `spring` constraint (no gravity; about 4.5 to 5.5 bounces a second), which exports bake into every clip. A glTF attribution gets a change note. Fails (exit code `10`) without a skinned humanoid, or when the skeleton already has soft-tissue bones. Once per run (ADR-0082). |
| `--save-template` | `<id\|file.toml>` | After every other step, save the rig as a template (`bonewrite.template/1`). A path ending in `.toml` is written as given; otherwise the value is an id and the file is `<user data>/templates/<id>.toml`, which Studio lists in Workflows > Templates. Not available in a batch. |
| `--save-skeleton` | `<file.bwskel>` | After every other step, save a skeleton with its rig data, the box of the mesh it is bound to and its facing (`.bwskel` 1.3), the same file Studio's **Save skeleton** writes and `--fit-skeleton` reads. The fitted skeleton when `--fit-skeleton` ran, else the first skeleton. Not available in a batch. |

`--fit-options` keys (all optional):

| Key | Type | Default | Meaning |
|---|---|---|---|
| `meshes` | array of names or ids | every visible mesh with triangles that is not skinned | The target model. |
| `scale` | `"uniform"` or `"per_axis"` | `"uniform"` | One factor from the source's tallest dimension, or one factor per axis. |
| `landmarks` | `{ "joint": [x, y, z] }` | none | World positions where joints go exactly. `"bone"` is the head of a bone, `"bone#tail"` its tail. The other joints follow by inverse-distance weighting. |
| `forward` | `[x, y, z]` | the skeleton's own facing | The direction the model faces; the skeleton is turned about Y to match. |
| `snap_to_volume` | boolean | `true` | Move deforming joints that end up outside the mesh back inside. |
| `mirror` | boolean | `true` | On a mirror-symmetric model, mirror placed landmarks to their partners. |
| `bind` | boolean | `false` | Bind the target meshes with automatic weights, in the same undo step. |

- The size comes from the source mesh box stored in the `.bwskel` file (version 1.2). An older file has no
  box; the fit uses the bone box and says so in `assumptions`.
- `--save-template` saves the fitted skeleton when `--fit-skeleton` ran (its landmarks, or the default
  landmark joints, become the template's landmarks), else the first skeleton. If `--fit-skeleton` failed,
  nothing is saved. What a template cannot carry is listed in `notes`.
- The JSON report has a `fit_skeleton` section: `ok`, `applied`, `file`, `skeleton`, `skeleton_name`,
  `targets`, `scale`, `scale_mode`, `turn_degrees`, `source_bounds`, `source_bounds_from` (`file`,
  `skinned_meshes` or `bones`), `target_bounds`, `landmarks`, `mirrored_landmarks`, `landmark_error`,
  `straightened`, `facing`, `arms` (per side: `side`, `source_degrees`, `target_degrees`,
  `rotated_degrees`, `confidence`, `shoulder_offset`, `reader`: `outward` or `hanging`), `limbs` (other limbs turned to the model's, ADR-0073:
  `bone` (the limb's root), `source_direction`, `target_direction`, `rotated_degrees`,
  `confidence`), `projected`, `outside`, `symmetric`, `symmetry_plane`, `symmetry_confidence`,
  `symmetry_violations`, `scaled`, `bound`, `assumptions`, `warnings` and `load_report`. A
  `save_template` section has `ok`, `path`, `id`, `name`, `modules`, `landmarks`, `max_joint_error`
  and `notes`. A `save_skeleton` section has `ok`, `path`, `skeleton`, `name`, `bones`, `source_bounds`
  (whether the mesh box was stored), `facing` (`forward`, `from`, `confidence`, `evidence`, or null),
  `notes` and `report`. If `--fit-skeleton` failed, neither saves anything. A failure of any of them is
  exit code `10`.

```
bonewrite --import model.fbx --fit-skeleton biped.bwskel --fit-options '{"bind": true}' --export rigged.glb
bonewrite --import model.fbx --fit-skeleton biped.bwskel --fit-options '{"landmarks": {"hand.L": [0.71, 1.38, 0.02]}}' --save-template my_biped
bonewrite --import "models/*.obj" --fit-skeleton biped.bwskel --target glb --out-dir rigged
bonewrite --import rigged_hero.fbx --save-skeleton hero.bwskel
```

## Placement: `--place-on-grid`

| Flag | Argument | Meaning |
|---|---|---|
| `--place-on-grid` | none | Right after import, before any automation and export, move the whole scene so its rest pose stands on the grid: the lowest drawn point at y = 0, the bounds centred on the origin in x and z (ADR-0067). |

- **What is measured.** The rest pose as the Studio draws it: visible meshes deformed by
  the rest pose with their default morph weights, and the bones. Meshes decide the
  placement; a scene with no mesh is placed by its bones.
- **What moves.** Every root node, the root bones of skeletons that no node carries,
  the translation keys of those roots, world-space constraint points and paths, and the
  symmetry plane where it is in world space. Everything moves by the same offset, so the
  model and every clip look exactly the same, only somewhere else. Vertices, skins and
  rotation keys are not changed.
- **Report.** The text report prints `placed on grid: moved by (x, y, z) m` and any notes
  (data Bonewrite keeps but cannot read, such as unknown constraint records). The JSON
  report has `place_on_grid`: `{ "ok", "applied", "options": "ground_and_center",
  "offset", "bounds_before", "bounds_after", "notes" }`. A scene that is already on the
  grid reports `"applied": false` and an offset of zero.
- **Exports.** The exported files carry the move. A glTF export of a skinned mesh whose
  root node moved may report `GLTF_SKIN_REROOTED`: the placement is written into the
  root joints, and the deformed result is unchanged.
- **Failure.** A scene with nothing drawn (`PLACE_EMPTY`), a node hierarchy cycle
  (`PLACE_NODE_CYCLE`), a skin on a skeleton that no node shows (`PLACE_UNSHOWN_SKIN`)
  or two clips with the same name whose root keys would move (`PLACE_CLIP_NAME_DUPLICATE`)
  is refused: nothing moves, the run exits with code 10 and the exports still run.

## Automation: `--propose` and `--apply`

| Flag | Argument | Meaning |
|---|---|---|
| `--propose` | `<list>` | Run automation analysers and print the proposals. `all`, or a comma list of `symmetry`, `skeleton`, `humanoid`, `rigid`, `weights`. |
| `--apply` | `<proposal-id>` | Apply this proposal before exporting. Repeatable, applied in order. The analysers run again after each one, so a later `--apply` can name a proposal that only exists once an earlier one is in place. Implies `--propose all` when `--propose` is absent. |
| `--suggest` | `<file.json>` | Add a skeleton suggestion written by an external rigger you ran yourself (`bonewrite.suggestion/1`, see `SUGGESTION_JSON.md`) as the proposal `skeleton.learned`. Its confidence is measured by Bonewrite; the model's own is only recorded. The file is read locally, at most 64 MiB; nothing is fetched. Given once. Implies `--propose all` when `--propose` is absent. A problem with the document is listed as "not proposed: learned" with its JSON path and does not fail the run; a file that cannot be read is exit code 10. |
| `--suggester` | `<plugin-id>` | Get the suggestion from an installed suggester plugin (plugin `api_version` 4, kind `suggester`, see `PLUGIN_GUIDE.md`) instead of a file. The plugin runs only in `bonewrite-worker`, never in this process, on the mesh the analysers use (the first mesh with triangles). Its JSON goes through exactly the same checks as a `--suggest` file, and a suggestion for another mesh is refused. A crash, timeout or error of the plugin is reported (`WORKER_CRASHED`, `WORKER_TIMEOUT`, ...) and gives exit code 10. Given once; cannot be combined with `--suggest`. Implies `--propose all`. |
| `--suggester-options` | `<json>` | Options for `--suggester`, validated against the plugin's schema. File options the manifest lists in `[suggester] path_options` must exist; the plugin may read their folder (with its `read_files` approval). Needs `--suggester`. |
| `--use-suggested-weights` | | With `--suggest` or `--suggester`: once `skeleton.learned` is applied, also propose the suggestion's own weights as `weights.learned`. They are checked with `check_skin`; rejected ones are named with `LEARNED_WEIGHTS_REJECTED` on `weights.auto`. Needs `--suggest` or `--suggester`. |

Proposal ids in 1.10.0: `symmetry.plane`, `skeleton.curve`, `humanoid.biped`, `rigid.parts`,
`weights.auto`, and with `--suggest` or `--suggester`: `skeleton.learned`, `weights.learned`. An analyser that
has nothing to propose is listed as "not proposed" with its reason. Which proposals exist
depends on the mesh, so read the printed ids first.

Applied proposals change the scene that is then exported or round-tripped.
If an `--apply` fails (unknown id, or the proposal does not apply), the run reports
exit code 10, keeps the proposals applied before it, and still performs the exports.

## Animation: `--animate`

| Flag | Argument | Meaning |
|---|---|---|
| `--animate` | `<list>` | Bake procedural motions into animation clips, after any `--apply` and before exporting. `auto`, or a comma list of `idle`, `walk`, `run`, `jaw_test`, `wing_flap`, `tail_sway`, `wheel_spin`, `hinge_sweep`, `twist`, `bend`. Each motion gives one clip named after it, and a clip with the same name is replaced. |
| `--fps` | `<n>` | Keys per second for `--animate`, 1 to 240. Default 30. |
| `--loops` | `<n>` | Whole loops per clip for `--animate`, 1 to 100. Default 1. |

- **Choosing motions.** Motions follow bone roles, not bone names. `auto` bakes the first of `walk`, `tail_sway`, `wing_flap`, `wheel_spin`, `hinge_sweep` and `idle` that applies to the rig.
- **What a key holds.** Keys are absolute local bone transforms with constraints already applied. The last key closes the loop, so the clip loops seamlessly.
- **Requirements.** The scene needs a skeleton: rig it first, for example with `--apply skeleton.curve --apply weights.auto`.
- **Failure.** If any motion does not apply, nothing is added, the run exits with code 10 and the exports still run.
- **Formats.** glTF/GLB and FBX keep the clips. For other formats, the export report says what was dropped.
- **Errors.** `--fps` and `--loops` without `--animate` are usage errors, and so is listing a motion twice.

## Retargeting: `--retarget` and `--resample`

| Flag | Argument | Meaning |
|---|---|---|
| `--retarget` | `<file>` | Transfer one clip of this motion file onto the imported scene's skeleton, after any `--animate` and before exporting. Any registered importer (BVH, glTF/GLB, FBX, ...) or a `.bonewrite` project. Once per run. |
| `--retarget-options` | `<json>` | Options for `--retarget` (all optional, see below). Checked when the arguments are read: a bad value is a usage error. |
| `--resample` | `<fps>` | Resample every clip of the scene at this many keys per second, 1 to 240, after `--retarget`. |

Options of `--retarget-options` (the MCP tool `retarget` takes the same object as `options`):

| Key | Default | Meaning |
|---|---|---|
| `clip` | first clip that animates bones | Name of the source clip. |
| `map` | automatic | `{ "target bone": "source bone" }`. `null` keeps a target bone unmapped. A source name may leave out its `ns:` or `ns|` prefix (`"LeftArm"` finds `mixamorig:LeftArm`) when only one bone matches. |
| `fps` | the source keys | Keys per second of the new clip, 1 to 240. Without it, the new clip has a key at every time any source channel has one. |
| `in_place` | `false` | Remove the horizontal root motion; the root keeps its height motion. |
| `root_scale` | hip-height ratio | Scale on the root motion instead of target hip height / source hip height. |
| `copy_translations` | `false` | Also move non-root bones (scaled like the root). |
| `align_rest` | `true` | Align different rest poses (a T-pose source on an A-pose target). |
| `source_rest` | `"rest"` | `"first_frame"`: the motion's first frame is its reference pose, matched to the target's rest pose. |
| `source_skeleton`, `target_skeleton` | the clip's skeleton, `0` | Skeleton indices. |
| `name` | the source clip's name | Name of the new clip. A clip with that name is replaced. |

- **Bone map.** Target bones are matched, in this order: the `map` option; the same
  humanoid name (`standard_map`, for example from the biped template) on both bones; known
  naming conventions (Mixamo `mixamorig:LeftArm`, BVH `LeftUpLeg`, Unreal `upperarm_l`,
  Blender `upperarm.L` all become VRM humanoid names); the same name and side after the
  namespace is removed; the bone joining the mapped legs (hips) or shoulders (chest); the
  same name without trailing digits (`spine_02` and `Spine`). Each source bone is used once.
- **What a key holds.** Each mapped bone gets the source bone's world rotation change from
  its rest pose. Unmapped target bones keep their rest pose. The root (the hips) follows
  the source hips, scaled by the hip-height ratio and converted to metres. Keys are linear.
- **Foot locking** (ADR-0071, off by default). `"foot_lock": true`, or an object, which also
  turns it on unless it has `"enabled": false`. The object's keys, all optional:
  - `effectors`: `left_foot`, `right_foot`, `left_hand`, `right_hand`; default both feet.
  - `height` and `speed`: the contact thresholds, in leg lengths and leg lengths per
    second; defaults 0.05 and 0.5.
  - `release`: hysteresis factor, default 2.
  - `min_contact`: seconds, default 0.1.
  - `blend_frames`: 0 to 60, default 3.
  - `ground`: world Y; default the lowest rest joint.

  Feet in contact are pinned to their mean position with two-bone IK and baked as keys.
  `result.foot_lock` lists, per effector, `contacts`, `frames_locked`, `frames_blended`,
  `max_correction`, `clamped_frames`, `slide_before` and `slide_after`. The report has
  `RETARGET_FOOT_LOCKED`, `RETARGET_FOOT_LOCK_SKIPPED` and `RETARGET_FOOT_LOCK_CLAMPED` (the
  leg cannot reach; the pelvis is not lowered). Example:
  `--retarget-options '{"foot_lock": {"blend_frames": 4}}'`.
- **Facing and sides.** The two characters' frames (left, up, forward) are lined up first,
  so a target that faces another way, or whose `.L` side lies where the source's right is,
  still walks towards its toes with each left bone driving its left-labelled bone
  (`RETARGET_FRAME_MATCHED`, which says "mirrored" when the sides are swapped). Forward
  comes from the toes, else the source's travel or knee bend; when it has to be assumed
  the report says so (`RETARGET_FACING_ASSUMED`).
- **IK and constraints.** IK target and pole bones that nothing maps are keyed to follow
  the retargeted chains, so the IK reproduces the transferred pose
  (`RETARGET_IK_TARGETS_FOLLOW`). Other enabled constraints on moved bones still apply on
  top of the clip and are listed (`RETARGET_CONSTRAINTS_ACTIVE`).
- **Report.** The JSON document has `retarget` (`motion`, `plugin`, `ok`, `import_report`,
  `report`, `result` with the bone map) and `resample` (`ok`, `fps`, `clips`). Every entry
  that was not carried has a `RETARGET_*` or `RESAMPLE_*` code, for example
  `RETARGET_TARGET_UNMAPPED`, `RETARGET_SOURCE_UNMAPPED`, `RETARGET_CHANNELS_IGNORED` and
  `RETARGET_NO_CONTACT_SOLVE`.
- **Failure.** If the motion cannot be read, nothing maps, or an option names an unknown
  bone (`RETARGET_MAP_NAME_UNKNOWN`), nothing is added, the run exits with code 10 and the
  exports still run.
- **Errors.** `--retarget-options` without `--retarget` is a usage error. `--retarget` and
  `--resample` need an `--import`.

## Export profiles: `--profile`

An export profile prepares a copy of the scene for a game engine or the web just before
each `--export` (ADR-0057). The imported scene is not changed, so `--round-trip` and
the other exports of the run see it as it was. Every change is a `PROFILE_*` entry
of the profile's report (`operation` `export_profile`, `adapter` `profile:<name>`). In text
mode that report is printed before the export report.

| Profile | Format | Rules |
|---|---|---|
| `generic` | follows the extension | none (the scene is written unchanged) |
| `unity` | `.fbx` | deform bones only, at most 4 influences per vertex, normalised weights, Unity Humanoid check (15 bones) |
| `unreal` | `.fbx` | deform bones only, a single root bone (`root` added when needed), at most 8 influences, normalised weights |
| `godot` | `.glb` | deform bones only, at most 8 influences, normalised weights, `SkeletonProfileHumanoid` bone names, its 17 required bones checked, `:` and `/` in bone names become `_` |
| `web` | `.glb` | deform bones only, at most 4 influences (one `JOINTS_0` set), normalised weights |

- `--profile <spec>` applies to every `--export`; `--export-profile <spec>` after an
  `--export` applies to that one only and wins over `--profile`.
- `<spec>` is a built-in name, the name of a preset in `<user data>/export-profiles`
  (`<name>.json`), or the path of a preset file (anything ending in `.json` or containing
  a path separator). An unknown name or an invalid preset is a usage error (exit code 2)
  whose message has the code `PROFILE_NOT_FOUND` or `PROFILE_INVALID` and names the
  known profiles or the bad field.
- The output path is used as given. If its extension is not the profile's format the
  report warns `PROFILE_FORMAT_MISMATCH`. The profile's `exporter` and `export_options`
  are used only when `--exporter` and `--export-options` are not given.
- A profile report with errors (for example `PROFILE_MULTIPLE_ROOTS` from a preset with
  `"single_root": "require"`) blocks that export: nothing is written and the exit code is 4,
  unless `--force` is given.
- Units and axes are not converted: FBX files are written in metres, +Y up, and glTF is
  always metres, +Y up. `PROFILE_IMPORT_SETTINGS` names the engine's import settings.

Report codes: `PROFILE_APPLIED`, `PROFILE_BONE_REMOVED`, `PROFILE_RIG_DATA_REMOVED`,
`PROFILE_NONDEFORM_BONE_KEPT`, `PROFILE_ANIMATION_CHANNELS_DROPPED`,
`PROFILE_ANIMATION_REPARENTED`, `PROFILE_ANIMATION_APPROXIMATED`,
`PROFILE_EXPRESSION_BONES_DROPPED`, `PROFILE_CONSTRAINT_REMOVED`, `PROFILE_ROOT_ADDED`,
`PROFILE_MULTIPLE_ROOTS`, `PROFILE_BONE_RENAMED`, `PROFILE_NAME_CONFLICT`,
`PROFILE_NAME_SANITIZED`, `PROFILE_HUMANOID_UNKNOWN`, `PROFILE_DUPLICATE_BONE_NAMES`,
`PROFILE_UNITY_HUMANOID_MISSING`, `PROFILE_GODOT_HUMANOID_MISSING`,
`PROFILE_HUMANOID_UNMAPPED`, `PROFILE_INFLUENCES_TRIMMED`,
`PROFILE_NON_NORMALIZED_WEIGHTS`, `PROFILE_UNWEIGHTED_VERTICES`,
`PROFILE_CONSTRAINTS_UNSUPPORTED`, `PROFILE_FORMAT_MISMATCH`, `PROFILE_IMPORT_SETTINGS`,
`PROFILE_RESAMPLE_SKIPPED`, `PROFILE_TRANSFORM_FAILED`. The preset file format is in the
user guide ("Export profiles").

The `profile` record of an export has `changes`: `removed_bones` (`{ "skeleton", "bone",
"reason" }`), `renamed` (`{ "skeleton", "from", "to" }`), `renamed_nodes`, `added_roots`,
`removed_constraints`, `dropped_channels`, `trimmed_vertices`, `normalized_vertices` and
`resampled_clips`.

## Batch export: `--target`

A batch export writes every input to every target in one run (ADR-0069). Each input is
imported into a fresh scene, the per-input steps run on it exactly as in a single run
(`--place-on-grid`, `--propose`/`--apply`/`--suggest`/`--suggester`, `--animate`,
`--retarget`, `--resample`), and each target is exported through the same export path,
export profiles and fidelity reports as `--export`. Studio's "Export all" and the MCP
`batch_export` tool use the same code.

```
bonewrite --import characters/ --target glb --export-profile godot --target fbx --export-profile unity --out-dir build --report json
bonewrite --import "scans/*.glb" --import extra/robot.fbx --target usda --profile web --out-dir out --name-pattern "{profile}/{name}.{ext}"
bonewrite --import hero.glb --targets engines --out-dir out --overwrite
```

| Flag | Argument | Meaning |
|---|---|---|
| `--import` | `<file\|dir\|glob>` | Repeatable. A folder gives the files directly in it that an importer reads (by extension, plus `.bonewrite`, `.zip` and `.rar` archives); a file name with `*` or `?` (only in the last part of the path) matches files in its folder. A folder or pattern that matches nothing is a usage error. Inputs are processed sorted by path, each once. |
| `--target` | `<format>` | Export every input as this file extension (`glb`, `fbx`, `usda`, `bonewrite`, ...). Repeatable. `--exporter`, `--export-options` (a JSON object) and `--export-profile` after a `--target` apply to that target. `--profile` is the profile of every target that has none. |
| `--targets` | `<name\|file>` | Start from a saved target list: a preset name in `<user data>/export-targets`, a `.json` file (`bonewrite.export-targets/1`), or the list stored in a `.bonewrite` project (the one Studio's Export panel edits). `--target` adds to it; `--out-dir` and `--name-pattern` replace its folder and pattern. Once per run. |
| `--out-dir` | `<dir>` | Folder for the outputs; created if missing. Required unless the `--targets` list has one. |
| `--name-pattern` | `<pattern>` | Output path under `--out-dir`. Placeholders: `{name}` (input file stem), `{profile}` (export profile name, or `none`), `{ext}` (the target format). Default `{name}_{profile}.{ext}`. Sub-folders are allowed (`{profile}/{name}.{ext}`) and created; an absolute path, `..`, an unknown placeholder or a name that does not end in `.{ext}` is a usage error. |
| `--overwrite` | none | Replace outputs that already exist. Without it an existing output is not touched: it is reported as `exists` and the exit code is 4. (`--export` in a single run always replaces its file, as before.) |

Rules:

- `--export` and `--round-trip` are usage errors in a batch export; `--out-dir`,
  `--name-pattern` and `--overwrite` are usage errors outside one.
- An unknown export profile, target-list preset or pattern is a usage error (exit code 2)
  before anything is read.
- One failing input or target never stops the others. Every input x target is reported
  with one of the statuses `written`, `failed` (the export failed, or its path collides
  with an earlier output), `blocked` (the export profile reported errors; `--force` writes
  anyway), `exists` (not replaced without `--overwrite`), `skipped` (the input did not
  import) or `cancelled` (Studio only).
- Two outputs that would get the same path (for example the same input to two `glb`
  targets with `{name}.{ext}`): the later one fails, the earlier one is written.
- A project's export target list is Bonewrite project data: it is written only into
  `.bonewrite` outputs. Other formats report `EXPORT_TARGETS_NOT_WRITTEN` (Dropped, Info).
- Exit code: inputs are checked in order; the first input that did not import gives 3, a
  failed per-input step 10, an output that was not written 4. Then a plugin package that
  failed to load gives 5 and an unwritable `--report-file` 6.
- Text mode prints `input <n>/<total>: <path>`, the import report, each output's profile and
  export reports with a line `target <n> (.<format>, profile <name>): <status> <path>`, and a
  final line `batch: <inputs> input(s) (<failed> failed), <targets> target(s): <written> written, <not written> not written`.

The JSON report has a `batch` object instead of `import` and `exports`:

| Key | Content |
|---|---|
| `schema` | `bonewrite.batch-report/1` |
| `output_dir`, `pattern`, `overwrite`, `force`, `cancelled` | The run's settings |
| `inputs` | One per input: `{ "path", "name", "ok", "plugin", "error", "import_report", "steps", "steps_ok", "outputs" }`. `steps` holds the per-input step records (`place_on_grid`, `automation`, `suggester`, `animation`, `retarget`, `resample`) when any ran. |
| `inputs[].outputs` | One per target: `{ "target" (1-based), "format", "profile", "path", "status", "plugin", "counts", "error", "profile_step", "report" }`. `counts` = `{ "read", "converted", "approximated", "dropped", "warning", "error" }` over the profile and export reports; `profile_step` = `{ "name", "engine", "report", "changes" }`. |
| `summary` | `{ "inputs", "inputs_failed", "targets", "outputs", "written", "failed", "cancelled" }` |

## Batch inspection

A folder, a `*`/`?` pattern or several `--import` values without any `--target` or
`--targets` import every input and report it, and write nothing: the smallest form of
the batch run above (ADR-0069 runs with no target; ADR-0070).

```
bonewrite --import downloads/ --report json
bonewrite --import "scans/*.zip" --place-on-grid
```

- Inputs are collected exactly as in a batch export (`.zip` archives included); each is
  imported into a fresh scene and the per-input steps (`--place-on-grid`, `--propose`, ...)
  run on it.
- `--out-dir`, `--name-pattern`, `--overwrite`, `--profile`, `--export`, `--round-trip` and
  `--zip-entry` are usage errors.
- The JSON report is the same `batch` object with `summary.targets` 0 and empty `outputs`.
  Text mode ends with `inspection: <inputs> input(s) read (<failed> failed); no target, nothing written`.
- Exit code: the first input that did not import gives 3, a failed per-input step 10.

## Model archives (`.zip`)

A `.zip` or `.rar` given to `--import` (also in a folder, a batch, Studio and the MCP tools)
is opened as a model download: a model file plus its textures and sidecars (ADR-0070;
RAR: ADR-0077). Everything below holds for both; the report codes keep the `ZIP_` prefix.

```
bonewrite --import robot.zip --export robot.glb
bonewrite --import robot.zip --zip-entry source/robot_rigged.fbx --report json
```

- **Which model.** Without `--zip-entry` the archive rule picks one, by (1) format: rigged
  formats first (`.bonewrite`, glb, gltf, vrm, fbx, blend, dae, pmx, pmd, usdz, usdc, usda, usd),
  then other scene formats and plugin formats (abc, x3d, wrl, urdf, sdf, ...), then geometry or
  motion only (obj, ply, stl, 3mf, bvh, vmd); (2) the shallowest folder; (3) a file named
  `scene.*`; (4) the order of that list; (5) the path. The import report starts with
  `ZIP_ENTRY_IMPORTED` (the entry, and that the rule or the caller chose it) and
  `ZIP_OTHER_MODELS` lists the models that were not imported.
- **Sidecars.** The model's archive level is extracted into a private temporary folder, so
  `.bin`, `.mtl` and texture files resolve as they would next to a file on disk. Images the
  importer still did not find are taken from anywhere in the archive by file name (ignoring
  case; `ZIP_IMAGES_FROM_ARCHIVE`). The folder is deleted when the import ends; image bytes
  are kept in the scene, so a saved project does not need the archive.
- **Nested archives.** Up to two levels of `.zip` or `.rar` inside the archive are opened (entries shown as
  `outer.zip!/inner.rar!/path`; a nested RAR is read as one volume); deeper ones (`ZIP_SKIPPED_NESTED_DEPTH`), and `.7z`/`.tar`/... are skipped and reported.
- **RAR.** RAR 4 and RAR 5 archives (read with `rar-reader`), a `.rar` named `.zip` included. A multi-volume set
  is opened from its first volume, with the others beside it. Encrypted file lists refuse the archive
  (`ZIP_ENTRY_ENCRYPTED`); entries RAR cannot decode here (RAR 1.5–2.x compression, damaged data, a bad
  checksum) are reported as `ZIP_EXTRACT_FAILED` and no partial file is kept.
- **Safety.** An entry with `..`, an absolute path or a drive letter refuses the whole archive
  (`ZIP_UNSAFE_PATH`, nothing extracted). Symbolic links, hidden and `__MACOSX` entries,
  programs and scripts (`.exe`, `.dll`, `.bat`, `.ps1`, `.sh`, `.py`, `.js`, ...), encrypted
  entries, compression other than stored/deflate (ZIP) or what RAR 4/5 use, names Windows cannot store and duplicate
  names (ignoring case; the first one wins) are skipped and reported (`ZIP_SKIPPED_*`).
  Nothing from an archive is ever run.
- **Limits.** At most 20,000 entries, 2 GiB uncompressed in total, 1 GiB per entry, 512 MiB per
  nested archive (1 GiB for all nested archives held in memory, `ZIP_LIMIT_NESTED_MEMORY`) and a 200:1 compression ratio for entries over 1 MiB (`ZIP_LIMIT_*`). The
  inflated bytes are counted too, so a header that lies does not help.
- **Errors.** An encrypted model (`ZIP_ENTRY_ENCRYPTED`), an archive without a model file
  (`ZIP_NO_MODEL`), an unknown `--zip-entry` (`ZIP_ENTRY_NOT_FOUND`, the models are listed) and
  a refused archive are import failures (exit code 3) with a report.
- Non-UTF-8 entry names are decoded as code page 437 and reported (`ZIP_NAMES_NOT_UTF8`).
  `source_metadata.source_path` of the scene is `<archive>!/<entry>`.

## Textures in nearby folders

When a model file is imported (`--import`, every file of a batch, Studio, the MCP tools) and
its importer leaves images without pixels (the texture is not next to the model), Bonewrite
looks for them by file name, ignoring case (ADR-0076):

1. in the model's folder and its subfolders, up to 3 levels deep;
2. in folders beside the model's folder named `textures`, `texture`, `tex`, `maps`, `images` or
   `materials` (any case), up to 3 levels deep. This covers the Sketchfab layout
   `source/model.fbx` + `textures/`.

The first place with the name wins, then the shallowest file, then the path. The report adds
`TEXTURES_FOUND_NEARBY` (each image and the path it came from, relative to the model's
folder), `TEXTURE_UNREADABLE` and, when the walks stop after 5,000 files and folders,
`TEXTURE_SEARCH_LIMIT`. Links and junctions are not followed, hidden files are skipped, and
only image files are read (at most 256 MiB each, 1 GiB per import). Projects and models
inside a `.zip` are not searched (an archive's own images are used instead). The importer's
own missing-image entries stay in the report above these.

## Reports and JSON output

### Text (default)

For each step the CLI prints a one-line summary and one line per entry:

```
import report (bonewrite.gltf@0.1.0): Read=0 Converted=1 Approximated=0 Dropped=0 Warning=0 Error=0
  [Converted/Info] BONE_LENGTH_DERIVED: glTF has no bone lengths; ...
```

Errors and warnings about the run go to stderr, prefixed `error:` or `warning:`.

### JSON (`--report json`, and `--report-file`)

With `--report json`, stdout holds one JSON document and nothing else. `--report-file`
writes the same document to a file whatever the stdout format is.

Top-level keys of a conversion run:

| Key | Type | Content |
|---|---|---|
| `tool` | string | `bonewrite` |
| `version` | string | Program version |
| `plugin_load_failures` | array | `{ "path", "error" }` for each package that failed to load |
| `import` | object | `{ "path", "plugin", "ok", "report" }`. On failure: `{ "path", "ok": false, "error", "report" }` (`report` can be `null`). |
| `merge_skeletons` | object | Only with `--merge-skeletons`. See [Merging skeletons](#merging-skeletons---merge-skeletons). |
| `place_on_grid` | object | Only with `--place-on-grid`. See [Placement](#placement---place-on-grid). |
| `fit_skeleton` | object | Only with `--fit-skeleton`. See [Reusing a rig](#reusing-a-rig---fit-skeleton---save-skeleton-and---save-template). |
| `transplant` | object | Only with `--transplant`: `{ "ok", "skeleton", "bones", "muscle_bones", "ease_bones", "scale", "flipped", "meshes_rebound", "unweighted_vertices", "clips": [{ "name", "ok", "channels" }] }`, or `{ "ok": false, "error" }`. |
| `save_template` | object | Only with `--save-template`. See [Reusing a rig](#reusing-a-rig---fit-skeleton---save-skeleton-and---save-template). |
| `save_skeleton` | object | Only with `--save-skeleton`. See [Reusing a rig](#reusing-a-rig---fit-skeleton---save-skeleton-and---save-template). |
| `suggester` | object | Only with `--suggester`: `{ "plugin", "mesh", "ok", "bytes", "report" }`; on failure `{ "plugin", "mesh", "ok": false, "error", "report" }` (`report` can be `null`). `mesh` is the IR mesh id it ran on. |
| `automation` | object | Only with `--propose` or `--apply`. See below. |
| `animation` | object | Only with `--animate`: `{ "ok", "clips": [{ "name", "channels", "keys", "duration_seconds", "notes" }] }`, or `{ "ok": false, "error" }`. |
| `retarget` | object | Only with `--retarget`. See [Retargeting](#retargeting---retarget-and---resample). |
| `resample` | object | Only with `--resample`: `{ "ok", "fps", "clips" }`. |
| `exports` | array | One per `--export`: `{ "path", "plugin", "ok", "report" }`. On failure: `{ "path", "ok": false, "error", "report" }`. With an export profile also `"profile": { "name", "engine", "report", "changes" }`. |
| `round_trips` | array | One per `--round-trip`. See below. |
| `batch` | object | Only in a batch export, which has no `import`, `exports` or `round_trips`. See [Batch export](#batch-export---target). |
| `exit_code` | number | The exit code of the run |

Only a failed or skipped step omits its keys: if the import fails, `exports` and
`round_trips` are absent.

With `--list-plugins`, the document also has `plugins` (an array of
`{ "id", "adapter", "importer", "exporter", "backend", "kinds" }`) and
`plugin_isolation` (a sentence saying how native plugin packages are isolated).

With `--list-profiles`, the document has `profiles` (each profile's keys plus `source`,
`built-in` or `preset`, and `rules`), `profile_dir` and `profile_load_failures`
(`{ "path", "code", "error" }` for each preset file that failed to load).

A **fidelity report** is `{ "operation", "adapter", "entries": [...] }`. Each entry is
`{ "category", "severity", "code", "message" }`.

- `category`: `read`, `converted`, `approximated`, `dropped`, `warning`, `error`
- `severity`: `info`, `low`, `medium`, `high`
- `operation`: `import` or `export`

A report with any `error` entry counts as failed. An import with errors exits with
code 3. An export with errors is blocked before it writes anything, unless `--force`
is given.

`automation` is `{ "ok", "runs", "applied" }`, plus `"error"` when `ok` is false.

- `runs[]`: `{ "mesh", "analysis", "proposals", "failures" }`. There is one run for the
  first analysis and one more after each `--apply` that is not the last.
- `proposals[]`: `{ "id", "kind", "label", "level", "confidence", "evidence",
  "warnings", "metrics", "preview" }`. `level` is `high`, `medium` or `low`.
  `confidence` is between 0 and 1.
- `failures[]`: `{ "analyser", "reason" }`.
- `applied[]`: `{ "id", "label", "confidence" }`.

A **round trip** entry holds the report of the export (`export`), the report of the
re-import (`import`), `exporter`, `importer`, `file`, `path`, `differences`, `groups`,
`lossless` (true when nothing changed) and `silent_loss` (true when data changed that no
report entry mentions). `silent_loss: true` gives exit code 7. If the round trip itself
fails, the entry is `{ "path", "ok": false, "error" }` and the exit code is 4.

## `bonewrite plugin`

Manages the plugin store: the per-user `plugins` folder that the Studio also uses
(`<user data>/plugins`, or the folder given with `--plugins-root`). Plugin packages are
described in `PLUGIN_GUIDE.md`.

```
bonewrite plugin list
bonewrite plugin inspect <dir|file.rigplugin>
bonewrite plugin install <dir|file.rigplugin> [--approve <capability>]... [--approve-all]
bonewrite plugin uninstall <plugin-id>
bonewrite plugin enable <plugin-id>
bonewrite plugin disable <plugin-id>
bonewrite plugin rollback <plugin-id> [--to <version>]
bonewrite plugin approve <plugin-id> <capability>
bonewrite plugin revoke <plugin-id> <capability>
bonewrite plugin pack <package-dir> <out.rigplugin>
bonewrite plugin test <package-dir> [--samples <dir>] [--bless]
```

| Command | What it does |
|---|---|
| `list` | List installed plugins, their state, capabilities and archived versions. Does not create the store. |
| `inspect` | Show what a folder or `.rigplugin` file contains and what it asks for. For a suggester also its model licence and model SHA-256 from `[suggester]` (JSON: `result.suggester`). Installs nothing. |
| `install` | Install or update a package. Capabilities are approved only when you pass `--approve` or `--approve-all`. An update that fails to load is rolled back. |
| `uninstall` | Remove a plugin. The previous version stays archived. |
| `enable`, `disable` | Load or unload a plugin. No restart is needed. |
| `rollback` | Restore the newest archived version, or the one named with `--to`. |
| `approve`, `revoke` | Grant or withdraw one declared capability. |
| `pack` | Build a `.rigplugin` file from a package folder. Needs no store. |
| `test` | Run the conformance suite on a package folder without installing it. The package loads on its own, without built-ins, so it may share a built-in's id. Its declared capabilities are approved for the run. |

| Flag | Argument | Applies to | Meaning |
|---|---|---|---|
| `--plugins-root` | `<dir>` | all except `pack`, `test` | Plugin store directory. Default `<user data>/plugins`. |
| `--approve` | `<capability>` | `install` | Approve a capability the manifest declares. Repeatable. |
| `--approve-all` | none | `install` | Approve every capability the manifest declares. |
| `--to` | `<version>` | `rollback` | Roll back to this archived version. |
| `--samples` | `<dir>` | `test` | Sample files. Default `<package-dir>/samples`. |
| `--bless` | none | `test` | Rewrite the samples' `.expected.json` golden files. `BW_BLESS=1` does the same. |
| `--report` | `text` or `json` | all | Output format. Default `text`. |
| `-h`, `--help` | none | | Show the plugin help. |

Using a flag with the wrong command is a usage error (exit 2).

JSON output of `plugin` commands (except `test`) is
`{ "tool", "command", "exit_code", "ok", "result" }`, or `"error"` instead of
`"result"` when `ok` is false. `command` is for example `"plugin list"`.
`result` for `list` is `{ "root", "plugins": [...] }`.

`plugin test --report json` prints
`{ "tool", "command": "plugin test", "exit_code", "ok", "result" }`, where `result`
is the conformance report.

Exit codes for `plugin`: 0, 2, 5, 8 and 9. See the table below.

## Exit codes

The first failure decides the exit code. Later failures do not replace it.

| Code | Constant | Meaning |
|---|---|---|
| `0` | `EXIT_OK` | Success. |
| `2` | `EXIT_USAGE` | Usage error: unknown or malformed argument, missing `--import`. The usage text is printed on stderr. |
| `3` | `EXIT_IMPORT` | The import failed, or its report has errors. |
| `4` | `EXIT_EXPORT` | An export failed or was blocked, or a `--round-trip` could not run. In a batch export: an output was not written (including an existing output without `--overwrite`). |
| `5` | `EXIT_PLUGIN_LOAD` | A plugin package failed to load. All requested work still ran. For `plugin install` or `enable`: the plugin failed to load and the store rolled back. |
| `6` | `EXIT_REPORT_FILE` | The `--report-file` could not be written. |
| `7` | `EXIT_SILENT_LOSS` | A `--round-trip` changed data that no report entry mentions. |
| `8` | `EXIT_STORE` | A `plugin` store command was refused or failed (invalid package, conflict, not installed, i/o). |
| `9` | `EXIT_CONFORMANCE` | `plugin test` found failing conformance checks. |
| `10` | `EXIT_AUTOMATION` | `--place-on-grid` was refused, `--merge-skeletons` failed, `--fit-skeleton`, `--transplant`, `--save-template` or `--save-skeleton` failed (unreadable file, unknown landmark joint or mesh, nothing to fit to, no skeleton to save, no skinned mesh to transplant onto, the template or skeleton file could not be written), or `--propose`, `--apply`, `--animate`, `--retarget` or `--resample` failed: no mesh to analyse, a `--suggest` file that cannot be read, a `--suggester` that is unknown, got invalid options, failed or crashed, unknown proposal id, the proposal did not apply, a motion could not be baked (no skeleton, or the rig lacks the bones it needs), or a clip could not be retargeted or resampled. |

A panic writes a local crash report and says where on stderr
(see the user guide, "Crash reports").

## Environment

| Variable | Effect |
|---|---|
| `BONEWRITE_DATA_DIR` | Overrides the per-user data directory. The plugin store is `<that directory>/plugins`; export presets are `<that directory>/export-profiles/*.json`; export target lists are `<that directory>/export-targets/*.json`. |
| `BW_BLESS` | `BW_BLESS=1` makes `plugin test` rewrite golden files, like `--bless`. |

## Examples

Convert GLB to FBX and print the reports:

```
bonewrite --import model.glb --export model.fbx
```

Several outputs in one run, JSON on stdout, a copy of the report in a file:

```
bonewrite --import model.fbx --export model.glb --export model.bonewrite --report json --report-file report.json
```

Stand a model that was modelled far below the origin on the grid before converting it:

```
bonewrite --import robot.wrl --place-on-grid --export robot.glb
```

Check that a format survives a round trip (exit code 7 if data changes silently):

```
bonewrite --import model.glb --round-trip check.glb
```

Convert a VRM avatar to VRM 1.0, giving the VRM 1.0 meta that the file lacks (a
`.vrm` export fails with `VRM_META_REQUIRED` rather than guess the name, authors or
licence):

```
bonewrite --import avatar.vrm --export avatar10.vrm --export-options '{"meta":{"name":"Avatar","authors":["Your Name"],"licenseUrl":"https://vrm.dev/licenses/1.0/"}}'
```

Export the same rig for Unity and for Godot in one run, with the profile reports in JSON:

```
bonewrite --import hero.bonewrite --profile unity --export hero.fbx --export hero.glb --export-profile godot --report json
```

List the automation proposals without changing anything:

```
bonewrite --import model.glb --propose all
```

Apply a proposal, then export:

```
bonewrite --import model.glb --apply skeleton.curve --apply weights.auto --export rigged.glb
```

Use a skeleton suggestion from an external rigger, then classic weights:

```
bonewrite --import model.glb --suggest suggestion.json --apply skeleton.learned --apply weights.auto --export rigged.glb
```

The same with an installed suggester plugin (here the echo example, which returns a recorded file):

```
bonewrite --import model.glb --suggester bonewrite.example.echo-suggester --suggester-options "{\"file\": \"suggestion.json\"}" --apply skeleton.learned --export rigged.glb
```

Plugin store:

```
bonewrite plugin inspect my-plugin.rigplugin
bonewrite plugin install my-plugin.rigplugin --approve read_files
bonewrite plugin list --report json
```
