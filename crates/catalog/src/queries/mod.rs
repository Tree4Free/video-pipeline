//! NATS-Abfrage-Schnittstelle des Catalogs (Request/Reply ohne Umschlag, Design-Doc 4.3, 8.1).
//!
//! Die Fachlogik besteht aus reinen Funktionen auf `&Connection` ([`hashes_export`],
//! [`video_get`], [`artists_list`], [`dispatch`]); [`run`] bindet sie an NATS. Fehler werden
//! über die Header `Nats-Service-Error` und `Nats-Service-Error-Code` gemeldet (400/404/500),
//! der Body ist dann leer.

mod artists;
mod hashes;
mod video;

use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use vp_common::generated::{
    CatalogArtistsListRequestV1, CatalogHashesExportRequestV1, CatalogVideoGetRequestV1,
};
use vp_common::message::Query;

use crate::db::Readers;

pub use artists::artists_list;
pub use hashes::{hashes_export, hashes_export_with_limit};
pub use video::video_get;

/// Obergrenze für eine serialisierte Antwort (NATS-Limit 8 MB, Server 1 MB-Default angehoben).
pub const MAX_REPLY_BYTES: usize = 3_500_000;

/// Queue-Group: bei mehreren Catalog-Instanzen antwortet genau eine.
const QUEUE_GROUP: &str = "catalog";
/// Gleichzeitig bearbeitete Abfragen (= Anzahl Leseverbindungen).
const CONCURRENCY: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl QueryError {
    pub fn code(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::NotFound(_) => 404,
            Self::Internal(_) => 500,
        }
    }

    /// Fehler-Header als Wertepaare (`Nats-Service-Error`, `Nats-Service-Error-Code`).
    pub fn headers(&self) -> [(&'static str, String); 2] {
        [
            (vp_common::nats::query::ERROR_HEADER, self.to_string()),
            (
                vp_common::nats::query::ERROR_CODE_HEADER,
                self.code().to_string(),
            ),
        ]
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, QueryError> {
    let body = if body.iter().all(u8::is_ascii_whitespace) {
        b"{}".as_slice()
    } else {
        body
    };
    serde_json::from_slice(body).map_err(|e| QueryError::BadRequest(e.to_string()))
}

fn encode<T: serde::Serialize>(v: &T) -> Result<Vec<u8>, QueryError> {
    serde_json::to_vec(v).map_err(|e| QueryError::Internal(e.to_string()))
}

/// Beantwortet eine Anfrage (JSON rein, JSON raus).
pub fn dispatch(
    subject: &str,
    body: &[u8],
    conn: &rusqlite::Connection,
) -> Result<Vec<u8>, QueryError> {
    match subject {
        CatalogHashesExportRequestV1::SUBJECT => encode(&hashes_export(conn, &parse(body)?)?),
        CatalogVideoGetRequestV1::SUBJECT => encode(&video_get(conn, &parse(body)?)?),
        CatalogArtistsListRequestV1::SUBJECT => encode(&artists_list(conn, &parse(body)?)?),
        other => Err(QueryError::NotFound(format!("unknown subject {other}"))),
    }
}

/// Bedient die drei Abfrage-Subjects, bis `shutdown` ausgelöst wird.
pub async fn run(
    client: async_nats::Client,
    readers: Arc<Readers>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let subjects = [
        CatalogHashesExportRequestV1::SUBJECT,
        CatalogVideoGetRequestV1::SUBJECT,
        CatalogArtistsListRequestV1::SUBJECT,
    ];
    let mut subs = Vec::new();
    for s in subjects {
        subs.push(client.queue_subscribe(s, QUEUE_GROUP.into()).await?);
    }
    let mut merged = futures::stream::select_all(subs);
    let permits = Arc::new(Semaphore::new(CONCURRENCY));
    tracing::info!("catalog query responder started");
    loop {
        let msg = tokio::select! {
            () = shutdown.cancelled() => break,
            m = merged.next() => match m { Some(m) => m, None => break },
        };
        let Some(reply) = msg.reply.clone() else {
            tracing::warn!(subject = %msg.subject, "query without reply subject dropped");
            continue;
        };
        let Ok(permit) = permits.clone().acquire_owned().await else {
            break;
        };
        let (client, readers) = (client.clone(), readers.clone());
        tokio::spawn(async move {
            let subject = msg.subject.to_string();
            let body = msg.payload.to_vec();
            let result = readers
                .read(move |conn| Ok(dispatch(&subject, &body, conn)))
                .await;
            let result = result.unwrap_or_else(|e| Err(QueryError::Internal(e.to_string())));
            let sent = match result {
                Ok(bytes) => client.publish(reply, bytes.into()).await,
                Err(e) => {
                    if e.code() >= 500 {
                        tracing::error!(subject = %msg.subject, error = %e, "query failed");
                    }
                    let mut h = async_nats::HeaderMap::new();
                    for (k, v) in e.headers() {
                        h.insert(k, v.as_str());
                    }
                    client
                        .publish_with_headers(reply, h, Vec::new().into())
                        .await
                }
            };
            if let Err(e) = sent {
                tracing::warn!(error = %e, "cannot send query reply");
            }
            drop(permit);
        });
    }
    Ok(())
}
