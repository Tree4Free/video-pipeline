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


class FakeCatalog:
    """Answers `vp.catalog.hashes.export` from the `vp.video.hashed` events it has seen."""

    def __init__(self, nc) -> None:
        self.nc = nc
        self.videos: dict[str, dict] = {}
        self.exports = 0

    async def start(self) -> None:
        await self.nc.subscribe("vp.video.hashed", cb=self._on_hashed)
        await self.nc.subscribe("vp.catalog.hashes.export", cb=self._on_export)

    async def _on_hashed(self, msg) -> None:
        data = json.loads(msg.data)["data"]
        self.videos[data["video_id"]] = {
            "video_id": data["video_id"],
            "sha256": data["sha256"],
            "status": "active",
            "complete": True,
            "frames": data["frames"],
        }

    async def _on_export(self, msg) -> None:
        self.exports += 1
        body = {"videos": list(self.videos.values()), "next_cursor": None}
        await msg.respond(json.dumps(body).encode())


async def start(server, service: str, root: Path, run, **kwargs):
    rt = await ServiceRuntime.start(
        service,
        version="test",
        heartbeat_interval_s=30,
        env={"VP_NATS_URL": server.url, "VP_INSTANCE": service, "VP_STORAGE_ROOT": str(root)},
        install_signal_handlers=False,
    )
    return rt, asyncio.create_task(run(rt, **kwargs))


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
    await FakeCatalog(nc).start()
    wrt, wtask = await start(nats_server, "hash-worker", root, run_worker)
    mrt, mtask = await start(
        nats_server, "matcher", root, run_matcher, state_dir=tmp_path / "state"
    )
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


@pytest.mark.parametrize("keep_snapshot", [True, False])
async def test_restart_keeps_index(nats_server, tmp_path: Path, keep_snapshot: bool) -> None:
    """Snapshot present -> loaded; snapshot removed -> rebuilt from the catalog responder."""
    root, state = tmp_path / "data", tmp_path / "state"
    first, second = new_ulid(), new_ulid()
    for vid in (first, second):
        make_video(root / "work" / vid / "original.mp4")
    nc = await nats.connect(nats_server.url)
    catalog = FakeCatalog(nc)
    await catalog.start()
    completed: list[dict] = []

    async def on_completed(msg) -> None:
        completed.append(json.loads(msg.data))

    await nc.subscribe("vp.match.completed", cb=on_completed)

    async def wait_for(n: int) -> None:
        deadline = asyncio.get_running_loop().time() + 60
        while len(completed) < n:
            assert asyncio.get_running_loop().time() < deadline, "no vp.match.completed"
            await asyncio.sleep(0.1)

    pub = Publisher(nc, Source("analyzer", "test"))
    wrt, wtask = await start(nats_server, "hash-worker", root, run_worker)
    mrt, mtask = await start(nats_server, "matcher", root, run_matcher, state_dir=state)
    try:
        await pub.publish(request(first, f"work/{first}/original.mp4"), EventContext.origin())
        await wait_for(1)
        await stop(mrt, mtask)  # writes the final snapshot
        assert (state / "matcher.snapshot").exists() and (state / "idmap.json").exists()
        if not keep_snapshot:
            for f in state.glob("*.snapshot"):
                f.unlink()
        mrt, mtask = await start(nats_server, "matcher", root, run_matcher, state_dir=state)
        await pub.publish(request(second, f"work/{second}/original.mp4"), EventContext.origin())
        await wait_for(2)
        data = completed[1]["data"]
        assert data["index_size_videos"] == 2
        assert [(c["video_id"], c["match_type"]) for c in data["candidates"]] == [(first, "exact")]
        assert catalog.exports == 2  # reconciled on every start
    finally:
        await stop(wrt, wtask)
        await stop(mrt, mtask)
        await nc.close()
