//! Umschlag und Payload prüfen; vorherige Schema-Version hochziehen (Design-Doc 11.1).

use super::NatsError;
use crate::generated::Envelope;
use crate::message::Message;

/// Empfangene Nachricht: Umschlag und typisierter Payload.
#[derive(Debug, Clone)]
pub struct Incoming<M> {
    pub envelope: Envelope,
    pub payload: M,
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("ungültiger Umschlag: {0}")]
    InvalidEnvelope(serde_json::Error),
    #[error("falscher Typ: erwartet {expected}, erhalten {got}")]
    WrongType { expected: &'static str, got: String },
    #[error("nicht unterstützte Version {version} von {type_name}")]
    UnsupportedVersion { type_name: String, version: u64 },
    #[error("ungültiger Payload: {0}")]
    InvalidPayload(serde_json::Error),
}

impl From<DecodeError> for NatsError {
    fn from(e: DecodeError) -> Self {
        NatsError::JetStream(e.to_string())
    }
}

fn envelope_for<M: Message>(bytes: &[u8]) -> Result<Envelope, DecodeError> {
    let env: Envelope = serde_json::from_slice(bytes).map_err(DecodeError::InvalidEnvelope)?;
    if &**env.type_ != M::TYPE {
        return Err(DecodeError::WrongType {
            expected: M::TYPE,
            got: env.type_.to_string(),
        });
    }
    Ok(env)
}

fn payload_of<P: Message>(env: &Envelope) -> Result<P, DecodeError> {
    serde_json::from_value(serde_json::Value::Object(env.data.clone()))
        .map_err(DecodeError::InvalidPayload)
}

fn unsupported(env: &Envelope) -> DecodeError {
    DecodeError::UnsupportedVersion {
        type_name: env.type_.to_string(),
        version: env.version.get(),
    }
}

/// Dekodiert genau die aktuelle Version `M::VERSION`.
pub fn decode<M: Message>(bytes: &[u8]) -> Result<Incoming<M>, DecodeError> {
    let envelope = envelope_for::<M>(bytes)?;
    if envelope.version.get() != u64::from(M::VERSION) {
        return Err(unsupported(&envelope));
    }
    let payload = payload_of::<M>(&envelope)?;
    Ok(Incoming { envelope, payload })
}

/// Payload-Typ, der aus der Vorgängerversion abgeleitet werden kann.
pub trait Upgrade: Message {
    type Previous: Message;
    fn upgrade(prev: Self::Previous) -> Self;
}

/// Akzeptiert `M::VERSION` und die Vorgängerversion (Rolling Update, Design-Doc 11.1).
pub fn decode_with_previous<M: Upgrade>(bytes: &[u8]) -> Result<Incoming<M>, DecodeError> {
    let envelope = envelope_for::<M>(bytes)?;
    let version = envelope.version.get();
    if version == u64::from(M::VERSION) {
        let payload = payload_of::<M>(&envelope)?;
        Ok(Incoming { envelope, payload })
    } else if version == u64::from(<M::Previous as Message>::VERSION) {
        let payload = M::upgrade(payload_of::<M::Previous>(&envelope)?);
        Ok(Incoming { envelope, payload })
    } else {
        Err(unsupported(&envelope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::VideoProbedV1;
    use crate::message::MessageKind;
    use serde::{Deserialize, Serialize};

    fn example() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../schemas/examples/video.probed.v1.json"
        ))
        .unwrap()
    }

    #[test]
    fn decode_roundtrip() {
        let inc = decode::<VideoProbedV1>(example().to_string().as_bytes()).unwrap();
        assert_eq!(&**inc.envelope.type_, "video.probed");
    }

    #[test]
    fn decode_rejects_wrong_type() {
        let mut v = example();
        v["type"] = "video.ingested".into();
        let err = decode::<VideoProbedV1>(v.to_string().as_bytes()).unwrap_err();
        assert!(matches!(err, DecodeError::WrongType { .. }), "{err}");
    }

    #[test]
    fn decode_rejects_unknown_version() {
        let mut v = example();
        v["version"] = 2.into();
        let err = decode::<VideoProbedV1>(v.to_string().as_bytes()).unwrap_err();
        assert!(
            matches!(err, DecodeError::UnsupportedVersion { version: 2, .. }),
            "{err}"
        );
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(matches!(
            decode::<VideoProbedV1>(b"{}").unwrap_err(),
            DecodeError::InvalidEnvelope(_)
        ));
        let mut v = example();
        v["data"] = serde_json::json!({"video_id": 1});
        assert!(matches!(
            decode::<VideoProbedV1>(v.to_string().as_bytes()).unwrap_err(),
            DecodeError::InvalidPayload(_)
        ));
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct ThingV1 {
        name: String,
    }
    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct ThingV2 {
        name: String,
        tags: Vec<String>,
    }
    impl Message for ThingV1 {
        const TYPE: &'static str = "thing.made";
        const VERSION: u32 = 1;
        const SUBJECT: &'static str = "vp.thing.made";
        const KIND: MessageKind = MessageKind::Event;
        const STREAM: Option<&'static str> = None;
    }
    impl Message for ThingV2 {
        const TYPE: &'static str = "thing.made";
        const VERSION: u32 = 2;
        const SUBJECT: &'static str = "vp.thing.made";
        const KIND: MessageKind = MessageKind::Event;
        const STREAM: Option<&'static str> = None;
    }
    impl Upgrade for ThingV2 {
        type Previous = ThingV1;
        fn upgrade(prev: ThingV1) -> Self {
            ThingV2 {
                name: prev.name,
                tags: vec![],
            }
        }
    }

    fn thing(version: u64, data: serde_json::Value) -> Vec<u8> {
        serde_json::json!({
            "id": "01JD7X00000000000000000037", "type": "thing.made", "version": version,
            "source": "analyzer@h", "time": "2026-11-23T19:44:12.381Z", "data": data
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn decode_with_previous_upgrades() {
        let old =
            decode_with_previous::<ThingV2>(&thing(1, serde_json::json!({"name": "a"}))).unwrap();
        assert_eq!(
            old.payload,
            ThingV2 {
                name: "a".into(),
                tags: vec![]
            }
        );
        let new = decode_with_previous::<ThingV2>(&thing(
            2,
            serde_json::json!({"name": "b", "tags": ["x"]}),
        ))
        .unwrap();
        assert_eq!(new.payload.tags, vec!["x".to_string()]);
        let err = decode_with_previous::<ThingV2>(&thing(3, serde_json::json!({}))).unwrap_err();
        assert!(matches!(
            err,
            DecodeError::UnsupportedVersion { version: 3, .. }
        ));
        // strikter `decode` kennt die alte Version nicht
        assert!(decode::<ThingV2>(&thing(1, serde_json::json!({"name": "a"}))).is_err());
    }
}
