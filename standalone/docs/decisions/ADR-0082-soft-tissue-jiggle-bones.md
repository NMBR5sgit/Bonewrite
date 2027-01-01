# ADR-0082: Soft-tissue jiggle bones on a skinned humanoid

Status: accepted (2026-12-31). Builds on ADR-0078 (spring constraints, baked
to keys on export) and runs after the ADR-0079/0080/0081 transplant and
rebind. It does not change the transplant pipeline.

## Context

The owner, after the belly fix (ADR-0081 amendment 3): "the breasts and
buttocks do not jiggle at all; even her belly should move a bit when she is
doing jumping jacks." A skeleton moves skin rigidly. Neither the
human-muscle-rig skeleton nor her transplanted rig has a bone inside a
breast, a buttock or the belly, so nothing can lag behind the body. Bonewrite
already simulates `spring` constraints (ADR-0078: the bone's tail is a
damped mass pulled toward its animated pose) and bakes them into every clip
on export. Only `add_jiggle_bone` used them: one bone added by hand, weighted
by hand.

## Decision

`bw_skinning::soft_tissue::add_soft_tissue(scene, skeleton, options)` (CLI
`--add-soft-tissue`; the run-18 harness calls it after the rebind) adds up to
five bones to an already-skinned humanoid: `breast_l`, `breast_r`, `glute_l`,
`glute_r` and `belly`. Each one has a spring.

* **Her frame, from her bones.** The origin is the humanoid hips. *Up* points
  to the neck, *left* to her left hip and shoulder. *Forward* is left × up,
  flipped if her toes point the other way, so the facing comes from her feet
  and not from the side labels. Every size is a fraction of her own
  proportions: trunk height (hips to neck), half the hip width, half the
  shoulder width and leg length. There are no absolute distances.
* **Finding each mass on the mesh.** A search band is set for each part:
  breasts at 0.4-0.9 of the trunk height, 0.2-0.9 of the shoulder half-width
  out. Glutes from 0.35 of a leg below the hip joints to 0.1 of the trunk
  above, 0.1-2 hip half-widths out. Belly at 0-0.35 of the trunk, within
  half a hip half-width of the midline. The apex is the mean of the
  outermost vertices (forward for breasts and belly, backward for glutes).
  Vertices that mostly follow an arm or the head (hands, hair) are skipped.
* **The bone inside the mass.** The bone is a child of the trunk bone nearest
  the apex height. Ribs and the sternum carry no skin (ADR-0081), so they are
  never used. Her breasts hang from `spine_04`, her glutes from `pelvis` and
  her belly from `spine_01`. The head sits halfway between that trunk bone's
  depth and the apex, and the bone points straight out of the mass, 80 % of
  the way to the skin. So it lies inside her body and faces the way she
  faces.
* **Sizing each mass from her skin.** The falloff radii are measured, not
  guessed. Sideways and downward from the apex, the measurement goes as far as
  her skin stays past half the mass's depth (the outline a breast makes
  against the chest), times 1.3. It is kept within 0.5-2 of a
  proportional fallback. The belly's fold stops at the hip joints.
* **Weights: a share of the trunk, nothing else.** A vertex gives
  `strength × falloff` of its *trunk core* weight to the part. Trunk core
  means deform bones that are not helpers, not ribs, not in a limb and not
  in the head. Strengths: breasts 0.85, glutes 0.7, belly 0.5. The falloff is
  smooth:
  * (1 − smoothstep(0.35, 1, q)) over the normalised distance q from the
    apex;
  * times a depth gate, 0 at the bone's head and 1 at the apex;
  * times, for a left or right part, a midline fade, 0 at her midline and 1
    at 0.35 of the radius.

  Several parts together never take more than the largest strength. A share
  under 0.001 is not handed out. Limb and muscle-helper weights are never
  touched, so the skin still follows the thigh in a squat and the pectoral
  with a raised arm.
* **Springs.** Mass 1 kg, **no gravity**: her rest shape already hangs under
  gravity, and gravity in the spring would sag it at the first frame. The
  only motion added is the lag of inertia.

  | Part | Stiffness | ω (rad/s) | Frequency | Damping ζ | Rotation limit |
  |---|---|---|---|---|---|
  | Breasts | 800 | 28 | ~4.5 Hz | 0.3 | 0.5 rad |
  | Glutes | 1200 | | ~5.5 Hz | 0.35 | 0.4 rad |
  | Belly | 1000 | | ~5 Hz | 0.4 | 0.35 rad |

  Each constraint carries `bw:role = soft_tissue`. The bones are tagged
  `soft_tissue` and `jiggle`, and the pairs are symmetry partners.
* Refused when the skeleton already has soft-tissue bones (the tags survive
  the GLB) or lacks the humanoid hips, neck, upper legs, lower legs or upper
  arms.

## Alternatives rejected (measured on her, run 18)

* **Softer springs (2.6-3.3 Hz, ζ 0.2-0.3, first try).** A jumping jack
  drives at about 2 Hz. Her breasts resonated and sat on their 20° rotation
  limit for most of the clip. A spring pinned at its stop moves as stiffly as
  no spring, with a snap each time it lands. At 4.5 Hz they swing freely
  (0-22°, under the 28.6° backstop), and the squat moves them at most 5°.
* **A fixed falloff radius (0.42 of the shoulder half-width, about 9 cm).**
  Her breasts are larger than that: only their front moved and the base
  stayed put. The measured outline gives 11.6 cm × 9.5 cm.
* **Letting a pair overlap at the midline.** At her gluteal cleft, pelvis,
  spine, both thighs and both glute bones made six influences. The
  4-influence limit then dropped the pelvis at one vertex and not at its
  neighbour, and the squat stretched that edge 11× (+8 cm; the playback
  test's edge-growth check failed). The midline fade fixed it.
* **Pruning slivers after the split.** Renormalising afterwards moved limb
  weight (+0.00025 on a thigh). Slivers are now never handed out instead.
* **Taking thigh weight for the glutes.** Her buttocks would stop following
  the thigh in a squat. Only trunk weight is used.

## Results (her, jumping_jack and squat)

* Peak swing in jumping_jack: breasts 22°, glutes 14°, belly 19.5°. At the
  skin that is about 3 cm at the breast tips and about 1 cm at the glutes
  and belly. In the squat, ≤ 5°.
* Arms past the elbow: still 100 % forearm-led. Studio matches Blender to
  about 1 µm (bones and mesh, squat frames 1 and 46).
* Edge growth in the squat: 1286 edges above 0.5 % (2064 before the midline
  fade). The worst edge involves no soft bone.
* Belly crease p95 at the jump's top (t 0.58): 0.00056 of her height in the
  0.50-0.56 band (0.00039 without soft tissue). That is the intended bend,
  below the 0.00065 that showed ridges in 1.11.7, and renders stay smooth.
* Tests:
  * `soft_tissue_bones_sit_inside_each_mass_at_any_size` (sizes 0.5, 1 and 2:
    placement, parents, mirror symmetry, scale invariance, rest and bind
    heads, the apex / rim / back weights, the midline, limbs untouched,
    springs, refusing twice);
  * `soft_tissue_faces_the_way_her_feet_point`;
  * `soft_tissue_adds_only_the_parts_asked_for`;
  * CLI `add_soft_tissue_adds_jiggle_bones_and_exports_their_motion_baked`
    (the GLB carries the bones and baked swing);
  * the run-18 harness and the playback test.

## Consequences / not yet

* A **.vrm** export carries the bones and their baked clip keys. VRM players
  ignore glTF clips, though, and Bonewrite does not yet write
  `VRMC_springBone` joints from `spring` constraints. So in a VRM runtime the
  jiggle does not run yet. Next slice: map each spring to a VRM spring joint
  (stiffness, drag and gravity power from ω and ζ, with a virtual tail).
* Studio has no button for it yet (CLI and API only).

## Amendment 1 (2027-01-01, 1.12.1): visible glutes and belly, no skin patches

The owner: the glutes and belly hardly moved, and in places the skin showed
patches. Measured on her (run 18, jumping_jack):

* **Stronger and wider where needed.** Strengths are now breasts 0.85,
  glutes 1.0 and belly 0.8. A new `SoftPart::reach` scales the measured
  *sideways* falloff radius only: glutes 1.5, breasts and belly 1.0.
  Scaling the vertical radius as well moved the fold of her bikini band and
  creased the top of her cleft even at 9°, so it was dropped. A belly reach
  of 1.4 gave no benefit and was reverted to 1.0.

  | Part | Stiffness | Damping ζ | Rotation limit | Reach |
  |---|---|---|---|---|
  | Breasts | 800 | 0.3 | 0.5 rad | 1.0 |
  | Glutes | 1300 | 0.3 | 0.5 rad | 1.5 |
  | Belly | 1400 | 0.35 | 0.4 rad | 1.0 |

* **Smoother weights, still at most four influences.** The falloff is now
  `1 − smoothstep(0.15, 1, q)` and the depth gate is `smoothstep(0, 0.5)`.
  The soft share is smoothed over neighbouring vertices within 0.02 of her
  trunk height, so overlapping chunks of the scan get the same share. The
  trunk bones give their share back by water-filling. While a vertex has
  more than four influences, the lightest is dropped; then the standard
  4-influence limit runs. More than four influences is not an option.
* **Midline kept.** Letting both glutes share the cleft sheared and creased
  it, so the midline fade stays. The test asserts that midline vertices take
  no glute or breast weight and that no vertex takes both sides of a pair.
* **Loops close within a thousandth of the skeleton.** `bake::is_loop`
  compared a clip's first and last poses with an absolute 1e-5. Her
  jumping_jack ends 0.9 mm off, so it was not treated as a loop, and the
  springs restarted from rest every cycle (a visible snap). The translation
  tolerance is now 1e-3 of the skeleton's size (at least 1e-5); rotations
  must agree to dq ≥ 1 − 1e-6. Test
  `a_loop_may_close_within_a_thousandth_of_the_skeleton`.

Results: peak swing breasts 19.8°, glutes 13.6° (about 1.1 cm over ~400
vertices), belly 16.9°. Squat edge growth: 1100 edges above 0.5 % (71 ppm;
the source scan alone has 4862 ppm). Remaining: her upper belly shows faint
lighter patches mid-swing. A stiffer belly (k 2000, 10.6°) and a narrower
reach did not remove them, and the overlapping-chunk probe found no chunk
separating there, so they are a known limitation (R-21).
