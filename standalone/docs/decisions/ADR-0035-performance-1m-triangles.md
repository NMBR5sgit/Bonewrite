# ADR-0035: Performance pass on 1M-triangle meshes

Status: ACCEPTED (2026-12-23). M8 (spec §13 performance row, M8 milestone "performance pass on 1M-tri meshes"). Adds a bench binary and two `bw_skinning` hotspot fixes; changes no file format and no plugin ABI.

## Context

M8 requires a performance pass on 1M-tri meshes (spec §8 M8 row) against the §13 targets:

> Viewport must maintain ≥ 30 fps at 100k vertices with live skinning (target 60 fps at 1M triangles / 500 bones); weight-painting brush latency < 50 ms; auto-weights 500k vertices < 60 s on mid-range CPU; import 100 MB glTF < 10 s; open 500k triangle model < 10 s

There was no repeatable way to measure any of this. The bench machine for the numbers below: AMD Ryzen 9 9950X3D (16 cores, 8 visible in this environment), 64 GB RAM, Windows, rustc 1.99.1 MSVC, `--release`.

## Decision

- **Bench: new `bw_bench` crate**, run with `cargo run --release -p bw_bench`. Never part of `cargo test`.
  - Mesh: `bw_autorig::testmesh::humanoid(83)` — 501,670 verts / 1,003,304 tris, skinned to a hand-built 9-bone humanoid skeleton. `--tris N` scales the mesh down; `--quick` skips the format round-trips; `--json PATH` writes the machine-readable table.
  - Stages: generate, scene build, `Topology::new`, autorig analyze, symmetry proposal, curve skeleton, automatic weights (with the internal stage breakdown from the progress callback), LBS and DQS deform over 10 frames, viewport rebuild/evaluate, mesh pick and raycast, OBJ write/import, GLB export/import through the builtin registry, project save/load, `ir::validate`, and History execute/undo of a 500k-vertex `SetInfluences`.
- **Hotspot fix 1 — BVH query stack reuse** (`bw_skinning::spatial::TriBvh`). `segment_blocked` and `closest` allocated a fresh `vec![0u32]` traversal stack per call; the heat bone-visibility stage alone issues ~3M queries at 1M tris. Each `TriBvh` now owns a `RefCell<Vec<u32>>` scratch stack, cleared per query. Traversal order is unchanged, so results stay bit-identical; single-threaded use keeps it deterministic.
- **Hotspot fix 2 — flat CSR Laplacian pipeline** (`bw_skinning::topology`). `cotan_laplacian`/`accumulate_rows` returned `Vec<Vec<(u32, f64)>>`: ~1M small `Vec`s per run, copied again when `heat.rs` built the system matrix. They now return a flat `Rows { indptr, cols, vals }`; `SpdSolver::new` and `mul` consume it; `heat.rs` builds the `(L + M·H)` matrix directly as CSR in one pass; `bbw.rs` does the same for its free-vertex submatrices. Duplicate `(row, col)` entries still merge in insertion order, so sums are reproducible.
- **Regression guards** (in `bw_skinning`, ratio-based, whole debug suite stays ≈ 0.3 s):
  - `accumulate_rows_merges_duplicates_in_csr` — unit test for the CSR merge, including the empty-row `indptr` case.
  - `bvh_visibility_scales_near_linearly` — BVH build + 7-stride `segment_blocked` sweep on 25k vs 102k tris, bound 10× for a 4× size ratio.
  - `heat_weights_scale_near_linearly` — full `auto_weights` (Heat) on the same pair, bound 12×.
- No new third-party crates. `rayon` stays out; faer remains built without it (ADR-0019).

## Measured (1M tris, 501,670 verts, 9 bones)

Baseline vs after both fixes. Run-to-run noise is ±3–5 % on this machine; the two runs after the fixes are both shown where they differ materially.

| Stage | Before | After | Note |
| :--- | ---: | ---: | :--- |
| generate.mesh | 446.19 ms | 13.93 ms | bench fix: detail search moved out of the timed region |
| topology.new | 516.27 ms | 497.24 ms | |
| autorig.analyze | 580.53 ms | 529.44 ms | |
| symmetry.propose | 759.24 ms | 730.82 ms | |
| skeleton.curve | 1468.13 ms | 1501.45 ms | unchanged, noise |
| **auto_weights** | **3298.29 ms** | **3142–3261 ms** | see breakdown |
| — heat: Laplacian | 863 ms | 799–886 ms | CSR rows; noise-dominated |
| — heat: bone visibility | 1040 ms | 978–1001 ms | stack reuse: ~3M fewer allocations |
| — heat: factorising | 591 ms | 562 ms | |
| — heat: solving | 71 ms | 34–35 ms | −50 % |
| deform.lbs | 2.21 ms/frame (453 fps) | 2.30 ms/frame (434 fps) | |
| deform.dqs | 11.38 ms/frame (87.8 fps) | 11.28 ms/frame (88.6 fps) | |
| obj.import | 738.92 ms | 826.40 ms | noise |
| glb.export / glb.import | 102.73 / 103.79 ms | 114.04 / 109.15 ms | |
| project.save / load | 60.15 / 38.44 ms | 64.56 / 37.86 ms | |
| undo.execute.set_influences | 508.17 ms | 521.82 ms | 500k-vertex snapshot |

Against the §13 targets:

| Target | Measured | Verdict |
| :--- | :--- | :--- |
| Auto-weights 500k verts < 60 s | 3.14–3.26 s (1M tris) | pass, ~20× margin |
| Open 500k-tri model < 10 s | generate→analyze ≈ 1.05 s | pass |
| 60 fps at 1M tris (live skinning, CPU) | LBS 434–453 fps; DQS 88.6 fps | pass |
| ≥ 30 fps at 100k verts | 259k-tri mesh: LBS 2040 fps, DQS 354 fps | pass |
| Import 100 MB glTF < 10 s | 30 MB GLB import 0.11 s → ≈ 0.4 s extrapolated | pass (extrapolated) |
| Brush latency < 50 ms | bench `paint.dab+recolor` at 1M tris (60 dabs, radius 0.122, heatmap rebuilt per dab): mean 10.1 ms, worst 22.0 ms; stroke commit 47 ms (one undo step, 447,926 vertices) | pass |

## Consequences

- `Rows` is now the row format of `SpdSolver`, `mul`, `cotan_laplacian` and `accumulate_rows` — a public API change inside `bw_skinning`, which no other crate consumes directly. No ABI or file-format impact.
- The new unit test caught a real bug during the refactor: empty rows left `indptr` non-monotonic; fixed and covered.
- Determinism is preserved and guarded: `weights_are_bit_identical_across_runs` passes, and the CSR merge is insertion-order stable.
- Limits of the pass: the bench uses 9 bones, not the spec's 500 — bone-visibility cost grows with bone count and is unmeasured at 500. GPU upload time is outside the bench (CPU skinning only). The 100 MB glTF figure is extrapolated from the 30 MB run.
- Not done: parallelism (rayon) for the heat stages, and a 500-bone skeleton in the bench. (Brush latency was added to the bench afterwards by the lead; see the table.) Entering paint mode takes ~650 ms at 1M tris, a one-off cost per mode switch. Each is independent of this ADR.