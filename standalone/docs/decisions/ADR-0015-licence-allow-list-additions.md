# ADR-0015: Licence allow-list additions for the GUI dependency graph

Status: ACCEPTED (2026-12-22). Required by the THIRD_PARTY.md rule that "anything else needs an ADR".

## Context
Adding eframe 0.38.1 / egui-wgpu 0.38.1 / wgpu 30.0.2 / rfd 0.18.0 grew the Windows
dependency graph to 235 third-party packages (`cargo metadata --filter-platform
x86_64-pc-windows-msvc`). Every package has at least one allow-listed licence option,
except for these:

| Package | Licence expression | Why it is outside the list |
|---|---|---|
| epaint_default_fonts 0.38.1 | (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0 | Embeds Ubuntu-Light.ttf (Ubuntu Font Licence 1.0), Hack-Regular.ttf (MIT + Bitstream Vera licence), NotoEmoji-Regular.ttf (OFL-1.1), emoji-icon-font.ttf (MIT) and egui-icons.ttf |
| clipboard-win 5.5.0, error-code 3.4.0 | BSL-1.0 | Boost licence not listed (via eframe's clipboard support) |
| adler2 2.0.1 | 0BSD OR MIT OR Apache-2.0 | already OK through MIT; recorded for completeness |
| constant_time_eq 0.6.2 | CC0-1.0 OR MIT-0 OR Apache-2.0 | already OK; recorded for completeness |
| self_cell 1.3.0 | Apache-2.0 OR GPL-2.0-only | already OK through Apache-2.0. GPL is **not** elected |

## Decision
1. Add **BSL-1.0** to the allow-list. It is permissive, and it requires no notice for binary-only distribution.
2. Allow **OFL-1.1** and **Ubuntu-font-1.0** for **embedded, unmodified UI fonts only**. They are not allowed for code. The obligations we accept:
   - ship each font's copyright notice and licence text with every binary distribution (packaging, M8: a `THIRD_PARTY_NOTICES` file generated from the lock file, with `fonts/OFL.txt`, `fonts/UFL.txt` and `fonts/Hack-Regular.txt` from the crate copied verbatim);
   - never sell the fonts on their own;
   - never modify or rename them.

   Bonewrite uses them as egui ships them.
3. For OR expressions we always elect the permissive option (MIT / Apache-2.0); GPL options are never elected.

## Alternatives considered
- Turn off eframe's `default_fonts` feature and load system fonts. That needs per-OS font discovery, makes rendering differ across machines (worse for golden UI tests), and still requires a fallback font with some licence. Rejected for now.

## Consequences
- The future `cargo deny` configuration (P0-8) gets `BSL-1.0` in `allow`, plus a crate-scoped exception for `epaint_default_fonts` covering `OFL-1.1` and `Ubuntu-font-1.0`.
- Packaging (M8) must produce the notices file. A release checklist item is added then.
