//! Stream-Konfiguration (Referenz: `deploy/nats/jetstream/*.json`) und idempotentes Anlegen.
//!
//! Das Rust-Image hat keinen Zugriff auf `deploy/`; die Werte stehen deshalb hier und werden
//! vom Test `stream_configs_match_reference_json` gegen die JSON-Dateien geprüft.

use std::time::Duration;

use async_nats::jetstream::{
    self,
    stream::{Config, DiscardPolicy, RetentionPolicy, StorageType},
};

use super::{NatsError, js_err};

pub const STREAM_EVENTS: &str = "VP_EVENTS";
pub const STREAM_HASH: &str = "VP_HASH";
pub const STREAM_ENCODE: &str = "VP_ENCODE";

/// Wer darf Streams ändern? Worker nur anlegen, der Catalog auch aktualisieren (#76).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamSetup {
    /// Fehlende Streams anlegen; Abweichungen nur loggen.
    CreateOnly,
    /// Fehlende Streams anlegen, abweichende per `STREAM.UPDATE` angleichen.
    CreateOrUpdate,
}

/// Sollkonfiguration aller Pipeline-Streams.
pub fn stream_configs() -> Vec<Config> {
    let base = Config {
        storage: StorageType::File,
        num_replicas: 1,
        max_consumers: -1,
        max_messages: -1,
        max_messages_per_subject: -1,
        max_age: Duration::ZERO,
        duplicate_window: Duration::from_secs(120),
        ..Default::default()
    };
    vec![
        Config {
            name: STREAM_EVENTS.into(),
            description: Some(
                "Event-Log der Video-Pipeline: alle persistenten Events und Commands (Design-Doc 4.3)"
                    .into(),
            ),
            subjects: [
                "vp.file.>",
                "vp.video.>",
                "vp.match.>",
                "vp.encode.started",
                "vp.encode.completed",
                "vp.encode.failed",
                "vp.encode.select",
                "vp.encode.scheduled",
                "vp.encode.skipped",
                "vp.verify.>",
                "vp.sort.>",
                "vp.artist.>",
                "vp.library.>",
                "vp.reject.>",
                "vp.trash.>",
                "vp.duplicate.>",
                "vp.job.>",
                "vp.config.>",
                "vp.service.pause",
                "vp.service.resume",
            ]
            .map(String::from)
            .to_vec(),
            retention: RetentionPolicy::Limits,
            max_bytes: 10_737_418_240,
            max_message_size: 4_194_304,
            discard: DiscardPolicy::Old,
            allow_direct: true,
            deny_delete: true,
            ..base.clone()
        },
        Config {
            name: STREAM_HASH.into(),
            description: Some(
                "Work-Queue der Hash-Aufträge (vp.hash.requested, Design-Doc 4.3)".into(),
            ),
            subjects: vec!["vp.hash.requested".into()],
            retention: RetentionPolicy::WorkQueue,
            max_bytes: 1_073_741_824,
            max_message_size: 1_048_576,
            discard: DiscardPolicy::New,
            ..base.clone()
        },
        Config {
            name: STREAM_ENCODE.into(),
            description: Some(
                "Work-Queues der Encoding-Aufträge, ein Subject je Profil (Design-Doc 4.4)".into(),
            ),
            subjects: vec!["vp.encode.requested.*".into()],
            retention: RetentionPolicy::WorkQueue,
            max_bytes: 1_073_741_824,
            max_message_size: 1_048_576,
            discard: DiscardPolicy::New,
            ..base
        },
    ]
}

/// Passt `filter` (ggf. mit Wildcards) vollständig in das Subject-Muster `pattern`?
pub(crate) fn pattern_covers(pattern: &str, filter: &str) -> bool {
    let mut p = pattern.split('.');
    let mut f = filter.split('.');
    loop {
        match (p.next(), f.next()) {
            (Some(">"), Some(_)) => return true,
            (Some("*"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Stream, der das Subject (oder den Filter) `subject` speichert.
pub fn stream_for_subject(subject: &str) -> Option<String> {
    stream_configs()
        .into_iter()
        .find(|c| c.subjects.iter().any(|s| pattern_covers(s, subject)))
        .map(|c| c.name)
}

/// Felder, die wir selbst setzen und die der Server unverändert zurückgibt.
fn differences(existing: &Config, wanted: &Config) -> Vec<String> {
    let mut out = Vec::new();
    macro_rules! cmp {
        ($($f:ident),+) => {$(
            if existing.$f != wanted.$f {
                out.push(format!("{}: {:?} statt {:?}", stringify!($f), existing.$f, wanted.$f));
            }
        )+};
    }
    cmp!(
        subjects,
        retention,
        storage,
        num_replicas,
        max_consumers,
        max_messages,
        max_bytes,
        max_age,
        max_message_size,
        max_messages_per_subject,
        discard,
        duplicate_window,
        allow_direct,
        deny_delete,
        deny_purge
    );
    out
}

/// Legt fehlende Streams an. Ein vorhandener Stream erhält nie ein zweites `CREATE`
/// (der Server prüft dabei `max_file_store` erneut, siehe `deploy/nats/README.md`).
pub async fn ensure_streams(js: &jetstream::Context, mode: StreamSetup) -> Result<(), NatsError> {
    for wanted in stream_configs() {
        let name = wanted.name.clone();
        match js.get_stream(&name).await {
            Ok(mut stream) => {
                let info = stream.info().await.map_err(js_err)?;
                let diff = differences(&info.config, &wanted);
                if diff.is_empty() {
                    continue;
                }
                match mode {
                    StreamSetup::CreateOnly => tracing::warn!(
                        stream = %name,
                        unterschiede = %diff.join("; "),
                        "Stream weicht von der Referenz ab (CreateOnly: unverändert gelassen)"
                    ),
                    StreamSetup::CreateOrUpdate => {
                        tracing::info!(stream = %name, unterschiede = %diff.join("; "), "Stream wird angepasst");
                        js.update_stream(wanted).await.map_err(js_err)?;
                    }
                }
            }
            Err(e) if is_not_found(&e) => {
                tracing::info!(stream = %name, "Stream wird angelegt");
                js.create_stream(wanted).await.map_err(js_err)?;
            }
            Err(e) => return Err(js_err(e)),
        }
    }
    Ok(())
}

fn is_not_found(e: &jetstream::context::GetStreamError) -> bool {
    use jetstream::context::GetStreamErrorKind;
    matches!(e.kind(), GetStreamErrorKind::JetStream(err) if err.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_map_to_streams() {
        assert_eq!(
            stream_for_subject("vp.match.completed").as_deref(),
            Some("VP_EVENTS")
        );
        assert_eq!(stream_for_subject("vp.job.>").as_deref(), Some("VP_EVENTS"));
        assert_eq!(
            stream_for_subject("vp.hash.requested").as_deref(),
            Some("VP_HASH")
        );
        assert_eq!(
            stream_for_subject("vp.encode.requested.av1_svt_essential").as_deref(),
            Some("VP_ENCODE")
        );
        assert_eq!(
            stream_for_subject("vp.encode.requested.*").as_deref(),
            Some("VP_ENCODE")
        );
        assert_eq!(
            stream_for_subject("vp.encode.started").as_deref(),
            Some("VP_EVENTS")
        );
        for subject in [
            "vp.encode.select",
            "vp.encode.scheduled",
            "vp.encode.skipped",
            "vp.sort.requested",
            "vp.library.reencoded",
        ] {
            assert_eq!(stream_for_subject(subject).as_deref(), Some("VP_EVENTS"));
        }
        assert_eq!(
            stream_for_subject("vp.encode.requested.av1-svt-essential").as_deref(),
            Some("VP_ENCODE")
        );
        assert_eq!(stream_for_subject("vp.encode.progress"), None);
        assert_eq!(stream_for_subject("vp.service.heartbeat"), None);
    }

    #[test]
    fn differences_detects_changes() {
        let a = stream_configs().remove(0);
        let mut b = a.clone();
        assert!(differences(&a, &b).is_empty());
        b.max_bytes = 1;
        assert_eq!(differences(&a, &b).len(), 1);
    }
}
