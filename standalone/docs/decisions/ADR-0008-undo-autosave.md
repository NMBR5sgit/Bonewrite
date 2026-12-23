# ADR-0008: Undo/redo and autosave

Status: PROPOSED (technical)

Context: §13: unlimited undo, one step per discrete action, stroke-batched painting, autosave every 2 min, crash recovery. §10.3: transactions for hierarchy/weight/geometry changes. The UI and the CLI must share behavior (§9.12).

Decision: Command pattern in `bw_core`: every mutation is a `Command` producing an inverse delta; transactions group commands; weight strokes coalesce into one transaction. History has a RAM budget (default 512 MB), older entries spill to a disk journal. Scene data uses `Arc` structural sharing so autosave serializes a consistent snapshot on a background thread. Autosave writes a normal `.bonewrite` + journal into `<user_data>/recovery/`; on startup, any unclean session offers recovery. Commands are also serializable (JSON) so CLI batches and macro/replay tests reuse them.

Consequences: Every feature must be expressed as commands (no direct UI mutation) — enforced by code review and by the replay test harness.
