"""Stream-Konfiguration und idempotentes Anlegen.

Die Werte spiegeln `deploy/nats/jetstream/*.json`; das Docker-Image enthält `deploy/` nicht,
deshalb stehen sie hier (der Test `test_streams_reference` vergleicht beide). Python-Services
legen Streams nur an und ändern bestehende nie (Rechte: #76).
"""

from __future__ import annotations

import logging

from nats.js.api import DiscardPolicy, RetentionPolicy, StorageType, StreamConfig
from nats.js.client import JetStreamContext
from nats.js.errors import NotFoundError

logger = logging.getLogger(__name__)

_COMMON = {"max_age": 0, "duplicate_window": 120.0}

STREAMS: dict[str, StreamConfig] = {
    "VP_EVENTS": StreamConfig(
        name="VP_EVENTS",
        description=(
            "Event-Log der Video-Pipeline: alle persistenten Events und Commands (Design-Doc 4.3)"
        ),
        subjects=[
            "vp.file.>",
            "vp.video.>",
            "vp.match.>",
            "vp.encode.started",
            "vp.encode.completed",
            "vp.encode.failed",
            "vp.encode.select",
            "vp.encode.scheduled",
            "vp.encode.skipped",
            "vp.verify.>",
            "vp.sort.>",
            "vp.artist.>",
            "vp.library.>",
            "vp.reject.>",
            "vp.trash.>",
            "vp.duplicate.>",
            "vp.job.>",
            "vp.config.>",
            "vp.service.pause",
            "vp.service.resume",
        ],
        retention=RetentionPolicy.LIMITS,
        storage=StorageType.FILE,
        num_replicas=1,
        max_consumers=-1,
        max_msgs=-1,
        max_bytes=10_737_418_240,
        max_msg_size=4_194_304,
        max_msgs_per_subject=-1,
        discard=DiscardPolicy.OLD,
        allow_direct=True,
        deny_delete=True,
        deny_purge=False,
        **_COMMON,
    ),
    "VP_HASH": StreamConfig(
        name="VP_HASH",
        description="Work-Queue der Hash-Aufträge (vp.hash.requested, Design-Doc 4.3)",
        subjects=["vp.hash.requested"],
        retention=RetentionPolicy.WORK_QUEUE,
        storage=StorageType.FILE,
        num_replicas=1,
        max_consumers=-1,
        max_msgs=-1,
        max_bytes=1_073_741_824,
        max_msg_size=1_048_576,
        max_msgs_per_subject=-1,
        discard=DiscardPolicy.NEW,
        allow_direct=False,
        deny_delete=False,
        deny_purge=False,
        **_COMMON,
    ),
    "VP_ENCODE": StreamConfig(
        name="VP_ENCODE",
        description="Work-Queues der Encoding-Aufträge, ein Subject je Profil (Design-Doc 4.4)",
        subjects=["vp.encode.requested.*"],
        retention=RetentionPolicy.WORK_QUEUE,
        storage=StorageType.FILE,
        num_replicas=1,
        max_consumers=-1,
        max_msgs=-1,
        max_bytes=1_073_741_824,
        max_msg_size=1_048_576,
        max_msgs_per_subject=-1,
        discard=DiscardPolicy.NEW,
        allow_direct=False,
        deny_delete=False,
        deny_purge=False,
        **_COMMON,
    ),
}

_COMPARED = (
    "subjects",
    "retention",
    "storage",
    "max_bytes",
    "max_msg_size",
    "discard",
    "allow_direct",
    "deny_delete",
)


async def ensure_streams(js: JetStreamContext) -> None:
    """Fehlende Streams anlegen (`INFO` → `CREATE`); Abweichungen nur loggen."""
    for name, wanted in STREAMS.items():
        try:
            info = await js.stream_info(name)
        except NotFoundError:
            await js.add_stream(config=wanted)
            logger.info("stream created", extra={"stream": name})
            continue
        for field in _COMPARED:
            have, want = getattr(info.config, field), getattr(wanted, field)
            if have != want:
                logger.warning(
                    "stream config differs",
                    extra={"stream": name, "field": field, "have": have, "want": want},
                )
