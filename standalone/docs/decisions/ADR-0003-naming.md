# ADR-0003: Product, binary, and file naming

Status: ACCEPTED (owner, 2026-12-22)

Context: The spec uses the working title "Universal 3D Rigging Studio", the CLI `u3rs-studio`, the project extension `.urs` ("working extension; verify naming conflicts"), and `U3dProgressFn`. The owner directed that the U3RS moniker is not used; the project is **Bonewrite** (extension ADR-0002 precedent). See ISSUE-001.

Decision (accepted; reconfirmed by the owner 2026-12-22: "use Bonewrite for the project name"):
- Product: Bonewrite. GUI binary `bonewrite-studio`, headless CLI `bonewrite` (`bonewrite --headless --import … --export …`, same flags as spec §9.12).
- Native project extension: `.bonewrite` (unambiguous; `.urs` dropped with the moniker). Autosave: `.bonewrite.autosave`.
- Plugin bundles keep the spec's `*.rigplugin` and the `Rig*` / `rig_*` ABI identifiers (not U3RS-branded). `U3dProgressFn` → `RigProgressFn`.
- Crate prefix `bw_`.

Consequences: Documentation and CLI help use these names; the spec's names are mapped in ISSUE-001.
