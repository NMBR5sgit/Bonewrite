# ADR-0041: Analyse runs in the background, with Cancel

Status: ACCEPTED (2026-12-22). M10 production hardening (spec §13: a responsive UI, long jobs cancellable). No project-format change, no plugin ABI change, no new third-party crate.

## Context
The Assist panel's **Analyse** button called `bw_autorig::suite::propose` on the UI thread. On a large mesh the voxel and heat analysers run for seconds, and the window froze for that time with no progress and no way to stop. Auto weights already ran on a worker thread (`skin_panel.rs`, `SkinJob`). Analyse did not, and was listed as a carried open item.

## Decision
- **Worker thread**: `Studio::start_analysis()` clones the scene (`IrScene: Clone`) and spawns a thread named `bonewrite-analyse`. The thread runs `propose(&copy, mesh, &KINDS, &Limits { cancel: Some(flag), .. })` and sends the result over an `mpsc` channel. The document is never touched off the UI thread, so the user can keep editing.
- **One run at a time**: while a run is in progress the button is disabled, and `start_analysis` refuses with "Analyse is already running".
- **Polling**: `Studio::show` calls `poll_analysis(false)` every frame, next to `poll_auto_weights`. While the run is active the panel shows a spinner, "Analysing… N s (you can keep working)" and a **Cancel** button, and asks for a repaint every 100 ms.
- **Cancel** sets the run's `AtomicBool`. The analysers check it (`AutoError::Cancelled`). The result is "Analyse cancelled; nothing changed", and the previous proposals stay.
- **Stale and replaced documents**: the job records the document epoch (incremented by New, Open and Recover) and the history revision at the time of the copy.
  - If the epoch changed, the result belongs to another document. It is discarded, and the status says so.
  - If only the revision changed, the proposals are shown with `computed_for = start revision`. The existing stale flag (`proposals_stale()`) marks them as computed before the user's later edits. Accept still goes through the normal command path, so nothing is applied blindly.
- **Worker failure**: if the thread ends without sending (a panic; the crash hook writes the report), the channel disconnects. The status becomes "Analyse failed: the worker stopped unexpectedly; nothing changed", and a new run can start.
- **Blocking entry point kept**: `Studio::analyse()` is now `start_analysis() && poll_analysis(true) == Some(true)`. Tests and headless callers keep their synchronous behaviour, and both paths share one code path.

## Consequences
- Memory: a run holds a second copy of the scene for its duration. That is bounded by the same `Limits` (2 M vertices) the analysers already enforce.
- Determinism: the analysers are unchanged and read an identical copy, so the proposals are bit-for-bit those of the old synchronous path.
- Tests (`tests_m10_analyse.rs`):
  - a real background run finishes with proposals and leaves the document unchanged;
  - the panel shows progress and Cancel, and refuses a second run;
  - an edit made during the run marks the result stale and is kept;
  - a result for a replaced document is discarded;
  - a pre-set cancel flag reaches the analysers;
  - a worker that stops without answering is reported.
  
  Timing-sensitive cases use a test-only job whose result the test sends itself, so no test races a thread.

## Related M10 UI fixes (same change set)
- **Esc cancels a weight-paint stroke.** `PaintMode::cancel_stroke` existed, but nothing called it (found by the M10-E docs review). `skin_panel::paint_input` now checks for an open stroke or gradient, not egui's drag state, because egui ends the drag itself on Esc. On Esc it reverts the stroke and swallows the rest of the drag until the button is released. Nothing is committed and no undo step is added (`tests_m10_paint_cancel.rs`, with a control drag that does paint).
- **Damaged autosave sessions are shown.** The recovery window now uses `recovery::scan` (ADR-0039). It lists each recoverable session's warnings, and also lists sessions whose autosave cannot be opened, with the reason, **Open folder** and **Delete**. They are deleted only on that explicit click (`tests_m10_recovery.rs`).
- **Crash reports from the Studio** are now named after `bonewrite-studio` (`bw_core::naming::GUI_BINARY`), as ADR-0034 specifies. Before, they used the product name.
