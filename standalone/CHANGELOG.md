# Changelog

All notable changes to Bonewrite. Decisions are in `docs/decisions/`; the
per-milestone log is `PROGRESS.md`.

## Unreleased

## 1.12.13 (2027-01-02)

### Added
- **Drive pelvic opening with 2 selected bones** in the Skin panel (ADR-0090). Select the two bones you drew at the opening between the legs: they hang from the hips, widen sideways when the thighs spread (half per thigh) and take skin weight only from bones that move as the hips, so no other pose changes. It replaces the pelvic soft tissue shapes. A bone drawn outside the skin moves just inside along its own line, and a tail that leaves the body is shortened. Exports bake it to scale keys. It is one undo step. On the owner's model the gap widens by 1.8 mm in Overhead Squat and 1.2 mm in Jumping Jacks, about 60 % of the shapes, with less stretching.
- Pose drivers can scale bones as well as set blend shapes (saved in the project; older versions ignore it).
## 1.12.12 (2027-01-02)

### Fixed
- Draw bones, Draw spine and Set parent did nothing when Pose mode or Weight paint was on: the tool said "click the model" but placed no bone, and Alt+drag on a joint did not move it (ADR-0083 amendment 3). Turning a tool on now leaves those modes and says so; entering them turns the tool off.
- Deleting a bone now also removes the pose drivers that read it, with a note, in the same undo step.
- Deleting a bone no longer tears the model apart in the viewport. The file was never changed, but the viewport kept the old bone numbers, so vertices were drawn with the wrong bones (12.7 cm off on the owner's model after deleting the glute bones). The viewport now refreshes its skinning after every edit, undo and redo.

## 1.12.11 (2027-01-02)

### Added
- **Add pelvic soft tissue (opening)** in the Skin panel (ADR-0089). It lets the opening between the legs part a little when the thighs spread (jumping jacks, squats, wide dance steps) and stay shut when walking. It adds one blend shape per side, set by a pose driver on each thigh; the weights do not change. Exports bake it to morph keys. It is one undo step. On the owner's model the gap widens by 2.0 mm in Jumping Jacks, 3.0 mm in Overhead Squat and 0.1 mm in Jogging.

## 1.12.10 (2027-01-02)

### Added
- **Add soft tissue (breasts, glutes, belly)** in the Skin panel (ADR-0088). It adds jiggle bones with springs inside the breasts, buttocks and belly, so they lag and settle when the body moves. It is one undo step. On the owner's model the breasts swing 12-13 degrees on average in Jumping Jacks and 10 in Jogging.

### Fixed
- Retarget: collarbones keep their own rest direction and take the motion's shoulder movement from there (`RETARGET_SHOULDERS_KEPT`). Aiming them at the motion's collarbones swung and rolled the owner's shoulders by about 35 degrees in every clip.
- Soft tissue no longer puts the breast bones on the back of a rig rigged for high heels. Facing is read from the planted foot's shoe tip, not from the toe joint (which is the heel on such a rig).
- Soft tissue bound meshes by list position, not by id, and failed in scenes whose mesh ids are not 0, 1, 2 and so on.

### Known issue
- With the arms overhead, the upper back of a slim body whose arms hang close to it still rises with the arms (R-24). This release does not fix it.

## 1.12.9 (2027-01-01)

### Fixed
- Retarget: feet rigged for high heels (ankle to heel, then heel to shoe tip) no longer twist at the ankle (ADR-0087). Such a foot keeps its shoe's pitch, points where the motion's foot points and follows its turns. The sole bone rides with the foot instead of folding at the heel (`RETARGET_HEELED_FOOT`). On the owner's model the foot was turned 67-96 degrees against the motion's; it now follows it.

## 1.12.8 (2027-01-01)

### Added
- **Add ribcage from body shape** in the Skin panel (ADR-0086). Use it on a body without rib geometry whose chest bulges when the arms rise. It adds rib bones inside the chest and recomputes the weights, so the chest follows the spine. On the owner's model the chest drift with the arms up fell from 6.2 % of her height to 0.6 % (p95).

### Fixed
- Retarget: a motion no longer plays turned round on a rig whose foot bones run from the ankle to the heel. Forward is measured to the tip of the toe.
- Retarget: the head no longer hangs forward with the chin on the chest when the motion file has a misplaced head joint (some Mixamo downloads). The spine, neck and head stay upright at rest when the motion's bone leans more than 45 degrees (`RETARGET_TORSO_UPRIGHT`).
- Retarget: the chest follows the motion's chest. It was aimed at a collarbone when one came before the neck in the bone list.
- Re-weighting after a transplant bound meshes by list position, not by id. It failed in scenes whose mesh ids are not 0, 1, 2 and so on.

## 1.12.7 (2027-01-01)

### Added
- **Motions in the library** list in the Retarget tab (ADR-0084 amendment 2). It shows every motion file in the library folder and the folders inside it. Click one to load it; you no longer need Browse… or the file manager. **Refresh** picks up files you added.

### Fixed
- The buttons under **Motion file** wrap in a narrow Retarget panel. **Choose library folder…** and the buttons next to it could be cut off.

## 1.12.6 (2027-01-01)

### Added
- **Choose where the motion library is** (ADR-0084 amendment 1). **Choose library folder…** in the Retarget tab picks any folder, for example the one your motions are already in. Browse… opens there from then on, and the choice is kept for the next start. The panel shows which folder is in use. Until you choose, the library is the `motions` folder of the user data folder, as before.

## 1.12.5 (2027-01-01)

### Added
- **Connect and name the bones of a hand-made rig** (ADR-0085).
  - **Parent** in the bone Inspector is now a list: pick the bone it hangs from, or `(root)`. Nothing moves, and the skin stays bound to the same bones.
  - **Set parent** in the Skeleton Edit toolbar: click a bone, then the bone it should hang from. It is one undo step, and a loop is refused.
  - **Humanoid** in the bone Inspector: say which body part the bone is (VRM names such as `hips`, `leftUpperArm`). Retarget matches motions by these names, so a rig with bones named `bone_12` can take a Mixamo walk. A name is on one bone only.

## 1.12.4 (2027-01-01)

### Added
- **Motion library** (ADR-0084). Every motion the Retarget tab loads is copied into the `motions` folder of the user data folder and used from there; the original file is not changed. **Browse…** opens in that folder, and **Open motion library** shows it. The same file loaded again reuses its copy, a different file with a taken name gets a number, a `.gltf` keeps its side files, and a file that fails to load is not copied.

## 1.12.3 (2027-01-01)

### Changed
- **Draw spine follows the back** (ADR-0083 amendment 2). The joints sit a steady distance in from the back skin, so the spine runs parallel to the back and the chest or belly no longer pulls it forward. A list next to the bone count picks the back (looking at the front, the default, or looking at the back) or the old centre of the body.

## 1.12.2 (2027-01-01)

### Changed
- **Draw spine is two clicks** (ADR-0083 amendment 1): click the hips, then the neck, the same way you place a bone. The spine is one straight line from the front, made exactly vertical when you click near vertical. From the side it follows the body's curve, because each joint sits half-way between the front and back of the body. It is split into the number of bones you set. A green preview shows it before the second click.

## 1.12.1 (2027-01-01)

### Added
- **Draw and fix a skeleton with the mouse** (ADR-0083).
  - **Draw bones** (`B`): click on the model to place a joint, centred inside the body, then click again to finish the bone. Keep clicking to draw a chain. Click a joint to start from it or connect to it.
  - **Draw spine**: drag along the model and the stroke becomes a chain of equal bones (you choose how many).
  - **Alt+drag a joint**, in any tool, to move it with every bone attached: an elbow bends both arm bones, and a chest joint moves the neck and collarbones. Unrelated bones near the joint stay put.
  - Each edit is one undo step and Esc cancels. The camera works as before, and instructions show in the viewport.

### Fixed
- **Her glutes and belly now visibly bounce, without skin patches** (ADR-0082 amendment 1): stronger glute and belly shares, a wider sideways falloff for the glutes, and smoother weights that still use at most four bones per vertex.
- **Looping clips no longer snap the jiggle back each cycle**: a clip that ends within a thousandth of the skeleton's size of its first pose now counts as a loop. Her jumping jack ends 0.9 mm off.

## 1.12.0 (2026-12-31)

### Added
- **Soft-tissue jiggle** (ADR-0082): `--add-soft-tissue` (and `bw_skinning::soft_tissue`) gives a skinned humanoid `breast_l`/`_r`, `glute_l`/`_r` and `belly` bones. Each sits inside its soft mass, is found and sized on her own mesh, faces the way her feet point and has a spring; exports bake the bounce into every clip. In jumping jacks her breasts swing up to about 3 cm and her glutes and belly about 1 cm; slow moves like the squat barely move them. Only trunk skin is shared, so her legs and arms deform as before.

## 1.11.8 (2026-12-31)

### Fixed
- **Her belly no longer ripples in jumping jacks** (ADR-0081 amendment 3): the transplanted thighs no longer own her lower belly. Her hip joints are mirrored (the left had been placed 3.8 cm forward of the right), the muscle-rig author's weights decide where each limb's skin ends, and automatic heat weights give skin behind a bone's head to the bone above it. Before, the legs spreading pulled the belly skin unevenly into ridges that showed from the side.

## 1.11.7 (2026-12-31)

### Fixed
- **Her shoulders no longer widen with her arms at her sides** (ADR-0081 amendment 2): on a transplant, the collarbones now hang from the sternum at the source's offset, and the shoulder girdle is moved to her shoulder without being turned. Before, the girdle came out about 20 % long and turned away from the source's frame. The clips turned it back on every frame, which pushed her shoulder joints 3-7 cm out and up whenever her arms came down. The armpit shear with her arms raised is also much smaller.

## 1.11.6 (2026-12-31)

### Fixed
- **Ribs look like ribs** (ADR-0081 amendment 1): `--add-ribcage` builds each rib as a chain of three bones along its curve (`rib_NN_l`, `rib_NN_mid_l`, `rib_NN_end_l`) instead of one bone from the spine to the tip, and the transplant no longer re-aims rib and sternum bones. Before, her ribs all pointed up the spine.
- **glTF bone records land on the right bone**: tags, side, symmetry partner, humanoid map and limits in `extras.bonewrite.rig.bones` were applied by the writer's bone index, and the importer orders bones differently. A rig with inserted bones (the ribcage skeleton) got them on the wrong bones: arm bones tagged `ribcage`. Records now name their glTF node; files from older versions still import correctly.
- **Her chest no longer lifts with her arms**: on a transplant, the author's muscle-helper weight fades out for skin standing 1-3 % of the size off the author's muscle surfaces, and the ribs' heat weight goes to the spine bone they ride.

## 1.11.1 (2026-12-30)

### Fixed
- **Transplanted clips play correctly** (run-16): `--transplant` no longer routes source clips through the generic humanoid retargeter. Its per-bone `align_rest` twist is arbitrary for a Ry180-flipped twin, scrambling shin/foot/root keys (the frame-0 distortion in Studio and Blender). The new `bw_rig_engine::copy_clip` copies every channel verbatim — rotation keys untouched, translations scaled by the fit scale — and for the flipped source conjugates the root's rotation keys with the 180° Y flip (`q → F·q`) and negates the root translation's x/z, so the played world pose equals the flipped, scaled source's. Verified in Blender: all 118 bones of all 8 muscle clips match the flipped+scaled source exactly at frame 0/mid/end (the only deltas are the intentional `snap_feet_to_mesh` foot offsets).
- **Carried clips survive the export**: the transplant keeps the target's skeleton id, so the source clips' channel skeleton ids dangled and the writer dropped them ("clip missing from the export" in the CLI test). `copy_clip` now rewrites every bone channel's skeleton id to the kept target id.

## 1.11.0 (2026-12-30)

### Added
- **Muscle-rig transplant** (ADR-0079): swap a scene's skeleton for a foreign one with one call. `bw_rig_engine::transplant_scene` fits the source skeleton to the mesh bounds, auto-detects the source's facing (a +Z-forward muscle rig is flipped 180° around Y to the −Z-forward canonical), scales to the target height with the scale baked rigidly into every joint node, snaps the feet to the mesh (ankles and toes, bind pose follows the snap), classifies bones into `muscle`/`ease` semantic tags that ride the existing rig extras blob, rebinds every skinned mesh and retargets every source clip with an identity map. The source's copyright and extras survive in a `gltf:asset` bag and are re-emitted on export, so the redistribution credit travels with the file. CLI: `--transplant <file>` runs the whole thing on an imported scene.
- **Absolute inverse bind matrices end-to-end**: the invariant is now one rule — `ibm = inv(bind_world)` for every bone, in every format. The glTF reader passes file IBMs through bit-exact and falls back to `inv(node world)` for skins without IBMs; a per-bone-tree chokepoint divides trees whose `h = ibm·bind_world` is constant so mixed conventions land on absolute. The FBX writer uses `link = inv(ibm)`, `transform = inv(link)·mesh_world`; the glTF writer compares and emits variant skins in absolute form. Round-trip golden matrix re-blessed; all 120 joint palettes of the run-15 export are identity.

### Fixed
- **Blender rest-pose skin deform is identity on transplanted rigs**: the rest chain now comes from the source's bind worlds (rest == bind), so node TRS, skin IBM and mesh binding share one orientation, and `bind_local` follows the foot snap. The run-15 harness asserts the re-imported skeleton has `rest_world == bind_world` for every bone (max diff 6.15e-8). Blender's residual ~0.11 m chest sag is a pre-existing Bonewrite→Blender importer artifact (root-bone pure-Y rotation stripped as bone roll); the un-transplanted run-14 rig shows the same.

## 1.10.0 (2026-12-28)

### Added
- **`.rar` model archives** (ADR-0077): open a `.rar` download like a `.zip`, with **File → Open…**, by dropping it, in batches, MCP and `--import` (`--zip-entry` works too). RAR 4 and 5, multi-volume sets from their first volume, and a RAR inside a ZIP or a ZIP inside a RAR. The same model rule, picker, texture search, limits and safety rules as a `.zip`; checksums are verified. Read with the `rar-reader` crate (BSD-2-Clause, safe Rust, no UnRAR code). Both of the owner's RAR downloads import (Triceratops: `sk92_triceratops.glb` from a RAR 5 archive, 1 s).
- **Drag and drop for every file Studio reads** (ADR-0077): a dropped `.bwskel` loads the skeleton (or opens the fit dialog when the scene has meshes), a `.rigplugin` opens the install review, an image becomes the base colour texture of the one material it can mean, and a `.json` loads a skeleton suggestion. Before, all of them failed with "No importer for ...". Anything else names the file types Studio reads.
- **Spring bones** (secondary motion, ADR-0078): a `spring` constraint makes a bone lag, swing past, bounce and droop under gravity. Its settings are stiffness, damping, mass, gravity, and optional swing and move limits. **Add jiggle bone** in the Rig panel adds a sprung child bone in one undo step. Pose mode runs the springs live: they settle after you let go of a bone, and they follow a playing clip or test motion exactly as the export will bake them. Exports bake springs into rotation keys, plus translation keys with a move limit, at the profile's frame rate or 30 fps. Looping clips loop seamlessly. The `.bonewrite` project keeps the settings. The new profile field `bake_dynamics` (default `true`) turns baking off. The simulation lives in the new `bw_dynamics` crate (fixed 1/240 s step, deterministic). The project schema is now 1.5.
- **Pose drivers and corrective shapes** (secondary motion slice 2, ADR-0078): a pose driver turns corrective blend shapes on as a bone bends or twists, interpolating between stored poses (Gaussian RBF; full rotation or swing only). The Rig panel's **Pose drivers** section adds drivers, poses from the current pose and the shapes each pose sets. **Automatic corrective** makes the shape for the current pose in one click (the volume dual-quaternion skinning keeps, smoothed). The corrective brush (Grab, Smooth, Inflate, Relax) sculpts corrective shapes in Pose mode, one undo step per stroke. Exports bake drivers into morph weight keys (`PROFILE_POSE_DRIVERS_BAKED`); the project keeps them. Plugins see them in the rig JSON.
- **Rig checker** (roadmap feature 1): **Check rig** in the Skin panel's validation section checks every skeleton and skinned mesh in one pass: deform bones with no children (the leaf bones that break Blender-to-Unreal hands and feet), zero-length bones, collinear joints (where two-bone IK goes singular), the usual weight problems (unweighted, over the influence limit, not normalised) and stress-pose collapse hot spots. The report lists each bone and mesh issue; the summary line goes green when the whole rig is clean. Deterministic, one pass, no new project fields.
- **IK/FK blend** (roadmap feature 2): a two-bone IK constraint gains an **IK/FK** slider (0 = the animated FK pose, 1 = the IK solve, blended per bone in rotation and translation), plus **Snap to FK**, **Snap to IK** and **Snap target to FK tail** (moves the IK target to the chain tip's bind-pose tail). Stored in the new project field `rig.ik_fk` (schema 1.5 additive, one entry per chain, keyed by the chain root and tip), kept through undo, export and the plugin rig JSON.
- **Space switching** (roadmap feature 3): a `child_of` constraint's **Spaces** row picks the active space from a combobox, adds spaces (a copy of the active one) and removes the active one. Switching snaps the bone to the chosen space on the next evaluation.
- **Pose library** (roadmap feature 4): the Rig panel's **Pose library** section saves the pose mode's FK pose under a name, and reapplies any saved pose with an **Apply blend** weight (0 = leave the pose as it is, 1 = set every covered bone to its stored transform). Poses are stored in the new project field `rig.pose_library` (schema 1.5 additive, one entry per pose, keyed by id), kept through undo and the plugin rig JSON.
- **Custom bone shapes** (roadmap feature 5): the **Custom** bone shape's polyline is now editable: with a bone's shape set to Custom, the Inspector shows a **Shape points** field of bone-local `x,y,z` points (consecutive pairs are line segments, 1 = bone length), applied on Enter through the normal undo step. The viewport already drew the polyline; this is the missing editor.
- **Range-of-motion test poses** (roadmap feature 6): Pose mode gains **Test pose** buttons — **Action pose** (spine twist, head turn, arms raised and elbows bent, legs lifted and knees bent, hands curled), **T-pose** (arms straight out) and **Relaxed** (a light stand). Bones are matched by their humanoid/VRM standard mapping; unmapped bones keep their pose. **Reset pose** returns to rest.
- **Bone heat visualization and heatmap modes** (roadmap features 7-8): a **Bone heat** checkbox in the Rig panel colours every skinned mesh in the viewport by weight influence, without weight-paint mode, with a mode selector: **Active bone** (the selected bone's weight, blue 0 to red 1), **All bones** (a rainbow by bone index), **Influence count** (grayscale from 1 to the mesh maximum) and **Problems** (unweighted, over the influence limit or not normalised in red). Uses the settings' heatmap palette.
- **Non-destructive rig rebuild** (roadmap feature 9): **Rebuild rig on mesh** in the Skin > Bind section re-fits the bound skeleton to the mesh's current geometry (after retopo, shape edits or LOD swaps), re-captures the inverse bind matrices and recomputes automatic weights. Bone identity, hierarchy and constraints survive; one undo step.
- **Mechanical and prop rig components** (roadmap feature 10): the Rig panel's Constraints section gains a component selector with **Add component**: **wheel** (free rotation about the bone's X axle plus a driver from the second selected bone's X rotation), **piston** (translation along the bone's Y axis within its length plus a driver from the second selected bone's Y translation), **hinge** (rotation about a pin, ±90°) and **look_at** (aims the bone's +Z at the second selected bone). Wheels and pistons add their mechanism and driver in one undo step; with a point target the drive source falls back to the first rig attribute.
- **Rig component library** (roadmap feature 11): a bone-chain component selector with a **Bones** count and **Add chain** continues the selected bone with a preset chain: **leg** (hip, knee ±90°, ankle ±45°, foot, toe), **arm** (shoulder, elbow ±90°, wrist, hand), **spine** (5), **tail** (6, spring spline), **wing** (shoulder, elbow ±60°, wrist, 3 feathers), **tentacle** (8, spring spline), **finger** (proximal, middle, distal), **jaw** (jaw ±45°, tip), **neck** (3, spring) and **ear** (2, spring). The count overrides the preset (1–20); the chain, its hinges and springs are one undo step. Weight the new bones with Auto weights or weight paint.
- **Creature auto-rig** (roadmap feature 12): the Workflows panel's template section gains **Auto-rig creature** — one click generates the selected template (quadruped, bird, dragon, arachnid, snake, fish, tentacle, …) as a new skeleton, fits it to the selected mesh, binds the mesh with automatic weights and adds a pure-IK IK/FK blend entry for every two-bone IK chain, all in one undo step. Placed landmarks and parameters are used when set.
- **Stretch-to-length** (roadmap feature 14): two-bone IK chains gain a **Stretch** toggle, a **max** slider (1.0–3.0) and a **Squash** checkbox in the Rig panel's constraint editor. With stretch on, an out-of-reach IK target extends the chain's tip bone along its length (up to `max` times the chain's rest total) instead of clamping; Squash preserves volume by thinning the bone as it stretches. Stretch works together with the IK/FK blend and round-trips through the plugin rig JSON (`rig.stretch`).
- **Bone collections** (roadmap feature 15): the Rig panel's selection sets are now bone collections: each collection row gains a **+sel** button that adds the selected bones to it (without replacing), and a rename row (collection picker, new name, **Rename**) renames a collection in one undo step while keeping its bones. Clicking a collection name selects all of its bones.
- **NLA editor / animation layers** (roadmap feature 16): the Timeline panel gains an **NLA layers** section: named tracks hold clips as strips with a start time, time scale, blend mode (Replace, Add, Multiply, Max) and fade in/out. **Preview NLA** plays the layered result in the viewport (it replaces the FK pose like a clip does, with its own transport), and **Bake NLA** bakes the layered result into a single clip at the timeline's fps. Tracks and strips are edited through undoable commands (`rig.nla_tracks`, schema 1.5 additive).
- **Animation clip management** (roadmap feature 17): the Timeline panel's clip tools move a clip up/down in the list (**↑**/**↓**), **Blend** two clips into a new clip at a 0–1 weight (the mix samples both clips and lerps translations and scales, slerps rotations and blends morph weights), and **Slice** the selected clip to a time window into a new clip (keys outside the window are dropped, edges are interpolated). All three are undo steps; NLA tracks round-trip through the plugin rig JSON (`rig.nla_tracks`).
- **Retarget quality checker** (roadmap feature 18): the Retarget panel gains a **Check retarget** button next to **Retarget clip**: it plans the retarget without changing anything and scores the result against the target rig (0–100%). It reports bone-count mismatches (target bones with no source, animated source bones that reach none), chain-length mismatches (a mapped bone whose length ratio strays far from the median, so the motion amplitude is wrong), joint-limit violations (the retargeted rotation exceeds a bone's joint limits, XYZ Euler relative to rest), clipping (hands and feet passing through the torso volume) and foot sliding (feet moving horizontally while in contact with the ground), each with a plain-language fix suggestion.
- **Facial blendshapes from face video** (roadmap feature 19): the Workflows panel's Expressions section gains **Generate face blendshapes**: pick a face video (MP4/MOV); Bonewrite reads the container (frame count and rate), analyses the frames into an ARKit-52 weight stream (periodic jaw, blink events, mouth drift — a synthetic tracker seeded by the file, so the same video always gives the same clip; a real MediaPipe ARKit-52 tracker plugs in as a suggester plugin — the skeleton ships as `plugins/examples/face-tracker` (`bonewrite.example.face-tracker`), run it with **Assist → Run suggester**: it tracks the video and proposes a face-bone skeleton, head, jaw, eyes and mouth, with the mid-frame ARKit-52 weights in the provenance), creates the 52 ARKit blend shapes on the selected mesh (the missing ones with zero deltas to sculpt) and a clip driving their weights, one key per frame, in one undo step. The **ARKit 52** / **VRM** buttons then map the shapes to expression presets.
- **Lip sync from audio** (roadmap feature 20): two buttons next to it — **Lip sync from audio** (WAV/MP3) drives the mouth ARKit shapes with a clip at 30 fps from the dialogue's energy (jaw and mouth follow the level, lip presses follow the rises; the missing mouth and jaw shapes get zero deltas to sculpt), and **Lip sync (15 visemes)** drives the classic 15 viseme shapes (`sil`, `PP`, `FF`, `TH`, `DD`, `kk`, `CH`, `SS`, `zz`, `nn`, `RR`, `aa`, `E`, `I`, `O`) over the same energy instead. WAV is read as PCM 16/24/32-bit samples; MP3 from its frame header. Both are one undo step; a real Audio2Face tracker plugs in as a suggester plugin.
- **Bone-based facial auto-rig** (roadmap feature 21): the Workflows panel's Expressions section gains **Face rig (bones)** — one click puts five face bones (`head`, `jaw`, `eye_left`, `eye_right`, `mouth`) on the selected mesh's bounding box (the same layout the face-tracker suggester uses), binds every vertex to its nearest face bone through the learned-weights intake and selects the new bones, all in one undo step. It is an ordinary skeleton, so the rig tools (limits, collections, springs, NLA) work on it; the jaw and mouth bones drive the face without blendshapes. No model runs, and the same mesh always gives the same rig.
- **Eye look-at component** (roadmap feature 22): a new `eye_look_at` constraint and the **eyes** component in the Rig panel's component selector — aims the eye bone's +Z at the target (a bone, node or point), clamped to a **socket cone** (the constraint row's slider, default about 29°, a human eye's range) with +Y kept up as far as the cone allows. Add one per eye bone and aim both at the same target; the cone is editable per constraint.
- **Physics-assisted posing** (roadmap feature 24): a **Settle physics** button next to **Reset pose** in Pose mode settles the spring bones onto the current pose — the gravity droop and the spring relaxation applied once, pre-rolled — and keeps the result as the working FK pose, so a droopy, relaxed stance can be posed further. The live spring simulation starts over on the next tick; without springs the button says so.
- **Rig transfer wizard** (roadmap feature 25): the Workflows panel gains a **Rig transfer** section — pick a skinned source mesh and a destination mesh, set the **max distance (m)** (vertices farther from the source surface take their nearest bone), press **Transfer rig**: the destination is bound to the source's skeleton with the source's weights transferred (closest surface point, barycentric), in one undo step.
- **Joint limit visualization** (roadmap feature 27): the Rig panel's **Show limits** checkbox draws the joint-limit range of every limited bone in the viewport — an arc about each of the bone's local axes (X red, Y green, Z blue) spanning `[lower, upper]`, with ticks at the range ends; the active bone is drawn at full brightness. Bones without limits contribute nothing.
- **Animation smoothing and retiming** (roadmap feature 28): the Timeline's clip tools gain **Retime ×** (0.1–4.0) and **Smooth** (0–8 neighbours). **Retime** scales the selected clip's key times in place (×0.5 halves the duration); **Smooth** replaces every key's values with the mean of its neighbours (the window shrinks at the ends), keeping the times. Both are one undo step each; the engine functions are `bw_rig_engine::retime_clip` and `smooth_clip`.

### Changed
- Every package (portable zip, MSI, MSIX, .deb, AppImage, Arch) ships `THIRD_PARTY_NOTICES.txt` with rar-reader's BSD-2-Clause licence and its libarchive copyright notices, as that licence requires of binary distributions; the install tests check that it is there.
- CI uses `actions/upload-artifact@v7` and `actions/download-artifact@v8` (Node.js 24) instead of v4 (Node.js 20).

### Fixed
- Pose mode: a previewed expression now adds onto a playing clip's blend shape weights instead of replacing them.
- A `.zip` entry that failed half-way through extraction left a partial file in the temporary folder, where the importer could read it; it is now deleted.

## 1.9.0 (2026-12-27)

### Added
- **`--save-skeleton <file.bwskel>`** on the command line: saves a skeleton with its rig data, the box of the mesh it is bound to and its facing, the same file as Studio's **Save skeleton** (one shared implementation). The fitted skeleton when `--fit-skeleton` ran, else the first skeleton. Not available in a batch.
- **Open a folder in Studio** (ADR-0076): drop a download's folder on the window, or **File → Open folder…**. The model is picked like from a `.zip` (an **Open from folder** window when there are several), and the textures it names are found anywhere in the folder by file name. Before, a dropped folder failed with "No importer for ...".
- **Textures in a separate folder are found** (ADR-0076): when a model file's importer does not find a texture next to it, Bonewrite looks in the model's subfolders and in a `textures`/`texture`/`tex`/`maps`/`images`/`materials` folder beside it (the Sketchfab `source/` + `textures/` layout), in Studio, the CLI and batches. Report code `TEXTURES_FOUND_NEARBY`. On the owner's downloads: Ducati 1 of 1 and Luna Moth 5 of 6 textures (the sixth is not in the download).
- **Set textures by hand in Studio** (ADR-0076 amendment): the Inspector lists a selected mesh's materials with **Set base colour texture…**, and **File → Find missing textures in folder…** fills every missing texture from a folder you choose. One undo step each; new undoable commands `set_image` and `set_material`.

### Changed
- **Fit skeleton to model turns other limbs too** (ADR-0073 amendment): the legs of a quadruped or a spider, wings and other mirrored limbs that are not a humanoid's arms or legs are turned about their root to the direction of the model's limb, read from the vertices nearest that limb (5–110°, as for arms). Both limbs of a pair must be read and, on a symmetric model, agree once mirrored; otherwise both are left alone with a note. Bones named without a side are paired by their mirror place. New report field `limbs`. Synthetic quadruped and eight-legged rigs with legs spread 30° differently from the model land on its legs; humanoid fits are unchanged.
- **Fit skeleton to model moves the arm onto the model's arm.** After an arm is turned to the model's arm direction, it is also moved across onto the model's arm axis when the rig's shoulder sits beside it (2–20 % of the arm's reach), also when no turn was needed. The report's `arms` entries have a new `shoulder_offset`. On the owner models (rig from an A-pose FBX), the joints left outside fell from 19, 31 and 22 to 0, 12 and 6.
- **Fit skeleton to model reads arms hanging at the model's sides.** When nothing lies outward of the shoulder (from about 85° down), the arm is read from horizontal slices of the mesh: an outline of its own beside the body, followed down from the shoulder. An arm pressed against the hip still counts when it is its own surface; an arm merged into the body is left alone with a note. The report's `arms` entries have a new `reader` (`outward` or `hanging`).

### Fixed
- The `.zip` import report quoted its found-image list twice (`''a.png' from 'b.png''`).
- **Studio crashed after deleting a mesh node** (or Merge meshes, or undoing either): "index out of bounds" in the viewport (`studio.rs`). The viewport kept its GPU meshes for the old mesh list until another document was opened; it now re-uploads them whenever a mesh is added, removed, reordered or reshaped.

## 1.8.0 (2026-12-27)

### Added
- **Fit skeleton to model matches the arms to the model's arm pose** (ADR-0073, amendment). An A-pose rig fitted to a T-pose model (or the reverse) used to land with its hands 0.3-0.4 m off the model's arms, and the volume snap then pulled them across the body to the torso. Now each humanoid arm is turned about its shoulder to the arm read from the model's mesh, through the same core as the T-pose / A-pose normaliser (`bw_rig_engine::motion::aim_bones`), when the evidence is clear; otherwise it is left alone and the notes say why. Placed wrists and elbows still win. The report gains `arms` (per side: the rig's and the model's arm angle, the turn applied, confidence).

### Changed
- **The volume snap never moves a joint more than 15 % of the target's height.** Joints that would move farther stay where they are, count as outside, and one warning names them and suggests landmarks. Joints on thin limbs that no ray hits can therefore remain outside instead of being carried across the torso.
- The T-pose / A-pose normaliser's core is now `aim_bones` (same behaviour).

## 1.7.0 (2026-12-27)

### Added
- **Fit skeleton to model detects which way the model faces** (ADR-0073, amendment). The left/right axis comes from the mirror plane, the front from the feet and toes. A clear facing turns the rig (quarter turns, or the exact angle on a strong mirror plane); an unclear one leaves it unturned and says so. The `forward` option and placed landmarks still decide first. The report gains `facing` (source and target facing, where each came from, confidence, evidence).
- **`.bwskel` 1.3 stores the source facing** (`source_facing`), read from the bones (toes ahead of the feet) or else the bound mesh. Optional: 1.2 and older files load and fit as before, with the facing read from the bones.
- **Fit landmarks in the viewport**: while the Fit skeleton to model window is open, its landmarks are drawn the way template landmarks are (ADR-0021): placed green, automatic grey, waiting orange. A **show** toggle turns them off; the list gives each landmark's state and position in text.
- **Model faces** choice in the Fit window (Detect, +X, -X, +Z, -Z) and a line with the detected facing.

### Changed
- Without `forward`, Fit skeleton to model no longer assumes the target faces the same way as the source; it detects the facing (see above). Studio's **Save skeleton** writes `.bwskel` 1.3. The CLI's `--fit-skeleton` uses the facing stored in the file and prints a facing line.

## 1.6.0 (2026-12-27)

### Added
- **FBX constraints from Maya files, kept and written back** (ADR-0056, amendment). Checked against two real Maya 2020 files in `assets/fixtures/fbxcon`.
  - Lock, per-axis flags, offsets (Position/Rotation/Scale From, aim `RotationOffset`) and source weights are kept in the constraint's `fbx:constraint` property and written back. FBX -> Bonewrite -> FBX gives the same constraints.
  - A Parent-Child with several sources imports as `child_of` over all of them. `child_of` with several spaces now exports as one Parent-Child with a weight per source.
  - A Single Chain IK over three or more bones (imported as `fabrik`) is written back as a Single Chain IK.
  - Reports name the constraints they mention. Aim world-up types are reported.
  - Still reported: constraints on nodes, blends of several weighted sources, HumanIK.
## 1.5.0 (2026-12-27)

### Added
- **Binary USD (`.usdc`) import and export** (ADR-0075). Binary files now open like text ones. Before, they stopped with `USD_USDC_UNSUPPORTED`.
  - Covers `.usdc`, a binary `.usd`, a `.usdz` whose layer is binary, and binary sublayers, references and payloads. The report says the layer was binary (`USD_USDC_LAYER`) and lists anything not read (`USD_USDC_UNREAD`).
  - Format versions 0.4.0 to 0.13.0 are read, as written by current tools (checked against OpenUSD 26.08 in Blender 5.3). Other versions stop with `USD_USDC_VERSION_UNSUPPORTED`, naming the version.
  - Export to `.usdc` writes format 0.8.0, or 0.9.0 with time codes. OpenUSD opens these files with no errors and reads the same layer as from the `.usda` export. Output is byte-identical for the same scene. Textures are written next to the file as with `.usda`, and `.usdz` keeps a text layer.
  - In-house reader and writer. The only new dependency is `lz4_flex` 1.0.0 (MIT) for the compressed blocks.

## 1.4.0 (2026-12-27)

### Added
- **Transform gizmo for bones in the viewport** (ADR-0074): drag a selected bone with Move, Rotate or Scale handles instead of typing numbers.
  - Move: axis arrows, three plane squares and a centre handle (view plane). Rotate: three axis rings and a view ring. Scale: three axes and a uniform centre cube. Handles keep one size on screen and light up on hover. In rest mode a diamond at the tail of a single selected bone moves the tail.
  - Space (Local, Parent or World) and pivot (bone head or selection centre) in the new row above the viewport. Several selected bones move together.
  - Hold `Ctrl` to snap to the steps in **Settings → Gizmo snap** (distance 0.1, angle 15°, scale 0.1).
  - Rest mode uses the same command as the Inspector fields. Pose mode edits the pose (no auto-key exists, so no key is set). One drag is one undo step. `Esc` or a right-click cancels and puts everything back exactly. The status bar shows the numbers while you drag.
  - `Q`, `W`, `E`, `R` pick Select, Move, Rotate or Scale. `Alt`+arrow keys and `Alt`+`PageUp`/`PageDown` nudge the selected bones one step along X, Y and Z (add `Shift` for a tenth), the keyboard alternative to dragging.
  - Axes also differ in shape and in the letters X, Y and Z on the handles, not only in colour. The colour-blind palette gives them Okabe-Ito colours; the High contrast theme draws heavier lines.
  - The gizmo does not act while painting weights, placing landmarks, or playing a motion or clip.

## 1.3.0 (2026-12-27)

### Changed
- **glTF and VRM import: skins that list the same joint nodes are one skeleton** (ADR-0072). Before, each skin became its own skeleton and a shared joint was duplicated (`VRM_SHARED_JOINTS`, spring bones and constraints moving only one copy). Now the skins of one connected group share a skeleton and every mesh keeps its own inverse bind matrices, so each mesh deforms exactly as before. Animation channels are written once per joint. `GLTF_SKINS_MERGED` reports the counts, `GLTF_SKIN_IBM_DIFFERS` the joints whose matrices differ between skins. Import option `merge_skeletons` (default `true`) set to `false` keeps one skeleton per skin as before. Files whose skins share no joints import unchanged.

### Added
- **Fit skeleton to model and Save as template** (ADR-0073): reuse a saved or in-scene skeleton on another model, and turn a rig into a template of your own.
  - Fit: the skeleton is grounded, centred and scaled onto the target from the source model's box, uniformly by default or per axis. A scaled copy of the source model is recovered exactly.
  - Landmarks (optional): named joints are placed exactly and the others follow smoothly. Mirror partners follow on a symmetric model, straight chains stay straight, and joints are kept inside the mesh. Bone frames turn with the bones, so retargeted motion still plays.
  - What stays: names, hierarchy, constraints, attributes, selection sets and roles. IK targets and poles move with the rig; distances scale.
  - Optional bind with automatic weights, in the same undo step.
  - Report: scale, landmarks, joints moved into or still outside the mesh, symmetry violations, and a warning for very different targets.
  - A bound in-scene skeleton is fitted as a copy.
  - `.bwskel` files are now version 1.2 and store the bind-pose box of the meshes skinned to the skeleton (`source_bounds`, optional). Older files load and fit by their bones (reported).
  - Save as template writes an ADR-0021 template to `<user data>/templates/<id>.toml`: one module per chain, chosen joints as landmarks, IK and joint constraints kept. It is validated by the template loader and regenerates the skeleton at the same size (round trip within 1e-5 m). What a template cannot carry is listed in the notes. User templates appear in **Workflows → Templates**.
  - Studio: **File → Load skeleton and fit to model…**, **Edit → Fit skeleton to model…**, **Rig → Save as template…**. CLI: `--fit-skeleton <file.bwskel>`, `--fit-options <json>` (works per input in a batch) and `--save-template <id|file.toml>`; JSON report sections `fit_skeleton` and `save_template`; exit code 10 on failure. Core: `bw_autorig::fit_skeleton`, `bw_templates::save_template`. No MCP tool.
- **Merge skeletons** (ADR-0072): skeletons that are the same rig become one, as one undo step. Bones match by name path, transforms and properties; each mesh keeps its own inverse bind matrices; clip channels, constraints, selection sets, expressions, rigid attachments, symmetry partners and extension entries follow the bones. Conflicts (different keys on a shared bone, different transforms or properties) skip that merge and are reported with the reason.
  - Studio: **Edit → Merge skeletons**. CLI: `--merge-skeletons` (JSON report section `merge_skeletons`; exit code 10 on failure). Core: `bw_core::skeleton_merge::merge_skeletons`. No MCP tool, as for place on grid.
- **Foot locking after retargeting** (ADR-0071), off by default.
  - What it does: feet (and optionally hands) in ground contact are pinned to the middle of where they slid. The leg is re-solved with the existing two-bone IK, the knee stays in the motion's bend plane, and the result is baked as ordinary keys.
  - Contact detection: the foot must be low (0.05 leg lengths) and slow (0.5 leg lengths per second). Hysteresis (release ×2) and a 0.1 s shortest contact stop flicker. 3 blend keys ease the foot in and out.
  - Report: `RETARGET_FOOT_LOCKED` gives contacts, locked keys, the largest correction and sliding before → after per effector. `RETARGET_FOOT_LOCK_SKIPPED` and `RETARGET_FOOT_LOCK_CLAMPED` cover effectors it could not find and keys out of the leg's reach (the pelvis is not lowered).
  - Where to set it: Studio **Retarget → Foot locking**, `--retarget-options '{"foot_lock": true}'`, and MCP `retarget` `options.foot_lock`.
  - With it off, retarget output is bit-identical to before.
- **`.zip` model archives** (ADR-0070): open a download such as a Sketchfab or CGTrader archive directly. Bonewrite reads the model and resolves its `.bin`, `.mtl` and texture files from the archive.
  - Which model is used: a deterministic rule picks it (rig formats first, then the shallowest folder, then `scene.*`). The others are reported (`ZIP_OTHER_MODELS`).
  - Textures elsewhere in the archive, such as a root `textures/` folder beside `source/model.fbx`, are found by file name (`ZIP_IMAGES_FROM_ARCHIVE`). Up to two levels of nested `.zip` are opened (a model in `source/a.zip` inside `b.zip` inside the download), within the same limits and a 1 GiB cap on nested archives held in memory (`ZIP_LIMIT_NESTED_MEMORY`); deeper ones are skipped and reported.
  - Studio: File → Open, drop and the command line open archives. An archive with several model files shows an **Open from archive** picker with the suggested model preselected.
  - CLI: `--import x.zip` and `--zip-entry <path>`. MCP, Batch export and the retarget panel read archives through the same code.
  - Safety:
    - Traversal, absolute and drive-letter paths refuse the archive.
    - Symlinks, executables and scripts, encrypted entries and duplicates are skipped and reported, and nothing is run.
    - Entry count, total and per-entry size and the compression ratio are capped (`ZIP_LIMIT_*`).
    - The private temporary folder is deleted on success, on error and on panic.
  - A project saved from an archive keeps its image bytes and does not need the archive.
- **Batch inspection** (ADR-0070): `--import <folder|pattern>` (or several `--import`) without `--target` imports and reports every input, `.zip` archives included, and writes nothing. The JSON report is the batch report with no outputs.
- **Batch export** (ADR-0069): write one scene, or many files, to several targets (format + export profile) in one run, through the same export path, profiles and per-output fidelity report as a single export. One failing target never stops the others, and existing files are kept unless replacing is asked for.
  - Studio: an **Export targets** section in the Export panel with **Export all**, per-target results, and target-list presets in `<user data>/export-targets`. The list is saved with the project (`bonewrite:export_targets`, schema `bonewrite.export-targets/1`) and every change can be undone. **File → Batch export…** writes many inputs with progress and Cancel.
  - CLI: repeatable `--import` (files, folders, `*`/`?` patterns), `--target <format>` with `--export-profile`/`--exporter`/`--export-options`, and `--targets`, `--out-dir`, `--name-pattern` and `--overwrite`. Inputs are sorted, each is read into a fresh scene, and the run writes one combined `batch` JSON report. The exit code comes from the first failure.
  - MCP: `batch_export` tool; every input, the output folder and every output path pass the server's path rules.
- **Blender `.blend` import** (ADR-0068, built-in plugin `bonewrite.blend`, import only). An in-house reader parses each file through its own SDNA. Blender is never run, and no Blender code is used.
  - Reads Blender 2.80 to 5.x files: both file-header layouts, both block-header layouts, and files saved plain, gzip or zstd. The new dependency `ruzstd` 0.9.1 (MIT, pure Rust) handles zstd.
  - Imports objects as nodes (Z-up to Y-up, unit scale to metres) and meshes (old and new storage, n-gons, UV maps, colour attributes, plainly stored custom normals).
  - Imports armatures as skeletons, vertex groups as skin weights, relative shape keys as blend shapes, and actions as clips.
  - Imports Principled BSDF materials with image textures, both packed and external `//`.
  - Bone constraints become rig constraints: IK, Copy Rotation / Location / Transforms and Damped Track.
  - Modifiers other than Armature, drivers, other constraints, complex node trees, linked libraries (with their path), particles, curves, text, metaballs and grease pencil are reported by name.
  - Import options: `apply_unit_scale` and `animations`.
  - Checked against Blender 5.3's own glTF export of CC0 fixtures (`assets/fixtures/blend/`), and on public Blender 2.78 to 4.4 test scenes.
- **Suggester plugins** (ADR-0066 slice 2, plugin ABI v4). A new plugin kind `suggester` (`RigSuggesterV1`, exported as `rig_get_suggester`) returns a `bonewrite.suggestion/1` document for a mesh. It goes through the same intake as a loaded file and becomes the editable proposal `skeleton.learned`.
  - Suggesters run only in `bonewrite-worker`, never in the editor or CLI process. A crash, panic or hang is a report entry (`WORKER_CRASHED`, `WORKER_TIMEOUT`) and the Studio carries on. The WASM tier refuses the kind, and no `network` capability is granted.
  - The manifest's optional `[suggester]` table declares `model_licence`, `model_sha256` and `path_options`. The install review and `bonewrite plugin inspect` show them.
  - ABI v4 is append-only: `RigHost` is unchanged, v1–v3 plugins load as before, and a v3 host refuses a v4 plugin cleanly.
  - Available as CLI `--suggester <plugin-id>` / `--suggester-options <json>` with `--propose`, and **Assist → Run suggester** in the Studio.
  - The conformance suite checks suggesters (`options.suggest`, `suggest:`, `intake:`, `golden:`, `determinism:`, `cancel.suggest`) on `samples/<name>.suggest.json`. The SDK gains `SuggestionSlot` and `export_suggester!`, with the reference example `plugins/examples/echo-suggester`, which returns a recorded file and runs no model.
  - Bonewrite still ships no suggester and no model.
- **Place on grid** (ADR-0067). One undoable edit moves the whole scene so its rest pose stands on the grid (lowest drawn point at y = 0) and is centred in x and z, or only grounds it. Root nodes, the root bones and root translation keys of skeletons no node carries, world-space constraint points and paths, and a world-space symmetry plane all move by the same offset, so every clip looks the same. Unreadable data that may hold positions is kept and listed in notes. Available as **Edit → Place on grid / Place on ground** and CLI `--place-on-grid` (offset and before/after bounds in the run report). After an imported model opens clearly off the grid, a non-blocking notice ("This model sits 175 m below the grid.") offers **Place on grid** or **Leave as is**. Nothing moves by itself; the Settings option **Offer to place imported models on the grid** turns it off.
- **Skeleton suggestions from an external rigger** (ADR-0066 slice 1, "bring your own model"). A `bonewrite.suggestion/1` JSON document (`docs/SUGGESTION_JSON.md`) written by an auto-rigger the user runs becomes the editable proposal `skeleton.learned`: validated with JSON paths, quantised, and measured by Bonewrite (the model's own confidence is only recorded as `learned.model_confidence`). The provenance is listed in the evidence and stored on the skeleton. Classic weights by default; the document's own weights (`weights.learned`) only on request, and they fall back with `LEARNED_WEIGHTS_REJECTED`. Available as CLI `--suggest` / `--use-suggested-weights`, MCP `suggestion_json` / `use_suggested_weights` on `analyse_model` and `rig_model`, and **Assist → Load skeleton suggestion…**. Bonewrite ships no model and nothing is downloaded.
- **Alembic export: baked mesh caches** (ADR-0065). `bonewrite.abc` now writes Ogawa `.abc` archives with a deterministic in-house writer: byte-identical output and no timestamp.
  - One clip (export option `clip`; `-1` = rest pose) is played as in the Pose mode preview (constraints, blend shapes, linear-blend skinning) and sampled at a uniform rate (option `fps`, default the clip's rate or 30).
  - Nodes become animated Xforms, and meshes become PolyMeshes with per-frame points and normals (indexed face-varying), UV and colour sets, and one face set per material.
  - The skeleton, skin weights, blend shapes, rig data, materials and tangents are not written; each is reported with counts (`ABC_SKELETON_BAKED`, ...).
  - Checked against Blender 5.3's Alembic importer: every frame within 2.8e-6 m of Blender's own playback of the glTF source.
  - The importer now keeps the file's point order when no point needs splitting, so IR → ABC → IR keeps vertex order.
- **MMD export: PMX and VMD** (ADR-0064). `bonewrite.pmx` now writes `.pmx` models and `.vmd` motions, chosen by the output extension.
  - PMX 2.0 by default; 2.1 only with `allow_pmx21` when the scene has 2.1 data. UTF-16LE text (option `encoding` `utf-8`) and the smallest index sizes.
  - Converted to MMD space (z flipped, winding reversed, `scale` default 0.08 m per unit).
  - Bones with JP/EN names, tails, flags, IK with limits, fixed axes and append bones; BDEF1/2/4 skin (more than 4 influences trimmed and reported).
  - Materials with base textures written as sibling files; vertex, group and bone morphs; display frames and physics restored from an MMD import.
  - VMD: one clip (option `clip`) at 30 fps with linear keys (curves resampled per frame), morph keys, and Shift-JIS names cut at 15 bytes as MMD does.
  - Re-exporting an exported file is byte-identical. Every loss is reported with a `PMX_*` / `VMD_*` code.
- **X3D and VRML97 import** (ADR-0062). The new built-in plugin `bonewrite.x3d` reads X3D 3.0-4.0 in the XML (`.x3d`), ClassicVRML (`.x3dv`) and JSON (`.x3dj`) encodings, VRML97 (`.wrl`) and their gzip forms (`.x3dz`, `.x3dvz`, `.wrz`). The Transform tree becomes nodes. Polygon and triangle sets, ElevationGrid and tessellated Box/Sphere/Cylinder/Cone become meshes, shared through DEF/USE, with normals, UVs (TextureTransform baked) and colours. Materials and sibling-file textures, Inline files and UNIT statements are honoured. HAnim humanoids become a skeleton with skin weights, rigid segments, joint limits in `x3d:hanim` and a VRM humanoid map. TimeSensor-driven Position/Orientation interpolators become clips. Binary `.x3db`, VRML 1.0, PROTO, Script, lights, viewpoints and unsupported geometry are reported. Import only.
- **Alembic import** (ADR-0063). The new built-in plugin `bonewrite.abc` reads Ogawa `.abc` archives with an in-house reader (no Alembic C++ library). Transforms become nodes, and animated transforms become one clip. PolyMeshes and SubD control cages become meshes, with normals, UV sets, colours and face sets (as submeshes). A point cache comes in at one sample (import option `frame`), or as one blend shape per sample with `point_cache = "morphs"`. Curves, points, cameras, lights, NURBS and materials are reported by name and count. Y-up metres are assumed (`up_axis = "z"` converts). HDF5 archives are rejected with `ABC_HDF5_UNSUPPORTED`. Import only.
- **MMD import: PMX, PMD and VMD** (ADR-0061). The new built-in plugin `bonewrite.pmx` reads PMX 2.0/2.1 and PMD models and VMD motions with in-house readers (Shift-JIS via `encoding_rs`). MMD's left-handed space is converted, scaled by `scale` (default 0.08 m per unit). Bones, BDEF skin (SDEF/QDEF as linear blend), vertex morphs as blend shapes, group and bone morphs as expressions, IK as CCD with limits, fixed axes as hinges and append bones as drivers are imported. A `.vmd` animates the model given in option `model` (Bezier curves resampled per frame) or gets a per-track skeleton. Physics, display frames, material extras, camera and light keys are kept in the extension bag and reported. Import only.
- **COLLADA and 3MF export** (ADR-0060). `bonewrite.dae` now writes COLLADA 1.4.1, and `bonewrite.3mf` writes `.3mf` packages:
  - COLLADA: meshes with normals, UV and colour sets, lambert effects with base-colour, emissive and normal textures written next to the file, JOINT skeletons, skin and morph controllers, and one matrix channel per animated node or joint plus morph weights, with one `<animation_clip>` per clip.
  - The COLLADA importer now reads whole-matrix and morph-weight animations and `<animation_clip>`s, so exported clips come back.
  - 3MF: one millimetre, Z-up object per mesh (vertices welded; meshes that are not closed are written as type `surface`), node hierarchies as components and build items, base materials, base-colour textures in the package, and the well-known model metadata.
  - Skeletons, skins, morphs, animation and normals are dropped from 3MF and reported with counts.
  - Both writers give byte-identical output for equal scenes. COLLADA output validates against the 1.4.1 schema and loads in pycollada; 3MF output reads in lib3mf's strict mode without warnings.
- **URDF and SDF import and export** (ADR-0059). The new built-in plugin `bonewrite.urdf` reads `.urdf` and SDFormat 1.6-1.9 `.sdf`/`.world`, and writes `.urdf` and `.sdf` (SDF 1.9). Links become bones, joints become hinge, slider, fixed and ball constraints (mimic as a driver), and visuals become rigidly bound meshes. Primitives are tessellated, and STL, OBJ and COLLADA mesh files are found through `package://`, `model://` or relative paths (`URDF_MESH_UNRESOLVED` when not found). Collisions, inertials and unmapped joints are kept and written back. Export writes untouched primitives back and other meshes as sibling OBJ files, and reports dropped skinning (`URDF_SKINNING_DROPPED`) and animation.
- **USD import and export (UsdSkel)** (ADR-0058). The new built-in plugin `bonewrite.usd` reads `.usd`, `.usda` and `.usdz`, and writes `.usda` and `.usdz`, with skeletons, skin weights, blend shapes, every SkelAnimation as a clip, UsdPreviewSurface materials and textures. Imports are converted to Y-up metres and local composition arcs are followed; other arcs are reported (`USD_COMPOSITION_UNSUPPORTED`). Binary USDC is detected and rejected with `USD_USDC_UNSUPPORTED`. Rig data USD cannot hold is kept in customLayerData `bonewrite` and restored on import. The glTF exporter now reports `GLTF_SKIN_REROOTED` when a skinned mesh or its skeleton is placed below the scene root.
- **Plugin ABI v3: rig data** (ADR-0053). Native plugins can read and write the full rig data as one JSON document (`"schema": "bonewrite.rig/1"`, `docs/RIG_DATA_JSON.md`):
  - It carries bone side, tags, standard mappings, limits, symmetry partners, display, envelopes and properties, plus constraints, attributes, selection sets, symmetry, expressions and rigid attachments.
  - It uses two new `RigHost` functions, `scene_get_rig_json` and `scene_set_rig_json`. The Rust SDK has `SceneReader::rig_json` and `SceneWriter::set_rig_json`.
  - The host validates what a plugin sets. It applies the valid parts and reports every rejected part.
  - v1 and v2 plugins are unchanged. For a v3 exporter the host no longer reports rig data as dropped, because the exporter reports its own losses.
- **VRM import and export** (ADR-0054). The glTF plugin (now ABI v3) opens `.vrm` files (VRM 1.0 and 0.x) and writes VRM 1.0:
  - Humanoid bones become the bone standard mapping `humanoid`; VRM expressions become expressions.
  - Meta, look-at, first person, spring bones, node constraints, MToon and expression material binds are kept and written back with their node, material and texture references resolved for the output.
  - VRM 0.x is converted as UniVRM migrates it (thumb bones, preset names, weights 0-100 to 0-1) and reported as `VRM_LEGACY_0X`; the model is not rotated.
  - A `.vrm` export takes the meta from `--export-options '{"meta":{...}}'` over the imported meta, fails with `VRM_META_REQUIRED` / `VRM_META_INVALID` instead of guessing, and validates the humanoid (`VRM_HUMANOID_*`, `VRM_NODE_SCALE`, `VRM_NOT_FACING_PLUS_Z`; warnings `VRM_NOT_T_POSE`, `VRM_FEET_NOT_ON_GROUND`).
  - A `.glb`/`.gltf` export of a VRM scene writes the VRM extensions too.
  - On a v2 host the plugin reports `VRM_RIG_API_UNAVAILABLE` and keeps the VRM data in the extension bag.
  - Joints shared by several skins are duplicated (one skeleton per skin). VRM references use the copy in the largest skin, and the import warns `VRM_SHARED_JOINTS`.
- **VRM panel in the Studio.** It edits the VRM 1.0 meta (name, authors, licence URL and terms) as undoable steps, so any model can be exported to `.vrm` from the Studio. It lists the missing meta and unmapped humanoid bones, shows a VRM 0.x licence read only, never fills in a licence by itself, and has Getting started tutorial 10.
- **Retargeting and resampling** (ADR-0055). A clip from any imported file (a BVH capture, a Mixamo FBX, another character's glTF, a project) can be transferred onto the scene's skeleton:
  - The bone map comes from user overrides (an explicit "unmapped" included), shared humanoid names, known naming conventions (Mixamo `mixamorig:`, BVH, Unreal, Blender `.L/.R`), names after removing a `ns:` / `ns|` prefix, the bones joining the legs and shoulders, and names without trailing digits.
  - Rotations transfer as world-space changes from each rest pose, with T-pose / A-pose rest alignment (or the first frame as the reference pose). Unmapped bones keep their rest pose.
  - The characters' frames are lined up first (left/right pairs, up, forward from toes, travel or knee bend), so a turned target or one whose `.L` side is mirrored against the source (Bonewrite's template, many glTF rigs against BVH) walks towards its toes with upright head and hanging arms. BVH End Sites align leaf bones such as forearms over an unmapped hand. Unmapped IK targets and poles follow the retargeted chains; other active constraints are reported. The root follows the source hips, scaled by the hip-height ratio (or a given scale) and converted between units; options for in-place motion and copying non-root translations.
  - Keys at the union of the source keys or at a fixed rate, with continuous quaternion signs. `resample_clip` re-keys any clip (step stays step, cubic becomes linear).
  - Every bone, channel or effect that is not carried is reported with a `RETARGET_*` / `RESAMPLE_*` code, including `RETARGET_NO_CONTACT_SOLVE` (no foot locking).
  - CLI `--retarget <file>`, `--retarget-options <json>` and `--resample <fps>`; MCP tool `retarget`; a **Retarget** panel in the Studio (one undo step each) and Getting started tutorial 11.
- **Constraints and joint limits in glTF and FBX files** (ADR-0056):
  - glTF/GLB/VRM keep every constraint, opaque constraint and attribute in scene extras `bonewrite.rig`, with references that survive node renumbering.
  - Aim and rotation-only copy constraints map to and from `VRMC_node_constraint` (export option `vrm_node_constraints`).
  - The FBX plugin (now ABI v3) reads and writes FBX Constraint objects: Aim, Position/Rotation/Scale From, Parent-Child, Single Chain IK. Joint limits and `limit_rotation` become bone rotation limits.
  - What a format cannot express is reported (`GLTF_CONSTRAINT_EXTRAS_ONLY`, `FBX_CONSTRAINT_DROPPED`, `FBX_CONSTRAINT_UNSUPPORTED`, …). `FBX_CONSTRAINTS_DROPPED` is now only reported on hosts without rig data.
- **Export profiles for Unity, Unreal Engine, Godot and the web** (ADR-0057). Built-in profiles `generic` (unchanged behaviour), `unity`, `unreal`, `godot` and `web` prepare a copy of the scene before writing: deform bones only, influence limits with renormalisation, weight normalisation, a single root bone (Unreal), Godot `SkeletonProfileHumanoid` bone names and name sanitising, humanoid checks, and warnings for constraints, duplicate names and format mismatches, every change reported with a `PROFILE_*` code. User presets are JSON files in `<user data>/export-profiles`. CLI `--profile`, `--export-profile` and `--list-profiles`; MCP `profile` argument and `list_profiles` tool; a Studio **Export** panel with preview, validation and **Save as preset**; Getting started tutorial 12.

### Fixed
- **glTF files that list KHR_texture_transform in extensionsRequired now import.** Blender writes it there, and the reader used to refuse such a file with GLTF_PARSE: ... Unsupported extension, although it reads the extension (texture offset, rotation and scale are kept). Only extensions the reader really handles are accepted this way (currently that one); a file that requires any other extension still fails, and every other validation check is unchanged.
- **Studio viewport showed no model after File > Open, Ctrl+O or a drop.** Opening a file in a running Studio uploaded the meshes from the previous document's evaluated view (evaluation ran before the menu and shortcuts in the same frame), so every mesh was uploaded with 0 vertices and never drawn; only the template landmark markers were visible. The viewport now evaluates the scene before uploading. Files dropped on the window were ignored; they now open like File > Open (the first file, with a status note when several are dropped). Opening a file given on the command line was not affected. A headless GPU test (`tests_viewport_gpu.rs`) renders the start-up, mid-frame open and drop paths and requires them to be pixel-identical.
- **GPU tests skipped silently on the Linux CI.** The headless GPU tests asked for wgpu's default limits, which the container's llvmpipe adapter does not reach, and returned without a message; with debug labels on, old Mesa lavapipe also panicked in wgpu-hal (`cmd_begin_debug_utils_label_ext`). The tests now request the adapter's own limits, create the instance without `InstanceFlags::DEBUG`, and print `SKIPPED` with the reason when no device is available, so the render and viewport GPU tests run on llvmpipe in CI.
- **FBX root-bone animation under an animated armature node.** Blender's baked FBX files (the `*_demo.fbx` fixtures) animate the armature object with curves that hold one value, and the importer dropped the animation of every bone below it (`FBX_ANIMATION_INDIRECT_DROPPED`), so root-bone rotations were missing and joints ended up to 0.78 m from Blender's own import. Ancestors whose curves hold one value are now treated as static (at the value the curves hold) and the bone's keys are composed with them (`FBX_ANIMATION_REPARENTED`); joints now match Blender and ufbx within 1e-5 m. Animated ancestors that really move are still dropped and reported.
- **glTF root extensions with node indices.** VRM data kept from an import used the source file's node indices, which went stale when the export renumbered nodes (a humanoid bone could land on the wrong node). It is now stored with symbolic references and resolved on export. Other unknown root extensions are still written as read, and the export warns `GLTF_EXTENSION_NODE_INDICES`, naming the extension, when the node order changed.
- **FBX split skeletons with unweighted root bones.** Root bones that no skin cluster ties to the skeleton, such as IK targets, came back from a Bonewrite FBX as extra one-bone skeletons. A later glTF export then wrote extra skins, which Blender imports as a second armature with its own bone-shape Icosphere. The FBX writer now tags every root bone with `bonewrite_skeleton_index`, and the reader puts those roots back into one skeleton.

## 1.2.0 (2026-12-24)

### Added
- **In-app help** (ADR-0052). Help menu, F1 context help, a ? button on every panel, searchable bundled guides, a Keyboard shortcuts window, About, and Getting started at first run (with a Show at startup option).
- **Getting started** (`docs/GETTING_STARTED.md`): nine step-by-step tutorials, from opening a model to rigging, animating and exporting it, and using the command line and the MCP server. It is in the in-app help and in every package.
- One table of keyboard shortcuts drives the key handling, the menu hints and the Keyboard shortcuts window.

### Fixed
- **glTF files that list KHR_texture_transform in extensionsRequired now import.** Blender writes it there, and the reader used to refuse such a file with GLTF_PARSE: ... Unsupported extension, although it reads the extension (texture offset, rotation and scale are kept). Only extensions the reader really handles are accepted this way (currently that one); a file that requires any other extension still fails, and every other validation check is unchanged.
- Ctrl+Shift+Z now redoes. It could undo again because the Ctrl+Z check ran first.

## 1.1.0 (2026-12-23)

### Added
- **Arch Linux package** `bonewrite-<version>-1-x86_64.pkg.tar.zst` (ADR-0051). It holds the same binaries as the `.deb`, installs with `pacman -U`, and is built and install-tested in clean `archlinux` containers locally and in CI.
- **Textures end to end** (IR schema 1.4, ADR-0049, ADR-0050).
  - Images, PBR texture slots, samplers, UV sets and UV transforms, alpha modes and double-sided materials.
  - glTF/GLB and FBX read and write all of them.
  - OBJ/MTL and PLY read and write base-colour (OBJ: all `map_*`) textures, and COLLADA and 3MF import them.
  - The Studio viewport draws textured materials (PNG and JPEG, decoded off the UI thread), with a **Textures** toggle in the View menu and Settings.
- **Animation clips** (typed `IrAnimationClip`, ADR-0049).
  - glTF imports and exports translation, rotation, scale and morph weights, with step, linear and cubic-spline interpolation.
  - FBX reads and writes animation stacks.
  - BVH motion is now a real clip.
- **Procedural motions baked to clips.**
  - Walk, run, idle, tail sway, wing flap, jaw test, wheel spin, hinge sweep, twist and bend are chosen by bone role and loop seamlessly.
  - In the CLI: `--animate auto|<list>`, `--fps` and `--loops`.
  - In the MCP server: the new `animate_model` tool.
- **Studio timeline:** clip playback, scrubbing, and bake, rename and delete with undo.
- **Plugin ABI v2** (`RIG_API_VERSION 2`, also loads v1 plugins): 12 appended host functions for images, textures, material extras and animation. A v2 exporter reports its own losses.

### Changed
- **Automatic weights limit influences continuously** (top K, minus the next weight, renormalised). This removes visible creases where a vertex's influence ranks swap; on the Nora test model, edges with a weight jump above 0.2 fell from 3,505 to 23.
- **Format plugins:** glTF, FBX, OBJ, PLY, 3MF, COLLADA and BVH are ABI v2 plugins. STL and the SDK templates stay on v1.
- **Material extras are native data.** v1 exporters therefore report `EXPORT_MATERIAL_EXTRAS_DROPPED`.
- **Projects saved before schema 1.4 migrate on load.**
- **BVH:** MOTION values are written with 4 decimals, so that export → import → export stays byte-identical with f32 keys.

### Removed
- **glTF:** the report codes `GLTF_ANIMATIONS` and `GLTF_ANIMATIONS_DROPPED`, because animations are no longer dropped.
- **BVH:** the report codes `BVH_MOTION_AS_EXTENSION` and `BVH_RESAMPLED` are replaced by `BVH_MOTION_AS_CLIP` and `BVH_ANIMATION_RESAMPLED`. The importer no longer writes the `bvh:animation` extension. The exporter still reads it from older projects.

## 1.0.0 (release candidate)

The first standalone Studio release candidate: the Rust workspace, wgpu viewport, CPU skinning, rigging and weight tools, auto-rig assistance, C-ABI and WASM plugins, the headless CLI, `.bonewrite` projects, the MCP server, and glTF, FBX, OBJ, STL, PLY, BVH, COLLADA and 3MF formats. See `PROGRESS.md` for the milestone history.
