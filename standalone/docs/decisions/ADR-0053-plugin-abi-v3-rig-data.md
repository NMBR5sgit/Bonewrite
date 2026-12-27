# ADR-0053: Plugin ABI v3 — rig data JSON

Status: ACCEPTED (2026-12-25). The owner asked that native plugins be able to read and write the rig data. No new crates.

## Context

- A v1/v2 plugin sees the meshes, skins, skeletons, bones, morphs, materials, images, textures and animation clips. It does not see the rig data:
  - per-bone side, semantic tags, standard mappings, joint limits, symmetry partner, display settings, envelopes and plugin properties;
  - the `IrRig`: constraints, opaque constraints, attributes, selection sets, symmetry settings, expressions and rigid attachments.
- So a third-party importer cannot set any of it, and a third-party exporter cannot write it. The host reports all of it as `EXPORT_*_DROPPED` (ADR-0018, ADR-0049).
- The rig data is a large, nested and still-growing model: 14 constraint kinds, targets, driver sources and expressions. A C struct per record would freeze its shape in the ABI, and every new field would cost an ABI version.

## Decision

- **Version.**
  - `RIG_API_VERSION = 3`, with a new `RIG_API_V3`. `RIG_API_VERSION_MIN` stays 1.
  - v1 and v2 plugins load and behave exactly as before. The host stamps `RigHost.api_version` with the version the plugin declared.
- **Two functions are appended to `RigHost`** after the v2 fields. Nothing is reordered.

  ```c
  int32_t (*scene_get_rig_json)(const RigScene *s, const char **out_json);  /* offset 8 + 48*8 */
  int32_t (*scene_set_rig_json)(RigScene *s, const char *json);            /* offset 8 + 49*8 */
  ```

  - `RigHost` grows to `8 + 50*8` bytes.
  - `RIG_HOST_V2_SIZE` marks the end of the v2 prefix.
  - The Rust layout tests and `tests/c/layout_check.c` pin the new offsets.
- **Strings.** `scene_get_rig_json` follows the convention of `scene_get_metadata` and `scene_get_extension`. `*out_json` is host memory, cached on the scene and valid until the plugin call that obtained it returns. The plugin does not free it.
- **One JSON document** with schema id `"bonewrite.rig/1"`, specified field by field in `docs/RIG_DATA_JSON.md`.
  - It reuses the IR's serde forms: constraint kinds tagged by `type`, targets tagged by `kind`, and so on.
  - Every reference is rewritten in ABI terms:
    - skeleton, mesh and node handles (indices);
    - bones as (skeleton handle, bone index);
    - morphs as (mesh handle, morph index);
    - the symmetry partner as a bone index.
  - The host converts these to and from IR ids, so ids never cross the boundary.
  - The schema only grows additively. A breaking change needs a new schema id.
- **Get** returns everything. Rig references that cannot be written in ABI terms (dangling in the scene) are left out and listed in an informational `unresolved` array.
- **Set** is a merge, and only on import scenes (`RIG_ERR_PERMISSION` otherwise):
  - listed bones get their present fields replaced;
  - each present `rig` list replaces the scene's list.
  - The host parses and validates the document. Invalid JSON, a missing schema or an unknown schema applies nothing. They return `RIG_ERR_INVALID` or `RIG_ERR_UNSUPPORTED`, with an Error entry.
  - Otherwise every rejected part (wrong type, out of range, dangling reference) gets a Dropped `RIG_JSON_REJECTED` entry that names its JSON path, and the valid parts are still applied. The call then returns `RIG_ERR_INVALID`.
  - Unknown fields get a Warning `RIG_JSON_UNKNOWN_FIELD`. Nothing is dropped silently.
- **SDK** (`bw_plugin_abi::sdk`, still dependency-free):
  - `Host::require_v3()`;
  - `SceneReader::rig_json() -> Option<String>`;
  - `SceneWriter::set_rig_json(&str) -> Result<(), i32>`.
  - On v1/v2 tables they return `None` / `Err(RIG_ERR_UNSUPPORTED)`, the same gating as v2.
- **Export loss reporting** (`report_unexposed_for`):
  - **v1/v2 exporters:** unchanged. The host still reports every rig `EXPORT_*_DROPPED` code.
  - **v3 exporters:** they receive the rig data, so the host no longer reports these codes:
    - `EXPRESSIONS`, `BONE_ENVELOPES`, `RIGID_ATTACHMENTS`, `SYMMETRY`;
    - `CONSTRAINTS`, `OPAQUE_CONSTRAINTS`, `ATTRIBUTES`, `SELECTION_SETS`;
    - `BONE_SIDE`, `BONE_TAGS`, `BONE_LIMITS`, `BONE_PARTNERS`, `BONE_DISPLAY`, `BONE_PROPERTIES`.

    The exporter must report whatever of it the format cannot hold, as v2 exporters already do for images and clips. The host does report `EXPORT_RIG_REFERENCES_UNRESOLVED` for references the exporter never received.
  - **Every version:** `EXPORT_NODE_TAGS_DROPPED`, `EXPORT_NODE_VISIBILITY_DROPPED` and `EXPORT_DIAGNOSTICS_DROPPED` stay host-reported. No ABI version carries node tags, node visibility or stored diagnostics.
- **Built-ins stay v2.** glTF, FBX and the other built-in formats are not upgraded by this change. WASM plugins exchange the whole `IrScene` as JSON and are not affected.

## Consequences

- Third-party plugins can carry the full rig (VRM humanoid maps, URDF joints, expressions, constraints) without a new ABI version for each rig field.
- The JSON is parsed at the boundary, so a plugin needs a JSON library. In return the C header stays small, and old plugins never see a new field.
- Validation lives in one place (`crates/plugin-host/src/rig_json.rs`), and `bw_ir::validate` still runs after every import, so a v3 importer cannot inject references that point nowhere.
- A v3 exporter that ignores the rig data now loses it without a host report. The conformance suite's silent-loss checks and this ADR make that the exporter's responsibility, as for v2.
- Spec §9.7 lists v2; the owner decides when to update it. (Updated at the owner's request on 2026-12-27: §9.7 now describes v3 and v4.)
