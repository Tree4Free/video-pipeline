"""Reconcile against a fake catalog (several pages, one video split over two pages)."""

from __future__ import annotations

import asyncio

import numpy as np
import pytest

from hash_service import rebuild
from hash_service.idmap import IdMap
from hash_service.matcher import Matcher, Thresholds
from hash_service.models import CatalogHashesExportRequestV1, CatalogHashesExportResponseV1
from hash_service.runtime.query import QueryError
from hash_service.types import FrameHash

A = "01JD7W3K5Q8Z9X2M4N6P8R0T1V"
B = "01J9QH2B4C6D8E0F1G3H5J7K9M"
C = "01JD80A2B4C6D8E0F1G3H5J7K9"
T = Thresholds()


def codes(seed: int, n: int = 60) -> np.ndarray:
    return np.random.default_rng(seed).integers(0, 256, size=(n, 32), dtype=np.uint8)


def jframes(c: np.ndarray, start: int = 0) -> list[dict]:
    return [
        {
            "frame_number": start + i,
            "pdq_hash": x.tobytes().hex(),
            "quality": 90,
            "timestamp_s": 1.0,
        }
        for i, x in enumerate(c)
    ]


def video(vid: str, c: np.ndarray, sha: str, *, complete: bool = True, start: int = 0) -> dict:
    return {
        "video_id": vid,
        "sha256": sha,
        "status": "active",
        "complete": complete,
        "frames": jframes(c, start),
    }


def page(videos: list[dict], cursor: str | None, exceptions: list[dict] | None = None) -> dict:
    d: dict = {"videos": videos, "next_cursor": cursor}
    if exceptions is not None:
        d["exceptions"] = exceptions
    return d


class FakeCatalog:
    """Pages keyed by request cursor; `fail` errors are raised first."""

    def __init__(self, pages: dict[str | None, dict], fail: list[QueryError] | None = None) -> None:
        self.pages = pages
        self.fail = fail or []
        self.cursors: list[str | None] = []

    async def request(self, subject: str, body: bytes, timeout: float):
        assert subject == "vp.catalog.hashes.export"
        req = CatalogHashesExportRequestV1.model_validate_json(body)
        self.cursors.append(req.cursor)
        if self.fail:
            raise_ = self.fail.pop(0)
            raise _as_nats(raise_)
        data = CatalogHashesExportResponseV1.model_validate(self.pages[req.cursor])
        return type(
            "M", (), {"data": data.model_dump_json(by_alias=True).encode(), "headers": None}
        )()


def _as_nats(e: QueryError) -> Exception:
    from nats.errors import TimeoutError as NatsTimeoutError

    return NatsTimeoutError()


A_CODES, B_CODES = codes(1, 80), codes(2)
PAGES = {
    None: page(
        [
            video(A, A_CODES[:50], "a" * 64, complete=False),
        ],
        "p2",
        exceptions=[{"a": A, "b": B}],
    ),
    "p2": page(
        [video(A, A_CODES[50:], "a" * 64, start=50), video(B, B_CODES, "b" * 64)],
        None,
    ),
}


def frame_hashes(c: np.ndarray) -> list[FrameHash]:
    return [FrameHash(i, float(i), 90, x.tobytes()) for i, x in enumerate(c)]


async def test_full_build_from_empty_index() -> None:
    m, ids = Matcher(), IdMap()
    cat = FakeCatalog(PAGES)
    stats = await rebuild.reconcile(m, ids, cat)  # type: ignore[arg-type]
    assert stats is not None and (stats.pages, stats.added, stats.exceptions) == (2, 2, 1)
    assert cat.cursors == [None, "p2"]
    assert len(m) == 2 and m._videos[ids.get(A)][1] == 80  # A reassembled from two pages
    assert m.is_exception(ids.get(A), ids.get(B))
    hits = m.query(frame_hashes(A_CODES), "z" * 64, T)
    assert [h.existing_id for h in hits] == [ids.get(A)]
    # the exception takes effect in query: B queried with A's id is not reported against A
    assert m.query(frame_hashes(A_CODES), "z" * 64, T, video_id=ids.get(B)) == []


async def test_snapshot_with_missing_and_extra_video() -> None:
    m, ids = Matcher(), IdMap()
    m.add(ids.intern(B), frame_hashes(B_CODES), "b" * 64)  # already there
    m.add(ids.intern(C), frame_hashes(codes(3)), "c" * 64)  # not in catalog any more
    stats = await rebuild.reconcile(m, ids, FakeCatalog(PAGES))  # type: ignore[arg-type]
    assert stats is not None
    assert (stats.added, stats.unchanged, stats.removed) == (1, 1, 1)
    assert ids.get(A) in m and ids.get(B) in m and ids.get(C) not in m


async def test_retryable_error_is_retried_with_same_cursor() -> None:
    cat = FakeCatalog(PAGES, fail=[QueryError("t", retryable=True)] * 2)
    stats = await rebuild.reconcile(
        Matcher(),
        IdMap(),
        cat,
        backoff_start_s=0.01,
        backoff_max_s=0.02,  # type: ignore[arg-type]
    )
    assert stats is not None and cat.cursors == [None, None, None, "p2"]


async def test_non_retryable_error_is_raised() -> None:
    class Bad:
        async def request(self, subject, body, timeout):
            return type(
                "M",
                (),
                {
                    "data": b"",
                    "headers": {
                        "Nats-Service-Error": "bad cursor",
                        "Nats-Service-Error-Code": "400",
                    },
                },
            )()

    with pytest.raises(QueryError) as e:
        await rebuild.reconcile(Matcher(), IdMap(), Bad())  # type: ignore[arg-type]
    assert e.value.code == 400


async def test_stop_aborts_retry_loop() -> None:
    stop = asyncio.Event()
    cat = FakeCatalog(PAGES, fail=[QueryError("t", retryable=True)] * 100)
    task = asyncio.create_task(rebuild.reconcile(Matcher(), IdMap(), cat, stop, backoff_start_s=5))  # type: ignore[arg-type]
    await asyncio.sleep(0.05)
    stop.set()
    assert await asyncio.wait_for(task, 2) is None
