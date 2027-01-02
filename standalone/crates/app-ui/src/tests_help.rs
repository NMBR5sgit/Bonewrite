//! In-app help (ADR-0052): the Markdown parser, the bundled documents as
//! topics (every heading reachable, every panel's topic and every internal
//! link valid), search, the single shortcut table, and the windows driven
//! through egui input and AccessKit like the other UI tests. Settings files
//! are injected temp files; the real user data dir is untouched.

use crate::help::markdown::{self, Block, Inline, LinkTarget, classify_link, flatten, parse, parse_inlines, plain_text, slug};
use crate::help::{self, DOC_USER_GUIDE, FALLBACK_HEADING, docs, resolve, search, shortcut_rows};
use crate::settings::{self, Settings};
use crate::shortcuts::{self, Action, CONTEXTS, Keys, SHORTCUTS, hint};
use crate::studio::{Studio, Tab, dock::TABS};
use crate::tests::{registry, run_ui};
use eframe::egui;
use std::path::{Path, PathBuf};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("bw_app_ui_help_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn key(k: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers }
}

fn labels(out: &egui::FullOutput) -> Vec<String> {
    out.platform_output.accesskit_update.as_ref().expect("accesskit").nodes.iter().filter_map(|(_, n)| n.label().or(n.value()).map(str::to_string)).collect()
}

fn focused_label(out: &egui::FullOutput) -> Option<String> {
    let u = out.platform_output.accesskit_update.as_ref()?;
    u.nodes.iter().find(|(id, _)| *id == u.focus).and_then(|(_, n)| n.label().map(str::to_string))
}

/// Screen centre of the accessible node called `label`.
fn centre_of(out: &egui::FullOutput, label: &str) -> egui::Pos2 {
    let u = out.platform_output.accesskit_update.as_ref().expect("accesskit");
    let (_, n) = u.nodes.iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("no node {label:?}"));
    let b = n.bounds().unwrap_or_else(|| panic!("{label:?} has no bounds"));
    egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32)
}

fn click(s: &mut Studio, ctx: &egui::Context, at: egui::Pos2) {
    let none = egui::Modifiers::NONE;
    run_ui(s, ctx, vec![egui::Event::PointerMoved(at)]);
    let b = egui::PointerButton::Primary;
    run_ui(s, ctx, vec![egui::Event::PointerButton { pos: at, button: b, pressed: true, modifiers: none }]);
    run_ui(s, ctx, vec![egui::Event::PointerButton { pos: at, button: b, pressed: false, modifiers: none }]);
}

fn ctx_with_accesskit() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    ctx
}

/// The heading of the topic the help window shows.
fn shown_topic(s: &Studio) -> String {
    let d = &docs()[s.help.doc];
    format!("{}: {}", d.file, d.topics[s.help.topic].title)
}

fn guide_topic(heading: &str) -> String {
    format!("USER_GUIDE.md: {heading}")
}

// ------------------------------------------------------------ the parser

fn text(s: &str) -> Inline {
    Inline::Text(s.to_string())
}

#[test]
fn headings_have_levels_and_drop_closing_hashes() {
    let b = parse("# One\n\n## Two ##\n### Three\n#### Four\n####### seven is text\n#nospace\n# C#");
    let level_and_text: Vec<(u8, String)> = b
        .iter()
        .filter_map(|b| match b {
            Block::Heading { level, text } => Some((*level, plain_text(text))),
            _ => None,
        })
        .collect();
    assert_eq!(level_and_text, vec![(1, "One".into()), (2, "Two".into()), (3, "Three".into()), (4, "Four".into()), (1, "C#".into())]);
    // `#nospace` and seven hashes are not headings: they stay as text.
    let paragraphs: Vec<String> = b.iter().filter_map(|b| if let Block::Paragraph(p) = b { Some(plain_text(p)) } else { None }).collect();
    assert_eq!(paragraphs, vec!["####### seven is text #nospace".to_string()]);
}

#[test]
fn paragraphs_join_soft_line_breaks_and_keep_hard_ones() {
    assert_eq!(parse("one\ntwo\n  three\n\nnext"), vec![Block::Paragraph(vec![text("one two three")]), Block::Paragraph(vec![text("next")])]);
    assert_eq!(parse("a  \nb"), vec![Block::Paragraph(vec![text("a"), Inline::Break, text("b")])]);
    assert_eq!(parse("a\\\nb"), vec![Block::Paragraph(vec![text("a"), Inline::Break, text("b")])]);
    assert!(parse("").is_empty());
    assert!(parse("\n\n   \n").is_empty());
    assert_eq!(parse("\u{feff}hello"), vec![Block::Paragraph(vec![text("hello")])]);
    assert_eq!(parse("crlf\r\nline"), vec![Block::Paragraph(vec![text("crlf line")])]);
}

#[test]
fn bullet_lists_nest_by_indent() {
    let b = parse("- one\n- two\n  - two a\n  - two b\n    - deep\n- three\n\n* star\n+ plus");
    let Block::List { ordered, items, .. } = &b[0] else { panic!("{b:?}") };
    assert!(!ordered);
    assert_eq!(items.len(), 5, "the marker character does not split a list");
    assert_eq!(items[0], vec![Block::Paragraph(vec![text("one")])]);
    let Block::List { items: inner, .. } = &items[1][1] else { panic!("{:?}", items[1]) };
    assert_eq!(inner.len(), 2);
    let Block::List { items: deep, .. } = &inner[1][1] else { panic!("{inner:?}") };
    assert_eq!(deep[0], vec![Block::Paragraph(vec![text("deep")])]);
    assert_eq!(items[1][0], Block::Paragraph(vec![text("two")]));
}

#[test]
fn numbered_lists_keep_their_start_and_hold_nested_bullets_and_code() {
    let b = parse("3. third\n4. fourth\n   - sub a\n   - sub b\n5. fifth\n\n   ```\n   code in item\n   ```\n");
    let Block::List { ordered, start, items } = &b[0] else { panic!("{b:?}") };
    assert!(*ordered);
    assert_eq!(*start, 3);
    assert_eq!(items.len(), 3);
    assert!(matches!(&items[1][1], Block::List { ordered: false, items, .. } if items.len() == 2));
    assert_eq!(items[2][1], Block::Code { lang: String::new(), text: "code in item".into() });
    // `1)` markers and a list directly after a paragraph.
    let c = parse("intro\n1) a\n2) b");
    assert_eq!(c.len(), 2);
    assert!(matches!(&c[1], Block::List { ordered: true, start: 1, items } if items.len() == 2));
    // A number other than 1 does not interrupt a paragraph.
    assert_eq!(parse("year\n2024. was good").len(), 1);
}

#[test]
fn list_items_continue_on_the_next_line_and_after_blank_lines() {
    let b = parse("- first line\n  second line\n- lazy\ncontinuation\n\n- after a blank\n");
    let Block::List { items, .. } = &b[0] else { panic!("{b:?}") };
    assert_eq!(items.len(), 3);
    assert_eq!(items[0], vec![Block::Paragraph(vec![text("first line second line")])]);
    assert_eq!(items[1], vec![Block::Paragraph(vec![text("lazy continuation")])]);
    // Different list kinds are different lists.
    let two = parse("- a\n1. b");
    assert_eq!(two.len(), 2);
}

#[test]
fn fenced_code_keeps_text_verbatim_with_language_and_unclosed_runs_to_the_end() {
    let b = parse("```rust\nlet x = 1;\n\n  # not a heading\n- not a list\n```\nafter");
    assert_eq!(b[0], Block::Code { lang: "rust".into(), text: "let x = 1;\n\n  # not a heading\n- not a list".into() });
    assert_eq!(b[1], Block::Paragraph(vec![text("after")]));
    let tilde = parse("~~~\na\n~~~");
    assert_eq!(tilde[0], Block::Code { lang: String::new(), text: "a".into() });
    let open = parse("```\nnever closed\nstill code");
    assert_eq!(open, vec![Block::Code { lang: String::new(), text: "never closed\nstill code".into() }]);
    // A longer fence is not closed by a shorter one.
    let long = parse("````\n```\n````");
    assert_eq!(long, vec![Block::Code { lang: String::new(), text: "```".into() }]);
    // Three backticks around code on one line are inline code.
    let inline = parse("```x``` and more");
    assert!(matches!(&inline[0], Block::Paragraph(p) if matches!(p[0], Inline::Code(_))), "{inline:?}");
}

#[test]
fn inline_markup_is_parsed_and_unmatched_markers_stay_text() {
    assert_eq!(parse_inlines("a `b` c"), vec![text("a "), Inline::Code("b".into()), text(" c")]);
    assert_eq!(parse_inlines("``a`b``"), vec![Inline::Code("a`b".into())]);
    assert_eq!(parse_inlines("`` a ``"), vec![Inline::Code("a".into())]);
    assert_eq!(parse_inlines("**bold** and __bold2__"), vec![Inline::Strong(vec![text("bold")]), text(" and "), Inline::Strong(vec![text("bold2")])]);
    assert_eq!(parse_inlines("*it* and _it2_"), vec![Inline::Emph(vec![text("it")]), text(" and "), Inline::Emph(vec![text("it2")])]);
    assert_eq!(parse_inlines("***both***"), vec![Inline::Strong(vec![Inline::Emph(vec![text("both")])])]);
    assert_eq!(parse_inlines("**a *b* c**"), vec![Inline::Strong(vec![text("a "), Inline::Emph(vec![text("b")]), text(" c")])]);
    // Unmatched or spaced markers are text; snake_case is not emphasis.
    assert_eq!(parse_inlines("a * b * c"), vec![text("a * b * c")]);
    assert_eq!(parse_inlines("**open"), vec![text("**open")]);
    assert_eq!(parse_inlines("`open"), vec![text("`open")]);
    assert_eq!(parse_inlines("snake_case_name"), vec![text("snake_case_name")]);
    assert_eq!(parse_inlines("2 * 3 * 4"), vec![text("2 * 3 * 4")]);
    // Markup inside code is not markup; escapes give literal characters.
    assert_eq!(parse_inlines("`**x**`"), vec![Inline::Code("**x**".into())]);
    assert_eq!(parse_inlines(r"\*not\* \[x\]"), vec![text("*not* [x]")]);
    // Strike-through and HTML are not supported: kept as text.
    assert_eq!(parse_inlines("~~gone~~ <b>x</b>"), vec![text("~~gone~~ <b>x</b>")]);
}

#[test]
fn links_images_and_urls() {
    let l = parse_inlines("see [the **guide**](USER_GUIDE.md#panels \"title\") now");
    assert_eq!(l.len(), 3);
    assert_eq!(l[1], Inline::Link { text: vec![text("the "), Inline::Strong(vec![text("guide")])], url: "USER_GUIDE.md#panels".into() });
    assert_eq!(parse_inlines("[`CLI`](CLI_REFERENCE.md)"), vec![Inline::Link { text: vec![Inline::Code("CLI".into())], url: "CLI_REFERENCE.md".into() }]);
    assert_eq!(parse_inlines("[f](a_(b).md)"), vec![Inline::Link { text: vec![text("f")], url: "a_(b).md".into() }]);
    assert_eq!(parse_inlines("[x](<my file.md>)"), vec![Inline::Link { text: vec![text("x")], url: "my file.md".into() }]);
    // Not a link: no destination, or unbalanced.
    assert_eq!(parse_inlines("[just text] and [open"), vec![text("[just text] and [open")]);
    assert_eq!(parse_inlines("[a](b"), vec![text("[a](b")]);
    // Images keep their text (a `!` and the link).
    assert_eq!(plain_text(&parse_inlines("![alt](pic.png)")), "!alt");
    // Bare and automatic links.
    assert_eq!(parse_inlines("go to https://bonewrite.com/."), vec![text("go to "), Inline::Link { text: vec![text("https://bonewrite.com/")], url: "https://bonewrite.com/".into() }, text(".")]);
    assert_eq!(parse_inlines("(https://a.b/c_(d))"), vec![text("("), Inline::Link { text: vec![text("https://a.b/c_(d)")], url: "https://a.b/c_(d)".into() }, text(")")]);
    assert_eq!(parse_inlines("<https://x.y>"), vec![Inline::Link { text: vec![text("https://x.y")], url: "https://x.y".into() }]);
    assert_eq!(parse_inlines("a < b > c"), vec![text("a < b > c")]);
    // A URL inside a link's text is not nested.
    assert_eq!(flatten(&parse_inlines("[https://a.b](https://c.d)")).len(), 1);
}

#[test]
fn link_targets_are_classified() {
    assert_eq!(classify_link("https://bonewrite.com/"), LinkTarget::External("https://bonewrite.com/".into()));
    assert_eq!(classify_link("HTTP://x.y"), LinkTarget::External("HTTP://x.y".into()));
    assert_eq!(classify_link("#where"), LinkTarget::Anchor("where".into()));
    assert_eq!(classify_link("CLI_REFERENCE.md"), LinkTarget::Doc { file: "CLI_REFERENCE.md".into(), anchor: None });
    assert_eq!(classify_link("docs/CLI_REFERENCE.md#exit-codes"), LinkTarget::Doc { file: "CLI_REFERENCE.md".into(), anchor: Some("exit-codes".into()) });
    assert_eq!(classify_link("../docs/MCP.md#"), LinkTarget::Doc { file: "MCP.md".into(), anchor: None });
    for plain in ["", "#", "mailto:a@b.c", "file:///x", "ftp://x/y", "dir/"] {
        assert_eq!(classify_link(plain), LinkTarget::Plain, "{plain:?}");
    }
}

#[test]
fn tables_have_a_header_rows_and_padded_cells() {
    let b = parse("| A | B |\n|---|:-:|\n| `x` | **y** |\n| only one |\n| p \\| q | r | extra |\n\nafter");
    let Block::Table { header, rows } = &b[0] else { panic!("{b:?}") };
    assert_eq!(header.len(), 3, "the widest row sets the column count");
    assert_eq!(plain_text(&header[0]), "A");
    assert_eq!(plain_text(&header[2]), "");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][0], vec![Inline::Code("x".into())]);
    assert_eq!(rows[0][1], vec![Inline::Strong(vec![text("y")])]);
    assert_eq!(plain_text(&rows[1][1]), "", "short rows are padded");
    assert_eq!(plain_text(&rows[2][0]), "p | q", "an escaped pipe is a literal pipe");
    assert_eq!(plain_text(&rows[2][2]), "extra", "extra cells are kept");
    assert_eq!(b[1], Block::Paragraph(vec![text("after")]));
    // Without a separator row it is just text.
    let not = parse("| A | B |\n| c | d |");
    assert!(matches!(&not[0], Block::Paragraph(_)), "{not:?}");
    // Header and separator must agree on the column count.
    assert!(matches!(&parse("| A | B |\n|---|\n")[0], Block::Paragraph(_)));
    // A table needs no outer pipes and follows a paragraph without a blank line.
    let loose = parse("intro\n| A | B |\n|---|---|\n| 1 | 2 |");
    assert!(matches!(&loose[1], Block::Table { rows, .. } if rows.len() == 1), "{loose:?}");
}

#[test]
fn block_quotes_rules_and_unknown_constructs() {
    let q = parse("> quoted line\n> more\n>\n> - item\nlazy");
    let Block::Quote(inner) = &q[0] else { panic!("{q:?}") };
    assert_eq!(inner[0], Block::Paragraph(vec![text("quoted line more")]));
    assert!(matches!(&inner[1], Block::List { items, .. } if items.len() == 1));
    assert_eq!(q.len(), 1, "a lazy line stays in the quote");
    assert_eq!(parse("---\n***\n___\n- - -"), vec![Block::Rule, Block::Rule, Block::Rule, Block::Rule]);
    assert_eq!(parse("a\n\n----\n\nb").len(), 3);
    // Not rules: two characters, mixed characters.
    assert!(matches!(&parse("--")[0], Block::Paragraph(_)));
    assert!(matches!(&parse("-*-")[0], Block::Paragraph(_)));
    // Unknown constructs are kept as text, never dropped.
    for src in ["<div class=\"x\">html</div>", "<!-- comment -->", "[^1]: footnote", "[ref]: https://x.y", "Term\n===", "- [ ] task", "    indented code"] {
        let all = parse(src);
        let joined: String = markdown::block_lines(&all).join(" ");
        assert!(!all.is_empty() && !joined.trim().is_empty(), "{src:?} vanished: {all:?}");
    }
    let text_of = |s: &str| markdown::block_lines(&parse(s)).join("\n");
    assert!(text_of("<div class=\"x\">html</div>").contains("<div class=\"x\">html</div>"));
    assert!(text_of("[^1]: footnote").contains("[^1]: footnote"));
    assert!(text_of("    indented code").contains("indented code"));
}

#[test]
fn slugs_follow_github_anchors() {
    assert_eq!(slug("2. First run"), "2-first-run");
    assert_eq!(slug("Automation: `--propose` and `--apply`"), "automation---propose-and---apply");
    assert_eq!(slug("`bonewrite plugin`"), "bonewrite-plugin");
    assert_eq!(slug("Automatic assistance (Assist panel)"), "automatic-assistance-assist-panel");
    assert_eq!(slug("A_b-C"), "a_b-c");
}

#[test]
fn text_helpers_cover_every_block_kind() {
    let b = parse("# T\n\npara **bold**\n\n- item\n\n```\ncode line\n```\n\n| H1 | H2 |\n|---|---|\n| c1 | c2 |\n\n> quote\n\n---");
    let lines = markdown::block_lines(&b);
    for want in ["T", "para bold", "item", "code line", "H1 | H2", "c1 | c2", "quote"] {
        assert!(lines.iter().any(|l| l == want), "{want:?} missing in {lines:?}");
    }
    let spans = flatten(&parse_inlines("a **b *c* `d`** [e](f)"));
    assert!(spans.iter().any(|s| s.text == "c" && s.bold && s.italic));
    assert!(spans.iter().any(|s| s.text == "d" && s.bold && s.code));
    assert!(spans.iter().any(|s| s.text == "e" && s.link.as_deref() == Some("f")));
}

// -------------------------------------------------- the bundled documents

fn walk_links(blocks: &[Block], out: &mut Vec<String>) {
    fn inline(v: &[Inline], out: &mut Vec<String>) {
        for i in v {
            match i {
                Inline::Link { text, url } => {
                    out.push(url.clone());
                    inline(text, out);
                }
                Inline::Strong(v) | Inline::Emph(v) => inline(v, out),
                _ => {}
            }
        }
    }
    for b in blocks {
        match b {
            Block::Heading { text, .. } | Block::Paragraph(text) => inline(text, out),
            Block::List { items, .. } => items.iter().for_each(|i| walk_links(i, out)),
            Block::Table { header, rows } => header.iter().chain(rows.iter().flatten()).for_each(|c| inline(c, out)),
            Block::Quote(inner) => walk_links(inner, out),
            Block::Code { .. } | Block::Rule => {}
        }
    }
}

#[test]
fn the_four_documents_are_bundled_and_parse_into_topics() {
    let d = docs();
    let files: Vec<&str> = d.iter().map(|d| d.file).collect();
    assert_eq!(files, ["GETTING_STARTED.md", "USER_GUIDE.md", "CLI_REFERENCE.md", "MCP.md"]);
    for doc in d {
        assert!(!doc.blocks.is_empty(), "{} is empty", doc.file);
        assert!(!doc.topics.is_empty(), "{} has no topics", doc.file);
        assert_eq!(doc.topics[0].level, 1, "{} starts with its title", doc.file);
        assert!(!doc.title.is_empty());
    }
    // The bundled text is the file on disk (same build).
    let disk = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/USER_GUIDE.md")).unwrap();
    assert_eq!(help::SOURCES[DOC_USER_GUIDE].text, disk);
    assert!(help::THIRD_PARTY.contains("Third-Party"));
}

#[test]
fn every_heading_of_every_document_is_a_topic() {
    for doc in docs() {
        let mut seen = 0;
        for b in &doc.blocks {
            let Block::Heading { level, text } = b else { continue };
            seen += 1;
            let title = plain_text(text);
            assert!(doc.topic_for_anchor(&slug(&title)).is_some(), "{}: heading {title:?} has no anchor topic", doc.file);
            if *level <= 3 {
                let t = doc.topic_for_heading(&title).unwrap_or_else(|| panic!("{}: heading {title:?} is not a topic", doc.file));
                assert_eq!(doc.topics[t].level, *level);
            }
        }
        assert!(seen > 0, "{} has no headings", doc.file);
        // Sections never overlap their parent's wrongly and stay in range.
        for t in &doc.topics {
            assert!(t.section.start <= t.section.end && t.section.end <= doc.blocks.len(), "{}: {t:?}", doc.file);
            assert!(t.own.start >= t.section.start && t.own.end <= t.section.end.max(t.own.end));
        }
    }
    // `###` entries sit under their `##`: the section of a `##` holds its `###` headings.
    let guide = &docs()[DOC_USER_GUIDE];
    let workflows = &guide.topics[guide.topic_for_heading("4. Workflows").unwrap()];
    let pose = guide.topic_for_heading("Pose mode").unwrap();
    let pose_head = guide.topics[pose].section.start;
    assert!(workflows.section.contains(&pose_head));
    assert_eq!(guide.topics[pose].level, 3);
}

#[test]
fn every_panel_has_a_help_topic_in_the_user_guide() {
    let guide = &docs()[DOC_USER_GUIDE];
    assert!(guide.topic_for_heading(FALLBACK_HEADING).is_some());
    for spec in TABS {
        let t = guide.topic_for_heading(spec.help).unwrap_or_else(|| panic!("the {} panel's help heading {:?} is not in USER_GUIDE.md", spec.title, spec.help));
        assert_eq!(help::topic_for_tab(spec.tab), (DOC_USER_GUIDE, t));
        assert!(guide.topics[t].level >= 2, "{}: a panel topic should be a section, not the title", spec.title);
    }
    assert_eq!(help::topic_for_tab(Tab::Rig), help::find_heading(DOC_USER_GUIDE, "Rig by hand").unwrap());
}

#[test]
fn every_internal_link_of_the_documents_resolves() {
    let docs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    for (n, doc) in docs().iter().enumerate() {
        let mut urls = Vec::new();
        walk_links(&doc.blocks, &mut urls);
        if doc.file == "GETTING_STARTED.md" {
            continue; // written separately; it only has to parse
        }
        for url in urls {
            match classify_link(&url) {
                LinkTarget::External(u) => assert!(u.len() > "https://".len(), "{}: {url}", doc.file),
                LinkTarget::Anchor(_) | LinkTarget::Doc { .. } => {
                    let target = classify_link(&url);
                    let bundled = matches!(&target, LinkTarget::Anchor(_)) || matches!(&target, LinkTarget::Doc { file, .. } if help::doc_index(file).is_some());
                    if bundled {
                        assert!(resolve(n, &target).is_some(), "{}: broken link {url:?}", doc.file);
                    } else {
                        // Not bundled (the plugin guide, ADRs): shown as text, but the file must exist.
                        let path = url.split('#').next().unwrap();
                        assert!(docs_dir.join(path).exists(), "{}: link {url:?} points at a missing file", doc.file);
                        assert_eq!(resolve(n, &target), None);
                    }
                }
                LinkTarget::Plain => panic!("{}: unusable link {url:?}", doc.file),
            }
        }
    }
    // The links between documents navigate to the right place.
    let to_cli = LinkTarget::Doc { file: "CLI_REFERENCE.md".into(), anchor: Some("exit-codes".into()) };
    let (d, t) = resolve(DOC_USER_GUIDE, &to_cli).unwrap();
    assert_eq!((docs()[d].file, docs()[d].topics[t].title.as_str()), ("CLI_REFERENCE.md", "Exit codes"));
    let (d, t) = resolve(DOC_USER_GUIDE, &classify_link("docs/MCP.md")).unwrap();
    assert_eq!((docs()[d].file, t), ("MCP.md", 0));
    assert_eq!(resolve(DOC_USER_GUIDE, &classify_link("MCP.md#no-such-heading")), None);
    assert_eq!(resolve(DOC_USER_GUIDE, &classify_link("PLUGIN_GUIDE.md")), None);
    let (d, t) = resolve(DOC_USER_GUIDE, &classify_link("#where-bonewrite-keeps-files")).unwrap();
    assert_eq!(docs()[d].topics[t].title, "Where Bonewrite keeps files");
}

#[test]
fn building_a_document_never_loses_text() {
    let d = help::Doc::build("X.md", "intro before any heading\n\n## Only two\ntext\n\n#### deep\nmore\n\n## Only two\nagain");
    assert_eq!(d.topics[0].title, "X.md", "text before the first heading gets a topic");
    assert!(d.topics[0].lines.iter().any(|l| l.contains("intro before")));
    assert_eq!(d.topics.iter().filter(|t| t.title == "Only two").count(), 2);
    assert_eq!(d.topic_for_anchor("only-two"), Some(1));
    assert_eq!(d.topic_for_anchor("only-two-1"), Some(2), "a repeated heading gets a numbered anchor");
    assert_eq!(d.topic_for_anchor("deep"), Some(1), "a #### heading lives in the topic above it");
    let none = help::Doc::build("Y.md", "just words");
    assert_eq!((none.topics.len(), none.title.as_str()), (1, "Y.md"));
    let empty = help::Doc::build("Z.md", "");
    assert_eq!(empty.topics.len(), 1);
}

#[test]
fn every_topic_of_every_document_renders() {
    let ctx = egui::Context::default();
    let draw = |blocks: &[Block]| {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                markdown::show(ui, blocks, &|_| true);
            });
        });
        out.textures_delta.clear();
    };
    for doc in docs() {
        for t in &doc.topics {
            draw(&doc.blocks[t.section.clone()]);
        }
    }
    draw(help::third_party());
}

// ------------------------------------------------------------------ search

#[test]
fn search_finds_headings_and_body_text_case_insensitively() {
    let d = docs();
    let hits = search(d, "weight painting");
    assert!(hits.iter().any(|h| d[h.doc].topics[h.topic].title == "Weight painting"), "{hits:?}");
    let upper = search(d, "  WEIGHT PAINTING ");
    assert_eq!(hits, upper, "case and surrounding spaces do not matter");
    // A phrase that only occurs in a body: the snippet is the first matching line.
    let body = search(d, "fidelity report");
    assert!(!body.is_empty());
    let hit = body.iter().find(|h| !h.snippet.is_empty()).expect("a hit with a snippet");
    assert!(hit.snippet.to_lowercase().contains("fidelity report"), "{}", hit.snippet);
    let line_hit = search(d, "exit codes");
    assert!(line_hit.iter().any(|h| d[h.doc].file == "CLI_REFERENCE.md"));
    assert!(search(d, "").is_empty());
    assert!(search(d, "   ").is_empty());
    assert!(search(d, "zzqxjv-no-such-text").is_empty());
    // Snippets stay short and show the match even deep inside a long line.
    let long = format!("{} needle {}", "x".repeat(200), "y".repeat(200));
    let doc = help::Doc::build("L.md", &format!("# L\n\n{long}"));
    let h = search(std::slice::from_ref(&doc), "NEEDLE");
    assert_eq!(h.len(), 1);
    assert!(h[0].snippet.contains("needle") && h[0].snippet.chars().count() < 140, "{}", h[0].snippet);
}

// --------------------------------------------------------------- shortcuts

#[test]
fn the_shortcut_table_has_no_duplicate_combinations() {
    let mut seen: Vec<(String, String)> = Vec::new();
    for s in SHORTCUTS {
        let k = s.keys_text(false);
        let ctx_key = match s.keys {
            Keys::Key { .. } => "keys".to_string(),
            Keys::Text(_) => s.context.to_string(),
        };
        assert!(!seen.contains(&(ctx_key.clone(), k.clone())), "duplicate combination {k:?}");
        seen.push((ctx_key, k));
        assert!(!s.description.is_empty() && !s.context.is_empty());
        assert!(CONTEXTS.contains(&s.context), "{} is not a listed group", s.context);
        assert_eq!(matches!(s.keys, Keys::Text(_)), s.action == Action::Info, "only display rows are Info: {s:?}");
    }
    // Every key the Studio handles is in the table.
    let has = |k: egui::Key, shift: bool| SHORTCUTS.iter().any(|s| matches!(s.keys, Keys::Key { key, mods } if key == k && mods.shift == shift));
    for k in [egui::Key::F, egui::Key::Delete, egui::Key::Space, egui::Key::F1, egui::Key::Plus, egui::Key::Equals, egui::Key::Minus, egui::Key::Comma, egui::Key::O, egui::Key::Y] {
        assert!(has(k, false), "{k:?} missing");
    }
    for k in [egui::Key::ArrowLeft, egui::Key::ArrowRight, egui::Key::ArrowUp, egui::Key::ArrowDown] {
        assert!(has(k, false) && has(k, true), "{k:?} needs an orbit and a pan row");
    }
    assert!(has(egui::Key::S, true) && has(egui::Key::Z, true));
}

#[test]
fn shortcut_names_follow_the_platform_and_rows_merge() {
    assert_eq!(hint(Action::SaveAs, false), "Ctrl+Shift+S");
    assert_eq!(hint(Action::SaveAs, true), "Shift+Cmd+S");
    assert_eq!(hint(Action::Open, false), "Ctrl+O");
    assert_eq!(hint(Action::Settings, false), "Ctrl+,");
    assert_eq!(hint(Action::Help, false), "F1");
    assert_eq!(hint(Action::DeleteSelection, true), "Delete");
    assert_eq!(hint(Action::Info, false), "", "display rows have no single key");
    let edit = shortcut_rows("Edit", false);
    assert!(edit.contains(&("Ctrl+Shift+Z / Ctrl+Y".to_string(), "Redo")), "{edit:?}");
    let view = shortcut_rows("Viewport", false);
    let orbit = view.iter().find(|(_, d)| *d == "Orbit the viewport").expect("orbit row");
    assert_eq!(orbit.0, "Left / Right / Up / Down");
    assert!(view.iter().any(|(k, d)| k == "+ / = " .trim_end() && *d == "Zoom in") || view.iter().any(|(k, d)| k == "+ / =" && *d == "Zoom in"), "{view:?}");
    let mouse = shortcut_rows("Mouse", true);
    assert!(mouse.iter().any(|(k, _)| k == "Cmd+click"), "mouse rows say Cmd on macOS: {mouse:?}");
    for c in CONTEXTS {
        assert!(!shortcut_rows(c, false).is_empty(), "group {c} is empty");
    }
}

#[test]
fn the_user_guide_lists_every_shortcut_of_the_table() {
    let guide = &docs()[DOC_USER_GUIDE];
    let t = &guide.topics[guide.topic_for_heading("8. Keyboard and mouse").unwrap()];
    let section = markdown::block_lines(&guide.blocks[t.section.clone()]).join("\n");
    for s in SHORTCUTS {
        if matches!(s.action, Action::Info | Action::OrbitLeft | Action::OrbitRight | Action::OrbitUp | Action::OrbitDown | Action::PanLeft | Action::PanRight | Action::PanUp | Action::PanDown | Action::ZoomIn | Action::ZoomOut) {
            continue;
        }
        let keys = s.keys_text(false);
        assert!(section.contains(&keys), "section 8 of the user guide does not mention {keys:?} ({})", s.description);
    }
    assert!(section.contains("F1"));
}

#[test]
fn shortcuts_still_do_what_they_did_and_redo_with_shift_works() {
    let mut s = Studio::new(registry());
    s.doc = crate::tests_m3::bound();
    let ctx = egui::Context::default();
    run_ui(&mut s, &ctx, vec![]);
    let cmd = egui::Modifiers::COMMAND;
    let n = s.doc.scene.skeletons[0].bones.len();
    s.doc.selection = Some(crate::document::Selection::Bone(crate::document::BoneRef { skeleton: 0, bone: n - 1 }));
    run_ui(&mut s, &ctx, vec![key(egui::Key::Delete, egui::Modifiers::NONE)]);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), n - 1, "Delete removes the selected bone");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Z, cmd)]);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), n, "Ctrl+Z undoes");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Z, cmd | egui::Modifiers::SHIFT)]);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), n - 1, "Ctrl+Shift+Z redoes (it does not undo again)");
    run_ui(&mut s, &ctx, vec![key(egui::Key::Z, cmd)]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::Y, cmd)]);
    assert_eq!(s.doc.scene.skeletons[0].bones.len(), n - 1, "Ctrl+Y redoes");
    // F is checked, not consumed, and `poll` only reports what is pressed.
    let before = s.camera.distance;
    s.camera.distance *= 3.0;
    run_ui(&mut s, &ctx, vec![key(egui::Key::F, egui::Modifiers::NONE)]);
    assert!(s.camera.distance < before * 3.0, "F frames the scene");
}

#[test]
fn viewport_keys_come_from_the_table() {
    use shortcuts::viewport_action;
    let n = egui::Modifiers::NONE;
    assert_eq!(viewport_action(egui::Key::ArrowLeft, n), Some(Action::OrbitLeft));
    assert_eq!(viewport_action(egui::Key::ArrowLeft, egui::Modifiers::SHIFT), Some(Action::PanLeft));
    assert_eq!(viewport_action(egui::Key::Plus, egui::Modifiers::SHIFT), Some(Action::ZoomIn), "+ is Shift+= on many keyboards");
    assert_eq!(viewport_action(egui::Key::Equals, n), Some(Action::ZoomIn));
    assert_eq!(viewport_action(egui::Key::Minus, n), Some(Action::ZoomOut));
    assert_eq!(viewport_action(egui::Key::F, n), None);
}

// ------------------------------------------------------------ the windows

#[test]
fn f1_without_a_panel_context_opens_the_studio_window_section() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    assert!(!s.help.open, "no help window unless asked for");
    // Nothing focused and the pointer outside every panel.
    s.dock.set_focused_node_and_surface(egui_dock::NodePath { surface: egui_dock::SurfaceIndex::main(), node: egui_dock::NodeIndex(99) });
    run_ui(&mut s, &ctx, vec![egui::Event::PointerGone]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::F1, egui::Modifiers::NONE)]);
    assert!(s.help.open);
    assert_eq!(shown_topic(&s), guide_topic(FALLBACK_HEADING));
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls = labels(&out);
    for want in ["Bonewrite Help", "Search help", "Show at startup", "Keyboard shortcuts", "About Bonewrite", "Close", "Back to the previous topic"] {
        assert!(ls.iter().any(|l| l == want), "missing accessible label {want:?} in {ls:?}");
    }
}

#[test]
fn f1_opens_the_topic_of_the_panel_with_the_focus() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    for spec in TABS {
        s.help.open = false;
        s.open_tab(spec.tab);
        run_ui(&mut s, &ctx, vec![egui::Event::PointerGone]);
        run_ui(&mut s, &ctx, vec![key(egui::Key::F1, egui::Modifiers::NONE)]);
        assert!(s.help.open, "{}", spec.title);
        assert_eq!(shown_topic(&s), guide_topic(spec.help), "F1 with the {} panel focused", spec.title);
        assert_eq!(s.help.query, "");
    }
}

#[test]
fn f1_prefers_the_panel_under_the_pointer() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    s.open_tab(Tab::Rig);
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![]);
    // The Viewport leaf is the big one in the middle.
    let viewport = s.dock.find_tab(&Tab::Viewport).unwrap();
    let rect = s.dock.leaf(viewport.node_path()).unwrap().rect;
    assert!(rect.is_positive(), "the dock has been laid out: {rect:?}");
    run_ui(&mut s, &ctx, vec![egui::Event::PointerMoved(rect.center())]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::F1, egui::Modifiers::NONE)]);
    assert_eq!(shown_topic(&s), guide_topic("Viewport navigation"), "the pointer wins over the focus (Rig)");
    // The panel tab being shown in the right-hand leaf.
    s.help.open = false;
    s.open_tab(Tab::Skin);
    run_ui(&mut s, &ctx, vec![]);
    let skin = s.dock.find_tab(&Tab::Skin).unwrap();
    let rect = s.dock.leaf(skin.node_path()).unwrap().rect;
    run_ui(&mut s, &ctx, vec![egui::Event::PointerMoved(rect.center())]);
    run_ui(&mut s, &ctx, vec![key(egui::Key::F1, egui::Modifiers::NONE)]);
    assert_eq!(shown_topic(&s), guide_topic("Bind and automatic weights"));
}

#[test]
fn every_panel_has_a_labelled_help_button_that_opens_its_topic() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    for spec in TABS {
        s.open_tab(spec.tab);
        run_ui(&mut s, &ctx, vec![egui::Event::PointerGone]);
        let out = run_ui(&mut s, &ctx, vec![]);
        let name = format!("Help for the {} panel", spec.title);
        assert!(labels(&out).contains(&name), "no {name:?} in {:?}", labels(&out));
        s.help.open = false;
        click(&mut s, &ctx, centre_of(&out, &name));
        assert!(s.help.open, "clicking {name:?} opens the help");
        assert_eq!(shown_topic(&s), guide_topic(spec.help));
        run_ui(&mut s, &ctx, vec![egui::Event::PointerGone]);
    }
}

#[test]
fn escape_closes_the_topmost_help_window_one_at_a_time() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    s.open_help();
    s.help.show_shortcuts = true;
    s.help.show_about = true;
    run_ui(&mut s, &ctx, vec![]);
    let esc = || key(egui::Key::Escape, egui::Modifiers::NONE);
    run_ui(&mut s, &ctx, vec![esc()]);
    assert!(!s.help.show_about && s.help.show_shortcuts && s.help.open);
    run_ui(&mut s, &ctx, vec![esc()]);
    assert!(!s.help.show_shortcuts && s.help.open);
    run_ui(&mut s, &ctx, vec![esc()]);
    assert!(!s.help.open, "Esc closes the help window");
    // With Settings open, Esc belongs to Settings alone.
    s.open_help();
    s.show_settings = true;
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![esc()]);
    assert!(!s.show_settings && s.help.open);
    // F1 again re-opens it.
    s.help.open = false;
    run_ui(&mut s, &ctx, vec![key(egui::Key::F1, egui::Modifiers::NONE)]);
    assert!(s.help.open);
}

#[test]
fn the_help_window_is_reachable_with_the_keyboard() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    s.open_help();
    run_ui(&mut s, &ctx, vec![]);
    run_ui(&mut s, &ctx, vec![]);
    let mut seen = Vec::new();
    let mut reached = false;
    for _ in 0..300 {
        let out = run_ui(&mut s, &ctx, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
        let f = focused_label(&out);
        if f.as_deref() == Some("Search help") {
            reached = true;
            break;
        }
        if let Some(f) = f {
            seen.push(f);
        }
    }
    assert!(reached, "Tab never reached the search box; focus visited {seen:?}");
    // Typing narrows the topic list: the result count is announced.
    run_ui(&mut s, &ctx, vec![egui::Event::Text("pose mode".into())]);
    let out = run_ui(&mut s, &ctx, vec![]);
    assert_eq!(s.help.query, "pose mode");
    let ls = labels(&out);
    assert!(ls.iter().any(|l| l.ends_with("topic(s) match")), "{ls:?}");
    assert!(ls.iter().any(|l| l.contains("Pose mode")), "{ls:?}");
}

#[test]
fn navigating_remembers_where_you_were() {
    let mut h = help::HelpUi::default();
    h.open_at(DOC_USER_GUIDE, 2);
    h.query = "abc".into();
    h.open_at(2, 1);
    assert_eq!((h.doc, h.topic), (2, 1));
    assert_eq!(h.query, "", "opening a topic clears the search");
    assert_eq!(h.back, vec![(DOC_USER_GUIDE, 2)]);
    h.open_at(99, 99);
    assert_eq!((h.doc, h.topic), (0, 0), "out-of-range topics fall back to the first");
}

#[test]
fn the_about_window_names_the_version_licence_and_third_party_text() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    s.help.show_about = true;
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls = labels(&out);
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    for want in ["About Bonewrite", "Bonewrite", version.as_str(), "Licence: MIT OR Apache-2.0", "https://bonewrite.com/", "https://github.com/NMBR5sgit/Bonewrite", "Close"] {
        assert!(ls.iter().any(|l| l == want), "missing {want:?} in {ls:?}");
    }
    assert!(ls.iter().any(|l| l.contains("Third-Party Dependency")), "THIRD_PARTY.md is shown: {ls:?}");
    assert_eq!(env!("CARGO_PKG_VERSION"), "1.12.12", "update this test and the docs when the version changes");
}

#[test]
fn the_keyboard_shortcuts_window_lists_the_table() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    s.help.show_shortcuts = true;
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    let ls = labels(&out);
    assert!(ls.iter().any(|l| l == "Keyboard shortcuts"));
    for want in ["Ctrl+O", "Ctrl+Shift+S", "F1", "Delete", "Space", "File", "Edit", "Open a file"] {
        assert!(ls.iter().any(|l| l == want), "missing {want:?} in {ls:?}");
    }
}

#[test]
fn the_help_menu_exists_after_view() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    assert!(centre_of(&out, "Help").x > centre_of(&out, "View").x, "Help comes after View");
    assert!(centre_of(&out, "Help").x < centre_of(&out, "Scripts").x);
}

// ----------------------------------------------------------- first run

#[test]
fn getting_started_opens_on_the_first_start_only_where_settings_are_enabled() {
    let dir = tmp("first_run");
    let path = dir.join(settings::SETTINGS_FILE);
    // Without a settings file mechanism (all other tests) nothing pops up.
    let mut plain = Studio::new(registry());
    assert!(!plain.help.open);
    assert!(Settings::default().show_getting_started);

    // First start: no file yet.
    let mut first = Studio::new(registry());
    first.enable_settings_file(&path);
    assert!(first.help.open, "first start opens the help");
    assert_eq!(shown_topic(&first), "GETTING_STARTED.md: Getting started with Bonewrite");
    assert!(!path.exists(), "starting does not write the settings file");

    // Unticking "Show at startup" is saved and the next start stays quiet.
    let ctx = ctx_with_accesskit();
    for _ in 0..4 {
        run_ui(&mut first, &ctx, vec![]);
    }
    let out = run_ui(&mut first, &ctx, vec![]);
    let at = centre_of(&out, "Show at startup");
    // The window has settled: it does not grow from frame to frame.
    let before = first.help.rects()[0];
    run_ui(&mut first, &ctx, vec![]);
    assert_eq!(first.help.rects()[0], before);
    click(&mut first, &ctx, at);
    assert!(!first.settings.show_getting_started, "the checkbox clears the setting");
    let saved = Settings::load(&path);
    assert!(saved.notes.is_empty(), "{:?}", saved.notes);
    assert!(!saved.settings.show_getting_started, "and saves it");
    let mut second = Studio::new(registry());
    second.enable_settings_file(&path);
    assert!(!second.help.open && !second.settings.show_getting_started);

    // Ticking it again brings the window back at the next start.
    run_ui(&mut first, &ctx, vec![egui::Event::PointerGone]);
    let out = run_ui(&mut first, &ctx, vec![]);
    click(&mut first, &ctx, centre_of(&out, "Show at startup"));
    assert!(first.settings.show_getting_started);
    let mut third = Studio::new(registry());
    third.enable_settings_file(&path);
    assert!(third.help.open);
    plain.help.open = false;
}

#[test]
fn the_startup_setting_is_backward_compatible_and_survives_reset() {
    // A settings file from before the help existed has no such key: default on, no note.
    let old = Settings::parse(r#"{"version":1,"theme":"Light","palette":"Classic","ui_scale":1.0,"reduce_motion":false,"show_textures":true}"#);
    assert!(old.notes.is_empty(), "{:?}", old.notes);
    assert!(old.settings.show_getting_started);
    let off = Settings { show_getting_started: false, ..Settings::default() };
    assert!(off.to_json().contains("\"show_getting_started\": false"));
    let back = Settings::parse(&off.to_json());
    assert!(back.notes.is_empty() && !back.settings.show_getting_started);
    let bad = Settings::parse(r#"{"version":1,"show_getting_started":"no"}"#);
    assert!(bad.settings.show_getting_started, "an invalid value keeps the default");
    assert!(bad.notes.iter().any(|n| n.contains("show_getting_started")), "{:?}", bad.notes);
    // "Reset to defaults" in Settings does not turn the startup help back on.
    let mut s = Studio::new(registry());
    s.set_settings(off);
    s.show_settings = true;
    let ctx = ctx_with_accesskit();
    run_ui(&mut s, &ctx, vec![]);
    let out = run_ui(&mut s, &ctx, vec![]);
    click(&mut s, &ctx, centre_of(&out, "Reset to defaults"));
    assert!(!s.settings.show_getting_started);
}

#[test]
fn the_help_windows_keep_their_size_from_frame_to_frame() {
    let mut s = Studio::new(registry());
    let ctx = ctx_with_accesskit();
    s.open_help();
    s.help.show_shortcuts = true;
    s.help.show_about = true;
    for _ in 0..4 {
        run_ui(&mut s, &ctx, vec![]);
    }
    let before = s.help.rects().to_vec();
    assert_eq!(before.len(), 3);
    for _ in 0..6 {
        run_ui(&mut s, &ctx, vec![]);
    }
    assert_eq!(s.help.rects(), &before[..], "a window grew or shrank on its own");
}
