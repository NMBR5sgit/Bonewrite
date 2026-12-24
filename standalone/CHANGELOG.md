# Changelog

All notable changes to Bonewrite. Decisions are in `docs/decisions/`; the
per-milestone log is `PROGRESS.md`.

## 1.2.0 (2026-12-24)

### Added
- **In-app help** (ADR-0052). Help menu, F1 context help, a ? button on every panel, searchable bundled guides, a Keyboard shortcuts window, About, and Getting started at first run (with a Show at startup option).
- **Getting started** (`docs/GETTING_STARTED.md`): nine step-by-step tutorials, from opening a model to rigging, animating and exporting it, and using the command line and the MCP server. It is in the in-app help and in every package.
- One table of keyboard shortcuts drives the key handling, the menu hints and the Keyboard shortcuts window.

### Fixed
- Ctrl+Shift+Z now redoes. It could undo again because the Ctrl+Z check ran first.

## 1.1.0 (2026-12-23)

### Added
- **Arch Linux package** `bonewrite-<version>-1-x86_64.pkg.tar.zst` (ADR-0051). It holds the same binaries as the `.deb`, installs with `pacman -U`, and is built and install-tested in clean `archlinux` containers locally and in CI.
- **Textures end to end** (IR schema 1.4, ADR-0049, ADR-0050).
  - Images, PBR texture slots, samplers, UV sets and UV transforms, alpha modes and double-sided materials.
  - glTF/GLB and FBX read and write all of them.
  - OBJ/MTL and PLY read and write base-colour (OBJ: all `map_*`) textures, and COLLADA and 3MF import them.
  - The Studio viewport draws textured materials (PNG and JPEG, decoded off the UI thread), with a **Textures** toggle in the View menu and Settings.
- **Animation clips** (typed `IrAnimationClip`, ADR-0049).
  - glTF imports and exports translation, rotation, scale and morph weights, with step, linear and cubic-spline interpolation.
  - FBX reads and writes animation stacks.
  - BVH motion is now a real clip.
- **Procedural motions baked to clips.**
  - Walk, run, idle, tail sway, wing flap, jaw test, wheel spin, hinge sweep, twist and bend are chosen by bone role and loop seamlessly.
  - In the CLI: `--animate auto|<list>`, `--fps` and `--loops`.
  - In the MCP server: the new `animate_model` tool.
- **Studio timeline:** clip playback, scrubbing, and bake, rename and delete with undo.
- **Plugin ABI v2** (`RIG_API_VERSION 2`, also loads v1 plugins): 12 appended host functions for images, textures, material extras and animation. A v2 exporter reports its own losses.

### Changed
- **Automatic weights limit influences continuously** (top K, minus the next weight, renormalised). This removes visible creases where a vertex's influence ranks swap; on the Nora test model, edges with a weight jump above 0.2 fell from 3,505 to 23.
- **Format plugins:** glTF, FBX, OBJ, PLY, 3MF, COLLADA and BVH are ABI v2 plugins. STL and the SDK templates stay on v1.
- **Material extras are native data.** v1 exporters therefore report `EXPORT_MATERIAL_EXTRAS_DROPPED`.
- **Projects saved before schema 1.4 migrate on load.**
- **BVH:** MOTION values are written with 4 decimals, so that export → import → export stays byte-identical with f32 keys.

### Removed
- **glTF:** the report codes `GLTF_ANIMATIONS` and `GLTF_ANIMATIONS_DROPPED`, because animations are no longer dropped.
- **BVH:** the report codes `BVH_MOTION_AS_EXTENSION` and `BVH_RESAMPLED` are replaced by `BVH_MOTION_AS_CLIP` and `BVH_ANIMATION_RESAMPLED`. The importer no longer writes the `bvh:animation` extension. The exporter still reads it from older projects.

## 1.0.0 (release candidate)

The first standalone Studio release candidate: the Rust workspace, wgpu viewport, CPU skinning, rigging and weight tools, auto-rig assistance, C-ABI and WASM plugins, the headless CLI, `.bonewrite` projects, the MCP server, and glTF, FBX, OBJ, STL, PLY, BVH, COLLADA and 3MF formats. See `PROGRESS.md` for the milestone history.
