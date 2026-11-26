//! Core-NATS-Abonnements für Heartbeats und Encode-Fortschritt.

use std::sync::Arc;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    EncodeCompletedV1, EncodeFailedV1, EncodeProgressV1, ServiceHeartbeatV1,
};
use vp_common::message::Message;
use vp_common::nats::decode;

use super::progress::LiveProgress;
use super::services::ServiceRegistry;
use super::{SWEEP_INTERVAL, system_clock};

enum Kind {
    Heartbeat,
    Progress,
    Finished,
}

/// Verarbeitet eine Nachricht; Fehler werden protokolliert und übersprungen.
pub async fn handle(
    subject: &str,
    payload: &[u8],
    services: &ServiceRegistry,
    progress: &LiveProgress,
) {
    let now = system_clock()();
    let kind = if subject == ServiceHeartbeatV1::SUBJECT {
        Kind::Heartbeat
    } else if subject == EncodeProgressV1::SUBJECT
        || subject.starts_with(&format!("{}.", EncodeProgressV1::SUBJECT))
    {
        Kind::Progress
    } else {
        Kind::Finished
    };
    let result: Result<(), vp_common::nats::DecodeError> = async {
        match kind {
            Kind::Heartbeat => {
                let m = decode::<ServiceHeartbeatV1>(payload)?;
                services.record(m.envelope.source.as_str(), m.payload, now);
            }
            Kind::Progress => {
                let m = decode::<EncodeProgressV1>(payload)?;
                progress
                    .record(&m.payload, m.envelope.source.as_str(), now)
                    .await;
            }
            Kind::Finished => {
                // `completed` und `failed` haben beide `video_id`; der Typ steht im Umschlag.
                if let Ok(m) = decode::<EncodeCompletedV1>(payload) {
                    progress.finish(&m.payload.video_id.to_string());
                } else {
                    let m = decode::<EncodeFailedV1>(payload)?;
                    progress.finish(&m.payload.video_id.to_string());
                }
            }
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
    let subjects = [
        ServiceHeartbeatV1::SUBJECT.to_owned(),
        EncodeProgressV1::SUBJECT.to_owned(),
        format!("{}.>", EncodeProgressV1::SUBJECT),
        EncodeCompletedV1::SUBJECT.to_owned(),
        EncodeFailedV1::SUBJECT.to_owned(),
    ];
    let mut subs = Vec::new();
    for s in subjects {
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
