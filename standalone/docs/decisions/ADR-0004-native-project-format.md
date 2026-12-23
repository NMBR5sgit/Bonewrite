# ADR-0004: Native project format `.bonewrite`

Status: ACCEPTED (with ADR-0002, 2026-12-22)

Context: Spec §10 requires a versioned, documented, non-destructive project format that preserves unknown plugin data and is richer than any export format. §12.1 Option A suggests ZIP + JSON + binary buffers.

Options: (1) ZIP + JSON + content-addressed binary buffers; (2) single binary schema (FlatBuffers/Cap'n Proto); (3) SQLite.

Decision: (1). Layout in DESIGN_PHASE0 §6. Deterministic writer (sorted keys, stable ID order, STORED or fixed-level DEFLATE, fixed timestamps) so the same scene saves byte-identically and can be golden-tested. Buffers are little-endian typed arrays named by BLAKE3 hash. `manifest.json.schema_version` semver; migrations are pure, tested JSON→JSON steps; a backup is written before migrating. Unknown `extensions/*` shards and unknown fields are preserved verbatim. Writes go to a temp file + atomic rename.

Consequences: Diffable, inspectable with any unzip tool, simple to fuzz. Large projects pay ZIP overhead on save (mitigated by unchanged-buffer reuse).
