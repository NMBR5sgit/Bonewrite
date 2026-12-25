//! ClassicVRML (ISO/IEC 19776-2, `.x3dv`) and VRML97 (ISO/IEC 14772-1,
//! `.wrl`) front end: a tokenizer and a parser for the node / field /
//! `DEF` / `USE` subset into a [`Doc`].
//!
//! The text encodings carry no field types, so a field value is classified
//! by its first token: `[` opens a multiple value (nodes or plain values,
//! told apart by the first item), a quoted string is an SFString, `TRUE` /
//! `FALSE` an SFBool, a number starts a run of numbers (SFVec3f,
//! SFRotation, ...), and `DEF` / `USE` / `NULL` / `Type {` a node. That is
//! unambiguous because field names are identifiers, which never start with
//! a digit or a sign. `PROTO`, `EXTERNPROTO`, `IMPORT`, `EXPORT` and
//! `Script` bodies are skipped by bracket matching (and counted); `ROUTE`s
//! are kept for the animation mapping; `IS` connections are skipped.

use crate::tree::{Doc, El, Encoding, Limits, Route, Unit, Val, parse_number};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    LBracket,
    RBracket,
    Str(String),
    /// Identifier, keyword or number, as written.
    Word(String),
}

/// Split ClassicVRML text into tokens. Commas are white space; `#` starts
/// a comment to the end of the line.
fn tokenize(text: &str, lim: &Limits) -> Result<Vec<Tok>, String> {
    let mut out = Vec::new();
    let mut it = text.char_indices().peekable();
    // Generous: about one token per two input bytes at most, plus slack.
    let cap = lim.max_elements.saturating_mul(64);
    while let Some(&(_, c)) = it.peek() {
        if out.len() > cap {
            return Err(format!("more than {cap} tokens"));
        }
        match c {
            c if c.is_whitespace() || c == ',' => {
                it.next();
            }
            '#' => {
                for (_, c) in it.by_ref() {
                    if c == '\n' || c == '\r' {
                        break;
                    }
                }
            }
            '{' | '}' | '[' | ']' => {
                it.next();
                out.push(match c {
                    '{' => Tok::Open,
                    '}' => Tok::Close,
                    '[' => Tok::LBracket,
                    _ => Tok::RBracket,
                });
            }
            '"' => {
                let (start, _) = it.next().expect("peeked");
                let mut s = String::new();
                let mut closed = false;
                while let Some((_, c)) = it.next() {
                    match c {
                        '\\' => {
                            if let Some((_, n)) = it.next() {
                                s.push(n);
                            }
                        }
                        '"' => {
                            closed = true;
                            break;
                        }
                        c => s.push(c),
                    }
                }
                if !closed {
                    return Err(format!("unterminated string starting at byte {start}"));
                }
                out.push(Tok::Str(s));
            }
            _ => {
                let mut w = String::new();
                while let Some(&(_, c)) = it.peek() {
                    if c.is_whitespace() || matches!(c, ',' | '{' | '}' | '[' | ']' | '"' | '#') {
                        break;
                    }
                    w.push(c);
                    it.next();
                }
                out.push(Tok::Word(w));
            }
        }
    }
    Ok(out)
}

fn is_number(w: &str) -> bool {
    w.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+' || c == '.') && parse_number(w).is_some()
}

struct P<'a> {
    toks: Vec<Tok>,
    at: usize,
    doc: Doc,
    lim: &'a Limits,
}

impl P<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }
    fn peek2(&self) -> Option<&Tok> {
        self.toks.get(self.at + 1)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        if t.is_some() {
            self.at += 1;
        }
        t
    }
    fn word(&mut self, what: &str) -> Result<String, String> {
        match self.next() {
            Some(Tok::Word(w)) => Ok(w),
            other => Err(format!("expected {what}, found {}", show(other.as_ref()))),
        }
    }
    fn expect(&mut self, t: Tok) -> Result<(), String> {
        match self.next() {
            Some(x) if x == t => Ok(()),
            other => Err(format!("expected {}, found {}", show(Some(&t)), show(other.as_ref()))),
        }
    }

    /// Skip one balanced `{...}` or `[...]` group (the opener is next).
    fn skip_group(&mut self) -> Result<(), String> {
        let mut depth = 0usize;
        loop {
            match self.next() {
                Some(Tok::Open | Tok::LBracket) => depth += 1,
                Some(Tok::Close | Tok::RBracket) => {
                    depth = depth.checked_sub(1).ok_or("unbalanced brackets")?;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                Some(_) => {
                    if depth == 0 {
                        return Ok(());
                    }
                }
                None => return Err("the file ends inside a bracketed block".into()),
            }
        }
    }

    /// `PROTO name [ interface ] { body }` / `EXTERNPROTO name [ interface ] url`.
    fn proto(&mut self, external: bool) -> Result<(), String> {
        let name = self.word("a prototype name")?;
        self.doc.protos.insert(name);
        if !matches!(self.peek(), Some(Tok::LBracket)) {
            return Err("expected '[' after the prototype name".into());
        }
        self.skip_group()?;
        if external {
            // The URL: one string or a bracketed list.
            match self.peek() {
                Some(Tok::LBracket) => self.skip_group()?,
                Some(Tok::Str(_)) => {
                    self.next();
                }
                other => return Err(format!("expected the EXTERNPROTO URL, found {}", show(other))),
            }
            self.doc.skip("EXTERNPROTO declaration");
        } else {
            if !matches!(self.peek(), Some(Tok::Open)) {
                return Err("expected '{' to open the PROTO body".into());
            }
            self.skip_group()?;
            self.doc.skip("PROTO declaration");
        }
        Ok(())
    }

    fn route(&mut self) -> Result<(), String> {
        let from = self.word("ROUTE source")?;
        let to_kw = self.word("TO")?;
        if to_kw != "TO" {
            return Err(format!("expected TO in ROUTE, found '{to_kw}'"));
        }
        let to = self.word("ROUTE destination")?;
        let split = |s: &str| s.rsplit_once('.').map(|(a, b)| (a.to_string(), b.to_string()));
        match (split(&from), split(&to)) {
            (Some((fnode, ffield)), Some((tnode, tfield))) => {
                self.doc.routes.push(Route { from_node: fnode, from_field: ffield, to_node: tnode, to_field: tfield });
                Ok(())
            }
            _ => Err(format!("ROUTE {from} TO {to}: expected node.field on both sides")),
        }
    }

    /// Statements allowed among nodes (file level and inside node bodies).
    /// Returns true when one was consumed.
    fn statement(&mut self, w: &str) -> Result<bool, String> {
        match w {
            "PROTO" => {
                self.next();
                self.proto(false)?;
            }
            "EXTERNPROTO" => {
                self.next();
                self.proto(true)?;
            }
            "ROUTE" => {
                self.next();
                self.route()?;
            }
            "IMPORT" => {
                // IMPORT inline.exported [AS name]
                self.next();
                self.word("IMPORT name")?;
                if matches!(self.peek(), Some(Tok::Word(a)) if a == "AS") {
                    self.next();
                    self.word("IMPORT alias")?;
                }
                self.doc.skip("IMPORT statement");
            }
            "EXPORT" => {
                self.next();
                self.word("EXPORT name")?;
                if matches!(self.peek(), Some(Tok::Word(a)) if a == "AS") {
                    self.next();
                    self.word("EXPORT alias")?;
                }
                self.doc.skip("EXPORT statement");
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// One node (`DEF n Type {..}`, `USE n`, `Type {..}`); `None` for NULL.
    fn node(&mut self, parent: usize, field: Option<&str>, depth: usize) -> Result<Option<usize>, String> {
        if depth >= self.lim.max_depth {
            return Err(format!("nodes nested deeper than {}", self.lim.max_depth));
        }
        let first = self.word("a node")?;
        let mut el;
        match first.as_str() {
            "NULL" => return Ok(None),
            "USE" => {
                let n = self.word("a USE name")?;
                el = El::new("USE");
                el.attrs.push(("USE".into(), Val::Text(n)));
                el.field = field.map(str::to_string);
                let i = self.doc.push(el, self.lim)?;
                self.doc.bind_def_use(i);
                // Give the USE element the type of its target.
                if let Some(t) = self.doc.els[i].use_of {
                    self.doc.els[i].name = self.doc.els[t].name.clone();
                }
                self.doc.els[parent].children.push(i);
                return Ok(Some(i));
            }
            _ => {}
        }
        let (def, ty) = if first == "DEF" { (Some(self.word("a DEF name")?), self.word("a node type")?) } else { (None, first) };
        if is_number(&ty) || ty.contains('.') {
            return Err(format!("'{ty}' is not a node type"));
        }
        el = El::new(ty.clone());
        el.field = field.map(str::to_string);
        if let Some(d) = def {
            el.attrs.push(("DEF".into(), Val::Text(d)));
        }
        let i = self.doc.push(el, self.lim)?;
        self.doc.bind_def_use(i);
        self.doc.els[parent].children.push(i);
        if !matches!(self.peek(), Some(Tok::Open)) {
            return Err(format!("expected '{{' after node type {ty}, found {}", show(self.peek())));
        }
        if matches!(ty.as_str(), "Script" | "ShaderProgram" | "ShaderPart" | "PackagedShader") {
            self.skip_group()?;
            return Ok(Some(i));
        }
        self.expect(Tok::Open)?;
        loop {
            match self.peek() {
                Some(Tok::Close) => {
                    self.next();
                    break;
                }
                None => return Err(format!("the file ends inside node {ty}")),
                Some(Tok::Word(w)) => {
                    let w = w.clone();
                    if self.statement(&w)? {
                        continue;
                    }
                    self.next();
                    self.field(i, &w, depth)?;
                }
                Some(other) => return Err(format!("expected a field name in {ty}, found {}", show(Some(other)))),
            }
        }
        Ok(Some(i))
    }

    fn starts_node(&self) -> bool {
        match (self.peek(), self.peek2()) {
            (Some(Tok::Word(w)), _) if matches!(w.as_str(), "DEF" | "USE" | "NULL") => true,
            (Some(Tok::Word(w)), Some(Tok::Open)) => !is_number(w),
            _ => false,
        }
    }

    /// The value of field `name` of element `el`.
    fn field(&mut self, el: usize, name: &str, depth: usize) -> Result<(), String> {
        let set = |p: &mut Self, v: Val| -> Result<(), String> {
            if p.doc.els[el].attrs.len() >= p.lim.max_attrs {
                return Err(format!("{} has more than {} fields", p.doc.els[el].name, p.lim.max_attrs));
            }
            p.doc.els[el].attrs.push((name.to_string(), v));
            Ok(())
        };
        match self.peek() {
            Some(Tok::Word(w)) if w == "IS" => {
                self.next();
                self.word("an IS field")?;
                self.doc.skip("IS statement");
                Ok(())
            }
            Some(Tok::LBracket) => {
                self.next();
                if matches!(self.peek(), Some(Tok::RBracket)) {
                    self.next();
                    return set(self, Val::Text(String::new()));
                }
                if self.starts_node() {
                    loop {
                        match self.peek() {
                            Some(Tok::RBracket) => {
                                self.next();
                                return Ok(());
                            }
                            Some(Tok::Word(w)) => {
                                let w = w.clone();
                                if self.statement(&w)? {
                                    continue;
                                }
                                self.node(el, Some(name), depth + 1)?;
                            }
                            other => return Err(format!("{name}: expected a node, found {}", show(other))),
                        }
                    }
                }
                let (mut words, mut strs) = (Vec::new(), Vec::new());
                loop {
                    match self.next() {
                        Some(Tok::RBracket) => break,
                        Some(Tok::Word(w)) => words.push(w),
                        Some(Tok::Str(s)) => strs.push(s),
                        other => return Err(format!("{name}: unexpected {} in a value list", show(other.as_ref()))),
                    }
                }
                if !strs.is_empty() && words.is_empty() { set(self, Val::Strs(strs)) } else { set(self, Val::Text(words.join(" "))) }
            }
            Some(Tok::Str(_)) => {
                let Some(Tok::Str(s)) = self.next() else { unreachable!("peeked a string") };
                set(self, Val::Strs(vec![s]))
            }
            Some(Tok::Word(w)) if w == "TRUE" || w == "FALSE" => {
                let w = w.clone();
                self.next();
                set(self, Val::Text(w))
            }
            Some(Tok::Word(w)) if is_number(w) => {
                let mut words = Vec::new();
                while let Some(Tok::Word(w)) = self.peek() {
                    if !is_number(w) {
                        break;
                    }
                    words.push(w.clone());
                    self.next();
                }
                set(self, Val::Text(words.join(" ")))
            }
            Some(Tok::Word(_)) if self.starts_node() => {
                self.node(el, Some(name), depth + 1)?;
                Ok(())
            }
            other => Err(format!("{name}: unexpected {}", show(other))),
        }
    }
}

fn show(t: Option<&Tok>) -> String {
    match t {
        None => "the end of the file".into(),
        Some(Tok::Open) => "'{'".into(),
        Some(Tok::Close) => "'}'".into(),
        Some(Tok::LBracket) => "'['".into(),
        Some(Tok::RBracket) => "']'".into(),
        Some(Tok::Str(s)) => format!("string \"{}\"", s.chars().take(30).collect::<String>()),
        Some(Tok::Word(w)) => format!("'{}'", w.chars().take(30).collect::<String>()),
    }
}

/// The header line, `#X3D V3.3 utf8` or `#VRML V2.0 utf8`.
pub(crate) fn header(text: &str) -> Option<(Encoding, String)> {
    let line = text.lines().next()?.trim();
    let mut parts = line.split_whitespace();
    let tag = parts.next()?;
    let ver = parts.next()?.strip_prefix('V')?.to_string();
    match tag {
        "#X3D" => Some((Encoding::Classic, ver)),
        "#VRML" => Some((Encoding::Vrml97, ver)),
        _ => None,
    }
}

/// Parse a ClassicVRML or VRML97 file (with its header line).
pub(crate) fn parse(text: &str, lim: &Limits) -> Result<Doc, String> {
    let (encoding, version) = header(text).ok_or("no '#X3D V3.x' or '#VRML V2.0' header line")?;
    if encoding == Encoding::Vrml97 && !version.starts_with('2') {
        return Err(format!("VRML {version} is not supported (only VRML97, 'V2.0')"));
    }
    let mut p = P { toks: tokenize(text, lim)?, at: 0, doc: Doc::new(encoding), lim };
    p.doc.version = version;
    let scene = p.doc.scene;
    while let Some(t) = p.peek() {
        let Tok::Word(w) = t else { return Err(format!("unexpected {} at file level", show(Some(t)))) };
        let w = w.clone();
        if p.statement(&w)? {
            continue;
        }
        match w.as_str() {
            "PROFILE" => {
                p.next();
                p.doc.profile = p.word("a profile name")?;
            }
            "COMPONENT" => {
                p.next();
                p.word("a component")?;
                // `COMPONENT name:level` or `COMPONENT name : level`.
                if matches!(p.peek(), Some(Tok::Word(c)) if c == ":") {
                    p.next();
                    p.word("a component level")?;
                }
            }
            "UNIT" => {
                p.next();
                let category = p.word("a UNIT category")?;
                let name = p.word("a UNIT name")?;
                let f = p.word("a UNIT conversion factor")?;
                let factor = parse_number(&f).ok_or_else(|| format!("UNIT {category} {name}: '{f}' is not a number"))?;
                p.doc.units.push(Unit { category, name, factor });
            }
            "META" => {
                p.next();
                match (p.next(), p.next()) {
                    (Some(Tok::Str(k)), Some(Tok::Str(v))) => p.doc.meta.push((k, v)),
                    _ => return Err("META expects two strings".into()),
                }
            }
            _ => {
                p.node(scene, Some("children"), 0)?;
            }
        }
    }
    Ok(p.doc)
}

/// [`parse`] with the default limits.
#[cfg(test)]
pub(crate) fn parse_default(text: &str) -> Result<Doc, String> {
    parse(text, &crate::tree::LIMITS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_nodes_fields_def_use() {
        let d = parse_default(
            "#X3D V3.3 utf8\nPROFILE Interchange\nCOMPONENT HAnim:1\nUNIT length centimetre 0.01\nMETA \"title\" \"t\"\n\
             PROTO P [ field SFVec3f x 0 0 0 ] { Group { children [ DEF Hidden Shape {} ] } }\n\
             DEF T Transform { translation 1 2 3 # comment\n rotation 0,1,0 1.57 children [ DEF S Shape { geometry Box { size 1 2 3 } appearance Appearance { texture ImageTexture { url [ \"a.png\" \"b\\\"c.png\" ] repeatS FALSE } } } ] }\n\
             Transform { children USE S }\n\
             Script { field SFNode n USE T url \"javascript: function f() { return [1]; }\" }\n\
             ROUTE A.fraction_changed TO B.set_fraction\n",
        )
        .unwrap();
        assert_eq!(d.encoding, Encoding::Classic);
        assert_eq!((d.version.as_str(), d.profile.as_str()), ("3.3", "Interchange"));
        assert_eq!(d.units[0].factor, 0.01);
        assert_eq!(d.meta, vec![("title".to_string(), "t".to_string())]);
        assert!(d.protos.contains("P"));
        assert!(!d.defs.contains_key("Hidden"));
        let top = d.children(d.scene).to_vec();
        assert_eq!(top.len(), 3);
        assert_eq!(d.nums(top[0], "translation").unwrap().unwrap(), vec![1.0, 2.0, 3.0]);
        assert_eq!(d.nums(top[0], "rotation").unwrap().unwrap(), vec![0.0, 1.0, 0.0, 1.57]);
        let s = d.children(top[0])[0];
        assert_eq!(d.name(s), "Shape");
        let u = d.children(top[1])[0];
        assert_eq!(d.target(u), s);
        assert_eq!(d.name(u), "Shape");
        let kids = d.children(s).to_vec();
        assert_eq!(d.els[kids[0]].field.as_deref(), Some("geometry"));
        let tex = d.children(kids[1])[0];
        assert_eq!(d.mf_strings(tex, "url"), vec!["a.png".to_string(), "b\"c.png".to_string()]);
        assert_eq!(d.boolean(tex, "repeatS").unwrap(), Some(false));
        assert_eq!(
            d.routes,
            vec![Route { from_node: "A".into(), from_field: "fraction_changed".into(), to_node: "B".into(), to_field: "set_fraction".into() }]
        );
    }

    #[test]
    fn vrml97_and_errors() {
        let d = parse_default("#VRML V2.0 utf8\nShape { geometry Sphere { radius 2 } }\n").unwrap();
        assert_eq!(d.encoding, Encoding::Vrml97);
        assert!(parse_default("#VRML V1.0 ascii\nSeparator { }").unwrap_err().contains("not supported"));
        assert!(parse_default("Shape {}").is_err());
        assert!(parse_default("#X3D V3.3 utf8\nShape { geometry Box { size 1 2 3 }").unwrap_err().contains("ends inside"));
        assert!(parse_default("#X3D V3.3 utf8\nShape { url \"x }").unwrap_err().contains("unterminated"));
        let lim = Limits { max_elements: 1_000, max_depth: 4, max_attrs: 8 };
        let deep = format!("#X3D V3.3 utf8\n{}{}", "Group { children [ ".repeat(10), "] } ".repeat(10));
        assert!(parse(&deep, &lim).unwrap_err().contains("deeper"));
    }
}
