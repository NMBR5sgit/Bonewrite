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
