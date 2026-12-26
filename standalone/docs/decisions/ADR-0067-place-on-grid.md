# ADR-0067: Place on grid

Status: ACCEPTED (2026-12-26). Adds the core operation `bw_core::placement`, the Studio actions **Edit → Place on grid / Place on ground**, the off-grid notice after an import, the Settings option "Offer to place imported models on the grid" and the CLI flag `--place-on-grid`. Builds on ADR-0001 (canonical space: right-handed, Y-up, metres) and on the command and undo model (`Cmd`, `Cmd::Batch`).

## Context

- Some models are authored far from the origin. The Johnny 5 robot (`johnny-5.glb`, and the VRML source `currentmodel.wrl` it was converted from) imports with rest-pose world bounds of x −41.98..75.30, **y −175.16..−50.90**, z −85.93..−8.65 m. The whole model sits 51 to 175 m below the grid, and its centre is 50.1 m from the origin in x/z. Blender 5.3 shows the same thing (Z-up bounds Z −175.162..−50.903), so the import is correct. The data really is there.
- In the Studio, "Frame all" finds the model, but the grid is 175 m away and out of view, and nothing in the viewport relates the model to the ground. Users read this as a broken import. Engines and other tools that expect a character to stand at the origin show the same thing after an export.
- Moving a model means touching every element that holds a world position. A partial move (nodes but not animation keys, or meshes but not constraint targets) would silently change how the model or its clips look.

## Decision

**One deterministic, undoable edit translates the whole scene by one offset `d`.** `place_on_grid(scene, PlaceOptions)` measures, computes `d` and returns one `Cmd::Batch` labelled "Place on grid" plus notes. `offset_scene(scene, d)` is the same edit for any `d`. A zero offset gives an empty batch (`Placed::is_noop`), which the callers do not run.

**What is measured.** The rest pose as the viewport draws it (`drawn_bounds`, shared with `SceneView` through `hidden_nodes` and `BONE_STUB_LENGTH`):
- visible meshes deformed by the rest pose (skinned meshes are skinned, with the default morph weights);
- the bones, excluding hidden ones, with zero-length bones drawn as a 0.05 m stub.

Meshes decide the placement; a scene with no mesh is placed by its bones. The Studio framing uses the union, and a test (`viewport_bounds_match_the_core_drawn_bounds`) keeps the two in step.

**The offset.** `d.y = −min.y`. With `PlaceOptions::GROUND_AND_CENTER` (the default) `d.x` and `d.z` move the bounds' horizontal centre to the origin. `PlaceOptions::GROUND` keeps x and z.

**What is offset, and why it is enough.** Only data that is in world space, or in the space of a root:
- **Root nodes** (no parent, or an unresolvable parent): `local.t += d`. Every child node, carried skeleton, inverse bind matrix and mesh vertex follows because each is relative to its carrying node. Vertex positions, skins and IBMs are not changed.
- **Orphan skeletons** (no node carries them, directly or through a skinned mesh): the root bones' `rest_local.t` and `bind_local.t`, and the `bonewrite:rigid_joint` pivots and `bonewrite:radial` centres stored in that skeleton space.
- **Clips:** Translation channels on root nodes and on orphan-skeleton root bones get `+d` on their values. For CubicSpline only the value group changes; the tangents are unchanged. Rotation, scale and morph channels are unchanged. A channel Bonewrite cannot read (`problem()`) is left alone with a note.
- **Constraints:** every `Target::Point` (main target, ChildOf space, pole and up targets) and every `Path` point. Node and bone targets and ChildOf offsets are relative, so they stay.
- **Symmetry plane:** a non-default plane is in world space when no skeleton is carried by a node, and then `offset += dot(n̂, d)`. The default plane (the world YZ plane) and planes in carried-skeleton space stay. When both kinds of skeleton exist, the plane stays and a note says so.

**Never silent.** The first note is always "moved everything by (x, y, z) m". Data that may hold positions Bonewrite cannot read is kept unchanged and named in a note:
- opaque constraints;
- `bonewrite:legacy_animation_channels`;
- foreign scene extension keys, except known position-free ones (`gltf:asset`, `gltf:scene`, `fbx:source`, `fbx:material:*`, `3mf:metadata`, `vrm`).

The edit is refused, and nothing moves, for:
- `PLACE_EMPTY`: nothing drawn;
- `PLACE_NODE_CYCLE`: a cycle in the node hierarchy;
- `PLACE_UNSHOWN_SKIN`: a mesh skinned to a skeleton that no node shows;
- `PLACE_CLIP_NAME_DUPLICATE`: two clips of the same name that would both need changing (the edit addresses clips by name);
- `PLACE_OFFSET_INVALID`: a non-finite offset.

**It is a real edit.** It is in the undo history, marks the document dirty, is saved in the project and is written to every export. A glTF export of a skinned mesh whose identity root node moved can report `GLTF_SKIN_REROOTED` (Converted, Low): the writer folds the placement into the root joints, and the placed model re-imports on the grid (checked within 1e-4 m by the fixture round-trip test).

**The off-grid rule** (`off_grid`), on the placement bounds:
- *off the ground* when `|min.y| > max(0.05 m, 5 % of the height)`;
- *off centre* when the horizontal distance of the bounds' centre from the origin is greater than `max(0.05 m, the larger of the x and z extents)`. A model that still overlaps its own footprint around the origin is not nagged.

Messages: "This model sits 150 m below the grid.", "… floats 2.0 m above the grid.", "… sits 300 m from the grid centre." or both joined ("… sits 175 m below the grid, 300 m from the grid centre."). Distances are shown with 0 decimals from 10, 1 decimal from 1, otherwise 2. For Johnny 5 the notice reads "This model sits 175 m below the grid.". Its centre (50.1 m out) lies within its 117 m width, so it is not called off-centre, but Place on grid still centres it.

**When it is offered.** After every successful open of an imported file, in any way the Studio opens files (File → Open, Ctrl+O, drag and drop, recent files, the command line), when the model is off the grid and the Settings option (default on) is ticked. Projects are never offered it: a project was saved where it is, so "Leave as is" is not undone by a reopen. The notice is non-blocking (like the crash notice) and has "Place on grid" and "Leave as is". It never moves anything by itself. Placing frames the camera on the result, and the status bar reports the distance moved.

**CLI.** `--place-on-grid` runs right after the import, before `--propose`/`--apply`/`--animate`/`--retarget`/`--resample` and the exports, always with ground-and-centre. The run report gets `place_on_grid: { ok, applied, options, offset, bounds_before, bounds_after, notes }`. A refusal exits with code 10 (`EXIT_AUTOMATION`), and the exports still run on the unmoved scene.

**MCP.** Not added. The MCP tools (`crates/mcp/src/tools.rs`) are whole-asset workflows (inspect, analyse, rig, animate, retarget, convert, check round trip) and expose no direct scene edits. Placement can be added to `convert` later if it is asked for.

## Rejected alternatives

- **Move automatically on import.** This would be a silent data change: a "lossless" GLB → GLB conversion would no longer reproduce its input, and models placed off the origin on purpose (a set piece, a robot cell, one part of an assembly) would be broken without the user knowing. The notice asks instead.
- **A view-only offset** (draw the model shifted, leave the data). The viewport would then disagree with every export, every number in the panels and every tool that reads positions. Exports would differ from what the user saw. Placement is a document edit or nothing.
- **Bake the offset into vertices and inverse bind matrices.** This touches far more data, breaks instancing and the identity of skins, and changes nothing a root translation does not already change.
- **Refuse when both carried and orphan skeletons exist** (because of the symmetry plane). This is too strict: the plane only steers mirroring tools and is reported in a note, so the rest of the move is still correct.

## Consequences

- Tests:
  - core unit tests per element kind, at rest and at several clip times;
  - every importable fixture moved and placed, with world vertices equal to before + offset within 1e-5 and the drawn minimum y at 0 within 1e-5;
  - a GLB export and re-import that stays on the grid;
  - Studio headless tests for the notice, both buttons, undo, the menu actions and the Settings option;
  - CLI end-to-end tests.
- Johnny 5 through the CLI (`--place-on-grid --export`), from both the GLB and the WRL: offset (−16.659, +175.162, +47.293) m; bounds after x −58.64..58.64, y 0..124.26, z −38.64..38.64. Blender 5.3 reads the exports at Z 0..124.259 over all 696 objects. Placing an export again moves it by about 1e-6 m (f32 rounding in the GLB).
- When new IR data with world positions is added, it must be added to `offset_scene` (or to the notes) and to the per-kind tests.
