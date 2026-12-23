# ISSUE-004: Collada (DAE) is Tier 1 in §8.1 but not in the §5.3 MVP list

§8.1 marks DAE as Tier 1 ("ship in MVP"); §5.3 "MVP must include" lists GLB/glTF, FBX, OBJ, STL only. No maintained pure-Rust Collada reader/writer with skin support has been verified (2026-12-22).
Options: (a) follow §5.3 — DAE after MVP (v1.0) via an Assimp-backed legacy plugin once the russimp licence question (R-12) is resolved; (b) in-house DAE adapter in M4 (adds scope to the critical path).
Recommendation: (a).
Status: resolved — owner chose (a): Collada after MVP, v1.0 (2026-12-22).
