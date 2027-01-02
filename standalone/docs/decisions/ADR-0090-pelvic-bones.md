# ADR-0090: Pelvic opening driven by two drawn bones

Status: accepted (2027-01-02, 1.12.13)

## Context

After 1.12.12 the owner drew two bones at the opening between their model's
legs (`bone`, `bone_01`) and said they are in the right place. Asked what
they are for, the owner answered: drive the pelvic opening; widen by scaling
sideways; driven by the thighs, automatically; replace the ADR-0089 shapes
with them. `bone_01`'s tail left the body: "shorten it", keeping its start
and direction. Its head was later found outside the skin; the owner chose to
move the head just inside.

Pose drivers (ADR-0078) could only set morph weights, so they could not
scale a bone.

## Decision

**Data model.** `DriverPose.bones: Vec<BoneScaleBinding { bone, scale, weight }>`:
a pose may scale bones as well as set morphs. The field is empty by
default and left out of the file when empty, so it is additive in schema 1.5
(older Bonewrite ignores it). Validation: a finite weight, positive finite
scales, one scale per bone per driver; a missing bone is a warning. Plugin
JSON carries it with ABI bone indices.

**Evaluation.** `apply_driver_bones` runs at the end of `apply_constraints`
(on its early-return path too). It sets, not multiplies, each driven bone's
posed local scale to `rest × (1 + Σ w·(scale − 1))`, so evaluating twice gives
the same pose, and drivers add. Exports bake driven bones to Scale keys
(replacing any there); the report adds "and as scale keys on N bone(s)".
Deleting a scaled bone removes that binding and keeps the driver, with a
note.

**The tool.** `bw_skinning::pelvic_bones::drive_pelvic_bones(scene, skeleton, [a, b], opts)`:

* Removes the ADR-0089 shapes, their drivers and their morph-key columns,
  then runs ADR-0089 on a copy to read how far each wall vertex should move.
* Places both bones under the hips. Each keeps its head and direction; its
  local X is rolled to her left; bind = rest; the inverse bind matrix is
  `L⁻¹ · IBM_hips`, so at scale 1 it skins exactly as the hips.
* A head outside the skin (the bone crosses the bind-pose surface an even
  number of times ahead of it, 0 included, over all meshes together)
  slides back along the bone to the surface, plus `depth` (0.05) of the
  body's thickness there. A tail that leaves the body ends at `inside` (0.8)
  of the way to the surface.
* Weights: per wall vertex, `ratio = d / x` for the nearer bone on the
  vertex's side; `S = 1 + median(ratio / min(donor weight, target 0.25))`;
  `w = min(ratio / (S − 1), cap 0.4, donor weight)`, taken in proportion
  only from **donors**. Donors are the hips and bones under them that skin as
  the hips at rest, where neither they nor a bone between them and the hips
  has a humanoid role, a clip key, a constraint or a driven scale (her
  hip-socket bones). Weight moved between donors changes no pose.
* At most `limit` (4) influences per vertex: the donors merge onto their
  largest one, and a vertex whose other bones already fill the limit is
  left as it is (`limited`). Engine profiles keep 4 and trim the smallest,
  which tears neighbouring vertices apart.
* Two drivers, `pelvic_bones_l` / `pelvic_bones_r`, on the thighs, with the
  ADR-0089 poses, mode and radius. Each pose scales both bones to `[S, 1, 1]`
  at half the pose weight: one leg out opens it half way.
* Refuses (scene unchanged): the same bone twice, a bone with children, a
  body bone (hips, legs), drivers already present, no opening found.
* Studio: **Drive pelvic opening with 2 selected bones** in the Skin panel
  (enabled with exactly two bones of the skeleton selected) calls
  `Document::drive_pelvic_bones`. One undo step (`SetPoseDriver` removals,
  `RestoreSkeleton` with skins, `ReplaceMesh` per mesh that lost shapes,
  `SetClip` per narrowed clip, `SetPoseDriver` additions); reports
  `PELVIC_BONES_DRIVEN`.

Rejected:

* **Taking the bones' weight from all influences.** It pulled the walls
  toward the pelvis and tore at each bone's plane: on her file edges
  stretched over 2x rose from 43,793 to 165,272 (worst 152x), and the gap
  closed by about 3 mm.
* **The hips as the only donor.** Her walls carry a mean hips weight of
  0.023 (1,233 of 2,907 strong vertices have none): S 22.6 and only about
  35 % of the gap.
* **Keeping 5 influences.** 8,508 vertices would carry 5. Engine profiles
  (4) trim per vertex.

## Consequences

On her file (`blondie_v7`): S 3.8; 3,798 + 4,580 vertices take weight from
the hips, `bone_52`, `bone_48` and `spine_01_02`..`05`; 3,165 vertices left
as they were (4 influences); `bone` shortened 1.8 to 0.4 cm; `bone_01`'s
head slid 2.2 cm back to just inside and it is shortened 6.8 to 0.3 cm. Gap
at each clip's widest frame, shapes → bones: Overhead Squat 3.0 → 1.8 mm,
Jumping Jacks 2.0 → 1.2, Dancing 2.4 → 1.4, Jogging 0.1 → 0.1, Catwalk 0.2 →
0.1. Edges stretched over 2x: shapes 43,793, bones 43,403, none 42,367;
worst edge unchanged; the rest pose does not move.

* The bones open about 60 % as far as the shapes did: the 4-influence limit
  and the moved pivot cost the rest (R-27).
* A donor posed by hand in Studio (not keyed) would move the skin the bones
  took from it (R-28).

Tests: `pelvic_bones_are_placed_weighted_and_driven_at_any_size_and_facing`,
`pelvic_bones_replace_the_opening_shapes_and_their_morph_keys`,
`pelvic_bones_refuse_unusable_bones_and_leave_the_scene_alone`,
`pelvic_bones_take_weight_from_bones_moving_as_the_hips_within_four_influences`,
`a_pelvic_bone_drawn_outside_the_skin_slides_back_inside_along_itself`;
`pose_driver_bone_scales_validate_roundtrip_and_stay_out_of_old_files`,
`a_driver_scales_a_bone_from_rest_to_full_idempotently_and_drivers_add`,
`exports_bake_bone_scaling_drivers_into_scale_keys_and_the_project_keeps_them`,
Studio `pelvic_bones_replace_the_shapes_in_one_undo_step_and_bake_to_scale_keys`.
23 mutation checks are all caught (set vs multiply, drivers adding, the
weight slice, the early-return hook, scale keys, validation, command check,
delete cleanup, plugin JSON, humanoid exclusion, donors-only take, IBM, tail
shortening, half weight, donor merge, the limit, outward sign, donor filter,
roll, outside parity, depth, head write, back ray).
