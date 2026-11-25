"""NATS-Verbindung (Env-Konvention aus #16: `VP_NATS_*`)."""

from __future__ import annotations

import logging
import os
import ssl
from collections.abc import Mapping
from dataclasses import dataclass, field
from pathlib import Path

import nats
from nats.aio.client import Client

logger = logging.getLogger(__name__)


@dataclass(frozen=True)
class NatsSettings:
    url: str = "nats://127.0.0.1:4222"
    user: str | None = None
    password: str | None = field(default=None, repr=False)
    ca_file: Path | None = None
    connection_name: str = "hash-service"

    @classmethod
    def from_env(cls, connection_name: str, env: Mapping[str, str] | None = None) -> NatsSettings:
        env = os.environ if env is None else env
        ca_file = env.get("VP_NATS_CA_FILE")
        return cls(
            url=env.get("VP_NATS_URL") or cls.url,
            user=env.get("VP_NATS_USER") or None,
            password=env.get("VP_NATS_PASSWORD") or None,
            ca_file=Path(ca_file) if ca_file else None,
            connection_name=connection_name,
        )


async def connect(settings: NatsSettings) -> Client:
    """Verbindet mit unbegrenzten Reconnects; TLS bei `ca_file` oder `tls://`."""
    tls = None
    if settings.ca_file is not None or settings.url.startswith("tls://"):
        tls = ssl.create_default_context(cafile=str(settings.ca_file) if settings.ca_file else None)

    async def on_error(e: Exception) -> None:
        logger.error("nats error", extra={"error": str(e)})

    async def on_disconnected() -> None:
        logger.warning("nats disconnected")

    async def on_reconnected() -> None:
        logger.info("nats reconnected")

    async def on_closed() -> None:
        logger.info("nats connection closed")

    return await nats.connect(
        settings.url,
        user=settings.user,
        password=settings.password,
        name=settings.connection_name,
        tls=tls,
        max_reconnect_attempts=-1,
        error_cb=on_error,
        disconnected_cb=on_disconnected,
        reconnected_cb=on_reconnected,
        closed_cb=on_closed,
    )
