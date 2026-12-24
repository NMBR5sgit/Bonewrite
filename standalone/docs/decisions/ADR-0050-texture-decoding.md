# ADR-0050: Texture decoding and textured viewport materials

Status: ACCEPTED (2026-12-23). Touches `crates/render` (`bw_render`), `crates/app-ui` (wiring and the "Textures" toggle). New dependency: `image` 0.25.10 (MIT OR Apache-2.0), features `png` and `jpeg` only, `default-features = false`. It was already in `Cargo.lock` through eframe, so the lock file gains no new crate.

## Context
The viewport drew every material as a flat colour. Imported glTF, FBX, DAE and 3MF scenes carry encoded images (PNG/JPEG) and per-slot sampler, UV-set and KHR_texture_transform data in the IR, so scenes with textures looked wrong. Decoding image files from untrusted input must be bounded and must never panic or block the UI.

## Decision
- **Who decodes.** The renderer owns decoding, not the IR. `bw_render` stays IR-agnostic (it depends only on `bw_math`); `bw_app_ui::scene_materials` converts IR materials, images and submeshes into render-local types (`MaterialDesc`, `TextureBinding`, `SamplerDesc`, `UvTransform`, `MeshPart`, `ImageInput`).
- **Crate.** `image` 0.25.10, versions and licence checked against the registry. Only `png` and `jpeg` are enabled; other formats are reported as unsupported.
- **Bounds.** The header is probed first. More than 16384 px per side or more than 256 MP (decimal) is refused before pixels are allocated (decoder allocation limit 2 GiB). Images larger than the GPU's `max_texture_dimension_2d` are downscaled (triangle filter). The decoder runs under `catch_unwind`, so corrupt data gives an error, never a panic.
- **Failure.** The material falls back to its factor colour, and a warning (`Viewport::texture_warnings`, shown on the viewport and in the status line) names the image and the reason.
- **Threading and caching.** One worker thread decodes and builds mip chains. `TextureCache` is CPU-only (testable without a GPU), keyed by image index with a content fingerprint plus name. An unchanged image keeps its slot; a changed one is decoded again; results for replaced content are discarded; a shorter list drops slots. GPU upload (`Rgba8UnormSrgb`) happens on the render thread when a result arrives. The app syncs when `(epoch, history revision)` changes and repaints while decodes are pending.
- **Shading.** Base colour = factor x sRGB texture, on UV0 or UV1 (other sets fall back to UV0 with a note). The UV matrix is T*R*S. Samplers come from wrap and filter (unset = linear). Mips are CPU-generated (gamma-correct 2x2 box); non-mipmap min filters clamp LOD to 0. Alpha: Opaque ignores alpha, Mask discards below the cutoff, Blend is drawn after opaque, without depth writes. Emissive factor and texture are added after lighting. Normal, occlusion and metallic-roughness maps are not used (no PBR shading, nothing is faked).
- **Culling.** Back faces are culled only for single-sided materials that have a texture or a non-Opaque alpha mode; plain colour materials stay two-sided as before. Mirrored models (negative determinant) cull front faces to compensate.
- **Toggle.** "Textures" (default on) is `Settings::show_textures`, saved in `settings.json`, with a View-menu and a Settings-window checkbox. Off keeps material colours but samples no textures.
- **Selection tint** moved into the shader (`highlight`), equal to the old CPU mix toward orange. Paint mode draws one white untextured mesh, so the heatmap still carries the colour.

## Consequences
- Vertices grow from 40 to 56 bytes (UV0, UV1).
- Meshes draw one call per material run. Submeshes that do not tile the index buffer fall back to one whole-mesh run with the first submesh's material (the old look).
- Limitations: Blend parts are not depth-sorted; mips are always generated for decoded images; UV sets above 1 use UV0; only PNG and JPEG decode (no KTX, WebP, DDS or embedded EXR); no normal, occlusion or metallic-roughness maps; the Textures toggle is global, not per material.
- Importers must set `double_sided` truthfully, because single-sided textured materials are now back-face culled.
