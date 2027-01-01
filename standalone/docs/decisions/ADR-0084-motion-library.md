# ADR-0084: The motion library

Status: accepted (2027-01-01, 1.12.4)

## Context

The owner: "we should standardize when included motion files will be kept
within Bonewrite's save location ... after file location standardization, we
should open the browse in that spot." Motions had been loaded from wherever
they were downloaded (deep inside extracted archives). The Retarget panel's
Browse… opened in the system default folder, so the owner had to find the
folder again every time.

The owner was offered two options: one shared library in the user data
folder, or a `motions` folder beside each project. They chose the shared
library.

## Decision

* **Where.** `<user data dir>/motions` (`MOTION_LIBRARY_DIR`), next to
  `settings.json`, `templates/` and `plugins/`. `BONEWRITE_DATA_DIR` moves
  it with the rest. The Studio binary enables it at startup
  (`Studio::enable_motion_library`). Tests and embedders without a data
  folder load motions in place, as before.
* **Copy on load, after a successful read.** `RetargetUi::load` reads the
  motion from where the user picked it. Only if that succeeds does
  `motion_library::keep` copy it into the library. The loaded motion and the
  path field then point at the copy. A file that fails to import is never
  copied. If the copy itself fails, the motion stays loaded from the
  original, and the panel says why the library was skipped.
* **Originals are never touched.** Copy, not move.
* **No duplicates.** A file already inside the library is used where it is.
  If the same name with the same bytes is already there, that copy is
  reused. A different file with a name already taken becomes `name (2).ext`,
  `name (3).ext` and so on.
* **Side files.** A `.gltf` names its buffers and images by relative URI, so
  it gets its own folder, `motions/<stem>/`. Those files are copied to the
  same relative paths, with the URIs percent-decoded and `data:` URIs
  skipped. A URI that leaves the file's folder (`..`, absolute, a scheme) is
  refused with a message, because the copy could not keep it working. All
  other motion formats Bonewrite imports are single files.
* **Browse… opens in the library** (created on first use). **Open motion
  library** shows it in the file manager.

## Consequences

* Each motion is stored twice on disk: the original and the library copy.
  Mixamo clips are about 2 MB. On Windows the data folder is on the system
  drive (`%LOCALAPPDATA%`), which is why `BONEWRITE_DATA_DIR` is documented
  beside the feature (RISK R-23).
* Not yet: a library browser inside the panel (list, rename, delete); the
  file manager does that for now. The CLI's `--retarget` still reads motions
  in place: it is scripted and its paths are explicit.

## Tests

* `motion_library::tests` checks:
  * the copy, and that the original is untouched;
  * the same file is reused, a different file gets `(2)`, and a library file
    is used in place;
  * a `.gltf` is copied with a `%20`-encoded `.bin` and a nested image, a
    changed side file makes a new folder, and a `..` URI is refused.
* `a_loaded_motion_is_kept_in_the_motion_library_and_browse_opens_there`
  checks:
  * the library is not created early, and Browse… opens there;
  * the copy is byte-identical and the motion points at it;
  * the copy still maps more than 10 bones;
  * reloading makes no second copy, and a broken file is not kept;
  * the panel shows **Open motion library**.
* `without_a_library_a_motion_loads_in_place` keeps the old behaviour.
* Mutations fail these tests: always copying (no duplicate check), and not
  pointing the motion at the copy.
* A manual check on the owner's Mixamo `Catwalk Walking.fbx` (2 MB, 65
  bones): it was copied and loaded from the library.

## Amendment 1 (2027-01-01, 1.12.6): the user chooses the folder

The owner: "point the library at the folder they are in; in a real install
on another computer it would be wherever they choose to save files."

* **Choose library folder…** in the Retarget panel picks any existing
  folder. It is used at once and saved in `settings.json` as
  `motion_library` (`Settings::motion_library`, omitted while unset), so
  the next start uses it. `Studio::set_motion_library` refuses a path that
  is not a folder and changes nothing then.
* Unset, the library is `<user data>/motions` as before.
  `Studio::enable_motion_library(default)` takes the saved folder over the
  default, so the binary calls it after `enable_settings_file`.
* The panel always shows `Motion library: <folder>`.
* Nothing else changes: a motion inside the folder (or below it) is used
  where it is and nothing is copied; a motion from elsewhere is copied in.
  So a folder of motions the user already has works as the library as it
  is. Motions loaded from other places are then copied into that folder.
* RISK R-23 (the library filling the system drive) is mitigated by the
  user's choice of folder as well.

## Amendment 2 (2027-01-01, 1.12.7): load motions from a list in the panel

The owner double-clicked a motion in the folder **Open motion library**
showed, and Windows had no program for `.fbx`. Loading went only through
Browse… or a typed path.

* The Retarget panel lists the library's motions under **Motions in the
  library (N)**: every file in the folder and up to `LIST_DEPTH` (4) folders
  below it whose extension an importer reads, except images and plain mesh
  formats (`NOT_MOTIONS`). Entries show their path inside the library
  (`Dance/Salsa.bvh`) and are sorted by it. One click loads the motion,
  from where it is; the loaded one is highlighted.
* The list is read once and kept (`RetargetUi::library_files`). It is read
  again after a load (a copy may have joined), when the library folder
  changes, and on **Refresh**; not every frame.
* The row of buttons wraps: in a narrow panel the last buttons were cut
  off and could not be clicked.
* **Open motion library** says it is for adding and removing files, and that
  motions load from the list.
* Bonewrite does not register itself for `.fbx`, `.bvh` or other motion
  files in Windows: other programs own them, and a motion is loaded onto
  the open scene, not opened on its own.
