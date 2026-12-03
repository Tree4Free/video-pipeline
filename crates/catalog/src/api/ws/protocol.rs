//! Message types of the live stream (`docs/api/websocket.md`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::filter::Filter;
use crate::db::logs::{LogLevel, StoredLog};
use crate::live::events::VideoShort;
use crate::live::services::ServiceInstance;
use crate::progress::EncodeProgress;

/// API version announced in `hello`.
pub const API_VERSION: &str = "0.1.0";
/// `1..=64` characters.
pub const MAX_ID_LEN: usize = 64;
/// Upper bounds that keep a single subscription cheap to evaluate.
const MAX_FILTER_VALUES: usize = 100;
/// `instance` is `<service>@<host>`.
const MAX_INSTANCE_LEN: usize = 128;
/// Longest accepted `q` (free text of the logs channel).
const MAX_TEXT_LEN: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Events,
    Heartbeats,
    Progress,
    Logs,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Events => "events",
            Channel::Heartbeats => "heartbeats",
            Channel::Progress => "progress",
            Channel::Logs => "logs",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "events" => Some(Channel::Events),
            "heartbeats" => Some(Channel::Heartbeats),
            "progress" => Some(Channel::Progress),
            "logs" => Some(Channel::Logs),
            _ => None,
        }
    }
}

/// Raw `subscribe` message; validated by [`Subscribe::validate`].
#[derive(Debug, Deserialize)]
struct RawSubscribe {
    id: String,
    channels: Vec<String>,
    #[serde(default)]
    filter: Option<RawFilter>,
    #[serde(default)]
    since: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFilter {
    #[serde(default)]
    event_types: Vec<String>,
    #[serde(default)]
    video_ids: Vec<i64>,
    #[serde(default)]
    correlation_ids: Vec<String>,
    #[serde(default)]
    services: Vec<String>,
    /// Channel `logs`: exactly `<service>@<host>`.
    #[serde(default)]
    instance: Option<String>,
    /// Channel `logs`: minimum severity.
    #[serde(default)]
    level: Option<String>,
    /// Channel `logs`: text in message and fields.
    #[serde(default)]
    q: Option<String>,
}

/// A validated subscription request.
#[derive(Debug, Clone)]
pub struct Subscribe {
    pub id: String,
    pub channels: Vec<Channel>,
    pub filter: Filter,
    pub since: Option<String>,
}

/// A message from the client, already classified.
#[derive(Debug)]
pub enum ClientMessage {
    Subscribe(Box<Subscribe>),
    Unsubscribe { id: String },
    Ping { nonce: Option<Value> },
}

/// Why a client message was rejected: `(code, message, ref)`.
#[derive(Debug, PartialEq, Eq)]
pub struct Rejected {
    pub code: &'static str,
    pub message: String,
    pub reference: Option<String>,
}

impl Rejected {
    fn invalid_message(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_message",
            message: message.into(),
            reference: None,
        }
    }

    fn invalid_filter(message: impl Into<String>, reference: Option<String>) -> Self {
        Self {
            code: "invalid_filter",
            message: message.into(),
            reference,
        }
    }
}

fn valid_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.chars().count())
}

/// Parses one text frame.
pub fn parse_client_message(text: &str) -> Result<ClientMessage, Rejected> {
    let value: Value = serde_json::from_str(text)
        .map_err(|e| Rejected::invalid_message(format!("not valid JSON: {e}")))?;
    let ty = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| Rejected::invalid_message("missing string field `type`"))?
        .to_owned();
    let reference = value.get("id").and_then(Value::as_str).map(str::to_owned);
    match ty.as_str() {
        "subscribe" => {
            let raw: RawSubscribe = serde_json::from_value(value)
                .map_err(|e| Rejected::invalid_filter(e.to_string(), reference.clone()))?;
            Subscribe::validate(raw).map(|s| ClientMessage::Subscribe(Box::new(s)))
        }
        "unsubscribe" => match reference {
            Some(id) => Ok(ClientMessage::Unsubscribe { id }),
            None => Err(Rejected::invalid_message(
                "`unsubscribe` needs a string `id`",
            )),
        },
        "ping" => Ok(ClientMessage::Ping {
            nonce: value.get("nonce").cloned().filter(|n| !n.is_null()),
        }),
        other => Err(Rejected::invalid_message(format!(
            "unknown message type '{other}'"
        ))),
    }
}

impl Subscribe {
    fn validate(raw: RawSubscribe) -> Result<Self, Rejected> {
        let reference = Some(raw.id.clone());
        let bad = |m: String| Rejected::invalid_filter(m, reference.clone());
        if !valid_id(&raw.id) {
            return Err(bad(format!("`id` must be 1-{MAX_ID_LEN} characters")));
        }
        let mut channels = Vec::new();
        for c in &raw.channels {
            let ch = Channel::parse(c).ok_or_else(|| bad(format!("unknown channel '{c}'")))?;
            if !channels.contains(&ch) {
                channels.push(ch);
            }
        }
        if channels.is_empty() {
            return Err(bad("`channels` must not be empty".into()));
        }
        if let Some(since) = &raw.since
            && ulid::Ulid::from_string(since).is_err()
        {
            return Err(bad("`since` must be a ULID".into()));
        }
        let f = raw.filter.unwrap_or_default();
        for n in [
            f.event_types.len(),
            f.video_ids.len(),
            f.correlation_ids.len(),
            f.services.len(),
        ] {
            if n > MAX_FILTER_VALUES {
                return Err(bad(format!(
                    "at most {MAX_FILTER_VALUES} values per filter field"
                )));
            }
        }
        let instance = match f.instance {
            Some(i) if !(1..=MAX_INSTANCE_LEN).contains(&i.chars().count()) => {
                return Err(bad(format!(
                    "`instance` must be 1-{MAX_INSTANCE_LEN} characters"
                )));
            }
            other => other,
        };
        let level = f
            .level
            .map(|l| {
                LogLevel::parse(&l).ok_or_else(|| {
                    bad(format!(
                        "unknown level '{l}' (error, warn, info, debug, trace)"
                    ))
                })
            })
            .transpose()?;
        if f.q
            .as_ref()
            .is_some_and(|q| q.chars().count() > MAX_TEXT_LEN)
        {
            return Err(bad(format!(
                "`q` must be at most {MAX_TEXT_LEN} characters"
            )));
        }
        // An empty text does not restrict.
        let text = f.q.filter(|q| !q.is_empty());
        let filter = Filter::new(f.event_types, f.video_ids, f.correlation_ids, f.services)
            .map_err(bad)?
            .with_log(instance, level, text);
        Ok(Self {
            id: raw.id,
            channels,
            filter,
            since: raw.since,
        })
    }
}

/// Messages from the server.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Hello {
        server_time: String,
        api_version: &'static str,
        last_event_id: Option<String>,
    },
    Subscribed {
        id: String,
        channels: Vec<&'static str>,
    },
    Event {
        subscription: String,
        replay: bool,
        event: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        video: Option<VideoShort>,
    },
    Heartbeat {
        subscription: String,
        instance: ServiceInstance,
    },
    Progress {
        subscription: String,
        event_type: &'static str,
        progress: EncodeProgress,
    },
    /// A stored log record (channel `logs`); `log` has the shape of `LogEntry`.
    Log {
        subscription: String,
        log: StoredLog,
    },
    /// The client fell behind on channel `logs`; `count` records were skipped.
    LogsDropped { subscription: String, count: u64 },
    Pong {
        #[serde(skip_serializing_if = "Option::is_none")]
        nonce: Option<Value>,
    },
    Error {
        code: &'static str,
        message: String,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: Value) -> Result<ClientMessage, Rejected> {
        parse_client_message(&v.to_string())
    }

    #[test]
    fn subscribe_example_from_the_contract() {
        let m = parse(json!({
            "type": "subscribe", "id": "sub-videos", "channels": ["events", "progress"],
            "filter": {
                "event_types": ["video.*", "encode.completed"], "video_ids": [4711],
                "correlation_ids": ["01JD7W0Q3Z5B8C2N4M6P9R1T3V"], "services": ["encoder"]
            },
            "since": "01JD7X3K9V5T2M8Q4R6W0YBNCE"
        }))
        .unwrap();
        let ClientMessage::Subscribe(s) = m else {
            panic!("not a subscribe")
        };
        assert_eq!(s.id, "sub-videos");
        assert_eq!(s.channels, [Channel::Events, Channel::Progress]);
        assert_eq!(s.since.as_deref(), Some("01JD7X3K9V5T2M8Q4R6W0YBNCE"));
    }

    #[test]
    fn unsubscribe_and_ping() {
        assert!(matches!(
            parse(json!({"type": "unsubscribe", "id": "a"})),
            Ok(ClientMessage::Unsubscribe { id }) if id == "a"
        ));
        assert!(matches!(
            parse(json!({"type": "ping", "nonce": "42"})),
            Ok(ClientMessage::Ping { nonce: Some(n) }) if n == json!("42")
        ));
        assert!(matches!(
            parse(json!({"type": "ping"})),
            Ok(ClientMessage::Ping { nonce: None })
        ));
    }

    #[test]
    fn invalid_messages() {
        let code = |r: Result<ClientMessage, Rejected>| r.unwrap_err().code;
        assert_eq!(code(parse_client_message("{nope")), "invalid_message");
        assert_eq!(code(parse(json!({"id": 1}))), "invalid_message");
        assert_eq!(code(parse(json!({"type": "dance"}))), "invalid_message");
        assert_eq!(
            code(parse(json!({"type": "unsubscribe"}))),
            "invalid_message"
        );
    }

    #[test]
    fn invalid_subscriptions_reference_the_id() {
        let sub = |v: Value| {
            let mut base = json!({"type": "subscribe", "id": "s", "channels": ["events"]});
            for (k, x) in v.as_object().unwrap() {
                base[k] = x.clone();
            }
            parse(base).unwrap_err()
        };
        for bad in [
            json!({"channels": ["foo"]}),
            json!({"channels": []}),
            json!({"since": "nope"}),
            json!({"id": ""}),
            json!({"id": "x".repeat(65)}),
            json!({"filter": {"event_types": ["video.*.x"]}}),
            json!({"filter": {"colour": ["red"]}}),
            json!({"filter": {"video_ids": ["a"]}}),
            json!({"filter": {"event_types": [""]}}),
            json!({"channels": ["logs"], "filter": {"level": "loud"}}),
            json!({"channels": ["logs"], "filter": {"level": 3}}),
            json!({"channels": ["logs"], "filter": {"instance": "x".repeat(129)}}),
            json!({"channels": ["logs"], "filter": {"instance": ""}}),
            json!({"channels": ["logs"], "filter": {"q": "x".repeat(257)}}),
        ] {
            let err = sub(bad.clone());
            assert_eq!(err.code, "invalid_filter", "{bad}");
        }
        assert_eq!(
            sub(json!({"channels": ["foo"]})).reference.as_deref(),
            Some("s")
        );
    }

    #[test]
    fn logs_subscription_with_filters() {
        let parse_sub = |level: &str| {
            let ClientMessage::Subscribe(s) = parse(json!({
                "type": "subscribe", "id": "l", "channels": ["logs"],
                "filter": {"instance": "encoder@macmini", "level": level, "q": "timeout"}
            }))
            .unwrap() else {
                panic!("not a subscribe")
            };
            s
        };
        let (a, b) = (parse_sub("WARN"), parse_sub("warn"));
        assert_eq!(a.channels, [Channel::Logs]);
        assert_eq!(a.filter, b.filter);
        let max_q = "x".repeat(MAX_TEXT_LEN);
        assert!(
            parse(json!({"type": "subscribe", "id": "l", "channels": ["logs"],
                "filter": {"q": max_q, "instance": "x".repeat(128)}}))
            .is_ok()
        );
    }

    #[test]
    fn server_messages_match_the_contract() {
        let v = serde_json::to_value(ServerMessage::Hello {
            server_time: "2026-11-23T19:44:12.381Z".into(),
            api_version: API_VERSION,
            last_event_id: Some("01JD7X3K9V5T2M8Q4R6W0YBNCE".into()),
        })
        .unwrap();
        assert_eq!(v["type"], "hello");
        assert_eq!(v["last_event_id"], "01JD7X3K9V5T2M8Q4R6W0YBNCE");
        let v = serde_json::to_value(ServerMessage::Error {
            code: "invalid_filter",
            message: "unknown channel 'foo'".into(),
            reference: Some("sub-videos".into()),
        })
        .unwrap();
        assert_eq!(v["ref"], "sub-videos");
        let v = serde_json::to_value(ServerMessage::Pong { nonce: None }).unwrap();
        assert_eq!(v, json!({"type": "pong"}));
        let v = serde_json::to_value(ServerMessage::Subscribed {
            id: "a".into(),
            channels: vec!["events"],
        })
        .unwrap();
        assert_eq!(
            v,
            json!({"type": "subscribed", "id": "a", "channels": ["events"]})
        );
    }

    #[test]
    fn log_messages_serialize_as_documented() {
        let log = StoredLog {
            id: 5,
            ts: "2026-11-23T19:44:12.381Z".into(),
            service: "encoder".into(),
            instance: "encoder@macmini".into(),
            level: LogLevel::Warn,
            target: "vp_encoder".into(),
            message: "slow".into(),
            fields: serde_json::Map::new(),
            video_ulid: None,
            video_id: None,
        };
        let v = serde_json::to_value(ServerMessage::Log {
            subscription: "s".into(),
            log,
        })
        .unwrap();
        assert_eq!(v["type"], "log");
        assert_eq!(v["subscription"], "s");
        assert_eq!(v["log"]["id"], 5);
        assert_eq!(v["log"]["level"], "WARN");
        let v = serde_json::to_value(ServerMessage::LogsDropped {
            subscription: "s".into(),
            count: 123,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({"type": "logs_dropped", "subscription": "s", "count": 123})
        );
    }
}
