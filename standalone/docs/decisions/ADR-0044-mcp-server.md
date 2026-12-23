# ADR-0044: MCP server for AI agents

Status: ACCEPTED (2026-12-23). Post-1.0 feature. New crate `crates/mcp` (package `bw_mcp`, binary `bonewrite-mcp`). No new third-party component (serde_json is already used).

## Context
Agents could already drive Bonewrite through the headless CLI and the Studio accessibility tree. The CLI makes an agent assemble flags, parse a JSON report file and know the proposal ids in advance. The Model Context Protocol (MCP) lets an agent discover typed tools with input schemas and call them. MCP clients exist in both protocol eras: the stateless `2026-07-28` revision, and the older revisions that begin with `initialize`.

## Decision
- **Transport.** stdio only, with one JSON-RPC message per line. stdout carries protocol messages only; diagnostics go to stderr. The server exits 0 when stdin closes. A line longer than 8 MiB is discarded while it is read, never buffered whole, and answered with -32700. JSON-RPC batches are rejected with -32600.
- **Both protocol eras.**
  - Modern (`2026-07-28`): every request carries `_meta["io.modelcontextprotocol/protocolVersion"]`. `server/discover` returns the supported versions, capabilities and server info. Results carry `resultType: "complete"`. An unknown version gets error -32022 with `data {supported, requested}`.
  - Legacy (`2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`): `initialize` negotiates the version (an unknown one is answered with the newest legacy version), followed by `notifications/initialized`. A request with no version and no prior `initialize` is -32600.
  - Only the `tools` capability is offered. `ping` is answered in both eras.
- **No server state.** Each tool reads the absolute paths it is given and works on an in-memory scene. It writes at most one output file. A `.bonewrite` project is the lossless intermediate between calls.
- **Tools** (fixed order, each with an input schema and annotations; `readOnlyHint` is true for the read-only ones):
  - `list_formats`, `inspect_model`, and `analyse_model`. `analyse_model` returns ranked proposals without their edit script or preview geometry.
  - `rig_model`: import, optional mesh merge, then apply proposals, then export. Without `proposals`, the automatic plan applies the top-ranked structural proposal (humanoid, rigid, skeleton, template or chain), analyses again, and applies `weights.auto` when it is offered and the mesh is not yet skinned. With `proposals`, the ids are applied in order, and the analysers run again after each one.
  - `convert_model` and `check_round_trip`.
- **Mesh merge.** `merge_meshes` is `auto | always | never`. Models made of separate meshes (for example a 3MF print plate with 57 objects) are merged by the new core tool `bw_core::mesh_tools::merge_meshes`, which bakes world transforms and records each part under `bonewrite:merged_parts`. Each former mesh then becomes an island for the rigid-parts analyser. `auto` merges when there are two or more mesh instances and none is skinned, morphed or rig-referenced. Otherwise it continues unmerged and says why in `merge_notes`.
- **Safety.** Paths must be absolute. `--allow-dir` (repeatable) confines every read and write after canonicalisation, so `..` and links cannot leave it. An output never replaces an existing file unless `overwrite: true` is passed. Export pre-flight errors block the write unless `force: true` is passed. Unknown arguments and wrong types are tool errors (`isError: true`) with a message the model can act on. Protocol errors are kept for malformed requests.
- **Results.** Each result has a one-line text summary, the same data as pretty JSON text for clients that read only text, and `structuredContent`. Fidelity reports are always included, so no loss is hidden from the agent.
- The plugin registry is built as the CLI builds it (`--plugin-dir` and `--plugins-root` mean the same thing), and plugin load failures are listed by `list_formats`.

## Response size
- `analyse_model`, `rig_model` and `check_round_trip` take `detail`: `summary` (default) or `full`. A summary cuts lists longer than 12 items inside the analysis, the runs and the raw round-trip differences, and records each cut in `omitted` (`{path, kept, total}`). Fidelity reports, notes and the scene summary are never cut, so no loss is hidden. The text block is compact JSON.
- Measured on a 58-part, 260k-vertex 3MF: analyse 509 KB to 48 KB, rig 560 KB to 77 KB, round trip 64 MB to 13 KB.

## Packaging
- `bonewrite-mcp(.exe)` ships in every package, next to the other programs:
  - Windows zip and MSI: in the install folder.
  - MSIX: as a second application, `Bonewrite.Mcp`, hidden from the Start menu (`AppListEntry="none"`). An application may declare only one execution alias, so this is how the package puts `bonewrite-mcp.exe` on the PATH.
  - `.deb`: in `/usr/lib/bonewrite`, with a `/usr/bin` link.
  - AppImage: run as `Bonewrite.AppImage mcp`.
- `docs/MCP.md` documents client configuration and ships in each package. The Linux install test sends a real `tools/call` through the installed server.

## Consequences
- An agent can rig a model in one call, or analyse first and choose proposals itself.
- Stateless calls repeat the import for each call. For large models, an agent should convert once to `.bonewrite` and work from that.
- HTTP transport, resources, prompts, sampling and progress notifications are not offered.
- glTF export now places a mesh that no node references on a new root node (`GLTF_MESH_PLACED`, Converted). Before, such a mesh was invisible, and its skin was lost without a report entry. This was found by the MCP tests on scenes built in code.
