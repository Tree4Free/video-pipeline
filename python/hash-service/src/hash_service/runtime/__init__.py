"""NATS-Grundlagen des Hash-Service (Verbindung, Umschlag, Consumer, Pfade, Config-Watch)."""

from hash_service.runtime.config import ConfigError, ConfigSnapshot, ConfigWatch, parse_config
from hash_service.runtime.connect import NatsSettings, connect
from hash_service.runtime.consumer import (
    ConsumerSpec,
    Delivery,
    Permanent,
    Retry,
    consumer_name,
    ensure_consumer,
    instance_consumer_name,
    run_consumer,
)
from hash_service.runtime.decode import (
    DecodeError,
    Incoming,
    InvalidEnvelope,
    InvalidPayload,
    UnsupportedVersion,
    WrongType,
    decode,
)
from hash_service.runtime.envelope import (
    EventContext,
    Source,
    build_envelope,
    entry_for,
    envelope_to_json,
)
from hash_service.runtime.paths import PathError, StorageRoot, is_nfc, nfc, validate_logical
from hash_service.runtime.processed import MemoryProcessedStore, ProcessedStore
from hash_service.runtime.publish import PayloadTooLarge, Publisher
from hash_service.runtime.streams import STREAMS, ensure_streams
from hash_service.runtime.ulid import new_ulid

__all__ = [
    "STREAMS",
    "ConfigError",
    "ConfigSnapshot",
    "ConfigWatch",
    "ConsumerSpec",
    "DecodeError",
    "Delivery",
    "EventContext",
    "Incoming",
    "InvalidEnvelope",
    "InvalidPayload",
    "MemoryProcessedStore",
    "NatsSettings",
    "PathError",
    "PayloadTooLarge",
    "Permanent",
    "ProcessedStore",
    "Publisher",
    "Retry",
    "Source",
    "StorageRoot",
    "UnsupportedVersion",
    "WrongType",
    "build_envelope",
    "connect",
    "consumer_name",
    "decode",
    "ensure_consumer",
    "ensure_streams",
    "entry_for",
    "envelope_to_json",
    "instance_consumer_name",
    "is_nfc",
    "new_ulid",
    "nfc",
    "parse_config",
    "run_consumer",
    "validate_logical",
]
