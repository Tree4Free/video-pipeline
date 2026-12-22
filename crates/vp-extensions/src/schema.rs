//! JSON schema helpers for settings, action parameters and external data.

use serde_json::{Map, Value};

fn properties(schema: &Value) -> impl Iterator<Item = (&String, &Value)> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

/// Checks that `schema` is a valid schema of an object.
pub fn check(schema: &Value) -> Result<(), String> {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err("the schema must have \"type\": \"object\"".into());
    }
    jsonschema::validator_for(schema)
        .map(|_| ())
        .map_err(|e| format!("invalid JSON schema: {e}"))
}

/// Checks `value` against `schema`. The error lists every problem.
pub fn validate(schema: &Value, value: &Value) -> Result<(), String> {
    let validator =
        jsonschema::validator_for(schema).map_err(|e| format!("invalid JSON schema: {e}"))?;
    let errors: Vec<String> = validator
        .iter_errors(value)
        .map(|e| {
            let path = e.instance_path().to_string();
            let path = path.trim_start_matches('/');
            // The value itself is left out: it may be a secret.
            let problem = e.masked().to_string();
            if path.is_empty() {
                problem
            } else {
                format!("{path}: {problem}")
            }
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// `value` with the schema's `default`s for missing properties, including nested objects.
pub fn with_defaults(schema: &Value, value: &Value) -> Value {
    let mut out = value.as_object().cloned().unwrap_or_default();
    for (key, property) in properties(schema) {
        let nested = property.get("properties").is_some();
        match out.get(key) {
            Some(v) if nested && v.is_object() => {
                let filled = with_defaults(property, v);
                out.insert(key.clone(), filled);
            }
            Some(_) => {}
            None => {
                if let Some(default) = property.get("default") {
                    out.insert(key.clone(), default.clone());
                } else if nested {
                    let filled = with_defaults(property, &Value::Null);
                    if filled.as_object().is_some_and(|o| !o.is_empty()) {
                        out.insert(key.clone(), filled);
                    }
                }
            }
        }
    }
    Value::Object(out)
}

/// `value` with `null` for declared but missing properties, so scripts can read
/// `config.token` without an error when it is not set.
pub fn with_nulls(schema: &Value, value: &Value) -> Value {
    let mut out: Map<String, Value> = value.as_object().cloned().unwrap_or_default();
    for (key, property) in properties(schema) {
        let v = out.entry(key.clone()).or_insert(Value::Null);
        if property.get("properties").is_some() && v.is_object() {
            *v = with_nulls(property, v);
        }
    }
    Value::Object(out)
}

/// A property that holds a secret (`"format": "password"`).
pub fn is_secret(property: &Value) -> bool {
    property.get("format").and_then(Value::as_str) == Some("password")
}

/// Values of all secret properties.
pub fn secrets(schema: &Value, value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for (key, property) in properties(schema) {
        let Some(v) = value.get(key) else { continue };
        if is_secret(property) {
            out.extend(v.as_str().filter(|s| !s.is_empty()).map(str::to_owned));
        } else {
            out.extend(secrets(property, v));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "required": ["url"],
            "properties": {
                "url": {"type": "string"},
                "limit": {"type": "integer", "default": 10},
                "auth": {"type": "object", "properties": {
                    "user": {"type": "string", "default": "admin"},
                    "token": {"type": "string", "format": "password"}
                }}
            }
        })
    }

    #[test]
    fn defaults_nulls_and_secrets_reach_nested_objects() {
        let v = with_defaults(&schema(), &json!({"url": "x", "auth": {"token": "s3cret"}}));
        assert_eq!(
            v,
            json!({"url": "x", "limit": 10, "auth": {"token": "s3cret", "user": "admin"}})
        );
        assert_eq!(secrets(&schema(), &v), ["s3cret"]);
        let v = with_nulls(&schema(), &with_defaults(&schema(), &json!({})));
        assert_eq!(
            v,
            json!({"url": null, "limit": 10, "auth": {"user": "admin", "token": null}})
        );
    }

    #[test]
    fn validation_names_the_property_but_not_the_value() {
        let error = validate(&schema(), &json!({"url": 5551234})).unwrap_err();
        assert!(
            error.starts_with("url: ") && !error.contains("5551234"),
            "{error}"
        );
        assert!(validate(&schema(), &json!({})).unwrap_err().contains("url"));
        assert!(validate(&schema(), &json!({"url": "x"})).is_ok());
        assert!(check(&json!({"type": "string"})).is_err());
        assert!(check(&json!({"type": "object", "properties": 5})).is_err());
    }
}
