"""Eingehende Nachrichten dekodieren und gegen den Katalog prüfen."""

from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import Any

from pydantic import ValidationError

from hash_service.models import Envelope, SchemaModel
from hash_service.runtime.envelope import entry_for


class DecodeError(Exception):
    """Basisklasse; die Nachricht ist nicht verarbeitbar (→ `term`)."""


class InvalidEnvelope(DecodeError):
    pass


class WrongType(DecodeError):
    pass


class UnsupportedVersion(DecodeError):
    pass


class InvalidPayload(DecodeError):
    pass


@dataclass
class Incoming[M: SchemaModel]:
    envelope: Envelope
    payload: M


def decode[M: SchemaModel](
    data: bytes,
    model_cls: type[M],
    upgrades: Mapping[int, Callable[[dict[str, Any]], dict[str, Any]]] | None = None,
) -> Incoming[M]:
    """`upgrades[v]` hebt ein Payload der älteren Version `v` auf die aktuelle (Design-Doc 11.1)."""
    try:
        env = Envelope.model_validate_json(data)
    except ValidationError as e:
        raise InvalidEnvelope(str(e)) from e
    entry = entry_for(model_cls)
    if env.type != entry.type:
        raise WrongType(f"erwartet {entry.type!r}, erhalten {env.type!r}")
    payload_data: dict[str, Any] = env.data
    if env.version != entry.version:
        upgrade = (upgrades or {}).get(env.version)
        if env.version > entry.version or upgrade is None:
            raise UnsupportedVersion(f"{env.type} v{env.version} (unterstützt: v{entry.version})")
        payload_data = upgrade(payload_data)
    try:
        payload = model_cls.model_validate(payload_data)
    except ValidationError as e:
        raise InvalidPayload(str(e)) from e
    return Incoming(env, payload)
