# ADR-0009: Product licensing

Status: **ACCEPTED** (owner directive, 2026-12-22: "MIT/Apache-2.0 core, MIT plugin-abi header").

Context: The plugin ABI must allow closed-source third-party plugins. All Option A dependencies are permissive (THIRD_PARTY.md).

Options considered: (A) MIT OR Apache-2.0 for everything; (B) GPL-3 app + MIT plugin header/SDK; (C) LGPL-3 core libraries + MIT header.

Decision: (A).
- All workspace crates: `license = "MIT OR Apache-2.0"` (workspace default).
- `bw_plugin_abi` and `crates/plugin-abi/include/bonewrite_plugin.h`: `MIT` (SPDX header in the C file), so plugins of any licence can include it.

Consequences: Dependencies must stay inside the THIRD_PARTY.md allow-list; anything else needs an ADR. Licence files (LICENSE-MIT, LICENSE-APACHE) are added with the owner-created repository.
