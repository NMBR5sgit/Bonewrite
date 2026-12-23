# ADR-0021: Data-driven rig templates and the modular creature builder

Status: ACCEPTED (2026-12-22). M5 (spec §6.2.1 Guided Preset / modular builder, §6.2.5 templates).

## Decision
- Templates are **data, not code**. Each one is a TOML file with `format = "bonewrite.template/1"`; the crate is `crates/templates` (`bw_templates`).
  - The built-in set is the 13 files in `assets/templates/`, embedded at build time (`builtin()`).
  - User templates load from a directory (`load_dir`).
  - Nothing in core, rig-engine or app-ui names a template or a family.
- **Schema.** A template has `parameters` (int/float/bool/enum, plus the implicit `size` and `naming`), `landmarks` (with an optional `mirror` partner) and `modules`.
  - A module is a bone chain through a `path` of landmarks, offsets or IDW-fitted free points.
  - Modules can have `attach`, `repeat`, `when`, IK and constraint defaults, roles, tags, display, weighting hints and standard names.
  - Numeric fields accept `"${expr}"` expressions over parameters.
  - Every struct uses `deny_unknown_fields`. Errors carry a path into the document and the line and column. A load collects one error per bad file and never skips a file silently.
- **Generation** (`generate`) emits one `Cmd::Batch` built only from existing `rig_tools` commands, so a generated template is one undo step and deterministic. It does not mutate the scene directly.
  - Targets are a new skeleton or under an existing bone.
  - `Generated.notes` carries anything the generator decided for the user (for example, export hints).
- **Modular builder.** `attach_module` / `attach_group` drop modules (and everything that hangs from them) onto any existing bone. Optional label, shift and rotation are allowed. This is the same Batch path.
- **Studio.** The Workflows panel has a Templates section:
  - a template combo;
  - parameter editors;
  - a landmark list with "Place";
  - Generate (new / under the selected bone) and Attach module.

  While a landmark is armed, a viewport click goes to the volume snap (ADR-0024) instead of selection. A miss keeps the landmark armed and says so in the status bar. Landmark markers are drawn in the overlay: placed ones green, default ones grey, the armed one orange.

## Consequences
- New families are added by dropping in a TOML file. The M5 exit tests cover quadruped, bird, dragon, arachnid, robot and vehicle.
- The template format is versioned independently of the IR. A `/2` would need a migration in `bw_templates` only.
