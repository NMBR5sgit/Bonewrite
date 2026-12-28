# Third-Party Dependency & Licence Audit (spec §12.4, §17)

Status: **candidate inventory** for Option A (nothing is vendored or built yet). Versions, licences and dates queried from the crates.io API and the GitHub API on 2026-12-22. Re-verify at adoption; `cargo deny` will enforce the allow-list in CI.

Licence allow-list proposal: MIT, Apache-2.0, Apache-2.0 WITH LLVM-exception, BSD-2/3-Clause, ISC, Zlib, Unlicense, CC0-1.0, Unicode-3.0, BSL-1.0 (ADR-0015). OFL-1.1 and Ubuntu-font-1.0 are allowed for embedded, unmodified UI fonts only (ADR-0015). For OR expressions the permissive option is always elected. Anything else needs an ADR.

| Crate / library | Version | Licence | OS | Role | Import/Export | Rig fidelity | Build complexity | Maintenance (as of 2026-12) | Redistributable | Notes |
|---|---|---|---|---|---|---|---|---|---|---|
| wgpu | 31.0.1 | MIT OR Apache-2.0 | Win/Linux/macOS | GPU abstraction | — | — | Low | Updated 2026-12-05 | yes | MSRV 1.87. **Adopted at 30.0.2** (the version egui-wgpu 0.38.1 pins); used only through the `egui_wgpu::wgpu` re-export, so there is a single wgpu in the graph |
| egui / eframe / egui-wgpu | 0.38.1 | MIT OR Apache-2.0 | all | UI | — | — | Low | Updated 2026-12-15 | yes | MSRV 1.95; AccessKit tree verified headless (P0-7 probe test in bw_app_ui) |
| egui_dock | 0.23.0 | MIT | all | Docking | - | - | Low | Updated 2026-12-02 | yes | **Adopted at M7 (ADR-0033).** Requires `egui ^0.38` (verified against the crates.io dependency list of 0.23.0; 0.22.0 needs egui ^0.37); MSRV 1.95; `serde` feature persists the layout |
| winit | 0.30.13 | Apache-2.0 | all | Windowing | — | — | Low | Updated 2026-12-08 | yes | via eframe |
| glam | 0.34.4 | MIT OR Apache-2.0 | all | f32 math (render) | — | — | Low | Updated 2026-12-21 | yes | |
| nalgebra | 0.35.0 | Apache-2.0 | all | f64 math (optional) | — | — | Low | Updated 2026-05-24 | yes | may use own f64 types instead |
| faer | 0.24.4 | MIT | all | Sparse linear solvers (heat diffusion) | — | — | Medium | Updated 2026-06-24 | yes | repo on Codeberg. **Adopted at 0.24.4 (M3)**: `default-features = false`, features `std` + `sparse-linalg`; sequential, no rayon |
| rayon | 1.12.0 | MIT OR Apache-2.0 | all | Parallel CPU skinning/solvers | — | — | Low | Updated 2026-04-14 | yes | |
| gltf | 1.4.1 | MIT OR Apache-2.0 | all | glTF/GLB read | Import | Skins, morphs, anim | Low | **crates.io release 2024-05-10; repo last push 2026-05-11** | yes | **Flag (R-12):** stale release; isolated in fmt_gltf; GLB writer is in-house |
| ufbx (Rust binding; vendors ufbx C) | 0.11.8 | MIT OR Unlicense | all | FBX (+OBJ) read | Import only | Excellent | Medium (C compile via MSVC/clang) | Crate updated 2026-12-13; C repo pushed 2026-12-21 | yes | GitHub licence detection shows NOASSERTION (dual-licence file); crate metadata MIT OR Unlicense — confirm text at adoption |
| tobj | 4.0.5 | MIT | all | OBJ/MTL read | Import | none | Low | Updated 2026-08-02 | yes | |
| stl_io | 0.11.1 | MIT | all | STL read/write | both | none | Low | Updated 2026-12-03 | yes | |
| zip | 9.10.0 | MIT | all | `.bonewrite` container | — | — | Low | Updated 2026-12-18 | yes | |
| serde / serde_json | 1.0.230 / 1.0.157 | MIT OR Apache-2.0 | all | Serialization | — | — | Low | active | yes | |
| toml | 1.2.3 | MIT OR Apache-2.0 | all | plugin.toml, templates | — | — | Low | active | yes | |
| blake3 | 1.8.9 | CC0-1.0 OR Apache-2.0 (± LLVM-exception) | all | Content-addressed buffers | — | — | Low | active | yes | |
| bytemuck | 1.25.2 | Zlib OR Apache-2.0 OR MIT | all | GPU buffer casts | — | — | Low | active | yes | |
| libloading | 0.9.1 | ISC | all | Native plugin loading | — | — | Low | Updated 2026-11-13 | yes | |
| wasmtime | 52.0.0 | Apache-2.0 WITH LLVM-exception | all | WASM plugin tier (M6) | — | — | High (large) | Updated 2026-12-21 | yes | MSRV 1.98 |
| rfd | 0.18.0 | MIT | all | Native file dialogs | — | — | Low | Updated 2026-11-07 | yes | goes in bw_platform |
| sprs | 0.11.6 | MIT OR Apache-2.0 | all | Sparse matrices (alt.) | — | — | Low | Updated 2026-10-13 | yes | alternative to faer's sparse types |

## Adopted (direct dependencies in `Cargo.lock`)

Updated with every crate added. Transitive dependencies (62 packages in the lock file at M0/P0-2; 235 third-party packages in the Windows graph after the GUI stack at M0/P0-5) are covered by the `cargo deny` allow-list once CI exists (P0-8). Audit on 2026-12-22 via `cargo metadata --filter-platform x86_64-pc-windows-msvc`: every package has an allow-listed licence option except those handled by ADR-0015.

| Crate | Locked version | Licence | Used by | Since |
|---|---|---|---|---|
| serde | 1.0.230 | MIT OR Apache-2.0 | bw_math, bw_ir, bw_core, bw_project, bw_plugin_host | M0 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | bw_ir, bw_core, bw_project, bw_plugin_host | M0 |
| zip | 9.10.0 (`deflate` only) | MIT | bw_project, bw_plugin_host (`.rigplugin` bundles, M6, ADR-0026), fmt_3mf (3MF packages, read in memory, ADR-0043), bw_builtins (`.zip` model archives, entry/size/ratio limits, ADR-0070) | M0 |
| rar-reader | 0.1.0 (no dependencies of its own; safe Rust, read only; a port of libarchive's RAR readers, no UnRAR code) | BSD-2-Clause (Copyright (c) 2026 Josh Lambert, and the libarchive notices: 2003-2007 Tim Kientzle, 2011 Andres Mejia, 2018 Grzegorz Antoniak; its LICENSE and NOTICE are reproduced verbatim in `THIRD_PARTY_NOTICES.txt`, which every package ships beside this file; a test keeps it equal to the locked crate's files) | bw_builtins (`.rar` model archives, RAR 4 and 5, checksums verified, limits derived from the archive limits, ADR-0077) | ADR-0077 |
| quick-xml | 0.41.0 (default features in fmt_3mf; none in fmt_dae) | MIT | fmt_3mf (streaming XML of 3MF model parts, relationships and vendor configs; no DTD or external entities, ADR-0043), fmt_dae (events into a bounded COLLADA tree; no DTD or entity expansion, ADR-0048), fmt_x3d (no default features; events into a bounded X3D tree, no entity expansion, ADR-0062) | ADR-0043, ADR-0048 |
| flate2 | 1.1.11 (`default-features = false`, `rust_backend`; already locked through zip and png, with crc32fast, miniz_oxide, adler2 and simd-adler32) | MIT OR Apache-2.0 | fmt_x3d (`.x3dz` / `.x3dvz` / `.wrz` gzip, inflated size capped at 1 GiB, ADR-0062), fmt_blend (gzip-compressed `.blend`, decompressed size capped at 2 GiB, ADR-0068) | ADR-0062 |
| ruzstd | 0.9.1 (pinned `=0.9.1`, `default-features = false`, `std`; no dependencies of its own in the lock file; pure Rust, no C) | MIT | fmt_blend (zstd-compressed `.blend`, as Blender 3.0 and later write them; decompressed size capped at 2 GiB, ADR-0068) | ADR-0068 |
| lz4_flex | 1.0.0 (pinned `=1.0.0`, `default-features = false`, `std`: the raw block API only, no `frame` feature, so no `twox-hash`; no dependencies of its own in the lock file; pure Rust, no C; MSRV 1.81) | MIT | fmt_usd (LZ4 blocks of binary USDC "Crate" layers: token, field, path and spec sections and compressed arrays; decompressed size bounded by each section's declared size, ADR-0075) | ADR-0075 |
| encoding_rs | 0.8.35 (pinned `=0.8.35`; only dependency `cfg-if` 1.0.5, already locked; MSRV 1.36) | (Apache-2.0 OR MIT) AND BSD-3-Clause (the BSD-3-Clause part covers the WHATWG-derived index data) | fmt_pmx (Shift-JIS names in PMD and VMD, ADR-0061) | ADR-0061 |
| image | 0.25.10 (default-features off; `png` + `jpeg` only) | MIT OR Apache-2.0 | bw_render (decodes PNG/JPEG material textures off the UI thread; size-bounded, ADR-0050) | ADR-0050 |
| blake3 | 1.8.9 | CC0-1.0 OR Apache-2.0 | bw_project | M0 |
| toml | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 | bw_plugin_host (plugin.toml), bw_templates (rig templates, M5) | M0 |
| libloading | 0.9.1 | ISC | bw_plugin_host (native plugins) | M0 |
| gltf | 1.4.1 | MIT OR Apache-2.0 | fmt_gltf (parse + validate; `default-features = false`, features utils/names/extras/extensions; no `import`, so all file access goes through the host gate) | M0 |
| gltf-json | 1.4.1 | MIT OR Apache-2.0 | transitive (gltf) | M0 |
| gltf-derive | 1.4.1 | MIT OR Apache-2.0 | transitive (gltf, proc-macro) | M0 |
| byteorder | 1.5.1 | Unlicense OR MIT | transitive (gltf) | M0 |
| inflections | 1.1.1 | MIT | transitive (gltf-derive, build-time) | M0 |
| eframe | 0.38.1 (default features: wgpu, accesskit, default_fonts, …) | MIT OR Apache-2.0 | bw_app_ui | M0/P0-5 |
| egui, egui-winit, epaint, emath, ecolor | 0.38.1 | MIT OR Apache-2.0 | transitive (eframe) | M0/P0-5 |
| epaint_default_fonts | 0.38.1 | (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0 | transitive (egui); embedded UI fonts, notices required in distributions (ADR-0015) | M0/P0-5 |
| egui_dock (`serde` feature) | 0.23.0 | MIT | bw_app_ui (dockable panel layout; ADR-0033). Maintenance: release 2026-12-02, last release verified 2026-12-22. Brings in build-time proc-macro crates `duplicate` 2.0.1 (MIT OR Apache-2.0), `proc-macro2-diagnostics` 0.10.1 (MIT/Apache-2.0) and `heck` 0.5.0 (MIT OR Apache-2.0); `paste` and `thiserror` 2 were already in the graph | M7 |
| egui-wgpu | 0.38.1 | MIT OR Apache-2.0 | bw_render (wgpu re-export, texture registration) | M0/P0-5 |
| wgpu, wgpu-core, wgpu-hal, wgpu-types, naga | 30.0.2 | MIT OR Apache-2.0 | transitive (egui-wgpu); used by bw_render | M0/P0-5 |
| gpu-allocator | 0.28.0 | MIT OR Apache-2.0 | transitive (wgpu-hal, D3D12/Vulkan) | M0/P0-5 |
| winit | 0.30.13 | Apache-2.0 | transitive (eframe) | M0/P0-5 |
| accesskit / accesskit_windows / accesskit_winit | 0.25.2 / 0.35.3 / 0.34.3 | MIT OR Apache-2.0 / MIT OR Apache-2.0 / Apache-2.0 | transitive (eframe accessibility) | M0/P0-7 |
| arboard | 3.7.0 | MIT OR Apache-2.0 | transitive (egui-winit clipboard) | M0/P0-5 |
| clipboard-win, error-code | 5.5.0, 3.4.0 | BSL-1.0 | transitive (arboard, Windows) | M0/P0-5 |
| self_cell | 1.3.0 | Apache-2.0 OR GPL-2.0-only (Apache-2.0 elected) | transitive | M0/P0-5 |
| windows | 0.62.2 | MIT OR Apache-2.0 | transitive (Windows platform bindings) | M0/P0-5 |
| glam | 0.34.4 (`bytemuck` feature) | MIT OR Apache-2.0 | bw_render, bw_app_ui (f32 render math; core stays f64 bw_math) | M0/P0-5 |
| bytemuck (+ bytemuck_derive) | 1.25.2 (1.12.1) | Zlib OR Apache-2.0 OR MIT | bw_render (GPU buffer casts) | M0/P0-5 |
| rfd | 0.18.0 | MIT | bw_app_ui (native open/save dialogs) | M0/P0-5 |
| pollster | 0.4.0 | Apache-2.0/MIT | bw_render dev-dependency (headless GPU tests) | M0/P0-5 |
| ufbx (Rust binding, vendors ufbx C single-file library) | 0.11.8 | MIT OR Unlicense (MIT elected; Copyright (c) 2020 Samuli Raivio; the crate tarball ships no LICENSE file, so the MIT text with that notice must be reproduced in distributions) | fmt_fbx (FBX read: `load_memory` only, no external file access) | M0/P0-6 |
| cc, find-msvc-tools, shlex | 1.15.0, 0.1.18, 2.0.1 | MIT OR Apache-2.0 | build-time (ufbx C compile) | M0/P0-6 |
| faer | 0.24.4 (`default-features = false`, features `std` + `sparse-linalg`; sequential, no rayon) | MIT | bw_skinning (sparse linear solves for skin weights); bw_app_ui only indirectly via bw_skinning | M3 |
| wasmtime | 52.0.0 (`default-features = false`, features `cranelift` + `runtime` + `std`; no WASI, cache, component model, threads, async, GC or parallel compilation; MSRV 1.98) | Apache-2.0 WITH LLVM-exception | bw_plugin_wasm (sandboxed WASM plugin tier, ADR-0027); dev-only feature `wat` for adversarial WAT test modules | M6 |

M3 transitive packages brought in only by faer (verified with `cargo tree -p bw_skinning -e normal --target x86_64-pc-windows-msvc` and `cargo metadata --filter-platform x86_64-pc-windows-msvc`; every one has an allow-listed licence, no flags):

| Crate | Locked version | Licence |
|---|---|---|
| faer-traits | 0.24.0 | MIT |
| dyn-stack | 0.13.2 | MIT |
| dyn-stack-macros (proc-macro) | 0.1.3 | MIT |
| equator | 0.2.2, 0.6.0 | MIT |
| equator-macro (proc-macro) | 0.2.1, 0.6.0 | MIT |
| gemm, gemm-c32, gemm-c64, gemm-common, gemm-f32, gemm-f64 | 0.19.0 | MIT |
| nano-gemm, nano-gemm-c32, nano-gemm-c64, nano-gemm-core, nano-gemm-f32, nano-gemm-f64 | 0.2.2, 0.2.1, 0.2.1, 0.2.1, 0.2.1, 0.2.1 (in that order) | MIT |
| private-gemm-x86 | 0.1.22 | MIT |
| pulp | 0.22.3 | MIT |
| pulp-wasm-simd-flag | 0.1.1 | MIT |
| reborrow | 0.5.5 | MIT |
| qd | 0.8.0 | MIT |
| raw-cpuid | 11.6.0 | MIT |
| generativity | 1.2.1 | MIT OR Apache-2.0 |
| num-complex | 0.4.6 | MIT OR Apache-2.0 |
| num_cpus | 1.17.0 | MIT OR Apache-2.0 |
| paste (proc-macro) | 1.0.15 | MIT OR Apache-2.0 |
| seq-macro (proc-macro) | 0.3.6 | MIT OR Apache-2.0 |

`bw_app_ui` also depends on `bw_skinning` (workspace crate, no new third-party code). Other packages in the faer tree (bytemuck, cfg-if, libm, num-traits, once_cell, serde, syn, quote, proc-macro2, etc.) were already in the graph.

M6 transitive packages brought in by wasmtime (verified 2026-12-22 with `cargo tree -p wasmtime -e normal --target x86_64-pc-windows-msvc`; every one has an allow-listed licence, no flags):

| Crate | Locked version | Licence |
|---|---|---|
| wasmtime-environ, wasmtime-internal-{core, cranelift, component-util, jit-icache-coherence, unwinder, versioned-export-macros (proc-macro)} | 52.0.0 | Apache-2.0 WITH LLVM-exception |
| pulley-interpreter, pulley-macros (proc-macro) | 52.0.0 | Apache-2.0 WITH LLVM-exception |
| cranelift-{assembler-x64, bforest, bitset, codegen, codegen-shared, control, entity, frontend, native} | 0.139.0 | Apache-2.0 WITH LLVM-exception |
| regalloc2 | 0.15.4 | Apache-2.0 WITH LLVM-exception |
| target-lexicon | 0.13.6 | Apache-2.0 WITH LLVM-exception |
| wasmparser, wasm-encoder, wasmprinter | 0.264.0 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| gimli | 0.33.0 | MIT OR Apache-2.0 |
| object | 0.40.0 | Apache-2.0 OR MIT |
| postcard, cobs | 1.2.0, 0.3.0 | MIT OR Apache-2.0 |
| sha2, digest, block-buffer, crypto-common, generic-array, typenum, cpufeatures | 0.10.9, 0.10.7, 0.10.4, 0.1.7, 0.14.7, 1.20.1, 0.2.17 | MIT OR Apache-2.0 (generic-array: MIT) |
| anyhow, arbitrary, allocator-api2, bumpalo, leb128fmt, rustc-hash, semver, itertools, either | 1.0.105, 1.5.0, 0.2.22, 3.20.4, 0.1.0, 2.1.5, 1.0.28, 0.14.0, 1.19.0 | MIT OR Apache-2.0 |
| foldhash | 0.2.0 | Zlib |
| termcolor, winapi-util | 1.4.1, 0.1.11 | Unlicense OR MIT |

Other packages in the wasmtime tree (bitflags, hashbrown, indexmap, log, memchr, smallvec, thiserror, serde_derive, windows-sys, etc.) were already in the graph. Dev-only (`wat` feature, tests of bw_plugin_wasm): `wat`/`wast` (Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT), which are not shipped.

serde_json is built with the `float_roundtrip` feature (exact f64 parsing), so
project files and glTF extras round-trip bit-for-bit.

In-house (no third-party code): `bw_plugin_abi` + `include/bonewrite_plugin.h` (MIT), the WASM guest SDK `bonewrite_wasm_guest` (MIT) and the WASM example plugins, the plugin store and its deterministic `.rigplugin` zip writer (on the `zip` crate), the worker protocol (`bw_worker`), the conformance suite (`bw_conformance`), the BVH example plugin and the Rust/C plugin templates (MIT), the GLB writer, the FBX 7.4 binary writer and decoder (`fmt_fbx::binary`, written from the format description, no code taken from other FBX implementations), the options-schema validator (ADR-0011).

## Packaging components (M8, ADR-0036)

Not Cargo dependencies. Pinned by version and sha256 in `scripts/package_linux.sh`; verified 2026-12-23.

| Component | Version | Licence | Shipped? | Notes |
|---|---|---|---|---|
| AppImage type2-runtime (`runtime-x86_64`) | release `20251108`, sha256 `2fca8b44…ec260d` | MIT | **Yes**: the executable header of `Bonewrite-<v>-x86_64.AppImage` | Its LICENSE states that it statically links musl libc (MIT), **libfuse (LGPL-2.1)**, squashfuse (BSD-2-Clause), libzstd (BSD-3-Clause OR GPL-2.0) and zlib (zlib). Bonewrite's own code is in the separate squashfs payload and is not linked with them. LGPL-2.1 relinking: the runtime's complete source and build scripts are public at the pinned release (github.com/AppImage/type2-runtime), and the runtime can be replaced in an AppImage (`appimagetool --runtime-file`). The `.deb` and the Windows zip do not contain it. |
| appimagetool | 1.9.1 (x86_64), sha256 `ed4ce84f…384eb0` | MIT (repository licence file; GitHub reports "Other") | No (build tool only) | Builds the AppImage inside the build container. |
| Ubuntu 20.04 build image, Debian packaging tools (`dpkg-deb`, `dpkg-shlibdeps`, `desktop-file-validate`, `appstreamcli`) | distribution packages | various (GPL-2.0+ etc.) | No (build tools only) | Used only inside the build container. |
## Windows installer tools (M10, ADR-0038)

Build tools only; nothing below is shipped inside the installers.

| Component | Version | Licence | Shipped? | Notes |
|---|---|---|---|---|
| WiX Toolset (`wix` dotnet tool) | 5.0.2, local tool in `target\tools\wix` | MS-RL (v5.0.2 `LICENSE.TXT`); no Open Source Maintenance Fee (introduced with v6.0.0) | No | Builds `Bonewrite-<v>-x64.msi`. v6/v7 are not used because their binaries require the OSMF EULA. |
| Windows SDK `makeappx.exe`, `signtool.exe`, `rc.exe` | SDK 10.0.26100 | Microsoft SDK licence | No | MSIX packing/signing and icon resource compilation (`build.rs`). |

## Evaluated, not adopted (now)

| Library | Licence | Reason |
|---|---|---|
| Autodesk FBX SDK | Proprietary EULA | Autodesk documentation: "cannot be redistributed or repackaged without written permission from Autodesk". Rejected for shipping builds (R-03). |
| russimp 3.2.1 (Assimp binding) | crate licence field "non-standard" (Assimp: BSD-3-Clause) | Licence field needs review; last release 2025-04; heavy C++ build. Deferred to Tier-3 legacy plugin (R-12). |
| Slint 1.19.1 | GPL-3.0-only OR Slint Royalty-free 2.0 OR Slint Software 3.0 | Adds a licensing decision; egui suffices. |
| Qt 6 | LGPL-3 / commercial | Option B only (ADR-0002). |
| OpenUSD (C++) and the `openusd` crate 0.9.0 | OpenUSD: Tomorrow Open Source Technology License 1.0 (Apache-2.0 with a different section 6, "Trademarks"; `LICENSE.txt`, `release` branch, checked 2026-12-25). `openusd` crate: MIT, but it ships OpenUSD's TOST-1.0 `LICENSE`/`NOTICE.txt` under `third-party/` | ADR-0058: the C++ library needs a C++/Python/TBB build; the crate is pre-1.0, needs Rust 1.96 (workspace: 1.95) and 14 more crates. USD is built in-house instead (`fmt_usd`: USDA text and USDZ through the existing `zip`; binary USDC read and written in-house since ADR-0075, with `lz4_flex` for the LZ4 blocks; OpenUSD's Crate sources were read for orientation only, no code taken, and pxr is used only by fixture scripts outside the repository). |

## Assets
The application icon (`assets/branding/bonewrite_icon.png` and its generated sizes) is project artwork supplied by the owner (2026-12-23), not third-party. No third-party assets are bundled yet. Test corpus policy: CC0 or self-made only; per-asset source + licence in `assets/LICENSES.md` (R-14).
