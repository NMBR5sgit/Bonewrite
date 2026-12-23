# ADR-0045: PLY importer and exporter

Status: ACCEPTED (2026-12-23). New crates `formats/ply` (`fmt_ply`, plugin id `bonewrite.ply`, RIG_API_VERSION 1) and `formats/ply/plugin`. In-house code. No new third-party component.

## Context
PLY is the usual interchange format for scans and vertex-coloured meshes. It carries geometry and per-vertex attributes only. Its specification is public and free to implement.

## Decision
- **Import.**
  - It reads ascii, binary little-endian and binary big-endian, version 1.0, with every scalar type and its aliases.
  - It maps positions, normals, one UV pair (`u/v`, `s/t`, `texture_u/v`, `texture_s/t`; flipped to the top-left origin, as for OBJ) and colours (uchar, ushort, uint, float or double; normalised).
  - Polygons are fan-triangulated, and that is reported Approximated. Faces with fewer than three corners are dropped and reported.
  - Unknown elements, unused properties, signed or incomplete colour sets, and unknown header lines are reported Dropped by name and count. `comment` and `obj_info` lines are quoted in the report.
  - Units and axes are not recorded by PLY. Y-up metres are assumed, and that is reported (`PLY_UNITS_ASSUMED`, `PLY_AXES_ASSUMED`). A file without faces imports as points with a warning.
  - Every declared count and list length is checked against the bytes left before anything is allocated. Indices are validated, and non-finite values are errors. Errors name the element and row.
- **Export.**
  - The `format` option is `binary_little_endian` (default), `binary_big_endian` or `ascii`.
  - All mesh instances are merged with their world transforms baked. Normals use the inverse transpose, and a mirroring transform reverses the winding.
  - Normals, UV set 0 and colour set 0 (8-bit RGBA) are written only when every merged mesh has them; otherwise they are reported Dropped (`PLY_*_PARTIAL`).
  - Everything PLY cannot carry is reported Dropped: skeletons, skins (High), morphs, materials, extra sets, tangents and extensions. The output is deterministic.
  - No mesh, a bad index or non-finite positions is an error, and nothing is written, even with `force`.

## Consequences
- Rig data never travels through PLY, and every rigged export says so in its report.
- Colour is quantised to 8 bits on export. Positions, normals, UVs and indices round-trip exactly (ASCII uses shortest round-trip float text).