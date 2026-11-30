"""Broadcast-Abos über Core-NATS (Pause/Resume, Job-Commands).

Nachrichten, die jede Instanz sehen muss, werden nicht über JetStream-Consumer je Instanz
gelesen (deren Namen kennt `nats.conf` zur Deploy-Zeit nicht, verwaiste Consumer würden sich
ansammeln), sondern über ein Core-Abo auf das Subject (wie `vp_common::nats::broadcast` in Rust).

Semantik: höchstens einmal. Nachrichten während eines Reconnects gehen verloren, ein
fehlgeschlagener Handler wird nicht wiederholt (nur geloggt); Duplikate filtert der `store`.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Awaitable, Callable

from nats.aio.client import Client
from nats.aio.subscription import Subscription

from hash_service.models import SchemaModel
from hash_service.runtime.decode import DecodeError, Incoming, decode
from hash_service.runtime.processed import ProcessedStore

logger = logging.getLogger(__name__)


async def subscribe_broadcast(nc: Client, subject: str) -> Subscription:
    """Abonniert `subject` sofort (ab hier gepufferte Nachrichten gehen nicht verloren)."""
    return await nc.subscribe(subject)


async def handle_message[M: SchemaModel](
    subject: str,
    data: bytes,
    model_cls: type[M],
    handler: Callable[[Incoming[M]], Awaitable[None]],
    store: ProcessedStore,
) -> bool:
    """dekodieren → Duplikat? → Handler → ID merken. `True`, wenn der Handler erfolgreich lief."""
    try:
        incoming = decode(data, model_cls)
    except DecodeError as e:
        logger.error(
            "broadcast message not decodable, dropped", extra={"subject": subject, "error": str(e)}
        )
        return False
    event_id = incoming.envelope.id.root
    if await store.is_processed(event_id):
        logger.debug("duplicate broadcast", extra={"subject": subject, "event_id": event_id})
        return False
    try:
        await handler(incoming)
    except Exception as e:  # noqa: BLE001
        logger.warning(
            "broadcast handler failed (not retried)",
            extra={"subject": subject, "event_id": event_id, "error": str(e)},
        )
        return False
    await store.mark_processed(event_id)
    return True


async def run_broadcast[M: SchemaModel](
    sub: Subscription,
    model_cls: type[M],
    handler: Callable[[Incoming[M]], Awaitable[None]],
    store: ProcessedStore,
    stop: asyncio.Event,
) -> None:
    """Verarbeitet die Nachrichten des Abos nacheinander bis `stop`."""
    stop_wait = asyncio.ensure_future(stop.wait())
    try:
        while not stop.is_set():
            next_msg = asyncio.ensure_future(sub.next_msg(timeout=None))
            await asyncio.wait({next_msg, stop_wait}, return_when=asyncio.FIRST_COMPLETED)
            if not next_msg.done():
                next_msg.cancel()
                return
            try:
                msg = next_msg.result()
            except Exception as e:  # noqa: BLE001  (Abo geschlossen)
                logger.info("broadcast subscription ended", extra={"error": str(e)})
                return
            await handle_message(msg.subject, msg.data, model_cls, handler, store)
    finally:
        stop_wait.cancel()
