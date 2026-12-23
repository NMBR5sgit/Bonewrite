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
| `convert_model` | `output` | Imports and exports, with both fidelity reports. |
| `check_round_trip` | temporary file | Exports to an extension, imports the result back, and lists every difference, including any silent loss. |

Rules shared by the tools:

- An output file is never replaced unless `overwrite: true` is passed.
- Export pre-flight errors block the write unless `force: true` is passed.
- The output format follows the extension. `.glb`, `.gltf` and `.fbx` keep skeletons and skins. `.bvh` keeps the skeleton and its motion only. `.obj`, `.stl` and `.ply` keep the mesh only. The report lists what was dropped.
- `merge_meshes` is `auto` (default), `always` or `never`. A model made of separate parts (for example a 3MF print plate) is merged into one mesh so that each part becomes a rigid part. The original part ranges are kept in the project under `bonewrite:merged_parts`.
- `detail` on `analyse_model`, `rig_model` and `check_round_trip` is `summary` (default) or `full`. A summary cuts every analyser list and the raw round-trip difference list to its first 12 items, and lists each cut in `omitted` as `{path, kept, total}`. Fidelity reports, notes and the scene summary are never cut. Use `full` only when you need every item: for a large model it can be many megabytes.
- A mistake (bad argument, unreadable file, nothing to propose) comes back as a tool result with `isError: true` and a message that says what to change.

## Typical session

1. `analyse_model` with `{"path": "D:\\models\\robot.3mf"}`. Read the proposals.
2. `rig_model` with `{"input": "D:\\models\\robot.3mf", "output": "D:\\models\\robot.glb"}`.
   Or pass `"proposals": ["rigid.parts"]` to choose the proposal yourself.
3. `inspect_model` on `robot.glb` to confirm the skeleton and skin.
