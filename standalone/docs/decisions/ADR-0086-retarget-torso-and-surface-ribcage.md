# ADR-0086: Retarget facing and torso guard; a ribcage from the body shape

Status: accepted (2027-01-01, 1.12.8)

## Context

The owner retargeted 15 Mixamo clips onto their hand-rigged model (1.12.7).
They reported three problems: some clips faced the wrong way, the head fell
forward with the chin on the chest, and the chest bulged whenever the arms
rose. Measured on their file:

* **Facing.** The rig's foot bones run from the ankle back to the heel.
  Forward was read from ankle to toe *joint*, so every clip came out
  `mirrored`, turned 179 degrees.
* **Head.** The Mixamo source rig puts `Head` 11 cm behind `Neck` (a
  misplaced joint; `HeadTop_End` is 6 mm from `Head`). Neck-to-head points
  77 degrees back, so the target neck was rest-aligned to it. The head sat
  50-77 degrees forward of the chest in most clips.
* **Chest.** `upperChest` was rest-aligned towards its first mapped
  descendant by bone order, which was `leftShoulder`, not the neck.
* **Arm raise.** The body has no rib geometry and the spine bones own
  almost no skin. The shoulder bones owned 5,968 of the 11,157 front-chest
  vertices, so the chest drifted up to 9.6 % of her height (p95 6.2 %) away
  from the spine when the arms moved. `add_ribcage` needs rib pieces in the
  mesh, so it cannot help here.
* The rig also had `bone_47`, an unmapped sibling of `head` holding half of
  the head, which did not follow the head (fixed in the owner's file by
  reparenting it under `head`).

## Decision

* **Facing from the toe tip.** `toe_cue` measures the ankle to the toe's
  first child, else the toe's tail (+Y times its length), else the toe
  joint.
* **Midline rest alignment along the chain.** An unsided bone measures its
  rest direction towards its first *unsided* mapped descendant (the neck,
  not a collarbone), falling back to the first mapped descendant.
* **Torso guard** (`TORSO_REST_MAX_DEGREES` = 45). For spine, chest,
  upperChest, neck and head: when the source direction towards the next
  midline bone is more than 45 degrees from the source's up, and the
  target's own direction is within 45 degrees, the bone is aligned to the
  up instead. It is listed in `RetargetReport::torso_upright` and in the
  fidelity note `RETARGET_TORSO_UPRIGHT`. Two rigs with the same odd joint
  still match each other.
* **Character up without the face.** The source/target up is measured
  from the unsided mapped bones, leaving out `head` and `jaw` when there
  are others: their joints sit off the body's axis.
* **Ribcage from the body shape** (`ribcage::add_surface_ribcage`; Studio:
  Skin panel, **Add ribcage from body shape**). For every spine bone whose
  head is within 16 % of the mesh height below the neck, and each side:
  the nearest surface crossing from the spine at 65, 115 and 160 degrees
  around it (back to front; the facing comes from the left and right
  bones). A 3-bone chain runs from the spine through points 85 % of the
  way out. The bones are tagged `ribcage`, named `rib_NN_[mid_|end_]l/r`
  top-down, and get inverse bind matrices and no weight. The Studio
  command then recomputes automatic weights on every mesh bound to the
  skeleton with `rebind_transplanted`. That sums rib weight onto the spine
  bone each rib hangs on, so the ribs have no keys to retarget. One undo
  step (`Cmd::RestoreSkeleton`).
* `rebind_transplanted` binds meshes by id. It passed the index, which only
  worked because every transplant scene had ids equal to indices.

## Consequences

* The owner's 15 clips: `mirrored false`, turn 1.1 degrees, `torso_upright
  ["neck"]`. The head is now -36 to +38 degrees from the chest (looking
  down or around). T-Pose is 4 degrees.
* With the ribcage their front chest is all spine-owned. Drift from the
  spine is p95 0.56 % of the height, max 2.0 % (was 6.2 % / 9.6 %).
* The skin at the sides of the chest still stretches where the upper arm
  takes over. Over-stretched edges go from 0.80 % to 0.81 % in the T-pose
  and from 1.73 % to 1.27 % in the squat. The worst edges are in the
  armpits (R-24).
* The ribs add 78 bones to their rig (86 -> 164). Exports carry them as
  ordinary deform bones with no weight.
* Tests: `a_foot_bone_that_runs_to_the_heel_still_faces_the_toes`,
  `the_torso_stays_upright_when_the_motion_has_a_misplaced_head_joint`,
  `surface_ribcage_follows_the_body_at_any_size_and_facing`,
  `a_ribcage_from_the_body_shape_gives_the_chest_back_to_the_spine`, each
  with mutation checks.
