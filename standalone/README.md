# Bonewrite

Bonewrite is a standalone desktop studio for rigging 3D models. It does not need Blender.
Import a model, rig it by hand with smart tools or review automatic suggestions,
bind and paint skin weights, test the pose, and export to another format.
Every import and export comes with a fidelity report that says what was kept, changed or dropped.

Version 1.10.0. Written in Rust.

| Program | Use |
|---|---|
| `bonewrite-studio` | The graphical Studio |
| `bonewrite` | The headless command line |
| `bonewrite-mcp` | MCP server: lets AI agents inspect, rig and convert models |
| `bonewrite-worker` | Helper process that runs native plugins in isolation |

Formats: glTF/GLB, FBX, OBJ, STL, PLY and BVH (import and export), COLLADA (DAE) and 3MF (import). Native
projects use the `.bonewrite` extension. Plugins (`.rigplugin`) can add more.

## Documentation

- [`docs/GETTING_STARTED.md`](docs/GETTING_STARTED.md): step-by-step tutorials, from opening a model to an animated export
- [`docs/USER_GUIDE.md`](docs/USER_GUIDE.md): install, the Studio, workflows, shortcuts, troubleshooting
- [`docs/CLI_REFERENCE.md`](docs/CLI_REFERENCE.md): every flag, output format and exit code of `bonewrite`
- [`docs/MCP.md`](docs/MCP.md): the MCP server for AI agents and its tools
- [`PLUGIN_GUIDE.md`](PLUGIN_GUIDE.md): writing, packing and installing plugins
- [`docs/FORMAT_CAPABILITY_MATRIX.md`](docs/FORMAT_CAPABILITY_MATRIX.md): what each format can carry
- [`docs/decisions/`](docs/decisions/): architecture decision records
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), [`docs/DATA_MODEL.md`](docs/DATA_MODEL.md): how it is built
- [`PROGRESS.md`](PROGRESS.md): what each milestone delivered
- [`THIRD_PARTY.md`](THIRD_PARTY.md): third-party licences

## Build

You need a Rust toolchain of version 1.95 or newer.

```
cargo build --release
```

The programs are written to `target/release/`. Run the tests with `cargo test --workspace`.
On Linux, the Studio needs the X11 or Wayland and Vulkan development headers to build
(see `packaging/linux/Dockerfile` for the full list).

Packages: see `scripts/package_windows.ps1` and `scripts/package_linux.sh`.

## Platforms

Windows (x86-64) and Linux (x86-64, glibc 2.31 or newer). There is no macOS build yet.

## Licence

MIT OR Apache-2.0, at your option. See [`LICENSE-MIT`](LICENSE-MIT) and
[`LICENSE-APACHE`](LICENSE-APACHE).
