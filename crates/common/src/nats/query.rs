//! Typisierter Client für die Request/Reply-Abfragen des Catalogs (Design-Doc 4.3, 8.1).
//!
//! Abfragen laufen über Core-NATS ohne Umschlag: JSON-Request, JSON-Antwort. Fehler meldet der
//! Server über die Header [`ERROR_HEADER`] / [`ERROR_CODE_HEADER`] (400/404/500) mit leerem Body.
//!
//! Aufrufer sind generisch über [`QueryClient`]; produktiv ist es [`NatsQueryClient`], in Tests
//! anderer Crates [`MockQueryClient`]. Wiederholungen/Backoff liegen beim Aufrufer
//! ([`QueryError::is_retryable`] hilft bei der Entscheidung).
//!
//! ```no_run
//! # async fn demo(nats: async_nats::Client) -> Result<(), Box<dyn std::error::Error>> {
//! use vp_common::generated::CatalogVideoGetRequestV1;
//! use vp_common::nats::query::{NatsQueryClient, QueryClient, DEFAULT_QUERY_TIMEOUT};
//!
//! let client = NatsQueryClient::new(nats, DEFAULT_QUERY_TIMEOUT);
//! let req: CatalogVideoGetRequestV1 =
//!     serde_json::from_value(serde_json::json!({ "video_id": "01JD7W3K5Q8Z9X2M4N6P8R0T1V" }))?;
//! match client.request(&req).await {
//!     Ok(video) => println!("{:?}", video.status),
//!     Err(e) if e.is_not_found() => println!("unbekannt"),
//!     Err(e) => return Err(e.into()),
//! }
//! # Ok(()) }
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::message::Query;

/// Header mit der Fehlermeldung des Catalog-Servers.
pub const ERROR_HEADER: &str = "Nats-Service-Error";
/// Header mit dem numerischen Fehlercode (400/404/500).
pub const ERROR_CODE_HEADER: &str = "Nats-Service-Error-Code";
/// Standard-Timeout einer Abfrage.
pub const DEFAULT_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Fehler einer Abfrage.
#[derive(Debug, Clone, thiserror::Error)]
pub enum QueryError {
    #[error("{subject}: Zeitüberschreitung")]
    Timeout { subject: String },
    #[error("{subject}: kein Responder erreichbar")]
    NoResponders { subject: String },
    #[error("{subject}: Dienstfehler {code}: {message}")]
    Service {
        subject: String,
        code: u16,
        message: String,
    },
    #[error("{subject}: Antwort nicht dekodierbar: {source}")]
    Decode {
        subject: String,
        #[source]
        source: Arc<serde_json::Error>,
    },
    #[error("Anfrage nicht serialisierbar: {0}")]
    Encode(#[source] Arc<serde_json::Error>),
    #[error("NATS: {0}")]
    Nats(String),
}

impl QueryError {
    /// Der Server hat mit 404 geantwortet.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Service { code: 404, .. })
    }

    /// Ein späterer Versuch kann gelingen (Timeout, kein Responder, NATS-Fehler, Server 5xx).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout { .. } | Self::NoResponders { .. } | Self::Nats(_) => true,
            Self::Service { code, .. } => *code >= 500,
            Self::Decode { .. } | Self::Encode(_) => false,
        }
    }
}

/// Wertet eine Antwortnachricht aus: erst die Fehler-Header, sonst den Body als `Q::Response`.
/// Ein nicht parsebarer Fehlercode zählt als 500.
pub fn decode_reply<Q: Query>(msg: &async_nats::Message) -> Result<Q::Response, QueryError> {
    let header = |name: &str| msg.headers.as_ref().and_then(|h| h.get(name));
    let code = header(ERROR_CODE_HEADER);
    let message = header(ERROR_HEADER);
    if code.is_some() || message.is_some() {
        let code = code
            .and_then(|c| c.as_str().trim().parse::<u16>().ok())
            .unwrap_or(500);
        return Err(QueryError::Service {
            subject: Q::SUBJECT.to_string(),
            code,
            message: message.map(|m| m.as_str().to_string()).unwrap_or_default(),
        });
    }
    serde_json::from_slice(&msg.payload).map_err(|e| QueryError::Decode {
        subject: Q::SUBJECT.to_string(),
        source: Arc::new(e),
    })
}

/// Schickt eine typisierte Abfrage und liefert die typisierte Antwort.
pub trait QueryClient: Send + Sync {
    fn request<Q: Query>(
        &self,
        q: &Q,
    ) -> impl Future<Output = Result<Q::Response, QueryError>> + Send;
}

/// [`QueryClient`] über eine echte NATS-Verbindung.
#[derive(Clone)]
pub struct NatsQueryClient {
    client: async_nats::Client,
    timeout: Duration,
}

impl NatsQueryClient {
    pub fn new(client: async_nats::Client, timeout: Duration) -> Self {
        Self { client, timeout }
    }
}

impl QueryClient for NatsQueryClient {
    async fn request<Q: Query>(&self, q: &Q) -> Result<Q::Response, QueryError> {
        use async_nats::client::RequestErrorKind as Kind;
        let subject = Q::SUBJECT;
        let body = serde_json::to_vec(q).map_err(|e| QueryError::Encode(Arc::new(e)))?;
        let req = async_nats::Request::new()
            .payload(body.into())
            .timeout(Some(self.timeout));
        // Äußerer Timeout als Sicherheitsnetz zusätzlich zu dem der Anfrage.
        let sent = tokio::time::timeout(
            self.timeout + Duration::from_secs(1),
            self.client.send_request(subject, req),
        )
        .await
        .map_err(|_| QueryError::Timeout {
            subject: subject.into(),
        })?;
        match sent {
            Ok(msg) => decode_reply::<Q>(&msg),
            Err(e) => Err(match e.kind() {
                Kind::TimedOut => QueryError::Timeout {
                    subject: subject.into(),
                },
                Kind::NoResponders => QueryError::NoResponders {
                    subject: subject.into(),
                },
                _ => QueryError::Nats(e.to_string()),
            }),
        }
    }
}

type MockSlot = Result<serde_json::Value, QueryError>;

/// Attrappe für Tests: Antworten bzw. Fehler je Subject vorgeben, Aufrufe zählen.
/// Nicht konfigurierte Subjects antworten mit [`QueryError::NoResponders`].
#[derive(Clone, Default)]
pub struct MockQueryClient {
    slots: Arc<Mutex<HashMap<String, MockSlot>>>,
    calls: Arc<Mutex<HashMap<String, usize>>>,
}

impl MockQueryClient {
    pub fn new() -> Self {
        Self::default()
    }

    /// Legt die Antwort für `Q::SUBJECT` fest (ersetzt eine frühere Vorgabe).
    pub fn with_response<Q: Query>(self, response: Q::Response) -> Self {
        let slot = serde_json::to_value(response).map_err(|e| QueryError::Encode(Arc::new(e)));
        self.set(Q::SUBJECT, slot);
        self
    }

    /// Legt einen Fehler für `subject` fest (ersetzt eine frühere Vorgabe).
    pub fn with_error(self, subject: &str, error: QueryError) -> Self {
        self.set(subject, Err(error));
        self
    }

    /// Anzahl der Aufrufe für `subject`.
    pub fn calls(&self, subject: &str) -> usize {
        let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        calls.get(subject).copied().unwrap_or(0)
    }

    fn set(&self, subject: &str, slot: MockSlot) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.insert(subject.to_string(), slot);
    }
}

impl QueryClient for MockQueryClient {
    async fn request<Q: Query>(&self, _q: &Q) -> Result<Q::Response, QueryError> {
        let subject = Q::SUBJECT;
        *self
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(subject.to_string())
            .or_insert(0) += 1;
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(subject)
            .cloned()
            .unwrap_or_else(|| {
                Err(QueryError::NoResponders {
                    subject: subject.into(),
                })
            })?;
        serde_json::from_value(slot).map_err(|e| QueryError::Decode {
            subject: subject.into(),
            source: Arc::new(e),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::{CatalogVideoGetRequestV1, CatalogVideoGetResponseV1};
    use async_nats::HeaderMap;

    const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";

    fn msg(headers: Option<&[(&str, &str)]>, body: &[u8]) -> async_nats::Message {
        let headers = headers.map(|hs| {
            let mut h = HeaderMap::new();
            for (k, v) in hs {
                h.insert(*k, *v);
            }
            h
        });
        async_nats::Message {
            subject: "reply".into(),
            reply: None,
            payload: body.to_vec().into(),
            headers,
            status: None,
            description: None,
            length: body.len(),
        }
    }

    fn video_json() -> serde_json::Value {
        serde_json::json!({
            "video_id": VID,
            "original_name": "a.mkv",
            "origin": "manual",
            "status": "ingested",
            "sha256_original": "a".repeat(64),
            "source": { "audio_codecs": [] },
        })
    }

    fn video() -> CatalogVideoGetResponseV1 {
        serde_json::from_value(video_json()).expect("fixture matches schema")
    }

    fn request() -> CatalogVideoGetRequestV1 {
        serde_json::from_value(serde_json::json!({ "video_id": VID })).unwrap()
    }

    fn service_code(r: Result<CatalogVideoGetResponseV1, QueryError>) -> u16 {
        match r {
            Err(QueryError::Service { code, .. }) => code,
            other => panic!("expected Service error, got {other:?}"),
        }
    }

    #[test]
    fn ok_reply_is_decoded() {
        let m = msg(None, video_json().to_string().as_bytes());
        let v = decode_reply::<CatalogVideoGetRequestV1>(&m).unwrap();
        assert_eq!(v, video());
    }

    #[test]
    fn not_found_header() {
        let m = msg(
            Some(&[(ERROR_HEADER, "not found: x"), (ERROR_CODE_HEADER, "404")]),
            b"",
        );
        let e = decode_reply::<CatalogVideoGetRequestV1>(&m).unwrap_err();
        assert!(e.is_not_found());
        assert!(!e.is_retryable());
        assert!(e.to_string().contains("not found: x"));
    }

    #[test]
    fn bad_request_and_internal_codes() {
        for code in [400u16, 500] {
            let m = msg(
                Some(&[
                    (ERROR_HEADER, "boom"),
                    (ERROR_CODE_HEADER, &code.to_string()),
                ]),
                b"",
            );
            assert_eq!(
                service_code(decode_reply::<CatalogVideoGetRequestV1>(&m)),
                code
            );
        }
    }

    #[test]
    fn unparsable_code_is_500() {
        let m = msg(
            Some(&[(ERROR_HEADER, "x"), (ERROR_CODE_HEADER, "abc")]),
            b"",
        );
        assert_eq!(
            service_code(decode_reply::<CatalogVideoGetRequestV1>(&m)),
            500
        );
        let m = msg(Some(&[(ERROR_HEADER, "x")]), b"");
        assert_eq!(
            service_code(decode_reply::<CatalogVideoGetRequestV1>(&m)),
            500
        );
    }

    #[test]
    fn invalid_body_is_decode_error() {
        let m = msg(None, b"{\"nope\":1}");
        let e = decode_reply::<CatalogVideoGetRequestV1>(&m).unwrap_err();
        assert!(matches!(e, QueryError::Decode { .. }));
        assert!(!e.is_retryable());
    }

    #[test]
    fn retryable_per_variant() {
        let s = |code| QueryError::Service {
            subject: "s".into(),
            code,
            message: String::new(),
        };
        let json_err = serde_json::from_str::<u8>("x").unwrap_err();
        assert!(
            QueryError::Timeout {
                subject: "s".into()
            }
            .is_retryable()
        );
        assert!(
            QueryError::NoResponders {
                subject: "s".into()
            }
            .is_retryable()
        );
        assert!(QueryError::Nats("x".into()).is_retryable());
        assert!(s(500).is_retryable());
        assert!(s(503).is_retryable());
        assert!(!s(400).is_retryable());
        assert!(!s(404).is_retryable());
        assert!(!QueryError::Encode(Arc::new(json_err)).is_retryable());
    }

    #[tokio::test]
    async fn mock_returns_response_and_counts() {
        let mock = MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(video());
        let r = mock.request(&request()).await.unwrap();
        assert_eq!(r, video());
        mock.request(&request()).await.unwrap();
        assert_eq!(mock.calls(CatalogVideoGetRequestV1::SUBJECT), 2);
        assert_eq!(mock.calls("vp.catalog.other"), 0);
    }

    #[tokio::test]
    async fn mock_returns_error_per_subject() {
        let mock = MockQueryClient::new().with_error(
            CatalogVideoGetRequestV1::SUBJECT,
            QueryError::Service {
                subject: CatalogVideoGetRequestV1::SUBJECT.into(),
                code: 404,
                message: "nf".into(),
            },
        );
        let e = mock.request(&request()).await.unwrap_err();
        assert!(e.is_not_found());
        assert_eq!(mock.calls(CatalogVideoGetRequestV1::SUBJECT), 1);
    }

    #[tokio::test]
    async fn mock_unconfigured_subject_has_no_responders() {
        let mock = MockQueryClient::new();
        let e = mock.request(&request()).await.unwrap_err();
        assert!(matches!(e, QueryError::NoResponders { .. }));
        assert_eq!(mock.calls(CatalogVideoGetRequestV1::SUBJECT), 1);
    }
}
