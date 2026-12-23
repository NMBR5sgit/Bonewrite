# ADR-0031: Curve skeleton, chain classification, humanoid and region fits

Status: ACCEPTED (2026-12-22). M7 (spec §11.1 "template matching from user-selected regions"; §11.2 Stage B "medial-axis/skeleton extraction … to propose a starting skeleton, always editable", "classify likely appendages and body regions; suggest root, spine, limbs, wings, tail, jaw, and repeated chains", "estimate landmarks for humanoids"). Builds on the proposal model of ADR-0030. Exit criterion: "Automation is editable, measurable, and fails gracefully".

## Context
Stage A (ADR-0030) measures a mesh. Stage B must turn that into a **starting rig** the user then corrects with the manual tools. Constraints:

- It must work on any creature topology the corpus covers: bipeds, quadrupeds, snakes, eight-legged arachnids, birds with flat wings. It must also stay *honest* on shapes it cannot read (a lumpy blob, a torus).
- It must be deterministic, cancellable and bounded (ADR-0030 `Limits`).
- It must produce ordinary document data: a skeleton built with the same commands as the manual tools (`build_new_skeleton`), one undo step, no hidden state.
- Learned models (Stage C) are out of scope. Everything here is geometry and stated rules.

## Decision

### Curve skeleton (`skeleton.rs`)
- **Geodesic level-set Reeb graph** per island: weld (`Topology`), then run Dijkstra from the root vertex (caller hint, else the vertex nearest the area-weighted centroid) and bucket distances into bands of width `w = resolution·diag`. `w` is raised to twice the median edge length on coarse meshes. The connected components of each band are the nodes (area-weighted centroid, mean radius). Nodes are joined when a mesh edge joins them.
- **Tree.** A BFS spanning tree from the root breaks the cycles. A broken cycle longer than `2·max(min_branch, 4w)` is a loop candidate. **On a manifold island the candidate count is capped by the genus** from the Euler characteristic, `V − E + F = 2 − 2g − b` (`b` = boundary loops, from union-find over boundary edges). A level-set graph of a genus-g surface has exactly g independent cycles; the others come from bands that split and rejoin within one width. Before the cap, genus-0 corpus creatures reported 5–50 "loops". Non-manifold islands keep the graph count, because the formula does not hold there.
- **Pruning and chains.** Spurs are pruned shortest first: a leaf branch shorter than `max(min_branch·diag, spur_radius_factor·junction radius)` merges its vertices into the junction, so the segmentation keeps every vertex. A pure path is re-rooted at its thicker end. Chains run between the root, junctions and ends. They are lightly smoothed, then resampled into `segment_count` bones (by count, or by a length share of the diagonal, capped per chain). Paired chains use their mean length, so left and right get the same bone count and bone-to-bone partners.
- **Proposal.** There is one root bone per island (`root`, `root_island{N}`), dropped from the root node to the island's ground. Bones are named `{label}_{NN}{_L|_R}` and tagged `autorig:curve` plus the chain kind. The skeleton is created by `build_new_skeleton`, so it is a normal, editable skeleton.
- **Confidence:**
  - base: `0.4·inside + 0.2·coverage + 0.15·pairing + 0.15·labelled + 0.1·clean`, where:
    - `inside` is the share of joints inside the volume (ray parity);
    - `coverage` is the share of vertices assigned;
    - `pairing` is the symmetric pairing quality;
    - `labelled` is the share of chains with a known label;
    - `clean` is 1 for one island without loops, else 0.5;
  - then ×0.6 per real loop (at most 4);
  - then **×(0.4 + 0.6·limbs)**, with `limbs = clamp((a − 3)/5, 0, 1)`. Here `a` is the largest length/mean-radius ratio of a terminal chain. Limbs, necks and tails are long and thin (`a ≥ 9` on every corpus creature); the bumps of a featureless blob are not (`a ≤ 3.5`). Without this factor the blob scored 0.76 (High) from a noisy graph; with it, 0.34 (Low).

### Chain classification (`classify.rs`)
The rules are applied per island, in order. `h` is the normalised height; `lat` is the signed distance to the symmetry plane, oriented so +normal is the character's left (from the feet when they are found).
1. **Side.** A chain is lateral when its mean `|lat|` exceeds `max(0.75·radius, 2 % of the size)`.
2. **Pairs.** Pairs are matched greedily by mirror cost: the mean distance between 8 resampled points and the reflection of the other chain, over the mean length. A pair is accepted below 0.25 with lengths within 1.5×.
3. **Legs.** Terminal chains whose tip lies in the lowest quarter and that descend by at least a quarter of their length.
4. **Arms or wings.** Other lateral terminal chains. A chain is a wing when its tip reaches farther from the plane than 0.8× the island height.
5. **Head, tail, jaw.**
   - Head: the central terminal chain with the best `h(tip) + 0.5·relative radius`.
   - Tail: a central terminal chain pointing away from the head.
   - Jaw: only a short, lower chain that starts where the head starts.
6. **Core chains.** Neck, pelvis or spine.
7. **Repeated chains.** Three or more legs, arms or wings are numbered front to back; a left/right pair shares its number.

Everything else stays `chain_N` with confidence 0. A label is never forced.

### Humanoid fit (`humanoid.rs`)
- The fit works from **area-weighted surface samples**, not connectivity: test humanoids are often separate islands per part, and scans are often non-manifold.
- **Body frame.**
  - Up comes from the scene (default +Y).
  - Lateral comes from the scene symmetry plane, else from the horizontal PCA.
  - Facing comes from the feet versus the shins. When this is unclear it is flagged ambiguous (×0.75).
  - Left is forward × up.
- **Landmarks.**
  - 64 height bins with lateral gap intervals give the crotch (the highest bin with two separate leg columns), legs, torso, arms (columns beyond the torso half-width), neck and head.
  - The ankle is found by walking down the leg column from the shin until the section widens into the foot.
  - When no toe reaches forward, a short default foot is placed and flagged.
- **Fit.** The built-in `biped` template is generated in the body frame (canonical symmetry X = 0) with `size = height`. It is then moved rigidly into the world (`place_rigidly`), so a character turned 30° gets a rig turned 30°. The scene's symmetry plane is not changed.
- **Confidence:**
  - formula: `(0.3 + 0.25·arms + 0.25·symmetry + 0.2·inside) · (0.5 + 0.5·ratios) · 0.85^(feet missing)`, then ×0.75 when the facing is ambiguous;
  - `ratios` is the share of crotch, leg, arm and head proportions inside human ranges;
  - the proportion and foot terms are **multiplicative**: as additive terms a quadruped (legs plus "arms", no forward feet, wrong proportions) scored 0.67 and outranked its curve skeleton (0.49); now it scores 0.31.
- **Failures.** Lying or flat shapes (wider than tall) and shapes with no two separate legs under one body return `Unsuitable` with "try the curve skeleton or a template instead".

### Region fit (`fit_region.rs`)
- **Base and axis.** The region (an island or a vertex selection) gives a PCA axis. The base is the end nearer the anchor: the parent bone's tail, the rest of the mesh, or the lower end.
- **Refinement.** Optional; it replaces the axis by the region's curve-skeleton chord.
- **Sizing.** The template is generated at reference size, then again with `size = ref·L_region/L_template`.
- **Placement.** It is placed by the minimal rotation, with no twist. The result is a new skeleton or bones under the chosen bone, in one batch.
- **Confidence:** `0.5·inside + 0.3·shape + 0.2·agreement`.

### Ranking across kinds (`proposal.rs`)
`rank` sorts by `confidence + kind.specificity()`, where specificity is +0.03 for `Humanoid`, `Template` and `Rigid` and 0 otherwise. When a fitted humanoid and a curve skeleton are about equally confident, the humanoid wins: it carries names, roles and IK. A clearly better generic skeleton still wins. The bonus is never shown; the displayed confidence stays the measured value. A sort key is used rather than a pairwise "within ε" rule because the latter is not transitive.

## Measured (M7 corpus, `tests/corpus_m7.rs`, resolution 32)
| item | ranked first | curve skeleton overall / mean error | notes |
|---|---|---|---|
| humanoid_t | Humanoid 0.969 (+0.03) vs Skeleton 0.978 | 0.972 / 0.028 | landmarks within 5 % of height |
| humanoid_a | Humanoid 0.992 | 0.971 / 0.029 | |
| quadruped | Skeleton 0.529 | 0.970 / 0.030 | Humanoid 0.305 |
| snake | Skeleton 0.825 | 0.981 / 0.019 | |
| spider | Skeleton 0.531 | 0.967 / 0.033 | 8 legs, 4 + 4 paired; genus 1 (overlapping leg bases), 1 loop reported |
| bird | Skeleton 0.928 | 0.973 / 0.027 | one wing pair |
| blob | (nothing Medium) Skeleton 0.337 | — | negative case |

Errors are a share of the item size.

## Consequences
- Every proposal is ordinary skeleton data in one undo step. The corpus runner checks for each winner that it applies, validates without errors, can be renamed by hand and undoes exactly.
- Known failure modes, all reported rather than hidden:
  - strongly bent or very flat parts pull joints outside the volume (`joints_inside` metric and a warning);
  - real handles are cut open at an arbitrary point (warning);
  - featureless shapes stay Low;
  - humanoids lying down, or with legs fused into one column, are refused with a reason.
- The corpus geometry had to honour its own invariant, "one island per part" (ADR-0032), before Stage B results meant anything.
- Stage C (learned landmark/segmentation models) remains out of scope.
