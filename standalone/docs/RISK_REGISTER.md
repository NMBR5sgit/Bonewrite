# Risk Register (spec §15 + Phase 0 findings)

Severity: H/M/L. Owner = who must act. Status as of 2026-12-22.

| ID | Risk | Sev | Mitigation | Trigger / signal | Owner | Status |
|---|---|---|---|---|---|---|
| R-01 | Scope creep ("any format", animation authoring, modeling) | H | Hold §5.4 non-goals (one owner-approved exception: secondary motion, ADR-0078, 2026-12-28); milestone gate reviews; capability matrix as published contract | New feature request outside milestone | owner + dev | open |
| R-02 | FBX write fidelity (dominant cost, §5.1) | H | glTF primary; in-house 7.4 writer with downstream fixture suite (Blender/Unity/Unreal/Godot) | Fixture re-import mismatch | dev | open |
| R-03 | FBX SDK licence: not redistributable without Autodesk permission | H | Do not ship SDK; `ufbx` (MIT/Unlicense) read + own writer | — | owner (legal) | mitigated by design |
| R-04 | Auto-weights poor on arbitrary topology | H | Heat→voxel→envelope fallback chain, rigid routing, validation, manual paint as repair path | Validation failures on corpus | dev | open |
| R-05 | Plugin ABI breakage | H | Frozen C header + conformance suite; N/N-1 support; cbindgen diff check in CI | Header diff without version bump | dev | open |
| R-06 | egui accessibility insufficient for §13 screen-reader requirement | M-H | Spike P0-7 (Narrator test); fallback Option B (Qt) | P0-7 fails | dev → owner | open |
| R-07 | Viewport perf targets (§13: 30 fps @100k verts live skinning; 60 fps @1M tris/500 bones) | M | CPU LBS on rayon first; GPU compute skinning behind trait; display-LOD proxies | P0-5 / M1 benchmark below target | dev | open |
| R-08 | Hostile input files crash/compromise the editor | H | Rust parsers; C libs (ufbx) in worker process (M4); fuzzing (`cargo fuzz`) per importer | Fuzzer crash | dev | open |
| R-09 | macOS build/sign/notarize needs Apple hardware/CI | M-H | macOS CI runner from M0 per §12.3; no SDK-extraction toolchains | No runner available | owner | **blocked — needs owner CI/hardware** |
| R-10 | No repo/CI exists (agent must not do git work) | M | Owner creates repo; workflows authored as files, run by owner | — | owner | **blocked — owner action** |
| R-11 | Licensing of the product undecided (§13: GPL-3/LGPL-3/MIT at Phase 0) | M | ADR-0009 proposes MIT/Apache core + MIT plugin header; legal review | Release planning | owner (legal) | open — decision needed |
| R-12 | Stale/questionable deps: `gltf` crate release 2024-05 (repo active 2026-05); `russimp` licence field "non-standard", last release 2025-04 | M | Pin + vendor-review `gltf`; isolate behind fmt_gltf plugin so swapping is local; defer Assimp to Tier-3 after licence review | Upstream abandonment / unpatched advisory | dev | open |
| R-13 | Collada is Tier 1 in §8.1 but absent from §5.3 MVP list; no maintained Rust Collada lib verified | M | ISSUE-004: owner chooses defer-to-v1.0 or Assimp-backed plugin | - | owner | closed 2026-12-23: in-house importer `fmt_dae` (ADR-0048); no exporter |
| R-14 | Third-party asset licences (templates, test meshes) | M | CC0/own assets only; per-asset `assets/LICENSES.md` | Asset without recorded licence | dev | open |
| R-15 | Reference facts go stale (competitor features, prices) | L | Re-verify before any public comparison | Publishing material | owner | open |
| R-16 | Solo-agent capacity vs 40–70 person-month program (§5.1) | H | Deliver strictly in phase order; MVP boundary §5.3; honest milestone reports; no claims from compilation alone (§18) | Milestone slips | owner + dev | open |
| R-17 | Heat diffusion without libigl (Option A) needs own sparse solver work | M | `faer` sparse Cholesky; extension's Python bone-heat as behavioral reference + goldens | Solver accuracy/perf gap | dev | open |
| R-18 | Transplanted rigs tear on playback: geometric weights give helper bones skin they do not own; chunked meshes weighted per chunk crack at seams; fixed-size thresholds misjudge models of another scale | H | ADR-0080: author's helper weights transferred from the laid-on source, all meshes weighted as one surface, all distances relative to the target's size; playback test compares edge growth. Rest-pose mismatches (facing, hand roll) bind the skin to a frame turned against the mesh, so every pose is off: facing read from the feet, hands rolled by palm shape and thumb side (ADR-0080 amendments), harness asserts thumbs forward and finger joints inside the mesh with the source rig's own body and checks chunk seams | Tear/seam test failure; `out_of_reach` large on a new body | dev | mitigated 2026-12-31 |
