//! HTML forms generated from JSON schemas: settings and action parameters of extensions, and
//! the external data of videos and artists.
//!
//! Supported per property: texts (also `password`, `date`, `uri`, `textarea` and other
//! formats), numbers, booleans, `enum`, `oneOf` with `const` and `title`, lists of texts or
//! numbers (one per line) and nested objects. Everything else is edited as JSON.

use std::collections::HashMap;

use serde_json::{Map, Value};
use vp_extensions::schema::is_secret;

/// How a property is edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Title of a nested object; its properties follow.
    Heading,
    /// `<input>` with this type.
    Text(&'static str),
    Lines(usize),
    Checkbox,
    /// Value (as JSON), label, selected.
    Select(Vec<(String, String, bool)>),
}

/// One field of a form.
#[derive(Debug, Clone)]
pub struct Field {
    /// JSON pointer of the property; also the name of the input.
    pub name: String,
    pub label: String,
    pub help: String,
    pub input: Input,
    pub value: String,
    pub checked: bool,
    pub required: bool,
    pub read_only: bool,
    pub placeholder: String,
    /// `step` of a number input.
    pub step: &'static str,
    /// The value is a web address that can be opened.
    pub link: bool,
    /// A secret is saved; a checkbox named `<name>#clear` removes it.
    pub saved_secret: bool,
}

/// What kind of value a property holds.
enum Kind<'a> {
    Object(&'a Map<String, Value>),
    Choice(Vec<(Value, String)>),
    Boolean,
    Number,
    Integer,
    Text,
    /// List of texts, or of numbers.
    List {
        numbers: bool,
    },
    Json,
}

fn text<'a>(schema: &'a Value, key: &str) -> &'a str {
    schema.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The `type`; the first that is not `null` if there are several.
fn type_of(schema: &Value) -> &str {
    match schema.get("type") {
        Some(Value::String(t)) => t,
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or_default(),
        _ => "",
    }
}

fn plain(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn kind(schema: &Value) -> Kind<'_> {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return Kind::Choice(values.iter().map(|v| (v.clone(), plain(v))).collect());
    }
    if let Some(options) = schema.get("oneOf").and_then(Value::as_array) {
        let choices: Option<Vec<_>> = options
            .iter()
            .map(|o| {
                let value = o.get("const")?;
                let title = Some(text(o, "title")).filter(|t| !t.is_empty());
                let title = title.map_or_else(|| plain(value), str::to_owned);
                Some((value.clone(), title))
            })
            .collect();
        return choices.map_or(Kind::Json, Kind::Choice);
    }
    match type_of(schema) {
        "object" => match schema.get("properties").and_then(Value::as_object) {
            Some(p) if !p.is_empty() => Kind::Object(p),
            _ => Kind::Json,
        },
        "boolean" => Kind::Boolean,
        "number" => Kind::Number,
        "integer" => Kind::Integer,
        "string" => Kind::Text,
        "array" => match schema.get("items") {
            Some(i) if i.get("enum").is_some() || i.get("oneOf").is_some() => Kind::Json,
            Some(i) => match type_of(i) {
                "string" => Kind::List { numbers: false },
                "number" | "integer" => Kind::List { numbers: true },
                _ => Kind::Json,
            },
            None => Kind::Json,
        },
        _ => Kind::Json,
    }
}

fn pointer(prefix: &str, key: &str) -> String {
    format!("{prefix}/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn is_link(value: &str) -> bool {
    value.starts_with("https://") || value.starts_with("http://")
}

/// The form fields of an object. Secrets are never sent to the browser: their field is empty
/// and says whether a value is saved.
pub fn fields(schema: &Value, value: &Value) -> Vec<Field> {
    let mut out = Vec::new();
    match kind(schema) {
        Kind::Object(properties) => collect(schema, properties, value, "", false, &mut out),
        _ => out.push(json_field("", "JSON", value, false)),
    }
    out
}

fn json_field(name: &str, label: &str, value: &Value, required: bool) -> Field {
    let value = match value {
        Value::Null => String::new(),
        v => serde_json::to_string_pretty(v).unwrap_or_default(),
    };
    Field {
        name: name.to_owned(),
        label: label.to_owned(),
        help: String::new(),
        input: Input::Lines(value.lines().count().clamp(3, 20)),
        value,
        checked: false,
        required,
        read_only: false,
        placeholder: "JSON".into(),
        step: "",
        link: false,
        saved_secret: false,
    }
}

fn collect(
    schema: &Value,
    properties: &Map<String, Value>,
    value: &Value,
    prefix: &str,
    read_only: bool,
    out: &mut Vec<Field>,
) {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for (key, property) in properties {
        let name = pointer(prefix, key);
        let current = value.get(key).unwrap_or(&Value::Null);
        let title = Some(text(property, "title")).filter(|t| !t.is_empty());
        let read_only = read_only || property.get("readOnly") == Some(&Value::Bool(true));
        let required = required.contains(&key.as_str());
        let mut field = json_field(&name, title.unwrap_or(key), current, required);
        field.help = text(property, "description").to_owned();
        field.read_only = read_only;
        match kind(property) {
            Kind::Object(nested) => {
                field.input = Input::Heading;
                out.push(field);
                collect(property, nested, current, &name, read_only, out);
                continue;
            }
            Kind::Choice(choices) => {
                let mut options: Vec<_> = choices
                    .iter()
                    .map(|(v, label)| (v.to_string(), label.clone(), v == current))
                    .collect();
                if !options.iter().any(|o| o.2) {
                    options.insert(0, (String::new(), String::new(), true));
                } else if !required {
                    options.insert(0, (String::new(), String::new(), false));
                }
                field.input = Input::Select(options);
            }
            Kind::Boolean => {
                field.input = Input::Checkbox;
                field.checked = current == &Value::Bool(true);
            }
            k @ (Kind::Number | Kind::Integer) => {
                field.input = Input::Text("number");
                field.value = plain(current);
                field.placeholder = String::new();
                field.step = if matches!(k, Kind::Integer) {
                    "1"
                } else {
                    "any"
                };
            }
            Kind::Text => {
                field.value = plain(current);
                field.placeholder = String::new();
                field.link = is_link(&field.value);
                field.input = match text(property, "format") {
                    "textarea" => Input::Lines(5),
                    "password" => {
                        if !field.value.is_empty() {
                            field.placeholder = "saved; leave empty to keep it".into();
                            field.required = false;
                            field.saved_secret = true;
                        }
                        field.value.clear();
                        field.link = false;
                        Input::Text("password")
                    }
                    "date" => Input::Text("date"),
                    "email" => Input::Text("email"),
                    "uri" => Input::Text("url"),
                    _ => Input::Text("text"),
                };
            }
            Kind::List { .. } if current.is_null() || current.is_array() => {
                let items: Vec<String> = current
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(plain)
                    .collect();
                field.input = Input::Lines(items.len().clamp(2, 10));
                field.value = items.join("\n");
                field.placeholder = "one per line".into();
            }
            Kind::List { .. } | Kind::Json => {}
        }
        out.push(field);
    }
}

/// Reads a submitted form back into an object. Starts from `old`, so read-only properties,
/// unknown keys and secrets that were left empty stay as they are.
pub fn parse(schema: &Value, form: &HashMap<String, String>, old: &Value) -> Result<Value, String> {
    match kind(schema) {
        Kind::Object(properties) => read(properties, form, old, ""),
        _ => match form.get("").map(|s| s.trim()) {
            None | Some("") => Ok(Value::Object(Map::new())),
            Some(s) => match serde_json::from_str(s) {
                Ok(v @ Value::Object(_)) => Ok(v),
                Ok(_) => Err("the data must be a JSON object".into()),
                Err(e) => Err(format!("invalid JSON: {e}")),
            },
        },
    }
}

fn number(s: &str, label: &str) -> Result<Value, String> {
    let s = s.trim();
    if let Ok(i) = s.parse::<i64>() {
        return Ok(i.into());
    }
    s.parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
        .map(Value::Number)
        .ok_or_else(|| format!("{label}: {s:?} is not a number"))
}

fn read(
    properties: &Map<String, Value>,
    form: &HashMap<String, String>,
    old: &Value,
    prefix: &str,
) -> Result<Value, String> {
    let mut out = old.as_object().cloned().unwrap_or_default();
    for (key, property) in properties {
        if property.get("readOnly") == Some(&Value::Bool(true)) {
            continue;
        }
        let name = pointer(prefix, key);
        let title = text(property, "title");
        let label = if title.is_empty() { key } else { title };
        // Browsers send line breaks of a text area as CRLF.
        let input = form.get(&name).map(|s| s.replace("\r\n", "\n"));
        let input = input.unwrap_or_default();
        let value = match kind(property) {
            Kind::Object(nested) => {
                let v = read(nested, form, out.get(key).unwrap_or(&Value::Null), &name)?;
                Some(v).filter(|v| v.as_object().is_some_and(|o| !o.is_empty()))
            }
            Kind::Boolean => Some(Value::Bool(form.contains_key(&name))),
            Kind::Text if input.is_empty() => {
                if is_secret(property) && !form.contains_key(&format!("{name}#clear")) {
                    continue;
                }
                // An empty text replaces a default; otherwise it means "not set".
                property
                    .get("default")
                    .map(|_| Value::String(String::new()))
            }
            Kind::Text => Some(Value::String(input)),
            Kind::List { numbers } => {
                let lines = input.lines().map(str::trim).filter(|l| !l.is_empty());
                let items = lines
                    .map(|l| {
                        if numbers {
                            number(l, label)
                        } else {
                            Ok(Value::String(l.to_owned()))
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let unset = items.is_empty() && property.get("default").is_none();
                (!unset).then_some(Value::Array(items))
            }
            _ if input.trim().is_empty() => None,
            Kind::Number | Kind::Integer => Some(number(&input, label)?),
            Kind::Choice(_) | Kind::Json => Some(
                serde_json::from_str(&input).map_err(|e| format!("{label}: invalid JSON: {e}"))?,
            ),
        };
        match value {
            Some(v) => out.insert(key.clone(), v),
            None => out.remove(key),
        };
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({"type": "object", "required": ["url"], "properties": {
            "url": {"type": "string", "title": "URL", "format": "uri"},
            "token": {"type": "string", "format": "password"},
            "limit": {"type": "integer", "default": 5},
            "ratio": {"type": ["number", "null"]},
            "on": {"type": "boolean"},
            "mode": {"oneOf": [{"const": 1, "title": "One"}, {"const": 2, "title": "Two"}]},
            "tags": {"type": "array", "items": {"type": "string"}},
            "auth": {"type": "object", "properties": {"a/b": {"type": "string", "default": "x"}}},
            "raw": {"type": "array", "items": {"type": "object"}},
            "seen": {"type": "string", "readOnly": true}
        }})
    }

    /// What a browser sends for these fields.
    fn submit(fields: &[Field]) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for f in fields.iter().filter(|f| !f.read_only) {
            let value = match &f.input {
                Input::Heading => continue,
                Input::Checkbox if !f.checked => continue,
                Input::Checkbox => "on".to_owned(),
                Input::Select(options) => {
                    options.iter().find(|o| o.2).map(|o| o.0.clone()).unwrap()
                }
                _ => f.value.replace('\n', "\r\n"),
            };
            out.insert(f.name.clone(), value);
        }
        out
    }

    #[test]
    fn a_form_that_is_not_edited_keeps_every_value() {
        let value = json!({
            "url": "https://x.org", "token": "s3cret", "limit": 7, "ratio": 1.5, "on": true,
            "mode": 2, "tags": ["a", "b"], "auth": {"a/b": "y"}, "raw": [{"k": 1}],
            "seen": "yesterday", "unknown": 1
        });
        let form = fields(&schema(), &value);
        assert!(form.iter().all(|f| !f.value.contains("s3cret")));
        assert_eq!(parse(&schema(), &submit(&form), &value).unwrap(), value);
    }

    #[test]
    fn empty_and_wrong_input() {
        let form = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let old = json!({"url": "x", "limit": 3, "tags": ["a"], "token": "t"});
        assert_eq!(
            parse(&schema(), &form(&[("/url", ""), ("/auth/a~1b", "")]), &old).unwrap(),
            json!({"token": "t", "on": false, "auth": {"a/b": ""}})
        );
        let cleared = parse(&schema(), &form(&[("/token#clear", "on")]), &old).unwrap();
        assert_eq!(cleared.get("token"), None);
        let error = parse(&schema(), &form(&[("/ratio", "abc")]), &old).unwrap_err();
        assert!(error.contains("ratio"), "{error}");
        // Without a schema the whole object is JSON.
        let any = json!({"type": "object"});
        assert_eq!(fields(&any, &old).len(), 1);
        assert_eq!(
            parse(&any, &form(&[("", "{\"a\": 1}")]), &old).unwrap(),
            json!({"a": 1})
        );
        assert!(parse(&any, &form(&[("", "[1]")]), &old).is_err());
    }
}
