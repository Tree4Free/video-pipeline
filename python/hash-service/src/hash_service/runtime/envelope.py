"""Umschlag bauen (Design-Doc 4.2) mit den generierten pydantic-Modellen."""

from __future__ import annotations

import json
import os
import re
import socket
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Literal

from hash_service.models import CATALOG, PAYLOADS, CatalogEntry, Envelope, SchemaModel
from hash_service.runtime.ulid import new_ulid

ServiceName = Literal[
    "analyzer", "hash-worker", "matcher", "encoder", "sorter", "catalog", "download"
]

_BY_MODEL: dict[type[SchemaModel], CatalogEntry] = {}
_ENTRY_BY_KEY = {(e.type, e.version): e for e in CATALOG}
for _key, _model in PAYLOADS.items():
    _BY_MODEL[_model] = _ENTRY_BY_KEY[_key]


def entry_for(model_cls: type[SchemaModel]) -> CatalogEntry:
    """Katalogeintrag zum Payload-Modell; `KeyError` bei unbekanntem Modell."""
    try:
        return _BY_MODEL[model_cls]
    except KeyError:
        raise KeyError(f"{model_cls.__name__} ist kein Payload-Modell des Katalogs") from None


@dataclass(frozen=True)
class Source:
    """Erzeuger eines Events: `<service>@<host>`."""

    service: ServiceName
    host: str

    def __post_init__(self) -> None:
        host = re.sub(r"[^A-Za-z0-9._-]", "-", self.host).lstrip("._-") or "localhost"
        object.__setattr__(self, "host", host)

    @classmethod
    def from_env(cls, service: ServiceName) -> Source:
        host = os.environ.get("VP_INSTANCE") or os.environ.get("HOSTNAME") or socket.gethostname()
        return cls(service, host)

    def __str__(self) -> str:
        return f"{self.service}@{self.host}"


@dataclass(frozen=True)
class EventContext:
    correlation_id: str | None = None
    causation_id: str | None = None
    subject: str | None = None

    @classmethod
    def origin(cls) -> EventContext:
        return cls()

    @classmethod
    def caused_by(cls, env: Envelope) -> EventContext:
        """Folge-Event: Korrelation übernehmen, `causation_id` = ID des Auslösers."""
        correlation = env.correlation_id.root if env.correlation_id else None
        return cls(correlation_id=correlation, causation_id=env.id.root)

    @classmethod
    def for_video(cls, video_id: str) -> EventContext:
        """`correlation_id` = Video-ID, `subject` = `video/<id>`."""
        return cls(correlation_id=video_id, subject=f"video/{video_id}")


def build_envelope(
    payload: SchemaModel,
    source: Source,
    ctx: EventContext,
    *,
    now: datetime | None = None,
) -> Envelope:
    entry = entry_for(type(payload))
    now = (now or datetime.now(UTC)).astimezone(UTC)
    now = now.replace(microsecond=now.microsecond // 1000 * 1000)
    return Envelope.model_validate(
        {
            "id": new_ulid(),
            "type": entry.type,
            "version": entry.version,
            "source": str(source),
            "time": now,
            "subject": ctx.subject,
            "correlation_id": ctx.correlation_id,
            "causation_id": ctx.causation_id,
            "data": payload.model_dump(mode="json", by_alias=True, exclude_none=True),
        }
    )


def envelope_to_json(env: Envelope) -> bytes:
    """Serialisiert mit UTC-`Z` und Millisekunden, ohne `null`-Felder."""
    obj = env.model_dump(mode="json", by_alias=True, exclude_none=True)
    obj["time"] = env.time.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%S.") + (
        f"{env.time.microsecond // 1000:03d}Z"
    )
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode()
