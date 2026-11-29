//! Changed fields between two configuration values as JSON pointers.

use serde_json::Value;

/// Pointers of the fields that differ between `old` and `new`.
///
/// Objects are compared key by key; added or removed keys are reported as the key itself.
/// Arrays and scalars count as one leaf (the whole array is reported when it differs).
/// The result is sorted and free of duplicates.
pub fn diff_paths(old: &Value, new: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk(old, new, &mut String::new(), &mut out);
    out.sort();
    out.dedup();
    out
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn walk(old: &Value, new: &Value, path: &mut String, out: &mut Vec<String>) {
    match (old, new) {
        (Value::Object(o), Value::Object(n)) => {
            for (k, ov) in o {
                let len = path.len();
                path.push('/');
                path.push_str(&escape(k));
                match n.get(k) {
                    Some(nv) => walk(ov, nv, path, out),
                    None => out.push(path.clone()),
                }
                path.truncate(len);
            }
            for k in n.keys().filter(|k| !o.contains_key(*k)) {
                out.push(format!("{path}/{}", escape(k)));
            }
        }
        (o, n) if o == n => {}
        // Root replaced by a different type: report the root as "/".
        _ => out.push(if path.is_empty() {
            "/".into()
        } else {
            path.clone()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn equal_values_have_no_diff() {
        assert!(diff_paths(&json!({"a": {"b": 1}}), &json!({"a": {"b": 1}})).is_empty());
    }

    #[test]
    fn nested_leaf_changes() {
        let old = json!({"thresholds": {"distance_tolerance": 31, "x": 1}, "name": "a"});
        let new = json!({"thresholds": {"distance_tolerance": 40, "x": 1}, "name": "a"});
        assert_eq!(diff_paths(&old, &new), ["/thresholds/distance_tolerance"]);
    }

    #[test]
    fn arrays_are_compared_as_a_whole() {
        let old = json!({"separators": [" - ", " – "]});
        let new = json!({"separators": [" - "]});
        assert_eq!(diff_paths(&old, &new), ["/separators"]);
    }

    #[test]
    fn added_and_removed_keys() {
        let old = json!({"a": 1, "b": {"c": 1}});
        let new = json!({"a": 1, "d": {"e": 2}});
        assert_eq!(diff_paths(&old, &new), ["/b", "/d"]);
    }

    #[test]
    fn keys_are_escaped() {
        let old = json!({"a/b": 1, "c~d": 1});
        let new = json!({"a/b": 2, "c~d": 2});
        assert_eq!(diff_paths(&old, &new), ["/a~1b", "/c~0d"]);
    }

    #[test]
    fn type_change_reports_the_field() {
        let old = json!({"a": {"b": 1}});
        let new = json!({"a": 5});
        assert_eq!(diff_paths(&old, &new), ["/a"]);
    }
}
