# ADR-0073: Fit a skeleton to another model, and save a rig as a template

Status: ACCEPTED (2026-12-26). Adds `bw_autorig::fit_skeleton` (`fit_skeleton`, `fit_after`, `default_landmarks`, `joint_positions`, `estimate_forward`), `bw_templates::save_template` (with `template_id`, `write_template`, `USER_TEMPLATE_DIR`), `.bwskel` file version 1.2 (optional `source_bounds`), the Studio actions **File > Load skeleton and fit to model…**, **Edit > Fit skeleton to model…** and **Rig > Save as template…**, a user templates folder (`<user data>/templates`) in Workflows > Templates, and the CLI flags `--fit-skeleton`, `--fit-options` and `--save-template`. Builds on ADR-0021 (templates), ADR-0024 (volume snap), ADR-0067 (grounding; one edit = one core function returning a `Cmd` and a report) and ADR-0069 (batch steps).

## Context

- A `.bwskel` file (Save skeleton / Load skeleton) puts a skeleton back exactly where it was saved. On a model of another size or proportion it lands wrong, and the user has to move every joint by hand.
- Templates (ADR-0021) fit to a new model through landmarks, but only built-in or plugin templates existed. A rig the user built could not become one.
- What we already had and reuse: the template fitter's inverse-distance weighting (`bw_templates::Fit`), the volume snap (`bw_autorig::raycast::volume_snap`), symmetry detection (`bw_autorig::symmetry`), automatic weights (`bw_autorig::weights::propose_weights`), placement bounds and grounding (`bw_core::placement`), and the template loader and generator. No second fitter, IK or weights path is added.

## Decision

### Fit (`bw_autorig::fit_skeleton`)

`fit_skeleton(scene, skeleton, source_bounds, &FitOptions, &Limits) -> Fitted { cmd, report }` is pure and deterministic. `cmd` is one `Cmd::Batch` labelled "Fit skeleton to model", so the fit is one undo step. `fit_after(scene, prefix, …)` runs a load command (`bw_project::load_skeleton`) on a scratch copy and returns `Batch[prefix, fit]`, so load + fit (+ bind) is still one undo step.

Only joint positions, bone orientations and lengths, and distance-valued data change. Names, hierarchy, constraint types and owners, attributes, selection sets, roles, sides, tags and extensions (provenance) are kept. Fitting a skeleton that has meshes skinned to it is refused: moving joints under a skin would deform the mesh. Studio fits a copy in that case.

**Stage 1: align and scale (always).**

- Source box, first found:
  1. the `source_bounds` stored in the file;
  2. the meshes skinned to the skeleton;
  3. the bone extent. Older files take this path, and the report says so in `assumptions`.
- Target box: the chosen meshes. The default is every visible mesh with triangles that is not skinned.
- Map: `p -> base(target) + s * (R(p - c) + c - base(source))`, where `base` is (centre x, min y, centre z). This grounds and centres the same way as Place on grid (ADR-0067).
- `s` is uniform by default: target extent / source extent on the source's dominant axis. Per-axis scale is an option.
- `R` is a turn about +Y. It applies only when `forward` is given. The source forward is estimated from the feet (toes ahead of ankles), else -Z, and the assumption is reported. Without `forward`, the target is assumed to face the same way: no turn.
- A uniformly scaled and moved copy of the source mesh is therefore recovered exactly.

**Stage 2: landmarks (when given).**

- Landmarks are named joints: `bone` is its head, `bone#tail` its tail. Each is put exactly where the user says.
- `default_landmarks` offers the usual set: roots, chain ends, mirror pairs, and joints with humanoid names or roles.
- On a mirror-symmetric target (symmetry confidence ≥ 0.5), a landmark's mirror partner is placed as its mirror image unless it was placed itself (`mirror`, default on).
- Every other joint follows the landmark displacements through the template fitter's inverse-distance weighting. The fitter is driven by a synthetic template that has the landmarks only.
- Afterwards:
  - chains that were straight become straight again with their original length ratios;
  - unplaced mirror pairs are made mirror images;
  - centre joints that were on the plane are put back on it;
  - joints that coincided keep coinciding (an IK control on the wrist it drives);
  - non-deform leaf bones keep their offset.

**Volume.** With `snap_to_volume` (default on), deforming non-root joints that are not landmarks and end up outside the target are moved in:

- "Inside" means rays along the 6 axes and the 8 diagonals all hit the target. Ray parity fails on overlapping shells and on models made of parts.
- A joint that is outside goes to the nearest wall along an axis, then into the cross-section centre (the ADR-0024 volume snap).
- Moved joints are listed in `projected`; joints still outside are listed in `outside`.

**Orientation.** Each bone's new rest rotation is `from_to(turned old direction, new direction) · turn · old rotation`, and the old scale is kept. Bone-local axes and roll stay consistent, so retargeted motion plays on the fitted rig. Length is |new vector| / scale. The bind pose is the new rest pose.

**Data that scales.**

- Scaled by the mean scale factor: envelope radii, Distance ranges and Slider limits.
- Point targets move with their owner: IK targets relative to the owner's tail, poles and aim points relative to its head.
- Mapped with the fit: path points, rigid-joint pivots and radial-array centres.
- ChildOf offsets are kept and get a warning.
- Display size is relative to bone length, so it follows the length.

**Bind (option, default off).** `propose_weights` runs for each target mesh and its command is appended to the same batch. **One undo step, not two:** the user asked for one action ("fit and bind"), and Undo must not leave a half-done rig behind. Weights can be redone later with the weights tools without undoing the fit.

**Report (`FitReport`):**

- what was fitted: skeleton, targets, scale and scale mode, turn in degrees, source and target boxes and where the source box came from;
- landmarks: those used, those mirrored, and the largest landmark error;
- joints: chains straightened, joints projected into the mesh, joints still outside;
- symmetry: whether the target is symmetric, its plane and confidence, and symmetry violations (mirror pairs or centre joints more than 1% of the target size off);
- data scaled, meshes bound, assumptions;
- warnings: a target whose proportions differ by more than 1.5× on an axis ("very different target"), a scale far from 1, bones whose frames needed shear.

### `.bwskel` 1.2

`source_bounds: { min, max }` is optional. It is the skeleton-space box of the bind-pose vertices of every mesh skinned to the skeleton, written by Save skeleton. With no skinned mesh it is absent and the save report says `SKELETON_NO_SOURCE_MESH`. `SKELETON_FILE_VERSION` is `"1.2"`. The field is optional: 1.1 files load unchanged, and 1.1 builds load a 1.2 file, reporting `source_bounds` as an unknown field from a newer minor version (the major version is unchanged). Facing is not stored; it is estimated when needed (superseded: 1.3 stores it, see the amendment).

### Save as template (`bw_templates::save_template`)

`save_template(scene, skeleton, id, name, landmarks) -> SavedTemplate { template, text, max_joint_error, notes }` writes an ADR-0021 template (`bonewrite.template/1`) that generates the same skeleton at the same size:

- `reference_size` is the skeleton's height, so the default `size` reproduces it. Positions are in skeleton space.
- **Modules:**
  - one module per connected chain;
  - a chain continues only into a connected first child with the same side, role, deform flag, tags, display and template provenance;
  - a module is attached to its parent with `module@N`, and a connected child chain starts at offset 0;
  - module ids come from the generator's `bonewrite:template` provenance when present, else from the bone name;
  - kinds come from that provenance, else from the first tag, else from the role.
- **Naming:**
  - the side-suffix convention is the one most sided bones follow;
  - segment names are the names without the suffix, with the pattern `{seg}`;
  - a sided chain whose names lack the suffix is saved without a side, and a note says so.
- **Landmarks:**
  - the chosen joints become landmark path points;
  - names are sanitised to `[A-Za-z0-9_.-]`, and `#tail` becomes `_tail`;
  - exact mirror pairs about X = 0 share one declaration with `mirror`;
  - all other joints are free points, which follow the landmarks by inverse-distance weighting when the template is generated.
- **IK:**
  - two-bone, FABRIK and CCD IK aimed at a non-deform control bone at the chain tip become an `ik` spec, and the control bone is recreated by the generator;
  - point targets become `target = "point"`;
  - poles become offsets.
- **Other constraints:** limit rotation, hinge, ball, slider, fixed and point aim become module constraints (a point aim adds a landmark).
- **Never dropped silently.** Everything a template cannot carry is listed in `notes`:
  - other constraints, disabled flags and IK influence;
  - joint limits, envelopes, custom shapes, hidden flags and other extension data;
  - symmetry partner links that do not come back;
  - selection sets (the template makes one per module);
  - exact rolls (the generator uses minimal twist).
- **Checked on save.** The text is validated with `Template::parse` and regenerated with `Target::NewSkeleton`. `max_joint_error` is the largest distance between a joint and the same joint regenerated.

User templates live in `<user data>/templates/<id>.toml` (`USER_TEMPLATE_DIR`). Studio loads them into Workflows > Templates with the built-in and plugin templates through the same `load_dir` loader. A user template cannot replace a built-in id; such a file is reported as a load error.

### Surfaces

- **Studio:**
  - **File > Load skeleton and fit to model…** and **Edit > Fit skeleton to model…** (next to Merge skeletons) open one dialog: target meshes, Uniform / Per axis, Keep joints inside the mesh, Mirror landmarks, Bind with automatic weights, and the landmark list. Each landmark is automatic until the user presses **Place** and clicks the model; the point is volume-snapped like template landmarks. **Apply** makes one undo step; the report goes to the status line and the notes.
  - A bound in-scene skeleton is copied (save + load) and the copy is fitted.
  - **Rig > Save as template…** asks for the id, name and landmark joints, writes the file, reloads the library and puts the notes in the notes area.
- **CLI:**
  - `--fit-skeleton <file.bwskel>` runs after `--merge-skeletons`/`--place-on-grid` and before automation. It runs per input in a batch.
  - `--fit-options <json>` takes `meshes` (names or ids), `scale`, `landmarks` (`{"joint":[x,y,z]}`, world), `forward`, `snap_to_volume`, `mirror` and `bind`. It is checked at parse time (exit 2).
  - `--save-template <id|file.toml>` runs after all other steps. It saves the fitted skeleton with its landmarks (or the defaults), else the first skeleton. It is not available in a batch (one output).
  - Failures exit 10. The JSON report gains `fit_skeleton` and `save_template`.
- No MCP tool in this slice.

## Consequences

- One skeleton can be reused across models of any size without hand edits. With landmarks, proportions can differ too.
- Uniform scale keeps proportions. On a stretched model, joints between landmarks are interpolated, not exact; per-axis scale recovers an axis-aligned stretch exactly.
- The fit does not change the target mesh's pose. A target in a different pose (A-pose vs T-pose) needs landmarks on the limbs.
- Templates saved from a rig lose what the template format cannot express, and the notes list it.

## Verification

- `crates/autorig/tests/fit_skeleton.rs` uses the built-in biped, fitted and bound to the test humanoid and saved as `.bwskel` 1.2. It checks:
  - a scaled and moved copy is recovered within 1e-4 m without landmarks (measured 5.2e-8 m), and names, hierarchy, constraints, lengths and IK poles are kept;
  - a per-axis stretched copy with left-side landmarks puts every landmark exactly (error 2.5e-16 m), mirrors the right side, keeps mirror pairs mirrored, keeps IK controls on their joints and leaves no joint outside; per-axis scale recovers it within 7e-9 m;
  - a clip retargets onto the fitted rig with no unmapped animated source bones and samples finite;
  - a 1.1 file without bounds loads and fits by its bones;
  - the fit is deterministic and one undo step (exact undo and redo through `History`);
  - a bound skeleton is refused; an unbound in-scene skeleton fits onto another model;
  - bad landmarks are rejected;
  - a 90° facing turn is exact.
- `crates/templates/tests/save.rs`:
  - the biped (fingers on, size 1.62) saved with landmarks loads through `load_dir` and regenerates the same names, hierarchy, sides, roles, deform flags, IK and constraint types, and joints within 1e-5 m (measured 6.8e-16 m);
  - its landmarks fit it;
  - unsupported data is listed, the text is deterministic, and unknown landmark joints are an error.
- `crates/project/src/tests.rs`: 1.2 bounds present exactly when a mesh is skinned; a file without them loads.
- `crates/app-ui/src/tests_fit_skeleton.rs`:
  - the dialog from a file and from the scene;
  - landmark placement by clicking (a miss keeps waiting, a hit lands inside the torso and the fitted joint lands exactly on it);
  - one undo step and a bound skeleton fitted as a copy;
  - Save as template listed in Workflows > Templates, a built-in id refused, and Replace needed to overwrite.
- `crates/cli/tests/fit_skeleton.rs`:
  - fit + bind + save template + export;
  - per input in a batch;
  - exit codes 10 and 2.

## Amendment: detected facing, `.bwskel` 1.3 and landmark markers

Closes the two follow-ups of the first slice: no turn without `forward` (Stage 1 above), and no viewport markers for the fit landmarks. Where this section and the text above differ, this section wins.

### Target facing (`bw_autorig::facing::mesh_facing`)

Deterministic, reusing the existing analysers; up is canonical +Y.

- **Left/right axis.** The horizontal part of the mirror plane normal (`detect_symmetry_in`) when the target is clearly symmetric: confidence ≥ 0.5, not ambiguous, and the normal within 17° of horizontal (|n_y| ≤ 0.3). Otherwise the horizontal principal axis of the surface when its variance is at least 2× the other one (the arm span of a T- or A-pose), at weight `ARM_SPAN_WEIGHT` = 0.45. Neither: unknown.
- **Front** (sign of the horizontal direction across that axis), from the feet. This is the cue the humanoid analyser already trusts (ADR-0031), measured on area-weighted surface samples:
  - *feet*: the mean of the lowest 6 % of the height minus the mean of 12–30 % (the shins), over the height;
  - *toes*: within the lowest 6 %, (furthest ahead − shins) − (shins − furthest behind), over the height.
- **Confidence** = `w · clamp(|feet + toes| / 0.04) · agreement`, where `w` is 1 for a mirror-plane axis and 0.45 for an arm-span axis, and `agreement` is 0.5 when the cues have opposite signs and both exceed 0.5 % of the height. The facing is used from `FACING_CONFIDENT` = 0.5.
- **Arm span alone never turns.** Its weight is below the threshold on purpose: chiral clutter has a widest direction too. The `asymmetric()` test mesh measured 0.60 at weight 0.6 and was turned 180°; at 0.45 it reports 0.45 and is not turned. No measured character relied on the arm-span axis: every confident one had a mirror plane with confidence ≥ 0.88.
- **Rejected cue.** A head or nose cue (the face reaching ahead of the skull) was measured on owner models and pointed the wrong way on two of them (Angry −0.093, Juri Han −0.045 of the height), because hair and ponytails reach further back than the nose reaches forward. Mirror-pair labels (`.L`/`.R`) give the axis only, never its sign: rigs put their left side on either side of their facing (ADR-0055).

### Source facing

At fit time, first found:

1. `FitOptions::source_forward` (skeleton space), which Studio and the CLI read from the file;
2. the bones (`skeleton_forward`): humanoid feet to toes (else the foot's tail), else `estimate_forward` (chain ends near the ground). With mirror pairs, the result is snapped to the horizontal direction across their axis on the cue's side;
3. unknown.

`source_facing(scene, skeleton, limits)` is what Save skeleton stores: the bones, else the meshes skinned to the skeleton through `mesh_facing` (in skeleton space, only when confident), else nothing.

### Turn

Explicit input always wins. In order:

1. **`forward`**: the exact angle from the source facing to it, as before. An unknown source facing assumes -Z and says so.
2. **Placed landmarks**: a horizontal Procrustes fit of the source joints onto the placed positions. It needs ≥ 2 landmarks spread over at least 5 % of the source size, and agreement (|Σ cross, Σ dot| / Σ |a||b|) ≥ 0.7. The angle is rounded to a quarter turn within 20°, else used as is (the user placed them).
3. **Detection**: only when the target facing is confident *and* the source facing is known. The angle is rounded to a multiple of 90° within `QUARTER_SNAP_DEGREES` = 20°. Further from a quarter turn, the exact angle is used only when the axis came from a mirror plane with confidence ≥ `EXACT_TURN_SYMMETRY` = 0.8; otherwise there is no turn and the report says why.
4. **Otherwise no turn.** An assumption names the reason (low confidence and its warnings, or unknown source facing) and tells the user to set the facing or place landmarks.

**Why quarter turns.** Models come from tools that face them along an axis (+Z glTF, −Z Bonewrite template, +X some exports). The feet cue gives a sign, not a precise angle, so a quarter turn is the honest reading. An off-axis model is only trusted at its exact angle when a strong mirror plane pins the axis to well under a degree.

`FitReport.facing` (`#[serde(default)]`) has `source_forward`, `source_from` (file, bones, unknown), `target_forward`, `target_from` (forward, landmarks, mesh, unclear), `confidence`, `turned` and `evidence`. `FitReport::facing_summary()` is the one-line text that Studio's status and notes, the dialog and the CLI's text output all show. The old assumption "the target is assumed to face the same way as the source" is gone.

### `.bwskel` 1.3

`SKELETON_FILE_VERSION` is `"1.3"`. The optional `source_facing: { forward, from, confidence, evidence }` holds a horizontal unit forward in skeleton space; `from` is `bones` or `mesh`.

- `save_skeleton` writes none and reports `SKELETON_NO_FACING`.
- `save_skeleton_with_facing` writes it (`SKELETON_FACING_SAVED`). A non-finite or vertical facing is not written and is reported as dropped (`SKELETON_FACING_INVALID`).
- `skeleton_source_facing(bytes)` reads it.
- Studio's Save skeleton, and its bound-copy path, write it through `source_facing`. A facing that cannot be read is a warning (`SKELETON_FACING_UNREAD`) and the file is saved without it.
- Compatibility follows the minor-version rule: 1.2 and older files load and fit unchanged (facing from the bones), and a 1.2 build reports `source_facing` as an unknown field.
- `bw_project` cannot depend on `bw_autorig`, so the caller measures the facing and passes it in.

### Studio

- **Model faces**: Detect (default), +X, −X, +Z, −Z. A preview line shows `facing_summary()` for the current choices.
- The preview is a dry run of the fit: no volume snap, no bind. It is recomputed only when the options change, and it also gives the automatic landmark positions.
- **Markers.** While the Fit window is open, its landmarks are drawn with the ADR-0021 template landmark code, now shared as `scene_view::landmark_lines`: placed green, automatic (at the preview's joint position) grey, the one waiting for a click orange (`ACTIVE_COLOR`). The radius is 1.5 % of the target height. They go off with the **show** toggle and when the window closes.
- **Text list.** Each row reads `joint  placed|auto (x, y, z)  (click the model)`, so a screen reader gets the same information as the markers.

### Verification (amendment)

- `crates/autorig/tests/fit_skeleton.rs`:
  - all earlier fit tests pass unchanged;
  - the biped's toes give +Z and are saved as `bones`;
  - the humanoid turned 90°, 180° and 270° is fitted without `forward` within 1e-4 m (measured ≤ 1.1e-15 m), both with the saved facing and from the bones alone (an older file), with no joint projected or outside;
  - chiral clutter (confidence 0.45) and an upright cylinder (ambiguous mirror plane, no widest direction, 0.00) are reported unclear and not turned;
  - `forward` beats detection, and landmarks decide on their own (180°).
- `crates/autorig/src/facing.rs`: the humanoid's facing at every quarter turn, and quarter snapping.
- `crates/project/src/tests.rs`: 1.3 round-trip, no facing by default, a vertical facing dropped and reported, the facing not changing what loads, and a 1.2 file loading.
- `crates/app-ui/src/tests_fit_skeleton.rs`:
  - Save skeleton stores the facing;
  - a model turned 90° is fitted turned 90° with Detect;
  - choosing −X wins;
  - the markers follow placement, arming and **show**, with the matching row text.
- `crates/app-ui/src/tests_fit_markers_gpu.rs`: renders Studio's viewport offscreen and probes the pixels: placed (149, 255, 170), armed (255, 203, 0), automatic (202, 202, 202). The image without the dialog is identical to the one with **show** off.
- **Smoke** on owner models (read-only, not in the repo). Skeleton saved from `Angry.fbx`: 65 bones, facing +Z from its bones.

  | Target | Detected facing | Turn | Joints outside | Hands |
  |---|---|---|---|---|
  | Wonder Woman T-pose | +X, confidence 1.00 (mirror 0.88) | 90° | 6 → 0 | from the body centre (0 % of the half-span) to 68 % out, as on Juri Han (70 %), which needs no turn |
  | Female T-pose | +Z, 1.00 | 0° | unchanged | — |
  | Juri Han | +Z, 1.00 | 0° | unchanged | — |
  | johnny-5 | confidence 0.00 (mirror 0.14, no widest axis) | none | unchanged | — |
  | Wonder Woman realistic (posed) | 0.13 (no mirror plane, arm span) | none | unchanged | — |

  The two low-confidence models are reported unclear rather than guessed.

- **Known gap, not about facing.** On the female T-pose the volume snap pulls the forearms and hands to the torso centre, with or without a turn (44 joints projected). Diagnosed and fixed in the next amendment (arm pose matching).

## Amendment: arm pose matching and the snap limit

### Cause of the female T-pose gap

The source rig (`Angry.fbx`) is in an A-pose (arms 45.6° below the horizontal) and the target is a T-pose. Stage 1 only scales, grounds and centres, so the hands landed 0.33 m (17 % of the height) below the model's arms. The inside test was right: those joints were outside, and 13 of its 14 rays missed. The only ray that hit was the one along ±X into the torso, so `project_inside` (nearest axis hit, no distance limit) carried every hand and finger across the body (hands 0.57 m, 28 % of the height) and the cross-section centring put them on the torso axis. Not the cause: a medial target (the snap goes to the entry/exit midpoint along the chosen ray) and the mesh (one main shell of 180 512 of 180 921 triangles, 10 boundary edges, none flipped). Thin arms only matter because the straight-up ray misses them.

### Arm pose matching (before landmarks and the volume step)

- **Source.** The humanoid arm chain of each side (upper arm, lower arm, hand, by the standard map or humanoid names, as the landmarks use). The FBX importer gives these bones the `Free` role, so the rest-pose tool's role-based chain finder cannot be used; the chain is found by humanoid name instead. Its direction is shoulder (upper-arm head) to wrist (hand head), after Stage 1.
- **Target, `bw_autorig::arm_pose::target_arm_direction`.** From the mesh vertices, not from a curve skeleton or a chain classifier: those need a clean connected body, while the arm tube is what dominates the vertices outward of the shoulder. Candidates are the vertices between 0.5 and 1.2 reaches from the shoulder (the reach is measured to the fingertips), outward of it, within 30° of its outward/up plane. Their elevation is histogrammed with a ±10° window; the busiest window is the arm and its share of the candidates is the confidence (at least 0.5 and 30 vertices). The axis is the principal axis of the window's vertices, refined once on the vertices near it, so a shoulder pivot a few centimetres off the arm's centre line does not tilt it; a shape that is not elongated (along/across at least 1.5) is refused. This ignores the torso (inward), the head, the legs (below any arm elevation) and props at the fingertips.
- **Turn.** About the shoulder, by the minimal arc from the source direction to the target's, through `bw_rig_engine::motion::aim_bones`, the core of the T/A-pose normaliser (`normalize_rest_pose` now calls it too; no second implementation). The three arm bones are turned by the same rotation, so the elbow bend, bone roll and lengths stay and the hand and finger bones follow as descendants. The new rest rotations go into a working copy of the skeleton, and the orientation step recomputes every frame from the moved joints as for any fit, so retargeting keeps working.
- **When.** Both a humanoid arm chain and a confident target arm are needed, and the turn must be between 5° (already matching, left alone) and 110° (probably not the arm). Otherwise the arm is left alone and an assumption says why. A rig with no humanoid arm chain is told so.
- **Landmarks still win.** Matching runs first; a placed wrist or elbow then overrides the matched joint. Because the landmark displacements are now measured from the matched pose (centimetres, not 0.3–0.4 m), the inverse-distance follow no longer drags the body.
- **Legs are not matched.** The measured leg moves (feet on a wider stance, up to 12 % of the height) are legitimate snaps.
- **Report.** `arms` (per side: skeleton and model elevation, the turn applied, confidence) and one assumption per arm.

### The shoulder drag was not an IDW bug

With the hands and elbows placed on the A-pose rig, the whole body followed them up by 0.14–0.2 m. That is the Shepard weighting of ADR-0021 doing what it documents: far from every landmark the displacement tends to the weighted mean of the landmark displacements, and here all four landmarks moved by 0.2–0.4 m the same way. The remedy is the smaller displacement above (female T-pose with a wrist and an elbow placed: hips at y 0.185 m against 0.224 m with no landmarks, shoulders 0.62 m against 0.8–0.9 m with the unmatched rig), not a change to the weighting.

### Snap limit

The volume snap never moves a joint more than `SNAP_MAX` = 15 % of the target's height (its extent along the skeleton's dominant axis). Measured on the female T-pose, the moves that were right (shoulders 0.06 m, arms 0.09 m, legs 0.12 m, feet and toes 0.23 m) were at most 12 % of the height and the wrong ones (forearms 0.375 m, hands 0.57 m, fingers 0.45–0.70 m) at least 19 %; on Wonder Woman and Juri Han the wrong hand moves were 18–19 %. A joint whose snap would be longer stays where it is, counts as outside, and one warning names them and suggests landmarks. A relative limit is used because the models are in different units and sizes. It rests on three models; a joint that really is more than 15 % outside needs a landmark.

### Verification (arm pose)

- `crates/autorig/tests/fit_skeleton.rs`:
  - a T-pose rig fitted to an A-pose copy of the humanoid, and an A-pose rig bound to that copy fitted to the T-pose humanoid, recover the arm joints without landmarks to 0.000 m (limit 0.05 m); the turn is 45.0° and the model's arm is read at −45.0° (and 0°), confidence 1.0, no joint outside or projected;
  - frames and lengths are kept (names, hierarchy and bone lengths unchanged);
  - a wrist and an elbow landmark win exactly, and the rest of the body moves less than 0.03 m (measured 0.0000);
  - on an armless model there is no arm direction, no joint moves more than the limit, the arm joints stay put and are outside, and the warning names them.
- `crates/autorig/src/arm_pose.rs`: the axis is found at 0°, −45° and +30° among a torso and legs, and not found without an arm.
- **Smoke** on the same owner models (read-only), skeleton from `Angry.fbx` (arms −45.6°):

  | Target | Arm read | Turn | Hands before → after (share of the way to the arm tip; height against the tip's) | Joints outside before → after |
  |---|---|---|---|---|
  | Female T-pose | −3.2° / −3.4°, confidence 1.00 | 42.4° / 42.2° | 0 % (y 0.21 against 0.56) → 81 % (0.54) | 0 → 19 |
  | Wonder Woman T-pose | −11.0° / −10.9°, 1.00 | 36.0° / 36.1° | 68 % → 85 % (y 0.26 against 0.28) | 0 → 31 |
  | Juri Han | −8.2° / −6.2°, 1.00 | 37.7° / 39.5° | 70 % → 90 % (y 0.27 against 0.27) | 0 → 22 |

  Before, the snap reported 0 joints outside because it had moved all 44, 40 and 41 joints, the arms across the body. Now the arms and hands sit on the model's arms (25, 9 and 19 joints are still snapped) and the joints that remain outside are fingers and forearms 1–4 cm off a thin arm, which no ray hits and which the limit refuses to carry across the torso (the warning names them). A wrist and an elbow landmark fixes them.
- **Known limits.** The shoulder pivot is the rig's own, scaled, so it can sit a few centimetres off the model's arm axis (female: 6 cm); the turn corrects the direction, not that offset (closed by the next amendment). A model with its arms down at its sides gives too few outward vertices and is left alone with a note.

## Amendment: shoulder offset

- **What.** `target_arm_direction` also returns `point`, the centre of the vertices the arm axis was fitted on (after the refinement), so a point on the model's arm axis. After the turn (or with no turn, when the arm already matched within 5°), the component of `point − shoulder` perpendicular to the model's arm direction is the shoulder offset.
- **Applied** when it is between `SHOULDER_OFFSET_MIN` = 2 % (smaller is noise) and `SHOULDER_OFFSET_MAX` = 20 % of the arm's reach (more is probably not the same shoulder: a shoulder pad, a cape, a prop; a note says so and the arm is not moved). It is added to the upper arm's rest translation in its parent's frame, in the same working copy as the turn, so the clavicle's tail, the elbow, the hand and the fingers follow and no bone is stretched below the upper arm. The along-arm position is kept: the rig's arm length decides where the elbow and wrist are.
- **Report.** `ArmPoseMatch.shoulder_offset` (scene units, 0 when not applied; `serde(default)` so older reports still read) and one assumption per moved arm.
- **Verification.** `crates/autorig/tests/fit_skeleton.rs`: a T-pose rig on a T-pose humanoid whose arms are 6 cm higher moves the whole arm chain up with no turn (offset 0.060, every arm joint within 0.0000 m, limit 0.01; bone lengths kept); on the A-pose copy the 45° case now moves the arm 0.014 onto the mesh's arm tube (whose root is at x 0.20, while the test's expected joints turn about the rig's pivot at x 0.22), so its worst joint differs from that expectation by 0.014 m (limit 0.05) instead of 0.000. `crates/autorig/src/arm_pose.rs`: `point` lies within 5 mm of the tube's axis, not on the pivot 3 cm beside it. Smoke (read-only, `bonewrite --import Angry.fbx --save-skeleton`, then `--fit-skeleton` on each):

  | Target | Offset left / right | Joints outside, before → after | Projected |
  |---|---|---|---|
  | Female T-pose | 0.074 / 0.067 | 19 → 0 | 24 |
  | Wonder Woman T-pose | 0.064 / 0.063 | 31 → 12 | 26 |
  | Juri Han | 0.036 / 0.028 | 22 → 6 | 32 |

## Amendment: arms hanging at the sides

- **Gap.** The outward reader needs candidates outward of the shoulder by at least 0.2 of their distance (within about 78° of the horizontal); an arm hanging straight down gives too few. Measured on the synthetic body: it still reads 80°, and gives up from 85°.
- **Fallback, `bw_autorig::arm_pose::hanging_arm_direction`**, only when the outward reader returns nothing. Horizontal cuts every 5 % of the reach, from 15 % to 95 % below the shoulder, through the triangles (`WorldGeometry.tris`).
  - **Cross-sections, not vertices.** The first design (slabs of vertices) was rejected before coding: on a 12-segment tube, the lateral gaps between a torso's vertex columns (up to 9 cm) are wider than an armpit.
  - **Outlines, not a lateral projection.** The second design (cut segments projected on the lateral axis, merged into intervals, arm = the outermost interval beyond a gap) was coded and measured on two owner models with arms down: an arm a few centimetres in front of or behind the hip overlaps the body on the lateral axis, so every cut was one interval. Instead, a cut's segments are chained through the mesh edges they cross (union-find over the welded vertex pairs) into closed outlines, so an arm that is its own surface is its own outline even where it touches the hip.
  - **The arm in a cut** is an outline wholly on its side of the centre line (`lo > 0` along `outward` from `mid`), at most 40 % of the reach wide, at least 10 % of the reach around (not a strap or a strand of hair), within 30 % of the reach of the shoulder sideways, and not inside another outline (even-odd test in the cut plane: an inner wall, an arm inside a sleeve).
  - **The run.** It starts in one of the first six cuts with the longest such outline; each later cut takes the outline nearest the last one and ends the run when that is more than 1.5 cut steps sideways (about 56° from the vertical) or there is none. So a leg below the hand ends the run instead of joining it. At least 7 cuts are needed. The axis is the principal axis of the outline centres, pointing down; `point` is their mean (so the shoulder offset applies); the confidence is the run's length over the 14 cuts down to 80 % of the reach.
- **Refused** (the arm is left alone, with a note): no outline of its own beside the body (the arm and body are one surface), an arm inside the body, no arms (the legs start below the first six cuts, so they cannot start a run).
- **Report.** `ArmPoseMatch.reader`: `outward` or `hanging`; the turn note says when the arm was read from cross-sections.
- **Verification.** `crates/autorig/src/arm_pose.rs`: arms hanging 80°, 85° and 90° from a root 4 cm outward of the rig's shoulder are read within 0.995 (cosine) with the axis point within 5 mm; the outward reader is right at 80° and gives up at 85° and 90°; an arm pressed against the torso (overlapping it sideways) is read; an arm inside the torso, no arms and an empty mesh are refused. `crates/autorig/tests/fit_skeleton.rs`: a T-pose rig fitted to arms hanging 88° is turned 88.0° by the `hanging` reader on both sides, and every arm joint lies on the model's arm axis (0.0000 m, limit 0.02 m; the upper-arm heads count as outside only because the synthetic tube ends in a flat cap at the shoulder).
- **Smoke** (read-only, same `Angry.fbx` skeleton). The female, Wonder Woman T-pose, Juri Han, Nora, Gloria and Android 18 fits are unchanged (`outward` on every arm, including Gloria's −78.5° and −72.7°). The realistic Wonder Woman and the bunny girl (arms down, posed) were refused at first. That was not the reader: the facing was unclear (confidence 0.13 and 0.19: posed, not mirror-symmetric) and both face about ±X, so the rig was not turned and its shoulders lay across the model's front. With `forward` given, the outward reader reads their arms (−73° to −77°) and the joints left outside fall from 40 to 1–2 (bunny) and from 39 to 18 (Wonder Woman, one of whose arms is bent upwards, +24°). None of the owner models holds its arms steeper than about 80°, so the `hanging` reader is verified on synthetic meshes only. The user guide says to set **Model faces** first when the facing is unclear.

## Amendment: limbs beyond humanoid arms

- **Gap.** Arm pose matching reads humanoid arms only; a quadruped, a spider or a winged rig fitted to a model whose legs or wings are spread differently kept the rig's spread, and the volume step pulled the joints sideways into the nearest surface.
- **Which limbs** (`limb_chains`). A subtree rooted at a child of a bone with two or more children, deforming, not `BoneSide::Center`, reaching at least `LIMB_MIN_REACH` = 15 % of the skeleton's size (the diagonal of its fitted joints' box; the target's box was tried first, but a rig can be much smaller than its model's box, e.g. wings spread far beyond the joints). Off the centre line: sided or mirrored by name, else (no side, no mirrored name) its root lies off the target's symmetry plane by `LIMB_OFF_CENTRE` = 5 % of its reach. Outermost first (a limb inside a limb is part of it). In a skeleton with a humanoid arm chain, limbs with a humanoid-mapped bone in or above them other than the torso (hips, spine, chest, upper chest, neck, head, jaw, shoulders) are left out, so a humanoid's arms keep their reader and its legs are not matched; in any other skeleton humanoid names mean nothing (a quadruped's `thigh.L` is a leg).
- **Pairs.** Each limb needs its mirror limb: a mirror pair by name, else (symmetric target) the limb whose root is within `LIMB_PARTNER_DISTANCE` = 10 % of the reach of its reflection, with a reach within 0.8-1.25 times. Unpaired limbs are not matched: the owner smoke showed a one-sided read is how a misread shows (a pterodactyl rig on another winged model turned one wing 83° and read nothing on the other), and an unpaired chain off a wrongly detected plane is usually a centre chain (a mantis's neck and tail under `_C_` names).
- **Reader, `bw_autorig::limb_pose::target_limb_direction`.** Candidates: vertices 0.5-1.2 reach from the root, within `CONE_DEGREES` = 70° of the rig's limb direction (root to its farthest joint), and nearer this root than any other limb root (a neighbouring leg is not this one). Every candidate direction (up to 600 seeds) votes; the seed with most candidates within ±10° wins, its share is the confidence (at least 0.4, and 30 vertices). A second cluster 20° or more away with 80 % of the winner's votes is `Ambiguous`. The axis is the principal axis of the winning vertices refined once near it, and must be elongated (1.5). Refusals are `Unclear`, `Ambiguous`, `NotElongated`.
- **Turn.** Both limbs read and, on a symmetric target, within `LIMB_PAIR_DEGREES` = 20° once one is reflected; then the arms' limits (5-110°). The bones from the root to the farthest joint are aimed with `aim_bones` in the same call as the arms (what hangs off them follows); no sideways move (the arms' shoulder offset is not generalised). Notes say which limbs turned and why others were left alone.
- **Report.** `FitReport.limbs`: `LimbPoseMatch { bone, source_direction, target_direction, rotated_degrees, confidence }` (`serde(default)`).
- **Verification.** `crates/autorig/src/limb_pose.rs`: a leg spread 35° is read, a neighbouring leg nearer its own root is not taken, two equal branches are `Ambiguous` and a limb pointing away is `Unclear`. `crates/autorig/tests/fit_limbs.rs`: a quadruped rig (straight legs, `thigh`/`shin` names) on a model with legs spread 30° turns all four by 30° and every leg joint ends on the model's leg axis (0.0000 off); a rig already in the model's pose turns nothing; an eight-legged rig with legs at -10° on a model with legs at -40° puts every tip on the model's (0.0000); a model missing one leg leaves that leg and its mirror leg alone with notes; unsided names are paired by place. The humanoid arm tests assert `limbs` is empty.
- **Smoke** (read-only, the owner's non-humanoid downloads, each rig saved and fitted back onto its own model, plus a pterodactyl rig onto Rathalos): no limb was turned. The pterodactyl's wings are refused as unclear: its glTF rig spans a few units inside a 98-unit mesh box, a mismatch between rig and mesh space in that file that is outside this amendment. The mantis's limbs have `_L_34`-style names that are not read as sided, and its detected plane is not its left/right plane, so they are not paired; the luna moth's legs are under 15 % of its rig. Rathalos and the T-rex have no skeleton.
