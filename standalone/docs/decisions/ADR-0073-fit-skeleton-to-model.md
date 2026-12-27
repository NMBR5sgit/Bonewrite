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

- **Known gap, not about facing.** On the female T-pose the volume snap pulls the forearms and hands to the torso centre, with or without a turn (44 joints projected). The cause was not investigated in this slice; landmarks on the hands should work around it.
