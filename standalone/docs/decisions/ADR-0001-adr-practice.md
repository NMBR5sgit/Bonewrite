# ADR-0001: ADR practice

Status: ACCEPTED (process; spec §17.14, §19)

Context: The project spans many sessions and agents; decisions must stay coherent.

Decision: Short ADRs in `docs/decisions/ADR-NNNN-slug.md` with Context / Options / Decision / Consequences / Status. Status ∈ PROPOSED, ACCEPTED, SUPERSEDED-by-NNNN. Decisions reserved for the owner (stack, licence, naming, paid/hardware resources) remain PROPOSED until the owner approves. Conflicts between the spec and technical reality are recorded in `docs/issues/ISSUE-NNN-*.md` before any workaround is chosen. The spec file is the owner's contract and is never edited by the agent.

Consequences: Each milestone design note links the ADRs it relies on; superseding requires a new ADR rather than editing history.
