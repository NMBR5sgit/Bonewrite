# ADR-0030: Automation proposals and Stage A mesh analysis

Status: ACCEPTED (2026-12-22). M7 (spec §11.1 Stage A: symmetry detection, mesh island detection, centerline and bounding-box analysis, landmark snapping; §11.2: identify likely left/right symmetry). Exit criterion: "Automation is editable, measurable, and fails gracefully".

## Context
The Studio has manual tools for every rigging step (ADR-0018, ADR-0019, ADR-0022). Stage A adds automatic suggestions on top of them. Three constraints shape the design:

- **Editable.** The user must be able to review, adjust or drop a suggestion, and fix what is wrong with manual tools afterwards. Nothing may be baked into the document silently.
- **Measurable.** A suggestion is a number, not a vibe: it carries the measurements behind it so it can be compared across runs, regression-tested and shown to the user.
- **Fails gracefully.** Real meshes are point clouds, open shells, non-manifold soup, degenerate triangles and instanced duplicates. The analyser must say why it produced nothing instead of panicking or guessing.

## Decision

### Proposal model (`crates/autorig/src/proposal.rs`)
- A `Proposal` is: a stable `id` and `kind` (`Symmetry`, `Skeleton`, `Humanoid`, `Template`, `Chain`, `Rigid`, `Weights`), a one-line `label`, a `confidence` in 0..=1, `metrics` (dotted id, value, unit, tooltip note), `evidence` and `warnings` in plain words, a `preview` (bones, named points, plane, labelled vertex regions) that is drawn without touching the document, and one `cmd`: the whole change, `Cmd::Batch` when it is several edits. Applying it is therefore one undo step; `Cmd::apply` returns the inverse so the preview can also be reverted.
- `Confidence::of` maps the score to Low (< 0.4), Medium (0.4..0.75), High (≥ 0.75); `rank` orders proposals by confidence descending, then id, so ordering is stable.
- `AutoError` (`NoMesh`, `Unsuitable(msg)`, `TooLarge(msg)`, `Cancelled`) is the failure channel. Every message names the mesh and what to do instead ("place landmarks manually", "repair the mesh first").
- `Limits` bounds work by **counts**, not time (`max_vertices`, `max_voxels`, `cancel: Arc<AtomicBool>`), so results do not depend on machine speed and every analyser is cancellable between steps.

### Determinism and gathering (`analysis.rs`)
- No clocks, no unseeded randomness. Iteration order is always index order; hash maps are only looked up, never iterated; signs and tie-breaks are canonicalised (largest component positive, lowest index wins).
- `world_geometry(scene, meshes, limits)` gathers the meshes to analyse in world space. Each node that places a mesh is one **part** (a mesh instanced twice is analysed twice); meshes no node references are analysed in their own space and that is stated in `notes`; hidden placements are skipped and listed. Welding uses `bw_skinning::topology::Topology` (weld tolerance 1e-6 of the diagonal), then positions are transformed to world space.
- `analyze` returns a serde `MeshAnalysis`: per mesh and overall vertex/welded counts, triangle count, area, bounds, an **area-weighted principal frame** (exact second moments of uniformly dense triangles, eigen-decomposed by cyclic Jacobi — `bw_skinning::rigid::eigen_sym3`, made public for this), islands (bbox, frame, vertex/triangle counts, area), manifold stats and a `quality` list of plain-language issues ("point cloud: no triangles", "3 non-manifold edges (12 triangles touch them)", "1 degenerate triangle ignored"). Area weighting is deliberate: vertex means follow tessellation density.

### Symmetry (`symmetry.rs`)
- **Candidates**: planes through the area-weighted centroid, normal along world X, Y, Z and each principal axis (world first; a principal axis within 0.5° of an earlier normal is dropped).
- **Score**: reflect a deterministic sample of surface vertices (1500 by default, chosen by a full-cycle stride over the welded index so ring-like tessellations do not alias; capped by `Limits`), find for each reflection the nearest surface point, and with `D` the bounding-box diagonal compute `residual = RMS(min(d, 0.1·D)) / D` and `matched_fraction` = share with `d ≤ tolerance·D` (1 % of D). The cap keeps one outlier from dominating.
- **Refine** (≤ 6 fixed ICP iterations): pair each sample `s` with the surface point `q` nearest its reflection (within 5·tolerance·D); the new normal is the dominant eigenvector of `Σ (s−q)(s−q)ᵀ` (sign kept), the offset the mean of `n·(s+q)/2`. A step is kept only if it lowers the residual, so refinement never makes the plane worse.
- **Snap**: a plane within 1° of a world axis is replaced by the axis-aligned plane through the plane's closest point to the centroid when that costs at most 5 % residual; the snap is reported in evidence. A model genuinely turned by 0.4° is *not* snapped — the plane follows the mesh.
- **Confidence** `= clamp(1 − residual/0.02, 0, 1) · matched_fraction² · a`, with `a = 0.7` when another candidate more than 30° away is nearly as good (ambiguous: a box, or a figure also front/back symmetric) and 1 otherwise. The square punishes unmatched vertices twice. A mesh with residual above 2 % of its size (e.g. deliberately chiral clutter) lands below Medium and carries a "does not look mirror-symmetric, check the plane" warning — never a confident wrong plane.
- The proposal is `Cmd::SetSymmetry` with the plane (normal, offset) and the current pairing tolerance/linked flag kept. `IrRig::symmetry` accepts any plane, so the exact oblique plane is stored; when it is oblique the warning says the rig panel's axis buttons show X/Y/Z only. `raycast`-style snapping of landmarks (spec §11.1) uses `volume_snap` (below).
- The closest-point structure is a private Morton-ordered linear BVH (`SurfaceIndex`): same distances and tie-breaks as `TriBvh::closest`, but one sort instead of one per level — 0.83 s instead of 5.3 s for 396k triangles in a debug build. An equivalence test pins it against `TriBvh`.

### Profile (`profile.rs`)
- The surface extent along the axis (`None` → main principal axis, or a given axis) is cut into equal slabs (default 32, max 4096). A vertex is "above" a cutting plane when `axis·p ≥ h`, so planes through vertices never degenerate.
- Per slab: area-weighted centroid of the triangles whose centroid falls in it; the mesh cut by the plane through the slab centre. Each crossing triangle gives a segment between two crossed edges; segments sharing a mesh edge are unioned into **loops**; loops with overlapping in-plane bounds are merged into **components** (separately modelled limbs pushed into a torso count once; `merge_overlapping: false` keeps loops). Per component: length-weighted centroid, mean/max radius, perimeter.
- `centerline` is the sequence of slab centroids; a `BranchPoint` sits midway between two consecutive non-empty slabs whose component counts differ (1 → 2: legs leaving the pelvis; the Y-shape test finds its fork at y ≈ 1.2). Deterministic, serde, used by the skeleton fitter (Stage B).

### Ray casting and volume snap (`raycast.rs`, from `app-ui/src/scene_view.rs`, ADR-0024)
- Pure functions generic over a `RayScene`: an `IrScene` casts against its visible rest-pose meshes; a slice of `RayMesh { model, positions, indices }` casts against anything (the viewport passes deformed vertices). `ray_triangle` (Möller–Trumbore, both faces), `ray_aabb` (slab), `merge_hits` (sort, merge sub-1e-5 hits on shared edges), `ray_hits`, `first_hit`, `volume_snap` (midpoint of first entry/exit, then centred along the thinner of the two view-perpendicular axes; open mesh → surface point; miss → `None`) keep ADR-0024's semantics and its test cases.
- **Brute force with per-mesh AABB rejection**, not `TriBvh`: a cast is a one-off query against data that changes every frame (deformation), and building a BVH per cast costs more (O(T log T)) than the O(T) test it replaces. The app-ui viewport keeps its own hot-path copy; this module is the headless one for automation.

### Cost (debug build, `humanoid(52)` = 198,242 vertices / 396,448 triangles)
- gather (weld + world transform) ≈ 2.0 s, `analyze_geometry` ≈ 0.20 s, symmetry (index + 6 candidates + ICP) ≈ 0.83 s, profile ≈ 0.12 s. The symmetry sample is capped at 1500 vertices, so scoring is O(sample · log T); the rest is the weld. A non-ignored test runs the whole pipeline at that size.

## Consequences
- `bw_skinning::rigid::eigen_sym3` became `pub` (additive; behaviour unchanged).
- `bw_autorig` grows `analysis`, `symmetry`, `profile`, `raycast` and a public `testmesh` builder module (box, capped tube, sphere, unions, transformed copies, humanoid, Y-shape, chiral clutter, non-manifold fin, point cloud, degenerate) shared by all analysers' tests.
- Stage B (skeleton, humanoid fit, chains) consumes the same `WorldGeometry`/`Frame`/`Profile` and emits the remaining `ProposalKind`s.
- The symmetry confidence constants (`RESIDUAL_ZERO`, `AMBIGUITY_FACTOR`) are public and regression-pinned by tests.
