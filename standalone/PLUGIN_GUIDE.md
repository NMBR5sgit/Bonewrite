# Bonewrite plugin guide

How to write, package and check a Bonewrite plugin. The rules behind it:
spec §9, ADR-0010 (C ABI), ADR-0011 (capabilities, options), ADR-0025
(backend seam), ADR-0026 (store and bundles), ADR-0027 (WASM tier),
ADR-0028 (SDK and conformance suite).

Working examples, all exercised by tests:

| Path | What |
|------|------|
| `sdk/templates/rust-format-plugin/` | Rust format plugin template (importer + exporter, 98 lines) |
| `sdk/templates/c-format-plugin/` | the same plugin in C99, with MSVC and gcc/clang build notes |
| `plugins/examples/bvh/` | a realistic third-party plugin: BVH skeletons, its own workspace |
| `plugins/examples/creature-pack/` | a data-only template pack |
| `plugins/examples/wasm-ply/`, `wasm-mirror-names/` | WASM-tier plugins |
| `plugins/examples/echo-suggester/` | the reference `suggester` (ABI v4): returns a recorded suggestion file, runs no model |

## 1. Plugin kinds

`kinds` in the manifest lists what a package provides (spec §9.4):

| Kind | Code? | Status in this host |
|------|-------|---------------------|
| `importer`, `exporter` | native library or `module.wasm` | in use: file import and export |
| `script` | `module.wasm` | in use: WASM scripts (ADR-0027) |
| `template_pack`, `rig_template`, `export_preset` | none (data) | loaded and listed; a template pack's `templates/*.toml` are rig templates |
| `suggester` | native library, `api_version = "4"` | in use: skeleton suggestions, run only in `bonewrite-worker` (see "Version 4: suggesters") |
| `rig_generator`, `skinning_method`, `retargeter`, `validator`, `tool`, `integration` | native | accepted in manifests; no host entry points yet |

A package whose kinds are all data kinds needs no binary. A code kind
without code for the running platform is refused at load, and the error
says so.

## 2. Package layout

```
com.example.myformat/          # directory name = id when installed through the store
  plugin.toml                  # manifest (required)
  bin/windows-x86_64/myformat.dll
  bin/linux-x86_64/libmyformat.so
  bin/macos-universal/libmyformat.dylib
  module.wasm                  # instead of bin/: the sandboxed WASM tier
  templates/*.toml             # template packs
  samples/*                    # conformance samples + *.expected.json goldens
```

The platform directory is `<os>-<arch>`, except on macOS, which uses
`macos-universal` (`bw_plugin_host::manifest::platform_dir()`). The
library file name is `<prefix><library><suffix>`, for example `myformat.dll`
or `libmyformat.so`.

## 3. Manifest (`plugin.toml`)

```toml
id = "com.example.myformat"     # reverse-DNS: lowercase [a-z0-9._-], at least one '.'
name = "My format"
version = "0.1.0"
api_version = "1"               # "1" to "4"; the host accepts RIG_API_VERSION_MIN..=RIG_API_VERSION
kinds = ["importer", "exporter"]
license = "MIT"                 # optional
description = "..."             # optional
capabilities = ["read_files", "write_files"]
library = "myformat"            # bare file stem of the native library

[importer]                      # required exactly when kinds has "importer"
extensions = ["myf"]            # lowercase, no dot, non-empty
sniff_bytes = 64                # 1..=4096 header bytes passed to can_read/probe

[exporter]                      # required exactly when kinds has "exporter"
extensions = ["myf"]
requires = ["skeleton"]         # any of: mesh, skeleton, skin, materials, morph_targets

[features]                      # free-form strings shown in the plugin manager
skeleton = "full"

[suggester]                     # optional, only with kind "suggester" (api_version "4")
model_licence = "CC-BY-4.0"     # shown at install and by `plugin inspect`
model_sha256 = "<64 hex digits>"  # of the model file the plugin uses
path_options = ["model"]        # options that name files (see "Version 4: suggesters")
```

Unknown keys are kept and shown as notes, never treated as errors.

## 4. Capabilities

| Capability | Grants |
|------------|--------|
| `read_files` | `RigHost.read_file`, limited to the directory of the file being imported |
| `write_files` | `RigHost.write_file`, limited to the directory of the export target |
| `network`, `spawn_processes` | declared only; this host version provides neither |

A package plugin gets a capability only if it declares it *and* the user
approves it (at install, or with `bonewrite plugin approve`). If it is not
granted, the host call returns `RIG_ERR_PERMISSION` and the report gets an
Error entry `CAPABILITY_DENIED`. Do all file I/O through the host so these
rules apply. Native code can bypass them, which is why native plugins are
trusted code (ADR-0011). The WASM tier cannot bypass them.

## 5. The C ABI

The header is `crates/plugin-abi/include/bonewrite_plugin.h` (MIT,
`RIG_API_VERSION 4`; the host also loads version 1 to 3 plugins). A plugin exports:

```c
RIG_EXPORT const RigPluginInfo *rig_plugin_info(void);    /* api_version, id, kinds bitmask */
RIG_EXPORT int32_t              rig_plugin_init(RigHost *host);
RIG_EXPORT void                 rig_plugin_shutdown(void);
RIG_EXPORT const RigImporterV1 *rig_get_importer(void);   /* NULL if not an importer */
RIG_EXPORT const RigExporterV1 *rig_get_exporter(void);   /* NULL if not an exporter */
```

- **`RigImporterV1`**:
  - `can_read(head, len, ext)`: non-zero if the header looks right.
  - `probe(path, head, len)`: confidence 0..100.
  - `read(host, path, opts, scene)`.
  - `options_schema_json()`.
- **`RigExporterV1`**:
  - `validate(host, scene, report)`: the pre-flight. Add an entry for
    everything the format cannot hold; an Error entry blocks the export
    unless it is forced.
  - `write(host, scene, path, opts)`.
  - `options_schema_json()`.
- **Return codes.** `RIG_OK` or a negative `RIG_ERR_*`. On failure, also
  call `scene_report(..., RIG_CAT_ERROR, ...)` with a code and a message.
  The host keeps everything you reported.
- **Scene.**
  - Build it with `scene_add_skeleton`, `scene_add_bone`, `scene_add_mesh`,
    `scene_set_vertex_attr`, `scene_add_submesh`, `scene_set_skin_weights`,
    `scene_add_material`, `scene_add_node`, `scene_set_metadata` and
    `scene_set_extension`.
  - Read it with the matching `scene_*_count` and `scene_get_*` functions.
  - All transforms are in UISG: right-handed, Y-up, metres.
- **Ownership.** The host owns the scene and the report. Pointers returned
  by host read functions are valid until the current call returns. Memory
  from `read_file` is released with `RigHost.free`.
- **No unwinding across the boundary.** A C++ exception or a Rust panic
  crossing the boundary is undefined behaviour. Native read and write
  calls are not shielded by the host.
- **Cancellation and progress.** Poll `is_cancelled()` in long loops,
  return `RIG_ERR_CANCELLED` when it is set, and call `progress(f, msg)`.

### Version 2: images, textures, material extras and animation

- **Opting in.** Declare `api_version: RIG_API_V2` in `RigPluginInfo` and `api_version = "2"` in `plugin.toml`. The host stamps `RigHost.api_version` with the version you declared. Read the v2 fields only when it is 2 or more. The v1 part of `RigHost` (up to `report_add`) never changes.
- **v2 functions.** These are appended to `RigHost` (ADR-0049):

| Write | Read |
|---|---|
| `scene_add_image(scene, RigImageDesc*)`: encoded bytes (PNG, JPEG, ...) or a uri, never decoded by the host | `scene_image_count`, `scene_get_image` |
| `scene_set_material_texture(scene, material, slot, RigTextureDesc*)`: base colour, metallic-roughness, normal, occlusion, emissive; sampler, UV set, UV transform | `scene_get_material_texture` (`RIG_ERR_NOT_FOUND` for an empty slot) |
| `scene_set_material_ext(scene, material, RigMaterialExt*)`: emissive factor, alpha mode and cutoff, double-sided, normal scale, occlusion strength | `scene_get_material_ext` |
| `scene_add_animation(scene, name)` then `scene_add_anim_channel(scene, clip, RigAnimChannelDesc*)` | `scene_animation_count`, `scene_get_animation`, `scene_get_anim_channel` |

- **Channel targets.** A channel targets a bone (skeleton and bone id), a node, or a mesh's morph weights. It carries translation, rotation (quaternion xyzw), scale or weights. Interpolation is step, linear or cubic spline, with times in seconds, strictly increasing.
- **Channel values.** Values are **absolute local** transforms in UISG. The host checks every channel and rejects one that is inconsistent.
- **Reporting losses.** A v1 exporter cannot see images, textures, material extras or clips, so the host reports them as Dropped for it (`EXPORT_*_DROPPED`). A v2 exporter sees everything. It must report whatever it cannot write itself, or the conformance suite flags silent loss.
- **Templates and examples.** The SDK templates stay on version 1 as the smallest working plugin. `formats/gltf` is a complete v2 example.

### Version 3: rig data

- **Opting in.** Declare `api_version: RIG_API_V3` in `RigPluginInfo` and `api_version = "3"` in `plugin.toml`. Read the v3 fields only when `RigHost.api_version` is 3 or more. A v3 plugin keeps every v1 and v2 function.
- **v3 functions.** These are appended to `RigHost` after the v2 fields (ADR-0053):

| Write | Read |
|---|---|
| `scene_set_rig_json(scene, json)`: merge rig data into an import scene | `scene_get_rig_json(scene, &json)`: all rig data; host memory, valid until your call returns, do not free |

- **What it carries.** The rig data is one JSON document, `"schema": "bonewrite.rig/1"`, specified field by field in `docs/RIG_DATA_JSON.md`. It holds:
  - per bone: side, semantic tags, standard mappings, joint limits, symmetry partner, display, envelope and plugin properties;
  - for the rig: constraints, opaque constraints, attributes, selection sets, symmetry, expressions and rigid attachments.
- **References.** References use the ABI's identifiers:
  - skeleton, mesh and node handles;
  - bones as `{"skeleton": handle, "bone": index}`;
  - morphs as `{"mesh": handle, "morph": index}`.

  An importer adds skeletons, bones, meshes and morphs first, then sets the rig data that refers to them.
- **Setting.** Only the bones and the `rig` fields you list change, and a listed `rig` list replaces the scene's list.
  - The host validates everything. A rejected part gets a `RIG_JSON_REJECTED` report entry with its JSON path, and the valid parts are still applied. The call then returns `RIG_ERR_INVALID`, so continue if you want to keep them.
  - Unknown fields get a `RIG_JSON_UNKNOWN_FIELD` warning.
  - Invalid JSON or a wrong `schema` applies nothing.
  - On an export scene the call returns `RIG_ERR_PERMISSION`.
- **Rust SDK.** `SceneReader::rig_json() -> Option<String>` and `SceneWriter::set_rig_json(&str) -> Result<(), i32>`, gated by `Host::require_v3()`. They return `None` / `Err(RIG_ERR_UNSUPPORTED)` on an older table. Parse the text with any JSON library; the SDK itself stays dependency-free.
- **Reporting losses.** For v1 and v2 exporters, the host keeps reporting all rig data as Dropped (`EXPORT_CONSTRAINTS_DROPPED`, `EXPORT_BONE_LIMITS_DROPPED`, ...).
  - A v3 exporter receives it, so the host no longer reports it. **Report every part you cannot write yourself**, for example `report_add(report, RIG_CAT_DROPPED, ..., "MYFMT_CONSTRAINTS_DROPPED", ...)`.
  - The host still reports node tags, node visibility, stored diagnostics, and rig references it could not translate (`EXPORT_RIG_REFERENCES_UNRESOLVED`).
- The built-in glTF plugin uses version 3 for VRM (ADR-0054; `formats/gltf/src/vrm.rs` reads the rig JSON, `vrm_export.rs` reports its own `EXPORT_*_DROPPED` losses). It is a worked example of a v3 plugin that still runs on a v2 host: there it reports `VRM_RIG_API_UNAVAILABLE` and keeps the data in the extension bag. The other built-in formats stay on version 2.

### Version 4: suggesters

Version 4 (ADR-0066 slice 2) leaves `RigHost` exactly as in v3 and adds one optional export for the kind `suggester` (`RIG_KIND_SUGGESTER`):

```c
typedef struct RigSuggesterV1 {
    int32_t (*suggest)(RigHost *h, const RigScene *scene, int32_t mesh,
                       const char *options_json, const char **out_suggestion_json);
    const char *(*options_schema_json)(void);
} RigSuggesterV1;
RIG_EXPORT const RigSuggesterV1 *rig_get_suggester(void);   /* looked up only for api_version >= 4 */
```

- **What it does.** `suggest` reads the export-style scene (`scene_get_*`), looks at mesh handle `mesh` and, on `RIG_OK`, sets `*out_suggestion_json` to one `bonewrite.suggestion/1` document (`RIG_SUGGESTION_SCHEMA`, `docs/SUGGESTION_JSON.md`). Its `"mesh"` is the **ABI handle**; the host turns it into the scene's mesh id. Bonewrite's suggestion intake is the only reader: the answer is validated, measured and offered as the editable proposal `skeleton.learned`, never applied by itself.
- **Ownership.** The returned string is plugin memory and must stay valid until your next call into the plugin; the host copies it at once. In Rust, keep it in a `static SuggestionSlot` and return `unsafe { SLOT.hand_out(&text, out) }` (`out` being the host's `out_suggestion_json`).
- **Options.** `options_json` is never NULL (`"{}"` when empty) and is validated against `options_schema_json()` first. Options listed in `[suggester] path_options` name files: the host canonicalises each and allows `read_file` in its directory (with the `read_files` capability), as it does for an import file.
- **Out of process only.** The host never loads a suggester into the editor or CLI process. It runs in `bonewrite-worker` (ADR-0029), so a crash, a panic or a hang is a report entry (`WORKER_CRASHED`, `WORKER_TIMEOUT`) and the editor carries on. Without the worker the load fails with "suggesters run only in bonewrite-worker". A suggester gets no `network` capability (ADR-0011).
- **Not WASM.** The WASM tier refuses kind `suggester`.
- **Compatibility.** A v1 to v3 manifest may still list `suggester` (it always could); it loads with the note "kind 'suggester' needs api_version 4" and is not run. A v3 host refuses a v4 plugin as an unsupported API version.
- **Rust SDK.** Build `RigSuggesterV1` and export it with `bw_plugin_abi::export_suggester!(get_suggester)` next to `export_plugin!`; `plugins/examples/echo-suggester` is complete. Statically linked built-ins cannot be suggesters.
- **Using it.** CLI `--suggester <plugin-id> [--suggester-options <json>]` with `--propose` (docs/CLI_REFERENCE.md), and **Assist → Run suggester** in the Studio.

Report categories:

| Category | Use |
|----------|-----|
| `RIG_CAT_READ` | information |
| `RIG_CAT_CONVERTED` | changed representation, same meaning |
| `RIG_CAT_APPROXIMATED` | close but not exact |
| `RIG_CAT_DROPPED` | data lost |
| `RIG_CAT_WARNING` | warning |
| `RIG_CAT_ERROR` | error |

A change that no report entry declares is *silent loss*, which the spec
forbids and the conformance suite fails.

## 6. The Rust SDK

`bw_plugin_abi` (MIT, `crates/plugin-abi`) mirrors the header with
layout-pinned types and adds `bw_plugin_abi::sdk`:

- `guard(|| ...)` catches panics and returns `RIG_ERR_INTERNAL`. Wrap every
  `extern "C"` entry in it.
- `Host` is a safe view of `RigHost`: `read_file`, `write_file`, `log`,
  `progress`, `checkpoint` (progress plus a cancel check that returns
  `Err(RIG_ERR_CANCELLED)`) and `report_add`.
- `SceneWriter` provides `add_skeleton`, `add_bone(BoneArgs)`, `add_mesh`,
  `set_metadata`, `set_extension` and `report`. `SceneReader` provides
  `skeleton`, `bone` (`BoneInfo`) and the `*_count` / `extension` accessors.
- `cstr_arg`, `options_json` and `c_string` convert arguments.
- `PluginEntry` + `export_plugin!(ENTRY)` emit the five `rig_*` symbols.
  The same `ENTRY` also registers the plugin statically, which is how the
  built-in formats work.

### A complete format plugin

`sdk/templates/rust-format-plugin/src/lib.rs` is a complete importer and
exporter in 98 lines: a toy text skeleton format, `.bonelist`. Its
structure:

```rust
use bw_plugin_abi::{sdk::*, *};

static INFO: RigPluginInfo = RigPluginInfo { api_version: RIG_API_V1, plugin_id: c"com.example.bonelist".as_ptr(), kinds: RIG_KIND_IMPORTER | RIG_KIND_EXPORTER };

fn read(host: Host<'_>, path: &str, scene: *mut RigScene) -> Result<(), i32> {
    host.checkpoint(0.0, "reading")?;                  // progress + cancellation
    let data = host.read_file(path)?;                  // capability-checked I/O
    let mut w = SceneWriter::new(host, scene);
    let bones = parse(&String::from_utf8_lossy(&data)).map_err(|e| {
        w.report(RIG_CAT_ERROR, RIG_SEV_HIGH, "BONELIST_SYNTAX", &e);   // say why
        RIG_ERR_FORMAT
    })?;
    let sk = w.add_skeleton("bonelist")?;
    for (i, (name, parent, v)) in bones.iter().enumerate() { /* w.add_bone(sk, &BoneArgs { .. })? */ }
    Ok(())
}
extern "C" fn import(h: *mut RigHost, path: *const c_char, _opt: *const RigImportOptions, scene: *mut RigScene) -> i32 {
    let (Some(host), Some(path)) = (unsafe { Host::from_raw(h) }, unsafe { cstr_arg(path) }) else { return RIG_ERR_INVALID };
    guard(|| read(host, path, scene).map_or_else(|e| e, |()| RIG_OK))
}
// validate(): host.report_add(report, RIG_CAT_DROPPED, ..) for everything .bonelist cannot hold
// write():    SceneReader -> text -> host.write_file(path, bytes)

static IMPORTER: RigImporterV1 = RigImporterV1 { can_read, probe, read: import, options_schema_json: no_options };
static EXPORTER: RigExporterV1 = RigExporterV1 { validate, write, options_schema_json: no_options };
const ENTRY: PluginEntry = PluginEntry { info, init, shutdown, get_importer: Some(get_importer), get_exporter: Some(get_exporter), manifest_toml: include_str!("../plugin.toml") };
bw_plugin_abi::export_plugin!(ENTRY);
```

Build and package it:

```sh
cargo build --release --manifest-path sdk/templates/rust-format-plugin/Cargo.toml
mkdir -p mypkg/bin/linux-x86_64
cp sdk/templates/rust-format-plugin/plugin.toml mypkg/
cp sdk/templates/rust-format-plugin/target/release/librust_format_plugin.so mypkg/bin/linux-x86_64/
```

The template has its own `[workspace]` and depends only on
`bw_plugin_abi`, so copy it out of the repository and point the path
dependency at your copy of `crates/plugin-abi`. `plugins/examples/bvh` is a
larger example with options (`scale`, `frame_time`), an extension-bag
round trip and a full pre-flight report.

### C

`sdk/templates/c-format-plugin/bonelist_plugin.c` is the same plugin in
C99. It compiles warning-free with `cl /W4 /WX` and `cc -Wall -Wextra
-Werror`; see its README for the `cl /LD` and `-shared -fPIC` commands.

### Options

`options_schema_json()` returns the JSON Schema subset of ADR-0011: a root
`object` with `properties`, `required`, `additionalProperties: false`, and
per property `type`, `enum`, `minimum`, `maximum` and `default`. The host
validates user options against it, fills in the defaults, and passes the
complete object as `RigImportOptions.options_json`. The UI draws the option
dialog from the schema. Give every option a default: the conformance suite
checks that `{}` is accepted.

## 7. WASM plugins

For a portable, sandboxed plugin, ship `module.wasm` instead of `bin/`. The
guest ABI is `bonewrite-wasm/1` (ADR-0027). The guest SDK is
`sdk/wasm-guest` (`bonewrite_wasm_guest`, MIT), and complete examples are
`plugins/examples/wasm-ply` (importer + exporter) and
`plugins/examples/wasm-mirror-names` (a script). WASM plugins have no
WASI: all I/O goes through the host, with fuel and memory limits. The
manifest is the same.

## 8. Template packs

A template pack is data only:

```toml
id = "com.example.creature-pack"
name = "Creature pack (example)"
version = "0.1.0"
api_version = "1"
kinds = ["template_pack"]
```

Each `templates/*.toml` file is a `bonewrite.template/1` rig template: the
same format as `assets/templates/`, documented in `crates/templates`
(`bw_templates`). A template declares:

- **parameters:** int, float, bool or enum, with defaults and ranges;
- **landmarks:** with `mirror` names;
- **modules:** chains along a `path` of landmarks or offsets, with
  `segments`, `attach = "module@first|last|<n>"`, `repeat = { count,
  mirror, step }`, `when` conditions, roles, weighting, IK and constraints.

See `plugins/examples/creature-pack/templates/centipede.toml` (segment and
leg-pair counts are parameters) and `bat.toml` (wing fingers). Template ids
must not clash with the built-in templates or with each other.

## 9. Distributing: `bonewrite plugin pack` / `install`

```sh
bonewrite plugin pack <package-dir> <out.rigplugin>      # deterministic zip
bonewrite plugin install <dir|file.rigplugin> [--approve <capability>]... [--approve-all]
bonewrite plugin list | inspect | enable | disable | rollback | uninstall ...
```

`install` validates the package before anything changes: entry names,
limits, manifest, code for this platform. It installs into
`<user data>/plugins/<id>/`, records approvals, and rolls back if loading
fails. Updates keep the previous version for `rollback`. See ADR-0026.

## 10. Conformance suite

`bw_conformance` (`crates/conformance`) checks a package directory the way
the host will use it. From the command line:

```
bonewrite plugin test <package-dir> [--samples <dir>] [--bless] [--report json]
```

It loads the package on its own, with the WASM and worker loaders but
without the built-ins, and exits 0 when no check fails and 9 when one does.
From Rust:

```rust
use bw_conformance::{ConformanceOptions, Registry, run};

let mut registry = Registry::default();
let report = run(&mut registry, Path::new("path/to/package"), &ConformanceOptions::from_env());
print!("{}", report.to_text());             // or report.to_json_string()
std::process::exit(report.exit_code());     // 0 = no check failed, 1 = a check failed
```

| Check | Passes when |
|-------|-------------|
| `manifest` | `plugin.toml` is valid and the library for this platform exists |
| `load` | the host loads it: ABI version, id, kinds, no duplicate id |
| `options.import` / `options.export` | the schema is a JSON object schema that accepts `{}` |
| `samples` | (fails only when an importer ships no sample) |
| `import:<s>` | each `samples/*.<ext>` imports with no Error entry |
| `golden:<s>` | scene and report codes equal `samples/<s>.expected.json` |
| `determinism:<s>` | two imports are identical and two exports are byte-identical |
| `roundtrip:<s>` | export, then re-import, is not silent loss: every difference is declared in a report |
| `robust.truncated:<s>`, `robust.empty`, `robust.random` | broken input does not panic or hang, and a failure has an Error or Warning entry |
| `robust.export_empty` | exporting an empty scene ends cleanly |
| `cancel.import` / `cancel.export` | a set cancel flag ends the operation as cancelled |
| `templates`, `templates:<file>` | every template loads, generates with default parameters and validates |
| `options.suggest` | a suggester's schema is a JSON object schema (`{}` may be refused) |
| `samples` (suggester) | fails when there is no `samples/<name>.suggest.json` (the options of one run) |
| `suggest:<name>.suggest.json` | the suggester runs on a fixed column mesh (IR id 7, handle 0) with no Error entry; relative `path_options` values are resolved against the samples directory |
| `intake:<name>.suggest.json` | Bonewrite's suggestion intake accepts the answer |
| `golden:` / `determinism:<name>.suggest.json` | the answer and report codes equal `<name>.suggest.json.expected.json`; two runs are identical |
| `cancel.suggest` | a set cancel flag ends the suggestion as cancelled |

- **Goldens.** Create or refresh them with `BW_BLESS=1`, then review the
  diff.
- **Packages under test.** The suite approves the package's declared
  capabilities for the run and unloads the package afterwards.
- **Determinism of the report.** Reports are deterministic and contain no
  temporary or absolute paths.
- **Time budget.** `ConformanceOptions::time_budget`, 30 s per operation by
  default. When it runs out, the cancel flag is set and the check fails.
- **Limit.** A native plugin that never polls `is_cancelled`, or that
  aborts the process, cannot be contained in-process. Run untrusted code in
  the worker tier (ADR-0029) or as WASM.

The repository tests run the suite on the STL package, the BVH example,
both templates (the C one is compiled with MSVC or `cc` when available),
the creature pack, the echo suggester and on deliberately broken packages
(`crates/conformance/tests/`). `bonewrite plugin test` runs a suggester
through `bonewrite-worker`. The M6 exit test
(`crates/cli/tests/m6_exit.rs`) builds the BVH and WASM PLY examples outside
the workspace, runs `bonewrite plugin test`, `pack` and `install` on them and
converts files with the unchanged `bonewrite` binary.
