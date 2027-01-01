//! In-app help (ADR-0052): the bundled documents as searchable topics, the
//! help window, the Keyboard shortcuts window, About, context help (F1 and
//! the `?` buttons) and Getting started on first run.
//!
//! The documents are embedded with `include_str!`, so help works offline and
//! always matches the build. [`markdown`] parses and draws them; this file
//! turns the parsed documents into topics ([`Doc`], [`Topic`]), searches
//! them and holds the windows.

pub mod markdown;

use crate::settings::Settings;
use crate::shortcuts::{self, Action, CONTEXTS, SHORTCUTS};
use crate::studio::{Studio, Tab};
use eframe::egui;
use markdown::{Block, LinkTarget};
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A bundled document: its file name (as links name it) and its text.
pub struct DocSource {
    pub file: &'static str,
    pub text: &'static str,
}

/// The bundled documents, in the order of the topic list.
pub const SOURCES: [DocSource; 4] = [
    DocSource { file: "GETTING_STARTED.md", text: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/GETTING_STARTED.md")) },
    DocSource { file: "USER_GUIDE.md", text: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/USER_GUIDE.md")) },
    DocSource { file: "CLI_REFERENCE.md", text: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/CLI_REFERENCE.md")) },
    DocSource { file: "MCP.md", text: include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/MCP.md")) },
];

/// Index of each document in [`SOURCES`].
pub const DOC_GETTING_STARTED: usize = 0;
pub const DOC_USER_GUIDE: usize = 1;

/// The licences of the third-party components, shown in About.
pub const THIRD_PARTY: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../THIRD_PARTY.md"));

/// The user-guide section F1 opens when no panel is under the pointer or
/// has the focus.
pub const FALLBACK_HEADING: &str = "3. The Studio window";

pub const HOMEPAGE: &str = "https://bonewrite.com/";
pub const REPOSITORY: &str = "https://github.com/NMBR5sgit/Bonewrite";
pub const LICENCE: &str = "MIT OR Apache-2.0";
pub const DESCRIPTION: &str = "Standalone desktop studio for rigging 3D models: import, rig, bind and paint skin weights, pose and animate, export.";

// ------------------------------------------------------------------ topics

/// A heading (levels 1 to 3) of a document and the text under it.
#[derive(Debug, Clone)]
pub struct Topic {
    pub level: u8,
    pub title: String,
    /// The GitHub-style anchor of the heading.
    pub anchor: String,
    /// Blocks shown for the topic: its heading and everything up to the
    /// next heading of the same or a higher level (sub-sections included).
    pub section: Range<usize>,
    /// Blocks under the heading up to the next heading of any level; the
    /// text the search looks at.
    pub own: Range<usize>,
    /// The searchable lines of `own`, and the same in lower case.
    pub lines: Vec<String>,
    pub lower: Vec<String>,
}

/// A parsed document.
#[derive(Debug, Clone)]
pub struct Doc {
    pub file: &'static str,
    /// The `#` heading, or the file name.
    pub title: String,
    pub blocks: Vec<Block>,
    pub topics: Vec<Topic>,
    /// Every heading's anchor (also levels 4 and more) and the topic it
    /// lives in.
    pub anchors: Vec<(String, usize)>,
}

impl Doc {
    /// Parse `text` and list its topics. Never fails: text without headings
    /// is one topic named after the file, and text before the first heading
    /// gets a topic of its own.
    pub fn build(file: &'static str, text: &str) -> Doc {
        let blocks = markdown::parse(text);
        let heads: Vec<(usize, u8, String)> = blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b {
                Block::Heading { level, text } => Some((i, *level, markdown::plain_text(text))),
                _ => None,
            })
            .collect();
        let mut topics = Vec::new();
        let mut anchors = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mk = |level: u8, title: String, anchor: String, section: Range<usize>, own: Range<usize>| {
            let lines = markdown::block_lines(&blocks[own.clone()]);
            let lower = lines.iter().map(|l| l.to_lowercase()).collect();
            Topic { level, title, anchor, section, own, lines, lower }
        };
        if heads.first().is_none_or(|h| h.0 > 0) {
            let end = heads.first().map_or(blocks.len(), |h| h.0);
            topics.push(mk(1, file.to_string(), slug_of(file), 0..end, 0..end));
        }
        for (n, (idx, level, title)) in heads.iter().enumerate() {
            let mut anchor = markdown::slug(title);
            let count = seen.entry(anchor.clone()).or_insert(0);
            if *count > 0 {
                anchor = format!("{anchor}-{count}");
            }
            *count += 1;
            let next_any = heads.get(n + 1).map_or(blocks.len(), |h| h.0);
            if *level <= 3 {
                let level_end = heads[n + 1..].iter().find(|h| h.1 <= *level || *level == 1).map_or(blocks.len(), |h| h.0);
                anchors.push((anchor.clone(), topics.len()));
                topics.push(mk(*level, title.clone(), anchor, *idx..level_end, idx + 1..next_any));
            } else {
                anchors.push((anchor, topics.len().saturating_sub(1)));
            }
        }
        let title = topics.iter().find(|t| t.level == 1).map_or_else(|| file.to_string(), |t| t.title.clone());
        Doc { file, title, blocks, topics, anchors }
    }

    /// The topic holding the heading whose anchor is `anchor`.
    pub fn topic_for_anchor(&self, anchor: &str) -> Option<usize> {
        let a = anchor.to_lowercase();
        self.anchors.iter().find(|(x, _)| *x == a).map(|(_, t)| *t)
    }

    /// The topic whose heading text is exactly `heading`.
    pub fn topic_for_heading(&self, heading: &str) -> Option<usize> {
        self.topics.iter().position(|t| t.title == heading)
    }
}

fn slug_of(file: &str) -> String {
    markdown::slug(file)
}

/// The bundled documents, parsed once.
pub fn docs() -> &'static [Doc] {
    static DOCS: OnceLock<Vec<Doc>> = OnceLock::new();
    DOCS.get_or_init(|| SOURCES.iter().map(|s| Doc::build(s.file, s.text)).collect())
}

/// `THIRD_PARTY.md`, parsed once.
pub fn third_party() -> &'static [Block] {
    static BLOCKS: OnceLock<Vec<Block>> = OnceLock::new();
    BLOCKS.get_or_init(|| markdown::parse(THIRD_PARTY))
}

/// Index of the bundled document called `file` (any directory part and
/// letter case ignored).
pub fn doc_index(file: &str) -> Option<usize> {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    docs().iter().position(|d| d.file.eq_ignore_ascii_case(name))
}

/// `(document, topic)` of a heading of a bundled document.
pub fn find_heading(doc: usize, heading: &str) -> Option<(usize, usize)> {
    docs().get(doc)?.topic_for_heading(heading).map(|t| (doc, t))
}

/// Where a link inside document `from` leads, if it leads to a bundled
/// document (and, when it names a heading, that heading exists).
pub fn resolve(from: usize, target: &LinkTarget) -> Option<(usize, usize)> {
    match target {
        LinkTarget::Anchor(a) => docs().get(from)?.topic_for_anchor(a).map(|t| (from, t)),
        LinkTarget::Doc { file, anchor } => {
            let d = doc_index(file)?;
            match anchor {
                Some(a) => docs()[d].topic_for_anchor(a).map(|t| (d, t)),
                None => Some((d, 0)),
            }
        }
        LinkTarget::External(_) | LinkTarget::Plain => None,
    }
}

/// The topic F1 and the `?` button of `tab` open.
pub fn topic_for_tab(tab: Tab) -> (usize, usize) {
    let heading = tab.spec().map_or(FALLBACK_HEADING, |s| s.help);
    find_heading(DOC_USER_GUIDE, heading).or_else(|| find_heading(DOC_USER_GUIDE, FALLBACK_HEADING)).unwrap_or((DOC_USER_GUIDE, 0))
}

// ------------------------------------------------------------------ search

/// A topic that matches a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub doc: usize,
    pub topic: usize,
    /// The first body line containing the text; empty when only the heading
    /// matches.
    pub snippet: String,
}

/// Topics whose heading or text contains `query` (case-insensitive).
pub fn search(docs: &[Doc], query: &str) -> Vec<Hit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (d, doc) in docs.iter().enumerate() {
        for (t, topic) in doc.topics.iter().enumerate() {
            let line = topic.lower.iter().position(|l| l.contains(&q));
            if line.is_some() || topic.title.to_lowercase().contains(&q) {
                let snippet = line.map(|n| snippet(&topic.lines[n], &q)).unwrap_or_default();
                hits.push(Hit { doc: d, topic: t, snippet });
            }
        }
    }
    hits
}

/// About a line's worth of `line` around the first match of `q_lower`.
fn snippet(line: &str, q_lower: &str) -> String {
    const BEFORE: usize = 30;
    const LEN: usize = 110;
    let chars: Vec<char> = line.chars().collect();
    let lower = line.to_lowercase();
    let at = if lower.chars().count() == chars.len() { lower.find(q_lower).map_or(0, |b| lower[..b].chars().count()) } else { 0 };
    let from = at.saturating_sub(BEFORE);
    let to = (from + LEN).min(chars.len());
    let body: String = chars[from..to].iter().collect();
    format!("{}{}{}", if from > 0 { "\u{2026}" } else { "" }, body, if to < chars.len() { "\u{2026}" } else { "" })
}

// ------------------------------------------------------------- shortcuts

/// The rows of the Keyboard shortcuts window for one group: rows with the
/// same description are one line with their keys joined by `/`.
pub fn shortcut_rows(context: &str, is_mac: bool) -> Vec<(String, &'static str)> {
    let mut rows: Vec<(String, &'static str)> = Vec::new();
    for s in SHORTCUTS.iter().filter(|s| s.context == context) {
        let keys = s.keys_text(is_mac);
        match rows.iter_mut().find(|(_, d)| *d == s.description) {
            Some((k, _)) => {
                k.push_str(" / ");
                k.push_str(&keys);
            }
            None => rows.push((keys, s.description)),
        }
    }
    rows
}

// ------------------------------------------------------------------- state

/// What the help windows remember between frames.
#[derive(Debug, Default)]
pub struct HelpUi {
    /// The help window is open.
    pub open: bool,
    /// The topic shown: document and topic index.
    pub doc: usize,
    pub topic: usize,
    pub query: String,
    /// Topics visited before the current one (the Back button).
    pub back: Vec<(usize, usize)>,
    pub show_shortcuts: bool,
    pub show_about: bool,
    /// Screen rectangles of the open help windows, from the last frame.
    rects: Vec<egui::Rect>,
}

impl HelpUi {
    /// Open the help window at `topic` of `doc` (out-of-range values show
    /// the first topic) and clear the search.
    pub fn open_at(&mut self, doc: usize, topic: usize) {
        let docs = docs();
        let doc = if doc < docs.len() { doc } else { 0 };
        let topic = if topic < docs[doc].topics.len() { topic } else { 0 };
        if self.open && (self.doc, self.topic) != (doc, topic) {
            self.push_back();
        }
        self.open = true;
        self.doc = doc;
        self.topic = topic;
        self.query.clear();
    }

    fn push_back(&mut self) {
        if self.back.len() >= 50 {
            self.back.remove(0);
        }
        self.back.push((self.doc, self.topic));
    }

    /// Show the topic of `tab` in the user guide.
    pub fn open_for_tab(&mut self, tab: Tab) {
        let (d, t) = topic_for_tab(tab);
        self.open_at(d, t);
    }

    /// The document and topic being shown, clamped into range.
    fn current(&self) -> (usize, usize) {
        let docs = docs();
        let d = self.doc.min(docs.len() - 1);
        (d, self.topic.min(docs[d].topics.len().saturating_sub(1)))
    }

    /// Screen rectangles of the open help windows.
    pub fn rects(&self) -> &[egui::Rect] {
        &self.rects
    }

    /// Is `pos` inside one of the help windows?
    pub fn contains(&self, pos: egui::Pos2) -> bool {
        self.rects.iter().any(|r| r.contains(pos))
    }
}

/// The documentation folder next to the program, when the package has one
/// (`docs` beside the executable on Windows, `/usr/share/bonewrite/docs`
/// on Linux).
pub fn docs_folder() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        // Windows packages: <install dir>\docs. Linux packages (.deb, Arch,
        // AppImage): the programs are in /usr/lib/bonewrite and the docs in
        // /usr/share/doc/bonewrite/docs (scripts/package_linux.sh).
        [dir.join("docs"), dir.join("../../share/doc/bonewrite/docs")].into_iter().find(|p| p.join("USER_GUIDE.md").is_file())
    })
    .clone()
}

fn accessible_name(r: &egui::Response, role: egui::Role, text: &str) {
    r.widget_info(|| egui::WidgetInfo::labeled(role, true, text));
}

// ----------------------------------------------------------------- Studio

impl Studio {
    /// The menu entry and the Getting started window at first run.
    pub fn open_help(&mut self) {
        self.help.open_at(DOC_USER_GUIDE, 0);
    }

    pub fn open_getting_started(&mut self) {
        self.help.open_at(DOC_GETTING_STARTED, 0);
    }

    pub fn open_help_for_tab(&mut self, tab: Tab) {
        self.help.open_for_tab(tab);
    }

    /// The panel the pointer is over, else the panel with the focus.
    pub fn context_tab(&self, ctx: &egui::Context) -> Option<Tab> {
        let hovered = ctx.input(|i| i.pointer.hover_pos()).filter(|p| !self.help.contains(*p)).and_then(|pos| {
            let mut found: Vec<(bool, Tab)> = self
                .dock
                .iter_leaves()
                .filter(|(_, leaf)| leaf.rect.contains(pos))
                .filter_map(|(path, leaf)| leaf.tabs().get(leaf.active.0).map(|t| (path.surface.is_main(), *t)))
                .collect();
            // A floating panel is drawn over the main surface.
            found.sort_by_key(|(main, _)| *main);
            found.first().map(|(_, t)| *t)
        });
        hovered.or_else(|| {
            let leaf = self.dock.leaf(self.dock.focused_leaf()?).ok()?;
            leaf.tabs().get(leaf.active.0).copied()
        })
    }

    /// F1: help for the panel under the pointer or with the focus, else for
    /// the Studio window. Pressed over the help window it changes nothing.
    pub fn help_for_context(&mut self, ctx: &egui::Context) {
        if self.help.open && ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| self.help.contains(p)) {
            return;
        }
        match self.context_tab(ctx) {
            Some(tab) => self.help.open_for_tab(tab),
            None => {
                let (d, t) = find_heading(DOC_USER_GUIDE, FALLBACK_HEADING).unwrap_or((DOC_USER_GUIDE, 0));
                self.help.open_at(d, t);
            }
        }
    }

    /// The small `?` button of a panel: opens that panel's help topic.
    pub fn help_button(&mut self, ui: &mut egui::Ui, tab: Tab) {
        let name = format!("Help for the {} panel", tab.title());
        let r = ui.add(egui::Button::new("?").small());
        accessible_name(&r, egui::Role::Button, &name);
        if r.on_hover_text(format!("{name} (F1)")).clicked() {
            self.open_help_for_tab(tab);
        }
    }

    /// The Help menu.
    pub(crate) fn help_menu(&mut self, ui: &mut egui::Ui) {
        let mac = ui.ctx().os().is_mac();
        ui.menu_button("Help", |ui| {
            if ui.add(egui::Button::new("Bonewrite Help").shortcut_text(shortcuts::hint(Action::Help, mac))).clicked() {
                ui.close();
                self.open_help();
            }
            if ui.button("Getting started").clicked() {
                ui.close();
                self.open_getting_started();
            }
            if ui.button("Keyboard shortcuts").clicked() {
                ui.close();
                self.help.show_shortcuts = true;
            }
            if let Some(dir) = docs_folder()
                && ui.button("Open documentation folder").on_hover_text(dir.display().to_string()).clicked()
            {
                ui.close();
                if let Err(e) = bw_platform::open_folder(&dir) {
                    self.status = format!("Could not open {}: {e}", dir.display());
                }
            }
            if ui.button("About Bonewrite").clicked() {
                ui.close();
                self.help.show_about = true;
            }
        });
    }

    /// The help, Keyboard shortcuts and About windows. Runs before the
    /// Settings window so that `Esc` closes only one thing at a time.
    pub fn help_windows(&mut self, ctx: &egui::Context) {
        self.help.rects.clear();
        let any = self.help.open || self.help.show_shortcuts || self.help.show_about;
        if any && !self.show_settings && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            // The newest window first.
            if self.help.show_about {
                self.help.show_about = false;
            } else if self.help.show_shortcuts {
                self.help.show_shortcuts = false;
            } else {
                self.help.open = false;
            }
        }
        self.help_window(ctx);
        self.shortcuts_window(ctx);
        self.about_window(ctx);
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        if !self.help.open {
            return;
        }
        let docs = docs();
        let (cur_doc, cur_topic) = self.help.current();
        let mut open = true;
        let mut goto: Option<(usize, usize)> = None;
        let mut go_back = false;
        let mut startup = self.settings.show_getting_started;
        let mut close = false;
        let mut show_shortcuts = false;
        let mut show_about = false;
        let shown = egui::Window::new("Bonewrite Help").open(&mut open).resizable(true).collapsible(false).default_size([900.0, 620.0]).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let back = ui.add_enabled(!self.help.back.is_empty(), egui::Button::new("Back"));
                accessible_name(&back, egui::Role::Button, "Back to the previous topic");
                go_back = back.clicked();
                let search = ui.add(egui::TextEdit::singleline(&mut self.help.query).hint_text("Search help").desired_width(300.0));
                accessible_name(&search, egui::Role::TextInput, "Search help");
                if !self.help.query.is_empty() {
                    let clear = ui.button("Clear");
                    accessible_name(&clear, egui::Role::Button, "Clear the search");
                    if clear.clicked() {
                        self.help.query.clear();
                    }
                }
            });
            ui.separator();
            let body_height = (ui.available_height() - 64.0).max(120.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    egui::ScrollArea::vertical().id_salt("help-topics").max_height(body_height).auto_shrink([false, false]).show(ui, |ui| {
                        topic_list(ui, docs, &self.help.query, (cur_doc, cur_topic), &mut goto);
                    });
                });
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical().id_salt(("help-content", cur_doc, cur_topic)).max_height(body_height).auto_shrink([false, false]).show(ui, |ui| {
                        let doc = &docs[cur_doc];
                        let topic = &doc.topics[cur_topic];
                        ui.label(egui::RichText::new(&doc.title).weak());
                        let can = |t: &LinkTarget| resolve(cur_doc, t).is_some();
                        if let Some(t) = markdown::show(ui, &doc.blocks[topic.section.clone()], &can)
                            && let Some(dest) = resolve(cur_doc, &t)
                        {
                            goto = Some(dest);
                        }
                    });
                });
            });
            ui.separator();
            ui.horizontal(|ui| {
                let r = ui.checkbox(&mut startup, "Show at startup").on_hover_text("Open Getting started when the Studio starts");
                accessible_name(&r, egui::Role::CheckBox, "Show at startup");
                if ui.button("Keyboard shortcuts").clicked() {
                    show_shortcuts = true;
                }
                if ui.button("About Bonewrite").clicked() {
                    show_about = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").on_hover_text("Esc").clicked() {
                        close = true;
                    }
                });
            });
        });
        if let Some(r) = shown {
            self.help.rects.push(r.response.rect);
        }
        if !open || close {
            self.help.open = false;
        }
        if go_back && let Some((d, t)) = self.help.back.pop() {
            self.help.doc = d;
            self.help.topic = t;
        }
        if let Some((d, t)) = goto {
            self.help.open_at(d, t);
        }
        if show_shortcuts {
            self.help.show_shortcuts = true;
        }
        if show_about {
            self.help.show_about = true;
        }
        if startup != self.settings.show_getting_started {
            self.set_settings(Settings { show_getting_started: startup, ..self.settings.clone() });
        }
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.help.show_shortcuts {
            return;
        }
        let mac = ctx.os().is_mac();
        let mut open = true;
        let mut close = false;
        let shown = egui::Window::new("Keyboard shortcuts").open(&mut open).resizable(true).collapsible(false).default_size([640.0, 560.0]).show(ctx, |ui| {
            ui.label(if mac { "Cmd is the Command key." } else { "Ctrl is the Control key." });
            let height = (ui.available_height() - 64.0).max(120.0);
            egui::ScrollArea::vertical().id_salt("shortcut-rows").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                for context in CONTEXTS {
                    let rows = shortcut_rows(context, mac);
                    if rows.is_empty() {
                        continue;
                    }
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(context).strong().size(16.0));
                    egui::Grid::new(("shortcut-grid", context)).num_columns(2).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                        for (keys, description) in rows {
                            ui.label(egui::RichText::new(keys).monospace());
                            ui.label(description);
                            ui.end_row();
                        }
                    });
                }
            });
            ui.separator();
            if ui.button("Close").on_hover_text("Esc").clicked() {
                close = true;
            }
        });
        if let Some(r) = shown {
            self.help.rects.push(r.response.rect);
        }
        if !open || close {
            self.help.show_shortcuts = false;
        }
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.help.show_about {
            return;
        }
        let mut open = true;
        let mut close = false;
        let shown = egui::Window::new("About Bonewrite").open(&mut open).resizable(true).collapsible(false).default_size([700.0, 540.0]).show(ctx, |ui| {
            ui.label(egui::RichText::new(bw_core::naming::PRODUCT).heading());
            ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
            ui.label(DESCRIPTION);
            ui.label(format!("Licence: {LICENCE}"));
            ui.horizontal(|ui| {
                ui.label("Home page:");
                ui.hyperlink_to(HOMEPAGE, HOMEPAGE);
            });
            ui.horizontal(|ui| {
                ui.label("Source code:");
                ui.hyperlink_to(REPOSITORY, REPOSITORY);
            });
            ui.separator();
            ui.label(egui::RichText::new("Third-party components").strong());
            let height = (ui.available_height() - 64.0).max(120.0);
            egui::ScrollArea::both().id_salt("about-third-party").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                markdown::show(ui, third_party(), &|_| false);
            });
            ui.separator();
            if ui.button("Close").on_hover_text("Esc").clicked() {
                close = true;
            }
        });
        if let Some(r) = shown {
            self.help.rects.push(r.response.rect);
        }
        if !open || close {
            self.help.show_about = false;
        }
    }
}

/// The left column: all topics, or the matches of the search.
fn topic_list(ui: &mut egui::Ui, docs: &[Doc], query: &str, current: (usize, usize), goto: &mut Option<(usize, usize)>) {
    if query.trim().is_empty() {
        for (d, doc) in docs.iter().enumerate() {
            for (t, topic) in doc.topics.iter().enumerate() {
                let (indent, text) = match topic.level {
                    1 => (0.0, egui::RichText::new(&topic.title).strong()),
                    2 => (10.0, egui::RichText::new(&topic.title)),
                    _ => (24.0, egui::RichText::new(&topic.title).small()),
                };
                if topic.level == 1 && (d, t) != (0, 0) {
                    ui.add_space(8.0);
                }
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    if ui.selectable_label(current == (d, t), text).clicked() {
                        *goto = Some((d, t));
                    }
                });
            }
        }
        return;
    }
    let hits = search(docs, query);
    ui.label(if hits.is_empty() { "No topic matches".to_string() } else { format!("{} topic(s) match", hits.len()) });
    for hit in &hits {
        let doc = &docs[hit.doc];
        let topic = &doc.topics[hit.topic];
        let title = if topic.level == 1 { doc.title.clone() } else { format!("{}: {}", doc.title, topic.title) };
        if ui.selectable_label(current == (hit.doc, hit.topic), title).clicked() {
            *goto = Some((hit.doc, hit.topic));
        }
        if !hit.snippet.is_empty() {
            ui.label(egui::RichText::new(&hit.snippet).small().weak());
        }
    }
}
