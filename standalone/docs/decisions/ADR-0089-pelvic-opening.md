# ADR-0089: Pelvic soft tissue: the opening parts when the thighs spread

Status: accepted (2027-01-02, 1.12.11)

## Context

After 1.12.10 the owner asked that the opening between their model's legs
part a little in some motions (jumping jacks, squats, wide dance steps), and
asked for it to be added as a command.

Her weights split each wall of the opening about evenly between the two
thighs: each wall is 45-55 % its own thigh, the rest mostly the other thigh,
with 3-12 % trunk. When the legs spread, both walls follow the average of
the two thighs, so the opening stays shut. It must not move in other places:
behind the opening is the buttock cleft, and in front and below, the inner
thighs touch at the midline but carry 70-90 % of their own leg.

## Decision

`bw_skinning::pelvic::add_pelvic_soft_tissue` adds, on the meshes bound to
the skeleton:

* **Two blend shapes**, `pelvic_open_l` and `pelvic_open_r`. Each moves its
  side's walls straight out along her left / right, at most
  `opening × hip half-width` (default 0.03: 2.5 mm a side on her model, about
  5 mm of gap). The move fades over `reach` (0.3 hip half-widths) across and
  along the body. It is 0 on the midline and across it, so the floor of the
  opening stays and shows when the sides part. Skin that carries 0.65-0.85 or
  more of its own leg fades out, and the arms do not move.
* **The walls** are the vertices within 0.1 hip half-widths of the midline,
  0.2-1.3 hip half-widths below the hip joints and at most 0.25 behind them,
  whose normal faces the midline, with under 0.65 of their own leg and under
  0.5 arm weight. At least 12 are needed, 6 a side, else
  `no opening found between the legs`. A mesh without stored normals gets
  area-weighted face normals.
* **Two pose drivers** (ADR-0078), one per thigh, each setting its own side's
  shape. Their poses are thigh directions relative to the pelvis, not turns
  from the bind pose, because her bind pose has the right thigh turned 14
  degrees in and back and the left straight down. Out is the angle from her
  sagittal plane; forward is the angle within it. Legs together, crossed,
  walking or kicking: 0. Spread: 0.6 at 25 degrees, full at 45. Sitting:
  0.25. A squat with the knees out (30 out, 90 forward): 0.9. `Swing` mode
  when the thigh runs along its local ±Y, so twisting the thigh does not
  count; else `Rotation`.
* The weights, the bones and the positions do not change. Clips that already
  key the mesh's morph weights get zeros for the new shapes. The command
  refuses a second run.
* Studio: **Add pelvic soft tissue (opening)** in the Skin panel calls
  `Document::add_pelvic_soft_tissue`. It is one undo step (`ReplaceMesh` per
  changed mesh, `SetPoseDriver` per driver, `SetClip` per widened clip) and
  reports `PELVIC_SOFT_TISSUE_ADDED`. Exports bake the drivers to morph keys
  (ADR-0078).

Rejected:

* **Helper bones under the hips, moved by a `Driver` constraint from each
  thigh.** That needs new weights around the opening, and exports drop
  non-spring constraints. On her file the helper weights raised edges
  stretched over 2x in the pelvis from 1,808 to 28,510 in Jogging (worst 4.0
  to 10.6).
* **Reweighting each wall to its own thigh.** The walls then tear apart in
  every step.
* **Poses as turns from the bind pose.** The same spread opened one side
  long before the other.

## Consequences

On her file (1,175 wall vertices; 6,983 / 5,755 vertices moved in 7 / 9
meshes), the gap between the two walls' centres at the clip's widest frame:
Jumping Jacks +2.0 mm, Overhead Squat +3.0 mm, Dancing +2.4 mm, Jogging
+0.1 mm. Catwalk Walking reaches a weight of 0.13 at most. Pelvic edges
stretched over 2x, over six frames of four clips: 37,440 to 38,866 (+3.8 %),
worst edge unchanged. With `opening` 0.08 the gap reaches +10 mm, with
+30 % stretch.

* The opening is a fixed sideways move; it does not follow how far each
  thigh turns within the pose's weight, and it does not jiggle (R-27).
* The default size is a guess: the owner did not say how wide (R-27).

Tests: `pelvic_opening_moves_only_the_walls_outward_at_any_size_and_facing`,
`pelvic_opening_parts_when_the_thighs_spread_and_stays_shut_walking`,
`pelvic_opening_reads_stored_normals_like_its_own`,
`pelvic_opening_scales_with_the_options_and_widens_morph_keys`,
`pelvic_opening_refuses_a_body_without_one`, on a synthetic crotch
(`testbody::crotch`: walls, cleft, inner thighs, floor and outer hips at
known places, mesh id 7). 11 mutation checks are all caught: own-leg filter,
thigh fade, direction, midline, thigh swap, driver side sign, cleft depth,
swing along ±Y, widened keys, mesh id, normal facing. Studio:
`pelvic_soft_tissue_adds_shapes_and_drivers_in_one_undo_step_and_bakes_on_export`
(mutations: drivers dropped, meshes not replaced).
