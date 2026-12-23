# ADR-0046: OBJ and STL exporters

Status: ACCEPTED (2026-12-23). Supersedes the "import only" scope that ADR-0020 and ADR-0042 recorded for OBJ and STL. Edits `formats/obj` and `formats/stl`. No new third-party component.

## Context
OBJ and STL were import-only. The owner asked for every 3D format that can be used without onerous licensing, in both directions where the format allows it. Both formats are public and free to implement. Neither can carry a rig, so export is mesh-only, and the loss has to be reported.

## Decision
- **OBJ.**
  - One `o` group per mesh, with `v`/`vt`/`vn` and `f v/vt/vn` faces, and one `usemtl` per material run.
  - A sibling `.mtl` carries base colour, alpha, metallic and roughness.
  - Options: `transform` is `world` (default) or `local`; `vertex_colors` (default off) writes the `v x y z r g b` extension.
  - Names are sanitised and de-duplicated, and each change is reported. A mirrored transform flips the winding, and that is reported.
- **STL.**
  - Options: `format` is `binary` (default) or `ascii`; `scale` is 1e-6 to 1e6, and the resulting unit is reported (`STL_UNITS`).
  - All meshes are merged into one solid in world space. Axes stay Y-up, and that is reported (`STL_AXES_UNCHANGED`).
  - The 80-byte binary header names the exporter and the unit, and it never starts with `solid`. Zero-area facets get a zero normal and a warning.
- **Both.**
  - Skeletons, skin weights, morphs, extra UV sets, tangents and the extension bag are reported Dropped. For STL, so are materials, UVs and colours.
  - Non-finite values are written as 0 and reported Approximated. Animations are reported by the host (`EXPORT_ANIMATIONS_DROPPED`).
  - `[exporter] requires = ["mesh"]` makes the host block an empty scene. With `force`, the plugin fails with `*_NO_GEOMETRY`, and nothing is written.
- The RC matrix (`scripts/rc_matrix.*`) now treats `obj`, `stl` and `ply` as export targets. The import-only targets are now `dae` and `3mf`.

## Consequences
- Studio's export dialog offers `.obj`, `.stl` and `.ply`, because it lists every exporter.
- Exporting a rigged scene to these formats succeeds with High-severity Dropped entries, not an error. The report is the safeguard, as for every lossy target.