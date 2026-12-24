//! A small Markdown subset for the in-app help (ADR-0052), written in-house
//! so the Studio needs no Markdown crate.
//!
//! [`parse`] is pure (`&str` → `Vec<Block>`) and is tested without a UI;
//! [`show`] draws blocks with egui. Supported: ATX headings, paragraphs
//! (soft line breaks join), bullet and numbered lists with nesting by
//! indent, fenced code blocks, pipe tables, block quotes and horizontal
//! rules; inline `code`, **bold**, *italic*, links and bare http(s) URLs.
//! Everything else (HTML, images, footnotes, strike-through, setext
//! headings) is kept as plain text: no construct is ever dropped.

use eframe::egui;

/// Inline content of a paragraph, heading, list item or table cell.
#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Code(String),
    Strong(Vec<Inline>),
    Emph(Vec<Inline>),
    Link { text: Vec<Inline>, url: String },
    /// A hard line break inside a paragraph.
    Break,
}

/// A block-level element.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading { level: u8, text: Vec<Inline> },
    Paragraph(Vec<Inline>),
    /// `start` is the number of the first item of a numbered list.
    List { ordered: bool, start: u64, items: Vec<Vec<Block>> },
    Code { lang: String, text: String },
    Table { header: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> },
    Quote(Vec<Block>),
    Rule,
}

/// Where a link goes, as far as the help window is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// `http://` or `https://`: opened in the system browser.
    External(String),
    /// A file name (directories dropped) with an optional `#fragment`.
    Doc { file: String, anchor: Option<String> },
    /// `#fragment` in the current document.
    Anchor(String),
    /// Anything else (other schemes, empty): shown as text.
    Plain,
}

// ------------------------------------------------------------------ blocks

/// Parse a Markdown document.
pub fn parse(src: &str) -> Vec<Block> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let lines: Vec<String> = src.lines().map(|l| l.replace('\t', "    ")).collect();
    parse_blocks(&lines)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn strip_indent(line: &str, n: usize) -> String {
    let k = indent_of(line).min(n);
    line[k..].to_string()
}

fn parse_blocks(lines: &[String]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some(open) = fence_open(line) {
            let mut body = Vec::new();
            i += 1;
            while i < lines.len() && !fence_closes(&lines[i], &open) {
                body.push(strip_indent(&lines[i], open.indent));
                i += 1;
            }
            i += 1; // the closing fence (or the end of the input)
            blocks.push(Block::Code { lang: open.lang, text: body.join("\n") });
            continue;
        }
        if let Some((level, text)) = atx_heading(line) {
            blocks.push(Block::Heading { level, text: parse_inlines(&text) });
            i += 1;
            continue;
        }
        if is_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }
        if line.trim_start().starts_with('>') {
            let mut inner = Vec::new();
            while i < lines.len() {
                let l = &lines[i];
                let t = l.trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    inner.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                } else if !t.is_empty() && !inner.last().is_none_or(|p: &String| p.trim().is_empty()) && !block_start(l, true) {
                    inner.push(t.to_string());
                } else {
                    break;
                }
                i += 1;
            }
            blocks.push(Block::Quote(parse_blocks(&inner)));
            continue;
        }
        if list_marker(line).is_some() {
            let (block, next) = parse_list(lines, i);
            blocks.push(block);
            i = next;
            continue;
        }
        if let Some((block, next)) = parse_table(lines, i) {
            blocks.push(block);
            i = next;
            continue;
        }
        // Paragraph.
        let mut text = line.trim().to_string();
        let mut hard = hard_break(line);
        if hard {
            text = strip_break_mark(&text);
        }
        i += 1;
        while i < lines.len() && !lines[i].trim().is_empty() && !block_start(&lines[i], false) {
            let l = &lines[i];
            text.push(if hard { '\n' } else { ' ' });
            hard = hard_break(l);
            let piece = if hard { strip_break_mark(l.trim()) } else { l.trim().to_string() };
            text.push_str(&piece);
            i += 1;
        }
        blocks.push(Block::Paragraph(parse_inlines(&text)));
    }
    blocks
}

/// A line ending in two spaces or a backslash forces a line break.
fn hard_break(line: &str) -> bool {
    let ends_with_spaces = line.ends_with("  ") && !line.trim().is_empty();
    let ends_with_backslash = line.trim_end().ends_with('\\') && !line.trim_end().ends_with("\\\\");
    ends_with_spaces || ends_with_backslash
}

fn strip_break_mark(text: &str) -> String {
    let t = text.trim_end();
    t.strip_suffix('\\').unwrap_or(t).to_string()
}

/// Would `line` start a block that ends a paragraph (or a lazy
/// continuation)? `any_number`: any list marker counts; otherwise only
/// bullets and a numbered marker `1.` (CommonMark's rule).
fn block_start(line: &str, any_number: bool) -> bool {
    atx_heading(line).is_some()
        || fence_open(line).is_some()
        || is_rule(line)
        || line.trim_start().starts_with('>')
        || line.trim_start().starts_with('|')
        || list_marker(line).is_some_and(|m| any_number || !m.ordered || m.number == 1)
}

fn atx_heading(line: &str) -> Option<(u8, String)> {
    if indent_of(line) > 3 {
        return None;
    }
    let t = line.trim_start();
    let level = t.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &t[level..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let mut text = rest.trim();
    // A closing run of `#` counts only when a space precedes it.
    let without = text.trim_end_matches('#');
    if without.len() != text.len() && (without.is_empty() || without.ends_with(' ')) {
        text = without.trim_end();
    }
    Some((level as u8, text.to_string()))
}

fn is_rule(line: &str) -> bool {
    if indent_of(line) > 3 {
        return false;
    }
    let mut it = line.chars().filter(|c| !c.is_whitespace());
    let Some(first) = it.next() else { return false };
    matches!(first, '-' | '*' | '_') && it.clone().count() >= 2 && it.all(|c| c == first)
}

struct Fence {
    ch: char,
    len: usize,
    indent: usize,
    lang: String,
}

fn fence_open(line: &str) -> Option<Fence> {
    let indent = indent_of(line);
    let t = line.trim_start();
    let ch = t.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = t.chars().take_while(|&c| c == ch).count();
    if len < 3 {
        return None;
    }
    let info = t[len..].trim();
    if ch == '`' && info.contains('`') {
        return None; // inline code written with three backticks
    }
    Some(Fence { ch, len, indent, lang: info.split_whitespace().next().unwrap_or("").to_string() })
}

fn fence_closes(line: &str, open: &Fence) -> bool {
    let t = line.trim();
    t.chars().count() >= open.len && t.chars().all(|c| c == open.ch)
}

struct Marker {
    indent: usize,
    ordered: bool,
    number: u64,
    /// Byte offset where the item's first line of content starts.
    content_col: usize,
}

fn list_marker(line: &str) -> Option<Marker> {
    let indent = indent_of(line);
    let t = &line[indent..];
    if t.is_empty() || is_rule(line) {
        return None;
    }
    let (ordered, number, width) = if let Some(c) = t.chars().next().filter(|c| matches!(c, '-' | '*' | '+')) {
        (false, 0, c.len_utf8())
    } else {
        let digits = t.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 || !matches!(t.as_bytes().get(digits), Some(b'.' | b')')) {
            return None;
        }
        (true, t[..digits].parse().ok()?, digits + 1)
    };
    let after = &t[width..];
    if !after.is_empty() && !after.starts_with(' ') {
        return None;
    }
    let spaces = after.len() - after.trim_start_matches(' ').len();
    // Five or more spaces: the content is indented code, so one is enough.
    let gap = if spaces == 0 || spaces > 4 { 1 } else { spaces };
    let content_col = (indent + width + gap).min(line.len());
    Some(Marker { indent, ordered, number, content_col })
}

fn parse_list(lines: &[String], start: usize) -> (Block, usize) {
    let first = list_marker(&lines[start]).expect("caller checked the marker");
    let mut items = Vec::new();
    let mut i = start;
    loop {
        let m = list_marker(&lines[i]).expect("every item starts at a marker");
        let mut item = vec![lines[i][m.content_col..].to_string()];
        let mut j = i + 1;
        while j < lines.len() {
            let l = &lines[j];
            if l.trim().is_empty() {
                // Blank lines stay in the item only when more of it follows.
                let mut k = j;
                while k < lines.len() && lines[k].trim().is_empty() {
                    k += 1;
                }
                if k < lines.len() && indent_of(&lines[k]) > m.indent {
                    item.extend(std::iter::repeat_n(String::new(), k - j));
                    j = k;
                    continue;
                }
                break;
            }
            if indent_of(l) > m.indent {
                item.push(strip_indent(l, m.content_col));
                j += 1;
                continue;
            }
            // A line that continues the item's paragraph without indent.
            let after_text = item.last().is_some_and(|p| !p.trim().is_empty());
            if after_text && !block_start(l, true) {
                item.push(l.trim_start().to_string());
                j += 1;
                continue;
            }
            break;
        }
        items.push(parse_blocks(&item));
        let mut k = j;
        while k < lines.len() && lines[k].trim().is_empty() {
            k += 1;
        }
        match lines.get(k).and_then(|l| list_marker(l)) {
            Some(next) if next.ordered == first.ordered => i = k,
            _ => {
                i = j;
                break;
            }
        }
    }
    (Block::List { ordered: first.ordered, start: first.number, items }, i)
}

/// Split a table row into trimmed cells (`\|` is a literal pipe).
fn split_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '|' => cells.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    // A trailing `|` ends the last cell; text after it is one more cell.
    if !cur.trim().is_empty() || !t.ends_with('|') {
        cells.push(cur);
    }
    cells.into_iter().map(|c| c.trim().to_string()).collect()
}

fn is_separator_row(line: &str) -> bool {
    if !line.contains('-') || !line.contains('|') {
        return false;
    }
    let cells = split_row(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.strip_prefix(':').unwrap_or(c);
            let c = c.strip_suffix(':').unwrap_or(c);
            !c.is_empty() && c.chars().all(|ch| ch == '-')
        })
}

fn parse_table(lines: &[String], i: usize) -> Option<(Block, usize)> {
    let head = &lines[i];
    if !head.contains('|') || !lines.get(i + 1).is_some_and(|l| is_separator_row(l)) {
        return None;
    }
    let header_cells = split_row(head);
    if header_cells.len() != split_row(&lines[i + 1]).len() {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut next = i + 2;
    while next < lines.len() && !lines[next].trim().is_empty() && lines[next].contains('|') {
        rows.push(split_row(&lines[next]));
        next += 1;
    }
    let columns = rows.iter().map(Vec::len).chain(std::iter::once(header_cells.len())).max().unwrap_or(0);
    let pad = |mut cells: Vec<String>| -> Vec<Vec<Inline>> {
        cells.resize(columns, String::new());
        cells.iter().map(|c| parse_inlines(c)).collect()
    };
    let header = pad(header_cells);
    let rows = rows.into_iter().map(pad).collect();
    Some((Block::Table { header, rows }, next))
}

// ----------------------------------------------------------------- inlines

/// Parse the inline markup of one paragraph, heading or table cell.
pub fn parse_inlines(s: &str) -> Vec<Inline> {
    let chars: Vec<char> = s.chars().collect();
    inlines(&chars, false)
}

fn flush(text: &mut String, out: &mut Vec<Inline>) {
    if !text.is_empty() {
        out.push(Inline::Text(std::mem::take(text)));
    }
}

fn run(src: &[char], i: usize, ch: char) -> usize {
    src[i..].iter().take_while(|&&c| c == ch).count()
}

/// Index of the next backtick run of exactly `n`, from `from`.
fn find_code_end(src: &[char], from: usize, n: usize) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        if src[j] == '`' {
            let r = run(src, j, '`');
            if r == n {
                return Some(j);
            }
            j += r;
        } else {
            j += 1;
        }
    }
    None
}

fn code_text(chars: &[char]) -> String {
    let s: String = chars.iter().map(|&c| if c == '\n' { ' ' } else { c }).collect();
    if s.len() > 1 && s.starts_with(' ') && s.ends_with(' ') && !s.trim().is_empty() { s[1..s.len() - 1].to_string() } else { s }
}

fn inlines(src: &[char], in_link: bool) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        match c {
            '\\' if src.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                text.push(src[i + 1]);
                i += 2;
            }
            '\n' => {
                flush(&mut text, &mut out);
                out.push(Inline::Break);
                i += 1;
            }
            '`' => {
                let n = run(src, i, '`');
                match find_code_end(src, i + n, n) {
                    Some(end) => {
                        flush(&mut text, &mut out);
                        out.push(Inline::Code(code_text(&src[i + n..end])));
                        i = end + n;
                    }
                    None => {
                        text.extend(std::iter::repeat_n('`', n));
                        i += n;
                    }
                }
            }
            '*' | '_' => match emphasis(src, i, in_link) {
                Some((node, next)) => {
                    flush(&mut text, &mut out);
                    out.push(node);
                    i = next;
                }
                None => {
                    let n = run(src, i, c);
                    text.extend(std::iter::repeat_n(c, n));
                    i += n;
                }
            },
            '[' if !in_link => match link(src, i) {
                Some((node, next)) => {
                    flush(&mut text, &mut out);
                    out.push(node);
                    i = next;
                }
                None => {
                    text.push('[');
                    i += 1;
                }
            },
            '<' if !in_link => match autolink(src, i) {
                Some((node, next)) => {
                    flush(&mut text, &mut out);
                    out.push(node);
                    i = next;
                }
                None => {
                    text.push('<');
                    i += 1;
                }
            },
            'h' if !in_link && starts_url(src, i) => {
                let end = url_end(src, i);
                let url: String = src[i..end].iter().collect();
                flush(&mut text, &mut out);
                out.push(Inline::Link { text: vec![Inline::Text(url.clone())], url });
                i = end;
            }
            _ => {
                text.push(c);
                i += 1;
            }
        }
    }
    flush(&mut text, &mut out);
    out
}

fn emphasis(src: &[char], i: usize, in_link: bool) -> Option<(Inline, usize)> {
    let ch = src[i];
    let n = run(src, i, ch);
    if n > 3 || src.get(i + n)?.is_whitespace() {
        return None;
    }
    if ch == '_' && i > 0 && src[i - 1].is_alphanumeric() {
        return None; // snake_case, not emphasis
    }
    let close = find_closer(src, i + n, ch, n)?;
    let inner = inlines(&src[i + n..close], in_link);
    let node = match n {
        1 => Inline::Emph(inner),
        2 => Inline::Strong(inner),
        _ => Inline::Strong(vec![Inline::Emph(inner)]),
    };
    Some((node, close + n))
}

fn find_closer(src: &[char], from: usize, ch: char, n: usize) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        let c = src[j];
        if c == '\\' {
            j += 2;
        } else if c == '`' {
            let k = run(src, j, '`');
            j = find_code_end(src, j + k, k).map_or(j + k, |end| end + k);
        } else if c == ch {
            let r = run(src, j, ch);
            let closes = r == n && j > from && !src[j - 1].is_whitespace() && (ch != '_' || src.get(j + n).is_none_or(|x| !x.is_alphanumeric()));
            if closes {
                return Some(j);
            }
            j += r;
        } else {
            j += 1;
        }
    }
    None
}

fn link(src: &[char], i: usize) -> Option<(Inline, usize)> {
    let mut depth = 0usize;
    let mut j = i;
    let close = loop {
        let c = *src.get(j)?;
        match c {
            '\\' => j += 1,
            '`' => {
                let k = run(src, j, '`');
                j = find_code_end(src, j + k, k).map_or(j + k - 1, |end| end + k - 1);
            }
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    if src.get(close + 1) != Some(&'(') {
        return None;
    }
    let (url, end) = destination(src, close + 2)?;
    let mut text = inlines(&src[i + 1..close], true);
    if text.is_empty() {
        text.push(Inline::Text(url.clone()));
    }
    Some((Inline::Link { text, url }, end))
}

/// The `(url "title")` part of a link, from just after the `(`.
fn destination(src: &[char], mut j: usize) -> Option<(String, usize)> {
    let skip = |j: &mut usize| {
        while src.get(*j).is_some_and(|c| c.is_whitespace()) {
            *j += 1;
        }
    };
    skip(&mut j);
    let mut url = String::new();
    if src.get(j) == Some(&'<') {
        j += 1;
        while src.get(j).is_some_and(|&c| c != '>' && c != '\n') {
            url.push(src[j]);
            j += 1;
        }
        if src.get(j) != Some(&'>') {
            return None;
        }
        j += 1;
    } else {
        let mut depth = 0usize;
        while let Some(&c) = src.get(j) {
            if c.is_whitespace() {
                break;
            }
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if c == '\\' && src.get(j + 1).is_some_and(char::is_ascii_punctuation) {
                url.push(src[j + 1]);
                j += 2;
                continue;
            }
            url.push(c);
            j += 1;
        }
    }
    skip(&mut j);
    if let Some(&q) = src.get(j).filter(|c| matches!(c, '"' | '\'')) {
        j += 1;
        while src.get(j).is_some_and(|&c| c != q) {
            j += 1;
        }
        src.get(j)?;
        j += 1;
        skip(&mut j);
    }
    (src.get(j) == Some(&')')).then_some((url, j + 1))
}

fn autolink(src: &[char], i: usize) -> Option<(Inline, usize)> {
    let end = i + src[i..].iter().position(|&c| c == '>')?;
    let body: String = src[i + 1..end].iter().collect();
    let lower = body.to_ascii_lowercase();
    let ok = (lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")) && !body.chars().any(char::is_whitespace);
    ok.then(|| (Inline::Link { text: vec![Inline::Text(body.clone())], url: body }, end + 1))
}

fn starts_url(src: &[char], i: usize) -> bool {
    let rest: String = src[i..].iter().take(8).collect();
    (rest.starts_with("http://") || rest.starts_with("https://")) && (i == 0 || !src[i - 1].is_alphanumeric())
}

/// End (exclusive) of the bare URL starting at `i`: trailing punctuation
/// and an unbalanced `)` are not part of it.
fn url_end(src: &[char], i: usize) -> usize {
    let mut end = i;
    while end < src.len() && !src[end].is_whitespace() && !matches!(src[end], '<' | '>') {
        end += 1;
    }
    while end > i {
        let last = src[end - 1];
        let opens = src[i..end].iter().filter(|&&c| c == '(').count();
        let closes = src[i..end].iter().filter(|&&c| c == ')').count();
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '*' | '_') || (last == ')' && closes > opens) {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

// ------------------------------------------------------------------- text

/// The text of inline content without any markup.
pub fn plain_text(inlines: &[Inline]) -> String {
    let mut s = String::new();
    for i in inlines {
        match i {
            Inline::Text(t) | Inline::Code(t) => s.push_str(t),
            Inline::Strong(v) | Inline::Emph(v) => s.push_str(&plain_text(v)),
            Inline::Link { text, .. } => s.push_str(&plain_text(text)),
            Inline::Break => s.push(' '),
        }
    }
    s
}

/// The searchable text lines of some blocks: one per paragraph, list item
/// paragraph, code line, table row or heading.
pub fn block_lines(blocks: &[Block]) -> Vec<String> {
    let mut out = Vec::new();
    for b in blocks {
        match b {
            Block::Heading { text, .. } | Block::Paragraph(text) => out.push(plain_text(text)),
            Block::List { items, .. } => {
                for item in items {
                    out.extend(block_lines(item));
                }
            }
            Block::Code { text, .. } => out.extend(text.lines().map(str::to_string)),
            Block::Table { header, rows } => {
                for row in std::iter::once(header).chain(rows.iter()) {
                    out.push(row.iter().map(|c| plain_text(c)).collect::<Vec<_>>().join(" | "));
                }
            }
            Block::Quote(inner) => out.extend(block_lines(inner)),
            Block::Rule => {}
        }
    }
    out
}

/// The anchor GitHub gives a heading: lower case, spaces become hyphens,
/// punctuation other than `-` and `_` is dropped.
pub fn slug(heading: &str) -> String {
    heading
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Classify a link destination.
pub fn classify_link(url: &str) -> LinkTarget {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return LinkTarget::External(url.to_string());
    }
    if url.is_empty() {
        return LinkTarget::Plain;
    }
    if let Some(a) = url.strip_prefix('#') {
        return if a.is_empty() { LinkTarget::Plain } else { LinkTarget::Anchor(a.to_string()) };
    }
    let (path, anchor) = match url.split_once('#') {
        Some((p, a)) => (p, Some(a.to_string()).filter(|a| !a.is_empty())),
        None => (url, None),
    };
    // `scheme:` before any slash (mailto:, file:, ...): not a document.
    if path.split('/').next().is_some_and(|first| first.contains(':')) {
        return LinkTarget::Plain;
    }
    let file = path.rsplit(['/', '\\']).next().unwrap_or("");
    if file.is_empty() {
        return LinkTarget::Plain;
    }
    LinkTarget::Doc { file: file.to_string(), anchor }
}

// ------------------------------------------------------------- flattening

/// One run of text with a single style, for drawing.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: Option<String>,
    /// A forced line break (the text is empty).
    pub line_break: bool,
}

/// Flatten nested inline markup into styled runs.
pub fn flatten(inlines: &[Inline]) -> Vec<Span> {
    fn walk(inlines: &[Inline], bold: bool, italic: bool, link: &Option<String>, out: &mut Vec<Span>) {
        for i in inlines {
            let span = |text: &str, code: bool| Span { text: text.to_string(), bold, italic, code, link: link.clone(), line_break: false };
            match i {
                Inline::Text(t) => out.push(span(t, false)),
                Inline::Code(t) => out.push(span(t, true)),
                Inline::Strong(v) => walk(v, true, italic, link, out),
                Inline::Emph(v) => walk(v, bold, true, link, out),
                Inline::Link { text, url } => walk(text, bold, italic, &Some(url.clone()), out),
                Inline::Break => out.push(Span { text: String::new(), bold, italic, code: false, link: None, line_break: true }),
            }
        }
    }
    let mut out = Vec::new();
    walk(inlines, false, false, &None, &mut out);
    out
}

// -------------------------------------------------------------- rendering

struct Cx<'a> {
    can_navigate: &'a dyn Fn(&LinkTarget) -> bool,
    clicked: Option<LinkTarget>,
}

/// Draw `blocks`. External links open in the browser; a click on a link
/// for which `can_navigate` returns true is returned (the caller moves to
/// the target); other links are shown as plain text.
pub fn show(ui: &mut egui::Ui, blocks: &[Block], can_navigate: &dyn Fn(&LinkTarget) -> bool) -> Option<LinkTarget> {
    let mut cx = Cx { can_navigate, clicked: None };
    show_blocks(ui, blocks, &mut cx);
    cx.clicked
}

fn show_blocks(ui: &mut egui::Ui, blocks: &[Block], cx: &mut Cx<'_>) {
    for (n, block) in blocks.iter().enumerate() {
        ui.push_id(n, |ui| show_block(ui, block, cx));
        ui.add_space(6.0);
    }
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 26.0,
        2 => 21.0,
        3 => 17.0,
        _ => 15.0,
    }
}

fn show_block(ui: &mut egui::Ui, block: &Block, cx: &mut Cx<'_>) {
    match block {
        Block::Heading { level, text } => show_inlines(ui, text, Some(heading_size(*level)), true, cx),
        Block::Paragraph(text) => show_inlines(ui, text, None, false, cx),
        Block::List { ordered, start, items } => {
            for (k, item) in items.iter().enumerate() {
                ui.horizontal_top(|ui| {
                    ui.add_space(8.0);
                    let marker = if *ordered { format!("{}.", start + k as u64) } else { "\u{2022}".to_string() };
                    ui.add(egui::Label::new(marker).selectable(false));
                    ui.vertical(|ui| show_blocks_tight(ui, item, cx));
                });
            }
        }
        Block::Code { text, .. } => {
            egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(egui::Margin::same(6)).corner_radius(4.0).show(ui, |ui| {
                egui::ScrollArea::horizontal().show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(text).monospace()).wrap_mode(egui::TextWrapMode::Extend).selectable(true));
                });
            });
        }
        Block::Table { header, rows } => show_table(ui, header, rows, cx),
        Block::Quote(inner) => {
            ui.indent("quote", |ui| show_blocks(ui, inner, cx));
        }
        Block::Rule => {
            ui.separator();
        }
    }
}

/// List item content: no gap after the last block.
fn show_blocks_tight(ui: &mut egui::Ui, blocks: &[Block], cx: &mut Cx<'_>) {
    for (n, block) in blocks.iter().enumerate() {
        ui.push_id(n, |ui| show_block(ui, block, cx));
        if n + 1 < blocks.len() {
            ui.add_space(3.0);
        }
    }
}

fn show_table(ui: &mut egui::Ui, header: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>], cx: &mut Cx<'_>) {
    let columns = header.len().max(1);
    let width = (ui.available_width() / columns as f32).clamp(120.0, 420.0);
    egui::ScrollArea::horizontal().id_salt("table-scroll").show(ui, |ui| {
        egui::Grid::new("table").striped(true).num_columns(columns).spacing([12.0, 4.0]).max_col_width(width).show(ui, |ui| {
            for cell in header {
                show_inlines(ui, cell, None, true, cx);
            }
            ui.end_row();
            for row in rows {
                for cell in row {
                    show_inlines(ui, cell, None, false, cx);
                }
                ui.end_row();
            }
        });
    });
}

fn show_inlines(ui: &mut egui::Ui, inlines: &[Inline], size: Option<f32>, bold: bool, cx: &mut Cx<'_>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for span in flatten(inlines) {
            if span.line_break {
                ui.end_row();
                continue;
            }
            let mut rt = egui::RichText::new(&span.text);
            if let Some(s) = size {
                rt = rt.size(s);
            }
            if span.code {
                rt = rt.monospace().background_color(ui.visuals().extreme_bg_color);
            }
            if span.bold || bold {
                rt = rt.strong();
            }
            if span.italic {
                rt = rt.italics();
            }
            let Some(url) = &span.link else {
                ui.label(rt);
                continue;
            };
            match classify_link(url) {
                LinkTarget::External(u) => {
                    let r = ui.link(rt).on_hover_text(u.as_str());
                    if r.clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(u));
                    }
                }
                target if (cx.can_navigate)(&target) => {
                    let r = ui.link(rt).on_hover_text(url.as_str());
                    if r.clicked() {
                        cx.clicked = Some(target);
                    }
                }
                _ => {
                    ui.label(rt);
                }
            }
        }
    });
}
