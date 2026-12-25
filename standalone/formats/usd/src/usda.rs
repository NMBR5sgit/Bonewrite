//! USDA text: a tokenizer and parser into a small layer model ([`Layer`],
//! [`Prim`], [`Prop`], [`Value`]) and the value formatting the writer uses.
//!
//! The grammar follows the Sdf text format as OpenUSD writes it: a
//! `#usda 1.0` header, layer metadata in parentheses, prim specs
//! (`def`/`over`/`class`, optional type name, quoted name, metadata,
//! body), attributes (`custom`, `uniform`, type, `[]`, `.connect`,
//! `.timeSamples`), relationships, list-op prefixes (`prepend`, `append`,
//! `add`, `delete`, `reorder`), variant sets and `#`, `//` and `/* */`
//! comments. Values stay untyped until the reader asks for a type, so an
//! unknown attribute type never stops a parse. Recursion is bounded by
//! [`MAX_DEPTH`] and every loop consumes input, so broken input fails with
//! an error instead of a panic or a hang.

use std::fmt::Write as _;

/// Deepest nesting of prims, values and dictionaries accepted.
pub const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    /// Integer or float literal; `int` is true when it had no `.`/exponent.
    Num(f64, bool),
    Str(String),
    /// A bare identifier (`true`, `inf`, a type name...).
    Ident(String),
    Asset(String),
    Path(String),
    /// `@asset@</Prim>` (reference or payload); either part may be empty.
    Ref(String, String),
    Tuple(Vec<Value>),
    List(Vec<Value>),
    /// `{ type key = value ... }`; the type is kept as written.
    Dict(Vec<DictEntry>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DictEntry {
    pub ty: String,
    pub key: String,
    pub value: Value,
}

/// One metadata entry, with its list-op prefix (`prepend`, ...) if any.
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub op: String,
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spec {
    Def,
    Over,
    Class,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Prop {
    pub name: String,
    pub is_rel: bool,
    /// Attribute type as written (`float3`, `token`...); empty for a rel.
    pub ty: String,
    pub array: bool,
    pub uniform: bool,
    pub custom: bool,
    pub default: Option<Value>,
    pub samples: Option<Vec<(f64, Value)>>,
    pub connect: Option<Value>,
    /// Relationship targets (a path or a list of paths).
    pub targets: Option<Value>,
    pub meta: Vec<Meta>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantSet {
    pub name: String,
    pub variants: Vec<(String, Prim)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prim {
    pub spec: Spec,
    pub ty: String,
    pub name: String,
    pub meta: Vec<Meta>,
    pub props: Vec<Prop>,
    pub children: Vec<Prim>,
    pub variant_sets: Vec<VariantSet>,
}

impl Prim {
    pub fn new(spec: Spec, ty: &str, name: &str) -> Self {
        Prim { spec, ty: ty.into(), name: name.into(), meta: vec![], props: vec![], children: vec![], variant_sets: vec![] }
    }
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }
    pub fn meta(&self, key: &str) -> Option<&Value> {
        meta_get(&self.meta, key)
    }
    pub fn child(&self, name: &str) -> Option<&Prim> {
        self.children.iter().find(|c| c.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layer {
    pub meta: Vec<Meta>,
    pub prims: Vec<Prim>,
}

impl Layer {
    pub fn meta(&self, key: &str) -> Option<&Value> {
        meta_get(&self.meta, key)
    }
}

/// The value of `key` without a list-op, else the last list-op entry.
pub fn meta_get<'a>(meta: &'a [Meta], key: &str) -> Option<&'a Value> {
    meta.iter().rev().find(|m| m.key == key && m.op.is_empty()).or_else(|| meta.iter().rev().find(|m| m.key == key)).map(|m| &m.value)
}

impl Value {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Num(v, _) => Some(*v),
            Value::Ident(s) => match s.as_str() {
                "inf" => Some(f64::INFINITY),
                "-inf" => Some(f64::NEG_INFINITY),
                "nan" => Some(f64::NAN),
                "true" => Some(1.0),
                "false" => Some(0.0),
                _ => None,
            },
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Ident(s) if s == "true" => Some(true),
            Value::Ident(s) if s == "false" => Some(false),
            Value::Num(v, _) => Some(*v != 0.0),
            _ => None,
        }
    }
    /// String, token or identifier text.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Ident(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_path(&self) -> Option<&str> {
        match self {
            Value::Path(p) => Some(p),
            Value::Ref(a, p) if a.is_empty() => Some(p),
            _ => None,
        }
    }
    /// Every number, flattening tuples and lists in order.
    pub fn floats(&self) -> Option<Vec<f64>> {
        let mut out = Vec::new();
        fn walk(v: &Value, out: &mut Vec<f64>) -> bool {
            match v {
                Value::Tuple(xs) | Value::List(xs) => xs.iter().all(|x| walk(x, out)),
                x => x.as_f64().map(|f| out.push(f)).is_some(),
            }
        }
        walk(self, &mut out).then_some(out)
    }
    /// Elements of a list (a single non-list value is a one-element list).
    pub fn items(&self) -> Vec<&Value> {
        match self {
            Value::List(xs) => xs.iter().collect(),
            Value::None => vec![],
            v => vec![v],
        }
    }
    pub fn strings(&self) -> Vec<String> {
        self.items().into_iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
    }
    pub fn paths(&self) -> Vec<String> {
        self.items().into_iter().filter_map(|v| v.as_path().map(str::to_string)).collect()
    }
    pub fn dict_get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(es) => es.iter().rev().find(|e| e.key == key).map(|e| &e.value),
            _ => None,
        }
    }
}

// ------------------------------------------------------------------ lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(f64, bool),
    Str(String),
    Asset(String),
    Path(String),
    Punct(u8),
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
    line: usize,
}

fn ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}
fn ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

impl<'a> Lexer<'a> {
    fn err(&self, msg: &str) -> String {
        format!("line {}: {msg}", self.line)
    }
    fn skip_ws(&mut self) {
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c == b'\n' {
                self.line += 1;
                self.i += 1;
            } else if c.is_ascii_whitespace() {
                self.i += 1;
            } else if c == b'#' || (c == b'/' && self.s.get(self.i + 1) == Some(&b'/')) {
                while self.i < self.s.len() && self.s[self.i] != b'\n' {
                    self.i += 1;
                }
            } else if c == b'/' && self.s.get(self.i + 1) == Some(&b'*') {
                self.i += 2;
                while self.i < self.s.len() && !(self.s[self.i] == b'*' && self.s.get(self.i + 1) == Some(&b'/')) {
                    if self.s[self.i] == b'\n' {
                        self.line += 1;
                    }
                    self.i += 1;
                }
                self.i = (self.i + 2).min(self.s.len());
            } else {
                break;
            }
        }
    }

    fn next(&mut self) -> Result<Option<Tok>, String> {
        self.skip_ws();
        let Some(&c) = self.s.get(self.i) else { return Ok(None) };
        if ident_start(c) {
            let st = self.i;
            while self.i < self.s.len() {
                let d = self.s[self.i];
                if ident_char(d) || (d == b':' && self.s.get(self.i + 1).is_some_and(|&n| ident_start(n))) {
                    self.i += 1;
                } else {
                    break;
                }
            }
            return Ok(Some(Tok::Ident(String::from_utf8_lossy(&self.s[st..self.i]).into_owned())));
        }
        let next = self.s.get(self.i + 1).copied().unwrap_or(0);
        if c.is_ascii_digit()
            || (c == b'.' && next.is_ascii_digit())
            || ((c == b'-' || c == b'+') && (next.is_ascii_digit() || matches!(next, b'.' | b'i' | b'n')))
        {
            return self.number().map(Some);
        }
        match c {
            b'"' | b'\'' => self.string(c).map(|s| Some(Tok::Str(s))),
            b'@' => self.asset().map(|s| Some(Tok::Asset(s))),
            b'<' => {
                let st = self.i + 1;
                let end = self.s[st..].iter().position(|&b| b == b'>' || b == b'\n').map(|p| st + p);
                match end {
                    Some(e) if self.s[e] == b'>' => {
                        self.i = e + 1;
                        Ok(Some(Tok::Path(String::from_utf8_lossy(&self.s[st..e]).trim().to_string())))
                    }
                    _ => Err(self.err("unterminated path")),
                }
            }
            b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'=' | b',' | b';' | b':' | b'.' | b'&' => {
                self.i += 1;
                Ok(Some(Tok::Punct(c)))
            }
            _ => Err(self.err(&format!("unexpected character '{}'", c as char))),
        }
    }

    fn number(&mut self) -> Result<Tok, String> {
        let st = self.i;
        let mut neg = false;
        if matches!(self.s[self.i], b'-' | b'+') {
            neg = self.s[self.i] == b'-';
            self.i += 1;
        }
        // -inf / -nan
        for (word, v) in [(&b"inf"[..], f64::INFINITY), (&b"nan"[..], f64::NAN)] {
            if self.s[self.i..].starts_with(word) && !self.s.get(self.i + word.len()).is_some_and(|&c| ident_char(c)) {
                self.i += word.len();
                return Ok(Tok::Num(if neg { -v } else { v }, false));
            }
        }
        let mut int = true;
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c.is_ascii_digit() {
                self.i += 1;
            } else if c == b'.' && self.s.get(self.i + 1).is_none_or(|d| d.is_ascii_digit() || !ident_start(*d)) {
                int = false;
                self.i += 1;
            } else if (c == b'e' || c == b'E') && self.s.get(self.i + 1).is_some_and(|d| d.is_ascii_digit() || *d == b'-' || *d == b'+') {
                int = false;
                self.i += 2;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.s[st..self.i]).map_err(|_| self.err("bad number"))?;
        text.parse::<f64>().map(|v| Tok::Num(v, int)).map_err(|_| self.err(&format!("bad number '{text}'")))
    }

    fn string(&mut self, q: u8) -> Result<String, String> {
        let triple = self.s[self.i..].starts_with(&[q, q, q]);
        self.i += if triple { 3 } else { 1 };
        let mut out = Vec::new();
        loop {
            let Some(&c) = self.s.get(self.i) else { return Err(self.err("unterminated string")) };
            if triple && self.s[self.i..].starts_with(&[q, q, q]) {
                self.i += 3;
                break;
            }
            if !triple && c == q {
                self.i += 1;
                break;
            }
            if c == b'\n' {
                if !triple {
                    return Err(self.err("newline in string"));
                }
                self.line += 1;
            }
            if c == b'\\' {
                let e = *self.s.get(self.i + 1).ok_or_else(|| self.err("unterminated string"))?;
                self.i += 2;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'x' => {
                        let h: String = self.s[self.i..].iter().take(2).take_while(|c| c.is_ascii_hexdigit()).map(|&c| c as char).collect();
                        self.i += h.len();
                        out.push(u8::from_str_radix(&h, 16).map_err(|_| self.err("bad \\x escape"))?);
                    }
                    b'0'..=b'7' => {
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            match self.s.get(self.i) {
                                Some(&d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    self.i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push((v & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
                continue;
            }
            out.push(c);
            self.i += 1;
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn asset(&mut self) -> Result<String, String> {
        if self.s[self.i..].starts_with(b"@@@") {
            let st = self.i + 3;
            let mut j = st;
            let mut out = Vec::new();
            while j < self.s.len() {
                if self.s[j..].starts_with(b"\\@@@") {
                    out.extend_from_slice(b"@@@");
                    j += 4;
                } else if self.s[j..].starts_with(b"@@@") {
                    self.i = j + 3;
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                } else {
                    out.push(self.s[j]);
                    j += 1;
                }
            }
            return Err(self.err("unterminated asset path"));
        }
        let st = self.i + 1;
        match self.s[st..].iter().position(|&b| b == b'@' || b == b'\n') {
            Some(p) if self.s[st + p] == b'@' => {
                self.i = st + p + 1;
                Ok(String::from_utf8_lossy(&self.s[st..st + p]).into_owned())
            }
            _ => Err(self.err("unterminated asset path")),
        }
    }
}

// ------------------------------------------------------------------ parser

struct Parser<'a> {
    lx: Lexer<'a>,
    peeked: Option<Option<Tok>>,
    depth: usize,
}

const LIST_OPS: [&str; 5] = ["prepend", "append", "add", "delete", "reorder"];

impl<'a> Parser<'a> {
    fn err(&self, msg: &str) -> String {
        self.lx.err(msg)
    }
    fn peek(&mut self) -> Result<Option<&Tok>, String> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lx.next()?);
        }
        Ok(self.peeked.as_ref().and_then(Option::as_ref))
    }
    fn bump(&mut self) -> Result<Option<Tok>, String> {
        match self.peeked.take() {
            Some(t) => Ok(t),
            None => self.lx.next(),
        }
    }
    fn is_punct(&mut self, c: u8) -> Result<bool, String> {
        Ok(matches!(self.peek()?, Some(Tok::Punct(p)) if *p == c))
    }
    fn eat(&mut self, c: u8) -> Result<bool, String> {
        if self.is_punct(c)? {
            self.bump()?;
            return Ok(true);
        }
        Ok(false)
    }
    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.eat(c)? { Ok(()) } else { Err(self.err(&format!("expected '{}'", c as char))) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.bump()? {
            Some(Tok::Ident(s)) => Ok(s),
            Some(Tok::Str(s)) => Ok(s),
            t => Err(self.err(&format!("expected a name, found {t:?}"))),
        }
    }
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { Err(self.err("nesting too deep")) } else { Ok(()) }
    }

    fn value(&mut self) -> Result<Value, String> {
        self.enter()?;
        let v = self.value_inner();
        self.depth -= 1;
        v
    }

    fn value_inner(&mut self) -> Result<Value, String> {
        let v = match self.bump()? {
            Some(Tok::Num(v, i)) => Value::Num(v, i),
            Some(Tok::Str(s)) => Value::Str(s),
            Some(Tok::Ident(s)) if s == "None" => Value::None,
            Some(Tok::Ident(s)) => Value::Ident(s),
            Some(Tok::Path(p)) => Value::Path(p),
            Some(Tok::Asset(a)) => {
                if let Some(Tok::Path(_)) = self.peek()? {
                    let Some(Tok::Path(p)) = self.bump()? else { unreachable!("peeked a path") };
                    Value::Ref(a, p)
                } else {
                    Value::Asset(a)
                }
            }
            Some(Tok::Punct(b'(')) => Value::Tuple(self.seq(b')')?),
            Some(Tok::Punct(b'[')) => Value::List(self.seq(b']')?),
            Some(Tok::Punct(b'{')) => self.dict()?,
            t => return Err(self.err(&format!("expected a value, found {t:?}"))),
        };
        // Layer offset / reference metadata after an asset: `(offset = 1; scale = 2)`.
        if matches!(v, Value::Asset(_) | Value::Ref(..)) && self.is_punct(b'(')? {
            self.bump()?;
            self.skip_balanced(b'(', b')')?;
        }
        Ok(v)
    }

    fn seq(&mut self, close: u8) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        loop {
            if self.eat(close)? {
                return Ok(out);
            }
            out.push(self.value()?);
            if !self.eat(b',')? {
                self.expect(close)?;
                return Ok(out);
            }
        }
    }

    /// `{ type key = value ... }`, or an untyped `{ key: value, ... }` map.
    fn dict(&mut self) -> Result<Value, String> {
        let mut out = Vec::new();
        loop {
            if self.eat(b'}')? {
                return Ok(Value::Dict(out));
            }
            if self.eat(b';')? || self.eat(b',')? {
                continue;
            }
            let first = self.dict_key()?;
            if self.eat(b':')? {
                let value = self.value()?;
                out.push(DictEntry { ty: String::new(), key: first, value });
                continue;
            }
            let mut ty = first;
            if self.eat(b'[')? {
                self.expect(b']')?;
                ty.push_str("[]");
            }
            let key = self.dict_key()?;
            self.expect(b'=')?;
            let value = self.value()?;
            out.push(DictEntry { ty, key, value });
        }
    }

    fn dict_key(&mut self) -> Result<String, String> {
        match self.bump()? {
            Some(Tok::Ident(s)) | Some(Tok::Str(s)) => Ok(s),
            Some(Tok::Num(v, _)) => Ok(format!("{v}")),
            t => Err(self.err(&format!("expected a dictionary key, found {t:?}"))),
        }
    }

    fn skip_balanced(&mut self, open: u8, close: u8) -> Result<(), String> {
        let mut depth = 1usize;
        while depth > 0 {
            match self.bump()? {
                Some(Tok::Punct(c)) if c == open => depth += 1,
                Some(Tok::Punct(c)) if c == close => depth -= 1,
                Some(_) => {}
                None => return Err(self.err("unbalanced brackets")),
            }
        }
        Ok(())
    }

    /// `( entries )` after `(` was consumed.
    fn metadata(&mut self) -> Result<Vec<Meta>, String> {
        let mut out = Vec::new();
        loop {
            if self.eat(b')')? {
                return Ok(out);
            }
            if self.eat(b';')? {
                continue;
            }
            match self.bump()? {
                Some(Tok::Str(doc)) => out.push(Meta { op: String::new(), key: "doc".into(), value: Value::Str(doc) }),
                Some(Tok::Ident(mut key)) => {
                    let mut op = String::new();
                    if LIST_OPS.contains(&key.as_str()) && matches!(self.peek()?, Some(Tok::Ident(_))) {
                        op = key;
                        key = self.ident()?;
                    }
                    if self.eat(b'=')? {
                        let value = self.value()?;
                        out.push(Meta { op, key, value });
                    } else {
                        out.push(Meta { op, key, value: Value::None });
                    }
                }
                t => return Err(self.err(&format!("bad metadata entry {t:?}"))),
            }
        }
    }

    fn prim(&mut self, spec: Spec) -> Result<Prim, String> {
        self.enter()?;
        let mut ty = String::new();
        let name = loop {
            match self.bump()? {
                Some(Tok::Str(n)) => break n,
                Some(Tok::Ident(t)) => {
                    ty = t;
                }
                t => return Err(self.err(&format!("expected a prim name, found {t:?}"))),
            }
        };
        let mut p = Prim::new(spec, &ty, &name);
        if self.eat(b'(')? {
            p.meta = self.metadata()?;
        }
        self.expect(b'{')?;
        self.body(&mut p)?;
        self.depth -= 1;
        Ok(p)
    }

    /// Prim body after `{`, up to and including `}`.
    fn body(&mut self, p: &mut Prim) -> Result<(), String> {
        loop {
            if self.eat(b'}')? {
                return Ok(());
            }
            if self.eat(b';')? {
                continue;
            }
            let word = match self.bump()? {
                Some(Tok::Ident(w)) => w,
                None => return Err(self.err("unexpected end of file in a prim body")),
                t => return Err(self.err(&format!("unexpected {t:?} in a prim body"))),
            };
            match word.as_str() {
                "def" => p.children.push(self.prim(Spec::Def)?),
                "over" => p.children.push(self.prim(Spec::Over)?),
                "class" => p.children.push(self.prim(Spec::Class)?),
                "variantSet" => {
                    let name = self.ident()?;
                    self.expect(b'=')?;
                    self.expect(b'{')?;
                    let mut vs = VariantSet { name, variants: vec![] };
                    loop {
                        if self.eat(b'}')? {
                            break;
                        }
                        let vname = self.ident()?;
                        let mut v = Prim::new(Spec::Over, "", &vname);
                        if self.eat(b'(')? {
                            v.meta = self.metadata()?;
                        }
                        self.expect(b'{')?;
                        self.enter()?;
                        self.body(&mut v)?;
                        self.depth -= 1;
                        vs.variants.push((vname, v));
                    }
                    p.variant_sets.push(vs);
                }
                "reorder" if matches!(self.peek()?, Some(Tok::Ident(w)) if w == "nameChildren" || w == "properties") => {
                    self.bump()?;
                    self.expect(b'=')?;
                    self.value()?;
                }
                _ => self.property(p, word)?,
            }
        }
    }

    fn property(&mut self, p: &mut Prim, first: String) -> Result<(), String> {
        let mut word = first;
        let mut op = String::new();
        let (mut custom, mut uniform) = (false, false);
        loop {
            match word.as_str() {
                w if LIST_OPS.contains(&w) && op.is_empty() => op = word.clone(),
                "custom" => custom = true,
                "uniform" => uniform = true,
                "varying" | "config" => {}
                _ => break,
            }
            word = self.ident()?;
        }
        let is_rel = word == "rel";
        let mut ty = String::new();
        let mut array = false;
        if !is_rel {
            ty = word;
            if self.eat(b'[')? {
                self.expect(b']')?;
                array = true;
            }
        }
        let name = self.ident()?;
        let mut suffix = String::new();
        if self.eat(b'.')? {
            suffix = self.ident()?;
        }
        let mut value = None;
        if self.eat(b'=')? {
            if suffix == "spline" {
                // Spline animation (OpenUSD 25+) is not read; the default
                // value and time samples still are.
                self.expect(b'{')?;
                self.skip_balanced(b'{', b'}')?;
            } else {
                value = Some(if suffix == "timeSamples" { self.samples()? } else { self.value()? });
            }
        }
        let mut meta = Vec::new();
        if self.eat(b'(')? {
            meta = self.metadata()?;
        }
        let at = match p.props.iter().position(|x| x.name == name) {
            Some(i) => i,
            None => {
                p.props.push(Prop { name: name.clone(), is_rel, ..Default::default() });
                p.props.len() - 1
            }
        };
        let pr = &mut p.props[at];
        if !is_rel && pr.ty.is_empty() {
            pr.ty = ty;
            pr.array = array;
        }
        pr.custom |= custom;
        pr.uniform |= uniform;
        pr.meta.extend(meta);
        if op == "delete" {
            return Ok(());
        }
        match (suffix.as_str(), value) {
            (_, None) => {}
            ("timeSamples", Some(Value::Dict(es))) => {
                let mut s: Vec<(f64, Value)> = es.into_iter().filter_map(|e| e.key.parse::<f64>().ok().map(|t| (t, e.value))).collect();
                s.sort_by(|a, b| a.0.total_cmp(&b.0));
                pr.samples = Some(s);
            }
            ("connect", Some(v)) => pr.connect = Some(v),
            ("", Some(v)) if is_rel => pr.targets = Some(v),
            ("", Some(v)) => pr.default = Some(v),
            _ => {}
        }
        Ok(())
    }

    /// `{ time: value, ... }` with numeric keys.
    fn samples(&mut self) -> Result<Value, String> {
        self.expect(b'{')?;
        let mut out = Vec::new();
        loop {
            if self.eat(b'}')? {
                return Ok(Value::Dict(out));
            }
            if self.eat(b',')? {
                continue;
            }
            let t = match self.bump()? {
                Some(Tok::Num(v, _)) => v,
                t => return Err(self.err(&format!("expected a time code, found {t:?}"))),
            };
            self.expect(b':')?;
            let value = self.value()?;
            out.push(DictEntry { ty: String::new(), key: format!("{t:?}"), value });
        }
    }
}

/// `true` when `bytes` starts like a USDA layer.
pub fn is_usda(bytes: &[u8]) -> bool {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    b.starts_with(b"#usda ")
}

/// Parse a whole `.usda` layer.
pub fn parse(bytes: &[u8]) -> Result<Layer, String> {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if !b.starts_with(b"#usda ") {
        return Err("not a USDA layer (no '#usda' header)".into());
    }
    let first_nl = b.iter().position(|&c| c == b'\n').unwrap_or(b.len());
    let version = String::from_utf8_lossy(&b[6..first_nl]).trim().to_string();
    if !version.starts_with('1') {
        return Err(format!("unsupported USDA version '{version}'"));
    }
    let mut p = Parser { lx: Lexer { s: b, i: first_nl, line: 1 }, peeked: None, depth: 0 };
    let mut layer = Layer::default();
    if p.eat(b'(')? {
        layer.meta = p.metadata()?;
    }
    loop {
        match p.bump()? {
            None => return Ok(layer),
            Some(Tok::Ident(w)) if w == "def" => layer.prims.push(p.prim(Spec::Def)?),
            Some(Tok::Ident(w)) if w == "over" => layer.prims.push(p.prim(Spec::Over)?),
            Some(Tok::Ident(w)) if w == "class" => layer.prims.push(p.prim(Spec::Class)?),
            Some(Tok::Punct(b';')) => {}
            t => return Err(p.err(&format!("expected a prim, found {t:?}"))),
        }
    }
}

// ------------------------------------------------------------------ writing

/// Shortest text that reads back as the same `f32`.
pub fn f32s(v: f32) -> String {
    if v.is_nan() {
        "nan".into()
    } else if v.is_infinite() {
        if v > 0.0 { "inf".into() } else { "-inf".into() }
    } else if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as f64)
    } else {
        format!("{v:?}")
    }
}

/// Shortest text that reads back as the same `f64`.
pub fn f64s(v: f64) -> String {
    if v.is_nan() {
        "nan".into()
    } else if v.is_infinite() {
        if v > 0.0 { "inf".into() } else { "-inf".into() }
    } else if v == v.trunc() && v.abs() < 1e15 {
        format!("{v}")
    } else {
        format!("{v:?}")
    }
}

/// A double-quoted USDA string literal.
pub fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7F => {
                let _ = write!(o, "\\x{:02x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// An `@asset@` literal (`@@@...@@@` when the path contains `@`).
pub fn asset(s: &str) -> String {
    if s.contains('@') { format!("@@@{}@@@", s.replace("@@@", "\\@@@")) } else { format!("@{s}@") }
}

/// A valid USD prim / joint name: `[A-Za-z_][A-Za-z0-9_]*`. Every other
/// character becomes `_`, a leading digit gets a `_` prefix and an empty
/// name becomes `_`.
pub fn sanitize(name: &str) -> String {
    let mut o: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if o.is_empty() || o.as_bytes()[0].is_ascii_digit() {
        o.insert(0, '_');
    }
    o
}

/// Hands out sibling-unique names: `name`, `name_1`, `name_2`, ...
#[derive(Default)]
pub struct Names(std::collections::BTreeSet<String>);

impl Names {
    pub fn take(&mut self, wanted: &str) -> String {
        let base = sanitize(wanted);
        let mut n = base.clone();
        let mut k = 1;
        while self.0.contains(&n) {
            n = format!("{base}_{k}");
            k += 1;
        }
        self.0.insert(n.clone());
        n
    }
    pub fn reserve(&mut self, name: &str) {
        self.0.insert(name.to_string());
    }
}

/// `(a, b, c)` of f32s.
pub fn tuple32(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(|x| f32s(*x)).collect();
    format!("({})", parts.join(", "))
}

/// `(a, b, c)` of f64s.
pub fn tuple64(v: &[f64]) -> String {
    let parts: Vec<String> = v.iter().map(|x| f64s(*x)).collect();
    format!("({})", parts.join(", "))
}

/// A column-major 4x4 matrix as USDA `matrix4d`: USD's row-vector rows are
/// the columns of the column-vector matrix, so the flat order is the same.
pub fn matrix(m: &[f64; 16]) -> String {
    let rows: Vec<String> = m.chunks(4).map(tuple64).collect();
    format!("( {} )", rows.join(", "))
}

/// `[t0, t1, ...]` with `n` values per tuple (`n == 1`: plain scalars).
pub fn array32(v: &[f32], n: usize) -> String {
    if n <= 1 {
        let parts: Vec<String> = v.iter().map(|x| f32s(*x)).collect();
        return format!("[{}]", parts.join(", "));
    }
    let parts: Vec<String> = v.chunks(n).map(tuple32).collect();
    format!("[{}]", parts.join(", "))
}

pub fn ints<T: std::fmt::Display>(v: &[T]) -> String {
    let parts: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    format!("[{}]", parts.join(", "))
}

pub fn tokens<S: AsRef<str>>(v: &[S]) -> String {
    let parts: Vec<String> = v.iter().map(|x| quote(x.as_ref())).collect();
    format!("[{}]", parts.join(", "))
}
