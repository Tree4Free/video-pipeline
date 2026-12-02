"""NATS-Grundlagen des Hash-Service (Verbindung, Umschlag, Consumer, Pfade, Config-Watch)."""

from hash_service.runtime.broadcast import run_broadcast
from hash_service.runtime.config import ConfigError, ConfigSnapshot, ConfigWatch, parse_config
from hash_service.runtime.connect import NatsSettings, connect
from hash_service.runtime.consumer import (
    ConsumerSpec,
    Delivery,
    Permanent,
    Retry,
    consumer_name,
    ensure_consumer,
    run_consumer,
    run_consumer_gated,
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
from hash_service.runtime.heartbeat import build_heartbeat, heartbeat_loop
from hash_service.runtime.logging import init_logging
from hash_service.runtime.paths import PathError, StorageRoot, is_nfc, nfc, validate_logical
from hash_service.runtime.pause import command_applies, run_pause_control, run_pause_listeners
from hash_service.runtime.processed import MemoryProcessedStore, ProcessedStore
from hash_service.runtime.publish import PayloadTooLarge, Publisher
from hash_service.runtime.query import QueryError, request
from hash_service.runtime.service import ServiceRuntime
from hash_service.runtime.state import ServiceState
from hash_service.runtime.status_pipe import StatusMirror, status_pipe_from_env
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
    "QueryError",
    "Publisher",
    "Retry",
    "ServiceRuntime",
    "ServiceState",
    "Source",
    "StatusMirror",
    "StorageRoot",
    "UnsupportedVersion",
    "WrongType",
    "build_envelope",
    "build_heartbeat",
    "command_applies",
    "connect",
    "consumer_name",
    "decode",
    "ensure_consumer",
    "ensure_streams",
    "entry_for",
    "envelope_to_json",
    "heartbeat_loop",
    "init_logging",
    "is_nfc",
    "new_ulid",
    "nfc",
    "parse_config",
    "request",
    "run_broadcast",
    "run_consumer",
    "run_consumer_gated",
    "run_pause_control",
    "run_pause_listeners",
    "status_pipe_from_env",
    "validate_logical",
]
