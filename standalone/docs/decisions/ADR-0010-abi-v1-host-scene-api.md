# ADR-0010: Concrete host scene API for RIG_API_VERSION 1

Status: ACCEPTED (2026-12-22). Extends — does not alter — the spec §9.7 / plugin-abi contract.

Context: The contract fixes the entry points (`rig_plugin_info`, `rig_plugin_init`, `rig_plugin_shutdown`, `rig_get_importer`, `rig_get_exporter`), the importer/exporter vtables, host ownership of `RigScene`, the host allocator, cancellation, progress, logging, and capability-gated file I/O, and names example scene functions (`scene_add_mesh`, `scene_set_vertex_attr`, `scene_add_bone`, `scene_set_skin_weights`, `scene_add_material`, `scene_add_morph_target`, "plus iterators to read the same"). It leaves the exact function table and the option/report structs open.

Decision:
- `RigHost` is a `#[repr(C)]` table of function pointers, passed to `rig_plugin_init` and to every vtable call. Signatures of `log(level, msg)`, `alloc(size)`, `free(ptr)`, `is_cancelled()`, `progress(fraction, msg)` match the contract templates exactly (no context argument; the host tracks the single active operation per process — plugin operations are serialized, and importers/exporters move to a worker process in M4).
- File I/O: `read_file(path, &data, &len)` (host-allocated; plugin frees with `free`) and `write_file(path, data, len)`; the host checks the plugin's declared `read_files`/`write_files` capability **and** an operation-scoped path allow-list (import: the file and its directory; export: the target and its directory).
- Scene write: `scene_set_metadata`, `scene_add_node`, `scene_add_mesh`, `scene_set_vertex_attr`, `scene_add_submesh`, `scene_add_morph_target`, `scene_add_skeleton`, `scene_add_bone`, `scene_set_skin_weights`, `scene_add_material`, `scene_set_extension`, `scene_report`. Handles are `int32_t` indices (≥ 0) or negative `RIG_ERR_*`.
- Scene read (iterators): `scene_node_count/get_node`, `scene_mesh_count/get_mesh`, `scene_get_vertex_attr`, `scene_get_submesh`, `scene_get_morph`, `scene_skeleton_count/get_skeleton`, `scene_get_bone`, `scene_get_skin`, `scene_material_count/get_material`, `scene_extension_count/get_extension`, `scene_get_metadata`. Returned pointers stay valid until the plugin call returns.
- Export pre-flight: `report_add(RigReport*, category, severity, code, message)`; categories = Read/Converted/Approximated/Dropped/Warning/Error (0..5), severity Info/Low/Medium/High (0..3).
- `RigImportOptions` / `RigExportOptions` carry one `const char *options_json` validated against the plugin's `options_schema_json()`.
- Geometry crosses the ABI as `float` arrays, transforms as `double` TRS (`t[3]`, `r[4]` xyzw, `s[3]`), matrices as column-major `double[16]`, all in UISG.
- Panics/exceptions never cross the boundary: the Rust SDK wraps every callback in `catch_unwind` and returns `RIG_ERR_INTERNAL`.
- Built-in formats are compiled as rlibs exposing a `PluginEntry` (same function pointers) registered statically by the application binary; the identical code is exported from a thin `cdylib` crate as a `.rigplugin`. Core/engine crates never depend on format crates.

Consequences: The header `crates/plugin-abi/include/bonewrite_plugin.h` (MIT) mirrors these definitions; layout tests in `bw_plugin_abi` pin struct sizes so drift fails CI. Any change requires bumping `RIG_API_VERSION` (host keeps N−1).
