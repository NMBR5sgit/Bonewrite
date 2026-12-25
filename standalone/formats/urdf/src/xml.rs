//! A small, bounded element tree over `quick-xml` events, and a writer.
//!
//! Untrusted input: element count, nesting depth and attributes per element
//! are capped; only the five predefined entities and character references
//! are resolved (a DOCTYPE never expands anything). Names keep their
//! qualified form (`xacro:macro` stays `xacro:macro`), so namespaced
//! elements that URDF/SDF do not define are never mistaken for ones they do.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

/// Hard caps for one document.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub max_elements: usize,
    pub max_depth: usize,
    pub max_attrs: usize,
}

pub(crate) const LIMITS: Limits = Limits { max_elements: 2_000_000, max_depth: 256, max_attrs: 64 };

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Elem {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<usize>,
    /// Concatenated character data directly inside this element.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Dom {
    pub elems: Vec<Elem>,
}

pub(crate) const ROOT: usize = 0;

fn start(e: &BytesStart<'_>, lim: &Limits) -> Result<Elem, String> {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    for a in e.attributes() {
        let a = a.map_err(|err| format!("<{name}>: bad attribute: {err}"))?;
        if attrs.len() >= lim.max_attrs {
            return Err(format!("<{name}> has more than {} attributes", lim.max_attrs));
        }
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let value = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|err| format!("<{name} {key}>: bad attribute value: {err}"))?.into_owned();
        attrs.push((key, value));
    }
    Ok(Elem { name, attrs, children: Vec::new(), text: String::new() })
}

/// Parse `text` into a tree whose root element is `elems[ROOT]`.
pub(crate) fn parse(text: &str, lim: &Limits) -> Result<Dom, String> {
    let mut r = Reader::from_str(text);
    {
        let c = r.config_mut();
        c.check_end_names = true;
        c.expand_empty_elements = false;
        c.allow_unmatched_ends = false;
    }
    let mut dom = Dom { elems: Vec::new() };
    let mut stack: Vec<usize> = Vec::new();
    let mut closed_root = false;
    loop {
        let ev = r.read_event().map_err(|e| format!("XML error near byte {}: {e}", r.error_position()))?;
        match ev {
            Event::Start(_) | Event::Empty(_) if stack.len() >= lim.max_depth => {
                return Err(format!("XML nesting deeper than {} elements", lim.max_depth));
            }
            Event::Start(e) => {
                let i = push(&mut dom, &e, &stack, closed_root, lim)?;
                stack.push(i);
            }
            Event::Empty(e) => {
                push(&mut dom, &e, &stack, closed_root, lim)?;
                if stack.is_empty() {
                    closed_root = true;
                }
            }
            Event::End(_) => {
                stack.pop();
                if stack.is_empty() {
                    closed_root = true;
                }
            }
            Event::Text(t) => {
                if let Some(&top) = stack.last() {
                    let s = t.decode().map_err(|e| format!("XML text is not valid UTF-8: {e}"))?;
                    dom.elems[top].text.push_str(&s);
                }
            }
            Event::CData(t) => {
                if let Some(&top) = stack.last() {
                    let s = t.decode().map_err(|e| format!("XML CDATA is not valid UTF-8: {e}"))?;
                    dom.elems[top].text.push_str(&s);
                }
            }
            Event::GeneralRef(g) => {
                let ch = if g.is_char_ref() {
                    g.resolve_char_ref().map_err(|e| format!("bad character reference: {e}"))?
                } else {
                    let name = g.decode().map_err(|e| format!("bad entity reference: {e}"))?;
                    Some(match name.as_ref() {
                        "lt" => '<',
                        "gt" => '>',
                        "amp" => '&',
                        "apos" => '\'',
                        "quot" => '"',
                        other => return Err(format!("undefined entity '&{other};' (DTD entities are not expanded)")),
                    })
                };
                if let (Some(c), Some(&top)) = (ch, stack.last()) {
                    dom.elems[top].text.push(c);
                }
            }
            Event::DocType(_) | Event::PI(_) | Event::Comment(_) | Event::Decl(_) => {}
            Event::Eof => break,
        }
    }
    if let Some(&top) = stack.last() {
        return Err(format!("XML ends inside <{}>", dom.elems[top].name));
    }
    if dom.elems.is_empty() {
        return Err("no XML root element".into());
    }
    Ok(dom)
}

fn push(dom: &mut Dom, e: &BytesStart<'_>, stack: &[usize], closed_root: bool, lim: &Limits) -> Result<usize, String> {
    if dom.elems.len() >= lim.max_elements {
        return Err(format!("more than {} XML elements", lim.max_elements));
    }
    let parent = stack.last().copied();
    if parent.is_none() && (closed_root || !dom.elems.is_empty()) {
        return Err("more than one XML root element".into());
    }
    let el = start(e, lim)?;
    let i = dom.elems.len();
    dom.elems.push(el);
    if let Some(p) = parent {
        dom.elems[p].children.push(i);
    }
    Ok(i)
}

impl Dom {
    pub fn name(&self, e: usize) -> &str {
        &self.elems[e].name
    }
    pub fn attr(&self, e: usize, key: &str) -> Option<&str> {
        self.elems[e].attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    pub fn text(&self, e: usize) -> &str {
        &self.elems[e].text
    }
    pub fn children(&self, e: usize) -> impl Iterator<Item = usize> + '_ {
        self.elems[e].children.iter().copied()
    }
    pub fn children_named<'a>(&'a self, e: usize, name: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.children(e).filter(move |&c| self.elems[c].name == name)
    }
    pub fn child(&self, e: usize, name: &str) -> Option<usize> {
        self.children_named(e, name).next()
    }
    /// Trimmed text of the first child named `name`.
    pub fn child_text(&self, e: usize, name: &str) -> Option<&str> {
        self.child(e, name).map(|c| self.text(c).trim())
    }
    /// Trimmed, non-empty text at the end of a path of child names.
    pub fn path_text(&self, e: usize, names: &[&str]) -> Option<&str> {
        let at = names.iter().try_fold(e, |at, n| self.child(at, n))?;
        Some(self.text(at).trim()).filter(|s| !s.is_empty())
    }
    /// Whether any element in the document has a name with this prefix.
    pub fn any_name_prefix(&self, prefix: &str) -> bool {
        self.elems.iter().any(|e| e.name.starts_with(prefix))
    }
    /// The element and everything below it as XML text (children after the
    /// element's own text; comments are not kept).
    pub fn to_xml(&self, e: usize) -> String {
        let mut out = String::new();
        self.write_elem(e, &mut out);
        out
    }
    fn write_elem(&self, e: usize, out: &mut String) {
        let el = &self.elems[e];
        out.push('<');
        out.push_str(&el.name);
        for (k, v) in &el.attrs {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            out.push_str(&escape(v));
            out.push('"');
        }
        let text = el.text.trim();
        if el.children.is_empty() && text.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        out.push_str(&escape(text));
        for &c in &el.children {
            self.write_elem(c, out);
        }
        out.push_str("</");
        out.push_str(&el.name);
        out.push('>');
    }
}

/// Escape text for an attribute value or character data.
pub(crate) fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            '\t' => o.push_str("&#9;"),
            '\n' => o.push_str("&#10;"),
            '\r' => o.push_str("&#13;"),
            c => o.push(c),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tree_text_entities_and_qualified_names() {
        let d = parse("<?xml version=\"1.0\"?><!-- c --><a x='1&amp;2'><b>t&lt;&#65;</b><xacro:c/><![CDATA[z]]></a>", &LIMITS).unwrap();
        assert_eq!(d.name(ROOT), "a");
        assert_eq!(d.attr(ROOT, "x"), Some("1&2"));
        assert_eq!(d.text(d.child(ROOT, "b").unwrap()), "t<A");
        assert!(d.child(ROOT, "xacro:c").is_some() && d.child(ROOT, "c").is_none());
        assert!(d.any_name_prefix("xacro:"));
        assert_eq!(d.text(ROOT), "z");
        assert_eq!(d.to_xml(ROOT), "<a x=\"1&amp;2\">z<b>t&lt;A</b><xacro:c/></a>");
    }

    #[test]
    fn rejects_hostile_and_malformed_xml() {
        let lim = Limits { max_elements: 10, max_depth: 4, max_attrs: 2 };
        assert!(parse("<a><b><c><d><e/></d></c></b></a>", &lim).unwrap_err().contains("nesting"));
        assert!(parse("<a>", &lim).unwrap_err().contains("ends inside"));
        assert!(parse("<a></b>", &lim).is_err());
        assert!(parse("<a/><b/>", &lim).unwrap_err().contains("root"));
        assert!(parse(&format!("<a>{}</a>", "<b/>".repeat(10)), &lim).unwrap_err().contains("elements"));
        assert!(parse("<a p='1' q='2' r='3'/>", &lim).unwrap_err().contains("attributes"));
        assert!(parse("<!DOCTYPE a [<!ENTITY x \"boom\">]><a>&x;</a>", &lim).unwrap_err().contains("undefined entity"));
        assert!(parse("", &lim).unwrap_err().contains("root"));
        assert!(parse("<a x='1' x='2'/>", &lim).is_err(), "duplicate attribute");
    }
}
