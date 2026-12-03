"""Strukturiertes Logging (Gegenstück zu `vp_common::telemetry`). Nur Standardbibliothek."""

from __future__ import annotations

import json
import logging
import os
import sys
from collections.abc import Mapping
from datetime import UTC, datetime

from hash_service.runtime.logs import FORWARD_LEVEL_ENV, install_forwarding, parse_forward_level

_STANDARD = set(logging.LogRecord("", 0, "", 0, "", (), None).__dict__) | {"message", "asctime"}


def _extras(record: logging.LogRecord) -> dict[str, object]:
    return {k: v for k, v in record.__dict__.items() if k not in _STANDARD}


class JsonFormatter(logging.Formatter):
    def __init__(self, service: str) -> None:
        super().__init__()
        self._service = service

    def format(self, record: logging.LogRecord) -> str:
        obj: dict[str, object] = {
            "time": datetime.fromtimestamp(record.created, UTC).strftime("%Y-%m-%dT%H:%M:%S.")
            + f"{int(record.msecs):03d}Z",
            "level": record.levelname,
            "service": self._service,
            "message": record.getMessage(),
        }
        obj.update(_extras(record))
        if record.exc_info:
            obj["exception"] = self.formatException(record.exc_info)
        return json.dumps(obj, ensure_ascii=False, default=str)


class PrettyFormatter(logging.Formatter):
    def format(self, record: logging.LogRecord) -> str:
        extra = " ".join(f"{k}={v}" for k, v in _extras(record).items())
        line = f"{record.levelname:<7} {record.name}: {record.getMessage()} {extra}".rstrip()
        if record.exc_info:
            line += "\n" + self.formatException(record.exc_info)
        return line


def init_logging(service: str, env: Mapping[str, str] | None = None) -> None:
    """JSON-Zeilen auf stderr; `VP_LOG_LEVEL` (Default INFO), `VP_LOG_FORMAT=pretty` lokal.

    Zusätzlich Weiterleitung über NATS ab `VP_LOG_FORWARD_LEVEL` (Default `info`, `off` schaltet
    sie ab), unabhängig vom stderr-Level. Mehrfaches Aufrufen ist unkritisch (ein Puffer).
    """
    env = os.environ if env is None else env
    level = getattr(logging, env.get("VP_LOG_LEVEL", "INFO").upper(), None)
    if not isinstance(level, int):
        level = logging.INFO
    handler = logging.StreamHandler(sys.stderr)
    handler.setLevel(level)
    if env.get("VP_LOG_FORMAT", "").lower() == "pretty":
        handler.setFormatter(PrettyFormatter())
    else:
        handler.setFormatter(JsonFormatter(service))
    forward_level, invalid = parse_forward_level(env.get(FORWARD_LEVEL_ENV))
    forward = install_forwarding(forward_level)
    root = logging.getLogger()
    root.handlers[:] = [handler] if forward is None else [handler, forward]
    # The root level is the minimum of both: each handler filters by its own level.
    root.setLevel(level if forward_level is None else min(level, forward_level))
    if invalid:
        logging.getLogger(__name__).warning(invalid)
