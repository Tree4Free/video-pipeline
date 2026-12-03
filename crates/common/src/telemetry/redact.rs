//! Masking of secrets before a log record leaves the process (#366).
//!
//! Rules (the Python implementation in `hash_service.runtime.logs` follows them 1:1; the shared
//! test vector is `crates/common/tests/data/redact_cases.json`):
//!
//! 1. A field whose name contains one of [`SENSITIVE_KEY_PARTS`] (ASCII case-insensitive) gets
//!    the value [`REDACTED`].
//! 2. In messages and string field values, URL credentials `scheme://user:pass@host` become
//!    `scheme://user:***@host`. The authority ends at `/`, `?`, `#`, whitespace, a quote or
//!    `<`/`>`; the password is everything after the first `:` up to the last `@` of the authority.
//! 3. `Bearer <token>` (keyword ASCII case-insensitive, at a word start) becomes `Bearer ***`;
//!    the token ends at whitespace, a quote, `,` or `;`. Prose such as "bearer token expired" is
//!    masked too (over-masking is accepted).

use std::borrow::Cow;

/// Replacement for the value of a sensitive field.
pub const REDACTED: &str = "[redacted]";

/// Field-name fragments (lowercase) that mark a value as secret.
pub const SENSITIVE_KEY_PARTS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
    "credential",
    "cookie",
];

/// Whether the value of a field with this name must be masked.
pub fn is_sensitive_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_KEY_PARTS.iter().any(|p| lower.contains(p))
}

/// Masks URL credentials and bearer tokens in free text.
pub fn redact_text(text: &str) -> Cow<'_, str> {
    if !text.contains("://") && !contains_ignore_ascii_case(text, "bearer") {
        return Cow::Borrowed(text);
    }
    let masked = mask_bearer(&mask_url_credentials(text));
    if masked == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(masked)
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn is_authority_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>')
}

fn mask_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let (head, tail) = rest.split_at(pos + 3);
        out.push_str(head);
        let end = tail.find(is_authority_end).unwrap_or(tail.len());
        let (authority, after) = tail.split_at(end);
        match authority.rfind('@') {
            Some(at) => {
                let userinfo = &authority[..at];
                match userinfo.split_once(':') {
                    Some((user, _password)) => {
                        out.push_str(user);
                        out.push_str(":***");
                    }
                    None => out.push_str(userinfo),
                }
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn mask_bearer(text: &str) -> String {
    const KEYWORD: &str = "bearer";
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut copied = 0;
    while i + KEYWORD.len() < bytes.len() {
        let word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if word_start
            && bytes[i..i + KEYWORD.len()].eq_ignore_ascii_case(KEYWORD.as_bytes())
            && bytes[i + KEYWORD.len()] == b' '
        {
            let token_start = i + KEYWORD.len() + 1;
            let token_len = text[token_start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
                .unwrap_or(text.len() - token_start);
            if token_len > 0 {
                out.push_str(&text[copied..i]);
                out.push_str("Bearer ***");
                i = token_start + token_len;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Cases {
        redacted_value: String,
        keys: Vec<KeyCase>,
        texts: Vec<TextCase>,
    }

    #[derive(serde::Deserialize)]
    struct KeyCase {
        name: String,
        sensitive: bool,
    }

    #[derive(serde::Deserialize)]
    struct TextCase {
        input: String,
        expected: String,
    }

    fn cases() -> Cases {
        serde_json::from_str(include_str!("../../tests/data/redact_cases.json")).unwrap()
    }

    #[test]
    fn shared_vector_keys() {
        let c = cases();
        assert_eq!(c.redacted_value, REDACTED);
        for k in &c.keys {
            assert_eq!(is_sensitive_key(&k.name), k.sensitive, "{}", k.name);
        }
    }

    #[test]
    fn shared_vector_texts() {
        for t in &cases().texts {
            assert_eq!(redact_text(&t.input), t.expected, "input: {:?}", t.input);
        }
    }

    #[test]
    fn clean_text_is_not_copied() {
        assert!(matches!(redact_text("nothing to see"), Cow::Borrowed(_)));
    }
}
