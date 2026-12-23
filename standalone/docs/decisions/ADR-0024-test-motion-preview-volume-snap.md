# ADR-0024: Procedural test motion, the pose preview pipeline and volume snap

Status: ACCEPTED (2026-12-22). M5 (spec §6.3.4 test motions, §6.2.1 landmark placement, rest-pose normalisation).

## Test motion (`bw_rig_engine::motion`)
- There are 11 `TestMotion`s (walk, run, idle, tail sway, wing flap, jaw test, hinge sweep, wheel spin, twist, …). Each is sampled deterministically from `(scene, motion, MotionSettings, t)`; `MotionPlan` gives the loop period.
  - `applicable` decides from bone roles and constraints whether a motion fits a rig.
  - `driven_bones` lists the bones a motion drives.
- **Gait grouping.** A limb chain is a *leg* when its direction points more than **10°** below horizontal and its lowest point is near the ground. Each leg gets a side and a front-to-back rank, and phase `0.5 · ((rank + side) mod 2)`.
  - The threshold was 30° at first. Sprawling arthropod legs (the arachnid template) slope only about 20–25°, so it was lowered.
  - A regression test pins both cases: sprawling legs count as legs, and a horizontal feeler does not.
- **Rest-pose check and normaliser.**
  - `rest_pose_check` reports how far the rig is from a T or A pose.
  - `normalize_rest_pose(scene, T|A)` returns per-bone adjustments.
  - The Studio applies the adjustments with `Cmd::SetBoneLocals` on unbound skeletons. On bound skeletons it uses `Cmd::SetRestTransform` plus a note, so skinned meshes are never silently re-posed.

## Preview pipeline (`PoseMode::preview`)
FK pose, or the test-motion sample at the playback time
→ expression bone offsets
→ constraints (on a cloned scene carrying the motion's attribute overrides)
→ deformation with the expression morph weights.

The preview writes nothing to the document and makes no undo entries. Playback advances with egui's `stable_dt`.

## Volume snap (`SceneView::volume_snap`)
- A landmark click casts a ray and takes the midpoint between the first entry and exit of the mesh.
- The point is then centred only along the thinner screen axis (camera right or up). Its position *along* a limb is kept, and it lands on the limb's axis.
- If the mesh is open (no exit hit), the surface point is used.
- No hit leaves the landmark armed (ADR-0021).
