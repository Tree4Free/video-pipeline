"""Rechte je Service gegen den Event-Katalog (Design-Doc 4.3) am laufenden Server."""

from __future__ import annotations

import asyncio
import uuid

import gen_permissions
import nats
import pytest
from catalog import (
    ANALYZER,
    CATALOG,
    CATALOG_SUBJECTS,
    ENCODER,
    HASH_WORKER,
    MATCHER,
    REQUEST_REPLY,
    SERVICE_USERS,
    SORTER,
    STREAMS,
    consumer_name_for,
    is_broadcast,
    may_core_subscribe,
    subjects_in,
)
from conftest import (
    api_request,
    connect,
    load_definition,
    pull_request,
    reset_consumer,
)
from gen_permissions import BROADCAST, CATALOG_CONSUMER


def consumer_request(stream: str, name: str, filter_subject: str) -> dict:
    return {
        "stream_name": stream,
        "config": {
            "name": name,
            "durable_name": name,
            "filter_subject": filter_subject,
            "ack_policy": "explicit",
            # workqueue streams (VP_HASH, VP_ENCODE) only accept "all", like the services
            "deliver_policy": "all",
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
    """Direkt abonnieren dürfen Services nur nicht persistente Subjects, die sie verbrauchen,
    und die Broadcast-Subjects (Pause/Resume, Job-Commands, Künstler; #76).

    Alle übrigen persistenten Subjects werden ausschließlich über JetStream-Consumer gelesen.
    """

    async def run():
        for user in SERVICE_USERS:
            conn = await connect(nats_server, user)
            for s in CATALOG_SUBJECTS:
                await conn.nc.subscribe(s.name)
            await conn.nc.subscribe("vp.>")
            await conn.nc.subscribe(">")
            await conn.settle()
            allowed = {s.name for s in CATALOG_SUBJECTS if may_core_subscribe(user, s)}
            expected_denied = {s.name for s in CATALOG_SUBJECTS} - allowed | {
                "vp.>",
                ">",
            }
            assert conn.denied("Subscription") == expected_denied, user
            await conn.close()

    asyncio.run(run())


def test_consumer_creation_matches_catalog(streams):
    """Consumer legt nur an, wer das Subject verbraucht – und nur unter dem festen Namen.

    Broadcast-Subjects (Core-Abo) und fremde Subjects sind auch mit eigenem Namen gesperrt;
    der Catalog legt nur `catalog-all` an. Ein zufälliger Name mit erlaubtem Filter wird
    abgewiesen (#76).
    """

    async def run():
        for user in SERVICE_USERS:
            conn = await connect(streams, user)
            requests = []
            for s in CATALOG_SUBJECTS:
                if s.stream is None:
                    continue
                fixed = consumer_name_for(user, s)
                # Der Catalog liest alles mit einem Consumer (Filter `vp.>`), siehe unten.
                if user == CATALOG:
                    continue
                name = fixed or f"{user}-{uuid.uuid4().hex[:8]}"
                if fixed:
                    await reset_consumer(s.stream, name, streams)
                subject = f"$JS.API.CONSUMER.CREATE.{s.stream}.{name}.{s.name}"
                requests.append(
                    (
                        s,
                        fixed is not None,
                        subject,
                        consumer_request(s.stream, name, s.name),
                    )
                )
                # VP_ENCODE: Profilnamen sind Konfiguration, der Name bleibt `*` (nur Encoder
                # hat dort Rechte, siehe README)
                if fixed is None or s.stream == "VP_ENCODE":
                    continue
                # derselbe Filter unter einem zufälligen Namen: gesperrt
                rnd = f"{user}-{uuid.uuid4().hex[:8]}"
                requests.append(
                    (
                        s,
                        False,
                        f"$JS.API.CONSUMER.CREATE.{s.stream}.{rnd}.{s.name}",
                        consumer_request(s.stream, rnd, s.name),
                    )
                )
            responses = await asyncio.gather(
                *(api_request(conn, subj, body) for _, _, subj, body in requests)
            )
            await conn.settle()
            denied = conn.denied("Publish")
            for (s, allowed, subj, _), resp in zip(requests, responses, strict=True):
                if allowed:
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
    """Der Catalog liest VP_EVENTS mit genau einem Consumer (`catalog-all`), sonst nichts."""

    async def run():
        stream, name = CATALOG_CONSUMER
        await reset_consumer(stream, name, streams)
        body = consumer_request(stream, name, "vp.>")
        catalog = await connect(streams, CATALOG)
        for subject in (
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}.vp.>",
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}",
        ):
            resp = await api_request(catalog, subject, body)
            assert resp is not None and "error" not in resp, (subject, resp)
        # anderer Name: gesperrt
        other = f"catalog-{uuid.uuid4().hex[:8]}"
        resp = await api_request(
            catalog, f"$JS.API.CONSUMER.CREATE.{stream}.{other}.vp.>", body
        )
        assert resp is None
        await catalog.close()

        analyzer = await connect(streams, ANALYZER)
        resp = await api_request(
            analyzer, f"$JS.API.CONSUMER.CREATE.{stream}.{name}", body
        )
        assert resp is None
        await analyzer.close()

    asyncio.run(run())


def test_consumer_filter_cannot_be_widened(streams):
    """Der Filter im Request-Body muss zum (erlaubten) Filter im API-Subject passen."""

    async def run():
        conn = await connect(streams, "analyzer")
        name = "analyzer-match-completed"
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
            name = CATALOG_CONSUMER[1]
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
    """Jeder Service darf fehlende Pipeline-Streams anlegen (INFO → CREATE), aber nicht
    löschen. Angleichen per UPDATE darf nur der Catalog (siehe `test_only_catalog_updates_streams`).
    """

    from conftest import ensure_streams

    async def run():
        conn = await connect(streams, user)
        await ensure_streams(conn, allow_update=user == CATALOG)
        await ensure_streams(conn, allow_update=user == CATALOG)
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


@pytest.mark.parametrize("user", SERVICE_USERS)
def test_only_catalog_updates_streams(streams, user):
    """`STREAM.UPDATE` (Limits ändern, z. B. `max_age` verkleinern) dürfen nur Catalog und
    admin; Worker können das Event-Log so nicht leeren (#76)."""

    async def run():
        conn = await connect(streams, user)
        for stream in STREAMS:
            resp = await api_request(
                conn, f"$JS.API.STREAM.UPDATE.{stream}", load_definition(stream)
            )
            await conn.settle()
            if user == CATALOG:
                assert resp is not None and "error" not in resp, (stream, resp)
            else:
                assert resp is None, (user, stream)
                assert f"$js.api.stream.update.{stream}".lower() in conn.denied(
                    "Publish"
                )
        await conn.close()

    asyncio.run(run())


def test_cannot_use_foreign_consumer(streams):
    """Kein Zugriff auf Consumer anderer Services: weder lesen, bestätigen noch abfragen."""

    async def run():
        sorter = await connect(streams, SORTER)
        catalog = await connect(streams, CATALOG)
        foreign = []
        # fremde Consumer existieren wirklich (angelegt von ihren Besitzern)
        name = "sorter-verify-completed"
        await reset_consumer("VP_EVENTS", name, streams)
        resp = await api_request(
            sorter,
            f"$JS.API.CONSUMER.CREATE.VP_EVENTS.{name}.vp.verify.completed",
            consumer_request("VP_EVENTS", name, "vp.verify.completed"),
        )
        assert resp is not None and "error" not in resp, resp
        foreign.append(name)
        stream, name = CATALOG_CONSUMER
        await reset_consumer(stream, name, streams)
        resp = await api_request(
            catalog,
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}.vp.>",
            consumer_request(stream, name, "vp.>"),
        )
        assert resp is not None and "error" not in resp, resp
        foreign.append(name)
        await sorter.close()
        await catalog.close()

        for user in (ANALYZER, HASH_WORKER, MATCHER, ENCODER):
            conn = await connect(streams, user)
            subjects = []
            for name in foreign:
                subjects += [
                    f"$JS.API.CONSUMER.INFO.VP_EVENTS.{name}",
                    f"$JS.API.CONSUMER.MSG.NEXT.VP_EVENTS.{name}",
                ]
            for subject in subjects:
                assert await api_request(conn, subject) is None, (user, subject)
            for name in foreign:
                # Bestätigen = Veröffentlichen auf das Ack-Subject der Nachricht
                ack = f"$JS.ACK.VP_EVENTS.{name}.1.1.1.1.0"
                await conn.nc.publish(ack, b"")
                subjects.append(ack)
            await conn.settle()
            denied = conn.denied("Publish")
            assert {s.lower() for s in subjects} <= denied, user
            await conn.close()

    asyncio.run(run())


def test_catalog_replay_consumer(streams):
    """`vp-catalog replay` (#175): nur der Catalog darf `catalog-replay` anlegen, lesen,
    bestätigen und löschen; `catalog-all` darf er nicht löschen, fremde Dienste nichts davon."""

    async def run():
        stream, name = gen_permissions.CATALOG_REPLAY_CONSUMER
        await reset_consumer(stream, name, streams)
        body = consumer_request(stream, name, "vp.>")
        catalog = await connect(streams, CATALOG)
        for subject in (
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}.vp.>",
            f"$JS.API.CONSUMER.CREATE.{stream}.{name}",
        ):
            resp = await api_request(catalog, subject, body)
            assert resp is not None and "error" not in resp, (subject, resp)
        info = f"$JS.API.CONSUMER.INFO.{stream}.{name}"
        assert await api_request(catalog, info) is not None, info
        # an empty consumer answers a no_wait pull with a 404/408 status message
        nxt = f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{name}"
        reply = await pull_request(catalog, nxt)
        assert reply is not None, nxt
        assert not reply.headers or reply.headers.get("Status") in {"404", "408"}
        # Bestätigen = Veröffentlichen auf das Ack-Subject (nur Rechteprüfung)
        await catalog.nc.publish(f"$JS.ACK.{stream}.{name}.1.1.1.1.0", b"")
        resp = await api_request(catalog, f"$JS.API.CONSUMER.DELETE.{stream}.{name}")
        assert resp is not None and "error" not in resp, resp
        # den Betriebs-Consumer darf er nicht löschen, andere Namen auch nicht
        other = (
            f"$JS.API.CONSUMER.DELETE.{stream}.{gen_permissions.CATALOG_CONSUMER[1]}"
        )
        rnd = f"$JS.API.CONSUMER.CREATE.{stream}.catalog-{uuid.uuid4().hex[:8]}.vp.>"
        assert await api_request(catalog, other) is None
        assert await api_request(catalog, rnd, body) is None
        await catalog.settle()
        assert {other.lower(), rnd.lower()} <= catalog.denied("Publish")
        await catalog.close()

        for user in (ANALYZER, HASH_WORKER, MATCHER, ENCODER, SORTER):
            conn = await connect(streams, user)
            subjects = [
                f"$JS.API.CONSUMER.CREATE.{stream}.{name}.vp.>",
                f"$JS.API.CONSUMER.CREATE.{stream}.{name}",
                f"$JS.API.CONSUMER.INFO.{stream}.{name}",
                f"$JS.API.CONSUMER.MSG.NEXT.{stream}.{name}",
                f"$JS.API.CONSUMER.DELETE.{stream}.{name}",
            ]
            for subject in subjects:
                assert await api_request(conn, subject, body) is None, (user, subject)
            await conn.settle()
            assert {s.lower() for s in subjects} <= conn.denied("Publish"), user
            await conn.close()

    asyncio.run(run())


def test_cannot_reconfigure_foreign_consumer(streams):
    """`CONSUMER.CREATE` ist create-or-update: mit fremdem Namen darf es nicht gehen, auch nicht
    mit einem Filter, den der Service selbst verbrauchen darf."""

    async def run():
        conn = await connect(streams, ANALYZER)
        attempts = [
            ("sorter-verify-completed", "vp.match.completed"),
            ("catalog-all", "vp.match.completed"),
            ("matcher-video-hashed", "vp.file.available"),
        ]
        subjects = []
        for name, filt in attempts:
            subject = f"$JS.API.CONSUMER.CREATE.VP_EVENTS.{name}.{filt}"
            subjects.append(subject)
            resp = await api_request(
                conn, subject, consumer_request("VP_EVENTS", name, filt)
            )
            assert resp is None, (name, resp)
        await conn.settle()
        assert {s.lower() for s in subjects} <= conn.denied("Publish")
        await conn.close()

    asyncio.run(run())


def test_broadcast_core_subscribe(nats_server):
    """Broadcasts erreichen jede Instanz per Core-Abo; nur die Services, die sie laut Katalog
    verbrauchen, dürfen sie abonnieren (#76)."""

    async def run():
        received: dict[str, list[str]] = {}
        conns = {}
        for user in SERVICE_USERS:
            conn = await connect(nats_server, user)
            conns[user] = conn
            received[user] = []

            async def on_msg(msg, user=user):
                received[user].append(msg.subject)

            for subject in BROADCAST:
                await conn.nc.subscribe(subject, cb=on_msg)
            await conn.settle()
            expected_denied = {s for s in BROADCAST if not is_broadcast(user, s)}
            assert conn.denied("Subscription") == expected_denied, user

        for subject in BROADCAST:
            await conns[CATALOG].nc.publish(subject, b"{}")
        await asyncio.sleep(0.3)
        for user in SERVICE_USERS:
            expected = {s for s in BROADCAST if is_broadcast(user, s)}
            assert set(received[user]) == expected, user
        for conn in conns.values():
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
            await responders[responder].nc.subscribe(
                s.name, queue=responder, cb=respond
            )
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

        hash_consumer = "hash-worker-hash-requested"
        await reset_consumer("VP_HASH", hash_consumer, streams)
        await worker.js.add_consumer(
            "VP_HASH",
            name=hash_consumer,
            durable_name=hash_consumer,
            filter_subject="vp.hash.requested",
            ack_policy="explicit",
            inactive_threshold=30.0,
        )
        msg_id = uuid.uuid4().hex
        ack = await analyzer.js.publish(
            "vp.hash.requested", b"{}", headers={"Nats-Msg-Id": msg_id}
        )
        assert ack.stream == "VP_HASH"
        sub = await worker.js.pull_subscribe_bind(hash_consumer, stream="VP_HASH")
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
        name = "matcher-video-hashed"
        await reset_consumer("VP_EVENTS", name, streams)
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
