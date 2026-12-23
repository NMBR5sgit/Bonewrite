# ADR-0032: Rigid proposals, weight proposals and the evaluation corpus

Status: ACCEPTED (2026-12-22). M7 (spec §11.1 "mesh island detection"; §11.2 "suggest rigid mechanical components and pivot locations", "estimate weight influence regions"; §11.4 "automated regression tests compare generated skeleton structure and deformation quality"). Builds on ADR-0030 (proposal model) and ADR-0031 (curve skeleton, humanoid). Exit criterion: "Automation is editable, measurable, and fails gracefully".

## Context
Mechanical models (robot arms, vehicles, props) are assemblies of separate rigid parts, not one deforming surface. They need a hierarchy, pivots and joint types, not a curve skeleton. Every rig, proposed or hand-built, then needs initial weights. And "measurable" needs a fixed corpus with known answers, plus a scorer that runs in the normal test gate.

## Decision

### Rigid proposals (`rigid.rs`)
1. **Islands.**
   - Islands are the welded components (`Topology`). `classify_islands` labels each by covariance eigenvalues `e0 ≥ e1 ≥ e2`:
     - Disc: flat, with a round rim (rim variation < 6 %);
     - Rod: `e0/e1 ≥ 4`;
     - Compact: `e0/e2 ≤ 2.25`;
     - otherwise Irregular, or Degenerate.
   - Each island gets an axis and `axis_confidence = 1 − 1/max(e0/e1, e1/e2)`.
   - Three or more islands with none over 75 % of the area form an assembly, and every island is rigid. Otherwise the dominant island stays smooth and the accessories become rigid. A single island is not mechanical.
2. **Hierarchy.** The root is the user's choice or the largest bounding box. The other parts are joined by a Prim minimum spanning tree over exact surface-to-surface distances (vertex → triangle BVH, both ways). Parts farther apart than `proximity` use the box gap instead.
3. **Pivot.** The centroid of the contact region: all vertex/closest-point pairs within `distance + contact_band`.
4. **Joint.**
   - A disc child becomes a wheel hinge about its normal.
   - Coaxial nested rods become a piston slider along the shared axis, pivoted where the inner rod leaves the outer one.
   - A line-shaped contact becomes a hinge about the line.
   - Anything else becomes a ball (`Free` in `rigid_rig`, with a warning).
5. **Command.** `bw_skinning::rigid_rig` builds the bones, joints and 100 % weights. The same batch then re-parents the bones, moves each bone to its pivot and direction, re-aims the joint axes and rebinds. It is one undo step.
6. **Confidence.** The mean over child parts of `joint_confidence × contact`, where contact is 1 when touching and 0.5 when parented only by proximity. The result is ×0.6 when the islands do not look like an assembly.

### Weight proposals (`weights.rs`)
- **`influence_regions`** works on any skeleton and ignores existing weights.
  - Each welded vertex goes to the nearest deform segment whose closest point is *visible* from it: the vertex → closest-point segment must not be blocked by the mesh (`TriBvh::segment_blocked`, skipping the vertex's own ring).
  - Two majority-smoothing passes over the welded adjacency follow: a vertex takes the label held by more than half of its neighbours.
  - The result is one `PreviewRegion` per bone that received vertices.
  - Labels index the deform segments, not the bones, so a skeleton whose first bone does not deform is handled correctly.
- **`propose_weights`** runs `auto_weights` (method `Auto`: the solver fallback chain from mesh quality).
  - Rigid islands come from `classify_islands`, passed through `rigid_islands`.
  - Cleanup: normalise, limit to 4, prune below 0.01, normalise again.
  - Measures: `check_skin`, `collapse_hotspots` (±90° test poses) and coverage.
  - **Confidence** = `coverage × (1 − hotspot share) × method factor`. The factor is:
    - 1.0 for Bbw or Heat;
    - **1.0 for Rigid when every island is a rigid part**;
    - 0.85 for Voxel;
    - 0.5 for Envelope, or for Rigid as a fallback (with a "rough method" warning).
  - The rigid-assembly case was initially scored 0.5 as a "fallback". For a mechanical assembly, rigid binding is the correct answer, not a degraded one.
- Without a skeleton the result is `Unsuitable("add or propose a skeleton first")`. Limits and cancellation are honoured.

### Evaluation (`eval.rs`)
- **Skeleton.** Greedy nearest joint matching (all pairs sorted, deterministic) gives the mean and max joint error over size. It also scores:
  - structure: bone-count difference and the degree histogram;
  - joints inside the volume: ray parity, counting the crossings of a segment from the joint up (+Y) past the mesh. The first version started the segment below the joint, which counted the crossings on both sides and called a chest joint "outside" its torso;
  - landmark error;
  - symmetry pairing.

  `overall()` combines these.
- **Rigid** (`score_rigid`, new). For each reference part it records:
  - whether a planned part exists on the same island;
  - parent accuracy;
  - joint-type accuracy (root ↔ root, hinge ↔ wheel or contact hinge, slider ↔ piston, ball ↔ ball);
  - the largest axis angle (sign free);
  - the mean pivot error over size.
- **Weights** (`score_weights`). Coverage, influence limit, `check_skin` errors and hotspots, plus deformation quality. Every deform bone is posed ±`test_angle` about X and Z.
  - The mesh is deformed **through the rig engine's own path** (`deform_mesh_with`, LBS), the same one the viewport uses.
  - The scorer records the mean triangle area ratio, the mean edge distortion and the share of inverted triangles.
  - The first version built its own palette as `world × inverse(inverse_bind)`. That is wrong (the engine uses the inverse bind matrices as they are), and it gave nonsense such as an area ratio of 15. It also assumed the skeleton was the first in the scene.
- A missing mesh no longer panics `scorecard`; only the inside-volume measure is dropped.

### Corpus (`corpus.rs`)
- There are nine items with known answers:
  - organic: `humanoid_t`, `humanoid_a`, `quadruped`, `snake`, `spider`, `bird`;
  - mechanical: `robot_arm`, `vehicle`;
  - negative: `blob`.
- Each item carries reference joints, chains, landmarks, the symmetry plane, the expected proposal kind and, for mechanical items, the parts.
- **Organic items** are implicit unions (tapered capsules, spheres, ellipsoids, boxes, cylinders) polygonised by marching tetrahedra.
  - The cell is `min(size/resolution, thinnest part)`. A part's thickness is its radius, its smallest semi-axis or half-extent, or the mean radius of a tapered capsule.
  - Before this rule, parts thinner than a cell broke off: the spider came out as 35 islands at resolution 32 and still 2 at resolution 64, the bird as 8. That made Stage B results meaningless.
  - The few parts that were only millimetres thick (spider shins, bird wing tips, membranes, beak, tail, quadruped tail tip) were thickened slightly so the grid stays light, at 6k–12k vertices.
- **Mechanical items** are explicit closed shells, one island per part. The robot arm's cap centres sat exactly on the neighbouring parts' vertices, so welding merged five parts into three. Odd cuboid subdivisions and a 5 mm gap fixed it.
- Tests enforce that every item is clean (closed, manifold) with one island per part, at resolutions 16 and 32. They also enforce consistent references and determinism.

### Corpus runner (`tests/corpus_m7.rs`, in the normal gate)
For every item, the runner first ranks the skeleton, humanoid and rigid proposals and checks:
- the expected kind ranks first; for the blob, nothing reaches Medium;
- symmetry: normal within 5° and confidence at least Medium wherever a plane is defined; the blob stays Low;
- organic items: curve skeleton overall ≥ 0.9, mean joint error ≤ 5 % of size, every reference joint matched;
- humanoids: every landmark within 7 % of height and no warnings;
- mechanical items: an assembly is detected, every part is found with the right parent and joint type, axis error ≤ 2° and mean pivot error ≤ 2 % of size.

It then takes the winning proposal through these steps:
1. Apply it; the scene validates with no errors.
2. Rename a bone by hand, which must work.
3. Undo, which must restore the scene exactly.
4. Propose weights and apply them. Coverage must be 1, with 0 `check_skin` errors, at most 4 influences, inverted triangles ≤ 2 % under ±45° poses, and influence regions present.
5. Undo the weights exactly.

A second test checks that proposals serialise identically on two runs.

Measured (resolution 32):
- every item passes;
- inverted triangles at most 0.24 % (quadruped);
- area ratio 1.000–1.005;
- rigid parts 5/5 for both mechanical items, with axis error 0.0° and pivot error ≤ 0.04 % of size.

### Build profile
The corpus runner took 416 s with the workspace numeric crates unoptimised in dev. `bw_skinning`, `bw_autorig` and `bw_rig_engine` now build at `opt-level = 2` in the dev profile, as external dependencies already did. The runner now takes about 27 s, and interactive weighting in a dev build gets faster too. Stepping through these crates in a debugger is less precise; a local profile override restores that when needed.

## Consequences
- Mechanical assemblies get a real hierarchy, pivots and joint types in one step. Every choice `rigid_rig` cannot express is listed in the warnings.
- Weights are proposed for any skeleton, including hand-built ones, and measured with the same deformation path the user sees.
- The corpus is small (9 items) next to the spec's 30+ model target (§ test corpus). It is synthetic and exact, so failures point to algorithm regressions, not to asset noise. Real-asset corpus items arrive with the import golden files.
- Hotspot counts under ±90° test poses are large on organic meshes (17–30 % of vertices) and reduce the weights confidence honestly. Smoothing those regions is manual-tool work (ADR-0022).
