# ADR-0083: Skeleton Edit for beginners: draw bones, draw a spine, move joints

Status: accepted (2027-01-01). Builds on ADR-0074 (viewport gizmo) and the
`bw_core::rig_tools` edits. It does not change any file format.

## Context

The owner: "the way to edit a skeleton is too hard right now." A bone could
only be added from the Rig panel, at a fixed offset from the selected bone,
and then moved with number fields or the gizmo. The gizmo's tail handle
moves one tail and leaves the children behind. Its centre moves a head with
the whole subtree and leaves the parent's tail behind. Root causes:

* there was no way to place a bone by clicking on the model;
* a bone's tail is implicit (its `length` along local +Y), and no *joint*
  object tied a parent's tail to its children's heads, so no edit could move
  "the elbow".

The owner's checklist:

* beginner first, with no Blender knowledge needed;
* a plain left-click places and connects bones, with a preview line;
* clicking an existing joint connects to it;
* placement is centred in the mesh;
* Esc cancels, and instructions show on screen;
* a modifier+drag that does not clash with the camera moves every bone end
  at a joint, branching joints included. It keeps the hierarchy, never joins
  unrelated joints that happen to be close, and highlights the joint and its
  bones;
* it works on imported and fitted skeletons;
* Draw spine turns a stroke and a bone count into a chain.

## Decision

* **Joints in the core** (`rig_tools_joints.rs`). A joint is the set of
  bone ends (`BoneEnd { bone, end: Head | Tail }`) that meet two conditions:
  they coincide within `JOINT_TOLERANCE` (1e-3 of the longer bone), **and**
  they are related through the hierarchy. Related means a parent's tail with
  its children's heads, or siblings sharing a head. An unrelated bone whose
  head lies on the elbow is not a member. The API:
  * `joint_members`;
  * `move_joint` and `move_ends`: tails first, then heads. Each bone keeps
    its other end, children stay attached, and the result is one
    `ToolOutput`;
  * `draw_bone`: a parent, plus optional adoption of a root that starts
    where the new bone ends;
  * `resample_path`: equal-length resampling of a stroke.
* **Studio tools** (`bone_draw.rs`), in the row above the viewport next to
  Select/Move/Rotate/Scale:
  * **Draw bones** (`B`):
    * A click puts a joint centred in the model, using the landmark volume
      snap. A second click finishes the bone, and drawing continues from
      each new tail. A green line previews the bone.
    * Clicking a joint starts from it: from its bone, or from that bone's
      parent for a head. Clicking a joint to end on it connects there
      (adopting a root there) and stops the chain.
    * `Esc` or right-click stops the bone; `Esc` again leaves the tool.
    * With no skeleton, the first bone creates one, in the same undo step.
  * **Draw spine**: press, drag along the model, release. The stroke is
    resampled into N equal connected bones (`spine_01`, `spine_02`, …),
    hung from the joint the stroke starts on. N is set in the toolbar
    (default 5). One undo step.
  * **Alt+drag on a joint**, in any tool: every member end follows the
    pointer in the view plane through the joint. The members are fixed at
    the press, so passing over another joint does not pick it up. The joint
    and its bones are drawn yellow. One drag is one transaction and one undo
    step; `Esc` or right-click rolls it back exactly.
* **The camera is untouched.** A click places and a drag orbits. Right,
  middle or Shift+left drag pans, and the wheel zooms. Alt+drag off a joint
  still orbits. Skeleton Edit comes before the gizmo in the viewport input
  order and turns the gizmo off while a tool is on.
* Instructions show in the viewport's top-left corner while a tool is on.
  The shortcut table and user guide section 8 list the new keys.

## Alternatives rejected

* **Plain drag to move joints.** It would take left-drag away from the orbit
  every user already knows. Alt is free in the viewport: Alt+arrows nudge and
  Alt+drag orbits in weight paint.
* **Joining every end within a distance.** The test skeleton has a root
  "prop" whose head lies exactly on the elbow. A distance-only rule moved it
  with the arm; the hierarchy condition keeps it out.
* **Moving the tail only (the gizmo's tail handle).** It leaves the child
  behind and breaks the joint.

## Tests

* Core (`rig_tools_joints_tests.rs`, 6 tests):
  * membership at an elbow, at a branch and with an unrelated bone on the
    joint;
  * a move keeps parents and the other ends;
  * drawing adopts a root;
  * resampling.
* Studio (`tests_bone_draw.rs`, 7 tests, driven by pointer events):
  * two clicks make a centred bone and drawing continues (one undo step,
    also with the new skeleton);
  * clicking joints connects;
  * Alt+drag on an elbow bends both bones and moves nothing else. The
    unrelated bone stays unparented, and undo restores exactly;
  * a branching chest joint;
  * Esc cancels exactly, and the camera still orbits, pans and zooms, also
    inside the tool;
  * a stroke makes N equal, connected, centred bones;
  * a fitted biped's elbow is corrected and stays joined through a project
    save and reload.
* A mutation that moves only one end of the joint fails 4 of the 7 Studio
  tests.

## Consequences / not yet

* Moving the joints of a skeleton that is already bound changes the rest
  pose but not the inverse bind matrices. The mesh follows its old bind
  until you bind again, and the status bar says so (R-22).
* Joints are picked by projected distance (9 points). Where two joints
  overlap on screen, the one nearer the camera wins; rotate the view to
  reach the one behind.
* Not yet: snapping a moved joint back to the mesh centre (the drag stays in
  the view plane), and symmetric drawing.

## Amendment 1 (2027-01-01, 1.12.2): Draw spine is two clicks, straight from the front

The owner: "give me a straight vertical line: click, then click again like
bone placement, but split that bone into segments. It should curve if
viewed from the side because it stays in line with the model's curves, but
the spine should be straight vertically." The stroke is replaced:

* **Two clicks**, placed like Draw bones: the volume-snapped point or a
  joint under the pointer. A joint clicked first is the spine's parent, and
  the chain starts exactly on it.
* **Straight in view.** The joints are spaced evenly along the line from the
  first click to the second. If that line is within 20° of vertical
  (`SPINE_VERTICAL_SNAP_DEG`), the sideways offset on screen is dropped, so
  the spine is exactly vertical from the front.
* **Curved in depth.** The depth axis is the view direction without its part
  along the spine. At each joint, a ray along that axis finds the nearest
  skin in front of and behind the joint, and the joint goes half-way between.
  A joint where the ray finds no skin keeps the straight line's depth.
  Nearest-on-each-side ignores hair or clothing further out.
* **Preview.** A green polyline with a cross at every joint follows the
  pointer after the first click.
* **Fast enough for a scan.** Casting against all 1.3 M triangles took
  100 ms per preview. The rays are parallel, so the triangles are binned
  once per spine on a 256 × 256 grid across the depth axis (42 ms). A
  preview then takes 1.6 ms, with the same points.

Tests: `two_clicks_draw_a_straight_spine_that_follows_the_body_curve_from_the_side`
runs on a tube bent 15 cm forward, with clicks 6 cm off vertical. It checks:

* the joints lie on one vertical line (within 0.1 mm);
* each joint's depth is within 2 cm of the curve;
* the middle joint is more than 8 cm in front of the straight line between
  the ends;
* there are 4 equal steps, the preview has 5 joints, and the spine is one
  undo step.

`a_slanted_spine_stays_slanted_and_a_spine_can_hang_from_a_joint` covers
the other cases. A mutation that drops the depth centring fails the first
test.

## Amendment 2 (2027-01-01, 1.12.3): the spine follows the back

The owner: "make it so when a spine is drawn it follows the contours of the
back." A real spine is near the back, not in the middle of the torso, and
half-way between front and back is pulled forward by the breasts and belly.

* **Along the back by default.** `SpineDepth` chooses where each joint goes
  between the nearest front skin `f` and back skin `k` on its depth ray:
  `BackAway` (default; the back is away from the viewer), `BackFacing` (the
  viewer looks at the back), or `Centre` (amendment 1's behaviour).
* **A constant inset, not a fraction per joint.** Along the back, a joint
  sits `SPINE_BACK_FRACTION` (0.3) × the median `k − f` over the spine's
  joints in from the back skin, and at most half-way. A per-joint fraction
  would still follow a bulge at the front. A constant distance from the
  back runs parallel to the back.
* **The user says which side is the back.** Automatic facing
  (`bw_autorig::facing`) needs the feet, and the owner draws on partial or
  unconventionally posed models, so the Studio does not guess. The default
  assumes the usual case: drawing from the front.

Tests: `a_spine_along_the_back_ignores_a_bulge_at_the_front_and_can_sit_in_the_centre`
puts a 15 cm bulge on the front of the bent tube:

* along the back, every joint is within 2 cm of the back curve minus the
  inset;
* the control check: `Centre` moves more than 5 cm toward the bulge;
* `BackFacing` mirrors the result.

The amendment-1 test now expects the back inset. Swapping `BackAway` for the
centre fails both tests.

## Amendment 3 (2027-01-01, 1.12.12): the tools leave the modes that take clicks

Owner, 1.12.11: with Pose mode or Weight paint on, Draw bones could be turned
on and said "click the model", but `draw_input` returned early outside the
rest pose, so clicks placed nothing and Alt+drag on a joint did nothing. The
owner deleted two bones to redraw them and then could not place any.

Decision:

* Turning on a Skeleton Edit tool leaves Weight paint, corrective sculpt and
  Pose mode, and the status says which ("Left Pose mode ...").
* Entering Pose mode, Weight paint or corrective sculpt turns the tool off
  (`draw_off`), so the viewport never shows a tool that cannot act.
* If a click still reaches a tool outside the rest pose, the status says to
  leave the mode instead of staying silent.
* `rig_tools::delete_bones` also removes the pose drivers that read a deleted
  bone (ADR-0078/0089), with a note, in the same undo step. Before, deleting
  a thigh left a driver pointing at nothing.

Rejected: drawing bones in Pose mode. The tools edit rest and bind locals; in
Pose mode the viewport shows a pose, so a click would land on the wrong rest
position.

Tests: `draw_bones_leaves_pose_mode_and_weight_paint_and_places_bones` (pointer
events: B from Pose mode and from Weight paint places a bone; entering either
mode turns the tool off) and `delete_cleans_references` (the deleted bone's
driver goes, another stays, undo restores it in place). Five mutations (each
leave, each turn-off, the driver filter) each fail a test. On the owner's v6
file, Draw bones now places a bone from Pose mode and from Weight paint.

### Amendment 3, part 2: the viewport refreshes its skinning after every edit

Owner, same session: "if I delete your bones it deforms the model
drastically". The document was right (deleting the soft-tissue bones moved no
vertex by more than 2e-7 m, at rest or in a clip). The viewport was wrong:
`SceneView` kept per-mesh `SkinCache`s holding bone indices and weights, and
rebuilt them only when a document was opened or the mesh count changed.
`RemoveBone` renumbers every later bone, so the viewport skinned vertices to
the wrong bones (or dropped them): 12.7 cm off on the owner's model after
deleting `glute_l`/`glute_r`, 2.2 m in the test.

Decision: `Studio::evaluate` calls `SceneView::refresh_skins` whenever the
history revision changed (every edit, undo and redo). It rebuilds the caches
only, which costs milliseconds at 65k vertices. Rejected: detecting staleness
from the bone count, because binds and weight edits keep the count but change
the weights.

Test: `deleting_a_bone_redraws_the_mesh_with_the_new_bone_numbers` (opened
document, Delete key, undo; the viewport matches a fresh deform within 1e-5 m).
Removing the call or emptying `refresh_skins` fails it.
