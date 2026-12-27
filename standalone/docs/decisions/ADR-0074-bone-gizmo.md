# ADR-0074: Viewport transform gizmo for bones

Status: ACCEPTED (2026-12-27). Adds `gizmo_math` (pure maths) and `gizmo_mode` (Studio glue) to `bw_app_ui`, the Settings `gizmo_snap_distance`, `gizmo_snap_degrees` and `gizmo_snap_scale`, the shortcuts `Q`/`W`/`E`/`R` and `Alt`+arrows, and `BoneSegment::parent_world`. No new crate, no file format change. Builds on ADR-0033 (dock), ADR-0037 (palettes, high contrast) and ADR-0052 (one shortcut table).

## Context

- Bones could only be placed with the Rig tools and the number fields (Inspector, Head and Tail). Dragging a bone in the viewport was the most asked-for missing tool.
- What we already had and reuse: `Document::set_rest` (the command behind the Inspector fields, with linked mirror and radial following), `rig_tools::move_tail` (the Rig panel's Tail fields), `PoseMode::set_local` (pose mode), the history transaction (`begin_edit`, `end_edit`, `History::rollback`), the always-on-top overlay line pass of `bw_render`, the camera `project` and `ray`, and the shortcut table.

## Decision

### Maths: `gizmo_math` (pure, `f64`, deterministic)

No egui, GPU or document in it, so the tests check exact results.

- **Frame**: a point and three orthonormal axes. `World` is the world axes, `Local` the bone's own axes, `Parent` the parent's, each with scale and shear removed.
- **Picking** takes a projection closure and works in screen points: the centre (9 pt), then the nearest axis or ring within 7 pt, then a plane square. A ring is the polyline of its circle. A pick is never decided by colour.
- **Drag**: `Drag::begin` fixes the anchor (parameter on the axis line, point on the plane, vector on the ring, or distance from the centre) from the pointer ray, and `Drag::update` turns each later ray into an `Op` in world space: a translation, a rotation (axis, angle, accumulated over frames so it can pass 180°) or scale factors along the frame axes. Rays parallel to the handle give no operation and the last one stays.
- **Snapping** (Ctrl) rounds the translation along the handle's axes, the angle and the scale factor to the steps. Plane and centre moves snap on their two axes.
- **Bone transform**: `apply_to_local(op, frame, start, parent)` gives the new local transform `L' = P⁻¹·D·P·L` (P: the parent's world matrix, D: the operation about the pivot), split into translation, rotation and scale with `bw_math::Trs::from_mat4`. A move is exact under any parent, rotated or not. A rotation or scale is exact when the parent is uniformly scaled or the axes line up with its scale axes. Otherwise the operation is a shear, which a translate-rotate-scale cannot hold: the nearest transform is used and the status line says so (the fit error is returned).
- **Keyboard nudge** is the same `Op`: one step of the mode along a frame axis.

### Studio: `gizmo_mode`

- **Handles** drawn in the overlay at a constant 100 points on screen: translate has axis arrows, three plane squares and a centre diamond (move in the view plane); rotate has three axis rings (radius 0.8) and a view ring (1.0); scale has axis lines ending in cubes and a centre cube (uniform). Hover and grab use the highlight colour. Overlay lines are one pixel wide, so a line is drawn five times at sub-point offsets when it is lit, and always in the High contrast theme.
- **Not colour alone** (spec §13): the axes also differ in shape and name. Each axis ends in an X, Y or Z letter made of three different stroke patterns, translate and scale handles differ in shape, and hover is a colour plus heavier lines. The colour-blind palette setting switches the axes to the Okabe-Ito vermillion, yellow and blue and the hover to white.
- **Spaces and pivot**: Local, Parent or World (default World), and the pivot is the active bone's head or the mean head of the selection. With several bones selected, bones that have a selected ancestor are skipped (they follow it), and the others get the same world operation about the pivot. Local and Parent use the active bone's axes for all.
- **Rest mode** edits through `Document::set_rest`, exactly as the Inspector fields do, so mirror and radial partners follow the same way and a gizmo edit equals a typed one (a test compares them). Children follow, because rest transforms are local.
- **Tail handle** (rest mode, one bone selected, Move): a diamond at the bone's tail that moves the tail in the view plane through `rig_tools::move_tail`, the Rig panel's Tail command. The head stays and the children stay where they are.
- **Pose mode** edits `PoseMode::set_local`. The pose is transient and not part of undo, as before. There is no auto-key in Bonewrite, so no key is made. While a test motion or a clip plays, the gizmo is off.
- **Undo**: a drag opens one history transaction on the press, applies absolute transforms from the start snapshot on every frame, and commits on the release. A press that does not move 3 points is a click and changes nothing. Esc or a right-click rolls the transaction back (`History::rollback`), which restores the scene exactly, and ignores the pointer until the button is up. In pose mode Esc puts the start transforms back. `settle_edit` leaves a gizmo transaction alone.
- **Priority**: the gizmo is picked before bones and meshes, and a click on a handle selects nothing behind it. It yields to weight painting, landmark placing (Workflows and Fit skeleton) and pose-mode motion playback. A drag on a handle never orbits the camera.
- **Live preview and readout**: every frame moves the bones (the scene re-evaluates through the history revision, or the pose revision), and the status bar shows the numbers (`Move X +0.2500 Y +0.0000 Z +0.0000 (World, length 0.2500)`, `Rotate +45.00° about Z ring (Local)`, `Scale X ×1.200 …`).
- **Toolbar** above the viewport: Select (Q), Move (W), Rotate (E), Scale (R), the space and the pivot. Default: Move.

### Keyboard alternative

`Alt`+arrow keys nudge the selected bones along the gizmo's X (Left/Right) and Y (Down/Up) axes, and `Alt`+`PageDown`/`PageUp` along Z. A nudge is one step of the current mode: the snap distance, the snap angle, or the snap scale. With `Shift` the step is a tenth. Each key press is one undo step. They act when no widget has focus, like the other viewport keys. The plain arrows still orbit. The steps are set in **Settings → Gizmo snap**.

## Consequences

- `BoneSegment` gained `parent_world`. It is the posed parent for bones with a visible or hidden parent, and the skeleton's node for roots.
- The overlay pass has no depth test, so the gizmo is always on top, as the bones are.
- Not done: typing a number during a drag (the Inspector fields do it), a trackball ring, snap to the grid (no grid snapping exists) and auto-key.
- Tests: `tests_gizmo_math` (maths, every space, rotated and non-uniformly scaled parents), `tests_gizmo` (headless pointer press, move and release on handles, one undo step, Esc and right-click restore the scene exactly, pose mode, multi-select, tail, nudges, landmark placing, priority over picking, toolbar labels), `tests_gizmo_gpu` (pixels of the arrows, the hover colour, the colour-blind palette and the heavier high-contrast lines).
