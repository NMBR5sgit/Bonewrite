# Getting started with Bonewrite

These tutorials take you from an unrigged model to a rigged, animated file,
one step at a time. Each one takes 5 to 15 minutes. You need no rigging
experience. For every panel, option and shortcut, see the
[user guide](USER_GUIDE.md).

## What rigging is

A 3D model is a surface made of points (vertices). To make it move, you give
it a **skeleton**: a tree of **bones**, such as a spine, arms and legs. Then
you **bind** the surface to the skeleton. Each vertex gets **weights** that
say how strongly each bone pulls it. When a bone turns, the vertices it
weighs on follow. A rigged model can then be **posed** and **animated**.

Bonewrite does all of this, and tells you after every import and export what
a file format kept, changed or could not carry.

Words used below:

| Word | Meaning |
|---|---|
| Skeleton | A tree of bones. A scene can have more than one. |
| Bone | One part of a skeleton, with a head, a tail and a parent. |
| Role | What a bone is for, such as left leg or wing. Motions use roles, not names. |
| Bind | Attach a mesh to a skeleton and give it weights. |
| Weights | How much each bone moves each vertex. They add up to one. |
| Proposal | A suggestion from the Assist panel. Nothing changes until you accept it. |
| Clip | A saved animation: keys over time. |
| Fidelity report | The list of what an import or export read, converted or dropped. |

## Tutorial 1: open a model and look around

1. Start the Studio: **Bonewrite** in the Start menu on Windows, or `bonewrite-studio`
   from a terminal on Linux.
2. Choose **File → Open…** (`Ctrl+O`) and pick a model. glTF/GLB, FBX, COLLADA, OBJ,
   STL, PLY and 3MF all work.
3. The model appears in the **Viewport**, framed. Move around it:
   - **Left-drag** orbits, **right-drag** pans, the **mouse wheel** zooms.
   - Press `F` to frame everything again.
4. The **Outliner** on the left lists the model's nodes. Click one to select it. The
   **Inspector** on the right shows its name and transform.
5. Open **View → Fidelity report**. It says what the import read and what it had to
   change. Entries marked **Dropped** name data Bonewrite could not read from the file.

If the viewport says there is no GPU renderer, see
[Troubleshooting](USER_GUIDE.md#10-troubleshooting).

## Tutorial 2: rig a character automatically

Use a model of a person standing upright, ideally with the arms out (T-pose or A-pose)
and without a skeleton.

1. Open the model (Tutorial 1).
2. Open the **Assist** tab on the right and press **Analyse**. This runs in the
   background; the panel shows the time and a **Cancel** button.
3. A list of proposals appears, best first, each with a confidence level. Click
   **Humanoid rig** (id `humanoid.biped`). The viewport draws the skeleton it would make.
   If it is not in the list, look under **Not proposed**: it says why the mesh did not
   look like a standing humanoid. Tutorial 4 shows how to rig it with a template instead.
4. Press **Accept**. The skeleton is now in the scene, as one undo step (`Ctrl+Z` undoes it).
5. Press **Analyse** again. Accept **Initial weights** (`weights.auto`). This binds
   the mesh to the new skeleton with automatic weights.
6. Check the rig. In the **Rig** tab, tick **Pose mode**, click a bone such as a forearm,
   and use the **Rotate** buttons in the Inspector. The arm should bend with the bone.
   Press **Reset pose** when you are done. Poses are only a test and are not saved.

## Tutorial 3: animate it and export

Continue with the rigged character from Tutorial 2.

1. Open the **Timeline** panel. If it is not shown, use **View → Panels**.
2. Under **Bake motion**, choose **walk**, keep 30 keys per second and 1 loop, and press
   **Bake**. A clip named after the motion appears in the clip list.
   A motion that does not fit the rig is greyed out; hover over it to see why.
3. Press **Play**. Pose mode turns on and the character walks. `Space` plays and pauses,
   the **Time** slider scrubs, and **Speed** runs it slower or faster.
4. Choose **File → Export…**, pick a name ending in `.glb` and save. glTF/GLB and FBX
   keep the skeleton, weights, textures and clips, so the file plays in other programs.
5. Open **View → Fidelity report** to check that nothing important was dropped.
6. To keep working on the rig later, also save a project with **File → Save** (`Ctrl+S`).
   A `.bonewrite` project keeps everything, including rig data other formats cannot carry.

## Tutorial 4: rig a creature from a template

Templates build a whole skeleton at once: biped, quadruped, bird, dragon, arachnid,
snake, fish, tentacle, mech arm, vehicle, robot, face and generic limbs.

1. Open your model and select its mesh.
2. In the **Workflows** tab, open **Templates** and pick the template closest to your
   model, for example **quadruped** for a dog. Set its **size** so it matches the model.
3. Optional but better: place **landmarks**. Press **Place** next to a landmark (such as
   a shoulder or the tail tip), then click that spot on the model. The point snaps inside
   the body. Tick **show** to see the markers.
4. Press **Generate new skeleton**.
5. Fix any bone that is off: select it and edit its **Head** and **Tail** fields in the
   **Rig** tab, or select it and drag the arrows, rings and cubes of the gizmo in the viewport
   (`W`, `E` and `R` choose move, rotate and scale; `Esc` cancels a drag).
6. Bind it. In the **Skin** tab, select the mesh, choose the skeleton, keep the method
   **Auto** and press **Bind with automatic weights**. A progress bar shows the stages.
7. Test it with **Workflows → Test motion** or bake a clip as in Tutorial 3.

## Tutorial 5: rig a machine made of parts

Robots, vehicles and other models made of separate rigid pieces need no smooth weights:
each piece follows one bone.

1. Open the model and select its mesh.
2. In **Workflows → Rigid parts**, choose the pivot and joint type and press
   **Rig parts (new skeleton)**. Each connected piece gets its own bone with 100 % weight.
   The Assist proposal **Rigid rig** (`rigid.parts`) does the same.
3. Make joints move like joints. Select a part's bone and, in **Workflows → Mechanical**,
   add a **Hinge** (rotation about an axis within limits) or a **Wheel**. **Gear** and
   **Piston** link two selected bones.
4. Bake **hinge sweep** or **wheel spin** in the Timeline. These need bones with hinge or
   wheel roles; until a part has one, the motion is greyed out. **twist** works on any rig.

## Tutorial 6: fix weights by painting

Automatic weights are a good start, but a joint can still pinch or a vertex can follow
the wrong bone.

1. Find the problem. In the **Skin** tab, open **Validation**. It lists unweighted
   vertices, weights that do not add up to one, too many influences and more.
   **Stress test** bends every bone and flags triangles that collapse.
2. Tick **Weight paint mode**. The mesh becomes a heatmap of the chosen bone's weights.
3. Pick the bone in the bone list. Tick the lock box of bones you do not want to change.
4. Choose a brush. **Add** and **Subtract** change weights; **Smooth** evens out a harsh
   edge. Set the radius and strength, keep **Auto-normalize** on, and drag on the mesh.
   `Alt+drag` turns the camera while painting. Each stroke is one undo step.
5. Run **Validation** again, then check the joint in pose mode (Tutorial 2, step 6).

## Tutorial 7: save, recover and reopen

- **File → Save** (`Ctrl+S`) writes a `.bonewrite` project. Double-click it to open it in
  the Studio.
- Bonewrite autosaves every 2 minutes when the scene has changed. After a crash, the
  next start shows **Recover unsaved work**. See
  [Projects, autosave and recovery](USER_GUIDE.md#5-projects-autosave-and-recovery).
- Every edit is an undo step: `Ctrl+Z` undoes, `Ctrl+Y` redoes.

## Tutorial 8: do it all from the command line

The `bonewrite` command does the same work without a window, which is useful for many
files at once. Rig a model and bake an animation in one line:

```
bonewrite --import model.glb --apply skeleton.curve --apply weights.auto --animate auto --export model_animated.glb
```

- `--apply` accepts a proposal, the same as **Accept** in the Assist panel.
  To see which proposals a model gets, run `bonewrite --import model.glb --propose all`.
- `--animate auto` bakes the first motion that fits the rig. A list such as `walk,idle`
  bakes those.
- `--export` can be given more than once, for example to write a `.glb` and a `.bonewrite`.

Every option is in the [command line reference](CLI_REFERENCE.md).

## Tutorial 9: let an AI agent rig for you

`bonewrite-mcp` lets an AI assistant that supports the Model Context Protocol rig,
inspect and convert models on your computer. It never opens a network port.

1. Add it to your assistant's MCP settings. On Windows the program is
   `C:\Program Files\Bonewrite\bonewrite-mcp.exe`; on Linux, `/usr/bin/bonewrite-mcp`.
   Give it `--allow-dir` with your models folder so it can only touch that folder.
2. Ask the assistant something like: "Rig D:\models\robot.3mf and save it as
   D:\models\robot.glb, then animate it."
3. It calls `rig_model` and then `animate_model`, and tells you what it did.

The tools and an example configuration are in the [MCP guide](MCP.md).

## Tutorial 10: export a VRM avatar

A VRM file is an avatar for VTuber and social apps. Bonewrite writes VRM 1.0. Start with a
character that faces +Z (its left arm on +X) and stands in a T-pose.

1. Rig the character as in Tutorial 4, with the **biped** template. The template names the
   bones the way VRM needs (hips, spine, head, arms, legs).
2. Open the **VRM** tab (**View → Panels** if it is not shown). **Export readiness** shows
   what is still missing.
3. Type a **Name**, and the **Authors**, one per line.
4. Fill in the **Licence URL**. Press **Use VRM Public License 1.0** if you want that licence,
   or type the address of the licence you chose. Set the licence terms below it as you like.
5. When **Export readiness** says all required meta and bones are fine, choose **File →
   Export…**, type a name ending in `.vrm` and save.
6. If the export fails, open **View → Fidelity report**. It names the problem, for example a
   bone that is not mapped or a model that does not face +Z.

## Tutorial 11: put a motion capture on your character

A BVH file is a recorded motion on its own skeleton. Bonewrite can transfer it to yours.
The sample `assets/fixtures/walk_cycle.bvh` is a short walk.

1. Rig a character as in Tutorial 4, with the **biped** template.
2. Open the **Retarget** tab (**View → Panels** if it is not shown).
3. Press **Browse…** and choose the BVH file. The **Bone map** fills in: `Hips` drives your
   hips, `LeftUpLeg` your left upper leg, and so on. Rows that say **Unmapped** keep their
   rest pose.
4. If a row is wrong, open its list and pick the right source bone.
5. Type a **New clip name**, for example `mocap_walk`, and press **Retarget clip**.
6. Open the **Timeline**, pick the clip and press **Play**. **View → Fidelity report** says
   what was not carried.
7. Export to `.glb` or `.fbx` to keep the clip.

From the command line the same is:

```
bonewrite --import character.bonewrite --retarget walk_cycle.bvh --retarget-options '{"name":"mocap_walk"}' --export character.glb
```

## Tutorial 12: export for a game engine

Game engines want a lean rig: no IK controls, a limited number of weights per vertex, and
for some engines one root bone or fixed bone names. An export profile does that to a copy
of your scene and tells you everything it changed.

1. Rig and bind a character as in Tutorial 4, with the **biped** template. The template's
   IK targets and poles have **Deform** off.
2. Choose **File → Export…**. The **Export** tab opens.
3. In **Export profile** pick **unity**. The **Output file** changes to `.fbx`.
4. Read the **Preview**: the IK bones are listed under **Removed bones**, any vertices with
   more than four weights under **Trimmed vertices**, and the findings name the Unity
   import settings to use.
5. Press **Export**. Your scene still has its IK controls; only the file is lean.
   **View → Fidelity report** shows the profile report and then the export report.
6. For Godot pick **godot** instead: the file becomes `.glb` and the humanoid bones get
   Godot's names (`Hips`, `LeftUpperArm`, …), so its retargeting finds them by itself. For
   Unreal Engine pick **unreal**.
7. To keep your own variant, type a **Preset name** under **Save as preset** and press
   **Save preset**. It appears in the profile list from then on.

In Unity, keep **Convert Units** on in the model's import settings and choose **Humanoid**
on the **Rig** tab. In Unreal Engine, turn on **Convert Scene** and **Convert Scene Unit**
in the FBX import options.

From the command line the same is:

```
bonewrite --import character.bonewrite --profile unity --export character.fbx
bonewrite --list-profiles
```

## Where to go next

- [User guide](USER_GUIDE.md): every panel, workflow, setting and shortcut.
- [Keyboard and mouse](USER_GUIDE.md#8-keyboard-and-mouse).
- [Troubleshooting](USER_GUIDE.md#10-troubleshooting) when something does not work.
- [Known limitations](USER_GUIDE.md#11-known-limitations) of this version.
