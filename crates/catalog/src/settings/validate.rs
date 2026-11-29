//! Validation of a stored configuration overlay.
//!
//! The catalog stores only the overlay on top of the defaults (like the services read it:
//! `vp_common::config::effective_config`). So the overlay is merged with the defaults and the
//! result is validated against the JSON schema and deserialized into the generated type. The
//! catalog thereby accepts exactly what the services would accept.

use serde_json::Value;
use vp_common::config::{ServiceConfig, merge_defaults};
use vp_common::generated::{
    AnalyzerConfig, CatalogConfig, EncoderConfig, HashServiceConfig, SorterConfig,
};

use super::ConfigKey;

/// One violation: JSON pointer into the submitted value (merged with defaults) and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub pointer: String,
    pub message: String,
}

pub fn validate(key: ConfigKey, value: &Value) -> Result<(), Vec<ValidationIssue>> {
    match key {
        ConfigKey::Analyzer => check::<AnalyzerConfig>(value),
        ConfigKey::HashService => check::<HashServiceConfig>(value),
        ConfigKey::Encoder => check::<EncoderConfig>(value),
        ConfigKey::Sorter => check::<SorterConfig>(value),
        ConfigKey::Catalog => check::<CatalogConfig>(value),
    }
}

fn check<C: ServiceConfig>(value: &Value) -> Result<(), Vec<ValidationIssue>> {
    if !value.is_object() {
        return Err(vec![ValidationIssue {
            pointer: String::new(),
            message: "configuration must be a JSON object".into(),
        }]);
    }
    let defaults: Value = serde_json::from_str(C::DEFAULTS).expect("defaults are valid JSON");
    let merged = merge_defaults(&defaults, value);
    let mut issues: Vec<ValidationIssue> = C::validator()
        .iter_errors(&merged)
        .map(|e| ValidationIssue {
            pointer: e.instance_path().to_string(),
            message: e.to_string(),
        })
        .collect();
    if issues.is_empty() {
        if let Err(e) = serde_json::from_value::<C>(merged) {
            issues.push(ValidationIssue {
                pointer: String::new(),
                message: format!("does not match the service type: {e}"),
            });
        }
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(issues)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn example(key: ConfigKey) -> Value {
        let path = format!(
            "{}/../../schemas/examples/config/{}.json",
            env!("CARGO_MANIFEST_DIR"),
            key.as_str()
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn examples_and_empty_overlay_are_valid_for_every_key() {
        for key in ConfigKey::ALL {
            assert_eq!(validate(key, &example(key)), Ok(()), "{}", key.as_str());
            assert_eq!(validate(key, &json!({})), Ok(()), "{}", key.as_str());
        }
    }

    #[test]
    fn unknown_field_is_rejected_for_every_key() {
        for key in ConfigKey::ALL {
            let mut v = example(key);
            v["definitely_not_a_field"] = json!(1);
            let issues = validate(key, &v).expect_err(key.as_str());
            assert!(!issues.is_empty(), "{}", key.as_str());
            assert!(issues.iter().all(|i| !i.message.is_empty()));
        }
    }

    #[test]
    fn wrong_type_names_the_pointer() {
        let v = json!({"separators": "not-an-array"});
        let issues = validate(ConfigKey::Sorter, &v).unwrap_err();
        assert!(
            issues.iter().any(|i| i.pointer == "/separators"),
            "{issues:?}"
        );
    }

    #[test]
    fn non_object_is_rejected() {
        let issues = validate(ConfigKey::Sorter, &json!([1])).unwrap_err();
        assert_eq!(issues[0].pointer, "");
    }
}
