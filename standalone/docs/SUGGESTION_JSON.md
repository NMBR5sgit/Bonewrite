# Skeleton suggestion JSON (`bonewrite.suggestion/1`)

Bonewrite ships no machine-learning model, no ML runtime, and downloads
nothing. If you run an external auto-rigger yourself, under its own
licence, write its result as one UTF-8 JSON document in this format.
Bonewrite then turns it into an ordinary, editable proposal,
`skeleton.learned`, next to the classic analysers' proposals (ADR-0066,
slice 1).

- Studio: **Assist → Load skeleton suggestion…**
- CLI: `--suggest <file.json>` (see [CLI_REFERENCE.md](CLI_REFERENCE.md))
- MCP: the optional `suggestion_json` argument of `analyse_model` and `rig_model` (see [MCP.md](MCP.md))
- A **suggester plugin** (ABI v4, ADR-0066 slice 2) returns this document from code: CLI `--suggester <plugin-id>`, Studio **Assist → Run suggester**. It runs only in `bonewrite-worker`. Its `mesh` is the ABI mesh handle (a number), which the host replaces with the scene's mesh id before the intake. See PLUGIN_GUIDE.md, "Version 4: suggesters".

The host implementation is `crates/autorig/src/learned.rs`. Every source above goes through it.

## 1. Example

```json
{
  "schema": "bonewrite.suggestion/1",
  "mesh": 0,
  "space": "world",
  "units_per_meter": 1.0,
  "joints": [
    { "name": "root",  "position": [0.0, 0.10, 0.0], "parent": null, "confidence": 0.93 },
    { "name": "spine", "position": [0.0, 0.55, 0.0], "parent": 0 },
    { "name": "head",  "position": [0.0, 0.95, 0.0], "parent": 1 }
  ],
  "weights": [
    { "vertex": 0, "joint": 0, "w": 1.0 },
    { "vertex": 1, "joint": 1, "w": 0.6 },
    { "vertex": 1, "joint": 2, "w": 0.4 }
  ],
  "provenance": {
    "tool": "my-rigger",
    "tool_version": "1.2.0",
    "model": "my-model-large",
    "model_sha256": "3b0c…",
    "model_licence": "CC-BY-NC-4.0",
    "runtime": "onnxruntime 1.18 cpu",
    "settings": { "threshold": 0.5 }
  }
}
```

## 2. Fields

| Field | Required | Meaning |
|---|---|---|
| `schema` | yes | Exactly `"bonewrite.suggestion/1"`. Any other value is rejected at `$.schema`. |
| `mesh` | yes | The mesh the suggestion is for: its **id** (a number, as `inspect_model` and the analysis results report it) or its **name** (a string, which must be unique in the scene). |
| `space` | yes | `"world"`: positions are in scene (world) space. `"mesh"`: positions are in the mesh's own vertex space; the first node that shows the mesh places them. |
| `units_per_meter` | no | Positions are divided by this first (default 1, so metres). `100` reads centimetres. Must be greater than 0. |
| `joints` | yes | 1 to 512 joints (see §3). |
| `joints[i].name` | no | Bone name. Missing or empty: `joint_007` (the joint's index). |
| `joints[i].position` | yes | `[x, y, z]`, finite numbers. |
| `joints[i].parent` | no | Index of the parent joint, or `null`/missing for a root. |
| `joints[i].confidence` | no | The model's own confidence, 0 to 1. Recorded only (§4). |
| `weights` | no | Sparse skin weights, `[{vertex, joint, w}]`. Used only when switched on (§5). |
| `weights[k].vertex` | yes | Vertex index in the mesh **as imported** (the order Bonewrite shows). |
| `weights[k].joint` | yes | Joint index into `joints`. |
| `weights[k].w` | yes | Weight; clamped to 0..1. |
| `provenance` | yes | What produced the suggestion. Listed verbatim in the proposal's evidence and stored with the skeleton. |
| `provenance.tool` | yes | Name of the tool. |
| `provenance.tool_version`, `model`, `model_sha256`, `model_licence`, `runtime` | no | Strings, kept as given. `model_licence` is the licence the tool declares; Bonewrite does not check it. |
| `provenance.settings` | no | Any JSON value describing the run, kept as given. |

The schema is additive only: later versions may add fields, never change
the meaning of these. A field this version does not know is **not
silently dropped**: the proposal lists it as a warning
(`$.joints[3].radius: unknown field ignored (not part of bonewrite.suggestion/1)`).

## 3. Validation

Everything here is checked before anything is built. A failure is a
message that starts with the JSON path, for example
`$.joints[4].parent: index 999 is out of range (the suggestion has 16 joints)`.
In the suite it is listed under **Not proposed** as `learned`; the other
analysers always still run.

- **Numbers are finite.** `NaN`, `Infinity` and `-Infinity` (which some
  JSON writers emit) are reported at their path. A number too large for a
  double (`1e999`) is reported as invalid JSON at `$`.
- **1 to 512 joints** (`max_suggested_joints`).
- **Parents form a forest**: every parent index is in range and there is
  no cycle (`$.joints[0].parent: parent cycle through joints 0 → 2 → 1 → 0`).
  Joints do not need to be listed parent-first; Bonewrite sorts them,
  keeping the given order when it already is parent-first.
- **Zero-length bones are merged**: a joint at its parent's position
  (within 1e-5 of the bounding-box diagonal) becomes part of the parent,
  with a warning; its weights go to the parent bone.
- **Names are cleaned**: control characters become `_`, surrounding
  spaces are trimmed, names are cut to 64 characters. Duplicates get
  `_2`, `_3`, … with a warning.
- **Positions are quantised** to 1e-6 of the mesh's bounding-box diagonal,
  so the same JSON gives byte-identical commands on every machine. Key
  order and whitespace do not matter.
- The document is at most 64 MiB.
- `mesh` must name a mesh with triangles. If a specific mesh is being
  analysed (the selected one in Studio), the suggestion must be for that
  mesh.

## 4. What Bonewrite builds and how it measures it

One bone per (kept) joint: the head is at the joint. The tail is at the
child with the largest subtree (ties: the lowest index). A leaf continues
its parent's direction for half the parent bone (at least 1 % of the
diagonal); a lone root points up (5 %). Roots get the `root` role. Every
bone is tagged `autorig:learned`. Applying it is **one undo step**, and the
result is an ordinary skeleton you edit with the rig tools.

The proposal's confidence is **Bonewrite's own**, never the model's:

```
0.4·joints_inside + 0.2·coverage + 0.15·pairing + 0.15·clean + 0.1·bone_length_sanity
```

| Metric | Meaning |
|---|---|
| `learned.joints_inside` | Share of joints inside the mesh volume. Below 0.8 adds a warning. |
| `learned.coverage` | Share of sampled vertices whose nearest bone runs through the body (its midpoint and, for a non-leaf bone, its tail joint are inside) and is within 15 % of the diagonal. |
| `learned.symmetry_pairing` | Share of joints on the mirror plane or with a mirrored partner within 3 % of the diagonal. Only when a plane is known (detected with at least medium confidence and not ambiguous); otherwise the other weights are rescaled to sum to 1. |
| `learned.clean` | 1 when no two roots sit on the same mesh island and no joint is outside the bounding box (1 % margin), else 0. |
| `learned.bone_length_sanity` | Share of bones between 0.5 % and 75 % of the diagonal. |
| `learned.model_confidence` | The mean of the joints' `confidence`, if any. **Recorded, never used for ranking.** |

So a suggestion cannot outrank a better curve skeleton by claiming
certainty. The ranking is the same as for every other proposal, with no
bonus for being learned.

The proposal's **evidence** lists the provenance verbatim (tool, model,
hash, declared licence). Its first **warning** always says that Bonewrite
did not produce or verify the model, and that its licence and training
data are your responsibility.

The provenance is stored on every root bone of the created skeleton as the
plugin property `learned:provenance` (the fields above, plus `schema` and
a `fingerprint` of the document). The native `.bonewrite` project keeps
it; exporters that drop bone properties say so in their fidelity report
(`EXPORT_BONE_PROPERTIES_DROPPED`).

Once the suggested skeleton is in the scene, analysing again does not
propose it a second time (Not proposed: `learned: this suggestion is
already applied as skeleton '…'`).

## 5. Weights

Weights are always a separate proposal, applied after the skeleton:

- **By default** the suggestion's `weights` are ignored, and the classic
  solver's `weights.auto` is proposed for the new skeleton.
- **With suggested weights switched on** (Studio checkbox **Use suggested
  weights**, CLI `--use-suggested-weights`, MCP `use_suggested_weights`),
  analysing after the skeleton is applied also proposes `weights.learned`.
  The weights are clamped to 0..1, summed per bone, normalised, limited to
  4 influences, pruned below 0.01, normalised again and checked with
  `check_skin`. They are **rejected** when check_skin reports a hard error,
  when more than 1 % of the vertices have no weight, when a vertex index is
  outside the mesh (weights for a different vertex count), or when the
  skeleton was edited after it was applied. A rejection is the warning
  `LEARNED_WEIGHTS_REJECTED: <reason>` on the classic `weights.auto`
  proposal (and on `skeleton.learned` when it is already visible from the
  vertex count), and the skeleton is proposed regardless.

## 6. Determinism

Suggestion JSON → proposal is deterministic, and so is everything after it
(classic weights, apply, undo). What an external model produces is not:
GPU kernels and thread counts vary. Keep the JSON your tool wrote; the
recorded provenance and fingerprint explain where a rig came from.

A later slice may let plugins produce this document inside Bonewrite's
worker process (ADR-0066 slice 2). They would refer to meshes by ABI
handle, and the host would convert; this file format stays the same.
