# ADR-0049: Textures and typed animation clips (IR 1.4, plugin ABI v2)

Status: ACCEPTED (2026-12-23). Changes `bw_ir` (schema 1.4), `bw_project` (migration), `bw_plugin_abi` and `bw_plugin_host` (ABI v2), `bw_skinning` (continuous influence limit), `bw_rig_engine` (clip evaluation and baking), `fmt_gltf` and the other format adapters, the CLI and the MCP server. No new third-party component here; image decoding for the viewport is in ADR-0050.

## Context
- Up to IR 1.3, materials were flat colour factors and animation was opaque extension data. Textured models such as Nora came back from a rig untextured, and no clip could be written.
- Plugin ABI v1 has no image, texture or animation functions. So the host had to report every texture and clip as dropped, even for formats that carry them.
- Auto weights cut a hard top-K limit, which made weights jump across edges (visible creases on Nora: 3,505 edges jumped by more than 0.2).

## Decision
### IR 1.4
- **Media.** `IrScene.images` holds images: encoded bytes plus a mime type, or a uri with no pixels (never guessed). Materials get PBR texture slots (base colour, metallic-roughness, normal, occlusion, emissive). Each slot is an `IrTextureRef`: an image index, a UV set, a sampler (wrap and filter) and an optional UV transform. Materials also get alpha mode and cutoff, a double-sided flag, and extras. `validate` checks every index.
- **Animation.** `IrScene.animations` holds `IrAnimationClip { name, channels }`. Each `IrAnimChannel` has a target (`Bone { skeleton, bone_id }`, `Node`, or `Morph { mesh }`), a path (`Translation`, `Rotation` with xyzw quaternions, `Scale`, or `Weights`), an interpolation (`Step`, `Linear`, `CubicSpline`), `times` and `values`.
  - Values are **absolute local** transforms in canonical space, the same space as `rest_local`.
  - `IrAnimChannel::problem()` is the single consistency rule. Keys must be present, finite and strictly increasing in time. Weights apply only to Morph targets. `values.len()` must equal keys × groups × width, where groups is 3 for cubic spline and 1 otherwise.
- Projects saved with 1.3 or earlier migrate on load. Material extras become native. A 1.3 build opening a 1.4 file reads it as a newer minor version and reports the fields it does not know, as it does for any newer minor (spec §10.2). It does not drop them silently.

### Plugin ABI v2
- `RIG_API_VERSION = 2` and the minimum is 1. The host stamps the plugin's declared version and exposes 12 extra functions to v2 plugins: images, textures, material slots, clips and channels (`ChannelInfo`, `add_animation`, `anim_channel`, …).
- For v1 plugins the host keeps reporting unexposed data as Dropped (`report_unexposed_for`). A **v2 exporter must self-report** its own media and animation losses; the host does not double-report them.
- The SDK templates stay v1 on purpose, as the smallest working plugin. Formats move to v2 one by one:
  - glTF: textures and animation.
  - OBJ, PLY, 3MF, DAE: textures.
  - FBX: textures and animation.
  - BVH: typed clips.
  - STL stays v1.
- The plugin-abi skill recorded the version in spec §9.7. At first the spec was not edited (project rule), so the skill and this ADR recorded v2. On 2026-12-23 the owner asked for the spec to be updated: §9.6 now shows `api_version = "2"`, and §9.7 shows `RIG_API_VERSION 2` and `RIG_API_VERSION_MIN 1` and lists the 12 appended functions.

### glTF animation mapping
- **Import.** Each glTF animation becomes one clip. Channels are grouped per node in first-appearance order, so round trips are idempotent.
  - A joint or node TRS is exact when its glTF parent equals its IR parent.
  - Otherwise it is baked as `pre · local(t)` to LINEAR TRS at the union of key times (`GLTF_ANIMATION_BAKED`, plus `_SHEAR` / `_ANCESTOR` where relevant).
  - Morph weights target the mesh.
  - Quaternions are renormalised only when |len − 1| > 1e-6, so input is otherwise bit-exact.
  - Clip extras and extensions are kept in the bag as `gltf:animation:{clip}:extras|extensions`.
  - Invalid, duplicate, shared-morph, rejected, ignored (skinned mesh node) and skipped-target channels are each reported with their own code.
- **Export.** One animation per clip and one sampler per channel. Input accessors are shared between channels with identical times. A node that had a `matrix` and is TRS-animated is rewritten as TRS (`GLTF_ANIMATED_MATRIX`). Channels with no writable target are reported (`GLTF_ANIMATION_CHANNEL_DROPPED`, `GLTF_ANIMATION_EMPTY`).

### Continuous influence limit
`ops::limit_continuous`, used by auto weights, keeps the top K influences, subtracts the (K+1)th weight from each and renormalises. A vertex at the cut therefore changes continuously as influences swap rank. Locked lists, and lists where every weight ties, fall back to the hard limit. The Studio Limit operation keeps the hard limit, because users expect it to be exact. On Nora, edges with a weight jump over 0.2 fell from 3,505 to 23.

### Clips from procedural motions
- `bw_rig_engine::bake_motion` samples a `TestMotion` with constraints applied, at `fps` (1–240), over whole loops (1–100). The last key lands on the loop end, so playback loops seamlessly.
  - Only paths that move are keyed. Rotation sign is kept continuous between keys.
  - Rig attributes driven by the motion are baked into the bone keys (noted).
  - The bake is limited to 100,000 keys per channel and is deterministic.
- `animate_scene` chooses a motion automatically when none is given. It tries walk, tail_sway, wing_flap, wheel_spin, hinge_sweep, then idle, by bone role; hinge_sweep was added after Johnny5, a rigid-parts robot, matched none of the others. It replaces a clip with the same name, and it is all-or-nothing.
- `sample_clip` evaluates a clip into bone locals, node locals and morph weights. Channels that are invalid or aimed at a missing target are skipped and counted, never guessed.
- The CLI gets `--animate auto|<list>`, `--fps` and `--loops` (exit 10 on failure). The MCP server gets `animate_model`. Both share `animate_scene`, so they behave the same.

## Consequences
- Textured, rigged and animated models round-trip through glTF without loss. Other formats report exactly what they cannot keep.
- Round-trip goldens were re-blessed. v1 exporters now report `EXPORT_MATERIAL_EXTRAS_DROPPED`, because material extras are native data.
- Third-party plugins built against v1 keep loading unchanged.
