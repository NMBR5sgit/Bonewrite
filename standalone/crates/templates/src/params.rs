//! Parameter values and the tiny expression forms templates use.
//!
//! There is no scripting language. A number in a template is either a
//! literal or the string `"${a}"`, `"${a*2}"`, `"${a+1}"`, `"${a-b}"`,
//! `"${a/2}"`: one parameter or number, optionally followed by one
//! operator and one more parameter or number. A condition (`when`) is
//! `name`, `!name`, or `name <op> value` with `==`, `!=`, `<`, `<=`, `>`,
//! `>=`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A parameter value as supplied by the user or declared by a template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

impl ParamValue {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "string",
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }
}

impl From<bool> for ParamValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<i64> for ParamValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<i32> for ParamValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<f64> for ParamValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
impl From<&str> for ParamValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_string())
    }
}

/// User-supplied parameter values by name. Missing names take the
/// template's defaults. Two names are always available: `size` (overall
/// size in metres) and `naming` (see [`crate::NamingConvention`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ParamValues(pub BTreeMap<String, ParamValue>);

impl ParamValues {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, name: impl Into<String>, value: impl Into<ParamValue>) {
        self.0.insert(name.into(), value.into());
    }

    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<ParamValue>) -> Self {
        self.set(name, value);
        self
    }

    pub fn get(&self, name: &str) -> Option<&ParamValue> {
        self.0.get(name)
    }
}

/// A number in a template: literal or `"${...}"` expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Num {
    Int(i64),
    Float(f64),
    Expr(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Operand {
    Lit(f64),
    Param(String),
}

#[derive(Debug, Clone, PartialEq)]
struct Parsed {
    a: Operand,
    op: Option<(char, Operand)>,
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn operand(s: &str) -> Result<Operand, String> {
    let s = s.trim();
    if let Ok(v) = s.parse::<f64>() {
        return if v.is_finite() { Ok(Operand::Lit(v)) } else { Err(format!("'{s}' is not a finite number")) };
    }
    if is_ident(s) { Ok(Operand::Param(s.to_string())) } else { Err(format!("'{s}' is neither a number nor a parameter name")) }
}

fn parse(expr: &str) -> Result<Parsed, String> {
    let inner = expr.trim().strip_prefix("${").and_then(|r| r.strip_suffix('}')).ok_or_else(|| format!("expression '{expr}' must look like \"${{name}}\" or \"${{name*2}}\""))?;
    let inner = inner.trim();
    // The first operator after position 0 (position 0 may be a minus sign).
    let split = inner.char_indices().skip(1).find(|(_, c)| matches!(c, '+' | '-' | '*' | '/'));
    match split {
        None => Ok(Parsed { a: operand(inner)?, op: None }),
        Some((i, c)) => Ok(Parsed { a: operand(&inner[..i])?, op: Some((c, operand(&inner[i + 1..])?)) }),
    }
}

impl Num {
    /// Parameter names this number reads, or why the expression is invalid.
    pub fn params(&self) -> Result<Vec<String>, String> {
        match self {
            Self::Int(_) => Ok(Vec::new()),
            Self::Float(f) if f.is_finite() => Ok(Vec::new()),
            Self::Float(f) => Err(format!("{f} is not finite")),
            Self::Expr(s) => {
                let p = parse(s)?;
                let mut out = Vec::new();
                for o in std::iter::once(&p.a).chain(p.op.as_ref().map(|(_, o)| o)) {
                    if let Operand::Param(n) = o {
                        out.push(n.clone());
                    }
                }
                Ok(out)
            }
        }
    }

    /// The literal value when the number does not depend on a parameter.
    pub fn literal(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            Self::Expr(_) => None,
        }
    }

    pub fn eval(&self, lookup: &dyn Fn(&str) -> Result<f64, String>) -> Result<f64, String> {
        let v = match self {
            Self::Int(i) => *i as f64,
            Self::Float(f) => *f,
            Self::Expr(s) => {
                let p = parse(s)?;
                let val = |o: &Operand| match o {
                    Operand::Lit(v) => Ok(*v),
                    Operand::Param(n) => lookup(n),
                };
                let a = val(&p.a)?;
                match &p.op {
                    None => a,
                    Some((op, b)) => {
                        let b = val(b)?;
                        match op {
                            '+' => a + b,
                            '-' => a - b,
                            '*' => a * b,
                            _ if b == 0.0 => return Err(format!("'{s}' divides by zero")),
                            _ => a / b,
                        }
                    }
                }
            }
        };
        if v.is_finite() { Ok(v) } else { Err("expression is not finite".to_string()) }
    }

    /// Like [`Num::eval`], requiring a whole number.
    pub fn eval_int(&self, lookup: &dyn Fn(&str) -> Result<f64, String>) -> Result<i64, String> {
        let v = self.eval(lookup)?;
        if v.fract() == 0.0 && v.abs() < 1e9 { Ok(v as i64) } else { Err(format!("{v} is not a whole number")) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum Lit {
    Bool(bool),
    Num(f64),
    Str(String),
}

/// A parsed `when` condition.
#[derive(Debug, Clone, PartialEq)]
pub struct Cond {
    name: String,
    negate: bool,
    test: Option<(Cmp, Lit)>,
}

impl Cond {
    pub fn parse(text: &str) -> Result<Self, String> {
        let t = text.trim();
        for (tok, cmp) in [("==", Cmp::Eq), ("!=", Cmp::Ne), (">=", Cmp::Ge), ("<=", Cmp::Le), (">", Cmp::Gt), ("<", Cmp::Lt)] {
            if let Some((l, r)) = t.split_once(tok) {
                let name = l.trim();
                if !is_ident(name) {
                    return Err(format!("'{name}' is not a parameter name in condition '{text}'"));
                }
                let r = r.trim().trim_matches('"');
                let lit = match r {
                    "true" => Lit::Bool(true),
                    "false" => Lit::Bool(false),
                    _ => r.parse::<f64>().map_or_else(|_| Lit::Str(r.to_string()), Lit::Num),
                };
                if r.is_empty() {
                    return Err(format!("condition '{text}' has no value to compare with"));
                }
                if matches!(cmp, Cmp::Lt | Cmp::Le | Cmp::Gt | Cmp::Ge) && !matches!(lit, Lit::Num(_)) {
                    return Err(format!("condition '{text}' orders a non-number"));
                }
                return Ok(Self { name: name.to_string(), negate: false, test: Some((cmp, lit)) });
            }
        }
        let (negate, name) = match t.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, t),
        };
        if !is_ident(name) {
            return Err(format!("'{text}' is not a condition (use name, !name or name == value)"));
        }
        Ok(Self { name: name.to_string(), negate, test: None })
    }

    pub fn param(&self) -> &str {
        &self.name
    }

    pub fn eval(&self, v: &ParamValue) -> Result<bool, String> {
        let Some((cmp, lit)) = &self.test else {
            return match v {
                ParamValue::Bool(b) => Ok(*b != self.negate),
                other => Err(format!("'{}' is a {} and cannot be used as a flag", self.name, other.type_name())),
            };
        };
        let ord = |a: f64, b: f64| match cmp {
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
        };
        match (v, lit) {
            (ParamValue::Bool(a), Lit::Bool(b)) => Ok(ord(f64::from(u8::from(*a)), f64::from(u8::from(*b)))),
            (ParamValue::Str(a), Lit::Str(b)) => Ok(match cmp {
                Cmp::Eq => a == b,
                Cmp::Ne => a != b,
                _ => return Err("strings cannot be ordered".to_string()),
            }),
            (v, Lit::Num(b)) if v.as_f64().is_some() => Ok(ord(v.as_f64().unwrap_or(0.0), *b)),
            (v, _) => Err(format!("'{}' is a {} and cannot be compared that way", self.name, v.type_name())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(n: &str) -> Result<f64, String> {
        match n {
            "a" => Ok(8.0),
            "b" => Ok(2.0),
            _ => Err(format!("unknown {n}")),
        }
    }

    #[test]
    fn expressions() {
        let e = |s: &str| Num::Expr(s.to_string()).eval(&lookup);
        assert_eq!(e("${a}"), Ok(8.0));
        assert_eq!(e("${a/2}"), Ok(4.0));
        assert_eq!(e("${ a * b }"), Ok(16.0));
        assert_eq!(e("${a-1}"), Ok(7.0));
        assert_eq!(e("${a+b}"), Ok(10.0));
        assert_eq!(e("${-3}"), Ok(-3.0));
        assert!(e("${a/0}").is_err());
        assert!(e("a").is_err());
        assert!(e("${a b}").is_err());
        assert!(e("${c}").is_err());
        assert!(e("${}").is_err());
        assert_eq!(Num::Expr("${a/3}".into()).eval_int(&lookup).unwrap_err(), "2.6666666666666665 is not a whole number");
        assert_eq!(Num::Expr("${a/2}".into()).params().unwrap(), vec!["a".to_string()]);
    }

    #[test]
    fn conditions() {
        let c = |s: &str, v: ParamValue| Cond::parse(s).unwrap().eval(&v);
        assert_eq!(c("flag", ParamValue::Bool(true)), Ok(true));
        assert_eq!(c("!flag", ParamValue::Bool(true)), Ok(false));
        assert_eq!(c("layout == radial", ParamValue::Str("radial".into())), Ok(true));
        assert_eq!(c("layout != radial", ParamValue::Str("radial".into())), Ok(false));
        assert_eq!(c("n >= 4", ParamValue::Int(4)), Ok(true));
        assert_eq!(c("n < 4", ParamValue::Float(3.5)), Ok(true));
        assert_eq!(c("on == true", ParamValue::Bool(false)), Ok(false));
        assert!(c("n", ParamValue::Int(1)).is_err());
        assert!(Cond::parse("layout < radial").is_err());
        assert!(Cond::parse("1 == 2").is_err());
        assert!(Cond::parse("").is_err());
        assert!(Cond::parse("a ==").is_err());
    }
}
