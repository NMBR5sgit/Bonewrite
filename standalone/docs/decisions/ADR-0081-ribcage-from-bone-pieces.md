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

### Amendment 1 (2026-12-31, 1.11.6): rib chains, frames kept, skin through the carrier

The owner: the ribcage "looks nothing like one, looks like they just point
upwards". Two causes, plus a glTF bug that surfaced with the fix:

6. **A rib is a chain of `RIB_SEGMENTS` = 3 bones** (`rib_NN_s`,
   `rib_NN_mid_s`, `rib_NN_end_s`), split by the angle around the spine
   (0 = straight back, pi = front). Joints sit at the centroid of the rib
   vertices at each split angle, so every segment lies along its part of the
   curve. A single spine-to-tip bone cut through the chest. Each rib vertex is
   rigid on its segment, and the cartilage goes on the end segment. Per rib,
   the report keeps one entry (head at the spine, tail at the tip) and lists
   the segments. `is_ribcage_bone` accepts the `_mid_`/`_end_` names.
7. **The transplant's `align_bone_axes` leaves ribcage bones alone.** A rib
   segment is a leaf, and "parent -> bone" aimed it up the spine. The sternum
   was aimed at a girdle. Her ribs' +Y now matches the source exactly
   (rib_04_l (0.96 -0.25 -0.08) -> mid (0.16 -0.48 0.86) -> end
   (-0.53 -0.36 0.77); sternum (0 -0.92 0.39)).
8. **Rebind rule 4 is replaced.** Ribcage bones take part in the heat solve
   with 16 influences. Their weight then goes to their carrier (the nearest
   non-ribcage ancestor), and the result is limited to 4 and normalized. The
   skin over the ribs still belongs to the spine, but the heat solve sees the
   ribs' geometry. Upper-body ownership of the spine went from 17 % to 46 %
   (the source has 53 %). The clavicle's went from 27 % to 7.7 %.
9. **Helper share fades with distance off the author's surface.** The
   author's muscle-helper weight is kept in full up to 0.01·size and fades to
   none at 0.03·size (linear; `HELPER_FULL_WITHIN` / `HELPER_NONE_PAST`;
   distance from `TriBvh::closest` on the source mesh). Her skin, fat and
   breasts stand 2-6 % of her height off the muscle surfaces, and there they
   took 40-58 % helper weight against the author's 13 %.
10. **glTF bone records name their node.** `extras.bonewrite.rig.bones`
    (tags, side, partner, humanoid map, limits) was written with the host's
    bone index and applied by index on import. The importer numbers bones in
    its own order, so any rig with inserted bones had its records on the wrong
    bones: the ribcage file's `ribcage` tags landed on the arm and
    shoulder-blade bones, and these were then skipped by rule 7 and
    skinned as riders by rule 8. Records now carry `gltf_node` + `name` (the
    symmetry partner too) and resolve like constraint references. Older
    records still import correctly, through the writer's contiguous bone
    layout.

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
* After amendment 1: with her arms up (jumping_jack t=0.58) the chest no
  longer lifts to her chin, and the bust and neckline keep their shape. The
  arms are 100 % forearm-led past the elbow. Studio playback matches Blender
  to 1.6e-6 m, and seam gaps are <= 0.2 mm (both sources). Still open: her
  side-torso skin shears at the armpits with the arms raised, and the
  shoulders stay broad with the arms down (R-19).

## Amendment 2 (1.11.7): the girdle hangs from the sternum, unturned

Problem: with her arms at her sides (side_bend t=0) her shoulders came out
wide and boxy. Measured in Blender: her shoulder joint moved from 0.116 to
0.142 of her height off the midline (0.117 to 0.154 on the right). On the
source's own body it stays at 0.090. Skin weights were not the cause. Conform
caused it in two ways:
* The collarbone chain (sternum -> girdle -> upper arm) was filled from an
  anchor further up the spine. Because the sternum is a fork and was skipped,
  the chain's map swung the collarbones' inner end 9 cm off her sternum, and
  the girdle came out about 20 % long.
* The chain was filled with a turn (`quat_from_to`) to reach her T-pose
  shoulder. The clips key the girdle's rotation absolutely in the source's
  rest frame, so every frame turned it back. With her longer girdle that
  swung the shoulder joint out and up whenever the arms came down.

Decision (`conform_to_points`):
* A fork on a limb chain is placed where its parent's fill map carries it
  (rigid on its parent) and anchors the chain.
* A chain that ends at a limb root (upper arm, upper leg) is moved and scaled,
  never turned. Those bones keep the source's frame and are not re-aimed. The
  limb root's own offset takes up the difference.

Both rules are size-relative: test
`conform_hangs_the_girdles_from_the_sternum_unturned_at_any_size` checks
sizes 0.5, 1 and 2. It checks the girdle frame against the source, the
girdle's inner end against the sternum offset, and the upper arm on the guide.

Result on her body: arms down, the shoulder joint sits at 0.112 of her height
against 0.116 at rest (before the fix it moved out to 0.142). The band's p99
width is 0.102 against 0.118 at rest. Arms up (jumping_jack t=0.58), the
armpit shear is much smaller. Still open (R-19): a small skin crease at the
armpit with the arms raised, and the belly creasing in jumping_jack, which
predates this change.

## Amendment 3 (1.11.8): the belly stays with the trunk

Problem: seen from the side during jumping jacks (t=0.58), her belly front
rippled. The original rig keeps a smooth belly in the same pose. Weight
profile down her front midline (Blender, fractions of her height): from 0.50
to 0.58 her belly was weighted to `thigh_l` (up to 0.60) and `thigh_r` (up to
0.28), with no `pelvis`. The author gives it to the pelvis (0.86-0.97),
blending into spine_03/04/05, and puts no thigh weight above 0.48. On her
dense mesh (about 2 mm edges), the legs spreading turned vertex-to-vertex
differences in thigh weight into visible ridges.

Causes and decisions:
* **Hips not mirrored.** `centre_limb_joints` moved her left hip 4.7 cm and
  her right 1.0 cm (the hip is placed indirectly, from the thigh tube's
  offset). Her left hip joint ended up 3.8 cm forward of her right and 1.3 cm
  lower, so the left thigh took more of her belly. New `mirror_limb_roots`:
  when the middle joints (knees, elbows) mirror each other within
  `MIRROR_POSE_TOLERANCE` = 0.15 of the limb length, the roots (hips,
  shoulders) get the same height, the same depth and the same distance from
  the pair's midline. Tests: `mirror_limb_roots_evens_out_the_hips_at_any_size`
  (sizes 0.5, 1, 2) and `mirror_limb_roots_leaves_an_unmirrored_pose_alone`.
* **Heat diffusion's nearest bone.** When choosing a vertex's heat source,
  the distance to a bone grows by how far the vertex lies behind that bone's
  head, if the bone's parent is also a candidate. The true distance still sets
  the heat strength. This is general: skin above a joint goes to the bone
  above it. Tests: `heat_gives_skin_behind_a_bones_head_to_its_parent_at_any_size`
  (it fails with the rule removed: pelvis 0.40 against 0.56) and
  `behind_head_is_the_distance_past_the_head_plane`. On her mesh this alone
  did not move the groin line: the author gives the pelvis skin slightly
  below the hip joint, along the groin crease.
* **The author decides where each limb's skin ends** (`trim_limbs_to_author`,
  `limb_pairs`). The trust is the same as the helpers' fade (`helper_fade`):
  full within 0.01 of her size off the author's surface, none past 0.03. If
  heat gives a limb pair (both legs, or both arms from the upper arm down)
  more weight than the author does, the excess goes to the trunk bones the
  author weights there (otherwise to heat's own trunk bones). It never adds
  limb weight, and the split inside the trunk and inside each limb stays the
  heat's. It works on the pair, not on each limb, because at her inner thighs
  the author's closest point can lie on the other leg. Tests:
  `trim_limbs_hands_the_belly_from_the_thighs_to_the_authors_trunk`,
  `trim_limbs_never_adds_limb_weight_and_judges_the_pair` and
  `limb_pairs_split_legs_arms_and_trunk`.

Rejected: blending all the main-bone weights toward the author. It fixed the
belly, but the author's scapula weight then swung her lower side-back when
the arms went up (crease mean at the worst 2000 vertices, 0.62-0.70 of her
height: 0.00036 to 0.00074), and 21 vertices past the elbow stopped being
forearm-led.

Result (crease p95 as a fraction of her height, jumping_jack t=0.58):
belly 0.56-0.62 went from 0.00065 to 0.00022, and 0.50-0.56 from 0.00053
to 0.00039. The side-back stays at 1.11.7's value (0.00034). Arms past the
elbow are 100 % forearm-led. The arms-down shoulders are unchanged (joint
0.112 / 0.121 of her height). In renders her belly is smooth from the front,
the side and the back.

## Male skeleton: additions to carry over

The female file now has 12 ribs per side and a sternum. The male file needs:
* the same `--add-ribcage` step (it needs rib pieces in a `bone*` material and
  spine-weighted rib meshes; check the male source has them);
* the sternum-hung girdles (follows from the step);
* the same naming (`rib_NN_[mid_|end_]l/_r`, `sternum`) so the rebind rule applies;
* a check for what the female file has that the male one lacks (breast/jiggle
  helpers are female-only; toes, jaw and eyes to be compared when the male
  file is added).

## Consequences

* Skeleton files under `H:\Temp\bw_rar\skeletons\female\` (original copy,
  ribcage file, NOTICE) are the working base; the owner's originals stay
  untouched.
* The harness takes its source from `BW_MUSCLE_SRC` (defaulting to the
  original), so both skeletons stay under test.
