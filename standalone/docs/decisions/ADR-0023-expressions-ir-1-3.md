# ADR-0023: Expressions and IR schema 1.3

Status: ACCEPTED (2026-12-22). M5 (spec §6.4.3 facial expressions / presets). The single schema bump planned for M5.

## Decision
- **IR 1.3** adds `IrRig.expressions: Vec<IrExpression>`. An expression has an id, a name, an `ExpressionCategory`, morph bindings (mesh and blend shape with a weight) and bone pose offsets.
  - Edits go through `Cmd::SetExpression { id, expression, index }`, which inserts, replaces or removes with exact undo.
  - Older files load with an empty list. The skeleton file is `.bwskel` 1.1 and carries expressions.
- **Evaluation** is `bw_rig_engine::expression`: `evaluate_expressions` gives morph weights and bone offsets; `apply_to_pose` composes the offsets onto a pose before constraints run (ADR-0024 pipeline).
- **Presets.** `ARKIT_BLENDSHAPES` holds the 52 ARKit channel names and `VRM_PRESETS` the 18 VRM 1.0 presets.
  - `propose_expressions` maps a mesh's blend-shape names to presets conservatively and returns a `PresetReport` with `matched`, `unmatched`, `ambiguous` and `skipped_existing`.
  - Ambiguous names are reported, never guessed.
  - The 52 ARKit names were checked on 2026-12-22 against the identifier list in Apple's `ARFaceAnchor.BlendShapeLocation` documentation; all 52 match.
- **Export.** glTF and FBX cannot carry expression definitions. Their blend shapes still export. Exporters report `EXPORT_EXPRESSIONS_DROPPED` (Dropped), and the native project keeps everything.

## Consequences
- The VRM exporter (later milestone) can map expressions directly; the IR already has the data.
