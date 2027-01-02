# Product Requirements Summary (condensed from the spec; the spec remains authoritative)

**Promise:** import anything, rig it manually with smart tools, export anywhere. `Import → inspect → rig → bind → test → refine → export`. Offline-first, no account, no telemetry by default. Blender-free.

## MVP (spec §5.3) — must include
1. Windows desktop app; architecture builds on Linux/macOS.
2. Native project format, reliable save/reopen (`.bonewrite`, versioned).
3. Import GLB/glTF, FBX, OBJ, STL (magic-byte detection, options, preview, warnings §6.1.1).
4. Mesh inspection, scene hierarchy, transforms, viewport navigation.
5. Arbitrary bones: create/delete/parent/name/orient/mirror, hierarchy editing, multiple roots.
6. Rigid-part parenting + weighted skeletal deformation (hybrid allowed).
7. Automatic initial weights + manual weight painting + normalization.
8. Basic IK chains + FK controls.
9. Export GLB/glTF + FBX; geometry-only OBJ/STL.
10. Export diagnostics + feature-loss report (fidelity report schema §6.5.3).
11. Undo/redo (unlimited, stroke-batched), autosave (2 min), crash recovery, test asset library.

## MVP non-goals (§5.4)
Modeling/sculpting, texture painting, simulation, physics engine (exception, owner decision 2026-12-28: secondary motion of a rig, i.e. spring bones, pose-space correctives and soft bodies, baked on export, with a corrective-shape brush that edits corrective shapes only; ADR-0078), NLA editor, facial capture/mocap, required AI auto-rig, every proprietary format, perfect conversion, cloud/account, marketplace, 2D rigging.

## Hard constraints
- Core knows no formats; every format is a plugin behind `RigImporterV1`/`RigExporterV1` (§9.1, §19).
- Canonical IR (§9.3) and plugin ABI (§9.7) are contracts; changes require a spec update and an `api_version` bump.
- Rigging engine headless + unit-tested; UI thin; CLI from the same core (§9.12).
- Long operations async with progress + cancellation (§19).
- Platform order: Windows → Linux → macOS (§12).

## Non-functional targets (§13)
30 fps @ 100k verts with live skinning (60 fps @ 1M tris / 500 bones target); brush latency < 50 ms; auto-weights 500k verts < 60 s; 100 MB glTF import < 10 s; ≤ 4 GB RAM at 1M tris + 500 bones; keyboard nav, screen-reader labels, high-contrast + colorblind-safe palettes, scalable UI; external string tables.

## Skeleton transplant (owner requirements, 2026-12; ADR-0079, ADR-0080)
- The fitted rig respects the target's T-pose; no bone extends outside the body; feet match the mesh (toes at toes, heels at heels).
- Every source clip plays in Studio and Blender without tearing (no worse than the source rig on its own body) and without cracks between mesh chunks.
- Fit scale and every distance used in rebinding are measured from the model the skeleton is placed into, never assumed.
- VRM export carries the humanoid bone roles VRM requires.
- The rig faces the way the body faces (measured from the feet, never assumed).
- Hands and fingers lie in the mesh's hands at rest (palm orientation and thumb side measured from the mesh), so posed hands follow the clip: palms where the animation puts them, not rolled by the source's rest pose.
- Source attribution (CC BY credits) survives every export.
- Skeleton files used for autorigging are adapted copies, never the owner's originals; an adaptation records what changed next to the attribution (ADR-0081).
- `--add-ribcage` adds ribs and a sternum read from the skeleton's own rib pieces, hangs the collarbones on the sternum and leaves every existing bone's pose unchanged; each rib is a chain of bones along its curve whose frames survive the transplant; on a transplant target the skin the ribs take goes to their spine bone (ADR-0081).
- Bone records (tags, side, symmetry partner, humanoid map, limits) land on the same-named bone after a glTF round trip, whatever order the importer reads the bones in (ADR-0081 amendment 1).
- A transplant keeps the author's muscle-helper weight only on skin close to the author's muscle surfaces (size-relative fade), so skin, fat and hair further out follow the skeleton (ADR-0081 amendment 1).
- A transplanted shoulder (or hip) girdle keeps the source's frame and hangs from its fork (the sternum) at the source's offset, scaled to her size, so the source's clips put her shoulder joints where her rest put them: no wider with the arms down (ADR-0081 amendment 2).
- A transplant puts mirrored hip and shoulder joints on a body resting in a mirrored pose. Skin a limb's author does not give the limb (her lower belly above the groin crease) stays with the trunk, so the legs spreading do not ripple the belly. Automatic heat weights give skin behind a bone's head to the bone above it (ADR-0081 amendment 3).
- A skinned humanoid can get soft-tissue jiggle bones (breasts, glutes, belly; CLI `--add-soft-tissue`) placed inside each soft mass found on her mesh, facing her way, sized to her, with springs baked into every exported clip. Her limbs and muscle helpers keep their weights, and a left/right pair never shares a vertex at her midline (ADR-0082).
- Arms brought down from the T-pose must not swell the shoulders beyond what the source rig does on its own body (open: R-19).
- Soft tissue visibly moves in a jumping jack (glutes and belly about 1 cm, breasts about 3 cm). It uses at most four influences per vertex, and a looping clip does not snap the springs back each cycle (ADR-0082 amendment 1).

## Skeleton editing for beginners (owner requirements, 2027-01; ADR-0083)
- Someone with no Blender knowledge can build and fix a skeleton with the mouse alone. A left-click places a joint centred in the model and a second click finishes the bone, with a preview line. Clicking an existing joint connects to it, and drawing can continue from any joint.
- A modifier+drag (Alt, which does not clash with the camera) moves every bone end at a joint, branching joints included. It keeps the hierarchy, never joins unrelated joints that are merely close, and highlights the joint and its bones.
- Draw spine takes two clicks and a bone count. The result is a connected chain of equal bones that is straight from the front (exactly vertical when the clicks are near vertical) and follows the body's curve from the side (ADR-0083 amendment 1). By default it runs along the back at a constant distance from the back skin; it can also sit in the centre of the body (amendment 2).
- Works on drawn, imported and fitted skeletons. Each edit is one undo step and Esc cancels. Orbit, pan and zoom are unchanged. Instructions are on screen, and connections survive save and reload.
- A drawing tool is never on without working: turning it on leaves Pose mode, Weight paint and corrective sculpt (and says so), and entering those modes turns it off. Deleting bones never leaves a constraint or pose driver reading a missing bone (ADR-0083 amendment 3).

## Motion files (owner requirement, 2027-01; ADR-0084)
- Motion files have one standard home: every motion the Retarget tab loads is kept in the motion library, and the original file is not changed. Browse… opens there. Loading the same file again keeps no second copy.
- The user chooses where the motion library is (any folder, for example the one their motions are already in). The choice is kept between runs; until they choose, it is the `motions` folder of the user data folder (ADR-0084 amendment 1). The library's motions are listed in the Retarget tab, and one click loads one (amendment 2).

## Connecting and naming a rig (owner requirement, 2027-01; ADR-0085)
- A beginner can fix a hand-made rig in Studio. They can change a bone's parent without moving it (Inspector list, or click the bone and then its parent), and say which body part a bone is (VRM humanoid name, one bone per name), so motions retarget onto any bone names. Each change is one undo step.

## Motions that fit a hand-made rig (owner report, 2027-01; ADR-0086)
- A retargeted motion faces the same way as the character whatever way its foot bones run, and the torso and head stay upright at rest when the motion file has a misplaced spine, neck or head joint.
- A body with no rib geometry can get a ribcage read from its shape in one step, so the chest follows the spine and not the arms.
- A foot rigged for a high heel (ankle to heel, heel to shoe tip) follows the motion's foot without twisting and keeps its shoe's pitch (ADR-0087).
- Collarbones keep the character's own rest direction in a retargeted motion, and breasts, buttocks and belly can get spring bones in one step from the Skin panel (ADR-0088).
- The opening between the legs parts a little when the thighs spread and stays shut when walking, added in one step from the Skin panel without changing the weights (ADR-0089), or by two bones the rigger draws there, which scale sideways from the thighs and replace the shapes (ADR-0090).
## Success metric (headline)
A non-expert rigs a never-seen model (humanoid, vehicle or creature) in < 10 minutes and exports a file that loads correctly in at least 3 target applications (§5.5).
