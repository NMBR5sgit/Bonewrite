# ADR-0072: Merge skeletons that share joints

Status: ACCEPTED (2026-12-26). Adds `bw_core::skeleton_merge` (`merge_skeletons`, `Cmd::ReplaceSkeletonSet`), the glTF importer option `merge_skeletons` (default on), the Studio action **Edit → Merge skeletons** and the CLI flag `--merge-skeletons`. Replaces the "one skeleton per skin" behaviour recorded in ADR-0054 (Joints shared by several skins). Builds on ADR-0067 (an edit as one core function returning a `Cmd` and a report) and on the IR rule that every skin binding has one inverse bind matrix (IBM) per bone of its skeleton.

## Context

- The glTF reader made one IR skeleton per skin. A joint listed by several skins became one bone per skin, the writer wrote one node per bone, and `VRM_SHARED_JOINTS` warned that meshes bound to the other copies did not follow spring bones or constraints. Real files do this (Seed-san: 2 shared joints; `VRM1_Constraint_Twist_Sample`: 137, which grew from 171 to 374 nodes).
- The recorded gap: ADR-0054 ("Joints shared by several skins"), `CHANGELOG.md` (VRM entry) and `docs/USER_GUIDE.md` (VRM limits).
- Some files carry one armature per mesh with identical bone names and no shared identity (a Blender scene with 15 armatures for 15 meshes). These need a name-based rule, which can only be a Studio/CLI edit.
- The IR can already hold the result: `IrSkinBinding.inverse_bind_matrices` is per binding, so two meshes on one skeleton may have different matrices. No IR change is needed.

## Decision

**One rule, two places.**

1. **Identity: the glTF importer (default on).** Skins that list at least one common joint **node** are one group (union-find over skins). A node is proof that two joints are the same joint. A group becomes one IR skeleton:
   - bones are the union of the joints, found in the group's skins largest first (ties by index), ordered by (depth, first-seen), so a single-skin group keeps exactly the old order and the goldens do not move;
   - the skeleton is named after the largest skin, and each bone's bind pose comes from the first skin that lists it;
   - every skin keeps its **own** IBMs, one per merged bone in bone order (a joint the skin does not list gets the skeleton's bind pose); joints whose IBMs differ between skins are counted in `GLTF_SKIN_IBM_DIFFERS`;
   - animation channels are emitted once per joint (they were once per copy);
   - skin-level extras, extensions and `skeleton` keep their bag keys for a single-skin group and gain the skin index (`gltf:skin:<skeleton>:<skin>:...`) for a merged one;
   - `GLTF_SKINS_MERGED` (Converted/Info) gives skins merged, skeletons made and joints unified;
   - option `merge_skeletons` (boolean, default `true`); `false` is the old behaviour, including `VRM_SHARED_JOINTS`.

   The merge is done inside the plugin because node identity exists only there and the plugin ABI has no per-bone extension API to post-process a finished scene. This is the one place the rule does not go through `bw_core`; the two share the rule (same bones, per-binding IBMs, one channel per joint), not the code.

2. **Names: `bw_core::skeleton_merge::merge_skeletons(&IrScene, &MergeOptions) -> Merged { cmd, report }`.** For scenes where no identity exists. The scene is not changed; `Merged::cmd` is one `Cmd::Batch` labelled "Merge skeletons" holding one `Cmd::ReplaceSkeletonSet`. That command installs a snapshot (skeletons, every mesh's skin, every node's skeleton, the rig, clips and extension bag) and returns the snapshot it replaced, so undo and redo are the same command and restore the scene exactly.
   - Two bones are the same bone when the **names from the root down** are equal. A later skeleton joins the first earlier one it shares a path with (greedy, scene order), when all of this holds. Otherwise it is skipped and the reason is in `MergeReport::skipped`:
     - the skeletons are carried at the same world transform (`SKELETON_WORLD_DIFFERS`);
     - no skeleton has two bones with one path (`BONE_PATH_NOT_UNIQUE`);
     - shared bones have equal rest and bind transforms (`BONE_TRANSFORM_DIFFERS`, tolerance 1e-5, quaternion sign ignored) and equal properties: role, side, deform, tags, limits, standard map, display, envelope, extensions, roll, symmetry partner after remapping (`BONE_PROPS_DIFFER`). The drawn length is not compared: importers derive it from the children a copy happens to have, and the first copy's is kept;
     - every skin has one IBM per bone (`SKIN_INVALID`);
     - clips agree: a shared bone's channel is on both copies with equal keys, or on neither (`ANIMATION_CONFLICT`, `ANIMATION_ONE_SIDED`). One-sided animation is refused because merging would change how the other copy's meshes move;
     - constraints on shared bones, expression offsets and extension entries that land on one key are equal (`CONSTRAINT_CONFLICT`, `EXPRESSION_CONFLICT`, `EXTENSION_CONFLICT`). Exact duplicates are dropped and counted.
   - The result keeps the first skeleton's bones in order, then the new bones in source order (stable, deterministic). A bone id that clashes gets the next free id.
   - A mesh bound to the folded skeleton keeps its IBM for every bone it had and gets the inverse of the merged bind pose for the others. Influence bone indices are remapped.
   - Remapped everywhere a bone is named: skin influences, `AnimTarget::Bone`, constraint owners and every `Target::Bone`/driver source, selection sets (repeats removed), expression bone offsets, rigid attachments, `symmetry_partner`, `IrNode.skeleton`, extension bag keys `<ns>:bone:<skeleton>:<id>:...` and `<ns>:skin|skeleton:<skeleton>:...`, and `{"$bw":"bone"}` references inside bag values.

**What is not merged.** Anything the IR cannot express or the rule cannot prove: skeletons with different world transforms or differing shared bones, unequal or one-sided animation, duplicate path names, and everything with no shared name path. A refused merge changes nothing and says why.

**Surfaces.**
- Studio: **Edit → Merge skeletons** (enabled with two or more skeletons). One undo step, status line with the counts, notes with the skipped merges.
- CLI: `--merge-skeletons`, run right after import (before `--place-on-grid`). The JSON report gets a `merge_skeletons` section (`skeletons_before`, `skeletons_after`, `bones_unified`, `merged`, `skipped` with `code` and `reason`, `applied`). A failure is exit code 10.
- MCP: nothing. As for place on grid (ADR-0067), the MCP server has no scene-edit pattern, and adding one is out of scope here.
- Other importers: FBX groups bones by connected component, Collada by union-find over joint nodes, `.blend` makes one skeleton per armature object and USD one per `Skeleton` prim. None of them has per-skin duplication of a shared node, so they have nothing to merge by identity; the Studio and CLI name-based merge covers their copies.

## Consequences

- glTF/VRM import output changes by default for files whose skins share joints: fewer skeletons and nodes, no `VRM_SHARED_JOINTS`, spring bones and constraints reach every mesh. Files whose skins share nothing are bit-identical (all golden and matrix cells unchanged). Round trip: the merged skeleton exports to glb as one skeleton with one skin per distinct IBM set, and reimports as one skeleton.
- Exporters, checked with a merged skeleton and two bindings:
  - **glb**: lossless re-import, one skeleton, identical deformation.
  - **fbx**: one skeleton, per-mesh IBMs in the clusters; identical deformation on the keys (FBX interpolates rotation keys as Euler curves, about 2e-3 off between keys; this is the FBX adapter's, not new).
  - **usda**: with the same IBMs the animated mesh is exact. The USD writer places a copy of a shared skeleton in each `SkelRoot` and the reader brings back two skeletons with the clip on the first only, which the name merge refuses (`ANIMATION_ONE_SIDED`). With different IBMs USD has one bind pose per skeleton and reports `USD_BIND_FROM_IBM` (approximated). Both exist for any skeleton owned by two nodes and are gaps of the USD adapter, not of the merge.
- The name rule is intentionally conservative: when two skeletons look alike but differ in any shared bone or in animation, they stay separate and the report says exactly why.

## Evidence

- Core unit tests (`skeleton_merge_tests.rs`): deformation identical at four times, per-binding IBMs, every reference kind remapped, conflict and refusal cases, duplicate paths, exact undo/redo, determinism.
- `crates/roundtrip/tests/merged_skins.rs`: a glTF built in the test with two meshes and two overlapping skins (same IBMs and different IBMs); one skeleton; deformation within 1e-6 of one skeleton per skin at six times; export to glb, fbx and usda and re-import.
- Studio test (`tests_merge_skeletons.rs`) and CLI test (`crates/cli/tests/merge_skeletons.rs`).
- Owner files, read in place (counts only): `johnny-5.glb` has no skeleton or skin (0 → 0). `GirlsInAction.blend` has 15 skeletons for 15 meshes; none share bones: the 14 name-based merges are skipped because each armature's `mixamorig:Hips` rest transform differs (`BONE_TRANSFORM_DIFFERS`), so they are 15 different bodies, not 15 copies, and stay 15.
