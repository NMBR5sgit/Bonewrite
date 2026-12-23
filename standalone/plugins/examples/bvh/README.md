# BVH skeleton plugin (third-party example)

A Bonewrite format plugin as a third party would write one. It is a
`cdylib` in its own Cargo workspace, depends only on `bw_plugin_abi`, is
loaded from a package directory, and passes the conformance suite
(`crates/conformance/tests/bvh.rs`).

```sh
cargo build --release --manifest-path plugins/examples/bvh/Cargo.toml
# package: plugin.toml + bin/<platform>/bw_example_bvh.dll|libbw_example_bvh.so
```

## What is carried

| BVH | Bonewrite IR | Notes |
|-----|--------------|-------|
| `ROOT` / `JOINT` | one bone each, in file order (ids 0..n, parents first) | several `ROOT`s give a multi-root skeleton |
| joint name | bone name | names may contain spaces |
| `OFFSET x y z` | `rest_local = bind_local = translation(offset * scale)`, no rotation, unit scale | BVH rest frames are world-aligned |
| — | bone length = distance to the first child, else to the End Site, else 0 | |
| `CHANNELS` | extension `bvh:joints[i].channels` | no IR field; export writes them back |
| `End Site` | extension `bvh:joints[i].end_site` (metres) | |
| first `ROOT` name | skeleton name | |
| units | import option `scale` (metres per BVH unit, default `0.01`) | Read `BVH_UNITS_ASSUMED`; recorded as `source_unit_scale_meters` |
| axes | unchanged: BVH is Y-up and right-handed, like the IR | `source_up_axis = y` |

## What is dropped (and reported)

- **MOTION.** Plugin ABI v1 carries no animation. A MOTION section with any
  non-zero value is reported as **Dropped `BVH_MOTION_DROPPED`**, with the
  frame count and frame time. An all-zero MOTION is only the rest pose
  (Read `BVH_MOTION_REST_ONLY`); a missing one gives Read `BVH_NO_MOTION`.
- **Invalid UTF-8** in names becomes U+FFFD (Converted `BVH_TEXT_LOSSY`).

Malformed files fail with `RIG_ERR_FORMAT` and one Error entry:
`BVH_NOT_BVH`, `BVH_TRUNCATED`, `BVH_STRUCTURE`, `BVH_BAD_NUMBER`,
`BVH_BAD_CHANNELS`, `BVH_MOTION`, `BVH_NO_JOINTS` or `BVH_TOO_LARGE`. The
parser is iterative and limited to 65 536 joints and a nesting depth of
1 024.

## Export

Export writes the first skeleton: OFFSETs are the world-space differences
of the rest heads, divided by the export option `scale` (default `0.01`),
followed by one MOTION frame of zeros (`frame_time`, default 1/30 s).
CHANNELS and End Sites come from `bvh:joints` when its entry matches the
bone name. Otherwise the defaults are used: the root gets the 6 usual
channels, joints get `Zrotation Xrotation Yrotation`, and a leaf gets an
End Site at its tail.

The pre-flight report names everything BVH cannot hold:

| Code | Category |
|------|----------|
| `BVH_REST_ROTATIONS_BAKED`, `BVH_REST_SCALE_BAKED`, `BVH_BONE_LENGTH_DERIVED` | Approximated |
| `BVH_BIND_POSE_DROPPED`, `BVH_BONE_ROLL_DROPPED`, `BVH_DEFORM_FLAG_DROPPED`, `BVH_BONE_ROLE_DROPPED`, `BVH_EXTRA_SKELETONS_DROPPED`, `BVH_SKELETON_NAME_DROPPED`, `BVH_MESHES_DROPPED`, `BVH_MATERIALS_DROPPED`, `BVH_NODES_DROPPED`, `BVH_EXTENSIONS_DROPPED` | Dropped |
| `BVH_NAMES_SANITIZED`, `BVH_LAYOUT_DEFAULTED`, `BVH_BONE_IDS_RENUMBERED`, `BVH_PARENT_INVALID` | Converted |
| `BVH_NO_SKELETON`, `BVH_EMPTY_SKELETON` | Error: nothing to write |

The host adds its own entries for rig data ABI v1 does not expose.

A BVH file imported and exported again round-trips without differences
(the conformance `roundtrip:` checks).

## Files

- `src/lib.rs`: ABI glue, the IR mapping and the export plan.
- `src/bvh.rs`: BVH parser and writer (no ABI types; unit-tested).
- `src/json.rs`: a minimal JSON reader and writer, so the plugin needs no
  dependency other than the ABI crate.
- `samples/*.bvh` and `*.expected.json`: conformance samples and goldens.
  Run with `BW_BLESS=1` to rewrite the goldens.
