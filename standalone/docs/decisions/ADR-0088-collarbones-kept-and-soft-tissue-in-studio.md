# ADR-0088: Collarbones keep their rest direction; soft tissue in the Studio

Status: accepted (2027-01-02, 1.12.10)

## Context

After 1.12.9 the owner asked for two things on their hand-rigged model: fix
the deformation when her arms are up, and add breast movement.

**Collarbones.** Rest alignment turned every mapped target bone so that its
rest direction matched the source's. Her collarbones start at the breastbone,
in front, and run back to the shoulder. Mixamo's start at the neck base and
run straight out. Aiming hers at Mixamo's swung and rolled her shoulders by
about 35 degrees in every clip, before any motion was applied.

**Soft tissue.** `bw_skinning::soft_tissue::add_soft_tissue` (ADR-0082) had
no command in the Studio. Run on her file, it also had two bugs:

* It bound meshes by list position, not by id (the same bug 1.12.8 fixed in
  the transplant re-weight). It failed on any scene whose mesh ids are not
  0, 1, 2 and so on.
* It read her facing from the foot bone to the toe *joint*. On her
  high-heeled rig (ADR-0087) the toe joint is the heel, behind the ankle, so
  it put the breast bones on her back and the glute bones on her front. The
  upper back skin was handed to "breast" springs, and Overhead Squat went
  from 4 to 1,474 edges stretched over 10x on `spine_01_21`.

## Decision

* A collarbone (humanoid `leftShoulder` / `rightShoulder`) skips rest
  alignment and keeps its parent's turn. It keeps its own rest direction on
  the chest, and the source's shoulder rotations apply on top. The upper arms
  are still aligned. The report lists them in
  `RetargetReport::shoulders_kept`, and the fidelity report shows
  `RETARGET_SHOULDERS_KEPT`.
* The Skin panel gets **Add soft tissue (breasts, glutes, belly)**. It calls
  `Document::add_soft_tissue` on the meshes bound to the skeleton. It is one
  undo step (the skeleton and skins restored, plus one `AddConstraint` per
  spring). It refuses a second run and reports `SOFT_TISSUE_ADDED`.
* Soft tissue binds meshes by id.
* Soft tissue reads facing from the toe *tip* (the toe's first child, else
  its tail), flattened against the ground (+Y), not against her trunk (hers
  leans back 9 degrees). Of the feet whose tip points clearly along the
  ground (horizontal part over 30 %), the planted one (lowest tip) decides:
  her bind pose has the left leg bent back, its shoe pointing down and back.
  With no such foot, the toe joints decide as before.

## Consequences

* On her file, breasts now hang on `chest` in front, glutes behind, belly in
  front. Spring swing over the clip (degrees, mean / max): Jumping Jacks
  breasts 12-13 / 27.6, Jogging 10 / 21, Overhead Squat 2 / 7.5. Torso edges
  stretched over 2x rose by about 1 % with the springs baked (Jumping Jacks
  557.6k to 563.1k, Jogging 217.3k to 223.4k; worst edge unchanged).
* In Jumping Jacks the breasts come within 1 degree of the 28.6 degree
  rotation limit, so they may stop on it at the top of a bounce (R-26).
* The arms-up deformation is **not fixed**. With the arms overhead her upper
  back, from the shoulder blades to the neck, still rises with the arms. Her
  weights give the back to the upper arms (a back vertex near the spine:
  `leftUpperArm` 0.54, `rightUpperArm` 0.23), because her arms hang close to
  the body and her spine bones sit toward the front of the chest. Tried and
  rejected, by the stretch count over four clips and by renders (the 1.12.9
  re-weight with the ribcage scores 927k edges over 2x):
  * ribs taking only their heat share of her own weights: 1.64M;
  * guards keeping arm weight only within 3-5 arm radii: the arms are too
    close to the back to separate by distance;
  * blending her weights back in around the armpit: 877k, but small tears at
    the sides;
  * a guard on which way the skin faces: 1.02M;
  * Laplacian smoothing around the shoulder joints: capped at 96 passes,
    about 1 cm on her 1 mm mesh, so no visible change;
  * keeping ribs clear of the arms (`ARM_CLEARANCE`): no gain (907k without,
    927k with);
  * geodesic voxel weights at 256 voxels: 2.16M and visibly noisy.

  R-24 stays open.

Tests: `a_collarbone_keeps_its_rest_direction_and_takes_the_source_motion`
(two mutation checks: skip disabled, report kept but aligned anyway);
`plan_is_one_undoable_clip_and_reports_what_is_not_carried` (the note);
`soft_tissue_adds_spring_bones_in_one_undo_step` (Studio command; mutation:
springs dropped); `soft_tissue_reads_a_heeled_foot_by_its_toe_tip` (mutations:
toe joints only, raised foot decides, mesh index instead of id).
