# ADR-0028: Plugin SDK templates, examples and the conformance suite

Status: ACCEPTED (2026-12-22). M6-C (spec §9.4 plugin kinds, §9.5 package layout, §9.7 C ABI, §10 fidelity reports and "no silent data loss"). Builds on ADR-0010 (C ABI), ADR-0011 (capabilities, options), ADR-0025 (backend seam) and ADR-0026 (store). Changes no ABI.

## Context
Until M6-C the only plugins were Bonewrite's own format adapters. They sit in the workspace, share its lints and test helpers, and are built by it. A third party has none of that:
- no example of a plugin built outside the workspace;
- no template to start from;
- no way to check a package before users load it.

The fidelity rules (report every change, never panic, honour cancellation) were enforced only by each adapter's own tests.

## Decision
- **Examples are built like third-party code.** `plugins/examples/bvh` and `sdk/templates/rust-format-plugin` each have their own `[workspace]` and depend only on `bw_plugin_abi` (path dependency, MIT). The root workspace lists them in `exclude`. Tests build them with `cargo build --manifest-path ... --target-dir target/conformance-ext`, a target directory of their own, so they never contend for the workspace build lock or share its feature unification.
- **BVH example (`com.example.bvh`).** BVH is a real format that the IR carries only in part, so the example has to report:
  - **Joints.** Each joint is one bone in file order. The rest pose is a translation of `OFFSET * scale` with identity rotation, because BVH rest frames are world-aligned. The length goes to the first child or the End Site. Import option `scale` defaults to 0.01 and is reported as Read `BVH_UNITS_ASSUMED`.
  - **CHANNELS and End Sites** have no IR field. They are kept in the scene extension `bvh:joints`, so export reproduces them.
  - **MOTION.** ABI v1 has no animation, so a non-rest MOTION is Dropped `BVH_MOTION_DROPPED`. Export writes a single rest frame of zeros.
  - **Export pre-flight.** It names each loss: baked rest rotations and scales, bind pose, roll, deform flags, roles, extra skeletons, meshes, materials, nodes, other extensions, and sanitised names. Import → export → import is lossless.
  - **Size.** About 650 lines of code, not counting comments and blank lines: 466 for the mapping and the BVH codec (`lib.rs`, `bvh.rs`) and 182 for a small JSON reader and writer (`json.rs`). The JSON code is there so that no dependency besides the ABI is needed. Unit tests add 81 lines.
- **Templates.** `sdk/templates/rust-format-plugin` is a complete importer and exporter in 98 lines. `sdk/templates/c-format-plugin` is the same plugin in C99, using only names from `bonewrite_plugin.h`. Both implement the toy `.bonelist` format, so the two languages can be compared line for line. Both ship a sample and a golden, and the tests build both and pass them through the suite. The C template is compiled with MSVC (`vcvars64` + `cl /std:c11 /W4 /WX /LD`, found through vswhere as in `scripts/check_c_header.ps1`) or with `cc -std=c99 -Wall -Wextra -Werror -shared -fPIC`. When no compiler is found, the test prints why and returns.
- **Template pack example.** `plugins/examples/creature-pack` is data only (kind `template_pack`). It holds two `bonewrite.template/1` templates, `centipede` (body segment and leg-pair counts as parameters) and `bat` (finger count). A test checks how the bone count changes with each parameter.
- **`bw_conformance` crate.** It is a library; `bonewrite plugin test <package-dir> [--samples <dir>] [--bless]` wraps it (a registry with the WASM and worker loaders but no built-ins, so in-tree packages that share a built-in id can be tested; exit 9 when a check fails). The entry point is `run(&mut Registry, package_dir, &ConformanceOptions) -> ConformanceReport`. A report is a list of `Check { id, status: Pass | Fail | Skip(reason), details }` in a fixed order, with `to_text`, `to_json` / `to_json_string` and `exit_code` (0 or 1). The checks:

  | Group | Check ids | Passes when |
  |-------|-----------|-------------|
  | Manifest | `manifest` | it parses and validates, and the library for this platform exists (data kinds need none) |
  | Load | `load` | the host loads the package. Declared capabilities are approved for the run unless `approve_declared_capabilities` is false, and the previous trust is restored after loading. A duplicate id fails, and the plugin already registered under that id stays. |
  | Options | `options.import`, `options.export` | the schema is a JSON object schema and accepts `{}` with every option defaulted |
  | Samples | `samples` (only when none exist), `import:<s>`, `golden:<s>` | each file in `samples/` whose extension the importer claims imports with no Error entry. Its scene, with `source_path` cleared and compared in full with `diff_scenes`, plus its list of `(category, code)` pairs, must equal `<s>.expected.json` (format `bonewrite.conformance.expected/1`). `BW_BLESS=1` (`ConformanceOptions::from_env`) rewrites the goldens. |
  | Determinism | `determinism:<s>` | two imports give identical scene JSON and reports, and two exports are byte-identical |
  | Round trip | `roundtrip:<s>` | the export is re-imported through the same plugin (a `bw_roundtrip::RoundTrip`) and is not silent loss: differences are allowed only when a report declares a change |
  | Robustness | `robust.truncated:<s>` (first half), `robust.empty`, `robust.random` (seeded xorshift bytes, plus a sample head followed by random bytes), `robust.export_empty` | the call ends without a panic or timeout, and a failure carries an Error or Warning entry |
  | Cancellation | `cancel.import`, `cancel.export` | with the cancel flag already set, the operation ends as `Cancelled` |
  | Templates | `templates`, `templates:<file>` | every file loads through `bw_templates::load_dir` (duplicate ids included), generates with default parameters and `Target::NewSkeleton`, applies through `History`, and validates without errors |

- **Execution.** Every plugin call forces `OpOptions.plugin_id`, so robustness files are never routed to another plugin. Each call runs under a watchdog thread that sets the cancel flag when `time_budget` (30 s by default) runs out; the check then fails. Panics are caught. Scratch files go to a per-run directory that is removed afterwards. The package is unloaded at the end.
- **Deterministic reports.** Reports contain no timings. Paths are replaced by `<pkg>`, `<samples>` and `<work>`, and the library path is package-relative with `/`. Tests compare two runs byte for byte and assert that no temp or package path appears.
- **Docs.** `PLUGIN_GUIDE.md` at the workspace root (the location named in `docs/DESIGN_PHASE0.md`) covers:
  - kinds, layout, manifest, capabilities;
  - the C ABI and the Rust SDK, with the 98-line template;
  - a pointer to the WASM tier;
  - template packs, `plugin pack` / `install`, and the suite.

## Consequences
- A plugin author can copy a template, run the suite on the package and get a verdict that the host enforces the same way. The repository tests run it on the STL package (built as a cdylib, with samples under `crates/conformance/tests/samples/stl`), the BVH example, both templates, the creature pack and broken packages: bad manifests, a missing or invalid binary, a duplicate id, broken templates, an importer without samples. Each problem becomes a `Fail` check, never a panic.
- A native plugin that never polls `is_cancelled`, or that aborts the process, cannot be contained in-process. The watchdog only marks a cooperative plugin as too slow. The containment is the worker tier (ADR-0029) or WASM (ADR-0027), and the guide says so.
- The round-trip check relies on the silent-loss rule only: declared changes pass. Whether a declared loss is acceptable for a format is a product decision, not a conformance one. The details list every difference group for review.
- Goldens freeze provenance too (`adapter_id`, `adapter_version`, import options). A version bump therefore needs a re-bless, which is intended: the golden records exactly what users get.
- No new third-party crates were added.
