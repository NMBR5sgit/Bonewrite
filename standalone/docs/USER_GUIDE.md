# Bonewrite 1.10.0 user guide

Bonewrite is a standalone desktop studio for rigging 3D models. You import a mesh,
build or generate a skeleton, bind and paint skin weights, test the pose, and export
to another format. It does not need Blender or any other 3D program.

This guide describes what the 1.10.0 build does. Things that are not there are
marked as limitations. New to rigging? Start with the tutorials in
[Getting started](GETTING_STARTED.md). The Studio shows both under **Help** (`F1`).

Programs in the package:

| Program | Use |
|---|---|
| `bonewrite-studio` | The Studio, the graphical editor. |
| `bonewrite` | The command line. See [`CLI_REFERENCE.md`](CLI_REFERENCE.md). |
| `bonewrite-mcp` | The MCP server, so AI agents can inspect, rig and convert models. Your agent client starts it. See [`MCP.md`](MCP.md). |
| `bonewrite-worker` | A helper process that runs native plugins in isolation. Keep it next to the others. Do not start it yourself. |

Contents:

1. [Install](#1-install)
2. [First run](#2-first-run)
3. [The Studio window](#3-the-studio-window)
4. [Workflows](#4-workflows)
5. [Projects, autosave and recovery](#5-projects-autosave-and-recovery)
6. [Crash reports](#6-crash-reports)
7. [Plugins](#7-plugins)
8. [Keyboard and mouse](#8-keyboard-and-mouse)
9. [Accessibility](#9-accessibility)
10. [Troubleshooting](#10-troubleshooting)
11. [Known limitations](#11-known-limitations)

## 1. Install

### Windows (x86-64)

Unpack `Bonewrite-<version>-windows-x86_64.zip` into any folder you can write to.
It holds `bonewrite-studio.exe`, `bonewrite.exe`, `bonewrite-mcp.exe`, `bonewrite-worker.exe`, the icon,
the licence files and `THIRD_PARTY.md`. Run `bonewrite-studio.exe`.
No installation step is needed. To remove it, delete the folder.

The build also produces an MSI and an MSIX installer (ADR-0038). They are not signed,
because no signing certificate exists yet.

### Linux (x86-64, glibc 2.31 or newer)

Three packages are built from the same files (ADR-0036, ADR-0051). `SHA256SUMS` lists the
checksums of the `.deb` and the AppImage; `SHA256SUMS.arch` lists the Arch package's.
The packages are not signed.

- **`.deb`** (`bonewrite_<version>_amd64.deb`), for Ubuntu 20.04 and later and Debian 12:

  ```
  sudo apt install ./bonewrite_<version>_amd64.deb
  ```

  The programs go to `/usr/lib/bonewrite`, with `bonewrite`, `bonewrite-studio` and
  `bonewrite-mcp` linked in `/usr/bin`. There is a desktop entry and a file type
  entry for `.bonewrite`. The package needs `libxkbcommon0` and `libvulkan1` or
  `libgl1`. It recommends the X11 or Wayland client libraries and the Mesa Vulkan
  drivers. Remove it with `sudo apt remove bonewrite`.

- **Arch Linux package** (`bonewrite-<version>-1-x86_64.pkg.tar.zst`), for Arch Linux and
  distributions based on it:

  ```
  sudo pacman -U ./bonewrite-<version>-1-x86_64.pkg.tar.zst
  ```

  It installs the same files in the same places as the `.deb`, with the licences in
  `/usr/share/licenses/bonewrite`. It needs `libxkbcommon`, `libglvnd` and
  `vulkan-icd-loader`. For Vulkan rendering, also install your GPU's Vulkan driver:
  `vulkan-intel`, `vulkan-radeon` or `nvidia-utils`. Remove it with `sudo pacman -R bonewrite`.

- **AppImage** (`Bonewrite-<version>-x86_64.AppImage`):

  ```
  chmod +x Bonewrite-<version>-x86_64.AppImage
  ./Bonewrite-<version>-x86_64.AppImage              # opens the Studio
  ./Bonewrite-<version>-x86_64.AppImage cli --help   # runs the command line
  ./Bonewrite-<version>-x86_64.AppImage mcp          # runs the MCP server
  ```

  Without arguments it opens the Studio. With `cli` as the first argument, the rest
  goes to `bonewrite`; with `mcp`, to `bonewrite-mcp`. If your system has no FUSE, run it with `APPIMAGE_EXTRACT_AND_RUN=1`.

The install and the command line were tested in containers. The graphical Studio has
**not** been tested on real Linux hardware (X11 or Wayland) yet.

### macOS

Not supported in 1.10.0. There is no macOS build.

### Build from source

See `README.md`.

## 2. First run

1. Start `bonewrite-studio` (or `bonewrite-studio <file>` to open a file at once).
   A window opens with an empty scene.
2. Choose **File → Open…** and pick a model. Supported import formats are glTF and GLB,
   FBX, COLLADA (DAE), BVH, OBJ, STL, PLY and 3MF, plus `.bonewrite` projects. Plugins can add more.
3. The model appears in the viewport, framed. Its nodes and skeletons are listed in the
   **Outliner**. The status bar at the bottom shows messages, the frame time and counts of
   vertices and bones.
4. Open **View → Fidelity report** to see what the import read, converted or dropped.
   The report opens by itself when an import has errors.

OBJ, STL, PLY and 3MF carry no skeleton, so you rig those models yourself. glTF, FBX and COLLADA files can
bring a skeleton and skin weights. BVH brings a skeleton and its motion, but no mesh.

Bonewrite stores its own data in a per-user folder. See
[where files are kept](#where-bonewrite-keeps-files).

## 3. The Studio window

### Layout

- **Menu bar** (top): File, Edit, View, Help and Scripts.
- **Dock** (centre): the **Viewport** and the side panels as tabs.
- **Status bar** (bottom): the last message, the frame time, vertex and bone counts.

The default layout has the Outliner on the left, the Viewport in the centre and the
Inspector, Rig, Workflows, Skin and Assist tabs on the right.

Panels are dockable (ADR-0033):

- Drag a tab to move it, split the area or float it.
- The **+** button of a tab bar adds a panel that is closed.
- Close a panel with the **x** on its tab. The Viewport cannot be closed.
- **View → Panels** shows or hides each panel. **View → Reset layout** restores the default.

The layout is saved when you change it and restored at the next start. If the saved
layout cannot be read, it is renamed to `layout.json.invalid` and the default is used.

### Panels

| Panel | What it does |
|---|---|
| Viewport | Shows meshes, bones and a ground grid. Click to select. |
| Outliner | The node tree and the skeletons with their bones. |
| Inspector | Name and transform of the selected node or bone. |
| Rig | Bone tools, pose mode, symmetry, constraints, attributes, selection sets. |
| Workflows | Templates, test motions, mechanical tools, rigid parts, expressions. |
| Skin | Binding, automatic weights, weight painting, cleanup, validation. |
| Assist | Automatic suggestions that you review. |
| Timeline | Animation clips: bake a motion into a clip, preview it, play, scrub, rename and delete. |
| VRM | The VRM 1.0 meta (name, authors, licence) for `.vrm` export, and a check of what the export still needs. |

The viewport draws materials with their textures (PNG and JPEG). The textures are decoded in
the background, so a large model can show plain colours for a moment first. To see material
colours only, untick **View → Textures** (also in Settings). If an image cannot be decoded,
that material keeps its plain colour and the viewport and status line say which image failed.

### Help

The help is inside the Studio and works offline. It shows this guide, the command-line
reference and the MCP guide.

- **Help → Bonewrite Help** opens the help window. Press **F1** for the same.
- **F1** opens the topic of the panel under the pointer, or of the panel with the focus.
  If there is none, it opens "3. The Studio window".
- Each panel has a small **?** button at its top right. It opens the topic of that panel.
- In the help window, pick a topic on the left. Type in the search box to find words in
  headings and text. Each match shows the first line that contains your words. **Back**
  returns to the previous topic. Links to other bundled guides open inside the window.
- **Help → Keyboard shortcuts** lists every shortcut. It shows Cmd instead of Ctrl on macOS.
- **Help → About Bonewrite** shows the version, the licence, the web sites and the
  third-party licences.
- **Help → Getting started** opens the step-by-step tutorials. It opens by itself at the first
  start. Untick **Show at startup** in the help window to stop that.
- **Esc** closes the top help window.

### Viewport navigation

| Action | Mouse | Keyboard |
|---|---|---|
| Orbit | Left-drag | Arrow keys |
| Pan | Right-drag, middle-drag, or Shift + left-drag | Shift + arrow keys |
| Zoom | Mouse wheel | `+` or `=`, and `-` |
| Frame everything | | `F` |

The keyboard controls work only while no text field or other widget has the focus.

With a bone selected, the left button on a gizmo handle moves the bone instead of orbiting.
Click a bone to select it. If no bone is near the click, the click selects the mesh under
the cursor. Click empty space to clear the selection. **Ctrl+click** adds a bone to the
selection or removes it. In the Outliner, Ctrl+click also adds bones.

If no GPU renderer can be created, the viewport shows "No GPU renderer available: the
viewport is disabled." and the rest of the Studio still works. See
[Troubleshooting](#10-troubleshooting).

## 4. Workflows

### Import a model

**File → Open…** (`Ctrl+O`). The format is chosen from the file, with the importer
plugins that are loaded. If you have unsaved changes, the Studio asks to Save, Discard or
Cancel first. The import report is kept: see **View → Fidelity report**.

#### Drag and drop

Anything Studio reads from a button can also be dropped on the window:

| Drop | What happens |
|---|---|
| a model file, a `.bonewrite` project, a `.zip` or `.rar`, a folder | it opens, as with **File → Open…** |
| a `.bwskel` skeleton | **Load skeleton** when the scene has no mesh, else **Load skeleton and fit to model** |
| a `.rigplugin` package | the plugin install review (nothing is installed until you confirm) |
| a PNG, JPEG, WebP, GIF or BMP image | the base colour texture of the selected mesh's material, or of the scene's only material; with several materials, use **Set base colour texture…** in the Inspector |
| a `.json` skeleton suggestion | **Load skeleton suggestion** (Assist panel) |

When several files are dropped at once, only the first is used.

#### Open a `.zip` or `.rar` download

Downloads from Sketchfab, CGTrader and similar sites are often a `.zip` or `.rar` holding
the model and its textures. Open the archive itself, with **File → Open…**, by dropping it
on the window or on the command line; there is no need to extract it first. Bonewrite finds
the model files in the archive, including archives inside it, down to two levels (for
example `source/model.zip`, which itself holds `source/scene.rar`). A RAR split into
volumes opens from its first volume when the others are in the same folder.

- **One model file:** it opens directly.
- **Several model files:** an **Open from archive** window lists them. The suggested one is
  preselected: the format that carries the most rigging (glTF/GLB, VRM, FBX, Blender, ...),
  then the shallowest folder, then a file named `scene.*`. Pick another and click
  **Open**, or double-click it. **Cancel** opens nothing.

Textures, `.bin` and `.mtl` files in the archive are read as if the archive were extracted.
A texture the model looks for next to itself but that sits elsewhere in the archive (for
example a root `textures/` folder beside `source/model.fbx`) is found by its file name.
The fidelity report says which entry was opened, lists the other model files, the skipped
entries and any limit that was hit.

The textures are stored inside your project when you save, so the project still opens
after the `.zip` is deleted.

Archives are untrusted downloads, so:
- An archive with an entry that tries to leave its folder (`..`, an absolute path or a drive
  letter) is refused as a whole.
- Programs and scripts, links, encrypted entries and duplicate names are skipped. Nothing in
  an archive is ever run.
- Very large archives and "zip bombs" stop at the limits: 20,000 entries, 2 GiB in total,
  1 GiB per file, and a 200:1 compression ratio.
- Password-protected models cannot be opened. Extract them with the password first. 7z and
  tar archives inside an archive are not opened, nor are RAR archives made with very old
  RAR versions (1.5–2.x).

On the command line, `--import model.zip` (or `model.rar`) uses the suggested model, and
`--zip-entry <path>` picks another one. `--import <folder>` without `--target` imports and
reports every model, `.zip` and `.rar` in the folder without writing anything (see the CLI
reference, "Batch inspection").

#### Open a download's folder, and textures in a separate folder

If you have already extracted a download, drop its folder on the window, or use
**File → Open folder…**. The folder opens like a `.zip`: the model is picked by the same rule
(an **Open from folder** window lists them when there are several), and every texture the
model names is looked for anywhere in the folder by its file name, ignoring case. The report
lists what was found (`TEXTURES_FOUND_NEARBY`) and what was skipped.

When you open a model file itself and a texture is not next to it, Bonewrite also looks in
the model's subfolders and in a folder beside it named `textures`, `texture`, `tex`, `maps`,
`images` or `materials`. A download laid out as `source/model.fbx` + `textures/` gets its
textures either way. A texture that is in neither place (or that the download does not
include) stays missing, and the report names it.

To fix a missing texture by hand:
- **File → Find missing textures in folder…** fills every texture without pixels from a folder
  you choose, by file name (ignoring case, subfolders included).
- Select a mesh in the Outliner: the Inspector lists its **Materials**, each with its colour
  texture ("(missing)" when it has no pixels) and **Set base colour texture…**. Choose a PNG or
  JPEG and it becomes that material's colour texture.
Both are one undo step, and the textures are saved inside your project.

The Outliner lists nodes. Click a node to select it, click the checkbox to hide it
(hiding a node hides its children), drag a node onto another to re-parent it, and use the
right-click menu to rename it, make it a root, or delete it with its children.
Bones are listed under their skeleton. Right-click a bone to rename it.

#### Place on grid

Some models are modelled far from the origin, for example a robot that sits 150 m below
the grid. **Edit → Place on grid** moves the whole scene so its rest pose stands on the
grid (the lowest point at y = 0), centred in x and z. **Edit → Place on ground** only
moves it up or down. Everything moves by the same offset: the nodes, skeletons, the
translation keys of every clip, world-space constraint targets and the symmetry plane,
so the model and its animations look exactly the same. The status bar says how far it
moved. It is one undo step (`Ctrl+Z`), and it is a real edit: it is saved with the
project and written to every export.

After you open a model (any way: File → Open, drag and drop, recent files or the
command line) that sits clearly off the grid, a small **Off the grid** window says so,
for example "This model sits 150 m below the grid.", and offers **Place on grid** or
**Leave as is**. The Studio never moves a model by itself. "Clearly off" means the
lowest point is more than 5 cm, or 5 % of the model's height, away from y = 0, or the
centre is further from the origin than the model is wide. Projects (`.bonewrite`) are not
offered this: they open where they were saved. To stop the offer, untick **Offer to place
imported models on the grid** in **View → Settings**. On the command line, use
`--place-on-grid` (see the CLI reference).

#### Merge skeletons

A file sometimes carries one copy of the same rig per mesh (a Blender scene with 15
armatures for 15 meshes, a glTF whose skins list the same joints). **Edit → Merge
skeletons** makes such copies one skeleton: the union of their bones, with every mesh
binding, clip channel, constraint, selection set, expression, rigid attachment and
extension entry following the bones. It is one undo step (`Ctrl+Z`).

Two bones are the same bone when the names from the root down to them are equal and
their rest and bind transforms and properties match. Each mesh keeps its own inverse bind
matrices, so skins that were bound with different matrices still deform exactly as
before. A merge is skipped, and the reason is in the notes and the status bar, when the
copies are carried at different world transforms, a shared bone differs in transform or
properties, two bones of one skeleton have the same path, or a shared bone is animated
differently (or on one copy only). Nothing is changed in that case.

glTF and VRM files need no click: skins that list the same joint nodes are merged on
import, unless the import option `merge_skeletons` is `false`. On the command line,
`--merge-skeletons` does the name-based merge after import; the JSON report has a
`merge_skeletons` section with the skeletons before and after, the bones unified and the
skipped merges.

### Draw and fix a skeleton with the mouse

This is the easiest way to make or correct a skeleton. You do not need to know another 3D
program. The tools are in the row above the viewport, next to **Select**, **Move**,
**Rotate** and **Scale**. While a tool is on, the viewport shows short instructions in its
top-left corner.

**Draw bones** (`B`):

1. Click on the model where the bone should start. Bonewrite places the joint in the middle
   of the body under the pointer, not on the skin. (It uses the same centring as the
   landmarks.)
2. Move the pointer. A green line shows the bone you are about to make.
3. Click where the bone should end. The bone is made and selected.
4. Keep clicking: each click adds a bone that starts at the end of the last one, so you
   draw a whole arm or leg as a chain.
5. To start from an existing joint, click it. Joints are drawn as small crosses and the
   one under the pointer turns yellow. To finish a bone on an existing joint, click that
   joint; the new bone connects to it and the chain stops there.
6. `Esc` or right-click stops the bone you are drawing. `Esc` again leaves the tool.

If the scene has no skeleton yet, the first bone makes one. Each bone is one undo step
(`Ctrl+Z`), also the first one with its new skeleton.

**Draw spine**: set the number of bones in the box next to the button (5 by default). Look at
the model from the front, click where the spine starts (the hips), then click where it ends
(the neck). A green preview shows the bones before the second click. The spine is:

- **straight from the front**: one straight line between your clicks. If you click within
  20° of vertical, it is made exactly vertical, so a slightly crooked second click does not
  tilt it;
- **curved from the side**: it follows the curve of the back. At each joint's height,
  Bonewrite finds the front and the back of the body and puts the joint a fixed distance in
  from the back skin (30 % of the body's typical depth), so the chain runs parallel to the
  back and the chest or belly does not pull it forward. The list next to the bone count says
  which side is the back: **Along the back (I'm looking at the front)** (the default),
  **Along the back (I'm looking at the back)**, or **Centre of the body** (half-way between
  front and back);
- split into that many equal, connected bones named `spine_01`, `spine_02` and so on.

Click an existing joint first to hang the spine from it (for example the end of a hip bone).
The spine is one undo step.

**Move a joint** (`Alt`+drag, in any tool): hold `Alt`, press on a joint and drag. Every
bone that ends or starts at that joint follows, so an elbow bends the upper arm and the
forearm together, and a chest joint moves the spine's end, the neck and both collarbones.
Each bone keeps its other end and its parent. A bone that only happens to lie near the
joint but is not connected to it through the hierarchy does not move. The joint and its
bones are drawn yellow while you drag. `Esc` or right-click cancels the drag exactly. One
drag is one undo step. `Alt`+drag away from any joint still orbits.

The camera works as always while a tool is on: drag to orbit, right-drag or middle-drag
to pan, the wheel to zoom. A drag never places a joint; only a click does.

This works on any skeleton: one you drew, an imported one, or one made by
**Fit skeleton to model** or the automatic rigger. If the skeleton is already bound to the
mesh, the mesh keeps its old bind while you move joints. Bind again (Skin panel) when the
skeleton fits.

These tools edit the rest skeleton, so they do not work in **Pose mode**, **Weight paint**
or corrective sculpt, where clicks and drags pose the rig or paint. Turning on **Draw bones**,
**Draw spine** or **Set parent** leaves those modes and the status bar says so (for example
"Left Pose mode"). Turning one of those modes on turns the drawing tool off. `Alt`+drag on a
joint also works only outside those modes.

Deleting a bone also removes the pose drivers that read it (for example the pelvic opening
driver on a thigh), and the status bar lists what was removed. `Ctrl+Z` brings both back.

**Set parent** connects bones that are separate. A hand-drawn rig often ends up with
several roots: a spine, two legs and two collarbones that do not hang from anything. Then a
motion moves the hips but leaves the legs behind. Click **Set parent**, click the bone (it
turns yellow and is selected), then click the bone it should hang from: for example the
thigh, then the hips, or a collarbone, then the top of the chest. A green line shows where
it will connect. Nothing moves: the bone only follows its new parent from now on, and the
skin stays bound to the same bones. Each connection is one undo step. A bone cannot hang
from a bone below it (that would make a loop); Bonewrite says so and keeps the bone chosen
so you can click another parent. Click the chosen bone again, right-click or `Esc` to let
go of it, and `Esc` again to leave the tool.

**In the Inspector** a selected bone has two lists:

- **Parent**: the bone it hangs from, or `(root)`. Picking one does the same as Set parent,
  and `(root)` makes the bone a root.
- **Humanoid**: which body part the bone is, with the VRM names (`hips`, `spine`, `chest`,
  `upperChest`, `neck`, `head`, `leftUpperLeg`, `leftLowerLeg`, `leftFoot`, `leftToes`,
  `leftShoulder`, `leftUpperArm`, `leftLowerArm`, `leftHand`, the fingers, and the same on
  the right). **Left is the character's left**, the side of the model's left hand, not the
  left of your screen when you look at its face. Retargeting matches motions by these names,
  and VRM export needs them, so a rig whose bones are called `bone_12` can take a Mixamo
  walk once its main bones are named. A name belongs to one bone: if it is on another bone,
  the list shows `(now on ...)`, and picking it moves it.

### Rig by hand
Everything here is in the **Rig** panel, with names and values in the **Inspector**.
Every edit is one undo step (`Ctrl+Z`).

1. Press **New skeleton** to create a skeleton with one bone, or select an existing bone.
2. Set **New bone length**, then use the bone tools on the selected bone:
   - **Add child**: a new bone from the tail of this bone.
   - **Add sibling** and **Add root**: a new bone under the same parent, or a new root.
   - **Extrude**: a child of the same length.
   - **Chain** (with a count): a connected chain from the tail.
   - **Split** (with a count): cut a bone into equal parts.
   - **Merge into parent**, **Align to children**, **Reverse chain**
     (select the chain root, then Ctrl+click the tip) and **Delete**.
   - **Roll** (− and +) and **Align roll** to an axis.
3. Edit the **Head** and **Tail** positions (skeleton space) with the number fields.
   The Inspector holds the bone's local transform. Its **Rotate** buttons turn the bone
   in fixed steps about a local axis.
4. The hierarchy is the parent-child structure you build with Add child, Add sibling,
   Add root, Split and Chain. The Outliner shows it.
5. **Symmetry**: **Mirror selected** copies the selected subtrees across the symmetry
   plane. **Auto-pair** pairs bones that mirror each other.
   **Radial array** makes rotated copies of a subtree.
6. **Bone properties** (shown when bones are selected), **Constraints**, **Attributes**
   and **Selection sets** cover bone display shape and roles, constraints between bones,
   named attributes, and saved selections. Bone collections can be renamed, gain the
   selected bones with **+sel**, and clicking a name selects its bones (roadmap feature 15).
   A two-bone IK constraint has an **IK/FK**
   slider (0 = the animated pose, 1 = the IK solve, blended between them), **Snap to FK**
   and **Snap to IK** buttons, and **Snap target to FK tail**, which moves the IK target
   to the chain tip's bind-pose tail. The **Custom** bone shape's polyline is edited in
   **Shape points** (bone-local `x,y,z` points; consecutive pairs are line segments).
   A two-bone IK constraint also has a **Stretch** toggle with a **max** slider (1.0–3.0)
   and a **Squash** checkbox (roadmap feature 14): with stretch on, an out-of-reach target
   extends the chain's tip bone along its length instead of clamping, up to `max` times the
   chain's rest total; Squash preserves volume by thinning the bone.
    **Show limits** draws the joint-limit range of every limited bone in the viewport: an arc
    about each local axis (X red, Y green, Z blue) spanning the limit range, with ticks at the
    ends; the active bone is drawn at full brightness (roadmap feature 27).
7. **File → Save skeleton…** and **Load skeleton…** write and read a skeleton file
   (`.bwskel`) with its rig data on its own, to reuse it in another scene. **Load skeleton**
   puts the skeleton back exactly where it was saved. To put it onto a model of another
   size or shape, use **File → Load skeleton and fit to model…** (see
   [Reuse a rig on another model](#reuse-a-rig-on-another-model)).

To draw bones by clicking on the model and to move joints, see
[Draw and fix a skeleton with the mouse](#draw-and-fix-a-skeleton-with-the-mouse). You can also drag bones in the viewport with the gizmo (see
[Move bones with the gizmo](#move-bones-with-the-gizmo)). For landmarks you click on the
model (see Templates).

### Move bones with the gizmo

Select a bone and a gizmo appears at its head, in the viewport. It has the same size on
screen at any zoom. The row above the viewport chooses what it does:

| Button | Key | Handles |
|---|---|---|
| **Select** | `Q` | No gizmo: clicks only select. |
| **Move** | `W` (the default) | Arrows move along an axis. The squares between the arrows move in a plane. The centre diamond moves in the view plane. In rig mode, with one bone selected, the diamond at the tail moves the tail only. |
| **Rotate** | `E` | The three rings turn the bone about an axis. The outer ring turns it about the viewing direction. |
| **Scale** | `R` | The cube ends scale along an axis. The centre cube scales on all axes. |

Axes are marked with the letters X, Y and Z at the arrow tips and on the rings, and by shape
(arrows, rings, cubes), so you do not need to tell the colours apart. The colour-blind
palette (Settings) changes the axis colours; the High contrast theme draws heavier lines.
The handle under the pointer turns yellow (white with the colour-blind palette).

- **Space** (next to the buttons): **World**, **Local** (the bone's own axes) or **Parent**
  (the axes of its parent). **Pivot**: the head of the active bone or the **Selection
  centre**.
- **Drag** a handle to transform the selected bones. The bones move while you drag, and the
  status bar shows the numbers (distance, angle or scale factor). One drag is one undo step.
- **Esc** or a **right-click** during a drag cancels it. The bones go back exactly where
  they were and nothing is added to the undo list.
- Hold **Ctrl** while dragging to snap to steps. The steps are in **Settings → Gizmo snap**:
  distance 0.1, angle 15° and scale 0.1 by default. There is no snapping to the grid.
- With several bones selected, they move together about the pivot. A selected bone below
  another selected bone follows its parent and is not moved twice.
- In **rig mode** the gizmo changes the rest transform, the same edit as the Inspector
  fields (so a linked mirror partner follows). In **pose mode** it changes the pose; the
  pose is not saved and not part of undo, and no key is made.
- A move is exact. A rotation or scale under a parent that is both rotated and scaled
  unevenly can shear the bone, which a bone transform cannot hold; the nearest transform is
  used and the status bar says it is approximate.
- The gizmo does not act while you paint weights, while a landmark waits to be placed, or
  while a test motion or clip plays. A click on a handle never selects the bone behind it.

**Keyboard alternative.** Without a mouse, select the bone and press `Alt` with an arrow
key to nudge it by one step along the gizmo axes of the current mode: `Alt+Right` and
`Alt+Left` along +X and -X, `Alt+Up` and `Alt+Down` along +Y and -Y, `Alt+PageUp` and
`Alt+PageDown` along +Z and -Z. In Move mode a step is the snap distance, in Rotate mode the
snap angle, in Scale mode the snap scale. Add `Shift` for a tenth of a step. Each key press
is one undo step and the status bar tells what changed. Choose Move, Rotate or Scale with
`W`, `E` and `R`, or with the buttons, which `Tab` reaches. Like the other viewport keys,
these work only when no widget has the keyboard focus.

### Reuse a rig on another model

Build a rig once, then put it on other characters of any size.

1. Bind your rig to its model, then **File → Save skeleton…**. The file also stores the size
   of the model the rig was bound to; that is how the fit knows how big the rig is meant to be.
   It also stores which way the rig faces, read from its toes (or, without toes, from the
   bound model). From the command line, `bonewrite --import rigged.fbx --save-skeleton rig.bwskel`
   writes the same file (see the CLI reference).
2. Open the other model and choose **File → Load skeleton and fit to model…**. For a skeleton
   that is already in the scene, use **Edit → Fit skeleton to model…** instead.
3. In the **Fit skeleton to model** window:
   - **Target meshes**: the meshes to fit to. All visible unrigged meshes are ticked.
   - **Scale**: **Uniform** keeps the rig's proportions and scales it to the model's height (or
     length, for a lying creature). **Per axis** matches width, height and depth separately.
   - **Keep joints inside the mesh** moves joints that end up outside back in, but never by more
      than 15 % of the model's height. A joint that would have to move farther (a finger of a thin
      arm, a hand of a rig in another pose) stays where it is, counts as outside and is named in a
      warning: place a landmark on it.
   - **Mirror landmarks on a symmetric model**: a landmark you place on one side also places
     its partner on the other side.
   - **Bind with automatic weights** binds the meshes in the same step.
   - **Model faces**: **Detect** (the default) works out which way the model faces from its
     mirror plane and its feet, and turns the rig to face the same way. The line under it says
     what was found and how sure it is. When the model's facing is unclear (no clear mirror
     plane, no feet, a posed or non-human model), the rig is not turned, and the line and the
     notes say so: then choose **+X**, **-X**, **+Z** or **-Z**, or place two or more landmarks
     (they decide the turn). A turn is a quarter turn unless the model is clearly mirrored
     about a plane at another angle.
   - **Arms**: when the rig is in an A-pose and the model in a T-pose (or the reverse), each arm
      is turned about its shoulder to the direction of the model's arm, read from the mesh, before
      the joints are moved into it. The notes give the angle turned per side (and the angles the
      rig's and the model's arm had). If the rig's shoulder sits a little beside the model's arm
      (higher, lower, in front or behind), the whole arm is then moved across onto the model's arm,
      also when no turn was needed; the notes give the distance. Arms hanging straight down at the
      model's sides are read too, from slices of the mesh, as long as each arm is a surface of its
      own beside the body. When the model's arm is not clear (no arms, an arm merged into the body),
      or the rig has no humanoid arm, the arm is left alone and the notes say so. If the model is
      not in a rest pose and the fit says its facing is unclear, set **Model faces** first (from the
      command line: the `forward` fit option): the arms are looked for beside the rig's shoulders,
      so a rig turned across the model finds none.
      Placed wrists and elbows still win.
   - **Other limbs**: the legs of a four- or eight-legged rig, wings and other mirrored limbs
      (not a humanoid's arms and legs) are turned the same way, each about its root, to the
      direction the model's limb takes. A limb is matched only with its mirror limb (by name, or the
      limb at its mirror place when the names have no side): both must be clear on the mesh and, on a
      symmetric model, point the same way once mirrored. Otherwise both are left alone and the notes
      say why. Limbs shorter than 15 % of the rig are not looked at.
    - **Landmarks**: the important joints (hips, hands, feet, head, and so on). Each says **auto**
     with the position the fit gives it, until you press **Place** and click the model; the
     point snaps to the inside of the volume. Placed joints go exactly there and the others
     follow smoothly. **Auto** forgets a placed point. With **show** ticked the landmarks are
     drawn in the viewport while the window is open: green when placed, grey when automatic,
     orange for the one waiting for your click. The list says the same in text.
4. Press **Apply**. The fit is one undo step (`Ctrl+Z`). The status line and the notes give the
   scale, the facing turn, the landmarks used, joints moved into the mesh, joints still outside, and pairs that
   are not mirror images. They also warn when the model is very different from the rig's own
   (for example a much wider body).

Without landmarks the rig is scaled, grounded and centred on the model, so it fits a model
with the same proportions. For a model with other proportions, place a few landmarks
(hands, feet, head). Names, hierarchy, constraints, attributes, selection sets and roles stay
as they are. IK targets and poles move with the rig, and distances scale. Animation
retargeted to the original rig plays on the fitted one.

A skeleton that is already bound to a mesh is not refitted (that would distort its mesh):
**Edit → Fit skeleton to model…** adds a copy and fits the copy.

Skeleton files saved before this version have no model size. They still fit, scaled by the
bones instead (a little larger than exact); the notes say so. Files without a stored facing
read it from the rig's toes; a rig without toes is then only turned when you choose the
facing.

**Rig transfer wizard.** The Workflows panel's **Rig transfer** section puts a rig straight onto
another mesh already in the scene: pick the skinned **Source** mesh and the **Destination** mesh,
set **max distance (m)** (vertices farther from the source surface take their nearest bone) and
press **Transfer rig**. The destination is bound to the source's skeleton with the source's weights
transferred (closest surface point, barycentric), in one undo step.

**Save as template.** **Rig → Save as template…** turns the selected bone's skeleton into
a template of your own:
- choose an id and a name, and tick the joints that should be landmarks;
- the file goes to the `templates` folder in your user data folder;
- it then appears in **Workflows → Templates** next to the built-in ones, and generating it
  at its default size gives back the same skeleton;
- the notes list what a template cannot keep (for example joint limits or constraints other
  than IK, limits, hinge, ball, slider, fixed and aim);
- a template cannot use the id of a built-in template, and **Replace** is needed to overwrite
  your own.

From the command line:

```
bonewrite --import model.fbx --fit-skeleton biped.bwskel --fit-options '{"bind": true}' --export rigged.glb
bonewrite --import "models/*.obj" --fit-skeleton biped.bwskel --target glb --out-dir rigged
bonewrite --import rigged.glb --save-template my_biped
bonewrite --import character.glb --transplant muscle-rig.glb --export fitted.glb
```

`--fit-options` takes `meshes`, `scale` (`uniform` or `per_axis`), `landmarks`
(`{"hand.L": [x, y, z]}`, world positions; `"bone#tail"` for a tail), `forward`,
`snap_to_volume`, `mirror` and `bind`. `--transplant` replaces the scene's skeleton
with another file's first skeleton (a human-muscle-rig GLB, a project, ...): it is
fitted to the meshes (a +Z-facing source is flipped to -Z, scaled and grounded),
every mesh is rebound with automatic weights, and the source's clips and credit
are carried over. See `docs/CLI_REFERENCE.md`.

### Automatic assistance (Assist panel)

The **Assist** panel suggests, and never changes the scene by itself.

1. Select a mesh (or leave nothing selected: the first mesh with triangles is used).
2. Press **Analyse**. The analysers look for a mirror plane, a curve skeleton, a humanoid
   skeleton, rigid parts and initial weights. A line shows vertex, triangle and island counts,
   and warnings about mesh quality. The analysis runs in the background: you can keep
   working, and the panel shows the elapsed time and a **Cancel** button (cancelling keeps
   the previous proposals). If you edit the scene meanwhile, the results are marked as
   computed before your edit. If you open another document, the result is discarded.
3. Each proposal shows a label, a confidence level (high, medium or low) with a percentage,
   its evidence and warnings, and its metrics. Select one to see it drawn in the viewport
   (switch this off with **Preview in viewport**).
4. **Accept** applies the proposal as one undo step. It leaves the list. **Dismiss** removes it.
5. After any edit, the remaining proposals may no longer fit. The panel warns that the
   scene changed. Press **Analyse** again.

An analyser that finds nothing useful is listed under **Not proposed**, with the reason.
For example, the humanoid analyser says when the mesh does not look like a standing
humanoid. The same analysers run from the command line with `--propose` and `--apply`.

#### Skeleton suggestions from an external rigger

Bonewrite ships no machine-learning model and downloads nothing. If you run
an auto-rigging tool yourself, under its own licence, have it write a
`bonewrite.suggestion/1` JSON file (joints, parents, optional weights and
what produced them; the format is in `SUGGESTION_JSON.md`). Then:

1. Press **Load skeleton suggestion…** and pick the file. Analyse runs with it.
2. The suggestion appears as **Suggested skeleton from <tool>** (`skeleton.learned`) next to
   the other proposals. Its confidence is measured by Bonewrite (joints inside the mesh,
   coverage, symmetry pairing, clean roots, bone lengths). The model's own confidence is
   only shown as the metric `learned.model_confidence`, so a suggestion that claims
   certainty cannot outrank a better curve skeleton.
3. Its evidence lists the tool, model, hash and the licence the tool declares. Its first
   warning says that Bonewrite did not produce or verify the model, and that its licence and
   training data are your responsibility.
4. **Accept** builds the skeleton as one undo step. Edit it with the rig tools like any other
   skeleton. The provenance is stored on its root bone and kept in the project.
5. Press **Analyse** again for weights: automatic weights by default. With **Use suggested
   weights** ticked, the file's own weights are also proposed (`weights.learned`) when they pass
   the skin check. Rejected weights are named with `LEARNED_WEIGHTS_REJECTED` on the
   automatic weights proposal.

A problem with the file (an unknown schema, a parent cycle, a `NaN`, too many joints) is
listed under **Not proposed** as `learned`, with the JSON path. The other analysers still
run. **Forget suggestion** analyses without it again.

### Templates

**Workflows → Templates** builds a skeleton from a template. The built-in templates are:
biped, quadruped, bird, dragon, arachnid, snake, fish, tentacle, mech arm, vehicle, robot,
face and generic limbs. Template packs from plugins add more.

1. Pick a template, set its **size** and its parameters.
2. Optional: **Landmarks**. Press **Place** next to a landmark, then click the model. The
   point snaps to the inside of the volume. Placed landmarks are listed in bold. **show** draws
   the markers; **Clear all** resets them.
3. **Generate new skeleton** builds the whole template as one undo step.
   With a bone selected, **Generate under selected bone** adds it there, and
   **Attach module** adds one module of the template (creature builder).
4. **Auto-rig creature** (roadmap feature 12) does the whole job in one click and one undo
   step: generate the template as a new skeleton, fit it to the selected mesh, bind the mesh
   with automatic weights and add a pure-IK IK/FK blend entry for every two-bone IK chain.
   Placed landmarks and parameters are used when set. Select a mesh first.
5. **Test motion** has **T-pose** and **A-pose** buttons that straighten the arms in the rest
   pose, and a list of test motions to preview in pose mode.

### Bind and automatic weights

Open the **Skin** panel and select a mesh.

1. Under **Bind**, choose the skeleton and a method:
   Auto (by mesh quality), Heat diffusion, Bounded biharmonic, Geodesic voxel, Envelope or
   Rigid islands. Set the maximum number of influences and the prune threshold.
   **Symmetric** computes one side and mirrors it.
2. Press **Bind with automatic weights**. A progress bar shows the stages. **Cancel** stops it.
   The job runs in the background.
3. When the mesh is already bound, the button is **Re-bind**. The option **Keep existing
   weights when re-binding** controls whether the old weights are kept. **Recompute selected bones**
   redoes the vertices that the selected bones dominate.
   **Unbind** removes the skin. **Re-capture bind matrices** keeps the weights.
   **Rebuild rig on mesh** re-fits the bound skeleton to the mesh's current geometry (after a
   retopo, shape edit or LOD swap), re-captures the bind matrices and recomputes automatic
   weights in one undo step; bone names, hierarchy and constraints survive.
   **Transfer weights** copies weights from another bound mesh (closest surface within a distance).
   **Add ribcage from body shape** is for a body that has no rib geometry, when its chest
   bulges or moves with the arms as they rise. It adds rib bones inside the chest at each upper
   spine bone, read from the body's shape, and recomputes automatic weights on every mesh bound
   to the skeleton. The weight of each rib goes to its spine bone, so the chest follows the
   spine and you never animate the ribs. It is one undo step. It replaces the weights of those
   meshes, including any you painted.
   **Add soft tissue (breasts, glutes, belly)** adds a jiggle bone with a spring inside each
   breast, each buttock and the belly, found from the body's shape. Each takes a smooth share
   of the trunk's weight over its soft mass, so the skin there lags and settles when the body
   moves; arms and legs keep their weights. The springs play live in the viewport and are
   baked to keys on export. It needs a humanoid skeleton (hips, neck, upper and lower legs,
   upper arms) with bound meshes. Run it once, after **Add ribcage from body shape** if you use
   both. It is one undo step.
   **Add pelvic soft tissue (opening)** lets the opening between the legs part a little when
   the thighs spread: in jumping jacks, squats and wide dance steps, not when walking. It
   finds the opening's walls from the body's shape and adds a blend shape per side that moves
   that side's walls out, about 2.5 mm each on a 1.6 m figure (scaled to the hip width), with
   a pose driver on each thigh that sets it. The weights and the bones do not change, so
   it can run after **Add soft tissue**. Exports bake it to morph keys. It needs a humanoid
   skeleton with bound meshes whose legs close at the midline, and refuses a body where no
   opening is found. It is one undo step.
   **Drive pelvic opening with 2 selected bones** does the same with two bones you drew at
   the opening instead of shapes (select both, Ctrl+click the second). They are put under the
   hips and widen sideways when the thighs spread, half per thigh, taking skin weight only
   from bones that move with the hips, so every other pose stays as it was. It removes the
   pelvic soft tissue shapes. A bone drawn outside the skin slides back along itself to just
   inside, and a tail that leaves the body is shortened. Vertices already on 4 bones are left
   as they are. Exports bake it to scale keys. It is one undo step.
4. **Preview** chooses linear blend skinning (LBS) or dual quaternion skinning (DQS) for the
   viewport only. Exports always carry LBS weights. **Envelopes** draws the envelope shapes
   of deform bones.

### Weight painting

1. Under **Weight paint**, tick **Weight paint mode**. The mesh turns into a heatmap of the
   active bone's weight.
2. Pick a bone in the bone list. Tick the lock box next to a bone to protect it from painting
   and cleanup.
3. Choose a brush: Add, Subtract, Replace, Smooth, Blur, Average, Gradient, Smear or Erase.
   Set radius, strength, value (for brushes that use one) and falloff.
   **Auto-normalize** keeps weights summing to one. **X-mirror** also paints the mirrored side.
4. Drag on the mesh to paint. **Alt+drag** orbits the camera. One stroke is one undo step.
   A Gradient stroke runs from where you press to where you release.
5. **Show** switches the heatmap between the active bone and **Problems**.
   Outside weight-paint mode, the Rig panel's **Bone heat** checkbox colours every skinned mesh
   in the viewport the same way, with a mode selector: **Active bone**, **All bones** (a rainbow
   by bone index), **Influence count** (grayscale) and **Problems** (red).
6. **Cleanup** has Normalize, Limit (maximum influences), Prune, Smooth and Mirror
   (+ → − or − → +). Locked bones are respected.
7. **Validation** lists unweighted vertices, weights that do not sum to one, negative or
   invalid weights, too many influences and more. **Stress test** rotates every deform bone
   by ±90° about each axis and flags collapsing triangles. **Check rig** checks the whole
   scene in one pass: deform bones with no children (the leaves that break engine hand and
   foot bones), zero-length bones, collinear joints (where two-bone IK goes singular), the
   weight problems above and the collapse hot spots. The summary line turns green when the
   rig is clean; each issue names its bone or mesh.
8. **Weight table** lists the vertex weights in pages. Filter by all vertices, the paint bone
   or the problem vertices.

### Pose mode

Tick **Pose mode** in the Rig panel. You can then pose bones to test the rig.

- Select a bone and change its local transform in the Inspector, or use its Rotate buttons.
- Constraints are evaluated. The Rig panel shows how many were applied, skipped or out of reach.
- **Reset bone pose** and **Reset pose** return to the rest transforms.
- **Settle physics** settles the spring bones onto the current pose (the gravity droop and
  spring relaxation applied once) and keeps the result as the working pose, so a relaxed stance
  can be posed further.
- The pose is a test. It is **not saved** and not part of undo.
- **Pose library** saves the current pose under a name and reapplies any saved pose with an
  **Apply blend** weight (0 leaves the pose as it is, 1 sets every covered bone to its stored
  transform). Saved poses live in the project, are undoable and appear in the plugin rig JSON.
- **Workflows → Test motion** plays a motion on bones that have a role, and **Expressions**
  has sliders for facial expressions. **Generate face blendshapes** turns a face video (MP4/MOV)
  into the 52 ARKit blend shapes on the selected mesh plus a clip that drives their weights, one
  key per frame; sculpt the new shapes and press **ARKit 52** or **VRM** to map them to
  expression presets. **Lip sync from audio** (WAV/MP3) does the same for dialogue: the mouth
  ARKit shapes follow the recording's energy, or **Lip sync (15 visemes)** drives the classic
  viseme shapes (sil, PP, FF, ... aa, E, I, O) instead; both are one undo step.
- **Face rig (bones)** puts five face bones (head, jaw, both eyes, mouth) on the selected mesh
  from its shape and binds every vertex to its nearest face bone, in one undo step. It is an
  ordinary skeleton, so the rig tools work on it, and the jaw and mouth bones drive the face
  without blendshapes.

### Animation clips (Timeline panel)

A clip is a saved animation: keys over time for bones, nodes and morph weights. Clips are
part of the scene, so they are kept in a `.bonewrite` project and exported to glTF/GLB, FBX
and BVH. OBJ, STL and PLY drop them, and the export report says so.

- **Bake a motion.** In **Bake motion**, choose a motion, the keys per second, the number of
  loops and, if you like, a name, then press **Bake**.
  - The motions are the same as **Test motion**: walk, run, idle, tail sway, wing flap, jaw
    test, wheel spin, hinge sweep, twist and bend.
  - A motion needs bones with the matching role: walk needs legs, wing flap needs wings, and
    so on. A motion that does not fit the rig is greyed out, and hovering over it says why.
  - The clip loops seamlessly. Baking again with the same name replaces the clip.
- **Play a clip.**
  1. Pick it in the clip list, which shows each clip's length and channel count.
  2. Tick **Preview clip**, or press **Play**. Pose mode turns on.
  3. Use **Play/Pause**, **Stop**, the step buttons (one frame at 30 fps), **Loop**, **Speed**
     (0.1× to 4×) and the **Time** slider.
  - `Space` plays and pauses while the Timeline is open and no control has the focus.
  - Turning pose mode off, or starting a test motion, ends the clip preview.
- **Rename and Delete** act on the selected clip. Baking, renaming and deleting are undo steps.
- **Clip tools** (roadmap feature 17). **↑/↓** move the selected clip up or down in
  the list. **Blend** mixes two clips (pick A and B, set the 0-1 weight) into a new clip:
  translations and scales lerp, rotations slerp and morph weights blend. **Slice** cuts the
  selected clip to the **from**/**to** window into a new clip; keys outside the window are
  dropped and the edges are interpolated. All three are undo steps.
- **Retime and Smooth** (roadmap feature 28) act on the selected clip in place. **Retime ×**
   scales every key time (×0.5 halves the duration, ×2 doubles it). **Smooth** replaces each
   key's values with the mean of its neighbours (the window shrinks at the ends), keeping the
   times; 0 leaves the clip as it is. Both are undo steps.
- **Clips from other files.** An imported clip plays the same way. If some of its channels
  aim at bones that are not in the scene, the panel says how many were skipped.

### NLA layers (animation layers)

Layer clips on tracks without touching them, like Blender's NLA or Maya's NLA (roadmap
feature 16). In the Timeline panel's **NLA layers** section:

- **Add track** creates a named, empty track. Each track holds strips: a clip placed at a
  start time with a time scale, a blend mode and fades.
- A strip's **clip** picker chooses which clip plays; **t** is its start time in seconds,
  **scale** stretches its keys, **in**/**out** are the fade-in/out seconds. The blend mode
  says how the strip combines with what came before it: **Replace** (the strip's value wins,
  fades blend it in), **Add** (the strip's deviation from its clip's rest value is added),
  **Multiply** and **Max** (per component; rotations keep the one further from rest).
- **+ strip** adds the Timeline's selected clip to the track; **−** removes a strip;
  **− track** deletes a track. Every edit is an undo step.
- **Preview NLA** plays the layered result in the viewport with its own Play/Pause, Stop and
  Time slider. It replaces the FK pose like a clip preview does; nothing is saved.
- **Bake NLA** samples the whole layered result at the timeline's fps into one new clip.

The command line (`bonewrite --animate`) and the MCP tool `animate_model` bake the same motions.

### Mechanical components (wheels, pistons, hinges, look-at)

One-click rig components for vehicles, machines and props, in the Constraints section of the
Rig panel. Select the bone the component acts on (the **owner**) and, for the driven
components, the bone that drives or is aimed at (the **second selected bone**); press **Add
component**:

- **wheel**: free rotation about the bone's local X axle plus a driver that copies the drive
  bone's X rotation (ratio and offset are editable in the constraint's settings).
- **piston**: translation along the bone's local Y axis within its length plus a driver from
  the drive bone's Y translation.
- **hinge**: rotation about a pin (local X), limited to ±90°.
- **look_at**: aims the bone's +Z at the target with +Y up (a head or turret tracking a bone).
- **eyes**: aims the bone's +Z at the target like look_at, clamped to a socket cone (the
  **socket cone** slider, default about 29° like a human eye); the eye keeps +Y up as far as
  the cone allows. Add one per eye bone and aim both at the same target bone.

Wheels and pistons add their mechanism and driver together in one undo step. With a point
target instead of a bone, the drive source falls back to the first rig attribute. The added
constraints are ordinary constraints: edit their axis, limits, ratio and clamp in the
constraint rows.

**Bone-chain components** continue the selected bone with a preset chain (the **Bones** count
overrides the preset, 1–20; 0 uses the default): **leg** (hip, knee ±90°, ankle ±45°, foot,
toe), **arm** (shoulder, elbow ±90°, wrist, hand), **spine** (5 bones), **tail** (6 bones,
spring spline), **wing** (shoulder, elbow ±60°, wrist, 3 feathers), **tentacle** (8 bones,
spring spline), **finger** (proximal, middle, distal), **jaw** (jaw ±45°, tip), **neck** (3,
spring) and **ear** (2, spring). Chain, hinges and springs land in one undo step; weight the
new bones with Auto weights or weight paint.

### Spring bones (secondary motion)

A spring bone follows its animated pose loosely: it lags behind, swings past, bounces and
droops under gravity. Use it for hair, tails, ears, antennae, cables and soft parts such as
bellies.

- **Add a spring.** Select a bone and press **Add jiggle bone** in the Constraints section of
  the Rig panel. This adds a child bone from the middle of the selected one, half as long, with
  a spring on it, in one undo step. Weight the new bone to the part it should move (paint it,
  or run Auto weights again). To put a spring on an existing bone, pick `spring` in the
  constraint type menu and press **Add**.
- **Settings** (each drag is one undo step):
  - **stiffness** (N/m): how hard the bone is pulled back to its animated pose.
  - **damping**: 0 bounces on and on; 1 swings past once and comes back without bouncing.
  - **mass** (kg): heavier bones lag and droop more. The droop is about mass × gravity ÷
    stiffness.
  - **gravity Y** (m/s²): −9.81 is Earth; 0 turns gravity off.
  - **swing limit**: the largest angle away from the animated pose (60° by default).
  - **move limit**: lets the bone's head move too, up to this many metres (a bounce).
- **See it move.** In Pose mode the springs run live. Moving a bone wakes them up and they
  settle within a few seconds. While a clip or test motion plays, the springs follow it, and
  what you see is what the export bakes. Seeking, stepping back, a loop wrap and any edit start
  the simulation over, so the same time always shows the same pose. Gravity droop is there at
  the first frame.
- **Export.** Other programs can't read spring settings, so every export except a
  `.bonewrite` project bakes them into keys: each clip is simulated at the profile's frame rate
  (30 fps if it has none) and the spring bones get rotation keys, plus translation keys when
  they have a move limit. A clip whose last pose equals its first is treated as a loop and
  baked seamlessly. The report says `PROFILE_SPRINGS_BAKED`. A scene with springs but no clip
  reports `PROFILE_DYNAMICS_NO_CLIP` and exports the rest pose. A profile with
  `"bake_dynamics": false` drops the springs and reports `PROFILE_DYNAMICS_DROPPED`.
- The `.bonewrite` project keeps the spring settings, so you can change them later.

### Pose drivers and corrective shapes

Linear blend skinning (what every format and engine uses) thins elbows and knees as they
bend and pinches a forearm as it twists. A *corrective shape* is a blend shape that puts the
volume back, and a *pose driver* turns it on as the bone reaches the pose it fixes.

- **Add a driver.** Select the bone (the forearm for an elbow) and press **Add pose driver**
  in the Rig panel's **Pose drivers** section. **full rotation** reads the whole rotation;
  **swing only** ignores twist about the bone (shoulders, hips).
- **Add a pose.** Turn on Pose mode, bend the bone to where the fix is needed and press
  **Add pose from current**. Then pick the shapes it sets with **Add shape…** and their
  weights. Between poses the weights blend smoothly; at the rest pose they are 0. The
  **radius** (automatic by default) is how far from a pose its shapes fade out.
- **Automatic corrective.** In the pose, press **Automatic corrective: <mesh>**. Bonewrite
  compares the mesh with dual-quaternion skinning (which keeps the volume), smooths the
  difference and stores it as a new blend shape that this pose drives, all in one undo
  step. Press it again for another shape (named `…_01`).
- **Sculpt a corrective.** Press **Sculpt** next to a shape a driver sets, pose the bone and
  drag on the mesh: **Grab** pulls the surface, **Smooth** evens out the correction,
  **Inflate** pushes it out (negative pulls in) and **Relax** evens out the vertex spacing.
  Each stroke is one undo step; Esc cancels it. Only corrective shapes can be sculpted, never
  the base mesh.
- **Export.** Engines don't read pose drivers, so every export bakes them into the morph
  weight animation of each clip (`PROFILE_POSE_DRIVERS_BAKED`), and the corrective shapes go
  out as ordinary blend shapes. The project keeps the drivers.

### Retargeting

Retargeting puts a clip made for one skeleton on another: a BVH motion capture, a Mixamo
download or a clip from another character. Open the **Retarget** tab (**View → Panels** if
it is not shown) with your rigged character in the scene.

1. **Load a motion.** Type the path of the motion file and press **Load motion**, or press
   **Browse…**. Any format Bonewrite imports works (BVH, glTF/GLB, FBX, a `.bonewrite`
   project). Loading changes nothing in the scene.

   **The motion library.** A motion that loads is copied into the `motions` folder of your
   user data folder (see [Where Bonewrite keeps files](#where-bonewrite-keeps-files)) and
   used from there. Your original file is not changed or moved. **Browse…** opens in that
   folder, so the motions you have used before are all in one place, and **Open motion
   library** shows it in your file manager. Loading the same file again reuses its copy. A
   different file with a name that is already taken is kept as `Walk (2).fbx` and so on. A
   `.gltf` motion gets its own folder with its `.bin` and image files. A file that does not
   load is not copied. The panel shows which folder is the library.

   **Choose library folder…** makes any folder the library, for example the folder your
   motions are already in. A motion in that folder (or a folder inside it) is loaded where
   it is and nothing is copied; a motion you load from somewhere else is copied into it.
   Bonewrite remembers the folder for the next start.

   **Motions in the library** lists every motion file in the library folder and in the
   folders inside it (`Dance/Salsa.fbx`). Click one to load it. This is the easiest way to
   load a motion. Double-clicking a motion file in your file manager does not open it in
   Bonewrite, because a motion is put onto the scene you have open. Use **Open motion
   library** to add or remove files, then **Refresh** to see them in the list.
2. **Pick the clip** in **Source clip**. By default it is the first clip that moves bones.
3. **Check the bone map.** Each row is one bone of your character, with the source bone it
   follows and why it was chosen:
   - `humanoid`: both bones carry the same humanoid name, for example from the biped template.
     If few rows match because your bones have plain names, give the main bones their
     **Humanoid** name in the Inspector and connect them into one tree with **Set parent**
     (see [Draw and fix a skeleton with the mouse](#draw-and-fix-a-skeleton-with-the-mouse)).
   - `humanoid_alias`: a known naming convention gives the humanoid name (Mixamo
     `mixamorig:LeftArm`, BVH `LeftUpLeg`, Unreal `upperarm_l`, Blender `upperarm.L`).
   - `name`: the same name and side once a namespace such as `mixamorig:` is removed, or the
     same name without trailing digits (`spine_02` and `Spine`).
   - `structure`: the bone that joins the two legs (hips) or the two shoulders (chest).
   - `override`: your choice. Pick a source bone, **Unmapped** or **Automatic** in the row's
     list. **Reset map** clears your choices.
4. **Options.**
   - **Resample at a fixed rate**: keys per second of the new clip. Otherwise the clip has a
     key wherever the source has one.
   - **In place** removes the forward and sideways motion of the root; the bounce stays.
   - **Set the root motion scale**: otherwise the root motion is scaled by the ratio of the
     hip heights, so a short character takes shorter steps.
   - **Copy translations of non-root bones**: off by default, because most motions only
     rotate them.
   - **Align rest poses**: on by default, so a T-pose capture fits an A-pose character.
   - **The first frame is the source's reference pose**: for captures whose rest pose is not
     a T-pose; the first frame is matched to your character's rest pose.
   - **New clip name**: empty keeps the source clip's name. A clip with the same name is
     replaced.
5. Press **Retarget clip**. The clip is added in one undo step and selected in the Timeline.
   The fidelity report lists what was not carried, for example bones with no match
   (`RETARGET_TARGET_UNMAPPED`, they keep their rest pose), moving source bones with no target
   (`RETARGET_SOURCE_UNMAPPED`) and scale channels (`RETARGET_CHANNELS_IGNORED`).
   Bones the source has nothing for, such as hands and toes under a BVH without them, keep
   their rest pose relative to their parent.
6. Or press **Check retarget** first (roadmap feature 18): it plans the retarget without
   changing anything and scores the result 0-100%: bone-count mismatches, chain-length
   mismatches (a mapped bone whose length ratio strays from the median), joint-limit
   violations, clipping (hands and feet passing through the torso) and foot sliding, each
   with a fix suggestion.

**Facing and sides.** Before transferring, Bonewrite lines up the two characters' left, up
and forward directions, so the motion plays in your character's own frame: it walks towards
its toes and each left source bone drives your character's left-labelled bone. Some rigs
(Bonewrite's own template among them) have their `.L` side on the other side of their facing
than a BVH capture; the report then says *mirrored* (`RETARGET_FRAME_MATCHED`). Forward is
read from the toe bones, else from the capture's travel or knee bend. When a skeleton has no
toes it is assumed (`RETARGET_FACING_ASSUMED`); if your character then walks backwards, its
left and right labels are swapped. Forward is measured to the tip of the toe, so a foot bone
that runs from the ankle back to the heel still faces the right way.

**High-heeled feet.** If a foot bone runs from the ankle to the heel of a shoe and the toe bone
from the heel to the shoe tip, the foot is treated as a heeled foot. It keeps your shoe's angle,
points where the motion's foot points and follows every turn of it. The toe bone is not
animated, so the sole stays straight; the motion's toe bend is not used. The report lists the
feet (`RETARGET_HEELED_FOOT`).

**Upright torso.** Some motion files have a misplaced joint in the spine, neck or head (in some
Mixamo downloads the `Head` joint is 11 cm behind the neck). When such a bone in the motion
leans more than 45 degrees from upright at rest, but yours does not, your bone is kept upright
at rest. Otherwise the head would hang forward or back for the whole clip. The report lists the
bones (`RETARGET_TORSO_UPRIGHT`). The motion still bends and turns them.

**IK controls.** An IK target or pole bone that nothing maps (such as `ik_hand.L`) is keyed
to follow the retargeted arm or leg, so the IK keeps the transferred pose instead of pulling
the limb back to the control's rest position (`RETARGET_IK_TARGETS_FOLLOW`). Other enabled
constraints on moved bones, such as aim or copy-transform, still act on top of the clip; the
report lists them (`RETARGET_CONSTRAINTS_ACTIVE`) so you can disable them if they fight it.

**Foot locking** (off by default). A character with very different leg proportions can
slide its feet (`RETARGET_NO_CONTACT_SOLVE`). Open **Foot locking** and tick **Lock feet in
contact** to pin each foot while it is on the ground. The leg is re-solved with two-bone IK,
the knee keeps bending the way the motion bends it, and the result is ordinary keys.
- A foot is *in contact* while it is low and slow:
  - **Contact height**: 0.05 leg lengths above the ground by default.
  - **Contact speed**: 0.5 leg lengths per second by default.
  - The thresholds are in leg lengths, so they suit any character size.
- **Release factor** (2 by default) makes it let go only at twice those values, so a
  jittery foot does not flicker.
- **Shortest contact** (0.1 s) ignores brief touches.
- **Blend keys** (3) eases the foot into and out of the lock, so it does not pop.
- The locked spot is the middle of where the foot slid.
- The ground is your character's lowest rest joint; after **Place on grid** that is the
  grid. Tick **Set the ground height** to give another one.
- **Left hand** and **Right hand** lock hand plants, such as in a crawl.

The report says what was locked (`RETARGET_FOOT_LOCKED`): contacts, locked keys, the
largest correction and the sliding before and after. It also lists effectors it could not
find (`RETARGET_FOOT_LOCK_SKIPPED`), and keys where the leg was too short to reach the
locked spot (`RETARGET_FOOT_LOCK_CLAMPED`). The pelvis is not lowered, so such a foot still
slides a little; a lower **root motion scale** helps there. A contact that runs across the
end and start of a looping clip is not locked.

**Resample a clip** (at the bottom of the panel) re-keys the clip selected in the Timeline at
a fixed rate, for example a 120 fps capture at 30 fps. Stepped keys stay stepped; smooth
(cubic) keys become linear keys. It is one undo step.

The command line (`bonewrite --retarget`, `--resample`) and the MCP tool `retarget` do the same.

### Rigid and mechanical binding

For machines and models made of separate parts:

- **Workflows → Rigid parts**: select a mesh, choose the pivot and joint type, and press
  **Rig parts (new skeleton)** (or **Rig parts under the selected bone**). It makes one bone
  for each connected part, with 100 % weights, as one undo step.
- **Workflows → Mechanical**: with a bone selected, add a **Hinge** (rotation about an axis within
  limits), **Suspension**, **Wheel**, a **Gear** or **Piston** (with a second selected bone), or
  **Repeat along** an offset (wheels, track links).
- The Assist analyser `rigid.parts` can propose the same split automatically.

### Export and the fidelity report

**File → Export…** opens the **Export** panel: choose an export profile (see
[Export profiles](#export-profiles); **generic** writes the scene as it is) and the output
file, then press **Export**. The format follows the file extension you choose. The
list holds the formats of the exporter plugins that are loaded: glTF and GLB, VRM, FBX, BVH,
COLLADA, USD, URDF/SDF, OBJ, STL, PLY and 3MF. glTF/GLB, FBX, USD and COLLADA keep skeletons,
skins, materials, textures and animation clips. OBJ, PLY and 3MF keep the mesh and its
base-colour textures, STL keeps the mesh only, and BVH keeps the skeleton and one clip. The
report lists what each one dropped.

Every import and export produces a **fidelity report**. Open it with **View → Fidelity
report**. Each entry has:

- a category: Read, Converted, Approximated, Dropped, Warning or Error,
- a severity: info, low, medium or high,
- a code and a message.

**Dropped** entries name data that the target format cannot hold. **Approximated** entries
name data that was changed to fit. The report opens by itself when an export fails.
After a successful export, open it yourself.

An export whose report has errors is blocked and nothing is written. The Studio offers
**Write despite errors** only when the export profile reports an error. The command line has `--force`.

To keep everything Bonewrite knows about a scene, save a `.bonewrite` project instead.

The capabilities of each format are in `docs/FORMAT_CAPABILITY_MATRIX.md`.

### Constraints in exported files

What happens to constraints, rig attributes and joint limits depends on the format (ADR-0056):

- **glTF, GLB and VRM** keep every constraint, opaque constraint and attribute exactly, in
  the scene's `extras`. Bonewrite reads them back, even when another tool reorders the nodes.
  Other glTF tools ignore them; the report says `GLTF_CONSTRAINT_EXTRAS_ONLY`.
  - VRM tools also see aim constraints and rotation-only copy constraints, written as `VRMC_node_constraint`.
  - `.vrm` files get this by default. For `.glb`/`.gltf` it is off unless the constraint came
    from a VRM file; set it with the export option `{"vrm_node_constraints": true}` (or `false`),
    for example `--export-options '{"vrm_node_constraints": true}'`.
  - glTF has no joint limits (`EXPORT_BONE_LIMITS_DROPPED`).
- **FBX** writes the kinds that FBX has a Constraint object for:
  - aim → Aim;
  - copy transforms → Position/Rotation/Scale From or Parent-Child;
  - child-of (several spaces: one weight per source, the active one at 100) → Parent-Child with offset;
  - two-bone IK and FABRIK → Single Chain IK.

  Joint limits and rotation-limit constraints become the bone's rotation limits. Everything
  else (CCD, distance, path, physics joints, drivers, world-point targets) is listed under `FBX_CONSTRAINT_DROPPED`. Use glTF or a `.bonewrite` project to keep those.
- **FBX import** reads constraints and rotation limits from Maya, MotionBuilder and other tools.
  The report lists what it simplified (`FBX_CONSTRAINT_APPROXIMATED`) and what it could not
  read (`FBX_CONSTRAINT_UNSUPPORTED`), naming the constraints. What Bonewrite cannot solve (lock,
  per-axis flags, offsets, source weights) is kept and written back on FBX export. Constraints on
  nodes and blends of several weighted sources are not imported.

### Export profiles

A game engine wants a rig in a particular shape: only the bones that deform the mesh, a
limited number of weights per vertex, sometimes one root bone or fixed bone names. An
**export profile** makes those changes on a *copy* of the scene just before writing; your
document keeps its control bones, constraints and names. Every change appears in the
fidelity report with a `PROFILE_*` code, before the exporter's own report.

| Profile | Format | What it does |
|---|---|---|
| **generic** | follows the extension | Nothing: the scene is written as it is (the behaviour without a profile). |
| **unity** | FBX | Deform bones only, at most 4 weights per vertex (Unity's default **Skin Weights: Standard (4 Bones)**), weights normalised, and a check of the 15 bones a Humanoid avatar needs. |
| **unreal** | FBX | Deform bones only, a single root bone (a bone `root` is added at the origin when there are several roots), at most 8 weights per vertex, weights normalised. |
| **godot** | GLB | Deform bones only, at most 8 weights per vertex (glTF `JOINTS_0` and `JOINTS_1`), weights normalised; humanoid bones get Godot's `SkeletonProfileHumanoid` names (`leftUpperArm` becomes `LeftUpperArm`), the 17 bones that profile requires are checked, and `:` and `/` in bone names become `_`. |
| **web** | GLB | Deform bones only, at most 4 weights per vertex (three.js and Babylon.js read one set of four), weights normalised. |

What the changes mean:

- **Deform bones only.** A bone whose **Deform** box is off (IK targets, poles, helpers) is
  removed when no vertex is weighted to it and no rigid part hangs on it. Its children keep
  their place in the world; their animation is re-expressed in the new parent's frame
  (`PROFILE_BONE_REMOVED`, `PROFILE_ANIMATION_REPARENTED`). Constraints that need the removed
  bone are removed too (`PROFILE_CONSTRAINT_REMOVED`). A non-deform bone that carries weights is
  kept and named (`PROFILE_NONDEFORM_BONE_KEPT`).
- **Weights per vertex.** A vertex with more weights keeps its largest ones and is
  renormalised (`PROFILE_INFLUENCES_TRIMMED`). Weight sets that do not add up to 1 are scaled
  to 1 (`PROFILE_NON_NORMALIZED_WEIGHTS`).
- **Single root.** `PROFILE_ROOT_ADDED` names the skeletons that received a root bone.
- **Checks.** Missing humanoid bones (`PROFILE_UNITY_HUMANOID_MISSING`,
  `PROFILE_GODOT_HUMANOID_MISSING`), rig constraints the engines do not import
  (`PROFILE_CONSTRAINTS_UNSUPPORTED`: bake the motion into clips first), duplicate bone names
  and a file extension that differs from the profile's format (`PROFILE_FORMAT_MISMATCH`)
  are warnings.
- **Units and axes are not changed.** The FBX file declares metres and +Y up, and glTF is
  always metres and +Y up, so engines that read the file's units import the rig at scale 1.
  The report adds the import settings to use (`PROFILE_IMPORT_SETTINGS`): in Unity keep
  **Convert Units** on; in Unreal Engine turn on **Convert Scene** and **Convert Scene Unit**.

**The Export panel.** Pick the profile in **Export profile**; **Profile rules** lists what it
does. Type the **Output file** or press **Browse…**; picking a profile changes the file's
extension to the profile's format. **Preview** shows, before anything is written, the bones
that will be removed and renamed, the vertices that lose weights, added root bones and every
finding. Errors (for example a preset that requires a single root) disable **Export** until
you tick **Write despite errors**. A `.bonewrite` project is saved without a profile.

**Presets.** Under **Save as preset**, type a **Preset name** and press **Save preset**: the
selected profile's rules are saved as `<name>.json` in the `export-profiles` folder of your
user data folder (see [Where Bonewrite keeps files](#where-bonewrite-keeps-files)). Edit the
file to change the rules, then press **Reload presets**. Built-in profiles are read-only. A
preset file looks like this; every key except `name` is optional and unknown keys are
errors:

```json
{
  "schema": "bonewrite.export-profile/1",
  "name": "my-unity",
  "engine": "unity",
  "extension": "fbx",
  "deform_only": true,
  "strip_leaf_bones": true,
  "max_influences": 4,
  "normalize_weights": true,
  "single_root": "off",
  "check_humanoid": true,
  "warn_constraints": true
}
```

The other keys are `description`, `exporter` and `export_options` (the exporter plugin and its
options), `humanoid_names` and `sanitize_names` (engine `godot` only), `fps` (resample every
clip, 1 to 240), `bake_dynamics` (default `true`: bake spring bones into keys at `fps`, or 30
when it is not set; `false` removes them, see [Spring bones](#spring-bones-secondary-motion))
and `single_root` `"require"` (an error instead of adding a root).
`strip_leaf_bones` also removes childless end bones that carry no weights and no humanoid
role.

The command line (`bonewrite --profile unity --export out.fbx`, `--list-profiles`) and the
MCP tools (`profile` argument, `list_profiles`) use the same profiles and presets.

### Batch export

One scene often has to go to several engines, and several files often go to the same
engines. Batch export writes each input to every **export target**: a format plus an
optional export profile. Each output goes through the same export path and profile as
**Export**, and each gets its own fidelity report. One failing target never stops the others.

**Export targets (Export panel).** Under **Export targets**:

- **Add target** adds the selected profile with its format.
- Each target has a **format** (any exporter's extension, or `bonewrite` for a project copy)
  and a **profile** (`none` or any profile or preset).
- Set the **Output folder** (empty means next to the source file; a relative folder is
  relative to it) and the **File name pattern**. The pattern uses `{name}` (the file name
  without extension; `untitled` for a new scene), `{profile}` (`none` without one) and
  `{ext}`. The default is `{name}_{profile}.{ext}`, and sub-folders such as
  `{profile}/{name}.{ext}` are allowed.

The list is **saved with the project** (`.bonewrite`), and every change to it can be undone.
A list written by a newer Bonewrite is shown read-only and kept as it is. Under **Target list
presets**, **Save target list** stores the list as `<name>.json` in the `export-targets`
folder of your user data folder, and **Load target list** brings one back.

**Export all** writes the open scene to every target. A progress bar and **Cancel** show
while it runs. Each result then lists its status, file and report entries:

- written;
- failed: the error is shown;
- blocked by profile errors: tick **Write despite errors** to write anyway;
- exists, not replaced: tick **Replace existing files** to replace it;
- cancelled.

All reports also go to the Fidelity report window. Other formats do not carry the target
list, and their reports say so (`EXPORT_TARGETS_NOT_WRITTEN`).

**File → Batch export…** writes many files to the project's targets. List input files or
folders, one per line, or use **Add files…** and **Add folder…**. A folder brings in every
file Bonewrite can open, in name order, and a `*` or `?` in the file name selects matching
files. Each input is read into a fresh scene; the open document does not change. Press
**Start**, and press **Cancel** to stop between files.

The command line does the same with `--import` (repeatable, folders and patterns),
`--target <format>` with `--export-profile`, `--targets <preset|file|project>`, `--out-dir`,
`--name-pattern` and `--overwrite` (see the CLI reference). The MCP tool `batch_export` does
it under the server's path rules.

### VRM avatars

The glTF plugin opens `.vrm` files, both VRM 1.0 and the older VRM 0.x, and writes VRM 1.0.

**Import.**

- Each humanoid bone becomes the bone's standard mapping `humanoid` (for example
  `hips`, `leftUpperArm`).
- VRM expressions become expressions. They keep their preset (`aa`, `blink`, `happy`, ...),
  overrides, binary flag and blend-shape weights.
- Data that Bonewrite has no editor for is kept and written back on export:
  - meta (name, authors, licence),
  - look-at and first-person settings,
  - spring bones and node constraints,
  - MToon materials,
  - the material colour and texture-transform parts of expressions.

  Node references inside this data follow the scene, so they still point at the right
  nodes after the export renumbers nodes.
- Skins that list the same joint nodes, as many VRM files do, become one skeleton on
  import (report `GLTF_SKINS_MERGED`), so a joint is one bone and spring bones and
  constraints move every mesh. Each mesh keeps its own inverse bind matrices. With the
  import option `merge_skeletons` set to `false` there is one skeleton per skin again:
  shared joints are duplicated (`VRM_SHARED_JOINTS`) and VRM references use the copy in
  the largest skin.
- **VRM 0.x** files are converted the way UniVRM migrates them (report
  `VRM_LEGACY_0X`):
  - the thumb bones are renamed (0.x `thumbProximal` is 1.0 `thumbMetacarpal`);
  - the presets are renamed (`a` becomes `aa`, `joy` becomes `happy`);
  - bind weights go from 0-100 to 0-1.

  The model is **not** turned around. VRM 0.x avatars face -Z, and VRM 1.0 avatars face
  +Z.

**Export.** Choose a `.vrm` file name. Bonewrite writes VRM 1.0 and checks the result first.
The export fails, and nothing is written, when:

- **Meta is missing** (`VRM_META_REQUIRED`). VRM 1.0 needs a `name`, at least one entry in
  `authors`, and a `licenseUrl`. Bonewrite never makes these up:
  - meta read from a VRM 1.0 file is reused;
  - in the Studio, type it into the **VRM** panel (below);
  - on the command line, give or override fields with
    `--export-options '{"meta":{"name":"...","authors":["..."],"licenseUrl":"https://vrm.dev/licenses/1.0/"}}'`;
  - a VRM 0.x licence is never converted to VRM 1.0 licence terms, so a 0.x model always
    needs this option.

  Wrong values for the licence choices (for example `commercialUsage`) are errors too
  (`VRM_META_INVALID`).
- **A required bone is not mapped** (`VRM_HUMANOID_REQUIRED`). The 15 required bones are:
  - hips, spine, head;
  - both upper arms, lower arms and hands;
  - both upper legs, lower legs and feet.

  The same bone must not be mapped twice. The bones must follow the VRM parent order, and
  `upperChest` and the finger tips need their parent bone mapped.
- **A node has a non-uniform (more than 1% apart) or a zero or negative scale**
  (`VRM_NODE_SCALE`). Apply the scale first.
- **The model does not face +Z** (`VRM_NOT_FACING_PLUS_Z`). The left arm must be on +X.
  Rotate the model 180 degrees about Y. This is usually needed for VRM 0.x models.

Two problems are only warnings:

- the arms are not in a T-pose (`VRM_NOT_T_POSE`);
- the feet are not near the ground (`VRM_FEET_NOT_ON_GROUND`).

For a VRM 0.x model exported as `.vrm`, the humanoid and the expressions are written as
VRM 1.0. Its 0.x-only spring bones, first-person settings and material properties are not
converted, and the report lists them (`VRM_LEGACY_0X_NOT_CONVERTED`).

A `.glb` or `.gltf` export of a VRM model also writes the VRM data: VRM 1.0 as VRM 1.0,
and VRM 0.x as VRM 0.x. The meta check and the humanoid checks above apply only to `.vrm`.

**The VRM panel.** The **VRM** tab (View → Panels) edits the VRM 1.0 meta that a `.vrm` export
writes. It works on any model, so a model that is not from a VRM file can be exported too.

- **Required meta:** `Name`, `Authors` (one per line) and `Licence URL`. The button **Use VRM
  Public License 1.0** puts `https://vrm.dev/licenses/1.0/` in the licence URL when you press
  it. Bonewrite never fills in a name, an author or a licence by itself.
- **Other meta:** version, copyright, contact, other licence URL, third-party licences and
  references (one per line). An empty field removes the entry.
- **Licence terms:** the four choices (`avatarPermission`, `commercialUsage`,
  `creditNotation`, `modification`) and the five yes/no terms (`allowExcessivelyViolentUsage`
  and so on). A choice left at **Not set** shows the VRM 1.0 default it stands for.
- **Export readiness:** lists the required meta that is still missing and which of the 15
  required humanoid bones are not mapped. If bones are missing, the panel points to
  **Workflows → Templates → Biped → Generate new skeleton**, which maps the humanoid names.
- **VRM 0.x models:** the panel shows the old 0.x meta (title, author, licence name and so on)
  read only. A 0.x licence is never converted. Read it and fill in the VRM 1.0 fields yourself.

Text fields apply when you press Enter or leave the field; choices and tick boxes apply at
once. Each change is one undo step (`Ctrl+Z`). The panel keeps the rest of the VRM data
(humanoid, look-at, first-person, expressions and the thumbnail image) as it is. The meta is
saved in `.bonewrite` projects.

### USD files

Bonewrite opens `.usd`, `.usda`, `.usdc` and `.usdz` files and exports `.usda`, `.usdc` and
`.usdz`, using
UsdSkel for skeletons, skin weights, blend shapes and animation (ADR-0058). Pick the format
by the file extension, in the Studio's export dialog or on the command line:

```text
bonewrite --import character.glb --export character.usdz
```

**Export.**

- The file is Y up, in metres (`upAxis = "Y"`, `metersPerUnit = 1`).
- Each skeleton gets its own `SkelRoot`, with a `Skeleton` and the meshes skinned to it.
  Meshes and objects without a skeleton are plain `Xform` and `Mesh` prims.
- USD names may only contain letters, digits and `_`, and cannot start with a digit. Other
  characters become `_`, a name starting with a digit gets a leading `_`, and repeated
  sibling names get `_1`, `_2`, ...
  - Renamed objects are reported as `USD_NAMES_SANITIZED` and renamed bones as
    `USD_JOINTS_SANITIZED`.
  - The original bone names are kept in the skeleton's `jointNames`, and the original
    object names in the file's custom data, so Bonewrite opens them with the old names.
- Skin weights are sorted, and normalised if they do not sum to 1 (`USD_WEIGHTS_NORMALIZED`).
- Every clip becomes a `SkelAnimation`, and the first one plays by default.
- Materials become `UsdPreviewSurface`.
  - With `.usda`, textures are written next to the file as `<name>_<texture>.png` (or
    `.jpg`), so copy them together.
  - A `.usdz` package holds the layer and its textures in one file.
- Rig data that USD has no place for (constraints, bone roles and lengths, selection sets,
  expressions and so on) is stored in the file's custom data (`USD_RIG_IN_CUSTOMDATA`).
  Other programs ignore it; Bonewrite restores it when it opens the file.

**Import.**

- Z-up and centimetre files are converted to Y up, metres (`USD_SPACE_CONVERTED`). A file that
  does not say its unit is read as centimetres, the USD default (`USD_UNITS_FALLBACK`).
- Polygons are triangulated, and every `SkelAnimation` in the file becomes a clip.
- Sublayers, references and payloads to other `.usda` or `.usdc` files next to the file, and the selected
  variants, are followed (`USD_COMPOSITION_FLATTENED`).
- What Bonewrite cannot follow, such as value clips, web or search-path assets and layer
  offsets, is listed by name in `USD_COMPOSITION_UNSUPPORTED`. A referenced file that is
  missing is reported as `USD_COMPOSITION_UNRESOLVED`.
- Lights, cameras and other non-geometry prims become plain objects (`USD_PRIM_UNSUPPORTED`).

**Binary USD (USDC).** Binary files, the format most tools write, open like text ones
(ADR-0075). This covers a `.usdc` file, a `.usd` file holding binary data, a `.usdz` whose
layer is binary, and binary sublayers and references.
- The report says the layer was binary (`USD_USDC_LAYER`).
- Anything in the file that Bonewrite does not read is listed in `USD_USDC_UNREAD`.
- Files from very old or very new USD versions (binary format before 0.4.0 or after
  0.13.0) stop with `USD_USDC_VERSION_UNSUPPORTED`, which names the version.
- To export binary, pick the `.usdc` extension. Textures are written next to the file, as with
  `.usda`. A `.usdz` package still holds a text layer.

Not supported, and reported when found: blend-shape in-betweens, subdivision (the control
cage is imported), point-cache animation (only the first frame is read) and UDIM textures.

### URDF and SDF robot files

Bonewrite opens robot descriptions in `.urdf` and SDFormat `.sdf` / `.world` (SDF 1.6 to
1.9). It exports `.urdf`, or `.sdf` (written as SDF 1.9) (ADR-0059):

```text
bonewrite --import arm.urdf --export arm.sdf
```

**Import.**

- Each robot (or SDF model) becomes one skeleton. Every link is a bone, and the joint origin
  is the bone's rest pose. Robot files are Z-up, so they are converted to Y-up.
- Revolute and continuous joints become hinge constraints. Prismatic joints become sliders,
  fixed joints fixed constraints, SDF ball joints ball constraints, and `<mimic>` a driver.
  Limits, effort, velocity, damping and friction are kept. Other joint types (floating,
  planar, universal, …) are kept as bone data and written back (`URDF_JOINT_UNMAPPED`).
- Every visual becomes a mesh bound rigidly to its link. Boxes, cylinders, spheres, capsules
  and ellipsoids are turned into meshes, and `<material>` colours become materials.
- Mesh files (STL, OBJ, COLLADA) can be relative paths, `package://NAME/...` or
  `model://NAME/...`.
  - Package URIs are looked up below the folders in the `package_paths` import option, then
    below the robot file's folder and its parents: `--import-options '{"package_paths":["src"]}'`.
  - Bonewrite only reads files at or below the robot file's folder, so keep the meshes there.
  - A mesh that is not found is reported as `URDF_MESH_UNRESOLVED` and left out. No
    placeholder is added.
- Collision shapes, masses and inertias, and extra elements such as `<transmission>`, are not
  shown. They are kept with the bones and written back on export.
- Xacro files are not expanded. Run `xacro robot.urdf.xacro > robot.urdf` first
  (`URDF_XACRO_UNSUPPORTED`).

**Export.**

- One link per bone. A bone without a joint constraint becomes a fixed joint
  (`URDF_JOINT_DEFAULTED_FIXED`).
- Shapes that came from a robot file and were not edited are written back as the same
  shapes. Any other mesh is written as an OBJ file next to the robot file
  (`<robot>_<visual>.obj`), with its textures, so copy them together. The `mesh_uri_prefix`
  export option puts a prefix such as `package://my_robot/meshes/` in front of those file
  names.
- Robot links are rigid. A skinned mesh is split so that each triangle follows the bone with
  the most weight (`URDF_SKINNING_DROPPED`). Animation, blend shapes and PBR material values
  are dropped and reported.

### Alembic caches

Bonewrite opens Alembic `.abc` archives, the baked caches that Blender, Maya and Houdini
write (ADR-0063). Alembic holds no skeletons or skin weights, so an Alembic file gives you
meshes and animated transforms to rig, not a rig. Bonewrite also writes Alembic mesh caches
of your rigged scenes (see [Exporting a mesh cache](#exporting-a-mesh-cache) below).

```text
bonewrite --import shot.abc --export shot.glb
bonewrite --import shot.abc --import-options '{"up_axis":"z","frame":10}' --export shot.glb
```

- Each transform becomes a node, and its first sample is the rest pose. Animated transforms
  become one animation clip, named after the file.
- Polygon meshes and subdivision surfaces become meshes. A subdivision surface comes in as
  its control cage, without smoothing (`ABC_SUBD_CAGE`). Normals, UV sets and vertex colours
  are kept, and face sets become submeshes with a material named after each set.
- A deforming mesh (a point cache) comes in at one sample. Set it with the `frame` import
  option (sample index, default 0) (`ABC_POINT_CACHE_FIRST_SAMPLE`). With
  `{"point_cache":"morphs"}` every sample becomes a blend shape with a weight track, which
  plays the cache back exactly at its samples (`ABC_POINT_CACHE_MORPHS`).
- Alembic does not record units or an up axis. Bonewrite assumes Y-up metres. For a Z-up
  file, use `{"up_axis":"z"}`.
- Curves, particles (points), cameras, lights, NURBS surfaces, materials and user properties
  are not imported. The fidelity report lists them by name and count.
- Only Ogawa archives (Alembic 1.5 and later, the default everywhere) are read. An old
  HDF5 archive fails with `ABC_HDF5_UNSUPPORTED`. Re-export it, or convert it with
  `abcconvert -toOgawa in.abc out.abc`.

#### Exporting a mesh cache

Export to a `.abc` file to hand an animated character to a renderer, compositor or
simulation tool (ADR-0065). Bonewrite plays one animation clip the way the Pose mode preview
shows it (constraints, blend shapes, then skinning) and writes the deformed meshes frame by
frame. The skeleton, skin weights and blend shapes are not in the file: the deformation is
baked into the points (`ABC_SKELETON_BAKED`). Keep a glTF, FBX or USD copy to edit the rig.

```text
bonewrite --import hero.glb --export hero_walk.abc
bonewrite --import hero.glb --export hero_run.abc --export-options '{"clip":1,"fps":24}'
bonewrite --import hero.glb --export hero_rest.abc --export-options '{"clip":-1}'
```

- `clip` picks the clip by its position in the Timeline list (default 0, the first). `-1`
  writes the rest pose as a single frame. One file holds one clip; the report lists the others
  (`ABC_CLIPS_NOT_EXPORTED`).
- `fps` sets the frame rate (default 0: the clip's own rate when its keys sit on whole frames,
  else 30). Frames run from the clip's first key to its last.
- Every node becomes an Alembic transform, animated per frame. Each mesh sits under its node
  with its points, normals, UV sets and vertex colours. Material slots become face sets named
  after the material, so Blender, Maya and Houdini can assign their own shaders by name.
- Materials, textures and tangents are not written. Rig data (constraints and the like) is
  evaluated into the frames and then dropped. The report gives counts for each loss.
- The file is the same, byte for byte, every time you export the same scene. Size grows with
  vertices × frames (about 24 bytes per vertex per frame).

### MMD models and motions (PMX, PMD, VMD)

Bonewrite opens MikuMikuDance models (`.pmx` 2.0/2.1 and the older `.pmd`) and motions
(`.vmd`) (ADR-0061), and writes `.pmx` models and `.vmd` motions (ADR-0064; see
[Exporting to MMD](#exporting-to-mmd-pmx-vmd) below).

```text
bonewrite --import model.pmx --export model.glb
bonewrite --import dance.vmd --import-options '{"model":"model.pmx"}' --export dance.glb
bonewrite --import model.pmx --import-options '{"scale":0.1}' --export model.glb
```

- MMD is left-handed. Bonewrite converts it to its right-handed space (`PMX_AXES_CONVERTED`)
  and scales it by `scale` metres per MMD unit, default 0.08 (a 20-unit character is 1.6 m).
- Bones point along their tails. IK bones become CCD constraints, with their angle limits
  where they fit the bone's axes. Fixed-axis bones become hinges, and most append (付与)
  bones become drivers. A driver sets the channel where MMD adds to it, so check those
  bones (`PMX_APPEND_APPROXIMATED`).
- Vertex morphs become blend shapes. Group and bone morphs become expressions. UV,
  material, flip and impulse morphs are kept in the file's extension data but do nothing.
- SDEF and QDEF vertices are skinned as ordinary linear blends (`PMX_SDEF_APPROXIMATED`,
  `PMX_QDEF_APPROXIMATED`).
- Materials keep their diffuse colour, alpha, double-sidedness and main texture. The texture
  must be in the model's folder or below it. Sphere maps, toon and edge settings are kept
  but not shown.
- Physics (rigid bodies, joints, soft bodies) and display frames are kept but not used
  (`PMX_PHYSICS_KEPT`, `PMX_DISPLAY_FRAMES_KEPT`).
- A VMD names bones and morphs, so give it the model with the `model` option. The path is
  relative to the `.vmd` and must be in its folder or below. The result is the model with
  one animation clip.
  - Curved interpolation is sampled at every frame (`VMD_BEZIER_RESAMPLED`).
  - Keys for names the model lacks are listed in the report (`VMD_BONE_UNMATCHED`,
    `VMD_MORPH_UNMATCHED`).
  - Without a model, every track gets its own bone (`VMD_NO_MODEL`).
  - Camera, light and shadow keys are kept, not applied.

#### Exporting to MMD (PMX, VMD)

The output extension picks what is written: `.pmx` writes the model, `.vmd` writes one
animation clip. Export the model and its motion separately, with the same options, so the
motion's bone and morph names match the model.

```text
bonewrite --import character.glb --export character.pmx
bonewrite --import character.glb --export walk.vmd --export-options '{"clip":1}'
bonewrite --import model.pmx --export model_utf8.pmx --export-options '{"encoding":"utf-8"}'
```

Export options:

| Option | Default | What it does |
| --- | --- | --- |
| `scale` | `0.08` | metres per MMD unit; use the value you imported with |
| `encoding` | `"utf-16le"` | PMX text encoding: `"utf-16le"` or `"utf-8"` |
| `allow_pmx21` | `false` | write PMX 2.1 when the scene has 2.1 data (QDEF, flip or impulse morphs, soft bodies) |
| `skeleton` | `-1` | the skeleton to write; `-1` takes the first skeleton that skins a mesh |
| `clip` | `0` | `.vmd` only: the clip to write |

- The `.pmx` is PMX 2.0, which MMD, PMX Editor and most other readers open. If the scene has
  2.1 data, it is written only with `allow_pmx21`. Otherwise it is listed in the report
  (`PMX_PMX21_FEATURE_DROPPED`); QDEF vertices are then written as BDEF4.
- All meshes become one model. Base-colour textures are written as image files next to the
  `.pmx`. Sphere and toon images kept from an MMD import are written as paths only, so copy
  those files yourself (`PMX_TEXTURE_REFERENCE_KEPT`).
- A model has one skeleton. A vertex holds at most 4 bones; extra influences are cut and the
  rest renormalised (`PMX_INFLUENCES_TRIMMED`).
- PMX bones have no orientation. Bonewrite writes the skin and motion so they deform the
  same, but bone roll does not survive (`PMX_BONE_ORIENTATION_DROPPED`).
- IK chains, hinges and copy-rotation / copy-location constraints become MMD IK,
  fixed-axis and append bones. Other constraints are listed as dropped.
- A model imported from MMD keeps its physics, display frames, morphs and material settings
  when exported again. Other scenes get default MMD materials and generated display frames,
  but no physics.
- A `.vmd` holds bone and morph keys at 30 frames per second with linear curves. Smooth or
  off-frame keys are sampled at every frame (`VMD_RESAMPLED`). Bone and morph names longer
  than 15 Shift-JIS bytes are cut, as MMD does (`VMD_NAME_TRUNCATED`); if two names become
  equal, the report says so (`VMD_NAME_COLLISION`). Scale keys are dropped.
- Exporting the same scene twice gives byte-identical files.

### X3D and VRML files

Bonewrite opens X3D scenes (versions 3.0 to 4.0) as XML `.x3d`, ClassicVRML `.x3dv` or
JSON `.x3dj`, VRML97 `.wrl` files, and their gzip forms `.x3dz`, `.x3dvz` and `.wrz`
(ADR-0062). They cannot be exported.

```text
bonewrite --import scene.x3d --export scene.glb
bonewrite --import avatar.x3d --export avatar.vrm
```

- X3D is Y-up and in metres, like Bonewrite. A `UNIT length` statement scales the scene
  to metres (`X3D_UNIT_CONVERTED`), and `UNIT angle` is applied to every angle.
- Transforms become nodes. Shapes become meshes, and a DEF/USE instance shares one mesh.
  IndexedFaceSet, the triangle, strip, fan and quad sets and ElevationGrid are read
  exactly. Box, Sphere, Cylinder and Cone are turned into triangles (32 segments around)
  (`X3D_PRIMITIVE_TESSELLATED`). Extrusion, Text, lines, points and NURBS are skipped
  and reported (`X3D_GEOMETRY_UNSUPPORTED`).
- Material becomes a PBR material (roughness = 1 − shininess, `X3D_MATERIAL_PHONG`).
  PhysicalMaterial maps directly. An ImageTexture must be in the file's folder or below
  it. A missing texture is reported (`X3D_TEXTURE_UNRESOLVED`), and nothing replaces it.
  A TextureTransform is baked into the UVs.
- Inline files are read when they are in the file's folder or below it, up to 8 levels
  deep. Web addresses are never fetched (`X3D_INLINE_UNRESOLVED`).
- An HAnim humanoid becomes a skeleton. Its skin keeps the file's joint weights, and
  segment and site geometry is bound rigidly to its joint. The pose in the file is the
  rest pose, and the HAnim default pose (all joints at rest) is the bind pose. Joints that
  match a VRM humanoid bone are mapped, so the result can be exported as a VRM avatar.
  Joint limits and sites are kept with the bone.
- A TimeSensor that drives a PositionInterpolator or OrientationInterpolator on a
  Transform or joint becomes an animation clip named after the TimeSensor
  (`X3D_ANIMATION_CONVERTED`). Loops and start times are not kept, and other ROUTEs are
  listed in the report (`X3D_ROUTE_IGNORED`).
- Only the active Switch choice and the first LOD level are imported. Lights, viewpoints,
  sensors, sounds, PROTO instances and Scripts are not, and the report lists them.
- Binary `.x3db` files and VRML 1.0 fail (`X3D_BINARY_UNSUPPORTED`,
  `X3D_VRML1_UNSUPPORTED`). Save or convert them as `.x3d`, `.x3dv` or VRML97 `.wrl` in
  another X3D tool first.

### Blender files

Bonewrite opens Blender `.blend` files from Blender 2.80 to 5.x, saved plain or
compressed (gzip, or zstd as Blender 3.0 and later write them) (ADR-0068). It reads them
itself, and Blender does not need to be installed. They cannot be exported.

```text
bonewrite --import character.blend --export character.glb
bonewrite --import scene.blend --import-options '{"apply_unit_scale":false,"animations":false}' --export scene.fbx
```

- Blender is Z-up; the scene is turned to Bonewrite's Y-up. The scene's Unit Scale turns
  Blender units into metres. Set `apply_unit_scale` to `false` to read one Blender unit as
  one metre, as Blender's own glTF export does.
- Objects become nodes, and meshes keep their UV maps, colour attributes and material
  slots. Faces with more than four corners are split into triangles. Custom split normals
  are kept when the file stores them plainly. Otherwise normals are recomputed
  (`BLEND_CUSTOM_NORMALS_ENCODED`).
- Modifiers other than Armature are not applied, and the report lists them
  (`BLEND_MODIFIERS_NOT_APPLIED`). To keep a Mirror or Subdivision result, export
  FBX or glTF from Blender with modifiers applied, and open that file instead.
- Armatures become skeletons, and vertex groups become skin weights (normalised per
  vertex). A mesh parented to a single bone is bound rigidly to that bone.
  Relative shape keys become blend shapes.
- Actions become animation clips, one per action, at the scene's frame rate (`animations`
  turns this off). Bezier curves are sampled every frame. Easing modes are read as linear
  and reported. Drivers and NLA strips are not imported, and the report lists them.
- Bone constraints that Bonewrite can evaluate become rig constraints:
  - IK becomes two-bone IK, or CCD for longer chains. The tip reaches the same target,
    but the bend can differ from Blender's (`BLEND_CONSTRAINT_APPROXIMATED`).
  - Copy Rotation, Copy Location and Copy Transforms are mapped in world space, on
    all axes.
  - Damped Track is mapped.

  Influence and muting are kept. Object constraints, local-space or partial settings and
  other kinds (Limit Rotation, Stretch To, ...) are listed in the report
  (`BLEND_CONSTRAINTS_IGNORED`).
- Principled BSDF materials keep their base colour, metallic, roughness, alpha and
  emission, plus simple image textures. Packed images are taken from the file. External
  images are found relative to the `.blend` file. Inputs driven by other nodes use their
  default values (`BLEND_MATERIAL_INPUTS`).
- Linked libraries are not opened: the report gives their path (`BLEND_LIBRARY_LINKED`).
  Particles, curves, text, metaballs and grease pencil are listed by name.
- A file that is not a `.blend` file, is damaged or truncated, or uses a layout
  Bonewrite does not know fails with an error (`BLEND_NOT_BLEND`, `BLEND_PARSE_ERROR`,
  `BLEND_DECOMPRESS_ERROR`, `BLEND_LAYOUT_UNSUPPORTED`). Bonewrite never stops
  responding on such a file.

### COLLADA files

Bonewrite opens COLLADA 1.4.1 and 1.5 `.dae` files and exports COLLADA 1.4.1 (ADR-0048,
ADR-0060):

```text
bonewrite --import character.glb --export character.dae
```

**Import.**

- Z-up and centimetre files are converted to Y-up metres.
- Meshes, the node tree, `JOINT` skeletons, skin and morph controllers are read.
- Common-profile colours and diffuse, emission and bump textures are read. Images are read
  from next to the file or from the document itself.
- Animations that target a node's whole `<matrix>`, and morph weights, become clips. Other
  animation targets are dropped and reported.
- Cameras, lights, physics and kinematics are dropped and reported.

**Export.**

- The file is Y-up, in metres. Equal scenes give byte-identical files.
- Names are changed to what COLLADA ids allow (`DAE_NAMES_SANITIZED`).
- Every material becomes a lambert effect, or keeps the shading model it was read with.
  - Metallic and roughness have no COLLADA form (`DAE_PBR_APPROXIMATED`).
  - Textures are written next to the file as `<name>_<index>_<image>.png` (or `.jpg`), so
    copy them together (`DAE_IMAGES_WRITTEN`).
- Skeletons become `JOINT` node trees with skin controllers, and blend shapes become morph
  controllers.
- Each animated object or bone is written as one `<matrix>` channel, sampled at the union of
  its key times (`DAE_ANIMATION_AS_MATRIX`, `DAE_ANIMATION_RESAMPLED`).
  - Morph weights are written as morph-weight channels.
  - Every clip becomes an `<animation_clip>`.
- Rig data COLLADA has no place for (constraints, bone roles, selection sets and so on) is
  dropped and reported. Keep a `.bonewrite` project or use glTF for it.

### 3MF files

Bonewrite opens `.3mf` packages (3MF Core with the materials extension's textures) and exports
`.3mf` for 3D printing and slicers (ADR-0043, ADR-0060):

```text
bonewrite --import part.glb --export part.3mf
```

**Export.**

- The model unit is millimetres. Metres are multiplied by 1000, and Y-up is turned to 3MF's
  Z-up (`3MF_UNITS_WRITTEN`, `3MF_AXES_CONVERTED`). Bonewrite converts both back when it opens
  the file.
- Each mesh becomes one object, shared by every object in the scene that uses it.
  - Vertices at the same position are merged, because 3MF triangles share vertices
    (`3MF_VERTICES_WELDED`).
  - A mesh that is not a closed, consistently wound surface is written as type `surface`
    (`3MF_NOT_MANIFOLD`). Printers may not fill it.
- Objects with children become component objects. Top-level objects become build items with
  their transforms. Objects with no mesh at or below them are left out
  (`3MF_EMPTY_NODES_DROPPED`).
- Materials become base materials, with their name and base colour.
  - A base-colour PNG or JPEG texture is stored in the package with the triangles' texture
    coordinates (`3MF_TEXTURES_WRITTEN`).
  - A texture transform is applied to the coordinates (`3MF_UV_TRANSFORM_BAKED`).
  - Other texture slots and PBR values are dropped and reported.
- The well-known model metadata (Title, Designer, Description, Copyright, LicenseTerms,
  Rating, CreationDate, ModificationDate, Application) read from a 3MF file is written back.
- 3MF holds no skeletons, skin weights, blend shapes, animation, normals or vertex colours.
  Each is dropped and reported with a count. Skinned meshes are written in their rest pose.
- A scene without any triangle cannot be written (`3MF_NO_GEOMETRY`).

**Import.** Units and axes are converted to Y-up metres, and components and build items
become objects. Materials-extension textures become base-colour textures. Base materials and
colour groups are dropped and reported, so a material without a texture comes back as the
default material.

## 5. Projects, autosave and recovery

A project is a `.bonewrite` file. It holds the whole scene, including rig data that
other formats cannot carry.

- **File → Save project** (`Ctrl+S`) saves to the current project. If there is none yet it
  asks for a name, like **Save project as…** (`Ctrl+Shift+S`). Choosing a `.bonewrite` file in
  the Export dialog also saves a project.
- The window title shows the document name, and a `*` when it has unsaved changes.
- Closing the window or opening another file with unsaved changes asks first.
- **Autosave**: every 2 minutes, if the scene has changed since the last autosave, a copy
  is written in the background to the recovery folder.
- **Undo history** can be long. Beyond a memory limit it spills to a journal file in the
  recovery folder.

**After a crash**, the next start shows **Recover unsaved work**. It lists each autosave
with its time. **Recover** opens it as an unsaved document (save it to keep the changes),
**Discard** deletes it, and **Decide later** keeps it for the next start. Recovery needs a
clean document: if you already have unsaved changes, the Studio asks you to save or discard
them first. A clean exit removes the autosave.

If something about a session's bookkeeping was damaged (for example an unreadable
`session.json`, or a half-written file left by the crash), the warning is shown under that
entry; the autosave itself is still usable. A session whose autosave cannot be opened is
listed separately, with the reason. It stays on disk: **Open folder** shows it, and
**Delete** removes it only when you click it (ADR-0039).

A project file that is damaged opens if the damage is in an optional part (extensions,
diagnostics, animations, optional attributes). That part is dropped and listed in the
import report. If a required part (positions, indices, morph targets, skin data, or the node, mesh, skeleton,
material or rig sections) is damaged, the project
does not open, and the error says why.

If the Studio finds no user data folder, it says so on stderr and autosave is off.

## 6. Crash reports

If any Bonewrite program panics, it writes a small report file (ADR-0034). The report
stays on your machine. Nothing is sent anywhere: there is no upload in 1.10.0.

- The report holds the product and version, the OS and CPU type, the thread name, the panic
  message and location, a backtrace and a UTC time. Your home folder path is replaced by `~`.
  It holds no user name, host name or environment variables.
- Reports are in the `crashes` folder (see below). Up to 20 are kept.
  Acknowledged ones move to `crashes/acknowledged`.
- The command line prints the report path on stderr before the panic message.
- At the next start the Studio shows a window with the message and the location. Its buttons:
  **Open crash folder**, **Copy report** (copies the text to the clipboard) and **Dismiss**.
  The window also appears when the previous session did not end cleanly, even without a report.
  Starting two Studios at the same time can show this notice by mistake.

When you report a bug, you can attach the report file.

## 7. Plugins

Plugins add formats, scripts and rig template packs. Bonewrite ships eight built-in
format plugins: glTF (also GLB), FBX, COLLADA, BVH, OBJ, STL, PLY and 3MF.

- **View → Plugins** lists loaded plugins, how they are isolated, which capabilities
  (read files, write files) each one has, and the installed packages. You can enable, disable,
  uninstall and roll back a package, approve or revoke its capabilities, and install from a
  `.rigplugin` file or a folder. Installing shows a review window first. Each capability the
  plugin asks for is off until you tick it.
- **Scripts** (menu) lists sandboxed WebAssembly script plugins. Running one is a single
  undo step.
- On the command line: `bonewrite plugin ...`. See [`CLI_REFERENCE.md`](CLI_REFERENCE.md).

To write or pack a plugin, read [`PLUGIN_GUIDE.md`](../PLUGIN_GUIDE.md).

The plugin store is the `plugins` folder in the data folder. The Studio and the command
line share it. Enabled packages load when the Studio starts.

## 8. Keyboard and mouse

These are all the shortcuts in the Studio. `Ctrl` is the Control key.

| Keys | Action |
|---|---|
| `Ctrl+O` | Open a file |
| `Ctrl+S` | Save project |
| `Ctrl+Shift+S` | Save project as |
| `Ctrl+Z` | Undo |
| `Ctrl+Y` or `Ctrl+Shift+Z` | Redo |
| `Ctrl+,` | Open Settings |
| `F1` | Open help for the panel under the pointer or with the focus |
| `Esc` | Close the Settings, Help, Keyboard shortcuts or About window |
| `Esc` (while dragging a weight-paint stroke) | Cancel the stroke; nothing is changed |
| `Delete` | Delete the selected bones, or the selected node and its children |
| `F` | Frame the whole scene in the viewport |
| Arrow keys | Orbit the viewport |
| `Shift` + arrow keys | Pan the viewport |
| `+` or `=`, `-` | Zoom in, zoom out |
| `Ctrl+click` (bone) | Add or remove a bone from the selection |
| `Q` | Gizmo off: clicks only select |
| `W` | Gizmo: move the selected bones |
| `E` | Gizmo: rotate the selected bones |
| `R` | Gizmo: scale the selected bones |
| `B` | Draw bones: click the model to place joints; each second click finishes a bone (press again: off) |
| Click (Draw bones) | Place a joint on the model, centred inside it; a second click finishes the bone, a click on a joint connects to it |
| Click, click (Draw spine) | Click the hips, then the neck: a straight spine that follows the body's curve from the side, split into equal bones |
| `Esc` or right-click (drawing bones) | Stop the bone being drawn; `Esc` again leaves the tool |
| `Alt+drag` (on a joint) | Move the joint: every bone end attached to it follows; one drag is one undo step |
| `Alt+Left`, `Alt+Right` | Nudge the selected bones along -X, +X by one snap step (add `Shift`: a tenth) |
| `Alt+Down`, `Alt+Up` | Nudge along -Y, +Y |
| `Alt+PageDown`, `Alt+PageUp` | Nudge along -Z, +Z |
| Drag a gizmo handle | Move, rotate or scale the selected bones; one drag is one undo step |
| `Ctrl+drag` (gizmo handle) | Snap to the steps in Settings |
| `Esc` or right-click (while dragging a gizmo handle) | Cancel; the bones go back exactly |
| `Alt+drag` (weight paint mode) | Orbit instead of paint |
| `Space` (Timeline open, scene has clips) | Play or pause the selected clip |

`Delete` and `F` do not act while you type in a text field. The arrow and zoom keys act
only when no widget has the keyboard focus. `Tab` and `Space`/`Enter` move between and
press the controls, as in other egui programs.

Mouse: see [Viewport navigation](#viewport-navigation).

## 9. Accessibility

**View → Settings…** (`Ctrl+,`) opens the Settings window (ADR-0037). It holds:

- **Theme**: Dark, Light or High contrast.
- **Heatmap palette**: Classic (blue to red) or Colour-blind safe (viridis), for the weight
  heatmap.
- **UI scale**: from 0.75× to 2×.
- **Reduce motion**: switches off interface animations.
- **Gizmo snap**: the distance, angle (degrees) and scale steps for `Ctrl`+drag on the
  gizmo and for the `Alt`+arrow nudge.
- **Reset to defaults** and **Close** (or `Esc`).

Changes apply at once and are saved in `settings.json` in the data folder.
A bad value in that file falls back to the default and the status bar tells you.

Other accessibility features:

- The interface exposes labels to screen readers through AccessKit. The Settings
  controls carry the group in their name, such as "Theme: Dark". The viewport has a text
  summary with the number of meshes, skeletons and bones and the selected item.
- The viewport can be used from the keyboard (orbit, pan, zoom, frame). Bones can be
  moved, rotated and scaled from the keyboard with `Alt`+arrow keys (see
  [Move bones with the gizmo](#move-bones-with-the-gizmo)). The gizmo's axes are told apart
  by letters and shapes as well as colour.
- Settings controls can be reached with `Tab` and used with `Space`.

**Limitation**: tests check that the labels exist and that the keyboard reaches the
controls. Nobody has yet checked how Windows Narrator or another screen reader speaks them in the
running window (ISSUE-003). Not every control of the Studio has been reviewed with a screen reader.

## 10. Troubleshooting

### Where Bonewrite keeps files

The data folder is:

| System | Folder |
|---|---|
| Windows | `%LOCALAPPDATA%\Bonewrite` (this is `C:\Users\<you>\AppData\Local\Bonewrite`) |
| Linux | `$XDG_DATA_HOME/bonewrite`, or `~/.local/share/bonewrite` |

Set the environment variable `BONEWRITE_DATA_DIR` to an absolute path to use another
folder, for example for a portable install. It applies to the Studio and the command line.

Inside it:

| Path | Content |
|---|---|
| `layout.json` | Panel layout |
| `settings.json` | Theme, palette, UI scale, reduced motion |
| `recovery/` | Autosaves and undo journals of running or crashed sessions |
| `crashes/` | Crash reports (`acknowledged/` for the ones you dismissed) |
| `plugins/` | The plugin store |
| `motions/` | The motion library: every motion file the Retarget tab has loaded |

To start from a clean state, close the Studio and delete `layout.json` and `settings.json`.
Do not delete `recovery` if you still need to recover work.

### The viewport is empty or says no GPU renderer

The viewport needs a GPU with Vulkan (Windows and Linux) or DirectX 12 (Windows).

- Update the graphics driver.
- On Linux, install the Vulkan driver of your GPU (for example `mesa-vulkan-drivers`)
  and `libvulkan1`.
- Try another graphics backend with the `WGPU_BACKEND` environment variable
  (`vulkan`, `dx12`, `opengl`) before you start the Studio. `WGPU_POWER_PREF`
  (`low` or `high`) picks the integrated or the discrete GPU. These are read by the
  graphics library, not by Bonewrite. For example, in PowerShell:
  `$env:WGPU_BACKEND = "vulkan"; .\bonewrite-studio.exe`.
- Without a GPU the command line still works, and so do the Studio panels.

### The Studio does not start on Linux

Run it from a terminal and read the message. Missing `libxkbcommon`, X11 or Wayland
client libraries, or Vulkan libraries are the usual cause. The `.deb` recommends them.

### A file will not open

Read the report that opens with the error: it names the problem. Check that the file
extension is one an installed importer reads. `bonewrite --list-plugins` lists them. The
command line prints the same report and exit code 3.

### A plugin does not load

**View → Plugins** shows "plugin(s) failed to load" with the reason. On the command line
the exit code is 5. Check the package with `bonewrite plugin inspect <package>`.

### A weight problem after binding

Check **Skin → Validation**, switch the heatmap to **Problems**, run **Normalize**,
**Limit** or **Prune**, and use **Stress test** to find collapsing areas.
Try another bind method, or bind the meshes with **Rigid islands** if they are mechanical.

### A crash

Restart the Studio, recover your work if offered, and read the crash notice.
See [Crash reports](#6-crash-reports).

## 11. Known limitations

- No macOS build.
- The graphical Studio has not been tested on real Linux hardware.
- Windows installers and Linux packages are not signed.
- Rigs can be exported to glTF/GLB, FBX, USD (`.usda`/`.usdc`/`.usdz`), COLLADA and (skeleton only) BVH. OBJ, STL, PLY and 3MF export the mesh only.
  Binary USD files older than format 0.4.0 or newer than 0.13.0 are refused (`USD_USDC_VERSION_UNSUPPORTED`). A `.usdz` is always exported with a text layer.
  3MF colour groups and base materials are dropped and reported on import. COLLADA animations other than whole-matrix and morph-weight channels are dropped and reported.
- Clips can be baked from motions, played, renamed and deleted, but keys cannot be edited by
  hand yet. Rig data that a format cannot hold is kept in a `.bonewrite` project.
- The viewport uses the base colour and emissive textures. Normal, occlusion and
  metallic-roughness maps are kept and exported but not drawn. Transparent parts are not
  depth-sorted.
- The bone gizmo has no typed numbers during a drag (use the Inspector fields), no trackball
  rotation, no snapping to the grid and no auto-key.
- Pose mode edits are not saved.
- No opt-in crash upload. Reports stay local.
- Screen reader behaviour is not verified in the running window.
