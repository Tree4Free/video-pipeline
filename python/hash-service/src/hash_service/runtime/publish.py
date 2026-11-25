"""Typisiertes Veröffentlichen."""

from __future__ import annotations

from nats.aio.client import Client

from hash_service.models import Envelope, SchemaModel
from hash_service.runtime.envelope import (
    EventContext,
    Source,
    build_envelope,
    entry_for,
    envelope_to_json,
)

MAX_MESSAGE_BYTES = 4 * 1024 * 1024


class PayloadTooLarge(Exception):
    def __init__(self, size: int, limit: int) -> None:
        super().__init__(f"Nachricht {size} Bytes > Limit {limit}")
        self.size = size
        self.limit = limit


class Publisher:
    """Persistente Einträge per JetStream (`Nats-Msg-Id` = Event-ID, PubAck), sonst Core-NATS."""

    def __init__(self, nc: Client, source: Source) -> None:
        self._nc = nc
        self._js = nc.jetstream()
        self.source = source

    async def publish(self, payload: SchemaModel, ctx: EventContext) -> Envelope:
        return await self._send(entry_for(type(payload)).subject, payload, ctx)

    async def publish_to(
        self, subject_suffix: str, payload: SchemaModel, ctx: EventContext
    ) -> Envelope:
        return await self._send(
            f"{entry_for(type(payload)).subject}.{subject_suffix}", payload, ctx
        )

    async def _send(self, subject: str, payload: SchemaModel, ctx: EventContext) -> Envelope:
        entry = entry_for(type(payload))
        env = build_envelope(payload, self.source, ctx)
        body = envelope_to_json(env)
        limit = min(MAX_MESSAGE_BYTES, self._nc.max_payload or MAX_MESSAGE_BYTES)
        if len(body) > limit:
            raise PayloadTooLarge(len(body), limit)
        if entry.stream is not None:
            await self._js.publish(subject, body, headers={"Nats-Msg-Id": env.id.root})
        else:
            await self._nc.publish(subject, body)
            await self._nc.flush()
        return env
