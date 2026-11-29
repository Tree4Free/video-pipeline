"""Request/reply queries against the catalog (counterpart of `vp_common::nats::query`).

Core NATS request/reply without envelope; errors are reported in the headers
`Nats-Service-Error` / `Nats-Service-Error-Code`, never in the body (schemas/README.md).
"""

from __future__ import annotations

import logging

from nats.aio.client import Client
from nats.errors import NoRespondersError
from nats.errors import TimeoutError as NatsTimeoutError
from pydantic import ValidationError

from hash_service.models import SchemaModel

logger = logging.getLogger(__name__)

ERROR_HEADER = "Nats-Service-Error"
ERROR_CODE_HEADER = "Nats-Service-Error-Code"
DEFAULT_TIMEOUT_S = 5.0


class QueryError(Exception):
    """A query failed; `code` is the service error code (400/404/500), `None` for transport."""

    def __init__(self, message: str, code: int | None = None, *, retryable: bool = False) -> None:
        super().__init__(message)
        self.code = code
        self.retryable = retryable

    @property
    def is_not_found(self) -> bool:
        return self.code == 404

    @property
    def is_retryable(self) -> bool:
        """Timeouts, missing responders and 5xx; a 400/404 will not succeed on a retry."""
        return self.retryable or (self.code is not None and self.code >= 500)


def _error_code(raw: str | None) -> int:
    try:
        code = int(raw) if raw is not None else 500
    except ValueError:
        return 500
    return code if 400 <= code <= 599 else 500


async def request[T: SchemaModel](
    nc: Client,
    subject: str,
    payload: SchemaModel,
    response_model: type[T],
    timeout: float = DEFAULT_TIMEOUT_S,
) -> T:
    """Sends `payload` as JSON (no envelope) and validates the reply with `response_model`."""
    body = payload.model_dump_json(by_alias=True, exclude_none=True).encode()
    try:
        msg = await nc.request(subject, body, timeout=timeout)
    except NatsTimeoutError as e:
        raise QueryError(f"{subject}: timeout after {timeout}s", retryable=True) from e
    except NoRespondersError as e:
        raise QueryError(f"{subject}: no responder", retryable=True) from e
    headers = msg.headers or {}
    text = headers.get(ERROR_HEADER)
    code_raw = headers.get(ERROR_CODE_HEADER)
    if text is not None or code_raw is not None:
        raise QueryError(f"{subject}: {text or 'service error'}", _error_code(code_raw))
    try:
        return response_model.model_validate_json(msg.data)
    except ValidationError as e:
        # A reply violating the schema will not get better by asking again.
        raise QueryError(f"{subject}: invalid response: {e.error_count()} errors", 500) from e
