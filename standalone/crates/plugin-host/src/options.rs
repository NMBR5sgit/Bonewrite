//! Import/export options validation against a plugin's `options_schema_json`.
//!
//! Implements the JSON Schema subset used for auto-generated option dialogs
//! (ADR-0011): a root `object` with `properties`, `required`,
//! `additionalProperties: false`, and per-property `type`
//! (boolean/integer/number/string/array/object), `enum`, `minimum`,
//! `maximum`, `default`. Schema keywords outside the subset are ignored by
//! validation (still available to the UI). Defaults are filled in so the
//! plugin always receives a complete object.

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionsError(pub String);

impl std::fmt::Display for OptionsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid options: {}", self.0)
    }
}
impl std::error::Error for OptionsError {}

/// Validate `options` (JSON text, may be empty) against `schema` (JSON text,
/// may be empty = accept any object). Returns the normalized options JSON.
pub fn validate_options(schema: &str, options: &str) -> Result<String, OptionsError> {
    let err = |s: String| OptionsError(s);
    let opts: Value = if options.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(options).map_err(|e| err(format!("options are not JSON: {e}")))?
    };
    let Value::Object(mut opts) = opts else { return Err(err("options must be a JSON object".into())) };
    if schema.trim().is_empty() {
        return Ok(Value::Object(opts).to_string());
    }
    let schema: Value = serde_json::from_str(schema).map_err(|e| err(format!("plugin options schema is not JSON: {e}")))?;
    let empty = Map::new();
    let props = schema.get("properties").and_then(Value::as_object).unwrap_or(&empty);

    if schema.get("additionalProperties") == Some(&Value::Bool(false))
        && let Some(k) = opts.keys().find(|k| !props.contains_key(*k))
    {
        return Err(err(format!("unknown option '{k}' (known: {})", props.keys().cloned().collect::<Vec<_>>().join(", "))));
    }
    for (name, p) in props {
        if !opts.contains_key(name)
            && let Some(d) = p.get("default")
        {
            opts.insert(name.clone(), d.clone());
        }
    }
    if let Some(req) = schema.get("required").and_then(Value::as_array) {
        for r in req.iter().filter_map(Value::as_str) {
            if !opts.contains_key(r) {
                return Err(err(format!("missing required option '{r}'")));
            }
        }
    }
    for (name, v) in &opts {
        let Some(p) = props.get(name) else { continue };
        check_value(name, p, v)?;
    }
    Ok(Value::Object(opts).to_string())
}

fn check_value(name: &str, p: &Value, v: &Value) -> Result<(), OptionsError> {
    let err = |s: String| Err(OptionsError(format!("option '{name}': {s}")));
    if let Some(t) = p.get("type").and_then(Value::as_str) {
        let ok = match t {
            "boolean" => v.is_boolean(),
            "integer" => v.as_f64().is_some_and(|f| f.fract() == 0.0),
            "number" => v.is_number(),
            "string" => v.is_string(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            "null" => v.is_null(),
            _ => true,
        };
        if !ok {
            return err(format!("expected {t}, got {v}"));
        }
    }
    if let Some(e) = p.get("enum").and_then(Value::as_array)
        && !e.contains(v)
    {
        return err(format!("{v} is not one of {}", Value::Array(e.clone())));
    }
    if let Some(x) = v.as_f64() {
        if let Some(min) = p.get("minimum").and_then(Value::as_f64)
            && x < min
        {
            return err(format!("{x} < minimum {min}"));
        }
        if let Some(max) = p.get("maximum").and_then(Value::as_f64)
            && x > max
        {
            return err(format!("{x} > maximum {max}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = r#"{"type":"object","additionalProperties":false,"required":["mode"],
        "properties":{
            "mode":{"type":"string","enum":["a","b"]},
            "scale":{"type":"number","minimum":0.001,"maximum":1000,"default":1.0},
            "max_influences":{"type":"integer","minimum":1,"default":4},
            "merge":{"type":"boolean"}}}"#;

    #[test]
    fn fills_defaults_and_accepts_valid() {
        let out: Value = serde_json::from_str(&validate_options(S, r#"{"mode":"a"}"#).unwrap()).unwrap();
        assert_eq!(out["scale"], 1.0);
        assert_eq!(out["max_influences"], 4);
        assert!(out.get("merge").is_none());
    }

    #[test]
    fn rejects_invalid() {
        for bad in [
            r#"{"mode":"c"}"#,
            r#"{}"#,
            r#"{"mode":"a","scale":0}"#,
            r#"{"mode":"a","scale":"big"}"#,
            r#"{"mode":"a","max_influences":2.5}"#,
            r#"{"mode":"a","merge":1}"#,
            r#"{"mode":"a","typo":true}"#,
            r#"[1]"#,
            r#"{"mode":"#,
        ] {
            assert!(validate_options(S, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn empty_schema_and_options() {
        assert_eq!(validate_options("", "").unwrap(), "{}");
        assert_eq!(validate_options("", r#"{"x":1}"#).unwrap(), r#"{"x":1}"#);
        assert!(validate_options("{bad", "{}").is_err());
        assert!(validate_options("", "3").is_err());
    }
}
