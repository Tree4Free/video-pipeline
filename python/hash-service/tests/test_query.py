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


class FakeSub:
    def __init__(self) -> None:
        self.drained = False

    async def drain(self) -> None:
        self.drained = True


class FakeServerNc:
    """Records the subscription and published replies; `deliver` simulates an incoming request."""

    def __init__(self) -> None:
        self.cb = None
        self.queue: str | None = None
        self.sub = FakeSub()
        self.published: list[tuple[str, bytes, dict[str, str] | None]] = []

    async def subscribe(self, subject: str, queue: str = "", cb=None):
        self.subject, self.queue, self.cb = subject, queue, cb
        return self.sub

    async def publish(self, subject: str, payload: bytes = b"", headers=None) -> None:
        self.published.append((subject, payload, headers))

    async def deliver(self, data: bytes, reply: str = "_INBOX.1") -> None:
        await self.cb(type("M", (), {"data": data, "reply": reply})())


async def start_server(handler):
    import asyncio

    from hash_service.runtime.query import serve

    nc, stop = FakeServerNc(), asyncio.Event()
    task = asyncio.create_task(
        serve(nc, SUBJECT, CatalogHashesExportRequestV1, handler, queue="q", stop=stop)  # type: ignore[arg-type]
    )
    for _ in range(10):
        await asyncio.sleep(0)
        if nc.cb is not None:
            break
    return nc, stop, task


async def test_serve_replies_json_and_drains_on_stop() -> None:
    async def handler(req: CatalogHashesExportRequestV1) -> CatalogHashesExportResponseV1:
        return CatalogHashesExportResponseV1(videos=[], next_cursor=None)

    nc, stop, task = await start_server(handler)
    assert nc.queue == "q"
    await nc.deliver(b'{"max_frames": 10}')
    subject, body, headers = nc.published[0]
    assert subject == "_INBOX.1" and headers is None and b"videos" in body
    stop.set()
    await task
    assert nc.sub.drained


async def test_serve_invalid_body_is_400_via_header() -> None:
    async def handler(req):  # noqa: ANN001, ANN202
        raise AssertionError("must not be called")

    nc, stop, task = await start_server(handler)
    await nc.deliver(b'{"max_frames": "x"}')
    _, body, headers = nc.published[0]
    assert body == b"" and headers is not None
    assert headers["Nats-Service-Error-Code"] == "400"
    stop.set()
    await task


async def test_serve_handler_errors_and_keeps_running() -> None:
    from hash_service.runtime.query import QueryReplyError

    calls = 0

    async def handler(req):  # noqa: ANN001, ANN202
        nonlocal calls
        calls += 1
        if calls == 1:
            raise QueryReplyError(404, "nope")
        if calls == 2:
            raise RuntimeError("secret detail")
        return CatalogHashesExportResponseV1(videos=[], next_cursor=None)

    nc, stop, task = await start_server(handler)
    for _ in range(3):
        await nc.deliver(b'{"max_frames": 10}')
    (_, _, h1), (_, _, h2), (_, _, h3) = nc.published
    assert h1 is not None and h1["Nats-Service-Error-Code"] == "404"
    assert h2 is not None and h2["Nats-Service-Error-Code"] == "500"
    assert "secret" not in h2["Nats-Service-Error"]
    assert h3 is None
    stop.set()
    await task
