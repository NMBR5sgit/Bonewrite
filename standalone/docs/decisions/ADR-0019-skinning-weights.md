# ADR-0019: Skinning, automatic weights, weight painting and the M3 Studio UI

Status: ACCEPTED (technical, M3)

Context: M3 (spec §14) asks for "bind, automatic initial weights, paint, normalize, mirror, transfer, weight table, envelope editing", with the exit criterion "quality weight workflow with deterministic validation". Spec §6.3 names heat diffusion, geodesic voxel and bounded biharmonic weights with a non-manifold fallback and rigid binding. ADR-0012 fixed the skinning space. The spec is never edited, so the additions are recorded here.

Decision:

- **Crate `bw_skinning`** (`crates/skinning`) depends only on bw_math, bw_ir, bw_core and faer. It has no UI and no format code, so the Studio and the headless CLI share it.
  - **Deterministic by construction:** f64 math, stable sorts with explicit tie-breaks, no `HashMap` iteration, no threads inside the solvers. faer is built with `default-features = false, features = ["std", "sparse-linalg"]`, without rayon, so the sparse solves are sequential and bit-identical run to run.
- **IR schema 1.2:** `bw_ir::Envelope {head_radius, tail_radius, falloff}` and `IrBone.envelope: Option<Envelope>` (serde default; `None` means derived from the length: radius 0.25·L, falloff 0.5·L). `BoneProps.envelope` is validated in `check_props`. Migration 1.1→1.2 is additive.
- **`Cmd::ReplaceMesh {mesh}`** (inverse: the old mesh), checked by `check_mesh_shape` (`MESH_SHAPE`). Binding uses it to bake transforms.
- **Bind** (`plan_bind` → `BindPlan::finish`):
  - The skin lives in the skeleton's space (ADR-0012). When the mesh node's world N differs from the skeleton world S, inv(S)·N is baked into positions, normals, tangents and morph deltas (winding flipped when det<0). The node is set to S and its children are compensated, so nothing moves.
  - It refuses instanced meshes (`BIND_MESH_INSTANCED`), shear (`BIND_NODE_SHEAR`) and skeletons without (deform) bones (`BIND_NO_BONES`, `BIND_NO_DEFORM_BONES`).
  - Existing weights are kept: as-is for the same skeleton, by bone name for another one.
  - The result is one `Batch` "bind" (ReplaceMesh + SetNodeTransform + SetSkin with IBM = inv(world bind)), so a bind is one undo step. `unbind` and `rebind_matrices` are commands too.
- **Automatic weights** (`auto_weights`):
  - `Method::Auto` picks voxel when more than 10% of edges are non-manifold, else BBW when clean and at most `bbw_max_vertices` (20k), else heat.
  - The fallback chain is BBW → Heat → Voxel → Envelope. The envelope method never fails, so automatic binding always produces a valid skin, and every fallback is reported (`SKIN_METHOD_FALLBACK`).
  - Heat: cotangent Laplacian plus visibility-gated nearest-bone heat, factored once with faer sparse Cholesky and solved per bone; a BVH answers visibility.
  - Voxel: surface voxels, flood-filled interior, 26-neighbour Dijkstra from the bone segments, d^-falloff, normalised per vertex.
  - BBW: Q = L·M⁻¹·L with bone handles and an active-set bound solve.
  - Rigid binding (mechanical parts): islands flagged in `AutoSettings.rigid_islands`, or every island with `Method::Rigid`, go 100% to the nearest bone and never pass through a smooth solver. Islands are detected, but whether one is rigid is the user's call.
  - Post-processing: clamp, relative prune, limit, normalize, nearest-bone fill for anything left empty.
  - The vertex mask recomputes a region (whole islands are solved, only masked vertices are written); the bone mask restricts the bones.
  - With symmetry, one side is computed and mirrored.
  - The progress callback returns `false` to cancel (`AutoError::Cancelled`), leaving the scene untouched.
  - Every choice is a `Note` that becomes a fidelity report entry (`SKIN_AUTO_*`, `HEAT_*`, `VOXEL_*`, `BBW_*`, `SKIN_RIGID_ISLANDS`, `SKIN_ROUGH_WEIGHTS`, `SKIN_SYMMETRIZED`).
- **Cleanup operations** (`ops`): normalize, limit, prune, smooth (on welded topology, so UV seams do not tear), mirror, paste, radial copy and transfer (closest surface point, barycentric). All of them respect bone locks and return `OpStats {changed, removed, failed}`. `ops::diff` turns the result into a `Cmd::SetInfluences` holding only the changed vertices.
  - **Limit drops a tie group whole.** When the cut falls inside a group of equal unlocked weights, every member of the group is removed. The result does not depend on bone order, and a vertex symmetrised on the mirror plane stays symmetric. Only when that would leave nothing does the lower bone index win. Found by the M3 exit test.
  - Mirror averages on-plane vertices with their mirrored selves. `mirror_name` swaps tokens of 4 or more characters anywhere in a name, and short tokens (`.L`, `_r`) only as suffixes.
  - Transfer binds the destination to the source's skeleton. Vertices beyond the maximum distance take their nearest bone and are reported (`SKIN_TRANSFER_UNREACHED`).
- **Weight painting** (`paint::Painter`, `Stroke`):
  - Brushes: Add, Subtract, Replace, Smooth, Blur, Average, Gradient, Smear, Erase. Falloffs: Constant, Linear, Smooth, Sphere, Sharp.
  - Auto-normalize respects locks. X-mirror paints the mirrored vertices and bone.
  - A stroke edits a working copy; `finish` returns one `SetInfluences` (one undo step), and `revert` cancels it.
- **Validation** (`check_skin`) reports count mismatches, unweighted, non-normalised, negative or non-finite weights, missing bones, over-limit vertices, duplicate bones, deform bones with no weight and non-deform bones carrying weight. `collapse_hotspots` rotates every deform bone ±90° about each axis and flags collapsing triangles (stress test).
- **DQS preview:** `bw_rig_engine::SkinMethod {Linear (default), DualQuaternion}` and `deform_mesh_with`. DQS blends the stretch linearly and the dual quaternions aligned to the strongest bone. **Exports always use LBS**, because that is what glTF and FBX carry; DQS is a viewport preview only.
- **Studio** (`document_skin.rs`, `paint_mode.rs`, `skin_panel.rs`):
  - Every edit is a Document command: one undo step, with a fidelity report under `bonewrite-skinning`.
  - Automatic weights run on a worker thread with a progress bar and Cancel. A result computed for a scene that changed meanwhile (different document or history revision) is discarded rather than applied.
  - "Recompute selected bones" re-solves the vertices those bones dominate.
  - Weight-paint mode keeps a working copy, ray-picks the deformed surface (barycentric), draws a brush cursor and shows a per-vertex heatmap. The render `MeshVertex` gained a linear RGBA colour, multiplied with the instance colour (white = unchanged). The heatmap shows either the active bone or problem vertices plus hot spots. Alt+drag orbits while painting.
  - Also: a paged weight table filtered by all, paint bone or problems, with edits normalised around locks; envelope gizmos and editing; and an LBS/DQS toggle.

Consequences:

- Automatic binding always yields a valid, reported skin, even on broken meshes; the worst case is rough envelope weights, flagged `SKIN_ROUGH_WEIGHTS`.
- The weights are reproducible, so projects and tests can compare them exactly, and the M3 exit test does.
- faer adds 33 permissively licensed transitive packages (THIRD_PARTY.md, M3).
- Painting edits only the rest-pose working copy. In pose mode the deformation catches up when the stroke is committed.
