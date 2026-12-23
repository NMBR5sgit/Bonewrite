# ADR-0014: Scripting tiers; Lua behind a cargo feature

Status: ACCEPTED (2026-12-22). Implements the owner-approved stack decision (native C ABI plus a WASM tier, with mlua behind a feature gate).

## Decision
1. **Tier 1, native plugins**: C ABI v1 (ADR-0005, ADR-0010) loaded with libloading. Full speed, no sandbox. Capabilities are gated by manifest plus user approval (ADR-0011).
2. **Tier 2, WASM plugins and scripts**: wasmtime. Sandboxed by construction: no ambient filesystem or network, with host functions mirroring the RigHost table and the same capability gate. This is the default for untrusted third-party code and for automation scripts shipped inside projects.
3. **Tier 3, Lua**: mlua, compiled only with the cargo feature `lua` (off by default). It is intended for in-house automation and power users. Release builds do not enable it until a sandbox review (restricted stdlib: no `io`, `os`, `package`, `debug`; instruction-count limit; memory limit) is written up as its own ADR.

## Rationale
- A default build has no Lua C toolchain dependency (mlua vendors Lua via `cc`), which keeps the Windows MSVC and Linux builds simple.
- WASM gives determinism and isolation that the spec's "plugin cannot crash or compromise the host" goal needs. Lua is convenient, but its sandbox is opt-in and easy to get wrong.
- All tiers drive the same host scene API, so a script never gets a capability that a native plugin with the same approvals would not have.

## Consequences
- `mlua` is not in `THIRD_PARTY.md` until the `lua` feature is implemented. The crate version and its licence (MIT, plus Lua's MIT) are verified and recorded then.
- CI builds the workspace both with and without `--features lua` once the feature exists.
