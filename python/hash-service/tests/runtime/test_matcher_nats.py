"""Worker + matcher against a real nats-server and generated test videos.

Skipped without `nats-server` or `ffmpeg`/`pdqhash`. Not verifiable in every environment
(see issue #96); it runs once the CI is available again.
"""

from __future__ import annotations

import asyncio
import json
import shutil
from pathlib import Path

import nats
import pytest

from hash_service.matcher_service import run_matcher
from hash_service.runtime import EventContext, Publisher, ServiceRuntime, Source, new_ulid
from hash_service.worker import run_worker

from .test_worker_nats import make_video, request

pytest.importorskip("pdqhash")
pytestmark = pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="ffmpeg not installed")


async def start(server, service: str, root: Path, run):
    rt = await ServiceRuntime.start(
        service,
        version="test",
        heartbeat_interval_s=30,
        env={"VP_NATS_URL": server.url, "VP_INSTANCE": service, "VP_STORAGE_ROOT": str(root)},
        install_signal_handlers=False,
    )
    return rt, asyncio.create_task(run(rt))


async def stop(rt, task) -> None:
    rt.stop.set()
    await asyncio.wait_for(task, 15)
    await rt.run_until_stopped()


async def test_second_copy_is_reported_as_duplicate(nats_server, tmp_path: Path) -> None:
    root = tmp_path / "data"
    first, second = new_ulid(), new_ulid()
    for vid in (first, second):
        make_video(root / "work" / vid / "original.mp4")  # identical content

    nc = await nats.connect(nats_server.url)
    completed: list[dict] = []

    async def on_completed(msg) -> None:
        completed.append(json.loads(msg.data))

    await nc.subscribe("vp.match.completed", cb=on_completed)
    wrt, wtask = await start(nats_server, "hash-worker", root, run_worker)
    mrt, mtask = await start(nats_server, "matcher", root, run_matcher)
    try:
        pub = Publisher(nc, Source("analyzer", "test"))

        async def wait_for(n: int) -> None:
            deadline = asyncio.get_running_loop().time() + 60
            while len(completed) < n:
                assert asyncio.get_running_loop().time() < deadline, "no vp.match.completed"
                await asyncio.sleep(0.1)

        await pub.publish(request(first, f"work/{first}/original.mp4"), EventContext.origin())
        await wait_for(1)
        assert completed[0]["data"]["candidates"] == []
        await pub.publish(request(second, f"work/{second}/original.mp4"), EventContext.origin())
        await wait_for(2)
        data = completed[1]["data"]
        assert data["video_id"] == second and data["index_size_videos"] == 2
        assert [(c["video_id"], c["match_type"]) for c in data["candidates"]] == [(first, "exact")]
    finally:
        await stop(wrt, wtask)
        await stop(mrt, mtask)
        await nc.close()
