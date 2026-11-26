"""Consumer: Namenskonvention, Anlegen und Verarbeitungsschleife (wie `vp-common` in Rust).

Namenskonvention (verbindlich für Rust und Python, Rechte in `deploy/nats/nats.conf`):
`<service>-<subject ohne "vp.">`, `.` und `_` → `-`, `>` → `all`, `*` → `any`. Broadcast-Abos
bekommen zusätzlich `-<8 Hex der Instanz>` (FNV-1a wie in Rust).
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field, replace

from nats.aio.msg import Msg
from nats.errors import TimeoutError as NatsTimeout
from nats.js.api import AckPolicy, ConsumerConfig, DeliverPolicy
from nats.js.client import JetStreamContext

from hash_service.models import Envelope, SchemaModel
from hash_service.runtime.decode import DecodeError, Incoming, decode
from hash_service.runtime.processed import ProcessedStore
from hash_service.runtime.state import ServiceState
from hash_service.runtime.streams import STREAMS

logger = logging.getLogger(__name__)

DEFAULT_ACK_WAIT = 30.0
DEFAULT_MAX_DELIVER = 10
DEFAULT_BACKOFF = (1.0, 5.0, 30.0, 120.0, 600.0)


def _slug(subject: str) -> str:
    tokens = subject.removeprefix("vp.").split(".")
    mapped = {">": "all", "*": "any"}
    return "-".join(mapped.get(t, t.replace("_", "-")) for t in tokens)


def consumer_name(service: str, subject: str) -> str:
    """`hash-worker` + `vp.hash.requested` → `hash-worker-hash-requested`."""
    return f"{service}-{_slug(subject)}"


def instance_consumer_name(service: str, instance: str, subject: str) -> str:
    h = 0xCBF29CE484222325
    for b in instance.encode():
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{consumer_name(service, subject)}-{h & 0xFFFFFFFF:08x}"


def _covers(pattern: str, subject: str) -> bool:
    p, s = pattern.split("."), subject.split(".")
    for i, tok in enumerate(p):
        if tok == ">":
            return len(s) > i
        if i >= len(s) or (tok != "*" and tok != s[i]):
            return False
    return len(p) == len(s)


def stream_for_subject(subject: str) -> str:
    for name, cfg in STREAMS.items():
        if any(_covers(pat, subject) for pat in cfg.subjects or []):
            return name
    raise ValueError(f"Subject {subject} gehört zu keinem JetStream-Stream")


@dataclass(frozen=True)
class ConsumerSpec:
    stream: str
    name: str
    filter_subject: str
    ack_wait: float = DEFAULT_ACK_WAIT
    max_deliver: int = DEFAULT_MAX_DELIVER
    backoff: tuple[float, ...] = DEFAULT_BACKOFF
    max_ack_pending: int = 1000
    inactive_threshold: float | None = None
    deliver_policy: DeliverPolicy = field(default=DeliverPolicy.ALL)

    @classmethod
    def durable(cls, service: str, subject: str, stream: str | None = None) -> ConsumerSpec:
        return cls(stream or stream_for_subject(subject), consumer_name(service, subject), subject)

    @classmethod
    def work_queue(cls, service: str, subject: str, stream: str | None = None) -> ConsumerSpec:
        """Je Subject nur ein Consumer (Server-Regel); Instanzen teilen sich den Namen."""
        return replace(cls.durable(service, subject, stream), max_ack_pending=16)

    @classmethod
    def broadcast(cls, service: str, instance: str, subject: str) -> ConsumerSpec:
        return cls(
            stream_for_subject(subject),
            instance_consumer_name(service, instance, subject),
            subject,
            inactive_threshold=3600.0,
            deliver_policy=DeliverPolicy.NEW,
        )

    def to_config(self) -> ConsumerConfig:
        return ConsumerConfig(
            name=self.name,
            durable_name=self.name,
            filter_subject=self.filter_subject,
            ack_policy=AckPolicy.EXPLICIT,
            ack_wait=self.ack_wait,
            max_deliver=self.max_deliver,
            backoff=list(self.backoff),
            max_ack_pending=self.max_ack_pending,
            inactive_threshold=self.inactive_threshold,
            deliver_policy=self.deliver_policy,
        )


class Retry(Exception):  # noqa: N818
    """Vorübergehender Fehler: `nak` mit Backoff-Verzögerung."""


class Permanent(Exception):  # noqa: N818
    """Dauerhafter Fehler: `term`, keine erneute Zustellung."""


class Delivery:
    """Handle auf die laufende Zustellung."""

    def __init__(self, msg: Msg, attempt: int, max_deliver: int, envelope: Envelope) -> None:
        self._msg = msg
        self.attempt = attempt
        self.envelope = envelope
        self._max_deliver = max_deliver

    @property
    def is_last_attempt(self) -> bool:
        return self._max_deliver > 0 and self.attempt >= self._max_deliver

    async def in_progress(self) -> None:
        """Verlängert `ack_wait` (für lange Jobs; `run_consumer` tut das automatisch)."""
        await self._msg.in_progress()


async def ensure_consumer(
    js: JetStreamContext, spec: ConsumerSpec
) -> JetStreamContext.PullSubscription:
    """Legt den Consumer an (idempotent) und bindet daran."""
    await js.add_consumer(spec.stream, config=spec.to_config())
    return await js.pull_subscribe_bind(spec.name, stream=spec.stream)


def _backoff_for(backoff: tuple[float, ...], attempt: int) -> float:
    if not backoff:
        return 5.0
    return backoff[min(max(attempt - 1, 0), len(backoff) - 1)]


async def _progress_loop(delivery: Delivery, period: float) -> None:
    while True:
        await asyncio.sleep(period)
        try:
            await delivery.in_progress()
        except Exception as e:  # noqa: BLE001
            logger.warning("in_progress failed", extra={"error": str(e)})


async def run_consumer[M: SchemaModel](
    sub: JetStreamContext.PullSubscription,
    model_cls: type[M],
    handler: Callable[[Incoming[M], Delivery], Awaitable[None]],
    store: ProcessedStore,
    stop: asyncio.Event,
    *,
    ack_wait: float = DEFAULT_ACK_WAIT,
    max_deliver: int = DEFAULT_MAX_DELIVER,
    backoff: tuple[float, ...] = DEFAULT_BACKOFF,
    fetch_timeout: float = 1.0,
) -> None:
    """dekodieren → Duplikat? → Handler (mit `in_progress`) → ID merken → `ack`.

    Nach `stop` wird der laufende Job zu Ende geführt, dann endet die Schleife.
    """
    while not stop.is_set():
        try:
            msgs = await sub.fetch(1, timeout=fetch_timeout)
        except (TimeoutError, NatsTimeout):
            continue
        except Exception as e:  # noqa: BLE001
            logger.warning("fetch failed", extra={"error": str(e)})
            await asyncio.sleep(min(fetch_timeout, 1.0))
            continue
        for msg in msgs:
            await _process(msg, model_cls, handler, store, ack_wait, max_deliver, backoff)


async def run_consumer_gated[M: SchemaModel](
    sub: JetStreamContext.PullSubscription,
    model_cls: type[M],
    handler: Callable[[Incoming[M], Delivery], Awaitable[None]],
    store: ProcessedStore,
    stop: asyncio.Event,
    state: ServiceState,
    *,
    ack_wait: float = DEFAULT_ACK_WAIT,
    max_deliver: int = DEFAULT_MAX_DELIVER,
    backoff: tuple[float, ...] = DEFAULT_BACKOFF,
    fetch_timeout: float = 1.0,
) -> None:
    """Wie `run_consumer`, holt aber während der Pause nichts Neues.

    Ein laufender Job läuft zu Ende (es wird immer nur eine Nachricht geholt). Nach `resume`
    geht es weiter; nach `stop` endet die Schleife.
    """
    stop_wait = asyncio.ensure_future(stop.wait())
    try:
        while not stop.is_set():
            if not state.running_event.is_set():
                running = asyncio.ensure_future(state.running_event.wait())
                try:
                    await asyncio.wait({running, stop_wait}, return_when=asyncio.FIRST_COMPLETED)
                finally:
                    running.cancel()
                continue
            try:
                msgs = await sub.fetch(1, timeout=fetch_timeout)
            except (TimeoutError, NatsTimeout):
                continue
            except Exception as e:  # noqa: BLE001
                logger.warning("fetch failed", extra={"error": str(e)})
                await asyncio.sleep(min(fetch_timeout, 1.0))
                continue
            for msg in msgs:
                await _process(msg, model_cls, handler, store, ack_wait, max_deliver, backoff)
    finally:
        stop_wait.cancel()


async def _process[M: SchemaModel](
    msg: Msg,
    model_cls: type[M],
    handler: Callable[[Incoming[M], Delivery], Awaitable[None]],
    store: ProcessedStore,
    ack_wait: float,
    max_deliver: int,
    backoff: tuple[float, ...],
) -> None:
    subject = msg.subject
    attempt = max(msg.metadata.num_delivered, 1)
    try:
        incoming = decode(msg.data, model_cls)
    except DecodeError as e:
        logger.error("undecodable message, term", extra={"subject": subject, "error": str(e)})
        await _safe(msg.term())
        return
    event_id = incoming.envelope.id.root
    if await store.is_processed(event_id):
        logger.info("duplicate delivery", extra={"subject": subject, "event_id": event_id})
        await _safe(msg.ack_sync())
        return
    delivery = Delivery(msg, attempt, max_deliver, incoming.envelope)
    progress = asyncio.create_task(_progress_loop(delivery, max(ack_wait / 2, 0.1)))
    try:
        await handler(incoming, delivery)
    except Permanent as e:
        logger.error("permanent failure, term", extra={"event_id": event_id, "reason": str(e)})
        await _safe(msg.term())
    except Exception as e:  # noqa: BLE001  (unerwartet = Retry)
        if delivery.is_last_attempt:
            logger.error("last attempt failed, term", extra={"event_id": event_id, "error": str(e)})
            await _safe(msg.term())
        else:
            delay = _backoff_for(backoff, attempt)
            logger.warning(
                "handler failed, retry",
                extra={"event_id": event_id, "attempt": attempt, "delay": delay, "error": str(e)},
            )
            await _safe(msg.nak(delay=delay))
    else:
        # Erst merken, dann bestätigen: ein Absturz dazwischen führt nur zu einer erneuten
        # Zustellung, die als Duplikat erkannt wird.
        await store.mark_processed(event_id)
        await _safe(msg.ack_sync())
    finally:
        progress.cancel()
        await asyncio.gather(progress, return_exceptions=True)


async def _safe(coro: Awaitable[object]) -> None:
    try:
        await coro
    except Exception as e:  # noqa: BLE001
        logger.warning("ack/nak/term failed", extra={"error": str(e)})
