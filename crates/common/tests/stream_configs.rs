//! `stream_configs()` muss der Referenz in `deploy/nats/jetstream/*.json` entsprechen.

use std::path::Path;
use std::time::Duration;

use async_nats::jetstream::stream::{DiscardPolicy, RetentionPolicy, StorageType};
use serde_json::Value;
use vp_common::nats::stream_configs;

#[test]
fn stream_configs_match_reference_json() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/nats/jetstream");
    let configs = stream_configs();
    assert_eq!(configs.len(), 3);
    for cfg in configs {
        let path = dir.join(format!("{}.json", cfg.name));
        let json: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let int = |k: &str| json[k].as_i64().unwrap_or_else(|| panic!("{k} fehlt"));
        let dur = |k: &str| Duration::from_nanos(json[k].as_u64().unwrap());
        let name = &cfg.name;

        assert_eq!(json["name"], cfg.name.as_str());
        assert_eq!(
            json["description"].as_str(),
            cfg.description.as_deref(),
            "{name}"
        );
        let subjects: Vec<&str> = json["subjects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(subjects, cfg.subjects, "{name}: subjects");
        let retention = match json["retention"].as_str().unwrap() {
            "limits" => RetentionPolicy::Limits,
            "workqueue" => RetentionPolicy::WorkQueue,
            "interest" => RetentionPolicy::Interest,
            other => panic!("unbekannt: {other}"),
        };
        assert_eq!(retention, cfg.retention, "{name}: retention");
        assert_eq!(json["storage"], "file");
        assert_eq!(cfg.storage, StorageType::File);
        let discard = match json["discard"].as_str().unwrap() {
            "old" => DiscardPolicy::Old,
            _ => DiscardPolicy::New,
        };
        assert_eq!(discard, cfg.discard, "{name}: discard");
        assert_eq!(int("num_replicas"), cfg.num_replicas as i64, "{name}");
        assert_eq!(int("max_consumers"), i64::from(cfg.max_consumers), "{name}");
        assert_eq!(int("max_msgs"), cfg.max_messages, "{name}");
        assert_eq!(int("max_bytes"), cfg.max_bytes, "{name}");
        assert_eq!(
            int("max_msg_size"),
            i64::from(cfg.max_message_size),
            "{name}"
        );
        assert_eq!(
            int("max_msgs_per_subject"),
            cfg.max_messages_per_subject,
            "{name}"
        );
        assert_eq!(dur("max_age"), cfg.max_age, "{name}: max_age");
        assert_eq!(
            dur("duplicate_window"),
            cfg.duplicate_window,
            "{name}: duplicate_window"
        );
        assert_eq!(
            json["allow_direct"].as_bool().unwrap(),
            cfg.allow_direct,
            "{name}"
        );
        assert_eq!(
            json["deny_delete"].as_bool().unwrap(),
            cfg.deny_delete,
            "{name}"
        );
        assert_eq!(
            json["deny_purge"].as_bool().unwrap(),
            cfg.deny_purge,
            "{name}"
        );
    }
}
