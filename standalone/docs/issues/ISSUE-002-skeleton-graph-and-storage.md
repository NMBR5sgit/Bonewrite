# ISSUE-002: Skeleton "DAG" vs single-parent flat array; quaternion vs Mat4 storage

Spec §9.3 says `IrSkeleton` is an "arbitrary directed acyclic graph" of bones, but also: "flat array of joints; each joint holds parent index (−1 for root) and quaternion local bind transform". The canonical-scene contract uses `parentIndex` and `Mat4 localBindTransform/worldBindTransform`.

Conflict 1: a single parent index expresses a **forest** (multiple trees), not a general DAG (a bone with two parents). No target format (glTF, FBX, USD) supports multi-parent bones either.
Resolution (proposed): skeleton = forest (multiple roots allowed). Multi-parent behavior (e.g., a bone driven by two parents) is represented as a constraint (`ChildOf` with weights) in the rig graph, which exporters bake. Meets every spec use case without breaking the flat-array contract.

Conflict 2: quaternion (spec storage note) vs Mat4 (contract).
Resolution (proposed): serialize TRS with quaternion rotation (no shear, exact round trip of glTF TRS); `local_bind_transform`/`world_bind_transform` Mat4 fields exist as derived caches computed on load. Source matrices with shear are decomposed with a `Approximated` report entry, and the original matrix is kept in the extension bag.
Status: resolved — owner accepted forest + TRS storage with derived Mat4 caches (2026-12-22).
