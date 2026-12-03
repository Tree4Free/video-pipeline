//! Query-String-Extraktor, der wiederholte Schlüssel erlaubt (`type=a&type=b`).

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use super::error::ApiError;

/// Alle Query-Parameter in Reihenfolge; Syntaxfehler gibt es bei Query-Strings nicht,
/// Wertfehler melden die Handler als `400`.
#[derive(Debug, Default)]
pub struct QueryParams(pub Vec<(String, String)>);

impl QueryParams {
    pub fn parse(query: &str) -> Self {
        Self(
            form_urlencoded::parse(query.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        )
    }

    /// Builds parameters from a JSON object (`filter` of `POST /videos/encode`): strings,
    /// numbers and booleans become one value, arrays repeat the key, `null` is ignored. Keys
    /// outside `allowed` and other value types are `400`.
    pub fn from_json_object(
        obj: &serde_json::Map<String, serde_json::Value>,
        allowed: &[&str],
    ) -> Result<Self, ApiError> {
        use serde_json::Value;
        fn scalar(key: &str, v: &Value) -> Result<String, ApiError> {
            match v {
                Value::String(s) => Ok(s.clone()),
                Value::Number(n) => Ok(n.to_string()),
                Value::Bool(b) => Ok(b.to_string()),
                _ => Err(ApiError::bad_request(format!("invalid value for `{key}`"))),
            }
        }
        let mut out = Vec::new();
        for (key, value) in obj {
            if !allowed.contains(&key.as_str()) {
                return Err(ApiError::bad_request(format!("unknown filter `{key}`")));
            }
            match value {
                Value::Null => {}
                Value::Array(items) => {
                    for item in items {
                        out.push((key.clone(), scalar(key, item)?));
                    }
                }
                other => out.push((key.clone(), scalar(key, other)?)),
            }
        }
        Ok(Self(out))
    }

    /// Letzter Wert zum Schlüssel.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn all(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// Ganzzahl-Parameter; ungültig → `400`.
    pub fn get_parsed<T: std::str::FromStr>(&self, key: &str) -> Result<Option<T>, ApiError> {
        self.get(key)
            .map(|v| {
                v.parse::<T>()
                    .map_err(|_| ApiError::bad_request(format!("invalid value for `{key}`")))
            })
            .transpose()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for QueryParams {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        Ok(Self::parse(parts.uri.query().unwrap_or("")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_keys_and_decoding() {
        let q = QueryParams::parse("type=a&type=b%2A&q=x+y&limit=5");
        assert_eq!(q.all("type"), ["a", "b*"]);
        assert_eq!(q.get("q"), Some("x y"));
        assert_eq!(q.get_parsed::<u32>("limit").unwrap(), Some(5));
        assert!(
            QueryParams::parse("limit=x")
                .get_parsed::<u32>("limit")
                .is_err()
        );
        assert_eq!(q.get("nope"), None);
    }

    #[test]
    fn json_object_becomes_params() {
        let v = serde_json::json!({"a": ["x", "y"], "b": 5, "c": true, "d": null, "e": "s"});
        let q = QueryParams::from_json_object(v.as_object().unwrap(), &["a", "b", "c", "d", "e"])
            .unwrap();
        assert_eq!(q.all("a"), ["x", "y"]);
        assert_eq!(q.get("b"), Some("5"));
        assert_eq!(q.get("c"), Some("true"));
        assert_eq!(q.get("d"), None);
        let nested = serde_json::json!({"a": {"x": 1}});
        assert!(QueryParams::from_json_object(nested.as_object().unwrap(), &["a"]).is_err());
        assert!(QueryParams::from_json_object(v.as_object().unwrap(), &["a"]).is_err());
    }
}
