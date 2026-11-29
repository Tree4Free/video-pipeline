"""Query client: header errors, invalid body, timeout (fake NATS client, no server)."""

from __future__ import annotations

import pytest
from nats.errors import NoRespondersError
from nats.errors import TimeoutError as NatsTimeoutError

from hash_service.models import CatalogHashesExportRequestV1, CatalogHashesExportResponseV1
from hash_service.runtime.query import QueryError, request


class Msg:
    def __init__(self, data: bytes = b"", headers: dict[str, str] | None = None) -> None:
        self.data = data
        self.headers = headers


class FakeNc:
    def __init__(self, reply: Msg | Exception) -> None:
        self.reply = reply
        self.sent: list[tuple[str, bytes]] = []

    async def request(self, subject: str, body: bytes, timeout: float) -> Msg:
        self.sent.append((subject, body))
        if isinstance(self.reply, Exception):
            raise self.reply
        return self.reply


REQ = CatalogHashesExportRequestV1(max_frames=10)
SUBJECT = "vp.catalog.hashes.export"


async def call(reply: Msg | Exception):
    nc = FakeNc(reply)
    return await request(nc, SUBJECT, REQ, CatalogHashesExportResponseV1), nc  # type: ignore[arg-type]


async def test_ok_sends_json_without_envelope() -> None:
    resp, nc = await call(Msg(b'{"videos": [], "next_cursor": null}'))
    assert resp.videos == [] and resp.next_cursor is None
    subject, body = nc.sent[0]
    assert subject == SUBJECT
    assert b'"max_frames":10' in body and b"cursor" not in body and b"specversion" not in body


@pytest.mark.parametrize(
    ("code", "retryable", "not_found"),
    [("404", False, True), ("400", False, False), ("500", True, False)],
)
async def test_error_headers(code: str, retryable: bool, not_found: bool) -> None:
    with pytest.raises(QueryError) as e:
        await call(Msg(b"", {"Nats-Service-Error": "boom", "Nats-Service-Error-Code": code}))
    assert e.value.code == int(code)
    assert e.value.is_retryable is retryable
    assert e.value.is_not_found is not_found
    assert "boom" in str(e.value)


@pytest.mark.parametrize("raw", ["abc", "200", None])
async def test_missing_or_invalid_code_is_500(raw: str | None) -> None:
    headers = {"Nats-Service-Error": "x"}
    if raw is not None:
        headers["Nats-Service-Error-Code"] = raw
    with pytest.raises(QueryError) as e:
        await call(Msg(b"", headers))
    assert e.value.code == 500 and e.value.is_retryable


async def test_invalid_body() -> None:
    with pytest.raises(QueryError) as e:
        await call(Msg(b'{"videos": 3}'))
    assert e.value.code == 500
    with pytest.raises(QueryError):
        await call(Msg(b"not json"))


@pytest.mark.parametrize("exc", [NatsTimeoutError(), NoRespondersError()])
async def test_timeout_and_no_responders_are_retryable(exc: Exception) -> None:
    with pytest.raises(QueryError) as e:
        await call(exc)
    assert e.value.code is None and e.value.is_retryable
