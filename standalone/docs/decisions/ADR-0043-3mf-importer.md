# ADR-0043: 3MF importer

Status: ACCEPTED (2026-12-23). New crates `formats/3mf` (`fmt_3mf`, plugin id `bonewrite.3mf`, RIG_API_VERSION 1, import only) and `formats/3mf/plugin` (cdylib twin). New third-party component: `quick-xml` 0.41.0 (MIT). The existing `zip` 9.10.0 is reused.

## Context
3MF is the package format that slicers (PrusaSlicer, Bambu Studio, OrcaSlicer, Cura) and CAD tools now use in place of STL. Users bring 3MF parts to Bonewrite to rig mechanical assemblies. A 3MF file is an OPC (ZIP) package. Its main part is an XML model with objects (meshes or component assemblies), a build list that places them, and units. The 3MF Core specification is public and free to implement.

Real files are large: the reference input `johnny5.3mf` has a 40 MB model part. They also carry slicer data that has no place in the IR: thumbnails, settings, paint data, and per-triangle attributes in vendor namespaces. 3MF files come from the internet, so the reader must withstand hostile packages: ZIP bombs, deep XML, component cycles and huge index values.

## Decision
- **Reading.**
  - The file comes in through `Host::read_file` (capability gate `read_files`), as for every importer.
  - The ZIP is opened in memory with `zip` (deflate only).
  - Every XML part is parsed as a stream with `quick-xml`'s `NsReader`, so namespaces are resolved by URI, not by prefix.
  - The model part is never held as one string. Vertices are converted as they are read.
- **Package.**
  - The root model is the `3dmodel` relationship in `_rels/.rels`. If that file or relationship is missing, the reader uses `3D/3dmodel.model` and reports a Warning.
  - Part names are compared as OPC requires: case-insensitive, percent-decoded, leading `/` removed, relative targets resolved.
  - Production-extension `p:path` references load the other model parts on demand. Objects are keyed by (part, id), and each part uses its own unit.
- **Geometry and units.**
  - Units are `micron`, `millimeter` (the default), `centimeter`, `inch`, `foot` and `meter`, converted to metres. Any other unit is an Error.
  - Axes: 3MF is right-handed Z-up, so positions map (x, y, z) → (x, z, −y). Transforms map as L = P·M·Pᵀ by exact index shuffling, so no rounding noise is added. Both conversions are reported Converted.
  - Positions are parsed as f64, scaled and converted, then stored as f32.
- **Scene.**
  - Each mesh object becomes one IR mesh with one whole-mesh, material-less submesh. Every node that instances the object shares that mesh.
  - Components become child nodes, resolved recursively. Each build item becomes a root node.
  - Transforms are the spec's row-vector 3×4 matrices, decomposed to TRS. Shear is reported Approximated (same tolerance as glTF). A negative determinant is kept as a negative scale and reported as a Warning.
  - Only objects reachable from the build are output. The rest are reported Dropped.
  - Objects whose type is not `model` are imported and reported as a Warning that names the type.
- **Names.** In order of preference:
  - `object@name`;
  - the PrusaSlicer `Metadata/Slic3r_PE_model.config` or Bambu/Orca `Metadata/model_settings.config` name (Converted `3MF_VENDOR_NAMES`);
  - `object <id>` (Converted).
- **Metadata.** Model `<metadata>` goes into the extension bag under key `3mf:metadata`, as a JSON object of name → value (Converted). Duplicate names keep the first value and are reported as a Warning.
- **Nothing is lost silently.** All of the following are reported Dropped by code, with counts and keywords:
  - materials, colours, textures and triangle property indices;
  - beam lattices, slices and triangle sets;
  - vendor files, thumbnails and other parts;
  - unknown namespaces, elements and attributes (for example PrusaSlicer `item@printable` and `slic3rpe:custom_supports`);
  - UUIDs, part numbers, `xml:lang` and comments.
  The volume settings in the vendor config are reported Dropped. Non-printing volume types (modifier or negative volumes, whose triangles are already in the object mesh) are reported as a Warning.
- **Required extensions.** If `requiredextensions` names an extension the reader does not support, the import is refused with `RIG_ERR_UNSUPPORTED`, because Core §3.4 forbids processing the file without it. Core and production count as supported.
- **Hostile input.**
  - Hard caps:
    - package ≤ 2 GiB;
    - ≤ 65,536 ZIP entries;
    - total and per-part decompressed bytes ≤ 1 GiB, which the import option `max_uncompressed_mib` may lower but never raise;
    - small parts (relationships, configs) ≤ 64 MiB;
    - XML depth ≤ 64;
    - component nesting ≤ 64;
    - model parts ≤ 1024;
    - expanded scene nodes ≤ 1,000,000.
  - The size an entry declares is checked first. A capped reader then fails as soon as the stream passes the cap, so a lying header cannot get past it.
  - DOCTYPE declarations are refused, so there are no entity bombs.
  - The following are Errors (at most 32 listed, plus a count): bad or out-of-range indices, non-finite numbers, malformed transforms, missing objects, duplicate ids and cycles.
  - On any Error the import returns `RIG_ERR_FORMAT` with the report, and never panics.
- **Determinism.** Meshes are written in part and document order. Nodes are written depth-first in build-item order. Report entries come in a fixed order, and counted entries are sorted by code. The fixture `assets/fixtures/parts_plate.3mf` is generated by `parts_plate()` in `formats/3mf/src/tests.rs`, with fixed ZIP timestamps. A test compares it with the committed bytes, and `BW_BLESS=1` regenerates it.

## Consequences
- 3MF parts and slicer projects import as geometry with their placement, instancing and names. You rig them as you would OBJ or STL. On `johnny5.3mf` (6.2 MB package, 58 objects) the import takes about 0.3 s in a release build.
- Colours and materials are not carried. A later version could map `basematerials` and colour groups to IR materials and vertex colours. The Dropped codes show which files would benefit.
- There is no 3MF exporter. A writer would need the inverse unit and axis mapping and a choice of how to flatten skeletons. It is left for a later ADR.
- A vendor config is matched to objects by the root part's object ids. If a slicer numbers its config differently, the names fall back to `object <id>`, which is still deterministic.
- `quick-xml` is a new dependency (MIT, pure Rust, default features). It is used only by `fmt_3mf`.
