# ADR-0040: Deterministic parallel skinning and the 500-bone bench

Status: ACCEPTED (2026-12-23). M10 (production hardening, performance). Follows ADR-0035 (M8 performance pass), whose "Not done" list named parallelism for the heat stages and a 500-bone bench skeleton. Changes no file format and no plugin ABI. Adds no third-party crate.

## Context

Spec §13 targets 60 fps at 1M triangles / 500 bones. ADR-0035 measured only 9 bones. The 500-bone run of the unchanged code (below) shows what that left out: auto-weights took 13.6 s (bone visibility 5.5 s, solving 5.6 s), and LBS/DQS ran on one thread. The project rule is a deterministic core: same input, same bits, so parallelism must not change a single output bit.

Bench machine: AMD Ryzen 9 9950X3D, **8 logical cores visible** in this environment, 64 GB RAM, Windows, rustc MSVC, `--release`.

## Decision

### Determinism rule

Work is split into **contiguous index ranges (or independent tasks), every item is computed by exactly the code the sequential build uses, and results are joined in index order.** Nothing is reduced across threads, so no floating-point sum depends on scheduling or on the thread count. `threads == 1` runs inline on the caller. Implemented with `std::thread::scope`; no new crate (`rayon` stays out, as in ADR-0035, and faer remains built without it, ADR-0019).

### Thread-count control

- `AutoSettings::threads` (0 = automatic, N = exactly N).
- Automatic = environment variable **`BONEWRITE_THREADS`** (positive integer; `1` = sequential) else all available cores. Read once per process.
- `bw_rig_engine` reads the same variable. `SkinCache::deform_threads` / `deform_dqs_threads` take an explicit count (used by tests).

### What runs in parallel (`bw_skinning::parallel`: `partition`, `map_parts`, `map_ranges`, `map_tasks`)

| Stage | Split | Why the bits cannot change |
| :--- | :--- | :--- |
| Laplacian entries | contiguous triangle ranges, joined in order | each triangle's 12 entries are computed independently |
| Lumped mass | **stays sequential** | the per-vertex sum order is triangle order |
| `accumulate_rows` (CSR merge) | stable counting sort by row, then contiguous row ranges | per row: stable sort by column, duplicates summed in insertion order, identical to the old global stable sort |
| Bone visibility | slabs of 16k vertices, each over contiguous ranges (progress/cancel between slabs) | per-vertex query, no shared state |
| Heat solves | whole bone batches on separate threads, a group at a time, merged in bone order | batches are fixed by `bones_per_batch` only, never by the thread count, so every column is solved in the same block shape |
| Cleanup | contiguous welded-vertex ranges | per-vertex independent |
| LBS / DQS | fixed contiguous vertex chunks over disjoint `&mut` slices (`split_at_mut`), at least 16k vertices per thread | one writer per output element |

Supporting changes that do not alter results:

- **BVH traversal stack is thread-local** (`TriBvh` no longer holds a `RefCell`, so it is `Sync`). The stack is cleared per query, so it never affects a result; ADR-0035's allocation saving is kept.
- **Nearest-six selection** in heat bone visibility: `select_nth_unstable_by` + truncate + sort instead of sorting all bones per vertex. The comparison `(distance, bone index)` is a total order with unique bone indices, so the kept prefix is identical (`nearest_selection_matches_full_sort`). This is a sequential win that matters at 500 bones.
- **Solve memory is bounded:** a group runs `min(threads, 1 GiB / (batch · n · 16 B))` batches at once. At 500k vertices, 32 bones per batch that is 4 concurrent batches; peak working set of the 500-bone bench rises from 1.33 GB to 2.31 GB with 8 threads (unchanged at 1 thread).

Not parallelised: Cholesky factorisation and back-substitution inside faer (single-threaded by ADR-0019), `Topology::new`, the SPD triplet build, the counting-sort scatter in `accumulate_rows`, and the 1M-vertex per-vertex clone in the weld expansion.

### Bench

`bonewrite-bench --bones N` (N ≥ 9) adds extra four-bone chains hanging from the hips, based at golden-ratio points inside the torso, until the skeleton has N bones. `--skin-only` skips every stage that does not scale with bones (analysis, symmetry, curve skeleton, I/O, paint, undo). The auto-weights row prints an FNV-1a fingerprint of all weight bits, so thread counts can be compared at full 1M-triangle scale.

## Measured (1M tris, 501,670 verts; release; 3 runs each)

Before = the unchanged code of ADR-0035. After = this ADR, 8 threads. "1 thread" = `BONEWRITE_THREADS=1` on the new code (it already includes the sequential gains).

### 9 bones

| Stage | Before | After, 1 thread | After, 8 threads |
| :--- | ---: | ---: | ---: |
| auto_weights | 3125–3339 ms | 2772–3023 ms | **1842–1875 ms** (1.7×) |
| — Laplacian | 796–915 ms | 506–556 ms | 448–462 ms |
| — bone visibility | 972–999 ms | 976–991 ms | 227–247 ms (4.1×) |
| — factorising | 551–566 ms | 543–623 ms | 541–543 ms |
| — solving | 35 ms | 32–34 ms | 33–34 ms |
| — cleanup | 206–211 ms | 208–219 ms | 78–79 ms |
| deform.lbs | 2.17–2.25 ms (444–460 fps) | 2.11–2.16 ms (462–474 fps) | **1.08–1.12 ms (895–928 fps)** |
| deform.dqs | 11.4–11.6 ms (87–88 fps) | 10.2–10.3 ms (98 fps) | **2.1–3.0 ms (330–474 fps)** |
| viewport.evaluate | 3.23–3.32 ms | 3.12–3.24 ms | 2.13–2.21 ms |

### 500 bones

| Stage | Before | After, 1 thread | After, 8 threads |
| :--- | ---: | ---: | ---: |
| auto_weights | 13471–13658 ms | 9680–9714 ms | **3777–4276 ms** (3.2–3.6×) |
| — Laplacian | 783–801 ms | 508–511 ms | 449–490 ms |
| — bone visibility | 5432–5505 ms | 2081–2083 ms | 350–480 ms |
| — factorising | 770–791 ms | 767–773 ms | 870–985 ms |
| — solving | 5545–5588 ms | 5383–5439 ms | 1404–1596 ms |
| — cleanup | 389–398 ms | 381–390 ms | 174–190 ms |
| deform.lbs | 2.49–2.53 ms (395–402 fps) | 2.43–2.51 ms (399–411 fps) | **1.25–1.34 ms (747–800 fps)** |
| deform.dqs | 12.2 ms (82 fps) | 11.0 ms (91 fps) | **3.2–3.6 ms (281–309 fps)** |
| viewport.evaluate | 3.56–3.59 ms | 3.47–3.62 ms | 2.32–2.54 ms |

Noise: ±3 % for the single-thread and baseline runs; 8-thread runs vary more (up to ±10 % on auto-weights, and bone visibility swung 350–889 ms in one earlier 500-bone run) because they compete with other processes on the shared machine. Ranges above are min–max of three runs. The first 500-bone set (before the 1 GiB solve budget, 512 MiB gave 2 concurrent batches) measured auto_weights 5148–6063 ms, solving 2741–3002 ms; the table shows the final configuration. Scaling is capped by the sequential factorisation and by 8 logical cores.

**Bit-identity at scale:** the auto-weights fingerprint is the same for 1 and 8 threads — 9 bones `0b8a405b24d90581`, 500 bones `6d3673bc557bcccf`.

Against §13 at 500 bones: viewport skinning on CPU is 747–800 fps (LBS) and 281–309 fps (DQS), so the 60 fps target holds with large margin; the weights generation time (3.8–4.3 s at 1M triangles) is far under the 60 s target.

## Guards (all in the default `cargo test`)

`bw_skinning`: `partition_covers_the_range_in_order`, `accumulate_rows_is_bit_identical_across_thread_counts` (400k entries with order-sensitive sums, 1/2/3/8 threads, bit comparison), `laplacian_is_bit_identical_across_thread_counts` (~45k triangles, several chunks), `heat_weights_are_bit_identical_across_thread_counts` (whole pipeline incl. notes; 2 bones, and 12 bones with batch 1 and 5 so batches run concurrently), `bvh_queries_are_thread_safe_and_identical`, `nearest_selection_matches_full_sort`, `threaded_heat_scales_near_linearly` (ratio bound 12× for 4× size, 4 threads), `heat_cost_grows_sublinearly_in_bone_count` (20× the bones, bound 20×). `bw_rig_engine`: `threaded_deform_is_bit_identical_to_sequential` (150,001 vertices, LBS and DQS, with and without normals, unweighted vertices and out-of-range bones, 1/2/3/4/8/64 threads). The existing ADR-0035 ratio tests and `weights_are_bit_identical_across_runs` are unchanged and green, as is the whole suite with `BONEWRITE_THREADS=1`.

## Consequences

- API additions in `bw_skinning`: `parallel` module, `AutoSettings::threads` (struct literals with `..Default::default()` are unaffected), `topology::{cotan_laplacian_with, accumulate_rows_with}`. `cotan_laplacian` and `accumulate_rows` keep their signatures and use the default thread count. In `bw_rig_engine`: `SkinCache::{deform_threads, deform_dqs_threads}`; `deform`/`deform_dqs` keep their signatures and thread automatically for meshes of at least 32k vertices (smaller meshes stay on the calling thread, with no spawn cost). The `bw_rig_engine` crate doc no longer says "no threads".
- `bw_rig_engine` carries a small private copy of the fork-join helper (`par.rs`) because it does not depend on `bw_skinning`; a shared home (e.g. `bw_math`) would remove the duplication but belongs to a crate this work does not own.
- Threads are spawned per call with `std::thread::scope` (about 8 spawns per frame at 1M vertices); a persistent pool would shave tens of microseconds per frame but needs shared state this ADR avoids.
- Higher peak memory in 500-bone weighting (+1 GB at 500k vertices with 8 threads); `BONEWRITE_THREADS` or `AutoSettings::threads` bounds it.
- The weights and deformed vertices are bit-identical to the pre-change sequential results; no stored project or golden file changes.

## Not done

- Parallel factorisation / back-substitution (faer's rayon feature; its determinism would have to be proved first, ADR-0019).
- Parallel `Topology::new`, the SPD triplet build and the counting-sort scatter (together ≈ 0.5 s of the 1M-triangle run); BBW and voxel methods are not parallelised (BBW only runs on ≤ 20k vertices, voxel was not a hotspot).
- A persistent worker pool for per-frame deform, and GPU skinning.
- Benchmarks on a machine with more than 8 logical cores (ADR-0035 lists the CPU as 16-core; only 8 logical processors are visible in this environment).
