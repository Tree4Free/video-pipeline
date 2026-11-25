//! Umschläge aus `build_envelope` validieren gegen `schemas/envelope.schema.json` (Issue #9).

use std::path::{Path, PathBuf};

use serde_json::Value;
use vp_common::generated::{VideoId, VideoProbedV1};
use vp_common::nats::{EventContext, Source, build_envelope};

const BASE: &str = "https://schemas.video-pipeline.invalid/";

fn schemas_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn validator() -> jsonschema::Validator {
    let root = schemas_dir();
    let mut registry = jsonschema::Registry::new();
    for rel in ["envelope.schema.json", "defs/ulid.schema.json"] {
        registry = registry
            .add(format!("{BASE}{rel}"), read_json(&root.join(rel)))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::json!({ "$ref": format!("{BASE}envelope.schema.json") }))
        .unwrap()
}

fn probed() -> VideoProbedV1 {
    let example = read_json(&schemas_dir().join("examples/video.probed.v1.json"));
    serde_json::from_value(example["data"].clone()).unwrap()
}

#[test]
fn built_envelopes_validate_against_schema() {
    let v = validator();
    let src = Source::new("analyzer", "nas-01").unwrap();
    let video_id: VideoId = serde_json::from_value("01JD7W3K5Q8Z9X2M4N6P8R0T1V".into()).unwrap();

    let first = build_envelope(&probed(), &src, &EventContext::for_video(&video_id)).unwrap();
    let second = build_envelope(&probed(), &src, &EventContext::caused_by(&first)).unwrap();
    for env in [&first, &second] {
        let value = serde_json::to_value(env).unwrap();
        let errors: Vec<String> = v.iter_errors(&value).map(|e| e.to_string()).collect();
        assert!(errors.is_empty(), "{errors:#?}\n{value:#}");
    }
    assert_eq!(second.correlation_id, first.correlation_id);
    assert_eq!(second.causation_id.as_ref(), Some(&first.id));
}
