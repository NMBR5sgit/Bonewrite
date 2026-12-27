# Bonewrite MCP server

`bonewrite-mcp` lets an AI agent rig, inspect and convert 3D models through the
[Model Context Protocol](https://modelcontextprotocol.io). It runs locally over
stdio, so the client starts it as a child process. It never opens a network port.
The design is in [ADR-0044](decisions/ADR-0044-mcp-server.md).

## Start it from a client

Most clients take a JSON entry like this one. Use the full path of the program on
your machine:

```json
{
  "mcpServers": {
    "bonewrite": {
      "command": "C:\\Program Files\\Bonewrite\\bonewrite-mcp.exe",
      "args": ["--allow-dir", "D:\\models"]
    }
  }
}
```

On Linux the program is `/usr/bin/bonewrite-mcp` (`.deb`). From the AppImage,
run `Bonewrite-<version>-x86_64.AppImage mcp`.

```
bonewrite-mcp [--allow-dir <dir> ...] [--plugin-dir <dir> ...] [--plugins-root <dir>]
```

| Option | Effect |
|---|---|
| `--allow-dir <dir>` | Read and write only inside `<dir>`. Repeatable. Without it, any absolute path the user account can reach is allowed. |
| `--plugin-dir <dir>` | Also load plugin packages from `<dir>`, as `bonewrite --plugin-dir` does. Repeatable. |
| `--plugins-root <dir>` | The plugin store whose enabled packages load, as `bonewrite --plugins-root` does. |
| `-h`, `--help` | Show help. |
| `-V`, `--version` | Show the version. |

Protocol versions: `2026-07-28` (stateless, `server/discover`), plus `2025-11-25`,
`2025-06-18`, `2025-03-26` and `2024-11-05` through `initialize`. The client
chooses; nothing needs to be configured.

## Tools

Every tool takes **absolute** paths. No state is kept between calls. To work in
steps, write a `.bonewrite` project (lossless) and pass it to the next call.

| Tool | Writes | What it does |
|---|---|---|
| `list_formats` | no | The formats that can be imported and exported, with their extensions. |
| `list_profiles` | no | The export profiles the writing tools accept as `profile`: built-in and saved presets, with their rules. See [Export profiles](#export-profiles). |
| `inspect_model` | no | Counts, bounds in metres (+Y up), skeletons, skins, materials, animations, and the import fidelity report. |
| `analyse_model` | no | Runs the auto-rig analysers and returns ranked proposals (id, kind, confidence, evidence, warnings), plus why each analyser that proposed nothing did not. |
| `rig_model` | `output` | Imports, merges meshes if needed, applies proposals, and exports. Without `proposals`, it applies the best structural proposal, then automatic weights. |
| `animate_model` | `output` | Imports a rigged model, bakes procedural motions into animation clips, and exports. See [Animating](#animating). |
| `retarget` | `output` | Imports a rigged character and a motion file (BVH, glTF, FBX or a project), transfers one clip onto the character's skeleton, and exports. See [Retargeting](#retargeting). |
| `convert_model` | `output` | Imports and exports, with both fidelity reports. |
| `batch_export` | files in `output_dir` | Exports several inputs (files or folders) to several formats and profiles in one call, with one fidelity report per output. See [Batch export](#batch-export). |
| `check_round_trip` | temporary file | Exports to an extension, imports the result back, and lists every difference, including any silent loss. |

Rules shared by the tools:

- An output file is never replaced unless `overwrite: true` is passed (also for each output of `batch_export`).
- An input may be a `.zip` model archive (ADR-0070). Its model is chosen by the archive rule: rig formats first, then the shallowest folder, then `scene.*`. Sidecars and textures are read from the archive. The import report starts with `ZIP_ENTRY_IMPORTED` and lists the other models, the skipped entries and any limit hit. There is no argument to pick another entry yet; use the CLI's `--zip-entry` or Studio's picker.
- Export pre-flight errors block the write unless `force: true` is passed.
- `profile` on `rig_model`, `animate_model`, `retarget` and `convert_model` prepares the written copy for a game engine or the web. See [Export profiles](#export-profiles).
- The output format follows the extension. `.glb`, `.gltf` and `.fbx` keep skeletons, skins, textures and animation clips. `.bvh` keeps the skeleton and its motion only. `.obj`, `.stl` and `.ply` keep the mesh only. The report lists what was dropped.
- `merge_meshes` is `auto` (default), `always` or `never`. A model made of separate parts (for example a 3MF print plate) is merged into one mesh so that each part becomes a rigid part. The original part ranges are kept in the project under `bonewrite:merged_parts`.
- `detail` on `analyse_model`, `rig_model` and `check_round_trip` is `summary` (default) or `full`. A summary cuts every analyser list and the raw round-trip difference list to its first 12 items, and lists each cut in `omitted` as `{path, kept, total}`. Fidelity reports, notes and the scene summary are never cut. Use `full` only when you need every item: for a large model it can be many megabytes.
- A mistake (bad argument, unreadable file, nothing to propose) comes back as a tool result with `isError: true` and a message that says what to change.
- `suggestion_json` on `analyse_model` and `rig_model` is optional. It is a skeleton suggestion from an external rigger that the user ran (`bonewrite.suggestion/1`, see [SUGGESTION_JSON.md](SUGGESTION_JSON.md)), given **inline** as a JSON object or as its text. It is not a path, so nothing outside the allowed directories is read, and nothing is fetched. It adds the proposal `skeleton.learned`, whose confidence Bonewrite measures itself (the model's own is only the metric `learned.model_confidence`). Pass `"proposals": ["skeleton.learned", "weights.auto"]` to `rig_model` to apply it. A problem with the document is listed in `not_proposed` as `learned`, with the JSON path, and every other analyser still runs. While a suggestion is given, `merge_meshes: auto` does not merge, because the suggestion refers to a mesh as imported. `use_suggested_weights: true` (needs `suggestion_json`) also proposes the document's own weights as `weights.learned` once the skeleton is applied. Weights that fail the skin check are named with `LEARNED_WEIGHTS_REJECTED` on `weights.auto`. The CLI equivalent (`--suggest f.json --apply skeleton.learned`) writes identical bytes.

## Export profiles

`profile` takes `generic`, `unity`, `unreal`, `godot`, `web`, the name of a saved preset,
or the absolute path of a `.json` preset file (checked against `--allow-dir` like every
other path). `list_profiles` returns `profiles` (each with `name`, `engine`, `extension`,
its settings, `source` `built-in` or `preset` and readable `rules`), `preset_dir` and
`preset_load_failures`.

- **What it does.** It changes a copy of the scene just before writing: deform bones only,
  at most 4 (Unity, web) or 8 (Unreal, Godot) influences per vertex, normalised weights, a
  single root bone (Unreal), `SkeletonProfileHumanoid` names (Godot), plus the humanoid
  checks. The input file is never changed. Units and axes are not converted.
- **Result.** `export.profile` is `{ "name", "engine", "fidelity", "changes" }`.
  `fidelity` holds the profile report with `PROFILE_*` codes (the same codes as the
  [CLI](CLI_REFERENCE.md#export-profiles---profile)). `changes` lists `removed_bones`,
  `renamed`, `added_roots`, `removed_constraints`, `trimmed_vertices` and
  `normalized_vertices`. `convert_model` also names the counts in its text.
- **Mistakes.** An unknown profile (`PROFILE_NOT_FOUND`, listing the known ones) or an
  invalid preset (`PROFILE_INVALID`, naming the field) comes back with `isError: true`
  before anything is imported. A profile report with errors blocks the write unless
  `force: true` is passed.
- The profile's `exporter` and `export_options` are used only when the call gives none.

## Batch export

`batch_export` imports every input into a fresh scene and writes it to every target, with
the same export path, profiles and reports as `convert_model` and the CLI's
[batch export](CLI_REFERENCE.md#batch-export---target) (ADR-0069):

```json
{ "inputs": ["D:\\models\\characters", "D:\\models\\hero.bonewrite"],
  "targets": [{ "format": "glb", "profile": "godot" }, { "format": "fbx", "profile": "unity" }],
  "output_dir": "D:\\models\\build", "pattern": "{name}_{profile}.{ext}" }
```

- `inputs` are absolute files or folders (a folder gives the files directly in it that an
  importer reads; wildcards are not accepted). Inputs are processed sorted by path.
- `targets` are `{ "format", "profile"?, "exporter"?, "export_options"? }`. `profile` takes
  the same values as elsewhere, and a preset file is checked against `--allow-dir`.
- `output_dir` must be an existing folder. `pattern` is a file name with `{name}` (input
  file stem), `{profile}` (profile name, or `none`) and `{ext}`; it must end in `.{ext}` and
  cannot contain folders.
- Every input, every file found in an input folder, the output folder and every planned
  output pass the same `--allow-dir` checks as the other tools before anything is read.
- An existing output is never replaced unless `overwrite: true`; it is reported as
  `exists`. `force: true` writes despite profile or pre-flight errors.
- One failing input or target never stops the others. The result is the batch report
  (`schema` `bonewrite.batch-report/1`, the same document as the CLI's `batch` key): every
  input with its import report, and every output with `status` (`written`, `failed`,
  `blocked`, `exists`, `skipped`), `path`, `plugin`, `counts`, `profile_step` and `report`,
  then a `summary`. When any output was not written the result has `isError: true` and the
  report is in `detail`.

## Typical session

1. `analyse_model` with `{"path": "D:\\models\\robot.3mf"}`. Read the proposals.
2. `rig_model` with `{"input": "D:\\models\\robot.3mf", "output": "D:\\models\\robot.glb"}`.
   Or pass `"proposals": ["rigid.parts"]` to choose the proposal yourself.
3. `inspect_model` on `robot.glb` to confirm the skeleton and skin.
4. `animate_model` with `{"input": "D:\\models\\robot.glb", "output": "D:\\models\\robot_walk.glb"}`
   to add a clip.

## Animating

`animate_model` bakes Bonewrite's procedural test motions into real clips.

- **Inputs.** It needs a model with a skeleton, such as the output of `rig_model`.
- **Motions.** Each one follows bone roles, not names: `walk` and `run` need legs, `tail_sway` spine or tail bones, `wing_flap` wings, `jaw_test` a jaw, `wheel_spin` wheels and `hinge_sweep` hinges. `idle`, `twist` and `bend` round out the set.
- **Automatic choice.** Without `motions`, it bakes the first that applies of `walk`, `tail_sway`, `wing_flap`, `wheel_spin`, `hinge_sweep` and `idle`.

| Argument | Default | Meaning |
|---|---|---|
| `motions` | automatic | List of motion ids. Each gives one clip, named after the motion. |
| `clip_name` | motion name | Clip name. Only with a single motion. |
| `fps` | 30 | Keys per second, 1 to 240. |
| `loops` | 1 | Whole loops per clip, 1 to 100. The last key closes the loop. |
| `speed` | 1 | Speed multiplier, 0.05 to 20. A faster motion gives a shorter clip. |
| `amplitude` | 1 | Scale on every angle and offset, 0 to 4. |

- **Keys.** They hold absolute local bone transforms, with constraints applied.
- **Existing clips.** A clip with the same name is replaced. If any motion fails, nothing is written.
- **Result.** It lists each clip's channels, keys, duration and notes. Any animation entries in the export report are also quoted in the text, so a format that drops clips is visible immediately.
- **CLI.** `bonewrite --animate` does the same thing.

## Retargeting

`retarget` puts a recorded or downloaded motion (a BVH capture, a Mixamo clip, a clip of
another character) on your character.

| Argument | Default | Meaning |
|---|---|---|
| `input` | required | The rigged character that receives the clip. |
| `motion` | required | The file the clip comes from. |
| `output` | required | Where to write the character with the new clip. |
| `options` | automatic | The same object as the CLI's `--retarget-options`: `clip`, `map`, `fps`, `in_place`, `root_scale`, `copy_translations`, `align_rest`, `source_rest`, `source_skeleton`, `target_skeleton`, `name`, `foot_lock`. See the [CLI reference](CLI_REFERENCE.md#retargeting---retarget-and---resample). |
| `resample_fps` | none | Afterwards, resample every clip of the character at this rate (1 to 240). |
| `importer`, `import_options` | probe | For `input` only; the motion file is always probed. |
| `exporter`, `export_options`, `overwrite`, `force` | | As for the other tools. |

- **Bone map.** Bones are matched by `map`, then shared humanoid names, then known naming
  conventions (Mixamo, BVH, Unreal, Blender), then names. The result lists every target
  bone with its source and the rule that chose it (`override`, `humanoid`,
  `humanoid_alias`, `name`, `structure`), or `null` when it is unmapped.
- **Motion.** Rotations transfer as world-space changes from each rest pose; the root
  follows the source hips, scaled by the hip-height ratio. Unmapped bones keep their rest
  pose. Feet are not locked to the ground (`RETARGET_NO_CONTACT_SOLVE`) unless
  `options.foot_lock` is set (ADR-0071). Then feet in contact are pinned with two-bone IK,
  and `retarget.foot_lock` reports contacts, locked keys, the largest correction, clamped
  keys and sliding before and after, per effector.
- **Result.** `retarget` (clip name, map, mapped count, root, root scale, keys), `fidelity`
  (the retarget report, `RETARGET_*` codes), `resample`, `import`, `motion_import`,
  `export` and the scene summary.
- **Mistakes.** An unknown option key (`RETARGET_OPTION_INVALID`) or bone name
  (`RETARGET_MAP_NAME_UNKNOWN`), a character without a skeleton, or a motion without a
  clip come back with `isError: true` and nothing is written.
