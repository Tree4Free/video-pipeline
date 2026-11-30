//! Core-NATS-Abonnements für Heartbeats und Encode-Fortschritt.
//!
//! Nur nicht persistente Live-Subjects werden direkt abonniert (siehe [`LIVE_SUBJECTS`]); alles
//! Persistente, auch `encode.completed`/`failed`, kommt ausschließlich über den Consumer
//! `catalog-all` (`projection::consumer`), der das Live-Fortschrittsbild danach bereinigt.

use std::sync::Arc;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{EncodeProgressV1, ServiceHeartbeatV1};
use vp_common::message::Message;
use vp_common::nats::decode;

use super::progress::LiveProgress;
use super::services::ServiceRegistry;
use super::{SWEEP_INTERVAL, system_clock};

/// Core subscriptions of the catalog. Must be non-persistent subjects consumed by `catalog`
/// in `schemas/catalog.json`, otherwise `nats.conf` denies them (test below).
pub const LIVE_SUBJECTS: [&str; 2] = [ServiceHeartbeatV1::SUBJECT, EncodeProgressV1::SUBJECT];

/// Verarbeitet eine Nachricht; Fehler werden protokolliert und übersprungen.
pub async fn handle(
    subject: &str,
    payload: &[u8],
    services: &ServiceRegistry,
    progress: &LiveProgress,
) {
    let now = system_clock()();
    let result: Result<(), vp_common::nats::DecodeError> = async {
        match subject {
            ServiceHeartbeatV1::SUBJECT => {
                let m = decode::<ServiceHeartbeatV1>(payload)?;
                services.record(m.envelope.source.as_str(), m.payload, now);
            }
            EncodeProgressV1::SUBJECT => {
                let m = decode::<EncodeProgressV1>(payload)?;
                progress
                    .record(&m.payload, m.envelope.source.as_str(), now)
                    .await;
            }
            _ => tracing::debug!(subject, "ignoring unexpected live subject"),
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::warn!(subject, error = %e, "ignoring malformed live message");
    }
}

/// Abonniert die Live-Subjects, bis `shutdown` ausgelöst wird; ruft alle 5 s `sweep` auf.
pub async fn run(
    client: async_nats::Client,
    services: Arc<ServiceRegistry>,
    progress: Arc<LiveProgress>,
    shutdown: CancellationToken,
) -> Result<(), async_nats::SubscribeError> {
    let mut subs = Vec::new();
    for s in LIVE_SUBJECTS {
        subs.push(client.subscribe(s).await?);
    }
    let mut stream = futures::stream::select_all(subs);
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            _ = ticker.tick() => {
                services.sweep();
                progress.sweep();
            }
            msg = stream.next() => match msg {
                Some(m) => handle(m.subject.as_str(), &m.payload, &services, &progress).await,
                None => return Ok(()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LIVE_SUBJECTS;

    #[test]
    fn live_subjects_are_non_persistent_catalog_consumers() {
        let doc: serde_json::Value =
            serde_json::from_str(include_str!("../../../../schemas/catalog.json")).unwrap();
        let subjects = doc["entries"].as_array().expect("entries array");
        for name in LIVE_SUBJECTS {
            let s = subjects
                .iter()
                .find(|s| s["subject"] == name)
                .unwrap_or_else(|| panic!("{name} missing in catalog.json"));
            assert_eq!(s["persistent"], false, "{name} must not be persistent");
            assert!(
                s["consumers"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|c| c == "catalog")),
                "{name}: catalog must be a consumer"
            );
        }
    }
}
