//! Roundtrip der generierten Typen gegen `schemas/` (Issue #8).
//!
//! Alle Beispiele werden über [`vp_common::generated::CATALOG`] gefunden (nicht über das
//! Dateisystem), damit kein Katalogeintrag vergessen wird.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use vp_common::generated::{
    AnalyzerConfig, CATALOG, CatalogConfig, EncodeProgressV1, EncodeRequestedV1, EncoderConfig,
    Envelope, HashServiceConfig, LogicalPath, QUERIES, SorterConfig, TrashPurgeV1, VideoProbedV1,
    catalog_entry, roundtrip_payload, roundtrip_query_body,
};
use vp_common::message::{Message, MessageKind, Query};

const BASE: &str = "https://schemas.video-pipeline.invalid/";

fn schemas_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(
        &fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    )
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn collect_schema_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n != "examples" && n != "tests")
            {
                collect_schema_files(&path, out);
            }
        } else if path.to_string_lossy().ends_with(".schema.json") {
            out.push(path);
        }
    }
}

/// Validator für das Originalschema `rel` (z. B. `events/video.probed.v1.schema.json`);
/// alle Schemadateien sind registriert, damit relative `$ref`s aufgelöst werden.
fn validator(rel: &str) -> jsonschema::Validator {
    let root = schemas_dir();
    let mut files = Vec::new();
    collect_schema_files(&root, &mut files);
    let mut registry = jsonschema::Registry::new();
    for file in files {
        let rel_path = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        registry = registry
            .add(format!("{BASE}{rel_path}"), read_json(&file))
            .unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::json!({ "$ref": format!("{BASE}{rel}") }))
        .unwrap()
}

fn assert_valid(v: &jsonschema::Validator, what: &str, value: &Value) {
    let errors: Vec<String> = v
        .iter_errors(value)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{what}: {errors:#?}\n{value:#}");
}

/// Gleichheit des Originals mit dem re-serialisierten Wert. Zusätzliche Schlüssel im
/// Ergebnis sind erlaubt (typify serialisiert Felder mit Schema-`default` immer), `null` und leere
/// Arrays dürfen fehlen; alles übrige aus dem Original muss unverändert vorhanden sein.
fn assert_json_matches_with_defaults(path: &str, original: &Value, actual: &Value) {
    match (original, actual) {
        (Value::Object(o), Value::Object(a)) => {
            for (k, ov) in o {
                match a.get(k) {
                    Some(av) => assert_json_matches_with_defaults(&format!("{path}/{k}"), ov, av),
                    // typify lässt `None` und leere Arrays (Default `[]`) beim Serialisieren weg.
                    None => assert!(
                        ov.is_null() || ov.as_array().is_some_and(Vec::is_empty),
                        "{path}/{k} fehlt nach Roundtrip"
                    ),
                }
            }
        }
        (Value::Array(o), Value::Array(a)) => {
            assert_eq!(o.len(), a.len(), "{path}: Arraylänge");
            for (i, (ov, av)) in o.iter().zip(a).enumerate() {
                assert_json_matches_with_defaults(&format!("{path}/{i}"), ov, av);
            }
        }
        (Value::Number(o), Value::Number(a)) => {
            assert_eq!(o.as_f64(), a.as_f64(), "{path}");
        }
        _ => assert_eq!(original, actual, "{path}"),
    }
}

#[test]
fn all_catalog_examples_roundtrip() {
    let root = schemas_dir();
    let envelope_validator = validator("envelope.schema.json");
    assert!(!CATALOG.is_empty());
    for entry in CATALOG {
        let name = format!("{} v{}", entry.r#type, entry.version);
        let example = read_json(&root.join(entry.example));

        // Umschlag
        let envelope: Envelope = serde_json::from_value(example.clone())
            .unwrap_or_else(|e| panic!("{name}: Envelope: {e}"));
        let envelope_json = serde_json::to_value(&envelope).unwrap();
        assert_json_matches_with_defaults(&name, &example, &envelope_json);
        assert_valid(
            &envelope_validator,
            &format!("{name} (Envelope)"),
            &envelope_json,
        );
        assert_eq!(envelope, serde_json::from_value(envelope_json).unwrap());

        // Payload
        assert_eq!(
            envelope.type_.to_string(),
            entry.r#type,
            "{name}: type im Beispiel"
        );
        assert_eq!(
            envelope.version.get(),
            u64::from(entry.version),
            "{name}: version im Beispiel"
        );
        let data = example["data"].clone();
        let reserialized = roundtrip_payload(entry.r#type, entry.version, data.clone())
            .unwrap_or_else(|e| panic!("{name}: Payload: {e}"));
        assert_json_matches_with_defaults(&format!("{name}/data"), &data, &reserialized);
        let payload_validator = validator(entry.schema);
        assert_valid(
            &payload_validator,
            &format!("{name} (Payload)"),
            &reserialized,
        );
        // Zweiter Durchlauf ändert nichts mehr.
        let again = roundtrip_payload(entry.r#type, entry.version, reserialized.clone()).unwrap();
        assert_eq!(reserialized, again, "{name}: Roundtrip nicht stabil");
    }
}

#[test]
fn all_query_examples_roundtrip() {
    let root = schemas_dir();
    let catalog = read_json(&root.join("catalog.json"));
    let queries = catalog["queries"].as_array().unwrap();
    assert_eq!(queries.len(), QUERIES.len());
    assert_eq!(QUERIES.len(), 4);
    for (raw, entry) in queries.iter().zip(QUERIES) {
        assert_eq!(raw["subject"], entry.subject);
        assert_eq!(raw["name"], entry.name);
        for (side, schema, example) in [
            (
                "request",
                entry.request_schema,
                raw["request_example"].as_str().unwrap(),
            ),
            (
                "response",
                entry.response_schema,
                raw["response_example"].as_str().unwrap(),
            ),
        ] {
            let what = format!("{} {side}", entry.name);
            let body = read_json(&root.join(example));
            assert_valid(&validator(schema), &what, &body);
            let out = roundtrip_query_body(entry.name, entry.version, side, body.clone())
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_json_matches_with_defaults(&what, &body, &out);
            assert_valid(
                &validator(schema),
                &format!("{what} (reserialisiert)"),
                &out,
            );
        }
    }
}

#[test]
fn query_trait_binds_subject_and_response() {
    assert_eq!(
        <vp_common::generated::CatalogVideoGetRequestV1 as Query>::SUBJECT,
        "vp.catalog.video.get"
    );
    fn response_of<Q: Query>() -> &'static str {
        std::any::type_name::<Q::Response>()
    }
    assert!(
        response_of::<vp_common::generated::CatalogHashesExportRequestV1>()
            .ends_with("CatalogHashesExportResponseV1")
    );
    assert!(roundtrip_query_body("nope", 1, "request", serde_json::json!({})).is_err());
}

fn config_roundtrip<T>(service: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let root = schemas_dir();
    let example = read_json(&root.join(format!("examples/config/{service}.json")));
    let typed: T =
        serde_json::from_value(example.clone()).unwrap_or_else(|e| panic!("{service}: {e}"));
    let value = serde_json::to_value(&typed).unwrap();
    assert_json_matches_with_defaults(service, &example, &value);
    assert_valid(
        &validator(&format!("config/{service}.schema.json")),
        service,
        &value,
    );
    assert_eq!(typed, serde_json::from_value::<T>(value).unwrap());
}

#[test]
fn all_config_examples_roundtrip() {
    config_roundtrip::<AnalyzerConfig>("analyzer");
    config_roundtrip::<CatalogConfig>("catalog");
    config_roundtrip::<EncoderConfig>("encoder");
    config_roundtrip::<HashServiceConfig>("hash-service");
    config_roundtrip::<SorterConfig>("sorter");
    // Jede Beispieldatei ist oben abgedeckt.
    let mut examples: Vec<String> = fs::read_dir(schemas_dir().join("examples/config"))
        .unwrap()
        .map(|e| {
            e.unwrap()
                .path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    examples.sort();
    assert_eq!(
        examples,
        ["analyzer", "catalog", "encoder", "hash-service", "sorter"]
    );
}

#[test]
fn reserialized_payloads_validate_against_schema() {
    // Abgedeckt in `all_catalog_examples_roundtrip`; hier der Gegentest, dass das
    // Originalschema ungültige Payloads tatsächlich ablehnt.
    let v = validator("events/video.probed.v1.schema.json");
    assert!(!v.is_valid(&serde_json::json!({ "video_id": "nope" })));
}

#[test]
fn catalog_covers_all_schema_files() {
    let root = schemas_dir();
    let in_catalog: BTreeSet<&str> = CATALOG.iter().map(|e| e.schema).collect();
    let mut on_disk = BTreeSet::new();
    for dir in ["events", "commands"] {
        for entry in fs::read_dir(root.join(dir)).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            if name.ends_with(".schema.json") {
                on_disk.insert(format!("{dir}/{name}"));
            }
        }
    }
    let on_disk_refs: BTreeSet<&str> = on_disk.iter().map(String::as_str).collect();
    assert_eq!(in_catalog, on_disk_refs);
    // catalog.json selbst ist die Quelle.
    let catalog = read_json(&root.join("catalog.json"));
    assert_eq!(catalog["entries"].as_array().unwrap().len(), CATALOG.len());
}

#[test]
fn message_consts_match_catalog() {
    assert_eq!(
        <EncodeRequestedV1 as Message>::SUBJECT,
        "vp.encode.requested"
    );
    assert_eq!(<EncodeRequestedV1 as Message>::KIND, MessageKind::Command);
    assert_eq!(<EncodeProgressV1 as Message>::STREAM, None);
    assert_eq!(<VideoProbedV1 as Message>::TYPE, "video.probed");
    assert_eq!(<VideoProbedV1 as Message>::STREAM, Some("VP_EVENTS"));
    let entry = catalog_entry("video.probed", 1).unwrap();
    assert_eq!(entry.subject, <VideoProbedV1 as Message>::SUBJECT);
    assert!(catalog_entry("video.probed", 99).is_none());
}

#[test]
fn logical_path_rejects_absolute_and_dotdot() {
    for bad in ["/abs/x.mkv", "a/../b", "C:/x", "a//b", ""] {
        assert!(
            serde_json::from_value::<LogicalPath>(Value::String(bad.into())).is_err(),
            "{bad:?} muss abgelehnt werden"
        );
    }
    assert!(
        serde_json::from_value::<LogicalPath>(Value::String("work/01JD/original.mkv".into()))
            .is_ok()
    );
}

#[test]
fn envelope_rejects_unknown_field() {
    let mut example = read_json(&schemas_dir().join("examples/video.probed.v1.json"));
    example["unexpected"] = Value::Bool(true);
    assert!(serde_json::from_value::<Envelope>(example).is_err());
}

#[test]
fn trash_purge_payload_roundtrips_both_variants() {
    // `oneOf` ist codegen-only vereinfacht; die Beispiele prüfen beide Varianten.
    let by_ids =
        serde_json::json!({ "requested_by": "roli", "trash_ids": ["01JD7W3K5Q8Z9X2M4N6P8R0T1V"] });
    let all = serde_json::json!({ "requested_by": "roli", "all": true });
    for v in [by_ids, all] {
        let typed: TrashPurgeV1 = serde_json::from_value(v.clone()).unwrap();
        assert_json_matches_with_defaults("trash.purge", &v, &serde_json::to_value(typed).unwrap());
    }
}

/// v0.6-Payloads ohne die ab v0.7 optionalen Felder bleiben les- und rückschreibbar.
#[test]
fn v06_encode_requested_without_new_fields_roundtrips() {
    let example = read_json(&schemas_dir().join("examples/encode.requested.v1.json"));
    let mut data = example["data"].clone();
    data.as_object_mut().unwrap().remove("source_sha256");
    let parsed: vp_common::generated::EncodeRequestedV1 =
        serde_json::from_value(data.clone()).unwrap();
    assert!(parsed.source_sha256.is_none());
    assert_eq!(serde_json::to_value(&parsed).unwrap(), data);
}
