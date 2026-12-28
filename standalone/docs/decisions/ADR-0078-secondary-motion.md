# ADR-0078: Secondary motion: spring bones, pose-space correctives, soft bodies

Status: ACCEPTED (2026-12-28). Scope set by the owner: "Write it up as a new ADR and build #1 as the first slice, then #3, then #2; add the option for converting into blend shapes while you are at it." #1 is spring (dynamic, jiggle) bones, #3 corrective blend shapes driven by an RBF pose-space solver, #2 soft-body vertex simulation with a painted map. Built in that order; each slice is finished (tests, docs, gates green) before the next starts.

## Context

- The MVP non-goals (`PRODUCT_REQUIREMENTS.md`, spec §5.4) list "simulation, physics engine". The owner lifts that for **secondary motion of a rig** only: motion that follows from the animation and is baked to ordinary data on export. A general physics engine (rigid bodies, collisions between objects, cloth tearing, fluids) stays out of scope. The spec file is not edited (ADR-0001); this ADR records the change.
- What exists: blend shapes (`IrBlendShape`), expressions driving them (`IrExpression`, VRM/ARKit presets), morph weight animation, and `spring`/`damping` fields on `Hinge`/`Ball`/`Slider` that are stored but never evaluated. VRM spring bones and MMD rigid bodies are kept in extension bags, not simulated.
- Evaluation is stateless: `bw_rig_engine` computes a pose as a pure function of time (`sample_clip` → expression offsets → `apply_constraints` → morphs + skinning, `deform_mesh_with`). Studio caches the result on (epoch, revision, pose revision). Nothing carries state from frame to frame.
- Engines (Unreal AnimDynamics, Unity, Godot, VRM runtimes) do not read another tool's physics settings from a file, and glTF/FBX cannot store per-vertex simulation. So what is simulated must leave Bonewrite as keyframes, morph weights, blend shapes or a vertex cache.

## Decision

### Shared rules (all three slices)

- New crate `bw_dynamics` (depends on `bw_math`, `bw_ir`, `bw_rig_engine`, `faer`): the only place with state over time. `bw_rig_engine` stays stateless. `bw_core` (export profiles), Studio, the CLI and the Alembic/USD writers call it.
- **Fixed time step.** Every solver advances in steps of exactly 1/240 s (semi-implicit Euler), whatever the playback or bake rate; a frame at time t shows the state after `floor(t·240)` steps. So 24, 30, 60 and 120 fps give the same motion, sampled differently (a test compares them).
- **Deterministic.** Same scene, clip and settings give bit-identical results on every run and thread count (ADR-0040 rules: fixed order, no parallel reductions whose order varies).
- **Start and reset.** A simulation starts at rest on the first pose and first settles for a pre-roll (default 1 s holding that pose, so gravity droop is already there at frame 0). Studio resets it when time jumps (seek, step backward, loop wrap, a jump of more than 0.25 s) or the document changes; playing forward continues it.
- **Pipeline order.** clip / FK → expression offsets → constraints → **spring bones** → **pose drivers** (morph weights) → morphs + skinning → **soft bodies** (on the skinned vertices). The soft body comes last, so it rides on the moving character.
- **Export: bake by default.** `ExportProfile` gains `bake_dynamics` (default true). `export_profile::prepare` (which works on a copy) bakes every clip at the profile's frame rate (30 fps when it has none), replaces the simulated data with the result and removes the simulation settings, with a report entry for each (`PROFILE_SPRINGS_BAKED`, `PROFILE_POSE_DRIVERS_BAKED`, `PROFILE_SOFT_BODY_BAKED`). A scene without clips loses only the settings (`PROFILE_DYNAMICS_NO_CLIP`, Info). `.bonewrite` projects keep the settings. With `bake_dynamics: false` the settings are dropped and reported, as other constraints are today.
- **Schema 1.5**, additive (serde defaults, nothing written when unused): a new constraint kind, `rig.pose_drivers`, `rig.soft_bodies`, `mesh.vertex_maps`. `migrate_1_4_to_1_5` is a version bump only. `rig_json` (the plugin ABI's rig data) carries the new rig data both ways, so plugins see it when it is not baked. Validation codes for each new field.

### Slice 1: spring bones (`ConstraintKind::Spring`)

- A constraint on the jiggle bone (a helper bone inside the soft tissue, a child of the pelvis, spine or upper arm, weighted to the mesh like any bone):
  - `stiffness` k (N/m, > 0): how hard it pulls back to the animated pose.
  - `damping` ζ (damping ratio, ≥ 0): 0 bounces forever; 1 (critical) swings past once when the parent stops, by the momentum it carries, and returns without bouncing; default 0.3.
  - `mass` m (kg, > 0): heavier tissue lags more and droops more. Natural frequency is √(k/m).
  - `gravity` (m/s², scene space; default `[0, -9.81, 0]`). Rest droop is m·g/k, so loose skin is a low stiffness, a higher mass or more gravity.
  - `rotation_limit` (radians, optional): the most the bone may swing away from its animated direction.
  - `translation_limit` (metres, optional; absent or 0 = the bone only swings): lets the bone's head move too, within that distance (glute and chest bounce).
- Physics: the bone's tail (and, with a translation limit, its head) is a point mass in world space, pulled toward where the animation puts it: a = (k/m)(target − x) − 2ζ√(k/m)(v − v_target) + g. The parent's motion enters through the moving target, so when the parent accelerates or stops, the bone lags, overshoots and settles (inertia from the parent's world acceleration). Damping acts on the velocity relative to the target, so steady motion causes no lag. After each step the tail is kept at the bone's length from its head and inside `rotation_limit`, so it cannot invert or stretch; the result is written back as the bone's local rotation (and translation) relative to its parent.
- Chains (a ponytail, a tail, a belly with two bones) simulate parent first, each link following its simulated parent.
- Studio: `spring` in the Rig panel's constraint list, with fields for each parameter (and the JSON settings editor). In Pose mode the springs run live: while a clip plays, and while you move a bone, until they settle. The Rig panel has **Add jiggle bone** on a selected bone: a child bone at the bone's middle with a spring constraint, ready for weight painting.
- Export: baked to rotation (and translation) keys on the spring bones only; their other channels are kept. A looping clip is simulated twice and the second pass baked, so the loop has no jump.
- Not in this slice: collisions with the body (a sphere or capsule collider per bone is a later amendment), writing VRM `VRMC_springBone` from springs, and simulating the stored `Hinge`/`Ball`/`Slider` spring fields.

### Slice 2: pose-space correctives (`rig.pose_drivers`, RBF)

- A pose driver reads one bone's local rotation and sets blend shape weights. It holds poses, each a rotation of the bone (relative to its rest) and the shape weights wanted there; the rest pose with all weights 0 is always one of them. Between the poses, a Gaussian radial basis function interpolates: kernel exp(−(d/r)²) on the rotation angle d between poses, `radius` r (default: the mean distance between poses), solved once per change (dense, regularised, `faer`). `mode`: full rotation, or swing only (twist about the bone ignored, for shoulders and hips). Results are clamped to 0–1 and added to the clip's and the expressions' weights.
- Studio: a **Pose drivers** section in the Rig panel: add a driver for the selected bone, **Add pose from current** (stores the bone's current pose), and per pose the shapes and weights.
- **Creating corrective shapes** (owner, 2026-12-28: "both, automatic first"). Every corrective is stored as an ordinary blend shape: the difference from the skinned-only mesh, taken back to the bind pose through each vertex's skinning matrix, so it exports like any blend shape. All three ways below add the shape and its pose-driver entry for the current pose in one undo step.
  - **Automatic corrective** (one click, current pose): restores the volume lost by linear blend skinning. It compares with dual-quaternion skinning (which removes the candy-wrapper twist and joint collapse), keeps the result only where the two differ, and relaxes it with a volume-preserving smooth over the welded mesh. Re-generating replaces the shape.
  - **Corrective brush** (Pose mode): Grab, Smooth, Inflate/Deflate and Relax, with the paint mode's falloff, symmetry and per-stroke undo, editing a corrective shape on the posed mesh. A narrow exception to the "Modeling/sculpting" non-goal: it edits corrective shapes only, never the base mesh, UVs or topology.
  - **Capture deformation as blend shape**: what the current deformation (soft body, or any other) adds over skinning. Moved here from slice 3; it does not need a soft body.
- Export: baked to morph weight animation (glTF `weights`, FBX blend shape channels, USD `blendShapeWeights`).

### Slice 3: soft bodies (`rig.soft_bodies`, `mesh.vertex_maps`)

- `mesh.vertex_maps`: named float layers, one value per vertex (0–1). A new Paint mode target paints any of them with the existing brushes, falloff, symmetry and undo (`Cmd::SetVertexMap`, one undo step per stroke). Saved as buffers in the project like the other vertex arrays.
- A soft body names a mesh and a vertex map: 0 pins a vertex to the skinned surface (shin, forehead), 1 lets it move fully (fat, loose skin). Settings: `stiffness`, `damping`, `mass`, `gravity` (as slice 1, per vertex), `shape_stiffness` (0–1: how strongly neighbouring vertices keep their skinned distances, which carries ripples and waves across the surface), `iterations` (of the distance constraints per step, default 4).
- Solver: each vertex a particle pulled to its skinned position, scaled by its map value; then distance constraints along the mesh edges (position-based, welded at UV seams). Viewport: real time on the deformed mesh; meshes above a vertex budget simulate at a lower preview rate and say so.
- Export, chosen per profile with `soft_body_export`:
  - `blend_shapes` (default for glTF, FBX, VRM, MMD, DAE): the baked displacements are taken back to the bind pose (through each vertex's skinning matrix) and compressed into a few blend shapes by principal component analysis (`soft_body_shapes`, default 8, or enough for 99 % of the motion), named `<soft body>_<n>`, plus their weight animation per clip. The report gives the shape count and the error left.
  - `vertex_cache` (default for Alembic and USD): per-frame vertex positions. The Alembic writer already writes per-frame points and gains the soft-body pass; the USD writer gains `points.timeSamples`.
  - `drop`: removed and reported.
- **Capture deformation as blend shape** (slice 2) also captures a soft body's current displacement.

## Consequences

- Tests per slice: analytic checks (droop m·g/k, decay with ζ, frequency √(k/m)), frame-rate independence (24 vs 120 fps), determinism (two runs bit-identical, 1 vs N threads), limits never exceeded, parent stop → overshoot then settle, bake → glTF/FBX/USD export → reimport, project round trip, round-trip table re-blessed for the new fields. Slice 3: PCA reconstruction error bound, pinned vertices never move.
- Cost: a new crate, schema 1.5, a stateful path in Studio's evaluation (cache keyed also on simulation step), a bake step in every export of a scene that uses it, the plugin rig JSON grows. Scenes without secondary motion are unchanged and write no new fields.
- `PRODUCT_REQUIREMENTS.md` notes the exception; the risk register's scope-creep row (R-01) records it as an owner decision.
