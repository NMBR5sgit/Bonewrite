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
| `inspect_model` | no | Counts, bounds in metres (+Y up), skeletons, skins, materials, animations, and the import fidelity report. |
| `analyse_model` | no | Runs the auto-rig analysers and returns ranked proposals (id, kind, confidence, evidence, warnings), plus why each analyser that proposed nothing did not. |
| `rig_model` | `output` | Imports, merges meshes if needed, applies proposals, and exports. Without `proposals`, it applies the best structural proposal, then automatic weights. |
| `animate_model` | `output` | Imports a rigged model, bakes procedural motions into animation clips, and exports. See [Animating](#animating). |
| `retarget` | `output` | Imports a rigged character and a motion file (BVH, glTF, FBX or a project), transfers one clip onto the character's skeleton, and exports. See [Retargeting](#retargeting). |
| `convert_model` | `output` | Imports and exports, with both fidelity reports. |
| `check_round_trip` | temporary file | Exports to an extension, imports the result back, and lists every difference, including any silent loss. |

Rules shared by the tools:

- An output file is never replaced unless `overwrite: true` is passed.
- Export pre-flight errors block the write unless `force: true` is passed.
- The output format follows the extension. `.glb`, `.gltf` and `.fbx` keep skeletons, skins, textures and animation clips. `.bvh` keeps the skeleton and its motion only. `.obj`, `.stl` and `.ply` keep the mesh only. The report lists what was dropped.
- `merge_meshes` is `auto` (default), `always` or `never`. A model made of separate parts (for example a 3MF print plate) is merged into one mesh so that each part becomes a rigid part. The original part ranges are kept in the project under `bonewrite:merged_parts`.
- `detail` on `analyse_model`, `rig_model` and `check_round_trip` is `summary` (default) or `full`. A summary cuts every analyser list and the raw round-trip difference list to its first 12 items, and lists each cut in `omitted` as `{path, kept, total}`. Fidelity reports, notes and the scene summary are never cut. Use `full` only when you need every item: for a large model it can be many megabytes.
- A mistake (bad argument, unreadable file, nothing to propose) comes back as a tool result with `isError: true` and a message that says what to change.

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
| `options` | automatic | The same object as the CLI's `--retarget-options`: `clip`, `map`, `fps`, `in_place`, `root_scale`, `copy_translations`, `align_rest`, `source_rest`, `source_skeleton`, `target_skeleton`, `name`. See the [CLI reference](CLI_REFERENCE.md#retargeting---retarget-and---resample). |
| `resample_fps` | none | Afterwards, resample every clip of the character at this rate (1 to 240). |
| `importer`, `import_options` | probe | For `input` only; the motion file is always probed. |
| `exporter`, `export_options`, `overwrite`, `force` | | As for the other tools. |

- **Bone map.** Bones are matched by `map`, then shared humanoid names, then known naming
  conventions (Mixamo, BVH, Unreal, Blender), then names. The result lists every target
  bone with its source and the rule that chose it (`override`, `humanoid`,
  `humanoid_alias`, `name`, `structure`), or `null` when it is unmapped.
- **Motion.** Rotations transfer as world-space changes from each rest pose; the root
  follows the source hips, scaled by the hip-height ratio. Unmapped bones keep their rest
  pose. Feet are not locked to the ground (`RETARGET_NO_CONTACT_SOLVE`).
- **Result.** `retarget` (clip name, map, mapped count, root, root scale, keys), `fidelity`
  (the retarget report, `RETARGET_*` codes), `resample`, `import`, `motion_import`,
  `export` and the scene summary.
- **Mistakes.** An unknown option key (`RETARGET_OPTION_INVALID`) or bone name
  (`RETARGET_MAP_NAME_UNKNOWN`), a character without a skeleton, or a motion without a
  clip come back with `isError: true` and nothing is written.
