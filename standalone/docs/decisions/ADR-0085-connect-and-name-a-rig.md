# ADR-0085: Connecting and naming a hand-made rig

Status: accepted (2027-01-01, 1.12.5)

## Context

The owner rigged a model by hand in Studio. Retargeting a Mixamo walk onto
it matched 3 of 84 bones. The rig had 7 separate root bones (spine, two
legs, two collarbones, two head bones), all named `bone`, `bone_NN` or
`spine_01_NN`, and no bone carried a humanoid name. Studio could show a
bone's parent but not change it, and had no way to say which body part a
bone is. So the owner could not fix the rig without editing files. The
owner chose both: tools to fix such rigs, and their rig fixed on a copy.

## Decision

* **Parent in the Inspector.** The bone Inspector's Parent row is a list:
  `(root)` and every bone of the skeleton that is not the bone itself or
  below it. Picking one runs `Document::set_bone_parent`, which is
  `Cmd::ReparentBone { keep_world: true }` in one undo step. Nothing moves:
  the world rest stays, the bones are reordered parents first, and skin
  influences and inverse bind matrices follow the new order. A loop, a bone
  of another skeleton, or the bone itself is refused with a message.
* **Set parent tool in Skeleton Edit.** A toolbar button next to Draw bones
  and Draw spine. Click a bone (it is selected and drawn yellow), then the
  bone it should hang from (a preview line goes from the child's head to the
  hovered parent's tail). Each connection is one undo step. After a refused
  connection the bone stays chosen. Clicking it again, right-click or Esc
  lets go, and a second Esc leaves the tool. Picking uses
  `SceneView::pick_bone` within `BONE_PICK_PX` (8 points). The viewport
  shows instructions. Making a bone a root is done in the Inspector.
* **Humanoid in the Inspector.** A list of `(none)` plus the 55 VRM 1.0
  humanoid names (`bw_rig_engine::humanoid_map::VRM_HUMANOID_BONES`, body
  first, then fingers). It writes `standard_map["humanoid"]` through
  `Document::set_humanoid`. A name is on at most one bone per skeleton:
  picking a name that is on another bone (the list shows "now on ...")
  takes it off that bone in the same undo step. Names outside the VRM list
  are refused. Retarget's `humanoid` rule and VRM export read the same key,
  so naming is enough for both.

## Consequences

* A rig with arbitrary bone names retargets once its main bones carry
  humanoid names. This is tested: a rig renamed to `bone_NN` maps 0-3
  bones, and after naming by hand it maps as many as with its real names.
* The owner's copy (`blondie_connected.bonewrite`, original untouched) was
  connected to one root and given VRM names and humanoid names for 20 body
  bones. The Catwalk walk then maps 20 bones instead of 3. Fingers hang
  straight off the forearms with no hand bone, so the Mixamo hand and finger
  motion has nowhere to go until hand bones are added.
* Check retarget on that copy still lists chain-length differences (her
  26-bone spine is many short bones; the head bone is long) and foot
  sliding that foot lock and in-place do not remove. The score
  (1 - 0.15 per issue) is 0. This is not fixed here; it is follow-up work.