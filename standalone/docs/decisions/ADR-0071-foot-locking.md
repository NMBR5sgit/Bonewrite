# ADR-0071: Foot locking after retargeting

Status: ACCEPTED (2026-12-26). Closes the "no foot-contact solve" gap that ADR-0055 left open (`RETARGET_NO_CONTACT_SOLVE`). Adds `bw_rig_engine::foot_lock` (`lock_contacts`, `FootLockOptions`, `FootLockReport`), the retarget option `foot_lock` (JSON, so the CLI `--retarget-options` and the MCP `retarget` tool accept it), the Studio's **Retarget → Foot locking** section and the public two-bone solve `bw_rig_engine::solve_two_bone`.

## Context

- A retarget moves rotations as world-space deltas from the rest pose (ADR-0055), and the root by the hip-height ratio. When the target's legs are proportioned unlike the source's, the stance foot no longer stays on its spot. It slides, often by several centimetres per step.
- The rig engine already has an analytic two-bone IK (`ConstraintKind::TwoBoneIk`, `constraints.rs`). A second solver would drift from it.
- Retarget output channels all share the same key times, are linear and hold f32 values. Every exporter carries ordinary keys. Not every exporter carries constraints.
- Existing retarget output is pinned by golden hashes. Turning the feature off must leave it bit-identical.

## Decision

**Where.** `lock_contacts(scene, skeleton, clip, opts)` is a post-process on a baked clip. `retarget_clip` calls it last, when `RetargetOptions::foot_lock.enabled` is set, then re-keys the IK controls that follow the chains (`RETARGET_IK_TARGETS_FOLLOW`) at the keys that changed.

**Default off.** With locking off the code path is never entered, the clip and report are unchanged, and the goldens prove it: `retarget_output_without_foot_lock_is_unchanged` (engine) and `bvh_retarget_without_foot_lock_matches_the_recorded_output` (CLI). The hashes are asserted on x86_64 Windows, because other C runtimes may differ in the last bit of `sin`/`acos`. Locking changes motion the user may have tuned by hand, so it is opt-in.

**Samples.** The union of the clip's key times. That is every retarget output key, so nothing is resampled and the result is deterministic.

**Chain.** An effector (`left_foot`, `right_foot`, `left_hand`, `right_hand`) is the bone with that humanoid name:
- First an explicit `standard_map["humanoid"]` name, else a known naming-convention alias (`foot.L`, `LeftFoot`, `mixamorig:LeftFoot`, ...).
- *Lower* is its nearest ancestor named `*LowerLeg`/`*LowerArm`, else its parent. *Upper* is found the same way from *lower*.
- The effector point is the end bone's head (the ankle). `reach` = |hip→knee| + |knee→ankle| at rest.
- A missing chain is reported (`RETARGET_FOOT_LOCK_SKIPPED`), never guessed.

**Ground.** By default, the lowest deforming rest joint: the same ground the retarget scales the root against. After **Place on grid** (ADR-0067) that is y = 0. It can be given (`ground`, world Y in scene units). Height is measured above `ground + clearance`, where clearance is the ankle's rest height above the lowest rest joint, or 0 for a hand.

**Detection.** Thresholds are multiples of `reach`, so one set of defaults suits any size and unit:

| Option | Default | Meaning |
| --- | --- | --- |
| `height` | 0.05 | Enter a contact at height ≤ 0.05 × reach (4 cm for a 0.85 m leg). |
| `speed` | 0.5 | ... and horizontal speed ≤ 0.5 × reach per second (0.43 m/s). A walking swing foot moves at 2 to 4 m/s; a sliding stance foot at a few cm/s to a few dm/s. |
| `release` | 2.0 | Hysteresis: a contact ends once the height **or** the speed exceeds release × its threshold. |
| `min_contact` | 0.1 s | Shorter contacts, from first key to last, are dropped (flicker). |
| `blend_frames` | 3 | Keys blended before and after each contact (0 to 60). |
| `effectors` | both feet | Hands are opt-in (for crawls and hand plants). |

Speed is a central difference over the key times, one-sided at the ends.

**Lock point: the interval mean.** Each contact pins the point to the mean of its positions over the contact. I chose this over the touchdown position:
- The correction is centred, so the largest one is about half of what pinning the touchdown needs.
- The leg is out of reach less often.
- The blends in and out are the same size.
A touchdown lock would put the whole slide into the lift-off blend.

**Solve.** For each locked or blended key:
- Target = lerp(motion point, lock, w). w = 1 inside the contact. For d = 1..B keys outside it, w = smoothstep(1 − d/(B+1)). Overlapping blends take the larger weight; on a tie the earlier contact wins.
- The chain is solved by `solve_two_bone`, the same code as the `two_bone_ik` constraint. Its end is now a local offset in the lower bone (the ankle's head), not `[0, len, 0]`; the constraint still passes `[0, len, 0]`, so it is bit-identical.
- Pole: the animated knee plus the knee's offset from the hip–ankle line, scaled to the leg's length. The knee therefore stays in the motion's bend plane. When the offset is degenerate (a straight leg) no pole is used.
- The end bone keeps its animated world rotation, so a flat foot stays flat.

**Bake.** Only keys with w > 0 are overwritten. Every other key is bit-identical.
- A chain bone without a rotation channel gets a linear one.
- A channel that is not linear on the clip's key times is re-keyed linearly and reported (`RETARGET_FOOT_LOCK_REKEYED`).
- Quaternion signs are made continuous.

**Out of reach.** When the lock is further from the hip than the leg is long, the leg points at it and the key is counted as clamped (`RETARGET_FOOT_LOCK_CLAMPED`). The pelvis is **not** lowered.

**Report.** `RETARGET_FOOT_LOCKED` (converted) gives, per effector:
- the end bone;
- contacts, locked keys and blended keys;
- the largest correction;
- sliding in contact before → after (the largest travel from each contact's first key).

The fidelity report also has `RETARGET_FOOT_LOCK_SKIPPED` and `RETARGET_FOOT_LOCK_FAILED` (warnings) and `RETARGET_FOOT_LOCK_CLAMPED` (approximated). `RETARGET_NO_CONTACT_SOLVE` stays, saying which part is solved. The result JSON has `foot_lock` (null when off) with the same numbers. Invalid settings are `RETARGET_OPTION_INVALID`.

## Consequences

- Synthetic walk (60 fps, 0.84 m legs, 5 cm stance slide; `foot_lock_tests.rs`): stance drift falls from 6.8 cm to under 1e-7 m (asserted ≤ 1e-4 m). Keys beyond the blends are bit-identical. The knee stays in the leg's plane and bends forward.
- BVH fixture (`crates/cli/tests/retarget.rs`), right foot:
  - Onto a 90 % humanoid: 10.6 cm → 0.55 cm.
  - Onto a mirrored A-pose rig: 12.4 cm → 1.96 cm.
  - The fixture's stance leg is almost straight, so 6 keys are out of reach and reported clamped. The left stance straddles the clip's loop seam, is 2 keys (< `min_contact`) and is not locked.
- **Not done:**
  - Lowering the pelvis when a leg cannot reach (clamped keys are reported instead).
  - Contacts across a loop seam (the clip is not treated as cyclic).
  - Toe/heel pivots and ground shapes other than a horizontal plane.
  - Locking non-retargeted clips from the UI (`lock_contacts` itself works on any clip).
