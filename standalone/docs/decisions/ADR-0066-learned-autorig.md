# ADR-0066: Learned auto-rigging (Stage C): bring your own model

Status: ACCEPTED (2026-12-25), option B′ chosen by the owner; slice 1 is being built, slice 2 needs a separate decision. This ADR requests a decision on spec §11.3 "Stage C — learned auto-rigging", §7.8 "AI-assisted auto-riggers (optional plugin category)" and the open `suggester` plugin kind (`RIG_KIND_SUGGESTER`; "accepted in manifests; no host entry points", `PLUGIN_GUIDE.md`). The evidence is in `docs/research/LEARNED_AUTORIG.md`, with sources for every licence and requirement. Builds on ADR-0009 (licensing), ADR-0011 (capabilities), ADR-0019 (weights), ADR-0027 (wasm), ADR-0029 (worker), ADR-0030/0031 (proposals, Stage A/B) and ADR-0053 (ABI v3).

## Context

- Bonewrite already proposes editable, measured skeletons with no ML (ADR-0031): a curve skeleton and chain classifier, a humanoid fit, template and region fits, and rigid parts. Weights come from BBW, heat diffusion, geodesic voxel or envelope with a fallback chain (ADR-0019). Everything is deterministic and CPU-only.
- Learned methods (UniRig, SkinTokens, Puppeteer, MagicArticulate, RigAnything, Make-It-Animatable and others) promise better semantic skeletons and artist-like weights on stylised or oddly posed shapes. The research found that:
  - **No method has redistributable weights trained on clean data.** Permissive code and weight licences sit on training data with restrictive terms:
    - Mixamo's terms ban ML training and name "weights";
    - ModelsResource game rips are non-commercial by the site's own terms;
    - Objaverse objects carry per-object licences, NC among them;
    - SMPL terms restrict models trained for commercial use;
    - HumanRig data is CC-BY-NC.

    Some methods also need non-commercial or copyleft sub-models (PartField, Michelangelo), and some are research-only or GPL themselves (RigAnything, RigNet, TARig).
  - **Every arbitrary-category method is CUDA-GPU-first** (UniRig more than 8 GB, SkinTokens at least 14 GB). The only CPU paths are unverified third-party ONNX exports of 0.8–2.9 GB.
  - **Rust inference is possible** (`ort`, `tract`, `candle`, `burn`, all MIT OR Apache-2.0). But only `ort` covers the needed ops without a per-model port, and it brings a native ONNX Runtime library.
  - **The wasm tier cannot host these models**: no threads, 32-bit memory (ADR-0027).
- Constraints: MIT OR Apache-2.0 product (ADR-0009); CPU-only must keep working; a deterministic core; automation must be editable, measurable and fail gracefully (ADR-0030); offline, with no upload.

## Options

- **A. Ship nothing learned.** Close §11.3 as "not pursued". Honest and cheap, but the `suggester` kind stays a dead end.
- **B′. Bring your own model (recommended).** Bonewrite ships no weights, no ML runtime in core and no model download.
  - (1) Slice 1: a versioned **suggestion JSON** intake, so the output of any external rigger (run by the user, under its licence) becomes an ordinary, validated, editable Bonewrite proposal.
  - (2) Slice 2 (later, separate decision): an out-of-process **`suggester` plugin entry point** (ABI v4), so third parties can package a runner as a native plugin that the user approves.
- **C. Optional first-use download of a named checkpoint** (pinned URL and SHA-256, licence screen). Technically easy, but Bonewrite would be recommending weights whose training-data terms it cannot honour. Not recommended today.
- **D. Train a Bonewrite model on clean data.** No adequately sized, rigged, permissively licensed dataset is known. A research programme; revisit only if one appears.

## Decision (proposed)

Option **B′**. Slice 1 now, slice 2 only after slice 1 has users.

### Where it plugs in

```
  external rigger (user's own UniRig/SkinTokens/... run, or slice-2 suggester plugin in a worker)
        │  bonewrite.suggestion/1 JSON  (joints, parents, names?, confidence?, weights?, provenance)
        ▼
  bw_autorig::learned::intake(scene, mesh, json, settings, limits) -> Result<Proposal, AutoError>
        │  parse → validate → quantise → build_new_skeleton → (optional) weights
        ▼
  ProposalKind::Skeleton, id "skeleton.learned", tag autorig:learned
        │  ranked with the Stage A/B proposals by suite::rank (no specificity bonus)
        ▼
  user previews → applies (one undo step) → edits with manual tools
```

- **New module `crates/autorig/src/learned.rs`**, reusing `skeleton::build_new_skeleton`, `eval` metrics, `raycast` inside-volume tests and `bw_skinning::{auto_weights, check_skin}`. No new crate and no new dependency beyond the existing serde stack.
- **Schema `bonewrite.suggestion/1`**, documented in `docs/SUGGESTION_JSON.md`, additive-only like `bonewrite.rig/1` (ADR-0053):
  - `schema`, `mesh` (handle or name);
  - `space`: `"world"` or `"mesh"`;
  - `units_per_meter?`;
  - `joints: [{name?, position: [x,y,z], parent: index|null, confidence?: 0..1}]`;
  - `weights?`, sparse: `[{vertex, joint, w}]`. Vertex indices refer to the mesh as imported. A vertex-count mismatch rejects the weights, not the skeleton;
  - `provenance: {tool, tool_version?, model?, model_sha256?, model_licence?, runtime?, settings?}`.

  Unknown fields produce warnings, never silent loss.
- **Validation (host, deterministic)**. Any failure here returns `AutoError::Unsuitable` with the JSON path:
  - finite numbers;
  - 1..=`max_suggested_joints` joints (default 512);
  - parents form a forest with no cycles, and every parent index is in range;
  - zero-length bones merged or rejected;
  - names sanitised and de-duplicated with `_N` suffixes;
  - positions quantised to 1e-6 of the mesh bounding-box diagonal before use, so identical JSON gives byte-identical commands across machines.
- **Confidence is the host's, not the model's.**
  - The proposal's confidence is recomputed from host metrics, using ADR-0031's terms:
    - `joints_inside` share (weight 0.4);
    - `coverage` of vertices by nearest-bone segmentation (0.2);
    - symmetry `pairing` when a symmetry plane is known (0.15);
    - `clean`: a single root per island, with no joints outside the bounds (0.15);
    - `bone_length_sanity`: no bone shorter than 0.5 % or longer than 75 % of the diagonal (0.1).
  - The model's own mean confidence, if any, is reported as the metric `learned.model_confidence` and never used in ranking.
  - A suggestion therefore cannot outrank a better Stage B skeleton just by claiming certainty.
- **Weights.**
  - By default the classic solver runs on the proposed skeleton (`WeightSettings` as for `weights.auto`).
  - With `use_suggested_weights: true` the suggested weights are clamped, pruned, limited and normalised, then checked with `check_skin`. If they have hard errors, or leave more than 1 % of vertices empty, they are dropped and the classic solver runs. A `SKIN_METHOD_FALLBACK`-style warning (`LEARNED_WEIGHTS_REJECTED`) names the reason.
  - Either way the weights are a separate `weights.*` proposal applied after the skeleton, as today.
- **Reporting.**
  - The proposal's `evidence` lists the provenance fields verbatim: tool, model, hash and the licence string the tool declared.
  - `warnings` states plainly that Bonewrite did not produce or verify the model, and that its licence and training data are the user's responsibility.
  - The provenance is also stored on the created skeleton as plugin properties (`learned.*`), so it survives save and export reports.
- **Fallback.** Intake errors never block anything else: `suite` still runs every Stage A/B analyser and reports the intake failure in `failures` as `("learned", reason)`. With no suggestion supplied, behaviour is exactly as today.
- **Surfaces.**
  - CLI: `--suggest <file.json>`, which adds the `learned` analyser to `--propose`, with `--apply skeleton.learned`.
  - MCP: the same through the existing propose/apply tools, with an optional `suggestion_json` argument.
  - Studio: "Load skeleton suggestion…" in the Analyse panel.
  - All three are offline; none fetches anything.

### Slice 2 (outline only; needs its own acceptance)

- ABI v4 appends `RigSuggesterV1 { int32_t (*suggest)(const RigScene*, int32_t mesh, const char *options_json, const char **out_suggestion_json); }` for kind `suggester`. It returns `bonewrite.suggestion/1`, so slice 1's intake is the only consumer.
- Suggesters always run **out of process** in `bonewrite-worker` (ADR-0029, new request `suggest`), so a crashing CUDA stack or a GPL runner never shares the editor's address space. They get no `network` capability by default (ADR-0011). Manifest keys `model_licence` and `model_sha256` are shown in the approval dialog.
- The wasm tier stays importer/exporter/script only.
- Bonewrite does not ship a suggester. A reference "echo" suggester (returns the JSON file it is given) is the SDK example and the conformance test.

### Determinism contract

- Deterministic: suggestion JSON → proposal, and everything after it (classic weights, apply, undo).
- Not guaranteed: what any external model or suggester produces (GPU kernels, thread counts and CPU-specific kernels vary). Golden tests therefore use recorded JSON only. Recorded provenance makes a run explainable.

## Slice 1: acceptance tests

All run on CPU in CI, with no network and no ML dependency. Fixtures are CC0 (`assets/fixtures/*.glb`), and suggestion JSONs are generated in tests from those fixtures' own reference rigs.

1. **Round trip.** For `quadruped_skeleton.glb` and `snake_16bone.glb`, build a suggestion from the file's skeleton (strip the skin), run intake, and apply. Mean joint error is 0 (within quantisation) by `eval`; structure matches; `check_skin` reports no hard errors after classic weights.
2. **Noise.** The same with joints jittered by a seeded 2 % of the diagonal. The proposal applies, confidence is ≥ 0.4, and `eval` mean error is ≤ 3 %.
3. **Hostile input**, one case each. Expected: `Unsuitable` with the JSON path, no panic and no scene change:
   - NaN;
   - a parent cycle;
   - a parent out of range;
   - 0 joints;
   - more than the joint limit;
   - an unknown schema;
   - duplicate names, which instead get sanitised with a warning.
4. **Lying model.** A suggestion with every `confidence: 1.0` but half its joints outside the mesh. Host confidence is < 0.4 (Low), with a `joints_inside` warning. It ranks below the Stage B curve skeleton on the same mesh.
5. **Weights opt-in.**
   - Valid sparse weights are used, and `check_skin` passes.
   - Weights for a different vertex count are rejected with `LEARNED_WEIGHTS_REJECTED`, the classic solver runs, and the skeleton is still proposed.
6. **Determinism.** The same JSON twice, and the same JSON with fields reordered, give byte-identical serialised proposals (serde JSON compare).
7. **Undo.** Apply, then undo, restores the scene exactly (existing corpus-runner check).
8. **Provenance.** `evidence` contains tool, model and hash. The skeleton carries `learned.*` properties after save/load through the native project.
9. **No-suggestion regression.** `--propose all` output is unchanged from before (golden file) when `--suggest` is absent.
10. **CLI and MCP parity.** The CLI `--suggest f.json --propose all --apply skeleton.learned --export out.glb` and the MCP equivalent produce identical GLB bytes.

Stop condition for slice 1: tests 1–10 green, `docs/SUGGESTION_JSON.md` written, no new dependency in `Cargo.lock`, and THIRD_PARTY.md unchanged.

## Consequences

- Bonewrite can use learned rigs honestly: it neither ships nor endorses any model, and the user's licence choice stays the user's.
- Spec §11.3 points are met only partly:
  - met: confidence and uncertainty display; human confirmation before commit; optional and offline;
  - not met: Bonewrite-owned specialised models and a Bonewrite training/evaluation set (Option D, deferred).
- CPU-only users lose nothing; GPU users with their own tools gain a clean intake.
- If a rigged dataset with clean licences and a permissive model trained on it appear later, Option C or D can be reopened without changing slice 1. The intake is the same.
- Owner action: choose A, B′ (recommended), C or D. On B′, accept slice 1's tests as the stop condition.

## Implementation (slice 1)

Slice 1 is implemented as specified above, with these concrete choices:

- **Code.** `bw_autorig::learned` (`intake`, `parse`, `run`), wired in by `suite::propose_with(scene, mesh, kinds, suggestion, limits)`; `suite::propose` is `propose_with(.., None, ..)`. `learned` is not in `KINDS`: it runs only when a suggestion is given, so `--propose all` is unchanged.
- **Properties.** Plugin-property keys must be `ns:key`, so the provenance is one property `learned:provenance` (tool, versions, model, hash, licence, runtime, settings, `schema` and a `fingerprint` of the canonical document) on every root bone of the created skeleton.
- **`mesh`** is the scene mesh id as `inspect_model` and the analysis results report it, or a unique mesh name. Slice 2 suggesters would get ABI handles, and the host would convert them.
- **Weights.** `weights.learned` is proposed in the run after `skeleton.learned` is applied (the skeleton is found by its fingerprint and must be unedited), so the skeleton and weights stay separate undo steps. A vertex index outside the mesh is already warned on `skeleton.learned`.
- **Coverage** counts a sampled vertex when its nearest bone has its midpoint (and, for a non-leaf bone, its tail joint) inside the volume and lies within 15 % of the diagonal. Without the reach limit, a model that throws half its joints out of the body still scored 0.41, because vertices of the lost limbs counted under the torso bones.
- **Surfaces.** CLI `--suggest` and `--use-suggested-weights`. MCP `suggestion_json` (inline object or text, never a path) and `use_suggested_weights` on `analyse_model` and `rig_model`; with a suggestion, `merge_meshes: auto` does not merge. Studio: **Load skeleton suggestion…**, **Use suggested weights** and **Forget suggestion** in the Assist panel.
- **Tests.** 1–8: `crates/cli/tests/learned_suggest.rs` (`t1_` … `t8_`, plus truncation fuzzing and the CLI flags). 9: `crates/cli/tests/propose_golden.rs`, recorded before the change. 10: `crates/mcp/tests/learned_parity.rs`. Studio: `crates/app-ui/src/tests_learned_panel.rs`. Unit tests are in `learned.rs`.
- No new crate or dependency; THIRD_PARTY.md unchanged. Slice 2 is not started.

## Implementation (slice 2)

Slice 2 is implemented under this ADR rather than a new one: the outline above was already accepted as the design, and these are its concrete choices. Where they deviate from the outline, the reason is given.

- **ABI v4** (append-only, as ADR-0053). `RIG_API_VERSION 4`, `RIG_API_V4`, `RIG_KIND_SUGGESTER (1u << 11)`, `RIG_SUGGESTION_SCHEMA "bonewrite.suggestion/1"`. `RigHost` is unchanged (still `RIG_HOST_V3_SIZE`). New:
  ```c
  typedef struct RigSuggesterV1 {
      int32_t (*suggest)(RigHost *h, const RigScene *scene, int32_t mesh,
                         const char *options_json, const char **out_suggestion_json);
      const char *(*options_schema_json)(void);
  } RigSuggesterV1;                                 /* 16 bytes on 64-bit */
  RIG_EXPORT const RigSuggesterV1 *rig_get_suggester(void);   /* only when api_version >= 4 */
  ```
  - *Deviation: `RigHost *h`.* The outline's signature had no host. A suggester then could not read the scene (`scene_get_*` live in `RigHost`), poll cancellation, report progress or read its model through the capability-checked `read_file`. Importers and exporters already take `h`.
  - *Deviation: `options_schema_json`.* Options are validated by the host against a schema for every other code kind (ADR-0011); a suggester's options (model path, thresholds) are no different.
  - *Ownership.* The returned string is plugin memory, valid until the next call into the plugin; the host copies it immediately. The SDK's `SuggestionSlot` implements this.
  - *Separate symbol.* The SDK's `PluginEntry` is not changed (that would break every v1–v3 Rust plugin's source); `export_suggester!` emits `rig_get_suggester`. Statically linked built-ins therefore cannot be suggesters, which matches "Bonewrite ships none".
- **Compatibility.** v1–v3 plugins load unchanged on the v4 host. A v1–v3 manifest that lists `suggester` (accepted since v1) loads with the note "kind 'suggester' needs api_version 4" and is never run. A v3 host refuses a v4 plugin as an unsupported API version, before calling any function.
- **Manifest.** Optional `[suggester]` table: `model_licence`, `model_sha256` (64 hex digits), `path_options` (options naming files; the host canonicalises them and grants `read_file` in their directories, as for an import file). Shown in the Studio install review and in `bonewrite plugin inspect` (text and `result.suggester`).
- **Isolation.** The native loader refuses a suggester ("suggesters run only in bonewrite-worker") unless the registry called `allow_in_process_suggesters()`. Only the worker process itself and opted-in tests do. The WASM loader refuses the kind. No `network` capability is granted.
- **Worker protocol** (additive; `PROTOCOL_VERSION` stays 1, because an older worker is never paired with a newer host: both ship together and are found side by side). Request `Suggest { id, mesh, options_json, granted, read_roots }` with the scene as the body; event `Suggested { id, report }` with the raw suggestion text as the body; `Info` gains `has_suggester` and `suggest_schema`. Crashes and timeouts are `WORKER_CRASHED` / `WORKER_TIMEOUT` report entries; the next call starts a new worker.
- **Host API.** `Registry::suggest(scene, mesh_id, OpOptions)` validates options, resolves `path_options`, maps the IR mesh id to its handle, runs the plugin and replaces the answer's `mesh` handle with the IR id. The answer then goes to `learned::intake` unchanged: there is still exactly one parser.
- **Surfaces.**
  - CLI: `--suggester <plugin-id>` and `--suggester-options <json>` with `--propose` (exclusive with `--suggest`; `--use-suggested-weights` works with either). The run report gets a `suggester` record. The intake is told the mesh the suggester ran on and refuses a suggestion for another one.
  - Studio: **Assist → Suggester / Options (JSON) / Run suggester**, shown only when a suggester is installed. The answer becomes the loaded suggestion; a failure keeps its report in the panel and changes nothing.
  - MCP: not added. MCP's `suggestion_json` takes data; running a plugin on behalf of an MCP client is a new trust decision (which plugin, which files its options may name) that this slice does not take. An MCP client can run the CLI suggester and pass the result as `suggestion_json`.
- **Reference suggester.** `plugins/examples/echo-suggester` returns the recorded file named by its `file` option (test directives `!CRASH`, `!PANIC`, `!HANG`, `!FAIL`). It is a workspace member for tests but is not shipped or bundled.
- **Conformance.** For a suggester the suite runs `options.suggest`, and per `samples/<name>.suggest.json`: `suggest:`, `intake:`, `golden:`, `determinism:`, plus `cancel.suggest`. The fixed input is a column mesh with IR id 7 (handle 0), so a suggester that confuses the two fails.
- **Tests.** `crates/plugin-host/src/tests_v4.rs`, `crates/worker/tests/suggester.rs` (worker equals in-process, capabilities, crash, panic, hang), `crates/conformance/tests/echo_suggester.rs`, `crates/cli/tests/suggester.rs` (golden `tests/golden/suggester_column.json` from recorded JSON), `crates/app-ui/src/tests_suggester_panel.rs`, and the C layout check.
- No new crate or dependency; THIRD_PARTY.md unchanged. Spec §9.7 still describes ABI v3 and is now outdated. (Updated at the owner's request on 2026-12-27: §9.6 shows `api_version = "4"` and §9.7 describes v3 and v4.)
