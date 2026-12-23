# ADR-0017: Autosave, crash recovery, undo journal and the platform crate

Status: ACCEPTED (technical, M1)

Context: ADR-0008 sets the undo/autosave design (512 MB undo budget with a disk journal, autosave every 2 min, recovery offered after an unclean exit). M1 implements it. The per-user data location is OS-specific, and ADR-0013 allows OS code only under `platform/{windows,linux,macos}`.

Decision:

- **Platform crate `bw_platform`** (`platform/`): `src/lib.rs` is the portable API, and each OS has its own `windows/`, `linux/` or `macos/` module, selected with `#[path]` + `cfg`. It provides `user_data_dir()`:
  - the `BONEWRITE_DATA_DIR` override wins (for portable installs, tests and CI);
  - Windows: `%LOCALAPPDATA%\Bonewrite`;
  - Linux: `$XDG_DATA_HOME/bonewrite`, falling back to `~/.local/share/bonewrite`;
  - macOS: `~/Library/Application Support/Bonewrite`.
  
  Relative environment values are ignored. It uses no new crates (std only).
- **Undo journal** (`bw_core::History::with_journal`):
  - once the undo steps held in RAM exceed the budget (`DEFAULT_UNDO_BUDGET_BYTES` = 512 MB), the oldest steps are appended to a JSON-lines journal file and read back on undo;
  - if a spill fails, the step stays in RAM (no data loss) and the failure is reported through `journal_status()`;
  - if undo or redo fails to read the journal, the step is kept and an error code `HISTORY_JOURNAL` is returned;
  - every document gets its own journal (`undo-<n>.journal` in the session directory), because dropping a `History` deletes its file.
- **Recovery session** (`bw_app_ui::recovery`), one directory per running Studio under `<user data>/recovery/`:
  - `lock`, held with `File::try_lock` for the process lifetime: a lock that can be taken means the owner is dead;
  - `autosave.bonewrite`: a normal project file, written atomically through `bw_project::save` on a background thread from a cloned scene;
  - `session.json`: the document title, its source/project path and a UTC timestamp.

  Autosave runs when `revision` changed, the document is dirty, no edit transaction is open, and `AUTOSAVE_INTERVAL` (120 s) has elapsed. Saving the document clears the autosave. A clean exit removes the session directory.
- **Recovery at startup**: sessions whose lock is free and which hold an autosave are offered as Recover / Discard / Decide later. Dead sessions without an autosave are deleted.
  - A recovered document opens as *unsaved*, with its original source/project path restored, so Save writes back where the user expects.
  - Live sessions (lock held, e.g. a second Studio window) are never touched.
- **Unsaved-changes confirmation**: Open and window close ask Save / Discard / Cancel when the document is dirty. A failed or cancelled save keeps the document open.
- **Inspector edits**: each drag or text edit of a DragValue opens one history transaction, committed when the widget is released or loses focus, so a drag is one undo step.

Consequences:

- A crash loses at most about 2 minutes of work. The journal keeps undo memory bounded on huge scenes.
- The undo journal is not reused across a crash: undo history is per process, and recovery restores the scene only. This is documented for users.
- The stale-lock check relies on OS advisory locks released at process death (Windows `LockFileEx`, Unix `flock`). On network filesystems this may be unreliable; the data dir is local by default.
