# ISSUE-001: Spec uses U3RS naming; owner directs "Bonewrite"

Spec locations: title ("Universal 3D Rigging Studio"), §9.7 (`U3dProgressFn`), §9.12 (`u3rs-studio`), §10.1 (`.urs`, "working extension; verify naming conflicts").
Conflict: owner instruction — do not use the U3RS moniker; project = Bonewrite.
Proposed resolution: ADR-0003 mapping (`bonewrite-studio`, `bonewrite`, `.bonewrite`, `RigProgressFn`). ABI semantics unchanged; only names differ. Owner may update the spec at their discretion (the agent does not edit it).
Status: resolved — owner accepted ADR-0003 (2026-12-22).

Follow-up resolved (2026-12-22): the owner confirmed "use Bonewrite for the project name". The `bonewrite` / `bonewrite-studio` / `.bonewrite` names stand. History of the follow-up: a later directive named the binaries `u3rs-studio` and the extension `.urs`. That conflicts with the standing "do not use the U3RS moniker" rule and with the accepted ADR-0003, so the build keeps `bonewrite` / `bonewrite-studio` / `.bonewrite`. All names live in one place, `bw_core::naming`, so switching is a one-line change if the owner decides otherwise.
