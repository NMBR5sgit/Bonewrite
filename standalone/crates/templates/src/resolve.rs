//! Turning user parameter values into a checked, complete set.

use std::collections::BTreeMap;

use crate::error::TemplateError;
use crate::model::{NamingConvention, ParamDecl, ParamKind, Template};
use crate::params::{ParamValue, ParamValues};

/// Smallest and largest overall size (metres) accepted.
pub const SIZE_RANGE: (f64, f64) = (1e-3, 1e4);

/// Parameter values after defaults and checks.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub values: BTreeMap<String, ParamValue>,
    pub size: f64,
    pub naming: NamingConvention,
}

fn perr(name: &str, message: impl Into<String>) -> TemplateError {
    TemplateError::Param { name: name.to_string(), message: message.into() }
}

fn coerce(d: &ParamDecl, v: &ParamValue) -> Result<ParamValue, TemplateError> {
    let name = &d.name;
    let out = match (d.kind, v) {
        (ParamKind::Int, ParamValue::Int(i)) => ParamValue::Int(*i),
        (ParamKind::Int, ParamValue::Float(f)) if f.fract() == 0.0 && f.abs() < 1e12 => ParamValue::Int(*f as i64),
        (ParamKind::Float, ParamValue::Int(_) | ParamValue::Float(_)) => ParamValue::Float(v.as_f64().unwrap_or(f64::NAN)),
        (ParamKind::Bool, ParamValue::Bool(b)) => ParamValue::Bool(*b),
        (ParamKind::Enum, ParamValue::Str(s)) => {
            if !d.options.contains(s) {
                return Err(perr(name, format!("'{s}' is not one of {}", d.options.join(", "))));
            }
            ParamValue::Str(s.clone())
        }
        (kind, v) => return Err(perr(name, format!("expected {kind:?}, got a {} ({v:?})", v.type_name()))),
    };
    if let Some(x) = out.as_f64() {
        if !x.is_finite() {
            return Err(perr(name, "must be finite"));
        }
        if let Some(min) = d.min
            && x < min
        {
            return Err(perr(name, format!("{x} is below the minimum {min}")));
        }
        if let Some(max) = d.max
            && x > max
        {
            return Err(perr(name, format!("{x} is above the maximum {max}")));
        }
        if let (ParamValue::Int(i), Some(step)) = (&out, d.step)
            && step > 0
            && (*i as f64 - d.min.unwrap_or(0.0)).rem_euclid(step as f64) != 0.0
        {
            return Err(perr(name, format!("{i} must be {} plus a multiple of {step}", d.min.unwrap_or(0.0))));
        }
    }
    Ok(out)
}

impl Resolved {
    /// Values for a lone module (no declarations to check against): the
    /// given values as they are, `size` defaulting to 1 m.
    pub fn raw(params: &ParamValues) -> Result<Self, TemplateError> {
        let size = match params.get("size") {
            None => 1.0,
            Some(v) => v.as_f64().filter(|s| (SIZE_RANGE.0..=SIZE_RANGE.1).contains(s)).ok_or_else(|| perr("size", format!("must be a number in {}..={}", SIZE_RANGE.0, SIZE_RANGE.1)))?,
        };
        let naming = match params.get("naming") {
            None => NamingConvention::default(),
            Some(ParamValue::Str(s)) => NamingConvention::from_name(s).ok_or_else(|| perr("naming", format!("'{s}' is not a naming convention")))?,
            Some(v) => return Err(perr("naming", format!("expected a string, got a {}", v.type_name()))),
        };
        let mut values = params.0.clone();
        values.insert("size".to_string(), ParamValue::Float(size));
        Ok(Self { values, size, naming })
    }

    pub fn number(&self, name: &str) -> Result<f64, String> {
        match self.values.get(name) {
            Some(v) => v.as_f64().ok_or_else(|| format!("parameter '{name}' is a {}, not a number", v.type_name())),
            None => Err(format!("parameter '{name}' is not set")),
        }
    }
}

impl Template {
    /// Check `given` against the declarations and fill in defaults. Unknown
    /// names, wrong types and out-of-range values are errors.
    pub fn resolve_params(&self, given: &ParamValues) -> Result<Resolved, TemplateError> {
        for name in given.0.keys() {
            if self.param(name).is_none() && !crate::validate::IMPLICIT_PARAMS.contains(&name.as_str()) {
                let known: Vec<&str> = self.parameters.iter().map(|p| p.name.as_str()).chain(crate::validate::IMPLICIT_PARAMS).collect();
                return Err(perr(name, format!("template '{}' has no such parameter (known: {})", self.id, known.join(", "))));
            }
        }
        let mut values = BTreeMap::new();
        for d in &self.parameters {
            let v = match given.get(&d.name) {
                Some(v) => coerce(d, v)?,
                None => coerce(d, &d.default)?,
            };
            values.insert(d.name.clone(), v);
        }
        let mut implicit = ParamValues::new();
        implicit.set("size", ParamValue::Float(self.reference_size));
        implicit.set("naming", ParamValue::Str(NamingConvention::ALL.iter().find(|(_, c)| *c == self.naming).map_or("dot_upper", |(n, _)| n).to_string()));
        for key in crate::validate::IMPLICIT_PARAMS {
            if let Some(v) = given.get(key) {
                implicit.0.insert(key.to_string(), v.clone());
            }
        }
        let raw = Resolved::raw(&implicit)?;
        values.extend(raw.values.clone());
        Ok(Resolved { values, size: raw.size, naming: raw.naming })
    }
}
