# ADR-0080: Transplant that plays — frames, rig references and the author's skin

Status: accepted (2026-12-31). Refines ADR-0079 (its "Rebind" and "Facing"
bullets are superseded by the sections below; the rest stands).

## Context

v1.11.1/1.11.2 transplanted the muscle rig onto the owner's body and exported
it, but the clips tore the mesh on Play in Studio and in Blender, the VRM
export lacked a humanoid map, and IK constraints still pointed at the old
skeleton. Run 18 (`crates/roundtrip/tests/run15_muscle.rs`) traced each
failure to a root cause:

1. The 1.11.2 facing fix baked a Z mirror (`diag(1,1,-1)`) into the joint
   frames: every rest frame had a negative determinant and clips sampled in
   those frames bent limbs the wrong way.
2. The conform step anchored the rig off-centre, and helper bones (muscle /
   ease) kept their source lengths, so they reached out of the body.
3. The old skeleton's constraints, IK/FK pairs, stretch, pose drivers,
   library poses, expression bone offsets and selection sets survived the
   swap and named bones that no longer exist.
4. The glTF writer only emitted `extras.bonewrite.rig` when the rig had
   constraints; once the stale ones were pruned the muscle/ease tags vanished.
5. Heat-diffusion weights gave muscle helpers skin they do not own
   (`pectoral_middle_l` 0.61 at the elbow); the helper's own swing in the
   squat stretched the elbow ×47 (+0.18 m).
6. Her body arrives as 13 glTF chunks of ≤ 65 535 vertices. Weighted chunk by
   chunk, seam twins took different bones (a heel fragment took `thigh_l`
   1.00, its twin the shin) and the squat cracked the seam open by 0.70 m.

## Decision

`transplant_scene` runs: fit → `unmirror_frames` → conform (centred) →
`snap_feet_to_mesh` → `align_bone_axes` + `cap_helper_lengths(sk, 0.1)` →
`assign_vrm_humanoid` → `prune_rig_refs` → skeleton swap → clear old skins →
retarget scene clips. Source clips go through `carry_clip` = `copy_clip` →
`unmirror_clip` → `reframe_clip`.

- **No mirrored frames.** The facing flip stays a mirror of *positions*
  only; `unmirror_frames` gives every joint a proper rotation frame and
  `unmirror_clip` conjugates the keys so world motion equals the source's
  seen through the mirror (proved to 1e-7 against the conjugated source).
- **VRM humanoid map** (`humanoid_map.rs`): VRM requires specific bone
  names/roles; the transplant writes the role map (52 bones on the muscle
  rig, no required role missing).
- **Rig pruning** (`prune_rig_refs`): everything on the old skeleton that
  names its bones is removed; rigid attachments move to the bone with the
  same humanoid role, else are dropped. Each removal is reported in
  `Transplanted::rig_notes` (CLI text + JSON).
- **glTF rig extras** are written whenever any bone carries tags, standard
  map, side, limits or envelope — not only when constraints exist.
- **Source deform flags** (`source_deform_skeleton`): bones the source's own
  skin never weights (motion root, girdles, acromions) get `deform=false`;
  automatic weights skip them.
- **Rebind** (`bw_skinning::transplant_bind::rebind_transplanted`, shared by
  the CLI `--transplant` and the tests):
  - all meshes are weighted as **one surface** (concatenated, seam twins
    welded in the solve), then split back per mesh: chunk seams cannot crack;
  - core bones take heat-diffusion weights (helpers masked out);
  - helpers take the **author's** share: the source body is laid onto the
    fitted joints (`source_skin_surface`: per-bone similarity of the source
    segment onto the fitted one, LBS-blended with the author's weights) and
    the author's weights are transferred by closest point. Only the helper
    part is kept; the core weights are scaled to the remainder;
  - a helper keeps `1 − (core weight on the opposite body side)` of its
    weight, continuously, so a closest point that landed on the other thigh
    or arm brings nothing and the midline gets half rather than a coin flip;
  - the helper split is smoothed, then limited to 4 influences, pruned
    (< 0.01) and normalised; rest IBMs come from `rebind_ibms`.
- **Every distance is relative to the target model** (owner requirement: the
  scale depends on the model the skeleton is placed into). `model_size` =
  largest rest bounding-box extent of all meshes; transfer reach =
  `DEFAULT_REACH` 0.08 × size; helper smoothing radius = 0.0105 × size,
  passes = (radius / median edge)², clamped 4..=96. The fit's own scale was
  already measured per target (`Transplanted::scale`).

- **Facing is measured, never assumed** (amendment, owner report "the
  skeleton is in her body backwards"). 1.11.x mirrored every +Z source onto
  every target because it assumed targets face -Z; her body faces +Z, so the
  muscle rig went in backwards (toes at her heels, pectorals on her back).
  Her run-14 auto-rig was itself backwards, which hid it. `target_facing`
  reads the body's feet in mesh space (per side, toes reach further ahead
  of the shin axis than heels behind, 1st/99th percentile, both sides
  agreeing by > 2 % of height); else the replaced rig's toe bones (placed by
  their node); else -Z. Mirror iff source toes and target facing disagree.
  `Transplanted::facing` and the CLI report (`facing`) carry sign and
  evidence; a replaced rig disagreeing with the feet is a rig note.
- **The core split is smoothed too**, with the helpers' size-relative
  radius: heat weights hand over within a few edges, which on a coarse patch
  is one long edge (her upper back: spine_05 0.70 → 0 across 2.3 cm,
  stretching ×4.6 in the squat).
- **Hands are rolled into the mesh's hands** (amendment, v1.11.4; owner
  report: arms forward showed palms out and thumbs down, push-ups on the
  backs of her hands, and at rest the hand bones sat a quarter turn off her
  mesh). The conform aims bones by the shortest arc, so the roll about the
  arm stayed the source's: the muscle rigs are authored palms forward, her
  T-pose is palms down. Clips key absolute local rotations, so the posed
  hand bones follow the author's motion while the skin was bound to a hand
  frame rolled against her mesh. `orient_hands_to_mesh` (after the foot
  snap, before the axis alignment) rolls each hand's parent (the radius:
  forearm pronation, elbow axis kept) about its own axis. The angle is the
  shape's: the palm width (major axis of the mesh hand's cross-section in
  the finger part, beyond 60 % of the finger span, clear of the thumb) onto
  the knuckle line (index_01 → little_01). The half turn comes from the
  thumb side (where the mesh sticks out further in the thumb's slab); the
  nearest-vertex distance cannot tell, since a flipped hand also puts the
  fingers in the fingers, and on her mesh it picked the flip. A ±10° trim
  uses that distance. After the roll, the non-thumb finger bones are laid
  into the mesh's palm plane (knuckles onto it, curl removed): the author's
  relaxed curl hung 2–5 cm below her flat fingers. Clips keep the author's
  finger keys, so posed fingers still curl. The roll is applied only when
  the shape calls for > 5° (a hand already right is left alone). Everything
  is relative to the finger span. `Transplanted::hand_twist` and the CLI
  (`hands`) report the angle, flattened bones, and finger-joint distance.

## Verification

- Unit: `transplant_bind` tests build an arm tube at ×1, ×10 and ×0.1 with a
  1.5 %-of-size standoff and assert identical weights and pass counts, the
  helper at the elbow (0.25–0.45) and nowhere else (< 0.01), rest IBMs at the
  scaled heads, ≤ 4 normalised influences, and a left helper giving way on a
  right arm. Mutants with an absolute reach or radius fail.
- Harness `muscle_transplant_run15`: 806 792 vertices, 0 unweighted,
  800 886 within reach; arm weights forearm-led past the elbow (≥ 99.8 %);
  VRM export clean; tags survive the GLB.
- `studio_playback_matches_flipped_source`: every clip plays with no skipped
  channel; bones and mesh equal Blender's import at squat f1/f46 (< 1.2e-6
  m); tearing is measured against the source rig's own body under its
  author's weights, scaled by the measured size ratio (1.899 / 1.583), with
  thresholds as % of size: worst edge growth 0.048 m vs the source's 0.051 m,
  > 1.5 % growth at 16 ppm vs 143 ppm; chunk seams stay within 0.2 mm.
- After the facing amendment: not mirrored; toe tips at her toes (0.169 vs
  mesh 0.158), ankles ahead of her heels, pectorals in front of the spine and
  trapezius behind; all 15 clearly front/back-pointing bones agree with the
  source; 806 792 / 806 792 vertices in reach; worst growth 0.053 m vs the
  source's 0.051 (limit 0.071), > 1.5 % at 25 ppm vs 143. Unit tests:
  `target_facing` at ×1/×10/×0.01 both signs and its fallbacks;
  `transplant_scene` into +Z and -Z bodies; a coarse-patch handover
  (root 1.00 → 0.00 across one edge without core smoothing, 0.55 → 0.45 with
  it). Mutants (assume -Z; no core smoothing) fail.
- After the hand amendment: radius_l +126°, radius_r -126°, 12 finger bones
  flattened per hand; mean finger-joint distance to her mesh 0.0154 →
  0.0062 / 0.0074 m; thumbs forward (+Z) and inside her thumbs; every
  finger joint within 1.2 % of size of her mesh. The thumb's curve reads
  the palm (owner's cue): the tip sits on the palm side of the knuckles
  (in front in the source, below on her) and bends across toward the
  fingers (-0.86 Z on her); both asserted. In every clip the posed
  thumb_03 / index_03 directions equal the author's rig to 0.01 and her
  deformed mesh sits on them (28–250 vertices within 1.5 cm). Playback:
  Blender match < 1.2e-6 m, seams 0.2 mm. Front/back check now skips the
  fingers (palms forward in the source by design). Unit tests: a palm-forward
  curled hand into a flat palm-down mesh at ×0.01/×1/×100 (+90° ±8°, thumb
  forward, fingers flat, index on the thumb side, rest = bind), and a hand
  already right left untouched. The no-flatten mutant fails the unit test;
  the no-thumb-side mutant passes the synthetic fixture but fails the
  harness (her thumbs went backwards).

## Consequences

- Rebinding 806 k vertices as one surface takes ~50 s in a debug test build
  (96 smoothing passes); fine for a one-off CLI step.
- Bodies far from the source's shape class fall back to automatic weights
  outside the reach (reported as `out_of_reach`).
- The muscle rig's helper share on her body is 12.8 % (the author's 7.5 % on
  its own body); the difference is the smoothing spreading helper influence.
