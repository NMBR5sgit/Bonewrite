# ADR-0052: In-app help

Status: ACCEPTED (2026-12-24). The owner asked for help inside the Studio. No new crates.

## Context

- The documentation is in `docs/*.md`. A user of the Studio has to leave it to read them, and the packages do not always put the files where the user can find them.
- Keyboard shortcuts were handled in `Studio::shortcuts` and listed by hand in the menus and in the user guide, so the lists could drift from what the code does.
- A first-time user needs a short introduction at the first start.

## Decision

- **Bundled documents.** `GETTING_STARTED.md`, `USER_GUIDE.md`, `CLI_REFERENCE.md` and `MCP.md` are embedded with `include_str!`. Help works offline and always matches the build. `THIRD_PARTY.md` is embedded the same way for the About window.
- **In-house Markdown subset, no new crate.** `help/markdown.rs` parses text into blocks with a pure function and draws them with egui. It covers headings, paragraphs, nested lists, fenced code, inline code, bold, italic, links, pipe tables, block quotes and rules. Anything else is shown as plain text and is never dropped. We wrote it because the documents use few constructs, a Markdown crate (and its dependencies) would add supply-chain surface and licence review for the sake of a small feature, and a pure parser is easy to test.
- **Topics and search.** Each `#`, `##` and `###` heading is a topic. Search is a case-insensitive substring match on headings and text. Relative links to bundled documents navigate inside the window. External links open in the browser. Other links are text.
- **One shortcut table.** `shortcuts.rs` holds `SHORTCUTS`: action, keys, description, context. The key dispatch and the Keyboard shortcuts window both read it, so they cannot disagree. Mouse operations are display-only rows. Menu hints come from the table. Ctrl is shown as Cmd on macOS.
- **Context help in `TabSpec`.** Each panel names its user-guide heading in `TabSpec.help`. F1 opens the topic of the panel under the pointer, else the panel with the focus, else "3. The Studio window". Each panel has a `?` button. A test checks that every heading exists.
- **First run.** The setting `show_getting_started` (default true) is saved in `settings.json`. The Studio opens Getting started when settings are enabled and it is on. The help window has a "Show at startup" checkbox. Tests that build a `Studio` without a settings file never see the window.
- **Accessibility.** Every new control has an AccessKit label. F1 opens the help and Esc closes the top help window.

## Consequences

- Updating a document updates the help at the next build. A test fails if a panel's heading or a link between bundled documents breaks.
- Adding a shortcut is one row in `SHORTCUTS`. The window and the menu hint follow.
- `Ctrl+Shift+Z` is now checked before `Ctrl+Z`. egui ignores extra Shift when matching a consumed shortcut, so the old order could undo instead of redo. The guide always said redo.
- The binary grows by the size of the documents (about 150 KB).
- The Markdown subset is small. A document that needs images or HTML shows them as text until the renderer is extended.