# ADR-0081: Ribcage bones read from the skeleton's own bone pieces

Status: accepted (2026-12-31). Extends ADR-0079 / ADR-0080 (the transplant
pipeline is unchanged; this adds a step before it and one rule to the rebind).

## Context

Her upper body bulks when the arms come down from the T-pose. The owner asked
for a ribcage the collarbones attach to, built on a *copy* of the
human-muscle-rig female skeleton, so the result becomes the base file for
autorigging female humanoids (and a list of what the male file needs).

The source rig has no rib bones: its rib meshes (separate pieces in the
`bones` material) are skinned to the spine with blended weights, and the
collarbone roots (`girdle_l/_r`, non-deform) hang directly on `spine_05`.

## Decision

1. `bw_rig_engine::ribcage::add_ribcage(scene, skeleton)` reads the ribs from
   the skinned body itself; there are no absolute distances, every threshold is
   a fraction of the body height H:
   * pieces = connected components, restricted to the `bone*` material when
     there is one, whose dominant bone is a spine bone (`spine`/`chest`);
   * rib = a lateral piece whose nearest vertex is < 0.027·H from the spine
     polyline and whose far end is > 0.035·H from it; head = nearest vertex,
     tail = farthest, +Z towards the bulge; parent = the piece's dominant spine
     bone; named `rib_NN_l/_r` top-down, symmetry partners set;
   * sternum = the midline pieces > 0.045·H in front of the spine, one bone
     top to bottom, inserted before the girdles;
   * cartilage goes to the nearest rib tail within 0.05·H;
   * the pieces are weighted rigidly (1.0) to their new bone;
   * spine children whose branch holds a `clavicle` are reparented under the
     sternum; rest and bind locals and their clip keys are converted, so
     every old bone's world pose is unchanged (verified in Blender on five
     clips: bone heads ≤ 2.5e-7 m, non-rib vertices ≤ 1e-6 m);
   * local scales are set to exactly 1 (orthonormal frames), because the
     transplant asserts a rigid conform.
   Errors: no skeleton, no skin, no spine, already has ribs, no rib pieces.
2. CLI `--add-ribcage` runs after merge/place-on-grid and before the fit and
   the transplant. It appends a change note to the glTF asset's
   `extras.modifications`, next to the CC BY 4.0 attribution (adaptations must
   say what changed).
3. Conform: a bone both arms hang from with no centre joint below it (the
   sternum) is not on either limb's line. It is not filled from one side
   (which swung `girdle_r` across the midline) and rides its parent rigidly.
4. Rebind: ribcage bones (`ribcage` tag, or named `rib_NN_l/_r` / `sternum`
   after a glTF round trip drops the tags) get no skin on a transplant target.
   They ride their spine bone rigidly, so the skin over them belongs to the
   spine. Heat-weighted as bones of their own, they split the chest's core
   weight into slivers that the 4-influence limit dropped, inflating the
   helpers' share (her shoulder bulge p95 went from 1.18 to 1.46 with the arms
   down).
5. The fit snaps decomposed scales within 1e-6 of ±1 to exactly ±1 (f32 inverse
   bind matrices of rotated bones decompose to 0.99999998).

## Result (run 18, her body with the ribcage skeleton)

* The harness, the Studio playback/tear test and the CLI tests pass; motion
  matches the source to 2e-7 m and Blender to 1.3e-6 m.
* The shoulder bulk is **not** fixed by the ribcage: it measures the same as
  without it (side_bend t=0 ball p95 1.181 vs 1.180). This is expected, since
  the collarbones' motion is unchanged by construction. The bulge lives in the skin weights:
  `trapezius_middle_l` owns about 45k of her vertices and swells (median 1.065, p95 1.22), and her
  helper share is 18 % against the author's 7.5 %. The author's mesh is
  muscle surfaces, so her skin's closest source points are helper-heavy.
  Still open (RISK_REGISTER R-19).

## Male skeleton: additions to carry over

The female file now has 12 ribs per side and a sternum. The male file needs:
* the same `--add-ribcage` step (it needs rib pieces in a `bone*` material and
  spine-weighted rib meshes; check the male source has them);
* the sternum-hung girdles (follows from the step);
* the same naming (`rib_NN_l/_r`, `sternum`) so the rebind rule applies;
* a check for what the female file has that the male one lacks (breast/jiggle
  helpers are female-only; toes, jaw and eyes to be compared when the male
  file is added).

## Consequences

* Skeleton files under `H:\Temp\bw_rar\skeletons\female\` (original copy,
  ribcage file, NOTICE) are the working base; the owner's originals stay
  untouched.
* The harness takes its source from `BW_MUSCLE_SRC` (defaulting to the
  original), so both skeletons stay under test.
