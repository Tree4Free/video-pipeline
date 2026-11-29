"""Rechte je Service gegen den Event-Katalog (Design-Doc 4.3) am laufenden Server."""

from __future__ import annotations

import asyncio
import uuid

import nats
import pytest
from catalog import (
    CATALOG,
    CATALOG_SUBJECTS,
    ENCODER,
    HASH_WORKER,
    REQUEST_REPLY,
    SERVICE_USERS,
    STREAMS,
    may_consume,
    subjects_in,
)
from conftest import api_request, connect


def consumer_request(stream: str, name: str, filter_subject: str) -> dict:
    return {
        "stream_name": stream,
        "config": {
            "name": name,
            "durable_name": name,
            "filter_subject": filter_subject,
            "ack_policy": "explicit",
            "inactive_threshold": 30_000_000_000,
        },
    }


def test_core_publish_matches_catalog(nats_server):
    """Jeder Service darf genau die Subjects veröffentlichen, deren Erzeuger er ist."""

    async def run():
        observer = await connect(nats_server, "admin")
        seen: set[tuple[str, str]] = set()

        async def on_msg(msg):
            seen.add((msg.subject, msg.data.decode()))

        await observer.nc.subscribe("vp.>", cb=on_msg)
        await observer.nc.flush()

        denied: dict[str, set[str]] = {}
        for user in SERVICE_USERS:
            conn = await connect(nats_server, user)
            for s in CATALOG_SUBJECTS:
                await conn.nc.publish(s.name, user.encode())
            await conn.settle()
            denied[user] = conn.denied("Publish")
            await conn.close()
        await observer.nc.flush()
        await asyncio.sleep(0.2)
        await observer.close()

        expected = {(s.name, u) for s in CATALOG_SUBJECTS for u in s.producers}
        assert seen == expected
        for user in SERVICE_USERS:
            expected_denied = {
                s.name for s in CATALOG_SUBJECTS if user not in s.producers
            }
            assert denied[user] == expected_denied, user

    asyncio.run(run())


def test_core_subscribe_matches_catalog(nats_server):
    """Direkt abonnieren dürfen Services nur nicht persistente Subjects, die sie verbrauchen.

    Persistente Subjects werden ausschließlich über JetStream-Consumer gelesen.
    """

    async def run():
        for user in SERVICE_USERS:
            conn = await connect(nats_server, user)
            for s in CATALOG_SUBJECTS:
                await conn.nc.subscribe(s.name)
            await conn.nc.subscribe("vp.>")
            await conn.nc.subscribe(">")
            await conn.settle()
            allowed = {
                s.name
                for s in CATALOG_SUBJECTS
                if s.stream is None and user in s.consumers
            }
            expected_denied = {s.name for s in CATALOG_SUBJECTS} - allowed | {
                "vp.>",
                ">",
            }
            assert conn.denied("Subscription") == expected_denied, user
            await conn.close()

    asyncio.run(run())


def test_consumer_creation_matches_catalog(streams):
    """Consumer auf einem Stream darf nur anlegen, wer das Subject verbraucht."""

    async def run():
        for user in SERVICE_USERS:
            conn = await connect(streams, user)
            requests = []
            for s in CATALOG_SUBJECTS:
                if s.stream is None:
                    continue
                # Work-Queues erlauben je Filter nur einen Consumer: fester Name
                # (idempotent), auf VP_EVENTS ein eindeutiger.
                if s.stream == "VP_EVENTS":
                    name = f"t-{user}-{uuid.uuid4().hex[:8]}"
                else:
                    name = f"test-{s.stream.lower()}"
                subject = f"$JS.API.CONSUMER.CREATE.{s.stream}.{name}.{s.name}"
                requests.append((s, subject, consumer_request(s.stream, name, s.name)))
            responses = await asyncio.gather(
                *(api_request(conn, subj, body) for _, subj, body in requests)
            )
            await conn.settle()
            denied = conn.denied("Publish")
            for (s, subj, _), resp in zip(requests, responses, strict=True):
                # Der Catalog liest den gesamten Event-Stream (Event-Log)
                if may_consume(user, s):
                    assert resp is not None and "error" not in resp, (
                        user,
                        s.name,
                        resp,
                    )
                else:
                    assert resp is None and subj.lower() in denied, (user, s.name, resp)
            await conn.close()

    asyncio.run(run())


def test_catalog_reads_whole_event_stream(streams):
    async def run():
        catalog = await connect(streams, CATALOG)
        name = f"t-catalog-all-{uuid.uuid4().hex[:8]}"
        body = consumer_request("VP_EVENTS", name, "vp.>")
        del body["config"]["filter_subject"]
        resp = await api_request(
            catalog, f"$JS.API.CONSUMER.CREATE.VP_EVENTS.{name}", body
        )
        assert resp is not None and "error" not in resp, resp
        await catalog.close()

        analyzer = await connect(streams, "analyzer")
        resp = await api_request(
            analyzer, f"$JS.API.CONSUMER.CREATE.VP_EVENTS.{name}x", body
        )
        assert resp is None
        await analyzer.close()

    asyncio.run(run())


def test_consumer_filter_cannot_be_widened(streams):
    """Der Filter im Request-Body muss zum (erlaubten) Filter im API-Subject passen."""

    async def run():
        conn = await connect(streams, "analyzer")
        name = f"t-widen-{uuid.uuid4().hex[:8]}"
        body = consumer_request("VP_EVENTS", name, "vp.video.>")
        subject = f"$JS.API.CONSUMER.CREATE.VP_EVENTS.{name}.vp.match.completed"
        resp = await api_request(conn, subject, body)
        assert resp is not None and "error" in resp, resp

        # Altes API ohne Filter im Subject ist gesperrt
        resp = await api_request(
            conn, f"$JS.API.CONSUMER.DURABLE.CREATE.VP_EVENTS.{name}", body
        )
        assert resp is None
        resp = await api_request(conn, "$JS.API.CONSUMER.CREATE.VP_EVENTS", body)
        assert resp is None
        await conn.close()

    asyncio.run(run())


def test_catalog_cannot_consume_work_queues(streams):
    async def run():
        conn = await connect(streams, CATALOG)
        for stream in ("VP_HASH", "VP_ENCODE"):
            name = f"t-catalog-{uuid.uuid4().hex[:8]}"
            resp = await api_request(
                conn,
                f"$JS.API.CONSUMER.CREATE.{stream}.{name}",
                consumer_request(stream, name, ">"),
            )
            assert resp is None, stream
        await conn.close()

    asyncio.run(run())


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_services_create_streams_idempotently(streams, user):
    """Jeder Service darf die Pipeline-Streams anlegen (#9), aber nicht löschen."""

    from conftest import ensure_streams

    async def run():
        conn = await connect(streams, user)
        await ensure_streams(conn)
        await ensure_streams(conn)
        for stream in STREAMS:
            resp = await api_request(conn, f"$JS.API.STREAM.DELETE.{stream}")
            assert resp is None, (user, stream)
            resp = await api_request(conn, f"$JS.API.STREAM.PURGE.{stream}")
            assert resp is None, (user, stream)
        # fremde Streams anlegen ist nicht erlaubt
        resp = await api_request(
            conn,
            "$JS.API.STREAM.CREATE.OTHER",
            {"name": "OTHER", "subjects": ["other.>"]},
        )
        assert resp is None, user
        await conn.close()

    asyncio.run(run())


def test_request_reply_queries(nats_server):
    """Abfragen per Request/Reply (Catalog- und Matcher-Responder), nur erlaubte Fragende."""

    async def run():
        responders = {}
        for s in REQUEST_REPLY:
            (responder,) = s.consumers
            if responder not in responders:
                responders[responder] = await connect(nats_server, responder)

        async def respond(msg):
            await msg.respond(b'{"ok": true}')

        for s in REQUEST_REPLY:
            (responder,) = s.consumers
            await responders[responder].nc.subscribe(s.name, queue=responder, cb=respond)
        for conn in responders.values():
            await conn.nc.flush()

        for s in REQUEST_REPLY:
            (responder,) = s.consumers
            for user in SERVICE_USERS:
                if user == responder:
                    continue
                conn = await connect(nats_server, user)
                try:
                    reply = await conn.nc.request(s.name, b"{}", timeout=0.5)
                    answered = reply.data == b'{"ok": true}'
                except (TimeoutError, nats.errors.TimeoutError):
                    answered = False
                assert answered == (user in s.producers), (user, s.name)
                await conn.close()
        for conn in responders.values():
            await conn.close()

    asyncio.run(run())


def test_wrong_password_and_unknown_user_rejected(nats_server):
    async def run():
        for user, password in (("analyzer", "wrong"), ("nobody", "x")):
            with pytest.raises(nats.errors.Error):
                await nats.connect(
                    nats_server.url,
                    user=user,
                    password=password,
                    allow_reconnect=False,
                    max_reconnect_attempts=0,
                    connect_timeout=2,
                )

    asyncio.run(run())


def test_work_queues_end_to_end(streams):
    """Hash- und Encode-Aufträge erreichen genau ihren Worker (Durable Pull-Consumer)."""

    async def run():
        analyzer = await connect(streams, "analyzer")
        worker = await connect(streams, HASH_WORKER)
        encoder = await connect(streams, ENCODER)

        await worker.js.add_consumer(
            "VP_HASH",
            name="test-vp_hash",
            durable_name="test-vp_hash",
            filter_subject="vp.hash.requested",
            ack_policy="explicit",
            inactive_threshold=30.0,
        )
        msg_id = uuid.uuid4().hex
        ack = await analyzer.js.publish(
            "vp.hash.requested", b"{}", headers={"Nats-Msg-Id": msg_id}
        )
        assert ack.stream == "VP_HASH"
        sub = await worker.js.pull_subscribe_bind("test-vp_hash", stream="VP_HASH")
        # Andere Tests können ebenfalls Aufträge eingestellt haben
        received = []
        while msg_id not in received:
            for msg in await sub.fetch(10, timeout=2):
                received.append((msg.headers or {}).get("Nats-Msg-Id"))
                await msg.ack_sync()

        profile = f"t{uuid.uuid4().hex[:8]}"
        await encoder.js.add_consumer(
            "VP_ENCODE",
            name=f"encoder-{profile}",
            durable_name=f"encoder-{profile}",
            filter_subject=f"vp.encode.requested.{profile}",
            ack_policy="explicit",
            inactive_threshold=30.0,
        )
        await analyzer.js.publish(f"vp.encode.requested.{profile}", b"{}")
        sub = await encoder.js.pull_subscribe_bind(
            f"encoder-{profile}", stream="VP_ENCODE"
        )
        msgs = await sub.fetch(1, timeout=2)
        await msgs[0].in_progress()
        await msgs[0].ack_sync()

        for c in (analyzer, worker, encoder):
            await c.close()

    asyncio.run(run())


def test_event_flow_with_deduplication(streams):
    """Events landen in VP_EVENTS, Nats-Msg-Id dedupliziert (mindestens einmal)."""

    async def run():
        worker = await connect(streams, HASH_WORKER)
        matcher = await connect(streams, "matcher")
        name = f"matcher-{uuid.uuid4().hex[:8]}"
        await matcher.js.add_consumer(
            "VP_EVENTS",
            name=name,
            durable_name=name,
            filter_subject="vp.video.hashed",
            deliver_policy="new",
            ack_policy="explicit",
            inactive_threshold=30.0,
        )
        event_id = uuid.uuid4().hex
        first = await worker.js.publish(
            "vp.video.hashed", event_id.encode(), headers={"Nats-Msg-Id": event_id}
        )
        second = await worker.js.publish(
            "vp.video.hashed", event_id.encode(), headers={"Nats-Msg-Id": event_id}
        )
        assert first.stream == "VP_EVENTS" and not first.duplicate
        assert second.duplicate

        sub = await matcher.js.pull_subscribe_bind(name, stream="VP_EVENTS")
        msgs = await sub.fetch(1, timeout=2)
        assert msgs[0].data == event_id.encode()
        await msgs[0].ack_sync()
        with pytest.raises(nats.errors.TimeoutError):
            await sub.fetch(1, timeout=0.5)

        for c in (worker, matcher):
            await c.close()

    asyncio.run(run())


def test_streams_cover_catalog(streams):
    """Jedes persistente Subject landet im richtigen Stream, Core-Subjects in keinem."""

    async def run():
        admin = await connect(streams, "admin")
        for stream in STREAMS:
            for s in subjects_in(stream):
                ack = await admin.js.publish(s.name, b"{}")
                assert ack.stream == stream, s.name
        for s in subjects_in(None):
            # kein Stream bestätigt die Nachricht
            with pytest.raises(nats.errors.Error):
                await admin.js.publish(s.name, b"{}", timeout=1)
        await admin.close()

    asyncio.run(run())
