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
}
