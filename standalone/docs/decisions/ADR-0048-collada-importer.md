# ADR-0048: COLLADA (DAE) importer

Status: ACCEPTED (2026-12-23). Resolves ISSUE-004 (COLLADA deferred) for import. New crates `formats/dae` (`fmt_dae`, plugin id `bonewrite.dae`, RIG_API_VERSION 1) and `formats/dae/plugin`. Uses quick-xml 0.41 (MIT), which ADR-0043 added. No other new component.

## Context
COLLADA 1.4.1/1.5 is an open Khronos XML format that many older tools and asset stores still use for skinned characters. ISSUE-004 deferred it because no maintained Rust COLLADA library had been verified. COLLADA lookups need random access by `id` and `sid`, so a streaming pass alone is not enough.

## Decision
- **Parsing.** quick-xml events are built into a bounded tree in our own code: at most 4M elements, depth 256, 64 attributes per element, files up to 256 MiB, UTF-8 only. Only the predefined entities and character references are resolved. An unknown entity is an error, and a DOCTYPE is ignored, so entity expansion attacks fail.
- **Space.** One change of basis C (unit scale × up-axis rotation) is applied at the boundary. Points become C·p, and node locals, inverse bind matrices and joint worlds become C·M·C⁻¹. Morph deltas take the linear part. This is reported Converted (`DAE_SPACE_CONVERTED`), and the source axis and unit go to the metadata.
- **Transforms.** The transform elements are composed in document order (`matrix` transposed from row-major; `lookat`; `skew` as RenderMan defines it). A sheared result is decomposed and reported Approximated, and the raw matrix is kept in the extension bag.
- **Meshes.** Vertices are split by the full index tuple (position, normal, up to 8 UV and 8 colour sets). Each primitive becomes one submesh. Polylists, polygons, fans and strips are triangulated, and concave fans and holes are reported Approximated. UV v is flipped.
- **Skins.** The bind shape matrix is baked into the vertices. Joints are resolved by sid under `<skeleton>`, then id, then name (or `IDREF_array`). Weights are normalised, and more than 8 influences are kept and warned. An unresolved joint becomes a root bone at its bind pose, with a warning. Skeletons are union-find groups, as in FBX.
- **Morphs.** NORMALIZED and RELATIVE are supported. A target with a different vertex count is Dropped (High).
- **Materials.** Only the common profile is read: base colour from diffuse (emission for `<constant>`), alpha by the four transparency modes. Metallic 0 and roughness 1 are reported Approximated. The other parameters are kept under `dae:material:*`.
- **Dropped, with names and counts:** animations, textures and images (ABI v1 has no API for them, as for glTF and FBX), cameras, lights, physics, kinematics, `<extra>`, other effect profiles, and unused library nodes and controllers.
- No exporter. glTF is the open target for rigged output.

## Consequences
- Skinned COLLADA characters can be imported, re-rigged and exported to glTF, FBX or a project.
- References to external documents, nested `<asset>` overrides, `<convex_mesh>`, `<spline>` and `<brep>`, skins of skins and UTF-16 files are not supported. Each is reported, or is an error.