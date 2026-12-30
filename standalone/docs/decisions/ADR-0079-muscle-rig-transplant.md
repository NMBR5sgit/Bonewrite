# ADR-0079: Muscle-rig transplant (facing-aware skeleton swap)

Status: accepted (2026-12-30)

## Context

The owner's pipeline uses the human-muscle-rig skeleton (BodyParts3D-derived,
+Z forward, 120 joints) as the deform skeleton for humanoid meshes. Bonewrite's
canonical space is −Z forward. Users need to swap a scene's existing skeleton
for the muscle rig without redoing skin weights, clips or attribution by hand.

## Decision

`bw_rig_engine::transplant_scene(scene, mesh, source, opts)` replaces the
skeleton bound to `mesh` with a fitted copy of `source`:

- **Fit**: scale = target mesh height / source skeleton height, uniform.
- **Facing**: auto-detect toe direction from the source's foot bones; a
  +Z-forward source is flipped 180° around Y. The flip is baked into the root
  bone's local TRS (Ry180); all other joint nodes are translation-only.
- **Rigid nodes**: the uniform scale is baked into the source worlds'
  translations (not into node scale), so every joint node — root included —
  is rigid. Blender's importer desyncs rest vs pose when the root node carries
  scale.
- **Rest == bind**: the rest chain is sourced from the source's bind worlds, so
  node TRS (from rest_local), the skin IBM (from bind_local) and the mesh
  binding share one orientation. `bind_local` follows the foot snap: the
  snap's ankle/toe delta is applied to both rest and bind translations.
- **Feet**: `snap_feet_to_mesh` moves the bind chain so the skeleton's feet
  match the mesh (toes at toes, heels at heels).
- **Tags**: bones are classified by name into `muscle` / `ease` semantic tags
  riding the existing `extras.bonewrite.rig` blob — no ABI change.
- **Rebind**: all meshes bound to the old skeleton are rebound to the new one;
  all source clips are retargeted with an identity map.
- **Attribution**: the source's `asset.copyright` and extras are stored in the
  scene bag key `gltf:asset` and re-emitted on export, so the redistribution
  credit ("human-muscle-rig © 2026 Robin Neubauer, CC BY 4.0 …") survives.

## IBM invariant

Absolute `ibm[b] = inv(bind_world[b])` everywhere:

- glTF reader: file IBMs pass through bit-exact; a skin without IBMs falls
  back to `inv(node world)`.
- Chokepoint (`scene_set_skin_weights`): per bone tree, if
  `h = ibm·bind_world` is constant across the tree, divide by `h` to land on
  absolute; varying `h` passes through (imported bind ≠ rest chains).
- FBX writer: `link = inv(ibm)`, `transform = inv(link)·mesh_world`.
- glTF writer variant skins: compare mesh IBMs against absolute
  `skins[s][b]` directly; emit `snap_ibm_grid(m)`.

## CLI

`--transplant <file>` imports the source, runs the transplant after
`--merge-skeletons` / `--place-on-grid` / `--fit-skeleton` in `run_steps`,
replaces the skeleton keeping its id, rebinds all meshes, retargets all source
clips and carries `gltf:asset` attribution.

## Verification

Run-15 harness (`crates/roundtrip/tests/run15_muscle.rs`): FIT scale/flips/
tags, ANKLE/TOE snapped, REBIND meshes=13 unweighted=0, all clips carried, and
the Studio-path proof — the re-imported skeleton has `rest_world ==
bind_world` for every bone (max diff 6.15e-8), i.e. Bonewrite's rest-pose skin
deform is the identity. Blender's residual ~0.11 m chest sag is a pre-existing
Bonewrite→Blender importer artifact (root-bone pure-Y rotation stripped as bone
roll from `matrix_local` while IBM reconciliation keeps it in `pb.matrix`);
the un-transplanted run-14 rig shows the same sag.