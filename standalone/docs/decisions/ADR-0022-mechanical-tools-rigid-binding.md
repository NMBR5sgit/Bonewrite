# ADR-0022: Mechanical rig helpers and rigid-part binding

Status: ACCEPTED (2026-12-22). M5 (spec §6.2.x mechanical rigs, §6.3 rigid binding).

## Decision
- **Mechanical helpers** live in `bw_core::mech_tools`:
  - `wheel_from_travel`, `gear`, `gear_coupled`, `belt`, `piston`, `suspension`, `hinge`, `repeat_along`.
  - Each one is a pure function of the scene that returns a tool output (a `Cmd` batch plus notes), exactly like `rig_tools`. Applying it is one undo step through `Document::apply_tool`.
  - They express mechanics with the existing IR: drivers, attributes and constraints. No new IR kinds.
  - Incompatible inputs return a coded error, never a guess. For example, `WHEEL_AXES_INCOMPATIBLE` is returned when the axle is parallel to the up vector.
  - A wheel bone points along its axle, so it spins about its own Y.
- **Rigid binding** is `bw_skinning::rigid`:
  - `rigid_parts` / `flood_fill` split the mesh into connected islands;
  - `rigid_rig` assigns each island to one bone (`RigidTarget`) with weight 1, and optionally creates pivots (`RigidPivot`, `JointKind`).
  - It is also `Method::Rigid` of the auto-weight dispatcher. The Studio "Rigid parts" section calls `Document::rigid_bind`, which reports a `RigidSummary`.
- Rigid weights are ordinary skin weights, so every exporter carries them unchanged. No format-specific rigid attachment is needed for M5.

## Consequences
- Hard-surface models (robot, vehicle) bind with exactly one influence per vertex. The M5 exit tests assert this.
- Constraint-based mechanics are still dropped by glTF and FBX export, and reported as `EXPORT_CONSTRAINTS_DROPPED` (ADR-0012/0016). Baking them is M6+ work.
